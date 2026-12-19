//! WAF v1 的纯逻辑层：设置模型、nginx 配置生成、拦截日志解析。
//!
//! 这个 crate **不执行命令、不读写文件、不依赖网络**（测试也是）。S-04b 负责
//! 把 [`generate`] 的三份文本落盘、跑 `nginx -t`、reload 与对外接口。
//!
//! v1 的能力边界（ADR-022 决策二）：不检查 POST 请求体、不做 JS/验证码挑战、
//! 不做多级解码还原。生成的 nginx 配置只覆盖方法白名单、UA、扩展名、敏感路径、
//! 查询串与 URI 签名、按 IP 限流和 IP 黑白名单。
//!
//! ```text
//! settings::WafSettings ──validate()──┐
//!                                      ├─ generate(s, paths) -> {http, server, ip_lists}
//! generate::WafPaths ──────────────────┘
//!
//! logs::parse_line(&str) -> Option<BlockEntry>
//! logs::summarize(&[&str], now_unix) -> WafStats
//! ```

pub mod generate;
pub mod logs;
pub mod settings;

pub use generate::{LOG_FORMAT, WafConfig, WafPaths, generate};
pub use logs::{BlockEntry, PathHit, WafStats, parse_line, summarize};
pub use settings::{
    ALLOWED_METHODS, CustomRule, DEFAULT_BLOCK_LOG_KEEP, DEFAULT_BLOCK_LOG_MAX_BYTES, HttpLimits,
    MAX_BLOCK_LOG_BYTES, MAX_BLOCK_LOG_KEEP, MAX_EXEMPT_HOST, MAX_EXEMPT_PATH, MAX_URI_EXEMPTIONS,
    MIN_BLOCK_LOG_BYTES, MIN_BLOCK_LOG_KEEP, RateLimit, RuleTarget, SignatureRule, UriExemption,
    UriMatch, WafSettings, builtin_rules, pattern_warnings,
};
