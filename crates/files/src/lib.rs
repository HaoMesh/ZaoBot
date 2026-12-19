//! 文件操作的全部规则：**哪些路径能碰、怎么写、删之前算什么**。
//!
//! HTTP 层（M15-02）与 Agent 工具（M15-04）调用这里，自己不实现规则——
//! 这是 ADR-016「禁区判断做成一个函数，三处共用」的落法。
//!
//! 这个 crate 不依赖 `crates/server`、`crates/playbook`。只依赖
//! `crates/tools` 的 runner：压缩 / 解压走系统 `tar` / `zip`，不引压缩库。
//!
//! 整个 crate 是 unix 专用（mode / uid / gid / 软链）。非 unix 平台上
//! 编译成空的库，不在别处留下只在 Linux 才成立的代码路径。

#![cfg(unix)]

pub mod archive;
pub mod backup;
pub mod error;
pub mod ops;
pub mod policy;
pub mod read;
pub mod search;
pub mod usage;
pub mod write;

pub use archive::{ExtractOpts, ExtractReport, FORMAT_TOOL_HINT, Format, SUPPORTED_FORMATS};
pub use backup::{BackupEntry, RestoreOutcome};
pub use error::FileError;
pub use ops::DeleteStats;
pub use policy::{
    Access, Policy, Resolved, ResolvedEntry, default_host_config_roots, is_sensitive_host_path,
    looks_like_private_key, resolve_for_write, symlink_ancestor_or_leaf,
};
pub use read::{EntryKind, Eol, FileEntry, Listing, TextFile};
pub use search::{SearchItem, SearchReport};
pub use usage::{UsageLimits, UsageReport};
pub use write::{Expect, UploadOutcome, UploadSlot, WriteOutcome};

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use zaobot_tools::CommandRunner;

/// 列目录的缺省上限（ADR-016 未决节：先做「最多 2000 条 + 提示用过滤」）。
pub const DEFAULT_LIST_LIMIT: usize = 2000;

/// 编辑器打开文本的上限（ADR-016 决策二）。
pub const MAX_TEXT_BYTES: u64 = 2 * 1024 * 1024;

/// 宿主配置备份保留份数（ADR-016 决策三）。
pub const BACKUP_KEEP: usize = 10;

/// 文件系统的门面。
///
/// 同步操作（列目录、读写、目录操作）保持同步，调用方用 `spawn_blocking` 包；
/// 只有 `compress` / `extract` 是 async，因为 `CommandRunner::exec` 是 async。
pub struct FileSystem {
    policy: Policy,
    runner: Arc<dyn CommandRunner>,
}

impl FileSystem {
    /// `data_dir` 必须已存在（Policy 会 canonicalize 它）。
    /// `host_config_roots` 里不存在的根会被跳过。
    pub fn new(
        data_dir: impl Into<PathBuf>,
        host_config_roots: Vec<PathBuf>,
    ) -> Result<Self, FileError> {
        Ok(Self {
            policy: Policy::new(data_dir.into(), host_config_roots)?,
            runner: Arc::new(zaobot_tools::SystemRunner::new()),
        })
    }

    /// 用默认的宿主配置根构造。
    pub fn with_default_roots(data_dir: impl Into<PathBuf>) -> Result<Self, FileError> {
        Self::new(data_dir, default_host_config_roots())
    }

    /// 替换执行器（测试用）。生产环境用 `SystemRunner`。
    pub fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> Self {
        self.runner = runner;
        self
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// M15-08：这个目标属于敏感写入吗？判断全在 [`Policy::needs_reauth`]，
    /// HTTP 层不重写清单。
    pub fn needs_reauth(&self, path: &Path) -> Result<bool, FileError> {
        self.policy.needs_reauth(path)
    }

    pub fn data_dir(&self) -> &Path {
        &self.policy.data_dir
    }

    /// `<data_dir>/backups/files`。文件页的宿主配置备份都落在这里。
    /// 与剧本 `file_write` 的原文件旁 `.bak-zaobot-` 是两套机制，不合并。
    pub fn backup_dir(&self) -> PathBuf {
        self.policy.data_dir.join("backups").join("files")
    }

    pub(crate) fn runner(&self) -> &Arc<dyn CommandRunner> {
        &self.runner
    }

    pub(crate) fn ensure_writable(&self, access: &Access) -> Result<(), FileError> {
        match access {
            Access::Forbidden(reason) => Err(FileError::Forbidden(reason.to_string())),
            Access::ReadOnly(reason) => Err(FileError::Forbidden(reason.to_string())),
            Access::Free | Access::HostConfig => Ok(()),
        }
    }
}

/// 内容哈希：编辑器并发校验的 `rev`。用 SHA-256 而不是 fnv——碰撞不可接受。
pub(crate) fn rev_of(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// 8 位十六进制临时名后缀。不需要密码学随机：同一目录里 `create_new`
/// 兜底，名字撞了重试即可。
pub(crate) fn random_hex8() -> String {
    let mut hasher = Sha256::new();
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
            .to_le_bytes(),
    );
    hasher.update(std::thread::current().name().unwrap_or("").as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..4])
}

pub(crate) fn io_err(path: &Path, err: &std::io::Error) -> FileError {
    FileError::Io(format!("{} 操作失败：{err}", path.display()))
}

/// 把执行器的错误翻成 `FileError`。饿死一个命令（NotFound）要落到
/// `Unavailable("未安装 xxx")`，而不是一段看不出所以然的英文。
pub(crate) fn command_error(program: &str, err: zaobot_tools::ToolError) -> FileError {
    if err.kind() == "unavailable" {
        return FileError::Unavailable(format!("未安装 {program}"));
    }
    FileError::Io(err.to_string())
}

/// `YYYYmmdd-HHMMSS`（UTC）。备份名用。
pub(crate) fn timestamp_compact() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Howard Hinnant 的 civil_from_days：1970-01-01 起的天数 → 年月日。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = (if z >= 0 { z } else { z - 146_096 }) / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 {
        (mp + 3) as u32
    } else {
        (mp - 9) as u32
    };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d)
}

/// 路径 → 扁平备份名。`/` 是分隔符，其它非 `[A-Za-z0-9._-]` 的字节写成
/// `%XX`（大写的十六进制，按 UTF-8 字节逐个转义）。
pub(crate) fn escape_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    let mut out = String::with_capacity(text.len());
    for &byte in text.as_bytes() {
        match byte {
            b'/' => out.push_str("%2F"),
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_has_the_documented_shape() {
        let stamp = timestamp_compact();
        assert_eq!(stamp.len(), 15, "{stamp}");
        assert_eq!(&stamp[8..9], "-");
        assert!(stamp.chars().all(|c| c.is_ascii_digit() || c == '-'));
    }

    #[test]
    fn civil_dates_match_known_values() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(1), (1970, 1, 2));
        assert_eq!(civil_from_days(19_000), (2022, 1, 8));
        assert_eq!(civil_from_days(20_000), (2024, 10, 4));
    }

    #[test]
    fn escaping_flattens_slashes_and_keeps_safe_chars() {
        assert_eq!(
            escape_path(Path::new("/etc/nginx/nginx.conf")),
            "%2Fetc%2Fnginx%2Fnginx.conf"
        );
        assert_eq!(
            escape_path(Path::new("/etc/ssh/ssh_config.d/50-x.conf")),
            "%2Fetc%2Fssh%2Fssh_config.d%2F50-x.conf"
        );
        assert_eq!(escape_path(Path::new("/tmp/a b")), "%2Ftmp%2Fa%20b");
        assert_eq!(
            escape_path(Path::new("/tmp/中文.conf")),
            "%2Ftmp%2F%E4%B8%AD%E6%96%87.conf"
        );
    }

    #[test]
    fn rev_is_lowercase_sha256_hex() {
        let rev = rev_of(b"abc");
        assert_eq!(
            rev,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(rev.len(), 64);
    }

    #[test]
    fn random_hex8_is_eight_lowercase_hex() {
        let one = random_hex8();
        assert_eq!(one.len(), 8);
        assert!(one.chars().all(|c| c.is_ascii_hexdigit()));
    }
}
