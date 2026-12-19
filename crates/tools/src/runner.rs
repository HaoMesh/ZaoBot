//! 子进程执行器。
//!
//! 抽成 trait 的理由不是「面向接口编程」，而是**测试不能碰真机**：
//! CI 上没有 docker、没有 systemd，直接跑命令会得到一堆与逻辑无关的失败。
//!
//! 执行路径有两条约束（ADR-013 §7）：
//!
//! - 固定 locale：子进程默认 `LC_ALL=C`、`LANG=C`，解析输出不随系统语言漂移
//! - 有界读取：stdout / stderr 各自只累积到上限，之后继续读、读到就丢——
//!   不读的话管道写满，子进程会阻塞在 `write` 上永远不退出

use crate::error::{ToolError, ToolResult};
use async_trait::async_trait;
use std::fmt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Default)]
pub struct CmdOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CmdOutput {
    pub fn ok(stdout: impl Into<String>) -> Self {
        Self {
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    pub fn fail(code: i32, stderr: impl Into<String>) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    pub fn success(&self) -> bool {
        self.code == 0
    }
}

/// 单次命令 stdout / stderr 各自允许累积的最大字节数。超过就截断——一个失控的
/// 日志命令足以把上下文窗口撑爆，而模型并不需要那一百万行。
const MAX_STDOUT: usize = 512 * 1024;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// 流式输出的一行来自哪个管道。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// `exec_stream` 补发出的一行。
#[derive(Debug, Clone)]
pub struct OutputLine {
    pub stream: Stream,
    pub line: String,
}

/// 一次命令的完整描述。
///
/// `Debug` 是手写的：口令会从 `stdin` 与 `env` 进来，派生 `Debug` 会把它们
/// 原样打进日志。给人看的 `display()` 同样只含程序与参数。
#[derive(Clone)]
pub struct CmdSpec {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<Vec<u8>>,
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    pub run_as: Option<String>,
    pub timeout: Duration,
    /// stdout、stderr 各自的上限。
    pub max_output: usize,
    /// 调度优先级（unix `nice` 级别）。`Some(n)` 时在真正程序前加
    /// `nice -n <n> --`；机器上没有 `nice` 时退回直接执行。
    /// 用于「后台可慢慢跑、绝不抢业务进程 CPU」的探测命令。
    pub nice: Option<i32>,
}

impl CmdSpec {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            stdin: None,
            env: Vec::new(),
            cwd: None,
            run_as: None,
            timeout: DEFAULT_TIMEOUT,
            max_output: MAX_STDOUT,
            nice: None,
        }
    }

    pub fn arg(mut self, a: impl Into<String>) -> Self {
        self.args.push(a.into());
        self
    }

    pub fn args<I, S>(mut self, it: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(it.into_iter().map(Into::into));
        self
    }

    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.env.push((k.into(), v.into()));
        self
    }

    pub fn cwd(mut self, p: impl Into<PathBuf>) -> Self {
        self.cwd = Some(p.into());
        self
    }

    pub fn run_as(mut self, user: impl Into<String>) -> Self {
        self.run_as = Some(user.into());
        self
    }

    pub fn timeout(mut self, d: Duration) -> Self {
        self.timeout = d;
        self
    }

    pub fn max_output(mut self, n: usize) -> Self {
        self.max_output = n;
        self
    }

    /// 降调度优先级运行（unix `nice -n <level>`，0..=19，越大越低）。
    pub fn nice(mut self, level: i32) -> Self {
        self.nice = Some(level.clamp(0, 19));
        self
    }

    /// 给人看的命令行：`program arg1 arg2`。
    ///
    /// **不含 stdin 的内容，不含 env 的值**——这个字符串会进预演计划、
    /// 进审计、进日志。切换用户时在包装前加上 `as <user>:` 前缀，
    /// 因为人关心的是「以 postgres 身份跑了 psql」。
    pub fn display(&self) -> String {
        let mut s = String::new();
        if let Some(user) = &self.run_as {
            s.push_str("as ");
            s.push_str(user);
            s.push_str(": ");
        }
        s.push_str(&self.program);
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }
}

impl fmt::Debug for CmdSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 只露键名，不露值；stdin 只露长度。
        let env_keys: Vec<&str> = self.env.iter().map(|(k, _)| k.as_str()).collect();
        let stdin = self.stdin.as_ref().map(|b| format!("<{} bytes>", b.len()));
        f.debug_struct("CmdSpec")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("stdin", &stdin)
            .field("env", &env_keys)
            .field("cwd", &self.cwd)
            .field("run_as", &self.run_as)
            .field("timeout", &self.timeout)
            .field("max_output", &self.max_output)
            .field("nice", &self.nice)
            .finish()
    }
}

#[async_trait]
pub trait CommandRunner: Send + Sync {
    /// 必须实现的那个方法，保持原样。
    async fn run(&self, program: &str, args: &[String], timeout: Duration)
    -> ToolResult<CmdOutput>;

    /// 默认实现：spec 里没有 stdin / env / cwd / run_as / nice 时委托给 `run`；
    /// 有任何一项就返回 `Unavailable`——悄悄丢掉 stdin 的后果是数据库客户端
    /// 挂在那里等输入，或者用空口令去连。
    async fn exec(&self, spec: CmdSpec) -> ToolResult<CmdOutput> {
        let mut unsupported = Vec::new();
        if spec.stdin.is_some() {
            unsupported.push("stdin");
        }
        if !spec.env.is_empty() {
            unsupported.push("env");
        }
        if spec.cwd.is_some() {
            unsupported.push("cwd");
        }
        if spec.run_as.is_some() {
            unsupported.push("run_as");
        }
        if spec.nice.is_some() {
            unsupported.push("nice");
        }
        if !unsupported.is_empty() {
            return Err(ToolError::Unavailable(format!(
                "这个执行器只实现了 run，不支持 CmdSpec 的 {}",
                unsupported.join(" / ")
            )));
        }
        self.run(&spec.program, &spec.args, spec.timeout).await
    }

    /// 默认实现：调 `exec`，结束后把 stdout / stderr 按行补发到 `lines`。
    async fn exec_stream(
        &self,
        spec: CmdSpec,
        lines: mpsc::Sender<OutputLine>,
    ) -> ToolResult<CmdOutput> {
        let out = self.exec(spec).await?;
        for line in out.stdout.lines() {
            let _ = lines
                .send(OutputLine {
                    stream: Stream::Stdout,
                    line: line.to_string(),
                })
                .await;
        }
        for line in out.stderr.lines() {
            let _ = lines
                .send(OutputLine {
                    stream: Stream::Stderr,
                    line: line.to_string(),
                })
                .await;
        }
        Ok(out)
    }
}

/// 真实执行。`program` 与 `args` 直接进 `execve`，没有 shell。
pub struct SystemRunner;

impl SystemRunner {
    pub fn new() -> Self {
        Self
    }
}

impl Default for SystemRunner {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CommandRunner for SystemRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> ToolResult<CmdOutput> {
        let spec = CmdSpec::new(program)
            .args(args.iter().cloned())
            .timeout(timeout);
        self.exec(spec).await
    }

    async fn exec(&self, spec: CmdSpec) -> ToolResult<CmdOutput> {
        run_spec(spec, None).await
    }

    async fn exec_stream(
        &self,
        spec: CmdSpec,
        lines: mpsc::Sender<OutputLine>,
    ) -> ToolResult<CmdOutput> {
        run_spec(spec, Some(lines)).await
    }
}

/// 用户名策略：小写字母或下划线开头，其后是小写字母、数字、下划线、连字符，
/// 总长不超过 32。也是 `runuser -u` 的安全前提。
fn valid_user_name(user: &str) -> bool {
    let b = user.as_bytes();
    if b.is_empty() || b.len() > 32 {
        return false;
    }
    if !(b[0].is_ascii_lowercase() || b[0] == b'_') {
        return false;
    }
    b[1..]
        .iter()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

#[cfg(unix)]
fn euid() -> u32 {
    // geteuid 无参数、无副作用，unsafe 仅因为它是 FFI。
    unsafe { libc::geteuid() }
}

/// 从 `/etc/passwd` 反查当前 uid 的用户名。查不到就返回 None——
/// 那种情况下宁可当成「不是当前用户」，也不要错误地直接执行。
#[cfg(unix)]
fn current_user_name() -> Option<String> {
    let uid = euid();
    let text = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in text.lines() {
        let mut it = line.split(':');
        if let (Some(name), Some(_), Some(uid_field)) = (it.next(), it.next(), it.next()) {
            if uid_field.parse::<u32>().ok() == Some(uid) {
                return Some(name.to_string());
            }
        }
    }
    None
}

fn spawn_error(program: &str, wrapped: bool, e: std::io::Error) -> ToolError {
    let spawn_program = if wrapped { "runuser" } else { program };
    if e.kind() == std::io::ErrorKind::NotFound {
        ToolError::Unavailable(format!("机器上没有 `{spawn_program}`（未安装或不在 PATH）"))
    } else {
        ToolError::Command {
            program: spawn_program.to_string(),
            reason: e.to_string(),
        }
    }
}

/// 构造要执行的进程：
/// `[runuser -u <user> --]` + `[nice -n <level> --]` + program + args，
/// 以及 cwd / 固定 locale env / stdio / 进程组。
///
/// `use_nice=false` 时忽略 `spec.nice`（`nice` 缺失时的回退路径）。
/// 第二个返回值表示是否用 `runuser` 包装——报错时用来指明真正在执行的程序名。
fn prepare_command(spec: &CmdSpec, use_nice: bool) -> ToolResult<(tokio::process::Command, bool)> {
    // nice 是 unix 概念；Windows 上没有对应物，静默忽略。
    #[cfg(unix)]
    let nice = if use_nice { spec.nice } else { None };
    #[cfg(not(unix))]
    let nice: Option<i32> = {
        let _ = use_nice;
        None
    };

    // 真正要 exec 的 argv（argv[0] 是程序）。nice 生效时 argv[0] 必须是
    // `nice` 本身，否则会把 `-n` 当成程序名去 exec。
    let mut argv: Vec<String> = Vec::with_capacity(spec.args.len() + 4);
    if let Some(level) = nice {
        argv.push("nice".to_string());
        argv.push("-n".to_string());
        argv.push(level.to_string());
        argv.push("--".to_string());
    }
    argv.push(spec.program.clone());
    argv.extend(spec.args.iter().cloned());

    let mut wrapped = false;
    let mut cmd = match &spec.run_as {
        None => {
            let mut c = tokio::process::Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
        Some(user) => {
            if !valid_user_name(user) {
                return Err(ToolError::BadArgs(format!("非法的用户名：`{user}`")));
            }
            #[cfg(unix)]
            {
                if current_user_name().as_deref() == Some(user.as_str()) {
                    let mut c = tokio::process::Command::new(&argv[0]);
                    c.args(&argv[1..]);
                    c
                } else if euid() == 0 {
                    wrapped = true;
                    let mut c = tokio::process::Command::new("runuser");
                    c.arg("-u").arg(user).arg("--").args(&argv);
                    c
                } else {
                    return Err(ToolError::Unavailable(format!(
                        "切换到用户 {user} 需要面板以 root 运行"
                    )));
                }
            }
            #[cfg(not(unix))]
            {
                return Err(ToolError::Unavailable(format!(
                    "这个平台不支持切换到用户 {user}"
                )));
            }
        }
    };

    if let Some(dir) = &spec.cwd {
        if !dir.is_dir() {
            return Err(ToolError::Command {
                program: spec.program.clone(),
                reason: format!("工作目录不存在：{}", dir.display()),
            });
        }
        cmd.current_dir(dir);
    }

    // 默认 locale 固定为 C；spec 显式给了同名变量时以 spec 为准。
    let mut envs = vec![
        ("LC_ALL".to_string(), "C".to_string()),
        ("LANG".to_string(), "C".to_string()),
    ];
    for (k, v) in &spec.env {
        if let Some(slot) = envs.iter_mut().find(|(ek, _)| ek.as_str() == k.as_str()) {
            slot.1 = v.clone();
        } else {
            envs.push((k.clone(), v.clone()));
        }
    }
    for (k, v) in &envs {
        cmd.env(k, v);
    }

    cmd.stdin(if spec.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);

    #[cfg(unix)]
    {
        // 自成一组：超时与取消都按组杀，`docker compose` 这类会 fork 的命令
        // 才不会留下孤儿。
        cmd.process_group(0);
    }

    Ok((cmd, wrapped))
}

/// 执行一条 spec。`lines` 为 Some 时边走边按行补发。
async fn run_spec(spec: CmdSpec, lines: Option<mpsc::Sender<OutputLine>>) -> ToolResult<CmdOutput> {
    let program = spec.program.clone();
    let max = spec.max_output.max(1);

    let (mut cmd, wrapped) = prepare_command(&spec, true)?;

    let child = match cmd.spawn() {
        Ok(child) => child,
        // 极简系统上可能没有 `nice`（coreutils）。这不是「程序不可用」，
        // 退回直接执行再试一次——降优先级绝不能反过来让功能整个失效。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && spec.nice.is_some() => {
            tracing::debug!("nice 不可用，退回直接执行");
            let (mut retry, wrapped) = prepare_command(&spec, false)?;
            retry
                .spawn()
                .map_err(|e| spawn_error(&program, wrapped, e))?
        }
        Err(e) => return Err(spawn_error(&program, wrapped, e)),
    };

    // 从这一刻起 child 归 guard 所有：future 被丢弃（取消）时，Drop 里同步
    // killpg，与超时路径语义一致。只有 unix 上设了 `process_group(0)`，
    // 子进程是组长，pid 即 pgid。
    #[cfg(unix)]
    let pgid = child.id();
    #[cfg(not(unix))]
    let pgid: Option<u32> = None;
    let mut guard = KillOnDrop::new(child, pgid);

    let mut stdin_pipe = guard.child_mut().stdin.take();
    let stdin_data = spec.stdin;
    let stdout = guard
        .child_mut()
        .stdout
        .take()
        .expect("stdout 已设为 piped");
    let stderr = guard
        .child_mut()
        .stderr
        .take()
        .expect("stderr 已设为 piped");

    let writer = tokio::spawn(async move {
        if let (Some(mut w), Some(data)) = (stdin_pipe.take(), stdin_data) {
            // 子进程提前退出导致的 EPIPE 不算错——以退出码为准。
            let _ = w.write_all(&data).await;
            let _ = w.shutdown().await;
        }
    });

    let out_task = tokio::spawn(pump(stdout, max, Stream::Stdout, lines.clone()));
    let err_task = tokio::spawn(pump(stderr, max, Stream::Stderr, lines));

    let status = match tokio::time::timeout(spec.timeout, guard.child_mut().wait()).await {
        Ok(Ok(status)) => {
            // 正常结束：不再杀组。命令自己留下的后台成员（例如 `daemon &`
            // 后 shell 退出）不该被这条路径误伤。
            guard.disarm();
            status
        }
        Ok(Err(e)) => {
            return Err(ToolError::Command {
                program,
                reason: e.to_string(),
            });
        }
        Err(_) => {
            guard.kill_group_now();
            let _ = guard.child_mut().wait().await;
            guard.disarm();
            return Err(ToolError::Command {
                program,
                reason: format!("超时（{}s）", spec.timeout.as_secs()),
            });
        }
    };

    let stdout_text = join_read(out_task, &program).await?;
    let stderr_text = join_read(err_task, &program).await?;
    let _ = writer.await;

    Ok(CmdOutput {
        code: status.code().unwrap_or(-1),
        stdout: stdout_text,
        stderr: stderr_text,
    })
}

async fn join_read(
    task: tokio::task::JoinHandle<std::io::Result<String>>,
    program: &str,
) -> ToolResult<String> {
    match task.await {
        Ok(Ok(text)) => Ok(text),
        Ok(Err(e)) => Err(ToolError::Command {
            program: program.to_string(),
            reason: format!("读取输出失败：{e}"),
        }),
        Err(e) => Err(ToolError::Internal(format!("输出读取任务失败：{e}"))),
    }
}

/// 子进程的所有权守卫。
///
/// 正常结束时 `disarm()`；没来得及 `disarm()` 就被丢弃，等价于超时路径：
/// `SIGKILL` 整个进程组，再对直接子进程 `start_kill()`。这样「future 被 drop」
/// （取消）也能杀掉 `docker compose up` 这类 fork 出来的孙进程，而不只是
/// tokio `kill_on_drop` 对直接子进程的那一刀。
struct KillOnDrop {
    /// 已 spawn 的子进程。Drop 里 take 出来交给后台 `wait` 回收，避免僵尸。
    child: Option<tokio::process::Child>,
    /// 子进程作为组长时的 pgid（unix 上设了 `process_group(0)`）。
    /// None 表示没有自成一组：只杀直接子进程，绝不 killpg 到别人的组。
    #[cfg_attr(not(unix), allow(dead_code))]
    pgid: Option<u32>,
    armed: bool,
}

impl KillOnDrop {
    fn new(child: tokio::process::Child, pgid: Option<u32>) -> Self {
        Self {
            child: Some(child),
            pgid,
            armed: true,
        }
    }

    fn child_mut(&mut self) -> &mut tokio::process::Child {
        // 只有 Drop 会把 child take 走；其余方法都在 guard 存活时调用。
        self.child.as_mut().expect("KillOnDrop 已释放")
    }

    /// 正常结束：Drop 时不再杀。
    fn disarm(&mut self) {
        self.armed = false;
    }

    /// 同步触发杀组（超时路径复用，回收交给调用方的 `wait()`）。
    fn kill_group_now(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // SAFETY: 纯 FFI；pgid 来自刚 spawn 且 `process_group(0)` 的子进程。
            unsafe {
                libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = child.start_kill();
    }
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(mut child) = self.child.take() else {
            return;
        };
        #[cfg(unix)]
        if let Some(pgid) = self.pgid {
            // SAFETY: 纯 FFI；pgid 是 spawn 时由子进程自己成为组长的进程组。
            // killpg 失败（组已消失）不影响后面的 start_kill。
            unsafe {
                libc::killpg(pgid as libc::pid_t, libc::SIGKILL);
            }
        }
        let _ = child.start_kill();
        // Drop 里不能 await：killpg 已把整组（含孙进程）干掉，直接子进程交给
        // 运行时后台 `wait` 回收，不留僵尸、也不阻塞取消路径。
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = child.wait().await;
            });
        }
        // 没有运行时会话时（理论上不会发生：future 总由运行时驱动）child 直接
        // 被 drop，tokio 的 `kill_on_drop` 与孤儿队列仍会兜底。
    }
}

/// 读一个管道，累积到 `max` 字节为止；**之后继续读并丢弃**。
///
/// 到上限就不读的话，管道写满，子进程会阻塞在 `write` 上永远不退出。
async fn pump<R>(
    mut r: R,
    max: usize,
    stream: Stream,
    tx: Option<mpsc::Sender<OutputLine>>,
) -> std::io::Result<String>
where
    R: AsyncRead + Unpin,
{
    let mut kept: Vec<u8> = Vec::new();
    let mut total = 0usize;
    let mut pending: Vec<u8> = Vec::new();
    let mut skip_lf = false;
    let mut chunk = vec![0u8; 8192];

    loop {
        let n = r.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        total += n;

        // 只保留前 max 字节；其余照读不误、照丢不误。
        if kept.len() < max {
            let room = max - kept.len();
            let take = room.min(n);
            kept.extend_from_slice(&chunk[..take]);
        }

        if let Some(tx) = &tx {
            pending.extend_from_slice(&chunk[..n]);
            drain_lines(&mut pending, tx, stream, &mut skip_lf).await;
        }
    }

    if let Some(tx) = &tx {
        if !pending.is_empty() {
            let line = String::from_utf8_lossy(&pending).into_owned();
            let _ = tx.send(OutputLine { stream, line }).await;
        }
    }

    Ok(render(kept, total, max))
}

/// 一行上限：超过就切开，避免没有换行的进度条把内存吃光。
const STREAM_LINE_MAX: usize = 8 * 1024;

/// 从 pending 里切出完整行并发送。`\n` 与 `\r` 都算行结束（进度条用 `\r` 刷新），
/// CRLF 只算一次。发送失败（前端断线）不终止命令，只是不再发。
async fn drain_lines(
    pending: &mut Vec<u8>,
    tx: &mpsc::Sender<OutputLine>,
    stream: Stream,
    skip_lf: &mut bool,
) {
    let mut start = 0usize;
    while start < pending.len() {
        if *skip_lf {
            *skip_lf = false;
            if pending[start] == b'\n' {
                start += 1;
                continue;
            }
        }

        let mut end: Option<(usize, u8)> = None;
        let mut i = start;
        while i < pending.len() {
            let b = pending[i];
            if b == b'\n' || b == b'\r' {
                end = Some((i, b));
                break;
            }
            if i - start + 1 >= STREAM_LINE_MAX {
                end = Some((i + 1, 0));
                break;
            }
            i += 1;
        }

        let Some((idx, sep)) = end else {
            break; // 剩下的半行留给下一个 chunk
        };

        let line = String::from_utf8_lossy(&pending[start..idx]).into_owned();
        let _ = tx.send(OutputLine { stream, line }).await;
        if sep == b'\r' {
            *skip_lf = true;
        }
        start = idx + 1;
    }
    pending.drain(..start);
}

/// 把有界的字节变成字符串；被截断时补一行提示，截断点退到 UTF-8 边界。
fn render(bytes: Vec<u8>, total: usize, max: usize) -> String {
    let text = String::from_utf8_lossy(&bytes).into_owned();
    if total <= max {
        return text;
    }
    let mut end = text.len().min(max);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…（输出被截断，原始 {} 字节）", &text[..end], total)
}

/// 测试替身。按程序名匹配预设结果，并记录被调用的命令，便于断言
/// 「Agent 到底有没有按我们以为的方式调工具」。
///
/// 新增两种桩：按参数前缀匹配（补「docker inspect 与 docker restart
/// 拿到同一个桩」的盲区）与按顺序吐结果。整程序桩仍然保留。
#[derive(Default)]
pub struct MockRunner {
    script: Mutex<Vec<(String, CmdOutput)>>,
    arg_script: Mutex<Vec<(String, Vec<String>, CmdOutput)>>,
    seq_script: Mutex<Vec<SeqStub>>,
    calls: Mutex<Vec<String>>,
    specs: Mutex<Vec<CmdSpec>>,
}

struct SeqStub {
    program: String,
    outs: Vec<CmdOutput>,
    idx: usize,
}

impl MockRunner {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stub(self, program: &str, out: CmdOutput) -> Self {
        self.script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((program.to_string(), out));
        self
    }

    pub fn stub_ok(self, program: &str, stdout: &str) -> Self {
        self.stub(program, CmdOutput::ok(stdout))
    }

    /// 按参数前缀匹配。`stub_args("docker", &["inspect"], out)` 只命中
    /// `docker inspect …`。同一程序既有前缀桩又有整程序桩时，最长前缀优先。
    pub fn stub_args(self, program: &str, prefix: &[&str], out: CmdOutput) -> Self {
        self.arg_script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                program.to_string(),
                prefix.iter().map(|s| s.to_string()).collect(),
                out,
            ));
        self
    }

    /// 按顺序吐结果，用完后重复最后一个。
    /// 用于「第一次查是 inactive，第二次是 active」。
    pub fn stub_seq(self, program: &str, outs: Vec<CmdOutput>) -> Self {
        self.seq_script
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(SeqStub {
                program: program.to_string(),
                outs,
                idx: 0,
            });
        self
    }

    /// 记录形如 `systemctl show nginx --no-pager` 的完整调用串。
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 完整记录，含 stdin / env / cwd / run_as。
    pub fn specs(&self) -> Vec<CmdSpec> {
        self.specs.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn resolve(&self, program: &str, args: &[String]) -> ToolResult<CmdOutput> {
        // 顺序桩优先：它就是为「同一程序连续调用要不同结果」准备的。
        {
            let mut seqs = self.seq_script.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = seqs.iter_mut().find(|s| s.program == program) {
                if !s.outs.is_empty() {
                    let idx = s.idx.min(s.outs.len() - 1);
                    let out = s.outs[idx].clone();
                    if s.idx + 1 < s.outs.len() {
                        s.idx += 1;
                    }
                    return Ok(out);
                }
            }
        }

        // 最长匹配前缀胜出。
        let best = {
            let stubs = self.arg_script.lock().unwrap_or_else(|e| e.into_inner());
            stubs
                .iter()
                .filter(|(p, prefix, _)| {
                    p.as_str() == program
                        && args.len() >= prefix.len()
                        && args[..prefix.len()] == prefix[..]
                })
                .max_by_key(|(_, prefix, _)| prefix.len())
                .map(|(_, _, out)| out.clone())
        };
        if let Some(out) = best {
            return Ok(out);
        }

        let script = self.script.lock().unwrap_or_else(|e| e.into_inner());
        script
            .iter()
            .find(|(p, _)| p == program)
            .map(|(_, out)| out.clone())
            .ok_or_else(|| ToolError::Unavailable(format!("测试未给 `{program}` 打桩")))
    }
}

fn call_string(program: &str, args: &[String]) -> String {
    format!("{program} {}", args.join(" "))
}

#[async_trait]
impl CommandRunner for MockRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        _timeout: Duration,
    ) -> ToolResult<CmdOutput> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(call_string(program, args));
        self.resolve(program, args)
    }

    async fn exec(&self, spec: CmdSpec) -> ToolResult<CmdOutput> {
        self.calls
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(call_string(&spec.program, &spec.args));
        self.specs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(spec.clone());
        self.resolve(&spec.program, &spec.args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    // ── 纯函数 ─────────────────────────────────────────────────────────

    #[test]
    fn clip_keeps_utf8_boundary() {
        let s = "中".repeat(MAX_STDOUT);
        let out = render(s.as_bytes().to_vec(), s.len(), MAX_STDOUT);
        assert!(out.len() < s.len() + 100);
        // 能作为 &str 使用且仍以完整的「中」开头，就说明没切坏
        assert!(out.starts_with('中'));
        assert!(!out.contains('\u{FFFD}'));
    }

    #[test]
    fn display_hides_stdin_and_env_values() {
        let spec = CmdSpec::new("psql")
            .arg("-U")
            .arg("app")
            .stdin("hunter2\n")
            .env("PGPASSWORD", "hunter2");
        let d = spec.display();
        assert!(d.starts_with("psql -U app"), "实际：{d}");
        assert!(!d.contains("hunter2"), "display 泄露了口令：{d}");
        assert!(!d.contains("PGPASSWORD"), "display 不该带 env：{d}");
    }

    #[test]
    fn debug_hides_stdin_and_env_values() {
        let spec = CmdSpec::new("psql")
            .stdin("hunter2\n")
            .env("PGPASSWORD", "hunter2");
        let dbg = format!("{spec:?}");
        assert!(!dbg.contains("hunter2"), "Debug 泄露了口令：{dbg}");
        assert!(dbg.contains("PGPASSWORD"), "Debug 该留键名：{dbg}");
        assert!(dbg.contains("bytes"), "stdin 应显示为字节数：{dbg}");
    }

    #[test]
    fn display_prefixes_run_as() {
        let spec = CmdSpec::new("psql")
            .arg("-c")
            .arg("select 1")
            .run_as("postgres");
        assert_eq!(spec.display(), "as postgres: psql -c select 1");
    }

    // ── 默认 trait 实现 ────────────────────────────────────────────────

    /// 只实现 `run` 的执行器：别的 crate 里的测试替身就是这种形态。
    struct RunOnly;

    #[async_trait]
    impl CommandRunner for RunOnly {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> ToolResult<CmdOutput> {
            Ok(CmdOutput::ok(format!("ran {program} {}", args.join(" "))))
        }
    }

    #[tokio::test]
    async fn default_exec_rejects_extended_spec() {
        let err = RunOnly
            .exec(CmdSpec::new("psql").stdin("secret"))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
        assert!(err.to_string().contains("stdin"), "{err}");
    }

    #[tokio::test]
    async fn default_exec_delegates_plain_spec() {
        let out = RunOnly.exec(CmdSpec::new("true").arg("x")).await.unwrap();
        assert_eq!(out.stdout, "ran true x");
    }

    #[test]
    fn prepare_command_prefixes_nice_argv() {
        let spec = CmdSpec::new("sh").args(["-c", "true"]).nice(19);
        let (cmd, _) = prepare_command(&spec, true).expect("prepare");
        let std_cmd = cmd.as_std();
        assert_eq!(std_cmd.get_program(), "nice");
        let args: Vec<String> = std_cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-n", "19", "--", "sh", "-c", "true"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn system_runner_applies_nice_to_child() {
        let out = SystemRunner
            .exec(CmdSpec::new("sh").args(["-c", "ps -o ni= -p $$"]).nice(19))
            .await
            .expect("sh 应当可执行");
        assert_eq!(out.stdout.trim(), "19", "子进程必须以 nice 19 运行");
    }

    // ── MockRunner ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn mock_reports_missing_stub() {
        let r = MockRunner::new();
        let err = r
            .run("nope", &[], Duration::from_secs(1))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
    }

    #[tokio::test]
    async fn mock_records_calls() {
        let r = MockRunner::new().stub_ok("systemctl", "ActiveState=active");
        let out = r
            .run(
                "systemctl",
                &["show".into(), "nginx".into()],
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert!(out.success());
        assert_eq!(r.calls(), vec!["systemctl show nginx"]);
    }

    #[tokio::test]
    async fn stub_args_prefers_longest_prefix() {
        let r = MockRunner::new()
            .stub_ok("docker", "whole-program")
            .stub_args("docker", &["inspect"], CmdOutput::ok("inspect"))
            .stub_args(
                "docker",
                &["inspect", "--format"],
                CmdOutput::ok("inspect-format"),
            );

        let a = r
            .run(
                "docker",
                &["inspect".into(), "--format".into(), "x".into()],
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert_eq!(a.stdout, "inspect-format");

        let b = r
            .run(
                "docker",
                &["inspect".into(), "abc".into()],
                Duration::from_secs(1),
            )
            .await
            .unwrap();
        assert_eq!(b.stdout, "inspect");

        let c = r
            .run("docker", &["ps".into()], Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(c.stdout, "whole-program");
    }

    #[tokio::test]
    async fn stub_seq_repeats_last() {
        let r = MockRunner::new().stub_seq(
            "systemctl",
            vec![CmdOutput::ok("inactive\n"), CmdOutput::ok("active\n")],
        );
        for expected in ["inactive\n", "active\n", "active\n"] {
            let out = r
                .run("systemctl", &["is-active".into()], Duration::from_secs(1))
                .await
                .unwrap();
            assert_eq!(out.stdout, expected);
        }
    }

    #[tokio::test]
    async fn specs_record_full_spec() {
        let r = MockRunner::new().stub_ok("cat", "ok");
        r.exec(
            CmdSpec::new("cat")
                .stdin("secret")
                .env("FOO", "bar")
                .cwd("/tmp")
                .run_as("postgres"),
        )
        .await
        .unwrap();

        let specs = r.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].stdin.as_deref(), Some(&b"secret"[..]));
        assert_eq!(specs[0].env, vec![("FOO".to_string(), "bar".to_string())]);
        assert_eq!(specs[0].cwd.as_deref(), Some(std::path::Path::new("/tmp")));
        assert_eq!(specs[0].run_as.as_deref(), Some("postgres"));
        assert_eq!(r.calls(), vec!["cat "]);
    }

    // ── 真实进程（只碰 coreutils）─────────────────────────────────────

    #[cfg(unix)]
    fn os_runner() -> SystemRunner {
        SystemRunner::new()
    }

    #[cfg(unix)]
    fn unique_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p =
            std::env::temp_dir().join(format!("zaobot-runner-{tag}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stdin_is_sent_to_child() {
        let out = os_runner()
            .exec(CmdSpec::new("cat").stdin("你好\n"))
            .await
            .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout, "你好\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_stdin_reads_eof_instead_of_hanging() {
        let start = Instant::now();
        let out = os_runner()
            .exec(CmdSpec::new("cat").timeout(Duration::from_secs(2)))
            .await
            .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout, "");
        assert!(start.elapsed() < Duration::from_secs(1), "cat 不该等输入");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn early_exit_with_big_stdin_is_not_an_error() {
        let out = os_runner()
            .exec(CmdSpec::new("true").stdin(vec![b'x'; 1024 * 1024]))
            .await
            .unwrap();
        assert!(out.success(), "EPIPE 不该改变退出码：{out:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn env_reaches_child() {
        let out = os_runner()
            .exec(CmdSpec::new("env").env("FOO", "bar"))
            .await
            .unwrap();
        assert!(out.success());
        assert!(
            out.stdout.lines().any(|l| l == "FOO=bar"),
            "环境变量没传到：{}",
            out.stdout
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn default_locale_is_c() {
        let out = os_runner().exec(CmdSpec::new("env")).await.unwrap();
        let lines: Vec<&str> = out.stdout.lines().collect();
        assert!(lines.contains(&"LC_ALL=C"), "{lines:?}");
        assert!(lines.contains(&"LANG=C"), "{lines:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spec_can_override_locale() {
        let out = os_runner()
            .exec(CmdSpec::new("env").env("LC_ALL", "en_US.UTF-8"))
            .await
            .unwrap();
        assert!(
            out.stdout.lines().any(|l| l == "LC_ALL=en_US.UTF-8"),
            "{}",
            out.stdout
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cwd_is_honored() {
        let dir = unique_dir("cwd");
        let out = os_runner()
            .exec(CmdSpec::new("pwd").cwd(&dir))
            .await
            .unwrap();
        let expected = dir.canonicalize().unwrap();
        assert_eq!(out.stdout.trim(), expected.to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_cwd_names_the_directory() {
        let dir = std::env::temp_dir().join("zaobot-runner-no-such-dir-xyz");
        let err = os_runner()
            .exec(CmdSpec::new("pwd").cwd(&dir))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "command_failed");
        assert!(
            err.to_string().contains("zaobot-runner-no-such-dir-xyz"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_returns_promptly() {
        let start = Instant::now();
        let err = os_runner()
            .exec(
                CmdSpec::new("sleep")
                    .arg("30")
                    .timeout(Duration::from_millis(200)),
            )
            .await
            .unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2), "超时没有及时返回");
        assert_eq!(err.kind(), "command_failed");
        assert!(err.to_string().contains("超时"), "{err}");
    }

    #[cfg(all(unix, target_os = "linux"))]
    fn pids_with_marker(marker: &str) -> Vec<i32> {
        pids_with_markers(&[marker])
    }

    /// 在 `/proc/*/cmdline` 里找任一标记。僵尸进程的 cmdline 为空，
    /// 所以这里看不见的进程既可能是已退出、也可能是已成僵尸但尚未回收。
    #[cfg(all(unix, target_os = "linux"))]
    fn pids_with_markers(markers: &[&str]) -> Vec<i32> {
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return found;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<i32>().ok()) else {
                continue;
            };
            let Ok(raw) = std::fs::read(entry.path().join("cmdline")) else {
                continue;
            };
            if markers.iter().any(|marker| {
                let needle = marker.as_bytes();
                raw.windows(needle.len()).any(|w| w == needle)
            }) {
                found.push(pid);
            }
        }
        found
    }

    #[cfg(all(unix, target_os = "linux"))]
    async fn wait_until(mut cond: impl FnMut() -> bool, within: Duration) -> bool {
        let start = Instant::now();
        loop {
            if cond() {
                return true;
            }
            if start.elapsed() >= within {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// 轮询到标记全部消失，或超时后返回剩下的 pid（空 = 都死了）。
    #[cfg(all(unix, target_os = "linux"))]
    async fn wait_gone(markers: &[&str], within: Duration) -> Vec<i32> {
        let _ = wait_until(|| pids_with_markers(markers).is_empty(), within).await;
        pids_with_markers(markers)
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn timeout_kills_the_whole_process_group() {
        // 唯一标记同时出现在 timeout 与 sleep 的 cmdline 里。
        const MARKER: &str = "31.4159";

        let seen = tokio::spawn(async {
            let mut max = 0usize;
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(800) {
                max = max.max(pids_with_marker(MARKER).len());
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            max
        });

        let err = os_runner()
            .exec(
                CmdSpec::new("timeout")
                    .arg("30")
                    .arg("sleep")
                    .arg(MARKER)
                    .timeout(Duration::from_millis(200)),
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "command_failed");

        let max_seen = seen.await.unwrap();
        assert!(max_seen >= 2, "没观察到父/子两个进程（max={max_seen}）");

        let mut remaining = pids_with_marker(MARKER);
        for _ in 0..100 {
            if remaining.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
            remaining = pids_with_marker(MARKER);
        }
        assert!(remaining.is_empty(), "超时后仍有进程存活：{remaining:?}");
    }

    // ── M12-05b 取消也杀组 ──────────────────────────────────────────────

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn cancelling_the_future_kills_the_whole_process_group() {
        // 两个唯一标记：shell 是直接子进程，两个 sleep 是它 fork 的孙进程。
        // 只杀直接子进程的老行为会让两个 sleep 继续活 2718 秒。
        const A: &str = "2718.28";
        const B: &str = "2718.29";

        let spec = CmdSpec::new("sh")
            .arg("-c")
            .arg(format!("sleep {A} & sleep {B}"))
            .timeout(Duration::from_secs(60));
        let task = tokio::spawn(run_spec(spec, None));

        // 先确认 shell 与两个孙进程都起来了，再取消；否则可能还没 fork。
        assert!(
            wait_until(
                || pids_with_markers(&[A, B]).len() >= 3,
                Duration::from_secs(2)
            )
            .await,
            "没观察到 shell + 两个孙进程：{:?}",
            pids_with_markers(&[A, B])
        );

        // 等价于 engine 三路 select 里取消赢了：丢弃 run_spec 的 future。
        task.abort();
        let _ = task.await;

        let remaining = wait_gone(&[A, B], Duration::from_millis(500)).await;
        assert!(
            remaining.is_empty(),
            "取消 500ms 后仍有进程存活：{remaining:?}"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn timeout_still_kills_shell_grandchildren() {
        // 超时路径回归：直接子进程是 shell，构造与取消用例相同的孙进程形态。
        const A: &str = "3141.59";
        const B: &str = "3141.60";

        let seen = tokio::spawn(async {
            wait_until(
                || pids_with_markers(&[A, B]).len() >= 3,
                Duration::from_millis(900),
            )
            .await
        });

        let err = os_runner()
            .exec(
                CmdSpec::new("sh")
                    .arg("-c")
                    .arg(format!("sleep {A} & sleep {B}"))
                    .timeout(Duration::from_secs(1)),
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "command_failed");
        assert!(err.to_string().contains("超时"), "{err}");
        assert!(seen.await.unwrap(), "超时前没观察到 shell + 孙进程");

        let remaining = wait_gone(&[A, B], Duration::from_millis(500)).await;
        assert!(remaining.is_empty(), "超时后仍有孙进程存活：{remaining:?}");
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn normal_exit_does_not_kill_group_members() {
        // 正常结束 → disarm，不杀组。shell 留下的后台成员应当还活着，
        // 输出重定向到 /dev/null，免得它继承管道把 pump 卡住。
        const MARKER: &str = "1618.03";

        let out = os_runner()
            .exec(
                CmdSpec::new("sh")
                    .arg("-c")
                    .arg(format!("sleep {MARKER} >/dev/null 2>&1 & echo done")),
            )
            .await
            .unwrap();
        assert!(out.success(), "退出码：{}", out.code);
        assert_eq!(out.stdout.trim(), "done");

        assert!(
            wait_until(
                || !pids_with_marker(MARKER).is_empty(),
                Duration::from_millis(500)
            )
            .await,
            "正常退出后后台孙进程不该被杀"
        );

        // 清理，别把 1618 秒的 sleep 留给后面的用例。
        for pid in pids_with_marker(MARKER) {
            // SAFETY: 纯 FFI；pid 来自本测试自己创建的进程。
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
        }
        let _ = wait_gone(&[MARKER], Duration::from_secs(1)).await;
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn run_as_current_user_cancel_kills_the_whole_group() {
        // run_as 走「当前用户直接执行」分支（非 root 也能跑）：process_group(0)
        // 仍设在直接子进程上，取消时孙进程一样死。
        let Some(me) = current_user_name() else {
            return; // 拿不到当前用户名时不做断言
        };
        const A: &str = "2236.07";
        const B: &str = "2236.08";

        let spec = CmdSpec::new("sh")
            .arg("-c")
            .arg(format!("sleep {A} & sleep {B}"))
            .run_as(&me)
            .timeout(Duration::from_secs(60));
        let task = tokio::spawn(run_spec(spec, None));
        assert!(
            wait_until(
                || pids_with_markers(&[A, B]).len() >= 3,
                Duration::from_secs(2)
            )
            .await,
            "没观察到 run_as 的 shell + 孙进程"
        );

        task.abort();
        let _ = task.await;
        let remaining = wait_gone(&[A, B], Duration::from_millis(500)).await;
        assert!(
            remaining.is_empty(),
            "run_as 取消 500ms 后仍有进程存活：{remaining:?}"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn run_as_runuser_wrapper_cancel_kills_the_whole_group() {
        // runuser 包装需要 root。测试机以普通用户跑时整条分支不可达，跳过；
        // 以 root 跑时下面真正验证「process_group(0) 在 runuser 上，孙进程
        // 仍在同一组」。
        if euid() != 0 {
            eprintln!("跳过：runuser 包装路径需要 root");
            return;
        }
        let nobody = std::fs::read_to_string("/etc/passwd")
            .map(|s| s.lines().any(|l| l.starts_with("nobody:")))
            .unwrap_or(false);
        if !nobody
            || std::process::Command::new("runuser")
                .arg("--version")
                .output()
                .is_err()
        {
            eprintln!("跳过：没有 nobody 用户或 runuser 不在 PATH");
            return;
        }

        const A: &str = "1732.05";
        const B: &str = "1732.06";
        let spec = CmdSpec::new("sh")
            .arg("-c")
            .arg(format!("sleep {A} & sleep {B}"))
            .run_as("nobody")
            .timeout(Duration::from_secs(60));
        let task = tokio::spawn(run_spec(spec, None));
        assert!(
            wait_until(
                || pids_with_markers(&[A, B]).len() >= 3,
                Duration::from_secs(2)
            )
            .await,
            "没观察到 runuser 包装下的 shell + 孙进程"
        );

        task.abort();
        let _ = task.await;
        let remaining = wait_gone(&[A, B], Duration::from_millis(500)).await;
        assert!(
            remaining.is_empty(),
            "runuser 包装取消 500ms 后仍有进程存活：{remaining:?}"
        );
    }

    #[cfg(all(unix, target_os = "linux"))]
    #[tokio::test]
    async fn guard_without_process_group_kills_only_the_direct_child() {
        // 向后兼容：没有 `process_group(0)` 的 spec（pgid = None）Drop 时
        // 只 start_kill 直接子进程，绝不 killpg——否则会误杀调用方的整个组
        // （测试进程自己就在那个组里，跑不到下一行就是失败了）。
        const MARKER: &str = "2718.31";

        let mut cmd = tokio::process::Command::new("sleep");
        cmd.arg(MARKER).kill_on_drop(true);
        let child = cmd.spawn().unwrap();
        let pid = child.id().expect("刚 spawn 的子进程应当有 pid") as i32;
        let guard = KillOnDrop::new(child, None);
        assert!(
            wait_until(
                || pids_with_marker(MARKER).contains(&pid),
                Duration::from_millis(500)
            )
            .await,
            "没观察到直接子进程 {pid}"
        );

        drop(guard);

        let remaining = wait_gone(&[MARKER], Duration::from_millis(500)).await;
        assert!(remaining.is_empty(), "直接子进程没被杀：{remaining:?}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_is_bounded_but_child_finishes() {
        let cap = 64 * 1024;
        let out = os_runner()
            .exec(CmdSpec::new("seq").arg("1").arg("400000").max_output(cap))
            .await
            .unwrap();
        assert!(out.success(), "退出码：{}", out.code);
        assert!(
            out.stdout.len() <= cap + 128,
            "stdout 没被限住：{} 字节",
            out.stdout.len()
        );
        assert!(out.stdout.contains("输出被截断"), "缺少截断提示");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stderr_is_bounded_too() {
        let cap = 64 * 1024;
        let mut spec = CmdSpec::new("stat").max_output(cap);
        for i in 0..3000 {
            spec = spec.arg(format!("/tmp/zaobot-runner-missing-{i}"));
        }
        let out = os_runner().exec(spec).await.unwrap();
        assert!(!out.success(), "stat 对不存在的路径应当失败");
        assert!(
            out.stderr.len() <= cap + 128,
            "stderr 没被限住：{} 字节",
            out.stderr.len()
        );
        assert!(out.stderr.contains("输出被截断"), "缺少截断提示");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn missing_program_is_unavailable() {
        let err = os_runner()
            .exec(CmdSpec::new("definitely-not-a-real-command-xyz"))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable");
    }

    #[cfg(unix)]
    async fn collect_lines(spec: CmdSpec) -> Vec<OutputLine> {
        let (tx, mut rx) = mpsc::channel(32);
        let out = os_runner().exec_stream(spec, tx).await.unwrap();
        assert!(out.success());
        let mut got = Vec::new();
        while let Some(line) = rx.recv().await {
            got.push(line);
        }
        got
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_splits_on_newline() {
        let lines = collect_lines(CmdSpec::new("printf").arg("a\nb\n")).await;
        let text: Vec<&str> = lines.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(text, vec!["a", "b"]);
        assert!(lines.iter().all(|l| l.stream == Stream::Stdout));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stream_treats_carriage_return_as_line_end() {
        let lines = collect_lines(CmdSpec::new("printf").arg("a\rb\n")).await;
        let text: Vec<&str> = lines.iter().map(|l| l.line.as_str()).collect();
        assert_eq!(text, vec!["a", "b"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropped_receiver_does_not_stop_the_command() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let out = os_runner()
            .exec_stream(CmdSpec::new("printf").arg("a\nb\n"), tx)
            .await
            .unwrap();
        assert!(out.success());
        assert_eq!(out.stdout, "a\nb\n");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_as_rejects_invalid_user_before_spawning() {
        let err = os_runner()
            .exec(CmdSpec::new("definitely-not-a-real-command-xyz").run_as("bad user!"))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "bad_args", "非法用户名必须先于启动失败");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_as_current_user_runs_directly() {
        let Some(me) = current_user_name() else {
            return; // 拿不到当前用户名时不做断言
        };
        let out = os_runner()
            .exec(CmdSpec::new("true").run_as(&me))
            .await
            .unwrap();
        assert!(out.success());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_as_other_user_without_root_is_unavailable() {
        if euid() == 0 {
            return; // 以 root 跑测试时这条不适用
        }
        let me = current_user_name();
        let target = if me.as_deref() == Some("nobody") {
            "daemon"
        } else {
            "nobody"
        };
        let err = os_runner()
            .exec(CmdSpec::new("true").run_as(target))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), "unavailable", "{err}");
    }
}
