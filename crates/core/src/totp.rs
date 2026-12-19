//! TOTP 两步验证的纯计算部分（RFC 6238 + RFC 4648 base32）。
//!
//! 这里不碰数据库、不碰 HTTP：只做「密钥 ↔ 文本」「时间 → 6 位码」
//! 「码是否有效」「恢复码生成与哈希」。
//!
//! 约定：
//! - HMAC-SHA1、6 位、30 秒步长，验证允许前后各一个窗口（±30 秒）
//! - base32 是 RFC 4648 的**小写无填充**变体；解码大小写不敏感，
//!   忽略空格与 `=` 填充
//! - 比较使用常量时间（逐字节异或后判零），不提前返回
//! - 恢复码 10 个、每个 10 位，字符集去掉 0/O/1/I；库里只存 SHA-256

use crate::auth::generate_token;
use hmac::{Hmac, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};

type HmacSha1 = Hmac<Sha1>;

/// RFC 4648 小写字母表。索引就是 5 bit 的值。
const BASE32_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

pub const CODE_DIGITS: u32 = 6;
pub const STEP_SECS: u64 = 30;
/// 恢复码数量与单个长度（任务书：10 个、每个 10 位）。
pub const RECOVERY_CODE_COUNT: usize = 10;
pub const RECOVERY_CODE_LEN: usize = 10;
/// 去掉易混的 0/O/1/I。32 个字符，正好整除 256，取模没有偏置。
const RECOVERY_CHARSET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// TOTP 密钥。`generate` 产出 20 字节随机数（RFC 4226 建议长度）。
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Vec<u8>);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // 密钥绝不进日志：tracing 的结构化字段会打印 Debug。
        f.write_str("Secret(已隐藏)")
    }
}

impl Secret {
    /// 20 字节随机密钥。随机源与 `auth::generate_token` 同一条（`rand::thread_rng`）。
    pub fn generate() -> Self {
        let mut bytes = [0u8; 20];
        rand::Rng::fill(&mut rand::thread_rng(), &mut bytes);
        Self(bytes.to_vec())
    }

    /// 从已解密的字节重建。管理接口解密 `totp_secret_enc` 后走这里。
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// RFC 4648 小写无填充。
    pub fn to_base32(&self) -> String {
        let mut out = String::with_capacity((self.0.len() * 8).div_ceil(5));
        let mut buffer: u32 = 0;
        let mut bits: u32 = 0;
        for &byte in &self.0 {
            buffer = (buffer << 8) | u32::from(byte);
            bits += 8;
            while bits >= 5 {
                bits -= 5;
                out.push(BASE32_ALPHABET[((buffer >> bits) & 31) as usize] as char);
            }
            buffer &= (1u32 << bits) - 1;
        }
        if bits > 0 {
            out.push(BASE32_ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
        }
        out
    }

    /// 大小写不敏感；忽略空格、制表/换行与 `=` 填充。其他字符一律拒绝。
    pub fn from_base32(s: &str) -> Result<Self, String> {
        let mut out = Vec::new();
        let mut buffer: u32 = 0;
        let mut bits: u32 = 0;
        for raw in s.chars() {
            if raw.is_whitespace() || raw == '=' {
                continue;
            }
            let c = raw.to_ascii_lowercase();
            let value = match c {
                'a'..='z' => c as u32 - u32::from(b'a'),
                '2'..='7' => 26 + (c as u32 - u32::from(b'2')),
                _ => return Err(format!("base32 里有非法字符 `{raw}`")),
            };
            buffer = (buffer << 5) | value;
            bits += 5;
            if bits >= 8 {
                bits -= 8;
                out.push((buffer >> bits) as u8);
                buffer &= (1u32 << bits) - 1;
            }
        }
        if out.is_empty() {
            return Err("base32 密钥为空".into());
        }
        Ok(Self(out))
    }
}

/// 常量时间比较：长度不同直接返回 false（长度本身不是秘密），
/// 长度相同时逐字节异或，全部走完再看结果。
fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// HOTP 的截断。`counter` 是 30 秒步号。
fn hotp(secret: &[u8], counter: u64) -> u32 {
    let mut mac = HmacSha1::new_from_slice(secret).expect("HMAC 接受任意长度密钥");
    mac.update(&counter.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let offset = (digest[19] & 0x0f) as usize;
    let binary = (u32::from(digest[offset] & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    binary % 10u32.pow(CODE_DIGITS)
}

/// 某个 unix 秒对应的 6 位码。前导零保留（返回值是字符串）。
pub fn code_at(secret: &Secret, now: u64) -> String {
    format!(
        "{:0width$}",
        hotp(&secret.0, now / STEP_SECS),
        width = CODE_DIGITS as usize
    )
}

/// 允许前后各一个窗口（±30 秒）。输入先 trim，必须是 6 位数字。
pub fn verify(secret: &Secret, code: &str, now: u64) -> bool {
    let code = code.trim();
    if code.len() != CODE_DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let step = (now / STEP_SECS) as i64;
    let mut ok = false;
    for delta in [-1i64, 0, 1] {
        let counter = step + delta;
        if counter < 0 {
            continue;
        }
        let expected = format!(
            "{:0width$}",
            hotp(&secret.0, counter as u64),
            width = CODE_DIGITS as usize
        );
        // 不 early-return：三个窗口都算完，时间差异不泄露命中的是哪一个。
        ok |= ct_eq(&expected, code);
    }
    ok
}

/// `otpauth://totp/ZaoBot:<user>?secret=<b32>&issuer=ZaoBot&digits=6&period=30`
///
/// 用户名按 RFC 3986 做最小的百分号编码；label 里的 `:` 保留（验证器按
/// 「issuer:account」解析，冒号本身不编码）。
pub fn otpauth_uri(secret: &Secret, username: &str) -> String {
    format!(
        "otpauth://totp/ZaoBot:{}?secret={}&issuer=ZaoBot&digits={CODE_DIGITS}&period={STEP_SECS}",
        percent_encode(username),
        secret.to_base32(),
    )
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// 10 个恢复码。随机源与 `generate_token` 相同（32 字节 → 32 个字符集索引，
/// 256 % 32 == 0，逐个字节取模无偏置）。
pub fn generate_recovery_codes(count: usize) -> Vec<String> {
    (0..count)
        .map(|_| {
            let bytes = hex::decode(generate_token()).expect("generate_token 是合法 hex");
            bytes
                .iter()
                .take(RECOVERY_CODE_LEN)
                .map(|b| RECOVERY_CHARSET[usize::from(*b) % RECOVERY_CHARSET.len()] as char)
                .collect()
        })
        .collect()
}

/// 恢复码规范形：trim 后转大写。生成与校验都走这里，用户输入小写也能用。
fn normalize_recovery_code(code: &str) -> String {
    code.trim().to_ascii_uppercase()
}

/// 库里只存这个：SHA-256 十六进制。
pub fn hash_recovery_code(code: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(normalize_recovery_code(code).as_bytes());
    hex::encode(hasher.finalize())
}

/// 任一哈希匹配则返回下标。常量时间比较每个哈希，不因命中提前退出。
pub fn match_recovery(hashes: &[String], code: &str) -> Option<usize> {
    let normalized = normalize_recovery_code(code);
    if normalized.is_empty() {
        return None;
    }
    let target = hash_recovery_code(&normalized);
    let mut found = None;
    for (i, stored) in hashes.iter().enumerate() {
        if ct_eq(stored, &target) && found.is_none() {
            found = Some(i);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secret_from_ascii(s: &str) -> Secret {
        Secret::from_bytes(s.as_bytes().to_vec())
    }

    // ---------- base32 ----------

    #[test]
    fn base32_matches_rfc4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "my"),
            ("fo", "mzxq"),
            ("foo", "mzxw6"),
            ("foob", "mzxw6yq"),
            ("fooba", "mzxw6ytb"),
            ("foobar", "mzxw6ytboi"),
            ("12345678901234567890", "gezdgnbvgy3tqojqgezdgnbvgy3tqojq"),
        ];
        for (plain, expected) in cases {
            let secret = secret_from_ascii(plain);
            assert_eq!(secret.to_base32(), expected, "编码 `{plain}` 不正确");
            // 空密钥在解码侧单独拒绝（见 base32_rejects_invalid_and_empty_input）。
            if !expected.is_empty() {
                assert_eq!(
                    Secret::from_base32(expected).unwrap(),
                    secret,
                    "解码 `{expected}` 不正确"
                );
            }
        }
    }

    #[test]
    fn base32_decode_is_lenient_about_case_space_and_padding() {
        let expected = Secret::from_base32("gezdgnbvgy3tqojqgezdgnbvgy3tqojq").unwrap();
        for variant in [
            "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
            "  gezd gnbv gy3t qojq gezd gnbv gy3t qojq  ",
            "gezdgnbvgy3tqojqgezdgnbvgy3tqojq====",
            "gezdgnbvgy3tqojq\ngezdgnbvgy3tqojq",
        ] {
            assert_eq!(
                Secret::from_base32(variant).unwrap(),
                expected,
                "变体 `{variant}` 应当被接受"
            );
        }
    }

    #[test]
    fn base32_rejects_invalid_and_empty_input() {
        for bad in ["mzxw6ytb0i", "mzxw6ytb1i", "abc!", "mzxw6 ytbi$"] {
            assert!(
                Secret::from_base32(bad).is_err(),
                "`{bad}` 含非法字符，应当被拒绝"
            );
        }
        assert!(Secret::from_base32("").is_err());
        assert!(Secret::from_base32("   === ").is_err());
    }

    #[test]
    fn generated_secret_is_20_bytes_and_32_characters() {
        let s = Secret::generate();
        assert_eq!(s.as_bytes().len(), 20);
        assert_eq!(s.to_base32().len(), 32, "160 bit / 5 = 32 字符");
        assert!(
            s.to_base32()
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
        assert_ne!(Secret::generate(), Secret::generate());
    }

    // ---------- TOTP ----------

    /// RFC 6238 附录 B 的 SHA1 向量。8 位值取后 6 位就是 6 位 TOTP。
    #[test]
    fn totp_matches_rfc6238_sha1_vectors() {
        let secret = secret_from_ascii("12345678901234567890");
        let cases = [
            (59u64, "287082"),
            (1_111_111_109, "081804"), // 前导零
            (1_111_111_111, "050471"),
            (1_234_567_890, "005924"),
            (2_000_000_000, "279037"),
            (20_000_000_000, "353130"),
        ];
        for (now, expected) in cases {
            assert_eq!(code_at(&secret, now), expected, "T={now} 的码不对");
        }
    }

    #[test]
    fn totp_accepts_one_window_before_and_after() {
        let secret = Secret::generate();
        let t = 1_000_000u64;
        let code = code_at(&secret, t);

        assert!(verify(&secret, &code, t));
        assert!(verify(&secret, &code, t + STEP_SECS), "下一个窗口仍应接受");
        assert!(verify(&secret, &code, t - STEP_SECS), "上一个窗口仍应接受");
        assert!(!verify(&secret, &code, t + 2 * STEP_SECS), "±60 秒必须拒绝");
        assert!(!verify(&secret, &code, t - 2 * STEP_SECS), "±60 秒必须拒绝");
    }

    #[test]
    fn totp_rejects_wrong_malformed_and_empty_codes() {
        let secret = Secret::generate();
        let now = 1_700_000_000u64;
        let code = code_at(&secret, now);
        let wrong = if code == "000000" { "111111" } else { "000000" };
        assert!(!verify(&secret, wrong, now));
        assert!(!verify(&secret, &code, now + 5 * STEP_SECS));

        for malformed in ["", "12345", "1234567", "abcdef", "12 34 56"] {
            assert!(!verify(&secret, malformed, now), "`{malformed}` 不该通过");
        }
        // 前后空白由 trim 处理
        assert!(verify(&secret, &format!("  {code}  "), now));
    }

    #[test]
    fn otpauth_uri_has_required_shape() {
        let secret = Secret::generate();
        let uri = otpauth_uri(&secret, "admin");
        assert!(uri.starts_with("otpauth://totp/ZaoBot:admin?secret="));
        assert!(uri.contains(&secret.to_base32()));
        assert!(uri.ends_with("&issuer=ZaoBot&digits=6&period=30"));
    }

    #[test]
    fn otpauth_uri_percent_encodes_username() {
        let secret = Secret::generate();
        let uri = otpauth_uri(&secret, "a b@c");
        assert!(uri.starts_with("otpauth://totp/ZaoBot:a%20b%40c?"), "{uri}");
    }

    // ---------- 恢复码 ----------

    #[test]
    fn recovery_codes_have_expected_count_length_and_charset() {
        let codes = generate_recovery_codes(RECOVERY_CODE_COUNT);
        assert_eq!(codes.len(), 10);
        for code in &codes {
            assert_eq!(code.len(), RECOVERY_CODE_LEN);
            assert!(
                code.bytes().all(|b| RECOVERY_CHARSET.contains(&b)),
                "`{code}` 含字符集外字符"
            );
            assert!(!code.contains(['0', 'O', '1', 'I']), "`{code}` 含易混字符");
        }
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), codes.len(), "恢复码不该重复");
    }

    #[test]
    fn recovery_hash_matches_once_then_is_gone() {
        let codes = generate_recovery_codes(3);
        let mut hashes: Vec<String> = codes.iter().map(|c| hash_recovery_code(c)).collect();

        let idx = match_recovery(&hashes, &codes[1]).expect("应当匹配");
        assert_eq!(idx, 1);
        hashes.remove(idx);
        assert!(
            match_recovery(&hashes, &codes[1]).is_none(),
            "用过即从数组移除，同一码不能再用"
        );
        assert!(match_recovery(&hashes, "ZZZZZZZZZZ").is_none());
    }

    #[test]
    fn recovery_code_is_case_insensitive_and_trimmed() {
        let code = generate_recovery_codes(1).pop().unwrap();
        let hashes = vec![hash_recovery_code(&code)];
        assert!(match_recovery(&hashes, &format!("  {}  ", code.to_lowercase())).is_some());
    }

    #[test]
    fn recovery_hash_is_sha256_hex() {
        let h = hash_recovery_code("ABCDE23456");
        assert_eq!(h.len(), 64);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(h, hash_recovery_code("abcde23456"));
    }
}
