//! ZAO-03A device identity cryptography and pairing rate limiting.
//!
//! Pairing material is 32 CSPRNG bytes encoded as unpadded base64url (43
//! ASCII characters). Only SHA-256 hex hashes are persisted; plaintext claim
//! secrets and tokens exist only in the one-time response body/header.
//! Ed25519 public keys are raw 32-byte values; signatures are raw 64 bytes.
//! Weak/non-canonical keys are rejected before a device row is created.

use crate::client_contract::CLAIM_SECRET_HEADER;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::Rng;
use ring::signature::{ED25519, UnparsedPublicKey};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

pub const ACCESS_TTL_SECS: i64 = 15 * 60;
pub const REFRESH_TTL_SECS: i64 = 90 * 24 * 3600;
pub const PAIRING_TTL_SECS: i64 = 10 * 60;
pub const CHALLENGE_TTL_SECS: i64 = 5 * 60;
pub const ACCESS_TOKEN_PREFIX: &str = "zao_at_";
pub const REFRESH_TOKEN_PREFIX: &str = "zao_rt_";
pub const EXCHANGE_SIGNING_PREFIX: &str = "ZAO-DEVICE-EXCHANGE";

/// 32 bytes -> 43 chars, no padding.
pub fn b64url(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decode only canonical unpadded base64url. Re-encoding must produce the
/// exact input, which rejects padding, standard-alphabet and non-zero trailing
/// bits.
pub fn b64url_decode_exact(raw: &str) -> Option<Vec<u8>> {
    if raw.is_empty()
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(raw).ok()?;
    (b64url(&decoded) == raw).then_some(decoded)
}

fn random_32() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill(&mut bytes);
    bytes
}

/// One-time pairing code / claim secret / exchange challenge material.
pub fn generate_secret() -> String {
    b64url(&random_32())
}

pub fn secret_hash(secret: &str) -> String {
    zaobot_core::auth::hash_token(secret)
}

pub fn pairing_id() -> String {
    format!("pair_{}", generate_secret())
}

pub fn device_id() -> String {
    format!("dev_{}", generate_secret())
}

pub fn token_id() -> String {
    format!("tok_{}", generate_secret())
}

pub fn family_id() -> String {
    format!("fam_{}", generate_secret())
}

/// Access/refresh token plaintext; the caller keeps only this value and the
/// returned SHA-256 hash. Prefixes are part of the hashed string.
pub fn generate_device_token(prefix: &str) -> (String, String) {
    let plaintext = format!("{prefix}{}", generate_secret());
    let hash = zaobot_core::auth::hash_token(&plaintext);
    (plaintext, hash)
}

/// Validate the wire shape of a token before hashing it. SHA-256 makes any
/// accidental match impossible; this only rejects obviously malformed input
/// early and without touching the database.
pub fn token_shape_ok(token: &str, prefix: &str) -> bool {
    token
        .strip_prefix(prefix)
        .is_some_and(|body| body.len() == 43 && b64url_decode_exact(body).is_some())
}

/// Canonical lowercase UUID v4-ish shape: 8-4-4-4-12. The spec only requires
/// canonical formatting (no uppercase/URN/braces); the variant nibble is not
/// enforced because installs may legitimately use any UUID generator.
pub fn install_id_canonical(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (i, b) in bytes.iter().enumerate() {
        match i {
            8 | 13 | 18 | 23 => {
                if *b != b'-' {
                    return false;
                }
            }
            _ => {
                if !(b.is_ascii_digit() || (b'a'..=b'f').contains(b)) {
                    return false;
                }
            }
        }
    }
    true
}

/// Known small-order compressed Ed25519 points (libsodium list). A key equal
/// to any of these can never be a legitimate signing key.
const SMALL_ORDER_KEYS: [&str; 8] = [
    "0000000000000000000000000000000000000000000000000000000000000000",
    "0100000000000000000000000000000000000000000000000000000000000000",
    "ecffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "edffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "eeffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff7f",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a",
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05",
    "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac03fa",
];

/// Ed25519 compressed point must have canonical y < p (2^255-19) after
/// clearing the sign bit.
fn canonical_y(pk: &[u8; 32]) -> bool {
    let mut y = *pk;
    y[31] &= 0x7f;
    // p = 2^255 - 19, little-endian.
    let mut p = [0xffu8; 32];
    p[0] = 0xed;
    p[31] = 0x7f;
    for i in (0..32).rev() {
        if y[i] < p[i] {
            return true;
        }
        if y[i] > p[i] {
            return false;
        }
    }
    false
}

/// Parse a raw base64url Ed25519 public key (32 bytes). Rejects non-canonical
/// encoding, wrong length, all-zero/small-order keys and non-canonical points.
pub fn parse_public_key(raw: &str) -> Result<[u8; 32], String> {
    let decoded = b64url_decode_exact(raw).ok_or_else(|| "公钥不是规范 base64url".to_string())?;
    if decoded.len() != 32 {
        return Err("公钥必须是 32 字节 Ed25519 原始公钥".into());
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&decoded);
    let hex_key = hex::encode(key);
    if SMALL_ORDER_KEYS.contains(&hex_key.as_str()) {
        return Err("公钥是弱/小阶点，拒绝".into());
    }
    if !canonical_y(&key) {
        return Err("公钥点编码非规范，拒绝".into());
    }
    Ok(key)
}

pub fn public_key_fingerprint(key: &[u8; 32]) -> String {
    let digest = Sha256::digest(key);
    format!("sha256:{}", hex::encode(digest))
}

/// Raw 64-byte Ed25519 signature in canonical unpadded base64url.
pub fn parse_proof(raw: &str) -> Option<[u8; 64]> {
    let decoded = b64url_decode_exact(raw)?;
    if decoded.len() != 64 {
        return None;
    }
    let mut proof = [0u8; 64];
    proof.copy_from_slice(&decoded);
    Some(proof)
}

pub fn verify_ed25519(public_key: &[u8], message: &str, proof: &[u8; 64]) -> bool {
    if public_key.len() != 32 {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(message.as_bytes(), proof)
        .is_ok()
}

/// Exchange challenge is deterministic from material the server already
/// stores (claim secret hash + approval timestamp). This is what lets status
/// polling return the same 43-char plaintext repeatedly while the database
/// keeps only the SHA-256 hash: no plaintext column exists.
pub fn derive_exchange_challenge(
    pairing_id: &str,
    claim_secret_hash: &str,
    approved_at: i64,
    challenge_expires_at: i64,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ZAO-EXCHANGE-CHALLENGE-v1\n");
    hasher.update(pairing_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(claim_secret_hash.as_bytes());
    hasher.update(b"\n");
    hasher.update(approved_at.to_string().as_bytes());
    hasher.update(b"\n");
    hasher.update(challenge_expires_at.to_string().as_bytes());
    b64url(&hasher.finalize())
}

pub fn exchange_signing_message(pairing_id: &str, challenge: &str) -> String {
    format!("{EXCHANGE_SIGNING_PREFIX}\n{pairing_id}\n{challenge}")
}

pub fn claim_secret_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get(CLAIM_SECRET_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| v.len() == 43 && b64url_decode_exact(v).is_some())
        .map(str::to_string)
}

// ---------- pairing rate limiting ----------

const RATE_WINDOW_SECS: i64 = 10 * 60;
const RATE_MAX: usize = 20;
const RATE_MAX_KEYS: usize = 10_000;

/// In-memory sliding-window limiter keyed by real client IP (+ user where
/// known). Persistent per-pairing attempt caps live in SQLite; this guards
/// code guessing and pairing creation floods.
pub struct PairingRateLimiter {
    inner: Mutex<HashMap<String, VecDeque<i64>>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for PairingRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl PairingRateLimiter {
    pub fn new() -> Self {
        Self::with_clock(system_now)
    }

    pub fn with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        Self {
            inner: Mutex::new(HashMap::new()),
            clock: Arc::new(clock),
        }
    }

    /// Record one attempt. `Err(seconds)` means the caller should answer 429
    /// with `Retry-After`.
    pub fn check_and_record(&self, key: &str) -> Result<(), i64> {
        let now = (self.clock)();
        let cutoff = now - RATE_WINDOW_SECS;
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= RATE_MAX_KEYS && !map.contains_key(key) {
            map.retain(|_, window| window.back().is_some_and(|ts| *ts > cutoff));
            if map.len() >= RATE_MAX_KEYS
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, window)| window.back().copied().unwrap_or(0))
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        let entry = map.entry(key.to_string()).or_default();
        while entry.front().is_some_and(|ts| *ts <= cutoff) {
            entry.pop_front();
        }
        if entry.len() >= RATE_MAX {
            let oldest = entry.front().copied().unwrap_or(now);
            return Err((oldest + RATE_WINDOW_SECS - now).max(1));
        }
        entry.push_back(now);
        Ok(())
    }

    /// Test/maintenance hook: drop all windows.
    pub fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn system_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::Ed25519KeyPair;

    // RFC 8032 test vector #1: seed and matching public key.
    const TEST_SEED: &str = "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    const TEST_PUBLIC: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";

    fn fixed_keypair() -> (Ed25519KeyPair, [u8; 32]) {
        let seed = hex::decode(TEST_SEED).unwrap();
        let public = hex::decode(TEST_PUBLIC).unwrap();
        let pair = Ed25519KeyPair::from_seed_and_public_key(&seed, &public).unwrap();
        let mut key = [0u8; 32];
        key.copy_from_slice(&public);
        (pair, key)
    }

    #[test]
    fn device_ed25519_proof_verifies_correct_signature_only() {
        let (keypair, public) = fixed_keypair();
        let message = exchange_signing_message("pair_1", "challenge_1");
        let signature = keypair.sign(message.as_bytes());
        let proof = signature.as_ref().to_vec();
        assert_eq!(proof.len(), 64);
        let wire = b64url(&proof);
        let parsed = parse_proof(&wire).expect("64 字节 proof 必须可解析");
        assert!(verify_ed25519(&public, &message, &parsed));
        assert!(!verify_ed25519(
            &public,
            "ZAO-DEVICE-EXCHANGE\npair_1\nother",
            &parsed
        ));
        let mut wrong = parsed;
        wrong[0] ^= 1;
        assert!(!verify_ed25519(&public, &message, &wrong));
    }

    #[test]
    fn device_public_key_rejects_weak_noncanonical_and_wrong_length() {
        let (_, public) = fixed_keypair();
        let good = b64url(&public);
        assert!(parse_public_key(&good).is_ok());

        assert!(parse_public_key(&b64url(&[0u8; 32])).is_err(), "全零弱公钥");
        assert!(parse_public_key(&b64url(&[1u8; 31])).is_err(), "长度错误");
        assert!(parse_public_key(&format!("{good}=")).is_err(), "padding");
        let mut standard_alphabet = good.clone();
        standard_alphabet.replace_range(0..1, "+");
        assert!(
            parse_public_key(&standard_alphabet).is_err(),
            "标准 base64 字母表拒绝"
        );
        let noncanonical = {
            let mut y = [0xffu8; 32];
            y[0] = 0xed;
            y[31] = 0x7f;
            b64url(&y)
        };
        assert!(parse_public_key(&noncanonical).is_err(), "非规范点编码");
    }

    #[test]
    fn device_exchange_challenge_is_stable_base64url_43() {
        let a = derive_exchange_challenge("pair_a", "hash_a", 100, 400);
        let b = derive_exchange_challenge("pair_a", "hash_a", 100, 400);
        assert_eq!(a, b);
        assert_eq!(a.len(), 43);
        assert!(b64url_decode_exact(&a).is_some());
        let c = derive_exchange_challenge("pair_a", "hash_a", 101, 400);
        assert_ne!(a, c);
    }

    #[test]
    fn device_tokens_have_prefix_shape_and_hash_matches_core() {
        let (access, access_hash) = generate_device_token(ACCESS_TOKEN_PREFIX);
        assert!(access.starts_with("zao_at_"));
        assert!(token_shape_ok(&access, ACCESS_TOKEN_PREFIX));
        assert_eq!(access_hash, zaobot_core::auth::hash_token(&access));
        assert_eq!(access_hash.len(), 64);
        assert!(!token_shape_ok(&access, REFRESH_TOKEN_PREFIX));
        let (refresh, _) = generate_device_token(REFRESH_TOKEN_PREFIX);
        assert!(refresh.starts_with("zao_rt_"));
        assert!(token_shape_ok(&refresh, REFRESH_TOKEN_PREFIX));
        assert!(!token_shape_ok(&format!("{access}="), ACCESS_TOKEN_PREFIX));
    }

    #[test]
    fn device_install_id_requires_lowercase_canonical_uuid() {
        assert!(install_id_canonical("9f8e7d6c-5b4a-3210-9f8e-7d6c5b4a3210"));
        assert!(!install_id_canonical(
            "9F8E7D6C-5B4A-3210-9F8E-7D6C5B4A3210"
        ));
        assert!(!install_id_canonical(
            "{9f8e7d6c-5b4a-3210-9f8e-7d6c5b4a3210}"
        ));
        assert!(!install_id_canonical(
            "urn:uuid:9f8e7d6c-5b4a-3210-9f8e-7d6c5b4a3210"
        ));
        assert!(!install_id_canonical("9f8e7d6c5b4a32109f8e7d6c5b4a3210"));
    }

    #[test]
    fn device_pairing_rate_limiter_caps_window() {
        let clock = Arc::new(Mutex::new(1_000i64));
        let c = clock.clone();
        let limiter = PairingRateLimiter::with_clock(move || *c.lock().unwrap());
        for _ in 0..RATE_MAX {
            assert!(limiter.check_and_record("ip|user").is_ok());
        }
        let wait = limiter.check_and_record("ip|user").unwrap_err();
        assert!(wait > 0 && wait <= RATE_WINDOW_SECS);
        // Another key is independent.
        assert!(limiter.check_and_record("other").is_ok());
        // Window passes -> allowed again.
        *clock.lock().unwrap() += RATE_WINDOW_SECS + 1;
        assert!(limiter.check_and_record("ip|user").is_ok());
    }

    #[test]
    fn client_claim_secret_header_is_header_only_and_canonical() {
        let secret = generate_secret();
        let mut headers = axum::http::HeaderMap::new();
        assert!(claim_secret_from_headers(&headers).is_none());
        headers.insert(
            CLAIM_SECRET_HEADER,
            axum::http::HeaderValue::from_str(&secret).unwrap(),
        );
        assert_eq!(
            claim_secret_from_headers(&headers).as_deref(),
            Some(secret.as_str())
        );
        headers.insert(
            CLAIM_SECRET_HEADER,
            axum::http::HeaderValue::from_static("not-a-secret"),
        );
        assert!(claim_secret_from_headers(&headers).is_none());
    }
}
