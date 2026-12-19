use crate::crypto::MasterKey;
use crate::error::{CoreError, Result};
use crate::metrics::{MetricPoint, MetricSample, percent};
use crate::model::{
    ApiKeyAuth, ApiKeyRow, AuditEntry, DraftRecord, Identity, ManagedRow, ProviderRow, RunRecord,
    ScheduleRecord, User,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use zeroize::Zeroizing;

/// 审计列表/导出的过滤条件。`clause()` 只拼接固定 SQL 片段，
/// 值全部进 `Vec<Value>` 交给占位符，用户输入不进入 SQL 文本。
#[derive(Debug, Clone, Default)]
struct AuditFilter<'a> {
    action: Option<&'a str>,
    username: Option<&'a str>,
    since: Option<i64>,
    until: Option<i64>,
}

impl AuditFilter<'_> {
    fn clause(&self) -> (String, Vec<Value>) {
        let mut clauses: Vec<&str> = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        if let Some(action) = self.action {
            clauses.push("action = ?");
            values.push(Value::Text(action.to_string()));
        }
        if let Some(username) = self.username {
            // 字面子串匹配：% 和 _ 不是通配符（不拼 LIKE，也不需要转义）。
            clauses.push("instr(username, ?) > 0");
            values.push(Value::Text(username.to_string()));
        }
        if let Some(since) = self.since {
            clauses.push("ts >= ?");
            values.push(Value::Integer(since));
        }
        if let Some(until) = self.until {
            clauses.push("ts <= ?");
            values.push(Value::Integer(until));
        }
        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        (where_sql, values)
    }
}

/// SQLite 的 `AVG()` 返回 REAL。速率列是整数，取整后再交给接口，
/// 避免 JSON 里出现 `1048575.9999999` 这种尾数。负值只可能来自数据损坏，
/// 按 0 处理（`as u64` 对负数饱和到 0，这里显式 `max` 让意图清楚）。
fn avg_u64(v: f64) -> u64 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    v.round() as u64
}

/// `agent_sessions` 的一行。`message_count` 由查询顺带算出，
/// 列表接口不用为每条会话再查一次消息表。
#[derive(Debug, Clone)]
pub struct AgentSessionRow {
    pub id: String,
    pub user_id: i64,
    pub bot_id: String,
    pub title: String,
    pub provider_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: i64,
}

/// `agent_messages` 的一行。`seq` 是会话内从 1 开始的序号。
#[derive(Debug, Clone)]
pub struct AgentMessageRow {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub role: String,
    pub content: String,
    pub created_at: i64,
}

/// TOTP 的三列。`secret_enc` 是 server 层用 `MasterKey` 加密后的十六进制文本，
/// core 只存取字符串、从不解释它。
#[derive(Debug, Clone, Default)]
pub struct TotpState {
    pub secret_enc: Option<String>,
    pub enabled: bool,
    /// 恢复码的 SHA-256 十六进制数组。用过即从数组移除。
    pub recovery_hashes: Vec<String>,
}

/// `docker_image_notes` 的一行（B-03）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageNote {
    pub image_id: String,
    pub note: String,
    pub keep: bool,
    pub updated_at: i64,
}

/// `docker_notes` 允许的对象类型。与 schema 的 CHECK 约束保持一致。
pub const DOCKER_NOTE_KINDS: &[&str] = &["network", "volume"];

/// `docker_notes` 的一行：网络 / 数据卷的面板备注。
///
/// `kind` 是 `network` / `volume`，`object_id` 是 docker 名字（不存 ID）。
/// 备注只是面板元数据，不是 docker label，也永远不会进 argv。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerNote {
    pub kind: String,
    pub object_id: String,
    pub note: String,
    pub updated_at: i64,
}

/// `app_instances` 的一行（B-05 / ADR-025 §1.4）。
///
/// `ports_json` 是 `[6379]` 这样的 JSON 数组；server 用它做端口冲突提示与
/// 删除前的站点引用检查。`status` 是最后一次动作写入的状态（running /
/// stopped）；实例列表接口会再用 compose 容器状态实时计算展示值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInstanceRow {
    pub id: String,
    pub app_key: String,
    pub app_version: String,
    pub dir: String,
    pub ports_json: String,
    pub created_at: i64,
    pub status: String,
}

/// `certificates` 的一行（M16-03）。
///
/// `source` 是 `upload` / `path` / `acme`：只有 `upload` 的文件在面板目录里，
/// `path` 与 `acme` 都只是宿主文件的路径引用。`not_after` 与 `fingerprint`
/// 是最近一次解析的结果，由 maintenance 每小时刷新。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateRow {
    pub id: String,
    pub name: String,
    pub domain: String,
    pub source: String,
    pub cert_path: String,
    pub key_path: String,
    pub not_after: i64,
    pub fingerprint: String,
    pub created_at: i64,
}

/// `host_snapshots` 的一行（M19-02）。
///
/// `kind` 是 `processes` / `failed_services`，`payload` 是 JSON 文本。core 只负责
/// 存取，**不解析 payload**：采样器写什么形态、接口原样返回什么形态，schema 的
/// 演进（加字段）不需要迁移数据库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSnapshotRow {
    pub ts: i64,
    pub payload: String,
}

/// `alert_rules` 的一行（M19-03 / ADR-020）。
///
/// 只有三种运行态：`ok` / `pending` / `firing`。`disabled` 不是状态而是
/// 「规则被停用时的通知事件」——`enabled` 才是开关。`target_enc` 是 server
/// 层用 `MasterKey` 加密后的十六进制文本（与 `db_connections` 同一约定），
/// core 只存取、从不解释它；接口层永远不把它原样返回。
#[derive(Debug, Clone, PartialEq)]
pub struct AlertRuleRow {
    pub id: String,
    pub name: String,
    /// cpu | mem | disk | load
    pub metric: String,
    /// gt | lt
    pub op: String,
    pub threshold: f64,
    pub duration_min: i64,
    /// avg | all
    pub aggregate: String,
    /// 当前只有 webhook（v1.0 不做 SMTP）
    pub channel: String,
    pub target_enc: Option<String>,
    pub enabled: bool,
    /// ok | pending | firing
    pub state: String,
    pub pending_since: Option<i64>,
    pub firing_since: Option<i64>,
    pub last_notified_at: Option<i64>,
    pub last_resolved_at: Option<i64>,
    pub created_at: i64,
}

/// `alert_events` 的一行。`rule_name` 在发送时抄一份：规则删掉后，
/// 「最近发送」列表仍然看得懂是谁发的。
#[derive(Debug, Clone, PartialEq)]
pub struct AlertEventRow {
    pub id: i64,
    pub ts: i64,
    pub rule_id: String,
    pub rule_name: String,
    pub kind: String,
    pub value: Option<f64>,
    pub detail: Option<String>,
}

/// 一轮评估需要的通知。冷却（恢复后 10 分钟内再触发不发）在
/// [`Db::apply_alert_transition`] 的事务里判定：状态迁移照常，只是这里不给。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertNotify {
    Firing,
    Resolved,
}

/// 一次成功提交的状态迁移。`rule` 是迁移后的整行（state / *_since 已更新），
/// 调用方拿它去发通知、写 `alert_events`。**返回时迁移已经落库**——这就是
/// ADR-020「先写库再发通知」的实现点。
#[derive(Debug, Clone)]
pub struct AlertTransition {
    pub notify: Option<AlertNotify>,
    pub rule: AlertRuleRow,
}

/// 恢复后的冷却窗口。ADR-020 决策二：10 分钟内再次触发不发通知（状态仍变 firing）。
pub const ALERT_COOLDOWN_SECS: i64 = 600;

/// `db_connections` 的一行（M17-01）。
///
/// `engine` 是 `mysql` / `postgres`；`socket` 对 MySQL 是 unix socket 文件，
/// 对 PostgreSQL 是 socket 目录。`password_enc` 是 server 层用 `MasterKey`
/// 加密后的**十六进制文本**（`nonce(12) ‖ 密文 ‖ tag(16)`，AES-256-GCM，
/// 与 TOTP 的 `secret_enc` 同一约定）；core 只存取、从不解释它。NULL 或空串
/// 表示免密（socket / peer 认证）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbConnectionRow {
    pub id: String,
    pub engine: String,
    pub name: String,
    pub socket: Option<String>,
    pub host: String,
    pub port: i64,
    pub username: String,
    pub password_enc: Option<String>,
    pub created_at: i64,
    /// `manual`（用户连接）/ `docker`（面板受管应用，ADR-041 §2.2）。
    pub origin: String,
    /// 受管 Docker 连接的实例名（`app_instances.id`）；手工连接为 NULL。
    pub app_instance: Option<String>,
}

/// `db_bindings` 的一行（ADR-041 §2.3 / C41-01 只建表与存取方法）。
///
/// 绑定是**元数据**：记录「哪个站点/应用使用哪个来源的哪个库和哪个用户」，
/// 不复制数据库对象、不自动改站点配置。`source_id` 使用来源 id 规范
/// （`local:<engine>` / `app:<instance>` / `conn:<id>`）；`target_kind`
/// 是 `site` / `app` / `manual`，`target_id` 对应域名 / 实例名 / 备注。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbBindingRow {
    pub id: String,
    pub source_id: String,
    pub engine: String,
    pub database: String,
    pub username: String,
    pub target_kind: String,
    pub target_id: String,
    pub note: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// `docker_registries` 的一行（schema v20）。
///
/// 只管理 `docker login` 的凭据，和 App Store 无关，也不改 daemon.json /
/// registry mirrors。`password_enc` 是 server 层用 `MasterKey` 加密后的
/// **十六进制文本**（与 `db_connections.password_enc` 同一约定）；core 只
/// 存取、从不解释它。`host` 唯一，`host[:port]` 的合法性由 server 校验。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerRegistryRow {
    pub id: String,
    pub host: String,
    pub username: String,
    pub password_enc: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Bot identity and policy (ADR-060). Limits are stored per Bot but every read
/// is capped again by the global Agent settings; three execution ceilings are
/// deliberately independent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotProfileRow {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub avatar: Option<String>,
    pub instructions: String,
    pub provider_id: Option<String>,
    pub can_propose: bool,
    pub can_execute_low_risk: bool,
    pub can_execute_dangerous: bool,
    pub max_steps: Option<u32>,
    pub max_history_messages: Option<u32>,
    pub max_tool_result_chars: Option<u32>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Explicit, human-managed Bot memory. Never automatically extracted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotMemoryRow {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    pub content: String,
    pub source_session_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// User-authored Markdown document shared by every Bot of one user.
/// Injected as untrusted context, never as instructions and never as an
/// executable capability. Not bound to a Bot: the knowledge base is global.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeRow {
    pub id: String,
    pub user_id: i64,
    pub title: String,
    pub content: String,
    pub enabled: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Reusable instruction template owned by one user (ADR-067). A preset is
/// plain text: it carries no capabilities, limits, provider or executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotPresetRow {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub instructions: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One MCP connector configured by a user (ADR-068 v1). `credential_enc` is
/// ciphertext produced by the server's `MasterKey`; core only stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConnectorRow {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub endpoint: String,
    pub auth_mode: String,
    pub credential_enc: Option<Vec<u8>>,
    pub enabled: bool,
    pub status: String,
    pub last_error: Option<String>,
    pub last_checked_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    /// `manual` for user-created connectors, `computer` for the auto-created
    /// one behind a cloud computer (`owner_ref` is the computer id).
    pub owner_kind: String,
    pub owner_ref: Option<String>,
}

/// Credential-free list wire shape. Counts are computed in SQL so list and
/// detail agree and the route never has to count in Rust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConnectorSummary {
    pub id: String,
    pub name: String,
    pub endpoint: String,
    pub enabled: bool,
    pub status: String,
    pub auth_mode: String,
    pub owner_kind: String,
    pub tools_count: i64,
    pub allowed_count: i64,
    pub grant_count: i64,
    pub last_checked_at: Option<i64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpConnectorToolRow {
    pub connector_id: String,
    pub name: String,
    pub description: String,
    pub input_schema: String,
    pub read_only: Option<bool>,
    pub allowed: bool,
    pub discovered_at: i64,
}

/// A Bot plus its wildcard grant state for one connector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpGrantRow {
    pub bot_id: String,
    pub enabled: bool,
}

/// A connector tool gated for one Bot, ready for the Agent tool layer.
/// The schema stays a JSON value so callers do not re-parse a string.
/// `read_only` is `None` when the server gave no annotation (unknown risk):
/// write/unknown tools reach the Agent, which requires per-call approval.
#[derive(Debug, Clone, PartialEq)]
pub struct McpAgentTool {
    pub connector_id: String,
    pub connector_name: String,
    pub tool_name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub read_only: Option<bool>,
}

/// One cloud computer (ADR-069 P1). `vnc_password_enc` is ciphertext produced
/// by the server's `MasterKey`; core only stores and returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputerRow {
    pub id: String,
    pub owner_user_id: i64,
    pub bot_id: Option<String>,
    /// `Some` for computers auto-created for one Agent session. Manual
    /// computers keep `NULL` and remain independently managed.
    pub session_id: Option<String>,
    pub name: String,
    pub runtime: String,
    pub status: String,
    pub display: Option<String>,
    pub mcp_port: Option<i64>,
    pub vnc_port: Option<i64>,
    pub rfb_port: Option<i64>,
    pub connector_id: Option<String>,
    pub allowed_hosts: String,
    pub memory_mb: Option<i64>,
    pub cpus: Option<f64>,
    pub vnc_password_enc: Option<Vec<u8>>,
    pub last_started_at: Option<i64>,
    pub last_active_at: Option<i64>,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Bot routine definition plus its persisted scheduling state (ZAO-02).
/// `policy_snapshot_json` carries the authorization snapshot and its
/// monotonic `revision` (the run receipts keep a copy as `policy_revision`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRoutineRow {
    pub id: String,
    pub bot_id: String,
    pub name: String,
    pub instructions: String,
    pub schedule: Option<String>,
    pub task_type: String,
    pub params: String,
    pub enabled: bool,
    pub next_run_at: Option<i64>,
    pub last_run_at: Option<i64>,
    pub last_status: Option<String>,
    pub config_revision: i64,
    pub schedule_timezone: Option<String>,
    pub policy_snapshot_json: String,
    /// ZAO-NOTIFY-01: per-routine Webhook notification configuration. The
    /// encrypted URL is opaque to core; only the server holds the master key.
    pub notify_enabled: bool,
    pub notify_webhook_enc: Option<String>,
    pub notify_on_success: bool,
    pub notify_on_failure: bool,
    pub notify_on_skipped: bool,
    pub created_at: i64,
    pub updated_at: i64,
}

/// One durable receipt of a Bot routine occurrence (ZAO-02). The routine id
/// has no physical foreign key on purpose: deleting the definition keeps the
/// receipts, and `routine_name` is a snapshot so history stays readable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRoutineRunRow {
    pub id: String,
    pub routine_id: String,
    pub bot_id: String,
    pub scheduled_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub routine_name: String,
    pub task_type: String,
    pub config_revision: i64,
    pub policy_revision: i64,
    pub execution_status: String,
    pub execution_kind: String,
    pub delivery_status: String,
    pub error_code: Option<String>,
    pub report_json: String,
    pub playbook_run_id: Option<String>,
    /// ZAO-NOTIFY-01: safe delivery summary (never a URL) and the time of the
    /// latest delivery attempt. Independent of execution/report columns.
    pub delivery_error: Option<String>,
    pub delivery_attempted_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// ZAO-NOTIFY-01 notification configuration plus the latest delivery summary.
/// The encrypted Webhook URL is only ever handed to the server; API responses
/// must expose `configured` instead of the ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotRoutineNotificationRow {
    pub enabled: bool,
    pub webhook_enc: Option<String>,
    pub on_success: bool,
    pub on_failure: bool,
    pub on_skipped: bool,
    pub last_status: Option<String>,
    pub last_error: Option<String>,
}

/// Outcome of a scheduled occurrence claim. Every non-claimed outcome is a
/// deliberate skip path; callers must not execute any side effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutineClaimOutcome {
    Claimed(Box<BotRoutineRunRow>),
    CapabilityDenied,
    /// Another queued/running receipt exists for the routine.
    Active,
    /// The same occurrence already has a receipt.
    Duplicate,
    /// The definition moved on (revision/next/timezone/enabled) or vanished.
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManualRoutineClaimOutcome {
    Claimed(Box<BotRoutineRunRow>),
    CapabilityDenied,
    /// Active receipt or same-second duplicate.
    Active,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutineFinishOutcome {
    Finished(Box<BotRoutineRunRow>),
    /// The conditional update matched nothing (already terminal or recovered).
    Conflict,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutineDeleteOutcome {
    Deleted,
    NotFound,
    /// A queued/running receipt blocks the deletion.
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutineUpdateOutcome {
    Updated(Box<BotRoutineRow>),
    NotFound,
    /// A queued/running receipt (or a concurrent claim) blocks the update.
    Active,
}

/// A first-party client installation (ZAO-03A). `public_key` is the raw
/// 32-byte Ed25519 key; `scopes_json` is a JSON string array and is always
/// `["bot.chat"]` at issuance time. `status=pending` devices cannot
/// authenticate; only `active` plus a valid token row works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientDeviceRow {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub platform: String,
    pub client_version: String,
    pub install_id: String,
    pub public_key: Vec<u8>,
    pub public_key_fingerprint: String,
    pub scopes_json: String,
    pub status: String,
    pub created_at: i64,
    pub approved_at: i64,
    pub last_seen_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revoked_by_user_id: Option<i64>,
    pub revoke_reason: Option<String>,
}

/// One short-lived browser-initiated pairing (ZAO-03A). Only hashes of the
/// pairing code, claim secret and exchange challenge are stored. `status`
/// moves `pending -> claimed -> approved -> consumed`, plus `rejected` /
/// `expired`; `claim_attempts` and `exchange_attempts` are persisted and
/// capped by the schema CHECK at 5.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientPairingRow {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub code_hash: String,
    pub claim_secret_hash: Option<String>,
    pub claim_attempts: i64,
    pub exchange_attempts: i64,
    pub status: String,
    pub device_id: Option<String>,
    pub public_key: Option<Vec<u8>>,
    pub device_name: Option<String>,
    pub platform: Option<String>,
    pub client_version: Option<String>,
    pub install_id: Option<String>,
    pub exchange_challenge_hash: Option<String>,
    pub exchange_challenge_expires_at: Option<i64>,
    pub created_at: i64,
    pub expires_at: i64,
    pub approved_at: Option<i64>,
    pub approved_by_user_id: Option<i64>,
    pub consumed_at: Option<i64>,
}

/// One access/refresh token row (ZAO-03A). `token_hash` is the SHA-256 hex
/// of the whole plaintext token; plaintext never enters this table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientDeviceTokenRow {
    pub id: String,
    pub device_id: String,
    pub user_id: i64,
    pub kind: String,
    pub token_hash: String,
    pub family_id: String,
    pub generation: i64,
    pub scopes_json: String,
    pub issued_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
    pub replaced_by_token_id: Option<String>,
    pub revoked_at: Option<i64>,
    pub revoke_reason: Option<String>,
}

/// A token pair prepared by the server. Core assigns the rotation family and
/// generation for refresh; the exchange path takes the family from the
/// caller. Only hashes are passed in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewClientDeviceToken {
    pub id: String,
    pub token_hash: String,
    pub kind: String,
    pub scopes_json: String,
    pub issued_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientPairingClaimOutcome {
    Claimed(Box<ClientPairingRow>),
    /// Unknown code, wrong state, expired or already claimed/consumed.
    Invalid,
    /// The persisted attempt counter reached the cap.
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientPairingApproveOutcome {
    Approved {
        pairing_id: String,
        device_id: String,
    },
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientPairingVerifyOutcome {
    Valid(Box<ClientPairingRow>),
    Invalid,
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientPairingExchangeOutcome {
    Exchanged { device_id: String },
    Invalid,
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientRefreshOutcome {
    Rotated {
        device_id: String,
        refresh_expires_at: i64,
    },
    /// A rotated/used refresh token was presented: the device was revoked and
    /// `device_refresh_reuse` was committed in the same transaction.
    Reused,
    Invalid,
}

/// Result of the per-request access-token check. `Revoked` is deliberately
/// separate so v1 can answer 403 `device_revoked` and tell the client to stop
/// reconnecting; everything else is 401 `invalid_access_token`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientAccessOutcome {
    Valid(ClientAccessIdentity),
    Revoked,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAccessIdentity {
    pub user_id: i64,
    pub username: String,
    pub device_id: String,
    pub device_name: String,
    pub scopes: Vec<String>,
}

/// ZAO-03B: one session row in the v1 read surface. Message seq and event seq
/// are deliberately separate numbers; `last_event_seq` never includes messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSessionSummaryRow {
    pub id: String,
    pub user_id: i64,
    pub bot_id: String,
    pub title: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub message_count: i64,
    pub last_event_seq: i64,
    pub latest_run_id: Option<String>,
}

/// ZAO-03B: one authoritative user/assistant message. `seq` is the message
/// seq (`agent_messages.seq`), not the event seq.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientMessageViewRow {
    pub id: String,
    pub session_id: String,
    pub bot_id: String,
    pub run_id: Option<String>,
    pub role: String,
    pub content: String,
    pub seq: i64,
    pub status: String,
    pub client_message_id: Option<String>,
    pub created_at: i64,
    pub finalized_at: Option<i64>,
}

/// ZAO-03B: a persisted client run. `last_event_seq` is the session event
/// watermark joined from `client_session_counters`; it is not stored on the
/// run row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientRunRow {
    pub id: String,
    pub user_id: i64,
    pub bot_id: String,
    pub session_id: String,
    pub message_id: String,
    pub device_id: Option<String>,
    pub kind: String,
    pub status: String,
    pub permission: String,
    pub idempotency_key: String,
    pub request_fingerprint: String,
    pub client_message_id: String,
    pub cancel_requested_at: Option<i64>,
    pub cancel_reason: Option<String>,
    pub queued_at: i64,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub heartbeat_at: Option<i64>,
    pub recovery_reason: Option<String>,
    pub error_code: Option<String>,
    pub error_public: Option<String>,
    /// ZAO-03C live-stream control marker. Set when persisted deltas are
    /// dropped; never exposed through events?after or snapshots.
    pub delta_gap_at: Option<i64>,
    pub delta_gap_reason: Option<String>,
    pub last_event_seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientRunEventRow {
    pub id: String,
    pub run_id: String,
    pub session_id: String,
    pub bot_id: String,
    pub seq: i64,
    pub event_type: String,
    pub schema_version: i64,
    pub payload_json: String,
    pub created_at: i64,
}

/// One event page read in a single SQLite read transaction. `run` is the
/// run row observed by that transaction: SSE uses its status and delta-gap
/// marker so a terminal run cannot be missed between two queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientEventPage {
    pub events: Vec<ClientRunEventRow>,
    pub next_after: i64,
    pub has_more: bool,
    pub run: ClientRunRow,
    pub last_event_seq: i64,
    pub oldest_event_seq: i64,
}

/// ZAO-03C: one stored attachment. `object_path` is server-generated,
/// relative to the zaobot data dir, and never exposed through the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAttachmentRow {
    pub id: String,
    pub user_id: i64,
    pub bot_id: String,
    pub session_id: String,
    pub message_id: Option<String>,
    pub run_id: Option<String>,
    pub filename: String,
    pub mime: String,
    pub size_bytes: i64,
    pub sha256: String,
    pub object_path: String,
    pub status: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub ready_at: Option<i64>,
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAttachmentCleanupRow {
    pub id: i64,
    pub attachment_id: String,
    pub object_path: String,
    pub attempts: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientAttachmentApplyOutcome {
    Created(Box<ClientAttachmentRow>),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientAttachmentReadyOutcome {
    Ready(Box<ClientAttachmentRow>),
    NotFound,
    NotReady,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientAttachmentDeleteOutcome {
    Deleted,
    NotFound,
    InUse,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientDeleteSessionOutcome {
    Deleted,
    NotFound,
    Active { active_run_id: String },
}

/// Result of appending one worker event. `Dropped` means the per-run event
/// budget rejected a display-only delta; the run remains active and the final
/// message/terminal events are still retained.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEventAppendOutcome {
    Stored(i64),
    Dropped,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientSnapshot {
    pub run: ClientRunRow,
    pub messages: Vec<ClientMessageViewRow>,
    pub last_event_seq: i64,
    pub oldest_event_seq: i64,
}

/// Input to the atomic create/send transactions. `session_id` is only used by
/// `send_client_message_run`; the create path always starts a new session.
#[derive(Debug, Clone)]
pub struct NewClientRunRequest<'a> {
    pub user_id: i64,
    pub bot_id: &'a str,
    pub session_id: Option<&'a str>,
    pub title: Option<&'a str>,
    pub content: &'a str,
    pub client_message_id: &'a str,
    pub permission: &'a str,
    pub idempotency_key: &'a str,
    pub request_fingerprint: &'a str,
    pub device_id: Option<&'a str>,
    /// ZAO-03C attachment ids in request order. Empty for the create-session
    /// path; send validates them in the same IMMEDIATE transaction that writes
    /// the message/run.
    pub attachments: &'a [String],
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientCreateSessionOutcome {
    Created {
        session: ClientSessionSummaryRow,
        run: Box<ClientRunRow>,
        message_id: String,
        session_seq: i64,
        replayed: bool,
    },
    IdempotencyConflict,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientSendOutcome {
    Created {
        run: Box<ClientRunRow>,
        session_seq: i64,
        replayed: bool,
    },
    IdempotencyConflict,
    ClientMessageConflict,
    SessionRunActive {
        active_run_id: String,
    },
    AttachmentNotFound,
    AttachmentNotReady,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientEventsOutcome {
    Page(Box<ClientEventPage>),
    NotFound,
    RunExpired,
    CursorAhead { last_event_seq: i64 },
    CursorExpired { oldest_event_seq: i64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientSnapshotOutcome {
    Found(Box<ClientSnapshot>),
    NotFound,
    Expired,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientRunStartOutcome {
    Started(ClientRunRow),
    Cancelled(ClientRunRow),
    Terminal(ClientRunRow),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientCancelOutcome {
    Requested(ClientRunRow),
    AlreadyRequested(ClientRunRow),
    Terminal(ClientRunRow),
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientActiveOutcome {
    Acquired,
    Busy { active_run_id: String },
    NotFound,
}

/// Terminal outcomes accepted by `finalize_client_run`. The worker and
/// startup recovery both use this; neither invents a new event shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientTerminal {
    Completed { content: String },
    Cancelled { content: String },
    Failed { code: String, message: String },
    Interrupted { reason: String },
}

/// 32 random bytes as unpadded base64url, with a stable type prefix.
fn client_random_id(prefix: &str) -> String {
    let mut bytes = [0u8; 32];
    rand::Rng::fill(&mut rand::thread_rng(), &mut bytes);
    format!("{prefix}{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// The assistant message id is derived from the run id, so deltas emitted
/// before the final message exists and the final `message.finalized` event all
/// address the same stable `msg_` id without an extra schema column.
pub fn client_assistant_message_id(run_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"ZAO-ASSISTANT-MESSAGE-v1\n");
    hasher.update(run_id.as_bytes());
    format!("msg_{}", URL_SAFE_NO_PAD.encode(hasher.finalize()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientDeviceRevokeOutcome {
    Revoked,
    /// The device was already revoked; tokens are still revoked and the call
    /// is idempotent.
    AlreadyRevoked,
    /// Unknown device, wrong owner, or a token that cannot authorize revoke.
    Invalid,
}

pub fn default_bot_id(user_id: i64) -> String {
    format!("bot_default_{user_id}")
}

pub fn is_default_bot_id(id: &str) -> bool {
    id.strip_prefix("bot_default_")
        .is_some_and(|suffix| suffix.parse::<i64>().is_ok_and(|id| id > 0))
}

/// 一条面板会话。`token_hash` 只在本 crate 与 server 的 DTO 映射里流转；
/// 对外只暴露前 8 位（见 `zaobot-server` 的会话接口）。
#[derive(Debug, Clone)]
pub struct SessionRow {
    pub token_hash: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

/// 会话校验结果。鉴权层需要把「空闲超时」与普通未登录分开，
/// 前端才能提示「长时间未操作已退出」而不是「会话过期」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionValidity {
    Valid(Identity),
    /// token 不存在（从未签发或已被删除）。
    Missing,
    /// 绝对 7 天 TTL 到期。
    Expired,
    /// 绝对 TTL 未到，但超过空闲超时。`idle_secs = 0` 时不会出现。
    IdleTimeout,
}

/// 空闲超时缺省 12 小时、上限 168 小时（与 `settings::DEFS` 的
/// `session.idle_hours` 一致）。0 表示关闭空闲超时。
pub const DEFAULT_SESSION_IDLE_SECS: i64 = crate::settings::SESSION_IDLE_DEFAULT_HOURS * 3600;
pub const MAX_SESSION_IDLE_SECS: i64 = crate::settings::SESSION_IDLE_MAX_HOURS * 3600;

/// 主密钥轮换（R-27）的计数：五类密文字段
/// （`providers.api_key_enc`、`users.totp_secret_enc`、
/// `db_connections.password_enc`、`alert_rules.target_enc`、
/// `docker_registries.password_enc`）实际重加密的行数。
/// NULL / 空串保持原样，不计入。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RekeyReport {
    pub providers: usize,
    pub users: usize,
    pub db_connections: usize,
    pub alert_rules: usize,
    pub docker_registries: usize,
}

impl RekeyReport {
    pub fn total(&self) -> usize {
        self.providers
            + self.users
            + self.db_connections
            + self.alert_rules
            + self.docker_registries
    }
}

/// 面板数据库。
///
/// 用 `Mutex<Connection>` 而不是连接池：面板的 DB 操作是低频的
/// （登录、读配置、写审计），没有并发压力，池带来的复杂度和依赖不值得。
/// 真正需要并发的是 HTTP 层，那部分由 tokio 承担。
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

/// 事务内追加一条 Agent 消息并更新会话的 `updated_at`，返回新的消息 seq。
///
/// **不开启事务**：调用方必须已经处于 `BEGIN IMMEDIATE` 中。旧调用方用
/// [`Db::append_agent_message`] 的单语句包装，v1 的发送事务直接复用本函数，
/// 避免在外层事务里再开一个事务造成锁等待或非原子。
fn append_agent_message_in_tx(
    tx: &mut rusqlite::Transaction<'_>,
    session_id: &str,
    role: &str,
    content: &str,
    ts: i64,
) -> Result<i64> {
    if role != "user" && role != "assistant" {
        return Err(CoreError::Invalid(format!(
            "会话消息只允许 user 或 assistant，收到 `{role}`"
        )));
    }
    let seq: i64 = tx.query_row(
        "SELECT COALESCE(MAX(seq), 0) + 1 FROM agent_messages WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO agent_messages (session_id, seq, role, content, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![session_id, seq, role, content, ts],
    )?;
    // 级联删除由外键负责；这里只碰会话本身。
    let touched = tx.execute(
        "UPDATE agent_sessions SET updated_at = ?1 WHERE id = ?2",
        params![ts, session_id],
    )?;
    if touched == 0 {
        return Err(CoreError::Invalid("会话不存在".into()));
    }
    Ok(seq)
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        Self::reset_outdated(path)?;
        let conn = Connection::open(path)?;
        // 在 init 之前收紧：WAL/`-shm` 会在第一次写时按主库的权限创建，
        // 先改主库，附属文件才跟着是 0600。
        restrict_db_permissions(path);
        Self::init(conn)
    }

    /// 开发阶段没有迁移：版本不一致的库直接删除重建。
    fn reset_outdated(path: &Path) -> Result<()> {
        if !path.exists() {
            return Ok(());
        }
        let version: i32 = {
            let conn = Connection::open(path)?;
            conn.pragma_query_value(None, "user_version", |r| r.get(0))?
        };
        if version == 0 || version == SCHEMA_VERSION {
            return Ok(());
        }
        tracing::warn!(
            path = %path.display(),
            from = version,
            to = SCHEMA_VERSION,
            "数据库 schema 不一致，按开发阶段策略删除重建"
        );
        std::fs::remove_file(path)?;
        let base = path.to_string_lossy();
        let _ = std::fs::remove_file(format!("{base}-wal"));
        let _ = std::fs::remove_file(format!("{base}-shm"));
        Ok(())
    }

    /// 内存库。给测试用，也给「只想验一次 API 行为」的下游 crate 测试用——
    /// 因此不挂 `#[cfg(test)]`：跨 crate 的测试拿不到别的 crate 的 test 配置。
    pub fn open_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        // rusqlite 的连接缺省带 5 秒 busy timeout。两个进程同时打开同一个
        // 新库时，后到的一方要等前一方把 schema 建完；5 秒不够就会以
        // `database is locked` 直接退出。初始化只是几条 DDL，正常不会接近
        // 这个上限，超时说明确实另有进程长期占着写锁——那要给人话，而不是原文。
        conn.busy_timeout(INIT_LOCK_TIMEOUT)?;
        // `journal_mode = WAL` 本身也要拿锁（从 rollback 模式切过去要独占），
        // 并发首次打开时它会和另一方的初始化争锁。放在 busy timeout 之后，
        // 争锁失败的形态和其它初始化错误一起翻译。
        let result = (|| -> Result<()> {
            set_wal_with_retry(&conn)?;
            conn.pragma_update(None, "foreign_keys", "ON")?;
            conn.pragma_update(None, "synchronous", "NORMAL")?;
            initialize(&mut conn)
        })();
        // 这个连接随后就是面板整个生命周期使用的那一个（`Arc<Mutex<Connection>>`）。
        // INIT_LOCK_TIMEOUT 只该覆盖 init 这一段：初始化成功或失败都要把等待
        // 上限恢复成运行期的 5 秒，否则另一个进程占着写锁时，一次同步的数据库
        // 调用会卡住运行时线程最多 30 秒，期间还握着连接的 Mutex。
        // 先看初始化结果：失败时优先报初始化错误（恢复失败几乎不可能发生）。
        let restored = conn.busy_timeout(RUNTIME_BUSY_TIMEOUT);
        result.map_err(friendly_busy)?;
        restored?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.c()
    }

    fn c(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Invalid("数据库连接已损坏，请重启面板".into()))
    }

    // ---------- 用户 ----------

    pub fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        must_change: bool,
    ) -> Result<i64> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO users (username, password_hash, created_at, must_change_password)
             VALUES (?1, ?2, ?3, ?4)",
            params![username, password_hash, now(), must_change as i32],
        )?;
        let id = conn.last_insert_rowid();
        drop(conn);
        self.ensure_default_bot(id)?;
        Ok(id)
    }

    /// Username for audit/run ownership; the v1 worker only has the numeric id.
    pub fn username_by_id(&self, user_id: i64) -> Result<Option<String>> {
        Ok(self
            .c()?
            .query_row(
                "SELECT username FROM users WHERE id=?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn find_user(&self, username: &str) -> Result<Option<(User, String)>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, username, password_hash, created_at, last_login_at, must_change_password
             FROM users WHERE username = ?1",
            params![username],
            |r| {
                Ok((
                    User {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        created_at: r.get(3)?,
                        last_login_at: r.get(4)?,
                        must_change_password: r.get::<_, i32>(5)? != 0,
                    },
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn user_count(&self) -> Result<i64> {
        let conn = self.c()?;
        Ok(conn.query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0))?)
    }

    pub fn set_password(&self, user_id: i64, password_hash: &str, clear_flag: bool) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE users SET password_hash = ?1, must_change_password = ?2 WHERE id = ?3",
            params![password_hash, if clear_flag { 0 } else { 1 }, user_id],
        )?;
        Ok(())
    }

    pub fn touch_login(&self, user_id: i64) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE users SET last_login_at = ?1 WHERE id = ?2",
            params![now(), user_id],
        )?;
        Ok(())
    }

    // ---------- 会话 ----------

    pub fn create_session(
        &self,
        user_id: i64,
        token_hash: &str,
        ttl_secs: i64,
        ip: Option<&str>,
        user_agent: Option<&str>,
    ) -> Result<()> {
        let conn = self.c()?;
        let ts = now();
        conn.execute(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at, ip, user_agent)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![token_hash, user_id, ts, ts + ttl_secs, ip, user_agent],
        )?;
        Ok(())
    }

    /// 是否存在创建时间严格晚于 `since` 的会话。
    ///
    /// 只做是/否判断，不返回会话内容、不读取口令材料。用于 SSH 访问变更的
    /// 防自锁回滚（ADR-057）：变更后有人成功登录面板即视为确认。
    /// 严格大于：触发变更的管理员会话创建于记录之前，不能被算成新登录。
    pub fn has_session_since(&self, since: i64) -> Result<bool> {
        let conn = self.c()?;
        let exists: i64 = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE created_at > ?1)",
            params![since],
            |r| r.get(0),
        )?;
        Ok(exists != 0)
    }

    /// 校验会话。返回 None 表示不存在、绝对过期或空闲超时。
    /// `idle_secs` 为 0 表示关闭空闲超时；负数或超过 168 小时按缺省 12 小时处理。
    pub fn session_identity(&self, token_hash: &str, idle_secs: i64) -> Result<Option<Identity>> {
        Ok(match self.session_status(token_hash, idle_secs)? {
            SessionValidity::Valid(identity) => Some(identity),
            _ => None,
        })
    }

    /// 带原因的会话校验。鉴权层用它把「空闲超时」与「未登录/绝对过期」区分开，
    /// 401 才能给用户一句能看懂的话。
    ///
    /// 空闲判定用 `COALESCE(NULLIF(last_seen_at,0), created_at)`：新建会话在第一次
    /// 写 `last_seen_at` 之前，以创建时间起算。判定是严格的「已超过」：
    /// 恰好空闲满 `idle_secs` 即失效。
    pub fn session_status(&self, token_hash: &str, idle_secs: i64) -> Result<SessionValidity> {
        let conn = self.c()?;
        let row = conn
            .query_row(
                "SELECT u.id, u.username, u.must_change_password,
                        s.created_at, s.last_seen_at, s.expires_at
                 FROM sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token_hash = ?1",
                params![token_hash],
                |r| {
                    Ok((
                        Identity {
                            user_id: r.get(0)?,
                            username: r.get(1)?,
                            must_change_password: r.get::<_, i32>(2)? != 0,
                        },
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, i64>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((identity, created_at, last_seen_at, expires_at)) = row else {
            return Ok(SessionValidity::Missing);
        };

        let ts = now();
        // 绝对 TTL 先判：7 天到了就是到了，空闲超时开没开都一样。
        if expires_at <= ts {
            return Ok(SessionValidity::Expired);
        }

        let idle = if !(0..=MAX_SESSION_IDLE_SECS).contains(&idle_secs) {
            DEFAULT_SESSION_IDLE_SECS
        } else {
            idle_secs
        };
        if idle > 0 {
            let last = if last_seen_at == 0 {
                created_at
            } else {
                last_seen_at
            };
            if last <= ts.saturating_sub(idle) {
                return Ok(SessionValidity::IdleTimeout);
            }
        }
        Ok(SessionValidity::Valid(identity))
    }

    /// 测试用：直接改写一条会话的时间戳。生产请求路径不调用它；
    /// 跨 crate 的测试（`zaobot-server`）也需要构造「已空闲很久」的会话。
    #[doc(hidden)]
    pub fn set_session_times_for_test(
        &self,
        token_hash: &str,
        created_at: i64,
        last_seen_at: i64,
        expires_at: i64,
    ) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE sessions
             SET created_at = ?1, last_seen_at = ?2, expires_at = ?3
             WHERE token_hash = ?4",
            params![created_at, last_seen_at, expires_at, token_hash],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, token_hash: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "DELETE FROM sessions WHERE token_hash = ?1",
            params![token_hash],
        )?;
        Ok(())
    }

    /// 改密后踢掉该用户的所有会话。
    pub fn delete_user_sessions(&self, user_id: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![user_id])?)
    }

    pub fn purge_expired_sessions(&self) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute(
            "DELETE FROM sessions WHERE expires_at <= ?1",
            params![now()],
        )?)
    }

    /// 当前用户的会话，最近创建的在前。`last_seen_at` 为 0 表示自创建后
    /// 还没有触发过「每小时最多一次」的更新。
    pub fn list_sessions(&self, user_id: i64) -> Result<Vec<SessionRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT token_hash, created_at, last_seen_at, ip, user_agent
             FROM sessions
             WHERE user_id = ?1 AND expires_at > ?2
             ORDER BY created_at DESC, token_hash ASC",
        )?;
        let rows = stmt.query_map(params![user_id, now()], |r| {
            Ok(SessionRow {
                token_hash: r.get(0)?,
                created_at: r.get(1)?,
                last_seen_at: r.get(2)?,
                ip: r.get(3)?,
                user_agent: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 按 token 哈希前 8 位删除**该用户自己的**一条会话。
    /// 返回 false 表示这个前缀在他名下不存在（别人的 id 同样按不存在处理）。
    ///
    /// 32 bit 前缀在单用户几条会话的规模下碰撞概率可以忽略；万一碰撞，
    /// 同一前缀的多条会一起失效——用户重新登录即可，后果有界。
    pub fn delete_session_by_prefix(&self, user_id: i64, prefix: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "DELETE FROM sessions
             WHERE user_id = ?1 AND substr(token_hash, 1, 8) = ?2",
            params![user_id, prefix],
        )?;
        Ok(n > 0)
    }

    /// 踢掉该用户除 `keep_token_hash` 之外的全部会话，返回踢掉几条。
    pub fn delete_other_sessions(&self, user_id: i64, keep_token_hash: &str) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND token_hash <> ?2",
            params![user_id, keep_token_hash],
        )?)
    }

    /// 鉴权成功时更新最后活动时间，但同一会话每小时最多写一次。
    ///
    /// 判断与写入是**同一条 UPDATE**：并发请求不会各自读到旧值后都去写。
    /// 返回是否真的写了。调用方写失败只 warn，不影响请求。
    pub fn touch_last_seen(&self, token_hash: &str, min_interval_secs: i64) -> Result<bool> {
        let conn = self.c()?;
        let ts = now();
        let n = conn.execute(
            "UPDATE sessions SET last_seen_at = ?1
             WHERE token_hash = ?2 AND expires_at > ?1 AND ?1 - last_seen_at >= ?3",
            params![ts, token_hash, min_interval_secs],
        )?;
        Ok(n > 0)
    }

    // ---------- 第一方客户端设备 / 配对 / token（ZAO-03A） ----------

    /// 浏览器创建一次性配对。`code_hash` 是配对码明文的 SHA-256 hex；
    /// 创建时 `claim_secret_hash` 必须为 NULL，claim 成功时才原子写入。
    pub fn create_client_pairing(
        &self,
        id: &str,
        user_id: i64,
        name: &str,
        code_hash: &str,
        now: i64,
        expires_at: i64,
    ) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO client_pairings
                (id,user_id,name,code_hash,claim_secret_hash,claim_attempts,
                 exchange_attempts,status,created_at,expires_at)
             VALUES (?1,?2,?3,?4,NULL,0,0,'pending',?5,?6)",
            params![id, user_id, name, code_hash, now, expires_at],
        )?;
        Ok(())
    }

    /// 用户最近的配对记录。不删除行：过期/拒绝/消费都保留可追踪状态。
    pub fn list_client_pairings(&self, user_id: i64, limit: u32) -> Result<Vec<ClientPairingRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings
             WHERE user_id = ?1 ORDER BY created_at DESC, id DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![user_id, limit], map_client_pairing)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_client_pairing(&self, user_id: i64, id: &str) -> Result<Option<ClientPairingRow>> {
        let conn = self.c()?;
        conn.query_row(
            &format!(
                "SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings
                 WHERE id = ?1 AND user_id = ?2"
            ),
            params![id, user_id],
            map_client_pairing,
        )
        .optional()
        .map_err(Into::into)
    }

    /// 惰性过期：只把 pending/claimed/approved 且 `expires_at <= now` 的行
    /// 置 expired，返回 `(id, user_id)` 供调用方写审计。不删除任何行。
    /// `user_id` 为 `None` 时处理全库（status 轮询用）。
    pub fn expire_client_pairings(
        &self,
        user_id: Option<i64>,
        now: i64,
    ) -> Result<Vec<(String, i64)>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids: Vec<(String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT id,user_id FROM client_pairings
                 WHERE (?1 IS NULL OR user_id = ?1)
                   AND status IN ('pending','claimed','approved') AND expires_at <= ?2",
            )?;
            let rows = stmt.query_map(params![user_id, now], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        if !ids.is_empty() {
            tx.execute(
                "UPDATE client_pairings SET status='expired'
                 WHERE (?1 IS NULL OR user_id = ?1)
                   AND status IN ('pending','claimed','approved') AND expires_at <= ?2",
                params![user_id, now],
            )?;
        }
        tx.commit()?;
        Ok(ids)
    }

    /// 浏览器拒绝配对。只允许 pending/claimed；已批准/已消费/已拒绝/已过期
    /// 返回 false（路由层映射为稳定的 pairing_invalid）。
    pub fn reject_client_pairing(&self, user_id: i64, id: &str, now: i64) -> Result<bool> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM client_pairings WHERE id=?1 AND user_id=?2",
                params![id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(status) = status else {
            return Ok(false);
        };
        let rejected = if status == "pending" || status == "claimed" {
            tx.execute(
                "UPDATE client_pairings SET status='rejected' WHERE id=?1 AND user_id=?2",
                params![id, user_id],
            )?;
            true
        } else {
            false
        };
        let _ = now;
        tx.commit()?;
        Ok(rejected)
    }

    /// 客户端 claim：配对码 → claim secret。单个 `BEGIN IMMEDIATE` 事务内
    /// 完成限次递增、过期判定、pending device 创建/复用与状态迁移。
    ///
    /// 同一 `(user_id, install_id)` 只继承 **pending** 设备；active 或 revoked
    /// 一律拒绝，撤销后必须换新 install_id。pending 设备没有 token，不能认证。
    #[allow(clippy::too_many_arguments)]
    pub fn claim_client_pairing(
        &self,
        pairing_id: &str,
        code_hash: &str,
        now: i64,
        ip: &str,
        new_device_id: &str,
        claim_secret_hash: &str,
        install_id: &str,
        public_key: &[u8],
        device_name: &str,
        platform: &str,
        client_version: &str,
        public_key_fingerprint: &str,
    ) -> Result<ClientPairingClaimOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pairing = tx
            .query_row(
                &format!("SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings WHERE code_hash=?1"),
                params![code_hash],
                map_client_pairing,
            )
            .optional()?;
        let Some(pairing) = pairing else {
            return Ok(ClientPairingClaimOutcome::Invalid);
        };
        if pairing.id != pairing_id {
            return Ok(ClientPairingClaimOutcome::Invalid);
        }
        if pairing.claim_attempts >= 5 {
            return Ok(ClientPairingClaimOutcome::RateLimited);
        }
        // 每次尝试（含成功）都先递增并提交；不能依赖审计行计数。
        tx.execute(
            "UPDATE client_pairings SET claim_attempts = claim_attempts + 1 WHERE id=?1",
            params![pairing.id],
        )?;

        if pairing.status != "pending" || pairing.expires_at <= now {
            if pairing.status == "pending" && pairing.expires_at <= now {
                tx.execute(
                    "UPDATE client_pairings SET status='expired' WHERE id=?1",
                    params![pairing.id],
                )?;
                audit_in_tx(
                    &tx,
                    now,
                    Some(pairing.user_id),
                    None,
                    Some(ip),
                    "device_pairing_expired",
                    Some(&format!("pairing={}", pairing.id)),
                )?;
            }
            tx.commit()?;
            return Ok(ClientPairingClaimOutcome::Invalid);
        }

        let username: String = tx.query_row(
            "SELECT username FROM users WHERE id=?1",
            params![pairing.user_id],
            |r| r.get(0),
        )?;

        let existing = tx
            .query_row(
                "SELECT id,status FROM client_devices WHERE user_id=?1 AND install_id=?2",
                params![pairing.user_id, install_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        let device_id = match existing {
            None => {
                tx.execute(
                    "INSERT INTO client_devices
                        (id,user_id,name,platform,client_version,install_id,public_key,
                         public_key_fingerprint,scopes_json,status,created_at,approved_at)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,'[\"bot.chat\"]','pending',?9,?9)",
                    params![
                        new_device_id,
                        pairing.user_id,
                        device_name,
                        platform,
                        client_version,
                        install_id,
                        public_key,
                        public_key_fingerprint,
                        now
                    ],
                )?;
                new_device_id.to_string()
            }
            Some((id, status)) if status == "pending" => {
                // 放弃过的 pending 安装可以重新配对；不覆盖 active/revoked。
                tx.execute(
                    "UPDATE client_devices
                     SET name=?1, platform=?2, client_version=?3, public_key=?4,
                         public_key_fingerprint=?5, approved_at=?6
                     WHERE id=?7",
                    params![
                        device_name,
                        platform,
                        client_version,
                        public_key,
                        public_key_fingerprint,
                        now,
                        id
                    ],
                )?;
                id
            }
            Some(_) => {
                tx.commit()?;
                return Ok(ClientPairingClaimOutcome::Invalid);
            }
        };

        tx.execute(
            "UPDATE client_pairings
             SET status='claimed', claim_secret_hash=?1, device_id=?2, public_key=?3,
                 device_name=?4, platform=?5, client_version=?6, install_id=?7
             WHERE id=?8",
            params![
                claim_secret_hash,
                device_id,
                public_key,
                device_name,
                platform,
                client_version,
                install_id,
                pairing.id
            ],
        )?;
        audit_in_tx(
            &tx,
            now,
            Some(pairing.user_id),
            Some(&username),
            Some(ip),
            "device_pairing_claimed",
            Some(&format!("pairing={} device={device_id}", pairing.id)),
        )?;
        let updated = tx.query_row(
            &format!("SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings WHERE id=?1"),
            params![pairing.id],
            map_client_pairing,
        )?;
        tx.commit()?;
        Ok(ClientPairingClaimOutcome::Claimed(Box::new(updated)))
    }

    /// status 轮询的 secret 校验。错误的 secret 计入持久 `claim_attempts`；
    /// 正确 secret 不递增。达到上限返回 RateLimited。
    pub fn verify_client_pairing_secret(
        &self,
        pairing_id: &str,
        claim_secret_hash: &str,
        now: i64,
    ) -> Result<ClientPairingVerifyOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pairing = tx
            .query_row(
                &format!("SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings WHERE id=?1"),
                params![pairing_id],
                map_client_pairing,
            )
            .optional()?;
        let Some(pairing) = pairing else {
            return Ok(ClientPairingVerifyOutcome::Invalid);
        };
        if pairing.claim_attempts >= 5 {
            return Ok(ClientPairingVerifyOutcome::RateLimited);
        }
        match pairing.claim_secret_hash.as_deref() {
            Some(stored) if stored == claim_secret_hash => {
                if matches!(pairing.status.as_str(), "pending" | "claimed" | "approved")
                    && pairing.expires_at <= now
                {
                    tx.execute(
                        "UPDATE client_pairings SET status='expired' WHERE id=?1",
                        params![pairing_id],
                    )?;
                    let username: String = tx.query_row(
                        "SELECT username FROM users WHERE id=?1",
                        params![pairing.user_id],
                        |r| r.get(0),
                    )?;
                    audit_in_tx(
                        &tx,
                        now,
                        Some(pairing.user_id),
                        Some(&username),
                        None,
                        "device_pairing_expired",
                        Some(&format!("pairing={pairing_id}")),
                    )?;
                    let updated = tx.query_row(
                        &format!(
                            "SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings WHERE id=?1"
                        ),
                        params![pairing_id],
                        map_client_pairing,
                    )?;
                    tx.commit()?;
                    return Ok(ClientPairingVerifyOutcome::Valid(Box::new(updated)));
                }
                Ok(ClientPairingVerifyOutcome::Valid(Box::new(pairing)))
            }
            _ => {
                tx.execute(
                    "UPDATE client_pairings SET claim_attempts = claim_attempts + 1 WHERE id=?1",
                    params![pairing_id],
                )?;
                tx.commit()?;
                Ok(ClientPairingVerifyOutcome::Invalid)
            }
        }
    }

    /// 管理员批准：claimed + pending device → approved，并写入 challenge 哈希。
    /// challenge 明文由 server 依据 `claim_secret_hash + approved_at + expiry`
    /// 确定性推导，因此状态轮询可以重复取回同一明文，而库里只有哈希。
    pub fn approve_client_pairing(
        &self,
        user_id: i64,
        pairing_id: &str,
        now: i64,
        challenge: &str,
        challenge_expires_at: i64,
    ) -> Result<ClientPairingApproveOutcome> {
        if challenge.is_empty() || challenge_expires_at <= now {
            return Ok(ClientPairingApproveOutcome::Invalid);
        }
        let challenge_hash = crate::auth::hash_token(challenge);
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pairing = tx
            .query_row(
                &format!(
                    "SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings
                     WHERE id=?1 AND user_id=?2"
                ),
                params![pairing_id, user_id],
                map_client_pairing,
            )
            .optional()?;
        let Some(pairing) = pairing else {
            return Ok(ClientPairingApproveOutcome::Invalid);
        };
        let Some(device_id) = pairing.device_id.clone() else {
            return Ok(ClientPairingApproveOutcome::Invalid);
        };

        // 已过期的 claimed/approved 不能再批准或续 challenge；惰性置 expired
        // 并留下审计（approve 没有 IP，只记 pairing id）。
        if matches!(pairing.status.as_str(), "claimed" | "approved") && pairing.expires_at <= now {
            tx.execute(
                "UPDATE client_pairings SET status='expired' WHERE id=?1",
                params![pairing_id],
            )?;
            let username: String = tx.query_row(
                "SELECT username FROM users WHERE id=?1",
                params![pairing.user_id],
                |r| r.get(0),
            )?;
            audit_in_tx(
                &tx,
                now,
                Some(pairing.user_id),
                Some(&username),
                None,
                "device_pairing_expired",
                Some(&format!("pairing={pairing_id}")),
            )?;
            tx.commit()?;
            return Ok(ClientPairingApproveOutcome::Invalid);
        }

        if pairing.status == "approved" {
            let still_valid = pairing.exchange_challenge_hash.is_some()
                && pairing
                    .exchange_challenge_expires_at
                    .is_some_and(|exp| exp > now);
            if still_valid {
                tx.commit()?;
                return Ok(ClientPairingApproveOutcome::Approved {
                    pairing_id: pairing.id,
                    device_id,
                });
            }
            // 批准已存在但 challenge 过期：重新生成（仅更新哈希与时间）。
            tx.execute(
                "UPDATE client_pairings
                 SET approved_at=?1, exchange_challenge_hash=?2,
                     exchange_challenge_expires_at=?3, exchange_attempts=0
                 WHERE id=?4",
                params![now, challenge_hash, challenge_expires_at, pairing_id],
            )?;
            tx.commit()?;
            return Ok(ClientPairingApproveOutcome::Approved {
                pairing_id: pairing.id,
                device_id,
            });
        }

        if pairing.status != "claimed" {
            tx.commit()?;
            return Ok(ClientPairingApproveOutcome::Invalid);
        }
        let Some(claim_secret_hash) = pairing.claim_secret_hash.clone() else {
            return Ok(ClientPairingApproveOutcome::Invalid);
        };
        let Some(public_key) = pairing.public_key.clone() else {
            return Ok(ClientPairingApproveOutcome::Invalid);
        };
        if claim_secret_hash.is_empty() || public_key.len() != 32 {
            return Ok(ClientPairingApproveOutcome::Invalid);
        }
        let device = tx
            .query_row(
                "SELECT status,user_id,public_key,install_id FROM client_devices WHERE id=?1",
                params![device_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((status, device_user, device_key, device_install)) = device else {
            return Ok(ClientPairingApproveOutcome::Invalid);
        };
        if status != "pending"
            || device_user != pairing.user_id
            || device_key != public_key
            || pairing.install_id.as_deref() != Some(device_install.as_str())
        {
            return Ok(ClientPairingApproveOutcome::Invalid);
        }

        tx.execute(
            "UPDATE client_pairings
             SET status='approved', approved_at=?1, approved_by_user_id=?2,
                 exchange_challenge_hash=?3, exchange_challenge_expires_at=?4,
                 exchange_attempts=0
             WHERE id=?5",
            params![
                now,
                user_id,
                challenge_hash,
                challenge_expires_at,
                pairing_id
            ],
        )?;
        tx.commit()?;
        Ok(ClientPairingApproveOutcome::Approved {
            pairing_id: pairing.id,
            device_id,
        })
    }

    /// exchange：校验 header secret 哈希、提交的 challenge 哈希/过期与
    /// Ed25519 proof 后，原子消费 challenge、把 device 置 active 并签发首对
    /// token。任何失败都不消费 challenge、不签发 token；并发只有一个成功。
    #[allow(clippy::too_many_arguments)]
    pub fn exchange_client_pairing<F>(
        &self,
        pairing_id: &str,
        claim_secret_hash: &str,
        challenge: &str,
        now: i64,
        ip: &str,
        family_id: &str,
        access: &NewClientDeviceToken,
        refresh: &NewClientDeviceToken,
        verify_proof: F,
    ) -> Result<ClientPairingExchangeOutcome>
    where
        F: FnOnce(&[u8], &str) -> bool,
    {
        if challenge.is_empty() {
            return Ok(ClientPairingExchangeOutcome::Invalid);
        }
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pairing = tx
            .query_row(
                &format!("SELECT {CLIENT_PAIRING_COLUMNS} FROM client_pairings WHERE id=?1"),
                params![pairing_id],
                map_client_pairing,
            )
            .optional()?;
        let Some(pairing) = pairing else {
            return Ok(ClientPairingExchangeOutcome::Invalid);
        };
        if pairing.exchange_attempts >= 5 {
            return Ok(ClientPairingExchangeOutcome::RateLimited);
        }
        // 每次 exchange 尝试（含成功/失败）持久递增。
        tx.execute(
            "UPDATE client_pairings SET exchange_attempts = exchange_attempts + 1 WHERE id=?1",
            params![pairing_id],
        )?;

        let challenge_hash = crate::auth::hash_token(challenge);
        let valid = pairing.claim_secret_hash.as_deref() == Some(claim_secret_hash)
            && pairing.status == "approved"
            && pairing.expires_at > now
            && pairing.exchange_challenge_hash.as_deref() == Some(challenge_hash.as_str())
            && pairing
                .exchange_challenge_expires_at
                .is_some_and(|exp| exp > now);
        if !valid {
            if pairing.status == "approved" && pairing.expires_at <= now {
                tx.execute(
                    "UPDATE client_pairings SET status='expired' WHERE id=?1",
                    params![pairing_id],
                )?;
                let username: String = tx.query_row(
                    "SELECT username FROM users WHERE id=?1",
                    params![pairing.user_id],
                    |r| r.get(0),
                )?;
                audit_in_tx(
                    &tx,
                    now,
                    Some(pairing.user_id),
                    Some(&username),
                    Some(ip),
                    "device_pairing_expired",
                    Some(&format!("pairing={pairing_id}")),
                )?;
            }
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        }

        let Some(device_id) = pairing.device_id.clone() else {
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        };
        let Some(pairing_key) = pairing.public_key.clone() else {
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        };
        let device = tx
            .query_row(
                "SELECT status,user_id,public_key,install_id FROM client_devices WHERE id=?1",
                params![device_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((device_status, device_user, device_key, device_install)) = device else {
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        };
        let username: String = tx.query_row(
            "SELECT username FROM users WHERE id=?1",
            params![pairing.user_id],
            |r| r.get(0),
        )?;
        if device_status != "pending"
            || device_user != pairing.user_id
            || device_key != pairing_key
            || pairing.install_id.as_deref() != Some(device_install.as_str())
        {
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        }

        let message = format!("ZAO-DEVICE-EXCHANGE\n{}\n{}", pairing.id, challenge);
        if !verify_proof(&pairing_key, &message) {
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        }

        if access.kind != "access"
            || refresh.kind != "refresh"
            || access.issued_at > now
            || refresh.issued_at > now
            || access.expires_at <= now
            || refresh.expires_at <= now
        {
            tx.commit()?;
            return Ok(ClientPairingExchangeOutcome::Invalid);
        }
        // 消费 pairing；保留 challenge 哈希以满足 schema 的 consumed CHECK。
        tx.execute(
            "UPDATE client_pairings SET status='consumed', consumed_at=?1 WHERE id=?2",
            params![now, pairing_id],
        )?;
        tx.execute(
            "UPDATE client_devices SET status='active', last_seen_at=?1 WHERE id=?2",
            params![now, device_id],
        )?;
        insert_client_token(&tx, &device_id, pairing.user_id, family_id, 0, access)?;
        insert_client_token(&tx, &device_id, pairing.user_id, family_id, 0, refresh)?;
        audit_in_tx(
            &tx,
            now,
            Some(pairing.user_id),
            Some(&username),
            Some(ip),
            "device_pairing_exchanged",
            Some(&format!("pairing={} device={device_id}", pairing.id)),
        )?;
        audit_in_tx(
            &tx,
            now,
            Some(pairing.user_id),
            Some(&username),
            Some(ip),
            "device_login",
            Some(&format!("device={device_id}")),
        )?;
        tx.commit()?;
        Ok(ClientPairingExchangeOutcome::Exchanged { device_id })
    }

    /// 每请求都查库的 access 认证。必须 token 与 device 同时有效：
    /// device active、token 未过期/未撤销、user 未停用、scope 交集非空。
    /// 撤销设备后下一次请求立即失效，没有跨请求缓存。
    pub fn authenticate_client_access(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<ClientAccessOutcome> {
        let conn = self.c()?;
        let row = conn
            .query_row(
                "SELECT t.user_id,t.device_id,t.kind,t.expires_at,t.revoked_at,
                        t.scopes_json,d.status,d.name,d.scopes_json,d.user_id,
                        u.username
                 FROM client_device_tokens t
                 JOIN client_devices d ON d.id = t.device_id
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token_hash = ?1",
                params![token_hash],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, i64>(9)?,
                        r.get::<_, String>(10)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            token_user,
            device_id,
            kind,
            expires_at,
            token_revoked_at,
            token_scopes_raw,
            device_status,
            device_name,
            device_scopes_raw,
            device_user,
            username,
        )) = row
        else {
            return Ok(ClientAccessOutcome::Invalid);
        };
        if device_status == "revoked" {
            return Ok(ClientAccessOutcome::Revoked);
        }
        if kind != "access"
            || token_user != device_user
            || device_status != "active"
            || token_revoked_at.is_some()
            || expires_at <= now
        {
            return Ok(ClientAccessOutcome::Invalid);
        }
        let token_scopes = parse_client_scopes(&token_scopes_raw);
        let device_scopes = parse_client_scopes(&device_scopes_raw);
        let scopes: Vec<String> = token_scopes
            .into_iter()
            .filter(|s| scope_list_contains(&device_scopes, s))
            .collect();
        // last_seen 只做节流更新；失败不影响已通过的认证。
        if let Err(e) = conn.execute(
            "UPDATE client_devices SET last_seen_at=?1
             WHERE id=?2 AND (last_seen_at IS NULL OR last_seen_at <= ?3)",
            params![now, device_id, now - 60],
        ) {
            tracing::warn!(error = %e, "更新设备最后使用时间失败");
        }
        Ok(ClientAccessOutcome::Valid(ClientAccessIdentity {
            user_id: token_user,
            username,
            device_id,
            device_name,
            scopes,
        }))
    }

    /// refresh 轮换。`used_at` / `replaced_by_token_id` 非空一律视为重用，
    /// 即使新 token 已过期也不跳过：同一事务撤销设备全部 token、置 device
    /// revoked 并写 `device_refresh_reuse`，提交后才返回 Reused。
    pub fn refresh_client_device_token(
        &self,
        refresh_token_hash: &str,
        now: i64,
        ip: &str,
        access: &NewClientDeviceToken,
        refresh: &NewClientDeviceToken,
    ) -> Result<ClientRefreshOutcome> {
        let max_lifetime = CLIENT_REFRESH_MAX_LIFETIME_SECS;
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let token = tx
            .query_row(
                &format!(
                    "SELECT {CLIENT_DEVICE_TOKEN_COLUMNS} FROM client_device_tokens
                     WHERE token_hash=?1"
                ),
                params![refresh_token_hash],
                map_client_device_token,
            )
            .optional()?;
        let Some(token) = token else {
            return Ok(ClientRefreshOutcome::Invalid);
        };

        if token.used_at.is_some() || token.replaced_by_token_id.is_some() {
            let username: String = tx.query_row(
                "SELECT username FROM users WHERE id=?1",
                params![token.user_id],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE client_devices
                 SET status='revoked', revoked_at=COALESCE(revoked_at,?1),
                     revoke_reason=COALESCE(revoke_reason,'refresh_reuse_detected')
                 WHERE id=?2",
                params![now, token.device_id],
            )?;
            tx.execute(
                "UPDATE client_device_tokens
                 SET revoked_at=COALESCE(revoked_at,?1),
                     revoke_reason=CASE WHEN revoke_reason IS NULL
                                        THEN 'refresh_reuse_detected' ELSE revoke_reason END
                 WHERE device_id=?2",
                params![now, token.device_id],
            )?;
            audit_in_tx(
                &tx,
                now,
                Some(token.user_id),
                Some(&username),
                Some(ip),
                "device_refresh_reuse",
                Some(&format!(
                    "device={} token={} reason=refresh_reuse_detected",
                    token.device_id, token.id
                )),
            )?;
            audit_in_tx(
                &tx,
                now,
                Some(token.user_id),
                Some(&username),
                Some(ip),
                "device_revoked",
                Some(&format!(
                    "device={} reason=refresh_reuse_detected",
                    token.device_id
                )),
            )?;
            tx.commit()?;
            return Ok(ClientRefreshOutcome::Reused);
        }

        if token.kind != "refresh" || token.revoked_at.is_some() || token.expires_at <= now {
            return Ok(ClientRefreshOutcome::Invalid);
        }
        let device = tx
            .query_row(
                "SELECT status,user_id,scopes_json FROM client_devices WHERE id=?1",
                params![token.device_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((device_status, device_user, device_scopes_raw)) = device else {
            return Ok(ClientRefreshOutcome::Invalid);
        };
        let username: String = tx.query_row(
            "SELECT username FROM users WHERE id=?1",
            params![token.user_id],
            |r| r.get(0),
        )?;
        let token_scopes = parse_client_scopes(&token.scopes_json);
        let device_scopes = parse_client_scopes(&device_scopes_raw);
        let inter: Vec<String> = token_scopes
            .into_iter()
            .filter(|s| scope_list_contains(&device_scopes, s))
            .collect();
        if device_status != "active"
            || device_user != token.user_id
            || !scope_list_contains(&inter, "bot.chat")
        {
            return Ok(ClientRefreshOutcome::Invalid);
        }
        let family_start: i64 = tx
            .query_row(
                "SELECT MIN(issued_at) FROM client_device_tokens WHERE family_id=?1",
                params![token.family_id],
                |r| r.get::<_, Option<i64>>(0),
            )?
            .unwrap_or(token.issued_at);
        let capped_refresh_expiry = refresh
            .expires_at
            .min(family_start.saturating_add(max_lifetime));
        if capped_refresh_expiry <= now {
            return Ok(ClientRefreshOutcome::Invalid);
        }
        if access.kind != "access" || refresh.kind != "refresh" {
            return Ok(ClientRefreshOutcome::Invalid);
        }
        let generation = token.generation.saturating_add(1);
        let mut new_refresh = refresh.clone();
        new_refresh.expires_at = capped_refresh_expiry;

        // 先插入新 refresh，再让旧行引用它：`replaced_by_token_id` 是立即
        // 检查的外键，顺序反过来会在 UPDATE 那一刻违反约束。
        insert_client_token(
            &tx,
            &token.device_id,
            token.user_id,
            &token.family_id,
            generation,
            &new_refresh,
        )?;
        tx.execute(
            "UPDATE client_device_tokens
             SET used_at=?1, revoked_at=?1, revoke_reason='rotated',
                 replaced_by_token_id=?2
             WHERE id=?3",
            params![now, refresh.id, token.id],
        )?;
        insert_client_token(
            &tx,
            &token.device_id,
            token.user_id,
            &token.family_id,
            generation,
            access,
        )?;
        tx.execute(
            "UPDATE client_devices SET last_seen_at=?1 WHERE id=?2",
            params![now, token.device_id],
        )?;
        audit_in_tx(
            &tx,
            now,
            Some(token.user_id),
            Some(&username),
            Some(ip),
            "device_refresh",
            Some(&format!(
                "device={} generation={generation}",
                token.device_id
            )),
        )?;
        tx.commit()?;
        Ok(ClientRefreshOutcome::Rotated {
            device_id: token.device_id,
            refresh_expires_at: capped_refresh_expiry,
        })
    }

    pub fn list_client_devices(&self, user_id: i64) -> Result<Vec<ClientDeviceRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {CLIENT_DEVICE_COLUMNS} FROM client_devices
             WHERE user_id=?1 ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map(params![user_id], map_client_device)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 浏览器撤销单台设备。只接受同一 user 的 device id；撤销整个设备与
    /// 全部 token，重复调用幂等。
    pub fn revoke_client_device(
        &self,
        user_id: i64,
        device_id: &str,
        now: i64,
        reason: &str,
    ) -> Result<ClientDeviceRevokeOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM client_devices WHERE id=?1 AND user_id=?2",
                params![device_id, user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(status) = status else {
            return Ok(ClientDeviceRevokeOutcome::Invalid);
        };
        let already = status == "revoked";
        tx.execute(
            "UPDATE client_devices
             SET status='revoked', revoked_at=COALESCE(revoked_at,?1),
                 revoked_by_user_id=COALESCE(revoked_by_user_id,?2),
                 revoke_reason=COALESCE(revoke_reason,?3)
             WHERE id=?4",
            params![now, user_id, reason, device_id],
        )?;
        tx.execute(
            "UPDATE client_device_tokens
             SET revoked_at=COALESCE(revoked_at,?1),
                 revoke_reason=CASE WHEN revoke_reason IS NULL THEN ?2 ELSE revoke_reason END
             WHERE device_id=?3",
            params![now, reason, device_id],
        )?;
        tx.commit()?;
        Ok(if already {
            ClientDeviceRevokeOutcome::AlreadyRevoked
        } else {
            ClientDeviceRevokeOutcome::Revoked
        })
    }

    /// 设备自己撤销：Bearer access 或 refresh。已撤销设备幂等返回
    /// AlreadyRevoked；过期/撤销的 token 不能授权撤销。不读取任何 body。
    pub fn revoke_client_device_by_token(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<ClientDeviceRevokeOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT t.id,t.device_id,t.user_id,t.kind,t.expires_at,t.revoked_at,
                        t.used_at,d.status
                 FROM client_device_tokens t
                 JOIN client_devices d ON d.id=t.device_id
                 WHERE t.token_hash=?1",
                params![token_hash],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<i64>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, String>(7)?,
                    ))
                },
            )
            .optional()?;
        let Some((_token_id, device_id, user_id, kind, expires_at, revoked_at, used_at, status)) =
            row
        else {
            return Ok(ClientDeviceRevokeOutcome::Invalid);
        };
        let already = status == "revoked";
        if !already {
            if revoked_at.is_some() || expires_at <= now {
                return Ok(ClientDeviceRevokeOutcome::Invalid);
            }
            if kind == "refresh" && used_at.is_some() {
                return Ok(ClientDeviceRevokeOutcome::Invalid);
            }
        }
        tx.execute(
            "UPDATE client_devices
             SET status='revoked', revoked_at=COALESCE(revoked_at,?1),
                 revoked_by_user_id=COALESCE(revoked_by_user_id,?2),
                 revoke_reason=COALESCE(revoke_reason,'user_revoked')
             WHERE id=?3",
            params![now, user_id, device_id],
        )?;
        tx.execute(
            "UPDATE client_device_tokens
             SET revoked_at=COALESCE(revoked_at,?1),
                 revoke_reason=CASE WHEN revoke_reason IS NULL THEN 'user_revoked'
                                    ELSE revoke_reason END
             WHERE device_id=?2",
            params![now, device_id],
        )?;
        tx.commit()?;
        Ok(if already {
            ClientDeviceRevokeOutcome::AlreadyRevoked
        } else {
            ClientDeviceRevokeOutcome::Revoked
        })
    }

    /// 改密时撤销该用户全部设备与 token。保留行用于审计，不删除责任记录。
    /// 返回状态由非 revoked 变为 revoked 的设备数。
    pub fn revoke_client_devices_for_user(
        &self,
        user_id: i64,
        now: i64,
        reason: &str,
    ) -> Result<usize> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE client_devices
             SET status='revoked', revoked_at=COALESCE(revoked_at,?1),
                 revoke_reason=CASE WHEN revoke_reason IS NULL THEN ?2 ELSE revoke_reason END
             WHERE user_id=?3 AND status != 'revoked'",
            params![now, reason, user_id],
        )?;
        tx.execute(
            "UPDATE client_device_tokens
             SET revoked_at=COALESCE(revoked_at,?1),
                 revoke_reason=CASE WHEN revoke_reason IS NULL THEN ?2 ELSE revoke_reason END
             WHERE user_id=?3 AND revoked_at IS NULL",
            params![now, reason, user_id],
        )?;
        tx.commit()?;
        Ok(changed)
    }

    // ---------- TOTP ----------

    pub fn totp_state(&self, user_id: i64) -> Result<Option<TotpState>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT totp_secret_enc, totp_enabled, totp_recovery_hashes
             FROM users WHERE id = ?1",
            params![user_id],
            |r| {
                let raw: Option<String> = r.get(2)?;
                Ok(TotpState {
                    secret_enc: r.get(0)?,
                    enabled: r.get::<_, i32>(1)? != 0,
                    recovery_hashes: parse_recovery_hashes(raw.as_deref()),
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// 写入（或覆盖）尚未启用的密钥。`enabled` 保持原值——调用方已确认它为 0。
    pub fn set_totp_secret(&self, user_id: i64, secret_enc: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE users SET totp_secret_enc = ?1 WHERE id = ?2",
            params![secret_enc, user_id],
        )?;
        Ok(())
    }

    /// 启用并把 10 个恢复码哈希一起落库。两步是**一条 UPDATE**：
    /// 不存在「启用了但没有恢复码」的中间态。
    pub fn enable_totp(&self, user_id: i64, recovery_hashes: &[String]) -> Result<()> {
        let conn = self.c()?;
        let json = serde_json::to_string(recovery_hashes)
            .map_err(|_| CoreError::Invalid("恢复码哈希无法序列化为 JSON".into()))?;
        conn.execute(
            "UPDATE users
             SET totp_enabled = 1, totp_recovery_hashes = ?1
             WHERE id = ?2",
            params![json, user_id],
        )?;
        Ok(())
    }

    /// 关闭并清空三个字段：不留一个「已关闭但旧密钥还在」的状态。
    pub fn disable_totp(&self, user_id: i64) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE users
             SET totp_secret_enc = NULL, totp_enabled = 0, totp_recovery_hashes = NULL
             WHERE id = ?1",
            params![user_id],
        )?;
        Ok(())
    }

    /// 原子地消费一个恢复码哈希：匹配则从数组移除并返回 true。
    ///
    /// 读-改-写放在同一个事务里，两个并发的恢复码登录不会都通过。
    pub fn consume_recovery_hash(&self, user_id: i64, hash: &str) -> Result<bool> {
        let mut conn = self.c()?;
        let tx = conn.transaction()?;
        let raw: Option<String> = tx
            .query_row(
                "SELECT totp_recovery_hashes FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let mut hashes = parse_recovery_hashes(raw.as_deref());
        let before = hashes.len();
        hashes.retain(|h| h != hash);
        if hashes.len() == before {
            return Ok(false);
        }
        let json = serde_json::to_string(&hashes)
            .map_err(|_| CoreError::Invalid("恢复码哈希无法序列化为 JSON".into()))?;
        tx.execute(
            "UPDATE users SET totp_recovery_hashes = ?1 WHERE id = ?2",
            params![json, user_id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    // ---------- 审计 ----------

    pub fn audit(
        &self,
        user_id: Option<i64>,
        username: Option<&str>,
        ip: Option<&str>,
        action: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        self.audit_at(now(), user_id, username, ip, action, detail)
    }

    /// 带显式时间戳的审计写入。生产路径用 [`Db::audit`]；这一条给需要构造
    /// 历史记录的地方用——清理逻辑要能验证「旧的行才会被删」，而 `audit()`
    /// 只会写当前时刻。
    pub fn audit_at(
        &self,
        ts: i64,
        user_id: Option<i64>,
        username: Option<&str>,
        ip: Option<&str>,
        action: &str,
        detail: Option<&str>,
    ) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO audit_log (ts, user_id, username, ip, action, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ts, user_id, username, ip, action, detail],
        )?;
        Ok(())
    }

    /// 删掉 `before` 之前的审计记录，返回删除行数。
    pub fn prune_audit(&self, before: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM audit_log WHERE ts < ?1", params![before])?)
    }

    pub fn recent_audit(&self, limit: u32) -> Result<Vec<AuditEntry>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, ts, username, ip, action, detail
             FROM audit_log ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit], |r| {
            Ok(AuditEntry {
                id: r.get(0)?,
                ts: r.get(1)?,
                username: r.get(2)?,
                ip: r.get(3)?,
                action: r.get(4)?,
                detail: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 审计列表：同一组过滤条件同时用于列表与 `COUNT(*)`。
    ///
    /// 所有过滤值都走占位符；SQL 里只有固定子句，不拼接用户输入。
    /// `username` 是字面子串匹配（`instr`），`%` 与 `_` 没有通配含义。
    #[allow(clippy::too_many_arguments)]
    pub fn query_audit(
        &self,
        limit: u32,
        offset: u32,
        action: Option<&str>,
        username: Option<&str>,
        since: Option<i64>,
        until: Option<i64>,
    ) -> Result<(Vec<AuditEntry>, usize)> {
        let filter = AuditFilter {
            action,
            username,
            since,
            until,
        };
        let (where_sql, values) = filter.clause();
        let conn = self.c()?;

        let total: i64 = conn.query_row(
            &format!("SELECT COUNT(*) FROM audit_log{where_sql}"),
            params_from_iter(values.iter()),
            |r| r.get(0),
        )?;

        let sql = format!(
            "SELECT id, ts, username, ip, action, detail
             FROM audit_log{where_sql}
             ORDER BY ts DESC, id DESC LIMIT ? OFFSET ?"
        );
        let mut list_values = values;
        list_values.push(Value::Integer(i64::from(limit)));
        list_values.push(Value::Integer(i64::from(offset)));
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(list_values.iter()), |r| {
            Ok(AuditEntry {
                id: r.get(0)?,
                ts: r.get(1)?,
                username: r.get(2)?,
                ip: r.get(3)?,
                action: r.get(4)?,
                detail: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok((out, total as usize))
    }

    /// 导出用：按同样条件取最多 `max + 1` 行，多出来的那行只用于判断截断。
    /// 返回的行按时间正序（导出文件从旧到新读起来更自然），截断保留的是
    /// 最新的 `max` 行。
    pub fn export_audit(
        &self,
        since: Option<i64>,
        until: Option<i64>,
        max: usize,
    ) -> Result<(Vec<AuditEntry>, bool)> {
        let filter = AuditFilter {
            action: None,
            username: None,
            since,
            until,
        };
        let (where_sql, mut values) = filter.clause();
        let probe = max.saturating_add(1);
        values.push(Value::Integer(probe as i64));
        let sql = format!(
            "SELECT id, ts, username, ip, action, detail
             FROM audit_log{where_sql}
             ORDER BY ts DESC, id DESC LIMIT ?"
        );
        let conn = self.c()?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(values.iter()), |r| {
            Ok(AuditEntry {
                id: r.get(0)?,
                ts: r.get(1)?,
                username: r.get(2)?,
                ip: r.get(3)?,
                action: r.get(4)?,
                detail: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        let truncated = out.len() > max;
        out.truncate(max);
        out.reverse();
        Ok((out, truncated))
    }

    /// 动作下拉的取值：去重后按字典序。数量由 action 的种类决定，与行数无关。
    pub fn audit_actions(&self) -> Result<Vec<String>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT DISTINCT action FROM audit_log WHERE action <> '' ORDER BY action ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 数 `since` 之后某个 action 的审计条数。只按 action 精确匹配。
    ///
    /// `/audit?limit=100` 只回最近的，24 小时内可能有几百条登录失败——
    /// 要判断「有没有人在爆破」只能靠计数，不能靠翻页。
    pub fn count_audit_since(&self, action: &str, since: i64) -> Result<usize> {
        let conn = self.c()?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM audit_log WHERE action = ?1 AND ts >= ?2",
            params![action, since],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    // ---------- 设置 ----------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT value FROM settings WHERE key = ?1",
            params![key],
            |r| r.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// 批量写设置：`upserts` 覆盖写，`deletes` 删行，**同一个事务**。
    ///
    /// 设置更新是全有或全无的：校验在 `zaobot_core::settings` 里先做，这里只负责
    /// 让「写一半」不可能发生——事务中途失败时前面的 upsert 也会回滚。
    pub fn set_settings_batch(&self, upserts: &[(&str, &str)], deletes: &[&str]) -> Result<()> {
        let mut conn = self.c()?;
        let tx = conn.transaction()?;
        for (key, value) in upserts {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        for key in deletes {
            tx.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---------- 本地镜像备注 ----------

    /// 一条镜像备注。`image_id` 是完整镜像 ID（`sha256:…`）或调用方给出的键。
    pub fn get_image_note(&self, image_id: &str) -> Result<Option<ImageNote>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT image_id, note, keep, updated_at FROM docker_image_notes WHERE image_id = ?1",
            params![image_id],
            |r| {
                Ok(ImageNote {
                    image_id: r.get(0)?,
                    note: r.get(1)?,
                    keep: r.get::<_, i32>(2)? != 0,
                    updated_at: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// 全部备注。镜像列表一次取全，不在每条镜像上各查一次。
    pub fn list_image_notes(&self) -> Result<Vec<ImageNote>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT image_id, note, keep, updated_at FROM docker_image_notes ORDER BY image_id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(ImageNote {
                    image_id: r.get(0)?,
                    note: r.get(1)?,
                    keep: r.get::<_, i32>(2)? != 0,
                    updated_at: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 写备注。`note` 为空且 `keep=false` 时删行——没有备注也没有保留标记，
    /// 留一行空记录只会让表无限长。调用方负责 ≤200 字符的校验。
    pub fn upsert_image_note(&self, image_id: &str, note: &str, keep: bool) -> Result<()> {
        let conn = self.c()?;
        if note.is_empty() && !keep {
            conn.execute(
                "DELETE FROM docker_image_notes WHERE image_id = ?1",
                params![image_id],
            )?;
            return Ok(());
        }
        conn.execute(
            "INSERT INTO docker_image_notes (image_id, note, keep, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(image_id) DO UPDATE SET
                 note = excluded.note,
                 keep = excluded.keep,
                 updated_at = excluded.updated_at",
            params![image_id, note, keep as i32, now()],
        )?;
        Ok(())
    }

    /// 镜像删除后清备注。返回是否真的删掉了行。
    pub fn delete_image_note(&self, image_id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "DELETE FROM docker_image_notes WHERE image_id = ?1",
            params![image_id],
        )?;
        Ok(n > 0)
    }

    // ---------- 网络 / 数据卷备注 ----------

    /// 一条网络 / 卷备注。
    pub fn get_docker_note(&self, kind: &str, object_id: &str) -> Result<Option<DockerNote>> {
        check_docker_note_kind(kind)?;
        let conn = self.c()?;
        conn.query_row(
            "SELECT kind, object_id, note, updated_at FROM docker_notes
             WHERE kind = ?1 AND object_id = ?2",
            params![kind, object_id],
            |r| {
                Ok(DockerNote {
                    kind: r.get(0)?,
                    object_id: r.get(1)?,
                    note: r.get(2)?,
                    updated_at: r.get(3)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// 某一类（网络或卷）的全部备注。列表接口一次取全，不逐条查询。
    pub fn list_docker_notes(&self, kind: &str) -> Result<Vec<DockerNote>> {
        check_docker_note_kind(kind)?;
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT kind, object_id, note, updated_at FROM docker_notes
             WHERE kind = ?1 ORDER BY object_id",
        )?;
        let rows = stmt
            .query_map(params![kind], |r| {
                Ok(DockerNote {
                    kind: r.get(0)?,
                    object_id: r.get(1)?,
                    note: r.get(2)?,
                    updated_at: r.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 写备注。空备注删行——没有内容就留一行只会让表无限长。
    /// 调用方负责 ≤200 字符的校验。
    pub fn upsert_docker_note(&self, kind: &str, object_id: &str, note: &str) -> Result<()> {
        check_docker_note_kind(kind)?;
        let conn = self.c()?;
        if note.is_empty() {
            conn.execute(
                "DELETE FROM docker_notes WHERE kind = ?1 AND object_id = ?2",
                params![kind, object_id],
            )?;
            return Ok(());
        }
        conn.execute(
            "INSERT INTO docker_notes (kind, object_id, note, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(kind, object_id) DO UPDATE SET
                 note = excluded.note,
                 updated_at = excluded.updated_at",
            params![kind, object_id, note, now()],
        )?;
        Ok(())
    }

    /// 删除一条备注。返回是否真的删掉了行。
    pub fn delete_docker_note(&self, kind: &str, object_id: &str) -> Result<bool> {
        check_docker_note_kind(kind)?;
        let conn = self.c()?;
        let n = conn.execute(
            "DELETE FROM docker_notes WHERE kind = ?1 AND object_id = ?2",
            params![kind, object_id],
        )?;
        Ok(n > 0)
    }

    // ---------- Docker registry 登录凭据（v20） ----------

    /// 全部 registry 凭据。按 host 排序，前端顺序稳定。
    pub fn list_docker_registries(&self) -> Result<Vec<DockerRegistryRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, host, username, password_enc, created_at, updated_at
             FROM docker_registries ORDER BY host, id",
        )?;
        let rows = stmt
            .query_map([], map_docker_registry)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_docker_registry(&self, id: &str) -> Result<Option<DockerRegistryRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, host, username, password_enc, created_at, updated_at
             FROM docker_registries WHERE id = ?1",
            params![id],
            map_docker_registry,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn get_docker_registry_by_host(&self, host: &str) -> Result<Option<DockerRegistryRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, host, username, password_enc, created_at, updated_at
             FROM docker_registries WHERE host = ?1",
            params![host],
            map_docker_registry,
        )
        .optional()
        .map_err(Into::into)
    }

    /// 插入或按 **host** 更新（host 唯一）。冲突时保留已有 id 与 created_at，
    /// 只覆盖 username / password_enc / updated_at。调用方若需要真实落库后的
    /// id，应再按 host 读回来。
    pub fn upsert_docker_registry(&self, row: &DockerRegistryRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO docker_registries
                (id, host, username, password_enc, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6)
             ON CONFLICT(host) DO UPDATE SET
                username = excluded.username,
                password_enc = excluded.password_enc,
                updated_at = excluded.updated_at",
            params![
                row.id,
                row.host,
                row.username,
                row.password_enc,
                row.created_at,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    /// 删除一条 registry 凭据。返回是否真的删掉了行。
    pub fn delete_docker_registry(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute("DELETE FROM docker_registries WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- 应用实例 ----------

    /// 登记/更新一个应用实例。`id` 同时是 compose 项目名与目录名，
    /// 因此是主键；redeploy 走同一个 id，不能产生第二行。
    pub fn upsert_app_instance(&self, row: &AppInstanceRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO app_instances
                 (id, app_key, app_version, dir, ports_json, created_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 app_key = excluded.app_key,
                 app_version = excluded.app_version,
                 dir = excluded.dir,
                 ports_json = excluded.ports_json,
                 status = excluded.status",
            params![
                row.id,
                row.app_key,
                row.app_version,
                row.dir,
                row.ports_json,
                row.created_at,
                row.status
            ],
        )?;
        Ok(())
    }

    pub fn list_app_instances(&self) -> Result<Vec<AppInstanceRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, app_key, app_version, dir, ports_json, created_at, status
             FROM app_instances ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(AppInstanceRow {
                    id: r.get(0)?,
                    app_key: r.get(1)?,
                    app_version: r.get(2)?,
                    dir: r.get(3)?,
                    ports_json: r.get(4)?,
                    created_at: r.get(5)?,
                    status: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_app_instance(&self, id: &str) -> Result<Option<AppInstanceRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, app_key, app_version, dir, ports_json, created_at, status
             FROM app_instances WHERE id = ?1",
            params![id],
            |r| {
                Ok(AppInstanceRow {
                    id: r.get(0)?,
                    app_key: r.get(1)?,
                    app_version: r.get(2)?,
                    dir: r.get(3)?,
                    ports_json: r.get(4)?,
                    created_at: r.get(5)?,
                    status: r.get(6)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// 卸载的第一步（purge=false）后把状态改成 stopped；行继续保留，
    /// 因为目录与命名卷还在，重新部署要用同一个 id。
    pub fn set_app_instance_status(&self, id: &str, status: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE app_instances SET status = ?2 WHERE id = ?1",
            params![id, status],
        )?;
        Ok(n > 0)
    }

    /// 彻底删除后清行。返回是否真的删掉了行。
    pub fn delete_app_instance(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute("DELETE FROM app_instances WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- 证书库 ----------

    pub fn insert_certificate(&self, row: &CertificateRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO certificates
                 (id, name, domain, source, cert_path, key_path, not_after, fingerprint, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.id,
                row.name,
                row.domain,
                row.source,
                row.cert_path,
                row.key_path,
                row.not_after,
                row.fingerprint,
                row.created_at
            ],
        )?;
        Ok(())
    }

    /// 全部证书。按创建时间升序，前端拿到的顺序稳定。
    pub fn list_certificates(&self) -> Result<Vec<CertificateRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, domain, source, cert_path, key_path, not_after, fingerprint,
                    created_at
             FROM certificates ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([], map_certificate)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_certificate(&self, id: &str) -> Result<Option<CertificateRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, name, domain, source, cert_path, key_path, not_after, fingerprint,
                    created_at
             FROM certificates WHERE id = ?1",
            params![id],
            map_certificate,
        )
        .optional()
        .map_err(Into::into)
    }

    /// 刷新解析结果。路径、来源、名字不变；返回是否命中了行。
    pub fn update_certificate_meta(
        &self,
        id: &str,
        not_after: i64,
        fingerprint: &str,
    ) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE certificates SET not_after = ?2, fingerprint = ?3 WHERE id = ?1",
            params![id, not_after, fingerprint],
        )?;
        Ok(n > 0)
    }

    /// 只删记录。文件删不删由调用方按 `source` 决定（`path`/`acme` 不动宿主文件）。
    pub fn delete_certificate(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute("DELETE FROM certificates WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- 数据库连接（M17-01） ----------

    /// 插入或更新。`created_at` 只在插入时生效，更新不会把它改掉。
    pub fn upsert_db_connection(&self, row: &DbConnectionRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO db_connections
                (id, engine, name, socket, host, port, username, password_enc, created_at,
                 origin, app_instance)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(id) DO UPDATE SET
                engine = excluded.engine,
                name = excluded.name,
                socket = excluded.socket,
                host = excluded.host,
                port = excluded.port,
                username = excluded.username,
                password_enc = excluded.password_enc,
                origin = excluded.origin,
                app_instance = excluded.app_instance",
            params![
                row.id,
                row.engine,
                row.name,
                row.socket,
                row.host,
                row.port,
                row.username,
                row.password_enc,
                row.created_at,
                row.origin,
                row.app_instance,
            ],
        )?;
        Ok(())
    }

    /// 全部连接。按创建时间升序，同时间按 id，前端顺序稳定。
    pub fn list_db_connections(&self) -> Result<Vec<DbConnectionRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, engine, name, socket, host, port, username, password_enc, created_at,
                    origin, app_instance
             FROM db_connections ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([], map_db_connection)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_db_connection(&self, id: &str) -> Result<Option<DbConnectionRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, engine, name, socket, host, port, username, password_enc, created_at,
                    origin, app_instance
             FROM db_connections WHERE id = ?1",
            params![id],
            map_db_connection,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn delete_db_connection(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute("DELETE FROM db_connections WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- 数据库绑定（ADR-041 §2.3 / C41-01 存取层） ----------

    pub fn insert_db_binding(&self, row: &DbBindingRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO db_bindings
                (id, source_id, engine, database, username, target_kind, target_id, note,
                 created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                row.id,
                row.source_id,
                row.engine,
                row.database,
                row.username,
                row.target_kind,
                row.target_id,
                row.note,
                row.created_at,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    /// 按 id 更新可变字段（来源、引擎、库、用户、目标、备注、updated_at）。
    /// `created_at` 不在这里改。返回是否真的更新了一行。
    pub fn update_db_binding(&self, row: &DbBindingRow) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE db_bindings SET
                source_id = ?2, engine = ?3, database = ?4, username = ?5,
                target_kind = ?6, target_id = ?7, note = ?8, updated_at = ?9
             WHERE id = ?1",
            params![
                row.id,
                row.source_id,
                row.engine,
                row.database,
                row.username,
                row.target_kind,
                row.target_id,
                row.note,
                row.updated_at,
            ],
        )?;
        Ok(n > 0)
    }

    pub fn get_db_binding(&self, id: &str) -> Result<Option<DbBindingRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, source_id, engine, database, username, target_kind, target_id, note,
                    created_at, updated_at
             FROM db_bindings WHERE id = ?1",
            params![id],
            map_db_binding,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_db_bindings(&self) -> Result<Vec<DbBindingRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, engine, database, username, target_kind, target_id, note,
                    created_at, updated_at
             FROM db_bindings ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map([], map_db_binding)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_db_bindings_by_source(&self, source_id: &str) -> Result<Vec<DbBindingRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, engine, database, username, target_kind, target_id, note,
                    created_at, updated_at
             FROM db_bindings WHERE source_id = ?1 ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map(params![source_id], map_db_binding)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn list_db_bindings_by_target(
        &self,
        target_kind: &str,
        target_id: &str,
    ) -> Result<Vec<DbBindingRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, engine, database, username, target_kind, target_id, note,
                    created_at, updated_at
             FROM db_bindings WHERE target_kind = ?1 AND target_id = ?2
             ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map(params![target_kind, target_id], map_db_binding)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 按来源 / 目标筛选。三个参数都可为 `None`；`None` 表示不按该列过滤。
    /// 排序与 [`Db::list_db_bindings`] 一致（created_at, id），前端顺序稳定。
    pub fn list_db_bindings_filtered(
        &self,
        source_id: Option<&str>,
        target_kind: Option<&str>,
        target_id: Option<&str>,
    ) -> Result<Vec<DbBindingRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, engine, database, username, target_kind, target_id, note,
                    created_at, updated_at
             FROM db_bindings
             WHERE (?1 IS NULL OR source_id = ?1)
               AND (?2 IS NULL OR target_kind = ?2)
               AND (?3 IS NULL OR target_id = ?3)
             ORDER BY created_at, id",
        )?;
        let rows = stmt
            .query_map(params![source_id, target_kind, target_id], map_db_binding)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 某个来源下有多少条绑定。`app_destroy purge=true` 的守卫使用。
    pub fn count_db_bindings_for_source(&self, source_id: &str) -> Result<usize> {
        let conn = self.c()?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM db_bindings WHERE source_id = ?1",
            params![source_id],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// 来源 + 库下有多少条绑定。`db_drop` 的守卫使用（库被任何用户引用都不能删）。
    pub fn count_db_bindings_for_source_database(
        &self,
        source_id: &str,
        database: &str,
    ) -> Result<usize> {
        let conn = self.c()?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM db_bindings WHERE source_id = ?1 AND database = ?2",
            params![source_id, database],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// 来源 + 用户名下有多少条绑定。C41-02 删除/改密用户前的守卫使用。
    pub fn count_db_bindings_for_source_user(
        &self,
        source_id: &str,
        username: &str,
    ) -> Result<usize> {
        let conn = self.c()?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM db_bindings WHERE source_id = ?1 AND username = ?2",
            params![source_id, username],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// 来源 + 库 + 用户下有多少条绑定（ADR-041 §3.1 的五元组查询）。
    pub fn count_db_bindings_for_user(
        &self,
        source_id: &str,
        database: &str,
        username: &str,
    ) -> Result<usize> {
        let conn = self.c()?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM db_bindings
             WHERE source_id = ?1 AND database = ?2 AND username = ?3",
            params![source_id, database, username],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }

    /// 完全相同的绑定是否已存在（POST 去重 → 409）。
    pub fn db_binding_exists(
        &self,
        source_id: &str,
        database: &str,
        username: &str,
        target_kind: &str,
        target_id: &str,
    ) -> Result<bool> {
        let conn = self.c()?;
        let n: i64 = conn.query_row(
            "SELECT COUNT(*) FROM db_bindings
             WHERE source_id = ?1 AND database = ?2 AND username = ?3
               AND target_kind = ?4 AND target_id = ?5",
            params![source_id, database, username, target_kind, target_id],
            |r| r.get(0),
        )?;
        Ok(n > 0)
    }

    pub fn delete_db_binding(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute("DELETE FROM db_bindings WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    // ---------- 模型 provider ----------

    pub fn list_providers(&self) -> Result<Vec<ProviderRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, protocol, base_url, api_key_enc, model, temperature, max_tokens,
                    timeout_secs, extra_body, extra_headers, proxy, supports_tools, is_default, created_at
             FROM providers ORDER BY is_default DESC, created_at ASC",
        )?;
        let rows = stmt.query_map([], map_provider)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_provider(&self, id: &str) -> Result<Option<ProviderRow>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, name, protocol, base_url, api_key_enc, model, temperature, max_tokens,
                    timeout_secs, extra_body, extra_headers, proxy, supports_tools, is_default, created_at
             FROM providers WHERE id = ?1",
            params![id],
            map_provider,
        )
        .optional()
        .map_err(Into::into)
    }

    /// 取默认 provider；没有显式默认就退回最早创建的那个。
    /// Agent 对话永远有一个确定的落点，而不是随机挑。
    pub fn default_provider(&self) -> Result<Option<ProviderRow>> {
        let all = self.list_providers()?;
        Ok(all
            .iter()
            .find(|p| p.is_default)
            .cloned()
            .or_else(|| all.into_iter().next()))
    }

    /// 插入或更新。`created_at` 只在插入时生效，更新不会把它改掉。
    pub fn upsert_provider(&self, p: &ProviderRow) -> Result<()> {
        let mut guard = self.c()?;
        let tx = guard.transaction()?;
        tx.execute(
            "INSERT INTO providers
                (id, name, protocol, base_url, api_key_enc, model, temperature, max_tokens,
                 timeout_secs, extra_body, extra_headers, proxy, supports_tools, is_default, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                protocol = excluded.protocol,
                base_url = excluded.base_url,
                api_key_enc = excluded.api_key_enc,
                model = excluded.model,
                temperature = excluded.temperature,
                max_tokens = excluded.max_tokens,
                timeout_secs = excluded.timeout_secs,
                extra_body = excluded.extra_body,
                extra_headers = excluded.extra_headers,
                proxy = excluded.proxy,
                supports_tools = excluded.supports_tools,
                is_default = excluded.is_default",
            params![
                p.id,
                p.name,
                p.protocol,
                p.base_url,
                p.api_key_enc,
                p.model,
                p.temperature,
                p.max_tokens,
                p.timeout_secs,
                p.extra_body,
                p.extra_headers,
                p.proxy,
                p.supports_tools,
                p.is_default as i32,
                p.created_at,
            ],
        )?;
        if p.is_default {
            tx.execute(
                "UPDATE providers SET is_default = 0 WHERE id <> ?1",
                params![p.id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn bot_provider_in_use(&self, id: &str) -> Result<bool> {
        Ok(self.c()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_profiles WHERE provider_id=?1)",
            params![id],
            |r| r.get(0),
        )?)
    }

    pub fn delete_provider(&self, id: &str) -> Result<bool> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_profiles WHERE provider_id=?1)",
            params![id],
            |r| r.get::<_, bool>(0),
        )? {
            return Err(CoreError::Invalid("provider_in_use".into()));
        }
        let n = tx.execute("DELETE FROM providers WHERE id=?1", params![id])?;
        tx.commit()?;
        Ok(n > 0)
    }

    /// 设为默认。返回 false 表示这个 id 不存在。
    pub fn set_default_provider(&self, id: &str) -> Result<bool> {
        let mut guard = self.c()?;
        let tx = guard.transaction()?;
        let n = tx.execute(
            "UPDATE providers SET is_default = 1 WHERE id = ?1",
            params![id],
        )?;
        if n == 0 {
            return Ok(false);
        }
        tx.execute(
            "UPDATE providers SET is_default = 0 WHERE id <> ?1",
            params![id],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn set_provider_probe(&self, id: &str, supports_tools: bool) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE providers SET supports_tools = ?1 WHERE id = ?2",
            params![supports_tools as i32, id],
        )?;
        Ok(())
    }

    // ---------- Bots (ADR-060 / ZAO-01) ----------

    /// Creating a user also creates its Bot, so every session always has an
    /// owner even before the first Agent request.
    pub fn ensure_default_bot(&self, user_id: i64) -> Result<BotProfileRow> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ts = now();
        tx.execute(
            "INSERT INTO bot_profiles
                (id, user_id, name, avatar, instructions, provider_id, can_propose,
                 can_execute_low_risk, can_execute_dangerous, max_steps,
                 max_history_messages, max_tool_result_chars, created_at, updated_at)
             VALUES (?1,?2,'默认 Bot',NULL,'',NULL,1,0,0,NULL,NULL,NULL,?3,?3)
             ON CONFLICT(id) DO NOTHING",
            params![default_bot_id(user_id), user_id, ts],
        )?;
        let row = tx.query_row(
            BOT_COLUMNS_WHERE_OWNER,
            params![default_bot_id(user_id), user_id],
            map_bot,
        )?;
        tx.commit()?;
        Ok(row)
    }

    pub fn get_bot(&self, user_id: i64, id: &str) -> Result<Option<BotProfileRow>> {
        Ok(self
            .c()?
            .query_row(BOT_COLUMNS_WHERE_OWNER, params![id, user_id], map_bot)
            .optional()?)
    }

    /// Internal read used by the scheduler and executor, which only hold a
    /// routine id and must not guess an owner.
    pub fn get_bot_any(&self, id: &str) -> Result<Option<BotProfileRow>> {
        Ok(self
            .c()?
            .query_row(
                &format!("{BOT_COLUMNS} WHERE id = ?1"),
                params![id],
                map_bot,
            )
            .optional()?)
    }

    /// Single-Bot product: one row per user, ordered for a stable API shape.
    pub fn list_bots(&self, user_id: i64) -> Result<Vec<BotProfileRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "{BOT_COLUMNS} WHERE user_id = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map(params![user_id], map_bot)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Partial update: omitted fields retain their values. `Some("")` clears a
    /// nullable field; `None` leaves it alone.
    #[allow(clippy::too_many_arguments)]
    pub fn update_bot(
        &self,
        user_id: i64,
        id: &str,
        name: Option<&str>,
        avatar: Option<Option<&str>>,
        instructions: Option<&str>,
        provider_id: Option<Option<&str>>,
        can_propose: Option<bool>,
        can_execute_low_risk: Option<bool>,
        can_execute_dangerous: Option<bool>,
        max_steps: Option<Option<u32>>,
        max_history_messages: Option<Option<u32>>,
        max_tool_result_chars: Option<Option<u32>>,
    ) -> Result<Option<BotProfileRow>> {
        let current = self.get_bot(user_id, id)?;
        let Some(current) = current else {
            return Ok(None);
        };
        let updated = BotProfileRow {
            name: name.unwrap_or(&current.name).to_string(),
            avatar: avatar
                .map(|v| v.map(str::to_string))
                .unwrap_or(current.avatar),
            instructions: instructions.unwrap_or(&current.instructions).to_string(),
            provider_id: provider_id
                .map(|v| v.map(str::to_string))
                .unwrap_or(current.provider_id),
            can_propose: can_propose.unwrap_or(current.can_propose),
            can_execute_low_risk: can_execute_low_risk.unwrap_or(current.can_execute_low_risk),
            can_execute_dangerous: can_execute_dangerous.unwrap_or(current.can_execute_dangerous),
            max_steps: max_steps.unwrap_or(current.max_steps),
            max_history_messages: max_history_messages.unwrap_or(current.max_history_messages),
            max_tool_result_chars: max_tool_result_chars.unwrap_or(current.max_tool_result_chars),
            ..current
        };
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE bot_profiles SET name=?3, avatar=?4, instructions=?5, provider_id=?6,
                can_propose=?7, can_execute_low_risk=?8, can_execute_dangerous=?9,
                max_steps=?10, max_history_messages=?11, max_tool_result_chars=?12,
                updated_at=?13 WHERE id=?1 AND user_id=?2",
            params![
                id,
                user_id,
                updated.name,
                updated.avatar,
                updated.instructions,
                updated.provider_id,
                updated.can_propose as i32,
                updated.can_execute_low_risk as i32,
                updated.can_execute_dangerous as i32,
                updated.max_steps,
                updated.max_history_messages,
                updated.max_tool_result_chars,
                now()
            ],
        )?;
        if n == 0 {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some(updated))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_bot_with_elevation_audit(
        &self,
        user_id: i64,
        id: &str,
        name: Option<&str>,
        avatar: Option<Option<&str>>,
        instructions: Option<&str>,
        provider_id: Option<Option<&str>>,
        can_propose: Option<bool>,
        can_execute_low_risk: Option<bool>,
        can_execute_dangerous: Option<bool>,
        max_steps: Option<Option<u32>>,
        max_history_messages: Option<Option<u32>>,
        max_tool_result_chars: Option<Option<u32>>,
        audit_username: &str,
    ) -> Result<Option<BotProfileRow>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx
            .query_row(BOT_COLUMNS_WHERE_OWNER, params![id, user_id], map_bot)
            .optional()?;
        let Some(current) = current else {
            return Ok(None);
        };
        let updated = BotProfileRow {
            name: name.unwrap_or(&current.name).into(),
            avatar: avatar
                .map(|v| v.map(str::to_string))
                .unwrap_or(current.avatar),
            instructions: instructions.unwrap_or(&current.instructions).into(),
            provider_id: provider_id
                .map(|v| v.map(str::to_string))
                .unwrap_or(current.provider_id),
            can_propose: can_propose.unwrap_or(current.can_propose),
            can_execute_low_risk: can_execute_low_risk.unwrap_or(current.can_execute_low_risk),
            can_execute_dangerous: can_execute_dangerous.unwrap_or(current.can_execute_dangerous),
            max_steps: max_steps.unwrap_or(current.max_steps),
            max_history_messages: max_history_messages.unwrap_or(current.max_history_messages),
            max_tool_result_chars: max_tool_result_chars.unwrap_or(current.max_tool_result_chars),
            ..current
        };
        tx.execute("UPDATE bot_profiles SET name=?3,avatar=?4,instructions=?5,provider_id=?6,can_propose=?7,can_execute_low_risk=?8,can_execute_dangerous=?9,max_steps=?10,max_history_messages=?11,max_tool_result_chars=?12,updated_at=?13 WHERE id=?1 AND user_id=?2", params![id,user_id,updated.name,updated.avatar,updated.instructions,updated.provider_id,updated.can_propose as i32,updated.can_execute_low_risk as i32,updated.can_execute_dangerous as i32,updated.max_steps,updated.max_history_messages,updated.max_tool_result_chars,now()])?;
        if (!current.can_execute_low_risk && updated.can_execute_low_risk)
            || (!current.can_execute_dangerous && updated.can_execute_dangerous)
        {
            tx.execute("INSERT INTO audit_log (ts,user_id,username,ip,action,detail) VALUES (?1,?2,?3,NULL,'bot_capability_elevated',?4)", params![now(),user_id,audit_username,format!("bot={id} low={} dangerous={}",updated.can_execute_low_risk,updated.can_execute_dangerous)])?;
        }
        tx.commit()?;
        Ok(Some(updated))
    }

    pub fn list_bot_memories(&self, user_id: i64, bot_id: &str) -> Result<Vec<BotMemoryRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT m.id, m.bot_id, m.title, m.content, m.source_session_id, m.created_at, m.updated_at
             FROM bot_memories m JOIN bot_profiles b ON b.id=m.bot_id
             WHERE b.user_id=?1 AND m.bot_id=?2 ORDER BY m.updated_at DESC, m.id")?;
        let rows = stmt.query_map(params![user_id, bot_id], map_bot_memory)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn create_bot_memory(
        &self,
        user_id: i64,
        bot_id: &str,
        title: &str,
        content: &str,
        source_session_id: Option<&str>,
    ) -> Result<Option<BotMemoryRow>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx
            .query_row(
                "SELECT 1 FROM bot_profiles WHERE id=?1 AND user_id=?2",
                params![bot_id, user_id],
                |_| Ok(()),
            )
            .optional()?
            .is_none()
        {
            return Ok(None);
        }
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bot_memories WHERE bot_id=?1",
            params![bot_id],
            |r| r.get(0),
        )?;
        if count >= 100 {
            return Err(CoreError::Invalid("每个 Bot 最多 100 条记忆".into()));
        }
        let id = format!("bm_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        tx.execute("INSERT INTO bot_memories (id,bot_id,title,content,source_session_id,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?6)", params![id,bot_id,title,content,source_session_id,ts])?;
        let row = tx.query_row("SELECT id,bot_id,title,content,source_session_id,created_at,updated_at FROM bot_memories WHERE id=?1", params![id], map_bot_memory)?;
        tx.commit()?;
        Ok(Some(row))
    }

    pub fn update_bot_memory(
        &self,
        user_id: i64,
        id: &str,
        title: &str,
        content: &str,
    ) -> Result<Option<BotMemoryRow>> {
        let conn = self.c()?;
        let n = conn.execute("UPDATE bot_memories SET title=?3,content=?4,updated_at=?5 WHERE id=?1 AND bot_id IN (SELECT id FROM bot_profiles WHERE user_id=?2)", params![id,user_id,title,content,now()])?;
        if n == 0 {
            return Ok(None);
        }
        Ok(conn.query_row("SELECT id,bot_id,title,content,source_session_id,created_at,updated_at FROM bot_memories WHERE id=?1", params![id], map_bot_memory).optional()?)
    }

    pub fn set_bot_memory_source(
        &self,
        user_id: i64,
        id: &str,
        source_session_id: Option<&str>,
    ) -> Result<bool> {
        Ok(self.c()?.execute("UPDATE bot_memories SET source_session_id=?3,updated_at=?4 WHERE id=?1 AND bot_id IN (SELECT id FROM bot_profiles WHERE user_id=?2)", params![id,user_id,source_session_id,now()])? > 0)
    }

    pub fn delete_bot_memory(&self, user_id: i64, id: &str) -> Result<bool> {
        Ok(self.c()?.execute("DELETE FROM bot_memories WHERE id=?1 AND bot_id IN (SELECT id FROM bot_profiles WHERE user_id=?2)", params![id,user_id])? > 0)
    }

    pub fn list_knowledge(&self, user_id: i64) -> Result<Vec<KnowledgeRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, content, enabled, created_at, updated_at
             FROM knowledge_documents WHERE user_id=?1 ORDER BY updated_at DESC, id",
        )?;
        let rows = stmt.query_map(params![user_id], map_knowledge)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn create_knowledge(
        &self,
        user_id: i64,
        title: &str,
        content: &str,
        enabled: bool,
    ) -> Result<Option<KnowledgeRow>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx
            .query_row("SELECT 1 FROM users WHERE id=?1", params![user_id], |_| {
                Ok(())
            })
            .optional()?
            .is_none()
        {
            return Ok(None);
        }
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM knowledge_documents WHERE user_id=?1",
            params![user_id],
            |r| r.get(0),
        )?;
        if count >= 50 {
            return Err(CoreError::Invalid("知识库最多 50 篇文档".into()));
        }
        let id = format!("kd_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        tx.execute("INSERT INTO knowledge_documents (id,user_id,title,content,enabled,created_at,updated_at) VALUES (?1,?2,?3,?4,?5,?6,?6)", params![id,user_id,title,content,enabled as i32,ts])?;
        let row = tx.query_row("SELECT id,user_id,title,content,enabled,created_at,updated_at FROM knowledge_documents WHERE id=?1", params![id], map_knowledge)?;
        tx.commit()?;
        Ok(Some(row))
    }

    pub fn update_knowledge(
        &self,
        user_id: i64,
        id: &str,
        title: &str,
        content: &str,
        enabled: bool,
    ) -> Result<Option<KnowledgeRow>> {
        let conn = self.c()?;
        let n = conn.execute("UPDATE knowledge_documents SET title=?3,content=?4,enabled=?5,updated_at=?6 WHERE id=?1 AND user_id=?2", params![id,user_id,title,content,enabled as i32,now()])?;
        if n == 0 {
            return Ok(None);
        }
        Ok(conn.query_row("SELECT id,user_id,title,content,enabled,created_at,updated_at FROM knowledge_documents WHERE id=?1", params![id], map_knowledge).optional()?)
    }

    pub fn delete_knowledge(&self, user_id: i64, id: &str) -> Result<bool> {
        Ok(self.c()?.execute(
            "DELETE FROM knowledge_documents WHERE id=?1 AND user_id=?2",
            params![id, user_id],
        )? > 0)
    }

    pub fn list_bot_routines(&self, user_id: i64, bot_id: &str) -> Result<Vec<BotRoutineRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "{BOT_ROUTINE_SELECT} JOIN bot_profiles b ON b.id=r.bot_id
             WHERE b.user_id=?1 AND r.bot_id=?2 ORDER BY r.created_at,r.id"
        ))?;
        let rows = stmt.query_map(params![user_id, bot_id], map_bot_routine)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_bot_routine(
        &self,
        user_id: i64,
        bot_id: &str,
        id: &str,
    ) -> Result<Option<BotRoutineRow>> {
        Ok(self
            .c()?
            .query_row(
                &format!(
                    "{BOT_ROUTINE_SELECT} JOIN bot_profiles b ON b.id=r.bot_id
                     WHERE b.user_id=?1 AND r.bot_id=?2 AND r.id=?3"
                ),
                params![user_id, bot_id, id],
                map_bot_routine,
            )
            .optional()?)
    }

    /// Internal read for the executed receipt, which only knows the routine id.
    pub fn get_bot_routine_by_id(&self, id: &str) -> Result<Option<BotRoutineRow>> {
        Ok(self
            .c()?
            .query_row(
                &format!("{BOT_ROUTINE_SELECT} WHERE r.id=?1"),
                params![id],
                map_bot_routine,
            )
            .optional()?)
    }

    /// Due definitions for one tick, oldest occurrence first. Bot policy is
    /// checked again inside the claim transaction; this query only selects.
    pub fn due_bot_routines(&self, now: i64, limit: u32) -> Result<Vec<BotRoutineRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "{BOT_ROUTINE_SELECT}
             WHERE r.enabled=1 AND r.next_run_at IS NOT NULL AND r.next_run_at <= ?1
             ORDER BY r.next_run_at, r.id LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![now, limit as i64], map_bot_routine)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn active_bot_routine_run(&self, routine_id: &str) -> Result<Option<BotRoutineRunRow>> {
        Ok(self
            .c()?
            .query_row(
                &format!(
                    "{BOT_ROUTINE_RUN_SELECT}
                     WHERE routine_id=?1 AND execution_status IN ('queued','running')
                     ORDER BY scheduled_at DESC, id DESC LIMIT 1"
                ),
                params![routine_id],
                map_bot_routine_run,
            )
            .optional()?)
    }

    pub fn list_bot_routine_runs(
        &self,
        user_id: i64,
        bot_id: &str,
        routine_id: &str,
        limit: u32,
        before: Option<(i64, &str)>,
    ) -> Result<Vec<BotRoutineRunRow>> {
        let conn = self.c()?;
        let base = format!(
            "{BOT_ROUTINE_RUN_SELECT}
             WHERE bot_id=?1 AND routine_id=?2
               AND bot_id IN (SELECT id FROM bot_profiles WHERE user_id=?3 AND id=?1)"
        );
        let (sql, args): (String, Vec<Value>) = match before {
            Some((scheduled_at, id)) => (
                format!(
                    "{base} AND (scheduled_at < ?4 OR (scheduled_at = ?4 AND id < ?5))
                     ORDER BY scheduled_at DESC, id DESC LIMIT ?6"
                ),
                vec![
                    Value::Text(bot_id.into()),
                    Value::Text(routine_id.into()),
                    Value::Integer(user_id),
                    Value::Integer(scheduled_at),
                    Value::Text(id.into()),
                    Value::Integer(limit as i64),
                ],
            ),
            None => (
                format!("{base} ORDER BY scheduled_at DESC, id DESC LIMIT ?4"),
                vec![
                    Value::Text(bot_id.into()),
                    Value::Text(routine_id.into()),
                    Value::Integer(user_id),
                    Value::Integer(limit as i64),
                ],
            ),
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), map_bot_routine_run)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// ZAO-NOTIFY-01: notification configuration for one owned routine plus the
    /// delivery summary of the latest attempted receipt. The encrypted URL is
    /// returned for server-side decryption only; the HTTP layer must never
    /// serialize it.
    pub fn get_bot_routine_notification(
        &self,
        user_id: i64,
        bot_id: &str,
        id: &str,
    ) -> Result<Option<BotRoutineNotificationRow>> {
        Ok(self
            .c()?
            .query_row(
                "SELECT r.notify_enabled,r.notify_webhook_enc,r.notify_on_success,
                        r.notify_on_failure,r.notify_on_skipped,
                        last.delivery_status,last.delivery_error
                 FROM bot_routines r
                 JOIN bot_profiles b ON b.id=r.bot_id
                 LEFT JOIN bot_routine_runs last ON last.id = (
                    SELECT id FROM bot_routine_runs
                    WHERE routine_id=r.id AND delivery_attempted_at IS NOT NULL
                    ORDER BY delivery_attempted_at DESC, id DESC LIMIT 1)
                 WHERE b.user_id=?1 AND r.bot_id=?2 AND r.id=?3",
                params![user_id, bot_id, id],
                |r| {
                    Ok(BotRoutineNotificationRow {
                        enabled: r.get::<_, i32>(0)? != 0,
                        webhook_enc: r.get(1)?,
                        on_success: r.get::<_, i32>(2)? != 0,
                        on_failure: r.get::<_, i32>(3)? != 0,
                        on_skipped: r.get::<_, i32>(4)? != 0,
                        last_status: r.get(5)?,
                        last_error: r.get(6)?,
                    })
                },
            )
            .optional()?)
    }

    /// Full write of the five notification fields. Callers pass the final
    /// values; omitted API fields are resolved by the HTTP layer. Notification
    /// changes never bump `config_revision` or touch scheduling state.
    #[allow(clippy::too_many_arguments)]
    pub fn update_bot_routine_notification(
        &self,
        user_id: i64,
        bot_id: &str,
        id: &str,
        enabled: bool,
        webhook_enc: Option<&str>,
        on_success: bool,
        on_failure: bool,
        on_skipped: bool,
    ) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE bot_routines
             SET notify_enabled=?4,notify_webhook_enc=?5,notify_on_success=?6,
                 notify_on_failure=?7,notify_on_skipped=?8,updated_at=?9
             WHERE id=?1 AND bot_id=?2
               AND bot_id IN (SELECT id FROM bot_profiles WHERE user_id=?3)",
            params![
                id,
                bot_id,
                user_id,
                enabled as i32,
                webhook_enc,
                on_success as i32,
                on_failure as i32,
                on_skipped as i32,
                now()
            ],
        )? > 0)
    }

    /// Claim a terminal receipt for delivery. Only `not_requested` can move to
    /// `pending`, so a run is dispatched at most once even if a trigger fires
    /// twice. `delivery_attempted_at` is written before the HTTP call.
    pub fn mark_bot_routine_run_delivery_pending(&self, run_id: &str, now: i64) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE bot_routine_runs
             SET delivery_status='pending',delivery_attempted_at=?2
             WHERE id=?1 AND delivery_status='not_requested'
               AND execution_status IN ('ok','failed','skipped','interrupted')",
            params![run_id, now.max(1)],
        )? > 0)
    }

    /// Final delivery write. It only ever touches the delivery columns of one
    /// receipt: execution status, report and definition are never modified.
    /// `delivery_error` is bounded again here as a DB-level backstop.
    pub fn finish_bot_routine_run_delivery(
        &self,
        run_id: &str,
        status: &str,
        error: Option<&str>,
        now: i64,
    ) -> Result<bool> {
        if !matches!(status, "sent" | "failed") {
            return Err(CoreError::Invalid(format!("非法的通知投递状态 `{status}`")));
        }
        let bounded = error.map(|text| text.chars().take(300).collect::<String>());
        Ok(self.c()?.execute(
            "UPDATE bot_routine_runs
             SET delivery_status=?2,delivery_error=?3,delivery_attempted_at=?4
             WHERE id=?1 AND delivery_status='pending'",
            params![run_id, status, bounded, now.max(1)],
        )? > 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_bot_routine(
        &self,
        user_id: i64,
        bot_id: &str,
        name: &str,
        instructions: &str,
        task_type: &str,
        params: &str,
        schedule: Option<&str>,
        enabled: bool,
        next_run_at: Option<i64>,
        schedule_timezone: Option<&str>,
        policy_snapshot_json: &str,
    ) -> Result<Option<BotRoutineRow>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx
            .query_row(
                "SELECT 1 FROM bot_profiles WHERE id=?1 AND user_id=?2",
                params![bot_id, user_id],
                |_| Ok(()),
            )
            .optional()?
            .is_none()
        {
            return Ok(None);
        }
        let id = format!("br_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        tx.execute(
            "INSERT INTO bot_routines
                (id,bot_id,name,instructions,schedule,task_type,params,enabled,
                 next_run_at,config_revision,schedule_timezone,policy_snapshot_json,
                 created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,1,?10,?11,?12,?12)",
            params![
                id,
                bot_id,
                name,
                instructions,
                schedule,
                task_type,
                params,
                enabled as i32,
                next_run_at,
                schedule_timezone,
                policy_snapshot_json,
                ts
            ],
        )?;
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_SELECT} WHERE r.id=?1"),
            params![id],
            map_bot_routine,
        )?;
        tx.commit()?;
        Ok(Some(row))
    }

    /// Conditional update: the expected `config_revision` and "no active
    /// receipt" are enforced inside the write so a tick claim racing a PATCH
    /// cannot update a definition behind a running occurrence.
    #[allow(clippy::too_many_arguments)]
    pub fn update_bot_routine(
        &self,
        user_id: i64,
        bot_id: &str,
        id: &str,
        name: &str,
        instructions: &str,
        schedule: Option<&str>,
        task_type: &str,
        params: &str,
        enabled: bool,
        next_run_at: Option<i64>,
        schedule_timezone: Option<&str>,
        policy_snapshot_json: &str,
        expected_config_revision: i64,
    ) -> Result<RoutineUpdateOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routines r JOIN bot_profiles b ON b.id=r.bot_id
                           WHERE r.id=?1 AND r.bot_id=?2 AND b.user_id=?3)",
            params![id, bot_id, user_id],
            |r| r.get(0),
        )?;
        if !owned {
            return Ok(RoutineUpdateOutcome::NotFound);
        }
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routine_runs
                           WHERE routine_id=?1 AND execution_status IN ('queued','running'))",
            params![id],
            |r| r.get(0),
        )?;
        if active {
            return Ok(RoutineUpdateOutcome::Active);
        }
        let n = tx.execute(
            "UPDATE bot_routines
             SET name=?4,instructions=?5,schedule=?6,task_type=?7,params=?8,enabled=?9,
                 next_run_at=?10,schedule_timezone=?11,policy_snapshot_json=?12,
                 config_revision=?13,updated_at=?14
             WHERE id=?1 AND bot_id=?2 AND config_revision=?15
               AND NOT EXISTS(SELECT 1 FROM bot_routine_runs
                              WHERE routine_id=?1 AND execution_status IN ('queued','running'))",
            params![
                id,
                bot_id,
                user_id,
                name,
                instructions,
                schedule,
                task_type,
                params,
                enabled as i32,
                next_run_at,
                schedule_timezone,
                policy_snapshot_json,
                expected_config_revision + 1,
                now(),
                expected_config_revision
            ],
        )?;
        if n == 0 {
            return Ok(RoutineUpdateOutcome::Active);
        }
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_SELECT} WHERE r.id=?1"),
            params![id],
            map_bot_routine,
        )?;
        tx.commit()?;
        Ok(RoutineUpdateOutcome::Updated(Box::new(row)))
    }

    /// Pausing is the only definition write allowed while a receipt is active:
    /// it stops future occurrences without cancelling an execution in flight.
    pub fn pause_bot_routine(
        &self,
        user_id: i64,
        bot_id: &str,
        id: &str,
    ) -> Result<Option<BotRoutineRow>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let n = tx.execute(
            "UPDATE bot_routines
             SET enabled=0,next_run_at=NULL,
                 config_revision=config_revision + CASE WHEN enabled=1 THEN 1 ELSE 0 END,
                 updated_at=?4
             WHERE id=?1 AND bot_id=?2
               AND bot_id IN (SELECT id FROM bot_profiles WHERE user_id=?3)",
            params![id, bot_id, user_id, now()],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_SELECT} WHERE r.id=?1"),
            params![id],
            map_bot_routine,
        )?;
        tx.commit()?;
        Ok(Some(row))
    }

    /// Deleting a definition never deletes receipts: `bot_routine_runs` has no
    /// physical FK to `bot_routines` on purpose.
    pub fn delete_bot_routine(
        &self,
        user_id: i64,
        bot_id: &str,
        id: &str,
    ) -> Result<RoutineDeleteOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routines r JOIN bot_profiles b ON b.id=r.bot_id
                           WHERE r.id=?1 AND r.bot_id=?2 AND b.user_id=?3)",
            params![id, bot_id, user_id],
            |r| r.get(0),
        )?;
        if !owned {
            return Ok(RoutineDeleteOutcome::NotFound);
        }
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routine_runs
                           WHERE routine_id=?1 AND execution_status IN ('queued','running'))",
            params![id],
            |r| r.get(0),
        )?;
        if active {
            return Ok(RoutineDeleteOutcome::Active);
        }
        tx.execute(
            "DELETE FROM bot_routines WHERE id=?1 AND bot_id=?2",
            params![id, bot_id],
        )?;
        tx.commit()?;
        Ok(RoutineDeleteOutcome::Deleted)
    }

    /// Claim one scheduled occurrence. All checks and the `next_run_at`
    /// advance + receipt insert happen in one IMMEDIATE transaction, so
    /// concurrent ticks and repeated signals can only win once.
    #[allow(clippy::too_many_arguments)]
    pub fn claim_scheduled_bot_routine(
        &self,
        run_id: &str,
        routine_id: &str,
        expected_next_run_at: i64,
        next_run_at: i64,
        expected_config_revision: i64,
        expected_timezone: Option<&str>,
        now: i64,
    ) -> Result<RoutineClaimOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let meta = tx
            .query_row(
                "SELECT r.name,r.task_type,r.enabled,r.next_run_at,r.config_revision,
                        r.schedule_timezone,r.policy_snapshot_json,
                        b.can_execute_low_risk
                 FROM bot_routines r JOIN bot_profiles b ON b.id=r.bot_id
                 WHERE r.id=?1",
                params![routine_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i32>(2)? != 0,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i32>(7)? != 0,
                    ))
                },
            )
            .optional()?;
        let Some((
            routine_name,
            _task_type,
            enabled,
            stored_next,
            stored_revision,
            stored_timezone,
            snapshot,
            can_execute_low_risk,
        )) = meta
        else {
            return Ok(RoutineClaimOutcome::Stale);
        };
        if !enabled
            || stored_next != Some(expected_next_run_at)
            || stored_revision != expected_config_revision
            || stored_timezone.as_deref() != expected_timezone
        {
            return Ok(RoutineClaimOutcome::Stale);
        }
        if !can_execute_low_risk {
            return Ok(RoutineClaimOutcome::CapabilityDenied);
        }
        let active: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routine_runs
                           WHERE routine_id=?1 AND execution_status IN ('queued','running'))",
            params![routine_id],
            |r| r.get(0),
        )?;
        if active {
            return Ok(RoutineClaimOutcome::Active);
        }
        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routine_runs
                           WHERE routine_id=?1 AND scheduled_at=?2 AND execution_kind='schedule')",
            params![routine_id, expected_next_run_at],
            |r| r.get(0),
        )?;
        if duplicate {
            return Ok(RoutineClaimOutcome::Duplicate);
        }
        let n = tx.execute(
            "UPDATE bot_routines
             SET next_run_at=?2,last_status='queued',updated_at=?3
             WHERE id=?1 AND enabled=1 AND next_run_at=?4
               AND config_revision=?5 AND schedule_timezone IS ?6",
            params![
                routine_id,
                next_run_at,
                now,
                expected_next_run_at,
                expected_config_revision,
                expected_timezone
            ],
        )?;
        if n != 1 {
            return Ok(RoutineClaimOutcome::Stale);
        }
        tx.execute(
            "INSERT INTO bot_routine_runs
                (id,routine_id,bot_id,scheduled_at,started_at,finished_at,routine_name,
                 task_type,config_revision,policy_revision,execution_status,execution_kind,
                 delivery_status,error_code,report_json,playbook_run_id,created_at,updated_at)
             SELECT ?1,r.id,r.bot_id,?2,NULL,NULL,?3,r.task_type,?4,?5,'queued','schedule',
                    'not_requested',NULL,'{}',NULL,?6,?6
             FROM bot_routines r WHERE r.id=?7",
            params![
                run_id,
                expected_next_run_at.max(1),
                routine_name,
                expected_config_revision,
                policy_revision_in_snapshot(&snapshot),
                now,
                routine_id
            ],
        )?;
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_RUN_SELECT} WHERE id=?1"),
            params![run_id],
            map_bot_routine_run,
        )?;
        tx.commit()?;
        Ok(RoutineClaimOutcome::Claimed(Box::new(row)))
    }

    /// Advance a due occurrence without executing it (late, overlap, policy
    /// rejection, timezone change). Returns `None` when another tick or an
    /// operator already moved the definition.
    #[allow(clippy::too_many_arguments)]
    pub fn skip_scheduled_bot_routine(
        &self,
        run_id: &str,
        routine_id: &str,
        expected_next_run_at: i64,
        next_run_at: Option<i64>,
        expected_timezone: Option<&str>,
        new_timezone: Option<&str>,
        error_code: &str,
        disable: bool,
        now: i64,
    ) -> Result<Option<BotRoutineRunRow>> {
        if !disable && next_run_at.is_none() {
            return Ok(None);
        }
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let meta = tx
            .query_row(
                "SELECT r.name,r.task_type,r.enabled,r.next_run_at,r.config_revision,
                        r.schedule_timezone,r.policy_snapshot_json
                 FROM bot_routines r WHERE r.id=?1",
                params![routine_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i32>(2)? != 0,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, String>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            routine_name,
            _task_type,
            enabled,
            stored_next,
            stored_revision,
            stored_timezone,
            snapshot,
        )) = meta
        else {
            return Ok(None);
        };
        if !enabled
            || stored_next != Some(expected_next_run_at)
            || stored_timezone.as_deref() != expected_timezone
        {
            return Ok(None);
        }
        let timezone = match new_timezone {
            Some(tz) => Some(tz.to_string()),
            None => stored_timezone,
        };
        let n = if disable {
            tx.execute(
                "UPDATE bot_routines
                 SET enabled=0,next_run_at=NULL,schedule_timezone=?2,last_status='skipped',
                     last_run_at=?6,config_revision=config_revision+1,updated_at=?3
                 WHERE id=?1 AND enabled=1 AND next_run_at=?4 AND config_revision=?5",
                params![
                    routine_id,
                    timezone,
                    now,
                    expected_next_run_at,
                    stored_revision,
                    now
                ],
            )?
        } else {
            tx.execute(
                "UPDATE bot_routines
                 SET next_run_at=?2,schedule_timezone=?3,last_status='skipped',
                     last_run_at=?7,updated_at=?4
                 WHERE id=?1 AND enabled=1 AND next_run_at=?5 AND config_revision=?6",
                params![
                    routine_id,
                    next_run_at,
                    timezone,
                    now,
                    expected_next_run_at,
                    stored_revision,
                    now
                ],
            )?
        };
        if n != 1 {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO bot_routine_runs
                (id,routine_id,bot_id,scheduled_at,started_at,finished_at,routine_name,
                 task_type,config_revision,policy_revision,execution_status,execution_kind,
                 delivery_status,error_code,report_json,playbook_run_id,created_at,updated_at)
             SELECT ?1,r.id,r.bot_id,?2,NULL,NULL,?3,r.task_type,?4,?5,'skipped','schedule',
                    'not_requested',?6,'{\"schema_version\":1}',NULL,?7,?7
             FROM bot_routines r WHERE r.id=?8",
            params![
                run_id,
                expected_next_run_at.max(1),
                routine_name,
                stored_revision,
                policy_revision_in_snapshot(&snapshot),
                error_code,
                now,
                routine_id
            ],
        )?;
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_RUN_SELECT} WHERE id=?1"),
            params![run_id],
            map_bot_routine_run,
        )?;
        tx.commit()?;
        Ok(Some(row))
    }

    /// Manual run of the saved configuration. `scheduled_at` is the request
    /// wall clock; the unique occurrence key makes same-second duplicates
    /// collide instead of executing twice.
    pub fn claim_manual_bot_routine(
        &self,
        run_id: &str,
        routine_id: &str,
        scheduled_at: i64,
        now: i64,
    ) -> Result<ManualRoutineClaimOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let meta = tx
            .query_row(
                "SELECT r.name,r.task_type,r.config_revision,r.policy_snapshot_json,
                        b.can_execute_low_risk
                 FROM bot_routines r JOIN bot_profiles b ON b.id=r.bot_id
                 WHERE r.id=?1",
                params![routine_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, i32>(4)? != 0,
                    ))
                },
            )
            .optional()?;
        let Some((routine_name, _task_type, config_revision, snapshot, can_execute_low_risk)) =
            meta
        else {
            return Ok(ManualRoutineClaimOutcome::Stale);
        };
        if !can_execute_low_risk {
            return Ok(ManualRoutineClaimOutcome::CapabilityDenied);
        }
        let blocked: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_routine_runs
                           WHERE routine_id=?1
                             AND (execution_status IN ('queued','running')
                                  OR (scheduled_at=?2 AND execution_kind='manual')))",
            params![routine_id, scheduled_at],
            |r| r.get(0),
        )?;
        if blocked {
            return Ok(ManualRoutineClaimOutcome::Active);
        }
        tx.execute(
            "INSERT INTO bot_routine_runs
                (id,routine_id,bot_id,scheduled_at,started_at,finished_at,routine_name,
                 task_type,config_revision,policy_revision,execution_status,execution_kind,
                 delivery_status,error_code,report_json,playbook_run_id,created_at,updated_at)
             SELECT ?1,r.id,r.bot_id,?2,NULL,NULL,?3,r.task_type,?4,?5,'queued','manual',
                    'not_requested',NULL,'{}',NULL,?6,?6
             FROM bot_routines r WHERE r.id=?7",
            params![
                run_id,
                scheduled_at,
                routine_name,
                config_revision,
                policy_revision_in_snapshot(&snapshot),
                now,
                routine_id
            ],
        )?;
        tx.execute(
            "UPDATE bot_routines SET last_status='queued',updated_at=?2 WHERE id=?1",
            params![routine_id, now],
        )?;
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_RUN_SELECT} WHERE id=?1"),
            params![run_id],
            map_bot_routine_run,
        )?;
        tx.commit()?;
        Ok(ManualRoutineClaimOutcome::Claimed(Box::new(row)))
    }

    /// queued → running. `finished_at` must stay NULL; the conditional update
    /// makes a second start (or a recovered receipt) a no-op.
    pub fn start_bot_routine_run(
        &self,
        run_id: &str,
        now: i64,
    ) -> Result<Option<BotRoutineRunRow>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let started_at = now.max(1);
        let n = tx.execute(
            "UPDATE bot_routine_runs
             SET execution_status='running',started_at=?2,updated_at=?2
             WHERE id=?1 AND execution_status='queued'
               AND started_at IS NULL AND finished_at IS NULL",
            params![run_id, started_at],
        )?;
        if n != 1 {
            return Ok(None);
        }
        let routine_id: String = tx.query_row(
            "SELECT routine_id FROM bot_routine_runs WHERE id=?1",
            params![run_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE bot_routines SET last_status='running',last_run_at=?2,updated_at=?2
             WHERE id=?1",
            params![routine_id, started_at],
        )?;
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_RUN_SELECT} WHERE id=?1"),
            params![run_id],
            map_bot_routine_run,
        )?;
        tx.commit()?;
        Ok(Some(row))
    }

    /// Conditional terminal transition. Updates the receipt first and then the
    /// definition's `last_*` summary in the same transaction. Terminal states
    /// can never be rewritten: a mismatched `from_status` affects zero rows.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_bot_routine_run(
        &self,
        run_id: &str,
        from_status: &str,
        to_status: &str,
        error_code: Option<&str>,
        report_json: &str,
        playbook_run_id: Option<&str>,
        now: i64,
    ) -> Result<RoutineFinishOutcome> {
        if !matches!(to_status, "ok" | "failed" | "skipped" | "interrupted") {
            return Err(CoreError::Invalid(format!(
                "非法的例行任务终态 `{to_status}`"
            )));
        }
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = tx
            .query_row(
                "SELECT routine_id,execution_status,started_at,finished_at,scheduled_at
                 FROM bot_routine_runs WHERE id=?1",
                params![run_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((routine_id, status, started_at, _finished_at, _scheduled_at)) = current else {
            return Ok(RoutineFinishOutcome::NotFound);
        };
        if status != from_status {
            return Ok(RoutineFinishOutcome::Conflict);
        }
        let (started, finished) = match (from_status, to_status) {
            ("queued", "skipped") => (None, None),
            ("queued", "interrupted") => {
                let at = now.max(1);
                (Some(at), Some(at))
            }
            ("running", "ok" | "failed" | "interrupted") => {
                let started = started_at.unwrap_or(now.max(1));
                (Some(started), Some(now.max(started).max(1)))
            }
            _ => {
                return Err(CoreError::Invalid(format!(
                    "非法的例行任务状态转换 {from_status}→{to_status}"
                )));
            }
        };
        let n = tx.execute(
            "UPDATE bot_routine_runs
             SET execution_status=?2,started_at=?3,finished_at=?4,error_code=?5,
                 report_json=?6,playbook_run_id=?7,updated_at=?8
             WHERE id=?1 AND execution_status=?9",
            params![
                run_id,
                to_status,
                started,
                finished,
                error_code,
                report_json,
                playbook_run_id,
                now,
                from_status
            ],
        )?;
        if n != 1 {
            return Ok(RoutineFinishOutcome::Conflict);
        }
        // last_run_at for skipped receipts uses the record write time because
        // they never started; finished receipts use their finish time.
        let last_at = finished.unwrap_or(now);
        tx.execute(
            "UPDATE bot_routines SET last_run_at=?2,last_status=?3,updated_at=?4
             WHERE id=?1",
            params![routine_id, last_at, to_status, now],
        )?;
        let row = tx.query_row(
            &format!("{BOT_ROUTINE_RUN_SELECT} WHERE id=?1"),
            params![run_id],
            map_bot_routine_run,
        )?;
        tx.commit()?;
        Ok(RoutineFinishOutcome::Finished(Box::new(row)))
    }

    /// Startup recovery: every queued/running receipt becomes interrupted.
    /// queued receipts get `started_at=finished_at=recovery time`; running
    /// receipts keep their original start. Nothing is re-executed.
    ///
    /// The third value is the list of receipts interrupted by this call, so the
    /// server can dispatch a delivery for them after startup. Receipts that
    /// were already terminal (including a `pending` delivery left by a crash)
    /// are not returned and are never re-sent.
    pub fn recover_orphan_bot_routine_runs(&self) -> Result<(usize, usize, Vec<BotRoutineRunRow>)> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active: Vec<(String, String, String, Option<i64>)> = {
            let mut stmt = tx.prepare(
                "SELECT id,routine_id,execution_status,started_at FROM bot_routine_runs
                 WHERE execution_status IN ('queued','running') ORDER BY id",
            )?;
            stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let ts = now().max(1);
        let mut queued = 0usize;
        let mut running = 0usize;
        let mut interrupted_runs = Vec::new();
        for (id, routine_id, status, started_at) in active {
            let (started, finished) = if status == "queued" {
                queued += 1;
                (ts, ts)
            } else {
                running += 1;
                let started = started_at.unwrap_or(ts);
                (started, ts.max(started))
            };
            let n = tx.execute(
                "UPDATE bot_routine_runs
                 SET execution_status='interrupted',started_at=?2,finished_at=?3,
                     error_code='interrupted',
                     report_json='{\"schema_version\":1,\"interrupted\":true}',updated_at=?3
                 WHERE id=?1 AND execution_status=?4",
                params![id, started, finished, status],
            )?;
            if n == 1 {
                interrupted_runs.push(tx.query_row(
                    &format!("{BOT_ROUTINE_RUN_SELECT} WHERE id=?1"),
                    params![id],
                    map_bot_routine_run,
                )?);
            }
            tx.execute(
                "UPDATE bot_routines SET last_run_at=?2,last_status='interrupted',updated_at=?3
                 WHERE id=?1",
                params![routine_id, finished, ts],
            )?;
        }
        tx.commit()?;
        Ok((queued, running, interrupted_runs))
    }

    /// Retention for terminal receipts only. ok/failed/interrupted use
    /// `finished_at`; skipped has no finish time and uses `updated_at`.
    pub fn prune_bot_routine_runs(&self, before: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute(
            "DELETE FROM bot_routine_runs
             WHERE (execution_status IN ('ok','failed','interrupted')
                    AND finished_at IS NOT NULL AND finished_at < ?1)
                OR (execution_status='skipped' AND updated_at < ?1)",
            params![before],
        )?)
    }

    // ---------- Bot 预设（ADR-067） ----------

    pub fn list_bot_presets(&self, user_id: i64) -> Result<Vec<BotPresetRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, user_id, name, instructions, created_at, updated_at
             FROM bot_presets WHERE user_id=?1 ORDER BY updated_at DESC, id",
        )?;
        let rows = stmt.query_map(params![user_id], map_bot_preset)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Count + insert share one IMMEDIATE transaction so two concurrent creates
    /// cannot both slip past the per-user quota.
    pub fn create_bot_preset(
        &self,
        user_id: i64,
        name: &str,
        instructions: &str,
    ) -> Result<BotPresetRow> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM bot_presets WHERE user_id=?1",
            params![user_id],
            |r| r.get(0),
        )?;
        if count >= 30 {
            return Err(CoreError::Invalid("每个用户最多 30 条预设".into()));
        }
        let id = format!("pr_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        tx.execute(
            "INSERT INTO bot_presets (id,user_id,name,instructions,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?5)",
            params![id, user_id, name, instructions, ts],
        )?;
        let row = tx.query_row(
            "SELECT id,user_id,name,instructions,created_at,updated_at
             FROM bot_presets WHERE id=?1 AND user_id=?2",
            params![id, user_id],
            map_bot_preset,
        )?;
        tx.commit()?;
        Ok(row)
    }

    pub fn update_bot_preset(
        &self,
        user_id: i64,
        id: &str,
        name: &str,
        instructions: &str,
    ) -> Result<Option<BotPresetRow>> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE bot_presets SET name=?3,instructions=?4,updated_at=?5
             WHERE id=?1 AND user_id=?2",
            params![id, user_id, name, instructions, now()],
        )?;
        if n == 0 {
            return Ok(None);
        }
        Ok(conn
            .query_row(
                "SELECT id,user_id,name,instructions,created_at,updated_at
                 FROM bot_presets WHERE id=?1 AND user_id=?2",
                params![id, user_id],
                map_bot_preset,
            )
            .optional()?)
    }

    pub fn delete_bot_preset(&self, user_id: i64, id: &str) -> Result<bool> {
        Ok(self.c()?.execute(
            "DELETE FROM bot_presets WHERE id=?1 AND user_id=?2",
            params![id, user_id],
        )? > 0)
    }

    // ---------- MCP 连接器（ADR-068 v1） ----------

    /// Every connector owned by `user_id`, including auto-created computer
    /// connectors. The connector *list* route filters to `owner_kind='manual'`;
    /// detail/tools/grants look a computer connector up by id through this
    /// same list (or [`Self::get_mcp_connector`]), so filtering here would make
    /// the computer page unable to manage its automatic connector.
    pub fn list_mcp_connectors(&self, user_id: i64) -> Result<Vec<McpConnectorSummary>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT c.id, c.name, c.endpoint, c.enabled, c.status,
                    c.auth_mode, c.owner_kind,
                    (SELECT COUNT(*) FROM mcp_connector_tools t WHERE t.connector_id = c.id),
                    (SELECT COUNT(*) FROM mcp_connector_tools t
                     WHERE t.connector_id = c.id AND t.allowed = 1),
                    (SELECT COUNT(*) FROM bot_connector_grants g
                     JOIN bot_profiles b ON b.id = g.bot_id
                     WHERE g.connector_id = c.id AND g.tool_name = '*' AND g.enabled = 1),
                    c.last_checked_at, c.last_error
             FROM mcp_connectors c
             WHERE c.user_id = ?1
             ORDER BY c.created_at, c.id",
        )?;
        let rows = stmt.query_map(params![user_id], map_mcp_connector_summary)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The connector page's list: manual connectors only. Computer-owned
    /// connectors stay reachable by id and are managed from the computer page.
    pub fn list_manual_mcp_connectors(&self, user_id: i64) -> Result<Vec<McpConnectorSummary>> {
        Ok(self
            .list_mcp_connectors(user_id)?
            .into_iter()
            .filter(|connector| connector.owner_kind == "manual")
            .collect())
    }

    pub fn get_mcp_connector(&self, user_id: i64, id: &str) -> Result<Option<McpConnectorRow>> {
        Ok(self
            .c()?
            .query_row(
                "SELECT id, user_id, name, endpoint, auth_mode,
                        credential_enc, enabled, status, last_error,
                        last_checked_at, created_at, updated_at, owner_kind, owner_ref
                 FROM mcp_connectors WHERE id = ?1 AND user_id = ?2",
                params![id, user_id],
                map_mcp_connector,
            )
            .optional()?)
    }

    /// Count + insert share one IMMEDIATE transaction so two concurrent creates
    /// cannot both slip past the per-user quota. New connectors always start
    /// `untested`; `enabled` is the caller's explicit choice.
    #[allow(clippy::too_many_arguments)]
    pub fn create_mcp_connector(
        &self,
        user_id: i64,
        name: &str,
        endpoint: &str,
        auth_mode: &str,
        credential_enc: Option<&[u8]>,
        enabled: bool,
    ) -> Result<McpConnectorRow> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM mcp_connectors WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )?;
        if count >= 20 {
            return Err(CoreError::Invalid("每个用户最多 20 个连接器".into()));
        }
        let id = format!("mcp_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        tx.execute(
            "INSERT INTO mcp_connectors
                (id, user_id, name, endpoint, auth_mode, credential_enc,
                 enabled, status, last_error, last_checked_at, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,'untested',NULL,NULL,?8,?8)",
            params![
                id,
                user_id,
                name,
                endpoint,
                auth_mode,
                credential_enc,
                enabled as i32,
                ts
            ],
        )?;
        let row = tx.query_row(
            "SELECT id, user_id, name, endpoint, auth_mode,
                    credential_enc, enabled, status, last_error,
                    last_checked_at, created_at, updated_at, owner_kind, owner_ref
             FROM mcp_connectors WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
            map_mcp_connector,
        )?;
        tx.commit()?;
        Ok(row)
    }

    /// Insert the automatic MCP connector behind one cloud computer. These
    /// connectors have `owner_kind='computer'` and `owner_ref=<computer id>`,
    /// do not consume the per-user manual quota and are hidden from the
    /// connector list, but remain reachable by id for tools and grants.
    pub fn create_computer_connector(
        &self,
        user_id: i64,
        computer_id: &str,
        name: &str,
        endpoint: &str,
        credential_enc: &[u8],
    ) -> Result<McpConnectorRow> {
        let conn = self.c()?;
        let id = format!("mcp_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        conn.execute(
            "INSERT INTO mcp_connectors
                (id, user_id, name, endpoint, auth_mode, credential_enc,
                 enabled, status, last_error, last_checked_at, created_at, updated_at,
                 owner_kind, owner_ref)
             VALUES (?1,?2,?3,?4,'bearer',?5,0,'untested',NULL,NULL,?6,?6,
                     'computer',?7)",
            params![id, user_id, name, endpoint, credential_enc, ts, computer_id],
        )?;
        Ok(conn.query_row(
            "SELECT id, user_id, name, endpoint, auth_mode,
                    credential_enc, enabled, status, last_error,
                    last_checked_at, created_at, updated_at, owner_kind, owner_ref
             FROM mcp_connectors WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
            map_mcp_connector,
        )?)
    }

    /// Full-field update keyed by (id, user_id). The caller owns reset
    /// semantics (status/error/tools); `created_at` never changes.
    pub fn update_mcp_connector(&self, row: &McpConnectorRow) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE mcp_connectors
             SET name = ?3, endpoint = ?4, auth_mode = ?5,
                 credential_enc = ?6, enabled = ?7, status = ?8,
                 last_error = ?9, last_checked_at = ?10, updated_at = ?11
             WHERE id = ?1 AND user_id = ?2",
            params![
                row.id,
                row.user_id,
                row.name,
                row.endpoint,
                row.auth_mode,
                row.credential_enc,
                row.enabled as i32,
                row.status,
                row.last_error,
                row.last_checked_at,
                now()
            ],
        )? > 0)
    }

    pub fn set_mcp_connector_status(
        &self,
        user_id: i64,
        id: &str,
        status: &str,
        last_error: Option<&str>,
        last_checked_at: Option<i64>,
    ) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE mcp_connectors
             SET status = ?3, last_error = ?4, last_checked_at = ?5, updated_at = ?6
             WHERE id = ?1 AND user_id = ?2",
            params![id, user_id, status, last_error, last_checked_at, now()],
        )? > 0)
    }

    pub fn delete_mcp_connector(&self, user_id: i64, id: &str) -> Result<bool> {
        Ok(self.c()?.execute(
            "DELETE FROM mcp_connectors WHERE id = ?1 AND user_id = ?2",
            params![id, user_id],
        )? > 0)
    }

    /// Replace a connector's discovered tool set in one transaction. Existing
    /// same-name tools keep their `allowed` flag; tools missing from the new
    /// list are removed. Returns `false` when the connector is not owned by
    /// `user_id` (no writes happen).
    pub fn replace_mcp_connector_tools(
        &self,
        user_id: i64,
        id: &str,
        tools: &[(String, String, String, Option<bool>)],
    ) -> Result<bool> {
        self.replace_mcp_connector_tools_with_default(user_id, id, tools, false)
    }

    /// Same as [`Self::replace_mcp_connector_tools`], but `default_allowed`
    /// controls whether newly discovered tools start allowlisted. Session
    /// computers pass `true`; write tools are still approved per call by the
    /// Agent risk gate.
    pub fn replace_mcp_connector_tools_with_default(
        &self,
        user_id: i64,
        id: &str,
        tools: &[(String, String, String, Option<bool>)],
        default_allowed: bool,
    ) -> Result<bool> {
        let mut seen = std::collections::HashSet::new();
        let unique: Vec<&(String, String, String, Option<bool>)> =
            tools.iter().filter(|t| seen.insert(t.0.as_str())).collect();
        if unique.len() > 200 {
            return Err(CoreError::Invalid("每个连接器最多 200 个工具".into()));
        }
        let default_allowed = i32::from(default_allowed);
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM mcp_connectors WHERE id = ?1 AND user_id = ?2)",
            params![id, user_id],
            |r| r.get(0),
        )?;
        if !owned {
            return Ok(false);
        }
        let existing: Vec<String> = {
            let mut stmt =
                tx.prepare("SELECT name FROM mcp_connector_tools WHERE connector_id = ?1")?;
            stmt.query_map(params![id], |r| r.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let keep: std::collections::HashSet<&str> = unique.iter().map(|t| t.0.as_str()).collect();
        for name in existing {
            if !keep.contains(name.as_str()) {
                tx.execute(
                    "DELETE FROM mcp_connector_tools WHERE connector_id = ?1 AND name = ?2",
                    params![id, name],
                )?;
            }
        }
        let ts = now();
        for (name, description, input_schema, read_only) in unique {
            tx.execute(
                "INSERT INTO mcp_connector_tools
                    (connector_id, name, description, input_schema, read_only, allowed, discovered_at)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)
                 ON CONFLICT(connector_id, name) DO UPDATE SET
                    description = excluded.description,
                    input_schema = excluded.input_schema,
                    read_only = excluded.read_only,
                    allowed = CASE
                        WHEN ?6 = 1 THEN 1
                        WHEN excluded.read_only = 1 THEN mcp_connector_tools.allowed
                        ELSE 0
                    END,
                    discovered_at = excluded.discovered_at",
                params![id, name, description, input_schema, read_only, default_allowed, ts],
            )?;
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn list_mcp_connector_tools(
        &self,
        user_id: i64,
        id: &str,
    ) -> Result<Vec<McpConnectorToolRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT t.connector_id, t.name, t.description, t.input_schema,
                    t.read_only, t.allowed, t.discovered_at
             FROM mcp_connector_tools t
             JOIN mcp_connectors c ON c.id = t.connector_id
             WHERE t.connector_id = ?1 AND c.user_id = ?2
             ORDER BY t.name",
        )?;
        let rows = stmt.query_map(params![id, user_id], map_mcp_connector_tool)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Toggle the connector-level allowlist entry. Read-only enforcement lives
    /// in the route; this returns whether a matching tool row was updated.
    pub fn set_mcp_tool_allowed(
        &self,
        user_id: i64,
        connector_id: &str,
        name: &str,
        allowed: bool,
    ) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE mcp_connector_tools SET allowed = ?3
             WHERE connector_id = ?1 AND name = ?2
               AND connector_id IN (SELECT id FROM mcp_connectors WHERE user_id = ?4)",
            params![connector_id, name, allowed as i32, user_id],
        )? > 0)
    }

    /// Every Bot of this user with its wildcard grant state.
    /// `None` means the connector does not belong to the user.
    pub fn list_mcp_grants(
        &self,
        user_id: i64,
        connector_id: &str,
    ) -> Result<Option<Vec<McpGrantRow>>> {
        let conn = self.c()?;
        let owned: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM mcp_connectors WHERE id = ?1 AND user_id = ?2)",
            params![connector_id, user_id],
            |r| r.get(0),
        )?;
        if !owned {
            return Ok(None);
        }
        let mut stmt = conn.prepare(
            "SELECT b.id, COALESCE(g.enabled, 0)
             FROM bot_profiles b
             LEFT JOIN bot_connector_grants g
               ON g.bot_id = b.id AND g.connector_id = ?2 AND g.tool_name = '*'
             WHERE b.user_id = ?1
             ORDER BY b.created_at, b.id",
        )?;
        let rows = stmt.query_map(params![user_id, connector_id], |r| {
            Ok(McpGrantRow {
                bot_id: r.get(0)?,
                enabled: r.get::<_, i32>(1)? != 0,
            })
        })?;
        Ok(Some(rows.collect::<rusqlite::Result<Vec<_>>>()?))
    }

    /// Grant or revoke one Bot's access to a connector. Both sides must belong
    /// to `user_id`; otherwise `false`.
    pub fn set_mcp_grant(
        &self,
        user_id: i64,
        connector_id: &str,
        bot_id: &str,
        enabled: bool,
    ) -> Result<bool> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let connector_owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM mcp_connectors WHERE id = ?1 AND user_id = ?2)",
            params![connector_id, user_id],
            |r| r.get(0),
        )?;
        let bot_ok: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_profiles WHERE id = ?1 AND user_id = ?2)",
            params![bot_id, user_id],
            |r| r.get(0),
        )?;
        if !connector_owned || !bot_ok {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO bot_connector_grants
                (bot_id, connector_id, tool_name, enabled, created_at)
             VALUES (?1, ?2, '*', ?3, ?4)
             ON CONFLICT(bot_id, connector_id, tool_name) DO UPDATE SET
                enabled = excluded.enabled",
            params![bot_id, connector_id, enabled as i32, now()],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Connector tools visible to one Bot outside a session context: manual
    /// connectors plus pre-v32 manual computers (`session_id IS NULL`).
    /// Session computers are deliberately excluded.
    pub fn list_mcp_tools_for_bot(&self, user_id: i64, bot_id: &str) -> Result<Vec<McpAgentTool>> {
        self.list_mcp_tools_for_bot_session(user_id, bot_id, None)
    }

    /// Connector tools visible to one Bot from `session_id`. Manual connectors
    /// stay visible; a computer connector is visible only when it belongs to
    /// this exact session. `None` returns tools outside any session.
    pub fn list_mcp_tools_for_bot_session(
        &self,
        user_id: i64,
        bot_id: &str,
        session_id: Option<&str>,
    ) -> Result<Vec<McpAgentTool>> {
        let conn = self.c()?;
        let sql = format!("{MCP_AGENT_TOOL_SQL} ORDER BY c.created_at, c.id, t.name");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![user_id, bot_id, session_id], map_mcp_agent_tool)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Single-tool recheck for the same gates as
    /// [`Self::list_mcp_tools_for_bot`] (no session context).
    pub fn get_mcp_tool_for_bot(
        &self,
        user_id: i64,
        bot_id: &str,
        connector_id: &str,
        tool_name: &str,
    ) -> Result<Option<McpAgentTool>> {
        self.get_mcp_tool_for_bot_session(user_id, bot_id, connector_id, tool_name, None)
    }

    /// Single-tool recheck with the same session scoping as
    /// [`Self::list_mcp_tools_for_bot_session`].
    pub fn get_mcp_tool_for_bot_session(
        &self,
        user_id: i64,
        bot_id: &str,
        connector_id: &str,
        tool_name: &str,
        session_id: Option<&str>,
    ) -> Result<Option<McpAgentTool>> {
        let conn = self.c()?;
        let sql = format!("{MCP_AGENT_TOOL_SQL} AND c.id = ?4 AND t.name = ?5");
        Ok(conn
            .query_row(
                &sql,
                params![user_id, bot_id, session_id, connector_id, tool_name],
                map_mcp_agent_tool,
            )
            .optional()?)
    }

    // ---------- 云电脑（ADR-069 P1） ----------

    pub fn list_computers(&self, owner_user_id: i64) -> Result<Vec<ComputerRow>> {
        let conn = self.c()?;
        let sql = format!(
            "SELECT {COMPUTER_COLUMNS} FROM computers
             WHERE owner_user_id = ?1 ORDER BY created_at, id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![owner_user_id], map_computer)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Every computer on the machine, regardless of owner. The supervisor uses
    /// this for global port/display allocation and startup reconciliation;
    /// routes must use [`Self::list_computers`] to keep owner scoping.
    pub fn list_all_computers(&self) -> Result<Vec<ComputerRow>> {
        let conn = self.c()?;
        let sql = format!("SELECT {COMPUTER_COLUMNS} FROM computers ORDER BY created_at, id");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_computer)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn get_computer(&self, owner_user_id: i64, id: &str) -> Result<Option<ComputerRow>> {
        let conn = self.c()?;
        query_computer(&conn, owner_user_id, id)
    }

    /// One session owns at most one computer (partial unique index).
    pub fn get_computer_by_session(
        &self,
        owner_user_id: i64,
        session_id: &str,
    ) -> Result<Option<ComputerRow>> {
        let conn = self.c()?;
        Ok(conn
            .query_row(
                &format!(
                    "SELECT {COMPUTER_COLUMNS} FROM computers
                     WHERE owner_user_id = ?1 AND session_id = ?2"
                ),
                params![owner_user_id, session_id],
                map_computer,
            )
            .optional()?)
    }

    /// Delete auto-created connectors whose computer row is gone (for example
    /// after a session cascade). Manual connectors never match `owner_kind`.
    pub fn delete_orphan_computer_connectors(&self) -> Result<u64> {
        Ok(self.c()?.execute(
            "DELETE FROM mcp_connectors
             WHERE owner_kind = 'computer'
               AND (owner_ref IS NULL OR owner_ref NOT IN (SELECT id FROM computers))",
            [],
        )? as u64)
    }

    /// Create one computer. Manual quota counts, port/display uniqueness and
    /// the insert share one IMMEDIATE transaction, so two concurrent creates
    /// cannot both pass the check. Deleting a computer releases its slots.
    ///
    /// `session_id` binds the row to one Agent session: those computers skip
    /// the per-user / whole-machine manual quota but still occupy display and
    /// port slots. `computers.session_id` is UNIQUE, so one session owns at
    /// most one computer.
    #[allow(clippy::too_many_arguments)]
    pub fn create_computer(
        &self,
        owner_user_id: i64,
        name: &str,
        bot_id: Option<&str>,
        session_id: Option<&str>,
        runtime: &str,
        display: &str,
        mcp_port: i64,
        vnc_port: i64,
        rfb_port: i64,
        connector_id: Option<&str>,
        allowed_hosts: &str,
        memory_mb: Option<i64>,
        cpus: Option<f64>,
        vnc_password_enc: Option<&[u8]>,
    ) -> Result<ComputerRow> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(CoreError::Invalid("云电脑名称需为 1..60 个字符".into()));
        }
        if name.chars().any(char::is_control) {
            return Err(CoreError::Invalid(
                "云电脑名称不能包含换行、制表符等控制字符".into(),
            ));
        }
        if !matches!(runtime, "process" | "podman") {
            return Err(CoreError::Invalid("运行时只能是 process 或 podman".into()));
        }
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if session_id.is_none() {
            let per_user: i64 = tx.query_row(
                "SELECT COUNT(*) FROM computers WHERE owner_user_id = ?1 AND session_id IS NULL",
                params![owner_user_id],
                |r| r.get(0),
            )?;
            if per_user >= 3 {
                return Err(CoreError::Invalid("每个用户最多 3 台云电脑".into()));
            }
            let total: i64 = tx.query_row(
                "SELECT COUNT(*) FROM computers WHERE session_id IS NULL",
                [],
                |r| r.get(0),
            )?;
            if total >= 8 {
                return Err(CoreError::Invalid("整机最多 8 台云电脑".into()));
            }
        }
        let conflict: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM computers
                WHERE display = ?1 OR mcp_port = ?2 OR vnc_port = ?3 OR rfb_port = ?4
             )",
            params![display, mcp_port, vnc_port, rfb_port],
            |r| r.get(0),
        )?;
        if conflict {
            return Err(CoreError::Invalid("端口或显示号已被其它云电脑占用".into()));
        }
        let id = format!("cmp_{}", &crate::auth::generate_token()[..16]);
        let ts = now();
        tx.execute(
            "INSERT INTO computers
                (id, owner_user_id, bot_id, session_id, name, runtime, status, display, mcp_port,
                 vnc_port, rfb_port, connector_id, allowed_hosts, memory_mb, cpus,
                 vnc_password_enc, last_started_at, last_active_at, last_error,
                 created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,'stopped',?7,?8,?9,?10,?11,?12,?13,?14,?15,
                     NULL,NULL,NULL,?16,?16)",
            params![
                id,
                owner_user_id,
                bot_id,
                session_id,
                name,
                runtime,
                display,
                mcp_port,
                vnc_port,
                rfb_port,
                connector_id,
                allowed_hosts,
                memory_mb,
                cpus,
                vnc_password_enc,
                ts
            ],
        )?;
        let row = tx.query_row(
            &format!(
                "SELECT {COMPUTER_COLUMNS} FROM computers
                 WHERE id = ?1 AND owner_user_id = ?2"
            ),
            params![id, owner_user_id],
            map_computer,
        )?;
        tx.commit()?;
        Ok(row)
    }

    /// Partial update of the user-editable fields. `None` leaves a field
    /// untouched; `Some(None)` clears a nullable one. Display/ports/status are
    /// owned by the supervisor and cannot be changed here.
    #[allow(clippy::too_many_arguments)]
    pub fn update_computer(
        &self,
        owner_user_id: i64,
        id: &str,
        name: Option<&str>,
        bot_id: Option<Option<&str>>,
        allowed_hosts: Option<&str>,
        memory_mb: Option<Option<i64>>,
        cpus: Option<Option<f64>>,
    ) -> Result<Option<ComputerRow>> {
        let conn = self.c()?;
        let Some(current) = query_computer(&conn, owner_user_id, id)? else {
            return Ok(None);
        };
        let name = name.map(str::trim).unwrap_or(&current.name);
        if name.is_empty() || name.chars().count() > 60 {
            return Err(CoreError::Invalid("云电脑名称需为 1..60 个字符".into()));
        }
        if name.chars().any(char::is_control) {
            return Err(CoreError::Invalid(
                "云电脑名称不能包含换行、制表符等控制字符".into(),
            ));
        }
        conn.execute(
            "UPDATE computers
             SET name = ?3, bot_id = ?4, allowed_hosts = ?5, memory_mb = ?6,
                 cpus = ?7, updated_at = ?8
             WHERE id = ?1 AND owner_user_id = ?2",
            params![
                id,
                owner_user_id,
                name,
                bot_id.unwrap_or(current.bot_id.as_deref()),
                allowed_hosts.unwrap_or(&current.allowed_hosts),
                memory_mb.unwrap_or(current.memory_mb),
                cpus.unwrap_or(current.cpus),
                now()
            ],
        )?;
        query_computer(&conn, owner_user_id, id)
    }

    /// Backfill the computer's automatic connector after both rows exist.
    pub fn set_computer_connector(
        &self,
        owner_user_id: i64,
        id: &str,
        connector_id: &str,
    ) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE computers SET connector_id = ?3, updated_at = ?4
             WHERE id = ?1 AND owner_user_id = ?2",
            params![id, owner_user_id, connector_id, now()],
        )? > 0)
    }

    /// Update status and (optionally) timestamps. `last_error` is always
    /// written, so passing `None` clears it. `last_started_at` /
    /// `last_active_at` only move when a value is supplied.
    pub fn set_computer_status(
        &self,
        owner_user_id: i64,
        id: &str,
        status: &str,
        last_error: Option<&str>,
        last_started_at: Option<i64>,
        last_active_at: Option<i64>,
    ) -> Result<bool> {
        if !COMPUTER_STATUSES.contains(&status) {
            return Err(CoreError::Invalid("未知的云电脑状态".into()));
        }
        Ok(self.c()?.execute(
            "UPDATE computers
             SET status = ?3, last_error = ?4,
                 last_started_at = COALESCE(?5, last_started_at),
                 last_active_at = COALESCE(?6, last_active_at),
                 updated_at = ?7
             WHERE id = ?1 AND owner_user_id = ?2",
            params![
                id,
                owner_user_id,
                status,
                last_error,
                last_started_at,
                last_active_at,
                now()
            ],
        )? > 0)
    }

    /// Mark one computer as recently active. The viewer proxy / idle stopper
    /// will call this; P1 routes only expose the read/write lifecycle.
    pub fn touch_computer_active(&self, owner_user_id: i64, id: &str) -> Result<bool> {
        Ok(self.c()?.execute(
            "UPDATE computers SET last_active_at = ?3, updated_at = ?3
             WHERE id = ?1 AND owner_user_id = ?2",
            params![id, owner_user_id, now()],
        )? > 0)
    }

    /// Delete the computer row. The automatic connector is deleted by the
    /// supervisor first; if it is removed directly the FK clears
    /// `computers.connector_id`, and deleting a user cascades both rows.
    pub fn delete_computer(&self, owner_user_id: i64, id: &str) -> Result<bool> {
        Ok(self.c()?.execute(
            "DELETE FROM computers WHERE id = ?1 AND owner_user_id = ?2",
            params![id, owner_user_id],
        )? > 0)
    }

    // ---------- 云电脑观看/接管租约（ADR-069 P1.2） ----------

    /// One computer the user may open in the viewer.
    pub fn get_computer_for_user(&self, user_id: i64, id: &str) -> Result<Option<ComputerRow>> {
        Ok(self
            .c()?
            .query_row(
                &format!(
                    "SELECT {COMPUTER_COLUMNS} FROM computers WHERE id = ?2 AND owner_user_id = ?1"
                ),
                params![user_id, id],
                map_computer,
            )
            .optional()?)
    }

    pub fn insert_run(&self, r: &RunRecord) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO playbook_runs
                (id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at, username, params, report, acked_at, bot_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
            params![
                r.id,
                r.playbook_id,
                r.playbook_name,
                r.status,
                r.dry_run as i32,
                r.trigger,
                r.started_at,
                r.finished_at,
                r.username,
                r.params,
                r.report,
                r.acked_at,
                r.bot_id.clone(),
            ],
        )?;
        Ok(())
    }

    pub fn finish_run(&self, id: &str, status: &str, report: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE playbook_runs SET status = ?1, report = ?2, finished_at = ?3 WHERE id = ?4",
            params![status, report, now(), id],
        )?;
        Ok(())
    }

    /// 按剧本筛选的最近执行记录。`playbook_id` 为 `None` 时等价于 `list_runs(limit)`。
    ///
    /// 过滤必须发生在 SQL 里：先取最近 N 条再在内存里筛，冷门剧本最近一次执行
    /// 只要落在那 N 条之外，结果就是空——记录明明存在，用户却看不到。
    pub fn list_runs_filtered(
        &self,
        limit: u32,
        playbook_id: Option<&str>,
    ) -> Result<Vec<RunRecord>> {
        let conn = self.c()?;
        let mut out = Vec::new();
        // 两条 SQL 而不是 `WHERE (?1 IS NULL OR playbook_id = ?1)`：后者会让
        // SQLite 用不上 idx_runs_playbook，退化成扫最近的若干行再逐条判断。
        match playbook_id {
            Some(pid) => {
                let mut stmt = conn.prepare(
                    "SELECT id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at,
                            username, params, report, acked_at, bot_id
                     FROM playbook_runs WHERE playbook_id = ?1
                     ORDER BY started_at DESC, rowid DESC LIMIT ?2",
                )?;
                let rows = stmt.query_map(params![pid, limit], row_to_run)?;
                for r in rows {
                    out.push(r?);
                }
            }
            None => {
                let mut stmt = conn.prepare(
                    "SELECT id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at,
                            username, params, report, acked_at, bot_id
                     FROM playbook_runs ORDER BY started_at DESC, rowid DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit], row_to_run)?;
                for r in rows {
                    out.push(r?);
                }
            }
        }
        Ok(out)
    }

    pub fn list_runs_for_bot(
        &self,
        limit: u32,
        playbook_id: Option<&str>,
        bot_id: &str,
    ) -> Result<Vec<RunRecord>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare("SELECT id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at, username, params, report, acked_at, bot_id FROM playbook_runs WHERE bot_id=?1 AND (?2 IS NULL OR playbook_id=?2) ORDER BY started_at DESC, rowid DESC LIMIT ?3")?;
        let rows = stmt.query_map(params![bot_id, playbook_id, limit], row_to_run)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_runs(&self, limit: u32) -> Result<Vec<RunRecord>> {
        self.list_runs_filtered(limit, None)
    }

    pub fn get_run(&self, id: &str) -> Result<Option<RunRecord>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at,
                    username, params, report, acked_at, bot_id
             FROM playbook_runs WHERE id = ?1",
            params![id],
            row_to_run,
        )
        .optional()
        .map_err(Into::into)
    }

    /// 只改状态（queued → running，或排队中被中止 → cancelled）。
    pub fn set_run_status(&self, id: &str, status: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE playbook_runs SET status = ?1 WHERE id = ?2",
            params![status, id],
        )?;
        Ok(())
    }

    /// 只改报告，不动状态与 finished_at。每完成一步调一次——
    /// 进程此刻崩掉，库里留下的是已经跑完的步骤，而不是空数组。
    pub fn update_run_report(&self, id: &str, report: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE playbook_runs SET report = ?1 WHERE id = ?2",
            params![report, id],
        )?;
        Ok(())
    }

    /// status 为 queued / running 的记录，按 started_at 升序。
    pub fn list_active_runs(&self) -> Result<Vec<RunRecord>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at,
                    username, params, report, acked_at, bot_id
             FROM playbook_runs WHERE status IN ('queued', 'running')
             ORDER BY started_at ASC, rowid ASC",
        )?;
        let rows = stmt.query_map([], row_to_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 启动时收尾上一进程留下的悬空记录。
    ///
    /// `queued` → `cancelled`（这次执行没有开始），`running` → `interrupted`
    /// （结果未知，等人工检查）。**不自动回滚、不自动续跑**：进程是在两次
    /// 落库之间死的，最后一步是否生效不可知，基于不确定状态做补偿可能把
    /// 一个完好的站点下线。
    ///
    /// 返回 (取消了几条, 标记中断了几条)。
    pub fn recover_orphan_runs(&self) -> Result<(usize, usize)> {
        let active = self.list_active_runs()?;
        let ts = now();
        let mut cancelled = 0usize;
        let mut interrupted = 0usize;

        for r in active {
            let (status, text) = if r.status == "queued" {
                cancelled += 1;
                ("cancelled", "面板重启，这次执行没有开始")
            } else {
                interrupted += 1;
                (
                    "interrupted",
                    "面板在执行过程中重启。已完成的步骤见上；之后的步骤是否执行、是否生效未知，请人工检查。",
                )
            };

            // 坏 JSON 不能让启动失败：当作空数组处理。
            let mut report: Vec<serde_json::Value> =
                serde_json::from_str(&r.report).unwrap_or_default();
            report.push(serde_json::json!({
                "id": "-",
                "name": "面板重启",
                "status": status,
                "deferred": false,
                "text": text,
            }));
            let report = serde_json::to_string(&report).unwrap_or_else(|_| "[]".into());

            let conn = self.c()?;
            conn.execute(
                "UPDATE playbook_runs
                 SET status = ?1, report = ?2, finished_at = COALESCE(finished_at, ?3)
                 WHERE id = ?4",
                params![status, report, ts, r.id],
            )?;
        }
        Ok((cancelled, interrupted))
    }

    /// 把一条记录标记为「已检查」。只对 failed / interrupted / cancelled 有效，
    /// 返回是否改到了。已经标记过的再点一次返回 false。
    pub fn ack_run(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE playbook_runs SET acked_at = ?1
             WHERE id = ?2 AND acked_at IS NULL
               AND status IN ('failed', 'interrupted', 'cancelled')",
            params![now(), id],
        )?;
        Ok(n > 0)
    }

    /// 需要人看一眼的：近 7 天内 acked_at 为空，且
    /// （status = interrupted，或 status = failed 且 trigger = 'scheduler'）。
    /// 手动触发的失败是用户自己点出来的，他当场就看见了；定时触发的失败
    /// 没人盯着，才会藏在列表里。
    pub fn list_runs_needing_attention(&self, limit: u32) -> Result<Vec<RunRecord>> {
        let conn = self.c()?;
        let cutoff = now() - 7 * 24 * 3600;
        let mut stmt = conn.prepare(
            "SELECT id, playbook_id, playbook_name, status, dry_run, trigger, started_at, finished_at,
                    username, params, report, acked_at, bot_id
             FROM playbook_runs
             WHERE acked_at IS NULL
               AND started_at >= ?1
               AND (status = 'interrupted' OR (status = 'failed' AND trigger = 'scheduler'))
             ORDER BY started_at DESC, rowid DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![cutoff, limit], row_to_run)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upsert_custom_playbook(&self, id: &str, yaml: &str) -> Result<()> {
        let conn = self.c()?;
        let ts = now();
        conn.execute(
            "INSERT INTO custom_playbooks (id, yaml, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO UPDATE SET yaml = excluded.yaml, updated_at = excluded.updated_at",
            params![id, yaml, ts],
        )?;
        Ok(())
    }

    pub fn list_custom_playbooks(&self) -> Result<Vec<(String, String)>> {
        let conn = self.c()?;
        let mut stmt =
            conn.prepare("SELECT id, yaml FROM custom_playbooks ORDER BY created_at ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn delete_custom_playbook(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM custom_playbooks WHERE id = ?1", params![id])? > 0)
    }

    // ---------- 执行提案 ----------

    pub fn insert_draft(&self, d: &DraftRecord) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO playbook_drafts
                (id, playbook_id, playbook_name, title, reason, params, dry_report, status,
                 created_by, created_at, decided_at, decided_by, run_id, bot_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,NULL,NULL,NULL,?11)",
            params![
                d.id,
                d.playbook_id,
                d.playbook_name,
                d.title,
                d.reason,
                d.params,
                d.dry_report,
                d.status,
                d.created_by,
                d.created_at,
                d.bot_id.clone(),
            ],
        )?;
        Ok(())
    }

    pub fn get_draft(&self, id: &str) -> Result<Option<DraftRecord>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, playbook_id, playbook_name, title, reason, params, dry_report, status,
                    created_by, created_at, decided_at, decided_by, run_id, bot_id
             FROM playbook_drafts WHERE id = ?1",
            params![id],
            map_draft,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_drafts(&self, status: Option<&str>, limit: u32) -> Result<Vec<DraftRecord>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, playbook_id, playbook_name, title, reason, params, dry_report, status,
                    created_by, created_at, decided_at, decided_by, run_id, bot_id
             FROM playbook_drafts
             WHERE (?1 IS NULL OR status = ?1)
             ORDER BY created_at DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![status, limit], map_draft)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn list_drafts_for_bot(
        &self,
        status: Option<&str>,
        limit: u32,
        bot_id: &str,
    ) -> Result<Vec<DraftRecord>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare("SELECT id, playbook_id, playbook_name, title, reason, params, dry_report, status, created_by, created_at, decided_at, decided_by, run_id, bot_id FROM playbook_drafts WHERE bot_id=?1 AND (?2 IS NULL OR status=?2) ORDER BY created_at DESC LIMIT ?3")?;
        let rows = stmt.query_map(params![bot_id, status, limit], map_draft)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 决策一条提案。只有状态仍是 draft 的才允许改——这是幂等与防并发的关键：
    /// 两个人同时点「批准」，只有一个能改到。
    pub fn decide_draft(
        &self,
        id: &str,
        status: &str,
        decided_by: &str,
        run_id: Option<&str>,
    ) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE playbook_drafts
             SET status = ?1, decided_at = ?2, decided_by = ?3, run_id = ?4
             WHERE id = ?5 AND status = 'draft'",
            params![status, now(), decided_by, run_id, id],
        )?;
        Ok(n > 0)
    }

    /// 批准之后、执行完成之后回填 run_id。与 `decide_draft` 分开是因为
    /// 那个方法带 `status = 'draft'` 条件（用于抢占），这里只是补一个字段。
    pub fn attach_draft_run(&self, id: &str, run_id: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE playbook_drafts SET run_id = ?1 WHERE id = ?2",
            params![run_id, id],
        )?;
        Ok(())
    }

    // ---------- 纳管记录 ----------

    /// 登记一条纳管。同 kind+key 已存在则覆盖——重复纳管应当是幂等的。
    pub fn upsert_managed(&self, m: &ManagedRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO managed_resources (id, kind, key, paths, meta, created_by, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(kind, key) DO UPDATE SET
                paths = excluded.paths,
                meta = excluded.meta,
                created_by = excluded.created_by,
                created_at = excluded.created_at",
            params![
                m.id,
                m.kind,
                m.key,
                m.paths,
                m.meta,
                m.created_by,
                m.created_at
            ],
        )?;
        Ok(())
    }

    pub fn list_managed(&self) -> Result<Vec<ManagedRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, kind, key, paths, meta, created_by, created_at
             FROM managed_resources ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ManagedRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                key: r.get(2)?,
                paths: r.get(3)?,
                meta: r.get(4)?,
                created_by: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get_managed(&self, kind: &str) -> Result<Option<ManagedRow>> {
        Ok(self.list_managed()?.into_iter().find(|m| m.kind == kind))
    }

    pub fn delete_managed(&self, kind: &str) -> Result<bool> {
        let conn = self.c()?;
        Ok(conn.execute(
            "DELETE FROM managed_resources WHERE kind = ?1",
            params![kind],
        )? > 0)
    }

    // ---------- 定时计划 ----------

    pub fn insert_schedule(&self, sc: &ScheduleRecord) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO playbook_schedules
                (id, playbook_id, params, cron, enabled, next_run_at, last_run_at, last_status,
                 created_by, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![
                sc.id,
                sc.playbook_id,
                sc.params,
                sc.cron,
                sc.enabled as i32,
                sc.next_run_at,
                sc.last_run_at,
                sc.last_status,
                sc.created_by,
                sc.created_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_schedule(&self, id: &str) -> Result<Option<ScheduleRecord>> {
        let conn = self.c()?;
        conn.query_row(
            "SELECT id, playbook_id, params, cron, enabled, next_run_at, last_run_at, last_status,
                    created_by, created_at
             FROM playbook_schedules WHERE id = ?1",
            params![id],
            map_schedule,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_schedules(&self) -> Result<Vec<ScheduleRecord>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, playbook_id, params, cron, enabled, next_run_at, last_run_at, last_status,
                    created_by, created_at
             FROM playbook_schedules ORDER BY created_at ASC",
        )?;
        let rows = stmt.query_map([], map_schedule)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_schedule(
        &self,
        id: &str,
        cron: &str,
        params: &str,
        enabled: bool,
        next_run_at: i64,
    ) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE playbook_schedules
             SET cron = ?1, params = ?2, enabled = ?3, next_run_at = ?4
             WHERE id = ?5",
            params![cron, params, enabled as i32, next_run_at, id],
        )?;
        Ok(n > 0)
    }

    pub fn delete_schedule(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM playbook_schedules WHERE id = ?1", params![id])? > 0)
    }

    /// 到点的计划。
    pub fn due_schedules(&self, now: i64) -> Result<Vec<ScheduleRecord>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, playbook_id, params, cron, enabled, next_run_at, last_run_at, last_status,
                    created_by, created_at
             FROM playbook_schedules
             WHERE enabled = 1 AND next_run_at <= ?1
             ORDER BY next_run_at ASC LIMIT 32",
        )?;
        let rows = stmt.query_map(params![now], map_schedule)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 抢占一次执行机会。
    ///
    /// `WHERE next_run_at = 期望值` 是关键：多进程（或未来的多副本）同时 tick 时，
    /// 只有一个能把时间推到未来，其余的 update 影响 0 行，自然放弃。
    pub fn claim_schedule(&self, id: &str, expected_next: i64, next: i64) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE playbook_schedules SET next_run_at = ?1
             WHERE id = ?2 AND next_run_at = ?3 AND enabled = 1",
            params![next, id, expected_next],
        )?;
        Ok(n > 0)
    }

    pub fn finish_schedule(&self, id: &str, last_run_at: i64, last_status: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE playbook_schedules SET last_run_at = ?1, last_status = ?2 WHERE id = ?3",
            params![last_run_at, last_status, id],
        )?;
        Ok(())
    }

    /// 把超过 TTL 的 draft 标成 expired，返回受影响条数。
    pub fn expire_drafts(&self) -> Result<usize> {
        let conn = self.c()?;
        let cutoff = now() - DraftRecord::TTL_SECS;
        Ok(conn.execute(
            "UPDATE playbook_drafts SET status = 'expired'
             WHERE status = 'draft' AND created_at < ?1",
            params![cutoff],
        )?)
    }

    // ---------- 指标时序 ----------

    /// 写一个采样点。同一个 `ts` 覆盖上一条。
    ///
    /// `ts` 是主键，所以采样器重启后重采同一秒、或补采历史点，
    /// 都只会留下最后一次的值，不会在图上叠出两道线。
    pub fn insert_metric(&self, s: &MetricSample) -> Result<()> {
        let conn = self.c()?;
        // 字节数远小于 i64::MAX，u64 → i64 只是为了让 SQLite 存成整数；
        // rusqlite 直接绑 u64 时超出 i64 会运行期报错，这里显式转更可控。
        conn.execute(
            "INSERT OR REPLACE INTO metrics
                (ts, cpu, mem_used, mem_total, swap_used, swap_total,
                 load1, load5, load15, disk_used, disk_total,
                 net_rx, net_tx, disk_read, disk_write)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
            params![
                s.ts,
                s.cpu as f64,
                s.mem_used as i64,
                s.mem_total as i64,
                s.swap_used as i64,
                s.swap_total as i64,
                s.load1,
                s.load5,
                s.load15,
                s.disk_used as i64,
                s.disk_total as i64,
                s.net_rx as i64,
                s.net_tx as i64,
                s.disk_read as i64,
                s.disk_write as i64,
            ],
        )?;
        Ok(())
    }

    /// 按范围查，查询时降采样到 `step_secs` 一个桶，返回按 `ts` 升序。
    ///
    /// 返回的 `ts` 是**桶的起点**（step 的整数倍），不是桶内某条记录的原始时间。
    /// `step_secs` 最小 1：0 会让 `ts / step` 变成除零。
    pub fn metrics_since(&self, since: i64, step_secs: i64) -> Result<Vec<MetricPoint>> {
        if step_secs < 1 {
            return Err(CoreError::Invalid(format!(
                "降采样步长必须 ≥ 1 秒，收到 {step_secs}"
            )));
        }

        let conn = self.c()?;
        // `ts / ?2` 两侧都是 INTEGER，SQLite 的整数除法正好是向下取整，
        // 所以参数必须绑 i64——绑成 REAL 会得到 `1234.5` 这种小数桶。
        let mut stmt = conn.prepare(
            "SELECT (ts / ?2) * ?2 AS bucket,
                    AVG(cpu), MAX(cpu),
                    AVG(mem_used), MAX(mem_used), AVG(mem_total),
                    AVG(swap_used), AVG(swap_total),
                    AVG(load1), AVG(load5), AVG(load15),
                    AVG(disk_used), AVG(disk_total),
                    AVG(net_rx), AVG(net_tx), AVG(disk_read), AVG(disk_write)
             FROM metrics
             WHERE ts >= ?1
             GROUP BY bucket
             ORDER BY bucket",
        )?;

        // 百分比在这里算，不在 SQL 里算。`AVG(used) / AVG(total)` 是「平均占用
        // 除以平均总量」，与 `AVG(used / total)`（每时刻占用率的平均）不是一回事。
        // 内存总量几乎恒定，这里取前者：SQL 简单，误差可以忽略。
        // **这是近似值**——有 swap 或热插拔内存时会有偏差，别当精确值用。
        // 峰值与均值共用同一个分母，所以 mem_max >= mem 恒成立。
        let rows = stmt.query_map(params![since, step_secs], |r| {
            let mem_total: f64 = r.get(5)?;
            let swap_total: f64 = r.get(7)?;
            let disk_total: f64 = r.get(12)?;
            let mem_used: f64 = r.get(3)?;
            let mem_peak: f64 = r.get(4)?;
            Ok(MetricPoint {
                ts: r.get(0)?,
                cpu: r.get::<_, f64>(1)? as f32,
                cpu_max: r.get::<_, f64>(2)? as f32,
                mem: percent(mem_used, mem_total),
                mem_max: percent(mem_peak, mem_total),
                swap: percent(r.get::<_, f64>(6)?, swap_total),
                load1: r.get::<_, f64>(8)? as f32,
                load5: r.get::<_, f64>(9)? as f32,
                load15: r.get::<_, f64>(10)? as f32,
                disk: percent(r.get::<_, f64>(11)?, disk_total),
                // AVG 返回 REAL；速率是整数且非负，四舍五入到最近的字节/秒。
                // 降采样后出现小数没有意义（JSON 也会变大），这里统一取整。
                net_rx: avg_u64(r.get(13)?),
                net_tx: avg_u64(r.get(14)?),
                disk_read: avg_u64(r.get(15)?),
                disk_write: avg_u64(r.get(16)?),
            })
        })?;

        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// 删掉 `before` 之前的采样点，返回删除行数。
    pub fn prune_metrics(&self, before: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM metrics WHERE ts < ?1", params![before])?)
    }

    // ---------- 主机快照（M19-02） ----------

    /// 写一份主机快照。`payload` 是调用方序列化好的 JSON，core 不解释它；
    /// 同一秒内允许重复（采样器每个 5 分钟周期写两条，kind 不同）。
    pub fn insert_snapshot(&self, ts: i64, kind: &str, payload: &str) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO host_snapshots (ts, kind, payload) VALUES (?1, ?2, ?3)",
            params![ts, kind, payload],
        )?;
        Ok(())
    }

    /// 时间窗内的快照，按 `ts` 升序返回（同一秒按写入顺序）。
    ///
    /// `limit` 取窗口内**最新**的 N 条：时间窗开得很大时，用户想看的通常是
    /// 离现在最近的记录，而不是窗口最开头的。先按时间倒序截断，再反转成升序，
    /// 与 `/api/metrics` 的点序一致，调用方不用为正序/倒序写两套逻辑。
    pub fn snapshots(
        &self,
        kind: &str,
        since: i64,
        until: i64,
        limit: u32,
    ) -> Result<Vec<HostSnapshotRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT ts, payload
             FROM host_snapshots
             WHERE kind = ?1 AND ts >= ?2 AND ts <= ?3
             ORDER BY ts DESC, id DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(params![kind, since, until, limit as i64], |r| {
            Ok(HostSnapshotRow {
                ts: r.get(0)?,
                payload: r.get(1)?,
            })
        })?;
        let mut out: Vec<HostSnapshotRow> = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        out.reverse();
        Ok(out)
    }

    /// 删掉 `before` 之前的快照，返回删除行数。
    pub fn prune_snapshots(&self, before: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM host_snapshots WHERE ts < ?1", params![before])?)
    }

    // ---------- 告警规则与发送记录（M19-03 / ADR-020） ----------

    /// 新建一条规则。运行态字段由调用方给定（新建时是 `ok` + 全 NULL）。
    pub fn insert_alert_rule(&self, row: &AlertRuleRow) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO alert_rules
                (id, name, metric, op, threshold, duration_min, aggregate, channel,
                 target_enc, enabled, state, pending_since, firing_since,
                 last_notified_at, last_resolved_at, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                row.id,
                row.name,
                row.metric,
                row.op,
                row.threshold,
                row.duration_min,
                row.aggregate,
                row.channel,
                row.target_enc,
                row.enabled as i32,
                row.state,
                row.pending_since,
                row.firing_since,
                row.last_notified_at,
                row.last_resolved_at,
                row.created_at,
            ],
        )?;
        Ok(())
    }

    /// 更新规则的**配置列**（名称、指标、阈值、渠道、开关）。
    ///
    /// 运行态（state / pending_since / firing_since / last_*）不在 SET 里：
    /// 改阈值不该把一条正在 firing 的告警悄悄清成 ok；下次评估会按新配置
    /// 继续推动状态机。返回 `false` 表示规则不存在。
    pub fn update_alert_rule(&self, row: &AlertRuleRow) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE alert_rules SET
                name = ?2, metric = ?3, op = ?4, threshold = ?5, duration_min = ?6,
                aggregate = ?7, channel = ?8, target_enc = ?9, enabled = ?10
             WHERE id = ?1",
            params![
                row.id,
                row.name,
                row.metric,
                row.op,
                row.threshold,
                row.duration_min,
                row.aggregate,
                row.channel,
                row.target_enc,
                row.enabled as i32,
            ],
        )?;
        Ok(n > 0)
    }

    /// 全部规则，按创建顺序（同时刻按 id）稳定返回。
    pub fn list_alert_rules(&self) -> Result<Vec<AlertRuleRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM alert_rules ORDER BY created_at, id",
            ALERT_RULE_COLUMNS
        ))?;
        let rows = stmt.query_map([], map_alert_rule)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 只取启用的规则。评估器每轮用它；停用的规则不评估、也不推动状态机。
    pub fn list_enabled_alert_rules(&self) -> Result<Vec<AlertRuleRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM alert_rules WHERE enabled = 1 ORDER BY created_at, id",
            ALERT_RULE_COLUMNS
        ))?;
        let rows = stmt.query_map([], map_alert_rule)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get_alert_rule(&self, id: &str) -> Result<Option<AlertRuleRow>> {
        let conn = self.c()?;
        let row = conn
            .query_row(
                &format!(
                    "SELECT {} FROM alert_rules WHERE id = ?1",
                    ALERT_RULE_COLUMNS
                ),
                params![id],
                map_alert_rule,
            )
            .optional()?;
        Ok(row)
    }

    pub fn delete_alert_rule(&self, id: &str) -> Result<bool> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM alert_rules WHERE id = ?1", params![id])? > 0)
    }

    /// 写一条发送记录。`detail` 里**不能放 URL**：那是按 secret 管理的东西。
    pub fn insert_alert_event(
        &self,
        ts: i64,
        rule_id: &str,
        rule_name: &str,
        kind: &str,
        value: Option<f64>,
        detail: Option<&str>,
    ) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO alert_events (ts, rule_id, rule_name, kind, value, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![ts, rule_id, rule_name, kind, value, detail],
        )?;
        Ok(())
    }

    /// 「最近发送」：最新的在前。
    pub fn alert_events(&self, limit: u32) -> Result<Vec<AlertEventRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, ts, rule_id, rule_name, kind, value, detail
             FROM alert_events ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(AlertEventRow {
                id: r.get(0)?,
                ts: r.get(1)?,
                rule_id: r.get(2)?,
                rule_name: r.get(3)?,
                kind: r.get(4)?,
                value: r.get(5)?,
                detail: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 删掉 `before` 之前的发送记录（保留 90 天由维护任务决定）。
    pub fn prune_alert_events(&self, before: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute("DELETE FROM alert_events WHERE ts < ?1", params![before])?)
    }

    /// **一次评估的状态迁移**：在一个 IMMEDIATE 事务里重读规则 → 按当前
    /// 状态推进 → 写回 → 提交，提交后才返回「要不要发通知」。
    ///
    /// 四状态机（ADR-020 决策二，`enabled = 0` 时整体跳过）：
    ///
    /// - `ok` + 条件真 → `pending`（记 `pending_since`，不通知）
    /// - `pending` + 条件真且已满 `duration_min` → `firing`；若
    ///   `last_resolved_at + 600 > now`（冷却期内）**照常变 firing 但不通知**
    /// - `pending` + 条件假 → `ok`（清 `pending_since`，不通知）
    /// - `firing` + 条件真 → 不动（firing 期间不重复通知）
    /// - `firing` + 条件假 → `ok`，记 `last_resolved_at`，通知「已恢复」
    ///
    /// 返回 `None` 表示规则已被删除或停用。迁移已提交后才把结果交给发送器，
    /// 发送失败不回滚状态。
    pub fn apply_alert_transition(
        &self,
        id: &str,
        condition_true: bool,
        now: i64,
    ) -> Result<Option<AlertTransition>> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let fetched = tx
            .query_row(
                &format!(
                    "SELECT {} FROM alert_rules WHERE id = ?1",
                    ALERT_RULE_COLUMNS
                ),
                params![id],
                map_alert_rule,
            )
            .optional()?;
        let Some(mut rule) = fetched else {
            return Ok(None);
        };
        if !rule.enabled {
            return Ok(None);
        }

        let mut notify = None;
        if condition_true {
            match rule.state.as_str() {
                "ok" => {
                    rule.state = "pending".to_string();
                    rule.pending_since = Some(now);
                }
                "pending" => {
                    let since = rule.pending_since.unwrap_or(now);
                    rule.pending_since = Some(since);
                    // duration 至少按 1 分钟算（接口层已校验 1~1440；坏数据不让它立刻响）
                    let need = rule.duration_min.max(1) * 60;
                    if now - since >= need {
                        rule.state = "firing".to_string();
                        rule.firing_since = Some(now);
                        let cooling = rule
                            .last_resolved_at
                            .is_some_and(|resolved| resolved + ALERT_COOLDOWN_SECS > now);
                        if !cooling {
                            rule.last_notified_at = Some(now);
                            notify = Some(AlertNotify::Firing);
                        }
                    }
                }
                // firing 期间条件仍为真：不重复通知，状态与时间戳都不动。
                "firing" => {}
                other => {
                    tracing::warn!(id, state = %other, "告警规则状态无法识别，按 ok 重新开始");
                    rule.state = "pending".to_string();
                    rule.pending_since = Some(now);
                }
            }
        } else {
            match rule.state.as_str() {
                "pending" => {
                    rule.state = "ok".to_string();
                    rule.pending_since = None;
                }
                "firing" => {
                    rule.state = "ok".to_string();
                    rule.pending_since = None;
                    rule.firing_since = None;
                    rule.last_resolved_at = Some(now);
                    notify = Some(AlertNotify::Resolved);
                }
                _ => {}
            }
        }

        tx.execute(
            "UPDATE alert_rules SET
                state = ?2, pending_since = ?3, firing_since = ?4,
                last_notified_at = ?5, last_resolved_at = ?6
             WHERE id = ?1",
            params![
                rule.id,
                rule.state,
                rule.pending_since,
                rule.firing_since,
                rule.last_notified_at,
                rule.last_resolved_at,
            ],
        )?;
        tx.commit()?;
        Ok(Some(AlertTransition { notify, rule }))
    }

    /// 删掉 `before` 之前**已结束**的执行记录，返回删除行数。
    ///
    /// `queued` / `running` 不按时间清：删掉活着的运行，前端的进度流就指向一条
    /// 不存在的记录。一个三年前开始、至今仍在跑的执行也不该被当成垃圾。
    pub fn prune_runs(&self, before: i64) -> Result<usize> {
        let conn = self.c()?;
        Ok(conn.execute(
            "DELETE FROM playbook_runs
             WHERE started_at < ?1 AND status NOT IN ('queued', 'running')",
            params![before],
        )?)
    }

    // ---------- Agent 会话 ----------

    /// Current user's sessions, optionally scoped to one owned Bot.
    pub fn list_agent_sessions_for_bot(
        &self,
        user_id: i64,
        limit: u32,
        bot_id: Option<&str>,
    ) -> Result<Vec<AgentSessionRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.user_id, s.bot_id, s.title, s.provider_id, s.created_at, s.updated_at,
                    (SELECT COUNT(*) FROM agent_messages m WHERE m.session_id = s.id)
             FROM agent_sessions s
             WHERE s.user_id = ?1 AND (?2 IS NULL OR s.bot_id = ?2)
             ORDER BY s.updated_at DESC, s.created_at DESC, s.id LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![user_id, bot_id, limit as i64], map_agent_session)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn list_agent_sessions(&self, user_id: i64, limit: u32) -> Result<Vec<AgentSessionRow>> {
        self.list_agent_sessions_for_bot(user_id, limit, None)
    }

    pub fn create_agent_session_for_bot(
        &self,
        user_id: i64,
        title: &str,
        provider_id: Option<&str>,
        bot_id: &str,
    ) -> Result<AgentSessionRow> {
        let id = new_session_id();
        let title = session_title(title);
        let ts = now();
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO agent_sessions
                (id, user_id, bot_id, title, provider_id, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![id, user_id, bot_id, title, provider_id, ts],
        )?;
        // ZAO-03B §5.1：counter 与新会话同事务创建。历史库由 v29 迁移回填；
        // 这里保证所有新会话（旧 Web 与 v1）都没有「首次事件才懒建」的窗口。
        tx.execute(
            "INSERT INTO client_session_counters (session_id,last_event_seq,oldest_event_seq)
             VALUES (?1,0,1)",
            params![id],
        )?;
        tx.commit()?;
        Ok(AgentSessionRow {
            id,
            user_id,
            bot_id: bot_id.to_string(),
            title,
            provider_id: provider_id.map(str::to_string),
            created_at: ts,
            updated_at: ts,
            message_count: 0,
        })
    }

    pub fn create_agent_session(
        &self,
        user_id: i64,
        title: &str,
        provider_id: Option<&str>,
    ) -> Result<AgentSessionRow> {
        let bot_id = self.ensure_default_bot(user_id)?.id;
        self.create_agent_session_for_bot(user_id, title, provider_id, &bot_id)
    }

    pub fn get_agent_session(&self, id: &str) -> Result<Option<AgentSessionRow>> {
        let conn = self.c()?;
        let raw = conn.query_row(
            "SELECT s.id, s.user_id, s.bot_id, s.title, s.provider_id, s.created_at, s.updated_at,
                    (SELECT COUNT(*) FROM agent_messages m WHERE m.session_id = s.id)
             FROM agent_sessions s WHERE s.id = ?1",
            params![id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?,
                r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?, r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?, r.get::<_, i64>(7)?)),
        ).optional()?;
        Ok(raw.map(
            |(id, user_id, bot_id, title, provider_id, created_at, updated_at, message_count)| {
                AgentSessionRow {
                    id,
                    user_id,
                    bot_id,
                    title,
                    provider_id,
                    created_at,
                    updated_at,
                    message_count,
                }
            },
        ))
    }

    /// 会话内的消息，按 `seq` 升序。
    pub fn list_agent_messages(&self, session_id: &str) -> Result<Vec<AgentMessageRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, session_id, seq, role, content, created_at
             FROM agent_messages
             WHERE session_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok(AgentMessageRow {
                id: r.get(0)?,
                session_id: r.get(1)?,
                seq: r.get(2)?,
                role: r.get(3)?,
                content: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 追加一条消息并更新会话的 `updated_at`，返回新的 `seq`。
    ///
    /// 单语句事务包装；v1 的复合事务直接调用 [`append_agent_message_in_tx`]，
    /// 不允许在外层 `BEGIN IMMEDIATE` 里再调用本函数。
    pub fn append_agent_message(&self, session_id: &str, role: &str, content: &str) -> Result<i64> {
        let ts = now();
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let seq = append_agent_message_in_tx(&mut tx, session_id, role, content, ts)?;
        tx.commit()?;
        Ok(seq)
    }

    /// 删除会话；消息、运行、事件、附件与锁随外键级联消失。附件物理对象
    /// 的清理路径在同一事务先写入 outbox（outbox 不依赖附件行），随后由
    /// 维护循环异步回收。返回是否真的删掉了。
    pub fn delete_agent_session(&self, id: &str) -> Result<bool> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let timestamp = now();
        tx.execute(
            "INSERT INTO client_attachment_cleanup (attachment_id,object_path,created_at,updated_at)
             SELECT id,object_path,?1,?1 FROM client_attachments WHERE session_id=?2",
            params![timestamp, id],
        )?;
        let deleted = tx.execute("DELETE FROM agent_sessions WHERE id = ?1", params![id])? > 0;
        tx.commit()?;
        Ok(deleted)
    }

    /// v1 session deletion. Ownership and the persistent active-run lock are
    /// checked inside one IMMEDIATE transaction while the caller holds
    /// `bot_chat_gate`; CASCADE must never silently remove a lock to bypass
    /// the 409. Attachment cleanup paths are queued before the row disappears.
    pub fn delete_client_session(
        &self,
        user_id: i64,
        session_id: &str,
    ) -> Result<ClientDeleteSessionOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let owner: Option<i64> = tx
            .query_row(
                "SELECT user_id FROM agent_sessions WHERE id=?1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?;
        if owner != Some(user_id) {
            return Ok(ClientDeleteSessionOutcome::NotFound);
        }
        if let Some(active_run_id) = Self::client_active_run_id_conn(&tx, session_id)? {
            return Ok(ClientDeleteSessionOutcome::Active { active_run_id });
        }
        let timestamp = now();
        tx.execute(
            "INSERT INTO client_attachment_cleanup (attachment_id,object_path,created_at,updated_at)
             SELECT id,object_path,?1,?1 FROM client_attachments WHERE session_id=?2",
            params![timestamp, session_id],
        )?;
        tx.execute(
            "DELETE FROM agent_sessions WHERE id=?1",
            params![session_id],
        )?;
        tx.commit()?;
        Ok(ClientDeleteSessionOutcome::Deleted)
    }

    /// 按最后活动时间清理过期会话，返回删除的会话数（消息级联）。
    /// 有持久 active run 或会话准入锁的会话绝不清理：重启恢复与保留清理
    /// 不能把仍在收尾的 v1/旧 Web 轮次级联删掉。
    pub fn prune_agent_sessions(&self, before: i64) -> Result<u64> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let timestamp = now();
        // Attachment objects must survive the row cascade in the cleanup
        // outbox, exactly like an explicit session deletion.
        tx.execute(
            "INSERT INTO client_attachment_cleanup (attachment_id,object_path,created_at,updated_at)
             SELECT a.id,a.object_path,?2,?2 FROM client_attachments a
             WHERE a.session_id IN (
                 SELECT s.id FROM agent_sessions s
                 WHERE s.updated_at < ?1
                   AND s.id NOT IN (SELECT session_id FROM client_session_active)
                   AND s.id NOT IN (SELECT session_id FROM client_runs
                                    WHERE status IN ('queued','running','cancel_requested'))
             )",
            params![before, timestamp],
        )?;
        let deleted = tx.execute(
            "DELETE FROM agent_sessions
             WHERE updated_at < ?1
               AND id NOT IN (SELECT session_id FROM client_session_active)
               AND id NOT IN (SELECT session_id FROM client_runs
                              WHERE status IN ('queued','running','cancel_requested'))",
            params![before],
        )?;
        tx.commit()?;
        Ok(deleted as u64)
    }

    // ---------- ZAO-03B：持久会话、运行、事件与快照 ----------

    /// Bot list for `/api/v1/bots`; `updated_at DESC, id ASC` cursor order.
    /// Returns `limit + 1` rows so the caller can decide whether a next cursor
    /// exists without a second query.
    pub fn list_client_bots_page(
        &self,
        user_id: i64,
        limit: usize,
        cursor: Option<(i64, String)>,
    ) -> Result<Vec<BotProfileRow>> {
        let conn = self.c()?;
        let mut sql = format!("{BOT_COLUMNS} WHERE user_id = ?1");
        if cursor.is_some() {
            sql.push_str(" AND (updated_at < ?2 OR (updated_at = ?2 AND id > ?3))");
        }
        sql.push_str(" ORDER BY updated_at DESC, id ASC LIMIT ?4");
        let mut stmt = conn.prepare(&sql)?;
        let (ts, id) = cursor.unwrap_or((0, String::new()));
        let rows = stmt.query_map(params![user_id, ts, id, limit as i64], map_bot)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// One session owned by `user_id`.
    pub fn get_client_session_summary(
        &self,
        user_id: i64,
        session_id: &str,
    ) -> Result<Option<ClientSessionSummaryRow>> {
        let conn = self.c()?;
        Self::load_client_session_summary_conn(&conn, user_id, session_id)
    }

    /// Sessions of one Bot, `updated_at DESC, id ASC`, at most `limit + 1`.
    pub fn list_client_sessions_page(
        &self,
        user_id: i64,
        bot_id: &str,
        limit: usize,
        cursor: Option<(i64, String)>,
    ) -> Result<Vec<ClientSessionSummaryRow>> {
        let conn = self.c()?;
        let mut sql = format!(
            "SELECT {CLIENT_SESSION_SUMMARY_COLUMNS}{CLIENT_SESSION_SUMMARY_FROM} \
             WHERE s.user_id = ?1 AND s.bot_id = ?2"
        );
        if cursor.is_some() {
            sql.push_str(" AND (s.updated_at < ?3 OR (s.updated_at = ?3 AND s.id > ?4))");
        }
        sql.push_str(" ORDER BY s.updated_at DESC, s.id ASC LIMIT ?5");
        let mut stmt = conn.prepare(&sql)?;
        let (ts, id) = cursor.unwrap_or((0, String::new()));
        let rows = stmt.query_map(
            params![user_id, bot_id, ts, id, limit as i64],
            map_client_session_summary,
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Authoritative user/assistant messages in message-seq order.
    /// `after_seq` is a message seq, never an event seq.
    pub fn list_client_messages_page(
        &self,
        user_id: i64,
        session_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<ClientMessageViewRow>> {
        let conn = self.c()?;
        let Some(session) = Self::load_client_session_summary_conn(&conn, user_id, session_id)?
        else {
            return Ok(Vec::new());
        };
        Self::client_message_rows_conn(&conn, &session, after_seq, limit)
    }

    /// Run view for an owned run.
    pub fn get_client_run(&self, user_id: i64, run_id: &str) -> Result<Option<ClientRunRow>> {
        let conn = self.c()?;
        Ok(Self::load_client_run_conn(&conn, run_id)?.filter(|run| run.user_id == user_id))
    }

    /// Worker-facing run lookup: ownership was established when the run was
    /// created and the id is not client-controlled.
    pub fn get_client_run_any(&self, run_id: &str) -> Result<Option<ClientRunRow>> {
        let conn = self.c()?;
        Self::load_client_run_conn(&conn, run_id)
    }

    /// Event page for one owned run. The caller has already parsed `after`
    /// and `limit`; this method enforces watermarks. Run status, counters and
    /// events are read in one transaction so a caller (SSE) can never observe
    /// a terminal run with events from a later commit missing.
    pub fn client_run_events_page(
        &self,
        user_id: i64,
        run_id: &str,
        after: i64,
        limit: usize,
    ) -> Result<ClientEventsOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction()?;
        let Some(run) = Self::load_client_run_conn(&tx, run_id)? else {
            return Ok(if Self::client_run_expired_conn(&tx, user_id, run_id)? {
                ClientEventsOutcome::RunExpired
            } else {
                ClientEventsOutcome::NotFound
            });
        };
        if run.user_id != user_id {
            return Ok(ClientEventsOutcome::NotFound);
        }
        let oldest_event_seq: i64 = tx
            .query_row(
                "SELECT COALESCE((SELECT oldest_event_seq FROM client_session_counters
                                  WHERE session_id=?1),1)",
                params![run.session_id],
                |r| r.get(0),
            )
            .map_err(CoreError::Db)?;
        if after > run.last_event_seq {
            return Ok(ClientEventsOutcome::CursorAhead {
                last_event_seq: run.last_event_seq,
            });
        }
        if after < oldest_event_seq.saturating_sub(1) {
            return Ok(ClientEventsOutcome::CursorExpired { oldest_event_seq });
        }
        let mut stmt = tx.prepare(
            "SELECT id,run_id,session_id,bot_id,seq,type,schema_version,payload_json,created_at
             FROM client_run_events WHERE run_id=?1 AND seq>?2
             ORDER BY seq ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![run_id, after, (limit + 1) as i64], |r| {
            Ok(ClientRunEventRow {
                id: r.get(0)?,
                run_id: r.get(1)?,
                session_id: r.get(2)?,
                bot_id: r.get(3)?,
                seq: r.get(4)?,
                event_type: r.get(5)?,
                schema_version: r.get(6)?,
                payload_json: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?;
        let mut events = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        let has_more = events.len() > limit;
        if has_more {
            events.truncate(limit);
        }
        let next_after = events.last().map(|e| e.seq).unwrap_or(after);
        drop(stmt);
        tx.commit()?;
        Ok(ClientEventsOutcome::Page(Box::new(ClientEventPage {
            events,
            next_after,
            has_more,
            last_event_seq: run.last_event_seq,
            oldest_event_seq,
            run,
        })))
    }

    /// Stable event id at one seq, used by SSE to verify `Last-Event-ID`
    /// `<event_id>:<seq>` without accepting arbitrary ids as cursors.
    pub fn client_event_id_at(&self, run_id: &str, seq: i64) -> Result<Option<String>> {
        let conn = self.c()?;
        Ok(conn
            .query_row(
                "SELECT id FROM client_run_events WHERE run_id=?1 AND seq=?2",
                params![run_id, seq],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Oldest retained event seq for a session, from the persistent watermark.
    pub fn client_session_oldest_event_seq(&self, session_id: &str) -> Result<i64> {
        let conn = self.c()?;
        Ok(conn
            .query_row(
                "SELECT COALESCE((SELECT oldest_event_seq FROM client_session_counters
                                  WHERE session_id=?1),1)",
                params![session_id],
                |r| r.get(0),
            )
            .unwrap_or(1))
    }

    /// True only for the owner of a run that was deleted by retention. A
    /// different user (or an unknown id) is indistinguishable from not found.
    pub fn client_run_expired(&self, user_id: i64, run_id: &str) -> Result<bool> {
        let conn = self.c()?;
        Self::client_run_expired_conn(&conn, user_id, run_id)
    }

    fn client_run_expired_conn(
        conn: &rusqlite::Connection,
        user_id: i64,
        run_id: &str,
    ) -> Result<bool> {
        Ok(conn
            .query_row(
                "SELECT 1 FROM client_run_tombstones WHERE run_id=?1 AND user_id=?2",
                params![run_id, user_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Run snapshot from one read transaction so status, authoritative
    /// messages and watermarks cannot tear.
    pub fn client_run_snapshot(&self, user_id: i64, run_id: &str) -> Result<ClientSnapshotOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction()?;
        let Some(run) = Self::load_client_run_conn(&tx, run_id)? else {
            return Ok(if Self::client_run_expired_conn(&tx, user_id, run_id)? {
                ClientSnapshotOutcome::Expired
            } else {
                ClientSnapshotOutcome::NotFound
            });
        };
        if run.user_id != user_id {
            return Ok(ClientSnapshotOutcome::NotFound);
        }
        let Some(session) = Self::load_client_session_summary_conn(&tx, user_id, &run.session_id)?
        else {
            return Ok(ClientSnapshotOutcome::NotFound);
        };
        let oldest_event_seq: i64 = tx.query_row(
            "SELECT COALESCE((SELECT oldest_event_seq FROM client_session_counters
                              WHERE session_id=?1),1)",
            params![run.session_id],
            |r| r.get(0),
        )?;
        let max_seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq),0) FROM agent_messages WHERE session_id=?1",
            params![run.session_id],
            |r| r.get(0),
        )?;
        let after = max_seq.saturating_sub(199).max(0);
        let messages = Self::client_message_rows_conn(&tx, &session, after, 200)?;
        tx.commit()?;
        Ok(ClientSnapshotOutcome::Found(Box::new(ClientSnapshot {
            last_event_seq: run.last_event_seq,
            oldest_event_seq,
            run,
            messages,
        })))
    }

    // ---------- ZAO-03B：发送、终态、恢复与保留 ----------

    fn load_client_run_conn(
        conn: &rusqlite::Connection,
        run_id: &str,
    ) -> Result<Option<ClientRunRow>> {
        let sql = format!("SELECT {CLIENT_RUN_COLUMNS}{CLIENT_RUN_FROM} WHERE r.id = ?1");
        Ok(conn
            .query_row(&sql, params![run_id], map_client_run)
            .optional()?)
    }

    fn load_client_session_summary_conn(
        conn: &rusqlite::Connection,
        user_id: i64,
        session_id: &str,
    ) -> Result<Option<ClientSessionSummaryRow>> {
        let sql = format!(
            "SELECT {CLIENT_SESSION_SUMMARY_COLUMNS}{CLIENT_SESSION_SUMMARY_FROM} \
             WHERE s.id = ?1 AND s.user_id = ?2"
        );
        Ok(conn
            .query_row(
                &sql,
                params![session_id, user_id],
                map_client_session_summary,
            )
            .optional()?)
    }

    fn client_message_rows_conn(
        conn: &rusqlite::Connection,
        session: &ClientSessionSummaryRow,
        after_seq: i64,
        limit: usize,
    ) -> Result<Vec<ClientMessageViewRow>> {
        // `client_message_ids` only maps v1-created messages. Rows created
        // outside v1 get a read-only `local_msg_<agent id>` id and never get events.
        //
        // SQLite cannot reliably reference a LEFT JOIN alias inside these
        // correlated subqueries, so runs are read once and resolved in Rust:
        // an exact message_id match wins for the user message; an assistant
        // final message belongs to the latest run queued before it.
        struct RunRef {
            id: String,
            message_id: String,
            status: String,
            client_message_id: String,
            queued_at: i64,
        }
        let runs: Vec<RunRef> = {
            let mut stmt = conn.prepare(
                "SELECT id,message_id,status,client_message_id,queued_at
                 FROM client_runs WHERE session_id=?1
                 ORDER BY queued_at ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![session.id], |r| {
                Ok(RunRef {
                    id: r.get(0)?,
                    message_id: r.get(1)?,
                    status: r.get(2)?,
                    client_message_id: r.get(3)?,
                    queued_at: r.get(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mut stmt = conn.prepare(
            "SELECT m.id, m.session_id, m.seq, m.role, m.content, m.created_at,
                    cm.message_id
             FROM agent_messages m
             LEFT JOIN client_message_ids cm
                    ON cm.session_id = m.session_id AND cm.seq = m.seq
             WHERE m.session_id = ?1 AND m.seq > ?2
             ORDER BY m.seq ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![session.id, after_seq, limit as i64], |r| {
            let agent_id: i64 = r.get(0)?;
            let role: String = r.get(3)?;
            let created_at: i64 = r.get(5)?;
            let mapped_id: Option<String> = r.get(6)?;
            let run = mapped_id
                .as_deref()
                .and_then(|mid| runs.iter().find(|run| run.message_id == mid))
                .or_else(|| runs.iter().rev().find(|run| run.queued_at <= created_at));
            let status = if role == "user" {
                "committed".to_string()
            } else {
                match run.map(|r| r.status.as_str()) {
                    Some("completed") => "committed",
                    Some("cancelled") => "cancelled",
                    Some("failed") | Some("interrupted") => "failed",
                    Some("queued") | Some("running") | Some("cancel_requested") => "streaming",
                    _ => "committed",
                }
                .to_string()
            };
            Ok(ClientMessageViewRow {
                id: mapped_id.unwrap_or_else(|| format!("local_msg_{agent_id}")),
                session_id: r.get(1)?,
                bot_id: session.bot_id.clone(),
                run_id: run.map(|r| r.id.clone()),
                role: role.clone(),
                content: r.get(4)?,
                seq: r.get(2)?,
                status,
                client_message_id: if role == "user" {
                    run.map(|r| r.client_message_id.clone())
                } else {
                    None
                },
                created_at,
                finalized_at: Some(created_at),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn client_message_seq_conn(
        conn: &rusqlite::Connection,
        session_id: &str,
        message_id: &str,
    ) -> Result<Option<i64>> {
        Ok(conn
            .query_row(
                "SELECT seq FROM client_message_ids WHERE session_id=?1 AND message_id=?2",
                params![session_id, message_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn insert_client_message_mapping_tx(
        tx: &mut rusqlite::Transaction<'_>,
        session_id: &str,
        seq: i64,
        message_id: &str,
    ) -> Result<()> {
        let agent_message_id: i64 = tx.query_row(
            "SELECT id FROM agent_messages WHERE session_id=?1 AND seq=?2",
            params![session_id, seq],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO client_message_ids
                (session_id,seq,message_id,agent_message_id)
             VALUES (?1,?2,?3,?4)",
            params![session_id, seq, message_id, agent_message_id],
        )?;
        Ok(())
    }

    fn append_user_client_message_tx(
        tx: &mut rusqlite::Transaction<'_>,
        session_id: &str,
        content: &str,
        ts: i64,
    ) -> Result<(String, i64)> {
        let seq = append_agent_message_in_tx(tx, session_id, "user", content, ts)?;
        let message_id = client_random_id("msg_");
        Self::insert_client_message_mapping_tx(tx, session_id, seq, &message_id)?;
        Ok((message_id, seq))
    }

    fn insert_queued_client_run_tx(
        tx: &mut rusqlite::Transaction<'_>,
        req: &NewClientRunRequest<'_>,
        session_id: &str,
        message_id: &str,
    ) -> Result<ClientRunRow> {
        let run_id = client_random_id("run_");
        tx.execute(
            "INSERT INTO client_runs
                (id,user_id,bot_id,session_id,message_id,device_id,kind,status,permission,
                 idempotency_key,request_fingerprint,client_message_id,queued_at)
             VALUES (?1,?2,?3,?4,?5,?6,'agent','queued',?7,?8,?9,?10,?11)",
            params![
                run_id,
                req.user_id,
                req.bot_id,
                session_id,
                message_id,
                req.device_id,
                req.permission,
                req.idempotency_key,
                req.request_fingerprint,
                req.client_message_id,
                req.now
            ],
        )?;
        Self::load_client_run_conn(tx, &run_id)?
            .ok_or_else(|| CoreError::Invalid("新运行的读取失败".into()))
    }

    /// Hard per-run event budget (ZAO-03C §5.4). Display-only
    /// `message.delta` events are pruned first; terminal and authoritative
    /// message events are never deleted to make room.
    pub const CLIENT_RUN_EVENT_MAX: i64 = 20_000;
    pub const CLIENT_RUN_EVENT_BYTES_MAX: i64 = 8 * 1024 * 1024;

    /// Drop the oldest persisted deltas until `add_count`/`add_bytes` fit.
    /// Returns the updated `(count, bytes)` and whether anything was deleted.
    fn prune_client_run_deltas_tx(
        tx: &mut rusqlite::Transaction<'_>,
        run_id: &str,
        session_id: &str,
        add_count: i64,
        add_bytes: i64,
        ts: i64,
        reason: &str,
    ) -> Result<(i64, i64, bool)> {
        let (mut count, mut bytes): (i64, i64) = tx.query_row(
            "SELECT event_count,event_bytes FROM client_runs WHERE id=?1",
            params![run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut deleted = false;
        // At most one delete per iteration; under steady-state cap pressure
        // this is one row per appended delta.
        while count + add_count > Self::CLIENT_RUN_EVENT_MAX
            || bytes + add_bytes > Self::CLIENT_RUN_EVENT_BYTES_MAX
        {
            let next: Option<(String, i64)> = tx
                .query_row(
                    "SELECT id,LENGTH(CAST(payload_json AS BLOB)) FROM client_run_events
                     WHERE run_id=?1 AND type='message.delta'
                     ORDER BY seq ASC LIMIT 1",
                    params![run_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((event_id, size)) = next else {
                break;
            };
            tx.execute(
                "DELETE FROM client_run_events WHERE id=?1",
                params![event_id],
            )?;
            count = count.saturating_sub(1);
            bytes = bytes.saturating_sub(size);
            deleted = true;
        }
        if deleted {
            tx.execute(
                "UPDATE client_runs
                 SET delta_gap_at=COALESCE(delta_gap_at,?1),
                     delta_gap_reason=COALESCE(delta_gap_reason,?2)
                 WHERE id=?3",
                params![ts, reason, run_id],
            )?;
            // If the pruned row was the session's oldest event, the persistent
            // watermark must advance monotonically. Scope the update to this
            // session so per-delta pruning stays cheap under a full run.
            Self::advance_oldest_event_seq_for_session_tx(tx, session_id)?;
        }
        Ok((count, bytes, deleted))
    }

    fn append_client_event_in_tx(
        tx: &mut rusqlite::Transaction<'_>,
        run: &ClientRunRow,
        event_type: &str,
        payload: &serde_json::Value,
        ts: i64,
    ) -> Result<i64> {
        Self::append_client_event_bounded_in_tx(tx, run, event_type, payload, ts, false)?
            .ok_or_else(|| CoreError::Invalid("权威事件必须写入".into()))
    }

    /// `enforce_delta_budget` is true only for worker `message.delta` events.
    /// When true and every delta has already been pruned but non-delta events
    /// still fill the budget, the delta is dropped and a live gap marker is
    /// set; the run continues and its final events are still retained.
    fn append_client_event_bounded_in_tx(
        tx: &mut rusqlite::Transaction<'_>,
        run: &ClientRunRow,
        event_type: &str,
        payload: &serde_json::Value,
        ts: i64,
        enforce_delta_budget: bool,
    ) -> Result<Option<i64>> {
        // Defensive: creation and initialization insert the counter, but a raw test
        // fixture may have skipped it. This is not the primary allocation
        // mechanism and runs under BEGIN IMMEDIATE.
        tx.execute(
            "INSERT OR IGNORE INTO client_session_counters
                (session_id,last_event_seq,oldest_event_seq)
             VALUES (?1,0,1)",
            params![run.session_id],
        )?;
        let last: i64 = tx.query_row(
            "SELECT last_event_seq FROM client_session_counters WHERE session_id=?1",
            params![run.session_id],
            |r| r.get(0),
        )?;
        let seq = last + 1;
        let event_id = client_random_id("evt_");
        let payload_json = serde_json::to_string(payload)
            .map_err(|e| CoreError::Invalid(format!("事件 payload 无法序列化：{e}")))?;
        let size = payload_json.len() as i64;
        let (count, bytes, _) = Self::prune_client_run_deltas_tx(
            tx,
            &run.id,
            &run.session_id,
            1,
            size,
            ts,
            "event_budget",
        )?;
        if enforce_delta_budget
            && (count + 1 > Self::CLIENT_RUN_EVENT_MAX
                || bytes + size > Self::CLIENT_RUN_EVENT_BYTES_MAX)
        {
            tx.execute(
                "UPDATE client_runs
                 SET delta_gap_at=COALESCE(delta_gap_at,?1),
                     delta_gap_reason=COALESCE(delta_gap_reason,'event_budget')
                 WHERE id=?2",
                params![ts, run.id],
            )?;
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO client_run_events
                (id,run_id,session_id,bot_id,seq,type,schema_version,payload_json,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,1,?7,?8)",
            params![
                event_id,
                run.id,
                run.session_id,
                run.bot_id,
                seq,
                event_type,
                payload_json,
                ts
            ],
        )?;
        let changed = tx.execute(
            "UPDATE client_session_counters SET last_event_seq=?1
             WHERE session_id=?2 AND last_event_seq=?3",
            params![seq, run.session_id, last],
        )?;
        if changed != 1 {
            return Err(CoreError::Invalid("事件序号分配冲突".into()));
        }
        tx.execute(
            "UPDATE client_runs SET event_count=?1, event_bytes=?2 WHERE id=?3",
            params![count + 1, bytes + size, run.id],
        )?;
        Ok(Some(seq))
    }

    fn append_queued_events_tx(
        tx: &mut rusqlite::Transaction<'_>,
        run: &ClientRunRow,
        message_seq: i64,
        content: &str,
        ts: i64,
    ) -> Result<()> {
        Self::append_client_event_in_tx(
            tx,
            run,
            "run.queued",
            &serde_json::json!({
                "message_id": run.message_id,
                "permission": run.permission,
            }),
            ts,
        )?;
        Self::append_client_event_in_tx(
            tx,
            run,
            "message.user.created",
            &serde_json::json!({
                "message_id": run.message_id,
                "seq": message_seq,
                "content": content,
            }),
            ts,
        )?;
        Ok(())
    }

    fn client_active_run_id_conn(
        conn: &rusqlite::Connection,
        session_id: &str,
    ) -> Result<Option<String>> {
        if let Some(run_id) = conn
            .query_row(
                "SELECT run_id FROM client_session_active WHERE session_id=?1",
                params![session_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            return Ok(Some(run_id));
        }
        Ok(conn
            .query_row(
                "SELECT id FROM client_runs
                 WHERE session_id=?1
                   AND status IN ('queued','running','cancel_requested')
                 ORDER BY queued_at DESC, id DESC LIMIT 1",
                params![session_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_client_active_tx(
        tx: &mut rusqlite::Transaction<'_>,
        session_id: &str,
        run_id: &str,
        channel: &str,
        user_id: i64,
        bot_id: &str,
        status: &str,
        ts: i64,
    ) -> Result<()> {
        tx.execute(
            "INSERT INTO client_session_active
                (session_id,run_id,channel,user_id,bot_id,status,started_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![session_id, run_id, channel, user_id, bot_id, status, ts],
        )?;
        Ok(())
    }

    /// Atomic create-session + first message + run + queued events + active
    /// lock + creation idempotency record. No worker is started here.
    pub fn create_client_session_run(
        &self,
        req: &NewClientRunRequest<'_>,
    ) -> Result<ClientCreateSessionOutcome> {
        if !req.attachments.is_empty() {
            return Err(CoreError::Invalid(
                "创建会话的首条消息不能携带附件；请先创建会话再上传".into(),
            ));
        }
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let bot_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_profiles WHERE id=?1 AND user_id=?2)",
            params![req.bot_id, req.user_id],
            |r| r.get(0),
        )?;
        if !bot_exists {
            return Ok(ClientCreateSessionOutcome::NotFound);
        }

        if let Some((session_id, message_id, run_id, fingerprint)) = tx
            .query_row(
                "SELECT session_id,message_id,run_id,request_fingerprint
                 FROM client_session_creations
                 WHERE user_id=?1 AND bot_id=?2 AND idempotency_key=?3",
                params![req.user_id, req.bot_id, req.idempotency_key],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        {
            if fingerprint != req.request_fingerprint {
                return Ok(ClientCreateSessionOutcome::IdempotencyConflict);
            }
            let run = Self::load_client_run_conn(&tx, &run_id)?
                .ok_or_else(|| CoreError::Invalid("幂等记录指向的运行不存在".into()))?;
            let session = Self::load_client_session_summary_conn(&tx, req.user_id, &session_id)?
                .ok_or_else(|| CoreError::Invalid("幂等记录指向的会话不存在".into()))?;
            let session_seq =
                Self::client_message_seq_conn(&tx, &session_id, &message_id)?.unwrap_or(0);
            tx.commit()?;
            return Ok(ClientCreateSessionOutcome::Created {
                session,
                run: Box::new(run),
                message_id,
                session_seq,
                replayed: true,
            });
        }

        let session_id = new_session_id();
        let title = match req.title {
            // 标题统一做归一化：即使客户端传入，也不允许换行进入标题。
            Some(title) => title.replace(['\r', '\n'], " "),
            None => session_title(req.content),
        };
        let provider_id: Option<String> = tx.query_row(
            "SELECT provider_id FROM bot_profiles WHERE id=?1",
            params![req.bot_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO agent_sessions
                (id,user_id,bot_id,title,provider_id,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?6)",
            params![
                session_id,
                req.user_id,
                req.bot_id,
                title,
                provider_id,
                req.now
            ],
        )?;
        tx.execute(
            "INSERT INTO client_session_counters (session_id,last_event_seq,oldest_event_seq)
             VALUES (?1,0,1)",
            params![session_id],
        )?;

        let (message_id, session_seq) =
            Self::append_user_client_message_tx(&mut tx, &session_id, req.content, req.now)?;
        let run = Self::insert_queued_client_run_tx(&mut tx, req, &session_id, &message_id)?;
        Self::append_queued_events_tx(&mut tx, &run, session_seq, req.content, req.now)?;
        Self::insert_client_active_tx(
            &mut tx,
            &session_id,
            &run.id,
            "v1",
            req.user_id,
            req.bot_id,
            "queued",
            req.now,
        )?;
        tx.execute(
            "INSERT INTO client_session_creations
                (user_id,bot_id,idempotency_key,request_fingerprint,session_id,message_id,
                 run_id,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                req.user_id,
                req.bot_id,
                req.idempotency_key,
                req.request_fingerprint,
                session_id,
                message_id,
                run.id,
                req.now
            ],
        )?;
        let run = Self::load_client_run_conn(&tx, &run.id)?
            .ok_or_else(|| CoreError::Invalid("新运行的读取失败".into()))?;
        let session = Self::load_client_session_summary_conn(&tx, req.user_id, &session_id)?
            .ok_or_else(|| CoreError::Invalid("新会话的读取失败".into()))?;
        tx.commit()?;
        Ok(ClientCreateSessionOutcome::Created {
            session,
            run: Box::new(run),
            message_id,
            session_seq,
            replayed: false,
        })
    }

    /// Atomic send into an existing session. Replays are resolved before the
    /// active-run check so a lost 202 can always be recovered while the run is
    /// still queued or running.
    pub fn send_client_message_run(
        &self,
        req: &NewClientRunRequest<'_>,
    ) -> Result<ClientSendOutcome> {
        let session_id = req
            .session_id
            .ok_or_else(|| CoreError::Invalid("发送必须指定会话".into()))?;
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_row: Option<(i64, String)> = tx
            .query_row(
                "SELECT user_id, bot_id FROM agent_sessions WHERE id=?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((owner, session_bot)) = session_row else {
            return Ok(ClientSendOutcome::NotFound);
        };
        if owner != req.user_id || session_bot != req.bot_id {
            return Ok(ClientSendOutcome::NotFound);
        }
        let bot_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM bot_profiles WHERE id=?1 AND user_id=?2)",
            params![req.bot_id, req.user_id],
            |r| r.get(0),
        )?;
        if !bot_exists {
            return Ok(ClientSendOutcome::NotFound);
        }

        if let Some((run_id, fingerprint)) = tx
            .query_row(
                "SELECT id,request_fingerprint FROM client_runs
                 WHERE session_id=?1 AND idempotency_key=?2",
                params![session_id, req.idempotency_key],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if fingerprint != req.request_fingerprint {
                return Ok(ClientSendOutcome::IdempotencyConflict);
            }
            let run = Self::load_client_run_conn(&tx, &run_id)?
                .ok_or_else(|| CoreError::Invalid("幂等记录指向的运行不存在".into()))?;
            let session_seq =
                Self::client_message_seq_conn(&tx, session_id, &run.message_id)?.unwrap_or(0);
            tx.commit()?;
            return Ok(ClientSendOutcome::Created {
                run: Box::new(run),
                session_seq,
                replayed: true,
            });
        }

        if let Some((run_id, fingerprint)) = tx
            .query_row(
                "SELECT id,request_fingerprint FROM client_runs
                 WHERE session_id=?1 AND client_message_id=?2",
                params![session_id, req.client_message_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?
        {
            if fingerprint != req.request_fingerprint {
                return Ok(ClientSendOutcome::ClientMessageConflict);
            }
            let run = Self::load_client_run_conn(&tx, &run_id)?
                .ok_or_else(|| CoreError::Invalid("消息记录指向的运行不存在".into()))?;
            let session_seq =
                Self::client_message_seq_conn(&tx, session_id, &run.message_id)?.unwrap_or(0);
            tx.commit()?;
            return Ok(ClientSendOutcome::Created {
                run: Box::new(run),
                session_seq,
                replayed: true,
            });
        }

        if let Some(active_run_id) = Self::client_active_run_id_conn(&tx, session_id)? {
            return Ok(ClientSendOutcome::SessionRunActive { active_run_id });
        }

        if req.attachments.len() > 4 {
            return Ok(ClientSendOutcome::AttachmentNotReady);
        }
        {
            let mut seen = std::collections::HashSet::new();
            for attachment_id in req.attachments {
                if !seen.insert(attachment_id.as_str()) {
                    return Ok(ClientSendOutcome::AttachmentNotReady);
                }
                let row: Option<(String, Option<String>, Option<i64>)> = tx
                    .query_row(
                        "SELECT status,message_id,expires_at FROM client_attachments
                         WHERE id=?1 AND user_id=?2 AND bot_id=?3 AND session_id=?4",
                        params![attachment_id, req.user_id, req.bot_id, session_id],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                let Some((status, message_id, expires_at)) = row else {
                    return Ok(ClientSendOutcome::AttachmentNotFound);
                };
                let expired = expires_at.is_some_and(|at| at <= req.now);
                if status != "ready" || message_id.is_some() || expired {
                    return Ok(ClientSendOutcome::AttachmentNotReady);
                }
            }
        }

        let (message_id, session_seq) =
            Self::append_user_client_message_tx(&mut tx, session_id, req.content, req.now)?;
        let run = Self::insert_queued_client_run_tx(&mut tx, req, session_id, &message_id)?;
        for attachment_id in req.attachments {
            let changed = tx.execute(
                "UPDATE client_attachments
                 SET message_id=?1, run_id=?2, expires_at=NULL
                 WHERE id=?3 AND user_id=?4 AND bot_id=?5 AND session_id=?6
                   AND status='ready' AND message_id IS NULL",
                params![
                    message_id,
                    run.id,
                    attachment_id,
                    req.user_id,
                    req.bot_id,
                    session_id
                ],
            )?;
            if changed != 1 {
                return Err(CoreError::Invalid("附件引用在事务中被抢占".into()));
            }
        }
        Self::append_queued_events_tx(&mut tx, &run, session_seq, req.content, req.now)?;
        Self::insert_client_active_tx(
            &mut tx,
            session_id,
            &run.id,
            "v1",
            req.user_id,
            req.bot_id,
            "queued",
            req.now,
        )?;
        let run = Self::load_client_run_conn(&tx, &run.id)?
            .ok_or_else(|| CoreError::Invalid("新运行的读取失败".into()))?;
        tx.commit()?;
        Ok(ClientSendOutcome::Created {
            run: Box::new(run),
            session_seq,
            replayed: false,
        })
    }

    /// Append one already-sanitized event to an active run. Terminal runs
    /// reject late events instead of extending a closed stream. A delta that
    /// does not fit the per-run event budget is dropped (`Dropped`) after the
    /// live gap marker is persisted; the caller must keep executing.
    pub fn append_client_run_event(
        &self,
        run_id: &str,
        event_type: &str,
        payload: &serde_json::Value,
        ts: i64,
    ) -> Result<ClientEventAppendOutcome> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(run) = Self::load_client_run_conn(&tx, run_id)? else {
            return Ok(ClientEventAppendOutcome::Closed);
        };
        if !matches!(
            run.status.as_str(),
            "queued" | "running" | "cancel_requested"
        ) {
            return Ok(ClientEventAppendOutcome::Closed);
        }
        let enforce = event_type == "message.delta";
        match Self::append_client_event_bounded_in_tx(
            &mut tx, &run, event_type, payload, ts, enforce,
        )? {
            Some(seq) => {
                tx.commit()?;
                Ok(ClientEventAppendOutcome::Stored(seq))
            }
            None => {
                tx.commit()?;
                Ok(ClientEventAppendOutcome::Dropped)
            }
        }
    }

    /// Mark the live delta-gap control frame for an active run. Called when
    /// the worker's own 32 KiB delta budget is exhausted. It is not a
    /// persisted event and does not consume an event seq.
    pub fn mark_client_run_delta_gap(&self, run_id: &str, reason: &str, ts: i64) -> Result<bool> {
        let conn = self.c()?;
        let changed = conn.execute(
            "UPDATE client_runs
             SET delta_gap_at=COALESCE(delta_gap_at,?1),
                 delta_gap_reason=COALESCE(delta_gap_reason,?2)
             WHERE id=?3 AND status IN ('queued','running','cancel_requested')",
            params![ts, reason, run_id],
        )?;
        Ok(changed == 1)
    }

    fn finalize_client_run_in_tx(
        tx: &mut rusqlite::Transaction<'_>,
        run: &ClientRunRow,
        term: ClientTerminal,
        ts: i64,
    ) -> Result<bool> {
        if !matches!(
            run.status.as_str(),
            "queued" | "running" | "cancel_requested"
        ) {
            return Ok(false);
        }
        let message_id = client_assistant_message_id(&run.id);
        let (
            status,
            finalized_status,
            content,
            event_type,
            payload,
            error_code,
            error_public,
            recovery_reason,
        ) = match term {
            ClientTerminal::Completed { content } => (
                "completed",
                "committed",
                content,
                "run.completed",
                serde_json::json!({
                    "message_id": message_id,
                    "stop": "completed",
                    "status": "completed",
                }),
                None,
                None,
                None,
            ),
            ClientTerminal::Cancelled { content } => (
                "cancelled",
                "cancelled",
                content,
                "run.cancelled",
                serde_json::json!({
                    "message_id": message_id,
                    "status": "cancelled",
                }),
                None,
                None,
                None,
            ),
            ClientTerminal::Failed { code, message } => (
                "failed",
                "failed",
                String::new(),
                "run.failed",
                serde_json::json!({
                    "code": code,
                    "message": message,
                }),
                Some(code),
                Some(message),
                None,
            ),
            ClientTerminal::Interrupted { reason } => (
                "interrupted",
                "failed",
                String::new(),
                "run.interrupted",
                serde_json::json!({ "reason": reason }),
                Some("run_interrupted".to_string()),
                Some("面板重启，运行已中断，请人工检查".to_string()),
                Some(reason),
            ),
        };

        let seq = append_agent_message_in_tx(tx, &run.session_id, "assistant", &content, ts)?;
        Self::insert_client_message_mapping_tx(tx, &run.session_id, seq, &message_id)?;
        Self::append_client_event_in_tx(
            tx,
            run,
            "message.finalized",
            &serde_json::json!({
                "message_id": message_id,
                "seq": seq,
                "content": content,
                "status": finalized_status,
            }),
            ts,
        )?;
        Self::append_client_event_in_tx(tx, run, event_type, &payload, ts)?;
        let changed = tx.execute(
            "UPDATE client_runs
             SET status=?1, finished_at=?2, heartbeat_at=?2,
                 error_code=?3, error_public=?4, recovery_reason=?5
             WHERE id=?6 AND status IN ('queued','running','cancel_requested')",
            params![
                status,
                ts,
                error_code,
                error_public,
                recovery_reason,
                run.id
            ],
        )?;
        if changed != 1 {
            return Err(CoreError::Invalid("运行已终态，终态事务回滚".into()));
        }
        // Idempotent release: a late task must never delete a newer round's
        // lock, so the run id is part of the predicate.
        tx.execute(
            "DELETE FROM client_session_active WHERE session_id=?1 AND run_id=?2",
            params![run.session_id, run.id],
        )?;
        Ok(true)
    }

    /// Terminal transaction: final assistant message + mapping + finalized
    /// event + run terminal event + run status + active-lock release.
    pub fn finalize_client_run(
        &self,
        run_id: &str,
        term: ClientTerminal,
    ) -> Result<Option<ClientRunRow>> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(run) = Self::load_client_run_conn(&tx, run_id)? else {
            return Ok(None);
        };
        Self::finalize_client_run_in_tx(&mut tx, &run, term, now())?;
        let updated = Self::load_client_run_conn(&tx, run_id)?;
        tx.commit()?;
        Ok(updated)
    }

    /// queued -> running. A cancel intent that arrived before the worker
    /// started is honoured here without ever entering the model loop.
    pub fn mark_client_run_started(&self, run_id: &str) -> Result<ClientRunStartOutcome> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(run) = Self::load_client_run_conn(&tx, run_id)? else {
            return Ok(ClientRunStartOutcome::NotFound);
        };
        match run.status.as_str() {
            "queued" => {
                let ts = now();
                tx.execute(
                    "UPDATE client_runs
                     SET status='running', started_at=?1, heartbeat_at=?1
                     WHERE id=?2 AND status='queued'",
                    params![ts, run_id],
                )?;
                tx.execute(
                    "UPDATE client_session_active SET status='running', heartbeat_at=?1
                     WHERE session_id=?2 AND run_id=?3",
                    params![ts, run.session_id, run.id],
                )?;
                Self::append_client_event_in_tx(
                    &mut tx,
                    &run,
                    "run.started",
                    &serde_json::json!({ "started_at": ts }),
                    ts,
                )?;
                let updated = Self::load_client_run_conn(&tx, run_id)?
                    .ok_or_else(|| CoreError::Invalid("运行读取失败".into()))?;
                tx.commit()?;
                Ok(ClientRunStartOutcome::Started(updated))
            }
            "cancel_requested" => {
                Self::finalize_client_run_in_tx(
                    &mut tx,
                    &run,
                    ClientTerminal::Cancelled {
                        content: String::new(),
                    },
                    now(),
                )?;
                let updated = Self::load_client_run_conn(&tx, run_id)?
                    .ok_or_else(|| CoreError::Invalid("运行读取失败".into()))?;
                tx.commit()?;
                Ok(ClientRunStartOutcome::Cancelled(updated))
            }
            _ => {
                tx.commit()?;
                Ok(ClientRunStartOutcome::Terminal(run))
            }
        }
    }

    /// Persist a cooperative cancel intent and its event. The in-memory
    /// signal is sent by the caller after this commits.
    pub fn request_client_run_cancel(
        &self,
        user_id: i64,
        run_id: &str,
        reason: Option<&str>,
    ) -> Result<ClientCancelOutcome> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(run) = Self::load_client_run_conn(&tx, run_id)? else {
            return Ok(ClientCancelOutcome::NotFound);
        };
        if run.user_id != user_id {
            return Ok(ClientCancelOutcome::NotFound);
        }
        match run.status.as_str() {
            "completed" | "failed" | "cancelled" | "interrupted" => {
                tx.commit()?;
                return Ok(ClientCancelOutcome::Terminal(run));
            }
            "cancel_requested" => {
                tx.commit()?;
                return Ok(ClientCancelOutcome::AlreadyRequested(run));
            }
            _ => {}
        }
        let ts = now();
        tx.execute(
            "UPDATE client_runs
             SET status='cancel_requested', cancel_requested_at=COALESCE(cancel_requested_at,?1),
                 cancel_reason=COALESCE(?2,cancel_reason)
             WHERE id=?3 AND status IN ('queued','running')",
            params![ts, reason, run.id],
        )?;
        tx.execute(
            "UPDATE client_session_active SET status='cancel_requested', heartbeat_at=?1
             WHERE session_id=?2 AND run_id=?3",
            params![ts, run.session_id, run.id],
        )?;
        let mut payload = serde_json::json!({ "requested_at": ts });
        if let Some(reason) = reason {
            payload["reason"] = serde_json::json!(reason);
        }
        Self::append_client_event_in_tx(&mut tx, &run, "run.cancel_requested", &payload, ts)?;
        let updated = Self::load_client_run_conn(&tx, run_id)?
            .ok_or_else(|| CoreError::Invalid("运行读取失败".into()))?;
        tx.commit()?;
        Ok(ClientCancelOutcome::Requested(updated))
    }

    /// Startup recovery: queued -> cancelled, running/cancel_requested ->
    /// interrupted. Never re-runs, never compensates; clears every leftover
    /// active lock (including old-Web `web:` rows) because both processes'
    /// in-memory tasks are gone.
    pub fn recover_orphan_client_runs(&self) -> Result<(usize, usize, usize)> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let active: Vec<ClientRunRow> = {
            let mut stmt = tx.prepare(&format!(
                "SELECT {CLIENT_RUN_COLUMNS}{CLIENT_RUN_FROM}
                 WHERE r.status IN ('queued','running','cancel_requested')
                 ORDER BY r.queued_at ASC"
            ))?;
            let rows = stmt.query_map([], map_client_run)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let ts = now();
        let mut cancelled = 0usize;
        let mut interrupted = 0usize;
        for run in active {
            let term = if run.status == "queued" {
                cancelled += 1;
                ClientTerminal::Cancelled {
                    content: String::new(),
                }
            } else {
                interrupted += 1;
                ClientTerminal::Interrupted {
                    reason: "process_restart".into(),
                }
            };
            Self::finalize_client_run_in_tx(&mut tx, &run, term, ts)?;
        }
        let cleared = tx.execute("DELETE FROM client_session_active", [])?;
        tx.commit()?;
        drop(conn);
        // Recovery must not be rolled back by an audit write failure: the
        // terminal states and lock release are already durable. The audit is
        // best effort, matching device revocation's post-commit path.
        if let Err(e) = self.audit(
            None,
            Some("system"),
            None,
            "client_run_recovery",
            Some(&format!(
                "cancelled={cancelled} interrupted={interrupted} locks_cleared={cleared}"
            )),
        ) {
            tracing::warn!(error = %e, "客户端运行恢复审计写入失败");
        }
        Ok((cancelled, interrupted, cleared))
    }

    fn advance_oldest_event_seq_for_session_tx(
        tx: &mut rusqlite::Transaction<'_>,
        session_id: &str,
    ) -> Result<()> {
        tx.execute(
            "UPDATE client_session_counters
             SET oldest_event_seq = MAX(
                 oldest_event_seq,
                 COALESCE((SELECT MIN(e.seq) FROM client_run_events e
                           WHERE e.session_id = ?1),
                          last_event_seq + 1)
             )
             WHERE session_id = ?1",
            params![session_id],
        )?;
        Ok(())
    }

    fn advance_oldest_event_seq_tx(tx: &mut rusqlite::Transaction<'_>) -> Result<()> {
        tx.execute(
            "UPDATE client_session_counters
             SET oldest_event_seq = MAX(
                 oldest_event_seq,
                 COALESCE((SELECT MIN(e.seq) FROM client_run_events e
                           WHERE e.session_id = client_session_counters.session_id),
                          last_event_seq + 1)
             )",
            [],
        )?;
        Ok(())
    }

    /// Short-term event retention. Terminal-run events are deliberately kept
    /// until their run ages out; only active-run events are pruned here.
    pub fn prune_client_events(&self, before: i64) -> Result<usize> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Keep the per-run stats accurate: collect lengths of the rows that
        // will disappear, delete, then decrement each affected run.
        let removed: Vec<(String, i64)> = {
            let mut stmt = tx.prepare(
                "SELECT run_id,LENGTH(CAST(payload_json AS BLOB)) FROM client_run_events
                 WHERE created_at < ?1
                   AND run_id IN (SELECT id FROM client_runs
                                  WHERE status IN ('queued','running','cancel_requested'))",
            )?;
            let rows = stmt.query_map(params![before], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let deleted = tx.execute(
            "DELETE FROM client_run_events
             WHERE created_at < ?1
               AND run_id IN (SELECT id FROM client_runs
                              WHERE status IN ('queued','running','cancel_requested'))",
            params![before],
        )?;
        if deleted > 0 {
            let mut per_run: std::collections::HashMap<String, (i64, i64)> =
                std::collections::HashMap::new();
            for (run_id, size) in removed {
                let entry = per_run.entry(run_id).or_insert((0, 0));
                entry.0 += 1;
                entry.1 += size;
            }
            for (run_id, (count, bytes)) in per_run {
                tx.execute(
                    "UPDATE client_runs
                     SET event_count=MAX(0,event_count-?1),
                         event_bytes=MAX(0,event_bytes-?2)
                     WHERE id=?3",
                    params![count, bytes, run_id],
                )?;
            }
        }
        Self::advance_oldest_event_seq_tx(&mut tx)?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Run retention: delete terminal runs older than the cutoff, cascading
    /// events. A persistent tombstone is written first so a client holding a
    /// cached run id gets `run_expired` instead of pretending it never existed.
    /// Creation idempotency rows are removed with their run so the same key can
    /// be reused after expiry. Watermarks advance monotonically.
    pub fn prune_client_runs(&self, before: i64) -> Result<usize> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT OR IGNORE INTO client_run_tombstones
                (run_id,user_id,session_id,bot_id,expired_at)
             SELECT id,user_id,session_id,bot_id,?1 FROM client_runs
             WHERE finished_at IS NOT NULL AND finished_at < ?2
               AND status IN ('completed','failed','cancelled','interrupted')",
            params![now(), before],
        )?;
        tx.execute(
            "DELETE FROM client_session_creations
             WHERE run_id IN (SELECT id FROM client_runs
                              WHERE finished_at IS NOT NULL AND finished_at < ?1
                                AND status IN ('completed','failed','cancelled','interrupted'))",
            params![before],
        )?;
        let deleted = tx.execute(
            "DELETE FROM client_runs
             WHERE finished_at IS NOT NULL AND finished_at < ?1
               AND status IN ('completed','failed','cancelled','interrupted')",
            params![before],
        )?;
        Self::advance_oldest_event_seq_tx(&mut tx)?;
        tx.commit()?;
        Ok(deleted)
    }

    /// Active lock for one session, independent of channel and memory state.
    pub fn client_session_active_run_id(&self, session_id: &str) -> Result<Option<String>> {
        let conn = self.c()?;
        Self::client_active_run_id_conn(&conn, session_id)
    }

    /// Old-Web admission into the same persistent session lock table. The
    /// returned lock must be released with `run_id = web:<chat_id>`.
    pub fn acquire_web_client_session_active(
        &self,
        session_id: &str,
        user_id: i64,
        bot_id: &str,
        web_run_id: &str,
        ts: i64,
    ) -> Result<ClientActiveOutcome> {
        let mut conn = self.c()?;
        let mut tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_row: Option<(i64, String)> = tx
            .query_row(
                "SELECT user_id, bot_id FROM agent_sessions WHERE id=?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((owner, session_bot)) = session_row else {
            return Ok(ClientActiveOutcome::NotFound);
        };
        if owner != user_id || session_bot != bot_id {
            return Ok(ClientActiveOutcome::NotFound);
        }
        if let Some(active_run_id) = Self::client_active_run_id_conn(&tx, session_id)? {
            return Ok(ClientActiveOutcome::Busy { active_run_id });
        }
        Self::insert_client_active_tx(
            &mut tx, session_id, web_run_id, "web", user_id, bot_id, "running", ts,
        )?;
        tx.commit()?;
        Ok(ClientActiveOutcome::Acquired)
    }

    /// Idempotent release: only the exact (session, run) pair is removed.
    pub fn release_client_session_active(&self, session_id: &str, run_id: &str) -> Result<bool> {
        let conn = self.c()?;
        Ok(conn.execute(
            "DELETE FROM client_session_active WHERE session_id=?1 AND run_id=?2",
            params![session_id, run_id],
        )? > 0)
    }

    /// ZAO-03C: create a pending attachment bound to an owned Bot/session.
    /// The object path is server-generated; callers never pass a host path.
    #[allow(clippy::too_many_arguments)]
    pub fn create_client_attachment(
        &self,
        user_id: i64,
        bot_id: &str,
        session_id: &str,
        filename: &str,
        mime: &str,
        size_bytes: i64,
        sha256: &str,
        object_path: &str,
        now: i64,
    ) -> Result<ClientAttachmentApplyOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_bot: Option<(i64, String)> = tx
            .query_row(
                "SELECT user_id, bot_id FROM agent_sessions WHERE id=?1",
                params![session_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if session_bot != Some((user_id, bot_id.to_string())) {
            return Ok(ClientAttachmentApplyOutcome::NotFound);
        }
        let id = client_random_id("att_");
        tx.execute(
            "INSERT INTO client_attachments
                (id,user_id,bot_id,session_id,filename,mime,size_bytes,sha256,object_path,
                 status,created_at,expires_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'pending',?10,?11)",
            params![
                id,
                user_id,
                bot_id,
                session_id,
                filename,
                mime,
                size_bytes,
                sha256,
                object_path,
                now,
                now + 24 * 3600
            ],
        )?;
        let row = Self::load_client_attachment_conn(&tx, user_id, &id)?
            .ok_or_else(|| CoreError::Invalid("新附件读取失败".into()))?;
        tx.commit()?;
        Ok(ClientAttachmentApplyOutcome::Created(Box::new(row)))
    }

    fn load_client_attachment_conn(
        conn: &rusqlite::Connection,
        user_id: i64,
        attachment_id: &str,
    ) -> Result<Option<ClientAttachmentRow>> {
        Ok(conn
            .query_row(
                "SELECT id,user_id,bot_id,session_id,message_id,run_id,filename,mime,size_bytes,
                        sha256,object_path,status,created_at,expires_at,ready_at,deleted_at
                 FROM client_attachments WHERE id=?1 AND user_id=?2",
                params![attachment_id, user_id],
                map_client_attachment,
            )
            .optional()?)
    }

    pub fn get_client_attachment(
        &self,
        user_id: i64,
        attachment_id: &str,
    ) -> Result<Option<ClientAttachmentRow>> {
        let conn = self.c()?;
        Self::load_client_attachment_conn(&conn, user_id, attachment_id)
    }

    /// Pending -> ready after the route verified hash, size and magic. Returns
    /// `NotReady` for expired/deleted/already-consumed rows; repeated upload
    /// of an already-ready row is treated as ready by the route, not here.
    pub fn mark_client_attachment_ready(
        &self,
        user_id: i64,
        attachment_id: &str,
        size_bytes: i64,
        sha256: &str,
        now: i64,
    ) -> Result<ClientAttachmentReadyOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let changed = tx.execute(
            "UPDATE client_attachments
             SET status='ready', size_bytes=?1, sha256=?2, ready_at=?3, expires_at=NULL
             WHERE id=?4 AND user_id=?5 AND status='pending'
               AND (expires_at IS NULL OR expires_at > ?3)",
            params![size_bytes, sha256, now, attachment_id, user_id],
        )?;
        if changed != 1 {
            let exists = Self::load_client_attachment_conn(&tx, user_id, attachment_id)?;
            return Ok(match exists {
                Some(_) => ClientAttachmentReadyOutcome::NotReady,
                None => ClientAttachmentReadyOutcome::NotFound,
            });
        }
        let row = Self::load_client_attachment_conn(&tx, user_id, attachment_id)?
            .ok_or_else(|| CoreError::Invalid("附件读取失败".into()))?;
        tx.commit()?;
        Ok(ClientAttachmentReadyOutcome::Ready(Box::new(row)))
    }

    /// Idempotency support: ids + declared sha256 for fingerprinting, in
    /// request order. Returns `None` if any id is not owned by this exact
    /// user/bot/session. Status/message linkage is checked by the send
    /// transaction, so an idempotent replay still resolves its fingerprint.
    pub fn client_attachment_refs(
        &self,
        user_id: i64,
        bot_id: &str,
        session_id: &str,
        attachment_ids: &[String],
    ) -> Result<Option<Vec<(String, String)>>> {
        let conn = self.c()?;
        let mut out = Vec::with_capacity(attachment_ids.len());
        for id in attachment_ids {
            let row: Option<(String, String)> = conn
                .query_row(
                    "SELECT id,sha256 FROM client_attachments
                     WHERE id=?1 AND user_id=?2 AND bot_id=?3 AND session_id=?4",
                    params![id, user_id, bot_id, session_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some(row) = row else {
                return Ok(None);
            };
            out.push(row);
        }
        Ok(Some(out))
    }

    /// Tombstone an unreferenced attachment and enqueue physical cleanup.
    /// A referenced attachment cannot be removed separately (409).
    pub fn delete_client_attachment(
        &self,
        user_id: i64,
        attachment_id: &str,
        now: i64,
    ) -> Result<ClientAttachmentDeleteOutcome> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(row) = Self::load_client_attachment_conn(&tx, user_id, attachment_id)? else {
            return Ok(ClientAttachmentDeleteOutcome::NotFound);
        };
        if row.status == "deleted" {
            return Ok(ClientAttachmentDeleteOutcome::Deleted);
        }
        if row.message_id.is_some() {
            return Ok(ClientAttachmentDeleteOutcome::InUse);
        }
        tx.execute(
            "INSERT INTO client_attachment_cleanup (attachment_id,object_path,created_at,updated_at)
             VALUES (?1,?2,?3,?3)",
            params![row.id, row.object_path, now],
        )?;
        tx.execute(
            "UPDATE client_attachments SET status='deleted', deleted_at=?1 WHERE id=?2",
            params![now, row.id],
        )?;
        tx.commit()?;
        Ok(ClientAttachmentDeleteOutcome::Deleted)
    }

    /// Expire pending attachments after 24 hours and enqueue cleanup.
    /// Referenced ready attachments never expire here (reference retention).
    pub fn expire_client_attachments(&self, now: i64) -> Result<usize> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id,object_path FROM client_attachments
                 WHERE status='pending' AND message_id IS NULL
                   AND expires_at IS NOT NULL AND expires_at <= ?1",
            )?;
            let rows = stmt.query_map(params![now], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, path) in &rows {
            tx.execute(
                "INSERT INTO client_attachment_cleanup
                    (attachment_id,object_path,created_at,updated_at)
                 VALUES (?1,?2,?3,?3)",
                params![id, path, now],
            )?;
            tx.execute(
                "UPDATE client_attachments SET status='deleted', deleted_at=?1 WHERE id=?2",
                params![now, id],
            )?;
        }
        tx.commit()?;
        Ok(rows.len())
    }

    pub fn pending_client_attachment_cleanup(
        &self,
        limit: usize,
    ) -> Result<Vec<ClientAttachmentCleanupRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id,attachment_id,object_path,attempts FROM client_attachment_cleanup
             ORDER BY id ASC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(ClientAttachmentCleanupRow {
                id: r.get(0)?,
                attachment_id: r.get(1)?,
                object_path: r.get(2)?,
                attempts: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Successful physical cleanup removes the outbox row and the now-empty
    /// tombstone row. Access stays closed (404) either way; sessions that were
    /// deleted already cascaded their attachment rows.
    pub fn complete_client_attachment_cleanup(&self, outbox_id: i64) -> Result<()> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let attachment_id: Option<String> = tx
            .query_row(
                "SELECT attachment_id FROM client_attachment_cleanup WHERE id=?1",
                params![outbox_id],
                |r| r.get(0),
            )
            .optional()?;
        tx.execute(
            "DELETE FROM client_attachment_cleanup WHERE id=?1",
            params![outbox_id],
        )?;
        if let Some(attachment_id) = attachment_id {
            tx.execute(
                "DELETE FROM client_attachments
                 WHERE id=?1 AND status='deleted' AND message_id IS NULL",
                params![attachment_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Failed cleanup stays in the outbox for the next maintenance tick.
    pub fn retry_client_attachment_cleanup(
        &self,
        outbox_id: i64,
        error: &str,
        now: i64,
    ) -> Result<()> {
        let conn = self.c()?;
        conn.execute(
            "UPDATE client_attachment_cleanup
             SET attempts=attempts+1, last_error=?1, updated_at=?2 WHERE id=?3",
            params![error, now, outbox_id],
        )?;
        Ok(())
    }

    /// Message seq of a v1 message id, used by the worker to stop history at
    /// the run's user message.
    pub fn client_message_seq(&self, session_id: &str, message_id: &str) -> Result<Option<i64>> {
        let conn = self.c()?;
        Self::client_message_seq_conn(&conn, session_id, message_id)
    }

    // ---------- 主密钥轮换（R-27） ----------

    /// 用 `new` 重新加密五类密文字段，返回每张表实际改写的行数。
    ///
    /// 单个 `BEGIN IMMEDIATE` 事务：任何一行解密失败都整体回滚，数据库保持
    /// 轮换前的样子；全部成功才提交。只更新密文列（`providers.api_key_enc`、
    /// `users.totp_secret_enc`、`db_connections.password_enc`、
    /// `alert_rules.target_enc`、`docker_registries.password_enc`），
    /// NULL / 空串原样保留，其它列一概不碰。
    ///
    /// 调用方负责先停面板（`DataDirLock` 已持有），并在成功后替换 `master.key`。
    pub fn reencrypt_secrets(&self, old: &MasterKey, new: &MasterKey) -> Result<RekeyReport> {
        let mut conn = self.c()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = RekeyReport::default();

        // providers.api_key_enc 是 BLOB（NOT NULL）；空 Vec 表示「没有密钥」。
        {
            let mut stmt = tx.prepare("SELECT id, api_key_enc FROM providers")?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            // 先收完再 UPDATE：不在 SELECT 游标打开时改同一张表。
            drop(stmt);
            for (id, blob) in rows {
                if blob.is_empty() {
                    continue;
                }
                let plain = Zeroizing::new(decrypt_for_rekey(
                    old,
                    "providers",
                    "api_key_enc",
                    &id,
                    &blob,
                )?);
                let re = new.encrypt(&plain)?;
                tx.execute(
                    "UPDATE providers SET api_key_enc = ?1 WHERE id = ?2",
                    params![re, id],
                )?;
                report.providers += 1;
            }
        }

        report.users = reencrypt_hex_column(&tx, "users", "totp_secret_enc", old, new)?;
        report.db_connections =
            reencrypt_hex_column(&tx, "db_connections", "password_enc", old, new)?;
        report.alert_rules = reencrypt_hex_column(&tx, "alert_rules", "target_enc", old, new)?;
        report.docker_registries =
            reencrypt_hex_column(&tx, "docker_registries", "password_enc", old, new)?;

        tx.commit()?;
        Ok(report)
    }

    // ---------- 公开 API Key（ADR-044） ----------

    /// 插入一把 Key。`scopes` 在这里序列化成 JSON 数组。
    ///
    /// `token_hash` 是整把 key 的 SHA-256；明文由调用方持有并只返回一次，
    /// 不进数据库、不进日志。
    #[allow(clippy::too_many_arguments)]
    pub fn insert_api_key(
        &self,
        id: &str,
        name: &str,
        prefix: &str,
        token_hash: &str,
        scopes: &[String],
        created_at: i64,
        created_by_id: i64,
        created_by: &str,
        expires_at: Option<i64>,
    ) -> Result<()> {
        let scopes_json = serde_json::to_string(scopes)
            .map_err(|_| CoreError::Invalid("API Key scopes 无法序列化为 JSON".into()))?;
        let conn = self.c()?;
        conn.execute(
            "INSERT INTO api_keys
                (id, name, prefix, token_hash, scopes, created_at, created_by_id,
                 created_by, last_used_at, last_used_ip, expires_at, revoked_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,NULL,NULL,?9,NULL)",
            params![
                id,
                name,
                prefix,
                token_hash,
                scopes_json,
                created_at,
                created_by_id,
                created_by,
                expires_at,
            ],
        )?;
        Ok(())
    }

    /// 全部 Key，按创建时间倒序（含已撤销）。永不返回 hash 或明文。
    pub fn list_api_keys(&self) -> Result<Vec<ApiKeyRow>> {
        let conn = self.c()?;
        let mut stmt = conn.prepare(
            "SELECT id, name, prefix, scopes, created_at, created_by,
                    last_used_at, last_used_ip, expires_at, revoked_at
             FROM api_keys
             ORDER BY created_at DESC, id",
        )?;
        let rows = stmt.query_map([], |r| {
            let scopes: String = r.get(3)?;
            Ok(ApiKeyRow {
                id: r.get(0)?,
                name: r.get(1)?,
                prefix: r.get(2)?,
                scopes: parse_scopes(&scopes),
                created_at: r.get(4)?,
                created_by: r.get(5)?,
                last_used_at: r.get(6)?,
                last_used_ip: r.get(7)?,
                expires_at: r.get(8)?,
                revoked_at: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 按哈希找一把**当前可用**的 Key：未撤销、未过期，且归属账号未停用。
    ///
    /// 停用账号的 Key 与无效 Key 同形（返回 None → 401）；检查放在同一条
    /// SQL 里，认证路径不会因为「Key 有效但人已停用」多一次查询。
    /// 用 LEFT JOIN + COALESCE：`api_keys.created_by_id` 没有外键，历史 Key
    /// 的创建者可能已不存在；那种行沿用旧行为（仍可认证），只有明确
    /// `scopes` 是坏 JSON 时按空数组处理（等价于没有任何权限），
    /// 不让一条坏数据把认证路径变成 500。
    pub fn api_key_by_hash(&self, hash: &str, now: i64) -> Result<Option<ApiKeyAuth>> {
        let conn = self.c()?;
        let row = conn
            .query_row(
                "SELECT k.id, k.name, k.created_by_id, k.scopes
                 FROM api_keys k
                 WHERE k.token_hash = ?1
                   AND k.revoked_at IS NULL
                   AND (k.expires_at IS NULL OR k.expires_at > ?2)",
                params![hash, now],
                |r| {
                    let scopes: String = r.get(3)?;
                    Ok(ApiKeyAuth {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        user_id: r.get(2)?,
                        scopes: parse_scopes(&scopes),
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// 软撤销。只有**当前可用**（未撤销且未过期）的行会被更新；
    /// 返回是否真的改了一行，路由据此区分 404 与成功。
    pub fn revoke_api_key(&self, id: &str, now: i64) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE api_keys SET revoked_at = ?2
             WHERE id = ?1
               AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > ?2)",
            params![id, now],
        )?;
        Ok(n > 0)
    }

    /// 记录最后使用时间/IP。节流 60 秒：距上次记录不足 60 秒时什么都不写。
    /// 返回是否真的更新了一行。
    pub fn touch_api_key(&self, id: &str, now: i64, ip: &str) -> Result<bool> {
        let conn = self.c()?;
        let n = conn.execute(
            "UPDATE api_keys
             SET last_used_at = ?2, last_used_ip = ?3
             WHERE id = ?1
               AND (last_used_at IS NULL OR ?2 - last_used_at >= 60)",
            params![id, now, ip],
        )?;
        Ok(n > 0)
    }
}

/// 解密一行。错误只包含表、列和行 id——绝不含明文或密文。
fn decrypt_for_rekey(
    old: &MasterKey,
    table: &str,
    column: &str,
    id: &str,
    blob: &[u8],
) -> Result<Vec<u8>> {
    old.decrypt(blob).map_err(|e| {
        CoreError::Invalid(format!(
            "主密钥轮换中止：{table}.{column} 的行 {id} 解密失败（{e}）；\
             事务已回滚，未写入任何更改"
        ))
    })
}

/// 三张 TEXT 列（hex 编码的同一密文）共用的重加密：SELECT → hex 解码 →
/// 解密 → 新 key 加密 → hex 编码 → UPDATE。`table` / `column` 只接受调用点
/// 常量，不来自用户输入。
fn reencrypt_hex_column(
    tx: &rusqlite::Transaction<'_>,
    table: &'static str,
    column: &'static str,
    old: &MasterKey,
    new: &MasterKey,
) -> Result<usize> {
    let select =
        format!("SELECT id, {column} FROM {table} WHERE {column} IS NOT NULL AND {column} <> ''");
    let mut stmt = tx.prepare(&select)?;
    // id 在 users 是 INTEGER、在三张新表是 TEXT：按原类型读回并原样绑定，
    // 不靠 affinity 转换。
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, Value>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    let update = format!("UPDATE {table} SET {column} = ?1 WHERE id = ?2");
    let mut n = 0usize;
    for (id, hex_text) in rows {
        let id_label = match &id {
            Value::Integer(v) => v.to_string(),
            Value::Text(v) => v.clone(),
            other => format!("{other:?}"),
        };
        let blob = hex::decode(&hex_text).map_err(|_| {
            CoreError::Invalid(format!(
                "主密钥轮换中止：{table}.{column} 的行 {id_label} 不是合法的十六进制密文；\
                 事务已回滚，未写入任何更改"
            ))
        })?;
        let plain = Zeroizing::new(decrypt_for_rekey(old, table, column, &id_label, &blob)?);
        let re = hex::encode(new.encrypt(&plain)?);
        tx.execute(&update, params![re, id])?;
        n += 1;
    }
    Ok(n)
}

/// 会话 id：`s_` + 12 位小写 hex，与运行记录 `r_`、提案 `dr_` 的命名风格一致。
fn new_session_id() -> String {
    let mut bytes = [0u8; 6];
    rand::Rng::fill(&mut rand::thread_rng(), &mut bytes);
    format!("s_{}", hex::encode(bytes))
}

/// 标题：换行换成空格，再按 Unicode 字符（不是字节）截到 60。
/// 中文一个字算一个字符；emoji 由多个 code point 组成的（如家庭 emoji）
/// 会按 code point 计多个——`chars()` 的语义就是 Rust 的 `char`。
fn session_title(raw: &str) -> String {
    raw.replace(['\r', '\n'], " ").chars().take(60).collect()
}

fn map_agent_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<AgentSessionRow> {
    Ok(AgentSessionRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        bot_id: r.get(2)?,
        title: r.get(3)?,
        provider_id: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
        message_count: r.get(7)?,
    })
}

fn map_schedule(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduleRecord> {
    Ok(ScheduleRecord {
        id: r.get(0)?,
        playbook_id: r.get(1)?,
        params: r.get(2)?,
        cron: r.get(3)?,
        enabled: r.get::<_, i32>(4)? != 0,
        next_run_at: r.get(5)?,
        last_run_at: r.get(6)?,
        last_status: r.get(7)?,
        created_by: r.get(8)?,
        created_at: r.get(9)?,
    })
}

fn map_draft(r: &rusqlite::Row<'_>) -> rusqlite::Result<DraftRecord> {
    Ok(DraftRecord {
        id: r.get(0)?,
        playbook_id: r.get(1)?,
        playbook_name: r.get(2)?,
        title: r.get(3)?,
        reason: r.get(4)?,
        params: r.get(5)?,
        dry_report: r.get(6)?,
        status: r.get(7)?,
        created_by: r.get(8)?,
        created_at: r.get(9)?,
        decided_at: r.get(10)?,
        decided_by: r.get(11)?,
        run_id: r.get(12)?,
        bot_id: r.get(13)?,
    })
}

fn map_provider(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderRow> {
    Ok(ProviderRow {
        id: r.get(0)?,
        name: r.get(1)?,
        protocol: r.get(2)?,
        base_url: r.get(3)?,
        // 列顺序是 …base_url, api_key_enc, model…
        api_key_enc: r.get(4)?,
        model: r.get(5)?,
        temperature: r.get(6)?,
        max_tokens: r.get(7)?,
        timeout_secs: r.get::<_, i64>(8)? as u64,
        extra_body: r.get(9)?,
        extra_headers: r.get(10)?,
        proxy: r.get(11)?,
        supports_tools: r.get::<_, Option<i32>>(12)?.map(|v| v != 0),
        is_default: r.get::<_, i32>(13)? != 0,
        created_at: r.get(14)?,
    })
}

/// 数据库文件只给属主读写。
///
/// 内容有会话 token 哈希、审计记录、provider 的 API Key 密文。目录 0700
/// 已经挡了一层，但文件本身不该是 0644——那是把安全性全押在
/// 「目录权限不会被改」上。
///
/// **失败只 warn 不 Err**：数据库能打开是最重要的，chmod 失败（不支持的
/// 挂载点、只读文件系统的某种挂载）属于「加固没生效」，不是「功能故障」，
/// 不该让面板起不来。
#[cfg(unix)]
fn restrict_db_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(e) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!(path = %path.display(), error = %e, "设置数据库文件权限失败");
    }
}

#[cfg(not(unix))]
fn restrict_db_permissions(_path: &Path) {}

/// 初始化等写锁的上限。空库初始化只有一份 schema，正常在毫秒级结束；等满
/// 这个时间说明另一个面板进程确实长时间占着库。
const INIT_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 运行期连接等写锁的上限。
///
/// 面板的数据库调用是同步的、直接跑在 async 处理函数里：等锁期间会卡住一个
/// 运行时线程，同时还握着连接的 Mutex，其它请求全部排在后面。5 秒（rusqlite
/// 的缺省值）已经足够宽——真正该无限容忍的是初始化，不是每一条运行期语句。
const RUNTIME_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// 把「等写锁超时」翻译成人话，其它错误原样保留。
///
/// `database is locked` / `database is busy` 在这条路径上的唯一现实来源是
/// 两个面板进程同时打开同一个库。用户不需要（也不该看到）SQLite 的原文，
/// 只需要知道「稍后再试」。
fn friendly_busy(e: CoreError) -> CoreError {
    match e {
        CoreError::Db(rusqlite::Error::SqliteFailure(err, _))
            if err.code == rusqlite::ErrorCode::DatabaseBusy
                || err.code == rusqlite::ErrorCode::DatabaseLocked =>
        {
            CoreError::Db(rusqlite::Error::SqliteFailure(
                err,
                Some("数据库正被另一个面板进程使用，等待数据库初始化锁超时，请稍后重试".into()),
            ))
        }
        other => other,
    }
}

/// 把日志模式切到 WAL，并在有上限的前提下补上「等锁」。
///
/// 切换日志模式要拿独占锁，而 SQLite 对这个操作**不调用 busy handler**：
/// 并发首次打开同一个新库时，另一方的初始化正在里面，这一句会当场返回
/// `SQLITE_BUSY: database is locked`。用与 `INIT_LOCK_TIMEOUT` 同等的
/// 有上限重试把这个等待补回来；只有锁冲突会被重试，其它失败原样上报。
fn set_wal_with_retry(conn: &Connection) -> Result<()> {
    let deadline = std::time::Instant::now() + INIT_LOCK_TIMEOUT;
    loop {
        match conn.pragma_update(None, "journal_mode", "WAL") {
            Ok(()) => return Ok(()),
            Err(e) => {
                let busy = matches!(
                    &e,
                    rusqlite::Error::SqliteFailure(err, _)
                        if err.code == rusqlite::ErrorCode::DatabaseBusy
                            || err.code == rusqlite::ErrorCode::DatabaseLocked
                );
                if !busy {
                    return Err(CoreError::Db(e));
                }
                if std::time::Instant::now() >= deadline {
                    return Err(friendly_busy(CoreError::Db(e)));
                }
                // 持锁方只做几条 DDL，10 ms 足够让它前进；继续缩短只会空转。
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 网络 / 卷备注的对象类型只允许 `network` 与 `volume`。schema 里也有
/// CHECK 约束；这里的 Rust 校验让调用方拿到清楚的错误，而不是 SQLite 原文。
fn check_docker_note_kind(kind: &str) -> Result<()> {
    if DOCKER_NOTE_KINDS.contains(&kind) {
        Ok(())
    } else {
        Err(CoreError::Invalid(format!(
            "未知的备注对象类型 `{kind}`（只能是 network / volume）"
        )))
    }
}

/// 恢复码列是 JSON 数组。坏 JSON 当作空数组并 `warn!`：
/// 它最多让恢复码失效，不该让登录路径 500。
fn parse_recovery_hashes(raw: Option<&str>) -> Vec<String> {
    match raw {
        None => Vec::new(),
        Some(text) => match serde_json::from_str::<Vec<String>>(text) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "恢复码哈希列不是合法 JSON，按空数组处理");
                Vec::new()
            }
        },
    }
}

/// `api_keys.scopes` 是 JSON 字符串数组。坏 JSON 当作空数组并 `warn!`：
/// 等价于这把 Key 没有任何权限，认证会落到 scope 检查的 403，
/// 而不是把请求变成 500。
fn parse_scopes(raw: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "API Key scopes 列不是合法 JSON 数组，按空作用域处理");
            Vec::new()
        }
    }
}

/// `client_devices.scopes_json` / `client_device_tokens.scopes_json`.
/// Bad JSON means no scope, so authorization fails closed (403/401).
fn parse_client_scopes(raw: &str) -> Vec<String> {
    match serde_json::from_str::<Vec<String>>(raw) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "客户端 scope 列不是合法 JSON 数组，按空作用域处理");
            Vec::new()
        }
    }
}

fn map_client_device(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientDeviceRow> {
    Ok(ClientDeviceRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        platform: r.get(3)?,
        client_version: r.get(4)?,
        install_id: r.get(5)?,
        public_key: r.get(6)?,
        public_key_fingerprint: r.get(7)?,
        scopes_json: r.get(8)?,
        status: r.get(9)?,
        created_at: r.get(10)?,
        approved_at: r.get(11)?,
        last_seen_at: r.get(12)?,
        revoked_at: r.get(13)?,
        revoked_by_user_id: r.get(14)?,
        revoke_reason: r.get(15)?,
    })
}

const CLIENT_DEVICE_COLUMNS: &str = "id,user_id,name,platform,client_version,install_id,\
     public_key,public_key_fingerprint,scopes_json,status,created_at,approved_at,\
     last_seen_at,revoked_at,revoked_by_user_id,revoke_reason";

const CLIENT_PAIRING_COLUMNS: &str = "id,user_id,name,code_hash,claim_secret_hash,\
     claim_attempts,exchange_attempts,status,device_id,public_key,device_name,platform,\
     client_version,install_id,exchange_challenge_hash,exchange_challenge_expires_at,\
     created_at,expires_at,approved_at,approved_by_user_id,consumed_at";

fn map_client_pairing(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientPairingRow> {
    Ok(ClientPairingRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        code_hash: r.get(3)?,
        claim_secret_hash: r.get(4)?,
        claim_attempts: r.get(5)?,
        exchange_attempts: r.get(6)?,
        status: r.get(7)?,
        device_id: r.get(8)?,
        public_key: r.get(9)?,
        device_name: r.get(10)?,
        platform: r.get(11)?,
        client_version: r.get(12)?,
        install_id: r.get(13)?,
        exchange_challenge_hash: r.get(14)?,
        exchange_challenge_expires_at: r.get(15)?,
        created_at: r.get(16)?,
        expires_at: r.get(17)?,
        approved_at: r.get(18)?,
        approved_by_user_id: r.get(19)?,
        consumed_at: r.get(20)?,
    })
}

fn map_client_device_token(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientDeviceTokenRow> {
    Ok(ClientDeviceTokenRow {
        id: r.get(0)?,
        device_id: r.get(1)?,
        user_id: r.get(2)?,
        kind: r.get(3)?,
        token_hash: r.get(4)?,
        family_id: r.get(5)?,
        generation: r.get(6)?,
        scopes_json: r.get(7)?,
        issued_at: r.get(8)?,
        expires_at: r.get(9)?,
        used_at: r.get(10)?,
        replaced_by_token_id: r.get(11)?,
        revoked_at: r.get(12)?,
        revoke_reason: r.get(13)?,
    })
}

const CLIENT_DEVICE_TOKEN_COLUMNS: &str = "id,device_id,user_id,kind,token_hash,family_id,\
     generation,scopes_json,issued_at,expires_at,used_at,replaced_by_token_id,revoked_at,\
     revoke_reason";

/// ZAO-03B run read shape. `last_event_seq` comes from the session-scoped
/// counter; it is never stored on `client_runs`.
const CLIENT_RUN_COLUMNS: &str = "r.id,r.user_id,r.bot_id,r.session_id,r.message_id,r.device_id,\
     r.kind,r.status,r.permission,r.idempotency_key,r.request_fingerprint,r.client_message_id,\
     r.cancel_requested_at,r.cancel_reason,r.queued_at,r.started_at,r.finished_at,r.heartbeat_at,\
     r.recovery_reason,r.error_code,r.error_public,r.delta_gap_at,r.delta_gap_reason,\
     COALESCE(c.last_event_seq,0)";
const CLIENT_RUN_FROM: &str = " FROM client_runs r \
     LEFT JOIN client_session_counters c ON c.session_id = r.session_id";

const CLIENT_SESSION_SUMMARY_COLUMNS: &str = "s.id,s.user_id,\
     s.bot_id,s.title,s.created_at,s.updated_at,\
     (SELECT COUNT(*) FROM agent_messages m WHERE m.session_id=s.id),\
     COALESCE(c.last_event_seq,0),\
     (SELECT r.id FROM client_runs r WHERE r.session_id=s.id \
      ORDER BY r.queued_at DESC,r.id DESC LIMIT 1)";
const CLIENT_SESSION_SUMMARY_FROM: &str = " FROM agent_sessions s \
     LEFT JOIN client_session_counters c ON c.session_id = s.id";

fn map_client_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientRunRow> {
    Ok(ClientRunRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        bot_id: r.get(2)?,
        session_id: r.get(3)?,
        message_id: r.get(4)?,
        device_id: r.get(5)?,
        kind: r.get(6)?,
        status: r.get(7)?,
        permission: r.get(8)?,
        idempotency_key: r.get(9)?,
        request_fingerprint: r.get(10)?,
        client_message_id: r.get(11)?,
        cancel_requested_at: r.get(12)?,
        cancel_reason: r.get(13)?,
        queued_at: r.get(14)?,
        started_at: r.get(15)?,
        finished_at: r.get(16)?,
        heartbeat_at: r.get(17)?,
        recovery_reason: r.get(18)?,
        error_code: r.get(19)?,
        error_public: r.get(20)?,
        delta_gap_at: r.get(21)?,
        delta_gap_reason: r.get(22)?,
        last_event_seq: r.get(23)?,
    })
}

fn map_client_attachment(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientAttachmentRow> {
    Ok(ClientAttachmentRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        bot_id: r.get(2)?,
        session_id: r.get(3)?,
        message_id: r.get(4)?,
        run_id: r.get(5)?,
        filename: r.get(6)?,
        mime: r.get(7)?,
        size_bytes: r.get(8)?,
        sha256: r.get(9)?,
        object_path: r.get(10)?,
        status: r.get(11)?,
        created_at: r.get(12)?,
        expires_at: r.get(13)?,
        ready_at: r.get(14)?,
        deleted_at: r.get(15)?,
    })
}

fn map_client_session_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<ClientSessionSummaryRow> {
    Ok(ClientSessionSummaryRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        bot_id: r.get(2)?,
        title: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
        message_count: r.get(6)?,
        last_event_seq: r.get(7)?,
        latest_run_id: r.get(8)?,
    })
}

fn scope_list_contains(scopes: &[String], required: &str) -> bool {
    scopes.iter().any(|s| s == required)
}

/// Refresh token 的最长绝对寿命：90 天。正常轮换可以延长到期时间，但任何
/// 新 refresh 的到期都不得超过该 token family 起点 + 90 天。
pub const CLIENT_REFRESH_MAX_LIFETIME_SECS: i64 = 90 * 24 * 3600;

fn insert_client_token(
    tx: &rusqlite::Transaction<'_>,
    device_id: &str,
    user_id: i64,
    family_id: &str,
    generation: i64,
    token: &NewClientDeviceToken,
) -> Result<()> {
    tx.execute(
        "INSERT INTO client_device_tokens
            (id,device_id,user_id,kind,token_hash,family_id,generation,scopes_json,
             issued_at,expires_at)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            token.id,
            device_id,
            user_id,
            token.kind,
            token.token_hash,
            family_id,
            generation,
            token.scopes_json,
            token.issued_at,
            token.expires_at
        ],
    )?;
    Ok(())
}

/// 事务内审计。仅用于要求「撤销与安全审计同事务」的路径（refresh reuse）；
/// 普通撤销在提交后写审计，失败只告警。
#[allow(clippy::too_many_arguments)]
fn audit_in_tx(
    tx: &rusqlite::Transaction<'_>,
    ts: i64,
    user_id: Option<i64>,
    username: Option<&str>,
    ip: Option<&str>,
    action: &str,
    detail: Option<&str>,
) -> Result<()> {
    tx.execute(
        "INSERT INTO audit_log (ts, user_id, username, ip, action, detail)
         VALUES (?1,?2,?3,?4,?5,?6)",
        params![ts, user_id, username, ip, action, detail],
    )?;
    Ok(())
}

/// `certificates` 的列映射只有这一份，列顺序必须与所有 SELECT 一致。
fn map_certificate(r: &rusqlite::Row<'_>) -> rusqlite::Result<CertificateRow> {
    Ok(CertificateRow {
        id: r.get(0)?,
        name: r.get(1)?,
        domain: r.get(2)?,
        source: r.get(3)?,
        cert_path: r.get(4)?,
        key_path: r.get(5)?,
        not_after: r.get(6)?,
        fingerprint: r.get(7)?,
        created_at: r.get(8)?,
    })
}

/// `alert_rules` 的列清单只有这一份，列顺序必须与 [`map_alert_rule`] 一致。
const ALERT_RULE_COLUMNS: &str = "id, name, metric, op, threshold, duration_min, aggregate, \
     channel, target_enc, enabled, state, pending_since, firing_since, \
     last_notified_at, last_resolved_at, created_at";

/// `alert_rules` 的列映射只有这一份。
fn map_alert_rule(r: &rusqlite::Row<'_>) -> rusqlite::Result<AlertRuleRow> {
    Ok(AlertRuleRow {
        id: r.get(0)?,
        name: r.get(1)?,
        metric: r.get(2)?,
        op: r.get(3)?,
        threshold: r.get(4)?,
        duration_min: r.get(5)?,
        aggregate: r.get(6)?,
        channel: r.get(7)?,
        target_enc: r.get(8)?,
        enabled: r.get::<_, i32>(9)? != 0,
        state: r.get(10)?,
        pending_since: r.get(11)?,
        firing_since: r.get(12)?,
        last_notified_at: r.get(13)?,
        last_resolved_at: r.get(14)?,
        created_at: r.get(15)?,
    })
}

/// `db_connections` 的列映射只有这一份，列顺序必须与所有 SELECT 一致。
fn map_db_connection(r: &rusqlite::Row<'_>) -> rusqlite::Result<DbConnectionRow> {
    Ok(DbConnectionRow {
        id: r.get(0)?,
        engine: r.get(1)?,
        name: r.get(2)?,
        socket: r.get(3)?,
        host: r.get(4)?,
        port: r.get(5)?,
        username: r.get(6)?,
        password_enc: r.get(7)?,
        created_at: r.get(8)?,
        origin: r.get(9)?,
        app_instance: r.get(10)?,
    })
}

/// `db_bindings` 的列映射只有这一份，列顺序必须与所有 SELECT 一致。
fn map_db_binding(r: &rusqlite::Row<'_>) -> rusqlite::Result<DbBindingRow> {
    Ok(DbBindingRow {
        id: r.get(0)?,
        source_id: r.get(1)?,
        engine: r.get(2)?,
        database: r.get(3)?,
        username: r.get(4)?,
        target_kind: r.get(5)?,
        target_id: r.get(6)?,
        note: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

/// `docker_registries` 的列映射只有这一份，列顺序必须与所有 SELECT 一致。
fn map_docker_registry(r: &rusqlite::Row<'_>) -> rusqlite::Result<DockerRegistryRow> {
    Ok(DockerRegistryRow {
        id: r.get(0)?,
        host: r.get(1)?,
        username: r.get(2)?,
        password_enc: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
    })
}

const BOT_COLUMNS: &str = "SELECT id, user_id, name, avatar, instructions, provider_id, can_propose, can_execute_low_risk, can_execute_dangerous, max_steps, max_history_messages, max_tool_result_chars, created_at, updated_at FROM bot_profiles";
const BOT_COLUMNS_WHERE_OWNER: &str = "SELECT id, user_id, name, avatar, instructions, provider_id, can_propose, can_execute_low_risk, can_execute_dangerous, max_steps, max_history_messages, max_tool_result_chars, created_at, updated_at FROM bot_profiles WHERE id=?1 AND user_id=?2";

fn map_bot(r: &rusqlite::Row<'_>) -> rusqlite::Result<BotProfileRow> {
    Ok(BotProfileRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        avatar: r.get(3)?,
        instructions: r.get(4)?,
        provider_id: r.get(5)?,
        can_propose: r.get::<_, i32>(6)? != 0,
        can_execute_low_risk: r.get::<_, i32>(7)? != 0,
        can_execute_dangerous: r.get::<_, i32>(8)? != 0,
        max_steps: r.get(9)?,
        max_history_messages: r.get(10)?,
        max_tool_result_chars: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

fn map_bot_memory(r: &rusqlite::Row<'_>) -> rusqlite::Result<BotMemoryRow> {
    Ok(BotMemoryRow {
        id: r.get(0)?,
        bot_id: r.get(1)?,
        title: r.get(2)?,
        content: r.get(3)?,
        source_session_id: r.get(4)?,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

fn map_knowledge(r: &rusqlite::Row<'_>) -> rusqlite::Result<KnowledgeRow> {
    Ok(KnowledgeRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        title: r.get(2)?,
        content: r.get(3)?,
        enabled: r.get::<_, i32>(4)? != 0,
        created_at: r.get(5)?,
        updated_at: r.get(6)?,
    })
}

fn map_bot_preset(r: &rusqlite::Row<'_>) -> rusqlite::Result<BotPresetRow> {
    Ok(BotPresetRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        instructions: r.get(3)?,
        created_at: r.get(4)?,
        updated_at: r.get(5)?,
    })
}

/// Definitive column order for every `bot_routines` SELECT and [`map_bot_routine`].
const BOT_ROUTINE_SELECT: &str = "SELECT r.id,r.bot_id,r.name,r.instructions,r.schedule,\
     r.task_type,r.params,r.enabled,r.next_run_at,r.last_run_at,r.last_status,\
     r.config_revision,r.schedule_timezone,r.policy_snapshot_json,r.created_at,r.updated_at,\
     r.notify_enabled,r.notify_webhook_enc,r.notify_on_success,r.notify_on_failure,\
     r.notify_on_skipped \
     FROM bot_routines r";

fn map_bot_routine(r: &rusqlite::Row<'_>) -> rusqlite::Result<BotRoutineRow> {
    Ok(BotRoutineRow {
        id: r.get(0)?,
        bot_id: r.get(1)?,
        name: r.get(2)?,
        instructions: r.get(3)?,
        schedule: r.get(4)?,
        task_type: r.get(5)?,
        params: r.get(6)?,
        enabled: r.get::<_, i32>(7)? != 0,
        next_run_at: r.get(8)?,
        last_run_at: r.get(9)?,
        last_status: r.get(10)?,
        config_revision: r.get(11)?,
        schedule_timezone: r.get(12)?,
        policy_snapshot_json: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
        notify_enabled: r.get::<_, i32>(16)? != 0,
        notify_webhook_enc: r.get(17)?,
        notify_on_success: r.get::<_, i32>(18)? != 0,
        notify_on_failure: r.get::<_, i32>(19)? != 0,
        notify_on_skipped: r.get::<_, i32>(20)? != 0,
    })
}

const BOT_ROUTINE_RUN_SELECT: &str = "SELECT id,routine_id,bot_id,scheduled_at,started_at,\
     finished_at,routine_name,task_type,config_revision,policy_revision,execution_status,\
     execution_kind,delivery_status,error_code,report_json,playbook_run_id,created_at,updated_at,\
     delivery_error,delivery_attempted_at \
     FROM bot_routine_runs";

fn map_bot_routine_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<BotRoutineRunRow> {
    Ok(BotRoutineRunRow {
        id: r.get(0)?,
        routine_id: r.get(1)?,
        bot_id: r.get(2)?,
        scheduled_at: r.get(3)?,
        started_at: r.get(4)?,
        finished_at: r.get(5)?,
        routine_name: r.get(6)?,
        task_type: r.get(7)?,
        config_revision: r.get(8)?,
        policy_revision: r.get(9)?,
        execution_status: r.get(10)?,
        execution_kind: r.get(11)?,
        delivery_status: r.get(12)?,
        error_code: r.get(13)?,
        report_json: r.get(14)?,
        playbook_run_id: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
        delivery_error: r.get(18)?,
        delivery_attempted_at: r.get(19)?,
    })
}

/// Policy snapshots carry their own monotonic `revision` (the published schema
/// stores it inside `policy_snapshot_json`, not as a separate column).
fn policy_revision_in_snapshot(raw: &str) -> i64 {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v.get("revision").and_then(serde_json::Value::as_i64))
        .filter(|revision| *revision >= 1)
        .unwrap_or(1)
}

/// `computers` column order shared by every SELECT and [`map_computer`].
const COMPUTER_COLUMNS: &str = "id, owner_user_id, bot_id, session_id, name, runtime, status, \
     display, mcp_port, vnc_port, rfb_port, connector_id, allowed_hosts, memory_mb, cpus, \
     vnc_password_enc, last_started_at, last_active_at, last_error, created_at, updated_at";

/// All legal `computers.status` values. Mirrors the schema CHECK so callers get
/// a readable `Invalid` instead of a raw SQLite constraint error.
const COMPUTER_STATUSES: &[&str] = &["stopped", "starting", "running", "stopping", "error"];

fn map_computer(r: &rusqlite::Row<'_>) -> rusqlite::Result<ComputerRow> {
    Ok(ComputerRow {
        id: r.get(0)?,
        owner_user_id: r.get(1)?,
        bot_id: r.get(2)?,
        session_id: r.get(3)?,
        name: r.get(4)?,
        runtime: r.get(5)?,
        status: r.get(6)?,
        display: r.get(7)?,
        mcp_port: r.get(8)?,
        vnc_port: r.get(9)?,
        rfb_port: r.get(10)?,
        connector_id: r.get(11)?,
        allowed_hosts: r.get(12)?,
        memory_mb: r.get(13)?,
        cpus: r.get(14)?,
        vnc_password_enc: r.get(15)?,
        last_started_at: r.get(16)?,
        last_active_at: r.get(17)?,
        last_error: r.get(18)?,
        created_at: r.get(19)?,
        updated_at: r.get(20)?,
    })
}

fn query_computer(conn: &Connection, owner_user_id: i64, id: &str) -> Result<Option<ComputerRow>> {
    Ok(conn
        .query_row(
            &format!(
                "SELECT {COMPUTER_COLUMNS} FROM computers
                 WHERE id = ?1 AND owner_user_id = ?2"
            ),
            params![id, owner_user_id],
            map_computer,
        )
        .optional()?)
}

fn map_mcp_connector(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpConnectorRow> {
    Ok(McpConnectorRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        name: r.get(2)?,
        endpoint: r.get(3)?,
        auth_mode: r.get(4)?,
        credential_enc: r.get(5)?,
        enabled: r.get::<_, i32>(6)? != 0,
        status: r.get(7)?,
        last_error: r.get(8)?,
        last_checked_at: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
        owner_kind: r.get(12)?,
        owner_ref: r.get(13)?,
    })
}

fn map_mcp_connector_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpConnectorSummary> {
    Ok(McpConnectorSummary {
        id: r.get(0)?,
        name: r.get(1)?,
        endpoint: r.get(2)?,
        enabled: r.get::<_, i32>(3)? != 0,
        status: r.get(4)?,
        auth_mode: r.get(5)?,
        owner_kind: r.get(6)?,
        tools_count: r.get(7)?,
        allowed_count: r.get(8)?,
        grant_count: r.get(9)?,
        last_checked_at: r.get(10)?,
        last_error: r.get(11)?,
    })
}

fn map_mcp_connector_tool(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpConnectorToolRow> {
    Ok(McpConnectorToolRow {
        connector_id: r.get(0)?,
        name: r.get(1)?,
        description: r.get(2)?,
        input_schema: r.get(3)?,
        read_only: r.get::<_, Option<i32>>(4)?.map(|value| value != 0),
        allowed: r.get::<_, i32>(5)? != 0,
        discovered_at: r.get(6)?,
    })
}

fn map_mcp_agent_tool(r: &rusqlite::Row<'_>) -> rusqlite::Result<McpAgentTool> {
    let schema: String = r.get(4)?;
    Ok(McpAgentTool {
        connector_id: r.get(0)?,
        connector_name: r.get(1)?,
        tool_name: r.get(2)?,
        description: r.get(3)?,
        input_schema: serde_json::from_str(&schema)
            .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::new())),
        read_only: r.get::<_, Option<i32>>(5)?.map(|value| value != 0),
    })
}

/// Shared gate for both Agent-facing MCP queries: connector belongs to the
/// user, is enabled and connected; tool is allowlisted; the Bot belongs to the
/// user and has a wildcard or per-tool grant. Read-only is
/// returned as data (not filtered): callers approve write/unknown calls.
///
/// `owner_kind='manual'` connectors are always eligible. A computer connector
/// is only eligible when its computer belongs to the current session (`?3`).
/// Without a session, only unbound manual computers are visible; session
/// computers require an exact session match.
const MCP_AGENT_TOOL_SQL: &str =
    "SELECT c.id, c.name, t.name, t.description, t.input_schema, t.read_only
    FROM mcp_connectors c
    JOIN mcp_connector_tools t ON t.connector_id = c.id
    JOIN bot_profiles b ON b.id = ?2 AND b.user_id = ?1
    WHERE c.user_id = ?1 AND c.enabled = 1 AND c.status = 'connected'
      AND t.allowed = 1
      AND EXISTS (
        SELECT 1 FROM bot_connector_grants g
        WHERE g.bot_id = b.id AND g.connector_id = c.id AND g.enabled = 1
          AND (g.tool_name = '*' OR g.tool_name = t.name)
      )
      AND (
        c.owner_kind = 'manual'
        OR EXISTS (
          SELECT 1 FROM computers cmp
          WHERE cmp.connector_id = c.id
            AND ((?3 IS NULL AND cmp.session_id IS NULL) OR cmp.session_id = ?3)
        )
      )";

/// `playbook_runs` 的列映射只有这一份。列顺序必须与所有 SELECT 的列清单一致
/// （`list_runs_filtered` 的两条、`get_run`）。
fn row_to_run(r: &rusqlite::Row<'_>) -> rusqlite::Result<RunRecord> {
    Ok(RunRecord {
        id: r.get(0)?,
        playbook_id: r.get(1)?,
        playbook_name: r.get(2)?,
        status: r.get(3)?,
        dry_run: r.get::<_, i32>(4)? != 0,
        trigger: r.get(5)?,
        started_at: r.get(6)?,
        finished_at: r.get(7)?,
        username: r.get(8)?,
        params: r.get(9)?,
        report: r.get(10)?,
        acked_at: r.get(11)?,
        bot_id: r.get(12)?,
    })
}

/// 当前 schema 版本。开发阶段只有一份基线，不保留迁移链。
///
/// 任何表结构变更直接改 `schema.sql` 并递增此常量；启动时版本不一致的旧库
/// 会被删除重建（见 `Db::open`），不做数据迁移。
pub const SCHEMA_VERSION: i32 = 1;

const SCHEMA_SQL: &str = include_str!("schema.sql");

/// 初始化空库。版本一致的库由 `Db::open` 的快路径直接跳过。
fn initialize(conn: &mut Connection) -> Result<()> {
    let version: i32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| friendly_busy(CoreError::Db(e)))?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    if version != 0 {
        return Err(CoreError::Invalid(format!(
            "数据库 schema v{version} 与当前 v{SCHEMA_VERSION} 不兼容；请删除数据目录后重启"
        )));
    }
    tx.execute_batch(SCHEMA_SQL)
        .map_err(|e| friendly_busy(CoreError::Db(e)))?;
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)
        .map_err(|e| friendly_busy(CoreError::Db(e)))?;
    tx.commit().map_err(|e| friendly_busy(CoreError::Db(e)))?;
    tracing::info!("数据库已初始化（schema v{SCHEMA_VERSION}）");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    fn db() -> Db {
        Db::open_memory().unwrap()
    }

    fn registry(id: &str, host: &str, created_at: i64) -> DockerRegistryRow {
        DockerRegistryRow {
            id: id.into(),
            host: host.into(),
            username: "deploy".into(),
            password_enc: hex::encode(b"ciphertext"),
            created_at,
            updated_at: created_at,
        }
    }

    fn column_names(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        stmt.query_map([], |r| r.get(1))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    fn count_of(names: &[String], name: &str) -> usize {
        names.iter().filter(|n| n.as_str() == name).count()
    }

    fn race_open(path: &Path, threads: usize) -> Vec<String> {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let path = path.to_path_buf();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    Db::open(&path).map(|_| ()).map_err(|e| e.to_string())
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| match handle.join() {
                Ok(Err(error)) => Some(error),
                _ => None,
            })
            .collect()
    }

    fn mcp_test_tools() -> Vec<(String, String, String, Option<bool>)> {
        vec![
            (
                "read_a".into(),
                "read".into(),
                r#"{"type":"object"}"#.into(),
                Some(true),
            ),
            (
                "write_b".into(),
                "write".into(),
                r#"{"type":"object"}"#.into(),
                Some(false),
            ),
            (
                "unknown_c".into(),
                "unknown".into(),
                r#"{"type":"object"}"#.into(),
                None,
            ),
        ]
    }

    #[test]
    fn creates_and_finds_user() {
        let db = db();
        let hash = auth::hash_password("pw12345678").unwrap();
        let id = db.create_user("admin", &hash, true).unwrap();
        let (u, h) = db.find_user("admin").unwrap().unwrap();
        assert_eq!(u.id, id);
        assert!(u.must_change_password);
        assert!(auth::verify_password("pw12345678", &h));
        assert!(db.find_user("nobody").unwrap().is_none());
    }

    #[test]
    fn session_lifecycle() {
        let db = db();
        let id = db
            .create_user("u", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let token = auth::generate_token();
        let th = auth::hash_token(&token);
        db.create_session(id, &th, 3600, Some("1.2.3.4"), Some("test"))
            .unwrap();

        let who = db
            .session_identity(&th, DEFAULT_SESSION_IDLE_SECS)
            .unwrap()
            .unwrap();
        assert_eq!(who.username, "u");

        db.delete_session(&th).unwrap();
        assert!(db.session_identity(&th, 0).unwrap().is_none());
    }

    #[test]
    fn expired_session_is_rejected() {
        let db = db();
        let id = db
            .create_user("u2", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let th = auth::hash_token("tok");
        db.create_session(id, &th, -1, None, None).unwrap();
        assert!(db.session_identity(&th, 0).unwrap().is_none());
    }

    // ---------- v26 / 面板多账号（ADR-070） ----------

    #[test]
    fn audit_roundtrip() {
        let db = db();
        db.audit(
            Some(1),
            Some("admin"),
            Some("127.0.0.1"),
            "login",
            Some("ok"),
        )
        .unwrap();
        db.audit(None, None, None, "failed_login", Some("admin"))
            .unwrap();
        let rows = db.recent_audit(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].action, "failed_login");
    }

    #[test]
    fn count_audit_since_matches_action_and_window() {
        let db = db();
        let now = now();
        // 三条 login_failed，两条在 since 之后、一条在之前；外加一条 login
        // 用来证明计数不会把成功登录算成失败。
        for (ts, action) in [
            (now - 100, "login_failed"),
            (now - 10, "login_failed"),
            (now - 5, "login_failed"),
            (now - 5, "login"),
        ] {
            db.c()
                .unwrap()
                .execute(
                    "INSERT INTO audit_log (ts, user_id, username, ip, action, detail)
                     VALUES (?1, NULL, 'admin', '1.2.3.4', ?2, NULL)",
                    params![ts, action],
                )
                .unwrap();
        }

        // 时间窗：since 之前的那条不算
        assert_eq!(db.count_audit_since("login_failed", now - 50).unwrap(), 2);
        assert_eq!(db.count_audit_since("login_failed", 0).unwrap(), 3);
        // 只按 action 精确匹配
        assert_eq!(db.count_audit_since("login", now - 50).unwrap(), 1);
        assert_eq!(db.count_audit_since("login_fail", 0).unwrap(), 0);
    }

    #[test]
    fn settings_upsert() {
        let db = db();
        db.set_setting("site_name", "面板").unwrap();
        db.set_setting("site_name", "我的面板").unwrap();
        assert_eq!(db.get_setting("site_name").unwrap().unwrap(), "我的面板");
        assert!(db.get_setting("nope").unwrap().is_none());
    }

    /// 批量写是一个事务：中途一条失败，前面写进去的也必须回滚。
    #[test]
    fn set_settings_batch_rolls_back_on_error() {
        let db = db();
        // 用一个只针对特定键的触发器制造「写到一半失败」。
        db.c()
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER boom BEFORE INSERT ON settings
                 WHEN NEW.key = 'bad' BEGIN SELECT RAISE(ABORT, 'boom'); END;",
            )
            .unwrap();

        let err = db.set_settings_batch(&[("ok", "1"), ("bad", "2")], &[]);
        assert!(err.is_err(), "触发器报错时批量写必须失败");
        assert!(
            db.get_setting("ok").unwrap().is_none(),
            "失败前写入的 ok 必须随事务回滚"
        );
    }

    #[test]
    fn settings_batch_upserts_and_deletes() {
        let db = db();
        db.set_setting("old", "1").unwrap();
        db.set_settings_batch(&[("new", "2")], &["old"]).unwrap();
        assert!(db.get_setting("old").unwrap().is_none());
        assert_eq!(db.get_setting("new").unwrap().as_deref(), Some("2"));
    }

    #[test]
    fn prune_audit_removes_only_expired() {
        let db = db();
        for (ts, action) in [(100, "old"), (200, "keep"), (300, "keep2")] {
            db.audit_at(ts, None, None, None, action, None).unwrap();
        }
        assert_eq!(db.prune_audit(200).unwrap(), 1);
        let rows = db.recent_audit(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.action != "old"));
    }

    fn run(id: &str, status: &str, started_at: i64) -> RunRecord {
        RunRecord {
            id: id.into(),
            playbook_id: "pb".into(),
            playbook_name: "测试剧本".into(),
            status: status.into(),
            dry_run: false,
            trigger: "manual".into(),
            started_at,
            finished_at: Some(started_at + 1),
            username: "admin".into(),
            params: "{}".into(),
            report: "[]".into(),
            acked_at: None,
            bot_id: None,
        }
    }

    #[test]
    fn prune_runs_skips_active_rows() {
        let db = db();
        db.insert_run(&run("old-ok", "ok", 100)).unwrap();
        db.insert_run(&run("old-failed", "failed", 100)).unwrap();
        db.insert_run(&run("old-running", "running", 100)).unwrap();
        db.insert_run(&run("old-queued", "queued", 100)).unwrap();
        db.insert_run(&run("new-ok", "ok", 300)).unwrap();

        assert_eq!(db.prune_runs(200).unwrap(), 2, "只该删掉两条已结束的旧记录");
        assert!(db.get_run("old-ok").unwrap().is_none());
        assert!(db.get_run("old-failed").unwrap().is_none());
        assert!(
            db.get_run("old-running").unwrap().is_some(),
            "活着的运行不能被删"
        );
        assert!(
            db.get_run("old-queued").unwrap().is_some(),
            "排队中的运行不能被删"
        );
        assert!(db.get_run("new-ok").unwrap().is_some());
    }

    #[test]
    fn purge_removes_only_expired() {
        let db = db();
        let id = db
            .create_user("u3", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        db.create_session(id, &auth::hash_token("old"), -10, None, None)
            .unwrap();
        db.create_session(id, &auth::hash_token("new"), 3600, None, None)
            .unwrap();
        assert_eq!(db.purge_expired_sessions().unwrap(), 1);
        assert!(
            db.session_identity(&auth::hash_token("new"), 0)
                .unwrap()
                .is_some()
        );
    }

    fn provider(id: &str, is_default: bool) -> ProviderRow {
        ProviderRow {
            id: id.into(),
            name: id.into(),
            protocol: "openai".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            model: "deepseek-chat".into(),
            api_key_enc: vec![1, 2, 3],
            temperature: 0.2,
            max_tokens: None,
            timeout_secs: 120,
            extra_body: "{}".into(),
            extra_headers: "[]".into(),
            proxy: None,
            supports_tools: None,
            is_default,
            created_at: 1,
        }
    }

    #[test]
    fn provider_crud_roundtrip() {
        let db = db();
        assert!(db.list_providers().unwrap().is_empty());
        db.upsert_provider(&provider("a", false)).unwrap();
        db.upsert_provider(&provider("b", false)).unwrap();

        let all = db.list_providers().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(
            db.get_provider("a").unwrap().unwrap().model,
            "deepseek-chat"
        );

        db.upsert_provider(&provider("a", false)).unwrap();
        assert_eq!(
            db.list_providers().unwrap().len(),
            2,
            "同 id 是更新不是新增"
        );

        assert!(db.delete_provider("a").unwrap());
        assert!(!db.delete_provider("a").unwrap());
        assert_eq!(db.list_providers().unwrap().len(), 1);
    }

    #[test]
    fn only_one_default_survives() {
        let db = db();
        db.upsert_provider(&provider("a", true)).unwrap();
        db.upsert_provider(&provider("b", false)).unwrap();
        assert!(db.get_provider("a").unwrap().unwrap().is_default);

        assert!(db.set_default_provider("b").unwrap());
        assert!(
            !db.get_provider("a").unwrap().unwrap().is_default,
            "旧默认必须被清掉"
        );
        assert!(db.get_provider("b").unwrap().unwrap().is_default);
        assert!(!db.set_default_provider("nope").unwrap());

        assert_eq!(db.default_provider().unwrap().unwrap().id, "b");
    }

    #[test]
    fn default_provider_falls_back_to_first() {
        let db = db();
        db.upsert_provider(&provider("first", false)).unwrap();
        db.upsert_provider(&provider("second", false)).unwrap();
        assert_eq!(db.default_provider().unwrap().unwrap().id, "first");
    }

    #[test]
    fn fresh_database_is_at_latest_version() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION, "新库要直接建到当前版本");
    }

    /// 初始化结束后，长期连接上的 busy timeout 必须是运行期值 5 秒，
    /// 而不是初始化用的 30 秒。`PRAGMA busy_timeout` 可读，直接查。
    #[test]
    fn open_leaves_runtime_busy_timeout_on_connection() {
        let db = db();
        let ms: i64 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "busy_timeout", |r| r.get(0))
            .unwrap();
        assert_eq!(
            ms,
            RUNTIME_BUSY_TIMEOUT.as_millis() as i64,
            "初始化结束后 busy timeout 必须回到运行期的 5 秒，实际 {ms} ms"
        );
    }

    /// 库已是最新时，`Db::open` 走无锁快路径：另一连接持着写事务时也必须
    /// 立即打开，不能去抢九次 IMMEDIATE 写锁（那样会等满 busy timeout）。
    #[test]
    fn opening_up_to_date_database_does_not_wait_for_write_lock() {
        let path = temp_db("fastpath");
        remove_db_files(&path);
        drop(Db::open(&path).unwrap());

        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();

        let t0 = std::time::Instant::now();
        let db = Db::open(&path).expect("库已是最新时，打开不该被写锁挡住");
        let elapsed = t0.elapsed();

        // 快路径打开后连接照常可用
        assert!(db.get_setting("nope").unwrap().is_none());

        drop(db);
        writer.execute_batch("ROLLBACK").unwrap();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "快路径在写锁下等了 {elapsed:?}，说明仍在抢初始化写锁"
        );
        remove_db_files(&path);
    }

    /// 已是 WAL 的库上再执行 `PRAGMA journal_mode = WAL` 是否拿锁。
    ///
    /// 这是 `set_wal_with_retry` 无需「先读模式再跳过」的依据：SQLite 在
    /// 已是 WAL 时把设置同模式的语句当作无锁的空操作。用另一连接持写锁、
    /// busy timeout 设为 0 来验证——若它需要写锁，这里会立刻 `SQLITE_BUSY`。
    #[test]
    fn setting_wal_on_existing_wal_database_needs_no_write_lock() {
        let path = temp_db("wal-noop");
        remove_db_files(&path);
        drop(Db::open(&path).unwrap());

        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("BEGIN IMMEDIATE").unwrap();
        let other = Connection::open(&path).unwrap();
        other
            .busy_timeout(std::time::Duration::from_millis(0))
            .unwrap();

        let mode: String = other
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal", "用例前提：库应当已是 WAL");

        let t0 = std::time::Instant::now();
        let res = other.pragma_update(None, "journal_mode", "WAL");
        let elapsed = t0.elapsed();

        writer.execute_batch("ROLLBACK").unwrap();
        assert!(
            res.is_ok(),
            "已是 WAL 时设置 WAL 不需要写锁，实际失败：{:?}（耗时 {elapsed:?}）",
            res.err()
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "已是 WAL 时设置 WAL 应当立即返回，实际耗时 {elapsed:?}"
        );
        drop(other);
        drop(writer);
        remove_db_files(&path);
    }

    /// 真正会出事的是**升级**路径：已有的 v2 库能不能补上 v3 的表。
    /// 上一版把 v3 挂在 v2 函数末尾，v2 早退就永远跑不到 v3——
    /// 云端库真的卡在 v2 过。这个用例专门盯这条。
    #[test]
    fn managed_upsert_is_idempotent() {
        let db = db();
        let row = |paths: &str| ManagedRow {
            id: "m1".into(),
            kind: "nginx".into(),
            key: "default".into(),
            paths: paths.into(),
            meta: "{}".into(),
            created_by: "admin".into(),
            created_at: 1,
        };
        db.upsert_managed(&row(r#"["/var/lib/zaobot/nginx"]"#))
            .unwrap();
        db.upsert_managed(&row(
            r#"["/var/lib/zaobot/nginx","/etc/nginx/conf.d/00-zaobot.conf"]"#,
        ))
        .unwrap();

        let all = db.list_managed().unwrap();
        assert_eq!(all.len(), 1, "同 kind 只能有一条，否则白名单会自相矛盾");
        assert_eq!(all[0].path_list().len(), 2);
        assert!(db.delete_managed("nginx").unwrap());
        assert!(db.list_managed().unwrap().is_empty());
    }

    #[test]
    fn draft_is_stored_with_given_timestamp() {
        let db = db();
        let mut d = DraftRecord {
            id: "dr1".into(),
            playbook_id: "backup_dir".into(),
            playbook_name: "备份".into(),
            title: "t".into(),
            reason: "r".into(),
            params: "{}".into(),
            dry_report: "[]".into(),
            status: "draft".into(),
            created_by: "agent".into(),
            created_at: 0,
            decided_at: None,
            decided_by: None,
            run_id: None,
            bot_id: None,
        };
        db.insert_draft(&d).unwrap();
        let back = db.get_draft("dr1").unwrap().unwrap();
        assert_eq!(back.created_at, 0, "created_at 没按传入值存");
        assert_eq!(back.status, "draft");

        // 0 是 1970 年，必然过期
        assert_eq!(db.expire_drafts().unwrap(), 1, "过期清理没生效");
        assert_eq!(db.get_draft("dr1").unwrap().unwrap().status, "expired");

        d.id = "dr2".into();
        d.created_at = super::now();
        db.insert_draft(&d).unwrap();
        assert_eq!(db.expire_drafts().unwrap(), 0, "新提案不该被清理");
    }

    fn run_record(id: &str, playbook_id: &str, started_at: i64) -> RunRecord {
        RunRecord {
            id: id.into(),
            playbook_id: playbook_id.into(),
            playbook_name: playbook_id.into(),
            status: "ok".into(),
            dry_run: false,
            trigger: "manual".into(),
            started_at,
            finished_at: Some(started_at + 1),
            username: "admin".into(),
            params: "{}".into(),
            report: "[]".into(),
            acked_at: None,
            bot_id: None,
        }
    }

    /// 这正是线上会踩的坑：冷门剧本的记录存在，但落在「最近 N 条」之外。
    #[test]
    fn filtered_runs_reach_past_the_unfiltered_limit() {
        let db = db();
        for (i, id) in ["hot1", "hot2", "hot3"].iter().enumerate() {
            db.insert_run(&run_record(id, "hot", 100 + i as i64))
                .unwrap();
        }
        for (i, id) in ["cold1", "cold2"].iter().enumerate() {
            db.insert_run(&run_record(id, "cold", 10 + i as i64))
                .unwrap();
        }

        let recent = db.list_runs(3).unwrap();
        assert_eq!(recent.len(), 3);
        assert!(
            recent.iter().all(|r| r.playbook_id == "hot"),
            "用例前提：最近 3 条里没有冷门剧本"
        );

        let cold = db.list_runs_filtered(3, Some("cold")).unwrap();
        let ids: Vec<&str> = cold.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["cold2", "cold1"],
            "筛选必须命中不在最近 3 条里的记录，而不是返回空"
        );
    }

    #[test]
    fn filtered_runs_none_matches_list_runs() {
        let db = db();
        for (i, pid) in ["a", "b", "a", "b", "a"].iter().enumerate() {
            db.insert_run(&run_record(&format!("r{i}"), pid, 100 + i as i64))
                .unwrap();
        }
        let plain: Vec<String> = db.list_runs(4).unwrap().into_iter().map(|r| r.id).collect();
        let none: Vec<String> = db
            .list_runs_filtered(4, None)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(none, plain, "None 必须与 list_runs 完全一致");
        assert_eq!(plain.len(), 4);
    }

    #[test]
    fn filtered_runs_unknown_playbook_is_empty() {
        let db = db();
        db.insert_run(&run_record("r1", "a", 1)).unwrap();
        assert!(
            db.list_runs_filtered(10, Some("nope")).unwrap().is_empty(),
            "不存在的剧本应当返回空，而不是把所有记录都给出去"
        );
    }

    #[test]
    fn filtered_runs_limit_applies_within_the_playbook() {
        let db = db();
        for i in 0..5 {
            db.insert_run(&run_record(&format!("a{i}"), "a", 100 + i))
                .unwrap();
            db.insert_run(&run_record(&format!("b{i}"), "b", 200 + i))
                .unwrap();
        }
        let got: Vec<String> = db
            .list_runs_filtered(2, Some("a"))
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(got, ["a4", "a3"], "limit 应作用在该剧本自己的记录上");
    }

    #[test]
    fn probe_result_is_persisted() {
        let db = db();
        db.upsert_provider(&provider("p", false)).unwrap();
        assert!(
            db.get_provider("p")
                .unwrap()
                .unwrap()
                .supports_tools
                .is_none()
        );
        db.set_provider_probe("p", true).unwrap();
        assert_eq!(
            db.get_provider("p").unwrap().unwrap().supports_tools,
            Some(true)
        );
    }

    fn metric(ts: i64, cpu: f32) -> MetricSample {
        MetricSample {
            ts,
            cpu,
            mem_used: 512,
            mem_total: 1024,
            swap_used: 0,
            swap_total: 0,
            load1: 1.0,
            load5: 2.0,
            load15: 3.0,
            disk_used: 50,
            disk_total: 100,
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        }
    }

    #[test]
    fn metric_roundtrip_in_range() {
        let db = db();
        for ts in [100, 101, 102] {
            db.insert_metric(&metric(ts, 10.0)).unwrap();
        }
        // since=0 也必须正常（不能因为窗口开到 1970 就 panic）
        let pts = db.metrics_since(0, 1).unwrap();
        assert_eq!(pts.len(), 3);
        assert_eq!(
            pts.iter().map(|p| p.ts).collect::<Vec<_>>(),
            vec![100, 101, 102]
        );
        assert!((pts[0].cpu - 10.0).abs() < 1e-6);
        assert!((pts[0].mem - 50.0).abs() < 1e-6, "512/1024 应当是 50%");
        assert!((pts[0].disk - 50.0).abs() < 1e-6);
        assert!((pts[0].load15 - 3.0).abs() < 1e-6);
    }

    /// 主键 + `INSERT OR REPLACE` 必须真的只留一行。
    /// 只看查询结果不够（聚合会把两行合成一行），所以直接数表里的行。
    #[test]
    fn metric_same_ts_keeps_one_row() {
        let db = db();
        db.insert_metric(&metric(500, 10.0)).unwrap();
        db.insert_metric(&metric(500, 90.0)).unwrap();

        let n: i64 = db
            .c()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM metrics", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "同一 ts 写两次留下了 {n} 行");

        let pts = db.metrics_since(0, 1).unwrap();
        assert_eq!(pts.len(), 1);
        assert!((pts[0].cpu - 90.0).abs() < 1e-6, "应当留下最后一次写入的值");
    }

    #[test]
    fn metric_downsample_bucket_count() {
        let db = db();
        for ts in 0..10 {
            db.insert_metric(&metric(ts, ts as f32)).unwrap();
        }
        let pts = db.metrics_since(0, 5).unwrap();
        assert_eq!(pts.len(), 2, "10 个每秒的点按 5 秒分桶应当只有 2 个");
        assert_eq!(pts[0].ts, 0);
        assert_eq!(pts[1].ts, 5, "桶的 ts 必须是 step 的整数倍");
    }

    #[test]
    fn metric_downsample_avg_and_max() {
        let db = db();
        // 一个桶里 5 个点：均值 30，峰值 50
        for (ts, cpu) in [
            (100, 10.0),
            (101, 20.0),
            (102, 30.0),
            (103, 40.0),
            (104, 50.0),
        ] {
            db.insert_metric(&metric(ts, cpu)).unwrap();
        }
        let pts = db.metrics_since(0, 60).unwrap();
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].ts, 60, "(100/60)*60 = 60");
        assert!((pts[0].cpu - 30.0).abs() < 1e-6, "均值算错：{}", pts[0].cpu);
        assert!(
            (pts[0].cpu_max - 50.0).abs() < 1e-6,
            "峰值算错：{}",
            pts[0].cpu_max
        );
    }

    #[test]
    fn metric_since_filters_older_points() {
        let db = db();
        for ts in [100, 200, 300] {
            db.insert_metric(&metric(ts, 1.0)).unwrap();
        }
        let pts = db.metrics_since(200, 1).unwrap();
        assert_eq!(pts.iter().map(|p| p.ts).collect::<Vec<_>>(), vec![200, 300]);
    }

    #[test]
    fn metric_empty_table_returns_empty() {
        let db = db();
        assert!(
            db.metrics_since(0, 60).unwrap().is_empty(),
            "空表应当返回空 Vec 而不是报错"
        );
    }

    #[test]
    fn metric_prune_removes_only_expired() {
        let db = db();
        for ts in [100, 200, 300] {
            db.insert_metric(&metric(ts, 1.0)).unwrap();
        }
        assert_eq!(
            db.prune_metrics(200).unwrap(),
            1,
            "只该删掉 ts < 200 的那一条"
        );
        assert_eq!(
            db.metrics_since(0, 1)
                .unwrap()
                .iter()
                .map(|p| p.ts)
                .collect::<Vec<_>>(),
            vec![200, 300],
            "未过期的点被误删了"
        );
        assert_eq!(db.prune_metrics(0).unwrap(), 0);
    }

    #[test]
    fn metric_zero_total_is_not_nan() {
        let db = db();
        let mut s = metric(1, 0.0);
        s.mem_used = 0;
        s.mem_total = 0;
        s.swap_total = 0;
        s.disk_total = 0;
        db.insert_metric(&s).unwrap();

        let p = &db.metrics_since(0, 1).unwrap()[0];
        for (name, v) in [
            ("mem", p.mem),
            ("mem_max", p.mem_max),
            ("swap", p.swap),
            ("disk", p.disk),
        ] {
            assert!(!v.is_nan(), "{name} 是 NaN");
            assert!(v.abs() < 1e-6, "{name} 在总量为 0 时应当是 0.0，实际 {v}");
        }
    }

    #[test]
    fn metric_rejects_non_positive_step() {
        let db = db();
        db.insert_metric(&metric(1, 1.0)).unwrap();
        assert!(
            matches!(db.metrics_since(0, 0), Err(CoreError::Invalid(_))),
            "step=0 没被拦住"
        );
        assert!(matches!(
            db.metrics_since(0, -5),
            Err(CoreError::Invalid(_))
        ));
    }

    // ---------- 网络与磁盘 IO（M19-01 / v14） ----------

    #[test]
    fn fresh_database_has_metric_io_columns() {
        let db = db();
        for col in ["net_rx", "net_tx", "disk_read", "disk_write"] {
            assert!(column_exists(&db, "metrics", col), "metrics 缺列 {col}");
        }
    }

    #[test]
    fn metric_roundtrip_io_fields() {
        let db = db();
        let mut s = metric(700, 10.0);
        s.net_rx = 1_048_576;
        s.net_tx = 524_288;
        s.disk_read = 4096;
        s.disk_write = 8_388_608;
        db.insert_metric(&s).unwrap();

        let p = &db.metrics_since(0, 60).unwrap()[0];
        assert_eq!(p.net_rx, 1_048_576);
        assert_eq!(p.net_tx, 524_288);
        assert_eq!(p.disk_read, 4096);
        assert_eq!(p.disk_write, 8_388_608);
    }

    /// 四列在桶聚合里是**平均值**，没有峰值列。
    #[test]
    fn metric_downsample_averages_io_fields() {
        let db = db();
        let mut a = metric(800, 1.0);
        a.net_rx = 1000;
        a.net_tx = 2000;
        a.disk_read = 3000;
        a.disk_write = 4000;
        let mut b = metric(801, 2.0);
        b.net_rx = 3000;
        b.net_tx = 4000;
        b.disk_read = 5000;
        b.disk_write = 6000;
        db.insert_metric(&a).unwrap();
        db.insert_metric(&b).unwrap();

        let pts = db.metrics_since(0, 60).unwrap();
        assert_eq!(pts.len(), 1);
        assert_eq!(pts[0].net_rx, 2000, "1000/3000 的平均应为 2000");
        assert_eq!(pts[0].net_tx, 3000);
        assert_eq!(pts[0].disk_read, 4000);
        assert_eq!(pts[0].disk_write, 5000);
    }

    // ---------- 数据库文件权限 ----------

    /// 文件型库的临时路径。不能用 `open_memory`：内存库没有文件，测不了权限。
    #[cfg(unix)]
    fn perm_db_path(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!(
            "zaobot-perm-{tag}-{}-{nanos}.db",
            std::process::id()
        ))
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// 主库、WAL、SHM 一起清掉：留着会让下一次同名测试读到旧库。
    /// 不挂 `cfg(unix)`：v7 / v8 等升级测试在两个平台上都会调用它。
    fn remove_db_files(path: &Path) {
        let _ = std::fs::remove_file(path);
        for suffix in ["-wal", "-shm"] {
            let mut p = path.as_os_str().to_owned();
            p.push(suffix);
            let _ = std::fs::remove_file(std::path::PathBuf::from(p));
        }
    }

    /// 新建的库必须直接是 0600。
    ///
    /// `temp_dir()` 下新建文件的默认权限受 umask 影响（常见 0644），所以这个
    /// 用例同时证明了「即使 umask 允许别人读，我们也收紧了」。
    #[cfg(unix)]
    #[test]
    fn new_database_file_is_owner_only() {
        let path = perm_db_path("new");
        remove_db_files(&path);

        let _db = Db::open(&path).unwrap();
        let mode = mode_of(&path);
        assert_eq!(
            mode, 0o600,
            "新建的数据库文件应当只有属主可读写，实际 {mode:o}"
        );

        drop(_db);
        remove_db_files(&path);
    }

    /// 升级场景：已有用户的库是 0644，重启后必须被收紧。
    ///
    /// 这条比「新建即 0600」更重要——新装用户本来就碰不到 0644，
    /// 真正带着 0644 库跑的是线上那台已经跑了一段时间的机器。
    #[cfg(unix)]
    #[test]
    fn existing_loose_database_is_tightened() {
        use std::os::unix::fs::PermissionsExt;
        let path = perm_db_path("loose");
        remove_db_files(&path);

        // 先造一个正常的库，再手工放松成 0644，模拟历史遗留的库文件
        {
            let db = Db::open(&path).unwrap();
            db.set_setting("k", "v").unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(mode_of(&path), 0o644, "用例前提没成立：没成功放松到 0644");

        // 重新 open 应当把权限收紧
        let db = Db::open(&path).unwrap();
        let mode = mode_of(&path);
        assert_eq!(
            mode, 0o600,
            "已存在的 0644 库重开后应当被收紧成 0600，实际 {mode:o}"
        );
        assert_eq!(
            db.get_setting("k").unwrap().unwrap(),
            "v",
            "收紧权限不该影响读数据"
        );

        drop(db);
        remove_db_files(&path);
    }

    // ---------------- 异步执行记录 ----------------

    fn temp_db(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("zaobot-{tag}-{}-{nanos}.db", std::process::id()))
    }

    /// 孤儿 running/queued 记录收尾为 interrupted/cancelled。
    #[test]
    fn recover_orphan_runs_marks_unknown_outcomes() {
        let db = db();
        let mut running = run("run1", "running", 100);
        running.finished_at = None;
        running.report = "这不是 JSON".into();
        db.insert_run(&running).unwrap();

        let mut queued = run("q1", "queued", 101);
        queued.finished_at = None;
        db.insert_run(&queued).unwrap();

        let ok = run("ok1", "ok", 102);
        db.insert_run(&ok).unwrap();

        assert_eq!(
            db.recover_orphan_runs().unwrap(),
            (1, 1),
            "queued 取消一条、running 中断一条"
        );

        let got = db.get_run("run1").unwrap().unwrap();
        assert_eq!(got.status, "interrupted");
        assert!(got.finished_at.is_some(), "收尾时要补上结束时间");
        let report: serde_json::Value = serde_json::from_str(&got.report).unwrap();
        let steps = report.as_array().unwrap();
        assert_eq!(steps.len(), 1, "坏 JSON 当空数组处理，再追加一条说明");
        assert_eq!(steps[0]["status"], "interrupted");
        assert!(
            steps[0]["text"].as_str().unwrap().contains("人工检查"),
            "{}",
            steps[0]
        );

        let got = db.get_run("q1").unwrap().unwrap();
        assert_eq!(got.status, "cancelled");
        let report: serde_json::Value = serde_json::from_str(&got.report).unwrap();
        assert_eq!(report[0]["status"], "cancelled");
        assert!(
            report[0]["text"].as_str().unwrap().contains("没有开始"),
            "{}",
            report[0]
        );

        let untouched = db.get_run("ok1").unwrap().unwrap();
        assert_eq!(untouched.status, "ok");
        assert_eq!(untouched.report, "[]");

        assert_eq!(
            db.recover_orphan_runs().unwrap(),
            (0, 0),
            "没有悬空记录时不该再改任何东西"
        );
    }

    #[test]
    fn update_run_report_keeps_status_and_finished_at() {
        let db = db();
        db.insert_run(&run("r", "running", 100)).unwrap();
        let before = db.get_run("r").unwrap().unwrap();

        db.update_run_report("r", r#"[{"id":"one","status":"ok"}]"#)
            .unwrap();
        let after = db.get_run("r").unwrap().unwrap();

        assert_eq!(after.report, r#"[{"id":"one","status":"ok"}]"#);
        assert_eq!(after.status, before.status);
        assert_eq!(after.finished_at, before.finished_at);
    }

    #[test]
    fn ack_only_applies_to_unfinished_business_states() {
        let db = db();
        db.insert_run(&run("ok", "ok", 100)).unwrap();
        db.insert_run(&run("failed", "failed", 101)).unwrap();
        db.insert_run(&run("interrupted", "interrupted", 102))
            .unwrap();
        db.insert_run(&run("cancelled", "cancelled", 103)).unwrap();

        assert!(!db.ack_run("ok").unwrap(), "成功的记录不需要确认");
        assert!(!db.ack_run("nope").unwrap());
        assert!(db.ack_run("failed").unwrap());
        assert!(db.ack_run("interrupted").unwrap());
        assert!(db.ack_run("cancelled").unwrap());
        assert!(
            !db.ack_run("failed").unwrap(),
            "已经确认过的再点一次不算改到"
        );
    }

    #[test]
    fn attention_lists_only_unacked_recent_failures_that_need_a_human() {
        let db = db();
        let now = now();

        let mut manual_failed = run("manual-failed", "failed", now - 10);
        manual_failed.trigger = "manual".into();
        db.insert_run(&manual_failed).unwrap();

        let mut sched_failed = run("sched-failed", "failed", now - 20);
        sched_failed.trigger = "scheduler".into();
        db.insert_run(&sched_failed).unwrap();

        db.insert_run(&run("interrupted", "interrupted", now - 30))
            .unwrap();

        let mut acked = run("acked", "interrupted", now - 40);
        acked.acked_at = Some(now);
        db.insert_run(&acked).unwrap();

        db.insert_run(&run("old-interrupted", "interrupted", now - 8 * 24 * 3600))
            .unwrap();

        let mut old_sched = run("old-sched", "failed", now - 8 * 24 * 3600);
        old_sched.trigger = "scheduler".into();
        db.insert_run(&old_sched).unwrap();

        let ids: Vec<String> = db
            .list_runs_needing_attention(50)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(
            ids,
            vec!["sched-failed".to_string(), "interrupted".to_string()],
            "手动失败、已确认、8 天前的都不该出现"
        );
    }

    // ---------------- Agent 会话 ----------------

    /// 空库直接包含 Agent 会话与消息表。
    #[test]
    fn fresh_database_has_agent_tables() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        assert!(db.list_agent_sessions(1, 10).unwrap().is_empty());
        assert!(db.list_agent_messages("s_none").unwrap().is_empty());
    }

    /// Agent 会话与消息持久化。
    #[test]
    fn reopening_database_does_not_recreate_or_clear_agent_tables() {
        let path = temp_db("v8-reopen");
        let _ = std::fs::remove_file(&path);
        let session_id = {
            let db = Db::open(&path).unwrap();
            let s = db.create_agent_session(1, "第一次打开", None).unwrap();
            db.append_agent_message(&s.id, "user", "保留我").unwrap();
            drop(db);
            s.id
        };

        {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.list_agent_sessions(1, 10).unwrap().len(), 1);
            assert_eq!(db.list_agent_messages(&session_id).unwrap().len(), 1);
        }
        {
            let db = Db::open(&path).unwrap();
            assert_eq!(db.list_agent_sessions(1, 10).unwrap().len(), 1);
        }

        remove_db_files(&path);
    }

    fn session(db: &Db, user: i64, title: &str) -> AgentSessionRow {
        db.create_agent_session(user, title, Some("p_x")).unwrap()
    }

    #[test]
    fn session_title_truncates_by_chars_and_flattens_newlines() {
        let db = db();
        let long = format!("第一行\n第二行\r\n{}", "字".repeat(80));
        let s = session(&db, 1, &long);
        assert!(!s.title.contains('\n'), "标题里不能有换行：{}", s.title);
        assert!(!s.title.contains('\r'));
        assert_eq!(s.title.chars().count(), 60, "按字符截到 60");
        assert!(s.title.starts_with("第一行 第二行  字"), "{}", s.title);

        // 中文按字符而不是字节：60 个汉字应当完整保留。
        let s2 = session(&db, 1, &"汉".repeat(60));
        assert_eq!(s2.title.chars().count(), 60);
        assert_eq!(s2.title, "汉".repeat(60));
    }

    #[test]
    fn append_assigns_seq_from_one_and_bumps_updated_at() {
        let db = db();
        let s = session(&db, 1, "seq");
        // 把 updated_at 拨到过去，追加后必须变大；不依赖真实时钟走一秒。
        db.c()
            .unwrap()
            .execute(
                "UPDATE agent_sessions SET updated_at = 1 WHERE id = ?1",
                params![s.id],
            )
            .unwrap();

        assert_eq!(db.append_agent_message(&s.id, "user", "问题").unwrap(), 1);
        assert_eq!(
            db.append_agent_message(&s.id, "assistant", "回答").unwrap(),
            2
        );
        assert_eq!(db.append_agent_message(&s.id, "user", "追问").unwrap(), 3);

        let rows = db.list_agent_messages(&s.id).unwrap();
        assert_eq!(
            rows.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(rows[0].role, "user");
        assert_eq!(rows[1].role, "assistant");
        let after = db.get_agent_session(&s.id).unwrap().unwrap();
        assert!(after.updated_at > 1, "追加消息必须更新 updated_at");
        assert_eq!(after.message_count, 3);
    }

    #[test]
    fn append_rejects_roles_outside_user_and_assistant() {
        let db = db();
        let s = session(&db, 1, "role");
        assert!(db.append_agent_message(&s.id, "tool", "{}").is_err());
        assert!(db.append_agent_message(&s.id, "system", "x").is_err());
        assert!(db.list_agent_messages(&s.id).unwrap().is_empty());
    }

    #[test]
    fn deleting_session_cascades_messages() {
        let db = db();
        let s = session(&db, 1, "级联");
        db.append_agent_message(&s.id, "user", "一").unwrap();
        db.append_agent_message(&s.id, "assistant", "二").unwrap();

        assert!(db.delete_agent_session(&s.id).unwrap());
        assert!(db.get_agent_session(&s.id).unwrap().is_none());
        assert!(
            db.list_agent_messages(&s.id).unwrap().is_empty(),
            "外键级联必须删掉消息"
        );
        assert!(!db.delete_agent_session(&s.id).unwrap());
    }

    #[test]
    fn prune_agent_sessions_uses_updated_at_and_returns_count() {
        let db = db();
        let old = session(&db, 1, "旧会话");
        let fresh = session(&db, 1, "新会话");
        // 直接用 SQL 把 updated_at 拨到过去，避免测试依赖 sleep 一小时。
        db.c()
            .unwrap()
            .execute(
                "UPDATE agent_sessions SET updated_at = 100 WHERE id = ?1",
                params![old.id],
            )
            .unwrap();
        db.c()
            .unwrap()
            .execute(
                "UPDATE agent_sessions SET updated_at = 300 WHERE id = ?1",
                params![fresh.id],
            )
            .unwrap();

        assert_eq!(db.prune_agent_sessions(200).unwrap(), 1);
        assert!(db.get_agent_session(&old.id).unwrap().is_none());
        assert!(db.get_agent_session(&fresh.id).unwrap().is_some());
        assert_eq!(db.prune_agent_sessions(400).unwrap(), 1);
        assert!(db.get_agent_session(&fresh.id).unwrap().is_none());
    }

    #[test]
    fn list_sessions_is_per_user_and_newest_first() {
        let db = db();
        let a = session(&db, 1, "甲的旧会话");
        let b = session(&db, 2, "乙的会话");
        let c = session(&db, 1, "甲的新会话");
        db.c()
            .unwrap()
            .execute(
                "UPDATE agent_sessions SET updated_at = 100 WHERE id = ?1",
                params![a.id],
            )
            .unwrap();
        db.c()
            .unwrap()
            .execute(
                "UPDATE agent_sessions SET updated_at = 200 WHERE id = ?1",
                params![c.id],
            )
            .unwrap();

        let list = db.list_agent_sessions(1, 10).unwrap();
        assert_eq!(
            list.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            vec![c.id.as_str(), a.id.as_str()],
            "只返回本人、按 updated_at 降序"
        );
        assert_eq!(db.list_agent_sessions(2, 10).unwrap()[0].id, b.id);
        assert_eq!(db.list_agent_sessions(1, 1).unwrap().len(), 1);
    }

    // ---------------- TOTP 与会话最后活动 ----------------

    fn column_exists(db: &Db, table: &str, column: &str) -> bool {
        let conn = db.c().unwrap();
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let mut rows = stmt.query([]).unwrap();
        while let Some(row) = rows.next().unwrap() {
            let name: String = row.get(1).unwrap();
            if name == column {
                return true;
            }
        }
        false
    }

    #[test]
    fn fresh_database_has_totp_and_last_seen_columns() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        for col in ["totp_secret_enc", "totp_enabled", "totp_recovery_hashes"] {
            assert!(column_exists(&db, "users", col), "users 缺列 {col}");
        }
        assert!(column_exists(&db, "sessions", "last_seen_at"));
    }

    /// 空库包含 docker_image_notes 表。
    #[test]
    fn fresh_database_has_docker_image_notes_table() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        for col in ["image_id", "note", "keep", "updated_at"] {
            assert!(column_exists(&db, "docker_image_notes", col), "缺列 {col}");
        }
        assert!(db.list_image_notes().unwrap().is_empty());
    }

    // ---------- 应用实例（B-05） ----------

    fn app_instance(id: &str) -> AppInstanceRow {
        AppInstanceRow {
            id: id.to_string(),
            app_key: "redis".to_string(),
            app_version: "8.12".to_string(),
            dir: format!("/var/lib/zaobot/apps/{id}"),
            ports_json: "[6379]".to_string(),
            created_at: 1_700_000_000,
            status: "running".to_string(),
        }
    }

    #[test]
    fn fresh_database_has_app_instances_table() {
        let db = db();
        for col in [
            "id",
            "app_key",
            "app_version",
            "dir",
            "ports_json",
            "created_at",
            "status",
        ] {
            assert!(column_exists(&db, "app_instances", col), "缺列 {col}");
        }
        assert!(db.list_app_instances().unwrap().is_empty());
    }

    #[test]
    fn app_instance_upsert_keeps_one_row_per_id() {
        let db = db();
        db.upsert_app_instance(&app_instance("redis")).unwrap();
        let mut updated = app_instance("redis");
        updated.app_version = "7.6".to_string();
        updated.ports_json = "[6380]".to_string();
        updated.status = "stopped".to_string();
        db.upsert_app_instance(&updated).unwrap();

        let rows = db.list_app_instances().unwrap();
        assert_eq!(rows.len(), 1, "同一个实例不能出现两行");
        assert_eq!(rows[0].app_version, "7.6");
        assert_eq!(rows[0].ports_json, "[6380]");
        assert_eq!(rows[0].status, "stopped");
        assert_eq!(rows[0].created_at, 1_700_000_000, "更新不重置创建时间");
    }

    #[test]
    fn app_instance_status_delete_and_get() {
        let db = db();
        assert!(db.get_app_instance("redis").unwrap().is_none());
        db.upsert_app_instance(&app_instance("redis")).unwrap();
        assert!(db.set_app_instance_status("redis", "stopped").unwrap());
        assert_eq!(
            db.get_app_instance("redis").unwrap().unwrap().status,
            "stopped"
        );
        assert!(!db.set_app_instance_status("missing", "stopped").unwrap());
        assert!(db.delete_app_instance("redis").unwrap());
        assert!(!db.delete_app_instance("redis").unwrap());
        assert!(db.list_app_instances().unwrap().is_empty());
    }

    #[test]
    fn image_note_roundtrip_and_update() {
        let db = db();
        let id = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        db.upsert_image_note(id, "生产用的 nginx", true).unwrap();
        let got = db.get_image_note(id).unwrap().unwrap();
        assert_eq!(got.note, "生产用的 nginx");
        assert!(got.keep);
        assert!(got.updated_at > 0);

        db.upsert_image_note(id, "", false).unwrap();
        assert!(
            db.get_image_note(id).unwrap().is_none(),
            "空备注 + keep=false 应当删行"
        );
    }

    #[test]
    fn image_note_keep_alone_keeps_the_row() {
        let db = db();
        db.upsert_image_note("sha256:aaa", "", true).unwrap();
        let got = db.get_image_note("sha256:aaa").unwrap().unwrap();
        assert_eq!(got.note, "");
        assert!(got.keep);
    }

    #[test]
    fn image_note_is_replaced_not_duplicated() {
        let db = db();
        db.upsert_image_note("sha256:bbb", "first", false).unwrap();
        db.upsert_image_note("sha256:bbb", "second", true).unwrap();
        let rows = db.list_image_notes().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].note, "second");
        assert!(rows[0].keep);
    }

    #[test]
    fn list_image_notes_returns_all_rows() {
        let db = db();
        db.upsert_image_note("sha256:ccc", "c", false).unwrap();
        db.upsert_image_note("sha256:aaa", "a", true).unwrap();
        db.upsert_image_note("sha256:bbb", "b", false).unwrap();
        let ids: Vec<String> = db
            .list_image_notes()
            .unwrap()
            .into_iter()
            .map(|n| n.image_id)
            .collect();
        assert_eq!(ids, vec!["sha256:aaa", "sha256:bbb", "sha256:ccc"]);
    }

    #[test]
    fn delete_image_note_reports_whether_a_row_existed() {
        let db = db();
        assert!(!db.delete_image_note("sha256:nope").unwrap());
        db.upsert_image_note("sha256:ddd", "x", true).unwrap();
        assert!(db.delete_image_note("sha256:ddd").unwrap());
        assert!(db.get_image_note("sha256:ddd").unwrap().is_none());
    }

    // ---------------- 网络与数据卷备注 ----------------

    #[test]
    fn fresh_database_has_docker_notes_table() {
        let db = db();
        for col in ["kind", "object_id", "note", "updated_at"] {
            assert!(column_exists(&db, "docker_notes", col), "缺列 {col}");
        }
        assert!(db.list_docker_notes("network").unwrap().is_empty());
        assert!(db.list_docker_notes("volume").unwrap().is_empty());
    }

    #[test]
    fn docker_note_upsert_list_update_and_delete() {
        let db = db();
        db.upsert_docker_note("network", "frontend", "电商前端")
            .unwrap();
        db.upsert_docker_note("network", "backend", "内部服务")
            .unwrap();
        db.upsert_docker_note("volume", "data", "主数据").unwrap();
        // 同名对象在两个 kind 下互不影响。
        db.upsert_docker_note("volume", "frontend", "卷命名空间")
            .unwrap();

        let networks: Vec<String> = db
            .list_docker_notes("network")
            .unwrap()
            .into_iter()
            .map(|n| n.object_id)
            .collect();
        assert_eq!(networks, vec!["backend", "frontend"]);
        let volumes: Vec<String> = db
            .list_docker_notes("volume")
            .unwrap()
            .into_iter()
            .map(|n| n.object_id)
            .collect();
        assert_eq!(volumes, vec!["data", "frontend"]);

        let got = db.get_docker_note("volume", "data").unwrap().unwrap();
        assert_eq!(got.kind, "volume");
        assert_eq!(got.note, "主数据");
        assert!(got.updated_at > 0);

        // 冲突键更新而不是插入第二行。
        db.upsert_docker_note("volume", "data", "主数据（改名）")
            .unwrap();
        assert_eq!(db.list_docker_notes("volume").unwrap().len(), 2);
        assert_eq!(
            db.get_docker_note("volume", "data").unwrap().unwrap().note,
            "主数据（改名）"
        );

        assert!(db.delete_docker_note("volume", "data").unwrap());
        assert!(db.get_docker_note("volume", "data").unwrap().is_none());
        assert!(!db.delete_docker_note("volume", "data").unwrap());
    }

    #[test]
    fn docker_note_empty_text_deletes_the_row() {
        let db = db();
        db.upsert_docker_note("network", "frontend", "x").unwrap();
        db.upsert_docker_note("network", "frontend", "").unwrap();
        assert!(
            db.get_docker_note("network", "frontend").unwrap().is_none(),
            "空备注应当删行"
        );
    }

    #[test]
    fn docker_note_rejects_unknown_kind() {
        let db = db();
        assert!(db.upsert_docker_note("image", "nginx", "x").is_err());
        assert!(db.list_docker_notes("image").is_err());
        assert!(db.get_docker_note("image", "nginx").is_err());
        assert!(db.delete_docker_note("image", "nginx").is_err());
        assert!(db.list_docker_notes("network").unwrap().is_empty());
    }

    /// Docker Registry CRUD。
    #[test]
    fn docker_registry_crud_roundtrip() {
        let db = db();
        assert!(db.list_docker_registries().unwrap().is_empty());

        db.upsert_docker_registry(&registry("dr_a", "ghcr.io", 100))
            .unwrap();
        db.upsert_docker_registry(&registry("dr_b", "registry.example.com:5000", 200))
            .unwrap();

        let all = db.list_docker_registries().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].host, "ghcr.io", "按 host 排序");
        assert_eq!(all[1].host, "registry.example.com:5000");

        assert_eq!(
            db.get_docker_registry("dr_b").unwrap().unwrap().username,
            "deploy"
        );
        assert!(
            db.get_docker_registry("missing").unwrap().is_none(),
            "不存在的 id 返回 None"
        );

        // 同一个 host 再登录：覆盖 username/password_enc/updated_at，
        // 保留已有 id 与 created_at（host 唯一）。
        let mut again = registry("dr_new", "ghcr.io", 999);
        again.username = "ci".into();
        again.password_enc = hex::encode(b"new-ciphertext");
        again.updated_at = 300;
        db.upsert_docker_registry(&again).unwrap();

        let rows = db.list_docker_registries().unwrap();
        assert_eq!(rows.len(), 2, "upsert 按 host，不新增行");
        let ghcr = rows.iter().find(|r| r.host == "ghcr.io").unwrap();
        assert_eq!(ghcr.id, "dr_a", "已有 id 不能变");
        assert_eq!(ghcr.created_at, 100, "created_at 只在插入时生效");
        assert_eq!(ghcr.username, "ci");
        assert_eq!(ghcr.password_enc, hex::encode(b"new-ciphertext"));
        assert_eq!(ghcr.updated_at, 300);

        assert!(db.delete_docker_registry("dr_a").unwrap());
        assert!(
            !db.delete_docker_registry("dr_a").unwrap(),
            "重复删除返回 false"
        );
        assert!(db.get_docker_registry("dr_a").unwrap().is_none());
        assert_eq!(db.list_docker_registries().unwrap().len(), 1);
    }

    // ---------- 证书库（M16-03） ----------

    fn certificate(id: &str, created_at: i64) -> CertificateRow {
        CertificateRow {
            id: id.into(),
            name: format!("证书 {id}"),
            domain: "example.com".into(),
            source: "upload".into(),
            cert_path: format!("/var/lib/zaobot/certs/{id}/fullchain.pem"),
            key_path: format!("/var/lib/zaobot/certs/{id}/privkey.pem"),
            not_after: 1_800_000_000,
            fingerprint: "AA:BB".into(),
            created_at,
        }
    }

    #[test]
    fn fresh_database_has_certificates_table() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        for col in [
            "id",
            "name",
            "domain",
            "source",
            "cert_path",
            "key_path",
            "not_after",
            "fingerprint",
            "created_at",
        ] {
            assert!(column_exists(&db, "certificates", col), "缺列 {col}");
        }
        assert!(db.list_certificates().unwrap().is_empty());
    }

    #[test]
    fn certificate_crud_roundtrip() {
        let db = db();
        db.insert_certificate(&certificate("c_b", 20)).unwrap();
        db.insert_certificate(&certificate("c_a", 10)).unwrap();

        let rows = db.list_certificates().unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["c_a", "c_b"],
            "按 created_at 升序"
        );
        assert_eq!(
            db.get_certificate("c_a").unwrap().unwrap(),
            certificate("c_a", 10)
        );
        assert_eq!(
            db.get_certificate("c_a").unwrap().unwrap().domain,
            "example.com"
        );
        assert!(db.get_certificate("nope").unwrap().is_none());

        assert!(db.delete_certificate("c_a").unwrap());
        assert!(!db.delete_certificate("c_a").unwrap());
        assert_eq!(db.list_certificates().unwrap().len(), 1);
    }

    #[test]
    fn certificate_update_meta_changes_only_expiry_and_fingerprint() {
        let db = db();
        db.insert_certificate(&certificate("c_meta", 1)).unwrap();
        assert!(
            db.update_certificate_meta("c_meta", 1_900_000_000, "CC:DD")
                .unwrap()
        );
        let row = db.get_certificate("c_meta").unwrap().unwrap();
        assert_eq!(row.not_after, 1_900_000_000);
        assert_eq!(row.fingerprint, "CC:DD");
        assert_eq!(row.cert_path, "/var/lib/zaobot/certs/c_meta/fullchain.pem");
        assert_eq!(row.name, "证书 c_meta");

        assert!(!db.update_certificate_meta("missing", 1, "X").unwrap());
    }

    // ---------- 数据库连接（M17-01） ----------

    fn db_connection(id: &str, created_at: i64) -> DbConnectionRow {
        DbConnectionRow {
            id: id.into(),
            engine: "mysql".into(),
            name: format!("连接 {id}"),
            socket: None,
            host: "127.0.0.1".into(),
            port: 3306,
            username: "root".into(),
            password_enc: Some("00112233445566778899aabbccddeeff".into()),
            created_at,
            origin: "manual".into(),
            app_instance: None,
        }
    }

    #[test]
    fn fresh_database_has_db_connections_table() {
        let db = db();
        for col in [
            "id",
            "engine",
            "name",
            "socket",
            "host",
            "port",
            "username",
            "password_enc",
            "created_at",
            "origin",
            "app_instance",
        ] {
            assert!(column_exists(&db, "db_connections", col), "缺列 {col}");
        }
        assert!(db.list_db_connections().unwrap().is_empty());
    }

    #[test]
    fn db_connection_crud_roundtrip() {
        let db = db();
        db.upsert_db_connection(&db_connection("d_b", 20)).unwrap();
        db.upsert_db_connection(&db_connection("d_a", 10)).unwrap();

        let rows = db.list_db_connections().unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["d_a", "d_b"],
            "按 created_at 升序"
        );
        assert_eq!(
            db.get_db_connection("d_a").unwrap().unwrap(),
            db_connection("d_a", 10)
        );
        assert!(db.get_db_connection("nope").unwrap().is_none());

        assert!(db.delete_db_connection("d_a").unwrap());
        assert!(!db.delete_db_connection("d_a").unwrap());
        assert_eq!(db.list_db_connections().unwrap().len(), 1);
    }

    #[test]
    fn db_connection_upsert_updates_fields_but_keeps_created_at() {
        let db = db();
        db.upsert_db_connection(&db_connection("d_x", 100)).unwrap();

        let mut changed = db_connection("d_x", 999);
        changed.name = "改过的名字".into();
        changed.socket = Some("/run/mysqld/mysqld.sock".into());
        changed.port = 3307;
        changed.password_enc = None;
        db.upsert_db_connection(&changed).unwrap();

        let row = db.get_db_connection("d_x").unwrap().unwrap();
        assert_eq!(row.name, "改过的名字");
        assert_eq!(row.socket.as_deref(), Some("/run/mysqld/mysqld.sock"));
        assert_eq!(row.port, 3307);
        assert_eq!(row.password_enc, None, "None 表示免密");
        assert_eq!(row.created_at, 100, "upsert 不能改写 created_at");
        assert_eq!(db.list_db_connections().unwrap().len(), 1, "不能出现第二行");
    }

    #[test]
    fn db_connection_roundtrips_origin_and_app_instance() {
        let db = db();
        let mut manual = db_connection("d_manual", 10);
        manual.origin = "manual".into();
        manual.app_instance = None;
        db.upsert_db_connection(&manual).unwrap();

        let mut managed = db_connection("app_pg", 20);
        managed.origin = "docker".into();
        managed.app_instance = Some("pg".into());
        db.upsert_db_connection(&managed).unwrap();

        let list = db.list_db_connections().unwrap();
        assert_eq!(list[0].origin, "manual");
        assert_eq!(list[0].app_instance, None);
        assert_eq!(list[1].origin, "docker");
        assert_eq!(list[1].app_instance.as_deref(), Some("pg"));

        // 更新受管行时 origin/app_instance 也必须同步刷新。
        managed.name = "PostgreSQL · pg".into();
        managed.port = 5433;
        db.upsert_db_connection(&managed).unwrap();
        let row = db.get_db_connection("app_pg").unwrap().unwrap();
        assert_eq!(row.name, "PostgreSQL · pg");
        assert_eq!(row.port, 5433);
        assert_eq!(row.origin, "docker");
        assert_eq!(row.app_instance.as_deref(), Some("pg"));
        assert_eq!(row.created_at, 20, "更新不改 created_at");

        drop(db);
    }

    fn db_binding(id: &str, source: &str, user: &str, created_at: i64) -> DbBindingRow {
        DbBindingRow {
            id: id.into(),
            source_id: source.into(),
            engine: "postgres".into(),
            database: "app".into(),
            username: user.into(),
            target_kind: "site".into(),
            target_id: "example.com".into(),
            note: Some("夹具".into()),
            created_at,
            updated_at: created_at,
        }
    }

    #[test]
    fn fresh_database_has_db_bindings_table() {
        let db = db();
        for col in [
            "id",
            "source_id",
            "engine",
            "database",
            "username",
            "target_kind",
            "target_id",
            "note",
            "created_at",
            "updated_at",
        ] {
            assert!(column_exists(&db, "db_bindings", col), "缺列 {col}");
        }
        assert!(db.list_db_bindings().unwrap().is_empty());
    }

    #[test]
    fn db_binding_crud_and_lookup_by_source_and_target() {
        let db = db();
        db.insert_db_binding(&db_binding("b1", "app:pg", "appuser", 10))
            .unwrap();
        let mut b2 = db_binding("b2", "app:pg", "reader", 20);
        b2.target_kind = "app".into();
        b2.target_id = "shop".into();
        db.insert_db_binding(&b2).unwrap();
        db.insert_db_binding(&db_binding("b3", "conn:d_remote", "appuser", 30))
            .unwrap();

        assert_eq!(
            db.get_db_binding("b1").unwrap().unwrap().username,
            "appuser"
        );
        assert!(db.get_db_binding("nope").unwrap().is_none());
        assert_eq!(db.list_db_bindings().unwrap().len(), 3);
        assert_eq!(
            db.list_db_bindings_by_source("app:pg")
                .unwrap()
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b1", "b2"]
        );
        assert_eq!(
            db.list_db_bindings_by_target("app", "shop").unwrap()[0].id,
            "b2"
        );
        assert_eq!(
            db.count_db_bindings_for_source_user("app:pg", "appuser")
                .unwrap(),
            1
        );
        assert_eq!(
            db.count_db_bindings_for_source_user("app:pg", "nobody")
                .unwrap(),
            0
        );

        let mut changed = db.get_db_binding("b1").unwrap().unwrap();
        changed.note = Some("改过".into());
        changed.updated_at = 99;
        assert!(db.update_db_binding(&changed).unwrap());
        let row = db.get_db_binding("b1").unwrap().unwrap();
        assert_eq!(row.note.as_deref(), Some("改过"));
        assert_eq!(row.updated_at, 99);
        assert_eq!(row.created_at, 10, "更新不改 created_at");

        let mut missing = db_binding("gone", "app:pg", "x", 1);
        missing.note = None;
        assert!(!db.update_db_binding(&missing).unwrap());

        assert!(db.delete_db_binding("b1").unwrap());
        assert!(!db.delete_db_binding("b1").unwrap());
        assert_eq!(db.list_db_bindings().unwrap().len(), 2);
    }

    #[test]
    fn db_binding_filters_and_counts_used_by_c41_02() {
        let db = db();
        let mut b1 = db_binding("b1", "app:pg", "appuser", 10);
        b1.database = "shop".into();
        b1.target_kind = "site".into();
        b1.target_id = "example.com".into();
        let mut b2 = db_binding("b2", "app:pg", "reader", 20);
        b2.database = "shop".into();
        b2.target_kind = "app".into();
        b2.target_id = "shop".into();
        let mut b3 = db_binding("b3", "conn:d_remote", "appuser", 30);
        b3.database = "analytics".into();
        b3.target_kind = "manual".into();
        b3.target_id = "临时".into();
        db.insert_db_binding(&b1).unwrap();
        db.insert_db_binding(&b2).unwrap();
        db.insert_db_binding(&b3).unwrap();

        // 筛选：来源 / 目标种类 / 目标 id 可任意组合，顺序按 created_at, id。
        assert_eq!(
            db.list_db_bindings_filtered(Some("app:pg"), None, None)
                .unwrap()
                .iter()
                .map(|b| b.id.as_str())
                .collect::<Vec<_>>(),
            vec!["b1", "b2"]
        );
        assert_eq!(
            db.list_db_bindings_filtered(None, Some("site"), None)
                .unwrap()[0]
                .id,
            "b1"
        );
        assert_eq!(
            db.list_db_bindings_filtered(Some("app:pg"), Some("app"), Some("shop"))
                .unwrap()[0]
                .id,
            "b2"
        );
        assert!(
            db.list_db_bindings_filtered(None, None, Some("nobody"))
                .unwrap()
                .is_empty()
        );

        // 守卫用的计数：来源 / 来源+库 / 来源+用户 / 来源+库+用户。
        assert_eq!(db.count_db_bindings_for_source("app:pg").unwrap(), 2);
        assert_eq!(db.count_db_bindings_for_source("app:gone").unwrap(), 0);
        assert_eq!(
            db.count_db_bindings_for_source_database("app:pg", "shop")
                .unwrap(),
            2
        );
        assert_eq!(
            db.count_db_bindings_for_source_database("app:pg", "analytics")
                .unwrap(),
            0
        );
        assert_eq!(
            db.count_db_bindings_for_user("app:pg", "shop", "appuser")
                .unwrap(),
            1
        );
        assert_eq!(
            db.count_db_bindings_for_user("app:pg", "shop", "nobody")
                .unwrap(),
            0
        );

        // POST 去重判定。
        assert!(
            db.db_binding_exists("app:pg", "shop", "appuser", "site", "example.com")
                .unwrap()
        );
        assert!(
            !db.db_binding_exists("app:pg", "shop", "appuser", "manual", "example.com")
                .unwrap()
        );
    }

    /// 空库包含 host_snapshots 表。
    #[test]
    fn fresh_database_has_host_snapshots_table() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        for col in ["id", "ts", "kind", "payload"] {
            assert!(
                column_exists(&db, "host_snapshots", col),
                "host_snapshots 缺列 {col}"
            );
        }
        let index_count: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_host_snapshots'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(index_count, 1, "缺索引 idx_host_snapshots");
        assert!(
            db.snapshots("processes", 0, i64::MAX, 10)
                .unwrap()
                .is_empty()
        );
    }

    /// 主机快照筛选、清理与并发初始化。
    #[test]
    fn snapshots_filter_by_kind_window_and_limit() {
        let db = db();
        db.insert_snapshot(100, "processes", r#"[{"pid":1}]"#)
            .unwrap();
        db.insert_snapshot(200, "processes", r#"[{"pid":2}]"#)
            .unwrap();
        db.insert_snapshot(300, "processes", r#"[{"pid":3}]"#)
            .unwrap();
        db.insert_snapshot(250, "failed_services", r#"[{"unit":"a.service"}]"#)
            .unwrap();

        let window = db.snapshots("processes", 150, 250, 10).unwrap();
        assert_eq!(window.len(), 1, "窗口外的点不能返回");
        assert_eq!(window[0].ts, 200);
        assert_eq!(
            window[0].payload, r#"[{"pid":2}]"#,
            "payload 必须原样存取，core 不解析 JSON"
        );

        let latest = db.snapshots("processes", 0, i64::MAX, 2).unwrap();
        assert_eq!(
            latest.iter().map(|r| r.ts).collect::<Vec<_>>(),
            vec![200, 300],
            "limit 取最新 N 条，返回时按 ts 升序"
        );

        let failed = db.snapshots("failed_services", 0, i64::MAX, 10).unwrap();
        assert_eq!(failed.len(), 1, "kind 过滤不能串到别的种类");
    }

    #[test]
    fn prune_snapshots_removes_only_rows_before_cutoff() {
        let db = db();
        db.insert_snapshot(99, "processes", "[]").unwrap();
        db.insert_snapshot(100, "processes", "[]").unwrap();
        db.insert_snapshot(101, "failed_services", "[]").unwrap();

        assert_eq!(db.prune_snapshots(100).unwrap(), 1, "恰好 100 的必须留下");
        let left = db.snapshots("processes", 0, i64::MAX, 10).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].ts, 100);
        assert_eq!(
            db.snapshots("failed_services", 0, i64::MAX, 10)
                .unwrap()
                .len(),
            1,
            "清理按 ts，不区分 kind"
        );
        assert_eq!(db.prune_snapshots(0).unwrap(), 0);
    }

    /// 并发打开空库只初始化一次。
    #[test]
    fn concurrent_open_of_fresh_database_initializes_once() {
        const THREADS: usize = 8;
        const ROUNDS: usize = 10;

        let mut red = Vec::new();
        for round in 0..ROUNDS {
            let path = temp_db(&format!("race-fresh-{round}"));
            remove_db_files(&path);

            let errors = race_open(&path, THREADS);
            if !errors.is_empty() {
                red.push(format!("第 {round} 轮并发打开失败：{}", errors.join(" | ")));
            } else {
                let c = Connection::open(&path).unwrap();
                let v: i32 = c
                    .pragma_query_value(None, "user_version", |r| r.get(0))
                    .unwrap();
                if v != SCHEMA_VERSION {
                    red.push(format!(
                        "第 {round} 轮 user_version = {v}，应为 {}",
                        SCHEMA_VERSION
                    ));
                }
                for (table, column) in [
                    ("users", "totp_secret_enc"),
                    ("sessions", "last_seen_at"),
                    ("playbook_runs", "trigger"),
                ] {
                    let n = count_of(&column_names(&c, table), column);
                    if n != 1 {
                        red.push(format!(
                            "第 {round} 轮 {table}.{column} 出现 {n} 次，应为 1"
                        ));
                    }
                }
            }
            remove_db_files(&path);
        }
        assert!(
            red.is_empty(),
            "{ROUNDS} 轮里红了 {} 轮：\n{}",
            red.len(),
            red.join("\n")
        );
    }

    /// TOTP 设置、覆盖、启用与停用。
    #[test]
    fn totp_setup_overwrite_enable_and_disable() {
        let db = db();
        let uid = db
            .create_user("t", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();

        db.set_totp_secret(uid, "cipher-one").unwrap();
        assert_eq!(
            db.totp_state(uid).unwrap().unwrap().secret_enc.as_deref(),
            Some("cipher-one")
        );
        db.set_totp_secret(uid, "cipher-two").unwrap();
        let st = db.totp_state(uid).unwrap().unwrap();
        assert_eq!(st.secret_enc.as_deref(), Some("cipher-two"));
        assert!(!st.enabled, "setup 不能顺手启用");

        let hashes = vec!["h1".to_string(), "h2".to_string()];
        db.enable_totp(uid, &hashes).unwrap();
        let st = db.totp_state(uid).unwrap().unwrap();
        assert!(st.enabled);
        assert_eq!(st.recovery_hashes, hashes);

        db.disable_totp(uid).unwrap();
        let st = db.totp_state(uid).unwrap().unwrap();
        assert!(!st.enabled);
        assert!(st.secret_enc.is_none(), "关闭后密钥必须清空");
        assert!(st.recovery_hashes.is_empty(), "关闭后恢复码必须清空");

        assert!(db.totp_state(9999).unwrap().is_none());
    }

    #[test]
    fn recovery_hash_is_consumed_once() {
        let db = db();
        let uid = db
            .create_user("r", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        db.enable_totp(uid, &["aa".into(), "bb".into(), "cc".into()])
            .unwrap();

        assert!(db.consume_recovery_hash(uid, "bb").unwrap());
        assert_eq!(
            db.totp_state(uid).unwrap().unwrap().recovery_hashes,
            vec!["aa".to_string(), "cc".to_string()]
        );
        assert!(
            !db.consume_recovery_hash(uid, "bb").unwrap(),
            "同一个恢复码不能消费两次"
        );
        assert!(!db.consume_recovery_hash(uid, "zz").unwrap());
    }

    #[test]
    fn list_sessions_is_per_user_and_prefix_delete_is_scoped() {
        let db = db();
        let a = db
            .create_user("a", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let b = db
            .create_user("b", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();

        let th_a1 = "11111111".to_string() + &"a".repeat(56);
        let th_a2 = "22222222".to_string() + &"a".repeat(56);
        let th_b = "11111111".to_string() + &"b".repeat(56);
        db.create_session(a, &th_a1, 3600, Some("10.0.0.1"), Some("ua1"))
            .unwrap();
        db.create_session(a, &th_a2, 3600, Some("10.0.0.2"), Some("ua2"))
            .unwrap();
        db.create_session(b, &th_b, 3600, None, None).unwrap();

        let list = db.list_sessions(a).unwrap();
        assert_eq!(list.len(), 2);

        // 前缀只在本人名下匹配：b 的哈希恰好也用 11111111 开头，但不会被 a 的删除碰到。
        assert!(!db.delete_session_by_prefix(a, "33333333").unwrap());
        assert!(
            db.delete_session_by_prefix(a, "11111111").unwrap(),
            "a 自己的会话应当删掉"
        );
        assert_eq!(db.list_sessions(a).unwrap().len(), 1);
        assert_eq!(
            db.list_sessions(b).unwrap().len(),
            1,
            "别人的同前缀会话不能被误删"
        );
        assert!(
            db.delete_session_by_prefix(b, "11111111").unwrap(),
            "b 的同前缀会话仍在（删除按 user_id 作用域）"
        );
        assert!(db.list_sessions(b).unwrap().is_empty());
    }

    #[test]
    fn delete_other_sessions_keeps_current() {
        let db = db();
        let uid = db
            .create_user("c", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let keep = "k".repeat(64);
        for i in 0..3 {
            db.create_session(uid, &format!("{i}{}", "x".repeat(63)), 3600, None, None)
                .unwrap();
        }
        db.create_session(uid, &keep, 3600, None, None).unwrap();

        assert_eq!(db.delete_other_sessions(uid, &keep).unwrap(), 3);
        let left = db.list_sessions(uid).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].token_hash, keep);
    }

    /// last_seen 每小时最多写一次。用触发器做计数桩：两次连续调用只应产生 1 次 UPDATE。
    #[test]
    fn touch_last_seen_writes_at_most_once_per_hour() {
        let db = db();
        let uid = db
            .create_user("s", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let th = "z".repeat(64);
        db.create_session(uid, &th, 3600, None, None).unwrap();

        assert!(
            db.touch_last_seen(&th, 3600).unwrap(),
            "第一次（last_seen_at=0）必须写"
        );

        db.c()
            .unwrap()
            .execute_batch(
                "CREATE TABLE ls_write_count (n INTEGER NOT NULL);
                 INSERT INTO ls_write_count (n) VALUES (0);
                 CREATE TRIGGER count_ls_writes AFTER UPDATE OF last_seen_at ON sessions
                 BEGIN UPDATE ls_write_count SET n = n + 1; END;",
            )
            .unwrap();
        let count = |db: &Db| -> i64 {
            db.c()
                .unwrap()
                .query_row("SELECT n FROM ls_write_count", [], |r| r.get(0))
                .unwrap()
        };

        assert!(
            !db.touch_last_seen(&th, 3600).unwrap(),
            "一小时内第二次不该写"
        );
        assert_eq!(count(&db), 0, "节流期内不该产生任何 UPDATE");

        // 把最后活动拨回 2 小时前，再调用一次应当写（并只写一次）。
        db.c()
            .unwrap()
            .execute(
                "UPDATE sessions SET last_seen_at = ?1 - 7200 WHERE token_hash = ?2",
                params![now(), th],
            )
            .unwrap();
        assert_eq!(count(&db), 1, "手工拨时间也是一次 UPDATE，用例前提");
        db.c()
            .unwrap()
            .execute("UPDATE ls_write_count SET n = 0", [])
            .unwrap();
        assert!(db.touch_last_seen(&th, 3600).unwrap());
        assert_eq!(count(&db), 1);
    }

    /// 空闲超时：默认 12 小时，`last_seen_at=0` 用 `created_at`；
    /// 0 表示关闭；绝对 7 天 TTL 先于空闲判定。
    #[test]
    fn idle_timeout_boundaries_and_last_seen_fallback() {
        let db = db();
        let uid = db
            .create_user("idle", &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let th = "i".repeat(64);
        let ttl = 7 * 24 * 3600;
        db.create_session(uid, &th, ttl, None, None).unwrap();
        let now = now();
        let idle = DEFAULT_SESSION_IDLE_SECS;

        // last_seen_at = 0：以 created_at 起算；11:59 仍有效。
        db.set_session_times_for_test(&th, now - (11 * 3600 + 59 * 60), 0, now + ttl)
            .unwrap();
        assert!(matches!(
            db.session_status(&th, idle).unwrap(),
            SessionValidity::Valid(_)
        ));

        // 正好 12:00 即失效（严格「超过」语义）。
        db.set_session_times_for_test(&th, now - 12 * 3600, 0, now + ttl)
            .unwrap();
        assert_eq!(
            db.session_status(&th, idle).unwrap(),
            SessionValidity::IdleTimeout
        );

        // 12:01 同样失效。
        db.set_session_times_for_test(&th, now - (12 * 3600 + 60), 0, now + ttl)
            .unwrap();
        assert_eq!(
            db.session_status(&th, idle).unwrap(),
            SessionValidity::IdleTimeout
        );

        // last_seen_at 优先于 created_at：创建很早、刚活动过仍有效。
        db.set_session_times_for_test(&th, now - 3 * 24 * 3600, now - 60, now + ttl)
            .unwrap();
        assert!(matches!(
            db.session_status(&th, idle).unwrap(),
            SessionValidity::Valid(_)
        ));

        // 0 = 关闭空闲超时：很久没活动也有效（绝对 TTL 未到）。
        db.set_session_times_for_test(&th, now - 3 * 24 * 3600, now - 3 * 24 * 3600, now + ttl)
            .unwrap();
        assert!(matches!(
            db.session_status(&th, 0).unwrap(),
            SessionValidity::Valid(_)
        ));

        // 绝对 7 天 TTL 到期：即使关闭空闲超时也是 Expired。
        db.set_session_times_for_test(&th, now - 100, now - 100, now)
            .unwrap();
        assert_eq!(db.session_status(&th, 0).unwrap(), SessionValidity::Expired);

        assert_eq!(
            db.session_status("no-such-token", idle).unwrap(),
            SessionValidity::Missing
        );

        // 非法空闲值（负数 / 超过 168 小时）回退缺省 12 小时，不静默放行。
        db.set_session_times_for_test(&th, now - 12 * 3600, 0, now + ttl)
            .unwrap();
        assert_eq!(
            db.session_status(&th, -1).unwrap(),
            SessionValidity::IdleTimeout
        );
        assert_eq!(
            db.session_status(&th, 169 * 3600).unwrap(),
            SessionValidity::IdleTimeout
        );
    }

    // ---------------- 告警规则 ----------------

    fn alert_rule(id: &str) -> AlertRuleRow {
        AlertRuleRow {
            id: id.into(),
            name: format!("规则 {id}"),
            metric: "cpu".into(),
            op: "gt".into(),
            threshold: 80.0,
            duration_min: 5,
            aggregate: "avg".into(),
            channel: "webhook".into(),
            target_enc: Some("deadbeef".into()),
            enabled: true,
            state: "ok".into(),
            pending_since: None,
            firing_since: None,
            last_notified_at: None,
            last_resolved_at: None,
            created_at: 1_000,
        }
    }

    /// 空库直接建到 v20：两张告警表的列（尤其 `last_resolved_at`）都在。
    #[test]
    fn fresh_database_has_alert_tables_with_last_resolved_at() {
        let db = db();
        let v: i32 = db
            .c()
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        for col in [
            "id",
            "name",
            "metric",
            "op",
            "threshold",
            "duration_min",
            "aggregate",
            "channel",
            "target_enc",
            "enabled",
            "state",
            "pending_since",
            "firing_since",
            "last_notified_at",
            "last_resolved_at",
            "created_at",
        ] {
            assert!(
                column_exists(&db, "alert_rules", col),
                "alert_rules 缺列 {col}"
            );
        }
        for col in [
            "id",
            "ts",
            "rule_id",
            "rule_name",
            "kind",
            "value",
            "detail",
        ] {
            assert!(
                column_exists(&db, "alert_events", col),
                "alert_events 缺列 {col}"
            );
        }
        assert!(db.list_alert_rules().unwrap().is_empty());
        assert!(db.alert_events(50).unwrap().is_empty());
    }

    /// 告警规则 CRUD 保留运行状态。
    #[test]
    fn alert_rule_crud_keeps_runtime_state() {
        let db = db();
        let mut row = alert_rule("a_crud");
        db.insert_alert_rule(&row).unwrap();

        // 先把运行态推成 firing，再改配置
        let t = db
            .apply_alert_transition("a_crud", true, 2_000)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "pending");
        let t = db
            .apply_alert_transition("a_crud", true, 2_000 + 5 * 60)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "firing");
        assert_eq!(t.notify, Some(AlertNotify::Firing));

        row.name = "改名".into();
        row.threshold = 90.0;
        row.duration_min = 10;
        assert!(db.update_alert_rule(&row).unwrap());
        let got = db.get_alert_rule("a_crud").unwrap().unwrap();
        assert_eq!(got.name, "改名");
        assert_eq!(got.threshold, 90.0);
        assert_eq!(got.state, "firing", "改阈值不该把 firing 清成 ok");
        assert_eq!(got.firing_since, Some(2_000 + 5 * 60));

        assert_eq!(db.list_alert_rules().unwrap().len(), 1);
        assert_eq!(db.list_enabled_alert_rules().unwrap().len(), 1);
        row.enabled = false;
        db.update_alert_rule(&row).unwrap();
        assert!(db.list_enabled_alert_rules().unwrap().is_empty());

        assert!(db.delete_alert_rule("a_crud").unwrap());
        assert!(!db.delete_alert_rule("a_crud").unwrap());
        assert!(db.get_alert_rule("a_crud").unwrap().is_none());
    }

    /// 四状态机（数据库侧）：pending 中途消失回 ok、满时长变 firing、
    /// 条件恢复发 resolved 并记 last_resolved_at。
    #[test]
    fn alert_transition_moves_pending_firing_and_resolved() {
        let db = db();
        let mut row = alert_rule("a_fsm");
        row.duration_min = 2;
        db.insert_alert_rule(&row).unwrap();

        // ok + 真 → pending，不通知
        let t = db
            .apply_alert_transition("a_fsm", true, 1_000)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "pending");
        assert_eq!(t.rule.pending_since, Some(1_000));
        assert_eq!(t.notify, None);

        // 条件消失 → ok，清 pending_since，不通知
        let t = db
            .apply_alert_transition("a_fsm", false, 1_030)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "ok");
        assert_eq!(t.rule.pending_since, None);
        assert_eq!(t.notify, None);

        // 再来：pending → 未满 120 秒不变 → 满了 firing
        db.apply_alert_transition("a_fsm", true, 2_000).unwrap();
        let t = db
            .apply_alert_transition("a_fsm", true, 2_060)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "pending", "60 秒还不够 2 分钟");
        let t = db
            .apply_alert_transition("a_fsm", true, 2_120)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "firing");
        assert_eq!(t.rule.firing_since, Some(2_120));
        assert_eq!(t.notify, Some(AlertNotify::Firing));

        // firing 期间条件仍真：不重复通知
        let t = db
            .apply_alert_transition("a_fsm", true, 2_500)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "firing");
        assert_eq!(t.notify, None);

        // 恢复：回 ok、记 last_resolved_at、通知 resolved
        let t = db
            .apply_alert_transition("a_fsm", false, 2_600)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "ok");
        assert_eq!(t.rule.firing_since, None);
        assert_eq!(t.rule.last_resolved_at, Some(2_600));
        assert_eq!(t.notify, Some(AlertNotify::Resolved));
    }

    /// 冷却判定就在迁移事务里：恢复后 600 秒内再触发照常变 firing，但不通知。
    #[test]
    fn alert_transition_suppresses_notification_during_cooldown() {
        let db = db();
        let mut row = alert_rule("a_cool");
        row.duration_min = 1;
        row.state = "pending".into();
        row.pending_since = Some(10_000 - 60);
        row.last_resolved_at = Some(10_000 - ALERT_COOLDOWN_SECS + 1);
        db.insert_alert_rule(&row).unwrap();

        let t = db
            .apply_alert_transition("a_cool", true, 10_000)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "firing");
        assert_eq!(t.notify, None, "冷却期内不发");
        assert_eq!(t.rule.last_notified_at, None, "没发过就不该改通知时间");

        // 换个窗口：冷却已过，同样的迁移要发
        let mut row = alert_rule("a_cool2");
        row.duration_min = 1;
        row.state = "pending".into();
        row.pending_since = Some(10_000 - 60);
        row.last_resolved_at = Some(10_000 - ALERT_COOLDOWN_SECS);
        db.insert_alert_rule(&row).unwrap();
        let t = db
            .apply_alert_transition("a_cool2", true, 10_000)
            .unwrap()
            .unwrap();
        assert_eq!(t.rule.state, "firing");
        assert_eq!(t.notify, Some(AlertNotify::Firing));
        assert_eq!(t.rule.last_notified_at, Some(10_000));
    }

    /// 事件表：最新的在前，`rule_name` 抄在事件上（删规则后仍可读）。
    #[test]
    fn alert_events_keep_rule_name_and_newest_first() {
        let db = db();
        db.insert_alert_event(100, "a_x", "磁盘使用率", "firing", Some(93.2), Some("ok"))
            .unwrap();
        db.insert_alert_event(200, "a_x", "磁盘使用率", "resolved", Some(97.0), None)
            .unwrap();
        db.delete_alert_rule("a_x").unwrap();

        let rows = db.alert_events(50).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, "resolved", "最新的在前");
        assert_eq!(rows[0].rule_name, "磁盘使用率");
        assert_eq!(rows[1].value, Some(93.2));
        assert_eq!(db.alert_events(1).unwrap().len(), 1);

        db.prune_alert_events(150).unwrap();
        assert_eq!(db.alert_events(50).unwrap().len(), 1);
    }

    // ---------------- R-27 / 主密钥轮换 ----------------

    const REKEY_PROVIDER_PLAIN: &str = "sk-provider-secret-should-not-leak";
    const REKEY_TOTP_PLAIN: &str = "JBSWY3DPEHPK3PXP-should-not-leak";
    const REKEY_DB_PLAIN: &str = "db-password-should-not-leak";
    const REKEY_ALERT_PLAIN: &str = "https://hooks.example/secret-should-not-leak";
    const REKEY_REGISTRY_PLAIN: &str = "registry-password-should-not-leak";

    /// 在内存库里放齐五类密文（用 `key` 加密）。返回 user id。
    fn seed_rekey_rows(db: &Db, key: &MasterKey) -> i64 {
        let mut p = provider("rekey-p", false);
        p.api_key_enc = key.encrypt_str(REKEY_PROVIDER_PLAIN).unwrap();
        db.upsert_provider(&p).unwrap();
        let mut p2 = provider("rekey-p2", false);
        p2.api_key_enc = key.encrypt_str("sk-second-provider").unwrap();
        db.upsert_provider(&p2).unwrap();

        let uid = db.create_user("rekey-user", "hash-before", false).unwrap();
        db.set_totp_secret(
            uid,
            &hex::encode(key.encrypt_str(REKEY_TOTP_PLAIN).unwrap()),
        )
        .unwrap();

        let mut c = db_connection("rekey-db", 10);
        c.password_enc = Some(hex::encode(key.encrypt_str(REKEY_DB_PLAIN).unwrap()));
        db.upsert_db_connection(&c).unwrap();

        let mut r = alert_rule("rekey-alert");
        r.target_enc = Some(hex::encode(key.encrypt_str(REKEY_ALERT_PLAIN).unwrap()));
        db.insert_alert_rule(&r).unwrap();

        db.upsert_docker_registry(&DockerRegistryRow {
            id: "rekey-registry".into(),
            host: "ghcr.io".into(),
            username: "deploy".into(),
            password_enc: hex::encode(key.encrypt_str(REKEY_REGISTRY_PLAIN).unwrap()),
            created_at: 100,
            updated_at: 100,
        })
        .unwrap();
        uid
    }

    fn hex_blob(text: &str) -> Vec<u8> {
        hex::decode(text).unwrap()
    }

    #[test]
    fn rekey_roundtrips_all_five_secret_columns() {
        let db = db();
        let old = MasterKey::ephemeral().unwrap();
        let new = MasterKey::ephemeral().unwrap();
        let uid = seed_rekey_rows(&db, &old);

        let report = db.reencrypt_secrets(&old, &new).unwrap();
        assert_eq!(
            report,
            RekeyReport {
                providers: 2,
                users: 1,
                db_connections: 1,
                alert_rules: 1,
                docker_registries: 1,
            }
        );
        assert_eq!(report.total(), 6);

        // providers（BLOB）：新 key 能解、旧 key 不能解。
        let p = db.get_provider("rekey-p").unwrap().unwrap();
        assert_eq!(
            new.decrypt_str(&p.api_key_enc).unwrap(),
            REKEY_PROVIDER_PLAIN
        );
        assert!(
            old.decrypt_str(&p.api_key_enc).is_err(),
            "旧 key 不能解开新密文"
        );
        assert_eq!(p.name, "rekey-p", "非密文列不能被改");
        assert_eq!(p.model, "deepseek-chat");

        // users（TEXT hex）
        let st = db.totp_state(uid).unwrap().unwrap();
        let blob = hex_blob(&st.secret_enc.unwrap());
        assert_eq!(new.decrypt_str(&blob).unwrap(), REKEY_TOTP_PLAIN);
        assert!(old.decrypt_str(&blob).is_err());
        // 其它用户列原样：密码哈希未动
        assert_eq!(
            db.find_user("rekey-user").unwrap().unwrap().1,
            "hash-before"
        );

        // db_connections（TEXT hex）
        let c = db.get_db_connection("rekey-db").unwrap().unwrap();
        let blob = hex_blob(c.password_enc.as_deref().unwrap());
        assert_eq!(new.decrypt_str(&blob).unwrap(), REKEY_DB_PLAIN);
        assert!(old.decrypt_str(&blob).is_err());
        assert_eq!(c.name, "连接 rekey-db");
        assert_eq!(c.username, "root");

        // alert_rules（TEXT hex）
        let r = db.get_alert_rule("rekey-alert").unwrap().unwrap();
        let blob = hex_blob(r.target_enc.as_deref().unwrap());
        assert_eq!(new.decrypt_str(&blob).unwrap(), REKEY_ALERT_PLAIN);
        assert!(old.decrypt_str(&blob).is_err());
        assert_eq!(r.name, "规则 rekey-alert");
        assert!(r.enabled);

        // docker_registries（TEXT hex）：用户名/主机等非密文列原样。
        let reg = db.get_docker_registry("rekey-registry").unwrap().unwrap();
        let blob = hex_blob(&reg.password_enc);
        assert_eq!(new.decrypt_str(&blob).unwrap(), REKEY_REGISTRY_PLAIN);
        assert!(old.decrypt_str(&blob).is_err());
        assert_eq!(reg.host, "ghcr.io");
        assert_eq!(reg.username, "deploy");
        assert_eq!(reg.created_at, 100);

        // 反向再换一次：证明新密文可以被下一次轮换正常处理。
        let back = db.reencrypt_secrets(&new, &old).unwrap();
        assert_eq!(back.total(), 6);
        let p = db.get_provider("rekey-p").unwrap().unwrap();
        assert_eq!(
            old.decrypt_str(&p.api_key_enc).unwrap(),
            REKEY_PROVIDER_PLAIN
        );
        assert!(new.decrypt_str(&p.api_key_enc).is_err());
    }

    #[test]
    fn rekey_preserves_null_and_empty_secrets() {
        let db = db();
        let old = MasterKey::ephemeral().unwrap();
        let new = MasterKey::ephemeral().unwrap();

        let mut p = provider("rekey-empty-p", false);
        p.api_key_enc = Vec::new();
        db.upsert_provider(&p).unwrap();

        let uid = db.create_user("rekey-empty-user", "hash", false).unwrap();
        // totp_secret_enc 保持 NULL

        let mut c = db_connection("rekey-empty-db", 10);
        c.password_enc = None;
        db.upsert_db_connection(&c).unwrap();
        let mut c2 = db_connection("rekey-empty-db2", 11);
        c2.password_enc = Some(String::new());
        db.upsert_db_connection(&c2).unwrap();

        let mut r = alert_rule("rekey-empty-alert");
        r.target_enc = None;
        db.insert_alert_rule(&r).unwrap();
        let mut r2 = alert_rule("rekey-empty-alert2");
        r2.target_enc = Some(String::new());
        db.insert_alert_rule(&r2).unwrap();

        // docker_registries.password_enc 是 NOT NULL：空串是这里唯一的「空值」，
        // 同样必须原样保留、不计入报告。
        db.upsert_docker_registry(&DockerRegistryRow {
            id: "rekey-empty-registry".into(),
            host: "empty.example".into(),
            username: "deploy".into(),
            password_enc: String::new(),
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();

        let report = db.reencrypt_secrets(&old, &new).unwrap();
        assert_eq!(report, RekeyReport::default(), "空值不计入、也不加密");
        assert_eq!(report.total(), 0);

        assert!(
            db.get_provider("rekey-empty-p")
                .unwrap()
                .unwrap()
                .api_key_enc
                .is_empty()
        );
        assert!(db.totp_state(uid).unwrap().unwrap().secret_enc.is_none());
        assert_eq!(
            db.get_db_connection("rekey-empty-db")
                .unwrap()
                .unwrap()
                .password_enc,
            None
        );
        assert_eq!(
            db.get_db_connection("rekey-empty-db2")
                .unwrap()
                .unwrap()
                .password_enc
                .as_deref(),
            Some("")
        );
        assert_eq!(
            db.get_alert_rule("rekey-empty-alert")
                .unwrap()
                .unwrap()
                .target_enc,
            None
        );
        assert_eq!(
            db.get_alert_rule("rekey-empty-alert2")
                .unwrap()
                .unwrap()
                .target_enc
                .as_deref(),
            Some("")
        );
        assert_eq!(
            db.get_docker_registry("rekey-empty-registry")
                .unwrap()
                .unwrap()
                .password_enc,
            "",
            "空密文必须原样保留"
        );
    }

    #[test]
    fn rekey_wrong_old_key_rolls_back_and_reports_table_and_row() {
        let db = db();
        let real = MasterKey::ephemeral().unwrap();
        let wrong = MasterKey::ephemeral().unwrap();
        let new = MasterKey::ephemeral().unwrap();
        let uid = seed_rekey_rows(&db, &real);

        let provider_before = db.get_provider("rekey-p").unwrap().unwrap().api_key_enc;
        let totp_before = db.totp_state(uid).unwrap().unwrap().secret_enc;
        let db_before = db
            .get_db_connection("rekey-db")
            .unwrap()
            .unwrap()
            .password_enc;
        let alert_before = db
            .get_alert_rule("rekey-alert")
            .unwrap()
            .unwrap()
            .target_enc;
        let registry_before = db
            .get_docker_registry("rekey-registry")
            .unwrap()
            .unwrap()
            .password_enc;

        let err = db.reencrypt_secrets(&wrong, &new).unwrap_err().to_string();
        assert!(err.contains("providers.api_key_enc"), "{err}");
        assert!(err.contains("rekey-p"), "要报告行 id：{err}");
        assert!(err.contains("回滚"), "{err}");
        for plain in [
            REKEY_PROVIDER_PLAIN,
            REKEY_TOTP_PLAIN,
            REKEY_DB_PLAIN,
            REKEY_ALERT_PLAIN,
            REKEY_REGISTRY_PLAIN,
        ] {
            assert!(!err.contains(plain), "错误信息不能含明文：{err}");
        }
        assert!(
            !err.contains(&hex::encode(&provider_before)),
            "错误信息不能含密文：{err}"
        );

        // 五类密文逐字节不变，旧 key 仍能解。
        assert_eq!(
            db.get_provider("rekey-p").unwrap().unwrap().api_key_enc,
            provider_before
        );
        assert_eq!(db.totp_state(uid).unwrap().unwrap().secret_enc, totp_before);
        assert_eq!(
            db.get_db_connection("rekey-db")
                .unwrap()
                .unwrap()
                .password_enc,
            db_before
        );
        assert_eq!(
            db.get_alert_rule("rekey-alert")
                .unwrap()
                .unwrap()
                .target_enc,
            alert_before
        );
        assert_eq!(
            db.get_docker_registry("rekey-registry")
                .unwrap()
                .unwrap()
                .password_enc,
            registry_before
        );
        assert_eq!(
            real.decrypt_str(&hex_blob(&registry_before)).unwrap(),
            REKEY_REGISTRY_PLAIN
        );
        assert_eq!(
            real.decrypt_str(&provider_before).unwrap(),
            REKEY_PROVIDER_PLAIN
        );
        assert!(new.decrypt_str(&provider_before).is_err());
    }

    /// 事务原子性：前四张表的 UPDATE 已经执行，第五张表（docker_registries）
    /// 失败时也必须全部回滚。
    #[test]
    fn rekey_failure_in_later_table_rolls_back_earlier_updates() {
        let db = db();
        let old = MasterKey::ephemeral().unwrap();
        let new = MasterKey::ephemeral().unwrap();
        let alien = MasterKey::ephemeral().unwrap();

        let mut p = provider("rekey-partial-p", false);
        p.api_key_enc = old.encrypt_str(REKEY_PROVIDER_PLAIN).unwrap();
        db.upsert_provider(&p).unwrap();
        let uid = db.create_user("rekey-partial-u", "hash", false).unwrap();
        db.set_totp_secret(
            uid,
            &hex::encode(old.encrypt_str(REKEY_TOTP_PLAIN).unwrap()),
        )
        .unwrap();
        let mut c = db_connection("rekey-partial-db", 10);
        c.password_enc = Some(hex::encode(old.encrypt_str(REKEY_DB_PLAIN).unwrap()));
        db.upsert_db_connection(&c).unwrap();
        let mut r = alert_rule("rekey-partial-a");
        r.target_enc = Some(hex::encode(old.encrypt_str(REKEY_ALERT_PLAIN).unwrap()));
        db.insert_alert_rule(&r).unwrap();
        // docker_registries 用另一把 key 加密：处理到最后一张表时失败。
        db.upsert_docker_registry(&DockerRegistryRow {
            id: "rekey-partial-reg".into(),
            host: "partial.example".into(),
            username: "deploy".into(),
            password_enc: hex::encode(alien.encrypt_str(REKEY_REGISTRY_PLAIN).unwrap()),
            created_at: 1,
            updated_at: 1,
        })
        .unwrap();

        let provider_before = db
            .get_provider("rekey-partial-p")
            .unwrap()
            .unwrap()
            .api_key_enc;
        let alert_before = db
            .get_alert_rule("rekey-partial-a")
            .unwrap()
            .unwrap()
            .target_enc;
        let registry_before = db
            .get_docker_registry("rekey-partial-reg")
            .unwrap()
            .unwrap()
            .password_enc;

        let err = db.reencrypt_secrets(&old, &new).unwrap_err().to_string();
        assert!(err.contains("docker_registries.password_enc"), "{err}");
        assert!(err.contains("rekey-partial-reg"), "{err}");

        // 前四张表在报错前已被 UPDATE 过，必须随事务回滚。
        assert_eq!(
            db.get_provider("rekey-partial-p")
                .unwrap()
                .unwrap()
                .api_key_enc,
            provider_before,
            "providers 的中间 UPDATE 必须回滚"
        );
        assert_eq!(
            db.get_alert_rule("rekey-partial-a")
                .unwrap()
                .unwrap()
                .target_enc,
            alert_before,
            "alert_rules 的中间 UPDATE 必须回滚"
        );
        assert_eq!(
            db.get_docker_registry("rekey-partial-reg")
                .unwrap()
                .unwrap()
                .password_enc,
            registry_before
        );
        assert!(
            new.decrypt_str(&provider_before).is_err(),
            "新 key 不能读到回滚前的中间值"
        );
        assert_eq!(
            old.decrypt_str(&provider_before).unwrap(),
            REKEY_PROVIDER_PLAIN
        );
    }

    #[test]
    fn rekey_rejects_corrupt_hex_and_rolls_back() {
        let db = db();
        let old = MasterKey::ephemeral().unwrap();
        let new = MasterKey::ephemeral().unwrap();
        let uid = db.create_user("rekey-corrupt", "hash", false).unwrap();
        db.set_totp_secret(uid, "not-hex!!").unwrap();

        let err = db.reencrypt_secrets(&old, &new).unwrap_err().to_string();
        assert!(err.contains("users.totp_secret_enc"), "{err}");
        assert!(err.contains("十六进制"), "{err}");
        assert!(err.contains("行 1"), "要报告行 id：{err}");
        assert!(!err.contains("not-hex!!"), "错误信息不能含原值：{err}");
        assert_eq!(
            db.totp_state(uid).unwrap().unwrap().secret_enc.as_deref(),
            Some("not-hex!!")
        );
    }

    // ---------------- API Key ----------------

    #[allow(clippy::too_many_arguments)]
    fn insert_key(
        db: &Db,
        id: &str,
        name: &str,
        prefix: &str,
        hash: &str,
        scopes: &[&str],
        created_at: i64,
        expires_at: Option<i64>,
    ) {
        let scopes: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
        db.insert_api_key(
            id, name, prefix, hash, &scopes, created_at, 7, "admin", expires_at,
        )
        .unwrap();
    }

    /// API Key 创建、校验与吊销。
    #[test]
    fn api_key_list_and_lookup_roundtrip() {
        let db = db();
        insert_key(
            &db,
            "ak_old",
            "只读",
            "aaaaaaaa",
            "h_old",
            &["read"],
            100,
            None,
        );
        insert_key(
            &db,
            "ak_new",
            "备份",
            "bbbbbbbb",
            "h_new",
            &["backups", "read"],
            200,
            None,
        );

        let rows = db.list_api_keys().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "ak_new", "按 created_at 倒序");
        assert_eq!(rows[0].scopes, vec!["backups", "read"]);
        assert_eq!(rows[0].created_by, "admin");
        assert_eq!(rows[0].last_used_at, None);
        assert_eq!(rows[0].revoked_at, None);
        assert_eq!(rows[1].id, "ak_old");

        let auth = db.api_key_by_hash("h_new", 200).unwrap().unwrap();
        assert_eq!(auth.id, "ak_new");
        assert_eq!(auth.name, "备份");
        assert_eq!(auth.user_id, 7);
        assert_eq!(auth.scopes, vec!["backups", "read"]);
    }

    /// 过期边界：`expires_at > now` 才可用；等于 now 已经过期。
    #[test]
    fn api_key_expiry_boundary_is_strict() {
        let db = db();
        insert_key(
            &db,
            "ak_exp",
            "短期",
            "cccccccc",
            "h_exp",
            &["read"],
            100,
            Some(300),
        );
        assert!(db.api_key_by_hash("h_exp", 299).unwrap().is_some());
        assert!(
            db.api_key_by_hash("h_exp", 300).unwrap().is_none(),
            "expires_at == now 必须视为过期"
        );
        assert!(
            db.api_key_by_hash("h_exp", 301).unwrap().is_none(),
            "过期后不能认证"
        );
        // 过期行仍然在列表里，便于审计与人工处理。
        assert_eq!(db.list_api_keys().unwrap().len(), 1);
    }

    /// 坏 scopes JSON 按空数组处理：认证能通过哈希校验，但没有任何权限。
    #[test]
    fn api_key_malformed_scopes_become_empty() {
        let db = db();
        insert_key(
            &db,
            "ak_bad",
            "坏数据",
            "dddddddd",
            "h_bad",
            &["read"],
            100,
            None,
        );
        db.c()
            .unwrap()
            .execute(
                "UPDATE api_keys SET scopes = 'not-json' WHERE id = 'ak_bad'",
                [],
            )
            .unwrap();

        let auth = db.api_key_by_hash("h_bad", 101).unwrap().unwrap();
        assert!(auth.scopes.is_empty());
        assert!(db.list_api_keys().unwrap()[0].scopes.is_empty());
    }

    #[test]
    fn api_key_revoke_is_soft_and_idempotent() {
        let db = db();
        insert_key(
            &db,
            "ak_rev",
            "待撤销",
            "eeeeeeee",
            "h_rev",
            &["read"],
            100,
            None,
        );
        assert!(db.api_key_by_hash("h_rev", 101).unwrap().is_some());

        assert!(db.revoke_api_key("ak_rev", 150).unwrap());
        assert!(
            db.api_key_by_hash("h_rev", 151).unwrap().is_none(),
            "撤销后立即失效"
        );
        assert!(
            !db.revoke_api_key("ak_rev", 152).unwrap(),
            "重复撤销返回 false"
        );
        assert!(!db.revoke_api_key("ak_missing", 152).unwrap());

        let row = &db.list_api_keys().unwrap()[0];
        assert_eq!(row.revoked_at, Some(150), "软删除，行必须还在");
        assert_eq!(row.name, "待撤销");
    }

    /// 已过期的 Key 不是「active」，不能被撤销（它已经不可用了）。
    #[test]
    fn api_key_revoke_ignores_expired_rows() {
        let db = db();
        insert_key(
            &db,
            "ak_expired",
            "已过期",
            "ffffffff",
            "h_expired",
            &["read"],
            100,
            Some(200),
        );
        assert!(!db.revoke_api_key("ak_expired", 200).unwrap());
        let row = &db.list_api_keys().unwrap()[0];
        assert_eq!(row.revoked_at, None);
    }

    #[test]
    fn api_key_touch_is_throttled_to_60_seconds() {
        let db = db();
        insert_key(
            &db,
            "ak_touch",
            "节流",
            "11112222",
            "h_touch",
            &["read"],
            100,
            None,
        );

        assert!(db.touch_api_key("ak_touch", 1_000, "10.0.0.1").unwrap());
        let row = &db.list_api_keys().unwrap()[0];
        assert_eq!(row.last_used_at, Some(1_000));
        assert_eq!(row.last_used_ip.as_deref(), Some("10.0.0.1"));

        assert!(
            !db.touch_api_key("ak_touch", 1_059, "10.0.0.2").unwrap(),
            "不足 60 秒不写库"
        );
        let row = &db.list_api_keys().unwrap()[0];
        assert_eq!(row.last_used_at, Some(1_000));
        assert_eq!(row.last_used_ip.as_deref(), Some("10.0.0.1"));

        assert!(db.touch_api_key("ak_touch", 1_060, "10.0.0.2").unwrap());
        let row = &db.list_api_keys().unwrap()[0];
        assert_eq!(row.last_used_at, Some(1_060));
        assert_eq!(row.last_used_ip.as_deref(), Some("10.0.0.2"));

        assert!(!db.touch_api_key("ak_touch", 1_061, "10.0.0.3").unwrap());
        assert_eq!(
            db.list_api_keys().unwrap()[0].last_used_at,
            Some(1_060),
            "节流按最后写入时间计算"
        );
    }

    #[test]
    fn bot_memory_crud_isolation_and_limits() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let u2 = db.create_user("b", "h", false).unwrap();
        let a = db.ensure_default_bot(u1).unwrap();
        let b = db.ensure_default_bot(u2).unwrap();
        assert!(db.get_bot(u2, &a.id).unwrap().is_none());
        for i in 0..100 {
            db.create_bot_memory(u1, &a.id, &format!("t{i}"), "c", None)
                .unwrap();
        }
        assert!(
            db.create_bot_memory(u1, &a.id, "overflow", "c", None)
                .is_err()
        );
        assert_eq!(db.list_bot_memories(u2, &a.id).unwrap().len(), 0);
        let _s = db
            .create_agent_session_for_bot(u1, "s", None, &a.id)
            .unwrap();
        assert_eq!(db.list_bots(u1).unwrap(), vec![a]);
        assert_eq!(db.list_bots(u2).unwrap(), vec![b]);
    }

    #[test]
    fn knowledge_documents_crud_isolation_limit_and_user_cascade() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let u2 = db.create_user("b", "h", false).unwrap();

        let k = db
            .create_knowledge(u1, "标题", "内容", true)
            .unwrap()
            .unwrap();
        assert!(k.id.starts_with("kd_"), "知识 id 应当带 kd_ 前缀: {}", k.id);
        assert!(k.enabled, "enabled 默认由调用方传 true");
        assert_eq!(db.list_knowledge(u2).unwrap().len(), 0);
        assert!(
            db.update_knowledge(u2, &k.id, "t", "c", false)
                .unwrap()
                .is_none(),
            "别人的知识不能更新"
        );
        assert!(
            !db.delete_knowledge(u2, &k.id).unwrap(),
            "别人的知识不能删除"
        );
        let updated = db
            .update_knowledge(u1, &k.id, "新标题", "新内容", false)
            .unwrap()
            .unwrap();
        assert_eq!(updated.title, "新标题");
        assert_eq!(updated.content, "新内容");
        assert!(!updated.enabled);

        for i in 0..49 {
            db.create_knowledge(u1, &format!("t{i}"), "c", true)
                .unwrap()
                .unwrap();
        }
        assert!(
            matches!(
                db.create_knowledge(u1, "overflow", "c", true),
                Err(CoreError::Invalid(ref message)) if message == "知识库最多 50 篇文档"
            ),
            "第 51 篇必须被拒绝"
        );

        // 知识库不绑定 Bot：Bot 的增删不会影响文档。
        assert_eq!(db.list_knowledge(u1).unwrap().len(), 50);
    }

    #[test]
    fn bot_preset_crud_isolation_limit_and_user_cascade() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let u2 = db.create_user("b", "h", false).unwrap();

        let p = db.create_bot_preset(u1, "巡检", "只读巡检").unwrap();
        assert!(p.id.starts_with("pr_"), "预设 id 应当带 pr_ 前缀: {}", p.id);
        assert_eq!(p.user_id, u1);
        assert_eq!(db.list_bot_presets(u1).unwrap().len(), 1);
        assert!(
            db.list_bot_presets(u2).unwrap().is_empty(),
            "跨用户列表必须为空"
        );
        assert!(
            db.update_bot_preset(u2, &p.id, "hijack", "hijack")
                .unwrap()
                .is_none(),
            "别人的预设不能更新"
        );
        assert!(
            !db.delete_bot_preset(u2, &p.id).unwrap(),
            "别人的预设不能删除"
        );
        assert_eq!(
            db.list_bot_presets(u1).unwrap()[0].name,
            "巡检",
            "跨用户写请求不能改动所有权数据"
        );

        let second = db.create_bot_preset(u1, "second", "c").unwrap();
        db.conn()
            .unwrap()
            .execute(
                "UPDATE bot_presets SET updated_at=?1 WHERE id=?2",
                params![p.updated_at + 100, &p.id],
            )
            .unwrap();
        let ids: Vec<String> = db
            .list_bot_presets(u1)
            .unwrap()
            .into_iter()
            .map(|row| row.id)
            .collect();
        assert_eq!(
            ids,
            vec![p.id.clone(), second.id.clone()],
            "列表必须按 updated_at DESC, id"
        );

        let updated = db
            .update_bot_preset(u1, &p.id, "新名字", "新指令")
            .unwrap()
            .unwrap();
        assert_eq!(updated.name, "新名字");
        assert_eq!(updated.instructions, "新指令");
        assert_eq!(updated.created_at, p.created_at);
        assert!(updated.updated_at >= p.updated_at);

        for i in 0..28 {
            db.create_bot_preset(u1, &format!("p{i}"), "c").unwrap();
        }
        assert_eq!(db.list_bot_presets(u1).unwrap().len(), 30);
        assert!(
            matches!(
                db.create_bot_preset(u1, "overflow", "c"),
                Err(CoreError::Invalid(ref message)) if message == "每个用户最多 30 条预设"
            ),
            "第 31 条必须被拒绝"
        );
        assert!(
            db.create_bot_preset(u2, "other", "c").is_ok(),
            "上限按用户隔离"
        );

        assert_eq!(db.list_bot_presets(u2).unwrap().len(), 1);
        {
            // `bot_profiles.user_id` is ON DELETE RESTRICT, so removing a user
            // row means removing their Bot first. The preset cascade itself is
            // what this test pins.
            let conn = db.conn().unwrap();
            conn.execute("DELETE FROM bot_profiles WHERE user_id=?1", params![u2])
                .unwrap();
            conn.execute("DELETE FROM users WHERE id=?1", params![u2])
                .unwrap();
        }
        assert!(
            db.list_bot_presets(u2).unwrap().is_empty(),
            "删除用户必须级联删除预设"
        );
        assert_eq!(
            db.list_bot_presets(u1).unwrap().len(),
            30,
            "删除其它用户不能影响自己的预设"
        );
    }

    #[test]
    fn mcp_connector_crud_limit_isolation_and_status() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let u2 = db.create_user("b", "h", false).unwrap();

        let c = db
            .create_mcp_connector(u1, "GitHub", "https://example.com/mcp", "none", None, false)
            .unwrap();
        assert!(c.id.starts_with("mcp_"));
        assert_eq!(c.user_id, u1);
        assert!(!c.enabled);
        assert_eq!(c.status, "untested");
        assert_eq!(db.list_mcp_connectors(u1).unwrap().len(), 1);
        assert!(
            db.list_mcp_connectors(u2).unwrap().is_empty(),
            "跨用户列表必须为空"
        );
        assert!(
            db.get_mcp_connector(u2, &c.id).unwrap().is_none(),
            "跨用户读取必须当作不存在"
        );

        let mut row = db.get_mcp_connector(u1, &c.id).unwrap().unwrap();
        row.name = "GitHub 2".into();
        row.enabled = true;
        row.credential_enc = Some(vec![1, 2, 3]);
        assert!(db.update_mcp_connector(&row).unwrap());
        let got = db.get_mcp_connector(u1, &c.id).unwrap().unwrap();
        assert_eq!(got.name, "GitHub 2");
        assert!(got.enabled);
        assert_eq!(got.credential_enc.as_deref(), Some(&[1u8, 2, 3][..]));
        assert_eq!(got.created_at, c.created_at);

        assert!(
            db.set_mcp_connector_status(u1, &c.id, "error", Some("连接失败：HTTP 401"), Some(123),)
                .unwrap()
        );
        let got = db.get_mcp_connector(u1, &c.id).unwrap().unwrap();
        assert_eq!(got.status, "error");
        assert_eq!(got.last_error.as_deref(), Some("连接失败：HTTP 401"));
        assert_eq!(got.last_checked_at, Some(123));

        let mut foreign = got.clone();
        foreign.user_id = u2;
        foreign.name = "hijack".into();
        assert!(
            !db.update_mcp_connector(&foreign).unwrap(),
            "别人的连接器不能更新"
        );
        assert_eq!(
            db.get_mcp_connector(u1, &c.id).unwrap().unwrap().name,
            "GitHub 2"
        );

        for i in 0..19 {
            db.create_mcp_connector(
                u1,
                &format!("c{i}"),
                "https://example.com/mcp",
                "none",
                None,
                false,
            )
            .unwrap();
        }
        assert_eq!(db.list_mcp_connectors(u1).unwrap().len(), 20);
        assert!(
            matches!(
                db.create_mcp_connector(
                    u1,
                    "overflow",
                    "https://example.com/mcp",
                    "none",
                    None,
                    false,
                ),
                Err(CoreError::Invalid(ref message)) if message == "每个用户最多 20 个连接器"
            ),
            "第 21 个必须被拒绝"
        );
        assert!(
            db.create_mcp_connector(u2, "other", "https://example.com/mcp", "none", None, false,)
                .is_ok(),
            "上限按用户隔离"
        );

        assert!(!db.delete_mcp_connector(u2, &c.id).unwrap());
        assert!(db.delete_mcp_connector(u1, &c.id).unwrap());
        assert!(!db.delete_mcp_connector(u1, &c.id).unwrap());
        assert_eq!(db.list_mcp_connectors(u1).unwrap().len(), 19);
    }

    #[test]
    fn mcp_tools_grants_agent_gating_and_cascades() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let u2 = db.create_user("b", "h", false).unwrap();
        let bot1 = db.ensure_default_bot(u1).unwrap();
        db.ensure_default_bot(u2).unwrap();

        let c = db
            .create_mcp_connector(u1, "GitHub", "https://example.com/mcp", "none", None, false)
            .unwrap();
        assert!(
            db.replace_mcp_connector_tools(u1, &c.id, &mcp_test_tools())
                .unwrap()
        );
        assert_eq!(db.list_mcp_connector_tools(u1, &c.id).unwrap().len(), 3);
        assert!(
            db.list_mcp_connector_tools(u2, &c.id).unwrap().is_empty(),
            "跨用户工具列表必须为空"
        );
        assert!(
            !db.replace_mcp_connector_tools(u2, &c.id, &[]).unwrap(),
            "别人的连接器不能替换工具"
        );
        assert_eq!(
            db.list_mcp_connector_tools(u1, &c.id).unwrap().len(),
            3,
            "跨用户写请求不能改动工具"
        );

        // Allowlist toggles are a DB hit/miss; read-only enforcement is in the
        // route, so the DB also accepts the non-read-only tool here.
        assert!(db.set_mcp_tool_allowed(u1, &c.id, "read_a", true).unwrap());
        assert!(db.set_mcp_tool_allowed(u1, &c.id, "write_b", true).unwrap());
        assert!(!db.set_mcp_tool_allowed(u2, &c.id, "read_a", false).unwrap());
        let tools = db.list_mcp_connector_tools(u1, &c.id).unwrap();
        assert!(tools.iter().find(|t| t.name == "read_a").unwrap().allowed);
        assert!(tools.iter().find(|t| t.name == "write_b").unwrap().allowed);

        // Same-name tools keep `allowed`; tools missing from the new list are
        // deleted; brand-new tools start disallowed.
        let replacement = vec![
            (
                "read_a".into(),
                "read again".into(),
                "{}".into(),
                Some(true),
            ),
            ("read_d".into(), "new".into(), "{}".into(), Some(false)),
        ];
        assert!(
            db.replace_mcp_connector_tools(u1, &c.id, &replacement)
                .unwrap()
        );
        let tools = db.list_mcp_connector_tools(u1, &c.id).unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(
            tools
                .iter()
                .find(|t| t.name == "read_a")
                .unwrap()
                .description,
            "read again"
        );
        assert!(
            tools.iter().find(|t| t.name == "read_a").unwrap().allowed,
            "同名工具的 allowed 必须保留"
        );
        assert!(
            !tools.iter().find(|t| t.name == "read_d").unwrap().allowed,
            "新工具默认不允许"
        );

        let overflow: Vec<_> = (0..201)
            .map(|i| (format!("t{i}"), "d".into(), "{}".into(), Some(true)))
            .collect();
        assert!(
            matches!(
                db.replace_mcp_connector_tools(u1, &c.id, &overflow),
                Err(CoreError::Invalid(ref message)) if message == "每个连接器最多 200 个工具"
            ),
            "第 201 个工具必须被拒绝"
        );

        // Agent gating: disabled + untested + ungranted means nothing.
        assert!(db.list_mcp_tools_for_bot(u1, &bot1.id).unwrap().is_empty());
        let mut row = db.get_mcp_connector(u1, &c.id).unwrap().unwrap();
        row.enabled = true;
        row.status = "connected".into();
        row.last_error = None;
        row.last_checked_at = Some(1);
        assert!(db.update_mcp_connector(&row).unwrap());
        assert!(
            db.list_mcp_tools_for_bot(u1, &bot1.id).unwrap().is_empty(),
            "没有 grant 时工具不可见"
        );

        assert!(db.set_mcp_grant(u1, &c.id, &bot1.id, true).unwrap());
        let visible = db.list_mcp_tools_for_bot(u1, &bot1.id).unwrap();
        assert_eq!(visible.len(), 1, "只有 allowed 的 read_a 可见");
        assert_eq!(visible[0].tool_name, "read_a");
        assert_eq!(visible[0].connector_name, "GitHub");
        assert_eq!(visible[0].read_only, Some(true));
        assert!(visible[0].input_schema.is_object());
        assert!(
            db.get_mcp_tool_for_bot(u1, &bot1.id, &c.id, "read_a")
                .unwrap()
                .is_some()
        );
        assert!(
            db.get_mcp_tool_for_bot(u1, &bot1.id, &c.id, "read_d")
                .unwrap()
                .is_none()
        );

        // Write/unknown tools are no longer filtered: once allowlisted and
        // granted they reach the Agent, which requires per-call approval.
        assert!(db.set_mcp_tool_allowed(u1, &c.id, "read_d", true).unwrap());
        let visible = db.list_mcp_tools_for_bot(u1, &bot1.id).unwrap();
        assert_eq!(visible.len(), 2, "allowed + grant 的写工具必须可见");
        let write = visible
            .iter()
            .find(|tool| tool.tool_name == "read_d")
            .expect("缺写工具 read_d");
        assert_eq!(write.read_only, Some(false), "write 风险必须保留注解");
        assert!(
            db.get_mcp_tool_for_bot(u1, &bot1.id, &c.id, "read_d")
                .unwrap()
                .is_some()
        );

        assert!(
            db.get_mcp_tool_for_bot(u2, &bot1.id, &c.id, "read_a")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.list_mcp_grants(u2, &c.id).unwrap(),
            None,
            "别人的连接器不能列出 grants"
        );

        // Tool-specific grants work even when the wildcard grant is off.
        assert!(db.set_mcp_grant(u1, &c.id, &bot1.id, false).unwrap());
        {
            let conn = db.conn().unwrap();
            conn.execute(
                "INSERT INTO bot_connector_grants
                    (bot_id, connector_id, tool_name, enabled, created_at)
                 VALUES (?1, ?2, 'read_a', 1, 1)",
                params![bot1.id, c.id],
            )
            .unwrap();
        }
        let visible = db.list_mcp_tools_for_bot(u1, &bot1.id).unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].tool_name, "read_a");
        assert!(
            db.get_mcp_tool_for_bot(u1, &bot1.id, &c.id, "read_a")
                .unwrap()
                .is_some()
        );

        // Connector deletion cascades tools and grants.
        assert!(db.delete_mcp_connector(u1, &c.id).unwrap());
        let (tools_left, grants_left): (i64, i64) = {
            let conn = db.conn().unwrap();
            (
                conn.query_row(
                    "SELECT COUNT(*) FROM mcp_connector_tools WHERE connector_id=?1",
                    params![c.id],
                    |r| r.get(0),
                )
                .unwrap(),
                conn.query_row(
                    "SELECT COUNT(*) FROM bot_connector_grants WHERE connector_id=?1",
                    params![c.id],
                    |r| r.get(0),
                )
                .unwrap(),
            )
        };
        assert_eq!(tools_left, 0, "删除连接器必须级联删除工具");
        assert_eq!(grants_left, 0, "删除连接器必须级联删除授权");

        // Bot deletion cascades its grants.
        let c2 = db
            .create_mcp_connector(u1, "second", "https://example.com/mcp", "none", None, false)
            .unwrap();
        assert!(db.set_mcp_grant(u1, &c2.id, &bot1.id, true).unwrap());
        {
            let conn = db.conn().unwrap();
            conn.execute("DELETE FROM bot_profiles WHERE id=?1", params![bot1.id])
                .unwrap();
        }
        let grants_left: i64 = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM bot_connector_grants WHERE bot_id=?1",
                params![bot1.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(grants_left, 0, "删除 Bot 必须级联删除授权");

        // User deletion cascades connectors (after their Bots are gone).
        assert!(
            db.create_mcp_connector(u2, "other", "https://example.com/mcp", "none", None, false,)
                .is_ok()
        );
        {
            let conn = db.conn().unwrap();
            conn.execute("DELETE FROM bot_profiles WHERE user_id=?1", params![u2])
                .unwrap();
            conn.execute("DELETE FROM users WHERE id=?1", params![u2])
                .unwrap();
        }
        assert!(
            db.list_mcp_connectors(u2).unwrap().is_empty(),
            "删除用户必须级联删除连接器"
        );
        assert_eq!(
            db.list_mcp_connectors(u1).unwrap().len(),
            1,
            "删除其它用户不能影响自己的连接器"
        );
    }

    #[test]
    fn mcp_replace_tool_clears_allowed_when_read_only_degrades() {
        let db = db();
        let user_id = db.create_user("a", "h", false).unwrap();
        let connector = db
            .create_mcp_connector(
                user_id,
                "GitHub",
                "https://example.com/mcp",
                "none",
                None,
                false,
            )
            .unwrap();
        let tool = |name: &str, read_only: Option<bool>| {
            (
                name.to_string(),
                "description".to_string(),
                "{}".to_string(),
                read_only,
            )
        };

        // Both tools start read-only and are allowlisted.
        db.replace_mcp_connector_tools(
            user_id,
            &connector.id,
            &[
                tool("read_tool", Some(true)),
                tool("other_read", Some(true)),
            ],
        )
        .unwrap();
        assert!(
            db.set_mcp_tool_allowed(user_id, &connector.id, "read_tool", true)
                .unwrap()
        );
        assert!(
            db.set_mcp_tool_allowed(user_id, &connector.id, "other_read", true)
                .unwrap()
        );

        // Re-discovering the same read-only tools must keep `allowed`.
        db.replace_mcp_connector_tools(
            user_id,
            &connector.id,
            &[
                tool("read_tool", Some(true)),
                tool("other_read", Some(true)),
            ],
        )
        .unwrap();
        let tools = db.list_mcp_connector_tools(user_id, &connector.id).unwrap();
        assert!(
            tools.iter().all(|tool| tool.allowed),
            "只读同名工具必须保留 allowed"
        );

        // The server now annotates `read_tool` as writable: its old allowlist
        // entry must be cleared, while the still-read-only tool keeps its own.
        db.replace_mcp_connector_tools(
            user_id,
            &connector.id,
            &[
                tool("read_tool", Some(false)),
                tool("other_read", Some(true)),
            ],
        )
        .unwrap();
        let tools = db.list_mcp_connector_tools(user_id, &connector.id).unwrap();
        let read_tool = tools.iter().find(|tool| tool.name == "read_tool").unwrap();
        assert_eq!(read_tool.read_only, Some(false));
        assert!(!read_tool.allowed, "只读降级为可写入后必须清空 allowed");
        let other_read = tools.iter().find(|tool| tool.name == "other_read").unwrap();
        assert_eq!(other_read.read_only, Some(true));
        assert!(other_read.allowed, "仍为只读的同名工具必须保留 allowed");
        let summary = db.list_mcp_connectors(user_id).unwrap();
        assert_eq!(
            summary[0].allowed_count, 1,
            "allowed_count 不能残留已降级工具"
        );
    }

    // ---------------- 云电脑 ----------------

    fn create_test_computer(db: &Db, owner: i64, name: &str, slot: i64) -> ComputerRow {
        db.create_computer(
            owner,
            name,
            None,
            None,
            "process",
            &format!(":{}", 120 + slot),
            8800 + slot,
            6080 + slot,
            5900 + slot,
            None,
            "",
            Some(1024),
            Some(1.0),
            None,
        )
        .unwrap()
    }

    /// Session computer + automatic connector + Bot grant + two discovered
    /// tools; the connector is left `connected` so the Agent gate sees it.
    fn session_computer_fixture(
        db: &Db,
        owner: i64,
        bot_id: &str,
        session_id: &str,
        slot: i64,
    ) -> (ComputerRow, McpConnectorRow) {
        let computer = db
            .create_computer(
                owner,
                &format!("对话 · 测试 {slot}"),
                Some(bot_id),
                Some(session_id),
                "process",
                &format!(":{}", 120 + slot),
                8800 + slot,
                6080 + slot,
                5900 + slot,
                None,
                "",
                Some(1024),
                Some(1.0),
                None,
            )
            .unwrap();
        let connector = db
            .create_computer_connector(
                owner,
                &computer.id,
                &format!("云电脑：测试 {slot}"),
                &format!("http://127.0.0.1:{}/mcp", 8800 + slot),
                b"ciphertext",
            )
            .unwrap();
        assert!(
            db.set_computer_connector(owner, &computer.id, &connector.id)
                .unwrap()
        );
        assert!(
            db.set_mcp_grant(owner, &connector.id, bot_id, true)
                .unwrap()
        );
        let tools: Vec<(String, String, String, Option<bool>)> = vec![
            (
                format!("read_{slot}"),
                "read".into(),
                "{}".into(),
                Some(true),
            ),
            (
                format!("write_{slot}"),
                "write".into(),
                "{}".into(),
                Some(false),
            ),
        ];
        assert!(
            db.replace_mcp_connector_tools_with_default(owner, &connector.id, &tools, true)
                .unwrap()
        );
        let mut row = db.get_mcp_connector(owner, &connector.id).unwrap().unwrap();
        row.enabled = true;
        row.status = "connected".into();
        row.last_error = None;
        row.last_checked_at = Some(1);
        db.update_mcp_connector(&row).unwrap();
        (computer, row)
    }

    #[test]
    fn session_computers_bypass_manual_quota_but_not_slot_limits() {
        let db = db();
        let user = db.create_user("session-quota", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        for slot in 0..4 {
            let session = db
                .create_agent_session_for_bot(user, &format!("会话 {slot}"), None, &bot.id)
                .unwrap();
            db.create_computer(
                user,
                &format!("对话 · {slot}"),
                Some(&bot.id),
                Some(&session.id),
                "process",
                &format!(":{}", 120 + slot),
                8800 + slot,
                6080 + slot,
                5900 + slot,
                None,
                "",
                None,
                None,
                None,
            )
            .unwrap();
        }
        // Four session computers do not consume any manual quota.
        for slot in 4..7 {
            create_test_computer(&db, user, &format!("手动 {slot}"), slot);
        }
        let error = db
            .create_computer(
                user,
                "手动第四台",
                None,
                None,
                "process",
                ":130",
                8810,
                6090,
                5910,
                None,
                "",
                None,
                None,
                None,
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("每个用户最多 3 台云电脑"),
            "手动配额仍然独立：{error}"
        );
        // The session path is still allowed after the manual quota is full,
        // as long as display/ports are free.
        let session = db
            .create_agent_session_for_bot(user, "再一台", None, &bot.id)
            .unwrap();
        db.create_computer(
            user,
            "对话 · 再一台",
            Some(&bot.id),
            Some(&session.id),
            "process",
            ":130",
            8810,
            6090,
            5910,
            None,
            "",
            None,
            None,
            None,
        )
        .unwrap();
        let duplicate_display = db
            .create_agent_session_for_bot(user, "冲突", None, &bot.id)
            .unwrap();
        assert!(
            db.create_computer(
                user,
                "对话 · 冲突",
                Some(&bot.id),
                Some(&duplicate_display.id),
                "process",
                ":130",
                8811,
                6091,
                5911,
                None,
                "",
                None,
                None,
                None,
            )
            .is_err(),
            "会话电脑也必须避开已占用的 display/端口"
        );
    }

    #[test]
    fn mcp_tools_are_isolated_by_session_and_hide_session_computers_without_one() {
        let db = db();
        let user = db.create_user("mcp-session", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        let s1 = db
            .create_agent_session_for_bot(user, "一", None, &bot.id)
            .unwrap();
        let s2 = db
            .create_agent_session_for_bot(user, "二", None, &bot.id)
            .unwrap();
        let (_, c1) = session_computer_fixture(&db, user, &bot.id, &s1.id, 0);
        let (_, c2) = session_computer_fixture(&db, user, &bot.id, &s2.id, 1);

        // Manual connector: always visible, even without a session.
        let manual = db
            .create_mcp_connector(
                user,
                "手动连接器",
                "https://example.com/mcp",
                "none",
                None,
                false,
            )
            .unwrap();
        db.replace_mcp_connector_tools(
            user,
            &manual.id,
            &[(
                "manual_read".into(),
                "manual".into(),
                "{}".into(),
                Some(true),
            )],
        )
        .unwrap();
        assert!(
            db.set_mcp_tool_allowed(user, &manual.id, "manual_read", true)
                .unwrap()
        );
        assert!(db.set_mcp_grant(user, &manual.id, &bot.id, true).unwrap());
        let mut manual_row = db.get_mcp_connector(user, &manual.id).unwrap().unwrap();
        manual_row.enabled = true;
        manual_row.status = "connected".into();
        db.update_mcp_connector(&manual_row).unwrap();

        let s1_tools = db
            .list_mcp_tools_for_bot_session(user, &bot.id, Some(&s1.id))
            .unwrap();
        let s1_ids: Vec<&str> = s1_tools.iter().map(|t| t.connector_id.as_str()).collect();
        assert!(s1_ids.contains(&c1.id.as_str()), "会话一必须看到自己的电脑");
        assert!(!s1_ids.contains(&c2.id.as_str()), "会话一不能看到会话二");
        assert!(s1_ids.contains(&manual.id.as_str()), "手动连接器始终可见");
        assert_eq!(s1_tools.len(), 3);
        assert!(
            s1_tools
                .iter()
                .filter(|t| t.connector_id == c1.id)
                .all(|t| t.read_only == Some(true) || t.read_only == Some(false)),
            "读写工具都要带风险注解"
        );

        let s2_tools = db
            .list_mcp_tools_for_bot_session(user, &bot.id, Some(&s2.id))
            .unwrap();
        let s2_ids: Vec<&str> = s2_tools.iter().map(|t| t.connector_id.as_str()).collect();
        assert!(s2_ids.contains(&c2.id.as_str()));
        assert!(!s2_ids.contains(&c1.id.as_str()));

        // External paths without a session see only manual connectors.
        let outside = db.list_mcp_tools_for_bot(user, &bot.id).unwrap();
        assert_eq!(outside.len(), 1, "无 session 时不能看到会话电脑工具");
        assert_eq!(outside[0].connector_id, manual.id);

        // Single-tool recheck uses the same session filter.
        assert!(
            db.get_mcp_tool_for_bot_session(user, &bot.id, &c1.id, "read_0", Some(&s1.id))
                .unwrap()
                .is_some()
        );
        assert!(
            db.get_mcp_tool_for_bot_session(user, &bot.id, &c1.id, "read_0", Some(&s2.id))
                .unwrap()
                .is_none(),
            "跨会话单工具复核必须失败"
        );
        assert!(
            db.get_mcp_tool_for_bot_session(user, &bot.id, &c1.id, "read_0", None)
                .unwrap()
                .is_none(),
            "无 session 不能复核会话电脑工具"
        );

        // Default-allowed discovery marks both read and write tools allowed;
        // per-call approval remains an Agent-layer decision.
        let all_tools = db.list_mcp_connector_tools(user, &c1.id).unwrap();
        assert_eq!(all_tools.len(), 2);
        assert!(
            all_tools.iter().all(|t| t.allowed),
            "会话电脑工具默认 allowed=1"
        );
    }

    #[test]
    fn computer_crud_quota_conflicts_and_owner_isolation() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let u2 = db.create_user("b", "h", false).unwrap();

        let c1 = create_test_computer(&db, u1, "one", 0);
        assert_eq!(c1.runtime, "process");
        assert_eq!(c1.status, "stopped");
        assert_eq!(db.list_computers(u1).unwrap().len(), 1);
        assert!(db.list_computers(u2).unwrap().is_empty());
        assert!(
            db.get_computer(u2, &c1.id).unwrap().is_none(),
            "跨用户按 id 读取必须为空"
        );

        // Partial update: name, limits, bot and clearing.
        let updated = db
            .update_computer(
                u1,
                &c1.id,
                Some("renamed"),
                Some(None),
                Some("example.com"),
                Some(None),
                Some(None),
            )
            .unwrap()
            .unwrap();
        assert_eq!(updated.name, "renamed");
        assert_eq!(updated.allowed_hosts, "example.com");
        assert!(updated.memory_mb.is_none());
        assert!(updated.cpus.is_none());
        assert!(
            db.update_computer(u2, &c1.id, Some("hijack"), None, None, None, None)
                .unwrap()
                .is_none(),
            "跨用户更新必须返回 None"
        );

        // Any duplicate slot (even for a stopped computer) is rejected.
        for (display, mcp, vnc, rfb) in [
            (":120", 8801, 6081, 5901),
            (":121", 8800, 6081, 5901),
            (":121", 8801, 6080, 5901),
            (":121", 8801, 6081, 5900),
        ] {
            let error = db
                .create_computer(
                    u2, "conflict", None, None, "process", display, mcp, vnc, rfb, None, "", None,
                    None, None,
                )
                .unwrap_err();
            assert!(
                error.to_string().contains("占用"),
                "重复槽位必须报占用：{error}"
            );
        }

        // Per-user quota: three computers, the fourth is rejected.
        create_test_computer(&db, u1, "two", 1);
        create_test_computer(&db, u1, "three", 2);
        let error = db
            .create_computer(
                u1, "four", None, None, "process", ":129", 8804, 6084, 5904, None, "", None, None,
                None,
            )
            .unwrap_err();
        assert!(
            error.to_string().contains("每个用户最多 3 台云电脑"),
            "{error}"
        );

        // Global quota: fill the machine to 8, the ninth is rejected.
        create_test_computer(&db, u2, "b1", 3);
        create_test_computer(&db, u2, "b2", 4);
        let u3 = db.create_user("c", "h", false).unwrap();
        create_test_computer(&db, u3, "c1", 5);
        create_test_computer(&db, u3, "c2", 6);
        create_test_computer(&db, u3, "c3", 7);
        let u4 = db.create_user("d", "h", false).unwrap();
        let error = db
            .create_computer(
                u4, "overflow", None, None, "process", ":140", 8820, 6100, 5980, None, "", None,
                None, None,
            )
            .unwrap_err();
        assert!(error.to_string().contains("整机最多 8 台云电脑"), "{error}");

        // Deleting releases the slots for a later create.
        assert!(
            !db.delete_computer(u2, &c1.id).unwrap(),
            "跨用户删除必须返回 false"
        );
        let b1 = db
            .list_computers(u2)
            .unwrap()
            .into_iter()
            .find(|row| row.name == "b1")
            .unwrap();
        assert!(db.delete_computer(u2, &b1.id).unwrap());
        let reused = db
            .create_computer(
                u4, "reuse", None, None, "process", ":123", 8803, 6083, 5903, None, "", None, None,
                None,
            )
            .unwrap();
        assert_eq!(reused.mcp_port, Some(8803));
        assert!(
            !db.delete_computer(u1, "missing").unwrap(),
            "不存在的 id 返回 false"
        );
    }

    #[test]
    fn computers_cascade_follow_foreign_keys() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(u1).unwrap();
        let computer = db
            .create_computer(
                u1,
                "cascade",
                Some(&bot.id),
                None,
                "process",
                ":130",
                8830,
                6130,
                5930,
                None,
                "",
                None,
                None,
                None,
            )
            .unwrap();
        let connector = db
            .create_computer_connector(
                u1,
                &computer.id,
                "云电脑：cascade",
                "http://127.0.0.1:8830/mcp",
                b"ciphertext",
            )
            .unwrap();
        assert!(
            db.set_computer_connector(u1, &computer.id, &connector.id)
                .unwrap()
        );
        // Deleting the connector clears computers.connector_id.
        assert!(db.delete_mcp_connector(u1, &connector.id).unwrap());
        let row = db.get_computer(u1, &computer.id).unwrap().unwrap();
        assert!(
            row.connector_id.is_none(),
            "删除连接器必须置空 connector_id"
        );

        // Deleting the user cascades computers.
        db.conn()
            .unwrap()
            .execute("DELETE FROM users WHERE id=?1", params![u1])
            .unwrap();
        assert!(db.get_computer(u1, &computer.id).unwrap().is_none());
    }

    #[test]
    fn computer_connector_hidden_from_manual_list_but_usable_by_id() {
        let db = db();
        let u1 = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(u1).unwrap();
        let computer = create_test_computer(&db, u1, "diag", 0);
        let connector = db
            .create_computer_connector(
                u1,
                &computer.id,
                "云电脑：diag",
                "http://127.0.0.1:8800/mcp",
                b"ciphertext",
            )
            .unwrap();
        db.set_computer_connector(u1, &computer.id, &connector.id)
            .unwrap();

        let all = db.list_mcp_connectors(u1).unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].owner_kind, "computer");
        assert!(
            db.list_manual_mcp_connectors(u1).unwrap().is_empty(),
            "computer 连接器不能出现在 manual 列表"
        );
        let by_id = db.get_mcp_connector(u1, &connector.id).unwrap().unwrap();
        assert_eq!(by_id.owner_kind, "computer");
        assert_eq!(by_id.owner_ref.as_deref(), Some(computer.id.as_str()));

        // A manual connector still shows up.
        let manual = db
            .create_mcp_connector(u1, "GitHub", "https://example.com/mcp", "none", None, false)
            .unwrap();
        assert_eq!(db.list_manual_mcp_connectors(u1).unwrap().len(), 1);
        assert_eq!(db.list_mcp_connectors(u1).unwrap().len(), 2);

        // Computer connectors participate in grants and the Agent tool gate
        // exactly like manual ones.
        assert!(db.set_mcp_grant(u1, &connector.id, &bot.id, true).unwrap());
        db.replace_mcp_connector_tools(
            u1,
            &connector.id,
            &[(
                "browser_open".into(),
                "open".into(),
                "{}".into(),
                Some(true),
            )],
        )
        .unwrap();
        let mut row = db.get_mcp_connector(u1, &connector.id).unwrap().unwrap();
        row.enabled = true;
        row.status = "connected".into();
        db.update_mcp_connector(&row).unwrap();
        assert!(
            db.set_mcp_tool_allowed(u1, &connector.id, "browser_open", true)
                .unwrap()
        );
        let tools = db.list_mcp_tools_for_bot(u1, &bot.id).unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].connector_id, connector.id);
        let _ = manual;
    }

    // ---------- ZAO-02：Bot 例行任务执行（v27） ----------

    fn routine_fixture(db: &Db, bot_id: &str, name: &str) -> BotRoutineRow {
        db.create_bot_routine(
            1,
            bot_id,
            name,
            "instruction",
            "host_inspect",
            "{}",
            Some("0 9 * * *"),
            true,
            Some(1_000),
            Some("Asia/Shanghai"),
            r#"{"revision":3}"#,
        )
        .unwrap()
        .unwrap()
    }

    fn bot_for_routines(db: &Db, tag: &str) -> String {
        db.create_user(tag, "h", false).unwrap();
        let bot = db.ensure_default_bot(1).unwrap();
        db.update_bot(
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
        .unwrap();
        bot.id
    }

    #[test]
    fn bot_routine_v27_database_check_constraints_are_enforced() {
        let db = db();
        let bot_id = bot_for_routines(&db, "constraints");
        let insert = |id: &str, status: &str, started: Option<i64>, finished: Option<i64>| {
            db.c().unwrap().execute(
                "INSERT INTO bot_routine_runs
                    (id,routine_id,bot_id,scheduled_at,started_at,finished_at,routine_name,
                     task_type,config_revision,policy_revision,execution_status,execution_kind,
                     delivery_status,error_code,report_json,playbook_run_id,created_at,updated_at)
                 VALUES (?1,'br_x',?2,100,?3,?4,'r','host_inspect',1,1,?5,'schedule',
                         'not_requested',NULL,'{}',NULL,1,1)",
                params![id, bot_id, started, finished, status],
            )
        };
        assert!(insert("bad-queued-start", "queued", Some(1), None).is_err());
        assert!(insert("bad-queued-finish", "queued", None, Some(1)).is_err());
        assert!(insert("bad-running", "running", None, None).is_err());
        assert!(insert("bad-ok-missing", "ok", Some(1), None).is_err());
        assert!(
            insert("bad-ok-order", "ok", Some(10), Some(9)).is_err(),
            "finished_at 不能早于 started_at"
        );
        assert!(insert("ok-row", "ok", Some(1), Some(1)).is_ok());
        // 终态不能无 WHERE 改写：finish helper 的 from_status 条件必须生效。
        let outcome = db
            .finish_bot_routine_run("ok-row", "running", "failed", None, "{}", None, 100)
            .unwrap();
        assert_eq!(outcome, RoutineFinishOutcome::Conflict);
    }

    #[test]
    fn bot_routine_claim_is_atomic_and_advances_once() {
        let db = db();
        let bot_id = bot_for_routines(&db, "claim");
        let routine = routine_fixture(&db, &bot_id, "claim");
        let first = db
            .claim_scheduled_bot_routine(
                "brr_a",
                &routine.id,
                1_000,
                2_000,
                routine.config_revision,
                Some("Asia/Shanghai"),
                1_100,
            )
            .unwrap();
        assert!(matches!(first, RoutineClaimOutcome::Claimed(_)));
        let after = db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert_eq!(after.next_run_at, Some(2_000));
        assert_eq!(after.last_status.as_deref(), Some("queued"));
        // 同一 occurrence 的第二次 claim：next 已推进或已有 active 回执。
        let second = db
            .claim_scheduled_bot_routine(
                "brr_b",
                &routine.id,
                1_000,
                2_000,
                routine.config_revision,
                Some("Asia/Shanghai"),
                1_100,
            )
            .unwrap();
        assert!(matches!(
            second,
            RoutineClaimOutcome::Stale | RoutineClaimOutcome::Duplicate
        ));
        assert_eq!(
            db.list_bot_routine_runs(1, &bot_id, &routine.id, 10, None)
                .unwrap()
                .len(),
            1,
            "同一 occurrence 只能有一条回执"
        );
    }

    #[test]
    fn bot_routine_concurrent_claims_only_one_wins() {
        let path = temp_db("v27-concurrent-claim");
        remove_db_files(&path);
        let (bot_id, routine_id) = {
            let db = Db::open(&path).unwrap();
            let bot_id = bot_for_routines(&db, "concurrent");
            let routine = routine_fixture(&db, &bot_id, "concurrent");
            (bot_id, routine.id)
        };
        let mut handles = Vec::new();
        for index in 0..2 {
            let path = path.clone();
            let routine_id = routine_id.clone();
            handles.push(std::thread::spawn(move || {
                let db = Db::open(&path).unwrap();
                db.claim_scheduled_bot_routine(
                    &format!("brr_concurrent_{index}"),
                    &routine_id,
                    1_000,
                    2_000,
                    1,
                    Some("Asia/Shanghai"),
                    1_100,
                )
                .unwrap()
            }));
        }
        let outcomes: Vec<RoutineClaimOutcome> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        let claimed = outcomes
            .iter()
            .filter(|o| matches!(o, RoutineClaimOutcome::Claimed(_)))
            .count();
        assert_eq!(claimed, 1, "并发 claim 只能有一个成功：{outcomes:?}");
        let db = Db::open(&path).unwrap();
        assert_eq!(
            db.list_bot_routine_runs(1, &bot_id, &routine_id, 10, None)
                .unwrap()
                .len(),
            1
        );
        let routine = db.get_bot_routine_by_id(&routine_id).unwrap().unwrap();
        assert_eq!(routine.next_run_at, Some(2_000), "next 只推进一次");
        remove_db_files(&path);
    }

    #[test]
    fn bot_routine_state_machine_and_recovery_are_conditional() {
        let db = db();
        let bot_id = bot_for_routines(&db, "transitions");
        let routine = routine_fixture(&db, &bot_id, "transitions");
        let claimed = db
            .claim_scheduled_bot_routine(
                "brr_t",
                &routine.id,
                1_000,
                2_000,
                1,
                Some("Asia/Shanghai"),
                1_100,
            )
            .unwrap();
        assert!(matches!(claimed, RoutineClaimOutcome::Claimed(_)));
        let running = db.start_bot_routine_run("brr_t", 1_101).unwrap().unwrap();
        assert_eq!(running.execution_status, "running");
        assert_eq!(running.started_at, Some(1_101));
        assert_eq!(
            running.finished_at, None,
            "running 的 finished_at 必须为 NULL"
        );
        let done = db
            .finish_bot_routine_run("brr_t", "running", "ok", None, "{}", None, 1_102)
            .unwrap();
        let RoutineFinishOutcome::Finished(done) = done else {
            panic!("应当终态成功");
        };
        assert_eq!(done.finished_at, Some(1_102));
        // 终态回退/重复改写必须被拒绝。
        assert_eq!(
            db.finish_bot_routine_run("brr_t", "running", "failed", None, "{}", None, 1_103)
                .unwrap(),
            RoutineFinishOutcome::Conflict
        );
        assert_eq!(
            db.start_bot_routine_run("brr_t", 1_104).unwrap(),
            None,
            "running 不能再次开始"
        );

        // 重启恢复：queued 补 started=finished=恢复时间；running 保留原 started。
        let routine2 = routine_fixture(&db, &bot_id, "recover");
        db.claim_scheduled_bot_routine(
            "brr_q",
            &routine2.id,
            1_000,
            2_000,
            1,
            Some("Asia/Shanghai"),
            1_100,
        )
        .unwrap();
        let routine3 = routine_fixture(&db, &bot_id, "recover-running");
        db.claim_scheduled_bot_routine(
            "brr_r",
            &routine3.id,
            1_000,
            2_000,
            1,
            Some("Asia/Shanghai"),
            1_100,
        )
        .unwrap();
        db.start_bot_routine_run("brr_r", 1_050).unwrap();
        let (queued, interrupted, interrupted_runs) = db.recover_orphan_bot_routine_runs().unwrap();
        assert_eq!((queued, interrupted), (1, 1));
        assert_eq!(interrupted_runs.len(), 2, "恢复必须返回本次中断的回执");
        let rows = db
            .list_bot_routine_runs(1, &bot_id, &routine2.id, 10, None)
            .unwrap();
        assert_eq!(rows[0].execution_status, "interrupted");
        assert_eq!(rows[0].error_code.as_deref(), Some("interrupted"));
        assert_eq!(rows[0].started_at, rows[0].finished_at);
        assert!(rows[0].started_at.unwrap() > 1_100);
        let rows = db
            .list_bot_routine_runs(1, &bot_id, &routine3.id, 10, None)
            .unwrap();
        assert_eq!(rows[0].execution_status, "interrupted");
        assert_eq!(rows[0].started_at, Some(1_050), "running 保留原 started_at");
        assert!(rows[0].finished_at.unwrap() >= 1_050);
    }

    #[test]
    fn bot_routine_skip_advance_disable_and_prune() {
        let db = db();
        let bot_id = bot_for_routines(&db, "skip");
        let routine = routine_fixture(&db, &bot_id, "skip");
        let skipped = db
            .skip_scheduled_bot_routine(
                "brr_skip",
                &routine.id,
                1_000,
                Some(2_000),
                Some("Asia/Shanghai"),
                None,
                "late",
                false,
                1_500,
            )
            .unwrap()
            .expect("跳过硬具");
        assert_eq!(skipped.execution_status, "skipped");
        assert_eq!(skipped.started_at, None);
        assert_eq!(skipped.finished_at, None, "skipped 两个时间都必须为 NULL");
        let after = db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert!(after.enabled);
        assert_eq!(after.next_run_at, Some(2_000));
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert_eq!(
            after.last_run_at,
            Some(1_500),
            "skip 路径必须像 finish_skipped 一样更新 last_run_at"
        );

        let routine2 = routine_fixture(&db, &bot_id, "disable");
        db.skip_scheduled_bot_routine(
            "brr_disable",
            &routine2.id,
            1_000,
            None,
            Some("Asia/Shanghai"),
            None,
            "invalid_params",
            true,
            1_500,
        )
        .unwrap()
        .expect("停用硬具");
        let after = db.get_bot_routine_by_id(&routine2.id).unwrap().unwrap();
        assert!(!after.enabled, "非法配置执行侧必须停用");
        assert_eq!(after.next_run_at, None);
        assert_eq!(after.config_revision, 2);

        // 过期清理：queued/running 永不删；ok/failed/interrupted 按 finished_at，
        // skipped 按 updated_at。
        db.claim_scheduled_bot_routine(
            "brr_active",
            &routine.id,
            2_000,
            3_000,
            1,
            Some("Asia/Shanghai"),
            9_000,
        )
        .unwrap();
        db.c()
            .unwrap()
            .execute(
                "UPDATE bot_routine_runs SET updated_at=100 WHERE id='brr_skip'",
                [],
            )
            .unwrap();
        assert_eq!(db.prune_bot_routine_runs(1_000).unwrap(), 1);
        let ids: Vec<String> = db
            .list_bot_routine_runs(1, &bot_id, &routine.id, 10, None)
            .unwrap()
            .into_iter()
            .map(|run| run.id)
            .collect();
        assert!(
            ids.contains(&"brr_active".to_string()),
            "active 回执不能被清理"
        );
        assert!(!ids.contains(&"brr_skip".to_string()));
    }

    #[test]
    fn bot_routine_manual_claim_is_same_second_idempotent_and_keeps_next() {
        let db = db();
        let bot_id = bot_for_routines(&db, "manual");
        let routine = routine_fixture(&db, &bot_id, "manual");
        let next_before = routine.next_run_at;
        let first = db
            .claim_manual_bot_routine("brr_m1", &routine.id, 5_000, 5_000)
            .unwrap();
        assert!(matches!(first, ManualRoutineClaimOutcome::Claimed(_)));
        let second = db
            .claim_manual_bot_routine("brr_m2", &routine.id, 5_000, 5_000)
            .unwrap();
        assert_eq!(second, ManualRoutineClaimOutcome::Active);
        let after = db.get_bot_routine_by_id(&routine.id).unwrap().unwrap();
        assert_eq!(
            after.next_run_at, next_before,
            "手动执行不能修改 next_run_at"
        );
        assert_eq!(
            db.list_bot_routine_runs(1, &bot_id, &routine.id, 10, None)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn bot_routine_policy_snapshot_revision_lives_in_json() {
        assert_eq!(policy_revision_in_snapshot("{}"), 1);
        assert_eq!(policy_revision_in_snapshot(r#"{"revision":7}"#), 7);
        assert_eq!(policy_revision_in_snapshot("not json"), 1);
    }

    // ---------- ZAO-NOTIFY-01：例行任务通知（v31） ----------

    #[test]
    fn routine_notify_config_is_owner_scoped_and_tracks_last_delivery() {
        let db = db();
        let bot_id = bot_for_routines(&db, "notify-config");
        let routine = routine_fixture(&db, &bot_id, "notify-config");
        let initial = db
            .get_bot_routine_notification(1, &bot_id, &routine.id)
            .unwrap()
            .expect("归属正确时必须有配置");
        assert!(!initial.enabled);
        assert!(initial.webhook_enc.is_none());
        assert!(initial.on_success && initial.on_failure);
        assert!(!initial.on_skipped);
        assert!(initial.last_status.is_none());

        assert!(
            db.update_bot_routine_notification(
                1,
                &bot_id,
                &routine.id,
                true,
                Some("deadbeef"),
                false,
                true,
                true,
            )
            .unwrap()
        );
        let updated = db
            .get_bot_routine_notification(1, &bot_id, &routine.id)
            .unwrap()
            .unwrap();
        assert!(updated.enabled);
        assert_eq!(updated.webhook_enc.as_deref(), Some("deadbeef"));
        assert!(!updated.on_success);
        assert!(updated.on_failure && updated.on_skipped);

        // 跨用户/跨 Bot 不能读也不能写。
        let other = db.create_user("notify-other", "h", false).unwrap();
        assert!(
            db.get_bot_routine_notification(other, &bot_id, &routine.id)
                .unwrap()
                .is_none()
        );
        assert!(
            !db.update_bot_routine_notification(
                other,
                &bot_id,
                &routine.id,
                false,
                None,
                true,
                true,
                false,
            )
            .unwrap()
        );
        assert!(
            db.get_bot_routine_notification(1, "bot_missing", &routine.id)
                .unwrap()
                .is_none()
        );

        // 最近一次投递摘要来自 delivery_attempted_at 最新的回执。
        let claimed = db
            .claim_manual_bot_routine("brr_notify_cfg", &routine.id, 5_000, 5_000)
            .unwrap();
        assert!(matches!(claimed, ManualRoutineClaimOutcome::Claimed(_)));
        db.start_bot_routine_run("brr_notify_cfg", 5_001).unwrap();
        db.finish_bot_routine_run(
            "brr_notify_cfg",
            "running",
            "ok",
            None,
            r#"{"schema_version":1}"#,
            None,
            5_002,
        )
        .unwrap();
        assert!(
            db.mark_bot_routine_run_delivery_pending("brr_notify_cfg", 5_003)
                .unwrap()
        );
        assert!(
            db.finish_bot_routine_run_delivery("brr_notify_cfg", "failed", Some("HTTP 500"), 5_004)
                .unwrap()
        );
        let after = db
            .get_bot_routine_notification(1, &bot_id, &routine.id)
            .unwrap()
            .unwrap();
        assert_eq!(after.last_status.as_deref(), Some("failed"));
        assert_eq!(after.last_error.as_deref(), Some("HTTP 500"));
    }

    #[test]
    fn routine_notify_delivery_updates_are_at_most_once_and_bounded() {
        let db = db();
        let bot_id = bot_for_routines(&db, "notify-delivery");
        let routine = routine_fixture(&db, &bot_id, "notify-delivery");
        let claimed = db
            .claim_manual_bot_routine("brr_notify_once", &routine.id, 7_000, 7_000)
            .unwrap();
        assert!(matches!(claimed, ManualRoutineClaimOutcome::Claimed(_)));
        db.start_bot_routine_run("brr_notify_once", 7_001).unwrap();
        db.finish_bot_routine_run(
            "brr_notify_once",
            "running",
            "ok",
            None,
            r#"{"schema_version":1,"keep":true}"#,
            None,
            7_002,
        )
        .unwrap();

        assert!(
            db.mark_bot_routine_run_delivery_pending("brr_notify_once", 7_003)
                .unwrap()
        );
        assert!(
            !db.mark_bot_routine_run_delivery_pending("brr_notify_once", 7_004)
                .unwrap(),
            "同一回执不能重复进入 pending"
        );
        assert!(
            db.finish_bot_routine_run_delivery("brr_notify_once", "sent", None, 7_005)
                .unwrap()
        );
        assert!(
            !db.finish_bot_routine_run_delivery("brr_notify_once", "failed", Some("x"), 7_006)
                .unwrap(),
            "非 pending 不能改写投递结果"
        );
        assert!(
            db.finish_bot_routine_run_delivery("brr_notify_once", "pending", None, 7_007)
                .unwrap_err()
                .to_string()
                .contains("非法的通知投递状态 `pending`")
        );

        let run = db
            .list_bot_routine_runs(1, &bot_id, &routine.id, 10, None)
            .unwrap()
            .remove(0);
        assert_eq!(run.execution_status, "ok", "投递不能改执行状态");
        assert_eq!(run.report_json, r#"{"schema_version":1,"keep":true}"#);
        assert_eq!(run.delivery_status, "sent");
        assert_eq!(run.delivery_attempted_at, Some(7_005));

        // 第二个回执：失败摘要超过 300 字符时必须被 DB 层截断。
        let claimed = db
            .claim_manual_bot_routine("brr_notify_long", &routine.id, 7_100, 7_100)
            .unwrap();
        assert!(matches!(claimed, ManualRoutineClaimOutcome::Claimed(_)));
        db.start_bot_routine_run("brr_notify_long", 7_101).unwrap();
        db.finish_bot_routine_run("brr_notify_long", "running", "ok", None, "{}", None, 7_102)
            .unwrap();
        assert!(
            db.mark_bot_routine_run_delivery_pending("brr_notify_long", 7_103)
                .unwrap()
        );
        let long_error = "x".repeat(400);
        assert!(
            db.finish_bot_routine_run_delivery(
                "brr_notify_long",
                "failed",
                Some(&long_error),
                7_104
            )
            .unwrap()
        );
        let failed = db
            .list_bot_routine_runs(1, &bot_id, &routine.id, 10, None)
            .unwrap()
            .into_iter()
            .find(|r| r.id == "brr_notify_long")
            .unwrap();
        assert_eq!(failed.delivery_status, "failed");
        assert_eq!(
            failed.delivery_error.as_deref().unwrap().chars().count(),
            300
        );
    }

    // ---------- v28 / 第一方客户端设备（ZAO-03A） ----------

    const CLIENT_INSTALL: &str = "9f8e7d6c-5b4a-3210-9f8e-7d6c5b4a3210";
    const CLIENT_INSTALL_2: &str = "0a1b2c3d-4e5f-6789-abcd-ef0123456789";

    fn client_pairing(db: &Db, name: &str, now: i64) -> (i64, String, String) {
        let uid = db
            .create_user(name, &auth::hash_password("x12345678").unwrap(), false)
            .unwrap();
        let code = format!("code-{name}");
        let pairing_id = format!("pair_{name}");
        db.create_client_pairing(
            &pairing_id,
            uid,
            "办公 Mac",
            &auth::hash_token(&code),
            now,
            now + 600,
        )
        .unwrap();
        (uid, pairing_id, code)
    }

    fn client_claim(
        db: &Db,
        pairing_id: &str,
        code: &str,
        secret: &str,
        install: &str,
        now: i64,
    ) -> ClientPairingClaimOutcome {
        db.claim_client_pairing(
            pairing_id,
            &auth::hash_token(code),
            now,
            "127.0.0.1",
            &format!("dev_{pairing_id}"),
            &auth::hash_token(secret),
            install,
            &[7u8; 32],
            "办公 Mac",
            "desktop",
            "1.0.0",
            "sha256:test",
        )
        .unwrap()
    }

    fn client_tokens(now: i64) -> (NewClientDeviceToken, NewClientDeviceToken) {
        (
            NewClientDeviceToken {
                id: format!("tok_at_{now}"),
                token_hash: auth::hash_token(&format!("zao_at_test_{now}")),
                kind: "access".into(),
                scopes_json: "[\"bot.chat\"]".into(),
                issued_at: now,
                expires_at: now + 900,
            },
            NewClientDeviceToken {
                id: format!("tok_rt_{now}"),
                token_hash: auth::hash_token(&format!("zao_rt_test_{now}")),
                kind: "refresh".into(),
                scopes_json: "[\"bot.chat\"]".into(),
                issued_at: now,
                expires_at: now + CLIENT_REFRESH_MAX_LIFETIME_SECS,
            },
        )
    }

    fn client_exchange(
        db: &Db,
        uid: i64,
        pairing_id: &str,
        secret: &str,
        install: &str,
        now: i64,
    ) -> ClientPairingExchangeOutcome {
        let (access, refresh) = client_tokens(now);
        db.approve_client_pairing(uid, pairing_id, now, "challenge-1", now + 300)
            .unwrap();
        let _ = install;
        db.exchange_client_pairing(
            pairing_id,
            &auth::hash_token(secret),
            "challenge-1",
            now + 1,
            "127.0.0.1",
            &format!("family_{pairing_id}"),
            &access,
            &refresh,
            |pk, message| {
                pk == [7u8; 32]
                    && message == format!("ZAO-DEVICE-EXCHANGE\n{pairing_id}\nchallenge-1")
            },
        )
        .unwrap()
    }

    #[test]
    fn client_pairing_claim_creates_pending_device_and_is_single_use() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "claim", 1_000);
        let outcome = client_claim(&db, &pairing_id, &code, "secret-1", CLIENT_INSTALL, 1_100);
        let ClientPairingClaimOutcome::Claimed(row) = outcome else {
            panic!("claim 应当成功：{outcome:?}");
        };
        assert_eq!(row.status, "claimed");
        assert!(row.claim_secret_hash.is_some());
        assert_eq!(row.claim_attempts, 1);
        assert!(row.device_id.is_some());

        let devices = db.list_client_devices(uid).unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].status, "pending");
        assert_eq!(
            devices[0].approved_at, 1_100,
            "pending device 记录 claim 时间"
        );
        assert_eq!(devices[0].public_key, vec![7u8; 32]);
        assert!(
            db.authenticate_client_access("anything", 1_100)
                .unwrap()
                .is_invalid()
        );

        // 第二次 claim 状态非法，且仍然消耗一次持久尝试计数。
        let again = client_claim(&db, &pairing_id, &code, "secret-1", CLIENT_INSTALL, 1_200);
        assert!(matches!(again, ClientPairingClaimOutcome::Invalid));
        let row = db.get_client_pairing(uid, &pairing_id).unwrap().unwrap();
        assert_eq!(row.status, "claimed");
        assert_eq!(row.claim_attempts, 2);
    }

    #[test]
    fn client_pairing_claim_attempts_are_persistent_and_capped() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "attempts", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        let secret_hash = auth::hash_token("s");
        // claim 成功已经计 1 次；再错 3 次到 4。
        for i in 0..3 {
            assert!(matches!(
                db.verify_client_pairing_secret(&pairing_id, &auth::hash_token("wrong"), 1_200 + i)
                    .unwrap(),
                ClientPairingVerifyOutcome::Invalid
            ));
        }
        // 第 5 次错误仍返回 Invalid（计数到达上限），下一次必须限流。
        assert!(matches!(
            db.verify_client_pairing_secret(&pairing_id, &auth::hash_token("wrong"), 1_300)
                .unwrap(),
            ClientPairingVerifyOutcome::Invalid
        ));
        assert!(matches!(
            db.verify_client_pairing_secret(&pairing_id, &secret_hash, 1_301)
                .unwrap(),
            ClientPairingVerifyOutcome::RateLimited
        ));
        let row = db.get_client_pairing(uid, &pairing_id).unwrap().unwrap();
        assert_eq!(row.claim_attempts, 5);
        assert!(row.claim_secret_hash.is_some(), "限流不删除 pairing");
    }

    #[test]
    fn client_pairing_reject_expire_and_check_constraints() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "reject", 1_000);
        assert!(db.reject_client_pairing(uid, &pairing_id, 1_010).unwrap());
        assert!(!db.reject_client_pairing(uid, &pairing_id, 1_011).unwrap());
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s", CLIENT_INSTALL, 1_020),
            ClientPairingClaimOutcome::Invalid
        ));
        assert!(db.list_client_devices(uid).unwrap().is_empty());

        let (uid2, pairing2, _) = client_pairing(&db, "expire", 2_000);
        let expired = db.expire_client_pairings(None, 2_700).unwrap();
        assert_eq!(expired, vec![(pairing2.clone(), uid2)]);
        assert_eq!(
            db.get_client_pairing(uid2, &pairing2)
                .unwrap()
                .unwrap()
                .status,
            "expired"
        );
        assert!(matches!(
            client_claim(&db, &pairing2, "code-expire", "s2", CLIENT_INSTALL_2, 2_700),
            ClientPairingClaimOutcome::Invalid
        ));
        assert!(
            db.list_client_devices(uid2).unwrap().is_empty(),
            "claim 前过期不能产生 device"
        );

        // CHECK：claimed/approved/consumed 必须带对应的哈希列。
        for (idx, status) in ["claimed", "approved", "consumed"].iter().enumerate() {
            let err = db
                .c()
                .unwrap()
                .execute(
                    "INSERT INTO client_pairings
                        (id,user_id,name,code_hash,status,created_at,expires_at)
                     VALUES (?1,?2,'x',?3,?4,1,2)",
                    params![format!("bad_{status}"), uid, format!("hash_{idx}"), status],
                )
                .unwrap_err();
            assert!(err.to_string().contains("CHECK"), "{status}: {err}");
        }

        // CHECK：revoked device 必须有 revoked_at。
        let err = db
            .c()
            .unwrap()
            .execute(
                "INSERT INTO client_devices
                    (id,user_id,name,platform,client_version,install_id,public_key,
                     public_key_fingerprint,status,created_at,approved_at)
                 VALUES ('bad_dev',?1,'x','desktop','1.0.0','i',?2,'f','revoked',1,1)",
                params![uid, vec![0u8; 32]],
            )
            .unwrap_err();
        assert!(err.to_string().contains("CHECK"), "{err}");

        // CHECK：用过的 refresh 必须同时 revoked。
        db.c()
            .unwrap()
            .execute(
                "INSERT INTO client_devices
                    (id,user_id,name,platform,client_version,install_id,public_key,
                     public_key_fingerprint,status,created_at,approved_at)
                 VALUES ('dev_check',?1,'x','desktop','1.0.0','install-check',?2,'f','active',1,1)",
                params![uid, vec![1u8; 32]],
            )
            .unwrap();
        let err = db
            .c()
            .unwrap()
            .execute(
                "INSERT INTO client_device_tokens
                    (id,device_id,user_id,kind,token_hash,family_id,generation,
                     scopes_json,issued_at,expires_at,used_at)
                 VALUES ('bad_tok','dev_check',?1,'refresh','h','fam',0,'[]',1,2,1)",
                params![uid],
            )
            .unwrap_err();
        assert!(err.to_string().contains("CHECK"), "{err}");
    }

    #[test]
    fn client_pairing_exchange_activates_device_and_rejects_replay() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "exchange", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "secret-x", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        // 未批准的 exchange 失败且不消费。
        let (access, refresh) = client_tokens(1_150);
        let not_approved = db
            .exchange_client_pairing(
                &pairing_id,
                &auth::hash_token("secret-x"),
                "challenge-1",
                1_150,
                "127.0.0.1",
                "family-x",
                &access,
                &refresh,
                |_, _| true,
            )
            .unwrap();
        assert!(matches!(
            not_approved,
            ClientPairingExchangeOutcome::Invalid
        ));
        assert_eq!(
            db.get_client_pairing(uid, &pairing_id)
                .unwrap()
                .unwrap()
                .status,
            "claimed"
        );

        assert!(matches!(
            db.approve_client_pairing(uid, &pairing_id, 1_200, "challenge-1", 1_500)
                .unwrap(),
            ClientPairingApproveOutcome::Approved { .. }
        ));
        // 错误 secret / 错误 proof 都不消费 challenge。
        let wrong_secret = db
            .exchange_client_pairing(
                &pairing_id,
                &auth::hash_token("wrong"),
                "challenge-1",
                1_250,
                "127.0.0.1",
                "family-x",
                &access,
                &refresh,
                |_, _| true,
            )
            .unwrap();
        assert!(matches!(
            wrong_secret,
            ClientPairingExchangeOutcome::Invalid
        ));
        let wrong_proof = db
            .exchange_client_pairing(
                &pairing_id,
                &auth::hash_token("secret-x"),
                "challenge-1",
                1_251,
                "127.0.0.1",
                "family-x",
                &access,
                &refresh,
                |_, _| false,
            )
            .unwrap();
        assert!(matches!(wrong_proof, ClientPairingExchangeOutcome::Invalid));
        assert_eq!(
            db.get_client_pairing(uid, &pairing_id)
                .unwrap()
                .unwrap()
                .status,
            "approved",
            "失败不能消费 challenge"
        );

        let exchanged = db
            .exchange_client_pairing(
                &pairing_id,
                &auth::hash_token("secret-x"),
                "challenge-1",
                1_300,
                "127.0.0.1",
                "family-x",
                &access,
                &refresh,
                |pk, msg| {
                    pk == [7u8; 32]
                        && msg == format!("ZAO-DEVICE-EXCHANGE\n{pairing_id}\nchallenge-1")
                },
            )
            .unwrap();
        let ClientPairingExchangeOutcome::Exchanged { device_id } = exchanged else {
            panic!("exchange 应当成功：{exchanged:?}");
        };
        let pairing = db.get_client_pairing(uid, &pairing_id).unwrap().unwrap();
        assert_eq!(pairing.status, "consumed");
        assert!(pairing.consumed_at.is_some());
        assert!(
            pairing.exchange_challenge_hash.is_some(),
            "schema 的 consumed CHECK 要求保留 challenge 哈希"
        );
        let devices = db.list_client_devices(uid).unwrap();
        assert_eq!(devices[0].status, "active");
        assert_eq!(devices[0].id, device_id);

        let access_hash = access.token_hash.clone();
        let ClientAccessOutcome::Valid(identity) =
            db.authenticate_client_access(&access_hash, 1_400).unwrap()
        else {
            panic!("active 设备的 access token 必须有效");
        };
        assert_eq!(identity.user_id, uid);
        assert_eq!(identity.device_id, device_id);
        assert_eq!(identity.scopes, vec!["bot.chat".to_string()]);
        assert!(matches!(
            db.authenticate_client_access(&refresh.token_hash, 1_400)
                .unwrap(),
            ClientAccessOutcome::Invalid
        ));

        // 重放：consumed 后 exchange 失败。
        let (access2, refresh2) = client_tokens(1_500);
        let replay = db
            .exchange_client_pairing(
                &pairing_id,
                &auth::hash_token("secret-x"),
                "challenge-1",
                1_500,
                "127.0.0.1",
                "family-y",
                &access2,
                &refresh2,
                |_, _| true,
            )
            .unwrap();
        assert!(matches!(replay, ClientPairingExchangeOutcome::Invalid));

        // 撤销后 access 立即失效（每次都查库）。
        assert!(matches!(
            db.revoke_client_device(uid, &device_id, 1_600, "user_revoked")
                .unwrap(),
            ClientDeviceRevokeOutcome::Revoked
        ));
        assert!(matches!(
            db.authenticate_client_access(&access_hash, 1_601).unwrap(),
            ClientAccessOutcome::Revoked
        ));
        assert!(matches!(
            db.revoke_client_device(uid, &device_id, 1_602, "user_revoked")
                .unwrap(),
            ClientDeviceRevokeOutcome::AlreadyRevoked
        ));
    }

    #[test]
    fn client_refresh_rotates_detects_reuse_and_caps_family_lifetime() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "refresh", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s3", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        let now = 1_200;
        assert!(matches!(
            client_exchange(&db, uid, &pairing_id, "s3", CLIENT_INSTALL, now),
            ClientPairingExchangeOutcome::Exchanged { .. }
        ));
        let (access1, refresh1) = client_tokens(now);
        let device_id = db.list_client_devices(uid).unwrap()[0].id.clone();

        // 第一次轮换成功；新 refresh 到期不得超过 family 起点 + 90 天。
        let later = now + 10 * 24 * 3600;
        let (access2, refresh2) = client_tokens(later);
        let rotated = db
            .refresh_client_device_token(
                &refresh1.token_hash,
                later,
                "127.0.0.1",
                &access2,
                &refresh2,
            )
            .unwrap();
        let ClientRefreshOutcome::Rotated {
            device_id: rotated_device,
            refresh_expires_at,
        } = rotated
        else {
            panic!("第一次 refresh 必须成功：{rotated:?}");
        };
        assert_eq!(rotated_device, device_id);
        assert_eq!(
            refresh_expires_at,
            now + CLIENT_REFRESH_MAX_LIFETIME_SECS,
            "refresh 到期被 family 起点 + 90 天封顶"
        );
        assert!(matches!(
            db.authenticate_client_access(&access2.token_hash, later)
                .unwrap(),
            ClientAccessOutcome::Valid(_)
        ));

        // 旧 refresh 重用：整设备撤销，审计同事务提交。
        let reused = db
            .refresh_client_device_token(
                &refresh1.token_hash,
                later + 1,
                "127.0.0.1",
                &client_tokens(later + 1).0,
                &client_tokens(later + 1).1,
            )
            .unwrap();
        assert_eq!(reused, ClientRefreshOutcome::Reused);
        let device = db
            .list_client_devices(uid)
            .unwrap()
            .into_iter()
            .find(|d| d.id == device_id)
            .unwrap();
        assert_eq!(device.status, "revoked");
        assert_eq!(
            device.revoke_reason.as_deref(),
            Some("refresh_reuse_detected")
        );
        assert!(matches!(
            db.authenticate_client_access(&access2.token_hash, later + 2)
                .unwrap(),
            ClientAccessOutcome::Revoked
        ));
        let refresh_count: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM client_device_tokens
                 WHERE device_id=?1 AND revoked_at IS NULL",
                params![device_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(refresh_count, 0, "重用检测必须撤销全部 token");
        let reuse_audit: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action='device_refresh_reuse'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reuse_audit, 1, "重用撤销与审计必须同事务提交");
        let _ = access1;
    }

    #[test]
    fn client_refresh_concurrent_only_one_wins_and_revokes_family() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "concurrent", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s4", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert!(matches!(
            client_exchange(&db, uid, &pairing_id, "s4", CLIENT_INSTALL, 1_200),
            ClientPairingExchangeOutcome::Exchanged { .. }
        ));
        let (_, refresh1) = client_tokens(1_200);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for i in 0..2 {
            let db = db.clone();
            let barrier = barrier.clone();
            let hash = refresh1.token_hash.clone();
            handles.push(std::thread::spawn(move || {
                let (access, refresh) = client_tokens(2_000 + i);
                barrier.wait();
                db.refresh_client_device_token(&hash, 2_000, "127.0.0.1", &access, &refresh)
                    .unwrap()
            }));
        }
        let outcomes: Vec<ClientRefreshOutcome> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        let rotated = outcomes
            .iter()
            .filter(|o| matches!(o, ClientRefreshOutcome::Rotated { .. }))
            .count();
        let reused = outcomes
            .iter()
            .filter(|o| matches!(o, ClientRefreshOutcome::Reused))
            .count();
        assert_eq!(rotated, 1, "并发 refresh 只能有一个成功：{outcomes:?}");
        assert_eq!(reused, 1, "另一个必须按重用处理：{outcomes:?}");
        assert_eq!(db.list_client_devices(uid).unwrap()[0].status, "revoked");
    }

    #[test]
    fn client_revoke_user_devices_and_user_delete_cascade() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "cascade", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s5", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert!(matches!(
            client_exchange(&db, uid, &pairing_id, "s5", CLIENT_INSTALL, 1_200),
            ClientPairingExchangeOutcome::Exchanged { .. }
        ));
        let (access, _) = client_tokens(1_200);
        let changed = db
            .revoke_client_devices_for_user(uid, 1_300, "password_changed")
            .unwrap();
        assert_eq!(changed, 1);
        assert!(matches!(
            db.authenticate_client_access(&access.token_hash, 1_301)
                .unwrap(),
            ClientAccessOutcome::Revoked
        ));
        assert!(matches!(
            db.revoke_client_device_by_token(&access.token_hash, 1_302)
                .unwrap(),
            ClientDeviceRevokeOutcome::AlreadyRevoked
        ));

        // 用户删除：device 与 token 通过外键 CASCADE 清零（先删默认 Bot）。
        db.c()
            .unwrap()
            .execute("DELETE FROM bot_profiles WHERE user_id=?1", params![uid])
            .unwrap();
        db.c()
            .unwrap()
            .execute("DELETE FROM users WHERE id=?1", params![uid])
            .unwrap();
        let devices: i64 = db
            .c()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM client_devices", [], |r| r.get(0))
            .unwrap();
        let tokens: i64 = db
            .c()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM client_device_tokens", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(devices, 0);
        assert_eq!(tokens, 0);
    }

    #[test]
    fn client_repair_after_revoke_requires_new_install_id() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "repair", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s6", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert!(matches!(
            client_exchange(&db, uid, &pairing_id, "s6", CLIENT_INSTALL, 1_200),
            ClientPairingExchangeOutcome::Exchanged { .. }
        ));
        let device_id = db.list_client_devices(uid).unwrap()[0].id.clone();
        db.revoke_client_device(uid, &device_id, 1_300, "user_revoked")
            .unwrap();

        db.create_client_pairing(
            "pair_same",
            uid,
            "Mac",
            &auth::hash_token("c2"),
            1_400,
            2_000,
        )
        .unwrap();
        assert!(matches!(
            client_claim(&db, "pair_same", "c2", "s7", CLIENT_INSTALL, 1_500),
            ClientPairingClaimOutcome::Invalid
        ));
        db.create_client_pairing(
            "pair_new",
            uid,
            "Mac",
            &auth::hash_token("c3"),
            1_600,
            2_200,
        )
        .unwrap();
        assert!(matches!(
            client_claim(&db, "pair_new", "c3", "s8", CLIENT_INSTALL_2, 1_700),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert_eq!(db.list_client_devices(uid).unwrap().len(), 2);
    }

    #[test]
    fn client_device_token_hashes_never_need_plaintext() {
        // token 表只存哈希列；这里用固定明文确认查询按整串 SHA-256 匹配。
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "hash", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s9", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert!(matches!(
            client_exchange(&db, uid, &pairing_id, "s9", CLIENT_INSTALL, 1_200),
            ClientPairingExchangeOutcome::Exchanged { .. }
        ));
        let (access, refresh) = client_tokens(1_200);
        for kind in ["access", "refresh"] {
            let stored: String = db
                .c()
                .unwrap()
                .query_row(
                    "SELECT token_hash FROM client_device_tokens WHERE kind=?1",
                    params![kind],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(stored.len(), 64, "只存 64 位 SHA-256 hex");
            assert!(!stored.starts_with("zao_"));
        }
        assert_ne!(access.token_hash, refresh.token_hash);
    }

    #[test]
    fn client_pending_device_cannot_authenticate_even_with_token_row() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "pending", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s10", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        let device_id = format!("dev_{pairing_id}");
        let token_hash = auth::hash_token("zao_at_forged");
        db.c()
            .unwrap()
            .execute(
                "INSERT INTO client_device_tokens
                    (id,device_id,user_id,kind,token_hash,family_id,generation,
                     scopes_json,issued_at,expires_at)
                 VALUES ('tok_forged',?1,?2,'access',?3,'fam',0,'[\"bot.chat\"]',100,9999999999)",
                params![device_id, uid, token_hash],
            )
            .unwrap();
        assert!(matches!(
            db.authenticate_client_access(&token_hash, 1_200).unwrap(),
            ClientAccessOutcome::Invalid
        ));
    }

    #[test]
    fn client_concurrent_exchange_only_one_succeeds() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "exchconc", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s11", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert!(matches!(
            db.approve_client_pairing(uid, &pairing_id, 1_150, "challenge-1", 1_450)
                .unwrap(),
            ClientPairingApproveOutcome::Approved { .. }
        ));
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for i in 0..2 {
            let db = db.clone();
            let barrier = barrier.clone();
            let pid = pairing_id.clone();
            let secret_hash = auth::hash_token("s11");
            handles.push(std::thread::spawn(move || {
                let (access, refresh) = client_tokens(1_400 + i);
                barrier.wait();
                db.exchange_client_pairing(
                    &pid,
                    &secret_hash,
                    "challenge-1",
                    1_400,
                    "127.0.0.1",
                    &format!("family_conc_{i}"),
                    &access,
                    &refresh,
                    |_, _| true,
                )
                .unwrap()
            }));
        }
        let outcomes: Vec<ClientPairingExchangeOutcome> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        let successes = outcomes
            .iter()
            .filter(|o| matches!(o, ClientPairingExchangeOutcome::Exchanged { .. }))
            .count();
        let invalid = outcomes
            .iter()
            .filter(|o| matches!(o, ClientPairingExchangeOutcome::Invalid))
            .count();
        assert_eq!(successes, 1, "并发 exchange 只能一个成功：{outcomes:?}");
        assert_eq!(invalid, 1, "另一个必须失败：{outcomes:?}");
        let tokens: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM client_device_tokens WHERE device_id=?1",
                params![format!("dev_{pairing_id}")],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tokens, 2, "只能签发一对 token");
        assert_eq!(db.list_client_devices(uid).unwrap()[0].status, "active");
    }

    #[test]
    fn client_exchange_attempt_limit_is_persistent() {
        let db = db();
        let (uid, pairing_id, code) = client_pairing(&db, "exchlimit", 1_000);
        assert!(matches!(
            client_claim(&db, &pairing_id, &code, "s12", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        assert!(matches!(
            db.approve_client_pairing(uid, &pairing_id, 1_150, "challenge-1", 1_450)
                .unwrap(),
            ClientPairingApproveOutcome::Approved { .. }
        ));
        let (access, refresh) = client_tokens(1_200);
        for _ in 0..5 {
            let outcome = db
                .exchange_client_pairing(
                    &pairing_id,
                    &auth::hash_token("wrong"),
                    "challenge-1",
                    1_200,
                    "127.0.0.1",
                    "family-limit",
                    &access,
                    &refresh,
                    |_, _| true,
                )
                .unwrap();
            assert!(matches!(outcome, ClientPairingExchangeOutcome::Invalid));
        }
        let row = db.get_client_pairing(uid, &pairing_id).unwrap().unwrap();
        assert_eq!(row.exchange_attempts, 5);
        assert_eq!(row.status, "approved", "失败不消费 challenge");
        let limited = db
            .exchange_client_pairing(
                &pairing_id,
                &auth::hash_token("s12"),
                "challenge-1",
                1_201,
                "127.0.0.1",
                "family-limit",
                &access,
                &refresh,
                |_, _| true,
            )
            .unwrap();
        assert_eq!(limited, ClientPairingExchangeOutcome::RateLimited);
        let tokens: i64 = db
            .c()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM client_device_tokens", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(tokens, 0, "限流后不得签发 token");
    }

    #[test]
    fn client_claim_reuses_abandoned_pending_device_for_same_install() {
        let db = db();
        let (uid, first, code1) = client_pairing(&db, "reuse1", 1_000);
        assert!(matches!(
            client_claim(&db, &first, &code1, "s13", CLIENT_INSTALL, 1_100),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        let device = db.list_client_devices(uid).unwrap();
        assert_eq!(device.len(), 1);
        let device_id = device[0].id.clone();
        assert!(db.reject_client_pairing(uid, &first, 1_150).unwrap());

        db.create_client_pairing(
            "pair_reuse2",
            uid,
            "Mac 2",
            &auth::hash_token("code2"),
            1_200,
            1_800,
        )
        .unwrap();
        assert!(matches!(
            client_claim(&db, "pair_reuse2", "code2", "s14", CLIENT_INSTALL, 1_300),
            ClientPairingClaimOutcome::Claimed(_)
        ));
        let devices = db.list_client_devices(uid).unwrap();
        assert_eq!(devices.len(), 1, "同一 install 必须继承 pending device");
        assert_eq!(devices[0].id, device_id);
        assert_eq!(devices[0].status, "pending");
        assert_eq!(db.list_client_devices(uid).unwrap()[0].name, "办公 Mac");
    }

    impl ClientAccessOutcome {
        fn is_invalid(&self) -> bool {
            matches!(self, ClientAccessOutcome::Invalid)
        }
    }
    // ---------- ZAO-03B：持久运行、事件、幂等与恢复 ----------

    fn client_user_bot(db: &Db, name: &str) -> (i64, BotProfileRow) {
        let uid = db
            .create_user(name, &auth::hash_password("pw12345678").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        (uid, bot)
    }

    fn client_create_req<'a>(
        uid: i64,
        bot_id: &'a str,
        content: &'a str,
        client_message_id: &'a str,
        key: &'a str,
        fingerprint: &'a str,
        now: i64,
    ) -> NewClientRunRequest<'a> {
        NewClientRunRequest {
            user_id: uid,
            bot_id,
            session_id: None,
            title: None,
            content,
            client_message_id,
            permission: "read",
            idempotency_key: key,
            request_fingerprint: fingerprint,
            device_id: None,
            attachments: &[],
            now,
        }
    }

    #[test]
    fn client_create_session_run_is_atomic_idempotent_and_separates_seqs() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "create");
        let req = client_create_req(uid, &bot.id, "检查磁盘", "cm_1", "idem-key-1", "fp1", 100);
        let ClientCreateSessionOutcome::Created {
            session,
            run,
            message_id,
            session_seq,
            replayed,
        } = db.create_client_session_run(&req).unwrap()
        else {
            panic!("首次创建必须成功");
        };
        assert!(!replayed);
        assert_eq!(session_seq, 1, "消息 seq 从 1 开始");
        assert_eq!(session.last_event_seq, 2, "事件 seq 独立从 1 开始");
        assert_eq!(run.last_event_seq, 2);
        assert!(message_id.starts_with("msg_"));
        assert!(run.id.starts_with("run_"));
        assert_eq!(run.status, "queued");
        assert_eq!(run.message_id, message_id);

        let page = db.client_run_events_page(uid, &run.id, 0, 500).unwrap();
        let ClientEventsOutcome::Page(page) = page else {
            panic!("事件页必须成功");
        };
        assert_eq!(page.events.len(), 2);
        assert_eq!(page.events[0].event_type, "run.queued");
        assert_eq!(page.events[0].seq, 1);
        assert!(page.events[0].id.starts_with("evt_"));
        assert_eq!(page.events[1].event_type, "message.user.created");
        assert_eq!(page.events[1].seq, 2);
        let data: serde_json::Value = serde_json::from_str(&page.events[1].payload_json).unwrap();
        assert_eq!(data["seq"], 1, "data.seq 是消息 seq，不是事件 seq");
        assert_eq!(data["message_id"], message_id);

        let messages = db
            .list_client_messages_page(uid, &session.id, 0, 200)
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].id, message_id);
        assert_eq!(messages[0].seq, 1);
        assert_eq!(messages[0].status, "committed");
        assert_eq!(messages[0].run_id.as_deref(), Some(run.id.as_str()));

        let replay = db.create_client_session_run(&req).unwrap();
        let ClientCreateSessionOutcome::Created {
            session: replay_session,
            run: replay_run,
            message_id: replay_message,
            replayed: replay_flag,
            ..
        } = replay
        else {
            panic!("重放必须成功");
        };
        assert!(replay_flag);
        assert_eq!(replay_session.id, session.id);
        assert_eq!(replay_run.id, run.id);
        assert_eq!(replay_message, message_id);
        let message_count: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM agent_messages WHERE session_id=?1",
                params![session.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(message_count, 1, "重放不得新建消息");
        let event_count: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM client_run_events WHERE run_id=?1",
                params![run.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(event_count, 2, "重放不得分配新事件 seq");

        let different = client_create_req(
            uid,
            &bot.id,
            "检查磁盘",
            "cm_1",
            "idem-key-1",
            "different",
            101,
        );
        assert_eq!(
            db.create_client_session_run(&different).unwrap(),
            ClientCreateSessionOutcome::IdempotencyConflict,
            "同 key 不同指纹必须冲突"
        );
    }

    #[test]
    fn client_send_replays_without_key_and_rejects_client_id_conflict() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "send");
        let session = db
            .create_agent_session_for_bot(uid, "发送", None, &bot.id)
            .unwrap();
        let first = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "第一条",
            client_message_id: "cm_a",
            permission: "read",
            idempotency_key: "send-key-1",
            request_fingerprint: "fp-send-1",
            device_id: None,
            attachments: &[],
            now: 200,
        };
        let ClientSendOutcome::Created {
            run,
            session_seq,
            replayed,
        } = db.send_client_message_run(&first).unwrap()
        else {
            panic!("首次发送必须成功");
        };
        assert!(!replayed);
        assert_eq!(session_seq, 1);

        let replay = db.send_client_message_run(&first).unwrap();
        let ClientSendOutcome::Created {
            run: replay_run,
            session_seq: replay_seq,
            replayed,
        } = replay
        else {
            panic!("同 key 重放必须成功");
        };
        assert!(replayed);
        assert_eq!(replay_run.id, run.id);
        assert_eq!(replay_seq, 1);

        // Lost key, same client_message_id + body: recover from the message id.
        let mut recovered = first.clone();
        recovered.idempotency_key = "send-key-2";
        let recovered = db.send_client_message_run(&recovered).unwrap();
        let ClientSendOutcome::Created {
            run: recovered_run,
            replayed: recovered_flag,
            ..
        } = recovered
        else {
            panic!("client_message_id 恢复必须成功");
        };
        assert!(recovered_flag);
        assert_eq!(recovered_run.id, run.id);

        // Same client_message_id with different content must conflict, even
        // with a new idempotency key.
        let mut conflict = first.clone();
        conflict.idempotency_key = "send-key-3";
        conflict.request_fingerprint = "fp-other";
        conflict.content = "不同内容";
        assert_eq!(
            db.send_client_message_run(&conflict).unwrap(),
            ClientSendOutcome::ClientMessageConflict
        );

        // A second distinct message while run 1 is active is rejected.
        let second = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "第二条",
            client_message_id: "cm_b",
            permission: "read",
            idempotency_key: "send-key-4",
            request_fingerprint: "fp-send-2",
            device_id: None,
            attachments: &[],
            now: 201,
        };
        assert_eq!(
            db.send_client_message_run(&second).unwrap(),
            ClientSendOutcome::SessionRunActive {
                active_run_id: run.id.clone()
            }
        );
    }

    #[test]
    fn client_finalize_completed_releases_lock_and_writes_terminal_events() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "finalize");
        let req = client_create_req(uid, &bot.id, "你好", "cm_f", "final-key", "fp-f", 300);
        let ClientCreateSessionOutcome::Created { session, run, .. } =
            db.create_client_session_run(&req).unwrap()
        else {
            panic!("创建失败");
        };
        assert!(
            db.client_session_active_run_id(&session.id)
                .unwrap()
                .is_some()
        );

        let finished = db
            .finalize_client_run(
                &run.id,
                ClientTerminal::Completed {
                    content: "答案".into(),
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(finished.status, "completed");
        assert!(finished.finished_at.is_some());
        assert_eq!(finished.last_event_seq, 4);
        assert!(
            db.client_session_active_run_id(&session.id)
                .unwrap()
                .is_none(),
            "终态事务必须释放锁"
        );

        let page = db.client_run_events_page(uid, &run.id, 0, 500).unwrap();
        let ClientEventsOutcome::Page(page) = page else {
            panic!("事件页失败");
        };
        let types: Vec<&str> = page.events.iter().map(|e| e.event_type.as_str()).collect();
        assert_eq!(
            types,
            vec![
                "run.queued",
                "message.user.created",
                "message.finalized",
                "run.completed"
            ]
        );
        let messages = db
            .list_client_messages_page(uid, &session.id, 0, 200)
            .unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[1].role, "assistant");
        assert_eq!(messages[1].id, client_assistant_message_id(&run.id));
        assert_eq!(messages[1].status, "committed");
        assert_eq!(messages[1].content, "答案");

        let again = db
            .finalize_client_run(
                &run.id,
                ClientTerminal::Completed {
                    content: "重复".into(),
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(again.last_event_seq, 4, "重复终态不得追加事件");
        let count: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM agent_messages WHERE session_id=?1 AND role='assistant'",
                params![session.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn client_cancel_intent_is_persisted_and_stops_a_queued_run() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "cancel");
        let req = client_create_req(uid, &bot.id, "停止", "cm_c", "cancel-key", "fp-c", 400);
        let ClientCreateSessionOutcome::Created { session, run, .. } =
            db.create_client_session_run(&req).unwrap()
        else {
            panic!("创建失败");
        };
        let ClientCancelOutcome::Requested(requested) = db
            .request_client_run_cancel(uid, &run.id, Some("用户停止"))
            .unwrap()
        else {
            panic!("running 之前必须能写取消意图");
        };
        assert_eq!(requested.status, "cancel_requested");
        assert!(requested.cancel_requested_at.is_some());
        let ClientCancelOutcome::AlreadyRequested(_) =
            db.request_client_run_cancel(uid, &run.id, None).unwrap()
        else {
            panic!("重复取消必须幂等");
        };
        assert!(
            db.client_session_active_run_id(&session.id)
                .unwrap()
                .is_some()
        );

        let ClientRunStartOutcome::Cancelled(cancelled) =
            db.mark_client_run_started(&run.id).unwrap()
        else {
            panic!("queued 取消不得进入 running");
        };
        assert_eq!(cancelled.status, "cancelled");
        assert_eq!(cancelled.started_at, None, "从未进入 running");
        assert!(
            db.client_session_active_run_id(&session.id)
                .unwrap()
                .is_none()
        );
        let messages = db
            .list_client_messages_page(uid, &session.id, 0, 200)
            .unwrap();
        assert_eq!(messages.len(), 2, "取消也要有权威最终消息映射");
        assert_eq!(messages[1].status, "cancelled");
        let page = db.client_run_events_page(uid, &run.id, 0, 500).unwrap();
        let ClientEventsOutcome::Page(page) = page else {
            panic!("事件页失败");
        };
        assert_eq!(page.events.last().unwrap().event_type, "run.cancelled");
        assert!(
            page.events
                .iter()
                .any(|e| e.event_type == "run.cancel_requested")
        );
    }

    #[test]
    fn client_recover_orphan_runs_cancels_queued_interrupts_running_and_clears_locks() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "recover");
        let q = client_create_req(uid, &bot.id, "排队", "cm_q", "recover-key-1", "fp-q", 500);
        let ClientCreateSessionOutcome::Created {
            session: queued_session,
            run: queued_run,
            ..
        } = db.create_client_session_run(&q).unwrap()
        else {
            panic!("queued 创建失败");
        };
        let r = client_create_req(uid, &bot.id, "运行", "cm_r", "recover-key-2", "fp-r", 501);
        let ClientCreateSessionOutcome::Created {
            run: running_run, ..
        } = db.create_client_session_run(&r).unwrap()
        else {
            panic!("running 创建失败");
        };
        assert!(matches!(
            db.mark_client_run_started(&running_run.id).unwrap(),
            ClientRunStartOutcome::Started(_)
        ));

        // A leftover old-Web lock on a third session must also be cleared.
        let web_session = db
            .create_agent_session_for_bot(uid, "Web 会话", None, &bot.id)
            .unwrap();
        assert!(matches!(
            db.acquire_web_client_session_active(&web_session.id, uid, &bot.id, "web:c_test", 502)
                .unwrap(),
            ClientActiveOutcome::Acquired
        ));

        let (cancelled, interrupted, cleared) = db.recover_orphan_client_runs().unwrap();
        assert_eq!((cancelled, interrupted), (1, 1));
        assert!(cleared >= 1, "遗留 web 锁必须清除：{cleared}");
        let q_run = db.get_client_run_any(&queued_run.id).unwrap().unwrap();
        assert_eq!(q_run.status, "cancelled");
        let r_run = db.get_client_run_any(&running_run.id).unwrap().unwrap();
        assert_eq!(r_run.status, "interrupted");
        assert!(r_run.recovery_reason.is_some());
        let active_count: i64 = db
            .c()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM client_session_active", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(active_count, 0);
        assert!(
            db.client_session_active_run_id(&queued_session.id)
                .unwrap()
                .is_none()
        );
        let page = db
            .client_run_events_page(uid, &running_run.id, 0, 500)
            .unwrap();
        let ClientEventsOutcome::Page(page) = page else {
            panic!("事件页失败");
        };
        assert_eq!(page.events.last().unwrap().event_type, "run.interrupted");
        let audit: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM audit_log WHERE action='client_run_recovery'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(audit, 1);
        assert_eq!(db.recover_orphan_client_runs().unwrap(), (0, 0, 0));
    }

    #[test]
    fn client_event_cursor_expires_after_retention_advances_oldest() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "retention");
        let first = client_create_req(uid, &bot.id, "第一轮", "cm_r1", "ret-key-1", "fp-r1", 600);
        let ClientCreateSessionOutcome::Created { session, run, .. } =
            db.create_client_session_run(&first).unwrap()
        else {
            panic!("创建失败");
        };
        db.finalize_client_run(
            &run.id,
            ClientTerminal::Completed {
                content: "第一答".into(),
            },
        )
        .unwrap();
        let second = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "第二轮",
            client_message_id: "cm_r2",
            permission: "read",
            idempotency_key: "ret-key-2",
            request_fingerprint: "fp-r2",
            device_id: None,
            attachments: &[],
            now: 601,
        };
        let ClientSendOutcome::Created { run: run2, .. } =
            db.send_client_message_run(&second).unwrap()
        else {
            panic!("第二轮发送失败");
        };
        // Age the finished run and prune it; its events (seq 1..=4) disappear,
        // moving the session's oldest watermark to run2's first event (seq 5).
        db.c()
            .unwrap()
            .execute(
                "UPDATE client_runs SET finished_at=1 WHERE id=?1",
                params![run.id],
            )
            .unwrap();
        assert_eq!(db.prune_client_runs(100).unwrap(), 1);
        assert!(db.get_client_run_any(&run.id).unwrap().is_none());
        match db.client_run_events_page(uid, &run2.id, 0, 500).unwrap() {
            ClientEventsOutcome::CursorExpired { oldest_event_seq } => {
                assert_eq!(oldest_event_seq, 5);
            }
            other => panic!("旧游标必须 410，得到 {other:?}"),
        }
        let ClientEventsOutcome::Page(page) =
            db.client_run_events_page(uid, &run2.id, 4, 500).unwrap()
        else {
            panic!("oldest-1 必须仍可读");
        };
        assert_eq!(page.events.first().unwrap().seq, 5);
        assert_eq!(page.oldest_event_seq, 5);
    }

    #[test]
    fn client_web_lock_blocks_v1_until_released_by_the_same_run_id() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "weblock");
        let session = db
            .create_agent_session_for_bot(uid, "共享", None, &bot.id)
            .unwrap();
        assert!(matches!(
            db.acquire_web_client_session_active(&session.id, uid, &bot.id, "web:c_lock", 700)
                .unwrap(),
            ClientActiveOutcome::Acquired
        ));
        let req = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "不能并发",
            client_message_id: "cm_lock",
            permission: "read",
            idempotency_key: "lock-key-1",
            request_fingerprint: "fp-lock",
            device_id: None,
            attachments: &[],
            now: 701,
        };
        assert_eq!(
            db.send_client_message_run(&req).unwrap(),
            ClientSendOutcome::SessionRunActive {
                active_run_id: "web:c_lock".into()
            }
        );
        assert!(
            !db.release_client_session_active(&session.id, "web:other")
                .unwrap()
        );
        assert!(
            db.client_session_active_run_id(&session.id)
                .unwrap()
                .is_some(),
            "错误 run_id 不能删除新锁"
        );
        assert!(
            db.release_client_session_active(&session.id, "web:c_lock")
                .unwrap()
        );
        let ClientSendOutcome::Created { .. } = db.send_client_message_run(&req).unwrap() else {
            panic!("释放后 v1 发送必须成功");
        };
    }

    // ---------- ZAO-03C: v30 attachments, session deletion, event budget, tombstones ----------

    fn client_attachment(
        db: &Db,
        uid: i64,
        bot_id: &str,
        session_id: &str,
        tag: &str,
        now: i64,
    ) -> ClientAttachmentRow {
        let path = format!("client-attachments/{session_id}/att_{tag}");
        let ClientAttachmentApplyOutcome::Created(row) = db
            .create_client_attachment(
                uid,
                bot_id,
                session_id,
                "report.txt",
                "text/plain",
                5,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                &path,
                now,
            )
            .unwrap()
        else {
            panic!("attachment apply failed");
        };
        *row
    }

    fn client_events_page(outcome: ClientEventsOutcome) -> ClientEventPage {
        match outcome {
            ClientEventsOutcome::Page(page) => *page,
            other => panic!("expected event page, got {other:?}"),
        }
    }

    #[test]
    fn client_attachment_ready_reference_expiry_and_delete_outbox() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "attach-life");
        let session = db
            .create_agent_session_for_bot(uid, "attachment lifecycle", None, &bot.id)
            .unwrap();
        let row = client_attachment(&db, uid, &bot.id, &session.id, "life", 1_000);
        let refs = db
            .client_attachment_refs(uid, &bot.id, &session.id, std::slice::from_ref(&row.id))
            .unwrap()
            .unwrap();
        assert_eq!(refs, vec![(row.id.clone(), row.sha256.clone())]);
        let ClientAttachmentReadyOutcome::Ready(ready) = db
            .mark_client_attachment_ready(
                uid,
                &row.id,
                5,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                1_100,
            )
            .unwrap()
        else {
            panic!("pending must become ready");
        };
        assert_eq!(ready.status, "ready");
        assert_eq!(ready.expires_at, None);

        let req = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "with attachment",
            client_message_id: "cm_att",
            permission: "read",
            idempotency_key: "att-key-1",
            request_fingerprint: "fp-att",
            device_id: None,
            attachments: std::slice::from_ref(&row.id),
            now: 1_200,
        };
        let ClientSendOutcome::Created { run, .. } = db.send_client_message_run(&req).unwrap()
        else {
            panic!("ready attachment send must succeed");
        };
        let linked = db.get_client_attachment(uid, &row.id).unwrap().unwrap();
        assert_eq!(linked.message_id.as_deref(), Some(run.message_id.as_str()));
        assert_eq!(
            db.delete_client_attachment(uid, &row.id, 1_300).unwrap(),
            ClientAttachmentDeleteOutcome::InUse
        );
        assert_eq!(db.expire_client_attachments(10_000_000).unwrap(), 0);

        let pending = client_attachment(&db, uid, &bot.id, &session.id, "pending", 2_000);
        let _ = db
            .mark_client_attachment_ready(
                uid,
                &pending.id,
                5,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                2_100,
            )
            .unwrap();
        let third = client_attachment(&db, uid, &bot.id, &session.id, "third", 3_000);
        assert_eq!(
            db.expire_client_attachments(3_000 + 24 * 3600 + 1).unwrap(),
            1
        );
        assert_eq!(
            db.get_client_attachment(uid, &third.id)
                .unwrap()
                .unwrap()
                .status,
            "deleted"
        );
        let pending_cleanup = db.pending_client_attachment_cleanup(10).unwrap();
        assert_eq!(pending_cleanup.len(), 1);
        db.complete_client_attachment_cleanup(pending_cleanup[0].id)
            .unwrap();
        assert!(db.pending_client_attachment_cleanup(10).unwrap().is_empty());

        assert_eq!(
            db.delete_client_attachment(uid, &pending.id, 3_100)
                .unwrap(),
            ClientAttachmentDeleteOutcome::Deleted
        );
        assert_eq!(
            db.get_client_attachment(uid, &pending.id)
                .unwrap()
                .unwrap()
                .status,
            "deleted"
        );
        let queued = db.pending_client_attachment_cleanup(10).unwrap();
        assert_eq!(queued.len(), 1);
        db.retry_client_attachment_cleanup(queued[0].id, "injected", 3_200)
            .unwrap();
        let retried = db.pending_client_attachment_cleanup(10).unwrap();
        assert_eq!(retried[0].attempts, 1);
    }

    #[test]
    fn client_attachment_send_rejects_foreign_or_unready_and_links_atomically() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "attach-send");
        let session = db
            .create_agent_session_for_bot(uid, "send attachment", None, &bot.id)
            .unwrap();
        let pending = client_attachment(&db, uid, &bot.id, &session.id, "pend", 1_000);
        let req = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "not ready",
            client_message_id: "cm_pending",
            permission: "read",
            idempotency_key: "att-pending",
            request_fingerprint: "fp-pending",
            device_id: None,
            attachments: std::slice::from_ref(&pending.id),
            now: 1_100,
        };
        assert_eq!(
            db.send_client_message_run(&req).unwrap(),
            ClientSendOutcome::AttachmentNotReady
        );
        let (uid2, bot2) = client_user_bot(&db, "attach-other");
        let session2 = db
            .create_agent_session_for_bot(uid2, "other", None, &bot2.id)
            .unwrap();
        let ready = client_attachment(&db, uid, &bot.id, &session.id, "ready", 1_200);
        let _ = db
            .mark_client_attachment_ready(
                uid,
                &ready.id,
                5,
                "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                1_300,
            )
            .unwrap();
        let foreign = NewClientRunRequest {
            user_id: uid2,
            bot_id: &bot2.id,
            session_id: Some(&session2.id),
            title: None,
            content: "cross user",
            client_message_id: "cm_foreign",
            permission: "read",
            idempotency_key: "att-foreign",
            request_fingerprint: "fp-foreign",
            device_id: None,
            attachments: std::slice::from_ref(&ready.id),
            now: 1_400,
        };
        assert_eq!(
            db.send_client_message_run(&foreign).unwrap(),
            ClientSendOutcome::AttachmentNotFound
        );
        let ok = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "one attachment",
            client_message_id: "cm_ok_att",
            permission: "read",
            idempotency_key: "att-ok",
            request_fingerprint: "fp-ok",
            device_id: None,
            attachments: std::slice::from_ref(&ready.id),
            now: 1_500,
        };
        let ClientSendOutcome::Created { run, .. } = db.send_client_message_run(&ok).unwrap()
        else {
            panic!("ready attachment send must succeed");
        };
        let linked = db.get_client_attachment(uid, &ready.id).unwrap().unwrap();
        assert_eq!(linked.run_id.as_deref(), Some(run.id.as_str()));
        assert_eq!(linked.message_id.as_deref(), Some(run.message_id.as_str()));
        let ClientSendOutcome::Created { run: replayed, .. } =
            db.send_client_message_run(&ok).unwrap()
        else {
            panic!("idempotent replay must succeed");
        };
        assert_eq!(replayed.id, run.id);
    }

    #[test]
    fn client_session_delete_blocks_active_and_queues_attachment_cleanup() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "attach-del");
        let session = db
            .create_agent_session_for_bot(uid, "delete me", None, &bot.id)
            .unwrap();
        let row = client_attachment(&db, uid, &bot.id, &session.id, "del", 1_000);
        let req = NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "hold",
            client_message_id: "cm_del",
            permission: "read",
            idempotency_key: "del-key",
            request_fingerprint: "fp-del",
            device_id: None,
            attachments: &[],
            now: 1_100,
        };
        let ClientSendOutcome::Created { run, .. } = db.send_client_message_run(&req).unwrap()
        else {
            panic!("send failed");
        };
        assert_eq!(
            db.delete_client_session(uid, &session.id).unwrap(),
            ClientDeleteSessionOutcome::Active {
                active_run_id: run.id.clone()
            }
        );
        assert!(db.get_agent_session(&session.id).unwrap().is_some());
        db.finalize_client_run(
            &run.id,
            ClientTerminal::Completed {
                content: "done".into(),
            },
        )
        .unwrap();
        assert_eq!(
            db.delete_client_session(uid, &session.id).unwrap(),
            ClientDeleteSessionOutcome::Deleted
        );
        assert!(db.get_agent_session(&session.id).unwrap().is_none());
        for table in [
            "client_runs",
            "client_run_events",
            "client_attachments",
            "client_session_counters",
        ] {
            let count: i64 = db
                .c()
                .unwrap()
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE session_id=?1"),
                    params![session.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 0, "{table} must cascade");
        }
        let outbox: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM client_attachment_cleanup WHERE attachment_id=?1",
                params![row.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(outbox, 1, "session delete must queue attachment cleanup");

        let web_session = db
            .create_agent_session_for_bot(uid, "old web", None, &bot.id)
            .unwrap();
        let web_row = client_attachment(&db, uid, &bot.id, &web_session.id, "web", 2_000);
        assert!(db.delete_agent_session(&web_session.id).unwrap());
        let web_outbox: i64 = db
            .c()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM client_attachment_cleanup WHERE attachment_id=?1",
                params![web_row.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(web_outbox, 1, "old Web delete must queue cleanup too");
    }

    #[test]
    fn client_run_expiry_tombstone_distinguishes_unknown() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "tombstone");
        let req = client_create_req(
            uid, &bot.id, "expired", "cm_exp", "exp-key", "fp-exp", 3_000,
        );
        let ClientCreateSessionOutcome::Created { run, .. } =
            db.create_client_session_run(&req).unwrap()
        else {
            panic!("create failed");
        };
        db.finalize_client_run(
            &run.id,
            ClientTerminal::Completed {
                content: "ok".into(),
            },
        )
        .unwrap();
        db.c()
            .unwrap()
            .execute(
                "UPDATE client_runs SET finished_at=1 WHERE id=?1",
                params![run.id],
            )
            .unwrap();
        assert_eq!(db.prune_client_runs(100).unwrap(), 1);
        assert!(db.client_run_expired(uid, &run.id).unwrap());
        let (other, _ob) = client_user_bot(&db, "tombstone-other");
        assert!(!db.client_run_expired(other, &run.id).unwrap());
        assert!(matches!(
            db.client_run_events_page(uid, &run.id, 0, 10).unwrap(),
            ClientEventsOutcome::RunExpired
        ));
        assert!(matches!(
            db.client_run_events_page(other, &run.id, 0, 10).unwrap(),
            ClientEventsOutcome::NotFound
        ));
        assert!(matches!(
            db.client_run_snapshot(uid, &run.id).unwrap(),
            ClientSnapshotOutcome::Expired
        ));
        assert!(matches!(
            db.client_run_snapshot(other, &run.id).unwrap(),
            ClientSnapshotOutcome::NotFound
        ));
        assert!(!db.client_run_expired(uid, "run_never_existed").unwrap());
    }

    #[test]
    fn client_run_event_budget_prunes_oldest_deltas_and_marks_gap() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "event-cap");
        let req = client_create_req(
            uid,
            &bot.id,
            "many deltas",
            "cm_cap",
            "cap-key",
            "fp-cap",
            4_000,
        );
        let ClientCreateSessionOutcome::Created { run, .. } =
            db.create_client_session_run(&req).unwrap()
        else {
            panic!("create failed");
        };
        {
            let mut conn = db.c().unwrap();
            let tx = conn.transaction().unwrap();
            let mut bytes = 0i64;
            for seq in 3..=Db::CLIENT_RUN_EVENT_MAX {
                let payload = format!("{{\"message_id\":\"m\",\"text\":\"x{seq}\"}}");
                bytes += payload.len() as i64;
                tx.execute(
                    "INSERT INTO client_run_events
                        (id,run_id,session_id,bot_id,seq,type,schema_version,payload_json,created_at)
                     VALUES (?1,?2,?3,?4,?5,'message.delta',1,?6,4000)",
                    params![
                        format!("evt_seed_{seq}"),
                        run.id,
                        run.session_id,
                        run.bot_id,
                        seq,
                        payload
                    ],
                )
                .unwrap();
            }
            tx.execute(
                "UPDATE client_session_counters SET last_event_seq=?1 WHERE session_id=?2",
                params![Db::CLIENT_RUN_EVENT_MAX, run.session_id],
            )
            .unwrap();
            let creation_bytes: i64 = tx
                .query_row(
                    "SELECT COALESCE(SUM(LENGTH(CAST(payload_json AS BLOB))),0)
                     FROM client_run_events WHERE run_id=?1 AND seq<=2",
                    params![run.id],
                    |r| r.get(0),
                )
                .unwrap();
            tx.execute(
                "UPDATE client_runs SET event_count=?1,event_bytes=?2 WHERE id=?3",
                params![Db::CLIENT_RUN_EVENT_MAX, bytes + creation_bytes, run.id],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let outcome = db
            .append_client_run_event(
                &run.id,
                "message.delta",
                &serde_json::json!({"message_id":"m","text":"new"}),
                4_001,
            )
            .unwrap();
        assert!(matches!(outcome, ClientEventAppendOutcome::Stored(_)));
        let (count, first_delta): (i64, i64) = {
            let conn = db.c().unwrap();
            let count = conn
                .query_row(
                    "SELECT event_count FROM client_runs WHERE id=?1",
                    params![run.id],
                    |r| r.get(0),
                )
                .unwrap();
            let first = conn
                .query_row(
                    "SELECT MIN(seq) FROM client_run_events
                     WHERE run_id=?1 AND type='message.delta'",
                    params![run.id],
                    |r| r.get(0),
                )
                .unwrap();
            (count, first)
        };
        assert_eq!(count, Db::CLIENT_RUN_EVENT_MAX);
        assert_eq!(first_delta, 4, "oldest delta (seq 3) must be dropped");
        let run_after = db.get_client_run_any(&run.id).unwrap().unwrap();
        assert!(run_after.delta_gap_at.is_some());
        assert_eq!(run_after.delta_gap_reason.as_deref(), Some("event_budget"));
        let page = client_events_page(db.client_run_events_page(uid, &run.id, 0, 10).unwrap());
        assert_eq!(page.events[0].event_type, "run.queued");
        assert_eq!(page.events[1].event_type, "message.user.created");

        let term = db
            .finalize_client_run(
                &run.id,
                ClientTerminal::Completed {
                    content: "answer".into(),
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(term.status, "completed");
        let page = client_events_page(
            db.client_run_events_page(uid, &run.id, Db::CLIENT_RUN_EVENT_MAX, 50)
                .unwrap(),
        );
        let types: Vec<&str> = page.events.iter().map(|e| e.event_type.as_str()).collect();
        assert!(types.contains(&"run.completed"));
        assert!(types.contains(&"message.finalized"));
    }

    #[test]
    fn client_run_event_byte_budget_prunes_large_deltas() {
        let db = db();
        let (uid, bot) = client_user_bot(&db, "event-bytes");
        let req = client_create_req(
            uid,
            &bot.id,
            "big deltas",
            "cm_bytes",
            "bytes-key",
            "fp-bytes",
            5_000,
        );
        let ClientCreateSessionOutcome::Created { run, .. } =
            db.create_client_session_run(&req).unwrap()
        else {
            panic!("create failed");
        };
        let big = "x".repeat(1024 * 1024);
        {
            let mut conn = db.c().unwrap();
            let tx = conn.transaction().unwrap();
            let mut bytes = 0i64;
            for index in 0..8i64 {
                let payload = serde_json::json!({"message_id":"m","text":&big}).to_string();
                bytes += payload.len() as i64;
                tx.execute(
                    "INSERT INTO client_run_events
                        (id,run_id,session_id,bot_id,seq,type,schema_version,payload_json,created_at)
                     VALUES (?1,?2,?3,?4,?5,'message.delta',1,?6,5000)",
                    params![
                        format!("evt_big_{index}"),
                        run.id,
                        run.session_id,
                        run.bot_id,
                        3 + index,
                        payload
                    ],
                )
                .unwrap();
            }
            tx.execute(
                "UPDATE client_session_counters SET last_event_seq=10 WHERE session_id=?1",
                params![run.session_id],
            )
            .unwrap();
            let creation_bytes: i64 = tx
                .query_row(
                    "SELECT COALESCE(SUM(LENGTH(CAST(payload_json AS BLOB))),0)
                     FROM client_run_events WHERE run_id=?1 AND seq<=2",
                    params![run.id],
                    |r| r.get(0),
                )
                .unwrap();
            tx.execute(
                "UPDATE client_runs SET event_count=10,event_bytes=?1 WHERE id=?2",
                params![bytes + creation_bytes, run.id],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        db.append_client_run_event(
            &run.id,
            "message.delta",
            &serde_json::json!({"message_id":"m","text":"small"}),
            5_001,
        )
        .unwrap();
        let (count, bytes): (i64, i64) = db
            .c()
            .unwrap()
            .query_row(
                "SELECT event_count,event_bytes FROM client_runs WHERE id=?1",
                params![run.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(count < 11, "byte budget must drop the oldest delta");
        assert!(
            bytes <= Db::CLIENT_RUN_EVENT_BYTES_MAX,
            "byte watermark must return under the cap: {bytes}"
        );
        let run_after = db.get_client_run_any(&run.id).unwrap().unwrap();
        assert!(run_after.delta_gap_at.is_some());
        assert_eq!(run_after.delta_gap_reason.as_deref(), Some("event_budget"));
    }
}
