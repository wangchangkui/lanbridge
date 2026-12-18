import ipaddress
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
from typing import Any, Dict, List, Optional


def _score_ip(ip: str, adapter_name: str = "") -> int:
    """Rank LAN IPv4 addresses so physical Wi-Fi/Ethernet adapters come first."""
    name = adapter_name.lower()
    score = 0

    # Strongly penalize common virtual/tunnel adapters on Windows, Linux & macOS
    virtual_keywords = [
        "vethernet", "wsl", "hyper-v", "virtualbox", "vmware", "docker",
        "loopback", "tailscale", "zerotier", "clash", "mihomo", "sing-box", "singbox",
        "tun", "tap", "vpn", "bluetooth", "npcap", "hamachi", "radmin",
        "veth", "virbr", "br-", "cni", "flannel", "wg", "podman", "lxc",
        "utun", "awdl", "llw", "gif", "stf", "anpi", "bridge"
    ]
    if any(k in name for k in virtual_keywords):
        score -= 100

    # Prefer physical Wi-Fi / Ethernet names (Windows + Linux + macOS en0/en1)
    if any(k in name for k in ["wi-fi", "wifi", "wlan", "wlp", "无线", "ethernet", "以太网", "eth", "enp", "eno", "ens"]) or re.match(r"^en\d+$", name):
        score += 50

    try:
        addr = ipaddress.IPv4Address(ip)
        if addr.is_loopback or addr.is_link_local:
            return -999
        if ip.startswith("192.168."):
            score += 30
        elif ip.startswith("10."):
            score += 20
        elif ip.startswith("172."):
            score += 10
        # 198.18.x.x is commonly Fake-IP proxy TUN
        if ip.startswith("198.18.") or ip.startswith("198.19."):
            score -= 200
    except Exception:
        return -999

    return score


def _get_windows_ipconfig_ips() -> List[Dict[str, str]]:
    """Parse Windows ipconfig output to pair adapter names with IPv4 addresses."""
    results = []
    try:
        out = subprocess.check_output(
            ["ipconfig"],
            stderr=subprocess.DEVNULL,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        text = None
        for enc in ("gbk", "utf-8", "mbcs", "latin1"):
            try:
                text = out.decode(enc)
                break
            except Exception:
                continue
        if not text:
            return results

        current_adapter = ""
        for raw_line in text.splitlines():
            line = raw_line.rstrip()
            if not line:
                continue
            if not line.startswith(" ") and line.endswith(":"):
                current_adapter = line[:-1].strip()
                continue
            if "IPv4" in line or "IP Address" in line:
                m = re.search(r"(\d{1,3}(?:\.\d{1,3}){3})", line)
                if m:
                    ip = m.group(1)
                    if not ip.startswith("127.") and not ip.startswith("169.254."):
                        results.append({"ip": ip, "adapter": current_adapter or "LAN"})
    except Exception:
        pass
    return results


def parse_linux_ip_addr_output(text: str) -> List[Dict[str, str]]:
    """Parse `ip -4 -o addr show` output into adapter/IP pairs."""
    results = []
    for line in text.splitlines():
        # Example: 2: eth0    inet 192.168.1.20/24 brd 192.168.1.255 scope global eth0
        m = re.match(r"^\d+:\s+([^\s:]+)\s+inet\s+(\d{1,3}(?:\.\d{1,3}){3})/\d+", line.strip())
        if m:
            iface, ip = m.group(1), m.group(2)
            if not ip.startswith("127.") and not ip.startswith("169.254."):
                results.append({"ip": ip, "adapter": iface})
    return results


def _get_linux_ips() -> List[Dict[str, str]]:
    try:
        out = subprocess.check_output(["ip", "-4", "-o", "addr", "show"], stderr=subprocess.DEVNULL)
        return parse_linux_ip_addr_output(out.decode("utf-8", errors="replace"))
    except Exception:
        return []


def parse_macos_ifconfig_output(text: str) -> List[Dict[str, str]]:
    """Parse macOS `ifconfig` output into adapter/IPv4 pairs."""
    results = []
    current_iface = ""
    for raw_line in text.splitlines():
        if not raw_line:
            continue
        if not raw_line.startswith(("\t", " ")):
            m_iface = re.match(r"^([a-zA-Z0-9_.-]+):", raw_line)
            if m_iface:
                current_iface = m_iface.group(1)
            continue
        m_ip = re.search(r"\binet\s+(\d{1,3}(?:\.\d{1,3}){3})\b", raw_line)
        if m_ip and current_iface:
            ip = m_ip.group(1)
            if not ip.startswith("127.") and not ip.startswith("169.254."):
                results.append({"ip": ip, "adapter": current_iface})
    return results


def _get_macos_ips() -> List[Dict[str, str]]:
    try:
        ifconfig_bin = "/sbin/ifconfig" if os.path.isfile("/sbin/ifconfig") else "ifconfig"
        out = subprocess.check_output([ifconfig_bin], stderr=subprocess.DEVNULL, timeout=1.5)
        return parse_macos_ifconfig_output(out.decode("utf-8", errors="replace"))
    except Exception:
        return []


def get_lan_addresses() -> List[Dict[str, str]]:
    """Return sorted list of candidate LAN IPv4 addresses, best first."""
    candidates: Dict[str, str] = {}

    if sys.platform == "win32":
        for item in _get_windows_ipconfig_ips():
            candidates[item["ip"]] = item["adapter"]
    elif sys.platform == "darwin":
        for item in _get_macos_ips():
            candidates[item["ip"]] = item["adapter"]
    else:
        for item in _get_linux_ips():
            candidates[item["ip"]] = item["adapter"]

    # Primary outbound route trick (no packets sent)
    try:
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        s.settimeout(0.5)
        s.connect(("223.5.5.5", 80))
        primary_ip = s.getsockname()[0]
        s.close()
        if primary_ip and not primary_ip.startswith("127.") and primary_ip not in candidates:
            candidates[primary_ip] = "Primary Network"
    except Exception:
        pass

    # Fallback via hostname only when OS interface tools returned nothing (avoids 5s .local mDNS delay on macOS)
    if not candidates:
        try:
            for info in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET):
                ip = info[4][0]
                if not ip.startswith("127.") and not ip.startswith("169.254.") and ip not in candidates:
                    candidates[ip] = "Host Adapter"
        except Exception:
            pass

    ranked = [
        {"ip": ip, "adapter": adapter, "score": _score_ip(ip, adapter)}
        for ip, adapter in candidates.items()
        if _score_ip(ip, adapter) > -500
    ]
    ranked.sort(key=lambda x: x["score"], reverse=True)

    if not ranked:
        ranked = [{"ip": "127.0.0.1", "adapter": "Localhost", "score": 0}]

    return [{"ip": r["ip"], "adapter": r["adapter"]} for r in ranked]


# =============================================================================
# Cross-Platform Tailscale P2P Mesh Detection & Helper
# =============================================================================

_TAILSCALE_CGNAT_NET = ipaddress.IPv4Network("100.64.0.0/10")
_TS_CACHE_LOCK = threading.Lock()
_TS_CACHE_DATA: Optional[Dict[str, Any]] = None
_TS_CACHE_TS: float = 0.0
_TS_CACHE_TTL = 2.5


def is_tailscale_cgnat_ip(ip: str) -> bool:
    try:
        return ipaddress.IPv4Address(ip) in _TAILSCALE_CGNAT_NET
    except Exception:
        return False


def _is_macos_app_bundle_cli(path: str) -> bool:
    """
    Return True if `path` (or its symlink target / wrapper script) points inside a `.app` bundle.
    Executing `/Applications/Tailscale.app/Contents/MacOS/Tailscale` when Tailscale.app is quit
    causes macOS WindowServer/Dock to bounce and close the Tailscale Dock icon!
    """
    if not path:
        return False
    for candidate in (path, os.path.realpath(path)):
        if ".app/" in candidate or candidate.endswith(".app"):
            return True
    try:
        if os.path.isfile(path) and os.path.getsize(path) < 4096:
            with open(path, "rb") as f:
                head = f.read(4096)
            if b"Tailscale.app" in head:
                return True
    except OSError:
        pass
    return False


def find_tailscale_cli() -> Optional[str]:
    if sys.platform == "darwin":
        # On macOS, ONLY return a pure standalone daemon CLI (e.g. Homebrew open-source tailscaled),
        # NEVER `/Applications/Tailscale.app/Contents/MacOS/Tailscale` (which triggers Dock activation!).
        for cand in (shutil.which("tailscale"), "/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"):
            if cand and os.path.isfile(cand) and not _is_macos_app_bundle_cli(cand):
                return cand
        return None

    found = shutil.which("tailscale")
    if found:
        return found
    candidates: List[str] = []
    if sys.platform == "win32":
        candidates = [
            r"C:\Program Files\Tailscale\tailscale.exe",
            r"C:\Program Files (x86)\Tailscale\tailscale.exe",
            os.path.join(os.environ.get("LOCALAPPDATA", ""), "Tailscale", "tailscale.exe"),
        ]
    else:
        candidates = ["/usr/bin/tailscale", "/usr/sbin/tailscale", "/usr/local/bin/tailscale"]

    for path in candidates:
        if path and os.path.isfile(path):
            return path
    return None


def find_tailscale_gui() -> Optional[str]:
    if sys.platform == "win32":
        for p in (
            r"C:\Program Files\Tailscale\tailscale-ipn.exe",
            r"C:\Program Files (x86)\Tailscale\tailscale-ipn.exe",
        ):
            if os.path.isfile(p):
                return p
    elif sys.platform == "darwin":
        for p in ("/Applications/Tailscale.app", os.path.expanduser("~/Applications/Tailscale.app")):
            if os.path.isdir(p):
                return p
    return None


def launch_tailscale_client() -> bool:
    """Attempt to launch or wake the local Tailscale desktop client / daemon."""
    gui = find_tailscale_gui()
    try:
        if sys.platform == "win32" and gui:
            subprocess.Popen([gui], creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            return True
        if sys.platform == "darwin" and gui:
            subprocess.Popen(["open", "-a", gui])
            return True
        cli = find_tailscale_cli()
        if cli and sys.platform == "win32":
            subprocess.Popen([cli, "up"], creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
            return True
    except Exception:
        return False
    return False


def _probe_tailscale_raw() -> Dict[str, Any]:
    cli = find_tailscale_cli()
    gui = find_tailscale_gui()
    installed = bool(cli or gui)

    # On macOS, check passive `/sbin/ifconfig` utun* interfaces FIRST (zero Dock/GUI side effects!).
    if sys.platform == "darwin":
        for item in _get_macos_ips():
            ip = item.get("ip", "")
            adapter = (item.get("adapter") or "").lower()
            if adapter.startswith("utun") and is_tailscale_cgnat_ip(ip):
                return {
                    "installed": True,
                    "state": "running",
                    "ip": ip,
                    "dns_name": "",
                    "hostname": "",
                    "online_peers": 0,
                }
        return {
            "installed": installed,
            "state": "stopped" if installed else "not_installed",
            "ip": "",
            "dns_name": "",
            "hostname": "",
            "online_peers": 0,
        }

    # 1. Windows / Linux: Query `tailscale status --json` when headless CLI is available
    if cli:
        try:
            raw = subprocess.check_output(
                [cli, "status", "--json"],
                stderr=subprocess.DEVNULL,
                timeout=1.5,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
            )
            data = json.loads(raw.decode("utf-8", errors="replace"))
            backend_state = str(data.get("BackendState") or "")
            self_node = data.get("Self") or {}
            ts_ips = data.get("TailscaleIPs") or self_node.get("TailscaleIPs") or []
            ipv4 = ""
            for cand in ts_ips:
                s = str(cand).strip()
                if "." in s:
                    ipv4 = s
                    break

            dns_name = str(self_node.get("DNSName") or "").strip().rstrip(".")
            host_name = str(self_node.get("HostName") or "").strip()
            peers = data.get("Peer") or {}
            online_peers = sum(
                1 for p in peers.values() if isinstance(p, dict) and p.get("Online")
            )

            if backend_state == "Running" and ipv4:
                return {
                    "installed": True,
                    "state": "running",
                    "ip": ipv4,
                    "dns_name": dns_name,
                    "hostname": host_name,
                    "online_peers": online_peers,
                }
            if backend_state in ("NeedsLogin", "NeedsMachineAuth", "NoState"):
                return {
                    "installed": True,
                    "state": "needs_login",
                    "ip": "",
                    "dns_name": "",
                    "hostname": host_name,
                    "online_peers": 0,
                }
            if backend_state == "Stopped":
                return {
                    "installed": True,
                    "state": "stopped",
                    "ip": "",
                    "dns_name": "",
                    "hostname": host_name,
                    "online_peers": 0,
                }
        except Exception:
            pass

    # 2. Fallback: inspect OS network interfaces (handles macOS App Store sandboxed NetworkExtension utun*)
    os_ips: List[Dict[str, str]] = []
    if sys.platform == "win32":
        os_ips = _get_windows_ipconfig_ips()
    elif sys.platform == "darwin":
        os_ips = _get_macos_ips()
    else:
        os_ips = _get_linux_ips()

    for item in os_ips:
        ip = item.get("ip", "")
        adapter = (item.get("adapter") or "").lower()
        is_ts_iface = (
            "tailscale" in adapter
            or (sys.platform == "darwin" and adapter.startswith("utun") and is_tailscale_cgnat_ip(ip))
        )
        if is_ts_iface and is_tailscale_cgnat_ip(ip):
            return {
                "installed": True,
                "state": "running",
                "ip": ip,
                "dns_name": "",
                "hostname": "",
                "online_peers": 0,
            }

    return {
        "installed": installed,
        "state": "stopped" if installed else "not_installed",
        "ip": "",
        "dns_name": "",
        "hostname": "",
        "online_peers": 0,
    }


def get_tailscale_info(port: int, force_refresh: bool = False) -> Dict[str, Any]:
    """
    Return cached Tailscale status enriched with ready-to-use LanBridge URLs:
      {
        "installed": bool,
        "state": "running" | "needs_login" | "stopped" | "not_installed",
        "ip": "100.x.y.z" | "",
        "url": "http://100.x.y.z:8787" | "",
        "magic_url": "http://host.tailxxxx.ts.net:8787" | "",
        "dns_name": str,
        "hostname": str,
        "online_peers": int,
      }
    """
    global _TS_CACHE_DATA, _TS_CACHE_TS
    now = time.monotonic()
    with _TS_CACHE_LOCK:
        if not force_refresh and _TS_CACHE_DATA is not None and (now - _TS_CACHE_TS) < _TS_CACHE_TTL:
            base = dict(_TS_CACHE_DATA)
        else:
            base = _probe_tailscale_raw()
            _TS_CACHE_DATA = dict(base)
            _TS_CACHE_TS = now

    ip = base.get("ip") or ""
    dns_name = base.get("dns_name") or ""
    base["url"] = f"http://{ip}:{port}" if ip else ""
    base["magic_url"] = f"http://{dns_name}:{port}" if dns_name else ""
    return base
