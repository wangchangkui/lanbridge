"""Desktop Codex OAuth (PKCE) and direct, stateless Responses requests."""
import base64
from contextlib import contextmanager
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import secrets
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
import webbrowser

import jwt
from filelock import FileLock

from agent_stream import StreamTurn
from updater import _get_ssl_context
from version import APP_VERSION

# Public native OAuth client and registered redirect used by the Codex browser flow.
# https://github.com/NousResearch/hermes-agent/blob/main/hermes_cli/auth_codex_browser.py
CLIENT_ID = "app_EMoamEEZ73f0CkXaXp7hrann"
ISSUER = "https://auth.openai.com"
AUTHORIZE = ISSUER + "/oauth/authorize"
TOKEN = ISSUER + "/oauth/token"
JWKS = ISSUER + "/.well-known/jwks.json"
REVOKE = ISSUER + "/api/accounts/oauth/revoke"
REDIRECT = "http://localhost:1455/auth/callback"
PROVIDER = "https://chatgpt.com/backend-api/codex"
MODELS = PROVIDER + "/models?client_version=0.180.0"
RESPONSES = PROVIDER + "/responses"
LOGIN_REQUIRED = "请在电脑端「AI 操控模型」中使用 Codex 登录"
NO_ACCESS = "Codex 拒绝访问，请检查所选工作区的权限和可用地区"


def _directory():
    if os.name == "nt":
        return Path(os.environ["LOCALAPPDATA"]) / "LanBridge" / "CodexOAuth"
    return Path.home() / ".config" / "lanbridge" / "codex-oauth"


def _path(ref):
    if not isinstance(ref, str) or not re.fullmatch("[0-9a-f]{32}", ref):
        raise RuntimeError(LOGIN_REQUIRED)
    return _directory() / (ref + ".session")


def _read(ref):
    path = _path(ref)
    try:
        raw = path.read_bytes()
        if os.name == "nt":
            import win32crypt
            raw = win32crypt.CryptUnprotectData(raw, None, None, None, 1)[1]
        return json.loads(raw)
    except FileNotFoundError:
        raise RuntimeError(LOGIN_REQUIRED) from None
    except Exception:
        raise RuntimeError("无法读取 Codex 登录信息，请重新登录") from None


def _save(ref, row):
    path = _path(ref)
    raw = json.dumps(row).encode()
    if os.name == "nt":
        import win32crypt
        raw = win32crypt.CryptProtectData(raw, "LanBridge Codex OAuth", None, None, None, 1)
    tmp = tempfile.NamedTemporaryFile(dir=path.parent, delete=False)
    try:
        with tmp:
            tmp.write(raw)
            tmp.flush()
            os.fsync(tmp.fileno())
        os.replace(tmp.name, path)
    finally:
        Path(tmp.name).unlink(missing_ok=True)


@contextmanager
def _lock(ref):
    path = _path(ref)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    # A rotated refresh token may be single-use. Serialize even across app instances.
    with FileLock(str(path.with_suffix(".lock")), timeout=45):
        yield


def accounts():
    """Only display metadata and an opaque local reference may reach settings."""
    result = {}
    for path in sorted(_directory().glob("*.session")):
        try:
            row = _read(path.stem)
            result[path.stem] = {"label": row["label"], "plan": row["plan"]}
        except (RuntimeError, KeyError, TypeError):
            continue
    return result


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class _Rejected(RuntimeError):
    def __init__(self, status, code):
        self.status, self.code = status, code
        message = {401: LOGIN_REQUIRED, 403: NO_ACCESS,
                   429: "Codex 用量已达上限，请检查个人或工作区额度"}.get(status, f"Codex 请求失败（HTTP {status}）")
        if code in ("invalid_grant", "refresh_token_reused", "refresh_token_expired", "invalid_token"):
            message = "Codex 授权已失效，请重新登录"
        elif code in ("model_not_found", "unsupported_model"):
            message = "工作区无法使用所选模型，请重新获取模型列表"
        super().__init__(message)


def _http(url, *, form=None, session=None, body=None, turn=None, timeout=20):
    headers = {"Accept": "application/json", "User-Agent": f"LanBridge/{APP_VERSION}"}
    payload = None
    if form is not None:
        if url not in (TOKEN, REVOKE):
            raise RuntimeError("无效的授权地址")
        payload = urllib.parse.urlencode(form).encode()
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    if session is not None:
        if url not in (MODELS, RESPONSES):
            raise RuntimeError("无效的 Codex 地址")
        headers["Authorization"] = "Bearer " + session["access_token"]
        headers["ChatGPT-Account-ID"] = session["workspace"]
        headers["originator"] = "lanbridge"
    if body is not None:
        payload = json.dumps(body, ensure_ascii=False).encode()
        headers.update({"Content-Type": "application/json", "Accept": "text/event-stream"})
    opener = urllib.request.build_opener(_NoRedirect(), urllib.request.HTTPSHandler(context=_get_ssl_context()))
    req = urllib.request.Request(url, payload, headers)
    try:
        with opener.open(req, timeout=timeout) as response:
            if turn is not None:
                return turn.read(response, "openai_codex")
            if url == REVOKE:
                return {}
            data = json.load(response)
            if not isinstance(data, dict):
                raise RuntimeError("OpenAI 返回的数据格式异常")
            return data
    except urllib.error.HTTPError as exc:
        with exc:
            try:
                error = json.loads(exc.read(16384)).get("error")
                code = error.get("code") or error.get("type") if isinstance(error, dict) else error
            except (ValueError, AttributeError):
                code = None
        if exc.code in (408, 425) or exc.code >= 500 or (exc.code == 429 and code not in (
                "usage_limit_reached", "insufficient_quota", "usage_limit_exceeded")):
            raise ConnectionError(f"Codex 服务暂时不可用（HTTP {exc.code}）") from None
        raise _Rejected(exc.code, code) from None
    except urllib.error.URLError:
        raise ConnectionError("无法连接 OpenAI，请检查网络") from None
    except (UnicodeError, json.JSONDecodeError):
        raise RuntimeError("OpenAI 返回的数据格式异常") from None


class _Callback(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass  # never log callback URLs or codes

    def do_GET(self):
        url = urllib.parse.urlsplit(self.path)
        query = urllib.parse.parse_qs(url.query, keep_blank_values=True)
        if (url.path != "/auth/callback" or self.headers.get("Host") != "localhost:1455"
                or any(len(values) != 1 for values in query.values())
                or not secrets.compare_digest(query.get("state", [""])[0].encode(), self.server.state.encode())):
            self.send_error(400)
            return
        self.server.code = "" if "error" in query else query.get("code", [""])[0]
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Security-Policy", "default-src 'none'")
        self.end_headers()
        self.wfile.write("<title>LanBridge</title><h2>LanBridge</h2>请返回 LanBridge 查看授权结果，现可关闭此页面。".encode())


class _Listener(http.server.HTTPServer):
    allow_reuse_address = os.name != "nt"

    def get_request(self):
        conn, addr = super().get_request()
        conn.settimeout(2)
        return conn, addr

    def handle_error(self, request, client_address):
        pass  # ignore disconnected tabs without logging request details


def _authorize(verifier, cancelled):
    challenge = base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).rstrip(b"=").decode()
    params = dict(client_id=CLIENT_ID, response_type="code", redirect_uri=REDIRECT,
                  scope="openid profile email offline_access", id_token_add_organizations="true",
                  state=secrets.token_urlsafe(32), code_challenge_method="S256", code_challenge=challenge)
    try:
        listener = _Listener(("127.0.0.1", 1455), _Callback)
    except OSError:
        raise RuntimeError("本机 1455 端口不可用，请关闭其他登录窗口后重试") from None
    with listener:
        listener.state = params["state"]
        listener.timeout = .25
        listener.code = None
        if not webbrowser.open(AUTHORIZE + "?" + urllib.parse.urlencode(params)):
            raise RuntimeError("无法打开默认浏览器，请检查浏览器设置")
        deadline = time.monotonic() + 300
        while listener.code is None:
            if cancelled() or time.monotonic() > deadline:
                raise RuntimeError("Codex 登录已取消或超时")
            listener.handle_request()
        if not listener.code:
            raise RuntimeError("Codex 授权未完成，请检查所选工作区是否允许 Codex")
        return listener.code


def _identity(encoded):
    try:
        kid = jwt.get_unverified_header(encoded)["kid"]
        key = next(k for k in _http(JWKS)["keys"] if k.get("kid") == kid and k.get("kty") == "RSA")
        claims = jwt.decode(encoded, jwt.PyJWK.from_dict(key, algorithm="RS256").key,
                            algorithms=["RS256"], issuer=[ISSUER, ISSUER + "/"], audience=CLIENT_ID,
                            options={"require": ["iss", "aud", "sub", "exp"]})
        if not claims["sub"] or claims.get("azp", CLIENT_ID) != CLIENT_ID:
            raise ValueError()
        org = claims["https://api.openai.com/auth"]
        workspace = org["chatgpt_account_id"]
        if not re.fullmatch(r"[a-zA-Z0-9_-]{1,160}", workspace):
            raise ValueError()
        plan = str(org.get("chatgpt_plan_type") or "ChatGPT")
        if plan.lower() in ("team", "business") or plan.startswith("self_serve_business"):
            plan = "Team / Business"
        label = claims.get("email") or "ChatGPT"
        return {"subject": claims["sub"], "workspace": workspace, "plan": plan,
                "label": f"{label} · {workspace[-6:]}"}
    except (jwt.PyJWTError, ValueError, KeyError, StopIteration, TypeError, AttributeError):
        raise RuntimeError("无法验证 Codex 身份或工作区，请重新登录") from None


def _session(reply, old=None):
    if not reply.get("access_token") or reply.get("token_type", "Bearer").lower() != "bearer":
        raise RuntimeError("Codex 未返回有效的访问令牌")
    row = dict(old or {})
    if not old or reply.get("id_token"):
        identity = _identity(reply.get("id_token"))
        if old and any(identity[k] != old[k] for k in ("subject", "workspace")):
            raise RuntimeError("登录账号或工作区发生变化，请使用「添加账号或工作区」")
        row.update(identity)
    refresh = reply.get("refresh_token") or row.get("refresh_token")
    if not refresh:
        raise RuntimeError("Codex 未授予离线续期权限，请重新登录")
    expires = time.time() + int(reply.get("expires_in") or 3600)
    try:
        # Access token contents are used only for scheduling. Identity comes from the verified ID token.
        claims = jwt.decode(reply["access_token"], options={"verify_signature": False})
        if claims.get("exp"):
            expires = float(claims["exp"]) if not reply.get("expires_in") else min(expires, float(claims["exp"]))
    except (jwt.PyJWTError, ValueError, TypeError):
        pass
    row.update(access_token=reply["access_token"], refresh_token=refresh, expires=expires)
    return row


def login(ref="", cancelled=lambda: False):
    ref = ref or uuid.uuid4().hex
    _path(ref)
    verifier = secrets.token_urlsafe(64)
    code = _authorize(verifier, cancelled)
    if cancelled():
        raise RuntimeError("已取消登录")
    reply = _http(TOKEN, form=dict(grant_type="authorization_code", code=code,
                                   code_verifier=verifier, client_id=CLIENT_ID, redirect_uri=REDIRECT))
    if not reply.get("id_token") or not reply.get("refresh_token"):
        raise RuntimeError("Codex 未返回身份或续期凭据，请重新授权")
    with _lock(ref):
        row = _session(reply, _read(ref) if _path(ref).exists() else None)
        row.pop("pending_refresh", None)
        if cancelled():
            raise RuntimeError("已取消登录")
        _save(ref, row)
    return ref


def logout(ref):
    with _lock(ref):
        row = _read(ref)
        _path(ref).unlink()
    try:
        token = row.get("pending_refresh", {}).get("refresh_token") or row["refresh_token"]
        _http(REVOKE, form=dict(client_id=CLIENT_ID, token=token,
                                token_type_hint="refresh_token"), timeout=6)
        return True
    except (OSError, http.client.HTTPException, RuntimeError):
        return False


def _access(ref, rejected=None):
    with _lock(ref):
        row = _read(ref)
        # A prior token exchange may have succeeded just before JWKS became unreachable.
        # Verify that reply before using it, without spending the old refresh token twice.
        pending = row.pop("pending_refresh", None)
        if pending:
            row = _session(pending, row)
            _save(ref, row)
        if row["expires"] > time.time() + 120 and rejected != row["access_token"]:
            return row
        try:
            reply = _http(TOKEN, form=dict(grant_type="refresh_token", client_id=CLIENT_ID,
                                           refresh_token=row["refresh_token"]))
        except _Rejected as exc:
            if exc.status == 401 or exc.code in ("invalid_grant", "refresh_token_reused", "refresh_token_expired"):
                raise RuntimeError("Codex 登录已过期，请重新登录") from None
            raise
        try:
            new = _session(reply, row)
        except (OSError, http.client.HTTPException):
            _save(ref, dict(row, pending_refresh=reply))
            raise
        _save(ref, new)
        return new


def _api(ref, url, **kwargs):
    rejected = None
    for attempt in range(2):
        row = _access(ref, rejected)
        turn = kwargs.get("turn")
        if turn and (turn.cancel.is_set() or turn.superseded.is_set()):
            raise RuntimeError("已取消 Codex 请求")
        try:
            return _http(url, session=row, **kwargs)
        except _Rejected as exc:
            if exc.status != 401 or attempt:
                raise
            rejected = row["access_token"]


def models(ref):
    rows = _api(ref, MODELS).get("models", [])
    return {row["slug"]: row.get("display_name") or row["slug"] for row in rows
            if row.get("visibility") == "list" and row.get("slug")
            and "image" in (row.get("input_modalities") or ["image"])}


def request(profile, system, text, jpeg=None):
    turn = profile.get("_turn") or StreamTurn(profile.get("_cancel") or threading.Event())
    content = [{"type": "input_text", "text": text}]
    if jpeg:
        content.append({"type": "input_image", "image_url": "data:image/jpeg;base64," + base64.b64encode(jpeg).decode()})
    body = {"model": profile["model"], "instructions": system, "store": False, "stream": True,
            "input": [{"role": "user", "content": content}]}
    return _api(profile.get("codex_account"), RESPONSES, body=body, turn=turn,
                timeout=profile.get("_read_timeout", 110))
