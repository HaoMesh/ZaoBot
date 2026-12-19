//! API Key 管理接口（ADR-044 §2.5）。
//!
//! - `GET /api/api-keys`：会话登录，列出全部 Key（含已撤销）。
//! - `POST /api/api-keys`：会话登录 + 当前密码，创建并返回一次性明文。
//! - `DELETE /api/api-keys/{id}`：会话登录，软撤销（紧急撤销不要求密码）。
//!
//! 这三个路径**故意不在** API Key 的 scope 白名单里：Key 不能列出、创建或
//! 撤销 Key，避免自我提权。明文只出现在创建响应里一次；列表、审计与日志
//! 都只有 id / name / prefix，绝不包含 hash 或 secret。

use crate::api_keys::{self, validate_scopes};
use crate::auth::{AuthUser, ClientIp, require_reauth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::model::ApiKeyRow;
use zaobot_playbook::time;

/// 默认有效期 90 天（ADR-044 §2.1）。
const DEFAULT_EXPIRES_IN_DAYS: u32 = 90;
const MAX_EXPIRES_IN_DAYS: u32 = 365;
const MAX_NAME_CHARS: usize = 64;

fn default_expires_in_days() -> u32 {
    DEFAULT_EXPIRES_IN_DAYS
}

/// 创建请求。**刻意不实现 `Debug`**：`password` 是明文当前密码，
/// 任何 `{:?}` 日志/panic 都不该有机会把它打印出来。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReq {
    pub name: String,
    pub scopes: Vec<String>,
    /// `0` 表示永不过期；缺省 90 天。
    #[serde(default = "default_expires_in_days")]
    pub expires_in_days: u32,
    /// 当前密码，用于 `api_key.create` 再认证。
    pub password: String,
}

fn validate_name(raw: &str) -> ApiResult<String> {
    let name = raw.trim();
    let chars = name.chars().count();
    if chars == 0 {
        return Err(ApiError::BadRequest("API Key 名称不能为空".into()));
    }
    if chars > MAX_NAME_CHARS {
        return Err(ApiError::BadRequest(format!(
            "API Key 名称过长（{chars} 字符，上限 {MAX_NAME_CHARS}）"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("API Key 名称不能包含控制字符".into()));
    }
    Ok(name.to_string())
}

fn expiry_timestamp(days: u32, now: i64) -> ApiResult<Option<i64>> {
    match days {
        0 => Ok(None),
        1..=MAX_EXPIRES_IN_DAYS => Ok(Some(now + i64::from(days) * 86_400)),
        _ => Err(ApiError::BadRequest(format!(
            "有效期只能是 0（永不过期）或 1..={MAX_EXPIRES_IN_DAYS} 天"
        ))),
    }
}

pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "items": state.db.list_api_keys()? })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<CreateReq>,
) -> ApiResult<Json<Value>> {
    let name = validate_name(&req.name)?;
    let scopes = validate_scopes(&req.scopes).map_err(ApiError::BadRequest)?;
    let now = time::now_secs();
    let expires_at = expiry_timestamp(req.expires_in_days, now)?;

    // 先再认证，再生成/落库：密码错误时不留下任何 Key。
    require_reauth(&state, &who, &ip, Some(&req.password), "api_key.create").await?;

    let generated = api_keys::generate_key();
    state.db.insert_api_key(
        &generated.id,
        &name,
        &generated.prefix,
        &generated.token_hash,
        &scopes,
        now,
        who.user_id,
        &who.username,
        expires_at,
    )?;

    let row = ApiKeyRow {
        id: generated.id,
        name: name.clone(),
        prefix: generated.prefix,
        scopes,
        created_at: now,
        created_by: who.username.clone(),
        last_used_at: None,
        last_used_ip: None,
        expires_at,
        revoked_at: None,
    };

    // 审计只记 name / prefix / scopes，不记明文或 hash。
    let detail = format!("{} | {} | {}", name, row.prefix, row.scopes.join(","));
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "api_key_created",
        Some(&detail),
    )?;

    Ok(Json(json!({ "item": row, "key": generated.token })))
}

pub async fn revoke(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let now = time::now_secs();
    if !state.db.revoke_api_key(&id, now)? {
        return Err(ApiError::NotFound(
            "该 API Key（不存在、已撤销或已过期）".into(),
        ));
    }

    // 撤销已经生效。审计里补上 name/prefix 便于人工核对，仍然不含 secret。
    let detail = state
        .db
        .list_api_keys()?
        .into_iter()
        .find(|k| k.id == id)
        .map(|k| format!("{} | {} | {}", k.name, k.prefix, k.id))
        .unwrap_or_else(|| id.clone());
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "api_key_revoked",
        Some(&detail),
    )?;

    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header::SET_COOKIE};
    use tower::ServiceExt;
    use zaobot_core::Db;
    use zaobot_core::auth::{hash_password, hash_token};
    use zaobot_core::model::Identity;

    fn state_with() -> (AppState, Db) {
        let cfg = zaobot_core::config::test_config("api_keys_routes");
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        db.create_user("admin", &hash_password("Admin-12345").unwrap(), false)
            .unwrap();
        (AppState::for_test(cfg, db.clone()), db)
    }

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn ip() -> ClientIp {
        ClientIp("10.9.8.7".into())
    }

    fn req(password: &str) -> CreateReq {
        CreateReq {
            name: "部署 Agent".into(),
            scopes: vec!["read".into()],
            expires_in_days: 30,
            password: password.into(),
        }
    }

    async fn create_ok(st: &AppState) -> Value {
        let Json(v) = create(State(st.clone()), auth(), ip(), Json(req("Admin-12345")))
            .await
            .unwrap();
        v
    }

    #[tokio::test]
    async fn create_requires_current_password_and_leaves_nothing_on_failure() {
        let (st, db) = state_with();

        let err = create(State(st.clone()), auth(), ip(), Json(req(""))).await;
        assert!(
            matches!(err, Err(ApiError::ReauthRequired)),
            "空密码必须是 400 reauth_required"
        );
        let err = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(req("definitely-wrong")),
        )
        .await;
        assert!(
            matches!(err, Err(ApiError::ReauthFailed)),
            "错误密码必须是 400 reauth_failed"
        );
        assert!(
            db.list_api_keys().unwrap().is_empty(),
            "认证失败不能留下 Key"
        );
        assert!(
            db.recent_audit(20)
                .unwrap()
                .iter()
                .all(|a| a.action != "api_key_created"),
            "失败路径不能写 api_key_created 审计"
        );
    }

    #[tokio::test]
    async fn create_returns_plaintext_once_and_never_stores_it() {
        let (st, db) = state_with();
        let v = create_ok(&st).await;

        let key = v["key"].as_str().unwrap();
        let item = &v["item"];
        assert!(key.starts_with("zb_"), "{v}");
        assert_eq!(item["name"], "部署 Agent");
        assert_eq!(item["scopes"], json!(["read"]));
        assert!(item.get("token_hash").is_none(), "不能返回 hash：{v}");
        assert_eq!(item["revoked_at"], Value::Null);
        assert_eq!(item["last_used_at"], Value::Null);
        assert!(item["expires_at"].as_i64().unwrap() > time::now_secs());

        let hash = hash_token(key);
        assert!(
            db.api_key_by_hash(&hash, time::now_secs())
                .unwrap()
                .is_some(),
            "库里必须能用哈希找到"
        );
        assert!(
            db.api_key_by_hash(key, time::now_secs()).unwrap().is_none(),
            "明文不能作为哈希命中"
        );
        let rows = db.list_api_keys().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, item["id"].as_str().unwrap());

        // 列表响应不含 hash、明文或整把 key。
        let Json(listed) = list(State(st.clone()), auth()).await.unwrap();
        let text = listed.to_string();
        assert!(!text.contains(key), "列表不能回显明文：{text}");
        assert!(!text.contains(&hash), "列表不能回显 hash：{text}");
        assert!(!text.contains("token_hash"), "{text}");

        // 审计同样不含明文。
        let audit = db.recent_audit(10).unwrap();
        let created = audit
            .iter()
            .find(|a| a.action == "api_key_created")
            .expect("必须写 api_key_created 审计");
        let detail = created.detail.as_deref().unwrap_or("");
        assert!(detail.contains("部署 Agent"), "{detail}");
        assert!(detail.contains(&rows[0].prefix), "{detail}");
        assert!(!detail.contains(key), "审计不能含明文：{detail}");
    }

    #[tokio::test]
    async fn expiry_zero_is_never_and_out_of_range_is_rejected() {
        let (st, db) = state_with();
        let mut r = req("Admin-12345");
        r.expires_in_days = 0;
        let Json(v) = create(State(st.clone()), auth(), ip(), Json(r))
            .await
            .unwrap();
        assert_eq!(v["item"]["expires_at"], Value::Null);
        assert_eq!(db.list_api_keys().unwrap().len(), 1);

        let mut r = req("Admin-12345");
        r.expires_in_days = 366;
        let err = create(State(st.clone()), auth(), ip(), Json(r)).await;
        assert!(matches!(err, Err(ApiError::BadRequest(_))));
        assert_eq!(db.list_api_keys().unwrap().len(), 1, "非法有效期不能落库");
    }

    #[tokio::test]
    async fn revoke_is_soft_and_idempotent() {
        let (st, db) = state_with();
        let v = create_ok(&st).await;
        let id = v["item"]["id"].as_str().unwrap().to_string();
        let key = v["key"].as_str().unwrap().to_string();
        let hash = hash_token(&key);

        let Json(done) = revoke(State(st.clone()), auth(), ip(), Path(id.clone()))
            .await
            .unwrap();
        assert_eq!(done, json!({ "ok": true }));

        assert!(
            db.api_key_by_hash(&hash, time::now_secs())
                .unwrap()
                .is_none(),
            "撤销后立即不能认证"
        );
        let rows = db.list_api_keys().unwrap();
        assert_eq!(rows.len(), 1, "软删除必须保留行");
        assert!(rows[0].revoked_at.is_some());
        assert_eq!(rows[0].id, id);

        let err = revoke(State(st.clone()), auth(), ip(), Path(id.clone())).await;
        assert!(matches!(err, Err(ApiError::NotFound(_))), "重复撤销是 404");
        let audit = db.recent_audit(10).unwrap();
        assert!(
            audit.iter().any(|a| a.action == "api_key_revoked"),
            "撤销必须写审计"
        );
    }

    /// 走真实路由：Key 不能管理 Key（403），cookie 会话可以（200）。
    #[tokio::test]
    async fn api_key_cannot_manage_keys_but_cookie_can() {
        let (st, db) = state_with();
        let key = api_keys::generate_key();
        db.insert_api_key(
            &key.id,
            "只读",
            &key.prefix,
            &key.token_hash,
            &["read".to_string()],
            time::now_secs(),
            1,
            "admin",
            None,
        )
        .unwrap();
        let app = crate::build_router(st);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/api-keys")
                    .header("authorization", format!("Bearer {}", key.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "Key 不能列出 Key");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/api-keys")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "没登录也是 401");

        // 登录拿 cookie，再访问管理接口。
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
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/api-keys")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}
