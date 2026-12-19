//! 设置的读取与修改。
//!
//! 设置项的形状由 `zaobot_core::settings::DEFS` 决定，这里只负责把定义摊平成
//! 前端能直接渲染的 JSON。顺序与 `DEFS` 一致——界面按这个顺序分组、渲染。
//!
//! 两条都要登录：设置能改 Agent 的预算与各类数据的保留期，不是公开信息。

use crate::auth::{AuthUser, ClientIp, verify_current_password};
use crate::error::{ApiError, ApiResult};
use crate::http_guard::{ALLOW_CIDRS_KEY, allow_source, parse_allow_list};
use crate::state::AppState;
use axum::Json;
use axum::extract::State;
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::IpAddr;
use zaobot_core::settings::{Entry, Kind, Settings};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateReq {
    pub values: BTreeMap<String, String>,
    /// 修改 `access.allow_cidrs` 时必须带当前密码（再认证）。
    /// 其它设置项不需要；给了也不影响。
    #[serde(default)]
    pub password: String,
}

/// 一项设置 → 前端字段。`kind` 专属字段只在该类型出现：
/// `int` 带 `min`/`max`，`text` 带 `max_len`，`choice` 带 `options`。
fn item(entry: &Entry) -> Value {
    let def = entry.def;
    let mut out = json!({
        "key": def.key,
        "section": def.section,
        "label": def.label,
        "help": def.help,
        "unit": def.unit,
        "kind": def.kind.as_str(),
        "value": entry.value,
        "default": def.default,
        "is_default": entry.is_default,
    });
    match def.kind {
        Kind::Int { min, max } => {
            out["min"] = json!(min);
            out["max"] = json!(max);
        }
        Kind::Text { max_len } => {
            out["max_len"] = json!(max_len);
        }
        Kind::Choice(options) => {
            out["options"] = json!(options);
        }
        Kind::Bool => {}
    }
    out
}

fn body(settings: &Settings) -> Value {
    let items: Vec<Value> = settings.snapshot().iter().map(item).collect();
    json!({ "items": items })
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<impl IntoResponse> {
    Ok(Json(body(&state.settings)))
}

/// 「别把自己锁在外面」：新名单非空且当前请求来源不在 `新名单 ∪ 回环` 里，
/// 拒绝保存（ADR-019 决策五）。检查发生在 `Settings::update` 之前，
/// 事务不会落库。
fn guard_self_lockout(raw: &str, current: &str) -> ApiResult<()> {
    let list = parse_allow_list(raw)
        .map_err(|e| ApiError::BadRequest(format!("`{ALLOW_CIDRS_KEY}` {e}")))?;
    if list.is_empty() {
        return Ok(());
    }
    let source: Option<IpAddr> = current.parse().ok();
    if source.is_some_and(|ip| allow_source(&list, ip)) {
        return Ok(());
    }
    Err(ApiError::BadRequest(format!(
        "保存后你会立刻失去访问（当前来源 {current} 不在名单里），请先把自己的地址加进去"
    )))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<UpdateReq>,
) -> ApiResult<impl IntoResponse> {
    // 白名单收窄能直接把真管理员锁在门外，也能给攻击者放行自己的来源：
    // 修改它必须再验一次当前密码。校验在写库之前，失败不改任何状态。
    if req.values.contains_key(ALLOW_CIDRS_KEY) {
        verify_current_password(&state, &who, &ip, &req.password, "settings.allow_cidrs").await?;
    }

    let old_allow = state.settings.get_text(ALLOW_CIDRS_KEY);
    if let Some(raw) = req.values.get(ALLOW_CIDRS_KEY) {
        guard_self_lockout(raw, &ip)?;
    }

    let changed = state.settings.update(&req.values)?;

    // 白名单变了就整体替换生效名单：保存返回后，下一个请求即按新名单判定。
    if changed.iter().any(|key| key == ALLOW_CIDRS_KEY) {
        state.refresh_allow_list();
    }

    // 只记真正变了的键。白名单记新旧值（排查「谁把自己放进来/挡在外面」时
    // 只看新值不够）；其余项只记键名与提交值。
    if !changed.is_empty() {
        let detail = changed
            .iter()
            .map(|key| {
                if key == ALLOW_CIDRS_KEY {
                    let new = state.settings.get_text(key);
                    format!("{key}: `{old_allow}` -> `{new}`")
                } else {
                    let value = req.values.get(key).map(String::as_str).unwrap_or_default();
                    format!("{key}={value}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        state.db.audit(
            Some(who.user_id),
            Some(&who.username),
            Some(&ip),
            "settings_changed",
            Some(&detail),
        )?;
    }

    Ok(Json(body(&state.settings)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;
    use zaobot_core::db::Db;
    use zaobot_core::settings::DEFS;

    async fn app() -> (axum::Router, Db) {
        let cfg = zaobot_core::config::test_config("settings_routes");
        cfg.ensure_dirs().unwrap();
        let db = Db::open(&cfg.db_path()).unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        let state = AppState::for_test(cfg, db.clone());
        (build_router(state), db)
    }

    async fn login(app: &axum::Router) -> String {
        login_from(app, None).await
    }

    async fn login_from(app: &axum::Router, peer: Option<[u8; 4]>) -> String {
        let body = json!({"username": "admin", "password": "Admin-12345"});
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        if let Some(ip) = peer {
            req.extensions_mut()
                .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    ip, 40000,
                ))));
        }
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    async fn call(
        app: &axum::Router,
        method: &str,
        uri: &str,
        cookie: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        call_from(app, method, uri, cookie, body, None).await
    }

    async fn call_from(
        app: &axum::Router,
        method: &str,
        uri: &str,
        cookie: &str,
        body: Option<Value>,
        peer: Option<[u8; 4]>,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("cookie", cookie);
        let body = match body {
            Some(v) => {
                builder = builder.header("content-type", "application/json");
                Body::from(v.to_string())
            }
            None => Body::empty(),
        };
        let mut req = builder.body(body).unwrap();
        if let Some(ip) = peer {
            req.extensions_mut()
                .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                    ip, 40000,
                ))));
        }
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn get_returns_all_defs_in_order_with_full_fields() {
        let (app, _) = app().await;
        let cookie = login(&app).await;
        let (status, body) = call(&app, "GET", "/api/settings", &cookie, None).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), DEFS.len());
        for (item, def) in items.iter().zip(DEFS) {
            assert_eq!(item["key"], def.key);
            assert_eq!(item["section"], def.section);
            assert_eq!(item["label"], def.label);
            assert_eq!(item["help"], def.help);
            assert_eq!(item["unit"], def.unit);
            assert_eq!(item["kind"], def.kind.as_str());
            assert_eq!(item["default"], def.default);
            assert_eq!(item["value"], def.default);
            assert_eq!(item["is_default"], true);
            match def.kind {
                Kind::Int { min, max } => {
                    assert_eq!(item["min"], min);
                    assert_eq!(item["max"], max);
                }
                Kind::Text { max_len } => assert_eq!(item["max_len"], max_len),
                Kind::Choice(options) => assert_eq!(item["options"], json!(options)),
                Kind::Bool => {}
            }
        }
    }

    #[tokio::test]
    async fn put_updates_value_and_get_sees_it() {
        let (app, _) = app().await;
        let cookie = login(&app).await;
        let (status, body) = call(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            Some(json!({"values": {"agent.max_steps": "10"}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let steps = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == "agent.max_steps")
            .unwrap();
        assert_eq!(steps["value"], "10");
        assert_eq!(steps["is_default"], false);

        // 成功返回与 GET 同形：再 GET 一次应完全一致。
        let (_, again) = call(&app, "GET", "/api/settings", &cookie, None).await;
        assert_eq!(body, again);
    }

    #[tokio::test]
    async fn put_invalid_value_is_400_with_key_and_range() {
        let (app, _) = app().await;
        let cookie = login(&app).await;
        let (status, body) = call(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            Some(json!({"values": {"agent.max_steps": "50"}})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let msg = body["error"].as_str().unwrap();
        assert!(msg.contains("agent.max_steps"), "{msg}");
        assert!(msg.contains('3') && msg.contains("20"), "{msg}");
    }

    #[tokio::test]
    async fn put_unknown_key_is_400() {
        let (app, _) = app().await;
        let cookie = login(&app).await;
        let (status, body) = call(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            Some(json!({"values": {"nope": "1"}})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("nope"));
    }

    #[tokio::test]
    async fn requires_login() {
        let (app, _) = app().await;
        let (status, _) = call(&app, "GET", "/api/settings", "zaobot_sid=nope", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _) = call(
            &app,
            "PUT",
            "/api/settings",
            "zaobot_sid=nope",
            Some(json!({"values": {"agent.max_steps": "10"}})),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn change_is_audited() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            Some(json!({"values": {"agent.max_steps": "10"}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let rows = db.recent_audit(10).unwrap();
        let entry = rows
            .iter()
            .find(|r| r.action == "settings_changed")
            .expect("应有一条 settings_changed 审计");
        assert_eq!(entry.username.as_deref(), Some("admin"));
        assert!(
            entry
                .detail
                .as_deref()
                .unwrap()
                .contains("agent.max_steps=10")
        );
    }

    // ---------- M18-03 访问 IP 白名单 ----------

    const OFFICE: [u8; 4] = [10, 1, 2, 3];
    const OUTSIDER: [u8; 4] = [203, 0, 113, 7];

    fn allow_body(raw: &str) -> Option<Value> {
        allow_body_with(raw, "Admin-12345")
    }

    fn allow_body_with(raw: &str, password: &str) -> Option<Value> {
        Some(json!({"values": {"access.allow_cidrs": raw}, "password": password}))
    }

    #[tokio::test]
    async fn allow_list_over_2048_is_rejected() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let too_long = " ".repeat(2049);
        let (status, body) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body(&too_long),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let msg = body["error"].as_str().unwrap();
        assert!(msg.contains("2048"), "{msg}");
        assert!(db.get_setting("access.allow_cidrs").unwrap().is_none());
    }

    #[tokio::test]
    async fn allow_list_bad_segment_names_the_segment() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, body) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8, nope"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let msg = body["error"].as_str().unwrap();
        assert!(msg.contains("access.allow_cidrs"), "{msg}");
        assert!(msg.contains("第 2 段"), "{msg}");
        assert!(db.get_setting("access.allow_cidrs").unwrap().is_none());
    }

    #[tokio::test]
    async fn allow_list_that_excludes_self_is_rejected_before_write() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, body) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8"),
            Some(OUTSIDER),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let msg = body["error"].as_str().unwrap();
        assert!(msg.contains("203.0.113.7"), "必须说清当前来源：{msg}");
        assert!(msg.contains("失去访问"), "{msg}");
        // 事务不落库，内存里的值也不变
        assert!(db.get_setting("access.allow_cidrs").unwrap().is_none());
        let (_, listing) = call(&app, "GET", "/api/settings", &cookie, None).await;
        let item = listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["key"] == "access.allow_cidrs")
            .unwrap();
        assert_eq!(item["value"], "");
        assert_eq!(item["is_default"], true);
    }

    #[tokio::test]
    async fn allow_list_containing_self_passes() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("203.0.113.0/24"),
            Some(OUTSIDER),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            db.get_setting("access.allow_cidrs").unwrap().as_deref(),
            Some("203.0.113.0/24")
        );
    }

    #[tokio::test]
    async fn allow_list_loopback_source_can_save_anything() {
        // 从本机保存：回环永远在「新名单 ∪ 回环」里，不需要把自己写进去。
        let (app, _) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8"),
            Some([127, 0, 0, 1]),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn empty_allow_list_passes_and_deletes_row() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(db.get_setting("access.allow_cidrs").unwrap().is_some());

        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body(""),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            db.get_setting("access.allow_cidrs").unwrap().is_none(),
            "回到缺省值时应删掉那一行"
        );
    }

    /// 保存后下一次请求即按新名单判定，不需要重启。
    #[tokio::test]
    async fn allow_list_takes_effect_on_next_request() {
        let (app, _) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (blocked, body) = call_from(&app, "GET", "/api/health", "", None, Some(OUTSIDER)).await;
        assert_eq!(blocked, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "来源地址不在允许列表内");

        let (ok, _) = call_from(&app, "GET", "/api/health", "", None, Some(OFFICE)).await;
        assert_eq!(ok, StatusCode::OK);
    }

    #[tokio::test]
    async fn allow_list_change_audit_has_old_and_new() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("172.16.0.0/12, 10.1.2.0/24"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let rows = db.recent_audit(20).unwrap();
        let entry = rows
            .iter()
            .find(|r| {
                r.action == "settings_changed"
                    && r.detail.as_deref().unwrap_or("").contains("172.16.0.0/12")
            })
            .expect("白名单改动必须落 settings_changed 审计");
        let detail = entry.detail.as_deref().unwrap();
        assert!(detail.contains("access.allow_cidrs"), "{detail}");
        assert!(detail.contains("10.0.0.0/8"), "新值：{detail}");
        assert!(detail.contains("172.16.0.0/12"), "旧值/新值：{detail}");
    }

    // ---------- 窄范围再认证 ----------

    /// 修改白名单必须先验当前密码；错误密码/空密码都不改状态、写审计、
    /// 且不增加登录锁定计数。
    #[tokio::test]
    async fn allow_list_reauth_rejects_wrong_empty_and_missing_password() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body("10.0.0.0/8"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        for body in [
            allow_body_with("172.16.0.0/12", "wrong-password"),
            allow_body_with("172.16.0.0/12", ""),
            // 完全不提交 password 字段。
            Some(json!({"values": {"access.allow_cidrs": "172.16.0.0/12"}})),
        ] {
            let (status, _) =
                call_from(&app, "PUT", "/api/settings", &cookie, body, Some(OFFICE)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                db.get_setting("access.allow_cidrs").unwrap().as_deref(),
                Some("10.0.0.0/8"),
                "失败的再认证不能落库"
            );
        }

        let failed: Vec<_> = db
            .recent_audit(20)
            .unwrap()
            .into_iter()
            .filter(|r| r.action == "reauth_failed")
            .collect();
        assert_eq!(failed.len(), 3, "每次失败都要写一条审计");
        for row in failed {
            assert_eq!(row.detail.as_deref(), Some("settings.allow_cidrs"));
        }

        // 错误密码不进登录锁定：连续失败后从 OFFICE 正常登录仍是 200。
        // （白名单已生效，不带 ConnectInfo 的测试请求来源是 local，会被 403。）
        let cookie = login_from(&app, Some(OFFICE)).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body_with("172.16.0.0/12", "wrong-password"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let _ = login_from(&app, Some(OFFICE)).await;
    }

    #[tokio::test]
    async fn allow_list_reauth_success_saves_and_audits_without_password() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            allow_body_with("10.0.0.0/8", "Admin-12345"),
            Some(OFFICE),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            db.get_setting("access.allow_cidrs").unwrap().as_deref(),
            Some("10.0.0.0/8")
        );
        let rows = db.recent_audit(20).unwrap();
        let entry = rows
            .iter()
            .find(|r| r.action == "settings_changed")
            .expect("应写 settings_changed 审计");
        let detail = entry.detail.as_deref().unwrap_or_default();
        assert!(!detail.contains("Admin-12345"), "审计不能带口令：{detail}");
        assert!(
            !rows.iter().any(|r| r.action == "reauth_failed"),
            "成功路径不写失败审计"
        );
    }

    /// 其它设置项的保存语义不变：不需要密码。
    #[tokio::test]
    async fn unrelated_settings_do_not_require_password() {
        let (app, db) = app().await;
        let cookie = login(&app).await;
        let (status, _) = call_from(
            &app,
            "PUT",
            "/api/settings",
            &cookie,
            Some(json!({"values": {"agent.max_steps": "10"}})),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            db.get_setting("agent.max_steps").unwrap().as_deref(),
            Some("10")
        );
    }
}
