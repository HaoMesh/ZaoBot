use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("模型调用失败：{0}")]
    Llm(#[from] zaobot_llm::LlmError),

    #[error("消息通道已关闭")]
    ChannelClosed,

    #[error("{0}")]
    Config(String),

    /// 人被中止。已经流出来的文本随 `Done` 事件发出，这里只是控制流。
    #[error("对话已中止")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, AgentError>;
