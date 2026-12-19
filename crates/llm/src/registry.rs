//! Provider 配置。对应数据库 `provider` 表，也是 UI 上「添加模型」表单的模型。
//!
//! 设计取向：字段尽量少，但保留三个逃生口——
//! `extra_body`、`extra_headers`、`proxy`。国内中转站和自建网关的
//! 私有要求（思考开关、租户头、内网代理）全从这三个口子走，
//! 不需要为每家写一个适配器。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    /// POST {base}/chat/completions
    /// 覆盖：OpenAI、DeepSeek、通义、Kimi、智谱、硅基流动、Groq、
    /// one-api/new-api 聚合站、vLLM、SGLang、LM Studio、Ollama
    OpenAi,
    /// POST {base}/messages
    Anthropic,
}

impl Protocol {
    pub fn default_path(self) -> &'static str {
        match self {
            Protocol::OpenAi => "/chat/completions",
            Protocol::Anthropic => "/messages",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    /// 显示名，用户自取，如「DeepSeek 官方」「公司内网 vLLM」
    pub name: String,
    pub protocol: Protocol,
    /// 完整前缀，含 /v1。UI 上给示例：https://api.deepseek.com/v1
    pub base_url: String,
    /// 明文 key 只在构造时短暂存在；持久化由 zaobot-core 用 AES-256-GCM 加密
    #[serde(skip_serializing)]
    pub api_key: String,
    pub model: String,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// 透传到请求体的额外字段
    #[serde(default)]
    pub extra_body: serde_json::Map<String, serde_json::Value>,
    /// 额外请求头（租户 ID、网关鉴权等）
    #[serde(default)]
    pub extra_headers: Vec<(String, String)>,
    /// 形如 http://127.0.0.1:7890
    #[serde(default)]
    pub proxy: Option<String>,
    /// 上次探测结果，None 表示没测过
    #[serde(default)]
    pub supports_tools: Option<bool>,
}

fn default_temperature() -> f32 {
    0.2
}

fn default_timeout() -> u64 {
    120
}

impl ProviderConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.base_url.trim().is_empty() {
            return Err("base_url 不能为空".into());
        }
        if !self.base_url.starts_with("http://") && !self.base_url.starts_with("https://") {
            return Err("base_url 必须以 http:// 或 https:// 开头".into());
        }
        if self.api_key.trim().is_empty() && self.protocol == Protocol::OpenAi {
            return Err("API Key 不能为空".into());
        }
        if self.model.trim().is_empty() {
            return Err("model 不能为空".into());
        }
        if self.base_url.contains("/chat/completions") || self.base_url.contains("/messages") {
            // 不是错误，只是提醒：join_endpoint 会处理
        }
        Ok(())
    }

    /// UI 预置项。用户点一下就能填好，也可以完全自定义。
    pub fn presets() -> Vec<Preset> {
        vec![
            Preset {
                label: "DeepSeek",
                protocol: Protocol::OpenAi,
                base_url: "https://api.deepseek.com/v1",
                model: "deepseek-chat",
            },
            Preset {
                label: "通义千问",
                protocol: Protocol::OpenAi,
                base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
                model: "qwen-plus",
            },
            Preset {
                label: "Kimi",
                protocol: Protocol::OpenAi,
                base_url: "https://api.moonshot.cn/v1",
                model: "moonshot-v1-32k",
            },
            Preset {
                label: "智谱 GLM",
                protocol: Protocol::OpenAi,
                base_url: "https://open.bigmodel.cn/api/paas/v4",
                model: "glm-4-plus",
            },
            Preset {
                label: "硅基流动",
                protocol: Protocol::OpenAi,
                base_url: "https://api.siliconflow.cn/v1",
                model: "deepseek-ai/DeepSeek-V3",
            },
            Preset {
                label: "OpenAI",
                protocol: Protocol::OpenAi,
                base_url: "https://api.openai.com/v1",
                model: "gpt-4o",
            },
            Preset {
                label: "Anthropic",
                protocol: Protocol::Anthropic,
                base_url: "https://api.anthropic.com/v1",
                model: "claude-sonnet-4-5",
            },
            Preset {
                label: "本地 vLLM",
                protocol: Protocol::OpenAi,
                base_url: "http://127.0.0.1:8000/v1",
                model: "Qwen2.5-32B-Instruct",
            },
            Preset {
                label: "Ollama",
                protocol: Protocol::OpenAi,
                base_url: "http://127.0.0.1:11434/v1",
                model: "qwen2.5:14b",
            },
            Preset {
                label: "one-api 聚合",
                protocol: Protocol::OpenAi,
                base_url: "http://one-api.internal:3000/v1",
                model: "",
            },
        ]
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Preset {
    pub label: &'static str,
    pub protocol: Protocol,
    pub base_url: &'static str,
    pub model: &'static str,
}
