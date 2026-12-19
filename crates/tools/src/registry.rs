//! 工具注册表：名字 → 参数类型 → 实现。
//!
//! 分发的第一步永远是「反序列化到具体类型」。这一步失败就意味着参数不合法，
//! 后面没有任何补救逻辑——补不了，也不该补。

use crate::error::{ToolError, ToolResult};
use crate::spec::{self, ToolSpec};
use crate::{ToolCtx, tools};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;

pub struct ToolRegistry {
    ctx: Arc<ToolCtx>,
}

impl ToolRegistry {
    pub fn new(ctx: ToolCtx) -> Self {
        Self { ctx: Arc::new(ctx) }
    }

    pub fn ctx(&self) -> &ToolCtx {
        &self.ctx
    }

    /// 暴露给模型的工具定义。
    pub fn specs(&self) -> Vec<ToolSpec> {
        spec::all()
    }

    pub fn tool_names(&self) -> Vec<std::borrow::Cow<'static, str>> {
        spec::all().into_iter().map(|s| s.name).collect()
    }

    /// 执行一次调用。错误是正常返回值，不是异常路径。
    pub async fn call(&self, name: &str, raw_args: &str) -> ToolResult<Value> {
        match name {
            "system_overview" => tools::system::run(&self.ctx, parse_args(raw_args)?).await,
            "process_list" => tools::proc::run(&self.ctx, parse_args(raw_args)?).await,
            "service_status" => tools::service::status(&self.ctx, parse_args(raw_args)?).await,
            "service_list" => tools::service::list(&self.ctx, parse_args(raw_args)?).await,
            "docker_ps" => tools::docker::run(&self.ctx, parse_args(raw_args)?).await,
            "log_read" => tools::log::run(&self.ctx, parse_args(raw_args)?).await,
            "disk_usage" => tools::disk::run(&self.ctx, parse_args(raw_args)?).await,
            other => Err(ToolError::Unknown(other.to_string())),
        }
    }

    /// 回填给模型的内容。永远返回合法 JSON——模型拿到它才能自我修正。
    pub async fn call_json(&self, name: &str, raw_args: &str) -> String {
        match self.call(name, raw_args).await {
            Ok(data) => json!({ "ok": true, "tool": name, "data": data }).to_string(),
            Err(e) => json!({
                "ok": false,
                "tool": name,
                "error": e.to_string(),
                "kind": e.kind(),
                "hint": e.hint(),
            })
            .to_string(),
        }
    }
}

#[async_trait::async_trait]
impl crate::ToolProvider for ToolRegistry {
    fn specs(&self) -> Vec<ToolSpec> {
        ToolRegistry::specs(self)
    }

    async fn call_json(&self, name: &str, raw_args: &str) -> String {
        ToolRegistry::call_json(self, name, raw_args).await
    }
}

/// 把模型给的参数文本解析成强类型。空串按 `{}` 处理，代码块围栏会被剥掉。
pub fn parse_args<T: DeserializeOwned>(raw: &str) -> ToolResult<T> {
    let text = strip_fence(raw.trim());
    let text = if text.is_empty() { "{}" } else { text };

    serde_json::from_str(text).map_err(|e| {
        ToolError::BadArgs(format!("{}｜收到的参数：{}", e, tools::truncate(text, 300)))
    })
}

/// 模型偶尔会把 JSON 包在 ```json 代码块里。这不是我们该教育它的事，
/// 顺手剥掉，比让整轮对话失败更划算。
fn strip_fence(s: &str) -> &str {
    let s = s.trim();
    if !s.starts_with("```") {
        return s;
    }
    let body = match s.find('\n') {
        Some(i) => &s[i + 1..],
        None => return s,
    };
    match body.rfind("```") {
        Some(i) => body[..i].trim(),
        None => body.trim(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::{CmdOutput, MockRunner};

    fn registry(runner: MockRunner) -> ToolRegistry {
        ToolRegistry::new(ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            Arc::new(runner),
        ))
    }

    #[tokio::test]
    async fn unknown_tool_never_reaches_execution() {
        let reg = registry(MockRunner::new());
        let err = reg.call("rm_rf", "{}").await.unwrap_err();
        assert_eq!(err.kind(), "unknown_tool");
    }

    #[tokio::test]
    async fn extra_field_is_rejected_by_serde() {
        let reg = registry(MockRunner::new());
        let err = reg
            .call("service_status", r#"{"unit":"nginx","force":true}"#)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "bad_args");
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[tokio::test]
    async fn injection_in_unit_name_is_rejected_before_exec() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", "ActiveState=active\n"));
        let reg = ToolRegistry::new(ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        ));

        let err = reg
            .call("service_status", r#"{"unit":"nginx; rm -rf /"}"#)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "bad_args");
        assert!(runner.calls().is_empty(), "非法参数绝不能触发进程启动");
    }

    #[tokio::test]
    async fn empty_args_means_empty_object() {
        let reg = registry(MockRunner::new());
        assert!(reg.call("system_overview", "").await.is_ok());
        assert!(reg.call("system_overview", "  ").await.is_ok());
    }

    #[tokio::test]
    async fn fenced_json_is_tolerated() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", "ActiveState=active\n"));
        let reg = ToolRegistry::new(ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        ));
        let fenced = "```json\n{\"unit\":\"nginx\"}\n```";
        let v = reg.call("service_status", fenced).await.unwrap();
        assert_eq!(v["active_state"], "active");
    }

    #[tokio::test]
    async fn call_json_wraps_errors_for_the_model() {
        let reg = registry(MockRunner::new());
        let out = reg.call_json("nope", "{}").await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["kind"], "unknown_tool");

        let ok = reg.call_json("system_overview", "").await;
        let v2: Value = serde_json::from_str(&ok).unwrap();
        assert_eq!(v2["ok"], true);
        assert!(v2["data"]["hostname"].is_string());
    }

    #[tokio::test]
    async fn command_failure_becomes_structured_error() {
        let reg = registry(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(4, "Unit nginx.service could not be found."),
        ));
        let out = reg.call_json("service_status", r#"{"unit":"nginx"}"#).await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["kind"], "command_failed");
        assert!(v["error"].as_str().unwrap().contains("could not be found"));
    }

    #[test]
    fn every_registered_name_has_an_implementation() {
        let reg = registry(MockRunner::new());
        let specs = reg.specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();

        // 只读档必须恰好是这 7 个；多一个都要重新审一遍权限
        assert_eq!(
            names,
            vec![
                "system_overview",
                "process_list",
                "service_status",
                "service_list",
                "docker_ps",
                "log_read",
                "disk_usage",
            ]
        );
    }
}
