//! 历史版本：列出、预览与恢复宿主配置备份。
//!
//! 备份本身由 `write::backup_to` 生成：扁平名字
//! `<escape_path(real)>-<YYYYmmdd-HHMMSS>[-n]`，落在
//! `<data_dir>/backups/files/`（0600）。这里的三个入口只认「属于某个目标
//! 路径」的备份名——`name` 不是自由路径：必须 basename、无分隔符、无 `..`、
//! 精确匹配该目标的前缀。预览仍受与打开文件相同的 2 MB / UTF-8 约束；
//! 恢复按字节原样写回，先备份当前宿主配置（与保存路径同一套 `backup_to`）。

use crate::policy::{FORBIDDEN_MESSAGE, Resolved};
use crate::read::text_file_from;
use crate::write::{atomic_write, backup_to};
use crate::{BACKUP_KEEP, FileError, FileSystem, MAX_TEXT_BYTES, TextFile, escape_path, io_err};
use serde::Serialize;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// 历史版本列表的一行。`name` 同时是预览/恢复的凭据。
#[derive(Debug, Clone, Serialize)]
pub struct BackupEntry {
    pub name: String,
    pub bytes: u64,
    pub mtime: i64,
}

/// 恢复结果。`backup` 是恢复前保存的当前内容（仅 HostConfig 且目标已存在）。
#[derive(Debug, Clone, Serialize)]
pub struct RestoreOutcome {
    pub bytes: u64,
    pub backup: Option<PathBuf>,
}

impl FileSystem {
    /// 列某个目标路径的历史备份，按文件名倒序（新→旧），最多 [`BACKUP_KEEP`] 条。
    ///
    /// 只列普通文件：软链、目录、管道都不出现在历史里。备份目录还不存在
    /// 是正常状态（从没保存过宿主配置），返回空列表而不是错误。
    /// 目标本身先过策略：禁区 `Forbidden`、父目录不存在 `NotFound`。
    pub fn list_backups(&self, path: &Path) -> Result<Vec<BackupEntry>, FileError> {
        let resolved = self.resolve_backup_target(path)?;
        let marker = format!("{}-", escape_path(&resolved.real));
        let Ok(iter) = fs::read_dir(self.backup_dir()) else {
            return Ok(Vec::new());
        };
        let mut items = Vec::new();
        for entry in iter.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with(&marker) {
                continue;
            }
            // 不跟随软链：只有普通文件算历史版本。
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !meta.file_type().is_file() {
                continue;
            }
            items.push(BackupEntry {
                name,
                bytes: meta.len(),
                mtime: meta.mtime(),
            });
        }
        items.sort_by(|a, b| b.name.cmp(&a.name));
        items.truncate(BACKUP_KEEP);
        Ok(items)
    }

    /// 预览一份历史版本：与打开文件相同的 ≤ 2 MB、UTF-8 规则。
    /// `TextFile.access` 用**目标路径**的等级（内容属于目标，不是备份文件）。
    pub fn read_backup(&self, path: &Path, name: &str) -> Result<TextFile, FileError> {
        let resolved = self.resolve_backup_target(path)?;
        let (backup, meta) = self.resolve_backup_file(&resolved.real, name)?;
        if meta.len() > MAX_TEXT_BYTES {
            return Err(FileError::TooLarge {
                size: meta.len(),
                max: MAX_TEXT_BYTES,
            });
        }
        let raw = fs::read(&backup).map_err(|e| io_err(&backup, &e))?;
        if raw.len() as u64 > MAX_TEXT_BYTES {
            return Err(FileError::TooLarge {
                size: raw.len() as u64,
                max: MAX_TEXT_BYTES,
            });
        }
        text_file_from(
            &raw,
            meta.mtime(),
            meta.mode() & 0o7777,
            resolved.access.as_str().to_string(),
        )
    }

    /// 把一份历史版本恢复到目标。
    ///
    /// 顺序是重要的：目标先过策略与 `ensure_writable`；HostConfig 且目标已
    /// 存在时先保存当前内容（失败则本次恢复不落盘）；最后按字节原子写回，
    /// 保留目标原有的 mode/uid/gid（不存在时 0644）。备份字节不要求是
    /// UTF-8——恢复是原样还原，不做文本判定。
    pub fn restore_backup(
        &self,
        path: &Path,
        name: &str,
        backup_dir: &Path,
    ) -> Result<RestoreOutcome, FileError> {
        let resolved = self.resolve_backup_target(path)?;
        self.ensure_writable(&resolved.access)?;
        let (backup, _meta) = self.resolve_backup_file(&resolved.real, name)?;
        let bytes = fs::read(&backup).map_err(|e| io_err(&backup, &e))?;

        let target = resolved.real.clone();
        let existing = fs::symlink_metadata(&target).ok();
        let saved = if existing.is_some() && resolved.access == crate::Access::HostConfig {
            Some(backup_to(backup_dir, &target)?)
        } else {
            None
        };
        atomic_write(&target, &bytes, existing.as_ref())?;
        Ok(RestoreOutcome {
            bytes: bytes.len() as u64,
            backup: saved,
        })
    }

    fn resolve_backup_target(&self, path: &Path) -> Result<Resolved, FileError> {
        let resolved = self.policy().classify(path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
        }
        Ok(resolved)
    }

    /// 校验 name 并定位备份文件；只有 `<backup_dir>/<name>` 一个候选。
    fn resolve_backup_file(
        &self,
        real: &Path,
        name: &str,
    ) -> Result<(PathBuf, fs::Metadata), FileError> {
        validate_backup_name(real, name)?;
        let backup = self.backup_dir().join(name);
        let meta = fs::symlink_metadata(&backup).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                FileError::NotFound(backup.display().to_string())
            } else {
                io_err(&backup, &err)
            }
        })?;
        if !meta.file_type().is_file() {
            return Err(FileError::NotFound(format!(
                "{}（备份不是普通文件）",
                backup.display()
            )));
        }
        Ok((backup, meta))
    }
}

/// name 必须恰好是「该目标路径前缀 + 时间戳」的单个文件名。
///
/// 拒绝空串、`.`/`..`、任何分隔符（`/`、`\`）、NUL，以及不属于该目标的
/// 名字。前缀本身已把 `/` 转义成 `%2F`，这一层保证拼进备份目录后不会
/// 变成穿越路径。失败统一是 `NotFound`：不告诉调用方「名字格式错」还是
/// 「备份不存在」，两者对外同样是「没有这份历史版本」。
fn validate_backup_name(real: &Path, name: &str) -> Result<(), FileError> {
    let marker = format!("{}-", escape_path(real));
    let valid = !name.is_empty()
        && !name.chars().any(|c| matches!(c, '/' | '\\' | '\0'))
        && name != "."
        && name != ".."
        && name.len() > marker.len()
        && name.starts_with(&marker)
        && Path::new(name).components().count() == 1;
    if valid {
        Ok(())
    } else {
        Err(FileError::NotFound(format!("备份不存在：{name}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zaobot-files-backup-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path, roots: Vec<PathBuf>) -> FileSystem {
        FileSystem::new(data.to_path_buf(), roots).unwrap()
    }

    fn name_of(path: &Path) -> String {
        path.file_name().unwrap().to_string_lossy().into_owned()
    }

    fn leftover_temps(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".zaobot-tmp-"))
            .collect()
    }

    /// 手工放一份「看起来合法」的备份文件。
    fn plant_backup(fs: &FileSystem, real: &Path, stamp: &str, bytes: &[u8]) -> String {
        let dir = fs.backup_dir();
        fs::create_dir_all(&dir).unwrap();
        let name = format!("{}-{stamp}", escape_path(real));
        fs::write(dir.join(&name), bytes).unwrap();
        name
    }

    #[test]
    fn list_backups_only_lists_regular_files_of_that_path_newest_first() {
        let data = temp_dir("data-list");
        let work = temp_dir("work-list");
        let fs = fs_with(&data, vec![]);
        let target = work.join("app name.conf");
        fs::write(&target, "x").unwrap();
        let real = target.canonicalize().unwrap();
        let prefix = escape_path(&real);
        let dir = fs.backup_dir();
        fs::create_dir_all(&dir).unwrap();
        for i in 0..12 {
            fs::write(dir.join(format!("{prefix}-20260101-0000{i:02}")), b"12345").unwrap();
        }
        // 另一个路径的备份不出现。
        let other = work.join("other.conf");
        fs::write(&other, "o").unwrap();
        fs::write(
            dir.join(format!(
                "{}-20260101-000000",
                escape_path(&other.canonicalize().unwrap())
            )),
            b"other",
        )
        .unwrap();
        // 非普通文件不出现：目录与软链。
        fs::create_dir(dir.join(format!("{prefix}-20260101-000099-dir"))).unwrap();
        fs::write(dir.join("target-file"), b"t").unwrap();
        symlink(
            dir.join("target-file"),
            dir.join(format!("{prefix}-20260101-000098-link")),
        )
        .unwrap();

        let items = fs.list_backups(&target).unwrap();
        assert_eq!(items.len(), BACKUP_KEEP, "最多 10 条");
        assert_eq!(
            items[0].name,
            format!("{prefix}-20260101-000011"),
            "文件名倒序（新→旧）"
        );
        assert_eq!(
            items.last().unwrap().name,
            format!("{prefix}-20260101-000002")
        );
        assert!(
            items
                .iter()
                .all(|item| item.name.starts_with(&format!("{prefix}-")))
        );
        assert_eq!(items[0].bytes, 5);
        assert!(items[0].mtime > 0);
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn list_backups_is_empty_without_a_directory_and_rejects_forbidden_targets() {
        let data = temp_dir("data-empty");
        let work = temp_dir("work-empty");
        let fs = fs_with(&data, vec![]);
        fs::write(work.join("a.conf"), "x").unwrap();

        assert!(
            fs.list_backups(&work.join("a.conf")).unwrap().is_empty(),
            "还没有保存过宿主配置：空列表，不是错误"
        );
        assert_eq!(
            fs.list_backups(&data.join("master.key"))
                .unwrap_err()
                .kind(),
            "forbidden"
        );
        assert_eq!(
            fs.list_backups(&work.join("no-such-dir/a.conf"))
                .unwrap_err()
                .kind(),
            "not_found"
        );
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn read_backup_returns_a_textfile_from_a_matching_backup() {
        let data = temp_dir("data-read");
        let work = temp_dir("work-read");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.conf");
        fs::write(&target, "old\n").unwrap();
        let backup = backup_to(&fs.backup_dir(), &target.canonicalize().unwrap()).unwrap();

        let text = fs.read_backup(&target, &name_of(&backup)).unwrap();
        assert_eq!(text.content, "old\n");
        assert_eq!(text.size, 4);
        assert_eq!(text.rev, crate::rev_of(b"old\n"));
        assert_eq!(text.mode, 0o600, "备份文件自身是 0600");
        assert_eq!(text.access, "free", "access 看目标路径");
        assert_eq!(text.eol, crate::Eol::Lf);
        assert!(text.mtime > 0);
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn backup_names_must_be_a_basename_of_this_paths_prefix() {
        let data = temp_dir("data-name");
        let work = temp_dir("work-name");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.conf");
        let other = work.join("b.conf");
        fs::write(&target, "a").unwrap();
        fs::write(&other, "b").unwrap();
        let mine = backup_to(&fs.backup_dir(), &target.canonicalize().unwrap()).unwrap();
        let theirs = backup_to(&fs.backup_dir(), &other.canonicalize().unwrap()).unwrap();
        let name = name_of(&mine);
        let prefix = escape_path(&target.canonicalize().unwrap());
        assert!(fs.read_backup(&target, &name).is_ok());

        let bad_names = [
            String::new(),
            ".".to_string(),
            "..".to_string(),
            "../master.key".to_string(),
            format!("{prefix}-x/../master.key"),
            format!("{prefix}-x\\..\\master.key"),
            name_of(&theirs),
            "/etc/passwd".to_string(),
            // 只有前缀、没有时间戳。
            format!("{prefix}-"),
        ];
        for bad in bad_names {
            let err = fs.read_backup(&target, &bad).unwrap_err();
            assert_eq!(err.kind(), "not_found", "预览 {bad}");
            let err = fs
                .restore_backup(&target, &bad, &fs.backup_dir())
                .unwrap_err();
            assert_eq!(err.kind(), "not_found", "恢复 {bad}");
        }
        assert_eq!(fs::read_to_string(&target).unwrap(), "a", "失败不写目标");
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn read_and_restore_refuse_non_regular_backup_entries() {
        let data = temp_dir("data-nonreg");
        let work = temp_dir("work-nonreg");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.conf");
        fs::write(&target, "keep").unwrap();
        let real = target.canonicalize().unwrap();
        let dir = fs.backup_dir();
        fs::create_dir_all(&dir).unwrap();
        let dir_name = format!("{}-20260101-000000", escape_path(&real));
        fs::create_dir(dir.join(&dir_name)).unwrap();
        fs::write(dir.join("plain"), b"x").unwrap();
        let link_name = format!("{}-20260101-000001", escape_path(&real));
        symlink(dir.join("plain"), dir.join(&link_name)).unwrap();

        for name in [dir_name, link_name] {
            assert_eq!(
                fs.read_backup(&target, &name).unwrap_err().kind(),
                "not_found"
            );
            assert_eq!(
                fs.restore_backup(&target, &name, &dir).unwrap_err().kind(),
                "not_found"
            );
        }
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn preview_enforces_two_mb_utf8_and_text_rules() {
        let data = temp_dir("data-preview-rules");
        let work = temp_dir("work-preview-rules");
        let fs = fs_with(&data, vec![]);
        let target = work.join("a.conf");
        fs::write(&target, "current").unwrap();
        let real = target.canonicalize().unwrap();

        let big = plant_backup(
            &fs,
            &real,
            "20260101-000001",
            &vec![b'a'; MAX_TEXT_BYTES as usize + 1],
        );
        match fs.read_backup(&target, &big).unwrap_err() {
            FileError::TooLarge { size, max } => {
                assert_eq!(size, MAX_TEXT_BYTES + 1);
                assert_eq!(max, MAX_TEXT_BYTES);
            }
            other => panic!("应当是 TooLarge：{other:?}"),
        }

        let gbk = plant_backup(&fs, &real, "20260101-000002", &[0xC4, 0xE3, 0xBA, 0xC3]);
        assert_eq!(
            fs.read_backup(&target, &gbk).unwrap_err().kind(),
            "bad_encoding"
        );

        let binary = plant_backup(&fs, &real, "20260101-000003", b"abc\0def");
        assert_eq!(
            fs.read_backup(&target, &binary).unwrap_err().kind(),
            "binary"
        );
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn restore_writes_bytes_keeps_mode_and_leaves_no_temp_for_free_paths() {
        let data = temp_dir("data-restore-free");
        let work = temp_dir("work-restore-free");
        let fs = fs_with(&data, vec![]);
        let target = work.join("app.conf");
        fs::write(&target, "current").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let real = target.canonicalize().unwrap();
        let name = plant_backup(&fs, &real, "20260101-000000", b"restored\n");

        let out = fs.restore_backup(&target, &name, &fs.backup_dir()).unwrap();
        assert_eq!(out.bytes, 9);
        assert!(out.backup.is_none(), "免费路径恢复不先备份");
        assert_eq!(fs::read_to_string(&target).unwrap(), "restored\n");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o640);
        assert!(leftover_temps(&work).is_empty());
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn restore_creates_a_missing_target_with_0644() {
        let data = temp_dir("data-restore-new");
        let work = temp_dir("work-restore-new");
        let fs = fs_with(&data, vec![]);
        let target = work.join("fresh.conf");
        let real = work.canonicalize().unwrap().join("fresh.conf");
        let name = plant_backup(&fs, &real, "20260101-000000", b"from history");

        let out = fs.restore_backup(&target, &name, &fs.backup_dir()).unwrap();
        assert_eq!(out.bytes, 12);
        assert!(out.backup.is_none());
        assert_eq!(fs::read_to_string(&target).unwrap(), "from history");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o644);
        assert!(leftover_temps(&work).is_empty());
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }

    #[test]
    fn restoring_a_host_config_first_saves_the_current_bytes() {
        let data = temp_dir("data-restore-host");
        let root = temp_dir("root-restore-host");
        let fs = fs_with(&data, vec![root.clone()]);
        let target = root.join("nginx.conf");
        fs::write(&target, "old").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let saved_of_old = fs
            .write_text(&target, "current", None, &fs.backup_dir())
            .unwrap()
            .backup
            .expect("宿主配置保存要备份");
        assert_eq!(fs::read_to_string(&saved_of_old).unwrap(), "old");
        std::fs::write(&target, "current").unwrap();

        let name = name_of(&saved_of_old);
        let out = fs.restore_backup(&target, &name, &fs.backup_dir()).unwrap();
        assert_eq!(out.bytes, 3);
        let saved = out.backup.expect("HostConfig 恢复前必须备份当前");
        assert!(saved.starts_with(fs.backup_dir()));
        assert_eq!(fs::read_to_string(&saved).unwrap(), "current");
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(fs::metadata(&target).unwrap().mode() & 0o7777, 0o640);
        // 原备份 + 恢复前备份，都在历史里。
        assert_eq!(fs.list_backups(&target).unwrap().len(), 2);
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn restore_refuses_forbidden_targets_without_touching_them() {
        let data = temp_dir("data-restore-forbidden");
        let fs = fs_with(&data, vec![]);
        let target = data.join("master.key");
        fs::write(&target, "keep").unwrap();
        let err = fs
            .restore_backup(&target, "anything", &fs.backup_dir())
            .unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        assert_eq!(err.to_string(), FORBIDDEN_MESSAGE);
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn restoring_through_a_symlink_updates_the_real_file() {
        let data = temp_dir("data-restore-link");
        let work = temp_dir("work-restore-link");
        let fs = fs_with(&data, vec![]);
        let real = work.join("real.conf");
        fs::write(&real, "current").unwrap();
        let link = work.join("app.conf");
        symlink(&real, &link).unwrap();
        let name = plant_backup(
            &fs,
            &real.canonicalize().unwrap(),
            "20260101-000000",
            b"restored",
        );

        let out = fs.restore_backup(&link, &name, &fs.backup_dir()).unwrap();
        assert_eq!(out.bytes, 8);
        assert_eq!(fs::read_to_string(&real).unwrap(), "restored");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "恢复不能把软链替换成普通文件"
        );
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&work);
    }
}
