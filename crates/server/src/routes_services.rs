//! 系统服务只读接口（M22-01）。
//!
//! ```text
//! GET /api/services?state=all|running|failed&limit=200 → { items, returned, note? }
//! GET /api/services/{unit}                            → { item, note? }
//! GET /api/services/{unit}/logs?lines=200             → { text, line_count, note? }
//! ```
//!
//! **没有写端点。** 启动 / 停止 / 重启 / 启停自启都不在这里：它们属于
//! M22-02，会复用剧本、确认门与再认证。这里只调用 `zaobot-tools` 里既有的
//! 只读工具（`service_list` / `service_status` / `log_read`），不直接拼
//! `systemctl` / `journalctl`。服务页只管理 `.service`：单位名在进入工具前
//! 先过 `zaobot_playbook::service_policy::ServiceUnit`（恰好一个 `.service`
//! 后缀，字符集/长度受限）；非法参数是 400，且不会启动任何子进程。
//! 列表/详情附带只读的 `protected` / `protected_reason`，名单来自
//! `service_policy` 单一来源。
//!
//! 容器 / 非 systemd 机器返回 200 + 空结果 + `note`，而不是 500：那台机器
//! 只是没有这个能力，不是面板坏了。前端据此显示说明，不伪造 0 个服务。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_playbook::service_policy::{ServiceUnit, classify};
use zaobot_tools::ToolError;

use crate::auth::AuthUser;
use crate::state::AppState;

/// 列表默认上限。`zaobot-tools` 的 `Limit` 上限就是 200。
const DEFAULT_LIMIT: u8 = 200;
/// journal 行数默认值与上限。工具本身允许 2000；服务页只放 200 行。
const DEFAULT_LOG_LINES: u16 = 200;
const MAX_LOG_LINES: u16 = 500;

/// 服务接口专用错误。形状与 `ApiError` 一致（`{error, hint?}`），但状态码
/// 按这里的映射表定：参数错 400、systemctl 执行失败 502、内部错 500。
/// 文案是给人看的；stderr 原文只进面板日志，不把宿主路径带进响应体。
#[derive(Debug)]
pub struct ServicesError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl ServicesError {
    fn new(status: StatusCode, message: impl Into<String>, hint: Option<&str>) -> Self {
        Self {
            status,
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message, None)
    }

    fn from_tool(err: ToolError) -> Self {
        match err {
            ToolError::BadArgs(msg) => Self::bad_request(format!("参数不合法：{msg}")),
            ToolError::Unavailable(msg) => {
                // 调用方应当先处理 Unavailable（200 + note）；走到这里说明
                // 漏了一处，仍不给 500，返回可读的 503。
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "系统服务查询暂时不可用",
                    Some(&msg),
                )
            }
            ToolError::Command { program, reason } => {
                tracing::warn!(program, reason, "只读服务工具执行失败");
                Self::new(
                    StatusCode::BAD_GATEWAY,
                    "查询服务失败",
                    Some("详情已记入面板日志"),
                )
            }
            ToolError::Internal(msg) | ToolError::PermissionDenied(msg) => {
                tracing::error!(error = msg, "服务接口内部错误");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "内部错误",
                    Some("详情已记入面板日志"),
                )
            }
            ToolError::Unknown(name) => {
                tracing::error!(tool = name, "服务接口调用了未注册的工具");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "内部错误",
                    Some("详情已记入面板日志"),
                )
            }
        }
    }
}

impl IntoResponse for ServicesError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

type ServicesResult<T> = std::result::Result<T, ServicesError>;

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub struct LogsQuery {
    #[serde(default)]
    lines: Option<String>,
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

/// `all` / `running` / `failed`；缺省 all。非法值是 400，不交给 systemctl。
fn parse_state(raw: Option<&str>) -> ServicesResult<&'static str> {
    match non_empty(raw) {
        None | Some("all") => Ok("all"),
        Some("running") => Ok("running"),
        Some("failed") => Ok("failed"),
        Some(other) => Err(ServicesError::bad_request(format!(
            "state 只能是 all / running / failed，收到 `{}`",
            truncate_for_message(other)
        ))),
    }
}

fn parse_limit(raw: Option<&str>) -> ServicesResult<u8> {
    let Some(raw) = non_empty(raw) else {
        return Ok(DEFAULT_LIMIT);
    };
    let value: u32 = raw
        .parse()
        .map_err(|_| ServicesError::bad_request("limit 必须是 1-200 的整数"))?;
    if !(1..=u32::from(DEFAULT_LIMIT)).contains(&value) {
        return Err(ServicesError::bad_request("limit 必须在 1-200 之间"));
    }
    Ok(value as u8)
}

fn parse_lines(raw: Option<&str>) -> ServicesResult<u16> {
    let Some(raw) = non_empty(raw) else {
        return Ok(DEFAULT_LOG_LINES);
    };
    let value: u32 = raw
        .parse()
        .map_err(|_| ServicesError::bad_request("lines 必须是 1-500 的整数"))?;
    if !(1..=u32::from(MAX_LOG_LINES)).contains(&value) {
        return Err(ServicesError::bad_request("lines 必须在 1-500 之间"));
    }
    Ok(value as u16)
}

fn parse_unit(raw: &str) -> ServicesResult<ServiceUnit> {
    // 服务页只管理 .service：恰好一个后缀，拒绝 .socket/.mount/.target/.timer
    // 与注入字符。`UnitName` 的宽松规则留给 Agent 工具，不在这里复用。
    ServiceUnit::new(raw).map_err(|e| ServicesError::bad_request(format!("单元名不合法：{e}")))
}

/// 只读保护标记。名单来自 `zaobot_playbook::service_policy`，前端只消费，
/// 不复制规则。非保护单元也会显式给 `protected: false`。
fn attach_protection(item: &mut Value) {
    let unit = item
        .get("unit")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let policy = classify(&unit);
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    obj.insert("protected".into(), json!(policy.protected));
    match policy.reason {
        Some(reason) => {
            obj.insert("protected_reason".into(), json!(reason));
        }
        None => {
            obj.remove("protected_reason");
        }
    }
}

fn truncate_for_message(text: &str) -> String {
    const MAX: usize = 40;
    let mut out: String = text.chars().take(MAX).collect();
    if text.chars().count() > MAX {
        out.push('…');
    }
    out
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<ListQuery>,
) -> ServicesResult<Json<Value>> {
    let state_name = parse_state(query.state.as_deref())?;
    let limit = parse_limit(query.limit.as_deref())?;

    let args = json!({ "state": state_name, "limit": limit }).to_string();
    match state.tools.call("service_list", &args).await {
        Ok(mut data) => {
            // `service_list` 对「不是非 systemd」的 list-units 失败会以
            // `Ok({items:[], note: <截断 stderr>})` 返回。这是未知执行失败，
            // 不是空列表：stderr 只进面板日志，响应给泛化 502。
            if let Some(note) = data
                .get("note")
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
            {
                tracing::warn!(note, "systemctl list-units 失败（工具以 Ok + note 返回）");
                return Err(ServicesError::new(
                    StatusCode::BAD_GATEWAY,
                    "查询服务列表失败",
                    Some("详情已记入面板日志"),
                ));
            }
            if let Some(items) = data.get_mut("items").and_then(Value::as_array_mut) {
                for item in items {
                    attach_protection(item);
                }
            }
            Ok(Json(data))
        }
        Err(ToolError::Unavailable(note)) => Ok(Json(json!({
            "items": [],
            "returned": 0,
            "note": note,
        }))),
        Err(err) => Err(ServicesError::from_tool(err)),
    }
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(raw_unit): Path<String>,
) -> ServicesResult<Json<Value>> {
    let unit = parse_unit(&raw_unit)?;
    let args = json!({ "unit": unit.as_str() }).to_string();
    match state.tools.call("service_status", &args).await {
        Ok(mut item) => {
            attach_protection(&mut item);
            Ok(Json(json!({ "item": item })))
        }
        Err(ToolError::Unavailable(note)) => Ok(Json(json!({
            "item": Value::Null,
            "note": note,
        }))),
        Err(err) => Err(ServicesError::from_tool(err)),
    }
}

pub async fn logs(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(raw_unit): Path<String>,
    Query(query): Query<LogsQuery>,
) -> ServicesResult<Json<Value>> {
    let unit = parse_unit(&raw_unit)?;
    let lines = parse_lines(query.lines.as_deref())?;

    let args = json!({
        "source": "journal",
        "unit": unit.as_str(),
        "lines": lines,
    })
    .to_string();
    match state.tools.call("log_read", &args).await {
        Ok(data) => Ok(Json(data)),
        Err(ToolError::Unavailable(note)) => Ok(Json(json!({
            "source": "journal",
            "unit": unit.as_str(),
            "line_count": 0,
            "text": "",
            "note": note,
        }))),
        Err(err) => Err(ServicesError::from_tool(err)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    const LIST_OUT: &str = "nginx.service    loaded active running A high performance web server
ssh.service      loaded active running OpenBSD Secure Shell server
bad.service      loaded failed failed  Something broke
";

    const SHOW_OUT: &str = "Id=nginx.service
Description=A high performance web server
LoadState=loaded
ActiveState=active
SubState=running
UnitFileState=enabled
MainPID=4211
ExecMainStatus=0
ActiveEnterTimestamp=Wed 2026-11-18 09:12:03 CST
FragmentPath=/lib/systemd/system/nginx.service
";

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str, runner: Arc<dyn CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn mock() -> Arc<MockRunner> {
        Arc::new(MockRunner::new())
    }

    // ---------- 列表 ----------

    #[tokio::test]
    async fn list_parses_units_and_passes_state_flag() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", LIST_OUT));
        let st = state("svc-list", runner.clone());

        let Json(v) = list(
            State(st),
            auth(),
            Query(ListQuery {
                state: Some("running".into()),
                limit: Some("200".into()),
            }),
        )
        .await
        .unwrap();

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["unit"], "nginx.service");
        assert_eq!(items[1]["description"], "OpenBSD Secure Shell server");
        assert_eq!(items[2]["active"], "failed");
        assert_eq!(items[0]["protected"], false, "nginx 不在保护名单");
        assert_eq!(items[1]["protected"], true, "ssh.service 必须标保护");
        assert!(
            items[1]["protected_reason"]
                .as_str()
                .unwrap_or("")
                .contains("SSH"),
            "{}",
            items[1]
        );
        assert_eq!(items[2]["protected"], false);

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            "systemctl list-units --type=service --all --no-pager --plain --no-legend --state=running"
        );
    }

    #[tokio::test]
    async fn list_defaults_to_all_and_caps_limit_locally() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", LIST_OUT));
        let st = state("svc-list-default", runner.clone());
        let Json(v) = list(
            State(st),
            auth(),
            Query(ListQuery {
                state: None,
                limit: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["returned"], 3);
        let call = &runner.calls()[0];
        assert!(!call.contains("--state="), "缺省 all 不加 --state：{call}");
        assert!(call.contains("--no-legend"), "{call}");
    }

    #[tokio::test]
    async fn list_rejects_bad_state_and_limit_without_spawning() {
        let runner = mock();
        let st = state("svc-list-bad", runner.clone());

        let err = list(
            State(st.clone()),
            auth(),
            Query(ListQuery {
                state: Some("exploded".into()),
                limit: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("state"), "{}", err.message);

        for bad in ["0", "201", "abc", "-1"] {
            let err = list(
                State(st.clone()),
                auth(),
                Query(ListQuery {
                    state: None,
                    limit: Some(bad.into()),
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "limit={bad}");
        }
        assert!(parse_limit(Some("")).is_ok(), "空 limit 应回落到默认值");
        assert!(parse_limit(None).is_ok(), "缺省 limit 应回落到默认值");

        assert!(runner.calls().is_empty(), "非法参数绝不能启动进程");
    }

    // ---------- 详情 ----------

    #[tokio::test]
    async fn detail_parses_status_and_passes_unit_unmodified() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", SHOW_OUT));
        let st = state("svc-detail", runner.clone());

        let Json(v) = detail(State(st), auth(), Path("nginx.service".into()))
            .await
            .unwrap();
        let item = &v["item"];
        assert_eq!(item["exists"], true);
        assert_eq!(item["active_state"], "active");
        assert_eq!(item["sub_state"], "running");
        assert_eq!(item["unit_file_state"], "enabled");
        assert_eq!(item["main_pid"], 4211);
        assert_eq!(item["fragment_path"], "/lib/systemd/system/nginx.service");
        assert_eq!(item["protected"], false);

        let call = &runner.calls()[0];
        assert!(
            call.starts_with("systemctl show nginx.service --no-pager --property="),
            "{call}"
        );
        assert!(!call.contains("sh -c"), "绝不允许经过 shell");
    }

    #[tokio::test]
    async fn detail_marks_protected_units_with_reason() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", SHOW_OUT));
        let st = state("svc-detail-protected", runner);

        let Json(v) = detail(State(st), auth(), Path("ssh.service".into()))
            .await
            .unwrap();
        assert_eq!(v["item"]["protected"], true);
        assert!(
            v["item"]["protected_reason"]
                .as_str()
                .unwrap_or("")
                .contains("SSH"),
            "{v}"
        );
    }

    #[tokio::test]
    async fn detail_rejects_non_service_and_bare_units() {
        let runner = mock();
        let st = state("svc-detail-suffix", runner.clone());
        for bad in [
            "nginx",
            "nginx.socket",
            "data.mount",
            "multi-user.target",
            "backup.timer",
            "session.scope",
        ] {
            let err = detail(State(st.clone()), auth(), Path(bad.into()))
                .await
                .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{bad}");
        }
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn detail_missing_unit_is_200_with_exists_false() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", "LoadState=not-found\n"));
        let st = state("svc-detail-missing", runner);
        let Json(v) = detail(State(st), auth(), Path("nope.service".into()))
            .await
            .unwrap();
        assert_eq!(v["item"]["exists"], false);
        assert_eq!(v["item"]["load_state"], "not-found");
    }

    #[tokio::test]
    async fn detail_rejects_injection_without_spawning() {
        let runner = mock();
        let st = state("svc-detail-bad", runner.clone());
        for bad in ["nginx; rm -rf /", "../etc/passwd", "-rf", "nginx service"] {
            let err = detail(State(st.clone()), auth(), Path(bad.into()))
                .await
                .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{bad}");
        }
        assert!(runner.calls().is_empty(), "非法单元名绝不能启动进程");
    }

    // ---------- 日志 ----------

    #[tokio::test]
    async fn logs_builds_journal_argv_and_returns_text() {
        let log_text = "2026-11-18T10:00:00+0800 host nginx[1]: started\n";
        let runner = Arc::new(MockRunner::new().stub_ok("journalctl", log_text));
        let st = state("svc-logs", runner.clone());

        let Json(v) = logs(
            State(st),
            auth(),
            Path("nginx.service".into()),
            Query(LogsQuery {
                lines: Some("200".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["text"], log_text.trim_end());
        assert_eq!(v["line_count"], 1);

        assert_eq!(
            runner.calls()[0],
            "journalctl --no-pager -o short-iso -n 200 -u nginx.service"
        );
    }

    #[tokio::test]
    async fn logs_rejects_bad_line_counts() {
        let runner = mock();
        let st = state("svc-logs-bad", runner.clone());
        for bad in ["0", "501", "100000", "abc", "-3"] {
            let err = logs(
                State(st.clone()),
                auth(),
                Path("nginx.service".into()),
                Query(LogsQuery {
                    lines: Some(bad.into()),
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "lines={bad}");
        }
        let err = logs(
            State(st.clone()),
            auth(),
            Path("bad;unit".into()),
            Query(LogsQuery { lines: None }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(runner.calls().is_empty(), "非法参数绝不能启动进程");
    }

    // ---------- 非 systemd ----------

    #[tokio::test]
    async fn non_systemd_list_is_200_with_empty_items_and_note() {
        let runner = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "System has not been booted with systemd as init system (PID 1). Can't operate.",
            ),
        ));
        let st = state("svc-list-nosd", runner.clone());

        let Json(v) = list(
            State(st),
            auth(),
            Query(ListQuery {
                state: Some("all".into()),
                limit: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
        assert_eq!(v["returned"], 0);
        let note = v["note"].as_str().expect("必须给出 note");
        assert!(note.contains("systemd"), "{note}");

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("systemctl list-units"), "{}", calls[0]);
    }

    /// `service_list` 对未知的 list-units 失败会以 `Ok(空列表 + note)` 返回。
    /// 路由必须把它当 502，而不是 200 空列表；note 里的 stderr 只进日志。
    #[tokio::test]
    async fn list_ok_with_note_is_502_and_hides_stderr() {
        let runner = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "Failed to get D-Bus connection: Operation not permitted at /secret/path",
            ),
        ));
        let st = state("svc-list-note", runner.clone());

        let err = list(
            State(st),
            auth(),
            Query(ListQuery {
                state: None,
                limit: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
        assert!(!err.message.contains("D-Bus"));
        assert!(!err.message.contains("/secret/path"));

        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("查询服务列表失败"), "{body}");
        assert!(!body.contains("D-Bus"), "响应体泄露了 stderr：{body}");
        assert!(!body.contains("/secret/path"), "响应体泄露了路径：{body}");

        let calls = runner.calls();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].starts_with("systemctl list-units"), "{}", calls[0]);
    }

    #[tokio::test]
    async fn non_systemd_logs_is_200_with_empty_text_and_note() {
        let runner = Arc::new(MockRunner::new().stub(
            "journalctl",
            CmdOutput::fail(1, "System has not been booted with systemd"),
        ));
        let st = state("svc-logs-nosd", runner);

        let Json(v) = logs(
            State(st),
            auth(),
            Path("nginx.service".into()),
            Query(LogsQuery { lines: None }),
        )
        .await
        .unwrap();
        assert_eq!(v["text"], "");
        assert_eq!(v["line_count"], 0);
        let note = v["note"].as_str().expect("必须给出 note");
        assert!(note.contains("journal"), "{note}");
    }

    #[tokio::test]
    async fn command_failure_is_502_without_stderr_text() {
        let runner = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(4, "Unit nginx.service could not be found. /secret/path"),
        ));
        let st = state("svc-detail-fail", runner);
        let err = detail(State(st), auth(), Path("nginx.service".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
        assert!(!err.message.contains("/secret/path"));
        assert!(
            err.hint.as_deref().unwrap_or_default().contains("日志"),
            "提示应指向面板日志"
        );
    }

    // ---------- 路由边界 ----------

    #[tokio::test]
    async fn services_routes_require_login() {
        let app = crate::build_router(state("svc-auth", mock()));
        for uri in [
            "/api/services",
            "/api/services/nginx.service",
            "/api/services/nginx.service/logs",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    #[tokio::test]
    async fn there_are_no_write_endpoints() {
        let app = crate::build_router(state("svc-405", mock()));

        let post_list = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/services")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_list.status(), StatusCode::METHOD_NOT_ALLOWED);

        for uri in [
            "/api/services/nginx.service/start",
            "/api/services/nginx.service/stop",
            "/api/services/nginx.service/restart",
            "/api/services/nginx.service/reload",
            "/api/services/nginx.service/enable",
            "/api/services/nginx.service/disable",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{uri} 不该存在");
        }

        let put_detail = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/services/nginx.service")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_detail.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
