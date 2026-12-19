//! 模型 provider 的增删改查与能力探测。
//!
//! 只有登录用户能碰——provider 里存着按量计费的 API Key，
//! 泄露等于送人一张能刷的卡。

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::provider::{mask_key, protocol_from_str, protocol_to_str, to_llm_config};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use zaobot_core::model::ProviderRow;
use zaobot_llm::ProviderConfig;

const DEFAULT_TEMPERATURE: f32 = 0.2;
const DEFAULT_TIMEOUT_SECS: u64 = 120;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderReq {
    #[serde(default)]
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    /// 新建必填；更新时留空表示沿用旧 key
    #[serde(default)]
    pub api_key: String,
    pub model: String,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub extra_body: Option<Map<String, Value>>,
    #[serde(default)]
    pub extra_headers: Option<Vec<(String, String)>>,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Serialize)]
pub struct ProviderView {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: Option<u32>,
    pub timeout_secs: u64,
    pub proxy: Option<String>,
    pub supports_tools: Option<bool>,
    pub is_default: bool,
    pub created_at: i64,
    pub has_key: bool,
    pub key_hint: Option<String>,
    /// 解密失败时的原因，让前端能提示「重填一次 key」
    pub key_error: Option<String>,
}

fn view(state: &AppState, row: &ProviderRow) -> ProviderView {
    let (has_key, key_hint, key_error) = match state.key.decrypt_str(&row.api_key_enc) {
        Ok(k) if !k.trim().is_empty() => (true, Some(mask_key(&k)), None),
        Ok(_) => (false, None, None),
        Err(e) => (true, None, Some(e.to_string())),
    };

    ProviderView {
        id: row.id.clone(),
        name: row.name.clone(),
        protocol: row.protocol.clone(),
        base_url: row.base_url.clone(),
        model: row.model.clone(),
        temperature: row.temperature,
        max_tokens: row.max_tokens,
        timeout_secs: row.timeout_secs,
        proxy: row.proxy.clone(),
        supports_tools: row.supports_tools,
        is_default: row.is_default,
        created_at: row.created_at,
        has_key,
        key_hint,
        key_error,
    }
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<impl IntoResponse> {
    let rows = state.db.list_providers()?;
    let items: Vec<ProviderView> = rows.iter().map(|r| view(&state, r)).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn presets(AuthUser(_): AuthUser) -> impl IntoResponse {
    Json(json!({ "presets": ProviderConfig::presets() }))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ProviderReq>,
) -> ApiResult<impl IntoResponse> {
    let id = format!("p_{}", &zaobot_core::auth::generate_token()[..12]);
    let mut row = build_row(&state, &id, &req, None)?;

    // 第一个 provider 自动成为默认，省掉用户「建完发现 Agent 没模型」的一步
    let is_first = state.db.list_providers()?.is_empty();
    row.is_default = row.is_default || is_first;
    state.db.upsert_provider(&row)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "provider_created",
        Some(&format!("{} ({})", row.name, row.model)),
    )?;

    Ok(Json(json!({ "item": view(&state, &row) })))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<ProviderReq>,
) -> ApiResult<impl IntoResponse> {
    let _provider_gate = state.bot_chat_gate.clone().lock_owned().await;
    let existing = state
        .db
        .get_provider(&id)?
        .ok_or_else(|| ApiError::NotFound("该 provider".into()))?;

    let mut row = build_row(&state, &id, &req, Some(&existing))?;
    // 编辑已有 provider 时不该顺手把默认项撤掉
    row.is_default = req.is_default || existing.is_default;
    row.created_at = existing.created_at;
    state.db.upsert_provider(&row)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "provider_updated",
        Some(&format!("{} ({})", row.name, row.model)),
    )?;

    Ok(Json(json!({ "item": view(&state, &row) })))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let _provider_gate = state.bot_chat_gate.clone().lock_owned().await;
    let existing = state
        .db
        .get_provider(&id)?
        .ok_or_else(|| ApiError::NotFound("该 provider".into()))?;

    if let Err(err) = state.db.delete_provider(&id) {
        if matches!(err, zaobot_core::CoreError::Invalid(ref message) if message == "provider_in_use")
        {
            return Err(ApiError::Coded {
                status: axum::http::StatusCode::CONFLICT,
                code: "provider_in_use",
                message: "该模型仍被 Bot 固定使用，请先修改 Bot 的模型选择".into(),
            });
        }
        return Err(err.into());
    }

    // 删掉默认项后立刻指定下一个，避免 Agent 突然「没有模型可用」
    if existing.is_default {
        if let Some(next) = state.db.list_providers()?.first() {
            let next_id = next.id.clone();
            state.db.set_default_provider(&next_id)?;
        }
    }

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "provider_deleted",
        Some(&existing.name),
    )?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn set_default(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    if !state.db.set_default_provider(&id)? {
        return Err(ApiError::NotFound("该 provider".into()));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "provider_default",
        Some(&id),
    )?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn probe(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let row = state
        .db
        .get_provider(&id)?
        .ok_or_else(|| ApiError::NotFound("该 provider".into()))?;
    let cfg = to_llm_config(&state, &row)?;
    let client =
        zaobot_llm::build(&cfg).map_err(|e| ApiError::BadRequest(format!("配置不完整：{e}")))?;

    let r = client
        .probe()
        .await
        .map_err(|e| ApiError::BadRequest(format!("探测失败：{e}")))?;

    state.db.set_provider_probe(&id, r.supports_tools)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "provider_probe",
        Some(&format!(
            "{} tools={} {}ms",
            row.name, r.supports_tools, r.latency_ms
        )),
    )?;

    Ok(Json(json!({
        "reachable": r.reachable,
        "supports_tools": r.supports_tools,
        "supports_stream": r.supports_stream,
        "latency_ms": r.latency_ms,
        "model_echo": r.model_echo,
        "note": r.note,
    })))
}

/// 校验 + 加密 + 组装成行。新建与更新共用，避免两条路径的校验规则漂移。
fn build_row(
    state: &AppState,
    id: &str,
    req: &ProviderReq,
    existing: Option<&ProviderRow>,
) -> ApiResult<ProviderRow> {
    let protocol = protocol_from_str(&req.protocol)?;

    let api_key = if req.api_key.trim().is_empty() {
        match existing {
            Some(e) => state.key.decrypt_str(&e.api_key_enc)?,
            None => String::new(),
        }
    } else {
        req.api_key.trim().to_string()
    };

    let name = if req.name.trim().is_empty() {
        req.model.trim().to_string()
    } else {
        req.name.trim().to_string()
    };

    let cfg = ProviderConfig {
        id: id.to_string(),
        name: name.clone(),
        protocol,
        base_url: req.base_url.trim().to_string(),
        api_key: api_key.clone(),
        model: req.model.trim().to_string(),
        temperature: req.temperature.unwrap_or(DEFAULT_TEMPERATURE),
        max_tokens: req.max_tokens,
        timeout_secs: req.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).max(5),
        extra_body: Default::default(),
        extra_headers: Vec::new(),
        proxy: req.proxy.clone().filter(|p| !p.trim().is_empty()),
        supports_tools: existing.and_then(|e| e.supports_tools),
    };
    cfg.validate().map_err(ApiError::BadRequest)?;

    if !(0.0..=2.0).contains(&cfg.temperature) {
        return Err(ApiError::BadRequest("temperature 应在 0 到 2 之间".into()));
    }

    let extra_body = serde_json::to_string(&req.extra_body.clone().unwrap_or_default())
        .unwrap_or_else(|_| "{}".into());
    let extra_headers = serde_json::to_string(&req.extra_headers.clone().unwrap_or_default())
        .unwrap_or_else(|_| "[]".into());
    let api_key_enc = state.key.encrypt_str(&cfg.api_key)?;

    Ok(ProviderRow {
        id: id.to_string(),
        name,
        protocol: protocol_to_str(protocol).to_string(),
        base_url: cfg.base_url,
        model: cfg.model,
        api_key_enc,
        temperature: cfg.temperature,
        max_tokens: cfg.max_tokens,
        timeout_secs: cfg.timeout_secs,
        extra_body,
        extra_headers,
        proxy: cfg.proxy,
        supports_tools: cfg.supports_tools,
        is_default: req.is_default,
        created_at: existing.map(|e| e.created_at).unwrap_or_else(now),
    })
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::ClientIp;
    use crate::build_router;
    use crate::state::AppState;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::{Request, StatusCode, header};
    use std::net::SocketAddr;
    use tower::ServiceExt;

    /// 新增 provider 之后，最近一条 `provider_created` 审计必须知道
    /// 「谁、从哪」。这两列空着，按量计费的 API Key 就没人负责了。
    #[tokio::test]
    async fn provider_create_audits_user_and_ip() {
        let cfg = zaobot_core::config::test_config("provider_audit");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let hash = zaobot_core::auth::hash_password("Admin-12345").unwrap();
        db.create_user("admin", &hash, false).unwrap();
        let app = build_router(AppState::for_test(cfg, db.clone()));

        let login = serde_json::json!({"username":"admin","password":"Admin-12345"});
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(login.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        let body = serde_json::json!({
            "name": "审计测试",
            "protocol": "openai",
            "base_url": "https://api.example.com/v1",
            "api_key": "sk-test-123456",
            "model": "gpt-test",
        });
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/providers")
            .header("content-type", "application/json")
            .header("cookie", cookie)
            .body(Body::from(body.to_string()))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([203, 0, 113, 7], 40000))));
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let rows = db.recent_audit(10).unwrap();
        let entry = rows
            .iter()
            .find(|r| r.action == "provider_created")
            .expect("应该有一条 provider_created 审计");
        assert_eq!(entry.username.as_deref(), Some("admin"));
        assert_eq!(entry.ip.as_deref(), Some("203.0.113.7"));
    }

    #[tokio::test]
    async fn bot_bound_provider_delete_returns_conflict() {
        let cfg = zaobot_core::config::test_config("provider-bot-bound");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        db.create_user("admin", "h", false).unwrap();
        let row = crate::routes_agent::tests::chat_provider();
        db.upsert_provider(&row).unwrap();
        let bot = db.ensure_default_bot(1).unwrap();
        db.update_bot(
            1,
            &bot.id,
            None,
            None,
            None,
            Some(Some(&row.id)),
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let state = AppState::for_test(cfg, db);
        let who = crate::auth::AuthUser(zaobot_core::model::Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        });
        let err = match delete(
            State(state),
            who,
            ClientIp("127.0.0.1".into()),
            Path(row.id),
        )
        .await
        {
            Ok(_) => panic!("expected conflict"),
            Err(err) => err,
        };
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    code: "provider_in_use",
                    ..
                }
            ),
            "{err:?}"
        );
    }
}
