//! MCP connectors (ADR-068 v1): account-level external tool servers.
//!
//! All endpoints require a browser session (API keys are not in their scope
//! whitelist, so they get 403 upstream). Cross-user ids are always 404 — the
//! server never leaks whether another account's connector exists.
//!
//! Credentials are write-only: requests may carry a token, responses only ever
//! contain `auth_mode`. Every mutation writes a `connector_*` audit row whose
//! detail is limited to id / name / status.

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::mcp_client::{self, McpAuth, McpClient};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode as AxumStatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use zaobot_core::CoreError;
use zaobot_core::db::{McpConnectorRow, McpConnectorSummary, McpConnectorToolRow};
use zaobot_core::model::Identity;

const MAX_NAME_CHARS: usize = 60;
const MAX_TOKEN_CHARS: usize = 4096;
/// Cap for each tool-name array in the health report. A 200-tool connector must
/// not turn the test response into a large payload.
const MAX_HEALTH_TOOL_NAMES: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthWrite {
    pub mode: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub header_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorWrite {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub auth: Option<AuthWrite>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolAllowWrite {
    pub allowed: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantWrite {
    pub enabled: bool,
}

fn invalid(message: &str) -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::BAD_REQUEST,
        code: "invalid_connector",
        message: message.into(),
    }
}

fn connector_not_found() -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::NOT_FOUND,
        code: "connector_not_found",
        message: "连接器不存在或已被删除".into(),
    }
}

fn bot_not_found() -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::NOT_FOUND,
        code: "bot_not_found",
        message: "Bot 不存在或已归档，无法授权".into(),
    }
}

/// Quota / uniqueness violations from the DB use the same coded error as field
/// validation so the client has one code to show.
fn map_db_error(error: CoreError) -> ApiError {
    match error {
        CoreError::Invalid(message) => invalid(&message),
        other => other.into(),
    }
}

fn validate_name(raw: &str) -> ApiResult<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(invalid(
            "名称需为 1..60 个字符，且不能包含换行、制表符等控制字符",
        ));
    }
    Ok(name.to_string())
}

fn validate_endpoint(raw: &str) -> ApiResult<String> {
    let endpoint = raw.trim();
    mcp_client::validate_endpoint(endpoint).map_err(|_| {
        invalid("端点必须是 https URL（http 仅允许 localhost / 127.0.0.1 / ::1），且不能包含用户名或密码")
    })?;
    Ok(endpoint.to_string())
}

fn validate_token_value(token: &str) -> ApiResult<()> {
    if token.is_empty()
        || token.chars().count() > MAX_TOKEN_CHARS
        || token.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid(
            "凭据不能为空、不能超过 4096 个字符，且不能包含空白或控制字符",
        ));
    }
    Ok(())
}

fn validate_header_name(name: &str) -> ApiResult<()> {
    mcp_client::validate_auth_header_name(name).map_err(|_| {
        invalid("认证头名称只能是 1..64 位字母、数字或短横线，且不能是 Host / Content-Length / Transfer-Encoding / Connection")
    })
}

fn auth_mode(auth: &McpAuth) -> &'static str {
    match auth {
        McpAuth::None => "none",
        McpAuth::Bearer(_) => "bearer",
        McpAuth::Header { .. } => "header",
    }
}

fn encrypt_auth(state: &AppState, auth: &McpAuth) -> ApiResult<Vec<u8>> {
    mcp_client::encrypt_auth(&state.key, auth)
        .map_err(|error| ApiError::Internal(error.safe_message()))
}

fn auth_from_write(write: &AuthWrite) -> ApiResult<McpAuth> {
    match write.mode.as_str() {
        "none" => Ok(McpAuth::None),
        "bearer" => {
            let token = write
                .token
                .as_deref()
                .ok_or_else(|| invalid("Bearer 认证需要填写凭据"))?;
            validate_token_value(token)?;
            Ok(McpAuth::Bearer(token.to_string()))
        }
        "header" => {
            let name = write
                .header_name
                .as_deref()
                .ok_or_else(|| invalid("Header 认证需要填写请求头名称"))?;
            validate_header_name(name)?;
            let value = write
                .token
                .as_deref()
                .ok_or_else(|| invalid("Header 认证需要填写凭据"))?;
            validate_token_value(value)?;
            Ok(McpAuth::Header {
                name: name.to_string(),
                value: value.to_string(),
            })
        }
        _ => Err(invalid("认证方式只能是 none / bearer / header")),
    }
}

struct AuthResolution {
    mode: String,
    credential_enc: Option<Vec<u8>>,
    changed: bool,
}

/// PATCH auth semantics: omitted keeps the stored credential; `none` clears;
/// bearer/header with a token replaces; bearer/header without a token keeps
/// only when the mode is unchanged, otherwise it is an error.
fn resolve_auth_update(
    state: &AppState,
    current: &McpConnectorRow,
    write: Option<&AuthWrite>,
) -> ApiResult<AuthResolution> {
    let Some(write) = write else {
        return Ok(AuthResolution {
            mode: current.auth_mode.clone(),
            credential_enc: current.credential_enc.clone(),
            changed: false,
        });
    };
    match write.mode.as_str() {
        "none" => Ok(AuthResolution {
            mode: "none".into(),
            credential_enc: None,
            changed: current.auth_mode != "none" || current.credential_enc.is_some(),
        }),
        "bearer" | "header" => {
            if let Some(token) = write.token.as_deref() {
                validate_token_value(token)?;
                let auth = if write.mode == "header" {
                    let name = write
                        .header_name
                        .as_deref()
                        .ok_or_else(|| invalid("Header 认证需要填写请求头名称"))?;
                    validate_header_name(name)?;
                    McpAuth::Header {
                        name: name.to_string(),
                        value: token.to_string(),
                    }
                } else {
                    McpAuth::Bearer(token.to_string())
                };
                return Ok(AuthResolution {
                    mode: auth_mode(&auth).to_string(),
                    credential_enc: Some(encrypt_auth(state, &auth)?),
                    changed: true,
                });
            }
            if current.auth_mode == write.mode {
                return Ok(AuthResolution {
                    mode: current.auth_mode.clone(),
                    credential_enc: current.credential_enc.clone(),
                    changed: false,
                });
            }
            Err(invalid("切换认证方式时必须重新填写凭据"))
        }
        _ => Err(invalid("认证方式只能是 none / bearer / header")),
    }
}

fn require_connector(state: &AppState, user_id: i64, id: &str) -> ApiResult<McpConnectorRow> {
    state
        .db
        .get_mcp_connector(user_id, id)?
        .ok_or_else(connector_not_found)
}

fn summary_view(summary: &McpConnectorSummary) -> Value {
    json!({
        "id": summary.id,
        "name": summary.name,
        "endpoint": summary.endpoint,
        "enabled": summary.enabled,
        "status": summary.status,
        "auth_mode": summary.auth_mode,
        "tools_count": summary.tools_count,
        "allowed_count": summary.allowed_count,
        "grant_count": summary.grant_count,
        "last_checked_at": summary.last_checked_at,
        "last_error": summary.last_error,
    })
}

fn detail_view(state: &AppState, user_id: i64, id: &str) -> ApiResult<Value> {
    let summary = state
        .db
        .list_mcp_connectors(user_id)?
        .into_iter()
        .find(|connector| connector.id == id)
        .ok_or_else(connector_not_found)?;
    let tools: Vec<Value> = state
        .db
        .list_mcp_connector_tools(user_id, id)?
        .into_iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "read_only": tool.read_only,
                "allowed": tool.allowed,
            })
        })
        .collect();
    let grants: Vec<Value> = state
        .db
        .list_mcp_grants(user_id, id)?
        .unwrap_or_default()
        .into_iter()
        .map(|grant| json!({"bot_id": grant.bot_id, "enabled": grant.enabled}))
        .collect();
    let mut value = summary_view(&summary);
    value["tools"] = Value::Array(tools);
    value["grants"] = Value::Array(grants);
    Ok(value)
}

/// Audit detail never contains tokens, header values or response bodies.
fn audit_connector(
    state: &AppState,
    who: &Identity,
    ip: &str,
    action: &str,
    row: &McpConnectorRow,
) -> ApiResult<()> {
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        action,
        Some(&format!("{} ({}) status={}", row.name, row.id, row.status)),
    )?;
    Ok(())
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<Json<Value>> {
    // Computer-owned connectors are managed from the cloud computer page; the
    // connector list shows manual ones only. Detail/test/tools/grants still
    // resolve any connector by id (see `detail_view`).
    let items: Vec<Value> = state
        .db
        .list_manual_mcp_connectors(who.user_id)?
        .iter()
        .map(summary_view)
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ConnectorWrite>,
) -> ApiResult<(AxumStatusCode, Json<Value>)> {
    let name = req.name.as_deref().ok_or_else(|| invalid("name 必填"))?;
    let name = validate_name(name)?;
    let endpoint = req
        .endpoint
        .as_deref()
        .ok_or_else(|| invalid("endpoint 必填"))?;
    let endpoint = validate_endpoint(endpoint)?;
    let auth = match req.auth.as_ref() {
        Some(write) => auth_from_write(write)?,
        None => McpAuth::None,
    };
    let credential_enc = match &auth {
        McpAuth::None => None,
        other => Some(encrypt_auth(&state, other)?),
    };
    let row = state
        .db
        .create_mcp_connector(
            who.user_id,
            &name,
            &endpoint,
            auth_mode(&auth),
            credential_enc.as_deref(),
            req.enabled.unwrap_or(false),
        )
        .map_err(map_db_error)?;
    audit_connector(&state, &who, &ip, "connector_created", &row)?;
    let detail = detail_view(&state, who.user_id, &row.id)?;
    Ok((AxumStatusCode::CREATED, Json(json!({ "item": detail }))))
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_connector(&state, who.user_id, &id)?;
    Ok(Json(
        json!({"item": detail_view(&state, who.user_id, &id)?}),
    ))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<ConnectorWrite>,
) -> ApiResult<Json<Value>> {
    let current = require_connector(&state, who.user_id, &id)?;

    let name = match req.name.as_deref() {
        Some(raw) => validate_name(raw)?,
        None => current.name.clone(),
    };
    let endpoint = match req.endpoint.as_deref() {
        Some(raw) => validate_endpoint(raw)?,
        None => current.endpoint.clone(),
    };
    let auth = resolve_auth_update(&state, &current, req.auth.as_ref())?;
    let enabled = req.enabled.unwrap_or(current.enabled);

    let mut updated = current.clone();
    updated.name = name;
    updated.endpoint = endpoint;
    updated.auth_mode = auth.mode;
    updated.credential_enc = auth.credential_enc;
    updated.enabled = enabled;

    // Endpoint/auth changes invalidate the discovered tool set and its
    // allowlist; rename and enable toggle do not.
    let reset = updated.endpoint != current.endpoint || auth.changed;
    if reset {
        updated.status = "untested".into();
        updated.last_error = None;
        updated.last_checked_at = None;
    }
    if !state.db.update_mcp_connector(&updated)? {
        return Err(connector_not_found());
    }
    if reset {
        state
            .db
            .replace_mcp_connector_tools(who.user_id, &id, &[])?;
    }
    let row = require_connector(&state, who.user_id, &id)?;
    audit_connector(&state, &who, &ip, "connector_updated", &row)?;
    Ok(Json(
        json!({"item": detail_view(&state, who.user_id, &id)?}),
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let row = require_connector(&state, who.user_id, &id)?;
    if !state.db.delete_mcp_connector(who.user_id, &id)? {
        return Err(connector_not_found());
    }
    audit_connector(&state, &who, &ip, "connector_deleted", &row)?;
    Ok(Json(json!({"ok": true})))
}

/// Truncate one name list to [`MAX_HEALTH_TOOL_NAMES`] and report whether
/// anything was dropped.
fn bounded_names(mut names: Vec<String>) -> (Vec<String>, bool) {
    let truncated = names.len() > MAX_HEALTH_TOOL_NAMES;
    names.truncate(MAX_HEALTH_TOOL_NAMES);
    (names, truncated)
}

/// Compare the stored tool set with a fresh discovery result.
///
/// Only the definition fields are compared: description, serialized
/// `input_schema` and `read_only`. `allowed` is the user's allowlist intent, not
/// server-provided schema, so changing it never counts as schema drift. Names
/// are returned sorted so repeated checks with the same input are identical.
fn schema_health_diff(
    old_tools: &[McpConnectorToolRow],
    new_tools: &[mcp_client::McpTool],
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let old_by_name: HashMap<&str, &McpConnectorToolRow> = old_tools
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    let new_names: HashSet<&str> = new_tools.iter().map(|tool| tool.name.as_str()).collect();

    let mut added = Vec::new();
    let mut changed = Vec::new();
    for tool in new_tools {
        let Some(old) = old_by_name.get(tool.name.as_str()) else {
            added.push(tool.name.clone());
            continue;
        };
        let schema = serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".into());
        if old.description != tool.description
            || old.input_schema != schema
            || old.read_only != tool.read_only
        {
            changed.push(tool.name.clone());
        }
    }
    let mut removed: Vec<String> = old_tools
        .iter()
        .filter(|tool| !new_names.contains(tool.name.as_str()))
        .map(|tool| tool.name.clone())
        .collect();

    added.sort_unstable();
    removed.sort_unstable();
    changed.sort_unstable();
    (added, removed, changed)
}

/// Credential-free health summary of one manual check. Only tool names and
/// counts are serialized here; descriptions, schemas and credentials never
/// enter this object.
#[allow(clippy::too_many_arguments)]
fn health_view(
    status: &str,
    error: Option<&str>,
    checked_at: i64,
    latency_ms: u64,
    tools_count: usize,
    added: Vec<String>,
    removed: Vec<String>,
    changed: Vec<String>,
) -> Value {
    let (added, added_truncated) = bounded_names(added);
    let (removed, removed_truncated) = bounded_names(removed);
    let (changed, changed_truncated) = bounded_names(changed);
    json!({
        "status": status,
        "error": error,
        "checked_at": checked_at,
        "latency_ms": latency_ms,
        "tools_count": tools_count,
        "added": added,
        "removed": removed,
        "changed": changed,
        "truncated": added_truncated || removed_truncated || changed_truncated,
    })
}

async fn discover_for(
    state: &AppState,
    row: &McpConnectorRow,
) -> Result<Vec<mcp_client::McpTool>, String> {
    let endpoint = mcp_client::validate_endpoint(&row.endpoint)
        .map_err(|_| "端点无效或不在允许范围内".to_string())?;
    let auth = mcp_client::decrypt_auth(&state.key, &row.auth_mode, row.credential_enc.as_deref())
        .map_err(|error| error.safe_message())?;
    let client = McpClient::new(endpoint, auth)
        .await
        .map_err(|error| error.safe_message())?;
    client
        .discover()
        .await
        .map_err(|error| error.safe_message())
}

pub async fn test_connection(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let row = require_connector(&state, who.user_id, &id)?;
    let checked_at = zaobot_playbook::time::now_secs();
    // Read the previous discovery before touching the network: the diff must
    // describe what the Bot saw, and a failed check must leave it untouched.
    let old_tools = state.db.list_mcp_connector_tools(who.user_id, &id)?;
    let started = Instant::now();
    let discovered = discover_for(&state, &row).await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (status, error, health) = match discovered {
        Ok(tools) => {
            let (added, removed, changed) = schema_health_diff(&old_tools, &tools);
            let health = health_view(
                "connected",
                None,
                checked_at,
                latency_ms,
                tools.len(),
                added,
                removed,
                changed,
            );
            let tools: Vec<(String, String, String, Option<bool>)> = tools
                .into_iter()
                .map(|tool| {
                    (
                        tool.name,
                        tool.description,
                        serde_json::to_string(&tool.input_schema).unwrap_or_else(|_| "{}".into()),
                        tool.read_only,
                    )
                })
                .collect();
            state
                .db
                .replace_mcp_connector_tools(who.user_id, &id, &tools)?;
            ("connected", None, health)
        }
        Err(message) => {
            let health = health_view(
                "error",
                Some(&message),
                checked_at,
                latency_ms,
                0,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            );
            ("error", Some(message), health)
        }
    };
    if !state.db.set_mcp_connector_status(
        who.user_id,
        &id,
        status,
        error.as_deref(),
        Some(checked_at),
    )? {
        return Err(connector_not_found());
    }
    let row = require_connector(&state, who.user_id, &id)?;
    audit_connector(&state, &who, &ip, "connector_tested", &row)?;
    Ok(Json(json!({
        "item": detail_view(&state, who.user_id, &id)?,
        "health": health,
    })))
}

pub async fn set_tool_allowed(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path((id, tool_name)): Path<(String, String)>,
    Json(req): Json<ToolAllowWrite>,
) -> ApiResult<Json<Value>> {
    require_connector(&state, who.user_id, &id)?;
    // Every discovered tool can be allowlisted. Read-only tools run directly;
    // write/unknown tools still require per-call approval in the Agent.
    let exists = state
        .db
        .list_mcp_connector_tools(who.user_id, &id)?
        .iter()
        .any(|tool| tool.name == tool_name);
    if !exists {
        return Err(invalid("工具不存在"));
    }
    if !state
        .db
        .set_mcp_tool_allowed(who.user_id, &id, &tool_name, req.allowed)?
    {
        return Err(invalid("工具不存在"));
    }
    let row = require_connector(&state, who.user_id, &id)?;
    audit_connector(&state, &who, &ip, "connector_tool_allow", &row)?;
    Ok(Json(
        json!({"item": detail_view(&state, who.user_id, &id)?}),
    ))
}

pub async fn list_grants(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    require_connector(&state, who.user_id, &id)?;
    let items: Vec<Value> = state
        .db
        .list_mcp_grants(who.user_id, &id)?
        .unwrap_or_default()
        .into_iter()
        .map(|grant| json!({"bot_id": grant.bot_id, "enabled": grant.enabled}))
        .collect();
    Ok(Json(json!({"items": items})))
}

pub async fn set_grant(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path((id, bot_id)): Path<(String, String)>,
    Json(req): Json<GrantWrite>,
) -> ApiResult<Json<Value>> {
    require_connector(&state, who.user_id, &id)?;
    if !state
        .db
        .set_mcp_grant(who.user_id, &id, &bot_id, req.enabled)?
    {
        return Err(bot_not_found());
    }
    let row = require_connector(&state, who.user_id, &id)?;
    audit_connector(&state, &who, &ip, "connector_grant", &row)?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State as AxumState;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use std::sync::Arc;
    use zaobot_core::config::test_config;

    fn state(tag: &str) -> AppState {
        let cfg = test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        AppState::for_test(cfg, db)
    }

    fn identity(user_id: i64, username: &str) -> Identity {
        Identity {
            user_id,
            username: username.into(),
            must_change_password: false,
        }
    }

    fn auth_write(mode: &str, token: Option<&str>, header: Option<&str>) -> AuthWrite {
        AuthWrite {
            mode: mode.into(),
            token: token.map(str::to_string),
            header_name: header.map(str::to_string),
        }
    }

    fn create_write(
        name: &str,
        endpoint: &str,
        auth: Option<AuthWrite>,
        enabled: bool,
    ) -> ConnectorWrite {
        ConnectorWrite {
            name: Some(name.into()),
            endpoint: Some(endpoint.into()),
            auth,
            enabled: Some(enabled),
        }
    }

    fn empty_write() -> ConnectorWrite {
        ConnectorWrite {
            name: None,
            endpoint: None,
            auth: None,
            enabled: None,
        }
    }

    async fn create_ok(
        st: &AppState,
        who: &Identity,
        name: &str,
        endpoint: &str,
        auth: Option<AuthWrite>,
    ) -> Value {
        let (status, Json(value)) = create(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Json(create_write(name, endpoint, auth, true)),
        )
        .await
        .unwrap();
        assert_eq!(status, AxumStatusCode::CREATED);
        value["item"].clone()
    }

    async fn code_of(error: ApiError) -> (&'static str, String) {
        match error {
            ApiError::Coded { code, message, .. } => (code, message),
            other => panic!("expected coded error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn connector_crud_cross_user_404_and_limit() {
        let st = state("connectors-crud");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who1 = identity(u1, "a");
        let who2 = identity(u2, "b");

        let item = create_ok(
            &st,
            &who1,
            "GitHub",
            "http://127.0.0.1:9/mcp",
            Some(auth_write("bearer", Some("super-secret-token"), None)),
        )
        .await;
        let id = item["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("mcp_"));
        assert_eq!(item["name"], "GitHub");
        assert_eq!(item["enabled"], true);
        assert_eq!(item["status"], "untested");
        assert_eq!(item["auth_mode"], "bearer");
        assert_eq!(item["tools_count"], 0);
        assert_eq!(item["allowed_count"], 0);
        assert_eq!(item["grant_count"], 0);
        assert!(item["last_checked_at"].is_null());
        assert!(item["last_error"].is_null());
        assert!(item["tools"].as_array().unwrap().is_empty());
        assert_eq!(
            item["grants"].as_array().unwrap().len(),
            1,
            "默认 Bot 应当出现"
        );
        assert!(
            !serde_json::to_string(&item)
                .unwrap()
                .contains("super-secret-token"),
            "响应不能包含凭据"
        );

        let Json(listed) = list(State(st.clone()), AuthUser(who1.clone()))
            .await
            .unwrap();
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        let Json(other_list) = list(State(st.clone()), AuthUser(who2.clone()))
            .await
            .unwrap();
        assert!(other_list["items"].as_array().unwrap().is_empty());

        // Partial PATCH: name only keeps status and enabled.
        let Json(patched) = update(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                name: Some("Renamed".into()),
                ..empty_write()
            }),
        )
        .await
        .unwrap();
        assert_eq!(patched["item"]["name"], "Renamed");
        assert_eq!(patched["item"]["enabled"], true);
        assert_eq!(patched["item"]["status"], "untested");
        assert_eq!(patched["item"]["auth_mode"], "bearer");

        // Cross-user reads/writes are all 404, never 403.
        let (code, _) = code_of(
            detail(State(st.clone()), AuthUser(who2.clone()), Path(id.clone()))
                .await
                .unwrap_err(),
        )
        .await;
        assert_eq!(code, "connector_not_found");
        for result in [
            update(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
                Json(ConnectorWrite {
                    name: Some("hijack".into()),
                    ..empty_write()
                }),
            )
            .await
            .map(|_| ()),
            delete(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
            )
            .await
            .map(|_| ()),
            test_connection(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
            )
            .await
            .map(|_| ()),
            set_tool_allowed(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path((id.clone(), "read_file".into())),
                Json(ToolAllowWrite { allowed: true }),
            )
            .await
            .map(|_| ()),
            list_grants(State(st.clone()), AuthUser(who2.clone()), Path(id.clone()))
                .await
                .map(|_| ()),
            set_grant(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path((id.clone(), "bot_x".into())),
                Json(GrantWrite { enabled: true }),
            )
            .await
            .map(|_| ()),
        ] {
            let (code, _) = code_of(result.unwrap_err()).await;
            assert_eq!(code, "connector_not_found", "跨用户一律 404");
        }

        for i in 0..19 {
            create_ok(&st, &who1, &format!("c{i}"), "http://127.0.0.1:9/mcp", None).await;
        }
        let error = create(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Json(create_write(
                "overflow",
                "http://127.0.0.1:9/mcp",
                None,
                false,
            )),
        )
        .await
        .unwrap_err();
        let (code, message) = code_of(error).await;
        assert_eq!(code, "invalid_connector");
        assert_eq!(message, "每个用户最多 20 个连接器");

        let Json(deleted) = delete(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(deleted["ok"], true);

        let audits = st.db.recent_audit(50).unwrap();
        assert!(audits.iter().any(|row| row.action == "connector_created"));
        assert!(audits.iter().any(|row| row.action == "connector_updated"));
        assert!(audits.iter().any(|row| row.action == "connector_deleted"));
        assert!(audits.iter().all(|row| {
            !row.detail
                .as_deref()
                .unwrap_or("")
                .contains("super-secret-token")
        }));
    }

    #[tokio::test]
    async fn connector_validation_and_patch_reset_semantics() {
        let st = state("connectors-validation");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let who = identity(u1, "a");

        for (write, needle) in [
            (
                create_write("plain", "http://example.com/mcp", None, false),
                "localhost",
            ),
            (
                create_write("userinfo", "https://user:pass@example.com/mcp", None, false),
                "用户名",
            ),
            (
                create_write(
                    "no-token",
                    "http://127.0.0.1:9/mcp",
                    Some(auth_write("bearer", None, None)),
                    false,
                ),
                "凭据",
            ),
            (
                create_write(
                    "newline-token",
                    "http://127.0.0.1:9/mcp",
                    Some(auth_write("bearer", Some("abc\ndef"), None)),
                    false,
                ),
                "凭据",
            ),
            (
                create_write(
                    "space-token",
                    "http://127.0.0.1:9/mcp",
                    Some(auth_write("bearer", Some("abc def"), None)),
                    false,
                ),
                "凭据",
            ),
            (
                create_write(
                    "no-header",
                    "http://127.0.0.1:9/mcp",
                    Some(auth_write("header", Some("value"), None)),
                    false,
                ),
                "请求头",
            ),
            (
                create_write(
                    "blocked-header",
                    "http://127.0.0.1:9/mcp",
                    Some(auth_write("header", Some("value"), Some("Host"))),
                    false,
                ),
                "认证头",
            ),
            (
                create_write("name\nline", "http://127.0.0.1:9/mcp", None, false),
                "名称",
            ),
        ] {
            let error = create(
                State(st.clone()),
                AuthUser(who.clone()),
                ClientIp("127.0.0.1".into()),
                Json(write),
            )
            .await
            .unwrap_err();
            let (code, message) = code_of(error).await;
            assert_eq!(code, "invalid_connector");
            assert!(message.contains(needle), "错误应说明 {needle}: {message}");
            assert!(!message.contains("abc def") && !message.contains("abc\ndef"));
        }

        let item = create_ok(
            &st,
            &who,
            "Connector",
            "http://127.0.0.1:9/mcp",
            Some(auth_write("bearer", Some("initial-token"), None)),
        )
        .await;
        let id = item["id"].as_str().unwrap().to_string();
        // Seed tools + connected status through the DB, then prove PATCH
        // semantics without a live server.
        st.db
            .replace_mcp_connector_tools(
                u1,
                &id,
                &[
                    ("read".into(), "r".into(), "{}".into(), Some(true)),
                    ("write".into(), "w".into(), "{}".into(), Some(false)),
                ],
            )
            .unwrap();
        st.db
            .set_mcp_connector_status(u1, &id, "connected", None, Some(1))
            .unwrap();

        // Rename does not reset status or tools.
        let Json(patched) = update(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                name: Some("Renamed".into()),
                ..empty_write()
            }),
        )
        .await
        .unwrap();
        assert_eq!(patched["item"]["status"], "connected");
        assert_eq!(patched["item"]["tools"].as_array().unwrap().len(), 2);

        // Endpoint change resets status, error and tools.
        let Json(reset) = update(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                endpoint: Some("http://127.0.0.1:10/mcp".into()),
                ..empty_write()
            }),
        )
        .await
        .unwrap();
        assert_eq!(reset["item"]["status"], "untested");
        assert!(reset["item"]["last_error"].is_null());
        assert!(reset["item"]["last_checked_at"].is_null());
        assert!(reset["item"]["tools"].as_array().unwrap().is_empty());

        // Credential replacement also resets; response still hides the token.
        let Json(replaced) = update(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                auth: Some(auth_write("bearer", Some("replacement-token"), None)),
                ..empty_write()
            }),
        )
        .await
        .unwrap();
        assert_eq!(replaced["item"]["auth_mode"], "bearer");
        assert!(
            !serde_json::to_string(&replaced)
                .unwrap()
                .contains("replacement-token")
        );

        // Same mode without token keeps the credential and does not reset.
        st.db
            .set_mcp_connector_status(u1, &id, "connected", None, Some(2))
            .unwrap();
        let Json(kept) = update(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                auth: Some(auth_write("bearer", None, None)),
                ..empty_write()
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            kept["item"]["status"], "connected",
            "同模式无 token 必须保持"
        );

        // Switching mode without a token is invalid.
        let error = update(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                auth: Some(auth_write("header", None, Some("X-Key"))),
                ..empty_write()
            }),
        )
        .await
        .unwrap_err();
        let (code, _) = code_of(error).await;
        assert_eq!(code, "invalid_connector");

        // `{mode:'none'}` clears the credential and resets.
        let Json(cleared) = update(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ConnectorWrite {
                auth: Some(auth_write("none", None, None)),
                ..empty_write()
            }),
        )
        .await
        .unwrap();
        assert_eq!(cleared["item"]["auth_mode"], "none");
        assert_eq!(cleared["item"]["status"], "untested");
        let row = st.db.get_mcp_connector(u1, &id).unwrap().unwrap();
        assert!(row.credential_enc.is_none(), "none 必须清空密文");
    }

    #[derive(Clone)]
    struct MockState {
        expected_auth: Arc<str>,
    }

    async fn mock_handler(
        AxumState(state): AxumState<MockState>,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let auth = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if auth != &*state.expected_auth {
            return (axum::http::StatusCode::UNAUTHORIZED, "mock-secret-body").into_response();
        }
        let request: Value = serde_json::from_slice(&body).unwrap();
        let id = request["id"].clone();
        match request["method"].as_str().unwrap_or("") {
            "initialize" => {
                let mut response = axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "serverInfo": {"name": "mock"},
                    },
                }))
                .into_response();
                response.headers_mut().insert(
                    "mcp-session-id",
                    axum::http::HeaderValue::from_static("sess-route"),
                );
                response
            }
            "notifications/initialized" => axum::http::StatusCode::ACCEPTED.into_response(),
            "tools/list" => axum::Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"tools": [
                    {
                        "name": "read_file",
                        "description": "read",
                        "inputSchema": {"type": "object"},
                        "annotations": {"readOnlyHint": true},
                    },
                    {
                        "name": "create_issue",
                        "description": "write",
                        "inputSchema": {"type": "object"},
                    },
                ]},
            }))
            .into_response(),
            other => (
                axum::http::StatusCode::BAD_REQUEST,
                format!("unknown method {other}"),
            )
                .into_response(),
        }
    }

    async fn start_ok_mock(expected_auth: &str) -> String {
        let app = Router::new()
            .route("/mcp", post(mock_handler))
            .with_state(MockState {
                expected_auth: Arc::from(expected_auth),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/mcp")
    }

    async fn start_failing_mock() -> String {
        let app = Router::new().route(
            "/mcp",
            post(|| async { (axum::http::StatusCode::UNAUTHORIZED, "mock-secret-body") }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}/mcp")
    }

    #[tokio::test]
    async fn connector_test_success_failure_tool_allow_and_sse_source() {
        let st = state("connectors-test");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let who = identity(u1, "a");

        let url = start_ok_mock("Bearer discovery-secret").await;
        let item = create_ok(
            &st,
            &who,
            "GitHub",
            &url,
            Some(auth_write("bearer", Some("discovery-secret"), None)),
        )
        .await;
        let id = item["id"].as_str().unwrap().to_string();
        let Json(tested) = test_connection(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(tested["item"]["status"], "connected");
        assert!(tested["item"]["last_checked_at"].is_i64());
        assert!(tested["item"]["last_error"].is_null());
        assert_eq!(tested["item"]["tools_count"], 2);
        assert_eq!(tested["item"]["allowed_count"], 0);
        assert!(
            !serde_json::to_string(&tested)
                .unwrap()
                .contains("discovery-secret")
        );
        let tools = tested["item"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        let read = tools
            .iter()
            .find(|tool| tool["name"] == "read_file")
            .unwrap();
        assert_eq!(read["read_only"], true);
        assert_eq!(read["allowed"], false);

        // Every discovered tool can be allowlisted; read_only is returned as
        // data so the Agent can require per-call approval for write/unknown.
        let Json(allowed) = set_tool_allowed(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path((id.clone(), "read_file".into())),
            Json(ToolAllowWrite { allowed: true }),
        )
        .await
        .unwrap();
        assert_eq!(allowed["item"]["allowed_count"], 1);
        let Json(writable) = set_tool_allowed(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path((id.clone(), "create_issue".into())),
            Json(ToolAllowWrite { allowed: true }),
        )
        .await
        .unwrap();
        assert_eq!(
            writable["item"]["allowed_count"], 2,
            "写/未知工具也必须能进入 allowlist"
        );
        let create = writable["item"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "create_issue")
            .unwrap();
        assert!(create["read_only"].is_null(), "缺注解按未知风险展示");
        assert_eq!(create["allowed"], true);
        let Json(revoked) = set_tool_allowed(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path((id.clone(), "create_issue".into())),
            Json(ToolAllowWrite { allowed: false }),
        )
        .await
        .unwrap();
        assert_eq!(revoked["item"]["allowed_count"], 1);
        let error = set_tool_allowed(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path((id.clone(), "missing".into())),
            Json(ToolAllowWrite { allowed: true }),
        )
        .await
        .unwrap_err();
        let (code, message) = code_of(error).await;
        assert_eq!(code, "invalid_connector");
        assert_eq!(message, "工具不存在");

        // Failure: 200 with status=error and a safe message; body not echoed.
        let fail_url = start_failing_mock().await;
        let failed = create_ok(
            &st,
            &who,
            "Broken",
            &fail_url,
            Some(auth_write("bearer", Some("wrong-secret"), None)),
        )
        .await;
        let failed_id = failed["id"].as_str().unwrap().to_string();
        let Json(failed_test) = test_connection(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(failed_id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(failed_test["item"]["status"], "error");
        assert_eq!(failed_test["item"]["last_error"], "连接失败：HTTP 401");
        assert!(
            !serde_json::to_string(&failed_test)
                .unwrap()
                .contains("mock-secret-body")
        );
        assert!(
            !serde_json::to_string(&failed_test)
                .unwrap()
                .contains("wrong-secret")
        );

        let audits = st.db.recent_audit(50).unwrap();
        assert!(audits.iter().any(|row| row.action == "connector_tested"));
        assert!(
            audits
                .iter()
                .any(|row| row.action == "connector_tool_allow")
        );
        assert!(
            audits
                .iter()
                .all(|row| !row.detail.as_deref().unwrap_or("").contains("secret"))
        );
    }

    #[tokio::test]
    async fn connector_test_reports_health_diff_and_keeps_allowlist() {
        let st = state("connectors-health");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let who = identity(u1, "a");
        let url = start_ok_mock("").await;
        let item = create_ok(&st, &who, "Health", &url, None).await;
        let id = item["id"].as_str().unwrap().to_string();

        // Seed an older discovery: `read_file` drifted (description),
        // `removed_tool` disappeared, `create_issue` is new, and the allowlist
        // entry must survive the refresh.
        st.db
            .replace_mcp_connector_tools(
                u1,
                &id,
                &[
                    (
                        "read_file".into(),
                        "old read".into(),
                        "{\"type\":\"object\"}".into(),
                        Some(true),
                    ),
                    (
                        "removed_tool".into(),
                        "gone".into(),
                        "{}".into(),
                        Some(true),
                    ),
                ],
            )
            .unwrap();
        assert!(
            st.db
                .set_mcp_tool_allowed(u1, &id, "read_file", true)
                .unwrap()
        );

        let Json(tested) = test_connection(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(tested["item"]["status"], "connected");
        let health = &tested["health"];
        assert_eq!(health["status"], "connected");
        assert!(health["error"].is_null());
        assert!(health["checked_at"].is_i64());
        assert!(health["latency_ms"].is_u64());
        assert_eq!(health["tools_count"], 2);
        assert_eq!(health["added"], json!(["create_issue"]));
        assert_eq!(health["removed"], json!(["removed_tool"]));
        assert_eq!(health["changed"], json!(["read_file"]));
        assert_eq!(health["truncated"], false);

        // The health object only carries names; descriptions and schemas stay
        // in the tool list and credentials never leave the server at all.
        let health_text = serde_json::to_string(health).unwrap();
        assert!(!health_text.contains("old read"));
        assert!(!health_text.contains("input_schema"));
        assert!(!health_text.contains("description"));

        // A read-only tool keeps its allowlist entry across a schema refresh;
        // `allowed` changes never appear as schema drift.
        let tools = tested["item"]["tools"].as_array().unwrap();
        let read = tools
            .iter()
            .find(|tool| tool["name"] == "read_file")
            .unwrap();
        assert_eq!(read["allowed"], true, "只读工具的允许项不能被重置");
        assert_eq!(read["description"], "read");
        assert_eq!(tested["item"]["allowed_count"], 1);

        // Checking again with unchanged definitions reports no drift.
        let Json(again) = test_connection(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id),
        )
        .await
        .unwrap();
        assert_eq!(again["health"]["status"], "connected");
        assert_eq!(again["health"]["added"], json!([]));
        assert_eq!(again["health"]["removed"], json!([]));
        assert_eq!(again["health"]["changed"], json!([]));
        assert_eq!(again["health"]["truncated"], false);
        assert_eq!(again["item"]["allowed_count"], 1);
    }

    #[tokio::test]
    async fn connector_test_failure_reports_health_and_keeps_old_tools() {
        let st = state("connectors-health-fail");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let who = identity(u1, "a");
        let url = start_failing_mock().await;
        let item = create_ok(&st, &who, "Broken", &url, None).await;
        let id = item["id"].as_str().unwrap().to_string();
        st.db
            .replace_mcp_connector_tools(
                u1,
                &id,
                &[("kept".into(), "kept".into(), "{}".into(), Some(true))],
            )
            .unwrap();
        st.db.set_mcp_tool_allowed(u1, &id, "kept", true).unwrap();

        let Json(tested) = test_connection(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id),
        )
        .await
        .unwrap();
        assert_eq!(tested["item"]["status"], "error");
        assert_eq!(tested["item"]["last_error"], "连接失败：HTTP 401");
        assert_eq!(tested["health"]["status"], "error");
        assert_eq!(tested["health"]["error"], "连接失败：HTTP 401");
        assert!(tested["health"]["latency_ms"].is_u64());
        assert_eq!(tested["health"]["tools_count"], 0);
        assert_eq!(tested["health"]["added"], json!([]));
        assert_eq!(tested["health"]["removed"], json!([]));
        assert_eq!(tested["health"]["changed"], json!([]));
        assert_eq!(tested["health"]["truncated"], false);

        let tools = tested["item"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1, "发现失败不能替换旧工具");
        assert_eq!(tools[0]["name"], "kept");
        assert_eq!(tools[0]["allowed"], true);
        let text = serde_json::to_string(&tested).unwrap();
        assert!(!text.contains("mock-secret-body"));
        assert!(!text.contains("super-secret"));
    }

    #[test]
    fn health_diff_ignores_allowlist_and_caps_names() {
        let old_row = |name: &str| McpConnectorToolRow {
            connector_id: "mcp_x".into(),
            name: name.into(),
            description: "same".into(),
            input_schema: "{\"type\":\"object\"}".into(),
            read_only: Some(true),
            allowed: true,
            discovered_at: 0,
        };
        let new_tool = |name: &str| mcp_client::McpTool {
            name: name.into(),
            description: "same".into(),
            input_schema: json!({"type": "object"}),
            read_only: Some(true),
        };

        let old: Vec<McpConnectorToolRow> =
            (0..150).map(|i| old_row(&format!("tool_{i:03}"))).collect();
        let same: Vec<mcp_client::McpTool> = (0..150)
            .map(|i| new_tool(&format!("tool_{i:03}")))
            .collect();
        let (added, removed, changed) = schema_health_diff(&old, &same);
        assert!(
            added.is_empty() && removed.is_empty() && changed.is_empty(),
            "allowed 是用户意图，不是 schema 字段"
        );

        let fresh: Vec<mcp_client::McpTool> =
            (0..150).map(|i| new_tool(&format!("new_{i:03}"))).collect();
        let (added, removed, changed) = schema_health_diff(&old, &fresh);
        assert!(changed.is_empty());
        assert_eq!(added.len(), 150);
        assert_eq!(removed.len(), 150);

        let health = health_view(
            "connected",
            None,
            1,
            5,
            fresh.len(),
            added,
            removed,
            changed,
        );
        assert_eq!(health["tools_count"], 150);
        assert_eq!(
            health["added"].as_array().unwrap().len(),
            MAX_HEALTH_TOOL_NAMES
        );
        assert_eq!(
            health["removed"].as_array().unwrap().len(),
            MAX_HEALTH_TOOL_NAMES
        );
        assert!(health["changed"].as_array().unwrap().is_empty());
        assert_eq!(health["truncated"], true);
    }

    #[tokio::test]
    async fn connector_grants_isolation() {
        let st = state("connectors-grants");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who1 = identity(u1, "a");
        let who2 = identity(u2, "b");
        let bot1 = st.db.ensure_default_bot(u1).unwrap();
        let bot2 = st.db.ensure_default_bot(u2).unwrap();

        let item = create_ok(&st, &who1, "GitHub", "http://127.0.0.1:9/mcp", None).await;
        let id = item["id"].as_str().unwrap().to_string();

        let Json(granted) = set_grant(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path((id.clone(), bot1.id.clone())),
            Json(GrantWrite { enabled: true }),
        )
        .await
        .unwrap();
        assert_eq!(granted["ok"], true);

        let Json(grants) = list_grants(State(st.clone()), AuthUser(who1.clone()), Path(id.clone()))
            .await
            .unwrap();
        assert_eq!(grants["items"].as_array().unwrap().len(), 1);
        assert_eq!(grants["items"][0]["bot_id"], bot1.id);
        assert_eq!(grants["items"][0]["enabled"], true);
        let Json(detail_value) =
            detail(State(st.clone()), AuthUser(who1.clone()), Path(id.clone()))
                .await
                .unwrap();
        assert_eq!(detail_value["item"]["grant_count"], 1);

        // Another user's Bot cannot be granted.
        let error = set_grant(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path((id.clone(), bot2.id.clone())),
            Json(GrantWrite { enabled: true }),
        )
        .await
        .unwrap_err();
        let (code, _) = code_of(error).await;
        assert_eq!(code, "bot_not_found");

        // Cross-user connector is 404 for both grant routes.
        let error = list_grants(State(st.clone()), AuthUser(who2.clone()), Path(id.clone()))
            .await
            .unwrap_err();
        let (code, _) = code_of(error).await;
        assert_eq!(code, "connector_not_found");

        let audits = st.db.recent_audit(50).unwrap();
        assert!(audits.iter().any(|row| row.action == "connector_grant"));
    }
}
