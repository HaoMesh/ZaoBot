//! 模型接入层。
//!
//! 目标：让用户随便填一个 `base_url + api_key + model` 就能用，
//! 不管是官方 API、中转聚合站、自建 vLLM 还是内网网关。
//!
//! 只实现两种协议就够了：
//! - `openai`：/chat/completions，覆盖 95% 的实现
//! - `anthropic`：/messages，Claude 及兼容层
//!
//! 上层（Agent 循环）只看见 `LlmClient` trait，不关心底下是谁。

pub mod anthropic;
pub mod client;
pub mod error;
pub mod openai;
pub mod registry;
pub mod sse;
pub mod types;

pub use client::{LlmClient, ProbeResult};
pub use error::{LlmError, Result};
pub use registry::{Preset, Protocol, ProviderConfig};
pub use types::{
    ChatRequest, ChatResponse, Message, Role, StreamEvent, ToolCall, ToolCallAccumulator, ToolDef,
    Usage,
};

/// 按配置造一个客户端。参数非法时在这里就拒绝，不等到发请求。
pub fn build(cfg: &ProviderConfig) -> Result<Box<dyn LlmClient>> {
    cfg.validate().map_err(LlmError::Config)?;
    match cfg.protocol {
        Protocol::OpenAi => Ok(Box::new(openai::OpenAiClient::new(cfg.clone())?)),
        Protocol::Anthropic => Ok(Box::new(anthropic::AnthropicClient::new(cfg.clone())?)),
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;

    #[test]
    fn rejects_bad_config() {
        let mut cfg = ProviderConfig {
            id: "x".into(),
            name: "x".into(),
            protocol: Protocol::OpenAi,
            base_url: "api.deepseek.com".into(),
            api_key: "k".into(),
            model: "m".into(),
            temperature: 0.2,
            max_tokens: None,
            timeout_secs: 60,
            extra_body: Default::default(),
            extra_headers: vec![],
            proxy: None,
            supports_tools: None,
        };
        assert!(build(&cfg).is_err(), "缺 scheme 应当被拒绝");

        cfg.base_url = "https://api.deepseek.com/v1".into();
        cfg.api_key = String::new();
        assert!(build(&cfg).is_err(), "缺 key 应当被拒绝");

        cfg.api_key = "sk-x".into();
        assert!(build(&cfg).is_ok());
    }

    #[test]
    fn presets_are_all_constructible() {
        for p in ProviderConfig::presets() {
            let cfg = ProviderConfig {
                id: p.label.into(),
                name: p.label.into(),
                protocol: p.protocol,
                base_url: p.base_url.into(),
                api_key: "sk-placeholder".into(),
                model: if p.model.is_empty() {
                    "x".into()
                } else {
                    p.model.into()
                },
                temperature: 0.2,
                max_tokens: None,
                timeout_secs: 60,
                extra_body: Default::default(),
                extra_headers: vec![],
                proxy: None,
                supports_tools: None,
            };
            assert!(build(&cfg).is_ok(), "预置项 {} 构造失败", p.label);
        }
    }
}
