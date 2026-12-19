use crate::ToolCtx;
use crate::error::{ToolError, ToolResult};
use crate::spec::DockerPsArgs;
use crate::tools::{first_line, truncate};
use serde_json::{Value, json};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(12);

pub async fn run(ctx: &ToolCtx, args: DockerPsArgs) -> ToolResult<Value> {
    let mut argv = vec![
        "ps".to_string(),
        "--no-trunc".to_string(),
        "--format".to_string(),
        "{{json .}}".to_string(),
    ];
    if args.all {
        argv.push("-a".to_string());
    }

    let out = ctx.runner.run("docker", &argv, TIMEOUT).await?;
    if !out.success() {
        return Err(classify(&out.stderr));
    }

    let mut items = Vec::new();
    for line in out.stdout.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).map_err(|e| {
            ToolError::Internal(format!(
                "docker ps 输出不是合法 JSON：{e}；原始行：{}",
                truncate(line, 200)
            ))
        })?;
        let pick = |k: &str| {
            v.get(k)
                .and_then(|x| x.as_str())
                .unwrap_or_default()
                .to_string()
        };

        let full_id = pick("ID");
        let short_id: String = full_id.chars().take(12).collect();
        items.push(json!({
            "id": short_id,
            "name": pick("Names"),
            "image": pick("Image"),
            "state": pick("State"),
            "status": pick("Status"),
            "ports": pick("Ports"),
            "running_for": pick("RunningFor"),
            "command": truncate(&pick("Command"), 160),
        }));
    }

    let limit = args.limit.get();
    let total = items.len();
    items.truncate(limit);

    Ok(json!({
        "total": total,
        "returned": items.len(),
        "include_stopped": args.all,
        "items": items,
    }))
}

fn classify(stderr: &str) -> ToolError {
    let s = stderr.to_ascii_lowercase();
    if s.contains("permission denied") {
        ToolError::Unavailable(
            "当前用户无权访问 docker daemon（需要 root 或在 docker 组里）".into(),
        )
    } else if s.contains("cannot connect to the docker daemon")
        || s.contains("is the docker daemon running")
    {
        ToolError::Unavailable("docker daemon 没有运行".into())
    } else {
        ToolError::Command {
            program: "docker".into(),
            reason: truncate(&first_line(stderr), 200),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CmdOutput, MockRunner};
    use crate::types::Limit;
    use std::sync::Arc;

    fn args(all: bool, limit: u8) -> DockerPsArgs {
        DockerPsArgs {
            all,
            limit: Limit::new(limit).unwrap(),
        }
    }

    fn ctx(runner: MockRunner) -> ToolCtx {
        ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            Arc::new(runner),
        )
    }

    const PS_OUT: &str = r#"{"Command":"\"nginx -g 'daemon of\u2026\"","CreatedAt":"2026-11-01 03:12:44 +0800 CST","ID":"9f2c1b7a4e5d6c8b0a1f2e3d4c5b6a79887766554433221100ffeeddccbbaa","Image":"nginx:1.27","Names":"web","Ports":"0.0.0.0:80->80/tcp","RunningFor":"2 weeks ago","State":"running","Status":"Up 2 weeks"}
{"Command":"\"/entrypoint.sh\"","CreatedAt":"2026-11-10 08:00:00 +0800 CST","ID":"1122334455667788990011223344556677889900112233445566778899001122","Image":"redis:7","Names":"cache","Ports":"6379/tcp","RunningFor":"3 days ago","State":"exited","Status":"Exited (0) 3 days ago"}
"#;

    #[tokio::test]
    async fn parses_json_lines_and_shortens_id() {
        let v = run(
            &ctx(MockRunner::new().stub_ok("docker", PS_OUT)),
            args(false, 20),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["id"], "9f2c1b7a4e5d");
        assert_eq!(items[0]["name"], "web");
        assert_eq!(items[0]["state"], "running");
        assert_eq!(items[1]["state"], "exited");
        assert_eq!(v["total"], 2);
    }

    #[tokio::test]
    async fn all_flag_appends_dash_a() {
        let runner = Arc::new(MockRunner::new().stub_ok("docker", ""));
        let ctx = ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        );
        let _ = run(&ctx, args(true, 5)).await.unwrap();
        assert!(
            runner.calls()[0].ends_with("-a"),
            "实际：{}",
            runner.calls()[0]
        );
    }

    #[tokio::test]
    async fn permission_denied_is_unavailable_with_real_reason() {
        let runner = MockRunner::new().stub(
            "docker",
            CmdOutput::fail(
                1,
                "permission denied while trying to connect to the Docker daemon socket",
            ),
        );
        let err = run(&ctx(runner), args(false, 5)).await.unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert!(err.to_string().contains("docker 组"));
    }

    #[tokio::test]
    async fn missing_binary_is_unavailable() {
        // MockRunner 没打桩即模拟「命令不存在」
        let err = run(&ctx(MockRunner::new()), args(false, 5))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
    }

    #[tokio::test]
    async fn limit_truncates() {
        let v = run(
            &ctx(MockRunner::new().stub_ok("docker", PS_OUT)),
            args(false, 1),
        )
        .await
        .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["total"], 2, "总数要如实反映，不受 limit 影响");
    }
}
