//! fail2ban 的两套 jail：SSH 防爆破与 WAF 自动封禁。
//!
//! 边界只有三个文件（测试根下同理）：
//!
//! ```text
//! /etc/fail2ban/jail.d/00-zaobot-sshd.local
//! /etc/fail2ban/jail.d/00-zaobot-waf.local
//! /etc/fail2ban/filter.d/zaobot-waf.conf
//! ```
//!
//! 其他 jail、`jail.conf`、`fail2ban.conf` 一概不读不写。关闭只删自己的
//! jail 文件再 reload——`fail2ban` 本体与其他 jail 继续工作。
//!
//! 三条硬约束：
//!
//! 1. **不自动装包**：`fail2ban-client` 不在 PATH 上时，状态返回
//!    `installed:false` 并附安装命令，写动作直接失败。
//! 2. **命令一律 argv**：`fail2ban-client` 按 PATH 调用，没有 `sh -c`。
//! 3. **失败恢复**：写文件前备份，`-t` / reload / 轮询 jail 启动任一步失败，
//!    原样写回并再 reload 一次。
//!
//! WAF 的 `failregex` 与 S-04a 的 `block.log` 逐字对齐：每行以 ISO 时间开头，
//! IP 是第二个 tab 字段。`datepattern` 告诉 fail2ban 从哪里取时间，
//! `^\\S+\\t<HOST>\\t` 取出 IP。两边任何一方改格式，测试里的样例行会先红。
//!
//! 另有第四个面板自有文件（不在 `/etc` 下）：
//!
//! ```text
//! <data_dir>/fail2ban/trusted-ips
//! ```
//!
//! 每行一个 IP 或 CIDR（最多 50 条，0600，原子写），只用来扩大 `ignoreip`：
//! 它是 fail2ban 的放行项，**不是** SSH 访问白名单。

use serde::{Deserialize, Serialize};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zaobot_tools::{CmdOutput, CommandRunner};

use crate::sshconf::SshConfigRoot;

/// 状态接口里使用的 jail 键。
pub const JAIL_SSHD: &str = "sshd";
pub const JAIL_WAF: &str = "waf";

const CLIENT: &str = "fail2ban-client";

/// 两套 zaobot jail 共用：本机回环与全部私网段永不自动封禁。
/// 单机运维场景下管理员从内网/跳板机连入，误封自己的代价远大于放过内网爆破。
const ZAOBOT_IGNOREIP: &str = "127.0.0.1/8 ::1 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 fc00::/7";

/// OpenSSH 9.8+ 把每连接进程拆成 `sshd-session`，认证日志的 `_COMM` 随之改变；
/// Debian 的单元名是 `ssh.service`（`sshd.service` 只是 alias，journal 里记的是前者）。
/// 显式写全四种匹配，既不依赖宿主打包 filter 的默认值，也避开 alias 在
/// journal 里选不中任何条目；`+` 在 fail2ban 里是 OR。
const SSHD_JOURNALMATCH: &str =
    "_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session";

const SSHD_FILE: &str = "00-zaobot-sshd.local";
const WAF_FILE: &str = "00-zaobot-waf.local";
const WAF_FILTER_FILE: &str = "zaobot-waf.conf";

/// 面板自有放行列表（`<data_dir>/fail2ban/trusted-ips`）的文件名。
const TRUSTED_FILE: &str = "trusted-ips";

/// 面板自有放行列表的最大条数。超出导致写动作失败，文件里超出的行在读取时忽略。
pub const TRUSTED_MAX: usize = 50;

/// 坏行警告的有界上限：最多展示前 3 条、每条 80 个字符。
const TRUSTED_NOTE_EXAMPLES: usize = 3;
const TRUSTED_NOTE_CHARS: usize = 80;

const READ_TIMEOUT_SECS: u64 = 10;
const WRITE_TIMEOUT_SECS: u64 = 60;

/// reload 后等待 jail 出现的上限。
const JAIL_WAIT: Duration = Duration::from_secs(10);
const JAIL_POLL: Duration = Duration::from_millis(500);

pub const INSTALL_HINT: &str = "未安装 fail2ban：apt install fail2ban（Debian/Ubuntu）或 dnf/yum install fail2ban（RHEL 系）、\
     zypper install fail2ban（openSUSE）";

/// WAF filter 的逐字内容。S-04a 的 `block.log` 格式：
/// `$time_iso8601\t$remote_addr\t$host\t"$request"\t$status\t$waf_rule\t"$http_user_agent"`。
///
/// `%%` 是 fail2ban 配置层对 `%` 的转义；写进 filter.d 后 Python 看到的是
/// `^%Y-%m-%dT%H:%M:%S`。`\t` 是真正的制表符，不是字面量 `\` + `t`。
pub const WAF_FILTER_TEXT: &str = "[Definition]\ndatepattern = ^%%Y-%%m-%%dT%%H:%%M:%%S\nfailregex = ^\\S+\\t<HOST>\\t\nignoreregex =\n";

/// 两套 jail。参数、文件、client 里的 jail 名都由它派生。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Jail {
    Sshd,
    Waf,
}

impl Jail {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            JAIL_SSHD => Ok(Self::Sshd),
            JAIL_WAF => Ok(Self::Waf),
            other => Err(format!("jail 只能是 sshd 或 waf，收到 `{other}`")),
        }
    }

    /// 状态接口里的键。
    pub fn key(self) -> &'static str {
        match self {
            Self::Sshd => JAIL_SSHD,
            Self::Waf => JAIL_WAF,
        }
    }

    /// fail2ban 里真正的 jail 名（`fail2ban-client status <name>`）。
    pub fn name(self) -> &'static str {
        match self {
            Self::Sshd => "zaobot-sshd",
            Self::Waf => "zaobot-waf",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Sshd => SSHD_FILE,
            Self::Waf => WAF_FILE,
        }
    }
}

/// 状态接口的响应形状。直接序列化给前端。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct F2bStatus {
    pub installed: bool,
    pub running: bool,
    /// 未安装 / 未运行 / 放行文件有坏行时的说明；一切正常时为空。
    pub message: String,
    pub jails: JailsStatus,
    pub banned: Banned,
    /// 面板自有的放行列表（不含固定面板网段与宿主 `[DEFAULT] ignoreip`）。
    /// 坏行被忽略，这里只出现校验通过、归一化后的条目。
    pub trusted_ips: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JailsStatus {
    pub sshd: Option<JailStatus>,
    pub waf: Option<JailStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Banned {
    pub sshd: Vec<String>,
    pub waf: Vec<String>,
}

/// 从我们自己的 jail 文件解析出来的参数。`None` = 没有这个文件（未启用）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct JailStatus {
    pub enabled: bool,
    pub file: String,
    pub filter: Option<String>,
    pub backend: Option<String>,
    pub port: Option<String>,
    pub logpath: Option<String>,
    pub maxretry: Option<u32>,
    pub findtime: Option<String>,
    pub bantime: Option<String>,
    // —— 运行时如实报告（全部只读） ——
    /// 本地 jail 文件里的 `journalmatch`。
    pub journalmatch: Option<String>,
    /// 本地 jail 文件里的 `ignoreip`。
    pub ignoreip: Option<String>,
    /// `fail2ban-client get <jail> journalmatch` 的实际值；读不到为 `None`。
    pub effective_journalmatch: Option<String>,
    /// `fail2ban-client get <jail> logpath` 的实际值；读不到为 `None`。
    pub effective_logpath: Option<String>,
    /// `fail2ban-client status <jail>` 里的 `Total failed`；缺失或异常为 0。
    pub total_failed: u64,
    /// `fail2ban-client status <jail>` 里的 `Currently banned`；缺失或异常为 0。
    pub currently_banned: u64,
    /// `None` = 未启用，或运行时状态读不到（未知）。
    pub healthy: Option<bool>,
    /// 不健康或无法判定时的一句话中文原因。
    pub health_detail: String,
}

impl JailStatus {
    /// 把 `fail2ban-client` 查询到的运行时值并进本地状态，并据此判定健康。
    fn apply_live(&mut self, live: &LiveJailStatus) {
        self.effective_journalmatch = live.effective_journalmatch.clone();
        self.effective_logpath = live.effective_logpath.clone();
        self.total_failed = live.total_failed;
        self.currently_banned = live.currently_banned;
        let (healthy, detail) = evaluate_health(
            self.enabled,
            self.backend.as_deref(),
            self.effective_journalmatch.as_deref(),
            self.effective_logpath.as_deref(),
            live.runtime_readable,
            self.total_failed,
        );
        self.healthy = healthy;
        self.health_detail = detail;
    }
}

/// 一次 `fail2ban-client` 运行时查询的结果。取不到的字段保持 `None` / 0，
/// 状态接口据此如实降级，绝不因为 client 失败而让整个 GET 报错。
#[derive(Debug, Clone, Default)]
struct LiveJailStatus {
    banned: Vec<String>,
    total_failed: u64,
    currently_banned: u64,
    effective_journalmatch: Option<String>,
    effective_logpath: Option<String>,
    /// 两次 `get` 里至少有一次给出了可解读的回答（含「未配置」哨兵）。
    /// `false` = 两条命令都失败或输出无法识别，健康状态只能判「未知」。
    runtime_readable: bool,
}

/// 一次 `fail2ban-client get` 的结果。`readable` 区分「client 明确回答
/// 没有配置」与「根本没问出来」：两者都可能是 `value == None`，但健康判定
/// 只有前者才有资格下结论。
#[derive(Debug, Clone, Default)]
struct GetOutcome {
    value: Option<String>,
    readable: bool,
}

/// 一次 apply。`None` = 不改这一项（沿用文件里的值，没有文件就用默认值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct F2bApply {
    pub jail: Jail,
    pub enabled: bool,
    pub maxretry: Option<u32>,
    /// 分钟
    pub findtime_min: Option<u32>,
    /// 分钟
    pub bantime_min: Option<u32>,
    /// 只用于拼 WAF jail 的 `logpath = <data_dir>/waf/block.log`。
    /// 不传则沿用 `F2bRoot` 构造时的 data_dir（生产是 `Config::default()`）。
    pub data_dir: Option<String>,
}

impl F2bApply {
    /// 参数范围在这里收口。动作层不重复写一遍边界，剧本怎么调都逃不掉。
    pub fn validated(&self) -> Result<Self, String> {
        let out = self.clone();
        if let Some(v) = out.maxretry
            && !(1..=100).contains(&v)
        {
            return Err(format!("maxretry 应在 1-100，收到 {v}"));
        }
        if let Some(v) = out.findtime_min
            && !(1..=1440).contains(&v)
        {
            return Err(format!("findtime 应在 1-1440 分钟，收到 {v}"));
        }
        if let Some(v) = out.bantime_min
            && !(1..=525_600).contains(&v)
        {
            return Err(format!("bantime 应在 1-525600 分钟，收到 {v}"));
        }
        if let Some(dir) = &out.data_dir {
            check_data_dir(dir)?;
        }
        Ok(out)
    }
}

/// 更新面板自有 fail2ban 放行列表的请求。
///
/// `ips` 是换行或逗号分隔的 IP/CIDR；空串表示清空文件。它不是 SSH 访问
/// 白名单，只把地址并入两套 zaobot jail 的 `ignoreip`。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct F2bTrustedIps {
    pub ips: String,
    /// 可选覆盖；不传则用 `F2bRoot` 构造时的 data_dir（生产是 `Config`）。
    pub data_dir: Option<String>,
}

/// 校验并归一化后的请求。写入、预演与报告共用这一份条目。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct F2bTrustedIpsInput {
    pub ips: Vec<String>,
    pub data_dir: Option<String>,
}

impl F2bTrustedIps {
    /// 参数边界只写这一处：动作层与剧本怎么调都逃不掉。
    pub fn validated(&self) -> Result<F2bTrustedIpsInput, String> {
        if let Some(dir) = &self.data_dir {
            check_data_dir(dir)?;
        }
        Ok(F2bTrustedIpsInput {
            ips: parse_trusted_ips(&self.ips)?,
            data_dir: self.data_dir.clone(),
        })
    }
}

/// 将被写入（或删除）的一个文件。预演与真实执行共用这个形状。
#[derive(Debug, Clone)]
pub struct FilePlan {
    pub path: String,
    /// `None` = 删除该文件。
    pub content: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ApplyPlan {
    pub jail: Jail,
    pub files: Vec<FilePlan>,
    /// 按执行顺序：`-t`（若支持）→ reload → status（仅启用时）。
    pub commands: Vec<String>,
}

/// 放行列表的预演：文件清单（trusted-ips 永远排第一）与将执行的命令。
#[derive(Debug, Clone)]
pub struct TrustedIpsPlan {
    pub file: String,
    pub ips: Vec<String>,
    /// 会被重新应用的 zaobot jail 键（`sshd` / `waf`）。
    pub jails: Vec<String>,
    pub files: Vec<FilePlan>,
    pub commands: Vec<String>,
}

/// 真实写入后的报告。字段与 `F2bApplyReport` 对齐：touched / backup /
/// reloaded / jail_up。
#[derive(Debug, Clone, Default)]
pub struct TrustedIpsReport {
    pub file: String,
    pub ips: Vec<String>,
    pub touched: Vec<String>,
    pub backup: Option<String>,
    pub reloaded: bool,
    pub jails: Vec<String>,
    pub jail_up: bool,
}

/// 真实执行后的报告。
#[derive(Debug, Clone, Default)]
pub struct F2bApplyReport {
    pub jail: String,
    pub file: String,
    pub enabled: bool,
    /// 写入或删除的路径（按执行顺序）。
    pub touched: Vec<String>,
    /// 有备份的文件（新建文件没有备份）。
    pub backup: Option<String>,
    pub reloaded: bool,
    pub jail_up: bool,
    /// jail 已起来但运行时健康检查不通过时的一句话原因；
    /// 健康或不可判定时为 `None`（配置仍然保留，不回滚）。
    pub health_detail: Option<String>,
}

/// 配置根。生产固定 `/`，测试用临时目录；data_dir 用来拼 WAF 的 logpath。
#[derive(Clone)]
pub struct F2bRoot {
    root: PathBuf,
    data_dir: PathBuf,
    runner: Arc<dyn CommandRunner>,
}

impl F2bRoot {
    pub fn new(
        root: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        Self {
            root: root.into(),
            data_dir: data_dir.into(),
            runner,
        }
    }

    /// 生产入口：路径写死 `/`，数据目录取 `Config` 的默认解析
    /// （systemd 单元传的就是 `--data-dir /var/lib/zaobot`；`ZAOBOT_DATA_DIR`
    /// 仍然生效）。动作层不接受路径参数，否则调用方就能把 logpath 指到别处。
    pub fn production(runner: Arc<dyn CommandRunner>) -> Self {
        let data_dir = zaobot_core::Config::default().data_dir;
        Self::new("/", data_dir, runner)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn jail_dir(&self) -> PathBuf {
        self.root.join("etc/fail2ban/jail.d")
    }

    fn filter_dir(&self) -> PathBuf {
        self.root.join("etc/fail2ban/filter.d")
    }

    fn jail_path(&self, jail: Jail) -> PathBuf {
        self.jail_dir().join(jail.file_name())
    }

    fn waf_filter_path(&self) -> PathBuf {
        self.filter_dir().join(WAF_FILTER_FILE)
    }

    fn waf_log(&self) -> PathBuf {
        self.data_dir.join("waf/block.log")
    }

    /// WAF jail 的 logpath：调用方给了 data_dir 就用它，否则用构造 F2bRoot
    /// 时的目录。build_plan 与日志文件保障共用，避免两处路径漂移。
    fn waf_logpath(&self, data_dir: Option<&str>) -> PathBuf {
        data_dir
            .map(|d| PathBuf::from(d).join("waf/block.log"))
            .unwrap_or_else(|| self.waf_log())
    }

    pub fn jail_file(&self, jail: Jail) -> String {
        self.jail_path(jail).display().to_string()
    }

    pub fn waf_filter_file(&self) -> String {
        self.waf_filter_path().display().to_string()
    }

    /// 写入 jail 的 `ignoreip`：面板固定网段 + 宿主 `[DEFAULT] ignoreip`
    /// + 面板自有放行列表的并集。
    ///
    /// fail2ban 中 jail 段的 `ignoreip` 是**替换**而非追加 `[DEFAULT]` 的；
    /// 只写死面板网段会丢掉管理员自己配置的放行 IP。按 fail2ban 的加载顺序读
    /// `jail.conf` → `jail.local` → `jail.d/*.conf`（同名键后者覆盖前者，
    /// 文件按字典序），只取 `[DEFAULT]` 段里的 `ignoreip`。
    /// 任何文件读不到都跳过；一个宿主值都没有时就是 `ZAOBOT_IGNOREIP`。
    ///
    /// 面板自有列表的坏行只跳过并给有界警告，绝不让状态/应用失败。
    fn effective_ignoreip(&self) -> String {
        let trusted = self.read_trusted_ips();
        if let Some(note) = trusted.note() {
            eprintln!("zaobot fail2ban: {note}");
        }
        self.effective_ignoreip_with(&trusted.entries)
    }

    /// 与 [`Self::effective_ignoreip`] 相同的合并，但用调用方给的条目
    /// （写动作预演要显示“新”列表，而不是磁盘上的旧文件）。
    fn effective_ignoreip_with(&self, trusted: &[String]) -> String {
        merge_ignoreip(self.host_default_ignoreip().as_deref(), trusted)
    }

    /// 宿主 `[DEFAULT] ignoreip`，按 fail2ban 的加载顺序取最后一个。
    fn host_default_ignoreip(&self) -> Option<String> {
        let mut host = None;
        for path in [
            self.root.join("etc/fail2ban/jail.conf"),
            self.root.join("etc/fail2ban/jail.local"),
        ] {
            if let Some(value) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| parse_default_ignoreip(&text))
            {
                host = Some(value);
            }
        }

        let mut confs: Vec<(String, PathBuf)> = Vec::new();
        if let Ok(entries) = fs::read_dir(self.jail_dir()) {
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name.ends_with(".conf") {
                    confs.push((name.to_string(), path));
                }
            }
        }
        confs.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, path) in confs {
            if let Some(value) = fs::read_to_string(&path)
                .ok()
                .and_then(|text| parse_default_ignoreip(&text))
            {
                host = Some(value);
            }
        }
        host
    }

    /// 面板自有放行列表的路径。动作可覆盖 data_dir；状态读取永远用
    /// `F2bRoot` 构造时的目录。
    fn trusted_ips_path(&self, data_dir: Option<&str>) -> PathBuf {
        data_dir
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_dir.clone())
            .join("fail2ban")
            .join(TRUSTED_FILE)
    }

    /// 读出面板自有列表。文件不存在等于空列表；读失败、坏行、重复与超过上限
    /// 都只记有界 note，不报错——状态接口的契约是“降级不失败”。
    fn read_trusted_ips(&self) -> TrustedIpsRead {
        read_trusted_ips_file(&self.trusted_ips_path(None))
    }

    // ---------------- 状态 ----------------

    /// `jail` 为 `Some` 时只向 client 查询那个 jail 的封禁列表与运行时字段；
    /// 两个本地文件仍然都解析（页面要同时显示开关状态）。
    pub async fn status(&self, jail: Option<Jail>) -> Result<F2bStatus, String> {
        let installed = self.client_installed().await;
        let running = if installed {
            self.client_running().await
        } else {
            false
        };

        let mut sshd = self.local_jail_status(Jail::Sshd);
        let mut waf = self.local_jail_status(Jail::Waf);
        let mut banned = Banned::default();

        if running {
            for j in [Jail::Sshd, Jail::Waf] {
                let include = match jail {
                    Some(only) => only == j,
                    None => true,
                };
                if !include {
                    continue;
                }
                // 没有本地 jail 文件就不必问 `get`：页面不会展示它的运行时字段。
                let has_local = match j {
                    Jail::Sshd => sshd.is_some(),
                    Jail::Waf => waf.is_some(),
                };
                let live = self.live_jail_status(j, has_local).await;
                let local = match j {
                    Jail::Sshd => sshd.as_mut(),
                    Jail::Waf => waf.as_mut(),
                };
                if let Some(local) = local {
                    local.apply_live(&live);
                }
                match j {
                    Jail::Sshd => banned.sshd = live.banned,
                    Jail::Waf => banned.waf = live.banned,
                }
            }
        } else {
            // 客户端没跑：本地文件照常展示，运行时字段保持「未知」。
            for local in [sshd.as_mut(), waf.as_mut()].into_iter().flatten() {
                if local.enabled {
                    local.health_detail =
                        "fail2ban 未运行，无法读取 jail 的实际日志配置".to_string();
                }
            }
        }

        let mut message = if !installed {
            INSTALL_HINT.to_string()
        } else if !running {
            "fail2ban 已安装但未运行：systemctl status fail2ban 查看原因".to_string()
        } else {
            String::new()
        };

        // 面板自有列表的坏行只影响这一句话，不影响 installed/running/jails。
        let trusted = self.read_trusted_ips();
        if let Some(note) = trusted.note() {
            message = if message.is_empty() {
                note
            } else {
                format!("{message}；{note}")
            };
        }

        Ok(F2bStatus {
            installed,
            running,
            message,
            jails: JailsStatus { sshd, waf },
            banned,
            trusted_ips: trusted.entries,
        })
    }

    fn local_jail_status(&self, jail: Jail) -> Option<JailStatus> {
        let path = self.jail_path(jail);
        let text = fs::read_to_string(&path).ok()?;
        let kv = parse_key_values(&text);
        Some(JailStatus {
            enabled: kv
                .get("enabled")
                .map(|v| v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            file: path.display().to_string(),
            filter: kv.get("filter").cloned(),
            backend: kv.get("backend").cloned(),
            port: kv.get("port").cloned(),
            logpath: kv.get("logpath").cloned(),
            maxretry: kv.get("maxretry").and_then(|v| v.parse().ok()),
            findtime: kv.get("findtime").cloned(),
            bantime: kv.get("bantime").cloned(),
            journalmatch: kv.get("journalmatch").cloned(),
            ignoreip: kv.get("ignoreip").cloned(),
            ..Default::default()
        })
    }

    /// 运行时查询：`status <jail>` 给封禁列表与计数，`get <jail> ...` 给实际
    /// 日志配置。任何一条失败都只退化为 `None` / 0，绝不让状态接口报错。
    async fn live_jail_status(&self, jail: Jail, with_gets: bool) -> LiveJailStatus {
        let mut live = LiveJailStatus::default();
        if let Ok(out) = self.client_status(jail).await
            && out.success()
        {
            live.banned = parse_banned(&out.stdout);
            let (failed, currently_banned) = parse_status_counts(&out.stdout);
            live.total_failed = failed;
            live.currently_banned = currently_banned;
        }
        if with_gets {
            let journalmatch = self.client_get(jail, "journalmatch").await;
            let logpath = self.client_get(jail, "logpath").await;
            live.effective_journalmatch = journalmatch.value;
            live.effective_logpath = logpath.value;
            live.runtime_readable = journalmatch.readable || logpath.readable;
        }
        live
    }

    // ---------------- 预演 ----------------

    /// 只读：不写文件、不调用 `fail2ban-client`。
    pub async fn preview(&self, req: &F2bApply) -> Result<ApplyPlan, String> {
        let req = req.validated()?;
        self.build_plan(&req).await
    }

    async fn build_plan(&self, req: &F2bApply) -> Result<ApplyPlan, String> {
        self.build_plan_with_ignoreip(req, None).await
    }

    /// `ignoreip_override` 让“更新放行列表”的预演显示新列表；普通
    /// 启用/调参走 `None`，从磁盘上的 trusted-ips 合并。
    async fn build_plan_with_ignoreip(
        &self,
        req: &F2bApply,
        ignoreip_override: Option<&str>,
    ) -> Result<ApplyPlan, String> {
        let req = req.validated()?;
        let existing = fs::read_to_string(self.jail_path(req.jail))
            .ok()
            .map(|text| parse_key_values(&text))
            .unwrap_or_default();

        let (default_retry, default_find, default_ban) = match req.jail {
            Jail::Sshd => (5u32, "10m".to_string(), "120m".to_string()),
            Jail::Waf => (20u32, "5m".to_string(), "60m".to_string()),
        };
        let maxretry = req
            .maxretry
            .or_else(|| existing.get("maxretry").and_then(|v| v.parse().ok()))
            .unwrap_or(default_retry);
        let findtime = req
            .findtime_min
            .map(|m| format!("{m}m"))
            .or_else(|| existing.get("findtime").cloned())
            .unwrap_or(default_find);
        let bantime = req
            .bantime_min
            .map(|m| format!("{m}m"))
            .or_else(|| existing.get("bantime").cloned())
            .unwrap_or(default_ban);

        let mut files = Vec::new();
        let mut commands = Vec::new();
        if !req.enabled {
            files.push(FilePlan {
                path: self.jail_file(req.jail),
                content: None,
            });
            commands.push(format!("{CLIENT} reload"));
            return Ok(ApplyPlan {
                jail: req.jail,
                files,
                commands,
            });
        }

        let ignoreip = match ignoreip_override {
            Some(value) => value.to_string(),
            None => self.effective_ignoreip(),
        };
        let content = match req.jail {
            Jail::Sshd => {
                let port = self.ssh_port().await;
                sshd_jail_text(port, maxretry, &findtime, &bantime, &ignoreip)
            }
            Jail::Waf => {
                let logpath = self.waf_logpath(req.data_dir.as_deref());
                waf_jail_text(
                    &logpath.display().to_string(),
                    maxretry,
                    &findtime,
                    &bantime,
                    &ignoreip,
                )
            }
        };
        files.push(FilePlan {
            path: self.jail_file(req.jail),
            content: Some(content),
        });
        if req.jail == Jail::Waf {
            files.push(FilePlan {
                path: self.waf_filter_file(),
                content: Some(WAF_FILTER_TEXT.to_string()),
            });
        }

        commands.push(format!("{CLIENT} -t"));
        commands.push(format!("{CLIENT} reload"));
        commands.push(format!("{CLIENT} status {}", req.jail.name()));
        Ok(ApplyPlan {
            jail: req.jail,
            files,
            commands,
        })
    }

    // ---------------- 应用 ----------------

    pub async fn apply(&self, req: &F2bApply) -> Result<F2bApplyReport, String> {
        let req = req.validated()?;
        if !self.client_installed().await {
            return Err(INSTALL_HINT.into());
        }

        // fail2ban 对每个 jail 的 logpath 做存在性检查（#1789 / #3567）。全新
        // 安装上 block.log 还没被 nginx 创建，`-t` 会失败并让启用永远回滚。
        // 真实执行前先把文件补上；失败即 apply 失败，此时尚未写 jail/filter。
        let mut touched = Vec::new();
        if req.enabled && req.jail == Jail::Waf {
            let (logpath, created) = self.ensure_waf_log(&req)?;
            if created {
                touched.push(logpath.display().to_string());
            }
        }

        let plan = self.build_plan(&req).await?;
        let backups = self.backup_all(&plan)?;
        for file in &plan.files {
            self.write_plan(file)?;
        }

        // `fail2ban-client -t` 在 0.10.2+ 才有；旧版会报 unknown option。
        // 那种情况不算失败——真正的兜底是下面的 reload 与 jail 轮询。
        if let Err(e) = self.client_test().await {
            let restore = self.restore_all(&backups);
            let reload = self.reload_best_effort().await;
            return Err(format!(
                "fail2ban 配置检查未通过，{restore}；{reload}；原始错误：{e}"
            ));
        }

        if let Err(e) = self.reload().await {
            let restore = self.restore_all(&backups);
            let reload = self.reload_best_effort().await;
            return Err(format!(
                "fail2ban-client reload 失败，{restore}；{reload}；原始错误：{e}"
            ));
        }

        let mut health_detail = None;
        if req.enabled {
            let jail_status = match self.wait_jail(req.jail).await {
                Ok(out) => out,
                Err(e) => {
                    let restore = self.restore_all(&backups);
                    let reload = self.reload_best_effort().await;
                    return Err(format!(
                        "reload 后 10 秒内没有确认 {} 启动，{restore}；{reload}；原始错误：{e}",
                        req.jail.name()
                    ));
                }
            };
            // 配置已写入且 jail 已起来。健康与否取决于宿主 sshd 版本与 journal
            // 内容，回滚配置解决不了「读不到日志」，所以只报告、不回滚。
            let (total_failed, _) = parse_status_counts(&jail_status.stdout);
            let backend = self.local_jail_status(req.jail).and_then(|s| s.backend);
            let journalmatch = self.client_get(req.jail, "journalmatch").await;
            let logpath = self.client_get(req.jail, "logpath").await;
            let runtime_readable = journalmatch.readable || logpath.readable;
            let (healthy, detail) = evaluate_health(
                true,
                backend.as_deref(),
                journalmatch.value.as_deref(),
                logpath.value.as_deref(),
                runtime_readable,
                total_failed,
            );
            if healthy == Some(false) {
                health_detail = Some(detail);
            }
        }

        touched.extend(plan.files.iter().map(|f| f.path.clone()));
        Ok(F2bApplyReport {
            jail: req.jail.key().to_string(),
            file: self.jail_file(req.jail),
            enabled: req.enabled,
            touched,
            backup: backups
                .iter()
                .filter_map(|b| b.backup_path.as_ref())
                .map(|p| p.display().to_string())
                .next(),
            reloaded: true,
            jail_up: req.enabled,
            health_detail,
        })
    }

    // ---------------- 面板自有放行列表 ----------------

    /// 只读预演：不写 trusted-ips、不改 jail、不调用 `fail2ban-client`。
    /// 启用的 zaobot jail 会用“新列表”重新生成文本，方便前端看清将写入的内容。
    pub async fn preview_trusted_ips(&self, req: &F2bTrustedIps) -> Result<TrustedIpsPlan, String> {
        let input = req.validated()?;
        self.build_trusted_plan(&input).await
    }

    async fn build_trusted_plan(
        &self,
        input: &F2bTrustedIpsInput,
    ) -> Result<TrustedIpsPlan, String> {
        let file = self
            .trusted_ips_path(input.data_dir.as_deref())
            .display()
            .to_string();
        let ignoreip = self.effective_ignoreip_with(&input.ips);
        let enabled = self.enabled_zaobot_jails();

        let mut files = vec![FilePlan {
            path: file.clone(),
            content: Some(trusted_ips_content(&input.ips)),
        }];
        let mut commands = vec![format!("{CLIENT} -t"), format!("{CLIENT} reload")];
        let mut jails = Vec::new();
        for jail in enabled {
            let apply = F2bApply {
                jail,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: input.data_dir.clone(),
            }
            .validated()?;
            let plan = self
                .build_plan_with_ignoreip(&apply, Some(&ignoreip))
                .await?;
            files.extend(plan.files);
            jails.push(jail.key().to_string());
            commands.push(format!("{CLIENT} status {}", jail.name()));
        }

        Ok(TrustedIpsPlan {
            file,
            ips: input.ips.clone(),
            jails,
            files,
            commands,
        })
    }

    /// 写入放行列表，再重写所有**当前已启用**的 zaobot jail（沿用文件里已有的
    /// maxretry/findtime/bantime），最后 `-t` + reload + 轮询 jail。
    ///
    /// 任何一步失败都恢复所有被改的文件（trusted-ips 连同 0600 权限）并再
    /// reload 一次旧配置——与 `apply` 的失败恢复一致。
    pub async fn apply_trusted_ips(&self, req: &F2bTrustedIps) -> Result<TrustedIpsReport, String> {
        let input = req.validated()?;
        if !self.client_installed().await {
            return Err(INSTALL_HINT.into());
        }

        // 启用的 WAF jail 会被重写；确保 block.log 存在，免得 `-t` 因
        // 缺失 logpath 失败。与 `apply` 相同，失败发生在写任何文件之前。
        let mut touched = Vec::new();
        for jail in self.enabled_zaobot_jails() {
            if jail != Jail::Waf {
                continue;
            }
            let apply = F2bApply {
                jail,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: input.data_dir.clone(),
            };
            let (logpath, created) = self.ensure_waf_log(&apply)?;
            if created {
                touched.push(logpath.display().to_string());
            }
        }

        let plan = self.build_trusted_plan(&input).await?;
        let trusted_path = Path::new(&plan.file);

        let mut backups = vec![self.backup_one(trusted_path, 0o600)?];
        for file in plan.files.iter().skip(1) {
            backups.push(self.backup_one(Path::new(&file.path), 0o644)?);
        }

        // trusted-ips 是 0600；其余 jail/filter 沿用 0644。
        match &plan.files[0].content {
            Some(content) => atomic_write(trusted_path, content.as_bytes(), 0o600)
                .map_err(|e| format!("写入 {} 失败：{e}", plan.file))?,
            None => return Err(format!("{} 的写入内容缺失", plan.file)),
        }
        for file in plan.files.iter().skip(1) {
            self.write_plan(file)?;
        }

        if let Err(e) = self.client_test().await {
            let restore = self.restore_all(&backups);
            let reload = self.reload_best_effort().await;
            return Err(format!(
                "fail2ban 配置检查未通过，{restore}；{reload}；原始错误：{e}"
            ));
        }

        if let Err(e) = self.reload().await {
            let restore = self.restore_all(&backups);
            let reload = self.reload_best_effort().await;
            return Err(format!(
                "fail2ban-client reload 失败，{restore}；{reload}；原始错误：{e}"
            ));
        }

        for key in &plan.jails {
            let jail = Jail::parse(key)?;
            if let Err(e) = self.wait_jail(jail).await {
                let restore = self.restore_all(&backups);
                let reload = self.reload_best_effort().await;
                return Err(format!(
                    "reload 后 10 秒内没有确认 {} 启动，{restore}；{reload}；原始错误：{e}",
                    jail.name()
                ));
            }
        }

        touched.extend(plan.files.iter().map(|f| f.path.clone()));
        Ok(TrustedIpsReport {
            file: plan.file,
            ips: plan.ips,
            touched,
            backup: backups
                .iter()
                .filter_map(|b| b.backup_path.as_ref())
                .map(|p| p.display().to_string())
                .next(),
            reloaded: true,
            jails: plan.jails,
            jail_up: true,
        })
    }

    /// 当前已启用的 zaobot jail，顺序固定 sshd → waf。
    fn enabled_zaobot_jails(&self) -> Vec<Jail> {
        [Jail::Sshd, Jail::Waf]
            .into_iter()
            .filter(|jail| {
                self.local_jail_status(*jail)
                    .is_some_and(|status| status.enabled)
            })
            .collect()
    }

    async fn wait_jail(&self, jail: Jail) -> Result<CmdOutput, String> {
        let deadline = Instant::now() + JAIL_WAIT;
        loop {
            if let Ok(out) = self.client_status(jail).await
                && out.success()
                && (out.stdout.contains("Status for the jail")
                    || out.stdout.contains("Banned IP list"))
            {
                return Ok(out);
            }
            if Instant::now() >= deadline {
                return Err(format!("{CLIENT} status {} 仍不可用", jail.name()));
            }
            tokio::time::sleep(JAIL_POLL).await;
        }
    }

    // ---------------- 封禁 / 解封 ----------------

    /// 返回将要执行的命令（预演用）。校验 IP，不碰系统。
    pub fn ban_command(jail: Jail, ip: &str, ban: bool) -> Result<Vec<String>, String> {
        let ip = validate_ip(ip)?;
        Ok(vec![
            CLIENT.to_string(),
            "set".to_string(),
            jail.name().to_string(),
            if ban { "banip" } else { "unbanip" }.to_string(),
            ip,
        ])
    }

    pub async fn set_ip(&self, jail: Jail, ip: &str, ban: bool) -> Result<(), String> {
        let argv = Self::ban_command(jail, ip, ban)?;
        if !self.client_installed().await {
            return Err(INSTALL_HINT.into());
        }
        let out = self
            .cmd(&argv[0], &argv[1..], WRITE_TIMEOUT_SECS)
            .await
            .map_err(|e| format!("调用 {CLIENT} 失败：{e}"))?;
        if out.success() {
            Ok(())
        } else {
            Err(format!(
                "{CLIENT} set {} {} 失败：{}",
                jail.name(),
                if ban { "banip" } else { "unbanip" },
                first_line(&out.stderr, &out.stdout)
            ))
        }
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

    /// `fail2ban-client` 是否存在。`--version` 为主，`-h` 兜老年份。
    async fn client_installed(&self) -> bool {
        for args in [vec!["--version".to_string()], vec!["-h".to_string()]] {
            if let Ok(out) = self.cmd(CLIENT, &args, READ_TIMEOUT_SECS).await
                && out.success()
            {
                return true;
            }
        }
        false
    }

    /// daemon 是否在跑。`ping` 的成功回答固定是 `Server replied: pong`。
    async fn client_running(&self) -> bool {
        match self
            .cmd(CLIENT, &["ping".to_string()], READ_TIMEOUT_SECS)
            .await
        {
            Ok(out) => out.success() && out.stdout.to_ascii_lowercase().contains("pong"),
            Err(_) => false,
        }
    }

    async fn client_status(&self, jail: Jail) -> Result<CmdOutput, String> {
        self.cmd(
            CLIENT,
            &["status".to_string(), jail.name().to_string()],
            READ_TIMEOUT_SECS,
        )
        .await
    }

    /// 只读：`fail2ban-client get <jail> <key>`。
    /// 旧版 fail2ban（0.10.x）没有 `get <jail> journalmatch`，任何失败都退化为
    /// `value = None` / `readable = false`，不报错、不 panic——状态接口的契约
    /// 是「降级不报错」。
    async fn client_get(&self, jail: Jail, key: &str) -> GetOutcome {
        let out = match self
            .cmd(
                CLIENT,
                &["get".to_string(), jail.name().to_string(), key.to_string()],
                READ_TIMEOUT_SECS,
            )
            .await
        {
            Ok(out) => out,
            Err(_) => return GetOutcome::default(),
        };
        if !out.success() {
            return GetOutcome::default();
        }
        let value = parse_get_value(&out.stdout, key);
        // 哨兵是有效回答（「没有配置」）；空输出或无法识别的输出不是。
        let readable = value.is_some() || is_get_sentinel(&out.stdout);
        GetOutcome { value, readable }
    }

    async fn client_test(&self) -> Result<(), String> {
        match self
            .cmd(CLIENT, &["-t".to_string()], WRITE_TIMEOUT_SECS)
            .await
        {
            Ok(out) if out.success() => Ok(()),
            Ok(out) => {
                let text = format!("{}{}", out.stdout, out.stderr).to_ascii_lowercase();
                // 旧版 fail2ban（< 0.10.2）没有 -t。它不是配置错误。
                if text.contains("unknown option")
                    || text.contains("unrecognized option")
                    || text.contains("invalid option")
                    || text.contains("unknown command")
                {
                    Ok(())
                } else {
                    Err(format!(
                        "{CLIENT} -t：{}",
                        first_line(&out.stderr, &out.stdout)
                    ))
                }
            }
            // 命令不可用（冒烟假二进制的常见形态）→ 跳过，让 reload 兜底。
            Err(_) => Ok(()),
        }
    }

    async fn reload(&self) -> Result<(), String> {
        let out = self
            .cmd(CLIENT, &["reload".to_string()], WRITE_TIMEOUT_SECS)
            .await?;
        if out.success() {
            Ok(())
        } else {
            Err(format!(
                "{CLIENT} reload：{}",
                first_line(&out.stderr, &out.stdout)
            ))
        }
    }

    /// 回滚后的 reload：失败只进报告，不再叠加错误。
    async fn reload_best_effort(&self) -> String {
        match self.reload().await {
            Ok(()) => "已 reload 恢复旧配置".to_string(),
            Err(e) => format!("恢复旧配置后 reload 仍失败：{e}"),
        }
    }

    /// 当前 SSH 端口。复用 `sshconf::status()`（`sshd -T` 优先，失败回退配置）；
    /// 读不到就按 22——fail2ban 的 jail 起不来比端口写错更容易被发现。
    async fn ssh_port(&self) -> u16 {
        let ssh = SshConfigRoot::new(self.root.clone(), self.runner.clone());
        ssh.status().await.map(|s| s.port).unwrap_or(22)
    }

    // ---------------- 文件 ----------------

    /// 确保 WAF jail 的 `logpath` 存在：fail2ban 在 `-t` 时对每个 jail 的
    /// `logpath` 做存在性检查，文件不存在就报 "Have not found any log file"
    /// （fail2ban #1789 / #3567），全新安装上 WAF 封禁会永远启用不了。
    ///
    /// 返回 `(路径, 是否本次新建)`。任何异常都直接返回 `Err`：此时尚未写
    /// jail/filter，调用方按失败处理，不做「尽力而为」。已存在的普通文件不截断、
    /// 不写内容；软链、目录、FIFO、设备一律拒绝，不跟随软链。
    fn ensure_waf_log(&self, req: &F2bApply) -> Result<(PathBuf, bool), String> {
        let path = self.waf_logpath(req.data_dir.as_deref());
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if meta.file_type().is_file() {
                    Ok((path, false))
                } else {
                    Err(not_regular_file(&path))
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let parent = path
                    .parent()
                    .ok_or_else(|| format!("{} 没有父目录", path.display()))?;
                let parent_existed = parent.is_dir();
                fs::create_dir_all(parent)
                    .map_err(|e| format!("建目录 {} 失败：{e}", parent.display()))?;
                if !parent_existed {
                    set_mode(parent, 0o750)?;
                }
                let mut opts = fs::OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o640);
                }
                match opts.open(&path) {
                    Ok(_) => {
                        set_mode(&path, 0o640)?;
                        Ok((path, true))
                    }
                    // 并发下别的进程刚建好：只接受普通文件。
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        Self::existing_waf_log(path)
                    }
                    Err(e) => Err(format!("创建 {} 失败：{e}", path.display())),
                }
            }
            Err(e) => Err(format!(
                "无法检查 {}（拒绝在未知路径上创建 WAF 日志）：{e}",
                path.display()
            )),
        }
    }

    /// `create_new` 撞上 `AlreadyExists` 后的复查：普通文件放行，其余拒绝。
    fn existing_waf_log(path: PathBuf) -> Result<(PathBuf, bool), String> {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => Ok((path, false)),
            Ok(_) => Err(not_regular_file(&path)),
            Err(e) => Err(format!("无法检查 {}：{e}", path.display())),
        }
    }

    fn backup_all(&self, plan: &ApplyPlan) -> Result<Vec<Backup>, String> {
        let mut out = Vec::new();
        for file in &plan.files {
            out.push(self.backup_one(Path::new(&file.path), 0o644)?);
        }
        Ok(out)
    }

    /// 备份单个文件。`mode` 是“恢复时”的权限：trusted-ips 用 0600，
    /// jail/filter 用 0644。备份文件本身也用同一权限，避免把 0600 的内容
    /// 备份成全局可读。
    fn backup_one(&self, path: &Path, mode: u32) -> Result<Backup, String> {
        let bytes = match fs::read(path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("备份前读不到 {}：{e}", path.display())),
        };
        let backup_path = match &bytes {
            Some(_) => {
                let dir = path.parent().unwrap_or(Path::new("."));
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("zaobot-file");
                let secs = unix_secs();
                let mut bak = dir.join(format!("{name}.bak-zaobot-{secs}"));
                let mut n = 1u32;
                while bak.exists() {
                    bak = dir.join(format!("{name}.bak-zaobot-{secs}-{n}"));
                    n += 1;
                }
                fs::create_dir_all(dir)
                    .map_err(|e| format!("建目录 {} 失败：{e}", dir.display()))?;
                fs::write(&bak, bytes.as_ref().expect("Some 分支必有内容"))
                    .map_err(|e| format!("写备份 {} 失败：{e}", bak.display()))?;
                set_mode(&bak, mode)?;
                Some(bak)
            }
            None => None,
        };
        Ok(Backup {
            path: path.to_path_buf(),
            bytes,
            backup_path,
            mode,
        })
    }

    fn write_plan(&self, file: &FilePlan) -> Result<(), String> {
        match &file.content {
            Some(content) => atomic_write(Path::new(&file.path), content.as_bytes(), 0o644)
                .map_err(|e| format!("写入 {} 失败：{e}", file.path)),
            None => match fs::remove_file(&file.path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("删除 {} 失败：{e}", file.path)),
            },
        }
    }

    /// 有备份就原样写回（连同权限），没有备份就删掉新建文件。
    fn restore_all(&self, backups: &[Backup]) -> String {
        let mut notes = Vec::new();
        for b in backups {
            let note = match &b.bytes {
                Some(bytes) => match atomic_write(&b.path, bytes, b.mode) {
                    Ok(()) => match &b.backup_path {
                        Some(p) => format!("已恢复 {}（备份 {}）", b.path.display(), p.display()),
                        None => format!("已恢复 {}", b.path.display()),
                    },
                    Err(e) => format!("恢复 {} 失败：{e}", b.path.display()),
                },
                None => match fs::remove_file(&b.path) {
                    Ok(()) => format!("已删除新建的 {}", b.path.display()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        format!("{} 本就不存在", b.path.display())
                    }
                    Err(e) => format!("删除新建的 {} 失败：{e}", b.path.display()),
                },
            };
            notes.push(note);
        }
        if notes.is_empty() {
            "没有需要恢复的文件".to_string()
        } else {
            format!("已回滚：{}", notes.join("；"))
        }
    }
}

struct Backup {
    path: PathBuf,
    /// `None` = 文件原本不存在。
    bytes: Option<Vec<u8>>,
    backup_path: Option<PathBuf>,
    /// 恢复时使用的权限（trusted-ips 0600，其余 0644）。
    mode: u32,
}

// ---------------- 生成 ----------------

/// sshd jail。**一律走 journal 后端**：Debian 12+/Ubuntu 22.04+/RHEL 9 的 sshd
/// 都由 systemd 管理，journal 是唯一稳定存在的日志源；`backend = auto` 配
/// 没有 `logpath` 的 jail 在 fail2ban 里不会得到任何日志源，`/var/log/auth.log`
/// 是否存在都不该改变这个选择。
///
/// `journalmatch` 显式写全两种单元名与两种进程名：不依赖宿主打包 filter 的
/// 默认值，也避开 `sshd.service` alias 在 journal 里 0 条的问题。
///
/// `action = %(action_)s` 去掉从宿主 `[DEFAULT]` 继承的 `action_mwl` 对
/// `logpath` 的插值依赖（没有 `logpath` 的 journal jail 否则过不了 `-t`）；
/// `banaction` 仍由宿主决定，这里不写。
pub fn sshd_jail_text(
    port: u16,
    maxretry: u32,
    findtime: &str,
    bantime: &str,
    ignoreip: &str,
) -> String {
    format!(
        "# 由 ZaoBot 生成，手工修改会在下一次应用时被覆盖\n\
         # 只管理这一个 jail；其他 jail 与 fail2ban.conf 不属于面板\n\
         [zaobot-sshd]\n\
         enabled = true\n\
         filter = sshd\n\
         port = {port}\n\
         backend = systemd\n\
         journalmatch = {SSHD_JOURNALMATCH}\n\
         action = %(action_)s\n\
         maxretry = {maxretry}\n\
         findtime = {findtime}\n\
         bantime = {bantime}\n\
         ignoreip = {ignoreip}\n"
    )
}

/// WAF jail 仍是文件后端（`logpath` + `backend = auto`）。
/// 同样写 `action = %(action_)s`：宿主 `[DEFAULT] action` 若是 `action_mwl`，
/// 它会引用 `logpath`，在 `block.log` 尚未生成时会拖垮 `-t`。
pub fn waf_jail_text(
    logpath: &str,
    maxretry: u32,
    findtime: &str,
    bantime: &str,
    ignoreip: &str,
) -> String {
    format!(
        "# 由 ZaoBot 生成，手工修改会在下一次应用时被覆盖\n\
         # 只管理这一个 jail；其他 jail 与 fail2ban.conf 不属于面板\n\
         [zaobot-waf]\n\
         enabled = true\n\
         filter = zaobot-waf\n\
         logpath = {logpath}\n\
         backend = auto\n\
         action = %(action_)s\n\
         maxretry = {maxretry}\n\
         findtime = {findtime}\n\
         bantime = {bantime}\n\
         ignoreip = {ignoreip}\n"
    )
}

pub fn waf_filter_text() -> &'static str {
    WAF_FILTER_TEXT
}

fn check_data_dir(raw: &str) -> Result<(), String> {
    let dir = raw.trim();
    if dir.is_empty() {
        return Err("data_dir 不能为空".into());
    }
    if !dir.starts_with('/') {
        return Err(format!("data_dir 必须是绝对路径，收到 `{dir}`"));
    }
    if dir
        .chars()
        .any(|c| matches!(c, '\r' | '\n' | ';' | '"' | '\0') || c.is_control())
    {
        return Err(format!("data_dir 包含不允许的字符：`{dir}`"));
    }
    Ok(())
}

// ---------------- 解析 ----------------

fn parse_key_values(text: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with('#')
            || line.starts_with(';')
            || line.starts_with('[')
        {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let key = key.trim().to_ascii_lowercase();
            let value = value.trim().trim_matches('"').to_string();
            if !key.is_empty() {
                out.insert(key, value);
            }
        }
    }
    out
}

/// 只从 `[DEFAULT]` 段里取 `ignoreip`；同一段内重复键按 configparser 语义
/// 取最后一个。段外、注释与其他键一概不碰。
fn parse_default_ignoreip(text: &str) -> Option<String> {
    let mut in_default = false;
    let mut value = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            in_default = line
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .eq_ignore_ascii_case("DEFAULT");
            continue;
        }
        if !in_default {
            continue;
        }
        if let Some((key, rest)) = line.split_once('=')
            && key.trim().eq_ignore_ascii_case("ignoreip")
        {
            value = Some(rest.trim().trim_matches('"').trim().to_string());
        }
    }
    value.filter(|v| !v.is_empty())
}

/// 面板网段在前，宿主条目按原顺序追加，最后是面板自有放行列表；
/// 已出现过的 token 不再重复。
fn merge_ignoreip(host: Option<&str>, trusted: &[String]) -> String {
    let mut out: Vec<String> = ZAOBOT_IGNOREIP
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut push = |token: &str| {
        if !out.iter().any(|existing| existing == token) {
            out.push(token.to_string());
        }
    };
    if let Some(host) = host {
        for token in host.split_whitespace() {
            push(token);
        }
    }
    for token in trusted {
        push(token);
    }
    out.join(" ")
}

/// 面板自有放行列表的读取结果。坏行不报错，只累计到有界 note 里。
#[derive(Debug, Clone, Default)]
struct TrustedIpsRead {
    entries: Vec<String>,
    /// 被跳过的行数（含重复、超上限、格式错误）。
    invalid: usize,
    /// 最多 `TRUSTED_NOTE_EXAMPLES` 条、每条截断到 `TRUSTED_NOTE_CHARS`。
    examples: Vec<String>,
}

impl TrustedIpsRead {
    fn record_invalid(&mut self, detail: String) {
        self.invalid += 1;
        if self.examples.len() < TRUSTED_NOTE_EXAMPLES {
            self.examples
                .push(truncate_note(&detail, TRUSTED_NOTE_CHARS));
        }
    }

    /// 有界警告：总条数照实说，示例最多 3 条。
    fn note(&self) -> Option<String> {
        if self.invalid == 0 {
            return None;
        }
        let more = if self.invalid > self.examples.len() {
            format!("（仅列前 {} 条）", self.examples.len())
        } else {
            String::new()
        };
        Some(format!(
            "trusted-ips 有 {} 行无效已忽略{more}：{}",
            self.invalid,
            self.examples.join("；")
        ))
    }
}

fn read_trusted_ips_file(path: &Path) -> TrustedIpsRead {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return TrustedIpsRead::default(),
        Err(e) => {
            let mut read = TrustedIpsRead::default();
            read.record_invalid(format!("无法读取 {}：{e}", path.display()));
            return read;
        }
    };

    let mut read = TrustedIpsRead::default();
    let mut seen = std::collections::BTreeSet::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match parse_trusted_entry(line) {
            Ok(entry) => {
                if read.entries.len() >= TRUSTED_MAX {
                    read.record_invalid(format!("第 {} 行超过 {TRUSTED_MAX} 条上限", index + 1));
                } else if !seen.insert(entry.clone()) {
                    read.record_invalid(format!("第 {} 行重复：{entry}", index + 1));
                } else {
                    read.entries.push(entry);
                }
            }
            Err(_) => read.record_invalid(format!("第 {} 行：{line}", index + 1)),
        }
    }
    read
}

/// 解析动作参数：换行或逗号分隔。空行与 `#` 注释忽略；格式错误、控制字符、
/// 重复项与超过 50 条都直接报错（写动作不接受坏输入）。
fn parse_trusted_ips(raw: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (index, token) in raw.split([',', '\n']).enumerate() {
        let line = token.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(format!(
                "第 {} 条 `{}` 包含空白或控制字符",
                index + 1,
                truncate_note(line, TRUSTED_NOTE_CHARS)
            ));
        }
        let entry = parse_trusted_entry(line).map_err(|e| format!("第 {} 条：{e}", index + 1))?;
        if !seen.insert(entry.clone()) {
            return Err(format!("重复的放行项 `{entry}`"));
        }
        if out.len() >= TRUSTED_MAX {
            return Err(format!("放行列表最多 {TRUSTED_MAX} 条，收到更多"));
        }
        out.push(entry);
    }
    Ok(out)
}

/// 校验单个 IP 或 CIDR，返回规范化文本（IPv6 压缩、前缀去前导零）。
fn parse_trusted_entry(raw: &str) -> Result<String, String> {
    let entry = raw.trim();
    if entry.is_empty() {
        return Err("空条目".into());
    }
    if entry.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(format!(
            "`{}` 包含空白或控制字符",
            truncate_note(entry, TRUSTED_NOTE_CHARS)
        ));
    }

    let mut parts = entry.split('/');
    let addr_raw = parts.next().unwrap_or("");
    let prefix = parts.next();
    if parts.next().is_some() {
        return Err(format!("`{entry}` 不是有效的 IP 或 CIDR（出现多个 /）"));
    }
    let addr: IpAddr = addr_raw
        .parse()
        .map_err(|_| format!("`{entry}` 不是有效的 IPv4/IPv6 地址或 CIDR"))?;
    let max = match addr {
        IpAddr::V4(_) => 32,
        IpAddr::V6(_) => 128,
    };
    let Some(prefix) = prefix else {
        return Ok(addr.to_string());
    };
    if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("`{entry}` 的前缀长度必须是 0-{max} 的整数"));
    }
    let prefix: u32 = prefix
        .parse()
        .map_err(|_| format!("`{entry}` 的前缀长度必须是 0-{max} 的整数"))?;
    if prefix > max {
        return Err(format!("`{entry}` 的前缀长度必须在 0-{max}"));
    }
    Ok(format!("{addr}/{prefix}"))
}

/// 写入文件的规范内容：一行一条，末尾换行；空列表写成空文件（仍保持 0600）。
fn trusted_ips_content(entries: &[String]) -> String {
    if entries.is_empty() {
        String::new()
    } else {
        format!("{}\n", entries.join("\n"))
    }
}

fn truncate_note(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        let mut out: String = text.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

/// `Banned IP list:` 后面的 IP，按空白切。IPv4/IPv6 都只是字符串——
/// 展示接口不需要再解析一次，写动作（ban/unban）才强校验。
fn parse_banned(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((_, rest)) = line.split_once("Banned IP list:") else {
            continue;
        };
        for ip in rest.split_whitespace() {
            if !out.iter().any(|x| x == ip) {
                out.push(ip.to_string());
            }
        }
    }
    out
}

/// `fail2ban-client status <jail>` 里的 `Total failed` / `Currently banned`。
/// 缺行或格式异常一律 0：展示接口不为一行坏输出报错。
fn parse_status_counts(text: &str) -> (u64, u64) {
    (
        status_count(text, "Total failed:"),
        status_count(text, "Currently banned:"),
    )
}

fn status_count(text: &str, label: &str) -> u64 {
    text.lines()
        .find_map(|line| {
            let (_, rest) = line.split_once(label)?;
            rest.split_whitespace().next()?.parse().ok()
        })
        .unwrap_or(0)
}

/// `fail2ban-client get` 的返回值：真客户端的 `get` 带装饰（表头
/// `Current match filter:` / `Current monitored log file(s):`，列表前缀
/// `|- ` / `` `- ``），这里剥掉装饰，只留有效值。
///
/// `journalmatch` 每行是一个析取项（disjunction），用 `" + "` 连接；
/// 其余 key（目前只有 `logpath`）每行是一个路径，用 `", "` 连接。
/// 空输出、只剩装饰的行与 fail2ban 的「未配置」提示都视为拿不到（`None`）。
fn parse_get_value(stdout: &str, key: &str) -> Option<String> {
    if stdout.trim().is_empty() || is_get_sentinel(stdout) {
        return None;
    }
    let values: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            if line.eq_ignore_ascii_case("Current match filter:")
                || line.eq_ignore_ascii_case("Current monitored log file(s):")
            {
                return None;
            }
            let item = line
                .strip_prefix("|-")
                .or_else(|| line.strip_prefix("`-"))
                .map(str::trim);
            match item {
                Some("") => None,
                Some(path) => Some(path),
                None => Some(line),
            }
        })
        .collect();
    if values.is_empty() {
        return None;
    }
    let separator = if key.eq_ignore_ascii_case("journalmatch") {
        " + "
    } else {
        ", "
    };
    Some(values.join(separator))
}

/// fail2ban 对「没有配置」的固定回答。它们是有效回答，不是坏输出。
fn is_get_sentinel(text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && (text.eq_ignore_ascii_case("No journal match filter set")
            || text.eq_ignore_ascii_case("No file is currently monitored")
            || text.eq_ignore_ascii_case("No file logging enabled"))
}

/// 运行时健康判定。返回 `None` = 无法判定（未启用或读不到运行时状态）。
///
/// 实际缺陷是「jail 没有任何日志来源」：非 systemd（auto）后端既没有
/// `logpath` 也没有 `journalmatch` 时 fail2ban 不会挂任何日志源，必须判不健康。
///
/// 规范里的第二条不健康判定（`total_failed == 0` 且 jail 已启动超过 10 分钟）
/// 需要 jail 启动时长，而 `fail2ban-client` 不暴露它（`get` 没有 uptime 选项，
/// `status <jail>` 也不含启动时间）。按「拿不到就不要判」跳过；`total_failed`
/// 仍作为参数保留，等宿主提供启动时间后再用。
fn evaluate_health(
    enabled: bool,
    backend: Option<&str>,
    effective_journalmatch: Option<&str>,
    effective_logpath: Option<&str>,
    runtime_readable: bool,
    _total_failed: u64,
) -> (Option<bool>, String) {
    if !enabled {
        return (None, String::new());
    }
    // 两条 `get` 都没问出来：没有任何证据说 jail 缺日志源，只能判未知。
    // 必须在 backend 分支之前，绝不能在缺数据时给出 `Some(false)`。
    if !runtime_readable {
        return (
            None,
            "无法读取 fail2ban 运行时状态，无法确认防爆破是否生效".to_string(),
        );
    }
    if backend.is_some_and(|b| b.eq_ignore_ascii_case("systemd")) {
        let Some(journalmatch) = effective_journalmatch.filter(|v| !v.trim().is_empty()) else {
            return (
                None,
                "无法读取 jail 的 journalmatch，无法确认防爆破是否生效".to_string(),
            );
        };
        if !journalmatch.contains("sshd-session") {
            return (
                Some(false),
                "jail 读不到 OpenSSH 9.8+ 的认证日志（journalmatch 缺 sshd-session），防爆破实际未生效"
                    .to_string(),
            );
        }
        return (Some(true), String::new());
    }
    match effective_logpath.filter(|v| !v.trim().is_empty()) {
        Some(_) => (Some(true), String::new()),
        None => {
            if effective_journalmatch.is_some_and(|v| !v.trim().is_empty()) {
                (
                    None,
                    "无法读取 jail 的 logpath，无法确认自动封禁是否生效".to_string(),
                )
            } else if backend.is_none() {
                // 本地 jail 文件没写 backend（或没解析出来）：既不能按 systemd
                // 判 journal，也不能确认 auto 下「没有日志来源」就是真实缺陷。
                (
                    None,
                    "无法读取 jail 的后端配置，无法确认防爆破是否生效".to_string(),
                )
            } else {
                (
                    Some(false),
                    "jail 没有配置任何日志来源，防爆破不会生效".to_string(),
                )
            }
        }
    }
}

fn validate_ip(raw: &str) -> Result<String, String> {
    let ip = raw.trim();
    if ip.is_empty() {
        return Err("ip 不能为空".into());
    }
    ip.parse::<IpAddr>()
        .map(|_| ip.to_string())
        .map_err(|_| format!("ip 需要 IPv4 或 IPv6 地址，收到 `{raw}`"))
}

// ---------------- 工具 ----------------

fn first_line(primary: &str, fallback: &str) -> String {
    let line = primary.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        fallback.lines().next().unwrap_or("").trim().to_string()
    } else {
        line.to_string()
    }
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

fn not_regular_file(path: &Path) -> String {
    format!(
        "{} 不是普通文件，拒绝写入（WAF jail 的 logpath 必须是普通文件）",
        path.display()
    )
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

    /// 测试根放在测试二进制的 `target/` 旁边，不放系统 `/tmp`：
    /// 同一进程的其他测试（engine 的 `dir_stat /tmp`）会把 `/tmp` 的大小
    /// 当作可比较的状态，任何并发写入都会让它抖。
    fn test_base() -> PathBuf {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir)
    }

    fn temp_root(tag: &str) -> PathBuf {
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = test_base().join(format!("zaobot-f2b-{}-{n}-{tag}", std::process::id()));
        fs::create_dir_all(root.join("etc/fail2ban/jail.d")).unwrap();
        fs::create_dir_all(root.join("etc/fail2ban/filter.d")).unwrap();
        fs::create_dir_all(root.join("var/lib/zaobot")).unwrap();
        root
    }

    fn cfg(root: &Path, runner: &Arc<MockRunner>) -> F2bRoot {
        let runner: Arc<dyn CommandRunner> = runner.clone();
        F2bRoot::new(root, root.join("var/lib/zaobot"), runner)
    }

    fn write(path: &Path, text: &str) {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(path, text).unwrap();
    }

    fn status_out(jail: &str, banned: &str) -> CmdOutput {
        CmdOutput::ok(format!(
            "Status for the jail: {jail}\n\
             |- Filter\n\
             |  |- Currently failed:\t0\n\
             |  |- Total failed:\t3\n\
             |  `- File list:\t/var/log/auth.log\n\
             `- Actions\n\
                |- Currently banned:\t0\n\
                |- Total banned:\t0\n\
                `- Banned IP list:\t{banned}\n"
        ))
    }

    /// 一份「已安装、`-t` 通过、reload 成功、指定 jail 已起来」的桩。
    fn ready(jail: Jail) -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", jail.name()],
                    status_out(jail.name(), ""),
                ),
        )
    }

    const S04A_SAMPLE: &str = "2026-11-20T12:34:56+08:00\t203.0.113.9\texample.com\t\"GET /admin HTTP/1.1\"\t403\tsignature\t\"sqlmap/1.7.2\"";

    /// 走真实 preview 路径生成某个 jail 的文本（会读宿主 jail.conf/jail.local）。
    async fn generated_jail_text(root: &Path, jail: Jail) -> String {
        let plan = cfg(root, &Arc::new(MockRunner::new()))
            .preview(&F2bApply {
                jail,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        plan.files[0].content.clone().unwrap()
    }

    fn iso_prefix(s: &str) -> bool {
        let b = s.as_bytes();
        b.len() >= 19
            && b[4] == b'-'
            && b[7] == b'-'
            && b[10] == b'T'
            && b[13] == b':'
            && b[16] == b':'
            && b[..4].iter().all(u8::is_ascii_digit)
            && b[5..7].iter().all(u8::is_ascii_digit)
            && b[8..10].iter().all(u8::is_ascii_digit)
            && b[11..13].iter().all(u8::is_ascii_digit)
            && b[14..16].iter().all(u8::is_ascii_digit)
            && b[17..19].iter().all(u8::is_ascii_digit)
    }

    /// 用生成出来的 filter 逐条对应 S-04a 的格式：时间在行首、IP 是第二个
    /// tab 字段。fail2ban 的正则引擎不在这里，但字段位置是这套格式的全部约定。
    fn sample_matches(filter: &str, line: &str) -> bool {
        let fields: Vec<&str> = line.split('\t').collect();
        filter.contains("datepattern = ^%%Y-%%m-%%dT%%H:%%M:%%S")
            && filter.contains("failregex = ^\\S+\\t<HOST>\\t")
            && fields.len() >= 3
            && iso_prefix(fields[0])
            && fields[1].parse::<IpAddr>().is_ok()
    }

    // ---------- 状态 ----------

    #[tokio::test]
    async fn not_installed_reports_false_and_the_install_command() {
        let root = temp_root("not-installed");
        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status(None)
            .await
            .unwrap();
        assert!(!status.installed);
        assert!(!status.running);
        assert!(
            status.message.contains("apt install fail2ban"),
            "{}",
            status.message
        );
        assert!(status.jails.sshd.is_none());
        assert!(status.jails.waf.is_none());
        assert!(status.banned.sshd.is_empty());
    }

    #[tokio::test]
    async fn installed_but_not_running_is_distinguishable() {
        let root = temp_root("not-running");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args(
                    "fail2ban-client",
                    &["ping"],
                    CmdOutput::fail(255, "Failed to access socket path\n"),
                ),
        );
        let status = cfg(&root, &runner).status(None).await.unwrap();
        assert!(status.installed);
        assert!(!status.running);
        assert!(status.message.contains("未运行"), "{}", status.message);
    }

    #[tokio::test]
    async fn two_jails_are_reported_independently() {
        let root = temp_root("two-jails");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(2222, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-waf.local"),
            &waf_jail_text(
                "/var/lib/zaobot/waf/block.log",
                20,
                "5m",
                "60m",
                ZAOBOT_IGNOREIP,
            ),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", "198.51.100.7 2001:db8::1"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-waf"],
                    status_out("zaobot-waf", "203.0.113.9"),
                ),
        );
        let status = cfg(&root, &runner).status(None).await.unwrap();
        assert!(status.installed && status.running);

        let sshd = status.jails.sshd.expect("sshd jail");
        assert!(sshd.enabled);
        assert_eq!(sshd.filter.as_deref(), Some("sshd"));
        assert_eq!(sshd.port.as_deref(), Some("2222"));
        assert_eq!(sshd.backend.as_deref(), Some("systemd"));
        assert_eq!(sshd.maxretry, Some(5));
        assert_eq!(sshd.findtime.as_deref(), Some("10m"));
        assert_eq!(sshd.bantime.as_deref(), Some("120m"));

        let waf = status.jails.waf.expect("waf jail");
        assert_eq!(waf.filter.as_deref(), Some("zaobot-waf"));
        assert_eq!(
            waf.logpath.as_deref(),
            Some("/var/lib/zaobot/waf/block.log")
        );

        assert_eq!(status.banned.sshd, vec!["198.51.100.7", "2001:db8::1"]);
        assert_eq!(status.banned.waf, vec!["203.0.113.9"]);
    }

    #[tokio::test]
    async fn status_with_a_jail_filter_does_not_query_the_other() {
        let root = temp_root("jail-filter");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", "1.2.3.4"),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        assert_eq!(status.banned.sshd, vec!["1.2.3.4"]);
        assert!(status.banned.waf.is_empty());
        assert!(
            !runner
                .calls()
                .iter()
                .any(|c| c == "fail2ban-client status zaobot-waf"),
            "{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn empty_banned_list_parses_to_empty_vec() {
        assert!(parse_banned("`- Banned IP list:\t\n").is_empty());
        assert_eq!(
            parse_banned("`- Banned IP list:\t 1.2.3.4   ::1\n"),
            vec!["1.2.3.4", "::1"]
        );
    }

    #[test]
    fn status_counts_use_zero_for_missing_or_malformed_values() {
        assert_eq!(parse_status_counts(""), (0, 0));
        assert_eq!(
            parse_status_counts(
                "|- Currently failed:\t4\n|- Total failed:\tmany\n|- Currently banned:\t-2\n"
            ),
            (0, 0),
            "坏输出不能 panic，也不该把别的计数当成这两个"
        );
        assert_eq!(
            parse_status_counts("|- Total failed:\t12\n|- Currently banned:\t7\n"),
            (12, 7)
        );
    }

    #[tokio::test]
    async fn status_reports_local_and_effective_jail_fields() {
        let root = temp_root("live-fields");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(2222, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", "198.51.100.7"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "journalmatch"],
                    CmdOutput::ok("_SYSTEMD_UNIT=ssh.service + _COMM=sshd-session\n"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "logpath"],
                    CmdOutput::ok("/var/log/auth.log\n"),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert_eq!(sshd.journalmatch.as_deref(), Some(SSHD_JOURNALMATCH));
        assert_eq!(sshd.ignoreip.as_deref(), Some(ZAOBOT_IGNOREIP));
        assert_eq!(
            sshd.effective_journalmatch.as_deref(),
            Some("_SYSTEMD_UNIT=ssh.service + _COMM=sshd-session")
        );
        assert_eq!(sshd.effective_logpath.as_deref(), Some("/var/log/auth.log"));
        assert_eq!(sshd.total_failed, 3);
        assert_eq!(sshd.currently_banned, 0);
        assert_eq!(sshd.healthy, Some(true));
        assert!(sshd.health_detail.is_empty(), "{}", sshd.health_detail);
    }

    #[tokio::test]
    async fn health_is_false_when_the_effective_journalmatch_lacks_sshd_session() {
        let root = temp_root("health-old-match");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "journalmatch"],
                    CmdOutput::ok("_SYSTEMD_UNIT=sshd.service + _COMM=sshd\n"),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert_eq!(sshd.healthy, Some(false));
        assert!(
            sshd.health_detail.contains("sshd-session"),
            "{}",
            sshd.health_detail
        );
    }

    #[tokio::test]
    async fn health_is_true_when_the_effective_journalmatch_includes_sshd_session() {
        let root = temp_root("health-new-match");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "journalmatch"],
                    CmdOutput::ok(format!("{SSHD_JOURNALMATCH}\n")),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert_eq!(sshd.healthy, Some(true));
        assert!(sshd.health_detail.is_empty(), "{}", sshd.health_detail);
    }

    /// Fact 1 的失效形态：auto 后端既没有 logpath 也没有 journalmatch，
    /// fail2ban 不会挂任何日志源，必须判不健康。
    #[tokio::test]
    async fn health_is_false_when_auto_backend_has_no_log_source() {
        let root = temp_root("health-no-source");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 22\nbackend = auto\n\
             maxretry = 5\nfindtime = 10m\nbantime = 120m\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                // 两条 `get` 都给出「未配置」哨兵：这是可读的答案，
                // 不是「问不出来」。
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "journalmatch"],
                    CmdOutput::ok("No journal match filter set\n"),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "logpath"],
                    CmdOutput::ok("No file is currently monitored\n"),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert!(sshd.effective_logpath.is_none());
        assert!(sshd.effective_journalmatch.is_none());
        assert_eq!(sshd.healthy, Some(false));
        assert!(
            sshd.health_detail.contains("没有配置任何日志来源"),
            "{}",
            sshd.health_detail
        );
    }

    #[tokio::test]
    async fn status_degrades_to_unknown_when_get_is_unavailable() {
        let root = temp_root("get-unavailable");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get"],
                    CmdOutput::fail(1, "Error: unknown option get\n"),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert!(sshd.effective_journalmatch.is_none());
        assert!(sshd.effective_logpath.is_none());
        assert_eq!(sshd.healthy, None);
        assert!(!sshd.health_detail.is_empty(), "无法读取时要说明原因");
        assert!(
            sshd.health_detail.contains("无法读取"),
            "{}",
            sshd.health_detail
        );
    }

    #[tokio::test]
    async fn status_is_read_only() {
        let root = temp_root("status-read-only");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                ),
        );
        cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let calls = runner.calls();
        assert!(!calls.is_empty());
        assert!(
            !calls.iter().any(|c| {
                c == "fail2ban-client reload"
                    || c == "fail2ban-client -t"
                    || c.starts_with("fail2ban-client set ")
            }),
            "只读状态查询触发了写命令：{calls:?}"
        );
    }

    // ---------- 生成 ----------

    /// 生成结果与 `/var/log/auth.log` 是否存在完全无关：一律走 journal。
    #[tokio::test]
    async fn sshd_jail_text_is_identical_with_or_without_auth_log() {
        let with_auth_log = temp_root("text-with-auth-log");
        write(&with_auth_log.join("var/log/auth.log"), "");
        write(&with_auth_log.join("etc/ssh/sshd_config"), "Port 2222\n");

        let without_auth_log = temp_root("text-without-auth-log");
        write(&without_auth_log.join("etc/ssh/sshd_config"), "Port 2222\n");

        let req = || F2bApply {
            jail: Jail::Sshd,
            enabled: true,
            maxretry: None,
            findtime_min: None,
            bantime_min: None,
            data_dir: None,
        };
        let with = cfg(&with_auth_log, &Arc::new(MockRunner::new()))
            .preview(&req())
            .await
            .unwrap();
        let without = cfg(&without_auth_log, &Arc::new(MockRunner::new()))
            .preview(&req())
            .await
            .unwrap();
        assert_eq!(
            with.files[0].content, without.files[0].content,
            "auth.log 的存在与否不得影响生成结果"
        );
        let text = with.files[0].content.clone().unwrap();
        assert!(text.contains("backend = systemd"), "{text}");
        assert!(text.contains("port = 2222"), "端口来自 sshconf：{text}");
    }

    #[tokio::test]
    async fn sshd_backend_is_systemd_without_auth_log() {
        let root = temp_root("backend-systemd");
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        let plan = cfg(&root, &Arc::new(MockRunner::new()))
            .preview(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        let text = plan.files[0].content.clone().unwrap();
        assert!(text.contains("backend = systemd"), "{text}");
    }

    #[test]
    fn sshd_jail_text_covers_both_units_and_openssh_10_process_names() {
        let text = sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP);
        assert!(text.contains("backend = systemd"), "{text}");
        assert!(
            text.contains(
                "journalmatch = _SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session"
            ),
            "{text}"
        );
        let journalmatch = text
            .lines()
            .find(|line| line.starts_with("journalmatch ="))
            .expect("必须有 journalmatch");
        for needle in ["ssh.service", "sshd.service", "sshd", "sshd-session"] {
            assert!(journalmatch.contains(needle), "缺 {needle}：{journalmatch}");
        }
        assert!(
            text.contains("action = %(action_)s"),
            "缺 action_，宿主 action_mwl 会因 logpath 插值拖垮 -t：{text}"
        );
        assert!(!text.contains("action = %(action_mwl)s"), "{text}");
        assert!(
            !text.contains("logpath"),
            "journal 后端不能有 logpath：{text}"
        );
        assert!(!text.contains("banaction"), "{text}");
        assert!(!text.contains("mode"), "{text}");
    }

    #[test]
    fn waf_jail_text_keeps_logpath_and_drops_the_mail_action() {
        let text = waf_jail_text(
            "/var/lib/zaobot/waf/block.log",
            20,
            "5m",
            "60m",
            ZAOBOT_IGNOREIP,
        );
        assert!(
            text.contains("logpath = /var/lib/zaobot/waf/block.log"),
            "{text}"
        );
        assert!(text.contains("action = %(action_)s"), "{text}");
        assert!(!text.contains("action = %(action_mwl)s"), "{text}");
        assert!(!text.contains("banaction"), "{text}");
    }

    #[test]
    fn both_jails_ignore_loopback_and_private_ranges() {
        let sshd = sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP);
        let waf = waf_jail_text(
            "/var/lib/zaobot/waf/block.log",
            20,
            "5m",
            "60m",
            ZAOBOT_IGNOREIP,
        );
        for text in [&sshd, &waf] {
            assert_eq!(text.matches("ignoreip =").count(), 1, "{text}");
            let line = text
                .lines()
                .find(|line| line.starts_with("ignoreip ="))
                .expect("必须有 ignoreip");
            let tokens: Vec<&str> = line.split_whitespace().collect();
            for net in [
                "127.0.0.1/8",
                "::1",
                "10.0.0.0/8",
                "172.16.0.0/12",
                "192.168.0.0/16",
                "fc00::/7",
            ] {
                assert!(tokens.contains(&net), "{net} 不在 `{line}`");
            }
            assert!(!text.contains("[DEFAULT]"), "不得写 DEFAULT 段：{text}");
        }
    }

    #[tokio::test]
    async fn ignoreip_merges_the_host_default_after_the_zaobot_ranges() {
        // 1. jail.local 的 [DEFAULT] ignoreip
        let root = temp_root("ignoreip-local");
        write(
            &root.join("etc/fail2ban/jail.local"),
            "[DEFAULT]\nignoreip = 203.0.113.5\n",
        );
        let text = generated_jail_text(&root, Jail::Sshd).await;
        assert!(
            text.contains(&format!("ignoreip = {ZAOBOT_IGNOREIP} 203.0.113.5\n")),
            "面板网段在前、宿主条目在后：{text}"
        );

        // 2. jail.d/*.conf 的 [DEFAULT] ignoreip
        let root = temp_root("ignoreip-jail-d");
        write(
            &root.join("etc/fail2ban/jail.d/10-x.conf"),
            "[DEFAULT]\nignoreip = 203.0.113.5\n",
        );
        let text = generated_jail_text(&root, Jail::Waf).await;
        assert!(
            text.contains(&format!("ignoreip = {ZAOBOT_IGNOREIP} 203.0.113.5\n")),
            "{text}"
        );

        // 3. 宿主重复了面板网段 → 去重，顺序不变
        write(
            &root.join("etc/fail2ban/jail.d/20-y.conf"),
            "[DEFAULT]\nignoreip = 10.0.0.0/8 203.0.113.5\n",
        );
        let text = generated_jail_text(&root, Jail::Sshd).await;
        assert!(
            text.contains(&format!("ignoreip = {ZAOBOT_IGNOREIP} 203.0.113.5\n")),
            "重复网段不得出现两次：{text}"
        );
    }

    #[tokio::test]
    async fn ignoreip_is_exactly_the_zaobot_ranges_without_a_host_default() {
        let root = temp_root("ignoreip-default");
        // [DEFAULT] 没有 ignoreip；[sshd] 里的值不读（只看 DEFAULT 段）。
        write(
            &root.join("etc/fail2ban/jail.conf"),
            "[DEFAULT]\nbantime = 10m\n[sshd]\nignoreip = 198.51.100.9\n",
        );
        let text = generated_jail_text(&root, Jail::Sshd).await;
        assert!(
            text.contains(&format!("ignoreip = {ZAOBOT_IGNOREIP}\n")),
            "{text}"
        );
    }

    #[tokio::test]
    async fn waf_jail_logpath_is_under_data_dir() {
        let root = temp_root("waf-logpath");
        let data = root.join("custom-data");
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let cfg = F2bRoot::new(&root, &data, runner);
        let plan = cfg
            .preview(&F2bApply {
                jail: Jail::Waf,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        let text = plan.files[0].content.clone().unwrap();
        assert!(
            text.contains(&format!(
                "logpath = {}",
                data.join("waf/block.log").display()
            )),
            "{text}"
        );
    }

    #[tokio::test]
    async fn apply_data_dir_overrides_the_root_when_given() {
        let root = temp_root("waf-logpath-override");
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let cfg = F2bRoot::new(&root, root.join("var/lib/zaobot"), runner);
        let plan = cfg
            .preview(&F2bApply {
                jail: Jail::Waf,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: Some("/srv/zaobot-data".into()),
            })
            .await
            .unwrap();
        let text = plan.files[0].content.clone().unwrap();
        assert!(
            text.contains("logpath = /srv/zaobot-data/waf/block.log"),
            "{text}"
        );
        assert!(!text.contains("/var/lib/zaobot/waf/block.log"), "{text}");
    }

    #[tokio::test]
    async fn apply_without_data_dir_keeps_the_old_path() {
        let root = temp_root("waf-logpath-default");
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let cfg = F2bRoot::new(&root, "/var/lib/zaobot", runner);
        let plan = cfg
            .preview(&F2bApply {
                jail: Jail::Waf,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        let text = plan.files[0].content.clone().unwrap();
        assert!(
            text.contains("logpath = /var/lib/zaobot/waf/block.log"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn apply_rejects_a_dangerous_data_dir() {
        let root = temp_root("waf-logpath-bad");
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let cfg = F2bRoot::new(&root, "/var/lib/zaobot", runner);
        for bad in ["relative", "/var;rm", "/var\"lib", "/var\nlib", ""] {
            let err = cfg
                .preview(&F2bApply {
                    jail: Jail::Waf,
                    enabled: true,
                    maxretry: None,
                    findtime_min: None,
                    bantime_min: None,
                    data_dir: Some(bad.into()),
                })
                .await
                .unwrap_err();
            assert!(err.contains("data_dir"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn waf_filter_text_is_locked_verbatim() {
        assert_eq!(
            waf_filter_text(),
            "[Definition]\n\
             datepattern = ^%%Y-%%m-%%dT%%H:%%M:%%S\n\
             failregex = ^\\S+\\t<HOST>\\t\n\
             ignoreregex =\n"
        );
    }

    #[test]
    fn waf_filter_matches_the_s04a_sample_line() {
        assert!(sample_matches(WAF_FILTER_TEXT, S04A_SAMPLE));
        // 反向：把 IP 挪到行首（旧草稿的格式）就不再匹配第二个 tab 字段
        let wrong = "203.0.113.9\t2026-11-20T12:34:56+08:00\tx\t\"GET / HTTP/1.1\"";
        assert!(!sample_matches(WAF_FILTER_TEXT, wrong));
    }

    #[test]
    fn jail_name_parser_rejects_unknown_values() {
        assert_eq!(Jail::parse("sshD").unwrap(), Jail::Sshd);
        assert_eq!(Jail::parse(" waf ").unwrap(), Jail::Waf);
        let err = Jail::parse("zaobot-sshd").unwrap_err();
        assert!(err.contains("jail"), "{err}");
    }

    // ---------- WAF block.log 保障 ----------

    fn apply_req(jail: Jail, enabled: bool, data_dir: Option<&str>) -> F2bApply {
        F2bApply {
            jail,
            enabled,
            maxretry: None,
            findtime_min: None,
            bantime_min: None,
            data_dir: data_dir.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn apply_waf_creates_missing_block_log_and_reports_it_first() {
        let root = temp_root("waf-log-create");
        let log = root.join("var/lib/zaobot/waf/block.log");
        let runner = ready(Jail::Waf);
        let report = cfg(&root, &runner)
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap();
        assert!(log.is_file(), "block.log 必须被创建");
        assert_eq!(
            fs::read(&log).unwrap(),
            b"".to_vec(),
            "新建的 block.log 应为空"
        );
        let expected = log.display().to_string();
        assert_eq!(
            report.touched.first().map(String::as_str),
            Some(expected.as_str()),
            "新建的 block.log 要排在最前：{:?}",
            report.touched
        );
        assert_eq!(report.jail, "waf");
        assert!(report.enabled && report.reloaded && report.jail_up);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn waf_block_log_is_created_with_mode_0640() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("waf-log-mode");
        let log = root.join("var/lib/zaobot/waf/block.log");
        let runner = ready(Jail::Waf);
        cfg(&root, &runner)
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap();
        let mode = fs::metadata(&log).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o640, "block.log 权限应为 0640，实际 {mode:o}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn apply_creates_waf_dir_with_mode_0750() {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("waf-dir-mode");
        let dir = root.join("var/lib/zaobot/waf");
        let runner = ready(Jail::Waf);
        cfg(&root, &runner)
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap();
        assert!(dir.is_dir(), "waf 目录必须被创建");
        let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750, "waf 目录权限应为 0750，实际 {mode:o}");
    }

    #[tokio::test]
    async fn existing_block_log_is_left_untouched_and_not_reported() {
        let root = temp_root("waf-log-existing");
        let log = root.join("var/lib/zaobot/waf/block.log");
        let content = b"2026-11-20T12:34:56+08:00\t203.0.113.9\tkeep me\n";
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, content).unwrap();
        let runner = ready(Jail::Waf);
        let report = cfg(&root, &runner)
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap();
        assert_eq!(
            fs::read(&log).unwrap(),
            content.to_vec(),
            "已有内容不得截断"
        );
        assert!(
            !report.touched.contains(&log.display().to_string()),
            "已存在的文件不加入 touched：{:?}",
            report.touched
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn apply_rejects_a_symlinked_block_log_without_writing_the_target() {
        use std::os::unix::fs::symlink;
        let root = temp_root("waf-log-symlink");
        let log = root.join("var/lib/zaobot/waf/block.log");
        let target = root.join("outside-target.log");
        fs::write(&target, b"untouched").unwrap();
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        symlink(&target, &log).unwrap();
        let err = cfg(&root, &ready(Jail::Waf))
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap_err();
        assert!(err.contains("不是普通文件"), "{err}");
        assert_eq!(
            fs::read(&target).unwrap(),
            b"untouched".to_vec(),
            "软链目标不得被写"
        );
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-waf.local")
                .exists(),
            "失败时不得写 jail"
        );
    }

    #[tokio::test]
    async fn apply_rejects_a_directory_at_the_block_log_path() {
        let root = temp_root("waf-log-dir");
        let log = root.join("var/lib/zaobot/waf/block.log");
        fs::create_dir_all(&log).unwrap();
        let err = cfg(&root, &ready(Jail::Waf))
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap_err();
        assert!(err.contains("不是普通文件"), "{err}");
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-waf.local")
                .exists(),
            "失败时不得写 jail"
        );
    }

    #[tokio::test]
    async fn apply_builds_block_log_under_the_given_data_dir() {
        let root = temp_root("waf-log-data-dir");
        let data = root.join("custom-data");
        let log = data.join("waf/block.log");
        let default_log = root.join("var/lib/zaobot/waf/block.log");
        let report = cfg(&root, &ready(Jail::Waf))
            .apply(&apply_req(Jail::Waf, true, data.to_str()))
            .await
            .unwrap();
        assert!(log.is_file(), "文件应建在 data_dir 下");
        assert!(!default_log.exists(), "默认 data_dir 下不应出现文件");
        let expected = log.display().to_string();
        assert_eq!(
            report.touched.first().map(String::as_str),
            Some(expected.as_str())
        );
    }

    #[tokio::test]
    async fn preview_never_creates_block_log() {
        let root = temp_root("waf-log-preview");
        let data = root.join("custom-data");
        cfg(&root, &Arc::new(MockRunner::new()))
            .preview(&apply_req(Jail::Waf, true, data.to_str()))
            .await
            .unwrap();
        assert!(!data.join("waf/block.log").exists());
        assert!(!root.join("var/lib/zaobot/waf").exists());
    }

    #[tokio::test]
    async fn disable_neither_creates_nor_deletes_block_log() {
        let root = temp_root("waf-log-disable");
        let log = root.join("var/lib/zaobot/waf/block.log");
        fs::create_dir_all(log.parent().unwrap()).unwrap();
        fs::write(&log, b"keep").unwrap();
        cfg(&root, &ready(Jail::Waf))
            .apply(&apply_req(Jail::Waf, false, None))
            .await
            .unwrap();
        assert_eq!(
            fs::read(&log).unwrap(),
            b"keep".to_vec(),
            "停用不得删除已有文件"
        );

        let fresh = temp_root("waf-log-disable-fresh");
        cfg(&fresh, &ready(Jail::Waf))
            .apply(&apply_req(Jail::Waf, false, None))
            .await
            .unwrap();
        assert!(
            !fresh.join("var/lib/zaobot/waf/block.log").exists(),
            "停用不得创建文件"
        );
    }

    #[tokio::test]
    async fn sshd_apply_does_not_touch_block_log() {
        let root = temp_root("waf-log-sshd");
        let path = root.join("var/lib/zaobot/waf/block.log");
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        let report = cfg(&root, &ready(Jail::Sshd))
            .apply(&apply_req(Jail::Sshd, true, None))
            .await
            .unwrap();
        assert!(!path.exists(), "sshd jail 不涉及 block.log");
        assert!(
            !report.touched.contains(&path.display().to_string()),
            "{:?}",
            report.touched
        );
    }

    #[tokio::test]
    async fn apply_fails_before_writing_jail_when_waf_path_is_a_regular_file() {
        let root = temp_root("waf-log-parent-file");
        write(&root.join("var/lib/zaobot/waf"), "not a directory");
        let err = cfg(&root, &ready(Jail::Waf))
            .apply(&apply_req(Jail::Waf, true, None))
            .await
            .unwrap_err();
        assert!(!err.is_empty());
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-waf.local")
                .exists(),
            "失败时不得写 jail"
        );
        assert!(
            !root.join("etc/fail2ban/filter.d/zaobot-waf.conf").exists(),
            "失败时不得写 filter"
        );
    }

    // ---------- 边界 ----------

    #[tokio::test]
    async fn apply_writes_only_zaobot_owned_files() {
        let root = temp_root("boundary");
        let other_jail = root.join("etc/fail2ban/jail.d/01-other.local");
        let main_conf = root.join("etc/fail2ban/fail2ban.conf");
        let jail_conf = root.join("etc/fail2ban/jail.conf");
        let jail_local = root.join("etc/fail2ban/jail.local");
        write(&other_jail, "[other]\nenabled = true\n");
        write(&main_conf, "# host config\n");
        write(&jail_conf, "[DEFAULT]\nbantime = 10m\n");
        write(
            &jail_local,
            "[DEFAULT]\nignoreip = 203.0.113.5\n[sshd]\nmaxretry = 3\n",
        );
        let other_before = fs::read(&other_jail).unwrap();
        let main_before = fs::read(&main_conf).unwrap();
        let conf_before = fs::read(&jail_conf).unwrap();
        let local_before = fs::read(&jail_local).unwrap();

        let runner = ready(Jail::Waf);
        cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Waf,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();

        assert_eq!(fs::read(&other_jail).unwrap(), other_before);
        assert_eq!(fs::read(&main_conf).unwrap(), main_before);
        assert_eq!(
            fs::read(&jail_conf).unwrap(),
            conf_before,
            "宿主 jail.conf 只读"
        );
        assert_eq!(
            fs::read(&jail_local).unwrap(),
            local_before,
            "宿主 jail.local 只读"
        );
        assert!(
            root.join("etc/fail2ban/jail.d/00-zaobot-waf.local")
                .is_file()
        );
        assert!(root.join("etc/fail2ban/filter.d/zaobot-waf.conf").is_file());
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-sshd.local")
                .exists(),
            "只写被要求的那一个 jail"
        );
    }

    #[tokio::test]
    async fn disable_removes_only_the_jail_file() {
        let root = temp_root("disable");
        let jail = root.join("etc/fail2ban/jail.d/00-zaobot-waf.local");
        let filter = root.join("etc/fail2ban/filter.d/zaobot-waf.conf");
        write(
            &jail,
            &waf_jail_text(
                "/var/lib/zaobot/waf/block.log",
                20,
                "5m",
                "60m",
                ZAOBOT_IGNOREIP,
            ),
        );
        write(&filter, WAF_FILTER_TEXT);
        let runner = ready(Jail::Waf);
        cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Waf,
                enabled: false,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        assert!(!jail.exists(), "jail 文件必须删掉");
        assert!(filter.exists(), "filter 文件保留，下次启用不用重写");
        assert!(
            runner
                .calls()
                .contains(&"fail2ban-client reload".to_string())
        );
    }

    #[tokio::test]
    async fn parameter_ranges_are_enforced_before_anything_happens() {
        let root = temp_root("ranges");
        let runner = Arc::new(MockRunner::new());
        for (maxretry, findtime, bantime) in [
            (Some(0), None, None),
            (Some(101), None, None),
            (None, Some(0), None),
            (None, Some(1441), None),
            (None, None, Some(0)),
            (None, None, Some(525_601)),
        ] {
            let err = cfg(&root, &runner)
                .preview(&F2bApply {
                    jail: Jail::Sshd,
                    enabled: true,
                    maxretry,
                    findtime_min: findtime,
                    bantime_min: bantime,
                    data_dir: None,
                })
                .await
                .unwrap_err();
            assert!(err.contains("应在"), "{err}");
        }
        assert!(runner.calls().is_empty(), "越界参数不该触发任何命令");
    }

    #[tokio::test]
    async fn apply_on_missing_fail2ban_fails_with_install_hint() {
        let root = temp_root("apply-no-install");
        let err = cfg(&root, &Arc::new(MockRunner::new()))
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap_err();
        assert!(err.contains("apt install fail2ban"), "{err}");
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-sshd.local")
                .exists(),
            "未安装时不能落文件"
        );
    }

    // ---------- 命令 ----------

    #[tokio::test]
    async fn apply_runs_check_reload_and_status_in_order() {
        let root = temp_root("argv");
        write(&root.join("etc/ssh/sshd_config"), "Port 2200\n");
        let runner = ready(Jail::Sshd);
        let report = cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: Some(7),
                findtime_min: Some(15),
                bantime_min: Some(240),
                data_dir: None,
            })
            .await
            .unwrap();
        assert!(report.reloaded);
        assert!(report.jail_up);
        assert!(
            report.health_detail.is_none(),
            "拿不到 journalmatch 时只报未知，不虚构不健康：{:?}",
            report.health_detail
        );
        let client_calls: Vec<String> = runner
            .calls()
            .iter()
            .filter(|c| c.starts_with("fail2ban-client"))
            .cloned()
            .collect();
        assert_eq!(
            client_calls,
            vec![
                "fail2ban-client --version".to_string(),
                "fail2ban-client -t".to_string(),
                "fail2ban-client reload".to_string(),
                "fail2ban-client status zaobot-sshd".to_string(),
                "fail2ban-client get zaobot-sshd journalmatch".to_string(),
                "fail2ban-client get zaobot-sshd logpath".to_string(),
            ]
        );
        let text =
            fs::read_to_string(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap();
        assert!(text.contains("port = 2200"), "{text}");
        assert!(text.contains("maxretry = 7"));
        assert!(text.contains("findtime = 15m"));
        assert!(text.contains("bantime = 240m"));
    }

    /// apply 的判据只收紧「报告」，不收紧「成功」：配置已写入且 jail 已起来，
    /// 即使健康检查发现 journalmatch 缺 sshd-session，也不回滚。
    #[tokio::test]
    async fn apply_succeeds_but_reports_health_detail_when_journalmatch_lacks_sshd_session() {
        let root = temp_root("apply-health");
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "journalmatch"],
                    CmdOutput::ok("_SYSTEMD_UNIT=sshd.service + _COMM=sshd\n"),
                ),
        );
        let report = cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        assert!(report.jail_up);
        let detail = report.health_detail.expect("不健康时要有原因");
        assert!(detail.contains("sshd-session"), "{detail}");
        assert!(
            root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")
                .is_file(),
            "配置已写入，健康检查不通过也不回滚"
        );
    }

    /// 宿主 jail.local 读不了时 apply 仍成功，ignoreip 退回面板网段。
    #[tokio::test]
    async fn apply_falls_back_to_zaobot_ignoreip_when_the_host_jail_local_is_unreadable() {
        let root = temp_root("ignoreip-unreadable");
        // 目录不是可读文件：read_to_string 必然失败（不依赖测试进程的 uid）。
        fs::create_dir_all(root.join("etc/fail2ban/jail.local")).unwrap();
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        let runner = ready(Jail::Sshd);
        cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        let text =
            fs::read_to_string(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap();
        assert!(
            text.contains(&format!("ignoreip = {ZAOBOT_IGNOREIP}\n")),
            "{text}"
        );
    }

    #[tokio::test]
    async fn reload_polls_until_the_jail_is_up() {
        let root = temp_root("poll");
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        // 顺序桩按调用次序发结果：--version、-t、reload、status（失败）、status（成功）
        let runner = Arc::new(MockRunner::new().stub_seq(
            "fail2ban-client",
            vec![
                CmdOutput::ok("v0.11\n"),
                CmdOutput::ok("OK\n"),
                CmdOutput::ok("OK\n"),
                CmdOutput::fail(255, "Jail 'zaobot-sshd' is not running\n"),
                status_out("zaobot-sshd", ""),
            ],
        ));
        cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        let statuses = runner
            .calls()
            .iter()
            .filter(|c| c.starts_with("fail2ban-client status"))
            .count();
        assert_eq!(statuses, 2, "第一次失败后要再轮询：{:?}", runner.calls());
    }

    #[tokio::test]
    async fn jail_never_coming_up_rolls_back_the_file() {
        let root = temp_root("poll-timeout");
        let path = root.join("etc/fail2ban/jail.d/00-zaobot-waf.local");
        write(&path, "original\n");
        let runner = Arc::new(MockRunner::new().stub_seq(
            "fail2ban-client",
            vec![
                CmdOutput::ok("v0.11\n"),
                CmdOutput::ok("OK\n"),
                CmdOutput::ok("OK\n"),
                CmdOutput::fail(255, "not running\n"),
                // 回滚后的 reload
                CmdOutput::ok("OK\n"),
            ],
        ));
        let err = cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Waf,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap_err();
        assert!(err.contains("已回滚"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "original\n");
    }

    #[tokio::test]
    async fn reload_failure_restores_the_original_file_and_reloads_again() {
        let root = temp_root("rollback-reload");
        let path = root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local");
        let original = "[zaobot-sshd]\nenabled = false\n";
        write(&path, original);
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["reload"],
                    CmdOutput::fail(1, "ERROR reload failed\n"),
                ),
        );
        let err = cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap_err();
        assert!(err.contains("已回滚"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(
            runner
                .calls()
                .iter()
                .filter(|c| c.as_str() == "fail2ban-client reload")
                .count(),
            2,
            "失败后必须再 reload 一次旧配置：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn config_test_failure_rolls_back() {
        let root = temp_root("rollback-t");
        let path = root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local");
        write(&path, "original\n");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args(
                    "fail2ban-client",
                    &["-t"],
                    CmdOutput::fail(1, "ERROR invalid regex\n"),
                )
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n")),
        );
        let err = cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap_err();
        assert!(err.contains("配置检查未通过"), "{err}");
        assert!(err.contains("已回滚"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "original\n");
    }

    #[tokio::test]
    async fn old_client_without_dash_t_still_applies() {
        let root = temp_root("no-dash-t");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.9\n"))
                .stub_args(
                    "fail2ban-client",
                    &["-t"],
                    CmdOutput::fail(1, "Error: unknown option -t\n"),
                )
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                ),
        );
        cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn ban_and_unban_use_argv_against_the_zaobot_jail() {
        let root = temp_root("ban");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["set"], CmdOutput::ok("OK\n")),
        );
        let cfg = cfg(&root, &runner);
        cfg.set_ip(Jail::Waf, "203.0.113.9", true).await.unwrap();
        cfg.set_ip(Jail::Sshd, "198.51.100.7", false).await.unwrap();
        let calls = runner.calls();
        assert!(
            calls.contains(&"fail2ban-client set zaobot-waf banip 203.0.113.9".to_string()),
            "{calls:?}"
        );
        assert!(
            calls.contains(&"fail2ban-client set zaobot-sshd unbanip 198.51.100.7".to_string()),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn invalid_ip_is_rejected_without_running_anything() {
        let root = temp_root("bad-ip");
        let runner = Arc::new(MockRunner::new());
        let err = cfg(&root, &runner)
            .set_ip(Jail::Sshd, "not-an-ip", true)
            .await
            .unwrap_err();
        assert!(err.contains("IPv4 或 IPv6"), "{err}");
        assert!(runner.calls().is_empty());
    }

    // ---------- 预演 ----------

    #[tokio::test]
    async fn preview_lists_files_and_commands_without_writing_or_calling_the_client() {
        let root = temp_root("preview");
        write(&root.join("etc/ssh/sshd_config"), "Port 2222\n");
        let runner = Arc::new(MockRunner::new());
        let plan = cfg(&root, &runner)
            .preview(&F2bApply {
                jail: Jail::Waf,
                enabled: true,
                maxretry: Some(30),
                findtime_min: Some(5),
                bantime_min: Some(90),
                data_dir: None,
            })
            .await
            .unwrap();
        assert_eq!(plan.files.len(), 2, "waf 要写 jail 与 filter 两个文件");
        assert!(
            plan.files[0]
                .content
                .as_ref()
                .unwrap()
                .contains("maxretry = 30")
        );
        assert_eq!(plan.files[1].content.as_deref(), Some(WAF_FILTER_TEXT));
        assert_eq!(
            plan.commands,
            vec![
                "fail2ban-client -t",
                "fail2ban-client reload",
                "fail2ban-client status zaobot-waf",
            ]
        );
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-waf.local")
                .exists()
        );
        assert!(!root.join("etc/fail2ban/filter.d/zaobot-waf.conf").exists());
        assert!(
            !runner
                .calls()
                .iter()
                .any(|c| c.starts_with("fail2ban-client")),
            "预演不能执行 fail2ban-client：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn preview_of_disable_shows_only_the_removal() {
        let root = temp_root("preview-disable");
        let plan = cfg(&root, &Arc::new(MockRunner::new()))
            .preview(&F2bApply {
                jail: Jail::Sshd,
                enabled: false,
                maxretry: None,
                findtime_min: None,
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        assert_eq!(plan.files.len(), 1);
        assert!(plan.files[0].content.is_none());
        assert_eq!(plan.commands, vec!["fail2ban-client reload"]);
    }

    #[tokio::test]
    async fn repeated_apply_keeps_existing_values_when_not_overridden() {
        let root = temp_root("merge");
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        let jail = root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local");
        write(
            &jail,
            &sshd_jail_text(22, 42, "20m", "300m", ZAOBOT_IGNOREIP),
        );
        let runner = ready(Jail::Sshd);
        cfg(&root, &runner)
            .apply(&F2bApply {
                jail: Jail::Sshd,
                enabled: true,
                maxretry: None,
                findtime_min: Some(5),
                bantime_min: None,
                data_dir: None,
            })
            .await
            .unwrap();
        let text = fs::read_to_string(jail).unwrap();
        assert!(
            text.contains("maxretry = 42"),
            "未覆盖的 maxretry 要保留：{text}"
        );
        assert!(text.contains("findtime = 5m"));
        assert!(
            text.contains("bantime = 300m"),
            "未覆盖的 bantime 要保留：{text}"
        );
    }

    // ---------- `get` 输出的真实装饰与「读不到」判定 ----------

    #[test]
    fn parse_get_value_strips_the_journalmatch_header() {
        let out = "Current match filter:\n\
                   _SYSTEMD_UNIT=ssh.service + _COMM=sshd + _COMM=sshd-session\n";
        assert_eq!(
            parse_get_value(out, "journalmatch").as_deref(),
            Some("_SYSTEMD_UNIT=ssh.service + _COMM=sshd + _COMM=sshd-session")
        );
    }

    #[test]
    fn parse_get_value_joins_journalmatch_disjunctions() {
        assert_eq!(
            parse_get_value("Current match filter:\nA\nB\n", "journalmatch").as_deref(),
            Some("A + B")
        );
    }

    #[test]
    fn parse_get_value_strips_logpath_list_markers() {
        let out = "Current monitored log file(s):\n\
                   |- /var/log/auth.log\n\
                   `- /var/log/other.log\n";
        assert_eq!(
            parse_get_value(out, "logpath").as_deref(),
            Some("/var/log/auth.log, /var/log/other.log")
        );
    }

    #[test]
    fn parse_get_value_treats_sentinels_and_bare_decorations_as_none() {
        for out in [
            "No journal match filter set",
            "No file is currently monitored",
            "No file logging enabled",
            "no file is currently monitored",
            "",
            "   \n\t",
            "|- \n|- \n",
            "|-",
        ] {
            assert_eq!(parse_get_value(out, "journalmatch"), None, "{out:?}");
            assert_eq!(parse_get_value(out, "logpath"), None, "{out:?}");
        }
    }

    /// 运行时完全读不到时，任何 backend 都只能判「未知」，绝不能判不健康。
    #[test]
    fn evaluate_health_never_says_unhealthy_when_the_runtime_is_unreadable() {
        for backend in [Some("systemd"), Some("auto"), None] {
            for journalmatch in [None, Some("_COMM=sshd-session")] {
                for logpath in [None, Some("/var/log/auth.log")] {
                    let (healthy, detail) =
                        evaluate_health(true, backend, journalmatch, logpath, false, 0);
                    assert_eq!(healthy, None, "{backend:?} {journalmatch:?} {logpath:?}");
                    assert!(
                        !detail.is_empty(),
                        "读不到时要说明原因：{backend:?} {journalmatch:?} {logpath:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn evaluate_health_flags_an_auto_backend_with_no_log_source() {
        let (healthy, detail) = evaluate_health(true, Some("auto"), None, None, true, 0);
        assert_eq!(healthy, Some(false));
        assert!(detail.contains("没有配置任何日志来源"), "{detail}");
    }

    #[test]
    fn evaluate_health_keeps_an_unknown_backend_unknown_when_no_source_is_reported() {
        let (healthy, detail) = evaluate_health(true, None, None, None, true, 0);
        assert_ne!(healthy, Some(false), "{detail}");
        assert_eq!(healthy, None);
        assert!(!detail.is_empty(), "未知时要说明原因");
    }

    /// 旧版 client 或一次 client 故障：两条 `get` 都失败时，
    /// auto 后端也不能凭缺失数据判不健康。
    #[tokio::test]
    async fn status_auto_jail_with_failed_gets_is_unknown_not_unhealthy() {
        let root = temp_root("auto-get-failed");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 22\nbackend = auto\n\
             maxretry = 5\nfindtime = 10m\nbantime = 120m\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get"],
                    CmdOutput::fail(1, "Error: unknown option get\n"),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert!(sshd.effective_journalmatch.is_none());
        assert!(sshd.effective_logpath.is_none());
        assert_eq!(sshd.healthy, None);
        assert!(!sshd.health_detail.is_empty(), "无法读取时要说明原因");
        assert!(
            sshd.health_detail.contains("无法读取"),
            "{}",
            sshd.health_detail
        );
    }

    /// 真客户端 `get <jail> logpath` 的装饰输出要解析成干净的路径列表。
    #[tokio::test]
    async fn status_reads_the_decorated_logpath_list() {
        let root = temp_root("logpath-decorated");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 22\nbackend = auto\n\
             maxretry = 5\nfindtime = 10m\nbantime = 120m\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["get", "zaobot-sshd", "logpath"],
                    CmdOutput::ok(
                        "Current monitored log file(s):\n\
                         |- /var/log/auth.log\n\
                         `- /var/log/other.log\n",
                    ),
                ),
        );
        let status = cfg(&root, &runner).status(Some(Jail::Sshd)).await.unwrap();
        let sshd = status.jails.sshd.expect("sshd jail");
        assert_eq!(
            sshd.effective_logpath.as_deref(),
            Some("/var/log/auth.log, /var/log/other.log")
        );
        assert_eq!(sshd.healthy, Some(true));
        assert!(sshd.health_detail.is_empty(), "{}", sshd.health_detail);
    }

    // ---------- 面板自有放行列表 ----------

    #[test]
    fn trusted_entry_parser_accepts_ipv4_ipv6_and_cidr() {
        assert_eq!(parse_trusted_entry("203.0.113.9").unwrap(), "203.0.113.9");
        assert_eq!(parse_trusted_entry("2001:DB8::1").unwrap(), "2001:db8::1");
        assert_eq!(parse_trusted_entry("10.0.0.0/8").unwrap(), "10.0.0.0/8");
        assert_eq!(parse_trusted_entry("0.0.0.0/0").unwrap(), "0.0.0.0/0");
        assert_eq!(parse_trusted_entry("::/0").unwrap(), "::/0");
        assert_eq!(
            parse_trusted_entry("2001:db8::/32").unwrap(),
            "2001:db8::/32"
        );
        assert_eq!(parse_trusted_entry(" 203.0.113.9 ").unwrap(), "203.0.113.9");
    }

    #[test]
    fn trusted_entry_parser_rejects_malformed_and_control_characters() {
        for bad in [
            "",
            "not-an-ip",
            "300.1.1.1",
            "1.2.3.4/33",
            "::1/129",
            "1.2.3.4/-1",
            "1.2.3.4/abc",
            "1.2.3.4/",
            "1.2.3.4/8/9",
            "1.2.3.4\t5.6.7.8",
            "1.2.3.4 5.6.7.8",
            "1.2.3.4;rm",
        ] {
            assert!(parse_trusted_entry(bad).is_err(), "{bad:?} 必须被拒绝");
        }
    }

    #[test]
    fn trusted_ips_param_accepts_newlines_commas_and_enforces_the_bounds() {
        let parsed =
            parse_trusted_ips("203.0.113.9, 198.51.100.0/24\n\n# 注释\n2001:db8::1\r\n").unwrap();
        assert_eq!(
            parsed,
            vec!["203.0.113.9", "198.51.100.0/24", "2001:db8::1"]
        );

        let many = |n: u32| {
            (1..=n)
                .map(|i| format!("198.51.100.{i}"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert_eq!(parse_trusted_ips(&many(50)).unwrap().len(), 50);
        let err = parse_trusted_ips(&many(51)).unwrap_err();
        assert!(err.contains("最多 50"), "{err}");

        let err = parse_trusted_ips("203.0.113.9\n203.0.113.9").unwrap_err();
        assert!(err.contains("重复"), "{err}");
        // 归一化后相同也算重复。
        let err = parse_trusted_ips("2001:db8::1\n2001:0db8:0:0:0:0:0:1").unwrap_err();
        assert!(err.contains("重复"), "{err}");

        let err = parse_trusted_ips("203.0.113.9\nnot-an-ip").unwrap_err();
        assert!(err.contains("不是有效"), "{err}");
        let err = parse_trusted_ips("203.0.113.9\t198.51.100.1").unwrap_err();
        assert!(
            err.contains("控制字符") || err.contains("空白"),
            "控制字符必须拒绝：{err}"
        );

        // 空串/纯空行/纯注释 = 清空，不是错误。
        assert!(parse_trusted_ips("").unwrap().is_empty());
        assert!(parse_trusted_ips("\n\n# 只有注释\n,").unwrap().is_empty());
    }

    #[tokio::test]
    async fn effective_ignoreip_merges_the_zaobot_trusted_list_and_skips_invalid_lines() {
        let root = temp_root("trusted-merge");
        write(
            &root.join("etc/fail2ban/jail.local"),
            "[DEFAULT]\nignoreip = 203.0.113.5\n",
        );
        write(
            &root.join("var/lib/zaobot/fail2ban/trusted-ips"),
            "# 注释\n198.51.100.9\nnot-an-ip\n2001:db8::/32\n198.51.100.9\n203.0.113.5\n",
        );
        let text = generated_jail_text(&root, Jail::Sshd).await;
        assert!(
            text.contains(&format!(
                "ignoreip = {ZAOBOT_IGNOREIP} 203.0.113.5 198.51.100.9 2001:db8::/32\n"
            )),
            "面板网段 → 宿主 → 自有列表；重复项只出现一次：{text}"
        );
        assert!(!text.contains("not-an-ip"), "{text}");
    }

    #[tokio::test]
    async fn status_includes_only_the_zaobot_trusted_list() {
        let root = temp_root("trusted-status");
        write(
            &root.join("var/lib/zaobot/fail2ban/trusted-ips"),
            "198.51.100.9\n2001:db8::/32\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n")),
        );
        let status = cfg(&root, &runner).status(None).await.unwrap();
        // 固定网段与宿主 [DEFAULT] 都不在这里。
        assert_eq!(status.trusted_ips, vec!["198.51.100.9", "2001:db8::/32"]);
        assert!(status.message.is_empty(), "{}", status.message);
        let v = serde_json::to_value(&status).unwrap();
        let arr = v["trusted_ips"].as_array().unwrap();
        assert_eq!(arr.len(), 2, "{v}");
    }

    #[tokio::test]
    async fn malformed_trusted_file_never_breaks_status_and_warns_with_a_bound() {
        let root = temp_root("trusted-bad-status");
        let bad = (1..=100)
            .map(|i| format!("bad-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        write(
            &root.join("var/lib/zaobot/fail2ban/trusted-ips"),
            &format!("not-an-ip\n203.0.113.9\n\u{7}bad\n{bad}\n"),
        );
        let status = cfg(&root, &Arc::new(MockRunner::new()))
            .status(None)
            .await
            .unwrap();
        assert_eq!(status.trusted_ips, vec!["203.0.113.9"]);
        assert!(status.message.contains("102 行无效"), "{}", status.message);
        assert!(
            status.message.chars().count() < 400,
            "警告必须有界：{}",
            status.message
        );

        // 读失败（目录占位）也只降级，不报错。
        let unreadable = temp_root("trusted-unreadable-status");
        fs::create_dir_all(unreadable.join("var/lib/zaobot/fail2ban/trusted-ips")).unwrap();
        let status = cfg(&unreadable, &Arc::new(MockRunner::new()))
            .status(None)
            .await
            .unwrap();
        assert!(status.trusted_ips.is_empty());
        assert!(status.message.contains("无法读取"), "{}", status.message);
    }

    #[tokio::test]
    async fn preview_trusted_ips_writes_nothing_and_shows_the_new_list() {
        let root = temp_root("trusted-preview");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let before = fs::read(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap();
        let runner = Arc::new(MockRunner::new());
        let plan = cfg(&root, &runner)
            .preview_trusted_ips(&F2bTrustedIps {
                ips: "203.0.113.9\n2001:db8::/32".into(),
                data_dir: None,
            })
            .await
            .unwrap();

        assert_eq!(plan.ips, vec!["203.0.113.9", "2001:db8::/32"]);
        assert_eq!(plan.jails, vec!["sshd"]);
        assert_eq!(plan.files.len(), 2, "trusted-ips + sshd jail");
        assert_eq!(
            plan.files[0].content.as_deref(),
            Some("203.0.113.9\n2001:db8::/32\n")
        );
        assert!(
            plan.files[1]
                .content
                .as_ref()
                .unwrap()
                .contains("ignoreip = 127.0.0.1/8 ::1 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 fc00::/7 203.0.113.9 2001:db8::/32"),
            "{:?}",
            plan.files[1].content
        );
        assert_eq!(
            plan.commands,
            vec![
                "fail2ban-client -t",
                "fail2ban-client reload",
                "fail2ban-client status zaobot-sshd",
            ]
        );
        assert!(
            !root.join("var/lib/zaobot/fail2ban/trusted-ips").exists(),
            "预演不能写 trusted-ips"
        );
        assert_eq!(
            fs::read(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap(),
            before,
            "预演不能改 jail"
        );
        assert!(
            !runner
                .calls()
                .iter()
                .any(|c| c.starts_with("fail2ban-client")),
            "预演不能调用 fail2ban-client：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn apply_trusted_ips_writes_0600_rewrites_the_enabled_jail_and_reloads() {
        let root = temp_root("trusted-apply");
        write(&root.join("etc/ssh/sshd_config"), "Port 2222\n");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(2222, 42, "7m", "90m", ZAOBOT_IGNOREIP),
        );
        let runner = ready(Jail::Sshd);
        let report = cfg(&root, &runner)
            .apply_trusted_ips(&F2bTrustedIps {
                ips: "203.0.113.9,2001:db8::/32".into(),
                data_dir: None,
            })
            .await
            .unwrap();

        let trusted = root.join("var/lib/zaobot/fail2ban/trusted-ips");
        assert_eq!(
            fs::read_to_string(&trusted).unwrap(),
            "203.0.113.9\n2001:db8::/32\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&trusted).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "trusted-ips 权限应为 0600，实际 {mode:o}");
        }

        let jail =
            fs::read_to_string(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap();
        assert!(jail.contains("maxretry = 42"), "沿用已有阈值：{jail}");
        assert!(jail.contains("findtime = 7m"), "{jail}");
        assert!(jail.contains("bantime = 90m"), "{jail}");
        assert!(jail.contains("203.0.113.9 2001:db8::/32"), "{jail}");
        assert!(!jail.contains("not-an-ip"), "{jail}");

        assert_eq!(report.jails, vec!["sshd"]);
        assert!(report.reloaded && report.jail_up);
        assert!(
            report.touched.contains(&trusted.display().to_string()),
            "{:?}",
            report.touched
        );
        assert!(
            report.touched.contains(
                &root
                    .join("etc/fail2ban/jail.d/00-zaobot-sshd.local")
                    .display()
                    .to_string()
            ),
            "重写的 jail 必须在 touched 里：{:?}",
            report.touched
        );

        let client_calls: Vec<String> = runner
            .calls()
            .iter()
            .filter(|c| c.starts_with("fail2ban-client"))
            .cloned()
            .collect();
        assert_eq!(
            client_calls,
            vec![
                "fail2ban-client --version".to_string(),
                "fail2ban-client -t".to_string(),
                "fail2ban-client reload".to_string(),
                "fail2ban-client status zaobot-sshd".to_string(),
            ],
            "固定 argv，且 reload 后确认 jail 已起来"
        );
    }

    #[tokio::test]
    async fn apply_trusted_ips_reapplies_every_enabled_zaobot_jail() {
        let root = temp_root("trusted-both");
        write(&root.join("etc/ssh/sshd_config"), "Port 22\n");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-waf.local"),
            &waf_jail_text(
                "/var/lib/zaobot/waf/block.log",
                20,
                "5m",
                "60m",
                ZAOBOT_IGNOREIP,
            ),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    status_out("zaobot-sshd", ""),
                )
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-waf"],
                    status_out("zaobot-waf", ""),
                ),
        );
        let report = cfg(&root, &runner)
            .apply_trusted_ips(&F2bTrustedIps {
                ips: "198.51.100.9".into(),
                data_dir: None,
            })
            .await
            .unwrap();

        assert_eq!(report.jails, vec!["sshd", "waf"]);
        let sshd =
            fs::read_to_string(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap();
        let waf = fs::read_to_string(root.join("etc/fail2ban/jail.d/00-zaobot-waf.local")).unwrap();
        for (name, text, retry) in [("sshd", sshd, 5), ("waf", waf, 20)] {
            assert!(
                text.contains(&format!("maxretry = {retry}")),
                "{name} 沿用已有阈值：{text}"
            );
            assert!(
                text.contains("ignoreip =") && text.contains("198.51.100.9"),
                "{name} 必须带上新放行项：{text}"
            );
        }
        assert!(
            root.join("etc/fail2ban/filter.d/zaobot-waf.conf").is_file(),
            "waf 的 filter 随 jail 一起重写"
        );
        let statuses: Vec<String> = runner
            .calls()
            .iter()
            .filter(|c| c.starts_with("fail2ban-client status"))
            .cloned()
            .collect();
        assert_eq!(
            statuses,
            vec![
                "fail2ban-client status zaobot-sshd".to_string(),
                "fail2ban-client status zaobot-waf".to_string(),
            ],
            "两个已启用 jail 都要确认"
        );
    }

    #[tokio::test]
    async fn apply_trusted_ips_with_an_empty_list_clears_the_file() {
        let root = temp_root("trusted-clear");
        write(
            &root.join("var/lib/zaobot/fail2ban/trusted-ips"),
            "203.0.113.9\n",
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n")),
        );
        let report = cfg(&root, &runner)
            .apply_trusted_ips(&F2bTrustedIps {
                ips: "\n# 清空\n".into(),
                data_dir: None,
            })
            .await
            .unwrap();
        assert!(report.ips.is_empty());
        assert!(report.jails.is_empty());
        assert!(report.reloaded && report.jail_up);
        let trusted = root.join("var/lib/zaobot/fail2ban/trusted-ips");
        assert_eq!(fs::read_to_string(&trusted).unwrap(), "");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&trusted).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "清空后仍是 0600，实际 {mode:o}");
        }
        assert!(
            runner
                .calls()
                .contains(&"fail2ban-client reload".to_string()),
            "{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn apply_trusted_ips_restores_the_file_and_jail_when_reload_fails() {
        let root = temp_root("trusted-rollback");
        let trusted = root.join("var/lib/zaobot/fail2ban/trusted-ips");
        write(&trusted, "198.51.100.9\n");
        write(
            &root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            &sshd_jail_text(22, 5, "10m", "120m", ZAOBOT_IGNOREIP),
        );
        let jail = root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local");
        let jail_before = fs::read(&jail).unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["reload"],
                    CmdOutput::fail(1, "ERROR reload failed\n"),
                ),
        );
        let err = cfg(&root, &runner)
            .apply_trusted_ips(&F2bTrustedIps {
                ips: "203.0.113.9".into(),
                data_dir: None,
            })
            .await
            .unwrap_err();
        assert!(err.contains("已回滚"), "{err}");
        assert_eq!(
            fs::read_to_string(&trusted).unwrap(),
            "198.51.100.9\n",
            "trusted-ips 必须恢复旧内容"
        );
        assert_eq!(fs::read(&jail).unwrap(), jail_before, "jail 必须恢复");
        assert_eq!(
            runner
                .calls()
                .iter()
                .filter(|c| c.as_str() == "fail2ban-client reload")
                .count(),
            2,
            "失败后必须再 reload 一次旧配置：{:?}",
            runner.calls()
        );
    }
}
