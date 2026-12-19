//! WAF 接口：设置、状态、应用、日志、统计、封禁。
//!
//! 写操作全部走内置剧本（`waf_apply` / `waf_disable` / `fail2ban_ban`），
//! 因此每一次落盘都经过参数校验、备份、`nginx -t`、失败回滚与审计。
//! PUT `/api/waf/settings` **只存不应用**——生成预览给页面看，点「应用」才跑剧本。

use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use zaobot_core::model::ManagedRow;
use zaobot_playbook::f2b::{F2bStatus, INSTALL_HINT};
use zaobot_waf::{WafPaths, WafSettings, generate, parse_line, summarize};

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::routes_playbook::{
    ReauthProof, RunRequest, await_done, find_playbook, run_view, start_run,
};
use crate::state::AppState;

const SETTINGS_KEY: &str = "waf.settings";
const INCLUDE_HTTP: &str = "waf/http.conf";
const INCLUDE_SERVER: &str = "waf/server.conf";
const MAX_LOG_LINES: usize = 2000;
const STATS_LINES: usize = 5000;

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    pub lines: Option<u32>,
    pub rule: Option<String>,
    pub ip: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BanReq {
    pub ip: String,
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ApplyReq {
    #[serde(default)]
    pub nginx_unit: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
}

// ---------------- 设置 ----------------

fn load_settings(state: &AppState) -> (WafSettings, Option<String>) {
    match state.db.get_setting(SETTINGS_KEY) {
        Ok(Some(raw)) => match serde_json::from_str::<WafSettings>(&raw) {
            Ok(s) => (s, None),
            Err(e) => (
                WafSettings::default(),
                Some(format!("waf.settings 无法解析，已回落默认值：{e}")),
            ),
        },
        Ok(None) => (WafSettings::default(), None),
        Err(e) => (
            WafSettings::default(),
            Some(format!("读取 waf.settings 失败：{e}")),
        ),
    }
}

fn store_settings(state: &AppState, s: &WafSettings) -> ApiResult<()> {
    let text = serde_json::to_string(s).map_err(ApiError::internal)?;
    state.db.set_setting(SETTINGS_KEY, &text)?;
    Ok(())
}

fn data_dir_str(state: &AppState) -> String {
    state
        .cfg
        .data_dir
        .to_string_lossy()
        .trim_end_matches('/')
        .to_string()
}

fn generate_preview(state: &AppState, s: &WafSettings) -> ApiResult<zaobot_waf::WafConfig> {
    generate(
        s,
        &WafPaths {
            data_dir: data_dir_str(state),
        },
    )
    .map_err(ApiError::BadRequest)
}

// ---------------- 覆盖扫描 ----------------

#[derive(Debug, Clone)]
struct Coverage {
    protected: Vec<String>,
    unprotected: Vec<Value>,
}

/// 扫描 `{data_dir}/nginx/sites-available/*.conf` 是否含 WAF server include。
///
/// 成本：站点数 × 一次小文件读取。站点配置是 KB 级、数量通常几十，
/// 不缓存——缓存失效点（建站 / 导入 / 手改）比多读一次更难维护。
fn scan_coverage(state: &AppState) -> Coverage {
    let data = data_dir_str(state);
    let needle = format!("include {data}/{INCLUDE_SERVER};");
    let quoted = format!("include \"{data}/{INCLUDE_SERVER}\";");
    let avail = state.cfg.data_dir.join("nginx").join("sites-available");
    let mut protected = Vec::new();
    let mut unprotected = Vec::new();

    let rd = match std::fs::read_dir(&avail) {
        Ok(rd) => rd,
        Err(_) => {
            return Coverage {
                protected,
                unprotected,
            };
        }
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .collect();
    entries.sort();
    for path in entries {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let hit = text.lines().any(|l| {
            let t = l.trim();
            t == needle || t == quoted || t.contains(&format!("{INCLUDE_SERVER};"))
        });
        if hit {
            protected.push(name);
        } else {
            unprotected.push(json!({
                "domain": name,
                "file": path.display().to_string(),
                "missing": needle,
            }));
        }
    }
    Coverage {
        protected,
        unprotected,
    }
}

fn include_line(state: &AppState) -> String {
    format!("include {}/{INCLUDE_HTTP};", data_dir_str(state))
}

fn include_present(state: &AppState) -> bool {
    let Some(path) = nginx_include_path(state) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return false;
    };
    let line = include_line(state);
    let quoted = format!("include \"{}/{INCLUDE_HTTP}\";", data_dir_str(state));
    text.lines().any(|l| l.trim() == line || l.trim() == quoted)
}

fn nginx_include_path(state: &AppState) -> Option<String> {
    state.engine.zaobot_value("nginx_include").or_else(|| {
        state
            .db
            .get_managed("nginx")
            .ok()
            .flatten()
            .and_then(include_from_row)
    })
}

fn include_from_row(row: ManagedRow) -> Option<String> {
    let paths = row.path_list();
    paths
        .get(1)
        .cloned()
        .or_else(|| paths.into_iter().find(|p| p.ends_with("00-zaobot.conf")))
}

fn nginx_adopted(state: &AppState) -> bool {
    state.engine.ownership().is_adopted("nginx")
        || state.db.get_managed("nginx").ok().flatten().is_some()
}

fn applied(state: &AppState) -> bool {
    let http = state.cfg.data_dir.join("waf").join("http.conf");
    http.is_file() && include_present(state)
}

async fn fail2ban_status(state: &AppState) -> F2bStatus {
    let root = crate::routes_fail2ban::root_for(state);
    root.status(None).await.unwrap_or_else(|e| F2bStatus {
        installed: false,
        running: false,
        message: e,
        jails: Default::default(),
        banned: Default::default(),
        trusted_ips: Vec::new(),
    })
}

fn coverage_json(c: &Coverage) -> Value {
    json!({
        "protected": c.protected,
        "unprotected": c.unprotected,
    })
}

fn status_body(state: &AppState, f2b: &F2bStatus) -> Value {
    let (settings, settings_error) = load_settings(state);
    let cov = scan_coverage(state);
    let mut body = json!({
        "enabled": settings.enabled,
        "applied": applied(state),
        "nginx_adopted": nginx_adopted(state),
        "include_present": include_present(state),
        "settings": settings,
        "coverage": coverage_json(&cov),
        "fail2ban": f2b,
    });
    if let Some(err) = settings_error {
        body["settings_error"] = json!(err);
    }
    body
}

// ---------------- 路由 ----------------

pub async fn show(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let f2b = fail2ban_status(&state).await;
    Ok(Json(status_body(&state, &f2b)))
}

pub async fn put_settings(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(settings): Json<WafSettings>,
) -> ApiResult<Json<Value>> {
    settings.validate().map_err(ApiError::BadRequest)?;
    store_settings(&state, &settings)?;
    let preview = generate_preview(&state, &settings)?;
    // 危险正则只做静态提示，不阻断保存。响应新增 `warnings` 字段（附加，
    // 不改变既有字段语义）。
    let warnings = settings.warnings();
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "waf_settings",
        Some(&format!("enabled={} saved", settings.enabled)),
    )?;
    Ok(Json(json!({
        "settings": settings,
        "preview": {
            "http": preview.http,
            "server": preview.server,
            "ip_lists": preview.ip_lists,
        },
        "warnings": warnings,
    })))
}

pub async fn apply(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ApplyReq>,
) -> ApiResult<Json<Value>> {
    let (settings, err) = load_settings(&state);
    if let Some(e) = err {
        return Err(ApiError::BadRequest(e));
    }
    settings.validate().map_err(ApiError::BadRequest)?;
    let cfg = generate_preview(&state, &settings)?;

    let mut params = BTreeMap::from([
        ("http_conf".into(), cfg.http),
        ("server_conf".into(), cfg.server),
        ("ip_list".into(), cfg.ip_lists),
    ]);
    if let Some(unit) = req.nginx_unit.filter(|s| !s.trim().is_empty()) {
        params.insert("nginx_unit".into(), unit);
    }

    let pb = find_playbook(&state, "waf_apply")?;
    // 专用入口必须与 /playbooks/{id}/run 同版接入 step-up，否则被盗会话
    // 直接调 /waf/apply 就绕过了 C2b。校验在 start_run 之前。
    crate::auth::require_reauth(
        &state,
        &who,
        &ip,
        req.password.as_deref(),
        "playbook.run:waf_apply",
    )
    .await?;
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "waf_apply",
            reauth: ReauthProof::Verified,
        },
    )?;
    let record = await_done(&state, started).await?;
    Ok(Json(json!({ "run": run_view(&record) })))
}

pub async fn disable(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ApplyReq>,
) -> ApiResult<Json<Value>> {
    let mut params = BTreeMap::new();
    if let Some(unit) = req.nginx_unit.filter(|s| !s.trim().is_empty()) {
        params.insert("nginx_unit".into(), unit);
    }
    let pb = find_playbook(&state, "waf_disable")?;
    crate::auth::require_reauth(
        &state,
        &who,
        &ip,
        req.password.as_deref(),
        "playbook.run:waf_disable",
    )
    .await?;
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "waf_disable",
            reauth: ReauthProof::Verified,
        },
    )?;
    let record = await_done(&state, started).await?;
    Ok(Json(json!({ "run": run_view(&record) })))
}

pub async fn logs(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<LogsQuery>,
) -> ApiResult<Json<Value>> {
    let want = q.lines.unwrap_or(200).clamp(1, MAX_LOG_LINES as u32) as usize;
    let path = state.cfg.data_dir.join("waf").join("block.log");
    let (lines, truncated) = tail_lines(&path, MAX_LOG_LINES);
    let rule = q.rule.as_deref().unwrap_or("").trim();
    let ip = q.ip.as_deref().unwrap_or("").trim();
    let items: Vec<_> = lines
        .iter()
        .rev()
        .filter_map(|l| parse_line(l))
        .filter(|e| rule.is_empty() || e.rule == rule)
        .filter(|e| ip.is_empty() || e.ip == ip)
        .take(want)
        .collect();
    // 上面是从尾往前取，再倒回来保持时间正序
    let items: Vec<_> = items.into_iter().rev().collect();
    Ok(Json(json!({
        "items": items,
        "truncated": truncated || lines.len() > want,
    })))
}

pub async fn stats(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let path = state.cfg.data_dir.join("waf").join("block.log");
    let (lines, _) = tail_lines(&path, STATS_LINES);
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Ok(Json(json!(summarize(&refs, now))))
}

pub async fn ban(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<BanReq>,
) -> ApiResult<Json<Value>> {
    let f2b = fail2ban_status(&state).await;
    if !f2b.installed {
        return Err(ApiError::BadRequest(INSTALL_HINT.to_string()));
    }
    let pb = find_playbook(&state, "fail2ban_ban")?;
    crate::auth::require_reauth(
        &state,
        &who,
        &ip,
        req.password.as_deref(),
        "playbook.run:fail2ban_ban",
    )
    .await?;
    let params = BTreeMap::from([("jail".into(), "waf".into()), ("ip".into(), req.ip.clone())]);
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "waf_ban",
            reauth: ReauthProof::Verified,
        },
    )?;
    let record = await_done(&state, started).await?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "waf_ban",
        Some(&format!("ip={} status={}", req.ip, record.status)),
    )?;
    Ok(Json(json!({ "run": run_view(&record) })))
}

pub async fn sources(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(coverage_json(&scan_coverage(&state))))
}

fn tail_lines(path: &Path, max: usize) -> (Vec<String>, bool) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        // 还没启用过 WAF 时文件不存在，属于常态，不刷日志。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Vec::new(), false),
        Err(e) => {
            // 轮转/权限等竞态：读取失败按空处理并记录，不让接口 500。
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "读取 WAF 拦截日志失败，按空处理"
            );
            return (Vec::new(), false);
        }
    };
    let all: Vec<String> = text.lines().map(str::to_string).collect();
    if all.len() <= max {
        (all, false)
    } else {
        (all[all.len() - max..].to_vec(), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::AuthUser;
    use crate::build_router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use std::path::PathBuf;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::db::Db;
    use zaobot_core::model::{Identity, ManagedRow};
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};
    use zaobot_waf::{UriExemption, UriMatch};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    fn temp_root(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("zaobot-waf-f2b-{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/fail2ban/jail.d")).unwrap();
        std::fs::create_dir_all(root.join("etc/fail2ban/filter.d")).unwrap();
        root
    }

    const TEST_PASSWORD: &str = "ZaoBot-Test-12345";

    fn seed_admin(st: &AppState) {
        if st.db.find_user("admin").unwrap().is_none() {
            let hash = zaobot_core::auth::hash_password(TEST_PASSWORD).unwrap();
            st.db.create_user("admin", &hash, false).unwrap();
        }
    }

    fn adopt_nginx(st: &AppState) {
        let include = st
            .cfg
            .data_dir
            .join("nginx-host")
            .join("conf.d")
            .join("00-zaobot.conf");
        std::fs::create_dir_all(include.parent().unwrap()).unwrap();
        std::fs::write(
            &include,
            "# 由 ZaoBot 生成\ninclude /tmp/sites-enabled/*.conf;\n",
        )
        .unwrap();
        let site_root = st.cfg.data_dir.join("nginx");
        std::fs::create_dir_all(site_root.join("sites-available")).unwrap();
        std::fs::create_dir_all(site_root.join("sites-enabled")).unwrap();
        let row = ManagedRow {
            id: "mg_waf".into(),
            kind: "nginx".into(),
            key: "default".into(),
            paths: serde_json::to_string(&[
                site_root.display().to_string(),
                include.display().to_string(),
            ])
            .unwrap(),
            meta: "{}".into(),
            created_by: "admin".into(),
            created_at: 0,
        };
        st.db.upsert_managed(&row).unwrap();
        st.refresh_zaobot_vars();
        st.engine.set_ownership(
            Ownership::with_roots(
                vec![
                    site_root.display().to_string(),
                    include.display().to_string(),
                    st.cfg.data_dir.join("waf").display().to_string(),
                ],
                vec![],
            )
            .adopting(vec!["nginx".into()]),
        );
    }

    async fn login_app(name: &str) -> (axum::Router, AppState, String) {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open(&cfg.db_path()).unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        let st = AppState::for_test(cfg, db);
        let app = build_router(st.clone());
        let body = json!({"username": "admin", "password": "Admin-12345"});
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
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        (app, st, cookie)
    }

    async fn call(
        app: &axum::Router,
        method: &str,
        uri: &str,
        cookie: &str,
        body: Option<Value>,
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
        let resp = app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    #[tokio::test]
    async fn get_shape_uses_defaults_when_nothing_is_stored() {
        let st = state("waf-get-shape");
        let f2b = F2bStatus::default();
        let v = status_body(&st, &f2b);
        assert_eq!(v["enabled"], false);
        assert_eq!(v["applied"], false);
        assert_eq!(v["nginx_adopted"], false);
        assert_eq!(v["include_present"], false);
        assert_eq!(v["settings"]["enabled"], false);
        assert!(v["coverage"]["protected"].as_array().unwrap().is_empty());
        assert!(v["coverage"]["unprotected"].as_array().unwrap().is_empty());
        assert_eq!(v["fail2ban"]["installed"], false);
        assert!(v.get("settings_error").is_none());
    }

    #[tokio::test]
    async fn invalid_stored_json_falls_back_with_settings_error() {
        let st = state("waf-bad-json");
        st.db.set_setting(SETTINGS_KEY, "{not json").unwrap();
        let v = status_body(&st, &F2bStatus::default());
        assert_eq!(v["settings"]["enabled"], false);
        assert!(
            v["settings_error"].as_str().unwrap().contains("无法解析"),
            "{}",
            v["settings_error"]
        );
    }

    #[tokio::test]
    async fn put_validates_and_does_not_apply() {
        let (app, st, cookie) = login_app("waf-put").await;
        adopt_nginx(&st);
        let s = WafSettings {
            enabled: true,
            ..Default::default()
        };
        let (status, body) = call(
            &app,
            "PUT",
            "/api/waf/settings",
            &cookie,
            Some(serde_json::to_value(&s).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["settings"]["enabled"], true);
        assert!(body["preview"]["http"].as_str().unwrap().contains("map "));
        assert!(
            !st.cfg.data_dir.join("waf").join("http.conf").exists(),
            "PUT 只存不应用"
        );
        let stored = st.db.get_setting(SETTINGS_KEY).unwrap().unwrap();
        assert!(stored.contains("\"enabled\":true"), "{stored}");
    }

    #[tokio::test]
    async fn put_persists_exempt_uris_and_preview_uses_map() {
        let (app, st, cookie) = login_app("waf-put-exempt").await;
        adopt_nginx(&st);
        let s = WafSettings {
            enabled: true,
            exempt_uris: vec![
                UriExemption {
                    host: "example.com".into(),
                    path: "/api/webhook".into(),
                    match_kind: UriMatch::Prefix,
                },
                UriExemption {
                    host: String::new(),
                    path: "/healthz".into(),
                    match_kind: UriMatch::Exact,
                },
            ],
            ..Default::default()
        };
        let (status, body) = call(
            &app,
            "PUT",
            "/api/waf/settings",
            &cookie,
            Some(serde_json::to_value(&s).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["settings"]["exempt_uris"],
            serde_json::to_value(&s.exempt_uris).unwrap()
        );
        let http = body["preview"]["http"].as_str().unwrap();
        assert!(http.contains("$waf_exempt"), "预览缺少 $waf_exempt：{http}");
        let stored = st.db.get_setting(SETTINGS_KEY).unwrap().unwrap();
        assert!(stored.contains("/api/webhook"), "{stored}");
    }

    #[tokio::test]
    async fn put_rejects_invalid_fields() {
        let (app, _, cookie) = login_app("waf-put-bad").await;
        let mut s = WafSettings::default();
        s.allow_methods.clear();
        let (status, body) = call(
            &app,
            "PUT",
            "/api/waf/settings",
            &cookie,
            Some(serde_json::to_value(&s).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains("至少"), "{body}");
    }

    #[tokio::test]
    async fn put_rejects_out_of_range_block_log_settings() {
        let (app, _, cookie) = login_app("waf-put-block-log").await;
        let cases = [
            (1024u64 * 1024 - 1, 7u32),
            (100 * 1024 * 1024 + 1, 7),
            (10 * 1024 * 1024, 0),
            (10 * 1024 * 1024, 11),
        ];
        for (max_bytes, keep) in cases {
            let s = WafSettings {
                block_log_max_bytes: max_bytes,
                block_log_keep: keep,
                ..Default::default()
            };
            let (status, body) = call(
                &app,
                "PUT",
                "/api/waf/settings",
                &cookie,
                Some(serde_json::to_value(&s).unwrap()),
            )
            .await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{max_bytes}/{keep}: {body}"
            );
            assert!(
                body["error"].as_str().unwrap().contains("block_log"),
                "{max_bytes}/{keep}: {body}"
            );
        }
    }

    #[tokio::test]
    async fn put_returns_regex_warnings_without_blocking() {
        let (app, st, cookie) = login_app("waf-put-warnings").await;
        let s = WafSettings {
            custom_rules: vec![zaobot_waf::CustomRule {
                id: "c1".into(),
                name: "可疑正则".into(),
                target: zaobot_waf::RuleTarget::Args,
                pattern: "(a+)+".into(),
                enabled: true,
            }],
            ..Default::default()
        };
        let (status, body) = call(
            &app,
            "PUT",
            "/api/waf/settings",
            &cookie,
            Some(serde_json::to_value(&s).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let warnings = body["warnings"].as_array().expect("warnings 必须是数组");
        assert!(
            warnings
                .iter()
                .any(|w| w.as_str().unwrap_or("").contains("嵌套量词")),
            "{body}"
        );
        let stored = st.db.get_setting(SETTINGS_KEY).unwrap().unwrap();
        assert!(stored.contains("(a+)+"), "警告不阻断保存：{stored}");
    }

    #[tokio::test]
    async fn coverage_splits_sites_with_and_without_the_include() {
        let st = state("waf-cov");
        adopt_nginx(&st);
        let avail = st.cfg.data_dir.join("nginx").join("sites-available");
        let data = data_dir_str(&st);
        std::fs::write(
            avail.join("protected.example.conf"),
            format!("server {{\n    include {data}/waf/server.conf;\n}}\n"),
        )
        .unwrap();
        std::fs::write(avail.join("plain.example.conf"), "server { listen 80; }\n").unwrap();
        let cov = scan_coverage(&st);
        assert_eq!(cov.protected, vec!["protected.example".to_string()]);
        assert_eq!(cov.unprotected.len(), 1);
        assert_eq!(cov.unprotected[0]["domain"], "plain.example");
        let missing = cov.unprotected[0]["missing"].as_str().unwrap();
        assert_eq!(missing, format!("include {data}/waf/server.conf;"));
        assert!(!missing.contains("/waf/waf/"), "{missing}");
    }

    #[tokio::test]
    async fn include_present_and_applied_use_the_single_waf_segment() {
        let st = state("waf-include-present");
        adopt_nginx(&st);
        let data = data_dir_str(&st);
        let include = st.engine.zaobot_value("nginx_include").unwrap();
        // 真实 waf_apply 写出来的就是这一行，而不是 /waf/waf/http.conf。
        std::fs::write(
            &include,
            format!("# zaobot\ninclude {data}/waf/http.conf;\n"),
        )
        .unwrap();
        std::fs::create_dir_all(st.cfg.data_dir.join("waf")).unwrap();
        std::fs::write(st.cfg.data_dir.join("waf/http.conf"), "# http\n").unwrap();

        assert!(include_present(&st), "单层 include 行必须被认出来");
        assert!(applied(&st), "配置已落盘且已挂载时 applied 为 true");
        let body = status_body(&st, &F2bStatus::default());
        assert_eq!(body["include_present"], true);
        assert_eq!(body["applied"], true);
    }

    #[tokio::test]
    async fn apply_passes_generated_texts_into_the_playbook() {
        let st = state("waf-apply-params");
        adopt_nginx(&st);
        let s = WafSettings {
            enabled: true,
            ..Default::default()
        };
        store_settings(&st, &s).unwrap();

        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("nginx", "syntax is ok\n")
                .stub_ok("systemctl", "active\n"),
        );
        let dynr: Arc<dyn CommandRunner> = mock.clone();
        st.engine.set_ownership(st.engine.ownership());
        // 换执行器：引擎与 runner 一起换成桩，避免真调 nginx。
        let engine = Engine::new(dynr.clone());
        engine.set_ownership(st.engine.ownership());
        engine.set_zaobot_value("data_dir", data_dir_str(&st));
        engine.set_zaobot_value(
            "nginx_include",
            st.engine.zaobot_value("nginx_include").unwrap(),
        );
        let mut st = st;
        st.engine = Arc::new(engine);
        st.runner = dynr;
        seed_admin(&st);

        let Json(body) = apply(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(ApplyReq {
                nginx_unit: None,
                password: Some(TEST_PASSWORD.into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(body["run"]["status"], "ok", "{body}");
        assert_eq!(body["run"]["playbook_id"], "waf_apply");
        let http = std::fs::read_to_string(st.cfg.data_dir.join("waf/http.conf")).unwrap();
        assert!(http.contains("map $args"), "{http}");
        let include =
            std::fs::read_to_string(st.engine.zaobot_value("nginx_include").unwrap()).unwrap();
        assert!(
            include.contains(&format!("include {}/waf/http.conf;", data_dir_str(&st))),
            "{include}"
        );
    }

    #[tokio::test]
    async fn logs_filter_and_cap() {
        let st = state("waf-logs");
        let dir = st.cfg.data_dir.join("waf");
        std::fs::create_dir_all(&dir).unwrap();
        let mut text = String::new();
        for i in 0..5 {
            text.push_str(&format!(
                "2026-11-20T12:00:0{i}Z\t203.0.113.{i}\texample.com\t\"GET / HTTP/1.1\"\t403\t{}\t\"ua\"\n",
                if i % 2 == 0 { "ua" } else { "signature" }
            ));
        }
        std::fs::write(dir.join("block.log"), text).unwrap();
        let Json(v) = logs(
            State(st.clone()),
            auth(),
            Query(LogsQuery {
                lines: Some(10),
                rule: Some("ua".into()),
                ip: None,
            }),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|e| e["rule"] == "ua"));
    }

    #[tokio::test]
    async fn stats_pass_through_summarize() {
        let st = state("waf-stats");
        let dir = st.cfg.data_dir.join("waf");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("block.log"),
            "2026-11-20T12:00:00Z\t203.0.113.9\texample.com\t\"GET / HTTP/1.1\"\t403\tua\t\"x\"\n",
        )
        .unwrap();
        let Json(v) = stats(State(st), auth()).await.unwrap();
        assert_eq!(v["total"], 1);
        assert_eq!(v["by_rule"][0][0], "ua");
    }

    #[test]
    fn tail_lines_missing_or_empty_files_are_empty() {
        let st = state("waf-tail-empty");
        let path = st.cfg.data_dir.join("waf").join("block.log");
        let (lines, truncated) = tail_lines(&path, 10);
        assert!(lines.is_empty());
        assert!(!truncated);

        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"").unwrap();
        let (lines, truncated) = tail_lines(&path, 10);
        assert!(lines.is_empty(), "轮转后当前文件为空");
        assert!(!truncated);
    }

    /// `/api/waf` 的 fail2ban 段必须从 `AppState.sys_root` 读，而不是宿主 `/etc`。
    #[tokio::test]
    async fn fail2ban_status_reads_the_state_sys_root() {
        let root = temp_root("sys-root");
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-waf.local"),
            "[zaobot-waf]\nenabled = true\nfilter = zaobot-waf\n\
             logpath = /tmp/zaobot-waf-block.log\nbackend = auto\n\
             maxretry = 20\nfindtime = 5m\nbantime = 1h\n",
        )
        .unwrap();
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-waf"],
                    CmdOutput::ok(
                        "Status for the jail: zaobot-waf\n\
                         |- Total failed:\t4\n\
                         `- Banned IP list:\t203.0.113.9\n",
                    ),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-waf", "journalmatch"],
                    CmdOutput::ok("No journal match filter set\n"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-waf", "logpath"],
                    CmdOutput::ok("/tmp/zaobot-waf-block.log\n"),
                ),
        );
        let dynr: Arc<dyn CommandRunner> = mock;
        let mut st = state("waf-f2b-sys-root");
        st.sys_root = root.clone();
        st.runner = dynr;

        let Json(v) = show(State(st), auth()).await.unwrap();
        let file = v["fail2ban"]["jails"]["waf"]["file"]
            .as_str()
            .expect("临时根里的 WAF jail 必须被读到");
        assert!(
            file.starts_with(root.to_str().unwrap()),
            "jail 文件应来自临时根：{file}"
        );
        assert!(!file.starts_with("/etc/"), "不能回落到宿主 /etc：{file}");
        assert_eq!(v["fail2ban"]["jails"]["waf"]["total_failed"], 4);
        assert_eq!(v["fail2ban"]["banned"]["waf"][0], "203.0.113.9");
    }

    #[tokio::test]
    async fn ban_without_fail2ban_is_400_with_install_hint() {
        let st = state("waf-ban-missing");
        let err = ban(
            State(st),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(BanReq {
                ip: "203.0.113.9".into(),
                password: None,
            }),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => {
                assert!(m.contains("apt install fail2ban"), "{m}");
            }
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn ban_runs_fail2ban_ban_when_installed() {
        let mut st = state("waf-ban-ok");
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["set"], CmdOutput::ok("1\n")),
        );
        let dynr: Arc<dyn CommandRunner> = mock.clone();
        let engine = Engine::new(dynr.clone());
        engine.set_ownership(Ownership::permissive());
        st.engine = Arc::new(engine);
        st.runner = dynr;
        seed_admin(&st);

        let Json(body) = ban(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(BanReq {
                ip: "203.0.113.9".into(),
                password: Some(TEST_PASSWORD.into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(body["run"]["playbook_id"], "fail2ban_ban");
        assert_eq!(body["run"]["status"], "ok", "{body}");
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("banip") && c.contains("203.0.113.9")),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn requires_login() {
        let (app, _, _) = login_app("waf-auth").await;
        let (status, _) = call(&app, "GET", "/api/waf", "zaobot_sid=nope", None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn sources_matches_coverage() {
        let st = state("waf-src");
        adopt_nginx(&st);
        let Json(v) = sources(State(st.clone()), auth()).await.unwrap();
        let cov = scan_coverage(&st);
        assert_eq!(v["protected"], json!(cov.protected));
        assert_eq!(v["unprotected"], json!(cov.unprotected));
    }

    #[tokio::test]
    async fn put_is_audited() {
        let (app, st, cookie) = login_app("waf-audit").await;
        let s = WafSettings::default();
        let (status, _) = call(
            &app,
            "PUT",
            "/api/waf/settings",
            &cookie,
            Some(serde_json::to_value(&s).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let rows = st.db.recent_audit(10).unwrap();
        assert!(rows.iter().any(|r| r.action == "waf_settings"), "{rows:?}");
    }

    // ---------------- C2b：WAF 专用入口必须 step-up ----------------

    #[tokio::test]
    async fn waf_apply_without_password_is_reauth_required_and_creates_no_run() {
        let st = state("c2b-waf-apply-missing");
        seed_admin(&st);
        let err = apply(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(ApplyReq {
                nginx_unit: None,
                password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        assert!(
            st.db
                .recent_audit(10)
                .unwrap()
                .iter()
                .all(|a| a.action != "playbook_run" && a.action != "reauth_failed")
        );
    }

    #[tokio::test]
    async fn waf_apply_wrong_password_audits_the_scope() {
        let st = state("c2b-waf-apply-wrong");
        seed_admin(&st);
        let err = apply(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(ApplyReq {
                nginx_unit: None,
                password: Some("Wrong-Pass-1".into()),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let rows = st.db.recent_audit(20).unwrap();
        let failed = rows
            .iter()
            .find(|a| a.action == "reauth_failed")
            .expect("错密码必须审计");
        assert_eq!(failed.detail.as_deref(), Some("playbook.run:waf_apply"));
    }

    #[tokio::test]
    async fn waf_disable_without_password_is_reauth_required() {
        let st = state("c2b-waf-disable-missing");
        seed_admin(&st);
        let err = disable(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(ApplyReq {
                nginx_unit: None,
                password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn waf_ban_without_password_is_reauth_required() {
        let mut st = state("c2b-waf-ban-missing");
        seed_admin(&st);
        let mock = Arc::new(MockRunner::new().stub_args(
            "fail2ban-client",
            &["--version"],
            CmdOutput::ok("v0.11\n"),
        ));
        let dynr: Arc<dyn CommandRunner> = mock.clone();
        st.engine = Arc::new(Engine::new(dynr.clone()));
        st.engine.set_ownership(Ownership::permissive());
        st.runner = dynr;

        let err = ban(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(BanReq {
                ip: "203.0.113.9".into(),
                password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty(), "不能启动 ban 剧本");
    }
}
