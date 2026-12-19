//! 防火墙变更的待回滚记录与 systemd 瞬时定时器（ADR-037）。
//!
//! 这类记录存在的唯一目的：命中「会切断管理入口」的防火墙变更时，先挂一个
//! 到点自动回滚的定时器。管理员 N 秒内没有确认，面板即使已经不可达，定时器
//! 也会调 `zaobot firewall-revert <id>` 把规则退回去。
//!
//! 记录是**数据不是代码**：回滚时只接受 `firewall_rule` / `firewall_toggle`
//! 两种动作，参数仍由 `actions.rs` 的校验器重新校验。文件名与 systemd 单元名
//! 都只含 `[0-9a-f]` 与固定前缀，永远不拼 shell。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zaobot_tools::CommandRunner;

/// 默认自动回滚等待时间（秒）。
pub const DEFAULT_REVERT_SECS: u64 = 300;
/// 自动回滚等待时间下限（秒）。
pub const MIN_REVERT_SECS: u64 = 60;
/// 自动回滚等待时间上限（秒）。
pub const MAX_REVERT_SECS: u64 = 3600;
/// 记录允许的最大重试次数。维护循环超过这个数后不再重试（C2-02 的 CLI）。
pub const MAX_ATTEMPTS: u32 = 5;
/// 单条记录的大小上限。记录是小 JSON，超过这个尺寸一律当坏文件。
pub const MAX_RECORD_BYTES: u64 = 64 * 1024;
/// 当前记录格式版本。读到其它值视为不可解析。
pub const RECORD_VERSION: u32 = 1;

/// 一条待回滚记录。记录是数据不是代码：回滚时只接受下面两种动作，
/// 参数仍由 `actions.rs` 自己的校验器校验。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRevert {
    /// 固定 [`RECORD_VERSION`]；读到其它值 → 不可解析。
    pub version: u32,
    /// 16 位小写十六进制。
    pub id: String,
    /// `zaobot-fw-revert-<id>`。
    pub unit: String,
    /// `"ufw"` | `"firewalld"`。
    pub manager: String,
    /// `"firewall_deny"` | `"firewall_enable"`。
    pub trigger: String,
    pub forward: RevertOp,
    pub inverse: RevertOp,
    pub created_at: i64,
    pub deadline_at: i64,
    pub attempts: u32,
    pub username: String,
}

/// 记录里允许出现的两种动作。`#[serde(tag = "action")]` 让 JSON 形状与 ADR
/// 的示例一致：`{"action":"firewall_rule", ...}`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum RevertOp {
    FirewallRule {
        operation: String,
        port: u16,
        protocol: String,
        from: Option<String>,
    },
    FirewallToggle {
        enable: bool,
    },
}

/// `deny <tcp> <端口>` 是否踩到 SSH 或面板端口。
///
/// 只保护 `tcp`：SSH 与面板都只监听 TCP。`zaobot_port = 0` 表示调用方没提供
/// 面板端口（端口 0 不是合法服务端口，因此不会误命中）。
pub fn is_lifeline_deny(op: &RevertOp, ssh_ports: &[u16], zaobot_port: u16) -> bool {
    match op {
        RevertOp::FirewallRule {
            operation,
            port,
            protocol,
            ..
        } => {
            operation.eq_ignore_ascii_case("deny")
                && protocol.eq_ignore_ascii_case("tcp")
                && (ssh_ports.contains(port) || *port == zaobot_port)
        }
        RevertOp::FirewallToggle { .. } => false,
    }
}

/// 本次变更是否属于「会切断管理入口」的触发集。
pub fn needs_revert(trigger: &str, op: &RevertOp, ssh_ports: &[u16], zaobot_port: u16) -> bool {
    if trigger == "firewall_enable" {
        matches!(op, RevertOp::FirewallToggle { enable: true })
    } else {
        is_lifeline_deny(op, ssh_ports, zaobot_port)
    }
}

/// 逆向操作。`deny` → **删除 drop 规则**（`delete_deny`），不是 `allow`；
/// `enable` → `disable`。
///
/// 为什么不是 `allow`：ufw 按顺序追加规则，已有的 allow 排在 deny 之前会被
/// 影子化，后补的 allow 排在 deny 之后永远轮不到；firewalld 把 drop rich rule
/// 放进 `_deny` 链、先于 `_allow` 遍历，accept 规则盖不过 drop。只有删除原
/// drop 规则才能真正恢复访问。来源仍置空：deny 记录本来就不接受来源。
pub fn inverse_of(op: &RevertOp) -> Option<RevertOp> {
    match op {
        RevertOp::FirewallRule {
            operation,
            port,
            protocol,
            ..
        } if operation.eq_ignore_ascii_case("deny") => Some(RevertOp::FirewallRule {
            operation: "delete_deny".into(),
            port: *port,
            protocol: protocol.clone(),
            from: None,
        }),
        RevertOp::FirewallToggle { enable: true } => {
            Some(RevertOp::FirewallToggle { enable: false })
        }
        _ => None,
    }
}

/// `<data_dir>/firewall-pending`。
pub fn pending_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("firewall-pending")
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

/// 生成新记录 ID：16 位小写十六进制，只用于唯一性。
///
/// 时间纳秒 + pid + 进程内自增计数。即使系统时钟分辨率粗到同一纳秒返回两次，
/// 自增计数也保证相邻调用不同；因此结果可以安全地进文件名与 systemd 单元名。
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

/// `zaobot-fw-revert-<id>`。`id` 先过校验。
pub fn unit_name(id: &str) -> Result<String, String> {
    validate_id(id)?;
    Ok(format!("zaobot-fw-revert-{id}"))
}

/// 写一条记录：目录 `0700`，文件 `0600` 原子写。
pub fn write_record(data_dir: &Path, rec: &PendingRevert) -> Result<(), String> {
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
pub(crate) fn atomic_write_0600(path: &Path, bytes: &[u8]) -> Result<(), String> {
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

/// 读一条记录。软链 / 非普通文件 / 超大 / JSON 坏 / 版本不符都拒绝。
pub fn read_record(path: &Path) -> Result<PendingRevert, String> {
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
    let rec: PendingRevert = serde_json::from_slice(&bytes)
        .map_err(|e| format!("待回滚记录 {} 的 JSON 无法解析：{e}", path.display()))?;
    if rec.version != RECORD_VERSION {
        return Err(format!(
            "待回滚记录 {} 的版本 {} 不受支持（需要 {RECORD_VERSION}）",
            path.display(),
            rec.version
        ));
    }
    Ok(rec)
}

/// 列出所有可解析的记录；坏文件跳过。按 `created_at` 升序，同值按 `id` 升序。
pub fn list_records(data_dir: &Path) -> Vec<PendingRevert> {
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

/// 读 → `attempts += 1` → 写回。读不到返回 `Err`。
pub fn bump_attempts(data_dir: &Path, id: &str) -> Result<u32, String> {
    let path = record_path(data_dir, id)?;
    let mut rec = read_record(&path)?;
    rec.attempts = rec.attempts.saturating_add(1);
    write_record(data_dir, &rec)?;
    Ok(rec.attempts)
}

/// 先落记录、再挂 systemd 瞬时定时器。
///
/// 顺序不能反：挂了定时器但没记录，定时器触发时无据可依。`arm` 失败时
/// **不删记录**——留给调用方决定清理方式（`disarm` + `delete_record`）。
pub async fn arm(
    runner: &Arc<dyn CommandRunner>,
    data_dir: &Path,
    rec: &PendingRevert,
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
        "firewall-revert".to_string(),
        rec.id.clone(),
    ];
    let out = runner
        .run("systemd-run", &argv, Duration::from_secs(30))
        .await
        .map_err(|e| format!("无法挂自动回滚定时器：{e}"))?;
    if !out.success() {
        let first = out.stderr.lines().next().unwrap_or("").trim();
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

/// 定时器是否仍在等待。命令不存在 / 调用失败都算「不在」。
pub async fn timer_active(runner: &Arc<dyn CommandRunner>, unit: &str) -> bool {
    let argv = vec!["is-active".to_string(), format!("{unit}.timer")];
    match runner
        .run("systemctl", &argv, Duration::from_secs(10))
        .await
    {
        Ok(out) => out.success(),
        Err(_) => false,
    }
}

/// 剩余秒数；已过期 clamp 到 0。
pub fn remaining_secs(rec: &PendingRevert, now: i64) -> i64 {
    (rec.deadline_at - now).max(0)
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
            "zaobot-fw-pending-{}-{n}-{nanos}-{tag}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn deny_sample(id: &str) -> PendingRevert {
        PendingRevert {
            version: RECORD_VERSION,
            id: id.into(),
            unit: format!("zaobot-fw-revert-{id}"),
            manager: "ufw".into(),
            trigger: "firewall_deny".into(),
            forward: RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
            inverse: RevertOp::FirewallRule {
                operation: "allow".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
            created_at: 1_733_340_000,
            deadline_at: 1_733_340_300,
            attempts: 0,
            username: "admin".into(),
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
    fn lifeline_deny_matches_ssh_and_zaobot_tcp_only() {
        let deny_22 = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        assert!(is_lifeline_deny(&deny_22, &[22], 20000));
        assert!(is_lifeline_deny(&deny_22, &[], 22));
        let deny_zaobot = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 20000,
            protocol: "tcp".into(),
            from: None,
        };
        assert!(is_lifeline_deny(&deny_zaobot, &[22], 20000));
        assert!(is_lifeline_deny(&deny_zaobot, &[], 20000));
        let deny_udp = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 22,
            protocol: "udp".into(),
            from: None,
        };
        assert!(!is_lifeline_deny(&deny_udp, &[22], 20000));
        let deny_8080 = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 8080,
            protocol: "tcp".into(),
            from: None,
        };
        assert!(!is_lifeline_deny(&deny_8080, &[22], 20000));
        let allow_22 = RevertOp::FirewallRule {
            operation: "allow".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        assert!(!is_lifeline_deny(&allow_22, &[22], 22));
    }

    // 2
    #[test]
    fn needs_revert_only_covers_enable_and_lifeline_deny() {
        let enable = RevertOp::FirewallToggle { enable: true };
        let disable = RevertOp::FirewallToggle { enable: false };
        assert!(needs_revert("firewall_enable", &enable, &[22], 20000));
        assert!(!needs_revert("firewall_enable", &disable, &[22], 20000));
        let deny = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        assert!(needs_revert("firewall_deny", &deny, &[22], 20000));
        let allow = RevertOp::FirewallRule {
            operation: "allow".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        assert!(!needs_revert("firewall_deny", &allow, &[22], 20000));
        // enable 触发只认 toggle；deny 触发只认 deny 规则
        assert!(!needs_revert("firewall_enable", &deny, &[22], 20000));
        assert!(!needs_revert("firewall_deny", &enable, &[22], 20000));
    }

    // 3
    #[test]
    fn inverse_deletes_deny_and_disables_enable() {
        let deny = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 2222,
            protocol: "tcp".into(),
            from: Some("10.0.0.0/8".into()),
        };
        assert_eq!(
            inverse_of(&deny),
            Some(RevertOp::FirewallRule {
                operation: "delete_deny".into(),
                port: 2222,
                protocol: "tcp".into(),
                from: None,
            })
        );
        assert_eq!(
            inverse_of(&RevertOp::FirewallToggle { enable: true }),
            Some(RevertOp::FirewallToggle { enable: false })
        );
        let allow = RevertOp::FirewallRule {
            operation: "allow".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        assert_eq!(inverse_of(&allow), None);
        assert_eq!(
            inverse_of(&RevertOp::FirewallToggle { enable: false }),
            None
        );
    }

    // 4
    #[test]
    fn record_path_and_unit_name_reject_anything_but_16_hex() {
        let root = Path::new("/var/lib/zaobot");
        assert_eq!(
            record_path(root, ID).unwrap(),
            Path::new("/var/lib/zaobot/firewall-pending/0123456789abcdef.json")
        );
        assert_eq!(unit_name(ID).unwrap(), "zaobot-fw-revert-0123456789abcdef");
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
            assert!(unit_name(bad).is_err(), "应当拒绝 `{bad}`");
        }
    }

    // 5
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

    // 6
    #[test]
    fn write_then_read_round_trips_including_source() {
        let root = temp_root("roundtrip");
        let mut rec = deny_sample(ID);
        rec.forward = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 22,
            protocol: "tcp".into(),
            from: Some("10.0.0.0/8".into()),
        };
        write_record(&root, &rec).unwrap();
        let path = record_path(&root, ID).unwrap();
        assert_eq!(read_record(&path).unwrap(), rec);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 7
    #[cfg(unix)]
    #[test]
    fn record_file_is_0600_and_directory_is_0700() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("mode");
        write_record(&root, &deny_sample(ID)).unwrap();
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
        let _ = std::fs::remove_dir_all(&root);
    }

    // 8
    #[test]
    fn write_leaves_no_temporary_file_behind() {
        let root = temp_root("atomic");
        write_record(&root, &deny_sample(ID)).unwrap();
        let names: Vec<String> = std::fs::read_dir(pending_dir(&root))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![format!("{ID}.json")]);
        let _ = std::fs::remove_dir_all(&root);
    }

    // 9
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

    // 10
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

    // 11
    #[test]
    fn unknown_record_version_is_refused() {
        let root = temp_root("version");
        let mut rec = deny_sample(ID);
        rec.version = 2;
        let path = record_path(&root, ID).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_vec(&rec).unwrap()).unwrap();
        let e = read_record(&path).unwrap_err();
        assert!(e.contains("版本"), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    // 12
    #[test]
    fn list_skips_bad_files_and_sorts_by_created_at() {
        let root = temp_root("list");
        let dir = pending_dir(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let mut a = deny_sample("aaaaaaaaaaaaaaaa");
        a.created_at = 2;
        let mut b = deny_sample("bbbbbbbbbbbbbbbb");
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

    // 13
    #[test]
    fn delete_is_idempotent_but_still_validates_the_id() {
        let root = temp_root("delete");
        write_record(&root, &deny_sample(ID)).unwrap();
        assert!(delete_record(&root, ID).is_ok());
        assert!(!record_path(&root, ID).unwrap().exists());
        assert!(delete_record(&root, ID).is_ok(), "NotFound 视为成功");
        assert!(delete_record(&root, "../x").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 14
    #[test]
    fn bump_attempts_persists_and_fails_for_missing_record() {
        let root = temp_root("attempts");
        write_record(&root, &deny_sample(ID)).unwrap();
        assert_eq!(bump_attempts(&root, ID).unwrap(), 1);
        assert_eq!(bump_attempts(&root, ID).unwrap(), 2);
        assert_eq!(
            read_record(&record_path(&root, ID).unwrap())
                .unwrap()
                .attempts,
            2
        );
        assert!(bump_attempts(&root, "ffffffffffffffff").is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    // 15
    #[tokio::test]
    async fn arm_writes_the_record_before_spawning_and_uses_exact_argv() {
        let root = temp_root("arm-ok");
        let rec = deny_sample(ID);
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
            300,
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
                "--on-active=300s",
                "--timer-property=AccuracySec=1s",
                "--unit=zaobot-fw-revert-0123456789abcdef",
                "--collect",
                "--",
                "/usr/local/bin/zaobot",
                "--data-dir",
                root.to_str().unwrap(),
                "firewall-revert",
                "0123456789abcdef",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 16
    #[tokio::test]
    async fn arm_failure_keeps_the_record_and_reports_stderr_first_line() {
        let root = temp_root("arm-fail");
        let rec = deny_sample(ID);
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

    // 17
    #[tokio::test]
    async fn disarm_ignores_failure_and_missing_command() {
        let failed = runner_from(|_program: &str, _args: &[String]| {
            Ok(CmdOutput::fail(5, "Unit not loaded"))
        });
        assert!(
            disarm(&failed, "zaobot-fw-revert-0123456789abcdef")
                .await
                .is_ok()
        );
        let missing = runner_from(|_program: &str, _args: &[String]| {
            Err(zaobot_tools::ToolError::Unavailable(
                "systemctl 不存在".into(),
            ))
        });
        assert!(
            disarm(&missing, "zaobot-fw-revert-0123456789abcdef")
                .await
                .is_ok()
        );
    }

    // 18
    #[tokio::test]
    async fn timer_active_is_exit_code_only() {
        let active = runner_from(|program: &str, args: &[String]| {
            assert_eq!(program, "systemctl");
            assert_eq!(
                args,
                ["is-active", "zaobot-fw-revert-0123456789abcdef.timer"]
            );
            Ok(CmdOutput::ok("active\n"))
        });
        assert!(timer_active(&active, "zaobot-fw-revert-0123456789abcdef").await);
        let inactive = runner_from(|_p: &str, _a: &[String]| Ok(CmdOutput::fail(3, "inactive")));
        assert!(!timer_active(&inactive, "zaobot-fw-revert-0123456789abcdef").await);
        let missing = runner_from(|_p: &str, _a: &[String]| {
            Err(zaobot_tools::ToolError::Unavailable(
                "systemctl 不存在".into(),
            ))
        });
        assert!(!timer_active(&missing, "zaobot-fw-revert-0123456789abcdef").await);
    }

    // 19
    #[test]
    fn remaining_secs_counts_down_and_clamps_at_zero() {
        let rec = deny_sample(ID);
        assert_eq!(remaining_secs(&rec, rec.deadline_at - 120), 120);
        assert_eq!(remaining_secs(&rec, rec.deadline_at), 0);
        assert_eq!(remaining_secs(&rec, rec.deadline_at + 5), 0);
    }
}
