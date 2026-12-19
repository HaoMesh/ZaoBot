//! ZAO-02: deterministic execution of Bot routines (ADR-061).
//!
//! Everything in this module is deliberately fixed:
//!
//! - Only `host_inspect`, `site_backup` and `db_dump` may execute.
//! - `host_inspect` is a bounded, read-only collector with an allowlist of
//!   sections; it never calls a model.
//! - `site_backup` / `db_dump` map saved parameters onto the two built-in
//!   playbooks and reuse the existing `start_run_with_gate` / `await_done`
//!   pipeline. The dump file name is generated here; the routine never stores
//!   a path or a `{timestamp}` template.
//! - The instruction never reaches a shell, a model or a permission decision.
//!   Routine notifications are a separate, explicitly
//!   configured extension (ZAO-NOTIFY-01): notification state is written only
//!   after the execution receipt is committed and never changes execution,
//!   reports or the definition.
//!
//! The scheduler calls [`tick_due`] for each due definition (32 per tick,
//! serial). The HTTP layer calls the validator and view builders here so the
//! API and the executor cannot drift apart.

use crate::error::{ApiError, ApiResult};
use crate::routes_playbook::{
    ReauthProof, RunRequest, await_done, find_playbook, start_run_with_gate,
};
use crate::state::AppState;
use crate::webhook::WebhookFailure;
use axum::http::StatusCode;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use tokio::sync::OwnedMutexGuard;
use zaobot_core::db::{
    BotProfileRow, BotRoutineRow, BotRoutineRunRow, RoutineClaimOutcome, RoutineFinishOutcome,
};
use zaobot_dbadmin::{DbName, Engine as DbEngine};
use zaobot_playbook::cron::CronSpec;
use zaobot_playbook::model::Playbook;
use zaobot_playbook::time;

pub const TASK_TYPES: &[&str] = &["host_inspect", "site_backup", "db_dump"];
pub const HOST_SECTIONS: &[&str] = &["host", "resources", "disks", "failed_services", "security"];

/// Late occurrences older than this are skipped, never caught up.
pub const GRACE_SECS: i64 = 600;
/// Upper bound for routines handled by one tick.
pub const MAX_ROUTINES_PER_TICK: usize = 32;
/// Serialized report cap (bytes). The DB CHECK is only a backstop; the
/// collector truncates before writing.
pub const MAX_REPORT_BYTES: usize = 16 * 1024;
/// ZAO-NOTIFY-01: safe delivery summary length stored on a receipt.
pub const DELIVERY_ERROR_MAX: usize = 300;

const MAX_DISKS: usize = 32;
const MAX_FAILED_UNITS: usize = 50;
const MAX_SECURITY_ITEMS: usize = 20;

const HOSTNAME_MAX: usize = 255;
const DESCRIPTION_MAX: usize = 256;
const TITLE_MAX: usize = 160;

/// Why an authorization/config check failed. The HTTP layer maps these to the
/// ZAO-02 error codes; the scheduler maps them to stable receipt `error_code`s
/// (and decides whether the definition must be disabled).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigErrorKind {
    Params,
    Schedule,
    NotManaged,
    Policy,
    CapabilityDenied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub kind: ConfigErrorKind,
    pub message: String,
}

impl ConfigError {
    fn new(kind: ConfigErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn to_api(self) -> ApiError {
        let (status, code) = match self.kind {
            ConfigErrorKind::Params | ConfigErrorKind::Schedule => {
                (StatusCode::BAD_REQUEST, "invalid_routine")
            }
            ConfigErrorKind::NotManaged => (StatusCode::CONFLICT, "routine_not_managed"),
            ConfigErrorKind::Policy => (StatusCode::CONFLICT, "routine_policy_changed"),
            ConfigErrorKind::CapabilityDenied => (StatusCode::BAD_REQUEST, "permission_denied"),
        };
        ApiError::Coded {
            status,
            code,
            message: self.message,
        }
    }

    /// Stable `bot_routine_runs.error_code` for a skipped occurrence.
    pub fn scheduler_code(&self) -> &'static str {
        match self.kind {
            ConfigErrorKind::Params => "invalid_params",
            ConfigErrorKind::Schedule => "invalid_config",
            ConfigErrorKind::NotManaged | ConfigErrorKind::Policy => "policy_changed",
            ConfigErrorKind::CapabilityDenied => "capability_denied",
        }
    }

    /// Invalid params/config can never succeed on a later tick without an
    /// edit, so the definition is disabled; policy/permission failures stay
    /// enabled and surface as `blocked_reason` for the user to fix.
    pub fn disables_routine(&self) -> bool {
        matches!(
            self.kind,
            ConfigErrorKind::Params | ConfigErrorKind::Schedule
        )
    }
}

/// Canonical, allowlisted routine configuration. Only these fields are ever
/// derived from user input; nothing else reaches the executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Normalized {
    pub task_type: String,
    pub params_json: String,
    pub sections: Vec<String>,
    pub site: Option<String>,
    pub connection: Option<String>,
    pub engine: Option<String>,
    pub database: Option<String>,
    /// Non-secret connection identity for the policy snapshot. A password
    /// rotation must not invalidate the authorization, but a host/port/socket/
    /// username/origin rebinding must.
    pub connection_meta: Option<Value>,
}

pub fn check_bot_for_enable(bot: &BotProfileRow) -> Result<(), ConfigError> {
    if !bot.can_execute_low_risk {
        return Err(ConfigError::new(
            ConfigErrorKind::CapabilityDenied,
            "该 Bot 未开启「低风险执行」权限，不能运行无人值守任务",
        ));
    }
    Ok(())
}

fn secret_shape(text: &str) -> bool {
    crate::routes_bots::contains_secret_shape(text)
}

/// Strict parameter whitelist. The returned canonical JSON is what gets
/// stored; `params` is never copied through verbatim.
pub async fn validate_params(
    state: &AppState,
    task_type: &str,
    params: &Value,
) -> Result<Normalized, ConfigError> {
    let obj = params
        .as_object()
        .ok_or_else(|| ConfigError::new(ConfigErrorKind::Params, "例行任务参数必须是 JSON 对象"))?;
    match task_type {
        "host_inspect" => {
            for key in obj.keys() {
                if key != "sections" {
                    return Err(ConfigError::new(
                        ConfigErrorKind::Params,
                        "巡检参数只允许 sections",
                    ));
                }
            }
            let mut sections = Vec::new();
            if let Some(raw) = obj.get("sections") {
                let items = raw.as_array().ok_or_else(|| {
                    ConfigError::new(ConfigErrorKind::Params, "sections 必须是字符串数组")
                })?;
                for item in items {
                    let name = item.as_str().ok_or_else(|| {
                        ConfigError::new(ConfigErrorKind::Params, "sections 必须是字符串数组")
                    })?;
                    if !HOST_SECTIONS.contains(&name) {
                        return Err(ConfigError::new(
                            ConfigErrorKind::Params,
                            "巡检分区不在白名单内",
                        ));
                    }
                    if !sections.iter().any(|s: &String| s == name) {
                        sections.push(name.to_string());
                    }
                }
            }
            let canonical = if sections.is_empty() {
                json!({})
            } else {
                json!({"sections": sections})
            };
            Ok(Normalized {
                task_type: task_type.to_string(),
                params_json: canonical.to_string(),
                sections,
                site: None,
                connection: None,
                engine: None,
                database: None,
                connection_meta: None,
            })
        }
        "site_backup" => {
            for key in obj.keys() {
                if key != "site" {
                    return Err(ConfigError::new(
                        ConfigErrorKind::Params,
                        "站点备份参数只允许 site（不接受 site_root / backup_dir / 路径）",
                    ));
                }
            }
            let raw = obj
                .get("site")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ConfigError::new(ConfigErrorKind::Params, "site 必填"))?;
            let site = raw.to_ascii_lowercase();
            if secret_shape(&site) || !zaobot_sites::validate::valid_domain(&site) {
                return Err(ConfigError::new(
                    ConfigErrorKind::Params,
                    "site 不是合法域名",
                ));
            }
            let root = state.cfg.data_dir.join("nginx");
            let found = zaobot_sites::one(root, &site).await;
            match found {
                Some(row) if row.created_by_zaobot => {}
                _ => {
                    return Err(ConfigError::new(
                        ConfigErrorKind::NotManaged,
                        "该站点不是 ZaoBot 管理的站点，不能例行备份",
                    ));
                }
            }
            Ok(Normalized {
                task_type: task_type.to_string(),
                params_json: json!({"site": site}).to_string(),
                sections: Vec::new(),
                site: Some(site),
                connection: None,
                engine: None,
                database: None,
                connection_meta: None,
            })
        }
        "db_dump" => {
            for key in obj.keys() {
                if key != "connection" && key != "database" {
                    return Err(ConfigError::new(
                        ConfigErrorKind::Params,
                        "数据库导出参数只允许 connection 与 database（不接受 dump_file / 主机 / 密码 / DSN / 路径）",
                    ));
                }
            }
            let database = obj
                .get("database")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ConfigError::new(ConfigErrorKind::Params, "database 必填"))?;
            let connection = match obj.get("connection") {
                None | Some(Value::Null) => "local".to_string(),
                Some(value) => {
                    let raw = value.as_str().ok_or_else(|| {
                        ConfigError::new(ConfigErrorKind::Params, "connection 必须是字符串")
                    })?;
                    let raw = raw.trim();
                    if raw.is_empty() {
                        return Err(ConfigError::new(
                            ConfigErrorKind::Params,
                            "connection 不能为空",
                        ));
                    }
                    if raw.contains(':') {
                        return Err(ConfigError::new(
                            ConfigErrorKind::Params,
                            "connection 必须是已保存的连接 id 或 local，不接受来源别名",
                        ));
                    }
                    raw.to_string()
                }
            };
            let (engine, connection_meta) = if connection == "local" {
                (
                    "mysql".to_string(),
                    json!({
                        "host": Value::Null,
                        "port": Value::Null,
                        "socket": Value::Null,
                        "username": Value::Null,
                        "origin": "local",
                        "app_instance": Value::Null,
                    }),
                )
            } else {
                let row = state
                    .db
                    .get_db_connection(&connection)
                    .map_err(|_| {
                        ConfigError::new(ConfigErrorKind::NotManaged, "读取数据库连接失败")
                    })?
                    .ok_or_else(|| {
                        ConfigError::new(ConfigErrorKind::NotManaged, "数据库连接不存在")
                    })?;
                let engine = match row.engine.as_str() {
                    "mysql" | "postgres" => row.engine.clone(),
                    _ => {
                        return Err(ConfigError::new(
                            ConfigErrorKind::NotManaged,
                            "数据库连接的引擎不受支持",
                        ));
                    }
                };
                // 口令之外的全部绑定信息都进快照；口令轮换不应让 routine 失效。
                let meta = json!({
                    "host": row.host,
                    "port": row.port,
                    "socket": row.socket,
                    "username": row.username,
                    "origin": row.origin,
                    "app_instance": row.app_instance,
                });
                (engine, meta)
            };
            let engine_enum = if engine == "postgres" {
                DbEngine::Postgres
            } else {
                DbEngine::MySql
            };
            DbName::validate_for(engine_enum, database).map_err(|_| {
                ConfigError::new(ConfigErrorKind::Params, "database 不是合法的数据库标识")
            })?;
            Ok(Normalized {
                task_type: task_type.to_string(),
                params_json: json!({"connection": connection, "database": database}).to_string(),
                sections: Vec::new(),
                site: None,
                connection: Some(connection),
                engine: Some(engine),
                database: Some(database.to_string()),
                connection_meta: Some(connection_meta),
            })
        }
        _ => Err(ConfigError::new(
            ConfigErrorKind::Params,
            "未知 task_type（只允许 host_inspect / site_backup / db_dump）",
        )),
    }
}

pub fn parse_schedule(schedule: Option<&str>) -> Result<CronSpec, ConfigError> {
    let raw = schedule
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ConfigError::new(ConfigErrorKind::Schedule, "启用例行任务必须提供 cron"))?;
    if raw.chars().count() > 128 {
        return Err(ConfigError::new(
            ConfigErrorKind::Schedule,
            "cron 表达式不能超过 128 个字符",
        ));
    }
    CronSpec::parse(raw)
        .map_err(|e| ConfigError::new(ConfigErrorKind::Schedule, format!("cron 表达式无效：{e}")))
}

pub fn next_after(spec: &CronSpec, now: i64) -> Result<i64, ConfigError> {
    spec.next_after(now).ok_or_else(|| {
        ConfigError::new(
            ConfigErrorKind::Schedule,
            "cron 表达式在未来五年内没有触发点",
        )
    })
}

/// The only playbooks a routine may reach. Loaded fresh on every check so a
/// changed definition fails closed instead of trusting a matching id.
pub fn expected_playbook(
    state: &AppState,
    task_type: &str,
) -> Result<Option<Playbook>, ConfigError> {
    if task_type == "host_inspect" {
        return Ok(None);
    }
    if !matches!(task_type, "site_backup" | "db_dump") {
        return Err(ConfigError::new(ConfigErrorKind::Params, "未知 task_type"));
    }
    let playbook = find_playbook(state, task_type)
        .map_err(|_| ConfigError::new(ConfigErrorKind::Policy, "内置剧本不可用"))?;
    let safe = zaobot_playbook::builtin::is_builtin(&playbook.id)
        && playbook.id == task_type
        && !playbook.requires_reauth()
        && !playbook.danger
        && !playbook.confirm_only
        && playbook.sensitive_names().is_empty()
        && playbook
            .steps
            .iter()
            .map(|step| step.action.as_str())
            .eq(std::iter::once(task_type))
        && playbook.steps.iter().all(|step| step.rollback.is_none());
    if !safe {
        return Err(ConfigError::new(
            ConfigErrorKind::Policy,
            "内置剧本策略已变化（敏感/再认证/危险/动作不符），已拒绝无人值守执行",
        ));
    }
    Ok(Some(playbook))
}

fn playbook_digest(playbook: &Playbook) -> String {
    let bytes = serde_json::to_vec(playbook).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

/// Authorization snapshot persisted on enable/re-enable. `revision` doubles as
/// the receipt `policy_revision`; the rest is compared field-for-field on each
/// tick so any tightening (or playbook drift) fails closed.
pub fn build_policy_snapshot(
    state: &AppState,
    bot: &BotProfileRow,
    normalized: &Normalized,
    revision: i64,
) -> Result<Value, ConfigError> {
    let playbook = expected_playbook(state, &normalized.task_type)?;
    let mut snapshot = json!({
        "revision": revision,
        "task_type": normalized.task_type,
        "bot": {
            "can_propose": bot.can_propose,
            "can_execute_low_risk": bot.can_execute_low_risk,
            "can_execute_dangerous": bot.can_execute_dangerous,
            "max_steps": bot.max_steps,
            "max_history_messages": bot.max_history_messages,
            "max_tool_result_chars": bot.max_tool_result_chars,
        },
        "global": {
            "agent.max_steps": state.settings.get_int("agent.max_steps"),
            "agent.max_history_messages": state.settings.get_int("agent.max_history_messages"),
            "agent.max_tool_result_chars": state.settings.get_int("agent.max_tool_result_chars"),
        },
        "target": match normalized.task_type.as_str() {
            "site_backup" => json!({
                "site": normalized.site,
                "created_by_zaobot": true,
            }),
            "db_dump" => {
                let mut target = json!({
                    "connection": normalized.connection,
                    "engine": normalized.engine,
                    "database": normalized.database,
                });
                if let (Some(Value::Object(meta)), Some(obj)) =
                    (&normalized.connection_meta, target.as_object_mut())
                {
                    for (key, value) in meta {
                        obj.insert(key.clone(), value.clone());
                    }
                }
                target
            }
            _ => Value::Null,
        },
        "playbook": match &playbook {
            Some(pb) => json!({
                "id": pb.id,
                "digest": playbook_digest(pb),
                "actions": pb.steps.iter().map(|s| s.action.clone()).collect::<Vec<_>>(),
            }),
            None => Value::Null,
        },
    });
    snapshot["schema_version"] = json!(1);
    Ok(snapshot)
}

pub fn policy_revision(raw: &str) -> i64 {
    serde_json::from_str::<Value>(raw)
        .ok()
        .and_then(|v| v.get("revision").and_then(Value::as_i64))
        .filter(|revision| *revision >= 1)
        .unwrap_or(1)
}

/// Compares everything except the monotonic revision.
pub fn policy_equivalent(stored: &str, fresh: &Value) -> bool {
    let Ok(mut stored) = serde_json::from_str::<Value>(stored) else {
        return false;
    };
    let mut fresh = fresh.clone();
    if let Some(obj) = stored.as_object_mut() {
        obj.remove("revision");
    }
    if let Some(obj) = fresh.as_object_mut() {
        obj.remove("revision");
    }
    stored == fresh
}

/// Fresh validation of a stored definition, used before execution and for
/// `blocked_reason` in views.
pub async fn validate_stored(
    state: &AppState,
    routine: &BotRoutineRow,
) -> Result<Normalized, ConfigError> {
    let params: Value = serde_json::from_str(&routine.params).map_err(|_| {
        ConfigError::new(
            ConfigErrorKind::Params,
            "例行任务参数不是合法 JSON，请重新保存",
        )
    })?;
    validate_params(state, &routine.task_type, &params).await
}

/// Full scheduled-execution gate: structural params, target ownership, the
/// playbook definition and the persisted policy snapshot.
pub async fn validate_stored_with_policy(
    state: &AppState,
    bot: &BotProfileRow,
    routine: &BotRoutineRow,
) -> Result<Normalized, ConfigError> {
    let normalized = validate_stored(state, routine).await?;
    let fresh = build_policy_snapshot(
        state,
        bot,
        &normalized,
        policy_revision(&routine.policy_snapshot_json),
    )?;
    if !policy_equivalent(&routine.policy_snapshot_json, &fresh) {
        return Err(ConfigError::new(
            ConfigErrorKind::Policy,
            "授权配置已变化，请暂停后重新启用以刷新策略快照",
        ));
    }
    Ok(normalized)
}

fn short_text(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    ((used as f64 / total as f64) * 1000.0).round() / 10.0
}

/// 容量型挂载（HostMonitor 已过滤）→ 有界 section。降级时必须显式
/// `available:false`，不能用空数组冒充「没有磁盘」。
fn disks_section(disks: &[zaobot_core::model::DiskInfo], degraded: bool) -> Value {
    if degraded {
        return json!({"available": false, "items": Value::Null, "truncated": false});
    }
    let mut items: Vec<Value> = disks
        .iter()
        .map(|disk| {
            let used = disk.total.saturating_sub(disk.available);
            json!({
                "name": short_text(&disk.name, HOSTNAME_MAX),
                "mount": short_text(&disk.mount, HOSTNAME_MAX),
                "fs": short_text(&disk.fs, 64),
                "total": disk.total,
                "available": disk.available,
                "used_percent": percent(used, disk.total),
            })
        })
        .collect();
    items.sort_by(|a, b| {
        let av = a["used_percent"].as_f64().unwrap_or(0.0);
        let bv = b["used_percent"].as_f64().unwrap_or(0.0);
        bv.partial_cmp(&av).unwrap_or(std::cmp::Ordering::Equal)
    });
    let truncated = items.len() > MAX_DISKS;
    items.truncate(MAX_DISKS);
    json!({"available": true, "items": items, "truncated": truncated})
}

/// Bounded, fixed host inspection. Every section is independently fail-soft;
/// only when every requested section is unavailable does the occurrence fail.
pub async fn collect_host_inspect(state: &AppState, sections: &[String]) -> (Value, bool) {
    let wanted = |name: &str| sections.is_empty() || sections.iter().any(|s| s == name);
    let now = time::now_secs();
    let snapshot = state.host.snapshot();
    let degraded = snapshot.sampled_at <= 0;
    let mut partial = false;
    let mut notes: Vec<String> = Vec::new();
    let mut map = Map::new();
    let mut available = 0usize;
    let mut requested = 0usize;

    if wanted("host") {
        requested += 1;
        if degraded {
            partial = true;
            notes.push("host snapshot is degraded".into());
            map.insert(
                "host".into(),
                json!({
                    "available": true,
                    "hostname": Value::Null,
                    "timezone": Value::Null,
                    "os": Value::Null,
                    "kernel": Value::Null,
                    "arch": Value::Null,
                    "uptime_secs": Value::Null,
                    "cpu_count": Value::Null,
                    "sampled_at": 0,
                    "note": "host sampling is degraded",
                }),
            );
        } else {
            available += 1;
            map.insert(
                "host".into(),
                json!({
                    "available": true,
                    "hostname": short_text(&snapshot.hostname, HOSTNAME_MAX),
                    "timezone": short_text(&snapshot.timezone, HOSTNAME_MAX),
                    "os": short_text(&snapshot.os, HOSTNAME_MAX),
                    "kernel": short_text(&snapshot.kernel, HOSTNAME_MAX),
                    "arch": short_text(&snapshot.arch, HOSTNAME_MAX),
                    "uptime_secs": snapshot.uptime_secs,
                    "cpu_count": snapshot.cpu_count,
                    "sampled_at": snapshot.sampled_at,
                }),
            );
        }
    }

    if wanted("resources") {
        requested += 1;
        if degraded {
            partial = true;
            map.insert(
                "resources".into(),
                json!({
                    "available": true,
                    "cpu_percent": Value::Null,
                    "load": Value::Null,
                    "memory": Value::Null,
                    "swap": Value::Null,
                    "note": "host sampling is degraded",
                }),
            );
        } else {
            available += 1;
            map.insert(
                "resources".into(),
                json!({
                    "available": true,
                    "cpu_percent": ((snapshot.cpu_usage as f64) * 10.0).round() / 10.0,
                    "load": snapshot.load_avg,
                    "memory": {
                        "total": snapshot.mem_total,
                        "used": snapshot.mem_used,
                        "percent": percent(snapshot.mem_used, snapshot.mem_total),
                    },
                    "swap": {
                        "total": snapshot.swap_total,
                        "used": snapshot.swap_used,
                        "percent": percent(snapshot.swap_used, snapshot.swap_total),
                    },
                }),
            );
        }
    }

    if wanted("disks") {
        requested += 1;
        if degraded {
            // 没有可靠的主机读数时不能把空数组当成“没有磁盘”。
            partial = true;
            notes.push("disks unavailable: host sampling is degraded".into());
            map.insert("disks".into(), disks_section(&[], true));
        } else {
            available += 1;
            map.insert("disks".into(), disks_section(&snapshot.disks, false));
        }
    }

    if wanted("failed_services") {
        requested += 1;
        match crate::routes_overview::failed_units_json(state).await {
            Some(value) => {
                available += 1;
                let mut units: Vec<Value> = value
                    .get("units")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .take(MAX_FAILED_UNITS)
                    .map(|unit| {
                        json!({
                            "unit": short_text(
                                unit.get("unit").and_then(Value::as_str).unwrap_or(""),
                                HOSTNAME_MAX
                            ),
                            "description": short_text(
                                unit.get("description").and_then(Value::as_str).unwrap_or(""),
                                DESCRIPTION_MAX
                            ),
                        })
                    })
                    .collect();
                let count = value
                    .get("count")
                    .and_then(Value::as_u64)
                    .unwrap_or(units.len() as u64);
                let truncated =
                    units.len() as u64 > MAX_FAILED_UNITS as u64 || count > MAX_FAILED_UNITS as u64;
                units.truncate(MAX_FAILED_UNITS);
                map.insert(
                    "failed_services".into(),
                    json!({
                        "available": true,
                        "count": count,
                        "units": units,
                        "truncated": truncated,
                    }),
                );
            }
            None => {
                partial = true;
                notes.push("failed services unavailable".into());
                map.insert(
                    "failed_services".into(),
                    json!({"available": false, "count": Value::Null, "units": Value::Null}),
                );
            }
        }
    }

    if wanted("security") {
        requested += 1;
        available += 1;
        let report = crate::routes_security::scan_cached(state).await;
        let mut counts = json!({"high": 0, "medium": 0, "low": 0, "info": 0});
        for finding in &report.findings {
            let key = match finding.severity {
                zaobot_discover::security::Severity::High => "high",
                zaobot_discover::security::Severity::Medium => "medium",
                zaobot_discover::security::Severity::Low => "low",
                zaobot_discover::security::Severity::Info => "info",
            };
            let current = counts[key].as_u64().unwrap_or(0);
            counts[key] = json!(current + 1);
        }
        let total = report.findings.len();
        let items: Vec<Value> = report
            .findings
            .iter()
            .take(MAX_SECURITY_ITEMS)
            .map(|finding| {
                json!({
                    "id": finding.id,
                    "severity": finding.severity,
                    "title": short_text(&finding.title, TITLE_MAX),
                })
            })
            .collect();
        let truncated = items.len() < total;
        map.insert(
            "security".into(),
            json!({
                "available": true,
                "scanned_at": report.scanned_at,
                "counts": counts,
                "items": items,
                "truncated": truncated,
            }),
        );
    }

    let mut report = json!({
        "schema_version": 1,
        "sampled_at": now,
        "partial": partial,
        "notes": notes,
        "sections": Value::Object(map),
    });
    trim_report(&mut report);
    let all_unavailable = requested > 0 && available == 0;
    (report, all_unavailable)
}

/// Hard byte cap. Arrays shrink first, then notes, then whole sections become
/// `available:false`. This is the only place that enforces the 16 KiB budget.
fn trim_report(report: &mut Value) {
    let size = |value: &Value| serde_json::to_vec(value).map(|v| v.len()).unwrap_or(0);
    if size(report) <= MAX_REPORT_BYTES {
        return;
    }
    loop {
        if size(report) <= MAX_REPORT_BYTES {
            return;
        }
        let mut trimmed = false;
        for section in ["security", "failed_services", "disks"] {
            if let Some(items) = report
                .pointer_mut(&format!("/sections/{section}/items"))
                .and_then(Value::as_array_mut)
            {
                if items.pop().is_some() {
                    if let Some(section) = report
                        .pointer_mut(&format!("/sections/{section}"))
                        .and_then(Value::as_object_mut)
                    {
                        section.insert("truncated".into(), json!(true));
                    }
                    trimmed = true;
                    break;
                }
            }
            if let Some(units) = report
                .pointer_mut(&format!("/sections/{section}/units"))
                .and_then(Value::as_array_mut)
            {
                if units.pop().is_some() {
                    if let Some(section) = report
                        .pointer_mut(&format!("/sections/{section}"))
                        .and_then(Value::as_object_mut)
                    {
                        section.insert("truncated".into(), json!(true));
                    }
                    trimmed = true;
                    break;
                }
            }
        }
        if trimmed {
            continue;
        }
        if let Some(notes) = report.get_mut("notes").and_then(Value::as_array_mut) {
            if notes.pop().is_some() {
                continue;
            }
        }
        // Drop the largest remaining section body. Keep `available:false` so
        // the report says why it is thin.
        let mut dropped = false;
        let mut best: Option<(usize, String)> = None;
        if let Some(sections) = report.get_mut("sections").and_then(Value::as_object_mut) {
            for (name, value) in sections.iter() {
                let len = size(value);
                if len > 2 && best.as_ref().map(|(n, _)| len > *n).unwrap_or(true) {
                    best = Some((len, name.clone()));
                }
            }
            if let Some((_, name)) = best {
                if let Some(slot) = sections.get_mut(&name) {
                    *slot = json!({"available": false, "note": "truncated to report limit"});
                    dropped = true;
                }
            }
        }
        if !dropped {
            // Last resort: replace the whole object with a minimal valid one.
            *report = json!({
                "schema_version": 1,
                "sampled_at": report.get("sampled_at").cloned().unwrap_or(Value::Null),
                "partial": true,
                "notes": ["report truncated"],
                "sections": {},
            });
            return;
        }
        report["partial"] = json!(true);
    }
}

fn generate_dump_file(database: &str, engine: &str) -> Result<String, ConfigError> {
    let stamp = zaobot_playbook::time::fmt_stamp(zaobot_playbook::time::now_secs());
    let suffix = if engine == "postgres" {
        ".dump"
    } else {
        ".sql"
    };
    let name = format!("{database}-{stamp}{suffix}");
    if name.len() > 255
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || !name.ends_with(suffix)
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(ConfigError::new(
            ConfigErrorKind::Params,
            "服务端生成的 dump_file 不合法",
        ));
    }
    Ok(name)
}

/// Maps the saved routine parameters onto the built-in playbooks. Nothing the
/// user stored is passed through here except the validated site/database and
/// connection id.
pub fn fixed_playbook_params(
    state: &AppState,
    normalized: &Normalized,
) -> Result<BTreeMap<String, String>, ConfigError> {
    match normalized.task_type.as_str() {
        "site_backup" => {
            let site = normalized
                .site
                .clone()
                .ok_or_else(|| ConfigError::new(ConfigErrorKind::Params, "站点备份缺少 site"))?;
            Ok(BTreeMap::from([
                ("domain".to_string(), site),
                (
                    "site_root".to_string(),
                    state
                        .cfg
                        .data_dir
                        .join("nginx")
                        .to_string_lossy()
                        .into_owned(),
                ),
                (
                    "backup_dir".to_string(),
                    state
                        .cfg
                        .data_dir
                        .join("backups/sites")
                        .to_string_lossy()
                        .into_owned(),
                ),
            ]))
        }
        "db_dump" => {
            let engine = normalized
                .engine
                .clone()
                .ok_or_else(|| ConfigError::new(ConfigErrorKind::Params, "数据库导出缺少引擎"))?;
            let connection = normalized
                .connection
                .clone()
                .ok_or_else(|| ConfigError::new(ConfigErrorKind::Params, "数据库导出缺少连接"))?;
            let database = normalized.database.clone().ok_or_else(|| {
                ConfigError::new(ConfigErrorKind::Params, "数据库导出缺少数据库名")
            })?;
            let dump_file = generate_dump_file(&database, &engine)?;
            Ok(BTreeMap::from([
                ("engine".to_string(), engine),
                ("connection".to_string(), connection),
                ("database".to_string(), database),
                ("dump_file".to_string(), dump_file),
            ]))
        }
        _ => Err(ConfigError::new(
            ConfigErrorKind::Params,
            "该 task_type 没有固定剧本映射",
        )),
    }
}

fn audit(state: &AppState, user_id: Option<i64>, username: &str, action: &str, detail: &str) {
    if let Err(e) = state
        .db
        .audit(user_id, Some(username), None, action, Some(detail))
    {
        tracing::warn!(error = %e, action, "写例行任务审计失败");
    }
}

fn audit_detail(run: &BotRoutineRunRow, status: &str, code: Option<&str>) -> String {
    // Only opaque ids and stable enums: never params, paths, reports or secrets.
    format!(
        "bot={} routine={} task={} rev={} status={} code={} run={} playbook_run={}",
        run.bot_id,
        run.routine_id,
        run.task_type,
        run.config_revision,
        status,
        code.unwrap_or("-"),
        run.id,
        run.playbook_run_id.as_deref().unwrap_or("-")
    )
}

fn new_run_id() -> String {
    format!("brr_{}", &zaobot_core::auth::generate_token()[..16])
}

/// Which event switch applies to a terminal run. `interrupted` is a
/// failure-like outcome: it is reported through the failure switch.
fn notification_event_enabled(routine: &BotRoutineRow, status: &str) -> bool {
    match status {
        "ok" => routine.notify_on_success,
        "failed" | "interrupted" => routine.notify_on_failure,
        "skipped" => routine.notify_on_skipped,
        _ => false,
    }
}

/// Decrypt the per-routine Webhook URL. Errors never contain the URL,
/// ciphertext or any plaintext fragment.
pub fn decrypt_routine_webhook(state: &AppState, enc: Option<&str>) -> Result<String, String> {
    let enc = enc
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "通知未配置 Webhook 地址".to_string())?;
    let blob = hex::decode(enc).map_err(|_| "Webhook 地址密文已损坏，请重新填写".to_string())?;
    state
        .key
        .decrypt_str(&blob)
        .map_err(|_| "Webhook 地址无法解密（主密钥可能已更换），请重新填写".to_string())
}

fn notification_text(bot_name: &str, routine_name: &str, status: &str) -> String {
    let bot = short_text(bot_name, 80);
    let routine = short_text(routine_name, 120);
    match status {
        "ok" => format!("Bot「{bot}」的例行任务「{routine}」执行成功"),
        "failed" => format!("Bot「{bot}」的例行任务「{routine}」执行失败"),
        "skipped" => format!("Bot「{bot}」的例行任务「{routine}」已跳过"),
        "interrupted" => format!("Bot「{bot}」的例行任务「{routine}」执行中断，请人工检查"),
        _ => format!("Bot「{bot}」的例行任务「{routine}」状态已更新"),
    }
}

/// Bounded, fixed notification payload. It never contains the report, params,
/// host paths, database names, the Webhook URL, tokens or tool arguments.
pub fn notification_payload(bot_name: &str, routine: &BotRoutineRunRow, status: &str) -> Value {
    json!({
        "source": "zao_bot_routine",
        "bot": {
            "id": routine.bot_id,
            "name": short_text(bot_name, 80),
        },
        "routine": {
            "id": routine.routine_id,
            "name": short_text(&routine.routine_name, 120),
            "task_type": routine.task_type,
        },
        "run": {
            "id": routine.id,
            "status": status,
            "scheduled_at": routine.scheduled_at,
            "started_at": routine.started_at,
            "finished_at": routine.finished_at,
            "error_code": routine.error_code,
        },
        "text": notification_text(bot_name, &routine.routine_name, status),
    })
}

/// Fixed test payload. The envelope stays the same shape as an execution
/// notification, with `test=true` and a null run.
pub fn notification_test_payload(bot_name: &str, routine: &BotRoutineRow) -> Value {
    let bot = short_text(bot_name, 80);
    let name = short_text(&routine.name, 120);
    json!({
        "source": "zao_bot_routine",
        "test": true,
        "bot": {
            "id": routine.bot_id,
            "name": bot,
        },
        "routine": {
            "id": routine.id,
            "name": name,
            "task_type": routine.task_type,
        },
        "run": Value::Null,
        "text": format!(
            "这是一条测试通知：Bot「{bot}」的例行任务「{name}」的通知接收端已连通。"
        ),
    })
}

/// Background delivery for one terminal receipt. Execution is already
/// committed; only `delivery_status/delivery_error/delivery_attempted_at` of
/// this receipt are ever written. The `not_requested → pending` conditional
/// update makes a run dispatch at most once.
pub async fn deliver_run_notification(state: &AppState, run: &BotRoutineRunRow) {
    if !matches!(
        run.execution_status.as_str(),
        "ok" | "failed" | "skipped" | "interrupted"
    ) {
        return;
    }
    let routine = match state.db.get_bot_routine_by_id(&run.routine_id) {
        Ok(Some(routine)) => routine,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(error = %e, run = %run.id, "读取例行任务通知配置失败");
            return;
        }
    };
    if !routine.notify_enabled || !notification_event_enabled(&routine, &run.execution_status) {
        return;
    }
    let bot_name = match state.db.get_bot_any(&run.bot_id) {
        Ok(Some(bot)) => bot.name,
        Ok(None) => String::new(),
        Err(e) => {
            tracing::warn!(error = %e, run = %run.id, "读取通知 Bot 名称失败");
            String::new()
        }
    };
    if !state
        .db
        .mark_bot_routine_run_delivery_pending(&run.id, time::now_secs())
        .unwrap_or(false)
    {
        return;
    }
    let payload = notification_payload(&bot_name, run, &run.execution_status);
    let result = match decrypt_routine_webhook(state, routine.notify_webhook_enc.as_deref()) {
        Ok(url) => state.webhook.post_json(&url, &payload).await,
        Err(message) => Err(WebhookFailure {
            status: None,
            reason: message,
            detail: None,
        }),
    };
    let (status, error) = match result {
        Ok(_) => ("sent", None),
        Err(failure) => (
            "failed",
            Some(short_text(&failure.summary(), DELIVERY_ERROR_MAX)),
        ),
    };
    match state.db.finish_bot_routine_run_delivery(
        &run.id,
        status,
        error.as_deref(),
        time::now_secs(),
    ) {
        Ok(true) => {
            if let Some(error) = error {
                // The summary is URL-free and response-body-free by construction.
                tracing::warn!(run = %run.id, routine = %run.routine_id, error = %error, "例行任务通知发送失败");
            }
        }
        Ok(false) => {}
        Err(e) => tracing::warn!(error = %e, run = %run.id, "写入通知投递结果失败"),
    }
}

/// Spawn delivery after a terminal receipt has been committed. No delivery is
/// attempted for queued/running receipts and no pending receipt is re-sent.
pub fn spawn_run_notification(state: &AppState, run: &BotRoutineRunRow) {
    let state = state.clone();
    let run = run.clone();
    tokio::spawn(async move {
        deliver_run_notification(&state, &run).await;
    });
}

/// Startup recovery produces interrupted receipts; the server dispatches their
/// notifications only for this startup's transitions. Any `pending` receipt
/// left by a crash is deliberately not re-sent.
pub fn spawn_recovered_notifications(state: &AppState, runs: Vec<BotRoutineRunRow>) {
    for run in runs {
        spawn_run_notification(state, &run);
    }
}

fn finish_skipped(state: &AppState, run: &BotRoutineRunRow, code: &str) {
    match state.db.finish_bot_routine_run(
        &run.id,
        "queued",
        "skipped",
        Some(code),
        r#"{"schema_version":1}"#,
        None,
        time::now_secs(),
    ) {
        Ok(RoutineFinishOutcome::Finished(done)) => spawn_run_notification(state, &done),
        Ok(RoutineFinishOutcome::Conflict) => {}
        Ok(RoutineFinishOutcome::NotFound) => {}
        Err(e) => tracing::warn!(error = %e, run = %run.id, "收尾跳过回执失败"),
    }
    audit(
        state,
        None,
        "scheduler",
        "bot_routine_skipped",
        &audit_detail(run, "skipped", Some(code)),
    );
}

struct ExecResult {
    ok: bool,
    report: Value,
    playbook_run_id: Option<String>,
}

async fn execute_inner(
    state: AppState,
    bot: BotProfileRow,
    normalized: Normalized,
    guard: OwnedMutexGuard<()>,
) -> ExecResult {
    if normalized.task_type == "host_inspect" {
        let (report, all_failed) = collect_host_inspect(&state, &normalized.sections).await;
        return ExecResult {
            ok: !all_failed,
            report,
            playbook_run_id: None,
        };
    }
    let playbook = match expected_playbook(&state, &normalized.task_type) {
        Ok(Some(pb)) => pb,
        Ok(None) | Err(_) => {
            return ExecResult {
                ok: false,
                report: json!({"schema_version": 1, "error_code": "policy_changed"}),
                playbook_run_id: None,
            };
        }
    };
    let params = match fixed_playbook_params(&state, &normalized) {
        Ok(params) => params,
        Err(_) => {
            return ExecResult {
                ok: false,
                report: json!({"schema_version": 1, "error_code": "invalid_params"}),
                playbook_run_id: None,
            };
        }
    };
    let username = format!("bot_routine:{}", bot.id);
    let started = match start_run_with_gate(
        &state,
        RunRequest {
            bot_id: Some(bot.id.clone()),
            pb: &playbook,
            params,
            dry: false,
            username: &username,
            ip: "bot_routine",
            trigger: "bot_routine",
            reauth: ReauthProof::NotRequired,
        },
        guard,
    ) {
        Ok(started) => started,
        Err(e) => {
            tracing::warn!(error = ?e, "例行任务无法启动剧本");
            return ExecResult {
                ok: false,
                report: json!({"schema_version": 1, "error_code": "task_failed"}),
                playbook_run_id: None,
            };
        }
    };
    let playbook_run_id = Some(started.record.id.clone());
    match await_done(&state, started).await {
        Ok(record) => ExecResult {
            ok: record.status == "ok",
            report: json!({"schema_version": 1, "playbook_status": record.status}),
            playbook_run_id,
        },
        Err(_) => ExecResult {
            ok: false,
            report: json!({"schema_version": 1, "error_code": "task_failed"}),
            playbook_run_id,
        },
    }
}

/// Executes a claimed receipt: optional pre-start revalidation, queued→running,
/// panic-isolated execution, then a conditional terminal write. The guard is
/// held from `queued` until the playbook run finishes.
pub async fn run_claimed(
    state: AppState,
    routine: BotRoutineRow,
    run: BotRoutineRunRow,
    guard: OwnedMutexGuard<()>,
) {
    // The receipt snapshots the configuration that was authorized at claim
    // time. A direct DB edit between claim and start must fail closed.
    match state.db.get_bot_routine_by_id(&run.routine_id) {
        Ok(Some(current)) if current.config_revision == run.config_revision => {}
        _ => {
            finish_skipped(&state, &run, "policy_changed");
            return;
        }
    }
    // Re-read the Bot and re-run the full gate immediately before the side
    // effect. For scheduled receipts this includes the policy snapshot
    // comparison, closing the "validated → claimed → policy tightened" window.
    // Manual receipts stay allowed after a policy change because the user is
    // present and explicitly clicking run.
    let bot = match state.db.get_bot_any(&run.bot_id) {
        Ok(Some(bot)) => bot,
        Ok(None) => {
            finish_skipped(&state, &run, "policy_changed");
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, run = %run.id, "读取 Bot 失败，跳过执行");
            finish_skipped(&state, &run, "policy_changed");
            return;
        }
    };
    if let Err(error) = check_bot_for_enable(&bot) {
        finish_skipped(&state, &run, error.scheduler_code());
        return;
    }
    let normalized = if run.execution_kind == "schedule" {
        validate_stored_with_policy(&state, &bot, &routine).await
    } else {
        // 手动执行不比较授权快照，但剧本策略仍是硬边界。
        match validate_stored(&state, &routine).await {
            Ok(normalized) => expected_playbook(&state, &normalized.task_type).map(|_| normalized),
            Err(error) => Err(error),
        }
    };
    let normalized = match normalized {
        Ok(normalized) => normalized,
        Err(error) => {
            finish_skipped(&state, &run, error.scheduler_code());
            return;
        }
    };
    let now = time::now_secs();
    let run = match state.db.start_bot_routine_run(&run.id, now) {
        Ok(Some(run)) => run,
        Ok(None) => {
            tracing::warn!(run = %run.id, "例行任务回执已不在 queued，放弃启动");
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, run = %run.id, "标记例行任务为 running 失败");
            return;
        }
    };
    audit(
        &state,
        None,
        "scheduler",
        "bot_routine_started",
        &audit_detail(&run, "running", None),
    );

    let bg_state = state.clone();
    let bg_bot = bot.clone();
    let joined = tokio::spawn(execute_inner(bg_state, bg_bot, normalized, guard)).await;
    let result = match joined {
        Ok(result) => result,
        Err(e) => {
            tracing::warn!(error = %e, run = %run.id, "例行任务执行任务异常退出");
            ExecResult {
                ok: false,
                report: json!({"schema_version": 1, "error_code": "task_failed"}),
                playbook_run_id: None,
            }
        }
    };
    let status = if result.ok { "ok" } else { "failed" };
    let error_code = if result.ok { None } else { Some("task_failed") };
    let report = serde_json::to_string(&result.report).unwrap_or_else(|_| "{}".into());
    let report = if report.len() > MAX_REPORT_BYTES {
        r#"{"schema_version":1,"truncated":true}"#.to_string()
    } else {
        report
    };
    match state.db.finish_bot_routine_run(
        &run.id,
        "running",
        status,
        error_code,
        &report,
        result.playbook_run_id.as_deref(),
        time::now_secs(),
    ) {
        Ok(RoutineFinishOutcome::Finished(done)) => {
            audit(
                &state,
                None,
                "scheduler",
                "bot_routine_finished",
                &audit_detail(&done, status, error_code),
            );
            // Execution is committed; delivery is independent and must never
            // change the receipt's execution result.
            spawn_run_notification(&state, &done);
        }
        Ok(RoutineFinishOutcome::Conflict) => {
            tracing::warn!(run = %run.id, "例行任务回执已被并发收尾，忽略本次结果");
        }
        Ok(RoutineFinishOutcome::NotFound) => {}
        Err(e) => tracing::warn!(error = %e, run = %run.id, "收尾例行任务回执失败"),
    }
}

fn skip_occurrence(
    state: &AppState,
    routine: &BotRoutineRow,
    scheduled_at: i64,
    next_run_at: Option<i64>,
    new_timezone: Option<&str>,
    code: &str,
    disable: bool,
) {
    let run_id = new_run_id();
    let now = time::now_secs();
    match state.db.skip_scheduled_bot_routine(
        &run_id,
        &routine.id,
        scheduled_at,
        next_run_at,
        routine.schedule_timezone.as_deref(),
        new_timezone,
        code,
        disable,
        now,
    ) {
        Ok(Some(run)) => {
            audit(
                state,
                None,
                "scheduler",
                "bot_routine_skipped",
                &audit_detail(&run, "skipped", Some(code)),
            );
            spawn_run_notification(state, &run);
        }
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, routine = %routine.id, "写跳过回执失败"),
    }
}

fn blocked_reason_for(error: &ConfigError) -> &'static str {
    match error.kind {
        ConfigErrorKind::Params | ConfigErrorKind::Schedule => "invalid_params",
        ConfigErrorKind::CapabilityDenied => "capability_denied",
        ConfigErrorKind::NotManaged | ConfigErrorKind::Policy => "policy_changed",
    }
}

struct RoutineHealth {
    effective: bool,
    blocked: Option<&'static str>,
    /// Canonical params on successful validation, `{}` otherwise. A row with
    /// unknown keys / secret-shaped values must not echo them back.
    params: Value,
}

/// `effective_enabled` / `blocked_reason` / canonical params for one
/// definition. Never mutates.
async fn routine_health(
    state: &AppState,
    bot: &BotProfileRow,
    routine: &BotRoutineRow,
) -> RoutineHealth {
    let stored: Value = serde_json::from_str::<Value>(&routine.params).unwrap_or(Value::Null);
    let validation = if stored.is_object() {
        validate_params(state, &routine.task_type, &stored).await
    } else {
        Err(ConfigError::new(
            ConfigErrorKind::Params,
            "例行任务参数不是 JSON 对象",
        ))
    };
    let params = match &validation {
        Ok(normalized) => serde_json::from_str::<Value>(&normalized.params_json)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        Err(_) => json!({}),
    };
    let invalid_params = validation.as_ref().err().map(blocked_reason_for);
    let normalized = validation.ok();

    if !routine.enabled {
        return RoutineHealth {
            effective: false,
            blocked: Some("disabled"),
            params,
        };
    }
    if !bot.can_execute_low_risk {
        return RoutineHealth {
            effective: false,
            blocked: Some("capability_denied"),
            params,
        };
    }
    if let Some(reason) = invalid_params {
        return RoutineHealth {
            effective: false,
            blocked: Some(reason),
            params,
        };
    }
    if parse_schedule(routine.schedule.as_deref()).is_err() || routine.next_run_at.is_none() {
        return RoutineHealth {
            effective: false,
            blocked: Some("invalid_schedule"),
            params,
        };
    }
    let normalized = normalized.expect("invalid_params 为 None 时必有合法参数");
    let fresh = match build_policy_snapshot(
        state,
        bot,
        &normalized,
        policy_revision(&routine.policy_snapshot_json),
    ) {
        Ok(fresh) => fresh,
        Err(_) => {
            return RoutineHealth {
                effective: false,
                blocked: Some("policy_changed"),
                params,
            };
        }
    };
    if !policy_equivalent(&routine.policy_snapshot_json, &fresh) {
        return RoutineHealth {
            effective: false,
            blocked: Some("policy_changed"),
            params,
        };
    }
    RoutineHealth {
        effective: true,
        blocked: None,
        params,
    }
}

pub async fn routine_view(
    state: &AppState,
    bot: &BotProfileRow,
    routine: &BotRoutineRow,
) -> ApiResult<Value> {
    let health = routine_health(state, bot, routine).await;
    let active = state.db.active_bot_routine_run(&routine.id)?.is_some();
    Ok(json!({
        "id": routine.id,
        "bot_id": routine.bot_id,
        "name": routine.name,
        "instruction": routine.instructions,
        "task_type": routine.task_type,
        "params": health.params,
        "schedule": routine.schedule,
        "enabled": routine.enabled,
        "effective_enabled": health.effective,
        "blocked_reason": health.blocked,
        "active": active,
        "next_run_at": routine.next_run_at,
        "last_run_at": routine.last_run_at,
        "last_status": routine.last_status,
        "config_revision": routine.config_revision,
        "schedule_timezone": routine.schedule_timezone,
        "created_at": routine.created_at,
        "updated_at": routine.updated_at,
    }))
}

/// `playbook_run_id` is only exposed while the run still exists and belongs to
/// this Bot; a pruned run degrades to null instead of a dangling id.
pub fn run_view(state: &AppState, bot_id: &str, run: &BotRoutineRunRow) -> Value {
    let report = serde_json::from_str::<Value>(&run.report_json).unwrap_or_else(|_| json!({}));
    let playbook_run_id =
        run.playbook_run_id
            .as_deref()
            .and_then(|id| match state.db.get_run(id) {
                Ok(Some(record)) if record.bot_id.as_deref() == Some(bot_id) => {
                    Some(id.to_string())
                }
                _ => None,
            });
    json!({
        "id": run.id,
        "routine_id": run.routine_id,
        "routine_name": run.routine_name,
        "bot_id": run.bot_id,
        "task_type": run.task_type,
        "scheduled_at": run.scheduled_at,
        "started_at": run.started_at,
        "finished_at": run.finished_at,
        "execution_status": run.execution_status,
        "execution_kind": run.execution_kind,
        "delivery_status": run.delivery_status,
        "delivery_error": run.delivery_error,
        "delivery_attempted_at": run.delivery_attempted_at,
        "config_revision": run.config_revision,
        "policy_revision": run.policy_revision,
        "error_code": run.error_code,
        "report": report,
        "playbook_run_id": playbook_run_id,
        "created_at": run.created_at,
        "updated_at": run.updated_at,
    })
}

pub fn encode_cursor(run: &BotRoutineRunRow) -> String {
    hex::encode(format!("{}|{}", run.scheduled_at, run.id))
}

pub fn decode_cursor(raw: &str) -> Option<(i64, String)> {
    let bytes = hex::decode(raw.trim()).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (scheduled, id) = text.split_once('|')?;
    let scheduled_at: i64 = scheduled.parse().ok()?;
    if id.is_empty() || id.len() > 128 {
        return None;
    }
    Some((scheduled_at, id.to_string()))
}

/// One due definition. Order: cron/timezone/late checks, then the full policy
/// gate, then the atomic claim, then the shared run gate. Failures never queue
/// and never retry; each occurrence yields at most one receipt.
pub async fn tick_due(state: &AppState, routine: &BotRoutineRow) {
    tick_due_with_clock(state, routine, time::now_secs).await;
}

/// Production wrapper above injects `time::now_secs`. The clock is re-read at
/// entry and again immediately before claim so a slow preceding routine (or a
/// slow target check) cannot make lateness/next-time decisions with a stale
/// timestamp. Tests inject a staged clock.
async fn tick_due_with_clock<F: Fn() -> i64>(state: &AppState, routine: &BotRoutineRow, now_fn: F) {
    let Some(scheduled_at) = routine.next_run_at else {
        return;
    };
    let spec = match CronSpec::parse(routine.schedule.as_deref().unwrap_or("")) {
        Ok(spec) => spec,
        Err(e) => {
            tracing::warn!(routine = %routine.id, error = %e, "例行任务 cron 无效，已停用");
            skip_occurrence(
                state,
                routine,
                scheduled_at,
                None,
                None,
                "invalid_config",
                true,
            );
            return;
        }
    };
    let now = now_fn();
    let Some(next) = spec.next_after(now) else {
        tracing::warn!(routine = %routine.id, "例行任务 cron 没有未来触发点，已停用");
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            None,
            None,
            "invalid_config",
            true,
        );
        return;
    };
    let timezone = zaobot_core::host::current_timezone();
    if routine.schedule_timezone.as_deref() != Some(timezone.as_str()) {
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            Some(next),
            Some(&timezone),
            "timezone_changed",
            false,
        );
        return;
    }
    if now.saturating_sub(scheduled_at) > GRACE_SECS {
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            Some(next),
            None,
            "late",
            false,
        );
        return;
    }
    let bot = match state.db.get_bot_any(&routine.bot_id) {
        Ok(Some(bot)) => bot,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!(error = %e, routine = %routine.id, "读取 Bot 失败，跳过本轮");
            return;
        }
    };
    if let Err(error) = check_bot_for_enable(&bot) {
        let skip_now = now_fn();
        let next = spec.next_after(skip_now);
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            next,
            None,
            error.scheduler_code(),
            next.is_none(),
        );
        return;
    }
    let normalized = match validate_stored_with_policy(state, &bot, routine).await {
        Ok(normalized) => normalized,
        Err(error) => {
            let skip_now = now_fn();
            let next = spec.next_after(skip_now);
            skip_occurrence(
                state,
                routine,
                scheduled_at,
                next,
                None,
                error.scheduler_code(),
                error.disables_routine() || next.is_none(),
            );
            return;
        }
    };
    // 校验可能耗时（站点扫描、剧本定义加载）：claim 前重新取时钟、时区与
    // 下一次触发点，迟到判断也重新做一遍。
    let claim_now = now_fn();
    let Some(claim_next) = spec.next_after(claim_now) else {
        tracing::warn!(routine = %routine.id, "例行任务 cron 没有未来触发点，已停用");
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            None,
            None,
            "invalid_config",
            true,
        );
        return;
    };
    let claim_timezone = zaobot_core::host::current_timezone();
    if routine.schedule_timezone.as_deref() != Some(claim_timezone.as_str()) {
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            Some(claim_next),
            Some(&claim_timezone),
            "timezone_changed",
            false,
        );
        return;
    }
    if claim_now.saturating_sub(scheduled_at) > GRACE_SECS {
        skip_occurrence(
            state,
            routine,
            scheduled_at,
            Some(claim_next),
            None,
            "late",
            false,
        );
        return;
    }
    let run_id = new_run_id();
    let outcome = state.db.claim_scheduled_bot_routine(
        &run_id,
        &routine.id,
        scheduled_at,
        claim_next,
        routine.config_revision,
        routine.schedule_timezone.as_deref(),
        claim_now,
    );
    let run = match outcome {
        Ok(RoutineClaimOutcome::Claimed(run)) => *run,
        Ok(RoutineClaimOutcome::Stale) | Ok(RoutineClaimOutcome::Duplicate) => return,
        Ok(RoutineClaimOutcome::Active) => {
            skip_occurrence(
                state,
                routine,
                scheduled_at,
                Some(claim_next),
                None,
                "overlap",
                false,
            );
            return;
        }

        Ok(RoutineClaimOutcome::CapabilityDenied) => {
            skip_occurrence(
                state,
                routine,
                scheduled_at,
                Some(claim_next),
                None,
                "capability_denied",
                false,
            );
            return;
        }
        Err(e) => {
            tracing::warn!(error = %e, routine = %routine.id, "抢占例行任务失败");
            return;
        }
    };
    audit(
        state,
        None,
        "scheduler",
        "bot_routine_claimed",
        &audit_detail(&run, "queued", None),
    );
    let guard = match state.run_gate.clone().try_lock_owned() {
        Ok(guard) => guard,
        Err(_) => {
            finish_skipped(state, &run, "gate_busy");
            return;
        }
    };
    run_claimed(state.clone(), routine.clone(), run, guard).await;
    // The normalized value is only used to prove validation ran before claim.
    let _ = normalized;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zaobot_core::config::test_config;
    use zaobot_tools::MockRunner;

    fn state(tag: &str) -> AppState {
        let cfg = test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new()))
    }

    fn bot_low_risk(state: &AppState) -> BotProfileRow {
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        state
            .db
            .update_bot(
                1,
                &bot.id,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                None,
                None,
                None,
                None,
            )
            .unwrap()
            .unwrap()
    }

    async fn host_routine(
        state: &AppState,
        bot: &BotProfileRow,
        name: &str,
        sections: Option<Value>,
        next_run_at: i64,
    ) -> BotRoutineRow {
        let params = match sections {
            Some(sections) => json!({ "sections": sections }),
            None => json!({}),
        };
        let normalized = validate_params(state, "host_inspect", &params)
            .await
            .unwrap();
        let snapshot = build_policy_snapshot(state, bot, &normalized, 1).unwrap();
        state
            .db
            .create_bot_routine(
                1,
                &bot.id,
                name,
                "",
                "host_inspect",
                &normalized.params_json,
                Some("0 9 * * *"),
                true,
                Some(next_run_at),
                Some(&zaobot_core::host::current_timezone()),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn host_inspect_params_whitelist_and_canonicalization() {
        let st = state("routine-params-host");
        let err = validate_params(
            &st,
            "host_inspect",
            &json!({"sections": ["host", "command"]}),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ConfigErrorKind::Params);
        let err = validate_params(&st, "host_inspect", &json!({"host": "x"}))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ConfigErrorKind::Params);
        let err = validate_params(&st, "host_inspect", &json!({"sections": "host"}))
            .await
            .unwrap_err();
        assert_eq!(err.kind, ConfigErrorKind::Params);
        let normalized = validate_params(
            &st,
            "host_inspect",
            &json!({"sections": ["host", "disks", "host"]}),
        )
        .await
        .unwrap();
        assert_eq!(normalized.sections, vec!["host", "disks"]);
        assert_eq!(normalized.params_json, r#"{"sections":["host","disks"]}"#);
        let all = validate_params(&st, "host_inspect", &json!({}))
            .await
            .unwrap();
        assert!(all.sections.is_empty());
        assert_eq!(all.params_json, "{}");
    }

    #[tokio::test]
    async fn site_backup_only_accepts_zaobot_managed_domain() {
        let st = state("routine-params-site");
        let available = st.cfg.data_dir.join("nginx/sites-available");
        std::fs::create_dir_all(&available).unwrap();
        std::fs::write(
            available.join("zaobot.example.com.conf"),
            "# 由 ZaoBot 生成\n# zaobot-meta: {\"v\":1,\"kind\":\"html\",\"domain\":\"zaobot.example.com\",\"root\":\"/var/www/zaobot\"}\nserver {\n    listen 80;\n    server_name zaobot.example.com;\n    root /var/www/zaobot;\n}\n",
        )
        .unwrap();
        std::fs::write(
            available.join("hand.example.com.conf"),
            "server_name hand.example.com;\nroot /var/www/hand;\n",
        )
        .unwrap();
        let ok = validate_params(&st, "site_backup", &json!({"site": "ZaoBot.Example.com"}))
            .await
            .unwrap();
        assert_eq!(ok.site.as_deref(), Some("zaobot.example.com"));
        assert_eq!(ok.params_json, r#"{"site":"zaobot.example.com"}"#);
        for params in [
            json!({"site": "zaobot.example.com", "site_root": "/tmp"}),
            json!({"site": "zaobot.example.com", "backup_dir": "/tmp"}),
            json!({"site": "hand.example.com"}),
            json!({"site": "missing.example.com"}),
            json!({"site": "../etc"}),
            json!({"site": 42}),
        ] {
            let err = validate_params(&st, "site_backup", &params)
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err.kind,
                    ConfigErrorKind::Params | ConfigErrorKind::NotManaged
                ),
                "{params}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn db_dump_params_are_mapped_and_dump_file_is_generated() {
        let st = state("routine-params-db");
        let ok = validate_params(&st, "db_dump", &json!({"database": "shop"}))
            .await
            .unwrap();
        assert_eq!(ok.connection.as_deref(), Some("local"));
        assert_eq!(ok.engine.as_deref(), Some("mysql"));
        assert_eq!(
            ok.params_json,
            r#"{"connection":"local","database":"shop"}"#
        );
        for params in [
            json!({"database": "shop", "dump_file": "x.sql"}),
            json!({"database": "shop", "host": "127.0.0.1"}),
            json!({"database": "shop", "password": "secret"}),
            json!({"database": "shop", "connection": "app:web"}),
            json!({"database": "bad-db"}),
            json!({}),
        ] {
            let err = validate_params(&st, "db_dump", &params).await.unwrap_err();
            assert!(
                matches!(
                    err.kind,
                    ConfigErrorKind::Params | ConfigErrorKind::NotManaged
                ),
                "{params}: {err:?}"
            );
        }
        let err = validate_params(
            &st,
            "db_dump",
            &json!({"database": "shop", "connection": "missing"}),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, ConfigErrorKind::NotManaged);

        let mysql = generate_dump_file("shop", "mysql").unwrap();
        assert!(mysql.starts_with("shop-"));
        assert!(mysql.ends_with(".sql"));
        assert!(mysql.len() <= 255);
        assert!(!mysql.contains('/'));
        assert!(
            mysql
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        );
        let postgres = generate_dump_file("shop", "postgres").unwrap();
        assert!(postgres.ends_with(".dump"));
    }

    #[tokio::test]
    async fn policy_snapshot_changes_on_bot_or_playbook_drift() {
        let st = state("routine-policy");
        let bot = bot_low_risk(&st);
        let normalized = validate_params(&st, "host_inspect", &json!({}))
            .await
            .unwrap();
        let snapshot = build_policy_snapshot(&st, &bot, &normalized, 4).unwrap();
        assert_eq!(snapshot["revision"], 4);
        assert!(policy_equivalent(&snapshot.to_string(), &snapshot));
        assert!(!policy_equivalent("{}", &snapshot), "空快照不是合法授权");

        let mut tighter = bot.clone();
        tighter.max_steps = Some(1);
        let fresh = build_policy_snapshot(&st, &tighter, &normalized, 4).unwrap();
        assert!(
            !policy_equivalent(&snapshot.to_string(), &fresh),
            "Bot 上限变化必须触发 policy_changed"
        );
        let site = validate_params(&st, "site_backup", &json!({"site": "missing.example.com"}))
            .await
            .unwrap_err();
        assert_eq!(site.kind, ConfigErrorKind::NotManaged);
    }

    #[test]
    fn trim_report_caps_serialized_bytes_and_marks_partial() {
        let mut items = Vec::new();
        for index in 0..300 {
            items.push(json!({
                "id": format!("finding-{index}"),
                "severity": "high",
                "title": "x".repeat(TITLE_MAX),
            }));
        }
        let mut report = json!({
            "schema_version": 1,
            "sampled_at": 1,
            "partial": false,
            "notes": [],
            "sections": {
                "security": {"available": true, "items": items, "truncated": false},
                "disks": {"available": true, "items": [], "truncated": false},
                "failed_services": {"available": true, "units": [], "truncated": false},
            },
        });
        assert!(serde_json::to_vec(&report).unwrap().len() > MAX_REPORT_BYTES);
        trim_report(&mut report);
        assert!(serde_json::to_vec(&report).unwrap().len() <= MAX_REPORT_BYTES);
        assert_eq!(
            report["sections"]["security"]["truncated"], true,
            "数组截断必须在服务端标记"
        );
    }

    #[tokio::test]
    async fn host_inspect_report_is_shaped_and_bounded() {
        let st = state("routine-inspect");
        let (report, all_failed) = collect_host_inspect(&st, &[]).await;
        assert!(!all_failed, "host snapshot 至少让一个 section 可用");
        assert!(serde_json::to_vec(&report).unwrap().len() <= MAX_REPORT_BYTES);
        let sections = report["sections"].as_object().unwrap();
        for name in HOST_SECTIONS {
            assert!(sections.contains_key(*name), "缺少分区 {name}");
        }
        let security = &sections["security"];
        let title = security["items"][0]["title"].as_str().unwrap_or("");
        assert!(title.chars().count() <= TITLE_MAX);
        if let Some(items) = security["items"].as_array() {
            for item in items {
                assert!(item.get("evidence").is_none(), "报告不能含 evidence");
                assert!(item.get("detail").is_none(), "报告不能含 detail");
                assert!(item.get("advice").is_none(), "报告不能含 advice");
            }
        }
        assert!(security["scanned_at"].as_i64().unwrap() > 0);
    }

    #[tokio::test]
    async fn tick_due_late_boundary_is_600_seconds() {
        for (late, expected_status) in [(599, "ok"), (600, "ok"), (601, "skipped")] {
            let st = state(&format!("routine-late-{late}"));
            let bot = bot_low_risk(&st);
            let now = time::now_secs();
            let routine = host_routine(&st, &bot, "late", Some(json!(["host"])), now - late).await;
            tick_due(&st, &routine).await;
            let runs = st
                .db
                .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
                .unwrap();
            assert_eq!(runs.len(), 1, "late={late}");
            assert_eq!(runs[0].execution_status, expected_status, "late={late}");
            if late == 601 {
                assert_eq!(runs[0].error_code.as_deref(), Some("late"));
                assert!(runs[0].started_at.is_none());
                let after = st.db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
                assert!(after.next_run_at.unwrap() > now);
            } else {
                assert!(runs[0].started_at.is_some(), "599 秒仍可执行");
                assert!(runs[0].finished_at.is_some());
            }
            // 不补跑：下一轮 tick 不能再次执行同一 occurrence。
            let count_before = runs.len();
            tick_due(&st, &routine).await;
            assert_eq!(
                st.db
                    .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
                    .unwrap()
                    .len(),
                count_before,
                "重复 tick 不得重复执行"
            );
        }
    }

    #[tokio::test]
    async fn tick_due_overlap_and_gate_busy_are_skipped() {
        let st = state("routine-overlap");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "overlap", Some(json!(["host"])), now - 1).await;
        // 先制造一个 active 回执（手动抢占），tick 必须跳过而不是排队。
        let claimed = st
            .db
            .claim_manual_bot_routine("brr_manual_active", &routine.id, now, now)
            .unwrap();
        assert!(matches!(
            claimed,
            zaobot_core::db::ManualRoutineClaimOutcome::Claimed(_)
        ));
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert!(
            runs.iter().any(|run| run.execution_status == "skipped"
                && run.error_code.as_deref() == Some("overlap")),
            "{runs:?}"
        );
        assert!(
            runs.iter()
                .filter(|run| run.execution_status == "ok")
                .count()
                == 0,
            "overlap 不执行"
        );

        // 没有 active 回执但全局 run_gate 被占用：claim 后立刻终态 skipped。
        let st = state("routine-gate-busy");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "gate", Some(json!(["host"])), now - 1).await;
        let hold = st.run_gate.clone().lock_owned().await;
        tick_due(&st, &routine).await;
        drop(hold);
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].execution_status, "skipped");
        assert_eq!(runs[0].error_code.as_deref(), Some("gate_busy"));
        assert!(runs[0].started_at.is_none());
    }

    #[tokio::test]
    async fn tick_due_timezone_change_recalculates_next() {
        let st = state("routine-timezone");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let normalized = validate_params(&st, "host_inspect", &json!({}))
            .await
            .unwrap();
        let snapshot = build_policy_snapshot(&st, &bot, &normalized, 1).unwrap();
        let routine = st
            .db
            .create_bot_routine(
                1,
                &bot.id,
                "tz",
                "",
                "host_inspect",
                &normalized.params_json,
                Some("0 9 * * *"),
                true,
                Some(now - 1),
                Some("Mars/Olympus"),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap();
        tick_due(&st, &routine).await;
        let after = st.db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert_eq!(
            after.schedule_timezone.as_deref(),
            Some(zaobot_core::host::current_timezone().as_str())
        );
        assert!(after.next_run_at.unwrap() > now, "时区变化必须重算未来时间");
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs[0].execution_status, "skipped");
        assert_eq!(runs[0].error_code.as_deref(), Some("timezone_changed"));
    }

    #[tokio::test]
    async fn tick_due_policy_drift_and_invalid_params_fail_closed() {
        let st = state("routine-policy-drift");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "policy", Some(json!(["host"])), now - 1).await;
        // 收紧 Bot 上限：tick 必须 skipped + policy_changed，且不执行。
        st.db
            .update_bot(
                1,
                &bot.id,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Some(1)),
                None,
                None,
            )
            .unwrap();
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs[0].execution_status, "skipped");
        assert_eq!(runs[0].error_code.as_deref(), Some("policy_changed"));
        assert!(runs[0].started_at.is_none());
        let after = st.db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert!(after.enabled, "策略变化只记录 skipped，不自动刷新授权");

        // 历史篡改参数（未知键）在 tick 侧拒绝并停用。
        let st = state("routine-invalid-params");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let normalized = validate_params(&st, "host_inspect", &json!({}))
            .await
            .unwrap();
        let snapshot = build_policy_snapshot(&st, &bot, &normalized, 1).unwrap();
        let routine = st
            .db
            .create_bot_routine(
                1,
                &bot.id,
                "tampered",
                "",
                "host_inspect",
                r#"{"command":"id"}"#,
                Some("0 9 * * *"),
                true,
                Some(now - 1),
                Some(&zaobot_core::host::current_timezone()),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap();
        tick_due(&st, &routine).await;
        let after = st.db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert!(!after.enabled, "执行侧参数篡改必须停用");
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs[0].error_code.as_deref(), Some("invalid_params"));
    }

    // ---- 备份/导出执行：复用 start_run_with_gate，必须关联 playbook run ----

    use async_trait::async_trait;
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::error::ToolResult;
    use zaobot_tools::{CmdOutput, CommandRunner};

    struct BackupRunner;

    #[async_trait]
    impl CommandRunner for BackupRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: std::time::Duration,
        ) -> ToolResult<CmdOutput> {
            // 动作只检查产物存在与大小，内容无关紧要。
            let target = match program {
                "tar" => args
                    .iter()
                    .position(|arg| arg == "-czf")
                    .and_then(|pos| args.get(pos + 1))
                    .cloned(),
                "mysqldump" => args
                    .iter()
                    .position(|arg| arg == "-r")
                    .and_then(|pos| args.get(pos + 1))
                    .cloned(),
                _ => None,
            };
            if let Some(target) = target {
                std::fs::write(target, b"fake backup\n").expect("测试执行器必须能写产物");
            }
            Ok(CmdOutput::ok(""))
        }
    }

    fn backup_state(tag: &str) -> AppState {
        let cfg = test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let runner: Arc<dyn CommandRunner> = Arc::new(BackupRunner);
        let st = AppState::for_test(cfg, db).with_runner(runner.clone());
        let engine = Arc::new(Engine::new(runner));
        engine.set_ownership(Ownership::permissive().adopting(vec!["nginx".to_string()]));
        engine.set_zaobot_value("data_dir", st.cfg.data_dir.to_string_lossy().to_string());
        engine.set_zaobot_value(
            "db_backup_dir",
            st.cfg
                .data_dir
                .join("backups/db")
                .to_string_lossy()
                .to_string(),
        );
        let mut st = st;
        st.engine = engine;
        st
    }

    async fn backup_routine(
        st: &AppState,
        bot: &BotProfileRow,
        task_type: &str,
        params: Value,
        now: i64,
    ) -> BotRoutineRow {
        let normalized = validate_params(st, task_type, &params).await.unwrap();
        let snapshot = build_policy_snapshot(st, bot, &normalized, 1).unwrap();
        st.db
            .create_bot_routine(
                1,
                &bot.id,
                "backup",
                "",
                task_type,
                &normalized.params_json,
                Some("0 9 * * *"),
                true,
                Some(now - 1),
                Some(&zaobot_core::host::current_timezone()),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn tick_due_site_backup_links_a_playbook_run() {
        let st = backup_state("routine-site-exec");
        let bot = bot_low_risk(&st);
        let available = st.cfg.data_dir.join("nginx/sites-available");
        std::fs::create_dir_all(&available).unwrap();
        std::fs::write(
            available.join("zaobot.example.com.conf"),
            "# 由 ZaoBot 生成\n# zaobot-meta: {\"v\":1,\"kind\":\"html\",\"domain\":\"zaobot.example.com\",\"root\":\"/var/www/zaobot\"}\nserver {\n    listen 80;\n    server_name zaobot.example.com;\n    root /var/www/zaobot;\n}\n",
        )
        .unwrap();
        let now = time::now_secs();
        let routine = backup_routine(
            &st,
            &bot,
            "site_backup",
            json!({"site": "zaobot.example.com"}),
            now,
        )
        .await;
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs.len(), 1);
        let playbook_report = runs[0]
            .playbook_run_id
            .as_deref()
            .and_then(|id| st.db.get_run(id).ok().flatten())
            .map(|run| run.report)
            .unwrap_or_default();
        assert_eq!(
            runs[0].execution_status, "ok",
            "report={} error={:?} playbook={playbook_report}",
            runs[0].report_json, runs[0].error_code
        );
        let playbook_run_id = runs[0].playbook_run_id.clone().expect("必须关联剧本运行");
        let playbook_run = st.db.get_run(&playbook_run_id).unwrap().unwrap();
        assert_eq!(playbook_run.bot_id.as_deref(), Some(bot.id.as_str()));
        assert_eq!(playbook_run.trigger, "bot_routine");
        assert_eq!(runs[0].delivery_status, "not_requested");
        let after = st.db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert_eq!(after.last_status.as_deref(), Some("ok"));
    }

    #[tokio::test]
    async fn tick_due_db_dump_generates_filename_and_links_a_playbook_run() {
        let st = backup_state("routine-db-exec");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = backup_routine(&st, &bot, "db_dump", json!({"database": "shop"}), now).await;
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(
            runs[0].execution_status, "ok",
            "report={} error={:?}",
            runs[0].report_json, runs[0].error_code
        );
        let playbook_run_id = runs[0].playbook_run_id.clone().expect("必须关联剧本运行");
        let playbook_run = st.db.get_run(&playbook_run_id).unwrap().unwrap();
        let params: serde_json::Value = serde_json::from_str(&playbook_run.params).unwrap();
        let file = params["dump_file"].as_str().unwrap();
        assert!(file.starts_with("shop-"), "{file}");
        assert!(file.ends_with(".sql"), "{file}");
        assert!(!file.contains('/') && !file.contains('\\'), "{file}");
    }

    /// 校验 → claim → 执行之间策略收紧：run_claimed 在副作用前必须重新比较
    /// policy_snapshot，并落 skipped + policy_changed，而不是按新策略执行。
    #[tokio::test]
    async fn run_claimed_rechecks_policy_before_side_effects() {
        let st = state("routine-policy-race");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "race", Some(json!(["host"])), now - 1).await;
        let claimed = st
            .db
            .claim_scheduled_bot_routine(
                "brr_policy_race",
                &routine.id,
                now - 1,
                now + 60,
                routine.config_revision,
                Some(&zaobot_core::host::current_timezone()),
                now,
            )
            .unwrap();
        assert!(matches!(
            claimed,
            zaobot_core::db::RoutineClaimOutcome::Claimed(_)
        ));
        // claim 之后收紧 Bot 上限：快照与当前策略不再一致。
        st.db
            .update_bot(
                1,
                &bot.id,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Some(1)),
                None,
                None,
            )
            .unwrap();
        let run = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        let guard = st.run_gate.clone().lock_owned().await;
        run_claimed(st.clone(), routine.clone(), run, guard).await;
        let done = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        assert_eq!(done.execution_status, "skipped");
        assert_eq!(done.error_code.as_deref(), Some("policy_changed"));
        assert!(done.started_at.is_none(), "不得在策略变化后开始副作用");
        assert!(done.playbook_run_id.is_none());
    }

    // ---- 独立审查修复项 ----

    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
    use zaobot_core::db::DbConnectionRow;
    use zaobot_core::model::DiskInfo;

    fn clock_from(cell: Arc<AtomicI64>) -> impl Fn() -> i64 {
        move || cell.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn tick_due_re_reads_clock_for_each_routine_after_a_slow_predecessor() {
        let st = state("routine-stale-clock");
        let bot = bot_low_risk(&st);
        let base = time::now_secs();
        let first = host_routine(&st, &bot, "first", Some(json!(["host"])), base - 1).await;
        let second = host_routine(&st, &bot, "second", Some(json!(["host"])), base - 1).await;
        let clock = Arc::new(AtomicI64::new(base));
        tick_due_with_clock(&st, &first, clock_from(clock.clone())).await;
        // 模拟前一个 routine 执行耗时超过 10 分钟：第二个 routine 必须用
        // tick_due 入口重新取的时钟判定为迟到，而不是沿用 tick 开头的旧 now。
        clock.store(base + 601, Ordering::SeqCst);
        tick_due_with_clock(&st, &second, clock_from(clock.clone())).await;
        let first_runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &first.id, 10, None)
            .unwrap();
        assert_eq!(first_runs[0].execution_status, "ok");
        let second_runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &second.id, 10, None)
            .unwrap();
        assert_eq!(second_runs[0].execution_status, "skipped");
        assert_eq!(second_runs[0].error_code.as_deref(), Some("late"));
    }

    #[tokio::test]
    async fn tick_due_rechecks_lateness_immediately_before_claim() {
        let st = state("routine-claim-clock");
        let bot = bot_low_risk(&st);
        let base = time::now_secs();
        let routine = host_routine(&st, &bot, "claim-clock", Some(json!(["host"])), base - 1).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let clock_calls = calls.clone();
        let clock = move || {
            if clock_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                base
            } else {
                base + 700
            }
        };
        tick_due_with_clock(&st, &routine, clock).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].execution_status, "skipped");
        assert_eq!(runs[0].error_code.as_deref(), Some("late"));
        assert!(runs[0].started_at.is_none());
        assert!(calls.load(Ordering::SeqCst) >= 2, "claim 前必须重新取时钟");
    }

    #[tokio::test]
    async fn db_dump_policy_catches_connection_rebinding_but_not_password_rotation() {
        let st = state("routine-conn-rebind");
        let bot = bot_low_risk(&st);
        let connection = DbConnectionRow {
            id: "dbc_rebind".into(),
            engine: "mysql".into(),
            name: "app".into(),
            socket: None,
            host: "127.0.0.1".into(),
            port: 3306,
            username: "root".into(),
            password_enc: Some("aa".into()),
            created_at: 1,
            origin: "manual".into(),
            app_instance: None,
        };
        st.db.upsert_db_connection(&connection).unwrap();
        let normalized = validate_params(
            &st,
            "db_dump",
            &json!({"connection": "dbc_rebind", "database": "shop"}),
        )
        .await
        .unwrap();
        let snapshot = build_policy_snapshot(&st, &bot, &normalized, 1).unwrap();
        assert!(policy_equivalent(&snapshot.to_string(), &snapshot));

        // 口令轮换：快照不含 password，仍等价。
        let mut rotated = connection.clone();
        rotated.password_enc = Some("bb".into());
        st.db.upsert_db_connection(&rotated).unwrap();
        // tick 会重新读取连接记录；这里同样重新校验后再比较快照。
        let rotated_norm = validate_params(
            &st,
            "db_dump",
            &json!({"connection": "dbc_rebind", "database": "shop"}),
        )
        .await
        .unwrap();
        let fresh = build_policy_snapshot(&st, &bot, &rotated_norm, 1).unwrap();
        assert!(
            policy_equivalent(&snapshot.to_string(), &fresh),
            "口令轮换不应让 routine 失效"
        );

        // 同 id/engine 改 host：必须 policy_changed。
        let mut rebound = connection.clone();
        rebound.host = "10.0.0.5".into();
        st.db.upsert_db_connection(&rebound).unwrap();
        let rebound_norm = validate_params(
            &st,
            "db_dump",
            &json!({"connection": "dbc_rebind", "database": "shop"}),
        )
        .await
        .unwrap();
        let fresh = build_policy_snapshot(&st, &bot, &rebound_norm, 1).unwrap();
        assert!(
            !policy_equivalent(&snapshot.to_string(), &fresh),
            "同 id 同 engine 的 host 换绑必须检测到"
        );

        let now = time::now_secs();
        let routine = st
            .db
            .create_bot_routine(
                1,
                &bot.id,
                "rebound",
                "",
                "db_dump",
                &normalized.params_json,
                Some("0 9 * * *"),
                true,
                Some(now - 1),
                Some(&zaobot_core::host::current_timezone()),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap();
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert_eq!(runs[0].execution_status, "skipped");
        assert_eq!(runs[0].error_code.as_deref(), Some("policy_changed"));
        assert!(runs[0].started_at.is_none());
    }

    #[tokio::test]
    async fn routine_view_hides_bad_params_and_returns_canonical_ones() {
        let st = state("routine-view-params");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        for params in [
            r#"{"sections":["host"],"command":"rm -rf /"}"#,
            r#"{"sections":["host"],"secret":"zb_canary123"}"#,
            r#"{"sections":["host"],"token":"sk-canary"}"#,
        ] {
            let routine = st
                .db
                .create_bot_routine(
                    1,
                    &bot.id,
                    "bad-params",
                    "",
                    "host_inspect",
                    params,
                    Some("0 9 * * *"),
                    true,
                    Some(now - 1),
                    Some(&zaobot_core::host::current_timezone()),
                    r#"{"revision":1}"#,
                )
                .unwrap()
                .unwrap();
            let view = routine_view(&st, &bot, &routine).await.unwrap();
            assert_eq!(view["params"], json!({}), "param={params}");
            assert_eq!(view["blocked_reason"], "invalid_params", "param={params}");
            assert_eq!(view["effective_enabled"], false);
        }

        let normalized =
            validate_params(&st, "host_inspect", &json!({"sections": ["disks", "host"]}))
                .await
                .unwrap();
        let snapshot = build_policy_snapshot(&st, &bot, &normalized, 1).unwrap();
        let routine = st
            .db
            .create_bot_routine(
                1,
                &bot.id,
                "canonical",
                "",
                "host_inspect",
                "{ \"sections\" : [ \"disks\", \"host\" ] }",
                Some("0 9 * * *"),
                true,
                Some(now + 60),
                Some(&zaobot_core::host::current_timezone()),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap();
        let view = routine_view(&st, &bot, &routine).await.unwrap();
        assert_eq!(view["params"], json!({"sections": ["disks", "host"]}));
        assert_eq!(view["effective_enabled"], true);
    }

    #[test]
    fn degraded_disks_are_unavailable_not_an_empty_list() {
        let degraded = disks_section(&[], true);
        assert_eq!(degraded["available"], false);
        assert!(degraded["items"].is_null());
        let normal = disks_section(
            &[DiskInfo {
                name: "sda1".into(),
                mount: "/".into(),
                fs: "ext4".into(),
                total: 100,
                available: 25,
            }],
            false,
        );
        assert_eq!(normal["available"], true);
        assert_eq!(normal["items"][0]["used_percent"], 75.0);
    }

    #[tokio::test]
    async fn manual_run_uses_current_policy_without_snapshot_comparison() {
        // 设计说明（审查第 8 项）：手动执行是用户在场点击，允许在启用快照
        // 过期后仍按“当前策略”执行；它仍校验 Bot 能力、目标归属与剧本安全。
        let st = state("routine-manual-current-policy");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine =
            host_routine(&st, &bot, "manual-policy", Some(json!(["host"])), now - 1).await;
        let claimed = st
            .db
            .claim_manual_bot_routine("brr_manual_policy", &routine.id, now, now)
            .unwrap();
        assert!(matches!(
            claimed,
            zaobot_core::db::ManualRoutineClaimOutcome::Claimed(_)
        ));
        let view = routine_view(&st, &bot, &routine).await.unwrap();
        assert_eq!(view["active"], true, "queued manual 回执必须显示 active");
        // claim 之后收紧上限：scheduled 会 policy_changed，manual 仍按当前策略执行。
        st.db
            .update_bot(
                1,
                &bot.id,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(Some(1)),
                None,
                None,
            )
            .unwrap();
        let run = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        let guard = st.run_gate.clone().lock_owned().await;
        run_claimed(st.clone(), routine.clone(), run, guard).await;
        let done = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        assert_eq!(done.execution_status, "ok", "manual 不比较启用快照");
        assert_eq!(done.execution_kind, "manual");
    }

    #[tokio::test]
    async fn tick_due_overlap_keeps_active_true_and_audit_has_opaque_ids() {
        let st = state("routine-overlap-active-view");
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "overlap-view", Some(json!(["host"])), now - 1).await;
        st.db
            .claim_manual_bot_routine("brr_overlap_hold", &routine.id, now, now)
            .unwrap();
        let view = routine_view(&st, &bot, &routine).await.unwrap();
        assert_eq!(view["active"], true);
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        assert!(
            runs.iter().any(|run| run.execution_status == "skipped"
                && run.error_code.as_deref() == Some("overlap"))
        );
        let view = routine_view(&st, &bot, &routine).await.unwrap();
        assert_eq!(view["active"], true, "跳过后原 active manual 回执仍然存在");
        let audit = st.db.recent_audit(50).unwrap();
        let skip = audit
            .iter()
            .find(|entry| {
                entry.action == "bot_routine_skipped"
                    && entry.detail.as_deref().unwrap_or("").contains("overlap")
            })
            .expect("overlap 跳过必须写审计");
        let detail = skip.detail.as_deref().unwrap_or("");
        assert!(detail.contains("run=brr_"), "{detail}");
        assert!(detail.contains("playbook_run=-"), "{detail}");
        assert!(!detail.contains('{') && !detail.contains('/'), "{detail}");
    }

    #[tokio::test]
    async fn finished_backup_audit_carries_playbook_run_id() {
        let st = backup_state("routine-backup-audit-run");
        let bot = bot_low_risk(&st);
        let available = st.cfg.data_dir.join("nginx/sites-available");
        std::fs::create_dir_all(&available).unwrap();
        std::fs::write(
            available.join("zaobot.example.com.conf"),
            "# 由 ZaoBot 生成\n# zaobot-meta: {\"v\":1,\"kind\":\"html\",\"domain\":\"zaobot.example.com\",\"root\":\"/var/www/zaobot\"}\nserver {\n    listen 80;\n    server_name zaobot.example.com;\n}\n",
        )
        .unwrap();
        let now = time::now_secs();
        let routine = backup_routine(
            &st,
            &bot,
            "site_backup",
            json!({"site": "zaobot.example.com"}),
            now,
        )
        .await;
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let playbook_run_id = runs[0].playbook_run_id.clone().unwrap();
        let audit = st.db.recent_audit(50).unwrap();
        let finished = audit
            .iter()
            .find(|entry| entry.action == "bot_routine_finished")
            .expect("完成必须写审计");
        let detail = finished.detail.as_deref().unwrap_or("");
        assert!(detail.contains(&format!("run={}", runs[0].id)), "{detail}");
        assert!(
            detail.contains(&format!("playbook_run={playbook_run_id}")),
            "{detail}"
        );
        assert!(!detail.contains('{') && !detail.contains('/'), "{detail}");
    }

    // ---------------- ZAO-NOTIFY-01：通知投递 ----------------

    use axum::Router;
    use axum::routing::post;
    use std::sync::Mutex;
    use std::time::Duration;

    struct NotifyReceiver {
        url: String,
        calls: Arc<AtomicUsize>,
        bodies: Arc<Mutex<Vec<Value>>>,
    }

    impl NotifyReceiver {
        fn count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn bodies(&self) -> Vec<Value> {
            self.bodies.lock().unwrap().clone()
        }
    }

    /// HTTP 接收器：记录 JSON 请求体，前 `fail_first` 次回 500。
    async fn notify_receiver(fail_first: usize) -> NotifyReceiver {
        let calls = Arc::new(AtomicUsize::new(0));
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().route(
            "/hook",
            post({
                let calls = calls.clone();
                let bodies = bodies.clone();
                move |body: String| {
                    let calls = calls.clone();
                    let bodies = bodies.clone();
                    async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst);
                        if let Ok(value) = serde_json::from_str::<Value>(&body) {
                            bodies.lock().unwrap().push(value);
                        }
                        if n < fail_first {
                            (axum::http::StatusCode::INTERNAL_SERVER_ERROR, "boom")
                        } else {
                            (axum::http::StatusCode::OK, "accepted")
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        NotifyReceiver {
            url: format!("http://{addr}/hook"),
            calls,
            bodies,
        }
    }

    fn configure_notification(
        st: &AppState,
        routine: &BotRoutineRow,
        url: &str,
        success: bool,
        failure: bool,
        skipped: bool,
    ) {
        let enc = hex::encode(st.key.encrypt_str(url).unwrap());
        assert!(
            st.db
                .update_bot_routine_notification(
                    1,
                    &routine.bot_id,
                    &routine.id,
                    true,
                    Some(&enc),
                    success,
                    failure,
                    skipped,
                )
                .unwrap()
        );
    }

    async fn wait_run_delivery(
        st: &AppState,
        bot_id: &str,
        routine_id: &str,
        run_id: &str,
    ) -> BotRoutineRunRow {
        for _ in 0..300 {
            if let Some(run) = st
                .db
                .list_bot_routine_runs(1, bot_id, routine_id, 20, None)
                .unwrap()
                .into_iter()
                .find(|run| run.id == run_id)
            {
                if matches!(run.delivery_status.as_str(), "sent" | "failed") {
                    return run;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("通知投递在限定时间内未结束");
    }

    fn assert_no_secret_payload(value: &Value) {
        let text = value.to_string();
        for forbidden in [
            "params", "report", "database", "path", "token", "secret", "webhook", "http://",
            "https://",
        ] {
            assert!(
                !text.contains(forbidden),
                "payload 不能包含 `{forbidden}`：{text}"
            );
        }
    }

    async fn manual_claimed(
        st: &AppState,
        run_id: &str,
        routine: &BotRoutineRow,
        scheduled_at: i64,
    ) -> BotRoutineRunRow {
        match st
            .db
            .claim_manual_bot_routine(run_id, &routine.id, scheduled_at, scheduled_at)
            .unwrap()
        {
            zaobot_core::db::ManualRoutineClaimOutcome::Claimed(run) => *run,
            other => panic!("manual claim failed: {other:?}"),
        }
    }

    #[tokio::test]
    async fn routine_notify_manual_success_payload_is_bounded_and_sent_once() {
        let st = state("routine-notify-manual").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(
            &st,
            &bot,
            "manual-notify",
            Some(json!(["host"])),
            now + 3600,
        )
        .await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, false);

        let run = manual_claimed(&st, "brr_notify_manual", &routine, now).await;
        let guard = st.run_gate.clone().try_lock_owned().unwrap();
        run_claimed(st.clone(), routine.clone(), run, guard).await;
        let done = wait_run_delivery(&st, &bot.id, &routine.id, "brr_notify_manual").await;
        assert_eq!(done.execution_status, "ok");
        assert_eq!(done.delivery_status, "sent");
        assert!(done.delivery_attempted_at.unwrap() > 0);

        let bodies = receiver.bodies();
        assert_eq!(bodies.len(), 1, "同一次 run 只发一次");
        let payload = &bodies[0];
        let mut keys: Vec<&str> = payload
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["bot", "routine", "run", "source", "text"]);
        assert_eq!(payload["source"], "zao_bot_routine");
        assert_eq!(payload["bot"]["id"], bot.id);
        assert_eq!(payload["bot"]["name"], bot.name);
        assert_eq!(payload["routine"]["id"], routine.id);
        assert_eq!(payload["routine"]["name"], "manual-notify");
        assert_eq!(payload["routine"]["task_type"], "host_inspect");
        assert_eq!(payload["run"]["id"], done.id);
        assert_eq!(payload["run"]["status"], "ok");
        assert!(payload["run"]["scheduled_at"].is_i64());
        assert!(payload["run"]["started_at"].is_i64());
        assert!(payload["run"]["finished_at"].is_i64());
        assert!(payload["run"]["error_code"].is_null());
        let text = payload["text"].as_str().unwrap();
        assert!(text.contains("manual-notify"), "{text}");
        assert!(text.chars().count() <= 300, "{text}");
        assert_no_secret_payload(payload);

        // 重复触发（例如收尾回调重放）不得再次发送。
        deliver_run_notification(&st, &done).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(receiver.count(), 1);
    }

    #[tokio::test]
    async fn routine_notify_scheduled_success_sends_after_execution_commit() {
        let st =
            state("routine-notify-scheduled").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "tick-notify", Some(json!(["host"])), now - 1).await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, false);
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let done = wait_run_delivery(&st, &bot.id, &routine.id, &runs[0].id).await;
        assert_eq!(done.execution_status, "ok");
        assert_eq!(done.execution_kind, "schedule");
        assert_eq!(done.delivery_status, "sent");
        assert_eq!(receiver.count(), 1);
        assert_eq!(receiver.bodies()[0]["run"]["status"], "ok");
    }

    #[tokio::test]
    async fn routine_notify_failure_retries_once_and_never_changes_execution() {
        let st = state("routine-notify-failure").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(
            &st,
            &bot,
            "failed-notify",
            Some(json!(["host"])),
            now + 3600,
        )
        .await;
        let receiver = notify_receiver(2).await;
        // URL 带 token：投递失败摘要绝不能回显它。
        let url = format!("{}?token=super-secret-token", receiver.url);
        configure_notification(&st, &routine, &url, true, true, false);

        let run = manual_claimed(&st, "brr_notify_fail", &routine, now).await;
        st.db.start_bot_routine_run(&run.id, now + 1).unwrap();
        let report = r#"{"schema_version":1,"error_code":"task_failed","keep":true}"#;
        st.db
            .finish_bot_routine_run(
                &run.id,
                "running",
                "failed",
                Some("task_failed"),
                report,
                None,
                now + 2,
            )
            .unwrap();
        let before = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        deliver_run_notification(&st, &before).await;
        let after = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);

        assert_eq!(receiver.count(), 2, "失败必须重试一次");
        assert_eq!(after.execution_status, "failed", "投递失败不改执行状态");
        assert_eq!(after.error_code.as_deref(), Some("task_failed"));
        assert_eq!(after.report_json, report, "投递失败不改报告");
        assert_eq!(after.finished_at, before.finished_at);
        assert_eq!(after.delivery_status, "failed");
        assert!(after.delivery_attempted_at.unwrap() > 0);
        let error = after.delivery_error.as_deref().unwrap();
        assert!(error.contains("HTTP 500"), "{error}");
        assert!(!error.contains("super-secret-token"), "{error}");
        assert!(!error.contains("127.0.0.1"), "{error}");
        assert!(error.chars().count() <= DELIVERY_ERROR_MAX, "{error}");
    }

    #[tokio::test]
    async fn routine_notify_event_switches_gate_ok_failed_and_skipped() {
        let st =
            state("routine-notify-switches").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let receiver = notify_receiver(0).await;

        // 成功事件关闭：ok 回执保持 not_requested。
        let routine = host_routine(&st, &bot, "switch-ok", Some(json!(["host"])), now + 3600).await;
        configure_notification(&st, &routine, &receiver.url, false, true, true);
        let run = manual_claimed(&st, "brr_notify_switch_ok", &routine, now).await;
        let guard = st.run_gate.clone().try_lock_owned().unwrap();
        run_claimed(st.clone(), routine.clone(), run, guard).await;
        // 开关关闭时不投递；给后台触发一点时间后仍应保持 not_requested。
        tokio::time::sleep(Duration::from_millis(50)).await;
        let done = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .into_iter()
            .find(|run| run.id == "brr_notify_switch_ok")
            .unwrap();
        assert_eq!(done.execution_status, "ok");
        assert_eq!(done.delivery_status, "not_requested");
        assert_eq!(receiver.count(), 0);

        // 失败事件关闭：failed 回执同样不发送。
        let routine = host_routine(
            &st,
            &bot,
            "switch-failed",
            Some(json!(["host"])),
            now + 3600,
        )
        .await;
        configure_notification(&st, &routine, &receiver.url, true, false, true);
        let run = manual_claimed(&st, "brr_notify_switch_fail", &routine, now).await;
        st.db.start_bot_routine_run(&run.id, now + 1).unwrap();
        st.db
            .finish_bot_routine_run(
                &run.id,
                "running",
                "failed",
                Some("task_failed"),
                "{}",
                None,
                now + 2,
            )
            .unwrap();
        let failed = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        deliver_run_notification(&st, &failed).await;
        let failed = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        assert_eq!(failed.delivery_status, "not_requested");
        assert_eq!(receiver.count(), 0);

        // 跳过事件开启：skipped 回执发送。
        let routine =
            host_routine(&st, &bot, "switch-skip", Some(json!(["host"])), now - 601).await;
        configure_notification(&st, &routine, &receiver.url, true, true, true);
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let skipped = wait_run_delivery(&st, &bot.id, &routine.id, &runs[0].id).await;
        assert_eq!(skipped.execution_status, "skipped");
        assert_eq!(skipped.delivery_status, "sent");
        assert_eq!(receiver.bodies()[0]["run"]["status"], "skipped");
    }

    #[tokio::test]
    async fn routine_notify_all_skip_paths_send_exactly_once() {
        // late
        let st =
            state("routine-notify-skip-late").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "skip-late", Some(json!(["host"])), now - 601).await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, true);
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let late = wait_run_delivery(&st, &bot.id, &routine.id, &runs[0].id).await;
        assert_eq!(late.error_code.as_deref(), Some("late"));
        assert_eq!(late.delivery_status, "sent");
        assert_eq!(receiver.count(), 1);

        // overlap
        let st =
            state("routine-notify-skip-overlap").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "skip-overlap", Some(json!(["host"])), now - 1).await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, true);
        manual_claimed(&st, "brr_notify_active", &routine, now).await;
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let overlap = runs
            .iter()
            .find(|run| run.execution_status == "skipped")
            .expect("overlap 跳过回执");
        let overlap = wait_run_delivery(&st, &bot.id, &routine.id, &overlap.id).await;
        assert_eq!(overlap.error_code.as_deref(), Some("overlap"));
        assert_eq!(overlap.delivery_status, "sent");

        // gate_busy
        let st =
            state("routine-notify-skip-gate").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "skip-gate", Some(json!(["host"])), now - 1).await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, true);
        let guard = st.run_gate.clone().lock_owned().await;
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let busy = wait_run_delivery(&st, &bot.id, &routine.id, &runs[0].id).await;
        assert_eq!(busy.error_code.as_deref(), Some("gate_busy"));
        assert_eq!(busy.delivery_status, "sent");
        drop(guard);

        // policy_changed
        let st =
            state("routine-notify-skip-policy").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(&st, &bot, "skip-policy", Some(json!(["host"])), now - 1).await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, true);
        st.db
            .update_bot(
                1,
                &bot.id,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                None,
                Some(Some(3)),
                None,
                None,
            )
            .unwrap();
        tick_due(&st, &routine).await;
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap();
        let policy = wait_run_delivery(&st, &bot.id, &routine.id, &runs[0].id).await;
        assert_eq!(policy.error_code.as_deref(), Some("policy_changed"));
        assert_eq!(policy.delivery_status, "sent");
        assert_eq!(receiver.count(), 1);
    }

    #[tokio::test]
    async fn routine_notify_interrupted_recovery_sends_and_pending_is_not_resent() {
        let st =
            state("routine-notify-recovery").with_webhook_retry_delay(Duration::from_millis(5));
        let bot = bot_low_risk(&st);
        let now = time::now_secs();
        let routine = host_routine(
            &st,
            &bot,
            "recover-notify",
            Some(json!(["host"])),
            now + 3600,
        )
        .await;
        let receiver = notify_receiver(0).await;
        configure_notification(&st, &routine, &receiver.url, true, true, false);

        let run = manual_claimed(&st, "brr_notify_interrupted", &routine, now).await;
        st.db.start_bot_routine_run(&run.id, now + 1).unwrap();
        let (queued, running, recovered) = st.db.recover_orphan_bot_routine_runs().unwrap();
        assert_eq!((queued, running), (0, 1));
        assert_eq!(recovered.len(), 1);
        spawn_recovered_notifications(&st, recovered);
        let done = wait_run_delivery(&st, &bot.id, &routine.id, "brr_notify_interrupted").await;
        assert_eq!(done.execution_status, "interrupted");
        assert_eq!(done.error_code.as_deref(), Some("interrupted"));
        assert_eq!(done.delivery_status, "sent");
        let payload = receiver.bodies().remove(0);
        assert_eq!(payload["run"]["status"], "interrupted");
        assert_eq!(payload["run"]["error_code"], "interrupted");

        // 崩溃遗留的 pending 不补发：恢复只处理 queued/running。
        let run = manual_claimed(&st, "brr_notify_pending", &routine, now + 10).await;
        st.db.start_bot_routine_run(&run.id, now + 11).unwrap();
        st.db
            .finish_bot_routine_run(&run.id, "running", "ok", None, "{}", None, now + 12)
            .unwrap();
        assert!(
            st.db
                .mark_bot_routine_run_delivery_pending(&run.id, now + 13)
                .unwrap()
        );
        let (_, _, recovered) = st.db.recover_orphan_bot_routine_runs().unwrap();
        assert!(recovered.is_empty());
        spawn_recovered_notifications(&st, recovered);
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(receiver.count(), 1, "pending 不能在重启时补发");
        let pending = st
            .db
            .list_bot_routine_runs(1, &bot.id, &routine.id, 10, None)
            .unwrap()
            .into_iter()
            .find(|run| run.id == "brr_notify_pending")
            .unwrap();
        assert_eq!(pending.delivery_status, "pending");
    }
}
