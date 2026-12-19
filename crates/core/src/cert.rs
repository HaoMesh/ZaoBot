//! 证书读取：用 `openssl` 命令行解析 PEM，不引 x509 依赖树。
//!
//! 目标发行版上 nginx / certbot 都依赖 openssl，命令必然存在。代价是每次
//! 校验起一两个进程（几十毫秒）——证书操作不是高频，这个代价可以接受。
//!
//! 所有函数都把 PEM 写到 0600 临时文件再交给 openssl；临时文件由 [`TempPem`]
//! 的 `Drop` 删除，成功、失败、提前返回都会清掉。调用方可以指定临时目录
//! （面板用 `<data_dir>/certs/.tmp/`），[`inspect_cert`] 等便捷入口用系统
//! 临时目录。
//!
//! **私钥内容不进入返回值以外的任何地方**：`CertInfo` 只带公钥文本，
//! 调用方拿它做配对比较，不会把私钥写进日志或响应。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

/// 从证书里读出来的字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertInfo {
    /// 第一个 DNS SAN；没有 SAN 时回退到 CN。
    pub domain: String,
    pub not_before: i64,
    pub not_after: i64,
    /// SHA-256，大写、冒号分隔。
    pub fingerprint: String,
    /// SubjectPublicKeyInfo PEM；与 `openssl pkey -pubout` 的输出逐字节可比。
    pub public_key_pem: String,
}

/// 解析证书。临时文件写进系统临时目录。
pub fn inspect_cert(pem: &str) -> Result<CertInfo, String> {
    inspect_cert_in(pem, &std::env::temp_dir())
}

/// 解析证书，临时文件写进 `temp_dir`（不存在会创建，目录 0700、文件 0600）。
pub fn inspect_cert_in(pem: &str, temp_dir: &Path) -> Result<CertInfo, String> {
    let file = TempPem::new(temp_dir, "cert", pem)?;
    let path = file.path().to_string_lossy().to_string();

    let out = run_openssl(&[
        "x509",
        "-noout",
        "-subject",
        "-startdate",
        "-enddate",
        "-fingerprint",
        "-sha256",
        "-pubkey",
        "-in",
        &path,
    ])?;
    if !out.status.success() {
        return Err(first_line(&out.stderr, &out.stdout));
    }
    let text = String::from_utf8_lossy(&out.stdout);

    let mut subject = String::new();
    let mut not_before = None;
    let mut not_after = None;
    let mut fingerprint = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("subject=") {
            subject = v.to_string();
        } else if let Some(v) = line.strip_prefix("notBefore=") {
            not_before = Some(parse_openssl_time(v)?);
        } else if let Some(v) = line.strip_prefix("notAfter=") {
            not_after = Some(parse_openssl_time(v)?);
        } else if let Some((_, v)) = line.split_once("Fingerprint=") {
            fingerprint = Some(normalize_fingerprint(v));
        }
    }

    let Some(not_before) = not_before else {
        return Err("openssl 输出里没有 notBefore".to_string());
    };
    let Some(not_after) = not_after else {
        return Err("openssl 输出里没有 notAfter".to_string());
    };
    let fingerprint = fingerprint.ok_or_else(|| "openssl 输出里没有指纹".to_string())?;
    let public_key_pem =
        extract_public_key(&text).ok_or_else(|| "openssl 输出里没有公钥（-pubkey）".to_string())?;

    // SAN 单独一条命令：没有扩展时 openssl 会打印 "No extensions in certificate"，
    // 不能让它影响主体字段的解析。
    let san_text = run_openssl(&["x509", "-noout", "-ext", "subjectAltName", "-in", &path])
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();

    let domain = first_dns(&san_text)
        .or_else(|| cn_from_subject(&subject))
        .ok_or_else(|| "证书里没有 DNS SAN 或 CN，无法确定域名".to_string())?;

    Ok(CertInfo {
        domain,
        not_before,
        not_after,
        fingerprint,
        public_key_pem,
    })
}

/// 私钥是否与证书配对。临时文件写进系统临时目录。
pub fn inspect_key_pem_matches(cert: &CertInfo, key_pem: &str) -> Result<bool, String> {
    inspect_key_pem_matches_in(cert, key_pem, &std::env::temp_dir())
}

/// 私钥是否与证书配对；临时文件写进 `temp_dir`。
pub fn inspect_key_pem_matches_in(
    cert: &CertInfo,
    key_pem: &str,
    temp_dir: &Path,
) -> Result<bool, String> {
    let file = TempPem::new(temp_dir, "key", key_pem)?;
    let path = file.path().to_string_lossy().to_string();
    let out = run_openssl(&["pkey", "-pubout", "-in", &path])?;
    if !out.status.success() {
        return Err(first_line(&out.stderr, &out.stdout));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let key_pub =
        extract_public_key(&text).ok_or_else(|| "openssl pkey 没有输出公钥".to_string())?;
    Ok(normalize_pem(&key_pub) == normalize_pem(&cert.public_key_pem))
}

/// 验证证书链（`openssl verify`）。通过返回 `None`，失败返回第一行原因。
///
/// 自签证书本来就不通过系统的信任链校验——调用方把返回值当**警告**，
/// 不要拿它阻止保存。
pub fn verify_chain(pem: &str) -> Option<String> {
    verify_chain_in(pem, &std::env::temp_dir())
}

/// 同 [`verify_chain`]，临时文件写进 `temp_dir`。
pub fn verify_chain_in(pem: &str, temp_dir: &Path) -> Option<String> {
    let file = TempPem::new(temp_dir, "chain", pem).ok()?;
    let path = file.path().to_string_lossy().to_string();
    // `-untrusted` 指向同一个文件：中间证书在链文件里时能建出完整链；
    // 根证书仍来自系统信任库，所以自签证书照样失败。
    let out = run_openssl(&["verify", "-untrusted", &path, &path]).ok()?;
    if out.status.success() {
        return None;
    }
    let line = first_line(&out.stderr, &out.stdout);
    if line.is_empty() {
        Some("openssl verify 未通过".to_string())
    } else {
        Some(line)
    }
}

// ---------------- openssl 调用与临时文件 ----------------

fn run_openssl(args: &[&str]) -> Result<Output, String> {
    Command::new("openssl").args(args).output().map_err(|e| {
        format!("无法执行 openssl：{e}。面板需要系统安装了 openssl（nginx / certbot 通常已依赖它）")
    })
}

fn first_line(stderr: &[u8], stdout: &[u8]) -> String {
    let bytes = if stderr.iter().any(|b| !b.is_ascii_whitespace()) {
        stderr
    } else {
        stdout
    };
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("openssl 执行失败")
        .to_string()
}

/// 一次性的 PEM 临时文件。文件在构造时写入，`Drop` 时删除——
/// 成功、失败、`?` 提前返回都走同一条清理路径。
struct TempPem {
    path: PathBuf,
}

impl TempPem {
    fn new(dir: &Path, tag: &str, contents: &str) -> Result<Self, String> {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("创建临时目录 {} 失败：{e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // 目录可能先于本次调用存在；每次都收紧一次。
            let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        }

        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = dir.join(format!("{tag}-{}-{nanos}-{n}.pem", std::process::id()));

        // 先构出 guard 再写：写失败时 `?` 返回，guard 的 Drop 会删掉半截文件。
        let this = Self { path };
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts
            .open(&this.path)
            .map_err(|e| format!("写临时文件 {} 失败：{e}", this.path.display()))?;
        f.write_all(contents.as_bytes())
            .map_err(|e| format!("写临时文件 {} 失败：{e}", this.path.display()))?;
        let _ = f.sync_all();
        Ok(this)
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempPem {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

// ---------------- 字段解析 ----------------

/// 取第一个 `DNS:` 值。SAN 输出形如：
///
/// ```text
/// X509v3 Subject Alternative Name:
///     DNS:example.com, DNS:www.example.com
/// ```
fn first_dns(san_text: &str) -> Option<String> {
    for line in san_text.lines() {
        for part in line.split(',') {
            if let Some(v) = part.trim().strip_prefix("DNS:") {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// 从 `subject=...` 里取 CN。属性顺序不固定，按逗号分段找 `CN`。
fn cn_from_subject(subject: &str) -> Option<String> {
    for part in subject.split(',') {
        let part = part.trim();
        if let Some(rest) = part.strip_prefix("CN") {
            let rest = rest.trim_start();
            if let Some(v) = rest.strip_prefix('=') {
                let v = v.trim();
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// 指纹统一成大写、冒号分隔。openssl 两种版本分别给 `AA:BB` 与 `aabb`。
fn normalize_fingerprint(raw: &str) -> String {
    let hex: String = raw
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    let mut out = String::with_capacity(hex.len() + hex.len() / 2);
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        if i > 0 {
            out.push(':');
        }
        out.push_str(&String::from_utf8_lossy(chunk));
    }
    out
}

/// 从 openssl 输出里抠出公钥 PEM。两端标记之间逐字节保留。
fn extract_public_key(text: &str) -> Option<String> {
    const BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
    const END: &str = "-----END PUBLIC KEY-----";
    let start = text.find(BEGIN)?;
    let rel_end = text[start..].find(END)?;
    let end = start + rel_end + END.len();
    Some(text[start..end].trim().to_string())
}

fn normalize_pem(pem: &str) -> String {
    pem.replace("\r\n", "\n").trim().to_string()
}

/// `Nov 22 10:21:27 2026 GMT` → unix 秒。
fn parse_openssl_time(raw: &str) -> Result<i64, String> {
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() < 4 {
        return Err(format!("无法解析证书时间：{raw}"));
    }
    let month = match parts[0] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        other => return Err(format!("无法解析证书月份：{other}")),
    };
    let day: i64 = parts[1]
        .parse()
        .map_err(|_| format!("无法解析证书日期：{}", parts[1]))?;
    let hms: Vec<&str> = parts[2].split(':').collect();
    if hms.len() != 3 {
        return Err(format!("无法解析证书时刻：{}", parts[2]));
    }
    let hour: i64 = hms[0].parse().map_err(|_| "无法解析证书小时".to_string())?;
    let minute: i64 = hms[1].parse().map_err(|_| "无法解析证书分钟".to_string())?;
    let second: i64 = hms[2].parse().map_err(|_| "无法解析证书秒".to_string())?;
    let year: i64 = parts[3]
        .parse()
        .map_err(|_| format!("无法解析证书年份：{}", parts[3]))?;

    Ok(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Howard Hinnant 的 `days_from_civil`：公历日期 → 1970-01-01 起的天数。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let dir = base
            .join("test-certs")
            .join(format!("core-{tag}-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 现场生成一套自签证书。`san=true` 时带 DNS SAN，否则只有 CN。
    fn gen_pair(dir: &Path, cn: &str, san: bool) -> (String, String) {
        let cert_path = dir.join(format!("{cn}.pem"));
        let key_path = dir.join(format!("{cn}.key"));
        let mut cmd = Command::new("openssl");
        cmd.args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "3",
            "-subj",
            &format!("/CN={cn}"),
        ]);
        if san {
            cmd.args(["-addext", &format!("subjectAltName=DNS:{cn},DNS:www.{cn}")]);
        }
        let out = cmd
            .args(["-keyout", key_path.to_str().unwrap()])
            .args(["-out", cert_path.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "生成测试证书失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            std::fs::read_to_string(&cert_path).unwrap(),
            std::fs::read_to_string(&key_path).unwrap(),
        )
    }

    #[test]
    fn parses_generated_certificate_fields() {
        let dir = fixture_dir("parse");
        let (cert, key) = gen_pair(&dir, "san.example.com", true);
        let info = inspect_cert(&cert).unwrap();

        assert_eq!(info.domain, "san.example.com", "应当取第一个 DNS SAN");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!(info.not_before <= now, "not_before 应当已生效");
        assert!(info.not_after > now, "not_after 应当在未来");
        assert_eq!(info.not_after - info.not_before, 3 * 86_400);

        assert_eq!(info.fingerprint.len(), 95, "64 个十六进制字符 + 31 个冒号");
        assert!(
            info.fingerprint
                .split(':')
                .all(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_hexdigit()))
        );
        assert_eq!(
            info.fingerprint,
            info.fingerprint.to_ascii_uppercase(),
            "指纹必须大写"
        );
        assert!(
            info.public_key_pem
                .starts_with("-----BEGIN PUBLIC KEY-----")
        );
        assert!(info.public_key_pem.ends_with("-----END PUBLIC KEY-----"));

        assert!(inspect_key_pem_matches(&info, &key).unwrap());
    }

    #[test]
    fn domain_falls_back_to_cn_without_san() {
        let dir = fixture_dir("cn");
        let (cert, _) = gen_pair(&dir, "cn-only.example.com", false);
        let info = inspect_cert(&cert).unwrap();
        assert_eq!(info.domain, "cn-only.example.com");
    }

    #[test]
    fn first_dns_wins_over_later_aliases() {
        let dir = fixture_dir("first-dns");
        let (cert, _) = gen_pair(&dir, "primary.example.com", true);
        let info = inspect_cert(&cert).unwrap();
        assert_eq!(info.domain, "primary.example.com");
    }

    #[test]
    fn matching_and_mismatched_keys() {
        let dir = fixture_dir("keys");
        let (cert, key) = gen_pair(&dir, "a.example.com", true);
        let (_, other_key) = gen_pair(&dir, "b.example.com", true);
        let info = inspect_cert(&cert).unwrap();

        assert!(inspect_key_pem_matches(&info, &key).unwrap());
        assert!(!inspect_key_pem_matches(&info, &other_key).unwrap());
    }

    #[test]
    fn bad_pem_reports_openssl_error() {
        let dir = fixture_dir("bad-cert");
        let err = inspect_cert_in("not a certificate", &dir).unwrap_err();
        assert!(!err.is_empty());
        assert!(!err.contains("PRIVATE KEY"), "错误信息不该带私钥：{err}");
    }

    #[test]
    fn bad_key_pem_is_an_error() {
        let dir = fixture_dir("bad-key");
        let (cert, _) = gen_pair(&dir, "bad-key.example.com", true);
        let info = inspect_cert(&cert).unwrap();
        let err = inspect_key_pem_matches_in(&info, "not a key", &dir).unwrap_err();
        assert!(!err.is_empty());
    }

    #[test]
    fn temp_files_are_removed_on_success_and_failure() {
        let dir = fixture_dir("cleanup").join("tmp");
        let (cert, key) = gen_pair(&fixture_dir("cleanup-src"), "cleanup.example.com", true);
        let info = inspect_cert_in(&cert, &dir).unwrap();
        assert!(inspect_key_pem_matches_in(&info, &key, &dir).unwrap());
        // 失败路径也要清理。
        assert!(inspect_cert_in("garbage", &dir).is_err());
        assert!(inspect_key_pem_matches_in(&info, "garbage", &dir).is_err());

        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .collect();
        assert!(left.is_empty(), "临时 PEM 必须清理干净，残留：{left:?}");
    }

    #[test]
    fn self_signed_chain_verification_warns() {
        let dir = fixture_dir("chain");
        let (cert, _) = gen_pair(&dir, "self.example.com", true);
        let warning = verify_chain_in(&cert, &dir).expect("自签证书应当验证不通过");
        assert!(!warning.is_empty());
    }

    #[test]
    fn parses_openssl_time_to_unix_seconds() {
        // 2026-11-22T10:21:27Z
        assert_eq!(
            parse_openssl_time("Nov 22 10:21:27 2026 GMT").unwrap(),
            1_795_342_887
        );
        assert_eq!(parse_openssl_time("Jan  1 00:00:00 1970 GMT").unwrap(), 0);
    }
}
