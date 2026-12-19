//! Cloud computer supervision (ADR-069 P1/P2).
//!
//! The supervisor owns the lifecycle persisted in `computers`: it allocates
//! loopback ports / X displays, creates the automatic MCP connector, drives the
//! runtime and keeps connector state in sync. Every external command is an
//! argv array; nothing here goes through a shell.
//!
//! [`RuntimeRouter`] dispatches on `computers.runtime`:
//!
//! - [`ProcessRuntime`] (P1): a hardened `systemd-run` unit running the worker
//!   directly as `zao-computer`.
//! - [`PodmanRuntime`] (P2): the same worker inside a rootless Podman container
//!   started through `systemd-run --uid/--gid zao-box`, with a read-only root
//!   filesystem, tmpfs mounts, no host mounts/sockets and loopback-only
//!   published ports.
//!
//! Tests inject [`testing::FakeRuntime`] instead, so no systemd or network is
//! touched. Health polling lives behind [`HealthProbe`].

use crate::mcp_client::{self, McpAuth};
use async_trait::async_trait;
use rand::Rng;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use zaobot_core::db::ComputerRow;
use zaobot_core::{CoreError, Db, MasterKey};

/// Defaults from ADR-069 §7: 1 GiB / 1 CPU per computer when the request omits
/// the limits. Stored explicitly so the UI can show what is enforced.
pub const DEFAULT_MEMORY_MB: i64 = 1024;
pub const DEFAULT_CPUS: f64 = 1.0;

/// Idle auto-stop after 30 minutes of inactivity (ADR-069 §4).
/// `ZAOBOT_COMPUTER_IDLE_SECS=0` disables auto-stop.
pub const DEFAULT_IDLE_SECS: i64 = 1800;
/// A `starting` row older than this never reached `running`; the start path
/// itself only waits 20 seconds for the worker, so this is a stuck attempt.
pub const STARTING_STUCK_SECS: i64 = 300;
pub const REAPER_INTERVAL_SECS: u64 = 60;
pub const REAPER_FIRST_DELAY_SECS: u64 = 30;

/// Auto-created computers belong to one conversation. The title is cleaned
/// (no control characters) and the full name is capped at the DB's 60 chars.
pub const SESSION_COMPUTER_NAME_PREFIX: &str = "对话 · ";
pub const SESSION_COMPUTER_NAME_MAX: usize = 60;
/// Do not let a slow MCP discovery hold the chat request indefinitely. A
/// failure/timeout only marks the connector and never blocks the model loop.
pub const SESSION_DISCOVERY_TIMEOUT_SECS: u64 = 10;

/// Runtime stored in `computers.runtime` (ADR-069 P2). Both runtimes share the
/// same unit name (`zao-computer-{id}`), so stop/is_active take the kind
/// explicitly; the concrete implementations ignore it and only the
/// [`RuntimeRouter`] dispatches on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeKind {
    Process,
    Podman,
}

impl RuntimeKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "process" => Some(Self::Process),
            "podman" => Some(Self::Podman),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Process => "process",
            Self::Podman => "podman",
        }
    }
}

impl std::fmt::Display for RuntimeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Everything the runtime needs to launch one computer. Secrets live only in
/// process memory and the 0600 env file; they never appear in errors.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputerSpec {
    pub id: String,
    pub runtime: RuntimeKind,
    pub display: String,
    pub mcp_port: u16,
    pub vnc_port: u16,
    pub rfb_port: u16,
    pub allowed_hosts: String,
    pub memory_mb: i64,
    pub cpus: f64,
    pub token: String,
    pub vnc_password: String,
}

/// Runtime failure split matters to the UI: `Unavailable` means the host is
/// not configured yet (user / worker / node missing) and carries an operator
/// hint; `Failed` is a start attempt that went wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    Unavailable(String),
    Failed(String),
}

impl RuntimeError {
    /// Fixed, credential-free text safe for `last_error` and API responses.
    pub fn safe_message(&self) -> String {
        match self {
            Self::Unavailable(message) | Self::Failed(message) => message.clone(),
        }
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.safe_message())
    }
}

impl std::error::Error for RuntimeError {}

#[async_trait]
pub trait ComputerRuntime: Send + Sync {
    /// Launch one computer. Must return only after the MCP endpoint is healthy.
    async fn start(&self, spec: &ComputerSpec) -> Result<(), RuntimeError>;
    /// Stop one computer and clean up its container/env/run directory. The
    /// concrete runtimes share the unit name and ignore `runtime`; the
    /// [`RuntimeRouter`] uses it to pick the implementation.
    async fn stop(&self, id: &str, runtime: RuntimeKind) -> Result<(), RuntimeError>;
    async fn is_active(&self, id: &str, runtime: RuntimeKind) -> Result<bool, RuntimeError>;
    /// Health snapshot used by the idle reaper. The default (and test fake)
    /// treats an active unit as a healthy worker with no browser contexts;
    /// the production runtimes ask the worker's `/health` endpoint.
    async fn health_status(&self, spec: &ComputerSpec) -> HealthStatus {
        match self.is_active(&spec.id, spec.runtime).await {
            Ok(true) => HealthStatus {
                healthy: true,
                active_contexts: 0,
            },
            _ => HealthStatus::default(),
        }
    }
}

/// Tool discovery for one session computer's automatic connector. Production
/// talks MCP over loopback; tests inject a fake so no socket is opened.
#[async_trait]
pub trait SessionToolDiscovery: Send + Sync {
    async fn discover(
        &self,
        connector: &zaobot_core::db::McpConnectorRow,
    ) -> Result<Vec<mcp_client::McpTool>, String>;
}

pub struct McpSessionDiscovery {
    key: Arc<MasterKey>,
}

#[async_trait]
impl SessionToolDiscovery for McpSessionDiscovery {
    async fn discover(
        &self,
        connector: &zaobot_core::db::McpConnectorRow,
    ) -> Result<Vec<mcp_client::McpTool>, String> {
        let endpoint = mcp_client::validate_endpoint(&connector.endpoint)
            .map_err(|_| "端点无效或不在允许范围内".to_string())?;
        let auth = mcp_client::decrypt_auth(
            &self.key,
            &connector.auth_mode,
            connector.credential_enc.as_deref(),
        )
        .map_err(|error| error.safe_message())?;
        let client = mcp_client::McpClient::new(endpoint, auth)
            .await
            .map_err(|error| error.safe_message())?;
        client
            .discover()
            .await
            .map_err(|error| error.safe_message())
    }
}

// ---------- command execution / health probe seams ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub success: bool,
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Run one program with a fixed argv. Tests replace this with a recorder.
#[async_trait]
pub trait CommandExecutor: Send + Sync {
    async fn run(&self, program: &str, args: &[String]) -> std::io::Result<CommandOutput>;
}

pub struct SystemCommandExecutor;

#[async_trait]
impl CommandExecutor for SystemCommandExecutor {
    async fn run(&self, program: &str, args: &[String]) -> std::io::Result<CommandOutput> {
        let output = tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .await?;
        Ok(CommandOutput {
            success: output.status.success(),
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// Result of one health probe. `active_contexts` is the number of browser
/// contexts the worker still holds (`/health.activeContexts`); the idle reaper
/// must not stop a computer whose assistant is actively browsing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HealthStatus {
    pub healthy: bool,
    pub active_contexts: usize,
}

/// One health probe. The production implementation is a loopback HTTP GET with
/// the per-computer Bearer token; tests use a fixed result.
#[async_trait]
pub trait HealthProbe: Send + Sync {
    async fn check(&self, port: u16, token: &str) -> HealthStatus;
}

pub struct HttpHealthProbe {
    client: reqwest::Client,
}

impl HttpHealthProbe {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            // Loopback health checks must never follow HTTP(S)_PROXY.
            .no_proxy()
            .build()
            .unwrap_or_default();
        Self { client }
    }
}

impl Default for HttpHealthProbe {
    fn default() -> Self {
        Self::new()
    }
}

/// `/health` JSON written by the browser worker. Only `activeContexts` is
/// needed here; every other field is ignored.
#[derive(Debug, serde::Deserialize)]
struct WorkerHealth {
    #[serde(default, rename = "activeContexts")]
    active_contexts: usize,
}

#[async_trait]
impl HealthProbe for HttpHealthProbe {
    async fn check(&self, port: u16, token: &str) -> HealthStatus {
        let response = match self
            .client
            .get(format!("http://127.0.0.1:{port}/health"))
            .bearer_auth(token)
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => response,
            _ => return HealthStatus::default(),
        };
        match response.json::<WorkerHealth>().await {
            Ok(health) => HealthStatus {
                healthy: true,
                active_contexts: health.active_contexts,
            },
            // A 2xx that is not the worker's JSON contract is not trustworthy.
            Err(_) => HealthStatus::default(),
        }
    }
}

// ---------- process runtime ----------

#[derive(Debug, Clone)]
pub struct ProcessRuntimeConfig {
    pub user: String,
    pub worker_dir: PathBuf,
    pub node: String,
    /// Directory holding `{id}.env` and the per-computer writable run dir.
    pub env_root: PathBuf,
    pub chromium: String,
    pub health_timeout: Duration,
    pub health_interval: Duration,
}

fn env_nonempty(key: &str, fallback: &str) -> String {
    std::env::var(key)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback.to_string())
}

impl ProcessRuntimeConfig {
    pub fn from_env() -> Self {
        Self {
            user: env_nonempty("ZAOBOT_COMPUTER_USER", "zao-computer"),
            worker_dir: PathBuf::from(env_nonempty(
                "ZAOBOT_COMPUTER_WORKER_DIR",
                "/opt/zao/workers/browser",
            )),
            node: env_nonempty("ZAOBOT_COMPUTER_NODE", "node"),
            env_root: PathBuf::from("/run/zao/computers"),
            chromium: env_nonempty("ZAOBOT_COMPUTER_CHROMIUM", "/usr/bin/chromium"),
            health_timeout: Duration::from_secs(20),
            health_interval: Duration::from_millis(500),
        }
    }
}

impl Default for ProcessRuntimeConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

pub struct ProcessRuntime {
    config: ProcessRuntimeConfig,
    executor: Arc<dyn CommandExecutor>,
    health: Arc<dyn HealthProbe>,
}

impl ProcessRuntime {
    pub fn from_env() -> Self {
        Self::new(
            ProcessRuntimeConfig::from_env(),
            Arc::new(SystemCommandExecutor),
            Arc::new(HttpHealthProbe::new()),
        )
    }

    pub fn new(
        config: ProcessRuntimeConfig,
        executor: Arc<dyn CommandExecutor>,
        health: Arc<dyn HealthProbe>,
    ) -> Self {
        Self {
            config,
            executor,
            health,
        }
    }

    pub fn config(&self) -> &ProcessRuntimeConfig {
        &self.config
    }

    fn unit(id: &str) -> String {
        unit_name(id)
    }

    fn env_path(&self, id: &str) -> PathBuf {
        self.config.env_root.join(format!("{id}.env"))
    }

    fn run_dir(&self, id: &str) -> PathBuf {
        self.config.env_root.join(id)
    }

    /// Remove the per-computer run directory left behind by `stop`. Only the
    /// validated `env_root/{id}` child is considered: the id carries no path
    /// separators, the path must sit directly under `env_root`, symlinks are
    /// skipped, and `remove_dir` (not `remove_dir_all`) never touches files or
    /// the shared parent directory. A non-empty run dir is kept for safety.
    fn remove_run_dir(&self, id: &str) {
        if validate_unit_id(id).is_err() {
            return;
        }
        let path = self.run_dir(id);
        if path.parent() != Some(self.config.env_root.as_path()) {
            tracing::warn!(id, path = %path.display(), "拒绝清理 env_root 之外的云电脑工作目录");
            return;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                tracing::warn!(id, path = %path.display(), "云电脑工作目录是符号链接，拒绝清理");
            }
            Ok(metadata) if metadata.is_dir() => match std::fs::remove_dir(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    tracing::debug!(id, %error, "云电脑工作目录非空或无法删除，保留");
                }
            },
            Ok(_) => {
                tracing::warn!(id, path = %path.display(), "云电脑工作目录不是目录，跳过清理");
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(id, %error, "无法检查云电脑工作目录"),
        }
    }

    async fn preflight(&self) -> Result<(), RuntimeError> {
        let user = &self.config.user;
        let output = self
            .executor
            .run("id", &["-u".to_string(), user.clone()])
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法检查云电脑运行用户 `{user}`：{error}。请确认面板以 root 运行且系统已安装 coreutils"
                ))
            })?;
        if !output.success {
            return Err(RuntimeError::Unavailable(format!(
                "云电脑运行用户 `{user}` 不存在。请创建专用低权限用户（例如 `useradd --system --no-create-home --shell /usr/sbin/nologin {user}`）后重试"
            )));
        }

        let server_mjs = self.config.worker_dir.join("server.mjs");
        if !self.config.worker_dir.is_dir() || !server_mjs.is_file() {
            return Err(RuntimeError::Unavailable(format!(
                "云电脑 worker 未安装：找不到 {}。请把 workers/browser 部署到该目录（或设置 ZAOBOT_COMPUTER_WORKER_DIR）后重试",
                server_mjs.display()
            )));
        }

        let node = &self.config.node;
        let output = self
            .executor
            .run(node, &["--version".to_string()])
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法执行 Node（{node}）：{error}。请安装 Node 24 或设置 ZAOBOT_COMPUTER_NODE 指向可执行文件"
                ))
            })?;
        if !output.success {
            return Err(RuntimeError::Unavailable(format!(
                "Node 不可执行（{node}）。请安装 Node 24 或设置 ZAOBOT_COMPUTER_NODE 指向可执行文件"
            )));
        }
        Ok(())
    }
}

/// Validate one env value. Values come from the DB (name / hosts / password)
/// plus the generated token; a newline or control character would let one line
/// inject another environment variable into the systemd env file.
fn env_line(name: &str, value: &str) -> Result<String, RuntimeError> {
    if value.chars().any(char::is_control) {
        return Err(RuntimeError::Failed(format!(
            "云电脑环境变量 {name} 包含换行或控制字符"
        )));
    }
    Ok(format!("{name}={value}\n"))
}

fn validate_unit_id(id: &str) -> Result<(), RuntimeError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(RuntimeError::Failed("云电脑 id 非法".into()));
    }
    Ok(())
}

/// systemd unit and container name shared by both runtimes (ADR-069 P2:
/// "container 与 process 使用同一 unit 命名").
fn unit_name(id: &str) -> String {
    format!("zao-computer-{id}")
}

/// Build the content of `/run/zao/computers/{id}.env`. Pure and tested
/// directly; the runtimes only write the returned bytes. Process mode binds
/// loopback; the Podman runtime overrides both binds to `0.0.0.0` inside the
/// container network namespace (the host still publishes loopback only).
pub fn build_env_contents(spec: &ComputerSpec, chromium: &str) -> Result<String, RuntimeError> {
    build_env_contents_with_binds(spec, chromium, "127.0.0.1", "127.0.0.1")
}

fn build_env_contents_with_binds(
    spec: &ComputerSpec,
    chromium: &str,
    browser_bind: &str,
    vnc_bind: &str,
) -> Result<String, RuntimeError> {
    validate_unit_id(&spec.id)?;
    if !spec.display.starts_with(':')
        || spec.display.len() < 2
        || !spec.display[1..].chars().all(|c| c.is_ascii_digit())
    {
        return Err(RuntimeError::Failed("云电脑 display 格式非法".into()));
    }
    let mut out = String::new();
    out.push_str(&env_line("BROWSER_TOKEN", &spec.token)?);
    out.push_str(&env_line("BROWSER_ALLOWED_HOSTS", &spec.allowed_hosts)?);
    out.push_str("BROWSER_NO_SANDBOX=1\n");
    out.push_str(&env_line("BROWSER_CHROMIUM", chromium)?);
    out.push_str(&env_line("BROWSER_BIND", browser_bind)?);
    out.push_str(&env_line("BROWSER_PORT", &spec.mcp_port.to_string())?);
    out.push_str("COMPUTER_ENABLE_DESKTOP=1\n");
    out.push_str(&env_line("COMPUTER_DISPLAY", &spec.display)?);
    out.push_str(&env_line("COMPUTER_VNC_PORT", &spec.vnc_port.to_string())?);
    out.push_str(&env_line(
        "COMPUTER_VNC_RFB_PORT",
        &spec.rfb_port.to_string(),
    )?);
    out.push_str(&env_line("COMPUTER_VNC_BIND", vnc_bind)?);
    out.push_str(&env_line("COMPUTER_VNC_PASSWORD", &spec.vnc_password)?);
    Ok(out)
}

/// Env file for the Podman runtime. The container runs its own network
/// namespace, so the worker and websockify must bind `0.0.0.0` for the
/// rootless port forwarder to reach them; x11vnc still passes `-localhost`
/// inside the container and the host publishes `127.0.0.1` only.
pub fn build_podman_env_contents(
    spec: &ComputerSpec,
    chromium: &str,
) -> Result<String, RuntimeError> {
    build_env_contents_with_binds(spec, chromium, "0.0.0.0", "0.0.0.0")
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write the env file as 0600 (root-owned because the zaobot runs as root).
/// `O_NOFOLLOW` keeps a planted symlink from redirecting the write elsewhere.
fn write_env_file(path: &Path, contents: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write;
    file.write_all(contents.as_bytes())?;
    file.sync_all()
}

/// Fixed systemd-run argv (ADR-069 P1). Pure so tests can pin every flag
/// without touching systemd. `CPUQuota` makes the stored `cpus` limit real:
/// 0.5 cores → 50%, 1 core → 100%, capped at 800% (8 cores).
pub fn systemd_run_args(config: &ProcessRuntimeConfig, spec: &ComputerSpec) -> Vec<String> {
    let unit = ProcessRuntime::unit(&spec.id);
    let env_file = config.env_root.join(format!("{}.env", spec.id));
    let run_dir = config.env_root.join(&spec.id);
    let worker = config.worker_dir.join("server.mjs");
    vec![
        format!("--unit={unit}"),
        "--collect".to_string(),
        format!("--uid={}", config.user),
        format!("--gid={}", config.user),
        format!("--property=EnvironmentFile={}", env_file.display()),
        format!("--property=MemoryMax={}M", spec.memory_mb),
        format!("--property=CPUQuota={}%", cpu_quota_percent(spec.cpus)),
        "--property=TasksMax=512".to_string(),
        "--property=NoNewPrivileges=yes".to_string(),
        "--property=PrivateTmp=yes".to_string(),
        "--property=ProtectSystem=strict".to_string(),
        "--property=ProtectHome=read-only".to_string(),
        format!("--property=ReadWritePaths={}", run_dir.display()),
        "--property=KillMode=control-group".to_string(),
        config.node.clone(),
        worker.display().to_string(),
    ]
}

/// Whole-percent quota for `CPUQuota=`. Rounds (0.15 → 15%) and clamps to the
/// documented 1%..800% range so a corrupt row cannot underflow or exceed the
/// API contract.
fn cpu_quota_percent(cpus: f64) -> u32 {
    if !cpus.is_finite() || cpus <= 0.0 {
        return 1;
    }
    (cpus * 100.0).round().clamp(1.0, 800.0) as u32
}

#[async_trait]
impl ComputerRuntime for ProcessRuntime {
    async fn start(&self, spec: &ComputerSpec) -> Result<(), RuntimeError> {
        self.preflight().await?;
        let contents = build_env_contents(spec, &self.config.chromium)?;
        create_private_dir(&self.config.env_root)
            .map_err(|error| RuntimeError::Failed(format!("无法创建云电脑运行目录：{error}")))?;
        create_private_dir(&self.run_dir(&spec.id))
            .map_err(|error| RuntimeError::Failed(format!("无法创建云电脑工作目录：{error}")))?;
        write_env_file(&self.env_path(&spec.id), &contents)
            .map_err(|error| RuntimeError::Failed(format!("无法写入云电脑环境文件：{error}")))?;

        let args = systemd_run_args(&self.config, spec);
        let output = self
            .executor
            .run("systemd-run", &args)
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法执行 systemd-run（{error}）。面板需要以 root 运行并安装 systemd"
                ))
            })?;
        if !output.success {
            let code = output
                .code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "未知".to_string());
            return Err(RuntimeError::Failed(format!(
                "systemd-run 启动失败（退出码 {code}）"
            )));
        }

        let deadline = tokio::time::Instant::now() + self.config.health_timeout;
        loop {
            if self.health.check(spec.mcp_port, &spec.token).await.healthy {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(RuntimeError::Failed(format!(
                    "云电脑健康检查超时（{} 秒内未就绪）",
                    self.config.health_timeout.as_secs()
                )));
            }
            tokio::time::sleep(self.config.health_interval).await;
        }
    }

    /// Stop is idempotent: a missing unit (or an absent systemd) is not an
    /// error, and the env file plus the empty per-computer run directory are
    /// removed.
    async fn stop(&self, id: &str, _runtime: RuntimeKind) -> Result<(), RuntimeError> {
        validate_unit_id(id)?;
        stop_unit(&self.executor, id).await;
        match std::fs::remove_file(self.env_path(id)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(id, %error, "删除云电脑环境文件失败"),
        }
        self.remove_run_dir(id);
        Ok(())
    }

    async fn is_active(&self, id: &str, _runtime: RuntimeKind) -> Result<bool, RuntimeError> {
        unit_is_active(&self.executor, id).await
    }

    async fn health_status(&self, spec: &ComputerSpec) -> HealthStatus {
        self.health.check(spec.mcp_port, &spec.token).await
    }
}

/// `systemctl stop zao-computer-{id}`; a missing unit or a missing systemd is
/// logged and never fails the caller (stop must stay idempotent).
async fn stop_unit(executor: &Arc<dyn CommandExecutor>, id: &str) {
    let args = vec!["stop".to_string(), unit_name(id)];
    match executor.run("systemctl", &args).await {
        Ok(output) if !output.success => {
            tracing::debug!(id, "systemctl stop 返回非零（单元可能不存在）");
        }
        Ok(_) => {}
        Err(error) => {
            tracing::warn!(id, %error, "无法执行 systemctl stop");
        }
    }
}

/// `systemctl is-active zao-computer-{id}`; only the exact `active` state
/// counts as running.
async fn unit_is_active(
    executor: &Arc<dyn CommandExecutor>,
    id: &str,
) -> Result<bool, RuntimeError> {
    validate_unit_id(id)?;
    let args = vec!["is-active".to_string(), unit_name(id)];
    let output = executor
        .run("systemctl", &args)
        .await
        .map_err(|error| RuntimeError::Unavailable(format!("无法执行 systemctl：{error}")))?;
    Ok(output.stdout.trim() == "active")
}

// ---------- podman runtime (ADR-069 P2) ----------

/// Rootless Podman runtime configuration. Defaults follow ADR-069 P2: a
/// dedicated `zao-box` system user, a fixed local image tag and loopback-only
/// published ports. Every external command is a fixed argv (no shell).
#[derive(Debug, Clone)]
pub struct PodmanRuntimeConfig {
    /// Dedicated rootless user; `systemd-run --uid/--gid` and preflight
    /// commands run as it.
    pub user: String,
    /// Fixed image reference, e.g. `localhost/zao-browser-worker:0.2.0`.
    pub image: String,
    /// Optional image ID enforced on every start (`podman image inspect
    /// .Id`; the value written by `build-image.sh` into `image.lock`).
    pub image_digest: Option<String>,
    pub podman: String,
    pub runuser: String,
    /// Directory holding `{id}.env` and the per-computer writable run dir.
    pub env_root: PathBuf,
    /// Rootless user's home (Podman storage lives below it).
    pub home_dir: PathBuf,
    /// `XDG_RUNTIME_DIR` for the rootless user (`/run/zao-box`).
    pub runtime_dir: PathBuf,
    pub subuid_path: PathBuf,
    pub subgid_path: PathBuf,
    /// Non-root user inside the container (image `USER zao`).
    pub container_uid: u32,
    pub container_gid: u32,
    /// Chromium binary inside the image.
    pub chromium: String,
    pub health_timeout: Duration,
    pub health_interval: Duration,
}

impl PodmanRuntimeConfig {
    pub fn from_env() -> Self {
        let user = env_nonempty("ZAOBOT_PODMAN_USER", "zao-box");
        Self {
            image: env_nonempty("ZAOBOT_PODMAN_IMAGE", "localhost/zao-browser-worker:0.2.0"),
            image_digest: std::env::var("ZAOBOT_PODMAN_IMAGE_DIGEST")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            home_dir: PathBuf::from(env_nonempty("ZAOBOT_PODMAN_HOME", &format!("/home/{user}"))),
            runtime_dir: PathBuf::from(env_nonempty(
                "ZAOBOT_PODMAN_RUNTIME_DIR",
                &format!("/run/{user}"),
            )),
            podman: env_nonempty("ZAOBOT_PODMAN_BIN", "podman"),
            runuser: env_nonempty("ZAOBOT_PODMAN_RUNUSER", "runuser"),
            env_root: PathBuf::from(env_nonempty("ZAOBOT_PODMAN_ENV_ROOT", "/run/zao/computers")),
            subuid_path: PathBuf::from(env_nonempty("ZAOBOT_PODMAN_SUBUID", "/etc/subuid")),
            subgid_path: PathBuf::from(env_nonempty("ZAOBOT_PODMAN_SUBGID", "/etc/subgid")),
            container_uid: 1001,
            container_gid: 1001,
            chromium: env_nonempty("ZAOBOT_PODMAN_CHROMIUM", "/usr/bin/chromium"),
            health_timeout: Duration::from_secs(20),
            health_interval: Duration::from_millis(500),
            user,
        }
    }
}

impl Default for PodmanRuntimeConfig {
    fn default() -> Self {
        Self::from_env()
    }
}

/// Environment variables inherited from the systemd `EnvironmentFile` into the
/// container. Only names appear in the `podman run` argv; values stay in the
/// 0600 env file and the systemd environment.
pub const PODMAN_ENV_NAMES: &[&str] = &[
    "BROWSER_TOKEN",
    "BROWSER_ALLOWED_HOSTS",
    "BROWSER_NO_SANDBOX",
    "BROWSER_CHROMIUM",
    "BROWSER_BIND",
    "BROWSER_PORT",
    "COMPUTER_ENABLE_DESKTOP",
    "COMPUTER_DISPLAY",
    "COMPUTER_VNC_PORT",
    "COMPUTER_VNC_RFB_PORT",
    "COMPUTER_VNC_BIND",
    "COMPUTER_VNC_PASSWORD",
];

/// Fixed `systemd-run` argv for the Podman runtime (ADR-069 P2). The unit runs
/// as `zao-box`; systemd reads the 0600 env file, `podman --env NAME` inherits
/// the values, and the container is hardened with a read-only root, tmpfs
/// mounts, no capabilities, no new privileges and resource limits. Only the
/// MCP and websockify ports are published, both on `127.0.0.1`.
pub fn podman_systemd_run_args(config: &PodmanRuntimeConfig, spec: &ComputerSpec) -> Vec<String> {
    let unit = unit_name(&spec.id);
    let env_file = config.env_root.join(format!("{}.env", spec.id));
    let run_dir = config.env_root.join(&spec.id);
    let storage_dir = config.home_dir.join(".local/share/containers");
    let mut args = vec![
        format!("--unit={unit}"),
        "--collect".to_string(),
        format!("--uid={}", config.user),
        format!("--gid={}", config.user),
        format!("--property=EnvironmentFile={}", env_file.display()),
        format!("--property=MemoryMax={}M", spec.memory_mb),
        format!("--property=CPUQuota={}%", cpu_quota_percent(spec.cpus)),
        "--property=TasksMax=512".to_string(),
        "--property=NoNewPrivileges=yes".to_string(),
        "--property=PrivateTmp=yes".to_string(),
        "--property=ProtectSystem=strict".to_string(),
        "--property=ProtectHome=read-only".to_string(),
        // Rootless Podman needs a delegated cgroup to apply its own memory /
        // CPU / PID limits. `DelegateSubgroup=init` (systemd >= 254) moves the
        // unit's own processes into `{unit}/init`, leaving `{unit}` free of
        // processes so controllers can be enabled there without violating the
        // cgroup-v2 no-internal-process rule.
        "--property=Delegate=yes".to_string(),
        "--property=DelegateSubgroup=init".to_string(),
        format!("--property=Environment=HOME={}", config.home_dir.display()),
        format!(
            "--property=Environment=XDG_RUNTIME_DIR={}",
            config.runtime_dir.display()
        ),
        format!(
            "--property=ReadWritePaths={} {} {}",
            run_dir.display(),
            config.runtime_dir.display(),
            storage_dir.display()
        ),
        "--property=KillMode=control-group".to_string(),
        // Never inherit an unreadable zaobot cwd (root home, another user's
        // home) into the rootless unit.
        "--property=WorkingDirectory=/".to_string(),
        config.podman.clone(),
        // Global options must precede the subcommand.
        "--cgroup-manager=cgroupfs".to_string(),
        "run".to_string(),
        // Keep the container cgroup inside the unit so the unit limits apply
        // to it as well (podman's own limits are applied to the leaf below).
        format!("--cgroup-parent=/system.slice/{unit}.service"),
        "--rm".to_string(),
        format!("--name={unit}"),
        "--pull=never".to_string(),
        "--network=slirp4netns".to_string(),
        format!("--publish=127.0.0.1:{}:{}", spec.mcp_port, spec.mcp_port),
        format!("--publish=127.0.0.1:{}:{}", spec.vnc_port, spec.vnc_port),
        "--read-only".to_string(),
        "--tmpfs=/tmp:rw,nosuid,nodev,mode=1777".to_string(),
        "--tmpfs=/run:rw,nosuid,nodev,mode=755".to_string(),
        // Podman's tmpfs parser rejects uid=/gid=; the sticky 1777 home dir is
        // writable by the unprivileged container user and isolated by the
        // container boundary.
        "--tmpfs=/home/zao:rw,nosuid,nodev,mode=1777".to_string(),
        format!("--user={}:{}", config.container_uid, config.container_gid),
        "--cap-drop=ALL".to_string(),
        "--security-opt=no-new-privileges".to_string(),
        format!("--memory={}m", spec.memory_mb),
        format!("--cpus={}", spec.cpus),
        "--pids-limit=512".to_string(),
    ];
    for name in PODMAN_ENV_NAMES {
        args.push(format!("--env={name}"));
    }
    args.push(config.image.clone());
    args
}

pub struct PodmanRuntime {
    config: PodmanRuntimeConfig,
    executor: Arc<dyn CommandExecutor>,
    health: Arc<dyn HealthProbe>,
}

impl PodmanRuntime {
    pub fn from_env() -> Self {
        Self::new(
            PodmanRuntimeConfig::from_env(),
            Arc::new(SystemCommandExecutor),
            Arc::new(HttpHealthProbe::new()),
        )
    }

    pub fn new(
        config: PodmanRuntimeConfig,
        executor: Arc<dyn CommandExecutor>,
        health: Arc<dyn HealthProbe>,
    ) -> Self {
        Self {
            config,
            executor,
            health,
        }
    }

    pub fn config(&self) -> &PodmanRuntimeConfig {
        &self.config
    }

    fn env_path(&self, id: &str) -> PathBuf {
        self.config.env_root.join(format!("{id}.env"))
    }

    fn run_dir(&self, id: &str) -> PathBuf {
        self.config.env_root.join(id)
    }

    /// Run `podman` as the rootless user with a deterministic environment.
    /// `runuser` (util-linux) execs directly — no shell is involved. `env -C /`
    /// keeps rootless re-exec from inheriting an unreadable zaobot cwd.
    async fn podman_as_user(&self, tail: &[String]) -> std::io::Result<CommandOutput> {
        let mut args = vec![
            "-u".to_string(),
            self.config.user.clone(),
            "--".to_string(),
            "env".to_string(),
            "-C".to_string(),
            "/".to_string(),
            format!("HOME={}", self.config.home_dir.display()),
            format!("XDG_RUNTIME_DIR={}", self.config.runtime_dir.display()),
            "TMPDIR=/tmp".to_string(),
            self.config.podman.clone(),
        ];
        args.extend(tail.iter().cloned());
        self.executor.run(&self.config.runuser, &args).await
    }

    /// Create the per-computer run dir, the rootless user's runtime dir and
    /// the Podman storage root, and hand them to `zao-box`. systemd requires
    /// every `ReadWritePaths` entry to exist before the unit starts.
    fn prepare_dirs(&self, id: &str, uid: u32, gid: u32) -> std::io::Result<()> {
        create_private_dir(&self.config.env_root)?;
        let run_dir = self.run_dir(id);
        create_private_dir(&run_dir)?;
        create_private_dir(&self.config.runtime_dir)?;
        let share = self.config.home_dir.join(".local/share");
        std::fs::create_dir_all(&share)?;
        let storage = share.join("containers");
        create_private_dir(&storage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::chown;
            chown(&run_dir, Some(uid), Some(gid))?;
            chown(&self.config.runtime_dir, Some(uid), Some(gid))?;
            chown(&storage, Some(uid), Some(gid))?;
        }
        Ok(())
    }

    /// Remove the per-computer run directory including any Podman runtime
    /// sockets left behind (the process runtime only ever has an empty dir).
    /// Only the validated `env_root/{id}` child is considered, the id carries
    /// no path separators, the path must sit directly under `env_root` and a
    /// planted symlink is never followed.
    fn remove_run_dir_all(&self, id: &str) {
        if validate_unit_id(id).is_err() {
            return;
        }
        let path = self.run_dir(id);
        if path.parent() != Some(self.config.env_root.as_path()) {
            tracing::warn!(id, path = %path.display(), "拒绝清理 env_root 之外的云电脑容器目录");
            return;
        }
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                tracing::warn!(id, path = %path.display(), "云电脑容器目录是符号链接，拒绝清理");
            }
            Ok(metadata) if metadata.is_dir() => {
                if let Err(error) = std::fs::remove_dir_all(&path) {
                    if error.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!(id, %error, "删除云电脑容器目录失败");
                    }
                }
            }
            Ok(_) => {
                tracing::warn!(id, path = %path.display(), "云电脑容器目录不是目录，跳过清理");
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(id, %error, "无法检查云电脑容器目录"),
        }
    }

    async fn preflight(&self, id: &str) -> Result<(), RuntimeError> {
        validate_unit_id(id)?;
        let user = &self.config.user;
        let podman = &self.config.podman;

        let output = self
            .executor
            .run(podman, &["--version".to_string()])
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法执行 Podman（{podman}）：{error}。请安装 rootless Podman（apt-get install -y podman uidmap slirp4netns）后重试"
                ))
            })?;
        if !output.success {
            return Err(RuntimeError::Unavailable(format!(
                "Podman 不可用（{podman} --version 退出码 {}）。请检查安装与权限",
                output
                    .code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "未知".to_string())
            )));
        }

        // `DelegateSubgroup=` (required for nested container cgroups) exists
        // since systemd 254. An unparseable version is left to the actual
        // `systemd-run` start attempt below.
        if let Ok(output) = self
            .executor
            .run("systemd-run", &["--version".to_string()])
            .await
            && output.success
            && let Some(major) = output
                .stdout
                .split_whitespace()
                .nth(1)
                .and_then(|version| version.split('.').next())
                .and_then(|version| version.parse::<u32>().ok())
            && major < 254
        {
            return Err(RuntimeError::Unavailable(format!(
                "systemd 版本过低（{major}，需要 >= 254 的 DelegateSubgroup 才能隔离 rootless 容器 cgroup）。请升级 systemd 后重试"
            )));
        }

        let output = self
            .executor
            .run("id", &["-u".to_string(), user.clone()])
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法检查云电脑容器用户 `{user}`：{error}。请确认面板以 root 运行且系统已安装 coreutils"
                ))
            })?;
        if !output.success {
            return Err(RuntimeError::Unavailable(format!(
                "云电脑容器用户 `{user}` 不存在。请创建专用低权限用户并配置 subuid/subgid：useradd --system --create-home --shell /usr/sbin/nologin {user} && usermod --add-subuids 200000-265535 --add-subgids 200000-265535 {user}"
            )));
        }
        let uid = output.stdout.trim().parse::<u32>().map_err(|_| {
            RuntimeError::Unavailable(format!("无法解析云电脑容器用户 `{user}` 的 uid"))
        })?;
        let output = self
            .executor
            .run("id", &["-g".to_string(), user.clone()])
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!("无法检查云电脑容器用户组 `{user}`：{error}"))
            })?;
        let gid = output.stdout.trim().parse::<u32>().map_err(|_| {
            RuntimeError::Unavailable(format!("无法解析云电脑容器用户 `{user}` 的 gid"))
        })?;

        for (path, label) in [
            (&self.config.subuid_path, "subuid"),
            (&self.config.subgid_path, "subgid"),
        ] {
            match read_id_range(path, user) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    return Err(RuntimeError::Unavailable(format!(
                        "用户 `{user}` 缺少 /etc/{label} 范围。请执行 usermod --add-subuids 200000-265535 --add-subgids 200000-265535 {user}（选择一个未被占用的范围）后重试"
                    )));
                }
                Err(error) => {
                    return Err(RuntimeError::Unavailable(format!(
                        "无法读取 {}（{error}）。请确认文件存在且面板以 root 运行",
                        path.display()
                    )));
                }
            }
        }

        for tool in ["newuidmap", "newgidmap"] {
            match self.executor.run(tool, &[]).await {
                // A usage error still proves the binary exists; only a spawn
                // failure means the package is missing.
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(RuntimeError::Unavailable(
                        "缺少 uidmap（newuidmap/newgidmap）。请执行 apt-get install -y uidmap 后重试"
                            .into(),
                    ));
                }
                Err(error) => {
                    return Err(RuntimeError::Unavailable(format!(
                        "无法执行 {tool}（{error}）。请确认已安装 uidmap 且面板以 root 运行"
                    )));
                }
            }
        }

        match self
            .executor
            .run("slirp4netns", &["--version".to_string()])
            .await
        {
            Ok(output) if output.success => {}
            Ok(_) => {
                return Err(RuntimeError::Unavailable(
                    "slirp4netns 不可用。请执行 apt-get install -y slirp4netns 后重试".into(),
                ));
            }
            Err(error) => {
                return Err(RuntimeError::Unavailable(format!(
                    "无法执行 slirp4netns（{error}）。请执行 apt-get install -y slirp4netns 后重试"
                )));
            }
        }

        self.prepare_dirs(id, uid, gid).map_err(|error| {
            RuntimeError::Unavailable(format!(
                "无法准备云电脑容器目录（{} / {}）：{error}。请确认面板以 root 运行且 rootless 用户可写",
                self.config.env_root.display(),
                self.config.runtime_dir.display()
            ))
        })?;

        let inspect = self
            .podman_as_user(&[
                "image".to_string(),
                "inspect".to_string(),
                "--format".to_string(),
                "{{.Id}}".to_string(),
                self.config.image.clone(),
            ])
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法以 `{user}` 检查 rootless 镜像：{error}。请确认面板以 root 运行且已安装 util-linux"
                ))
            })?;
        if !inspect.success {
            return Err(RuntimeError::Unavailable(format!(
                "rootless 镜像 `{}` 不存在。请以 `{user}` 用户构建 workers/browser/Dockerfile（workers/browser/build-image.sh）后重试",
                self.config.image
            )));
        }
        if let Some(expected) = self.config.image_digest.as_deref() {
            let actual = inspect.stdout.trim();
            if actual != expected {
                return Err(RuntimeError::Unavailable(format!(
                    "rootless 镜像摘要不匹配：期望 `{expected}`，实际 `{actual}`。请重新构建镜像并更新 ZAOBOT_PODMAN_IMAGE_DIGEST"
                )));
            }
        }
        Ok(())
    }
}

/// Parse `/etc/subuid` / `/etc/subgid`: `name:start:count`. Only a non-empty
/// range for exactly `user` counts.
fn read_id_range(path: &Path, user: &str) -> std::io::Result<Option<(u32, u32)>> {
    let contents = std::fs::read_to_string(path)?;
    for line in contents.lines() {
        let mut parts = line.split(':');
        let (Some(name), Some(start), Some(count)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if name.trim() != user {
            continue;
        }
        let (Ok(start), Ok(count)) = (start.trim().parse::<u32>(), count.trim().parse::<u32>())
        else {
            continue;
        };
        if count > 0 {
            return Ok(Some((start, count)));
        }
    }
    Ok(None)
}

#[async_trait]
impl ComputerRuntime for PodmanRuntime {
    async fn start(&self, spec: &ComputerSpec) -> Result<(), RuntimeError> {
        self.preflight(&spec.id).await?;
        let contents = build_podman_env_contents(spec, &self.config.chromium)?;
        create_private_dir(&self.config.env_root)
            .map_err(|error| RuntimeError::Failed(format!("无法创建云电脑运行目录：{error}")))?;
        write_env_file(&self.env_path(&spec.id), &contents)
            .map_err(|error| RuntimeError::Failed(format!("无法写入云电脑环境文件：{error}")))?;

        // A container left behind by a crashed run would make `podman run
        // --name` fail; a missing container is fine.
        let _ = self
            .podman_as_user(&[
                "rm".to_string(),
                "--force".to_string(),
                "--ignore".to_string(),
                unit_name(&spec.id),
            ])
            .await;

        let args = podman_systemd_run_args(&self.config, spec);
        let output = self
            .executor
            .run("systemd-run", &args)
            .await
            .map_err(|error| {
                RuntimeError::Unavailable(format!(
                    "无法执行 systemd-run（{error}）。面板需要以 root 运行并安装 systemd"
                ))
            })?;
        if !output.success {
            let code = output
                .code
                .map(|code| code.to_string())
                .unwrap_or_else(|| "未知".to_string());
            return Err(RuntimeError::Failed(format!(
                "systemd-run 启动 Podman 容器失败（退出码 {code}）"
            )));
        }

        let deadline = tokio::time::Instant::now() + self.config.health_timeout;
        loop {
            if self.health.check(spec.mcp_port, &spec.token).await.healthy {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(RuntimeError::Failed(format!(
                    "云电脑容器健康检查超时（{} 秒内未就绪）",
                    self.config.health_timeout.as_secs()
                )));
            }
            tokio::time::sleep(self.config.health_interval).await;
        }
    }

    /// Stop the unit, force-remove the container (a crashed Podman may have
    /// left it and any published port behind) and delete the env file plus the
    /// per-computer run directory. Idempotent for missing units/containers.
    async fn stop(&self, id: &str, _runtime: RuntimeKind) -> Result<(), RuntimeError> {
        validate_unit_id(id)?;
        stop_unit(&self.executor, id).await;
        let _ = self
            .podman_as_user(&[
                "rm".to_string(),
                "--force".to_string(),
                "--ignore".to_string(),
                unit_name(id),
            ])
            .await;
        match std::fs::remove_file(self.env_path(id)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(id, %error, "删除云电脑环境文件失败"),
        }
        self.remove_run_dir_all(id);
        Ok(())
    }

    async fn is_active(&self, id: &str, _runtime: RuntimeKind) -> Result<bool, RuntimeError> {
        unit_is_active(&self.executor, id).await
    }

    async fn health_status(&self, spec: &ComputerSpec) -> HealthStatus {
        self.health.check(spec.mcp_port, &spec.token).await
    }
}

// ---------- runtime router ----------

/// Dispatches on `computers.runtime`. Construction never touches the host, so
/// process computers keep working even when Podman is not installed; the
/// Podman path reports `computer_runtime_unavailable` from its preflight.
pub struct RuntimeRouter {
    process: Arc<dyn ComputerRuntime>,
    podman: Arc<dyn ComputerRuntime>,
}

impl RuntimeRouter {
    pub fn new(process: Arc<dyn ComputerRuntime>, podman: Arc<dyn ComputerRuntime>) -> Self {
        Self { process, podman }
    }

    pub fn from_env() -> Self {
        Self::new(
            Arc::new(ProcessRuntime::from_env()),
            Arc::new(PodmanRuntime::from_env()),
        )
    }

    fn for_kind(&self, runtime: RuntimeKind) -> &Arc<dyn ComputerRuntime> {
        match runtime {
            RuntimeKind::Process => &self.process,
            RuntimeKind::Podman => &self.podman,
        }
    }
}

#[async_trait]
impl ComputerRuntime for RuntimeRouter {
    async fn start(&self, spec: &ComputerSpec) -> Result<(), RuntimeError> {
        self.for_kind(spec.runtime).start(spec).await
    }

    async fn stop(&self, id: &str, runtime: RuntimeKind) -> Result<(), RuntimeError> {
        self.for_kind(runtime).stop(id, runtime).await
    }

    async fn is_active(&self, id: &str, runtime: RuntimeKind) -> Result<bool, RuntimeError> {
        self.for_kind(runtime).is_active(id, runtime).await
    }

    async fn health_status(&self, spec: &ComputerSpec) -> HealthStatus {
        self.for_kind(spec.runtime).health_status(spec).await
    }
}

// ---------- port / display allocation ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortRanges {
    pub mcp_start: u16,
    pub mcp_end: u16,
    pub vnc_start: u16,
    pub vnc_end: u16,
    pub rfb_start: u16,
    pub rfb_end: u16,
    pub display_start: u32,
    pub display_end: u32,
}

impl Default for PortRanges {
    fn default() -> Self {
        Self {
            mcp_start: 8800,
            mcp_end: 8899,
            vnc_start: 6080,
            vnc_end: 6179,
            rfb_start: 5900,
            rfb_end: 5979,
            display_start: 120,
            display_end: 199,
        }
    }
}

/// Ports/displays currently persisted in `computers`. Running and stopped
/// computers both reserve their slots; deleting a row releases them.
#[derive(Debug, Clone, Default)]
pub struct UsedSlots {
    pub displays: HashSet<String>,
    pub ports: HashSet<u16>,
}

impl UsedSlots {
    pub fn from_computers(rows: &[ComputerRow]) -> Self {
        let mut slots = Self::default();
        for row in rows {
            if let Some(display) = row.display.as_deref() {
                slots.displays.insert(display.to_string());
            }
            for port in [row.mcp_port, row.vnc_port, row.rfb_port]
                .into_iter()
                .flatten()
            {
                if let Ok(port) = u16::try_from(port) {
                    slots.ports.insert(port);
                }
            }
        }
        slots
    }
}

/// Is a candidate free right now? Production binds `127.0.0.1` and checks the
/// X11 socket; tests use [`testing::AlwaysFreeProbe`] or a denying stub.
pub trait PortProbe: Send + Sync {
    fn port_free(&self, port: u16) -> bool;
    fn display_free(&self, display: u32) -> bool;
}

pub struct TcpPortProbe;

impl PortProbe for TcpPortProbe {
    fn port_free(&self, port: u16) -> bool {
        match std::net::TcpListener::bind(("127.0.0.1", port)) {
            Ok(listener) => {
                drop(listener);
                true
            }
            Err(_) => false,
        }
    }

    fn display_free(&self, display: u32) -> bool {
        #[cfg(unix)]
        {
            !Path::new(&format!("/tmp/.X11-unix/X{display}")).exists()
        }
        #[cfg(not(unix))]
        {
            let _ = display;
            true
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocation {
    pub display: String,
    pub mcp_port: u16,
    pub vnc_port: u16,
    pub rfb_port: u16,
}

pub struct PortAllocator {
    ranges: PortRanges,
    probe: Arc<dyn PortProbe>,
}

impl PortAllocator {
    pub fn new(ranges: PortRanges, probe: Arc<dyn PortProbe>) -> Self {
        Self { ranges, probe }
    }

    pub fn default_allocator() -> Self {
        Self::new(PortRanges::default(), Arc::new(TcpPortProbe))
    }

    pub fn ranges(&self) -> &PortRanges {
        &self.ranges
    }

    pub fn allocate(&self, used: &UsedSlots) -> Result<Allocation, String> {
        let mut taken = HashSet::new();
        let mcp_port = self
            .pick_port(
                self.ranges.mcp_start..=self.ranges.mcp_end,
                used,
                &mut taken,
            )
            .ok_or_else(|| {
                format!(
                    "云电脑 MCP 端口已用尽（{}-{}）",
                    self.ranges.mcp_start, self.ranges.mcp_end
                )
            })?;
        let vnc_port = self
            .pick_port(
                self.ranges.vnc_start..=self.ranges.vnc_end,
                used,
                &mut taken,
            )
            .ok_or_else(|| {
                format!(
                    "云电脑 VNC 端口已用尽（{}-{}）",
                    self.ranges.vnc_start, self.ranges.vnc_end
                )
            })?;
        let rfb_port = self
            .pick_port(
                self.ranges.rfb_start..=self.ranges.rfb_end,
                used,
                &mut taken,
            )
            .ok_or_else(|| {
                format!(
                    "云电脑 RFB 端口已用尽（{}-{}）",
                    self.ranges.rfb_start, self.ranges.rfb_end
                )
            })?;
        let display = self
            .pick_display(self.ranges.display_start..=self.ranges.display_end, used)
            .ok_or_else(|| {
                format!(
                    "云电脑 display 已用尽（{}-:{}）",
                    self.ranges.display_start, self.ranges.display_end
                )
            })?;
        Ok(Allocation {
            display: format!(":{display}"),
            mcp_port,
            vnc_port,
            rfb_port,
        })
    }

    fn pick_port(
        &self,
        range: std::ops::RangeInclusive<u16>,
        used: &UsedSlots,
        taken: &mut HashSet<u16>,
    ) -> Option<u16> {
        for port in range {
            if used.ports.contains(&port) || taken.contains(&port) {
                continue;
            }
            if self.probe.port_free(port) {
                taken.insert(port);
                return Some(port);
            }
        }
        None
    }

    fn pick_display(&self, range: std::ops::RangeInclusive<u32>, used: &UsedSlots) -> Option<u32> {
        for display in range {
            let name = format!(":{display}");
            if used.displays.contains(&name) {
                continue;
            }
            if self.probe.display_free(display) {
                return Some(display);
            }
        }
        None
    }
}

// ---------- supervisor ----------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisorError {
    NotFound,
    Invalid(String),
    Internal(String),
}

/// One reaper pass, for logging and tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReaperSummary {
    /// Computers inspected by this pass.
    pub checked: usize,
    /// Rows whose persisted status changed (reconcile or auto-stop).
    pub changed: usize,
    /// Computers auto-stopped because they were idle.
    pub stopped: usize,
    /// Rows that could not be reconciled (runtime/DB/config errors).
    pub errors: usize,
}

impl SupervisorError {
    pub fn message(&self) -> String {
        match self {
            Self::NotFound => "云电脑不存在或已被删除".to_string(),
            Self::Invalid(message) | Self::Internal(message) => message.clone(),
        }
    }
}

impl From<CoreError> for SupervisorError {
    fn from(error: CoreError) -> Self {
        match error {
            CoreError::Invalid(message) => Self::Invalid(message),
            other => Self::Internal(other.to_string()),
        }
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Runtime kind for stop/is_active/reconcile. A corrupt row must not block
/// cleanup, and both runtimes share the unit name, so an unknown value falls
/// back to `process` with a warning (start still rejects it via `spec_for`).
fn runtime_kind_or_process(computer: &ComputerRow) -> RuntimeKind {
    match RuntimeKind::parse(&computer.runtime) {
        Some(kind) => kind,
        None => {
            tracing::warn!(
                id = %computer.id,
                runtime = %computer.runtime,
                "云电脑运行时未知，按 process 停止/探测"
            );
            RuntimeKind::Process
        }
    }
}

/// Parse `ZAOBOT_COMPUTER_IDLE_SECS`. Missing → default; invalid or negative →
/// default with a warning; `0` disables idle stop.
pub fn parse_idle_secs(raw: Option<&str>) -> i64 {
    let Some(raw) = raw else {
        return DEFAULT_IDLE_SECS;
    };
    match raw.trim().parse::<i64>() {
        Ok(secs) if secs >= 0 => secs,
        _ => {
            tracing::warn!(
                value = %raw,
                default = DEFAULT_IDLE_SECS,
                "ZAOBOT_COMPUTER_IDLE_SECS 无效（需为非负整数），回落默认值"
            );
            DEFAULT_IDLE_SECS
        }
    }
}

/// 32 hex characters (128 bits) for the worker Bearer token.
fn generate_computer_token() -> String {
    zaobot_core::auth::generate_token()[..32].to_string()
}

/// x11vnc only honours the first 8 characters of an rfbauth password.
fn generate_vnc_password() -> String {
    const ALPHABET: &[u8] = b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| {
            let index = rng.gen_range(0..ALPHABET.len());
            ALPHABET[index] as char
        })
        .collect()
}

/// `对话 · {cleaned title}`, no control characters, at most 60 chars. Empty
/// titles after cleaning still produce a valid name.
fn session_computer_name(title: &str) -> String {
    let cleaned: String = title.chars().filter(|ch| !ch.is_control()).collect();
    let cleaned = cleaned.trim();
    let name = if cleaned.is_empty() {
        "对话专用电脑".to_string()
    } else {
        format!("{SESSION_COMPUTER_NAME_PREFIX}{cleaned}")
    };
    name.chars().take(SESSION_COMPUTER_NAME_MAX).collect()
}

pub struct ComputerSupervisor {
    db: Db,
    key: Arc<MasterKey>,
    runtime: Arc<dyn ComputerRuntime>,
    allocator: PortAllocator,
    /// Tool discovery for auto-created session connectors. Tests inject a fake.
    discovery: Arc<dyn SessionToolDiscovery>,
    /// Serializes start/stop/restart/delete/update so one computer cannot be
    /// started twice concurrently or updated mid-transition.
    op_gate: tokio::sync::Mutex<()>,
    /// Open viewer WebSocket sessions per computer. A connected viewer keeps
    /// its computer from being auto-stopped, even when the MCP side is idle.
    active_viewers: std::sync::Mutex<HashMap<String, usize>>,
    /// `ZAOBOT_COMPUTER_IDLE_SECS`; `0` disables idle auto-stop.
    idle_secs: AtomicI64,
}

impl ComputerSupervisor {
    pub fn new(
        db: Db,
        key: Arc<MasterKey>,
        runtime: Arc<dyn ComputerRuntime>,
        allocator: PortAllocator,
    ) -> Self {
        let discovery = Arc::new(McpSessionDiscovery { key: key.clone() });
        Self::new_with_discovery(db, key, runtime, allocator, discovery)
    }

    /// Constructor with an explicit discovery implementation (tests).
    pub fn new_with_discovery(
        db: Db,
        key: Arc<MasterKey>,
        runtime: Arc<dyn ComputerRuntime>,
        allocator: PortAllocator,
        discovery: Arc<dyn SessionToolDiscovery>,
    ) -> Self {
        let idle_secs = parse_idle_secs(std::env::var("ZAOBOT_COMPUTER_IDLE_SECS").ok().as_deref());
        Self {
            db,
            key,
            runtime,
            allocator,
            discovery,
            op_gate: tokio::sync::Mutex::new(()),
            active_viewers: std::sync::Mutex::new(HashMap::new()),
            idle_secs: AtomicI64::new(idle_secs),
        }
    }

    /// Current idle timeout in seconds (`0` = disabled).
    pub fn idle_secs(&self) -> i64 {
        self.idle_secs.load(Ordering::Relaxed)
    }

    /// Override the idle timeout (tests / future per-zaobot settings).
    pub fn set_idle_secs(&self, secs: i64) {
        self.idle_secs.store(secs.max(0), Ordering::Relaxed);
    }

    /// Count one viewer WebSocket that reached the upgrade. Callers pair this
    /// with [`Self::viewer_disconnected`] through a drop guard, so connection
    /// errors and cancelled tasks cannot leak the count.
    pub fn viewer_connected(&self, id: &str) {
        let mut viewers = self
            .active_viewers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *viewers.entry(id.to_string()).or_insert(0) += 1;
    }

    /// Release one viewer slot (saturating; unknown ids are ignored).
    pub fn viewer_disconnected(&self, id: &str) {
        let mut viewers = self
            .active_viewers
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let remaining = viewers.get_mut(id).map(|count| {
            *count = count.saturating_sub(1);
            *count
        });
        if remaining == Some(0) {
            viewers.remove(id);
        }
    }

    pub fn viewer_count(&self, id: &str) -> usize {
        self.active_viewers
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .copied()
            .unwrap_or(0)
    }

    pub fn runtime(&self) -> &Arc<dyn ComputerRuntime> {
        &self.runtime
    }

    fn require_bot(&self, owner_user_id: i64, bot_id: &str) -> Result<(), SupervisorError> {
        match self.db.get_bot(owner_user_id, bot_id)? {
            Some(_) => Ok(()),
            _ => Err(SupervisorError::Invalid("Bot 不存在，无法绑定".into())),
        }
    }

    /// Create a manual computer (no session binding), its automatic connector
    /// and (optionally) the Bot grant.
    #[allow(clippy::too_many_arguments)]
    pub async fn create(
        &self,
        owner_user_id: i64,
        name: &str,
        bot_id: Option<&str>,
        runtime: &str,
        allowed_hosts: &str,
        memory_mb: Option<i64>,
        cpus: Option<f64>,
    ) -> Result<ComputerRow, SupervisorError> {
        self.create_inner(
            owner_user_id,
            name,
            bot_id,
            None,
            runtime,
            allowed_hosts,
            memory_mb,
            cpus,
        )
        .await
    }

    /// Create a computer, its automatic connector and (optionally) the Bot
    /// grant. Ports and display are allocated against every computer on the
    /// machine before the DB transaction re-checks them. `runtime` is
    /// `process` or `podman` (validated by the API and the DB). `session_id`
    /// binds the row to one conversation; the DB skips manual quota for it.
    #[allow(clippy::too_many_arguments)]
    async fn create_inner(
        &self,
        owner_user_id: i64,
        name: &str,
        bot_id: Option<&str>,
        session_id: Option<&str>,
        runtime: &str,
        allowed_hosts: &str,
        memory_mb: Option<i64>,
        cpus: Option<f64>,
    ) -> Result<ComputerRow, SupervisorError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(SupervisorError::Invalid(
                "云电脑名称需为 1..60 个字符".into(),
            ));
        }
        if name.chars().any(char::is_control) {
            return Err(SupervisorError::Invalid(
                "云电脑名称不能包含换行、制表符等控制字符".into(),
            ));
        }
        if allowed_hosts
            .chars()
            .any(|c| c == '\n' || c == '\r' || c == '\0')
        {
            return Err(SupervisorError::Invalid(
                "allowed_hosts 不能包含换行或控制字符".into(),
            ));
        }
        if let Some(bot_id) = bot_id {
            self.require_bot(owner_user_id, bot_id)?;
        }

        let memory_mb = memory_mb.unwrap_or(DEFAULT_MEMORY_MB);
        let cpus = cpus.unwrap_or(DEFAULT_CPUS);
        let used = UsedSlots::from_computers(&self.db.list_all_computers()?);
        let allocation = self
            .allocator
            .allocate(&used)
            .map_err(SupervisorError::Invalid)?;
        let token = generate_computer_token();
        let vnc_password = generate_vnc_password();
        let vnc_password_enc = self
            .key
            .encrypt_str(&vnc_password)
            .map_err(|error| SupervisorError::Internal(format!("保存 VNC 密码失败：{error}")))?;

        let computer = self.db.create_computer(
            owner_user_id,
            name,
            bot_id,
            session_id,
            runtime,
            &allocation.display,
            allocation.mcp_port as i64,
            allocation.vnc_port as i64,
            allocation.rfb_port as i64,
            None,
            allowed_hosts,
            Some(memory_mb),
            Some(cpus),
            Some(&vnc_password_enc),
        )?;

        let endpoint = format!("http://127.0.0.1:{}/mcp", allocation.mcp_port);
        let credential = mcp_client::encrypt_auth(&self.key, &McpAuth::Bearer(token))
            .map_err(|error| SupervisorError::Internal(error.safe_message()))?;
        let connector = match self.db.create_computer_connector(
            owner_user_id,
            &computer.id,
            &format!("云电脑：{name}"),
            &endpoint,
            &credential,
        ) {
            Ok(connector) => connector,
            Err(error) => {
                let _ = self.db.delete_computer(owner_user_id, &computer.id);
                return Err(error.into());
            }
        };
        match self
            .db
            .set_computer_connector(owner_user_id, &computer.id, &connector.id)
        {
            Ok(true) => {}
            Ok(false) => {
                let _ = self.db.delete_mcp_connector(owner_user_id, &connector.id);
                let _ = self.db.delete_computer(owner_user_id, &computer.id);
                return Err(SupervisorError::NotFound);
            }
            Err(error) => {
                let _ = self.db.delete_mcp_connector(owner_user_id, &connector.id);
                let _ = self.db.delete_computer(owner_user_id, &computer.id);
                return Err(error.into());
            }
        }

        if let Some(bot_id) = bot_id {
            if !self
                .db
                .set_mcp_grant(owner_user_id, &connector.id, bot_id, true)?
            {
                let _ = self.db.delete_mcp_connector(owner_user_id, &connector.id);
                let _ = self.db.delete_computer(owner_user_id, &computer.id);
                return Err(SupervisorError::Invalid(
                    "Bot 不存在或已归档，无法授权".into(),
                ));
            }
        }
        self.get(owner_user_id, &computer.id)
    }

    /// Return the computer bound to `session_id`, creating one (process
    /// runtime, automatic connector, Bot grant, `session_id` set) when absent.
    /// Session computers skip the manual quota but still allocate display and
    /// ports against every computer on the machine.
    pub async fn ensure_session_computer(
        &self,
        owner_user_id: i64,
        bot_id: &str,
        session_id: &str,
        title: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        if let Some(row) = self.db.get_computer_by_session(owner_user_id, session_id)? {
            return Ok(row);
        }
        let name = session_computer_name(title);
        match self
            .create_inner(
                owner_user_id,
                &name,
                Some(bot_id),
                Some(session_id),
                "process",
                "",
                None,
                None,
            )
            .await
        {
            Ok(row) => Ok(row),
            Err(error) => {
                // A concurrent ensure may have won the unique session index
                // while this call was allocating slots.
                if let Some(row) = self.db.get_computer_by_session(owner_user_id, session_id)? {
                    return Ok(row);
                }
                Err(error)
            }
        }
    }

    /// Create the session's computer row now, then start and discover its
    /// tools in the background. Chat must never wait for the 20 s health
    /// window on the first message: the row (and its connector) exists
    /// immediately, and tools appear once discovery finishes.
    pub async fn ensure_session_computer_async(
        self: &Arc<Self>,
        owner_user_id: i64,
        bot_id: &str,
        session_id: &str,
        title: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let computer = self
            .ensure_session_computer(owner_user_id, bot_id, session_id, title)
            .await?;
        let supervisor = self.clone();
        let id = computer.id.clone();
        tokio::spawn(async move {
            supervisor
                .start_session_computer_if_needed(owner_user_id, &id)
                .await;
        });
        Ok(computer)
    }

    /// Ensure the conversation's computer is running and its tool catalog is
    /// discovered. Start/discovery failures are logged and never returned:
    /// the chat must proceed even when the host runtime is unavailable.
    pub async fn ensure_session_computer_ready(
        &self,
        owner_user_id: i64,
        bot_id: &str,
        session_id: &str,
        title: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let computer = self
            .ensure_session_computer(owner_user_id, bot_id, session_id, title)
            .await?;
        self.start_session_computer_if_needed(owner_user_id, &computer.id)
            .await;
        self.get(owner_user_id, &computer.id)
    }

    /// Start one session computer when it is not running. A failed start is
    /// recorded on the row/connector by the normal start path and only logged
    /// here; callers never abort the conversation for it.
    pub async fn start_session_computer_if_needed(&self, owner_user_id: i64, id: &str) {
        let computer = match self.get(owner_user_id, id) {
            Ok(row) => row,
            Err(error) => {
                tracing::warn!(id, error = %error.message(), "会话云电脑不存在，跳过启动");
                return;
            }
        };
        if computer.status == "running" {
            // A previous discovery may have failed; retry it rather than
            // leaving the session without browser tools for its whole life.
            if self.session_connector_needs_discovery(owner_user_id, &computer) {
                self.discover_session_connector(owner_user_id, &computer)
                    .await;
            }
            return;
        }
        match self.start(owner_user_id, id).await {
            Ok(row) if row.status == "running" => {
                self.discover_session_connector(owner_user_id, &row).await;
            }
            Ok(row) => {
                tracing::warn!(
                    id,
                    status = %row.status,
                    error = row.last_error.as_deref().unwrap_or(""),
                    "会话云电脑启动未完成，对话继续"
                );
            }
            Err(error) => {
                tracing::warn!(id, error = %error.message(), "会话云电脑启动失败，对话继续");
            }
        }
    }

    fn session_connector_needs_discovery(
        &self,
        owner_user_id: i64,
        computer: &ComputerRow,
    ) -> bool {
        let Some(connector_id) = computer.connector_id.as_deref() else {
            return false;
        };
        match self.db.get_mcp_connector(owner_user_id, connector_id) {
            Ok(Some(connector)) => connector.status != "connected",
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(id = %computer.id, error = %error, "读取会话电脑连接器失败");
                false
            }
        }
    }

    /// Discover the auto connector's tools. Session computers start with every
    /// discovered tool allowlisted; write tools still require per-call Agent
    /// approval. Failures set connector status `error` but never bubble up.
    async fn discover_session_connector(&self, owner_user_id: i64, computer: &ComputerRow) {
        let Some(connector_id) = computer.connector_id.as_deref() else {
            return;
        };
        let connector = match self.db.get_mcp_connector(owner_user_id, connector_id) {
            Ok(Some(row)) => row,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(id = %computer.id, error = %error, "读取会话电脑连接器失败");
                return;
            }
        };
        let checked_at = now_secs();
        let result = tokio::time::timeout(
            Duration::from_secs(SESSION_DISCOVERY_TIMEOUT_SECS),
            self.discovery.discover(&connector),
        )
        .await;
        let failure = match result {
            Ok(Ok(tools)) => {
                let tools: Vec<(String, String, String, Option<bool>)> = tools
                    .into_iter()
                    .map(|tool| {
                        (
                            tool.name,
                            tool.description,
                            serde_json::to_string(&tool.input_schema)
                                .unwrap_or_else(|_| "{}".into()),
                            tool.read_only,
                        )
                    })
                    .collect();
                match self.db.replace_mcp_connector_tools_with_default(
                    owner_user_id,
                    connector_id,
                    &tools,
                    true,
                ) {
                    Ok(true) => {
                        if let Err(error) = self.db.set_mcp_connector_status(
                            owner_user_id,
                            connector_id,
                            "connected",
                            None,
                            Some(checked_at),
                        ) {
                            tracing::warn!(id = %computer.id, error = %error, "保存会话电脑连接器状态失败");
                        }
                        return;
                    }
                    Ok(false) => Some("云电脑连接器不存在".to_string()),
                    Err(error) => Some(error.to_string()),
                }
            }
            Ok(Err(message)) => Some(message),
            Err(_) => Some("云电脑 MCP 工具发现超时".to_string()),
        };
        let message = failure
            .unwrap_or_else(|| "云电脑 MCP 工具发现失败".into())
            .chars()
            .filter(|ch| !ch.is_control())
            .take(300)
            .collect::<String>();
        if let Err(error) = self.db.set_mcp_connector_status(
            owner_user_id,
            connector_id,
            "error",
            Some(&message),
            Some(checked_at),
        ) {
            tracing::warn!(id = %computer.id, error = %error, "记录会话电脑连接器错误失败");
        }
    }

    /// Stop the conversation's runtime and remove its automatic connector.
    /// Safe after the session row (and therefore the computer row via CASCADE)
    /// is already gone; the caller passes the snapshot it read earlier.
    pub async fn cleanup_session_computer(&self, computer: &ComputerRow) {
        let _gate = self.op_gate.lock().await;
        let runtime = runtime_kind_or_process(computer);
        if let Err(error) = self.runtime.stop(&computer.id, runtime).await {
            tracing::warn!(
                id = %computer.id,
                error = %error.safe_message(),
                "停止已删除会话的云电脑失败"
            );
        }
        if let Some(connector_id) = computer.connector_id.as_deref()
            && let Err(error) = self
                .db
                .delete_mcp_connector(computer.owner_user_id, connector_id)
        {
            tracing::warn!(
                id = %computer.id,
                error = %error,
                "删除会话云电脑连接器失败"
            );
        }
        if let Err(error) = self
            .db
            .delete_computer(computer.owner_user_id, &computer.id)
        {
            tracing::warn!(id = %computer.id, error = %error, "删除会话云电脑行失败");
        }
    }

    pub fn get(&self, owner_user_id: i64, id: &str) -> Result<ComputerRow, SupervisorError> {
        self.db
            .get_computer(owner_user_id, id)?
            .ok_or(SupervisorError::NotFound)
    }

    /// Build the runtime spec: decrypt the connector token and the VNC
    /// password stored at create time.
    fn spec_for(&self, computer: &ComputerRow) -> Result<ComputerSpec, SupervisorError> {
        let missing = || SupervisorError::Invalid("云电脑资源配置不完整，请删除后重建".into());
        let runtime = RuntimeKind::parse(&computer.runtime)
            .ok_or_else(|| SupervisorError::Invalid("云电脑运行时未知，请删除后重建".into()))?;
        let connector_id = computer
            .connector_id
            .as_deref()
            .ok_or_else(|| SupervisorError::Invalid("云电脑缺少自动连接器，请删除后重建".into()))?;
        let connector = self
            .db
            .get_mcp_connector(computer.owner_user_id, connector_id)?
            .ok_or_else(|| {
                SupervisorError::Invalid("云电脑的自动连接器不存在，请删除后重建".into())
            })?;
        let auth = mcp_client::decrypt_auth(
            &self.key,
            &connector.auth_mode,
            connector.credential_enc.as_deref(),
        )
        .map_err(|error| {
            SupervisorError::Invalid(format!("云电脑连接器凭据不可用：{}", error.safe_message()))
        })?;
        let McpAuth::Bearer(token) = auth else {
            return Err(SupervisorError::Invalid(
                "云电脑连接器必须使用 Bearer 认证，请删除后重建".into(),
            ));
        };
        let vnc_password = self.viewer_password(computer.owner_user_id, &computer.id)?;
        let display = computer.display.clone().ok_or_else(missing)?;
        let mcp_port = computer
            .mcp_port
            .and_then(|port| u16::try_from(port).ok())
            .ok_or_else(missing)?;
        let vnc_port = computer
            .vnc_port
            .and_then(|port| u16::try_from(port).ok())
            .ok_or_else(missing)?;
        let rfb_port = computer
            .rfb_port
            .and_then(|port| u16::try_from(port).ok())
            .ok_or_else(missing)?;
        Ok(ComputerSpec {
            id: computer.id.clone(),
            runtime,
            display,
            mcp_port,
            vnc_port,
            rfb_port,
            allowed_hosts: computer.allowed_hosts.clone(),
            memory_mb: computer.memory_mb.unwrap_or(DEFAULT_MEMORY_MB),
            cpus: computer.cpus.unwrap_or(DEFAULT_CPUS),
            token,
            vnc_password,
        })
    }

    pub fn viewer_password(&self, owner_user_id: i64, id: &str) -> Result<String, SupervisorError> {
        let computer = self.get(owner_user_id, id)?;
        let encrypted = computer.vnc_password_enc.as_deref().ok_or_else(|| {
            SupervisorError::Invalid("云电脑没有保存 VNC 密码，请删除后重建".into())
        })?;
        self.key
            .decrypt_str(encrypted)
            .map_err(|_| SupervisorError::Internal("VNC 密码无法解密（主密钥可能已更换）".into()))
    }

    fn sync_connector(
        &self,
        owner_user_id: i64,
        computer: &ComputerRow,
        connected: bool,
    ) -> Result<(), SupervisorError> {
        let Some(connector_id) = computer.connector_id.as_deref() else {
            return Ok(());
        };
        let Some(mut connector) = self.db.get_mcp_connector(owner_user_id, connector_id)? else {
            return Ok(());
        };
        connector.enabled = connected;
        connector.status = if connected { "connected" } else { "untested" }.to_string();
        connector.last_error = None;
        connector.last_checked_at = connected.then(now_secs);
        self.db.update_mcp_connector(&connector)?;
        Ok(())
    }

    async fn start_inner(
        &self,
        owner_user_id: i64,
        id: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let computer = self.get(owner_user_id, id)?;
        if computer.status == "running" {
            return Ok(computer);
        }
        let spec = self.spec_for(&computer)?;
        self.db
            .set_computer_status(owner_user_id, id, "starting", None, None, None)?;
        match self.runtime.start(&spec).await {
            Ok(()) => {
                self.db.set_computer_status(
                    owner_user_id,
                    id,
                    "running",
                    None,
                    Some(now_secs()),
                    None,
                )?;
                self.sync_connector(owner_user_id, &computer, true)?;
            }
            Err(error) => {
                // The unit may be half-started; clean it up before recording
                // the error. `stop` is idempotent for a missing unit.
                let _ = self.runtime.stop(id, spec.runtime).await;
                let message = error.safe_message();
                self.db.set_computer_status(
                    owner_user_id,
                    id,
                    "error",
                    Some(&message),
                    None,
                    None,
                )?;
                self.sync_connector(owner_user_id, &computer, false)?;
            }
        }
        self.get(owner_user_id, id)
    }

    async fn stop_inner(
        &self,
        owner_user_id: i64,
        id: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let computer = self.get(owner_user_id, id)?;
        if computer.status != "stopped" {
            self.db
                .set_computer_status(owner_user_id, id, "stopping", None, None, None)?;
            let runtime = runtime_kind_or_process(&computer);
            match self.runtime.stop(id, runtime).await {
                Ok(()) => {
                    self.db
                        .set_computer_status(owner_user_id, id, "stopped", None, None, None)?;
                }
                Err(error) => {
                    let message = error.safe_message();
                    self.db.set_computer_status(
                        owner_user_id,
                        id,
                        "error",
                        Some(&message),
                        None,
                        None,
                    )?;
                }
            }
        }
        self.sync_connector(owner_user_id, &computer, false)?;
        self.get(owner_user_id, id)
    }

    pub async fn start(
        &self,
        owner_user_id: i64,
        id: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let _gate = self.op_gate.lock().await;
        self.start_inner(owner_user_id, id).await
    }

    pub async fn stop(&self, owner_user_id: i64, id: &str) -> Result<ComputerRow, SupervisorError> {
        let _gate = self.op_gate.lock().await;
        self.stop_inner(owner_user_id, id).await
    }

    pub async fn restart(
        &self,
        owner_user_id: i64,
        id: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let _gate = self.op_gate.lock().await;
        self.stop_inner(owner_user_id, id).await?;
        self.start_inner(owner_user_id, id).await
    }

    /// Light status refresh (also used by the reaper): ask systemd whether the
    /// unit is really active and persist the correction. `running` units that
    /// died become `error`; `starting` rows older than
    /// [`STARTING_STUCK_SECS`] become `error`; a `stopping` row whose unit is
    /// gone is settled to `stopped`. Connector state follows the correction.
    pub async fn status(
        &self,
        owner_user_id: i64,
        id: &str,
    ) -> Result<ComputerRow, SupervisorError> {
        let computer = self.get(owner_user_id, id)?;
        let runtime = runtime_kind_or_process(&computer);
        match computer.status.as_str() {
            "running" => match self.runtime.is_active(&computer.id, runtime).await {
                Ok(true) => {}
                Ok(false) => {
                    self.db.set_computer_status(
                        owner_user_id,
                        id,
                        "error",
                        Some("云电脑进程已退出（systemd 单元不活跃），请重新启动"),
                        None,
                        None,
                    )?;
                    self.sync_connector(owner_user_id, &computer, false)?;
                    return self.get(owner_user_id, id);
                }
                Err(error) => {
                    tracing::warn!(id, error = %error, "无法查询云电脑单元状态");
                }
            },
            "starting" => {
                let stuck = now_secs().saturating_sub(computer.updated_at) >= STARTING_STUCK_SECS;
                if stuck {
                    // start() itself resolves within its 20 s health window; a
                    // row still `starting` after five minutes is a stuck
                    // attempt (or the zaobot died mid-start).
                    self.db.set_computer_status(
                        owner_user_id,
                        id,
                        "error",
                        Some("云电脑启动超时（超过 5 分钟未就绪），请重新启动"),
                        None,
                        None,
                    )?;
                    self.sync_connector(owner_user_id, &computer, false)?;
                    return self.get(owner_user_id, id);
                }
            }
            "stopping" => match self.runtime.is_active(&computer.id, runtime).await {
                Ok(false) => {
                    // The unit is gone, so the outstanding stop did complete
                    // even if the previous process never wrote the result.
                    self.db
                        .set_computer_status(owner_user_id, id, "stopped", None, None, None)?;
                    self.sync_connector(owner_user_id, &computer, false)?;
                    return self.get(owner_user_id, id);
                }
                Ok(true) => {}
                Err(error) => {
                    tracing::warn!(id, error = %error, "无法查询云电脑单元状态");
                }
            },
            "stopped" | "error" => match self.runtime.is_active(&computer.id, runtime).await {
                Ok(true) => {
                    self.db.set_computer_status(
                        owner_user_id,
                        id,
                        "error",
                        Some("检测到未被面板管理的云电脑进程，请重新启动或停止"),
                        None,
                        None,
                    )?;
                    self.sync_connector(owner_user_id, &computer, false)?;
                    return self.get(owner_user_id, id);
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(id, error = %error, "无法查询云电脑单元状态");
                }
            },
            _ => {}
        }
        Ok(computer)
    }

    /// Update user-editable fields and keep grants/connector names in sync.
    /// Returns `(item, restart_required)`; whitelist/limit changes only take
    /// effect on the next start, so a running computer reports the flag.
    #[allow(clippy::too_many_arguments)]
    pub async fn update(
        &self,
        owner_user_id: i64,
        id: &str,
        name: Option<&str>,
        bot_id: Option<Option<&str>>,
        allowed_hosts: Option<&str>,
        memory_mb: Option<Option<i64>>,
        cpus: Option<Option<f64>>,
    ) -> Result<(ComputerRow, bool), SupervisorError> {
        let _gate = self.op_gate.lock().await;
        let current = self.get(owner_user_id, id)?;
        if let Some(Some(bot_id)) = bot_id {
            self.require_bot(owner_user_id, bot_id)?;
        }
        if let Some(hosts) = allowed_hosts
            && hosts.chars().any(|c| c == '\n' || c == '\r' || c == '\0')
        {
            return Err(SupervisorError::Invalid(
                "allowed_hosts 不能包含换行或控制字符".into(),
            ));
        }
        let restart_required = current.status == "running"
            && (allowed_hosts.is_some_and(|hosts| hosts != current.allowed_hosts)
                || memory_mb.is_some_and(|value| value != current.memory_mb)
                || cpus.is_some_and(|value| value != current.cpus));

        let Some(updated) = self.db.update_computer(
            owner_user_id,
            id,
            name,
            bot_id,
            allowed_hosts,
            memory_mb,
            cpus,
        )?
        else {
            return Err(SupervisorError::NotFound);
        };

        if updated.name != current.name
            && let Some(connector_id) = updated.connector_id.as_deref()
            && let Some(mut connector) = self.db.get_mcp_connector(owner_user_id, connector_id)?
        {
            connector.name = format!("云电脑：{}", updated.name);
            self.db.update_mcp_connector(&connector)?;
        }

        if current.bot_id != updated.bot_id
            && let Some(connector_id) = updated.connector_id.as_deref()
        {
            if let Some(old_bot) = current.bot_id.as_deref() {
                self.db
                    .set_mcp_grant(owner_user_id, connector_id, old_bot, false)?;
            }
            if let Some(new_bot) = updated.bot_id.as_deref() {
                self.db
                    .set_mcp_grant(owner_user_id, connector_id, new_bot, true)?;
            }
        }
        Ok((updated, restart_required))
    }

    /// Stop (unless already stopped), remove the automatic connector and then
    /// the computer row. Deleting the connector first also clears
    /// `computers.connector_id` through the foreign key when a manual delete
    /// happens out of band.
    pub async fn delete(&self, owner_user_id: i64, id: &str) -> Result<(), SupervisorError> {
        let _gate = self.op_gate.lock().await;
        let computer = self.get(owner_user_id, id)?;
        let runtime = runtime_kind_or_process(&computer);
        if computer.status != "stopped" {
            self.runtime.stop(id, runtime).await.map_err(|error| {
                SupervisorError::Invalid(format!("停止云电脑失败：{}", error.safe_message()))
            })?;
        } else if let Err(error) = self.runtime.stop(id, runtime).await {
            // Best-effort wrap-up: an earlier stop may have marked the row
            // stopped while leaving the env file / run directory behind.
            // Cleanup failure must not block deleting the row.
            tracing::warn!(id, error = %error, "删除云电脑时清理运行目录失败");
        }
        if let Some(connector_id) = computer.connector_id.as_deref() {
            self.db.delete_mcp_connector(owner_user_id, connector_id)?;
        }
        if !self.db.delete_computer(owner_user_id, id)? {
            return Err(SupervisorError::NotFound);
        }
        Ok(())
    }

    /// Audit one idle auto-stop. The detail only carries name / id / status and
    /// the idle timeout; never the worker token or the VNC password.
    fn audit_auto_stopped(
        &self,
        computer: &ComputerRow,
        idle_secs: i64,
    ) -> Result<(), SupervisorError> {
        self.db.audit(
            Some(computer.owner_user_id),
            None,
            None,
            "computer_auto_stopped",
            Some(&format!(
                "{} ({}) status=stopped reason=idle idle_secs={idle_secs}",
                computer.name, computer.id
            )),
        )?;
        Ok(())
    }

    /// One reaper pass (ADR-069 §4): reconcile persisted lifecycle rows with
    /// the real runtime and auto-stop idle computers. Runs every 60 s from
    /// [`spawn_reaper`]; tests call it directly. Per-computer failures are
    /// logged and counted, never abort the pass.
    pub async fn reaper_tick(&self) -> Result<ReaperSummary, SupervisorError> {
        // Session deletion cascades the computer row; the automatic connector
        // has no FK to computers, so sweep those orphans on every pass.
        match self.db.delete_orphan_computer_connectors() {
            Ok(0) => {}
            Ok(rows) => tracing::info!(rows, "已清理无主云电脑连接器"),
            Err(error) => tracing::warn!(error = %error, "清理无主云电脑连接器失败"),
        }
        let idle_secs = self.idle_secs();
        let now = now_secs();
        let mut summary = ReaperSummary::default();
        for computer in self.db.list_all_computers()? {
            summary.checked += 1;
            if !matches!(
                computer.status.as_str(),
                "running" | "starting" | "stopping"
            ) {
                continue;
            }

            let before = computer.status.clone();
            let after = match self.status(computer.owner_user_id, &computer.id).await {
                Ok(row) => row,
                Err(SupervisorError::NotFound) => continue,
                Err(error) => {
                    tracing::warn!(id = %computer.id, error = ?error, "云电脑状态核对失败");
                    summary.errors += 1;
                    continue;
                }
            };
            if after.status != before {
                summary.changed += 1;
                if after.status == "error" {
                    summary.errors += 1;
                }
            }
            if after.status != "running" || idle_secs <= 0 {
                continue;
            }

            let idle_since = after
                .last_active_at
                .or(after.last_started_at)
                .unwrap_or(after.updated_at);
            if now.saturating_sub(idle_since) < idle_secs {
                continue;
            }

            // A live viewer always wins over the timestamp; its presence also
            // refreshes activity so the idle clock restarts when it closes.
            if self.viewer_count(&after.id) > 0 {
                self.db
                    .touch_computer_active(after.owner_user_id, &after.id)?;
                continue;
            }

            // Probe browser contexts only once the timestamps say "idle"; a
            // worker with active contexts (bot browsing) counts as activity.
            let health = match self.spec_for(&after) {
                Ok(spec) => self.runtime.health_status(&spec).await,
                Err(error) => {
                    tracing::warn!(id = %after.id, error = ?error, "云电脑空闲检查无法读取运行配置");
                    summary.errors += 1;
                    continue;
                }
            };
            if health.active_contexts > 0 {
                self.db
                    .touch_computer_active(after.owner_user_id, &after.id)?;
                continue;
            }

            // Serialize with user-initiated lifecycle ops, then re-check both
            // the viewer count and the latest row before stopping.
            let _gate = self.op_gate.lock().await;
            if self.viewer_count(&after.id) > 0 {
                self.db
                    .touch_computer_active(after.owner_user_id, &after.id)?;
                continue;
            }
            let Some(fresh) = self.db.get_computer(after.owner_user_id, &after.id)? else {
                continue;
            };
            if fresh.status != "running" {
                continue;
            }
            match self.stop_inner(after.owner_user_id, &after.id).await {
                Ok(row) if row.status == "stopped" => {
                    summary.changed += 1;
                    summary.stopped += 1;
                    if let Err(error) = self.audit_auto_stopped(&fresh, idle_secs) {
                        tracing::warn!(id = %fresh.id, error = ?error, "云电脑自动停止审计写入失败");
                    }
                    tracing::info!(id = %fresh.id, idle_secs, "云电脑空闲超时，已自动停止");
                }
                Ok(row) => {
                    if row.status != "running" {
                        summary.changed += 1;
                    }
                    summary.errors += 1;
                    tracing::warn!(id = %fresh.id, status = %row.status, "云电脑自动停止未成功");
                }
                Err(error) => {
                    summary.errors += 1;
                    tracing::warn!(id = %fresh.id, error = ?error, "云电脑自动停止失败");
                }
            }
        }
        Ok(summary)
    }

    /// Startup reconciliation is the same pass as the reaper. Returns how many
    /// rows changed (kept for callers that only care about corrections).
    pub async fn reconcile(&self) -> Result<usize, SupervisorError> {
        Ok(self.reaper_tick().await?.changed)
    }
}

/// Background reaper: first pass after [`REAPER_FIRST_DELAY_SECS`], then every
/// [`REAPER_INTERVAL_SECS`]. Errors (including a missing runtime user) are
/// logged and never stop the loop or block the zaobot process.
pub fn spawn_reaper(state: crate::state::AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(REAPER_FIRST_DELAY_SECS)).await;
        tracing::info!(
            every_secs = REAPER_INTERVAL_SECS,
            "云电脑 reconcile 与空闲回收已启动"
        );
        loop {
            match state.computers.reaper_tick().await {
                Ok(summary) if summary.changed > 0 || summary.errors > 0 => {
                    tracing::info!(
                        checked = summary.checked,
                        changed = summary.changed,
                        stopped = summary.stopped,
                        errors = summary.errors,
                        "云电脑 reconcile 完成"
                    );
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(error = ?error, "云电脑 reconcile 失败"),
            }
            tokio::time::sleep(Duration::from_secs(REAPER_INTERVAL_SECS)).await;
        }
    });
}

#[cfg(test)]
pub mod testing {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Mutex;

    /// Records start/stop calls and can be told to fail one or both.
    #[derive(Default)]
    pub struct FakeRuntime {
        starts: Mutex<Vec<String>>,
        stops: Mutex<Vec<String>>,
        active: Mutex<HashSet<String>>,
        active_contexts: Mutex<HashMap<String, usize>>,
        fail_start: Mutex<Option<RuntimeError>>,
        fail_stop: Mutex<Option<RuntimeError>>,
    }

    impl FakeRuntime {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn set_fail_start(&self, error: Option<RuntimeError>) {
            *self.fail_start.lock().unwrap_or_else(|e| e.into_inner()) = error;
        }

        pub fn set_fail_stop(&self, error: Option<RuntimeError>) {
            *self.fail_stop.lock().unwrap_or_else(|e| e.into_inner()) = error;
        }

        pub fn set_active(&self, id: &str, active: bool) {
            let mut set = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if active {
                set.insert(id.to_string());
            } else {
                set.remove(id);
            }
        }

        /// Browser contexts the fake worker reports on `/health`.
        pub fn set_active_contexts(&self, id: &str, contexts: usize) {
            self.active_contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.to_string(), contexts);
        }

        pub fn starts(&self) -> Vec<String> {
            self.starts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }

        pub fn stops(&self) -> Vec<String> {
            self.stops.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait]
    impl ComputerRuntime for FakeRuntime {
        async fn start(&self, spec: &ComputerSpec) -> Result<(), RuntimeError> {
            self.starts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(spec.id.clone());
            let failure = self
                .fail_start
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(error) = failure {
                return Err(error);
            }
            self.active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(spec.id.clone());
            Ok(())
        }

        async fn stop(&self, id: &str, _runtime: RuntimeKind) -> Result<(), RuntimeError> {
            self.stops
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(id.to_string());
            self.active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(id);
            let failure = self
                .fail_stop
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(error) = failure {
                return Err(error);
            }
            Ok(())
        }

        async fn is_active(&self, id: &str, _runtime: RuntimeKind) -> Result<bool, RuntimeError> {
            Ok(self
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(id))
        }

        async fn health_status(&self, spec: &ComputerSpec) -> HealthStatus {
            let active = self
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(&spec.id);
            let contexts = self
                .active_contexts
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&spec.id)
                .copied()
                .unwrap_or(0);
            HealthStatus {
                healthy: active,
                active_contexts: contexts,
            }
        }
    }

    /// Test probe: every candidate is free, so allocation is deterministic and
    /// does not bind real sockets.
    pub struct AlwaysFreeProbe;

    impl PortProbe for AlwaysFreeProbe {
        fn port_free(&self, _port: u16) -> bool {
            true
        }

        fn display_free(&self, _display: u32) -> bool {
            true
        }
    }

    /// Records discovery calls and returns a fixed tool list (or a fixed
    /// failure). Route tests use [`Self::failing`] so no socket is opened.
    pub struct FakeSessionDiscovery {
        tools: Mutex<Vec<crate::mcp_client::McpTool>>,
        failure: Mutex<Option<String>>,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl FakeSessionDiscovery {
        pub fn new(tools: Vec<crate::mcp_client::McpTool>) -> Self {
            Self {
                tools: Mutex::new(tools),
                failure: Mutex::new(None),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        pub fn failing(message: &str) -> Self {
            Self {
                tools: Mutex::new(Vec::new()),
                failure: Mutex::new(Some(message.to_string())),
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        pub fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl SessionToolDiscovery for FakeSessionDiscovery {
        async fn discover(
            &self,
            _connector: &zaobot_core::db::McpConnectorRow,
        ) -> Result<Vec<crate::mcp_client::McpTool>, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if let Some(message) = self
                .failure
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(message);
            }
            Ok(self.tools.lock().unwrap_or_else(|e| e.into_inner()).clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{AlwaysFreeProbe, FakeRuntime};
    use super::*;
    use std::collections::{HashMap, VecDeque};
    use std::sync::Mutex;

    fn setup() -> (ComputerSupervisor, Db, Arc<FakeRuntime>, Arc<MasterKey>) {
        let db = Db::open_memory().unwrap();
        let fake = Arc::new(FakeRuntime::new());
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let supervisor = ComputerSupervisor::new(
            db.clone(),
            key.clone(),
            fake.clone(),
            PortAllocator::new(PortRanges::default(), Arc::new(AlwaysFreeProbe)),
        );
        (supervisor, db, fake, key)
    }

    fn setup_with_discovery(
        discovery: Arc<dyn SessionToolDiscovery>,
    ) -> (ComputerSupervisor, Db, Arc<FakeRuntime>, Arc<MasterKey>) {
        let db = Db::open_memory().unwrap();
        let fake = Arc::new(FakeRuntime::new());
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let supervisor = ComputerSupervisor::new_with_discovery(
            db.clone(),
            key.clone(),
            fake.clone(),
            PortAllocator::new(PortRanges::default(), Arc::new(AlwaysFreeProbe)),
            discovery,
        );
        (supervisor, db, fake, key)
    }

    fn discovered_tool(name: &str, read_only: Option<bool>) -> mcp_client::McpTool {
        mcp_client::McpTool {
            name: name.into(),
            description: format!("{name} desc"),
            input_schema: serde_json::json!({"type":"object","properties":{}}),
            read_only,
        }
    }

    fn spec() -> ComputerSpec {
        ComputerSpec {
            id: "cmp_ab12cd34".into(),
            runtime: RuntimeKind::Process,
            display: ":120".into(),
            mcp_port: 8800,
            vnc_port: 6080,
            rfb_port: 5900,
            allowed_hosts: "example.com, *.example.org".into(),
            memory_mb: 1024,
            cpus: 1.0,
            token: "0123456789abcdef0123456789abcdef".into(),
            vnc_password: "Abcd2345".into(),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-computer-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn slot_row(display: &str, mcp: i64, vnc: i64, rfb: i64) -> ComputerRow {
        ComputerRow {
            id: format!("cmp_{display}"),
            owner_user_id: 1,
            bot_id: None,
            session_id: None,
            name: "fixture".into(),
            runtime: "process".into(),
            status: "stopped".into(),
            display: Some(display.into()),
            mcp_port: Some(mcp),
            vnc_port: Some(vnc),
            rfb_port: Some(rfb),
            connector_id: None,
            allowed_hosts: String::new(),
            memory_mb: None,
            cpus: None,
            vnc_password_enc: None,
            last_started_at: None,
            last_active_at: None,
            last_error: None,
            created_at: 1,
            updated_at: 1,
        }
    }

    #[tokio::test]
    async fn create_allocates_slots_connector_token_and_grant() {
        let (supervisor, db, _fake, key) = setup();
        let user = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        let other = db.create_user("b", "h", false).unwrap();

        let computer = supervisor
            .create(
                user,
                "工作台",
                Some(&bot.id),
                "process",
                "example.com, *.example.org",
                None,
                None,
            )
            .await
            .unwrap();
        assert!(computer.id.starts_with("cmp_"));
        assert_eq!(computer.status, "stopped");
        assert_eq!(computer.display.as_deref(), Some(":120"));
        assert_eq!(computer.mcp_port, Some(8800));
        assert_eq!(computer.vnc_port, Some(6080));
        assert_eq!(computer.rfb_port, Some(5900));
        assert_eq!(computer.memory_mb, Some(DEFAULT_MEMORY_MB));
        assert_eq!(computer.cpus, Some(DEFAULT_CPUS));
        assert_eq!(computer.allowed_hosts, "example.com, *.example.org");

        let connector_id = computer.connector_id.as_deref().unwrap();
        let connector = db.get_mcp_connector(user, connector_id).unwrap().unwrap();
        assert_eq!(connector.owner_kind, "computer");
        assert_eq!(connector.owner_ref.as_deref(), Some(computer.id.as_str()));
        assert_eq!(connector.auth_mode, "bearer");
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");
        assert_eq!(
            connector.endpoint,
            format!("http://127.0.0.1:{}/mcp", computer.mcp_port.unwrap())
        );

        let auth = mcp_client::decrypt_auth(
            &key,
            &connector.auth_mode,
            connector.credential_enc.as_deref(),
        )
        .unwrap();
        let McpAuth::Bearer(token) = auth else {
            panic!("自动连接器必须是 bearer");
        };
        assert_eq!(token.len(), 32, "token 是 32 hex");
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));

        let password = supervisor.viewer_password(user, &computer.id).unwrap();
        assert_eq!(password.len(), 8, "x11vnc 只取前 8 位");
        assert!(password.chars().all(|c| c.is_ascii_alphanumeric()));

        let grants = db.list_mcp_grants(user, connector_id).unwrap().unwrap();
        assert!(
            grants
                .iter()
                .any(|grant| grant.bot_id == bot.id && grant.enabled),
            "绑定 Bot 时必须自动授权"
        );
        assert!(
            db.list_manual_mcp_connectors(user).unwrap().is_empty(),
            "自动连接器不能出现在 manual 列表"
        );

        // Another user's Bot cannot be bound.
        let other_bot = db.ensure_default_bot(other).unwrap();
        let error = supervisor
            .create(other, "偷绑", Some(&bot.id), "process", "", None, None)
            .await;
        assert!(matches!(error, Err(SupervisorError::Invalid(_))));
        let error = supervisor
            .create(
                user,
                "偷绑2",
                Some(&other_bot.id),
                "process",
                "",
                None,
                None,
            )
            .await;
        assert!(matches!(error, Err(SupervisorError::Invalid(_))));
    }

    #[tokio::test]
    async fn start_stop_restart_with_fake_runtime() {
        let (supervisor, db, fake, _key) = setup();
        let user = db.create_user("a", "h", false).unwrap();
        let computer = supervisor
            .create(user, "桌面", None, "process", "example.com", None, None)
            .await
            .unwrap();
        let connector_id = computer.connector_id.clone().unwrap();

        let started = supervisor.start(user, &computer.id).await.unwrap();
        assert_eq!(started.status, "running");
        assert!(started.last_started_at.is_some());
        assert_eq!(fake.starts(), vec![computer.id.clone()]);
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert!(connector.enabled);
        assert_eq!(connector.status, "connected");
        assert!(connector.last_checked_at.is_some());

        let stopped = supervisor.stop(user, &computer.id).await.unwrap();
        assert_eq!(stopped.status, "stopped");
        assert_eq!(fake.stops(), vec![computer.id.clone()]);
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");
        assert!(connector.last_checked_at.is_none());

        let restarted = supervisor.restart(user, &computer.id).await.unwrap();
        assert_eq!(restarted.status, "running");
        assert_eq!(fake.starts().len(), 2, "restart 必须再启动一次");
        assert_eq!(
            fake.stops().len(),
            1,
            "已经 stopped 的电脑 restart 不再重复 stop"
        );

        // Starting an already running computer is a no-op.
        let again = supervisor.start(user, &computer.id).await.unwrap();
        assert_eq!(again.status, "running");
        assert_eq!(fake.starts().len(), 2);
    }

    #[tokio::test]
    async fn start_failure_and_unavailable_clean_up() {
        let (supervisor, db, fake, _key) = setup();
        let user = db.create_user("a", "h", false).unwrap();
        let computer = supervisor
            .create(user, "桌面", None, "process", "", None, None)
            .await
            .unwrap();
        let connector_id = computer.connector_id.clone().unwrap();

        fake.set_fail_start(Some(RuntimeError::Unavailable(
            "云电脑运行用户 `zao-computer` 不存在。请创建专用低权限用户后重试".into(),
        )));
        let item = supervisor.start(user, &computer.id).await.unwrap();
        assert_eq!(item.status, "error");
        assert!(
            item.last_error
                .as_deref()
                .unwrap_or("")
                .contains("zao-computer"),
            "hint 必须进入 last_error"
        );
        assert_eq!(fake.stops(), vec![computer.id.clone()], "失败必须清理单元");
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");

        fake.set_fail_start(Some(RuntimeError::Failed("worker 启动失败".into())));
        fake.set_fail_stop(None);
        let item = supervisor.start(user, &computer.id).await.unwrap();
        assert_eq!(item.status, "error");
        assert_eq!(item.last_error.as_deref(), Some("worker 启动失败"));
        assert_eq!(fake.stops().len(), 2);
    }

    #[tokio::test]
    async fn update_rebinds_grants_and_reports_restart_required() {
        let (supervisor, db, fake, _key) = setup();
        let user = db.create_user("a", "h", false).unwrap();
        let bot1 = db.ensure_default_bot(user).unwrap();
        let computer = supervisor
            .create(
                user,
                "原名字",
                Some(&bot1.id),
                "process",
                "old.example",
                None,
                None,
            )
            .await
            .unwrap();
        let connector_id = computer.connector_id.clone().unwrap();
        supervisor.start(user, &computer.id).await.unwrap();

        let (updated, restart_required) = supervisor
            .update(
                user,
                &computer.id,
                Some("新名字"),
                None,
                Some("new.example, *.new.example"),
                None,
                None,
            )
            .await
            .unwrap();
        assert_eq!(updated.name, "新名字");
        assert_eq!(updated.bot_id.as_deref(), Some(bot1.id.as_str()));
        assert!(restart_required, "运行中改白名单必须提示重启");

        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert_eq!(connector.name, "云电脑：新名字");
        let grants = db.list_mcp_grants(user, &connector_id).unwrap().unwrap();
        assert!(
            grants
                .iter()
                .any(|grant| grant.bot_id == bot1.id && grant.enabled),
            "Bot 授权必须保持启用"
        );
        // Explicit null unbinds and revokes the current grant.
        let (unbound, restart_required) = supervisor
            .update(user, &computer.id, None, Some(None), None, None, None)
            .await
            .unwrap();
        assert!(unbound.bot_id.is_none());
        assert!(!restart_required);
        let grants = db.list_mcp_grants(user, &connector_id).unwrap().unwrap();
        assert!(
            grants.iter().all(|grant| !grant.enabled),
            "解绑必须撤销授权"
        );
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert_eq!(connector.status, "connected", "改绑不影响连接器状态");
        assert_eq!(fake.starts().len(), 1);
    }

    #[tokio::test]
    async fn view_status_refresh_and_delete_remove_connector() {
        let (supervisor, db, fake, _key) = setup();
        let user = db.create_user("a", "h", false).unwrap();
        let other = db.create_user("b", "h", false).unwrap();
        let computer = supervisor
            .create(user, "桌面", None, "process", "", None, None)
            .await
            .unwrap();
        let connector_id = computer.connector_id.clone().unwrap();
        let password = supervisor.viewer_password(user, &computer.id).unwrap();
        assert_eq!(password.len(), 8);
        assert!(
            supervisor.viewer_password(other, &computer.id).is_err(),
            "跨用户不能读取 VNC 密码"
        );

        supervisor.start(user, &computer.id).await.unwrap();
        fake.set_active(&computer.id, false);
        let refreshed = supervisor.status(user, &computer.id).await.unwrap();
        assert_eq!(refreshed.status, "error");
        assert!(
            refreshed
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("已退出")
        );
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");

        fake.set_active(&computer.id, true);
        let refreshed = supervisor.status(user, &computer.id).await.unwrap();
        assert_eq!(refreshed.status, "error", "残留进程也必须标记异常");
        assert!(
            refreshed
                .last_error
                .as_deref()
                .unwrap_or("")
                .contains("未被面板管理")
        );

        // Restart recovers, then delete removes connector and row.
        supervisor.start(user, &computer.id).await.unwrap();
        supervisor.delete(user, &computer.id).await.unwrap();
        assert!(
            db.get_computer(user, &computer.id).unwrap().is_none(),
            "删除必须移除电脑"
        );
        assert!(
            db.get_mcp_connector(user, &connector_id).unwrap().is_none(),
            "删除电脑必须移除自动连接器"
        );
        assert!(fake.stops().iter().any(|id| id == &computer.id));
        assert!(supervisor.delete(user, &computer.id).await.is_err());
    }

    #[tokio::test]
    async fn delete_cleans_up_leftover_run_dir_for_stopped_computer() {
        let db = Db::open_memory().unwrap();
        let user = db.create_user("a", "h", false).unwrap();
        let env_root = temp_dir("delete-envroot");
        let worker = worker_dir_with_server();
        let runtime = Arc::new(runtime_with(
            Arc::new(FakeExecutor::default()),
            true,
            worker.clone(),
            env_root.clone(),
        ));
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let supervisor = ComputerSupervisor::new(
            db.clone(),
            key,
            runtime,
            PortAllocator::new(PortRanges::default(), Arc::new(AlwaysFreeProbe)),
        );
        let computer = supervisor
            .create(user, "桌面", None, "process", "", None, None)
            .await
            .unwrap();
        // Simulate an earlier stop that marked the row stopped but left the
        // run directory behind.
        let run_dir = env_root.join(&computer.id);
        std::fs::create_dir_all(&run_dir).unwrap();
        assert!(run_dir.is_dir());

        supervisor.delete(user, &computer.id).await.unwrap();
        assert!(
            !run_dir.exists(),
            "delete 收尾必须删除已停止电脑的空工作目录"
        );
        assert!(env_root.is_dir(), "父目录必须保留");

        let _ = std::fs::remove_dir_all(&worker);
        let _ = std::fs::remove_dir_all(&env_root);
    }

    // ---------- session computers ----------

    #[test]
    fn session_computer_name_cleans_controls_and_caps_length() {
        assert_eq!(session_computer_name(""), "对话专用电脑");
        assert_eq!(session_computer_name(" \n\t "), "对话专用电脑");
        assert_eq!(session_computer_name("磁盘\n检查"), "对话 · 磁盘检查");
        let long = "字".repeat(80);
        let name = session_computer_name(&long);
        assert_eq!(name.chars().count(), SESSION_COMPUTER_NAME_MAX);
        assert!(name.starts_with(SESSION_COMPUTER_NAME_PREFIX));
    }

    #[tokio::test]
    async fn ensure_session_computer_creates_starts_and_discovers_tools() {
        let discovery = Arc::new(super::testing::FakeSessionDiscovery::new(vec![
            discovered_tool("browser_open", Some(true)),
            discovered_tool("browser_click", Some(false)),
        ]));
        let (supervisor, db, fake, _key) = setup_with_discovery(discovery.clone());
        let user = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        let session = db
            .create_agent_session_for_bot(user, "磁盘\n检查", None, &bot.id)
            .unwrap();

        let computer = supervisor
            .ensure_session_computer_ready(user, &bot.id, &session.id, &session.title)
            .await
            .unwrap();
        assert_eq!(computer.session_id.as_deref(), Some(session.id.as_str()));
        // The stored session title already flattened the newline to a space.
        assert_eq!(computer.name, "对话 · 磁盘 检查");
        assert_eq!(computer.status, "running");
        assert_eq!(fake.starts(), vec![computer.id.clone()]);
        let connector_id = computer.connector_id.clone().unwrap();
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert_eq!(connector.owner_kind, "computer");
        assert_eq!(connector.owner_ref.as_deref(), Some(computer.id.as_str()));
        assert!(connector.enabled);
        assert_eq!(connector.status, "connected");
        let tools = db.list_mcp_connector_tools(user, &connector_id).unwrap();
        assert_eq!(tools.len(), 2);
        assert!(tools.iter().all(|tool| tool.allowed), "默认 allowed=1");
        assert_eq!(discovery.calls(), 1);

        // Second ensure reuses the same row, does not start twice and does not
        // re-discover a connected connector.
        let again = supervisor
            .ensure_session_computer_ready(user, &bot.id, &session.id, &session.title)
            .await
            .unwrap();
        assert_eq!(again.id, computer.id);
        assert_eq!(db.list_computers(user).unwrap().len(), 1);
        assert_eq!(fake.starts(), vec![computer.id.clone()]);
        assert_eq!(discovery.calls(), 1);
    }

    #[tokio::test]
    async fn session_computer_discovery_and_start_failures_are_non_blocking() {
        let discovery = Arc::new(super::testing::FakeSessionDiscovery::failing("MCP 未就绪"));
        let (supervisor, db, fake, _key) = setup_with_discovery(discovery.clone());
        let user = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        let session = db
            .create_agent_session_for_bot(user, "发现失败", None, &bot.id)
            .unwrap();
        let computer = supervisor
            .ensure_session_computer_ready(user, &bot.id, &session.id, &session.title)
            .await
            .expect("发现失败不能阻断 ensure");
        let connector_id = computer.connector_id.clone().unwrap();
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert_eq!(connector.status, "error");
        assert_eq!(connector.last_error.as_deref(), Some("MCP 未就绪"));
        assert_eq!(discovery.calls(), 1);

        // A runtime start failure also only lands on the row.
        let session = db
            .create_agent_session_for_bot(user, "启动失败", None, &bot.id)
            .unwrap();
        fake.set_fail_start(Some(RuntimeError::Failed("systemd 不可用".into())));
        let failed = supervisor
            .ensure_session_computer_ready(user, &bot.id, &session.id, &session.title)
            .await
            .expect("启动失败不能阻断 ensure");
        assert_eq!(failed.status, "error");
        assert_eq!(failed.last_error.as_deref(), Some("systemd 不可用"));
        assert_eq!(discovery.calls(), 1, "启动失败不做工具发现");
    }

    #[tokio::test]
    async fn cleanup_session_computer_stops_runtime_and_removes_connector() {
        let discovery = Arc::new(super::testing::FakeSessionDiscovery::new(Vec::new()));
        let (supervisor, db, fake, _key) = setup_with_discovery(discovery);
        let user = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        let session = db
            .create_agent_session_for_bot(user, "清理", None, &bot.id)
            .unwrap();
        let computer = supervisor
            .ensure_session_computer_ready(user, &bot.id, &session.id, &session.title)
            .await
            .unwrap();
        let connector_id = computer.connector_id.clone().unwrap();

        // Session deletion cascades the computer row; cleanup still stops the
        // runtime and removes the connector (which has no FK to computers).
        assert!(db.delete_agent_session(&session.id).unwrap());
        assert!(db.get_computer(user, &computer.id).unwrap().is_none());
        supervisor.cleanup_session_computer(&computer).await;
        assert_eq!(fake.stops(), vec![computer.id.clone()]);
        assert!(db.get_mcp_connector(user, &connector_id).unwrap().is_none());
    }

    #[tokio::test]
    async fn reaper_removes_orphan_computer_connectors() {
        let (supervisor, db, _fake, _key) = setup();
        let user = db.create_user("a", "h", false).unwrap();
        let bot = db.ensure_default_bot(user).unwrap();
        let session = db
            .create_agent_session_for_bot(user, "孤儿", None, &bot.id)
            .unwrap();
        let computer = db
            .create_computer(
                user,
                "对话 · 孤儿",
                Some(&bot.id),
                Some(&session.id),
                "process",
                ":120",
                8800,
                6080,
                5900,
                None,
                "",
                None,
                None,
                None,
            )
            .unwrap();
        let connector = db
            .create_computer_connector(
                user,
                &computer.id,
                "云电脑：孤儿",
                "http://127.0.0.1:8800/mcp",
                b"ciphertext",
            )
            .unwrap();
        db.set_computer_connector(user, &computer.id, &connector.id)
            .unwrap();
        db.delete_agent_session(&session.id).unwrap();
        assert!(db.get_mcp_connector(user, &connector.id).unwrap().is_some());
        supervisor.reaper_tick().await.unwrap();
        assert!(
            db.get_mcp_connector(user, &connector.id).unwrap().is_none(),
            "reaper 必须清理会话级联后留下的连接器"
        );
    }

    // ---------- health probe / viewer tracking / reaper ----------

    #[test]
    fn idle_config_falls_back_to_default() {
        assert_eq!(parse_idle_secs(None), DEFAULT_IDLE_SECS);
        assert_eq!(parse_idle_secs(Some("0")), 0, "0 表示禁用");
        assert_eq!(parse_idle_secs(Some(" 90 ")), 90);
        assert_eq!(parse_idle_secs(Some("abc")), DEFAULT_IDLE_SECS);
        assert_eq!(parse_idle_secs(Some("-1")), DEFAULT_IDLE_SECS);
        assert_eq!(parse_idle_secs(Some("")), DEFAULT_IDLE_SECS);
    }

    /// Tiny loopback HTTP server for `HttpHealthProbe`; answers every request
    /// with one fixed status line + JSON body.
    async fn serve_health(status: &'static str, body: &'static str) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    use tokio::io::{AsyncReadExt, AsyncWriteExt};
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer).await;
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        port
    }

    #[tokio::test]
    async fn http_health_probe_parses_active_contexts_and_failures() {
        let probe = HttpHealthProbe::new();

        let port = serve_health("200 OK", r#"{"status":"ok","activeContexts":3}"#).await;
        let status = probe.check(port, "token").await;
        assert!(status.healthy);
        assert_eq!(status.active_contexts, 3);

        let port = serve_health("200 OK", r#"{"status":"ok"}"#).await;
        let status = probe.check(port, "token").await;
        assert!(status.healthy);
        assert_eq!(status.active_contexts, 0, "缺失 activeContexts 按 0");

        let port = serve_health("200 OK", "not-json").await;
        let status = probe.check(port, "token").await;
        assert!(!status.healthy, "2xx 但不符合 JSON 契约不算健康");
        assert_eq!(status.active_contexts, 0);

        let port = serve_health("500 Internal Server Error", r#"{"activeContexts":9}"#).await;
        let status = probe.check(port, "token").await;
        assert!(!status.healthy, "非 2xx 必须 unhealthy");
        assert_eq!(status.active_contexts, 0);

        // Nothing listening → request failure.
        let port = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let status = probe.check(port, "token").await;
        assert!(!status.healthy);
        assert_eq!(status.active_contexts, 0);
    }

    #[tokio::test]
    async fn viewer_counts_keep_idle_computers_running() {
        let (supervisor, db, fake, _key) = setup();
        supervisor.set_idle_secs(60);
        let user = db.create_user("a", "h", false).unwrap();
        let computer = supervisor
            .create(user, "桌面", None, "process", "", None, None)
            .await
            .unwrap();
        supervisor.start(user, &computer.id).await.unwrap();
        let old = now_secs() - 3600;
        db.set_computer_status(user, &computer.id, "running", None, None, Some(old))
            .unwrap();

        assert_eq!(supervisor.viewer_count(&computer.id), 0);
        supervisor.viewer_connected(&computer.id);
        supervisor.viewer_connected(&computer.id);
        assert_eq!(supervisor.viewer_count(&computer.id), 2);

        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.stopped, 0, "有查看器时不能自动停止");
        assert_eq!(summary.changed, 0);
        assert!(fake.stops().is_empty());
        let row = db.get_computer(user, &computer.id).unwrap().unwrap();
        assert_eq!(row.status, "running");
        assert!(
            row.last_active_at.unwrap() > old,
            "查看器在线必须刷新活动时间"
        );

        supervisor.viewer_disconnected(&computer.id);
        assert_eq!(supervisor.viewer_count(&computer.id), 1);
        supervisor.viewer_disconnected(&computer.id);
        supervisor.viewer_disconnected(&computer.id);
        assert_eq!(
            supervisor.viewer_count(&computer.id),
            0,
            "多余 disconnect 不得下溢"
        );
    }

    #[tokio::test]
    async fn reaper_auto_stops_idle_computer_and_audits() {
        let (supervisor, db, fake, _key) = setup();
        supervisor.set_idle_secs(60);
        let user = db.create_user("a", "h", false).unwrap();
        let computer = supervisor
            .create(user, "工作台", None, "process", "", None, None)
            .await
            .unwrap();
        let connector_id = computer.connector_id.clone().unwrap();
        supervisor.start(user, &computer.id).await.unwrap();
        let password = supervisor.viewer_password(user, &computer.id).unwrap();
        let old = now_secs() - 3600;
        db.set_computer_status(user, &computer.id, "running", None, None, Some(old))
            .unwrap();

        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.checked, 1);
        assert_eq!(summary.changed, 1);
        assert_eq!(summary.stopped, 1);
        assert_eq!(summary.errors, 0);
        assert_eq!(fake.stops(), vec![computer.id.clone()]);

        let row = db.get_computer(user, &computer.id).unwrap().unwrap();
        assert_eq!(row.status, "stopped");
        assert!(row.last_error.is_none());
        let connector = db.get_mcp_connector(user, &connector_id).unwrap().unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");

        let audits = db.recent_audit(20).unwrap();
        let audit = audits
            .iter()
            .find(|row| row.action == "computer_auto_stopped")
            .expect("自动停止必须写审计");
        let detail = audit.detail.as_deref().unwrap_or("");
        assert!(detail.contains(&computer.id), "{detail}");
        assert!(detail.contains("idle"), "{detail}");
        assert!(!detail.contains(&password), "审计不能包含 VNC 密码");
        assert!(!detail.contains("BROWSER_TOKEN"));

        // A stopped computer is skipped by later passes.
        let again = supervisor.reaper_tick().await.unwrap();
        assert_eq!(again.stopped, 0);
        assert_eq!(fake.stops().len(), 1);
    }

    #[tokio::test]
    async fn reaper_skips_active_contexts_and_honours_disabled_idle() {
        let (supervisor, db, fake, _key) = setup();
        supervisor.set_idle_secs(60);
        let user = db.create_user("a", "h", false).unwrap();
        let computer = supervisor
            .create(user, "桌面", None, "process", "", None, None)
            .await
            .unwrap();
        supervisor.start(user, &computer.id).await.unwrap();
        let old = now_secs() - 3600;
        db.set_computer_status(user, &computer.id, "running", None, None, Some(old))
            .unwrap();

        fake.set_active_contexts(&computer.id, 1);
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.stopped, 0, "有活跃浏览器 context 时不能停止");
        assert!(fake.stops().is_empty());
        let row = db.get_computer(user, &computer.id).unwrap().unwrap();
        assert!(
            row.last_active_at.unwrap() > old,
            "活跃 context 必须刷新活动时间"
        );

        fake.set_active_contexts(&computer.id, 0);
        db.set_computer_status(user, &computer.id, "running", None, None, Some(old))
            .unwrap();
        supervisor.set_idle_secs(0);
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.stopped, 0, "idle=0 禁用自动停止");
        assert!(fake.stops().is_empty());
        let row = db.get_computer(user, &computer.id).unwrap().unwrap();
        assert_eq!(row.status, "running");

        // Re-enabling idle reaps the same row (activity is still old).
        supervisor.set_idle_secs(60);
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.stopped, 1);
        assert_eq!(fake.stops(), vec![computer.id.clone()]);
    }

    /// Force one row into `status` with an old `updated_at` (test helper; the
    /// SQL guard is scoped so no DB lock is held across an await).
    fn force_computer_age(db: &Db, id: &str, status: &str, updated_at: i64) {
        let conn = db.conn().unwrap();
        conn.execute(
            &format!(
                "UPDATE computers SET status = '{status}', updated_at = {updated_at} WHERE id = '{id}'"
            ),
            [],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn reaper_reconciles_runtime_and_stuck_starting() {
        let (supervisor, db, fake, _key) = setup();
        // One computer per user: the per-user quota is three.
        let user_a = db.create_user("a", "h", false).unwrap();
        let user_b = db.create_user("b", "h", false).unwrap();
        let user_c = db.create_user("c", "h", false).unwrap();
        let user_d = db.create_user("d", "h", false).unwrap();
        let user_e = db.create_user("e", "h", false).unwrap();

        // Healthy running computer: untouched.
        let healthy = supervisor
            .create(user_a, "正常", None, "process", "", None, None)
            .await
            .unwrap();
        supervisor.start(user_a, &healthy.id).await.unwrap();
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.changed, 0);
        let row = db.get_computer(user_a, &healthy.id).unwrap().unwrap();
        assert_eq!(row.status, "running");

        // Runtime inactive → error + connector disabled.
        let dead = supervisor
            .create(user_b, "已退出", None, "process", "", None, None)
            .await
            .unwrap();
        let dead_connector = dead.connector_id.clone().unwrap();
        supervisor.start(user_b, &dead.id).await.unwrap();
        fake.set_active(&dead.id, false);
        let summary = supervisor.reaper_tick().await.unwrap();
        assert!(summary.errors >= 1);
        assert!(summary.changed >= 1);
        let row = db.get_computer(user_b, &dead.id).unwrap().unwrap();
        assert_eq!(row.status, "error");
        assert!(row.last_error.as_deref().unwrap_or("").contains("已退出"));
        let connector = db
            .get_mcp_connector(user_b, &dead_connector)
            .unwrap()
            .unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");

        // `stopping` whose unit is gone settles to stopped.
        let stopping = supervisor
            .create(user_c, "停止中", None, "process", "", None, None)
            .await
            .unwrap();
        supervisor.start(user_c, &stopping.id).await.unwrap();
        db.set_computer_status(user_c, &stopping.id, "stopping", None, None, None)
            .unwrap();
        fake.set_active(&stopping.id, false);
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.changed, 1);
        let row = db.get_computer(user_c, &stopping.id).unwrap().unwrap();
        assert_eq!(row.status, "stopped");

        // A `starting` row older than the stuck threshold becomes error.
        let stuck = supervisor
            .create(user_d, "卡住", None, "process", "", None, None)
            .await
            .unwrap();
        let stuck_connector = stuck.connector_id.clone().unwrap();
        supervisor.start(user_d, &stuck.id).await.unwrap();
        force_computer_age(
            &db,
            &stuck.id,
            "starting",
            now_secs() - (STARTING_STUCK_SECS + 60),
        );
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.errors, 1);
        let row = db.get_computer(user_d, &stuck.id).unwrap().unwrap();
        assert_eq!(row.status, "error");
        assert!(row.last_error.as_deref().unwrap_or("").contains("启动超时"));
        let connector = db
            .get_mcp_connector(user_d, &stuck_connector)
            .unwrap()
            .unwrap();
        assert!(!connector.enabled);
        assert_eq!(connector.status, "untested");

        // A fresh `starting` row is left to the in-flight start.
        let fresh = supervisor
            .create(user_e, "启动中", None, "process", "", None, None)
            .await
            .unwrap();
        db.set_computer_status(user_e, &fresh.id, "starting", None, None, None)
            .unwrap();
        let summary = supervisor.reaper_tick().await.unwrap();
        assert_eq!(summary.errors, 0);
        let row = db.get_computer(user_e, &fresh.id).unwrap().unwrap();
        assert_eq!(row.status, "starting");
    }

    #[test]
    fn port_allocator_skips_conflicts_and_reports_exhaustion() {
        let ranges = PortRanges {
            mcp_start: 8800,
            mcp_end: 8801,
            vnc_start: 6080,
            vnc_end: 6081,
            rfb_start: 5900,
            rfb_end: 5901,
            display_start: 120,
            display_end: 121,
        };
        let allocator = PortAllocator::new(ranges, Arc::new(AlwaysFreeProbe));
        let used = UsedSlots::from_computers(&[slot_row(":120", 8800, 6080, 5900)]);
        let allocation = allocator.allocate(&used).unwrap();
        assert_eq!(
            allocation,
            Allocation {
                display: ":121".into(),
                mcp_port: 8801,
                vnc_port: 6081,
                rfb_port: 5901,
            }
        );

        let full = UsedSlots::from_computers(&[
            slot_row(":120", 8800, 6080, 5900),
            slot_row(":121", 8801, 6081, 5901),
        ]);
        let error = allocator.allocate(&full).unwrap_err();
        assert!(error.contains("已用尽"), "{error}");

        // A port that is already bound (probe says no) is skipped.
        struct ProbeDenies8800;
        impl PortProbe for ProbeDenies8800 {
            fn port_free(&self, port: u16) -> bool {
                port != 8800
            }
            fn display_free(&self, _display: u32) -> bool {
                true
            }
        }
        let allocator = PortAllocator::new(ranges, Arc::new(ProbeDenies8800));
        let allocation = allocator.allocate(&UsedSlots::default()).unwrap();
        assert_eq!(allocation.mcp_port, 8801);
    }

    #[test]
    fn env_contents_include_all_worker_variables_and_0600_mode() {
        let spec = spec();
        let contents = build_env_contents(&spec, "/usr/bin/chromium").unwrap();
        for line in [
            "BROWSER_TOKEN=0123456789abcdef0123456789abcdef",
            "BROWSER_ALLOWED_HOSTS=example.com, *.example.org",
            "BROWSER_NO_SANDBOX=1",
            "BROWSER_CHROMIUM=/usr/bin/chromium",
            "BROWSER_BIND=127.0.0.1",
            "BROWSER_PORT=8800",
            "COMPUTER_ENABLE_DESKTOP=1",
            "COMPUTER_DISPLAY=:120",
            "COMPUTER_VNC_PORT=6080",
            "COMPUTER_VNC_RFB_PORT=5900",
            "COMPUTER_VNC_BIND=127.0.0.1",
            "COMPUTER_VNC_PASSWORD=Abcd2345",
        ] {
            assert!(
                contents.lines().any(|candidate| candidate == line),
                "env 缺少 {line}:\n{contents}"
            );
        }
        assert!(contents.ends_with('\n'));

        let dir = temp_dir("env");
        let path = dir.join("cmp_ab12cd34.env");
        write_env_file(&path, &contents).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), contents);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "env 文件必须是 0600");
            let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o700, "运行目录必须是 0700");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn env_contents_reject_control_characters() {
        let mut spec = spec();
        spec.vnc_password = "abcd\nefgh".into();
        let error = build_env_contents(&spec, "/usr/bin/chromium").unwrap_err();
        assert!(
            error.safe_message().contains("COMPUTER_VNC_PASSWORD"),
            "{error}"
        );

        let mut spec = self::spec();
        spec.allowed_hosts = "example.com\rX".into();
        assert!(build_env_contents(&spec, "/usr/bin/chromium").is_err());

        let mut spec = self::spec();
        spec.token = "abc\0def".into();
        assert!(build_env_contents(&spec, "/usr/bin/chromium").is_err());

        let mut spec = self::spec();
        spec.id = "../escape".into();
        assert!(build_env_contents(&spec, "/usr/bin/chromium").is_err());
    }

    #[test]
    fn systemd_run_args_are_fixed() {
        let config = ProcessRuntimeConfig {
            user: "zao-computer".into(),
            worker_dir: PathBuf::from("/opt/zao/workers/browser"),
            node: "node".into(),
            env_root: PathBuf::from("/run/zao/computers"),
            chromium: "/usr/bin/chromium".into(),
            health_timeout: Duration::from_secs(20),
            health_interval: Duration::from_millis(500),
        };
        let args = systemd_run_args(&config, &spec());
        let expected = vec![
            "--unit=zao-computer-cmp_ab12cd34",
            "--collect",
            "--uid=zao-computer",
            "--gid=zao-computer",
            "--property=EnvironmentFile=/run/zao/computers/cmp_ab12cd34.env",
            "--property=MemoryMax=1024M",
            "--property=CPUQuota=100%",
            "--property=TasksMax=512",
            "--property=NoNewPrivileges=yes",
            "--property=PrivateTmp=yes",
            "--property=ProtectSystem=strict",
            "--property=ProtectHome=read-only",
            "--property=ReadWritePaths=/run/zao/computers/cmp_ab12cd34",
            "--property=KillMode=control-group",
            "node",
            "/opt/zao/workers/browser/server.mjs",
        ];
        assert_eq!(
            args,
            expected.into_iter().map(str::to_string).collect::<Vec<_>>()
        );

        // CPUQuota tracks the stored cpus value: 0.5 → 50%, 2.5 → 250%,
        // and a corrupt/oversized value caps at 800%.
        for (cpus, quota) in [
            (0.5, "--property=CPUQuota=50%"),
            (2.5, "--property=CPUQuota=250%"),
        ] {
            let mut spec = spec();
            spec.cpus = cpus;
            let args = systemd_run_args(&config, &spec);
            assert!(
                args.iter().any(|arg| arg == quota),
                "cpus={cpus} 时缺少 {quota}: {args:?}"
            );
        }
        assert_eq!(cpu_quota_percent(0.15), 15);
        assert_eq!(cpu_quota_percent(9.0), 800);
        assert_eq!(cpu_quota_percent(0.0), 1);
        assert_eq!(cpu_quota_percent(f64::NAN), 1);
    }

    // ---------- ProcessRuntime with fake executor / health ----------

    #[derive(Default)]
    struct FakeExecutor {
        calls: Mutex<Vec<(String, Vec<String>)>>,
        responses: Mutex<HashMap<String, VecDeque<std::io::Result<CommandOutput>>>>,
    }

    impl FakeExecutor {
        fn push(&self, program: &str, result: std::io::Result<CommandOutput>) {
            self.responses
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(program.to_string())
                .or_default()
                .push_back(result);
        }

        fn calls(&self) -> Vec<(String, Vec<String>)> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    fn ok_output(stdout: &str) -> CommandOutput {
        CommandOutput {
            success: true,
            code: Some(0),
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    fn failed_output() -> CommandOutput {
        CommandOutput {
            success: false,
            code: Some(1),
            stdout: String::new(),
            stderr: "boom".into(),
        }
    }

    #[async_trait]
    impl CommandExecutor for FakeExecutor {
        async fn run(&self, program: &str, args: &[String]) -> std::io::Result<CommandOutput> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((program.to_string(), args.to_vec()));
            let mut responses = self.responses.lock().unwrap_or_else(|e| e.into_inner());
            match responses
                .get_mut(program)
                .and_then(|queue| queue.pop_front())
            {
                Some(result) => result,
                None => Ok(ok_output("")),
            }
        }
    }

    struct FakeHealth {
        status: HealthStatus,
    }

    #[async_trait]
    impl HealthProbe for FakeHealth {
        async fn check(&self, _port: u16, _token: &str) -> HealthStatus {
            self.status
        }
    }

    fn runtime_with(
        executor: Arc<FakeExecutor>,
        health_ok: bool,
        worker_dir: PathBuf,
        env_root: PathBuf,
    ) -> ProcessRuntime {
        ProcessRuntime::new(
            ProcessRuntimeConfig {
                user: "zao-computer".into(),
                worker_dir,
                node: "node".into(),
                env_root,
                chromium: "/usr/bin/chromium".into(),
                health_timeout: Duration::from_millis(80),
                health_interval: Duration::from_millis(5),
            },
            executor,
            Arc::new(FakeHealth {
                status: HealthStatus {
                    healthy: health_ok,
                    active_contexts: 0,
                },
            }),
        )
    }

    fn worker_dir_with_server() -> PathBuf {
        let dir = temp_dir("worker");
        std::fs::write(dir.join("server.mjs"), "// worker").unwrap();
        dir
    }

    #[tokio::test]
    async fn process_runtime_preflight_returns_unavailable_hints() {
        let worker = worker_dir_with_server();
        let env_root = temp_dir("envroot");

        // Missing user.
        let executor = Arc::new(FakeExecutor::default());
        executor.push("id", Ok(failed_output()));
        let runtime = runtime_with(executor, true, worker.clone(), env_root.clone());
        let error = runtime.start(&spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("用户"), "{error}");

        // Missing worker directory / server.mjs.
        let executor = Arc::new(FakeExecutor::default());
        executor.push("id", Ok(ok_output("1000")));
        let runtime = runtime_with(
            executor.clone(),
            true,
            temp_dir("empty-worker"),
            env_root.clone(),
        );
        let error = runtime.start(&spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("worker"), "{error}");
        assert!(
            !executor
                .calls()
                .iter()
                .any(|(program, _)| program == "systemd-run"),
            "预检失败不能启动单元"
        );

        // Node missing / not executable.
        let executor = Arc::new(FakeExecutor::default());
        executor.push("id", Ok(ok_output("1000")));
        executor.push(
            "node",
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        );
        let runtime = runtime_with(executor, true, worker.clone(), env_root.clone());
        let error = runtime.start(&spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("Node"), "{error}");

        let _ = std::fs::remove_dir_all(&worker);
        let _ = std::fs::remove_dir_all(&env_root);
    }

    #[tokio::test]
    async fn process_runtime_writes_env_runs_unit_and_waits_for_health() {
        let worker = worker_dir_with_server();
        let env_root = temp_dir("envroot");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("id", Ok(ok_output("1000")));
        executor.push("node", Ok(ok_output("v24.20.0")));
        executor.push("systemd-run", Ok(ok_output("")));
        let runtime = runtime_with(executor.clone(), true, worker.clone(), env_root.clone());

        let spec = spec();
        runtime.start(&spec).await.unwrap();

        let env_path = env_root.join(format!("{}.env", spec.id));
        let contents = std::fs::read_to_string(&env_path).unwrap();
        assert_eq!(
            contents,
            build_env_contents(&spec, "/usr/bin/chromium").unwrap()
        );
        let calls = executor.calls();
        let (_, args) = calls
            .iter()
            .find(|(program, _)| program == "systemd-run")
            .expect("必须调用 systemd-run");
        assert_eq!(args, &systemd_run_args(runtime.config(), &spec));

        // Health timeout fails the start.
        let executor = Arc::new(FakeExecutor::default());
        executor.push("id", Ok(ok_output("1000")));
        executor.push("node", Ok(ok_output("v24.20.0")));
        executor.push("systemd-run", Ok(ok_output("")));
        let runtime = runtime_with(executor, false, worker.clone(), env_root.clone());
        let error = runtime.start(&spec).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Failed(_)));
        assert!(error.safe_message().contains("健康检查超时"), "{error}");

        let _ = std::fs::remove_dir_all(&worker);
        let _ = std::fs::remove_dir_all(&env_root);
    }

    #[tokio::test]
    async fn process_runtime_stop_and_is_active() {
        let worker = worker_dir_with_server();
        let env_root = temp_dir("envroot");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("systemctl", Ok(ok_output("active")));
        let runtime = runtime_with(executor.clone(), true, worker.clone(), env_root.clone());
        assert!(
            runtime
                .is_active("cmp_ab12cd34", RuntimeKind::Process)
                .await
                .unwrap()
        );
        runtime
            .stop("cmp_ab12cd34", RuntimeKind::Process)
            .await
            .unwrap();
        let calls = executor.calls();
        assert!(
            calls.iter().any(|(program, args)| program == "systemctl"
                && args == &vec!["stop".to_string(), "zao-computer-cmp_ab12cd34".to_string()]),
            "stop 必须调用 systemctl stop"
        );
        let _ = std::fs::remove_dir_all(&worker);
        let _ = std::fs::remove_dir_all(&env_root);
    }

    #[tokio::test]
    async fn process_runtime_stop_removes_only_its_run_dir() {
        let worker = worker_dir_with_server();
        let env_root = temp_dir("envroot");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("id", Ok(ok_output("1000")));
        executor.push("node", Ok(ok_output("v24.20.0")));
        executor.push("systemd-run", Ok(ok_output("")));
        let runtime = runtime_with(executor, true, worker.clone(), env_root.clone());
        let spec = spec();

        runtime.start(&spec).await.unwrap();
        let run_dir = env_root.join(&spec.id);
        let env_path = env_root.join(format!("{}.env", spec.id));
        assert!(run_dir.is_dir(), "start 必须创建该电脑的工作目录");
        assert!(env_path.is_file());

        // A sibling computer's run dir must survive an unrelated stop.
        let other_dir = env_root.join("cmp_other0000");
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(other_dir.join("marker"), "keep").unwrap();

        runtime.stop(&spec.id, RuntimeKind::Process).await.unwrap();
        assert!(!run_dir.exists(), "stop 必须删除该电脑的空工作目录");
        assert!(!env_path.exists(), "stop 必须删除 env 文件");
        assert!(other_dir.is_dir(), "不能影响其它电脑的工作目录");
        assert!(other_dir.join("marker").is_file());
        assert!(env_root.is_dir(), "父目录必须保留");

        // Non-empty run dirs are kept for the process runtime: removal is
        // deliberately not recursive.
        std::fs::create_dir_all(&run_dir).unwrap();
        std::fs::write(run_dir.join("busy"), "x").unwrap();
        runtime.stop(&spec.id, RuntimeKind::Process).await.unwrap();
        assert!(run_dir.is_dir(), "非空工作目录不能递归删除");
        assert!(run_dir.join("busy").is_file());

        let _ = std::fs::remove_dir_all(&worker);
        let _ = std::fs::remove_dir_all(&env_root);
    }

    // ---------- PodmanRuntime (ADR-069 P2) ----------

    fn podman_config(tag: &str) -> (PodmanRuntimeConfig, PathBuf) {
        let root = temp_dir(tag);
        let config = PodmanRuntimeConfig {
            user: "zao-box".into(),
            image: "localhost/zao-browser-worker:0.2.0".into(),
            image_digest: None,
            podman: "podman".into(),
            runuser: "runuser".into(),
            env_root: root.join("computers"),
            home_dir: root.join("home/zao-box"),
            runtime_dir: root.join("run/zao-box"),
            subuid_path: root.join("subuid"),
            subgid_path: root.join("subgid"),
            container_uid: 1001,
            container_gid: 1001,
            chromium: "/usr/bin/chromium".into(),
            health_timeout: Duration::from_millis(80),
            health_interval: Duration::from_millis(5),
        };
        std::fs::create_dir_all(&config.env_root).unwrap();
        std::fs::write(&config.subuid_path, "zao-box:200000:65536\n").unwrap();
        std::fs::write(&config.subgid_path, "zao-box:200000:65536\n").unwrap();
        (config, root)
    }

    fn podman_spec() -> ComputerSpec {
        ComputerSpec {
            runtime: RuntimeKind::Podman,
            ..spec()
        }
    }

    /// Script the preflight commands in call order. `id` reports the current
    /// euid/egid so the directory chown works for root and non-root test runs.
    fn script_podman_preflight(executor: &FakeExecutor) {
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("id", Ok(ok_output(&format!("{gid}\n"))));
        executor.push("newuidmap", Ok(failed_output()));
        executor.push("newgidmap", Ok(failed_output()));
        executor.push("slirp4netns", Ok(ok_output("slirp4netns version 1.3.1\n")));
        executor.push("runuser", Ok(ok_output("sha256:image123\n")));
    }

    fn podman_runtime_with(
        executor: Arc<FakeExecutor>,
        config: PodmanRuntimeConfig,
        health_ok: bool,
    ) -> PodmanRuntime {
        PodmanRuntime::new(
            config,
            executor,
            Arc::new(FakeHealth {
                status: HealthStatus {
                    healthy: health_ok,
                    active_contexts: 0,
                },
            }),
        )
    }

    #[test]
    fn podman_systemd_run_argv_is_fixed_and_hardened() {
        let (config, root) = podman_config("podman-args");
        let spec = podman_spec();
        let args = podman_systemd_run_args(&config, &spec);

        // systemd-run hardening: rootless user, 0600 EnvironmentFile, unit
        // limits and a write exception only for the runtime/storage dirs.
        let unit = "zao-computer-cmp_ab12cd34".to_string();
        let env_file = config
            .env_root
            .join("cmp_ab12cd34.env")
            .display()
            .to_string();
        for expected in [
            format!("--unit={unit}"),
            "--collect".to_string(),
            "--uid=zao-box".to_string(),
            "--gid=zao-box".to_string(),
            format!("--property=EnvironmentFile={env_file}"),
            "--property=MemoryMax=1024M".to_string(),
            "--property=CPUQuota=100%".to_string(),
            "--property=TasksMax=512".to_string(),
            "--property=NoNewPrivileges=yes".to_string(),
            "--property=PrivateTmp=yes".to_string(),
            "--property=ProtectSystem=strict".to_string(),
            "--property=ProtectHome=read-only".to_string(),
            "--property=Delegate=yes".to_string(),
            format!("--property=Environment=HOME={}", config.home_dir.display()),
            format!(
                "--property=Environment=XDG_RUNTIME_DIR={}",
                config.runtime_dir.display()
            ),
            "--property=KillMode=control-group".to_string(),
            "--property=WorkingDirectory=/".to_string(),
            "--property=DelegateSubgroup=init".to_string(),
            "podman".to_string(),
            "--cgroup-manager=cgroupfs".to_string(),
            "run".to_string(),
            "--cgroup-parent=/system.slice/zao-computer-cmp_ab12cd34.service".to_string(),
        ] {
            assert!(args.contains(&expected), "缺少 {expected}: {args:?}");
        }
        let rw = args
            .iter()
            .find(|arg| arg.starts_with("--property=ReadWritePaths="))
            .expect("必须有 ReadWritePaths");
        assert!(rw.contains(&config.env_root.join("cmp_ab12cd34").display().to_string()));
        assert!(rw.contains(&config.runtime_dir.display().to_string()));
        assert!(
            rw.contains(
                &config
                    .home_dir
                    .join(".local/share/containers")
                    .display()
                    .to_string()
            )
        );

        // Container flags: fixed argv, loopback-only publishes, read-only root,
        // tmpfs mounts, dropped caps, no new privileges, resource limits and
        // env names only (never secret values).
        let run_index = args.iter().position(|arg| arg == "run").unwrap();
        let container_args = &args[run_index + 1..];
        let expected: Vec<String> = [
            "--cgroup-parent=/system.slice/zao-computer-cmp_ab12cd34.service",
            "--rm",
            "--name=zao-computer-cmp_ab12cd34",
            "--pull=never",
            "--network=slirp4netns",
            "--publish=127.0.0.1:8800:8800",
            "--publish=127.0.0.1:6080:6080",
            "--read-only",
            "--tmpfs=/tmp:rw,nosuid,nodev,mode=1777",
            "--tmpfs=/run:rw,nosuid,nodev,mode=755",
            "--tmpfs=/home/zao:rw,nosuid,nodev,mode=1777",
            "--user=1001:1001",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--memory=1024m",
            "--cpus=1",
            "--pids-limit=512",
            "--env=BROWSER_TOKEN",
            "--env=BROWSER_ALLOWED_HOSTS",
            "--env=BROWSER_NO_SANDBOX",
            "--env=BROWSER_CHROMIUM",
            "--env=BROWSER_BIND",
            "--env=BROWSER_PORT",
            "--env=COMPUTER_ENABLE_DESKTOP",
            "--env=COMPUTER_DISPLAY",
            "--env=COMPUTER_VNC_PORT",
            "--env=COMPUTER_VNC_RFB_PORT",
            "--env=COMPUTER_VNC_BIND",
            "--env=COMPUTER_VNC_PASSWORD",
            "localhost/zao-browser-worker:0.2.0",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        assert_eq!(container_args, expected.as_slice());

        // No host mounts, Docker/Podman sockets, privileged mode or extra
        // publishes; secrets never appear in the argv.
        for forbidden in ["-v", "--volume", "--mount", "--privileged", "--net=host"] {
            assert!(
                !args.iter().any(|arg| arg == forbidden),
                "禁止出现 {forbidden}: {args:?}"
            );
        }
        for arg in &args {
            assert!(
                !arg.contains("docker.sock"),
                "禁止挂载 Docker socket: {arg}"
            );
            assert!(
                !arg.contains("podman.sock"),
                "禁止挂载 Podman socket: {arg}"
            );
            assert!(!arg.contains(&spec.token), "token 不能进入 argv: {arg}");
            assert!(
                !arg.contains(&spec.vnc_password),
                "VNC 密码不能进入 argv: {arg}"
            );
        }
        assert_eq!(
            args.iter()
                .filter(|arg| arg.starts_with("--publish="))
                .count(),
            2,
            "只发布 MCP 与 VNC 两个回环端口"
        );
        assert!(!args.iter().any(|arg| arg.starts_with("--publish=0.0.0.0")));

        // CPUQuota still tracks the stored cpus value.
        let mut spec = podman_spec();
        spec.cpus = 2.5;
        let args = podman_systemd_run_args(&config, &spec);
        assert!(args.contains(&"--property=CPUQuota=250%".to_string()));
        assert!(args.contains(&"--cpus=2.5".to_string()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn podman_env_uses_container_network_binds() {
        let spec = podman_spec();
        let contents = build_podman_env_contents(&spec, "/usr/bin/chromium").unwrap();
        for line in [
            "BROWSER_TOKEN=0123456789abcdef0123456789abcdef",
            "BROWSER_BIND=0.0.0.0",
            "BROWSER_PORT=8800",
            "COMPUTER_ENABLE_DESKTOP=1",
            "COMPUTER_DISPLAY=:120",
            "COMPUTER_VNC_PORT=6080",
            "COMPUTER_VNC_RFB_PORT=5900",
            "COMPUTER_VNC_BIND=0.0.0.0",
            "COMPUTER_VNC_PASSWORD=Abcd2345",
        ] {
            assert!(
                contents.lines().any(|candidate| candidate == line),
                "env 缺少 {line}:\n{contents}"
            );
        }
        // The process runtime keeps binding loopback on the host.
        let process = build_env_contents(&spec, "/usr/bin/chromium").unwrap();
        assert!(process.lines().any(|line| line == "BROWSER_BIND=127.0.0.1"));
        assert!(
            process
                .lines()
                .any(|line| line == "COMPUTER_VNC_BIND=127.0.0.1")
        );
    }

    #[tokio::test]
    async fn podman_runtime_preflight_returns_unavailable_hints() {
        // Missing podman binary.
        let (config, root) = podman_config("podman-prep-podman");
        let executor = Arc::new(FakeExecutor::default());
        executor.push(
            "podman",
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        );
        let runtime = podman_runtime_with(executor, config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("Podman"), "{error}");
        assert!(error.safe_message().contains("podman"), "{error}");
        let _ = std::fs::remove_dir_all(&root);

        // Rootless user missing.
        let (config, root) = podman_config("podman-prep-user");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        executor.push("id", Ok(failed_output()));
        let runtime = podman_runtime_with(executor, config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("zao-box"), "{error}");
        let _ = std::fs::remove_dir_all(&root);

        // Missing /etc/subuid entry.
        let (config, root) = podman_config("podman-prep-subuid");
        std::fs::write(&config.subuid_path, "someoneelse:100000:65536\n").unwrap();
        let executor = Arc::new(FakeExecutor::default());
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        let uid = unsafe { libc::geteuid() };
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        let runtime = podman_runtime_with(executor, config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("subuid"), "{error}");
        let _ = std::fs::remove_dir_all(&root);

        // Missing newuidmap/newgidmap (uidmap package).
        let (config, root) = podman_config("podman-prep-uidmap");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        let uid = unsafe { libc::geteuid() };
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push(
            "newuidmap",
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        );
        let runtime = podman_runtime_with(executor, config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("uidmap"), "{error}");
        let _ = std::fs::remove_dir_all(&root);

        // Missing slirp4netns.
        let (config, root) = podman_config("podman-prep-slirp");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        let uid = unsafe { libc::geteuid() };
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("newuidmap", Ok(failed_output()));
        executor.push("newgidmap", Ok(failed_output()));
        executor.push(
            "slirp4netns",
            Err(std::io::Error::new(std::io::ErrorKind::NotFound, "missing")),
        );
        let runtime = podman_runtime_with(executor, config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("slirp4netns"), "{error}");
        let _ = std::fs::remove_dir_all(&root);

        // Image not built for the rootless user.
        let (config, root) = podman_config("podman-prep-image");
        let executor = Arc::new(FakeExecutor::default());
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        let uid = unsafe { libc::geteuid() };
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("newuidmap", Ok(failed_output()));
        executor.push("newgidmap", Ok(failed_output()));
        executor.push("slirp4netns", Ok(ok_output("slirp4netns version 1.3.1\n")));
        executor.push("runuser", Ok(failed_output()));
        let runtime = podman_runtime_with(executor, config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("镜像"), "{error}");
        assert!(error.safe_message().contains("build-image.sh"), "{error}");
        let _ = std::fs::remove_dir_all(&root);

        // Configured digest mismatch.
        let (mut config, root) = podman_config("podman-prep-digest");
        config.image_digest = Some("sha256:expected".into());
        let executor = Arc::new(FakeExecutor::default());
        executor.push("podman", Ok(ok_output("podman version 5.4.2\n")));
        let uid = unsafe { libc::geteuid() };
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("id", Ok(ok_output(&format!("{uid}\n"))));
        executor.push("newuidmap", Ok(failed_output()));
        executor.push("newgidmap", Ok(failed_output()));
        executor.push("slirp4netns", Ok(ok_output("slirp4netns version 1.3.1\n")));
        executor.push("runuser", Ok(ok_output("sha256:actual\n")));
        let runtime = podman_runtime_with(executor.clone(), config, true);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Unavailable(_)));
        assert!(error.safe_message().contains("摘要"), "{error}");
        assert!(
            !executor
                .calls()
                .iter()
                .any(|(program, args)| program == "systemd-run"
                    && args.iter().any(|arg| arg.starts_with("--unit="))),
            "预检失败不能启动 unit"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn podman_runtime_start_writes_env_runs_unit_and_waits_for_health() {
        let (config, root) = podman_config("podman-start");
        let executor = Arc::new(FakeExecutor::default());
        script_podman_preflight(&executor);
        executor.push("systemd-run", Ok(ok_output("")));
        let runtime = podman_runtime_with(executor.clone(), config.clone(), true);

        let spec = podman_spec();
        runtime.start(&spec).await.unwrap();

        let env_path = config.env_root.join(format!("{}.env", spec.id));
        let contents = std::fs::read_to_string(&env_path).unwrap();
        assert_eq!(
            contents,
            build_podman_env_contents(&spec, "/usr/bin/chromium").unwrap()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "env 文件必须是 0600");
        }
        let calls = executor.calls();
        let (_, args) = calls
            .iter()
            .find(|(program, args)| {
                program == "systemd-run" && args.iter().any(|arg| arg.starts_with("--unit="))
            })
            .expect("必须调用 systemd-run 启动 unit");
        assert_eq!(args, &podman_systemd_run_args(&config, &spec));
        // Stale-container cleanup runs as the rootless user before the unit.
        assert!(
            calls.iter().any(|(program, args)| program == "runuser"
                && args.windows(3).any(|window| window
                    == [
                        "rm".to_string(),
                        "--force".to_string(),
                        "--ignore".to_string()
                    ])),
            "start 前必须清理残留容器"
        );

        // Health timeout fails the start and leaves the failure to the
        // supervisor (which stops the unit).
        let (config, root2) = podman_config("podman-start-timeout");
        let executor = Arc::new(FakeExecutor::default());
        script_podman_preflight(&executor);
        executor.push("systemd-run", Ok(ok_output("")));
        let runtime = podman_runtime_with(executor, config, false);
        let error = runtime.start(&podman_spec()).await.unwrap_err();
        assert!(matches!(error, RuntimeError::Failed(_)));
        assert!(error.safe_message().contains("健康检查超时"), "{error}");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
    }

    #[tokio::test]
    async fn podman_runtime_stop_removes_container_env_and_run_dir() {
        let (config, root) = podman_config("podman-stop");
        let executor = Arc::new(FakeExecutor::default());
        script_podman_preflight(&executor);
        executor.push("systemd-run", Ok(ok_output("")));
        let runtime = podman_runtime_with(executor.clone(), config.clone(), true);
        let spec = podman_spec();
        runtime.start(&spec).await.unwrap();

        // Podman runtime sockets / pause files live in the run dir.
        let run_dir = config.env_root.join(&spec.id);
        std::fs::write(run_dir.join("podman.sock"), "socket").unwrap();
        std::fs::create_dir_all(run_dir.join("containers")).unwrap();
        let sibling = config.env_root.join("cmp_other0000");
        std::fs::create_dir_all(&sibling).unwrap();
        std::fs::write(sibling.join("marker"), "keep").unwrap();

        runtime.stop(&spec.id, RuntimeKind::Podman).await.unwrap();

        let calls = executor.calls();
        assert!(
            calls.iter().any(|(program, args)| program == "systemctl"
                && args == &vec!["stop".to_string(), format!("zao-computer-{}", spec.id)]),
            "stop 必须停止同名 systemd 单元"
        );
        assert!(
            calls.iter().any(|(program, args)| program == "runuser"
                && args.windows(3).any(|window| window
                    == [
                        "rm".to_string(),
                        "--force".to_string(),
                        "--ignore".to_string()
                    ])),
            "stop 必须以 rootless 用户清理容器"
        );
        assert!(!config.env_root.join(format!("{}.env", spec.id)).exists());
        assert!(!run_dir.exists(), "stop 必须递归清理容器运行目录");
        assert!(sibling.join("marker").is_file(), "不能影响其它电脑");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn runtime_router_dispatches_by_runtime_kind() {
        let process = Arc::new(FakeRuntime::new());
        let podman = Arc::new(FakeRuntime::new());
        let router = RuntimeRouter::new(process.clone(), podman.clone());
        let spec = podman_spec();

        router.start(&spec).await.unwrap();
        assert_eq!(podman.starts(), vec![spec.id.clone()]);
        assert!(process.starts().is_empty());

        assert!(
            router
                .is_active(&spec.id, RuntimeKind::Podman)
                .await
                .unwrap()
        );
        assert!(
            !router
                .is_active(&spec.id, RuntimeKind::Process)
                .await
                .unwrap()
        );

        podman.set_active_contexts(&spec.id, 3);
        assert_eq!(router.health_status(&spec).await.active_contexts, 3);

        router.stop(&spec.id, RuntimeKind::Podman).await.unwrap();
        assert_eq!(podman.stops(), vec![spec.id.clone()]);
        assert!(process.stops().is_empty());
    }

    #[tokio::test]
    async fn supervisor_routes_podman_computer_to_podman_runtime() {
        let db = Db::open_memory().unwrap();
        let process = Arc::new(FakeRuntime::new());
        let podman = Arc::new(FakeRuntime::new());
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let supervisor = ComputerSupervisor::new(
            db.clone(),
            key,
            Arc::new(RuntimeRouter::new(process.clone(), podman.clone())),
            PortAllocator::new(PortRanges::default(), Arc::new(AlwaysFreeProbe)),
        );
        let user = db.create_user("a", "h", false).unwrap();
        let computer = supervisor
            .create(user, "容器桌面", None, "podman", "", None, None)
            .await
            .unwrap();
        assert_eq!(computer.runtime, "podman");

        let started = supervisor.start(user, &computer.id).await.unwrap();
        assert_eq!(started.status, "running");
        assert_eq!(podman.starts(), vec![computer.id.clone()]);
        assert!(
            process.starts().is_empty(),
            "podman 电脑不能落到 process 运行时"
        );

        let stopped = supervisor.stop(user, &computer.id).await.unwrap();
        assert_eq!(stopped.status, "stopped");
        assert_eq!(podman.stops(), vec![computer.id.clone()]);
        assert!(process.stops().is_empty());
    }
}
