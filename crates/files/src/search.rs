//! 递归名称搜索：只按**文件名**做大小写不敏感的子串匹配。
//!
//! 不读文件内容、不 grep、不跟随软链；跳过禁区条目与文件页内部临时文件。
//! 与用量统计共用 [`crate::usage::walk`] 的遍历器，因此上限语义一致：
//! 最多访问 [`SEARCH_MAX_ENTRIES`] 个条目、最多跑 [`SEARCH_MAX_SECS`] 秒，
//! 超过即停止并标记 `truncated`。
//!
//! 顶层路径必须是真实目录：叶子是软链时按「不是目录」处理（404），与
//! 「不跟随软链」一致；父目录里的软链由 `Policy` 解析，不影响判断。
//! 搜到的软链只返回链接自身（`kind = symlink`、`size` 是链接元数据大小），
//! 目标内容不参与匹配。

use crate::policy::FORBIDDEN_MESSAGE;
use crate::read::{EntryKind, kind_of};
use crate::usage::{WalkStep, walk};
use crate::{FileError, FileSystem};
use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::Duration;

/// 搜索默认返回条数。
pub const SEARCH_LIMIT_DEFAULT: usize = 100;
/// 搜索最多返回条数。
pub const SEARCH_LIMIT_MAX: usize = 500;
/// 搜索查询词的最大字节数。
pub const SEARCH_QUERY_MAX_BYTES: usize = 200;
/// 搜索遍历最多访问的目录条目数。
pub const SEARCH_MAX_ENTRIES: u64 = 100_000;
/// 搜索遍历的时间上限（秒）。
pub const SEARCH_MAX_SECS: u64 = 20;

/// 搜索遍历的上限。缺省就是产品上限；测试用小值构造截断场景。
#[derive(Debug, Clone, Copy)]
pub struct SearchLimits {
    pub max_entries: u64,
    pub max_time: Duration,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_entries: SEARCH_MAX_ENTRIES,
            max_time: Duration::from_secs(SEARCH_MAX_SECS),
        }
    }
}

/// 一条命中。`path` 是绝对路径；`size` 是 `lstat` 大小（软链=链接长度）。
#[derive(Debug, Clone, Serialize)]
pub struct SearchItem {
    pub path: String,
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub mtime: i64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

/// `GET /api/files/search` 的响应。
#[derive(Debug, Clone, Serialize)]
pub struct SearchReport {
    /// 被搜索的规范绝对目录。
    pub root: String,
    pub items: Vec<SearchItem>,
    /// 命中达到 `limit`、或扫描达到条目 / 时间上限时为 true。
    pub truncated: bool,
    /// 实际从 `read_dir` 取出的条目数（含被跳过的禁区 / 临时名）。
    pub scanned: u64,
    /// 打不开的目录 / 读不出来的条目数；不影响其余结果。
    pub errors: u64,
}

impl FileSystem {
    /// 按产品上限搜索文件名。`limit` 由调用方校验在 1..=500。
    pub fn search(
        &self,
        path: &Path,
        query: &str,
        limit: usize,
    ) -> Result<SearchReport, FileError> {
        self.search_with_limits(path, query, limit, SearchLimits::default())
    }

    /// 带自定义上限的搜索。纯同步函数，调用方必须放进阻塞池。
    pub fn search_with_limits(
        &self,
        path: &Path,
        query: &str,
        limit: usize,
        limits: SearchLimits,
    ) -> Result<SearchReport, FileError> {
        let resolved = self.policy().classify_entry(path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
        }
        let meta = fs::symlink_metadata(&resolved.entry).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                FileError::NotFound(path.display().to_string())
            } else {
                crate::io_err(path, &err)
            }
        })?;
        if !meta.file_type().is_dir() {
            return Err(FileError::NotFound(format!(
                "{}（不是目录）",
                path.display()
            )));
        }

        let needle = query.to_lowercase();
        let limit = limit.max(1);
        let mut items = Vec::new();
        let mut hit_limit = false;
        let outcome = walk(
            self.policy(),
            &resolved.real,
            limits.max_entries,
            limits.max_time,
            |child, meta| {
                let Some(name) = child.file_name() else {
                    return WalkStep::Continue;
                };
                let name = name.to_string_lossy();
                if !name.to_lowercase().contains(&needle) {
                    return WalkStep::Continue;
                }
                if items.len() >= limit {
                    // 已经有 limit 条还出现下一条命中：截断，立即停。
                    hit_limit = true;
                    return WalkStep::Stop;
                }
                items.push(SearchItem {
                    path: child.display().to_string(),
                    name: name.into_owned(),
                    kind: kind_of(&meta.file_type()),
                    size: meta.len(),
                    mtime: meta.mtime(),
                    mode: meta.mode() & 0o7777,
                    uid: meta.uid(),
                    gid: meta.gid(),
                });
                WalkStep::Continue
            },
        );

        Ok(SearchReport {
            root: resolved.entry.display().to_string(),
            items,
            truncated: outcome.truncated || hit_limit,
            scanned: outcome.scanned,
            errors: outcome.errors,
        })
    }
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
            "zaobot-files-search-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path) -> FileSystem {
        FileSystem::new(data.to_path_buf(), vec![]).unwrap()
    }

    fn names(report: &SearchReport) -> Vec<String> {
        let mut out: Vec<String> = report.items.iter().map(|item| item.name.clone()).collect();
        out.sort();
        out
    }

    #[test]
    fn matches_names_case_insensitively_across_subdirectories() {
        let data = temp_dir("match-data");
        let work = temp_dir("match-work");
        let fs = fs_with(&data);
        std::fs::create_dir_all(work.join("sub/deep")).unwrap();
        std::fs::write(work.join("Alpha.TXT"), b"hello").unwrap();
        std::fs::write(work.join("sub/beta-alpha.log"), b"x").unwrap();
        std::fs::write(work.join("sub/deep/gamma.txt"), b"y").unwrap();
        // 内容里有 alpha，但文件名不含——不能命中（不读内容）。
        std::fs::write(work.join("note.md"), b"alpha").unwrap();
        std::fs::set_permissions(
            work.join("Alpha.TXT"),
            std::fs::Permissions::from_mode(0o640),
        )
        .unwrap();

        let report = fs.search(&work, "ALPHA", 100).unwrap();
        assert_eq!(names(&report), vec!["Alpha.TXT", "beta-alpha.log"]);
        assert!(!report.truncated);
        assert!(report.scanned >= 5, "scanned={}", report.scanned);
        assert_eq!(report.errors, 0);
        assert_eq!(
            report.root,
            work.canonicalize().unwrap().display().to_string()
        );

        let alpha = report
            .items
            .iter()
            .find(|item| item.name == "Alpha.TXT")
            .unwrap();
        assert_eq!(alpha.kind, EntryKind::File);
        assert_eq!(alpha.size, 5);
        assert_eq!(alpha.mode, 0o640);
        assert!(alpha.path.starts_with(&report.root));
        assert!(alpha.path.ends_with("Alpha.TXT"));
        // uid/gid 是数字字段，读得出来即可。
        let _ = alpha.uid;
        let _ = alpha.gid;

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn the_limit_truncates_only_when_more_matches_exist() {
        let data = temp_dir("limit-data");
        let work = temp_dir("limit-work");
        let fs = fs_with(&data);
        for i in 0..3 {
            std::fs::write(work.join(format!("hit-{i}.txt")), b"x").unwrap();
        }

        let two = fs.search(&work, "hit", 2).unwrap();
        assert_eq!(two.items.len(), 2);
        assert!(two.truncated, "还有第三条命中，必须标记截断");

        let exact = fs.search(&work, "hit", 3).unwrap();
        assert_eq!(exact.items.len(), 3);
        assert!(!exact.truncated, "恰好等于上限且扫描完成，不算截断");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn symlinks_are_results_but_are_never_followed() {
        let data = temp_dir("link-data");
        let work = temp_dir("link-work");
        let outside = temp_dir("link-outside");
        let fs = fs_with(&data);
        std::fs::write(outside.join("match-outside.txt"), b"x").unwrap();
        let link = work.join("match-link");
        symlink(&outside, &link).unwrap();

        let report = fs.search(&work, "match", 100).unwrap();
        assert_eq!(names(&report), vec!["match-link"]);
        assert_eq!(report.items[0].kind, EntryKind::Symlink);
        assert_eq!(
            report.items[0].size,
            std::fs::symlink_metadata(&link).unwrap().len()
        );
        assert!(!report.items[0].name.contains("outside"));

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn forbidden_entries_never_appear() {
        let data = temp_dir("forbidden-data");
        std::fs::create_dir_all(data.join("tls")).unwrap();
        std::fs::write(data.join("master.key"), b"secret").unwrap();
        std::fs::write(data.join("zaobot.db"), b"db").unwrap();
        std::fs::write(data.join("tls/selfsigned.key"), b"k").unwrap();
        std::fs::write(data.join("tls/selfsigned.crt"), b"c").unwrap();
        let fs = fs_with(&data);

        for query in ["master", "zaobot", "selfsigned"] {
            let report = fs.search(&data, query, 100).unwrap();
            assert!(
                report
                    .items
                    .iter()
                    .all(|item| !item.name.ends_with(".key") && !item.name.starts_with("zaobot.db")),
                "禁区条目出现在结果里：{:?}",
                names(&report)
            );
        }
        let crt = fs.search(&data, "selfsigned", 100).unwrap();
        assert_eq!(names(&crt), vec!["selfsigned.crt"]);

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn scan_and_time_caps_mark_truncated() {
        let data = temp_dir("cap-data");
        let work = temp_dir("cap-work");
        let fs = fs_with(&data);
        for i in 0..10 {
            std::fs::write(work.join(format!("hit-{i:02}")), b"x").unwrap();
        }

        let capped = fs
            .search_with_limits(
                &work,
                "hit",
                100,
                SearchLimits {
                    max_entries: 3,
                    max_time: Duration::from_secs(60),
                },
            )
            .unwrap();
        assert!(capped.truncated);
        assert_eq!(capped.scanned, 3);
        assert_eq!(capped.items.len(), 3);

        let expired = fs
            .search_with_limits(
                &work,
                "hit",
                100,
                SearchLimits {
                    max_entries: u64::MAX,
                    max_time: Duration::ZERO,
                },
            )
            .unwrap();
        assert!(expired.truncated);
        assert!(expired.items.is_empty());
        assert_eq!(expired.scanned, 0);

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn unreadable_directories_only_count_errors() {
        // root 能无视权限读取 000 目录，跳过以免制造假阴性。
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("跳过：当前是 root，权限位不生效");
            return;
        }
        let data = temp_dir("err-data");
        let work = temp_dir("err-work");
        let fs = fs_with(&data);
        std::fs::write(work.join("hit.txt"), b"x").unwrap();
        let blocked = work.join("blocked");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::write(blocked.join("hit-inside.txt"), b"y").unwrap();
        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o000)).unwrap();

        let report = fs.search(&work, "hit", 100).unwrap();
        assert_eq!(names(&report), vec!["hit.txt"]);
        assert_eq!(report.errors, 1, "打不开的目录只计入 errors");

        std::fs::set_permissions(&blocked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn the_root_must_be_a_real_directory() {
        let data = temp_dir("root-data");
        let work = temp_dir("root-work");
        let fs = fs_with(&data);
        let file = work.join("plain.txt");
        std::fs::write(&file, b"x").unwrap();
        let dir_link = work.join("dir-link");
        let real_dir = work.join("real-dir");
        std::fs::create_dir(&real_dir).unwrap();
        symlink(&real_dir, &dir_link).unwrap();

        assert_eq!(fs.search(&file, "x", 10).unwrap_err().kind(), "not_found");
        assert_eq!(
            fs.search(&work.join("gone"), "x", 10).unwrap_err().kind(),
            "not_found"
        );
        assert_eq!(
            fs.search(&dir_link, "x", 10).unwrap_err().kind(),
            "not_found",
            "叶子软链按「不是目录」处理"
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }
}
