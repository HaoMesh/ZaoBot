//! 两步验证（TOTP）与面板会话管理（M18-02）。
//!
//! 本模块只做后端：登录第二步、TOTP 开关、会话列表与踢人。
//! 登录第一步的「要不要第二步」在 `routes::login` 里判定；这里负责
//! 用 challenge 换 cookie（`login_totp`）。
//!
//! 界面（登录第二步、TOTP 设置页）留给后续前端任务；在界面落地前
//! 不要用 API 手工开启 TOTP，否则当前登录页不认识 `totp_required`。

use crate::auth::{AuthUser, COOKIE_NAME, ClientIp, IsHttps, read_cookie, verify_current_password};
use crate::error::{ApiError, ApiResult};
use crate::routes::{finish_login, login_internal};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::auth::hash_token;
use zaobot_core::totp::{self, Secret};
use zaobot_core::{CoreError, Result as CoreResult};

// ---------- 请求体 ----------

#[derive(Deserialize)]
pub struct LoginTotpReq {
    pub challenge: String,
    pub code: String,
}

/// 再认证：开启 TOTP 的第一步与第二步都要求当前密码。
/// 缺省空串而不是让 serde 直接 422——空密码也走同一条失败路径并写审计。
#[derive(Deserialize)]
pub struct SetupReq {
    #[serde(default)]
    pub password: String,
}

#[derive(Deserialize)]
pub struct EnableReq {
    #[serde(default)]
    pub password: String,
    pub code: String,
}

#[derive(Deserialize)]
pub struct DisableReq {
    pub password: String,
    pub code: String,
}

// ---------- 工具 ----------

/// 所有「验证失败」的响应都长这样：401、同一组字段，不说明失败在哪一步。
fn verification_error(message: &str) -> Response {
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": message,
            "hint": "连续失败 5 次会锁定 5 分钟",
        })),
    )
        .into_response()
}

/// 第二步 TOTP/恢复码错误。与密码错误同形，只是文案换成验证码。
fn code_error() -> Response {
    verification_error("验证码不正确")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn decrypt_secret(state: &AppState, enc: &str) -> CoreResult<Secret> {
    let blob =
        hex::decode(enc).map_err(|e| CoreError::Invalid(format!("TOTP 密钥密文损坏：{e}")))?;
    let plain = state.key.decrypt(&blob)?;
    Ok(Secret::from_bytes(plain))
}

fn encrypt_secret(state: &AppState, secret: &Secret) -> CoreResult<String> {
    Ok(hex::encode(state.key.encrypt(secret.as_bytes())?))
}

/// 会话 id：token 哈希前 8 位。只用于界面辨识，不能反推 token。
fn short_id(token_hash: &str) -> &str {
    &token_hash[..token_hash.len().min(8)]
}

fn valid_short_id(id: &str) -> bool {
    id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------- 登录第二步 ----------

/// `POST /api/auth/login/totp {challenge, code}`。
///
/// challenge 单次使用：取出即删，成功失败都作废。失败计入与第一步同一个
/// `LoginGuard`（`{ip}|{username}` 与 `{ip}|*`），不能因为多一步就多一条
/// 不计数通道。
pub async fn login_totp(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    IsHttps(secure): IsHttps,
    headers: HeaderMap,
    Json(req): Json<LoginTotpReq>,
) -> ApiResult<Response> {
    let challenge_id = req.challenge.trim();
    let code = req.code.trim();

    let entry = match state.challenges.take(challenge_id) {
        Some(entry) => entry,
        None => {
            // 不知道对应用户：只能按 IP 计数，防止拿随机 challenge 刷接口。
            state.guard.record_fail(&format!("{ip}|*"));
            return Ok(code_error());
        }
    };

    if entry.expires_at <= state.challenges.now() || !entry.user_verified {
        return Ok(code_error());
    }
    if entry.ip != ip {
        // 绑定不符：不提示绑定了什么，也不把这次算到用户名头上。
        return Ok(code_error());
    }

    let username = entry.username;
    if let Err(wait) = state.guard.check_login(&ip, &username) {
        return Err(ApiError::Locked { retry_after: wait });
    }

    let found = state.db.find_user(&username).map_err(login_internal)?;
    let Some((user, _)) = found else {
        // 两步之间用户被删了：与验证码错误同形。
        return Ok(code_error());
    };

    let totp = state
        .db
        .totp_state(user.id)
        .map_err(login_internal)?
        .filter(|t| t.enabled);
    let Some(totp) = totp else {
        return Ok(code_error());
    };

    // 密钥坏了不等于恢复码也坏了：解密失败只让 TOTP 这一路不通过，
    // 恢复码仍然按哈希独立校验。
    let totp_ok = match totp
        .secret_enc
        .as_deref()
        .map(|enc| decrypt_secret(&state, enc))
    {
        Some(Ok(secret)) => totp::verify(&secret, code, unix_now()),
        Some(Err(e)) => {
            tracing::error!(error = %e, user = %user.username, "TOTP 密钥解密失败");
            false
        }
        None => false,
    };
    // 只有 TOTP 不通过时才尝试恢复码；匹配成功即从库里移除（原子消费）。
    let recovery_ok = if totp_ok {
        false
    } else {
        state
            .db
            .consume_recovery_hash(user.id, &totp::hash_recovery_code(code))
            .map_err(login_internal)?
    };

    if !(totp_ok || recovery_ok) {
        let locked = state.guard.record_login_fail(&ip, &username);
        state
            .db
            .audit(
                None,
                Some(&username),
                Some(&ip),
                "login_failed",
                Some(&format!("totp;locked={locked}")),
            )
            .map_err(login_internal)?;
        return Ok(code_error());
    }

    // 第二步成功才清「IP + 用户名」的失败计数。
    state.guard.clear(&format!("{ip}|{username}"));
    let user_agent = headers.get("user-agent").and_then(|v| v.to_str().ok());
    finish_login(&state, &user, &ip, user_agent, secure)
}

// ---------- 管理接口 ----------

/// `POST /api/auth/totp/setup {password}`。生成密钥并加密写入 `totp_secret_enc`，
/// `enabled` 仍为 0。重复调用会覆盖未启用的密钥；已启用时拒绝。
///
/// 必须带当前密码：被盗会话不能静默给账号挂上攻击者的验证器。
pub async fn setup(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<SetupReq>,
) -> ApiResult<Json<Value>> {
    verify_current_password(&state, &who, &ip, &req.password, "totp_setup").await?;

    let (user, _) = state
        .db
        .find_user(&who.username)?
        .ok_or(ApiError::Unauthorized)?;
    let current = state.db.totp_state(user.id)?.unwrap_or_default();
    if current.enabled {
        return Err(ApiError::BadRequest("两步验证已启用，请先关闭".into()));
    }

    let secret = Secret::generate();
    let enc = encrypt_secret(&state, &secret)?;
    state.db.set_totp_secret(user.id, &enc)?;

    Ok(Json(json!({
        "secret": secret.to_base32(),
        "uri": totp::otpauth_uri(&secret, &user.username),
    })))
}

/// `POST /api/auth/totp/enable {password, code}`。用刚生成的密钥验一次码；
/// 通过后启用并**一次性**返回 10 个恢复码（库里只留哈希）。
///
/// 密码先于验证码校验：错误密码不消费验证码、不改任何状态。
pub async fn enable(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<EnableReq>,
) -> ApiResult<Response> {
    verify_current_password(&state, &who, &ip, &req.password, "totp_enable").await?;

    let (user, _) = state
        .db
        .find_user(&who.username)?
        .ok_or(ApiError::Unauthorized)?;
    let current = state.db.totp_state(user.id)?.unwrap_or_default();
    if current.enabled {
        return Err(ApiError::BadRequest("两步验证已启用".into()));
    }
    let Some(enc) = current.secret_enc.as_deref() else {
        return Err(ApiError::BadRequest("请先调用 setup 获取密钥".into()));
    };

    let secret = decrypt_secret(&state, enc)?;
    if !totp::verify(&secret, &req.code, unix_now()) {
        return Ok(code_error());
    }

    let codes = totp::generate_recovery_codes(totp::RECOVERY_CODE_COUNT);
    let hashes: Vec<String> = codes.iter().map(|c| totp::hash_recovery_code(c)).collect();
    state.db.enable_totp(user.id, &hashes)?;
    state.db.audit(
        Some(user.id),
        Some(&user.username),
        Some(&ip),
        "totp_enabled",
        None,
    )?;

    Ok(Json(json!({ "ok": true, "recovery_codes": codes })).into_response())
}

/// `POST /api/auth/totp/disable {password, code}`。密码 + TOTP 码（或恢复码）。
pub async fn disable(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<DisableReq>,
) -> ApiResult<Response> {
    let (user, password_hash) = state
        .db
        .find_user(&who.username)?
        .ok_or(ApiError::Unauthorized)?;
    let current = state.db.totp_state(user.id)?.unwrap_or_default();
    if !current.enabled {
        return Err(ApiError::BadRequest("两步验证未启用".into()));
    }

    // 密码与验证码在同一个 401 里回答：不告诉攻击者「密码对了、码错了」。
    let password_ok = state
        .pw_gate
        .verify(req.password.clone(), password_hash)
        .await?;

    let mut code_ok = false;
    if password_ok {
        if let Some(enc) = current.secret_enc.as_deref() {
            match decrypt_secret(&state, enc) {
                Ok(secret) => code_ok = totp::verify(&secret, &req.code, unix_now()),
                Err(e) => {
                    tracing::error!(error = %e, user = %user.username, "TOTP 密钥解密失败");
                }
            }
        }
        if !code_ok {
            code_ok = state
                .db
                .consume_recovery_hash(user.id, &totp::hash_recovery_code(&req.code))?;
        }
    }

    if !(password_ok && code_ok) {
        return Ok(verification_error("密码或验证码不正确"));
    }

    state.db.disable_totp(user.id)?;
    state.db.audit(
        Some(user.id),
        Some(&user.username),
        Some(&ip),
        "totp_disabled",
        None,
    )?;
    Ok(Json(json!({ "ok": true })).into_response())
}

/// `GET /api/auth/totp/status`。
pub async fn status(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<Json<Value>> {
    let current = state.db.totp_state(who.user_id)?.unwrap_or_default();
    Ok(Json(json!({
        "enabled": current.enabled,
        "recovery_left": current.recovery_hashes.len(),
    })))
}

// ---------- 会话管理 ----------

/// `GET /api/auth/sessions`。只返回当前用户、未过期的会话。
pub async fn sessions_list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let current_hash = read_cookie(&headers, COOKIE_NAME).map(|t| hash_token(&t));
    let rows = state.db.list_sessions(who.user_id)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|s| {
            json!({
                "id": short_id(&s.token_hash),
                "created_at": s.created_at,
                "last_seen_at": s.last_seen_at,
                "ip": s.ip,
                "user_agent": s.user_agent,
                "current": current_hash.as_deref() == Some(s.token_hash.as_str()),
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

/// `DELETE /api/auth/sessions/{id}`。别人的 id 与不存在的 id 同样是 404。
pub async fn sessions_revoke_one(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let id = id.trim().to_ascii_lowercase();
    if !valid_short_id(&id) {
        return Err(ApiError::NotFound("该会话".into()));
    }
    if !state.db.delete_session_by_prefix(who.user_id, &id)? {
        return Err(ApiError::NotFound("该会话".into()));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "session_revoked",
        Some(&format!("id={id} 单个")),
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /api/auth/sessions`。踢掉除当前之外的全部。
pub async fn sessions_revoke_all(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let Some(token) = read_cookie(&headers, COOKIE_NAME) else {
        // AuthUser 已经证明 cookie 有效，这里取不到只可能是头被中间件改过。
        return Err(ApiError::Unauthorized);
    };
    let revoked = state
        .db
        .delete_other_sessions(who.user_id, &hash_token(&token))?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "session_revoked",
        Some(&format!("全部，踢掉 {revoked} 个（保留当前）")),
    )?;
    Ok(Json(json!({ "ok": true, "revoked": revoked })))
}

// ---------- 测试 ----------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::ChallengeStore;
    use axum::body::Body;
    use axum::extract::ConnectInfo;
    use axum::http::Request;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use tower::ServiceExt;
    use zaobot_core::auth::hash_password;
    use zaobot_core::model::Identity;

    const PASSWORD: &str = "Admin-12345";

    struct Fixture {
        app: axum::Router,
        state: AppState,
        db: zaobot_core::Db,
        user_id: i64,
    }

    fn fixture(tag: &str) -> Fixture {
        fixture_with(tag, ChallengeStore::new())
    }

    /// 时钟必须在 `build_router` **之前**换好：router 拿到的是 AppState 的克隆，
    /// 之后再改 `state.challenges` 字段不会影响 router 里的那一份。
    fn fixture_with(tag: &str, challenges: ChallengeStore) -> Fixture {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let user_id = db
            .create_user("admin", &hash_password(PASSWORD).unwrap(), false)
            .unwrap();
        let mut state = AppState::for_test(cfg, db.clone());
        state.challenges = Arc::new(challenges);
        let app = crate::build_router(state.clone());
        Fixture {
            app,
            state,
            db,
            user_id,
        }
    }

    fn who(f: &Fixture) -> Identity {
        Identity {
            user_id: f.user_id,
            username: "admin".into(),
            must_change_password: false,
        }
    }

    async fn call_setup(f: &Fixture, password: &str) -> ApiResult<Json<Value>> {
        setup(
            State(f.state.clone()),
            AuthUser(who(f)),
            ClientIp("local".into()),
            Json(SetupReq {
                password: password.into(),
            }),
        )
        .await
    }

    async fn call_enable(f: &Fixture, password: &str, code: &str) -> ApiResult<Response> {
        enable(
            State(f.state.clone()),
            AuthUser(who(f)),
            ClientIp("local".into()),
            Json(EnableReq {
                password: password.into(),
                code: code.into(),
            }),
        )
        .await
    }

    /// 直接把 TOTP 打开（测试用，模拟「已完成注册」）。
    fn enable_totp(f: &Fixture) -> Secret {
        let secret = Secret::generate();
        f.db.set_totp_secret(f.user_id, &encrypt_secret(&f.state, &secret).unwrap())
            .unwrap();
        f.db.enable_totp(f.user_id, &[]).unwrap();
        secret
    }

    fn post(uri: &str, body: Value, peer: Option<[u8; 4]>) -> Request<Body> {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(ip) = peer {
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((ip, 40000))));
        }
        req
    }

    fn get(uri: &str, cookie: &str, peer: Option<[u8; 4]>) -> Request<Body> {
        let mut req = Request::builder()
            .uri(uri)
            .header("cookie", cookie)
            .body(Body::empty())
            .unwrap();
        if let Some(ip) = peer {
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((ip, 40000))));
        }
        req
    }

    fn delete_req(uri: &str, cookie: &str, peer: Option<[u8; 4]>) -> Request<Body> {
        let mut req = Request::builder()
            .method("DELETE")
            .uri(uri)
            .header("cookie", cookie)
            .body(Body::empty())
            .unwrap();
        if let Some(ip) = peer {
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from((ip, 40000))));
        }
        req
    }

    async fn call(app: &axum::Router, req: Request<Body>) -> Response {
        app.clone().oneshot(req).await.unwrap()
    }

    async fn body_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    fn cookie_of(resp: &Response) -> String {
        resp.headers()
            .get("set-cookie")
            .expect("登录成功必须带 Set-Cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn login(f: &Fixture, peer: Option<[u8; 4]>) -> Response {
        call(
            &f.app,
            post(
                "/api/auth/login",
                json!({"username": "admin", "password": PASSWORD}),
                peer,
            ),
        )
        .await
    }

    async fn step1_challenge(f: &Fixture, peer: Option<[u8; 4]>) -> Response {
        let resp = login(f, peer).await;
        assert_eq!(resp.status(), StatusCode::OK);
        resp
    }

    /// 从 login 响应里拿 challenge。
    async fn challenge_of(resp: Response) -> String {
        let v = body_json(resp).await;
        assert_eq!(v["totp_required"], true, "已开 TOTP 时必须要求第二步");
        v["challenge"].as_str().unwrap().to_string()
    }

    async fn step2(f: &Fixture, challenge: &str, code: &str, peer: Option<[u8; 4]>) -> Response {
        call(
            &f.app,
            post(
                "/api/auth/login/totp",
                json!({"challenge": challenge, "code": code}),
                peer,
            ),
        )
        .await
    }

    // ---------- 登录两步 ----------

    #[tokio::test]
    async fn login_without_totp_is_unchanged() {
        let f = fixture("totp_login_plain");
        let resp = login(&f, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["user"]["username"], "admin");
        assert!(v["totp_required"].is_null());
    }

    #[tokio::test]
    async fn login_with_totp_returns_challenge_and_no_cookie() {
        let f = fixture("totp_login_challenge");
        enable_totp(&f);
        let resp = login(&f, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers().get("set-cookie").is_none(),
            "第一步不能发 cookie"
        );
        let v = body_json(resp).await;
        assert_eq!(v["totp_required"], true);
        let challenge = v["challenge"].as_str().unwrap();
        assert_eq!(challenge.len(), 64);
        assert!(challenge.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(f.state.challenges.len(), 1);
    }

    #[tokio::test]
    async fn second_step_completes_login() {
        let f = fixture("totp_login_ok");
        let secret = enable_totp(&f);
        let challenge = challenge_of(step1_challenge(&f, None).await).await;
        let code = totp::code_at(&secret, unix_now());
        let resp = step2(&f, &challenge, &code, None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = cookie_of(&resp);
        let v = body_json(resp).await;
        assert_eq!(v["user"]["username"], "admin");

        let me = call(&f.app, get("/api/auth/me", &cookie, None)).await;
        assert_eq!(me.status(), StatusCode::OK);
        assert!(f.state.challenges.is_empty(), "challenge 用过即删");
    }

    #[tokio::test]
    async fn challenge_is_single_use() {
        let f = fixture("totp_challenge_single");
        let secret = enable_totp(&f);
        let challenge = challenge_of(step1_challenge(&f, None).await).await;
        let code = totp::code_at(&secret, unix_now());

        assert_eq!(
            step2(&f, &challenge, &code, None).await.status(),
            StatusCode::OK
        );
        let again = step2(&f, &challenge, &code, None).await;
        assert_eq!(
            again.status(),
            StatusCode::UNAUTHORIZED,
            "同一个 challenge 不能再用"
        );
    }

    #[tokio::test]
    async fn challenge_expires_with_injected_clock() {
        // clock 闭包与 `t` 共享同一个 AtomicI64：fixture 建好之后推进 `t`，
        // router 里的 ChallengeStore 也会看到新时间。
        let t = Arc::new(AtomicI64::new(1_000_000));
        let store = ChallengeStore::with_clock({
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        });
        let f = fixture_with("totp_challenge_expiry", store);
        let secret = enable_totp(&f);

        let challenge = challenge_of(step1_challenge(&f, None).await).await;
        t.fetch_add(crate::state::CHALLENGE_TTL_SECS + 1, Ordering::SeqCst);

        let code = totp::code_at(&secret, unix_now());
        let resp = step2(&f, &challenge, &code, None).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "超过 120 秒的 challenge 必须失效，即便码本身有效"
        );
        assert!(f.state.challenges.is_empty(), "过期 challenge 也要取出即删");
    }

    #[tokio::test]
    async fn challenge_is_bound_to_ip() {
        let f = fixture("totp_challenge_ip");
        let secret = enable_totp(&f);
        let challenge = challenge_of(step1_challenge(&f, Some([203, 0, 113, 7])).await).await;
        let code = totp::code_at(&secret, unix_now());

        let wrong_ip = step2(&f, &challenge, &code, Some([198, 51, 100, 9])).await;
        assert_eq!(wrong_ip.status(), StatusCode::UNAUTHORIZED);

        // 绑定不符也会消费掉这个 challenge：换回原 IP 也不能再用。
        let same_ip = step2(&f, &challenge, &code, Some([203, 0, 113, 7])).await;
        assert_eq!(same_ip.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn totp_failures_count_toward_the_same_lockout() {
        let f = fixture("totp_lockout");
        enable_totp(&f);
        for i in 0..5 {
            let resp = login(&f, None).await;
            assert_eq!(resp.status(), StatusCode::OK, "第 {i} 次第一步应通过");
            let challenge = challenge_of(resp).await;
            let bad = step2(&f, &challenge, "000000", None).await;
            assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);
        }
        let locked = login(&f, None).await;
        assert_eq!(
            locked.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "第二步连错 5 次后，第一步也必须被锁"
        );
    }

    #[tokio::test]
    async fn recovery_code_completes_login_once_then_is_gone() {
        let f = fixture("totp_recovery_login");
        let codes = totp::generate_recovery_codes(10);
        let hashes: Vec<String> = codes.iter().map(|c| totp::hash_recovery_code(c)).collect();
        f.db.set_totp_secret(f.user_id, "pending").unwrap();
        f.db.enable_totp(f.user_id, &hashes).unwrap();

        let challenge = challenge_of(step1_challenge(&f, None).await).await;
        let resp = step2(&f, &challenge, &codes[3], None).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = cookie_of(&resp);

        let st = status(State(f.state.clone()), AuthUser(who(&f)))
            .await
            .unwrap();
        assert_eq!(st.0["recovery_left"], 9, "恢复码用掉一个");

        let challenge = challenge_of(step1_challenge(&f, None).await).await;
        let reuse = step2(&f, &challenge, &codes[3], None).await;
        assert_eq!(reuse.status(), StatusCode::UNAUTHORIZED, "恢复码不能复用");

        // 刚登录的会话仍然有效。
        let me = call(&f.app, get("/api/auth/me", &cookie, None)).await;
        assert_eq!(me.status(), StatusCode::OK);
    }

    // ---------- 管理接口 ----------

    #[tokio::test]
    async fn setup_requires_current_password_and_audits_failure() {
        let f = fixture("totp_setup_reauth");
        let err = call_setup(&f, "wrong-password").await.unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed));
        assert!(
            f.db.totp_state(f.user_id)
                .unwrap()
                .unwrap()
                .secret_enc
                .is_none(),
            "错误密码不能写密钥"
        );
        let rows = f.db.recent_audit(10).unwrap();
        let entry = rows
            .iter()
            .find(|r| r.action == "reauth_failed")
            .expect("再认证失败必须写审计");
        assert_eq!(entry.detail.as_deref(), Some("totp_setup"));

        // 空密码走同一条失败路径。
        assert!(call_setup(&f, "").await.is_err());
        assert!(
            f.db.totp_state(f.user_id)
                .unwrap()
                .unwrap()
                .secret_enc
                .is_none()
        );

        // 失败不增加登录锁定计数：紧接着正确密码登录仍然是 200。
        let resp = login(&f, None).await;
        assert_eq!(resp.status(), StatusCode::OK, "再认证失败不能触发登录锁定");
    }

    #[tokio::test]
    async fn setup_returns_uri_and_stores_encrypted_secret() {
        let f = fixture("totp_setup");
        let Json(v) = call_setup(&f, PASSWORD).await.unwrap();
        let secret = v["secret"].as_str().unwrap();
        assert_eq!(secret.len(), 32);
        assert!(
            secret
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        );
        assert_eq!(
            v["uri"].as_str().unwrap(),
            format!("otpauth://totp/ZaoBot:admin?secret={secret}&issuer=ZaoBot&digits=6&period=30")
        );

        let st = f.db.totp_state(f.user_id).unwrap().unwrap();
        let enc = st.secret_enc.expect("密钥必须入库");
        assert!(!st.enabled, "setup 不能顺手启用");
        assert_ne!(enc, secret, "库里不能是明文");
        let decrypted = decrypt_secret(&f.state, &enc).unwrap();
        assert_eq!(decrypted.to_base32(), secret);
    }

    #[tokio::test]
    async fn setup_overwrites_pending_secret_but_is_rejected_when_enabled() {
        let f = fixture("totp_setup_twice");
        let Json(first) = call_setup(&f, PASSWORD).await.unwrap();
        let Json(second) = call_setup(&f, PASSWORD).await.unwrap();
        assert_ne!(first["secret"], second["secret"], "重复 setup 应当覆盖");

        enable_totp(&f);
        let err = call_setup(&f, PASSWORD).await.unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
    }

    #[tokio::test]
    async fn enable_requires_password_and_rejects_wrong_or_empty() {
        let f = fixture("totp_enable_reauth");
        let Json(v) = call_setup(&f, PASSWORD).await.unwrap();
        let secret = Secret::from_base32(v["secret"].as_str().unwrap()).unwrap();
        let code = totp::code_at(&secret, unix_now());

        for wrong in ["wrong-password", ""] {
            let err = call_enable(&f, wrong, &code).await.unwrap_err();
            assert!(matches!(err, ApiError::ReauthFailed));
            let st = f.db.totp_state(f.user_id).unwrap().unwrap();
            assert!(!st.enabled, "错误/空密码不能启用");
            assert!(st.secret_enc.is_some(), "错误密码不能清掉待启用密钥");
        }
        // 两次失败各有一条审计，且 detail 只有范围、没有口令。
        let audits: Vec<_> =
            f.db.recent_audit(10)
                .unwrap()
                .into_iter()
                .filter(|r| r.action == "reauth_failed")
                .collect();
        assert_eq!(audits.len(), 2);
        for row in audits {
            let detail = row.detail.unwrap_or_default();
            assert_eq!(detail, "totp_enable");
            assert!(!detail.contains(PASSWORD), "审计不能带口令");
        }

        // 正确密码 + 正确验证码仍然通过。
        let resp = call_enable(&f, PASSWORD, &code).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn enable_rejects_wrong_code() {
        let f = fixture("totp_enable_bad");
        let _ = call_setup(&f, PASSWORD).await.unwrap();
        let resp = call_enable(&f, PASSWORD, "abcdef").await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(!f.db.totp_state(f.user_id).unwrap().unwrap().enabled);
    }

    #[tokio::test]
    async fn enable_returns_ten_recovery_codes_and_enabled_status() {
        let f = fixture("totp_enable_ok");
        let Json(v) = call_setup(&f, PASSWORD).await.unwrap();
        let secret = Secret::from_base32(v["secret"].as_str().unwrap()).unwrap();
        let code = totp::code_at(&secret, unix_now());

        let resp = call_enable(&f, PASSWORD, &code).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        let codes = body["recovery_codes"].as_array().unwrap();
        assert_eq!(codes.len(), 10);
        assert!(
            codes.iter().all(|c| c.as_str().unwrap().len() == 10),
            "每个恢复码 10 位"
        );

        assert!(f.db.totp_state(f.user_id).unwrap().unwrap().enabled);
        let st = status(State(f.state.clone()), AuthUser(who(&f)))
            .await
            .unwrap();
        assert_eq!(st.0["enabled"], true);
        assert_eq!(st.0["recovery_left"], 10);

        // 已启用后再次 enable 是 400，且不会重新发码。
        let err = call_enable(&f, PASSWORD, "123456").await.unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
    }

    #[tokio::test]
    async fn disable_requires_password_and_code_and_clears_everything() {
        let f = fixture("totp_disable");
        let secret = enable_totp(&f);

        let wrong_password = disable(
            State(f.state.clone()),
            AuthUser(who(&f)),
            ClientIp("local".into()),
            Json(DisableReq {
                password: "wrong-password".into(),
                code: totp::code_at(&secret, unix_now()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(wrong_password.status(), StatusCode::UNAUTHORIZED);
        assert!(f.db.totp_state(f.user_id).unwrap().unwrap().enabled);

        let wrong_code = disable(
            State(f.state.clone()),
            AuthUser(who(&f)),
            ClientIp("local".into()),
            Json(DisableReq {
                password: PASSWORD.into(),
                code: "000000".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(wrong_code.status(), StatusCode::UNAUTHORIZED);

        let ok = disable(
            State(f.state.clone()),
            AuthUser(who(&f)),
            ClientIp("local".into()),
            Json(DisableReq {
                password: PASSWORD.into(),
                code: totp::code_at(&secret, unix_now()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);

        let st = f.db.totp_state(f.user_id).unwrap().unwrap();
        assert!(!st.enabled);
        assert!(st.secret_enc.is_none());
        assert!(st.recovery_hashes.is_empty());
    }

    #[tokio::test]
    async fn status_reports_disabled_with_zero_recovery_codes() {
        let f = fixture("totp_status_off");
        let st = status(State(f.state.clone()), AuthUser(who(&f)))
            .await
            .unwrap();
        assert_eq!(st.0["enabled"], false);
        assert_eq!(st.0["recovery_left"], 0);
    }

    #[tokio::test]
    async fn audit_records_totp_and_session_actions() {
        let f = fixture("totp_audit");
        let secret = enable_totp(&f);
        // 手工补一条启用审计（enable_totp 是测试捷径，不走 HTTP）。
        f.db.audit(
            Some(f.user_id),
            Some("admin"),
            Some("local"),
            "totp_enabled",
            None,
        )
        .unwrap();
        assert_eq!(
            disable(
                State(f.state.clone()),
                AuthUser(who(&f)),
                ClientIp("local".into()),
                Json(DisableReq {
                    password: PASSWORD.into(),
                    code: totp::code_at(&secret, unix_now()),
                }),
            )
            .await
            .unwrap()
            .status(),
            StatusCode::OK
        );

        let actions: Vec<String> =
            f.db.recent_audit(20)
                .unwrap()
                .into_iter()
                .map(|r| r.action)
                .collect();
        assert!(actions.contains(&"totp_enabled".to_string()));
        assert!(actions.contains(&"totp_disabled".to_string()));
    }

    // ---------- 会话管理 ----------

    #[tokio::test]
    async fn sessions_list_marks_current_and_hides_token() {
        let f = fixture("sessions_list");
        let resp = login(&f, None).await;
        let cookie = cookie_of(&resp);
        let token = cookie.split('=').nth(1).unwrap();
        let expected_id = &hash_token(token)[..8];

        let resp = call(&f.app, get("/api/auth/sessions", &cookie, None)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], expected_id);
        assert_eq!(items[0]["current"], true);
        assert!(items[0]["created_at"].as_i64().unwrap() > 0);
        assert!(
            items[0]["last_seen_at"].as_i64().unwrap() > 0,
            "列表请求本身会先把 last_seen 写一次"
        );
    }

    #[tokio::test]
    async fn sessions_revoke_single() {
        let f = fixture("sessions_revoke_one");
        let first = cookie_of(&login(&f, None).await);
        let second = cookie_of(&login(&f, None).await);
        let second_id = hash_token(second.split('=').nth(1).unwrap())[..8].to_string();

        let resp = call(
            &f.app,
            delete_req(&format!("/api/auth/sessions/{second_id}"), &first, None),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["ok"].as_bool(), Some(true));

        // 被踢的会话失效，当前会话还在。
        let dead = call(&f.app, get("/api/auth/me", &second, None)).await;
        assert_eq!(dead.status(), StatusCode::UNAUTHORIZED);
        let alive = call(&f.app, get("/api/auth/me", &first, None)).await;
        assert_eq!(alive.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn sessions_revoke_all_keeps_current() {
        let f = fixture("sessions_revoke_all");
        let first = cookie_of(&login(&f, None).await);
        let second = cookie_of(&login(&f, None).await);
        let third = cookie_of(&login(&f, None).await);

        let resp = call(&f.app, delete_req("/api/auth/sessions", &first, None)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(body_json(resp).await["revoked"], 2);

        for gone in [&second, &third] {
            let r = call(&f.app, get("/api/auth/me", gone, None)).await;
            assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        }
        let alive = call(&f.app, get("/api/auth/me", &first, None)).await;
        assert_eq!(alive.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn sessions_revoke_foreign_or_invalid_id_is_404() {
        let f = fixture("sessions_revoke_owner");
        f.db.create_user("bob", &hash_password(PASSWORD).unwrap(), false)
            .unwrap();
        let admin = cookie_of(&login(&f, None).await);
        let bob_resp = call(
            &f.app,
            post(
                "/api/auth/login",
                json!({"username": "bob", "password": PASSWORD}),
                None,
            ),
        )
        .await;
        let bob = cookie_of(&bob_resp);
        let bob_id = hash_token(bob.split('=').nth(1).unwrap())[..8].to_string();

        let foreign = call(
            &f.app,
            delete_req(&format!("/api/auth/sessions/{bob_id}"), &admin, None),
        )
        .await;
        assert_eq!(
            foreign.status(),
            StatusCode::NOT_FOUND,
            "别人的 id 按不存在处理"
        );
        let bob_still = call(&f.app, get("/api/auth/me", &bob, None)).await;
        assert_eq!(bob_still.status(), StatusCode::OK, "别人的会话不能被踢");

        for bad in ["nothex12", "zzzzzzzz", "1234"] {
            let r = call(
                &f.app,
                delete_req(&format!("/api/auth/sessions/{bad}"), &admin, None),
            )
            .await;
            assert_eq!(r.status(), StatusCode::NOT_FOUND, "`{bad}` 应当是 404");
        }
    }

    #[tokio::test]
    async fn last_seen_is_updated_by_authenticated_requests() {
        let f = fixture("sessions_last_seen");
        let cookie = cookie_of(&login(&f, None).await);
        let before = f.db.list_sessions(f.user_id).unwrap()[0].last_seen_at;
        assert_eq!(before, 0, "刚登录时还没有活动时间");

        let r = call(&f.app, get("/api/auth/me", &cookie, None)).await;
        assert_eq!(r.status(), StatusCode::OK);
        let after = f.db.list_sessions(f.user_id).unwrap()[0].last_seen_at;
        assert!(after > 0, "鉴权成功应当写一次 last_seen_at");
    }
}
