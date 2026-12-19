//! 目录操作：建目录、改名、复制、删除、改权限。
//!
//! 删除不做回收站（ADR-016 决策四）：统计「将删除 N 个文件，共 X 字节」
//! 由这里给出，确认框由上层做。删除不跟随软链——删的是链接本身。

use crate::{FileError, FileSystem, io_err};
use serde::Serialize;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct DeleteStats {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
}

impl FileSystem {
    /// 单层建目录；父目录必须已经存在。
    pub fn create_dir(&self, path: &Path) -> Result<(), FileError> {
        let resolved = self.policy().classify_entry(path)?;
        self.ensure_writable(&resolved.access)?;
        if fs::symlink_metadata(&resolved.entry).is_ok() {
            return Err(FileError::Io(format!(
                "{}（已经存在）",
                resolved.entry.display()
            )));
        }
        fs::create_dir(&resolved.entry).map_err(|e| io_err(&resolved.entry, &e))
    }

    /// 同盘改名。跨盘是明确错误，不偷偷「复制 + 删除」。
    /// 改的是目录条目本身：软链移动的是链接，不是目标。
    pub fn rename(&self, from: &Path, to: &Path) -> Result<(), FileError> {
        let src = self.policy().classify_entry(from)?;
        self.ensure_writable(&src.access)?;
        let dst = self.policy().classify_entry(to)?;
        self.ensure_writable(&dst.access)?;
        if fs::symlink_metadata(&src.entry).is_err() {
            return Err(FileError::NotFound(src.entry.display().to_string()));
        }
        match fs::rename(&src.entry, &dst.entry) {
            Ok(()) => Ok(()),
            Err(err) if err.raw_os_error() == Some(libc::EXDEV) => Err(FileError::Io(format!(
                "跨盘改名不支持：{} → {}（面板不代做复制 + 删除）",
                src.entry.display(),
                dst.entry.display()
            ))),
            Err(err) => Err(io_err(&dst.entry, &err)),
        }
    }

    /// 复制。目录递归、软链复制链接本身；返回普通文件的字节总数。
    pub fn copy(&self, from: &Path, to: &Path, overwrite: bool) -> Result<u64, FileError> {
        let src = self.policy().classify_entry(from)?;
        self.ensure_writable(&src.access)?;
        let dst = self.policy().classify_entry(to)?;
        self.ensure_writable(&dst.access)?;

        let meta = fs::symlink_metadata(&src.entry).map_err(|e| io_err(&src.entry, &e))?;
        if src.entry == dst.entry {
            return Err(FileError::Io("源和目标相同".into()));
        }
        if meta.is_dir() && dst.entry.starts_with(&src.entry) {
            return Err(FileError::Io("目标不能是源目录的子目录".into()));
        }
        if fs::symlink_metadata(&dst.entry).is_ok() {
            if !overwrite {
                return Err(FileError::Conflict {
                    path: to.display().to_string(),
                    current: None,
                });
            }
            remove_path(&dst.entry)?;
        }
        copy_tree(&src.entry, &dst.entry)
    }

    /// 递归删除，不跟随软链。拒绝删 `/` 与数据目录根。
    pub fn delete(&self, path: &Path) -> Result<DeleteStats, FileError> {
        let resolved = self.policy().classify_entry(path)?;
        self.ensure_writable(&resolved.access)?;
        if resolved.entry == Path::new("/") || resolved.entry == self.data_dir() {
            return Err(FileError::Forbidden(format!(
                "{}（不能删除根目录或数据目录）",
                resolved.entry.display()
            )));
        }
        let meta =
            fs::symlink_metadata(&resolved.entry).map_err(|e| io_err(&resolved.entry, &e))?;
        let mut stats = DeleteStats::default();
        remove_tree(&resolved.entry, &meta, &mut stats)?;
        Ok(stats)
    }

    /// 改权限位。只接受 0o000..=0o7777；宿主配置根允许（ADR-016 决策一）。
    pub fn chmod(&self, path: &Path, mode: u32) -> Result<(), FileError> {
        if mode > 0o7777 {
            return Err(FileError::Io(format!(
                "权限位只接受 0o000..=0o7777，收到 0o{mode:o}"
            )));
        }
        let resolved = self.policy().classify(path)?;
        self.ensure_writable(&resolved.access)?;
        if fs::symlink_metadata(&resolved.real).is_err() {
            return Err(FileError::NotFound(resolved.real.display().to_string()));
        }
        fs::set_permissions(&resolved.real, fs::Permissions::from_mode(mode))
            .map_err(|e| io_err(&resolved.real, &e))
    }
}

fn remove_path(path: &Path) -> Result<(), FileError> {
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, &e))?;
    if meta.is_dir() {
        fs::remove_dir_all(path).map_err(|e| io_err(path, &e))
    } else {
        fs::remove_file(path).map_err(|e| io_err(path, &e))
    }
}

/// 删除一棵树：软链只删链接本身，目录先递归再删自己。
fn remove_tree(path: &Path, meta: &fs::Metadata, stats: &mut DeleteStats) -> Result<(), FileError> {
    if meta.is_dir() {
        let iter = fs::read_dir(path).map_err(|e| io_err(path, &e))?;
        for entry in iter.flatten() {
            let child = entry.path();
            let Ok(child_meta) = fs::symlink_metadata(&child) else {
                continue; // 竞态：列完被删
            };
            remove_tree(&child, &child_meta, stats)?;
        }
        fs::remove_dir(path).map_err(|e| io_err(path, &e))?;
        stats.dirs += 1;
    } else {
        fs::remove_file(path).map_err(|e| io_err(path, &e))?;
        stats.files += 1;
        stats.bytes += meta.len();
    }
    Ok(())
}

/// 复制一棵树：`to` 必须不存在（上层已经处理了覆盖）。
fn copy_tree(from: &Path, to: &Path) -> Result<u64, FileError> {
    let meta = fs::symlink_metadata(from).map_err(|e| io_err(from, &e))?;
    if meta.file_type().is_symlink() {
        let target = fs::read_link(from).map_err(|e| io_err(from, &e))?;
        std::os::unix::fs::symlink(&target, to).map_err(|e| io_err(to, &e))?;
        return Ok(0);
    }
    if meta.is_dir() {
        fs::create_dir(to).map_err(|e| io_err(to, &e))?;
        let mut bytes = 0u64;
        let iter = fs::read_dir(from).map_err(|e| io_err(from, &e))?;
        for entry in iter.flatten() {
            let child_from: PathBuf = entry.path();
            let child_to = to.join(entry.file_name());
            bytes += copy_tree(&child_from, &child_to)?;
        }
        fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777))
            .map_err(|e| io_err(to, &e))?;
        return Ok(bytes);
    }
    if !meta.is_file() {
        return Err(FileError::Io(format!(
            "{}（只复制普通文件、目录与软链）",
            from.display()
        )));
    }
    let written = fs::copy(from, to).map_err(|e| io_err(to, &e))?;
    fs::set_permissions(to, fs::Permissions::from_mode(meta.mode() & 0o7777))
        .map_err(|e| io_err(to, &e))?;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("zaobot-files-ops-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path, roots: Vec<PathBuf>) -> FileSystem {
        FileSystem::new(data.to_path_buf(), roots).unwrap()
    }

    #[test]
    fn create_dir_works_and_refuses_existing_or_missing_parent() {
        let data = temp_dir("data-mk");
        let work = temp_dir("work-mk");
        let fs = fs_with(&data, vec![]);
        let made = work.join("new-dir");
        fs.create_dir(&made).unwrap();
        assert!(made.is_dir());
        assert_eq!(fs.create_dir(&made).unwrap_err().kind(), "io");

        let deep = work.join("missing/child");
        assert_eq!(fs.create_dir(&deep).unwrap_err().kind(), "not_found");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn rename_moves_within_the_same_directory() {
        let data = temp_dir("data-ren");
        let work = temp_dir("work-ren");
        let fs = fs_with(&data, vec![]);
        let a = work.join("a.txt");
        let b = work.join("b.txt");
        std::fs::write(&a, "hello").unwrap();
        fs.rename(&a, &b).unwrap();
        assert!(!a.exists());
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "hello");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// 找一个可写、与 `primary` 不同设备的目录。
    ///
    /// 任务书写的是 `/dev/shm`，但 `/dev` 在策略里是只读的内核接口——
    /// 写入会被策略拒绝，跨盘这一步根本走不到。所以按 /run/user/<uid> →
    /// /var/tmp → /run 的顺序找；都同设备就可见地跳过。
    fn other_device_dir(primary: &Path, tag: &str) -> Option<PathBuf> {
        let euid = unsafe { libc::geteuid() };
        let primary_dev = fs::metadata(primary).ok()?.dev();
        let candidates = [
            PathBuf::from(format!("/run/user/{euid}")),
            PathBuf::from("/var/tmp"),
            PathBuf::from("/run"),
        ];
        for base in candidates {
            if !base.is_dir() {
                continue;
            }
            let Ok(meta) = fs::metadata(&base) else {
                continue;
            };
            if meta.dev() == primary_dev {
                continue;
            }
            let dir = base.join(format!("zaobot-files-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            if fs::create_dir_all(&dir).is_err() {
                continue;
            }
            if fs::metadata(&dir).map(|m| m.dev()).ok() == Some(meta.dev()) {
                return Some(dir);
            }
            let _ = fs::remove_dir_all(&dir);
        }
        None
    }

    #[test]
    fn rename_across_devices_is_an_explicit_error() {
        let data = temp_dir("data-xdev");
        let work = temp_dir("work-xdev");
        let Some(other) = other_device_dir(&work, "xdev") else {
            eprintln!("跳过：找不到与临时目录不同设备的可写目录");
            let _ = std::fs::remove_dir_all(&data);
            let _ = std::fs::remove_dir_all(&work);
            return;
        };
        let fs = fs_with(&data, vec![]);
        let src = work.join("move-me");
        std::fs::write(&src, "x").unwrap();
        let err = fs.rename(&src, &other.join("moved")).unwrap_err();
        assert_eq!(err.kind(), "io");
        assert!(err.to_string().contains("跨盘"), "{err}");
        assert!(src.exists(), "失败后源文件应当还在");
        assert!(!other.join("moved").exists(), "不该偷偷复制");
        let _ = std::fs::remove_dir_all(&other);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn copy_file_and_directory_recursively() {
        let data = temp_dir("data-cp");
        let work = temp_dir("work-cp");
        let fs = fs_with(&data, vec![]);
        let src = work.join("tree");
        std::fs::create_dir_all(src.join("sub")).unwrap();
        std::fs::write(src.join("a.txt"), "aa").unwrap();
        std::fs::write(src.join("sub/b.txt"), "bbb").unwrap();
        let dst = work.join("copy");
        let bytes = fs.copy(&src, &dst, false).unwrap();
        assert_eq!(bytes, 5);
        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "aa");
        assert_eq!(
            std::fs::read_to_string(dst.join("sub/b.txt")).unwrap(),
            "bbb"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn copy_without_overwrite_conflicts_on_existing_target() {
        let data = temp_dir("data-cp2");
        let work = temp_dir("work-cp2");
        let fs = fs_with(&data, vec![]);
        std::fs::write(work.join("a"), "a").unwrap();
        std::fs::write(work.join("b"), "b").unwrap();
        assert_eq!(
            fs.copy(&work.join("a"), &work.join("b"), false)
                .unwrap_err()
                .kind(),
            "conflict"
        );
        assert_eq!(std::fs::read_to_string(work.join("b")).unwrap(), "b");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn copy_overwrite_replaces_the_target() {
        let data = temp_dir("data-cp3");
        let work = temp_dir("work-cp3");
        let fs = fs_with(&data, vec![]);
        std::fs::write(work.join("a"), "new").unwrap();
        std::fs::write(work.join("b"), "old").unwrap();
        fs.copy(&work.join("a"), &work.join("b"), true).unwrap();
        assert_eq!(std::fs::read_to_string(work.join("b")).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn copy_of_a_symlink_copies_the_link_not_the_target() {
        let data = temp_dir("data-cp4");
        let work = temp_dir("work-cp4");
        let fs = fs_with(&data, vec![]);
        let target = work.join("target");
        std::fs::write(&target, "data").unwrap();
        let link = work.join("link");
        symlink(&target, &link).unwrap();
        let copied = work.join("copied-link");
        fs.copy(&link, &copied, false).unwrap();
        assert!(
            fs::symlink_metadata(&copied)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&copied).unwrap(), target);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn copy_into_its_own_subdirectory_is_refused() {
        let data = temp_dir("data-cp5");
        let work = temp_dir("work-cp5");
        let fs = fs_with(&data, vec![]);
        let src = work.join("src");
        std::fs::create_dir(&src).unwrap();
        let err = fs.copy(&src, &src.join("inner"), false).unwrap_err();
        assert!(err.to_string().contains("子目录"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn delete_reports_files_dirs_and_bytes() {
        let data = temp_dir("data-del");
        let work = temp_dir("work-del");
        let fs = fs_with(&data, vec![]);
        let root = work.join("doomed");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a"), "12345").unwrap();
        std::fs::write(root.join("sub/b"), "123").unwrap();
        let stats = fs.delete(&root).unwrap();
        assert_eq!(stats.files, 2);
        assert_eq!(stats.dirs, 2, "根目录与 sub 都算目录");
        assert_eq!(stats.bytes, 8);
        assert!(!root.exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn deleting_a_symlink_keeps_the_target() {
        let data = temp_dir("data-del2");
        let work = temp_dir("work-del2");
        let fs = fs_with(&data, vec![]);
        let target = work.join("keep");
        std::fs::write(&target, "keep").unwrap();
        let link = work.join("link");
        symlink(&target, &link).unwrap();
        let stats = fs.delete(&link).unwrap();
        assert_eq!(stats.files, 1);
        assert!(!link.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn delete_refuses_root_and_the_data_dir() {
        let data = temp_dir("data-del3");
        let fs = fs_with(&data, vec![]);
        assert_eq!(fs.delete(Path::new("/")).unwrap_err().kind(), "forbidden");
        assert_eq!(fs.delete(&data).unwrap_err().kind(), "forbidden");
        assert!(data.exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn delete_of_readonly_and_forbidden_paths_is_refused() {
        let data = temp_dir("data-del4");
        let fs = fs_with(&data, vec![]);
        std::fs::write(data.join("zaobot.db"), "x").unwrap();
        assert_eq!(
            fs.delete(&data.join("zaobot.db")).unwrap_err().kind(),
            "forbidden"
        );
        if Path::new("/proc/version").exists() {
            assert_eq!(
                fs.delete(Path::new("/proc/version")).unwrap_err().kind(),
                "forbidden"
            );
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn chmod_changes_the_mode() {
        let data = temp_dir("data-chm");
        let work = temp_dir("work-chm");
        let fs = fs_with(&data, vec![]);
        let file = work.join("a");
        std::fs::write(&file, "x").unwrap();
        fs.chmod(&file, 0o640).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, 0o640);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn chmod_rejects_modes_above_07777() {
        let data = temp_dir("data-chm2");
        let fs = fs_with(&data, vec![]);
        let err = fs.chmod(&data, 0o77777).unwrap_err();
        assert!(err.to_string().contains("7777"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn chmod_refuses_forbidden_files_but_allows_host_config() {
        let data = temp_dir("data-chm3");
        let root = temp_dir("host-chm3");
        let fs = fs_with(&data, vec![root.clone()]);
        std::fs::write(data.join("zaobot.db"), "x").unwrap();
        assert_eq!(
            fs.chmod(&data.join("zaobot.db"), 0o600).unwrap_err().kind(),
            "forbidden"
        );
        let conf = root.join("nginx.conf");
        std::fs::write(&conf, "x").unwrap();
        fs.chmod(&conf, 0o600).unwrap();
        assert_eq!(fs::metadata(&conf).unwrap().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rename_refuses_a_forbidden_source() {
        let data = temp_dir("data-ren2");
        let work = temp_dir("work-ren2");
        let fs = fs_with(&data, vec![]);
        std::fs::write(data.join("master.key"), "x").unwrap();
        assert_eq!(
            fs.rename(&data.join("master.key"), &work.join("stolen"))
                .unwrap_err()
                .kind(),
            "forbidden"
        );
        assert!(data.join("master.key").exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }
}
