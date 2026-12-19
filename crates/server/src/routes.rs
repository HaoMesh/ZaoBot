use crate::auth::{
    AuthUser, ClientIp, IsHttps, clear_cookie, read_cookie, session_cookie, session_ttl,
};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::SET_COOKIE;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use std::sync::OnceLock;
use zaobot_core::auth::{generate_token, hash_password, hash_token, validate_password_strength};
use zaobot_core::model::User;

// ---------- 请求体 ----------

#[derive(Deserialize)]
pub struct LoginReq {
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct ChangePasswordReq {
    pub current: String,
    pub next: String,
}

// ---------- 公开 ----------

pub async fn health(State(state): State<AppState>) -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_secs": state.started.elapsed().as_secs(),
    }))
}

pub async fn login(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    IsHttps(secure): IsHttps,
    headers: HeaderMap,
    Json(req): Json<LoginReq>,
) -> ApiResult<Response> {
    let username = req.username.trim().to_string();

    if username.is_empty() || req.password.is_empty() {
        return Err(ApiError::BadRequest("用户名和密码不能为空".into()));
    }

    if let Err(retry_after) = state.guard.check_login(&ip, &username) {
        state
            .db
            .audit(None, Some(&username), Some(&ip), "login_locked", None)
            .map_err(login_internal)?;
        return Err(ApiError::Locked { retry_after });
    }

    let found = state.db.find_user(&username).map_err(login_internal)?;

    // 用户不存在与密码错误走同一条失败路径、返回同一句话。
    // 用户不存在时也对一个假哈希做一次真的 Argon2 校验：否则响应时间
    // 直接说明了答案。
    let ok = match &found {
        Some((_, hash)) => {
            state
                .pw_gate
                .verify(req.password.clone(), hash.clone())
                .await?
        }
        None => {
            let _ = state
                .pw_gate
                .verify(req.password.clone(), dummy_hash().to_string())
                .await?;
            false
        }
    };

    if !ok {
        let locked = state.guard.record_login_fail(&ip, &username);
        state
            .db
            .audit(
                None,
                Some(&username),
                Some(&ip),
                "login_failed",
                Some(&format!("locked={locked}")),
            )
            .map_err(login_internal)?;
        return Err(ApiError::BadCredentials);
    }

    let (user, _) = found.expect("上面已确认存在");

    // 已开两步验证：只签发 challenge，不发 cookie、不写 login 审计。
    //
    // 这里**故意不清** `{ip}|{username}` 的失败计数：清点是第二步成功后的
    // 事。否则知道密码、不知道 TOTP 的人可以「登录一次（清计数）+ 猜一次码」
    // 无限循环，第二步的锁定形同虚设。
    let totp = state.db.totp_state(user.id).map_err(login_internal)?;
    if let Some(t) = totp.filter(|t| t.enabled) {
        if t.secret_enc.is_none() {
            // 不一致状态（只可能来自外部改库）：记日志、按未启用的账号处理，
            // 不把用户锁在门外。
            tracing::warn!(user = %user.username, "两步验证已启用但密钥缺失，按未启用处理");
        } else {
            let challenge = state.challenges.issue(&user.username, &ip, true);
            return Ok(Json(json!({
                "totp_required": true,
                "challenge": challenge,
            }))
            .into_response());
        }
    }

    // 只清「IP + 用户名」。按 IP 的累计失败不清——换个用户名接着试的人
    // 不该因为一次成功登录就被赦免。
    state.guard.clear(&format!("{ip}|{username}"));
    finish_login(
        &state,
        &user,
        &ip,
        header_str(&headers, "user-agent"),
        secure,
    )
}

/// 第一步（或第二步 TOTP）验证通过后的共同收尾：建会话、写 `login` 审计、
/// 返回带 cookie 的响应。两步登录拿到的是同一种结果，避免出现两种登录形态。
pub(crate) fn finish_login(
    state: &AppState,
    user: &User,
    ip: &str,
    user_agent: Option<&str>,
    secure: bool,
) -> ApiResult<Response> {
    let token = generate_token();
    state
        .db
        .create_session(
            user.id,
            &hash_token(&token),
            session_ttl(),
            Some(ip),
            user_agent,
        )
        .map_err(login_internal)?;
    state.db.touch_login(user.id).map_err(login_internal)?;
    state
        .db
        .audit(Some(user.id), Some(&user.username), Some(ip), "login", None)
        .map_err(login_internal)?;

    // 重新读一次，让响应里的 last_login_at 反映本次登录
    let fresh = state
        .db
        .find_user(&user.username)
        .map_err(login_internal)?
        .map(|(u, _)| u)
        .unwrap_or_else(|| user.clone());

    let mut resp = Json(json!({ "user": fresh })).into_response();
    resp.headers_mut()
        .insert(SET_COOKIE, session_cookie(&token, secure));
    Ok(resp)
}

/// 登录接口面对的是未认证的人：数据库报错、审计写入失败一律换成一句话，
/// 细节只进日志。别的接口不这样做——那里的细节对已登录的管理员有用。
pub(crate) fn login_internal(e: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %e, "登录服务内部错误");
    ApiError::Internal("登录服务暂时不可用".into())
}

/// 假哈希。进程级懒初始化一次——每次请求现算反而让「用户不存在」更慢，
/// 方向反了。
fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| hash_password("zaobot-m12-03-timing-dummy").expect("假哈希计算不该失败"))
}

// ---------- 需要登录 ----------

pub async fn logout(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    IsHttps(secure): IsHttps,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if let Some(token) = read_cookie(&headers, crate::auth::COOKIE_NAME) {
        state.db.delete_session(&hash_token(&token))?;
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "logout",
        None,
    )?;

    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(SET_COOKIE, clear_cookie(secure));
    Ok(resp)
}

/// 当前登录身份。API Key 的身份是 `api:<name>`，users 表里没有这一行，
/// `must_change_password` 恒为 false（Key 不经过改密闸）。
pub async fn me(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<impl IntoResponse> {
    let user = match state.db.find_user(&who.username)? {
        Some((user, _)) => json!({
            "user_id": user.id,
            "username": user.username,
            "must_change_password": user.must_change_password,
            "created_at": user.created_at,
            "last_login_at": user.last_login_at,
        }),
        None => json!({
            "user_id": who.user_id,
            "username": who.username,
            "must_change_password": who.must_change_password,
        }),
    };
    Ok(Json(json!({ "user": user })))
}

pub async fn change_password(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    IsHttps(secure): IsHttps,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordReq>,
) -> ApiResult<Response> {
    let (user, current_hash) = state
        .db
        .find_user(&who.username)?
        .ok_or(ApiError::Unauthorized)?;

    if !state
        .pw_gate
        .verify(req.current.clone(), current_hash)
        .await?
    {
        state.db.audit(
            Some(who.user_id),
            Some(&who.username),
            Some(&ip),
            "password_change_failed",
            None,
        )?;
        return Err(ApiError::BadRequest("当前密码不正确".into()));
    }
    validate_password_strength(&req.next)?;

    if req.current == req.next {
        return Err(ApiError::BadRequest("新密码不能与当前密码相同".into()));
    }

    let new_hash = state.pw_gate.hash(req.next.clone()).await?;
    state.db.set_password(user.id, &new_hash, true)?;

    // 全量踢下线，然后给当前浏览器发新会话——改密后其他设备必须失效
    state.db.delete_user_sessions(user.id)?;
    // ZAO-03A：改密同时撤销该用户全部设备与设备 token；设备行保留审计。
    let revoked_devices = match state.db.revoke_client_devices_for_user(
        user.id,
        zaobot_playbook::time::now_secs(),
        "password_changed",
    ) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!(error = %e, user_id = user.id, "改密撤销设备失败");
            0
        }
    };
    if let Err(e) = state.db.audit(
        Some(user.id),
        Some(&user.username),
        Some(&ip),
        "device_revoked",
        Some(&format!(
            "reason=password_changed devices={revoked_devices}"
        )),
    ) {
        tracing::warn!(error = %e, user_id = user.id, "改密撤销设备审计失败");
    }
    let token = generate_token();
    state.db.create_session(
        user.id,
        &hash_token(&token),
        session_ttl(),
        Some(&ip),
        header_str(&headers, "user-agent"),
    )?;
    state.db.audit(
        Some(user.id),
        Some(&user.username),
        Some(&ip),
        "password_changed",
        Some("全部会话与设备已失效"),
    )?;

    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut()
        .insert(SET_COOKIE, session_cookie(&token, secure));
    Ok(resp)
}

pub async fn system_info(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> impl IntoResponse {
    Json(state.host.snapshot())
}

pub async fn not_found_api() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "接口不存在", "hint": "检查路径与请求方法" })),
    )
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    async fn app() -> (axum::Router, zaobot_core::Db) {
        let cfg = zaobot_core::config::test_config("routes");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        db.create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let state = AppState::for_test(cfg, db.clone());
        (crate::build_router(state), db)
    }

    #[tokio::test]
    async fn health_is_public() {
        let (app, _) = app().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn protected_route_requires_login() {
        let (app, _) = app().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/system/info")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn wrong_password_is_rejected() {
        let (app, _) = app().await;
        let body = json!({"username":"admin","password":"nope"});
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn login_sets_cookie_and_unlocks_api() {
        let (app, _) = app().await;
        let body = json!({"username":"admin","password":"Admin-12345"});
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let cookie = resp
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        assert!(cookie.starts_with("zaobot_sid="));

        let resp2 = app
            .oneshot(
                Request::builder()
                    .uri("/api/system/info")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp2.into_body(), 64 * 1024)
            .await
            .unwrap();
        let info: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            info["sampled_at"].as_i64().unwrap_or(0) > 0,
            "system/info 必须带采样时间"
        );
    }

    // ---------- M12-03 加固 ----------

    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;

    const PEER: ([u8; 4], u16) = ([203, 0, 113, 7], 40000);

    fn login_req(user: &str, pass: &str, xff: Option<&str>) -> Request<Body> {
        let mut b = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header("content-type", "application/json");
        if let Some(x) = xff {
            b = b.header("x-forwarded-for", x);
        }
        let body = json!({"username": user, "password": pass});
        let mut req = b.body(Body::from(body.to_string())).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(PEER)));
        req
    }

    async fn body_json(resp: Response) -> serde_json::Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
    }

    /// **本任务存在的理由**：每次换一个伪造的 X-Forwarded-For，
    /// 锁定必须照样触发。第 6 次是 429，不是第 6 个 401。
    #[tokio::test]
    async fn forged_xff_cannot_bypass_lockout() {
        let (app, _) = app().await;
        for i in 1..=5 {
            let resp = app
                .clone()
                .oneshot(login_req("nobody-m1203", "x", Some(&format!("10.9.9.{i}"))))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "第 {i} 次应是 401");
        }
        let resp = app
            .oneshot(login_req("nobody-m1203", "x", Some("10.9.9.6")))
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "伪造第 6 个来源也不该绕开锁定"
        );
    }

    /// 上一条之后：审计里的 IP 必须是对端地址，不是伪造的那些。
    #[tokio::test]
    async fn audit_records_real_peer_not_forged_xff() {
        let (app, db) = app().await;
        for i in 1..=5 {
            let _ = app
                .clone()
                .oneshot(login_req("nobody-m1203", "x", Some(&format!("10.9.9.{i}"))))
                .await
                .unwrap();
        }
        let rows = db.recent_audit(20).unwrap();
        let failed: Vec<_> = rows.iter().filter(|r| r.action == "login_failed").collect();
        assert!(!failed.is_empty(), "应有 login_failed 审计");
        for r in failed {
            assert_eq!(r.ip.as_deref(), Some("203.0.113.7"));
        }
    }

    /// 同一个对端、20 个不同用户名各错一次 → 第 21 次 429（按 IP 计数）。
    #[tokio::test]
    async fn same_peer_many_usernames_hits_ip_limit() {
        let (app, _) = app().await;
        for i in 0..20 {
            let resp = app
                .clone()
                .oneshot(login_req(&format!("ghost-{i}"), "x", None))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
        let resp = app.oneshot(login_req("ghost-21", "x", None)).await.unwrap();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    /// 用户不存在与口令错误必须返回同样的状态码与 body。
    #[tokio::test]
    async fn unknown_user_and_wrong_password_look_identical() {
        let (app, _) = app().await;
        let wrong = app
            .clone()
            .oneshot(login_req("admin", "definitely-wrong", None))
            .await
            .unwrap();
        assert_eq!(wrong.status(), StatusCode::UNAUTHORIZED);
        let wrong_body = body_json(wrong).await;

        let unknown = app
            .oneshot(login_req("ghost-user-m1203", "definitely-wrong", None))
            .await
            .unwrap();
        assert_eq!(unknown.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(unknown).await, wrong_body);
    }

    /// 登录响应与 `/auth/me` 的 `user_id` 字段保持不变。
    #[tokio::test]
    async fn login_and_me_report_identity() {
        let (app, db) = app().await;
        let (user, _) = db.find_user("admin").unwrap().unwrap();

        let resp = app
            .clone()
            .oneshot(login_req("admin", "Admin-12345", None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let v = body_json(resp).await;
        assert_eq!(v["user"]["id"], user.id);

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["user"]["user_id"], user.id);
        assert_eq!(v["user"]["username"], "admin");
    }

    /// 2 MB 的 JSON body → 413，且是统一错误体。
    #[tokio::test]
    async fn oversized_body_returns_unified_413() {
        let (app, _) = app().await;
        let big = "x".repeat(2 * 1024 * 1024);
        let body = format!(r#"{{"username":"u","password":"{big}"}}"#);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let v = body_json(resp).await;
        assert!(v["error"].is_string());
        assert!(v["hint"].is_string());
    }

    /// 跨站中间件：浏览器跨站请求被拒，curl（两个头都没有）放行。
    #[tokio::test]
    async fn cross_site_login_is_rejected_by_middleware() {
        let (app, _) = app().await;
        let body = json!({"username":"admin","password":"Admin-12345"});
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .header("sec-fetch-site", "cross-site")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let v = body_json(resp).await;
        assert_eq!(v["error"], "跨站请求被拒绝");

        // 同一请求去掉这两个头（模拟 curl）应当放行。
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    fn assert_security_headers(resp: &Response) {
        for name in [
            "x-content-type-options",
            "x-frame-options",
            "referrer-policy",
            "cross-origin-opener-policy",
            "cross-origin-resource-policy",
            "permissions-policy",
            "content-security-policy",
        ] {
            assert!(resp.headers().contains_key(name), "缺安全响应头 {name}");
        }
    }

    #[tokio::test]
    async fn api_health_carries_security_headers_and_no_store() {
        let (app, _) = app().await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_security_headers(&resp);
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .unwrap()
                .to_str()
                .unwrap(),
            "no-store",
            "接口响应不许留在缓存里"
        );
    }

    #[tokio::test]
    async fn static_root_carries_security_headers() {
        let (app, _) = app().await;
        let resp = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_security_headers(&resp);
        // 静态资源不强行加 no-store——它自己会带 Cache-Control。
        assert!(resp.headers().contains_key("cache-control"));
    }

    /// `Secure` 的三种情形。注意对端是谁：默认可信名单只有回环。
    #[tokio::test]
    async fn secure_cookie_decision_matches_trust() {
        // 1) 配置强制
        let mut cfg = zaobot_core::config::test_config("secure_forced");
        cfg.ensure_dirs().unwrap();
        cfg.force_secure_cookie = true;
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        db.create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        let forced_app = crate::build_router(AppState::for_test(cfg, db));
        let resp = forced_app
            .oneshot(login_req("admin", "Admin-12345", None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp.headers().get(SET_COOKIE).unwrap().to_str().unwrap();
        assert!(cookie.contains("Secure"), "强制开启时必须带 Secure");

        // 2) 默认配置 + 可信对端 + X-Forwarded-Proto: https
        let (app, _) = app().await;
        let mut req = login_req("admin", "Admin-12345", None);
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
        req.headers_mut()
            .insert("x-forwarded-proto", "https".parse().unwrap());
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers()
                .get(SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("Secure")
        );

        // 3) 不可信对端 + 同样的头：头不认，不加 Secure
        let mut req = login_req("admin", "Admin-12345", None);
        req.headers_mut()
            .insert("x-forwarded-proto", "https".parse().unwrap());
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            !resp
                .headers()
                .get(SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("Secure")
        );
    }

    /// 没有 ConnectInfo 时 ClientIp 退化为 local，登录照常工作。
    #[tokio::test]
    async fn login_without_connect_info_still_works() {
        let (app, _) = app().await;
        let body = json!({"username":"admin","password":"Admin-12345"});
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // ---------- clean URL（R-18） ----------

    async fn get_with(app: &axum::Router, path: &str, accept: Option<&str>) -> Response {
        let mut builder = Request::builder().uri(path);
        if let Some(accept) = accept {
            builder = builder.header("accept", accept);
        }
        app.clone()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn clean_url_has_csp_and_no_cache() {
        let (app, _) = app().await;
        let root = get_with(&app, "/", None).await;
        assert_eq!(root.status(), StatusCode::OK);
        let root_etag = root.headers().get("etag").unwrap().clone();

        let resp = get_with(&app, "/files", Some("text/html")).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_security_headers(&resp);
        assert_eq!(
            resp.headers()
                .get("cache-control")
                .unwrap()
                .to_str()
                .unwrap(),
            "no-cache"
        );
        assert_eq!(
            resp.headers().get("etag").unwrap(),
            &root_etag,
            "clean URL 必须是 / 的同一个壳"
        );
        assert!(
            resp.headers()
                .get_all("vary")
                .iter()
                .any(|v| v.to_str().unwrap().eq_ignore_ascii_case("accept")),
            "缺 Vary: Accept"
        );
        assert!(
            !resp
                .headers()
                .get("cache-control")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("immutable")
        );
        let body = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&body).contains("/next/assets/"));
    }

    #[tokio::test]
    async fn clean_url_json_accept_is_not_html() {
        let (app, _) = app().await;
        let resp = get_with(&app, "/files", Some("application/json")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let content_type = resp
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        assert!(!content_type.starts_with("text/html"), "{content_type}");
        assert_eq!(resp.headers().get("cache-control").unwrap(), "no-store");
        let body = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        assert!(!String::from_utf8_lossy(&body).contains(r#"<div id="root">"#));
    }

    #[tokio::test]
    async fn clean_url_unknown_is_404() {
        let (app, _) = app().await;
        let resp = get_with(&app, "/nope", Some("text/html")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn top_level_health_is_not_whitelisted() {
        let (app, _) = app().await;
        assert_eq!(
            get_with(&app, "/health", Some("text/html")).await.status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            get_with(&app, "/api/health", None).await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn api_unknown_remains_json_404() {
        let (app, _) = app().await;
        let resp = get_with(&app, "/api/nope", Some("text/html")).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            resp.headers().get("content-type").unwrap(),
            "application/json"
        );
    }

    #[tokio::test]
    async fn clean_url_does_not_bypass_auth() {
        let (app, _) = app().await;
        // 匿名能拿到静态壳，和 `/` 一样；数据接口仍是 401。
        assert_eq!(
            get_with(&app, "/files", Some("text/html")).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            get_with(&app, "/api/files/list?path=/tmp", None)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }

    // ---------- R-19c：must-change 闸与会话空闲超时 ----------

    async fn app_state(tag: &str, must_change: bool) -> (axum::Router, AppState, zaobot_core::Db) {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        db.create_user("admin", &hash_password("Admin-12345").unwrap(), must_change)
            .unwrap();
        let state = AppState::for_test(cfg, db.clone());
        let app = crate::build_router(state.clone());
        (app, state, db)
    }

    async fn api_get(app: &axum::Router, uri: &str, cookie: &str) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn api_post(
        app: &axum::Router,
        uri: &str,
        cookie: &str,
        body: serde_json::Value,
    ) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("cookie", cookie)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn api_put(
        app: &axum::Router,
        uri: &str,
        cookie: &str,
        body: serde_json::Value,
    ) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(uri)
                    .header("cookie", cookie)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    async fn login_cookie(app: &axum::Router, password: &str) -> String {
        let resp = app
            .clone()
            .oneshot(login_req("admin", password, None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn must_change_gate_blocks_apis_until_password_changed() {
        let (app, _, _db) = app_state("must_change_gate", true).await;
        let cookie = login_cookie(&app, "Admin-12345").await;

        // 放行：me / password / logout（logout 放到最后）。
        assert_eq!(
            api_get(&app, "/api/auth/me", &cookie).await.status(),
            StatusCode::OK
        );

        // 其余受保护接口一律 403，hint 必须明确。
        for uri in [
            "/api/settings",
            "/api/system/info",
            "/api/auth/totp/status",
            "/api/auth/sessions",
        ] {
            let resp = api_get(&app, uri, &cookie).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
            let v = body_json(resp).await;
            assert_eq!(v["hint"], "请先修改初始密码", "{uri}");
            assert_eq!(v["code"], "must_change_password", "{uri}");
        }

        // 健康检查仍公开。
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 改密路径放行：当前密码错误是 400（不是 403），改对后立即恢复。
        let wrong = api_post(
            &app,
            "/api/auth/password",
            &cookie,
            json!({"current": "wrong", "next": "New-Password-123"}),
        )
        .await;
        assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);

        let ok = api_post(
            &app,
            "/api/auth/password",
            &cookie,
            json!({"current": "Admin-12345", "next": "New-Password-123"}),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        let new_cookie = ok
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        assert_eq!(
            api_get(&app, "/api/settings", &new_cookie).await.status(),
            StatusCode::OK,
            "改密后立即恢复"
        );
        assert_eq!(
            api_get(&app, "/api/auth/me", &cookie).await.status(),
            StatusCode::UNAUTHORIZED,
            "改密照旧踢掉旧会话"
        );
        assert_eq!(
            api_post(&app, "/api/auth/logout", &new_cookie, json!({}))
                .await
                .status(),
            StatusCode::OK
        );
    }

    /// 改密前的 TOTP 登录流程不能被闸挡住：第一步/第二步都是公开接口。
    #[tokio::test]
    async fn must_change_gate_does_not_block_totp_login_flow() {
        let (app, state, db) = app_state("must_change_totp_login", true).await;
        let (user, _) = db.find_user("admin").unwrap().unwrap();
        let secret = zaobot_core::totp::Secret::generate();
        let enc = hex::encode(state.key.encrypt(secret.as_bytes()).unwrap());
        db.set_totp_secret(user.id, &enc).unwrap();
        db.enable_totp(user.id, &[]).unwrap();

        let step1 = app
            .clone()
            .oneshot(login_req("admin", "Admin-12345", None))
            .await
            .unwrap();
        assert_eq!(step1.status(), StatusCode::OK);
        let v = body_json(step1).await;
        assert_eq!(v["totp_required"], true);
        let challenge = v["challenge"].as_str().unwrap().to_string();

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let code = zaobot_core::totp::code_at(&secret, now);
        let mut step2_req = Request::builder()
            .method("POST")
            .uri("/api/auth/login/totp")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"challenge": challenge, "code": code}).to_string(),
            ))
            .unwrap();
        step2_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(PEER)));
        let step2 = app.clone().oneshot(step2_req).await.unwrap();
        assert_eq!(step2.status(), StatusCode::OK, "TOTP 第二步不能被挡");
        let cookie = step2
            .headers()
            .get(SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        assert_eq!(
            api_get(&app, "/api/auth/me", &cookie).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            api_get(&app, "/api/settings", &cookie).await.status(),
            StatusCode::FORBIDDEN,
            "登录成功后仍要改初始密码"
        );
    }

    fn age_session(
        db: &zaobot_core::Db,
        cookie: &str,
        last_seen: i64,
        created_at: i64,
        expires_at: i64,
    ) {
        let token = cookie.split('=').nth(1).unwrap();
        db.set_session_times_for_test(&hash_token(token), created_at, last_seen, expires_at)
            .unwrap();
    }

    #[tokio::test]
    async fn idle_expired_session_gets_distinct_401() {
        let (app, _, db) = app_state("idle_expired", false).await;
        let cookie = login_cookie(&app, "Admin-12345").await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        // 13 小时没活动 > 默认 12 小时；绝对 TTL 未到。
        age_session(&db, &cookie, 0, now - 13 * 3600, now + 7 * 24 * 3600);
        let resp = api_get(&app, "/api/auth/me", &cookie).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let v = body_json(resp).await;
        assert_eq!(v["code"], "session_idle_timeout");
        assert!(v["error"].as_str().unwrap().contains("长时间未操作"), "{v}");

        // 绝对 TTL 到期仍是普通 401，不冒充空闲超时。
        age_session(&db, &cookie, now - 60, now - 100, now - 1);
        let resp = api_get(&app, "/api/auth/me", &cookie).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let v = body_json(resp).await;
        assert!(v["code"].is_null(), "{v}");
    }

    #[tokio::test]
    async fn idle_timeout_can_be_disabled_and_changed_without_kicking_current_request() {
        let (app, _, db) = app_state("idle_config", false).await;
        let cookie = login_cookie(&app, "Admin-12345").await;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let ttl = now + 7 * 24 * 3600;

        // 先放宽到 168 小时。
        let resp = api_put(
            &app,
            "/api/settings",
            &cookie,
            json!({"values": {"session.idle_hours": "168"}}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);

        // 3 天没活动：168 小时内，仍有效。
        age_session(&db, &cookie, 0, now - 3 * 24 * 3600, ttl);
        assert_eq!(
            api_get(&app, "/api/auth/me", &cookie).await.status(),
            StatusCode::OK
        );

        // 收窄到 1 小时：当前请求按旧值（168h）判定，必须通过。
        age_session(&db, &cookie, 0, now - 3 * 24 * 3600, ttl);
        let resp = api_put(
            &app,
            "/api/settings",
            &cookie,
            json!({"values": {"session.idle_hours": "1"}}),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "修改空闲超时的当前请求不能被新值立刻踢掉"
        );

        // 模拟继续空闲（extractor 会在通过时刷新 last_seen）；下一个请求按新值判定。
        age_session(&db, &cookie, 0, now - 3 * 24 * 3600, ttl);
        let resp = api_get(&app, "/api/auth/me", &cookie).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(body_json(resp).await["code"], "session_idle_timeout");

        // 0 = 关闭空闲超时。
        let (app2, _, db2) = app_state("idle_off", false).await;
        let cookie2 = login_cookie(&app2, "Admin-12345").await;
        let now2 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let resp = api_put(
            &app2,
            "/api/settings",
            &cookie2,
            json!({"values": {"session.idle_hours": "0"}}),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        age_session(
            &db2,
            &cookie2,
            0,
            now2 - 6 * 24 * 3600,
            now2 + 7 * 24 * 3600,
        );
        assert_eq!(
            api_get(&app2, "/api/auth/me", &cookie2).await.status(),
            StatusCode::OK,
            "0 必须关闭空闲超时，绝对 TTL 仍在"
        );

        // 库里被手工改成非法值时，启动回退默认 12 小时：13 小时没活动应失效。
        let cfg = zaobot_core::config::test_config("idle_invalid");
        cfg.ensure_dirs().unwrap();
        let db3 = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        db3.create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        db3.set_setting("session.idle_hours", "999").unwrap();
        let state3 = AppState::for_test(cfg, db3.clone());
        let app3 = crate::build_router(state3);
        let cookie3 = login_cookie(&app3, "Admin-12345").await;
        let now3 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        age_session(&db3, &cookie3, 0, now3 - 13 * 3600, now3 + 7 * 24 * 3600);
        assert_eq!(
            api_get(&app3, "/api/auth/me", &cookie3).await.status(),
            StatusCode::UNAUTHORIZED,
            "非法值启动时回退默认 12 小时"
        );
    }
}
