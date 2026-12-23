from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor, as_completed
import hashlib
import hmac
import json
import os
import platform
import re
import shutil
import ssl
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import urllib.request
import zipfile
from typing import Any, Callable, Dict, List, Optional, Tuple

from paths import get_data_dir, is_frozen
from version import APP_VERSION, GITHUB_REPO

try:
    import certifi as _certifi_mod
except Exception:
    _certifi_mod = None

USER_AGENT = f"LanBridge-Updater/{APP_VERSION.lstrip('v')}"

# Built-in download routes ordered for mainland China no-VPN reliability + global compatibility
MIRROR_ROUTES: List[Dict[str, Any]] = [
    {
        "id": "ghfast",
        "name": "国内加速 1 (ghfast.top)",
        "prefix": "https://ghfast.top/",
        "use_system_proxy": False,
    },
    {
        "id": "gh_proxy",
        "name": "国内加速 2 (gh-proxy.com)",
        "prefix": "https://gh-proxy.com/",
        "use_system_proxy": False,
    },
    {
        "id": "github_sysproxy",
        "name": "GitHub 官方 (兼容系统代理)",
        "prefix": "",
        "use_system_proxy": True,
    },
    {
        "id": "github_direct",
        "name": "GitHub 官方直连",
        "prefix": "",
        "use_system_proxy": False,
    },
]


_SSL_CTX_LOCK = threading.Lock()
_SSL_CTX: Optional[ssl.SSLContext] = None


def _get_ssl_context() -> ssl.SSLContext:
    """
    Build an SSLContext that trusts BOTH bundled `certifi` Mozilla CAs and native OS CA stores
    (crucial on macOS & Linux PyInstaller bundles where build-host OpenSSL paths do not exist!).
    """
    global _SSL_CTX
    with _SSL_CTX_LOCK:
        if _SSL_CTX is not None:
            return _SSL_CTX

        ca_candidates: List[str] = []
        try:
            if _certifi_mod is not None:
                c_path = _certifi_mod.where()
                if c_path and os.path.isfile(c_path):
                    ca_candidates.append(c_path)
        except Exception:
            pass

        for sys_ca in (
            "/etc/ssl/cert.pem",
            "/private/etc/ssl/cert.pem",
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/pki/tls/certs/ca-bundle.crt",
            "/etc/ssl/ca-bundle.pem",
        ):
            if os.path.isfile(sys_ca) and sys_ca not in ca_candidates:
                ca_candidates.append(sys_ca)

        first_ca = ca_candidates[0] if ca_candidates else None
        ctx = ssl.create_default_context(cafile=first_ca)
        for extra_ca in ca_candidates[1:]:
            try:
                ctx.load_verify_locations(cafile=extra_ca)
            except Exception:
                pass
        try:
            ctx.load_default_certs()
        except Exception:
            pass

        _SSL_CTX = ctx
        return ctx


def _detect_macos_scutil_proxy() -> Tuple[Optional[str], Optional[str]]:
    """
    Read active HTTP/HTTPS and SOCKS5 system proxy settings directly from macOS SystemConfiguration
    (`scutil --proxy`), ensuring GUI `.app` bundles launched from Finder/Dock always see Clash/Surge/V2Ray.
    """
    if sys.platform != "darwin":
        return None, None
    scutil_bin = "/usr/sbin/scutil" if os.path.isfile("/usr/sbin/scutil") else "scutil"
    try:
        raw = subprocess.check_output(
            [scutil_bin, "--proxy"],
            stderr=subprocess.DEVNULL,
            timeout=1.2,
        ).decode("utf-8", errors="replace")
    except Exception:
        return None, None

    kv: Dict[str, str] = {}
    for line in raw.splitlines():
        if ":" in line:
            k, _, v = line.partition(":")
            kv[k.strip()] = v.strip()

    http_p: Optional[str] = None
    socks_p: Optional[str] = None
    if kv.get("HTTPSEnable") == "1" and kv.get("HTTPSProxy") and kv.get("HTTPSPort"):
        http_p = f"http://{kv['HTTPSProxy']}:{kv['HTTPSPort']}"
    elif kv.get("HTTPEnable") == "1" and kv.get("HTTPProxy") and kv.get("HTTPPort"):
        http_p = f"http://{kv['HTTPProxy']}:{kv['HTTPPort']}"

    if kv.get("SOCKSEnable") == "1" and kv.get("SOCKSProxy") and kv.get("SOCKSPort"):
        socks_p = f"socks5h://{kv['SOCKSProxy']}:{kv['SOCKSPort']}"

    return http_p, socks_p


def _find_curl_bin() -> Optional[str]:
    for cand in ("/usr/bin/curl", shutil.which("curl")):
        if cand and os.path.isfile(cand):
            return cand
    return None


def _make_opener(use_system_proxy: bool):
    https_handler = urllib.request.HTTPSHandler(context=_get_ssl_context())
    if use_system_proxy:
        if sys.platform == "darwin":
            http_p, _ = _detect_macos_scutil_proxy()
            if http_p:
                return urllib.request.build_opener(
                    urllib.request.ProxyHandler({"http": http_p, "https": http_p}),
                    https_handler,
                )
        return urllib.request.build_opener(https_handler)
    return urllib.request.build_opener(urllib.request.ProxyHandler({}), https_handler)


def _http_fetch_bytes(
    url: str,
    use_system_proxy: bool,
    timeout: float = 5.0,
    extra_headers: Optional[Dict[str, str]] = None,
    max_bytes: int = 262144,
) -> bytes:
    """
    Fetch small JSON/text payload via Python `urllib` (with full certifi + OS CA SSLContext),
    falling back automatically to native `/usr/bin/curl` (supports macOS Keychain TLS & SOCKS5 proxies).
    """
    hdrs = {"User-Agent": USER_AGENT}
    if extra_headers:
        hdrs.update(extra_headers)

    urllib_err: Optional[Exception] = None
    try:
        opener = _make_opener(use_system_proxy)
        req = urllib.request.Request(url, headers=hdrs)
        with opener.open(req, timeout=timeout) as resp:
            return resp.read(max_bytes)
    except Exception as e:
        urllib_err = e

    curl_bin = _find_curl_bin()
    if curl_bin:
        cmd = [
            curl_bin,
            "-fsSL",
            "--connect-timeout",
            f"{min(timeout, 4.0):.1f}",
            "--max-time",
            f"{max(timeout, 4.0):.1f}",
            "-A",
            USER_AGENT,
        ]
        if extra_headers:
            for hk, hv in extra_headers.items():
                cmd.extend(["-H", f"{hk}: {hv}"])
        if not use_system_proxy:
            cmd.extend(["--noproxy", "*"])
        elif sys.platform == "darwin":
            http_p, socks_p = _detect_macos_scutil_proxy()
            proxy_arg = http_p or socks_p
            if proxy_arg:
                cmd.extend(["-x", proxy_arg])
        cmd.append(url)
        try:
            out = subprocess.check_output(
                cmd,
                stdin=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=timeout + 2.0,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            if out:
                return out[:max_bytes]
        except Exception:
            pass

    if urllib_err is not None:
        raise urllib_err
    raise RuntimeError("HTTP request failed")


def parse_semver(tag: str) -> Optional[Tuple[int, int, int]]:
    """Parse 'v1.8.1' or '1.8.1' into (1, 8, 1)."""
    if not tag:
        return None
    m = re.search(r"v?(\d+)\.(\d+)(?:\.(\d+))?", str(tag).strip())
    if not m:
        return None
    major = int(m.group(1))
    minor = int(m.group(2))
    patch = int(m.group(3) or 0)
    return (major, minor, patch)


def normalize_tag(tag: str) -> str:
    ver = parse_semver(tag)
    if not ver:
        s = str(tag or "").strip()
        return s if s.startswith("v") else f"v{s}"
    return f"v{ver[0]}.{ver[1]}.{ver[2]}"


def is_newer_version(candidate_tag: str, current_tag: str = APP_VERSION) -> bool:
    cand = parse_semver(candidate_tag)
    curr = parse_semver(current_tag)
    if not cand or not curr:
        return False
    return cand > curr


def detect_host_arch() -> str:
    """Detect true hardware architecture (including Apple Silicon running under Rosetta 2)."""
    if sys.platform == "darwin":
        try:
            out = subprocess.check_output(
                ["sysctl", "-n", "hw.optional.arm64"],
                stderr=subprocess.DEVNULL,
                timeout=1.5,
            ).strip()
            if out == b"1":
                return "arm64"
        except Exception:
            pass
    raw = (platform.machine() or "x86_64").lower()
    if raw in ("aarch64", "arm64"):
        return "arm64"
    if raw in ("x86_64", "amd64"):
        return "x86_64"
    return raw


def expected_asset_name(version_tag: str) -> str:
    tag = normalize_tag(version_tag)
    arch = detect_host_arch()
    if sys.platform == "win32":
        return f"LanBridge-{tag}-win64.zip"
    if sys.platform == "darwin":
        return f"LanBridge-{tag}-macos-{arch}.dmg"
    return f"LanBridge-{tag}-linux-{arch}.tar.gz"


def get_updates_dir() -> str:
    d = os.path.join(get_data_dir(), "updates")
    os.makedirs(d, exist_ok=True)
    return d


def cleanup_stale_updates():
    """Purge leftover temporary packages from previous update runs."""
    try:
        upd_dir = os.path.join(get_data_dir(), "updates")
        if os.path.isdir(upd_dir):
            for name in os.listdir(upd_dir):
                fpath = os.path.join(upd_dir, name)
                try:
                    if os.path.isfile(fpath) or os.path.islink(fpath):
                        os.remove(fpath)
                    elif os.path.isdir(fpath):
                        shutil.rmtree(fpath, ignore_errors=True)
                except OSError:
                    pass
    except Exception:
        pass

    if is_frozen() and sys.platform == "win32":
        for suffix in (".old", ".new"):
            cand = sys.executable + suffix
            if os.path.isfile(cand):
                try:
                    os.remove(cand)
                except OSError:
                    pass


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest().lower()


def _build_routed_url(raw_github_url: str, route: Dict[str, Any]) -> str:
    prefix = (route.get("prefix") or "").strip()
    if not prefix:
        return raw_github_url
    if not prefix.endswith("/"):
        prefix += "/"
    return prefix + raw_github_url


# =============================================================================
# 1. Dual-Channel Mainland-Friendly Update Check (GitHub API + jsDelivr CDN)
# =============================================================================


def _fetch_github_latest_api(use_system_proxy: bool, timeout: float = 5.0) -> Optional[Dict[str, Any]]:
    url = f"https://api.github.com/repos/{GITHUB_REPO}/releases/latest"
    hdrs = {"Accept": "application/vnd.github+json"}
    gh_token = (os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN") or "").strip()
    if gh_token:
        hdrs["Authorization"] = f"Bearer {gh_token}"
    raw = _http_fetch_bytes(
        url,
        use_system_proxy=use_system_proxy,
        timeout=timeout,
        extra_headers=hdrs,
    )
    data = json.loads(raw.decode("utf-8", errors="replace"))
    tag = normalize_tag(data.get("tag_name") or "")
    if not parse_semver(tag):
        return None

    asset_target = expected_asset_name(tag)
    sha256_digest = ""
    asset_size = 0
    asset_present = False
    for a in data.get("assets") or []:
        if a.get("name") == asset_target:
            asset_present = True
            asset_size = int(a.get("size") or 0)
            dig = str(a.get("digest") or "")
            if dig.lower().startswith("sha256:"):
                cand_hex = dig[7:].strip().lower()
                if len(cand_hex) == 64:
                    sha256_digest = cand_hex
            break

    return {
        "source": "github_api",
        "tag": tag,
        "notes": str(data.get("body") or "").strip(),
        "published_at": str(data.get("published_at") or ""),
        "asset_present": asset_present,
        "asset_size": asset_size,
        "expected_sha256": sha256_digest,
    }


def _fetch_jsdelivr_latest_tag(use_system_proxy: bool = False, timeout: float = 5.0) -> Optional[Dict[str, Any]]:
    """
    China-friendly Anycast CDN fallback with zero GitHub API rate-limiting.
    Verifies that SHA256SUMS.txt is already published for the top tag so we never
    announce a tag whose CI build is still in progress.
    """
    url = f"https://data.jsdelivr.com/v1/package/gh/{GITHUB_REPO}"
    raw = _http_fetch_bytes(url, use_system_proxy=use_system_proxy, timeout=timeout)
    data = json.loads(raw.decode("utf-8", errors="replace"))
    versions = data.get("versions") or []
    parsed: List[Tuple[Tuple[int, int, int], str]] = []
    for v in versions:
        sv = parse_semver(str(v))
        if sv:
            parsed.append((sv, normalize_tag(str(v))))
    if not parsed:
        return None
    parsed.sort(key=lambda x: x[0], reverse=True)

    # Check recent tags in descending order until we find one with published SHA256SUMS.txt
    for _, cand_tag in parsed[:6]:
        asset_name = expected_asset_name(cand_tag)
        sums_map = fetch_sha256sums_for_tag(cand_tag, timeout=3.8)
        if asset_name in sums_map:
            return {
                "source": "jsdelivr_cdn",
                "tag": cand_tag,
                "notes": "",
                "published_at": "",
                "asset_present": True,
                "asset_size": 0,
                "expected_sha256": sums_map[asset_name],
            }
    return None


def fetch_sha256sums_for_tag(tag: str, timeout: float = 5.0) -> Dict[str, str]:
    """
    Fetch and parse official `SHA256SUMS.txt` across multiple routes concurrently.
    Prefers direct/official GitHub TLS response when available.
    """
    norm_tag = normalize_tag(tag)
    raw_sums_url = f"https://github.com/{GITHUB_REPO}/releases/download/{norm_tag}/SHA256SUMS.txt"

    def _try_route(route: Dict[str, Any]) -> Tuple[str, Dict[str, str]]:
        target_url = _build_routed_url(raw_sums_url, route)
        raw_bytes = _http_fetch_bytes(
            target_url,
            use_system_proxy=bool(route.get("use_system_proxy")),
            timeout=timeout,
            max_bytes=65536,
        )
        text = raw_bytes.decode("utf-8", errors="replace")
        out: Dict[str, str] = {}
        for line in text.splitlines():
            m = re.match(r"^([a-fA-F0-9]{64})\s+\*?(.+)$", line.strip())
            if m:
                out[m.group(2).strip()] = m.group(1).lower()
        if not out:
            raise ValueError("Empty SHA256SUMS")
        return route["id"], out

    results: Dict[str, Dict[str, str]] = {}
    pool = ThreadPoolExecutor(max_workers=len(MIRROR_ROUTES))
    try:
        futs = [pool.submit(_try_route, r) for r in MIRROR_ROUTES]
        for fut in as_completed(futs):
            try:
                rid, parsed = fut.result()
                results[rid] = parsed
                if rid in ("github_direct", "github_sysproxy"):
                    return parsed
            except Exception:
                continue
    finally:
        pool.shutdown(wait=False, cancel_futures=True)

    if results:
        # Cross-check if both domestic mirrors responded
        if "gh_proxy" in results and "ghfast" in results:
            if results["gh_proxy"] == results["ghfast"]:
                return results["gh_proxy"]
        return next(iter(results.values()))
    return {}


def check_for_updates(current_version: str = APP_VERSION) -> Dict[str, Any]:
    """
    Race GitHub API (direct + system proxy) and jsDelivr Anycast CDN so update checks
    succeed reliably in mainland China without VPN and without 60 req/hr rate limits.
    """
    best_meta: Optional[Dict[str, Any]] = None
    errors: List[str] = []

    pool = ThreadPoolExecutor(max_workers=4)
    try:
        fut_map = {
            pool.submit(_fetch_github_latest_api, True, 5.0): "gh_sys",
            pool.submit(_fetch_github_latest_api, False, 5.0): "gh_direct",
            pool.submit(_fetch_jsdelivr_latest_tag, True, 5.5): "jsdelivr_sys",
            pool.submit(_fetch_jsdelivr_latest_tag, False, 5.5): "jsdelivr_direct",
        }
        for fut in as_completed(fut_map):
            try:
                res = fut.result()
                if not res:
                    continue
                if res.get("asset_present"):
                    if best_meta is None:
                        best_meta = res
                    elif parse_semver(res["tag"]) > parse_semver(best_meta["tag"]):
                        best_meta = res
                    elif res["source"] == "github_api" and best_meta["source"] != "github_api":
                        if res["tag"] == best_meta["tag"]:
                            if not res.get("expected_sha256") and best_meta.get("expected_sha256"):
                                res["expected_sha256"] = best_meta["expected_sha256"]
                            best_meta = res
                        if best_meta.get("notes"):
                            break
                if best_meta and best_meta.get("source") == "github_api":
                    break
            except Exception as e:
                errors.append(f"{fut_map[fut]}={type(e).__name__}: {e}")
    finally:
        pool.shutdown(wait=False, cancel_futures=True)

    if not best_meta:
        return {
            "ok": False,
            "error": "无法连接更新服务器，请检查网络连接后重试",
            "details": "; ".join(errors[:2]),
            "current_version": normalize_tag(current_version),
        }

    latest_tag = best_meta["tag"]
    curr_norm = normalize_tag(current_version)
    has_upd = is_newer_version(latest_tag, curr_norm)
    asset_name = expected_asset_name(latest_tag)

    return {
        "ok": True,
        "has_update": has_upd,
        "current_version": curr_norm,
        "latest_version": latest_tag,
        "check_source": best_meta["source"],
        "asset_name": asset_name,
        "asset_size": best_meta.get("asset_size", 0),
        "expected_sha256": best_meta.get("expected_sha256", ""),
        "download_url": f"https://github.com/{GITHUB_REPO}/releases/download/{latest_tag}/{asset_name}",
        "release_url": f"https://github.com/{GITHUB_REPO}/releases/tag/{latest_tag}",
        "release_notes": best_meta.get("notes") or f"LanBridge {latest_tag} 跨平台正式版更新。",
    }


# =============================================================================
# 2. Multi-Mirror Racing + Auto-Failover Download + Mandatory SHA-256 Check
# =============================================================================


def _order_routes(preferred_route_id: str) -> List[Dict[str, Any]]:
    if not preferred_route_id or preferred_route_id == "auto":
        return list(MIRROR_ROUTES)
    primary = [r for r in MIRROR_ROUTES if r["id"] == preferred_route_id]
    others = [r for r in MIRROR_ROUTES if r["id"] != preferred_route_id]
    return primary + others


def _probe_route_speed(raw_url: str, route: Dict[str, Any], timeout: float = 3.8) -> Tuple[float, Dict[str, Any]]:
    """Measure sustained throughput (bytes/sec) over a 192 KB Range burst so rate-limited mirrors don't win."""
    t0 = time.perf_counter()
    use_proxy = bool(route.get("use_system_proxy"))
    opener = _make_opener(use_proxy)
    url = _build_routed_url(raw_url, route)
    req = urllib.request.Request(
        url,
        headers={"User-Agent": USER_AGENT, "Range": "bytes=0-196607"},
    )
    total = 0
    try:
        with opener.open(req, timeout=timeout) as resp:
            if resp.status not in (200, 206):
                raise RuntimeError(f"HTTP {resp.status}")
            while total < 196608:
                chunk = resp.read(32768)
                if not chunk:
                    break
                total += len(chunk)
    except Exception:
        data = _http_fetch_bytes(
            url,
            use_system_proxy=use_proxy,
            timeout=timeout,
            extra_headers={"Range": "bytes=0-196607"},
            max_bytes=196608,
        )
        total = len(data)
    if total == 0:
        raise RuntimeError("Empty stream")
    elapsed = max(0.01, time.perf_counter() - t0)
    # Return negative bytes_per_sec so ascending sort puts highest throughput FIRST!
    return -(total / elapsed), route


def select_fastest_routes(raw_url: str, preferred_route_id: str = "auto") -> List[Dict[str, Any]]:
    candidates = _order_routes(preferred_route_id)
    if preferred_route_id != "auto":
        return candidates

    scored: List[Tuple[float, Dict[str, Any]]] = []
    failed: List[Dict[str, Any]] = []
    pool = ThreadPoolExecutor(max_workers=len(candidates))
    try:
        fut_to_route = {pool.submit(_probe_route_speed, raw_url, r, 3.8): r for r in candidates}
        for fut in as_completed(fut_to_route):
            r = fut_to_route[fut]
            try:
                neg_bps, _ = fut.result()
                scored.append((neg_bps, r))
            except Exception:
                failed.append(r)
    finally:
        pool.shutdown(wait=False, cancel_futures=True)

    scored.sort(key=lambda x: x[0])
    return [r for _, r in scored] + failed


def _download_file_via_curl(
    target_url: str,
    part_path: str,
    use_system_proxy: bool,
    total_bytes_hint: int,
    route_name: str,
    is_last_route: bool,
    emit_fn: Callable[[str, float, str, str], None],
    cancel_event: Optional[threading.Event],
) -> None:
    """Fallback binary downloader via native OS `curl` (supports macOS Keychain TLS & SOCKS5 proxies)."""
    curl_bin = _find_curl_bin()
    if not curl_bin:
        raise RuntimeError("curl unavailable")
    try:
        if os.path.exists(part_path):
            os.remove(part_path)
    except OSError:
        pass

    cmd = [
        curl_bin,
        "-fsSL",
        "--connect-timeout",
        "10",
        "-A",
        USER_AGENT,
        "-o",
        part_path,
    ]
    if not use_system_proxy:
        cmd.extend(["--noproxy", "*"])
    elif sys.platform == "darwin":
        http_p, socks_p = _detect_macos_scutil_proxy()
        proxy_arg = http_p or socks_p
        if proxy_arg:
            cmd.extend(["-x", proxy_arg])
    cmd.append(target_url)

    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    t_start = time.perf_counter()
    slow_since: Optional[float] = None
    try:
        while proc.poll() is None:
            if cancel_event and cancel_event.is_set():
                proc.terminate()
                raise InterruptedError("已取消下载")
            time.sleep(0.15)
            downloaded = os.path.getsize(part_path) if os.path.isfile(part_path) else 0
            now = time.perf_counter()
            elapsed = max(0.05, now - t_start)
            speed_bps = downloaded / elapsed

            if elapsed > 5.0 and speed_bps < 18 * 1024:
                if slow_since is None:
                    slow_since = now
                elif (now - slow_since) > 7.0 and not is_last_route:
                    proc.terminate()
                    raise TimeoutError(f"{route_name} 速度过慢，正在自动切换备用加速线路")
            else:
                slow_since = None

            dl_mb = downloaded / (1024 * 1024)
            spd_str = (
                f"{speed_bps / (1024 * 1024):.2f} MB/s"
                if speed_bps >= 1024 * 1024
                else f"{speed_bps / 1024:.0f} KB/s"
            )
            if total_bytes_hint > 0:
                pct = 5.0 + min(1.0, downloaded / total_bytes_hint) * 88.0
                tot_mb = total_bytes_hint / (1024 * 1024)
                detail = f"{route_name}  ·  {dl_mb:.1f} / {tot_mb:.1f} MB ({spd_str})"
            else:
                pct = min(90.0, 5.0 + dl_mb * 2.5)
                detail = f"{route_name}  ·  已下载 {dl_mb:.1f} MB ({spd_str})"
            emit_fn("downloading", pct, detail, route_name)

        rc = proc.returncode
        if rc != 0:
            err_txt = ""
            if proc.stderr:
                err_txt = proc.stderr.read().decode("utf-8", errors="replace").strip()
            raise RuntimeError(f"curl exit {rc}: {err_txt[:120]}")
        if not os.path.isfile(part_path) or os.path.getsize(part_path) == 0:
            raise IOError("下载文件为空")
    finally:
        if proc.poll() is None:
            try:
                proc.kill()
            except Exception:
                pass


def download_and_verify_update(
    update_info: Dict[str, Any],
    preferred_route_id: str = "auto",
    on_progress: Optional[Callable[[Dict[str, Any]], None]] = None,
    cancel_event: Optional[threading.Event] = None,
) -> str:
    """
    Download release package via fastest reachable mirror (with automatic failover if stalled)
    and enforce cryptographic SHA-256 verification before returning the verified file path.
    """
    tag = normalize_tag(update_info["latest_version"])
    asset_name = update_info.get("asset_name") or expected_asset_name(tag)
    raw_url = update_info.get("download_url") or (
        f"https://github.com/{GITHUB_REPO}/releases/download/{tag}/{asset_name}"
    )

    def _emit(stage: str, pct: float = 0.0, detail: str = "", route_name: str = ""):
        if on_progress:
            on_progress(
                {
                    "stage": stage,
                    "percent": max(0.0, min(100.0, pct)),
                    "detail": detail,
                    "route": route_name,
                }
            )

    _emit("prepare", 2.0, "正在获取官方 SHA-256 安全校验指纹...")
    expected_hash = (update_info.get("expected_sha256") or "").strip().lower()
    if len(expected_hash) != 64:
        sums_map = fetch_sha256sums_for_tag(tag, timeout=5.5)
        expected_hash = (sums_map.get(asset_name) or "").strip().lower()

    if len(expected_hash) != 64:
        raise RuntimeError(f"未能获取到 {asset_name} 的官方 SHA-256 校验值，为保障安全已中止更新")

    if cancel_event and cancel_event.is_set():
        raise InterruptedError("已取消下载")

    _emit("probing", 4.0, "正在并发测速挑选最快下载线路...")
    ordered_routes = select_fastest_routes(raw_url, preferred_route_id=preferred_route_id)

    upd_dir = get_updates_dir()
    final_pkg_path = os.path.join(upd_dir, asset_name)
    if os.path.isfile(final_pkg_path):
        if hmac.compare_digest(sha256_file(final_pkg_path), expected_hash):
            _emit("verified", 100.0, "本地已存在校验通过的安装包")
            return final_pkg_path
        try:
            os.remove(final_pkg_path)
        except OSError:
            pass

    part_path = final_pkg_path + ".part"
    last_err = "所有下载线路均连接失败"

    for route in ordered_routes:
        if cancel_event and cancel_event.is_set():
            raise InterruptedError("已取消下载")

        route_name = route["name"]
        use_proxy = bool(route.get("use_system_proxy"))
        is_last_route = route == ordered_routes[-1]
        target_url = _build_routed_url(raw_url, route)
        opener = _make_opener(use_proxy)
        _emit("connecting", 5.0, f"正在连接 {route_name} ...", route_name)

        try:
            try:
                if os.path.exists(part_path):
                    os.remove(part_path)
            except OSError:
                pass

            try:
                req = urllib.request.Request(target_url, headers={"User-Agent": USER_AGENT})
                with opener.open(req, timeout=12.0) as resp:
                    if resp.status != 200:
                        raise RuntimeError(f"HTTP {resp.status}")
                    total_bytes = int(resp.headers.get("Content-Length") or update_info.get("asset_size") or 0)
                    downloaded = 0
                    t_start = time.perf_counter()
                    last_ui_ts = 0.0
                    slow_since: Optional[float] = None

                    with open(part_path, "wb") as out_f:
                        while True:
                            if cancel_event and cancel_event.is_set():
                                raise InterruptedError("已取消下载")
                            chunk = resp.read(65536)
                            if not chunk:
                                break
                            out_f.write(chunk)
                            downloaded += len(chunk)

                            now = time.perf_counter()
                            elapsed = max(0.05, now - t_start)
                            speed_bps = downloaded / elapsed

                            # Auto-failover if a mirror throttles under 18 KB/s sustained for > 7 seconds
                            if elapsed > 4.0 and speed_bps < 18 * 1024:
                                if slow_since is None:
                                    slow_since = now
                                elif (now - slow_since) > 7.0 and not is_last_route:
                                    raise TimeoutError(f"{route_name} 速度过慢，正在自动切换备用加速线路")
                            else:
                                slow_since = None

                            if now - last_ui_ts >= 0.12:
                                last_ui_ts = now
                                dl_mb = downloaded / (1024 * 1024)
                                spd_str = (
                                    f"{speed_bps / (1024 * 1024):.2f} MB/s"
                                    if speed_bps >= 1024 * 1024
                                    else f"{speed_bps / 1024:.0f} KB/s"
                                )
                                if total_bytes > 0:
                                    pct = 5.0 + (downloaded / total_bytes) * 88.0
                                    tot_mb = total_bytes / (1024 * 1024)
                                    detail = f"{route_name}  ·  {dl_mb:.1f} / {tot_mb:.1f} MB ({spd_str})"
                                else:
                                    pct = min(90.0, 5.0 + dl_mb * 2.5)
                                    detail = f"{route_name}  ·  已下载 {dl_mb:.1f} MB ({spd_str})"
                                _emit("downloading", pct, detail, route_name)

                    if total_bytes > 0 and downloaded < total_bytes:
                        raise IOError(f"下载未完整 ({downloaded}/{total_bytes} 字节)")
            except (InterruptedError, TimeoutError):
                raise
            except Exception as urllib_dl_err:
                if _find_curl_bin():
                    _download_file_via_curl(
                        target_url=target_url,
                        part_path=part_path,
                        use_system_proxy=use_proxy,
                        total_bytes_hint=int(update_info.get("asset_size") or 0),
                        route_name=route_name,
                        is_last_route=is_last_route,
                        emit_fn=_emit,
                        cancel_event=cancel_event,
                    )
                else:
                    raise urllib_dl_err

            _emit("verifying", 95.0, "正在校验安装包 SHA-256 完整性指纹...", route_name)
            actual_hash = sha256_file(part_path)
            if not hmac.compare_digest(actual_hash, expected_hash):
                try:
                    os.remove(part_path)
                except OSError:
                    pass
                raise ValueError(
                    f"{route_name} 返回文件 SHA-256 校验不一致（预期 {expected_hash[:12]}...，实际 {actual_hash[:12]}...）"
                )

            os.replace(part_path, final_pkg_path)
            _emit("verified", 100.0, "SHA-256 安全校验通过！", route_name)
            return final_pkg_path

        except InterruptedError:
            try:
                if os.path.exists(part_path):
                    os.remove(part_path)
            except OSError:
                pass
            raise
        except Exception as e:
            last_err = str(e)
            continue

    raise RuntimeError(f"下载更新失败：{last_err}")


# =============================================================================
# 3. Cross-Platform In-Place Self-Replacement & Automatic Relaunch
# =============================================================================


def _find_enclosing_macos_app(exe_path: str) -> Optional[str]:
    cur = os.path.abspath(exe_path)
    while True:
        parent = os.path.dirname(cur)
        if not parent or parent == cur:
            return None
        if cur.endswith(".app"):
            return cur
        cur = parent


def apply_verified_update_and_relaunch(pkg_path: str) -> Tuple[bool, str]:
    """
    Stage the verified package and spawn a detached OS updater that replaces the current
    binary/bundle in-place (preserving `data/` 100%) and relaunches the new version.
    Returns `(should_quit_current_app, message)`.
    """
    if not os.path.isfile(pkg_path):
        return False, "未找到已下载的更新安装包"

    # Developer source-code mode safety guard: never overwrite python.exe!
    if not is_frozen():
        here = os.path.dirname(os.path.abspath(__file__))
        if os.path.isdir(os.path.join(here, ".git")) and shutil.which("git"):
            try:
                subprocess.check_call(["git", "pull", "--ff-only"], cwd=here, timeout=20)
                return False, f"当前为源码运行模式，已为你执行 git pull 拉取最新源码（安装包已校验保存在 {pkg_path}）。重启脚本即可生效！"
            except Exception:
                pass
        return False, f"当前为 Python 源码运行模式（非打包版），校验通过的安装包已保存至：\n{pkg_path}"

    target_exe = os.path.abspath(sys.executable)
    target_dir = os.path.dirname(target_exe)

    # -------------------- 1. Windows (.zip -> LanBridge.exe) --------------------
    if sys.platform == "win32":
        new_exe = target_exe + ".new"
        with zipfile.ZipFile(pkg_path, "r") as zf:
            exe_member = None
            bat_member = None
            for name in zf.namelist():
                lower = name.lower()
                if lower.endswith("/lanbridge.exe") or lower == "lanbridge.exe":
                    exe_member = name
                elif lower.endswith(".bat"):
                    bat_member = name
            if not exe_member:
                return False, "更新压缩包中未找到 LanBridge.exe"

            with zf.open(exe_member) as src, open(new_exe, "wb") as dst:
                shutil.copyfileobj(src, dst)

            if bat_member:
                bat_dst = os.path.join(target_dir, os.path.basename(bat_member))
                try:
                    with zf.open(bat_member) as bsrc, open(bat_dst, "wb") as bdst:
                        shutil.copyfileobj(bsrc, bdst)
                except OSError:
                    pass

        child_pid = os.getpid()
        parent_pid = os.getppid()
        ps_script = os.path.join(tempfile.gettempdir(), f"lanbridge_upd_{child_pid}.ps1")
        script_body = (
            "param([int]$ChildPid, [int]$ParentPid, [string]$TargetExe, [string]$NewExe, [string]$PkgPath)\r\n"
            "for ($i = 0; $i -lt 75; $i++) {\r\n"
            "    $p1 = Get-Process -Id $ChildPid -ErrorAction SilentlyContinue\r\n"
            "    $p2 = if ($ParentPid -gt 0) { Get-Process -Id $ParentPid -ErrorAction SilentlyContinue } else { $null }\r\n"
            "    if (-not $p1 -and -not $p2) { break }\r\n"
            "    Start-Sleep -Milliseconds 200\r\n"
            "}\r\n"
            "$replaced = $false\r\n"
            "for ($r = 0; $r -lt 30; $r++) {\r\n"
            "    try {\r\n"
            "        Move-Item -Force -LiteralPath $NewExe -Destination $TargetExe -ErrorAction Stop\r\n"
            "        $replaced = $true\r\n"
            "        break\r\n"
            "    } catch {\r\n"
            "        Start-Sleep -Milliseconds 250\r\n"
            "    }\r\n"
            "}\r\n"
            "Remove-Item -Force -LiteralPath $PkgPath -ErrorAction SilentlyContinue\r\n"
            "if ($replaced) {\r\n"
            "    Start-Process -FilePath $TargetExe -WorkingDirectory (Split-Path -Parent $TargetExe)\r\n"
            "}\r\n"
            "Remove-Item -Force -LiteralPath $MyInvocation.MyCommand.Path -ErrorAction SilentlyContinue\r\n"
        )
        with open(ps_script, "w", encoding="utf-8-sig") as f:
            f.write(script_body)

        flags = (
            getattr(subprocess, "CREATE_NO_WINDOW", 0x08000000)
            | getattr(subprocess, "DETACHED_PROCESS", 0x00000008)
            | getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0x00000200)
        )
        subprocess.Popen(
            [
                "powershell.exe",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
                ps_script,
                "-ChildPid",
                str(child_pid),
                "-ParentPid",
                str(parent_pid),
                "-TargetExe",
                target_exe,
                "-NewExe",
                new_exe,
                "-PkgPath",
                pkg_path,
            ],
            creationflags=flags,
            close_fds=True,
        )
        return True, "正在覆盖更新并自动重启 LanBridge..."

    # -------------------- 2. macOS (.dmg -> LanBridge.app) --------------------
    if sys.platform == "darwin":
        app_bundle = _find_enclosing_macos_app(target_exe)
        if not app_bundle:
            return False, f"未检测到标准 .app 应用包路径（当前路径：{target_exe}）"

        mnt_dir = tempfile.mkdtemp(prefix="lb_dmg_mnt_")
        stage_dir = tempfile.mkdtemp(prefix="lb_app_stage_")
        staged_app = os.path.join(stage_dir, "LanBridge.app")

        try:
            subprocess.check_call(
                ["hdiutil", "attach", "-nobrowse", "-readonly", "-noverify", "-mountpoint", mnt_dir, pkg_path],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=30,
            )
            src_app = os.path.join(mnt_dir, "LanBridge.app")
            if not os.path.isdir(src_app):
                raise RuntimeError("DMG 镜像中未找到 LanBridge.app")
            shutil.copytree(src_app, staged_app, symlinks=True)
        finally:
            subprocess.call(
                ["hdiutil", "detach", mnt_dir, "-force"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            shutil.rmtree(mnt_dir, ignore_errors=True)

        # Strip Gatekeeper quarantine attributes upfront so updated app launches cleanly!
        subprocess.call(["xattr", "-cr", staged_app], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        cur_pid = os.getpid()
        sh_script = os.path.join(tempfile.gettempdir(), f"lanbridge_upd_{cur_pid}.sh")
        app_parent = os.path.dirname(app_bundle)
        writable = os.access(app_parent, os.W_OK) and os.access(app_bundle, os.W_OK)

        if writable:
            replace_cmd = 'rm -rf "$TARGET_APP" && mv "$STAGED_APP" "$TARGET_APP" && xattr -cr "$TARGET_APP"'
        else:
            replace_cmd = (
                'osascript -e "do shell script \\"rm -rf \'$TARGET_APP\' && mv \'$STAGED_APP\' \'$TARGET_APP\' '
                '&& xattr -cr \'$TARGET_APP\'\\" with administrator privileges"'
            )

        sh_body = (
            "#!/bin/sh\n"
            f'OLD_PID={cur_pid}\n'
            f'TARGET_APP="{app_bundle}"\n'
            f'STAGED_APP="{staged_app}"\n'
            f'STAGE_DIR="{stage_dir}"\n'
            f'PKG_PATH="{pkg_path}"\n'
            'i=0\n'
            'while [ $i -lt 50 ]; do\n'
            '  kill -0 "$OLD_PID" 2>/dev/null || break\n'
            '  sleep 0.2\n'
            '  i=$((i + 1))\n'
            'done\n'
            f'{replace_cmd}\n'
            '/usr/bin/tccutil reset ScreenCapture com.lanbridge.app >/dev/null 2>&1 || true\n'
            '/usr/bin/tccutil reset Accessibility com.lanbridge.app >/dev/null 2>&1 || true\n'
            'rm -rf "$STAGE_DIR" "$PKG_PATH" "$0" 2>/dev/null || true\n'
            'open "$TARGET_APP"\n'
        )
        with open(sh_script, "w", encoding="utf-8") as f:
            f.write(sh_body)
        os.chmod(sh_script, 0o755)
        subprocess.Popen(["/bin/sh", sh_script], start_new_session=True, close_fds=True)
        return True, "正在替换 LanBridge.app 并自动重启..."

    # -------------------- 3. Linux (.tar.gz -> LanBridge) --------------------
    new_bin = target_exe + ".new"
    with tarfile.open(pkg_path, "r:gz") as tf:
        bin_member = None
        for m in tf.getmembers():
            if m.isfile() and (m.name.endswith("/LanBridge") or m.name == "LanBridge"):
                bin_member = m
                break
        if not bin_member:
            return False, "更新压缩包中未找到 LanBridge 可执行文件"
        extracted = tf.extractfile(bin_member)
        if extracted is None:
            return False, "无法解压 LanBridge 可执行文件"
        with extracted, open(new_bin, "wb") as dst:
            shutil.copyfileobj(extracted, dst)

    os.chmod(new_bin, 0o755)
    # Atomic POSIX inode replacement works cleanly even while current binary is executing!
    os.replace(new_bin, target_exe)
    try:
        os.remove(pkg_path)
    except OSError:
        pass

    cur_pid = os.getpid()
    subprocess.Popen(
        [
            "/bin/sh",
            "-c",
            f'i=0; while [ $i -lt 40 ]; do kill -0 {cur_pid} 2>/dev/null || break; sleep 0.2; i=$((i+1)); done; exec "$1"',
            "_",
            target_exe,
        ],
        cwd=target_dir,
        start_new_session=True,
        close_fds=True,
    )
    return True, "已完成原地更新，正在自动重启 LanBridge..."
