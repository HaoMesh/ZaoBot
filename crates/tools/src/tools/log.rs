use crate::ToolCtx;
use crate::error::{ToolError, ToolResult};
use crate::spec::{LogReadArgs, LogSource};
use crate::tools::{first_line, truncate};
use serde_json::{Value, json};
use std::time::Duration;

const JOURNAL_TIMEOUT: Duration = Duration::from_secs(15);
const TAIL_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn run(ctx: &ToolCtx, args: LogReadArgs) -> ToolResult<Value> {
    // 跨字段校验必须在任何 IO 之前
    args.validate().map_err(ToolError::BadArgs)?;

    match args.source {
        LogSource::Journal => journal(ctx, &args).await,
        LogSource::File => file(ctx, &args).await,
    }
}

async fn journal(ctx: &ToolCtx, args: &LogReadArgs) -> ToolResult<Value> {
    let mut argv = vec![
        "--no-pager".to_string(),
        "-o".to_string(),
        "short-iso".to_string(),
        "-n".to_string(),
        args.lines.get().to_string(),
    ];
    if let Some(u) = &args.unit {
        argv.push("-u".to_string());
        argv.push(u.as_str().to_string());
    }
    if let Some(s) = &args.since {
        argv.push("--since".to_string());
        argv.push(s.clone());
    }

    let out = ctx.runner.run("journalctl", &argv, JOURNAL_TIMEOUT).await?;
    if !out.success() {
        let se = &out.stderr;
        if se.contains("not been booted with systemd") || se.contains("Failed to connect to bus") {
            return Err(ToolError::Unavailable(
                "这台机器没有 journal（非 systemd 环境），改用 source=file 读 /var/log 下的文件"
                    .into(),
            ));
        }
        return Err(ToolError::Command {
            program: "journalctl".into(),
            reason: truncate(&first_line(se), 200),
        });
    }

    let text = tail_of(&out.stdout, args.lines.get());
    Ok(json!({
        "source": "journal",
        "unit": args.unit.as_ref().map(|u| u.as_str()),
        "since": args.since.as_deref(),
        "line_count": text.lines().count(),
        "text": text,
    }))
}

async fn file(ctx: &ToolCtx, args: &LogReadArgs) -> ToolResult<Value> {
    let path = args.path.as_ref().expect("validate 已保证非空");
    // 物理路径校验：软链可能把 /var/log/x 指到 /etc/shadow
    let real = path.resolve().map_err(ToolError::BadArgs)?;

    let argv = vec![
        "-n".to_string(),
        args.lines.get().to_string(),
        "--".to_string(),
        real.to_string_lossy().to_string(),
    ];
    let out = ctx.runner.run("tail", &argv, TAIL_TIMEOUT).await?;
    if !out.success() {
        return Err(ToolError::Command {
            program: "tail".into(),
            reason: truncate(&first_line(&out.stderr), 200),
        });
    }

    let text = tail_of(&out.stdout, args.lines.get());
    Ok(json!({
        "source": "file",
        "path": real.to_string_lossy(),
        "line_count": text.lines().count(),
        "text": text,
    }))
}

/// 兜底再切一次：`tail`/`journalctl` 理论上已按 -n 输出，
/// 但中转层（比如某个包装脚本）可能多吐，这里保证行数上限是真的。
fn tail_of(stdout: &str, lines: usize) -> String {
    let all: Vec<&str> = stdout.lines().collect();
    if all.len() <= lines {
        return stdout.trim_end().to_string();
    }
    all[all.len() - lines..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CmdOutput, MockRunner};
    use crate::types::{Lines, LogPath, UnitName};
    use std::sync::Arc;

    fn ctx(runner: MockRunner) -> ToolCtx {
        ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            Arc::new(runner),
        )
    }

    fn journal_args(unit: Option<&str>, lines: u16, since: Option<&str>) -> LogReadArgs {
        LogReadArgs {
            source: LogSource::Journal,
            unit: unit.map(|u| UnitName::new(u).unwrap()),
            path: None,
            lines: Lines::new(lines).unwrap(),
            since: since.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn journal_builds_expected_argv() {
        let runner = Arc::new(MockRunner::new().stub_ok(
            "journalctl",
            "2026-11-18T10:00:00+0800 host nginx[1]: started\n",
        ));
        let ctx = ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        );

        let v = run(&ctx, journal_args(Some("nginx"), 50, Some("30m")))
            .await
            .unwrap();
        assert_eq!(v["source"], "journal");
        assert_eq!(v["line_count"], 1);

        let call = &runner.calls()[0];
        assert!(call.contains("-u nginx"), "{call}");
        assert!(call.contains("--since 30m"), "{call}");
        assert!(call.contains("-n 50"), "{call}");
        assert!(!call.contains("sh -c"), "绝不允许经过 shell");
    }

    #[tokio::test]
    async fn journal_line_cap_is_enforced_locally() {
        let body = (0..500)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let ctx = ctx(MockRunner::new().stub_ok("journalctl", &body));
        let v = run(&ctx, journal_args(None, 10, None)).await.unwrap();
        assert_eq!(v["line_count"], 10);
        assert!(v["text"].as_str().unwrap().ends_with("line 499"));
    }

    #[tokio::test]
    async fn non_systemd_journal_is_unavailable() {
        let ctx1 = ctx(MockRunner::new().stub(
            "journalctl",
            CmdOutput::fail(1, "No journal files were found."),
        ));
        let err = run(&ctx1, journal_args(None, 10, None)).await.unwrap_err();
        assert_eq!(err.kind(), "command_failed");

        let ctx2 = ctx(MockRunner::new().stub(
            "journalctl",
            CmdOutput::fail(1, "System has not been booted with systemd"),
        ));
        let err2 = run(&ctx2, journal_args(None, 10, None)).await.unwrap_err();
        assert_eq!(err2.kind(), "unavailable");
    }

    #[tokio::test]
    async fn file_source_requires_path() {
        let ctx = ctx(MockRunner::new());
        let args = LogReadArgs {
            source: LogSource::File,
            unit: None,
            path: None,
            lines: Lines::default(),
            since: None,
        };
        let err = run(&ctx, args).await.unwrap_err();
        assert_eq!(err.kind(), "bad_args");
    }

    #[tokio::test]
    async fn journal_rejects_path() {
        let ctx = ctx(MockRunner::new());
        let args = LogReadArgs {
            source: LogSource::Journal,
            unit: None,
            path: Some(LogPath::new("/var/log/syslog").unwrap()),
            lines: Lines::default(),
            since: None,
        };
        assert_eq!(run(&ctx, args).await.unwrap_err().kind(), "bad_args");
    }

    #[tokio::test]
    async fn file_source_reads_only_confirmed_path() {
        // 用一个真实存在的白名单文件：测试机上不一定有 /var/log/syslog，
        // 所以这个测试在文件不存在时应表现为 bad_args 而不是 panic。
        let runner = Arc::new(MockRunner::new().stub_ok("tail", "a\nb\nc\n"));
        let ctx = ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        );
        let args = LogReadArgs {
            source: LogSource::File,
            unit: None,
            path: Some(LogPath::new("/var/log/nonexistent-zaobot-test.log").unwrap()),
            lines: Lines::new(5).unwrap(),
            since: None,
        };
        let err = run(&ctx, args).await.unwrap_err();
        assert_eq!(err.kind(), "bad_args", "路径不存在时不该起进程");
        assert!(runner.calls().is_empty());
    }
}
