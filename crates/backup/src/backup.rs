//! 面板数据备份与恢复（M20-01，C3 加密）。
//!
//! 一条命令把面板的全部**状态**打成一个归档：SQLite 库（`VACUUM INTO`
//! 的一致快照，不是直接复制正在写的 `.db`）、主密钥、证书、compose 文件、
//! 站点/宿主配置备份、面板自己的 TLS 证书。日志与 `backups/db/` 明确排除——
//! 前者不是状态，后者可能有几十 GB。
//!
//! tar.gz 流一律送进 `ZAOBOTENC` 加密容器（见 `backup_crypto`），归档不能直接
//! `tar -xzf`，也不存在明文归档格式。`restore` 只接受外层 magic 为 ZAOBOTENC
//! 的归档：先解密到 0600 临时文件并完整校验，之后才进入原有的解包/校验/回滚
//! 流程。
//!
//! 恢复只在 CLI 里做，且要求面板已停止：先拿数据目录锁、再试一次 WAL 写锁，
//! 现有数据目录整体改名为 `.pre-restore-<时间戳>` 保留，解包后校验主密钥权限
//! 与库的 `quick_check`，返回成功前把库文件收紧到 0600（归档里通常是 0644，
//! 不能等首次启动才收紧）；任何一步失败都把旧目录移回来。
//!
//! 压缩/解压走系统 `tar`（与 `crates/files` 同一取舍：Debian 自带 GNU tar，
//! 不为了打包再引一个压缩库）。解包前先列条目并逐条校验，只把通过校验的
//! 名单交给 tar。

use crate::backup_crypto::{
    self, ArchiveKind, DEFAULT_CHUNK_SIZE, KdfParams, Passphrase, PassphraseSource, Prompt,
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zaobot_core::db::Db;
use zaobot_core::lock::DataDirLock;

/// MANIFEST 的格式标识。恢复时见到别的标识直接拒绝。
pub const BACKUP_FORMAT: &str = "zaobot-backup/1";

/// MANIFEST 与命令输出里明确写出的排除项。
pub const EXCLUDED: [&str; 2] = ["backups/db/", "nginx/logs/"];

/// 每次备份/恢复输出都必须带的一句。
pub const KEY_WARNING: &str = "备份包含主密钥，泄露等于泄露全部凭证。";

/// 备份里的顶层条目：源路径相对 data_dir，目标相对 staging。
/// `nginx` 的第一层子目录 `logs` 跳过；`backups` 只取 `files` 与 `sites`。
const TOPS: [(&str, &[&str]); 7] = [
    ("master.key", &[]),
    ("certs", &[]),
    ("compose", &[]),
    ("nginx", &["logs"]),
    ("backups/files", &[]),
    ("backups/sites", &[]),
    ("tls", &[]),
];

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const LIST_MAX_BYTES: usize = 64 * 1024 * 1024;
const MANIFEST_MAX_BYTES: usize = 1024 * 1024;
/// 校验/恢复解包前的上限：防止恶意归档用超高压缩比或海量小文件填满磁盘。
const MAX_ENTRIES: usize = 200_000;
const MAX_ENTRY_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;

pub struct BackupError(String);

impl fmt::Debug for BackupError {
    // `main` 返回 `Box<dyn Error>`，运行时用 Debug 打印终止信息。与
    // `zaobot_core::lock::LockError` 同一取舍：CLI 只该看到一句人话。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl BackupError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BackupError {}

impl From<std::io::Error> for BackupError {
    fn from(e: std::io::Error) -> Self {
        Self::new(e.to_string())
    }
}

impl From<rusqlite::Error> for BackupError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new(e.to_string())
    }
}

type Result<T> = std::result::Result<T, BackupError>;

fn io_err(path: &Path, e: &std::io::Error) -> BackupError {
    BackupError::new(format!("{}：{e}", path.display()))
}

fn db_err(path: &Path, e: &rusqlite::Error) -> BackupError {
    BackupError::new(format!("{}：{e}", path.display()))
}

// ---------------------------------------------------------------------------
// 报告
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct BackupReport {
    pub path: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub schema_version: i32,
    pub counts: BTreeMap<String, u64>,
    pub total_files: u64,
    pub created_at: String,
    /// 归档是否使用 ZAOBOTENC 加密。
    pub encrypted: bool,
    /// 口令短于 12 字节时为 true；只用于提示，不记录口令本身。
    pub weak_passphrase: bool,
    /// WAL checkpoint 被其它连接挡住时为 true。快照仍然一致（VACUUM INTO
    /// 在开始那一刻取读快照），只是没有把 WAL 截断到零。
    pub checkpoint_waited: bool,
}

#[derive(Debug, Clone)]
pub struct RestoreReport {
    pub archive: PathBuf,
    pub schema_version: i32,
    pub counts: BTreeMap<String, u64>,
    pub total_files: u64,
    pub old_dir: Option<PathBuf>,
    /// 归档是否为 ZAOBOTENC 加密（以文件头为准）。
    pub encrypted: bool,
    pub weak_passphrase: bool,
}

/// 只读校验结果：解包到临时目录并跑 `quick_check`，不碰真实数据目录。
#[derive(Debug, Clone)]
pub struct BackupInspection {
    pub archive: PathBuf,
    pub bytes: u64,
    pub sha256: String,
    pub schema_version: i32,
    pub counts: BTreeMap<String, u64>,
    pub total_files: u64,
    pub created_at: String,
    pub hostname: String,
    pub zaobot_version: String,
    /// 以文件头 magic 为准，不信任 MANIFEST 的自述。
    pub encrypted: bool,
}

/// 命令输出。放在这里而不是 `main`，测试才能断言「人话」确实出现了。
pub fn render_backup(r: &BackupReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("备份完成  {}\n", r.path.display()));
    out.push_str(&format!("  大小     {}\n", human_bytes(r.bytes)));
    out.push_str(&format!("  sha256   {}\n", r.sha256));
    out.push_str(&format!("  schema   {}\n", r.schema_version));
    out.push_str(&format!("  文件     {} 个\n", r.total_files));
    out.push_str(&format!("  时间     {}\n", r.created_at));
    out.push_str("  加密     是（AES-256-GCM + Argon2id）\n");
    if r.weak_passphrase {
        out.push_str("  警告     口令短于 12 字节，建议使用 16 字节以上的长口令\n");
    }
    if r.checkpoint_waited {
        out.push_str("  注意     WAL checkpoint 被其它连接挡住，快照仍一致但未截断 WAL\n");
    }
    out.push_str(&format!("  排除     {}\n", EXCLUDED.join("  ")));
    if !r.counts.is_empty() {
        out.push_str("  内容\n");
        for (name, n) in &r.counts {
            out.push_str(&format!("    {name:<16} {n} 个文件\n"));
        }
    }
    out.push('\n');
    out.push_str(KEY_WARNING);
    out.push('\n');
    out.push_str("  归档已加密；口令丢失后此备份无法恢复。\n");
    out.push_str("  文件权限已设为 0600；口令不会写入命令行、环境变量或日志。\n");
    out
}

pub fn render_restore(r: &RestoreReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("恢复完成  {}\n", r.archive.display()));
    out.push_str(&format!("  schema   {}\n", r.schema_version));
    out.push_str(&format!("  文件     {} 个\n", r.total_files));
    out.push_str("  加密     是（ZAOBOTENC）\n");
    if r.weak_passphrase {
        out.push_str("  警告     口令短于 12 字节，建议使用更长的口令\n");
    }
    if !r.counts.is_empty() {
        out.push_str("  内容\n");
        for (name, n) in &r.counts {
            out.push_str(&format!("    {name:<16} {n} 个文件\n"));
        }
    }
    match &r.old_dir {
        Some(p) => {
            out.push_str(&format!("  旧目录   {}（已保留，未删除）\n", p.display()));
            out.push_str("           确认恢复无误后可自行删除。\n");
        }
        None => out.push_str("  旧目录   无（恢复前数据目录不存在）\n"),
    }
    out
}

fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{n} B")
    } else {
        format!("{value:.1} {}（{n} 字节）", UNITS[unit])
    }
}

// ---------------------------------------------------------------------------
// 备份
// ---------------------------------------------------------------------------

/// `zaobot backup` 的全部选项。备份始终加密，口令来源必填。
pub struct BackupOptions {
    pub force: bool,
    pub passphrase: PassphraseSource,
    pub kdf: KdfParams,
}

impl BackupOptions {
    pub fn encrypted(force: bool, passphrase: PassphraseSource) -> Self {
        Self {
            force,
            passphrase,
            kdf: KdfParams::PRODUCTION,
        }
    }
}

pub fn create_backup(
    data_dir: &Path,
    output: &Path,
    options: BackupOptions,
    prompt: &dyn Prompt,
) -> Result<BackupReport> {
    let force = options.force;
    if !data_dir.is_dir() {
        return Err(BackupError::new(format!(
            "数据目录不存在：{}",
            data_dir.display()
        )));
    }
    let db_path = data_dir.join("zaobot.db");
    if !db_path.is_file() {
        return Err(BackupError::new(format!(
            "数据目录里没有 zaobot.db，无法备份：{}",
            db_path.display()
        )));
    }
    let key_path = data_dir.join("master.key");
    if !key_path.is_file() {
        return Err(BackupError::new(
            "数据目录里没有 master.key：没有它，备份里的密文无法解开",
        ));
    }
    validate_output(output, force)?;

    let parent = output_parent(output);
    if !parent.is_dir() {
        return Err(BackupError::new(format!(
            "输出目录不存在：{}",
            parent.display()
        )));
    }

    // 输出放数据目录里会被下一次备份一起打进去，staging 还会递归复制自己。
    let data_root = fs::canonicalize(data_dir).map_err(|e| io_err(data_dir, &e))?;
    let parent_real = fs::canonicalize(parent).map_err(|e| io_err(parent, &e))?;
    if parent_real.starts_with(&data_root) {
        return Err(BackupError::new(format!(
            "输出路径不能放在数据目录里：{}。请换到数据目录之外",
            output.display()
        )));
    }

    // 口令在创建 staging/临时文件之前取得：没有 tty、口令文件不合格或两次
    // 输入不一致时不会留下任何半成品，也不会动已存在的旧输出。
    let passphrase = options.passphrase.acquire_backup(data_dir, prompt)?;

    // staging 与最终文件同盘：VACUUM INTO 与 tar 都不跨文件系统。
    let stage = TempDir::new(parent, ".zaobot-backup-stage")?;
    let stage_db = stage.path.join("zaobot.db");

    let (schema_version, checkpoint_waited) = snapshot_database(&db_path, &stage_db)?;

    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    counts.insert("zaobot.db".into(), 1);
    for (name, _) in TOPS {
        counts.insert(name.into(), 0);
        copy_top(data_dir, name, &stage.path, &data_root, &mut counts)?;
    }
    // 主密钥在包里也必须是 0600：恢复端会拒绝别的权限。
    set_mode(&stage.path.join("master.key"), 0o600)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(stage.path.join("master.key"))
            .map_err(|e| io_err(&stage.path.join("master.key"), &e))?
            .permissions()
            .mode()
            & 0o777;
        if mode != 0o600 {
            return Err(BackupError::new(format!(
                "当前文件系统没有保留 master.key 的 0600 权限（实际 {mode:o}），\
                 生成的归档会被恢复端拒绝。请把数据目录放到支持 Unix 权限的文件系统；\
                 不要用 NTFS/FAT 挂载目录承载面板数据"
            )));
        }
    }

    let total_files: u64 = counts.values().sum();
    let now = unix_now();
    let created_at = format_utc(now);
    let manifest = json!({
        "format": BACKUP_FORMAT,
        "version": env!("CARGO_PKG_VERSION"),
        "created_at": created_at,
        "created_at_unix": now,
        "hostname": hostname(),
        "schema_version": schema_version,
        "file_counts": counts,
        "total_files": total_files,
        "excluded": EXCLUDED,
        // 非权威提示；restore 只认外层 magic。此字段恒为 true。
        "encrypted": true,
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| BackupError::new(format!("MANIFEST 序列化失败：{e}")))?;
    fs::write(stage.path.join("MANIFEST.json"), &manifest_bytes)
        .map_err(|e| io_err(&stage.path.join("MANIFEST.json"), &e))?;

    let mut tmp = TempFile::new(
        parent,
        &format!(".zaobot-backup-{}.tar.gz", unique_suffix()),
    );
    build_archive_encrypted(&stage.path, &tmp.path, &passphrase, options.kdf)?;

    set_mode(&tmp.path, 0o600)?;
    if output.exists() {
        if !force {
            return Err(BackupError::new(format!(
                "输出文件已存在：{}（用 --force 覆盖）",
                output.display()
            )));
        }
        fs::remove_file(output).map_err(|e| io_err(output, &e))?;
    }
    fs::rename(&tmp.path, output).map_err(|e| io_err(output, &e))?;
    tmp.disarm();
    sync_parent(output);

    let bytes = fs::metadata(output).map_err(|e| io_err(output, &e))?.len();
    let sha256 = sha256_file(output)?;

    Ok(BackupReport {
        path: output.to_path_buf(),
        bytes,
        sha256,
        schema_version,
        counts,
        total_files,
        created_at,
        encrypted: true,
        weak_passphrase: passphrase.is_weak(),
        checkpoint_waited,
    })
}

/// Web 层创建备份：口令已经在请求内校验过，直接以内存来源交给统一的
/// `create_backup`，不经过终端/口令文件。KDF 参数固定为生产值。
pub fn create_encrypted_backup(
    data_dir: &Path,
    output: &Path,
    passphrase: Passphrase,
) -> Result<BackupReport> {
    create_backup(
        data_dir,
        output,
        BackupOptions {
            force: false,
            passphrase: PassphraseSource::Memory(passphrase),
            kdf: KdfParams::PRODUCTION,
        },
        &SilentPrompt,
    )
}

/// 只读校验：识别容器、解密到临时文件、校验条目/MANIFEST/schema 与库完整性。
///
/// 全过程只写临时目录，绝不改真实 `data_dir`；临时目录在返回前删除。
/// 校验会解包全部内容，所以需要与备份大小相当的临时空间。
pub fn inspect_backup(
    archive: &Path,
    data_dir: &Path,
    passphrase: Passphrase,
) -> Result<BackupInspection> {
    inspect_backup_inner(archive, data_dir, PassphraseSource::Memory(passphrase))
}

fn inspect_backup_inner(
    archive: &Path,
    data_dir: &Path,
    passphrase: PassphraseSource,
) -> Result<BackupInspection> {
    if !archive.is_file() {
        return Err(BackupError::new(format!(
            "备份文件不存在：{}",
            archive.display()
        )));
    }
    // 备份始终加密：非 ZAOBOTENC 归档都会在 prepare_archive 里被拒绝。
    let (effective_archive, _decrypt_dir, _weak_passphrase) =
        prepare_archive(archive, data_dir, passphrase, &SilentPrompt)?;

    let entries = list_entries(&effective_archive)?;
    validate_entries(&entries)?;
    let manifest = read_manifest(&effective_archive)?;
    let manifest_schema = manifest
        .get("schema_version")
        .and_then(Value::as_i64)
        .ok_or_else(|| BackupError::new("MANIFEST 缺少 schema_version"))?;
    if let Some(format) = manifest.get("format").and_then(Value::as_str)
        && format != BACKUP_FORMAT
    {
        return Err(BackupError::new(format!(
            "不认识的备份格式 `{format}`（期望 {BACKUP_FORMAT}）"
        )));
    }
    if manifest_schema < 1 {
        return Err(BackupError::new("MANIFEST 的 schema_version 不合法"));
    }
    let manifest_schema = manifest_schema as i32;
    if manifest_schema > binary_schema_version()? {
        return Err(BackupError::new(format!(
            "备份的 schema 版本 {manifest_schema} 高于当前面板支持的版本；请用相同或更新的面板版本校验"
        )));
    }

    // 与归档同盘建临时目录：避免 /tmp 空间不足，也不与真实数据目录重叠。
    let parent = archive
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let extract_dir = TempDir::new(parent, ".zaobot-backup-inspect")?;
    let counts = extract_and_verify(
        &effective_archive,
        &entries,
        &extract_dir.path,
        manifest_schema,
    )?;
    let total_files: u64 = counts.values().sum();
    let meta = fs::metadata(archive).map_err(|e| io_err(archive, &e))?;
    let bytes = meta.len();
    let sha256 = sha256_file(archive)?;

    let text_field = |key: &str| {
        manifest
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    Ok(BackupInspection {
        archive: archive.to_path_buf(),
        bytes,
        sha256,
        schema_version: manifest_schema,
        counts,
        total_files,
        created_at: text_field("created_at"),
        hostname: text_field("hostname"),
        zaobot_version: text_field("version"),
        encrypted: true,
    })
}

/// 内存口令路径不该调用终端；一旦调用说明类型构造有 bug。
struct SilentPrompt;

impl Prompt for SilentPrompt {
    fn read_secret(&self, _prompt: &str) -> Result<String> {
        Err(BackupError::new("内部错误：内存口令路径不应读取终端"))
    }
}

fn validate_output(output: &Path, force: bool) -> Result<()> {
    if output.as_os_str().is_empty() {
        return Err(BackupError::new("输出路径为空"));
    }
    match fs::metadata(output) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(BackupError::new(format!(
                    "输出路径是目录：{}",
                    output.display()
                )));
            }
            if !force {
                return Err(BackupError::new(format!(
                    "输出文件已存在：{}（用 --force 覆盖）",
                    output.display()
                )));
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(output, &e)),
    }
}

fn output_parent(output: &Path) -> &Path {
    output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// 一致快照：先 `wal_checkpoint(TRUNCATE)`，再 `VACUUM INTO`。
///
/// 为什么不是只读连接：WAL 库的只读连接需要能打开/映射 `-shm`；面板停止后
/// `-shm` 可能已经不存在，只读打开会失败。这里用可写连接，但除了 checkpoint
/// 不写源库；`VACUUM INTO` 本身只读源库。直接复制 `.db` 会丢掉 WAL 里最近的
/// 事务，这条路径从根上避免了它。
fn snapshot_database(db_path: &Path, dest: &Path) -> Result<(i32, bool)> {
    let conn = Connection::open(db_path).map_err(|e| db_err(db_path, &e))?;
    conn.busy_timeout(BUSY_TIMEOUT)?;

    let (busy, _log, _done): (i64, i64, i64) =
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
    let schema_version: i32 =
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as i32;

    let dest_str = dest
        .to_str()
        .ok_or_else(|| BackupError::new("临时数据库路径不是 UTF-8"))?;
    conn.execute("VACUUM INTO ?1", params![dest_str])?;
    drop(conn);

    Ok((schema_version, busy != 0))
}

fn copy_top(
    data_dir: &Path,
    name: &str,
    stage: &Path,
    data_root: &Path,
    counts: &mut BTreeMap<String, u64>,
) -> Result<()> {
    let src = data_dir.join(name);
    let dst = stage.join(name);
    let skip: &[&str] = TOPS
        .iter()
        .find(|(top, _)| *top == name)
        .map(|(_, skip)| *skip)
        .unwrap_or(&[]);
    copy_any(&src, &dst, name, skip, data_root, counts)
}

/// 复制目录树到 staging。软链在 data_dir 内部时解引用成普通文件：
/// 站点启用靠 `sites-enabled/*.conf` 软链，解引用后「已启用」状态仍然保留，
/// 而归档里不会再出现软链条目——恢复端可以无条件拒绝软链。
/// 指向 data_dir 之外的软链与悬空链接跳过（不把宿主文件带进备份）。
fn copy_any(
    src: &Path,
    dst: &Path,
    label: &str,
    skip_first: &[&str],
    data_root: &Path,
    counts: &mut BTreeMap<String, u64>,
) -> Result<()> {
    let meta = match fs::symlink_metadata(src) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io_err(src, &e)),
    };

    if meta.file_type().is_symlink() {
        let Ok(real) = fs::canonicalize(src) else {
            return Ok(());
        };
        if !real.starts_with(data_root) {
            return Ok(());
        }
        let Ok(target) = fs::metadata(&real) else {
            return Ok(());
        };
        if !target.is_file() {
            return Ok(());
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
        }
        fs::copy(&real, dst).map_err(|e| io_err(src, &e))?;
        *counts.entry(label.to_string()).or_default() += 1;
        return Ok(());
    }

    if meta.is_dir() {
        fs::create_dir_all(dst).map_err(|e| io_err(dst, &e))?;
        let entries = fs::read_dir(src).map_err(|e| io_err(src, &e))?;
        for entry in entries {
            let entry = entry.map_err(|e| io_err(src, &e))?;
            let name = entry.file_name();
            if skip_first
                .iter()
                .any(|s| name.as_os_str() == std::ffi::OsStr::new(s))
            {
                continue;
            }
            copy_any(
                &entry.path(),
                &dst.join(&name),
                label,
                &[],
                data_root,
                counts,
            )?;
        }
        return Ok(());
    }

    if meta.is_file() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, &e))?;
        }
        fs::copy(src, dst).map_err(|e| io_err(src, &e))?;
        *counts.entry(label.to_string()).or_default() += 1;
    }
    // 设备/管道/socket 不属于面板状态，静默跳过。
    Ok(())
}

/// 归档包含的顶层条目：只传 staging 里真实存在的。
fn archive_names(stage: &Path) -> Vec<&str> {
    let mut names: Vec<&str> = vec!["zaobot.db", "MANIFEST.json"];
    for (name, _) in TOPS {
        if stage.join(name).exists() {
            names.push(name);
        }
    }
    names
}

/// `tar -czf -` 的 stdout 直接流入 ZAOBOTENC 加密器，明文 tar.gz 不落盘。
fn build_archive_encrypted(
    stage: &Path,
    dest: &Path,
    passphrase: &Passphrase,
    kdf: KdfParams,
) -> Result<()> {
    let names = archive_names(stage);
    let header = backup_crypto::Header::new(kdf, DEFAULT_CHUNK_SIZE)?;
    let mut file = backup_crypto::create_private_file(dest)?;

    let spawned = Command::new("tar")
        .arg("-czf")
        .arg("-")
        .arg("-C")
        .arg(stage)
        .args(&names)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            let _ = fs::remove_file(dest);
            return Err(if e.kind() == std::io::ErrorKind::NotFound {
                BackupError::new("压缩失败：系统未安装 tar")
            } else {
                BackupError::new(format!("无法启动 tar 压缩：{e}"))
            });
        }
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_file(dest);
        return Err(BackupError::new("无法读取 tar 压缩输出"));
    };
    // stderr 单独排空：tar 若写满 stderr 管道会阻塞，进而让 stdout 停止，
    // 与正在读 stdout 的加密器形成死锁。
    let stderr_reader = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.read_to_end(&mut buf);
            buf
        })
    });

    let encrypted = backup_crypto::encrypt_stream(&mut stdout, &mut file, passphrase, &header);
    drop(stdout);
    if encrypted.is_err() {
        let _ = child.kill();
    }
    let status = child.wait();
    drop(file);
    let stderr = stderr_reader
        .map(|handle| handle.join().unwrap_or_default())
        .unwrap_or_default();

    let result = match (encrypted, status) {
        (Ok(_), Ok(status)) if status.success() => Ok(()),
        (Ok(_), Ok(_status)) => Err(BackupError::new(format!(
            "tar 压缩失败：{}",
            String::from_utf8_lossy(&stderr).trim()
        ))),
        (Ok(_), Err(e)) => Err(BackupError::new(format!("等待 tar 压缩失败：{e}"))),
        (Err(e), _) => Err(e),
    };
    if result.is_err() {
        let _ = fs::remove_file(dest);
    }
    result
}

// ---------------------------------------------------------------------------
// 恢复
// ---------------------------------------------------------------------------

pub fn restore_backup(
    archive: &Path,
    data_dir: &Path,
    passphrase: PassphraseSource,
    prompt: &dyn Prompt,
) -> Result<RestoreReport> {
    if !archive.is_file() {
        return Err(BackupError::new(format!(
            "备份文件不存在：{}",
            archive.display()
        )));
    }
    if data_dir.exists() && !data_dir.is_dir() {
        return Err(BackupError::new(format!(
            "数据目录路径不是目录：{}",
            data_dir.display()
        )));
    }
    // 恢复会先把数据目录整体改名；备份文件若在里面，改完就读不到了。
    if data_dir.is_dir()
        && let (Ok(archive_real), Ok(data_real)) =
            (fs::canonicalize(archive), fs::canonicalize(data_dir))
        && archive_real.starts_with(&data_real)
    {
        return Err(BackupError::new(format!(
            "备份文件不能放在数据目录里：{}。恢复会先把数据目录改名，届时读不到它",
            archive.display()
        )));
    }

    // 0. 识别外层容器：只接受 ZAOBOTENC 加密归档。先解密到 0600 临时文件并完整
    //    验 tag/trailer/SHA，之后才进入既有校验流程。
    let (effective_archive, _decrypt_dir, weak_passphrase) =
        prepare_archive(archive, data_dir, passphrase, prompt)?;

    // 1. 先只读地看包：条目清单 + MANIFEST + 版本检查。任何失败都不碰磁盘。
    let entries = list_entries(&effective_archive)?;
    validate_entries(&entries)?;
    let manifest = read_manifest(&effective_archive)?;
    let manifest_schema = manifest
        .get("schema_version")
        .and_then(Value::as_i64)
        .ok_or_else(|| BackupError::new("MANIFEST 缺少 schema_version"))?;
    if let Some(format) = manifest.get("format").and_then(Value::as_str)
        && format != BACKUP_FORMAT
    {
        return Err(BackupError::new(format!(
            "不认识的备份格式 `{format}`（期望 {BACKUP_FORMAT}）"
        )));
    }
    if manifest_schema < 1 {
        return Err(BackupError::new("MANIFEST 的 schema_version 不合法"));
    }
    let manifest_schema = manifest_schema as i32;
    let binary_schema = binary_schema_version()?;
    if manifest_schema > binary_schema {
        return Err(BackupError::new(format!(
            "备份的 schema 版本 {manifest_schema} 高于当前面板支持的 {binary_schema}；\
             请用相同或更新的面板版本恢复"
        )));
    }

    // 2. 面板必须已停止。数据目录不存在时没有锁可拿。
    let _lock = ensure_zaobot_stopped(data_dir)?;

    // 3. 旧目录整体改名保留（不删）。
    let old_dir = if data_dir.exists() {
        let target = pre_restore_dir(data_dir, unix_now());
        fs::rename(data_dir, &target).map_err(|e| {
            io_err(
                data_dir,
                &std::io::Error::new(
                    e.kind(),
                    format!("无法把旧数据目录移到 {}：{e}", target.display()),
                ),
            )
        })?;
        Some(target)
    } else {
        None
    };

    // create_dir_all 会一并建出父目录：`--data-dir /srv/new/zaobot` 不该因为
    // /srv/new 不存在就失败。
    fs::create_dir_all(data_dir).map_err(|e| io_err(data_dir, &e))?;
    set_mode(data_dir, 0o700)?;

    // 4. 解包 + 校验。失败时移回旧目录。
    match extract_and_verify(&effective_archive, &entries, data_dir, manifest_schema) {
        Ok(counts) => {
            let total_files: u64 = counts.values().sum();
            Ok(RestoreReport {
                archive: archive.to_path_buf(),
                schema_version: manifest_schema,
                counts,
                total_files,
                old_dir,
                encrypted: true,
                weak_passphrase,
            })
        }
        Err(e) => {
            let mut message = e.to_string();
            message.push_str(&rollback(data_dir, old_dir.as_deref()));
            Err(BackupError::new(message))
        }
    }
}

/// 识别外层容器；加密归档解密到 0600 临时文件（0700 目录），返回的解密目录
/// 必须活到本函数返回之后（`restore_backup` 用 `_decrypt_dir` 持有到结束）。
fn prepare_archive(
    archive: &Path,
    data_dir: &Path,
    passphrase: PassphraseSource,
    prompt: &dyn Prompt,
) -> Result<(PathBuf, Option<TempDir>, bool)> {
    match backup_crypto::detect_archive(archive)? {
        ArchiveKind::Encrypted => {
            let passphrase = passphrase.acquire_restore(data_dir, prompt)?;
            let weak = passphrase.is_weak();
            let dir = decrypt_temp_dir(archive, data_dir)?;
            let plain = dir.path.join("archive.tar.gz");
            backup_crypto::decrypt_file(archive, &plain, &passphrase)?;
            Ok((plain, Some(dir), weak))
        }
        ArchiveKind::Unknown => Err(BackupError::new(format!(
            "只接受 ZAOBOTENC 加密备份；无法识别的备份文件头：{}；请确认文件未损坏",
            archive.display()
        ))),
    }
}

/// 解密临时目录：优先放归档同目录（同盘、restore 期间可读写）；不可写时
/// 退回系统临时目录。两者都不能位于数据目录内。
fn decrypt_temp_dir(archive: &Path, data_dir: &Path) -> Result<TempDir> {
    let parent = output_parent(archive);
    if let Ok(dir) = TempDir::new(parent, ".zaobot-restore-decrypt")
        && !under_data_dir(&dir.path, data_dir)
    {
        return Ok(dir);
    }
    let dir = TempDir::new(&std::env::temp_dir(), ".zaobot-restore-decrypt")?;
    if under_data_dir(&dir.path, data_dir) {
        return Err(BackupError::new(
            "系统临时目录位于数据目录内，无法安全解密备份；请换一个数据目录",
        ));
    }
    Ok(dir)
}

fn under_data_dir(path: &Path, data_dir: &Path) -> bool {
    match (fs::canonicalize(path), fs::canonicalize(data_dir)) {
        (Ok(path_real), Ok(data_real)) => path_real.starts_with(&data_real),
        _ => false,
    }
}

/// 拿数据目录锁，并在库上试一次 `BEGIN IMMEDIATE`。
///
/// 两道检查各管一件事：DataDirLock 是面板 `serve` 真正持有的 flock（能发现
/// 「进程活着但此刻没在写库」）；WAL 写锁是任务要求的「尝试独占打开」，能发现
/// 任何别的连接正在写。两者任一失败都拒绝，并告诉用户先停面板。
fn ensure_zaobot_stopped(data_dir: &Path) -> Result<Option<DataDirLock>> {
    let db_path = data_dir.join("zaobot.db");
    if !data_dir.exists() || !db_path.exists() {
        return Ok(None);
    }

    let lock = DataDirLock::acquire(data_dir).map_err(|e| {
        BackupError::new(format!("{e}\n恢复前必须先停止面板：systemctl stop zaobot"))
    })?;

    let conn = Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| db_err(&db_path, &e))?;
    conn.busy_timeout(Duration::ZERO)?;
    match conn.execute_batch("BEGIN IMMEDIATE") {
        Ok(()) => {
            let _ = conn.execute_batch("ROLLBACK");
        }
        Err(e) if is_busy(&e) => {
            return Err(BackupError::new(
                "面板正在运行（数据库被占用）。恢复前必须先停止面板：systemctl stop zaobot",
            ));
        }
        Err(e) => return Err(e.into()),
    }
    drop(conn);
    Ok(Some(lock))
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(f, _)
            if f.code == rusqlite::ErrorCode::DatabaseBusy
                || f.code == rusqlite::ErrorCode::DatabaseLocked
    )
}

fn pre_restore_dir(data_dir: &Path, now: i64) -> PathBuf {
    let stamp = stamp_compact(now);
    let mut candidate = suffixed(data_dir, &format!(".pre-restore-{stamp}"));
    let mut n = 2;
    while candidate.exists() {
        candidate = suffixed(data_dir, &format!(".pre-restore-{stamp}-{n}"));
        n += 1;
    }
    candidate
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// 失败回滚：删掉解到一半的新目录，再把旧目录移回原位。
/// 返回要追加到错误信息后的说明（成功时为空）。
fn rollback(data_dir: &Path, old: Option<&Path>) -> String {
    let mut notes = String::new();
    if data_dir.exists()
        && let Err(e) = fs::remove_dir_all(data_dir)
    {
        notes.push_str(&format!(
            "\n回滚失败：无法删除不完整的数据目录 {}：{e}",
            data_dir.display()
        ));
    }
    if let Some(old) = old {
        match fs::rename(old, data_dir) {
            Ok(()) => notes.push_str(&format!("\n旧数据目录已移回：{}", data_dir.display())),
            Err(e) => notes.push_str(&format!(
                "\n回滚失败：旧数据目录仍在 {}，请手工移回：{e}",
                old.display()
            )),
        }
    }
    notes
}

fn extract_and_verify(
    archive: &Path,
    entries: &[Entry],
    dest: &Path,
    manifest_schema: i32,
) -> Result<BTreeMap<String, u64>> {
    extract_files(archive, entries, dest)?;

    let key = dest.join("master.key");
    let meta = fs::symlink_metadata(&key).map_err(|e| io_err(&key, &e))?;
    if !meta.is_file() {
        return Err(BackupError::new("解包后 master.key 不是普通文件"));
    }
    if meta.len() == 0 {
        return Err(BackupError::new("解包后 master.key 是空文件"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode != 0o600 {
            return Err(BackupError::new(format!(
                "解包后 master.key 权限是 {mode:o}，必须为 0600；已拒绝这次恢复"
            )));
        }
    }

    let db = dest.join("zaobot.db");
    let db_schema = verify_database(&db)?;
    if db_schema != manifest_schema {
        return Err(BackupError::new(format!(
            "MANIFEST 声明 schema_version = {manifest_schema}，但备份库内是 {db_schema}；\
             备份文件可能被改动过"
        )));
    }

    // 归档里的 zaobot.db 是 0644，tar 解包后也是 0644；首次启动才会收紧到
    // 0600。恢复与首次启动之间的窗口不允许库可读，所以在返回成功前显式收紧。
    // 权限失败属于安全问题：这里返回错误，调用方按既有语义回滚旧数据目录。
    tighten_database_modes(dest)?;

    Ok(manifest_counts(entries))
}

/// 恢复成功后把库文件收紧到 0600。
///
/// `quick_check` 可能留下 `zaobot.db-wal` / `zaobot.db-shm`（正常会被
/// `verify_database` 清掉，删除失败时仍在）：存在就一并收紧。
/// 权限设置失败或无法检查这些文件时按恢复失败处理，由调用方回滚。
fn tighten_database_modes(data_dir: &Path) -> Result<()> {
    let db = data_dir.join("zaobot.db");
    set_mode(&db, 0o600)
        .map_err(|e| BackupError::new(format!("恢复后无法把 zaobot.db 权限收紧到 0600：{e}")))?;
    for suffix in ["-wal", "-shm"] {
        let side = suffixed(&db, suffix);
        match fs::symlink_metadata(&side) {
            Ok(_) => set_mode(&side, 0o600).map_err(|e| {
                BackupError::new(format!(
                    "恢复后无法把 {} 权限收紧到 0600：{e}",
                    side.display()
                ))
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io_err(&side, &e)),
        }
    }
    Ok(())
}

fn verify_database(path: &Path) -> Result<i32> {
    if !path.is_file() {
        return Err(BackupError::new("备份里没有 zaobot.db"));
    }
    // 可写打开：只读连接在 WAL 库上可能因为不能映射 `-shm` 而打不开。
    // 这里只做校验，不写任何业务数据；结束后清掉可能出现的 `-wal`/`-shm`。
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| db_err(path, &e))?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
    if check != "ok" {
        return Err(BackupError::new(format!(
            "备份库 quick_check 未通过：{check}"
        )));
    }
    let version: i32 =
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? as i32;
    drop(conn);
    let _ = fs::remove_file(suffixed(path, "-wal"));
    let _ = fs::remove_file(suffixed(path, "-shm"));
    Ok(version)
}

fn manifest_counts(entries: &[Entry]) -> BTreeMap<String, u64> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for entry in entries {
        if entry.kind != Kind::File || entry.name == "MANIFEST.json" {
            continue;
        }
        let key = if entry.name == "zaobot.db" || entry.name == "master.key" {
            entry.name.clone()
        } else {
            let mut parts = entry.name.splitn(2, '/');
            let first = parts.next().unwrap_or("");
            let second = parts.next().unwrap_or("");
            match (first, second) {
                ("backups", rest) => {
                    let sub = rest.split('/').next().unwrap_or("");
                    format!("backups/{sub}")
                }
                ("nginx", _) => "nginx".into(),
                (top, _) => top.into(),
            }
        };
        *counts.entry(key).or_default() += 1;
    }
    counts
}

// ---------------------------------------------------------------------------
// 归档条目校验
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    Other,
}

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    kind: Kind,
}

fn list_entries(archive: &Path) -> Result<Vec<Entry>> {
    let names_out = run_tar(
        Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .arg("--quoting-style=escape")
            .env("LC_ALL", "C"),
        "读取条目清单",
    )?;
    if !names_out.status.success() {
        return Err(BackupError::new(format!(
            "无法读取备份条目：{}",
            String::from_utf8_lossy(&names_out.stderr).trim()
        )));
    }
    if names_out.stdout.len() > LIST_MAX_BYTES {
        return Err(BackupError::new("备份条目清单过大，已拒绝"));
    }

    let verbose = run_tar(
        Command::new("tar")
            .arg("-tvzf")
            .arg(archive)
            .arg("--numeric-owner")
            .arg("--quoting-style=escape")
            .env("LC_ALL", "C"),
        "读取条目属性",
    )?;
    if !verbose.status.success() {
        return Err(BackupError::new(format!(
            "无法读取备份条目属性：{}",
            String::from_utf8_lossy(&verbose.stderr).trim()
        )));
    }
    if verbose.stdout.len() > LIST_MAX_BYTES {
        return Err(BackupError::new("备份条目属性清单过大，已拒绝"));
    }

    let names_text = String::from_utf8_lossy(&names_out.stdout);
    let mut names = Vec::new();
    for line in names_text.lines() {
        let decoded = unescape_tar_name(line)
            .ok_or_else(|| BackupError::new(format!("备份里有无法解析的条目名：{line}")))?;
        if decoded.is_empty() {
            continue;
        }
        names.push(decoded);
    }

    let verbose_text = String::from_utf8_lossy(&verbose.stdout);
    let rows = parse_tar_verbose(&verbose_text)
        .ok_or_else(|| BackupError::new("tar 条目属性解析失败，已拒绝整个备份"))?;
    if names.len() != rows.len() {
        return Err(BackupError::new(
            "tar 条目清单与属性行数不一致，已拒绝整个备份",
        ));
    }
    if names.len() > MAX_ENTRIES {
        return Err(BackupError::new(format!(
            "备份条目数 {} 超过上限 {MAX_ENTRIES}，已拒绝解包",
            names.len()
        )));
    }
    let mut total_bytes: u64 = 0;
    let mut entries = Vec::with_capacity(names.len());
    for (name, (kind, size)) in names.into_iter().zip(rows) {
        if kind == Kind::File {
            if size > MAX_ENTRY_BYTES {
                return Err(BackupError::new(format!(
                    "备份条目 {name} 大小 {size} 超过单文件上限 {MAX_ENTRY_BYTES}，已拒绝解包"
                )));
            }
            total_bytes = total_bytes.saturating_add(size);
        }
        entries.push(Entry { name, kind });
    }
    if total_bytes > MAX_TOTAL_BYTES {
        return Err(BackupError::new(format!(
            "备份解压后总大小 {total_bytes} 超过上限 {MAX_TOTAL_BYTES}，已拒绝解包"
        )));
    }

    Ok(entries)
}

fn validate_entries(entries: &[Entry]) -> Result<()> {
    if entries.is_empty() {
        return Err(BackupError::new("备份是空的"));
    }
    let mut db = 0;
    let mut key = 0;
    let mut manifest = 0;
    for entry in entries {
        let rel = clean_relative(&entry.name)
            .ok_or_else(|| BackupError::new(format!("备份里有非法路径：{}", entry.name)))?;
        if entry.kind == Kind::Other {
            return Err(BackupError::new(format!(
                "备份里有软链或特殊文件，已拒绝：{}",
                entry.name
            )));
        }
        if !allowed_path(&rel) {
            return Err(BackupError::new(format!(
                "备份里有不该出现的路径，已拒绝：{}",
                entry.name
            )));
        }
        if entry.kind == Kind::File {
            match entry.name.as_str() {
                "zaobot.db" => db += 1,
                "master.key" => key += 1,
                "MANIFEST.json" => manifest += 1,
                _ => {}
            }
        }
    }
    for (name, n) in [
        ("zaobot.db", db),
        ("master.key", key),
        ("MANIFEST.json", manifest),
    ] {
        if n != 1 {
            return Err(BackupError::new(format!(
                "备份里必须恰好有一个 {name}，实际 {n} 个"
            )));
        }
    }
    Ok(())
}

fn clean_relative(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\0') || name.contains('\\') {
        return None;
    }
    if Path::new(name).is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            normal => out.push(normal),
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// 允许的顶层：数据库/主密钥/MANIFEST，certs/compose/nginx/tls，
/// backups 下只允许 files 与 sites。`nginx/logs` 与 `backups/db` 明确拒绝。
fn allowed_path(rel: &Path) -> bool {
    let comps: Vec<&str> = rel
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    let Some(first) = comps.first().copied() else {
        return false;
    };
    match first {
        "zaobot.db" | "master.key" | "MANIFEST.json" => comps.len() == 1,
        "certs" | "compose" | "tls" => !comps.is_empty(),
        "nginx" => !matches!(comps.get(1), Some(&"logs")),
        "backups" => matches!(comps.get(1), None | Some(&"files") | Some(&"sites")),
        _ => false,
    }
}

fn read_manifest(archive: &Path) -> Result<Value> {
    let out = run_tar(
        Command::new("tar")
            .arg("-xzOf")
            .arg(archive)
            .arg("MANIFEST.json")
            .env("LC_ALL", "C"),
        "读取 MANIFEST",
    )?;
    if !out.status.success() {
        return Err(BackupError::new(format!(
            "无法从备份里读取 MANIFEST.json：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    if out.stdout.len() > MANIFEST_MAX_BYTES {
        return Err(BackupError::new("MANIFEST.json 过大，已拒绝"));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| BackupError::new(format!("MANIFEST.json 不是合法 JSON：{e}")))
}

fn extract_files(archive: &Path, entries: &[Entry], dest: &Path) -> Result<()> {
    // 有孩子的目录不直接交给 tar：文件路径会隐式创建它，避免 GNU tar
    // 在成员列表里先处理目录再处理其子项时报 Not found in archive。
    let mut has_children: HashSet<PathBuf> = HashSet::new();
    for entry in entries {
        let rel = PathBuf::from(&entry.name);
        let mut prefix = PathBuf::new();
        for comp in rel.components() {
            if !prefix.as_os_str().is_empty() {
                has_children.insert(prefix.clone());
            }
            prefix.push(comp.as_os_str());
        }
    }

    let mut include: Vec<&str> = Vec::new();
    for entry in entries {
        match entry.kind {
            Kind::File => include.push(&entry.name),
            Kind::Dir if !has_children.contains(Path::new(&entry.name)) => {
                include.push(&entry.name);
            }
            _ => {}
        }
    }
    include.sort_by_key(|name| std::cmp::Reverse(Path::new(name).components().count()));

    let mut child = Command::new("tar")
        .arg("--no-same-owner")
        .arg("--null")
        .arg("--verbatim-files-from")
        .arg("-xzf")
        .arg(archive)
        .arg("-C")
        .arg(dest)
        .arg("-T")
        .arg("-")
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| BackupError::new(format!("无法启动 tar 解包：{e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        for name in &include {
            stdin
                .write_all(name.as_bytes())
                .and_then(|_| stdin.write_all(b"\0"))
                .map_err(|e| BackupError::new(format!("向 tar 传条目名单失败：{e}")))?;
        }
    }
    let out = child
        .wait_with_output()
        .map_err(|e| BackupError::new(format!("等待 tar 解包失败：{e}")))?;
    if !out.status.success() {
        return Err(BackupError::new(format!(
            "tar 解包失败：{}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// tar 输出解析（与 crates/files 同一套转义规则）
// ---------------------------------------------------------------------------

fn run_tar(cmd: &mut Command, what: &str) -> Result<std::process::Output> {
    cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            BackupError::new(format!("{what}失败：系统未安装 tar"))
        } else {
            BackupError::new(format!("{what}失败：{e}"))
        }
    })
}

fn unescape_tar_name(raw: &str) -> Option<String> {
    let mut out: Vec<u8> = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        i += 1;
        if byte != b'\\' {
            out.push(byte);
            continue;
        }
        let esc = *bytes.get(i)?;
        i += 1;
        match esc {
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'\\' => out.push(b'\\'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0C),
            b'v' => out.push(0x0B),
            b' ' => out.push(b' '),
            b'?' => out.push(b'?'),
            b'0'..=b'7' => {
                let mut value = (esc - b'0') as u32;
                let mut digits = 1;
                while digits < 3 {
                    match bytes.get(i) {
                        Some(&next) if (b'0'..=b'7').contains(&next) => {
                            value = value * 8 + (next - b'0') as u32;
                            i += 1;
                            digits += 1;
                        }
                        _ => break,
                    }
                }
                out.push(value as u8);
            }
            _ => return None,
        }
    }
    String::from_utf8(out).ok()
}

fn parse_tar_verbose(out: &str) -> Option<Vec<(Kind, u64)>> {
    let mut rows = Vec::new();
    for line in out.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let mut tokens = line.split_whitespace();
        let mode = tokens.next()?;
        let _owner = tokens.next()?;
        let size = tokens
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let kind = match mode.chars().next()? {
            '-' => Kind::File,
            'd' => Kind::Dir,
            _ => Kind::Other,
        };
        rows.push((kind, size));
    }
    Some(rows)
}

// ---------------------------------------------------------------------------
// 小工具
// ---------------------------------------------------------------------------

/// 当前二进制能迁移到的最新 schema 版本。
///
/// 不抄 core 的私有常量：造一个空库交给 `Db::open` 跑完整套迁移，再读
/// `PRAGMA user_version`。常量改了这里自动跟上，不会漂移。
fn binary_schema_version() -> Result<i32> {
    static CACHED: std::sync::OnceLock<std::result::Result<i32, String>> =
        std::sync::OnceLock::new();
    let cached = CACHED.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-schema-probe-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let run = || -> std::result::Result<i32, String> {
            fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let path = dir.join("probe.db");
            {
                // 探测库要跑完整套迁移；这些 INFO 日志不属于用户要看的恢复过程。
                let opened = tracing::subscriber::with_default(
                    tracing::subscriber::NoSubscriber::default(),
                    || Db::open(&path),
                );
                let db = opened.map_err(|e| e.to_string())?;
                drop(db);
            }
            let conn = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|e| e.to_string())?;
            let version: i64 = conn
                .pragma_query_value(None, "user_version", |r| r.get(0))
                .map_err(|e| e.to_string())?;
            Ok(version as i32)
        };
        let result = run();
        let _ = fs::remove_dir_all(&dir);
        result
    });
    cached
        .clone()
        .map_err(|e| BackupError::new(format!("无法确定当前面板的 schema 版本：{e}")))
}

fn hostname() -> String {
    #[cfg(unix)]
    if let Ok(s) = fs::read_to_string("/proc/sys/kernel/hostname") {
        let s = s.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn format_utc(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn stamp_compact(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// Howard Hinnant 的 days→civil 算法。纯整数，不引时间库。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn unique_suffix() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(
        "{}-{nanos}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path).map_err(|e| io_err(path, &e))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| io_err(path, &e))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).map_err(|e| io_err(path, &e))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<()> {
    Ok(())
}

fn sync_parent(path: &Path) {
    #[cfg(unix)]
    if let Some(parent) = path.parent()
        && let Ok(dir) = fs::File::open(parent)
    {
        let _ = dir.sync_all();
    }
}

/// staging 目录：drop 时尽力清理，失败不改变调用结果。
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(parent: &Path, prefix: &str) -> Result<Self> {
        let path = parent.join(format!("{prefix}-{}", unique_suffix()));
        // create_dir（不是 create_dir_all）：目标已存在时失败，避免跟随预先放置的
        // 符号链接或复用他人目录；Unix 下用 0700 原子创建。
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&path).map_err(|e| io_err(&path, &e))?;
        set_mode(&path, 0o700)?;
        Ok(Self { path })
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 半成品输出文件：成功 rename 之后调用 `disarm`，否则 drop 时删除。
struct TempFile {
    path: PathBuf,
    armed: bool,
}

impl TempFile {
    fn new(parent: &Path, name: &str) -> Self {
        Self {
            path: parent.join(name),
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use zaobot_core::db::Db;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zaobot-cli-backup-{tag}-{}", unique_suffix()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, content: &str, mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode_of(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    struct NoPrompt;

    impl Prompt for NoPrompt {
        fn read_secret(&self, _prompt: &str) -> Result<String> {
            panic!("此测试不应读取口令")
        }
    }

    struct FailingPrompt;

    impl Prompt for FailingPrompt {
        fn read_secret(&self, _prompt: &str) -> Result<String> {
            Err(BackupError::new(
                "无法从终端读取口令（测试模拟无 tty）；非交互环境请使用 --passphrase-file <PATH>",
            ))
        }
    }

    fn test_passphrase() -> Passphrase {
        Passphrase::from_bytes(b"integration-test-passphrase".to_vec()).unwrap()
    }

    fn other_passphrase() -> Passphrase {
        Passphrase::from_bytes(b"wrong-passphrase-for-tests".to_vec()).unwrap()
    }

    fn enc_options(force: bool) -> BackupOptions {
        BackupOptions {
            force,
            passphrase: PassphraseSource::Memory(test_passphrase()),
            kdf: KdfParams::FAST_FOR_TESTS,
        }
    }

    fn encrypted_backup(data: &Path, output: &Path) -> BackupReport {
        create_backup(data, output, enc_options(false), &NoPrompt).expect("encrypted backup failed")
    }

    fn restore_err(archive: &Path, target: &Path) -> BackupError {
        restore_backup(
            archive,
            target,
            PassphraseSource::Memory(test_passphrase()),
            &NoPrompt,
        )
        .unwrap_err()
    }

    fn restore_encrypted(archive: &Path, target: &Path) -> RestoreReport {
        restore_backup(
            archive,
            target,
            PassphraseSource::Memory(test_passphrase()),
            &NoPrompt,
        )
        .expect("encrypted restore failed")
    }

    /// 把一个已有 tar.gz 整体加密成 ZAOBOTENC（用于构造解密后校验失败的归档）。
    fn encrypt_archive_file(tar: &Path, out: &Path) {
        let plain = fs::read(tar).unwrap();
        let header =
            backup_crypto::Header::new(KdfParams::FAST_FOR_TESTS, DEFAULT_CHUNK_SIZE).unwrap();
        let mut file = backup_crypto::create_private_file(out).unwrap();
        backup_crypto::encrypt_stream(&mut &plain[..], &mut file, &test_passphrase(), &header)
            .unwrap();
        fs::set_permissions(out, fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// 把加密备份解成明文 tar.gz，便于用系统 tar 检查内容。
    fn decrypt_backup(enc: &Path, dest: &Path) {
        backup_crypto::decrypt_file(enc, dest, &test_passphrase()).unwrap();
    }

    fn assert_no_pre_restore(base: &Path) {
        let leftovers: Vec<String> = fs::read_dir(base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".pre-restore-"))
            .collect();
        assert!(leftovers.is_empty(), "不应留下 pre-restore：{leftovers:?}");
    }

    fn assert_no_decrypt_temp(base: &Path) {
        let leftovers: Vec<String> = fs::read_dir(base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".zaobot-restore-decrypt"))
            .collect();
        assert!(leftovers.is_empty(), "不应留下解密临时目录：{leftovers:?}");
    }

    fn set_db_version(path: &Path, version: i32) {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "user_version", version).unwrap();
    }

    fn db_version(path: &Path) -> i32 {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        conn.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap() as i32
    }

    /// 一个像样的数据目录：真库、主密钥、每类清单条目各一份，
    /// 外加必须被排除的 `nginx/logs` 与 `backups/db`。
    fn fixture(tag: &str) -> PathBuf {
        let base = temp_dir(tag);
        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();

        let db = Db::open(&data.join("zaobot.db")).unwrap();
        db.set_setting("site_name", "before").unwrap();
        drop(db);

        write(&data.join("master.key"), "test-master-key", 0o600);
        write(&data.join("certs/a.pem"), "cert", 0o644);
        write(
            &data.join("compose/web/docker-compose.yml"),
            "services: {}\n",
            0o644,
        );
        write(
            &data.join("nginx/sites-available/example.com.conf"),
            "server_name example.com;\n",
            0o644,
        );
        fs::create_dir_all(data.join("nginx/sites-enabled")).unwrap();
        std::os::unix::fs::symlink(
            data.join("nginx/sites-available/example.com.conf"),
            data.join("nginx/sites-enabled/example.com.conf"),
        )
        .unwrap();
        write(&data.join("nginx/logs/access.log"), "log-line\n", 0o644);
        write(
            &data.join("backups/files/nginx.conf"),
            "host backup\n",
            0o644,
        );
        write(
            &data.join("backups/sites/example.com-20261123-000000.tar.gz"),
            "site backup",
            0o644,
        );
        write(&data.join("backups/db/mysql/app.sql"), "dump", 0o644);
        write(&data.join("tls/selfsigned.crt"), "zaobot tls", 0o644);
        write(&data.join("logs/zaobot.log"), "zaobot log\n", 0o644);
        base
    }

    fn backup(data: &Path, output: &Path) -> BackupReport {
        create_backup(data, output, enc_options(false), &NoPrompt).expect("backup failed")
    }

    fn tar_names(archive: &Path) -> Vec<String> {
        let out = Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .arg("--quoting-style=escape")
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|s| unescape_tar_name(s).unwrap())
            .collect()
    }

    fn tar_manifest(archive: &Path) -> Value {
        let out = Command::new("tar")
            .arg("-xzOf")
            .arg(archive)
            .arg("MANIFEST.json")
            .output()
            .unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    }

    fn make_tar(tree: &Path, archive: &Path, names: &[&str]) {
        let out = Command::new("tar")
            .arg("-czf")
            .arg(archive)
            .arg("-C")
            .arg(tree)
            .args(names)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn write_manifest(tree: &Path, schema: i32) {
        let v = json!({
            "format": BACKUP_FORMAT,
            "version": "0.10.0",
            "created_at": "2026-11-23T00:00:00Z",
            "hostname": "test",
            "schema_version": schema,
            "file_counts": {"zaobot.db": 1, "master.key": 1},
            "total_files": 2,
            "excluded": EXCLUDED,
        });
        fs::write(
            tree.join("MANIFEST.json"),
            serde_json::to_vec_pretty(&v).unwrap(),
        )
        .unwrap();
    }

    /// 最小合法备份：真库 + 0600 key + MANIFEST（schema 与库一致）。
    fn minimal_archive(tag: &str, schema: i32) -> (PathBuf, PathBuf) {
        let base = temp_dir(tag);
        let tree = base.join("tree");
        fs::create_dir_all(&tree).unwrap();
        let db = Db::open(&tree.join("zaobot.db")).unwrap();
        drop(db);
        if schema != db_version(&tree.join("zaobot.db")) {
            set_db_version(&tree.join("zaobot.db"), schema);
        }
        write(&tree.join("master.key"), "test-master-key", 0o600);
        write_manifest(&tree, schema);
        let archive = base.join("backup.tar.gz");
        make_tar(
            &tree,
            &archive,
            &["zaobot.db", "master.key", "MANIFEST.json"],
        );
        (base, archive)
    }

    // ── 备份 ─────────────────────────────────────────────────────────

    #[test]
    fn backup_contains_listed_paths_and_excludes_logs_and_db_dumps() {
        let base = fixture("includes");
        let output = base.join("backup.enc");
        let report = backup(&base.join("data"), &output);
        let tar = base.join("backup.tar.gz");
        decrypt_backup(&output, &tar);

        let names = tar_names(&tar);
        for want in [
            "zaobot.db",
            "master.key",
            "certs/a.pem",
            "compose/web/docker-compose.yml",
            "nginx/sites-available/example.com.conf",
            "backups/files/nginx.conf",
            "backups/sites/example.com-20261123-000000.tar.gz",
            "tls/selfsigned.crt",
            "MANIFEST.json",
        ] {
            assert!(names.iter().any(|n| n == want), "缺少 {want}：{names:?}");
        }
        assert!(
            names
                .iter()
                .any(|n| n == "nginx/sites-enabled/example.com.conf"),
            "sites-enabled 软链应被解引用为普通文件：{names:?}"
        );
        for n in &names {
            assert!(!n.contains("logs"), "日志不该进备份：{n}");
            assert!(!n.starts_with("backups/db"), "backups/db 不该进备份：{n}");
            assert!(!n.starts_with("logs"), "面板日志不该进备份：{n}");
        }
        assert_eq!(report.counts.get("backups/files"), Some(&1));
        assert_eq!(report.counts.get("backups/sites"), Some(&1));
        assert_eq!(report.counts.get("backups/db"), None);
        assert_eq!(report.total_files, report.counts.values().sum::<u64>());
    }

    #[test]
    fn manifest_carries_required_fields_and_exclusions() {
        let base = fixture("manifest");
        let output = base.join("backup.enc");
        let report = backup(&base.join("data"), &output);
        let tar = base.join("backup.tar.gz");
        decrypt_backup(&output, &tar);
        let m = tar_manifest(&tar);

        assert_eq!(m["format"], BACKUP_FORMAT);
        assert_eq!(m["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(m["schema_version"], report.schema_version);
        assert_eq!(m["total_files"], report.total_files);
        assert_eq!(m["excluded"], json!(["backups/db/", "nginx/logs/"]));
        assert!(m["created_at"].as_str().unwrap().ends_with('Z'));
        assert!(!m["hostname"].as_str().unwrap().is_empty());
        assert_eq!(m["file_counts"]["zaobot.db"], 1);
        assert_eq!(m["file_counts"]["master.key"], 1);
        assert_eq!(m["encrypted"], true);
        assert!(report.encrypted);
    }

    #[test]
    fn backup_file_is_0600() {
        let base = fixture("mode");
        let output = base.join("backup.tar.gz");
        backup(&base.join("data"), &output);
        assert_eq!(mode_of(&output), 0o600);
    }

    #[test]
    fn reported_sha256_matches_the_file() {
        let base = fixture("sha");
        let output = base.join("backup.tar.gz");
        let report = backup(&base.join("data"), &output);
        assert_eq!(report.sha256.len(), 64);
        assert!(report.sha256.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(report.sha256, sha256_file(&output).unwrap());
        assert_eq!(report.bytes, fs::metadata(&output).unwrap().len());
    }

    #[test]
    fn wal_transaction_committed_without_checkpoint_lands_in_backup() {
        let base = fixture("wal");
        let data = base.join("data");
        let db_path = data.join("zaobot.db");

        // 第二条连接写入并提交，但不 checkpoint，也不关连接。
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('wal_key', 'from-wal')
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )
        .unwrap();

        let output = base.join("backup.tar.gz");
        backup(&data, &output);
        drop(conn);

        let restored = base.join("restored");
        restore_encrypted(&output, &restored);
        let db = Db::open(&restored.join("zaobot.db")).unwrap();
        assert_eq!(
            db.get_setting("wal_key").unwrap().as_deref(),
            Some("from-wal"),
            "未 checkpoint 的已提交事务必须进备份"
        );
    }

    #[test]
    fn existing_output_is_refused_unless_force() {
        let base = fixture("exists");
        let output = base.join("backup.tar.gz");
        backup(&base.join("data"), &output);

        let err =
            create_backup(&base.join("data"), &output, enc_options(false), &NoPrompt).unwrap_err();
        assert!(err.to_string().contains("--force"), "{err}");
        assert!(create_backup(&base.join("data"), &output, enc_options(true), &NoPrompt).is_ok());
    }

    #[test]
    fn missing_database_is_a_clear_error_and_leaves_no_staging() {
        let base = temp_dir("nodb");
        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        let err = create_backup(&data, &base.join("x.tar.gz"), enc_options(false), &NoPrompt)
            .unwrap_err();
        assert!(err.to_string().contains("zaobot.db"), "{err}");
        assert_no_staging(&base);
    }

    #[test]
    fn successful_backup_leaves_no_staging_or_partial_files() {
        let base = fixture("clean");
        backup(&base.join("data"), &base.join("backup.tar.gz"));
        assert_no_staging(&base);
    }

    fn assert_no_staging(base: &Path) {
        let leftovers: Vec<String> = fs::read_dir(base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".zaobot-backup") || n.starts_with(".zaobot-restore-decrypt"))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件：{leftovers:?}");
    }

    #[test]
    fn render_warns_about_the_master_key() {
        let base = fixture("render");
        let report = backup(&base.join("data"), &base.join("backup.tar.gz"));
        let text = render_backup(&report);
        assert!(text.contains("主密钥"), "{text}");
        assert!(text.contains("0600"), "{text}");
        assert!(text.contains(&report.sha256), "{text}");
    }

    // ── 恢复 ─────────────────────────────────────────────────────────

    #[test]
    fn round_trip_restores_settings_and_files() {
        let base = fixture("roundtrip");
        let data = base.join("data");
        let output = base.join("backup.tar.gz");
        backup(&data, &output);

        // 改设置、改站点配置，模拟「备份之后又动过」。
        {
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            db.set_setting("site_name", "after").unwrap();
        }
        write(
            &data.join("nginx/sites-available/example.com.conf"),
            "server_name after.example.com;\n",
            0o644,
        );

        let report = restore_encrypted(&output, &data);
        assert!(report.old_dir.is_some());
        let db = Db::open(&data.join("zaobot.db")).unwrap();
        assert_eq!(
            db.get_setting("site_name").unwrap().as_deref(),
            Some("before")
        );
        let conf = fs::read_to_string(data.join("nginx/sites-available/example.com.conf")).unwrap();
        assert!(
            conf.contains("example.com") && !conf.contains("after"),
            "{conf}"
        );
        assert!(data.join("nginx/sites-enabled/example.com.conf").is_file());
    }

    #[test]
    fn restore_tightens_database_and_any_sidecars_to_0600() {
        let base = fixture("dbmode");
        let output = base.join("backup.tar.gz");
        backup(&base.join("data"), &output);

        let target = base.join("restored");
        restore_encrypted(&output, &target);
        assert_eq!(
            mode_of(&target.join("zaobot.db")),
            0o600,
            "恢复成功路径必须显式收紧库权限，不能等首次启动"
        );
        assert_eq!(mode_of(&target.join("master.key")), 0o600);

        // 正常路径上 verify_database 会清掉 -wal/-shm；删除失败时它们可能仍在，
        // 这里直接验证辅助函数对三件套的收紧（公开路径不保证文件存在）。
        write(&target.join("zaobot.db-wal"), "wal", 0o644);
        write(&target.join("zaobot.db-shm"), "shm", 0o644);
        tighten_database_modes(&target).unwrap();
        assert_eq!(mode_of(&target.join("zaobot.db")), 0o600);
        assert_eq!(mode_of(&target.join("zaobot.db-wal")), 0o600);
        assert_eq!(mode_of(&target.join("zaobot.db-shm")), 0o600);

        // 文件不存在不算错误。
        fs::remove_file(target.join("zaobot.db-wal")).unwrap();
        tighten_database_modes(&target).unwrap();
    }

    #[test]
    fn failed_restore_rolls_back_and_keeps_old_dir_modes() {
        let base = temp_dir("rollbackmode");
        let tree = base.join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("zaobot.db"), "this is not a sqlite database").unwrap();
        write(&tree.join("master.key"), "key", 0o600);
        write_manifest(&tree, binary_schema_version().unwrap());
        let tar = base.join("bad.tar.gz");
        make_tar(&tree, &tar, &["zaobot.db", "master.key", "MANIFEST.json"]);
        let archive = base.join("bad.tar.gz.enc");
        encrypt_archive_file(&tar, &archive);

        // 旧数据目录：库已在启动时收紧到 0600，另放一个 0640 的文件。
        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        let db = Db::open(&data.join("zaobot.db")).unwrap();
        drop(db);
        set_mode(&data.join("zaobot.db"), 0o600).unwrap();
        write(&data.join("master.key"), "old-key", 0o600);
        write(&data.join("tls/zaobot.crt"), "crt", 0o640);

        let err = restore_err(&archive, &data);
        assert!(!err.to_string().is_empty());
        assert!(
            data.join("zaobot.db").is_file(),
            "失败后旧目录必须移回：{err}"
        );
        assert_eq!(
            mode_of(&data.join("zaobot.db")),
            0o600,
            "回滚不应改动旧库权限"
        );
        assert_eq!(mode_of(&data.join("master.key")), 0o600);
        assert_eq!(mode_of(&data.join("tls/zaobot.crt")), 0o640);
        assert_eq!(
            fs::read_to_string(data.join("master.key")).unwrap(),
            "old-key"
        );
    }

    #[test]
    fn newer_schema_is_refused_before_touching_anything() {
        let (base, plain_archive) = minimal_archive("newer", binary_schema_version().unwrap() + 1);
        let archive = base.join("newer.enc");
        encrypt_archive_file(&plain_archive, &archive);
        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        write(&data.join("marker"), "keep", 0o644);

        let err = restore_err(&archive, &data);
        assert!(err.to_string().contains("高于"), "{err}");
        assert!(err.to_string().contains("相同或更新"), "{err}");
        assert!(data.join("marker").is_file(), "拒绝时不该动数据目录");
    }

    #[test]
    fn old_data_dir_is_kept_as_pre_restore() {
        let base = fixture("pre");
        let data = base.join("data");
        let output = base.join("backup.tar.gz");
        backup(&data, &output);

        write(&data.join("only-in-old"), "old", 0o644);
        let report = restore_encrypted(&output, &data);
        let old = report.old_dir.expect("应留下旧目录");
        assert!(old.is_dir());
        let name = old.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.contains(".pre-restore-"), "{name}");
        assert_eq!(fs::read_to_string(old.join("only-in-old")).unwrap(), "old");
        assert!(!data.join("only-in-old").exists());
    }

    #[test]
    fn corrupt_backup_database_is_rejected_and_old_dir_restored() {
        let base = temp_dir("baddb");
        let tree = base.join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("zaobot.db"), "this is not a sqlite database").unwrap();
        write(&tree.join("master.key"), "key", 0o600);
        write_manifest(&tree, binary_schema_version().unwrap());
        let tar = base.join("bad.tar.gz");
        make_tar(&tree, &tar, &["zaobot.db", "master.key", "MANIFEST.json"]);
        let archive = base.join("bad.tar.gz.enc");
        encrypt_archive_file(&tar, &archive);

        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        write(&data.join("keep"), "keep", 0o644);

        let err = restore_err(&archive, &data);
        assert!(!err.to_string().is_empty());
        assert!(data.join("keep").is_file(), "失败后旧目录必须移回：{err}");
        assert!(!data.join("zaobot.db").exists(), "不该留下半截解包结果");
    }

    #[test]
    fn key_with_wrong_permissions_is_rejected_and_old_dir_restored() {
        let base = temp_dir("badkey");
        let tree = base.join("tree");
        fs::create_dir_all(&tree).unwrap();
        let db = Db::open(&tree.join("zaobot.db")).unwrap();
        drop(db);
        write(&tree.join("master.key"), "key", 0o777);
        write_manifest(&tree, binary_schema_version().unwrap());
        let tar = base.join("badkey.tar.gz");
        make_tar(&tree, &tar, &["zaobot.db", "master.key", "MANIFEST.json"]);
        let archive = base.join("badkey.tar.gz.enc");
        encrypt_archive_file(&tar, &archive);

        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        write(&data.join("keep"), "keep", 0o644);

        let err = restore_err(&archive, &data);
        assert!(err.to_string().contains("0600"), "{err}");
        assert!(data.join("keep").is_file());
    }

    #[test]
    fn running_database_lock_is_refused_with_stop_hint() {
        let base = fixture("locked");
        let data = base.join("data");
        let output = base.join("backup.tar.gz");
        backup(&data, &output);

        let holder = Connection::open(data.join("zaobot.db")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").expect("拿不到写锁");

        let err = restore_err(&output, &data);
        let msg = err.to_string();
        assert!(msg.contains("systemctl stop zaobot"), "{msg}");
        assert!(msg.contains("面板正在运行"), "{msg}");
        let _ = holder.execute_batch("ROLLBACK");
    }

    #[test]
    fn tar_verbose_rows_carry_sizes_for_the_decompression_limits() {
        let out = "-rw-r--r-- 0/0 123 2026-01-01 00:00 zaobot.db\n\
                   drwxr-xr-x 0/0 0 2026-01-01 00:00 certs\n\
                   lrwxrwxrwx 0/0 0 2026-01-01 00:00 link\n";
        let rows = parse_tar_verbose(out).unwrap();
        assert_eq!(rows[0], (Kind::File, 123));
        assert_eq!(rows[1], (Kind::Dir, 0));
        assert_eq!(rows[2].0, Kind::Other);
    }

    #[test]
    fn entries_with_traversal_absolute_or_forbidden_paths_are_rejected() {
        let bad_paths = ["../evil", "/etc/passwd", "nginx/../../evil", "a/../b"];
        for name in bad_paths {
            let entries = vec![Entry {
                name: name.into(),
                kind: Kind::File,
            }];
            let err = validate_entries(&entries).unwrap_err();
            assert!(
                err.to_string().contains("非法路径") || err.to_string().contains("恰好"),
                "{name}: {err}"
            );
        }

        for name in [
            "nginx/logs/a.log",
            "backups/db/x.sql",
            "logs/zaobot.log",
            "secret/key",
        ] {
            let entries = vec![
                Entry {
                    name: "zaobot.db".into(),
                    kind: Kind::File,
                },
                Entry {
                    name: "master.key".into(),
                    kind: Kind::File,
                },
                Entry {
                    name: "MANIFEST.json".into(),
                    kind: Kind::File,
                },
                Entry {
                    name: name.into(),
                    kind: Kind::File,
                },
            ];
            let err = validate_entries(&entries).unwrap_err();
            assert!(err.to_string().contains("不该出现"), "{name}: {err}");
        }
    }

    #[test]
    fn symlink_and_special_entries_are_rejected() {
        let entries = vec![
            Entry {
                name: "zaobot.db".into(),
                kind: Kind::File,
            },
            Entry {
                name: "master.key".into(),
                kind: Kind::File,
            },
            Entry {
                name: "MANIFEST.json".into(),
                kind: Kind::File,
            },
            Entry {
                name: "certs/link".into(),
                kind: Kind::Other,
            },
        ];
        let err = validate_entries(&entries).unwrap_err();
        assert!(err.to_string().contains("软链"), "{err}");
    }

    #[test]
    fn restore_requires_exactly_one_database_key_and_manifest() {
        let entries = vec![Entry {
            name: "zaobot.db".into(),
            kind: Kind::File,
        }];
        let err = validate_entries(&entries).unwrap_err();
        assert!(err.to_string().contains("恰好"), "{err}");
    }

    #[test]
    fn restore_works_when_data_dir_does_not_exist() {
        let base = fixture("absent");
        let output = base.join("backup.tar.gz");
        backup(&base.join("data"), &output);

        let target = base.join("missing/data");
        let report = restore_encrypted(&output, &target);
        assert!(report.old_dir.is_none());
        assert!(target.join("zaobot.db").is_file());
        assert!(target.join("master.key").is_file());
        assert_eq!(mode_of(&target.join("master.key")), 0o600);
    }

    #[test]
    fn restore_summary_lists_contents_and_old_dir() {
        let base = fixture("summary");
        let data = base.join("data");
        let output = base.join("backup.tar.gz");
        backup(&data, &output);
        let report = restore_encrypted(&output, &data);
        let text = render_restore(&report);
        assert!(text.contains("恢复完成"), "{text}");
        assert!(text.contains("旧目录"), "{text}");
        assert!(text.contains(".pre-restore-"), "{text}");
        assert!(text.contains("zaobot.db"), "{text}");
    }

    #[test]
    fn backup_output_inside_data_dir_is_refused() {
        let base = fixture("outinside");
        let data = base.join("data");
        let err = create_backup(
            &data,
            &data.join("backup.tar.gz"),
            enc_options(false),
            &NoPrompt,
        )
        .unwrap_err();
        assert!(err.to_string().contains("不能放在数据目录里"), "{err}");
        assert!(!data.join("backup.tar.gz").exists());
    }

    #[test]
    fn restore_archive_inside_data_dir_is_refused() {
        let base = fixture("ininside");
        let data = base.join("data");
        let nested = data.join("backup.tar.gz");
        fs::write(&nested, b"not an archive").unwrap();
        let err = restore_err(&nested, &data);
        assert!(err.to_string().contains("不能放在数据目录里"), "{err}");
        assert!(data.join("zaobot.db").is_file(), "拒绝时不该动数据目录");
    }

    // ── C3：加密备份 ─────────────────────────────────────────────────

    #[test]
    fn encrypted_backup_has_zaobotenc_header_0600_and_matching_sha() {
        let base = fixture("encformat");
        let data = base.join("data");
        let output = base.join("backup.enc");
        let report = encrypted_backup(&data, &output);

        assert!(report.encrypted);
        assert_eq!(report.bytes, fs::metadata(&output).unwrap().len());
        assert_eq!(report.sha256, sha256_file(&output).unwrap());
        assert_eq!(mode_of(&output), 0o600);

        let bytes = fs::read(&output).unwrap();
        assert!(bytes.starts_with(b"ZAOBOT01"));
        assert!(
            !bytes.starts_with(&[0x1f, 0x8b]),
            "加密归档不能以 gzip magic 开头"
        );
        assert!(
            !bytes
                .windows(b"test-master-key".len())
                .any(|w| w == &b"test-master-key"[..]),
            "归档里不能出现明文主密钥"
        );
        let text = render_backup(&report);
        assert!(!text.contains("integration-test-passphrase"), "{text}");
        assert!(text.contains("口令丢失"), "{text}");
        assert_no_staging(&base);
    }

    #[test]
    fn inspect_reads_encrypted_backup_and_rejects_wrong_passphrase() {
        let base = fixture("inspect");
        let data = base.join("data");
        let output = base.join("backup.enc");
        let report = encrypted_backup(&data, &output);

        let inspection = inspect_backup(&output, &data, test_passphrase()).unwrap();
        assert!(inspection.encrypted, "外层应是 ZAOBOTENC");
        assert_eq!(inspection.bytes, report.bytes);
        assert_eq!(inspection.sha256, report.sha256);
        assert_eq!(inspection.schema_version, report.schema_version);
        assert_eq!(inspection.total_files, report.total_files);
        assert_eq!(inspection.counts, report.counts);
        assert_eq!(inspection.created_at, report.created_at);
        assert_eq!(inspection.zaobot_version, env!("CARGO_PKG_VERSION"));
        assert!(!inspection.hostname.is_empty());

        let err = inspect_backup(&output, &data, other_passphrase()).unwrap_err();
        assert!(
            err.to_string().contains("口令") || err.to_string().contains("解密"),
            "{err}"
        );

        /* 只读校验不得留下临时目录，也不得改动真实数据目录。 */
        let leftovers: Vec<String> = fs::read_dir(&base)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".zaobot-backup-inspect") || n.contains("restore-decrypt"))
            .collect();
        assert!(leftovers.is_empty(), "校验留下临时目录：{leftovers:?}");
        let db = Db::open(&data.join("zaobot.db")).unwrap();
        assert_eq!(
            db.get_setting("site_name").unwrap().as_deref(),
            Some("before")
        );
        assert_no_staging(&base);
    }

    #[test]
    fn encrypted_manifest_marks_encrypted_and_header_uses_test_kdf() {
        let base = fixture("encmanifest");
        let data = base.join("data");
        let output = base.join("backup.enc");
        let report = encrypted_backup(&data, &output);

        let plain = base.join("decrypted.tar.gz");
        let header = backup_crypto::decrypt_file(&output, &plain, &test_passphrase()).unwrap();
        assert_eq!(header.kdf_params(), KdfParams::FAST_FOR_TESTS);
        assert_eq!(header.chunk_size as usize, DEFAULT_CHUNK_SIZE);

        let m = tar_manifest(&plain);
        assert_eq!(m["format"], BACKUP_FORMAT);
        assert_eq!(m["schema_version"], report.schema_version);
        assert_eq!(m["encrypted"], true);
        assert_eq!(mode_of(&plain), 0o600);
        fs::remove_file(&plain).unwrap();
        assert_no_staging(&base);
    }

    #[test]
    fn encrypted_round_trip_restores_settings_and_files() {
        let base = fixture("encroundtrip");
        let data = base.join("data");
        let output = base.join("backup.enc");
        encrypted_backup(&data, &output);

        {
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            db.set_setting("site_name", "after").unwrap();
        }
        write(
            &data.join("nginx/sites-available/example.com.conf"),
            "server_name after.example.com;\n",
            0o644,
        );

        let report = restore_encrypted(&output, &data);
        assert!(report.encrypted);
        assert!(report.old_dir.is_some());
        let db = Db::open(&data.join("zaobot.db")).unwrap();
        assert_eq!(
            db.get_setting("site_name").unwrap().as_deref(),
            Some("before")
        );
        let conf = fs::read_to_string(data.join("nginx/sites-available/example.com.conf")).unwrap();
        assert!(
            conf.contains("example.com") && !conf.contains("after"),
            "{conf}"
        );
        assert!(data.join("nginx/sites-enabled/example.com.conf").is_file());
        let text = render_restore(&report);
        assert!(!text.contains("integration-test-passphrase"), "{text}");
        assert_no_decrypt_temp(&base);
        assert_no_staging(&base);
    }

    #[test]
    fn wrong_password_restore_leaves_data_dir_untouched() {
        let base = fixture("encwrong");
        let data = base.join("data");
        let output = base.join("backup.enc");
        encrypted_backup(&data, &output);
        write(&data.join("marker"), "keep", 0o644);

        let err = restore_backup(
            &output,
            &data,
            PassphraseSource::Memory(other_passphrase()),
            &NoPrompt,
        )
        .unwrap_err();
        assert!(err.to_string().contains("口令错误"), "{err}");
        assert!(data.join("marker").is_file(), "失败时不该动数据目录");
        assert!(data.join("zaobot.db").is_file());
        assert_no_pre_restore(&base);
        assert_no_decrypt_temp(&base);
    }

    #[test]
    fn tampered_or_truncated_encrypted_restore_leaves_data_dir_untouched() {
        let base = fixture("enctamper");
        let data = base.join("data");
        let output = base.join("backup.enc");
        encrypted_backup(&data, &output);
        let original = fs::read(&output).unwrap();

        let tampered = base.join("tampered.enc");
        let mut flipped = original.clone();
        let mid = flipped.len() / 2;
        flipped[mid] ^= 0x01;
        fs::write(&tampered, &flipped).unwrap();
        fs::set_permissions(&tampered, fs::Permissions::from_mode(0o600)).unwrap();

        let truncated = base.join("truncated.enc");
        fs::write(&truncated, &original[..original.len() - 12]).unwrap();
        fs::set_permissions(&truncated, fs::Permissions::from_mode(0o600)).unwrap();

        write(&data.join("marker"), "keep", 0o644);
        for archive in [&tampered, &truncated] {
            let err = restore_backup(
                archive,
                &data,
                PassphraseSource::Memory(test_passphrase()),
                &NoPrompt,
            )
            .unwrap_err();
            assert!(!err.to_string().is_empty());
            assert!(data.join("marker").is_file(), "失败时不该动数据目录");
            assert!(data.join("zaobot.db").is_file());
            assert_no_pre_restore(&base);
            assert_no_decrypt_temp(&base);
        }
    }

    #[test]
    fn encrypted_restore_rolls_back_when_decrypted_database_is_corrupt() {
        let base = temp_dir("encbaddb");
        let tree = base.join("tree");
        fs::create_dir_all(&tree).unwrap();
        fs::write(tree.join("zaobot.db"), "this is not a sqlite database").unwrap();
        write(&tree.join("master.key"), "key", 0o600);
        write_manifest(&tree, binary_schema_version().unwrap());
        let tar = base.join("bad.tar.gz");
        make_tar(&tree, &tar, &["zaobot.db", "master.key", "MANIFEST.json"]);
        let archive = base.join("bad.tar.gz.enc");
        encrypt_archive_file(&tar, &archive);

        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        write(&data.join("marker"), "keep", 0o644);

        let err = restore_backup(
            &archive,
            &data,
            PassphraseSource::Memory(test_passphrase()),
            &NoPrompt,
        )
        .unwrap_err();
        assert!(!err.to_string().is_empty());
        assert!(data.join("marker").is_file(), "失败后旧目录必须移回：{err}");
        assert_no_pre_restore(&base);
        assert_no_decrypt_temp(&base);
    }

    #[test]
    fn encrypted_restore_rolls_back_when_master_key_permissions_are_wrong() {
        let base = temp_dir("encbadkey");
        let tree = base.join("tree");
        fs::create_dir_all(&tree).unwrap();
        let db = Db::open(&tree.join("zaobot.db")).unwrap();
        drop(db);
        write(&tree.join("master.key"), "key", 0o777);
        write_manifest(&tree, binary_schema_version().unwrap());
        let tar = base.join("badkey.tar.gz");
        make_tar(&tree, &tar, &["zaobot.db", "master.key", "MANIFEST.json"]);
        let archive = base.join("badkey.tar.gz.enc");
        encrypt_archive_file(&tar, &archive);

        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        write(&data.join("marker"), "keep", 0o644);

        let err = restore_backup(
            &archive,
            &data,
            PassphraseSource::Memory(test_passphrase()),
            &NoPrompt,
        )
        .unwrap_err();
        assert!(err.to_string().contains("0600"), "{err}");
        assert!(data.join("marker").is_file());
        assert_no_pre_restore(&base);
        assert_no_decrypt_temp(&base);
    }

    #[test]
    fn encrypted_archive_with_newer_schema_is_refused_before_touching_data() {
        let (base, plain_archive) =
            minimal_archive("encschema", binary_schema_version().unwrap() + 1);
        let archive = base.join("schema.enc");
        encrypt_archive_file(&plain_archive, &archive);
        let data = base.join("data");
        fs::create_dir_all(&data).unwrap();
        write(&data.join("marker"), "keep", 0o644);

        let err = restore_backup(
            &archive,
            &data,
            PassphraseSource::Memory(test_passphrase()),
            &NoPrompt,
        )
        .unwrap_err();
        assert!(err.to_string().contains("高于"), "{err}");
        assert!(data.join("marker").is_file(), "拒绝时不该动数据目录");
        assert_no_pre_restore(&base);
        assert_no_decrypt_temp(&base);
    }

    #[test]
    fn encrypted_restore_refuses_running_zaobot_with_stop_hint() {
        let base = fixture("encrunning");
        let data = base.join("data");
        let output = base.join("backup.enc");
        encrypted_backup(&data, &output);

        let holder = Connection::open(data.join("zaobot.db")).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").expect("拿不到写锁");

        let err = restore_backup(
            &output,
            &data,
            PassphraseSource::Memory(test_passphrase()),
            &NoPrompt,
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("systemctl stop zaobot"), "{msg}");
        assert!(msg.contains("面板正在运行"), "{msg}");
        assert_no_pre_restore(&base);
        assert_no_decrypt_temp(&base);
        let _ = holder.execute_batch("ROLLBACK");
    }

    #[test]
    fn encrypted_restore_works_when_data_dir_does_not_exist() {
        let base = fixture("encabsent");
        let output = base.join("backup.enc");
        encrypted_backup(&base.join("data"), &output);

        let target = base.join("missing/data");
        let report = restore_encrypted(&output, &target);
        assert!(report.encrypted);
        assert!(report.old_dir.is_none());
        assert!(target.join("zaobot.db").is_file());
        assert!(target.join("master.key").is_file());
        assert_eq!(mode_of(&target.join("master.key")), 0o600);
        assert_no_decrypt_temp(&base);
    }

    #[test]
    fn encrypted_output_inside_data_dir_is_refused_without_prompt() {
        let base = fixture("encoutinside");
        let data = base.join("data");
        let options = BackupOptions {
            force: false,
            passphrase: PassphraseSource::Interactive,
            kdf: KdfParams::FAST_FOR_TESTS,
        };
        // NoPrompt 会在读取口令时 panic：拒绝必须发生在提示之前。
        let err = create_backup(&data, &data.join("backup.enc"), options, &NoPrompt).unwrap_err();
        assert!(err.to_string().contains("不能放在数据目录里"), "{err}");
        assert!(!data.join("backup.enc").exists());
    }

    #[test]
    fn encrypted_force_semantics_and_failed_acquisition_keep_old_output() {
        let base = fixture("encforce");
        let data = base.join("data");
        let output = base.join("backup.enc");
        encrypted_backup(&data, &output);
        let before = fs::read(&output).unwrap();

        let err = create_backup(&data, &output, enc_options(false), &NoPrompt).unwrap_err();
        assert!(err.to_string().contains("--force"), "{err}");
        assert_eq!(
            fs::read(&output).unwrap(),
            before,
            "无 --force 不能改旧输出"
        );

        let report = create_backup(&data, &output, enc_options(true), &NoPrompt).unwrap();
        assert!(report.encrypted);
        assert_ne!(
            fs::read(&output).unwrap(),
            before,
            "新 salt/nonce 应产生不同密文"
        );
        assert_no_staging(&base);

        // 口令获取失败（模拟无 tty）时，即使 --force 也不能先删旧输出。
        let old = base.join("keep.enc");
        write(&old, "old-content", 0o600);
        let options = BackupOptions {
            force: true,
            passphrase: PassphraseSource::Interactive,
            kdf: KdfParams::FAST_FOR_TESTS,
        };
        let err = create_backup(&data, &old, options, &FailingPrompt).unwrap_err();
        assert!(err.to_string().contains("--passphrase-file"), "{err}");
        assert_eq!(fs::read(&old).unwrap(), b"old-content");
        assert_no_staging(&base);
    }

    #[test]
    fn encrypted_backup_handles_large_files_across_chunks() {
        let base = fixture("enclarge");
        let data = base.join("data");
        let mut state: u64 = 0x1234_5678_9abc_def0;
        let big: Vec<u8> = (0..2_500_000usize)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 33) as u8
            })
            .collect();
        let big_path = data.join("backups/files/big.bin");
        fs::write(&big_path, &big).unwrap();
        fs::set_permissions(&big_path, fs::Permissions::from_mode(0o644)).unwrap();

        let output = base.join("large.enc");
        let report = encrypted_backup(&data, &output);
        assert!(
            report.bytes > 2_000_000,
            "2.5 MiB 不可压缩数据应跨多条 1 MiB 记录：{}",
            report.bytes
        );

        let target = base.join("restored");
        let rr = restore_encrypted(&output, &target);
        assert!(rr.encrypted);
        assert_eq!(fs::read(target.join("backups/files/big.bin")).unwrap(), big);
        assert_no_decrypt_temp(&base);
    }

    #[test]
    fn weak_passphrase_is_reported_but_allowed() {
        let base = fixture("encweak");
        let data = base.join("data");
        let output = base.join("backup.enc");
        let weak = Passphrase::from_bytes(b"12345678".to_vec()).unwrap();
        let options = BackupOptions {
            force: false,
            passphrase: PassphraseSource::Memory(weak),
            kdf: KdfParams::FAST_FOR_TESTS,
        };
        let report = create_backup(&data, &output, options, &NoPrompt).unwrap();
        assert!(report.encrypted);
        assert!(report.weak_passphrase);
        let text = render_backup(&report);
        assert!(text.contains("短于 12"), "{text}");

        let weak_again = Passphrase::from_bytes(b"12345678".to_vec()).unwrap();
        let rr = restore_backup(
            &output,
            &base.join("restored"),
            PassphraseSource::Memory(weak_again),
            &NoPrompt,
        )
        .unwrap();
        assert!(rr.weak_passphrase);
        assert!(render_restore(&rr).contains("短于 12"));
    }

    #[test]
    fn unknown_archive_header_is_a_clear_error() {
        let base = fixture("encunknown");
        let data = base.join("data");
        let archive = base.join("unknown.bin");
        fs::write(&archive, b"definitely not a backup").unwrap();

        let err =
            restore_backup(&archive, &data, PassphraseSource::Interactive, &NoPrompt).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("无法识别"), "{msg}");
        assert!(msg.contains("ZAOBOTENC"), "{msg}");
        assert!(data.join("zaobot.db").is_file(), "拒绝时不该动数据目录");
        assert_no_decrypt_temp(&base);
    }
}
