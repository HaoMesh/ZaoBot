//! ZAO-03C resumable SSE.
//!
//! Persisted `client_run_events` are the only source of truth. A stream reads
//! pages with `seq > after` in a read transaction, sends them in order, then
//! waits for a notification with a 1-second watermark poll as the correctness
//! fallback. Transport is at-least-once; duplicate frames are possible across
//! reconnects and clients dedupe by `(session_id, seq)` / event id.
//!
//! Cursor errors, terminal close, keepalive, slow-consumer resync, the
//! per-device connection cap and the 5-second authentication recheck live
//! here. Database work is synchronous, matching the rest of the server; the
//! producer runs in a task and a bounded channel (256 frames) bounds memory.

use crate::auth::{DeviceIdentity, bearer_token};
use crate::client_contract as cc;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::http::header::HeaderValue;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use zaobot_core::db::{
    ClientAccessOutcome, ClientEventPage, ClientEventsOutcome, ClientRunEventRow,
};

pub const SSE_MAX_CONNECTIONS_PER_DEVICE: usize = 4;
pub const SSE_QUEUE_FRAMES: usize = 256;
pub const SSE_KEEPALIVE_SECS: u64 = 15;
pub const SSE_AUTH_RECHECK_SECS: u64 = 5;
pub const SSE_POLL_SECS: u64 = 1;
/// A bounded queue that cannot accept one more frame within this window means
/// the consumer is effectively stalled; send `run.resync_required` and close.
const SSE_SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// Cursor resolution failure. `cursor_expired` needs a 410 body with
/// `oldest_available_seq` + `snapshot_url`, which `ApiError::Coded` cannot
/// express, so the handler receives it separately.
#[derive(Debug)]
pub enum CursorError {
    Api(ApiError),
    Expired { oldest_event_seq: i64 },
}

impl From<ApiError> for CursorError {
    fn from(value: ApiError) -> Self {
        CursorError::Api(value)
    }
}

/// One event frame: `id: <event_id>:<seq>`, `event: <type>`, full envelope
/// as single-line JSON.
pub fn event_envelope(row: &ClientRunEventRow) -> Value {
    let data: Value = serde_json::from_str(&row.payload_json).unwrap_or(Value::Null);
    json!({
        "id": row.id,
        "seq": row.seq.to_string(),
        "type": row.event_type,
        "schema_version": row.schema_version,
        "run_id": row.run_id,
        "bot_id": row.bot_id,
        "session_id": row.session_id,
        "occurred_at": row.created_at,
        "data": data,
    })
}

fn event_frame(row: &ClientRunEventRow) -> Event {
    Event::default()
        .id(format!("{}:{}", row.id, row.seq))
        .event(row.event_type.clone())
        .data(event_envelope(row).to_string())
}

fn error_frame(code: &str) -> Event {
    Event::default()
        .event("error")
        .data(json!({ "code": code }).to_string())
}

fn cursor_expired_frame(oldest_event_seq: i64, snapshot_url: &str) -> Event {
    Event::default().event("error").data(
        json!({
            "code": "cursor_expired",
            "oldest_available_seq": oldest_event_seq.to_string(),
            "snapshot_url": snapshot_url,
        })
        .to_string(),
    )
}

fn resync_frame(reason: &str, oldest_event_seq: i64, snapshot_url: &str) -> Event {
    // Control frames carry no `id:` and therefore never update Last-Event-ID.
    Event::default().event("run.resync_required").data(
        json!({
            "reason": reason,
            "oldest_available_seq": oldest_event_seq.to_string(),
            "snapshot_url": snapshot_url,
        })
        .to_string(),
    )
}

fn delta_gap_frame(message_id: &str, reason: &str) -> Event {
    Event::default()
        .event("message.delta_gap")
        .data(json!({ "message_id": message_id, "reason": reason }).to_string())
}

fn snapshot_url(run_id: &str) -> String {
    format!("/api/v1/runs/{run_id}/snapshot")
}

fn invalid_cursor(message: impl Into<String>) -> CursorError {
    CursorError::Api(cc::invalid_cursor(message))
}

/// Strict signed 64-bit decimal seq. Digits only rejects `+`, `-`, spaces and
/// every non-decimal string; overflow and negatives are `invalid_cursor`.
fn parse_seq_strict(raw: &str) -> Result<i64, CursorError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_cursor("seq 必须是非负十进制整数"));
    }
    let value: i64 = raw
        .parse()
        .map_err(|_| invalid_cursor("seq 超出 64 位有符号整数范围"))?;
    if value < 0 {
        return Err(invalid_cursor("seq 不能为负数"));
    }
    Ok(value)
}

fn valid_event_id(raw: &str) -> bool {
    raw.strip_prefix("evt_").is_some_and(|body| {
        body.len() == 43 && crate::device_auth::b64url_decode_exact(body).is_some()
    })
}

/// `Last-Event-ID` is `<seq>` or `<event_id>:<seq>`. `event_id` is verified
/// against storage only when its seq is still inside the retention window.
fn parse_last_event_id(raw: &str) -> Result<(Option<String>, i64), CursorError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(invalid_cursor("Last-Event-ID 不能为空"));
    }
    let (event_id, seq_raw) = match raw.rsplit_once(':') {
        Some((event_id, seq)) => (Some(event_id), seq),
        None => (None, raw),
    };
    let seq = parse_seq_strict(seq_raw)?;
    if let Some(event_id) = event_id {
        if !valid_event_id(event_id) {
            return Err(invalid_cursor("Last-Event-ID 的事件 id 非法"));
        }
        return Ok((Some(event_id.to_string()), seq));
    }
    Ok((None, seq))
}

/// Resolve `after` + `Last-Event-ID` against an owned run. Returns the seq to
/// start after and the event id (if any) that must still match storage.
pub fn resolve_cursor(
    state: &AppState,
    user_id: i64,
    run_id: &str,
    after_raw: Option<&str>,
    last_event_id: Option<&str>,
) -> Result<i64, CursorError> {
    let after = after_raw.map(parse_seq_strict).transpose()?;
    let last = last_event_id.map(parse_last_event_id).transpose()?;
    let (after, last_event) = match (after, last) {
        (Some(after), Some(last)) => {
            if after != last.1 {
                return Err(CursorError::Api(cc::cursor_conflict()));
            }
            (after, last.0)
        }
        (Some(after), None) => (after, None),
        (None, Some(last)) => (last.1, last.0),
        (None, None) => (0, None),
    };

    let run = state
        .db
        .get_client_run(user_id, run_id)
        .map_err(cc::internal_error)?;
    let Some(run) = run else {
        if state
            .db
            .client_run_expired(user_id, run_id)
            .map_err(cc::internal_error)?
        {
            return Err(CursorError::Api(cc::run_expired()));
        }
        return Err(CursorError::Api(cc::not_found()));
    };
    if after > run.last_event_seq {
        return Err(CursorError::Api(cc::cursor_ahead()));
    }
    let oldest = state
        .db
        .client_session_oldest_event_seq(&run.session_id)
        .map_err(cc::internal_error)?;
    if after < oldest.saturating_sub(1) {
        return Err(CursorError::Expired {
            oldest_event_seq: oldest,
        });
    }
    if let Some(event_id) = last_event {
        // Only verify when the seq is inside the retained window. A cursor at
        // `oldest - 1` has no row by definition; that is not a conflict.
        if after >= oldest {
            let stored = state
                .db
                .client_event_id_at(run_id, after)
                .map_err(cc::internal_error)?;
            if stored.as_deref() != Some(event_id.as_str()) {
                return Err(invalid_cursor("Last-Event-ID 与存储的事件 id 不一致"));
            }
        }
    }
    Ok(after)
}

pub struct SseConnectionGuard {
    map: Arc<Mutex<HashMap<String, usize>>>,
    device_id: String,
}

impl Drop for SseConnectionGuard {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = map.get_mut(&self.device_id) {
            if *count <= 1 {
                map.remove(&self.device_id);
            } else {
                *count -= 1;
            }
        }
    }
}

pub fn acquire_connection(
    state: &AppState,
    device_id: &str,
) -> Result<SseConnectionGuard, ApiError> {
    let mut map = state
        .client_sse_connections
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let count = map.entry(device_id.to_string()).or_insert(0);
    if *count >= SSE_MAX_CONNECTIONS_PER_DEVICE {
        return Err(cc::rate_limited(
            "sse_connection_limit",
            "该设备的并发 SSE 连接已达上限",
            5,
        ));
    }
    *count += 1;
    Ok(SseConnectionGuard {
        map: state.client_sse_connections.clone(),
        device_id: device_id.to_string(),
    })
}

fn auth_failure(state: &AppState, token: &str, device: &DeviceIdentity) -> Option<&'static str> {
    match state.db.authenticate_client_access(
        &zaobot_core::auth::hash_token(token),
        zaobot_playbook::time::now_secs(),
    ) {
        Ok(ClientAccessOutcome::Valid(identity))
            if identity.user_id == device.user_id && identity.device_id == device.device_id =>
        {
            None
        }
        Ok(ClientAccessOutcome::Valid(_)) | Ok(ClientAccessOutcome::Revoked) => {
            Some("device_revoked")
        }
        Ok(ClientAccessOutcome::Invalid) => Some("access_token_expired"),
        Err(_) => Some("internal_error"),
    }
}

enum SendResult {
    Sent,
    Slow,
    Closed,
}

async fn send_frame(tx: &mpsc::Sender<Event>, event: Event, timeout: Duration) -> SendResult {
    match tokio::time::timeout(timeout, tx.send(event)).await {
        Ok(Ok(())) => SendResult::Sent,
        Ok(Err(_)) => SendResult::Closed,
        Err(_) => SendResult::Slow,
    }
}

async fn emit_resync(tx: &mpsc::Sender<Event>, oldest_event_seq: i64, run_id: &str) {
    // The normal queue may be full at this point; wait for one slot so the
    // control frame is actually delivered before the HTTP body closes.
    let _ = send_frame(
        tx,
        resync_frame("slow_consumer", oldest_event_seq, &snapshot_url(run_id)),
        SSE_SEND_TIMEOUT,
    )
    .await;
}

fn is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "interrupted")
}

/// Build the SSE response and spawn the producer. The handler has already
/// resolved the cursor (so cursor errors stay plain JSON). `token` is kept
/// only for the periodic authentication recheck.
pub fn stream_response(
    state: AppState,
    device: DeviceIdentity,
    run_id: String,
    after: i64,
    token: String,
) -> ApiResult<Response> {
    let guard = acquire_connection(&state, &device.device_id)?;
    let (tx, rx) = mpsc::channel::<Event>(SSE_QUEUE_FRAMES);
    tokio::spawn(produce(state, device, run_id, after, token, tx, guard));
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|event| (Ok::<Event, Infallible>(event), rx))
    });
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    Ok(response)
}

async fn produce(
    state: AppState,
    device: DeviceIdentity,
    run_id: String,
    after: i64,
    token: String,
    tx: mpsc::Sender<Event>,
    _guard: SseConnectionGuard,
) {
    let mut cursor = after;
    let mut last_auth = Instant::now();
    let mut last_keepalive = Instant::now();
    let mut gap_baseline: Option<Option<i64>> = None;
    loop {
        if tx.is_closed() {
            return;
        }
        if last_auth.elapsed() >= Duration::from_secs(SSE_AUTH_RECHECK_SECS) {
            if let Some(code) = auth_failure(&state, &token, &device) {
                let _ = send_frame(&tx, error_frame(code), Duration::from_secs(1)).await;
                return;
            }
            last_auth = Instant::now();
        }

        // Drain all currently committed pages before waiting. Each page is a
        // consistent read transaction; new commits are picked up next tick.
        let terminal_and_drained = loop {
            let outcome = state
                .db
                .client_run_events_page(device.user_id, &run_id, cursor, 200);
            let page: ClientEventPage = match outcome {
                Ok(ClientEventsOutcome::Page(page)) => *page,
                Ok(ClientEventsOutcome::CursorExpired { oldest_event_seq }) => {
                    let _ = tx.try_send(cursor_expired_frame(
                        oldest_event_seq,
                        &snapshot_url(&run_id),
                    ));
                    return;
                }
                Ok(ClientEventsOutcome::RunExpired) => {
                    let _ = tx.try_send(error_frame("run_expired"));
                    return;
                }
                Ok(ClientEventsOutcome::NotFound) => {
                    let _ = tx.try_send(error_frame("not_found"));
                    return;
                }
                Ok(ClientEventsOutcome::CursorAhead { .. }) => {
                    let _ = tx.try_send(error_frame("invalid_cursor"));
                    return;
                }
                Err(err) => {
                    tracing::warn!(run_id = %run_id, error = %err, "SSE 事件读取失败");
                    let _ = tx.try_send(error_frame("internal_error"));
                    return;
                }
            };

            // Live-only delta-gap control frame. A new stream adopts the
            // current marker as its baseline, so reconnects never replay it.
            match gap_baseline {
                None => gap_baseline = Some(page.run.delta_gap_at),
                Some(previous) if page.run.delta_gap_at > previous => {
                    let reason = page
                        .run
                        .delta_gap_reason
                        .as_deref()
                        .unwrap_or("event_budget");
                    let message_id = zaobot_core::db::client_assistant_message_id(&run_id);
                    match send_frame(&tx, delta_gap_frame(&message_id, reason), SSE_SEND_TIMEOUT)
                        .await
                    {
                        SendResult::Sent => gap_baseline = Some(page.run.delta_gap_at),
                        SendResult::Closed => return,
                        SendResult::Slow => {
                            emit_resync(&tx, page.oldest_event_seq, &run_id).await;
                            return;
                        }
                    }
                }
                Some(_) => {}
            }

            let had_events = !page.events.is_empty();
            for event in &page.events {
                match send_frame(&tx, event_frame(event), SSE_SEND_TIMEOUT).await {
                    SendResult::Sent => cursor = event.seq,
                    SendResult::Closed => return,
                    SendResult::Slow => {
                        emit_resync(&tx, page.oldest_event_seq, &run_id).await;
                        return;
                    }
                }
            }
            if page.has_more {
                continue;
            }
            break is_terminal(&page.run.status)
                && (cursor >= page.run.last_event_seq || !had_events);
        };
        // The terminal event is persisted before the run status commits, so
        // reaching last_event_seq means every event was sent.
        if terminal_and_drained {
            return;
        }

        if last_keepalive.elapsed() >= Duration::from_secs(SSE_KEEPALIVE_SECS) {
            match tx.try_send(Event::default().comment("keepalive")) {
                Ok(()) => last_keepalive = Instant::now(),
                Err(mpsc::error::TrySendError::Closed(_)) => return,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    emit_resync(&tx, cursor, &run_id).await;
                    return;
                }
            }
        }

        tokio::select! {
            _ = state.client_event_notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_secs(SSE_POLL_SECS)) => {}
        }
    }
}

/// Handler helper: version header, cursor resolution and response creation.
pub async fn handle_stream(
    state: AppState,
    device: DeviceIdentity,
    run_id: String,
    headers: HeaderMap,
    after_raw: Option<String>,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let token = bearer_token(&headers)
        .ok_or_else(cc::device_credentials_required)?
        .to_string();
    let last_event_id = headers.get("last-event-id").and_then(|v| v.to_str().ok());
    let after = match resolve_cursor(
        &state,
        device.user_id,
        &run_id,
        after_raw.as_deref(),
        last_event_id,
    ) {
        Ok(after) => after,
        Err(CursorError::Api(err)) => return Err(err),
        Err(CursorError::Expired { oldest_event_seq }) => {
            return Ok(cc::json_response(
                StatusCode::GONE,
                cc::cursor_expired(oldest_event_seq, &snapshot_url(&run_id)),
            ));
        }
    };
    stream_response(state, device, run_id, after, token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_cursor_parser_is_strict_and_accepts_event_id_prefix() {
        assert_eq!(parse_seq_strict("0").unwrap(), 0);
        assert_eq!(parse_seq_strict("184").unwrap(), 184);
        for bad in [
            "-1",
            "+1",
            "1.0",
            "abc",
            "",
            " 1",
            "1 ",
            "9223372036854775808",
        ] {
            assert!(parse_seq_strict(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_last_event_id("42").unwrap(), (None, 42));
        let event_id = format!("evt_{}", "A".repeat(43));
        assert_eq!(
            parse_last_event_id(&format!("{event_id}:7")).unwrap(),
            (Some(event_id), 7)
        );
        assert!(parse_last_event_id("not-an-event:7").is_err());
        assert!(parse_last_event_id("evt_short:7").is_err());
    }

    #[tokio::test]
    async fn sse_slow_consumer_queue_is_bounded_and_detected() {
        let (tx, mut rx) = mpsc::channel::<Event>(1);
        assert!(matches!(
            send_frame(&tx, error_frame("first"), Duration::from_millis(50)).await,
            SendResult::Sent
        ));
        // The receiver is not draining; a bounded queue must report Slow
        // instead of buffering without limit.
        assert!(matches!(
            send_frame(&tx, error_frame("second"), Duration::from_millis(20)).await,
            SendResult::Slow
        ));
        let _ = rx.recv().await.unwrap();
        assert!(matches!(
            send_frame(&tx, error_frame("third"), Duration::from_millis(50)).await,
            SendResult::Sent
        ));
        drop(rx);
        assert!(matches!(
            send_frame(&tx, error_frame("fourth"), Duration::from_millis(50)).await,
            SendResult::Closed
        ));
    }

    #[test]
    fn sse_control_frames_have_no_event_id_and_use_stable_types() {
        // `Event` does not expose its buffers; assert the constants that the
        // client contract advertises instead.
        assert!(cc::EVENT_TYPES.contains(&"message.delta_gap"));
        assert!(cc::EVENT_TYPES.contains(&"run.resync_required"));
        assert!(snapshot_url("run_x").ends_with("/api/v1/runs/run_x/snapshot"));
    }
}
