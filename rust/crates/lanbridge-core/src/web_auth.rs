use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::http::{header, HeaderMap};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::db::Database;

type HmacSha256 = Hmac<Sha256>;

pub const WEB_AUTH_COOKIE_NAME: &str = "lanbridge_auth";
pub const WEB_AUTH_HEADER_NAME: &str = "x-lanbridge-web-auth";
pub const WEB_AUTH_VERIFIER_DB_KEY: &str = "web_access_password_verifier";

const WEB_AUTH_EPOCH_DB_KEY: &str = "web_auth_epoch";
const WEB_AUTH_REVOKED_DB_KEY: &str = "web_auth_revoked_json";
const DEFAULT_PASSWORD_ROUNDS: u32 = 10_000;
const MAX_REVOKED_NONCES: usize = 512;

const MAX_FAILED_ATTEMPTS_PER_WINDOW: usize = 8;
const RATE_LIMIT_WINDOW_SECS: f64 = 60.0;
const SESSION_REMEMBER_SECS: i64 = 7 * 24 * 3600;
const SESSION_EPHEMERAL_SECS: i64 = 24 * 3600;

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64
}

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn derive_password_digest(salt: &[u8], password: &str, rounds: u32) -> [u8; 32] {
    let mut state = [0u8; 32];
    let mut h0 = Sha256::new();
    h0.update(salt);
    h0.update(b":");
    h0.update(password.as_bytes());
    state.copy_from_slice(&h0.finalize());

    for r in 0..rounds {
        let mut h = Sha256::new();
        h.update(state);
        h.update(r.to_le_bytes());
        h.update(salt);
        h.update(password.as_bytes());
        state.copy_from_slice(&h.finalize());
    }
    state
}

#[derive(Clone)]
struct PasswordVerifier {
    salt: Vec<u8>,
    rounds: u32,
    expected_digest: [u8; 32],
    fingerprint: String,
}

impl PasswordVerifier {
    /// Parses stored SQLite verifier format: `v1$<rounds>$<salt_hex>$<digest_hex>`
    fn parse_stored(raw: &str) -> Option<Self> {
        let parts: Vec<&str> = raw.trim().split('$').collect();
        if parts.len() != 4 || parts[0] != "v1" {
            return None;
        }
        let rounds = parts[1].parse::<u32>().ok().filter(|r| (100..=500_000).contains(r))?;
        let salt = hex::decode(parts[2]).ok().filter(|b| b.len() >= 8 && b.len() <= 64)?;
        let digest_vec = hex::decode(parts[3]).ok().filter(|b| b.len() == 32)?;
        let mut expected_digest = [0u8; 32];
        expected_digest.copy_from_slice(&digest_vec);
        let fingerprint = hex::encode(&expected_digest[..8]);
        Some(Self {
            salt,
            rounds,
            expected_digest,
            fingerprint,
        })
    }

    fn encode_stored(&self) -> String {
        format!(
            "v1${}${}${}",
            self.rounds,
            hex::encode(&self.salt),
            hex::encode(self.expected_digest)
        )
    }

    fn generate_random(password: &str, rounds: u32) -> Self {
        let mut salt = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut salt);
        let expected_digest = derive_password_digest(&salt, password, rounds);
        let fingerprint = hex::encode(&expected_digest[..8]);
        Self {
            salt: salt.to_vec(),
            rounds,
            expected_digest,
            fingerprint,
        }
    }
}

#[derive(Clone)]
pub struct WebAuthService {
    db: Database,
    secret: Vec<u8>,
    epoch: Arc<AtomicU64>,
    revoked_nonces: Arc<Mutex<HashMap<String, i64>>>,
    verifier: Arc<Mutex<Option<PasswordVerifier>>>,
    failed_attempts: Arc<Mutex<HashMap<String, Vec<f64>>>>,
}

impl WebAuthService {
    pub fn new(db: &Database) -> Self {
        let init_epoch = db
            .get_kv(WEB_AUTH_EPOCH_DB_KEY, "1")
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|v| *v >= 1)
            .unwrap_or(1);
        let now = now_unix();
        let mut revoked: HashMap<String, i64> =
            serde_json::from_str(&db.get_kv(WEB_AUTH_REVOKED_DB_KEY, "{}")).unwrap_or_default();
        revoked.retain(|_, exp| *exp >= now);

        let stored_verifier = db.get_kv(WEB_AUTH_VERIFIER_DB_KEY, "");
        let parsed_verifier = PasswordVerifier::parse_stored(&stored_verifier);

        Self {
            db: db.clone(),
            secret: db.get_or_create_web_auth_secret(),
            epoch: Arc::new(AtomicU64::new(init_epoch)),
            revoked_nonces: Arc::new(Mutex::new(revoked)),
            verifier: Arc::new(Mutex::new(parsed_verifier)),
            failed_attempts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.verifier.lock().unwrap().is_some()
    }

    /// Configures or updates the local web access password (persisted as a randomly salted hash in SQLite)
    /// and immediately rotates the session epoch so previous sessions must re-authenticate.
    pub fn set_password(&self, password: &str) -> Result<(), String> {
        let char_count = password.chars().count();
        if char_count < 4 {
            return Err("网页访问密码长度至少为 4 位".to_string());
        }
        if password.len() > 128 {
            return Err("网页访问密码过长（不超过 128 字节）".to_string());
        }
        let v = PasswordVerifier::generate_random(password, DEFAULT_PASSWORD_ROUNDS);
        self.db
            .set_kv(WEB_AUTH_VERIFIER_DB_KEY, &v.encode_stored());
        *self.verifier.lock().unwrap() = Some(v);
        self.revoke_all_sessions();
        Ok(())
    }

    /// Disables the web access password gate and clears the stored verifier from SQLite.
    pub fn clear_password(&self) {
        self.db.set_kv(WEB_AUTH_VERIFIER_DB_KEY, "");
        *self.verifier.lock().unwrap() = None;
        self.revoke_all_sessions();
    }

    /// Fast in-memory password override for integration tests.
    pub fn set_custom_password(&self, password: &str) {
        let v = PasswordVerifier::generate_random(password, 1_000);
        self.db
            .set_kv(WEB_AUTH_VERIFIER_DB_KEY, &v.encode_stored());
        *self.verifier.lock().unwrap() = Some(v);
        self.revoke_all_sessions();
    }

    pub fn revoke_all_sessions(&self) {
        let next_epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.db
            .set_kv(WEB_AUTH_EPOCH_DB_KEY, &next_epoch.to_string());
        let mut rev = self.revoked_nonces.lock().unwrap();
        rev.clear();
        self.db.set_kv(WEB_AUTH_REVOKED_DB_KEY, "{}");
        self.failed_attempts.lock().unwrap().clear();
    }

    pub fn check_rate_limit(&self, client_key: &str) -> Result<(), u64> {
        let now = now_f64();
        let mut map = self.failed_attempts.lock().unwrap();
        let list = map.entry(client_key.to_string()).or_default();
        list.retain(|ts| now - *ts < RATE_LIMIT_WINDOW_SECS);
        if list.len() >= MAX_FAILED_ATTEMPTS_PER_WINDOW {
            let oldest = list.first().copied().unwrap_or(now);
            let wait = (RATE_LIMIT_WINDOW_SECS - (now - oldest)).ceil().max(1.0) as u64;
            return Err(wait);
        }
        Ok(())
    }

    pub fn record_failure(&self, client_key: &str) {
        let now = now_f64();
        let mut map = self.failed_attempts.lock().unwrap();
        let list = map.entry(client_key.to_string()).or_default();
        list.retain(|ts| now - *ts < RATE_LIMIT_WINDOW_SECS);
        list.push(now);
    }

    pub fn clear_failures(&self, client_key: &str) {
        let mut map = self.failed_attempts.lock().unwrap();
        map.remove(client_key);
    }

    pub fn verify_password(&self, password: &str) -> bool {
        if password.is_empty() || password.len() > 256 {
            return false;
        }
        let Some(v) = self.verifier.lock().unwrap().clone() else {
            return true;
        };
        let candidate = derive_password_digest(&v.salt, password, v.rounds);
        constant_time_eq(&candidate, &v.expected_digest)
    }

    fn current_fingerprint(&self) -> String {
        self.verifier
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v.fingerprint.clone())
            .unwrap_or_else(|| "open".to_string())
    }

    fn sign_payload(&self, payload: &str) -> [u8; 32] {
        let mut mac =
            HmacSha256::new_from_slice(&self.secret).expect("HMAC accepts arbitrary key size");
        mac.update(payload.as_bytes());
        let out = mac.finalize().into_bytes();
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&out);
        arr
    }

    pub fn issue_session_token(&self, remember: bool) -> (String, i64, Option<i64>) {
        let iat = now_unix();
        let ttl = if remember {
            SESSION_REMEMBER_SECS
        } else {
            SESSION_EPHEMERAL_SECS
        };
        let exp = iat + ttl;
        let epoch = self.epoch.load(Ordering::Acquire);
        let mut nonce_raw = [0u8; 8];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut nonce_raw);
        let nonce = hex::encode(nonce_raw);
        let fp = self.current_fingerprint();
        let payload = format!("lanbridge-web-session:v2:{epoch}:{iat}:{exp}:{nonce}:{fp}");
        let sig = hex::encode(self.sign_payload(&payload));
        let token = format!("v2.{epoch}.{iat}.{exp}.{nonce}.{sig}");
        let max_age = if remember { Some(ttl) } else { None };
        (token, exp, max_age)
    }

    pub fn build_set_cookie_header(token: &str, max_age: Option<i64>, secure: bool) -> String {
        let sec_attr = if secure { "; Secure" } else { "" };
        match max_age {
            Some(age) => format!(
                "{WEB_AUTH_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={age}{sec_attr}"
            ),
            None => {
                format!("{WEB_AUTH_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax{sec_attr}")
            }
        }
    }

    pub fn build_clear_cookie_header(secure: bool) -> String {
        let sec_attr = if secure { "; Secure" } else { "" };
        format!("{WEB_AUTH_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{sec_attr}")
    }

    fn parse_verified_claims(&self, token: &str) -> Option<(String, i64)> {
        let parts: Vec<&str> = token.trim().split('.').collect();
        if parts.len() != 6 || parts[0] != "v2" {
            return None;
        }
        let token_epoch = parts[1].parse::<u64>().ok()?;
        if token_epoch != self.epoch.load(Ordering::Acquire) {
            return None;
        }
        let iat = parts[2].parse::<i64>().ok()?;
        let exp = parts[3].parse::<i64>().ok()?;
        let nonce = parts[4];
        if nonce.is_empty() || nonce.len() > 64 {
            return None;
        }
        let sig_bytes = hex::decode(parts[5]).ok()?;
        if sig_bytes.len() != 32 {
            return None;
        }
        let now = now_unix();
        if now > exp || iat > now + 120 {
            return None;
        }
        {
            let rev = self.revoked_nonces.lock().unwrap();
            if rev.contains_key(nonce) {
                return None;
            }
        }
        let fp = self.current_fingerprint();
        let payload = format!("lanbridge-web-session:v2:{token_epoch}:{iat}:{exp}:{nonce}:{fp}");
        let expected = self.sign_payload(&payload);
        if !constant_time_eq(&sig_bytes, &expected) {
            return None;
        }
        Some((nonce.to_string(), exp))
    }

    pub fn verify_token(&self, token: &str) -> bool {
        self.parse_verified_claims(token).is_some()
    }

    pub fn revoke_request_token(&self, headers: &HeaderMap, all_devices: bool) {
        if all_devices {
            self.revoke_all_sessions();
            return;
        }

        let Some(token) = Self::extract_token(headers) else {
            return;
        };
        let Some((nonce, exp)) = self.parse_verified_claims(&token) else {
            return;
        };
        let now = now_unix();
        let serialized = {
            let mut rev = self.revoked_nonces.lock().unwrap();
            rev.retain(|_, e| *e >= now);
            if rev.len() >= MAX_REVOKED_NONCES {
                if let Some(oldest_key) = rev
                    .iter()
                    .min_by_key(|(_, e)| **e)
                    .map(|(k, _)| k.clone())
                {
                    rev.remove(&oldest_key);
                }
            }
            rev.insert(nonce, exp);
            serde_json::to_string(&*rev).unwrap_or_else(|_| "{}".to_string())
        };
        self.db.set_kv(WEB_AUTH_REVOKED_DB_KEY, &serialized);
    }

    pub fn extract_token(headers: &HeaderMap) -> Option<String> {
        for val in headers.get_all(header::COOKIE) {
            let Ok(raw) = val.to_str() else {
                continue;
            };
            for seg in raw.split(';') {
                let trimmed = seg.trim();
                if let Some(rest) = trimmed.strip_prefix(WEB_AUTH_COOKIE_NAME) {
                    if let Some(v) = rest.strip_prefix('=') {
                        let clean = v.trim().trim_matches('"');
                        if !clean.is_empty() {
                            return Some(clean.to_string());
                        }
                    }
                }
            }
        }
        if let Some(hdr) = headers
            .get(WEB_AUTH_HEADER_NAME)
            .and_then(|v| v.to_str().ok())
        {
            let clean = hdr.trim();
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
        None
    }

    pub fn is_authenticated(&self, headers: &HeaderMap) -> bool {
        if !self.is_enabled() {
            return true;
        }
        Self::extract_token(headers)
            .map(|tok| self.verify_token(&tok))
            .unwrap_or(false)
    }
}
