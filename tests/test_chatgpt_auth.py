import _paths  # noqa: F401
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch
import urllib.error
import urllib.parse

import jwt
from cryptography.hazmat.primitives.asymmetric import rsa

import chatgpt_auth as auth
from agent_stream import ModelOutputError, ModelStreamInterrupted, StreamTurn
from ai_agent import ComputerUseAgentManager, _model_offline


def sse(kind, **fields):
    return ("event: " + kind + "\r\ndata: " + json.dumps(dict(type=kind, **fields)) + "\r\n\r\n").encode()


TEXT = sse("response.output_text.delta", delta="OK")
DONE = sse("response.completed", response={"status": "completed"})


def rejection(status, code):
    raw = json.dumps({"error": {"code": code, "message": "private"}}).encode()
    return urllib.error.HTTPError(auth.RESPONSES, status, "", {}, io.BytesIO(raw))


class SubscriptionTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.key = rsa.generate_private_key(65537, 2048)
        cls.jwks = {"keys": [dict(json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(cls.key.public_key())), kid="k")]}

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.enterContext(patch.object(auth, "_directory", return_value=self.root))
        self.ref = "a"*32
        self.profile = {"protocol": "openai_codex", "id": "c", "model": "vision", "codex_account": self.ref}
        self.row = dict(label="Test", subject="user", workspace="team-id", plan="Team / Business",
                        access_token="private-access", refresh_token="private-refresh", expires=time.time()+3600)
        self.db = Mock()
        self.db.get_kv.return_value = ""
        self.db.set_kv.side_effect = lambda key, value: setattr(self.db.get_kv, "return_value", value)
        self.manager = ComputerUseAgentManager(self.db, Mock(), None)

    def signed(self, workspace="team-id", **override):
        claims = {"iss": auth.ISSUER, "sub": "user", "aud": auth.CLIENT_ID, "exp": int(time.time()+300),
                  "email": "user@example.org", "https://api.openai.com/auth": {
                      "chatgpt_plan_type": "team", "chatgpt_account_id": workspace}}
        return jwt.encode(dict(claims, **override), self.key, algorithm="RS256", headers={"kid": "k"})

    def test_browser_pkce_and_team_login(self):
        params = {}
        listener = auth._Listener(("127.0.0.1", 0), auth._Callback)
        self.addCleanup(listener.server_close)

        def visit():
            statuses = []
            for state in ("bad", params["state"]):
                conn = http.client.HTTPConnection(*listener.server_address, timeout=3)
                conn.request("GET", "/auth/callback?code=example&state=" + state, headers={"Host": "localhost:1455"})
                response = conn.getresponse()
                statuses.append(response.status)
                response.read()
                conn.close()
            return statuses

        def browser(url):
            base, query = url.split("?")
            self.assertEqual(base, auth.AUTHORIZE)
            params.update(urllib.parse.parse_qsl(query))
            params["result"] = pool.submit(visit)
            return True

        def oauth(url, **kwargs):
            if url == auth.JWKS:
                return self.jwks
            self.assertEqual(url, auth.TOKEN)
            form = kwargs["form"]
            digest = hashlib.sha256(form["code_verifier"].encode()).digest()
            self.assertEqual(params["code_challenge"], base64.urlsafe_b64encode(digest).decode().rstrip("="))
            self.assertEqual(params["code_challenge_method"], "S256")
            self.assertIn("offline_access", params["scope"])
            self.assertEqual(form["code"], "example")
            self.assertEqual(form["redirect_uri"], params["redirect_uri"])
            return dict(id_token=self.signed(), access_token="private-access", refresh_token="private-refresh")

        with ThreadPoolExecutor(1) as pool, patch.object(auth, "_Listener", return_value=listener) as bind, \
                patch.object(auth.webbrowser, "open", browser), patch.object(auth, "_http", oauth):
            ref = auth.login()
            self.assertEqual(params["result"].result(), [400, 200])
            bind.assert_called_once_with(("127.0.0.1", 1455), auth._Callback)

        self.assertEqual(auth.accounts()[ref]["plan"], "Team / Business")
        self.assertNotIn("private", json.dumps(auth.accounts()))
        self.assertEqual(auth._access(ref)["workspace"], "team-id")
        if os.name == "nt":
            self.assertNotIn(b"private", auth._path(ref).read_bytes())
        else:
            self.assertEqual(auth._path(ref).stat().st_mode & 0o777, 0o600)

    def test_identity_and_workspace_checks(self):
        with patch.object(auth, "_http", return_value=self.jwks):
            for token in (self.signed(aud="wrong"), self.signed(iss="wrong"), self.signed(exp=1),
                          self.signed("other-team"), "bogus"):
                with self.assertRaises(RuntimeError):
                    auth._session(dict(id_token=token, access_token="access"), self.row)

    def test_cancel_login_without_exchange(self):
        with patch.object(auth, "_authorize", return_value="code"), patch.object(auth, "_http") as http:
            with self.assertRaisesRegex(RuntimeError, "取消"):
                auth.login(cancelled=lambda: True)
            http.assert_not_called()
            self.assertFalse(auth.accounts())

    def test_opaque_account_and_fixed_destination(self):
        for ref in ("", None, "../not-an-account", "a"*32 + "/../b"):
            with self.assertRaises(RuntimeError):
                auth._path(ref)
        with self.assertRaises(RuntimeError):
            auth._http("https://example.org", session=self.row)
        self.assertIsNone(auth._NoRedirect().redirect_request(None, None, 307, "", {}, "https://example.org"))

    def test_no_api_key_fallback(self):
        with self.assertRaisesRegex(RuntimeError, "Codex 登录"), patch("ai_agent._open_http_request") as http:
            self.manager.test_profile_connection(dict(self.profile, api_key="ignored"))
        http.assert_not_called()

    def test_image_turn_and_connection_probe(self):
        auth._save(self.ref, self.row)
        with patch.object(auth.urllib.request, "build_opener") as build:
            transport = build.return_value.open
            transport.side_effect = [io.BytesIO(TEXT+DONE), io.BytesIO(TEXT+DONE)]
            stream = StreamTurn(threading.Event())
            self.assertEqual(self.manager._call_vision_model(dict(self.profile, _turn=stream),
                                                            "system", "prompt", b"jpeg"), "OK")
            self.assertEqual(stream.snapshot()[0], 1)
            req = transport.call_args.args[0]
            self.assertEqual(req.full_url, auth.RESPONSES)
            self.assertEqual(req.get_header("Authorization"), "Bearer private-access")
            self.assertEqual(req.get_header("Chatgpt-account-id"), "team-id")
            data = json.loads(req.data)
            self.assertTrue(data["stream"])
            self.assertFalse(data["store"])
            self.assertEqual(data["instructions"], "system")
            content = data["input"][0]["content"]
            self.assertEqual(content[1]["image_url"], "data:image/jpeg;base64,anBlZw==")
            self.assertTrue(self.manager.test_profile_connection(self.profile)["ok"])
            self.assertNotIn(b"input_image", transport.call_args.args[0].data)

    def test_rotate_under_concurrency(self):
        auth._save(self.ref, dict(self.row, expires=time.time()+30))
        with patch.object(auth, "_http", return_value=dict(access_token="new", refresh_token="rotated")) as http:
            with ThreadPoolExecutor(4) as pool:
                rows = list(pool.map(auth._access, [self.ref]*4))
            http.assert_called_once()
            self.assertEqual(http.call_args.kwargs["form"]["refresh_token"], "private-refresh")
            self.assertEqual({row["access_token"] for row in rows}, {"new"})
            self.assertEqual(auth._read(self.ref)["refresh_token"], "rotated")

    def test_jwks_outage_after_rotation_does_not_reuse_refresh_token(self):
        auth._save(self.ref, dict(self.row, expires=0))
        rotated = dict(id_token=self.signed(), access_token="new", refresh_token="rotated")
        with patch.object(auth, "_http", side_effect=[rotated, ConnectionError(), self.jwks]) as http:
            with self.assertRaises(ConnectionError):
                auth._access(self.ref)
            self.assertEqual(auth._access(self.ref)["access_token"], "new")
            self.assertEqual([c.args[0] for c in http.call_args_list], [auth.TOKEN, auth.JWKS, auth.JWKS])
            self.assertNotIn("pending_refresh", auth._read(self.ref))

    def test_401_refresh_once(self):
        auth._save(self.ref, self.row)
        with patch.object(auth.urllib.request, "build_opener") as build:
            transport = build.return_value.open
            transport.side_effect = [rejection(401, "invalid_token"), io.BytesIO(b'{"access_token":"new"}'),
                                     io.BytesIO(TEXT+DONE)]
            self.assertEqual(auth.request(self.profile, "sys", "msg"), "OK")
            self.assertEqual(transport.call_args_list[1].args[0].full_url, auth.TOKEN)
            self.assertEqual(transport.call_args.args[0].get_header("Authorization"), "Bearer new")
            self.assertEqual(auth._read(self.ref)["refresh_token"], "private-refresh")
            transport.side_effect = [rejection(401, "invalid_token"), io.BytesIO(b'{"access_token":"next"}'),
                                     rejection(401, "invalid_token")]
            with self.assertRaisesRegex(RuntimeError, "重新登录"):
                auth.request(self.profile, "sys", "msg")

    def test_denial_and_network_errors(self):
        auth._save(self.ref, self.row)
        with patch.object(auth.urllib.request, "build_opener") as build:
            for status, code, offline in [(403, "forbidden", False), (429, "usage_limit_reached", False),
                                          (503, "server_error", True)]:
                build.return_value.open.side_effect = rejection(status, code)
                with self.assertRaises((RuntimeError, ConnectionError)) as err:
                    auth.models(self.ref)
                self.assertNotIn("private", str(err.exception))
                self.assertEqual(_model_offline(err.exception), offline)

    def test_models_and_logout(self):
        auth._save(self.ref, self.row)
        with patch.object(auth, "_http", return_value={"models": [
                dict(slug="vision", input_modalities=["image", "text"], visibility="list"),
                dict(slug="hidden", visibility="hide"), dict(slug="text", input_modalities=["text"], visibility="list")
        ]}) as http:
            self.assertEqual(auth.models(self.ref), {"vision": "vision"})
            self.assertTrue(auth.logout(self.ref))
            self.assertEqual(http.call_args.args[0], auth.REVOKE)
            self.assertFalse(auth.accounts())

    def test_incomplete_or_interrupted_stream_is_discarded(self):
        for end in (b"", b"data: [DONE]\n\n", sse("error", code="server_error")):
            with self.assertRaises(ModelStreamInterrupted):
                StreamTurn(threading.Event()).read(io.BytesIO(TEXT+end), "openai_codex")
        for end in (sse("response.incomplete"), sse("response.failed"),
                    sse("response.completed", response={"status": "failed"}), sse("response.refusal.delta")):
            with self.assertRaises(ModelOutputError):
                StreamTurn(threading.Event()).read(io.BytesIO(TEXT+end+DONE), "openai_codex")

    def test_config_clears_inherited_keys_and_custom_gateway(self):
        self.profile.update(base_url="https://example.org", api_key="old-key")
        public = self.manager.update_config({"profiles": [self.profile]})
        stored = self.manager.get_active_profile()
        self.assertEqual(stored["codex_account"], "a"*32)
        self.assertEqual(stored["base_url"], auth.PROVIDER)
        self.assertFalse(stored["api_key"])
        self.assertNotIn("old-key", json.dumps(public) + self.db.get_kv.return_value)
        self.assertEqual(self.manager._decision_profile(public), public["profiles"][0])
        self.assertEqual(self.manager._review_profile(dict(public, active_profile_id="other", review_profile_id="c")),
                         public["profiles"][0])
        with self.assertRaises(ValueError):
            self.manager.update_config({"profiles": [dict(self.profile, codex_account="../")]})
