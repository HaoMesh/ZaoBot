use thiserror::Error;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("网络请求失败: {0}")]
    Transport(#[from] reqwest::Error),

    #[error("{provider} 返回 HTTP {status}: {body}")]
    Upstream {
        provider: String,
        status: u16,
        body: String,
    },

    #[error("{provider} 响应无法解析: {source}\n原始响应: {raw}")]
    Decode {
        provider: String,
        raw: String,
        #[source]
        source: serde_json::Error,
    },

    #[error("流式响应中断: {0}")]
    Stream(String),

    #[error("配置错误: {0}")]
    Config(String),

    #[error("{provider} 未返回任何内容（可能是模型不支持工具调用，或中转站截断了响应）")]
    EmptyResponse { provider: String },

    #[error("工具调用参数非法: {tool} / {reason}")]
    BadToolArgs { tool: String, reason: String },
}

impl LlmError {
    /// 给用户看的建议，而不是抛一串 JSON 让他猜。
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            LlmError::Upstream { status, .. } => match status {
                401 | 403 => Some("API Key 无效或没有该模型权限"),
                404 => Some("base_url 或 model 名称不对，检查是否漏了 /v1"),
                429 => Some("触发限流，降低并发或换一个 provider"),
                500..=599 => Some("上游服务异常，稍后重试或切换 provider"),
                _ => None,
            },
            LlmError::EmptyResponse { .. } => {
                Some("用「探测能力」测试该模型是否支持 function calling，不支持则只能做纯对话")
            }
            LlmError::Decode { .. } => {
                Some("该端点返回的不是 OpenAI/Anthropic 标准格式，多半是网关做了改写")
            }
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, LlmError>;
