//! 系统身份：主机名与时区的读取、校验与写入。
//!
//! ```text
//! GET /api/system/timezones        → { items, note }
//! PUT /api/system/hostname         { hostname, password } → { ok, hostname }
//! PUT /api/system/timezone         { timezone, password } → { ok, timezone }
//! ```
//!
//! 两条写接口都要求当前密码再认证、写 `system_hostname_changed` /
//! `system_timezone_changed` 审计，命令参数按 argv 传递，不拼 shell。
//! 只接受已安装的 systemd 工具（`hostnamectl` / `timedatectl`）；非 systemd
//! 环境返回明确错误，不悄悄改 `/etc/localtime` 或 `/etc/hostname`。
//!
//! 时区列表优先 `timedatectl list-timezones`，失败时回退只读的
//! `/usr/share/zoneinfo/zone.tab`；列表只用于 UI，写入仍要求 zoneinfo 文件存在。

use crate::auth::{AuthUser, ClientIp, require_reauth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use zaobot_core::host::current_timezone;
use zaobot_tools::CmdOutput;

const CMD_TIMEOUT: Duration = Duration::from_secs(30);
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const ZONEINFO_ROOT: &str = "/usr/share/zoneinfo";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostnameReq {
    pub hostname: String,
    pub password: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimezoneReq {
    pub timezone: String,
    pub password: String,
}

/// `GET /api/system/updates` 的查询参数。只有 `refresh=1` 有意义；
/// 其它值一律按「不刷新」处理，不接受任何命令或路径参数。
#[derive(Default, Deserialize)]
pub struct UpdatesQuery {
    pub refresh: Option<String>,
}

fn wants_refresh(raw: Option<&str>) -> bool {
    raw.map(str::trim) == Some("1")
}

/// 主机名：单标签或 FQDN，标签只允许 ASCII 字母数字与连字符。
pub fn valid_hostname(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("主机名不能为空".into());
    }
    if name.len() > 253 {
        return Err("主机名不能超过 253 个字符".into());
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err("主机名不能以点开头/结尾，也不能包含连续的点".into());
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("主机名的每个标签必须为 1..63 个字符".into());
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err("主机名标签不能以连字符开头或结尾".into());
        }
        if !label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err("主机名只允许字母、数字、连字符与点".into());
        }
    }
    Ok(name.to_string())
}

/// 时区名：`Area/City`、`UTC` 等。字符集先收窄，再要求 zoneinfo 文件真实存在。
pub fn valid_timezone(raw: &str) -> Result<String, String> {
    let zone = raw.trim();
    if zone.is_empty() {
        return Err("时区不能为空".into());
    }
    if zone.len() > 128 {
        return Err("时区名不能超过 128 个字符".into());
    }
    if zone.starts_with('/') || zone.ends_with('/') || zone.contains("//") {
        return Err("时区名不能以斜杠开头/结尾，也不能包含连续斜杠".into());
    }
    for segment in zone.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err("时区名包含非法路径段".into());
        }
        if !segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
        {
            return Err("时区名只允许字母、数字、_ + - 与 /".into());
        }
    }
    let root = Path::new(ZONEINFO_ROOT);
    if root.is_dir() {
        let path = root.join(zone);
        // UTC 等常见名称在 Debian 上是指向 Etc/UTC 的软链；跟随后再检查类型。
        let meta =
            std::fs::metadata(&path).map_err(|_| format!("时区 `{zone}` 不在本机 zoneinfo 中"))?;
        if !meta.is_file() {
            return Err(format!("时区 `{zone}` 不是普通文件"));
        }
        let real =
            std::fs::canonicalize(&path).map_err(|e| format!("无法解析时区 `{zone}`：{e}"))?;
        let root_real =
            std::fs::canonicalize(root).map_err(|e| format!("无法解析 zoneinfo 根目录：{e}"))?;
        if !real.starts_with(&root_real) {
            return Err(format!("时区 `{zone}` 指向 zoneinfo 之外的路径"));
        }
    }
    Ok(zone.to_string())
}

fn parse_zone_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let zone = line.trim();
        if zone.is_empty() {
            continue;
        }
        // list-timezones 只给名字；这里只做字符集检查，文件存在性留给写入时。
        if zone.len() <= 128
            && !zone.starts_with('/')
            && !zone.ends_with('/')
            && zone.split('/').all(|part| {
                !part.is_empty()
                    && part != "."
                    && part != ".."
                    && part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
            })
            && !out.iter().any(|seen| seen == zone)
        {
            out.push(zone.to_string());
        }
    }
    out.sort();
    out
}

fn zone_tab() -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(format!("{ZONEINFO_ROOT}/zone.tab")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let Some(zone) = fields.get(2) else { continue };
        if let Ok(zone) = valid_timezone_format(zone)
            && !out.iter().any(|seen| seen == &zone)
        {
            out.push(zone);
        }
    }
    out.sort();
    out
}

/// 只检查格式（列表回退用）；不要求 zoneinfo 文件存在。
fn valid_timezone_format(raw: &str) -> Result<String, String> {
    let zone = raw.trim();
    if zone.is_empty() || zone.len() > 128 || zone.starts_with('/') || zone.ends_with('/') {
        return Err("非法时区名".into());
    }
    if zone.split('/').any(|part| {
        part.is_empty()
            || part == "."
            || part == ".."
            || !part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'))
    }) {
        return Err("非法时区名".into());
    }
    Ok(zone.to_string())
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .chars()
        .take(300)
        .collect()
}

async fn run(state: &AppState, program: &str, args: &[&str], label: &str) -> ApiResult<CmdOutput> {
    let argv: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
    let out = state
        .runner
        .run(program, &argv, CMD_TIMEOUT)
        .await
        .map_err(|e| ApiError::BadRequest(format!("{label}失败：{e}")))?;
    if out.success() {
        Ok(out)
    } else {
        let reason = first_line(&out.stderr);
        let reason = if reason.is_empty() {
            format!("退出码 {}", out.code)
        } else {
            reason
        };
        Err(ApiError::BadRequest(format!("{label}失败：{reason}")))
    }
}

pub async fn timezones(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let listed = state
        .runner
        .run("timedatectl", &["list-timezones".to_string()], LIST_TIMEOUT)
        .await
        .ok()
        .filter(CmdOutput::success)
        .map(|out| parse_zone_list(&out.stdout))
        .unwrap_or_default();
    let (items, note) = if listed.is_empty() {
        let fallback = zone_tab();
        let note = if fallback.is_empty() {
            Some("timedatectl 与 zone.tab 都不可用；仍可手工输入已安装的时区名。".to_string())
        } else {
            Some("timedatectl 不可用，列表来自 /usr/share/zoneinfo/zone.tab。".to_string())
        };
        (fallback, note)
    } else {
        (listed, None)
    };
    Ok(Json(json!({ "items": items, "note": note })))
}

/// `GET /api/system/updates`：只读的 apt 模拟检查。
///
/// 生产根固定为 `/`；响应里的降级（容器 / 无 apt-get / 超时 / 无法解析）
/// 都是 200 + `available=false`，不 500。鉴权走登录态，不要求再认证、
/// 不写审计——与磁盘 / 服务的只读探测一致。
pub async fn updates(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<UpdatesQuery>,
) -> Json<Value> {
    let refresh = wants_refresh(query.refresh.as_deref());
    Json(
        state
            .updates_cache
            .get_or_probe(state.runner.clone(), Path::new("/"), refresh)
            .await,
    )
}

pub async fn put_hostname(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<HostnameReq>,
) -> ApiResult<Json<Value>> {
    require_reauth(&state, &who, &ip, Some(&req.password), "system.hostname").await?;
    let hostname = valid_hostname(&req.hostname).map_err(ApiError::BadRequest)?;
    let old = state.host.snapshot().hostname;
    run(
        &state,
        "hostnamectl",
        &["set-hostname", &hostname],
        "修改主机名",
    )
    .await?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "system_hostname_changed",
        Some(&format!("{old} -> {hostname}")),
    )?;
    Ok(Json(json!({
        "ok": true,
        "hostname": hostname,
        "note": "新主机名立即生效；面板自签 TLS 证书的 SAN 不会自动重签，必要时重启面板或重新签发证书。",
    })))
}

pub async fn put_timezone(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<TimezoneReq>,
) -> ApiResult<Json<Value>> {
    require_reauth(&state, &who, &ip, Some(&req.password), "system.timezone").await?;
    let timezone = valid_timezone(&req.timezone).map_err(ApiError::BadRequest)?;
    let old = current_timezone();
    run(
        &state,
        "timedatectl",
        &["set-timezone", &timezone],
        "修改时区",
    )
    .await?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "system_timezone_changed",
        Some(&format!("{old} -> {timezone}")),
    )?;
    Ok(Json(json!({
        "ok": true,
        "timezone": timezone,
        "note": "新时区影响系统日志与定时任务显示；已运行的进程不会被重启。",
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zaobot_core::config::test_config;
    use zaobot_core::db::Db;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    #[test]
    fn hostname_validation() {
        for good in ["zaobot", "srv-1.example.com", "a"] {
            assert_eq!(valid_hostname(good).unwrap(), good);
        }
        for bad in [
            "",
            " ",
            "-a",
            "a-",
            "a..b",
            "a_b",
            "a/b",
            "a b",
            &"a".repeat(64),
        ] {
            assert!(valid_hostname(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn timezone_validation_and_listing() {
        assert!(valid_timezone("UTC").is_ok());
        assert!(valid_timezone("Asia/Shanghai").is_ok());
        assert!(valid_timezone("Etc/GMT+8").is_ok());
        for bad in [
            "",
            "/etc/passwd",
            "Asia/../UTC",
            "Asia//Shanghai",
            "Asia/Shang hai",
            "Asia/UTC;",
        ] {
            assert!(valid_timezone(bad).is_err(), "{bad:?}");
        }
        let zones = parse_zone_list("UTC\nAsia/Shanghai\nAsia/Shanghai\nbad zone\n");
        assert_eq!(zones, vec!["Asia/Shanghai", "UTC"]);
    }

    #[test]
    fn first_line_is_bounded() {
        let long = "x".repeat(500);
        assert_eq!(first_line(&format!("\n  {long}\nnext")), "x".repeat(300));
    }

    fn state(name: &str, runner: Arc<MockRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        let dyn_runner: Arc<dyn CommandRunner> = runner;
        AppState::for_test(cfg, db).with_runner(dyn_runner)
    }

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    #[tokio::test]
    async fn timezone_list_and_writes_use_fixed_argv_and_reauth() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "timedatectl",
                    &["list-timezones"],
                    CmdOutput::ok("UTC\nAsia/Shanghai\n"),
                )
                .stub_args(
                    "timedatectl",
                    &["set-timezone", "Asia/Shanghai"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "hostnamectl",
                    &["set-hostname", "srv-1.example.com"],
                    CmdOutput::ok(""),
                ),
        );
        let st = state("system-identity", runner.clone());
        let zones = timezones(State(st.clone()), auth()).await.unwrap().0;
        assert_eq!(zones["items"], json!(["Asia/Shanghai", "UTC"]));

        let missing = put_timezone(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(TimezoneReq {
                timezone: "Asia/Shanghai".into(),
                password: "wrong".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(missing, ApiError::ReauthFailed), "{missing:?}");

        let ok = put_timezone(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(TimezoneReq {
                timezone: "Asia/Shanghai".into(),
                password: "Admin-12345".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(ok["timezone"], "Asia/Shanghai");

        let host = put_hostname(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(HostnameReq {
                hostname: "srv-1.example.com".into(),
                password: "Admin-12345".into(),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(host["hostname"], "srv-1.example.com");
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|call| call == "timedatectl set-timezone Asia/Shanghai"),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|call| call == "hostnamectl set-hostname srv-1.example.com"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn invalid_values_are_rejected_before_running_commands() {
        let runner = Arc::new(MockRunner::new());
        let st = state("system-identity-invalid", runner.clone());
        let bad_host = put_hostname(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(HostnameReq {
                hostname: "-bad".into(),
                password: "Admin-12345".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_host, ApiError::BadRequest(_)));
        let bad_zone = put_timezone(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(TimezoneReq {
                timezone: "Asia/../UTC".into(),
                password: "Admin-12345".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(bad_zone, ApiError::BadRequest(_)));
        assert!(runner.calls().is_empty(), "校验失败不能执行任何命令");
    }

    #[test]
    fn refresh_param_only_accepts_exact_one() {
        assert!(wants_refresh(Some("1")));
        assert!(wants_refresh(Some(" 1 ")));
        for raw in [None, Some(""), Some("0"), Some("true"), Some("2")] {
            assert!(!wants_refresh(raw), "{raw:?}");
        }
    }

    #[tokio::test]
    async fn system_updates_route_is_authenticated_read_only_and_accepts_refresh() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let runner = Arc::new(MockRunner::new().stub_args(
            "apt-get",
            &["-s", "dist-upgrade"],
            CmdOutput::ok("0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.\n"),
        ));
        let app = crate::build_router(state("system-updates-route", runner.clone()));

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/system/updates")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let cookie = login_cookie(&app).await;
        for uri in ["/api/system/updates", "/api/system/updates?refresh=1"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{uri}");
            let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(body["checked_at"].as_i64().is_some(), "{uri} → {body}");
            assert!(body.get("container").is_some(), "{uri} → {body}");
            assert!(body.get("reboot").is_some(), "{uri} → {body}");
        }

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/system/updates")
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} /api/system/updates 不该存在"
            );
        }

        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/system/updates/extra")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    /// 直接走真实登录接口，拿到可用于后续请求的 session cookie。
    async fn login_cookie(app: &axum::Router) -> String {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let body = json!({
            "username": "admin",
            "password": "Admin-12345",
        });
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
        assert_eq!(resp.status(), StatusCode::OK, "测试管理员登录应成功");
        resp.headers()
            .get("set-cookie")
            .and_then(|value| value.to_str().ok())
            .expect("登录响应必须带 Set-Cookie")
            .split(';')
            .next()
            .expect("cookie 至少有一段")
            .to_string()
    }
}
