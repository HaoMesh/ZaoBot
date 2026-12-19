//! 数据库接口（M17-04）：连接管理、只读清单、备份清单。
//!
//! ```text
//! GET    /api/db/instances                  → 本机探测到的 MySQL / PostgreSQL
//! GET    /api/db/connections                → 连接表（口令永不回显）
//! POST   /api/db/connections                → 新建（口令用主密钥加密入库）
//! PUT    /api/db/connections/{id}           → 更新（空口令 = 沿用）
//! DELETE /api/db/connections/{id}           → 删除
//! POST   /api/db/connections/{id}/probe     → { version, ok } | 503 分类文案
//! GET    /api/db/{connection}/databases     → { items: [{name, bytes?}] }
//! GET    /api/db/{connection}/users         → { items: [{name, host?, superuser}] }
//! GET    /api/db/{connection}/overview      → { version, connections }
//! GET    /api/db/{connection}/diagnostics   → 只读运行态（版本/连接/缓存/慢查询…）
//! GET    /api/db/{connection}/processes?limit= → 只读会话/进程快照（≤200 条）
//! GET    /api/db/{connection}/backups       → { items: [{file, bytes, created_at}] }
//! DELETE /api/db/{connection}/backups/{file} → 删除一份备份（body 的 confirm 必须是文件名）
//! POST   /api/db/{connection}/backups/{file}/verify?engine=&database=
//!        → { ok, file, bytes, engine, note }，只读完整性校验（非空校验 / pg_restore --list）
//! ```
//!
//! **没有任何数据库写接口**：建库、建用户、授权、导出、恢复全部走 M17-02/03 的
//! 内置剧本（ADR-018 决策六）。这里的连接管理只决定「剧本连哪个库」，
//! 不提供任意 SQL 入口。备份校验是只读 POST：只读文件、不连数据库、不删除、不恢复。
//!
//! `connection` 可以是 `local`（本机默认 socket / peer），或
//! `db_connections.id`。`local` 在清单接口里需要一个 engine：
//! 查询参数 `engine=mysql|postgres`，缺省 mysql（多数发行版先装 MySQL）。
//!
//! 口令规则：请求里的口令只进 `MasterKey` 加密后的 `password_enc`；
//! 响应只有 `has_password`。审计 detail 只写 id / 引擎 / 名称 /
//! 主机端口，**不写口令，也不写密文**。

use crate::auth::{AuthUser, ClientIp};
use crate::state::{AppState, DbResolveError};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path as StdPath, PathBuf};
use zaobot_core::db::{DbBindingRow, DbConnectionRow};
use zaobot_dbadmin::{
    Client as DbClient, DbDiagnostics, DbError, DbName, DbProcess, DbUser, Engine as DbEngine,
};
use zaobot_tools::{AbsPath, CmdSpec};

// ---------- 错误 ----------

/// 数据库接口的错误形状与 `ApiError` 的 JSON 一致（`{error, hint?}`），
/// 但多一个 `kind`：界面要区分「认证失败」与「服务连不上」——两者都是 503，
/// 给用户的话不一样。
#[derive(Debug)]
pub struct DbApiError {
    status: StatusCode,
    message: String,
    kind: &'static str,
    hint: Option<String>,
}

impl DbApiError {
    fn new(status: StatusCode, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            kind,
            hint: None,
        }
    }

    fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid", message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    fn internal(e: impl std::fmt::Display) -> Self {
        tracing::error!(error = %e, "数据库接口内部错误");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "数据库操作没能完成（内部错误）",
        )
        .with_hint("详情已记入面板日志")
    }
}

impl IntoResponse for DbApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message, "kind": self.kind });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

impl From<DbResolveError> for DbApiError {
    fn from(err: DbResolveError) -> Self {
        match err {
            DbResolveError::NotFound(id) => Self::not_found(format!("找不到数据库连接：{id}")),
            DbResolveError::Invalid(msg) => Self::bad_request(msg),
            DbResolveError::EngineMismatch {
                id,
                expected,
                stored,
            } => Self::bad_request(format!(
                "连接 `{id}` 的类型是 {}，与要求的 {} 不一致",
                stored.as_str(),
                expected.as_str()
            )),
            // 解密失败不是「服务挂了」，但用户能做的只有重填口令；
            // 用 503 + 明确文案，让前端显示连接设置入口而不是「重试」。
            DbResolveError::Decrypt(id) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                format!("数据库连接 {id} 的口令无法解密（主密钥可能已更换）"),
            )
            .with_hint("在连接设置里重新填写口令"),
            DbResolveError::Internal(msg) => Self::internal(msg),
        }
    }
}

impl From<DbError> for DbApiError {
    fn from(err: DbError) -> Self {
        match err {
            DbError::Auth(detail) => {
                tracing::warn!(detail = %detail, "数据库认证失败");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "auth",
                    "数据库认证失败：用户名或口令不对",
                )
                .with_hint("检查连接凭证；口令错误时编辑连接重新填写")
            }
            DbError::Unavailable(detail) => {
                tracing::warn!(detail = %detail, "数据库不可用");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "数据库不可用：服务没启动或连不上",
                )
                .with_hint("确认数据库服务在运行，socket / 端口可达")
            }
            DbError::NotFound(detail) => Self::not_found(format!("数据库对象不存在：{detail}")),
            DbError::Invalid(msg) => Self::bad_request(msg),
            DbError::Failed {
                program,
                code,
                message,
            } => {
                tracing::warn!(program, code, message = %message, "数据库客户端失败");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "数据库操作失败",
                )
                .with_hint("详情已记入面板日志")
            }
            other => {
                tracing::warn!(error = %other, "数据库调用失败");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "数据库操作失败",
                )
                .with_hint("详情已记入面板日志")
            }
        }
    }
}

impl From<zaobot_core::CoreError> for DbApiError {
    fn from(err: zaobot_core::CoreError) -> Self {
        Self::internal(err)
    }
}

#[derive(Default, Deserialize)]
pub struct ListQuery {
    /// `1` 时附带库大小（MySQL 走 information_schema，大库上是秒级）
    #[serde(default)]
    sizes: Option<String>,
    /// `local` 连接的引擎；连接 id 已有引擎时可不填
    #[serde(default)]
    engine: Option<String>,
}

#[derive(Default, Deserialize)]
pub struct BackupsQuery {
    /// `mysql` | `postgres`；缺省取连接表里的引擎，local 缺省 mysql
    #[serde(default)]
    engine: Option<String>,
    /// 库名（newtype 校验后才用于前缀匹配）
    #[serde(default)]
    database: Option<String>,
}

/// 诊断接口只接受引擎：没有 SQL、表名或排序参数。
/// `deny_unknown_fields` 让 `?sql=…` 这类请求在提取阶段就被拒绝。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticsQuery {
    #[serde(default)]
    engine: Option<String>,
}

/// 进程接口只接受引擎与条数。`limit` 用字符串接收，非法值由本轮
/// [`parse_process_limit`] 转成与其它数据库接口一致的 `DbApiError`。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessesQuery {
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

/// 缺省返回 100 条；前端可按需请求到 200。
const DEFAULT_PROCESS_LIMIT: u32 = 100;

fn parse_process_limit(raw: Option<&str>) -> Result<u32, DbApiError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(DEFAULT_PROCESS_LIMIT),
        Some(raw) => {
            let limit = raw
                .parse::<u32>()
                .map_err(|_| DbApiError::bad_request("limit 必须是 1 到 200 之间的整数"))?;
            if !(1..=200).contains(&limit) {
                return Err(DbApiError::bad_request("limit 必须在 1 到 200 之间"));
            }
            Ok(limit)
        }
    }
}

/// `1` / `true` / `yes` / `on` 为真；缺省值由调用方给。
fn query_flag(value: &Option<String>, default: bool) -> bool {
    match value.as_deref().map(str::trim) {
        None | Some("") => default,
        Some(raw) => !matches!(
            raw.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
    }
}

fn parse_engine(raw: Option<&str>) -> Result<Option<DbEngine>, DbApiError> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(v) => match v.to_ascii_lowercase().as_str() {
            "mysql" => Ok(Some(DbEngine::MySql)),
            "postgres" => Ok(Some(DbEngine::Postgres)),
            other => Err(DbApiError::bad_request(format!(
                "engine 只能是 mysql 或 postgres，收到 `{other}`"
            ))),
        },
    }
}

fn stored_engine(row: &DbConnectionRow) -> Result<DbEngine, DbApiError> {
    match row.engine.trim().to_ascii_lowercase().as_str() {
        "mysql" => Ok(DbEngine::MySql),
        "postgres" => Ok(DbEngine::Postgres),
        other => Err(DbApiError::internal(format!(
            "连接 {} 的 engine `{other}` 无效",
            row.id
        ))),
    }
}

/// 解析一个连接。`local` 在没给 engine 时按 mysql 处理（清单接口的缺省）。
fn client_for(
    state: &AppState,
    connection: &str,
    engine: Option<DbEngine>,
) -> Result<DbClient, DbApiError> {
    let engine = if connection.trim() == "local" {
        Some(engine.unwrap_or(DbEngine::MySql))
    } else {
        engine
    };
    state
        .db_client(connection, engine)
        .map_err(DbApiError::from)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- 本机实例 ----------

/// `GET /api/db/instances`：复用环境探测的结论，不另外再扫一遍。
pub async fn instances(State(state): State<AppState>, AuthUser(_): AuthUser) -> Json<Value> {
    let inv = crate::routes_env::snapshot(&state).await;
    Json(json!({ "items": instances_json(&inv) }))
}

/// 只取两个数据库组件。字段是 `Component` 的子集：数据库页要的是
/// 「装没装、跑没跑、什么版本、在哪里」，`can` / `cannot` 是环境页的文案。
fn instances_json(inv: &zaobot_discover::Inventory) -> Vec<Value> {
    ["mysql", "postgres"]
        .iter()
        .filter_map(|kind| inv.get(kind))
        .map(|c| {
            json!({
                "engine": c.kind,
                "label": c.label,
                "present": c.present,
                "running": c.running,
                "version": c.version,
                "config_root": c.config_root,
                "summary": c.summary,
                "items": c.items,
            })
        })
        .collect()
}

// ---------- 统一来源（ADR-041 §2.1） ----------

/// 受管 Docker 连接对应的应用实例名。历史行可能没有 `app_instance`，
/// 此时从 `app:<instance>` 形状的 id 退推；最后兜底为连接 id。
pub(crate) fn docker_instance(row: &DbConnectionRow) -> String {
    row.app_instance
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| row.id.strip_prefix("app:").map(str::to_string))
        .unwrap_or_else(|| row.id.clone())
}

/// 来源 id 规范（ADR-041 §2.1）：`app:<instance>`。
pub(crate) fn docker_source_id(row: &DbConnectionRow) -> String {
    format!("app:{}", docker_instance(row))
}

/// 来源 id 规范：`conn:<connection_id>`。
fn remote_source_id(row: &DbConnectionRow) -> String {
    format!("conn:{}", row.id)
}

/// `GET /api/db/sources`：把本机 / Docker 受管 / 远程手工三类数据库来源
/// 合并成一个视图。它只读面板元数据与环境快照，不主动探测远程库。
///
/// 来源 id 规范：`local:<engine>` / `app:<instance>` / `conn:<连接 id>`。
/// 现有 `/api/db/instances`、`/api/db/connections` 与 `connection=local|<id>`
/// 的用法不受影响。
pub async fn sources(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, DbApiError> {
    let inv = crate::routes_env::snapshot(&state).await;
    let app_instances: std::collections::HashMap<String, zaobot_core::AppInstanceRow> = state
        .db
        .list_app_instances()?
        .into_iter()
        .map(|r| (r.id.clone(), r))
        .collect();
    let rows = state.db.list_db_connections()?;

    // Docker 来源的状态与 `/api/apps/instances` 同源：容器列表失败或 Docker
    // 不可用时回退登记行，绝不因为探测失败把整个来源列表变成 500。
    // 没有 docker 来源时不探测，避免只查本机/远程的页面也去启动 docker CLI。
    let has_docker_rows = rows.iter().any(|r| r.origin == "docker");
    let (docker_available, containers) = if has_docker_rows {
        match state.docker.get(state.runner.clone()).await {
            Some(client) => match client.list_containers(true).await {
                Ok(list) => (true, list),
                Err(err) => {
                    tracing::warn!(error = %err, "数据库来源状态：容器列表失败");
                    (false, Vec::new())
                }
            },
            None => (false, Vec::new()),
        }
    } else {
        (false, Vec::new())
    };

    let mut items: Vec<Value> = Vec::new();
    let mut hints: Vec<String> = Vec::new();

    // local：只列已安装的引擎，顺序固定 mysql → postgres。
    for kind in ["mysql", "postgres"] {
        let Some(c) = inv.get(kind).filter(|c| c.present) else {
            continue;
        };
        let running = c.running.unwrap_or(false);
        items.push(json!({
            "id": format!("local:{kind}"),
            "connection_id": "local",
            "origin": "local",
            "managed": false,
            "engine": c.kind,
            "name": c.label,
            "label": c.label,
            "present": true,
            "running": running,
            "status": if running { "running" } else { "stopped" },
            "version": c.version,
            "address": local_source_address(c),
        }));
    }

    // docker：受管连接 + app_instances 的当前状态；容器状态优先用实时
    // `docker ps`（与 /api/apps/instances 同一判定），实例登记缺失时如实标 missing。
    let mut docker: Vec<(String, String, String, Value)> = Vec::new();
    let mut docker_fallback = false;
    for row in rows.iter().filter(|r| r.origin == "docker") {
        let instance = docker_instance(row);
        let app = app_instances.get(&instance);
        let (status, note): (String, Option<&str>) = match app {
            None => ("missing".to_string(), Some("应用实例已不存在")),
            Some(r) if docker_available => {
                (crate::routes_apps::container_status(r, &containers).0, None)
            }
            Some(r) => {
                docker_fallback = true;
                let status = match r.status.as_str() {
                    "running" => "running",
                    "stopped" => "stopped",
                    _ => "unknown",
                };
                (status.to_string(), None)
            }
        };
        if status == "missing" {
            hints.push(format!(
                "Docker 数据库实例 `{instance}` 的登记已不存在；可在应用页确认后清理"
            ));
        }
        docker.push((
            row.engine.clone(),
            row.name.clone(),
            row.id.clone(),
            json!({
                "id": docker_source_id(row),
                "connection_id": row.id,
                "origin": "docker",
                "managed": true,
                "engine": row.engine,
                "name": row.name,
                "instance": instance,
                "app_key": app.map(|r| r.app_key.clone()),
                "app_version": app.map(|r| r.app_version.clone()),
                "address": endpoint_address(&row.host, row.port),
                "username": row.username,
                "has_password": row
                    .password_enc
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                "status": status,
                "note": note,
            }),
        ));
    }
    if docker_fallback {
        hints.push("Docker 状态不可用：Docker 来源暂按登记状态显示".to_string());
    }
    docker.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
    items.extend(docker.into_iter().map(|(_, _, _, v)| v));

    // remote：用户手工连接。状态不主动探测，固定 unknown。
    let mut remote: Vec<(String, String, String, Value)> = Vec::new();
    for row in rows.iter().filter(|r| r.origin != "docker") {
        remote.push((
            row.engine.clone(),
            row.name.clone(),
            row.id.clone(),
            json!({
                "id": remote_source_id(row),
                "connection_id": row.id,
                "origin": "remote",
                "managed": false,
                "engine": row.engine,
                "name": row.name,
                "address": connection_address(row),
                "socket": row.socket,
                "username": row.username,
                "has_password": row
                    .password_enc
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()),
                "status": "unknown",
            }),
        ));
    }
    remote.sort_by(|a, b| (&a.0, &a.1, &a.2).cmp(&(&b.0, &b.1, &b.2)));
    items.extend(remote.into_iter().map(|(_, _, _, v)| v));

    Ok(Json(json!({ "items": items, "hints": hints })))
}

/// 本机来源的地址：MySQL 的探测结果里有 socket；PostgreSQL 用标准 socket 目录。
/// 探测不到具体 socket 时给发行版惯例值，不伪造连接信息。
fn local_source_address(c: &zaobot_discover::Component) -> String {
    for item in &c.items {
        if let Some(pos) = item.detail.find("socket ") {
            if let Some(addr) = item.detail[pos + 7..].split_whitespace().next() {
                if !addr.is_empty() {
                    return addr.to_string();
                }
            }
        }
    }
    match c.kind {
        "mysql" => "/run/mysqld/mysqld.sock".into(),
        "postgres" => "/var/run/postgresql".into(),
        _ => "local".into(),
    }
}

fn endpoint_address(host: &str, port: i64) -> String {
    let host = if host.trim().is_empty() {
        "127.0.0.1"
    } else {
        host.trim()
    };
    format!("{host}:{port}")
}

fn connection_address(row: &DbConnectionRow) -> String {
    match row
        .socket
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(socket) => socket.to_string(),
        None => endpoint_address(&row.host, row.port),
    }
}

// ---------- 数据库应用绑定（ADR-041 §2.3 / C41-02） ----------

// 绑定只写面板元数据：不探测数据库、不改宿主对象、不存口令。
// 同一 `(source_id, database, username)` 可以被多个目标引用。
const BINDING_IDENT_MAX: usize = 128;
const BINDING_TARGET_MAX: usize = 255;
const BINDING_NOTE_MAX: usize = 500;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingCreateReq {
    pub source_id: String,
    pub database: String,
    pub username: String,
    pub target_kind: String,
    pub target_id: String,
    #[serde(default)]
    pub note: Option<String>,
}

/// PATCH 只有这三个字段。`deny_unknown_fields` 让试图改 source/database/username
/// 的请求在提取阶段被拒绝（要换来源/库/用户就删旧建新）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingPatchReq {
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub target_kind: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingsQuery {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub target_kind: Option<String>,
    #[serde(default)]
    pub target_id: Option<String>,
}

struct ResolvedSource {
    source_id: String,
    engine: DbEngine,
}

/// 把来源 id 解析成「规范化 source_id + 引擎」。引擎由来源决定，客户端不能伪造。
/// 解析规则与 `/api/db/sources` 生成的 id 一致：
/// `local:<engine>` / `app:<instance>` / `conn:<manual id>`。
fn resolve_binding_source(state: &AppState, raw: &str) -> Result<ResolvedSource, DbApiError> {
    let raw = raw.trim();
    if let Some(engine_raw) = raw.strip_prefix("local:") {
        let engine = parse_engine(Some(engine_raw))?.ok_or_else(|| {
            DbApiError::bad_request("local 来源必须带引擎：local:mysql 或 local:postgres")
        })?;
        return Ok(ResolvedSource {
            source_id: format!("local:{}", engine.as_str()),
            engine,
        });
    }
    if let Some(instance) = raw.strip_prefix("app:") {
        let instance = instance.trim();
        if instance.is_empty() {
            return Err(DbApiError::bad_request(
                "app 来源必须带实例名：app:<instance>",
            ));
        }
        let row = state
            .db
            .list_db_connections()?
            .into_iter()
            .find(|r| r.origin == "docker" && docker_instance(r) == instance)
            .ok_or_else(|| DbApiError::bad_request(format!("找不到数据库来源：{raw}")))?;
        let engine = stored_engine(&row)?;
        let source_id = docker_source_id(&row);
        return Ok(ResolvedSource { source_id, engine });
    }
    if let Some(id) = raw.strip_prefix("conn:") {
        let id = id.trim();
        if id.is_empty() {
            return Err(DbApiError::bad_request("conn 来源必须带连接 id：conn:<id>"));
        }
        let row = state
            .db
            .get_db_connection(id)?
            .ok_or_else(|| DbApiError::bad_request(format!("找不到数据库来源：{raw}")))?;
        if row.origin != "manual" {
            return Err(DbApiError::bad_request(format!(
                "来源 `{raw}` 是 Docker 受管连接，请使用 app:<instance>"
            )));
        }
        let engine = stored_engine(&row)?;
        return Ok(ResolvedSource {
            source_id: remote_source_id(&row),
            engine,
        });
    }
    Err(DbApiError::bad_request(
        "source_id 必须是 local:<engine>、app:<instance> 或 conn:<id>",
    ))
}

fn validate_binding_database(engine: DbEngine, raw: &str) -> Result<String, DbApiError> {
    let value = raw.trim();
    if value.is_empty() || value.chars().count() > BINDING_IDENT_MAX {
        return Err(DbApiError::bad_request(
            "database 不能为空且最长 128 个字符",
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(DbApiError::bad_request("database 不能包含控制字符"));
    }
    DbName::validate_for(engine, value)
        .map_err(|e| DbApiError::bad_request(format!("database：{e}")))?;
    Ok(value.to_string())
}

fn validate_binding_username(engine: DbEngine, raw: &str) -> Result<String, DbApiError> {
    let value = raw.trim();
    if value.is_empty() || value.chars().count() > BINDING_IDENT_MAX {
        return Err(DbApiError::bad_request(
            "username 不能为空且最长 128 个字符",
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(DbApiError::bad_request("username 不能包含控制字符"));
    }
    DbUser::validate_for(engine, value)
        .map_err(|e| DbApiError::bad_request(format!("username：{e}")))?;
    Ok(value.to_string())
}

fn validate_binding_target_kind(raw: &str) -> Result<String, DbApiError> {
    match raw.trim() {
        "site" => Ok("site".into()),
        "app" => Ok("app".into()),
        "manual" => Ok("manual".into()),
        other => Err(DbApiError::bad_request(format!(
            "target_kind 只能是 site / app / manual，收到 `{other}`"
        ))),
    }
}

fn validate_binding_target_id(raw: &str) -> Result<String, DbApiError> {
    let value = raw.trim();
    if value.is_empty() || value.chars().count() > BINDING_TARGET_MAX {
        return Err(DbApiError::bad_request(
            "target_id 不能为空且最长 255 个字符",
        ));
    }
    if value.chars().any(char::is_control) {
        return Err(DbApiError::bad_request("target_id 不能包含控制字符"));
    }
    Ok(value.to_string())
}

/// 空串等价于「清除备注」；不保存首尾空白。
fn validate_binding_note(raw: Option<&str>) -> Result<Option<String>, DbApiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > BINDING_NOTE_MAX || value.contains('\0') {
        return Err(DbApiError::bad_request(
            "note 最长 500 个字符，且不能包含 NUL",
        ));
    }
    Ok(Some(value.to_string()))
}

fn binding_view(row: &DbBindingRow) -> Value {
    json!({
        "id": row.id,
        "source_id": row.source_id,
        "engine": row.engine,
        "database": row.database,
        "username": row.username,
        "target_kind": row.target_kind,
        "target_id": row.target_id,
        "note": row.note,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

pub async fn list_bindings(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<BindingsQuery>,
) -> Result<Json<Value>, DbApiError> {
    let source = query
        .source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let target_kind = match query
        .target_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => Some(validate_binding_target_kind(raw)?),
    };
    let target_id = query
        .target_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rows = state
        .db
        .list_db_bindings_filtered(source, target_kind.as_deref(), target_id)?;
    let items: Vec<Value> = rows.iter().map(binding_view).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create_binding(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<BindingCreateReq>,
) -> Result<Json<Value>, DbApiError> {
    let source = resolve_binding_source(&state, &req.source_id)?;
    let database = validate_binding_database(source.engine, &req.database)?;
    let username = validate_binding_username(source.engine, &req.username)?;
    let target_kind = validate_binding_target_kind(&req.target_kind)?;
    let target_id = validate_binding_target_id(&req.target_id)?;
    let note = validate_binding_note(req.note.as_deref())?;

    if state.db.db_binding_exists(
        &source.source_id,
        &database,
        &username,
        &target_kind,
        &target_id,
    )? {
        return Err(DbApiError::new(
            StatusCode::CONFLICT,
            "conflict",
            "该绑定已存在（来源、库、用户与目标都相同）",
        ));
    }

    let now = now_secs();
    let row = DbBindingRow {
        id: format!("b_{}", &zaobot_core::auth::generate_token()[..16]),
        source_id: source.source_id,
        engine: source.engine.as_str().to_string(),
        database,
        username,
        target_kind,
        target_id,
        note,
        created_at: now,
        updated_at: now,
    };
    state.db.insert_db_binding(&row)?;
    // 审计只有来源/引擎/库/用户/目标；绑定本来就不存口令。
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_binding_created",
        Some(&format!(
            "{}/{}/{}/{}/{}:{}",
            row.source_id, row.engine, row.database, row.username, row.target_kind, row.target_id
        )),
    )?;
    Ok(Json(json!({ "ok": true, "item": binding_view(&row) })))
}

pub async fn update_binding(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<BindingPatchReq>,
) -> Result<Json<Value>, DbApiError> {
    let mut row = state
        .db
        .get_db_binding(&id)?
        .ok_or_else(|| DbApiError::not_found(format!("找不到数据库绑定：{id}")))?;

    let target_kind = match req.target_kind.as_deref() {
        Some(raw) => validate_binding_target_kind(raw)?,
        None => row.target_kind.clone(),
    };
    let target_id = match req.target_id.as_deref() {
        Some(raw) => validate_binding_target_id(raw)?,
        None => row.target_id.clone(),
    };
    if req.note.is_some() {
        row.note = validate_binding_note(req.note.as_deref())?;
    }

    let target_changed = target_kind != row.target_kind || target_id != row.target_id;
    if target_changed
        && state.db.db_binding_exists(
            &row.source_id,
            &row.database,
            &row.username,
            &target_kind,
            &target_id,
        )?
    {
        return Err(DbApiError::new(
            StatusCode::CONFLICT,
            "conflict",
            "该绑定已存在（来源、库、用户与目标都相同）",
        ));
    }

    row.target_kind = target_kind;
    row.target_id = target_id;
    row.updated_at = now_secs();
    if !state.db.update_db_binding(&row)? {
        return Err(DbApiError::not_found(format!("找不到数据库绑定：{id}")));
    }
    Ok(Json(json!({ "ok": true, "item": binding_view(&row) })))
}

pub async fn delete_binding(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> Result<Json<Value>, DbApiError> {
    let row = state
        .db
        .get_db_binding(&id)?
        .ok_or_else(|| DbApiError::not_found(format!("找不到数据库绑定：{id}")))?;
    if !state.db.delete_db_binding(&id)? {
        return Err(DbApiError::not_found(format!("找不到数据库绑定：{id}")));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_binding_deleted",
        Some(&format!(
            "{} | {} | {} | {} | {}:{}",
            row.id, row.source_id, row.database, row.username, row.target_kind, row.target_id
        )),
    )?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- 连接 CRUD ----------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionReq {
    engine: String,
    name: String,
    /// socket 路径（MySQL 是文件，PostgreSQL 是目录）；给了就优先于 host/port
    #[serde(default)]
    socket: Option<String>,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: Option<i64>,
    #[serde(default)]
    username: String,
    /// 空 = 新建时免密 / 更新时沿用旧口令
    #[serde(default)]
    password: String,
}

struct ValidConnection {
    engine: DbEngine,
    name: String,
    socket: Option<String>,
    host: String,
    port: i64,
    username: String,
}

fn valid_connection(req: &ConnectionReq) -> Result<ValidConnection, DbApiError> {
    let engine = parse_engine(Some(&req.engine))?
        .ok_or_else(|| DbApiError::bad_request("engine 不能为空：只能是 mysql 或 postgres"))?;

    let name = req.name.trim();
    if name.is_empty() || name.chars().count() > 64 {
        return Err(DbApiError::bad_request("name 不能为空且最长 64 个字符"));
    }
    if name.chars().any(char::is_control) {
        return Err(DbApiError::bad_request("name 不能包含控制字符"));
    }

    // 主机进 `-h`/`-p` 的 argv：不能以 `-` 开头，也不能带空白/控制符，
    // 否则 `mysql -h --help` 这类值会被客户端当成参数。
    let host = req.host.trim();
    if host.is_empty() && req.socket.as_deref().is_none_or(|s| s.trim().is_empty()) {
        return Err(DbApiError::bad_request("host 不能为空（或提供 socket）"));
    }
    if host.len() > 253 || host.starts_with('-') || !host.chars().all(is_host_char) {
        return Err(DbApiError::bad_request(
            "host 只能包含字母、数字与 . _ - : [ ]，且不能以 - 开头",
        ));
    }

    let socket = match req
        .socket
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => {
            if !raw.starts_with('/') {
                return Err(DbApiError::bad_request("socket 必须是绝对路径"));
            }
            AbsPath::new(raw).map_err(|e| DbApiError::bad_request(format!("socket：{e}")))?;
            Some(raw.to_string())
        }
    };

    let port = req.port.unwrap_or(engine.default_port() as i64);
    if !(1..=65535).contains(&port) {
        return Err(DbApiError::bad_request("port 必须在 1 到 65535 之间"));
    }

    // 用户名同样进 argv（`-u`），规则与 host 一致但允许更窄的字符集。
    let username = req.username.trim();
    if username.is_empty() || username.len() > 64 {
        return Err(DbApiError::bad_request("username 不能为空且最长 64 个字符"));
    }
    if username.starts_with('-')
        || !username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(DbApiError::bad_request(
            "username 只能包含字母、数字与 _ . -，且不能以 - 开头",
        ));
    }

    if req.password.chars().count() > 256
        || req
            .password
            .chars()
            .any(|c| matches!(c, '\0' | '\n' | '\r'))
    {
        return Err(DbApiError::bad_request(
            "口令最长 256 个字符，且不能包含换行或 NUL",
        ));
    }

    Ok(ValidConnection {
        engine,
        name: name.to_string(),
        socket,
        host: host.to_string(),
        port,
        username: username.to_string(),
    })
}

fn is_host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '[' | ']')
}

fn connection_view(row: &DbConnectionRow) -> Value {
    json!({
        "id": row.id,
        "engine": row.engine,
        "name": row.name,
        "socket": row.socket,
        "host": row.host,
        "port": row.port,
        "username": row.username,
        // 永不回显口令，也永不回显密文。
        "has_password": row
            .password_enc
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()),
        "created_at": row.created_at,
        "origin": row.origin,
        "app_instance": row.app_instance,
    })
}

/// 审计 detail：id / 引擎 / 名称 / 用户名@主机:端口 / socket 有无。
/// **没有口令，也没有密文**——进度与排错需要的都在这里。
fn audit_detail(row: &DbConnectionRow) -> String {
    format!(
        "{} | {} | {} | {}@{}:{}{}",
        row.id,
        row.engine,
        row.name,
        row.username,
        if row.host.trim().is_empty() {
            "-"
        } else {
            &row.host
        },
        row.port,
        if row.socket.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            " | socket"
        } else {
            ""
        }
    )
}

fn encrypt_password(state: &AppState, plain: &str) -> Result<Option<String>, DbApiError> {
    if plain.is_empty() {
        return Ok(None);
    }
    state
        .key
        .encrypt_str(plain)
        .map(hex::encode)
        .map(Some)
        .map_err(DbApiError::internal)
}

/// 受管 Docker 连接的名称/地址/口令来自应用实例，只能由应用部署/销毁同步
/// 维护。连接管理里手工改/删会与 `.env`、实例登记脱节，因此一律拒绝。
fn reject_managed_connection(row: &DbConnectionRow) -> Result<(), DbApiError> {
    if row.origin == "docker" {
        return Err(DbApiError::bad_request(
            "该连接由 Docker 应用管理，请到应用页处理",
        ));
    }
    Ok(())
}

pub async fn list_connections(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, DbApiError> {
    let rows = state.db.list_db_connections()?;
    let items: Vec<Value> = rows.iter().map(connection_view).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create_connection(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ConnectionReq>,
) -> Result<Json<Value>, DbApiError> {
    let v = valid_connection(&req)?;
    let row = DbConnectionRow {
        id: format!("d_{}", &zaobot_core::auth::generate_token()[..16]),
        engine: v.engine.as_str().to_string(),
        name: v.name,
        socket: v.socket,
        host: v.host,
        port: v.port,
        username: v.username,
        password_enc: encrypt_password(&state, &req.password)?,
        created_at: now_secs(),
        origin: "manual".into(),
        app_instance: None,
    };
    state.db.upsert_db_connection(&row)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_connection_created",
        Some(&audit_detail(&row)),
    )?;
    Ok(Json(json!({ "ok": true, "item": connection_view(&row) })))
}

pub async fn update_connection(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<ConnectionReq>,
) -> Result<Json<Value>, DbApiError> {
    let existing = state
        .db
        .get_db_connection(&id)?
        .ok_or_else(|| DbApiError::not_found(format!("找不到数据库连接：{id}")))?;
    reject_managed_connection(&existing)?;
    let v = valid_connection(&req)?;

    // 空口令 = 沿用。要「改成免密」是另一件事，本任务不提供；
    // 静默把旧口令清掉比拒绝更危险。
    let password_enc = match encrypt_password(&state, &req.password)? {
        Some(enc) => Some(enc),
        None => existing.password_enc,
    };

    let row = DbConnectionRow {
        id: existing.id,
        engine: v.engine.as_str().to_string(),
        name: v.name,
        socket: v.socket,
        host: v.host,
        port: v.port,
        username: v.username,
        password_enc,
        // 更新不重置创建时间；前端按它排序。
        created_at: existing.created_at,
        origin: existing.origin,
        app_instance: existing.app_instance,
    };
    state.db.upsert_db_connection(&row)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_connection_updated",
        Some(&audit_detail(&row)),
    )?;
    Ok(Json(json!({ "ok": true, "item": connection_view(&row) })))
}

pub async fn delete_connection(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> Result<Json<Value>, DbApiError> {
    let existing = state
        .db
        .get_db_connection(&id)?
        .ok_or_else(|| DbApiError::not_found(format!("找不到数据库连接：{id}")))?;
    reject_managed_connection(&existing)?;
    let deleted = state.db.delete_db_connection(&id)?;
    if !deleted {
        return Err(DbApiError::not_found(format!("找不到数据库连接：{id}")));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_connection_deleted",
        Some(id.as_str()),
    )?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- 探测 ----------

/// `POST /api/db/connections/{id}/probe`（「长」组）。
///
/// 成功返回版本；认证失败与连不上都是 503，但 `kind` 不同，文案也不同：
/// 前者让用户去改口令，后者让用户去看服务。
pub async fn probe(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> Result<Json<Value>, DbApiError> {
    let row = state
        .db
        .get_db_connection(&id)?
        .ok_or_else(|| DbApiError::not_found(format!("找不到数据库连接：{id}")))?;
    let engine = stored_engine(&row)?;

    let outcome: Result<String, DbApiError> = async {
        let client = state
            .db_client(&id, Some(engine))
            .map_err(DbApiError::from)?;
        client.version().await.map_err(DbApiError::from)
    }
    .await;

    let detail = match &outcome {
        Ok(version) => format!("{} | {} | ok | {version}", row.id, row.engine),
        Err(e) => format!("{} | {} | failed | {}", row.id, row.engine, e.kind),
    };
    if let Err(err) = state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_connection_probe",
        Some(&detail),
    ) {
        tracing::warn!(error = %err, "探测审计写入失败");
    }

    let version = outcome?;
    Ok(Json(json!({
        "ok": true,
        "version": version,
        "engine": engine.as_str(),
        "connection": row.id,
        "name": row.name,
    })))
}

// ---------- 只读清单 ----------

pub async fn databases(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(connection): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = parse_engine(query.engine.as_deref())?;
    let client = client_for(&state, &connection, engine)?;
    let rows = client
        .list_databases(query_flag(&query.sizes, false))
        .await
        .map_err(DbApiError::from)?;

    let items: Vec<Value> = rows
        .iter()
        .map(|d| match d.size_bytes {
            Some(bytes) => json!({ "name": d.name, "bytes": bytes }),
            None => json!({ "name": d.name }),
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "engine": client.engine().as_str(),
    })))
}

pub async fn users(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(connection): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = parse_engine(query.engine.as_deref())?;
    let client = client_for(&state, &connection, engine)?;
    let rows = client.list_users().await.map_err(DbApiError::from)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|u| {
            let mut item = json!({ "name": u.name, "superuser": u.superuser });
            if let Some(host) = &u.host {
                item["host"] = json!(host);
            }
            item
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "engine": client.engine().as_str(),
    })))
}

pub async fn overview(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(connection): Path<String>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = parse_engine(query.engine.as_deref())?;
    let client = client_for(&state, &connection, engine)?;
    let version = client.version().await.map_err(DbApiError::from)?;
    let connections = client.connections().await.map_err(DbApiError::from)?;
    Ok(Json(json!({
        "version": version,
        "connections": connections,
        "engine": client.engine().as_str(),
    })))
}

// ---------- 运行态诊断（只读） ----------

fn diagnostics_json(d: &DbDiagnostics) -> Value {
    json!({
        "engine": d.engine.as_str(),
        "version": d.version,
        "uptime_secs": d.uptime_secs,
        "connections": d.connections,
        "max_connections": d.max_connections,
        "active_sessions": d.active_sessions,
        "slow_queries": d.slow_queries,
        "deadlocks": d.deadlocks,
        "qps": d.qps,
        "commits": d.commits,
        "rollbacks": d.rollbacks,
        "cache_hit_ratio": d.cache_hit_ratio,
        // 原始计数：前端展示的比率都由它们推导，避免浮点累计误差。
        "counters": {
            "questions": d.counters.questions,
            "aborted_connects": d.counters.aborted_connects,
            "buffer_pool_read_requests": d.counters.buffer_pool_read_requests,
            "buffer_pool_reads": d.counters.buffer_pool_reads,
            "xact_commit": d.counters.xact_commit,
            "xact_rollback": d.counters.xact_rollback,
            "blks_hit": d.counters.blks_hit,
            "blks_read": d.counters.blks_read,
        },
    })
}

fn processes_json(rows: &[DbProcess], engine: DbEngine, limit: u32) -> Value {
    let items: Vec<Value> = rows
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "user": p.user,
                "host": p.host,
                "database": p.database,
                "command": p.command,
                "time_secs": p.time_secs,
                "state": p.state,
                "query": p.query,
            })
        })
        .collect();
    json!({ "items": items, "engine": engine.as_str(), "limit": limit })
}

/// `GET /api/db/{connection}/diagnostics`（「长」组）。
///
/// 只读：固定语句、无 SQL 参数、不写审计。`connections` 以外的读数
/// 缺失时是 `null`，前端显示「—」而不是伪造 0。
pub async fn diagnostics(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(connection): Path<String>,
    Query(query): Query<DiagnosticsQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = parse_engine(query.engine.as_deref())?;
    let client = client_for(&state, &connection, engine)?;
    let diag = client.diagnostics().await.map_err(DbApiError::from)?;
    Ok(Json(diagnostics_json(&diag)))
}

/// `GET /api/db/{connection}/processes?limit=`（「长」组）。
///
/// 进程快照对管理员可见：query 截断到 2000 字符后返回，没有口令或连接串。
/// 只读，不提供 kill / 写操作；limit 非法返回 400。
pub async fn processes(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(connection): Path<String>,
    Query(query): Query<ProcessesQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = parse_engine(query.engine.as_deref())?;
    let limit = parse_process_limit(query.limit.as_deref())?;
    let client = client_for(&state, &connection, engine)?;
    let rows = client.processes(limit).await.map_err(DbApiError::from)?;
    Ok(Json(processes_json(&rows, client.engine(), limit)))
}

// ---------- 备份清单 ----------

/// `GET /api/db/{connection}/backups?engine=&database=`
///
/// 只列 `<data_dir>/backups/db/<engine>/` 里与库名前缀匹配的
/// `*.sql` / `*.dump`。**不接受路径参数**：文件名由 `db_dump` 拼出，
/// 恢复也只从这个目录选（ADR-018 决策七）。
pub async fn backups(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(connection): Path<String>,
    Query(query): Query<BackupsQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = resolve_backup_engine(&state, &connection, query.engine.as_deref())?;
    let database = backup_database(engine, query.database.as_deref())?;

    let dir = backup_engine_dir(&state.cfg.data_dir, engine);
    let items = list_backup_files(&dir, database.as_str(), engine).map_err(DbApiError::internal)?;
    Ok(Json(json!({ "items": items, "engine": engine.as_str() })))
}

/// 清单与校验共用：`engine` 缺省取连接表里的引擎，`local` 缺省 mysql。
/// 非 local 连接必须先存在；请求引擎与连接存储的引擎不一致 → 400。
fn resolve_backup_engine(
    state: &AppState,
    connection: &str,
    raw_engine: Option<&str>,
) -> Result<DbEngine, DbApiError> {
    // 非 local 必须先确认连接存在；同时拿存储的引擎。
    let stored = if connection.trim() == "local" {
        None
    } else {
        Some(
            state
                .db
                .get_db_connection(connection.trim())?
                .ok_or_else(|| DbApiError::not_found(format!("找不到数据库连接：{connection}")))
                .and_then(|row| stored_engine(&row))?,
        )
    };

    let requested = parse_engine(raw_engine)?;
    if let (Some(stored), Some(requested)) = (stored, requested)
        && stored != requested
    {
        return Err(DbApiError::bad_request(format!(
            "连接 {connection} 的类型是 {}，与 engine={} 不一致",
            stored.as_str(),
            requested.as_str()
        )));
    }
    Ok(requested.or(stored).unwrap_or(DbEngine::MySql))
}

fn backup_engine_dir(data_dir: &StdPath, engine: DbEngine) -> PathBuf {
    data_dir.join("backups").join("db").join(engine.as_str())
}

#[derive(Debug, serde::Serialize)]
struct BackupItem {
    file: String,
    bytes: u64,
    created_at: i64,
}

/// 引擎的备份后缀：MySQL 的 `db_dump` 写未压缩 SQL（`.sql`），
/// PostgreSQL 走 custom dump（`.dump`）。
fn backup_suffix(engine: DbEngine) -> &'static str {
    match engine {
        DbEngine::MySql => ".sql",
        DbEngine::Postgres => ".dump",
    }
}

/// `db_dump` 拼出的文件名前缀：`<库名>-<timestamp>`。
fn backup_prefix(database: &str) -> String {
    format!("{database}-")
}

/// 清单与删除共用同一条名字规则：`<database>-` 前缀 + 引擎后缀。
///
/// 两个接口从这里取规则，避免清单列得出来、删除却校验不过（或反过来）。
fn is_backup_name(file: &str, database: &str, engine: DbEngine) -> bool {
    file.starts_with(&backup_prefix(database)) && file.ends_with(backup_suffix(engine))
}

/// 清单与删除共用同一个库名参数校验：必填，且按引擎的标识符规则检查。
fn backup_database(engine: DbEngine, raw: Option<&str>) -> Result<DbName, DbApiError> {
    let raw = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DbApiError::bad_request("缺少参数 database（库名）"))?;
    DbName::parse_for(engine, raw).map_err(|e| DbApiError::bad_request(format!("{e}")))
}

/// 目录不存在返回空列表——还没导出过就是没有备份，不是错误。
/// 只收普通文件；软链与目录跳过（它们不该出现在恢复候选里）。
fn list_backup_files(
    dir: &StdPath,
    database: &str,
    engine: DbEngine,
) -> std::io::Result<Vec<BackupItem>> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let mut items = Vec::new();
    for entry in rd {
        let entry = entry?;
        let file = entry.file_name().to_string_lossy().into_owned();
        if !is_backup_name(&file, database, engine) {
            continue;
        }
        // symlink_metadata 不跟随软链：备份目录里出现软链是异常，不列。
        let meta = std::fs::symlink_metadata(entry.path())?;
        if !meta.file_type().is_file() {
            continue;
        }
        let created_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        items.push(BackupItem {
            file,
            bytes: meta.len(),
            created_at,
        });
    }
    // 最新的在前：界面默认第一行就是刚导出的那一份。
    items.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.file.cmp(&a.file))
    });
    Ok(items)
}

// ---------- 备份删除 ----------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteBackupReq {
    /// 必须与路径里的文件名逐字相等。
    pub confirm: String,
}

/// 删除只接受 basename，且前缀 + 后缀必须与清单一致。字符集与 `..` 检查
/// 把路径穿越挡在 `join` 之前；`file_name()` 再确认只有一个普通文件名组件。
/// 校验失败一律 400——与「文件不存在」的 404 分开，后者说明请求本身是合法的。
fn checked_backup_file(file: &str, database: &str, engine: DbEngine) -> Result<String, DbApiError> {
    let legal = !file.is_empty()
        && file.len() <= 255
        && file != "."
        && !file.contains("..")
        && !file.contains('/')
        && !file.contains('\\')
        && !file.contains('\0')
        && file
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    let basename_only = StdPath::new(file)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == file);
    if !legal || !basename_only || !is_backup_name(file, database, engine) {
        return Err(DbApiError::bad_request(format!(
            "`{file}` 不是合法的备份文件名：只接受 basename，且必须带 `{database}-` 前缀与 `{}` 后缀",
            backup_suffix(engine)
        )));
    }
    Ok(file.to_owned())
}

/// `DELETE /api/db/{connection}/backups/{file}?engine=&database=`
///
/// body `{ "confirm": "<file>" }`。只删 `<data_dir>/backups/db/<engine>/`
/// 里的**普通文件**：目录与软链一律 400（软链可能指向目录外的任意文件）。
/// `engine` 必填——删除不能靠缺省值猜目录；非 local 连接还必须与之同引擎。
/// 审计只记 连接 id / 引擎 / 库 / 文件名，不写完整路径。
pub async fn delete_backup(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path((connection, file)): Path<(String, String)>,
    Query(query): Query<BackupsQuery>,
    Json(req): Json<DeleteBackupReq>,
) -> Result<Json<Value>, DbApiError> {
    let engine = parse_engine(query.engine.as_deref())?.ok_or_else(|| {
        DbApiError::bad_request("缺少参数 engine（mysql 或 postgres）：删除备份不接受缺省值")
    })?;

    let connection = connection.trim();
    if connection != "local" {
        let row = state
            .db
            .get_db_connection(connection)?
            .ok_or_else(|| DbApiError::not_found(format!("找不到数据库连接：{connection}")))?;
        let stored = stored_engine(&row)?;
        if stored != engine {
            return Err(DbApiError::bad_request(format!(
                "连接 {connection} 的类型是 {}，与 engine={} 不一致",
                stored.as_str(),
                engine.as_str()
            )));
        }
    }

    let database = backup_database(engine, query.database.as_deref())?;
    let file = checked_backup_file(&file, database.as_str(), engine)?;
    if req.confirm != file {
        return Err(DbApiError::bad_request(format!(
            "确认名与文件名不一致：要删除 {file}，confirm 必须是 `{file}`"
        )));
    }

    let path = backup_engine_dir(&state.cfg.data_dir, engine).join(&file);
    // symlink_metadata 不跟随软链：软链与目录在这里被识破，不能删。
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(DbApiError::not_found(format!("备份文件 {file}")));
        }
        Err(err) => return Err(DbApiError::internal(err)),
    };
    if !meta.file_type().is_file() {
        return Err(DbApiError::bad_request(format!(
            "备份 {file} 不是普通文件：目录与软链不能删除"
        )));
    }
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(DbApiError::not_found(format!("备份文件 {file}")));
        }
        Err(err) => return Err(DbApiError::internal(err)),
    }

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "db_backup_deleted",
        Some(&format!(
            "{connection} | {} | {database} | {file}",
            engine.as_str()
        )),
    )?;
    Ok(Json(json!({ "ok": true })))
}

// ---------- 备份完整性校验（只读） ----------

/// 与命令执行器的默认上限一致；校验可能读完整份归档，放进「长」组。
const BACKUP_VERIFY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 与站点备份相同的路径边界：引擎备份目录必须是真正的普通目录（软链拒绝），
/// 文件必须是普通文件（软链拒绝），canonicalize 后仍须落在目录内。
fn existing_backup_path(
    state: &AppState,
    engine: DbEngine,
    file: &str,
) -> Result<(PathBuf, u64), DbApiError> {
    let dir = backup_engine_dir(&state.cfg.data_dir, engine);
    let dir_meta = match std::fs::symlink_metadata(&dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(DbApiError::not_found(format!("备份文件 {file}")));
        }
        Err(err) => return Err(DbApiError::internal(err)),
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(DbApiError::bad_request("备份目录不是普通目录，拒绝校验"));
    }

    let path = dir.join(file);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(DbApiError::not_found(format!("备份文件 {file}")));
        }
        Err(err) => return Err(DbApiError::internal(err)),
    };
    if !meta.file_type().is_file() {
        return Err(DbApiError::bad_request(format!(
            "备份 {file} 不是普通文件：目录与软链不能校验"
        )));
    }

    let dir_real = std::fs::canonicalize(&dir).map_err(DbApiError::internal)?;
    let real = match std::fs::canonicalize(&path) {
        Ok(real) => real,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(DbApiError::not_found(format!("备份文件 {file}")));
        }
        Err(err) => return Err(DbApiError::internal(err)),
    };
    if !real.starts_with(&dir_real) {
        return Err(DbApiError::bad_request(format!(
            "备份 {file} 的路径越出备份目录，已拒绝"
        )));
    }
    Ok((real, meta.len()))
}

/// `POST /api/db/{connection}/backups/{file}/verify?engine=&database=`（「长」组）。
///
/// 只读完整性校验，**不连接数据库**：
/// - MySQL `.sql`：仅确认文件非空（诚实说明，不冒充 SQL 语义校验）；
/// - PostgreSQL `.dump`：固定 argv `pg_restore --list`（30 秒，不连库）。
///
/// 文件损坏、工具缺失或输出为空 → 200 + `ok=false` + 泛化 note。非法请求
/// 400/404；不删除、不恢复、不写审计。
pub async fn verify_backup(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path((connection, file)): Path<(String, String)>,
    Query(query): Query<BackupsQuery>,
) -> Result<Json<Value>, DbApiError> {
    let engine = resolve_backup_engine(&state, &connection, query.engine.as_deref())?;
    let database = backup_database(engine, query.database.as_deref())?;
    let file = checked_backup_file(&file, database.as_str(), engine)?;
    let (path, bytes) = existing_backup_path(&state, engine, &file)?;

    if bytes == 0 {
        return Ok(Json(json!({
            "ok": false,
            "file": file,
            "bytes": bytes,
            "engine": engine.as_str(),
            "note": "备份文件为空",
        })));
    }

    let failed = |note: &str| {
        Json(json!({
            "ok": false,
            "file": file,
            "bytes": bytes,
            "engine": engine.as_str(),
            "note": note,
        }))
    };

    match engine {
        DbEngine::MySql => Ok(Json(json!({
            "ok": true,
            "file": file,
            "bytes": bytes,
            "engine": engine.as_str(),
            "note": "仅校验非空，未连接数据库",
        }))),
        DbEngine::Postgres => {
            let spec = CmdSpec::new("pg_restore")
                .arg("--list")
                .arg(path.to_string_lossy().to_string())
                .timeout(BACKUP_VERIFY_TIMEOUT);
            match state.runner.exec(spec).await {
                Ok(out) if out.success() && !out.stdout.trim().is_empty() => Ok(Json(json!({
                    "ok": true,
                    "file": file,
                    "bytes": bytes,
                    "engine": engine.as_str(),
                    "note": "",
                }))),
                Ok(out) => {
                    tracing::warn!(
                        code = out.code,
                        stderr = %out.stderr.lines().next().unwrap_or(""),
                        "数据库备份校验失败：pg_restore --list 输出为空或非零退出"
                    );
                    Ok(failed("pg_restore 不可用或归档不可读"))
                }
                Err(err) => {
                    tracing::warn!(error = %err, "数据库备份校验失败：pg_restore 不可用");
                    Ok(failed("pg_restore 不可用或归档不可读"))
                }
            }
        }
    }
}

// ---------- 备份目录与权限 ----------

/// 启动时建好 `<data_dir>/backups/db/{mysql,postgres}/`。
///
/// PostgreSQL 本地 peer 以 `runuser -u postgres` 运行 `pg_dump`/`pg_restore`，
/// 目录要让 postgres 可写：`0770` + 组 postgres。MySQL 备份由 root 写，
/// 目录保持 root 组。
///
/// **已知未验证项（M17-06）**：`Config::ensure_dirs` 把 `data_dir` 设成 `0700`
/// root，postgres 无法穿过它进入 `backups/`。这里不改 `data_dir` 的模式
/// ——那会让数据目录对 postgres 组开放，需要单独决策。Docker 冒烟时若确认
/// 不通，要么给 `data_dir` 组执行位，要么把数据库备份根移出数据目录。
/// 本函数不因此让启动失败：MySQL 备份与远程 PG 连接不受影响。
pub fn ensure_backup_dirs(data_dir: &StdPath) {
    let backups = data_dir.join("backups");
    let root = backups.join("db");
    let mysql = root.join("mysql");
    let postgres = root.join("postgres");
    for dir in [&backups, &root, &mysql, &postgres] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(dir = %dir.display(), error = %e, "创建数据库备份目录失败");
            return;
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for dir in [&backups, &root, &mysql, &postgres] {
            if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o770)) {
                tracing::warn!(dir = %dir.display(), error = %e, "设置数据库备份目录权限失败");
            }
        }
        // postgres 组存在才改属组；容器与精简系统可能没有这个组。
        // `backups` 与 `db` 也要能穿行，否则 postgres 到不了自己的子目录。
        match group_gid("postgres") {
            Some(gid) => {
                for dir in [&backups, &root, &postgres] {
                    if let Err(e) = chgrp(dir, gid) {
                        tracing::warn!(
                            dir = %dir.display(),
                            gid,
                            error = %e,
                            "把数据库备份目录改为 postgres 组失败"
                        );
                    }
                }
            }
            None => tracing::warn!(
                "系统里没有 postgres 组：PostgreSQL 本地 peer 备份目录暂时只有 root 可写，\
                 等 M17-06 冒烟时按实际用户调整"
            ),
        }
    }
}

#[cfg(unix)]
fn group_gid(name: &str) -> Option<u32> {
    use std::ffi::CString;
    let c = CString::new(name).ok()?;
    // SAFETY: getgrnam 返回系统组数据库里的指针，只在下次调用前有效；
    // 这里立刻拷出 gid，不保存指针。
    let grp = unsafe { libc::getgrnam(c.as_ptr()) };
    if grp.is_null() {
        None
    } else {
        Some(unsafe { (*grp).gr_gid })
    }
}

#[cfg(unix)]
fn chgrp(path: &StdPath, gid: u32) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "路径含 NUL"))?;
    // uid = (uid_t)-1 表示不改属主。
    let uid = !(0 as libc::uid_t);
    // SAFETY: C 字符串有效，路径来自面板自己的 data_dir。
    let rc = unsafe { libc::chown(c.as_ptr(), uid, gid) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zaobot_core::config::test_config;
    use zaobot_core::db::Db;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, MockRunner};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    const DB_SENTINEL: &str = "ZAOBOT-DB-SENTINEL-17-04";

    fn state(name: &str) -> AppState {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let cfg = test_config(&format!("{name}-{n}"));
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn ip() -> ClientIp {
        ClientIp("203.0.113.9".into())
    }

    fn req(engine: &str, password: &str) -> ConnectionReq {
        ConnectionReq {
            engine: engine.into(),
            name: "生产库".into(),
            socket: None,
            host: "db.internal".into(),
            port: Some(3307),
            username: "dbadmin".into(),
            password: password.into(),
        }
    }

    fn encrypted_hex(state: &AppState, plain: &str) -> String {
        hex::encode(state.key.encrypt_str(plain).unwrap())
    }

    fn insert_row(
        state: &AppState,
        id: &str,
        engine: &str,
        host: &str,
        port: i64,
        plain: Option<&str>,
    ) {
        state
            .db
            .upsert_db_connection(&DbConnectionRow {
                id: id.into(),
                engine: engine.into(),
                name: "夹具".into(),
                socket: None,
                host: host.into(),
                port,
                username: "dbadmin".into(),
                password_enc: plain.map(|p| encrypted_hex(state, p)),
                created_at: 1_700_000_000,
                origin: "manual".into(),
                app_instance: None,
            })
            .unwrap();
    }

    fn insert_managed_row(state: &AppState, instance: &str) {
        state
            .db
            .upsert_db_connection(&DbConnectionRow {
                id: format!("app:{instance}"),
                engine: "postgres".into(),
                name: format!("PostgreSQL · {instance}"),
                socket: None,
                host: "127.0.0.1".into(),
                port: 55432,
                username: "zaobot".into(),
                password_enc: Some(encrypted_hex(state, DB_SENTINEL)),
                created_at: 1_700_000_000,
                origin: "docker".into(),
                app_instance: Some(instance.into()),
            })
            .unwrap();
    }

    fn insert_app_instance(
        state: &AppState,
        id: &str,
        app_key: &str,
        dir: &str,
        port: u16,
        status: &str,
    ) {
        state
            .db
            .upsert_app_instance(&zaobot_core::AppInstanceRow {
                id: id.into(),
                app_key: app_key.into(),
                app_version: "19".into(),
                dir: dir.into(),
                ports_json: format!("[{port}]"),
                created_at: 1,
                status: status.into(),
            })
            .unwrap();
    }

    fn container_line(name: &str, project: &str, workdir: &str, state: &str) -> String {
        json!({
            "Names": name,
            "Image": "img",
            "State": state,
            "Status": if state == "running" { "Up" } else { "Exited" },
            "Ports": "",
            "CreatedAt": "now",
            "Labels": format!(
                "com.docker.compose.project={project},com.docker.compose.service=svc,com.docker.compose.project.working_dir={workdir}"
            ),
        })
        .to_string()
    }

    fn docker_runner(lines: &[String]) -> Arc<dyn zaobot_tools::CommandRunner> {
        let body = format!("{}\n", lines.join("\n"));
        Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.1.1\n"),
                )
                .stub_args("docker", &["ps"], CmdOutput::ok(body)),
        )
    }

    // ---------------- 解析器 ----------------

    #[tokio::test]
    async fn resolver_local_returns_engine_defaults() {
        let st = state("db-res-local");
        let client = st.db_client("local", Some(DbEngine::MySql)).unwrap();
        assert_eq!(client.engine(), DbEngine::MySql);
        assert_eq!(client.credentials().user, "root");
        assert_eq!(client.credentials().password, None);
        assert_eq!(client.run_as(), None);
        assert_eq!(client.endpoint().host, "127.0.0.1");

        let pg = st.db_client("local", Some(DbEngine::Postgres)).unwrap();
        assert_eq!(pg.credentials().user, "postgres");
        assert_eq!(pg.run_as(), Some("postgres"), "PG 本地 peer 要切用户");
    }

    #[tokio::test]
    async fn resolver_id_returns_decrypted_endpoint_and_user() {
        let st = state("db-res-id");
        insert_row(
            &st,
            "d_remote",
            "mysql",
            "db.internal",
            3307,
            Some(DB_SENTINEL),
        );
        let client = st.db_client("d_remote", Some(DbEngine::MySql)).unwrap();
        assert_eq!(client.engine(), DbEngine::MySql);
        assert_eq!(client.endpoint().host, "db.internal");
        assert_eq!(client.endpoint().port, 3307);
        assert_eq!(client.credentials().user, "dbadmin");
        assert_eq!(
            client.credentials().password.as_deref(),
            Some(DB_SENTINEL),
            "口令要在返回前解密"
        );
    }

    #[tokio::test]
    async fn resolver_missing_id_is_not_found() {
        let st = state("db-res-missing");
        let err = st.db_client("d_nope", None).err().unwrap();
        assert!(
            matches!(err, DbResolveError::NotFound(ref id) if id == "d_nope"),
            "{err}"
        );
        assert!(err.to_string().contains("数据库连接不存在"), "{err}");
    }

    #[tokio::test]
    async fn resolver_bad_ciphertext_is_decrypt_error_without_ciphertext() {
        let st = state("db-res-bad-enc");
        let enc = "00".repeat(32);
        st.db
            .upsert_db_connection(&DbConnectionRow {
                id: "d_bad".into(),
                engine: "mysql".into(),
                name: "坏密文".into(),
                socket: None,
                host: "127.0.0.1".into(),
                port: 3306,
                username: "root".into(),
                password_enc: Some(enc.clone()),
                created_at: 1,
                origin: "manual".into(),
                app_instance: None,
            })
            .unwrap();
        let err = st.db_client("d_bad", None).err().unwrap();
        assert!(matches!(err, DbResolveError::Decrypt(_)), "{err}");
        let text = err.to_string();
        assert!(text.contains("无法解密"), "{text}");
        assert!(!text.contains(&enc), "错误里不能带密文：{text}");
    }

    #[tokio::test]
    async fn resolver_engine_mismatch_is_reported() {
        let st = state("db-res-mismatch");
        insert_row(&st, "d_pg", "postgres", "127.0.0.1", 5432, None);
        let err = st.db_client("d_pg", Some(DbEngine::MySql)).err().unwrap();
        assert!(
            matches!(err, DbResolveError::EngineMismatch { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("不一致"), "{err}");
    }

    // ---------------- 连接 CRUD ----------------

    #[tokio::test]
    async fn create_connection_encrypts_and_never_echoes_the_password() {
        let st = state("db-crud-create");
        let Json(v) = create_connection(
            State(st.clone()),
            auth(),
            ip(),
            Json(req("mysql", DB_SENTINEL)),
        )
        .await
        .unwrap();

        let id = v["item"]["id"].as_str().unwrap().to_string();
        assert_eq!(v["item"]["has_password"], true);
        let text = v.to_string();
        assert!(!text.contains(DB_SENTINEL), "响应体泄露口令：{text}");

        let row = st.db.get_db_connection(&id).unwrap().unwrap();
        let enc = row.password_enc.clone().expect("口令要加密入库");
        assert_ne!(enc, DB_SENTINEL, "库里不能是明文");
        let blob = hex::decode(&enc).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), DB_SENTINEL);

        let audit = st.db.recent_audit(10).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "db_connection_created")
            .expect("新建要写审计");
        assert_eq!(entry.username.as_deref(), Some("admin"));
        assert_eq!(entry.ip.as_deref(), Some("203.0.113.9"));
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains(&id), "{detail}");
        assert!(!detail.contains(DB_SENTINEL), "审计泄露口令：{detail}");
        assert!(!detail.contains(&enc), "审计泄露密文：{detail}");
    }

    #[tokio::test]
    async fn update_with_blank_password_keeps_the_old_one() {
        let st = state("db-crud-update-blank");
        let Json(created) = create_connection(
            State(st.clone()),
            auth(),
            ip(),
            Json(req("mysql", DB_SENTINEL)),
        )
        .await
        .unwrap();
        let id = created["item"]["id"].as_str().unwrap().to_string();
        let before = st.db.get_db_connection(&id).unwrap().unwrap().password_enc;

        let mut update = req("mysql", "");
        update.host = "db2.internal".into();
        let Json(v) = update_connection(
            State(st.clone()),
            auth(),
            ip(),
            Path(id.clone()),
            Json(update),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["host"], "db2.internal");
        assert_eq!(v["item"]["has_password"], true);

        let row = st.db.get_db_connection(&id).unwrap().unwrap();
        assert_eq!(row.password_enc, before, "空口令必须沿用旧密文");
        let blob = hex::decode(row.password_enc.unwrap()).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), DB_SENTINEL);
        assert!(st.db.recent_audit(10).unwrap().iter().any(|a| {
            a.action == "db_connection_updated" && a.ip.as_deref() == Some("203.0.113.9")
        }));
    }

    #[tokio::test]
    async fn update_with_new_password_replaces_the_ciphertext() {
        let st = state("db-crud-update-new");
        let Json(created) = create_connection(
            State(st.clone()),
            auth(),
            ip(),
            Json(req("mysql", DB_SENTINEL)),
        )
        .await
        .unwrap();
        let id = created["item"]["id"].as_str().unwrap().to_string();
        let Json(v) = update_connection(
            State(st.clone()),
            auth(),
            ip(),
            Path(id.clone()),
            Json(req("mysql", "N3w-Pass-17")),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["has_password"], true);
        assert!(!v.to_string().contains("N3w-Pass-17"));

        let row = st.db.get_db_connection(&id).unwrap().unwrap();
        let blob = hex::decode(row.password_enc.unwrap()).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), "N3w-Pass-17");
    }

    #[tokio::test]
    async fn delete_connection_is_audited_and_404_when_missing() {
        let st = state("db-crud-delete");
        let Json(created) = create_connection(
            State(st.clone()),
            auth(),
            ip(),
            Json(req("mysql", DB_SENTINEL)),
        )
        .await
        .unwrap();
        let id = created["item"]["id"].as_str().unwrap().to_string();

        let Json(v) = delete_connection(State(st.clone()), auth(), ip(), Path(id.clone()))
            .await
            .unwrap();
        assert_eq!(v["ok"], true);
        assert!(st.db.get_db_connection(&id).unwrap().is_none());

        let entry = st
            .db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .find(|a| a.action == "db_connection_deleted")
            .expect("删除要写审计");
        assert_eq!(entry.username.as_deref(), Some("admin"));
        assert_eq!(entry.ip.as_deref(), Some("203.0.113.9"));

        let err = delete_connection(State(st.clone()), auth(), ip(), Path(id))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.kind, "not_found");
    }

    #[tokio::test]
    async fn update_missing_connection_is_404() {
        let st = state("db-crud-update-missing");
        let err = update_connection(
            State(st),
            auth(),
            ip(),
            Path("d_gone".into()),
            Json(req("mysql", "")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn managed_docker_connection_cannot_be_edited_or_deleted() {
        let st = state("db-managed-guard");
        insert_managed_row(&st, "pg-app");

        let err = update_connection(
            State(st.clone()),
            auth(),
            ip(),
            Path("app:pg-app".into()),
            Json(req("postgres", "")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(
            err.message.contains("由 Docker 应用管理"),
            "{}",
            err.message
        );

        let err = delete_connection(State(st.clone()), auth(), ip(), Path("app:pg-app".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("请到应用页处理"), "{}", err.message);
        let row = st.db.get_db_connection("app:pg-app").unwrap().unwrap();
        assert_eq!(row.origin, "docker", "受管行不能被改动");

        // 手工连接仍可正常编辑与删除。
        insert_row(&st, "d_manual", "mysql", "db.internal", 3307, None);
        let _ = update_connection(
            State(st.clone()),
            auth(),
            ip(),
            Path("d_manual".into()),
            Json(req("mysql", "")),
        )
        .await
        .unwrap();
        let _ = delete_connection(State(st.clone()), auth(), ip(), Path("d_manual".into()))
            .await
            .unwrap();
        assert!(st.db.get_db_connection("d_manual").unwrap().is_none());
    }

    #[tokio::test]
    async fn create_rejects_argv_injection_in_host_and_username() {
        let st = state("db-crud-inject");
        let mut bad_host = req("mysql", "");
        bad_host.host = "-P".into();
        let err = create_connection(State(st.clone()), auth(), ip(), Json(bad_host))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("host"), "{}", err.message);

        let mut bad_user = req("mysql", "");
        bad_user.username = "-u".into();
        let err = create_connection(State(st.clone()), auth(), ip(), Json(bad_user))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("username"), "{}", err.message);

        assert!(
            st.db.list_db_connections().unwrap().is_empty(),
            "被拒的请求不能入库"
        );
    }

    // ---------------- probe ----------------

    #[tokio::test]
    async fn probe_success_returns_version_and_audits() {
        let st = state("db-probe-ok");
        insert_row(&st, "d_ok", "mysql", "127.0.0.1", 3306, Some(DB_SENTINEL));
        let st = st.with_runner(Arc::new(MockRunner::new().stub_ok("mysql", "8.0.36\n")));
        let Json(v) = probe(State(st.clone()), auth(), ip(), Path("d_ok".into()))
            .await
            .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["version"], "8.0.36");
        assert_eq!(v["engine"], "mysql");

        let entry = st
            .db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .find(|a| a.action == "db_connection_probe")
            .expect("探测要写审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("ok"), "{detail}");
        assert!(!detail.contains(DB_SENTINEL), "审计泄露口令：{detail}");
    }

    #[tokio::test]
    async fn probe_auth_failure_is_503_auth_kind() {
        let st = state("db-probe-auth");
        insert_row(&st, "d_auth", "mysql", "127.0.0.1", 3306, Some(DB_SENTINEL));
        let st = st.with_runner(Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 1045 (28000): Access denied for user 'dbadmin'@'localhost' (using password: YES)\n",
            ),
        )));
        let err = probe(State(st.clone()), auth(), ip(), Path("d_auth".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.kind, "auth");
        assert!(err.message.contains("认证失败"), "{}", err.message);
        assert!(!err.message.contains(DB_SENTINEL));

        let detail = st
            .db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .find(|a| a.action == "db_connection_probe")
            .and_then(|a| a.detail)
            .unwrap_or_default();
        assert!(detail.contains("failed"), "{detail}");
        assert!(!detail.contains(DB_SENTINEL));
    }

    #[tokio::test]
    async fn probe_unreachable_is_503_unavailable_kind() {
        let st = state("db-probe-down");
        insert_row(&st, "d_down", "mysql", "127.0.0.1", 3306, None);
        let st = st.with_runner(Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 2003 (HY000): Can't connect to MySQL server on '127.0.0.1:3306' (111)\n",
            ),
        )));
        let err = probe(State(st), auth(), ip(), Path("d_down".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.kind, "unavailable");
        assert!(err.message.contains("不可用"), "{}", err.message);
    }

    // ---------------- 只读清单 ----------------

    #[tokio::test]
    async fn databases_only_query_sizes_when_asked() {
        let st = state("db-list-nosize");
        let st = st.with_runner(Arc::new(MockRunner::new().stub_ok("mysql", "app\nmysql\n")));
        let Json(v) = databases(
            State(st),
            auth(),
            Path("local".into()),
            Query(ListQuery {
                sizes: None,
                engine: None,
            }),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "app");
        assert!(items[0].get("bytes").is_none(), "没要 sizes 就不能有 bytes");
    }

    #[tokio::test]
    async fn databases_with_sizes_returns_bytes() {
        let st = state("db-list-size");
        let st = st.with_runner(Arc::new(MockRunner::new().stub_ok("mysql", "app\t12\n")));
        let Json(v) = databases(
            State(st),
            auth(),
            Path("local".into()),
            Query(ListQuery {
                sizes: Some("1".into()),
                engine: None,
            }),
        )
        .await
        .unwrap();
        // MySQL 的固定 SQL 以 MiB 聚合，12 MiB → 字节。
        assert_eq!(v["items"][0]["bytes"], 12u64 * 1024 * 1024);
    }

    #[tokio::test]
    async fn databases_unknown_connection_is_404() {
        let st = state("db-list-404");
        let err = databases(
            State(st),
            auth(),
            Path("d_missing".into()),
            Query(ListQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.kind, "not_found");
    }

    #[tokio::test]
    async fn databases_connection_failure_is_503() {
        let st = state("db-list-503");
        let st = st.with_runner(Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 2003 (HY000): Can't connect to MySQL server on '127.0.0.1:3306' (111)\n",
            ),
        )));
        let err = databases(
            State(st),
            auth(),
            Path("local".into()),
            Query(ListQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.kind, "unavailable");
    }

    #[tokio::test]
    async fn users_map_mysql_host_and_superuser() {
        let st = state("db-users");
        let st = st.with_runner(Arc::new(
            MockRunner::new().stub_ok("mysql", "root\tlocalhost\napp\t%\n"),
        ));
        let Json(v) = users(
            State(st),
            auth(),
            Path("local".into()),
            Query(ListQuery::default()),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items[0]["name"], "root");
        assert_eq!(items[0]["host"], "localhost");
        assert_eq!(items[0]["superuser"], true);
        assert_eq!(items[1]["superuser"], false, "MySQL 只把 root 标超级用户");
    }

    #[tokio::test]
    async fn overview_returns_version_and_connection_count() {
        let st = state("db-overview");
        let st = st.with_runner(Arc::new(MockRunner::new().stub_seq(
            "mysql",
            vec![
                CmdOutput::ok("8.0.36\n"),
                CmdOutput::ok("Threads_connected\t7\n"),
            ],
        )));
        let Json(v) = overview(
            State(st),
            auth(),
            Path("local".into()),
            Query(ListQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(v["version"], "8.0.36");
        assert_eq!(v["connections"], 7);
    }

    // ---------------- 运行态诊断 / 进程 ----------------

    fn mysql_status_sample() -> &'static str {
        "Uptime\t100\nThreads_connected\t7\nThreads_running\t2\nSlow_queries\t3\nQuestions\t500\nAborted_connects\t1\nInnodb_buffer_pool_read_requests\t1000\nInnodb_buffer_pool_reads\t100\n"
    }

    #[tokio::test]
    async fn diagnostics_returns_typed_status_with_raw_counters() {
        let st = state("db-diagnostics");
        let st = st.with_runner(Arc::new(MockRunner::new().stub_seq(
            "mysql",
            vec![
                CmdOutput::ok("8.0.36\n"),
                CmdOutput::ok(mysql_status_sample()),
                CmdOutput::ok("max_connections\t151\n"),
            ],
        )));
        let Json(v) = diagnostics(
            State(st),
            auth(),
            Path("local".into()),
            Query(DiagnosticsQuery::default()),
        )
        .await
        .unwrap();

        assert_eq!(v["engine"], "mysql");
        assert_eq!(v["version"], "8.0.36");
        assert_eq!(v["uptime_secs"], 100);
        assert_eq!(v["connections"], 7);
        assert_eq!(v["max_connections"], 151);
        assert_eq!(v["active_sessions"], 2);
        assert_eq!(v["slow_queries"], 3);
        assert!(v["deadlocks"].is_null(), "MySQL 不适用死锁");
        assert!((v["qps"].as_f64().unwrap() - 5.0).abs() < 1e-9);
        assert!((v["cache_hit_ratio"].as_f64().unwrap() - 0.9).abs() < 1e-9);
        assert_eq!(v["counters"]["questions"], 500);
        assert_eq!(v["counters"]["buffer_pool_reads"], 100);
        assert!(
            !v.to_string().contains("Threads_connected"),
            "只返回类型化字段，不回显原始状态行"
        );
    }

    #[tokio::test]
    async fn processes_returns_items_and_honours_the_limit() {
        let st = state("db-processes");
        let st = st.with_runner(Arc::new(MockRunner::new().stub_ok(
            "mysql",
            "1\troot\tlocalhost\tapp\tQuery\t5\tSending data\tSELECT 1\n\
             2\teve\t10.0.0.2\tNULL\tSleep\t12\t\tNULL\n\
             3\tapp\t10.0.0.3\tshop\tQuery\t1\t\tSELECT 3\n",
        )));
        let Json(v) = processes(
            State(st),
            auth(),
            Path("local".into()),
            Query(ProcessesQuery {
                engine: Some("mysql".into()),
                limit: Some("2".into()),
            }),
        )
        .await
        .unwrap();

        assert_eq!(v["engine"], "mysql");
        assert_eq!(v["limit"], 2);
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], "1");
        assert_eq!(items[0]["user"], "root");
        assert_eq!(items[0]["database"], "app");
        assert_eq!(items[0]["command"], "Query");
        assert_eq!(items[0]["time_secs"], 5);
        assert_eq!(items[0]["state"], "Sending data");
        assert_eq!(items[0]["query"], "SELECT 1");
        assert!(items[1]["database"].is_null());
        assert!(items[1]["query"].is_null());
    }

    #[tokio::test]
    async fn processes_rejects_invalid_limit_before_connecting() {
        for raw in ["0", "201", "abc", "-1"] {
            let st = state("db-processes-bad-limit");
            let err = processes(
                State(st),
                auth(),
                Path("local".into()),
                Query(ProcessesQuery {
                    engine: Some("mysql".into()),
                    limit: Some(raw.into()),
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "limit={raw}");
            assert_eq!(err.kind, "invalid", "limit={raw}");
        }
    }

    #[tokio::test]
    async fn diagnostics_unknown_engine_is_400_and_missing_connection_is_404() {
        let st = state("db-diagnostics-errors");
        let err = diagnostics(
            State(st.clone()),
            auth(),
            Path("local".into()),
            Query(DiagnosticsQuery {
                engine: Some("oracle".into()),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);

        let err = diagnostics(
            State(st),
            auth(),
            Path("d_nope".into()),
            Query(DiagnosticsQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.kind, "not_found");
    }

    #[tokio::test]
    async fn diagnostics_upstream_failure_is_503_unavailable() {
        let st = state("db-diagnostics-503");
        let st = st.with_runner(Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 2002 (HY000): Can't connect to local MySQL server through socket '/run/mysqld/mysqld.sock' (2)\n",
            ),
        )));
        let err = diagnostics(
            State(st),
            auth(),
            Path("local".into()),
            Query(DiagnosticsQuery::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.kind, "unavailable");
    }

    /// 诊断 / 进程只接受 engine 与 limit；`?sql=` 这类参数在提取阶段就被拒绝。
    #[test]
    fn diagnostics_and_processes_reject_unknown_query_parameters() {
        use axum::extract::Query as AxumQuery;
        use axum::http::Uri;

        let uri: Uri = "/db/local/diagnostics?engine=mysql&sql=SELECT%201"
            .parse()
            .unwrap();
        assert!(AxumQuery::<DiagnosticsQuery>::try_from_uri(&uri).is_err());

        let uri: Uri = "/db/local/processes?limit=10&table=mysql.user"
            .parse()
            .unwrap();
        assert!(AxumQuery::<ProcessesQuery>::try_from_uri(&uri).is_err());
    }

    /// 路由级冒烟：两条新路径确实注册在 `/api` 下，认证后可达。
    #[tokio::test]
    async fn diagnostics_and_processes_routes_are_reachable_when_authed() {
        use axum::body::{Body, to_bytes};
        use axum::http::{Request, header};
        use std::net::SocketAddr;
        use tower::ServiceExt;
        use zaobot_core::auth::hash_token;

        let cfg = test_config("db-diagnostics-router");
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        let user_id = db.create_user("admin", "not-a-real-hash", false).unwrap();
        db.create_session(user_id, &hash_token("db-diag-token"), 3600, None, None)
            .unwrap();
        let st = AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new().stub_seq(
            "mysql",
            vec![
                CmdOutput::ok("8.0.36\n"),
                CmdOutput::ok(mysql_status_sample()),
                CmdOutput::ok("max_connections\t151\n"),
                CmdOutput::ok("1\troot\tlocalhost\tapp\tQuery\t5\t\tSELECT 1\n"),
            ],
        )));
        let app = crate::build_router(st);

        let get = |uri: &'static str| {
            let mut req = Request::builder()
                .uri(uri)
                .header(header::COOKIE, "zaobot_sid=db-diag-token")
                .body(Body::empty())
                .unwrap();
            req.extensions_mut()
                .insert(axum::extract::ConnectInfo(SocketAddr::from((
                    [203, 0, 113, 7],
                    5000,
                ))));
            req
        };

        let resp = app
            .clone()
            .oneshot(get("/api/db/local/diagnostics?engine=mysql"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["connections"], 7);
        assert_eq!(v["version"], "8.0.36");

        let resp = app
            .oneshot(get("/api/db/local/processes?engine=mysql&limit=2"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["items"][0]["query"], "SELECT 1");
        assert_eq!(v["limit"], 2);
    }

    // ---------------- 实例 / 备份 ----------------

    #[test]
    fn instances_json_exposes_both_database_components() {
        use zaobot_discover::{Component, Inventory};
        let mut mysql = Component::absent("mysql", "MySQL / MariaDB");
        mysql.present = true;
        mysql.running = Some(true);
        mysql.version = Some("8.0.36".into());
        mysql.summary = "宿主管理，服务运行中".into();
        let mut pg = Component::absent("postgres", "PostgreSQL");
        pg.present = true;
        pg.running = Some(false);
        pg.version = Some("16.4".into());
        let inv = Inventory {
            scanned_at: 1,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![mysql, pg],
        };
        let items = instances_json(&inv);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["engine"], "mysql");
        assert_eq!(items[0]["version"], "8.0.36");
        assert_eq!(items[1]["engine"], "postgres");
        assert_eq!(items[1]["running"], false);
    }

    // ---------------- 统一来源 ----------------

    fn db_component(
        kind: &'static str,
        label: &'static str,
        present: bool,
        running: bool,
        version: &str,
        socket: Option<&str>,
    ) -> zaobot_discover::Component {
        let mut c = zaobot_discover::Component::absent(kind, label);
        c.present = present;
        c.running = Some(running);
        c.version = Some(version.into());
        if let Some(socket) = socket {
            c.items.push(zaobot_discover::Item::new(
                label,
                format!("{version} · socket {socket}"),
                if running { "running" } else { "stopped" },
            ));
        }
        c
    }

    fn test_inventory(components: Vec<zaobot_discover::Component>) -> zaobot_discover::Inventory {
        zaobot_discover::Inventory {
            scanned_at: 1,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components,
        }
    }

    #[tokio::test]
    async fn sources_merge_and_sort_local_docker_remote() {
        // 没有 docker 桩：探测失败时回退登记状态（不 500），并给出 hint。
        let st = state("db-sources-merge").with_runner(Arc::new(MockRunner::new()));
        *st.inventory.write().await = Some(test_inventory(vec![
            db_component(
                "mysql",
                "MySQL / MariaDB",
                true,
                true,
                "8.0.36",
                Some("/run/mysqld/mysqld.sock"),
            ),
            // 未安装的引擎不列出来。
            db_component("postgres", "PostgreSQL", false, false, "16.4", None),
        ]));

        insert_managed_row(&st, "pg-one");
        st.db
            .upsert_app_instance(&zaobot_core::AppInstanceRow {
                id: "pg-one".into(),
                app_key: "postgres".into(),
                app_version: "19".into(),
                dir: "/tmp/pg-one".into(),
                ports_json: "[55432]".into(),
                created_at: 1,
                status: "running".into(),
            })
            .unwrap();
        insert_managed_row(&st, "pg-stopped");
        st.db
            .upsert_app_instance(&zaobot_core::AppInstanceRow {
                id: "pg-stopped".into(),
                app_key: "postgres".into(),
                app_version: "19".into(),
                dir: "/tmp/pg-stopped".into(),
                ports_json: "[55433]".into(),
                created_at: 2,
                status: "stopped".into(),
            })
            .unwrap();
        insert_managed_row(&st, "pg-missing");

        insert_row(&st, "d_remote_pg", "postgres", "pg.internal", 5432, None);
        insert_row(&st, "d_remote_mysql", "mysql", "mysql.internal", 3307, None);

        let Json(v) = sources(State(st.clone()), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        let ids = items
            .iter()
            .map(|i| i["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "local:mysql",
                "app:pg-missing",
                "app:pg-one",
                "app:pg-stopped",
                "conn:d_remote_mysql",
                "conn:d_remote_pg",
            ],
            "local → docker → remote，同组按 engine/name"
        );

        assert_eq!(items[0]["origin"], "local");
        assert_eq!(items[0]["connection_id"], "local");
        assert_eq!(items[0]["managed"], false);
        assert_eq!(items[0]["address"], "/run/mysqld/mysqld.sock");

        assert_eq!(items[1]["origin"], "docker");
        assert_eq!(items[1]["managed"], true);
        assert_eq!(items[1]["status"], "missing");
        assert_eq!(items[1]["note"], "应用实例已不存在");
        assert_eq!(items[1]["address"], "127.0.0.1:55432");
        assert_eq!(items[2]["status"], "running");
        assert_eq!(items[2]["instance"], "pg-one");
        assert_eq!(items[2]["connection_id"], "app:pg-one");
        assert_eq!(items[3]["status"], "stopped");

        assert_eq!(items[4]["origin"], "remote");
        assert_eq!(items[4]["status"], "unknown");
        assert_eq!(items[4]["address"], "mysql.internal:3307");
        assert_eq!(items[5]["connection_id"], "d_remote_pg");

        let hints = v["hints"].as_array().unwrap();
        assert_eq!(hints.len(), 2, "{hints:?}");
        assert!(hints[0].as_str().unwrap().contains("pg-missing"));
        assert!(
            hints[1].as_str().unwrap().contains("Docker 状态不可用")
                && hints[1].as_str().unwrap().contains("登记状态"),
            "{hints:?}"
        );
        // 响应里不能出现口令或密文。
        let text = v.to_string();
        assert!(!text.contains(DB_SENTINEL), "{text}");
        assert!(!text.contains(&encrypted_hex(&st, DB_SENTINEL)), "{text}");
    }

    #[tokio::test]
    async fn sources_docker_uses_live_container_status() {
        let st = state("db-sources-live").with_runner(docker_runner(&[
            container_line("pg-live-1", "pg-live", "/tmp/pg-live", "exited"),
            container_line("pg-up-1", "pg-up", "/tmp/pg-up", "running"),
        ]));
        *st.inventory.write().await = Some(test_inventory(vec![]));
        // 登记状态与容器实时状态相反，响应必须以后者为准。
        insert_app_instance(&st, "pg-live", "postgres", "/tmp/pg-live", 55432, "running");
        insert_app_instance(&st, "pg-up", "postgres", "/tmp/pg-up", 55433, "stopped");
        insert_managed_row(&st, "pg-live");
        insert_managed_row(&st, "pg-up");

        let Json(v) = sources(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        let status = |id: &str| {
            items
                .iter()
                .find(|i| i["id"] == id)
                .unwrap_or_else(|| panic!("缺少 {id}：{v}"))["status"]
                .as_str()
                .unwrap()
        };
        assert_eq!(
            status("app:pg-live"),
            "stopped",
            "exited 容器必须显示 stopped"
        );
        assert_eq!(
            status("app:pg-up"),
            "running",
            "running 容器必须显示 running"
        );
        assert!(
            v["hints"].as_array().unwrap().is_empty(),
            "Docker 可用时不该有回退 hint：{v}"
        );
    }

    #[tokio::test]
    async fn sources_docker_falls_back_to_registered_status_when_unavailable() {
        // 没有 docker 桩：Docker 探测失败，登记状态原样返回并提示原因。
        let st = state("db-sources-fallback").with_runner(Arc::new(MockRunner::new()));
        *st.inventory.write().await = Some(test_inventory(vec![]));
        insert_app_instance(
            &st,
            "pg-running",
            "postgres",
            "/tmp/pg-running",
            55432,
            "running",
        );
        insert_app_instance(
            &st,
            "pg-stopped",
            "postgres",
            "/tmp/pg-stopped",
            55433,
            "stopped",
        );
        insert_managed_row(&st, "pg-running");
        insert_managed_row(&st, "pg-stopped");

        let Json(v) = sources(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        let status = |id: &str| {
            items
                .iter()
                .find(|i| i["id"] == id)
                .unwrap_or_else(|| panic!("缺少 {id}：{v}"))["status"]
                .as_str()
                .unwrap()
        };
        assert_eq!(status("app:pg-running"), "running");
        assert_eq!(status("app:pg-stopped"), "stopped");
        let hints = v["hints"].as_array().unwrap();
        assert!(
            hints
                .iter()
                .any(|h| h.as_str().unwrap().contains("Docker 状态不可用")),
            "{hints:?}"
        );
    }

    #[tokio::test]
    async fn sources_empty_when_nothing_installed_or_saved() {
        let st = state("db-sources-empty").with_runner(Arc::new(MockRunner::new()));
        *st.inventory.write().await = Some(test_inventory(vec![]));
        let Json(v) = sources(State(st), auth()).await.unwrap();
        assert!(v["items"].as_array().unwrap().is_empty());
        assert!(v["hints"].as_array().unwrap().is_empty());
    }

    // ---------------- 应用绑定（C41-02） ----------------

    fn binding_create_req(
        source: &str,
        database: &str,
        username: &str,
        kind: &str,
        target: &str,
    ) -> BindingCreateReq {
        BindingCreateReq {
            source_id: source.into(),
            database: database.into(),
            username: username.into(),
            target_kind: kind.into(),
            target_id: target.into(),
            note: Some("夹具".into()),
        }
    }

    #[tokio::test]
    async fn db_bindings_crud_filter_duplicate_and_audit_without_secrets() {
        let runner = Arc::new(MockRunner::new());
        let st = state("db-bindings-crud").with_runner(runner.clone());
        insert_managed_row(&st, "pg-one");
        insert_row(
            &st,
            "d_remote",
            "postgres",
            "pg.internal",
            5432,
            Some(DB_SENTINEL),
        );

        let Json(created) = create_binding(
            State(st.clone()),
            auth(),
            ip(),
            Json(binding_create_req(
                "app:pg-one",
                "app",
                "appuser",
                "site",
                "example.com",
            )),
        )
        .await
        .unwrap();
        let item = &created["item"];
        assert_eq!(item["source_id"], "app:pg-one");
        assert_eq!(item["engine"], "postgres", "引擎由来源决定");
        assert_eq!(item["database"], "app");
        assert_eq!(item["username"], "appuser");
        assert_eq!(item["target_kind"], "site");
        assert_eq!(item["note"], "夹具");
        assert!(item["id"].as_str().unwrap().starts_with("b_"));
        let first_id = item["id"].as_str().unwrap().to_string();

        let Json(second) = create_binding(
            State(st.clone()),
            auth(),
            ip(),
            Json(binding_create_req(
                "conn:d_remote",
                "analytics",
                "reader",
                "app",
                "shop",
            )),
        )
        .await
        .unwrap();
        assert_eq!(second["item"]["engine"], "postgres");
        assert_ne!(
            second["item"]["id"],
            first_id.as_str(),
            "id 由服务端生成且唯一"
        );

        // 筛选：source / target_kind / target_id。
        let Json(all) = list_bindings(State(st.clone()), auth(), Query(BindingsQuery::default()))
            .await
            .unwrap();
        assert_eq!(all["items"].as_array().unwrap().len(), 2);
        let Json(by_source) = list_bindings(
            State(st.clone()),
            auth(),
            Query(BindingsQuery {
                source: Some("app:pg-one".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(by_source["items"].as_array().unwrap().len(), 1);
        assert_eq!(by_source["items"][0]["id"], first_id.as_str());
        let Json(by_target) = list_bindings(
            State(st.clone()),
            auth(),
            Query(BindingsQuery {
                target_kind: Some("app".into()),
                target_id: Some("shop".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(by_target["items"].as_array().unwrap().len(), 1);
        assert_eq!(by_target["items"][0]["target_id"], "shop");

        // 重复五元组 → 409。
        let dup = create_binding(
            State(st.clone()),
            auth(),
            ip(),
            Json(binding_create_req(
                "app:pg-one",
                "app",
                "appuser",
                "site",
                "example.com",
            )),
        )
        .await
        .unwrap_err();
        assert_eq!(dup.status, StatusCode::CONFLICT);
        assert!(dup.message.contains("已存在"), "{}", dup.message);

        // PATCH 只动目标/备注。
        let Json(patched) = update_binding(
            State(st.clone()),
            auth(),
            Path(first_id.clone()),
            Json(BindingPatchReq {
                note: Some("改过".into()),
                target_kind: Some("manual".into()),
                target_id: Some("备注目标".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(patched["item"]["target_kind"], "manual");
        assert_eq!(patched["item"]["target_id"], "备注目标");
        assert_eq!(patched["item"]["note"], "改过");
        assert_eq!(patched["item"]["database"], "app", "库不可变");
        assert_eq!(patched["item"]["username"], "appuser", "用户不可变");

        // DELETE 后 404。
        let Json(deleted) = delete_binding(State(st.clone()), auth(), ip(), Path(first_id.clone()))
            .await
            .unwrap();
        assert_eq!(deleted["ok"], true);
        let missing = delete_binding(State(st.clone()), auth(), ip(), Path(first_id.clone()))
            .await
            .unwrap_err();
        assert_eq!(missing.status, StatusCode::NOT_FOUND);

        // 审计只有元数据，没有口令/密文；也没有触发任何命令。
        let audit = st.db.recent_audit(10).unwrap();
        assert!(audit.iter().any(|a| a.action == "db_binding_created"));
        assert!(audit.iter().any(|a| a.action == "db_binding_deleted"));
        let detail = audit
            .iter()
            .map(|a| a.detail.clone().unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!detail.contains(DB_SENTINEL), "{detail}");
        assert!(
            !detail.contains(&encrypted_hex(&st, DB_SENTINEL)),
            "{detail}"
        );
        // state() 的 runner 是 MockRunner；绑定不探库、不跑命令。
        assert_eq!(runner.specs().len(), 0);
    }

    #[tokio::test]
    async fn db_bindings_rejects_unknown_source_bad_ident_and_bad_target() {
        let st = state("db-bindings-invalid");
        insert_managed_row(&st, "pg-one");
        insert_row(&st, "d_remote", "mysql", "mysql.internal", 3307, None);

        for req in [
            binding_create_req("app:missing", "app", "appuser", "site", "example.com"),
            binding_create_req("conn:missing", "app", "appuser", "site", "example.com"),
            binding_create_req("local:oracle", "app", "appuser", "site", "example.com"),
            binding_create_req("nonsense", "app", "appuser", "site", "example.com"),
            // Docker 受管连接必须走 app:<instance>，不能按手工连接引用。
            binding_create_req("conn:app:pg-one", "app", "appuser", "site", "example.com"),
            // PostgreSQL 来源不接受大写库名/用户名。
            binding_create_req("app:pg-one", "AppDB", "appuser", "site", "example.com"),
            binding_create_req("app:pg-one", "app", "AppUser", "site", "example.com"),
            binding_create_req("app:pg-one", "", "appuser", "site", "example.com"),
            binding_create_req("app:pg-one", "app", "appuser", "worker", "example.com"),
            binding_create_req("app:pg-one", "app", "appuser", "site", ""),
        ] {
            let err = create_binding(State(st.clone()), auth(), ip(), Json(req))
                .await
                .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{}", err.message);
        }

        // MySQL 来源允许大写，证明引擎规则来自来源而不是全局写死。
        let Json(ok) = create_binding(
            State(st),
            auth(),
            ip(),
            Json(binding_create_req(
                "conn:d_remote",
                "AppDB",
                "AppUser",
                "manual",
                "x",
            )),
        )
        .await
        .unwrap();
        assert_eq!(ok["item"]["engine"], "mysql");
    }

    /// M17-06b：MySQL 新备份是未压缩 `.sql`；早期误用 `.sql.gz` 后缀的文件
    /// 不再接受。PostgreSQL 仍是 `.dump`。
    #[test]
    fn backup_suffix_and_name_reject_rejected_sql_gz() {
        assert_eq!(backup_suffix(DbEngine::MySql), ".sql");
        assert_eq!(backup_suffix(DbEngine::Postgres), ".dump");

        assert!(is_backup_name("app-1.sql", "app", DbEngine::MySql));
        assert!(
            !is_backup_name("app-1.sql.gz", "app", DbEngine::MySql),
            ".sql.gz 不再接受"
        );
        assert!(!is_backup_name("app-1.gz", "app", DbEngine::MySql));
        assert!(!is_backup_name("app-1.dump", "app", DbEngine::MySql));
        assert!(is_backup_name("app-1.dump", "app", DbEngine::Postgres));
        assert!(!is_backup_name("app-1.sql", "app", DbEngine::Postgres));
    }

    /// MySQL 只把 `.sql` 收进清单；`.sql.gz` 等历史后缀不再列出。
    #[test]
    fn backup_list_accepts_sql_and_rejects_rejected_sql_gz_for_mysql() {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-db-backups-sql-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "app-20260101-000000.sql",
            "app-20260102-000000.sql.gz",
            "app-20260103-000000.gz",
            "app-20260104-000000.sql.bak",
            "app-20260105-000000.dump",
        ] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        let mut names: Vec<String> = list_backup_files(&dir, "app", DbEngine::MySql)
            .unwrap()
            .into_iter()
            .map(|i| i.file)
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec!["app-20260101-000000.sql"],
            "只收 .sql，.sql.gz 不再列出"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_list_filters_by_engine_and_database_prefix() {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-db-backups-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for name in [
            "app-20260101-000000.sql",
            "app-20260102-000000.sql",
            "appliance-20260101-000000.sql",
            "app-20260101-000000.tar",
            "other-20260101-000000.sql",
        ] {
            fs::write(dir.join(name), b"x").unwrap();
        }
        let items = list_backup_files(&dir, "app", DbEngine::MySql).unwrap();
        let names: Vec<&str> = items.iter().map(|i| i.file.as_str()).collect();
        assert_eq!(
            names,
            vec!["app-20260102-000000.sql", "app-20260101-000000.sql"],
            "只按 `app-` 前缀 + .sql：appliance / .dump / 其它库都不列"
        );
        assert_eq!(items[0].bytes, 1);
        assert!(items[0].created_at > 0);

        // PostgreSQL 用 .dump 后缀，同一个目录里的 .sql 不出现。
        fs::write(dir.join("app-pg.dump"), b"x").unwrap();
        let pg = list_backup_files(&dir, "app", DbEngine::Postgres).unwrap();
        assert_eq!(
            pg.iter().map(|i| i.file.as_str()).collect::<Vec<_>>(),
            vec!["app-pg.dump"]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn backups_handler_lists_only_the_requested_database() {
        let st = state("db-backups");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("app-1.sql"), b"abc").unwrap();
        fs::write(dir.join("other-1.sql"), b"abc").unwrap();

        let Json(v) = backups(
            State(st.clone()),
            auth(),
            Path("local".into()),
            Query(BackupsQuery {
                engine: Some("mysql".into()),
                database: Some("app".into()),
            }),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["file"], "app-1.sql");
        assert_eq!(items[0]["bytes"], 3);

        // 路径参数不存在：库名里带穿越字符会被 newtype 拒绝，而不是拼路径。
        let err = backups(
            State(st),
            auth(),
            Path("local".into()),
            Query(BackupsQuery {
                engine: Some("mysql".into()),
                database: Some("../../etc".into()),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn backups_unknown_connection_is_404() {
        let st = state("db-backups-404");
        let err = backups(
            State(st),
            auth(),
            Path("d_gone".into()),
            Query(BackupsQuery {
                engine: None,
                database: Some("app".into()),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    // ---------------- 备份删除（M17-04b） ----------------

    fn delete_query(engine: &str, database: &str) -> BackupsQuery {
        BackupsQuery {
            engine: Some(engine.into()),
            database: Some(database.into()),
        }
    }

    fn delete_req(name: &str) -> DeleteBackupReq {
        DeleteBackupReq {
            confirm: name.into(),
        }
    }

    #[tokio::test]
    async fn delete_backup_removes_the_file_and_audits() {
        let st = state("db-backup-delete");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let name = "app-20261123-120000.sql";
        let keep = "app-20261123-130000.sql";
        fs::write(dir.join(name), b"dump").unwrap();
        fs::write(dir.join(keep), b"dump").unwrap();

        let Json(v) = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(!dir.join(name).exists(), "指定的备份要删掉");
        assert!(dir.join(keep).exists(), "同库的其它备份不能动");

        let audit = st.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|r| r.action == "db_backup_deleted")
            .expect("删备份必须审计");
        let detail = row.detail.as_deref().unwrap();
        for want in ["local", "mysql", "app", name] {
            assert!(detail.contains(want), "审计缺 {want}：{detail}");
        }
        assert!(
            !detail.contains(&format!("{}", st.cfg.data_dir.display())),
            "审计不能写完整路径：{detail}"
        );
        assert_eq!(
            audit
                .iter()
                .filter(|r| r.action == "db_backup_deleted")
                .count(),
            1
        );

        // 清单仍正常：只剩没删的那份。
        let Json(listed) = backups(
            State(st.clone()),
            auth(),
            Path("local".into()),
            Query(delete_query("mysql", "app")),
        )
        .await
        .unwrap();
        let files: Vec<&str> = listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["file"].as_str().unwrap())
            .collect();
        assert_eq!(files, vec![keep]);
    }

    /// MySQL 只接受 `.sql`：历史 `.sql.gz` 不再允许删除。
    #[tokio::test]
    async fn delete_backup_rejects_rejected_sql_gz() {
        let st = state("db-backup-delete-rejected");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let name = "app-20261123-120000.sql.gz";
        fs::write(dir.join(name), b"dump").unwrap();

        let err = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(dir.join(name).exists(), ".sql.gz 不能再删");
    }

    /// PostgreSQL 备份仍是 `pg_dump -Fc` 的 `.dump`，删除路径同样接受它。
    #[tokio::test]
    async fn delete_backup_postgres_accepts_dump_suffix() {
        let st = state("db-backup-delete-pg");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::Postgres);
        fs::create_dir_all(&dir).unwrap();
        let name = "app-20261123-120000.dump";
        fs::write(dir.join(name), b"PGDMP").unwrap();

        let Json(v) = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("postgres", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(!dir.join(name).exists(), "PG 的 .dump 备份应能删除");
    }

    #[tokio::test]
    async fn delete_backup_confirm_mismatch_is_400_and_keeps_file() {
        let st = state("db-backup-delete-confirm");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let name = "app-20261123-120000.sql";
        fs::write(dir.join(name), b"dump").unwrap();

        let err = delete_backup(
            State(st),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req("app-other.sql")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(dir.join(name).exists(), "confirm 不匹配不能删");
    }

    #[tokio::test]
    async fn delete_backup_rejects_traversal_illegal_suffix_and_prefix_mismatch() {
        let st = state("db-backup-delete-names");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        // 穿越目标真实存在：若校验有漏洞，这个文件会消失。
        fs::write(st.cfg.data_dir.join("escape.sql"), b"x").unwrap();

        let cases = [
            ("../app-1.sql", "app"),
            ("app-../../escape.sql", "app"),
            ("app-1.tar.gz", "app"),
            ("app-1.gz", "app"),
            ("app-1.sql.gz", "app"),
            ("app-1.dump", "app"),
            ("other-1.sql", "app"),
            ("app-1.sql", "appliance"),
            (".", "app"),
            ("app-1.SQL", "app"),
        ];
        for (file, database) in cases {
            let err = delete_backup(
                State(st.clone()),
                auth(),
                ip(),
                Path(("local".into(), file.into())),
                Query(delete_query("mysql", database)),
                Json(delete_req(file)),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "`{file}` 应当 400");
        }
        assert!(
            st.cfg.data_dir.join("escape.sql").exists(),
            "路径穿越不能碰到备份目录外的文件"
        );
    }

    #[tokio::test]
    async fn delete_backup_requires_an_explicit_engine() {
        let st = state("db-backup-delete-engine");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let name = "app-1.sql";
        fs::write(dir.join(name), b"x").unwrap();

        let err = delete_backup(
            State(st),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(BackupsQuery {
                engine: None,
                database: Some("app".into()),
            }),
            Json(delete_req(name)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(dir.join(name).exists());
    }

    #[tokio::test]
    async fn delete_backup_missing_file_is_404() {
        let st = state("db-backup-delete-404");
        fs::create_dir_all(backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql)).unwrap();
        let name = "app-missing.sql";
        let err = delete_backup(
            State(st),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn delete_backup_unknown_connection_is_404() {
        let st = state("db-backup-delete-conn");
        let name = "app-1.sql";
        let err = delete_backup(
            State(st),
            auth(),
            ip(),
            Path(("d_gone".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn delete_backup_rejects_a_directory() {
        let st = state("db-backup-delete-dir");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let name = "app-20261123-120000.sql";
        fs::create_dir_all(dir.join(name)).unwrap();

        let err = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(dir.join(name).is_dir(), "目录不能被删掉");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn delete_backup_rejects_a_symlink_without_following_it() {
        use std::os::unix::fs::symlink;
        let st = state("db-backup-delete-symlink");
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let outside = st.cfg.data_dir.join("outside-target.sql");
        fs::write(&outside, b"keep").unwrap();
        let name = "app-link.sql";
        symlink(&outside, dir.join(name)).unwrap();

        let err = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("local".into(), name.into())),
            Query(delete_query("mysql", "app")),
            Json(delete_req(name)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(outside.exists(), "软链指向的文件不能被删");
        assert!(
            std::fs::symlink_metadata(dir.join(name))
                .unwrap()
                .file_type()
                .is_symlink(),
            "软链本身也不能删"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ensure_backup_dirs_creates_four_0770_dirs() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "zaobot-db-dirs-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        ensure_backup_dirs(&root);
        for rel in [
            "backups",
            "backups/db",
            "backups/db/mysql",
            "backups/db/postgres",
        ] {
            let p = root.join(rel);
            assert!(p.is_dir(), "缺目录 {rel}");
            let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o770, "{rel} 的权限应当是 0770（实际 {mode:o}）");
        }
        let _ = fs::remove_dir_all(&root);
    }

    // ---------------- 备份完整性校验（C27-04，只读） ----------------

    fn backup_query(engine: &str, database: &str) -> BackupsQuery {
        BackupsQuery {
            engine: Some(engine.into()),
            database: Some(database.into()),
        }
    }

    fn write_verify_file(st: &AppState, engine: DbEngine, name: &str, bytes: &[u8]) -> PathBuf {
        let dir = backup_engine_dir(&st.cfg.data_dir, engine);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn verify_mysql_sql_only_checks_non_empty_without_commands() {
        let runner = Arc::new(MockRunner::new());
        let st = state("db-verify-sql").with_runner(runner.clone());
        let name = "app-20261206-120000.sql";
        let path = write_verify_file(&st, DbEngine::MySql, name, b"INSERT INTO t VALUES (1);\n");

        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), name.into())),
            Query(backup_query("mysql", "app")),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["file"], name);
        assert_eq!(v["bytes"], b"INSERT INTO t VALUES (1);\n".len() as u64);
        assert_eq!(v["engine"], "mysql");
        assert_eq!(v["note"], "仅校验非空，未连接数据库");
        assert!(
            runner.specs().is_empty() && runner.calls().is_empty(),
            ".sql 只读非空判断，不该跑任何命令"
        );
        assert!(path.exists(), "校验不能删除文件");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn verify_mysql_empty_sql_is_ok_false() {
        let st = state("db-verify-sql-empty").with_runner(Arc::new(MockRunner::new()));
        let name = "app-20261206-120000.sql";
        write_verify_file(&st, DbEngine::MySql, name, b"");

        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), name.into())),
            Query(backup_query("mysql", "app")),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["bytes"], 0);
        assert!(v["note"].as_str().unwrap().contains("空"), "{v}");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn verify_postgres_dump_uses_pg_restore_list_and_fails_softly() {
        let name = "app-20261206-120000.dump";
        let runner = Arc::new(MockRunner::new().stub_ok(
            "pg_restore",
            ";\n; Archive created at 2026-12-06\n2; 2615 2200 TABLE public t app\n",
        ));
        let st = state("db-verify-pg").with_runner(runner.clone());
        let path = write_verify_file(&st, DbEngine::Postgres, name, b"PGDMP...");

        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), name.into())),
            Query(backup_query("postgres", "app")),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["engine"], "postgres");
        let specs = runner.specs();
        assert_eq!(specs.len(), 1, "{specs:?}");
        assert_eq!(specs[0].program, "pg_restore");
        assert_eq!(
            specs[0].args,
            vec![
                "--list".to_string(),
                path.canonicalize().unwrap().to_string_lossy().to_string()
            ]
        );
        assert_eq!(specs[0].timeout, std::time::Duration::from_secs(30));
        assert!(path.exists(), "校验不能删除文件");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);

        // 非零退出 / stdout 为空：200 + ok=false + 规定 note。
        for (label, out) in [
            (
                "fail",
                CmdOutput::fail(1, "input file does not appear to be a valid archive"),
            ),
            ("empty", CmdOutput::ok("")),
        ] {
            let runner = Arc::new(MockRunner::new().stub("pg_restore", out));
            let st = state(&format!("db-verify-pg-{label}")).with_runner(runner);
            write_verify_file(&st, DbEngine::Postgres, name, b"PGDMP...");
            let Json(v) = verify_backup(
                State(st.clone()),
                auth(),
                Path(("local".into(), name.into())),
                Query(backup_query("postgres", "app")),
            )
            .await
            .unwrap();
            assert_eq!(v["ok"], false, "{label}: {v}");
            assert_eq!(v["note"], "pg_restore 不可用或归档不可读", "{label}: {v}");
            let _ = fs::remove_dir_all(&st.cfg.data_dir);
        }

        // 没有 pg_restore（MockRunner 未打桩 → Unavailable）。
        let st = state("db-verify-pg-missing").with_runner(Arc::new(MockRunner::new()));
        write_verify_file(&st, DbEngine::Postgres, name, b"PGDMP...");
        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), name.into())),
            Query(backup_query("postgres", "app")),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["note"], "pg_restore 不可用或归档不可读");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn verify_backup_rejects_bad_names_missing_files_and_unknown_connections() {
        let st = state("db-verify-names").with_runner(Arc::new(MockRunner::new()));
        write_verify_file(&st, DbEngine::MySql, "app-1.sql", b"x");

        for (file, database) in [
            ("other-1.sql", "app"),
            ("app-1.dump", "app"),
            ("app-1.gz", "app"),
            ("app-1.sql.gz", "app"),
            ("app-1.sql", "appliance"),
            ("../app-1.sql", "app"),
            ("app-1.SQL", "app"),
        ] {
            let err = verify_backup(
                State(st.clone()),
                auth(),
                Path(("local".into(), file.into())),
                Query(backup_query("mysql", database)),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "`{file}` 应当 400");
        }

        // 合法名字但文件不存在：404。
        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), "app-20991231-000000.sql".into())),
            Query(backup_query("mysql", "app")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);

        // 未知连接：404（先于文件判断）。
        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("d_gone".into(), "app-1.sql".into())),
            Query(backup_query("mysql", "app")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);

        // 连接存储的引擎与请求不一致：400。
        insert_row(&st, "d_mysql", "mysql", "db.internal", 3306, None);
        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("d_mysql".into(), "app-1.sql".into())),
            Query(backup_query("postgres", "app")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verify_backup_rejects_symlink_file_and_symlinked_engine_dir() {
        use std::os::unix::fs::symlink;

        // 1) 备份文件是软链：400，不跟随、不跑工具。
        let runner = Arc::new(MockRunner::new());
        let st = state("db-verify-symlink").with_runner(runner.clone());
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(&dir).unwrap();
        let target = st.cfg.data_dir.join("outside.sql");
        fs::write(&target, b"keep").unwrap();
        let name = "app-20261206-120000.sql";
        symlink(&target, dir.join(name)).unwrap();

        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), name.into())),
            Query(backup_query("mysql", "app")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(target.exists(), "软链目标不能被删或改");
        assert!(runner.specs().is_empty(), "软链不能进入校验");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);

        // 2) 引擎备份目录本身是软链（canonicalize 越界）：400。
        let st = state("db-verify-escape").with_runner(Arc::new(MockRunner::new()));
        let outside_dir = st.cfg.data_dir.join("outside-db");
        fs::create_dir_all(&outside_dir).unwrap();
        let name = "app-1.sql";
        fs::write(outside_dir.join(name), b"x").unwrap();
        let dir = backup_engine_dir(&st.cfg.data_dir, DbEngine::MySql);
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        // AppState 启动时已建好引擎目录；换成软链前先移除空目录。
        fs::remove_dir(&dir).unwrap();
        symlink(&outside_dir, &dir).unwrap();

        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("local".into(), name.into())),
            Query(backup_query("mysql", "app")),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.status,
            StatusCode::BAD_REQUEST,
            "备份目录是软链必须拒绝"
        );
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    // ---------------- 鉴权 ----------------

    #[tokio::test]
    async fn all_db_routes_require_login() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let app = crate::build_router(state("db-auth"));
        let cases = [
            ("GET", "/api/db/instances"),
            ("GET", "/api/db/sources"),
            ("GET", "/api/db/bindings?source=app:pg"),
            ("POST", "/api/db/bindings"),
            ("PATCH", "/api/db/bindings/b_x"),
            ("DELETE", "/api/db/bindings/b_x"),
            ("GET", "/api/db/connections"),
            ("POST", "/api/db/connections"),
            ("PUT", "/api/db/connections/d_x"),
            ("DELETE", "/api/db/connections/d_x"),
            ("POST", "/api/db/connections/d_x/probe"),
            ("GET", "/api/db/local/databases"),
            ("GET", "/api/db/local/users"),
            ("GET", "/api/db/local/overview"),
            ("GET", "/api/db/local/diagnostics"),
            ("GET", "/api/db/local/processes?limit=10"),
            ("GET", "/api/db/local/backups?engine=mysql&database=app"),
            (
                "DELETE",
                "/api/db/local/backups/app-1.sql?engine=mysql&database=app",
            ),
            (
                "POST",
                "/api/db/local/backups/app-1.sql/verify?engine=mysql&database=app",
            ),
        ];
        for (method, uri) in cases {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri} 必须先过鉴权"
            );
        }
    }

    /// 接口响应里搜不到口令（夹具用已知串，正反两面都覆盖）。
    #[tokio::test]
    async fn connection_responses_never_contain_the_plaintext_password() {
        let st = state("db-secret-scan");
        let Json(created) = create_connection(
            State(st.clone()),
            auth(),
            ip(),
            Json(req("mysql", DB_SENTINEL)),
        )
        .await
        .unwrap();
        let Json(listed) = list_connections(State(st.clone()), auth()).await.unwrap();
        let combined = format!("{created}{listed}");
        assert!(!combined.contains(DB_SENTINEL), "{combined}");
        assert!(
            combined.contains("has_password"),
            "列表要有 has_ 字段：{combined}"
        );
        assert!(
            !combined.contains(&encrypted_hex(&st, DB_SENTINEL)),
            "响应里不能有密文"
        );
    }
}
