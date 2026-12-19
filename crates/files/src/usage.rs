//! 目录用量：递归统计字节数与条目数，带硬上限。
//!
//! 文件页的「目录大小」不能把 `/` 或几十万文件的目录拖死，所以遍历有两个
//! 硬上限：最多访问 [`USAGE_MAX_ENTRIES`] 个目录条目、最多跑
//! [`USAGE_MAX_SECS`] 秒。任一上限命中就停止并把 `truncated` 置为 true，
//! 返回已经统计到的值——不是报错。
//!
//! 规则：
//! - **不跟随软链**。软链本身按 `symlink_metadata` 的大小（目标路径的字节
//!   数）计入 `bytes`，并计入 `files`，但绝不进入链接目标。
//! - 顶层路径的叶子是软链时同样不跟随：`kind` 返回 `symlink`，只统计链接
//!   自身，不遍历目标（`Policy::classify_entry` 仍会按真实目标判断禁区）。
//! - 禁区条目（`master.key`、`zaobot.db*`、`tls/selfsigned.key`、`zaobot.lock`）
//!   连名字都不列、不 stat、不计数。
//! - 文件页的内部临时文件（`.zaobot-tmp-*` / `.zaobot-upload-*`）同样跳过，
//!   与列目录一致。
//! - 读不了的目录只让 `errors` 加一，其余子树继续统计；整个请求不失败。
//! - 用显式栈而不是递归，深度不设人为小上限，也不会爆栈。
//!
//! `bytes` 是 `lstat` 大小之和（与 `du` 的 apparent size 同口径），硬链接
//! 会按条目重复计算——面板要回答的是「列出来的条目占多少」，不是磁盘块数。

use crate::policy::{FORBIDDEN_MESSAGE, Policy};
use crate::read::{EntryKind, is_internal_name, kind_of};
use crate::{FileError, FileSystem, io_err};
use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::{Duration, Instant};

/// 用量遍历最多访问的目录条目数。
pub const USAGE_MAX_ENTRIES: u64 = 200_000;
/// 用量遍历的时间上限（秒）。
pub const USAGE_MAX_SECS: u64 = 30;

/// 用量遍历的上限。缺省就是产品上限；测试用小值构造截断场景。
#[derive(Debug, Clone, Copy)]
pub struct UsageLimits {
    pub max_entries: u64,
    pub max_time: Duration,
}

impl Default for UsageLimits {
    fn default() -> Self {
        Self {
            max_entries: USAGE_MAX_ENTRIES,
            max_time: Duration::from_secs(USAGE_MAX_SECS),
        }
    }
}

/// `GET /api/files/usage` 的响应。
///
/// `files` 统计所有**非目录**条目（普通文件、软链、socket、pipe、设备、
/// 其它），`dirs` 只统计真正进入过的目录（根目录自身不计）。`errors` 是
/// 打不开的目录 / 读不出来的条目数。
#[derive(Debug, Clone, Serialize)]
pub struct UsageReport {
    /// 规范化的绝对路径：解析父目录软链、保留叶子原名。
    pub path: String,
    pub kind: EntryKind,
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub errors: u64,
    pub truncated: bool,
}

impl FileSystem {
    /// 按产品上限统计一个文件或目录的用量。
    pub fn usage(&self, path: &Path) -> Result<UsageReport, FileError> {
        self.usage_with_limits(path, UsageLimits::default())
    }

    /// 带自定义上限的用量统计。纯同步函数，调用方必须放进阻塞池。
    pub fn usage_with_limits(
        &self,
        path: &Path,
        limits: UsageLimits,
    ) -> Result<UsageReport, FileError> {
        let resolved = self.policy().classify_entry(path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
        }
        let meta = fs::symlink_metadata(&resolved.entry)
            .map_err(|err| stat_error(&resolved.entry, err))?;
        let kind = kind_of(&meta.file_type());

        // 叶子不是真目录（普通文件、软链、设备……）：只报它自己的元数据。
        // 叶子是软链时绝不进入目标，和递归里的软链规则保持一致。
        if kind != EntryKind::Dir {
            return Ok(UsageReport {
                path: resolved.entry.display().to_string(),
                kind,
                bytes: meta.len(),
                files: 1,
                dirs: 0,
                errors: 0,
                truncated: false,
            });
        }

        let mut bytes = 0u64;
        let mut files = 0u64;
        let mut dirs = 0u64;
        let outcome = walk(
            self.policy(),
            &resolved.real,
            limits.max_entries,
            limits.max_time,
            |_, meta| {
                if meta.file_type().is_dir() {
                    dirs += 1;
                } else {
                    files += 1;
                    bytes = bytes.saturating_add(meta.len());
                }
                WalkStep::Continue
            },
        );

        Ok(UsageReport {
            path: resolved.entry.display().to_string(),
            kind: EntryKind::Dir,
            bytes,
            files,
            dirs,
            errors: outcome.errors,
            truncated: outcome.truncated,
        })
    }
}

fn stat_error(path: &Path, err: std::io::Error) -> FileError {
    if err.kind() == ErrorKind::NotFound {
        FileError::NotFound(path.display().to_string())
    } else {
        io_err(path, &err)
    }
}

// ---------------- 共享遍历器 ----------------

/// 访问回调的返回值。`Stop` 让遍历立刻结束（搜索结果已够 / 已确认截断）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WalkStep {
    Continue,
    Stop,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct WalkOutcome {
    /// 实际从 `read_dir` 取出的条目数（含被跳过的禁区 / 临时名）。
    pub scanned: u64,
    pub errors: u64,
    pub truncated: bool,
}

/// 递归遍历 `root` 下的条目，不跟随软链，跳过禁区与内部临时名。
///
/// 只读：用 `symlink_metadata`；目录用显式栈。每个目录只做一次
/// 「条目级」禁区判断（`is_forbidden`，纯比较，含面板备份目录整棵树），不为条目
/// `canonicalize`——遍历根已是规范路径，且不跟随软链，子路径也就保持
/// 规范，足以和禁区清单逐条比较。父目录的 `Access` 由调用方在入口处
/// `classify` 一次。
///
/// `root` 本身的 `read_dir` 失败也计入 `errors`，不让整个请求失败。
pub(crate) fn walk<F>(
    policy: &Policy,
    root: &Path,
    max_entries: u64,
    max_time: Duration,
    mut visit: F,
) -> WalkOutcome
where
    F: FnMut(&Path, &fs::Metadata) -> WalkStep,
{
    let start = Instant::now();
    let time_up = || max_time.is_zero() || start.elapsed() >= max_time;
    let mut outcome = WalkOutcome {
        scanned: 0,
        errors: 0,
        truncated: false,
    };
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if time_up() {
            outcome.truncated = true;
            break;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                outcome.errors += 1;
                continue;
            }
        };
        for entry in entries {
            if time_up() {
                outcome.truncated = true;
                return outcome;
            }
            if outcome.scanned >= max_entries {
                outcome.truncated = true;
                return outcome;
            }
            let Ok(entry) = entry else {
                outcome.errors += 1;
                continue;
            };
            outcome.scanned += 1;

            let name = entry.file_name();
            let name_text = name.to_string_lossy();
            if is_internal_name(&name_text) {
                continue;
            }
            let child = dir.join(&name);
            // 禁区条目连名字都不处理；这里只做路径比较，不 stat。
            if policy.is_forbidden(&child) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                outcome.errors += 1;
                continue;
            };
            if meta.file_type().is_dir() {
                stack.push(child.clone());
            }
            if visit(&child, &meta) == WalkStep::Stop {
                return outcome;
            }
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zaobot-files-usage-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path) -> FileSystem {
        FileSystem::new(data.to_path_buf(), vec![]).unwrap()
    }

    #[test]
    fn a_regular_file_reports_its_own_size() {
        let data = temp_dir("file-data");
        let work = temp_dir("file-work");
        let fs = fs_with(&data);
        let file = work.join("a.bin");
        std::fs::write(&file, vec![b'x'; 123]).unwrap();

        let report = fs.usage(&file).unwrap();
        assert_eq!(report.kind, EntryKind::File);
        assert_eq!(report.bytes, 123);
        assert_eq!(report.files, 1);
        assert_eq!(report.dirs, 0);
        assert_eq!(report.errors, 0);
        assert!(!report.truncated);
        assert_eq!(
            report.path,
            file.canonicalize().unwrap().display().to_string()
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn a_directory_sums_files_and_counts_subdirectories() {
        let data = temp_dir("dir-data");
        let work = temp_dir("dir-work");
        let fs = fs_with(&data);
        std::fs::write(work.join("a.txt"), vec![b'a'; 10]).unwrap();
        std::fs::write(work.join("b.bin"), vec![b'b'; 32]).unwrap();
        std::fs::create_dir_all(work.join("sub/deep")).unwrap();
        std::fs::write(work.join("sub/c.txt"), vec![b'c'; 7]).unwrap();
        std::fs::write(work.join("sub/deep/d.txt"), vec![b'd'; 3]).unwrap();

        let report = fs.usage(&work).unwrap();
        assert_eq!(report.kind, EntryKind::Dir);
        assert_eq!(report.bytes, 10 + 32 + 7 + 3);
        assert_eq!(report.files, 4);
        assert_eq!(report.dirs, 2, "只数子目录，根目录自己不算");
        assert_eq!(report.errors, 0);
        assert!(!report.truncated);

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn symlinks_are_counted_but_never_followed() {
        let data = temp_dir("link-data");
        let work = temp_dir("link-work");
        let outside = temp_dir("link-outside");
        let fs = fs_with(&data);
        std::fs::write(work.join("target.txt"), vec![b't'; 5]).unwrap();
        std::fs::write(outside.join("huge.bin"), vec![b'h'; 4096]).unwrap();
        let file_link = work.join("link-file");
        let dir_link = work.join("link-dir");
        symlink(work.join("target.txt"), &file_link).unwrap();
        symlink(&outside, &dir_link).unwrap();
        let file_link_len = std::fs::symlink_metadata(&file_link).unwrap().len();
        let dir_link_len = std::fs::symlink_metadata(&dir_link).unwrap().len();

        let report = fs.usage(&work).unwrap();
        assert_eq!(report.bytes, 5 + file_link_len + dir_link_len);
        assert_eq!(report.files, 3, "软链计入 files，按链接自身大小算 bytes");
        assert_eq!(report.dirs, 0, "软链指向的目录不被遍历");
        assert!(report.bytes < 4096, "链接目标的内容绝不能计入");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_leaf_symlink_is_reported_without_following_it() {
        let data = temp_dir("leaf-data");
        let work = temp_dir("leaf-work");
        let outside = temp_dir("leaf-outside");
        let fs = fs_with(&data);
        std::fs::write(outside.join("huge.bin"), vec![b'h'; 4096]).unwrap();
        let link = work.join("alias");
        symlink(&outside, &link).unwrap();
        let link_len = std::fs::symlink_metadata(&link).unwrap().len();

        let report = fs.usage(&link).unwrap();
        assert_eq!(report.kind, EntryKind::Symlink);
        assert_eq!(report.bytes, link_len);
        assert_eq!(report.files, 1);
        assert_eq!(report.dirs, 0);
        assert!(!report.truncated);
        assert!(report.bytes < 4096);

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn forbidden_entries_are_skipped_entirely() {
        let data = temp_dir("forbidden-data");
        std::fs::create_dir_all(data.join("tls")).unwrap();
        for name in ["master.key", "zaobot.db", "zaobot.db-wal", "zaobot.lock"] {
            std::fs::write(data.join(name), vec![b's'; 4000]).unwrap();
        }
        std::fs::write(data.join("tls/selfsigned.key"), vec![b'k'; 5000]).unwrap();
        std::fs::write(data.join("tls/selfsigned.crt"), vec![b'c'; 7]).unwrap();
        std::fs::write(data.join("normal.txt"), vec![b'n'; 11]).unwrap();
        let fs = fs_with(&data);

        let report = fs.usage(&data).unwrap();
        assert_eq!(report.bytes, 11 + 7, "禁区内容不参与统计");
        assert_eq!(report.files, 2);
        assert_eq!(report.dirs, 1);
        assert_eq!(report.errors, 0);
        assert!(!report.truncated);

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_entry_cap_truncates_without_failing() {
        let data = temp_dir("cap-data");
        let work = temp_dir("cap-work");
        let fs = fs_with(&data);
        for i in 0..10 {
            std::fs::write(work.join(format!("f{i:02}")), b"x").unwrap();
        }
        let report = fs
            .usage_with_limits(
                &work,
                UsageLimits {
                    max_entries: 4,
                    max_time: Duration::from_secs(60),
                },
            )
            .unwrap();
        assert!(report.truncated);
        assert_eq!(report.files, 4, "每个文件 1 字节，截断后正好 4 条");
        assert_eq!(report.bytes, 4);

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn the_time_cap_truncates_before_the_first_entry() {
        let data = temp_dir("time-data");
        let work = temp_dir("time-work");
        let fs = fs_with(&data);
        std::fs::write(work.join("a.txt"), b"x").unwrap();
        let report = fs
            .usage_with_limits(
                &work,
                UsageLimits {
                    max_entries: u64::MAX,
                    max_time: Duration::ZERO,
                },
            )
            .unwrap();
        assert!(report.truncated);
        assert_eq!(report.bytes, 0);
        assert_eq!(report.files, 0);

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn a_missing_path_is_not_found() {
        let data = temp_dir("missing-data");
        let work = temp_dir("missing-work");
        let fs = fs_with(&data);
        let err = fs.usage(&work.join("gone")).unwrap_err();
        assert_eq!(err.kind(), "not_found");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn an_unreadable_directory_only_counts_an_error() {
        // root 能无视权限读取 000 目录，跳过以免制造假阴性。
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("跳过：当前是 root，权限位不生效");
            return;
        }
        let data = temp_dir("err-data");
        let work = temp_dir("err-work");
        let fs = fs_with(&data);
        std::fs::write(work.join("ok.txt"), vec![b'o'; 3]).unwrap();
        let blocked = work.join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join("inside.txt"), vec![b'i'; 5]).unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let report = fs.usage(&work).unwrap();
        assert_eq!(report.bytes, 3);
        assert_eq!(report.files, 1);
        assert_eq!(report.dirs, 1, "打不开的目录本身已经被发现");
        assert_eq!(report.errors, 1);
        assert!(!report.truncated);

        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }
}
