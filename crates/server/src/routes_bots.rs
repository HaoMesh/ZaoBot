//! Bot management API (ADR-060). Session-authenticated read/update only;
//! routines support persisted schedules, enable/disable, manual runs and history.
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode as AxumStatusCode;
use reqwest::StatusCode;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use zaobot_core::db::{BotProfileRow, is_default_bot_id};

/// Keep omitted fields distinct from explicit JSON null for partial PATCHes.
/// Plain `Option<Option<T>>` loses that distinction during Serde decoding.
fn nested_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotWrite {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "nested_option")]
    pub avatar: Option<Option<String>>,
    pub instructions: Option<String>,
    #[serde(default, deserialize_with = "nested_option")]
    pub provider_id: Option<Option<String>>,
    pub capabilities: Option<Capabilities>,
    pub limits: Option<Limits>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    pub propose: Option<bool>,
    pub execute_low_risk: Option<bool>,
    pub execute_dangerous: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    #[serde(default, deserialize_with = "nested_option")]
    pub max_steps: Option<Option<u32>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub max_history_messages: Option<Option<u32>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub max_tool_result_chars: Option<Option<u32>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryWrite {
    pub title: Option<String>,
    pub content: Option<String>,
    #[serde(default, deserialize_with = "nested_option")]
    pub source_session_id: Option<Option<String>>,
}

/// ZAO-02 routine write body. Every field keeps the omitted / explicit-null /
/// value distinction: `None` = omitted, `Some(None)` = explicit null (400),
/// `Some(Some(..))` = a value. `params` is a JSON value because
/// `host_inspect.sections` is an array.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineWrite {
    #[serde(default, deserialize_with = "nested_option")]
    pub name: Option<Option<String>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub instruction: Option<Option<String>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub task_type: Option<Option<String>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub params: Option<Option<Value>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub schedule: Option<Option<String>>,
    #[serde(default, deserialize_with = "nested_option")]
    pub enabled: Option<Option<bool>>,
}

/// ZAO-NOTIFY-01 notification write body. URL is write-only: an omitted or
/// empty `webhook_url` keeps/clears the stored ciphertext, and event toggles
/// are resolved against the current configuration.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineNotificationWrite {
    pub enabled: Option<bool>,
    #[serde(default)]
    pub webhook_url: Option<String>,
    pub on_success: Option<bool>,
    pub on_failure: Option<bool>,
    pub on_skipped: Option<bool>,
}

pub fn invalid(kind: &'static str, message: &str) -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::BAD_REQUEST,
        code: kind,
        message: message.into(),
    }
}

fn text_len(text: &str, max: usize) -> bool {
    text.chars().count() <= max
        && !text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
}

pub(crate) fn secret_shape(text: &str) -> bool {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY-----") {
        return true;
    }
    let bytes = text.as_bytes();
    for needle in [b"zb_".as_slice(), b"sk-", b"ghp_", b"AKIA"] {
        for (index, window) in bytes.windows(needle.len()).enumerate() {
            if window == needle && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric()) {
                return true;
            }
        }
    }
    false
}

pub(crate) fn contains_secret_shape(text: &str) -> bool {
    secret_shape(text)
}

/// Remove recognizable credential tokens from outbound text without reflecting
/// the original value. Applied at Agent tool/audit boundaries as defense in depth.
pub(crate) fn redact_secret_shapes(text: &str) -> String {
    let mut out = text.to_string();
    while let Some(start) = out.find("-----BEGIN ") {
        let header_start = start + "-----BEGIN ".len();
        let Some(relative_end) = out[header_start..].find("-----") else {
            out.replace_range(start.., "<redacted>");
            break;
        };
        let label = &out[header_start..header_start + relative_end];
        let footer = format!("-----END {label}-----");
        let end = out[start..]
            .find(&footer)
            .map(|index| start + index + footer.len())
            .unwrap_or(out.len());
        out.replace_range(start..end, "<redacted>");
    }
    let bytes = out.as_bytes();
    let filtered: String = {
        let mut filtered = String::with_capacity(out.len());
        let mut copied = 0;
        let mut index = 0;
        while index < bytes.len() {
            let matched = [b"zb_".as_slice(), b"sk-", b"ghp_", b"AKIA"]
                .into_iter()
                .find(|needle| {
                    bytes.len() - index >= needle.len()
                        && &bytes[index..index + needle.len()] == *needle
                        && (index == 0 || !bytes[index - 1].is_ascii_alphanumeric())
                });
            let Some(needle) = matched else {
                index += 1;
                continue;
            };
            let mut end = index + needle.len();
            while end < bytes.len()
                && !bytes[end].is_ascii_whitespace()
                && !bytes[end].is_ascii_control()
                && !matches!(
                    bytes[end],
                    b'"' | b'\'' | b'`' | b',' | b';' | b')' | b']' | b'}'
                )
            {
                end += 1;
            }
            filtered.push_str(&out[copied..index]);
            filtered.push_str("<redacted>");
            copied = end;
            index = end;
        }
        if copied == 0 {
            out
        } else {
            filtered.push_str(&out[copied..]);
            filtered
        }
    };
    filtered
}

pub(crate) fn validate_text(
    kind: &'static str,
    text: &str,
    max: usize,
    required: bool,
) -> ApiResult<()> {
    if (required && text.trim().is_empty()) || !text_len(text, max) || secret_shape(text) {
        return Err(invalid(kind, "文本长度、控制字符或敏感内容不符合要求"));
    }
    Ok(())
}

pub(crate) fn validate_agent_text(
    text: &str,
    max: usize,
    required: bool,
) -> Result<(), zaobot_tools::ToolError> {
    validate_text("invalid_memory", text, max, required)
        .map_err(|_| zaobot_tools::ToolError::BadArgs("文本包含不允许的内容".into()))
}

pub fn validate_bot_write(
    req: &BotWrite,
    creating: bool,
    settings: &zaobot_core::settings::Settings,
) -> ApiResult<()> {
    if creating && req.name.is_none() {
        return Err(invalid("invalid_bot", "name 必填"));
    }
    if let Some(name) = &req.name {
        if name.chars().any(|c| c == '\n' || c == '\r' || c == '\t') {
            return Err(invalid("invalid_bot", "名称不能包含换行或制表符"));
        }
        validate_text("invalid_bot", name, 80, true)?;
    }
    if let Some(Some(avatar)) = &req.avatar {
        if avatar.chars().any(|c| c == '\n' || c == '\r' || c == '\t') {
            return Err(invalid("invalid_bot", "头像不能包含换行或制表符"));
        }
        validate_text("invalid_bot", avatar, 16, false)?;
    }
    if let Some(instructions) = &req.instructions {
        validate_text("invalid_bot", instructions, 4000, false)?;
    }
    let _ = settings; // ranges are enforced by the typed settings definitions
    Ok(())
}

fn clamp_limits(limits: Limits, settings: &zaobot_core::settings::Settings) -> Limits {
    Limits {
        max_steps: limits.max_steps.map(|v| {
            v.map(|n| (n as i64).clamp(1, settings.get_int("agent.max_steps").max(1)) as u32)
        }),
        max_history_messages: limits.max_history_messages.map(|v| {
            v.map(|n| {
                (n as i64).clamp(1, settings.get_int("agent.max_history_messages").max(1)) as u32
            })
        }),
        max_tool_result_chars: limits.max_tool_result_chars.map(|v| {
            v.map(|n| {
                (n as i64).clamp(
                    200,
                    settings.get_int("agent.max_tool_result_chars").max(200),
                ) as u32
            })
        }),
    }
}

pub fn bot_view(b: &BotProfileRow) -> Value {
    json!({
        "id": b.id, "name": b.name, "avatar": b.avatar, "instructions": b.instructions,
        "provider_id": b.provider_id,
        "capabilities": {"propose": b.can_propose, "execute_low_risk": b.can_execute_low_risk, "execute_dangerous": b.can_execute_dangerous},
        "limits": {"max_steps": b.max_steps, "max_history_messages": b.max_history_messages, "max_tool_result_chars": b.max_tool_result_chars},
        "is_default": is_default_bot_id(&b.id),
        "created_at": b.created_at, "updated_at": b.updated_at,
    })
}

pub fn owned_bot(state: &AppState, user_id: i64, id: &str) -> ApiResult<BotProfileRow> {
    state
        .db
        .get_bot(user_id, id)?
        .ok_or_else(|| ApiError::NotFound("该 Bot".into()))
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<Json<Value>> {
    state.db.ensure_default_bot(who.user_id)?;
    let items = state
        .db
        .list_bots(who.user_id)?
        .iter()
        .map(bot_view)
        .collect::<Vec<_>>();
    Ok(Json(json!({"items": items})))
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let bot = owned_bot(&state, who.user_id, &id)?;
    Ok(Json(json!({"item": bot_view(&bot)})))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<BotWrite>,
) -> ApiResult<Json<Value>> {
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    validate_bot_write(&req, false, &state.settings)?;
    let caps = req.capabilities.unwrap_or_default();
    if let Some(id) = &req.provider_id
        && id.is_some()
        && state.db.get_provider(id.as_deref().unwrap())?.is_none()
    {
        return Err(ApiError::NotFound("该 provider".into()));
    }
    let limits = clamp_limits(req.limits.unwrap_or_default(), &state.settings);
    let bot = state
        .db
        .update_bot_with_elevation_audit(
            who.user_id,
            &id,
            req.name.as_deref(),
            req.avatar.as_ref().map(|v| v.as_deref()),
            req.instructions.as_deref(),
            req.provider_id.as_ref().map(|v| v.as_deref()),
            caps.propose,
            caps.execute_low_risk,
            caps.execute_dangerous,
            limits.max_steps,
            limits.max_history_messages,
            limits.max_tool_result_chars,
            &who.username,
        )?
        .ok_or_else(|| ApiError::NotFound("该 Bot".into()))?;
    Ok(Json(json!({"item": bot_view(&bot)})))
}

fn memory_view(m: &zaobot_core::db::BotMemoryRow) -> Value {
    json!({"id":m.id,"bot_id":m.bot_id,"title":m.title,"content":m.content,"source_session_id":m.source_session_id,"created_at":m.created_at,"updated_at":m.updated_at})
}

pub async fn memories(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    owned_bot(&state, who.user_id, &id)?;
    let items = state
        .db
        .list_bot_memories(who.user_id, &id)?
        .iter()
        .map(memory_view)
        .collect::<Vec<_>>();
    Ok(Json(json!({"items": items})))
}

pub async fn create_memory(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<MemoryWrite>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    owned_bot(&state, who.user_id, &id)?;
    validate_text(
        "invalid_memory",
        req.title.as_deref().unwrap_or(""),
        120,
        true,
    )?;
    validate_text(
        "invalid_memory",
        req.content.as_deref().unwrap_or(""),
        2000,
        true,
    )?;
    if let Some(Some(sid)) = &req.source_session_id {
        let s = state
            .db
            .get_agent_session(sid)?
            .ok_or_else(|| ApiError::NotFound("该会话".into()))?;
        if s.user_id != who.user_id || s.bot_id.as_str() != id {
            return Err(ApiError::NotFound("该会话".into()));
        }
    }
    let memory = state
        .db
        .create_bot_memory(
            who.user_id,
            &id,
            req.title.as_deref().unwrap_or(""),
            req.content.as_deref().unwrap_or(""),
            req.source_session_id.as_ref().and_then(|v| v.as_deref()),
        )?
        .ok_or_else(|| ApiError::NotFound("该 Bot".into()))?;
    Ok((
        AxumStatusCode::CREATED,
        Json(json!({"item": memory_view(&memory)})),
    ))
}

pub async fn update_memory(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, memory_id)): Path<(String, String)>,
    Json(req): Json<MemoryWrite>,
) -> ApiResult<Json<Value>> {
    owned_bot(&state, who.user_id, &id)?;
    let current = state
        .db
        .list_bot_memories(who.user_id, &id)?
        .into_iter()
        .find(|m| m.id == memory_id)
        .ok_or_else(|| ApiError::NotFound("该记忆".into()))?;
    let title = req.title.as_deref().unwrap_or(&current.title);
    let content = req.content.as_deref().unwrap_or(&current.content);
    validate_text("invalid_memory", title, 120, true)?;
    validate_text("invalid_memory", content, 2000, true)?;
    if let Some(source) = &req.source_session_id
        && let Some(sid) = source
    {
        let s = state
            .db
            .get_agent_session(sid)?
            .ok_or_else(|| ApiError::NotFound("该会话".into()))?;
        if s.user_id != who.user_id || s.bot_id.as_str() != id {
            return Err(ApiError::NotFound("该会话".into()));
        }
    }
    if let Some(source) = &req.source_session_id {
        state
            .db
            .set_bot_memory_source(who.user_id, &memory_id, source.as_deref())?;
    }
    let memory = state
        .db
        .update_bot_memory(who.user_id, &memory_id, title, content)?
        .ok_or_else(|| ApiError::NotFound("该记忆".into()))?;
    Ok(Json(json!({"item": memory_view(&memory)})))
}

pub async fn delete_memory(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, memory_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    owned_bot(&state, who.user_id, &id)?;
    if !state
        .db
        .list_bot_memories(who.user_id, &id)?
        .iter()
        .any(|m| m.id == memory_id)
    {
        return Err(ApiError::NotFound("该记忆".into()));
    }
    state.db.delete_bot_memory(who.user_id, &memory_id)?;
    Ok(Json(json!({"ok": true})))
}

fn routine_invalid(message: &str) -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::BAD_REQUEST,
        code: "invalid_routine",
        message: message.into(),
    }
}

fn routine_conflict(code: &'static str, message: &str) -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::CONFLICT,
        code,
        message: message.into(),
    }
}

fn routine_audit(state: &AppState, who: &zaobot_core::model::Identity, action: &str, detail: &str) {
    if let Err(e) = state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        None,
        action,
        Some(detail),
    ) {
        tracing::warn!(error = %e, action, "写例行任务审计失败");
    }
}

fn routine_detail_text(
    bot_id: &str,
    routine: &zaobot_core::db::BotRoutineRow,
    status: &str,
) -> String {
    format!(
        "bot={} routine={} task={} rev={} status={} code=-",
        bot_id, routine.id, routine.task_type, routine.config_revision, status
    )
}

fn trimmed_schedule(value: Option<String>) -> ApiResult<Option<String>> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let text = raw.trim().to_string();
            if text.is_empty() {
                Ok(None)
            } else if text.chars().count() > 128 {
                Err(routine_invalid("cron 表达式不能超过 128 个字符"))
            } else {
                validate_text("invalid_routine", &text, 128, false)?;
                Ok(Some(text))
            }
        }
    }
}

pub async fn routines(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let bot = owned_bot(&state, who.user_id, &id)?;
    let mut items = Vec::new();
    for routine in state.db.list_bot_routines(who.user_id, &id)? {
        items.push(crate::bot_routines::routine_view(&state, &bot, &routine).await?);
    }
    Ok(Json(json!({"items": items})))
}

pub async fn routine_detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let bot = owned_bot(&state, who.user_id, &id)?;
    let routine = state
        .db
        .get_bot_routine(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    Ok(Json(json!({
        "item": crate::bot_routines::routine_view(&state, &bot, &routine).await?
    })))
}

pub async fn create_routine(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<RoutineWrite>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    let bot = owned_bot(&state, who.user_id, &id)?;
    if matches!(req.name, Some(None))
        || matches!(req.instruction, Some(None))
        || matches!(req.task_type, Some(None))
        || matches!(req.params, Some(None))
        || matches!(req.enabled, Some(None))
    {
        return Err(routine_invalid(
            "name/instruction/task_type/params/enabled 不能为 null",
        ));
    }
    let name = match req.name {
        Some(Some(name)) => name,
        _ => return Err(routine_invalid("name 必填")),
    };
    validate_text("invalid_routine", &name, 120, true)?;
    let instruction = match req.instruction {
        Some(Some(text)) => text,
        _ => String::new(),
    };
    validate_text("invalid_routine", &instruction, 4000, false)?;
    let task_type = match req.task_type {
        Some(Some(task_type)) => task_type,
        _ => return Err(routine_invalid("task_type 必填")),
    };
    if !crate::bot_routines::TASK_TYPES.contains(&task_type.as_str()) {
        return Err(routine_invalid(
            "task_type 只允许 host_inspect / site_backup / db_dump",
        ));
    }
    let params = match req.params {
        Some(Some(value)) => value,
        _ => json!({}),
    };
    if !params.is_object() {
        return Err(routine_invalid("params 必须是 JSON 对象"));
    }
    let schedule = trimmed_schedule(req.schedule.unwrap_or(None))?;
    let enabled = req.enabled.flatten().unwrap_or(false);

    let normalized = crate::bot_routines::validate_params(&state, &task_type, &params)
        .await
        .map_err(|e| e.to_api())?;
    let mut next_run_at = None;
    let mut schedule_timezone = None;
    let mut policy_snapshot_json = "{}".to_string();
    if enabled {
        crate::bot_routines::check_bot_for_enable(&bot).map_err(|e| e.to_api())?;
        let spec =
            crate::bot_routines::parse_schedule(schedule.as_deref()).map_err(|e| e.to_api())?;
        next_run_at = Some(
            crate::bot_routines::next_after(&spec, zaobot_playbook::time::now_secs())
                .map_err(|e| e.to_api())?,
        );
        schedule_timezone = Some(zaobot_core::host::current_timezone());
        policy_snapshot_json =
            crate::bot_routines::build_policy_snapshot(&state, &bot, &normalized, 1)
                .map_err(|e| e.to_api())?
                .to_string();
    }
    let routine = state
        .db
        .create_bot_routine(
            who.user_id,
            &id,
            &name,
            &instruction,
            &task_type,
            &normalized.params_json,
            schedule.as_deref(),
            enabled,
            next_run_at,
            schedule_timezone.as_deref(),
            &policy_snapshot_json,
        )?
        .ok_or_else(|| ApiError::NotFound("该 Bot".into()))?;
    routine_audit(
        &state,
        &who,
        "bot_routine_created",
        &routine_detail_text(&id, &routine, if enabled { "enabled" } else { "disabled" }),
    );
    let view = crate::bot_routines::routine_view(&state, &bot, &routine).await?;
    Ok((AxumStatusCode::CREATED, Json(json!({"item": view}))))
}

pub async fn update_routine(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
    Json(req): Json<RoutineWrite>,
) -> ApiResult<Json<Value>> {
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    let bot = owned_bot(&state, who.user_id, &id)?;
    let current = state
        .db
        .get_bot_routine(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    if matches!(req.name, Some(None))
        || matches!(req.instruction, Some(None))
        || matches!(req.task_type, Some(None))
        || matches!(req.params, Some(None))
        || matches!(req.enabled, Some(None))
    {
        return Err(routine_invalid(
            "name/instruction/task_type/params/enabled 不能为 null",
        ));
    }

    // 暂停是唯一允许在 active 回执期间成功的写入：它只阻止后续 occurrence，
    // 不取消正在执行的备份。纯 {enabled:false} 也直接走 pause，不校验可能
    // 已失效的站点/连接目标（停用不需要目标仍然存在）。
    let only_pause = matches!(req.enabled, Some(Some(false)))
        && req.name.is_none()
        && req.instruction.is_none()
        && req.task_type.is_none()
        && req.params.is_none()
        && req.schedule.is_none();
    if only_pause {
        let routine = state
            .db
            .pause_bot_routine(who.user_id, &id, &routine_id)?
            .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
        routine_audit(
            &state,
            &who,
            "bot_routine_paused",
            &routine_detail_text(
                &id,
                &routine,
                if routine.enabled { "enabled" } else { "paused" },
            ),
        );
        let view = crate::bot_routines::routine_view(&state, &bot, &routine).await?;
        return Ok(Json(json!({"item": view})));
    }
    let active = state.db.active_bot_routine_run(&routine_id)?.is_some();
    if active {
        return Err(routine_conflict(
            "routine_active",
            "该例行任务正在排队或执行，只能暂停；请等待回执结束后再修改",
        ));
    }

    let name = match req.name {
        Some(Some(name)) => name,
        _ => current.name.clone(),
    };
    validate_text("invalid_routine", &name, 120, true)?;
    let instruction = match req.instruction {
        Some(Some(text)) => text,
        _ => current.instructions.clone(),
    };
    validate_text("invalid_routine", &instruction, 4000, false)?;
    let task_type = match req.task_type {
        Some(Some(task_type)) => task_type,
        _ => current.task_type.clone(),
    };
    if !crate::bot_routines::TASK_TYPES.contains(&task_type.as_str()) {
        return Err(routine_invalid(
            "task_type 只允许 host_inspect / site_backup / db_dump",
        ));
    }
    let task_type_changed = task_type != current.task_type;
    let params_supplied = matches!(req.params, Some(Some(_)));
    let params = match req.params {
        Some(Some(value)) => value,
        _ => serde_json::from_str::<Value>(&current.params).unwrap_or_else(|_| json!({})),
    };
    if !params.is_object() {
        return Err(routine_invalid("params 必须是 JSON 对象"));
    }
    if task_type_changed && !params_supplied {
        return Err(routine_invalid(
            "切换 task_type 时必须同时提供完整的新 params",
        ));
    }
    let schedule = match req.schedule {
        Some(value) => trimmed_schedule(value)?,
        None => current.schedule.clone(),
    };
    let mut enabled = req.enabled.flatten().unwrap_or(current.enabled);
    if schedule.is_none() {
        // schedule:null 清空计划并强制停用。
        enabled = false;
    }

    let current_params: Value = serde_json::from_str(&current.params).unwrap_or_else(|_| json!({}));
    let params_changed = current_params != params;
    let schedule_changed = schedule != current.schedule;
    let enabled_changed = enabled != current.enabled;
    if name == current.name
        && instruction == current.instructions
        && task_type == current.task_type
        && !params_changed
        && !schedule_changed
        && !enabled_changed
    {
        let view = crate::bot_routines::routine_view(&state, &bot, &current).await?;
        return Ok(Json(json!({"item": view})));
    }

    // 只有启用、切换 task_type、修改 params/schedule 才做完整目标校验。
    // 纯 name/instruction 编辑（以及停用）不得被已删除的站点/连接挡住。
    let execution_fields_changed = task_type_changed || params_changed || schedule_changed;
    let needs_validation = matches!(req.enabled, Some(Some(true))) || execution_fields_changed;
    let normalized = if needs_validation {
        Some(
            crate::bot_routines::validate_params(&state, &task_type, &params)
                .await
                .map_err(|e| e.to_api())?,
        )
    } else {
        None
    };
    let write_params = normalized
        .as_ref()
        .map(|normalized| normalized.params_json.clone())
        .unwrap_or_else(|| current.params.clone());

    let mut next_run_at = current.next_run_at;
    let mut schedule_timezone = current.schedule_timezone.clone();
    let mut policy_snapshot_json = current.policy_snapshot_json.clone();
    if enabled {
        if needs_validation {
            crate::bot_routines::check_bot_for_enable(&bot).map_err(|e| e.to_api())?;
            let spec =
                crate::bot_routines::parse_schedule(schedule.as_deref()).map_err(|e| e.to_api())?;
            next_run_at = Some(
                crate::bot_routines::next_after(&spec, zaobot_playbook::time::now_secs())
                    .map_err(|e| e.to_api())?,
            );
            schedule_timezone = Some(zaobot_core::host::current_timezone());
            // Re-enabling or changing the authorized task/params refreshes the
            // snapshot (and its monotonic revision); a schedule-only edit keeps
            // the authorization the user already confirmed.
            let refresh_snapshot = !current.enabled
                || task_type_changed
                || params_changed
                || matches!(req.enabled, Some(Some(true)));
            if refresh_snapshot {
                let normalized = normalized
                    .as_ref()
                    .expect("needs_validation 为真时必有规范化参数");
                let revision =
                    crate::bot_routines::policy_revision(&current.policy_snapshot_json) + 1;
                policy_snapshot_json =
                    crate::bot_routines::build_policy_snapshot(&state, &bot, normalized, revision)
                        .map_err(|e| e.to_api())?
                        .to_string();
            }
        }
        // 纯文本编辑保留原有 next_run_at / 时区 / 授权快照。
    } else {
        next_run_at = None;
        if schedule.is_none() {
            schedule_timezone = None;
        }
    }

    let outcome = state.db.update_bot_routine(
        who.user_id,
        &id,
        &routine_id,
        &name,
        &instruction,
        schedule.as_deref(),
        &task_type,
        &write_params,
        enabled,
        next_run_at,
        schedule_timezone.as_deref(),
        &policy_snapshot_json,
        current.config_revision,
    )?;
    let routine = match outcome {
        zaobot_core::db::RoutineUpdateOutcome::Updated(routine) => routine,
        zaobot_core::db::RoutineUpdateOutcome::NotFound => {
            return Err(ApiError::NotFound("该例行任务".into()));
        }
        zaobot_core::db::RoutineUpdateOutcome::Active => {
            return Err(routine_conflict(
                "routine_active",
                "该例行任务正在排队或执行，只能暂停；请等待回执结束后再修改",
            ));
        }
    };
    let action = if !current.enabled && routine.enabled {
        "bot_routine_enabled"
    } else if current.enabled && !routine.enabled {
        "bot_routine_paused"
    } else {
        "bot_routine_updated"
    };
    routine_audit(
        &state,
        &who,
        action,
        &routine_detail_text(
            &id,
            &routine,
            if routine.enabled {
                "enabled"
            } else {
                "disabled"
            },
        ),
    );
    let view = crate::bot_routines::routine_view(&state, &bot, &routine).await?;
    Ok(Json(json!({"item": view})))
}

pub async fn delete_routine(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    owned_bot(&state, who.user_id, &id)?;
    let routine = state
        .db
        .get_bot_routine(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    match state.db.delete_bot_routine(who.user_id, &id, &routine_id)? {
        zaobot_core::db::RoutineDeleteOutcome::Deleted => {
            routine_audit(
                &state,
                &who,
                "bot_routine_deleted",
                &routine_detail_text(&id, &routine, "deleted"),
            );
        }
        zaobot_core::db::RoutineDeleteOutcome::NotFound => {
            return Err(ApiError::NotFound("该例行任务".into()));
        }
        zaobot_core::db::RoutineDeleteOutcome::Active => {
            return Err(routine_conflict(
                "routine_active",
                "该例行任务正在排队或执行；请暂停并等待回执结束后再删除",
            ));
        }
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
pub struct RunListQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

pub async fn routine_runs(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
    axum::extract::Query(q): axum::extract::Query<RunListQuery>,
) -> ApiResult<Json<Value>> {
    owned_bot(&state, who.user_id, &id)?;
    state
        .db
        .get_bot_routine(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    let limit = q.limit.unwrap_or(20).clamp(1, 100);
    let before = match q.cursor.as_deref() {
        None => None,
        Some(raw) => Some(
            crate::bot_routines::decode_cursor(raw)
                .ok_or_else(|| routine_invalid("cursor 无效"))?,
        ),
    };
    let rows = state.db.list_bot_routine_runs(
        who.user_id,
        &id,
        &routine_id,
        limit,
        before.as_ref().map(|(at, id)| (*at, id.as_str())),
    )?;
    let next_cursor = if rows.len() == limit as usize {
        rows.last().map(crate::bot_routines::encode_cursor)
    } else {
        None
    };
    let items: Vec<Value> = rows
        .iter()
        .map(|run| crate::bot_routines::run_view(&state, &id, run))
        .collect();
    Ok(Json(json!({"items": items, "next_cursor": next_cursor})))
}

pub async fn run_routine_now(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    // Serialize admission with archive/create/update. Released before the
    // background execution starts; the receipt itself is the durable guard.
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    let bot = owned_bot(&state, who.user_id, &id)?;
    // 先验证 routine 属于路径 Bot，跨用户/跨 Bot 一律 404，不能借权限
    // 检查泄露 routine 是否存在。
    let routine = state
        .db
        .get_bot_routine(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    crate::bot_routines::check_bot_for_enable(&bot).map_err(|e| e.to_api())?;
    // Manual execution validates the saved configuration against the current
    // policy; it does not compare a stale scheduled snapshot because the user
    // is present and explicitly clicking run.
    crate::bot_routines::validate_stored(&state, &routine)
        .await
        .map_err(|e| e.to_api())?;
    // 手动执行同样不允许“剧本策略已收紧”的无人值守路径；剧本定义变更
    // 直接 409，而不是先排队再失败。
    crate::bot_routines::expected_playbook(&state, &routine.task_type).map_err(|e| e.to_api())?;
    let guard = state.run_gate.clone().try_lock_owned().map_err(|_| {
        routine_conflict("routine_busy", "另一个执行正在进行，请稍后重试（不能排队）")
    })?;
    let now = zaobot_playbook::time::now_secs();
    let run_id = format!("brr_{}", &zaobot_core::auth::generate_token()[..16]);
    let run = match state
        .db
        .claim_manual_bot_routine(&run_id, &routine_id, now, now)?
    {
        zaobot_core::db::ManualRoutineClaimOutcome::Claimed(run) => *run,

        zaobot_core::db::ManualRoutineClaimOutcome::CapabilityDenied => {
            return Err(ApiError::Coded {
                status: AxumStatusCode::BAD_REQUEST,
                code: "permission_denied",
                message: "该 Bot 未开启低风险执行权限".into(),
            });
        }
        zaobot_core::db::ManualRoutineClaimOutcome::Active => {
            return Err(routine_conflict(
                "routine_active",
                "该例行任务已有排队/执行的回执；同一秒也不能重复触发",
            ));
        }
        zaobot_core::db::ManualRoutineClaimOutcome::Stale => {
            return Err(ApiError::NotFound("该例行任务".into()));
        }
    };
    routine_audit(
        &state,
        &who,
        "bot_routine_manual",
        &format!(
            "{} run={}",
            routine_detail_text(&id, &routine, "queued"),
            run_id
        ),
    );
    let bg_state = state.clone();
    tokio::spawn(async move {
        crate::bot_routines::run_claimed(bg_state, routine, run, guard).await;
    });
    Ok((
        AxumStatusCode::ACCEPTED,
        Json(json!({
            "item": {
                "id": run_id,
                "execution_status": "queued",
                "execution_kind": "manual",
            }
        })),
    ))
}

// ---------------- ZAO-NOTIFY-01：例行任务通知 ----------------

fn notification_configured(row: &zaobot_core::db::BotRoutineNotificationRow) -> bool {
    row.webhook_enc
        .as_deref()
        .map(str::trim)
        .map(|enc| !enc.is_empty())
        .unwrap_or(false)
}

fn notification_invalid(message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status: AxumStatusCode::BAD_REQUEST,
        code: "invalid_notification",
        message: message.into(),
    }
}

/// Never includes the Webhook URL or its ciphertext.
fn notification_item(row: &zaobot_core::db::BotRoutineNotificationRow) -> Value {
    json!({
        "enabled": row.enabled,
        "configured": notification_configured(row),
        "on_success": row.on_success,
        "on_failure": row.on_failure,
        "on_skipped": row.on_skipped,
        "last_status": row.last_status,
        "last_error": row.last_error,
    })
}

fn notification_audit_detail(
    bot_id: &str,
    routine_id: &str,
    enabled: bool,
    configured: bool,
    on_success: bool,
    on_failure: bool,
    on_skipped: bool,
) -> String {
    // Only ids, booleans and stable states: never the URL or ciphertext.
    format!(
        "bot={bot_id} routine={routine_id} enabled={enabled} configured={configured} \
         success={on_success} failure={on_failure} skipped={on_skipped}"
    )
}

pub async fn routine_notification(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    // Archived Bots stay readable.
    owned_bot(&state, who.user_id, &id)?;
    let row = state
        .db
        .get_bot_routine_notification(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    Ok(Json(json!({"item": notification_item(&row)})))
}

pub async fn update_routine_notification(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
    Json(req): Json<RoutineNotificationWrite>,
) -> ApiResult<Json<Value>> {
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    let _bot = owned_bot(&state, who.user_id, &id)?;
    let current = state
        .db
        .get_bot_routine_notification(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;

    let mut enabled = req.enabled.unwrap_or(current.enabled);
    let mut webhook_enc = current.webhook_enc.clone();
    if let Some(raw) = req.webhook_url.as_deref() {
        let target = raw.trim();
        if target.is_empty() {
            // 空字符串清除地址并停用；URL 只写，不在这里回显。
            webhook_enc = None;
            enabled = false;
        } else {
            // 复用告警 Webhook 的长度/协议/SSRF 校验，错误信息不含 URL。
            let _ = crate::routes_alerts::validate_target(target).map_err(|err| match err {
                ApiError::BadRequest(message) => notification_invalid(message),
                other => other,
            })?;
            let blob = state.key.encrypt_str(target).map_err(|e| {
                tracing::error!(error = %e, "加密例行任务通知地址失败");
                ApiError::Internal("保存通知地址失败".into())
            })?;
            webhook_enc = Some(hex::encode(blob));
        }
    }
    let configured = webhook_enc
        .as_deref()
        .map(str::trim)
        .map(|enc| !enc.is_empty())
        .unwrap_or(false);
    if enabled && !configured {
        return Err(notification_invalid("启用通知前必须填写 Webhook 地址"));
    }

    let on_success = req.on_success.unwrap_or(current.on_success);
    let on_failure = req.on_failure.unwrap_or(current.on_failure);
    let on_skipped = req.on_skipped.unwrap_or(current.on_skipped);
    if !state.db.update_bot_routine_notification(
        who.user_id,
        &id,
        &routine_id,
        enabled,
        webhook_enc.as_deref(),
        on_success,
        on_failure,
        on_skipped,
    )? {
        return Err(ApiError::NotFound("该例行任务".into()));
    }
    routine_audit(
        &state,
        &who,
        "bot_routine_notify_configured",
        &notification_audit_detail(
            &id,
            &routine_id,
            enabled,
            configured,
            on_success,
            on_failure,
            on_skipped,
        ),
    );
    let row = state
        .db
        .get_bot_routine_notification(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    Ok(Json(json!({"item": notification_item(&row)})))
}

pub async fn test_routine_notification(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path((id, routine_id)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let bot = owned_bot(&state, who.user_id, &id)?;
    let routine = state
        .db
        .get_bot_routine(who.user_id, &id, &routine_id)?
        .ok_or_else(|| ApiError::NotFound("该例行任务".into()))?;
    let Some(enc) = routine
        .notify_webhook_enc
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    else {
        return Err(ApiError::Coded {
            status: AxumStatusCode::BAD_REQUEST,
            code: "notify_not_configured",
            message: "尚未配置 Webhook 地址".into(),
        });
    };
    let url =
        crate::bot_routines::decrypt_routine_webhook(&state, Some(enc)).map_err(|message| {
            ApiError::Coded {
                status: AxumStatusCode::BAD_REQUEST,
                code: "notify_not_configured",
                message,
            }
        })?;
    let payload = crate::bot_routines::notification_test_payload(&bot.name, &routine);
    let result = state.webhook.post_json(&url, &payload).await;
    let detail = match &result {
        Ok(response) => format!(
            "bot={id} routine={routine_id} result=ok status={}",
            response.status
        ),
        Err(failure) => format!(
            "bot={id} routine={routine_id} result=failed status={}",
            failure
                .status
                .map(|status| status.to_string())
                .unwrap_or_else(|| "-".into())
        ),
    };
    routine_audit(&state, &who, "bot_routine_notify_test", &detail);
    match result {
        Ok(response) => Ok(Json(json!({"ok": true, "status": response.status}))),
        Err(failure) => Ok(Json(json!({
            "ok": false,
            "status": failure.status,
            "error": format!("发送失败（已重试一次）：{}", failure.summary()),
        }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zaobot_core::config::test_config;

    fn state(tag: &str) -> (AppState, ()) {
        let cfg = test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        (AppState::for_test(cfg, db), ())
    }

    fn identity() -> zaobot_core::model::Identity {
        zaobot_core::model::Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        }
    }

    fn identity_for(user_id: i64, username: &str) -> zaobot_core::model::Identity {
        zaobot_core::model::Identity {
            user_id,
            username: username.into(),
            must_change_password: false,
        }
    }

    #[test]
    fn bot_patch_decoder_distinguishes_omitted_null_and_values() {
        let omitted: BotWrite = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.provider_id, None);
        assert_eq!(omitted.limits.unwrap_or_default().max_steps, None);
        let cleared: BotWrite = serde_json::from_str(
            r#"{"provider_id":null,"avatar":null,"limits":{"max_steps":null}}"#,
        )
        .unwrap();
        assert_eq!(cleared.provider_id, Some(None));
        assert_eq!(cleared.avatar, Some(None));
        assert_eq!(cleared.limits.unwrap().max_steps, Some(None));
        let values: BotWrite =
            serde_json::from_str(r#"{"provider_id":"p_1","limits":{"max_steps":3}}"#).unwrap();
        assert_eq!(values.provider_id, Some(Some("p_1".into())));
        assert_eq!(values.limits.unwrap().max_steps, Some(Some(3)));

        let omitted: RoutineWrite = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.schedule, None);
        assert_eq!(omitted.params, None);
        assert_eq!(omitted.enabled, None);
        let cleared: RoutineWrite = serde_json::from_str(r#"{"schedule":null}"#).unwrap();
        assert_eq!(cleared.schedule, Some(None));
        let cleared: RoutineWrite = serde_json::from_str(r#"{"params":null}"#).unwrap();
        assert_eq!(cleared.params, Some(None));
        let value: RoutineWrite = serde_json::from_str(r#"{"schedule":"0 9 * * *"}"#).unwrap();
        assert_eq!(value.schedule, Some(Some("0 9 * * *".into())));
        let value: RoutineWrite =
            serde_json::from_str(r#"{"params":{"sections":["host","disks"]}}"#).unwrap();
        assert_eq!(value.params.unwrap().unwrap()["sections"][1], "disks");

        let omitted: MemoryWrite = serde_json::from_str("{}").unwrap();
        assert_eq!(omitted.source_session_id, None);
        let cleared: MemoryWrite = serde_json::from_str(r#"{"source_session_id":null}"#).unwrap();
        assert_eq!(cleared.source_session_id, Some(None));
    }

    #[tokio::test]
    async fn bot_memory_ownership_patch_and_secret_rejection() {
        let (state, _) = state("bot-memory");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        let session = state
            .db
            .create_agent_session_for_bot(1, "s", None, &bot.id)
            .unwrap();
        state
            .db
            .append_agent_message(&session.id, "user", "来源")
            .unwrap();
        let (_, Json(v)) = create_memory(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id.clone()),
            Json(MemoryWrite {
                title: Some("t".into()),
                content: Some("c".into()),
                source_session_id: Some(Some(session.id.clone())),
            }),
        )
        .await
        .unwrap();
        let id = v["item"]["id"].as_str().unwrap().to_string();
        let Json(v) = update_memory(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), id.clone())),
            Json(MemoryWrite {
                content: Some("updated".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["title"], "t");
        assert_eq!(v["item"]["source_session_id"], session.id);
        let Json(v) = update_memory(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), id.clone())),
            Json(MemoryWrite {
                source_session_id: Some(None),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["content"], "updated");
        assert!(v["item"]["source_session_id"].is_null());
        let Json(v) = update_memory(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), id)),
            Json(MemoryWrite {
                source_session_id: Some(Some(session.id.clone())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["source_session_id"], session.id);
        let err = create_memory(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id),
            Json(MemoryWrite {
                title: Some("t".into()),
                content: Some("zb_secret".into()),
                source_session_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Coded {
                code: "invalid_memory",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn bot_routines_patch_three_state_and_enable_rules() {
        let (state, _) = state("bot-routines");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        // 低风险执行是启用例行任务的显式前提。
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
            .unwrap();
        let (_, Json(v)) = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id.clone()),
            Json(RoutineWrite {
                name: Some(Some("r".into())),
                instruction: Some(Some("report".into())),
                task_type: Some(Some("host_inspect".into())),
                params: Some(Some(serde_json::json!({}))),
                schedule: Some(Some("0 9 * * *".into())),
                enabled: Some(Some(true)),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["schedule"], "0 9 * * *");
        assert_eq!(v["item"]["effective_enabled"], true);
        assert!(v["item"]["next_run_at"].as_i64().unwrap() > 0);
        let first_revision = v["item"]["config_revision"].as_i64().unwrap();
        let id = v["item"]["id"].as_str().unwrap().to_string();
        let Json(v) = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), id.clone())),
            Json(RoutineWrite {
                name: Some(Some("renamed".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            v["item"]["enabled"], true,
            "omitted enabled preserves the stored value"
        );
        assert_eq!(v["item"]["schedule"], "0 9 * * *");
        assert!(
            v["item"]["config_revision"].as_i64().unwrap() > first_revision,
            "任何定义变化都递增 config_revision"
        );
        let Json(v) = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), id.clone())),
            Json(RoutineWrite {
                schedule: Some(None),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert!(
            v["item"]["schedule"].is_null(),
            "explicit null clears schedule"
        );
        assert_eq!(v["item"]["enabled"], false, "schedule:null 强制停用");
        assert!(v["item"]["next_run_at"].is_null());
        let err = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id),
            Json(RoutineWrite {
                name: Some(Some("bad".into())),
                task_type: Some(Some("shell".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Coded {
                code: "invalid_routine",
                ..
            }
        ));
    }

    #[tokio::test]
    async fn bot_routine_enable_requires_low_risk_capability() {
        let (state, _) = state("bot-routines-capability");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        let err = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id.clone()),
            Json(RoutineWrite {
                name: Some(Some("r".into())),
                task_type: Some(Some("host_inspect".into())),
                schedule: Some(Some("0 9 * * *".into())),
                enabled: Some(Some(true)),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Coded {
                code: "permission_denied",
                ..
            }
        ));
        // 禁用状态下允许保存定义，但不产生 next_run_at。
        let (_, Json(v)) = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id.clone()),
            Json(RoutineWrite {
                name: Some(Some("paused".into())),
                task_type: Some(Some("host_inspect".into())),
                schedule: Some(Some("0 9 * * *".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["enabled"], false);
        assert!(v["item"]["next_run_at"].is_null());
        assert_eq!(v["item"]["blocked_reason"], "disabled");
    }

    #[test]
    fn bot_secret_shape_uses_token_boundaries() {
        for benign in [
            "risk-aware maintenance",
            "task-force checklist",
            "请检查磁盘",
            "akia 是小写普通文本",
        ] {
            assert!(!secret_shape(benign), "false positive: {benign}");
        }
        for secret in [
            "zb_canary123",
            "sk-canary123",
            "ghp_canary123",
            "AKIACANARY123",
            "-----BEGIN PRIVATE KEY-----",
        ] {
            assert!(secret_shape(secret), "missed: {secret}");
            assert!(
                matches!(validate_text("invalid_memory", secret, 2000, true), Err(ApiError::Coded { message, .. }) if !message.contains(secret))
            );
        }
    }

    #[test]
    fn bot_limits_clamp_without_enlarging_smaller_values() {
        let (state, _) = state("bot-limits");
        let limits = clamp_limits(
            Limits {
                max_steps: Some(Some(2)),
                max_history_messages: Some(Some(3)),
                max_tool_result_chars: Some(Some(300)),
            },
            &state.settings,
        );
        assert_eq!(limits.max_steps, Some(Some(2)));
        assert_eq!(limits.max_history_messages, Some(Some(3)));
        assert_eq!(limits.max_tool_result_chars, Some(Some(300)));
        let limits = clamp_limits(
            Limits {
                max_steps: Some(Some(999)),
                max_history_messages: Some(Some(999)),
                max_tool_result_chars: Some(Some(99999)),
            },
            &state.settings,
        );
        assert_eq!(limits.max_steps, Some(Some(6)));
        assert_eq!(limits.max_history_messages, Some(Some(40)));
        assert_eq!(limits.max_tool_result_chars, Some(Some(8000)));
    }

    #[test]
    fn bot_multiline_text_allowed_but_other_controls_rejected() {
        assert!(validate_text("invalid_bot", "第一行\n第二行\r\n\t缩进", 4000, false).is_ok());
        assert!(validate_text("invalid_memory", "记忆\n第二行", 2000, true).is_ok());
        assert!(validate_text("invalid_memory", "bad\u{0}", 2000, true).is_err());
        assert!(validate_text("invalid_memory", "bad\u{1b}", 2000, true).is_err());
    }

    fn grant_low_risk(state: &AppState, bot_id: &str) {
        state
            .db
            .update_bot(
                1,
                bot_id,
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
    }

    async fn enabled_host_routine(state: &AppState, bot_id: &str) -> (String, i64, i64) {
        let (_, Json(v)) = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot_id.to_string()),
            Json(RoutineWrite {
                name: Some(Some("巡检".into())),
                instruction: Some(Some("只读巡检".into())),
                task_type: Some(Some("host_inspect".into())),
                params: Some(Some(json!({"sections": ["host"]}))),
                schedule: Some(Some("0 3 * * *".into())),
                enabled: Some(Some(true)),
            }),
        )
        .await
        .unwrap();
        let item = &v["item"];
        (
            item["id"].as_str().unwrap().to_string(),
            item["next_run_at"].as_i64().unwrap(),
            item["config_revision"].as_i64().unwrap(),
        )
    }

    #[tokio::test]
    async fn bot_routine_api_is_user_scoped_and_rejects_null_patch() {
        let (state, _) = state("routine-api-owner");
        state.db.create_user("admin", "h", false).unwrap();
        let bob = state.db.create_user("bob", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        let bob_bot = state.db.ensure_default_bot(bob).unwrap();
        grant_low_risk(&state, &bot.id);
        let (routine_id, _, _) = enabled_host_routine(&state, &bot.id).await;

        // 审计 detail 只含 id/类型/版本/状态，不含参数或路径。
        let audit = state.db.recent_audit(20).unwrap();
        let created = audit
            .iter()
            .find(|entry| entry.action == "bot_routine_created")
            .expect("创建必须写审计");
        let detail = created.detail.as_deref().unwrap_or("");
        assert!(
            !detail.contains("sections") && !detail.contains('{') && !detail.contains('/'),
            "审计不能包含参数或路径：{detail}"
        );

        for result in [
            routines(
                State(state.clone()),
                AuthUser(identity_for(bob, "bob")),
                Path(bot.id.clone()),
            )
            .await
            .map(|_| ()),
            routine_detail(
                State(state.clone()),
                AuthUser(identity_for(bob, "bob")),
                Path((bot.id.clone(), routine_id.clone())),
            )
            .await
            .map(|_| ()),
            routine_runs(
                State(state.clone()),
                AuthUser(identity_for(bob, "bob")),
                Path((bob_bot.id.clone(), routine_id.clone())),
                axum::extract::Query(RunListQuery {
                    limit: None,
                    cursor: None,
                }),
            )
            .await
            .map(|_| ()),
            run_routine_now(
                State(state.clone()),
                AuthUser(identity_for(bob, "bob")),
                Path((bob_bot.id.clone(), routine_id.clone())),
            )
            .await
            .map(|_| ()),
        ] {
            assert!(matches!(&result, Err(ApiError::NotFound(_))), "{result:?}");
        }

        let err = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                params: Some(None),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Coded {
                code: "invalid_routine",
                ..
            }
        ));
        let err = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                task_type: Some(Some("db_dump".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "invalid_routine",
                    ..
                }
            ),
            "切换 task_type 未带新 params 必须拒绝：{err:?}"
        );
    }

    #[tokio::test]
    async fn bot_routine_active_only_allows_pause_and_blocks_delete() {
        let (state, _) = state("routine-api-active");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        grant_low_risk(&state, &bot.id);
        let (routine_id, next, revision) = enabled_host_routine(&state, &bot.id).await;
        let now = zaobot_playbook::time::now_secs();
        let claimed = state
            .db
            .claim_scheduled_bot_routine(
                "brr_api_active",
                &routine_id,
                next,
                next + 3600,
                revision,
                Some(&zaobot_core::host::current_timezone()),
                now,
            )
            .unwrap();
        assert!(matches!(
            claimed,
            zaobot_core::db::RoutineClaimOutcome::Claimed(_)
        ));

        let err = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                name: Some(Some("renamed".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Coded {
                code: "routine_active",
                ..
            }
        ));
        let err = delete_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            ApiError::Coded {
                code: "routine_active",
                ..
            }
        ));

        // 仅 {enabled:false} 可以在 active 时成功；不取消正在执行的回执。
        let Json(v) = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                enabled: Some(Some(false)),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["enabled"], false);
        assert!(v["item"]["next_run_at"].is_null());
        assert!(
            state
                .db
                .active_bot_routine_run(&routine_id)
                .unwrap()
                .is_some(),
            "暂停不得取消 active 回执"
        );
        // 回执终结后才能删除定义。
        state
            .db
            .finish_bot_routine_run(
                "brr_api_active",
                "queued",
                "skipped",
                Some("late"),
                "{}",
                None,
                now + 1,
            )
            .unwrap();
        let Json(v) = delete_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(
            state
                .db
                .list_bot_routine_runs(1, &bot.id, &routine_id, 10, None)
                .unwrap()
                .len(),
            1,
            "删除定义不删除回执"
        );
    }

    #[tokio::test]
    async fn bot_routine_manual_run_keeps_next_run_and_second_call_conflicts() {
        let (state, _) = state("routine-api-manual");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        grant_low_risk(&state, &bot.id);
        let (routine_id, next, _) = enabled_host_routine(&state, &bot.id).await;

        let (status, Json(v)) = run_routine_now(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
        )
        .await
        .unwrap();
        assert_eq!(status, AxumStatusCode::ACCEPTED);
        assert_eq!(v["item"]["execution_status"], "queued");
        assert_eq!(v["item"]["execution_kind"], "manual");
        let after = state
            .db
            .get_bot_routine(1, &bot.id, &routine_id)
            .unwrap()
            .unwrap();
        assert_eq!(after.next_run_at, Some(next), "手动执行不修改 next_run_at");
        // 等第一次回执终结，再制造一个 active 回执，验证手动入口 409。
        for _ in 0..200 {
            if state
                .db
                .active_bot_routine_run(&routine_id)
                .unwrap()
                .is_none()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let hold_at = zaobot_playbook::time::now_secs() + 10;
        state
            .db
            .claim_manual_bot_routine("brr_hold", &routine_id, hold_at, hold_at)
            .unwrap();
        let err = run_routine_now(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "routine_active",
                    ..
                }
            ),
            "active 回执必须拒绝再次手动执行：{err:?}"
        );
    }

    #[tokio::test]
    async fn bot_routine_runs_paginate_with_opaque_cursor() {
        let (state, _) = state("routine-api-runs");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        grant_low_risk(&state, &bot.id);
        let (routine_id, _, _) = enabled_host_routine(&state, &bot.id).await;
        let base = zaobot_playbook::time::now_secs();
        for (index, at) in [base - 2, base - 1, base].into_iter().enumerate() {
            let run_id = format!("brr_page_{index}");
            state
                .db
                .claim_manual_bot_routine(&run_id, &routine_id, at, at)
                .unwrap();
            state
                .db
                .finish_bot_routine_run(&run_id, "queued", "skipped", Some("late"), "{}", None, at)
                .unwrap();
        }
        let Json(first) = routine_runs(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            axum::extract::Query(RunListQuery {
                limit: Some(2),
                cursor: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), 2);
        assert_eq!(first["items"][0]["scheduled_at"], base);
        let cursor = first["next_cursor"].as_str().unwrap().to_string();
        assert!(crate::bot_routines::decode_cursor(&cursor).is_some());
        let Json(second) = routine_runs(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            axum::extract::Query(RunListQuery {
                limit: Some(2),
                cursor: Some(cursor),
            }),
        )
        .await
        .unwrap();
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert!(second["next_cursor"].is_null());
        assert_eq!(second["items"][0]["scheduled_at"], base - 2);
        assert_eq!(
            second["items"][0]["delivery_status"], "not_requested",
            "第一版绝不发送通知"
        );
    }

    #[tokio::test]
    async fn bot_routine_param_tampering_is_rejected_at_the_api() {
        let (state, _) = state("routine-api-params");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        grant_low_risk(&state, &bot.id);
        for (task_type, params, code) in [
            (
                "host_inspect",
                serde_json::json!({"sections": ["host", "bogus"]}),
                "invalid_routine",
            ),
            (
                "site_backup",
                serde_json::json!({"site": "example.com", "site_root": "/tmp"}),
                "invalid_routine",
            ),
            (
                "site_backup",
                serde_json::json!({"site": "missing.example.com"}),
                "routine_not_managed",
            ),
            (
                "db_dump",
                serde_json::json!({"database": "shop", "dump_file": "x.sql"}),
                "invalid_routine",
            ),
            (
                "db_dump",
                serde_json::json!({"database": "shop", "connection": "missing"}),
                "routine_not_managed",
            ),
        ] {
            let err = create_routine(
                State(state.clone()),
                AuthUser(identity()),
                Path(bot.id.clone()),
                Json(RoutineWrite {
                    name: Some(Some("bad".into())),
                    task_type: Some(Some(task_type.into())),
                    params: Some(Some(params.clone())),
                    schedule: Some(Some("0 9 * * *".into())),
                    enabled: Some(Some(true)),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(&err, ApiError::Coded { code: got, .. } if *got == code),
                "{task_type} {params} 应返回 {code}，实际 {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn bot_routine_detail_hides_unknown_or_secret_params() {
        let (state, _) = state("routine-detail-secret-params");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        let routine = state
            .db
            .create_bot_routine(
                1,
                &bot.id,
                "tampered",
                "",
                "host_inspect",
                r#"{"sections":["host"],"command":"rm -rf /","secret":"zb_canary123"}"#,
                Some("0 9 * * *"),
                false,
                None,
                None,
                "{}",
            )
            .unwrap()
            .unwrap();
        let Json(v) = routine_detail(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine.id.clone())),
        )
        .await
        .unwrap();
        assert_eq!(
            v["item"]["params"],
            serde_json::json!({}),
            "历史坏参数不能原样回显"
        );
        let Json(v) = routines(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(v["items"][0]["params"], serde_json::json!({}));
    }

    #[tokio::test]
    async fn bot_routine_text_edits_and_pause_do_not_require_a_live_target() {
        let (state, _) = state("routine-text-target");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        grant_low_risk(&state, &bot.id);
        let available = state.cfg.data_dir.join("nginx/sites-available");
        std::fs::create_dir_all(&available).unwrap();
        let conf = available.join("zaobot.example.com.conf");
        std::fs::write(
            &conf,
            "# 由 ZaoBot 生成\n# zaobot-meta: {\"v\":1,\"kind\":\"html\",\"domain\":\"zaobot.example.com\",\"root\":\"/var/www/zaobot\"}\nserver {\n    listen 80;\n    server_name zaobot.example.com;\n}\n",
        )
        .unwrap();
        let (_, Json(v)) = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot.id.clone()),
            Json(RoutineWrite {
                name: Some(Some("backup".into())),
                task_type: Some(Some("site_backup".into())),
                params: Some(Some(serde_json::json!({"site": "zaobot.example.com"}))),
                schedule: Some(Some("0 9 * * *".into())),
                enabled: Some(Some(true)),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let routine_id = v["item"]["id"].as_str().unwrap().to_string();
        let next_before = v["item"]["next_run_at"].as_i64().unwrap();
        let revision_before = v["item"]["config_revision"].as_i64().unwrap();

        // 目标站点消失：纯 name 编辑必须成功，且不重算 next。
        std::fs::remove_file(&conf).unwrap();
        let Json(v) = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                name: Some(Some("renamed".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["name"], "renamed");
        assert_eq!(v["item"]["enabled"], true);
        assert_eq!(
            v["item"]["next_run_at"], next_before,
            "纯文本编辑不得因目标失效而重算 next"
        );
        assert!(v["item"]["config_revision"].as_i64().unwrap() > revision_before);
        assert_eq!(v["item"]["blocked_reason"], "policy_changed");

        // 改 schedule 属于执行字段：目标失效必须完整校验并拒绝。
        let err = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                schedule: Some(Some("0 10 * * *".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "routine_not_managed",
                    ..
                }
            ),
            "{err:?}"
        );

        // 纯 {enabled:false} 直接暂停，不校验失效目标。
        let Json(v) = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                enabled: Some(Some(false)),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["enabled"], false);
        assert!(v["item"]["next_run_at"].is_null());

        // 已停用后纯 name 编辑仍然允许。
        let Json(v) = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                instruction: Some(Some("仍然可以整理说明".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["instruction"], "仍然可以整理说明");
        assert_eq!(v["item"]["enabled"], false);

        // 已停用但改执行参数：完整校验，目标缺失则拒绝。
        let err = update_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path((bot.id.clone(), routine_id.clone())),
            Json(RoutineWrite {
                params: Some(Some(serde_json::json!({"site": "other.example.com"}))),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "routine_not_managed",
                    ..
                }
            ),
            "{err:?}"
        );
    }

    // ---------------- ZAO-NOTIFY-01：通知 API ----------------

    use axum::Router;
    use axum::routing::post;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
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

    fn notification_bot(state: &AppState) -> BotProfileRow {
        state.db.create_user("admin", "h", false).unwrap();
        state.db.ensure_default_bot(1).unwrap()
    }

    async fn notification_routine(state: &AppState, bot_id: &str, name: &str) -> String {
        let (_, Json(v)) = create_routine(
            State(state.clone()),
            AuthUser(identity()),
            Path(bot_id.to_string()),
            Json(RoutineWrite {
                name: Some(Some(name.into())),
                task_type: Some(Some("host_inspect".into())),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        v["item"]["id"].as_str().unwrap().to_string()
    }

    fn notification_path(bot_id: &str, routine_id: &str) -> Path<(String, String)> {
        Path((bot_id.to_string(), routine_id.to_string()))
    }

    #[tokio::test]
    async fn routine_notify_api_owner_scope_no_echo_validation() {
        let (state, _) = state("routine-notify-api");
        let bot = notification_bot(&state);
        let routine_id = notification_routine(&state, &bot.id, "通知任务").await;
        let url = "https://hooks.example.com/services/abc?token=super-secret";
        let Json(v) = update_routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &routine_id),
            Json(RoutineNotificationWrite {
                enabled: Some(true),
                webhook_url: Some(url.into()),
                on_success: Some(false),
                on_failure: Some(true),
                on_skipped: Some(true),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["enabled"], true);
        assert_eq!(v["item"]["configured"], true);
        assert_eq!(v["item"]["on_success"], false);
        assert_eq!(v["item"]["on_failure"], true);
        assert_eq!(v["item"]["on_skipped"], true);
        assert!(v["item"]["last_status"].is_null());
        let body_text = serde_json::to_string(&v).unwrap();
        assert!(!body_text.contains("hooks.example.com"), "{body_text}");
        assert!(!body_text.contains("super-secret"), "{body_text}");
        assert!(!body_text.contains("webhook_enc"), "{body_text}");

        // URL 加密落库，主密钥可解。
        let row = state
            .db
            .get_bot_routine(1, &bot.id, &routine_id)
            .unwrap()
            .unwrap();
        let enc = hex::decode(row.notify_webhook_enc.as_deref().unwrap()).unwrap();
        assert_eq!(state.key.decrypt_str(&enc).unwrap(), url);

        let Json(got) = routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &routine_id),
        )
        .await
        .unwrap();
        let got_text = serde_json::to_string(&got).unwrap();
        assert!(!got_text.contains("hooks.example.com"), "{got_text}");
        assert!(!got_text.contains("super-secret"), "{got_text}");
        assert_eq!(got["item"]["configured"], true);

        // 审计 detail 不含 URL/token。
        let audit = state.db.recent_audit(20).unwrap();
        let configured = audit
            .iter()
            .find(|entry| entry.action == "bot_routine_notify_configured")
            .expect("必须写通知配置审计");
        let detail = configured.detail.as_deref().unwrap_or("");
        assert!(!detail.contains("hooks.example.com"), "{detail}");
        assert!(!detail.contains("super-secret"), "{detail}");
        assert!(detail.contains(&bot.id), "{detail}");
        assert!(detail.contains(&routine_id), "{detail}");

        // 非法 URL：非 URL、非 http(s)、超长都 400。
        for bad in [
            "not a url".to_string(),
            "ftp://example.com/hook".to_string(),
            format!("https://example.com/{}", "a".repeat(2048)),
        ] {
            let err = update_routine_notification(
                State(state.clone()),
                AuthUser(identity()),
                notification_path(&bot.id, &routine_id),
                Json(RoutineNotificationWrite {
                    webhook_url: Some(bad.clone()),
                    ..Default::default()
                }),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    ApiError::Coded {
                        code: "invalid_notification",
                        ..
                    }
                ),
                "{bad}: {err:?}"
            );
        }

        // 新 routine 未配置 URL 时不能启用。
        let fresh_id = notification_routine(&state, &bot.id, "未配置").await;
        let err = update_routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &fresh_id),
            Json(RoutineNotificationWrite {
                enabled: Some(true),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "invalid_notification",
                    ..
                }
            ),
            "{err:?}"
        );

        // 空字符串清除 URL 并停用（即使同一请求 enabled=true）。
        let Json(cleared) = update_routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &routine_id),
            Json(RoutineNotificationWrite {
                enabled: Some(true),
                webhook_url: Some(String::new()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(cleared["item"]["enabled"], false);
        assert_eq!(cleared["item"]["configured"], false);
        let cleared_row = state
            .db
            .get_bot_routine(1, &bot.id, &routine_id)
            .unwrap()
            .unwrap();
        assert!(cleared_row.notify_webhook_enc.is_none());

        // 跨用户/跨 Bot 一律 404。
        let other_user = identity_for(2, "other");
        let err = routine_notification(
            State(state.clone()),
            AuthUser(other_user.clone()),
            notification_path(&bot.id, &routine_id),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "{err:?}");
        let err = update_routine_notification(
            State(state.clone()),
            AuthUser(other_user.clone()),
            notification_path(&bot.id, &routine_id),
            Json(RoutineNotificationWrite {
                enabled: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "{err:?}");
    }

    #[tokio::test]
    async fn routine_notify_test_endpoint_success_failure_and_safe_audit() {
        let (state, _) = state("routine-notify-test");
        let state = state.with_webhook_retry_delay(Duration::from_millis(5));
        let bot = notification_bot(&state);
        let routine_id = notification_routine(&state, &bot.id, "测试通知").await;
        let receiver = notify_receiver(0).await;
        let url = format!("{}?token=super-secret", receiver.url);
        let enc = hex::encode(state.key.encrypt_str(&url).unwrap());
        state
            .db
            .update_bot_routine_notification(
                1,
                &bot.id,
                &routine_id,
                true,
                Some(&enc),
                true,
                true,
                false,
            )
            .unwrap();
        let Json(success) = test_routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &routine_id),
        )
        .await
        .unwrap();
        assert_eq!(success["ok"], true);
        assert_eq!(success["status"], 200);
        let bodies = receiver.bodies();
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0]["source"], "zao_bot_routine");
        assert_eq!(bodies[0]["test"], true);
        assert!(bodies[0]["run"].is_null());
        assert_eq!(bodies[0]["bot"]["id"], bot.id);
        assert_eq!(bodies[0]["routine"]["id"], routine_id);
        let sent_text = serde_json::to_string(&bodies[0]).unwrap();
        assert!(!sent_text.contains("super-secret"), "{sent_text}");
        assert!(!sent_text.contains("127.0.0.1"), "{sent_text}");

        // 两次 500：测试失败返回 ok=false/status=500，安全文案不含 URL/token。
        let failing = notify_receiver(2).await;
        let url = format!("{}?token=super-secret", failing.url);
        let enc = hex::encode(state.key.encrypt_str(&url).unwrap());
        state
            .db
            .update_bot_routine_notification(
                1,
                &bot.id,
                &routine_id,
                true,
                Some(&enc),
                true,
                true,
                false,
            )
            .unwrap();
        let Json(failure) = test_routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &routine_id),
        )
        .await
        .unwrap();
        assert_eq!(failure["ok"], false);
        assert_eq!(failure["status"], 500);
        let message = failure["error"].as_str().unwrap();
        assert!(message.contains("HTTP 500"), "{message}");
        assert!(!message.contains("super-secret"), "{message}");
        assert!(!message.contains("127.0.0.1"), "{message}");
        assert_eq!(failing.count(), 2, "测试发送同样重试一次");

        let audit = state.db.recent_audit(20).unwrap();
        let tests: Vec<_> = audit
            .iter()
            .filter(|entry| entry.action == "bot_routine_notify_test")
            .collect();
        assert_eq!(tests.len(), 2);
        for entry in tests {
            let detail = entry.detail.as_deref().unwrap_or("");
            assert!(!detail.contains("super-secret"), "{detail}");
            assert!(!detail.contains("127.0.0.1"), "{detail}");
            assert!(!detail.contains("http"), "{detail}");
        }

        // 未配置：400 notify_not_configured。
        let fresh_id = notification_routine(&state, &bot.id, "未配置测试").await;
        let err = test_routine_notification(
            State(state.clone()),
            AuthUser(identity()),
            notification_path(&bot.id, &fresh_id),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "notify_not_configured",
                    ..
                }
            ),
            "{err:?}"
        );
    }
}
