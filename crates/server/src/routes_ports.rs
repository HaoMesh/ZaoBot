//! 宿主端口只读检查（B-07）。
//!
//! ```text
//! GET /api/ports/check?port=N
//!   → { port, in_use, listeners: [{ address, process? }] }
//! ```
//!
//! 安装对话框与实例操作要回答「这个宿主端口有没有人在监听」。之前只能从
//! `/api/apps` 的默认端口冲突提示里间接看到，且只覆盖 catalog 已知端口。
//! 这里直接读宿主：`ss -ltnp`（无权限时进程名为空）→ 解析出 `LISTEN` 行，
//! 失败再退回 `ss -ltn`。**只读**：没有终止进程、没有改防火墙、没有写文件。
//!
//! `ss` 本身不可用（容器/精简系统）时返回 `in_use: null` + `note`，而不是
//! 500：面板其余功能照常，调用方需要知道「这一项没查成」而不是「端口冲突」。
//! 这与 `/api/apps` 的 `host_port_scan=false` 是同一条纪律。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use zaobot_tools::CmdSpec;

/// 与 `shutdown` / 其它短接口一致的上限；`ss` 正常在几十毫秒内返回。
const SS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Deserialize)]
pub struct CheckQuery {
    pub port: Option<String>,
}

/// 端口必须是 1..=65535 的十进制整数。缺参、非数字、越界都是 400。
fn parse_port(raw: Option<&str>) -> Result<u16, String> {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err("缺少参数 `port`（1..65535）".into());
    };
    let n: u32 = raw
        .parse()
        .map_err(|_| format!("参数 `port` 需要 1..65535 的整数，收到 `{raw}`"))?;
    if !(1..=65535).contains(&n) {
        return Err(format!("参数 `port` 越界（1..65535）：{n}"));
    }
    Ok(n as u16)
}

/// 从 `ss` 的一行里取进程名。`users:(("redis-server",pid=1,fd=6),...)`
/// 可能有多项（SO_REUSEPORT），去重后按出现顺序用逗号连接。
fn process_names(rest: &str) -> Vec<String> {
    let Some((_, mut cursor)) = rest.split_once("users:") else {
        return Vec::new();
    };
    let mut names: Vec<String> = Vec::new();
    // 每一项形如 `("name",pid=1,fd=6)`；第一项前面还有一层 `((`，
    // 后续项只以 `("` 开头，所以不能只找一次 `users:((` 标记。
    while let Some(pos) = cursor.find("(\"") {
        cursor = &cursor[pos + 2..];
        let Some(end) = cursor.find('"') else {
            break;
        };
        let name = &cursor[..end];
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
        cursor = &cursor[end + 1..];
    }
    names
}

/// 解析 `ss -ltn(p)` 输出，只保留目标端口的监听者。
///
/// 地址原样保留（IPv6 去掉方括号：`[::]:80` → `::`），端口不写进 listener：
/// 响应顶层已经有 `port`，重复一遍只会让两边不一致。
fn parse_listeners(text: &str, port: u16) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // State Recv-Q Send-Q Local Peer [users:...]
        if fields.len() < 4 || fields[0] != "LISTEN" {
            continue;
        }
        let Some((addr, raw_port)) = fields[3].rsplit_once(':') else {
            continue;
        };
        if raw_port.parse::<u16>() != Ok(port) {
            continue;
        }
        let address = addr
            .strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or(addr);
        let rest = fields.get(5..).map(|f| f.join(" ")).unwrap_or_default();
        let names = process_names(&rest);
        out.push(if names.is_empty() {
            json!({ "address": address })
        } else {
            json!({ "address": address, "process": names.join(",") })
        });
    }
    out
}

async fn scan(state: &AppState, port: u16) -> Result<Vec<Value>, String> {
    // 先带进程名问一次。`-p` 不要求 root：没有权限时只是 process 列为空，
    // 不影响 LISTEN 行本身。老 ss / 受限环境可能整体失败，再退回 `-ltn`。
    let with_process = CmdSpec::new("ss").args(["-ltnp"]).timeout(SS_TIMEOUT);
    if let Ok(out) = state.runner.exec(with_process).await
        && out.success()
    {
        return Ok(parse_listeners(&out.stdout, port));
    }

    let plain = CmdSpec::new("ss").args(["-ltn"]).timeout(SS_TIMEOUT);
    match state.runner.exec(plain).await {
        Ok(out) if out.success() => Ok(parse_listeners(&out.stdout, port)),
        Ok(out) => {
            let reason = out.stderr.lines().next().unwrap_or("").trim();
            Err(if reason.is_empty() {
                format!("ss -ltn 退出码 {}", out.code)
            } else {
                reason.to_string()
            })
        }
        Err(e) => Err(e.to_string()),
    }
}

pub async fn check(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<CheckQuery>,
) -> ApiResult<Json<Value>> {
    let port = parse_port(q.port.as_deref()).map_err(ApiError::BadRequest)?;
    match scan(&state, port).await {
        Ok(listeners) => Ok(Json(json!({
            "port": port,
            "in_use": !listeners.is_empty(),
            "listeners": listeners,
        }))),
        Err(reason) => Ok(Json(json!({
            "port": port,
            "in_use": Value::Null,
            "listeners": [],
            "note": format!("ss 不可用，未能检查宿主端口占用：{reason}"),
        }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str, runner: Arc<dyn zaobot_tools::CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn mock(name: &str, runner: Arc<MockRunner>) -> AppState {
        state(name, runner)
    }

    async fn check_port(st: AppState, raw: Option<&str>) -> ApiResult<Json<Value>> {
        check(
            State(st),
            auth(),
            Query(CheckQuery {
                port: raw.map(str::to_string),
            }),
        )
        .await
    }

    const SS_USERS: &str = "LISTEN 0      4096   127.0.0.1:6379  0.0.0.0:*  users:((\"redis-server\",pid=123,fd=6))\n\
                            LISTEN 0      4096      [::]:6379     [::]:*     users:((\"redis-server\",pid=123,fd=6))\n\
                            LISTEN 0      4096        *:22        *:*        users:((\"sshd\",pid=1,fd=3))\n";

    #[tokio::test]
    async fn occupied_port_returns_listeners_with_processes() {
        let runner =
            Arc::new(MockRunner::new().stub_args("ss", &["-ltnp"], CmdOutput::ok(SS_USERS)));
        let Json(v) = check_port(mock("ports-used", runner), Some("6379"))
            .await
            .unwrap();
        assert_eq!(v["port"], 6379);
        assert_eq!(v["in_use"], true);
        let listeners = v["listeners"].as_array().unwrap();
        assert_eq!(listeners.len(), 2, "{v}");
        assert_eq!(listeners[0]["address"], "127.0.0.1");
        assert_eq!(listeners[0]["process"], "redis-server");
        assert_eq!(listeners[1]["address"], "::", "IPv6 方括号要去掉");
        assert_eq!(listeners[1]["process"], "redis-server");
        assert!(v.get("note").is_none());
    }

    #[tokio::test]
    async fn free_port_has_no_listeners() {
        let runner =
            Arc::new(MockRunner::new().stub_args("ss", &["-ltnp"], CmdOutput::ok(SS_USERS)));
        let Json(v) = check_port(mock("ports-free", runner), Some("21000"))
            .await
            .unwrap();
        assert_eq!(v["in_use"], false);
        assert_eq!(v["listeners"], json!([]));
    }

    #[tokio::test]
    async fn no_permission_falls_back_to_ss_ltn_without_process() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "ss",
                    &["-ltnp"],
                    CmdOutput::fail(1, "Operation not permitted\n"),
                )
                .stub_args(
                    "ss",
                    &["-ltn"],
                    CmdOutput::ok("LISTEN 0 4096 0.0.0.0:22 0.0.0.0:*\n"),
                ),
        );
        let Json(v) = check_port(mock("ports-fallback", runner), Some("22"))
            .await
            .unwrap();
        assert_eq!(v["in_use"], true);
        assert_eq!(v["listeners"], json!([{ "address": "0.0.0.0" }]));
    }

    #[tokio::test]
    async fn ss_unavailable_degrades_to_null_with_note() {
        // 两个调用都没有桩：MockRunner 返回 Unavailable。
        let st = state("ports-no-ss", Arc::new(MockRunner::new()));
        let Json(v) = check_port(st, Some("80")).await.unwrap();
        assert_eq!(v["port"], 80);
        assert_eq!(v["in_use"], Value::Null);
        assert_eq!(v["listeners"], json!([]));
        let note = v["note"].as_str().unwrap_or("");
        assert!(note.contains("ss"), "{note}");
        assert!(note.contains("未能检查"), "{note}");
    }

    #[tokio::test]
    async fn out_of_range_and_non_numeric_ports_are_400() {
        for raw in [
            None,
            Some(""),
            Some("abc"),
            Some("0"),
            Some("65536"),
            Some("-1"),
        ] {
            let err = check_port(state("ports-bad", Arc::new(MockRunner::new())), raw)
                .await
                .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "{raw:?} 应该是 400：{err:?}"
            );
        }
    }

    #[test]
    fn port_boundaries_are_accepted() {
        assert_eq!(parse_port(Some("1")).unwrap(), 1);
        assert_eq!(parse_port(Some(" 65535 ")).unwrap(), 65535);
        assert!(parse_port(Some("65536")).is_err());
        assert!(parse_port(Some("1.5")).is_err());
    }

    #[test]
    fn listener_parser_matches_only_the_requested_port() {
        let text = "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n\
                    LISTEN 0 4096 127.0.0.1:20077 0.0.0.0:* users:((\"a\",pid=1,fd=3),(\"b\",pid=2,fd=4))\n\
                    LISTEN 0 4096 [::1]:20077 [::]:* users:((\"a\",pid=1,fd=3))\n\
                    LISTEN 0 4096 *:22 *:*\n";
        let listeners = parse_listeners(text, 20077);
        assert_eq!(listeners.len(), 2, "{listeners:?}");
        assert_eq!(listeners[0]["process"], "a,b", "多个进程要去重并按序连接");
        assert_eq!(listeners[1]["address"], "::1");
        assert_eq!(listeners[0].get("port"), None, "端口只在顶层出现");
    }

    #[tokio::test]
    async fn ports_route_requires_login() {
        let app = crate::build_router(mock("ports-auth", Arc::new(MockRunner::new())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/ports/check?port=80")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}
