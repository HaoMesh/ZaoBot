//! Cloud computers (ADR-069 P1/P2): per-user desktops with a process or
//! rootless Podman runtime.
//!
//! Every endpoint requires a browser session and is owner-scoped; ids belonging
//! to another user are always 404. Start/stop/restart return `{item}` even when
//! the host is not configured yet (status=`error` + safe `last_error`), so the
//! UI can show the operator hint instead of a generic failure. Audit details
//! never contain the worker token or the VNC password.

use crate::auth::{AuthUser, ClientIp};
use crate::computer_supervisor::SupervisorError;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, LOCATION};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message as UpstreamMessage;
use tokio_tungstenite::tungstenite::protocol::CloseFrame as UpstreamCloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode as UpstreamCloseCode;
use zaobot_core::db::ComputerRow;
use zaobot_core::model::Identity;

const MAX_NAME_CHARS: usize = 60;
const MAX_ALLOWED_HOSTS_CHARS: usize = 2000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerCreate {
    pub name: String,
    #[serde(default)]
    pub bot_id: Option<String>,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub allowed_hosts: Option<String>,
    #[serde(default)]
    pub memory_mb: Option<i64>,
    #[serde(default)]
    pub cpus: Option<f64>,
}

/// Distinguishes "field omitted" (`None`) from "explicit null" (`Some(None)`),
/// so PATCH can clear `bot_id` / limits without a second endpoint.
fn deserialize_optional_field<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ComputerUpdate {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub bot_id: Option<Option<String>>,
    #[serde(default)]
    pub allowed_hosts: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub memory_mb: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_optional_field")]
    pub cpus: Option<Option<f64>>,
}

fn invalid(message: &str) -> ApiError {
    ApiError::Coded {
        status: StatusCode::BAD_REQUEST,
        code: "invalid_computer",
        message: message.into(),
    }
}

fn computer_not_found() -> ApiError {
    ApiError::Coded {
        status: StatusCode::NOT_FOUND,
        code: "computer_not_found",
        message: "云电脑不存在或已被删除".into(),
    }
}

fn map_supervisor(error: SupervisorError) -> ApiError {
    match error {
        SupervisorError::NotFound => computer_not_found(),
        SupervisorError::Invalid(message) => invalid(&message),
        SupervisorError::Internal(message) => ApiError::Internal(message),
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

fn validate_runtime(raw: Option<&str>) -> ApiResult<String> {
    // ADR-069 P2: `process` and rootless `podman`; anything else is rejected
    // before the DB CHECK can produce a generic error.
    match raw.unwrap_or("process") {
        runtime @ ("process" | "podman") => Ok(runtime.to_string()),
        _ => Err(invalid("运行时只支持 process 或 podman")),
    }
}

/// Comma-separated hosts / wildcards, e.g. `example.com, *.example.org`.
/// Newlines and control characters are rejected before the value can reach the
/// systemd env file.
fn validate_allowed_hosts(raw: &str) -> ApiResult<String> {
    if raw.chars().count() > MAX_ALLOWED_HOSTS_CHARS {
        return Err(invalid("allowed_hosts 过长（最多 2000 个字符）"));
    }
    for ch in raw.chars() {
        let allowed =
            ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '*' | '_' | ':' | ',' | ' ');
        if !allowed {
            return Err(invalid(
                "allowed_hosts 只能包含域名、通配符、逗号与空格，不能包含换行或控制字符",
            ));
        }
    }
    Ok(raw.trim().to_string())
}

fn validate_memory(raw: i64) -> ApiResult<()> {
    if !(128..=8192).contains(&raw) {
        return Err(invalid("内存需在 128..8192 MB 之间"));
    }
    Ok(())
}

fn validate_cpus(raw: f64) -> ApiResult<()> {
    if !raw.is_finite() || !(0.1..=8.0).contains(&raw) {
        return Err(invalid("CPU 需在 0.1..8 核之间"));
    }
    Ok(())
}

fn bot_id_of(raw: Option<&str>) -> ApiResult<Option<String>> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let value = value.trim();
            if value.is_empty() {
                return Err(invalid("bot_id 不能为空"));
            }
            Ok(Some(value.to_string()))
        }
    }
}

fn item_view(row: &ComputerRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "bot_id": row.bot_id,
        "session_id": row.session_id,
        "runtime": row.runtime,
        "status": row.status,
        "display": row.display,
        "mcp_port": row.mcp_port,
        "vnc_port": row.vnc_port,
        "rfb_port": row.rfb_port,
        "connector_id": row.connector_id,
        "allowed_hosts": row.allowed_hosts,
        "memory_mb": row.memory_mb,
        "cpus": row.cpus,
        "last_started_at": row.last_started_at,
        "last_active_at": row.last_active_at,
        "last_error": row.last_error,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

/// Audit detail is limited to id / name / status; never the worker token, the
/// VNC password or connector credentials.
fn audit_computer(
    state: &AppState,
    who: &Identity,
    ip: &str,
    action: &str,
    row: &ComputerRow,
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
    let items: Vec<Value> = state
        .db
        .list_computers(who.user_id)?
        .iter()
        .map(item_view)
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ComputerCreate>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let name = validate_name(&req.name)?;
    let runtime = validate_runtime(req.runtime.as_deref())?;
    let allowed_hosts = validate_allowed_hosts(req.allowed_hosts.as_deref().unwrap_or(""))?;
    if let Some(memory) = req.memory_mb {
        validate_memory(memory)?;
    }
    if let Some(cpus) = req.cpus {
        validate_cpus(cpus)?;
    }
    let bot_id = bot_id_of(req.bot_id.as_deref())?;

    let item = state
        .computers
        .create(
            who.user_id,
            &name,
            bot_id.as_deref(),
            &runtime,
            &allowed_hosts,
            req.memory_mb,
            req.cpus,
        )
        .await
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_created", &item)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "item": item_view(&item) })),
    ))
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    // GET is the light status refresh: a running unit that died is persisted
    // as `error` here, before the UI reads it.
    let item = state
        .computers
        .status(who.user_id, &id)
        .await
        .map_err(map_supervisor)?;
    Ok(Json(json!({ "item": item_view(&item) })))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<ComputerUpdate>,
) -> ApiResult<Json<Value>> {
    let name = match req.name.as_deref() {
        Some(raw) => Some(validate_name(raw)?),
        None => None,
    };
    let bot_id = match req.bot_id.as_ref() {
        Some(value) => Some(bot_id_of(value.as_deref())?),
        None => None,
    };
    let allowed_hosts = match req.allowed_hosts.as_deref() {
        Some(raw) => Some(validate_allowed_hosts(raw)?),
        None => None,
    };
    if let Some(Some(memory)) = req.memory_mb {
        validate_memory(memory)?;
    }
    if let Some(Some(cpus)) = req.cpus {
        validate_cpus(cpus)?;
    }

    let bot_ref = bot_id.as_ref().map(|value| value.as_deref());
    let (item, restart_required) = state
        .computers
        .update(
            who.user_id,
            &id,
            name.as_deref(),
            bot_ref,
            allowed_hosts.as_deref(),
            req.memory_mb,
            req.cpus,
        )
        .await
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_updated", &item)?;
    Ok(Json(
        json!({ "item": item_view(&item), "restart_required": restart_required }),
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let item = state
        .db
        .get_computer(who.user_id, &id)?
        .ok_or_else(computer_not_found)?;
    state
        .computers
        .delete(who.user_id, &id)
        .await
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_deleted", &item)?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn start(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let item = state
        .computers
        .start(who.user_id, &id)
        .await
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_started", &item)?;
    Ok(Json(json!({ "item": item_view(&item) })))
}

pub async fn stop(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let item = state
        .computers
        .stop(who.user_id, &id)
        .await
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_stopped", &item)?;
    Ok(Json(json!({ "item": item_view(&item) })))
}

pub async fn restart(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let item = state
        .computers
        .restart(who.user_id, &id)
        .await
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_restarted", &item)?;
    Ok(Json(json!({ "item": item_view(&item) })))
}

// ---------- viewer proxy (ADR-069 §3) ----------

fn computer_not_running() -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code: "computer_not_running",
        message: "云电脑当前未运行，请先启动后再打开查看器".into(),
    }
}

fn viewer_upstream_error() -> ApiError {
    ApiError::Coded {
        status: StatusCode::BAD_GATEWAY,
        code: "viewer_upstream_error",
        message: "查看器服务暂时不可用，请确认云电脑运行正常后重试".into(),
    }
}

/// Computer ids are generated as `cmp_<hex>`; rejecting anything else here
/// also keeps the 302 `Location` and the upstream path free of odd bytes.
fn validate_computer_id(id: &str) -> ApiResult<()> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        return Err(computer_not_found());
    }
    Ok(())
}

/// Resolve the caller's own computer. Foreign / missing ids collapse to one
/// 404 so another account's computer is not revealed.
fn owned_computer(state: &AppState, who: &Identity, id: &str) -> ApiResult<ComputerRow> {
    validate_computer_id(id)?;
    state
        .db
        .get_computer(who.user_id, id)?
        .ok_or_else(computer_not_found)
}

/// Viewer entry and the WebSocket additionally require a running desktop;
/// opening the viewer of a stopped computer is a 409.
fn running_owned_computer(state: &AppState, who: &Identity, id: &str) -> ApiResult<ComputerRow> {
    let computer = owned_computer(state, who, id)?;
    if computer.status != "running" {
        return Err(computer_not_running());
    }
    Ok(computer)
}

fn vnc_port_of(computer: &ComputerRow) -> ApiResult<u16> {
    computer
        .vnc_port
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .ok_or_else(viewer_upstream_error)
}

/// Opening the viewer or establishing the WebSocket marks activity and writes
/// one `computer_viewer_opened` audit. Activity is recorded against the
/// computer owner; the audit row keeps the actual actor. The detail comes from
/// `audit_computer` and never contains the VNC password or the worker token.
fn record_viewer_opened(
    state: &AppState,
    who: &Identity,
    ip: &str,
    computer: &ComputerRow,
) -> ApiResult<()> {
    state
        .db
        .touch_computer_active(computer.owner_user_id, &computer.id)?;
    audit_computer(state, who, ip, "computer_viewer_opened", computer)
}

/// `GET /computers/{id}/viewer` — owner + running check, touch/audit, then a
/// 302 into the same-origin SPA. The SPA renders the native noVNC client
/// (`@novnc/novnc`) and reaches the worker only through the authenticated
/// WebSocket proxy below. The browser never learns the worker's VNC port and
/// the zaobot no longer serves third-party noVNC HTML/JS on its origin.
pub async fn viewer(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let computer = running_owned_computer(&state, &who, &id)?;
    record_viewer_opened(&state, &who, &ip, &computer)?;

    // `tab=computer` selects the cloud-computer tab; `view` tells the zaobot to
    // render the viewer overlay. The id is validated by `running_owned_computer`.
    let location = format!("/assistants/apps?tab=computer&view={}", computer.id);
    let mut response = StatusCode::FOUND.into_response();
    response.headers_mut().insert(
        LOCATION,
        HeaderValue::from_str(&location)
            .map_err(|_| ApiError::Internal("查看器地址生成失败".into()))?,
    );
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

type ViewerUpstream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Counts one open viewer WebSocket for the idle reaper. Created only after
/// the upgrade succeeded (so rejected handshakes never count) and dropped on
/// every exit path — normal close, upstream error, client error, task drop.
struct ViewerGuard {
    computers: std::sync::Arc<crate::computer_supervisor::ComputerSupervisor>,
    id: String,
}

impl ViewerGuard {
    fn new(
        computers: std::sync::Arc<crate::computer_supervisor::ComputerSupervisor>,
        id: String,
    ) -> Self {
        computers.viewer_connected(&id);
        Self { computers, id }
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.computers.viewer_disconnected(&self.id);
    }
}

/// `GET /computers/{id}/vnc/websockify` — authenticated WebSocket proxy to the
/// worker's loopback websockify. Registered in the "long" group so the 30s
/// HTTP timeout never cuts a session.
pub async fn vnc_websocket(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    let computer = running_owned_computer(&state, &who, &id)?;
    let port = vnc_port_of(&computer)?;
    record_viewer_opened(&state, &who, &ip, &computer)?;

    let computer_id = computer.id.clone();
    let supervisor = state.computers.clone();
    Ok(ws.on_upgrade(move |socket| async move {
        // Increment only after the upgrade and decrement via `Drop`, so an
        // abandoned/aborted proxy task cannot leak a viewer slot.
        let _viewer = ViewerGuard::new(supervisor, computer_id.clone());
        proxy_vnc_websocket(socket, port, &computer_id).await;
    }))
}

async fn proxy_vnc_websocket(mut client: WebSocket, port: u16, computer_id: &str) {
    let url = format!("ws://127.0.0.1:{port}/websockify");
    let connected = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(&url),
    )
    .await;
    let upstream: ViewerUpstream = match connected {
        Ok(Ok((upstream, _response))) => upstream,
        Ok(Err(error)) => {
            tracing::warn!(computer = %computer_id, error = %error, "noVNC WebSocket 上游连接失败");
            let _ = send_upstream_unavailable(&mut client).await;
            return;
        }
        Err(_) => {
            tracing::warn!(computer = %computer_id, "noVNC WebSocket 上游连接超时");
            let _ = send_upstream_unavailable(&mut client).await;
            return;
        }
    };
    forward_viewer_websocket(client, upstream).await;
}

async fn send_upstream_unavailable(client: &mut WebSocket) -> Result<(), axum::Error> {
    client
        .send(Message::Close(Some(CloseFrame {
            code: 1011,
            reason: "viewer upstream unavailable".into(),
        })))
        .await
}

/// Bidirectional forwarding. Text/Binary/Ping/Pong/Close are translated
/// explicitly (axum and tungstenite use different message types); a close or
/// error on either side ends the session and closes the other side.
async fn forward_viewer_websocket(client: WebSocket, upstream: ViewerUpstream) {
    let (mut client_sink, mut client_stream) = client.split();
    let (mut upstream_sink, mut upstream_stream) = upstream.split();

    let client_to_upstream = async {
        while let Some(Ok(message)) = client_stream.next().await {
            let closing = matches!(message, Message::Close(_));
            if let Some(message) = client_message_to_upstream(message)
                && upstream_sink.send(message).await.is_err()
            {
                break;
            }
            if closing {
                break;
            }
        }
    };
    let upstream_to_client = async {
        while let Some(Ok(message)) = upstream_stream.next().await {
            let closing = matches!(message, UpstreamMessage::Close(_));
            if let Some(message) = upstream_message_to_client(message)
                && client_sink.send(message).await.is_err()
            {
                break;
            }
            if closing {
                break;
            }
        }
    };

    tokio::select! {
        _ = client_to_upstream => {}
        _ = upstream_to_client => {}
    }

    let _ = upstream_sink.close().await;
    let _ = client_sink.close().await;
}

fn client_message_to_upstream(message: Message) -> Option<UpstreamMessage> {
    Some(match message {
        Message::Text(text) => UpstreamMessage::Text(text.as_str().to_string().into()),
        Message::Binary(bytes) => UpstreamMessage::Binary(bytes.to_vec().into()),
        Message::Ping(bytes) => UpstreamMessage::Ping(bytes.to_vec().into()),
        Message::Pong(bytes) => UpstreamMessage::Pong(bytes.to_vec().into()),
        Message::Close(frame) => UpstreamMessage::Close(frame.map(|frame| UpstreamCloseFrame {
            code: UpstreamCloseCode::from(frame.code),
            reason: frame.reason.as_str().to_string().into(),
        })),
    })
}

fn upstream_message_to_client(message: UpstreamMessage) -> Option<Message> {
    Some(match message {
        UpstreamMessage::Text(text) => Message::Text(text.as_str().to_string().into()),
        UpstreamMessage::Binary(bytes) => Message::Binary(bytes.to_vec().into()),
        UpstreamMessage::Ping(bytes) => Message::Ping(bytes.to_vec().into()),
        UpstreamMessage::Pong(bytes) => Message::Pong(bytes.to_vec().into()),
        UpstreamMessage::Close(frame) => Message::Close(frame.map(|frame| CloseFrame {
            code: u16::from(frame.code),
            reason: frame.reason.as_str().to_string().into(),
        })),
        // Raw frames are not produced by the read path and have no proxy
        // meaning; drop them instead of re-encoding.
        UpstreamMessage::Frame(_) => return None,
    })
}

/// `GET /computers/{id}/viewer-password` — owner only. The VNC password is
/// handed to the owner so the native viewer can authenticate; this is a
/// documented residual risk (the password itself grants no access without the
/// zaobot-proxied WebSocket). Every read is audited without the secret.
pub async fn viewer_password(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let item = owned_computer(&state, &who, &id)?;
    let password = state
        .computers
        .viewer_password(item.owner_user_id, &item.id)
        .map_err(map_supervisor)?;
    audit_computer(&state, &who, &ip, "computer_viewer_password", &item)?;
    Ok(Json(json!({ "password": password })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_supervisor::RuntimeError;
    use crate::computer_supervisor::testing::FakeRuntime;
    use crate::routes_connectors;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use zaobot_core::model::Identity;

    fn state_with_fake(tag: &str) -> (AppState, Arc<FakeRuntime>) {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let fake = Arc::new(FakeRuntime::new());
        let state = AppState::for_test(cfg, db).with_computer_runtime(fake.clone());
        (state, fake)
    }

    fn identity(user_id: i64, username: &str) -> Identity {
        Identity {
            user_id,
            username: username.into(),
            must_change_password: false,
        }
    }

    fn create_body(name: &str) -> ComputerCreate {
        ComputerCreate {
            name: name.into(),
            bot_id: None,
            runtime: Some("process".into()),
            allowed_hosts: Some("example.com".into()),
            memory_mb: None,
            cpus: None,
        }
    }

    fn empty_update() -> ComputerUpdate {
        ComputerUpdate {
            name: None,
            bot_id: None,
            allowed_hosts: None,
            memory_mb: None,
            cpus: None,
        }
    }

    async fn create_ok(st: &AppState, who: &Identity, name: &str) -> Value {
        let (status, Json(value)) = create(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Json(create_body(name)),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        value["item"].clone()
    }

    async fn code_of(error: ApiError) -> (&'static str, String) {
        match error {
            ApiError::Coded { code, message, .. } => (code, message),
            other => panic!("expected coded error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn computer_create_accepts_podman_and_defaults_to_process() {
        let (st, _fake) = state_with_fake("computers-runtime-choice");
        let user = st.db.create_user("a", "h", false).unwrap();
        let who = identity(user, "a");

        let (status, Json(value)) = create(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Json(ComputerCreate {
                runtime: Some("podman".into()),
                ..create_body("容器桌面")
            }),
        )
        .await
        .unwrap();
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(value["item"]["runtime"], "podman");
        assert_eq!(value["item"]["status"], "stopped");

        // Omitting `runtime` keeps the P1 default.
        let item = create_ok(&st, &who, "进程桌面").await;
        assert_eq!(item["runtime"], "process");
    }

    #[test]
    fn patch_body_distinguishes_missing_from_explicit_null() {
        let missing: ComputerUpdate = serde_json::from_str("{}").unwrap();
        assert!(missing.bot_id.is_none());
        assert!(missing.memory_mb.is_none());

        let explicit: ComputerUpdate =
            serde_json::from_str(r#"{"bot_id":null,"memory_mb":null,"cpus":null}"#).unwrap();
        assert_eq!(explicit.bot_id, Some(None));
        assert_eq!(explicit.memory_mb, Some(None));
        assert_eq!(explicit.cpus, Some(None));

        let set: ComputerUpdate =
            serde_json::from_str(r#"{"bot_id":"bot_x","memory_mb":2048,"cpus":2.5}"#).unwrap();
        assert_eq!(set.bot_id, Some(Some("bot_x".into())));
        assert_eq!(set.memory_mb, Some(Some(2048)));
        assert_eq!(set.cpus, Some(Some(2.5)));
    }

    #[tokio::test]
    async fn computer_crud_lifecycle_cross_user_and_audit() {
        let (st, fake) = state_with_fake("computers-crud");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who1 = identity(u1, "a");
        let who2 = identity(u2, "b");

        let item = create_ok(&st, &who1, "工作台").await;
        let id = item["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("cmp_"));
        assert_eq!(item["name"], "工作台");
        assert_eq!(item["runtime"], "process");
        assert_eq!(item["status"], "stopped");
        assert_eq!(item["display"], ":120");
        assert_eq!(item["mcp_port"], 8800);
        assert_eq!(item["vnc_port"], 6080);
        assert_eq!(item["rfb_port"], 5900);
        assert_eq!(item["memory_mb"], 1024);
        assert_eq!(item["cpus"], 1.0);
        assert_eq!(item["allowed_hosts"], "example.com");
        let connector_id = item["connector_id"].as_str().unwrap().to_string();
        assert!(connector_id.starts_with("mcp_"));
        assert!(
            !serde_json::to_string(&item).unwrap().contains("password"),
            "列表/详情不能出现密码"
        );

        let Json(listed) = list(State(st.clone()), AuthUser(who1.clone()))
            .await
            .unwrap();
        assert_eq!(listed["items"].as_array().unwrap().len(), 1);
        let Json(other_list) = list(State(st.clone()), AuthUser(who2.clone()))
            .await
            .unwrap();
        assert!(other_list["items"].as_array().unwrap().is_empty());

        let Json(detail_value) =
            detail(State(st.clone()), AuthUser(who1.clone()), Path(id.clone()))
                .await
                .unwrap();
        assert_eq!(detail_value["item"]["id"], id);

        // PATCH rename does not require a restart on a stopped computer.
        let Json(patched) = update(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ComputerUpdate {
                name: Some("改名".into()),
                ..empty_update()
            }),
        )
        .await
        .unwrap();
        assert_eq!(patched["item"]["name"], "改名");
        assert_eq!(patched["restart_required"], false);

        let Json(started) = start(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(started["item"]["status"], "running");
        assert_eq!(fake.starts(), vec![id.clone()]);

        // Whitelist change on a running computer reports restart_required.
        let Json(patched) = update(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
            Json(ComputerUpdate {
                allowed_hosts: Some("new.example, *.new.example".into()),
                ..empty_update()
            }),
        )
        .await
        .unwrap();
        assert_eq!(patched["restart_required"], true);
        assert_eq!(
            patched["item"]["allowed_hosts"],
            "new.example, *.new.example"
        );

        let Json(stopped) = stop(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(stopped["item"]["status"], "stopped");
        let Json(restarted) = restart(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(restarted["item"]["status"], "running");
        assert_eq!(fake.starts().len(), 2);
        assert_eq!(
            fake.stops().len(),
            1,
            "app 端 stop 后再 restart 不会重复调用 stop"
        );

        // Cross-user ids are 404 on every endpoint.
        for result in [
            detail(State(st.clone()), AuthUser(who2.clone()), Path(id.clone()))
                .await
                .map(|_| ()),
            update(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
                Json(ComputerUpdate {
                    name: Some("hijack".into()),
                    ..empty_update()
                }),
            )
            .await
            .map(|_| ()),
            start(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
            )
            .await
            .map(|_| ()),
            stop(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
            )
            .await
            .map(|_| ()),
            restart(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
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
            viewer_password(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
            )
            .await
            .map(|_| ()),
            viewer(
                State(st.clone()),
                AuthUser(who2.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
            )
            .await
            .map(|_| ()),
        ] {
            let (code, _) = code_of(result.unwrap_err()).await;
            assert_eq!(code, "computer_not_found", "跨用户一律 404");
        }

        let password = st.computers.viewer_password(u1, &id).unwrap();
        let Json(password_value) = viewer_password(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(password_value["password"], password);

        let Json(deleted) = delete(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(deleted["ok"], true);
        let Json(listed) = list(State(st.clone()), AuthUser(who1.clone()))
            .await
            .unwrap();
        assert!(listed["items"].as_array().unwrap().is_empty());
        assert!(
            st.db
                .get_mcp_connector(u1, &connector_id)
                .unwrap()
                .is_none()
        );
        assert!(fake.stops().iter().any(|stopped| stopped == &id));

        let audits = st.db.recent_audit(50).unwrap();
        for action in [
            "computer_created",
            "computer_updated",
            "computer_started",
            "computer_stopped",
            "computer_restarted",
            "computer_viewer_password",
            "computer_deleted",
        ] {
            assert!(
                audits.iter().any(|row| row.action == action),
                "缺少审计 {action}"
            );
        }
        for row in &audits {
            let detail = row.detail.as_deref().unwrap_or("");
            assert!(!detail.contains(&password), "审计不能包含 VNC 密码");
            assert!(!detail.contains("BROWSER_TOKEN"));
        }
    }

    #[tokio::test]
    async fn computer_validation_errors() {
        let (st, _fake) = state_with_fake("computers-validation");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who = identity(u1, "a");
        let other_bot = st.db.ensure_default_bot(u2).unwrap();

        let long_name = "x".repeat(61);
        for (body, needle) in [
            (create_body(""), "名称"),
            (create_body(&long_name), "名称"),
            (create_body("line\nbreak"), "名称"),
            (
                ComputerCreate {
                    runtime: Some("docker".into()),
                    ..create_body("runtime")
                },
                "process 或 podman",
            ),
            (
                ComputerCreate {
                    allowed_hosts: Some("example.com\nX".into()),
                    ..create_body("hosts")
                },
                "allowed_hosts",
            ),
            (
                ComputerCreate {
                    allowed_hosts: Some("<script>".into()),
                    ..create_body("hosts2")
                },
                "allowed_hosts",
            ),
            (
                ComputerCreate {
                    memory_mb: Some(127),
                    ..create_body("memory")
                },
                "内存",
            ),
            (
                ComputerCreate {
                    memory_mb: Some(8193),
                    ..create_body("memory2")
                },
                "内存",
            ),
            (
                ComputerCreate {
                    cpus: Some(0.05),
                    ..create_body("cpus")
                },
                "CPU",
            ),
            (
                ComputerCreate {
                    cpus: Some(9.0),
                    ..create_body("cpus2")
                },
                "CPU",
            ),
            (
                ComputerCreate {
                    bot_id: Some(other_bot.id.clone()),
                    ..create_body("bot")
                },
                "Bot",
            ),
            (
                ComputerCreate {
                    bot_id: Some("  ".into()),
                    ..create_body("bot2")
                },
                "bot_id",
            ),
        ] {
            let error = create(
                State(st.clone()),
                AuthUser(who.clone()),
                ClientIp("127.0.0.1".into()),
                Json(body),
            )
            .await
            .unwrap_err();
            let (code, message) = code_of(error).await;
            assert_eq!(code, "invalid_computer");
            assert!(message.contains(needle), "错误应说明 {needle}: {message}");
        }

        let item = create_ok(&st, &who, "ok").await;
        let id = item["id"].as_str().unwrap().to_string();
        for update_body in [
            ComputerUpdate {
                memory_mb: Some(Some(9000)),
                ..empty_update()
            },
            ComputerUpdate {
                cpus: Some(Some(0.0)),
                ..empty_update()
            },
            ComputerUpdate {
                bot_id: Some(Some(String::new())),
                ..empty_update()
            },
            ComputerUpdate {
                allowed_hosts: Some("bad host!".into()),
                ..empty_update()
            },
        ] {
            let error = update(
                State(st.clone()),
                AuthUser(who.clone()),
                ClientIp("127.0.0.1".into()),
                Path(id.clone()),
                Json(update_body),
            )
            .await
            .unwrap_err();
            let (code, _) = code_of(error).await;
            assert_eq!(code, "invalid_computer");
        }
    }

    #[tokio::test]
    async fn computer_runtime_unavailable_returns_item_error() {
        let (st, fake) = state_with_fake("computers-unavailable");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let who = identity(u1, "a");
        fake.set_fail_start(Some(RuntimeError::Unavailable(
            "云电脑运行用户 `zao-computer` 不存在。请创建专用低权限用户后重试".into(),
        )));
        let item = create_ok(&st, &who, "桌面").await;
        let id = item["id"].as_str().unwrap().to_string();
        let Json(started) = start(
            State(st.clone()),
            AuthUser(who.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(started["item"]["status"], "error");
        assert!(
            started["item"]["last_error"]
                .as_str()
                .unwrap_or("")
                .contains("zao-computer"),
            "last_error 必须包含 hint"
        );
        assert_eq!(fake.stops(), vec![id.clone()], "启动失败必须清理单元");

        let connector_id = item["connector_id"].as_str().unwrap();
        let connector = st.db.get_mcp_connector(u1, connector_id).unwrap().unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");
    }

    #[tokio::test]
    async fn computer_connector_hidden_from_list_but_usable_by_id() {
        let (st, _fake) = state_with_fake("computers-connector");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who1 = identity(u1, "a");
        let who2 = identity(u2, "b");
        let bot = st.db.ensure_default_bot(u1).unwrap();
        let item = create_ok(&st, &who1, "桌面").await;
        let connector_id = item["connector_id"].as_str().unwrap().to_string();

        // The connector page lists manual connectors only.
        let Json(listed) = routes_connectors::list(State(st.clone()), AuthUser(who1.clone()))
            .await
            .unwrap();
        assert!(
            listed["items"].as_array().unwrap().is_empty(),
            "computer 连接器不能出现在连接器列表"
        );

        // Detail / tools / grants keep working by id.
        let Json(detail_value) = routes_connectors::detail(
            State(st.clone()),
            AuthUser(who1.clone()),
            Path(connector_id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(detail_value["item"]["id"], connector_id);
        assert_eq!(detail_value["item"]["auth_mode"], "bearer");
        assert!(
            detail_value["item"]["endpoint"]
                .as_str()
                .unwrap()
                .starts_with("http://127.0.0.1:")
        );
        assert!(
            !serde_json::to_string(&detail_value)
                .unwrap()
                .contains("token"),
            "详情不能返回凭据"
        );

        st.db
            .replace_mcp_connector_tools(
                u1,
                &connector_id,
                &[(
                    "browser_open".into(),
                    "open".into(),
                    "{}".into(),
                    Some(true),
                )],
            )
            .unwrap();
        let Json(detail_value) = routes_connectors::detail(
            State(st.clone()),
            AuthUser(who1.clone()),
            Path(connector_id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(detail_value["item"]["tools"].as_array().unwrap().len(), 1);
        let Json(allowed) = routes_connectors::set_tool_allowed(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path((connector_id.clone(), "browser_open".into())),
            Json(routes_connectors::ToolAllowWrite { allowed: true }),
        )
        .await
        .unwrap();
        assert_eq!(allowed["item"]["allowed_count"], 1);

        let Json(grants) = routes_connectors::list_grants(
            State(st.clone()),
            AuthUser(who1.clone()),
            Path(connector_id.clone()),
        )
        .await
        .unwrap();
        assert!(
            grants["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|grant| grant["bot_id"] == bot.id),
            "grants 必须能按 id 读取"
        );
        let Json(granted) = routes_connectors::set_grant(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path((connector_id.clone(), bot.id.clone())),
            Json(routes_connectors::GrantWrite { enabled: true }),
        )
        .await
        .unwrap();
        assert_eq!(granted["ok"], true);

        // `/test` resolves the connector by id and fails safely (no worker is
        // listening under FakeRuntime); it must not 404.
        let Json(tested) = routes_connectors::test_connection(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(connector_id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(tested["item"]["status"], "error");
        assert!(tested["item"]["last_error"].is_string());

        // Cross-user access is still connector_not_found.
        let error =
            routes_connectors::detail(State(st.clone()), AuthUser(who2), Path(connector_id))
                .await
                .unwrap_err();
        let (code, _) = code_of(error).await;
        assert_eq!(code, "connector_not_found");
    }

    #[tokio::test]
    async fn computer_viewer_routes_and_password_audit() {
        let (st, _fake) = state_with_fake("computers-viewer");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who1 = identity(u1, "a");
        let who2 = identity(u2, "b");
        let item = create_ok(&st, &who1, "桌面").await;
        let id = item["id"].as_str().unwrap().to_string();

        let Json(password) = viewer_password(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        let secret = password["password"].as_str().unwrap().to_string();
        assert_eq!(secret.len(), 8);

        let error = viewer_password(
            State(st.clone()),
            AuthUser(who2),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap_err();
        let (code, _) = code_of(error).await;
        assert_eq!(code, "computer_not_found");

        // A stopped computer has no viewer: 409 with the stable code.
        let error = viewer(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap_err();
        let (code, _) = code_of(error).await;
        assert_eq!(code, "computer_not_running");

        // Running: 302 into the same-origin SPA route with the viewer overlay.
        st.db
            .set_computer_status(u1, &id, "running", None, None, None)
            .unwrap();
        let response = viewer(
            State(st.clone()),
            AuthUser(who1.clone()),
            ClientIp("127.0.0.1".into()),
            Path(id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("/assistants/apps?tab=computer&view={id}")
        );
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-store"
        );

        let audits = st.db.recent_audit(20).unwrap();
        let row = audits
            .iter()
            .find(|row| row.action == "computer_viewer_password")
            .expect("必须写 viewer password 审计");
        assert!(!row.detail.as_deref().unwrap_or("").contains(&secret));
        assert!(
            audits
                .iter()
                .filter(|row| row.action == "computer_viewer_password")
                .all(|row| !row.detail.as_deref().unwrap_or("").contains(&secret))
        );

        // Opening the viewer touches activity and writes one audit without
        // the VNC password.
        let row = st.db.get_computer(u1, &id).unwrap().unwrap();
        assert!(
            row.last_active_at.is_some(),
            "打开查看器必须刷新 last_active_at"
        );
        let opened = audits
            .iter()
            .find(|row| row.action == "computer_viewer_opened")
            .expect("必须写 computer_viewer_opened 审计");
        let detail = opened.detail.as_deref().unwrap_or("");
        assert!(detail.contains(&id), "{detail}");
        assert!(!detail.contains(&secret), "审计不能包含 VNC 密码");
    }

    // ---------- viewer proxy: WebSocket ----------

    /// Point the row at a local websockify stand-in. The supervisor owns port
    /// allocation; `id` is generated (`cmp_` + hex) by create_ok.
    fn mark_running(st: &AppState, owner: i64, id: &str, vnc_port: u16) {
        st.db
            .set_computer_status(owner, id, "running", None, None, None)
            .unwrap();
        let conn = st.db.conn().unwrap();
        conn.execute_batch(&format!(
            "UPDATE computers SET vnc_port = {vnc_port} WHERE id = '{id}'"
        ))
        .unwrap();
    }

    type ClientWs = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    type WsMessage = tokio_tungstenite::tungstenite::Message;

    async fn serve(app: axum::Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        addr
    }

    async fn connect_zaobot_ws(
        addr: SocketAddr,
        computer_id: &str,
        token: Option<&str>,
    ) -> Result<ClientWs, tokio_tungstenite::tungstenite::Error> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let url = format!("ws://{addr}/api/computers/{computer_id}/vnc/websockify");
        let mut request = url.into_client_request().unwrap();
        if let Some(token) = token {
            request
                .headers_mut()
                .insert("cookie", format!("zaobot_sid={token}").parse().unwrap());
        }
        tokio_tungstenite::connect_async(request)
            .await
            .map(|(socket, _)| socket)
    }

    async fn next_ws_message(socket: &mut ClientWs) -> WsMessage {
        for _ in 0..100 {
            let message = tokio::time::timeout(Duration::from_secs(10), socket.next())
                .await
                .expect("等待 WebSocket 帧超时")
                .expect("连接提前结束")
                .expect("读取 WebSocket 失败");
            match message {
                WsMessage::Ping(_) | WsMessage::Pong(_) => continue,
                other => return other,
            }
        }
        panic!("只收到 ping/pong");
    }

    /// Local websockify stand-in: echoes text/binary and closes when it sees
    /// the marker `close-upstream`. Accepts any number of connections so one
    /// test can exercise several viewer sessions against the same port.
    async fn start_echo_ws() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(message)) = socket.next().await {
                        match message {
                            WsMessage::Text(text) if text.as_str() == "close-upstream" => {
                                let _ = socket.close(None).await;
                                break;
                            }
                            WsMessage::Text(text) => {
                                if socket.send(WsMessage::Text(text)).await.is_err() {
                                    break;
                                }
                            }
                            WsMessage::Binary(bytes) => {
                                if socket.send(WsMessage::Binary(bytes)).await.is_err() {
                                    break;
                                }
                            }
                            WsMessage::Ping(bytes) => {
                                let _ = socket.send(WsMessage::Pong(bytes)).await;
                            }
                            WsMessage::Pong(_) => {}
                            WsMessage::Close(_) => {
                                let _ = socket.close(None).await;
                                break;
                            }
                            WsMessage::Frame(_) => {}
                        }
                    }
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn viewer_requires_session_cookie_through_the_router() {
        use tower::ServiceExt;

        let (st, _fake) = state_with_fake("viewer-auth");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let who = identity(u1, "a");
        let item = create_ok(&st, &who, "桌面").await;
        let id = item["id"].as_str().unwrap().to_string();
        st.db
            .set_computer_status(u1, &id, "running", None, None, None)
            .unwrap();
        let token = format!("viewer-auth-token-{}", std::process::id());
        st.db
            .create_session(
                u1,
                &zaobot_core::auth::hash_token(&token),
                3600,
                Some("127.0.0.1"),
                None,
            )
            .unwrap();
        let app = crate::build_router(st.clone());

        let resp = app
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!("/api/computers/{id}/viewer"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "无 session 必须 401"
        );

        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri(format!("/api/computers/{id}/viewer"))
                    .header("cookie", format!("zaobot_sid={token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("/assistants/apps?tab=computer&view={id}")
        );
    }

    #[tokio::test]
    async fn viewer_websocket_proxies_frames_and_owner_scope() {
        let (st, _fake) = state_with_fake("viewer-ws");
        let u1 = st.db.create_user("a", "h", false).unwrap();
        let u2 = st.db.create_user("b", "h", false).unwrap();
        let who = identity(u1, "a");
        let item = create_ok(&st, &who, "桌面").await;
        let id = item["id"].as_str().unwrap().to_string();
        let token = format!("viewer-ws-token-{}", std::process::id());
        st.db
            .create_session(
                u1,
                &zaobot_core::auth::hash_token(&token),
                3600,
                Some("127.0.0.1"),
                None,
            )
            .unwrap();
        let other_token = format!("viewer-ws-other-{}", std::process::id());
        st.db
            .create_session(
                u2,
                &zaobot_core::auth::hash_token(&other_token),
                3600,
                Some("127.0.0.1"),
                None,
            )
            .unwrap();

        let upstream_port = start_echo_ws().await;
        mark_running(&st, u1, &id, upstream_port);

        let app = crate::build_router(st.clone());
        let addr = serve(app).await;

        // No session → 401 before upgrade.
        match connect_zaobot_ws(addr, &id, None).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status().as_u16(), 401);
            }
            other => panic!("期望 401，实际 {other:?}"),
        }
        // Another user's session → 404 (existence is not revealed).
        match connect_zaobot_ws(addr, &id, Some(&other_token)).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status().as_u16(), 404);
            }
            other => panic!("期望 404，实际 {other:?}"),
        }

        let mut socket = connect_zaobot_ws(addr, &id, Some(&token))
            .await
            .expect("owner 握手应成功");
        socket.send(WsMessage::Text("hello".into())).await.unwrap();
        match next_ws_message(&mut socket).await {
            WsMessage::Text(text) => assert_eq!(text.as_str(), "hello"),
            other => panic!("期望文本回显，实际 {other:?}"),
        }
        socket
            .send(WsMessage::Binary(vec![1, 2, 3].into()))
            .await
            .unwrap();
        match next_ws_message(&mut socket).await {
            WsMessage::Binary(bytes) => assert_eq!(&bytes[..], &[1, 2, 3]),
            other => panic!("期望二进制回显，实际 {other:?}"),
        }
        // The open WebSocket counts as one viewer for the idle reaper.
        assert_eq!(st.computers.viewer_count(&id), 1, "查看器连接期间必须计数");

        // Upstream closes → the client side is closed.
        socket
            .send(WsMessage::Text("close-upstream".into()))
            .await
            .unwrap();
        match next_ws_message(&mut socket).await {
            WsMessage::Close(_) => {}
            other => panic!("上游关闭后应收到 Close，实际 {other:?}"),
        }
        drop(socket);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while st.computers.viewer_count(&id) != 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            st.computers.viewer_count(&id),
            0,
            "连接结束后必须释放查看器计数"
        );

        // Touch + audit happened when the WebSocket was established.
        let row = st.db.get_computer(u1, &id).unwrap().unwrap();
        assert!(row.last_active_at.is_some());
        let audits = st.db.recent_audit(20).unwrap();
        let opened = audits
            .iter()
            .find(|row| row.action == "computer_viewer_opened")
            .expect("WS 建立时必须写 computer_viewer_opened");
        assert!(opened.detail.as_deref().unwrap_or("").contains(&id));

        // WebSocket upstream down: handshake succeeds, then 1011 close.
        mark_running(&st, u1, &id, 1);
        let mut socket = connect_zaobot_ws(addr, &id, Some(&token))
            .await
            .expect("面板鉴权已通过，升级应成功");
        match next_ws_message(&mut socket).await {
            WsMessage::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1011),
            other => panic!("上游不可用时应以 1011 关闭，实际 {other:?}"),
        }
    }

    async fn router_call(
        app: &axum::Router,
        method: &str,
        uri: &str,
        token: &str,
    ) -> axum::response::Response {
        use tower::ServiceExt;
        app.clone()
            .oneshot(
                axum::http::Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("cookie", format!("zaobot_sid={token}"))
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    /// 退役的多账号与共享租约接口必须完全消失：认证后的请求也落在 404。
    #[tokio::test]
    async fn retired_account_and_lease_routes_are_404() {
        let (st, _fake) = state_with_fake("computers-retired-routes");
        let u1 = st.db.create_user("owner", "h", false).unwrap();
        let who = identity(u1, "owner");
        let item = create_ok(&st, &who, "桌面").await;
        let id = item["id"].as_str().unwrap().to_string();
        let token = format!("retired-routes-{}", std::process::id());
        st.db
            .create_session(
                u1,
                &zaobot_core::auth::hash_token(&token),
                3600,
                Some("127.0.0.1"),
                None,
            )
            .unwrap();
        let app = crate::build_router(st.clone());

        for (method, uri) in [
            ("GET", "/api/accounts".to_string()),
            ("POST", "/api/accounts".to_string()),
            ("GET", format!("/api/computers/{id}/leases")),
            ("POST", format!("/api/computers/{id}/leases")),
            ("DELETE", format!("/api/computers/{id}/leases/lse_deadbeef")),
            ("GET", format!("/api/computers/{id}/viewer-access")),
        ] {
            let resp = router_call(&app, method, &uri, &token).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        }
    }

    /// 查看器与 VNC 密码只服务电脑 owner；跨用户一律 404。
    #[tokio::test]
    async fn viewer_and_password_are_owner_only_through_router() {
        let (st, _fake) = state_with_fake("viewer-owner-only");
        let u1 = st.db.create_user("owner", "h", false).unwrap();
        let u2 = st.db.create_user("other", "h", false).unwrap();
        let who1 = identity(u1, "owner");
        let item = create_ok(&st, &who1, "桌面").await;
        let id = item["id"].as_str().unwrap().to_string();
        st.db
            .set_computer_status(u1, &id, "running", None, None, None)
            .unwrap();

        let owner_token = format!("viewer-owner-{}", std::process::id());
        let other_token = format!("viewer-other-{}", std::process::id());
        for (user_id, token) in [(u1, &owner_token), (u2, &other_token)] {
            st.db
                .create_session(
                    user_id,
                    &zaobot_core::auth::hash_token(token),
                    3600,
                    Some("127.0.0.1"),
                    None,
                )
                .unwrap();
        }
        let app = crate::build_router(st.clone());

        let viewer_path = format!("/api/computers/{id}/viewer");
        let resp = router_call(&app, "GET", &viewer_path, &owner_token).await;
        assert_eq!(resp.status(), StatusCode::FOUND, "owner 打开查看器必须 302");
        assert_eq!(
            resp.headers()
                .get(axum::http::header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
            format!("/assistants/apps?tab=computer&view={id}")
        );
        let resp = router_call(&app, "GET", &viewer_path, &other_token).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "跨用户打开查看器必须 404"
        );

        let password_path = format!("/api/computers/{id}/viewer-password");
        let resp = router_call(&app, "GET", &password_path, &owner_token).await;
        assert_eq!(resp.status(), StatusCode::OK, "owner 读取 VNC 密码必须 200");
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["password"].as_str().unwrap().len(), 8);
        let resp = router_call(&app, "GET", &password_path, &other_token).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "跨用户读取 VNC 密码必须 404"
        );
    }
}
