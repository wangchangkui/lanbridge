use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose, SanType,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct TlsCertBundle {
    pub custom: bool,
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    pub ca_cert_path: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SanManifest {
    ips: Vec<String>,
    dns: Vec<String>,
    created_unix: u64,
}

fn collect_san_targets(extra_ips: &[String], extra_dns: &[String]) -> (Vec<String>, Vec<String>) {
    let mut ips = BTreeSet::new();
    let mut dns = BTreeSet::new();
    ips.insert("127.0.0.1".to_string());
    dns.insert("localhost".to_string());

    let host = gethostname::gethostname().to_string_lossy().trim().to_string();
    if !host.is_empty() && !host.contains(' ') {
        dns.insert(host.clone());
        if !host.contains('.') {
            dns.insert(format!("{host}.local"));
        }
    }

    for raw in extra_ips {
        let s = raw.trim();
        if s.parse::<IpAddr>().is_ok() {
            ips.insert(s.to_string());
        }
    }
    for raw in extra_dns {
        let s = raw.trim().trim_end_matches('.');
        if !s.is_empty() && !s.contains(' ') {
            dns.insert(s.to_string());
        }
    }
    (ips.into_iter().collect(), dns.into_iter().collect())
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

/// Ensure a persistent Local Root CA and an Apple/iOS-compliant (<=395 days) SAN leaf
/// certificate exist under `<data_dir>/tls/`. Prefers `custom.crt` + `custom.key` if present.
pub fn ensure_tls_certificates(
    data_dir: &Path,
    extra_ips: &[String],
    extra_dns: &[String],
) -> Result<TlsCertBundle, String> {
    let tls_dir = data_dir.join("tls");
    std::fs::create_dir_all(&tls_dir).map_err(|e| format!("创建 tls 目录失败: {e}"))?;

    let custom_cert = tls_dir.join("custom.crt");
    let custom_key = tls_dir.join("custom.key");
    if custom_cert.is_file() && custom_key.is_file() {
        return Ok(TlsCertBundle {
            custom: true,
            cert_path: custom_cert.clone(),
            key_path: custom_key,
            ca_cert_path: custom_cert,
        });
    }

    let ca_cert_path = tls_dir.join("lanbridge-root-ca.crt");
    let ca_key_path = tls_dir.join("lanbridge-root-ca.key");
    let leaf_cert_path = tls_dir.join("lanbridge-server.crt");
    let leaf_key_path = tls_dir.join("lanbridge-server.key");
    let manifest_path = tls_dir.join("san_manifest.json");

    let (target_ips, target_dns) = collect_san_targets(extra_ips, extra_dns);

    // Reuse existing leaf cert when all SANs are covered and cert is <350 days old.
    if ca_cert_path.is_file()
        && ca_key_path.is_file()
        && leaf_cert_path.is_file()
        && leaf_key_path.is_file()
        && manifest_path.is_file()
    {
        if let Ok(raw) = std::fs::read_to_string(&manifest_path) {
            if let Ok(m) = serde_json::from_str::<SanManifest>(&raw) {
                let age_days = now_secs().saturating_sub(m.created_unix) / 86400;
                let prev_ips: BTreeSet<&str> = m.ips.iter().map(|s| s.as_str()).collect();
                let prev_dns: BTreeSet<&str> = m.dns.iter().map(|s| s.as_str()).collect();
                let ips_ok = target_ips.iter().all(|s| prev_ips.contains(s.as_str()));
                let dns_ok = target_dns.iter().all(|s| prev_dns.contains(s.as_str()));
                if age_days < 350 && ips_ok && dns_ok {
                    return Ok(TlsCertBundle {
                        custom: false,
                        cert_path: leaf_cert_path,
                        key_path: leaf_key_path,
                        ca_cert_path,
                    });
                }
            }
        }
    }

    // Load or regenerate persistent 10-year Local Root CA
    let mut ca_params = CertificateParams::default();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::DigitalSignature, KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let hostname = gethostname::gethostname().to_string_lossy().to_string();
    let mut ca_dn = DistinguishedName::new();
    ca_dn.push(DnType::OrganizationName, "LanBridge Local Security");
    ca_dn.push(
        DnType::CommonName,
        format!("LanBridge Local Root CA ({})", if hostname.is_empty() { "Host" } else { &hostname }),
    );
    ca_params.distinguished_name = ca_dn;
    let now = time::OffsetDateTime::now_utc();
    ca_params.not_before = now - time::Duration::hours(2);
    ca_params.not_after = now + time::Duration::days(3650);

    let (ca_key, ca_cert) = match (
        std::fs::read_to_string(&ca_key_path),
        std::fs::read_to_string(&ca_cert_path),
    ) {
        (Ok(key_pem), Ok(_cert_pem)) => {
            if let Ok(kp) = KeyPair::from_pem(&key_pem) {
                match ca_params.clone().self_signed(&kp) {
                    Ok(cert) => (kp, cert),
                    Err(_) => {
                        let fresh = KeyPair::generate().map_err(|e| e.to_string())?;
                        let cert = ca_params.self_signed(&fresh).map_err(|e| e.to_string())?;
                        std::fs::write(&ca_key_path, fresh.serialize_pem()).map_err(|e| e.to_string())?;
                        std::fs::write(&ca_cert_path, cert.pem()).map_err(|e| e.to_string())?;
                        (fresh, cert)
                    }
                }
            } else {
                let fresh = KeyPair::generate().map_err(|e| e.to_string())?;
                let cert = ca_params.self_signed(&fresh).map_err(|e| e.to_string())?;
                std::fs::write(&ca_key_path, fresh.serialize_pem()).map_err(|e| e.to_string())?;
                std::fs::write(&ca_cert_path, cert.pem()).map_err(|e| e.to_string())?;
                (fresh, cert)
            }
        }
        _ => {
            let fresh = KeyPair::generate().map_err(|e| e.to_string())?;
            let cert = ca_params.self_signed(&fresh).map_err(|e| e.to_string())?;
            std::fs::write(&ca_key_path, fresh.serialize_pem()).map_err(|e| e.to_string())?;
            std::fs::write(&ca_cert_path, cert.pem()).map_err(|e| e.to_string())?;
            (fresh, cert)
        }
    };

    // Issue 395-day SAN leaf cert (strictly <= 398 days for Apple iOS/macOS Safari)
    let mut merged_ips: BTreeSet<String> = target_ips.into_iter().collect();
    let mut merged_dns: BTreeSet<String> = target_dns.into_iter().collect();
    if let Ok(raw) = std::fs::read_to_string(&manifest_path) {
        if let Ok(old) = serde_json::from_str::<SanManifest>(&raw) {
            for ip in old.ips.into_iter().rev().take(16) {
                if ip.parse::<IpAddr>().is_ok() {
                    merged_ips.insert(ip);
                }
            }
            for d in old.dns.into_iter().rev().take(12) {
                if !d.is_empty() && !d.contains(' ') {
                    merged_dns.insert(d);
                }
            }
        }
    }
    let final_ips: Vec<String> = merged_ips.into_iter().collect();
    let final_dns: Vec<String> = merged_dns.into_iter().collect();

    let primary_cn = final_ips
        .iter()
        .find(|ip| ip.as_str() != "127.0.0.1")
        .or_else(|| final_ips.first())
        .map(|s| s.as_str())
        .unwrap_or("localhost");

    let mut leaf_params = CertificateParams::default();
    let mut leaf_dn = DistinguishedName::new();
    leaf_dn.push(DnType::OrganizationName, "LanBridge");
    leaf_dn.push(DnType::CommonName, primary_cn);
    leaf_params.distinguished_name = leaf_dn;
    leaf_params.not_before = now - time::Duration::hours(2);
    leaf_params.not_after = now + time::Duration::days(395);
    leaf_params.key_usages = vec![
        KeyUsagePurpose::DigitalSignature,
        KeyUsagePurpose::KeyEncipherment,
    ];
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];

    let mut sans = Vec::new();
    for d in &final_dns {
        if let Ok(ia5) = d.clone().try_into() {
            sans.push(SanType::DnsName(ia5));
        }
    }
    for ip_s in &final_ips {
        if let Ok(addr) = ip_s.parse::<IpAddr>() {
            sans.push(SanType::IpAddress(addr));
        }
    }
    leaf_params.subject_alt_names = sans;

    let leaf_key = KeyPair::generate().map_err(|e| e.to_string())?;
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &ca_cert, &ca_key)
        .map_err(|e| e.to_string())?;

    std::fs::write(&leaf_key_path, leaf_key.serialize_pem()).map_err(|e| e.to_string())?;
    std::fs::write(&leaf_cert_path, leaf_cert.pem()).map_err(|e| e.to_string())?;
    let manifest = SanManifest {
        ips: final_ips,
        dns: final_dns,
        created_unix: now_secs(),
    };
    if let Ok(json) = serde_json::to_string_pretty(&manifest) {
        let _ = std::fs::write(&manifest_path, json);
    }

    Ok(TlsCertBundle {
        custom: false,
        cert_path: leaf_cert_path,
        key_path: leaf_key_path,
        ca_cert_path,
    })
}
