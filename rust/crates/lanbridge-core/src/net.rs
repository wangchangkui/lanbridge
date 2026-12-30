use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct LanAddress {
    pub ip: String,
    pub adapter: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TailscaleInfo {
    pub installed: bool,
    pub state: String,
    pub ip: String,
    pub dns_name: String,
    pub hostname: String,
    pub online_peers: usize,
    pub url: String,
    pub magic_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub https_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub https_magic_url: Option<String>,
}

fn score_ip(ip: Ipv4Addr, adapter_name: &str) -> i32 {
    if ip.is_loopback() || ip.is_link_local() {
        return -999;
    }
    let name = adapter_name.to_ascii_lowercase();
    let mut score = 0i32;

    const VIRTUAL_KEYWORDS: &[&str] = &[
        "vethernet",
        "wsl",
        "hyper-v",
        "virtualbox",
        "vmware",
        "docker",
        "loopback",
        "tailscale",
        "zerotier",
        "clash",
        "mihomo",
        "sing-box",
        "singbox",
        "tun",
        "tap",
        "vpn",
        "bluetooth",
        "npcap",
        "hamachi",
        "radmin",
        "veth",
        "virbr",
        "br-",
        "cni",
        "flannel",
        "wg",
        "podman",
        "lxc",
        "utun",
        "awdl",
        "llw",
        "gif",
        "stf",
        "anpi",
        "bridge",
    ];
    if VIRTUAL_KEYWORDS.iter().any(|k| name.contains(k)) {
        score -= 100;
    }

    let is_en_num = name
        .strip_prefix("en")
        .map(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or(false);
    if is_en_num
        || [
            "wi-fi", "wifi", "wlan", "wlp", "无线", "ethernet", "以太网", "eth", "enp", "eno", "ens",
        ]
        .iter()
        .any(|k| name.contains(k))
    {
        score += 50;
    }

    let o = ip.octets();
    if o[0] == 192 && o[1] == 168 {
        score += 30;
    } else if o[0] == 10 {
        score += 20;
    } else if o[0] == 172 && (16..=31).contains(&o[1]) {
        score += 10;
    }
    // Proxy fake-IP TUN ranges (Clash / mihomo / sing-box)
    if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        score -= 200;
    }
    score
}

pub fn is_tailscale_cgnat_ip(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

fn list_ipv4_interfaces() -> Vec<(String, Ipv4Addr)> {
    local_ip_address::list_afinet_netifas()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(name, addr)| match addr {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => Some((name, v4)),
            _ => None,
        })
        .collect()
}

pub fn get_lan_addresses() -> Vec<LanAddress> {
    let mut candidates = HashMap::<Ipv4Addr, String>::new();
    for (name, v4) in list_ipv4_interfaces() {
        candidates.entry(v4).or_insert(name);
    }

    // Outbound UDP route heuristic (no packets sent)
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        let _ = sock.connect("223.5.5.5:80");
        if let Ok(std::net::SocketAddr::V4(local)) = sock.local_addr() {
            let ip = *local.ip();
            if !ip.is_loopback() && !ip.is_unspecified() && !ip.is_link_local() {
                candidates
                    .entry(ip)
                    .or_insert_with(|| "Primary Network".to_string());
            }
        }
    }

    let mut ranked: Vec<(i32, LanAddress)> = candidates
        .into_iter()
        .filter_map(|(ip, adapter)| {
            let s = score_ip(ip, &adapter);
            if s > -500 {
                Some((
                    s,
                    LanAddress {
                        ip: ip.to_string(),
                        adapter,
                    },
                ))
            } else {
                None
            }
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.ip.cmp(&b.1.ip)));

    if ranked.is_empty() {
        return vec![LanAddress {
            ip: "127.0.0.1".to_string(),
            adapter: "Localhost".to_string(),
        }];
    }
    ranked.into_iter().map(|(_, a)| a).collect()
}

#[derive(Clone)]
struct TailscaleRaw {
    installed: bool,
    state: String,
    ip: String,
    dns_name: String,
    hostname: String,
    online_peers: usize,
}

static TS_CACHE: OnceLock<Mutex<Option<(Instant, TailscaleRaw)>>> = OnceLock::new();
const TS_CACHE_TTL: Duration = Duration::from_millis(2500);

fn find_standalone_tailscale_cli() -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        // Never invoke `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, which wakes the Dock icon.
        for cand in ["/opt/homebrew/bin/tailscale", "/usr/local/bin/tailscale"] {
            if std::path::Path::new(cand).is_file() {
                if let Ok(real) = std::fs::canonicalize(cand) {
                    let s = real.to_string_lossy();
                    if s.contains(".app/") || s.ends_with(".app") {
                        continue;
                    }
                }
                return Some(cand.to_string());
            }
        }
        return None;
    }

    #[cfg(windows)]
    {
        let mut cands = vec![
            r"C:\Program Files\Tailscale\tailscale.exe".to_string(),
            r"C:\Program Files (x86)\Tailscale\tailscale.exe".to_string(),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            cands.push(format!(r"{local}\Tailscale\tailscale.exe"));
        }
        for c in cands {
            if std::path::Path::new(&c).is_file() {
                return Some(c);
            }
        }
        return Some("tailscale".to_string());
    }

    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        for c in ["/usr/bin/tailscale", "/usr/sbin/tailscale", "/usr/local/bin/tailscale"] {
            if std::path::Path::new(c).is_file() {
                return Some(c.to_string());
            }
        }
        None
    }
}

fn tailscale_gui_installed() -> bool {
    #[cfg(windows)]
    {
        std::path::Path::new(r"C:\Program Files\Tailscale\tailscale-ipn.exe").is_file()
            || std::path::Path::new(r"C:\Program Files (x86)\Tailscale\tailscale-ipn.exe").is_file()
    }
    #[cfg(target_os = "macos")]
    {
        std::path::Path::new("/Applications/Tailscale.app").is_dir()
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        false
    }
}

fn probe_tailscale_raw() -> TailscaleRaw {
    let ifaces = list_ipv4_interfaces();
    let gui_installed = tailscale_gui_installed();

    // On macOS, passive interface inspection ONLY — never trigger Tailscale.app launch/bounce.
    #[cfg(target_os = "macos")]
    {
        let cli_exists = find_standalone_tailscale_cli().is_some();
        for (name, ip) in &ifaces {
            if name.to_ascii_lowercase().starts_with("utun") && is_tailscale_cgnat_ip(*ip) {
                return TailscaleRaw {
                    installed: true,
                    state: "running".to_string(),
                    ip: ip.to_string(),
                    dns_name: String::new(),
                    hostname: String::new(),
                    online_peers: 0,
                };
            }
        }
        let installed = cli_exists || gui_installed;
        return TailscaleRaw {
            installed,
            state: if installed {
                "stopped".to_string()
            } else {
                "not_installed".to_string()
            },
            ip: String::new(),
            dns_name: String::new(),
            hostname: String::new(),
            online_peers: 0,
        };
    }

    #[cfg(not(target_os = "macos"))]
    {
        let mut cli_found = false;
        if let Some(cli) = find_standalone_tailscale_cli() {
            let mut cmd = Command::new(&cli);
            cmd.args(["status", "--json"]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            if let Ok(output) = cmd.output() {
                cli_found = true;
                if output.status.success() {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&output.stdout) {
                        let backend_state = v
                            .get("BackendState")
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        let self_node = v.get("Self");
                        let ts_ips = v
                            .get("TailscaleIPs")
                            .or_else(|| self_node.and_then(|s| s.get("TailscaleIPs")))
                            .and_then(|x| x.as_array());
                        let ipv4 = ts_ips
                            .and_then(|arr| {
                                arr.iter()
                                    .filter_map(|x| x.as_str())
                                    .find(|s| s.contains('.'))
                            })
                            .unwrap_or("")
                            .to_string();
                        let dns_name = self_node
                            .and_then(|s| s.get("DNSName"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .trim_end_matches('.')
                            .to_string();
                        let hostname = self_node
                            .and_then(|s| s.get("HostName"))
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let online_peers = v
                            .get("Peer")
                            .and_then(|p| p.as_object())
                            .map(|map| {
                                map.values()
                                    .filter(|p| {
                                        p.get("Online")
                                            .and_then(|b| b.as_bool())
                                            .unwrap_or(false)
                                    })
                                    .count()
                            })
                            .unwrap_or(0);

                        if backend_state == "Running" && !ipv4.is_empty() {
                            return TailscaleRaw {
                                installed: true,
                                state: "running".to_string(),
                                ip: ipv4,
                                dns_name,
                                hostname,
                                online_peers,
                            };
                        }
                        if matches!(
                            backend_state,
                            "NeedsLogin" | "NeedsMachineAuth" | "NoState"
                        ) {
                            return TailscaleRaw {
                                installed: true,
                                state: "needs_login".to_string(),
                                ip: String::new(),
                                dns_name: String::new(),
                                hostname,
                                online_peers: 0,
                            };
                        }
                        if backend_state == "Stopped" {
                            return TailscaleRaw {
                                installed: true,
                                state: "stopped".to_string(),
                                ip: String::new(),
                                dns_name: String::new(),
                                hostname,
                                online_peers: 0,
                            };
                        }
                    }
                }
            }
        }

        for (name, ip) in &ifaces {
            if name.to_ascii_lowercase().contains("tailscale") && is_tailscale_cgnat_ip(*ip) {
                return TailscaleRaw {
                    installed: true,
                    state: "running".to_string(),
                    ip: ip.to_string(),
                    dns_name: String::new(),
                    hostname: String::new(),
                    online_peers: 0,
                };
            }
        }

        let installed = cli_found || gui_installed;
        TailscaleRaw {
            installed,
            state: if installed {
                "stopped".to_string()
            } else {
                "not_installed".to_string()
            },
            ip: String::new(),
            dns_name: String::new(),
            hostname: String::new(),
            online_peers: 0,
        }
    }
}

pub fn get_tailscale_info(port: u16, force_refresh: bool) -> TailscaleInfo {
    let cache = TS_CACHE.get_or_init(|| Mutex::new(None));
    let raw = {
        let mut guard = cache.lock().unwrap();
        if !force_refresh {
            if let Some((ts, ref cached)) = *guard {
                if ts.elapsed() < TS_CACHE_TTL {
                    cached.clone()
                } else {
                    let fresh = probe_tailscale_raw();
                    *guard = Some((Instant::now(), fresh.clone()));
                    fresh
                }
            } else {
                let fresh = probe_tailscale_raw();
                *guard = Some((Instant::now(), fresh.clone()));
                fresh
            }
        } else {
            let fresh = probe_tailscale_raw();
            *guard = Some((Instant::now(), fresh.clone()));
            fresh
        }
    };

    let url = if !raw.ip.is_empty() {
        format!("http://{}:{port}", raw.ip)
    } else {
        String::new()
    };
    let magic_url = if !raw.dns_name.is_empty() {
        format!("http://{}:{port}", raw.dns_name)
    } else {
        String::new()
    };

    TailscaleInfo {
        installed: raw.installed,
        state: raw.state,
        ip: raw.ip,
        dns_name: raw.dns_name,
        hostname: raw.hostname,
        online_peers: raw.online_peers,
        url,
        magic_url,
        https_url: None,
        https_magic_url: None,
    }
}
