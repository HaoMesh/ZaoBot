//! 原子写、宿主配置备份与上传落盘。
//!
//! 写入一律「同目录临时文件 → fsync → rename 覆盖 → fsync 目录」
//! （ADR-016 决策二）。rename 是原子的，中途崩溃不会留下半截配置。
//!
//! 宿主配置根的备份放在 `<data_dir>/backups/files/`。这与剧本
//! `file_write` 的原文件旁 `.bak-zaobot-<unix>` 是两套机制，各管各的。

use crate::policy::Access;
use crate::{
    BACKUP_KEEP, FileError, FileSystem, MAX_TEXT_BYTES, escape_path, io_err, random_hex8, rev_of,
    timestamp_compact,
};
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

/// 保存时回传的并发凭据（打开文件时拿到，保存时校验）。
#[derive(Debug, Clone, Serialize)]
pub struct Expect {
    pub rev: String,
    pub mtime: i64,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteOutcome {
    pub rev: String,
    /// HostConfig 时非空。
    pub backup: Option<PathBuf>,
}

/// 上传槽位：HTTP 层只管往 `temp` 里灌字节，规则都在这里。
#[derive(Debug, Clone)]
pub struct UploadSlot {
    /// 目标同目录的临时文件，`.zaobot-upload-<8 hex>`。
    pub temp: PathBuf,
    /// 解析后的最终路径。
    pub dest: PathBuf,
    pub overwrite: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UploadOutcome {
    pub bytes: u64,
    pub backup: Option<PathBuf>,
}

impl FileSystem {
    /// 保存文本。`expect == None` 是强制覆盖（新建时用）。
    pub fn write_text(
        &self,
        path: &Path,
        content: &str,
        expect: Option<&Expect>,
        backup_dir: &Path,
    ) -> Result<WriteOutcome, FileError> {
        let resolved = self.policy().classify(path)?;
        self.ensure_writable(&resolved.access)?;
        let target = resolved.real.clone();
        let existing = fs::symlink_metadata(&target).ok();

        if let (true, Some(expect)) = (existing.is_some(), expect) {
            self.check_expect(&target, expect)?;
        }

        let backup = if existing.is_some() && resolved.access == Access::HostConfig {
            Some(backup_to(backup_dir, &target)?)
        } else {
            None
        };

        atomic_write(&target, content.as_bytes(), existing.as_ref())?;

        Ok(WriteOutcome {
            rev: rev_of(content.as_bytes()),
            backup,
        })
    }

    /// 宿主配置的备份入口。非 HostConfig 或目标不存在返回 `None`。
    /// M15-02 的上传覆盖会调它。
    pub fn backup_host_config(&self, real: &Path) -> Result<Option<PathBuf>, FileError> {
        if fs::symlink_metadata(real).is_err() {
            return Ok(None);
        }
        let resolved = self.policy().classify(real)?;
        if resolved.access != Access::HostConfig {
            return Ok(None);
        }
        Ok(Some(backup_to(&self.backup_dir(), &resolved.real)?))
    }

    /// 上传开始：检查策略与冲突，占一个同目录临时文件。
    pub fn begin_upload(&self, dest: &Path, overwrite: bool) -> Result<UploadSlot, FileError> {
        let resolved = self.policy().classify(dest)?;
        self.ensure_writable(&resolved.access)?;
        if !overwrite && resolved.real.exists() {
            return Err(FileError::Conflict {
                path: dest.display().to_string(),
                current: None,
            });
        }
        if resolved.real.is_dir() {
            return Err(FileError::Conflict {
                path: dest.display().to_string(),
                current: None,
            });
        }
        let dir = resolved
            .real
            .parent()
            .ok_or_else(|| FileError::NotFound(resolved.real.display().to_string()))?;
        let temp = dir.join(format!(".zaobot-upload-{}", random_hex8()));
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| io_err(&temp, &e))?;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| io_err(&temp, &e))?;
        drop(file);
        Ok(UploadSlot {
            temp,
            dest: resolved.real,
            overwrite,
        })
    }

    /// 上传完成：再查一次冲突（防竞态）→ 宿主配置先备份 → rename。
    pub fn commit_upload(
        &self,
        slot: UploadSlot,
        backup_dir: &Path,
    ) -> Result<UploadOutcome, FileError> {
        let resolved = self.policy().classify(&slot.dest)?;
        self.ensure_writable(&resolved.access)?;
        if !slot.overwrite && resolved.real.exists() {
            return Err(FileError::Conflict {
                path: slot.dest.display().to_string(),
                current: None,
            });
        }
        let bytes = match fs::metadata(&slot.temp) {
            Ok(meta) => meta.len(),
            Err(err) => return Err(io_err(&slot.temp, &err)),
        };
        let backup = if resolved.access == Access::HostConfig && resolved.real.exists() {
            Some(backup_to(backup_dir, &resolved.real)?)
        } else {
            None
        };
        if let Err(err) = fs::rename(&slot.temp, &resolved.real) {
            let _ = fs::remove_file(&slot.temp);
            return Err(io_err(&resolved.real, &err));
        }
        if let Some(dir) = resolved.real.parent() {
            sync_dir(dir);
        }
        Ok(UploadOutcome { bytes, backup })
    }

    /// 放弃上传。幂等：临时文件已经不在也不报错。
    pub fn abort_upload(&self, slot: UploadSlot) {
        let _ = fs::remove_file(&slot.temp);
    }

    fn check_expect(&self, target: &Path, expect: &Expect) -> Result<(), FileError> {
        let meta = fs::metadata(target).map_err(|e| io_err(target, &e))?;
        if meta.len() > MAX_TEXT_BYTES {
            return Err(FileError::Conflict {
                path: target.display().to_string(),
                current: None,
            });
        }
        let raw = fs::read(target).map_err(|e| io_err(target, &e))?;
        let current_rev = rev_of(&raw);
        let conflict =
            current_rev != expect.rev || meta.len() != expect.size || meta.mtime() != expect.mtime;
        if conflict {
            return Err(FileError::Conflict {
                path: target.display().to_string(),
                current: std::str::from_utf8(&raw).ok().map(str::to_string),
            });
        }
        Ok(())
    }
}

/// 原子写字节到 `target`：同目录临时文件 → fsync → rename → fsync 目录。
///
/// `existing` 是目标当前的元数据（不存在传 `None`）：保留 mode/uid/gid，
/// 目标不存在时用 0644。策略判断、备份由调用方完成——`write_text` 与
/// `restore_backup` 共用这一段落盘逻辑，不允许各写一份 rename 顺序。
pub(crate) fn atomic_write(
    target: &Path,
    bytes: &[u8],
    existing: Option<&fs::Metadata>,
) -> Result<(), FileError> {
    let dir = target
        .parent()
        .ok_or_else(|| FileError::NotFound(target.display().to_string()))?;
    if !dir.is_dir() {
        return Err(FileError::NotFound(format!(
            "{}（父目录不是目录）",
            dir.display()
        )));
    }
    let mode = existing.map(|m| m.mode() & 0o7777).unwrap_or(0o644);
    let owner = existing.map(|m| (m.uid(), m.gid()));

    let temp = dir.join(format!(".zaobot-tmp-{}", random_hex8()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(&temp).map_err(|e| io_err(&temp, &e))?;

    if let Err(err) = fill_temp(&mut file, &temp, bytes, mode, owner) {
        let _ = fs::remove_file(&temp);
        return Err(err);
    }
    drop(file);

    if target.is_dir() {
        let _ = fs::remove_file(&temp);
        return Err(FileError::Io(format!(
            "{}（目标是目录，不能写入）",
            target.display()
        )));
    }
    fs::rename(&temp, target).map_err(|e| {
        let _ = fs::remove_file(&temp);
        io_err(target, &e)
    })?;
    sync_dir(dir);
    Ok(())
}

/// 把内容写进临时文件：设 mode、尽力继承属主、写入、fsync。
fn fill_temp(
    file: &mut File,
    temp: &Path,
    bytes: &[u8],
    mode: u32,
    owner: Option<(u32, u32)>,
) -> Result<(), FileError> {
    file.set_permissions(fs::Permissions::from_mode(mode))
        .map_err(|e| io_err(temp, &e))?;
    if let Some((uid, gid)) = owner {
        // SAFETY: fd 来自刚打开的临时文件，fchown 无副作用。
        let rc = unsafe { libc::fchown(file.as_raw_fd(), uid, gid) };
        if rc != 0 {
            tracing::warn!(
                path = %temp.display(),
                uid,
                gid,
                "继承属主失败（非 root 只能保留自己的属主），按当前用户保存"
            );
        }
    }
    use std::io::Write;
    file.write_all(bytes).map_err(|e| io_err(temp, &e))?;
    file.sync_all().map_err(|e| io_err(temp, &e))?;
    Ok(())
}

/// 尽力而为：目录 fsync 失败只记一行 warn，不把已经落盘的写入判成失败。
fn sync_dir(dir: &Path) {
    match File::open(dir) {
        Ok(handle) => {
            if let Err(err) = handle.sync_all() {
                tracing::warn!(dir = %dir.display(), %err, "目录 fsync 失败");
            }
        }
        Err(err) => tracing::warn!(dir = %dir.display(), %err, "目录打不开，跳过 fsync"),
    }
}

/// 备份到 `<dir>/<转义路径>-<YYYYmmdd-HHMMSS>`，同名保留最近 10 份。
pub(crate) fn backup_to(dir: &Path, real: &Path) -> Result<PathBuf, FileError> {
    fs::create_dir_all(dir).map_err(|e| io_err(dir, &e))?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));

    let prefix = escape_path(real);
    let stamp = timestamp_compact();
    let mut dest = dir.join(format!("{prefix}-{stamp}"));
    // 同一秒内两次保存（或两个标签页）不互相覆盖。
    let mut n = 2u32;
    while dest.exists() {
        dest = dir.join(format!("{prefix}-{stamp}-{n}"));
        n += 1;
    }
    fs::copy(real, &dest).map_err(|e| io_err(&dest, &e))?;
    let _ = fs::set_permissions(&dest, fs::Permissions::from_mode(0o600));
    prune_backups(dir, &prefix);
    Ok(dest)
}

/// 按名字排序（时间戳天然可排序），超过 `BACKUP_KEEP` 份删最旧。
fn prune_backups(dir: &Path, prefix: &str) {
    let Ok(iter) = fs::read_dir(dir) else {
        return;
    };
    let marker = format!("{prefix}-");
    let mut names: Vec<String> = iter
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with(&marker).then_some(name)
        })
        .collect();
    names.sort();
    let excess = names.len().saturating_sub(BACKUP_KEEP);
    for name in names.into_iter().take(excess) {
        let _ = fs::remove_file(dir.join(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zaobot-files-write-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path, roots: Vec<PathBuf>) -> FileSystem {
        FileSystem::new(data.to_path_buf(), roots).unwrap()
    }

    fn leftover_temps(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".zaobot-tmp-") || n.starts_with(".zaobot-upload-"))
            .collect()
    }

    #[test]
    fn writing_a_new_file_creates_it_with_content_and_rev() {
        let data = temp_dir("data-new");
        let work = temp_dir("work-new");
        let fs = fs_with(&data, vec![]);
        let target = work.join("new.txt");
        let out = fs
            .write_text(&target, "hello\n", None, &fs.backup_dir())
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "hello\n");
        assert_eq!(out.rev, rev_of(b"hello\n"));
        assert!(out.backup.is_none());
        assert!(leftover_temps(&work).is_empty());
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn overwriting_keeps_the_original_mode() {
        let data = temp_dir("data-mode");
        let work = temp_dir("work-mode");
        let fs = fs_with(&data, vec![]);
        let target = work.join("conf.txt");
        std::fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        fs.write_text(&target, "new", None, &fs.backup_dir())
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o640);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn crlf_content_is_written_verbatim() {
        let data = temp_dir("data-crlf");
        let work = temp_dir("work-crlf");
        let fs = fs_with(&data, vec![]);
        let target = work.join("crlf.txt");
        fs.write_text(&target, "a\r\nb\r\n", None, &fs.backup_dir())
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"a\r\nb\r\n");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn expect_matching_rev_mtime_and_size_succeeds() {
        let data = temp_dir("data-expect");
        let work = temp_dir("work-expect");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.txt");
        std::fs::write(&target, "one").unwrap();
        let opened = fs.read_text(&target, MAX_TEXT_BYTES).unwrap();
        let expect = Expect {
            rev: opened.rev.clone(),
            mtime: opened.mtime,
            size: opened.size,
        };
        fs.write_text(&target, "two", Some(&expect), &fs.backup_dir())
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "two");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn expect_rev_mismatch_is_a_conflict_with_current_content() {
        let data = temp_dir("data-conflict");
        let work = temp_dir("work-conflict");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.txt");
        std::fs::write(&target, "one").unwrap();
        let opened = fs.read_text(&target, MAX_TEXT_BYTES).unwrap();
        std::fs::write(&target, "brand new").unwrap();
        let expect = Expect {
            rev: opened.rev,
            mtime: opened.mtime,
            size: opened.size,
        };
        let err = fs
            .write_text(&target, "mine", Some(&expect), &fs.backup_dir())
            .unwrap_err();
        match err {
            FileError::Conflict { current, .. } => {
                assert_eq!(current.as_deref(), Some("brand new"), "要把当前内容带回去");
            }
            other => panic!("应当是 Conflict：{other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "brand new");
        assert!(leftover_temps(&work).is_empty());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn expect_mtime_or_size_mismatch_is_a_conflict() {
        let data = temp_dir("data-mtime");
        let work = temp_dir("work-mtime");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.txt");
        std::fs::write(&target, "one").unwrap();
        let opened = fs.read_text(&target, MAX_TEXT_BYTES).unwrap();

        let wrong_mtime = Expect {
            rev: opened.rev.clone(),
            mtime: opened.mtime + 5,
            size: opened.size,
        };
        assert_eq!(
            fs.write_text(&target, "x", Some(&wrong_mtime), &fs.backup_dir())
                .unwrap_err()
                .kind(),
            "conflict"
        );
        let wrong_size = Expect {
            rev: opened.rev,
            mtime: opened.mtime,
            size: opened.size + 1,
        };
        assert_eq!(
            fs.write_text(&target, "x", Some(&wrong_size), &fs.backup_dir())
                .unwrap_err()
                .kind(),
            "conflict"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn expect_is_ignored_when_the_target_does_not_exist() {
        let data = temp_dir("data-expect-new");
        let work = temp_dir("work-expect-new");
        let fs = fs_with(&data, vec![]);
        let target = work.join("fresh.txt");
        let expect = Expect {
            rev: "deadbeef".into(),
            mtime: 123,
            size: 1,
        };
        fs.write_text(&target, "fresh", Some(&expect), &fs.backup_dir())
            .unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "fresh");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn host_config_writes_leave_a_backup() {
        let data = temp_dir("data-host");
        let root = temp_dir("host-root");
        let fs = fs_with(&data, vec![root.clone()]);
        let target = root.join("nginx.conf");
        std::fs::write(&target, "old").unwrap();
        let out = fs
            .write_text(&target, "new", None, &fs.backup_dir())
            .unwrap();
        let backup = out.backup.expect("宿主配置应当有备份");
        assert!(backup.starts_with(fs.backup_dir()));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        assert_eq!(fs::metadata(&backup).unwrap().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ordinary_writes_do_not_backup() {
        let data = temp_dir("data-nobackup");
        let work = temp_dir("work-nobackup");
        let fs = fs_with(&data, vec![]);
        let target = work.join("log.txt");
        std::fs::write(&target, "old").unwrap();
        let out = fs
            .write_text(&target, "new", None, &fs.backup_dir())
            .unwrap();
        assert!(out.backup.is_none());
        assert!(!fs.backup_dir().exists(), "普通路径不该产生备份目录");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn backups_keep_only_the_latest_ten() {
        let data = temp_dir("data-keep");
        let root = temp_dir("host-keep");
        let target = root.join("site.conf");
        std::fs::write(&target, "v0").unwrap();
        let dir = data.join("backups/files");
        for i in 0..12 {
            std::fs::write(&target, format!("v{i}")).unwrap();
            backup_to(&dir, &target).unwrap();
        }
        let count = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(&escape_path(&target))
            })
            .count();
        assert_eq!(count, BACKUP_KEEP, "同名备份只保留 10 份");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn failing_write_leaves_no_temporary_file() {
        let data = temp_dir("data-fail");
        let work = temp_dir("work-fail");
        let fs = fs_with(&data, vec![]);
        // 目标是目录：临时文件写完后 rename 失败，必须删掉临时文件。
        let target = work.join("a-directory");
        std::fs::create_dir(&target).unwrap();
        let err = fs
            .write_text(&target, "x", None, &fs.backup_dir())
            .unwrap_err();
        assert_eq!(err.kind(), "io", "{err}");
        assert!(leftover_temps(&work).is_empty());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn writing_to_a_forbidden_or_readonly_path_is_refused() {
        let data = temp_dir("data-forbidden");
        let fs = fs_with(&data, vec![]);
        let err = fs
            .write_text(&data.join("master.key"), "x", None, &fs.backup_dir())
            .unwrap_err();
        assert_eq!(err.kind(), "forbidden");

        if Path::new("/proc").exists() {
            let err = fs
                .write_text(
                    Path::new("/proc/sys/kernel/hostname"),
                    "x",
                    None,
                    &fs.backup_dir(),
                )
                .unwrap_err();
            assert_eq!(err.kind(), "forbidden");
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn backup_host_config_returns_none_for_non_host_paths_and_missing_files() {
        let data = temp_dir("data-bh");
        let work = temp_dir("work-bh");
        let root = temp_dir("host-bh");
        let fs = fs_with(&data, vec![root.clone()]);
        std::fs::write(work.join("x"), "x").unwrap();
        assert_eq!(
            fs.backup_host_config(&work.join("x")).unwrap(),
            None,
            "普通路径不备份"
        );
        assert_eq!(
            fs.backup_host_config(&root.join("missing.conf")).unwrap(),
            None,
            "目标不存在不备份"
        );
        std::fs::write(root.join("real.conf"), "x").unwrap();
        assert!(
            fs.backup_host_config(&root.join("real.conf"))
                .unwrap()
                .is_some()
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_names_are_flat_and_escape_the_path() {
        let data = temp_dir("data-flat");
        let root = temp_dir("host-flat");
        let fs = fs_with(&data, vec![root.clone()]);
        std::fs::create_dir_all(root.join("conf.d")).unwrap();
        let target = root.join("conf.d/app name.conf");
        std::fs::write(&target, "x").unwrap();
        let backup = fs.backup_host_config(&target).unwrap().unwrap();
        let name = backup.file_name().unwrap().to_string_lossy().into_owned();
        let escaped = escape_path(&target.canonicalize().unwrap());
        assert!(name.starts_with(&escaped), "{name} 不以 {escaped} 开头");
        assert!(!name.contains('/'));
        assert!(name.contains("%20"), "{name}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn writing_through_a_symlink_updates_the_target() {
        let data = temp_dir("data-symlink");
        let work = temp_dir("work-symlink");
        let fs = fs_with(&data, vec![]);
        let real = work.join("real.conf");
        std::fs::write(&real, "old").unwrap();
        let link = work.join("link.conf");
        symlink(&real, &link).unwrap();
        fs.write_text(&link, "new", None, &fs.backup_dir()).unwrap();
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "new");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    // ── 上传槽位 ───────────────────────────────────────────────────────

    #[test]
    fn begin_upload_reserves_a_hidden_temp_file() {
        let data = temp_dir("data-up1");
        let work = temp_dir("work-up1");
        let fs = fs_with(&data, vec![]);
        let slot = fs.begin_upload(&work.join("new.bin"), false).unwrap();
        assert!(slot.temp.exists());
        assert!(
            slot.temp
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".zaobot-upload-")
        );
        assert_eq!(
            slot.temp.parent().unwrap(),
            work.canonicalize().unwrap().as_path()
        );
        fs.abort_upload(slot);
        assert!(leftover_temps(&work).is_empty());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn begin_upload_conflicts_when_target_exists_and_overwrite_is_false() {
        let data = temp_dir("data-up2");
        let work = temp_dir("work-up2");
        let fs = fs_with(&data, vec![]);
        std::fs::write(work.join("exists.bin"), "x").unwrap();
        let err = fs
            .begin_upload(&work.join("exists.bin"), false)
            .unwrap_err();
        assert_eq!(err.kind(), "conflict");
        assert!(leftover_temps(&work).is_empty(), "冲突时不该占临时文件");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn begin_upload_refuses_forbidden_targets() {
        let data = temp_dir("data-up3");
        let fs = fs_with(&data, vec![]);
        let err = fs.begin_upload(&data.join("zaobot.db"), true).unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn commit_upload_moves_bytes_into_place() {
        let data = temp_dir("data-up4");
        let work = temp_dir("work-up4");
        let fs = fs_with(&data, vec![]);
        let dest = work.join("payload.bin");
        let slot = fs.begin_upload(&dest, false).unwrap();
        std::fs::write(&slot.temp, b"1234567890").unwrap();
        let out = fs.commit_upload(slot, &fs.backup_dir()).unwrap();
        assert_eq!(out.bytes, 10);
        assert!(out.backup.is_none());
        assert_eq!(std::fs::read(&dest).unwrap(), b"1234567890");
        assert!(leftover_temps(&work).is_empty());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn commit_upload_backs_up_host_config_on_overwrite() {
        let data = temp_dir("data-up5");
        let root = temp_dir("host-up5");
        let fs = fs_with(&data, vec![root.clone()]);
        let dest = root.join("nginx.conf");
        std::fs::write(&dest, "old").unwrap();
        let slot = fs.begin_upload(&dest, true).unwrap();
        std::fs::write(&slot.temp, "new").unwrap();
        let out = fs.commit_upload(slot, &fs.backup_dir()).unwrap();
        let backup = out.backup.expect("覆盖宿主配置要备份");
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "new");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn commit_upload_detects_a_racing_creation() {
        let data = temp_dir("data-up6");
        let work = temp_dir("work-up6");
        let fs = fs_with(&data, vec![]);
        let dest = work.join("race.bin");
        let slot = fs.begin_upload(&dest, false).unwrap();
        std::fs::write(&dest, "someone else").unwrap();
        let err = fs.commit_upload(slot, &fs.backup_dir()).unwrap_err();
        assert_eq!(err.kind(), "conflict");
        assert_eq!(std::fs::read_to_string(&dest).unwrap(), "someone else");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn abort_upload_is_idempotent() {
        let data = temp_dir("data-up7");
        let work = temp_dir("work-up7");
        let fs = fs_with(&data, vec![]);
        let slot = fs.begin_upload(&work.join("a.bin"), false).unwrap();
        fs.abort_upload(slot.clone());
        assert!(!slot.temp.exists());
        fs.abort_upload(slot);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn upload_into_host_config_when_missing_has_no_backup() {
        let data = temp_dir("data-up8");
        let root = temp_dir("host-up8");
        let fs = fs_with(&data, vec![root.clone()]);
        let dest = root.join("fresh.conf");
        let slot = fs.begin_upload(&dest, true).unwrap();
        std::fs::write(&slot.temp, "data").unwrap();
        let out = fs.commit_upload(slot, &fs.backup_dir()).unwrap();
        assert!(out.backup.is_none());
        assert!(dest.exists());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }
}
