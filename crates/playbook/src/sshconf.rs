//! SSH 配置的读取、写入、备份与回滚。
//!
//! 两条不可妥协的规则：
//!
//! 1. **生效值优先 `sshd -T`**；读不到才按 sshd 的「首个出现胜出」解析配置。
//!    配置里没写不等于没开——`PasswordAuthentication` 默认就是 `yes`。
//! 2. **每次写都先备份、写完 `sshd -t`、再 reload**，任一步失败原路恢复。
//!    SSH 配错一行就可能把管理员锁在机器外面，回滚不是可选项。
//!
//! 根目录抽象：生产固定 `/`，测试传临时目录。动作层不接收路径参数——
//! 否则调用方就能把 drop-in 指到别处，绕过整套写入边界。

use serde::{Deserialize, Serialize};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zaobot_tools::{CmdOutput, CommandRunner};

/// sshd 主配置。`sshd -f` 的默认值。
const MAIN_CONFIG: &str = "/etc/ssh/sshd_config";
/// ZaoBot 自己的 drop-in 文件名。
const DROPIN_NAME: &str = "00-zaobot.conf";
/// 主配置里的标记块。没有 Include 时写进主配置顶部。
///
/// `access_pending` 在回滚时用它判断「这个文件还是不是面板建的」，
/// 所以 crate 内可见。
pub(crate) const ZAOBOT_BEGIN: &str = "# --- zaobot begin ---";
const ZAOBOT_END: &str = "# --- zaobot end ---";

/// 按 PATH 找，再试发行版常见位置。与任务书一致。
const SSH_PROGRAMS: [&str; 3] = ["sshd", "/usr/sbin/sshd", "/usr/local/sbin/sshd"];
/// 公钥行的长度上限（字符数）。
const MAX_KEY_LEN: usize = 4096;
/// `keys_error` 短说明的长度上限（字符数）。
const MAX_KEYS_ERROR_CHARS: usize = 200;
/// 这些 shell 的账号不可登录，不出现在公钥管理用户列表里。
const NOLOGIN_SHELLS: [&str; 4] = [
    "/usr/sbin/nologin",
    "/sbin/nologin",
    "/bin/false",
    "/usr/bin/false",
];
/// `list_users` 的上限：不允许一次把上千个账号塞给前端。
const MAX_SSH_USERS: usize = 200;
/// 允许来源的上限。与 fail2ban 放行列表一致。
const MAX_ALLOWED_SOURCES: usize = 50;
/// Include 递归深度上限：防 `a.conf` 包含 `b.conf`、`b.conf` 又包含 `a.conf`。
const MAX_INCLUDE_DEPTH: u8 = 8;

const READ_TIMEOUT_SECS: u64 = 5;
const APPLY_TIMEOUT_SECS: u64 = 30;

/// 状态接口的响应形状。直接序列化给前端。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshStatus {
    /// ssh / sshd（`systemctl is-active` 探测）
    pub service: String,
    /// 生效端口（`sshd -T` 优先）
    pub port: u16,
    pub permit_root_login: String,
    pub password_authentication: String,
    pub pubkey_authentication: String,
    pub config_file: String,
    /// 是否写了 `/etc/ssh/sshd_config.d/00-zaobot.conf`
    pub dropin_used: bool,
    /// root 的 authorized_keys（只读展示）；读取失败时为空表。
    pub keys: Vec<String>,
    /// 公钥读取失败的短说明（权限不足、软链、内容损坏等）；读取正常时为 null。
    /// 公钥只是展示项：这里降级不会让 `status()` 失败。
    #[serde(default)]
    pub keys_error: Option<String>,
    /// 面板块里的 `AllowUsers *@CIDR ...` 来源白名单。空表 = 面板没有限制来源。
    #[serde(default)]
    pub allowed_sources: Vec<String>,
    /// "sshd -T" 或 "config"
    pub source: String,
}

/// 一次修改。字段为 `None` = 不动这一项。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshChanges {
    pub permit_root_login: Option<String>,
    pub password_authentication: Option<String>,
    pub pubkey_authentication: Option<String>,
    pub port: Option<u16>,
    /// `None` = 不动；`Some(vec![])` = 清空；`Some(list)` = 设为这些来源。
    /// 每项是 IPv4/IPv6 CIDR；单个 IP 按 /32 或 /128 处理。
    pub allowed_sources: Option<Vec<String>>,
}

impl SshChanges {
    pub fn is_empty(&self) -> bool {
        self.permit_root_login.is_none()
            && self.password_authentication.is_none()
            && self.pubkey_authentication.is_none()
            && self.port.is_none()
            && self.allowed_sources.is_none()
    }

    /// 归一化并校验。值统一小写；端口只允许 22 或 1024..=65535。
    /// 允许来源逐条校验 CIDR，规范化（IPv6 压缩、裸 IP 补 /32 或 /128）并去重。
    fn normalized(&self) -> Result<Self, String> {
        if self.is_empty() {
            return Err("没有要修改的项：至少提供一项 SSH 设置".into());
        }
        let mut out = self.clone();
        if let Some(v) = &out.permit_root_login {
            let v = v.trim().to_ascii_lowercase();
            if !matches!(v.as_str(), "yes" | "no" | "prohibit-password") {
                return Err(format!(
                    "permit_root_login 只能是 yes / no / prohibit-password，收到 `{v}`"
                ));
            }
            out.permit_root_login = Some(v);
        }
        normalize_binary("password_authentication", &mut out.password_authentication)?;
        normalize_binary("pubkey_authentication", &mut out.pubkey_authentication)?;
        if let Some(port) = out.port {
            validate_port(port)?;
        }
        if let Some(sources) = &out.allowed_sources {
            out.allowed_sources = Some(normalize_allowed_sources(sources)?);
        }
        Ok(out)
    }
}

fn normalize_binary(name: &str, slot: &mut Option<String>) -> Result<(), String> {
    if let Some(raw) = slot {
        let value = raw.trim().to_ascii_lowercase();
        if !matches!(value.as_str(), "yes" | "no") {
            return Err(format!("{name} 只能是 yes 或 no，收到 `{value}`"));
        }
        *slot = Some(value);
    }
    Ok(())
}

/// 逐条规范化允许来源，去重（保留首次出现顺序）。空条目跳过；
/// 上限按去重后的条数计算，超过即失败（不先把整份输入展开再判断）。
fn normalize_allowed_sources(entries: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for (index, raw) in entries.iter().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cidr =
            normalize_cidr(trimmed).map_err(|e| format!("允许来源第 {} 条：{e}", index + 1))?;
        if out.contains(&cidr) {
            continue;
        }
        out.push(cidr);
        if out.len() > MAX_ALLOWED_SOURCES {
            return Err(format!("允许来源最多 {MAX_ALLOWED_SOURCES} 条"));
        }
    }
    Ok(out)
}

/// 单条 IPv4/IPv6 CIDR 的规范化文本：IPv6 压缩成规范写法、前缀去前导零，
/// 裸 IP 补成 /32 或 /128（sshd 的 `*@CIDR` 语法只认带前缀的形式）。
/// 主机名、空条目、控制字符与越界前缀都拒绝。
fn normalize_cidr(raw: &str) -> Result<String, String> {
    let entry = raw.trim();
    if entry.is_empty() {
        return Err("空条目".into());
    }
    if entry.chars().any(char::is_control) || entry.chars().any(char::is_whitespace) {
        return Err(format!("`{}` 含空白或控制字符", short_note(entry)));
    }

    let mut parts = entry.split('/');
    let addr_raw = parts.next().unwrap_or("");
    let prefix = parts.next();
    if parts.next().is_some() {
        return Err(format!(
            "`{}` 不是有效的 CIDR（出现多个 /）",
            short_note(entry)
        ));
    }
    let addr: IpAddr = addr_raw.parse().map_err(|_| {
        format!(
            "`{}` 不是有效的 IPv4/IPv6 地址或 CIDR（不接受主机名）",
            short_note(entry)
        )
    })?;
    let max = match addr {
        IpAddr::V4(_) => 32u32,
        IpAddr::V6(_) => 128u32,
    };
    let prefix = match prefix {
        None => max,
        Some(p) => {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!(
                    "`{}` 的前缀长度必须是 0-{max} 的整数",
                    short_note(entry)
                ));
            }
            let n: u32 = p
                .parse()
                .map_err(|_| format!("`{}` 的前缀长度必须是 0-{max} 的整数", short_note(entry)))?;
            if n > max {
                return Err(format!("`{}` 的前缀长度必须在 0-{max}", short_note(entry)));
            }
            n
        }
    };
    Ok(format!("{addr}/{prefix}"))
}

/// 错误文案里的短引用：剔除控制字符并按字符截断。
fn short_note(text: &str) -> String {
    const MAX_SHORT_NOTE_CHARS: usize = 80;
    let total = text.chars().count();
    let mut out: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_SHORT_NOTE_CHARS)
        .collect();
    if total > MAX_SHORT_NOTE_CHARS {
        out.push('…');
    }
    out
}

/// 22 或 1024..=65535。22 之外的 1..=1023 一律拒绝：会撞系统端口。
pub fn validate_port(port: u16) -> Result<(), String> {
    if port == 22 || (1024..=65535).contains(&port) {
        Ok(())
    } else {
        Err(format!(
            "SSH 端口只能是 22 或 1024-65535，收到 {port}（1-1023 是系统端口）"
        ))
    }
}

/// 解析端口参数。先按 i64 收，否则 65536 会在 `u16` 转换前就被截断，
/// 用户看到的错误会变成「端口 0」。
pub fn parse_ssh_port(raw: &str) -> Result<u16, String> {
    let n: i64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("port 需要整数，收到 `{raw}`"))?;
    if !(1..=65535).contains(&n) {
        return Err(format!("SSH 端口应在 1-65535，收到 {n}"));
    }
    let port = n as u16;
    validate_port(port)?;
    Ok(port)
}

/// 可以管理 authorized_keys 的本机用户。来自 `<root>/etc/passwd`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshUser {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    /// 绝对路径，来自 passwd；测试根下按 `<root><home>` 落盘。
    pub home: String,
}

/// 真实执行后的报告。动作层把它翻成 StepOutput。
#[derive(Debug, Clone, Default, Serialize)]
pub struct SshApplyReport {
    /// "drop-in" 或 "main"
    pub target: String,
    pub file: String,
    /// 写进 ZaoBot 块里的指令行
    pub lines: Vec<String>,
    /// 写入后面板块里的允许来源（空表 = 没有 AllowUsers 限制）
    pub allowed_sources: Vec<String>,
    pub backup: Option<String>,
    /// 改端口前执行的防火墙放行命令（按执行顺序）
    pub firewall_commands: Vec<String>,
    pub reloaded: bool,
    pub port: Option<u16>,
}

/// 预演结果。**不写文件、不执行 reload**，只列出将写入的行与命令。
#[derive(Debug, Clone, Default)]
pub struct SshPreview {
    pub target: String,
    pub file: String,
    pub lines: Vec<String>,
    /// 写入后面板块里的允许来源（空表 = 没有 AllowUsers 限制）
    pub allowed_sources: Vec<String>,
    /// 按执行顺序：防火墙放行 → sshd -t → reload → （改端口时）ss -ltn
    pub commands: Vec<String>,
    pub firewall_commands: Vec<String>,
}

/// 配置根。生产固定 `/`，测试用临时目录。
#[derive(Clone)]
pub struct SshConfigRoot {
    root: PathBuf,
    runner: Arc<dyn CommandRunner>,
}

impl SshConfigRoot {
    pub fn new(root: impl Into<PathBuf>, runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            root: root.into(),
            runner,
        }
    }

    /// 生产入口。**路径写死 `/`**，不接受调用方传路径。
    pub fn production(runner: Arc<dyn CommandRunner>) -> Self {
        Self::new("/", runner)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 记录到待回滚记录里的服务名（`ssh` 或 `sshd`）。
    pub async fn service_name(&self) -> String {
        self.detect_service().await
    }

    fn etc_ssh(&self) -> PathBuf {
        self.root.join("etc/ssh")
    }

    fn main_config_path(&self) -> PathBuf {
        self.root.join(MAIN_CONFIG.trim_start_matches('/'))
    }

    fn dropin_path(&self) -> PathBuf {
        self.etc_ssh().join(format!("sshd_config.d/{DROPIN_NAME}"))
    }

    fn authorized_keys_path(&self) -> PathBuf {
        self.root.join("root/.ssh/authorized_keys")
    }

    /// root 的 authorized_keys 路径（给预演与测试用）。
    pub fn key_path(&self) -> String {
        self.authorized_keys_path().display().to_string()
    }

    // ---------------- 状态 ----------------

    /// 状态接口。service/config 是核心字段，两者都读不到时才返回错误；
    /// 公钥只是展示项——权限不足、软链、内容损坏等任何读取失败都降级为
    /// 空表，并把一条截断、去控制字符的短说明放进 `keys_error`。
    pub async fn status(&self) -> Result<SshStatus, String> {
        let service = self.detect_service().await;
        let (keys, keys_error) = match self.keys() {
            Ok(keys) => (keys, None),
            Err(err) => (Vec::new(), Some(keys_read_note(&err))),
        };
        let dropin_used = self.dropin_path().is_file();

        let sshd_t = self.sshd_t().await;
        let (permit_root_login, password_authentication, pubkey_authentication, port, source) =
            match &sshd_t {
                Ok(out) if !out.stdout.trim().is_empty() => {
                    let t = parse_sshd_t(&out.stdout);
                    (
                        t.permit_root_login.unwrap_or_else(|| "unset".into()),
                        t.password_authentication.unwrap_or_else(|| "unset".into()),
                        t.pubkey_authentication.unwrap_or_else(|| "unset".into()),
                        t.ports.first().copied().unwrap_or(22),
                        "sshd -T".to_string(),
                    )
                }
                _ => {
                    let view = self.config_view().map_err(|e| {
                        let why = match &sshd_t {
                            Ok(out) => format!("输出为空（退出码 {}）", out.code),
                            Err(err) => err.clone(),
                        };
                        format!("无法读取 SSH 状态：sshd -T 失败（{why}），配置解析也失败（{e}）")
                    })?;
                    (
                        view.permit_root_login.unwrap_or_else(|| "unset".into()),
                        view.password_authentication
                            .unwrap_or_else(|| "unset".into()),
                        view.pubkey_authentication.unwrap_or_else(|| "unset".into()),
                        view.ports.first().copied().unwrap_or(22),
                        "config".to_string(),
                    )
                }
            };

        Ok(SshStatus {
            service,
            port,
            permit_root_login,
            password_authentication,
            pubkey_authentication,
            config_file: self.main_config_path().display().to_string(),
            dropin_used,
            keys,
            keys_error,
            allowed_sources: self.zaobot_allowed_sources(),
            source,
        })
    }

    /// 面板块里的允许来源。面板写哪个文件就读哪个：主配置 Include 了
    /// drop-in 时读 drop-in，否则读主配置里的标记块。读不到按空表——
    /// 状态接口不因展示项失败。
    fn zaobot_allowed_sources(&self) -> Vec<String> {
        let main_path = self.main_config_path();
        let Ok(main_text) = fs::read_to_string(&main_path) else {
            return Vec::new();
        };
        if text_includes_dropin(&main_text) {
            fs::read_to_string(self.dropin_path())
                .ok()
                .and_then(|text| parse_zaobot_values(&text).allowed_sources)
                .unwrap_or_default()
        } else {
            remove_marker_block(&main_text)
                .0
                .allowed_sources
                .unwrap_or_default()
        }
    }

    async fn detect_service(&self) -> String {
        let mut fallback = None;
        for name in ["ssh", "sshd"] {
            let args = vec!["is-active".to_string(), name.to_string()];
            if let Ok(out) = self.cmd("systemctl", &args, READ_TIMEOUT_SECS).await {
                let state = out.stdout.trim().to_ascii_lowercase();
                if state == "active" {
                    return name.to_string();
                }
                if fallback.is_none() && !state.is_empty() {
                    fallback = Some(name.to_string());
                }
            }
        }
        fallback.unwrap_or_else(|| "ssh".to_string())
    }

    // ---------------- 预演 ----------------

    pub async fn preview(&self, changes: &SshChanges) -> Result<SshPreview, String> {
        let changes = changes.normalized()?;
        self.require_key_when_password_off(&changes).await?;
        self.ensure_no_external_source_acl(&changes)?;

        let plan = self.plan_write(&changes)?;
        let mut commands = Vec::new();
        let firewall_commands = if let Some(port) = changes.port {
            let lines: Vec<String> = self
                .firewall_allow_cmds(port)
                .await
                .iter()
                .map(FwCmd::line)
                .collect();
            commands.extend(lines.iter().cloned());
            lines
        } else {
            Vec::new()
        };
        commands.push("sshd -t".to_string());
        commands.push(format!("systemctl reload {}", self.detect_service().await));
        if changes.port.is_some() {
            commands.push("ss -ltn".to_string());
        }

        Ok(SshPreview {
            target: plan.target.label().to_string(),
            file: plan.path.display().to_string(),
            lines: plan.lines,
            allowed_sources: plan.allowed_sources,
            commands,
            firewall_commands,
        })
    }

    // ---------------- 应用 ----------------

    pub async fn apply(&self, changes: &SshChanges) -> Result<SshApplyReport, String> {
        let changes = changes.normalized()?;
        self.require_key_when_password_off(&changes).await?;
        self.ensure_no_external_source_acl(&changes)?;

        let plan = self.plan_write(&changes)?;

        // 1. 改端口时**先**在运行中的防火墙放行新端口。旧端口的规则不删。
        let mut firewall_commands = Vec::new();
        if let Some(port) = changes.port {
            let cmds = self.firewall_allow_cmds(port).await;
            for cmd in &cmds {
                let out = self.cmd(cmd.program, &cmd.argv, 60).await.map_err(|e| {
                    format!(
                        "防火墙放行新端口 {port} 失败，未修改 sshd 配置：{}（{e}）",
                        cmd.line()
                    )
                })?;
                if !out.success() {
                    return Err(format!(
                        "防火墙放行新端口 {port} 失败，未修改 sshd 配置：{}（{}）",
                        cmd.line(),
                        first_line(&out.stderr)
                    ));
                }
                firewall_commands.push(cmd.line());
            }
        }

        // 2. 备份被改的文件。新建的 drop-in 没有备份，回滚时直接删除。
        let backup = self.backup(&plan.path)?;

        // 3. 原子写入。
        self.write_plan(&plan)
            .map_err(|e| format!("写入 {} 失败（sshd 配置未改变）：{e}", plan.path.display()))?;

        // 4. sshd -t。不通过就恢复。
        if let Err(e) = self.validate_sshd_t().await {
            let detail = self.rollback(&plan, &backup, None).await;
            return Err(format!("sshd -t 未通过，{detail}；原始错误：{e}"));
        }

        // 5. 改端口时确认新端口真的进了生效配置。Include 没生效、被 Match
        //    块挡住、或者文件权限不对，都会在这里暴露，而不是等用户重连失败。
        if let Some(port) = changes.port {
            match self.sshd_ports().await {
                Ok(ports) if ports.contains(&port) => {}
                Ok(ports) => {
                    let detail = self.rollback(&plan, &backup, None).await;
                    return Err(format!(
                        "sshd -T 的生效端口是 {}，不包含新端口 {port}，{detail}",
                        ports
                            .iter()
                            .map(u16::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    ));
                }
                Err(e) => {
                    let detail = self.rollback(&plan, &backup, None).await;
                    return Err(format!("改端口后无法读取 sshd -T（{e}），{detail}"));
                }
            }
        }

        // 6. reload（不 restart：尽量不断开现有连接）。
        let service = self.detect_service().await;
        if let Err(e) = self.reload(&service).await {
            let detail = self.rollback(&plan, &backup, Some(&service)).await;
            return Err(format!(
                "systemctl reload {service} 失败，{detail}；原始错误：{e}"
            ));
        }

        // 7. 改端口后必须看到新端口在听。没在听就回滚并 reload 旧配置。
        if let Some(port) = changes.port {
            match self.listening_ports().await {
                Ok(ports) if ports.contains(&port) => {}
                Ok(ports) => {
                    let detail = self.rollback(&plan, &backup, Some(&service)).await;
                    return Err(format!(
                        "reload 后 ss -ltn 里没有新端口 {port}（在听：{}），{detail}",
                        ports
                            .iter()
                            .map(u16::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    ));
                }
                Err(e) => {
                    let detail = self.rollback(&plan, &backup, Some(&service)).await;
                    return Err(format!(
                        "reload 后无法确认新端口 {port} 是否在听（{e}），{detail}"
                    ));
                }
            }
        }

        Ok(SshApplyReport {
            target: plan.target.label().to_string(),
            file: plan.path.display().to_string(),
            lines: plan.lines.clone(),
            allowed_sources: plan.allowed_sources,
            backup: backup.map(|b| b.path.display().to_string()),
            firewall_commands,
            reloaded: true,
            port: changes.port,
        })
    }

    /// 面板块之外（主配置的非 ZaoBot 部分、`sshd_config.d/*.conf` 里除本面板
    /// drop-in 以外的文件）已经存在 AllowUsers/AllowGroups 时，拒绝设置非空
    /// 允许来源：面板只写 `AllowUsers *@CIDR ...`，与既有名单叠加（或在
    /// Include 顺序靠前时按「首个出现胜出」顶掉它）都可能放宽现有访问限制。
    /// 清空（`Some(vec![])`）永远放行。
    fn ensure_no_external_source_acl(&self, changes: &SshChanges) -> Result<(), String> {
        let Some(sources) = &changes.allowed_sources else {
            return Ok(());
        };
        if sources.is_empty() {
            return Ok(());
        }
        let Some((file, directive)) = self.scan_external_source_acl() else {
            return Ok(());
        };
        Err(format!(
            "主机 SSH 配置已有来源限制：{file} 里的 `{directive}`。\
             面板不会直接追加 *@CIDR（会与既有 AllowUsers/AllowGroups 叠加，\
             可能放宽现有访问限制）；请先手工合并来源列表；\
             清空面板允许来源不受此限制。"
        ))
    }

    /// 返回第一处外部来源限制：`(文件路径, 指令行)`。
    /// 主配置里由面板管理的标记块不算外部；面板 drop-in 整个文件跳过。
    fn scan_external_source_acl(&self) -> Option<(String, String)> {
        let main_path = self.main_config_path();
        if let Ok(text) = fs::read_to_string(&main_path)
            && let Some(line) = acl_directive_line(&text, true)
        {
            return Some((main_path.display().to_string(), line));
        }

        let dir = self.etc_ssh().join("sshd_config.d");
        let entries = fs::read_dir(dir.clone()).ok()?;
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".conf") && name != DROPIN_NAME)
            .collect();
        names.sort();
        for name in names {
            let path = dir.join(&name);
            if let Ok(text) = fs::read_to_string(&path)
                && let Some(line) = acl_directive_line(&text, false)
            {
                return Some((path.display().to_string(), line));
            }
        }
        None
    }

    /// 关闭密码登录前至少有一条**合法**公钥。
    ///
    /// 这一条既拦「harden 关密码但没有钥匙」，也拦「当前已经是无密码状态，
    /// 顺手改别的设置」——后者不会再把你锁一次，但它本来就不该发生。
    async fn require_key_when_password_off(&self, changes: &SshChanges) -> Result<(), String> {
        let off = match &changes.password_authentication {
            Some(v) => v == "no",
            None => self.effective_password_auth().await == "no",
        };
        if !off {
            return Ok(());
        }
        let keys = self.keys()?;
        if keys.iter().any(|k| validate_pubkey(k).is_ok()) {
            Ok(())
        } else {
            Err(lockout_message())
        }
    }

    async fn effective_password_auth(&self) -> String {
        if let Ok(out) = self.sshd_t().await
            && !out.stdout.trim().is_empty()
            && let Some(v) = parse_sshd_t(&out.stdout).password_authentication
        {
            return v;
        }
        self.config_view()
            .ok()
            .and_then(|v| v.password_authentication)
            .unwrap_or_else(|| "unset".into())
    }

    // ---------------- 公钥 ----------------

    /// 本机可以管理公钥的用户：root + UID≥1000、home 是绝对路径且真实存在、
    /// shell 可登录的账号。坏行、home 不可读的账号直接跳过；passwd 本身读不到
    /// 时返回空表（不 panic，由调用方按「用户不存在」报错）。
    pub fn list_users(&self) -> Result<Vec<SshUser>, String> {
        let passwd = self.root.join("etc/passwd");
        let Ok(text) = fs::read_to_string(&passwd) else {
            return Ok(Vec::new());
        };

        let mut users: Vec<SshUser> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for line in text.lines() {
            // passwd 每行恰好 7 段；短行、多段行、uid/gid 非数字都跳过。
            let fields: Vec<&str> = line.split(':').collect();
            if fields.len() != 7 {
                continue;
            }
            let (name, uid, gid, home, shell) =
                (fields[0], fields[2], fields[3], fields[5], fields[6]);
            let (Ok(uid), Ok(gid)) = (uid.parse::<u32>(), gid.parse::<u32>()) else {
                continue;
            };
            if name.is_empty() || name.chars().any(char::is_whitespace) {
                continue;
            }
            if name != "root" && uid < 1000 {
                continue;
            }
            if !home.starts_with('/') || NOLOGIN_SHELLS.contains(&shell) {
                continue;
            }
            if !self.home_dir(home).is_dir() {
                continue; // home 不存在或无权读：跳过该用户
            }
            if names.iter().any(|n| n == name) {
                continue; // passwd 重复账号：首个胜出
            }
            names.push(name.to_string());
            users.push(SshUser {
                name: name.to_string(),
                uid,
                gid,
                home: home.to_string(),
            });
        }

        // root 优先，其余按 name 升序。前端下拉框的顺序必须稳定。
        users.sort_by(|a, b| {
            (a.name != "root")
                .cmp(&(b.name != "root"))
                .then_with(|| a.name.cmp(&b.name))
        });
        users.truncate(MAX_SSH_USERS);
        Ok(users)
    }

    /// 用户 authorized_keys 的路径（给预演用）。只接受 `list_users` 里的账号；
    /// root 固定走传统路径，保持既有行为。`.ssh` 或 `authorized_keys` 是软链
    /// 时拒绝，不跟随。
    pub fn key_path_for(&self, user: &str) -> Result<String, String> {
        let target = self.target_for(user)?;
        self.reject_symlink(&target.path)?;
        Ok(target.path.display().to_string())
    }

    pub fn keys_for(&self, user: &str) -> Result<Vec<String>, String> {
        let target = self.target_for(user)?;
        self.reject_symlink(&target.path)?;
        Ok(read_keys_text_at(&target.path)?
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(String::from)
            .collect())
    }

    pub async fn add_key_for(&self, user: &str, pubkey: &str) -> Result<(), String> {
        validate_pubkey(pubkey)?;
        let key = pubkey.trim_matches(' ');
        let target = self.target_for(user)?;
        self.reject_symlink(&target.path)?;
        let mut text = read_keys_text_at(&target.path)?;

        if text
            .lines()
            .map(str::trim)
            .any(|l| !l.is_empty() && !l.starts_with('#') && l == key)
        {
            return Ok(());
        }

        let Some(dir) = target.path.parent() else {
            return Err(format!("{} 没有父目录", target.path.display()));
        };
        fs::create_dir_all(dir).map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
        set_mode(dir, 0o700)?;
        self.chown_to(dir, &target)?;

        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(key);
        text.push('\n');
        atomic_write(&target.path, text.as_bytes(), 0o600)?;
        self.chown_to(&target.path, &target)
    }

    pub async fn remove_key_for(&self, user: &str, index: usize) -> Result<(), String> {
        let target = self.target_for(user)?;
        self.reject_symlink(&target.path)?;
        let text = read_keys_text_at(&target.path)?;
        let mut kept: Vec<String> = Vec::new();
        let mut seen = 0usize;
        let mut removed = false;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                kept.push(line.to_string());
                continue;
            }
            seen += 1;
            if seen == index {
                removed = true;
                continue;
            }
            kept.push(line.to_string());
        }
        if !removed {
            return Err(format!(
                "序号 {index} 越界：authorized_keys 里只有 {seen} 把公钥"
            ));
        }

        let valid_remaining = kept
            .iter()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty() && !l.starts_with('#') && validate_pubkey(l).is_ok())
            .count();
        if valid_remaining == 0 && self.effective_password_auth().await == "no" {
            return Err(lockout_message_for(&target.name));
        }

        let content = if kept.is_empty() {
            String::new()
        } else {
            format!("{}\n", kept.join("\n"))
        };
        let Some(dir) = target.path.parent() else {
            return Err(format!("{} 没有父目录", target.path.display()));
        };
        fs::create_dir_all(dir).map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
        set_mode(dir, 0o700)?;
        self.chown_to(dir, &target)?;
        atomic_write(&target.path, content.as_bytes(), 0o600)?;
        self.chown_to(&target.path, &target)
    }

    /// 删除预演：校验序号与锁死防护，返回**脱敏后**的那一行。
    /// 只读文件，不写。
    pub async fn preview_remove_key_for(&self, user: &str, index: usize) -> Result<String, String> {
        let target = self.target_for(user)?;
        self.reject_symlink(&target.path)?;
        let text = read_keys_text_at(&target.path)?;
        let entries: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .collect();
        if index == 0 || index > entries.len() {
            return Err(format!(
                "序号 {index} 越界：authorized_keys 里只有 {} 把公钥",
                entries.len()
            ));
        }
        let valid_remaining = entries
            .iter()
            .enumerate()
            .filter(|(i, _)| *i + 1 != index)
            .filter(|(_, l)| validate_pubkey(l).is_ok())
            .count();
        if valid_remaining == 0 && self.effective_password_auth().await == "no" {
            return Err(lockout_message_for(&target.name));
        }
        Ok(mask_key(entries[index - 1]))
    }

    // 既有 root 接口：保留签名与文案，内部统一委托给 user = "root"。

    pub fn keys(&self) -> Result<Vec<String>, String> {
        self.keys_for("root")
    }

    pub async fn add_key(&self, pubkey: &str) -> Result<(), String> {
        self.add_key_for("root", pubkey).await
    }

    pub async fn remove_key(&self, index: usize) -> Result<(), String> {
        self.remove_key_for("root", index).await
    }

    pub async fn preview_remove_key(&self, index: usize) -> Result<String, String> {
        self.preview_remove_key_for("root", index).await
    }

    /// passwd 里的绝对 home 落到当前根：生产就是 `/home/x`，测试是
    /// `<root>/home/x`。
    fn home_dir(&self, home: &str) -> PathBuf {
        self.root.join(home.trim_start_matches('/'))
    }

    /// 解析目标用户。root 固定 `<root>/root`（与历史路径一致）；其他用户必须
    /// 来自 `list_users`。先挡路径分隔符与控制字符，再查表。
    fn target_for(&self, user: &str) -> Result<KeyTarget, String> {
        let user = user.trim();
        if user.is_empty() {
            return Err("用户不能为空；默认使用 root".into());
        }
        if user.contains('/')
            || user.contains('\\')
            || user == "."
            || user == ".."
            || user.chars().any(char::is_control)
        {
            return Err(format!(
                "用户名 `{user}` 不合法：不能包含路径分隔符或控制字符"
            ));
        }
        if user == "root" {
            return Ok(KeyTarget {
                name: "root".into(),
                uid: 0,
                gid: 0,
                path: self.authorized_keys_path(),
            });
        }
        let found = self
            .list_users()?
            .into_iter()
            .find(|u| u.name == user)
            .ok_or_else(|| {
                format!(
                    "用户 `{user}` 不能管理公钥：不存在、是 UID<1000 的系统用户、shell 不可登录或 home 不存在"
                )
            })?;
        let home = self.home_dir(&found.home);
        if !home.is_dir() {
            return Err(format!(
                "用户 `{user}` 的 home {} 不存在或不是目录",
                home.display()
            ));
        }
        Ok(KeyTarget {
            path: home.join(".ssh/authorized_keys"),
            name: found.name,
            uid: found.uid,
            gid: found.gid,
        })
    }

    /// `.ssh` 或 `authorized_keys` 是软链时拒绝。面板只写真实路径，
    /// 不跟着软链去改别的文件。
    fn reject_symlink(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            match fs::symlink_metadata(dir) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(format!(
                        "拒绝操作：{} 是软链；面板不跟随软链管理公钥",
                        dir.display()
                    ));
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(format!("{} 不是目录", dir.display()));
                }
                _ => {}
            }
        }
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => Err(format!(
                "拒绝操作：{} 是软链；面板不跟随软链管理公钥",
                path.display()
            )),
            _ => Ok(()),
        }
    }

    /// 生产（root=`/`）把非 root 用户的 `.ssh` / `authorized_keys` 交给该用户。
    /// 失败直接报错，不静默留下 root 属主的密钥文件；测试临时根不做 chown。
    fn chown_to(&self, path: &Path, target: &KeyTarget) -> Result<(), String> {
        if target.name == "root" || self.root.as_path() != Path::new("/") {
            return Ok(());
        }
        chown(path, target.uid, target.gid).map_err(|e| {
            format!(
                "把 {} 的所有者改成 {}（uid {} / gid {}）失败：{e}",
                path.display(),
                target.name,
                target.uid,
                target.gid
            )
        })
    }

    // ---------------- 写配置 ----------------

    fn plan_write(&self, changes: &SshChanges) -> Result<WritePlan, String> {
        let main_path = self.main_config_path();
        let main_text = fs::read_to_string(&main_path)
            .map_err(|e| format!("读不到 {}：{e}", main_path.display()))?;

        if text_includes_dropin(&main_text) {
            let path = self.dropin_path();
            let existing = match fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
                Err(e) => return Err(format!("读不到 {}：{e}", path.display())),
            };
            let mut values = parse_zaobot_values(&existing);
            apply_changes(&mut values, changes);
            Ok(WritePlan {
                target: WriteTarget::Dropin,
                path,
                lines: directive_lines(&values),
                allowed_sources: values.allowed_sources.clone().unwrap_or_default(),
                content: render_block(&values),
            })
        } else {
            let (mut values, rest) = remove_marker_block(&main_text);
            apply_changes(&mut values, changes);
            Ok(WritePlan {
                target: WriteTarget::Main,
                path: main_path,
                lines: directive_lines(&values),
                allowed_sources: values.allowed_sources.clone().unwrap_or_default(),
                content: format!("{}{rest}", render_block(&values)),
            })
        }
    }

    fn write_plan(&self, plan: &WritePlan) -> Result<(), String> {
        if let Some(parent) = plan.path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("建目录 {} 失败：{e}", parent.display()))?;
        }
        atomic_write(&plan.path, plan.content.as_bytes(), 0o600)
    }

    /// 备份。返回 `None` = 文件原本不存在（新建的 drop-in）。
    fn backup(&self, path: &Path) -> Result<Option<Backup>, String> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("备份前读不到 {}：{e}", path.display())),
        };
        let original_mode = mode_of(path);
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("sshd_config");
        let secs = unix_secs();
        let mut backup = path.with_file_name(format!("{name}.bak-zaobot-{secs}"));
        let mut n = 1u32;
        while backup.exists() {
            backup = path.with_file_name(format!("{name}.bak-zaobot-{secs}-{n}"));
            n += 1;
        }
        fs::write(&backup, &bytes).map_err(|e| format!("写备份 {} 失败：{e}", backup.display()))?;
        set_mode(&backup, 0o600)?;
        Ok(Some(Backup {
            path: backup,
            original_mode,
        }))
    }

    /// 失败恢复：有备份就原样写回（连同原权限），没有备份就删掉新建文件。
    /// 然后再跑一次 `sshd -t`；需要时 reload 旧配置。
    async fn rollback(
        &self,
        plan: &WritePlan,
        backup: &Option<Backup>,
        reload_service: Option<&str>,
    ) -> String {
        let restored = match backup {
            Some(b) => match fs::read(&b.path)
                .map_err(|e| format!("读备份 {} 失败：{e}", b.path.display()))
                .and_then(|bytes| atomic_write(&plan.path, &bytes, b.original_mode))
            {
                Ok(()) => format!(
                    "已恢复 {}（备份 {}）",
                    plan.path.display(),
                    b.path.display()
                ),
                Err(e) => format!("恢复失败：{e}"),
            },
            None => match fs::remove_file(&plan.path) {
                Ok(()) => format!("已删除新建的 {}", plan.path.display()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    format!("{} 本就不存在", plan.path.display())
                }
                Err(e) => format!("删除新建的 {} 失败：{e}", plan.path.display()),
            },
        };

        let check = match self.run_sshd(&["-t"], APPLY_TIMEOUT_SECS).await {
            Ok(_) => "回滚后 sshd -t 通过".to_string(),
            Err(e) => format!("回滚后 sshd -t 仍失败：{e}"),
        };

        match reload_service {
            Some(service) => {
                let reload = match self.reload(service).await {
                    Ok(()) => format!("已 reload {service} 恢复旧配置"),
                    Err(e) => format!("reload {service} 恢复旧配置也失败：{e}"),
                };
                format!("已回滚：{restored}；{check}；{reload}")
            }
            None => format!("已回滚：{restored}；{check}"),
        }
    }

    async fn validate_sshd_t(&self) -> Result<(), String> {
        self.run_sshd(&["-t"], APPLY_TIMEOUT_SECS).await.map(|_| ())
    }

    async fn sshd_ports(&self) -> Result<Vec<u16>, String> {
        let out = self.sshd_t().await?;
        let ports = parse_sshd_t(&out.stdout).ports;
        if ports.is_empty() {
            Err("sshd -T 没有报告任何 Port".into())
        } else {
            Ok(ports)
        }
    }

    async fn listening_ports(&self) -> Result<Vec<u16>, String> {
        let args = vec!["-ltn".to_string()];
        let out = self
            .cmd("ss", &args, 20)
            .await
            .map_err(|e| format!("ss -ltn 不可用：{e}"))?;
        if !out.success() {
            return Err(format!("ss -ltn 失败：{}", first_line(&out.stderr)));
        }
        Ok(parse_listening(&out.stdout))
    }

    // ---------------- 外部命令 ----------------

    async fn cmd(
        &self,
        program: &str,
        args: &[String],
        timeout_secs: u64,
    ) -> Result<CmdOutput, String> {
        self.runner
            .run(program, args, Duration::from_secs(timeout_secs))
            .await
            .map_err(|e| e.to_string())
    }

    /// 按 PATH → `/usr/sbin/sshd` → `/usr/local/sbin/sshd` 依次尝试。
    /// 返回实际成功的程序名（用于诊断），失败时返回最后一次错误。
    async fn run_sshd(
        &self,
        args: &[&str],
        timeout_secs: u64,
    ) -> Result<(String, CmdOutput), String> {
        let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let mut last = String::new();
        for program in SSH_PROGRAMS {
            match self.cmd(program, &argv, timeout_secs).await {
                Ok(out) if out.success() => return Ok((program.to_string(), out)),
                Ok(out) => {
                    let detail = if out.stderr.trim().is_empty() {
                        first_line(&out.stdout)
                    } else {
                        first_line(&out.stderr)
                    };
                    last = format!("{program} {}：{detail}", args.join(" "));
                }
                Err(e) => last = format!("{program}：{e}"),
            }
        }
        Err(if last.is_empty() {
            "PATH、/usr/sbin/sshd、/usr/local/sbin/sshd 都找不到可用的 sshd".into()
        } else {
            last
        })
    }

    async fn sshd_t(&self) -> Result<CmdOutput, String> {
        self.run_sshd(&["-T"], READ_TIMEOUT_SECS)
            .await
            .map(|(_, out)| out)
    }

    async fn reload(&self, service: &str) -> Result<(), String> {
        let args = vec!["reload".to_string(), service.to_string()];
        let out = self.cmd("systemctl", &args, 60).await?;
        if out.success() {
            Ok(())
        } else {
            Err(format!(
                "systemctl reload {service}：{}",
                first_line(&out.stderr)
            ))
        }
    }

    /// 运行中的防火墙才放行；两个都装时两边都加（尽力而为，不删旧规则）。
    async fn firewall_allow_cmds(&self, port: u16) -> Vec<FwCmd> {
        let mut out = Vec::new();

        let ufw_args = vec!["status".to_string(), "--porcelain".to_string()];
        if let Ok(status) = self.cmd("ufw", &ufw_args, 20).await
            && format!("{}{}", status.stdout, status.stderr).contains("Status: active")
        {
            out.push(FwCmd {
                program: "ufw",
                argv: vec!["allow".to_string(), format!("{port}/tcp")],
            });
        }

        let state_args = vec!["--state".to_string()];
        if let Ok(state) = self.cmd("firewall-cmd", &state_args, 20).await
            && state.stdout.trim().eq_ignore_ascii_case("running")
        {
            out.push(FwCmd {
                program: "firewall-cmd",
                argv: vec!["--permanent".to_string(), format!("--add-port={port}/tcp")],
            });
            out.push(FwCmd {
                program: "firewall-cmd",
                argv: vec!["--reload".to_string()],
            });
        }

        out
    }

    fn config_view(&self) -> Result<ConfigView, String> {
        let main_path = self.main_config_path();
        // 单独读一次，区分「主配置不存在」和「Include 里的文件读不到」。
        fs::read_to_string(&main_path)
            .map_err(|e| format!("读不到 {}：{e}", main_path.display()))?;
        let mut walk = Walk {
            root: self.root.clone(),
            visited: Vec::new(),
            permit_root_login: None,
            password_authentication: None,
            pubkey_authentication: None,
            ports: Vec::new(),
        };
        walk.visit(&main_path, 0);
        Ok(ConfigView {
            permit_root_login: walk.permit_root_login,
            password_authentication: walk.password_authentication,
            pubkey_authentication: walk.pubkey_authentication,
            ports: walk.ports,
        })
    }
}

fn lockout_message() -> String {
    "关闭密码登录前必须为 root 配置至少一把合法公钥\
     （/root/.ssh/authorized_keys），否则下一次登录就会把自己锁在机器外面"
        .into()
}

/// 删除最后一把公钥时的锁定提示：root 沿用原文案，普通用户按用户点名。
fn lockout_message_for(user: &str) -> String {
    if user == "root" {
        lockout_message()
    } else {
        format!("删除后用户 {user} 将没有任何合法公钥，而密码登录已关闭，会被锁在机器外面。")
    }
}

// ---------------- 内部模型 ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WriteTarget {
    Dropin,
    Main,
}

impl WriteTarget {
    fn label(self) -> &'static str {
        match self {
            Self::Dropin => "drop-in",
            Self::Main => "main",
        }
    }
}

#[derive(Debug)]
struct WritePlan {
    target: WriteTarget,
    path: PathBuf,
    lines: Vec<String>,
    /// 写入后面板块里的允许来源
    allowed_sources: Vec<String>,
    content: String,
}

#[derive(Debug)]
struct Backup {
    path: PathBuf,
    original_mode: u32,
}

/// 解析后的公钥目标：路径 + 生产环境 chown 需要的 uid/gid。
struct KeyTarget {
    name: String,
    uid: u32,
    gid: u32,
    path: PathBuf,
}

#[derive(Debug, Clone, Default)]
struct ZaoBotValues {
    permit_root_login: Option<String>,
    password_authentication: Option<String>,
    pubkey_authentication: Option<String>,
    port: Option<u16>,
    /// `None` = 面板块里没有 AllowUsers；`Some(vec![])` = 有但解析不出
    /// `*@CIDR`（下次写入时不渲染该行）。两种情况都不输出 AllowUsers。
    allowed_sources: Option<Vec<String>>,
}

#[derive(Debug, Default)]
struct ConfigView {
    permit_root_login: Option<String>,
    password_authentication: Option<String>,
    pubkey_authentication: Option<String>,
    ports: Vec<u16>,
}

#[derive(Debug, Default)]
struct SshdT {
    permit_root_login: Option<String>,
    password_authentication: Option<String>,
    pubkey_authentication: Option<String>,
    ports: Vec<u16>,
}

struct FwCmd {
    program: &'static str,
    argv: Vec<String>,
}

impl FwCmd {
    fn line(&self) -> String {
        format!("{} {}", self.program, self.argv.join(" "))
    }
}

// ---------------- 渲染与解析 ----------------

fn apply_changes(values: &mut ZaoBotValues, changes: &SshChanges) {
    if let Some(v) = &changes.permit_root_login {
        values.permit_root_login = Some(v.clone());
    }
    if let Some(v) = &changes.password_authentication {
        values.password_authentication = Some(v.clone());
    }
    if let Some(v) = &changes.pubkey_authentication {
        values.pubkey_authentication = Some(v.clone());
    }
    if let Some(port) = changes.port {
        values.port = Some(port);
    }
    if let Some(sources) = &changes.allowed_sources {
        values.allowed_sources = Some(sources.clone());
    }
}

fn directive_lines(values: &ZaoBotValues) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(v) = &values.permit_root_login {
        out.push(format!("PermitRootLogin {v}"));
    }
    if let Some(v) = &values.password_authentication {
        out.push(format!("PasswordAuthentication {v}"));
    }
    if let Some(v) = &values.pubkey_authentication {
        out.push(format!("PubkeyAuthentication {v}"));
    }
    if let Some(port) = values.port {
        out.push(format!("Port {port}"));
    }
    if let Some(sources) = &values.allowed_sources
        && !sources.is_empty()
    {
        let mut line = String::from("AllowUsers");
        for cidr in sources {
            line.push_str(" *@");
            line.push_str(cidr);
        }
        out.push(line);
    }
    out
}

fn render_block(values: &ZaoBotValues) -> String {
    let mut out = String::new();
    out.push_str(ZAOBOT_BEGIN);
    out.push('\n');
    out.push_str("# 本块由 ZaoBot 管理，手工修改会在下一次操作时被覆盖\n");
    for line in directive_lines(values) {
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str(ZAOBOT_END);
    out.push('\n');
    out
}

/// 从 ZaoBot 块（drop-in 全文件或主配置里的标记块）读出已有值。
/// 首个出现胜出，与 sshd 的语义一致。
fn parse_zaobot_values(text: &str) -> ZaoBotValues {
    let mut values = ZaoBotValues::default();
    for raw in text.lines() {
        let line = strip_comment(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = split_directive(line) {
            record_value(&mut values, &key, &value);
        }
    }
    values
}

/// 去掉主配置里旧的 ZaoBot 块（放在哪都行），返回块里的值与剩余文本。
/// 下次写入时块永远回到顶部：sshd 是首个出现胜出，放中间容易被前面的行压住。
fn remove_marker_block(text: &str) -> (ZaoBotValues, String) {
    let mut values = ZaoBotValues::default();
    let mut rest = String::new();
    let mut in_block = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == ZAOBOT_BEGIN {
            in_block = true;
            continue;
        }
        if in_block {
            if trimmed == ZAOBOT_END {
                in_block = false;
                continue;
            }
            let stripped = strip_comment(line);
            if let Some((key, value)) = split_directive(stripped) {
                record_value(&mut values, &key, &value);
            }
            continue;
        }
        rest.push_str(line);
        rest.push('\n');
    }
    (values, rest)
}

fn record_value(values: &mut ZaoBotValues, key: &str, value: &str) {
    let key = key.to_ascii_lowercase();
    if key == "allowusers" {
        // sshd 对 AllowUsers 也是首个出现胜出。面板块里只会写一行。
        if values.allowed_sources.is_none() {
            values.allowed_sources = Some(parse_zaobot_allowed_sources(value));
        }
        return;
    }
    let value = first_word(value).to_ascii_lowercase();
    if value.is_empty() {
        return;
    }
    match key.as_str() {
        "permitrootlogin" => {
            if values.permit_root_login.is_none() {
                values.permit_root_login = Some(value);
            }
        }
        "passwordauthentication" => {
            if values.password_authentication.is_none() {
                values.password_authentication = Some(value);
            }
        }
        "pubkeyauthentication" => {
            if values.pubkey_authentication.is_none() {
                values.pubkey_authentication = Some(value);
            }
        }
        "port" => {
            if values.port.is_none()
                && let Ok(port) = value.parse::<u16>()
            {
                values.port = Some(port);
            }
        }
        _ => {}
    }
}

/// 主配置是否 Include 了 drop-in 目录（或那个文件本身）。
fn text_includes_dropin(text: &str) -> bool {
    for raw in text.lines() {
        let line = strip_comment(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((key, value)) = split_directive(line)
            && key.eq_ignore_ascii_case("include")
            && include_covers_dropin(&value)
        {
            return true;
        }
    }
    false
}

fn include_covers_dropin(value: &str) -> bool {
    value.split_whitespace().any(|spec| {
        let (dir, pattern) = match spec.rfind('/') {
            Some(i) => (&spec[..i], &spec[i + 1..]),
            None => ("", spec),
        };
        let dir_name = Path::new(dir)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        dir_name == "sshd_config.d" && glob_match(pattern, DROPIN_NAME)
    })
}

/// 从面板块的 `AllowUsers` 行取 `*@CIDR` 项：非 `*@`（用户限定之类）与
/// 非法 CIDR 的项跳过，合法项按 [`normalize_cidr`] 规范化。
fn parse_zaobot_allowed_sources(value: &str) -> Vec<String> {
    value
        .split_whitespace()
        .filter_map(|token| token.strip_prefix("*@"))
        .filter_map(|cidr| normalize_cidr(cidr).ok())
        .collect()
}

/// 找到第一处**生效的** AllowUsers / AllowGroups 指令。
///
/// `skip_zaobot_block` 为真时跳过主配置里由面板管理的标记块（它不是外部配置）。
/// 返回值已剔除控制字符并截断，可直接进错误文案。
fn acl_directive_line(text: &str, skip_zaobot_block: bool) -> Option<String> {
    let mut in_zaobot = false;
    for raw in text.lines() {
        let trimmed = raw.trim();
        if skip_zaobot_block {
            if trimmed == ZAOBOT_BEGIN {
                in_zaobot = true;
                continue;
            }
            if in_zaobot {
                if trimmed == ZAOBOT_END {
                    in_zaobot = false;
                }
                continue;
            }
        }
        let line = strip_comment(raw);
        if line.is_empty() {
            continue;
        }
        if let Some((key, _)) = split_directive(line) {
            let key = key.to_ascii_lowercase();
            if key == "allowusers" || key == "allowgroups" {
                return Some(short_note(line));
            }
        }
    }
    None
}

fn parse_sshd_t(text: &str) -> SshdT {
    let mut out = SshdT::default();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        let Some(value) = parts.next() else { continue };
        match key.to_ascii_lowercase().as_str() {
            "permitrootlogin" => {
                if out.permit_root_login.is_none() {
                    out.permit_root_login = Some(value.to_ascii_lowercase());
                }
            }
            "passwordauthentication" => {
                if out.password_authentication.is_none() {
                    out.password_authentication = Some(value.to_ascii_lowercase());
                }
            }
            "pubkeyauthentication" => {
                if out.pubkey_authentication.is_none() {
                    out.pubkey_authentication = Some(value.to_ascii_lowercase());
                }
            }
            "port" => {
                if let Ok(port) = value.parse::<u16>()
                    && !out.ports.contains(&port)
                {
                    out.ports.push(port);
                }
            }
            _ => {}
        }
    }
    out
}

/// `ss -ltn` 的本地地址列在第 4 列（State Recv-Q Send-Q Local）。
fn parse_listening(text: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let Some((_, port)) = cols[3].rsplit_once(':') else {
            continue;
        };
        if let Ok(port) = port.parse::<u16>()
            && !out.contains(&port)
        {
            out.push(port);
        }
    }
    out
}

/// 读主配置并展开 Include。按文本顺序，非 Port 指令首个出现胜出；
/// Port 可以出现多次且全部监听。
struct Walk {
    root: PathBuf,
    visited: Vec<PathBuf>,
    permit_root_login: Option<String>,
    password_authentication: Option<String>,
    pubkey_authentication: Option<String>,
    ports: Vec<u16>,
}

impl Walk {
    fn visit(&mut self, path: &Path, depth: u8) {
        if depth > MAX_INCLUDE_DEPTH || self.visited.iter().any(|p| p == path) {
            return;
        }
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        self.visited.push(path.to_path_buf());

        let mut in_match = false;
        for raw in text.lines() {
            let line = strip_comment(raw);
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = split_directive(line) else {
                continue;
            };
            let key = key.to_ascii_lowercase();

            if key == "match" {
                in_match = true;
                continue;
            }
            if in_match {
                continue;
            }
            if key == "include" {
                for included in self.expand(&value) {
                    self.visit(&included, depth + 1);
                }
                continue;
            }

            let value = first_word(&value).to_ascii_lowercase();
            if value.is_empty() {
                continue;
            }
            match key.as_str() {
                "permitrootlogin" => {
                    if self.permit_root_login.is_none() {
                        self.permit_root_login = Some(value);
                    }
                }
                "passwordauthentication" => {
                    if self.password_authentication.is_none() {
                        self.password_authentication = Some(value);
                    }
                }
                "pubkeyauthentication" => {
                    if self.pubkey_authentication.is_none() {
                        self.pubkey_authentication = Some(value);
                    }
                }
                "port" => {
                    if let Ok(port) = value.parse::<u16>()
                        && !self.ports.contains(&port)
                    {
                        self.ports.push(port);
                    }
                }
                _ => {}
            }
        }
    }

    /// 展开 Include 的 `*` / `?`。相对路径相对 `/etc/ssh`。
    fn expand(&self, value: &str) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for spec in value.split_whitespace() {
            let path = if spec.starts_with('/') {
                self.root.join(spec.trim_start_matches('/'))
            } else {
                self.root.join("etc/ssh").join(spec)
            };
            if spec.contains('*') || spec.contains('?') {
                let Some(dir) = path.parent() else { continue };
                let Some(pattern) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                let Ok(entries) = fs::read_dir(dir) else {
                    continue;
                };
                let mut names: Vec<String> = entries
                    .filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .filter(|name| glob_match(pattern, name))
                    .collect();
                names.sort();
                out.extend(names.into_iter().map(|name| dir.join(name)));
            } else if path.is_file() {
                out.push(path);
            }
        }
        out
    }
}

// ---------------- 文本工具 ----------------

fn strip_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or("").trim()
}

fn split_directive(line: &str) -> Option<(String, String)> {
    let end = line.find(char::is_whitespace).unwrap_or(line.len());
    let head = &line[..end];
    let rest = line[end..].trim();
    if head.is_empty() {
        return None;
    }
    match head.split_once('=') {
        Some((key, value)) if !key.is_empty() => {
            let value = if rest.is_empty() {
                value.trim().to_string()
            } else {
                format!("{} {}", value.trim(), rest)
            };
            Some((key.to_string(), value))
        }
        _ => {
            let value = rest.strip_prefix('=').map(str::trim).unwrap_or(rest);
            Some((head.to_string(), value.to_string()))
        }
    }
}

fn first_word(value: &str) -> &str {
    value.split_whitespace().next().unwrap_or("")
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// 只支持 `*` 与 `?`，与 sshd 的 Include 一致。
fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    let mut dp = vec![vec![false; n.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=n.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                c => dp[i - 1][j - 1] && c == n[j - 1],
            };
        }
    }
    dp[p.len()][n.len()]
}

// ---------------- 公钥校验 ----------------

/// 只接受 OpenSSH 现在还在用的四类公钥。长度上限与换行/控制字符检查
/// 是为了挡「一把公钥里塞第二条指令」这类注入。
pub fn validate_pubkey(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("公钥不能为空".into());
    }
    if raw.chars().any(char::is_control) {
        return Err("公钥里不能含换行或控制字符".into());
    }
    if raw.chars().count() > MAX_KEY_LEN {
        return Err(format!(
            "公钥过长（{} 字符，上限 {MAX_KEY_LEN}）",
            raw.chars().count()
        ));
    }
    let mut parts = raw.split_whitespace();
    let kind = parts.next().unwrap_or("");
    let blob = parts.next().unwrap_or("");
    if blob.is_empty() {
        return Err("公钥缺少 base64 部分（形如 `ssh-ed25519 AAAA... comment`）".into());
    }
    if !valid_key_kind(kind) {
        return Err(format!(
            "公钥类型 `{kind}` 不受支持：只接受 ssh-ed25519 / ssh-rsa / ecdsa-sha2-* / sk-*"
        ));
    }
    Ok(())
}

fn valid_key_kind(kind: &str) -> bool {
    kind == "ssh-ed25519"
        || kind == "ssh-rsa"
        || kind.starts_with("ecdsa-sha2-")
        || kind.starts_with("sk-")
}

/// 预览用：只显示类型与注释，不显示 base64。
pub fn mask_key(line: &str) -> String {
    let mut parts = line.split_whitespace();
    let kind = parts.next().unwrap_or("?");
    let _blob = parts.next();
    let comment = parts.collect::<Vec<_>>().join(" ");
    if comment.is_empty() {
        format!("{kind} …")
    } else {
        format!("{kind} … {comment}")
    }
}

// ---------------- 文件工具 ----------------

fn read_keys_text_at(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("读不到 {}：{e}", path.display())),
    }
}

/// 公钥读取失败时给状态接口的短说明：取首个非空行，剔除控制字符，按字符
/// 截断到 [`MAX_KEYS_ERROR_CHARS`]。文本只来自本模块构造的错误串（路径 +
/// OS 原因），从不包含公钥内容本身。
fn keys_read_note(err: &str) -> String {
    let line = err
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let note: String = line
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_KEYS_ERROR_CHARS)
        .collect();
    if note.is_empty() {
        "authorized_keys 不可读".to_string()
    } else {
        note
    }
}

/// 把文件交给目标用户。非 unix 平台上没有 uid/gid 概念，保持编译与测试可用
/// （生产面板只跑 Linux，调用前还会检查 root=`/`）。
#[cfg(unix)]
fn chown(path: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
    std::os::unix::fs::chown(path, Some(uid), Some(gid))
}

#[cfg(not(unix))]
fn chown(_path: &Path, _uid: u32, _gid: u32) -> std::io::Result<()> {
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    let Some(dir) = path.parent() else {
        return Err(format!("{} 没有父目录", path.display()));
    };
    fs::create_dir_all(dir).map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("zaobot-tmp");
    let tmp = dir.join(format!(".{name}.tmp-zaobot-{}", unix_nanos()));
    fs::write(&tmp, bytes).map_err(|e| format!("写临时文件 {} 失败：{e}", tmp.display()))?;
    if let Err(e) = set_mode(&tmp, mode) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, path).map_err(|e| format!("替换 {} 失败：{e}", path.display()))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .map_err(|e| format!("设置 {} 权限 {mode:o} 失败：{e}", path.display()))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), String> {
    Ok(())
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o600)
}

#[cfg(not(unix))]
fn mode_of(_path: &Path) -> u32 {
    0o600
}

fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zaobot_tools::MockRunner;

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zaobot-sshconf-{}-{n}-{tag}", std::process::id()));
        fs::create_dir_all(dir.join("etc/ssh")).unwrap();
        fs::create_dir_all(dir.join("root/.ssh")).unwrap();
        dir
    }

    fn cfg(root: &Path, runner: &Arc<MockRunner>) -> SshConfigRoot {
        let runner: Arc<dyn CommandRunner> = runner.clone();
        SshConfigRoot::new(root, runner)
    }

    fn write(path: &Path, text: &str) {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn main_config(root: &Path) -> PathBuf {
        root.join("etc/ssh/sshd_config")
    }

    fn dropin(root: &Path) -> PathBuf {
        root.join("etc/ssh/sshd_config.d/00-zaobot.conf")
    }

    fn keys_path(root: &Path) -> PathBuf {
        root.join("root/.ssh/authorized_keys")
    }

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyBlob admin@test";

    fn ok_init(_root: &Path) -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args("sshd", &["-t"], CmdOutput::ok(""))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n"))
                .stub_args("systemctl", &["reload"], CmdOutput::ok("")),
        )
    }

    // ---------- 解析 ----------

    #[tokio::test]
    async fn sshd_t_is_preferred_for_effective_values() {
        let root = temp_root("shd-t");
        write(&main_config(&root), "Port 22\n");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = Arc::new(MockRunner::new().stub_ok(
            "sshd",
            "port 2222\npermitrootlogin no\npasswordauthentication no\npubkeyauthentication yes\n",
        ));
        let status = cfg(&root, &runner).status().await.unwrap();
        assert_eq!(status.source, "sshd -T");
        assert_eq!(status.port, 2222);
        assert_eq!(status.permit_root_login, "no");
        assert_eq!(status.password_authentication, "no");
        assert_eq!(status.pubkey_authentication, "yes");
        assert!(
            status.keys_error.is_none(),
            "公钥读取正常时 keys_error 必须是 None"
        );
    }

    #[tokio::test]
    async fn sshd_t_failure_falls_back_to_config_with_include_order() {
        let root = temp_root("fallback");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\n\
             PermitRootLogin yes\n\
             Port 2222\n\
             PasswordAuthentication yes\n",
        );
        write(&dropin(&root), "PasswordAuthentication no\n");
        let runner = Arc::new(MockRunner::new()); // 没有 sshd 桩 → 一定失败
        let status = cfg(&root, &runner).status().await.unwrap();
        assert_eq!(status.source, "config");
        assert_eq!(status.port, 2222);
        // Include 在 PermitRootLogin 之前，drop-in 里的值先出现
        assert_eq!(status.password_authentication, "no");
        assert_eq!(status.permit_root_login, "yes");
        assert!(status.dropin_used);
        assert!(status.keys_error.is_none());
    }

    #[tokio::test]
    async fn commented_lines_and_first_value_semantics() {
        let root = temp_root("comments");
        write(
            &main_config(&root),
            "# PasswordAuthentication no\n\
             #Port 2223\n\
             Port 2222\n\
             Port 2200\n\
             PermitRootLogin no\n",
        );
        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();
        assert_eq!(status.password_authentication, "unset");
        assert_eq!(status.port, 2222, "首个 Port 生效");
        assert_eq!(status.permit_root_login, "no");

        let view = cfg(&root, &Arc::new(MockRunner::new()))
            .config_view()
            .unwrap();
        assert_eq!(view.ports, vec![2222, 2200]);
    }

    #[test]
    fn include_detection_accepts_directory_and_exact_file_forms() {
        assert!(text_includes_dropin(
            "Include /etc/ssh/sshd_config.d/*.conf\n"
        ));
        assert!(text_includes_dropin("include sshd_config.d/*\n"));
        assert!(text_includes_dropin(
            "Include /etc/ssh/sshd_config.d/00-zaobot.conf\n"
        ));
        assert!(!text_includes_dropin(
            "Include /etc/ssh/sshd_config.d/*.bak\n"
        ));
        assert!(!text_includes_dropin(
            "# Include /etc/ssh/sshd_config.d/*.conf\n"
        ));
        assert!(!text_includes_dropin("PermitRootLogin no\n"));
    }

    // ---------- drop-in / 标记块 ----------

    #[tokio::test]
    async fn writes_dropin_when_main_includes_the_directory() {
        let root = temp_root("dropin");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = ok_init(&root);
        let changes = SshChanges {
            password_authentication: Some("no".into()),
            ..Default::default()
        };
        let report = cfg(&root, &runner).apply(&changes).await.unwrap();
        assert_eq!(report.target, "drop-in");
        let text = fs::read_to_string(dropin(&root)).unwrap();
        assert!(text.contains("PasswordAuthentication no"), "{text}");
        assert!(text.contains(ZAOBOT_BEGIN));
        // 主配置没有被改
        assert_eq!(
            fs::read_to_string(main_config(&root)).unwrap(),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n"
        );
    }

    #[tokio::test]
    async fn writes_marker_block_when_include_is_absent() {
        let root = temp_root("marker");
        let original = "Port 22\nPermitRootLogin yes\n";
        write(&main_config(&root), original);
        let runner = ok_init(&root);
        let changes = SshChanges {
            permit_root_login: Some("no".into()),
            ..Default::default()
        };
        let report = cfg(&root, &runner).apply(&changes).await.unwrap();
        assert_eq!(report.target, "main");
        let text = fs::read_to_string(main_config(&root)).unwrap();
        assert!(text.starts_with(ZAOBOT_BEGIN), "{text}");
        assert!(text.contains("PermitRootLogin no"));
        assert!(text.contains("Port 22"));
        assert!(text.contains("PermitRootLogin yes"), "原有行必须保留");
        assert!(!dropin(&root).exists());
    }

    #[tokio::test]
    async fn repeated_apply_keeps_one_marker_block_and_merges_values() {
        let root = temp_root("repeat");
        write(&main_config(&root), "Port 22\n");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = ok_init(&root);
        let root_obj = cfg(&root, &runner);

        root_obj
            .apply(&SshChanges {
                permit_root_login: Some("no".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        root_obj
            .apply(&SshChanges {
                password_authentication: Some("no".into()),
                ..Default::default()
            })
            .await
            .unwrap();

        let text = fs::read_to_string(main_config(&root)).unwrap();
        assert_eq!(text.matches(ZAOBOT_BEGIN).count(), 1, "{text}");
        assert!(text.contains("PermitRootLogin no"));
        assert!(text.contains("PasswordAuthentication no"));
    }

    // ---------- 回滚 ----------

    #[tokio::test]
    async fn sshd_t_failure_restores_backup_and_deletes_new_dropin() {
        let root = temp_root("rollback-t");
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n";
        write(&main_config(&root), main);
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("sshd", &["-t"], CmdOutput::fail(1, "bad config"))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let changes = SshChanges {
            password_authentication: Some("no".into()),
            ..Default::default()
        };
        let err = cfg(&root, &runner).apply(&changes).await.unwrap_err();
        assert!(err.contains("已回滚"), "{err}");
        assert!(!dropin(&root).exists(), "新建的 drop-in 必须被删除");
        assert_eq!(fs::read_to_string(main_config(&root)).unwrap(), main);
    }

    #[tokio::test]
    async fn reload_failure_restores_main_config() {
        let root = temp_root("rollback-reload");
        let main = "Port 22\n";
        write(&main_config(&root), main);
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("sshd", &["-t"], CmdOutput::ok(""))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n"))
                .stub_args(
                    "systemctl",
                    &["reload"],
                    CmdOutput::fail(1, "reload failed"),
                ),
        );
        let changes = SshChanges {
            permit_root_login: Some("no".into()),
            ..Default::default()
        };
        let err = cfg(&root, &runner).apply(&changes).await.unwrap_err();
        assert!(err.contains("已回滚"), "{err}");
        assert_eq!(fs::read_to_string(main_config(&root)).unwrap(), main);
        let backups: Vec<String> = fs::read_dir(root.join("etc/ssh"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.contains(".bak-zaobot-"))
            .collect();
        assert!(!backups.is_empty(), "应当留下备份文件");
    }

    #[tokio::test]
    async fn rollback_restores_original_permissions() {
        let root = temp_root("rollback-mode");
        let main = main_config(&root);
        write(&main, "Port 22\n");
        set_mode(&main, 0o644).unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("sshd", &["-t"], CmdOutput::fail(1, "bad"))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let changes = SshChanges {
            permit_root_login: Some("no".into()),
            ..Default::default()
        };
        cfg(&root, &runner).apply(&changes).await.unwrap_err();
        #[cfg(unix)]
        assert_eq!(mode_of(&main), 0o644, "恢复后不能把 0644 变成 0600");
    }

    // ---------- 锁死防护 ----------

    #[tokio::test]
    async fn password_off_without_key_is_rejected_before_writing() {
        let root = temp_root("lockout-no-key");
        write(&main_config(&root), "Port 22\n");
        let runner = ok_init(&root);
        let changes = SshChanges {
            password_authentication: Some("no".into()),
            ..Default::default()
        };
        let err = cfg(&root, &runner).apply(&changes).await.unwrap_err();
        assert!(err.contains("公钥"), "{err}");
        assert!(!dropin(&root).exists());
        assert_eq!(fs::read_to_string(main_config(&root)).unwrap(), "Port 22\n");
    }

    #[tokio::test]
    async fn password_off_with_a_valid_key_is_allowed() {
        let root = temp_root("lockout-ok");
        write(&main_config(&root), "Port 22\n");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = ok_init(&root);
        let changes = SshChanges {
            password_authentication: Some("no".into()),
            ..Default::default()
        };
        let report = cfg(&root, &runner).apply(&changes).await.unwrap();
        assert!(report.reloaded);
    }

    #[tokio::test]
    async fn removing_last_key_while_password_login_is_off_is_rejected() {
        let root = temp_root("key-lockout");
        write(&main_config(&root), "PasswordAuthentication no\n");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = Arc::new(MockRunner::new());
        let err = cfg(&root, &runner).remove_key(1).await.unwrap_err();
        assert!(err.contains("公钥"), "{err}");
        assert_eq!(
            fs::read_to_string(keys_path(&root)).unwrap(),
            format!("{KEY}\n"),
            "被拒绝时不能动文件"
        );
    }

    #[tokio::test]
    async fn removing_last_key_while_password_login_is_on_is_allowed() {
        let root = temp_root("key-remove-ok");
        write(&main_config(&root), "PasswordAuthentication yes\n");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = Arc::new(MockRunner::new());
        cfg(&root, &runner).remove_key(1).await.unwrap();
        assert_eq!(fs::read_to_string(keys_path(&root)).unwrap(), "");
    }

    // ---------- 端口 ----------

    #[test]
    fn port_validation_accepts_22_and_high_ports_only() {
        assert!(validate_port(22).is_ok());
        assert!(validate_port(1024).is_ok());
        assert!(validate_port(65535).is_ok());
        assert!(validate_port(1023).is_err());
        assert!(validate_port(80).is_err());

        assert_eq!(parse_ssh_port("22").unwrap(), 22);
        assert!(parse_ssh_port("1023").is_err());
        assert!(parse_ssh_port("65536").is_err(), "不能先转 u16 再判越界");
        assert!(parse_ssh_port("abc").is_err());
    }

    #[tokio::test]
    async fn port_change_allows_firewall_before_touching_sshd_config() {
        let root = temp_root("port-order");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "sshd",
                    &["-T"],
                    CmdOutput::ok("port 2222\npasswordauthentication yes\n"),
                )
                .stub_args("sshd", &["-t"], CmdOutput::ok(""))
                .stub_ok("ufw", "Status: active\n22/tcp ALLOW Anywhere\n")
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n"))
                .stub_args("systemctl", &["reload"], CmdOutput::ok(""))
                .stub_args(
                    "ss",
                    &["-ltn"],
                    CmdOutput::ok("LISTEN 0 128 0.0.0.0:2222 0.0.0.0:*\n"),
                ),
        );
        let changes = SshChanges {
            port: Some(2222),
            ..Default::default()
        };
        cfg(&root, &runner).apply(&changes).await.unwrap();

        let calls = runner.calls();
        let allow = calls
            .iter()
            .position(|c| c == "ufw allow 2222/tcp")
            .unwrap_or_else(|| panic!("没有放行新端口：{calls:?}"));
        let check = calls
            .iter()
            .position(|c| c == "sshd -t")
            .unwrap_or_else(|| panic!("没有 sshd -t：{calls:?}"));
        assert!(allow < check, "必须先放行防火墙再改 sshd：{calls:?}");
        assert!(
            !calls.iter().any(|c| c.starts_with("ufw delete")),
            "旧端口的放行规则不能删：{calls:?}"
        );
        let text = fs::read_to_string(dropin(&root)).unwrap();
        assert!(text.contains("Port 2222"), "{text}");
    }

    #[tokio::test]
    async fn port_not_listening_rolls_back() {
        let root = temp_root("port-not-listen");
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n";
        write(&main_config(&root), main);
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "sshd",
                    &["-T"],
                    CmdOutput::ok("port 2222\npasswordauthentication yes\n"),
                )
                .stub_args("sshd", &["-t"], CmdOutput::ok(""))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n"))
                .stub_args("systemctl", &["reload"], CmdOutput::ok(""))
                .stub_args(
                    "ss",
                    &["-ltn"],
                    CmdOutput::ok("LISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n"),
                ),
        );
        let changes = SshChanges {
            port: Some(2222),
            ..Default::default()
        };
        let err = cfg(&root, &runner).apply(&changes).await.unwrap_err();
        assert!(err.contains("已回滚"), "{err}");
        assert!(!dropin(&root).exists(), "新建 drop-in 应被删除");
        assert_eq!(fs::read_to_string(main_config(&root)).unwrap(), main);
        assert!(
            runner
                .calls()
                .iter()
                .filter(|c| c.starts_with("systemctl reload"))
                .count()
                >= 2,
            "回滚后要再 reload 一次恢复旧配置：{:?}",
            runner.calls()
        );
    }

    // ---------- 公钥 ----------

    #[test]
    fn accepts_the_four_supported_key_kinds() {
        for line in [
            KEY,
            "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQ admin",
            "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY= ecdsa@host",
            "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5AAAAI sk@host",
            "sk-ecdsa-sha2-nistp256@openssh.com AAAAInNrLWVjZHNhLXNoYTItbmlzdHAyNTY= sk@host",
        ] {
            validate_pubkey(line).unwrap_or_else(|e| panic!("{line}: {e}"));
        }
    }

    #[test]
    fn rejects_unsupported_kinds_newlines_and_oversized_keys() {
        assert!(validate_pubkey("ssh-dss AAAAB3NzaC1kc3M= old").is_err());
        assert!(validate_pubkey("ssh-ed25519 AAAA\nssh-rsa BBBB").is_err());
        assert!(validate_pubkey("ssh-ed25519 AAAA\tcomment").is_err());
        assert!(validate_pubkey("ssh-ed25519").is_err(), "缺 base64");
        let long = format!("ssh-ed25519 {}", "A".repeat(5000));
        assert!(validate_pubkey(&long).is_err());
        assert!(validate_pubkey("   ").is_err());
    }

    #[tokio::test]
    async fn add_key_writes_0600_and_creates_0700_directory() {
        let root = temp_root("key-add");
        fs::remove_dir_all(root.join("root/.ssh")).unwrap();
        let runner = Arc::new(MockRunner::new());
        cfg(&root, &runner).add_key(KEY).await.unwrap();

        let text = fs::read_to_string(keys_path(&root)).unwrap();
        assert_eq!(text, format!("{KEY}\n"));
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&keys_path(&root)), 0o600);
            assert_eq!(mode_of(&root.join("root/.ssh")), 0o700);
        }
    }

    #[tokio::test]
    async fn add_key_is_idempotent_and_preserves_comments() {
        let root = temp_root("key-idem");
        write(&keys_path(&root), &format!("# keep me\n{KEY}\n"));
        let runner = Arc::new(MockRunner::new());
        cfg(&root, &runner).add_key(KEY).await.unwrap();
        let text = fs::read_to_string(keys_path(&root)).unwrap();
        assert_eq!(text.matches(KEY).count(), 1, "{text}");
        assert!(text.contains("# keep me"));
    }

    #[tokio::test]
    async fn remove_key_rejects_out_of_range_index() {
        let root = temp_root("key-range");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = Arc::new(MockRunner::new());
        let err = cfg(&root, &runner).remove_key(2).await.unwrap_err();
        assert!(err.contains("越界"), "{err}");
        let err = cfg(&root, &runner).remove_key(0).await.unwrap_err();
        assert!(err.contains("越界"), "{err}");
    }

    #[tokio::test]
    async fn remove_key_preserves_comments() {
        let root = temp_root("key-comments");
        write(
            &keys_path(&root),
            &format!("# header\n{KEY}\nssh-rsa AAAAB3NzaC1yc2E= second\n"),
        );
        let runner = Arc::new(MockRunner::new());
        cfg(&root, &runner).remove_key(1).await.unwrap();
        let text = fs::read_to_string(keys_path(&root)).unwrap();
        assert!(text.contains("# header"));
        assert!(!text.contains("AAAC3NzaC1lZDI1NTE5"));
        assert!(text.contains("ssh-rsa AAAAB3NzaC1yc2E= second"));
    }

    // ---------- 预演 ----------

    #[tokio::test]
    async fn preview_lists_lines_and_never_writes() {
        let root = temp_root("preview");
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n";
        write(&main_config(&root), main);
        let runner = Arc::new(MockRunner::new());
        let changes = SshChanges {
            permit_root_login: Some("no".into()),
            ..Default::default()
        };
        let preview = cfg(&root, &runner).preview(&changes).await.unwrap();
        assert_eq!(preview.target, "drop-in");
        assert!(preview.lines.iter().any(|l| l == "PermitRootLogin no"));
        assert!(preview.commands.iter().any(|c| c == "sshd -t"));
        assert!(!dropin(&root).exists(), "预演不能写文件");
        assert_eq!(fs::read_to_string(main_config(&root)).unwrap(), main);
        assert!(
            !runner
                .calls()
                .iter()
                .any(|c| c.starts_with("systemctl reload")),
            "预演不能 reload：{:?}",
            runner.calls()
        );
        assert!(
            !runner.calls().iter().any(|c| c == "sshd -t"),
            "预演不能执行 sshd -t：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn preview_of_port_change_puts_firewall_commands_first() {
        let root = temp_root("preview-port");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_ok("ufw", "Status: active\n")
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let changes = SshChanges {
            port: Some(2222),
            ..Default::default()
        };
        let preview = cfg(&root, &runner).preview(&changes).await.unwrap();
        assert_eq!(preview.firewall_commands, vec!["ufw allow 2222/tcp"]);
        assert_eq!(preview.commands[0], "ufw allow 2222/tcp");
        assert!(preview.lines.iter().any(|l| l == "Port 2222"));
        assert!(preview.commands.contains(&"ss -ltn".to_string()));
    }

    #[tokio::test]
    async fn status_reports_dropin_used_and_keys() {
        let root = temp_root("status-shape");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\n",
        );
        write(&dropin(&root), "PermitRootLogin no\n");
        write(
            &keys_path(&root),
            &format!("{KEY}\nssh-rsa AAAAB3NzaC1yc2E= x\n"),
        );
        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();
        assert!(status.dropin_used);
        assert_eq!(status.keys.len(), 2);
        assert!(
            status.keys_error.is_none(),
            "正常读取时 keys_error 必须是 None"
        );
        assert!(status.config_file.ends_with("/etc/ssh/sshd_config"));
        assert!(status.service == "ssh" || status.service == "sshd");
    }

    /// 公钥读不出来（权限、EISDIR 等）不能让整个状态接口失败：服务/配置
    /// 照常返回，keys 为空，keys_error 带一条短说明。
    #[tokio::test]
    async fn status_degrades_when_authorized_keys_is_unreadable() {
        let root = temp_root("status-keys-unreadable");
        write(&main_config(&root), "Port 22\nPasswordAuthentication yes\n");
        // authorized_keys 位置是目录：路径存在且不是软链，但任何用户都读不出
        // 文本（包括 root 运行测试的情况，不像 chmod 000 会被 root 绕过）。
        fs::remove_file(keys_path(&root)).ok();
        fs::create_dir_all(keys_path(&root)).unwrap();

        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();

        assert_eq!(status.source, "config", "配置本身可读，应正常降级到 config");
        assert_eq!(status.port, 22);
        assert_eq!(status.password_authentication, "yes");
        assert!(status.keys.is_empty(), "读不到时公钥列表为空");
        let note = status.keys_error.as_deref().expect("必须带 keys_error");
        assert!(note.contains("authorized_keys"), "{note}");
        assert!(
            note.chars().count() <= MAX_KEYS_ERROR_CHARS,
            "提示必须有长度上限：{note}"
        );
        assert!(!note.chars().any(char::is_control), "提示必须剔除控制字符");
    }

    /// 软链拒绝同样是「公钥不可读」，只降级、不 500。
    #[cfg(unix)]
    #[tokio::test]
    async fn status_degrades_when_authorized_keys_is_a_symlink() {
        let root = temp_root("status-keys-symlink");
        write(&main_config(&root), "Port 22\n");
        let target = root.join("outside_keys");
        write(&target, &format!("{KEY}\n"));
        fs::remove_file(keys_path(&root)).ok();
        std::os::unix::fs::symlink(&target, keys_path(&root)).unwrap();

        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();
        assert!(status.keys.is_empty(), "不跟随软链，也不返回目标里的公钥");
        let note = status.keys_error.as_deref().expect("必须带 keys_error");
        assert!(note.contains("软链"), "{note}");
    }

    /// 内容不是 UTF-8（损坏）也属于「公钥不可读」，同样降级。
    #[tokio::test]
    async fn status_degrades_when_authorized_keys_is_not_utf8() {
        let root = temp_root("status-keys-binary");
        write(&main_config(&root), "Port 22\n");
        fs::write(keys_path(&root), b"\xff\xfe\x00not-utf8\n").unwrap();

        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();
        assert!(status.keys.is_empty());
        assert!(status.keys_error.is_some(), "非 UTF-8 读取失败必须带说明");
    }

    #[test]
    fn keys_error_note_is_bounded_and_strips_control_chars() {
        let long = format!(
            "读不到 /root/.ssh/authorized_keys：\u{1}{}",
            "x".repeat(500)
        );
        let note = keys_read_note(&long);
        assert_eq!(note.chars().count(), MAX_KEYS_ERROR_CHARS);
        assert!(!note.chars().any(char::is_control));

        let multiline = keys_read_note("\n  第一行原因  \n第二行不应出现");
        assert_eq!(multiline, "第一行原因");
        assert_eq!(keys_read_note("\u{1}\u{2}"), "authorized_keys 不可读");
    }

    #[tokio::test]
    async fn status_reports_both_failure_modes() {
        let root = temp_root("status-fail");
        // 没有 sshd_config，也没有 sshd
        let err = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap_err();
        assert!(err.contains("sshd -T"), "{err}");
        assert!(err.contains("sshd_config"), "{err}");
    }

    // ---------- 多用户公钥（C17-01） ----------

    const PASSWD_WITH_ALL_KINDS: &str = "\
root:x:0:0:root:/root:/bin/bash
alice:x:1000:1000:Alice:/home/alice:/bin/bash
zed:x:1005:1005:Zed:/home/zed:/bin/bash
sys:x:999:999:System:/home/sys:/bin/bash
bob:x:1001:1001:Bob:/home/bob:/usr/sbin/nologin
ghost:x:1002:1002:Ghost:/home/ghost:/bin/bash
svc:x:1003:1003:Service:/home/svc:/bin/false
alice:x:1000:1000:Alice Dup:/home/alice:/bin/bash
";

    fn write_passwd(root: &Path, text: &str) {
        write(&root.join("etc/passwd"), text);
    }

    fn user_home(root: &Path, name: &str) -> PathBuf {
        root.join("home").join(name)
    }

    fn make_user_home(root: &Path, name: &str) {
        fs::create_dir_all(user_home(root, name)).unwrap();
    }

    fn user_keys(root: &Path, name: &str) -> PathBuf {
        user_home(root, name).join(".ssh/authorized_keys")
    }

    #[test]
    fn list_users_keeps_root_and_real_login_users_root_first() {
        let root = temp_root("users-list");
        for name in ["alice", "zed", "sys", "bob", "svc"] {
            make_user_home(&root, name);
        }
        write_passwd(&root, PASSWD_WITH_ALL_KINDS);

        let users = cfg(&root, &Arc::new(MockRunner::new()))
            .list_users()
            .unwrap();
        let names: Vec<&str> = users.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["root", "alice", "zed"],
            "只收 root + UID≥1000 + 真实 home + 可登录 shell；root 在前、name 升序、去重"
        );
        assert_eq!(users[0].uid, 0);
        assert_eq!(users[1].uid, 1000);
        assert_eq!(users[1].gid, 1000);
        assert_eq!(users[1].home, "/home/alice");
    }

    #[test]
    fn list_users_skips_missing_passwd_and_bad_lines_without_panicking() {
        let root = temp_root("users-bad");
        let empty = cfg(&root, &Arc::new(MockRunner::new()));
        assert!(
            empty.list_users().unwrap().is_empty(),
            "passwd 不存在时返回空表，不 panic"
        );

        make_user_home(&root, "alice");
        write_passwd(
            &root,
            "\
not a passwd line
short:x:1000
baduid:x:notnum:1000:X:/home/alice:/bin/bash
extra:x:1004:1004:X:/home/alice:/bin/bash:extra
noabs:x:1005:1005:X:relative:/bin/bash
ok:x:1002:1002:Ok:/home/alice:/bin/bash
",
        );
        let users = cfg(&root, &Arc::new(MockRunner::new()))
            .list_users()
            .unwrap();
        let names: Vec<&str> = users.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, vec!["ok"], "坏行/相对 home 跳过，不 panic");
    }

    #[test]
    fn key_path_for_resolves_root_and_users_and_rejects_unknown_names() {
        let root = temp_root("users-path");
        make_user_home(&root, "alice");
        write_passwd(&root, PASSWD_WITH_ALL_KINDS);
        let root_cfg = cfg(&root, &Arc::new(MockRunner::new()));

        assert!(
            root_cfg
                .key_path_for("root")
                .unwrap()
                .ends_with("/root/.ssh/authorized_keys")
        );
        let alice = root_cfg.key_path_for("alice").unwrap();
        assert!(
            alice.ends_with("/home/alice/.ssh/authorized_keys"),
            "{alice}"
        );

        for bad in [
            "", "nobody", "sys", "bob", "svc", "ghost", "../alice", "a/b", ".", "..",
        ] {
            assert!(
                root_cfg.key_path_for(bad).is_err(),
                "`{bad}` 必须报错，不能落到任意路径"
            );
        }
    }

    #[tokio::test]
    async fn add_key_for_writes_user_files_with_secure_modes_and_is_idempotent() {
        let root = temp_root("users-add");
        make_user_home(&root, "alice");
        write_passwd(&root, PASSWD_WITH_ALL_KINDS);
        let root_cfg = cfg(&root, &Arc::new(MockRunner::new()));
        let path = user_keys(&root, "alice");

        root_cfg.add_key_for("alice", KEY).await.unwrap();
        root_cfg.add_key_for("alice", KEY).await.unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{KEY}\n"));
        assert_eq!(text.matches(KEY).count(), 1, "重复添加必须幂等");
        #[cfg(unix)]
        {
            assert_eq!(mode_of(&path), 0o600);
            assert_eq!(mode_of(path.parent().unwrap()), 0o700);
        }
        assert_eq!(root_cfg.keys_for("alice").unwrap(), vec![KEY.to_string()]);
    }

    #[tokio::test]
    async fn remove_key_for_deletes_index_and_rejects_out_of_range() {
        let root = temp_root("users-remove");
        make_user_home(&root, "alice");
        write_passwd(&root, PASSWD_WITH_ALL_KINDS);
        let path = user_keys(&root, "alice");
        write(
            &path,
            &format!("# head\n{KEY}\nssh-rsa AAAAB3NzaC1yc2E= second\n"),
        );
        let root_cfg = cfg(&root, &Arc::new(MockRunner::new()));

        root_cfg.remove_key_for("alice", 1).await.unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# head"));
        assert!(!text.contains("AAAC3NzaC1lZDI1NTE5"), "{text}");
        assert!(text.contains("ssh-rsa AAAAB3NzaC1yc2E= second"), "{text}");

        let err = root_cfg.remove_key_for("alice", 2).await.unwrap_err();
        assert!(err.contains("越界"), "{err}");
        let err = root_cfg.remove_key_for("alice", 0).await.unwrap_err();
        assert!(err.contains("越界"), "{err}");
    }

    #[tokio::test]
    async fn removing_last_user_key_with_password_off_is_rejected_per_user() {
        let root = temp_root("users-lockout");
        make_user_home(&root, "alice");
        write_passwd(&root, PASSWD_WITH_ALL_KINDS);
        write(&main_config(&root), "PasswordAuthentication no\n");
        let path = user_keys(&root, "alice");
        write(&path, &format!("{KEY}\n"));
        let root_cfg = cfg(&root, &Arc::new(MockRunner::new()));

        let err = root_cfg.remove_key_for("alice", 1).await.unwrap_err();
        assert!(err.contains("alice"), "锁定文案必须点名用户：{err}");
        assert!(err.contains("密码登录已关闭"), "{err}");
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("{KEY}\n"),
            "被拒绝时不能动文件"
        );
        let err = root_cfg
            .preview_remove_key_for("alice", 1)
            .await
            .unwrap_err();
        assert!(err.contains("alice"), "预演也要拦：{err}");
    }

    #[tokio::test]
    async fn root_delegation_keeps_path_and_lockout_wording() {
        let root = temp_root("root-compat");
        write(&main_config(&root), "PasswordAuthentication no\n");
        write(&keys_path(&root), &format!("{KEY}\n"));
        let root_cfg = cfg(&root, &Arc::new(MockRunner::new()));

        assert_eq!(root_cfg.key_path_for("root").unwrap(), root_cfg.key_path());
        assert_eq!(root_cfg.keys().unwrap(), vec![KEY.to_string()]);
        let err = root_cfg.remove_key(1).await.unwrap_err();
        assert!(
            err.contains("/root/.ssh/authorized_keys"),
            "root 锁定文案保持原样：{err}"
        );
        // root 路径固定，不要求临时根里有 /etc/passwd。
        root_cfg
            .add_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOther admin@test")
            .await
            .unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlinked_ssh_dir_or_authorized_keys_is_rejected() {
        use std::os::unix::fs::symlink;

        let root = temp_root("users-symlink");
        make_user_home(&root, "alice");
        write_passwd(&root, PASSWD_WITH_ALL_KINDS);
        let root_cfg = cfg(&root, &Arc::new(MockRunner::new()));
        let alice_home = user_home(&root, "alice");
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();

        // 1) .ssh 是指向别处的软链
        symlink(&outside, alice_home.join(".ssh")).unwrap();
        let err = root_cfg.key_path_for("alice").unwrap_err();
        assert!(err.contains("软链"), "{err}");
        let err = root_cfg.add_key_for("alice", KEY).await.unwrap_err();
        assert!(err.contains("软链"), "{err}");
        assert!(!outside.join("authorized_keys").exists(), "不能顺着软链写");
        fs::remove_file(alice_home.join(".ssh")).unwrap();

        // 2) authorized_keys 本身是软链
        fs::create_dir_all(alice_home.join(".ssh")).unwrap();
        let target = root.join("outside_keys");
        write(&target, "keep\n");
        symlink(&target, alice_home.join(".ssh/authorized_keys")).unwrap();
        let err = root_cfg.key_path_for("alice").unwrap_err();
        assert!(err.contains("软链"), "{err}");
        let err = root_cfg.add_key_for("alice", KEY).await.unwrap_err();
        assert!(err.contains("软链"), "{err}");
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "keep\n",
            "不能顺着软链改文件"
        );
    }

    // ---------- 允许来源（SSH 来源 IP 白名单） ----------

    #[test]
    fn allowed_sources_accept_cidr_and_bare_ips_with_canonical_form() {
        let changes = SshChanges {
            allowed_sources: Some(vec![
                "203.0.113.0/24".into(),
                "2001:0DB8::/32".into(),
                "192.0.2.7".into(),
                "::1".into(),
                "0.0.0.0/0".into(),
                "2001:db8::/128".into(),
                "203.0.113.0/24".into(), // 重复项
                "  198.51.100.0/24  ".into(),
            ]),
            ..Default::default()
        };
        let out = changes.normalized().unwrap();
        assert_eq!(
            out.allowed_sources.unwrap(),
            vec![
                "203.0.113.0/24",
                "2001:db8::/32",
                "192.0.2.7/32",
                "::1/128",
                "0.0.0.0/0",
                "2001:db8::/128",
                "198.51.100.0/24",
            ],
            "规范化、裸 IP 补前缀、去重并保留首次出现顺序"
        );
    }

    #[test]
    fn allowed_sources_reject_malformed_hostnames_control_and_bad_prefixes() {
        for bad in [
            "example.com",
            "localhost",
            "10.0.0.0/33",
            "2001:db8::/129",
            "10.0.0.0/8/9",
            "10.0.0.0/",
            "10.0.0.0/+8",
            "10.0.0.0/ -8",
            "10.0.0.1\u{1}",
            "10.0.0.1 x",
            "1.2.3.256",
            "::gg",
            "*@10.0.0.0/8",
        ] {
            let changes = SshChanges {
                allowed_sources: Some(vec![bad.into()]),
                ..Default::default()
            };
            let err = changes.normalized().unwrap_err();
            assert!(err.contains("允许来源"), "`{bad}` 必须被拒绝：{err}");
        }
    }

    #[test]
    fn allowed_sources_cap_is_fifty_after_dedupe() {
        let unique_50: Vec<String> = (1..=50).map(|i| format!("10.0.{i}.0/24")).collect();
        let changes = SshChanges {
            allowed_sources: Some(unique_50.clone()),
            ..Default::default()
        };
        assert_eq!(
            changes.normalized().unwrap().allowed_sources.unwrap().len(),
            50
        );

        let mut dedupe_to_50 = unique_50;
        dedupe_to_50.push(dedupe_to_50[0].clone());
        assert!(
            SshChanges {
                allowed_sources: Some(dedupe_to_50),
                ..Default::default()
            }
            .normalized()
            .is_ok(),
            "去重后 50 条应允许"
        );

        let unique_51: Vec<String> = (1..=51).map(|i| format!("10.0.{i}.0/24")).collect();
        let err = SshChanges {
            allowed_sources: Some(unique_51),
            ..Default::default()
        }
        .normalized()
        .unwrap_err();
        assert!(err.contains("最多 50"), "{err}");
    }

    #[test]
    fn changes_with_only_allowlist_are_not_empty_and_clear_is_a_change() {
        let set = SshChanges {
            allowed_sources: Some(vec!["10.0.0.0/8".into()]),
            ..Default::default()
        };
        assert!(!set.is_empty());

        let clear = SshChanges {
            allowed_sources: Some(vec![]),
            ..Default::default()
        };
        assert!(!clear.is_empty(), "清空也是一项变更");
        assert_eq!(clear.normalized().unwrap().allowed_sources, Some(vec![]));
    }

    #[tokio::test]
    async fn allowlist_renders_one_line_and_clear_removes_it() {
        let root = temp_root("sources-render");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        write(&keys_path(&root), &format!("{KEY}\n"));
        let runner = ok_init(&root);
        let root_obj = cfg(&root, &runner);

        let report = root_obj
            .apply(&SshChanges {
                allowed_sources: Some(vec![
                    "203.0.113.0/24".into(),
                    "2001:0DB8::/32".into(),
                    "203.0.113.0/24".into(),
                ]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(
            report.allowed_sources,
            vec!["203.0.113.0/24", "2001:db8::/32"]
        );
        let text = fs::read_to_string(dropin(&root)).unwrap();
        assert!(
            text.contains("AllowUsers *@203.0.113.0/24 *@2001:db8::/32\n"),
            "{text}"
        );
        assert_eq!(text.matches("AllowUsers").count(), 1, "只写一行：{text}");

        // 无关变更必须保留面板块里的白名单。
        root_obj
            .apply(&SshChanges {
                permit_root_login: Some("no".into()),
                ..Default::default()
            })
            .await
            .unwrap();
        let text = fs::read_to_string(dropin(&root)).unwrap();
        assert!(
            text.contains("AllowUsers *@203.0.113.0/24 *@2001:db8::/32"),
            "{text}"
        );

        // 显式清空（Some(vec![]) 是一条变更，不是「不改」）。
        let report = root_obj
            .apply(&SshChanges {
                allowed_sources: Some(vec![]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(report.allowed_sources.is_empty());
        let text = fs::read_to_string(dropin(&root)).unwrap();
        assert!(!text.contains("AllowUsers"), "{text}");
        assert!(
            text.contains("PermitRootLogin no"),
            "清空不能带走其它面板值：{text}"
        );
    }

    #[tokio::test]
    async fn allowlist_refuses_when_main_config_has_external_acl() {
        let root = temp_root("sources-external-main");
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nAllowUsers deploy\nPort 22\n";
        write(&main_config(&root), main);
        let runner = ok_init(&root);

        let err = cfg(&root, &runner)
            .apply(&SshChanges {
                allowed_sources: Some(vec!["203.0.113.0/24".into()]),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(err.contains("AllowUsers"), "{err}");
        assert!(err.contains("手工合并"), "{err}");
        assert!(!dropin(&root).exists(), "拒绝时不能写文件");
        assert_eq!(fs::read_to_string(main_config(&root)).unwrap(), main);

        // 清空永远放行，即使主机自己还有 AllowUsers。
        cfg(&root, &runner)
            .apply(&SshChanges {
                allowed_sources: Some(vec![]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(dropin(&root).is_file());
        assert!(
            !fs::read_to_string(dropin(&root))
                .unwrap()
                .contains("AllowUsers"),
            "面板清空只删自己的行"
        );
    }

    #[tokio::test]
    async fn allowlist_refuses_when_sshd_config_d_has_external_acl() {
        let root = temp_root("sources-external-dropin");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        write(
            &root.join("etc/ssh/sshd_config.d/50-cloud-init.conf"),
            "AllowGroups admins\n",
        );
        let runner = ok_init(&root);

        let err = cfg(&root, &runner)
            .apply(&SshChanges {
                allowed_sources: Some(vec!["10.0.0.0/8".into()]),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(err.contains("AllowGroups"), "{err}");
        assert!(err.contains("50-cloud-init.conf"), "{err}");
        assert!(!dropin(&root).exists());
    }

    #[tokio::test]
    async fn commented_external_acl_and_zaobot_owned_lines_are_not_conflicts() {
        let root = temp_root("sources-not-external");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\n# AllowUsers deploy\nPort 22\n",
        );
        // 面板自己的 drop-in 里已有 AllowUsers：不是外部限制，应被新列表替换。
        write(&dropin(&root), "AllowUsers *@198.51.100.0/24\n");
        let runner = ok_init(&root);

        cfg(&root, &runner)
            .apply(&SshChanges {
                allowed_sources: Some(vec!["10.0.0.0/8".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        let text = fs::read_to_string(dropin(&root)).unwrap();
        assert!(text.contains("AllowUsers *@10.0.0.0/8"), "{text}");
        assert!(!text.contains("198.51.100.0/24"), "旧面板值被替换：{text}");
    }

    #[tokio::test]
    async fn zaobot_marker_block_in_main_is_not_an_external_conflict() {
        let root = temp_root("sources-marker");
        write(&main_config(&root), "Port 22\n");
        let runner = ok_init(&root);
        let root_obj = cfg(&root, &runner);

        root_obj
            .apply(&SshChanges {
                allowed_sources: Some(vec!["10.0.0.0/8".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        // 第二次设置新列表：主配置里的面板标记块不能把自己当外部限制。
        root_obj
            .apply(&SshChanges {
                allowed_sources: Some(vec!["192.168.0.0/16".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        let text = fs::read_to_string(main_config(&root)).unwrap();
        assert!(text.contains("AllowUsers *@192.168.0.0/16"), "{text}");
        assert!(!text.contains("10.0.0.0/8"), "{text}");
    }

    #[tokio::test]
    async fn status_parses_allowlist_from_the_zaobot_block() {
        let root = temp_root("sources-status-dropin");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\n",
        );
        write(
            &dropin(&root),
            &format!(
                "{ZAOBOT_BEGIN}\n\
                 AllowUsers *@10.0.0.0/8 *@2001:0DB8::/32 root@192.0.2.1 *@bogus\n\
                 {ZAOBOT_END}\n"
            ),
        );
        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();
        assert_eq!(
            status.allowed_sources,
            vec!["10.0.0.0/8", "2001:db8::/32"],
            "只收 *@CIDR；用户限定与非法项跳过"
        );

        // 没有 Include 时读主配置里的标记块。
        let root = temp_root("sources-status-main");
        write(
            &main_config(&root),
            &format!("{ZAOBOT_BEGIN}\nAllowUsers *@192.168.0.0/16\n{ZAOBOT_END}\nPort 22\n"),
        );
        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status()
            .await
            .unwrap();
        assert_eq!(status.allowed_sources, vec!["192.168.0.0/16"]);
        assert_eq!(status.port, 22);
    }

    #[tokio::test]
    async fn preview_lists_the_allowusers_line_without_writing() {
        let root = temp_root("sources-preview");
        write(
            &main_config(&root),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let runner = Arc::new(MockRunner::new());
        let preview = cfg(&root, &runner)
            .preview(&SshChanges {
                allowed_sources: Some(vec!["203.0.113.0/24".into()]),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            preview
                .lines
                .iter()
                .any(|line| line == "AllowUsers *@203.0.113.0/24"),
            "{:?}",
            preview.lines
        );
        assert_eq!(preview.allowed_sources, vec!["203.0.113.0/24"]);
        assert!(!dropin(&root).exists(), "预演不能写文件");
        assert!(
            !runner.calls().iter().any(|c| c == "sshd -t"),
            "预演不能执行 sshd -t：{:?}",
            runner.calls()
        );
    }
}
