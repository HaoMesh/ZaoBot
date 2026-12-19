use thiserror::Error;

/// 工具层错误。
///
/// 关键设计：这里**没有** `Abort` 这类「让整个 Agent 循环停下」的变体。
/// 工具失败是可预期的一等公民——模型拿到错误 JSON 后可以换参数重试、
/// 可以换工具、可以如实告诉用户。把控制权交回模型，是 Agent 比脚本强的地方。
#[derive(Debug, Error, Clone)]
pub enum ToolError {
    #[error("没有名为 {0} 的工具")]
    Unknown(String),

    #[error("参数校验失败：{0}")]
    BadArgs(String),

    #[error("{program} 执行失败：{reason}")]
    Command { program: String, reason: String },

    /// 机器上没有这个能力（未装 docker、非 systemd 系统等）。
    #[error("{0}")]
    Unavailable(String),

    /// 当前 Agent 权限模式不允许这个动作。不是参数错误，模型应让用户切换权限。
    #[error("{0}")]
    PermissionDenied(String),

    #[error("{0}")]
    Internal(String),
}

impl ToolError {
    /// 稳定的机器可读分类，前端和模型都能据此分支。
    pub fn kind(&self) -> &'static str {
        match self {
            ToolError::Unknown(_) => "unknown_tool",
            ToolError::BadArgs(_) => "bad_args",
            ToolError::Command { .. } => "command_failed",
            ToolError::Unavailable(_) => "unavailable",
            ToolError::PermissionDenied(_) => "permission_denied",
            ToolError::Internal(_) => "internal",
        }
    }

    /// 给模型的下一步建议。没有建议就别硬编一句废话。
    pub fn hint(&self) -> Option<String> {
        match self {
            ToolError::Unknown(name) => Some(format!(
                "可用工具见工具列表；`{name}` 不存在。不要臆造工具名。"
            )),
            ToolError::BadArgs(msg) => Some(format!("按工具 schema 修正参数后重试。{msg}")),
            ToolError::Unavailable(_) => {
                Some("这台机器不具备该能力，换一种观测手段或直接说明".into())
            }
            ToolError::PermissionDenied(_) => Some(
                "这是 Agent 权限设置，不是参数或机器问题。让用户把 Agent 的权限模式切换后再试。"
                    .into(),
            ),
            _ => None,
        }
    }
}

pub type ToolResult<T> = std::result::Result<T, ToolError>;
