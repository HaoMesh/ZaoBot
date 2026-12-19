//! 强类型只读工具集。
//!
//! 这一层是 Agent 与操作系统之间的唯一通道。核心约束：
//!
//! - **Agent 不能拼 shell**。每个工具的参数都是 newtype + 自定义 `Deserialize`，
//!   非法输入在反序列化阶段就失败，执行阶段拿到的永远是已经校验过的值。
//! - **参数以 argv 数组传给子进程**，绝不经过 `sh -c`。即使某个校验漏了，
//!   也没有 shell 解释器在中间做二次展开。
//! - **M2 全是只读**。写操作要等 M3 剧本引擎和 M4 确认门，现在一个都不存在。
//!   这不是靠 if 判断禁用的——是根本没有对应的代码路径。
//!
//! 工具 schema 由 `schemars` 从同一份 Rust 类型生成，schema 与实现不可能漂移。

pub mod error;
pub mod registry;
pub mod runner;
pub mod spec;
pub mod tools;
pub mod types;

pub use error::ToolError;
pub use registry::ToolRegistry;
pub use registry::parse_args;
pub use runner::{CmdOutput, CmdSpec, CommandRunner, MockRunner, OutputLine, Stream, SystemRunner};
pub use spec::ToolSpec;
pub use types::{AbsPath, Limit, Lines, LogPath, UnitName};

/// 工具提供者。
///
/// 抽这一层是为了让 Agent **不绑定在系统工具上**：M4 的「提议剧本」工具需要
/// 数据库和剧本引擎（server 层才有），不能塞进 `crates/tools`。
/// Agent 只认这个 trait，谁来提供工具它不关心。
#[async_trait::async_trait]
pub trait ToolProvider: Send + Sync {
    fn specs(&self) -> Vec<ToolSpec>;

    /// 执行一次调用，返回**完整的 JSON 信封**：
    /// 成功 `{"ok":true,"tool":..,"data":..,"artifact"?:..}`，
    /// 失败 `{"ok":false,"tool":..,"error":..,"kind":..,"hint"?:..}`。
    ///
    /// 用字符串而不是 `Value`：这就是回填给模型的那段文本，
    /// 中间再包一层只会让截断、序列化各多一次。
    async fn call_json(&self, name: &str, raw_args: &str) -> String;
}

/// 工具执行上下文。持有可复用的主机采样器和子进程执行器，
/// 两者都是 trait 对象——测试里换掉，CI 不碰真机。
#[derive(Clone)]
pub struct ToolCtx {
    pub host: std::sync::Arc<zaobot_core::host::HostMonitor>,
    pub runner: std::sync::Arc<dyn CommandRunner>,
}

impl ToolCtx {
    pub fn new(
        host: std::sync::Arc<zaobot_core::host::HostMonitor>,
        runner: std::sync::Arc<dyn CommandRunner>,
    ) -> Self {
        Self { host, runner }
    }

    /// 生产环境上下文。
    pub fn production() -> Self {
        Self::new(
            std::sync::Arc::new(zaobot_core::host::HostMonitor::new()),
            std::sync::Arc::new(SystemRunner::new()),
        )
    }
}
