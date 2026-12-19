use crate::error::{LlmError, Result};
use crate::registry::ProviderConfig;
use crate::types::{ChatRequest, ChatResponse, StreamEvent};
use async_trait::async_trait;
use std::time::Duration;
use tokio::sync::mpsc;

/// 能力探测结果。新建 provider 时跑一次，结果缓存进库。
///
/// 为什么必须探测：大量中转站宣称「OpenAI 兼容」，实际不支持
/// function calling 或会截断 tool_calls 流。用户配完发现 Agent 不能干活，
/// 却不知道该怪谁——探测把这件事在配置阶段就说清楚。
#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub reachable: bool,
    pub supports_tools: bool,
    pub supports_stream: bool,
    pub latency_ms: u64,
    pub model_echo: Option<String>,
    pub note: String,
}

#[async_trait]
pub trait LlmClient: Send + Sync {
    fn provider_name(&self) -> &str;
    fn model(&self) -> &str;

    /// 非流式。Agent 循环用这个，逻辑最简单。
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse>;

    /// 流式。边收边推到 channel，返回聚合后的完整响应。
    /// 面板把它转成 SSE 给前端，打字机效果靠这个。
    async fn chat_stream(
        &self,
        req: ChatRequest,
        tx: mpsc::Sender<StreamEvent>,
    ) -> Result<ChatResponse>;

    async fn probe(&self) -> Result<ProbeResult> {
        let started = std::time::Instant::now();
        let req = ChatRequest::new(vec![crate::types::Message::user("ping")])
            .with_temperature(0.0)
            .with_tools(vec![crate::types::ToolDef::new(
                "__probe__",
                "Call this to acknowledge. Pass msg=\"ok\".",
                serde_json::json!({
                    "type": "object",
                    "properties": { "msg": { "type": "string" } },
                    "required": ["msg"]
                }),
            )]);

        let result = self.chat(req).await;
        let latency_ms = started.elapsed().as_millis() as u64;

        match result {
            Ok(resp) => Ok(ProbeResult {
                reachable: true,
                // 模型可能选择不调用，所以「没报错 + 有正常内容」也算通过
                supports_tools: resp.wants_tools() || !resp.content.is_empty(),
                supports_stream: true,
                latency_ms,
                model_echo: resp
                    .raw
                    .as_ref()
                    .and_then(|v| v.get("model"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                note: if resp.wants_tools() {
                    "支持工具调用".into()
                } else {
                    "连通但本次未触发工具调用，建议再测一次或换模型".into()
                },
            }),
            Err(e) => Ok(ProbeResult {
                reachable: !matches!(e, LlmError::Transport(_)),
                supports_tools: false,
                supports_stream: false,
                latency_ms,
                model_echo: None,
                note: e.hint().unwrap_or("探测失败").to_string(),
            }),
        }
    }
}

pub(crate) fn build_http(cfg: &ProviderConfig) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(cfg.timeout_secs.max(5)))
        // 思考模型首字节可能很慢，连接阶段单独放宽
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("zaobot/", env!("CARGO_PKG_VERSION")));

    if let Some(proxy) = cfg.proxy.as_deref().filter(|s| !s.is_empty()) {
        let p = reqwest::Proxy::all(proxy)
            .map_err(|e| LlmError::Config(format!("代理地址无效 {proxy}: {e}")))?;
        builder = builder.proxy(p);
    }
    builder.build().map_err(LlmError::Transport)
}

/// 把用户填的 base_url 拼成完整端点。
///
/// 不做「自动补 /v1」的魔法——那会让填错的人永远不知道自己错了。
/// 只做幂等归一：去尾斜杠；若已写到 /chat/completions 则原样使用。
pub(crate) fn join_endpoint(base_url: &str, path: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    let suffixes = ["/chat/completions", "/messages", "/completions"];
    for s in suffixes {
        if let Some(head) = base.strip_suffix(s) {
            return format!("{head}{path}");
        }
    }
    format!("{base}{path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_plain_base() {
        assert_eq!(
            join_endpoint("https://api.deepseek.com/v1", "/chat/completions"),
            "https://api.deepseek.com/v1/chat/completions"
        );
    }

    #[test]
    fn trims_trailing_slash() {
        assert_eq!(
            join_endpoint("https://x.com/v1/", "/chat/completions"),
            "https://x.com/v1/chat/completions"
        );
    }

    #[test]
    fn is_idempotent_when_full_path_given() {
        assert_eq!(
            join_endpoint("https://x.com/v1/chat/completions", "/chat/completions"),
            "https://x.com/v1/chat/completions"
        );
    }
}
