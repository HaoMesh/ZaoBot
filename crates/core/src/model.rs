use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub must_change_password: bool,
    pub created_at: i64,
    pub last_login_at: Option<i64>,
}

/// 会话校验通过后交给请求上下文的身份。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub user_id: i64,
    pub username: String,
    pub must_change_password: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: i64,
    pub username: Option<String>,
    pub ip: Option<String>,
    pub action: String,
    pub detail: Option<String>,
}

/// 面板自报的系统概况，M1 只用于验证链路与登录后首页。
#[derive(Debug, Clone, Serialize)]
pub struct SystemInfo {
    pub hostname: String,
    /// 系统时区名（如 Asia/Shanghai）；取不到为 "unknown"。
    pub timezone: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub uptime_secs: u64,
    pub cpu_count: usize,
    pub cpu_usage: f32,
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub disks: Vec<DiskInfo>,
    pub load_avg: [f64; 3],
    pub zaobot_version: String,
    pub zaobot_uptime_secs: u64,
    /// 本次快照的采集时间（unix 秒）；降级快照为 0。
    pub sampled_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskInfo {
    pub name: String,
    pub mount: String,
    pub fs: String,
    pub total: u64,
    pub available: u64,
}

/// `providers` 表的一行。`api_key_enc` 是 AES-256-GCM 密文，
/// **不要直接序列化进 HTTP 响应**——对外用 server 层的 view 类型。
#[derive(Debug, Clone)]
pub struct ProviderRow {
    pub id: String,
    pub name: String,
    pub protocol: String,
    pub base_url: String,
    pub model: String,
    pub api_key_enc: Vec<u8>,
    pub temperature: f32,
    pub max_tokens: Option<u32>,
    pub timeout_secs: u64,
    /// JSON 文本，落到 `extra_body` 前再解析
    pub extra_body: String,
    /// JSON 文本：`[["k","v"], ...]`
    pub extra_headers: String,
    pub proxy: Option<String>,
    pub supports_tools: Option<bool>,
    pub is_default: bool,
    pub created_at: i64,
}

/// 一次剧本执行。`report` 是步骤结果数组的 JSON 文本。
///
/// 为什么整份报告都落库而不是只存状态：剧本的价值是「可回放」。
/// 半年后想知道某次备份到底打了哪个目录、产物体积多少，只有完整报告能回答。
#[derive(Debug, Clone, Serialize)]
pub struct RunRecord {
    pub id: String,
    pub playbook_id: String,
    pub playbook_name: String,
    /// queued | running | ok | failed | dry_run | cancelled | interrupted | skipped
    pub status: String,
    pub dry_run: bool,
    /// manual | draft | scheduler
    pub trigger: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub username: String,
    pub params: String,
    pub report: String,
    /// 「已检查」时间。只有 `interrupted` / `failed` / `cancelled` 能被标记；
    /// 面板重启后留下的悬空记录靠它从「需要你处理的事」里消失。
    pub acked_at: Option<i64>,
    /// Bot that initiated this run; NULL means an unscoped human/system run.
    pub bot_id: Option<String>,
}

/// 一条纳管记录：ZaoBot 明确拥有哪些路径。
///
/// 这张表是**写入边界的唯一依据**。扫描器不推断归属、不靠「文件长得像我们写的」
/// 来猜——只认这里的记录。猜错一次就是把内容写进别人的生产配置。
#[derive(Debug, Clone, Serialize)]
pub struct ManagedRow {
    pub id: String,
    /// 组件 kind：nginx / docker / ...
    pub kind: String,
    /// 纳管单元：通常是 default，将来多实例时用得上
    pub key: String,
    /// JSON 数组：ZaoBot 精确拥有的路径（白名单）
    pub paths: String,
    /// JSON：纳管时的现场（配置根、版本、时间）
    pub meta: String,
    pub created_by: String,
    pub created_at: i64,
}

impl ManagedRow {
    pub fn path_list(&self) -> Vec<String> {
        serde_json::from_str(&self.paths).unwrap_or_default()
    }
}

/// 定时计划。
///
/// 设计上只允许「剧本 + 参数 + cron 表达式」三件事——没有内联命令、
/// 没有「执行任意动作」。定时触发放大的是**已有剧本**的频率，
/// 不是给系统开一个新的执行面。
#[derive(Debug, Clone, Serialize)]
pub struct ScheduleRecord {
    pub id: String,
    pub playbook_id: String,
    /// JSON：{ 参数名: 值 }
    pub params: String,
    /// 五段 cron：分 时 日 月 周
    pub cron: String,
    pub enabled: bool,
    pub next_run_at: i64,
    pub last_run_at: Option<i64>,
    pub last_status: Option<String>,
    pub created_by: String,
    pub created_at: i64,
}

impl ScheduleRecord {
    /// 错过窗口：服务停了一段时间后重启，超过这个时间的任务只记「错过」，
    /// 不补跑。补跑一个八小时前的备份没有意义，补跑八小时前的重启很危险。
    pub const GRACE_SECS: i64 = 10 * 60;
}

/// 待批准的执行提案。
///
/// 这是 M4 确认门的核心数据结构：**Agent 只能写这张表，不能动系统**。
/// 一条 draft 从创建到执行要经过 `draft → approved → (run)` 三步，
/// 中间那一步必须由登录用户点击。
#[derive(Debug, Clone, Serialize)]
pub struct DraftRecord {
    pub id: String,
    pub playbook_id: String,
    pub playbook_name: String,
    /// 提案标题：Agent 用一句话说清「我要干什么」
    pub title: String,
    /// 为什么这么干（Agent 的诊断结论文本）
    pub reason: String,
    /// JSON：{ 参数名: 值 }
    pub params: String,
    /// JSON：预演得到的步骤计划（数组）
    pub dry_report: String,
    /// draft | approved | rejected | expired
    pub status: String,
    /// agent | 用户名
    pub created_by: String,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub decided_by: Option<String>,
    /// 批准后真正执行产生的 run id
    pub run_id: Option<String>,
    /// Bot that proposed this draft; human-created drafts keep NULL.
    pub bot_id: Option<String>,
}

impl DraftRecord {
    /// 提案有效期。过期不自动执行，只是不能再批准——
    /// 「一小时前 Agent 提议的重启」不该被当成现在的意图。
    pub const TTL_SECS: i64 = 30 * 60;
}

/// `api_keys` 表的一行（ADR-044）。
///
/// **不含 `token_hash`，也不含明文**：列表与创建响应都用这个类型。
/// 明文只在创建响应里出现一次，之后数据库里只有 SHA-256。
#[derive(Debug, Clone, Serialize)]
pub struct ApiKeyRow {
    pub id: String,
    pub name: String,
    /// secret 的前 8 位，只用于列表识别。
    pub prefix: String,
    pub scopes: Vec<String>,
    pub created_at: i64,
    pub created_by: String,
    pub last_used_at: Option<i64>,
    pub last_used_ip: Option<String>,
    pub expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

/// 认证路径用的内部视图：只带校验 scope / 构造身份需要的列。
/// 绝不包含 token hash 或明文，避免被误序列化到响应里。
#[derive(Debug, Clone)]
pub struct ApiKeyAuth {
    pub id: String,
    pub name: String,
    pub user_id: i64,
    pub scopes: Vec<String>,
}
