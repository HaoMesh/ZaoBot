use crate::error::{CoreError, Result};
use argon2::Argon2;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use rand::Rng;
use sha2::{Digest, Sha256};

/// Argon2id 默认参数（m=19456 KiB, t=2, p=1）。
/// 面板登录频率极低，宁可贵一点也不要弱参数。
pub fn hash_password(password: &str) -> Result<String> {
    let mut salt_bytes = [0u8; 16];
    rand::thread_rng().fill(&mut salt_bytes);
    let salt = SaltString::encode_b64(&salt_bytes).map_err(|_| CoreError::Hash)?;
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|_| CoreError::Hash)
}

pub fn verify_password(password: &str, stored_hash: &str) -> bool {
    match PasswordHash::new(stored_hash) {
        Ok(parsed) => Argon2::default()
            .verify_password(password.as_bytes(), &parsed)
            .is_ok(),
        Err(_) => false,
    }
}

/// 去掉 0/O/1/l/I 等易混字符，方便用户抄初始密码。
const CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";

pub fn generate_password(len: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| CHARSET[rng.gen_range(0..CHARSET.len())] as char)
        .collect()
}

/// 会话令牌：32 字节随机数，hex 编码后 64 字符。
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill(&mut bytes);
    hex::encode(bytes)
}

/// 库里只存令牌的 SHA-256。数据库泄露也拿不到可用 cookie。
pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

/// 最低密码要求。面板是 root 入口，八位是底线不是目标。
pub fn validate_password_strength(password: &str) -> Result<()> {
    if password.chars().count() < 8 {
        return Err(CoreError::Invalid("密码至少 8 位".into()));
    }
    if password.chars().count() > 128 {
        return Err(CoreError::Invalid("密码不能超过 128 位".into()));
    }
    if password.trim() != password {
        return Err(CoreError::Invalid("密码首尾不能有空格".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_and_verify_roundtrip() {
        let h = hash_password("S3cret-Pass").unwrap();
        assert!(verify_password("S3cret-Pass", &h));
        assert!(!verify_password("wrong", &h));
    }

    #[test]
    fn same_password_gets_different_salt() {
        let a = hash_password("same").unwrap();
        let b = hash_password("same").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn token_hash_is_stable_and_short_on_collision() {
        let t = generate_token();
        assert_eq!(t.len(), 64);
        assert_eq!(hash_token(&t), hash_token(&t));
        assert_ne!(hash_token(&t), hash_token(&generate_token()));
    }

    #[test]
    fn rejects_weak_password() {
        assert!(validate_password_strength("1234567").is_err());
        assert!(validate_password_strength(" 12345678").is_err());
        assert!(validate_password_strength("12345678").is_ok());
    }

    #[test]
    fn generated_password_has_no_ambiguous_chars() {
        for _ in 0..20 {
            let p = generate_password(16);
            assert_eq!(p.len(), 16);
            assert!(!p.contains(['0', 'O', '1', 'l', 'I']));
        }
    }
}
