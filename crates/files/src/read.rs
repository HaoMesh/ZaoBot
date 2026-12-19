//! 列目录与读文本。
//!
//! 列目录给人看的是「名字 + 类型 + 大小」；Agent 看到的是同一份清单。
//! 禁区文件（`master.key`、`zaobot.db*`、`tls/selfsigned.key`、`zaobot.lock`）
//! 连条目都不出现——不是点了才报错（ADR-016 决策一）。
//!
//! 读文本只接受 UTF-8（含 BOM），只读前 2 MB，`rev` 是原始字节的
//! SHA-256：它是并发校验的判断依据，碰撞不可接受。

use crate::policy::{FORBIDDEN_MESSAGE, looks_like_private_key};
use crate::{DEFAULT_LIST_LIMIT, FileError, FileSystem, io_err, rev_of};
use serde::Serialize;
use std::fs;
use std::io::Read;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
const TEMP_PREFIXES: [&str; 2] = [".zaobot-tmp-", ".zaobot-upload-"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Socket,
    Pipe,
    Device,
    Other,
}

impl EntryKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Dir => "dir",
            Self::Symlink => "symlink",
            Self::Socket => "socket",
            Self::Pipe => "pipe",
            Self::Device => "device",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub kind: EntryKind,
    pub size: u64,
    /// 权限位（不含类型）。
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub mtime: i64,
    pub link_target: Option<String>,
    /// 软链跟随后的目标类型：界面据此决定 Enter 是进入目录还是打开编辑器。
    /// 断链 / ELOOP / 无权限时为 `None`；非软链恒为 `None`。
    pub link_kind: Option<EntryKind>,
    /// 软链时解析后的访问等级，供界面标「链到禁区」。
    pub access: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Listing {
    pub entries: Vec<FileEntry>,
    pub total: usize,
    pub truncated: bool,
    /// 这个目录本身的访问等级：free / host_config / readonly。
    pub access: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Eol {
    Lf,
    Crlf,
    Mixed,
}

impl Eol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "lf",
            Self::Crlf => "crlf",
            Self::Mixed => "mixed",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct TextFile {
    /// 原样内容（含 BOM）。换行风格由上层按 `eol` 还原。
    pub content: String,
    pub size: u64,
    pub mtime: i64,
    pub mode: u32,
    pub bom: bool,
    pub eol: Eol,
    /// 打开时算的内容哈希（原始字节的 SHA-256），保存时回传。
    pub rev: String,
    /// free / host_config / readonly。
    pub access: String,
}

impl FileSystem {
    /// 列一层目录。`limit == 0` 用缺省 2000 条。
    ///
    /// 排序：目录在前，然后按名字（不区分大小写）。超过上限的条目
    /// 只数不 stat（大目录不能因为要总数就把每个 inode 拉一遍）。
    pub fn list_dir(&self, path: &Path, limit: usize) -> Result<Listing, FileError> {
        let resolved = self.policy().classify(path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
        }
        let meta = fs::metadata(&resolved.real).map_err(|e| io_err(path, &e))?;
        if !meta.is_dir() {
            return Err(FileError::NotFound(format!(
                "{}（不是目录）",
                path.display()
            )));
        }
        let limit = if limit == 0 {
            DEFAULT_LIST_LIMIT
        } else {
            limit
        };

        let mut entries = Vec::new();
        let mut total = 0usize;
        let iter = fs::read_dir(&resolved.real).map_err(|e| io_err(path, &e))?;
        for entry in iter.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_internal_name(&name) {
                continue;
            }
            let entry_path = resolved.real.join(&name);
            // 禁区条目连名字都不列。这一步不 stat，够便宜。
            if self.policy().is_forbidden(&entry_path) {
                continue;
            }
            if entries.len() >= limit {
                // 只数不 stat；竞态里条目消失会多算一条，接受这一点。
                total += 1;
                continue;
            }
            // 列完被删的条目跳过该条，不整体失败。
            let Ok(lmeta) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            let file_type = lmeta.file_type();
            let (kind, link_target, link_kind, access) = if file_type.is_symlink() {
                let target = fs::read_link(&entry_path)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned());
                // 跟随链接一次：目标类型让界面知道「链到目录」还是「链到文件」。
                // 断链 / ELOOP / 无权限都只是 `None`，照常列出，不报错。
                let followed = fs::metadata(&entry_path).ok();
                let link_kind = followed.as_ref().map(|m| kind_of(&m.file_type()));
                // 软链本身可以显示，界面据此标「链到禁区」。断链没有可解析的等级。
                let access = if followed.is_some() {
                    self.policy()
                        .classify(&entry_path)
                        .ok()
                        .map(|r| r.access.as_str().to_string())
                } else {
                    None
                };
                (EntryKind::Symlink, target, link_kind, access)
            } else {
                (kind_of(&file_type), None, None, None)
            };
            total += 1;
            entries.push(FileEntry {
                name,
                kind,
                size: lmeta.len(),
                mode: lmeta.mode() & 0o7777,
                uid: lmeta.uid(),
                gid: lmeta.gid(),
                mtime: lmeta.mtime(),
                link_target,
                link_kind,
                access,
            });
        }

        entries.sort_by(|a, b| {
            let dir_a = a.kind == EntryKind::Dir;
            let dir_b = b.kind == EntryKind::Dir;
            dir_b
                .cmp(&dir_a)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.name.cmp(&b.name))
        });
        let truncated = total > entries.len();
        Ok(Listing {
            entries,
            total,
            truncated,
            access: resolved.access.as_str().to_string(),
        })
    }

    /// 读 UTF-8 文本。只接受普通文件；超过 `max_bytes` 不读，直接 `TooLarge`。
    ///
    /// 打开用 `O_NONBLOCK | O_NOFOLLOW`，随后对打开的 fd 做 fstat：
    /// FIFO 不会卡在 open 上，设备、socket、目录在读取前就被拒绝；
    /// 读取量由 [`read_bounded`] 限制在 `max_bytes + 1` 以内，绝不无界读。
    pub fn read_text(&self, path: &Path, max_bytes: u64) -> Result<TextFile, FileError> {
        let resolved = self.policy().classify(path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()));
        }
        let mut file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(&resolved.real)
            .map_err(|e| io_err(path, &e))?;
        // fstat 绑定在已打开的 fd 上：open 之后路径再被换成 FIFO/设备也认得出。
        let meta = file.metadata().map_err(|e| io_err(path, &e))?;
        if meta.is_dir() {
            return Err(FileError::NotFound(format!(
                "{}（是目录，不是文本文件）",
                path.display()
            )));
        }
        if !meta.file_type().is_file() {
            return Err(FileError::Io(format!(
                "{}（不是普通文件，不能当作文本读取）",
                path.display()
            )));
        }
        let size = meta.len();
        if size > max_bytes {
            return Err(FileError::TooLarge {
                size,
                max: max_bytes,
            });
        }
        let raw = read_bounded(&mut file, size, max_bytes).map_err(|e| io_err(path, &e))?;
        if raw.len() as u64 > max_bytes {
            return Err(FileError::TooLarge {
                size: raw.len() as u64,
                max: max_bytes,
            });
        }
        text_file_from(
            &raw,
            meta.mtime(),
            meta.mode() & 0o7777,
            resolved.access.as_str().to_string(),
        )
    }

    /// Agent 的读入口：禁区 → `Forbidden`，凭据清单 → `Secret`，
    /// 最后再做一道内容检查（`.pem` 可能是证书也可能是私钥）。
    pub fn read_text_for_agent(&self, path: &Path, max_bytes: u64) -> Result<TextFile, FileError> {
        let resolved = self.policy().classify_for_agent(path)?;
        let file = self.read_text(&resolved.real, max_bytes)?;
        if looks_like_private_key(&file.content) {
            return Err(FileError::Secret(
                "文件内容看起来是私钥，Agent 不读取。需要时请在文件页自己打开。".into(),
            ));
        }
        Ok(file)
    }
}

/// 有界读取已打开的普通文件，绝不读取超过 `max_bytes + 1` 字节。
///
/// 第一段上限是 `min(size + 1, max_bytes + 1)`：`size` 来自 fstat，
/// 多读 1 字节用来发现文件在 fstat 之后变大。若第一段就读满，说明
/// fstat 报的大小偏小（文件在增长，或 procfs 这类伪文件大小恒为 0），
/// 才继续读到总上限 `max_bytes + 1`。调用方用 `raw.len() > max_bytes`
/// 判 `TooLarge`。
fn read_bounded(file: &mut fs::File, size: u64, max_bytes: u64) -> std::io::Result<Vec<u8>> {
    let total_cap = max_bytes.saturating_add(1);
    let mut cap = size.saturating_add(1).min(total_cap);
    let mut raw = Vec::new();
    loop {
        let got = file.by_ref().take(cap).read_to_end(&mut raw)?;
        if got as u64 != cap || raw.len() as u64 >= total_cap {
            break;
        }
        cap = total_cap - raw.len() as u64;
        if cap == 0 {
            break;
        }
    }
    Ok(raw)
}

/// 原始字节 → `TextFile`。`read_text`（打开文件）与备份预览共用：
/// 两条读路径的二进制/UTF-8/换行判定必须一致，不允许各写一份。
///
/// `access` 是**目标路径**的访问等级（备份内容属于目标，不按备份文件判）。
pub(crate) fn text_file_from(
    raw: &[u8],
    mtime: i64,
    mode: u32,
    access: String,
) -> Result<TextFile, FileError> {
    let probe = &raw[..raw.len().min(8192)];
    if probe.contains(&0) {
        return Err(FileError::Binary(format!(
            "二进制文件，不能当文本编辑（{} 字节）",
            raw.len()
        )));
    }
    let content = std::str::from_utf8(raw)
        .map_err(|_| FileError::BadEncoding(format!("不是 UTF-8（{} 字节）", raw.len())))?
        .to_string();
    let bom = raw.starts_with(&BOM);
    let eol = detect_eol(&content);
    Ok(TextFile {
        content,
        size: raw.len() as u64,
        mtime,
        mode,
        bom,
        eol,
        rev: rev_of(raw),
        access,
    })
}

/// 文件页内部临时文件（原子写 / 上传）的名字前缀。列表、用量递归与名称
/// 搜索都跳过它们：写到一半的临时产物不是用户文件，不该出现在结果或统计里。
pub(crate) fn is_internal_name(name: &str) -> bool {
    TEMP_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

pub(crate) fn kind_of(file_type: &fs::FileType) -> EntryKind {
    if file_type.is_symlink() {
        EntryKind::Symlink
    } else if file_type.is_dir() {
        EntryKind::Dir
    } else if file_type.is_socket() {
        EntryKind::Socket
    } else if file_type.is_fifo() {
        EntryKind::Pipe
    } else if file_type.is_block_device() || file_type.is_char_device() {
        EntryKind::Device
    } else if file_type.is_file() {
        EntryKind::File
    } else {
        EntryKind::Other
    }
}

/// 全是 CRLF → Crlf；没有 CRLF → Lf；都有 → Mixed。孤立的 `\r` 不计。
fn detect_eol(content: &str) -> Eol {
    let crlf = content.matches("\r\n").count();
    let lf = content.matches('\n').count();
    if crlf == 0 {
        Eol::Lf
    } else if crlf == lf {
        Eol::Crlf
    } else {
        Eol::Mixed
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
            "zaobot-files-read-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn fs_with(data: &Path) -> FileSystem {
        FileSystem::new(data.to_path_buf(), vec![]).unwrap()
    }

    fn rooted() -> (PathBuf, PathBuf, FileSystem) {
        let data = temp_dir("data");
        let work = temp_dir("work");
        let fs = fs_with(&data);
        (data, work, fs)
    }

    fn mkfifo_at(path: &Path) {
        let c_path = std::ffi::CString::new(path.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: mkfifo 是纯 FFI；路径来自本测试自己的临时目录。
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o644) };
        assert_eq!(rc, 0);
    }

    /// 在独立线程里读并限时等待：回归时若 open 又阻塞在 FIFO 上，测试会失败而不是挂死。
    fn read_text_within(
        fs: FileSystem,
        path: PathBuf,
        max_bytes: u64,
        wait: std::time::Duration,
    ) -> Result<Result<TextFile, FileError>, std::sync::mpsc::RecvTimeoutError> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(fs.read_text(&path, max_bytes));
        });
        rx.recv_timeout(wait)
    }

    #[test]
    fn directories_come_first_then_case_insensitive_names() {
        let (_data, work, fs) = rooted();
        std::fs::create_dir(work.join("zdir")).unwrap();
        std::fs::create_dir(work.join("Adir")).unwrap();
        for name in ["beta.txt", "Alpha.txt", "gamma.txt"] {
            std::fs::write(work.join(name), b"x").unwrap();
        }
        let listing = fs.list_dir(&work, 0).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Adir", "zdir", "Alpha.txt", "beta.txt", "gamma.txt"]
        );
        assert_eq!(listing.entries[0].kind, EntryKind::Dir);
        assert_eq!(listing.access, "free");
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn hidden_files_are_listed() {
        let (_data, work, fs) = rooted();
        std::fs::write(work.join(".env"), b"a=b").unwrap();
        std::fs::write(work.join(".hidden"), b"h").unwrap();
        std::fs::write(work.join("visible"), b"v").unwrap();
        let listing = fs.list_dir(&work, 0).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&".env"));
        assert!(names.contains(&".hidden"));
        assert!(names.contains(&"visible"));
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn limit_truncates_but_reports_the_full_total() {
        let (_data, work, fs) = rooted();
        for i in 0..12 {
            std::fs::write(work.join(format!("f{i:02}")), b"x").unwrap();
        }
        let listing = fs.list_dir(&work, 5).unwrap();
        assert_eq!(listing.entries.len(), 5);
        assert_eq!(listing.total, 12);
        assert!(listing.truncated);
        let full = fs.list_dir(&work, 0).unwrap();
        assert_eq!(full.entries.len(), 12);
        assert!(!full.truncated);
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn internal_temp_files_are_hidden() {
        let (_data, work, fs) = rooted();
        std::fs::write(work.join(".zaobot-tmp-12345678"), b"t").unwrap();
        std::fs::write(work.join(".zaobot-upload-abcdef01"), b"u").unwrap();
        std::fs::write(work.join("real.txt"), b"r").unwrap();
        let listing = fs.list_dir(&work, 0).unwrap();
        let names: Vec<&str> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["real.txt"]);
        assert_eq!(listing.total, 1);
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn forbidden_files_are_not_even_listed() {
        let data = temp_dir("hidden-data");
        std::fs::create_dir_all(data.join("tls")).unwrap();
        for name in [
            "master.key",
            "zaobot.db",
            "zaobot.db-wal",
            "zaobot.db-shm",
            "zaobot.lock",
        ] {
            std::fs::write(data.join(name), b"x").unwrap();
        }
        std::fs::write(data.join("tls/selfsigned.key"), b"x").unwrap();
        std::fs::write(data.join("tls/selfsigned.crt"), b"x").unwrap();
        std::fs::write(data.join("logs"), b"not a dir").unwrap();
        let fs = fs_with(&data);

        let names: Vec<String> = fs
            .list_dir(&data, 0)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect();
        for forbidden in [
            "master.key",
            "zaobot.db",
            "zaobot.db-wal",
            "zaobot.db-shm",
            "zaobot.lock",
        ] {
            assert!(
                !names.iter().any(|n| n == forbidden),
                "{forbidden} 不该出现"
            );
        }
        assert!(names.contains(&"tls".to_string()));
        let tls_names: Vec<String> = fs
            .list_dir(&data.join("tls"), 0)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert_eq!(tls_names, vec!["selfsigned.crt"]);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn symlink_entries_show_target_and_resolved_access() {
        let (data, work, fs) = rooted();
        std::fs::write(data.join("master.key"), b"k").unwrap();
        std::fs::write(work.join("plain.txt"), b"p").unwrap();
        symlink(work.join("plain.txt"), work.join("link-plain")).unwrap();
        symlink(data.join("master.key"), work.join("link-secret")).unwrap();
        symlink(work.join("gone"), work.join("link-broken")).unwrap();
        let listing = fs.list_dir(&work, 0).unwrap();
        let by_name = |n: &str| {
            listing
                .entries
                .iter()
                .find(|e| e.name == n)
                .unwrap()
                .clone()
        };

        let plain = by_name("link-plain");
        assert_eq!(plain.kind, EntryKind::Symlink);
        assert!(plain.link_target.unwrap().ends_with("plain.txt"));
        assert_eq!(plain.link_kind, Some(EntryKind::File));
        assert_eq!(plain.access.as_deref(), Some("free"));

        let secret = by_name("link-secret");
        assert_eq!(secret.link_kind, Some(EntryKind::File));
        assert_eq!(secret.access.as_deref(), Some("forbidden"));

        let broken = by_name("link-broken");
        assert_eq!(broken.kind, EntryKind::Symlink);
        assert_eq!(broken.link_kind, None, "断链没有可解析的目标类型");
        assert_eq!(broken.access, None, "断链没有可解析的访问等级");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn symlink_entries_report_the_followed_target_kind() {
        let (_data, work, fs) = rooted();
        std::fs::create_dir(work.join("real-dir")).unwrap();
        std::fs::write(work.join("real.txt"), b"x").unwrap();
        let fifo = work.join("real-pipe");
        mkfifo_at(&fifo);
        let socket = work.join("real.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        symlink(work.join("real-dir"), work.join("link-dir")).unwrap();
        symlink(work.join("real.txt"), work.join("link-file")).unwrap();
        symlink(&fifo, work.join("link-pipe")).unwrap();
        symlink(&socket, work.join("link-socket")).unwrap();
        // /dev/null 在测试机上总是存在，用来覆盖 device 分支。
        symlink("/dev/null", work.join("link-device")).unwrap();
        symlink(work.join("gone"), work.join("link-broken")).unwrap();
        // ELOOP：a → b → a，跟随失败也不能影响列表。
        symlink(work.join("loop-b"), work.join("loop-a")).unwrap();
        symlink(work.join("loop-a"), work.join("loop-b")).unwrap();

        let listing = fs.list_dir(&work, 0).unwrap();
        let by_name = |n: &str| {
            listing
                .entries
                .iter()
                .find(|e| e.name == n)
                .unwrap()
                .clone()
        };

        assert_eq!(by_name("link-dir").kind, EntryKind::Symlink);
        assert_eq!(by_name("link-dir").link_kind, Some(EntryKind::Dir));
        assert_eq!(by_name("link-file").link_kind, Some(EntryKind::File));
        assert_eq!(by_name("link-pipe").link_kind, Some(EntryKind::Pipe));
        assert_eq!(by_name("link-socket").link_kind, Some(EntryKind::Socket));
        assert_eq!(by_name("link-device").link_kind, Some(EntryKind::Device));
        assert_eq!(by_name("link-broken").link_kind, None);
        assert_eq!(by_name("loop-a").link_kind, None, "ELOOP 不报错，填 None");
        // 非软链不填 link_kind。
        assert_eq!(by_name("real-dir").link_kind, None);
        assert_eq!(by_name("real.txt").link_kind, None);
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn sockets_and_pipes_get_their_own_kind() {
        let (_data, work, fs) = rooted();
        mkfifo_at(&work.join("a-pipe"));
        let listing = fs.list_dir(&work, 0).unwrap();
        assert_eq!(listing.entries[0].kind, EntryKind::Pipe);
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reading_a_regular_utf8_file_reports_mode_hash_and_eol() {
        let (_data, work, fs) = rooted();
        let path = work.join("a.txt");
        std::fs::write(&path, "hello\nworld\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let text = fs.read_text(&path, 2 * 1024 * 1024).unwrap();
        assert_eq!(text.content, "hello\nworld\n");
        assert_eq!(text.eol, Eol::Lf);
        assert!(!text.bom);
        assert_eq!(text.access, "free");
        assert_eq!(text.mode, 0o640);
        assert_eq!(text.rev, rev_of("hello\nworld\n".as_bytes()));
        assert_eq!(text.size, 12);
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn bom_is_kept_in_the_content_and_flagged() {
        let (_data, work, fs) = rooted();
        let path = work.join("bom.txt");
        let mut bytes = BOM.to_vec();
        bytes.extend_from_slice(b"hi\n");
        std::fs::write(&path, &bytes).unwrap();
        let text = fs.read_text(&path, 1024).unwrap();
        assert!(text.bom);
        assert!(text.content.starts_with('\u{FEFF}'));
        assert_eq!(text.rev, rev_of(&bytes));
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn eol_detection_covers_all_three_cases() {
        assert_eq!(detect_eol("a\nb\n"), Eol::Lf);
        assert_eq!(detect_eol("a\r\nb\r\n"), Eol::Crlf);
        assert_eq!(detect_eol("a\r\nb\n"), Eol::Mixed);
        assert_eq!(detect_eol("no newline"), Eol::Lf);
        assert_eq!(detect_eol("lone\rcr"), Eol::Lf);
    }

    #[test]
    fn crlf_file_reports_crlf_and_keeps_bytes() {
        let (_data, work, fs) = rooted();
        let path = work.join("crlf.txt");
        std::fs::write(&path, b"a\r\nb\r\n").unwrap();
        let text = fs.read_text(&path, 1024).unwrap();
        assert_eq!(text.eol, Eol::Crlf);
        assert_eq!(text.content.as_bytes(), b"a\r\nb\r\n");
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn nul_bytes_mean_binary() {
        let (_data, work, fs) = rooted();
        let path = work.join("bin.dat");
        std::fs::write(&path, b"abc\0def").unwrap();
        let err = fs.read_text(&path, 1024).unwrap_err();
        assert_eq!(err.kind(), "binary");
        assert!(err.to_string().contains("二进制"), "{err}");
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn non_utf8_is_bad_encoding() {
        let (_data, work, fs) = rooted();
        let path = work.join("gbk.txt");
        // 0xC4 0xE3 0xBA 0xC3 是 GBK 的「你好」，不是合法 UTF-8。
        std::fs::write(&path, [0xC4u8, 0xE3, 0xBA, 0xC3]).unwrap();
        let err = fs.read_text(&path, 1024).unwrap_err();
        assert_eq!(err.kind(), "bad_encoding");
        assert!(err.to_string().contains("UTF-8"), "{err}");
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn too_large_is_refused_before_reading() {
        let (_data, work, fs) = rooted();
        let path = work.join("big.txt");
        std::fs::write(&path, vec![b'a'; 4096]).unwrap();
        let err = fs.read_text(&path, 1024).unwrap_err();
        match err {
            FileError::TooLarge { size, max } => {
                assert_eq!(size, 4096);
                assert_eq!(max, 1024);
            }
            other => panic!("应当是 TooLarge：{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reading_a_fifo_is_refused_without_blocking() {
        let (data, work, fs) = rooted();
        let fifo = work.join("read-fifo");
        mkfifo_at(&fifo);
        let outcome = read_text_within(fs, fifo, 1024, std::time::Duration::from_secs(5))
            .expect("读 FIFO 不应该阻塞到超时");
        let err = outcome.expect_err("FIFO 不是普通文件，必须被拒绝");
        assert_eq!(err.kind(), "io", "{err}");
        assert!(format!("{err}").contains("不是普通文件"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reading_dev_zero_is_refused_as_non_regular_without_blocking() {
        let (data, work, fs) = rooted();
        let outcome = read_text_within(
            fs,
            PathBuf::from("/dev/zero"),
            1024,
            std::time::Duration::from_secs(5),
        )
        .expect("读 /dev/zero 不应该阻塞到超时");
        let err = outcome.expect_err("/dev/zero 不是普通文件，必须被拒绝");
        assert_eq!(err.kind(), "io", "{err}");
        assert!(format!("{err}").contains("不是普通文件"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn symlink_to_a_device_is_refused() {
        let (data, work, fs) = rooted();
        let link = work.join("zero-link");
        symlink("/dev/zero", &link).unwrap();
        let err = fs.read_text(&link, 1024).unwrap_err();
        assert_eq!(err.kind(), "io", "{err}");
        assert!(format!("{err}").contains("不是普通文件"), "{err}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn bounded_read_stops_an_endless_device_at_max_plus_one() {
        let mut zero = std::fs::File::open("/dev/zero").unwrap();
        // 模拟 /dev/zero 的 fstat 结果（st_size = 0）与编辑器上限 1024。
        let raw = read_bounded(&mut zero, 0, 1024).unwrap();
        assert_eq!(raw.len(), 1025, "无界设备只能读到 max_bytes + 1");
        assert!(raw.iter().all(|&b| b == 0));
        // 调用方此时必然走 raw.len() > max_bytes 的 TooLarge 分支。
        assert!(raw.len() as u64 > 1024);
    }

    #[test]
    fn regular_file_at_exactly_max_bytes_is_allowed() {
        let (data, work, fs) = rooted();
        let path = work.join("at-limit.txt");
        std::fs::write(&path, vec![b'a'; 1024]).unwrap();
        let text = fs.read_text(&path, 1024).unwrap();
        assert_eq!(text.size, 1024);
        assert_eq!(text.content.len(), 1024);
        std::fs::write(&path, vec![b'a'; 1025]).unwrap();
        match fs.read_text(&path, 1024).unwrap_err() {
            FileError::TooLarge { size, max } => {
                assert_eq!(size, 1025);
                assert_eq!(max, 1024);
            }
            other => panic!("应当是 TooLarge：{other:?}"),
        }
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn zero_stat_size_regular_file_is_not_silently_truncated() {
        let (_data, work, fs) = rooted();
        // procfs 的 st_size 恒为 0，内容却非空；没有「首段读满后继续读」
        // 就会只返回 1 个字节却被当成完整文本。
        let path = Path::new("/proc/version");
        assert_eq!(std::fs::metadata(path).unwrap().len(), 0);
        let expected = std::fs::read_to_string(path).unwrap();
        assert!(expected.len() > 1);
        let text = fs.read_text(path, 64 * 1024).unwrap();
        assert_eq!(text.content, expected);
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reading_a_directory_is_refused() {
        let (_data, work, fs) = rooted();
        let err = fs.read_text(&work, 1024).unwrap_err();
        assert_eq!(err.kind(), "not_found");
        let _ = std::fs::remove_dir_all(&_data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reading_a_forbidden_file_is_refused() {
        let data = temp_dir("read-forbidden");
        std::fs::write(data.join("master.key"), b"secret").unwrap();
        let fs = fs_with(&data);
        let err = fs.read_text(&data.join("master.key"), 1024).unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        assert_eq!(err.to_string(), FORBIDDEN_MESSAGE);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_reader_rejects_secret_paths() {
        let (data, work, fs) = rooted();
        std::fs::create_dir_all(work.join(".ssh")).unwrap();
        std::fs::write(work.join(".ssh/id_rsa"), b"key").unwrap();
        let err = fs
            .read_text_for_agent(&work.join(".ssh/id_rsa"), 1024)
            .unwrap_err();
        assert_eq!(err.kind(), "secret");
        // authorized_keys 是例外
        std::fs::write(work.join(".ssh/authorized_keys"), b"ssh-ed25519 aaa").unwrap();
        assert!(
            fs.read_text_for_agent(&work.join(".ssh/authorized_keys"), 1024)
                .is_ok()
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn agent_reader_rejects_pem_that_is_really_a_private_key() {
        let (data, work, fs) = rooted();
        let path = work.join("bundle.pem");
        std::fs::write(
            &path,
            "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----\n",
        )
        .unwrap();
        let err = fs.read_text_for_agent(&path, 1024).unwrap_err();
        assert_eq!(err.kind(), "secret");
        assert!(err.to_string().contains("私钥"), "{err}");
        // 证书链不进拒绝清单
        let cert = work.join("chain.pem");
        std::fs::write(
            &cert,
            "-----BEGIN CERTIFICATE-----\nabc\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        assert!(fs.read_text_for_agent(&cert, 1024).is_ok());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn agent_reader_allows_ordinary_configs() {
        let (data, work, fs) = rooted();
        let path = work.join("nginx.conf");
        std::fs::write(&path, "server { listen 80; }\n").unwrap();
        let text = fs.read_text_for_agent(&path, 1024).unwrap();
        assert_eq!(text.content, "server { listen 80; }\n");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }
}
