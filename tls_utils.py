import datetime
import ipaddress
import json
import os
import socket
import ssl
from typing import Any, Dict, List, Optional, Tuple


def _collect_san_targets(
    extra_ips: Optional[List[str]] = None,
    extra_dns: Optional[List[str]] = None,
) -> Tuple[List[str], List[str]]:
    ips = {"127.0.0.1"}
    dns_names = {"localhost"}

    try:
        host = socket.gethostname().strip()
        if host:
            dns_names.add(host)
            if "." not in host:
                dns_names.add(f"{host}.local")
    except Exception:
        pass

    for raw_ip in extra_ips or []:
        val = (raw_ip or "").strip()
        if not val:
            continue
        try:
            ipaddress.ip_address(val)
            ips.add(val)
        except ValueError:
            pass

    for raw_dns in extra_dns or []:
        val = (raw_dns or "").strip().rstrip(".")
        if val and " " not in val:
            dns_names.add(val)

    return sorted(ips), sorted(dns_names)


def ensure_tls_certificates(
    data_dir: str,
    extra_ips: Optional[List[str]] = None,
    extra_dns: Optional[List[str]] = None,
) -> Dict[str, Any]:
    """
    Ensure a persistent Local Root CA and an Apple/iOS-compliant (<=397 days) SAN leaf
    certificate exist under `<data_dir>/tls/`. If the user placed `custom.crt` + `custom.key`
    there (e.g. from `tailscale cert` or Let's Encrypt), those are preferred automatically.
    """
    tls_dir = os.path.join(data_dir, "tls")
    os.makedirs(tls_dir, exist_ok=True)

    custom_cert = os.path.join(tls_dir, "custom.crt")
    custom_key = os.path.join(tls_dir, "custom.key")
    if os.path.isfile(custom_cert) and os.path.isfile(custom_key):
        return {
            "ok": True,
            "custom": True,
            "cert_path": custom_cert,
            "key_path": custom_key,
            "ca_cert_path": custom_cert,
            "ips": extra_ips or [],
            "dns": extra_dns or [],
        }

    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import rsa
    from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

    ca_cert_path = os.path.join(tls_dir, "lanbridge-root-ca.crt")
    ca_key_path = os.path.join(tls_dir, "lanbridge-root-ca.key")
    leaf_cert_path = os.path.join(tls_dir, "lanbridge-server.crt")
    leaf_key_path = os.path.join(tls_dir, "lanbridge-server.key")
    manifest_path = os.path.join(tls_dir, "san_manifest.json")

    now_utc = datetime.datetime.now(datetime.timezone.utc)

    # 1. Load or create persistent 10-year Local Root CA
    ca_key = None
    ca_cert = None
    if os.path.isfile(ca_cert_path) and os.path.isfile(ca_key_path):
        try:
            with open(ca_key_path, "rb") as f:
                ca_key = serialization.load_pem_private_key(f.read(), password=None)
            with open(ca_cert_path, "rb") as f:
                ca_cert = x509.load_pem_x509_certificate(f.read())
            exp = getattr(ca_cert, "not_valid_after_utc", None)
            if exp is not None and exp < now_utc + datetime.timedelta(days=30):
                ca_cert = None
        except Exception:
            ca_key = None
            ca_cert = None

    if ca_key is None or ca_cert is None:
        ca_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        hostname = socket.gethostname() or "Host"
        ca_subject = x509.Name(
            [
                x509.NameAttribute(NameOID.ORGANIZATION_NAME, "LanBridge Local Security"),
                x509.NameAttribute(NameOID.COMMON_NAME, f"LanBridge Local Root CA ({hostname})"),
            ]
        )
        ca_cert = (
            x509.CertificateBuilder()
            .subject_name(ca_subject)
            .issuer_name(ca_subject)
            .public_key(ca_key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now_utc - datetime.timedelta(hours=2))
            .not_valid_after(now_utc + datetime.timedelta(days=3650))
            .add_extension(x509.BasicConstraints(ca=True, path_length=0), critical=True)
            .add_extension(
                x509.KeyUsage(
                    digital_signature=True,
                    content_commitment=False,
                    key_encipherment=False,
                    data_encipherment=False,
                    key_agreement=False,
                    key_cert_sign=True,
                    crl_sign=True,
                    encipher_only=False,
                    decipher_only=False,
                ),
                critical=True,
            )
            .add_extension(
                x509.SubjectKeyIdentifier.from_public_key(ca_key.public_key()),
                critical=False,
            )
            .sign(private_key=ca_key, algorithm=hashes.SHA256())
        )
        with open(ca_key_path, "wb") as f:
            f.write(
                ca_key.private_bytes(
                    encoding=serialization.Encoding.PEM,
                    format=serialization.PrivateFormat.TraditionalOpenSSL,
                    encryption_algorithm=serialization.NoEncryption(),
                )
            )
        with open(ca_cert_path, "wb") as f:
            f.write(ca_cert.public_bytes(serialization.Encoding.PEM))

    # 2. Check if existing leaf certificate already covers all current LAN & Tailscale SANs
    target_ips, target_dns = _collect_san_targets(extra_ips, extra_dns)
    reuse_leaf = False
    if (
        os.path.isfile(leaf_cert_path)
        and os.path.isfile(leaf_key_path)
        and os.path.isfile(manifest_path)
    ):
        try:
            with open(manifest_path, "r", encoding="utf-8") as f:
                manifest = json.load(f)
            prev_ips = set(manifest.get("ips") or [])
            prev_dns = set(manifest.get("dns") or [])
            with open(leaf_cert_path, "rb") as f:
                existing_leaf = x509.load_pem_x509_certificate(f.read())
            exp = getattr(existing_leaf, "not_valid_after_utc", None)
            valid_time = exp is None or exp > (now_utc + datetime.timedelta(days=20))
            if valid_time and set(target_ips).issubset(prev_ips) and set(target_dns).issubset(prev_dns):
                reuse_leaf = True
                target_ips = sorted(prev_ips)
                target_dns = sorted(prev_dns)
        except Exception:
            reuse_leaf = False

    if not reuse_leaf:
        # Merge with previously known SANs so moving between home/office Wi-Fi stays valid
        merged_ips = set(target_ips)
        merged_dns = set(target_dns)
        if os.path.isfile(manifest_path):
            try:
                with open(manifest_path, "r", encoding="utf-8") as f:
                    old_m = json.load(f)
                for ip_s in (old_m.get("ips") or [])[-16:]:
                    try:
                        ipaddress.ip_address(ip_s)
                        merged_ips.add(ip_s)
                    except ValueError:
                        pass
                for d_s in (old_m.get("dns") or [])[-12:]:
                    if d_s and " " not in d_s:
                        merged_dns.add(d_s)
            except Exception:
                pass

        target_ips = sorted(merged_ips)
        target_dns = sorted(merged_dns)

        leaf_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
        primary_cn = target_ips[0] if target_ips else "localhost"
        for ip_cand in target_ips:
            if ip_cand != "127.0.0.1":
                primary_cn = ip_cand
                break

        leaf_subject = x509.Name(
            [
                x509.NameAttribute(NameOID.ORGANIZATION_NAME, "LanBridge"),
                x509.NameAttribute(NameOID.COMMON_NAME, primary_cn),
            ]
        )

        san_entries: List[x509.GeneralName] = [x509.DNSName(d) for d in target_dns]
        for ip_str in target_ips:
            san_entries.append(x509.IPAddress(ipaddress.ip_address(ip_str)))

        # 395-day validity complies strictly with Apple iOS/macOS 398-day TLS policy
        leaf_cert = (
            x509.CertificateBuilder()
            .subject_name(leaf_subject)
            .issuer_name(ca_cert.subject)
            .public_key(leaf_key.public_key())
            .serial_number(x509.random_serial_number())
            .not_valid_before(now_utc - datetime.timedelta(hours=2))
            .not_valid_after(now_utc + datetime.timedelta(days=395))
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), critical=True)
            .add_extension(x509.SubjectAlternativeName(san_entries), critical=False)
            .add_extension(
                x509.KeyUsage(
                    digital_signature=True,
                    content_commitment=False,
                    key_encipherment=True,
                    data_encipherment=False,
                    key_agreement=False,
                    key_cert_sign=False,
                    crl_sign=False,
                    encipher_only=False,
                    decipher_only=False,
                ),
                critical=True,
            )
            .add_extension(
                x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]),
                critical=False,
            )
            .add_extension(
                x509.AuthorityKeyIdentifier.from_issuer_public_key(ca_key.public_key()),
                critical=False,
            )
            .sign(private_key=ca_key, algorithm=hashes.SHA256())
        )

        with open(leaf_key_path, "wb") as f:
            f.write(
                leaf_key.private_bytes(
                    encoding=serialization.Encoding.PEM,
                    format=serialization.PrivateFormat.TraditionalOpenSSL,
                    encryption_algorithm=serialization.NoEncryption(),
                )
            )
        # Write full chain (leaf + root CA)
        with open(leaf_cert_path, "wb") as f:
            f.write(leaf_cert.public_bytes(serialization.Encoding.PEM))
            f.write(ca_cert.public_bytes(serialization.Encoding.PEM))

        with open(manifest_path, "w", encoding="utf-8") as f:
            json.dump({"ips": target_ips, "dns": target_dns}, f, ensure_ascii=False, indent=2)

    return {
        "ok": True,
        "custom": False,
        "cert_path": leaf_cert_path,
        "key_path": leaf_key_path,
        "ca_cert_path": ca_cert_path,
        "ips": target_ips,
        "dns": target_dns,
    }


def build_server_ssl_context(
    data_dir: str,
    extra_ips: Optional[List[str]] = None,
    extra_dns: Optional[List[str]] = None,
) -> Tuple[Optional[ssl.SSLContext], Dict[str, Any]]:
    try:
        meta = ensure_tls_certificates(data_dir, extra_ips=extra_ips, extra_dns=extra_dns)
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.minimum_version = ssl.TLSVersion.TLSv1_2
        ctx.load_cert_chain(certfile=meta["cert_path"], keyfile=meta["key_path"])
        return ctx, meta
    except Exception as exc:
        return None, {"ok": False, "error": str(exc)}
