//! `/api/v1` routes implemented in ZAO-03A.
//!
//! Only capability discovery, device pairing and device token endpoints live
//! here. Bots, sessions, messages, runs, events, SSE and attachments are
//! deliberately absent; an unregistered `/api/v1/...` path must return a JSON
//! `api_version_not_supported`, never the SPA fallback.
//!
//! Authentication split:
//! - device endpoints use [`V1Authn`] (`zao_at_` access token only);
//! - pairing/device management uses [`BrowserAuth`] (cookie only);
//! - claim/status/exchange/refresh are one-time-material endpoints with no
//!   cookie or Bearer fallback.

use crate::auth::{BrowserAuth, ClientIp, V1Authn, bearer_token};
use crate::client_attachments as ca;
use crate::client_contract::{self as cc, CLAIM_SECRET_HEADER, Capabilities};
use crate::client_sse;
use crate::device_auth::{self as da, ACCESS_TTL_SECS, CHALLENGE_TTL_SECS, PAIRING_TTL_SECS};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::header::{ACCESS_CONTROL_EXPOSE_HEADERS, AUTHORIZATION, HeaderName, HeaderValue};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zaobot_core::db::{
    ClientDeviceRevokeOutcome, ClientPairingApproveOutcome, ClientPairingClaimOutcome,
    ClientPairingExchangeOutcome, ClientPairingVerifyOutcome, ClientRefreshOutcome,
    NewClientDeviceToken,
};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/capabilities", get(capabilities))
        .route("/openapi.json", get(openapi_v1))
        .route("/device/pairings", get(list_pairings).post(create_pairing))
        .route("/device/pairings/{id}", get(pairing_status))
        .route("/device/pairings/{id}/approve", post(approve_pairing))
        .route("/device/pairings/{id}/reject", post(reject_pairing))
        .route("/device/pairings/{id}/claim", post(claim_pairing))
        .route("/device/pairings/{id}/exchange", post(exchange_pairing))
        .route("/device/token/refresh", post(refresh_token))
        .route("/device/token/revoke", post(revoke_token))
        .route("/devices", get(list_devices))
        .route("/devices/{device_id}", delete(delete_device))
        .route("/bots", get(bots_list))
        .route("/bots/{bot_id}", get(bot_detail))
        .route(
            "/bots/{bot_id}/sessions",
            get(sessions_list).post(create_session),
        )
        .route(
            "/bots/{bot_id}/sessions/{session_id}/messages",
            post(send_message),
        )
        .route(
            "/sessions/{session_id}",
            get(session_detail).delete(delete_session),
        )
        .route("/sessions/{session_id}/messages", get(session_messages))
        .route(
            "/bots/{bot_id}/sessions/{session_id}/attachments",
            post(create_attachment),
        )
        .route(
            "/attachments/{attachment_id}",
            get(download_attachment).delete(delete_attachment),
        )
        .route(
            "/attachments/{attachment_id}/content",
            put(upload_attachment).layer(axum::extract::DefaultBodyLimit::max(
                (ca::MAX_ATTACHMENT_BYTES + 64 * 1024) as usize,
            )),
        )
        .route("/runs/{run_id}", get(run_detail))
        .route("/runs/{run_id}/snapshot", get(run_snapshot))
        .route("/runs/{run_id}/events", get(run_events))
        .route("/runs/{run_id}/events/stream", get(run_events_stream))
        .route("/runs/{run_id}/cancel", post(cancel_run))
        .fallback(cc::v1_not_found)
        .layer(axum::middleware::from_fn(cc::no_store_mw))
}

fn now() -> i64 {
    zaobot_playbook::time::now_secs()
}

fn scopes_json() -> String {
    format!("[\"{}\"]", cc::DEVICE_SCOPE_BOT_CHAT)
}

fn db_error(e: zaobot_core::CoreError) -> ApiError {
    cc::internal_error(e)
}

fn audit_best_effort(
    state: &AppState,
    user_id: i64,
    username: &str,
    ip: &str,
    action: &str,
    detail: &str,
) {
    if let Err(e) = state.db.audit(
        Some(user_id),
        Some(username),
        Some(ip),
        action,
        Some(detail),
    ) {
        tracing::warn!(error = %e, action, "设备审计写入失败");
    }
}

fn audit_anon_best_effort(state: &AppState, ip: &str, action: &str, detail: &str) {
    if let Err(e) = state.db.audit(None, None, Some(ip), action, Some(detail)) {
        tracing::warn!(error = %e, action, "设备审计写入失败");
    }
}

fn rate_gate(state: &AppState, key: String, code: &'static str) -> Result<(), ApiError> {
    state
        .pairing_gate
        .check_and_record(&key)
        .map_err(|wait| cc::rate_limited(code, "配对尝试过多，请稍后重试", wait))
}

fn valid_name(name: &str, max: usize) -> bool {
    let count = name.chars().count();
    (1..=max).contains(&count) && name.trim() == name && !name.trim().is_empty()
}

fn valid_client_version(version: &str) -> bool {
    let count = version.chars().count();
    (1..=64).contains(&count) && version.trim() == version && !version.is_empty()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreatePairing {
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimPairing {
    code: String,
    install_id: String,
    public_key: String,
    device_name: String,
    platform: String,
    client_version: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExchangePairing {
    challenge: String,
    proof: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RefreshRequest {
    refresh_token: String,
}

#[derive(Serialize)]
struct DeviceView {
    id: String,
    name: String,
    platform: String,
    client_version: String,
    public_key_fingerprint: String,
    scopes: Vec<String>,
    status: String,
    created_at: i64,
    approved_at: i64,
    last_seen_at: Option<i64>,
    revoked_at: Option<i64>,
    revoke_reason: Option<String>,
}

#[derive(Serialize)]
struct PairingView {
    pairing_id: String,
    name: String,
    status: String,
    created_at: i64,
    expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    device_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    approved_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    consumed_at: Option<i64>,
}

fn device_view(row: zaobot_core::db::ClientDeviceRow) -> DeviceView {
    let scopes: Vec<String> = serde_json::from_str(&row.scopes_json).unwrap_or_default();
    DeviceView {
        id: row.id,
        name: row.name,
        platform: row.platform,
        client_version: row.client_version,
        public_key_fingerprint: row.public_key_fingerprint,
        scopes,
        status: row.status,
        created_at: row.created_at,
        approved_at: row.approved_at,
        last_seen_at: row.last_seen_at,
        revoked_at: row.revoked_at,
        revoke_reason: row.revoke_reason,
    }
}

fn pairing_view(row: zaobot_core::db::ClientPairingRow) -> PairingView {
    PairingView {
        pairing_id: row.id,
        name: row.name,
        status: row.status,
        created_at: row.created_at,
        expires_at: row.expires_at,
        device_name: row.device_name,
        platform: row.platform,
        approved_at: row.approved_at,
        consumed_at: row.consumed_at,
    }
}

pub async fn capabilities(
    State(state): State<AppState>,
    V1Authn(_device): V1Authn,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    let caps = Capabilities::default().with_retention(
        state.settings.get_int("agent.retention_days"),
        state.settings.get_int("runs.retention_days"),
    );
    Ok(Json(json!({ "item": caps })))
}

pub async fn openapi_v1() -> Response {
    crate::openapi::v1_document_route().await
}

pub async fn create_pairing(
    State(state): State<AppState>,
    BrowserAuth(who): BrowserAuth,
    ClientIp(ip): ClientIp,
    body: Bytes,
) -> ApiResult<Response> {
    rate_gate(
        &state,
        format!("pairing_create:{}:{}", ip, who.user_id),
        "pairing_rate_limited",
    )?;
    let req: CreatePairing = cc::parse_json(&body)?;
    let name = req.name.trim();
    if !valid_name(name, 80) {
        return Err(cc::invalid_request(
            "name 必须是 1..80 个字符且不能首尾空白",
        ));
    }
    let id = da::pairing_id();
    let code = da::generate_secret();
    let timestamp = now();
    state
        .db
        .create_client_pairing(
            &id,
            who.user_id,
            name,
            &da::secret_hash(&code),
            timestamp,
            timestamp + PAIRING_TTL_SECS,
        )
        .map_err(db_error)?;
    audit_best_effort(
        &state,
        who.user_id,
        &who.username,
        &ip,
        "device_pairing_created",
        &format!("pairing={id} name={name}"),
    );
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "item": {
                "pairing_id": id,
                "code": code,
                "expires_at": timestamp + PAIRING_TTL_SECS,
                "poll_after_seconds": 2,
            }
        })),
    )
        .into_response())
}

pub async fn list_pairings(
    State(state): State<AppState>,
    BrowserAuth(who): BrowserAuth,
    ClientIp(ip): ClientIp,
) -> ApiResult<Json<Value>> {
    let timestamp = now();
    let expired = state
        .db
        .expire_client_pairings(Some(who.user_id), timestamp)
        .map_err(db_error)?;
    for (pairing_id, user_id) in expired {
        audit_best_effort(
            &state,
            user_id,
            &who.username,
            &ip,
            "device_pairing_expired",
            &format!("pairing={pairing_id}"),
        );
    }
    let rows = state
        .db
        .list_client_pairings(who.user_id, 100)
        .map_err(db_error)?;
    let items: Vec<PairingView> = rows.into_iter().map(pairing_view).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn approve_pairing(
    State(state): State<AppState>,
    BrowserAuth(who): BrowserAuth,
    ClientIp(ip): ClientIp,
    Path(pairing_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let timestamp = now();
    let row = state
        .db
        .get_client_pairing(who.user_id, &pairing_id)
        .map_err(db_error)?
        .ok_or_else(cc::pairing_invalid)?;
    let claim_secret_hash = row
        .claim_secret_hash
        .clone()
        .filter(|h| !h.is_empty())
        .ok_or_else(cc::pairing_invalid)?;
    let challenge_expires_at = timestamp + CHALLENGE_TTL_SECS;
    let challenge =
        da::derive_exchange_challenge(&row.id, &claim_secret_hash, timestamp, challenge_expires_at);
    let outcome = state
        .db
        .approve_client_pairing(
            who.user_id,
            &pairing_id,
            timestamp,
            &challenge,
            challenge_expires_at,
        )
        .map_err(db_error)?;
    match outcome {
        ClientPairingApproveOutcome::Approved {
            pairing_id,
            device_id,
        } => {
            audit_best_effort(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "device_pairing_approved",
                &format!("pairing={pairing_id} device={device_id}"),
            );
            Ok(Json(json!({
                "item": {
                    "pairing_id": pairing_id,
                    "device_id": device_id,
                    "status": "approved",
                }
            })))
        }
        ClientPairingApproveOutcome::Invalid => Err(cc::pairing_invalid()),
    }
}

pub async fn reject_pairing(
    State(state): State<AppState>,
    BrowserAuth(who): BrowserAuth,
    ClientIp(ip): ClientIp,
    Path(pairing_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let rejected = state
        .db
        .reject_client_pairing(who.user_id, &pairing_id, now())
        .map_err(db_error)?;
    if !rejected {
        return Err(cc::pairing_invalid());
    }
    audit_best_effort(
        &state,
        who.user_id,
        &who.username,
        &ip,
        "device_pairing_rejected",
        &format!("pairing={pairing_id}"),
    );
    Ok(Json(json!({
        "item": { "pairing_id": pairing_id, "status": "rejected" }
    })))
}

pub async fn claim_pairing(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(pairing_id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    rate_gate(
        &state,
        format!("pairing_claim:{}", ip),
        "pairing_rate_limited",
    )?;
    let req: ClaimPairing = cc::parse_json(&body)?;
    if !da::token_shape_ok(&req.code, "") {
        return Err(cc::pairing_invalid());
    }
    if !da::install_id_canonical(&req.install_id) {
        return Err(cc::invalid_request(
            "install_id 必须是小写 canonical UUID（xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx）",
        ));
    }
    let public_key = da::parse_public_key(&req.public_key).map_err(cc::invalid_request)?;
    let device_name = req.device_name.trim();
    if !valid_name(device_name, 80) {
        return Err(cc::invalid_request(
            "device_name 必须是 1..80 个字符且不能首尾空白",
        ));
    }
    if req.platform != "desktop" && req.platform != "mobile" {
        return Err(cc::invalid_request("platform 只能是 desktop 或 mobile"));
    }
    if !valid_client_version(&req.client_version) {
        return Err(cc::invalid_request(
            "client_version 必须是 1..64 个字符且不能首尾空白",
        ));
    }
    let claim_secret = da::generate_secret();
    let device_id = da::device_id();
    let outcome = state
        .db
        .claim_client_pairing(
            &pairing_id,
            &da::secret_hash(&req.code),
            now(),
            &ip,
            &device_id,
            &da::secret_hash(&claim_secret),
            &req.install_id,
            &public_key,
            device_name,
            &req.platform,
            &req.client_version,
            &da::public_key_fingerprint(&public_key),
        )
        .map_err(db_error)?;
    match outcome {
        ClientPairingClaimOutcome::Claimed(row) => {
            if row.id != pairing_id {
                return Err(cc::pairing_invalid());
            }
            let mut resp = Json(json!({
                "item": {
                    "pairing_id": row.id,
                    "device_id": row.device_id,
                    "status": "pending",
                    "expires_at": row.expires_at,
                }
            }))
            .into_response();
            let value = HeaderValue::from_str(&claim_secret)
                .map_err(|_| cc::internal_error("claim secret 头编码失败"))?;
            resp.headers_mut()
                .insert(HeaderName::from_static(CLAIM_SECRET_HEADER), value);
            resp.headers_mut().insert(
                ACCESS_CONTROL_EXPOSE_HEADERS,
                HeaderValue::from_static("X-ZAO-Claim-Secret"),
            );
            Ok(resp)
        }
        ClientPairingClaimOutcome::Invalid => {
            audit_anon_best_effort(
                &state,
                &ip,
                "device_reauth_failed",
                &format!("pairing={pairing_id} reason=claim_failed"),
            );
            Err(cc::pairing_invalid())
        }
        ClientPairingClaimOutcome::RateLimited => Err(cc::rate_limited(
            "pairing_rate_limited",
            "配对尝试次数过多",
            300,
        )),
    }
}

pub async fn pairing_status(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(pairing_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let claim_secret = da::claim_secret_from_headers(&headers).ok_or_else(cc::pairing_invalid)?;
    let timestamp = now();
    let outcome = state
        .db
        .verify_client_pairing_secret(&pairing_id, &da::secret_hash(&claim_secret), timestamp)
        .map_err(db_error)?;
    let row = match outcome {
        ClientPairingVerifyOutcome::Valid(row) => row,
        ClientPairingVerifyOutcome::Invalid => {
            audit_anon_best_effort(
                &state,
                &ip,
                "device_reauth_failed",
                &format!("pairing={pairing_id} reason=claim_secret_invalid"),
            );
            return Err(cc::pairing_invalid());
        }
        ClientPairingVerifyOutcome::RateLimited => {
            return Err(cc::rate_limited(
                "pairing_rate_limited",
                "配对尝试次数过多",
                300,
            ));
        }
    };
    let mut exchange_challenge = None;
    if row.status == "approved"
        && row.consumed_at.is_none()
        && row
            .exchange_challenge_expires_at
            .is_some_and(|exp| exp > timestamp)
        && let (Some(secret_hash), Some(approved_at), Some(expires_at), Some(stored_hash)) = (
            row.claim_secret_hash.as_deref(),
            row.approved_at,
            row.exchange_challenge_expires_at,
            row.exchange_challenge_hash.as_deref(),
        )
    {
        let challenge =
            da::derive_exchange_challenge(&row.id, secret_hash, approved_at, expires_at);
        if da::secret_hash(&challenge) == stored_hash {
            exchange_challenge = Some(challenge);
        }
    }
    let mut item = json!({
        "pairing_id": row.id,
        "status": row.status,
        "expires_at": row.expires_at,
    });
    if let Some(device_id) = row.device_id {
        item["device_id"] = json!(device_id);
    }
    if let Some(challenge) = exchange_challenge {
        item["exchange_challenge"] = json!(challenge);
    }
    Ok(Json(json!({ "item": item })))
}

pub async fn exchange_pairing(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Path(pairing_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let claim_secret = da::claim_secret_from_headers(&headers).ok_or_else(cc::pairing_invalid)?;
    let req: ExchangePairing = cc::parse_json(&body)?;
    if !da::token_shape_ok(&req.challenge, "") {
        return Err(cc::pairing_invalid());
    }
    let proof = da::parse_proof(&req.proof).ok_or_else(cc::pairing_invalid)?;
    let timestamp = now();
    let family_id = da::family_id();
    let (access_token, access_hash) = da::generate_device_token(da::ACCESS_TOKEN_PREFIX);
    let (refresh_token, refresh_hash) = da::generate_device_token(da::REFRESH_TOKEN_PREFIX);
    let access = NewClientDeviceToken {
        id: da::token_id(),
        token_hash: access_hash,
        kind: "access".into(),
        scopes_json: scopes_json(),
        issued_at: timestamp,
        expires_at: timestamp + ACCESS_TTL_SECS,
    };
    let refresh = NewClientDeviceToken {
        id: da::token_id(),
        token_hash: refresh_hash,
        kind: "refresh".into(),
        scopes_json: scopes_json(),
        issued_at: timestamp,
        expires_at: timestamp + da::REFRESH_TTL_SECS,
    };
    let outcome = state
        .db
        .exchange_client_pairing(
            &pairing_id,
            &da::secret_hash(&claim_secret),
            &req.challenge,
            timestamp,
            &ip,
            &family_id,
            &access,
            &refresh,
            |public_key, message| da::verify_ed25519(public_key, message, &proof),
        )
        .map_err(db_error)?;
    match outcome {
        ClientPairingExchangeOutcome::Exchanged { device_id } => Ok(Json(json!({
            "item": {
                "device_id": device_id,
                "access_token": access_token,
                "refresh_token": refresh_token,
                "access_expires_at": access.expires_at,
                "refresh_expires_at": refresh.expires_at,
                "scopes": [cc::DEVICE_SCOPE_BOT_CHAT],
            }
        }))),
        ClientPairingExchangeOutcome::Invalid => {
            audit_anon_best_effort(
                &state,
                &ip,
                "device_reauth_failed",
                &format!("pairing={pairing_id} reason=exchange_failed"),
            );
            Err(cc::pairing_invalid())
        }
        ClientPairingExchangeOutcome::RateLimited => Err(cc::rate_limited(
            "pairing_rate_limited",
            "配对尝试次数过多",
            300,
        )),
    }
}

pub async fn refresh_token(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    // Any Authorization / X-API-Key header means "not a refresh request";
    // never read the body and never fall back to a cookie.
    if headers.contains_key(AUTHORIZATION) || headers.contains_key(crate::api_keys::API_KEY_HEADER)
    {
        return Err(cc::credential_type_not_allowed());
    }
    let req: RefreshRequest = cc::parse_json(&body)?;
    if !da::token_shape_ok(&req.refresh_token, da::REFRESH_TOKEN_PREFIX) {
        return Err(cc::refresh_token_invalid());
    }
    let timestamp = now();
    let (access_token, access_hash) = da::generate_device_token(da::ACCESS_TOKEN_PREFIX);
    let (refresh_token, refresh_hash) = da::generate_device_token(da::REFRESH_TOKEN_PREFIX);
    let access = NewClientDeviceToken {
        id: da::token_id(),
        token_hash: access_hash,
        kind: "access".into(),
        scopes_json: scopes_json(),
        issued_at: timestamp,
        expires_at: timestamp + ACCESS_TTL_SECS,
    };
    let refresh = NewClientDeviceToken {
        id: da::token_id(),
        token_hash: refresh_hash,
        kind: "refresh".into(),
        scopes_json: scopes_json(),
        issued_at: timestamp,
        expires_at: timestamp + da::REFRESH_TTL_SECS,
    };
    let outcome = state
        .db
        .refresh_client_device_token(
            &da::secret_hash(&req.refresh_token),
            timestamp,
            &ip,
            &access,
            &refresh,
        )
        .map_err(db_error)?;
    match outcome {
        ClientRefreshOutcome::Rotated {
            device_id,
            refresh_expires_at,
        } => Ok(Json(json!({
            "item": {
                "device_id": device_id,
                "access_token": access_token,
                "refresh_token": refresh_token,
                "access_expires_at": access.expires_at,
                "refresh_expires_at": refresh_expires_at,
            }
        }))),
        ClientRefreshOutcome::Reused => Err(cc::refresh_token_reused()),
        ClientRefreshOutcome::Invalid => Err(cc::refresh_token_invalid()),
    }
}

pub async fn revoke_token(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    if headers.contains_key(crate::api_keys::API_KEY_HEADER) {
        return Err(cc::credential_type_not_allowed());
    }
    let token = bearer_token(&headers).ok_or_else(cc::device_credentials_required)?;
    let is_access = token.starts_with(da::ACCESS_TOKEN_PREFIX);
    let is_refresh = token.starts_with(da::REFRESH_TOKEN_PREFIX);
    if !is_access && !is_refresh {
        return Err(cc::credential_type_not_allowed());
    }
    if !da::token_shape_ok(
        token,
        if is_access {
            da::ACCESS_TOKEN_PREFIX
        } else {
            da::REFRESH_TOKEN_PREFIX
        },
    ) {
        return Err(if is_access {
            cc::invalid_access_token()
        } else {
            cc::refresh_token_invalid()
        });
    }
    let outcome = state
        .db
        .revoke_client_device_by_token(&da::secret_hash(token), now())
        .map_err(db_error)?;
    match outcome {
        ClientDeviceRevokeOutcome::Revoked | ClientDeviceRevokeOutcome::AlreadyRevoked => {
            if let Err(e) = state.db.audit(
                None,
                None,
                Some(&ip),
                "device_revoked",
                Some("reason=user_revoked via=device_token"),
            ) {
                tracing::warn!(error = %e, "设备撤销审计写入失败");
            }
            Ok(Json(json!({ "ok": true })))
        }
        ClientDeviceRevokeOutcome::Invalid => Err(if is_access {
            cc::invalid_access_token()
        } else {
            cc::refresh_token_invalid()
        }),
    }
}

pub async fn list_devices(
    State(state): State<AppState>,
    BrowserAuth(who): BrowserAuth,
) -> ApiResult<Json<Value>> {
    let rows = state
        .db
        .list_client_devices(who.user_id)
        .map_err(db_error)?;
    let items: Vec<DeviceView> = rows.into_iter().map(device_view).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn delete_device(
    State(state): State<AppState>,
    BrowserAuth(who): BrowserAuth,
    ClientIp(ip): ClientIp,
    Path(device_id): Path<String>,
) -> ApiResult<Json<Value>> {
    let outcome = state
        .db
        .revoke_client_device(who.user_id, &device_id, now(), "user_revoked")
        .map_err(db_error)?;
    match outcome {
        ClientDeviceRevokeOutcome::Revoked | ClientDeviceRevokeOutcome::AlreadyRevoked => {
            audit_best_effort(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "device_revoked",
                &format!("device={device_id} reason=user_revoked"),
            );
            Ok(Json(json!({ "ok": true })))
        }
        ClientDeviceRevokeOutcome::Invalid => Err(cc::not_found()),
    }
}

// ---------------------------------------------------------------------------
// ZAO-03B: bots, sessions, messages, runs, snapshot, events and cancel.
// Every endpoint authenticates with V1Authn (`bot.chat`) and returns 404 for
// resources owned by another user. No management/memory/routine/vault/terminal
// surface is registered under /api/v1.
// ---------------------------------------------------------------------------

use sha2::{Digest, Sha256};
use zaobot_core::db::{
    ClientCreateSessionOutcome, ClientEventsOutcome, ClientMessageViewRow, ClientRunEventRow,
    ClientRunRow, ClientSendOutcome, ClientSessionSummaryRow, NewClientRunRequest,
};

const DEFAULT_LIST_LIMIT: u32 = 50;
const MAX_LIST_LIMIT: u32 = 100;
const MAX_MESSAGE_LIMIT: u32 = 200;
const MAX_EVENT_LIMIT: u32 = 500;
const MAX_TEXT_CHARS: usize = 8000;

#[derive(Deserialize)]
pub struct BotListQuery {
    limit: Option<String>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
pub struct SessionListQuery {
    limit: Option<String>,
    cursor: Option<String>,
}

#[derive(Deserialize)]
pub struct MessageListQuery {
    after_seq: Option<String>,
    limit: Option<String>,
}

#[derive(Deserialize)]
pub struct EventListQuery {
    after: Option<String>,
    limit: Option<String>,
}

#[derive(Deserialize)]
pub struct StreamQuery {
    after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyAttachmentRequest {
    filename: String,
    content_type: String,
    size_bytes: i64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TextContent {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionRequest {
    title: Option<String>,
    content: TextContent,
    client_message_id: String,
    permission: Option<String>,
    attachments: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendMessageRequest {
    content: TextContent,
    client_message_id: String,
    permission: Option<String>,
    attachments: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct CancelRequest {
    reason: Option<String>,
}

#[derive(Serialize)]
struct BotView {
    id: String,
    name: String,
    avatar: Option<String>,
    instructions: String,
}

fn bot_view(bot: &zaobot_core::db::BotProfileRow) -> BotView {
    BotView {
        id: bot.id.clone(),
        name: bot.name.clone(),
        avatar: bot.avatar.clone(),
        instructions: bot.instructions.clone(),
    }
}

fn owned_bot_v1(
    state: &AppState,
    device: &crate::auth::DeviceIdentity,
    bot_id: &str,
) -> ApiResult<zaobot_core::db::BotProfileRow> {
    state
        .db
        .get_bot(device.user_id, bot_id)
        .map_err(cc::internal_error)?
        .ok_or_else(cc::not_found)
}

fn session_view(session: &ClientSessionSummaryRow) -> Value {
    json!({
        "id": session.id,
        "bot_id": session.bot_id,
        "title": session.title,
        "created_at": session.created_at,
        "updated_at": session.updated_at,
        "message_count": session.message_count,
        "last_event_seq": session.last_event_seq.to_string(),
        "latest_run_id": session.latest_run_id,
    })
}

fn message_view(message: &ClientMessageViewRow) -> Value {
    json!({
        "id": message.id,
        "session_id": message.session_id,
        "bot_id": message.bot_id,
        "run_id": message.run_id,
        "role": message.role,
        "content": message.content,
        "seq": message.seq.to_string(),
        "status": message.status,
        "client_message_id": message.client_message_id,
        "created_at": message.created_at,
        "finalized_at": message.finalized_at,
    })
}

fn run_view(run: &ClientRunRow) -> Value {
    json!({
        "id": run.id,
        "bot_id": run.bot_id,
        "session_id": run.session_id,
        "message_id": run.message_id,
        "status": run.status,
        "permission": run.permission,
        "queued_at": run.queued_at,
        "started_at": run.started_at,
        "finished_at": run.finished_at,
        "cancel_requested": run.cancel_requested_at.is_some(),
        "last_event_seq": run.last_event_seq.to_string(),
    })
}

fn event_view(row: &ClientRunEventRow) -> Value {
    client_sse::event_envelope(row)
}

fn encode_cursor(ts: i64, id: &str) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{ts}:{id}"))
}

fn decode_cursor(raw: &str) -> ApiResult<(i64, String)> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(raw)
        .map_err(|_| cc::invalid_cursor("cursor 不是合法的 base64url"))?;
    let text =
        String::from_utf8(bytes).map_err(|_| cc::invalid_cursor("cursor 不是合法的 UTF-8"))?;
    let (ts, id) = text
        .split_once(':')
        .ok_or_else(|| cc::invalid_cursor("cursor 缺少排序字段"))?;
    let ts: i64 = ts
        .parse()
        .map_err(|_| cc::invalid_cursor("cursor 时间戳非法"))?;
    if id.is_empty() {
        return Err(cc::invalid_cursor("cursor 缺少资源 id"));
    }
    Ok((ts, id.to_string()))
}

fn page_limit(raw: Option<&str>, default: u32, max: u32) -> ApiResult<usize> {
    let value = match raw {
        None => default,
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|_| cc::invalid_request(format!("limit 必须是 1..{max} 的整数")))?,
    };
    if value == 0 || value > max {
        return Err(cc::invalid_request(format!("limit 必须在 1..{max} 之间")));
    }
    Ok(value as usize)
}

fn parse_seq(raw: Option<&str>, code: &'static str) -> ApiResult<i64> {
    let Some(raw) = raw else {
        return Ok(0);
    };
    let value: i64 = raw
        .parse()
        .map_err(|_| cc::coded(StatusCode::BAD_REQUEST, code, "seq 必须是非负十进制整数"))?;
    if value < 0 {
        return Err(cc::coded(StatusCode::BAD_REQUEST, code, "seq 不能为负数"));
    }
    Ok(value)
}

fn idempotency_key(headers: &HeaderMap) -> ApiResult<String> {
    let raw = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(cc::idempotency_key_required)?;
    let valid = (8..=128).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'));
    if !valid {
        return Err(cc::idempotency_key_required());
    }
    Ok(raw.to_string())
}

fn validate_text(content: &TextContent) -> ApiResult<()> {
    if content.kind != "text" {
        return Err(cc::invalid_request("content.type 只接受 text"));
    }
    let count = content.text.chars().count();
    if count == 0 || count > MAX_TEXT_CHARS || content.text.trim().is_empty() {
        return Err(cc::invalid_request(format!(
            "content.text 必须是 1..{MAX_TEXT_CHARS} 个非空白字符"
        )));
    }
    if content
        .text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err(cc::invalid_request("content.text 含控制字符"));
    }
    if crate::routes_bots::contains_secret_shape(&content.text) {
        return Err(cc::invalid_request(
            "content.text 包含明显的凭据形状，拒绝发送",
        ));
    }
    Ok(())
}

fn validate_client_message_id(raw: &str) -> ApiResult<()> {
    let valid = (1..=80).contains(&raw.len())
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !valid {
        return Err(cc::invalid_request(
            "client_message_id 必须是 1..80 个 [A-Za-z0-9_-]",
        ));
    }
    Ok(())
}

fn validate_title(raw: &str) -> ApiResult<()> {
    let count = raw.chars().count();
    if !(1..=80).contains(&count) {
        return Err(cc::invalid_request("title 必须是 1..80 个字符"));
    }
    if raw
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err(cc::invalid_request("title 含控制字符"));
    }
    Ok(())
}

fn send_permission(raw: Option<&str>) -> ApiResult<crate::propose::AgentPermission> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(crate::propose::AgentPermission::Read),
        Some(value) => match value.to_ascii_lowercase().as_str() {
            "read" | "readonly" => Ok(crate::propose::AgentPermission::Read),
            "plan" => Ok(crate::propose::AgentPermission::Plan),
            // Devices can never obtain bypass; dangerous operations need a
            // fresh human reauthentication in the browser.
            "bypass" | "full" => Err(cc::device_scope_denied()),
            other => Err(cc::invalid_request(format!(
                "permission 只接受 read/plan，收到 `{other}`"
            ))),
        },
    }
}

/// Send accepts 1..=4 distinct attachment ids. Create-session has no session
/// to bind owner/bot/session yet, so it rejects any attachment explicitly.
fn validate_send_attachments(raw: Option<&Vec<String>>) -> ApiResult<Vec<String>> {
    let Some(items) = raw else {
        return Ok(Vec::new());
    };
    if items.len() > ca::MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(cc::invalid_request("attachments 最多 4 个"));
    }
    let mut seen = std::collections::HashSet::new();
    for id in items {
        if id.len() > 120
            || !id.starts_with("att_")
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(cc::invalid_request("attachment id 非法"));
        }
        if !seen.insert(id.clone()) {
            return Err(cc::invalid_request("attachments 不能重复"));
        }
    }
    Ok(items.clone())
}

fn reject_create_attachments(raw: Option<&Vec<String>>) -> ApiResult<()> {
    match raw {
        None => Ok(()),
        Some(items) if items.is_empty() => Ok(()),
        Some(_) => Err(cc::invalid_request(
            "创建会话不能携带附件；请先创建会话，再上传并发送附件",
        )),
    }
}

fn request_fingerprint(
    content: &TextContent,
    client_message_id: &str,
    permission: &str,
    title: Option<&str>,
    attachments: &[(String, String)],
) -> String {
    let attachment_refs: Vec<Value> = attachments
        .iter()
        .map(|(id, sha256)| json!({ "id": id, "sha256": sha256 }))
        .collect();
    let mut canonical = json!({
        "content": { "type": "text", "text": content.text },
        "client_message_id": client_message_id,
        "permission": permission,
        "attachments": attachment_refs,
    });
    if let Some(title) = title {
        canonical["title"] = json!(title);
    }
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    format!("{:x}", Sha256::digest(bytes))
}

fn json_with_status(status: StatusCode, body: Value, replayed: bool) -> Response {
    let mut resp = Json(body).into_response();
    *resp.status_mut() = status;
    if replayed {
        resp.headers_mut().insert(
            HeaderName::from_static("idempotency-replayed"),
            HeaderValue::from_static("true"),
        );
    }
    resp
}

pub async fn bots_list(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    headers: HeaderMap,
    Query(query): Query<BotListQuery>,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    let limit = page_limit(query.limit.as_deref(), DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT)?;
    let cursor = query.cursor.as_deref().map(decode_cursor).transpose()?;
    let mut rows = state
        .db
        .list_client_bots_page(device.user_id, limit + 1, cursor)
        .map_err(cc::internal_error)?;
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next_cursor = if has_more {
        rows.last().map(|b| encode_cursor(b.updated_at, &b.id))
    } else {
        None
    };
    Ok(Json(json!({
        "items": rows.iter().map(bot_view).collect::<Vec<_>>(),
        "next_cursor": next_cursor,
    })))
}

pub async fn bot_detail(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(bot_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    let bot = owned_bot_v1(&state, &device, &bot_id)?;
    Ok(Json(json!({ "item": bot_view(&bot) })))
}

pub async fn sessions_list(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(bot_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<SessionListQuery>,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    owned_bot_v1(&state, &device, &bot_id)?;
    let limit = page_limit(query.limit.as_deref(), DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT)?;
    let cursor = query.cursor.as_deref().map(decode_cursor).transpose()?;
    let mut rows =
        state
            .db
            .list_client_sessions_page(device.user_id, &bot_id, limit + 1, cursor)?;
    let has_more = rows.len() > limit;
    if has_more {
        rows.truncate(limit);
    }
    let next_cursor = if has_more {
        rows.last().map(|s| encode_cursor(s.updated_at, &s.id))
    } else {
        None
    };
    Ok(Json(json!({
        "items": rows.iter().map(session_view).collect::<Vec<_>>(),
        "next_cursor": next_cursor,
    })))
}

pub async fn create_session(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(bot_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let request: CreateSessionRequest = cc::parse_json(&body)?;
    validate_text(&request.content)?;
    validate_client_message_id(&request.client_message_id)?;
    reject_create_attachments(request.attachments.as_ref())?;
    if let Some(title) = &request.title {
        validate_title(title)?;
    }
    let key = idempotency_key(&headers)?;
    let permission = send_permission(request.permission.as_deref())?;
    owned_bot_v1(&state, &device, &bot_id)?;
    let fingerprint = request_fingerprint(
        &request.content,
        &request.client_message_id,
        permission.as_str(),
        request.title.as_deref(),
        &[],
    );
    let req = NewClientRunRequest {
        user_id: device.user_id,
        bot_id: &bot_id,
        session_id: None,
        title: request.title.as_deref(),
        content: &request.content.text,
        client_message_id: &request.client_message_id,
        permission: permission.as_str(),
        idempotency_key: &key,
        request_fingerprint: &fingerprint,
        device_id: Some(&device.device_id),
        attachments: &[],
        now: now(),
    };
    // Admission shares `bot_chat_gate` with Bot management and the Web
    // session path; the DB transaction still re-checks ownership.
    let outcome = {
        let _gate = state.bot_chat_gate.clone().lock_owned().await;
        state
            .db
            .create_client_session_run(&req)
            .map_err(cc::internal_error)?
    };
    match outcome {
        ClientCreateSessionOutcome::Created {
            session,
            run,
            message_id,
            replayed,
            ..
        } => {
            // 会话电脑属于会话本身：重放也要确保它存在（幂等），首次创建
            // 则在派生 worker 之前完成启动与工具发现。失败不阻断。
            if let Err(error) = state
                .computers
                .ensure_session_computer_async(device.user_id, &bot_id, &session.id, &session.title)
                .await
            {
                tracing::warn!(
                    session_id = %session.id,
                    error = %error.message(),
                    "会话云电脑准备失败，对话继续"
                );
            }
            if !replayed {
                crate::client_runs::spawn(state.clone(), run.id.clone());
                state.client_event_notify.notify_waiters();
            }
            Ok(json_with_status(
                StatusCode::CREATED,
                json!({
                    "item": {
                        "session": session_view(&session),
                        "message_id": message_id,
                        "run_id": run.id,
                        "status": "queued",
                    }
                }),
                replayed,
            ))
        }
        ClientCreateSessionOutcome::IdempotencyConflict => Err(cc::idempotency_key_reused()),
        ClientCreateSessionOutcome::NotFound => Err(cc::not_found()),
    }
}

pub async fn session_detail(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    let session = state
        .db
        .get_client_session_summary(device.user_id, &session_id)
        .map_err(cc::internal_error)?
        .ok_or_else(cc::not_found)?;
    Ok(Json(json!({ "item": session_view(&session) })))
}

pub async fn session_messages(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<MessageListQuery>,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    let after_seq = parse_seq(query.after_seq.as_deref(), "invalid_cursor")?;
    let limit = page_limit(
        query.limit.as_deref(),
        DEFAULT_LIST_LIMIT,
        MAX_MESSAGE_LIMIT,
    )?;
    state
        .db
        .get_client_session_summary(device.user_id, &session_id)
        .map_err(cc::internal_error)?
        .ok_or_else(cc::not_found)?;
    let items = state
        .db
        .list_client_messages_page(device.user_id, &session_id, after_seq, limit)
        .map_err(cc::internal_error)?;
    let next_after_seq = items.last().map(|m| m.seq).unwrap_or(after_seq);
    Ok(Json(json!({
        "items": items.iter().map(message_view).collect::<Vec<_>>(),
        "next_after_seq": next_after_seq.to_string(),
    })))
}

pub async fn send_message(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path((bot_id, session_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let request: SendMessageRequest = cc::parse_json(&body)?;
    validate_text(&request.content)?;
    validate_client_message_id(&request.client_message_id)?;
    let attachment_ids = validate_send_attachments(request.attachments.as_ref())?;
    let key = idempotency_key(&headers)?;
    let permission = send_permission(request.permission.as_deref())?;
    owned_bot_v1(&state, &device, &bot_id)?;
    let attachment_refs = if attachment_ids.is_empty() {
        Vec::new()
    } else {
        state
            .db
            .client_attachment_refs(device.user_id, &bot_id, &session_id, &attachment_ids)
            .map_err(cc::internal_error)?
            .ok_or_else(cc::not_found)?
    };
    let fingerprint = request_fingerprint(
        &request.content,
        &request.client_message_id,
        permission.as_str(),
        None,
        &attachment_refs,
    );
    let req = NewClientRunRequest {
        user_id: device.user_id,
        bot_id: &bot_id,
        session_id: Some(&session_id),
        title: None,
        content: &request.content.text,
        client_message_id: &request.client_message_id,
        permission: permission.as_str(),
        idempotency_key: &key,
        request_fingerprint: &fingerprint,
        device_id: Some(&device.device_id),
        attachments: &attachment_ids,
        now: now(),
    };
    let outcome = {
        let _gate = state.bot_chat_gate.clone().lock_owned().await;
        state
            .db
            .send_client_message_run(&req)
            .map_err(cc::internal_error)?
    };
    match outcome {
        ClientSendOutcome::Created {
            run,
            session_seq,
            replayed,
        } => {
            // 旧会话在下次发送时补建电脑；已有则只确保运行。失败不阻断。
            let title = state
                .db
                .get_client_session_summary(device.user_id, &session_id)
                .ok()
                .flatten()
                .map(|session| session.title)
                .unwrap_or_default();
            if let Err(error) = state
                .computers
                .ensure_session_computer_async(device.user_id, &bot_id, &session_id, &title)
                .await
            {
                tracing::warn!(
                    session_id = %session_id,
                    error = %error.message(),
                    "会话云电脑准备失败，对话继续"
                );
            }
            if !replayed {
                crate::client_runs::spawn(state.clone(), run.id.clone());
                state.client_event_notify.notify_waiters();
            }
            Ok(json_with_status(
                StatusCode::ACCEPTED,
                json!({
                    "item": {
                        "message_id": run.message_id,
                        "run_id": run.id,
                        "client_message_id": run.client_message_id,
                        "status": "queued",
                        "session_seq": session_seq.to_string(),
                    }
                }),
                replayed,
            ))
        }
        ClientSendOutcome::IdempotencyConflict => Err(cc::idempotency_key_reused()),
        ClientSendOutcome::ClientMessageConflict => Err(cc::client_message_id_reused()),
        ClientSendOutcome::SessionRunActive { active_run_id } => Ok(cc::json_response(
            StatusCode::CONFLICT,
            cc::session_run_active(&active_run_id),
        )),
        ClientSendOutcome::AttachmentNotFound => Err(cc::not_found()),
        ClientSendOutcome::AttachmentNotReady => Err(cc::attachment_not_ready()),
        ClientSendOutcome::NotFound => Err(cc::not_found()),
    }
}

pub async fn run_detail(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    let run = state
        .db
        .get_client_run(device.user_id, &run_id)
        .map_err(cc::internal_error)?;
    let Some(run) = run else {
        if state
            .db
            .client_run_expired(device.user_id, &run_id)
            .map_err(cc::internal_error)?
        {
            return Err(cc::run_expired());
        }
        return Err(cc::not_found());
    };
    Ok(Json(json!({ "item": run_view(&run) })))
}

pub async fn run_snapshot(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    cc::require_client_version(&headers)?;
    match state
        .db
        .client_run_snapshot(device.user_id, &run_id)
        .map_err(cc::internal_error)?
    {
        zaobot_core::db::ClientSnapshotOutcome::Found(snapshot) => Ok(Json(json!({
            "item": {
                "run": run_view(&snapshot.run),
                "messages": snapshot.messages.iter().map(message_view).collect::<Vec<_>>(),
                "last_event_seq": snapshot.last_event_seq.to_string(),
                "oldest_available_seq": snapshot.oldest_event_seq.to_string(),
                "resync_required": false,
            }
        }))),
        zaobot_core::db::ClientSnapshotOutcome::NotFound => Err(cc::not_found()),
        zaobot_core::db::ClientSnapshotOutcome::Expired => Err(cc::snapshot_expired()),
    }
}

pub async fn run_events(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<EventListQuery>,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let after = parse_seq(query.after.as_deref(), "invalid_cursor")?;
    let limit = page_limit(query.limit.as_deref(), 100, MAX_EVENT_LIMIT)?;
    match state
        .db
        .client_run_events_page(device.user_id, &run_id, after, limit)
        .map_err(cc::internal_error)?
    {
        ClientEventsOutcome::Page(page) => Ok(Json(json!({
            "items": page.events.iter().map(event_view).collect::<Vec<_>>(),
            "next_after": page.next_after.to_string(),
            "has_more": page.has_more,
            "resync_required": false,
        }))
        .into_response()),
        ClientEventsOutcome::CursorAhead { .. } => Err(cc::cursor_ahead()),
        ClientEventsOutcome::CursorExpired { oldest_event_seq } => Ok(cc::json_response(
            StatusCode::GONE,
            cc::cursor_expired(oldest_event_seq, &format!("/api/v1/runs/{run_id}/snapshot")),
        )),
        ClientEventsOutcome::RunExpired => Err(cc::run_expired()),
        ClientEventsOutcome::NotFound => Err(cc::not_found()),
    }
}

/// ZAO-03C resumable SSE. Cursor/version/ownership errors are ordinary JSON;
/// once the stream starts, failures are `event: error` frames and close.
pub async fn run_events_stream(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<StreamQuery>,
) -> ApiResult<Response> {
    client_sse::handle_stream(state, device, run_id, headers, query.after).await
}

pub async fn cancel_run(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(run_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let request: CancelRequest = if body.is_empty() {
        CancelRequest::default()
    } else {
        cc::parse_json(&body)?
    };
    if let Some(reason) = &request.reason {
        if reason.chars().count() > 200
            || reason
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
        {
            return Err(cc::invalid_request(
                "reason 最多 200 个字符且不能含控制字符",
            ));
        }
    }
    match state
        .db
        .request_client_run_cancel(device.user_id, &run_id, request.reason.as_deref())
        .map_err(cc::internal_error)?
    {
        zaobot_core::db::ClientCancelOutcome::Requested(_)
        | zaobot_core::db::ClientCancelOutcome::AlreadyRequested(_) => {
            if let Some(sender) = state
                .client_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&run_id)
            {
                let _ = sender.send(true);
            }
            state.client_event_notify.notify_waiters();
            Ok(cc::json_response(
                StatusCode::ACCEPTED,
                json!({ "item": { "run_id": run_id, "status": "cancel_requested" } }),
            ))
        }
        zaobot_core::db::ClientCancelOutcome::Terminal(run) => Ok(cc::json_response(
            StatusCode::OK,
            json!({ "item": run_view(&run) }),
        )),
        zaobot_core::db::ClientCancelOutcome::NotFound => Err(cc::not_found()),
    }
}

/// `DELETE /api/v1/sessions/{session_id}`. The persistent active-run lock and
/// `bot_chat_gate` are checked before deleting; CASCADE must never silently
/// drop a lock and bypass the 409.
pub async fn delete_session(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    ClientIp(ip): ClientIp,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    // The FK cascade removes the computer row together with the session; keep
    // a snapshot so its runtime and automatic connector can be cleaned up.
    let session_computer = state
        .db
        .get_computer_by_session(device.user_id, &session_id)
        .map_err(cc::internal_error)?;
    match state
        .db
        .delete_client_session(device.user_id, &session_id)
        .map_err(cc::internal_error)?
    {
        zaobot_core::db::ClientDeleteSessionOutcome::Deleted => {
            if let Some(computer) = session_computer {
                state.computers.cleanup_session_computer(&computer).await;
            }
            audit_best_effort(
                &state,
                device.user_id,
                &device.username,
                &ip,
                "client_session_deleted",
                &format!("session={session_id} via=device:{}", device.device_id),
            );
            Ok(cc::json_response(StatusCode::OK, json!({ "ok": true })))
        }
        zaobot_core::db::ClientDeleteSessionOutcome::Active { active_run_id } => {
            Ok(cc::json_response(
                StatusCode::CONFLICT,
                cc::session_chat_active(Some(&active_run_id)),
            ))
        }
        zaobot_core::db::ClientDeleteSessionOutcome::NotFound => Err(cc::not_found()),
    }
}

/// `POST /api/v1/bots/{bot_id}/sessions/{session_id}/attachments`.
/// Metadata only; bytes go to `PUT /attachments/{id}/content` within 24h.
pub async fn create_attachment(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path((bot_id, session_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let request: ApplyAttachmentRequest = cc::parse_json(&body)?;
    let filename = request.filename.trim();
    if !ca::valid_filename(filename) {
        return Err(cc::invalid_request(
            "filename 必须是 1..120 个字符，不能含路径分隔符或控制字符",
        ));
    }
    let mime = ca::normalize_mime(&request.content_type)
        .ok_or_else(|| cc::invalid_request("不支持的附件类型"))?;
    if request.size_bytes <= 0 || request.size_bytes > ca::MAX_ATTACHMENT_BYTES {
        return Err(cc::attachment_too_large());
    }
    if !ca::valid_sha256(&request.sha256) {
        return Err(cc::invalid_request("sha256 必须是 64 位小写十六进制"));
    }
    let _bot = owned_bot_v1(&state, &device, &bot_id)?;
    let session = state
        .db
        .get_client_session_summary(device.user_id, &session_id)
        .map_err(cc::internal_error)?
        .filter(|session| session.bot_id == bot_id)
        .ok_or_else(cc::not_found)?;
    let object_path = ca::object_relative_path(&session.id, &zaobot_core::auth::generate_token());
    match state
        .db
        .create_client_attachment(
            device.user_id,
            &bot_id,
            &session_id,
            filename,
            mime,
            request.size_bytes,
            &request.sha256,
            &object_path,
            now(),
        )
        .map_err(cc::internal_error)?
    {
        zaobot_core::db::ClientAttachmentApplyOutcome::Created(row) => Ok(cc::json_response(
            StatusCode::CREATED,
            json!({
                "item": {
                    "id": row.id,
                    "filename": row.filename,
                    "content_type": row.mime,
                    "size_bytes": row.size_bytes,
                    "sha256": row.sha256,
                    "status": row.status,
                    "expires_at": row.expires_at,
                    "upload_url": format!("/api/v1/attachments/{}/content", row.id),
                }
            }),
        )),
        zaobot_core::db::ClientAttachmentApplyOutcome::NotFound => Err(cc::not_found()),
    }
}

fn attachment_view(row: &zaobot_core::db::ClientAttachmentRow) -> Value {
    json!({
        "id": row.id,
        "filename": row.filename,
        "content_type": row.mime,
        "size_bytes": row.size_bytes,
        "sha256": row.sha256,
        "status": row.status,
        "message_id": row.message_id,
        "created_at": row.created_at,
        "expires_at": row.expires_at,
        "ready_at": row.ready_at,
    })
}

/// `PUT /api/v1/attachments/{id}/content`. Streams to a temp file under the
/// server-generated object path, enforces the 10 MiB cap while reading,
/// verifies declared size + SHA-256 + magic, then atomically marks ready.
pub async fn upload_attachment(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(attachment_id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;

    let row = state
        .db
        .get_client_attachment(device.user_id, &attachment_id)
        .map_err(cc::internal_error)?
        .ok_or_else(cc::not_found)?;
    if row.status == "deleted" {
        return Err(cc::not_found());
    }
    let declared_mime = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(ca::normalize_mime);
    if declared_mime != Some(row.mime.as_str()) {
        return Err(cc::attachment_type_mismatch());
    }
    let declared_hash = headers
        .get("x-zao-content-sha256")
        .and_then(|v| v.to_str().ok())
        .filter(|v| ca::valid_sha256(v))
        .ok_or_else(|| cc::invalid_request("缺少或非法的 X-ZAO-Content-SHA256"))?;
    if declared_hash != row.sha256 {
        return Err(cc::attachment_hash_mismatch());
    }
    if let Some(length) = headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        && length > ca::MAX_ATTACHMENT_BYTES
    {
        return Err(cc::attachment_too_large());
    }

    if row.status == "ready" {
        // Lost-response retry: the same declared object is already stored.
        return Ok(cc::json_response(
            StatusCode::OK,
            json!({ "item": attachment_view(&row) }),
        ));
    }
    if row.expires_at.is_some_and(|expires| expires <= now()) {
        let _ = state.db.expire_client_attachments(now());
        return Err(cc::attachment_not_ready());
    }

    let final_path = ca::safe_object_path(&state.cfg.data_dir, &row.object_path)
        .ok_or_else(|| cc::internal_error("附件对象路径非法"))?;
    let parent = final_path
        .parent()
        .ok_or_else(|| cc::internal_error("附件目录非法"))?;
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(cc::internal_error)?;
    let temp_path =
        final_path.with_extension(format!("part-{}", zaobot_core::auth::generate_token()));
    let mut file = tokio::fs::File::create(&temp_path)
        .await
        .map_err(cc::internal_error)?;
    let mut digest = Sha256::new();
    let mut total: i64 = 0;
    let mut prefix = Vec::with_capacity(16);
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(chunk) => chunk,
            Err(_) => {
                let _ = tokio::fs::remove_file(&temp_path).await;
                return Err(cc::attachment_too_large());
            }
        };
        total += chunk.len() as i64;
        if total > ca::MAX_ATTACHMENT_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(cc::attachment_too_large());
        }
        if prefix.len() < 16 {
            let take = (16 - prefix.len()).min(chunk.len());
            prefix.extend_from_slice(&chunk[..take]);
        }
        digest.update(&chunk);
        if let Err(err) = file.write_all(&chunk).await {
            drop(file);
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(cc::internal_error(err));
        }
    }
    if let Err(err) = file.flush().await {
        drop(file);
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(cc::internal_error(err));
    }
    drop(file);

    if total == 0 {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(cc::invalid_request("附件内容不能为空"));
    }
    if total != row.size_bytes {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(cc::invalid_request("附件实际大小与 size_bytes 不符"));
    }
    let actual_hash = format!("{:x}", digest.finalize());
    if actual_hash != row.sha256 {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(cc::attachment_hash_mismatch());
    }
    if !ca::magic_matches(&row.mime, &prefix) {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(cc::attachment_type_mismatch());
    }
    if row.mime == "text/plain" {
        let bytes = tokio::fs::read(&temp_path)
            .await
            .map_err(cc::internal_error)?;
        if std::str::from_utf8(&bytes).is_err() || bytes.contains(&0) {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(cc::attachment_type_mismatch());
        }
    }
    let _ = tokio::fs::remove_file(&final_path).await;
    if let Err(err) = tokio::fs::rename(&temp_path, &final_path).await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        return Err(cc::internal_error(err));
    }
    match state
        .db
        .mark_client_attachment_ready(device.user_id, &attachment_id, total, &actual_hash, now())
        .map_err(cc::internal_error)?
    {
        zaobot_core::db::ClientAttachmentReadyOutcome::Ready(row) => Ok(cc::json_response(
            StatusCode::OK,
            json!({ "item": attachment_view(&row) }),
        )),
        zaobot_core::db::ClientAttachmentReadyOutcome::NotFound => {
            let _ = tokio::fs::remove_file(&final_path).await;
            Err(cc::not_found())
        }
        zaobot_core::db::ClientAttachmentReadyOutcome::NotReady => {
            // A concurrent upload may have won the pending->ready transition
            // with identical verified bytes; never delete the shared object.
            Err(cc::attachment_not_ready())
        }
    }
}

/// `GET /api/v1/attachments/{id}`. Ownership and `ready` are rechecked on
/// every request; deleted/cascaded rows are indistinguishable from unknown.
pub async fn download_attachment(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(attachment_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    let row = state
        .db
        .get_client_attachment(device.user_id, &attachment_id)
        .map_err(cc::internal_error)?
        .filter(|row| row.status == "ready")
        .ok_or_else(cc::not_found)?;
    let path =
        ca::safe_object_path(&state.cfg.data_dir, &row.object_path).ok_or_else(cc::not_found)?;
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| cc::not_found())?;
    let body = Body::from_stream(tokio_util::io::ReaderStream::new(file));
    let mut response = Response::new(body);
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_str(&row.mime).map_err(|_| cc::internal_error("MIME 编码失败"))?,
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_LENGTH,
        HeaderValue::from_str(&row.size_bytes.to_string())
            .map_err(|_| cc::internal_error("长度编码失败"))?,
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&ca::content_disposition(&row.filename))
            .map_err(|_| cc::internal_error("文件名编码失败"))?,
    );
    response.headers_mut().insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

/// `DELETE /api/v1/attachments/{id}`. Referenced attachments return 409; the
/// tombstone closes access immediately and the outbox reclaims bytes later.
pub async fn delete_attachment(
    State(state): State<AppState>,
    V1Authn(device): V1Authn,
    Path(attachment_id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    cc::require_client_version(&headers)?;
    match state
        .db
        .delete_client_attachment(device.user_id, &attachment_id, now())
        .map_err(cc::internal_error)?
    {
        zaobot_core::db::ClientAttachmentDeleteOutcome::Deleted => {
            Ok(cc::json_response(StatusCode::OK, json!({ "ok": true })))
        }
        zaobot_core::db::ClientAttachmentDeleteOutcome::NotFound => Err(cc::not_found()),
        zaobot_core::db::ClientAttachmentDeleteOutcome::InUse => Err(cc::attachment_in_use()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_contract::MIN_CLIENT_VERSION;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use serde_json::Value;
    use tower::ServiceExt;
    use zaobot_core::Db;
    use zaobot_core::auth::hash_password;

    const INSTALL: &str = "9f8e7d6c-5b4a-3210-9f8e-7d6c5b4a3210";

    fn v1_state(name: &str) -> (AppState, Db) {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        (AppState::for_test(cfg, db.clone()), db)
    }

    async fn json_body(resp: Response) -> Value {
        let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn request(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Response {
        let body = body.map(|b| Body::from(b.to_string())).unwrap_or_default();
        request_body(app, method, uri, headers, body).await
    }

    async fn request_body(
        app: &Router,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Body,
    ) -> Response {
        let mut builder = Request::builder().method(method).uri(uri);
        for (k, v) in headers {
            builder = builder.header(*k, *v);
        }
        app.clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn login_cookie(app: &Router, password: &str) -> String {
        let resp = request(
            app,
            "POST",
            "/api/auth/login",
            &[("content-type", "application/json")],
            Some(&format!(
                "{{\"username\":\"admin\",\"password\":\"{}\"}}",
                password
            )),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    fn install_for(tag: &str) -> String {
        let hash = zaobot_core::auth::hash_token(tag);
        format!("00000000-0000-4000-8000-{}", &hash[..12])
    }

    fn seed_device(db: &Db, uid: i64, tag: &str) -> (String, String, String) {
        let pairing_id = format!("pair_{tag}");
        let code = format!("code-{tag}");
        let secret = "claim-secret-value";
        let base = zaobot_playbook::time::now_secs();
        let install = install_for(tag);
        db.create_client_pairing(
            &pairing_id,
            uid,
            "Mac",
            &zaobot_core::auth::hash_token(&code),
            base,
            base + 600,
        )
        .unwrap();
        let claimed = db
            .claim_client_pairing(
                &pairing_id,
                &zaobot_core::auth::hash_token(&code),
                base + 1,
                "127.0.0.1",
                &format!("dev_{tag}"),
                &zaobot_core::auth::hash_token(secret),
                &install,
                &[7u8; 32],
                "Mac",
                "desktop",
                "1.0.0",
                "sha256:test",
            )
            .unwrap();
        assert!(matches!(claimed, ClientPairingClaimOutcome::Claimed(_)));
        db.approve_client_pairing(uid, &pairing_id, base + 2, "challenge-1", base + 302)
            .unwrap();
        let (access, access_hash) = da::generate_device_token(da::ACCESS_TOKEN_PREFIX);
        let (refresh, refresh_hash) = da::generate_device_token(da::REFRESH_TOKEN_PREFIX);
        let access_row = NewClientDeviceToken {
            id: da::token_id(),
            token_hash: access_hash,
            kind: "access".into(),
            scopes_json: scopes_json(),
            issued_at: base + 3,
            expires_at: base + 3 + ACCESS_TTL_SECS,
        };
        let refresh_row = NewClientDeviceToken {
            id: da::token_id(),
            token_hash: refresh_hash,
            kind: "refresh".into(),
            scopes_json: scopes_json(),
            issued_at: base + 3,
            expires_at: base + 3 + da::REFRESH_TTL_SECS,
        };
        let outcome = db
            .exchange_client_pairing(
                &pairing_id,
                &zaobot_core::auth::hash_token(secret),
                "challenge-1",
                base + 3,
                "127.0.0.1",
                &da::family_id(),
                &access_row,
                &refresh_row,
                |_, _| true,
            )
            .unwrap();
        let ClientPairingExchangeOutcome::Exchanged { device_id } = outcome else {
            panic!("seed exchange 失败：{outcome:?}");
        };
        (access, refresh, device_id)
    }

    fn api_key(db: &Db, uid: i64) -> String {
        let key = crate::api_keys::generate_key();
        let scopes = vec!["read".to_string()];
        db.insert_api_key(
            &key.id,
            "ops",
            &key.prefix,
            &key.token_hash,
            &scopes,
            1_000,
            uid,
            "admin",
            None,
        )
        .unwrap();
        key.token
    }

    #[tokio::test]
    async fn v1_unregistered_paths_are_json_404_not_spa() {
        let (state, _db) = v1_state("v1_404");
        let app = crate::build_router(state);
        for (method, uri) in [
            ("GET", "/api/v1/nope"),
            ("POST", "/api/v1/sessions"),
            ("GET", "/api/v1/runs/x/unknown"),
            ("GET", "/api/v1/bots/x/unknown"),
        ] {
            let resp = request(&app, method, uri, &[], None).await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{method} {uri}");
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok()),
                Some("application/json"),
                "{method} {uri} 不能落 SPA"
            );
            assert_eq!(
                resp.headers()
                    .get(axum::http::header::CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            let body = json_body(resp).await;
            assert_eq!(body["code"], "api_version_not_supported", "{body}");
        }
    }

    #[tokio::test]
    async fn v1_openapi_is_public_and_no_store() {
        let (state, _db) = v1_state("v1_openapi");
        let app = crate::build_router(state);
        let resp = request(&app, "GET", "/api/v1/openapi.json", &[], None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let doc = json_body(resp).await;
        assert_eq!(doc["openapi"], "3.1.0");
        assert!(doc["paths"]["/api/v1/device/pairings/{pairing_id}/claim"].is_object());
        assert!(doc["paths"].get("/api/v1/bots").is_some());
        assert!(doc["paths"].get("/api/v1/runs/{run_id}/events").is_some());
        assert!(
            doc["paths"]
                .get("/api/v1/runs/{run_id}/events/stream")
                .is_some()
        );
        assert!(
            doc["paths"]
                .get("/api/v1/attachments/{attachment_id}")
                .is_some()
        );
        assert!(
            doc["paths"]
                .get("/api/v1/bots/{bot_id}/sessions/{session_id}/attachments")
                .is_some()
        );
        assert!(doc["paths"]["/api/v1/sessions/{session_id}"]["delete"].is_object());
    }

    #[tokio::test]
    async fn v1_device_authentication_rejects_cookie_api_key_and_refresh() {
        let (state, db) = v1_state("v1_auth");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let (access, refresh, _device) = seed_device(&db, uid, "auth");
        let key = api_key(&db, uid);
        let app = crate::build_router(state);
        let cookie = login_cookie(&app, "Admin-12345").await;
        let version = ("x-zao-client-version", MIN_CLIENT_VERSION);

        let resp = request(
            &app,
            "GET",
            "/api/v1/capabilities",
            &[("authorization", &format!("Bearer {access}")), version],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        let features = body["item"]["features"].as_array().unwrap();
        assert!(features.iter().any(|f| f == "devices.refresh"));
        assert!(features.iter().any(|f| f == "devices.revoke"));
        assert!(features.iter().any(|f| f == "bots.read"));
        assert!(features.iter().any(|f| f == "events.replay"));
        assert!(features.iter().any(|f| f == "events.sse"));
        assert!(features.iter().any(|f| f == "attachments.reference_only"));
        assert!(!features.iter().any(|f| f == "attachments.multimodal"));
        let event_types = body["item"]["event_types"].as_array().unwrap();
        assert!(event_types.iter().any(|e| e == "run.queued"));
        assert!(event_types.iter().any(|e| e == "run.interrupted"));
        assert!(event_types.iter().any(|e| e == "message.delta_gap"));
        assert!(event_types.iter().any(|e| e == "run.resync_required"));

        // Implemented v1 routes now authenticate before returning JSON errors.
        let resp = request(&app, "GET", "/api/v1/bots", &[version], None).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 无认证 / 只有 cookie / API Key / refresh 当 access。
        let cases: Vec<(Vec<(String, String)>, &str)> = vec![
            (vec![], "device_credentials_required"),
            (
                vec![("cookie".into(), cookie.clone())],
                "device_credentials_required",
            ),
            (
                vec![("authorization".into(), format!("Bearer {key}"))],
                "credential_type_not_allowed",
            ),
            (
                vec![("x-api-key".into(), key.clone())],
                "credential_type_not_allowed",
            ),
            (
                vec![("authorization".into(), format!("Bearer {refresh}"))],
                "credential_type_not_allowed",
            ),
        ];
        for (case, expected) in cases {
            let mut all: Vec<(&str, &str)> =
                case.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            all.push(version);
            let resp = request(&app, "GET", "/api/v1/capabilities", &all, None).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{case:?}");
            let body = json_body(resp).await;
            assert_eq!(body["code"], expected, "{body}");
        }

        // 低于最低版本 / 完全不带版本头。
        for version_headers in [
            vec![
                ("authorization", format!("Bearer {access}")),
                ("x-zao-client-version", "0.9.0".to_string()),
            ],
            vec![("authorization", format!("Bearer {access}"))],
        ] {
            let headers: Vec<(&str, &str)> = version_headers
                .iter()
                .map(|(k, v)| (*k, v.as_str()))
                .collect();
            let resp = request(&app, "GET", "/api/v1/capabilities", &headers, None).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
            assert_eq!(json_body(resp).await["code"], "client_upgrade_required");
        }

        // 撤销后下一次请求 403 device_revoked。
        db.revoke_client_device(uid, "dev_auth", 2_000, "user_revoked")
            .unwrap();
        let resp = request(
            &app,
            "GET",
            "/api/v1/capabilities",
            &[("authorization", &format!("Bearer {access}")), version],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json_body(resp).await["code"], "device_revoked");
    }

    #[tokio::test]
    async fn v1_browser_management_rejects_bearer_and_api_key_without_fallback() {
        let (state, db) = v1_state("v1_browser_auth");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let (access, _refresh, _device) = seed_device(&db, uid, "browser");
        let key = api_key(&db, uid);
        let app = crate::build_router(state);
        let cookie = login_cookie(&app, "Admin-12345").await;

        for extra in [
            vec![("authorization", format!("Bearer {key}"))],
            vec![("x-api-key", key.clone())],
            vec![("authorization", format!("Bearer {access}"))],
        ] {
            let mut headers = extra.clone();
            headers.push(("cookie", cookie.clone()));
            let resp = request(
                &app,
                "POST",
                "/api/v1/device/pairings",
                &headers
                    .iter()
                    .map(|(k, v)| (*k, v.as_str()))
                    .collect::<Vec<_>>(),
                Some("{\"name\":\"Mac\"}"),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{extra:?}");
            assert_eq!(json_body(resp).await["code"], "credential_type_not_allowed");
        }

        // 只有 cookie 才允许。
        let resp = request(
            &app,
            "POST",
            "/api/v1/device/pairings",
            &[
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            Some("{\"name\":\"办公 Mac\"}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body = json_body(resp).await;
        assert!(body["item"]["code"].as_str().unwrap().len() == 43);
        assert_eq!(body["item"]["poll_after_seconds"], 2);

        // 设备管理列表只接受 cookie；跨用户删除返回 404。
        let resp = request(
            &app,
            "GET",
            "/api/v1/devices",
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = json_body(resp).await;
        assert_eq!(body["items"].as_array().unwrap().len(), 1);

        let other = db.create_user("other", "h", false).unwrap();
        let (_oaccess, _orefresh, other_dev) = seed_device(&db, other, "otherdev");
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/devices/{other_dev}"),
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(resp).await["code"], "not_found");
    }

    #[tokio::test]
    async fn v1_pairing_claim_status_and_exchange_are_fail_closed() {
        let (state, db) = v1_state("v1_pairing");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let app = crate::build_router(state);
        let cookie = login_cookie(&app, "Admin-12345").await;
        let created = request(
            &app,
            "POST",
            "/api/v1/device/pairings",
            &[
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            Some("{\"name\":\"Mac\"}"),
        )
        .await;
        let created = json_body(created).await;
        let pairing_id = created["item"]["pairing_id"].as_str().unwrap().to_string();
        let code = created["item"]["code"].as_str().unwrap().to_string();

        // 错误公钥：弱格式直接 400，不创建 device。
        let bad_claim = format!(
            "{{\"code\":{code:?},\"install_id\":{INSTALL:?},\"public_key\":\"AAAA\",\"device_name\":\"Mac\",\"platform\":\"desktop\",\"client_version\":\"1.0.0\"}}"
        );
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/device/pairings/{pairing_id}/claim"),
            &[("content-type", "application/json")],
            Some(&bad_claim),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "invalid_request");
        assert!(db.list_client_devices(uid).unwrap().is_empty());

        // 错误配对码：统一 pairing_invalid，不产生 device。
        let public_key = da::b64url(&[7u8; 32]);
        let wrong_code = format!(
            "{{\"code\":\"{}\",\"install_id\":{INSTALL:?},\"public_key\":{public_key:?},\"device_name\":\"Mac\",\"platform\":\"desktop\",\"client_version\":\"1.0.0\"}}",
            da::generate_secret()
        );
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/device/pairings/{pairing_id}/claim"),
            &[("content-type", "application/json")],
            Some(&wrong_code),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "pairing_invalid");
        assert!(db.list_client_devices(uid).unwrap().is_empty());

        // 正确 claim：secret 只在响应头，JSON 不含。
        let claim_body = format!(
            "{{\"code\":{code:?},\"install_id\":{INSTALL:?},\"public_key\":{public_key:?},\"device_name\":\"Mac\",\"platform\":\"desktop\",\"client_version\":\"1.0.0\"}}"
        );
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/device/pairings/{pairing_id}/claim"),
            &[("content-type", "application/json")],
            Some(&claim_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let secret = resp
            .headers()
            .get(CLAIM_SECRET_HEADER)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(
            resp.headers()
                .get(ACCESS_CONTROL_EXPOSE_HEADERS)
                .and_then(|v| v.to_str().ok()),
            Some("X-ZAO-Claim-Secret")
        );
        let claim_json = json_body(resp).await;
        assert!(!claim_json.to_string().contains(&secret));
        assert_eq!(claim_json["item"]["status"], "pending");

        // status 缺 secret / 错 secret 都不返回状态。
        for headers in [vec![], vec![(CLAIM_SECRET_HEADER, "wrong-secret")]] {
            let resp = request(
                &app,
                "GET",
                &format!("/api/v1/device/pairings/{pairing_id}"),
                &headers,
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
            assert_eq!(json_body(resp).await["code"], "pairing_invalid");
        }

        // 未批准 exchange 失败。
        let exchange_body = "{\"challenge\":\"x\",\"proof\":\"y\"}";
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/device/pairings/{pairing_id}/exchange"),
            &[
                ("content-type", "application/json"),
                (CLAIM_SECRET_HEADER, secret.as_str()),
            ],
            Some(exchange_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "pairing_invalid");

        // approve 后 status 两次返回同一 challenge 明文。
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/device/pairings/{pairing_id}/approve"),
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut challenges = Vec::new();
        for _ in 0..2 {
            let resp = request(
                &app,
                "GET",
                &format!("/api/v1/device/pairings/{pairing_id}"),
                &[(CLAIM_SECRET_HEADER, secret.as_str())],
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            let body = json_body(resp).await;
            assert_eq!(body["item"]["status"], "approved");
            challenges.push(
                body["item"]["exchange_challenge"]
                    .as_str()
                    .unwrap()
                    .to_string(),
            );
        }
        assert_eq!(challenges[0], challenges[1]);
        assert_eq!(challenges[0].len(), 43);

        // 拒绝已批准的 pairing 失败。
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/device/pairings/{pairing_id}/reject"),
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "pairing_invalid");
    }

    #[tokio::test]
    async fn v1_password_change_revokes_all_devices() {
        let (state, db) = v1_state("v1_password");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let (access, refresh, device_id) = seed_device(&db, uid, "password");
        let app = crate::build_router(state);
        let cookie = login_cookie(&app, "Admin-12345").await;
        let resp = request(
            &app,
            "POST",
            "/api/auth/password",
            &[
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            Some("{\"current\":\"Admin-12345\",\"next\":\"Admin-67890\"}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = request(
            &app,
            "GET",
            "/api/v1/capabilities",
            &[
                ("authorization", &format!("Bearer {access}")),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        assert_eq!(json_body(resp).await["code"], "device_revoked");

        let resp = request(
            &app,
            "POST",
            "/api/v1/device/token/refresh",
            &[("content-type", "application/json")],
            Some(&format!("{{\"refresh_token\":{refresh:?}}}")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(json_body(resp).await["code"], "refresh_token_invalid");

        let row = db
            .list_client_devices(uid)
            .unwrap()
            .into_iter()
            .find(|d| d.id == device_id)
            .unwrap();
        assert_eq!(row.status, "revoked");
        assert_eq!(row.revoke_reason.as_deref(), Some("password_changed"));
    }

    #[tokio::test]
    async fn v1_token_revoke_accepts_access_or_refresh_and_rejects_other_credentials() {
        let (state, db) = v1_state("v1_revoke");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let (access, _refresh, device_id) = seed_device(&db, uid, "revoke1");
        let (access2, refresh2, device2) = seed_device(&db, uid, "revoke2");
        let key = api_key(&db, uid);
        let app = crate::build_router(state);
        let cookie = login_cookie(&app, "Admin-12345").await;

        let cases: Vec<(Vec<(String, String)>, &str)> = vec![
            (vec![], "device_credentials_required"),
            (
                vec![("cookie".into(), cookie.clone())],
                "device_credentials_required",
            ),
            (
                vec![("authorization".into(), format!("Bearer {key}"))],
                "credential_type_not_allowed",
            ),
            (
                vec![("x-api-key".into(), key.clone())],
                "credential_type_not_allowed",
            ),
        ];
        for (case, expected) in cases {
            let headers: Vec<(&str, &str)> =
                case.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let resp = request(&app, "POST", "/api/v1/device/token/revoke", &headers, None).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{case:?}");
            let code = json_body(resp).await["code"].as_str().unwrap().to_string();
            assert_eq!(code, expected);
        }

        // access Bearer 撤销设备 1；重复调用幂等。
        for expect in [StatusCode::OK, StatusCode::OK] {
            let resp = request(
                &app,
                "POST",
                "/api/v1/device/token/revoke",
                &[("authorization", &format!("Bearer {access}"))],
                None,
            )
            .await;
            assert_eq!(resp.status(), expect);
        }
        assert_eq!(
            db.list_client_devices(uid)
                .unwrap()
                .into_iter()
                .find(|d| d.id == device_id)
                .unwrap()
                .status,
            "revoked"
        );

        // refresh Bearer 撤销设备 2。
        let resp = request(
            &app,
            "POST",
            "/api/v1/device/token/revoke",
            &[("authorization", &format!("Bearer {refresh2}"))],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            db.list_client_devices(uid)
                .unwrap()
                .into_iter()
                .find(|d| d.id == device2)
                .unwrap()
                .status,
            "revoked"
        );
        // 已撤销设备的 access 不能再通过认证。
        let resp = request(
            &app,
            "GET",
            "/api/v1/capabilities",
            &[
                ("authorization", &format!("Bearer {access2}")),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // refresh 端点不接受 API Key；cookie 被忽略、body 照常处理。
        let resp = request(
            &app,
            "POST",
            "/api/v1/device/token/refresh",
            &[
                ("x-api-key", key.as_str()),
                ("content-type", "application/json"),
            ],
            Some(&format!("{{\"refresh_token\":{refresh2:?}}}")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(json_body(resp).await["code"], "credential_type_not_allowed");

        // 带 cookie 时仍读取 body（cookie 不是 refresh 鉴权），设备已撤销
        // 所以落到 refresh_token_invalid 而不是浏览器凭证错误。
        let resp = request(
            &app,
            "POST",
            "/api/v1/device/token/refresh",
            &[
                ("cookie", cookie.as_str()),
                ("content-type", "application/json"),
            ],
            Some(&format!("{{\"refresh_token\":{refresh2:?}}}")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(json_body(resp).await["code"], "refresh_token_invalid");
    }

    // ---------- 真实 HTTP 全流程（临时 data_dir + 随机端口） ----------

    struct ServerGuard {
        handle: tokio::task::JoinHandle<()>,
    }

    impl Drop for ServerGuard {
        fn drop(&mut self) {
            self.handle.abort();
        }
    }

    async fn spawn_http(state: AppState) -> (String, ServerGuard) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = crate::build_router(state);
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (format!("http://{addr}"), ServerGuard { handle })
    }

    #[tokio::test]
    async fn v1_http_pairing_full_flow_revoke_and_refresh_reuse() {
        use ring::signature::Ed25519KeyPair;
        let (state, db) = v1_state("v1_http_e2e");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let _ = uid;
        let (base, _guard) = spawn_http(state).await;
        let client = reqwest::Client::builder().build().unwrap();
        let login: Value = client
            .post(format!("{base}/api/auth/login"))
            .json(&serde_json::json!({"username":"admin","password":"Admin-12345"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(login["user"]["username"], "admin");
        let set_cookie = client
            .post(format!("{base}/api/auth/login"))
            .json(&serde_json::json!({"username":"admin","password":"Admin-12345"}))
            .send()
            .await
            .unwrap()
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let cookie = set_cookie.split(';').next().unwrap().to_string();

        let created: Value = client
            .post(format!("{base}/api/v1/device/pairings"))
            .header("cookie", &cookie)
            .json(&serde_json::json!({"name":"办公 Mac"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let pairing_id = created["item"]["pairing_id"].as_str().unwrap().to_string();
        let code = created["item"]["code"].as_str().unwrap().to_string();

        // RFC 8032 test key.
        let seed = hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
            .unwrap();
        let public =
            hex::decode("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
                .unwrap();
        let keypair = Ed25519KeyPair::from_seed_and_public_key(&seed, &public).unwrap();

        let claim = client
            .post(format!("{base}/api/v1/device/pairings/{pairing_id}/claim"))
            .json(&serde_json::json!({
                "code": code,
                "install_id": INSTALL,
                "public_key": da::b64url(&public),
                "device_name": "办公 Mac",
                "platform": "desktop",
                "client_version": "1.0.0",
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(claim.status(), StatusCode::OK);
        let secret = claim
            .headers()
            .get("x-zao-claim-secret")
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let claim_text = claim.text().await.unwrap();
        assert!(!claim_text.contains(&secret));
        let claim_json: Value = serde_json::from_str(&claim_text).unwrap();
        assert_eq!(claim_json["item"]["status"], "pending");

        let approve = client
            .post(format!(
                "{base}/api/v1/device/pairings/{pairing_id}/approve"
            ))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(approve.status(), StatusCode::OK);

        let status: Value = client
            .get(format!("{base}/api/v1/device/pairings/{pairing_id}"))
            .header("x-zao-claim-secret", &secret)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status["item"]["status"], "approved");
        let challenge = status["item"]["exchange_challenge"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(challenge.len(), 43);
        // 重复轮询返回同一明文。
        let status2: Value = client
            .get(format!("{base}/api/v1/device/pairings/{pairing_id}"))
            .header("x-zao-claim-secret", &secret)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status2["item"]["exchange_challenge"], challenge);

        // 错误 proof 不消费 challenge。
        let message = format!("ZAO-DEVICE-EXCHANGE\n{pairing_id}\n{challenge}");
        let signature = keypair.sign(message.as_bytes());
        let good_proof = da::b64url(signature.as_ref());
        let wrong_proof = da::b64url(&[0u8; 64]);
        let resp = client
            .post(format!(
                "{base}/api/v1/device/pairings/{pairing_id}/exchange"
            ))
            .header("x-zao-claim-secret", &secret)
            .json(&serde_json::json!({"challenge": challenge, "proof": wrong_proof}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let exchange: Value = client
            .post(format!(
                "{base}/api/v1/device/pairings/{pairing_id}/exchange"
            ))
            .header("x-zao-claim-secret", &secret)
            .json(&serde_json::json!({"challenge": challenge, "proof": good_proof}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let access = exchange["item"]["access_token"]
            .as_str()
            .unwrap()
            .to_string();
        let refresh = exchange["item"]["refresh_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(access.starts_with("zao_at_"));
        assert!(refresh.starts_with("zao_rt_"));

        let caps = client
            .get(format!("{base}/api/v1/capabilities"))
            .header("authorization", format!("Bearer {access}"))
            .header("x-zao-client-version", MIN_CLIENT_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(caps.status(), StatusCode::OK);

        // 轮换成功；旧 refresh 重用 → 401 并整设备撤销。
        let rotated: Value = client
            .post(format!("{base}/api/v1/device/token/refresh"))
            .json(&serde_json::json!({"refresh_token": refresh}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let access2 = rotated["item"]["access_token"]
            .as_str()
            .unwrap()
            .to_string();
        let refresh2 = rotated["item"]["refresh_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(access, access2);

        let reused = client
            .post(format!("{base}/api/v1/device/token/refresh"))
            .json(&serde_json::json!({"refresh_token": refresh}))
            .send()
            .await
            .unwrap();
        assert_eq!(reused.status(), StatusCode::UNAUTHORIZED);
        let reused_json: Value = reused.json().await.unwrap();
        assert_eq!(reused_json["code"], "refresh_token_reused");

        let caps = client
            .get(format!("{base}/api/v1/capabilities"))
            .header("authorization", format!("Bearer {access2}"))
            .header("x-zao-client-version", MIN_CLIENT_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(caps.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            caps.json::<Value>().await.unwrap()["code"],
            "device_revoked"
        );

        let refresh_after = client
            .post(format!("{base}/api/v1/device/token/refresh"))
            .json(&serde_json::json!({"refresh_token": refresh2}))
            .send()
            .await
            .unwrap();
        assert_eq!(refresh_after.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            refresh_after.json::<Value>().await.unwrap()["code"],
            "refresh_token_invalid"
        );

        let devices: Value = client
            .get(format!("{base}/api/v1/devices"))
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let list = devices["items"].as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["status"], "revoked");
        assert_eq!(list[0]["revoke_reason"], "refresh_reuse_detected");

        // 审计只允许出现 id/原因，不得包含 code/secret/token。
        let rows: Vec<(String, Option<String>)> = {
            let conn = db.conn().unwrap();
            let mut stmt = conn
                .prepare("SELECT action, detail FROM audit_log ORDER BY id")
                .unwrap();
            let mapped = stmt
                .query_map([], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
                })
                .unwrap();
            let mut out = Vec::new();
            for row in mapped {
                out.push(row.unwrap());
            }
            out
        };
        assert!(!rows.is_empty());
        for (action, detail) in rows {
            let text = format!("{action} {}", detail.unwrap_or_default());
            for secret in [&code, &secret, &access, &refresh, &access2, &refresh2] {
                assert!(
                    !text.contains(secret.as_str()),
                    "审计泄漏一次性材料：{text}"
                );
            }
        }
    }
    // ---------- ZAO-03B: v1 bots/sessions/messages/runs ----------

    use async_trait::async_trait;
    use std::sync::Arc;
    use tokio::sync::Notify;
    use zaobot_llm::{ChatRequest, ChatResponse, LlmClient, StreamEvent, Usage};

    struct AnswerClient;

    #[async_trait]
    impl LlmClient for AnswerClient {
        fn provider_name(&self) -> &str {
            "scripted"
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn chat(&self, _req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
            Ok(ChatResponse {
                content: "完成".into(),
                reasoning: None,
                tool_calls: Vec::new(),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                },
                finish_reason: "stop".into(),
                raw: None,
            })
        }
        async fn chat_stream(
            &self,
            req: ChatRequest,
            _tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> zaobot_llm::Result<ChatResponse> {
            self.chat(req).await
        }
    }

    struct BlockingClient {
        started: Arc<Notify>,
    }

    #[async_trait]
    impl LlmClient for BlockingClient {
        fn provider_name(&self) -> &str {
            "scripted"
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn chat(&self, _req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
            std::future::pending().await
        }
        async fn chat_stream(
            &self,
            _req: ChatRequest,
            tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> zaobot_llm::Result<ChatResponse> {
            let _ = tx.send(StreamEvent::Text("半截".into())).await;
            self.started.notify_one();
            std::future::pending::<()>().await;
            unreachable!()
        }
    }

    struct PanicClient;

    #[async_trait]
    impl LlmClient for PanicClient {
        fn provider_name(&self) -> &str {
            "panic"
        }
        fn model(&self) -> &str {
            "panic"
        }
        async fn chat(&self, _req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
            panic!("scripted worker panic")
        }
        async fn chat_stream(
            &self,
            _req: ChatRequest,
            _tx: tokio::sync::mpsc::Sender<StreamEvent>,
        ) -> zaobot_llm::Result<ChatResponse> {
            panic!("scripted worker panic")
        }
    }

    fn answer_factory() -> crate::state::ClientLlmFactory {
        Arc::new(|| Arc::new(AnswerClient) as Arc<dyn LlmClient>)
    }

    fn blocking_factory(started: Arc<Notify>) -> crate::state::ClientLlmFactory {
        let client = Arc::new(BlockingClient { started });
        Arc::new(move || client.clone() as Arc<dyn LlmClient>)
    }

    fn client_state(name: &str, factory: crate::state::ClientLlmFactory) -> (AppState, Db) {
        let (state, db) = v1_state(name);
        (state.with_client_llm_factory(factory), db)
    }

    async fn wait_run_status(
        state: &AppState,
        run_id: &str,
        wanted: &[&str],
    ) -> zaobot_core::db::ClientRunRow {
        for _ in 0..200 {
            if let Ok(Some(run)) = state.db.get_client_run_any(run_id) {
                if wanted.contains(&run.status.as_str()) {
                    return run;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!(
            "run {run_id} 未进入 {wanted:?}：{:?}",
            state.db.get_client_run_any(run_id)
        );
    }

    async fn wait_for_worker(state: &AppState, run_id: &str) {
        for _ in 0..200 {
            if state
                .client_cancels
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(run_id)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("worker 未注册 run {run_id}");
    }

    #[tokio::test]
    async fn v1_http_send_idempotent_replay_conflict_and_dual_device_read() {
        let (state, db) = client_state("v1_http_idem", answer_factory());
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access_a, _, _) = seed_device(&db, uid, "idem-a");
        let (access_b, _, _) = seed_device(&db, uid, "idem-b");
        let app = crate::build_router(state.clone());
        let version = ("x-zao-client-version", MIN_CLIENT_VERSION);
        let auth_a = format!("Bearer {access_a}");
        let auth_b = format!("Bearer {access_b}");
        let headers_a = [
            ("authorization", auth_a.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "create-key-001"),
            version,
        ];
        let body =
            r#"{"content":{"type":"text","text":"检查磁盘"},"client_message_id":"cm_http_1"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions", bot.id),
            &headers_a,
            Some(body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created = json_body(resp).await;
        let session_id = created["item"]["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let run_id = created["item"]["run_id"].as_str().unwrap().to_string();
        let message_id = created["item"]["message_id"].as_str().unwrap().to_string();

        let computer = db
            .get_computer_by_session(uid, &session_id)
            .unwrap()
            .expect("v1 新会话必须自动创建云电脑");
        assert_eq!(computer.name, "对话 · 检查磁盘");
        assert_eq!(computer.bot_id.as_deref(), Some(bot.id.as_str()));
        // 启动在后台任务里完成（不阻塞首条消息）；等它到 running。
        let mut status = computer.status.clone();
        for _ in 0..50 {
            if status == "running" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            status = db
                .get_computer_by_session(uid, &session_id)
                .unwrap()
                .map(|row| row.status)
                .unwrap_or_default();
        }
        assert_eq!(status, "running");

        let replay_headers = [
            ("authorization", auth_a.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "create-key-001"),
            version,
        ];
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions", bot.id),
            &replay_headers,
            Some(body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED, "丢响应重试仍 201");
        assert_eq!(
            resp.headers()
                .get("idempotency-replayed")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        let replayed = json_body(resp).await;
        assert_eq!(replayed["item"]["run_id"], run_id);
        assert_eq!(replayed["item"]["message_id"], message_id);
        assert_eq!(replayed["item"]["session"]["id"], session_id);

        let conflict_headers = [
            ("authorization", auth_a.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "create-key-001"),
            version,
        ];
        let other_body =
            r#"{"content":{"type":"text","text":"换一个问题"},"client_message_id":"cm_http_1"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions", bot.id),
            &conflict_headers,
            Some(other_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(json_body(resp).await["code"], "idempotency_key_reused");

        // Device B reads the same run and events with stable ids/seq.
        let headers_b = [("authorization", auth_b.as_str()), version];
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}"),
            &headers_b,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let run_body = json_body(resp).await;
        assert_eq!(run_body["item"]["id"], run_id);
        assert_eq!(run_body["item"]["message_id"], message_id);

        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/events?after=0&limit=500"),
            &headers_b,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let events = json_body(resp).await;
        let items = events["items"].as_array().unwrap();
        assert!(items.len() >= 2);
        assert_eq!(items[0]["type"], "run.queued");
        assert_eq!(items[0]["seq"], "1");
        assert_eq!(items[1]["type"], "message.user.created");
        assert_eq!(items[1]["seq"], "2");
        assert_eq!(items[1]["data"]["seq"], 1, "消息 seq 与事件 seq 分离");
        let event_id = items[1]["id"].as_str().unwrap().to_string();
        assert!(event_id.starts_with("evt_"));

        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/events?after=1&limit=500"),
            &headers_b,
            None,
        )
        .await;
        let page = json_body(resp).await;
        assert_eq!(page["items"][0]["seq"], "2");
        assert_eq!(page["items"][0]["id"], event_id, "稳定 ID 不随分页改变");

        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/snapshot"),
            &headers_b,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let snapshot = json_body(resp).await;
        assert_eq!(snapshot["item"]["run"]["id"], run_id);
        assert_eq!(snapshot["item"]["resync_required"], false);
        assert!(snapshot["item"]["last_event_seq"].as_str().is_some());
        // The contract never exposes last_seq.
        assert!(snapshot["item"]["run"].get("last_seq").is_none());

        let done = wait_run_status(&state, &run_id, &["completed"]).await;
        assert_eq!(done.status, "completed");
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/events?after=0&limit=500"),
            &headers_b,
            None,
        )
        .await;
        let events = json_body(resp).await;
        let types: Vec<&str> = events["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["type"].as_str().unwrap())
            .collect();
        assert!(types.contains(&"run.completed"));
        assert!(types.contains(&"message.finalized"));

        // Send into the now-terminal session; replay uses the same run.
        let send_headers = [
            ("authorization", auth_a.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "send-key-001"),
            version,
        ];
        let send_body =
            r#"{"content":{"type":"text","text":"继续"},"client_message_id":"cm_http_2"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{session_id}/messages", bot.id),
            &send_headers,
            Some(send_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let sent = json_body(resp).await;
        let second_run = sent["item"]["run_id"].as_str().unwrap().to_string();
        assert_eq!(sent["item"]["status"], "queued");
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{session_id}/messages", bot.id),
            &send_headers,
            Some(send_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        assert_eq!(resp.headers().get("idempotency-replayed").unwrap(), "true");
        assert_eq!(json_body(resp).await["item"]["run_id"], second_run);

        let reused_body =
            r#"{"content":{"type":"text","text":"不同"},"client_message_id":"cm_http_2"}"#;
        let reused_headers = [
            ("authorization", auth_a.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "send-key-002"),
            version,
        ];
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{session_id}/messages", bot.id),
            &reused_headers,
            Some(reused_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(json_body(resp).await["code"], "client_message_id_reused");

        // Messages endpoint: user message id is the stable v1 id.
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/sessions/{session_id}/messages?after_seq=0&limit=200"),
            &headers_b,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let messages = json_body(resp).await;
        assert_eq!(messages["items"][0]["id"], message_id);
        assert_eq!(messages["items"][0]["role"], "user");
        assert_eq!(messages["items"][0]["seq"], "1");
        assert_eq!(messages["items"][0]["status"], "committed");
        assert!(messages["next_after_seq"].as_str().is_some());
    }

    #[tokio::test]
    async fn v1_http_ten_concurrent_same_key_produce_one_run() {
        let (state, db) = client_state("v1_http_concurrent", answer_factory());
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "conc");
        let app = crate::build_router(state.clone());
        let body = r#"{"content":{"type":"text","text":"并发"},"client_message_id":"cm_conc"}"#;
        let uri = format!("/api/v1/bots/{}/sessions", bot.id);
        let auth = format!("Bearer {access}");
        let mut handles = Vec::new();
        for _ in 0..10 {
            let app = app.clone();
            let uri = uri.clone();
            let auth = auth.clone();
            let body = body.to_string();
            handles.push(tokio::spawn(async move {
                request(
                    &app,
                    "POST",
                    &uri,
                    &[
                        ("authorization", auth.as_str()),
                        ("content-type", "application/json"),
                        ("idempotency-key", "concurrent-key"),
                        ("x-zao-client-version", MIN_CLIENT_VERSION),
                    ],
                    Some(&body),
                )
                .await
            }));
        }
        let mut run_ids = Vec::new();
        for handle in handles {
            let resp = handle.await.unwrap();
            assert_eq!(resp.status(), StatusCode::CREATED);
            let body = json_body(resp).await;
            run_ids.push(body["item"]["run_id"].as_str().unwrap().to_string());
        }
        run_ids.sort();
        run_ids.dedup();
        assert_eq!(run_ids.len(), 1, "并发同 key 只能有一个 run");
        let runs: i64 = db
            .conn()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM client_runs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(runs, 1);
        let messages: i64 = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM agent_messages WHERE role='user'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(messages, 1, "只能有一条用户消息");
    }

    #[tokio::test]
    async fn v1_http_active_run_conflicts_and_cross_channel_is_shared() {
        let started = Arc::new(Notify::new());
        let (state, db) = client_state("v1_http_active", blocking_factory(started.clone()));
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "active");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let create_headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "active-key-1"),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        let body =
            r#"{"content":{"type":"text","text":"跑久一点"},"client_message_id":"cm_active_1"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions", bot.id),
            &create_headers,
            Some(body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let created = json_body(resp).await;
        let session_id = created["item"]["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let run_id = created["item"]["run_id"].as_str().unwrap().to_string();
        wait_for_worker(&state, &run_id).await;
        started.notified().await;

        let second_headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "active-key-2"),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        let second_body =
            r#"{"content":{"type":"text","text":"并发"},"client_message_id":"cm_active_2"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{session_id}/messages", bot.id),
            &second_headers,
            Some(second_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let error = json_body(resp).await;
        assert_eq!(error["code"], "session_run_active");
        assert_eq!(error["active_run_id"], run_id);

        // The old Web path shares the same lock: it must be rejected too.
        let client: Arc<dyn LlmClient> = Arc::new(AnswerClient);
        let provider = crate::routes_agent::tests::chat_provider();
        let who = zaobot_core::model::Identity {
            user_id: uid,
            username: "admin".into(),
            must_change_password: false,
        };
        let err = crate::routes_agent::run_chat(
            &state,
            &who,
            "127.0.0.1",
            crate::routes_agent::ChatMode::Session {
                session_id: Some(session_id.clone()),
                message: "旧 Web".into(),
                context: None,
            },
            crate::propose::AgentPermission::Read,
            client,
            &provider,
            Some(bot.id.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::Coded { code, .. } if code == "session_run_active"),
            "{err:?}"
        );

        // Cancel the v1 run; the worker wakes and releases the lock.
        let cancel_headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/runs/{run_id}/cancel"),
            &cancel_headers,
            Some("{}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        wait_run_status(&state, &run_id, &["cancelled"]).await;

        // Reverse direction: old Web active run blocks v1.
        let web_started = Arc::new(Notify::new());
        let web_client: Arc<dyn LlmClient> = Arc::new(BlockingClient {
            started: web_started.clone(),
        });
        let sse = crate::routes_agent::run_chat(
            &state,
            &who,
            "127.0.0.1",
            crate::routes_agent::ChatMode::Session {
                session_id: Some(session_id.clone()),
                message: "Web 占住".into(),
                context: None,
            },
            crate::propose::AgentPermission::Read,
            web_client,
            &provider,
            Some(bot.id.clone()),
        )
        .await
        .unwrap();
        web_started.notified().await;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{session_id}/messages", bot.id),
            &second_headers,
            Some(second_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let error = json_body(resp).await;
        assert_eq!(error["code"], "session_run_active");
        assert!(error["active_run_id"].as_str().unwrap().starts_with("web:"));
        drop(sse);

        // Cancel the old-Web round through the in-memory map.
        let chat_id = state
            .chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .next()
            .unwrap()
            .clone();
        let cookie = login_cookie(&app, "Admin-12345").await;
        let resp = request(
            &app,
            "POST",
            &format!("/api/bot/chat/{chat_id}/cancel"),
            &[("cookie", cookie.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        for _ in 0..200 {
            if state
                .db
                .client_session_active_run_id(&session_id)
                .unwrap()
                .is_none()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(
            state
                .db
                .client_session_active_run_id(&session_id)
                .unwrap()
                .is_none(),
            "旧 Web 收尾必须释放持久锁"
        );
    }

    #[tokio::test]
    async fn v1_http_cancel_running_run_finalizes_cancelled_with_partial_text() {
        let started = Arc::new(Notify::new());
        let (state, db) = client_state("v1_http_cancel", blocking_factory(started.clone()));
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "cancel");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "cancel-key-1"),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        let body = r#"{"content":{"type":"text","text":"取消我"},"client_message_id":"cm_cancel"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions", bot.id),
            &headers,
            Some(body),
        )
        .await;
        let created = json_body(resp).await;
        let _session_id = created["item"]["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let run_id = created["item"]["run_id"].as_str().unwrap().to_string();
        wait_for_worker(&state, &run_id).await;
        started.notified().await;

        let headers_no_json = [
            ("authorization", auth.as_str()),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/runs/{run_id}/cancel"),
            &headers_no_json,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let cancelled = json_body(resp).await;
        assert_eq!(cancelled["item"]["status"], "cancel_requested");

        wait_run_status(&state, &run_id, &["cancelled"]).await;
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/snapshot"),
            &headers_no_json,
            None,
        )
        .await;
        let snapshot = json_body(resp).await;
        assert_eq!(snapshot["item"]["run"]["status"], "cancelled");
        let messages = snapshot["item"]["messages"].as_array().unwrap();
        let assistant = messages
            .iter()
            .find(|m| m["role"] == "assistant")
            .expect("取消必须保留半截助手消息");
        assert_eq!(assistant["status"], "cancelled");
        assert_eq!(assistant["content"], "半截");

        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/events?after=0&limit=500"),
            &headers_no_json,
            None,
        )
        .await;
        let events = json_body(resp).await;
        let types: Vec<&str> = events["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["type"].as_str().unwrap())
            .collect();
        assert!(types.contains(&"run.cancel_requested"));
        assert_eq!(types.last().copied(), Some("run.cancelled"));

        // Second cancel is terminal and returns 200 RunView.
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/runs/{run_id}/cancel"),
            &headers_no_json,
            Some("{}"),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(json_body(resp).await["item"]["status"], "cancelled");
    }

    #[tokio::test]
    async fn v1_http_cursor_expired_scope_and_secret_sweep() {
        let (state, db) = client_state("v1_http_cursor", answer_factory());
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "cursor");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let version = ("x-zao-client-version", MIN_CLIENT_VERSION);

        // Create a queued run directly so no worker consumes its events.
        let session = db
            .create_agent_session_for_bot(uid, "游标", None, &bot.id)
            .unwrap();
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "历史",
            client_message_id: "cm_cursor",
            permission: "read",
            idempotency_key: "cursor-key-1",
            request_fingerprint: "fp-cursor",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("create failed");
        };
        // Cross-user resources are uniformly 404, never 403 with existence.
        let uid2 = db
            .create_user("other", &hash_password("Other-12345").unwrap(), false)
            .unwrap();
        let bot2 = db.ensure_default_bot(uid2).unwrap();
        let (access2, _, _) = seed_device(&db, uid2, "other");
        let auth2 = format!("Bearer {access2}");
        for path in [
            format!("/api/v1/bots/{}", bot.id),
            format!("/api/v1/bots/{}/sessions", bot.id),
            format!("/api/v1/sessions/{}", session.id),
            format!("/api/v1/runs/{}", run.id),
            format!("/api/v1/runs/{}/events?after=0", run.id),
        ] {
            let resp = request(
                &app,
                "GET",
                &path,
                &[("authorization", auth2.as_str()), version],
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(json_body(resp).await["code"], "not_found", "{path}");
        }
        let _ = bot2;

        db.conn()
            .unwrap()
            .execute("UPDATE client_run_events SET created_at=1", [])
            .unwrap();
        assert_eq!(db.prune_client_events(100).unwrap(), 2);
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events?after=0", run.id),
            &[("authorization", auth.as_str()), version],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::GONE);
        let body = json_body(resp).await;
        assert_eq!(body["code"], "cursor_expired");
        assert_eq!(body["oldest_available_seq"], "3");
        assert!(body["snapshot_url"].as_str().unwrap().contains("/snapshot"));

        // Malformed query values are coded JSON, not plain extractor text.
        for (path, code) in [
            ("/api/v1/bots?limit=abc", "invalid_request"),
            ("/api/v1/bots?cursor=not-base64", "invalid_cursor"),
            (
                &format!("/api/v1/runs/{}/events?after=abc", run.id),
                "invalid_cursor",
            ),
        ] {
            let resp = request(
                &app,
                "GET",
                path,
                &[("authorization", auth.as_str()), version],
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path}");
            assert_eq!(json_body(resp).await["code"], code, "{path}");
        }

        // Device tokens never reach management/memory/routine/vault surface.
        for path in [
            format!("/api/v1/bots/{}/memories", bot.id),
            format!("/api/v1/bots/{}/routines", bot.id),
            "/api/v1/api-keys".to_string(),
            "/api/v1/settings".to_string(),
            "/api/v1/files/list".to_string(),
        ] {
            let resp = request(
                &app,
                "GET",
                &path,
                &[("authorization", auth.as_str()), version],
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(json_body(resp).await["code"], "api_version_not_supported");
        }
        let resp = request(
            &app,
            "GET",
            "/api/settings",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // Token plaintext must not be reflected anywhere.
        for path in [
            "/api/v1/capabilities".to_string(),
            format!("/api/v1/runs/{}", run.id),
            format!("/api/v1/runs/{}/events?after=0", run.id),
        ] {
            let resp = request(
                &app,
                "GET",
                &path,
                &[("authorization", auth.as_str()), version],
                None,
            )
            .await;
            let text = json_body(resp).await.to_string();
            assert!(!text.contains(&access), "{path} leaked the access token");
        }
    }

    #[tokio::test]
    async fn v1_http_worker_panic_finalizes_failed_and_releases_lock() {
        let (state, db) = client_state(
            "v1_http_panic",
            Arc::new(|| Arc::new(PanicClient) as Arc<dyn LlmClient>),
        );
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "panic");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let headers = [
            ("authorization", auth.as_str()),
            ("content-type", "application/json"),
            ("idempotency-key", "panic-key-1"),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        let body = r#"{"content":{"type":"text","text":"崩"},"client_message_id":"cm_panic"}"#;
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions", bot.id),
            &headers,
            Some(body),
        )
        .await;
        let created = json_body(resp).await;
        let session_id = created["item"]["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        let run_id = created["item"]["run_id"].as_str().unwrap().to_string();
        let failed = wait_run_status(&state, &run_id, &["failed"]).await;
        assert_eq!(failed.error_code.as_deref(), Some("worker_panic"));
        assert!(
            state
                .db
                .client_session_active_run_id(&session_id)
                .unwrap()
                .is_none(),
            "panic 收尾必须释放锁"
        );
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{run_id}/events?after=0&limit=500"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        let events = json_body(resp).await;
        let types: Vec<&str> = events["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["type"].as_str().unwrap())
            .collect();

        assert_eq!(types.last().copied(), Some("run.failed"));
    }

    // ---------- ZAO-03C: attachments, session deletion and resumable SSE ----------

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }

    fn direct_session(
        db: &Db,
        uid: i64,
        bot_id: &str,
        title: &str,
    ) -> zaobot_core::db::AgentSessionRow {
        db.create_agent_session_for_bot(uid, title, None, bot_id)
            .unwrap()
    }

    async fn apply_attachment_req(
        app: &Router,
        auth: &str,
        bot_id: &str,
        session_id: &str,
        filename: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Response {
        let body = serde_json::json!({
            "filename": filename,
            "content_type": content_type,
            "size_bytes": bytes.len(),
            "sha256": sha256_hex(bytes),
        })
        .to_string();
        request(
            app,
            "POST",
            &format!("/api/v1/bots/{bot_id}/sessions/{session_id}/attachments"),
            &[
                ("authorization", auth),
                ("content-type", "application/json"),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            Some(&body),
        )
        .await
    }

    async fn put_attachment_bytes(
        app: &Router,
        auth: &str,
        attachment_id: &str,
        content_type: &str,
        bytes: &[u8],
    ) -> Response {
        request_body(
            app,
            "PUT",
            &format!("/api/v1/attachments/{attachment_id}/content"),
            &[
                ("authorization", auth),
                ("content-type", content_type),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
                ("x-zao-content-sha256", &sha256_hex(bytes)),
            ],
            Body::from(bytes.to_vec()),
        )
        .await
    }

    fn sse_data(text: &str) -> Vec<Value> {
        text.lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .filter_map(|data| serde_json::from_str::<Value>(data).ok())
            .collect()
    }

    fn sse_seqs(text: &str) -> Vec<i64> {
        sse_data(text)
            .iter()
            .filter_map(|v| v["seq"].as_str())
            .filter_map(|seq| seq.parse::<i64>().ok())
            .collect()
    }

    async fn read_sse_until(
        stream: &mut (impl futures_util::Stream<Item = Result<axum::body::Bytes, axum::Error>> + Unpin),
        text: &mut String,
        needle: &str,
    ) {
        use futures_util::StreamExt;
        loop {
            let chunk = tokio::time::timeout(std::time::Duration::from_secs(5), stream.next())
                .await
                .expect("SSE frame timeout");
            match chunk {
                Some(Ok(bytes)) => {
                    text.push_str(&String::from_utf8_lossy(&bytes));
                    if text.contains(needle) {
                        return;
                    }
                }
                Some(Err(err)) => panic!("SSE body error: {err}"),
                None => panic!("SSE closed before {needle}"),
            }
        }
    }

    #[tokio::test]
    async fn attachment_upload_download_hash_mime_limits_and_path_invisible() {
        let (state, db) = v1_state("attachment-life");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "att-life");
        let session = direct_session(&db, uid, &bot.id, "附件");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");

        let content = b"hello";
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "note.txt",
            "text/plain",
            content,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
        let applied = json_body(resp).await;
        let attachment_id = applied["item"]["id"].as_str().unwrap().to_string();
        assert_eq!(applied["item"]["status"], "pending");
        assert!(
            applied["item"]["upload_url"]
                .as_str()
                .unwrap()
                .contains(&attachment_id)
        );
        let json_text = applied.to_string();
        assert!(!json_text.contains("client-attachments"), "路径不可见");
        assert!(
            !json_text.contains(&state.cfg.data_dir.to_string_lossy().to_string()),
            "宿主路径不可见"
        );

        let resp = put_attachment_bytes(&app, &auth, &attachment_id, "text/plain", content).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let ready = json_body(resp).await;
        assert_eq!(ready["item"]["status"], "ready");
        assert_eq!(ready["item"]["sha256"], sha256_hex(content));

        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/attachments/{attachment_id}"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("text/plain")
        );
        let disposition = resp
            .headers()
            .get(axum::http::header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap()
            .to_string();
        assert!(disposition.contains("note.txt"), "{disposition}");
        assert!(!disposition.contains("client-attachments"));
        let bytes = to_bytes(resp.into_body(), 64 * 1024).await.unwrap();
        assert_eq!(bytes.as_ref(), content);

        // Hash mismatch: declared metadata and header agree, body differs.
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "bad.txt",
            "text/plain",
            b"hello",
        )
        .await;
        let bad = json_body(resp).await;
        let bad_id = bad["item"]["id"].as_str().unwrap().to_string();
        let resp = put_attachment_bytes(&app, &auth, &bad_id, "text/plain", b"world").await;
        // The helper recomputes the header from the body, so force the declared
        // hash instead to exercise the mismatch branch.
        let _ = resp;
        let resp = request_body(
            &app,
            "PUT",
            &format!("/api/v1/attachments/{bad_id}/content"),
            &[
                ("authorization", auth.as_str()),
                ("content-type", "text/plain"),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
                ("x-zao-content-sha256", sha256_hex(b"hello").as_str()),
            ],
            Body::from(b"world".to_vec()),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "attachment_hash_mismatch");

        // MIME magic mismatch: ASCII bytes declared as PNG.
        let spoof = b"plain text, not a png";
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "spoof.png",
            "image/png",
            spoof,
        )
        .await;
        let spoof_body = json_body(resp).await;
        let spoof_id = spoof_body["item"]["id"].as_str().unwrap().to_string();
        let resp = put_attachment_bytes(&app, &auth, &spoof_id, "image/png", spoof).await;
        assert_eq!(resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
        assert_eq!(json_body(resp).await["code"], "attachment_type_mismatch");

        // Metadata and streamed body caps are both 10 MiB.
        let too_big = vec![b'x'; ca::MAX_ATTACHMENT_BYTES as usize + 1];
        let body = serde_json::json!({
            "filename": "big.bin",
            "content_type": "text/plain",
            "size_bytes": ca::MAX_ATTACHMENT_BYTES + 1,
            "sha256": sha256_hex(&too_big),
        })
        .to_string();
        let resp = request(
            &app,
            "POST",
            &format!(
                "/api/v1/bots/{}/sessions/{}/attachments",
                bot.id, session.id
            ),
            &[
                ("authorization", auth.as_str()),
                ("content-type", "application/json"),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            Some(&body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(json_body(resp).await["code"], "attachment_too_large");

        let ok_size = vec![b'x'; ca::MAX_ATTACHMENT_BYTES as usize];
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "at-limit.txt",
            "text/plain",
            &ok_size,
        )
        .await;
        let at_limit = json_body(resp).await;
        let at_limit_id = at_limit["item"]["id"].as_str().unwrap().to_string();
        let over = vec![b'x'; ca::MAX_ATTACHMENT_BYTES as usize + 1];
        // Header hash matches the metadata so the size cap, not the hash
        // check, is what rejects the stream.
        let resp = request_body(
            &app,
            "PUT",
            &format!("/api/v1/attachments/{at_limit_id}/content"),
            &[
                ("authorization", auth.as_str()),
                ("content-type", "text/plain"),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
                ("x-zao-content-sha256", sha256_hex(&ok_size).as_str()),
            ],
            Body::from(over),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(json_body(resp).await["code"], "attachment_too_large");

        // Cross-user download is indistinguishable from unknown.
        let uid2 = db.create_user("other", "h", false).unwrap();
        let (access2, _, _) = seed_device(&db, uid2, "att-other");
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/attachments/{attachment_id}"),
            &[
                ("authorization", &format!("Bearer {access2}")),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(resp).await["code"], "not_found");
        let resp = apply_attachment_req(
            &app,
            &format!("Bearer {access2}"),
            &bot.id,
            &session.id,
            "foreign.txt",
            "text/plain",
            b"nope",
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "跨用户不得申请附件");
    }

    #[tokio::test]
    async fn attachment_pending_expiry_rejects_upload_and_download() {
        let (state, db) = v1_state("attachment-expiry");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "att-exp");
        let session = direct_session(&db, uid, &bot.id, "过期附件");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let content = b"pending";
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "pending.txt",
            "text/plain",
            content,
        )
        .await;
        let pending = json_body(resp).await;
        let id = pending["item"]["id"].as_str().unwrap().to_string();
        db.conn()
            .unwrap()
            .execute(
                "UPDATE client_attachments SET expires_at=1 WHERE id=?1",
                [id.as_str()],
            )
            .unwrap();
        let resp = put_attachment_bytes(&app, &auth, &id, "text/plain", content).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(json_body(resp).await["code"], "attachment_not_ready");
        // Lazy expiry tombstoned it and queued the object for cleanup.
        let row = db.get_client_attachment(uid, &id).unwrap().unwrap();
        assert_eq!(row.status, "deleted");
        assert_eq!(db.pending_client_attachment_cleanup(10).unwrap().len(), 1);
        let resp = put_attachment_bytes(&app, &auth, &id, "text/plain", content).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/attachments/{id}"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn attachment_send_reference_session_delete_and_cleanup_outbox() {
        let (state, db) = client_state("attachment-send", answer_factory());
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "att-send");
        let session = direct_session(&db, uid, &bot.id, "发送附件");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let content = b"hello";
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "note.txt",
            "text/plain",
            content,
        )
        .await;
        let applied = json_body(resp).await;
        let attachment_id = applied["item"]["id"].as_str().unwrap().to_string();
        let resp = put_attachment_bytes(&app, &auth, &attachment_id, "text/plain", content).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let object_path = db
            .get_client_attachment(uid, &attachment_id)
            .unwrap()
            .unwrap()
            .object_path;
        let disk_path = ca::safe_object_path(&state.cfg.data_dir, &object_path).unwrap();
        assert!(disk_path.exists(), "上传必须落盘");

        let too_many = serde_json::json!({
            "content": {"type": "text", "text": "五个附件"},
            "client_message_id": "cm_att_five",
            "attachments": ["att_a", "att_b", "att_c", "att_d", "att_e"],
        })
        .to_string();
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{}/messages", bot.id, session.id),
            &[
                ("authorization", auth.as_str()),
                ("content-type", "application/json"),
                ("idempotency-key", "att-five-key"),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            Some(&too_many),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "invalid_request");
        let send_body = serde_json::json!({
            "content": {"type": "text", "text": "看附件"},
            "client_message_id": "cm_att_send",
            "attachments": [attachment_id],
        })
        .to_string();
        let resp = request(
            &app,
            "POST",
            &format!("/api/v1/bots/{}/sessions/{}/messages", bot.id, session.id),
            &[
                ("authorization", auth.as_str()),
                ("content-type", "application/json"),
                ("idempotency-key", "att-send-key"),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            Some(&send_body),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let sent = json_body(resp).await;
        let run_id = sent["item"]["run_id"].as_str().unwrap().to_string();
        let linked = db
            .get_client_attachment(uid, &attachment_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            linked.message_id.as_deref(),
            Some(sent["item"]["message_id"].as_str().unwrap())
        );
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/attachments/{attachment_id}"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(json_body(resp).await["code"], "attachment_in_use");

        wait_run_status(&state, &run_id, &["completed"]).await;
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/sessions/{}", session.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/attachments/{attachment_id}"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "会话删除后立即拒绝");
        assert_eq!(
            db.pending_client_attachment_cleanup(10).unwrap().len(),
            1,
            "级联后 outbox 必须保留物理路径"
        );
        let (cleaned, failed) = ca::process_cleanup(&state);
        assert_eq!((cleaned, failed), (1, 0));
        assert!(!disk_path.exists(), "物理对象必须被回收");
        assert!(db.pending_client_attachment_cleanup(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn attachment_cleanup_retry_failure_stays_closed_and_keeps_outbox() {
        let (state, db) = v1_state("attachment-retry");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "att-retry");
        let session = direct_session(&db, uid, &bot.id, "重试");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let content = b"retry";
        let resp = apply_attachment_req(
            &app,
            &auth,
            &bot.id,
            &session.id,
            "retry.txt",
            "text/plain",
            content,
        )
        .await;
        let applied = json_body(resp).await;
        let id = applied["item"]["id"].as_str().unwrap().to_string();
        let resp = put_attachment_bytes(&app, &auth, &id, "text/plain", content).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/attachments/{id}"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        // Force a cleanup failure with a path that must never escape the
        // attachment root. The outbox row must survive for the next tick.
        db.conn()
            .unwrap()
            .execute(
                "UPDATE client_attachment_cleanup SET object_path='client-attachments/../escape'",
                [],
            )
            .unwrap();
        assert_eq!(ca::process_cleanup(&state), (0, 1));
        let outbox = db.pending_client_attachment_cleanup(10).unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].attempts, 1);
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/attachments/{id}"),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "清理失败也不可下载");
    }

    #[tokio::test]
    async fn attachment_session_delete_blocks_active_run_with_409() {
        let (state, db) = v1_state("attachment-del409");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "att-del409");
        let session = direct_session(&db, uid, &bot.id, "409");
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "占住会话",
            client_message_id: "cm_del409",
            permission: "read",
            idempotency_key: "del409-key",
            request_fingerprint: "fp-del409",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("queued run create failed");
        };
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/sessions/{}", session.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(json_body(resp).await["code"], "session_chat_active");
        db.finalize_client_run(
            &run.id,
            zaobot_core::db::ClientTerminal::Completed {
                content: "done".into(),
            },
        )
        .unwrap();
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/sessions/{}", session.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let audit = {
            let conn = db.conn().unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM audit_log
                 WHERE action='client_session_deleted' AND detail LIKE ?1",
                [format!("%session={}%", session.id)],
                |r| r.get::<_, i64>(0),
            )
            .unwrap()
        };
        assert_eq!(audit, 1, "会话删除必须保留审计");
        let audit_text: String = db
            .conn()
            .unwrap()
            .query_row(
                "SELECT COALESCE(GROUP_CONCAT(detail),'') FROM audit_log",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!audit_text.contains(&access), "审计不得包含 access token");
        let uid2 = db.create_user("other", "h", false).unwrap();
        let (access2, _, _) = seed_device(&db, uid2, "del409-other");
        let other_session = direct_session(&db, uid, &bot.id, "他");
        let resp = request(
            &app,
            "DELETE",
            &format!("/api/v1/sessions/{}", other_session.id),
            &[
                ("authorization", &format!("Bearer {access2}")),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(resp).await["code"], "not_found");
    }

    #[tokio::test]
    async fn v1_sse_cursor_errors_expiry_and_run_tombstone() {
        let (state, db) = v1_state("sse-cursor");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "sse-cur");
        let session = direct_session(&db, uid, &bot.id, "游标");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "游标",
            client_message_id: "cm_sse_cur",
            permission: "read",
            idempotency_key: "sse-cur-key",
            request_fingerprint: "fp-sse-cur",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("run create failed");
        };
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let base_headers = [
            ("authorization", auth.as_str()),
            ("x-zao-client-version", MIN_CLIENT_VERSION),
        ];
        for (query, headers, status, code) in [
            (
                "?after=abc",
                vec![],
                StatusCode::BAD_REQUEST,
                "invalid_cursor",
            ),
            ("?after=99", vec![], StatusCode::BAD_REQUEST, "cursor_ahead"),
            (
                "",
                vec![("last-event-id", "nope")],
                StatusCode::BAD_REQUEST,
                "invalid_cursor",
            ),
            (
                "?after=1",
                vec![(
                    "last-event-id",
                    "evt_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA:2",
                )],
                StatusCode::BAD_REQUEST,
                "cursor_conflict",
            ),
        ] {
            let mut all: Vec<(&str, &str)> = base_headers.to_vec();
            all.extend(headers);
            let resp = request(
                &app,
                "GET",
                &format!("/api/v1/runs/{}/events/stream{query}", run.id),
                &all,
                None,
            )
            .await;
            assert_eq!(resp.status(), status, "{query}");
            assert_eq!(json_body(resp).await["code"], code, "{query}");
        }

        // Retention advances the session watermark: after=0 is 410 with the
        // oldest seq and snapshot URL.
        db.conn()
            .unwrap()
            .execute(
                "UPDATE client_run_events SET created_at=1 WHERE run_id=?1",
                [run.id.as_str()],
            )
            .unwrap();
        assert_eq!(db.prune_client_events(100).unwrap(), 2);
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &base_headers,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::GONE);
        let body = json_body(resp).await;
        assert_eq!(body["code"], "cursor_expired");
        assert_eq!(body["oldest_available_seq"], "3");
        assert!(body["snapshot_url"].as_str().unwrap().contains("/snapshot"));

        // A run deleted by retention is 404 run_expired; an unknown id stays
        // not_found. Cross-user always 404 not_found.
        db.finalize_client_run(
            &run.id,
            zaobot_core::db::ClientTerminal::Completed {
                content: "先收尾".into(),
            },
        )
        .unwrap();
        let req2 = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "另一个",
            client_message_id: "cm_sse_cur2",
            permission: "read",
            idempotency_key: "sse-cur-key-2",
            request_fingerprint: "fp-sse-cur-2",
            device_id: None,
            attachments: &[],
            now: 1_001,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run: run2, .. } =
            db.send_client_message_run(&req2).unwrap()
        else {
            panic!("run2 create failed");
        };
        db.finalize_client_run(
            &run2.id,
            zaobot_core::db::ClientTerminal::Completed {
                content: "答".into(),
            },
        )
        .unwrap();
        db.conn()
            .unwrap()
            .execute(
                "UPDATE client_runs SET finished_at=1 WHERE id=?1",
                [run2.id.as_str()],
            )
            .unwrap();
        assert_eq!(db.prune_client_runs(100).unwrap(), 1);
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run2.id),
            &base_headers,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(resp).await["code"], "run_expired");
        for (path, status, code) in [
            (
                format!("/api/v1/runs/{}", run2.id),
                StatusCode::NOT_FOUND,
                "run_expired",
            ),
            (
                format!("/api/v1/runs/{}/events?after=0", run2.id),
                StatusCode::NOT_FOUND,
                "run_expired",
            ),
            (
                format!("/api/v1/runs/{}/snapshot", run2.id),
                StatusCode::GONE,
                "snapshot_expired",
            ),
        ] {
            let resp = request(&app, "GET", &path, &base_headers, None).await;
            assert_eq!(resp.status(), status, "{path}");
            assert_eq!(json_body(resp).await["code"], code, "{path}");
        }
        let resp = request(
            &app,
            "GET",
            "/api/v1/runs/run_unknown/events/stream?after=0",
            &base_headers,
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(json_body(resp).await["code"], "not_found");
    }

    #[tokio::test]
    async fn v1_sse_terminal_replay_last_event_id_and_no_duplicates() {
        let (state, db) = v1_state("sse-replay");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "sse-rep");
        let session = direct_session(&db, uid, &bot.id, "回放");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "回放",
            client_message_id: "cm_sse_rep",
            permission: "read",
            idempotency_key: "sse-rep-key",
            request_fingerprint: "fp-sse-rep",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("run create failed");
        };
        db.finalize_client_run(
            &run.id,
            zaobot_core::db::ClientTerminal::Completed {
                content: "答案".into(),
            },
        )
        .unwrap();
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(axum::http::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default(),
            "text/event-stream"
        );
        let text =
            String::from_utf8(to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        let seqs = sse_seqs(&text);
        assert_eq!(seqs, vec![1, 2, 3, 4], "终态流按 seq 升序后关闭");
        assert!(text.contains("event: run.queued"));
        assert!(text.contains("event: message.finalized"));
        assert!(text.contains("event: run.completed"));
        assert!(text.contains("id: evt_"));
        assert!(text.contains(":1\n"), "id 同时含 event id 与 seq");
        // Reconnect after seq 2 with the stored event id: only 3,4 are sent.
        let second = sse_data(&text)
            .into_iter()
            .find(|v| v["seq"] == "2")
            .unwrap();
        let event_id = second["id"].as_str().unwrap();
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
                ("last-event-id", &format!("{event_id}:2")),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let text =
            String::from_utf8(to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        assert_eq!(sse_seqs(&text), vec![3, 4], "重连不得重复 seq 2");
        // A mismatched event id at a retained seq is invalid_cursor.
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=2", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
                (
                    "last-event-id",
                    "evt_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB:2",
                ),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(json_body(resp).await["code"], "invalid_cursor");
    }

    #[tokio::test]
    async fn v1_sse_after_recovery_replays_terminal_event_and_closes() {
        let (state, db) = v1_state("sse-recovery");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "sse-rec");
        let session = direct_session(&db, uid, &bot.id, "重启");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "重启",
            client_message_id: "cm_sse_rec",
            permission: "read",
            idempotency_key: "sse-rec-key",
            request_fingerprint: "fp-sse-rec",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("run create failed");
        };
        // Startup recovery turns a queued run into cancelled and writes the
        // terminal event; SSE must replay it and close, never pretend online.
        db.recover_orphan_client_runs().unwrap();
        assert_eq!(
            db.get_client_run_any(&run.id).unwrap().unwrap().status,
            "cancelled"
        );
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let text =
            String::from_utf8(to_bytes(resp.into_body(), 1 << 20).await.unwrap().to_vec()).unwrap();
        assert!(text.contains("event: run.cancelled"), "{text}");
        assert_eq!(sse_seqs(&text).last().copied(), Some(4));
    }

    #[tokio::test]
    async fn v1_sse_connection_limit_is_four_per_device() {
        let (state, db) = v1_state("sse-limit");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "sse-lim");
        let session = direct_session(&db, uid, &bot.id, "限额");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "限额",
            client_message_id: "cm_sse_lim",
            permission: "read",
            idempotency_key: "sse-lim-key",
            request_fingerprint: "fp-sse-lim",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("run create failed");
        };
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let mut held = Vec::new();
        for _ in 0..4 {
            let resp = request(
                &app,
                "GET",
                &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
                &[
                    ("authorization", auth.as_str()),
                    ("x-zao-client-version", MIN_CLIENT_VERSION),
                ],
                None,
            )
            .await;
            assert_eq!(resp.status(), StatusCode::OK);
            held.push(resp);
        }
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(
            resp.headers()
                .get(axum::http::header::RETRY_AFTER)
                .is_some()
        );
        assert_eq!(json_body(resp).await["code"], "sse_connection_limit");
        drop(held);
        for _ in 0..150 {
            if state
                .client_sse_connections
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK, "断开后必须释放连接额度");
    }

    #[tokio::test]
    async fn sse_revoked_device_closes_with_error_frame() {
        let (state, db) = v1_state("sse-revoke");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, device_id) = seed_device(&db, uid, "sse-rev");
        let session = direct_session(&db, uid, &bot.id, "撤销");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "撤销",
            client_message_id: "cm_sse_rev",
            permission: "read",
            idempotency_key: "sse-rev-key",
            request_fingerprint: "fp-sse-rev",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("run create failed");
        };
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        db.revoke_client_device(
            uid,
            &device_id,
            zaobot_playbook::time::now_secs(),
            "user_revoked",
        )
        .unwrap();
        let body = tokio::time::timeout(
            std::time::Duration::from_secs(8),
            to_bytes(resp.into_body(), 1 << 20),
        )
        .await
        .expect("5 秒认证复核后必须关闭")
        .unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("event: error"), "{text}");
        assert!(text.contains("\"code\":\"device_revoked\""), "{text}");
    }

    #[tokio::test]
    async fn sse_live_delta_gap_control_then_terminal_close() {
        use futures_util::StreamExt;
        let (state, db) = v1_state("sse-gap");
        let uid = db
            .create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let bot = db.ensure_default_bot(uid).unwrap();
        let (access, _, _) = seed_device(&db, uid, "sse-gap");
        let session = direct_session(&db, uid, &bot.id, "gap");
        let req = zaobot_core::db::NewClientRunRequest {
            user_id: uid,
            bot_id: &bot.id,
            session_id: Some(&session.id),
            title: None,
            content: "gap",
            client_message_id: "cm_sse_gap",
            permission: "read",
            idempotency_key: "sse-gap-key",
            request_fingerprint: "fp-sse-gap",
            device_id: None,
            attachments: &[],
            now: 1_000,
        };
        let zaobot_core::db::ClientSendOutcome::Created { run, .. } =
            db.send_client_message_run(&req).unwrap()
        else {
            panic!("run create failed");
        };
        let app = crate::build_router(state.clone());
        let auth = format!("Bearer {access}");
        let resp = request(
            &app,
            "GET",
            &format!("/api/v1/runs/{}/events/stream?after=0", run.id),
            &[
                ("authorization", auth.as_str()),
                ("x-zao-client-version", MIN_CLIENT_VERSION),
            ],
            None,
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let mut stream = resp.into_body().into_data_stream();
        let mut text = String::new();
        read_sse_until(&mut stream, &mut text, "message.user.created").await;
        db.mark_client_run_delta_gap(&run.id, "event_budget", zaobot_playbook::time::now_secs())
            .unwrap();
        state.client_event_notify.notify_waiters();
        read_sse_until(&mut stream, &mut text, "message.delta_gap").await;
        let gap_block = text
            .split("\n\n")
            .find(|block| block.contains("event: message.delta_gap"))
            .unwrap();
        assert!(
            !gap_block.contains("id:"),
            "控制帧不得占用 event id：{gap_block}"
        );
        assert!(
            gap_block.contains("\"reason\":\"event_budget\""),
            "{gap_block}"
        );

        db.finalize_client_run(
            &run.id,
            zaobot_core::db::ClientTerminal::Completed {
                content: "答".into(),
            },
        )
        .unwrap();
        state.client_event_notify.notify_waiters();
        read_sse_until(&mut stream, &mut text, "event: run.completed").await;
        loop {
            match tokio::time::timeout(std::time::Duration::from_secs(3), stream.next()).await {
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(err))) => panic!("SSE body error: {err}"),
                Ok(None) => break,
                Err(_) => panic!("终态后 SSE 必须关闭"),
            }
        }
        assert!(text.contains("event: message.finalized"), "{text}");
    }
}
