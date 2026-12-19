//! Agent 专属工具：执行剧本、查询执行结果、看面板自建的站点。
//!
//! 执行权限由对话页的**权限模式**决定（`AgentPermission`）：
//!
//! - `read`：只有只读工具，没有执行入口，也没有提案工具；
//! - `plan`：可以直接执行低风险剧本（非 danger、无需再认证、无敏感参数）；
//!   危险 / 敏感 / 再认证剧本只会被拒绝，需用 `propose_playbook` 生成提案等人工批准；
//! - `bypass`：可以直接执行全部剧本（包括 danger）。
//!
//! `run_playbook` 仍然走同一个 `Engine`，写路径受 ADR-007 白名单约束；每次执行都落
//! `playbook_runs` 与 `playbook_run` 审计。Agent 没有写文件、改权限、执行任意命令的工具。
//!
//! **Agent 没有写文件、删文件、改权限、压缩解压工具**，也没有「导出配置」类工具。
//!
//! 仅有的两个文件工具 `file_list` / `file_read` 都走 `zaobot_files::FileSystem`：
//! `file_read` 用 Agent 专用入口 `read_text_for_agent`（禁区 + 凭据清单 + 私钥内容检查），
//! `file_list` 照常列出名字——名字不是秘密。**这是拒绝清单，不是白名单，挡不全**：
//! 应用配置文件里的口令仍可能被读到，而读到的内容会进入发往第三方模型的请求。
//!
//! 为什么放在 server 而不是 `crates/tools`：它要数据库和剧本引擎，
//! 而 `zaobot-tools` 是纯系统层（不依赖 core / playbook）。
//! `ToolProvider` trait 就是为这种「外挂工具」留的口子。

use async_trait::async_trait;
use reqwest::header::{HeaderName, HeaderValue};
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Deserialize;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::Mutex as AsyncMutex;
use zaobot_core::Db;
use zaobot_core::MasterKey;
use zaobot_core::metrics::MetricPoint;
use zaobot_core::model::{DraftRecord, RunRecord};
use zaobot_dbadmin::{Client as DbClient, DbError as DbAdminError, Engine as DbEngine};
use zaobot_discover::security::{Finding, Severity};
use zaobot_docker::{ContainerName, DockerClient, DockerError};
use zaobot_files::{FileError, FileSystem};
use zaobot_playbook::{Engine, Param, Playbook, Redactor, RunStatus, StepReport};
use zaobot_tools::{ToolError, ToolProvider, ToolRegistry, ToolSpec};

use crate::agent_approvals::{APPROVAL_ARGS_MAX_CHARS, ApprovalBroker, ApprovalOutcome};
use crate::mcp_client::{McpClient, decrypt_auth, validate_endpoint};

fn redact_report_secret_shapes(value: &mut Value) {
    match value {
        Value::String(text) => *text = crate::routes_bots::redact_secret_shapes(text),
        Value::Array(items) => items.iter_mut().for_each(redact_report_secret_shapes),
        Value::Object(items) => items.values_mut().for_each(redact_report_secret_shapes),
        _ => {}
    }
}

fn redact_text_secret_shapes(text: &str) -> String {
    crate::routes_bots::redact_secret_shapes(text)
}

/// 审批事件里的参数预览：序列化后脱敏、截断到 400 字符。
/// 完整参数只交给连接器，不进事件、日志或审计。
fn mcp_args_preview(args: &Value) -> String {
    let text = serde_json::to_string(args).unwrap_or_else(|_| "{}".into());
    redact_text_secret_shapes(&text)
        .chars()
        .take(APPROVAL_ARGS_MAX_CHARS)
        .collect()
}

pub const RUN_TOOL: &str = "run_playbook";
pub const PROPOSE_TOOL: &str = "propose_playbook";
pub const STATUS_TOOL: &str = "playbook_status";
pub const LIST_TOOL: &str = "playbook_list";
pub const SITE_LIST_TOOL: &str = "site_list";
pub const METRIC_TREND_TOOL: &str = "metric_trend";
pub const SECURITY_FINDINGS_TOOL: &str = "security_findings";
pub const RUN_DETAIL_TOOL: &str = "run_detail";
pub const CONTAINER_INSPECT_TOOL: &str = "container_inspect";
pub const CONTAINER_LOGS_TOOL: &str = "container_logs";
pub const FILE_LIST_TOOL: &str = "file_list";
pub const FILE_READ_TOOL: &str = "file_read";
pub const DATABASE_LIST_TOOL: &str = "database_list";
pub const DATABASE_USERS_TOOL: &str = "database_users";
pub const SYSTEM_UPDATES_TOOL: &str = "system_updates";
pub const HOST_ENVIRONMENT_TOOL: &str = "host_environment";

/// MCP 动态工具名前缀。`tool_allowed` 只凭这个前缀分流，**权限仍按 DB 门控复核**。
const MCP_TOOL_PREFIX: &str = "mcp_";
/// 每个 Bot 最多暴露多少外部工具；按 `list_mcp_tools_for_bot` 的稳定顺序截断。
const MCP_MAX_TOOL_SPECS: usize = 50;
/// 暴露给模型的总长度上限：`mcp_` + 16 位连接器后缀 + `_` + 40 位工具名。
const MCP_TOOL_NAME_MAX: usize = 61;
/// 连接器描述是不可信数据，截断后进工具列表。
const MCP_TOOL_DESCRIPTION_MAX: usize = 500;

/// 暴露给模型的 MCP 工具名：`mcp_{connector_suffix}_{sanitized_tool}`。
///
/// 反解时用同一函数遍历该 Bot 的门控工具列表，不依赖模型可控字符串的其它格式。
fn mcp_tool_spec_name(connector_id: &str, tool_name: &str) -> String {
    let suffix: String = connector_id
        .strip_prefix(MCP_TOOL_PREFIX)
        .unwrap_or(connector_id)
        .chars()
        .take(16)
        .collect();
    let mut sanitized: String = tool_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    if sanitized.is_empty() {
        sanitized.push_str("tool");
    }
    format!("{MCP_TOOL_PREFIX}{suffix}_{sanitized}")
        .chars()
        .take(MCP_TOOL_NAME_MAX)
        .collect()
}

/// Agent 的执行权限。字符串是前端与合作方使用的稳定协议值。
///
/// 默认（请求缺省）是 `read`：旧客户端不会因为升级突然获得执行权。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentPermission {
    Read,
    Plan,
    Bypass,
}

impl AgentPermission {
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Read),
            Some(value) => match value.to_ascii_lowercase().as_str() {
                "read" | "readonly" => Ok(Self::Read),
                "plan" => Ok(Self::Plan),
                "bypass" | "full" => Ok(Self::Bypass),
                other => Err(format!(
                    "permission 只能是 read / plan / bypass，收到 `{other}`"
                )),
            },
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Plan => "plan",
            Self::Bypass => "bypass",
        }
    }

    /// 是否提供 `run_playbook` 工具并允许执行**低风险**剧本。
    /// `plan` 也能执行，但危险 / 敏感 / 再认证剧本会被拒绝，只能生成提案。
    pub fn can_execute_low_risk(self) -> bool {
        matches!(self, Self::Plan | Self::Bypass)
    }

    /// 是否具备不受低风险限制的执行权（仅 `bypass`）。
    /// 工具可见性请用 [`Self::can_execute_low_risk`]。
    pub fn can_execute(self) -> bool {
        self == Self::Bypass
    }

    /// 是否跳过危险 / 敏感参数的检查。
    pub fn can_bypass(self) -> bool {
        self == Self::Bypass
    }
}

/// Server-derived capabilities. The request can only lower Bot ceilings.
#[derive(Debug, Clone, Copy, Default)]
pub struct EffectiveCapabilities {
    pub can_propose: bool,
    pub can_execute_low_risk: bool,
    pub can_execute_dangerous: bool,
}

impl EffectiveCapabilities {
    pub fn intersect_bot(self, bot: EffectiveCapabilities) -> Self {
        Self {
            can_propose: self.can_propose && bot.can_propose,
            can_execute_low_risk: self.can_execute_low_risk && bot.can_execute_low_risk,
            can_execute_dangerous: self.can_execute_dangerous && bot.can_execute_dangerous,
        }
    }
}

impl AgentPermission {
    pub fn allowance(self) -> EffectiveCapabilities {
        EffectiveCapabilities {
            can_propose: matches!(self, Self::Plan | Self::Bypass),
            can_execute_low_risk: self.can_execute_low_risk(),
            can_execute_dangerous: self.can_bypass(),
        }
    }
}

/// 数据库清单工具一次最多返回多少条。库/用户通常是个位数，
/// 100 只是防御一个失控的机器把上下文撑爆。
const DB_LIST_MAX: usize = 100;

/// `file_list` 的 limit 范围与缺省（ADR-016 决策七）。
const FILE_LIST_LIMIT_MAX: usize = 200;
const FILE_LIST_LIMIT_DEFAULT: usize = 100;

/// `file_read` 一次返回的最大行数与字符数；offset 从 1 开始。
const FILE_READ_LINES_MAX: usize = 500;
const FILE_READ_LINES_DEFAULT: usize = 200;
const FILE_READ_CHARS_MAX: usize = 8000;

/// 趋势点给模型的上限。168 个点它也只是找峰值，24 个足够且省 token。
const TREND_MAX_POINTS: usize = 24;

/// Agent 不得提议需要敏感参数的剧本（B-08 / ADR）：口令等只能由人直接填。
/// 文案要同时告诉模型下一步能做什么，否则它会换个参数反复尝试。
const SENSITIVE_PROPOSAL_REJECTED: &str =
    "该剧本需要口令等敏感参数，只能由人直接执行；可以建议用户去对应页面操作";

/// M17-02：`kind: secret` 是口令参数，比普通敏感参数更具体。文案按任务书
/// 指到「数据库」页，让模型给出下一步而不是换个参数反复试。
const SECRET_PROPOSAL_REJECTED: &str =
    "该剧本需要口令，只能由人直接执行；可以建议用户去「数据库」页操作";

/// plan 模式只直执行低风险剧本：危险 / 敏感 / 再认证动作一律拒绝，
/// 模型应改用 `propose_playbook` 生成提案，或让用户切换权限。
/// security_findings 一次最多返回多少条。counts 不受这个上限影响。
const SECURITY_MAX_LIMIT: usize = 50;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    /// 只看某个分类（备份 / 服务 / 证书）；不填看全部
    #[serde(default)]
    category: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ProposeArgs {
    /// 要执行的剧本 id，先用 playbook_list 查准
    playbook_id: String,
    /// 剧本参数，键名与剧本定义一致
    #[serde(default)]
    params: BTreeMap<String, String>,
    /// 为什么建议执行它：一到三句，说清你观察到了什么
    reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunArgs {
    /// 要执行的剧本 id，先用 playbook_list 查准
    playbook_id: String,
    /// 剧本参数，键名与剧本定义一致
    #[serde(default)]
    params: BTreeMap<String, String>,
    /// 为什么执行：一到三句，写进审计，也让你自己记住目的
    #[serde(default)]
    reason: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct StatusArgs {
    /// 只看某个剧本的执行记录；不填看最近全部
    #[serde(default)]
    playbook_id: Option<String>,
}

/// 时间范围。取值与 `routes_metric` 的 RANGES 一致：1h / 6h / 24h / 7d。
#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
pub enum RangeParam {
    #[serde(rename = "1h")]
    #[default]
    H1,
    #[serde(rename = "6h")]
    H6,
    #[serde(rename = "24h")]
    H24,
    #[serde(rename = "7d")]
    D7,
}

impl RangeParam {
    fn name(self) -> &'static str {
        match self {
            RangeParam::H1 => "1h",
            RangeParam::H6 => "6h",
            RangeParam::H24 => "24h",
            RangeParam::D7 => "7d",
        }
    }

    /// 时间跨度与查询降采样步长。与 `routes_metric::RANGES` 同一组值：
    /// 前端图表和 Agent 看到的是同一条曲线，只是后者再合并到 24 点。
    fn secs(self) -> i64 {
        match self {
            RangeParam::H1 => 3_600,
            RangeParam::H6 => 21_600,
            RangeParam::H24 => 86_400,
            RangeParam::D7 => 604_800,
        }
    }

    fn step_secs(self) -> i64 {
        match self {
            RangeParam::H1 => 60,
            RangeParam::H6 => 300,
            RangeParam::H24 => 900,
            RangeParam::D7 => 3_600,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MetricName {
    #[default]
    Cpu,
    Mem,
    Disk,
    Load,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct TrendArgs {
    /// 时间范围：1h / 6h / 24h / 7d，缺省 1h
    #[serde(default)]
    range: RangeParam,
    /// 指标：cpu / mem / disk / load，缺省 cpu
    #[serde(default)]
    metric: MetricName,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SeverityFilter {
    #[default]
    All,
    High,
    Medium,
    Low,
    Info,
}

impl SeverityFilter {
    fn accepts(self, s: Severity) -> bool {
        match self {
            SeverityFilter::All => true,
            SeverityFilter::High => s == Severity::High,
            SeverityFilter::Medium => s == Severity::Medium,
            SeverityFilter::Low => s == Severity::Low,
            SeverityFilter::Info => s == Severity::Info,
        }
    }
}

fn default_security_limit() -> usize {
    10
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SecurityArgs {
    /// 只看某个严重级别：high / medium / low / info / all（缺省 all）。
    /// counts 始终是全量计数，不受这个筛选影响。
    #[serde(default)]
    severity: SeverityFilter,
    /// 最多返回多少条 findings：1-50，缺省 10。
    /// counts 是全量计数，findings 是截断后的列表。
    #[serde(default = "default_security_limit")]
    limit: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RunDetailArgs {
    /// 执行记录 id（形如 r_xxx）。不填则取最近一次执行记录（按 started_at 倒序）；
    /// 用户说「刚才那次」时不要编 id，直接不填。
    #[serde(default)]
    run_id: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContainerInspectArgs {
    /// 容器名或 ID，只接受字母数字与 _ . -
    name: String,
}

fn default_container_log_tail() -> u32 {
    100
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ContainerLogsArgs {
    /// 容器名或 ID，只接受字母数字与 _ . -
    name: String,
    /// 最后多少行：1-500，缺省 100
    #[serde(default = "default_container_log_tail")]
    tail: u32,
}

fn default_file_list_limit() -> usize {
    FILE_LIST_LIMIT_DEFAULT
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FileListArgs {
    /// 要列出的目录，绝对路径最稳
    path: String,
    /// 最多返回多少条：1-200，缺省 100
    #[serde(default = "default_file_list_limit")]
    limit: usize,
}

fn default_file_read_offset() -> usize {
    1
}

fn default_file_read_lines() -> usize {
    FILE_READ_LINES_DEFAULT
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FileReadArgs {
    /// 要读的文本文件，绝对路径最稳
    path: String,
    /// 起始行号，从 1 开始，缺省 1；超过总行数时返回空片段
    #[serde(default = "default_file_read_offset")]
    offset: usize,
    /// 最多读多少行：1-500，缺省 200
    #[serde(default = "default_file_read_lines")]
    lines: usize,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DatabaseListArgs {
    /// 数据库连接 id（用 GET /api/db/connections 查看），缺省 `local`（本机默认）。
    /// Agent 没有连接列表工具，用户提到具体连接时不要猜 id。
    #[serde(default)]
    connection: Option<String>,
    /// 是否附带每个库的大小（MySQL 在几百张表的库上是秒级，缺省 false）
    #[serde(default)]
    sizes: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct DatabaseUsersArgs {
    /// 数据库连接 id，缺省 `local`（本机默认）
    #[serde(default)]
    connection: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct SystemUpdatesArgs {
    /// 是否绕过 30 分钟缓存强制重新只读探测（缺省 false）
    #[serde(default)]
    refresh: bool,
}

/// 无参数工具。空结构体 + `deny_unknown_fields`：模型多传字段会被直接拒，
/// 而不是被默默忽略——这样它下轮就知道自己用错了参数形状。
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EmptyArgs {}

fn spec<T: JsonSchema>(name: &'static str, description: &'static str) -> ToolSpec {
    // 嵌套枚举默认生成 `$ref`，但这里只序列化根 schema、不输出 `$defs`，
    // 模型会拿到一个指不到任何东西的引用。展开成内联 object：多数模型对
    // 纯内联 schema 的遵循度也更好。
    let mut generator = SchemaSettings::default()
        .with(|s| s.inline_subschemas = true)
        .into_generator();
    let schema = T::json_schema(&mut generator);
    ToolSpec {
        name: Cow::Borrowed(name),
        description: Cow::Borrowed(description),
        schema: serde_json::to_value(schema).unwrap_or(Value::Null),
        parallel_safe: true,
    }
}

fn run_spec(permission: AgentPermission) -> ToolSpec {
    let description = if permission.can_bypass() {
        "直接执行一个剧本（真实执行，会修改系统），包括标了 danger 的剧本。\
         先用 playbook_list 查准参数；执行前先说明你准备做什么。\
         执行结束后如实报告结果（成功/失败、哪一步失败），不要把失败说成成功。\
         需要口令的参数只能使用用户明确提供给你的值，不要编造。"
    } else if permission == AgentPermission::Plan {
        "直接执行一个低风险剧本（真实执行，会修改系统）：非 danger、无敏感参数、无需当前密码再认证。\
         危险 / 敏感 / 再认证剧本会被拒绝；这类动作请改用 propose_playbook 生成提案，\
         或让用户切换 Bot 权限。先用 playbook_list 查准参数；执行结束后如实报告结果。"
    } else {
        "直接执行一个非危险、无敏感参数的剧本（真实执行，会修改系统）。\
         标了 danger 或需要口令的剧本在标准模式下会被拒绝，让用户把 Bot 权限切到「高信任」。\
         先用 playbook_list 查准参数；执行结束后如实报告结果。"
    };
    let mut spec = spec::<RunArgs>(RUN_TOOL, description);
    spec.parallel_safe = false;
    spec
}

/// 仅 `plan` 模式暴露：低风险动作走 `run_playbook`，其余动作在这里生成提案。
fn propose_spec() -> ToolSpec {
    let mut spec = spec::<ProposeArgs>(
        PROPOSE_TOOL,
        "为危险 / 敏感 / 再认证剧本创建执行提案，等人在「剧本」页批准；提案不会执行，\
         你也不能声称已经执行。低风险剧本直接用 run_playbook；只有低风险模式会拒绝的动作才用提案。\
         需要口令等敏感参数的剧本不能提案，只能建议用户去对应页面操作。",
    );
    spec.parallel_safe = false;
    spec
}

fn list_spec() -> ToolSpec {
    spec::<ListArgs>(
        LIST_TOOL,
        "列出这台机器上可执行的剧本及每个参数的含义。想知道「能做什么」、或者要提议执行却不确定参数名时先调它。\
         标了 `sensitive: true` 的参数属于敏感参数，对应的剧本只能由人直接执行，不要用它提议。",
    )
}

fn status_spec() -> ToolSpec {
    spec::<StatusArgs>(
        STATUS_TOOL,
        "查看剧本最近执行结果与待批准提案数量。用户问「备份成功了吗」「刚才那个执行怎么样了」时用它。",
    )
}

fn site_list_spec() -> ToolSpec {
    spec::<EmptyArgs>(
        SITE_LIST_TOOL,
        "列出面板自己管理的 nginx 站点（域名、是否启用、根目录、监听端口）。\
         想看「这台机器上有哪些站是我在面板里建的」时用它。\
         注意：宿主原有的站点不在这里，那些在 service_status / 日志里能间接看到。",
    )
}

fn metric_trend_spec() -> ToolSpec {
    spec::<TrendArgs>(
        METRIC_TREND_TOOL,
        "查询一段时间内的指标曲线（cpu / mem / disk / load），返回平均与峰值以及最多 24 个采样点。\
         用户问「过去一小时 CPU 怎么样」「这一天内存有没有涨」时用它；\
         要此刻的瞬时值用 system_overview。没有数据时返回空数组与说明，不是错误。",
    )
}

fn security_findings_spec() -> ToolSpec {
    spec::<SecurityArgs>(
        SECURITY_FINDINGS_TOOL,
        "查看这台机器当前的安全问题（SSH、监听端口、防火墙）。复用面板的 60 秒扫描缓存，不会每次全量扫描。\
         counts 是全量计数；findings 按 high → medium → low → info 排序后由 limit 截断。\
         findings 不含证据链，需要给人看原始配置时让对方打开面板的安全页。",
    )
}

fn run_detail_spec() -> ToolSpec {
    spec::<RunDetailArgs>(
        RUN_DETAIL_TOOL,
        "查看一次剧本执行的步骤明细：哪一步失败、耗时多少、失败原因的首行、以及回滚结果。\
         不填 run_id 时取最近一次执行；用户问「刚才那次为什么失败」时直接不填。\
         不返回步骤的原始 stdout/stderr 全文。",
    )
}

fn container_inspect_spec() -> ToolSpec {
    spec::<ContainerInspectArgs>(
        CONTAINER_INSPECT_TOOL,
        "查看一个容器的详情：状态、启动时间、重启次数、退出码、健康检查、挂载点、端口、\
         环境变量个数与启动命令。**不含环境变量的值**。\
         想看有哪些容器先调 docker_ps；要停 / 删容器就提议 container_ctl / container_remove 剧本。",
    )
}

fn container_logs_spec() -> ToolSpec {
    spec::<ContainerLogsArgs>(
        CONTAINER_LOGS_TOOL,
        "读取一个容器最近的日志（带时间戳），tail 1-500 行、缺省 100。\
         只看一次快照，不会持续跟随。日志很长时返回内容会被整体截断并标注。\
         容器不存在会返回错误；机器没装 docker 时返回 unavailable，不要猜内容。",
    )
}

fn file_list_spec() -> ToolSpec {
    spec::<FileListArgs>(
        FILE_LIST_TOOL,
        "列出一个目录的内容。机器上的绝大多数路径都可读，但面板自己的密钥与数据库不可见。\
         返回名称、类型、大小、权限与修改时间；limit 1-200、缺省 100，超过上限时 \
         truncated 为 true。凭据类文件的名字照常列出——名字不是秘密，内容读不到。",
    )
}

fn file_read_spec() -> ToolSpec {
    spec::<FileReadArgs>(
        FILE_READ_TOOL,
        "读一个文本文件的片段。用于查看配置与日志。不要用它读二进制文件。\
         按行返回并带行号；offset 从 1 开始，lines 1-500、缺省 200，\
         单次最多返回 8000 字符，超出时 truncated 为 true。\
         二进制与非 UTF-8 文件返回 kind=unsupported。\
         凭据类文件（私钥、.env 等）读不到。",
    )
}

fn database_list_spec() -> ToolSpec {
    spec::<DatabaseListArgs>(
        DATABASE_LIST_TOOL,
        "只读：列出数据库实例里的库名，可选附带大小（sizes=true）。最多返回 100 个。\
         **只能看清单，不能执行 SQL，也不能建库 / 删库。**\
         connection 缺省 `local`（本机默认 MySQL 的 socket 认证；PostgreSQL 用 \
         connection id）。连接不存在或连不上时返回 ok:false、kind=unavailable，\
         不要猜内容。建库、删库请建议用户去「数据库」页，或用 propose_playbook 提议 \
         db_create / db_drop。",
    )
}

fn database_users_spec() -> ToolSpec {
    spec::<DatabaseUsersArgs>(
        DATABASE_USERS_TOOL,
        "只读：列出数据库用户（MySQL 带 host，PostgreSQL 带是否超级用户）。最多 100 个。\
         **只能看清单，不能执行 SQL，也不能建用户 / 改口令 / 授权。**\
         连接不存在或连不上时返回 ok:false、kind=unavailable。\
         建用户、授权请建议用户去「数据库」页，或用 propose_playbook 提议 \
         db_user_create / db_grant。",
    )
}

fn system_updates_spec() -> ToolSpec {
    spec::<SystemUpdatesArgs>(
        SYSTEM_UPDATES_TOOL,
        "只读：检查宿主机待升级系统包、安全更新数量、包缓存新鲜度与是否需要重启。\
         自动适配 Debian/Ubuntu（apt-get -s）与 RHEL/Rocky/AlmaLinux（dnf -C check-update 与 needs-restarting）。\
         绝不刷新索引、不升级、不重启。复用面板 30 分钟缓存，传 refresh=true 可重新只读探测。",
    )
}

fn host_environment_spec() -> ToolSpec {
    spec::<EmptyArgs>(
        HOST_ENVIRONMENT_TOOL,
        "只读：查看宿主机操作系统发行版、发行版家族（debian/ubuntu/rhel）、包管理器（apt/dnf）、\
         SELinux 运行模式（enforcing/permissive/disabled/not_installed）、内核、init，\
         以及已探测到的关键组件（Nginx / Apache / PHP / 数据库 / Docker / 证书）摘要与归属。",
    )
}

pub struct AgentTools {
    system: Arc<ToolRegistry>,
    db: Db,
    engine: Arc<Engine>,
    /// 执行人。写进 run 记录与审计。
    username: String,
    /// 数据目录。站点配置在 `{data_dir}/nginx` 下，与宿主 `/etc/nginx` 隔离。
    data_dir: PathBuf,
    /// 文件工具的入口。数据目录不可用时是 `Err`，只让两个文件工具失败，
    /// 不影响其它工具；构造签名保持不变。
    files: Result<Arc<FileSystem>, String>,
    /// 本次对话的权限模式。
    permission: AgentPermission,
    /// Intersection of request allowance and Bot ceilings. Never client-writable.
    capabilities: EffectiveCapabilities,
    bot_id: Option<String>,
    /// 与手动执行共用的全局执行锁：Agent 与网页不能同时跑两个剧本。
    run_gate: Arc<AsyncMutex<()>>,
    /// 系统更新只读缓存；未注入时按需创建独立缓存。
    updates_cache: Arc<crate::system_updates::UpdatesCache>,
    /// 环境快照缓存（只读复用，不触发重扫描）。
    inventory: Option<Arc<tokio::sync::RwLock<Option<zaobot_discover::Inventory>>>>,
    /// 宿主根目录（生产恒为 `/`）。
    sys_root: PathBuf,
    /// MCP 连接器的归属用户。只在对话路径注入；全局工具目录不注入。
    mcp_owner_id: Option<i64>,
    /// 解密连接器凭据用的主密钥。与 `mcp_owner_id` 一起由 `.with_mcp` 设置。
    mcp_key: Option<Arc<MasterKey>>,
    /// 当前对话的会话 id。`Some` 时只暴露属于该会话的云电脑工具；
    /// 外部 MCP / 全局工具目录 / 无会话路径不注入，保持手动连接器语义。
    session_id: Option<String>,
    /// 逐次审批入口。只在对话路径注入；写/未知工具没有 broker 时一律拒绝。
    approval_broker: Option<Arc<ApprovalBroker>>,
    /// ZAO-03B：v1 worker 注入的协作取消信号；Web 路径为 None。
    cancel_token: Option<zaobot_playbook::CancelToken>,
}

impl AgentTools {
    pub fn new(
        system: Arc<ToolRegistry>,
        db: Db,
        engine: Arc<Engine>,
        username: impl Into<String>,
        data_dir: PathBuf,
        permission: AgentPermission,
        run_gate: Arc<AsyncMutex<()>>,
    ) -> Self {
        // `zaobot_files` 的读函数是同步的；这里只建门面，调用时包 `spawn_blocking`。
        let files = FileSystem::with_default_roots(data_dir.clone())
            .map(Arc::new)
            .map_err(|e| e.to_string());
        Self {
            system,
            db,
            engine,
            username: username.into(),
            data_dir,
            files,
            permission,
            capabilities: permission.allowance(),
            bot_id: None,
            run_gate,
            updates_cache: Arc::new(crate::system_updates::UpdatesCache::new()),
            inventory: None,
            sys_root: PathBuf::from("/"),
            mcp_owner_id: None,
            mcp_key: None,
            session_id: None,
            approval_broker: None,
            cancel_token: None,
        }
    }

    /// 注入 MCP 连接器上下文：归属用户 + 凭据主密钥。
    /// 不在对话路径上的调用方（例如全局工具目录）保持不注入，语义不变。
    pub fn with_mcp(mut self, owner_id: i64, key: Arc<MasterKey>) -> Self {
        self.mcp_owner_id = Some(owner_id);
        self.mcp_key = Some(key);
        self
    }

    /// 把 MCP 工具门控限定到一次会话：只有该会话的云电脑连接器可见。
    /// `None` 表示没有会话上下文（外部 MCP / 全局目录）。
    pub fn with_session(mut self, session_id: Option<String>) -> Self {
        self.session_id = session_id;
        self
    }

    /// 注入本次对话的逐次审批入口。写/未知风险工具没有它时直接拒绝。
    pub fn with_approvals(mut self, broker: Arc<ApprovalBroker>) -> Self {
        self.approval_broker = Some(broker);
        self
    }

    /// ZAO-03B：把 client run 的取消意图传播到 Playbook 子 run 的安全点。
    pub fn with_cancel_token(mut self, token: zaobot_playbook::CancelToken) -> Self {
        self.cancel_token = Some(token);
        self
    }

    pub fn with_updates_cache(mut self, cache: Arc<crate::system_updates::UpdatesCache>) -> Self {
        self.updates_cache = cache;
        self
    }

    pub fn with_inventory(
        mut self,
        inventory: Arc<tokio::sync::RwLock<Option<zaobot_discover::Inventory>>>,
    ) -> Self {
        self.inventory = Some(inventory);
        self
    }

    pub fn with_sys_root(mut self, root: PathBuf) -> Self {
        self.sys_root = root;
        self
    }

    pub fn with_bot_policy(
        mut self,
        bot_id: Option<String>,
        capabilities: EffectiveCapabilities,
    ) -> Self {
        self.bot_id = bot_id;
        // Preserve the original request allowance; replace only the Bot side.
        self.capabilities = self.permission.allowance().intersect_bot(capabilities);
        self
    }

    /// 当前请求的 MCP 门控上下文（用户 + Bot）。两者缺一不可。
    fn mcp_gate(&self) -> Option<(i64, &str)> {
        Some((self.mcp_owner_id?, self.bot_id.as_deref()?))
    }

    /// 门控工具列表，按 DB 的稳定顺序只取前 `MCP_MAX_TOOL_SPECS` 个。
    ///
    /// 规格生成与调用反解共用这一条：没出现在工具列表里的第 51 个工具，
    /// 即使模型猜到了名字，也不能被调用。
    fn mcp_tools_for_bot(&self) -> Option<Vec<zaobot_core::db::McpAgentTool>> {
        let (owner_id, bot_id) = self.mcp_gate()?;
        match self
            .db
            .list_mcp_tools_for_bot_session(owner_id, bot_id, self.session_id.as_deref())
        {
            Ok(tools) => Some(
                tools
                    .into_iter()
                    .take(MCP_MAX_TOOL_SPECS)
                    .collect::<Vec<_>>(),
            ),
            Err(e) => {
                tracing::warn!(error = %e, "读取 Bot 的 MCP 工具失败");
                None
            }
        }
    }

    /// 把暴露给模型的动态工具名反解回一行门控工具。
    ///
    /// 每次都重新读库：规格列表生成之后 grant / allow / 连接器启停被撤销，
    /// 下一次调用就立即失效。
    fn mcp_authorized_tool(&self, spec_name: &str) -> Option<zaobot_core::db::McpAgentTool> {
        self.mcp_tools_for_bot()?
            .into_iter()
            .find(|tool| mcp_tool_spec_name(&tool.connector_id, &tool.tool_name) == spec_name)
    }

    /// 静态工具之后追加当前 Bot 可见的 MCP 工具（≤50）。
    /// 只读工具标注直接执行；写/未知工具标注需逐次批准。
    /// DB 出错只告警并跳过，不影响内置工具。
    fn push_mcp_specs(&self, specs: &mut Vec<ToolSpec>) {
        let Some(tools) = self.mcp_tools_for_bot() else {
            return;
        };
        let mut used: std::collections::HashSet<String> =
            specs.iter().map(|s| s.name.to_string()).collect();
        let mut skipped = 0usize;
        for tool in tools {
            let name = mcp_tool_spec_name(&tool.connector_id, &tool.tool_name);
            if !used.insert(name.clone()) {
                skipped += 1;
                continue;
            }
            let prefix = if tool.read_only == Some(true) {
                "[MCP 外部工具]"
            } else {
                "[MCP 外部工具 · 需逐次批准]"
            };
            let description: String =
                format!("{prefix} {}：{}", tool.connector_name, tool.description)
                    .chars()
                    .take(MCP_TOOL_DESCRIPTION_MAX)
                    .collect();
            let schema = if tool.input_schema.is_object() {
                tool.input_schema
            } else {
                json!({"type": "object", "properties": {}})
            };
            specs.push(ToolSpec {
                name: Cow::Owned(name),
                description: Cow::Owned(description),
                schema,
                parallel_safe: tool.read_only == Some(true),
            });
        }
        if skipped > 0 {
            tracing::warn!(skipped, "MCP 工具规格名称冲突，已跳过");
        }
    }

    fn tool_allowed(&self, name: &str) -> bool {
        // 动态 MCP 工具不能只看前缀：按 DB 门控（allow / grant /
        // 连接器 enabled+connected）重新复核，任何一项被撤销都立即不可调用。
        // 风险级别（只读 / 写 / 未知）只决定是否需要逐次审批。
        if name.starts_with(MCP_TOOL_PREFIX) {
            return self.mcp_authorized_tool(name).is_some();
        }
        match name {
            RUN_TOOL => {
                self.capabilities.can_execute_low_risk || self.capabilities.can_execute_dangerous
            }
            PROPOSE_TOOL => self.capabilities.can_propose,
            LIST_TOOL
            | SITE_LIST_TOOL
            | METRIC_TREND_TOOL
            | SECURITY_FINDINGS_TOOL
            | STATUS_TOOL
            | RUN_DETAIL_TOOL
            | CONTAINER_INSPECT_TOOL
            | CONTAINER_LOGS_TOOL
            | FILE_LIST_TOOL
            | FILE_READ_TOOL
            | DATABASE_LIST_TOOL
            | DATABASE_USERS_TOOL
            | SYSTEM_UPDATES_TOOL
            | HOST_ENVIRONMENT_TOOL => true,
            _ => self.system.specs().iter().any(|s| s.name.as_ref() == name),
        }
    }

    pub fn capabilities(&self) -> EffectiveCapabilities {
        self.capabilities
    }

    pub fn permission(&self) -> AgentPermission {
        self.permission
    }
}

#[async_trait]
impl ToolProvider for AgentTools {
    fn specs(&self) -> Vec<ToolSpec> {
        let mut specs = self.system.specs();
        // 系统工具在前，Agent 自己的工具在后：先观测，后决策。
        // 只读工具在前（查剧本、查站点、查趋势、查安全、查执行、查容器、查文件），
        // 执行工具在 plan/bypass 下出现；提案工具只在 plan 下出现，最后查状态。
        specs.push(list_spec());
        specs.push(site_list_spec());
        specs.push(metric_trend_spec());
        specs.push(security_findings_spec());
        specs.push(run_detail_spec());
        specs.push(container_inspect_spec());
        specs.push(container_logs_spec());
        specs.push(file_list_spec());
        specs.push(file_read_spec());
        specs.push(database_list_spec());
        specs.push(database_users_spec());
        specs.push(system_updates_spec());
        specs.push(host_environment_spec());
        if self.capabilities.can_execute_low_risk || self.capabilities.can_execute_dangerous {
            specs.push(run_spec(self.permission));
        }
        if self.capabilities.can_propose {
            specs.push(propose_spec());
        }
        specs.push(status_spec());
        self.push_mcp_specs(&mut specs);
        specs
    }

    async fn call_json(&self, name: &str, raw_args: &str) -> String {
        if !self.tool_allowed(name) {
            return json!({"ok": false, "tool": name, "error": "当前 Bot 的有效权限不允许此工具", "kind": "permission_denied"}).to_string();
        }
        if name.starts_with(MCP_TOOL_PREFIX) {
            return self.call_mcp_tool(name, raw_args).await;
        }
        match name {
            LIST_TOOL => match self.list(raw_args) {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            SITE_LIST_TOOL => match self.list_sites(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            METRIC_TREND_TOOL => match self.metric_trend(raw_args) {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            SECURITY_FINDINGS_TOOL => match self.security_findings(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            // 记录不存在是**查询的正常结果**，不是参数错误：kind 用 not_found，
            // 让模型知道该换 id 或改成不填，而不是去修参数形状。
            RUN_DETAIL_TOOL => match self.run_detail(raw_args) {
                Ok(Some(v)) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Ok(None) => not_found_envelope(name),
                Err(e) => error_envelope(name, &e),
            },
            CONTAINER_INSPECT_TOOL => match self.container_inspect(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            CONTAINER_LOGS_TOOL => match self.container_logs(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            FILE_LIST_TOOL => match self.file_list(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => file_error_envelope(name, &e),
            },
            FILE_READ_TOOL => match self.file_read(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => file_error_envelope(name, &e),
            },
            DATABASE_LIST_TOOL => match self.database_list(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            DATABASE_USERS_TOOL => match self.database_users(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            SYSTEM_UPDATES_TOOL => match self.system_updates(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            HOST_ENVIRONMENT_TOOL => match self.host_environment(raw_args).await {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            RUN_TOOL => match self.run_playbook(raw_args).await {
                Ok(v) => {
                    json!({ "ok": true, "tool": name, "artifact": v.0, "data": v.1 }).to_string()
                }
                Err(e) => error_envelope(name, &e),
            },
            PROPOSE_TOOL => match self.propose(raw_args).await {
                Ok(v) => {
                    json!({ "ok": true, "tool": name, "artifact": v.0, "data": v.1 }).to_string()
                }
                Err(e) => error_envelope(name, &e),
            },
            STATUS_TOOL => match self.status(raw_args) {
                Ok(v) => json!({ "ok": true, "tool": name, "data": v }).to_string(),
                Err(e) => error_envelope(name, &e),
            },
            other => self.system.call_json(other, raw_args).await,
        }
    }
}

fn redact_params_secret_shapes(params: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    params
        .iter()
        .map(|(key, value)| (key.clone(), redact_text_secret_shapes(value)))
        .collect()
}

fn error_envelope(tool: &str, e: &ToolError) -> String {
    json!({
        "ok": false,
        "tool": tool,
        "error": e.to_string(),
        "kind": e.kind(),
        "hint": e.hint(),
    })
    .to_string()
}

/// `DockerError` → 工具错误。没装与 daemon 连不上都是 `unavailable`
/// （工具层面「这台机器做不了」），名字不存在是参数问题，其余是内部错误。
///
/// **原始 stderr 一律不进工具结果**：CLI 的报错里可能带宿主 socket / 数据目录
/// 路径，模型不需要这些，只需要知道「失败了这个动作行不通」。原文只进面板日志。
fn docker_tool_error(err: DockerError) -> ToolError {
    match err {
        DockerError::NotInstalled => ToolError::Unavailable("这台机器没有安装 Docker".into()),
        DockerError::DaemonUnavailable(_) => {
            ToolError::Unavailable("Docker daemon 无法连接，容器状态暂时不可查".into())
        }
        DockerError::NotFound(_) => {
            ToolError::BadArgs("该容器不存在，先用 docker_ps 确认名字".into())
        }
        DockerError::Timeout => ToolError::Unavailable("Docker 响应超时".into()),
        other => {
            tracing::warn!(error = %other, "容器工具调用失败");
            ToolError::Internal("docker 调用失败，详情已记入面板日志".into())
        }
    }
}

/// 数据库只读工具的错误映射。「连接不存在 / 连不上 / 认证失败」在工具层面
/// 都是 `unavailable`：模型应该回答「这台机器上看不到库」，而不是换参数重试。
/// 原始 stderr 不进工具结果（可能带宿主 socket / 路径），只进面板日志。
fn db_tool_error(err: DbAdminError) -> ToolError {
    match err {
        DbAdminError::Auth(_) => ToolError::Unavailable(
            "数据库认证失败：连接凭证不对，建议用户去数据库页更新口令".to_string(),
        ),
        DbAdminError::Unavailable(_) => {
            ToolError::Unavailable("数据库不可用：服务没启动或连不上".into())
        }
        DbAdminError::NotFound(msg) => ToolError::BadArgs(format!("数据库对象不存在：{msg}")),
        DbAdminError::Invalid(msg) => ToolError::BadArgs(msg),
        other => {
            tracing::warn!(error = %other, "数据库工具调用失败");
            ToolError::Internal("数据库调用失败，详情已记入面板日志".into())
        }
    }
}

fn not_found_envelope(tool: &str) -> String {
    json!({
        "ok": false,
        "tool": tool,
        "error": "没有这条执行记录：指定的 run_id 不存在，或者还没有任何执行记录",
        "kind": "not_found",
        "hint": "用 playbook_status 查看实际存在的 run_id；问「刚才那次」时不要传 run_id，缺省会取最近一次。",
    })
    .to_string()
}

/// 文件工具的错误。`kind` 直接进结果信封：`forbidden` / `secret` /
/// `unsupported` 是 Agent 侧特有的分支，`ToolError` 的词表里没有它们。
/// 文案沿用 `zaobot_files` 的中文 Display，禁区与凭据的文案不在这里另写一份。
#[derive(Debug)]
struct FileToolError {
    kind: &'static str,
    error: String,
    hint: Option<String>,
}

impl FileToolError {
    fn from_tool(e: ToolError) -> Self {
        Self {
            kind: e.kind(),
            error: e.to_string(),
            hint: e.hint(),
        }
    }

    /// 二进制与非 UTF-8 统一成 `unsupported` + 同一句话：模型不需要区分
    /// 「是 NUL 还是坏编码」，它只需要知道这不属于文本读取的适用范围。
    fn from_file(e: FileError) -> Self {
        match &e {
            FileError::Binary(_) | FileError::BadEncoding(_) => Self {
                kind: "unsupported",
                error: "这不是 UTF-8 文本文件".into(),
                hint: Some("二进制与非 UTF-8 文件不能按文本读取；换成日志/配置文件，或让用户在文件页打开。".into()),
            },
            FileError::Forbidden(msg) => Self {
                kind: "forbidden",
                error: msg.to_string(),
                hint: Some("该路径对 Bot 不可见；换路径形态也不会通过，不要重试。".into()),
            },
            FileError::Secret(msg) => Self {
                kind: "secret",
                error: msg.to_string(),
                hint: Some("凭据类文件不会被读取，也没有开关可以绕开；需要时请让用户在文件页自己打开。".into()),
            },
            FileError::NotFound(_) => Self {
                kind: "not_found",
                error: e.to_string(),
                hint: Some("路径不存在；先用 file_list 确认目录与文件名。".into()),
            },
            FileError::TooLarge { .. } => Self {
                kind: "too_large",
                error: e.to_string(),
                hint: Some("文件超过单次读取上限；让用户用文件页或日志页查看，不要反复重试。".into()),
            },
            FileError::Conflict { .. } => Self {
                kind: "conflict",
                error: e.to_string(),
                hint: None,
            },
            FileError::Io(_) => Self {
                kind: "io",
                error: e.to_string(),
                hint: Some("读文件失败；可能是权限或路径问题，先确认路径与权限。".into()),
            },
            FileError::Command { .. } => Self {
                kind: "command_failed",
                error: e.to_string(),
                hint: None,
            },
            FileError::Unavailable(msg) => Self {
                kind: "unavailable",
                error: msg.to_string(),
                hint: Some("这台机器缺少该能力；换一种方式查看，或说明缺少什么。".into()),
            },
        }
    }
}

fn join_error(e: tokio::task::JoinError) -> FileToolError {
    tracing::warn!(error = %e, "文件工具的阻塞任务失败");
    FileToolError {
        kind: "internal",
        error: "文件操作没能完成（内部错误）".into(),
        hint: None,
    }
}

fn file_error_envelope(tool: &str, e: &FileToolError) -> String {
    json!({
        "ok": false,
        "tool": tool,
        "error": e.error,
        "kind": e.kind,
        "hint": e.hint,
    })
    .to_string()
}

impl AgentTools {
    /// 写一条 `mcp_tool_call` 审计。detail 只含 Bot、连接器、工具与结果状态；
    /// 参数、凭据与结果内容一律不进审计。
    fn mcp_call_audit(&self, connector_id: &str, tool: &str, ok: bool) {
        let bot = self.bot_id.as_deref().unwrap_or("none");
        let detail = format!("bot={bot} connector={connector_id} tool={tool} ok={ok}");
        if let Err(e) = self.db.audit(
            None,
            Some(&self.username),
            None,
            "mcp_tool_call",
            Some(&detail),
        ) {
            tracing::warn!(error = %e, "MCP 工具调用审计写入失败");
        }
    }

    /// 连接器侧失败的错误信封 + 审计（ok=false）。
    fn mcp_connector_error(&self, name: &str, connector_id: &str, message: &str) -> String {
        self.mcp_call_audit(connector_id, name, false);
        json!({
            "ok": false,
            "tool": name,
            "error": message,
            "kind": "connector_error",
        })
        .to_string()
    }

    /// 写/未知工具的一次审批审计。detail 只有 Bot、连接器、工具与决定，
    /// 不含参数。
    fn mcp_approval_audit(&self, connector_id: &str, tool: &str, decision: &str) {
        let bot = self.bot_id.as_deref().unwrap_or("none");
        let detail = format!("bot={bot} connector={connector_id} tool={tool} decision={decision}");
        if let Err(e) = self.db.audit(
            None,
            Some(&self.username),
            None,
            "mcp_tool_approval",
            Some(&detail),
        ) {
            tracing::warn!(error = %e, "MCP 工具审批审计写入失败");
        }
    }

    /// 执行一次动态 MCP 工具。门控由 `list_mcp_tools_for_bot` 保证；
    /// 只读工具直接执行，写/未知风险工具在调用前必须得到用户逐次批准
    /// （`bypass` 也不例外）。失败只回错误信封，不重试，也不影响其它工具。
    async fn call_mcp_tool(&self, name: &str, raw_args: &str) -> String {
        let denied = || {
            json!({"ok": false, "tool": name, "error": "当前 Bot 的有效权限不允许此工具", "kind": "permission_denied"}).to_string()
        };
        // 调用前复核：规格列表可能已经过期（grant 撤销 / 连接器停用）。
        let Some(tool) = self.mcp_authorized_tool(name) else {
            return denied();
        };
        let Some(owner_id) = self.mcp_owner_id else {
            return denied();
        };
        let Some(key) = self.mcp_key.clone() else {
            return json!({"ok": false, "tool": name, "error": "MCP 连接器不可用", "kind": "connector_error"}).to_string();
        };
        let connector = match self.db.get_mcp_connector(owner_id, &tool.connector_id) {
            Ok(Some(row)) => row,
            Ok(None) => return denied(),
            Err(e) => {
                tracing::warn!(error = %e, "读取 MCP 连接器失败");
                return json!({"ok": false, "tool": name, "error": "MCP 连接器不可用", "kind": "connector_error"}).to_string();
            }
        };
        // 与列表门控一致：停用或掉线的连接器一律拒绝，即使工具行还在。
        if !connector.enabled || connector.status != "connected" {
            return denied();
        }
        let endpoint = match validate_endpoint(&connector.endpoint) {
            Ok(url) => url,
            Err(message) => return self.mcp_connector_error(name, &tool.connector_id, &message),
        };
        let auth = match decrypt_auth(
            &key,
            &connector.auth_mode,
            connector.credential_enc.as_deref(),
        ) {
            Ok(auth) => auth,
            Err(error) => {
                return self.mcp_connector_error(name, &tool.connector_id, &error.safe_message());
            }
        };
        // 参数必须是 JSON object；错误信封不回显原文（不把参数带进日志/审计，
        // 也不让模型从错误回显里读到自己的参数）。
        let args: Value = match serde_json::from_str(raw_args.trim()) {
            Ok(value @ Value::Object(_)) => value,
            _ => {
                return json!({"ok": false, "tool": name, "error": "参数必须是 JSON object", "kind": "bad_args"}).to_string();
            }
        };
        // 写/未知风险工具逐次审批。审批发生在建立连接与真正调用之前：
        // 拒绝时连接器收不到任何请求。没有 broker 的路径（例如全局工具目录）
        // 一律按拒绝处理。
        if tool.read_only != Some(true) {
            let args_preview = mcp_args_preview(&args);
            let approved = match &self.approval_broker {
                Some(broker) => {
                    broker.request(&tool, name, &args_preview).await == ApprovalOutcome::Approved
                }
                None => false,
            };
            if approved {
                self.mcp_approval_audit(&tool.connector_id, name, "approved");
            } else {
                self.mcp_approval_audit(&tool.connector_id, name, "denied");
                return json!({
                    "ok": false,
                    "tool": name,
                    "error": "用户未批准这次工具调用",
                    "kind": "approval_denied",
                })
                .to_string();
            }
        }
        let client = match McpClient::new(endpoint, auth).await {
            Ok(client) => {
                // 会话路由头：独立 Playwright worker 按 Bot 隔离浏览器上下文；
                // 其他 MCP 服务忽略即可。头值不进日志、审计或错误文案。
                let bot = self.bot_id.as_deref().unwrap_or("default");
                let value = HeaderValue::from_str(bot)
                    .unwrap_or_else(|_| HeaderValue::from_static("default"));
                client.with_extra_header(HeaderName::from_static("x-zao-bot"), value)
            }
            Err(error) => {
                return self.mcp_connector_error(name, &tool.connector_id, &error.safe_message());
            }
        };
        match client.call(&tool.tool_name, args).await {
            Ok((value, false)) => {
                self.mcp_call_audit(&tool.connector_id, name, true);
                json!({ "ok": true, "tool": name, "data": value }).to_string()
            }
            Ok((value, true)) => {
                self.mcp_call_audit(&tool.connector_id, name, false);
                json!({
                    "ok": false,
                    "tool": name,
                    "error": "连接器工具返回错误",
                    "kind": "tool_error",
                    "data": value,
                })
                .to_string()
            }
            Err(error) => {
                self.mcp_call_audit(&tool.connector_id, name, false);
                json!({
                    "ok": false,
                    "tool": name,
                    "error": error.safe_message(),
                    "kind": "connector_error",
                })
                .to_string()
            }
        }
    }

    /// 两个容器工具共用的客户端。每次调用先 `docker --version` 探测，
    /// 没装时直接给 `unavailable`，不让模型猜「是不是名字写错了」。
    ///
    /// 这里不复用 `AppState::docker` 的探测缓存：`AgentTools` 拿不到
    /// `AppState`，而工具调用本来就不在首屏路径上；多一次 CLI 探测换来
    /// 构造函数签名不变（M14-03 不碰 routes_agent）。
    async fn docker(&self) -> Result<Arc<DockerClient>, ToolError> {
        DockerClient::detect(self.system.ctx().runner.clone())
            .await
            .map(Arc::new)
            .map_err(docker_tool_error)
    }

    /// 只读：宿主机待升级系统包与重启状态（复用 30 分钟单飞缓存）。
    async fn system_updates(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: SystemUpdatesArgs = zaobot_tools::parse_args(raw_args)?;
        Ok(self
            .updates_cache
            .get_or_probe(
                self.system.ctx().runner.clone(),
                &self.sys_root,
                args.refresh,
            )
            .await)
    }

    /// 只读：宿主机发行版、SELinux 与已探测组件摘要。
    async fn host_environment(&self, raw_args: &str) -> Result<Value, ToolError> {
        let _args: EmptyArgs = zaobot_tools::parse_args(raw_args)?;
        let sys = zaobot_discover::system::probe().await;
        let manager = crate::system_updates::detect_update_manager(&self.sys_root).as_str();
        let components: Vec<Value> = if let Some(inv_lock) = &self.inventory {
            let guard = inv_lock.read().await;
            guard
                .as_ref()
                .map(|inv| {
                    inv.components
                        .iter()
                        .map(|c| {
                            json!({
                                "kind": c.kind,
                                "label": c.label,
                                "present": c.present,
                                "running": c.running,
                                "version": c.version,
                                "managed": c.managed,
                                "config_root": c.config_root,
                                "summary": c.summary,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Ok(json!({
            "hostname": sys.hostname,
            "distro": sys.distro,
            "distro_family": sys.distro_family,
            "package_manager": manager,
            "selinux": {
                "mode": sys.selinux.as_str(),
                "label": sys.selinux.label_zh(),
            },
            "kernel": sys.kernel,
            "init": sys.init,
            "components": components,
        }))
    }

    /// 只读：容器详情。`ContainerDetail` 只有 `env_count`，环境变量的值
    /// 永远不离开 `zaobot-docker`。
    async fn container_inspect(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: ContainerInspectArgs = zaobot_tools::parse_args(raw_args)?;
        let name = ContainerName::parse(&args.name)
            .map_err(|e| ToolError::BadArgs(format!("name：{e}")))?;
        let client = self.docker().await?;
        let detail = client.inspect(&name).await.map_err(docker_tool_error)?;
        serde_json::to_value(detail).map_err(|e| ToolError::Internal(e.to_string()))
    }

    /// 只读：容器日志快照。tail 夹在 1..=500；整体长度由 Agent 的
    /// `max_tool_result_chars` 再截断。
    async fn container_logs(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: ContainerLogsArgs = zaobot_tools::parse_args(raw_args)?;
        let name = ContainerName::parse(&args.name)
            .map_err(|e| ToolError::BadArgs(format!("name：{e}")))?;
        let tail = args.tail.clamp(1, 500);
        let client = self.docker().await?;
        let text = client.logs(&name, tail).await.map_err(docker_tool_error)?;
        Ok(json!({ "name": name.as_str(), "tail": tail, "text": text }))
    }

    /// 文件门面。数据目录不可用只影响文件工具，不影响容器、剧本等其它工具。
    fn file_system(&self) -> Result<Arc<FileSystem>, FileToolError> {
        self.files.clone().map_err(|e| FileToolError {
            kind: "unavailable",
            error: format!("文件工具不可用：{e}"),
            hint: Some("这是面板自身的数据目录问题，不要让用户去改工具参数".into()),
        })
    }

    /// 只读：列一层目录。禁区条目连名字都不出现（`list_dir` 的既有规则），
    /// 凭据类文件的名字照常出现——名字不是秘密。
    async fn file_list(&self, raw_args: &str) -> Result<Value, FileToolError> {
        let args: FileListArgs =
            zaobot_tools::parse_args(raw_args).map_err(FileToolError::from_tool)?;
        let limit = args.limit.clamp(1, FILE_LIST_LIMIT_MAX);
        let asked = args.path;
        let dir = PathBuf::from(&asked);
        let fs = self.file_system()?;
        let listing = tokio::task::spawn_blocking(move || fs.list_dir(&dir, limit))
            .await
            .map_err(join_error)?
            .map_err(FileToolError::from_file)?;

        let entries: Vec<Value> = listing
            .entries
            .iter()
            .map(|entry| {
                let mut item = json!({
                    "name": entry.name,
                    "kind": entry.kind.as_str(),
                    "size": entry.size,
                    // 八进制字符串比十进制数字好读，模型引用权限位不会错一位。
                    "mode": format!("{:04o}", entry.mode),
                    "mtime": entry.mtime,
                });
                if let Some(target) = &entry.link_target {
                    item["target"] = json!(target);
                }
                item
            })
            .collect();

        Ok(json!({
            "path": asked,
            "limit": limit,
            "total": listing.total,
            "count": entries.len(),
            "truncated": listing.truncated,
            "access": listing.access,
            "entries": entries,
        }))
    }

    /// 只读：读文本片段。**必须走 `read_text_for_agent`**——路径命中禁区/凭据
    /// 在打开文件之前就被拒；私钥内容检查在读出内容之后，但被拒的内容
    /// 不会进入工具结果、日志或审计。
    ///
    /// 行切片按 `str::lines()`：`\n` 切分，CRLF 的 `\r` 一并去掉，
    /// 末尾换行不额外产生空行。`offset` 越界返回空数组与正确的 `total_lines`。
    async fn file_read(&self, raw_args: &str) -> Result<Value, FileToolError> {
        let args: FileReadArgs =
            zaobot_tools::parse_args(raw_args).map_err(FileToolError::from_tool)?;
        let offset = args.offset.max(1);
        let max_lines = args.lines.clamp(1, FILE_READ_LINES_MAX);
        let asked = args.path;
        let path = PathBuf::from(&asked);
        let fs = self.file_system()?;
        // 与编辑器同一份 2 MB 上限：更大的文件请用日志页或让人在文件页打开。
        let text = tokio::task::spawn_blocking(move || {
            fs.read_text_for_agent(&path, zaobot_files::MAX_TEXT_BYTES)
        })
        .await
        .map_err(join_error)?
        .map_err(FileToolError::from_file)?;

        let total_lines = text.content.lines().count();
        let start = offset.saturating_sub(1);
        let mut lines: Vec<Value> = Vec::new();
        let mut chars = 0usize;
        let mut cut_mid_line = false;
        for (index, line) in text.content.lines().enumerate().skip(start) {
            if lines.len() >= max_lines || chars >= FILE_READ_CHARS_MAX {
                break;
            }
            let room = FILE_READ_CHARS_MAX - chars;
            let width = line.chars().count();
            let (piece, cut) = if width > room {
                (line.chars().take(room).collect::<String>(), true)
            } else {
                (line.to_string(), false)
            };
            chars += piece.chars().count();
            lines.push(json!({ "n": index + 1, "text": piece }));
            if cut {
                cut_mid_line = true;
                break;
            }
        }

        let returned = lines.len();
        // 最后一行在全文里的行号；没有返回任何行时用 offset-1。
        let last_line = if returned == 0 {
            offset.saturating_sub(1)
        } else {
            start + returned
        };
        let remaining_lines = total_lines.saturating_sub(last_line);
        // 行被截断或还有剩余行都算 truncated；两者都没有才是完整片段。
        let truncated = remaining_lines > 0 || cut_mid_line;
        // 行内截断没法靠 offset 续读，只有整行边界才给 next_offset。
        let next_offset = if remaining_lines > 0 && !cut_mid_line {
            Some(last_line + 1)
        } else {
            None
        };

        Ok(json!({
            "path": asked,
            "offset": offset,
            "lines": lines,
            "count": returned,
            "chars": chars,
            "total_lines": total_lines,
            "truncated": truncated,
            "remaining_lines": remaining_lines,
            "next_offset": next_offset,
            "cut_mid_line": cut_mid_line,
            "eol": text.eol.as_str(),
            "bom": text.bom,
            "size": text.size,
            "access": text.access,
        }))
    }

    /// 数据库只读工具的客户端。没有解析器（测试环境）时返回 unavailable，
    /// 而不是猜一个本机连接。`local` 缺省 MySQL：工具参数里没有 engine，
    /// 那属于「连接」本身的信息；有具体 engine 需求时用户会给 connection id。
    fn db_client(&self, connection: Option<&str>) -> Result<DbClient, ToolError> {
        let Some(resolver) = self.engine.db_resolver() else {
            return Err(ToolError::Unavailable(
                "数据库连接解析器未配置，数据库清单不可用".into(),
            ));
        };
        let id = connection
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("local");
        let engine = (id == "local").then_some(DbEngine::MySql);
        resolver.resolve(id, engine).map_err(ToolError::Unavailable)
    }

    /// 只读：库清单。最多 100 个；没有写分支。
    async fn database_list(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: DatabaseListArgs = zaobot_tools::parse_args(raw_args)?;
        let connection = args
            .connection
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("local");
        let client = self.db_client(Some(connection))?;
        let rows = client
            .list_databases(args.sizes)
            .await
            .map_err(db_tool_error)?;
        let total = rows.len();
        let items: Vec<Value> = rows
            .iter()
            .take(DB_LIST_MAX)
            .map(|d| match d.size_bytes {
                Some(bytes) => json!({ "name": d.name, "bytes": bytes }),
                None => json!({ "name": d.name }),
            })
            .collect();
        Ok(json!({
            "connection": connection,
            "engine": client.engine().as_str(),
            "sizes": args.sizes,
            "count": items.len(),
            "total": total,
            "truncated": total > DB_LIST_MAX,
            "note": "只读清单，不能执行 SQL；有执行权限时用 run_playbook 执行 db_create / db_drop。",
            "items": items,
        }))
    }

    /// 只读：用户清单。MySQL 带 host，PostgreSQL 带是否超级用户。
    async fn database_users(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: DatabaseUsersArgs = zaobot_tools::parse_args(raw_args)?;
        let connection = args
            .connection
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("local");
        let client = self.db_client(Some(connection))?;
        let rows = client.list_users().await.map_err(db_tool_error)?;
        let total = rows.len();
        let items: Vec<Value> = rows
            .iter()
            .take(DB_LIST_MAX)
            .map(|u| {
                let mut item = json!({ "name": u.name, "superuser": u.superuser });
                if let Some(host) = &u.host {
                    item["host"] = json!(host);
                }
                item
            })
            .collect();
        Ok(json!({
            "connection": connection,
            "engine": client.engine().as_str(),
            "count": items.len(),
            "total": total,
            "truncated": total > DB_LIST_MAX,
            "note": "只读清单，不能执行 SQL；有执行权限时用 run_playbook 执行 db_user_create / db_grant。",
            "items": items,
        }))
    }

    fn list(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: ListArgs = zaobot_tools::parse_args(raw_args)?;
        let mut books =
            zaobot_playbook::builtin::load().map_err(|e| ToolError::Internal(e.to_string()))?;
        for (_, yaml) in self
            .db
            .list_custom_playbooks()
            .map_err(|e| ToolError::Internal(e.to_string()))?
        {
            if let Ok(pb) = Playbook::from_yaml(&yaml) {
                books.push(pb);
            }
        }

        let items: Vec<Value> = books
            .iter()
            .filter(|p| args.category.as_ref().is_none_or(|c| &p.category == c))
            .map(|p| {
                json!({
                    "id": p.id,
                    "name": p.name,
                    "category": p.category,
                    "description": p.description,
                    "danger": p.danger,
                    "builtin": zaobot_playbook::builtin::is_builtin(&p.id),
                    "params": p.params.iter().map(|x| {
                        let mut item = param_metadata(x);
                        item["help"] = json!(x.help);
                        item
                    }).collect::<Vec<_>>(),
                })
            })
            .collect();

        let note = if self.permission.can_execute() {
            "需要执行时调用 run_playbook；先用 playbook_list 查准参数。"
        } else if self.permission.can_execute_low_risk() {
            "低风险剧本用 run_playbook 直接执行；危险 / 敏感 / 再认证剧本用 propose_playbook 生成提案。\
             先用 playbook_list 查准参数。"
        } else {
            "当前权限只有只读工具：不能执行剧本；给出计划或建议用户切换 Agent 权限。"
        };
        Ok(json!({
            "count": items.len(),
            "items": items,
            "permission": self.permission.as_str(),
            "note": note,
        }))
    }

    /// 只读：指标趋势。查询与降采样都走 `Db::metrics_since`，
    /// 这里只把结果再合并到最多 24 个点，避免把 168 个点塞进上下文。
    fn metric_trend(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: TrendArgs = zaobot_tools::parse_args(raw_args)?;
        let since = now_secs() - args.range.secs();
        let points = self
            .db
            .metrics_since(since, args.range.step_secs())
            .map_err(|e| ToolError::Internal(e.to_string()))?;
        Ok(trend_payload(args.range, args.metric, &points))
    }

    /// 只读：当前安全发现。走 `routes_security` 的 60 秒缓存——
    /// 路由与工具共用同一次扫描，不会因为问了 Agent 就重跑 `ss`/`ufw`。
    async fn security_findings(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: SecurityArgs = zaobot_tools::parse_args(raw_args)?;
        // 工具层拿不到 `AppState`，但它持有同一个 runner 与数据目录，
        // 因此命中 `/api/security` 用的同一个缓存键。
        let report = crate::routes_security::scan_cached_with(
            self.system.ctx().runner.clone(),
            &self.data_dir,
            false,
        )
        .await;
        Ok(security_payload(
            report.scanned_at,
            &report.findings,
            args.severity,
            args.limit.clamp(1, SECURITY_MAX_LIMIT),
        ))
    }

    /// 只读：一次执行的步骤明细。`Ok(None)` = 查无此记录。
    fn run_detail(&self, raw_args: &str) -> Result<Option<Value>, ToolError> {
        let args: RunDetailArgs = zaobot_tools::parse_args(raw_args)?;
        let rec = match args.run_id.as_deref() {
            Some(id) => self
                .db
                .get_run(id)
                .map_err(|e| ToolError::Internal(e.to_string()))?
                .filter(|r| self.bot_id.is_none() || r.bot_id == self.bot_id),
            // 缺省取最近一次：用户说「刚才那次」时不会报 id。
            None => {
                let runs = match &self.bot_id {
                    Some(bot_id) => self.db.list_runs_for_bot(1, None, bot_id),
                    None => self.db.list_runs_filtered(1, None),
                }
                .map_err(|e| ToolError::Internal(e.to_string()))?;
                runs.into_iter().next()
            }
        };
        Ok(rec.as_ref().map(run_detail_payload))
    }

    /// 只读：面板自建站点的概览。
    ///
    /// 给模型的是 `Site` 的**子集**：`config_path` / `bytes` / `modified_at` /
    /// `access_log` / `error_log` 对它没有决策价值，列出来只是多烧 token。
    ///
    /// 目录不存在不是错误：还没纳管过站点就是这个状态，模型该回答「面板里还没有站」，
    /// 而不是把它当成工具坏了、换个参数重试一次。
    async fn list_sites(&self, raw_args: &str) -> Result<Value, ToolError> {
        let _: EmptyArgs = zaobot_tools::parse_args(raw_args)?;
        // 与 routes_site 同一个入口：{data_dir}/nginx，scan 内部自己 join 子目录
        let idx = zaobot_sites::scan(self.data_dir.join("nginx")).await;

        let items: Vec<Value> = idx
            .sites
            .iter()
            .map(|s| {
                json!({
                    "domain": s.domain,
                    "enabled": s.enabled,
                    "root": s.root,
                    "listen": s.listen,
                    "server_names": s.server_names,
                })
            })
            .collect();

        Ok(json!({
            "root": idx.root,
            "count": items.len(),
            "note": "宿主原有的站点不在这个列表里，它们归宿主管理。",
            "items": items,
        }))
    }

    /// 返回 (artifact, data)
    /// 直接执行一个剧本（`run_playbook`）。权限检查在参数解析之后、任何动作之前：
    /// `plan` 只放行非危险、无敏感参数、无需再认证的剧本；
    /// `bypass` 全部放行。plan 被拒时提示改用提案或切换权限。
    ///
    /// 执行与网页手动执行共用 `run_gate`，并写 `playbook_runs` 与 `playbook_run` 审计。
    /// 步骤报告走 `Engine` 的清洗；工具结果只回摘要，完整报告留在 run 记录里。
    async fn run_playbook(&self, raw_args: &str) -> Result<(String, Value), ToolError> {
        if !self.permission.can_execute_low_risk() {
            return Err(ToolError::PermissionDenied(
                "当前 Bot 权限模式不允许执行剧本；让用户切到「标准」或「高信任」".into(),
            ));
        }
        let args: RunArgs = zaobot_tools::parse_args(raw_args)?;
        if args.reason.chars().count() > 500 {
            return Err(ToolError::BadArgs("reason 太长（上限 500 字）".into()));
        }
        crate::routes_bots::validate_agent_text(&args.reason, 500, false)?;
        let pb = load_playbook(&self.db, &args.playbook_id)?;

        // Bot ceilings never replace the human's fresh reauthentication.
        if pb.requires_reauth() {
            return Err(ToolError::PermissionDenied(
                "该剧本需要人类当前密码再认证，Bot 不能直接执行；请生成提案由人批准".into(),
            ));
        }
        let dangerous = pb.danger;
        if dangerous {
            if !self.capabilities.can_execute_dangerous {
                return Err(ToolError::PermissionDenied("Bot 未获准执行危险剧本".into()));
            }
        } else if !self.capabilities.can_execute_low_risk {
            return Err(ToolError::PermissionDenied(
                "Bot 未获准执行低风险剧本".into(),
            ));
        }
        if (pb.has_secret_params() || !pb.sensitive_names().is_empty())
            && !self.capabilities.can_execute_dangerous
        {
            return Err(ToolError::PermissionDenied(
                "该剧本需要敏感参数，Bot 未获准执行".into(),
            ));
        }

        // 与手动执行同一把锁：Agent 不能和网页同时跑两个剧本。
        let _gate = self.run_gate.clone().lock_owned().await;

        let run_id = format!("r_{}", &zaobot_core::auth::generate_token()[..16]);
        let stored_params = redact_params_secret_shapes(&pb.redact_params(&args.params));
        let record = RunRecord {
            id: run_id.clone(),
            playbook_id: pb.id.clone(),
            playbook_name: pb.name.clone(),
            status: "running".into(),
            dry_run: false,
            trigger: "agent".into(),
            started_at: now_secs(),
            finished_at: None,
            username: self.username.clone(),
            params: serde_json::to_string(&stored_params).unwrap_or_else(|_| "{}".into()),
            report: "[]".into(),
            acked_at: None,
            bot_id: self.bot_id.clone(),
        };
        self.db
            .insert_run(&record)
            .map_err(|e| ToolError::Internal(format!("写执行记录失败：{e}")))?;

        let redactor = Redactor::for_playbook(&pb, &args.params);
        let run_result = match &self.cancel_token {
            Some(token) => {
                let ctl = zaobot_playbook::RunCtl {
                    observer: None,
                    cancel: token.clone(),
                };
                self.engine
                    .run_with(&pb, args.params.clone(), false, &ctl)
                    .await
            }
            None => self.engine.run(&pb, args.params.clone(), false).await,
        };
        let (status, report_value) = match run_result {
            Ok(result) => {
                let mut all = result.steps.clone();
                all.extend(result.rollbacks.clone());
                let mut report = serde_json::to_value(&all).unwrap_or(Value::Null);
                redact_report_secret_shapes(&mut report);
                (result.status.as_str().to_string(), report)
            }
            Err(e) => {
                let message =
                    crate::routes_bots::redact_secret_shapes(&redactor.redact_text(&e.to_string()));
                (
                    "failed".to_string(),
                    json!([{
                        "id": "-",
                        "name": "执行",
                        "action": "run",
                        "status": "failed",
                        "duration_ms": 0,
                        "text": "",
                        "deferred": false,
                        "error": message,
                    }]),
                )
            }
        };

        let report_json = serde_json::to_string(&report_value).unwrap_or_else(|_| "[]".into());
        if let Err(e) = self.db.finish_run(&run_id, &status, &report_json) {
            tracing::warn!(run_id = %run_id, error = %e, "Agent 执行记录收尾失败");
        }
        let param_text = args
            .params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        let detail = crate::routes_bots::redact_secret_shapes(&redactor.redact_text(&format!(
            "{} | {} | agent | dry=false | run={} | {} | reason={} | bot={}",
            pb.id,
            status,
            run_id,
            param_text,
            args.reason,
            self.bot_id.as_deref().unwrap_or("none")
        )));
        if let Err(e) = self.db.audit(
            None,
            Some(&self.username),
            None,
            "playbook_run",
            Some(&detail),
        ) {
            tracing::warn!(run_id = %run_id, error = %e, "Agent 执行审计写入失败");
        }

        let steps: Vec<Value> = report_value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|step| {
                        json!({
                            "id": step.get("id").cloned().unwrap_or(Value::Null),
                            "name": step.get("name").cloned().unwrap_or(Value::Null),
                            "status": step.get("status").cloned().unwrap_or(Value::Null),
                            "error": step.get("error").cloned().unwrap_or(Value::Null),
                            "text": step.get("text").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        Ok((
            format!("run:{run_id}"),
            json!({
                "run_id": run_id,
                "playbook_id": pb.id,
                "playbook_name": pb.name,
                "status": status,
                "steps": steps,
            }),
        ))
    }

    async fn propose(&self, raw_args: &str) -> Result<(String, Value), ToolError> {
        if !self.capabilities.can_propose {
            return Err(ToolError::PermissionDenied(
                "当前 Bot 未获准创建执行提案".into(),
            ));
        }
        let args: ProposeArgs = zaobot_tools::parse_args(raw_args)?;

        if args.reason.trim().is_empty() {
            return Err(ToolError::BadArgs(
                "reason 不能为空：批准的人要靠它判断该不该点".into(),
            ));
        }
        if args.reason.chars().count() > 500 {
            return Err(ToolError::BadArgs("reason 太长（上限 500 字）".into()));
        }

        crate::routes_bots::validate_agent_text(&args.reason, 500, false)?;
        let pb = load_playbook(&self.db, &args.playbook_id)?;

        // M17-02：口令参数（`kind: secret`）单独一条更具体的拒绝。必须先于
        // 通用的敏感检查——`kind: secret` 也出现在 `sensitive_names()` 里，
        // 否则模型只会得到「敏感参数」而不知道去「数据库」页。
        if pb.has_secret_params() {
            let detail = format!(
                "{} | secret_params_rejected | bot={}",
                pb.id,
                self.bot_id.as_deref().unwrap_or("none")
            );
            if let Err(e) = self.db.audit(
                None,
                Some(&self.username),
                None,
                "draft_rejected",
                Some(&detail),
            ) {
                tracing::warn!(error = %e, "草稿拒绝审计写入失败");
            }
            return Err(ToolError::BadArgs(SECRET_PROPOSAL_REJECTED.into()));
        }

        // B-08：剧本只要有任一 `sensitive: true` 参数就拒绝（内置与自定义一视同仁）。
        // 检查必须放在预演**之前**：预演会渲染敏感值，失败原因还可能原样带回工具结果，
        // 那等于让口令经过模型上下文。这里也绝不落草稿。
        if !pb.sensitive_names().is_empty() {
            let detail = format!(
                "{} | sensitive_params_rejected | bot={}",
                pb.id,
                self.bot_id.as_deref().unwrap_or("none")
            );
            if let Err(e) = self.db.audit(
                None,
                Some(&self.username),
                None,
                "draft_rejected",
                Some(&detail),
            ) {
                tracing::warn!(error = %e, "草稿拒绝审计写入失败");
            }
            return Err(ToolError::BadArgs(SENSITIVE_PROPOSAL_REJECTED.into()));
        }

        // 先预演。预演失败就把失败原因原样还给模型——它会自己改参数再试，
        // 比让它提交一个注定失败的提案要好得多。
        let dry = self
            .engine
            .run(&pb, args.params.clone(), true)
            .await
            .map_err(|e| {
                ToolError::BadArgs(crate::routes_bots::redact_secret_shapes(&e.to_string()))
            })?;

        if dry.status == RunStatus::Failed {
            let reason = dry
                .steps
                .iter()
                .find(|s| s.status == "failed")
                .map(|s| {
                    format!(
                        "第 {} 步：{}",
                        s.name,
                        crate::routes_bots::redact_secret_shapes(
                            s.error.as_deref().unwrap_or_default()
                        )
                    )
                })
                .unwrap_or_else(|| "预演失败".into());
            return Err(ToolError::BadArgs(format!(
                "预演没通过，提案未创建。{reason}"
            )));
        }

        let id = format!("dr_{}", &zaobot_core::auth::generate_token()[..16]);
        // 落库前清洗是防御纵深：即使将来允许人工建草稿，或有旧路径绕过上面的拒绝，
        // `playbook_drafts` 里也不会出现敏感值。报告叶子串与响应 plan 用同一个清洗结果。
        let draft = build_draft(
            &pb,
            &args.params,
            &dry.steps,
            &args.reason,
            &self.username,
            id,
        );
        let mut draft = draft;
        draft.bot_id = self.bot_id.clone();
        self.db
            .insert_draft(&draft)
            .map_err(|e| ToolError::Internal(e.to_string()))?;

        // 创建审计只记剧本与草稿 id，不含 params——将来的字段变化也不会带出口令。
        let created_detail = format!(
            "{} | draft={} | bot={}",
            pb.id,
            draft.id,
            self.bot_id.as_deref().unwrap_or("none")
        );
        if let Err(e) = self.db.audit(
            None,
            Some(&self.username),
            None,
            "draft_created",
            Some(&created_detail),
        ) {
            tracing::warn!(error = %e, "草稿创建审计写入失败");
        }

        let stored_params: Value = serde_json::from_str(&draft.params).unwrap_or(Value::Null);
        let dry_report: Value = serde_json::from_str(&draft.dry_report).unwrap_or(Value::Null);
        let plan = plan_from_report(&dry_report);

        Ok((
            format!("draft:{}", draft.id),
            json!({
                "draft_id": draft.id,
                "playbook_id": pb.id,
                "playbook_name": pb.name,
                "params": stored_params,
                "plan": plan,
                "expires_in_secs": DraftRecord::TTL_SECS,
                "next": "提案已生成，等人在「剧本」页批准。你不能自己执行，也不要声称已经执行。",
            }),
        ))
    }

    fn status(&self, raw_args: &str) -> Result<Value, ToolError> {
        let args: StatusArgs = zaobot_tools::parse_args(raw_args)?;
        // 过滤交给 SQL：先取最近 20 条再按剧本筛，冷门剧本会被截成空，
        // 模型就会得到「没有执行记录」这个错误事实。
        let runs = match &self.bot_id {
            Some(bot_id) => self
                .db
                .list_runs_for_bot(10, args.playbook_id.as_deref(), bot_id),
            None => self.db.list_runs_filtered(10, args.playbook_id.as_deref()),
        }
        .map_err(|e| ToolError::Internal(e.to_string()))?;

        let items: Vec<Value> = runs
            .iter()
            .map(|r| {
                let report: Value = serde_json::from_str(&r.report).unwrap_or(Value::Null);
                let failed = report
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter(|s| s.get("status").and_then(Value::as_str) == Some("failed"))
                            .count()
                    })
                    .unwrap_or(0);
                json!({
                    "run_id": r.id,
                    "playbook_id": r.playbook_id,
                    "playbook_name": r.playbook_name,
                    "status": r.status,
                    "dry_run": r.dry_run,
                    "started_at": r.started_at,
                    "finished_at": r.finished_at,
                    "failed_steps": failed,
                })
            })
            .collect();

        let pending = self
            .db
            .list_drafts_for_bot(Some("draft"), 50, self.bot_id.as_deref().unwrap_or(""))
            .map(|v| v.len())
            .unwrap_or(0);

        Ok(json!({
            "pending_drafts": pending,
            "note": if pending > 0 {
                "有提案等待人工批准；批准前不要说「已经做了」"
            } else {
                "没有待批准提案"
            },
            "items": items,
        }))
    }
}

const TREND_NOTE: &str = "v 的语义随 metric 变化：cpu / mem / disk 是百分比（0-100），\
     load 是 1 分钟平均负载（不是百分比）。summary.max：cpu 取桶内峰值，其余取范围内最大 v。\
     points 已合并到最多 24 个，ts 是这一桶第一个采样点的时间。";

fn metric_value(p: &MetricPoint, metric: MetricName) -> f32 {
    match metric {
        MetricName::Cpu => p.cpu,
        MetricName::Mem => p.mem,
        MetricName::Disk => p.disk,
        MetricName::Load => p.load1,
    }
}

fn round1(v: f32) -> f64 {
    (v as f64 * 10.0).round() / 10.0
}

/// 把已有的降采样点等分成最多 24 组。按**点数等分**而不是按时间窗：
/// 查询已经按 range 对齐了 step，每点覆盖的时间相等；等分不会因为边界
/// 取整多出第 25 个桶，也不会出现空桶。代价是每组的实际时间宽度可能差 1 个 step。
fn merge_trend(points: &[MetricPoint], vals: &[f32]) -> Vec<(i64, f32)> {
    let n = points.len();
    if n == 0 {
        return Vec::new();
    }
    let groups = n.min(TREND_MAX_POINTS);
    (0..groups)
        .map(|i| {
            let start = i * n / groups;
            let end = (i + 1) * n / groups;
            let slice = &vals[start..end];
            let avg = slice.iter().sum::<f32>() / slice.len() as f32;
            (points[start].ts, avg)
        })
        .collect()
}

fn trend_payload(range: RangeParam, metric: MetricName, points: &[MetricPoint]) -> Value {
    let count = points.len();
    if count == 0 {
        return json!({
            "range": range.name(),
            "count": 0,
            "summary": { "avg": 0.0, "max": 0.0 },
            "points": [],
            "note": "该范围内还没有采样数据",
        });
    }

    let vals: Vec<f32> = points.iter().map(|p| metric_value(p, metric)).collect();
    let avg = vals.iter().sum::<f32>() / count as f32;
    let max = match metric {
        // cpu 的峰值必须来自桶内 `cpu_max`：用平均值的最大者会低估尖峰。
        MetricName::Cpu => points.iter().map(|p| p.cpu_max).fold(f32::MIN, f32::max),
        _ => vals.iter().copied().fold(f32::MIN, f32::max),
    };
    let merged = merge_trend(points, &vals);
    let out: Vec<Value> = merged
        .iter()
        .map(|(ts, v)| json!({ "ts": ts, "v": round1(*v) }))
        .collect();

    json!({
        "range": range.name(),
        "count": count,
        "summary": { "avg": round1(avg), "max": round1(max) },
        "points": out,
        "note": TREND_NOTE,
    })
}

fn severity_rank(s: Severity) -> u8 {
    match s {
        Severity::High => 0,
        Severity::Medium => 1,
        Severity::Low => 2,
        Severity::Info => 3,
    }
}

/// counts 永远从**全量** findings 算，`limit` 只截 findings 列表。
/// 两份数字口径不同必须写清楚（schema 里也写了），否则模型会把
/// 「counts.high=5，findings 里只有 2 条」当成工具坏了。
fn security_payload(
    scanned_at: i64,
    items: &[Finding],
    severity: SeverityFilter,
    limit: usize,
) -> Value {
    let n = |s: Severity| items.iter().filter(|f| f.severity == s).count();
    let counts = json!({
        "high": n(Severity::High),
        "medium": n(Severity::Medium),
        "low": n(Severity::Low),
        "info": n(Severity::Info),
    });

    let mut picked: Vec<&Finding> = items
        .iter()
        .filter(|f| severity.accepts(f.severity))
        .collect();
    picked.sort_by(|a, b| {
        severity_rank(a.severity)
            .cmp(&severity_rank(b.severity))
            .then_with(|| a.id.cmp(b.id))
    });

    // evidence 是给人核实配置行的，进模型上下文只烧 token；advice 同理。
    let findings: Vec<Value> = picked
        .iter()
        .take(limit)
        .map(|f| {
            json!({
                "id": f.id,
                "severity": f.severity,
                "title": f.title,
                "detail": f.detail,
            })
        })
        .collect();

    json!({
        "scanned_at": scanned_at,
        "counts": counts,
        "findings": findings,
    })
}

fn is_rollback(v: &Value) -> bool {
    // 只认引擎给回滚记录的两个状态。不要用 `undo_` 前缀判断：
    // 用户自定义剧本的普通步骤 id 也可能恰好以它开头。
    matches!(
        v["status"].as_str().unwrap_or(""),
        "rolled_back" | "rollback_failed"
    )
}

/// 回滚记录的引擎状态是 `rolled_back` / `rollback_failed`；对模型统一成
/// ok / failed，与普通步骤的 status 词表一致，不用它多记一套枚举。
fn rollback_status(raw: &str) -> &str {
    match raw {
        "rolled_back" => "ok",
        "rollback_failed" => "failed",
        other => other,
    }
}

/// 步骤错误只给首行、最多 200 字符。原始 stdout/stderr 全文在 `text` 里，
/// 对「哪一步失败」这个问题没有额外信息，只会挤占上下文。
fn first_line_200(s: &str) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    line.chars().take(200).collect()
}

fn run_detail_payload(r: &RunRecord) -> Value {
    let report: Vec<Value> = serde_json::from_str(&r.report).unwrap_or_default();
    let step_items: Vec<&Value> = report.iter().filter(|v| !is_rollback(v)).collect();

    let mut by_id = BTreeMap::new();
    for (i, v) in step_items.iter().enumerate() {
        if let Some(id) = v["id"].as_str() {
            by_id.insert(id, i + 1);
        }
    }

    let mut steps = Vec::with_capacity(step_items.len());
    let mut first_failed: Option<(usize, String, Option<String>)> = None;
    for (i, v) in step_items.iter().enumerate() {
        let status = v["status"].as_str().unwrap_or("");
        let name = v["name"].as_str().unwrap_or("");
        let ms = v["duration_ms"].as_u64().unwrap_or(0);
        let error = v["error"].as_str().map(first_line_200);

        let mut item = json!({
            "index": i + 1,
            "name": name,
            "status": status,
            "ms": ms,
        });
        if let Some(e) = &error {
            item["error"] = json!(e);
        }
        if status == "failed" && first_failed.is_none() {
            first_failed = Some((i + 1, name.to_string(), error.clone()));
        }
        steps.push(item);
    }

    // 回滚的 index 指回它撤销的那个步骤；找不到原步骤（例如参数校验失败
    // 手写的报告）就退回落滚列表里的序号。
    let rollbacks: Vec<Value> = report
        .iter()
        .filter(|v| is_rollback(v))
        .enumerate()
        .map(|(pos, v)| {
            let raw_id = v["id"].as_str().unwrap_or("");
            let index = raw_id
                .strip_prefix("undo_")
                .and_then(|id| by_id.get(id).copied())
                .unwrap_or(pos + 1);
            json!({
                "index": index,
                "name": v["name"].as_str().unwrap_or(""),
                "status": rollback_status(v["status"].as_str().unwrap_or("")),
            })
        })
        .collect();

    let error = first_failed
        .as_ref()
        .and_then(|(_, name, err)| err.as_ref().map(|e| format!("{name}：{e}")));

    json!({
        "id": r.id,
        "playbook_id": r.playbook_id,
        "status": r.status,
        "dry_run": r.dry_run,
        "started_at": r.started_at,
        "username": r.username,
        "steps": steps,
        "rollbacks": rollbacks,
        "failed_step": first_failed.as_ref().map(|(i, _, _)| *i),
        "error": error,
    })
}

fn collect_leaf_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => {
            let s = s.trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_leaf_strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| collect_leaf_strings(v, out)),
        _ => {}
    }
}

/// 敏感值本身可能就是一段 JSON（`app_deploy.params`）。报告里可能只出现
/// 它内部的某个口令，因此叶子字符串也要参与清洗。
fn sensitive_secrets(pb: &Playbook, params: &BTreeMap<String, String>) -> Vec<String> {
    let mut secrets = pb.sensitive_values(params);
    let mut extra = Vec::new();
    for secret in &secrets {
        if let Ok(v) = serde_json::from_str::<Value>(secret) {
            collect_leaf_strings(&v, &mut extra);
        }
    }
    for leaf in extra {
        if !secrets.contains(&leaf) {
            secrets.push(leaf);
        }
    }
    secrets
}

/// 参数元数据的共享序列化（B-08 / M1）。
///
/// 敏感参数（`sensitive: true` 或 `kind: secret`）**不附带 `default`**：
/// 字段直接省略，不输出 `null`。Agent 的 `playbook_list` 与 MCP 的
/// `zaobot_playbooks_list` 共用这一条，避免两侧对「敏感默认值不外泄」的
/// 语义漂移。调用方按需追加自己的字段（`help` / `options`）。
pub(crate) fn param_metadata(p: &Param) -> Value {
    let sensitive = p.is_sensitive();
    let mut item = json!({
        "name": p.name,
        "label": p.label,
        "kind": p.kind,
        "required": p.required,
        "sensitive": sensitive,
    });
    if !sensitive && let Some(default) = &p.default {
        item["default"] = json!(default);
    }
    item
}

/// 从落库后的预演报告里取命令计划。响应里的 plan 与审核者看到的 dry_report
/// 来自同一份已清洗 JSON，不会出现「库里干净、工具结果带值」。
fn plan_from_report(report: &Value) -> Vec<String> {
    report
        .as_array()
        .map(|steps| {
            steps
                .iter()
                .flat_map(|s| {
                    s.get("plan")
                        .and_then(Value::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or(&[])
                })
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// 构造待落库的草稿：params 按剧本的敏感参数名替换为 `<redacted>`，
/// 预演报告的叶子字符串按实际敏感值清洗。这是 B-08 的落库侧防线。
fn build_draft(
    pb: &Playbook,
    params: &BTreeMap<String, String>,
    dry_steps: &[StepReport],
    reason: &str,
    username: &str,
    id: String,
) -> DraftRecord {
    let redactor = Redactor::with_names(sensitive_secrets(pb, params), pb.sensitive_names());
    let mut dry_value = serde_json::to_value(dry_steps).unwrap_or_else(|_| json!([]));
    redactor.redact_json(&mut dry_value);
    redact_report_secret_shapes(&mut dry_value);

    let stored = redact_params_secret_shapes(&redactor.redact_params(params));
    DraftRecord {
        id,
        playbook_id: pb.id.clone(),
        playbook_name: pb.name.clone(),
        title: reason.trim().chars().take(60).collect::<String>(),
        reason: reason.trim().to_string(),
        params: serde_json::to_string(&stored).unwrap_or_else(|_| "{}".into()),
        dry_report: serde_json::to_string(&dry_value).unwrap_or_else(|_| "[]".into()),
        status: "draft".into(),
        created_by: username.to_string(),
        created_at: now_secs(),
        decided_at: None,
        decided_by: None,
        run_id: None,
        bot_id: None,
    }
}

fn load_playbook(db: &Db, id: &str) -> Result<Playbook, ToolError> {
    if let Some(pb) = zaobot_playbook::builtin::get(id) {
        return Ok(pb);
    }
    let custom = db
        .list_custom_playbooks()
        .map_err(|e| ToolError::Internal(e.to_string()))?;
    let yaml = custom
        .into_iter()
        .find(|(pid, _)| pid == id)
        .map(|(_, y)| y)
        .ok_or_else(|| {
            ToolError::BadArgs(format!(
                "没有 id 为 `{id}` 的剧本；先用 playbook_list 查清可用剧本"
            ))
        })?;
    Playbook::from_yaml(&yaml).map_err(|e| ToolError::BadArgs(e.to_string()))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zaobot_tools::SystemRunner;

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    /// 每个 `tools()` 一个独立 data_dir：测试并行跑，共用目录会互相看见对方的站点。
    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-bot-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn tools_at(data_dir: PathBuf) -> AgentTools {
        tools_with_db(Db::open_memory().unwrap(), data_dir)
    }

    fn tools_with_db(db: Db, data_dir: PathBuf) -> AgentTools {
        tools_with_db_permission(db, data_dir, AgentPermission::Bypass)
    }

    fn tools_with_db_permission(
        db: Db,
        data_dir: PathBuf,
        permission: AgentPermission,
    ) -> AgentTools {
        let system = Arc::new(ToolRegistry::new(zaobot_tools::ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            Arc::new(SystemRunner::new()),
        )));
        AgentTools::new(
            system,
            db,
            Arc::new(Engine::new(Arc::new(SystemRunner::new()))),
            "admin",
            data_dir,
            permission,
            Arc::new(AsyncMutex::new(())),
        )
    }

    fn tools() -> AgentTools {
        tools_at(tmpdir("tools"))
    }

    #[test]
    fn specs_include_run_and_system_tools() {
        let specs = tools().specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        assert!(names.contains(&RUN_TOOL));
        assert!(
            names.contains(&PROPOSE_TOOL),
            "bypass 请求允许提案，Bot 上限可再收紧"
        );
        assert!(names.contains(&STATUS_TOOL));
        assert!(names.contains(&"system_overview"));
        assert!(names.contains(&LIST_TOOL));
        assert!(names.contains(&SITE_LIST_TOOL));
        assert!(names.contains(&METRIC_TREND_TOOL));
        assert!(names.contains(&SECURITY_FINDINGS_TOOL));
        assert!(names.contains(&RUN_DETAIL_TOOL));
        assert!(names.contains(&CONTAINER_INSPECT_TOOL));
        assert!(names.contains(&CONTAINER_LOGS_TOOL));
        assert!(names.contains(&FILE_LIST_TOOL));
        assert!(names.contains(&FILE_READ_TOOL));
        assert!(names.contains(&SYSTEM_UPDATES_TOOL));
        assert!(names.contains(&HOST_ENVIRONMENT_TOOL));
        assert_eq!(names.len(), 23, "7 个系统工具 + 16 个 Agent 工具");
    }

    /// 顺序是给模型看的：只读的排前面，执行在中间，查状态收尾。
    #[test]
    fn specs_order_puts_read_only_tools_before_run() {
        let specs = tools().specs();
        let pos = |name: &str| specs.iter().position(|s| s.name.as_ref() == name).unwrap();
        assert!(pos(LIST_TOOL) < pos(SITE_LIST_TOOL));
        assert!(pos(SITE_LIST_TOOL) < pos(METRIC_TREND_TOOL));
        assert!(pos(METRIC_TREND_TOOL) < pos(SECURITY_FINDINGS_TOOL));
        assert!(pos(SECURITY_FINDINGS_TOOL) < pos(RUN_DETAIL_TOOL));
        assert!(pos(RUN_DETAIL_TOOL) < pos(CONTAINER_INSPECT_TOOL));
        assert!(pos(CONTAINER_INSPECT_TOOL) < pos(CONTAINER_LOGS_TOOL));
        assert!(pos(CONTAINER_LOGS_TOOL) < pos(FILE_LIST_TOOL));
        assert!(pos(FILE_LIST_TOOL) < pos(FILE_READ_TOOL));
        assert!(pos(FILE_READ_TOOL) < pos(RUN_TOOL));
        assert!(pos(RUN_TOOL) < pos(STATUS_TOOL));
    }

    #[test]
    fn permission_controls_run_and_propose_tool_visibility() {
        for (permission, expect_run, expect_propose) in [
            (AgentPermission::Read, false, false),
            (AgentPermission::Plan, true, true),
            (AgentPermission::Bypass, true, true),
        ] {
            let t =
                tools_with_db_permission(Db::open_memory().unwrap(), tmpdir("perm"), permission);
            let specs = t.specs();
            let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
            assert_eq!(
                names.contains(&RUN_TOOL),
                expect_run,
                "run 可见性 {permission:?}"
            );
            assert_eq!(
                names.contains(&PROPOSE_TOOL),
                expect_propose,
                "propose 可见性 {permission:?}"
            );
        }
    }

    #[test]
    fn permission_helpers_match_documented_matrix() {
        for (permission, low_risk, full) in [
            (AgentPermission::Read, false, false),
            (AgentPermission::Plan, true, false),
            (AgentPermission::Bypass, true, true),
        ] {
            assert_eq!(
                permission.can_execute_low_risk(),
                low_risk,
                "{permission:?}"
            );
            assert_eq!(permission.can_execute(), full, "{permission:?}");
        }
    }

    #[tokio::test]
    async fn run_playbook_honors_permission_and_records_the_run() {
        let dir = tmpdir("agent-run");
        let db = Db::open_memory().unwrap();
        let yaml = format!(
            "id: agent_probe
name: Agent 探针
description: 只读目录检查
steps:
  - id: stat
    name: 检查目录
    action: dir_stat
    args:
      path: \"{}\"
",
            dir.display()
        );
        db.upsert_custom_playbook("agent_probe", &yaml).unwrap();

        // read 模式：没有执行权。
        let read = tools_with_db_permission(db.clone(), dir.clone(), AgentPermission::Read);
        let denied = call(
            &read,
            RUN_TOOL,
            r#"{"playbook_id":"agent_probe","params":{},"reason":"测试"}"#,
        )
        .await;
        assert_eq!(denied["ok"], false, "{denied}");
        assert_eq!(denied["kind"], "permission_denied", "{denied}");

        // plan 模式：危险剧本被拒。
        let plan = tools_with_db_permission(db.clone(), dir.clone(), AgentPermission::Plan);
        let denied = call(
            &plan,
            RUN_TOOL,
            r#"{"playbook_id":"runtime_docker","params":{},"reason":"测试"}"#,
        )
        .await;
        assert_eq!(denied["ok"], false, "{denied}");
        assert_eq!(denied["kind"], "permission_denied", "{denied}");

        // plan 模式：非危险剧本直接执行并留下执行记录。
        let out = call(
            &plan,
            RUN_TOOL,
            r#"{"playbook_id":"agent_probe","params":{},"reason":"测试"}"#,
        )
        .await;
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["data"]["status"], "ok", "{out}");
        assert!(
            out["artifact"].as_str().unwrap_or("").starts_with("run:"),
            "{out}"
        );
        let runs = db.list_runs(5).unwrap();
        assert_eq!(runs.len(), 1, "必须写一条执行记录");
        assert_eq!(runs[0].trigger, "agent");
        assert_eq!(runs[0].status, "ok");
        assert_eq!(runs[0].username, "admin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// plan 模式：低风险剧本直接执行；危险 / 再认证 / 口令剧本一律拒绝，
    /// 即使模型绕过工具清单直接调用 run_playbook 也一样。
    #[tokio::test]
    async fn plan_runs_low_risk_playbook_and_rejects_danger_reauth_and_secrets() {
        const SENTINEL: &str = "ZAOBOT-PLAN-REJECT-SENTINEL-5d2a";

        let dir = tmpdir("plan-run");
        let db = Db::open_memory().unwrap();
        let safe = format!(
            "id: plan_probe
name: Plan 探针
description: 只读目录检查
steps:
  - id: stat
    name: 检查目录
    action: dir_stat
    args:
      path: \"{}\"
",
            dir.display()
        );
        db.upsert_custom_playbook("plan_probe", &safe).unwrap();
        // `firewall_toggle` 是 ACTION_REAUTH：YAML 没写 danger / reauth 也必须拒绝。
        db.upsert_custom_playbook(
            "plan_reauth_probe",
            "id: plan_reauth_probe
name: Plan 再认证探针
params:
  - name: manager
    kind: string
steps:
  - id: toggle
    name: 切换防火墙
    action: firewall_toggle
    args:
      manager: \"{{ params.manager }}\"
      enable: \"false\"
",
        )
        .unwrap();

        let plan = tools_with_db_permission(db.clone(), dir.clone(), AgentPermission::Plan);

        // 低风险：直接执行，写运行记录与审计，不需要任何口令。
        let out = call(
            &plan,
            RUN_TOOL,
            r#"{"playbook_id":"plan_probe","params":{},"reason":"plan 低风险直执行"}"#,
        )
        .await;
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["data"]["status"], "ok", "{out}");
        assert!(
            out["artifact"].as_str().unwrap_or("").starts_with("run:"),
            "{out}"
        );
        let runs = db.list_runs(5).unwrap();
        assert_eq!(runs.len(), 1, "低风险执行必须写一条运行记录");
        assert_eq!(runs[0].trigger, "agent");
        assert_eq!(runs[0].status, "ok");
        assert_eq!(runs[0].username, "admin");
        assert!(
            db.recent_audit(20)
                .unwrap()
                .iter()
                .any(|a| a.action == "playbook_run"),
            "执行必须写审计"
        );

        // danger：site_delete / app_destroy 都被拒。
        for playbook in ["site_delete", "app_destroy"] {
            let out = call(
                &plan,
                RUN_TOOL,
                &json!({
                    "playbook_id": playbook,
                    "params": {},
                    "reason": "danger 直执行尝试"
                })
                .to_string(),
            )
            .await;
            assert_eq!(out["ok"], false, "{playbook}: {out}");
            assert_eq!(out["kind"], "permission_denied", "{playbook}: {out}");
            assert!(
                out["error"]
                    .as_str()
                    .unwrap()
                    .contains("人类当前密码再认证"),
                "{playbook}: {out}"
            );
        }

        // 再认证：动作级 `firewall_toggle`，剧本本身没有 danger 标记。
        let out = call(
            &plan,
            RUN_TOOL,
            r#"{"playbook_id":"plan_reauth_probe","params":{"manager":"ufw"},"reason":"reauth 直执行尝试"}"#,
        )
        .await;
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["kind"], "permission_denied", "{out}");
        assert!(
            out["error"]
                .as_str()
                .unwrap()
                .contains("人类当前密码再认证"),
            "{out}"
        );

        // 口令参数：db_user_create 在低风险模式被拒，口令不进入工具结果或审计。
        let out = call(
            &plan,
            RUN_TOOL,
            &json!({
                "playbook_id": "db_user_create",
                "params": { "user": "app", "password": SENTINEL },
                "reason": "口令直执行尝试"
            })
            .to_string(),
        )
        .await;
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["kind"], "permission_denied", "{out}");
        assert!(
            out["error"].as_str().unwrap().contains("Bot 未获准执行"),
            "{out}"
        );
        assert!(
            !out.to_string().contains(SENTINEL),
            "拒绝结果泄露口令：{out}"
        );
        for entry in db.recent_audit(20).unwrap() {
            assert!(
                !entry.detail.unwrap_or_default().contains(SENTINEL),
                "审计泄露口令"
            );
        }

        assert_eq!(
            db.list_runs(5).unwrap().len(),
            1,
            "被拒的调用不能写运行记录"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `site_list` 不接参数：schema 必须是空 object，模型不该被要求编参数。
    ///
    /// schemars 对零字段结构体不会输出 `properties` 键（`crates/tools` 的
    /// `system_overview` 也是如此，那边测试明确认可这种形状），所以这里断言
    /// 「没有必填项、没有可选项、拒收额外字段」，而不是死抠 JSON 文本。
    #[test]
    fn site_list_spec_has_empty_object_schema() {
        let spec = site_list_spec();
        assert_eq!(spec.schema["type"], "object");
        assert_eq!(spec.schema["additionalProperties"], false);
        assert!(
            spec.schema
                .get("properties")
                .is_none_or(|p| p.as_object().is_some_and(|o| o.is_empty())),
            "不该声明任何参数：{}",
            spec.schema
        );
        assert!(
            spec.schema
                .get("required")
                .is_none_or(|r| r.as_array().is_some_and(|a| a.is_empty())),
            "零参数工具不可能有必填项：{}",
            spec.schema
        );
    }

    /// 没纳管过站点：空目录是正常状态，不是错误。
    #[tokio::test]
    async fn site_list_on_empty_data_dir_is_ok_with_zero_count() {
        let dir = tmpdir("empty-sites");
        let t = tools_at(dir.clone());
        let out = t.call_json(SITE_LIST_TOOL, "{}").await;
        let v: Value = serde_json::from_str(&out).unwrap();

        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["count"], 0);
        assert!(v["data"]["items"].as_array().unwrap().is_empty());
        assert!(
            v["data"]["root"].as_str().unwrap().ends_with("nginx"),
            "拿不到目录也要给出预期路径：{v}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 造一个站点，确认只回子集：`config_path` 这类字段不该出现。
    #[tokio::test]
    async fn site_list_returns_only_useful_site_fields() {
        let dir = tmpdir("one-site");
        let avail = dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("a.example.com.conf"),
            "server {\n\
             \x20   listen 80;\n\
             \x20   listen [::]:80;\n\
             \x20   server_name a.example.com www.a.example.com;\n\
             \x20   root /var/www/a;\n\
             }\n",
        )
        .unwrap();

        let t = tools_at(dir.clone());
        let out = t.call_json(SITE_LIST_TOOL, "{}").await;
        let v: Value = serde_json::from_str(&out).unwrap();

        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["count"], 1);
        let item = &v["data"]["items"][0];
        assert_eq!(item["domain"], "a.example.com");
        assert_eq!(item["enabled"], false, "sites-enabled 里没有就是未启用");
        assert_eq!(item["root"], "/var/www/a");
        assert_eq!(item["listen"], json!(["80", "[::]:80"]));
        assert_eq!(
            item["server_names"],
            json!(["a.example.com", "www.a.example.com"])
        );
        for heavy in [
            "config_path",
            "bytes",
            "modified_at",
            "access_log",
            "error_log",
        ] {
            assert!(item.get(heavy).is_none(), "不该把 {heavy} 塞给模型");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 无参数工具收到多余字段要明确报错，让模型自己改回来。
    #[tokio::test]
    async fn site_list_rejects_unknown_args() {
        let t = tools();
        let out = t.call_json(SITE_LIST_TOOL, r#"{"domain":"a.com"}"#).await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(v["kind"], "bad_args");
    }

    #[tokio::test]
    async fn unknown_playbook_is_rejected_with_hint() {
        let t = tools();
        let out = t
            .call_json(PROPOSE_TOOL, r#"{"playbook_id":"nope","reason":"x"}"#)
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("playbook_list"));
    }

    #[tokio::test]
    async fn empty_reason_is_rejected() {
        let t = tools();
        let out = t
            .call_json(
                PROPOSE_TOOL,
                r#"{"playbook_id":"backup_dir","reason":"  "}"#,
            )
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert!(v["error"].as_str().unwrap().contains("reason"));
    }

    #[tokio::test]
    async fn failed_dry_run_does_not_create_draft() {
        let t = tools();
        // 参数是相对路径，预演必然失败
        let out = t
            .call_json(
                PROPOSE_TOOL,
                r#"{"playbook_id":"backup_dir","params":{"dir":"relative"},"reason":"试试"}"#,
            )
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false);
        assert_eq!(t.db.list_drafts(Some("draft"), 10).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn good_proposal_creates_draft_with_artifact() {
        let t = tools();
        let dir = std::env::temp_dir().join(format!("zaobot-propose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let args = json!({
            "playbook_id": "backup_dir",
            "params": {
                "dir": dir.to_string_lossy(),
                "dest": std::env::temp_dir().to_string_lossy(),
                "keep": "3"
            },
            "reason": "用户要求备份这个目录"
        });
        let out = t.call_json(PROPOSE_TOOL, &args.to_string()).await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["artifact"].as_str().unwrap().starts_with("draft:dr_"));
        assert!(
            v["data"]["plan"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| { p.as_str().unwrap_or("").starts_with("tar ") })
        );
        assert_eq!(v["data"]["expires_in_secs"], DraftRecord::TTL_SECS);

        let drafts = t.db.list_drafts(Some("draft"), 10).unwrap();
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].created_by, "admin");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------------- B-08：敏感参数剧本不得被 Agent 提议 ----------------

    const B08_SENTINEL: &str = "ZAOBOT-PROPOSE-SENTINEL-b08-c41d";

    const B08_SENSITIVE_CUSTOM: &str = r#"
id: b08_secret_prop
name: B08 敏感提议
params:
  - name: token
    kind: string
    sensitive: true
  - name: dir
    kind: path
steps:
  - id: look
    action: dir_stat
    args: { path: "{{ params.dir }}" }
"#;

    /// 内置 app_deploy 的 `params` 是 sensitive：提议必须在预演之前被拒，
    /// 工具结果、草稿表、审计里都不能出现口令。
    #[tokio::test]
    async fn sensitive_builtin_proposal_is_rejected_without_draft_or_leak() {
        let t = tools();
        let args = json!({
            "playbook_id": "app_deploy",
            "params": {
                "app": "redis",
                "params": format!(r#"{{"REDIS_PASSWORD":"{B08_SENTINEL}"}}"#),
                "mode": "deploy",
            },
            "reason": "用户要求部署 redis"
        });
        let out = t.call_json(PROPOSE_TOOL, &args.to_string()).await;
        let v: Value = serde_json::from_str(&out).unwrap();

        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "bad_args");
        assert!(
            v["error"].as_str().unwrap().contains("只能由人直接执行"),
            "{}",
            v["error"]
        );
        assert!(!out.contains(B08_SENTINEL), "拒绝结果泄露哨兵：{out}");
        assert_eq!(
            t.db.list_drafts(None, 10).unwrap().len(),
            0,
            "拒绝后不能落草稿"
        );

        let audit = t.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "draft_rejected")
            .expect("拒绝也要写审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("app_deploy"), "{detail}");
        assert!(!detail.contains(B08_SENTINEL), "审计泄露哨兵：{detail}");
        assert!(
            !detail.contains("REDIS_PASSWORD"),
            "审计不该带参数键：{detail}"
        );
    }

    /// 自定义剧本走同一条检查：只要定义了 sensitive 参数就拒绝。
    #[tokio::test]
    async fn sensitive_custom_proposal_is_rejected() {
        let t = tools();
        t.db.upsert_custom_playbook("b08_secret_prop", B08_SENSITIVE_CUSTOM)
            .unwrap();

        let args = json!({
            "playbook_id": "b08_secret_prop",
            "params": { "token": B08_SENTINEL, "dir": "/tmp" },
            "reason": "自定义敏感剧本"
        });
        let out = t.call_json(PROPOSE_TOOL, &args.to_string()).await;
        let v: Value = serde_json::from_str(&out).unwrap();

        assert_eq!(v["ok"], false, "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("需要口令等敏感参数"),
            "{}",
            v["error"]
        );
        assert!(!out.contains(B08_SENTINEL));
        assert!(t.db.list_drafts(None, 10).unwrap().is_empty());
    }

    /// 非敏感剧本不受影响：草稿照常创建，params 原样落库，创建审计只记剧本与草稿 id。
    #[tokio::test]
    async fn non_sensitive_proposal_is_created_with_clean_audit() {
        let t = tools();
        let dir = std::env::temp_dir().join(format!("zaobot-b08-plain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let args = json!({
            "playbook_id": "backup_dir",
            "params": {
                "dir": dir.to_string_lossy(),
                "dest": std::env::temp_dir().to_string_lossy(),
                "keep": "2"
            },
            // reason 是自由文本；审计只记 id，不该把这段文本抄进去。
            "reason": format!("B08 非敏感剧本不受影响 {B08_SENTINEL}")
        });
        let out = t.call_json(PROPOSE_TOOL, &args.to_string()).await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["params"]["keep"], "2");

        let drafts = t.db.list_drafts(Some("draft"), 10).unwrap();
        assert_eq!(drafts.len(), 1);
        let stored: Value = serde_json::from_str(&drafts[0].params).unwrap();
        assert_eq!(stored["keep"], "2");
        assert_eq!(
            stored["dir"].as_str().unwrap(),
            dir.to_string_lossy().as_ref()
        );

        let audit = t.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "draft_created")
            .expect("创建草稿要写审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("backup_dir"), "{detail}");
        assert!(detail.contains(&drafts[0].id), "{detail}");
        assert!(!detail.contains(B08_SENTINEL), "审计抄了 reason：{detail}");
        assert!(!detail.contains("keep="), "审计不该带参数：{detail}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 落库侧防线单独可测：即便将来有人绕过拒绝，`build_draft` 也会把
    /// params 敏感键与预演报告的叶子串替换掉。
    #[test]
    fn build_draft_redacts_sensitive_params_and_report_leaves() {
        let pb = Playbook::from_yaml(B08_SENSITIVE_CUSTOM).unwrap();
        let params = BTreeMap::from([
            ("token".to_string(), B08_SENTINEL.to_string()),
            ("dir".to_string(), "/tmp".to_string()),
        ]);
        let steps = vec![StepReport {
            id: "look".into(),
            name: "查看".into(),
            action: "dir_stat".into(),
            status: "ok".into(),
            duration_ms: 1,
            text: format!("token={B08_SENTINEL}"),
            deferred: false,
            error: Some(format!("bad {B08_SENTINEL}")),
            plan: vec![format!("echo {B08_SENTINEL}")],
        }];

        let d = build_draft(&pb, &params, &steps, "原因", "agent", "dr_b08".into());
        assert!(
            !d.params.contains(B08_SENTINEL),
            "params 泄露：{}",
            d.params
        );
        assert!(
            !d.dry_report.contains(B08_SENTINEL),
            "dry_report 泄露：{}",
            d.dry_report
        );

        let stored: Value = serde_json::from_str(&d.params).unwrap();
        assert_eq!(stored["token"], "<redacted>");
        assert_eq!(stored["dir"], "/tmp");

        let report: Value = serde_json::from_str(&d.dry_report).unwrap();
        assert_eq!(report[0]["text"], "token=<redacted>");
        assert_eq!(report[0]["error"], "bad <redacted>");
        assert_eq!(report[0]["plan"][0], "echo <redacted>");
        assert_eq!(plan_from_report(&report), vec!["echo <redacted>"]);
    }

    /// `app_deploy.params` 是整段 JSON：报告里泄露的可能是里面的口令，
    /// 叶子值也要进清洗名单。
    #[test]
    fn build_draft_expands_json_sensitive_value_into_leaf_secrets() {
        let pb = zaobot_playbook::builtin::get("app_deploy").unwrap();
        let params = BTreeMap::from([
            ("app".to_string(), "redis".to_string()),
            (
                "params".to_string(),
                format!(r#"{{"REDIS_PASSWORD":"{B08_SENTINEL}"}}"#),
            ),
        ]);
        let steps = vec![StepReport {
            id: "deploy".into(),
            name: "部署".into(),
            action: "app_deploy".into(),
            status: "ok".into(),
            duration_ms: 1,
            text: format!("REDIS_PASSWORD={B08_SENTINEL}"),
            deferred: false,
            error: None,
            plan: vec![format!("env REDIS_PASSWORD={B08_SENTINEL}")],
        }];

        let d = build_draft(&pb, &params, &steps, "原因", "agent", "dr_json".into());
        assert!(
            !d.dry_report.contains(B08_SENTINEL),
            "JSON 内部的哨兵没被清洗：{}",
            d.dry_report
        );
        let p: Value = serde_json::from_str(&d.params).unwrap();
        assert_eq!(p["params"], "<redacted>");
        assert_eq!(p["app"], "redis");
    }

    fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
        !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
    }

    /// 「落库字节」：被拒的敏感提议连数据库文件（含 WAL）都不该留下哨兵。
    #[tokio::test]
    async fn rejected_sensitive_proposal_leaves_no_secret_bytes_in_database() {
        let dir = tmpdir("b08-db-bytes");
        let db_path = dir.join("zaobot.db");
        let db = Db::open(&db_path).unwrap();
        let t = tools_with_db(db.clone(), dir.join("data"));

        let args = json!({
            "playbook_id": "app_deploy",
            "params": {
                "app": "redis",
                "params": format!(r#"{{"REDIS_PASSWORD":"{B08_SENTINEL}"}}"#),
                "mode": "deploy",
            },
            "reason": "落库字节测试"
        });
        let out = t.call_json(PROPOSE_TOOL, &args.to_string()).await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert!(!out.contains(B08_SENTINEL));
        assert!(db.list_drafts(None, 10).unwrap().is_empty());
        assert!(
            db.recent_audit(20).unwrap().iter().all(|a| !a
                .detail
                .as_deref()
                .unwrap_or("")
                .contains(B08_SENTINEL)),
            "审计里出现了哨兵"
        );

        // 关闭连接（含 AgentTools 里的 clone）后再读文件，WAL 已被检查点。
        drop(t);
        drop(db);
        let mut bytes = Vec::new();
        for suffix in ["", "-wal", "-shm"] {
            let path = format!("{}{suffix}", db_path.display());
            if let Ok(blob) = std::fs::read(&path) {
                bytes.extend_from_slice(&blob);
            }
        }
        assert!(!bytes.is_empty(), "数据库文件应当存在");
        assert!(
            !contains_subslice(&bytes, B08_SENTINEL.as_bytes()),
            "数据库字节里出现了哨兵（drafts 或 audit 落库泄露）"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `playbook_list` 提前告诉模型哪些参数敏感，避免反复撞拒绝。
    #[tokio::test]
    async fn list_marks_sensitive_params() {
        let t = tools();
        let v = call(&t, LIST_TOOL, "{}").await;
        assert_eq!(v["ok"], true, "{v}");
        let items = v["data"]["items"].as_array().unwrap();
        let app = items
            .iter()
            .find(|i| i["id"] == "app_deploy")
            .expect("内置 app_deploy 必须在列表里");
        let p = app["params"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "params")
            .unwrap();
        assert_eq!(p["sensitive"], true, "app_deploy.params 应标敏感");

        let backup = items.iter().find(|i| i["id"] == "backup_dir").unwrap();
        assert!(
            backup["params"]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| p["sensitive"] == false),
            "非敏感剧本不该被标敏感：{}",
            backup["params"]
        );
    }

    /// 自定义剧本带 `sensitive: true` 且有默认值：`playbook_list` 不得输出该
    /// default（字段省略，不是 null）；非敏感参数仍保留 default。
    #[tokio::test]
    async fn list_hides_sensitive_param_defaults_but_keeps_safe_ones() {
        const SENTINEL: &str = "ZAOBOT-LIST-DEFAULT-SENTINEL-m1-9f2c";
        const CUSTOM: &str = r#"
id: m1_sensitive_default
name: M1 敏感默认值
category: 测试
params:
  - name: project
    label: 项目
    kind: string
    required: true
    default: keep-me
  - name: token
    label: 令牌
    kind: string
    sensitive: true
    default: ZAOBOT-LIST-DEFAULT-SENTINEL-m1-9f2c
  - name: password
    label: 口令
    kind: secret
    default: ZAOBOT-LIST-DEFAULT-SENTINEL-m1-9f2c
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;
        let dir = tmpdir("list-sensitive-default");
        let db = Db::open_memory().unwrap();
        db.upsert_custom_playbook("m1_sensitive_default", CUSTOM)
            .unwrap();
        let t = tools_with_db(db, dir.clone());

        let v = call(&t, LIST_TOOL, r#"{"category":"测试"}"#).await;
        assert_eq!(v["ok"], true, "{v}");
        assert!(
            !v.to_string().contains(SENTINEL),
            "playbook_list 泄露敏感默认值：{v}"
        );
        let item = v["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == "m1_sensitive_default")
            .expect("自定义剧本必须在列表里");
        let params = item["params"].as_array().unwrap();
        let project = params.iter().find(|p| p["name"] == "project").unwrap();
        assert_eq!(project["default"], "keep-me", "非敏感默认值保留：{project}");
        let token = params.iter().find(|p| p["name"] == "token").unwrap();
        assert_eq!(token["sensitive"], true);
        assert!(
            token.get("default").is_none(),
            "敏感参数的 default 必须省略：{token}"
        );
        let password = params.iter().find(|p| p["name"] == "password").unwrap();
        assert_eq!(password["sensitive"], true, "kind: secret 隐式敏感");
        assert!(
            password.get("default").is_none(),
            "口令默认值必须省略：{password}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn status_reports_pending_drafts() {
        let t = tools();
        let out = t.call_json(STATUS_TOOL, "{}").await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["data"]["pending_drafts"], 0);
        assert!(v["data"]["items"].is_array());
    }

    fn run_record(id: &str, playbook_id: &str, started_at: i64) -> zaobot_core::model::RunRecord {
        zaobot_core::model::RunRecord {
            id: id.into(),
            playbook_id: playbook_id.into(),
            playbook_name: playbook_id.into(),
            status: "ok".into(),
            dry_run: false,
            trigger: "manual".into(),
            started_at,
            finished_at: Some(started_at + 1),
            username: "admin".into(),
            params: "{}".into(),
            report: "[]".into(),
            acked_at: None,
            bot_id: None,
        }
    }

    /// 冷门剧本最近一次执行落在「最近 20 条」之外时，仍要返回它的记录；
    /// 模型不能因为热门剧本刷屏就得到「没有执行记录」。
    #[tokio::test]
    async fn status_finds_cold_playbook_past_the_global_window() {
        let t = tools();
        for i in 0..25 {
            t.db.insert_run(&run_record(&format!("hot{i}"), "hot", 1000 + i))
                .unwrap();
        }
        t.db.insert_run(&run_record("cold-run", "cold", 10))
            .unwrap();
        t.db.insert_run(&run_record("cold-older", "cold", 5))
            .unwrap();

        let out = t.call_json(STATUS_TOOL, r#"{"playbook_id":"cold"}"#).await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true, "{out}");
        let items = v["data"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "冷门剧本的两条记录都应可见");
        assert_eq!(items[0]["run_id"], "cold-run");
        assert_eq!(items[1]["run_id"], "cold-older");
        assert!(items.iter().all(|i| i["playbook_id"] == "cold"));

        // 不填剧本时仍是全局最近 10 条，原行为不变。
        let out = t.call_json(STATUS_TOOL, "{}").await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["data"]["items"].as_array().unwrap().len(), 10);
    }

    /// 不存在的剧本仍是「查得到、只是没有记录」，不能变成工具错误。
    #[tokio::test]
    async fn status_for_unknown_playbook_is_empty_not_error() {
        let t = tools();
        t.db.insert_run(&run_record("some-run", "known", 10))
            .unwrap();

        let out = t
            .call_json(STATUS_TOOL, r#"{"playbook_id":"no_such_book"}"#)
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true, "{out}");
        assert!(
            v["data"]["items"].as_array().unwrap().is_empty(),
            "不存在的剧本应返回空列表，而不是别人的记录"
        );
        assert!(v["data"]["pending_drafts"].is_number());
    }

    // ---------------- M13-06：趋势 / 安全 / 执行详情 ----------------

    use std::time::Duration;
    use zaobot_core::metrics::MetricSample;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    /// 固定值的采样点：内存 25%、磁盘 20%、load1 1.5。
    fn sample_at(ts: i64, cpu: f32) -> MetricSample {
        MetricSample {
            ts,
            cpu,
            mem_used: 1 << 30,
            mem_total: 4 << 30,
            swap_used: 0,
            swap_total: 0,
            load1: 1.5,
            load5: 1.0,
            load15: 0.5,
            disk_used: 20,
            disk_total: 100,
            // M19-01 新增列，与本用例无关，取 0
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        }
    }

    fn tools_with_runner(data_dir: PathBuf, runner: Arc<dyn CommandRunner>) -> AgentTools {
        let db = Db::open_memory().unwrap();
        let system = Arc::new(ToolRegistry::new(zaobot_tools::ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner,
        )));
        AgentTools::new(
            system,
            db,
            Arc::new(Engine::new(Arc::new(SystemRunner::new()))),
            "admin",
            data_dir,
            AgentPermission::Bypass,
            Arc::new(AsyncMutex::new(())),
        )
    }

    async fn call(t: &AgentTools, tool: &str, args: &str) -> Value {
        let out = t.call_json(tool, args).await;
        serde_json::from_str(&out).unwrap()
    }

    // --- metric_trend ---

    /// 缺省参数：1h / cpu。空库是正常状态，不是错误。
    #[tokio::test]
    async fn trend_default_is_1h_cpu_and_empty_table_is_ok() {
        let t = tools();
        let v = call(&t, METRIC_TREND_TOOL, "{}").await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["tool"], METRIC_TREND_TOOL);
        assert_eq!(v["data"]["range"], "1h");
        assert_eq!(v["data"]["count"], 0);
        assert!(v["data"]["points"].as_array().unwrap().is_empty());
        assert_eq!(v["data"]["note"], "该范围内还没有采样数据");
        assert_eq!(v["data"]["summary"]["avg"], 0.0);
        assert_eq!(v["data"]["summary"]["max"], 0.0);
    }

    /// 60 个降采样点必须合并到 24 个；count 记录的是合并前的点数。
    #[tokio::test]
    async fn trend_merges_points_to_at_most_24() {
        let t = tools();
        let base = (now_secs() / 60) * 60 - 59 * 60;
        for k in 0..60 {
            t.db.insert_metric(&sample_at(base + k * 60, 10.0)).unwrap();
        }

        let v = call(&t, METRIC_TREND_TOOL, r#"{"range":"1h","metric":"cpu"}"#).await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["count"], 60, "count 是合并前的点数");
        assert_eq!(v["data"]["points"].as_array().unwrap().len(), 24);
        assert!(
            v["data"]["points"]
                .as_array()
                .unwrap()
                .windows(2)
                .all(|w| w[0]["ts"].as_i64() < w[1]["ts"].as_i64()),
            "合并后的点要按时间升序"
        );
    }

    #[tokio::test]
    async fn trend_rejects_unknown_range_and_metric() {
        let t = tools();
        let v = call(&t, METRIC_TREND_TOOL, r#"{"range":"2h"}"#).await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "bad_args");

        let v = call(&t, METRIC_TREND_TOOL, r#"{"metric":"gpu"}"#).await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "bad_args");
    }

    /// load 没有百分比语义，note 必须说清单位。
    #[tokio::test]
    async fn trend_load_note_explains_units_and_uses_load1() {
        let t = tools();
        let ts = (now_secs() / 60) * 60;
        t.db.insert_metric(&sample_at(ts, 1.0)).unwrap();

        let v = call(&t, METRIC_TREND_TOOL, r#"{"metric":"load"}"#).await;
        assert_eq!(v["ok"], true, "{v}");
        let note = v["data"]["note"].as_str().unwrap();
        assert!(note.contains("1 分钟平均负载"), "{note}");
        assert!(note.contains("不是百分比"), "{note}");
        assert_eq!(v["data"]["points"][0]["v"], 1.5);
    }

    /// cpu 的 max 取桶内 `cpu_max`，不能退化成「平均值的最大者」。
    #[tokio::test]
    async fn trend_cpu_summary_max_uses_bucket_peak() {
        let t = tools();
        let bucket = ((now_secs() - 60) / 60) * 60;
        t.db.insert_metric(&sample_at(bucket + 1, 10.0)).unwrap();
        t.db.insert_metric(&sample_at(bucket + 2, 90.0)).unwrap();

        let v = call(&t, METRIC_TREND_TOOL, r#"{"metric":"cpu"}"#).await;
        assert_eq!(v["data"]["count"], 1);
        assert_eq!(v["data"]["summary"]["avg"], 50.0);
        assert_eq!(v["data"]["summary"]["max"], 90.0, "峰值应来自 cpu_max");
    }

    /// mem / disk 的 v 是 0-100 的百分比。
    #[tokio::test]
    async fn trend_mem_and_disk_are_percentages() {
        let t = tools();
        let ts = (now_secs() / 60) * 60;
        t.db.insert_metric(&sample_at(ts, 1.0)).unwrap();

        let mem = call(&t, METRIC_TREND_TOOL, r#"{"metric":"mem"}"#).await;
        assert_eq!(mem["data"]["points"][0]["v"], 25.0);
        assert!(mem["data"]["note"].as_str().unwrap().contains("百分比"));

        let disk = call(&t, METRIC_TREND_TOOL, r#"{"metric":"disk"}"#).await;
        assert_eq!(disk["data"]["points"][0]["v"], 20.0);
    }

    // --- security_findings ---

    struct CountingRunner {
        calls: AtomicUsize,
    }

    impl CountingRunner {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl CommandRunner for CountingRunner {
        async fn run(
            &self,
            _program: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(CmdOutput::ok(""))
        }
    }

    /// 第二次调用必须命中 60 秒缓存，不能重跑 `ss`/`ufw`。
    #[tokio::test]
    async fn security_findings_reuses_the_60s_scan_cache() {
        let dir = tmpdir("security-cache");
        let runner = Arc::new(CountingRunner::new());
        let t = tools_with_runner(dir.clone(), runner.clone());

        let first = call(&t, SECURITY_FINDINGS_TOOL, "{}").await;
        assert_eq!(first["ok"], true, "{first}");
        let scans = runner.calls.load(Ordering::SeqCst);
        assert!(scans > 0, "第一次调用应当真的扫一次");

        let second = call(&t, SECURITY_FINDINGS_TOOL, "{}").await;
        assert_eq!(second["ok"], true, "{second}");
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            scans,
            "60 秒内第二次调用不该再启动任何扫描命令"
        );
        assert_eq!(first["data"]["scanned_at"], second["data"]["scanned_at"]);
        assert!(first["data"]["counts"].is_object(), "{first}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn finding(id: &'static str, severity: Severity) -> Finding {
        Finding {
            id,
            severity,
            title: format!("{id} 标题"),
            detail: format!("{id} 详情"),
            advice: "怎么修".into(),
            evidence: vec!["原始配置行".into()],
        }
    }

    fn sample_findings() -> Vec<Finding> {
        vec![
            finding("low-a", Severity::Low),
            finding("info-a", Severity::Info),
            finding("high-a", Severity::High),
            finding("medium-a", Severity::Medium),
        ]
    }

    #[test]
    fn security_high_filter_returns_only_high() {
        let items = sample_findings();
        let v = security_payload(123, &items, SeverityFilter::High, 10);
        let got = v["findings"].as_array().unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0]["id"], "high-a");
        assert_eq!(got[0]["severity"], "high");
    }

    /// limit 只截 findings；counts 是全量计数，且不随 severity 筛选变化。
    #[test]
    fn security_limit_truncates_findings_but_counts_stay_full() {
        let items: Vec<Finding> = (0..5)
            .map(|i| {
                finding(
                    Box::leak(format!("high-{i}").into_boxed_str()),
                    Severity::High,
                )
            })
            .collect();
        let v = security_payload(123, &items, SeverityFilter::High, 2);
        assert_eq!(v["findings"].as_array().unwrap().len(), 2);
        assert_eq!(v["counts"]["high"], 5, "counts 必须是全量");

        let all = security_payload(123, &sample_findings(), SeverityFilter::High, 10);
        assert_eq!(all["counts"]["medium"], 1, "筛选不影响 counts");
        assert_eq!(all["counts"]["low"], 1);
        assert_eq!(all["counts"]["info"], 1);
    }

    /// evidence 是给人核实配置行的，不该进模型上下文。
    #[test]
    fn security_findings_omit_evidence_and_advice() {
        let v = security_payload(123, &sample_findings(), SeverityFilter::All, 10);
        for f in v["findings"].as_array().unwrap() {
            for heavy in ["evidence", "advice", "text"] {
                assert!(f.get(heavy).is_none(), "不该把 {heavy} 塞给模型：{f}");
            }
            for key in ["id", "severity", "title", "detail"] {
                assert!(f.get(key).is_some(), "缺少 {key}：{f}");
            }
        }
        assert_eq!(v["scanned_at"], 123);
    }

    #[test]
    fn security_all_is_sorted_high_to_info() {
        let v = security_payload(123, &sample_findings(), SeverityFilter::All, 10);
        let sev: Vec<&str> = v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["severity"].as_str().unwrap())
            .collect();
        assert_eq!(sev, ["high", "medium", "low", "info"]);
    }

    // --- run_detail ---

    fn run_record_with_report(
        id: &str,
        playbook_id: &str,
        started_at: i64,
        status: &str,
        report: Value,
    ) -> RunRecord {
        let mut r = run_record(id, playbook_id, started_at);
        r.status = status.into();
        r.report = report.to_string();
        r
    }

    #[tokio::test]
    async fn run_detail_defaults_to_the_most_recent_run() {
        let t = tools();
        t.db.insert_run(&run_record("r-old", "backup", 10)).unwrap();
        t.db.insert_run(&run_record("r-new", "backup", 20)).unwrap();

        let v = call(&t, RUN_DETAIL_TOOL, "{}").await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["id"], "r-new");
        assert_eq!(v["data"]["playbook_id"], "backup");
        assert_eq!(v["data"]["username"], "admin");
    }

    #[tokio::test]
    async fn run_detail_by_id_and_missing_is_not_found() {
        let t = tools();
        t.db.insert_run(&run_record("r-old", "backup", 10)).unwrap();
        t.db.insert_run(&run_record("r-new", "backup", 20)).unwrap();

        let v = call(&t, RUN_DETAIL_TOOL, r#"{"run_id":"r-old"}"#).await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["id"], "r-old");

        let v = call(&t, RUN_DETAIL_TOOL, r#"{"run_id":"r_nope"}"#).await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "not_found");
        assert_eq!(v["tool"], RUN_DETAIL_TOOL);

        // 一条记录都没有时，缺省查询同样是 not_found，而不是 500。
        let empty = tools();
        let v = call(&empty, RUN_DETAIL_TOOL, "{}").await;
        assert_eq!(v["ok"], false);
        assert_eq!(v["kind"], "not_found");
    }

    /// 失败步骤：failed_step 从 1 开始；error 只取首行；不回传 text 全文；
    /// 回滚单独列在 rollbacks 里，index 指回原步骤。
    #[tokio::test]
    async fn run_detail_reports_failed_step_and_truncated_error() {
        let t = tools();
        let report = json!([
            { "id": "s1", "name": "检查站点目录", "status": "ok", "duration_ms": 12, "text": "ok", "deferred": false },
            { "id": "s2", "name": "写入站点配置", "status": "failed", "duration_ms": 3,
              "text": "STDOUT 全文", "deferred": false,
              "error": "Permission denied\n第二行堆栈不该出现" },
            { "id": "s3", "name": "重载 nginx", "status": "skipped", "duration_ms": 0, "text": "", "deferred": false },
            { "id": "undo_s2", "name": "删除配置", "status": "rolled_back", "duration_ms": 5, "text": "ok", "deferred": false }
        ]);
        t.db.insert_run(&run_record_with_report(
            "r-fail",
            "site_create",
            100,
            "failed",
            report,
        ))
        .unwrap();

        let v = call(&t, RUN_DETAIL_TOOL, "{}").await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["failed_step"], 2);
        assert_eq!(v["data"]["error"], "写入站点配置：Permission denied");
        assert_eq!(v["data"]["steps"].as_array().unwrap().len(), 3);
        assert_eq!(v["data"]["steps"][1]["index"], 2);
        assert_eq!(v["data"]["steps"][1]["ms"], 3);
        assert_eq!(v["data"]["steps"][1]["error"], "Permission denied");
        assert!(
            v["data"]["steps"][1].get("text").is_none(),
            "步骤的 stdout 全文不该返回：{v}"
        );
        assert_eq!(v["data"]["rollbacks"][0]["index"], 2);
        assert_eq!(v["data"]["rollbacks"][0]["name"], "删除配置");
        assert_eq!(v["data"]["rollbacks"][0]["status"], "ok");
    }

    #[tokio::test]
    async fn run_detail_without_failure_has_null_failed_step() {
        let t = tools();
        let report = json!([
            { "id": "s1", "name": "备份", "status": "ok", "duration_ms": 9, "text": "", "deferred": false }
        ]);
        t.db.insert_run(&run_record_with_report(
            "r-ok",
            "backup_dir",
            100,
            "ok",
            report,
        ))
        .unwrap();

        let v = call(&t, RUN_DETAIL_TOOL, "{}").await;
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["data"]["failed_step"].is_null());
        assert!(v["data"]["error"].is_null());
        assert!(v["data"]["rollbacks"].as_array().unwrap().is_empty());
    }

    /// 单行超长也截到 200 字符；换行后的内容一律丢掉。
    #[tokio::test]
    async fn run_detail_step_error_is_capped_at_200_chars() {
        let t = tools();
        let long = format!("{}\nsecond line", "x".repeat(300));
        let report = json!([
            { "id": "s1", "name": "长错误", "status": "failed", "duration_ms": 1,
              "text": "", "deferred": false, "error": long }
        ]);
        t.db.insert_run(&run_record_with_report(
            "r-long", "x", 100, "failed", report,
        ))
        .unwrap();

        let v = call(&t, RUN_DETAIL_TOOL, "{}").await;
        let err = v["data"]["steps"][0]["error"].as_str().unwrap();
        assert_eq!(err.chars().count(), 200);
        assert!(!err.contains('\n'));

        let bad = call(&t, RUN_DETAIL_TOOL, r#"{"oops":1}"#).await;
        assert_eq!(bad["ok"], false);
        assert_eq!(bad["kind"], "bad_args");
    }

    // --- schema ---

    #[test]
    fn new_tool_schemas_are_inline_objects_with_expected_enums() {
        let trend = metric_trend_spec();
        assert_eq!(trend.schema["type"], "object");
        assert_eq!(trend.schema["additionalProperties"], false);
        assert_eq!(
            trend.schema["properties"]["range"]["enum"],
            json!(["1h", "6h", "24h", "7d"]),
            "schema={}",
            trend.schema
        );
        assert_eq!(
            trend.schema["properties"]["metric"]["enum"],
            json!(["cpu", "mem", "disk", "load"])
        );

        let sec = security_findings_spec();
        assert_eq!(sec.schema["type"], "object");
        assert_eq!(
            sec.schema["properties"]["severity"]["enum"],
            json!(["all", "high", "medium", "low", "info"])
        );
        assert!(
            sec.schema["properties"]["limit"]["description"]
                .as_str()
                .unwrap()
                .contains("全量"),
            "schema 必须说清 counts 是全量：{}",
            sec.schema
        );

        let run = run_detail_spec();
        assert_eq!(run.schema["type"], "object");
        assert!(
            run.schema["properties"]["run_id"]["description"]
                .as_str()
                .unwrap()
                .contains("最近一次"),
            "schema 必须写明缺省取最近一次：{}",
            run.schema
        );

        let inspect = container_inspect_spec();
        assert_eq!(inspect.schema["type"], "object");
        assert_eq!(inspect.schema["additionalProperties"], false);
        assert_eq!(
            inspect.schema["required"],
            json!(["name"]),
            "name 必须必填：{}",
            inspect.schema
        );

        let logs = container_logs_spec();
        assert_eq!(logs.schema["type"], "object");
        assert_eq!(logs.schema["additionalProperties"], false);
        assert!(
            logs.schema["properties"]["tail"]["description"]
                .as_str()
                .unwrap()
                .contains("1-500"),
            "schema 必须写明 tail 上限：{}",
            logs.schema
        );
    }

    // ---------------- M14-03：容器只读工具 ----------------

    const CONTAINER_INSPECT: &str = r#"[{
        "Id": "abc123",
        "Name": "/web-nginx-1",
        "Config": {
            "Image": "nginx:1.25",
            "Env": ["DB_PASSWORD=hunter2", "API_KEY=topsecret", "PATH=/usr/bin"],
            "Cmd": ["nginx", "-g", "daemon off;"]
        },
        "State": {
            "Status": "running",
            "StartedAt": "2024-05-01T10:00:00Z",
            "RestartCount": 3,
            "ExitCode": 0
        }
    }]"#;

    fn docker_version_stub() -> MockRunner {
        MockRunner::new().stub_args(
            "docker",
            &["--version"],
            CmdOutput::ok("Docker version 27.1.1, build abc\n"),
        )
    }

    /// 详情里只有 env_count：夹具里的 `DB_PASSWORD` 值不能出现在结果中。
    #[tokio::test]
    async fn container_inspect_omits_environment_values() {
        let runner = Arc::new(docker_version_stub().stub_args(
            "docker",
            &["inspect"],
            CmdOutput::ok(CONTAINER_INSPECT),
        ));
        let t = tools_with_runner(tmpdir("ctr-inspect"), runner);
        let v = call(&t, CONTAINER_INSPECT_TOOL, r#"{"name":"web-nginx-1"}"#).await;

        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["id"], "abc123");
        assert_eq!(v["data"]["name"], "web-nginx-1");
        assert_eq!(v["data"]["env_count"], 3);
        let raw = v.to_string();
        for leaked in ["hunter2", "topsecret", "DB_PASSWORD", "API_KEY"] {
            assert!(!raw.contains(leaked), "工具结果泄露了 {leaked}：{raw}");
        }
    }

    /// tail 夹到 1..=500，缺省 100。
    #[tokio::test]
    async fn container_logs_tail_is_clamped_and_defaults_to_100() {
        let runner = Arc::new(docker_version_stub().stub_args(
            "docker",
            &["logs"],
            CmdOutput::ok("2024-05-01T10:00:00Z line one\n"),
        ));
        let t = tools_with_runner(tmpdir("ctr-logs"), runner.clone());

        let high = call(&t, CONTAINER_LOGS_TOOL, r#"{"name":"web-1","tail":9999}"#).await;
        assert_eq!(high["ok"], true, "{high}");
        assert_eq!(high["data"]["tail"], 500);

        let zero = call(&t, CONTAINER_LOGS_TOOL, r#"{"name":"web-1","tail":0}"#).await;
        assert_eq!(zero["data"]["tail"], 1);

        let default = call(&t, CONTAINER_LOGS_TOOL, r#"{"name":"web-1"}"#).await;
        assert_eq!(default["data"]["tail"], 100);
        assert_eq!(default["data"]["text"], "2024-05-01T10:00:00Z line one\n");

        let tails: Vec<String> = runner
            .specs()
            .into_iter()
            .filter(|s| s.args.first().is_some_and(|a| a == "logs"))
            .map(|s| s.args[2].clone())
            .collect();
        assert_eq!(tails, vec!["500", "1", "100"]);
    }

    /// 机器上没有 docker：`kind: unavailable`，错误文案直说，不让模型猜。
    #[tokio::test]
    async fn container_tools_report_unavailable_when_docker_is_missing() {
        let t = tools_with_runner(tmpdir("ctr-no-docker"), Arc::new(MockRunner::new()));
        for (tool, args) in [
            (CONTAINER_INSPECT_TOOL, r#"{"name":"web-1"}"#),
            (CONTAINER_LOGS_TOOL, r#"{"name":"web-1"}"#),
        ] {
            let v = call(&t, tool, args).await;
            assert_eq!(v["ok"], false, "{tool}: {v}");
            assert_eq!(v["kind"], "unavailable", "{tool}: {v}");
            assert_eq!(v["error"], "这台机器没有安装 Docker", "{tool}: {v}");
        }
    }

    /// 没有任何写工具，也没有重复的 `container_list`：列表仍由 `docker_ps`
    /// 提供，两个列表工具只会让模型选错。
    #[test]
    fn specs_expose_no_container_write_tools_and_no_duplicate_list() {
        let specs = tools().specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        assert!(names.contains(&"docker_ps"), "列表复用 docker_ps");
        assert!(!names.contains(&"container_list"), "不要新增容器列表工具");
        for write in [
            "container_ctl",
            "container_remove",
            "image_pull",
            "image_remove",
            "volume_remove",
            "network_remove",
            "docker_cleanup",
        ] {
            assert!(!names.contains(&write), "Agent 不该拿到写工具 {write}");
        }
        assert!(names.contains(&CONTAINER_INSPECT_TOOL));
        assert!(names.contains(&CONTAINER_LOGS_TOOL));
    }

    // ---------------- M15-04：Agent 的只读文件工具 ----------------

    const SECRET_FILE_MESSAGE: &str = "这是凭据类文件，Agent 不读取。需要时请在文件页自己打开。";
    const FILE_SECRET_SENTINEL: &str = "ZAOBOT-FILE-TOOL-SENTINEL-9f3c";

    fn path_arg(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }

    /// 两个文件工具的 schema 必须内联、只收 path 为必填，并把上限写进描述。
    #[test]
    fn file_specs_are_inline_and_state_their_limits() {
        let list = file_list_spec();
        assert_eq!(list.name, FILE_LIST_TOOL);
        assert_eq!(list.schema["type"], "object");
        assert_eq!(list.schema["additionalProperties"], false);
        assert_eq!(list.schema["required"], json!(["path"]), "{}", list.schema);
        assert!(
            list.schema["properties"]["limit"]["description"]
                .as_str()
                .unwrap()
                .contains("1-200"),
            "schema 必须写明 limit 上限：{}",
            list.schema
        );
        assert!(list.description.starts_with("列出一个目录的内容"));
        assert!(list.description.contains("面板自己的密钥与数据库不可见"));

        let read = file_read_spec();
        assert_eq!(read.name, FILE_READ_TOOL);
        assert_eq!(read.schema["type"], "object");
        assert_eq!(read.schema["additionalProperties"], false);
        assert_eq!(read.schema["required"], json!(["path"]), "{}", read.schema);
        assert!(
            read.schema["properties"]["offset"]["description"]
                .as_str()
                .unwrap()
                .contains("从 1 开始"),
            "schema 必须写明 offset 从 1 开始：{}",
            read.schema
        );
        assert!(
            read.schema["properties"]["lines"]["description"]
                .as_str()
                .unwrap()
                .contains("1-500"),
            "schema 必须写明 lines 上限：{}",
            read.schema
        );
        assert!(read.description.contains("8000"));
        assert!(
            read.description
                .ends_with("凭据类文件（私钥、.env 等）读不到。"),
            "description 末尾要逐字写上凭据边界：{}",
            read.description
        );
    }

    /// 文件工具恰好两个，整个清单里没有任何写、删、传、改权限、压缩解压工具。
    #[test]
    fn file_tools_are_exactly_two_and_no_write_capability_exists() {
        let specs = tools().specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        let file_names: Vec<&str> = names
            .iter()
            .copied()
            .filter(|name| name.starts_with("file_"))
            .collect();
        assert_eq!(
            file_names,
            vec![FILE_LIST_TOOL, FILE_READ_TOOL],
            "Agent 的文件工具只能是这两个"
        );
        for forbidden in [
            "write", "delete", "upload", "chmod", "extract", "compress", "archive", "remove",
        ] {
            assert!(
                !names.iter().any(|name| name.contains(forbidden)),
                "Agent 没有写能力，工具名里不该出现 `{forbidden}`：{names:?}"
            );
        }
    }

    #[tokio::test]
    async fn file_list_reports_names_kinds_sizes_and_modes() {
        let t = tools();
        let work = tmpdir("file-list");
        std::fs::create_dir(work.join("sub")).unwrap();
        std::fs::write(work.join("nginx.conf"), b"server {}\n").unwrap();
        std::os::unix::fs::symlink(work.join("nginx.conf"), work.join("link.conf")).unwrap();

        let v = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&work) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["path"], path_arg(&work).as_str());
        assert_eq!(v["data"]["total"], 3);
        assert_eq!(v["data"]["count"], 3);
        assert_eq!(v["data"]["truncated"], false);
        assert_eq!(v["data"]["access"], "free");

        let entries = v["data"]["entries"].as_array().unwrap();
        assert_eq!(entries[0]["name"], "sub", "目录排在前面");
        assert_eq!(entries[0]["kind"], "dir");
        let conf = entries.iter().find(|e| e["name"] == "nginx.conf").unwrap();
        assert_eq!(conf["kind"], "file");
        assert_eq!(conf["size"], 10);
        let mode = conf["mode"].as_str().unwrap();
        assert_eq!(mode.len(), 4, "权限位是四位八进制：{mode}");
        assert!(mode.chars().all(|c| ('0'..='7').contains(&c)), "{mode}");
        assert!(conf["mtime"].is_i64(), "{}", conf);
        let link = entries.iter().find(|e| e["name"] == "link.conf").unwrap();
        assert_eq!(link["kind"], "symlink");
        assert!(link["target"].as_str().unwrap().ends_with("nginx.conf"));
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_list_limit_truncates_and_reports_total() {
        let t = tools();
        let work = tmpdir("file-list-limit");
        for i in 0..5 {
            std::fs::write(work.join(format!("f{i}")), b"x").unwrap();
        }

        let v = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&work), "limit": 2 }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["limit"], 2);
        assert_eq!(v["data"]["count"], 2);
        assert_eq!(v["data"]["total"], 5);
        assert_eq!(v["data"]["truncated"], true);

        // 0 夹到 1；超上限夹到 200（ADR-016 决策七）。
        let zero = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&work), "limit": 0 }).to_string(),
        )
        .await;
        assert_eq!(zero["data"]["limit"], 1);
        assert_eq!(zero["data"]["count"], 1);

        let high = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&work), "limit": 9999 }).to_string(),
        )
        .await;
        assert_eq!(high["data"]["limit"], 200);
        assert_eq!(high["data"]["count"], 5);
        assert_eq!(high["data"]["truncated"], false);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_list_missing_path_is_not_found() {
        let t = tools();
        let work = tmpdir("file-list-missing");
        let missing = work.join("no-such-dir").join("child");
        let v = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&missing) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "not_found", "{v}");
        assert_eq!(v["tool"], FILE_LIST_TOOL);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_list_forbidden_path_is_forbidden_and_hidden_from_listing() {
        let data = tmpdir("file-list-forbidden");
        std::fs::write(data.join("master.key"), b"key-material").unwrap();
        std::fs::write(data.join("zaobot.db"), b"db").unwrap();
        std::fs::write(data.join("ordinary.txt"), b"ok").unwrap();
        let t = tools_at(data.clone());

        let v = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&data.join("master.key")) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "forbidden", "{v}");
        assert_eq!(v["error"], "该路径受面板保护");
        assert!(!v.to_string().contains("key-material"));

        // 列数据目录时，禁区文件连名字都不出现。
        let listing = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&data) }).to_string(),
        )
        .await;
        assert_eq!(listing["ok"], true, "{listing}");
        let names: Vec<&str> = listing["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&"master.key"), "{names:?}");
        assert!(!names.contains(&"zaobot.db"), "{names:?}");
        assert!(names.contains(&"ordinary.txt"), "{names:?}");
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 凭据类文件的名字照常出现（名字不是秘密），内容从不进入列表结果。
    #[tokio::test]
    async fn file_list_lists_secret_names_without_contents() {
        let t = tools();
        let work = tmpdir("file-list-secret");
        std::fs::create_dir_all(work.join(".ssh")).unwrap();
        std::fs::write(
            work.join(".env"),
            format!("DB_PASSWORD={FILE_SECRET_SENTINEL}"),
        )
        .unwrap();
        std::fs::write(
            work.join(".ssh/id_rsa"),
            format!("{FILE_SECRET_SENTINEL}\n"),
        )
        .unwrap();

        let v = call(
            &t,
            FILE_LIST_TOOL,
            &json!({ "path": path_arg(&work) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        let names: Vec<&str> = v["data"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&".env"), "{names:?}");
        assert!(names.contains(&".ssh"), "{names:?}");
        assert!(
            !v.to_string().contains(FILE_SECRET_SENTINEL),
            "列表结果不该带文件内容：{v}"
        );
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_read_numbers_lines_and_honors_offset() {
        let t = tools();
        let work = tmpdir("file-read-offset");
        std::fs::write(work.join("a.txt"), "alpha\nbeta\ngamma\ndelta\nepsilon\n").unwrap();

        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("a.txt")), "offset": 2, "lines": 2 }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["offset"], 2);
        assert_eq!(v["data"]["count"], 2);
        assert_eq!(v["data"]["total_lines"], 5);
        assert_eq!(v["data"]["lines"][0]["n"], 2);
        assert_eq!(v["data"]["lines"][0]["text"], "beta");
        assert_eq!(v["data"]["lines"][1]["n"], 3);
        assert_eq!(v["data"]["lines"][1]["text"], "gamma");
        assert_eq!(v["data"]["remaining_lines"], 2);
        assert_eq!(v["data"]["next_offset"], 4);
        assert_eq!(v["data"]["truncated"], true);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_read_offset_past_eof_returns_empty_with_total_lines() {
        let t = tools();
        let work = tmpdir("file-read-past");
        std::fs::write(work.join("a.txt"), "one\ntwo\nthree\n").unwrap();

        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("a.txt")), "offset": 99 }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert!(v["data"]["lines"].as_array().unwrap().is_empty());
        assert_eq!(v["data"]["count"], 0);
        assert_eq!(v["data"]["total_lines"], 3);
        assert_eq!(v["data"]["truncated"], false);
        assert_eq!(v["data"]["remaining_lines"], 0);
        assert!(v["data"]["next_offset"].is_null());
        let _ = std::fs::remove_dir_all(&work);
    }

    /// CRLF：行内容里的 `\r` 必须去掉，行号按 `\n` 计数。
    #[tokio::test]
    async fn file_read_strips_crlf_carriage_returns() {
        let t = tools();
        let work = tmpdir("file-read-crlf");
        std::fs::write(work.join("crlf.txt"), b"a\r\nb\r\nc\r\n").unwrap();

        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("crlf.txt")) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["total_lines"], 3);
        assert_eq!(v["data"]["count"], 3);
        assert_eq!(v["data"]["eol"], "crlf");
        let lines = v["data"]["lines"].as_array().unwrap();
        let texts: Vec<&str> = lines.iter().map(|l| l["text"].as_str().unwrap()).collect();
        assert_eq!(texts, vec!["a", "b", "c"]);
        assert!(texts.iter().all(|t| !t.contains('\r')), "{lines:?}");
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_read_defaults_to_200_lines_and_caps_at_500() {
        let t = tools();
        let work = tmpdir("file-read-lines");
        let content: String = (1..=600).map(|i| format!("line{i}\n")).collect();
        std::fs::write(work.join("many.txt"), content).unwrap();

        let default = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("many.txt")) }).to_string(),
        )
        .await;
        assert_eq!(default["ok"], true, "{default}");
        assert_eq!(default["data"]["offset"], 1);
        assert_eq!(default["data"]["count"], 200, "缺省 200 行");
        assert_eq!(default["data"]["total_lines"], 600);
        assert_eq!(default["data"]["remaining_lines"], 400);
        assert_eq!(default["data"]["next_offset"], 201);

        let capped = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("many.txt")), "lines": 9999 }).to_string(),
        )
        .await;
        assert_eq!(capped["data"]["count"], 500, "单次最多 500 行");
        assert_eq!(capped["data"]["remaining_lines"], 100);
        assert_eq!(capped["data"]["next_offset"], 501);
        assert_eq!(capped["data"]["truncated"], true);
        let _ = std::fs::remove_dir_all(&work);
    }

    /// 8000 字符上限：整行装得下就整行返回；装不下时这一行截断并标记。
    #[tokio::test]
    async fn file_read_caps_at_8000_characters() {
        let t = tools();
        let work = tmpdir("file-read-chars");
        let line = "x".repeat(100);
        let content = (0..200)
            .map(|_| line.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(work.join("wide.txt"), content).unwrap();

        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("wide.txt")), "lines": 200 }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["chars"], 8000, "{v}");
        assert_eq!(v["data"]["count"], 80, "100 字符一行，8000 字符正好 80 行");
        assert_eq!(v["data"]["remaining_lines"], 120);
        assert_eq!(v["data"]["next_offset"], 81);
        assert_eq!(v["data"]["cut_mid_line"], false);
        assert_eq!(v["data"]["truncated"], true);
        let sum: usize = v["data"]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["text"].as_str().unwrap().chars().count())
            .sum();
        assert_eq!(sum, 8000);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_read_caps_a_single_overlong_line_and_flags_mid_line_cut() {
        let t = tools();
        let work = tmpdir("file-read-longline");
        std::fs::write(work.join("long.txt"), "y".repeat(20_000)).unwrap();

        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("long.txt")) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["count"], 1);
        assert_eq!(v["data"]["chars"], 8000);
        assert_eq!(
            v["data"]["lines"][0]["text"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            8000
        );
        assert_eq!(v["data"]["cut_mid_line"], true);
        assert_eq!(v["data"]["truncated"], true);
        assert_eq!(v["data"]["remaining_lines"], 0);
        assert!(
            v["data"]["next_offset"].is_null(),
            "行内截断不能靠 offset 续读"
        );
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_read_binary_and_non_utf8_are_unsupported() {
        let t = tools();
        let work = tmpdir("file-read-unsupported");
        std::fs::write(work.join("bin.dat"), b"abc\0def").unwrap();
        // 0xC4 0xE3 0xBA 0xC3 是 GBK 的「你好」，不是合法 UTF-8。
        std::fs::write(work.join("gbk.txt"), [0xC4u8, 0xE3, 0xBA, 0xC3]).unwrap();

        for name in ["bin.dat", "gbk.txt"] {
            let v = call(
                &t,
                FILE_READ_TOOL,
                &json!({ "path": path_arg(&work.join(name)) }).to_string(),
            )
            .await;
            assert_eq!(v["ok"], false, "{name}: {v}");
            assert_eq!(v["kind"], "unsupported", "{name}: {v}");
            assert_eq!(v["error"], "这不是 UTF-8 文本文件", "{name}: {v}");
        }
        let _ = std::fs::remove_dir_all(&work);
    }

    /// 同一凭据路径经直连、软链、`..`、重复斜杠四种形态都被拒，
    /// 且被拒内容不进结果。
    #[tokio::test]
    async fn file_read_rejects_secret_through_symlink_dotdot_and_double_slash() {
        let data = tmpdir("file-secret-data");
        let home = tmpdir("file-secret-home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir_all(home.join("sub")).unwrap();
        let secret = home.join(".ssh").join("id_rsa");
        std::fs::write(&secret, FILE_SECRET_SENTINEL).unwrap();
        std::os::unix::fs::symlink(&secret, home.join("innocent.txt")).unwrap();
        let t = tools_at(data);

        let forms = [
            path_arg(&secret),
            path_arg(&home.join("innocent.txt")),
            path_arg(&home.join("sub").join("..").join(".ssh").join("id_rsa")),
            format!("{}//.ssh//id_rsa", home.display()),
        ];
        for path in forms {
            let v = call(&t, FILE_READ_TOOL, &json!({ "path": path }).to_string()).await;
            assert_eq!(v["ok"], false, "{path}: {v}");
            assert_eq!(v["kind"], "secret", "{path}: {v}");
            assert_eq!(v["error"], SECRET_FILE_MESSAGE, "{path}: {v}");
            assert!(
                !v.to_string().contains(FILE_SECRET_SENTINEL),
                "{path} 的结果里出现了凭据内容：{v}"
            );
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `master.key` 经软链、`..`、重复斜杠都是 forbidden，不会变成 secret 或可读。
    #[tokio::test]
    async fn file_read_forbidden_survives_symlink_dotdot_and_double_slash() {
        let data = tmpdir("file-forbidden-data");
        std::fs::create_dir_all(data.join("sub")).unwrap();
        std::fs::write(data.join("master.key"), FILE_SECRET_SENTINEL).unwrap();
        let work = tmpdir("file-forbidden-links");
        std::os::unix::fs::symlink(data.join("master.key"), work.join("link.key")).unwrap();
        let t = tools_at(data.clone());

        let forms = [
            path_arg(&data.join("master.key")),
            path_arg(&work.join("link.key")),
            path_arg(&data.join("sub").join("..").join("master.key")),
            format!("{}//master.key", data.display()),
        ];
        for path in forms {
            let v = call(&t, FILE_READ_TOOL, &json!({ "path": path }).to_string()).await;
            assert_eq!(v["ok"], false, "{path}: {v}");
            assert_eq!(v["kind"], "forbidden", "{path}: {v}");
            assert_eq!(v["error"], "该路径受面板保护", "{path}: {v}");
            assert!(
                !v.to_string().contains(FILE_SECRET_SENTINEL),
                "{path} 的结果里出现了内容：{v}"
            );
        }
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// `.pem` 不在扩展名清单里，但内容是私钥——内容检查必须兜住。
    #[tokio::test]
    async fn file_read_rejects_private_key_content_in_a_plain_pem() {
        let t = tools();
        let work = tmpdir("file-read-pem");
        let pem = format!(
            "-----BEGIN RSA PRIVATE KEY-----\n{FILE_SECRET_SENTINEL}\n-----END RSA PRIVATE KEY-----\n"
        );
        std::fs::write(work.join("bundle.pem"), &pem).unwrap();
        std::fs::write(
            work.join("chain.pem"),
            "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n",
        )
        .unwrap();

        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("bundle.pem")) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "secret", "{v}");
        assert!(v["error"].as_str().unwrap().contains("私钥"), "{v}");
        assert!(!v.to_string().contains(FILE_SECRET_SENTINEL));

        // 证书链不是私钥，照常可读。
        let ok = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work.join("chain.pem")) }).to_string(),
        )
        .await;
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["data"]["count"], 3);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[tokio::test]
    async fn file_read_directory_is_not_found() {
        let t = tools();
        let work = tmpdir("file-read-dir");
        let v = call(
            &t,
            FILE_READ_TOOL,
            &json!({ "path": path_arg(&work) }).to_string(),
        )
        .await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "not_found", "{v}");
        let _ = std::fs::remove_dir_all(&work);
    }

    // ---------------- M17-02：kind: secret 的剧本不得被 Agent 提议 ----------------

    const M17_SECRET_SENTINEL: &str = "ZAOBOT-DB-SENTINEL-9f3a";

    const M17_SECRET_CUSTOM: &str = r#"
id: m17_secret_prop
name: M17 口令提议
params:
  - name: user
    kind: string
  - name: password
    kind: secret
steps:
  - id: stat
    action: dir_stat
    args: { path: /tmp }
"#;

    /// `kind: secret` 走专门的拒绝文案：必须排在通用敏感检查之前。
    #[tokio::test]
    async fn secret_kind_proposal_is_rejected_before_dry_run() {
        let t = tools();
        t.db.upsert_custom_playbook("m17_secret_prop", M17_SECRET_CUSTOM)
            .unwrap();
        let out = t
            .call_json(
                PROPOSE_TOOL,
                &json!({
                    "playbook_id": "m17_secret_prop",
                    "params": { "user": "app", "password": M17_SECRET_SENTINEL },
                    "reason": "建一个数据库用户"
                })
                .to_string(),
            )
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "bad_args");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains(SECRET_PROPOSAL_REJECTED),
            "{}",
            v["error"]
        );
        assert!(
            v["error"].as_str().unwrap().contains("「数据库」页"),
            "{}",
            v["error"]
        );
        assert!(!out.contains(M17_SECRET_SENTINEL));
        assert!(t.db.list_drafts(None, 10).unwrap().is_empty());

        let audit = t.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "draft_rejected")
            .expect("拒绝也要写审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("m17_secret_prop"), "{detail}");
        assert!(detail.contains("secret_params_rejected"), "{detail}");
        assert!(!detail.contains(M17_SECRET_SENTINEL), "{detail}");
    }

    /// 内置 db_user_create 同样被拒：Agent 只能建议用户去「数据库」页。
    #[tokio::test]
    async fn builtin_db_user_create_proposal_is_rejected() {
        let t = tools();
        let out = t
            .call_json(
                PROPOSE_TOOL,
                &json!({
                    "playbook_id": "db_user_create",
                    "params": { "user": "app", "password": M17_SECRET_SENTINEL },
                    "reason": "建用户"
                })
                .to_string(),
            )
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains(SECRET_PROPOSAL_REJECTED),
            "{}",
            v["error"]
        );
        assert!(t.db.list_drafts(None, 10).unwrap().is_empty());
    }

    /// 没有口令的 db_create 仍然可以提议：预演只出语句、不连数据库。
    #[tokio::test]
    async fn non_secret_db_create_proposal_is_created() {
        let t = tools();
        let out = t
            .call_json(
                PROPOSE_TOOL,
                &json!({
                    "playbook_id": "db_create",
                    "params": { "database": "app" },
                    "reason": "用户要求新建一个库"
                })
                .to_string(),
            )
            .await;
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["playbook_id"], "db_create");
        let plan = v["data"]["plan"].to_string();
        assert!(plan.contains("CREATE DATABASE app"), "{plan}");
        assert_eq!(t.db.list_drafts(None, 10).unwrap().len(), 1);
    }

    // ---------------- M17-04：数据库只读工具 ----------------

    /// 带连接解析器的工具集。Resolver 与工具用同一个 MockRunner，
    /// 因此 `database_list` 的 SQL 输出由测试脚本决定。
    fn tools_with_db_runner(mock: Arc<MockRunner>) -> AgentTools {
        let db = Db::open_memory().unwrap();
        let key = Arc::new(zaobot_core::MasterKey::ephemeral().unwrap());
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let resolver = Arc::new(crate::state::DbSecretResolver::new(
            runner.clone(),
            db.clone(),
            key,
        ));
        let engine = Arc::new(Engine::new(runner.clone()));
        engine.set_db_resolver(resolver);
        let system = Arc::new(ToolRegistry::new(zaobot_tools::ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner,
        )));
        let data_dir = std::env::temp_dir().join(format!(
            "zaobot-bot-db-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&data_dir).unwrap();
        AgentTools::new(
            system,
            db,
            engine,
            "admin",
            data_dir,
            AgentPermission::Bypass,
            Arc::new(AsyncMutex::new(())),
        )
    }

    #[test]
    fn database_tools_are_visible_read_only_and_sql_is_forbidden() {
        let t = tools();
        let specs = t.specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        assert!(names.contains(&DATABASE_LIST_TOOL), "{names:?}");
        assert!(names.contains(&DATABASE_USERS_TOOL), "{names:?}");
        assert_eq!(names.len(), 23, "7 个系统工具 + 16 个 Agent 工具");

        // 工具集里没有任何数据库写入口，也不接受 SQL 文本参数。
        for forbidden in [
            "database_create",
            "database_drop",
            "database_sql",
            "database_query",
            "database_grant",
        ] {
            assert!(!names.contains(&forbidden), "不该有 {forbidden}");
        }
        for spec in specs
            .iter()
            .filter(|s| [DATABASE_LIST_TOOL, DATABASE_USERS_TOOL].contains(&s.name.as_ref()))
        {
            assert!(
                spec.description.contains("不能执行 SQL"),
                "描述必须写明只读：{}",
                spec.description
            );
            assert!(
                spec.schema
                    .get("properties")
                    .and_then(|p| p.get("sql"))
                    .is_none(),
                "schema 里不能有 SQL 参数：{}",
                spec.schema
            );
        }
    }

    #[tokio::test]
    async fn database_list_returns_at_most_100_and_reports_truncation() {
        let mut out = String::new();
        for i in 0..150 {
            out.push_str(&format!("db{i}\t1\n"));
        }
        let t = tools_with_db_runner(Arc::new(MockRunner::new().stub_ok("mysql", &out)));
        let v = call(&t, DATABASE_LIST_TOOL, r#"{"sizes":true}"#).await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["engine"], "mysql");
        assert_eq!(v["data"]["count"], 100);
        assert_eq!(v["data"]["total"], 150);
        assert_eq!(v["data"]["truncated"], true);
        assert_eq!(v["data"]["items"][0]["name"], "db0");
        assert_eq!(v["data"]["items"][0]["bytes"], 1024 * 1024);
        assert!(
            v["data"]["note"].as_str().unwrap().contains("不能执行 SQL"),
            "{v}"
        );
    }

    #[tokio::test]
    async fn database_users_maps_mysql_host_and_superuser() {
        let t = tools_with_db_runner(Arc::new(
            MockRunner::new().stub_ok("mysql", "root\tlocalhost\napp\t%\n"),
        ));
        let v = call(&t, DATABASE_USERS_TOOL, "{}").await;
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["data"]["items"][0]["name"], "root");
        assert_eq!(v["data"]["items"][0]["host"], "localhost");
        assert_eq!(v["data"]["items"][0]["superuser"], true);
        assert_eq!(v["data"]["items"][1]["superuser"], false);
    }

    /// 没有解析器（旧测试夹具 / 配置漏了）时两个工具都是 unavailable，
    /// 不能让模型以为「数据库里什么都没有」。
    #[tokio::test]
    async fn database_tools_are_unavailable_without_a_resolver() {
        let t = tools();
        for tool in [DATABASE_LIST_TOOL, DATABASE_USERS_TOOL] {
            let v = call(&t, tool, "{}").await;
            assert_eq!(v["ok"], false, "{tool}: {v}");
            assert_eq!(v["kind"], "unavailable", "{tool}: {v}");
        }
    }

    #[tokio::test]
    async fn database_list_unknown_connection_is_unavailable() {
        let t = tools_with_db_runner(Arc::new(MockRunner::new()));
        let v = call(&t, DATABASE_LIST_TOOL, r#"{"connection":"d_missing"}"#).await;
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["kind"], "unavailable", "{v}");
        assert!(
            v["error"].as_str().unwrap().contains("不存在"),
            "{}",
            v["error"]
        );
    }

    #[tokio::test]
    async fn database_tools_reject_sql_arguments() {
        let t = tools_with_db_runner(Arc::new(MockRunner::new()));
        for tool in [DATABASE_LIST_TOOL, DATABASE_USERS_TOOL] {
            let v = call(&t, tool, r#"{"sql":"DROP DATABASE app"}"#).await;
            assert_eq!(v["ok"], false, "{tool}: {v}");
            assert_eq!(v["kind"], "bad_args", "{tool}: {v}");
        }
    }

    #[tokio::test]
    async fn bot_default_policy_cannot_be_elevated_by_bypass_request() {
        let t = tools();
        let bounded = tools().with_bot_policy(
            Some("bot_default_1".into()),
            EffectiveCapabilities {
                can_propose: true,
                can_execute_low_risk: false,
                can_execute_dangerous: false,
            },
        );
        let specs = bounded.specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        assert!(names.contains(&PROPOSE_TOOL));
        assert!(!names.contains(&RUN_TOOL));
        let out = call(
            &bounded,
            RUN_TOOL,
            r#"{"playbook_id":"backup_dir","params":{},"reason":"x"}"#,
        )
        .await;
        assert_eq!(out["kind"], "permission_denied");
        assert!(t.db.list_runs(5).unwrap().is_empty());
    }

    #[test]
    fn bot_secret_shapes_are_removed_from_tool_output() {
        for secret in [
            "zb_OUTPUT_CANARY",
            "sk-output-canary",
            "ghp_output_canary",
            "AKIAOUTPUTCANARY",
        ] {
            assert!(crate::routes_bots::contains_secret_shape(secret));
            assert_eq!(
                crate::routes_bots::redact_secret_shapes(&format!("value={secret} rest")),
                "value=<redacted> rest"
            );
        }
        assert_eq!(
            crate::routes_bots::redact_secret_shapes("risk-aware task-force"),
            "risk-aware task-force"
        );
        assert_eq!(
            crate::routes_bots::redact_secret_shapes(
                "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----"
            ),
            "<redacted>"
        );
        assert_eq!(
            crate::routes_bots::redact_secret_shapes(
                "prefix -----BEGIN PRIVATE KEY-----\nPEM_BODY_CANARY\n-----END PRIVATE KEY----- suffix"
            ),
            "prefix <redacted> suffix"
        );
        assert_eq!(
            crate::routes_bots::redact_secret_shapes(
                "prefix -----BEGIN PRIVATE KEY-----\nPEM_BODY_CANARY suffix"
            ),
            "prefix <redacted>"
        );
    }

    #[tokio::test]
    async fn bot_run_redacts_secret_shapes_in_params_report_http_and_audit() {
        let dir = tmpdir("bot-run-secret-shapes");
        let db = Db::open_memory().unwrap();
        db.create_user("admin", "h", false).unwrap();
        db.upsert_custom_playbook("bot_secret_shapes", &format!("id: bot_secret_shapes\nname: Secret shapes\nparams:\n  - name: keep\n    kind: string\nsteps:\n  - id: fail\n    action: dir_stat\n    args:\n      path: \"{}\"\n", "/definitely-missing-zaobot-canary")).unwrap();
        db.ensure_default_bot(1).unwrap();
        let t = tools_with_db(db.clone(), dir.clone()).with_bot_policy(
            Some("bot_default_1".into()),
            EffectiveCapabilities {
                can_propose: true,
                can_execute_low_risk: true,
                can_execute_dangerous: false,
            },
        );
        for canary in [
            "zb_ENGINE_CANARY",
            "sk-engine-canary",
            "ghp_engine_canary",
            "AKIAENGINECANARY",
            "-----BEGIN PRIVATE KEY-----\nABC\n-----END PRIVATE KEY-----",
        ] {
            let raw = serde_json::json!({
                "playbook_id": "bot_secret_shapes",
                "params": { "keep": canary },
                "reason": "check",
            })
            .to_string();
            let out = call(&t, RUN_TOOL, &raw).await;
            let text = out.to_string();
            assert!(!text.contains(canary), "tool response leaked: {text}");
            assert_eq!(out["ok"], true, "run failed: {out}");
            let runs = db.list_runs(1).unwrap();
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].bot_id.as_deref(), Some("bot_default_1"));
            assert!(!runs[0].params.contains(canary), "stored params leaked");
            assert!(!runs[0].report.contains(canary), "stored report leaked");
            let audit = db.recent_audit(20).unwrap();
            let detail = audit
                .iter()
                .find(|entry| entry.action == "playbook_run")
                .unwrap()
                .detail
                .as_deref()
                .unwrap_or("");
            assert!(!detail.contains(canary), "audit leaked");
            assert!(detail.contains("bot=bot_default_1"), "{detail}");
            let latest = db.list_runs(1).unwrap().remove(0);
            db.finish_run(&latest.id, "cancelled", "[]").unwrap();
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bot_hidden_proposal_is_rejected_before_dispatch() {
        let t = tools().with_bot_policy(
            Some("bot_x".into()),
            EffectiveCapabilities {
                can_propose: false,
                can_execute_low_risk: true,
                can_execute_dangerous: false,
            },
        );
        let out = call(
            &t,
            PROPOSE_TOOL,
            r#"{"playbook_id":"backup_dir","params":{},"reason":"x"}"#,
        )
        .await;
        assert_eq!(out["kind"], "permission_denied");
        assert!(t.db.list_drafts(None, 5).unwrap().is_empty());
    }

    #[tokio::test]
    async fn bot_every_advertised_tool_passes_the_dispatch_gate() {
        let t = tools();
        for spec in t.specs() {
            let name = spec.name.as_ref();
            assert!(
                t.tool_allowed(name),
                "advertised tool {} was rejected",
                spec.name
            );
        }
    }

    #[tokio::test]
    async fn bot_dangerous_ceiling_still_rejects_reauth_without_side_effect() {
        let dir = tmpdir("bot-reauth");
        let db = Db::open_memory().unwrap();
        db.upsert_custom_playbook("bot_reauth", "id: bot_reauth\nname: Reauth\nsteps:\n  - id: toggle\n    name: Toggle\n    action: firewall_toggle\n    args:\n      manager: ufw\n      enable: \"false\"\n").unwrap();
        let t = tools_with_db(db.clone(), dir.clone()).with_bot_policy(
            Some("bot_x".into()),
            EffectiveCapabilities {
                can_propose: true,
                can_execute_low_risk: false,
                can_execute_dangerous: true,
            },
        );
        let out = call(
            &t,
            RUN_TOOL,
            r#"{"playbook_id":"bot_reauth","params":{},"reason":"test"}"#,
        )
        .await;
        assert_eq!(out["kind"], "permission_denied", "{out}");
        assert!(db.list_runs(5).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bot_run_records_bot_id_and_scoped_queries_hide_other_runs() {
        let dir = tmpdir("bot-run-scope");
        let db = Db::open_memory().unwrap();
        db.create_user("bot-owner", "h", false).unwrap();
        db.ensure_default_bot(1).unwrap();
        db.upsert_custom_playbook("bot_probe", &format!("id: bot_probe\nname: Probe\nsteps:\n  - id: stat\n    name: Stat\n    action: dir_stat\n    args:\n      path: \"{}\"\n", dir.display())).unwrap();
        let t = tools_with_db(db.clone(), dir.clone()).with_bot_policy(
            Some("bot_default_1".into()),
            EffectiveCapabilities {
                can_propose: true,
                can_execute_low_risk: true,
                can_execute_dangerous: false,
            },
        );
        let out = call(
            &t,
            RUN_TOOL,
            r#"{"playbook_id":"bot_probe","params":{},"reason":"test"}"#,
        )
        .await;
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(
            db.list_runs(1).unwrap()[0].bot_id.as_deref(),
            Some("bot_default_1")
        );
        let other = call(&t, RUN_DETAIL_TOOL, r#"{"run_id":"r_other"}"#).await;
        assert_eq!(other["kind"], "not_found");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn bot_reason_secret_is_rejected_without_echo_or_records() {
        let t = tools();
        for tool in [RUN_TOOL, PROPOSE_TOOL] {
            let out = call(
                &t,
                tool,
                r#"{"playbook_id":"backup_dir","params":{},"reason":"zb_should_never_appear"}"#,
            )
            .await;
            assert_eq!(out["kind"], "bad_args");
            assert!(!out.to_string().contains("zb_should_never_appear"));
        }
        assert!(t.db.list_drafts(None, 5).unwrap().is_empty());
    }

    #[tokio::test]
    async fn bot_dangerous_only_can_run_danger_but_not_low_risk() {
        let dir = tmpdir("bot-danger-only");
        let db = Db::open_memory().unwrap();
        db.upsert_custom_playbook("danger_only_probe", "id: danger_only_probe\nname: Danger\ndanger: true\nconfirm_only: true\nsteps:\n  - id: stat\n    name: Stat\n    action: dir_stat\n    args:\n      path: \"/tmp\"\n").unwrap();
        let bypass = tools_with_db(db.clone(), dir.clone()).with_bot_policy(
            None,
            EffectiveCapabilities {
                can_propose: true,
                can_execute_low_risk: false,
                can_execute_dangerous: true,
            },
        );
        assert!(bypass.specs().iter().any(|s| s.name.as_ref() == RUN_TOOL));
        let ok = call(
            &bypass,
            RUN_TOOL,
            r#"{"playbook_id":"danger_only_probe","params":{},"reason":"danger"}"#,
        )
        .await;
        assert_eq!(ok["ok"], true, "{ok}");
        let low = call(
            &bypass,
            RUN_TOOL,
            r#"{"playbook_id":"backup_dir","params":{},"reason":"low"}"#,
        )
        .await;
        assert_eq!(low["kind"], "permission_denied", "{low}");
        let read = tools_with_db_permission(db.clone(), dir.clone(), AgentPermission::Read)
            .with_bot_policy(
                None,
                EffectiveCapabilities {
                    can_propose: true,
                    can_execute_low_risk: false,
                    can_execute_dangerous: true,
                },
            );
        assert_eq!(
            call(
                &read,
                RUN_TOOL,
                r#"{"playbook_id":"danger_only_probe","params":{},"reason":"read"}"#
            )
            .await["kind"],
            "permission_denied"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    // ---------------- ZAO-MCP-02：只读连接器工具接入 Agent ----------------

    use crate::agent_approvals::{
        APPROVAL_TTL_SECS, ApprovalBroker, ApprovalDecision, DecideResult,
    };
    use crate::mcp_client::{McpAuth, encrypt_auth};
    use axum::Router;
    use axum::body::Bytes;
    use axum::extract::State as AxumState;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use std::sync::Mutex;

    const MCP_TEST_SCHEMA: &str = r#"{"type":"object","properties":{"q":{"type":"string"}}}"#;

    struct McpFixture {
        db: Db,
        key: Arc<MasterKey>,
        owner: i64,
        bot_id: String,
        dir: PathBuf,
    }

    impl McpFixture {
        fn new(tag: &str) -> Self {
            let db = Db::open_memory().unwrap();
            let owner = db.create_user("mcp-owner", "h", false).unwrap();
            Self {
                db,
                key: Arc::new(MasterKey::ephemeral().unwrap()),
                owner,
                bot_id: zaobot_core::db::default_bot_id(owner),
                dir: tmpdir(tag),
            }
        }

        fn connector(
            &self,
            status: &str,
            enabled: bool,
            endpoint: &str,
            auth_mode: &str,
            credential: Option<&[u8]>,
        ) -> String {
            let row = self
                .db
                .create_mcp_connector(
                    self.owner,
                    "工单系统",
                    endpoint,
                    auth_mode,
                    credential,
                    enabled,
                )
                .unwrap();
            self.db
                .set_mcp_connector_status(self.owner, &row.id, status, None, None)
                .unwrap();
            row.id
        }

        /// (name, read_only, allowed, input_schema)
        fn tools(&self, connector_id: &str, tools: &[(&str, Option<bool>, bool, &str)]) {
            let rows: Vec<(String, String, String, Option<bool>)> = tools
                .iter()
                .map(|(name, read_only, _allowed, schema)| {
                    (
                        (*name).to_string(),
                        format!("{name} 描述"),
                        (*schema).to_string(),
                        *read_only,
                    )
                })
                .collect();
            self.db
                .replace_mcp_connector_tools(self.owner, connector_id, &rows)
                .unwrap();
            for (name, _, allowed, _) in tools {
                if *allowed {
                    assert!(
                        self.db
                            .set_mcp_tool_allowed(self.owner, connector_id, name, true)
                            .unwrap()
                    );
                }
            }
        }

        fn grant(&self, connector_id: &str, enabled: bool) {
            assert!(
                self.db
                    .set_mcp_grant(self.owner, connector_id, &self.bot_id, enabled)
                    .unwrap()
            );
        }

        fn agent(&self) -> AgentTools {
            tools_with_db(self.db.clone(), self.dir.clone())
                .with_bot_policy(Some(self.bot_id.clone()), EffectiveCapabilities::default())
                .with_mcp(self.owner, self.key.clone())
        }

        /// One session computer + its automatic connector + a granted read
        /// tool, left `connected` and allowlisted.
        fn session_computer(&self, session_id: &str, slot: i64) -> (String, String) {
            let computer = self
                .db
                .create_computer(
                    self.owner,
                    &format!("对话 · 测试 {slot}"),
                    Some(&self.bot_id),
                    Some(session_id),
                    "process",
                    &format!(":{}", 120 + slot),
                    8800 + slot,
                    6080 + slot,
                    5900 + slot,
                    None,
                    "",
                    None,
                    None,
                    None,
                )
                .unwrap();
            let connector = self
                .db
                .create_computer_connector(
                    self.owner,
                    &computer.id,
                    &format!("云电脑：测试 {slot}"),
                    &format!("http://127.0.0.1:{}/mcp", 8800 + slot),
                    b"ciphertext",
                )
                .unwrap();
            self.db
                .set_computer_connector(self.owner, &computer.id, &connector.id)
                .unwrap();
            assert!(
                self.db
                    .set_mcp_grant(self.owner, &connector.id, &self.bot_id, true)
                    .unwrap()
            );
            let tool = format!("read_{slot}");
            self.db
                .replace_mcp_connector_tools_with_default(
                    self.owner,
                    &connector.id,
                    &[(
                        tool.clone(),
                        "read".into(),
                        MCP_TEST_SCHEMA.into(),
                        Some(true),
                    )],
                    true,
                )
                .unwrap();
            let mut row = self
                .db
                .get_mcp_connector(self.owner, &connector.id)
                .unwrap()
                .unwrap();
            row.enabled = true;
            row.status = "connected".into();
            self.db.update_mcp_connector(&row).unwrap();
            (connector.id, tool)
        }

        fn spec_names(&self) -> Vec<String> {
            self.agent()
                .specs()
                .into_iter()
                .filter(|s| s.name.starts_with(MCP_TOOL_PREFIX))
                .map(|s| s.name.into_owned())
                .collect()
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum McpMockMode {
        Ok,
        ToolError,
    }

    #[derive(Clone)]
    struct McpMock {
        seen: Arc<Mutex<Vec<(String, String, String)>>>,
        mode: McpMockMode,
    }

    async fn mcp_mock_handler(
        AxumState(state): AxumState<McpMock>,
        headers: HeaderMap,
        body: Bytes,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        let request: Value = serde_json::from_slice(&body).unwrap();
        let id = request["id"].clone();
        match request["method"].as_str().unwrap_or("") {
            "initialize" => {
                // 任何 MCP 请求都记一笔（工具名用 `<initialize>`），
                // 这样「未批准的调用不接触连接器」能覆盖会话建立阶段。
                state.seen.lock().unwrap().push((
                    headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string(),
                    "<initialize>".to_string(),
                    String::new(),
                ));
                let mut response = axum::Json(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "serverInfo": {"name": "mock"},
                    },
                }))
                .into_response();
                response.headers_mut().insert(
                    "mcp-session-id",
                    axum::http::HeaderValue::from_static("sess-agent"),
                );
                response
            }
            "notifications/initialized" => axum::http::StatusCode::ACCEPTED.into_response(),
            "tools/call" => {
                state.seen.lock().unwrap().push((
                    headers
                        .get("authorization")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_string(),
                    request["params"]["name"].as_str().unwrap_or("").to_string(),
                    request["params"]["arguments"].to_string(),
                ));
                let result = if state.mode == McpMockMode::ToolError {
                    json!({
                        "content": [{"type": "text", "text": "boom"}],
                        "isError": true,
                    })
                } else {
                    json!({
                        "content": [{"type": "text", "text": "mocked ok"}],
                        "isError": false,
                    })
                };
                axum::Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
            }
            other => (
                axum::http::StatusCode::BAD_REQUEST,
                format!("unknown method {other}"),
            )
                .into_response(),
        }
    }

    async fn start_mcp_mock(
        mode: McpMockMode,
    ) -> (String, Arc<Mutex<Vec<(String, String, String)>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/mcp", post(mcp_mock_handler))
            .with_state(McpMock {
                seen: seen.clone(),
                mode,
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/mcp"), seen)
    }

    #[test]
    fn mcp_tool_spec_name_sanitizes_and_bounds_every_part() {
        assert_eq!(
            mcp_tool_spec_name("mcp_0123456789abcdef", "read_file"),
            "mcp_0123456789abcdef_read_file"
        );
        assert_eq!(
            mcp_tool_spec_name("mcp_0123456789abcdef", "read file!?"),
            "mcp_0123456789abcdef_read_file__"
        );
        assert_eq!(
            mcp_tool_spec_name("mcp_0123456789abcdef", ""),
            "mcp_0123456789abcdef_tool"
        );
        assert_eq!(
            mcp_tool_spec_name("mcp_0123456789abcdef", "a-b_c.D"),
            "mcp_0123456789abcdef_a-b_c_D"
        );
        let long_tool = "x".repeat(100);
        let bounded = mcp_tool_spec_name("mcp_0123456789abcdef", &long_tool);
        assert_eq!(bounded, format!("mcp_0123456789abcdef_{}", "x".repeat(40)));
        assert!(bounded.len() <= MCP_TOOL_NAME_MAX);
        // 连接器 id 不带 `mcp_` 前缀时原样取前 16 位。
        assert_eq!(
            mcp_tool_spec_name("abcdefghijklmnopqrstuv", "t"),
            "mcp_abcdefghijklmnop_t"
        );
        let long_id = format!("mcp_{}", "y".repeat(40));
        assert_eq!(
            mcp_tool_spec_name(&long_id, "t"),
            format!("mcp_{}_t", "y".repeat(16))
        );
    }

    #[tokio::test]
    async fn mcp_specs_expose_allowed_granted_and_connected_tools_of_every_risk() {
        let fx = McpFixture::new("mcp-gate");
        // 回环 + 关闭端口：只读工具会走到连接器错误，不会碰真实网络。
        let ok = fx.connector("connected", true, "http://127.0.0.1:1/mcp", "none", None);
        fx.tools(
            &ok,
            &[
                ("read_a", Some(true), true, MCP_TEST_SCHEMA),
                ("write_b", Some(false), true, MCP_TEST_SCHEMA),
                ("unknown_c", None, true, MCP_TEST_SCHEMA),
                ("not_allowed_d", Some(true), false, MCP_TEST_SCHEMA),
            ],
        );
        fx.grant(&ok, true);

        let errored = fx.connector("error", true, "https://example.com/err", "none", None);
        fx.tools(&errored, &[("read_e", Some(true), true, MCP_TEST_SCHEMA)]);
        fx.grant(&errored, true);

        let disabled = fx.connector("connected", false, "https://example.com/off", "none", None);
        fx.tools(&disabled, &[("read_f", Some(true), true, MCP_TEST_SCHEMA)]);
        fx.grant(&disabled, true);

        let ungranted = fx.connector(
            "connected",
            true,
            "https://example.com/ungranted",
            "none",
            None,
        );
        fx.tools(&ungranted, &[("read_g", Some(true), true, MCP_TEST_SCHEMA)]);

        assert_eq!(
            fx.spec_names(),
            vec![
                mcp_tool_spec_name(&ok, "read_a"),
                mcp_tool_spec_name(&ok, "unknown_c"),
                mcp_tool_spec_name(&ok, "write_b"),
            ],
            "allow+grant+connected+enabled 的工具都出现（按工具名排序）"
        );
        let t = fx.agent();
        let specs = t.specs();
        let spec = specs
            .iter()
            .find(|s| s.name.as_ref() == mcp_tool_spec_name(&ok, "read_a"))
            .expect("缺 MCP 工具规格");
        assert!(
            spec.description.starts_with("[MCP 外部工具] 工单系统："),
            "{}",
            spec.description
        );
        assert!(spec.description.contains("read_a 描述"));
        assert_eq!(spec.schema["properties"]["q"]["type"], "string");
        for tool in ["write_b", "unknown_c"] {
            let spec = specs
                .iter()
                .find(|s| s.name.as_ref() == mcp_tool_spec_name(&ok, tool))
                .unwrap_or_else(|| panic!("缺 {tool} 规格"));
            assert!(
                spec.description
                    .starts_with("[MCP 外部工具 · 需逐次批准] 工单系统："),
                "{tool}: {}",
                spec.description
            );
        }

        // 被门控过滤的工具即使模型直接点名调用也必须被拒。
        for (connector, tool) in [
            (&ok, "not_allowed_d"),
            (&errored, "read_e"),
            (&disabled, "read_f"),
            (&ungranted, "read_g"),
        ] {
            let name = mcp_tool_spec_name(connector, tool);
            let out = call(&t, &name, "{}").await;
            assert_eq!(out["ok"], false, "{out}");
            assert_eq!(out["kind"], "permission_denied", "{tool}: {out}");
        }
        // 写/未知工具可见可调用，但没有审批入口时一律拒绝，不会静默执行。
        for tool in ["write_b", "unknown_c"] {
            let out = call(&t, &mcp_tool_spec_name(&ok, tool), "{}").await;
            assert_eq!(out["ok"], false, "{out}");
            assert_eq!(out["kind"], "approval_denied", "{tool}: {out}");
        }
        // 只读工具不受影响：连接器未真正可达时也走连接器错误，而不是审批错误。
        let out = call(&t, &mcp_tool_spec_name(&ok, "read_a"), "{}").await;
        assert_eq!(out["kind"], "connector_error", "{out}");
    }

    #[test]
    fn mcp_specs_only_expose_the_current_sessions_computer_tools() {
        fn mcp_names(tools: &AgentTools) -> Vec<String> {
            tools
                .specs()
                .into_iter()
                .filter(|s| s.name.starts_with(MCP_TOOL_PREFIX))
                .map(|s| s.name.into_owned())
                .collect()
        }

        let fx = McpFixture::new("mcp-session-scope");
        let s1 = fx
            .db
            .create_agent_session_for_bot(fx.owner, "一", None, &fx.bot_id)
            .unwrap();
        let s2 = fx
            .db
            .create_agent_session_for_bot(fx.owner, "二", None, &fx.bot_id)
            .unwrap();
        let (c1, t1) = fx.session_computer(&s1.id, 0);
        let (c2, t2) = fx.session_computer(&s2.id, 1);
        let manual = fx.connector(
            "connected",
            true,
            "https://example.com/manual",
            "none",
            None,
        );
        fx.tools(
            &manual,
            &[("manual_read", Some(true), true, MCP_TEST_SCHEMA)],
        );
        fx.grant(&manual, true);

        let without_session = mcp_names(&fx.agent());
        assert!(
            !without_session.contains(&mcp_tool_spec_name(&c1, &t1))
                && !without_session.contains(&mcp_tool_spec_name(&c2, &t2)),
            "无会话上下文不能看到会话电脑工具：{without_session:?}"
        );
        assert!(without_session.contains(&mcp_tool_spec_name(&manual, "manual_read")));

        let in_s1 = mcp_names(&fx.agent().with_session(Some(s1.id.clone())));
        assert!(in_s1.contains(&mcp_tool_spec_name(&c1, &t1)));
        assert!(!in_s1.contains(&mcp_tool_spec_name(&c2, &t2)));
        assert!(in_s1.contains(&mcp_tool_spec_name(&manual, "manual_read")));

        let in_s2 = mcp_names(&fx.agent().with_session(Some(s2.id.clone())));
        assert!(in_s2.contains(&mcp_tool_spec_name(&c2, &t2)));
        assert!(!in_s2.contains(&mcp_tool_spec_name(&c1, &t1)));

        // Cross-session recheck fails even when the model guesses the spec name.
        let t = fx.agent().with_session(Some(s2.id.clone()));
        assert!(
            t.mcp_authorized_tool(&mcp_tool_spec_name(&c1, &t1))
                .is_none(),
            "跨会话工具复核必须失败"
        );
        assert!(
            t.mcp_authorized_tool(&mcp_tool_spec_name(&c2, &t2))
                .is_some()
        );
    }

    #[tokio::test]
    async fn mcp_specs_are_capped_at_50_in_stable_order() {
        let fx = McpFixture::new("mcp-cap");
        let conn = fx.connector("connected", true, "https://example.com/mcp", "none", None);
        let names: Vec<String> = (0..55).map(|i| format!("tool_{i:02}")).collect();
        let rows: Vec<(String, String, String, Option<bool>)> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    "d".to_string(),
                    "{\"type\":\"object\"}".to_string(),
                    Some(true),
                )
            })
            .collect();
        fx.db
            .replace_mcp_connector_tools(fx.owner, &conn, &rows)
            .unwrap();
        for name in &names {
            assert!(
                fx.db
                    .set_mcp_tool_allowed(fx.owner, &conn, name, true)
                    .unwrap()
            );
        }
        fx.grant(&conn, true);

        let got = fx.spec_names();
        assert_eq!(got.len(), MCP_MAX_TOOL_SPECS);
        assert_eq!(got.first().unwrap(), &mcp_tool_spec_name(&conn, "tool_00"));
        assert_eq!(got.last().unwrap(), &mcp_tool_spec_name(&conn, "tool_49"));
        assert!(!got.iter().any(|name| name.ends_with("tool_50")));
    }

    /// 反解必须与规格列表用同一个 50 上限：第 51 个工具没出现在列表里，
    /// 猜名字也不能调用。
    #[tokio::test]
    async fn mcp_tool_beyond_the_cap_is_not_callable_by_guessing_its_name() {
        let fx = McpFixture::new("mcp-cap-guess");
        let conn = fx.connector("connected", true, "https://example.com/mcp", "none", None);
        let names: Vec<String> = (0..51).map(|i| format!("tool_{i:02}")).collect();
        let rows: Vec<(String, String, String, Option<bool>)> = names
            .iter()
            .map(|name| {
                (
                    name.clone(),
                    "d".to_string(),
                    "{\"type\":\"object\"}".to_string(),
                    Some(true),
                )
            })
            .collect();
        fx.db
            .replace_mcp_connector_tools(fx.owner, &conn, &rows)
            .unwrap();
        for name in &names {
            assert!(
                fx.db
                    .set_mcp_tool_allowed(fx.owner, &conn, name, true)
                    .unwrap()
            );
        }
        fx.grant(&conn, true);

        let t = fx.agent();
        let specs = fx.spec_names();
        assert_eq!(specs.len(), MCP_MAX_TOOL_SPECS);
        assert_eq!(
            specs.first().unwrap(),
            &mcp_tool_spec_name(&conn, "tool_00")
        );
        assert_eq!(specs.last().unwrap(), &mcp_tool_spec_name(&conn, "tool_49"));
        let hidden = mcp_tool_spec_name(&conn, "tool_50");
        assert!(!specs.contains(&hidden));
        let out = call(&t, &hidden, "{}").await;
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["kind"], "permission_denied", "{out}");
    }

    #[test]
    fn mcp_spec_description_is_bounded_and_non_object_schema_falls_back() {
        let fx = McpFixture::new("mcp-spec-shape");
        let conn = fx.connector("connected", true, "https://example.com/mcp", "none", None);
        let long_desc = "描".repeat(800);
        let rows = vec![
            (
                "odd_schema".to_string(),
                long_desc,
                "[]".to_string(),
                Some(true),
            ),
            (
                "normal".to_string(),
                "正常".to_string(),
                MCP_TEST_SCHEMA.to_string(),
                Some(true),
            ),
        ];
        fx.db
            .replace_mcp_connector_tools(fx.owner, &conn, &rows)
            .unwrap();
        fx.db
            .set_mcp_tool_allowed(fx.owner, &conn, "odd_schema", true)
            .unwrap();
        fx.db
            .set_mcp_tool_allowed(fx.owner, &conn, "normal", true)
            .unwrap();
        fx.grant(&conn, true);

        let specs = fx.agent().specs();
        let odd = specs
            .iter()
            .find(|s| s.name.as_ref() == mcp_tool_spec_name(&conn, "odd_schema"))
            .expect("缺 odd_schema 规格");
        assert!(
            odd.description.chars().count() <= MCP_TOOL_DESCRIPTION_MAX,
            "描述必须截断：{}",
            odd.description.chars().count()
        );
        assert!(odd.description.starts_with("[MCP 外部工具] 工单系统："));
        assert_eq!(odd.schema, json!({"type": "object", "properties": {}}));
        let normal = specs
            .iter()
            .find(|s| s.name.as_ref() == mcp_tool_spec_name(&conn, "normal"))
            .expect("缺 normal 规格");
        assert_eq!(normal.schema["properties"]["q"]["type"], "string");
    }

    #[tokio::test]
    async fn mcp_spec_collision_skips_later_and_reverse_mapping_picks_first_row() {
        let fx = McpFixture::new("mcp-collision");
        // 本机回环端点：反解成功后 McpClient 会在发请求前因工具名含 `.` 报协议错误，
        // 不会真的连接。
        let conn = fx.connector("connected", true, "http://127.0.0.1:1/mcp", "none", None);
        let rows = vec![
            (
                "read.file".to_string(),
                "d".to_string(),
                MCP_TEST_SCHEMA.to_string(),
                Some(true),
            ),
            (
                "read_file".to_string(),
                "d".to_string(),
                MCP_TEST_SCHEMA.to_string(),
                Some(true),
            ),
        ];
        fx.db
            .replace_mcp_connector_tools(fx.owner, &conn, &rows)
            .unwrap();
        for name in ["read.file", "read_file"] {
            fx.db
                .set_mcp_tool_allowed(fx.owner, &conn, name, true)
                .unwrap();
        }
        fx.grant(&conn, true);

        let mut names = fx.spec_names();
        assert_eq!(names.len(), 1, "同名规格只保留第一个：{names:?}");
        assert_eq!(names.remove(0), mcp_tool_spec_name(&conn, "read.file"));

        let t = fx.agent();
        let out = call(&t, &mcp_tool_spec_name(&conn, "read.file"), "{}").await;
        assert_eq!(out["kind"], "connector_error", "{out}");
        assert_eq!(
            out["error"], "工具名不合法",
            "反解必须命中排序第一的真实工具名：{out}"
        );
    }

    #[tokio::test]
    async fn mcp_call_success_returns_envelope_and_audits_without_args_or_credentials() {
        const CANARY: &str = "MCP-AUDIT-CANARY-7f3a";
        const TOKEN: &str = "mcp-bearer-secret-42";
        let fx = McpFixture::new("mcp-call-ok");
        let (endpoint, seen) = start_mcp_mock(McpMockMode::Ok).await;
        let blob = encrypt_auth(fx.key.as_ref(), &McpAuth::Bearer(TOKEN.into())).unwrap();
        let conn = fx.connector("connected", true, &endpoint, "bearer", Some(&blob));
        fx.tools(&conn, &[("read_file", Some(true), true, MCP_TEST_SCHEMA)]);
        fx.grant(&conn, true);

        let t = fx.agent();
        let name = mcp_tool_spec_name(&conn, "read_file");
        assert!(t.specs().iter().any(|s| s.name.as_ref() == name.as_str()));
        let out = call(&t, &name, &format!(r#"{{"query":"{CANARY}"}}"#)).await;
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["tool"], name, "{out}");
        assert_eq!(out["data"]["content"][0]["text"], "mocked ok");

        let seen = seen.lock().unwrap().clone();
        let call_seen = seen
            .iter()
            .find(|(_, tool, _)| tool == "read_file")
            .expect("mock 未收到 tools/call");
        assert_eq!(call_seen.0, format!("Bearer {TOKEN}"));
        assert!(
            call_seen.2.contains(CANARY),
            "参数应原样交给连接器：{}",
            call_seen.2
        );

        let audit = fx.db.recent_audit(50).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "mcp_tool_call")
            .expect("缺 mcp_tool_call 审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains(&format!("bot={}", fx.bot_id)), "{detail}");
        assert!(detail.contains(&format!("connector={conn}")), "{detail}");
        assert!(detail.contains(&format!("tool={name}")), "{detail}");
        assert!(detail.contains("ok=true"), "{detail}");
        assert!(!detail.contains(CANARY), "审计不能带参数: {detail}");
        assert!(!detail.contains(TOKEN), "审计不能带凭据: {detail}");
    }

    #[tokio::test]
    async fn mcp_call_tool_error_returns_tool_error_envelope() {
        let fx = McpFixture::new("mcp-call-tool-error");
        let (endpoint, _seen) = start_mcp_mock(McpMockMode::ToolError).await;
        let conn = fx.connector("connected", true, &endpoint, "none", None);
        fx.tools(&conn, &[("explode", Some(true), true, MCP_TEST_SCHEMA)]);
        fx.grant(&conn, true);

        let t = fx.agent();
        let out = call(&t, &mcp_tool_spec_name(&conn, "explode"), "{}").await;
        assert_eq!(out["ok"], false, "{out}");
        assert_eq!(out["kind"], "tool_error", "{out}");
        assert_eq!(out["error"], "连接器工具返回错误", "{out}");
        assert_eq!(out["data"]["isError"], true, "{out}");
        assert!(
            fx.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .any(|a| a.action == "mcp_tool_call"
                    && a.detail.as_deref().unwrap_or("").contains("ok=false")),
            "tool_error 也必须审计"
        );
    }

    #[tokio::test]
    async fn mcp_call_rechecks_grant_and_connector_state_on_every_call() {
        let fx = McpFixture::new("mcp-recheck");
        let (endpoint, _seen) = start_mcp_mock(McpMockMode::Ok).await;
        let blob = encrypt_auth(fx.key.as_ref(), &McpAuth::Bearer("t".into())).unwrap();
        let conn = fx.connector("connected", true, &endpoint, "bearer", Some(&blob));
        fx.tools(&conn, &[("read_file", Some(true), true, MCP_TEST_SCHEMA)]);
        fx.grant(&conn, true);
        let t = fx.agent();
        let name = mcp_tool_spec_name(&conn, "read_file");
        assert!(t.specs().iter().any(|s| s.name.as_ref() == name.as_str()));

        // 撤销 grant：规格消失，调用被拒。
        fx.grant(&conn, false);
        assert!(!t.specs().iter().any(|s| s.name.as_ref() == name.as_str()));
        let out = call(&t, &name, "{}").await;
        assert_eq!(out["kind"], "permission_denied", "{out}");

        // 重新授权但连接器掉线：仍被拒。
        fx.grant(&conn, true);
        fx.db
            .set_mcp_connector_status(fx.owner, &conn, "error", None, None)
            .unwrap();
        let out = call(&t, &name, "{}").await;
        assert_eq!(out["kind"], "permission_denied", "{out}");

        // 恢复 connected 但停用：仍被拒。
        fx.db
            .set_mcp_connector_status(fx.owner, &conn, "connected", None, None)
            .unwrap();
        let mut row = fx
            .db
            .get_mcp_connector(fx.owner, &conn)
            .unwrap()
            .expect("连接器不存在");
        row.enabled = false;
        assert!(fx.db.update_mcp_connector(&row).unwrap());
        let out = call(&t, &name, "{}").await;
        assert_eq!(out["kind"], "permission_denied", "{out}");
    }

    #[tokio::test]
    async fn mcp_call_rejects_non_object_args_without_echoing_them() {
        const CANARY: &str = "MCP-BAD-ARGS-CANARY-0b9e";
        let fx = McpFixture::new("mcp-bad-args");
        let conn = fx.connector("connected", true, "http://127.0.0.1:1/mcp", "none", None);
        fx.tools(&conn, &[("read_file", Some(true), true, MCP_TEST_SCHEMA)]);
        fx.grant(&conn, true);
        let t = fx.agent();
        let name = mcp_tool_spec_name(&conn, "read_file");
        for args in [
            format!(r#"["{CANARY}"]"#),
            format!(r#""{CANARY}""#),
            format!("not-json-{CANARY}"),
        ] {
            let out = call(&t, &name, &args).await;
            assert_eq!(out["kind"], "bad_args", "{out}");
            assert!(
                !out.to_string().contains(CANARY),
                "错误信封不能回显参数: {out}"
            );
        }
        // 没有真正发起调用，也就不写审计。
        assert!(
            !fx.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .any(|a| a.action == "mcp_tool_call")
        );
    }

    #[tokio::test]
    async fn mcp_write_tool_waits_for_approval_and_redacts_the_preview() {
        const CANARY: &str = "MCP-APPROVAL-ARG-5c1d";
        const SECRET: &str = "zb_APPROVAL-TOKEN-8f2a";
        let fx = McpFixture::new("mcp-approve");
        let (endpoint, seen) = start_mcp_mock(McpMockMode::Ok).await;
        let conn = fx.connector("connected", true, &endpoint, "none", None);
        fx.tools(
            &conn,
            &[("create_issue", Some(false), true, MCP_TEST_SCHEMA)],
        );
        fx.grant(&conn, true);

        let broker = Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        broker.attach(tx);
        let t = fx.agent().with_approvals(broker.clone());
        let name = mcp_tool_spec_name(&conn, "create_issue");
        let args = format!(r#"{{"q":"{CANARY}","token":"{SECRET}"}}"#);
        let decider = async {
            let event = rx.recv().await.expect("缺 approval_request");
            let zaobot_bot::AgentEvent::ApprovalRequest {
                id,
                tool,
                name: raw_name,
                connector,
                risk,
                args,
                expires_in,
            } = event
            else {
                panic!("第一个事件必须是 approval_request");
            };
            assert_eq!(tool, name);
            assert_eq!(raw_name, "create_issue", "事件要带连接器原始工具名");
            assert_eq!(connector, "工单系统");
            assert_eq!(risk, "write");
            assert!(!args.contains(SECRET), "审批事件不能带凭据形状：{args}");
            assert!(args.contains("<redacted>"), "{args}");
            assert!(args.contains(CANARY), "普通参数应保留在预览里：{args}");
            assert_eq!(expires_in, APPROVAL_TTL_SECS);
            assert_eq!(
                broker.decide(&id, ApprovalDecision::Approved),
                DecideResult::Decided
            );
            match rx.recv().await.expect("缺 approval_resolved") {
                zaobot_bot::AgentEvent::ApprovalResolved {
                    id: resolved_id,
                    decision,
                } => {
                    assert_eq!(resolved_id, id);
                    assert_eq!(decision, "approved");
                }
                other => panic!("第二个事件必须是 approval_resolved：{other:?}"),
            }
        };
        let (out, ()) = tokio::join!(t.call_json(&name, &args), decider);
        let out: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(out["ok"], true, "{out}");
        assert_eq!(out["tool"], name, "{out}");

        // 批准后连接器收到的仍是完整参数（脱敏只作用于展示与审计）。
        let seen = seen.lock().unwrap().clone();
        let call_seen = seen
            .iter()
            .find(|(_, tool, _)| tool == "create_issue")
            .expect("批准后 mock 必须收到 tools/call");
        assert!(call_seen.2.contains(CANARY), "{}", call_seen.2);
        assert!(call_seen.2.contains(SECRET), "完整参数交给连接器");

        let audit = fx.db.recent_audit(50).unwrap();
        let approval = audit
            .iter()
            .find(|a| a.action == "mcp_tool_approval")
            .expect("缺 mcp_tool_approval 审计");
        let detail = approval.detail.as_deref().unwrap_or("");
        assert!(detail.contains("decision=approved"), "{detail}");
        assert!(detail.contains(&format!("tool={name}")), "{detail}");
        assert!(
            audit.iter().any(|a| a.action == "mcp_tool_call"
                && a.detail.as_deref().unwrap_or("").contains("ok=true")),
            "批准后的真实调用仍要写 mcp_tool_call"
        );
        assert!(
            !detail.contains(CANARY) && !detail.contains(SECRET),
            "审批审计不能带参数或凭据：{detail}"
        );
    }

    #[tokio::test]
    async fn mcp_write_and_unknown_tools_never_reach_the_connector_when_denied() {
        let fx = McpFixture::new("mcp-deny");
        let (endpoint, seen) = start_mcp_mock(McpMockMode::Ok).await;
        let conn = fx.connector("connected", true, &endpoint, "none", None);
        fx.tools(
            &conn,
            &[
                ("create_issue", Some(false), true, MCP_TEST_SCHEMA),
                ("mystery", None, true, MCP_TEST_SCHEMA),
            ],
        );
        fx.grant(&conn, true);

        for (raw, risk) in [("create_issue", "write"), ("mystery", "unknown")] {
            let broker = Arc::new(ApprovalBroker::new());
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            broker.attach(tx);
            let t = fx.agent().with_approvals(broker.clone());
            let name = mcp_tool_spec_name(&conn, raw);
            let decider = async {
                let event = rx.recv().await.expect("缺 approval_request");
                let zaobot_bot::AgentEvent::ApprovalRequest {
                    id,
                    name: raw_name,
                    risk: got_risk,
                    ..
                } = event
                else {
                    panic!("第一个事件必须是 approval_request");
                };
                assert_eq!(raw_name, raw);
                assert_eq!(got_risk, risk);
                assert_eq!(
                    broker.decide(&id, ApprovalDecision::Denied),
                    DecideResult::Decided
                );
                let _ = rx.recv().await;
            };
            let (out, ()) = tokio::join!(t.call_json(&name, "{}"), decider);
            let out: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(out["ok"], false, "{out}");
            assert_eq!(out["kind"], "approval_denied", "{out}");
            assert_eq!(out["error"], "用户未批准这次工具调用", "{out}");
        }

        // 拒绝发生在建立 MCP 会话之前：mock 一条 tools/call 都不该收到。
        assert!(
            seen.lock().unwrap().is_empty(),
            "未批准的调用不能到达连接器"
        );
        let audit = fx.db.recent_audit(50).unwrap();
        let approvals: Vec<_> = audit
            .iter()
            .filter(|a| a.action == "mcp_tool_approval")
            .collect();
        assert_eq!(approvals.len(), 2, "每次拒绝都要审计");
        assert!(approvals.iter().all(|a| {
            a.detail
                .as_deref()
                .unwrap_or("")
                .contains("decision=denied")
        }));
        assert!(
            !audit.iter().any(|a| a.action == "mcp_tool_call"),
            "拒绝后没有真实调用，也就没有 mcp_tool_call"
        );
    }
}
