//! 剧本引擎。
//!
//! 这是「确定性梯度」里最下面那一档的落地：**人写剧本，人点执行**。
//!
//! 与 Agent 工具集的分界线划得很硬：
//!
//! | | Agent 工具（crates/tools） | 剧本动作（本 crate） |
//! |---|---|---|
//! | 谁发起 | 模型 | 人（HTTP 请求） |
//! | 有没有写 | 完全没有 | 有，但只在固定剧本里 |
//! | 参数 | 模型生成，newtype 校验 | 人填，同样 newtype 校验 |
//! | 可复现 | 否（每轮不同） | **是**，YAML 可 diff、可重跑 |
//!
//! 关键决定：动作仍然是**枚举**，不是 `sh -c`。剧本给的是「编排能力」，
//! 不是「任意命令执行」。没有 `shell` 动作，一辈子都不会加。

pub mod access_pending;
pub mod actions;
pub mod builtin;
pub mod cron;
pub mod engine;
pub mod f2b;
pub mod firewall_pending;
pub mod guard;
pub mod model;
pub mod on_disk;
pub mod pathsafe;
pub mod process_policy;
pub mod runtimes;
pub mod service_policy;
pub mod sshconf;
pub mod time;
pub mod vars;

pub use actions::{Action, is_known_action};
pub use cron::CronSpec;
pub use engine::{
    CancelToken, DbConnResolver, Engine, Redactor, RunCtl, RunEvent, RunObserver, RunResult,
    RunStatus, StepInfo, StepReport,
};
pub use guard::{Ownership, Verdict};
pub use model::{OnError, Param, ParamKind, Playbook, Step};

#[derive(Debug, thiserror::Error)]
pub enum PlaybookError {
    #[error("YAML 解析失败：{0}")]
    Yaml(String),

    #[error("剧本定义不合法：{0}")]
    Invalid(String),

    #[error("参数错误：{0}")]
    Param(String),

    #[error("第 {step} 步失败：{message}")]
    Step { step: String, message: String },
}

pub type Result<T> = std::result::Result<T, PlaybookError>;
