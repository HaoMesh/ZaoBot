//! SSH 访问变更的防自锁自动回滚（ADR-057 v1）。
//!
//! 与 `firewall_pending`（ADR-037）同一套「先挂定时器、再改系统」的思路，
//! 但记录内容与恢复方式独立：这里保护的是**文件**（`sshd_config` 与
//! `00-zaobot.conf`），不是防火墙规则。
//!
//! 流程：
//! 1. 改端口 / 加固前，把两个配置文件（存在性与内容）快照到
//!    `<data_dir>/access-pending/<id>/`，并写一条记录；
//! 2. 用 systemd 瞬时定时器在 N 秒后调 `zaobot access-revert <id>`；
//! 3. 定时器触发时，若记录创建之后没有新的面板会话、journal 里也没有新的
//!    sshd `Accepted` 行，就恢复快照并 reload sshd——即使面板已经不可达；
//!    有人成功登录则视为确认，只清理记录。
//!
//! 记录是**数据不是代码**：恢复只认 [`SSH_CONFIG_FILES`] 里的两个固定路径、
//! 固定服务名 `ssh` / `sshd`、固定命令 argv。id 只在通过 16 位小写十六进制
//! 校验后才进入文件名与 systemd 单元名；snapshot_name 只允许无分隔符的短名。
//! 记录与快照都拒绝软链、非普通文件与超限尺寸。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zaobot_tools::CommandRunner;

use crate::sshconf::ZAOBOT_BEGIN;

/// 默认自动回滚等待时间（秒）。
pub const DEFAULT_REVERT_SECS: u64 = 600;
/// 自动回滚等待时间下限（秒）。
pub const MIN_REVERT_SECS: u64 = 60;
/// 自动回滚等待时间上限（秒）。
pub const MAX_REVERT_SECS: u64 = 3600;
/// 记录允许的最大重试次数。超过后不再增加（写入侧饱和）。
pub const MAX_ATTEMPTS: u32 = 5;
/// 单条记录的大小上限。记录是小 JSON，超过这个尺寸一律当坏文件。
pub const MAX_RECORD_BYTES: u64 = 64 * 1024;
/// 单个快照文件的大小上限。sshd 自己也会拒绝超大配置，这里再兜一层。
pub const MAX_SNAPSHOT_BYTES: u64 = 1024 * 1024;
/// 当前记录格式版本。读到其它值视为不可解析。
pub const RECORD_VERSION: u32 = 1;
/// 待回滚目录名。
pub const PENDING_DIR_NAME: &str = "access-pending";
/// systemd 单元名前缀：`zaobot-access-revert-<id>`。
pub const UNIT_PREFIX: &str = "zaobot-access-revert";
/// 触发动作名：SSH 加固。
pub const TRIGGER_SSH_HARDEN: &str = "ssh_harden";
/// 触发动作名：修改 SSH 端口。
pub const TRIGGER_SSH_PORT_SET: &str = "ssh_port_set";

/// 受保护的 SSH 配置文件：`(记录里的逻辑路径, 快照文件名)`。
///
/// 记录只允许这两项。恢复时逻辑路径按 `root` 拼出真实路径（生产 root=`/`），
/// 调用方不能从记录里引入任意路径。
pub const SSH_CONFIG_FILES: &[(&str, &str)] = &[
    ("/etc/ssh/sshd_config", "sshd_config"),
    ("/etc/ssh/sshd_config.d/00-zaobot.conf", "00-zaobot.conf"),
];

/// 逻辑路径必须落在这个目录下（纵深防御：即使白名单被误改也挡一道）。
const SSH_CONFIG_DIR: &str = "/etc/ssh/";

/// 一条待回滚的 SSH 访问变更记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessRevertRecord {
    /// 固定 [`RECORD_VERSION`]；读到其它值 → 不可解析。
    pub version: u32,
    /// 16 位小写十六进制。
    pub id: String,
    /// `zaobot-access-revert-<id>`。
    pub unit: String,
    /// `"ssh_harden"` | `"ssh_port_set"`。
    pub trigger: String,
    pub created_at: i64,
    pub deadline_at: i64,
    pub attempts: u32,
    /// `"ssh"` | `"sshd"`，恢复后 reload 的服务。
    pub service: String,
    /// 被快照的文件，最多两项（见 [`SSH_CONFIG_FILES`]）。
    pub files: Vec<SnapshotFile>,
}

/// 一个被快照的文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotFile {
    /// 逻辑路径，只能是 [`SSH_CONFIG_FILES`] 里的值。
    pub path: String,
    /// 变更前是否存在。`false` = 回滚时删除面板新建的文件。
    pub existed: bool,
    /// 快照目录里的文件名，不含路径分隔符。
    pub snapshot_name: String,
}

/// `<data_dir>/access-pending`。
pub fn pending_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(PENDING_DIR_NAME)
}

/// 16 位小写十六进制。先校验再拼路径——非法 id 不能进入文件名。
fn validate_id(id: &str) -> Result<(), String> {
    let ok = id.len() == 16 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "待回滚记录 ID 不合法：`{id}`（需要 16 位小写十六进制）"
        ))
    }
}

/// 记录文件路径。`id` 不匹配 `^[0-9a-f]{16}$` → `Err`（先校验再拼路径）。
pub fn record_path(data_dir: &Path, id: &str) -> Result<PathBuf, String> {
    validate_id(id)?;
    Ok(pending_dir(data_dir).join(format!("{id}.json")))
}

/// 快照目录 `<data_dir>/access-pending/<id>/`。`id` 先过校验。
pub fn snapshot_dir(data_dir: &Path, id: &str) -> Result<PathBuf, String> {
    validate_id(id)?;
    Ok(pending_dir(data_dir).join(id))
}

/// 生成新记录 ID：16 位小写十六进制，只用于唯一性。
///
/// 时间纳秒 + pid + 进程内自增计数，同 [`crate::firewall_pending::new_id`]。
pub fn new_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = u64::from(std::process::id());
    let mixed = nanos.rotate_left(17)
        ^ pid.wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ seq.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    format!("{mixed:016x}")
}

/// `zaobot-access-revert-<id>`。`id` 先过校验。
pub fn unit_name(id: &str) -> Result<String, String> {
    validate_id(id)?;
    Ok(format!("{UNIT_PREFIX}-{id}"))
}

/// 构造一条新记录（`files` 由 [`snapshot_files`] 填充）。
pub fn new_record(trigger: &str, secs: u64, service: &str) -> Result<AccessRevertRecord, String> {
    if !matches!(trigger, TRIGGER_SSH_HARDEN | TRIGGER_SSH_PORT_SET) {
        return Err(format!("不支持的 SSH 访问变更触发动作 `{trigger}`"));
    }
    validate_service(service)?;
    if !(MIN_REVERT_SECS..=MAX_REVERT_SECS).contains(&secs) {
        return Err(format!(
            "自动回滚等待时间应在 {MIN_REVERT_SECS}-{MAX_REVERT_SECS} 秒，收到 {secs}"
        ));
    }
    let id = new_id();
    let unit = unit_name(&id)?;
    let now = crate::time::now_secs();
    Ok(AccessRevertRecord {
        version: RECORD_VERSION,
        id,
        unit,
        trigger: trigger.to_string(),
        created_at: now,
        deadline_at: now + secs as i64,
        attempts: 0,
        service: service.to_string(),
        files: Vec::new(),
    })
}

fn validate_service(service: &str) -> Result<(), String> {
    if matches!(service, "ssh" | "sshd") {
        Ok(())
    } else {
        Err(format!(
            "待回滚记录的服务名不合法：`{service}`（只能是 ssh 或 sshd）"
        ))
    }
}

/// 校验一条文件条目：逻辑路径必须在白名单里、位于 `/etc/ssh/` 下，
/// snapshot_name 必须与该路径的固定快照名一致。
fn validate_file_entry(file: &SnapshotFile) -> Result<(), String> {
    if !file.path.starts_with(SSH_CONFIG_DIR) {
        return Err(format!(
            "待回滚记录的文件路径 `{}` 不在 {SSH_CONFIG_DIR} 下，拒绝处理",
            file.path
        ));
    }
    let Some((_, expected)) = SSH_CONFIG_FILES.iter().find(|(p, _)| *p == file.path) else {
        return Err(format!(
            "待回滚记录包含未知的 SSH 配置路径 `{}`，拒绝处理",
            file.path
        ));
    };
    if file.snapshot_name != *expected {
        return Err(format!(
            "待回滚记录的快照名 `{}` 与路径 `{}` 不匹配，拒绝处理",
            file.snapshot_name, file.path
        ));
    }
    Ok(())
}

/// 记录内容的整体校验。`read_record` 与 `restore` 都走这里：
/// 前者防止坏文件进入系统，后者防止内存里构造的坏记录绕过校验。
fn validate_record(rec: &AccessRevertRecord) -> Result<(), String> {
    if rec.version != RECORD_VERSION {
        return Err(format!(
            "待回滚记录的版本 {} 不受支持（需要 {RECORD_VERSION}）",
            rec.version
        ));
    }
    validate_id(&rec.id)?;
    if rec.unit != unit_name(&rec.id)? {
        return Err(format!(
            "待回滚记录的单元名 `{}` 与 id {} 不匹配",
            rec.unit, rec.id
        ));
    }
    if !matches!(
        rec.trigger.as_str(),
        TRIGGER_SSH_HARDEN | TRIGGER_SSH_PORT_SET
    ) {
        return Err(format!("待回滚记录的触发动作 `{}` 不受支持", rec.trigger));
    }
    validate_service(&rec.service)?;
    if rec.files.is_empty() || rec.files.len() > SSH_CONFIG_FILES.len() {
        return Err(format!(
            "待回滚记录的文件数 {} 不合法（需要 1-{} 个）",
            rec.files.len(),
            SSH_CONFIG_FILES.len()
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for file in &rec.files {
        validate_file_entry(file)?;
        if !seen.insert(file.path.as_str()) {
            return Err(format!("待回滚记录重复包含路径 `{}`", file.path));
        }
    }
    Ok(())
}

/// 快照两个（或调用方指定的白名单）SSH 配置文件。
///
/// 文件存在 → 内容原子写入快照目录并记 `existed: true`；不存在 → 只记
/// `existed: false`，回滚时删除面板新建的文件。软链 / 非普通文件 / 超限
/// 直接报错——快照阶段失败必须让整个变更中止。
pub fn snapshot_files(
    data_dir: &Path,
    id: &str,
    root: &Path,
    files: &[(&str, &str)],
) -> Result<Vec<SnapshotFile>, String> {
    validate_id(id)?;
    let dir = snapshot_dir(data_dir, id)?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("创建快照目录 {} 失败：{e}", dir.display()))?;
    set_mode(&dir, 0o700).map_err(|e| format!("设置快照目录 {} 权限失败：{e}", dir.display()))?;

    let mut out = Vec::with_capacity(files.len());
    for (logical, snapshot_name) in files {
        let mut entry = SnapshotFile {
            path: (*logical).to_string(),
            existed: false,
            snapshot_name: (*snapshot_name).to_string(),
        };
        validate_file_entry(&entry)?;
        let source = root.join(logical.trim_start_matches('/'));
        match std::fs::symlink_metadata(&source) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!("读取 {} 失败：{e}", source.display()));
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("{} 是软链，拒绝快照", source.display()));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(format!("{} 不是普通文件，拒绝快照", source.display()));
            }
            Ok(meta) if meta.len() > MAX_SNAPSHOT_BYTES => {
                return Err(format!(
                    "{} 超过 {} 字节上限，拒绝快照",
                    source.display(),
                    MAX_SNAPSHOT_BYTES
                ));
            }
            Ok(meta) => {
                let bytes = std::fs::read(&source)
                    .map_err(|e| format!("读取 {} 失败：{e}", source.display()))?;
                if bytes.len() as u64 != meta.len() {
                    return Err(format!("{} 在快照过程中发生变化，中止", source.display()));
                }
                atomic_write_0600(&dir.join(&entry.snapshot_name), &bytes)?;
                entry.existed = true;
            }
        }
        out.push(entry);
    }
    Ok(out)
}

/// 写一条记录：目录 `0700`，文件 `0600` 原子写。
pub fn write_record(data_dir: &Path, rec: &AccessRevertRecord) -> Result<(), String> {
    let path = record_path(data_dir, &rec.id)?;
    let dir = pending_dir(data_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("创建待回滚目录 {} 失败：{e}", dir.display()))?;
    set_mode(&dir, 0o700).map_err(|e| format!("设置待回滚目录 {} 权限失败：{e}", dir.display()))?;
    let bytes = serde_json::to_vec_pretty(rec)
        .map_err(|e| format!("序列化待回滚记录 {} 失败：{e}", rec.id))?;
    atomic_write_0600(&path, &bytes)
}

/// 同目录临时文件 + `rename`；文件权限固定 `0600`，失败时清理临时文件。
fn atomic_write_0600(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("路径 {} 没有父目录", path.display()))?;
    let base = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("record");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".{base}.{}.{nanos}.tmp", std::process::id()));

    let result = (|| -> Result<(), String> {
        std::fs::write(&tmp, bytes)
            .map_err(|e| format!("写临时文件 {} 失败：{e}", tmp.display()))?;
        set_mode(&tmp, 0o600)
            .map_err(|e| format!("设置临时文件 {} 权限失败：{e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("重命名到 {} 失败：{e}", path.display()))
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o600)
}

#[cfg(not(unix))]
fn mode_of(_path: &Path) -> u32 {
    0o600
}

/// 读一条记录。软链 / 非普通文件 / 超大 / JSON 坏 / 版本或字段不符都拒绝。
pub fn read_record(path: &Path) -> Result<AccessRevertRecord, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("读取待回滚记录 {} 失败：{e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("待回滚记录 {} 是软链，拒绝读取", path.display()));
    }
    if !meta.is_file() {
        return Err(format!(
            "待回滚记录 {} 不是普通文件，拒绝读取",
            path.display()
        ));
    }
    if meta.len() > MAX_RECORD_BYTES {
        return Err(format!(
            "待回滚记录 {} 超过 {} 字节上限",
            path.display(),
            MAX_RECORD_BYTES
        ));
    }
    let bytes =
        std::fs::read(path).map_err(|e| format!("读取待回滚记录 {} 失败：{e}", path.display()))?;
    let rec: AccessRevertRecord = serde_json::from_slice(&bytes)
        .map_err(|e| format!("待回滚记录 {} 的 JSON 无法解析：{e}", path.display()))?;
    validate_record(&rec).map_err(|e| format!("待回滚记录 {} 不可信：{e}", path.display()))?;
    // 文件名必须与记录里的 id 一致：否则调用方按 rec.id 继续删除/重试时
    // 会操作另一条文件。记录是数据，不能让它自己指定要操作谁。
    if path.file_stem().and_then(|s| s.to_str()) != Some(rec.id.as_str()) {
        return Err(format!(
            "待回滚记录 {} 的文件名与记录 id {} 不一致",
            path.display(),
            rec.id
        ));
    }
    Ok(rec)
}

/// 列出所有可解析的记录；坏文件跳过。按 `created_at` 升序，同值按 `id` 升序。
pub fn list_records(data_dir: &Path) -> Vec<AccessRevertRecord> {
    let dir = pending_dir(data_dir);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(rec) = read_record(&path) {
            out.push(rec);
        }
    }
    out.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });
    out
}

/// 删一条记录。`NotFound` 视为成功；软链与非普通文件拒绝删除。
pub fn delete_record(data_dir: &Path, id: &str) -> Result<(), String> {
    let path = record_path(data_dir, id)?;
    match std::fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("待回滚记录 {} 是软链，拒绝删除", path.display()))
        }
        Ok(meta) if !meta.is_file() => Err(format!(
            "待回滚记录 {} 不是普通文件，拒绝删除",
            path.display()
        )),
        Ok(_) => std::fs::remove_file(&path)
            .map_err(|e| format!("删除待回滚记录 {} 失败：{e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取待回滚记录 {} 失败：{e}", path.display())),
    }
}

/// 删快照目录（递归）。不存在视为成功；目录本身是软链时拒绝。
pub fn delete_snapshot_dir(data_dir: &Path, id: &str) -> Result<(), String> {
    let dir = snapshot_dir(data_dir, id)?;
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("快照目录 {} 是软链，拒绝删除", dir.display()))
        }
        Ok(meta) if !meta.is_dir() => Err(format!("快照目录 {} 不是目录，拒绝删除", dir.display())),
        Ok(_) => std::fs::remove_dir_all(&dir)
            .map_err(|e| format!("删除快照目录 {} 失败：{e}", dir.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取快照目录 {} 失败：{e}", dir.display())),
    }
}

/// 记录与快照一起删。两步都执行，返回第一个错误。
pub fn delete_all(data_dir: &Path, id: &str) -> Result<(), String> {
    let record = delete_record(data_dir, id);
    let snapshots = delete_snapshot_dir(data_dir, id);
    match (record, snapshots) {
        (Err(e), _) => Err(e),
        (_, Err(e)) => Err(e),
        _ => Ok(()),
    }
}

/// 读 → `attempts += 1`（上限 [`MAX_ATTEMPTS`]）→ 写回。读不到返回 `Err`。
pub fn bump_attempts(data_dir: &Path, id: &str) -> Result<u32, String> {
    let path = record_path(data_dir, id)?;
    let mut rec = read_record(&path)?;
    rec.attempts = rec.attempts.saturating_add(1).min(MAX_ATTEMPTS);
    write_record(data_dir, &rec)?;
    Ok(rec.attempts)
}

/// 先落记录、再挂 systemd 瞬时定时器。
///
/// 顺序不能反：挂了定时器但没记录，定时器触发时无据可依。`arm` 失败时
/// **不删记录**——留给调用方决定清理方式（`disarm` + `delete_all`）。
pub async fn arm(
    runner: &Arc<dyn CommandRunner>,
    data_dir: &Path,
    rec: &AccessRevertRecord,
    zaobot_bin: &Path,
    secs: u64,
) -> Result<(), String> {
    write_record(data_dir, rec)?;
    let unit = unit_name(&rec.id)?;
    let argv = vec![
        format!("--on-active={secs}s"),
        "--timer-property=AccuracySec=1s".to_string(),
        format!("--unit={unit}"),
        "--collect".to_string(),
        "--".to_string(),
        zaobot_bin.to_string_lossy().into_owned(),
        "--data-dir".to_string(),
        data_dir.to_string_lossy().into_owned(),
        "access-revert".to_string(),
        rec.id.clone(),
    ];
    let out = runner
        .run("systemd-run", &argv, Duration::from_secs(30))
        .await
        .map_err(|e| format!("无法挂自动回滚定时器：{e}"))?;
    if !out.success() {
        let first = first_line(&out.stderr);
        return Err(format!(
            "无法挂自动回滚定时器（systemd-run 退出 {}）：{first}",
            out.code
        ));
    }
    Ok(())
}

/// 停掉定时器。定时器可能已触发或根本不存在，失败一律忽略。
pub async fn disarm(runner: &Arc<dyn CommandRunner>, unit: &str) -> Result<(), String> {
    let argv = vec!["stop".to_string(), format!("{unit}.timer")];
    let _ = runner
        .run("systemctl", &argv, Duration::from_secs(30))
        .await;
    Ok(())
}

/// 预演里展示的定时器命令（`<记录 ID>` 是占位）。
pub fn arm_display_line(secs: u64, data_dir: &str) -> String {
    format!(
        "systemd-run --on-active={secs}s --timer-property=AccuracySec=1s \
         --unit={UNIT_PREFIX}-<记录 ID> --collect -- <zaobot 可执行文件> \
         --data-dir {data_dir} access-revert <记录 ID>"
    )
}

/// 剩余秒数；已过期 clamp 到 0。语义与
/// [`crate::firewall_pending::remaining_secs`] 一致，供维护对账重挂定时器用。
pub fn remaining_secs(rec: &AccessRevertRecord, now: i64) -> i64 {
    (rec.deadline_at - now).max(0)
}

/// 面板登录检测：`sessions` 里是否有 `created_at > since` 的会话。
///
/// 只读；数据库文件不存在视为「没有新登录」（不创建数据库）。不读取任何
/// 口令材料。查询失败返回 `Err`，调用方按「没有新登录」降级并告警——
/// 宁可多回滚一次，也不能因为数据库不可读而放弃安全网。
pub fn zaobot_session_since(db_path: &Path, since: i64) -> Result<bool, String> {
    if !db_path.is_file() {
        return Ok(false);
    }
    let db = zaobot_core::db::Db::open(db_path)
        .map_err(|e| format!("打开面板数据库 {} 失败：{e}", db_path.display()))?;
    db.has_session_since(since)
        .map_err(|e| format!("查询面板会话失败：{e}"))
}

/// journal 扫描的规模上限：行数与单行字节数。sshd 日志行远小于此，
/// 上限只用于拒绝恶意/异常输出把解析拖垮。
pub const MAX_JOURNAL_LINES: usize = 5000;
pub const MAX_JOURNAL_LINE_BYTES: usize = 4096;

/// `journalctl -o cat` 输出里是否出现过 sshd 的成功登录行。
///
/// 形如 `Accepted publickey for root from 1.2.3.4 port 22 ssh2: ...`。
/// 只做有界扫描：最多 [`MAX_JOURNAL_LINES`] 行，每行只看前
/// [`MAX_JOURNAL_LINE_BYTES`] 字节。
pub fn journal_has_accepted(stdout: &str) -> bool {
    stdout.lines().take(MAX_JOURNAL_LINES).any(|line| {
        let line = line.get(..MAX_JOURNAL_LINE_BYTES).unwrap_or(line);
        // `-o cat` 下消息本身以 `Accepted ` 开头；某些 journald 配置会保留
        // syslog 风格的 `<标识>: ` 前缀。只认这两种位置，避免把
        // `Not Accepted ...` 这类行误判成成功登录。
        let trimmed = line.trim_start();
        trimmed.starts_with("Accepted ") || line.contains(": Accepted ")
    })
}

/// SSH 登录检测：`journalctl --no-pager -o cat --since @<since>` 里是否有
/// `Accepted` 行。单位取 `ssh` / `sshd` / `sshd-session`（不存在的单位
/// journalctl 会忽略）。journal 不可用 / 调用失败返回 `Err`，调用方降级。
pub async fn ssh_login_since(runner: &Arc<dyn CommandRunner>, since: i64) -> Result<bool, String> {
    let argv = vec![
        "--no-pager".to_string(),
        "-o".to_string(),
        "cat".to_string(),
        "--since".to_string(),
        format!("@{since}"),
        "-u".to_string(),
        "ssh".to_string(),
        "-u".to_string(),
        "sshd".to_string(),
        "-u".to_string(),
        "sshd-session".to_string(),
    ];
    let out = runner
        .run("journalctl", &argv, Duration::from_secs(30))
        .await
        .map_err(|e| format!("journalctl 不可用：{e}"))?;
    if !out.success() {
        return Err(format!(
            "journalctl 退出 {}：{}",
            out.code,
            first_line(&out.stderr)
        ));
    }
    Ok(journal_has_accepted(&out.stdout))
}

/// 恢复快照并 reload sshd。`root` 是配置根：生产 `/`，测试临时目录。
///
/// 顺序：逐个文件恢复 → `sshd -t` → `systemctl reload <service>`。
/// 只有全部成功才返回 `Ok`；任何一步失败都由调用方 `bump_attempts`。
pub async fn restore(
    runner: &Arc<dyn CommandRunner>,
    data_dir: &Path,
    rec: &AccessRevertRecord,
    root: &Path,
) -> Result<(), String> {
    validate_record(rec)?;
    let snap_dir = snapshot_dir(data_dir, &rec.id)?;

    for file in &rec.files {
        let target = root.join(file.path.trim_start_matches('/'));
        if file.existed {
            let snapshot = snap_dir.join(&file.snapshot_name);
            let bytes = read_snapshot(&snapshot)?;
            let mode = restore_mode(&target);
            atomic_restore(&target, &bytes, mode)?;
        } else {
            remove_if_zaobot_created(&target)?;
        }
    }

    sshd_test(runner).await?;
    reload_service(runner, &rec.service).await
}

/// 读快照内容。软链 / 非普通文件 / 超大一律拒绝。
fn read_snapshot(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("读取快照 {} 失败：{e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("快照 {} 是软链，拒绝读取", path.display()));
    }
    if !meta.is_file() {
        return Err(format!("快照 {} 不是普通文件，拒绝读取", path.display()));
    }
    if meta.len() > MAX_SNAPSHOT_BYTES {
        return Err(format!(
            "快照 {} 超过 {} 字节上限",
            path.display(),
            MAX_SNAPSHOT_BYTES
        ));
    }
    std::fs::read(path).map_err(|e| format!("读取快照 {} 失败：{e}", path.display()))
}

/// 恢复时的权限：保留当前目标文件的模式（去掉组/其他写位）；目标缺失时 0644。
/// sshd 只要求配置文件不是组/其他可写，0600 与 0644 都能工作。
fn restore_mode(target: &Path) -> u32 {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.is_file() => mode_of(target) & !0o022,
        _ => 0o644,
    }
}

/// 原子恢复：同目录临时文件 → `chmod` → `rename`。
fn atomic_restore(target: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!("{} 是软链，拒绝覆盖", target.display()));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(format!("{} 不是普通文件，拒绝覆盖", target.display()));
        }
        _ => {}
    }
    let dir = target
        .parent()
        .ok_or_else(|| format!("路径 {} 没有父目录", target.display()))?;
    std::fs::create_dir_all(dir).map_err(|e| format!("创建目录 {} 失败：{e}", dir.display()))?;
    if let Ok(meta) = std::fs::symlink_metadata(dir)
        && meta.file_type().is_symlink()
    {
        return Err(format!("目录 {} 是软链，拒绝写入", dir.display()));
    }

    let base = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("sshd_config");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(
        ".{base}.restore.{}.{nanos}.tmp",
        std::process::id()
    ));

    let result = (|| -> Result<(), String> {
        std::fs::write(&tmp, bytes)
            .map_err(|e| format!("写临时文件 {} 失败：{e}", tmp.display()))?;
        set_mode(&tmp, mode)
            .map_err(|e| format!("设置临时文件 {} 权限失败：{e}", tmp.display()))?;
        std::fs::rename(&tmp, target)
            .map_err(|e| format!("重命名到 {} 失败：{e}", target.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 变更前不存在的文件：只有仍然是面板生成的（含 ZaoBot 标记块）才删除。
/// 管理员在窗口内改写过的文件保留——那份内容面板不知道，删掉就是丢配置。
fn remove_if_zaobot_created(target: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(target) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取 {} 失败：{e}", target.display())),
        Ok(meta) if meta.file_type().is_symlink() => Ok(()),
        Ok(meta) if !meta.is_file() => Err(format!("{} 不是普通文件，拒绝删除", target.display())),
        Ok(meta) if meta.len() > MAX_SNAPSHOT_BYTES => Ok(()),
        Ok(_) => {
            let bytes = std::fs::read(target)
                .map_err(|e| format!("读取 {} 失败：{e}", target.display()))?;
            let text = String::from_utf8_lossy(&bytes);
            if text.contains(ZAOBOT_BEGIN) {
                std::fs::remove_file(target)
                    .map_err(|e| format!("删除 {} 失败：{e}", target.display()))
            } else {
                Ok(())
            }
        }
    }
}

/// sshd 可执行文件的查找顺序，与 `sshconf` 一致。
const SSHD_PROGRAMS: [&str; 3] = ["sshd", "/usr/sbin/sshd", "/usr/local/sbin/sshd"];

/// `sshd -t`（固定 argv，依次尝试 PATH、/usr/sbin、/usr/local/sbin）。
async fn sshd_test(runner: &Arc<dyn CommandRunner>) -> Result<(), String> {
    let argv = vec!["-t".to_string()];
    let mut last = String::new();
    for program in SSHD_PROGRAMS {
        match runner.run(program, &argv, Duration::from_secs(30)).await {
            Ok(out) if out.success() => return Ok(()),
            Ok(out) => {
                last = format!(
                    "{program} -t 退出 {}：{}",
                    out.code,
                    first_line(&out.stderr)
                );
            }
            Err(e) => last = format!("{program}：{e}"),
        }
    }
    Err(format!("sshd -t 未通过：{last}"))
}

/// `systemctl reload <service>`。服务名只接受记录校验过的 `ssh` / `sshd`。
async fn reload_service(runner: &Arc<dyn CommandRunner>, service: &str) -> Result<(), String> {
    validate_service(service)?;
    let argv = vec!["reload".to_string(), service.to_string()];
    let out = runner
        .run("systemctl", &argv, Duration::from_secs(60))
        .await
        .map_err(|e| format!("systemctl reload {service} 失败：{e}"))?;
    if out.success() {
        Ok(())
    } else {
        Err(format!(
            "systemctl reload {service} 失败：{}",
            first_line(&out.stderr)
        ))
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use zaobot_tools::CmdOutput;
    use zaobot_tools::error::ToolResult;

    const ID: &str = "0123456789abcdef";

    fn temp_root(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "zaobot-access-pending-{}-{n}-{nanos}-{tag}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn sample(id: &str) -> AccessRevertRecord {
        AccessRevertRecord {
            version: RECORD_VERSION,
            id: id.into(),
            unit: unit_name(id).unwrap(),
            trigger: TRIGGER_SSH_HARDEN.into(),
            created_at: 1_733_340_000,
            deadline_at: 1_733_340_600,
            attempts: 0,
            service: "ssh".into(),
            files: vec![
                SnapshotFile {
                    path: "/etc/ssh/sshd_config".into(),
                    existed: true,
                    snapshot_name: "sshd_config".into(),
                },
                SnapshotFile {
                    path: "/etc/ssh/sshd_config.d/00-zaobot.conf".into(),
                    existed: false,
                    snapshot_name: "00-zaobot.conf".into(),
                },
            ],
        }
    }

    struct ClosureRunner<F> {
        f: F,
    }

    #[async_trait::async_trait]
    impl<F> CommandRunner for ClosureRunner<F>
    where
        F: Fn(&str, &[String]) -> ToolResult<CmdOutput> + Send + Sync,
    {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> ToolResult<CmdOutput> {
            (self.f)(program, args)
        }
    }

    fn runner_from<F>(f: F) -> Arc<dyn CommandRunner>
    where
        F: Fn(&str, &[String]) -> ToolResult<CmdOutput> + Send + Sync + 'static,
    {
        Arc::new(ClosureRunner { f })
    }

    // 1
    #[test]
    fn record_path_and_unit_name_reject_anything_but_16_hex() {
        let root = Path::new("/var/lib/zaobot");
        assert_eq!(
            record_path(root, ID).unwrap(),
            Path::new("/var/lib/zaobot/access-pending/0123456789abcdef.json")
        );
        assert_eq!(
            snapshot_dir(root, ID).unwrap(),
            Path::new("/var/lib/zaobot/access-pending/0123456789abcdef")
        );
        assert_eq!(
            unit_name(ID).unwrap(),
            "zaobot-access-revert-0123456789abcdef"
        );
        for bad in [
            "../x",
            "ZZZZZZZZZZZZZZZZ",
            "0123456789abcde",
            "0123456789abcdef0",
            "0123456789abcde/",
            "0123456789abcde\0",
            "",
            "0123456789ABCDEF",
        ] {
            assert!(record_path(root, bad).is_err(), "应当拒绝 `{bad}`");
            assert!(snapshot_dir(root, bad).is_err(), "应当拒绝 `{bad}`");
            assert!(unit_name(bad).is_err(), "应当拒绝 `{bad}`");
        }
    }

    // 2
    #[test]
    fn new_id_is_16_lowercase_hex_and_adjacent_ids_differ() {
        let mut prev = new_id();
        for _ in 0..999 {
            assert_eq!(prev.len(), 16);
            assert!(
                prev.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "{prev}"
            );
            let next = new_id();
            assert_ne!(prev, next);
            prev = next;
        }
        assert_eq!(prev.len(), 16);
    }

    // 3
    #[test]
    fn write_then_read_round_trips() {
        let root = temp_root("roundtrip");
        let rec = sample(ID);
        write_record(&root, &rec).unwrap();
        assert_eq!(read_record(&record_path(&root, ID).unwrap()).unwrap(), rec);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 4
    #[cfg(unix)]
    #[test]
    fn record_file_is_0600_and_directories_are_0700() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("mode");
        write_record(&root, &sample(ID)).unwrap();
        let dir_mode = std::fs::metadata(pending_dir(&root))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(record_path(&root, ID).unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "目录权限");
        assert_eq!(file_mode, 0o600, "记录权限");

        let cfg_root = root.join("rootfs");
        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 22\n").unwrap();
        snapshot_files(&root, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        let snap_dir = snapshot_dir(&root, ID).unwrap();
        assert_eq!(
            std::fs::metadata(&snap_dir).unwrap().permissions().mode() & 0o777,
            0o700,
            "快照目录权限"
        );
        assert_eq!(
            std::fs::metadata(snap_dir.join("sshd_config"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600,
            "快照文件权限"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 5
    #[test]
    fn snapshot_records_existence_and_copies_contents() {
        let root = temp_root("snapshot");
        let cfg_root = root.join("rootfs");
        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 2222\n").unwrap();
        let files = snapshot_files(&root, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, "/etc/ssh/sshd_config");
        assert!(files[0].existed);
        assert_eq!(files[0].snapshot_name, "sshd_config");
        assert_eq!(files[1].path, "/etc/ssh/sshd_config.d/00-zaobot.conf");
        assert!(!files[1].existed, "drop-in 不存在要记 existed=false");
        let snap = snapshot_dir(&root, ID).unwrap();
        assert_eq!(
            std::fs::read(snap.join("sshd_config")).unwrap(),
            b"Port 2222\n"
        );
        assert!(!snap.join("00-zaobot.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 6
    #[test]
    fn write_leaves_no_temporary_file_behind() {
        let root = temp_root("atomic");
        write_record(&root, &sample(ID)).unwrap();
        let names: Vec<String> = std::fs::read_dir(pending_dir(&root))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![format!("{ID}.json")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 7
    #[cfg(unix)]
    #[test]
    fn symlinked_record_is_refused_for_read_and_delete() {
        let root = temp_root("symlink");
        let dir = pending_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let target = root.join("target.json");
        std::fs::write(&target, b"{}").unwrap();
        std::os::unix::fs::symlink(&target, dir.join(format!("{ID}.json"))).unwrap();
        assert!(read_record(&record_path(&root, ID).unwrap()).is_err());
        assert!(delete_record(&root, ID).is_err());
        assert!(target.exists(), "拒绝时不能删到软链指向的文件");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 8
    #[test]
    fn oversized_record_is_refused() {
        let root = temp_root("oversize");
        let path = record_path(&root, ID).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, vec![b'x'; MAX_RECORD_BYTES as usize + 1]).unwrap();
        let e = read_record(&path).unwrap_err();
        assert!(e.contains("上限"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 9
    #[test]
    fn record_with_bad_version_service_trigger_or_path_is_refused() {
        let root = temp_root("bad-fields");
        let path = record_path(&root, ID).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        let cases: Vec<AccessRevertRecord> = vec![
            {
                let mut r = sample(ID);
                r.version = 2;
                r
            },
            {
                let mut r = sample(ID);
                r.service = "bash".into();
                r
            },
            {
                let mut r = sample(ID);
                r.trigger = "ssh_key_add".into();
                r
            },
            {
                let mut r = sample(ID);
                r.files[0].path = "/etc/passwd".into();
                r
            },
            {
                let mut r = sample(ID);
                r.files[0].snapshot_name = "../shadow".into();
                r
            },
            {
                let mut r = sample(ID);
                r.files[1].path = r.files[0].path.clone();
                r
            },
            {
                let mut r = sample(ID);
                r.unit = "zaobot-access-revert-ffffffffffffffff".into();
                r
            },
        ];
        for rec in cases {
            std::fs::write(&path, serde_json::to_vec(&rec).unwrap()).unwrap();
            let e = read_record(&path).unwrap_err();
            assert!(e.contains("不可信") || e.contains("不合法"), "{e}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    // 10
    #[test]
    fn record_file_name_must_match_the_record_id() {
        let root = temp_root("name-mismatch");
        let dir = pending_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("ffffffffffffffff.json");
        std::fs::write(&path, serde_json::to_vec(&sample(ID)).unwrap()).unwrap();
        let e = read_record(&path).unwrap_err();
        assert!(e.contains("不一致"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 11
    #[test]
    fn list_skips_bad_files_and_sorts_by_created_at() {
        let root = temp_root("list");
        let dir = pending_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = sample("aaaaaaaaaaaaaaaa");
        a.created_at = 2;
        let mut b = sample("bbbbbbbbbbbbbbbb");
        b.created_at = 1;
        std::fs::write(
            dir.join("aaaaaaaaaaaaaaaa.json"),
            serde_json::to_vec(&a).unwrap(),
        )
        .unwrap();
        std::fs::write(
            dir.join("bbbbbbbbbbbbbbbb.json"),
            serde_json::to_vec(&b).unwrap(),
        )
        .unwrap();
        std::fs::write(dir.join("bad.json"), b"{not json").unwrap();
        std::fs::write(dir.join("ignored.txt"), b"x").unwrap();
        let recs = list_records(&root);
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].id, "bbbbbbbbbbbbbbbb");
        assert_eq!(recs[1].id, "aaaaaaaaaaaaaaaa");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 11
    #[test]
    fn remaining_secs_counts_down_and_clamps_at_zero() {
        let rec = sample(ID);
        assert_eq!(remaining_secs(&rec, rec.deadline_at - 120), 120);
        assert_eq!(remaining_secs(&rec, rec.deadline_at), 0);
        assert_eq!(remaining_secs(&rec, rec.deadline_at + 5), 0);
    }

    // 11
    #[test]
    fn delete_all_removes_record_and_snapshot_dir_and_is_idempotent() {
        let root = temp_root("delete");
        write_record(&root, &sample(ID)).unwrap();
        let cfg_root = root.join("rootfs");
        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 22\n").unwrap();
        snapshot_files(&root, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        assert!(delete_all(&root, ID).is_ok());
        assert!(!record_path(&root, ID).unwrap().exists());
        assert!(!snapshot_dir(&root, ID).unwrap().exists());
        assert!(delete_all(&root, ID).is_ok(), "NotFound 视为成功");
        assert!(delete_all(&root, "../x").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 12
    #[test]
    fn bump_attempts_saturates_at_max_attempts() {
        let root = temp_root("attempts");
        write_record(&root, &sample(ID)).unwrap();
        for want in 1..=MAX_ATTEMPTS {
            assert_eq!(bump_attempts(&root, ID).unwrap(), want);
        }
        assert_eq!(
            bump_attempts(&root, ID).unwrap(),
            MAX_ATTEMPTS,
            "次数必须饱和在 {MAX_ATTEMPTS}"
        );
        assert!(bump_attempts(&root, "ffffffffffffffff").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 13
    #[tokio::test]
    async fn arm_writes_the_record_before_spawning_and_uses_exact_argv() {
        let root = temp_root("arm-ok");
        let rec = sample(ID);
        let path = record_path(&root, ID).unwrap();
        let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let calls = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let seen_at_call = seen.clone();
        let calls_at_call = calls.clone();
        let path_at_call = path.clone();
        let runner = runner_from(move |program: &str, args: &[String]| {
            calls_at_call
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            if program == "systemd-run" {
                seen_at_call.store(path_at_call.exists(), Ordering::SeqCst);
            }
            Ok(CmdOutput::ok(""))
        });
        arm(
            &runner,
            &root,
            &rec,
            Path::new("/usr/local/bin/zaobot"),
            600,
        )
        .await
        .unwrap();
        assert!(
            seen.load(Ordering::SeqCst),
            "systemd-run 被调用时记录必须已经落盘"
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "systemd-run");
        assert_eq!(
            calls[0].1,
            vec![
                "--on-active=600s",
                "--timer-property=AccuracySec=1s",
                "--unit=zaobot-access-revert-0123456789abcdef",
                "--collect",
                "--",
                "/usr/local/bin/zaobot",
                "--data-dir",
                root.to_str().unwrap(),
                "access-revert",
                "0123456789abcdef",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 14
    #[tokio::test]
    async fn arm_failure_keeps_the_record_and_reports_stderr_first_line() {
        let root = temp_root("arm-fail");
        let rec = sample(ID);
        let runner = runner_from(|program: &str, _args: &[String]| {
            if program == "systemd-run" {
                Ok(CmdOutput::fail(
                    1,
                    "Failed to connect to bus\nsecond line\n",
                ))
            } else {
                Ok(CmdOutput::ok(""))
            }
        });
        let e = arm(&runner, &root, &rec, Path::new("/usr/local/bin/zaobot"), 60)
            .await
            .unwrap_err();
        assert!(e.contains("Failed to connect to bus"), "{e}");
        assert!(!e.contains("second line"), "只取首行：{e}");
        assert!(record_path(&root, ID).unwrap().exists(), "arm 失败不删记录");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 15
    #[tokio::test]
    async fn disarm_stops_the_timer_and_ignores_failure() {
        let calls = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let calls_at_call = calls.clone();
        let ok = runner_from(move |program: &str, args: &[String]| {
            calls_at_call
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            Ok(CmdOutput::ok(""))
        });
        disarm(&ok, "zaobot-access-revert-0123456789abcdef")
            .await
            .unwrap();
        let recorded = {
            let calls = calls.lock().unwrap();
            calls.clone()
        };
        assert_eq!(recorded[0].0, "systemctl");
        assert_eq!(
            recorded[0].1,
            ["stop", "zaobot-access-revert-0123456789abcdef.timer"]
        );

        let failed =
            runner_from(|_p: &str, _a: &[String]| Ok(CmdOutput::fail(5, "Unit not loaded")));
        assert!(
            disarm(&failed, "zaobot-access-revert-0123456789abcdef")
                .await
                .is_ok()
        );
        let missing = runner_from(|_p: &str, _a: &[String]| {
            Err(zaobot_tools::ToolError::Unavailable(
                "systemctl 不存在".into(),
            ))
        });
        assert!(
            disarm(&missing, "zaobot-access-revert-0123456789abcdef")
                .await
                .is_ok()
        );
    }

    // 16
    #[test]
    fn journal_parser_matches_only_accepted_lines_and_is_bounded() {
        assert!(journal_has_accepted(
            "Accepted publickey for root from 10.0.0.1 port 5555 ssh2: ED25519 SHA256:x\n"
        ));
        assert!(journal_has_accepted(
            "sshd[1]: Accepted password for admin from 10.0.0.2 port 5555 ssh2\n"
        ));
        assert!(!journal_has_accepted(
            "Failed password for root from 10.0.0.1 port 5555 ssh2\nDisconnected from 10.0.0.1\n"
        ));
        assert!(!journal_has_accepted("Not Accepted yet\n"));
        // 超过行数上限后不再扫描。
        let tail = format!(
            "{}\nAccepted publickey for root from 10.0.0.1 port 5555 ssh2\n",
            "x\n".repeat(MAX_JOURNAL_LINES)
        );
        assert!(!journal_has_accepted(&tail), "扫描必须有行数上限");
    }

    // 17
    #[tokio::test]
    async fn ssh_login_since_uses_fixed_argv_and_parses_output() {
        let calls = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let calls_at_call = calls.clone();
        let accepted = runner_from(move |program: &str, args: &[String]| {
            calls_at_call
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            Ok(CmdOutput::ok(
                "Accepted publickey for root from 10.0.0.9 port 40000 ssh2\n",
            ))
        });
        assert!(ssh_login_since(&accepted, 1_733_340_000).await.unwrap());
        let recorded = {
            let calls = calls.lock().unwrap();
            calls.clone()
        };
        assert_eq!(recorded[0].0, "journalctl");
        assert_eq!(
            recorded[0].1,
            [
                "--no-pager",
                "-o",
                "cat",
                "--since",
                "@1733340000",
                "-u",
                "ssh",
                "-u",
                "sshd",
                "-u",
                "sshd-session",
            ]
        );

        let quiet = runner_from(|_p: &str, _a: &[String]| Ok(CmdOutput::ok("")));
        assert!(!ssh_login_since(&quiet, 1).await.unwrap());
    }

    // 18
    #[tokio::test]
    async fn ssh_login_since_reports_unavailable_or_failing_journal() {
        let missing = runner_from(|_p: &str, _a: &[String]| {
            Err(zaobot_tools::ToolError::Unavailable(
                "journalctl 不存在".into(),
            ))
        });
        let e = ssh_login_since(&missing, 1).await.unwrap_err();
        assert!(e.contains("不可用"), "{e}");

        let failed = runner_from(|_p: &str, _a: &[String]| {
            Ok(CmdOutput::fail(1, "Failed to open journal\n"))
        });
        let e = ssh_login_since(&failed, 1).await.unwrap_err();
        assert!(e.contains("journalctl 退出 1"), "{e}");
        assert!(!e.contains("second"), "{e}");
    }

    // 19
    #[tokio::test]
    async fn restore_rewrites_existing_and_removes_zaobot_created_files() {
        let data = temp_root("restore-data");
        let cfg_root = temp_root("restore-root");
        std::fs::create_dir_all(cfg_root.join("etc/ssh/sshd_config.d")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 22\nOld\n").unwrap();
        // 变更前快照：主配置存在，drop-in 不存在。
        let files = snapshot_files(&data, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        let mut rec = sample(ID);
        rec.files = files;
        write_record(&data, &rec).unwrap();

        // 模拟变更后的盘面：主配置被改写，drop-in 是面板新建的。
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 2222\n").unwrap();
        std::fs::write(
            cfg_root.join("etc/ssh/sshd_config.d/00-zaobot.conf"),
            format!("{ZAOBOT_BEGIN}\nPort 2222\nPasswordAuthentication no\n# --- zaobot end ---\n"),
        )
        .unwrap();

        let calls = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let calls_at_call = calls.clone();
        let runner = runner_from(move |program: &str, args: &[String]| {
            calls_at_call
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            Ok(CmdOutput::ok(""))
        });
        restore(&runner, &data, &rec, &cfg_root).await.unwrap();

        assert_eq!(
            std::fs::read(cfg_root.join("etc/ssh/sshd_config")).unwrap(),
            b"Port 22\nOld\n",
            "主配置必须恢复到快照内容"
        );
        assert!(
            !cfg_root
                .join("etc/ssh/sshd_config.d/00-zaobot.conf")
                .exists(),
            "变更前不存在的面板文件要删掉"
        );
        let calls = calls.lock().unwrap();
        assert_eq!(calls[0].0, "sshd");
        assert_eq!(calls[0].1, ["-t"]);
        assert_eq!(calls[1].0, "systemctl");
        assert_eq!(calls[1].1, ["reload", "ssh"]);
        assert_eq!(calls.len(), 2, "{calls:?}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }

    // 20
    #[tokio::test]
    async fn restore_keeps_a_file_an_admin_rewrote_in_the_window() {
        let data = temp_root("keep-data");
        let cfg_root = temp_root("keep-root");
        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 22\n").unwrap();
        let files = snapshot_files(&data, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        let mut rec = sample(ID);
        rec.files = files;
        // drop-in 变更前不存在；窗口内管理员手工写了一个没有 ZaoBot 标记的文件。
        std::fs::create_dir_all(cfg_root.join("etc/ssh/sshd_config.d")).unwrap();
        std::fs::write(
            cfg_root.join("etc/ssh/sshd_config.d/00-zaobot.conf"),
            b"Port 2222\n",
        )
        .unwrap();
        let runner = runner_from(|_p: &str, _a: &[String]| Ok(CmdOutput::ok("")));
        restore(&runner, &data, &rec, &cfg_root).await.unwrap();
        assert_eq!(
            std::fs::read(cfg_root.join("etc/ssh/sshd_config.d/00-zaobot.conf")).unwrap(),
            b"Port 2222\n",
            "没有 ZaoBot 标记的文件不是面板建的，不能删"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }

    // 21
    #[tokio::test]
    async fn restore_refuses_untrusted_records_before_any_command() {
        let data = temp_root("bad-restore");
        let cfg_root = temp_root("bad-restore-root");
        let runner = runner_from(|_p: &str, _a: &[String]| Ok(CmdOutput::ok("")));

        let mut rec = sample(ID);
        rec.files[0].path = "/etc/passwd".into();
        let e = restore(&runner, &data, &rec, &cfg_root).await.unwrap_err();
        assert!(e.contains("未知") || e.contains("不在"), "{e}");

        let mut rec = sample(ID);
        rec.service = "bash".into();
        let e = restore(&runner, &data, &rec, &cfg_root).await.unwrap_err();
        assert!(e.contains("服务名"), "{e}");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }

    // 22
    #[tokio::test]
    async fn restore_fails_when_sshd_test_fails_and_skips_reload() {
        let data = temp_root("sshd-t-fail-data");
        let cfg_root = temp_root("sshd-t-fail-root");
        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 22\n").unwrap();
        let files = snapshot_files(&data, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        let mut rec = sample(ID);
        rec.files = files;

        let calls = Arc::new(Mutex::new(Vec::<(String, Vec<String>)>::new()));
        let calls_at_call = calls.clone();
        let runner = runner_from(move |program: &str, args: &[String]| {
            calls_at_call
                .lock()
                .unwrap()
                .push((program.to_string(), args.to_vec()));
            if program == "sshd" || program.ends_with("/sshd") {
                Ok(CmdOutput::fail(255, "bad config\n"))
            } else {
                Ok(CmdOutput::ok(""))
            }
        });
        let e = restore(&runner, &data, &rec, &cfg_root).await.unwrap_err();
        assert!(e.contains("sshd -t 未通过"), "{e}");
        let calls = calls.lock().unwrap();
        assert!(
            !calls.iter().any(|(p, _)| p == "systemctl"),
            "sshd -t 失败后不能 reload：{calls:?}"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }

    // 23
    #[cfg(unix)]
    #[tokio::test]
    async fn restore_refuses_a_symlinked_snapshot() {
        let data = temp_root("snap-symlink-data");
        let cfg_root = temp_root("snap-symlink-root");
        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 22\n").unwrap();
        let files = snapshot_files(&data, ID, &cfg_root, SSH_CONFIG_FILES).unwrap();
        let mut rec = sample(ID);
        rec.files = files;

        let snapshot = snapshot_dir(&data, ID).unwrap().join("sshd_config");
        let elsewhere = data.join("elsewhere.conf");
        std::fs::write(&elsewhere, b"Port 9999\n").unwrap();
        std::fs::remove_file(&snapshot).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &snapshot).unwrap();

        let runner = runner_from(|_p: &str, _a: &[String]| Ok(CmdOutput::ok("")));
        let e = restore(&runner, &data, &rec, &cfg_root).await.unwrap_err();
        assert!(e.contains("软链"), "{e}");
        assert_eq!(
            std::fs::read(&elsewhere).unwrap(),
            b"Port 9999\n",
            "软链指向的文件不能被读取或改写"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }

    // 24
    #[test]
    fn zaobot_session_since_is_strict_and_missing_db_means_no_login() {
        let root = temp_root("sessions");
        let db_path = root.join("zaobot.db");
        assert!(
            !zaobot_session_since(&db_path, 100).unwrap(),
            "数据库不存在视为没有新登录"
        );
        assert!(!db_path.exists(), "只读检测不能创建数据库");

        let db = zaobot_core::db::Db::open(&db_path).unwrap();
        let uid = db.create_user("admin", "hash", false).unwrap();
        // 已有会话：created_at = now，用 now 作为 since 时不算「新登录」。
        db.create_session(uid, &"a".repeat(64), 3600, None, None)
            .unwrap();
        let now = crate::time::now_secs();
        assert!(
            !zaobot_session_since(&db_path, now).unwrap(),
            "created_at > since 是严格大于"
        );
        assert!(
            zaobot_session_since(&db_path, now - 10).unwrap(),
            "记录创建之后的新会话必须命中"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
