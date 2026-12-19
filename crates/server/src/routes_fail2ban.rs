//! fail2ban 接口：**只读**。
//!
//! ```text
//! GET /api/fail2ban → { installed, running, jails: { sshd, waf }, banned: { sshd, waf } }
//! ```
//!
//! 与 SSH / 防火墙页同一个原则：这里只回答「现在是什么状态」。启用、调参、
//! 封禁、解封**只走内置剧本**（`fail2ban_enable` / `fail2ban_disable` /
//! `fail2ban_ban` / `fail2ban_unban`），因此每一次写入都经过参数校验、预演、
//! 审计与危险确认。这里开一条直连写路由，等于绕开 `crate::f2b` 的备份 /
//! `-t` / reload / 轮询 / 回滚。
//!
//! 状态读取直接调用 `zaobot_playbook::f2b` 的只读函数，不产生执行记录。

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};
use zaobot_playbook::f2b::{F2bRoot, F2bStatus};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 生产 `sys_root` 为 `/`、`cfg.data_dir` 为 systemd 传入的数据目录；
/// 测试用临时根与临时数据目录。路径不接受请求参数。
/// 抽成函数是为了接口测试能用临时根，也让 WAF 状态页复用同一份构造。
pub(crate) fn root_for(state: &AppState) -> F2bRoot {
    F2bRoot::new(
        state.sys_root.clone(),
        state.cfg.data_dir.clone(),
        state.runner.clone(),
    )
}

async fn item(root: &F2bRoot) -> ApiResult<F2bStatus> {
    root.status(None).await.map_err(ApiError::internal)
}

pub async fn show(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let root = root_for(&state);
    Ok(Json(json!(item(&root).await?)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    fn temp_root(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("zaobot-f2b-route-{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/fail2ban/jail.d")).unwrap();
        std::fs::create_dir_all(root.join("etc/fail2ban/filter.d")).unwrap();
        root
    }

    fn cfg(root: &Path, runner: &Arc<MockRunner>) -> F2bRoot {
        let runner: Arc<dyn zaobot_tools::CommandRunner> = runner.clone();
        F2bRoot::new(root, root.join("var/lib/zaobot"), runner)
    }

    fn status_out(jail: &str, banned: &str) -> CmdOutput {
        CmdOutput::ok(format!(
            "Status for the jail: {jail}\n\
             `- Banned IP list:\t{banned}\n"
        ))
    }

    /// 建一个带登录态的路由：用户写进内存库，cookie 从真实 `/api/auth/login`
    /// 拿。路由测试因此会经过鉴权中间件，而不是直接绕过 `AuthUser`。
    async fn login_app(st: &AppState, password: &str) -> (axum::Router, String) {
        let hash = zaobot_core::auth::hash_password(password).unwrap();
        st.db.create_user("admin", &hash, false).unwrap();
        let app = crate::build_router(st.clone());
        let body = json!({ "username": "admin", "password": password });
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
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        (app, cookie)
    }

    async fn get_json(app: &axum::Router, uri: &str, cookie: &str) -> (StatusCode, Value) {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    #[tokio::test]
    async fn status_returns_the_interface_shape() {
        let root = temp_root("shape");
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 2222\nbackend = systemd\n\
             maxretry = 5\nfindtime = 10m\nbantime = 120m\n",
        )
        .unwrap();
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-waf.local"),
            "[zaobot-waf]\nenabled = true\nfilter = zaobot-waf\n\
             logpath = /var/lib/zaobot/waf/block.log\nbackend = auto\n\
             maxretry = 20\nfindtime = 5m\nbantime = 60m\n",
        )
        .unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", "198.51.100.7"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-waf"],
                    status_out("zaobot-waf", "203.0.113.9"),
                ),
        );

        let s = item(&cfg(&root, &runner)).await.unwrap();
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["installed"], true);
        assert_eq!(v["running"], true);
        assert!(v["jails"]["sshd"].is_object());
        assert!(v["jails"]["waf"].is_object());
        assert_eq!(v["jails"]["sshd"]["enabled"], true);
        assert_eq!(v["jails"]["sshd"]["port"], "2222");
        assert_eq!(
            v["jails"]["waf"]["logpath"],
            "/var/lib/zaobot/waf/block.log"
        );
        assert_eq!(v["banned"]["sshd"][0], "198.51.100.7");
        assert_eq!(v["banned"]["waf"][0], "203.0.113.9");
    }

    /// 路由级覆盖 8 个运行时字段：临时根里有 jail 文件，MockRunner 返回
    /// `status` 计数与两条 `get` 的装饰输出。请求走真实路由 + 登录态。
    #[tokio::test]
    async fn get_reports_all_runtime_fields_from_the_state_root() {
        let root = temp_root("runtime-fields");
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 2222\n\
             logpath = /var/log/auth.log\nmaxretry = 5\nfindtime = 10m\nbantime = 1h\n\
             journalmatch = _SYSTEMD_UNIT=sshd.service\n",
        )
        .unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    CmdOutput::ok(
                        "Status for the jail: zaobot-sshd\n\
                         |- Filter\n\
                         |  |- Currently failed:\t0\n\
                         |  |- Total failed:\t7\n\
                         |  `- File list:\t/var/log/auth.log\n\
                         `- Actions\n\
                            |- Currently banned:\t2\n\
                            |- Total banned:\t9\n\
                            `- Banned IP list:\t203.0.113.9 198.51.100.7\n",
                    ),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "journalmatch"],
                    CmdOutput::ok(
                        "Current match filter:\n\
                         `- _SYSTEMD_UNIT=ssh.service\n",
                    ),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "logpath"],
                    CmdOutput::ok(
                        "Current monitored log file(s):\n\
                         `- /var/log/auth.log\n",
                    ),
                ),
        );
        let dynr: Arc<dyn CommandRunner> = runner;
        let mut st = state("f2b-route-runtime-fields");
        st.sys_root = root;
        st.runner = dynr;

        let (app, cookie) = login_app(&st, "F2b-Route-12345").await;
        let (status, body) = get_json(&app, "/api/fail2ban", &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["installed"], true, "{body}");
        assert_eq!(body["running"], true, "{body}");

        let sshd = &body["jails"]["sshd"];
        assert_eq!(sshd["journalmatch"], "_SYSTEMD_UNIT=sshd.service");
        assert_eq!(sshd["effective_journalmatch"], "_SYSTEMD_UNIT=ssh.service");
        assert_eq!(sshd["logpath"], "/var/log/auth.log");
        assert_eq!(sshd["effective_logpath"], "/var/log/auth.log");
        assert_eq!(sshd["total_failed"], 7);
        assert_eq!(sshd["currently_banned"], 2);
        assert_eq!(sshd["healthy"], true, "{sshd}");
        assert_eq!(sshd["health_detail"], "", "{sshd}");

        assert_eq!(
            body["banned"]["sshd"],
            json!(["203.0.113.9", "198.51.100.7"]),
            "{body}"
        );
        assert!(body["jails"]["waf"].is_null(), "{body}");
    }

    /// 没有 jail 文件时两个 jail 都是 `null`，接口仍是 200，不因缺文件报 500。
    #[tokio::test]
    async fn get_without_jail_files_returns_null_jails_not_500() {
        let root = temp_root("no-jail-files");
        let mut st = state("f2b-route-no-jails");
        st.sys_root = root;
        st.runner = Arc::new(MockRunner::new());

        let (app, cookie) = login_app(&st, "F2b-Route-12345").await;
        let (status, body) = get_json(&app, "/api/fail2ban", &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["jails"]["sshd"].is_null(), "{body}");
        assert!(body["jails"]["waf"].is_null(), "{body}");
        assert!(body["banned"]["sshd"].as_array().unwrap().is_empty());
        assert!(body["banned"]["waf"].as_array().unwrap().is_empty());
        assert!(
            body["trusted_ips"].as_array().unwrap().is_empty(),
            "没有放行文件时 trusted_ips 是空数组，不是缺字段：{body}"
        );
    }

    /// 面板自有放行列表来自实例的 `cfg.data_dir`；坏行只进有界 note，
    /// 接口仍是 200，`trusted_ips` 只含校验通过的条目。
    #[tokio::test]
    async fn fail2ban_get_reports_trusted_ips_and_survives_a_malformed_file() {
        let mut st = state("f2b-route-trusted");
        let file = st.cfg.data_dir.join("fail2ban/trusted-ips");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "198.51.100.9\nnot-an-ip\n2001:db8::/32\n").unwrap();
        st.runner = Arc::new(MockRunner::new());

        let (app, cookie) = login_app(&st, "F2b-Route-12345").await;
        let (status, body) = get_json(&app, "/api/fail2ban", &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["trusted_ips"],
            json!(["198.51.100.9", "2001:db8::/32"]),
            "{body}"
        );
        assert!(
            !body["trusted_ips"]
                .as_array()
                .unwrap()
                .iter()
                .any(|ip| ip == "127.0.0.1/8"),
            "固定面板网段不属于面板自有列表：{body}"
        );
        assert!(
            body["message"].as_str().unwrap_or("").contains("无效"),
            "坏行要有可见的有界警告：{body}"
        );
    }

    /// 路由构造的根必须取 `AppState`：`sys_root` 与 `cfg.data_dir` 都来自
    /// 实例配置，而不是 `F2bRoot::production` 里的 `/` + `Config::default()`。
    #[tokio::test]
    async fn root_for_uses_the_state_paths_and_data_dir() {
        let root = temp_root("root-for");
        let mut st = state("f2b-route-root-for");
        let data = st.cfg.data_dir.clone();
        std::fs::create_dir_all(data.join("waf")).unwrap();
        std::fs::write(data.join("waf/block.log"), "").unwrap();
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-waf.local"),
            format!(
                "[zaobot-waf]\nenabled = true\nfilter = zaobot-waf\n\
                 logpath = {}/waf/block.log\nbackend = auto\n\
                 maxretry = 20\nfindtime = 5m\nbantime = 1h\n",
                data.display()
            ),
        )
        .unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-waf"],
                    status_out("zaobot-waf", ""),
                )
                // `get` 如实返回别处的路径；它只能进 effective_logpath，
                // 不能改写本地文件里按 `cfg.data_dir` 写下的 logpath。
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-waf", "journalmatch"],
                    CmdOutput::ok("No journal match filter set\n"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-waf", "logpath"],
                    CmdOutput::ok("/srv/elsewhere/block.log\n"),
                ),
        );
        st.sys_root = root.clone();
        st.runner = runner;

        let built = root_for(&st);
        assert_eq!(built.root(), root.as_path());
        assert_eq!(built.data_dir(), data.as_path());
        assert_eq!(
            built.data_dir(),
            st.cfg.data_dir.as_path(),
            "路由根必须跟随实例的 data_dir，不能退回 Config::default()"
        );

        let (app, cookie) = login_app(&st, "F2b-Route-12345").await;
        let (status, body) = get_json(&app, "/api/fail2ban", &cookie).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let waf = &body["jails"]["waf"];
        assert_eq!(
            waf["logpath"],
            format!("{}/waf/block.log", data.display()),
            "本地 logpath 来自 cfg.data_dir"
        );
        assert_eq!(waf["effective_logpath"], "/srv/elsewhere/block.log");
    }

    #[tokio::test]
    async fn not_installed_says_so_with_the_install_command() {
        let root = temp_root("not-installed");
        let s = item(&cfg(&root, &Arc::new(MockRunner::new())))
            .await
            .unwrap();
        assert!(!s.installed);
        assert!(!s.running);
        assert!(s.jails.sshd.is_none());
        assert!(s.jails.waf.is_none());
        assert!(
            s.message.contains("apt install fail2ban"),
            "未安装时接口要给出安装命令：{}",
            s.message
        );
    }

    #[tokio::test]
    async fn fail2ban_route_requires_login() {
        let app = crate::build_router(state("f2b-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/fail2ban")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    /// 没有写端点：POST 必须是 405，而不是某个隐藏的写接口。
    #[tokio::test]
    async fn post_fail2ban_is_method_not_allowed() {
        let app = crate::build_router(state("f2b-405"));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/fail2ban")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
