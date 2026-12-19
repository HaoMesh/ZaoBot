use crate::ToolCtx;
use crate::error::{ToolError, ToolResult};
use crate::spec::{ServiceListArgs, ServiceState, ServiceStatusArgs};
use crate::tools::{first_line, truncate};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

const SHOW_TIMEOUT: Duration = Duration::from_secs(8);
const LIST_TIMEOUT: Duration = Duration::from_secs(12);

const SHOW_PROPS: &[&str] = &[
    "Id",
    "Description",
    "LoadState",
    "ActiveState",
    "SubState",
    "UnitFileState",
    "MainPID",
    "ExecMainStatus",
    "ActiveEnterTimestamp",
    "FragmentPath",
];

pub async fn status(ctx: &ToolCtx, args: ServiceStatusArgs) -> ToolResult<Value> {
    let unit = args.unit.as_str().to_string();
    let argv = vec![
        "show".to_string(),
        unit.clone(),
        "--no-pager".to_string(),
        format!("--property={}", SHOW_PROPS.join(",")),
    ];

    let out = ctx.runner.run("systemctl", &argv, SHOW_TIMEOUT).await?;
    if !out.success() {
        return Err(not_systemd_or_failed(&out.stderr));
    }

    let map = parse_kv(&out.stdout);
    let get = |k: &str| map.get(k).cloned().unwrap_or_default();
    let load_state = get("LoadState");

    Ok(json!({
        "unit": unit,
        "exists": load_state != "not-found" && !load_state.is_empty(),
        "load_state": load_state,
        "active_state": get("ActiveState"),
        "sub_state": get("SubState"),
        "unit_file_state": get("UnitFileState"),
        "main_pid": get("MainPID").parse::<u64>().ok(),
        "exec_main_status": get("ExecMainStatus").parse::<i64>().ok(),
        "active_since": empty_to_null(get("ActiveEnterTimestamp")),
        "description": get("Description"),
        "fragment_path": empty_to_null(get("FragmentPath")),
    }))
}

pub async fn list(ctx: &ToolCtx, args: ServiceListArgs) -> ToolResult<Value> {
    let mut argv = vec![
        "list-units".to_string(),
        "--type=service".to_string(),
        "--all".to_string(),
        "--no-pager".to_string(),
        "--plain".to_string(),
        "--no-legend".to_string(),
    ];
    match args.state {
        ServiceState::Running => argv.push("--state=running".into()),
        ServiceState::Failed => argv.push("--state=failed".into()),
        ServiceState::All => {}
    }

    let out = ctx.runner.run("systemctl", &argv, LIST_TIMEOUT).await?;

    // systemctl list-units 在没有匹配单元时返回 1，那不是错误
    if !out.success() && out.stdout.trim().is_empty() {
        if is_no_systemd(&out.stderr) {
            return Err(not_systemd_or_failed(&out.stderr));
        }
        return Ok(json!({ "returned": 0, "items": [], "note": truncate(out.stderr.trim(), 200) }));
    }

    let mut items: Vec<Value> = Vec::new();
    for line in out.stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 {
            continue;
        }
        items.push(json!({
            "unit": parts[0],
            "load": parts[1],
            "active": parts[2],
            "sub": parts[3],
            "description": truncate(&parts[4..].join(" "), 160),
        }));
    }

    let limit = args.limit.get();
    let returned = items.len().min(limit);
    items.truncate(limit);

    Ok(json!({ "returned": returned, "items": items }))
}

fn parse_kv(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

fn empty_to_null(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

fn is_no_systemd(stderr: &str) -> bool {
    stderr.contains("not been booted with systemd") || stderr.contains("Failed to connect to bus")
}

fn not_systemd_or_failed(stderr: &str) -> ToolError {
    if is_no_systemd(stderr) || stderr.contains("System has not been booted") {
        ToolError::Unavailable(
            "这台机器没有运行 systemd（容器里常见），systemctl 无法提供单元状态".into(),
        )
    } else {
        ToolError::Command {
            program: "systemctl".into(),
            reason: truncate(&first_line(stderr), 200),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CmdOutput, MockRunner};
    use crate::types::{Limit, UnitName};
    use std::sync::Arc;

    fn ctx_with(runner: MockRunner) -> ToolCtx {
        ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            Arc::new(runner),
        )
    }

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

    #[tokio::test]
    async fn parses_show_output() {
        let runner = MockRunner::new().stub_ok("systemctl", SHOW_OUT);
        let ctx = ctx_with(runner);
        let v = status(
            &ctx,
            ServiceStatusArgs {
                unit: UnitName::new("nginx").unwrap(),
            },
        )
        .await
        .unwrap();

        assert_eq!(v["active_state"], "active");
        assert_eq!(v["sub_state"], "running");
        assert_eq!(v["main_pid"], 4211);
        assert_eq!(v["unit_file_state"], "enabled");
        assert_eq!(v["exists"], true);
        assert_eq!(v["description"], "A high performance web server");
    }

    #[tokio::test]
    async fn passes_unit_as_single_argument() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", SHOW_OUT));
        let ctx = ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        );
        let _ = status(
            &ctx,
            ServiceStatusArgs {
                unit: UnitName::new("nginx.service").unwrap(),
            },
        )
        .await;

        let calls = runner.calls();
        assert_eq!(calls.len(), 1, "一次调用只该起一个进程");
        assert!(
            calls[0].starts_with("systemctl show nginx.service --no-pager --property="),
            "实际调用：{}",
            calls[0]
        );
        assert!(!calls[0].contains("sh -c"), "绝不允许经过 shell");
    }

    #[tokio::test]
    async fn missing_unit_is_not_an_error() {
        let runner = MockRunner::new().stub_ok("systemctl", "LoadState=not-found\n");
        let ctx = ctx_with(runner);
        let v = status(
            &ctx,
            ServiceStatusArgs {
                unit: UnitName::new("nope").unwrap(),
            },
        )
        .await
        .unwrap();
        assert_eq!(v["exists"], false);
        assert_eq!(v["load_state"], "not-found");
    }

    #[tokio::test]
    async fn non_systemd_host_is_unavailable() {
        let runner = MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "System has not been booted with systemd as init system (PID 1).",
            ),
        );
        let ctx = ctx_with(runner);
        let err = status(
            &ctx,
            ServiceStatusArgs {
                unit: UnitName::new("nginx").unwrap(),
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
    }

    #[tokio::test]
    async fn parses_list_units() {
        let out = "nginx.service    loaded active running A high performance web server
ssh.service      loaded active running OpenBSD Secure Shell server
bad.service      loaded failed failed  Something broke
";
        let runner = MockRunner::new().stub_ok("systemctl", out);
        let ctx = ctx_with(runner);
        let v = list(
            &ctx,
            ServiceListArgs {
                state: ServiceState::All,
                limit: Limit::new(10).unwrap(),
            },
        )
        .await
        .unwrap();

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[2]["active"], "failed");
        assert_eq!(items[0]["description"], "A high performance web server");
    }

    #[tokio::test]
    async fn list_limit_truncates() {
        let out = "a.service loaded active running A
b.service loaded active running B
c.service loaded active running C
";
        let runner = MockRunner::new().stub_ok("systemctl", out);
        let ctx = ctx_with(runner);
        let v = list(
            &ctx,
            ServiceListArgs {
                state: ServiceState::All,
                limit: Limit::new(2).unwrap(),
            },
        )
        .await
        .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 2);
    }
}
