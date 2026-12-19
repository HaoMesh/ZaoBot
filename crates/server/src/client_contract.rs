//! ZAO-03A `/api/v1` contract constants and shared response helpers.
//!
//! This module intentionally describes only the surface implemented in this
//! stage: device pairing, device tokens and capability discovery. It must not
//! advertise bots, sessions, messages, runs, events, SSE or attachments until
//! those endpoints actually exist.

use crate::error::ApiError;
use axum::Json;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header::CACHE_CONTROL};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;

/// URL major version.
pub const API_VERSION: i64 = 1;
/// Oldest client accepted by this server. Requests without the header are
/// treated as `0.0.0` and rejected with `client_upgrade_required`.
pub const MIN_CLIENT_VERSION: &str = "1.0.0";
/// Build version; distinct from schema and client versions.
pub const BUILD_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The only scope issued to devices in this stage.
pub const DEVICE_SCOPE_BOT_CHAT: &str = "bot.chat";

/// Client declares its semantic version here.
pub const CLIENT_VERSION_HEADER: &str = "x-zao-client-version";
/// `desktop` / `mobile` / `test`; only a request label, never persisted.
pub const CLIENT_PLATFORM_HEADER: &str = "x-zao-client-platform";
/// One-time claim material is header-only.
pub const CLAIM_SECRET_HEADER: &str = "x-zao-claim-secret";

/// Features that are genuinely implemented right now. Attachments are
/// reference-only: uploads are bounded text/image/pdf objects that the model
/// does not read; no multimodal or native/resumable upload is advertised.
pub const FEATURES: &[&str] = &[
    "bots.read",
    "sessions.read",
    "messages.text",
    "runs.follow",
    "events.replay",
    "events.sse",
    "runs.cancel",
    "idempotency",
    "devices.refresh",
    "devices.revoke",
    "attachments.reference_only",
];

/// Event types this server can emit. `message.delta_gap` and
/// `run.resync_required` are live-stream control frames: they do not consume
/// a business seq and are never persisted, but they are real wire types.
pub const EVENT_TYPES: &[&str] = &[
    "run.queued",
    "run.started",
    "message.user.created",
    "message.delta",
    "message.delta_gap",
    "message.finalized",
    "tool.started",
    "tool.completed",
    "approval.required",
    "run.cancel_requested",
    "run.completed",
    "run.failed",
    "run.cancelled",
    "run.interrupted",
    "run.resync_required",
];

/// `GET /api/v1/capabilities` body.
#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub api_version: i64,
    pub min_client_version: &'static str,
    pub build_version: &'static str,
    pub features: Vec<&'static str>,
    pub event_types: Vec<&'static str>,
    pub limits: serde_json::Value,
    pub retention: serde_json::Value,
}

impl Default for Capabilities {
    fn default() -> Self {
        Self {
            api_version: API_VERSION,
            min_client_version: MIN_CLIENT_VERSION,
            build_version: BUILD_VERSION,
            features: FEATURES.to_vec(),
            event_types: EVENT_TYPES.to_vec(),
            limits: json!({
                "text_chars": 8000,
                "events_page_max": 500,
                "message_history_page_max": 200,
                "attachments_per_message": 4,
                "attachment_max_bytes": 10 * 1024 * 1024,
                "events_per_run": 20_000,
                "event_bytes_per_run": 8 * 1024 * 1024,
                "sse_connections_per_device": 4,
                "sse_keepalive_seconds": 15,
            }),
            retention: json!({
                "events_days": 90,
                "runs_days": 180,
            }),
        }
    }
}

impl Capabilities {
    /// Retention is read from the live settings, not hard-coded: capabilities
    /// must describe the running server.
    pub fn with_retention(mut self, events_days: i64, runs_days: i64) -> Self {
        self.retention = json!({
            "events_days": events_days,
            "runs_days": runs_days,
        });
        self
    }
}

pub fn coded(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError::Coded {
        status,
        code,
        message: message.into(),
    }
}

pub fn invalid_json(message: impl Into<String>) -> ApiError {
    coded(StatusCode::BAD_REQUEST, "invalid_json", message)
}

pub fn invalid_request(message: impl Into<String>) -> ApiError {
    coded(StatusCode::BAD_REQUEST, "invalid_request", message)
}

pub fn not_found() -> ApiError {
    coded(StatusCode::NOT_FOUND, "not_found", "资源不存在")
}

pub fn device_credentials_required() -> ApiError {
    coded(
        StatusCode::UNAUTHORIZED,
        "device_credentials_required",
        "该接口需要设备 access token",
    )
}

pub fn browser_credentials_required() -> ApiError {
    coded(
        StatusCode::UNAUTHORIZED,
        "device_credentials_required",
        "该接口只接受浏览器登录会话",
    )
}

pub fn credential_type_not_allowed() -> ApiError {
    coded(
        StatusCode::UNAUTHORIZED,
        "credential_type_not_allowed",
        "该凭证类型不能访问 /api/v1",
    )
}

pub fn invalid_access_token() -> ApiError {
    coded(
        StatusCode::UNAUTHORIZED,
        "invalid_access_token",
        "设备 access token 无效、过期或已撤销",
    )
}

pub fn device_revoked() -> ApiError {
    coded(
        StatusCode::FORBIDDEN,
        "device_revoked",
        "设备已撤销，请重新配对",
    )
}

pub fn device_scope_denied() -> ApiError {
    coded(
        StatusCode::FORBIDDEN,
        "device_scope_denied",
        "设备 scope 不允许该操作",
    )
}

pub fn pairing_invalid() -> ApiError {
    coded(
        StatusCode::BAD_REQUEST,
        "pairing_invalid",
        "配对材料无效或已过期",
    )
}

pub fn idempotency_key_required() -> ApiError {
    coded(
        StatusCode::BAD_REQUEST,
        "idempotency_key_required",
        "缺少或非法的 Idempotency-Key",
    )
}

pub fn idempotency_key_reused() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "idempotency_key_reused",
        "同一个 Idempotency-Key 被用于不同请求体",
    )
}

pub fn client_message_id_reused() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "client_message_id_reused",
        "同一个 client_message_id 被用于不同内容",
    )
}

pub fn invalid_cursor(message: impl Into<String>) -> ApiError {
    coded(StatusCode::BAD_REQUEST, "invalid_cursor", message)
}

pub fn cursor_ahead() -> ApiError {
    coded(
        StatusCode::BAD_REQUEST,
        "cursor_ahead",
        "游标超过当前事件水位",
    )
}

pub fn cursor_conflict() -> ApiError {
    coded(
        StatusCode::BAD_REQUEST,
        "cursor_conflict",
        "after 与 Last-Event-ID 不一致",
    )
}

pub fn run_expired() -> ApiError {
    coded(
        StatusCode::NOT_FOUND,
        "run_expired",
        "该运行已过保留期，请清理本地状态",
    )
}

pub fn snapshot_expired() -> ApiError {
    coded(
        StatusCode::GONE,
        "snapshot_expired",
        "快照不可用，请清理本地状态",
    )
}

pub fn session_chat_active(active_run_id: Option<&str>) -> serde_json::Value {
    let mut body = json!({
        "error": "该会话有进行中的运行，请先停止",
        "code": "session_chat_active",
    });
    if let Some(run_id) = active_run_id {
        body["active_run_id"] = json!(run_id);
    }
    body
}

pub fn attachment_not_ready() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "attachment_not_ready",
        "附件尚未 ready 或已过期",
    )
}

pub fn attachment_in_use() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "attachment_in_use",
        "附件已被消息引用，不能单独删除",
    )
}

pub fn attachment_too_large() -> ApiError {
    coded(
        StatusCode::PAYLOAD_TOO_LARGE,
        "attachment_too_large",
        "附件超过 10 MiB 上限",
    )
}

pub fn attachment_type_mismatch() -> ApiError {
    coded(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "attachment_type_mismatch",
        "附件内容与声明的 MIME 类型不符",
    )
}

pub fn attachment_hash_mismatch() -> ApiError {
    coded(
        StatusCode::BAD_REQUEST,
        "attachment_hash_mismatch",
        "附件哈希与声明不符",
    )
}

pub fn run_not_cancellable() -> ApiError {
    coded(
        StatusCode::CONFLICT,
        "run_not_cancellable",
        "该运行已结束，不能取消",
    )
}

/// Response body is `{error, code, active_run_id}`: the client needs the id
/// to follow or cancel the run that currently owns the session.
pub fn session_run_active(active_run_id: &str) -> serde_json::Value {
    json!({
        "error": "该会话已有进行中的运行",
        "code": "session_run_active",
        "active_run_id": active_run_id,
    })
}

/// 410 body carries the oldest retained seq and the snapshot URL so the
/// client can resync without guessing.
pub fn cursor_expired(oldest_available_seq: i64, snapshot_url: &str) -> serde_json::Value {
    json!({
        "error": "游标超出保留窗口，请从快照恢复",
        "code": "cursor_expired",
        "oldest_available_seq": oldest_available_seq.to_string(),
        "snapshot_url": snapshot_url,
    })
}

pub fn refresh_token_invalid() -> ApiError {
    coded(
        StatusCode::UNAUTHORIZED,
        "refresh_token_invalid",
        "refresh token 无效、过期或已撤销",
    )
}

pub fn refresh_token_reused() -> ApiError {
    coded(
        StatusCode::UNAUTHORIZED,
        "refresh_token_reused",
        "检测到 refresh token 重用，设备已撤销；请重新配对",
    )
}

pub fn client_upgrade_required() -> ApiError {
    ApiError::Coded {
        status: StatusCode::BAD_REQUEST,
        code: "client_upgrade_required",
        message: format!("客户端版本过低，最低要求 {MIN_CLIENT_VERSION}"),
    }
}

pub fn rate_limited(code: &'static str, message: impl Into<String>, retry_after: i64) -> ApiError {
    ApiError::RateLimited {
        code,
        message: message.into(),
        retry_after: retry_after.max(1),
    }
}

pub fn internal_error(e: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %e, "v1 内部错误");
    coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal_error",
        "服务器内部错误",
    )
}

/// Parse `major[.minor[.patch]]`. Anything else is treated as `0.0.0` so a
/// malformed client version fails closed with `client_upgrade_required`.
fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let mut parts = raw.trim().split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = match parts.next() {
        Some(v) => v.parse::<u64>().ok()?,
        None => 0,
    };
    let patch = match parts.next() {
        Some(v) => v.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn require_client_version(headers: &HeaderMap) -> Result<(), ApiError> {
    let raw = headers
        .get(CLIENT_VERSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("0.0.0");
    let version = parse_semver(raw).unwrap_or((0, 0, 0));
    if version < (1, 0, 0) {
        return Err(client_upgrade_required());
    }
    Ok(())
}

/// Parse a small JSON body with a stable `invalid_json` code. All v1 request
/// structs use `deny_unknown_fields`; this helper only handles syntax.
pub fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    if body.is_empty() {
        return Err(invalid_json("请求体不能为空"));
    }
    serde_json::from_slice(body).map_err(|e| invalid_json(format!("请求体不是合法 JSON：{e}")))
}

/// All `/api/v1` responses are non-cacheable, including coded errors.
pub async fn no_store_mw(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let mut resp = next.run(req).await;
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Unregistered `/api/v1/...` paths must be JSON, never the SPA fallback.
pub async fn v1_not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": "API 版本或路径不受支持",
            "hint": "检查 URL 主版本是否为 1，或该端点是否已实现",
            "code": "api_version_not_supported",
        })),
    )
        .into_response()
}

/// Build a JSON response with an explicit status.
pub fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
    let mut resp = Json(body).into_response();
    *resp.status_mut() = status;
    resp
}

/// Empty-body helper for DELETE / revoke endpoints.
pub async fn empty_body(_body: Body) -> Result<(), ApiError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_semver_parsing_fails_closed() {
        assert_eq!(parse_semver("1.0.0"), Some((1, 0, 0)));
        assert_eq!(parse_semver("1.2"), Some((1, 2, 0)));
        assert_eq!(parse_semver("2"), Some((2, 0, 0)));
        assert_eq!(parse_semver("1.0.0-rc1"), None);
        assert_eq!(parse_semver("v1.0.0"), None);
        assert_eq!(parse_semver(""), None);
    }

    #[test]
    fn client_version_requires_declared_version() {
        let mut headers = HeaderMap::new();
        let err = require_client_version(&headers).unwrap_err();
        assert!(matches!(err, ApiError::Coded { code, .. } if code == "client_upgrade_required"));
        headers.insert(CLIENT_VERSION_HEADER, HeaderValue::from_static("1.0.0"));
        assert!(require_client_version(&headers).is_ok());
        headers.insert(CLIENT_VERSION_HEADER, HeaderValue::from_static("0.9.9"));
        assert!(require_client_version(&headers).is_err());
    }

    #[test]
    fn client_capabilities_advertise_only_implemented_features() {
        let caps = Capabilities::default();
        let value = serde_json::to_value(&caps).unwrap();
        let features: Vec<&str> = value["features"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for supported in [
            "bots.read",
            "sessions.read",
            "messages.text",
            "runs.follow",
            "events.replay",
            "events.sse",
            "runs.cancel",
            "idempotency",
            "attachments.reference_only",
        ] {
            assert!(
                features.contains(&supported),
                "capabilities 必须声明已实现能力 {supported}"
            );
        }
        for unsupported in [
            "attachments.native_upload",
            "attachments.resumable",
            "attachments.multimodal",
        ] {
            assert!(
                !features.contains(&unsupported),
                "capabilities 不能宣称未实现能力 {unsupported}"
            );
        }
        let event_types: Vec<&str> = value["event_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        for supported in [
            "run.queued",
            "message.user.created",
            "message.delta",
            "message.delta_gap",
            "message.finalized",
            "run.completed",
            "run.interrupted",
            "run.resync_required",
        ] {
            assert!(
                event_types.contains(&supported),
                "capabilities 必须声明事件 {supported}"
            );
        }
        assert_eq!(value["limits"]["text_chars"], 8000);
        assert_eq!(value["limits"]["events_page_max"], 500);
        assert_eq!(value["limits"]["message_history_page_max"], 200);
        assert_eq!(value["limits"]["attachments_per_message"], 4);
        assert_eq!(value["limits"]["attachment_max_bytes"], 10 * 1024 * 1024);
        assert_eq!(value["limits"]["sse_connections_per_device"], 4);
        assert_eq!(value["retention"]["events_days"], 90);
        assert_eq!(value["retention"]["runs_days"], 180);
    }

    #[test]
    fn client_capabilities_retention_follows_live_settings() {
        let caps = Capabilities::default().with_retention(30, 60);
        let value = serde_json::to_value(&caps).unwrap();
        assert_eq!(value["retention"]["events_days"], 30);
        assert_eq!(value["retention"]["runs_days"], 60);
    }

    #[test]
    fn client_json_parser_is_strict_about_unknown_fields() {
        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Strict {
            #[allow(dead_code)]
            a: i32,
        }
        assert!(parse_json::<Strict>(br#"{"a":1}"#).is_ok());
        let err = parse_json::<Strict>(br#"{"a":1,"b":2}"#).unwrap_err();
        assert!(matches!(err, ApiError::Coded { code, .. } if code == "invalid_json"));
        assert!(parse_json::<Strict>(b"").is_err());
    }
}
