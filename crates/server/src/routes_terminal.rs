//! 宿主 / Docker 容器 PTY 终端：文件页与 Docker 页「打开终端」的后端。
//!
//! ```text
//! GET /api/terminal/ws?path=<absolute-dir>&cols=80&rows=24
//! GET /api/terminal/ws?container=<name>&cols=80&rows=24
//! ```
//!
//! 容器模式固定执行 `docker exec -e TERM=xterm-256color -it <name> sh`：
//! 容器名先过 `zaobot_docker::ContainerName`，再经 `DockerClient::inspect`
//! 确认 `state == "running"`；不存在、未运行、非法名都在握手阶段 4xx，
//! 不会创建 PTY。不接受任意 exec 命令，也不经宿主 shell。
//!
//! 这条路由**不在** `/api` 的 short/long 超时组里：WebSocket 是长连接，30 秒
//! 超时会把任何终端都掐断。`lib.rs` 在 `/api` 之外单独 merge 本模块的
//! Router；外层 `allow_list`、安全响应头、CSP 仍然生效，鉴权与 Origin 由
//! handler 自己做。
//!
//! ## 协议
//!
//! - 服务端先发文本 JSON：
//!   - host：`{"type":"ready","session":"...","target":"host","cwd":"/abs","shell":"/bin/bash"}`
//!   - container：`{"type":"ready","session":"...","target":"container","container":"web-1","shell":"sh"}`
//! - 服务端 → 客户端：PTY 原始字节的**二进制帧**（UTF-8 可能跨帧，前端流式解码）。
//! - 客户端 → 服务端：二进制帧原始字节；文本 `{"type":"resize","cols":120,"rows":30}`。
//! - 进程退出：文本 `{"type":"exit","code":0}`，随后正常关闭。
//! - 拒绝/启动失败：文本 `{"type":"error","message":"..."}`，关闭码 1011/1013。
//!   握手阶段能判定的用 HTTP 400/401/403/429/503。
//!
//! ## 安全边界
//!
//! - **登录态**：`AuthUser` extractor，未登录 401，`must_change_password` 同样
//!   被挡在门外，且都在 spawn PTY 之前。
//! - **Origin**：浏览器必须带 `Origin`，scheme 只接受 http/https，authority
//!   （含端口）必须与请求 `Host` 完全一致；缺失/不匹配/`*`/`null` 一律 403。
//!   反向代理必须以 Host 转发客户端原来的主机名与端口（nginx 用
//!   `proxy_set_header Host $http_host`，`$host` 会丢掉端口），这里**故意
//!   不读** `X-Forwarded-Host` / `X-Forwarded-Proto`。HTTP/2 扩展 CONNECT
//!   没有 `Host` 头，因此按设计拒绝；浏览器实际走 HTTP/1.1 Upgrade。
//! - **CSRF**：会话 cookie 是 `HttpOnly; SameSite=Strict`（见 `auth.rs`）。
//!   跨站 WebSocket 握手在 Strict 下不会带上 cookie，即使带上也会被 Origin
//!   校验拒绝；本端点不接受 query token 之类的旁路。
//! - **宿主路径**：绝对路径、存在、是目录；禁区由 `zaobot_files::Policy` 判断。
//!   所有软链都会解析到真实路径后再判策略；**末段本身是软链**时直接拒绝
//!   （终端 cwd 必须是真实目录，不能让「传链接」和「传目标」表现不同）。
//! - **容器**：只接受 `container` 查询参数，且与 `path` 互斥；名字过
//!   `ContainerName`（白名单字符、≤255 字节），`inspect` 确认运行中后才
//!   启动 PTY。argv 固定为 `docker exec -e TERM=xterm-256color -it <name> sh`，
//!   不经宿主 shell、不接受用户命令。容器内没有 `sh`（distroless）时由
//!   Docker 报错、PTY 退出，不会回退到宿主 shell。
//! - **配额**：全局 8 个、每用户 3 个，原子预留，连接结束（含升级失败）释放。
//!   宿主与容器终端共用同一组上限。连续 30 分钟没有客户端输入、或总时长到
//!   8 小时，服务端发 `error` 并以 1013 关闭。
//! - **审计**：打开写 `terminal_open`，关闭写 `terminal_close`（时长 + 退出码/
//!   原因）。host 的 detail 记 `cwd`，container 记 `container=<name>`；两种模式
//!   都不写输入字节，容器模式也不写宿主 cwd。
//!
//! 这是一个 root 面板：宿主终端的路径策略只决定「从哪个目录起步」，并不限制
//! shell 之后能访问什么。Docker 容器终端以面板进程（通常 root）身份执行
//! `docker exec`，仍受 Docker 的隔离模型约束。能登录面板的管理员本来就有
//! 宿主权限，终端只是把已有的文件页 / 容器页操作从按钮换成命令行。

use crate::auth::{AuthUser, ClientIp};
use crate::error::ApiError;
use crate::state::AppState;
use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use portable_pty::{ChildKiller, CommandBuilder, PtyPair, PtySize, native_pty_system};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zaobot_core::auth::generate_token;
use zaobot_core::model::Identity;
use zaobot_docker::{ContainerName, DockerError};
use zaobot_files::policy::FORBIDDEN_MESSAGE;
use zaobot_files::{FileError, FileSystem};

/// 全局同时存在的终端上限。
const MAX_GLOBAL: usize = 8;
/// 单个用户同时存在的终端上限。
const MAX_PER_USER: usize = 3;
/// 无客户端输入多久后回收。
const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// 单个会话的绝对寿命。
const MAX_LIFETIME: Duration = Duration::from_secs(8 * 3600);

/// 初始尺寸的合法范围。握手参数越界是 400，不在范围里「猜」。
const MIN_COLS: u16 = 20;
const MAX_COLS: u16 = 300;
const MIN_ROWS: u16 = 5;
const MAX_ROWS: u16 = 100;

/// 客户端单帧上限。粘贴超过 256 KiB 的文本会被 WebSocket 层以 1009 关闭。
const MAX_INPUT_MESSAGE: usize = 256 * 1024;
/// 输入通道容量。写线程跟不上时，积压到这个数就主动关会话，避免内存无界。
const INPUT_QUEUE: usize = 64;
/// PTY 读块的发送通道容量（64 × 8 KiB）。
const OUTPUT_QUEUE: usize = 64;
const READ_CHUNK: usize = 8 * 1024;

/// 会话配额与回收参数。生产用 [`Default`]；测试用短上限验证回收路径。
#[derive(Debug, Clone, Copy)]
struct Limits {
    max_global: usize,
    max_per_user: usize,
    idle: Duration,
    max_lifetime: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_global: MAX_GLOBAL,
            max_per_user: MAX_PER_USER,
            idle: IDLE_TIMEOUT,
            max_lifetime: MAX_LIFETIME,
        }
    }
}

/// 挂载到最外层 Router；`/api` 的 short/long 超时组都不包含这条路由。
pub(crate) fn router(state: AppState) -> Router {
    router_with_limits(state, Limits::default())
}

fn router_with_limits(state: AppState, limits: Limits) -> Router {
    router_with_sessions(state, Arc::new(TerminalSessions::new(limits)))
}

fn router_with_sessions(state: AppState, sessions: Arc<TerminalSessions>) -> Router {
    Router::new()
        .route("/api/terminal/ws", get(ws_handler))
        // 配额只挂在终端路由上，不污染其它 /api 接口。
        .layer(Extension(sessions))
        .with_state(state)
}

// ---------------- 会话配额 ----------------

struct TerminalSessions {
    limits: Limits,
    counts: Mutex<Counts>,
}

#[derive(Default)]
struct Counts {
    total: usize,
    per_user: HashMap<i64, usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReserveRejection {
    Global,
    PerUser,
}

impl TerminalSessions {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            counts: Mutex::new(Counts::default()),
        }
    }

    /// 原子预留一个名额。返回的守卫在 drop 时归还；升级失败、连接任务被丢弃
    /// 都会走到 drop，不会泄漏。
    fn try_reserve(self: &Arc<Self>, user_id: i64) -> Result<SessionGuard, ReserveRejection> {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if counts.total >= self.limits.max_global {
            return Err(ReserveRejection::Global);
        }
        let used = counts.per_user.get(&user_id).copied().unwrap_or(0);
        if used >= self.limits.max_per_user {
            return Err(ReserveRejection::PerUser);
        }
        counts.total += 1;
        *counts.per_user.entry(user_id).or_insert(0) += 1;
        Ok(SessionGuard {
            sessions: self.clone(),
            user_id,
        })
    }

    fn release(&self, user_id: i64) {
        let mut counts = self
            .counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        counts.total = counts.total.saturating_sub(1);
        if let Some(used) = counts.per_user.get_mut(&user_id) {
            *used = used.saturating_sub(1);
            if *used == 0 {
                counts.per_user.remove(&user_id);
            }
        }
    }

    #[cfg(test)]
    fn active(&self) -> usize {
        self.counts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .total
    }
}

struct SessionGuard {
    sessions: Arc<TerminalSessions>,
    user_id: i64,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.sessions.release(self.user_id);
    }
}

// ---------------- 握手 ----------------

#[derive(Debug, Deserialize)]
struct TerminalQuery {
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    container: Option<String>,
    #[serde(default)]
    cols: Option<String>,
    #[serde(default)]
    rows: Option<String>,
}

async fn ws_handler(
    State(state): State<AppState>,
    Extension(sessions): Extension<Arc<TerminalSessions>>,
    // 顺序有意义：未登录先拿 401，must_change_password 也在这里被挡；
    // Origin / 目标 / 配额都在 spawn PTY 之前。
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Query(q): Query<TerminalQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let origin = single_header(&headers, "origin").map_err(|()| {
        tracing::warn!("终端握手被拒绝：Origin 头重复或不可读");
        origin_forbidden()
    })?;
    let host = single_header(&headers, "host").map_err(|()| {
        tracing::warn!("终端握手被拒绝：Host 头重复或不可读");
        origin_forbidden()
    })?;
    validate_origin(origin, host).map_err(|reason| {
        tracing::warn!(reason = reason.as_str(), "终端握手被拒绝：Origin 校验失败");
        origin_forbidden()
    })?;

    let (cols, rows) =
        parse_size(q.cols.as_deref(), q.rows.as_deref()).map_err(ApiError::BadRequest)?;

    let target = if let Some(raw) = q.container.as_deref() {
        // 两个目标参数同时指向不同目标时语义冲突；空 path 不指向任何宿主
        // 目录，按「未提供」处理。
        if q.path.as_deref().is_some_and(|path| !path.is_empty()) {
            return Err(ApiError::BadRequest(
                "container 与 path 不能同时使用".into(),
            ));
        }
        // 不把原始输入回显到响应里：超长/含控制字符的名字可能就是攻击载荷。
        let name = ContainerName::parse(raw).map_err(|_| {
            ApiError::BadRequest(
                "容器名不合法：只允许字母、数字、下划线、点与连字符，且不超过 255 字节".into(),
            )
        })?;
        let Some(client) = state.docker.get(state.runner.clone()).await else {
            return Ok(service_unavailable("Docker 不可用"));
        };
        match client.inspect(&name).await {
            Ok(detail) if detail.state == "running" => TerminalTarget::Container { name },
            Ok(_) => {
                return Err(ApiError::BadRequest(format!("容器 {name} 当前不在运行")));
            }
            Err(DockerError::NotFound(_)) => {
                return Err(ApiError::BadRequest(format!("容器 {name} 不存在")));
            }
            Err(err) => {
                tracing::warn!(
                    container = %name,
                    error = %err,
                    "容器终端无法确认容器状态"
                );
                return Ok(service_unavailable("Docker 不可用或无法查询容器状态"));
            }
        }
    } else {
        // canonicalize / metadata 可能落在网络盘或 FUSE 上，不能在 Tokio worker
        // 上直接跑；与文件页一致，交给阻塞池。
        let fs = state.files.clone();
        let raw_path = q.path.clone();
        let env_shell = std::env::var("SHELL").ok();
        let (cwd, shell) = tokio::task::spawn_blocking(move || {
            let cwd = terminal_path(raw_path.as_deref(), &fs)?;
            let shell = shell_path(env_shell.as_deref()).ok_or_else(|| {
                ApiError::Internal("宿主机没有可用的 shell（/bin/bash 与 /bin/sh 都不存在）".into())
            })?;
            Ok::<_, ApiError>((cwd, shell))
        })
        .await
        .map_err(|err| ApiError::Internal(format!("终端路径校验任务失败：{err}")))??;
        TerminalTarget::Host { cwd, shell }
    };

    let guard = sessions.try_reserve(who.user_id).map_err(|rejection| {
        let message = match rejection {
            ReserveRejection::Global => {
                format!(
                    "终端会话已达全局上限（{} 个），请先关闭一个",
                    sessions.limits.max_global
                )
            }
            ReserveRejection::PerUser => {
                format!(
                    "每个用户最多同时打开 {} 个终端会话",
                    sessions.limits.max_per_user
                )
            }
        };
        ApiError::Busy(message)
    })?;

    // 16 字节随机 = 32 个 hex 字符；generate_token 给的是 32 字节。
    let session_id = format!("t_{}", &generate_token()[..32]);
    let ctx = SessionCtx {
        state,
        who,
        ip,
        session_id,
        target,
        cols,
        rows,
        limits: sessions.limits,
    };
    // on_upgrade 的回调持有配额守卫：升级没完成、连接被取消也会归还名额。
    Ok(ws
        .max_message_size(MAX_INPUT_MESSAGE)
        .max_frame_size(MAX_INPUT_MESSAGE)
        .on_upgrade(move |socket| async move {
            run_session(socket, ctx, guard).await;
        }))
}

/// 握手阶段确定「Docker 不可用」时的响应。`ApiError` 没有 503 变体，
/// 而这条路由只在握手阶段用它，不值得为它给所有接口新增语义。
fn service_unavailable(message: impl Into<String>) -> Response {
    let message = message.into();
    (
        StatusCode::SERVICE_UNAVAILABLE,
        axum::Json(json!({ "error": message })),
    )
        .into_response()
}

fn origin_forbidden() -> ApiError {
    ApiError::Forbidden("终端只接受面板同源的 WebSocket 连接".into())
}

/// 只取一个头。重复头与不可读字节都按拒绝处理，不替调用方猜。
fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OriginRejection {
    MissingOrigin,
    MissingHost,
    Malformed,
    Scheme,
    Mismatch,
}

impl OriginRejection {
    fn as_str(self) -> &'static str {
        match self {
            Self::MissingOrigin => "缺少 Origin",
            Self::MissingHost => "缺少 Host",
            Self::Malformed => "Origin/Host 形态非法",
            Self::Scheme => "Origin scheme 不是 http/https",
            Self::Mismatch => "Origin 与 Host 不一致",
        }
    }
}

/// WebSocket 握手的同源校验（纯函数，便于穷举测试）。
///
/// 只接受 `http`/`https`，authority 必须与请求 `Host` 完全一致（含端口，
/// ASCII 大小写不敏感）。不接受 `*`、`null`、userinfo、路径、空白与控制字符。
/// 反向代理场景以代理转进来的 `Host` 为准，不读 `X-Forwarded-*`。
fn validate_origin(origin: Option<&str>, host: Option<&str>) -> Result<(), OriginRejection> {
    let origin = origin.ok_or(OriginRejection::MissingOrigin)?;
    let host = host.ok_or(OriginRejection::MissingHost)?;
    if origin.is_empty() || host.is_empty() {
        return Err(OriginRejection::Malformed);
    }
    if origin.eq_ignore_ascii_case("null") {
        return Err(OriginRejection::Malformed);
    }
    let (scheme, authority) = origin.split_once("://").ok_or(OriginRejection::Malformed)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(OriginRejection::Scheme);
    }
    if authority.is_empty()
        || authority.chars().any(|c| {
            matches!(c, '/' | '?' | '#' | '@' | ',' | '\\')
                || c.is_ascii_whitespace()
                || c.is_ascii_control()
        })
    {
        return Err(OriginRejection::Malformed);
    }
    if host.chars().any(|c| {
        matches!(c, '/' | '?' | '#' | '@' | ',' | '\\')
            || c.is_ascii_whitespace()
            || c.is_ascii_control()
    }) {
        return Err(OriginRejection::Malformed);
    }
    if authority.eq_ignore_ascii_case(host) {
        Ok(())
    } else {
        Err(OriginRejection::Mismatch)
    }
}

// ---------------- 路径与尺寸 ----------------

/// 把 `path` 解析成终端 cwd。
///
/// - 缺失 → `/`；空串、NUL、相对路径 → 400。
/// - `Policy::classify_entry` 解析软链后判断禁区；禁区 403。
/// - 末段本身是软链 → 403：终端只接受真实目录，避免同一目标因写法不同
///   得到不同结果；祖先软链会解析后按真实路径判定。
/// - 不存在 → 404；不是目录 → 400。
fn terminal_path(raw: Option<&str>, fs: &FileSystem) -> Result<PathBuf, ApiError> {
    let raw = raw.unwrap_or("/");
    if raw.is_empty() {
        return Err(ApiError::BadRequest("path 不能为空".into()));
    }
    if raw.contains('\0') {
        return Err(ApiError::BadRequest("path 不能包含 NUL 字节".into()));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(ApiError::BadRequest(format!("路径必须是绝对路径：{raw}")));
    }

    let resolved = fs
        .policy()
        .classify_entry(path)
        .map_err(file_error_to_api)?;
    if resolved.access.is_forbidden() {
        return Err(ApiError::Forbidden(FORBIDDEN_MESSAGE.into()));
    }
    match std::fs::symlink_metadata(&resolved.entry) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(ApiError::Forbidden(
                "终端不能以软链目录作为工作目录，请使用真实路径".into(),
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(resolved.entry.display().to_string()));
        }
        Err(err) => {
            return Err(ApiError::Internal(format!(
                "{} 无法读取：{err}",
                resolved.entry.display()
            )));
        }
    }
    match std::fs::metadata(&resolved.real) {
        Ok(meta) if meta.is_dir() => Ok(resolved.real),
        Ok(_) => Err(ApiError::BadRequest(format!(
            "终端只能以目录为工作目录：{raw}"
        ))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(ApiError::NotFound(resolved.real.display().to_string()))
        }
        Err(err) => Err(ApiError::Internal(format!(
            "{} 无法读取：{err}",
            resolved.real.display()
        ))),
    }
}

fn file_error_to_api(err: FileError) -> ApiError {
    match err {
        FileError::Forbidden(msg) => ApiError::Forbidden(msg),
        FileError::NotFound(what) => ApiError::NotFound(what),
        FileError::Io(msg) => ApiError::Internal(msg),
        other => ApiError::BadRequest(other.to_string()),
    }
}

/// 握手尺寸：缺省 80×24；给了就必须是范围内的整数，否则 400。
fn parse_size(cols: Option<&str>, rows: Option<&str>) -> Result<(u16, u16), String> {
    let cols = parse_size_one("cols", cols, 80, MIN_COLS, MAX_COLS)?;
    let rows = parse_size_one("rows", rows, 24, MIN_ROWS, MAX_ROWS)?;
    Ok((cols, rows))
}

fn parse_size_one(
    name: &str,
    raw: Option<&str>,
    default: u16,
    min: u16,
    max: u16,
) -> Result<u16, String> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    let value: u16 = raw
        .parse()
        .map_err(|_| format!("{name} 必须是整数（收到 {raw:?}）"))?;
    if !(min..=max).contains(&value) {
        return Err(format!("{name} 必须在 {min}~{max} 之间（收到 {value}）"));
    }
    Ok(value)
}

/// resize 的夹紧规则：越界值不报错（终端尺寸变化频繁，不值得断开），
/// 统一夹到合法区间后交给 master.resize。
fn clamp_size(cols: u64, rows: u64) -> (u16, u16) {
    let cols = cols.clamp(MIN_COLS as u64, MAX_COLS as u64) as u16;
    let rows = rows.clamp(MIN_ROWS as u64, MAX_ROWS as u64) as u16;
    (cols, rows)
}

/// `$SHELL` 必须是绝对路径、存在、是普通文件且可执行；否则依次退
/// `/bin/bash`、`/bin/sh`。返回 `None` 时握手直接 500，不会 spawn。
fn shell_path(env_shell: Option<&str>) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(3);
    if let Some(raw) = env_shell {
        candidates.push(PathBuf::from(raw));
    }
    candidates.push(PathBuf::from("/bin/bash"));
    candidates.push(PathBuf::from("/bin/sh"));
    candidates.into_iter().find(|path| usable_shell(path))
}

fn usable_shell(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    if !path.is_absolute() {
        return false;
    }
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

// ---------------- 会话生命周期 ----------------

/// 一次终端会话的目标。宿主与容器共用其余生命周期、配额、审计与回收代码，
/// 只有命令构造和审计/ready 的目标标识不同。
enum TerminalTarget {
    Host { cwd: PathBuf, shell: PathBuf },
    Container { name: ContainerName },
}

impl TerminalTarget {
    /// 构造 PTY 里执行的命令。容器分支固定 argv，不经过宿主 shell。
    fn command(&self) -> CommandBuilder {
        match self {
            Self::Host { cwd, shell } => host_command(shell, cwd),
            Self::Container { name } => container_command(name),
        }
    }

    /// `terminal_open` 的 detail：host 记宿主 cwd，container 只记容器名。
    fn open_detail(&self, session_id: &str) -> String {
        match self {
            Self::Host { cwd, .. } => format!("session={session_id} cwd={}", cwd.display()),
            Self::Container { name } => format!("session={session_id} container={name}"),
        }
    }

    /// `terminal_close` 的 detail：目标标识 + 时长 + 退出码/原因。
    fn close_detail(&self, session_id: &str, duration: Duration, reason: CloseReason) -> String {
        match self {
            Self::Host { cwd, .. } => format!(
                "session={session_id} cwd={} duration={}s {}",
                cwd.display(),
                duration.as_secs(),
                reason.audit_fragment()
            ),
            Self::Container { name } => format!(
                "session={session_id} container={name} duration={}s {}",
                duration.as_secs(),
                reason.audit_fragment()
            ),
        }
    }

    /// 握手成功后的 ready 帧。host 保持旧的 `cwd`/`shell` 字段；container
    /// 用 `target` + `container`，不把宿主 cwd 泄露给容器终端客户端。
    fn ready(&self, session_id: &str) -> Value {
        match self {
            Self::Host { cwd, shell } => json!({
                "type": "ready",
                "session": session_id,
                "target": "host",
                "cwd": cwd.display().to_string(),
                "shell": shell.display().to_string(),
            }),
            Self::Container { name } => json!({
                "type": "ready",
                "session": session_id,
                "target": "container",
                "container": name.as_str(),
                "shell": "sh",
            }),
        }
    }

    /// 日志字段：不把宿主 cwd 写进容器终端日志。
    fn log_label(&self) -> String {
        match self {
            Self::Host { cwd, .. } => format!("cwd={}", cwd.display()),
            Self::Container { name } => format!("container={name}"),
        }
    }
}

struct SessionCtx {
    state: AppState,
    who: Identity,
    ip: String,
    session_id: String,
    target: TerminalTarget,
    cols: u16,
    rows: u16,
    limits: Limits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloseReason {
    Exit(i32),
    ClientClosed,
    ClientError,
    Idle,
    Lifetime,
    InputBacklog,
    PtyClosed,
}

impl CloseReason {
    /// 审计 detail 里的收尾字段。退出码与原因是给人看的，不含输入。
    fn audit_fragment(self) -> String {
        match self {
            Self::Exit(code) => format!("exit_code={code}"),
            Self::ClientClosed => "reason=client_closed".into(),
            Self::ClientError => "reason=client_error".into(),
            Self::Idle => "reason=idle_timeout".into(),
            Self::Lifetime => "reason=max_lifetime".into(),
            Self::InputBacklog => "reason=input_backlog".into(),
            Self::PtyClosed => "reason=pty_closed".into(),
        }
    }
}

/// 服务端主动关闭时发给客户端的 `error` 文案与关闭码。
fn close_message(reason: CloseReason) -> Option<(&'static str, u16)> {
    match reason {
        CloseReason::Idle => Some(("终端空闲超过 30 分钟，已自动关闭", 1013)),
        CloseReason::Lifetime => Some(("终端已达到最长 8 小时，已自动关闭", 1013)),
        CloseReason::InputBacklog => Some(("终端输入积压过多，已关闭", 1013)),
        CloseReason::PtyClosed => Some(("终端进程已结束", 1011)),
        CloseReason::Exit(_) | CloseReason::ClientClosed | CloseReason::ClientError => None,
    }
}

async fn run_session(socket: WebSocket, ctx: SessionCtx, _guard: SessionGuard) {
    let SessionCtx {
        state,
        who,
        ip,
        session_id,
        target,
        cols,
        rows,
        limits,
    } = ctx;

    let (io, cleanup) = match spawn_pty_command(target.command(), cols, rows) {
        Ok(pair) => pair,
        Err(err) => {
            tracing::error!(session = %session_id, error = %err, "终端启动失败");
            send_error_and_close(socket, "终端启动失败，请查看面板日志", 1011).await;
            return;
        }
    };

    let open_detail = target.open_detail(&session_id);
    if let Err(err) = state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "terminal_open",
        Some(&open_detail),
    ) {
        tracing::error!(session = %session_id, error = %err, "终端审计写入失败");
        drop(io);
        shutdown_pty(cleanup).await;
        send_error_and_close(socket, "终端启动失败，请查看面板日志", 1011).await;
        return;
    }

    let ready = target.ready(&session_id).to_string();

    let mut socket = socket;
    if let Err(err) = socket.send(Message::Text(ready.into())).await {
        tracing::debug!(session = %session_id, error = %err, "终端 ready 发送失败");
        record_close(
            &state,
            &who,
            &ip,
            &session_id,
            &target,
            Duration::ZERO,
            CloseReason::ClientClosed,
        );
        drop(io);
        shutdown_pty(cleanup).await;
        return;
    }
    tracing::info!(
        session = %session_id,
        user = %who.username,
        destination = %target.log_label(),
        "终端会话已打开"
    );

    let started = Instant::now();
    let mut last_input = started;
    let PtyIo {
        input,
        output,
        mut exit,
    } = io;
    let (sink, mut stream) = socket.split();
    let (control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel::<ServerFrame>();
    let writer_task = tokio::spawn(forward_to_client(sink, output, control_rx));

    let outcome = loop {
        let (deadline, kind) = next_deadline(started, last_input, &limits);
        let sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline));
        tokio::pin!(sleep);
        tokio::select! {
            _ = &mut sleep => {
                break match kind {
                    DeadlineKind::Idle => CloseReason::Idle,
                    DeadlineKind::Lifetime => CloseReason::Lifetime,
                };
            }
            incoming = stream.next() => {
                match incoming {
                    None => break CloseReason::ClientClosed,
                    Some(Err(err)) => {
                        // 错误文本可能含帧细节，不含终端输入；debug 级别足够。
                        tracing::debug!(session = %session_id, error = %err, "终端客户端读失败");
                        break CloseReason::ClientError;
                    }
                    Some(Ok(Message::Binary(data))) => {
                        last_input = Instant::now();
                        match input.try_send(PtyCmd::Input(data.to_vec())) {
                            Ok(()) => {}
                            Err(TrySendError::Full(_)) => break CloseReason::InputBacklog,
                            Err(TrySendError::Disconnected(_)) => break CloseReason::PtyClosed,
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        last_input = Instant::now();
                        apply_resize(text.as_str(), &input);
                    }
                    Some(Ok(Message::Close(_))) => break CloseReason::ClientClosed,
                    // Ping/Pong 由 tungstenite 处理；应用层不需要额外动作。
                    Some(Ok(_)) => {}
                }
            }
            exit_code = &mut exit => {
                break CloseReason::Exit(exit_code.unwrap_or(-1));
            }
        }
    };

    let duration = started.elapsed();
    // 先关输入通道：写线程处理完已排队命令后退出并释放 master，随后
    // shutdown 里的 join 才有意义。
    drop(input);
    record_close(&state, &who, &ip, &session_id, &target, duration, outcome);
    tracing::info!(
        session = %session_id,
        user = %who.username,
        destination = %target.log_label(),
        duration_secs = duration.as_secs(),
        "终端会话已关闭"
    );

    match outcome {
        CloseReason::Exit(code) => {
            let _ = control_tx.send(ServerFrame::Exit(code));
        }
        CloseReason::ClientClosed => {
            // 对客户端发来的 Close 回一个正常关闭帧，按 RFC 6455 收尾。
            let _ = control_tx.send(ServerFrame::Close(1000));
        }
        CloseReason::ClientError => {
            let _ = control_tx.send(ServerFrame::Stop);
        }
        reason => {
            if let Some((message, code)) = close_message(reason) {
                let _ = control_tx.send(ServerFrame::Error(message.into(), code));
            } else {
                let _ = control_tx.send(ServerFrame::Stop);
            }
        }
    }
    drop(control_tx);

    // 客户端先断了就让它尽快结束；正常 exit 有 500ms 排空窗口。
    let mut writer_task = writer_task;
    tokio::select! {
        _ = &mut writer_task => {}
        _ = tokio::time::sleep(Duration::from_secs(3)) => {
            writer_task.abort();
        }
    }

    shutdown_pty(cleanup).await;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeadlineKind {
    Idle,
    Lifetime,
}

/// 下一次服务端主动回收的时刻。空闲与绝对寿命取更早者；相等时按寿命算。
fn next_deadline(
    started: Instant,
    last_input: Instant,
    limits: &Limits,
) -> (Instant, DeadlineKind) {
    let idle = last_input + limits.idle;
    let lifetime = started + limits.max_lifetime;
    if lifetime <= idle {
        (lifetime, DeadlineKind::Lifetime)
    } else {
        (idle, DeadlineKind::Idle)
    }
}

/// 控制帧走独立的有界通道，主循环永远不会被慢客户端阻塞在 `send` 上。
enum ServerFrame {
    Exit(i32),
    Error(String, u16),
    Close(u16),
    Stop,
}

async fn forward_to_client<S>(
    mut sink: S,
    mut output: tokio::sync::mpsc::Receiver<Vec<u8>>,
    mut control: tokio::sync::mpsc::UnboundedReceiver<ServerFrame>,
) where
    S: futures_util::Sink<Message> + Unpin,
{
    let mut output_open = true;
    loop {
        tokio::select! {
            frame = control.recv() => {
                match frame {
                    Some(ServerFrame::Stop) | None => return,
                    Some(ServerFrame::Close(code)) => {
                        let _ = send_close(&mut sink, code).await;
                        return;
                    }
                    Some(ServerFrame::Error(message, code)) => {
                        let text = json!({"type": "error", "message": message}).to_string();
                        let _ = sink.send(Message::Text(text.into())).await;
                        let _ = send_close(&mut sink, code).await;
                        return;
                    }
                    Some(ServerFrame::Exit(code)) => {
                        drain_output(&mut sink, &mut output).await;
                        let text = json!({"type": "exit", "code": code}).to_string();
                        let _ = sink.send(Message::Text(text.into())).await;
                        let _ = send_close(&mut sink, 1000).await;
                        return;
                    }
                }
            }
            chunk = output.recv(), if output_open => {
                match chunk {
                    Some(bytes) => {
                        if sink.send(Message::Binary(bytes.into())).await.is_err() {
                            return;
                        }
                    }
                    None => output_open = false,
                }
            }
            else => return,
        }
    }
}

/// 子进程退出时尽量把 PTY 里尚未读出的最后一段输出送完；最多等 500ms，
/// 防止某个后代进程仍握着 slave fd 把连接拖住。
async fn drain_output<S>(sink: &mut S, output: &mut tokio::sync::mpsc::Receiver<Vec<u8>>)
where
    S: futures_util::Sink<Message> + Unpin,
{
    let deadline = tokio::time::sleep(Duration::from_millis(500));
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            chunk = output.recv() => {
                match chunk {
                    Some(bytes) => {
                        if sink.send(Message::Binary(bytes.into())).await.is_err() {
                            return;
                        }
                    }
                    None => return,
                }
            }
            _ = &mut deadline => return,
        }
    }
}

async fn send_close<S>(sink: &mut S, code: u16)
where
    S: futures_util::Sink<Message> + Unpin,
{
    let frame = CloseFrame {
        code,
        reason: "".into(),
    };
    let _ = sink.send(Message::Close(Some(frame))).await;
    let _ = sink.flush().await;
}

async fn send_error_and_close(mut socket: WebSocket, message: &str, code: u16) {
    let text = json!({"type": "error", "message": message}).to_string();
    let _ = socket.send(Message::Text(text.into())).await;
    let _ = send_close(&mut socket, code).await;
}

fn apply_resize(text: &str, input: &SyncSender<PtyCmd>) {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if value.get("type").and_then(Value::as_str) != Some("resize") {
        return;
    }
    let (Some(cols), Some(rows)) = (
        value.get("cols").and_then(Value::as_u64),
        value.get("rows").and_then(Value::as_u64),
    ) else {
        return;
    };
    let (cols, rows) = clamp_size(cols, rows);
    // resize 丢一次不影响正确性；没必要为了它断开会话。
    let _ = input.try_send(PtyCmd::Resize(cols, rows));
}

fn record_close(
    state: &AppState,
    who: &Identity,
    ip: &str,
    session_id: &str,
    target: &TerminalTarget,
    duration: Duration,
    reason: CloseReason,
) {
    let detail = target.close_detail(session_id, duration, reason);
    if let Err(err) = state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        "terminal_close",
        Some(&detail),
    ) {
        tracing::warn!(session = %session_id, error = %err, "终端关闭审计写入失败");
    }
}

// ---------------- PTY ----------------

enum PtyCmd {
    Input(Vec<u8>),
    Resize(u16, u16),
}

struct PtyIo {
    input: SyncSender<PtyCmd>,
    output: tokio::sync::mpsc::Receiver<Vec<u8>>,
    exit: tokio::sync::oneshot::Receiver<i32>,
}

/// 线程与子进程的收尾资源。drop 时兜底 HUP+SIGKILL 整个 session；
/// 正常路径走 [`shutdown_pty`] 做完整回收。
struct PtyCleanup {
    killer: Box<dyn ChildKiller + Send + Sync>,
    session_pid: Option<i32>,
    /// 启动时 `/proc/<pid>/stat` 的 starttime；用于确认 PID 没被复用。
    session_start: Option<u64>,
    waiter: Option<std::thread::JoinHandle<()>>,
    reader: Option<std::thread::JoinHandle<()>>,
    writer: Option<std::thread::JoinHandle<()>>,
    done: bool,
}

impl Drop for PtyCleanup {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        // 异步任务被整体取消（例如服务关停）时没有机会做完整 join：
        // HUP 之后立即 SIGKILL 整个 session，宁可粗暴也不留孤儿。
        let _ = self.killer.kill();
        if let Some(pid) = self.session_pid {
            signal_session(pid, self.session_start, libc::SIGHUP);
            signal_session(pid, self.session_start, libc::SIGKILL);
        }
    }
}

async fn shutdown_pty(cleanup: PtyCleanup) {
    let task = tokio::task::spawn_blocking(move || {
        let mut cleanup = cleanup;
        cleanup.shutdown_blocking();
    });
    if let Err(err) = task.await {
        tracing::warn!(error = %err, "终端清理任务失败");
    }
}

impl PtyCleanup {
    fn shutdown_blocking(&mut self) {
        // 主循环结束时 `PtyIo.input` 已 drop；写线程处理完已排队命令后退出
        // 并释放 master。
        let _ = self.killer.kill();
        if let Some(pid) = self.session_pid {
            signal_session(pid, self.session_start, libc::SIGHUP);
        }
        let _ = join_within(&mut self.waiter, Duration::from_millis(1200));
        // shell 已退出或忽略 HUP：把同一 session 里剩下的进程一并清掉，
        // 包括前台命令与后台任务，避免留下孤儿。
        if let Some(pid) = self.session_pid {
            signal_session(pid, self.session_start, libc::SIGKILL);
        }
        let _ = join_within(&mut self.waiter, Duration::from_millis(800));
        let _ = join_within(&mut self.writer, Duration::from_millis(800));
        let _ = join_within(&mut self.reader, Duration::from_millis(800));
        self.done = true;
    }
}

fn join_within(slot: &mut Option<std::thread::JoinHandle<()>>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        let finished = slot.as_ref().is_some_and(|handle| handle.is_finished());
        if finished {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 向「以 `session` 为 session id」的全部进程发信号（Linux `/proc`）。
///
/// portable-pty 在 exec 前 `setsid()`，所以 shell 及其后代共享 session id =
/// shell pid。先按 session 清场，再退化为进程组信号，保证 WS 断开/服务关停
/// 后不留下孤儿。读不到 `/proc` 的平台退回 `kill(-pid)`。
///
/// `expected_start` 是 shell 启动时 `/proc/<pid>/stat` 的 starttime。如果
/// 现在同一 PID 已被别的进程复用（session leader 的 starttime 不同），
/// 整个扫描直接放弃：宁可漏杀（极罕见的 PID 复用窗口），不误杀无关进程。
fn signal_session(session: i32, expected_start: Option<u64>, sig: i32) {
    if session <= 1 {
        return;
    }
    if let Some(expected) = expected_start {
        if let Some(actual) = proc_starttime(session) {
            if actual != expected {
                return;
            }
        }
    }
    let mut scanned = false;
    let mut found = false;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        scanned = true;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|text| text.parse::<i32>().ok()) else {
                continue;
            };
            if pid <= 1 || pid == std::process::id() as i32 {
                continue;
            }
            let Some(stat) = read_proc_stat(pid) else {
                continue;
            };
            if stat.session == session {
                found = true;
                // 进程可能在两次读取之间退出；ESRCH 忽略。
                unsafe {
                    libc::kill(pid, sig);
                }
            }
        }
    }
    // `/proc` 不可读或整棵树都读不到时，退化为进程组信号：session leader
    // 的进程组 id 就是它自己的 pid。正常扫到进程时不重复发。
    if !scanned || !found {
        unsafe {
            libc::kill(-session, sig);
        }
    }
}

/// `/proc/<pid>/stat` 里用得到的字段。comm 可能含空格与括号，只解析最后
/// 一个 `)` 之后的部分：state ppid pgrp session ... starttime(第 20 个)。
struct ProcStat {
    session: i32,
    starttime: u64,
}

fn read_proc_stat(pid: i32) -> Option<ProcStat> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let session = fields.get(3)?.parse::<i32>().ok()?;
    let starttime = fields.get(19)?.parse::<u64>().ok()?;
    Some(ProcStat { session, starttime })
}

fn proc_starttime(pid: i32) -> Option<u64> {
    read_proc_stat(pid).map(|stat| stat.starttime)
}

/// 宿主 shell 的命令：只决定从哪个目录起步；其余环境与旧实现完全一致。
fn host_command(shell: &Path, cwd: &Path) -> CommandBuilder {
    let mut command = CommandBuilder::new(shell);
    command.cwd(cwd);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    // 保留调用方的 LANG；缺失或空白时才给一个 UTF-8 兜底。
    let lang = std::env::var("LANG")
        .ok()
        .filter(|lang| !lang.trim().is_empty());
    if lang.is_none() {
        command.env("LANG", "C.UTF-8");
    }
    command.env("SHELL", shell);
    command
}

/// 容器终端的命令：固定 `docker exec -e TERM=xterm-256color -it <name> sh`。
/// 不设 cwd/SHELL，不经宿主 shell；容器内没有 `sh` 时由 Docker 报错退出。
fn container_command(name: &ContainerName) -> CommandBuilder {
    let mut command = CommandBuilder::new("docker");
    command.args([
        "exec",
        "-e",
        "TERM=xterm-256color",
        "-it",
        name.as_str(),
        "sh",
    ]);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    // 测试替身：让 PTY 从假 docker 目录解析 `docker`，不碰宿主安装。
    #[cfg(test)]
    if let Some(path) = test_docker_path() {
        command.env("PATH", path);
    }
    command
}

/// 测试专用：`container_command` 通过它把假 docker 目录放到子进程 PATH 的
/// 最前面。生产构建不包含这段代码，也不会读取任何外部覆盖。
#[cfg(test)]
static TEST_DOCKER_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(test)]
fn set_test_docker_dir(dir: PathBuf) {
    *TEST_DOCKER_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(dir);
}

#[cfg(test)]
fn test_docker_path() -> Option<std::ffi::OsString> {
    let dir = TEST_DOCKER_DIR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()?;
    let mut path = dir.into_os_string();
    if let Some(base) = std::env::var_os("PATH") {
        path.push(":");
        path.push(base);
    }
    Some(path)
}

fn spawn_pty_command(
    command: CommandBuilder,
    cols: u16,
    rows: u16,
) -> Result<(PtyIo, PtyCleanup), String> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| format!("openpty 失败：{err}"))?;
    let PtyPair { slave, master } = pair;

    let child = slave
        .spawn_command(command)
        .map_err(|err| format!("spawn 失败：{err}"))?;
    // 父进程必须关掉 slave，否则 PTY 读端永远等不到 EOF。
    drop(slave);

    let reader = match master.try_clone_reader() {
        Ok(reader) => reader,
        Err(err) => {
            let mut killer = child.clone_killer();
            let _ = killer.kill();
            return Err(format!("PTY reader 失败：{err}"));
        }
    };
    let writer = match master.take_writer() {
        Ok(writer) => writer,
        Err(err) => {
            let mut killer = child.clone_killer();
            let _ = killer.kill();
            return Err(format!("PTY writer 失败：{err}"));
        }
    };
    let session_pid = child.process_id().map(|pid| pid as i32);
    let session_start = session_pid.and_then(proc_starttime);
    let killer = child.clone_killer();

    let (output_tx, output_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(OUTPUT_QUEUE);
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel::<i32>();
    let (input_tx, input_rx) = sync_channel::<PtyCmd>(INPUT_QUEUE);

    let reader_thread = match std::thread::Builder::new()
        .name("zaobot-tty-reader".into())
        .spawn(move || {
            let mut reader = reader;
            let mut buf = [0u8; READ_CHUNK];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if output_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }) {
        Ok(handle) => handle,
        Err(err) => {
            let mut killer = child.clone_killer();
            let _ = killer.kill();
            return Err(format!("启动 PTY 读线程失败：{err}"));
        }
    };

    let writer_thread = match std::thread::Builder::new()
        .name("zaobot-tty-writer".into())
        .spawn(move || {
            let mut writer = writer;
            while let Ok(command) = input_rx.recv() {
                match command {
                    PtyCmd::Input(bytes) => {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                        let _ = writer.flush();
                    }
                    PtyCmd::Resize(cols, rows) => {
                        let _ = master.resize(PtySize {
                            rows,
                            cols,
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
            }
            // master 与 writer 在这里一起释放：PTY 关闭后内核会向前台
            // 进程组发 HUP，读线程也能拿到 EOF。
        }) {
        Ok(handle) => handle,
        Err(err) => {
            let mut killer = child.clone_killer();
            let _ = killer.kill();
            return Err(format!("启动 PTY 写线程失败：{err}"));
        }
    };

    let waiter_thread = {
        let mut fail_killer = child.clone_killer();
        match std::thread::Builder::new()
            .name("zaobot-tty-waiter".into())
            .spawn(move || {
                let mut child = child;
                let code = match child.wait() {
                    Ok(status) => status.exit_code() as i32,
                    Err(_) => -1,
                };
                let _ = exit_tx.send(code);
            }) {
            Ok(handle) => handle,
            Err(err) => {
                let _ = fail_killer.kill();
                return Err(format!("启动 PTY 等待线程失败：{err}"));
            }
        }
    };

    let io = PtyIo {
        input: input_tx,
        output: output_rx,
        exit: exit_rx,
    };
    let cleanup = PtyCleanup {
        killer,
        session_pid,
        session_start,
        waiter: Some(waiter_thread),
        reader: Some(reader_thread),
        writer: Some(writer_thread),
        done: false,
    };
    Ok((io, cleanup))
}

// ---------------- 测试 ----------------

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::net::SocketAddr;
    use tokio_tungstenite::tungstenite::Message as ClientMessage;
    use zaobot_core::Db;
    use zaobot_core::auth::hash_password;
    use zaobot_tools::MockRunner;

    type ClientWs = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    type ClientResponse = tokio_tungstenite::tungstenite::handshake::client::Response;

    const PASSWORD: &str = "Admin-12345";

    // ---------- 纯函数 ----------

    #[test]
    fn origin_accepts_matching_host_and_http_scheme() {
        assert_eq!(
            validate_origin(Some("http://127.0.0.1:8080"), Some("127.0.0.1:8080")),
            Ok(())
        );
        assert_eq!(
            validate_origin(
                Some("https://ZaoBot.Example.com"),
                Some("zaobot.example.com")
            ),
            Ok(())
        );
    }

    #[test]
    fn origin_rejects_missing_null_and_wildcard() {
        assert_eq!(
            validate_origin(None, Some("zaobot.example.com")),
            Err(OriginRejection::MissingOrigin)
        );
        assert_eq!(
            validate_origin(Some("http://x"), None),
            Err(OriginRejection::MissingHost)
        );
        assert_eq!(
            validate_origin(Some("null"), Some("x")),
            Err(OriginRejection::Malformed)
        );
        assert_eq!(
            validate_origin(Some("*"), Some("x")),
            Err(OriginRejection::Malformed)
        );
    }

    #[test]
    fn origin_rejects_scheme_and_authority_mismatch() {
        assert_eq!(
            validate_origin(Some("ws://zaobot.example.com"), Some("zaobot.example.com")),
            Err(OriginRejection::Scheme)
        );
        assert_eq!(
            validate_origin(Some("ftp://zaobot.example.com"), Some("zaobot.example.com")),
            Err(OriginRejection::Scheme)
        );
        assert_eq!(
            validate_origin(
                Some("http://zaobot.example.com:8080"),
                Some("zaobot.example.com")
            ),
            Err(OriginRejection::Mismatch),
            "端口必须完全一致"
        );
        assert_eq!(
            validate_origin(Some("http://other.example.com"), Some("zaobot.example.com")),
            Err(OriginRejection::Mismatch)
        );
    }

    #[test]
    fn origin_rejects_paths_userinfo_and_whitespace() {
        for origin in [
            "http://zaobot.example.com/",
            "http://user@zaobot.example.com",
            "http://zaobot.example.com/path",
            "http://zaobot.example.com, http://evil.example",
            "http://zaobot.example.com\n",
        ] {
            assert!(
                validate_origin(Some(origin), Some("zaobot.example.com")).is_err(),
                "{origin:?} 应被拒绝"
            );
        }
    }

    #[test]
    fn size_defaults_and_validation() {
        assert_eq!(parse_size(None, None), Ok((80, 24)));
        assert_eq!(parse_size(Some("120"), Some("30")), Ok((120, 30)));
        assert_eq!(
            parse_size(Some("19"), None),
            Err("cols 必须在 20~300 之间（收到 19）".into())
        );
        assert_eq!(
            parse_size(Some("301"), None),
            Err("cols 必须在 20~300 之间（收到 301）".into())
        );
        assert_eq!(
            parse_size(None, Some("4")),
            Err("rows 必须在 5~100 之间（收到 4）".into())
        );
        assert!(parse_size(Some("abc"), None).is_err());
        assert!(parse_size(Some(""), None).is_err());
    }

    #[test]
    fn resize_is_clamped() {
        assert_eq!(clamp_size(1, 1), (20, 5));
        assert_eq!(clamp_size(120, 30), (120, 30));
        assert_eq!(clamp_size(9999, 9999), (300, 100));
    }

    #[test]
    fn deadlines_pick_the_earlier_limit() {
        let now = Instant::now();
        let limits = Limits {
            max_global: 8,
            max_per_user: 3,
            idle: Duration::from_secs(60),
            max_lifetime: Duration::from_secs(3600),
        };
        let (deadline, kind) = next_deadline(now, now, &limits);
        assert_eq!(kind, DeadlineKind::Idle);
        assert_eq!(deadline, now + Duration::from_secs(60));

        let last_input = now + Duration::from_secs(3590);
        let (deadline, kind) = next_deadline(now, last_input, &limits);
        assert_eq!(kind, DeadlineKind::Lifetime);
        assert_eq!(deadline, now + Duration::from_secs(3600));
    }

    #[test]
    fn shell_falls_back_to_a_real_absolute_shell() {
        let shell = shell_path(Some("/definitely/not/a/shell")).expect("WSL 至少有 /bin/sh");
        assert!(shell.is_absolute());
        assert!(usable_shell(&shell));

        let relative = shell_path(Some("bash")).expect("相对路径必须被忽略");
        assert!(relative.is_absolute());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn proc_stat_session_and_starttime_match_the_kernel() {
        let pid = std::process::id() as i32;
        let stat = read_proc_stat(pid).expect("本进程应能读 /proc/self/stat");
        assert_eq!(stat.session, unsafe { libc::getsid(0) });
        assert!(stat.starttime > 0);
        assert_eq!(proc_starttime(pid), Some(stat.starttime));
    }

    #[test]
    fn default_limits_match_the_documented_budget() {
        let limits = Limits::default();
        assert_eq!(limits.max_global, 8);
        assert_eq!(limits.max_per_user, 3);
        assert_eq!(limits.idle, Duration::from_secs(30 * 60));
        assert_eq!(limits.max_lifetime, Duration::from_secs(8 * 3600));
    }

    #[test]
    fn session_registry_enforces_both_limits_and_releases() {
        let sessions = Arc::new(TerminalSessions::new(Limits {
            max_global: 2,
            max_per_user: 1,
            idle: Duration::from_secs(60),
            max_lifetime: Duration::from_secs(60),
        }));
        let first = sessions.try_reserve(1).unwrap();
        assert_eq!(
            sessions.try_reserve(1).err(),
            Some(ReserveRejection::PerUser)
        );
        let second = sessions.try_reserve(2).unwrap();
        assert_eq!(
            sessions.try_reserve(3).err(),
            Some(ReserveRejection::Global)
        );
        drop(first);
        assert_eq!(sessions.active(), 1);
        let replacement = sessions.try_reserve(1).unwrap();
        assert_eq!(sessions.active(), 2);
        drop(second);
        drop(replacement);
        assert_eq!(sessions.active(), 0);
    }

    // ---------- 路径 ----------

    fn temp_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("zaobot-terminal-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    fn test_files(data_dir: &Path) -> FileSystem {
        FileSystem::new(data_dir.to_path_buf(), Vec::new()).unwrap()
    }

    #[test]
    fn terminal_path_accepts_a_real_directory() {
        let data = temp_dir("path-ok");
        let work = temp_dir("path-work");
        let files = test_files(&data);
        let cwd = terminal_path(Some(work.to_str().unwrap()), &files).unwrap();
        assert_eq!(cwd, work.canonicalize().unwrap());
        assert_eq!(terminal_path(None, &files).unwrap(), PathBuf::from("/"));
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn terminal_path_rejects_relative_nul_missing_and_files() {
        let data = temp_dir("path-bad");
        let files = test_files(&data);
        assert!(matches!(
            terminal_path(Some("relative/path"), &files),
            Err(ApiError::BadRequest(_))
        ));
        assert!(matches!(
            terminal_path(Some("/tmp/with\0nul"), &files),
            Err(ApiError::BadRequest(_))
        ));
        assert!(matches!(
            terminal_path(Some(""), &files),
            Err(ApiError::BadRequest(_))
        ));
        let missing = data.join("no-such-dir");
        assert!(matches!(
            terminal_path(Some(missing.to_str().unwrap()), &files),
            Err(ApiError::NotFound(_))
        ));
        let file = data.join("plain.txt");
        std::fs::write(&file, b"x").unwrap();
        assert!(matches!(
            terminal_path(Some(file.to_str().unwrap()), &files),
            Err(ApiError::BadRequest(_))
        ));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn terminal_path_rejects_symlink_leaf_and_forbidden_targets() {
        let data = temp_dir("path-link");
        std::fs::write(data.join("master.key"), b"k").unwrap();
        std::fs::create_dir_all(data.join("real")).unwrap();
        let link = data.join("link");
        std::os::unix::fs::symlink(data.join("real"), &link).unwrap();
        let files = test_files(&data);
        assert!(matches!(
            terminal_path(Some(link.to_str().unwrap()), &files),
            Err(ApiError::Forbidden(_))
        ));
        assert!(matches!(
            terminal_path(Some(data.join("master.key").to_str().unwrap()), &files),
            Err(ApiError::Forbidden(_))
        ));
        // 祖先软链会解析后按真实目录允许：传链接内部的子目录不叫「末段软链」。
        let child = link.join("child");
        std::fs::create_dir_all(&child).unwrap();
        let real = terminal_path(Some(child.to_str().unwrap()), &files).unwrap();
        assert_eq!(real, data.canonicalize().unwrap().join("real/child"));
        let _ = std::fs::remove_dir_all(&data);
    }

    // ---------- 集成 ----------

    struct Fixture {
        state: AppState,
        db: Db,
        token: String,
        dir: PathBuf,
    }

    fn fixture(tag: &str) -> Fixture {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.clone();
        let db = Db::open(&cfg.db_path()).unwrap();
        let user_id = db
            .create_user("admin", &hash_password(PASSWORD).unwrap(), false)
            .unwrap();
        let token = format!("token-{tag}-{}", std::process::id());
        db.create_session(
            user_id,
            &zaobot_core::auth::hash_token(&token),
            3600,
            Some("127.0.0.1"),
            None,
        )
        .unwrap();
        let state = AppState::for_test(cfg, db.clone());
        Fixture {
            state,
            db,
            token,
            dir,
        }
    }

    async fn serve(app: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        addr
    }

    fn encode_component(raw: &str) -> String {
        raw.replace('%', "%25")
            .replace('/', "%2F")
            .replace(' ', "%20")
            .replace('&', "%26")
            .replace('=', "%3D")
            .replace('?', "%3F")
            .replace('#', "%23")
    }

    fn encode_path(path: &Path) -> String {
        encode_component(&path.to_string_lossy())
    }

    fn ws_request_with(
        addr: SocketAddr,
        token: Option<&str>,
        origin: Option<&str>,
        path: Option<&Path>,
        container: Option<&str>,
    ) -> axum::http::Request<()> {
        let mut url = format!("ws://{addr}/api/terminal/ws?cols=80&rows=24");
        if let Some(path) = path {
            url.push_str("&path=");
            url.push_str(&encode_path(path));
        }
        if let Some(container) = container {
            url.push_str("&container=");
            url.push_str(&encode_component(container));
        }
        let host = addr.to_string();
        let mut builder = axum::http::Request::builder()
            .uri(url)
            .header("host", host)
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==");
        if let Some(origin) = origin {
            builder = builder.header("origin", origin);
        }
        if let Some(token) = token {
            builder = builder.header("cookie", format!("zaobot_sid={token}"));
        }
        builder.body(()).unwrap()
    }

    async fn connect(
        addr: SocketAddr,
        token: Option<&str>,
        origin: Option<&str>,
        path: Option<&Path>,
    ) -> Result<(ClientWs, ClientResponse), tokio_tungstenite::tungstenite::Error> {
        connect_with(addr, token, origin, path, None).await
    }

    async fn connect_with(
        addr: SocketAddr,
        token: Option<&str>,
        origin: Option<&str>,
        path: Option<&Path>,
        container: Option<&str>,
    ) -> Result<(ClientWs, ClientResponse), tokio_tungstenite::tungstenite::Error> {
        tokio_tungstenite::connect_async(ws_request_with(addr, token, origin, path, container))
            .await
    }

    async fn expect_status(
        addr: SocketAddr,
        token: Option<&str>,
        origin: Option<&str>,
        path: Option<&Path>,
        status: u16,
    ) {
        expect_status_with(addr, token, origin, path, None, status).await;
    }

    async fn expect_status_with(
        addr: SocketAddr,
        token: Option<&str>,
        origin: Option<&str>,
        path: Option<&Path>,
        container: Option<&str>,
        status: u16,
    ) {
        match connect_with(addr, token, origin, path, container).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                assert_eq!(response.status().as_u16(), status, "{response:?}");
            }
            Ok((mut socket, _)) => {
                let _ = socket.close(None).await;
                panic!("期望 HTTP {status}，实际握手成功");
            }
            Err(err) => panic!("期望 HTTP {status}，实际错误：{err}"),
        }
    }

    /// 读文本帧直到 `predicate` 命中，同时累计二进制输出；顺手处理 ping。
    async fn read_until_text(
        socket: &mut ClientWs,
        output: &mut Vec<u8>,
        predicate: impl Fn(&str) -> bool,
    ) -> String {
        for _ in 0..10_000 {
            match tokio::time::timeout(Duration::from_secs(10), socket.next())
                .await
                .expect("等待 WebSocket 帧超时")
            {
                Some(Ok(ClientMessage::Text(text))) => {
                    if predicate(text.as_str()) {
                        return text.to_string();
                    }
                }
                Some(Ok(ClientMessage::Binary(bytes))) => output.extend_from_slice(&bytes),
                Some(Ok(ClientMessage::Close(frame))) => {
                    panic!("对端提前关闭：{frame:?}");
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => panic!("WebSocket 读失败：{err}"),
                None => panic!("WebSocket 流提前结束"),
            }
        }
        panic!("等待文本帧超限");
    }

    async fn wait_output(socket: &mut ClientWs, output: &mut Vec<u8>, marker: &str) {
        for _ in 0..20 {
            if String::from_utf8_lossy(output).contains(marker) {
                return;
            }
            match tokio::time::timeout(Duration::from_secs(1), socket.next()).await {
                Ok(Some(Ok(ClientMessage::Binary(bytes)))) => {
                    output.extend_from_slice(&bytes);
                }
                Ok(Some(Ok(ClientMessage::Ping(payload)))) => {
                    let _ = socket.send(ClientMessage::Pong(payload)).await;
                }
                Ok(Some(Ok(ClientMessage::Text(_)))) => {}
                Ok(Some(Ok(ClientMessage::Close(frame)))) => {
                    panic!("等待 {marker:?} 时对端关闭：{frame:?}")
                }
                Ok(Some(Err(err))) => panic!("等待 {marker:?} 时读失败：{err}"),
                Ok(None) => panic!("等待 {marker:?} 时连接结束"),
                Err(_) => {
                    // 检查超时前可能已有足够输出；否则下一轮继续。
                    if String::from_utf8_lossy(output).contains(marker) {
                        return;
                    }
                }
                Ok(Some(Ok(_))) => {}
            }
        }
        panic!(
            "未收到标记 {marker:?}；当前输出：{}",
            String::from_utf8_lossy(output)
        );
    }

    async fn open_ready(addr: SocketAddr, token: &str, path: Option<&Path>) -> (ClientWs, Value) {
        open_ready_with(addr, token, path, None).await
    }

    async fn open_ready_with(
        addr: SocketAddr,
        token: &str,
        path: Option<&Path>,
        container: Option<&str>,
    ) -> (ClientWs, Value) {
        let origin = format!("http://{addr}");
        let (socket, _) = connect_with(addr, Some(token), Some(&origin), path, container)
            .await
            .expect("握手应当成功");
        let mut socket = socket;
        let mut output = Vec::new();
        let text =
            read_until_text(&mut socket, &mut output, |text| text.contains("\"ready\"")).await;
        let ready: Value = serde_json::from_str(&text).unwrap();
        (socket, ready)
    }

    async fn wait_active_at_most(sessions: &Arc<TerminalSessions>, max: usize) {
        for _ in 0..100 {
            if sessions.active() <= max {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!(
            "会话名额没有及时释放：active={}，期望 <= {max}",
            sessions.active()
        );
    }

    fn pid_exists(pid: i32) -> bool {
        unsafe { libc::kill(pid, 0) == 0 }
    }

    async fn wait_pid_gone(pid: i32) {
        for _ in 0..100 {
            if !pid_exists(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("终端进程 {pid} 仍在运行");
    }

    fn audit_rows(db: &Db) -> Vec<(String, String)> {
        db.recent_audit(50)
            .unwrap()
            .into_iter()
            .map(|row| (row.action, row.detail.unwrap_or_default()))
            .collect()
    }

    async fn wait_audit(db: &Db, action: &str) -> (String, String) {
        for _ in 0..100 {
            if let Some(row) = audit_rows(db)
                .into_iter()
                .find(|(recorded, _)| recorded == action)
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("等待审计 {action} 超时");
    }

    // ---------- 假 docker ----------

    /// 测试进程内共享一个假 docker 目录：脚本同时处理 `--version`、
    /// `inspect zaobotc36running` 与固定的 `exec -e TERM=... -it ... sh`。
    /// `exec` 分支先记录 argv，再 `exec sh`，让容器终端跑在真实 PTY 上。
    fn fake_docker_dir() -> PathBuf {
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        DIR.get_or_init(|| {
            let dir = temp_dir("fake-docker");
            let exec_log = dir.join("exec-args.log");
            let script = dir.join("docker");
            let body = format!(
                r#"#!/bin/sh
set -eu
case "$1" in
  --version)
    echo "Docker version 27.3.1, build c36fake"
    ;;
  inspect)
    if [ "$2" = "zaobotc36running" ]; then
      printf '%s\n' '[{{"Id":"c36fake","Name":"/zaobotc36running","State":{{"Status":"running"}},"Config":{{"Image":"alpine:3.20"}}}}]'
    else
      echo "Error: no such object: $2" >&2
      exit 1
    fi
    ;;
  exec)
    printf '%s\n' "$*" > "{log}"
    if [ "$2" != "-e" ] || [ "$3" != "TERM=xterm-256color" ] || [ "$4" != "-it" ] || [ "$6" != "sh" ]; then
      echo "unexpected exec argv: $*" >&2
      exit 3
    fi
    exec sh
    ;;
  *)
    echo "fake docker: unsupported: $*" >&2
    exit 2
    ;;
esac
"#,
                log = exec_log.display()
            );
            std::fs::write(&script, body).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            set_test_docker_dir(dir.clone());
            dir
        })
        .clone()
    }

    fn fake_exec_log(dir: &Path) -> PathBuf {
        dir.join("exec-args.log")
    }

    /// 走假 docker 脚本的执行器：探测、`inspect` 与 `version` 都落到同一个
    /// 脚本上，不调用宿主真实的 `docker`。
    struct FakeDockerRunner {
        script: PathBuf,
    }

    impl FakeDockerRunner {
        fn new(dir: &Path) -> Self {
            Self {
                script: dir.join("docker"),
            }
        }
    }

    #[async_trait::async_trait]
    impl zaobot_tools::CommandRunner for FakeDockerRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<zaobot_tools::CmdOutput> {
            assert_eq!(program, "docker", "容器终端只应调用 docker");
            let output = tokio::process::Command::new(&self.script)
                .args(args)
                .output()
                .await
                .map_err(|err| {
                    zaobot_tools::ToolError::Unavailable(format!("假 docker 启动失败：{err}"))
                })?;
            Ok(zaobot_tools::CmdOutput {
                code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }
    }

    #[tokio::test]
    async fn handshake_rejects_auth_origin_method_and_bad_paths() {
        let f = fixture("terminal-reject");
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(f.state.clone(), sessions.clone())).await;
        let origin = format!("http://{addr}");

        // 未登录：AuthUser 在 spawn 之前 401。
        expect_status(addr, None, Some(&origin), None, 401).await;

        // 非 GET：路由方法不匹配，405。
        let response = reqwest::Client::new()
            .post(format!("http://{addr}/api/terminal/ws"))
            .header("origin", &origin)
            .header("cookie", format!("zaobot_sid={}", f.token))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 405);

        // 缺 Origin / 跨站 Origin：403，且不 spawn。
        expect_status(addr, Some(&f.token), None, None, 403).await;
        expect_status(addr, Some(&f.token), Some("http://evil.example"), None, 403).await;
        expect_status(addr, Some(&f.token), Some("*"), None, 403).await;
        expect_status(addr, Some(&f.token), Some("ws://evil.example"), None, 403).await;

        // 路径：相对 400、文件 400、软链目录 403、禁区 403。
        expect_status(
            addr,
            Some(&f.token),
            Some(&origin),
            Some(Path::new("etc")),
            400,
        )
        .await;
        let file = f.dir.join("plain.txt");
        std::fs::write(&file, b"x").unwrap();
        expect_status(addr, Some(&f.token), Some(&origin), Some(&file), 400).await;
        let link = f.dir.join("dir-link");
        std::os::unix::fs::symlink(&f.dir, &link).unwrap();
        expect_status(addr, Some(&f.token), Some(&origin), Some(&link), 403).await;
        std::fs::write(f.dir.join("master.key"), b"k").unwrap();
        expect_status(
            addr,
            Some(&f.token),
            Some(&origin),
            Some(&f.dir.join("master.key")),
            403,
        )
        .await;

        // must_change_password 沿用 AuthUser：即使握手头齐全也 403。
        let init_id =
            f.db.create_user("init", &hash_password("Init-12345").unwrap(), true)
                .unwrap();
        let init_token = "init-token";
        f.db.create_session(
            init_id,
            &zaobot_core::auth::hash_token(init_token),
            3600,
            Some("127.0.0.1"),
            None,
        )
        .unwrap();
        expect_status(addr, Some(init_token), Some(&origin), None, 403).await;

        // 全部拒绝路径都没有预留名额，更没有 spawn PTY。
        assert_eq!(sessions.active(), 0);
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn ready_echo_resize_and_disconnect_kill_the_shell() {
        let f = fixture("terminal-echo");
        let app = crate::build_router(f.state.clone());
        let addr = serve(app).await;

        // 外层安全头仍然生效（终端路由 merge 在最外层，不是 /api 超时组）。
        let response = reqwest::Client::new()
            .get(format!("http://{addr}/api/terminal/ws"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 401);
        assert!(
            response.headers().contains_key("content-security-policy"),
            "终端路由也要经过最外层 CSP"
        );

        let (mut socket, ready) = open_ready(addr, &f.token, Some(&f.dir)).await;
        assert_eq!(ready["type"], "ready");
        assert!(
            ready["session"].as_str().unwrap().starts_with("t_"),
            "{ready}"
        );
        assert_eq!(
            ready["cwd"],
            f.dir.canonicalize().unwrap().to_str().unwrap()
        );
        let shell = PathBuf::from(ready["shell"].as_str().unwrap());
        assert!(shell.is_absolute() && usable_shell(&shell), "{ready}");

        let mut output = Vec::new();
        // 回显里包含输入原文，标记故意由 printf 拼出来，避免「输入被回显」
        // 被误当成命令输出。
        socket
            .send(ClientMessage::Binary(
                b"printf 'Z%sTTY_OK\\n' AOBOT\n".to_vec().into(),
            ))
            .await
            .unwrap();
        wait_output(&mut socket, &mut output, "ZAOBOTTTY_OK").await;

        // resize 不改变协议，只是让会话继续可用。
        socket
            .send(ClientMessage::Text(
                r#"{"type":"resize","cols":120,"rows":30}"#.into(),
            ))
            .await
            .unwrap();
        socket
            .send(ClientMessage::Binary(
                b"printf 'Z%sTTY_TWO\\n' AOBOT\n".to_vec().into(),
            ))
            .await
            .unwrap();
        wait_output(&mut socket, &mut output, "ZAOBOTTTY_TWO").await;

        // 环境与 cwd 也按约定设置；标记由 printf 拼出，避开输入回显。
        socket
            .send(ClientMessage::Binary(
                b"printf 'ENV%s=%s|%s|%s\\n' '' \"$TERM\" \"$COLORTERM\" \"$(pwd)\"\n"
                    .to_vec()
                    .into(),
            ))
            .await
            .unwrap();
        let expected_env = format!(
            "ENV=xterm-256color|truecolor|{}",
            f.dir.canonicalize().unwrap().display()
        );
        wait_output(&mut socket, &mut output, &expected_env).await;

        socket
            .send(ClientMessage::Binary(
                b"printf 'PID%s=%d\\n' '' $$\n".to_vec().into(),
            ))
            .await
            .unwrap();
        wait_output(&mut socket, &mut output, "PID=").await;
        let text = String::from_utf8_lossy(&output);
        let pid: i32 = text
            .rsplit_once("PID=")
            .and_then(|(_, rest)| {
                let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            })
            .expect("应能从输出里解析 shell pid");
        assert!(pid > 1);

        let session_id = ready["session"].as_str().unwrap().to_string();
        socket.close(None).await.unwrap();
        drop(socket);
        wait_pid_gone(pid).await;

        // 审计：打开含 session 与 cwd，关闭含时长与原因；不记录输入。
        let mut rows = Vec::new();
        for _ in 0..100 {
            rows = audit_rows(&f.db);
            if rows.iter().any(|(action, _)| action == "terminal_close") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let open = rows
            .iter()
            .find(|(action, _)| action == "terminal_open")
            .expect("应有 terminal_open");
        assert!(open.1.contains(&session_id), "{open:?}");
        assert!(
            open.1
                .contains(f.dir.canonicalize().unwrap().to_str().unwrap())
        );
        let close = rows
            .iter()
            .find(|(action, _)| action == "terminal_close")
            .expect("应有 terminal_close");
        assert!(close.1.contains(&session_id), "{close:?}");
        assert!(close.1.contains("duration="), "{close:?}");
        assert!(
            close.1.contains("reason=client_closed"),
            "关闭原因缺失：{close:?}"
        );
        for (_, detail) in &rows {
            assert!(
                !detail.contains("ZAOBOTTTY") && !detail.contains("printf"),
                "审计不应记录终端输入/命令：{detail}"
            );
        }

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn process_exit_reports_code_and_closes() {
        let f = fixture("terminal-exit");
        let addr = serve(router(f.state.clone())).await;
        let (mut socket, _ready) = open_ready(addr, &f.token, Some(&f.dir)).await;
        socket
            .send(ClientMessage::Binary(b"exit 3\n".to_vec().into()))
            .await
            .unwrap();

        let mut output = Vec::new();
        let text =
            read_until_text(&mut socket, &mut output, |text| text.contains("\"exit\"")).await;
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "exit");
        assert_eq!(value["code"], 3);

        // 随后是正常关闭帧。
        let mut closed = false;
        for _ in 0..20 {
            match tokio::time::timeout(Duration::from_secs(2), socket.next()).await {
                Ok(Some(Ok(ClientMessage::Close(frame)))) => {
                    let code = frame.map(|frame| u16::from(frame.code)).unwrap_or(1005);
                    assert_eq!(code, 1000);
                    closed = true;
                    break;
                }
                Ok(Some(Ok(_))) => {}
                Ok(Some(Err(_))) | Ok(None) => break,
                Err(_) => break,
            }
        }
        assert!(closed, "exit 之后应有 1000 关闭帧");

        let rows = audit_rows(&f.db);
        let close = rows
            .iter()
            .find(|(action, _)| action == "terminal_close")
            .expect("应有 terminal_close");
        assert!(close.1.contains("exit_code=3"), "{close:?}");

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn idle_timeout_closes_with_1013_and_releases_quota() {
        let f = fixture("terminal-idle");
        let limits = Limits {
            max_global: 8,
            max_per_user: 3,
            idle: Duration::from_millis(300),
            max_lifetime: Duration::from_secs(60),
        };
        let sessions = Arc::new(TerminalSessions::new(limits));
        let addr = serve(router_with_sessions(f.state.clone(), sessions.clone())).await;
        let (mut socket, ready) = open_ready(addr, &f.token, None).await;
        assert_eq!(ready["cwd"], "/", "path 缺失时默认 /");

        let mut output = Vec::new();
        let text =
            read_until_text(&mut socket, &mut output, |text| text.contains("\"error\"")).await;
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["type"], "error");
        assert!(
            value["message"].as_str().unwrap().contains("空闲"),
            "{value}"
        );

        let frame = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("等待关闭帧超时")
            .expect("连接提前结束")
            .expect("读关闭帧失败");
        match frame {
            ClientMessage::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), 1013);
            }
            other => panic!("期望 1013 关闭帧，实际：{other:?}"),
        }

        wait_active_at_most(&sessions, 0).await;
        let rows = audit_rows(&f.db);
        let close = rows
            .iter()
            .find(|(action, _)| action == "terminal_close")
            .expect("应有 terminal_close");
        assert!(close.1.contains("reason=idle_timeout"), "{close:?}");

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn lifetime_limit_closes_with_1013() {
        let f = fixture("terminal-lifetime");
        let limits = Limits {
            max_global: 8,
            max_per_user: 3,
            idle: Duration::from_secs(60),
            max_lifetime: Duration::from_millis(300),
        };
        let sessions = Arc::new(TerminalSessions::new(limits));
        let addr = serve(router_with_sessions(f.state.clone(), sessions.clone())).await;
        let (mut socket, _ready) = open_ready(addr, &f.token, Some(&f.dir)).await;

        let mut output = Vec::new();
        let text =
            read_until_text(&mut socket, &mut output, |text| text.contains("\"error\"")).await;
        let value: Value = serde_json::from_str(&text).unwrap();
        assert!(
            value["message"].as_str().unwrap().contains("最长"),
            "{value}"
        );

        let frame = tokio::time::timeout(Duration::from_secs(2), socket.next())
            .await
            .expect("等待关闭帧超时")
            .expect("连接提前结束")
            .expect("读关闭帧失败");
        match frame {
            ClientMessage::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 1013),
            other => panic!("期望 1013 关闭帧，实际：{other:?}"),
        }

        wait_active_at_most(&sessions, 0).await;
        let rows = audit_rows(&f.db);
        let close = rows
            .iter()
            .find(|(action, _)| action == "terminal_close")
            .expect("应有 terminal_close");
        assert!(close.1.contains("reason=max_lifetime"), "{close:?}");

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn per_user_quota_returns_429_and_releases_after_close() {
        let f = fixture("terminal-quota");
        let limits = Limits {
            max_global: 4,
            max_per_user: 2,
            idle: Duration::from_secs(60),
            max_lifetime: Duration::from_secs(60),
        };
        let sessions = Arc::new(TerminalSessions::new(limits));
        let addr = serve(router_with_sessions(f.state.clone(), sessions.clone())).await;

        let (first, _) = open_ready(addr, &f.token, Some(&f.dir)).await;
        let (mut second, _) = open_ready(addr, &f.token, Some(&f.dir)).await;

        expect_status(
            addr,
            Some(&f.token),
            Some(&format!("http://{addr}")),
            Some(&f.dir),
            429,
        )
        .await;

        second.close(None).await.unwrap();
        drop(second);
        wait_active_at_most(&sessions, 1).await;

        let origin = format!("http://{addr}");
        let mut replacement = None;
        for _ in 0..50 {
            match connect(addr, Some(&f.token), Some(&origin), Some(&f.dir)).await {
                Ok((socket, _)) => {
                    replacement = Some(socket);
                    break;
                }
                Err(tokio_tungstenite::tungstenite::Error::Http(response))
                    if response.status().as_u16() == 429 =>
                {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(err) => panic!("重连失败：{err}"),
            }
        }
        let mut replacement = replacement.expect("关闭后应及时释放名额");
        let _ = replacement.close(None).await;
        drop(replacement);
        let mut first = first;
        let _ = first.close(None).await;
        drop(first);

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    // ---------- 容器终端 ----------

    const RUNNING_CONTAINER: &str = "zaobotc36running";

    fn mock_docker(inspect_out: zaobot_tools::CmdOutput) -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    zaobot_tools::CmdOutput::ok("Docker version 27.3.1, build test"),
                )
                .stub_args("docker", &["inspect"], inspect_out),
        )
    }

    #[tokio::test]
    async fn container_handshake_rejects_invalid_names_before_pty() {
        let f = fixture("terminal-container-bad-name");
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(f.state.clone(), sessions.clone())).await;
        let origin = format!("http://{addr}");
        let long = "a".repeat(256);

        // 含 `/`、空格、超长、`-` 开头与空串：全部在 spawn 之前 400。
        for name in ["bad/name", "bad name", long.as_str(), "-leading", ""] {
            expect_status_with(addr, Some(&f.token), Some(&origin), None, Some(name), 400).await;
        }
        assert_eq!(sessions.active(), 0, "非法名字不得预留终端名额");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn container_and_path_together_are_rejected() {
        let f = fixture("terminal-container-conflict");
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(f.state.clone(), sessions.clone())).await;
        let origin = format!("http://{addr}");

        expect_status_with(
            addr,
            Some(&f.token),
            Some(&origin),
            Some(&f.dir),
            Some(RUNNING_CONTAINER),
            400,
        )
        .await;
        assert_eq!(sessions.active(), 0, "语义冲突不得预留终端名额");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn container_returns_503_when_docker_is_unavailable() {
        let f = fixture("terminal-container-nodocker");
        // 探测桩没有 docker：DockerState::get 返回 None → 503，不 spawn PTY。
        let st = f
            .state
            .clone()
            .with_runner(Arc::new(zaobot_tools::MockRunner::new()));
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(st, sessions.clone())).await;
        let origin = format!("http://{addr}");

        expect_status_with(
            addr,
            Some(&f.token),
            Some(&origin),
            None,
            Some(RUNNING_CONTAINER),
            503,
        )
        .await;
        assert_eq!(sessions.active(), 0);
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn container_not_running_is_400_before_pty() {
        let f = fixture("terminal-container-stopped");
        let runner = mock_docker(zaobot_tools::CmdOutput::ok(
            r#"[{"Id":"c36stopped","Name":"/zaobotc36stopped","State":{"Status":"exited"},"Config":{"Image":"alpine:3.20"}}]"#,
        ));
        let st = f.state.clone().with_runner(runner);
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(st, sessions.clone())).await;
        let origin = format!("http://{addr}");

        expect_status_with(
            addr,
            Some(&f.token),
            Some(&origin),
            None,
            Some("zaobotc36stopped"),
            400,
        )
        .await;
        assert_eq!(sessions.active(), 0, "未运行容器不得预留终端名额");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn container_not_found_is_400_before_pty() {
        let f = fixture("terminal-container-missing");
        let runner = mock_docker(zaobot_tools::CmdOutput::fail(
            1,
            "Error: no such object: zaobotc36missing",
        ));
        let st = f.state.clone().with_runner(runner);
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(st, sessions.clone())).await;
        let origin = format!("http://{addr}");

        expect_status_with(
            addr,
            Some(&f.token),
            Some(&origin),
            None,
            Some("zaobotc36missing"),
            400,
        )
        .await;
        assert_eq!(sessions.active(), 0);
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn running_container_opens_pty_with_fixed_argv_and_exits_cleanly() {
        let f = fixture("terminal-container-e2e");
        let fake = fake_docker_dir();
        let _ = std::fs::remove_file(fake_exec_log(&fake));
        let st = f
            .state
            .clone()
            .with_runner(Arc::new(FakeDockerRunner::new(&fake)));
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(st, sessions.clone())).await;

        let (mut socket, ready) =
            open_ready_with(addr, &f.token, None, Some(RUNNING_CONTAINER)).await;
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["target"], "container", "{ready}");
        assert_eq!(ready["container"], RUNNING_CONTAINER, "{ready}");
        assert_eq!(ready["shell"], "sh", "{ready}");
        assert!(ready.get("cwd").is_none(), "容器 ready 不应带宿主 cwd");
        let session_id = ready["session"].as_str().unwrap().to_string();

        let mut output = Vec::new();
        socket
            .send(ClientMessage::Binary(
                b"printf 'C36_C%sONTAINER_OK\\n' ''\n".to_vec().into(),
            ))
            .await
            .unwrap();
        wait_output(&mut socket, &mut output, "C36_CONTAINER_OK").await;

        // 假 docker 在 exec 前记录 argv：证明没有宿主 shell、没有额外命令。
        let argv =
            std::fs::read_to_string(fake_exec_log(&fake)).expect("假 docker 应记录 exec argv");
        assert_eq!(
            argv.trim(),
            format!("exec -e TERM=xterm-256color -it {RUNNING_CONTAINER} sh")
        );

        socket.close(None).await.unwrap();
        drop(socket);
        wait_active_at_most(&sessions, 0).await;

        let (action, detail) = wait_audit(&f.db, "terminal_close").await;
        assert_eq!(action, "terminal_close");
        assert!(detail.contains(&session_id), "{detail}");
        assert!(
            detail.contains(&format!("container={RUNNING_CONTAINER}")),
            "{detail}"
        );
        assert!(detail.contains("duration="), "{detail}");
        assert!(detail.contains("reason=client_closed"), "{detail}");
        assert!(
            !detail.contains("cwd="),
            "容器关闭审计不应写宿主 cwd：{detail}"
        );

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn container_audit_uses_container_name_and_never_host_cwd() {
        let f = fixture("terminal-container-audit");
        let fake = fake_docker_dir();
        let st = f
            .state
            .clone()
            .with_runner(Arc::new(FakeDockerRunner::new(&fake)));
        let sessions = Arc::new(TerminalSessions::new(Limits::default()));
        let addr = serve(router_with_sessions(st, sessions.clone())).await;

        let (mut socket, ready) =
            open_ready_with(addr, &f.token, None, Some(RUNNING_CONTAINER)).await;
        let session_id = ready["session"].as_str().unwrap().to_string();

        let (action, open_detail) = wait_audit(&f.db, "terminal_open").await;
        assert_eq!(action, "terminal_open");
        assert!(open_detail.contains(&session_id), "{open_detail}");
        assert!(
            open_detail.contains(&format!("container={RUNNING_CONTAINER}")),
            "{open_detail}"
        );
        assert!(
            !open_detail.contains("cwd="),
            "容器打开审计不应写宿主 cwd：{open_detail}"
        );
        assert!(
            !open_detail.contains(f.dir.to_str().unwrap()),
            "容器审计不应出现面板数据目录：{open_detail}"
        );

        let mut output = Vec::new();
        socket
            .send(ClientMessage::Binary(
                b"printf 'C36_A%sUDIT_OK\\n' ''\n".to_vec().into(),
            ))
            .await
            .unwrap();
        wait_output(&mut socket, &mut output, "C36_AUDIT_OK").await;
        socket.close(None).await.unwrap();
        drop(socket);

        let (_, close_detail) = wait_audit(&f.db, "terminal_close").await;
        assert!(close_detail.contains(&session_id), "{close_detail}");
        assert!(
            close_detail.contains(&format!("container={RUNNING_CONTAINER}")),
            "{close_detail}"
        );
        assert!(!close_detail.contains("cwd="), "{close_detail}");
        // 不记录输入内容（命令里带 C36_AUDIT_OK）。
        assert!(!close_detail.contains("C36_AUDIT_OK"), "{close_detail}");

        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn host_mode_ready_keeps_cwd_and_shell() {
        let f = fixture("terminal-host-unchanged");
        let addr = serve(router(f.state.clone())).await;
        let (mut socket, ready) = open_ready(addr, &f.token, Some(&f.dir)).await;

        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["target"], "host", "{ready}");
        assert_eq!(
            ready["cwd"],
            f.dir.canonicalize().unwrap().to_str().unwrap()
        );
        let shell = PathBuf::from(ready["shell"].as_str().unwrap());
        assert!(shell.is_absolute() && usable_shell(&shell), "{ready}");
        assert!(ready.get("container").is_none(), "{ready}");

        let mut output = Vec::new();
        socket
            .send(ClientMessage::Binary(
                b"printf 'HOST_M%sODE_OK\\n' ''\n".to_vec().into(),
            ))
            .await
            .unwrap();
        wait_output(&mut socket, &mut output, "HOST_MODE_OK").await;
        socket.close(None).await.unwrap();
        drop(socket);

        let (_, detail) = wait_audit(&f.db, "terminal_close").await;
        assert!(detail.contains("cwd="), "{detail}");
        assert!(!detail.contains("container="), "{detail}");
        let _ = std::fs::remove_dir_all(&f.dir);
    }

    #[tokio::test]
    async fn container_and_host_share_the_same_quota() {
        let f = fixture("terminal-container-quota");
        let fake = fake_docker_dir();
        let st = f
            .state
            .clone()
            .with_runner(Arc::new(FakeDockerRunner::new(&fake)));
        let limits = Limits {
            max_global: 4,
            max_per_user: 2,
            idle: Duration::from_secs(60),
            max_lifetime: Duration::from_secs(60),
        };
        let sessions = Arc::new(TerminalSessions::new(limits));
        let addr = serve(router_with_sessions(st, sessions.clone())).await;
        let origin = format!("http://{addr}");

        let (host_socket, _) = open_ready(addr, &f.token, Some(&f.dir)).await;
        let (container_socket, ready) =
            open_ready_with(addr, &f.token, None, Some(RUNNING_CONTAINER)).await;
        assert_eq!(ready["target"], "container");

        // 两种模式占用同一个每用户名额：第三种（无论哪种）都是 429。
        expect_status_with(
            addr,
            Some(&f.token),
            Some(&origin),
            None,
            Some(RUNNING_CONTAINER),
            429,
        )
        .await;
        expect_status(addr, Some(&f.token), Some(&origin), Some(&f.dir), 429).await;

        let mut host_socket = host_socket;
        let mut container_socket = container_socket;
        let _ = host_socket.close(None).await;
        let _ = container_socket.close(None).await;
        drop(host_socket);
        drop(container_socket);
        wait_active_at_most(&sessions, 0).await;

        let _ = std::fs::remove_dir_all(&f.dir);
    }
}
