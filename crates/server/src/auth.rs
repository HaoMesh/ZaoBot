use crate::error::ApiError;
use crate::http_guard::{peer_ip, resolve_client_ip};
use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::http::HeaderMap;
use axum::http::HeaderValue;
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use std::convert::Infallible;
use zaobot_core::auth::hash_token;
use zaobot_core::db::{ClientAccessOutcome, SessionValidity};
use zaobot_core::model::Identity;
use zaobot_core::settings::{SESSION_IDLE_HOURS_KEY, Settings};

pub const COOKIE_NAME: &str = "zaobot_sid";
/// 7 天。面板不是银行，但也不该无限期有效。
const SESSION_TTL_SECS: i64 = 7 * 24 * 3600;
/// 会话「最后活动」每小时最多写一次。每个请求写库等于给 SQLite 每页一次写。
pub const LAST_SEEN_REFRESH_SECS: i64 = 3600;

/// 当前配置的空闲超时（秒）。`session.idle_hours = 0` 表示关闭；
/// 库里的非法值由 `Settings::get_int` 回落到缺省 12 小时。
pub fn session_idle_secs(settings: &Settings) -> i64 {
    settings.get_int(SESSION_IDLE_HOURS_KEY) * 3600
}

/// `must_change_password=true` 时仍放行的 API。路径可能是完整的
/// `/api/auth/me`，也可能是 axum nest 之后去掉 `/api` 的 `/auth/me`；
/// `/api/health` 本来是公开接口，列在这里是为了把例外清单写全。
fn allowed_while_must_change(path: &str) -> bool {
    let path = path.strip_prefix("/api").unwrap_or(path);
    matches!(
        path,
        "/auth/me" | "/auth/password" | "/auth/logout" | "/health"
    )
}

/// nest 之前的原始路径。axum 会把嵌套路由的前缀从 `parts.uri` 里剥掉，
/// `OriginalUri` 保留客户端实际请求的地址。API Key 的 scope 白名单也用它。
pub(crate) fn request_path(parts: &Parts) -> &str {
    parts
        .extensions
        .get::<axum::extract::OriginalUri>()
        .map(|uri| uri.0.path())
        .unwrap_or_else(|| parts.uri.path())
}

/// 从 cookie 里读会话令牌 → 校验 → 拿到身份。
/// 受保护路由把它放进参数列表即可，忘了加就是编译错误（类型不满足）。
pub struct AuthUser(pub Identity);

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // 公开 API Key：只要 Bearer / X-API-Key 头存在，就只走 Key 认证。
        // 无效 / 过期 / 撤销 → 401，scope 不允许 → 403；**不**回退到 cookie，
        // 否则一个坏 Key 会悄悄借用浏览器会话，scope 限制形同虚设。
        // Key 不经过会话空闲、TOTP 与 must-change 闸。
        if crate::api_keys::has_api_key_header(&parts.headers) {
            let token =
                crate::api_keys::extract_api_key(&parts.headers).ok_or(ApiError::Unauthorized)?;
            let ip = request_client_ip(parts, state);
            let method = parts.method.clone();
            let path = request_path(parts).to_string();
            let identity = crate::api_keys::authenticate(state, &token, &method, &path, &ip)?;
            return Ok(AuthUser(identity));
        }

        let token = read_cookie(&parts.headers, COOKIE_NAME).ok_or(ApiError::Unauthorized)?;
        let th = hash_token(&token);
        let identity = match state
            .db
            .session_status(&th, session_idle_secs(&state.settings))
            .map_err(ApiError::from)?
        {
            SessionValidity::Valid(identity) => identity,
            // 不存在与绝对过期都是普通 401；空闲超时单独给一句可读的提示。
            SessionValidity::Missing | SessionValidity::Expired => {
                return Err(ApiError::Unauthorized);
            }
            SessionValidity::IdleTimeout => return Err(ApiError::SessionIdleExpired),
        };

        // must-change 闸：只放行改密所需的最小集合。登录本身与 TOTP 第二步
        // 是公开接口，不经过这里；`/auth/totp/*` 等其余受保护接口都会被挡。
        if identity.must_change_password && !allowed_while_must_change(request_path(parts)) {
            return Err(ApiError::MustChangePassword);
        }

        // 最后活动时间：节流在 DB 的一条 UPDATE 里完成，这里不关心结果。
        // 写失败只 warn——数据库此刻的写压力不该让一个已通过的请求失败。
        if let Err(e) = state.db.touch_last_seen(&th, LAST_SEEN_REFRESH_SECS) {
            tracing::warn!(error = %e, "更新会话最后活动时间失败");
        }
        Ok(AuthUser(identity))
    }
}

/// 设备 access token 的身份。只用于 `/api/v1`，不与浏览器身份互换。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub user_id: i64,
    pub username: String,
    pub device_id: String,
    pub device_name: String,
    pub scopes: Vec<String>,
}

/// `/api/v1` 的设备认证。判定顺序固定：
///
/// 1. `Authorization: Bearer zao_at_...` → 设备 access token；
/// 2. 其它任何 Bearer / `X-API-Key` → 401 `credential_type_not_allowed`；
/// 3. 没有任何认证头 → 401 `device_credentials_required`（cookie 也不接受）。
///
/// 有 Bearer 时绝不回退 cookie，也不看 `X-API-Key`；cookie 在 v1 设备面
/// 永远不被读取。每次请求都查库，撤销在下一次请求立即生效。
pub struct V1Authn(pub DeviceIdentity);

pub(crate) fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, rest) = raw.split_once(char::is_whitespace)?;
    scheme.eq_ignore_ascii_case("bearer").then(|| rest.trim())
}

fn has_authorization(headers: &HeaderMap) -> bool {
    headers.contains_key(AUTHORIZATION)
}

impl FromRequestParts<AppState> for V1Authn {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(token) = bearer_token(&parts.headers) {
            if !token.starts_with(crate::device_auth::ACCESS_TOKEN_PREFIX) {
                return Err(crate::client_contract::credential_type_not_allowed());
            }
            if !crate::device_auth::token_shape_ok(token, crate::device_auth::ACCESS_TOKEN_PREFIX) {
                return Err(crate::client_contract::invalid_access_token());
            }
            let now = zaobot_playbook::time::now_secs();
            let outcome = state
                .db
                .authenticate_client_access(&hash_token(token), now)
                .map_err(crate::client_contract::internal_error)?;
            let identity = match outcome {
                ClientAccessOutcome::Valid(identity) => identity,
                ClientAccessOutcome::Revoked => {
                    return Err(crate::client_contract::device_revoked());
                }
                ClientAccessOutcome::Invalid => {
                    return Err(crate::client_contract::invalid_access_token());
                }
            };
            if !identity
                .scopes
                .iter()
                .any(|s| s == crate::client_contract::DEVICE_SCOPE_BOT_CHAT)
            {
                return Err(crate::client_contract::device_scope_denied());
            }
            return Ok(V1Authn(DeviceIdentity {
                user_id: identity.user_id,
                username: identity.username,
                device_id: identity.device_id,
                device_name: identity.device_name,
                scopes: identity.scopes,
            }));
        }

        // 没有 Bearer：任何 X-API-Key（以及非 Bearer 的 Authorization）都
        // 拒绝；即使请求同时带着有效 cookie 也不回退。
        if parts.headers.contains_key(crate::api_keys::API_KEY_HEADER)
            || has_authorization(&parts.headers)
        {
            return Err(crate::client_contract::credential_type_not_allowed());
        }
        Err(crate::client_contract::device_credentials_required())
    }
}

/// 设备管理只接受浏览器会话 cookie。存在任何 Bearer / `X-API-Key` /
/// 其它 Authorization 头时一律拒绝，不回退 cookie。
pub struct BrowserAuth(pub Identity);

impl FromRequestParts<AppState> for BrowserAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if has_authorization(&parts.headers)
            || parts.headers.contains_key(crate::api_keys::API_KEY_HEADER)
        {
            return Err(crate::client_contract::credential_type_not_allowed());
        }
        let token = read_cookie(&parts.headers, COOKIE_NAME)
            .ok_or_else(crate::client_contract::browser_credentials_required)?;
        let th = hash_token(&token);
        let identity = match state
            .db
            .session_status(&th, session_idle_secs(&state.settings))
            .map_err(ApiError::from)?
        {
            SessionValidity::Valid(identity) => identity,
            SessionValidity::Missing | SessionValidity::Expired => {
                return Err(crate::client_contract::browser_credentials_required());
            }
            SessionValidity::IdleTimeout => return Err(ApiError::SessionIdleExpired),
        };
        if identity.must_change_password {
            return Err(ApiError::MustChangePassword);
        }
        if let Err(e) = state.db.touch_last_seen(&th, LAST_SEEN_REFRESH_SECS) {
            tracing::warn!(error = %e, "更新会话最后活动时间失败");
        }
        Ok(BrowserAuth(identity))
    }
}

/// 窄范围再认证：校验当前用户密码。失败写 `reauth_failed` 审计，
/// 但**不**计入 `LoginGuard` 的失败计数——否则就等于给已登录会话多开
/// 一条能把自己锁定的通道。口令只用于校验，绝不进审计或日志。
pub async fn verify_current_password(
    state: &AppState,
    who: &Identity,
    ip: &str,
    password: &str,
    scope: &str,
) -> Result<(), ApiError> {
    let hash = state
        .db
        .find_user(&who.username)?
        .map(|(_, hash)| hash)
        .ok_or(ApiError::Unauthorized)?;
    if !password.is_empty() && state.pw_gate.verify(password.to_string(), hash).await? {
        return Ok(());
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        "reauth_failed",
        Some(scope),
    )?;
    Err(ApiError::ReauthFailed)
}

/// C2b 入口层的统一再认证：
///
/// - 缺失或空白密码 → 400 `reauth_required`，**不写审计**（旧客户端刷新页面
///   不应该制造 `reauth_failed` 噪音，也不是密码探测通道）。
/// - 非空错误密码 → 复用 [`verify_current_password`]，写 `reauth_failed`。
/// - 成功 → `Ok(())`。
///
/// 必须在 `start_run` / `decide_draft` **之前**调用：失败时不能有 run 记录、
/// queued 事件或 `playbook_run` 审计。
pub async fn require_reauth(
    state: &AppState,
    who: &Identity,
    ip: &str,
    password: Option<&str>,
    scope: &str,
) -> Result<(), ApiError> {
    let Some(password) = password.map(str::trim).filter(|p| !p.is_empty()) else {
        return Err(ApiError::ReauthRequired);
    };
    verify_current_password(state, who, ip, password, scope).await
}

pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let kv = part.trim();
        if let Some(rest) = kv.strip_prefix(name) {
            if let Some(v) = rest.strip_prefix('=') {
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// 真实客户端 IP。
///
/// 对端从 `ConnectInfo<SocketAddr>` 取；只有对端落在可信代理名单里才看
/// `X-Forwarded-For`，且从右往左取（最左边那一段是客户端自己填的）。
/// 单元测试的 `oneshot` 没有连接信息，退化为 `local`——与旧兜底值一致。
/// `ClientIp` 提取器与 API Key 认证共用，保证 `last_used_ip` 与会话审计
/// 取到同一个来源。
pub(crate) fn request_client_ip(parts: &Parts, state: &AppState) -> String {
    match peer_ip(parts) {
        Some(peer) => {
            let xff = parts
                .headers
                .get("x-forwarded-for")
                .and_then(|v| v.to_str().ok());
            resolve_client_ip(peer, xff, &state.trusted_proxies).to_string()
        }
        None => "local".to_string(),
    }
}

pub struct ClientIp(pub String);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        Ok(ClientIp(request_client_ip(parts, state)))
    }
}

/// 这个请求该不该给会话 cookie 带 `Secure`。
///
/// 三条依据，任一成立即可：配置强制开启（`ZAOBOT_SECURE_COOKIE=1`）、面板自己
/// 在做 TLS（M18 内置 HTTPS），或「对端可信且 `X-Forwarded-Proto: https`」。
pub struct IsHttps(pub bool);

impl FromRequestParts<AppState> for IsHttps {
    type Rejection = Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if state.cfg.force_secure_cookie {
            return Ok(IsHttps(true));
        }
        // 面板自己终止 TLS：连接本身就是加密的，不需要看转发头。
        if state.cfg.tls_enabled() {
            return Ok(IsHttps(true));
        }
        let peer_trusted = peer_ip(parts)
            .map(|p| state.trusted_proxies.iter().any(|c| c.contains(p)))
            .unwrap_or(false);
        let proto_https = parts
            .headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(|v| v.trim().eq_ignore_ascii_case("https"))
            .unwrap_or(false);
        Ok(IsHttps(peer_trusted && proto_https))
    }
}

/// 构造 Set-Cookie。
///
/// `HttpOnly` 防 XSS 偷 token，`SameSite=Strict` 挡掉绝大部分 CSRF。
/// `Secure` 由调用方按 `IsHttps` 判定：内网 HTTP 直连时加了登录就废，
/// 但走 TLS 反代时必须加（配置里的 `force_secure_cookie` 可强制）。
pub fn session_cookie(token: &str, secure: bool) -> HeaderValue {
    let mut s = format!(
        "{COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={SESSION_TTL_SECS}"
    );
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static("zaobot_sid="))
}

pub fn clear_cookie(secure: bool) -> HeaderValue {
    let mut s = format!("{COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
    if secure {
        s.push_str("; Secure");
    }
    HeaderValue::from_str(&s).unwrap_or_else(|_| HeaderValue::from_static("zaobot_sid="))
}

pub fn session_ttl() -> i64 {
    SESSION_TTL_SECS
}

pub fn set_cookie_header(value: HeaderValue) -> (axum::http::HeaderName, HeaderValue) {
    (SET_COOKIE, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cookie_among_others() {
        let mut h = HeaderMap::new();
        h.insert(
            COOKIE,
            HeaderValue::from_static("a=1; zaobot_sid=abc123; b=2"),
        );
        assert_eq!(read_cookie(&h, COOKIE_NAME).as_deref(), Some("abc123"));
    }

    #[test]
    fn does_not_match_prefix_collision() {
        let mut h = HeaderMap::new();
        h.insert(COOKIE, HeaderValue::from_static("zaobot_sid2=evil; x=1"));
        assert_eq!(read_cookie(&h, COOKIE_NAME), None);
    }

    #[test]
    fn cookie_has_security_attrs() {
        let v = session_cookie("tok", true);
        let s = v.to_str().unwrap();
        assert!(s.contains("HttpOnly"));
        assert!(s.contains("SameSite=Strict"));
        assert!(s.contains("Path=/"));
        assert!(s.contains("; Secure"), "要求 Secure 时必须带上");
    }

    #[test]
    fn cookie_without_secure_when_not_requested() {
        let s = session_cookie("tok", false);
        assert!(!s.to_str().unwrap().contains("Secure"));
        let c = clear_cookie(false);
        assert!(!c.to_str().unwrap().contains("Secure"));
    }

    #[test]
    fn clear_cookie_keeps_secure_when_requested() {
        let c = clear_cookie(true);
        assert!(c.to_str().unwrap().contains("Secure"));
        assert!(c.to_str().unwrap().contains("Max-Age=0"));
    }

    fn state_with(tls: zaobot_core::config::TlsConfig) -> AppState {
        let mut cfg = zaobot_core::config::test_config("is_https");
        cfg.tls = tls;
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        AppState::for_test(cfg, db)
    }

    fn parts_with_forwarded() -> Parts {
        let mut req = axum::http::Request::new(());
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                40000,
            ))));
        req.headers_mut()
            .insert("x-forwarded-proto", "https".parse().unwrap());
        req.into_parts().0
    }

    #[tokio::test]
    async fn is_https_true_when_zaobot_serves_tls() {
        let state = state_with(zaobot_core::config::TlsConfig::SelfSigned);
        let (mut parts, _) = axum::http::Request::new(()).into_parts();
        let IsHttps(v) = IsHttps::from_request_parts(&mut parts, &state)
            .await
            .unwrap();
        assert!(v, "面板自己终止 TLS 时 cookie 必须带 Secure");
    }

    #[tokio::test]
    async fn is_https_false_without_tls_or_forwarded_proto() {
        let state = state_with(zaobot_core::config::TlsConfig::Off);
        let (mut parts, _) = axum::http::Request::new(()).into_parts();
        let IsHttps(v) = IsHttps::from_request_parts(&mut parts, &state)
            .await
            .unwrap();
        assert!(!v);
    }

    #[tokio::test]
    async fn is_https_still_true_from_trusted_proxy() {
        // 回归：`--tls off` 下反代部署的判定不变。
        let state = state_with(zaobot_core::config::TlsConfig::Off);
        let mut parts = parts_with_forwarded();
        let IsHttps(v) = IsHttps::from_request_parts(&mut parts, &state)
            .await
            .unwrap();
        assert!(v);
    }

    // ---------- API Key 认证（ADR-044） ----------

    use axum::body::Body;
    use axum::http::{Request, StatusCode, header::SET_COOKIE};
    use serde_json::Value;
    use tower::ServiceExt;

    /// 建一个带 admin 用户与一把 API Key 的 router state。
    /// `expires_at` 用过去的时间可造过期 Key；`revoked` 造已撤销 Key。
    fn api_key_state(
        scopes: &[&str],
        expires_at: Option<i64>,
        revoked: bool,
    ) -> (AppState, zaobot_core::Db, String) {
        let cfg = zaobot_core::config::test_config("api_key_auth");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let uid = db
            .create_user(
                "admin",
                &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
                false,
            )
            .unwrap();
        let key = crate::api_keys::generate_key();
        let now = zaobot_playbook::time::now_secs();
        let scopes: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
        db.insert_api_key(
            &key.id,
            "ops",
            &key.prefix,
            &key.token_hash,
            &scopes,
            now,
            uid,
            "admin",
            expires_at,
        )
        .unwrap();
        if revoked {
            assert!(db.revoke_api_key(&key.id, now).unwrap());
        }
        (AppState::for_test(cfg, db.clone()), db, key.token)
    }

    async fn json_body(resp: axum::response::Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn login_cookie(app: &axum::Router) -> String {
        let body = serde_json::json!({"username":"admin","password":"Admin-12345"});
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
    async fn bearer_and_x_api_key_authenticate_as_api_identity() {
        let (state, _db, token) = api_key_state(&["read"], None, false);
        let app = crate::build_router(state);

        for (name, value) in [
            ("authorization", format!("Bearer {token}")),
            ("x-api-key", token.clone()),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri("/api/auth/me")
                        .header(name, value)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "header={name}");
            let v = json_body(resp).await;
            assert_eq!(v["user"]["username"], "api:ops", "{v}");
            assert_eq!(v["user"]["must_change_password"], false, "{v}");
        }
    }

    #[tokio::test]
    async fn invalid_expired_revoked_keys_are_401() {
        let (state, _db, _) = api_key_state(&["read"], None, false);
        let app = crate::build_router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("authorization", "Bearer zb_dead_beef")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "无效 Key");

        let past = zaobot_playbook::time::now_secs() - 10;
        let (state, _db, token) = api_key_state(&["read"], Some(past), false);
        let app = crate::build_router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "过期 Key");

        let (state, _db, token) = api_key_state(&["read"], None, true);
        let app = crate::build_router(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "已撤销 Key");
    }

    /// 有 API Key 头（哪怕 token 为空/无效）时绝不回退 cookie。
    #[tokio::test]
    async fn api_key_header_never_falls_back_to_cookie() {
        let (state, _db, _token) = api_key_state(&["read"], None, false);
        let app = crate::build_router(state);
        let cookie = login_cookie(&app).await;

        // 空 Bearer：头存在但 token 缺失 → 401，不借用下面的有效 cookie。
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("authorization", "Bearer ")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 无效 Bearer：同样是 401，不回退。
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("authorization", "Bearer zb_not_a_real_key")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 对照：同一 cookie 不带 API Key 头时仍然有效。
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = json_body(resp).await;
        assert_eq!(v["user"]["username"], "admin");
    }

    #[tokio::test]
    async fn scope_denial_is_403_and_read_allowlist_works() {
        let (state, _db, token) = api_key_state(&["read"], None, false);
        let app = crate::build_router(state);
        let bearer = format!("Bearer {token}");

        for (method, uri) in [
            ("GET", "/api/settings"),
            ("GET", "/api/api-keys"),
            ("GET", "/api/audit"),
            ("GET", "/api/playbooks"),
            ("GET", "/api/playbooks/site_backup"),
            ("POST", "/api/playbooks/site_backup/run"),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("authorization", &bearer)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {uri}");
        }

        // 白名单内：身份接口不该被 scope 拦住；剧本定义已移出白名单。
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("authorization", &bearer)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn backups_scope_allows_runs_and_rejects_reads() {
        let (state, _db, token) = api_key_state(&["backups"], None, false);
        let app = crate::build_router(state);
        let bearer = format!("Bearer {token}");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/runs")
                    .header("authorization", &bearer)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "backups 可以读运行列表");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/runs/r_missing")
                    .header("authorization", &bearer)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "认证通过后由 handler 返回 404"
        );

        for uri in ["/api/sites", "/api/overview", "/api/api-keys"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("authorization", &bearer)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
        }
    }

    #[tokio::test]
    async fn cookie_session_paths_are_unchanged() {
        let (state, _db, _token) = api_key_state(&["read"], None, false);
        let app = crate::build_router(state);
        let cookie = login_cookie(&app).await;

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = json_body(resp).await;
        assert_eq!(v["user"]["username"], "admin");
    }
}
