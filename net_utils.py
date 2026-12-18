import ipaddress
import re
import socket
import subprocess
import sys
from typing import Dict, List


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
        out = subprocess.check_output(["ifconfig"], stderr=subprocess.DEVNULL)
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
