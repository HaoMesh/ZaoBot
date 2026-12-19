//! 进程身份与保护名单（M22-04）。
//!
//! 这里是**唯一来源**：动作层、`/api/processes` 只读接口与前端拿到的
//! `protected` / `protected_reason` / `actions_available` 都来自同一个函数，
//! 页面不复制名单。
//!
//! 身份四元组 `pid + comm + start_ticks + start_time` 全部来自**同一次**
//! `/proc/<pid>/stat` 读取。`comm` 只用于展示与确认，不参与任何路径拼接；
//! 它可能是非 UTF-8（Linux 的 comm 是任意字节），此时动作必须禁用。
//!
//! 保护判定发生在解析 PID 之后、任何 `pidfd_open` / `setpriority` 之前；
//! 预演同样拒绝。动作层不信 HTTP 的 `protected` 字段，自己重判。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Linux `PF_KTHREAD`（`include/linux/sched.h`）。内核线程没有用户态地址空间，
/// 终止它们通常只会让内核状态更糟。
pub const PF_KTHREAD: u64 = 0x0020_0000;

/// 信号值。刻意不用 `libc::SIGTERM/SIGKILL`：`libc` 在 Windows 上没有
/// `SIGKILL`，而动作枚举本身必须在所有平台可编译（真实发信号仍只在 Linux）。
pub const SIGTERM: i32 = 15;
pub const SIGKILL: i32 = 9;

/// 进程名最长字节数。Linux 的 comm 实际被内核截到 15 字节，这里放宽到 64
/// 是为了与剧本参数校验对齐（fake 测试根也可以构造）。
pub const COMM_MAX: usize = 64;

/// 进程受控动作的封闭枚举。没有任意信号、没有 SIGSTOP/SIGCONT、
/// 没有进程组或批量操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessOp {
    Terminate,
    Kill,
    Renice,
}

impl ProcessOp {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim() {
            "terminate" => Self::Terminate,
            "kill" => Self::Kill,
            "renice" => Self::Renice,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Terminate => "terminate",
            Self::Kill => "kill",
            Self::Renice => "renice",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Terminate => "终止",
            Self::Kill => "强制结束",
            Self::Renice => "降低优先级",
        }
    }

    /// 只有 terminate/kill 有信号；renice 不走信号路径。
    pub fn signal(self) -> Option<i32> {
        match self {
            Self::Terminate => Some(SIGTERM),
            Self::Kill => Some(SIGKILL),
            Self::Renice => None,
        }
    }

    pub fn consequence(self) -> &'static str {
        match self {
            Self::Terminate => {
                "发送 SIGTERM：请求进程正常退出；进程可能忽略或延迟处理，面板不会自动升级为强制结束。"
            }
            Self::Kill => "发送 SIGKILL：立即强制结束进程，未保存的数据会丢失；服务不会自动重启。",
            Self::Renice => {
                "降低进程调度优先级（nice +1..+19，最多到 19）：不会结束进程，只减少它获得的 CPU。"
            }
        }
    }
}

/// `/proc` 根。生产固定 `/proc`；测试可以指向一个临时目录，构造 stat/cmdline。
#[derive(Debug, Clone)]
pub struct ProcRoot {
    root: PathBuf,
}

impl ProcRoot {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn production() -> Self {
        Self::new("/proc")
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    fn pid_path(&self, pid: i32, file: &str) -> PathBuf {
        self.root.join(pid.to_string()).join(file)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessStat {
    pub pid: i32,
    /// `comm` 原文。非 UTF-8、空、含控制字符或首尾空白时为 `None`。
    pub comm: Option<String>,
    /// `/proc/<pid>/stat` 第 3 字段：`R/S/D/Z/T/...`
    pub state: char,
    pub ppid: i32,
    pub flags: u64,
    pub nice: i32,
    /// 第 22 字段：进程启动时的 clock ticks（自 boot 起）。
    pub start_ticks: u64,
    /// `btime + start_ticks / HZ`，epoch 秒。`btime` 读不到时为 0。
    pub start_time: u64,
}

impl ProcessStat {
    pub fn is_zombie(&self) -> bool {
        self.state == 'Z'
    }

    /// 身份三元组（pid 另存）。comm 无效时返回 `None`。
    pub fn key(&self) -> Option<IdentityKey> {
        self.comm.as_ref().map(|comm| IdentityKey {
            pid: self.pid,
            comm: comm.clone(),
            start_ticks: self.start_ticks,
            start_time: self.start_time,
        })
    }
}

/// 动作参数与 `/api/processes` 共同使用的身份。`start_time` 是 epoch 秒，
/// 由同一次 stat 读取里的 `start_ticks` 与 `/proc/stat` 的 `btime` 算出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityKey {
    pub pid: i32,
    pub comm: String,
    pub start_ticks: u64,
    pub start_time: u64,
}

/// `read_stat` 的失败原因。动作层会把这些文案直接给用户。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StatError {
    /// `/proc/<pid>/stat` 不存在（通常进程已退出）。
    Gone,
    /// 读取被拒（权限、hidepid 等）。
    Denied(String),
    /// 文件存在但内容不是预期的 stat 格式。
    Parse(String),
    /// btime 读不到。`start_time` 无法计算，动作失败关闭。
    NoBootTime,
}

impl std::fmt::Display for StatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StatError::Gone => write!(f, "进程已退出或不存在（/proc 中找不到）"),
            StatError::Denied(e) => write!(f, "无法读取进程信息：{e}"),
            StatError::Parse(e) => write!(f, "进程信息格式不合法：{e}"),
            StatError::NoBootTime => write!(f, "无法读取 /proc/stat 的 btime，无法核对启动时间"),
        }
    }
}

/// 解析 `/proc/<pid>/stat` 的文本内容。
///
/// comm 可能包含空格与 `)`，所以不能用 `split_whitespace()` 从头数；
/// 必须以**最后一个** `)` 为界（man proc 明确说明）。
pub fn parse_stat(
    pid: i32,
    text: &str,
    btime: Option<u64>,
    hz: u64,
) -> Result<ProcessStat, StatError> {
    parse_stat_bytes(pid, text.as_bytes(), btime, hz)
}

/// 字节版解析。comm 允许非 UTF-8；comm 之后的字段必须是 ASCII。
pub fn parse_stat_bytes(
    pid: i32,
    bytes: &[u8],
    btime: Option<u64>,
    hz: u64,
) -> Result<ProcessStat, StatError> {
    let open = bytes
        .iter()
        .position(|b| *b == b'(')
        .ok_or_else(|| StatError::Parse("缺少 comm 起始括号".into()))?;
    let close = bytes
        .iter()
        .rposition(|b| *b == b')')
        .ok_or_else(|| StatError::Parse("缺少 comm 结束括号".into()))?;
    if close <= open {
        return Err(StatError::Parse("comm 括号位置不合法".into()));
    }

    let pid_field = std::str::from_utf8(&bytes[..open])
        .map_err(|_| StatError::Parse("PID 字段不是 UTF-8".into()))?
        .trim();
    let parsed_pid: i32 = pid_field
        .parse()
        .map_err(|_| StatError::Parse("PID 字段不是整数".into()))?;
    if parsed_pid != pid {
        return Err(StatError::Parse(format!(
            "请求 PID {pid} 但 stat 里的 PID 是 {parsed_pid}"
        )));
    }

    let comm = parse_comm(&bytes[open + 1..close]);

    let rest = std::str::from_utf8(&bytes[close + 1..])
        .map_err(|_| StatError::Parse("comm 之后的 stat 字段不是 ASCII".into()))?;
    let fields: Vec<&str> = rest.split_ascii_whitespace().collect();
    // fields[0] = state（第 3 字段）… fields[19] = starttime（第 22 字段）。
    if fields.len() < 20 {
        return Err(StatError::Parse(format!(
            "stat 字段不足：期望至少 20 个，收到 {}",
            fields.len()
        )));
    }
    let state = fields[0]
        .chars()
        .next()
        .ok_or_else(|| StatError::Parse("state 字段为空".into()))?;
    if fields[0].chars().count() != 1 {
        return Err(StatError::Parse("state 字段不是单个字符".into()));
    }
    let ppid = parse_i32(fields[1], "ppid")?;
    let flags = fields[6]
        .parse::<u64>()
        .map_err(|_| StatError::Parse("flags 字段不是整数".into()))?;
    let nice = parse_i32(fields[16], "nice")?;
    let start_ticks = fields[19]
        .parse::<u64>()
        .map_err(|_| StatError::Parse("starttime 字段不是整数".into()))?;

    let start_time = match btime {
        Some(btime) => btime + start_ticks / hz.max(1),
        None => 0,
    };

    Ok(ProcessStat {
        pid,
        comm,
        state,
        ppid,
        flags,
        nice,
        start_ticks,
        start_time,
    })
}

fn parse_i32(raw: &str, name: &str) -> Result<i32, StatError> {
    raw.parse::<i32>()
        .map_err(|_| StatError::Parse(format!("{name} 字段不是整数")))
}

/// comm 的有效性：非空、≤64 字节、UTF-8、无控制字符、无首尾空白。
/// 任何一条不满足都返回 `None`，动作与页面都必须失败关闭。
fn parse_comm(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() || bytes.len() > COMM_MAX {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if text.trim() != text {
        return None;
    }
    if text.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(text.to_string())
}

/// `/proc/stat` 的 `btime`（epoch 秒）。
pub fn read_btime(root: &ProcRoot) -> Option<u64> {
    let text = std::fs::read_to_string(root.path().join("stat")).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// 系统时钟频率（`_SC_CLK_TCK`）。取不到时按常见的 100 处理；fake 根测试
/// 在 Linux 上也会得到真实值，但测试只比较同一台机器上的两次读取，不依赖具体值。
pub fn clock_ticks() -> u64 {
    #[cfg(unix)]
    {
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if hz > 0 {
            return hz as u64;
        }
    }
    100
}

fn read_stat_bytes(root: &ProcRoot, pid: i32) -> Result<Vec<u8>, StatError> {
    match std::fs::read(root.pid_path(pid, "stat")) {
        Ok(bytes) => Ok(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(StatError::Gone),
        Err(e) => Err(StatError::Denied(e.to_string())),
    }
}

/// 读一次 stat，连同 btime 计算 `start_time`。保护上下文读取祖先时用
/// [`read_stat_raw`]（不需要 btime，也不会因为 btime 缺失而中断链）。
pub fn read_stat(root: &ProcRoot, pid: i32) -> Result<ProcessStat, StatError> {
    let bytes = read_stat_bytes(root, pid)?;
    let btime = read_btime(root).ok_or(StatError::NoBootTime)?;
    parse_stat_bytes(pid, &bytes, Some(btime), clock_ticks())
}

fn read_stat_raw(root: &ProcRoot, pid: i32) -> Result<ProcessStat, StatError> {
    let bytes = read_stat_bytes(root, pid)?;
    parse_stat_bytes(pid, &bytes, None, clock_ticks())
}

/// 空 cmdline：内核线程（以及僵尸）在 `/proc/<pid>/cmdline` 里没有内容。
/// 文件读不到也按空处理——保护判定失败关闭。
pub fn cmdline_empty(root: &ProcRoot, pid: i32) -> bool {
    match std::fs::read(root.pid_path(pid, "cmdline")) {
        Ok(bytes) => bytes.is_empty(),
        Err(_) => true,
    }
}

/// zaobot 自身与它的 ppid 链（直到 1）。这条链上的任何进程都不能被面板终止。
#[derive(Debug, Clone)]
pub struct ProtectionContext {
    pub zaobot_pid: i32,
    pub ancestors: BTreeSet<i32>,
}

impl ProtectionContext {
    /// 从 `<root>/self/stat` 读出 zaobot pid，再沿 ppid 链走到 1。
    ///
    /// **失败关闭**：读不到或解析不了 `/proc/self/stat` 时返回错误，调用方
    /// （动作/路由）必须拒绝，而不是退回「只保护 self、祖先未知」的放宽状态。
    /// `/proc/self` 在真实根里是指向当前进程的符号链接；fake 根里放一个
    /// 普通 `self/stat` 即可让测试指定 zaobot pid。
    pub fn detect(root: &ProcRoot) -> Result<Self, String> {
        let path = root.path().join("self").join("stat");
        let text = std::fs::read_to_string(&path).map_err(|e| {
            format!(
                "无法读取 {}（{e}）：无法确认面板自身与祖先进程，为安全起见拒绝进程受控动作",
                path.display()
            )
        })?;
        let zaobot_pid = text
            .find('(')
            .and_then(|open| text[..open].trim().parse::<i32>().ok())
            .ok_or_else(|| {
                format!(
                    "无法从 {} 解析面板 PID：为安全起见拒绝进程受控动作",
                    path.display()
                )
            })?;

        let mut ancestors = BTreeSet::new();
        ancestors.insert(zaobot_pid);
        let mut current = zaobot_pid;
        for _ in 0..64 {
            let Ok(stat) = read_stat_raw(root, current) else {
                break;
            };
            let ppid = stat.ppid;
            if ppid <= 0 {
                break;
            }
            if ppid == 1 {
                ancestors.insert(1);
                break;
            }
            if !ancestors.insert(ppid) {
                break;
            }
            current = ppid;
        }
        Ok(Self {
            zaobot_pid,
            ancestors,
        })
    }

    pub fn contains(&self, pid: i32) -> bool {
        pid == self.zaobot_pid || self.ancestors.contains(&pid)
    }
}

/// 保护判定结果。`reason` 只会在 `protected == true` 时出现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessProtection {
    pub protected: bool,
    pub reason: Option<String>,
}

impl ProcessProtection {
    fn allowed() -> Self {
        Self {
            protected: false,
            reason: None,
        }
    }

    fn denied(reason: impl Into<String>) -> Self {
        Self {
            protected: true,
            reason: Some(reason.into()),
        }
    }
}

fn name_is(comm: &str, names: &[&str]) -> bool {
    names.contains(&comm)
}

fn name_prefix(comm: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|prefix| comm.starts_with(prefix))
}

/// 保护名单（denylist）。名单外的普通进程允许动作；安全门槛仍是登录 +
/// 当前密码 + 保护判定 + 确认 + 审计。
///
/// 名单里全部是**硬拒绝**：不允许通过额外确认绕过。数据库与 Web 服务器
/// 中断的后果是数据损坏或站点下线，不是「再点一次确认」能承担的。
pub fn classify(
    stat: &ProcessStat,
    ctx: &ProtectionContext,
    cmdline_empty: bool,
) -> ProcessProtection {
    if stat.pid <= 1 {
        return ProcessProtection::denied(
            "PID 1 是 init/systemd：终止它会关机或让系统不可用；面板硬拒绝",
        );
    }
    if ctx.contains(stat.pid) {
        return ProcessProtection::denied(
            "面板自身或其祖先进程受保护：终止会关闭管理入口（含正在执行本次请求的进程）",
        );
    }
    if stat.flags & PF_KTHREAD != 0 || cmdline_empty {
        return ProcessProtection::denied(
            "内核线程受保护（PF_KTHREAD 或空命令行）：面板不会操作内核线程",
        );
    }

    let Some(comm) = stat.comm.as_deref() else {
        // 非 UTF-8 / 控制字符的 comm 无法核对名字，按拒绝处理。
        return ProcessProtection::denied(
            "进程名不是有效 UTF-8 或不含可显示字符：无法核对保护名单，面板拒绝",
        );
    };

    if name_prefix(comm, &["systemd", "journald", "logind"]) {
        return ProcessProtection::denied(
            "systemd/journald/logind 核心组件受保护：终止会破坏服务管理、日志或会话",
        );
    }
    if name_is(comm, &["dbus-daemon", "dbus-broker"]) || name_prefix(comm, &["dbus-"]) {
        return ProcessProtection::denied(
            "D-Bus 总线受保护：终止会让 systemctl 失去连接，面板拒绝",
        );
    }
    if comm == "ssh" || name_prefix(comm, &["sshd"]) {
        return ProcessProtection::denied("SSH 是远程入口受保护：终止可能断开当前管理连接");
    }
    if name_is(comm, &["getty", "login"])
        || name_prefix(comm, &["getty", "agetty", "console-getty", "serial-getty"])
    {
        return ProcessProtection::denied("控制台/登录进程受保护：终止会断开会话，面板拒绝");
    }
    if name_is(comm, &["dockerd", "containerd", "podman", "conmon"])
        || name_prefix(comm, &["containerd-shim", "docker-proxy", "runc", "crun"])
    {
        return ProcessProtection::denied(
            "容器运行时受保护：终止会影响所有容器与面板的容器功能；容器请用「容器」页的受控动作",
        );
    }
    if name_is(
        comm,
        &[
            "mysqld",
            "mariadbd",
            "mysqld_safe",
            "postgres",
            "postmaster",
            "redis-server",
            "mongod",
        ],
    ) {
        return ProcessProtection::denied(
            "数据库进程受保护：终止可能导致数据损坏或服务中断，面板硬拒绝",
        );
    }
    if name_is(comm, &["nginx", "apache2", "httpd", "caddy"]) {
        return ProcessProtection::denied(
            "Web 服务器受保护：终止会让站点下线；请用「服务」页的受控动作或先摘流量",
        );
    }
    if name_is(
        comm,
        &[
            "NetworkManager",
            "wpa_supplicant",
            "firewalld",
            "ufw",
            "auditd",
            "rsyslogd",
            "syslog-ng",
        ],
    ) || name_prefix(comm, &["networkd"])
    {
        return ProcessProtection::denied(
            "网络/防火墙/审计/日志进程受保护：终止可能切断连接、失去防火墙或丢失审计证据",
        );
    }

    ProcessProtection::allowed()
}

/// 发信号前的复核：comm / start_ticks / start_time 必须逐项相等。
pub fn verify_identity(stat: &ProcessStat, expected: &IdentityKey) -> Result<(), String> {
    if stat.pid != expected.pid {
        return Err(format!(
            "PID 不匹配：期望 {}，实际 {}",
            expected.pid, stat.pid
        ));
    }
    if stat.is_zombie() {
        return Err(format!("PID {} 是僵尸进程（Z），不能操作", stat.pid));
    }
    let Some(comm) = stat.comm.as_deref() else {
        return Err(format!(
            "PID {} 的进程名不是有效 UTF-8，无法核对身份",
            stat.pid
        ));
    };
    if comm != expected.comm {
        return Err(format!(
            "进程名已变化（期望 `{}`，实际 `{}`）；可能 PID 被复用，请刷新进程列表",
            expected.comm, comm
        ));
    }
    if stat.start_ticks != expected.start_ticks || stat.start_time != expected.start_time {
        return Err(format!(
            "进程启动时间已变化（期望 ticks {} / epoch {}，实际 ticks {} / epoch {}）；\
             可能 PID 被复用，请刷新进程列表",
            expected.start_ticks, expected.start_time, stat.start_ticks, stat.start_time
        ));
    }
    Ok(())
}

/// 发信号后的观察结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PostCheck {
    /// `/proc/<pid>` 消失，或 PID 已被另一个进程复用。
    Gone,
    /// 仍是僵尸（已终止，等父进程回收）。
    Zombie,
    /// 仍在运行。
    Running,
    /// 读取 `/proc` 失败但不是「不存在」：不能把未知当成已退出。
    Unknown(String),
}

/// 读一次 `/proc`，判断原进程是否还在。comm/start_ticks 任一不同都视为
/// 「原进程已退出、PID 被复用」，不会误把新进程当成目标。
///
/// 只有 `ENOENT`（`StatError::Gone`）才视为已退出；权限、解析、btime 等
/// 其它错误返回 [`PostCheck::Unknown`]，由调用方如实报告失败。
pub fn post_check(root: &ProcRoot, expected: &IdentityKey) -> PostCheck {
    let stat = match read_stat(root, expected.pid) {
        Ok(stat) => stat,
        Err(StatError::Gone) => return PostCheck::Gone,
        Err(e) => return PostCheck::Unknown(e.to_string()),
    };
    if stat.comm.as_deref() != Some(expected.comm.as_str())
        || stat.start_ticks != expected.start_ticks
        || stat.start_time != expected.start_time
    {
        return PostCheck::Gone;
    }
    if stat.is_zombie() {
        PostCheck::Zombie
    } else {
        PostCheck::Running
    }
}

/// `pidfd_open` / `pidfd_send_signal` / `setpriority` 的 errno 文案。
/// 单独提出来是为了在非 Linux 上也能测映射。
pub fn errno_message(errno: i32, stage: &str) -> String {
    let text = match errno {
        libc::EPERM => "权限不足（EPERM）：面板进程没有权限操作该进程",
        libc::EACCES => "权限不足（EACCES）：面板进程没有权限操作该进程",
        libc::ESRCH => "进程已退出（ESRCH）",
        libc::ENOSYS => "当前内核不支持 pidfd（ENOSYS，需要 Linux 5.1+）；面板不会退回裸 kill",
        libc::EINVAL => "内核拒绝了该请求（EINVAL）：参数或信号不合法",
        libc::EBADF => "pidfd 已失效（EBADF）",
        _ => return format!("{stage} 失败（errno {errno}）"),
    };
    format!("{stage}：{text}")
}

#[cfg(target_os = "linux")]
fn pidfd_error_message() -> String {
    errno_message(
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        "pidfd_open",
    )
}

#[cfg(target_os = "linux")]
fn send_signal_error_message() -> String {
    errno_message(
        std::io::Error::last_os_error().raw_os_error().unwrap_or(0),
        "pidfd_send_signal",
    )
}

#[cfg(target_os = "linux")]
fn open_pidfd(pid: i32) -> Result<libc::c_int, String> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0 as libc::c_uint) };
    if fd < 0 {
        Err(pidfd_error_message())
    } else {
        Ok(fd as libc::c_int)
    }
}

#[cfg(not(target_os = "linux"))]
fn open_pidfd(_pid: i32) -> Result<libc::c_int, String> {
    Err("进程信号动作只在 Linux 上可用（需要 pidfd）；面板不会在非 Linux 主机上退回裸 kill".into())
}

#[cfg(target_os = "linux")]
fn send_on_pidfd(fd: libc::c_int, signal: i32) -> Result<(), String> {
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd,
            signal as libc::c_int,
            std::ptr::null_mut::<libc::siginfo_t>(),
            0 as libc::c_uint,
        )
    };
    if rc < 0 {
        Err(send_signal_error_message())
    } else {
        Ok(())
    }
}

#[cfg(not(target_os = "linux"))]
fn send_on_pidfd(_fd: libc::c_int, _signal: i32) -> Result<(), String> {
    Err("进程信号动作只在 Linux 上可用（需要 pidfd）".into())
}

/// 发信号的安全路径：**pidfd_open → 复核 → pidfd_send_signal**。
///
/// pidfd 打开后 PID 已被内核固定，复核确认仍是参数里的那个进程才发信号；
/// 任何一步失败都关闭 fd 并返回错误。非 Linux 直接失败关闭，不退回 `kill(2)`。
pub fn send_signal(root: &ProcRoot, expected: &IdentityKey, signal: i32) -> Result<(), String> {
    // 第一次复核：打开 pidfd 之前再读一次（动作层已经读过一次）。
    let before = read_stat(root, expected.pid).map_err(|e| e.to_string())?;
    verify_identity(&before, expected)?;

    let fd = open_pidfd(expected.pid)?;
    let result = (|| {
        // pidfd 固定了进程身份；打开后再复核一次 /proc，防止第一次读取与
        // pidfd_open 之间发生 PID 复用。
        let after = read_stat(root, expected.pid).map_err(|e| e.to_string())?;
        verify_identity(&after, expected)?;
        send_on_pidfd(fd, signal)
    })();
    #[cfg(unix)]
    unsafe {
        libc::close(fd);
    }
    result
}

/// renice 的目标值：在当前 nice 上增加 `delta`，最多到 19。
/// 只允许降低优先级：`delta` 必须 1..=19；当前已是 19 时失败。
pub fn renice_target(current: i32, delta: i32) -> Result<i32, String> {
    if !(1..=19).contains(&delta) {
        return Err(format!("nice 增量必须是 1-19，收到 {delta}"));
    }
    if current >= 19 {
        return Err("该进程的 nice 已经是 19（最低优先级），无法继续降低".into());
    }
    Ok((current + delta).min(19))
}

/// renice 的 post-check：内核报告成功但 nice 没变时如实失败。
pub fn verify_renice_nice(after: i32, target: i32) -> Result<(), String> {
    if after != target {
        return Err(format!(
            "setpriority 返回成功，但进程 nice 仍为 {after}（期望 {target}）"
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn set_priority(pid: i32, target: i32) -> Result<(), String> {
    let rc =
        unsafe { libc::setpriority(libc::PRIO_PROCESS, pid as libc::id_t, target as libc::c_int) };
    if rc == -1 {
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        return Err(errno_message(errno, "setpriority"));
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_priority(_pid: i32, _target: i32) -> Result<(), String> {
    Err("renice 只在 Unix 主机上可用；本机没有 setpriority".into())
}

/// 调整 nice。先复核身份，再 `setpriority`，然后再读一次核对 nice。
/// 没有 pidfd：`setpriority` 的竞态窗口比信号小，但仍如实写在文档里。
pub fn renice(root: &ProcRoot, expected: &IdentityKey, delta: i32) -> Result<i32, String> {
    let before = read_stat(root, expected.pid).map_err(|e| e.to_string())?;
    verify_identity(&before, expected)?;
    let target = renice_target(before.nice, delta)?;
    set_priority(expected.pid, target)?;

    let after = read_stat(root, expected.pid).map_err(|e| e.to_string())?;
    verify_identity(&after, expected)?;
    verify_renice_nice(after.nice, target)?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root(tag: &str) -> ProcRoot {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root =
            std::env::temp_dir().join(format!("zaobot-proc-{tag}-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("stat"), "cpu 1 2 3\nbtime 1700000000\n").unwrap();
        ProcRoot::new(root)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_stat(
        root: &ProcRoot,
        pid: i32,
        comm: &str,
        state: char,
        ppid: i32,
        flags: u64,
        nice: i32,
        ticks: u64,
    ) {
        let dir = root.path().join(pid.to_string());
        fs::create_dir_all(&dir).unwrap();
        // 字段顺序与真实 stat 一致：state,ppid,...,flags,...,nice,...,starttime
        let mut fields = vec![
            state.to_string(),
            ppid.to_string(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            flags.to_string(),
        ];
        fields.extend((0..9).map(|_| "0".into()));
        fields.push(nice.to_string());
        fields.extend((0..2).map(|_| "0".into()));
        fields.push(ticks.to_string());
        fields.extend((0..20).map(|_| "0".into()));
        fs::write(
            dir.join("stat"),
            format!("{pid} ({comm}) {}\n", fields.join(" ")),
        )
        .unwrap();
    }

    fn identity(pid: i32, comm: &str, ticks: u64, start_time: u64) -> IdentityKey {
        IdentityKey {
            pid,
            comm: comm.into(),
            start_ticks: ticks,
            start_time,
        }
    }

    #[test]
    fn stat_parser_handles_comm_with_spaces_and_parens() {
        let stat = parse_stat(
            42,
            "42 (my ) app) S 1 2 3 4 5 0 0 0 0 0 0 0 0 0 0 -5 17 0 2500 0\n",
            Some(1_700_000_000),
            100,
        )
        .unwrap();
        assert_eq!(stat.pid, 42);
        assert_eq!(stat.comm.as_deref(), Some("my ) app"));
        assert_eq!(stat.state, 'S');
        assert_eq!(stat.ppid, 1);
        assert_eq!(stat.flags, 0);
        assert_eq!(stat.nice, -5);
        assert_eq!(stat.start_ticks, 2500);
        assert_eq!(stat.start_time, 1_700_000_025);
        assert!(!stat.is_zombie());
    }

    #[test]
    fn non_utf8_or_whitespace_comm_is_invalid() {
        assert_eq!(parse_comm(b"ok"), Some("ok".into()));
        assert_eq!(parse_comm(b"with space"), Some("with space".into()));
        assert_eq!(parse_comm(b" leading"), None);
        assert_eq!(parse_comm(b"trailing "), None);
        assert_eq!(parse_comm(b"a\nb"), None);
        assert_eq!(parse_comm(&[0xff, 0xfe]), None);
        assert_eq!(parse_comm(&[]), None);
        assert_eq!(parse_comm(&[b'a'; COMM_MAX + 1]), None);
    }

    #[test]
    fn stat_requires_matching_pid_and_enough_fields() {
        for (text, needle) in [
            (
                "7 (x) S 1 2 3 4 5 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0",
                "请求 PID 8",
            ),
            ("8 (x) S 1", "字段不足"),
        ] {
            let err = parse_stat(8, text, Some(1), 100).unwrap_err();
            assert!(err.to_string().contains(needle), "{err}");
        }
    }

    #[test]
    fn read_stat_requires_btime() {
        let root = temp_root("no-btime");
        fs::write(root.path().join("stat"), "cpu 1 2 3\n").unwrap();
        write_stat(&root, 1234, "worker", 'S', 1, 0, 0, 100);
        let err = read_stat(&root, 1234).unwrap_err();
        assert_eq!(err, StatError::NoBootTime);
        let _ = fs::remove_dir_all(root.path());
    }

    #[test]
    fn protection_covers_pid1_zaobot_ancestors_kthreads_and_named_services() {
        let root = temp_root("protect");
        write_stat(&root, 9000, "zaobot", 'S', 8000, 0, 0, 100);
        fs::create_dir_all(root.path().join("self")).unwrap();
        fs::write(
            root.path().join("self").join("stat"),
            "9000 (zaobot) S 8000 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 100 0 0\n",
        )
        .unwrap();
        // zaobot 的父进程 8000，祖父 7000。
        write_stat(&root, 8000, "bash", 'S', 7000, 0, 0, 100);
        write_stat(&root, 7000, "sshd", 'S', 1, 0, 0, 100);
        let ctx = ProtectionContext::detect(&root).unwrap();
        assert_eq!(ctx.zaobot_pid, 9000);
        assert!(ctx.ancestors.contains(&9000));
        assert!(ctx.ancestors.contains(&8000));
        assert!(ctx.ancestors.contains(&7000));

        let cases: &[(i32, &str, char, u64)] = &[
            (1, "systemd", 'S', 0),
            (9000, "zaobot", 'S', 0),
            (8000, "bash", 'S', 0),
            (7000, "sshd", 'S', 0),
            (2000, "kworker/0:0", 'S', PF_KTHREAD),
            (2001, "systemd-journal", 'S', 0),
            (2002, "systemd-logind", 'S', 0),
            (2003, "journald", 'S', 0),
            (2004, "logind", 'S', 0),
            (2005, "dbus-daemon", 'S', 0),
            (2006, "dbus-broker", 'S', 0),
            (2007, "sshd", 'S', 0),
            (2008, "ssh", 'S', 0),
            (2009, "getty", 'S', 0),
            (2010, "agetty", 'S', 0),
            (2011, "login", 'S', 0),
            (2012, "console-getty", 'S', 0),
            (2013, "serial-getty", 'S', 0),
            (2014, "dockerd", 'S', 0),
            (2015, "containerd", 'S', 0),
            (2016, "containerd-shim", 'S', 0),
            (2017, "podman", 'S', 0),
            (2018, "conmon", 'S', 0),
            (2019, "docker-proxy", 'S', 0),
            (2020, "runc", 'S', 0),
            (2021, "mysqld", 'S', 0),
            (2022, "mariadbd", 'S', 0),
            (2023, "mysqld_safe", 'S', 0),
            (2024, "postgres", 'S', 0),
            (2025, "postmaster", 'S', 0),
            (2026, "redis-server", 'S', 0),
            (2027, "mongod", 'S', 0),
            (2028, "nginx", 'S', 0),
            (2029, "apache2", 'S', 0),
            (2030, "httpd", 'S', 0),
            (2031, "caddy", 'S', 0),
            (2032, "NetworkManager", 'S', 0),
            (2033, "wpa_supplicant", 'S', 0),
            (2034, "firewalld", 'S', 0),
            (2035, "ufw", 'S', 0),
            (2036, "auditd", 'S', 0),
            (2037, "rsyslogd", 'S', 0),
            (2038, "syslog-ng", 'S', 0),
            // 内核把 comm 截到 15 字节：真实名字是 networkd-dispat。
            (2039, "networkd-dispat", 'S', 0),
            (2040, "networkd", 'S', 0),
            // runc 的 init 进程真实 comm 是 runc:[2:INIT]；Podman 用 crun。
            (2041, "runc:[2:INIT]", 'S', 0),
            (2042, "crun", 'S', 0),
        ];
        for (pid, comm, state, flags) in cases {
            write_stat(&root, *pid, comm, *state, 1, *flags, 0, 100);
            let stat = read_stat(&root, *pid).unwrap();
            let p = classify(&stat, &ctx, false);
            assert!(p.protected, "{pid} {comm} 应受保护");
            assert!(p.reason.is_some());
        }

        // 空 cmdline 的内核线程（即使没有 PF_KTHREAD）。
        write_stat(&root, 3000, "worker", 'S', 1, 0, 0, 100);
        let stat = read_stat(&root, 3000).unwrap();
        assert!(
            cmdline_empty(&root, 3000),
            "测试根默认没有 cmdline → 视为空"
        );
        let p = classify(&stat, &ctx, true);
        assert!(p.protected);
        assert!(p.reason.unwrap().contains("内核线程"));

        // 普通进程允许。
        write_stat(&root, 4000, "myapp", 'S', 1, 0, 0, 100);
        let stat = read_stat(&root, 4000).unwrap();
        assert!(!classify(&stat, &ctx, false).protected);
        let _ = fs::remove_dir_all(root.path());
    }

    #[test]
    fn ordinary_lookalike_names_are_not_protected() {
        let root = temp_root("lookalike");
        write_stat(&root, 9000, "zaobot", 'S', 1, 0, 0, 100);
        fs::create_dir_all(root.path().join("self")).unwrap();
        fs::write(
            root.path().join("self").join("stat"),
            "9000 (zaobot) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 100 0 0\n",
        )
        .unwrap();
        let ctx = ProtectionContext::detect(&root).unwrap();
        for (pid, comm) in [
            (5000, "ssh-keygen"),
            (5001, "docker-compose"),
            (5002, "nginx-worker"),
            (5003, "my-postgres"),
            (5004, "redis-cli"),
            (5005, "systemd-app"), // systemd-* 目前是硬保护，这里只验证普通前缀
        ] {
            write_stat(&root, pid, comm, 'S', 1, 0, 0, 100);
            let stat = read_stat(&root, pid).unwrap();
            let p = classify(&stat, &ctx, false);
            if comm.starts_with("systemd") {
                assert!(p.protected, "{comm}");
            } else {
                assert!(!p.protected, "{comm} 不该被保护名单命中");
            }
        }
        let _ = fs::remove_dir_all(root.path());
    }

    #[test]
    fn identity_verification_rejects_name_ticks_time_reuse_and_zombie() {
        let root = temp_root("identity");
        let expected = identity(1234, "worker", 500, 1_700_000_005);
        write_stat(&root, 1234, "worker", 'S', 1, 0, 0, 500);
        let stat = read_stat(&root, 1234).unwrap();
        assert_eq!(stat.start_time, 1_700_000_005);
        verify_identity(&stat, &expected).unwrap();

        for (pid_in, comm, ticks, state, needle) in [
            (1234, "other", 500, 'S', "进程名已变化"),
            (1234, "worker", 501, 'S', "启动时间已变化"),
            (1234, "worker", 500, 'Z', "僵尸"),
        ] {
            write_stat(&root, pid_in, comm, state, 1, 0, 0, ticks);
            let stat = read_stat(&root, pid_in).unwrap();
            let err = verify_identity(&stat, &expected).unwrap_err();
            assert!(err.contains(needle), "{err}");
        }

        // 读不到 → 调用方按 Gone 处理。
        assert_eq!(
            post_check(&root, &identity(9999, "gone", 1, 1)),
            PostCheck::Gone
        );
        write_stat(&root, 1234, "worker", 'S', 1, 0, 0, 500);
        assert_eq!(post_check(&root, &expected), PostCheck::Running);
        write_stat(&root, 1234, "worker", 'Z', 1, 0, 0, 500);
        assert_eq!(post_check(&root, &expected), PostCheck::Zombie);
        // PID 复用：同名但 ticks 不同 → 视为原进程已退出。
        write_stat(&root, 1234, "worker", 'S', 1, 0, 0, 777);
        assert_eq!(post_check(&root, &expected), PostCheck::Gone);

        // 非 ENOENT 的读取失败不能当成已退出：btime 缺失 → Unknown。
        fs::write(root.path().join("stat"), "cpu 1 2 3\n").unwrap();
        match post_check(&root, &expected) {
            PostCheck::Unknown(msg) => assert!(msg.contains("btime"), "{msg}"),
            other => panic!("btime 缺失应返回 Unknown，实际 {other:?}"),
        }
        let _ = fs::remove_dir_all(root.path());
    }

    #[test]
    fn protection_context_fails_closed_without_readable_self_stat() {
        let root = temp_root("ctx-missing");
        let err = ProtectionContext::detect(&root).unwrap_err();
        assert!(err.contains("self/stat"), "{err}");
        assert!(err.contains("拒绝"), "{err}");

        // 文件存在但内容解析不出 PID，也必须失败关闭。
        fs::create_dir_all(root.path().join("self")).unwrap();
        fs::write(root.path().join("self").join("stat"), "not a stat\n").unwrap();
        let err = ProtectionContext::detect(&root).unwrap_err();
        assert!(err.contains("解析面板 PID"), "{err}");
        assert!(err.contains("拒绝"), "{err}");
        let _ = fs::remove_dir_all(root.path());
    }

    #[test]
    fn renice_target_only_lowers_priority_and_caps_at_19() {
        assert_eq!(renice_target(0, 1).unwrap(), 1);
        assert_eq!(renice_target(0, 19).unwrap(), 19);
        assert_eq!(renice_target(10, 5).unwrap(), 15);
        assert_eq!(renice_target(17, 5).unwrap(), 19, "超过 19 时按 19 封顶");
        for bad in [0, -1, 20] {
            assert!(renice_target(0, bad).is_err(), "delta={bad}");
        }
        assert!(renice_target(19, 1).is_err());
        assert!(renice_target(20, 1).is_err());

        // post-check：内核说成功但 nice 没变 → 失败。
        verify_renice_nice(5, 5).unwrap();
        let err = verify_renice_nice(4, 5).unwrap_err();
        assert!(err.contains("仍为 4") && err.contains("期望 5"), "{err}");
    }

    #[test]
    fn errno_messages_cover_the_contract() {
        for (errno, needle) in [
            (libc::EPERM, "权限不足"),
            (libc::EACCES, "权限不足"),
            (libc::ESRCH, "已退出"),
            (libc::ENOSYS, "pidfd"),
            (libc::EINVAL, "EINVAL"),
            (libc::EBADF, "失效"),
        ] {
            let msg = errno_message(errno, "pidfd_open");
            assert!(msg.contains(needle), "{errno}: {msg}");
        }
        assert!(errno_message(12345, "pidfd_open").contains("12345"));
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_signal_path_fails_closed() {
        let err = open_pidfd(1234).unwrap_err();
        assert!(err.contains("只在 Linux"), "{err}");
        assert!(err.contains("不会"), "{err}");
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_renice_fails_closed() {
        let root = temp_root("renice-nonunix");
        let expected = identity(1234, "worker", 500, 1_700_000_005);
        write_stat(&root, 1234, "worker", 'S', 1, 0, 0, 500);
        let err = renice(&root, &expected, 5).unwrap_err();
        assert!(err.contains("setpriority"), "{err}");
        let _ = fs::remove_dir_all(root.path());
    }

    #[cfg(unix)]
    #[test]
    fn renice_reads_and_rewrites_nice_on_a_fake_root() {
        // setpriority 会对 fake pid 发生系统调用；用一个几乎不可能存在的
        // PID，确保它返回 ESRCH 而不是改到真实进程。
        let root = temp_root("renice-missing");
        let expected = identity(2_000_000_000, "worker", 500, 1_700_000_005);
        write_stat(&root, 2_000_000_000i32, "worker", 'S', 1, 0, 0, 500);
        let err = renice(&root, &expected, 5).unwrap_err();
        assert!(
            err.contains("ESRCH") || err.contains("权限不足") || err.contains("失败"),
            "{err}"
        );
        let _ = fs::remove_dir_all(root.path());
    }
}
