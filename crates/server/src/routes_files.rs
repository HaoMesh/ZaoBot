//! 文件接口：列目录、读写、上传、下载、压缩、解压。
//!
//! ```text
//! POST   /api/files/reauth                → { token, expires_in }（M15-08）
//! GET    /api/files/list?path=            → Listing + path
//! GET    /api/files/read?path=            → TextFile（≤ 2 MB）
//! GET    /api/files/usage?path=           → UsageReport（递归用量，带硬上限）
//! GET    /api/files/search?path=&q=&limit= → SearchReport（文件名递归搜索）
//! GET    /api/files/backups?path=         → { path, items:[{name,bytes,mtime}] }（M15-09）
//! GET    /api/files/backups/read?path=&name= → TextFile（历史版本预览）
//! POST   /api/files/restore               → { bytes, backup? }（历史版本恢复）
//! PUT    /api/files/write                 → { rev, backup }
//! POST   /api/files/format                → { content, formatter, changed }（只读）
//! POST   /api/files/mkdir                 → { ok, path }
//! POST   /api/files/rename                → { from, to }
//! POST   /api/files/copy                  → { bytes, entries }
//! POST   /api/files/chmod                 → { mode }
//! DELETE /api/files                       → { files, dirs, bytes }
//! PUT    /api/files/upload?path=&overwrite=
//! GET    /api/files/download?path=        → octet-stream + Range
//! POST   /api/files/compress              → { dest }
//! POST   /api/files/extract               → ExtractReport
//! ```
//!
//! 规则全在 `zaobot_files`（ADR-016）：这里只做**参数形态、HTTP 错误映射、
//! 审计与流**。禁区判断、原子写、上传槽位、解压校验都不在这里重写。
//!
//! M15-08：敏感路径（`Policy::needs_reauth`）的**写类**操作要求
//! `X-ZaoBot-Reauth: <token>`。密码只在 `POST /files/reauth` 的请求体里出现
//! 一次，换一个 60 秒、一次性、绑定 user_id 与会话的 token；token 服务端
//! 只存 SHA-256。上传在读 body 与 `begin_upload` 之前校验——400 不建临时
//! 文件、不读一个字节。
//!
//! M15-10：token 再绑定签发时指定的操作 `scope`（write/mkdir/rename/copy/
//! chmod/delete/upload/compress/extract/restore），只能用于同类操作；
//! 跨操作失败同样当场消费掉 token。`POST /files/reauth` 的 `scope` 必填，
//! 缺失或未知一律 400 `reauth_required`，不签发、不审计。
//!
//! 相对路径一律 400：路径参数必须是绝对路径，避免「相对于谁」的歧义。
//! 同步文件函数全部走 `spawn_blocking`——递归删除/复制可能跑很久，不能占住
//! 运行时线程。删除与复制因此放在「长」组（`lib.rs`），30 秒超时不适用。
//!
//! 下载不把文件读进内存：`tokio::fs::File` 按 64 KB 分块产出 `Body` 流。
//! 响应带 `Content-Encoding: identity`，压缩层因此不会改写字节——否则
//! `application/octet-stream` 会被 gzip，`Content-Length` 消失、Range 也对不上。

use axum::Json;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use zaobot_files::policy::FORBIDDEN_MESSAGE;
use zaobot_files::search::{SEARCH_LIMIT_DEFAULT, SEARCH_LIMIT_MAX, SEARCH_QUERY_MAX_BYTES};
use zaobot_files::{FileError, FileSystem, Format, MAX_TEXT_BYTES, UploadSlot};
use zaobot_tools::{CmdOutput, CmdSpec, ToolError};

use crate::auth::{AuthUser, ClientIp};
use crate::error::ApiError;
use crate::state::{AppState, FILE_REAUTH_TTL_SECS};

/// 敏感写入的一次性再认证头（M15-08）。只在目标命中敏感清单时读取；
/// 普通路径完全不看它。token 原文不进日志、审计或 URL。
const REAUTH_HEADER: &str = "x-zaobot-reauth";

/// 再认证 token 可绑定的操作（M15-10）。必须与各写路由传给
/// [`check_reauth`] 的 `op` 完全一致：token 只能用于签发时指定的那一类操作。
const REAUTH_SCOPES: [&str; 10] = [
    "write", "mkdir", "rename", "copy", "chmod", "delete", "upload", "compress", "extract",
    "restore",
];

/// 上传硬上限：512 MB（ADR-016 决策五）。只有上传路由用这个数，
/// 全局 1 MB 不因此放松。
pub(crate) const UPLOAD_MAX_BYTES: u64 = 512 * 1024 * 1024;
/// 上传路由自己的 `DefaultBodyLimit`。流式 `Body` 本来就不吃它，
/// 但显式声明可以让将来换成缓冲提取器时不悄悄退回 1 MB。
pub(crate) const UPLOAD_BODY_LIMIT_BYTES: usize = 512 * 1024 * 1024;
/// `PUT /files/write` 的路由级上限：2 MB 内容经 JSON 转义会变大。
/// 内容本身仍由 handler 校验 ≤ 2 MB，超出给 JSON 413「文件超过 2 MB」。
pub(crate) const WRITE_BODY_LIMIT_BYTES: usize = 4 * 1024 * 1024;

/// 下载流的块大小。64 KB 是磁盘与网络之间不折腾的折中。
const DOWNLOAD_CHUNK: usize = 64 * 1024;

// ---------------- 错误 ----------------

/// 文件接口的错误形状：仍是 `{error, hint?, code?, current?}`，但状态码按
/// `FileError` 的映射表单独定。409 需要带结构化的 `current`（当前 TextFile），
/// 这不该塞进 `ApiError` 污染所有接口。
///
/// `code` 是 M15-08 的再认证错误码（`reauth_required` / `reauth_failed`），
/// 与 `ApiError` 的同名字段一致；其余错误不带 code。
#[derive(Debug)]
pub struct FilesError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
    current: Option<Value>,
    code: Option<&'static str>,
}

impl FilesError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            hint: None,
            current: None,
            code: None,
        }
    }

    fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// 敏感写入缺 `X-ZaoBot-Reauth`。与 C2b 的 `ApiError::ReauthRequired`
    /// 同一状态码与 code；不写审计（没有可归因的失败凭据）。
    fn reauth_required() -> Self {
        Self::bad_request("该操作需要输入当前密码")
            .hint("该路径属于敏感写入，需要重新验证当前密码")
            .with_code("reauth_required")
    }

    /// token 无效、已用过、已过期、跨用户或跨会话。审计由调用方写
    /// `reauth_failed` + scope，不含 token/口令。
    fn reauth_failed() -> Self {
        Self::bad_request("再认证凭据无效或已过期")
            .hint("请重新输入当前密码")
            .with_code("reauth_failed")
    }

    fn internal() -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误").hint("详情已记入面板日志")
    }

    /// 编辑期间的并发冲突：`current` 是重新读出来的当前 TextFile。
    fn conflict(path: &str, current: Option<Value>) -> Self {
        let mut err = Self::new(StatusCode::CONFLICT, format!("文件已被改过：{path}"))
            .hint("重新打开文件后再保存");
        err.current = current;
        err
    }
}

impl From<FileError> for FilesError {
    fn from(err: FileError) -> Self {
        match err {
            FileError::Forbidden(msg) => Self::new(StatusCode::FORBIDDEN, msg),
            FileError::NotFound(what) => {
                Self::new(StatusCode::NOT_FOUND, format!("路径不存在：{what}"))
            }
            FileError::Conflict { path, current } => {
                let mut out = Self::new(
                    StatusCode::CONFLICT,
                    format!("目标已存在或已被改过：{path}"),
                )
                .hint("已有文件必须带 expect；复制/上传需要显式覆盖");
                out.current = current.map(|raw| json!(raw));
                out
            }
            FileError::TooLarge { size, max } => Self::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("内容过大（{size} 字节，上限 {max} 字节）"),
            )
            .hint("大文件请走上传/下载，不要用文本编辑接口"),
            FileError::Binary(msg) | FileError::BadEncoding(msg) => {
                Self::new(StatusCode::BAD_REQUEST, msg)
            }
            FileError::Io(msg) => {
                tracing::error!(error = %msg, "文件操作失败");
                Self::internal().hint(msg)
            }
            FileError::Command { code, stderr } => {
                tracing::error!(code, stderr = %stderr, "压缩/解压命令失败");
                let first = stderr.lines().next().unwrap_or("").trim();
                let out = Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("压缩/解压命令失败（退出码 {code}）"),
                );
                if first.is_empty() {
                    out
                } else {
                    out.hint(first)
                }
            }
            FileError::Unavailable(msg) => Self::new(StatusCode::SERVICE_UNAVAILABLE, msg)
                .hint("请在服务器安装该工具后重试；面板不会自动安装"),
            FileError::Secret(msg) => Self::new(StatusCode::FORBIDDEN, msg),
        }
    }
}

impl From<zaobot_core::CoreError> for FilesError {
    fn from(err: zaobot_core::CoreError) -> Self {
        tracing::error!(error = %err, "文件接口的数据库调用失败");
        Self::internal()
    }
}

impl IntoResponse for FilesError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        if let Some(current) = self.current {
            body["current"] = current;
        }
        if let Some(code) = self.code {
            body["code"] = json!(code);
        }
        (self.status, Json(body)).into_response()
    }
}

fn internal_json(err: serde_json::Error) -> FilesError {
    tracing::error!(error = %err, "序列化文件接口响应失败");
    FilesError::internal()
}

// ---------------- 参数 ----------------

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    pub path: String,
}

/// `GET /files/download` 的参数：`inline=1` 只对 PDF 生效，其他扩展名仍强制
/// attachment。单独成结构，避免给所有只读路径接口增加无意义字段。
#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    pub path: String,
    #[serde(default)]
    pub inline: Option<String>,
}

/// `GET /files/search` 的参数。`q` 缺失、空白或超过 200 字节 → 400；
/// `limit` 空白/缺省 = 100，其余必须是 1~500 的整数。
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub path: String,
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub limit: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UploadQuery {
    pub path: String,
    #[serde(default)]
    pub overwrite: Option<String>,
}

/// 历史版本预览：`name` 必须是 `GET /files/backups` 返回的名字。
#[derive(Debug, Deserialize)]
pub struct BackupQuery {
    pub path: String,
    pub name: String,
}

/// 历史版本恢复：与预览同一对参数。
#[derive(Debug, Deserialize)]
pub struct RestoreRequest {
    pub path: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct WriteRequest {
    pub path: String,
    pub content: String,
    #[serde(default)]
    pub expect: Option<ExpectInput>,
}

#[derive(Debug, Deserialize)]
pub struct ExpectInput {
    pub rev: String,
    pub mtime: i64,
    pub size: u64,
}

#[derive(Debug, Deserialize)]
pub struct MkdirRequest {
    pub path: String,
}

#[derive(Debug, Deserialize)]
pub struct RenameRequest {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct CopyRequest {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Deserialize)]
pub struct ChmodRequest {
    pub path: String,
    pub mode: String,
}

#[derive(Debug, Deserialize)]
pub struct DeleteRequest {
    pub path: String,
    pub confirm: String,
}

#[derive(Debug, Deserialize)]
pub struct CompressRequest {
    pub sources: Vec<String>,
    pub dest: String,
    pub format: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct ExtractRequest {
    pub archive: String,
    pub dest: String,
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Default, Deserialize)]
pub struct ReauthRequest {
    /// 缺失或空白 → 400 `reauth_required`（与 C2b 的语义一致）。
    #[serde(default)]
    pub password: Option<String>,
    /// 签发时绑定的操作（M15-10）。缺失/未知 → 400 `reauth_required`，
    /// 不签发 token、不写审计。
    #[serde(default)]
    pub scope: Option<String>,
}

/// 校验 `POST /files/reauth` 的 scope：缺失、空白或不在白名单都当作无效，
/// 调用方回 400 `reauth_required`。只接受精确匹配的十个操作名。
fn reauth_scope(raw: Option<&str>) -> Option<&'static str> {
    let scope = raw?.trim();
    REAUTH_SCOPES
        .iter()
        .copied()
        .find(|allowed| *allowed == scope)
}

/// 路径参数必须绝对。空串、NUL、相对路径都是 400，一个字节都不碰磁盘。
fn absolute_path(raw: &str) -> Result<PathBuf, FilesError> {
    if raw.is_empty() {
        return Err(FilesError::bad_request("path 不能为空"));
    }
    if raw.contains('\0') {
        return Err(FilesError::bad_request("path 不能包含 NUL 字节"));
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(FilesError::bad_request(format!(
            "路径必须是绝对路径：{raw}"
        )));
    }
    Ok(path)
}

/// 备份名形态检查（M15-09）：空串/NUL 是 400。是否属于该路径的备份前缀、
/// 是否穿越，由 `zaobot_files` 的 `read_backup`/`restore_backup` 统一判定——
/// HTTP 层不重写这份校验。
fn backup_name(raw: &str) -> Result<String, FilesError> {
    if raw.is_empty() {
        return Err(FilesError::bad_request("name 不能为空"));
    }
    if raw.contains('\0') {
        return Err(FilesError::bad_request("name 不能包含 NUL 字节"));
    }
    Ok(raw.to_string())
}

fn parse_overwrite(raw: Option<&str>) -> Result<bool, FilesError> {
    match raw.map(str::trim) {
        None | Some("") | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(other) => Err(FilesError::bad_request(format!(
            "overwrite 只接受 0 或 1（收到 {other}）"
        ))),
    }
}

fn parse_mode(raw: &str) -> Result<u32, FilesError> {
    let text = raw.trim();
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(FilesError::bad_request(format!(
            "mode 必须是 0~7777 的八进制字符串（收到 {raw}）"
        )));
    }
    u32::from_str_radix(text, 8)
        .ok()
        .filter(|mode| *mode <= 0o7777)
        .ok_or_else(|| FilesError::bad_request(format!("mode 超出 0~7777：{raw}")))
}

/// 名称搜索的 `q`：缺失、空白、超过 200 字节都是 400。按 trim 后的文本
/// 匹配与计长，前后空白不算内容。
fn search_query_text(raw: Option<&str>) -> Result<String, FilesError> {
    let text = raw.unwrap_or("").trim();
    if text.is_empty() {
        return Err(FilesError::bad_request("q 不能为空"));
    }
    if text.len() > SEARCH_QUERY_MAX_BYTES {
        return Err(FilesError::bad_request(format!(
            "q 不能超过 {SEARCH_QUERY_MAX_BYTES} 字节（收到 {} 字节）",
            text.len()
        )));
    }
    Ok(text.to_string())
}

/// 名称搜索的 `limit`：缺省或空白 = 100；其余必须是 1~500 的整数。
fn search_limit(raw: Option<&str>) -> Result<usize, FilesError> {
    let Some(text) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(SEARCH_LIMIT_DEFAULT);
    };
    text.parse::<usize>()
        .ok()
        .filter(|limit| (1..=SEARCH_LIMIT_MAX).contains(limit))
        .ok_or_else(|| {
            FilesError::bad_request(format!(
                "limit 必须是 1~{SEARCH_LIMIT_MAX} 的整数（收到 {text}）"
            ))
        })
}

/// 压缩格式参数：大小写不敏感，接受常见别名与前置点（`.tar.gz`）。
/// 不认识的格式 400，文案列出全部支持格式与缺工具时的依赖。
fn parse_format(raw: &str) -> Result<Format, FilesError> {
    let normalized = raw.trim().to_ascii_lowercase();
    let normalized = normalized.trim_start_matches('.');
    let format = match normalized {
        "tar" => Format::Tar,
        "tar.gz" | "tgz" | "targz" | "tar-gz" => Format::TarGz,
        "tar.bz2" | "tbz2" | "tbz" | "tarbz2" | "tar-bz2" => Format::TarBz2,
        "tar.xz" | "txz" | "tarxz" | "tar-xz" => Format::TarXz,
        "tar.zst" | "tzst" | "tarzst" | "tar-zst" => Format::TarZst,
        "gz" | "gzip" => Format::Gz,
        "zip" => Format::Zip,
        "7z" | "7zip" | "sevenz" => Format::SevenZ,
        other => {
            return Err(FilesError::bad_request(format!(
                "不支持的压缩格式 {other}（支持 {}；{}）",
                zaobot_files::SUPPORTED_FORMATS,
                zaobot_files::FORMAT_TOOL_HINT
            )));
        }
    };
    Ok(format)
}

/// 同步文件操作统一进阻塞池。JoinError（任务 panic）按 500 处理。
async fn blocking<T, F>(f: F) -> Result<T, FilesError>
where
    F: FnOnce() -> Result<T, FilesError> + Send + 'static,
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(result) => result,
        Err(err) => {
            tracing::error!(error = %err, "文件操作的后台任务失败");
            Err(FilesError::internal())
        }
    }
}

fn record_audit(
    state: &AppState,
    who: &zaobot_core::model::Identity,
    ip: &str,
    action: &str,
    detail: &str,
) -> Result<(), FilesError> {
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        action,
        Some(detail),
    )?;
    Ok(())
}

/// 写类路由的再认证闸（M15-08 / M15-10）。
///
/// 在**任何写动作或读 body 之前**调用。目标全部非敏感 → 忽略头直接放行
/// （普通路径行为完全不变）；任一目标敏感 → 要求 `X-ZaoBot-Reauth` 一次性
/// token，且 token 必须绑定当前 user_id、当前登录会话与本次操作 `op`。
///
/// - 缺头：400 `reauth_required`，不审计、不写。
/// - 无效/过期/已用/跨用户/跨会话/跨操作：400 `reauth_failed`，审计只写
///   `files.<op>` scope，不含 token/口令。
/// - 成功：token 当场消费，同一 token 不能用于第二次操作。
///
/// `needs_reauth` 走 `canonicalize`（解析软链），是几次文件系统调用；
/// 与后面的同步文件操作相比可以忽略，因此不额外包 `spawn_blocking`。
pub(crate) fn check_reauth(
    state: &AppState,
    who: &zaobot_core::model::Identity,
    ip: &str,
    headers: &HeaderMap,
    targets: &[&Path],
    op: &str,
) -> Result<(), FilesError> {
    let mut sensitive = false;
    for target in targets {
        if state.files.needs_reauth(target)? {
            sensitive = true;
            break;
        }
    }
    if !sensitive {
        return Ok(());
    }

    let Some(token) = headers
        .get(REAUTH_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|token| !token.is_empty())
    else {
        return Err(FilesError::reauth_required());
    };

    // 会话绑定：与 `AuthUser` 校验过的是同一个 cookie token 哈希。
    let session_hash = crate::auth::read_cookie(headers, crate::auth::COOKIE_NAME)
        .map(|cookie| zaobot_core::auth::hash_token(&cookie));
    let ok = session_hash
        .is_some_and(|session| state.file_reauth.consume(token, who.user_id, &session, op));
    if ok {
        return Ok(());
    }

    record_audit(state, who, ip, "reauth_failed", &format!("files.{op}"))?;
    Err(FilesError::reauth_failed())
}

/// 人话尺寸：`5 B`、`1.2 GB`。审计 detail 用。
fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

// ---------------- 再认证 ----------------

/// `POST /api/files/reauth`：当前密码 + 操作 scope 换一次性 token
/// （M15-08 / M15-10）。
///
/// 「密码 → token → `X-ZaoBot-Reauth`」而不是每次写都带密码：密码固定只能
/// 出现在这一个请求体里，写操作的请求体/URL/日志都不再出现它。成功响应
/// 只回显 token 一次与有效期；服务端只存 SHA-256，且绑定 user_id、当前
/// 登录会话与 `scope`（只能用于签发时指定的那类操作）。
///
/// 失败语义：
/// - `scope` 缺失/空白/未知 → 400 `reauth_required`，**在密码校验之前**
///   拒绝：不签发、不审计（与「缺密码」同一语义，不制造失败噪音）。
/// - 密码缺失/错误 → 沿用 C2b 的 400 `reauth_required` / `reauth_failed`。
pub async fn reauth(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    body: Option<Json<ReauthRequest>>,
) -> Result<Json<Value>, ApiError> {
    // 空体 / 老脚本没有 JSON 体：都落到 400 reauth_required，而不是 415。
    // 与 C2b 证书续期的空体处理保持一致。
    let req = body.map(|Json(req)| req).unwrap_or_default();
    // scope 必须先校验：缺失/未知时不进入密码校验，因此既不签发也不审计。
    let Some(scope) = reauth_scope(req.scope.as_deref()) else {
        return Err(ApiError::ReauthRequired);
    };
    crate::auth::require_reauth(&state, &who, &ip, req.password.as_deref(), "files.reauth").await?;
    // AuthUser 已经证明 cookie 存在且有效；这里再读一次是为了拿会话绑定。
    // 理论上不会缺，缺了按未登录处理，不签发不绑定会话的凭据。
    let session = crate::auth::read_cookie(&headers, crate::auth::COOKIE_NAME)
        .ok_or(ApiError::Unauthorized)?;
    let token =
        state
            .file_reauth
            .issue(who.user_id, &zaobot_core::auth::hash_token(&session), scope);
    Ok(Json(json!({
        "token": token,
        "expires_in": FILE_REAUTH_TTL_SECS,
    })))
}

// ---------------- 读 ----------------

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&q.path)?;
    let fs = state.files.clone();
    let (real, listing) = blocking(move || -> Result<_, FilesError> {
        let resolved = fs.policy().classify(&path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()).into());
        }
        /* 不存在/不可达的目录先落成结构化 404：list_dir 的 metadata 失败是
         * FileError::Io，直接映射会变成 500 + hint（M15-02 的收尾）。 */
        let meta =
            std::fs::metadata(&resolved.real).map_err(|err| io_error(&resolved.real, err))?;
        if !meta.is_dir() {
            return Err(
                FileError::NotFound(format!("{}（不是目录）", resolved.real.display())).into(),
            );
        }
        let listing = fs.list_dir(&resolved.real, zaobot_files::DEFAULT_LIST_LIMIT)?;
        Ok((resolved.real, listing))
    })
    .await?;
    let mut body = serde_json::to_value(&listing).map_err(internal_json)?;
    body["path"] = json!(real.to_string_lossy());
    Ok(Json(body))
}

pub async fn read(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&q.path)?;
    let fs = state.files.clone();
    let file = blocking(move || -> Result<_, FilesError> {
        let resolved = fs.policy().classify(&path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()).into());
        }
        // `classify` 对不存在的目标会按父目录 + 末段拼出路径；读之前要落成 404，
        // 不然 crate 的 metadata 失败会被映射成 500。
        let meta = std::fs::symlink_metadata(&resolved.real).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                FilesError::from(FileError::NotFound(resolved.real.display().to_string()))
            } else {
                FilesError::from(FileError::Io(format!(
                    "{} 操作失败：{err}",
                    resolved.real.display()
                )))
            }
        })?;
        if meta.is_dir() {
            return Err(FilesError::bad_request(
                "目录不能当文件读取，请用列表或压缩下载",
            ));
        }
        Ok(fs.read_text(&resolved.real, MAX_TEXT_BYTES)?)
    })
    .await?;
    Ok(Json(serde_json::to_value(&file).map_err(internal_json)?))
}

// ---------------- 用量与名称搜索 ----------------

/// `GET /api/files/usage?path=`：递归统计一个文件或目录的用量。
///
/// 只读：不要求再认证、不写审计。遍历在阻塞池里跑，上限 200,000 条目 /
/// 30 秒；截断时仍返回已统计值（`truncated: true`）。禁区 403、不存在 404、
/// 相对路径 400，错误形状沿用 [`FilesError`]。
pub async fn usage(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&q.path)?;
    let fs = state.files.clone();
    let report = blocking(move || Ok(fs.usage(&path)?)).await?;
    Ok(Json(serde_json::to_value(&report).map_err(internal_json)?))
}

/// `GET /api/files/search?path=&q=&limit=`：按文件名递归搜索（大小写不敏感
/// 子串）。不读内容、不跟随软链；上限 100,000 条目 / 20 秒。
///
/// 只读：不要求再认证、不写审计。`q` 空白/超过 200 字节、`limit` 非法 → 400；
/// 根不是真实目录 → 404；禁区 403。
pub async fn search(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<SearchQuery>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&q.path)?;
    let text = search_query_text(q.q.as_deref())?;
    let limit = search_limit(q.limit.as_deref())?;
    let fs = state.files.clone();
    let report = blocking(move || Ok(fs.search(&path, &text, limit)?)).await?;
    Ok(Json(serde_json::to_value(&report).map_err(internal_json)?))
}

// ---------------- 历史版本（M15-09） ----------------

/// `GET /api/files/backups?path=`：目标路径的历史备份，新→旧，最多 10 条。
///
/// 纯读：不要求再认证、不写审计。目标禁区 403、父目录不存在 404 都来自
/// `FileSystem::list_backups` 的 `classify`；备份目录不存在是空列表。
pub async fn backups(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&q.path)?;
    let fs = state.files.clone();
    let (real, items) = blocking(move || -> Result<_, FilesError> {
        let resolved = fs.policy().classify(&path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()).into());
        }
        let items = fs.list_backups(&resolved.real)?;
        Ok((resolved.real, items))
    })
    .await?;
    Ok(Json(json!({
        "path": json!(real.to_string_lossy()),
        "items": items,
    })))
}

/// `GET /api/files/backups/read?path=&name=`：预览历史版本（≤ 2 MB、UTF-8）。
/// 与打开文件同样是纯读，不要求再认证。
pub async fn read_backup(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<BackupQuery>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&q.path)?;
    let name = backup_name(&q.name)?;
    let fs = state.files.clone();
    let file =
        blocking(move || -> Result<_, FilesError> { Ok(fs.read_backup(&path, &name)?) }).await?;
    Ok(Json(serde_json::to_value(&file).map_err(internal_json)?))
}

/// `POST /api/files/restore`：把一份历史版本写回目标。
///
/// 恢复是写类操作：目标 `needs_reauth` 时必须带一次性 `X-ZaoBot-Reauth`
/// token（M15-08 的同一道闸），免费路径不要求。恢复前会先把当前宿主配置
/// 备份一份（响应里的 `backup`）。审计只记路径 + 备份名，不记内容。
pub async fn restore(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<RestoreRequest>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&req.path)?;
    // 与其它写类路由一致：闸门在任何磁盘动作之前。
    check_reauth(&state, &who, &ip, &headers, &[&path], "restore")?;
    let name = backup_name(&req.name)?;
    let display = path.display().to_string();
    let detail = format!("{display}（备份 {name}）");
    let fs = state.files.clone();
    let backup_dir = fs.backup_dir();
    let outcome = blocking(move || -> Result<_, FilesError> {
        Ok(fs.restore_backup(&path, &name, &backup_dir)?)
    })
    .await?;
    record_audit(&state, &who, &ip, "file_restore", &detail)?;
    Ok(Json(serde_json::to_value(outcome).map_err(internal_json)?))
}

// ---------------- 写 ----------------

pub async fn write(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<WriteRequest>,
) -> Result<Json<Value>, FilesError> {
    let WriteRequest {
        path,
        content,
        expect,
    } = req;
    let path = absolute_path(&path)?;
    // 敏感路径在任何写之前要求一次性 token；普通路径不看这个头。
    check_reauth(&state, &who, &ip, &headers, &[&path], "write")?;
    // 路由级 4 MB 只是给 JSON 转义留余量；内容本身与编辑器打开的上限一致。
    if content.len() as u64 > MAX_TEXT_BYTES {
        return Err(
            FilesError::new(StatusCode::PAYLOAD_TOO_LARGE, "文件超过 2 MB，请用上传")
                .hint("PUT /api/files/upload 传原始字节；编辑器只处理 ≤ 2 MB 的文本"),
        );
    }
    let expect = expect.map(|e| zaobot_files::Expect {
        rev: e.rev,
        mtime: e.mtime,
        size: e.size,
    });
    let display = path.display().to_string();
    let fs = state.files.clone();
    let backup_dir = fs.backup_dir();
    let outcome = blocking(move || -> Result<_, FilesError> {
        if expect.is_none() {
            let resolved = fs.policy().classify(&path)?;
            if resolved.access.is_forbidden() {
                return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()).into());
            }
            // `expect: null` 只用于新建。已有文件必须先读一次拿 expect。
            if std::fs::symlink_metadata(&resolved.real).is_ok() {
                return Err(
                    FilesError::new(StatusCode::CONFLICT, "已有文件，保存必须带 expect")
                        .hint("重新打开文件后再保存；覆盖由你决定"),
                );
            }
        }
        match fs.write_text(&path, &content, expect.as_ref(), &backup_dir) {
            Ok(out) => Ok(out),
            Err(FileError::Conflict {
                path: conflict_path,
                current: Some(_),
            }) => {
                // 把「当前内容」按 TextFile 的形状带回去，前端可以直接展示差异。
                let current = fs
                    .read_text(Path::new(&conflict_path), MAX_TEXT_BYTES)
                    .ok()
                    .and_then(|file| serde_json::to_value(file).ok());
                Err(FilesError::conflict(&conflict_path, current))
            }
            Err(err) => Err(err.into()),
        }
    })
    .await?;

    let detail = if outcome.backup.is_some() {
        format!("{display}（备份 1 份）")
    } else {
        display
    };
    record_audit(&state, &who, &ip, "file_write", &detail)?;
    Ok(Json(serde_json::to_value(outcome).map_err(internal_json)?))
}

pub async fn mkdir(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<MkdirRequest>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&req.path)?;
    check_reauth(&state, &who, &ip, &headers, &[&path], "mkdir")?;
    let display = path.display().to_string();
    let fs = state.files.clone();
    blocking(move || -> Result<(), FilesError> {
        fs.create_dir(&path)?;
        Ok(())
    })
    .await?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_mkdir",
        &format!("新建目录 {display}"),
    )?;
    Ok(Json(json!({ "ok": true, "path": display })))
}

pub async fn rename(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<RenameRequest>,
) -> Result<Json<Value>, FilesError> {
    let from = absolute_path(&req.from)?;
    let to = absolute_path(&req.to)?;
    // from 或 to 敏感都要再认证：把 cron.d 里的文件挪走同样危险。
    check_reauth(&state, &who, &ip, &headers, &[&from, &to], "rename")?;
    let from_display = from.display().to_string();
    let to_display = to.display().to_string();
    let fs = state.files.clone();
    blocking(move || -> Result<(), FilesError> {
        fs.rename(&from, &to)?;
        Ok(())
    })
    .await?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_move",
        &format!("{from_display} → {to_display}"),
    )?;
    Ok(Json(json!({ "from": from_display, "to": to_display })))
}

/// 复制前先扫一遍源，算「递归 N 个」。复制中计数需要改 `crates/files`，
/// 本任务不碰它；预扫的竞态窗口与「复制过程中文件被改」是同一种风险，
/// 审计里的数字允许与最终落盘差一两条。
fn count_entries(root: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return 0;
    };
    if !meta.is_dir() {
        return 1;
    }
    let mut total = 1;
    if let Ok(iter) = std::fs::read_dir(root) {
        for entry in iter.flatten() {
            total += count_entries(&entry.path());
        }
    }
    total
}

pub async fn copy(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CopyRequest>,
) -> Result<Json<Value>, FilesError> {
    let from = absolute_path(&req.from)?;
    let to = absolute_path(&req.to)?;
    // 只看落点：从敏感路径**复制出去**不改动敏感目标，不要求再认证。
    check_reauth(&state, &who, &ip, &headers, &[&to], "copy")?;
    let from_display = from.display().to_string();
    let to_display = to.display().to_string();
    let overwrite = req.overwrite;
    let fs = state.files.clone();
    let (bytes, entries) = blocking(move || -> Result<(u64, u64), FilesError> {
        let entries = count_entries(&from);
        let bytes = fs.copy(&from, &to, overwrite)?;
        Ok((bytes, entries))
    })
    .await?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_copy",
        &format!("{from_display} → {to_display}（递归 {entries} 个）"),
    )?;
    Ok(Json(json!({ "bytes": bytes, "entries": entries })))
}

pub async fn chmod(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<ChmodRequest>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&req.path)?;
    check_reauth(&state, &who, &ip, &headers, &[&path], "chmod")?;
    let mode = parse_mode(&req.mode)?;
    let display = path.display().to_string();
    let fs = state.files.clone();
    let old = blocking(move || -> Result<u32, FilesError> {
        let resolved = fs.policy().classify(&path)?;
        let meta = std::fs::metadata(&resolved.real).map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                FilesError::from(FileError::NotFound(resolved.real.display().to_string()))
            } else {
                FilesError::from(FileError::Io(format!(
                    "{} 操作失败：{err}",
                    resolved.real.display()
                )))
            }
        })?;
        let old = meta.mode() & 0o7777;
        fs.chmod(&path, mode)?;
        Ok(old)
    })
    .await?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_chmod",
        &format!("{display} {old:04o} → {mode:04o}"),
    )?;
    Ok(Json(json!({ "mode": format!("{mode:04o}") })))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<DeleteRequest>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&req.path)?;
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return Err(FilesError::bad_request("不能删除根目录"));
    };
    check_reauth(&state, &who, &ip, &headers, &[&path], "delete")?;
    // 防手滑的 API 级护栏：必须原样输入 basename（不是完整路径）。
    if req.confirm != name {
        return Err(FilesError::bad_request(format!("请确认要删除的是 {name}")));
    }
    let display = path.display().to_string();
    let fs = state.files.clone();
    let stats = blocking(move || -> Result<zaobot_files::DeleteStats, FilesError> {
        Ok(fs.delete(&path)?)
    })
    .await?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_delete",
        &format!(
            "{display}：{} 个文件 {}",
            stats.files,
            human_size(stats.bytes)
        ),
    )?;
    Ok(Json(
        json!({ "files": stats.files, "dirs": stats.dirs, "bytes": stats.bytes }),
    ))
}

// ---------------- 上传 ----------------

/// RAII 上传守卫：任何提前返回（超限、客户端断开、commit 失败）都删临时文件。
///
/// `commit_upload` 拿走槽位后，早退路径由 `commit` 里的 `abort_upload(克隆)`
/// 兜底——M15-01 的 commit 在冲突/备份失败时不会自己删临时文件。
struct UploadGuard {
    fs: Arc<FileSystem>,
    slot: Option<UploadSlot>,
}

impl UploadGuard {
    fn new(fs: Arc<FileSystem>, slot: UploadSlot) -> Self {
        Self {
            fs,
            slot: Some(slot),
        }
    }

    async fn fill(&mut self, body: Body, max: u64) -> Result<u64, FilesError> {
        let temp = self
            .slot
            .as_ref()
            .expect("守卫在 fill 之前一定持有槽位")
            .temp
            .clone();
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&temp)
            .await
            .map_err(|err| {
                FilesError::from(FileError::Io(format!("{} 打开失败：{err}", temp.display())))
            })?;
        let mut written = 0u64;
        // 客户端断开时 `Body` 的流会给出 Err；计数循环在这里感知中断，
        // 守卫在栈展开/提前 return 时删除已经写了一半的临时文件。
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|err| {
                FilesError::bad_request(format!("上传中断（请求体读取失败：{err}）"))
            })?;
            written = written.saturating_add(chunk.len() as u64);
            if written > max {
                return Err(FileError::TooLarge { size: written, max }.into());
            }
            file.write_all(&chunk).await.map_err(|err| {
                FilesError::from(FileError::Io(format!("{} 写入失败：{err}", temp.display())))
            })?;
        }
        file.flush().await.map_err(|err| {
            FilesError::from(FileError::Io(format!("{} 写入失败：{err}", temp.display())))
        })?;
        file.sync_all().await.map_err(|err| {
            FilesError::from(FileError::Io(format!("{} 落盘失败：{err}", temp.display())))
        })?;
        Ok(written)
    }

    fn commit(mut self, backup_dir: &Path) -> Result<zaobot_files::UploadOutcome, FileError> {
        let slot = self.slot.take().expect("守卫只 commit 一次");
        let abort_copy = slot.clone();
        match self.fs.commit_upload(slot, backup_dir) {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                self.fs.abort_upload(abort_copy);
                Err(err)
            }
        }
    }
}

impl Drop for UploadGuard {
    fn drop(&mut self) {
        if let Some(slot) = self.slot.take() {
            self.fs.abort_upload(slot);
        }
    }
}

pub async fn upload(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Query(q): Query<UploadQuery>,
    body: Body,
) -> Result<Json<Value>, FilesError> {
    upload_with_limit(state, who, ip, headers, q, body, UPLOAD_MAX_BYTES).await
}

/// 上限作为参数是为了测试能注入一个很小的值；生产入口固定 512 MB。
async fn upload_with_limit(
    state: AppState,
    who: zaobot_core::model::Identity,
    ip: String,
    headers: HeaderMap,
    q: UploadQuery,
    body: Body,
    limit: u64,
) -> Result<Json<Value>, FilesError> {
    let overwrite = parse_overwrite(q.overwrite.as_deref())?;
    let path = absolute_path(&q.path)?;
    // 必须在 `begin_upload`（建临时文件）与读 body 之前：400 时磁盘与网络
    // 都不动一下。上传是流式 Body，没有 multipart 预解析，不会先落明文。
    check_reauth(&state, &who, &ip, &headers, &[&path], "upload")?;
    let display = path.display().to_string();
    let fs = state.files.clone();
    let open = fs.clone();
    let open_path = path.clone();
    let slot = blocking(move || -> Result<UploadSlot, FilesError> {
        Ok(open.begin_upload(&open_path, overwrite)?)
    })
    .await?;

    let mut guard = UploadGuard::new(fs.clone(), slot);
    guard.fill(body, limit).await?;
    let backup_dir = fs.backup_dir();
    let outcome = match tokio::task::spawn_blocking(move || guard.commit(&backup_dir)).await {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(err)) => return Err(err.into()),
        Err(err) => {
            tracing::error!(error = %err, "上传落盘任务失败");
            return Err(FilesError::internal());
        }
    };
    record_audit(
        &state,
        &who,
        &ip,
        "file_upload",
        &format!("{display} {}", human_size(outcome.bytes)),
    )?;
    Ok(Json(serde_json::to_value(outcome).map_err(internal_json)?))
}

// ---------------- 下载 ----------------

enum ByteRange {
    Full,
    Partial { start: u64, end: u64 },
    Unsatisfiable,
}

/// 单区间 `bytes=start-end` / `bytes=start-`。多区间、后缀区间、语法不认识
/// 一律当成「没有 Range」返回完整文件（RFC 9110 允许服务器忽略 Range）。
fn parse_range(raw: Option<&str>, size: u64) -> ByteRange {
    let Some(raw) = raw else {
        return ByteRange::Full;
    };
    let Some(spec) = raw.trim().strip_prefix("bytes=") else {
        return ByteRange::Full;
    };
    if spec.contains(',') {
        return ByteRange::Full;
    }
    let Some((start_raw, end_raw)) = spec.split_once('-') else {
        return ByteRange::Full;
    };
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if start_raw.is_empty() {
        return ByteRange::Full;
    }
    let Ok(start) = start_raw.parse::<u64>() else {
        return ByteRange::Full;
    };
    if size == 0 {
        return ByteRange::Unsatisfiable;
    }
    if start >= size {
        return ByteRange::Unsatisfiable;
    }
    let end = if end_raw.is_empty() {
        size - 1
    } else {
        let Ok(end) = end_raw.parse::<u64>() else {
            return ByteRange::Full;
        };
        if end < start {
            return ByteRange::Full;
        }
        end.min(size - 1)
    };
    ByteRange::Partial { start, end }
}

/// RFC 5987 的 attr-char 百分比编码（UTF-8 逐字节）。中文文件名不能直接进头。
fn rfc5987(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'!'
            | b'#'
            | b'$'
            | b'&'
            | b'+'
            | b'-'
            | b'.'
            | b'^'
            | b'_'
            | b'`'
            | b'|'
            | b'~' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// `filename` 的 ASCII 兜底：只留安全字符，其余按 `_`。不允许引号/反斜杠/
/// 分号混进头值。
fn ascii_filename(raw: &str) -> String {
    let fallback: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if fallback.trim().is_empty() {
        "download".to_string()
    } else {
        fallback
    }
}

fn content_disposition(name: &str) -> String {
    format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_filename(name),
        rfc5987(name)
    )
}

fn inline_content_disposition(name: &str) -> String {
    format!(
        "inline; filename=\"{}\"; filename*=UTF-8''{}",
        ascii_filename(name),
        rfc5987(name)
    )
}

/// 从 `tokio::fs::File` 产出分块：不把整个文件读进内存。
/// 用 `ReaderStream` 而不是手写 `unfold`：压缩层等中间件可能在流结束后
/// 再 poll 一次，`futures-util` 的 `Unfold` 会因此 panic。
fn file_stream(
    file: tokio::fs::File,
    length: u64,
) -> impl futures_util::Stream<Item = Result<axum::body::Bytes, std::io::Error>> + Send {
    tokio_util::io::ReaderStream::with_capacity(file.take(length), DOWNLOAD_CHUNK)
}

fn io_error(path: &Path, err: std::io::Error) -> FilesError {
    if err.kind() == ErrorKind::NotFound {
        FilesError::from(FileError::NotFound(path.display().to_string()))
    } else {
        FilesError::from(FileError::Io(format!("{} 操作失败：{err}", path.display())))
    }
}

pub async fn download(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    headers: HeaderMap,
    Query(q): Query<DownloadQuery>,
) -> Result<Response, FilesError> {
    let path = absolute_path(&q.path)?;
    let fs = state.files.clone();
    let real = blocking(move || -> Result<PathBuf, FilesError> {
        let resolved = fs.policy().classify(&path)?;
        if resolved.access.is_forbidden() {
            return Err(FileError::Forbidden(FORBIDDEN_MESSAGE.into()).into());
        }
        Ok(resolved.real)
    })
    .await?;

    let meta = tokio::fs::metadata(&real)
        .await
        .map_err(|err| io_error(&real, err))?;
    if meta.is_dir() {
        return Err(FilesError::bad_request("目录不能直接下载，先压缩"));
    }
    if !meta.is_file() {
        return Err(FilesError::bad_request("只能下载普通文件"));
    }
    let size = meta.len();

    let range = parse_range(
        headers.get(header::RANGE).and_then(|v| v.to_str().ok()),
        size,
    );
    let (status, start, end) = match range {
        ByteRange::Full => (StatusCode::OK, 0, size.saturating_sub(1)),
        ByteRange::Partial { start, end } => (StatusCode::PARTIAL_CONTENT, start, end),
        ByteRange::Unsatisfiable => {
            let mut resp = Response::new(Body::empty());
            *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            resp.headers_mut().insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes */{size}"))
                    .expect("Content-Range 只含数字与 ASCII"),
            );
            return Ok(resp);
        }
    };
    let length = if size == 0 { 0 } else { end - start + 1 };

    let mut file = tokio::fs::File::open(&real)
        .await
        .map_err(|err| io_error(&real, err))?;
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .await
            .map_err(|err| io_error(&real, err))?;
    }

    let name = real
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    let inline = matches!(q.inline.as_deref(), Some("1" | "true"))
        && name.to_ascii_lowercase().ends_with(".pdf");
    let disposition_text = if inline {
        inline_content_disposition(&name)
    } else {
        content_disposition(&name)
    };
    let disposition =
        HeaderValue::from_str(&disposition_text).expect("Content-Disposition 已转成 ASCII");
    let mut builder = Response::builder()
        .status(status)
        .header(
            header::CONTENT_TYPE,
            if inline {
                "application/pdf"
            } else {
                "application/octet-stream"
            },
        )
        .header(header::CONTENT_DISPOSITION, disposition)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length.to_string())
        // 压缩层看到任何 Content-Encoding 都会跳过；identity 同时告诉客户端
        // 「字节就是文件本身」。没有这一行，octet-stream 的完整下载会被 gzip，
        // Content-Length 消失、Range 对不上字节（206 另因 Content-Range 被跳过）。
        .header(header::CONTENT_ENCODING, "identity");
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
                .expect("Content-Range 只含数字与 ASCII"),
        );
    }
    builder
        .body(Body::from_stream(file_stream(file, length)))
        .map_err(|err| {
            tracing::error!(error = %err, "构造下载响应失败");
            FilesError::internal()
        })
}

// ---------------- 压缩 / 解压 ----------------

pub async fn compress(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<CompressRequest>,
) -> Result<Json<Value>, FilesError> {
    if req.sources.is_empty() {
        return Err(FilesError::bad_request("sources 不能为空"));
    }
    let sources: Vec<PathBuf> = req
        .sources
        .iter()
        .map(|source| absolute_path(source))
        .collect::<Result<_, _>>()?;
    let dest = absolute_path(&req.dest)?;
    // 只看落点：压缩产物写到哪里才是敏感目标。
    check_reauth(&state, &who, &ip, &headers, &[&dest], "compress")?;
    let format = parse_format(&req.format)?;
    let joined = sources
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let dest_display = dest.display().to_string();
    state
        .files
        .compress(&sources, &dest, format)
        .await
        .map_err(FilesError::from)?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_compress",
        &format!("{joined} → {dest_display}"),
    )?;
    Ok(Json(json!({ "dest": dest_display })))
}

pub async fn extract(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<ExtractRequest>,
) -> Result<Json<Value>, FilesError> {
    let archive = absolute_path(&req.archive)?;
    let dest = absolute_path(&req.dest)?;
    // 只看落点：解压到哪里才是敏感目标。
    check_reauth(&state, &who, &ip, &headers, &[&dest], "extract")?;
    let archive_display = archive.display().to_string();
    let dest_display = dest.display().to_string();
    let report = state
        .files
        .extract(
            &archive,
            &dest,
            zaobot_files::ExtractOpts {
                overwrite: req.overwrite,
            },
        )
        .await
        .map_err(FilesError::from)?;
    record_audit(
        &state,
        &who,
        &ip,
        "file_extract",
        &format!(
            "{archive_display} → {dest_display}（跳过 {} 个）",
            report.skipped.len()
        ),
    )?;
    Ok(Json(serde_json::to_value(report).map_err(internal_json)?))
}

// ---------------- 格式化（只读） ----------------

/// 格式化请求。`path` 只作为 prettier 的 `--stdin-filepath` 与错误提示，
/// **不读、不写**；`content` 全部走 formatter 的 stdin。
#[derive(Debug, Deserialize)]
pub struct FormatRequest {
    pub path: String,
    pub content: String,
    pub language: String,
}

/// 单次格式化的超时。2 MB 文本通常远低于这个值；卡住时按错误返回，
/// 不让请求无限等待。
const FORMAT_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FormatKind {
    Json,
    Rust,
    Go,
    Prettier,
    Python,
}

/// 语言白名单。大小写不敏感，允许前导点（`.json`）。
fn format_kind(raw: &str) -> Option<FormatKind> {
    let lang = raw.trim().to_ascii_lowercase();
    let lang = lang.strip_prefix('.').unwrap_or(&lang);
    Some(match lang {
        "json" | "jsonc" => FormatKind::Json,
        "rust" | "rs" => FormatKind::Rust,
        "go" | "golang" => FormatKind::Go,
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" | "css" | "scss" | "html"
        | "htm" | "markdown" | "md" | "yaml" | "yml" => FormatKind::Prettier,
        "python" | "py" => FormatKind::Python,
        _ => return None,
    })
}

/// formatter 启动失败 / 超时 / 权限问题：保持错误体可读，不 panic。
fn formatter_error(program: &str, err: ToolError) -> FilesError {
    match err {
        ToolError::Unavailable(detail) => FilesError::new(
            StatusCode::NOT_IMPLEMENTED,
            format!("未安装 {program}，无法格式化"),
        )
        .hint(format!(
            "{detail}；请在服务器安装 {program} 后重试；面板不会自动安装"
        )),
        ToolError::BadArgs(msg) => FilesError::bad_request(msg),
        ToolError::PermissionDenied(msg) => FilesError::new(StatusCode::FORBIDDEN, msg),
        other => FilesError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("{program} 执行失败"),
        )
        .hint(other.to_string()),
    }
}

/// formatter 以非零退出（通常是输入语法错误）：400，并带上 stderr 首行。
fn formatter_stdout(program: &str, out: CmdOutput) -> Result<String, FilesError> {
    if out.code != 0 {
        let first = out.stderr.lines().next().unwrap_or("").trim();
        let message = format!("{program} 格式化失败（退出码 {}）", out.code);
        return Err(if first.is_empty() {
            FilesError::bad_request(message)
        } else {
            let detail: String = first.chars().take(500).collect();
            FilesError::bad_request(message).hint(detail)
        });
    }
    Ok(out.stdout)
}

async fn exec_formatter(state: &AppState, spec: CmdSpec) -> Result<CmdOutput, FilesError> {
    let program = spec.program.clone();
    state
        .runner
        .exec(spec)
        .await
        .map_err(|error| formatter_error(&program, error))
}

/// Python：优先 `black -q -`；只有 black **不存在**时才退到
/// `ruff format -`。black 存在但格式化失败（语法错误）按 black 的错误返回，
/// 不在两个工具之间来回猜。
async fn format_python(
    state: &AppState,
    content: &str,
) -> Result<(String, &'static str), FilesError> {
    let black = CmdSpec::new("black")
        .arg("-q")
        .arg("-")
        .stdin(content.as_bytes().to_vec())
        .timeout(FORMAT_TIMEOUT);
    match state.runner.exec(black).await {
        Ok(out) => Ok((formatter_stdout("black", out)?, "black")),
        Err(ToolError::Unavailable(_)) => {
            let ruff = CmdSpec::new("ruff")
                .arg("format")
                .arg("-")
                .stdin(content.as_bytes().to_vec())
                .timeout(FORMAT_TIMEOUT);
            match state.runner.exec(ruff).await {
                Ok(out) => Ok((formatter_stdout("ruff", out)?, "ruff")),
                Err(ToolError::Unavailable(detail)) => Err(FilesError::new(
                    StatusCode::NOT_IMPLEMENTED,
                    "没有可用的 Python 格式化工具（black / ruff 都不可用）",
                )
                .hint(format!(
                    "{detail}；请在服务器安装 black 或 ruff 后重试；面板不会自动安装"
                ))),
                Err(err) => Err(formatter_error("ruff", err)),
            }
        }
        Err(err) => Err(formatter_error("black", err)),
    }
}

/// `POST /api/files/format`：用固定 formatter 格式化文本，**只读**。
///
/// - 语言必须在白名单内，未知语言 400。
/// - `path` 只参与 prettier 的 `--stdin-filepath` 与提示，不做任何文件访问；
///   仍按文件接口惯例要求绝对路径，避免「相对于谁」的歧义。
/// - 不拼接 shell、不接受用户命令；所有 formatter 都是固定 program + 固定 argv，
///   内容走 stdin。
/// - JSON/JSONC 走 serde_json 内置 pretty（2 空格）；JSONC 目前只接受严格 JSON。
/// - formatter 不存在 → 501；输入语法错误（非零退出）→ 400。
pub async fn format(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Json(req): Json<FormatRequest>,
) -> Result<Json<Value>, FilesError> {
    let path = absolute_path(&req.path)?;
    let kind = format_kind(&req.language).ok_or_else(|| {
        FilesError::bad_request(format!(
            "不支持的格式化语言 {}（支持 json/jsonc、rust、go、javascript/typescript/\
             css/scss/html/markdown/yaml、python）",
            req.language
        ))
    })?;
    if req.content.len() as u64 > MAX_TEXT_BYTES {
        return Err(FilesError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!(
                "内容过大（{} 字节，上限 {MAX_TEXT_BYTES} 字节）",
                req.content.len()
            ),
        )
        .hint("格式化接口只处理 2 MB 以内的文本"));
    }

    let (content, formatter) = match kind {
        FormatKind::Json => {
            // JSONC 不猜注释/尾逗号：能按严格 JSON 解析就格式化，否则明确报错。
            let value: Value = serde_json::from_str(&req.content).map_err(|err| {
                let lang = req.language.trim();
                let lang = lang.strip_prefix('.').unwrap_or(lang);
                if lang.eq_ignore_ascii_case("jsonc") {
                    FilesError::bad_request(format!(
                        "jsonc 仅支持严格 JSON（不支持注释/尾逗号）：{err}"
                    ))
                } else {
                    FilesError::bad_request(format!("JSON 解析失败：{err}"))
                }
            })?;
            let mut text = serde_json::to_string_pretty(&value).map_err(internal_json)?;
            text.push('\n');
            (text, "serde_json")
        }
        FormatKind::Rust => {
            let spec = CmdSpec::new("rustfmt")
                .arg("--edition")
                .arg("2024")
                .arg("--emit")
                .arg("stdout")
                .stdin(req.content.as_bytes().to_vec())
                .timeout(FORMAT_TIMEOUT);
            let out = exec_formatter(&state, spec).await?;
            (formatter_stdout("rustfmt", out)?, "rustfmt")
        }
        FormatKind::Go => {
            let spec = CmdSpec::new("gofmt")
                .stdin(req.content.as_bytes().to_vec())
                .timeout(FORMAT_TIMEOUT);
            let out = exec_formatter(&state, spec).await?;
            (formatter_stdout("gofmt", out)?, "gofmt")
        }
        FormatKind::Prettier => {
            let spec = CmdSpec::new("prettier")
                .arg("--stdin-filepath")
                .arg(path.to_string_lossy().into_owned())
                .stdin(req.content.as_bytes().to_vec())
                .timeout(FORMAT_TIMEOUT);
            let out = exec_formatter(&state, spec).await?;
            (formatter_stdout("prettier", out)?, "prettier")
        }
        FormatKind::Python => format_python(&state, &req.content).await?,
    };

    let changed = content != req.content;
    Ok(Json(json!({
        "content": content,
        "formatter": formatter,
        "changed": changed,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Request;
    use futures_util::stream;
    use serde_json::Value;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    use tower::ServiceExt;
    use zaobot_core::Db;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    use axum::body::Bytes;

    // ---------------- 夹具 ----------------

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        AppState::for_test(cfg, Db::open_memory().unwrap())
    }

    fn work_dir(st: &AppState) -> PathBuf {
        let dir = st.cfg.data_dir.join("work");
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// `<data_dir>/compose`：敏感写入测试的可写靶子（不能拿宿主 /etc 当测试目录）。
    fn compose_dir(st: &AppState) -> PathBuf {
        let dir = st.cfg.data_dir.join("compose");
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// 全部审计行的 action+detail，拼成一段文本，用来断言 token/口令没有泄露。
    fn audit_text(st: &AppState) -> String {
        st.db
            .recent_audit(200)
            .unwrap()
            .into_iter()
            .map(|row| format!("{}|{}", row.action, row.detail.unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn identity() -> Identity {
        Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        }
    }

    fn auth_user() -> AuthUser {
        AuthUser(identity())
    }

    fn client_ip() -> ClientIp {
        ClientIp("127.0.0.1".into())
    }

    /// 换一个带临时宿主配置根的 FileSystem（策略测试用）。
    fn state_with_roots(name: &str, roots: Vec<PathBuf>) -> AppState {
        let st = state(name);
        let files = zaobot_files::FileSystem::new(st.cfg.data_dir.clone(), roots)
            .unwrap()
            .with_runner(st.runner.clone());
        st.with_files(Arc::new(files))
    }

    /// 换一个桩执行器（压缩/解压的错误映射用）。
    fn state_with_runner(name: &str, runner: Arc<MockRunner>) -> AppState {
        let st = state(name);
        let dyn_runner: Arc<dyn CommandRunner> = runner;
        let files = zaobot_files::FileSystem::with_default_roots(st.cfg.data_dir.clone())
            .unwrap()
            .with_runner(dyn_runner);
        st.with_files(Arc::new(files))
    }

    struct Fixture {
        st: AppState,
        app: axum::Router,
        cookie: String,
        /// 当前会话 cookie 原始 token 的 SHA-256（再认证 token 的会话绑定）。
        session_hash: String,
        work: PathBuf,
    }

    /// 真路由器 + 直接写进库的会话（不跑 Argon2，测试只关心鉴权之后的路径）。
    async fn fixture(name: &str) -> Fixture {
        fixture_from_state(state(name)).await
    }

    /// 同 `fixture`，但用给定的口令哈希建用户。需要真再认证的测试用它。
    async fn fixture_with_hash(name: &str, password_hash: &str) -> Fixture {
        fixture_from_state_hash(state(name), password_hash).await
    }

    /// 用任意 `AppState` 装一台真路由器：建 admin + 会话 + work 目录。
    async fn fixture_from_state(st: AppState) -> Fixture {
        fixture_from_state_hash(st, "unused-password-hash").await
    }

    async fn fixture_from_state_hash(st: AppState, password_hash: &str) -> Fixture {
        let uid = st.db.create_user("admin", password_hash, false).unwrap();
        let token = zaobot_core::auth::generate_token();
        let session_hash = zaobot_core::auth::hash_token(&token);
        st.db
            .create_session(uid, &session_hash, 3600, Some("127.0.0.1"), None)
            .unwrap();
        let app = crate::build_router(st.clone());
        let work = work_dir(&st);
        Fixture {
            st,
            app,
            cookie: format!("{}={token}", crate::auth::COOKIE_NAME),
            session_hash,
            work,
        }
    }

    /// 数据目录内的临时宿主配置根（绝不拿宿主 /etc 当测试目录）。
    /// 返回路由器与 canonical 根；根同时也是需要再认证的敏感目标时，
    /// 调用方自己把根指向 compose（见 M15-09 的恢复测试）。
    async fn fixture_with_host_root(name: &str, sub: &str) -> (Fixture, PathBuf) {
        let st = state(name);
        let root = st.cfg.data_dir.join(sub);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let files = zaobot_files::FileSystem::new(st.cfg.data_dir.clone(), vec![root.clone()])
            .unwrap()
            .with_runner(st.runner.clone());
        let f = fixture_from_state(st.with_files(Arc::new(files))).await;
        (f, root)
    }

    /// 给 fixture 的当前登录会话签发一个再认证 token（绑定 cookie 原文哈希
    /// 与操作 scope）。
    fn fixture_reauth(f: &Fixture, scope: &str) -> String {
        let raw = f.cookie.split_once('=').map(|(_, value)| value).unwrap();
        f.st.file_reauth
            .issue(1, &zaobot_core::auth::hash_token(raw), scope)
    }

    /// 直接调 `FileSystem` 造一份历史版本：目标先写 `old` 再保存成 `current`。
    /// 返回备份名（与列表/预览/恢复接口用的是同一个名字）。
    fn make_backup(st: &AppState, target: &Path, old: &str, current: &str) -> String {
        fs::write(target, old).unwrap();
        let out = st
            .files
            .write_text(target, current, None, &st.files.backup_dir())
            .unwrap();
        out.backup
            .expect("宿主配置保存要备份")
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    }

    /// 直接向内存表签发一个再认证 token。绑定 cookie 原始 token 的哈希与 scope。
    fn issue_token(st: &AppState, user_id: i64, cookie_token: &str, scope: &str) -> String {
        st.file_reauth
            .issue(user_id, &zaobot_core::auth::hash_token(cookie_token), scope)
    }

    /// 直接调 handler 用的头：可带会话 cookie 与 `X-ZaoBot-Reauth`。
    fn headers_with(cookie_token: Option<&str>, reauth: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(token) = cookie_token {
            headers.insert(
                header::COOKIE,
                HeaderValue::from_str(&format!("{}={token}", crate::auth::COOKIE_NAME)).unwrap(),
            );
        }
        if let Some(token) = reauth {
            headers.insert(REAUTH_HEADER, HeaderValue::from_str(token).unwrap());
        }
        headers
    }

    fn no_headers() -> HeaderMap {
        HeaderMap::new()
    }

    async fn send_json(
        f: &Fixture,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        send_json_as(f, &f.cookie, method, uri, body, &[]).await
    }

    /// 在 `send_json` 之上加额外请求头（例如 `X-ZaoBot-Reauth`）。
    async fn send_json_with(
        f: &Fixture,
        method: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        send_json_as(f, &f.cookie, method, uri, body, extra).await
    }

    async fn send_json_as(
        f: &Fixture,
        cookie: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
        extra: &[(&str, &str)],
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, cookie);
        for (name, value) in extra {
            builder = builder.header(*name, *value);
        }
        let payload = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let resp = f
            .app
            .clone()
            .oneshot(builder.body(payload).unwrap())
            .await
            .unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }))
        };
        (status, value)
    }

    async fn send_raw(f: &Fixture, req: Request<Body>) -> (StatusCode, HeaderMap, Bytes) {
        let resp = f.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024 * 1024)
            .await
            .unwrap();
        (status, headers, bytes)
    }

    fn enc(raw: &str) -> String {
        let mut out = String::with_capacity(raw.len());
        for byte in raw.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
                out.push(byte as char);
            } else {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
        out
    }

    fn url(endpoint: &str, path: &Path) -> String {
        format!("{endpoint}?path={}", enc(&path.display().to_string()))
    }

    fn audit_rows(st: &AppState, action: &str) -> Vec<zaobot_core::model::AuditEntry> {
        st.db
            .recent_audit(200)
            .unwrap()
            .into_iter()
            .filter(|row| row.action == action)
            .collect()
    }

    fn assert_audit(st: &AppState, action: &str, needle: &str) {
        let rows = audit_rows(st, action);
        assert!(!rows.is_empty(), "缺少 {action} 审计");
        let row = rows.first().unwrap();
        assert_eq!(
            row.username.as_deref(),
            Some("admin"),
            "{action} 的审计没有用户名"
        );
        assert!(
            row.ip.as_deref().is_some_and(|ip| !ip.is_empty()),
            "{action} 的审计没有 IP"
        );
        let detail = row.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains(needle),
            "{action} 的 detail 是 `{detail}`，不包含 `{needle}`"
        );
    }

    fn assert_no_file_audit(st: &AppState) {
        let rows = st.db.recent_audit(200).unwrap();
        let leaked: Vec<&str> = rows
            .iter()
            .map(|row| row.action.as_str())
            .filter(|action| action.starts_with("file_"))
            .collect();
        assert!(leaked.is_empty(), "只读操作写了审计：{leaked:?}");
    }

    fn leftovers(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".zaobot-upload-") || name.starts_with(".zaobot-tmp-"))
            .collect()
    }

    fn write_request(path: &Path, content: &str, expect: Option<ExpectInput>) -> WriteRequest {
        WriteRequest {
            path: path.display().to_string(),
            content: content.into(),
            expect,
        }
    }

    // ---------------- 路径 ----------------

    #[tokio::test]
    async fn relative_paths_are_rejected_before_touching_disk() {
        let st = state("ff-relative");
        let err = list(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: "relative/x".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("绝对路径"), "{}", err.message);

        let err = read(
            State(st),
            auth_user(),
            Query(PathQuery {
                path: "../../etc/passwd".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn reading_master_key_is_403_and_does_not_leak_content() {
        let f = fixture("ff-master").await;
        let secret = f.st.cfg.data_dir.join("master.key");
        fs::write(&secret, "TOP-SECRET-MASTER-KEY").unwrap();
        fs::write(f.st.cfg.data_dir.join("zaobot.db"), "sqlite-secret").unwrap();

        let (status, body) = send_json(&f, "GET", &url("/api/files/read", &secret), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "该路径受面板保护");
        assert!(!body.to_string().contains("TOP-SECRET-MASTER-KEY"));

        let req = Request::builder()
            .uri(url("/api/files/download", &secret))
            .header(header::COOKIE, &f.cookie)
            .body(Body::empty())
            .unwrap();
        let (status, _, bytes) = send_raw(&f, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!String::from_utf8_lossy(&bytes).contains("TOP-SECRET"));
    }

    #[tokio::test]
    async fn read_rejects_missing_directory_and_unreadable_bytes() {
        let st = state("ff-read-errors");
        let work = work_dir(&st);
        let missing = work.join("missing.txt");
        let err = read(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: missing.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND, "{}", err.message);

        let dir = work.join("a-directory");
        fs::create_dir(&dir).unwrap();
        let err = read(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: dir.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("目录"), "{}", err.message);

        let binary = work.join("binary.bin");
        fs::write(&binary, [0u8, 1, 2, 3, 0, 255]).unwrap();
        let err = read(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: binary.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("二进制"), "{}", err.message);

        let broken = work.join("broken.txt");
        fs::write(&broken, [0xFFu8, 0xFE, 0x80, 0x81]).unwrap();
        let err = read(
            State(st),
            auth_user(),
            Query(PathQuery {
                path: broken.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("UTF-8"), "{}", err.message);
    }

    #[tokio::test]
    async fn read_over_two_mb_is_413() {
        let st = state("ff-read-big");
        let work = work_dir(&st);
        let big = work.join("big.txt");
        fs::write(&big, vec![b'a'; MAX_TEXT_BYTES as usize + 1]).unwrap();
        let err = read(
            State(st),
            auth_user(),
            Query(PathQuery {
                path: big.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn read_returns_textfile_and_rev_without_auditing() {
        let st = state("ff-read-ok");
        let work = work_dir(&st);
        let file = work.join("note.txt");
        fs::write(&file, "hello\n世界\n").unwrap();

        let Json(value) = read(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: file.display().to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["content"], "hello\n世界\n");
        assert_eq!(value["size"], 13);
        assert_eq!(value["rev"].as_str().unwrap().len(), 64);
        assert_eq!(value["access"], "free");
        assert_no_file_audit(&st);
    }

    #[tokio::test]
    async fn listing_puts_directories_first_and_hides_forbidden_entries() {
        let st = state("ff-list");
        let work = work_dir(&st);
        fs::create_dir(work.join("sub")).unwrap();
        fs::write(work.join("b.txt"), "b").unwrap();
        fs::write(work.join("A.txt"), "a").unwrap();

        let Json(value) = list(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: work.display().to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["path"], json!(work.to_string_lossy()));
        assert_eq!(value["total"], 3);
        let names: Vec<&str> = value["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["sub", "A.txt", "b.txt"]);
        assert_eq!(value["access"], "free");

        fs::write(st.cfg.data_dir.join("master.key"), "secret").unwrap();
        fs::write(st.cfg.data_dir.join("zaobot.db"), "db").unwrap();
        let Json(root) = list(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: st.cfg.data_dir.display().to_string(),
            }),
        )
        .await
        .unwrap();
        let root_names: Vec<&str> = root["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert!(!root_names.contains(&"master.key"), "{root_names:?}");
        assert!(!root_names.contains(&"zaobot.db"), "{root_names:?}");
    }

    #[tokio::test]
    async fn listing_reports_link_kind_for_symlinks_and_null_for_broken_ones() {
        let st = state("ff-list-link-kind");
        let work = work_dir(&st);
        fs::create_dir(work.join("sub")).unwrap();
        fs::write(work.join("a.txt"), "x").unwrap();
        symlink(work.join("sub"), work.join("link-dir")).unwrap();
        symlink(work.join("a.txt"), work.join("link-file")).unwrap();
        symlink(work.join("missing"), work.join("link-dead")).unwrap();

        let Json(value) = list(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: work.display().to_string(),
            }),
        )
        .await
        .unwrap();
        let entries = value["entries"].as_array().unwrap();
        let find = |name: &str| {
            entries
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap_or_else(|| panic!("缺少条目 {name}：{value}"))
                .clone()
        };

        let link_dir = find("link-dir");
        assert_eq!(link_dir["kind"], "symlink");
        assert_eq!(link_dir["link_kind"], "dir");
        let link_file = find("link-file");
        assert_eq!(link_file["kind"], "symlink");
        assert_eq!(link_file["link_kind"], "file");
        let dead = find("link-dead");
        assert_eq!(dead["kind"], "symlink");
        assert!(dead["link_kind"].is_null(), "断链的 link_kind 必须是 null");
        assert!(dead["access"].is_null());
        // 普通条目没有目标类型，字段仍然存在、值为 null。
        assert!(find("sub")["link_kind"].is_null());
    }

    #[tokio::test]
    async fn listing_missing_directory_is_404_not_500() {
        let st = state("ff-list-missing");
        let work = work_dir(&st);
        let missing = work.join("no-such-dir");
        let err = list(
            State(st.clone()),
            auth_user(),
            Query(PathQuery {
                path: missing.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert!(err.message.contains("路径不存在"), "{}", err.message);
        assert!(err.message.contains("no-such-dir"), "{}", err.message);
        assert!(
            err.hint.is_none(),
            "404 不该再带 500 的 IO hint：{:?}",
            err.hint
        );

        /* 走真路由器再看一眼响应体：形状是 {error}，页面据此显示「目录不存在」。 */
        let f = fixture("ff-list-missing-http").await;
        let missing = f.work.join("gone");
        let (status, body) = send_json(&f, "GET", &url("/api/files/list", &missing), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(
            body["error"].as_str().unwrap_or("").contains("路径不存在"),
            "{body}"
        );
        assert!(body.get("hint").is_none(), "{body}");
    }

    // ---------------- 写 ----------------

    #[tokio::test]
    async fn write_creates_a_file_and_audits() {
        let st = state("ff-write-new");
        let work = work_dir(&st);
        let target = work.join("new.txt");
        let Json(value) = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(write_request(&target, "hello\n", None)),
        )
        .await
        .unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "hello\n");
        assert_eq!(value["rev"].as_str().unwrap().len(), 64);
        assert_eq!(value["backup"], Value::Null);
        assert!(leftovers(&work).is_empty());
        assert_audit(&st, "file_write", "new.txt");
    }

    #[tokio::test]
    async fn writing_an_existing_file_without_expect_is_409() {
        let st = state("ff-write-noexpect");
        let work = work_dir(&st);
        let target = work.join("existing.txt");
        fs::write(&target, "old").unwrap();
        let err = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(write_request(&target, "new", None)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert!(err.message.contains("expect"), "{}", err.message);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert!(
            audit_rows(&st, "file_write").is_empty(),
            "失败的操作不该审计"
        );
    }

    #[tokio::test]
    async fn writing_with_a_matching_expect_succeeds() {
        let st = state("ff-write-expect");
        let work = work_dir(&st);
        let target = work.join("conf.txt");
        fs::write(&target, "one\n").unwrap();
        let opened = st.files.read_text(&target, MAX_TEXT_BYTES).unwrap();
        let expect = ExpectInput {
            rev: opened.rev,
            mtime: opened.mtime,
            size: opened.size,
        };
        let Json(value) = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(write_request(&target, "two\n", Some(expect))),
        )
        .await
        .unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "two\n");
        assert_eq!(value["rev"].as_str().unwrap().len(), 64);
        assert_audit(&st, "file_write", "conf.txt");
    }

    #[tokio::test]
    async fn stale_expect_is_409_with_the_current_textfile() {
        let st = state("ff-write-stale");
        let work = work_dir(&st);
        let target = work.join("conf.txt");
        fs::write(&target, "one\n").unwrap();
        let opened = st.files.read_text(&target, MAX_TEXT_BYTES).unwrap();
        let expect = ExpectInput {
            rev: opened.rev,
            mtime: opened.mtime,
            size: opened.size,
        };
        // 有人（另一个标签页 / cron）在此期间改了文件。
        fs::write(&target, "changed by someone\n").unwrap();

        let err = write(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(write_request(&target, "mine\n", Some(expect))),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        let current = err.current.expect("409 必须带 current");
        assert_eq!(current["content"], "changed by someone\n");
        assert_eq!(current["size"], 19);
        assert_eq!(current["rev"].as_str().unwrap().len(), 64);
        assert_eq!(fs::read_to_string(&target).unwrap(), "changed by someone\n");
    }

    #[tokio::test]
    async fn host_config_write_returns_a_backup_and_audits_it() {
        let st = state("ff-write-host");
        let host = st.cfg.data_dir.join("host-config");
        fs::create_dir_all(&host).unwrap();
        let host = host.canonicalize().unwrap();
        let st = state_with_roots("ff-write-host-roots", vec![host.clone()]);
        let target = host.join("nginx.conf");
        fs::write(&target, "old-config").unwrap();
        let opened = st.files.read_text(&target, MAX_TEXT_BYTES).unwrap();
        let expect = ExpectInput {
            rev: opened.rev,
            mtime: opened.mtime,
            size: opened.size,
        };

        let Json(value) = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(write_request(&target, "new-config", Some(expect))),
        )
        .await
        .unwrap();
        let backup = value["backup"].as_str().expect("宿主配置必须备份");
        assert_eq!(fs::read_to_string(backup).unwrap(), "old-config");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new-config");
        assert_audit(&st, "file_write", "备份 1 份");
    }

    #[tokio::test]
    async fn write_content_over_two_mb_is_413_with_upload_hint() {
        let st = state("ff-write-big");
        let work = work_dir(&st);
        let target = work.join("big.txt");
        let content = "a".repeat(MAX_TEXT_BYTES as usize + 1);
        let err = write(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(write_request(&target, &content, None)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(err.message.contains("2 MB"), "{}", err.message);
        assert!(err.message.contains("上传"), "{}", err.message);
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn write_route_accepts_bodies_over_the_global_one_mb_limit() {
        let f = fixture("ff-write-router-limits").await;
        let target = f.work.join("big-but-allowed.txt");
        let content = "b".repeat(1536 * 1024);
        let (status, value) = send_json(
            &f,
            "PUT",
            "/api/files/write",
            Some(json!({
                "path": target.display().to_string(),
                "content": content,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(fs::read(&target).unwrap().len(), content.len());
    }

    #[tokio::test]
    async fn write_route_keeps_the_handler_json_413_for_oversized_content() {
        let f = fixture("ff-write-router-413").await;
        let target = f.work.join("too-big.txt");
        let content = "c".repeat(MAX_TEXT_BYTES as usize + 10);
        let (status, value) = send_json(
            &f,
            "PUT",
            "/api/files/write",
            Some(json!({
                "path": target.display().to_string(),
                "content": content,
            })),
        )
        .await;
        // 2 MB 的 JSON 已经超过全局 1 MB；能走到 handler 说明路由级 4 MB 生效，
        // 且 handler 的 JSON 413 没有被中间件改写成「上限 1 MB」。
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(value["error"], "文件超过 2 MB，请用上传");
    }

    #[tokio::test]
    async fn mkdir_route_still_uses_the_global_one_mb_limit() {
        let f = fixture("ff-mkdir-limit").await;
        let target = f.work.join("should-not-exist");
        let (status, value) = send_json(
            &f,
            "POST",
            "/api/files/mkdir",
            Some(json!({
                "path": target.display().to_string(),
                "pad": "x".repeat(2 * 1024 * 1024),
            })),
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(value["error"], "请求体过大（上限 1 MB）");
        assert!(!target.exists());
    }

    #[tokio::test]
    async fn mkdir_creates_a_directory_and_audits() {
        let st = state("ff-mkdir");
        let work = work_dir(&st);
        let target = work.join("new-dir");
        let Json(value) = mkdir(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(MkdirRequest {
                path: target.display().to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["ok"], true);
        assert!(target.is_dir());
        assert_audit(&st, "file_mkdir", "new-dir");
    }

    #[tokio::test]
    async fn rename_moves_the_entry_and_audits_the_move() {
        let st = state("ff-rename");
        let work = work_dir(&st);
        let from = work.join("a.txt");
        let to = work.join("b.txt");
        fs::write(&from, "hello").unwrap();
        let Json(value) = rename(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(RenameRequest {
                from: from.display().to_string(),
                to: to.display().to_string(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["from"], json!(from.display().to_string()));
        assert!(!from.exists());
        assert_eq!(fs::read_to_string(&to).unwrap(), "hello");
        assert_audit(&st, "file_move", "→");
    }

    #[tokio::test]
    async fn copy_file_audits_the_recursive_count() {
        let st = state("ff-copy-file");
        let work = work_dir(&st);
        let from = work.join("a.bin");
        let to = work.join("b.bin");
        fs::write(&from, "12345").unwrap();
        let Json(value) = copy(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CopyRequest {
                from: from.display().to_string(),
                to: to.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["bytes"], 5);
        assert_eq!(value["entries"], 1);
        assert_eq!(fs::read_to_string(&to).unwrap(), "12345");
        assert_audit(&st, "file_copy", "递归 1 个");
    }

    #[tokio::test]
    async fn copy_directory_counts_root_and_descendants_in_the_audit() {
        let st = state("ff-copy-dir");
        let work = work_dir(&st);
        let from = work.join("tree");
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("a.txt"), "aa").unwrap();
        fs::write(from.join("sub/b.txt"), "bbb").unwrap();
        let to = work.join("copy");
        let Json(value) = copy(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CopyRequest {
                from: from.display().to_string(),
                to: to.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["bytes"], 5);
        // 根目录 + sub + 两个文件 = 4
        assert_eq!(value["entries"], 4);
        assert_eq!(fs::read_to_string(to.join("sub/b.txt")).unwrap(), "bbb");
        assert_audit(&st, "file_copy", "递归 4 个");
    }

    #[tokio::test]
    async fn copy_without_overwrite_is_409() {
        let st = state("ff-copy-conflict");
        let work = work_dir(&st);
        let from = work.join("a");
        let to = work.join("b");
        fs::write(&from, "a").unwrap();
        fs::write(&to, "b").unwrap();
        let err = copy(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CopyRequest {
                from: from.display().to_string(),
                to: to.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(fs::read_to_string(&to).unwrap(), "b");
    }

    #[tokio::test]
    async fn chmod_applies_and_audits_old_and_new_modes() {
        let st = state("ff-chmod");
        let work = work_dir(&st);
        let file = work.join("conf");
        fs::write(&file, "x").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        let Json(value) = chmod(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(ChmodRequest {
                path: file.display().to_string(),
                mode: "0600".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["mode"], "0600");
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o7777, 0o600);
        assert_audit(&st, "file_chmod", "0644 → 0600");
    }

    #[tokio::test]
    async fn chmod_rejects_non_octal_and_out_of_range_strings() {
        let st = state("ff-chmod-bad");
        let work = work_dir(&st);
        let file = work.join("conf");
        fs::write(&file, "x").unwrap();
        for bad in ["0899", "77777", "", "0o644", "-1"] {
            let err = chmod(
                State(st.clone()),
                auth_user(),
                client_ip(),
                no_headers(),
                Json(ChmodRequest {
                    path: file.display().to_string(),
                    mode: bad.into(),
                }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "mode={bad}");
        }
    }

    #[tokio::test]
    async fn delete_requires_the_exact_basename() {
        let st = state("ff-delete-confirm");
        let work = work_dir(&st);
        let file = work.join("a.txt");
        fs::write(&file, "keep").unwrap();
        let err = delete(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(DeleteRequest {
                path: file.display().to_string(),
                confirm: "b.txt".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.message, "请确认要删除的是 a.txt");
        assert!(file.exists(), "确认不匹配时不能删");

        let err = delete(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(DeleteRequest {
                path: "/".into(),
                confirm: String::new(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn delete_directory_reports_stats_and_audits() {
        let st = state("ff-delete-dir");
        let work = work_dir(&st);
        let doomed = work.join("doomed");
        fs::create_dir_all(doomed.join("sub")).unwrap();
        fs::write(doomed.join("a"), "12345").unwrap();
        fs::write(doomed.join("sub/b"), "123").unwrap();
        let Json(value) = delete(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(DeleteRequest {
                path: doomed.display().to_string(),
                confirm: "doomed".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["files"], 2);
        assert_eq!(value["dirs"], 2);
        assert_eq!(value["bytes"], 8);
        assert!(!doomed.exists());
        assert_audit(&st, "file_delete", "2 个文件");
    }

    // ---------------- 上传 ----------------

    #[tokio::test]
    async fn upload_small_file_succeeds_and_audits() {
        let st = state("ff-upload-ok");
        let work = work_dir(&st);
        let target = work.join("payload.bin");
        let Json(value) = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            no_headers(),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: Some("0".into()),
            },
            Body::from(b"1234567890".to_vec()),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(value["bytes"], 10);
        assert_eq!(fs::read(&target).unwrap(), b"1234567890");
        assert!(leftovers(&work).is_empty());
        assert_audit(&st, "file_upload", "payload.bin");
    }

    #[tokio::test]
    async fn upload_without_overwrite_refuses_an_existing_target() {
        let st = state("ff-upload-conflict");
        let work = work_dir(&st);
        let target = work.join("exists.bin");
        fs::write(&target, "old").unwrap();
        let err = upload_with_limit(
            st,
            identity(),
            "127.0.0.1".into(),
            no_headers(),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: Some("0".into()),
            },
            Body::from(b"new".to_vec()),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::CONFLICT);
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        assert!(leftovers(&work).is_empty(), "冲突时不该留下临时文件");
    }

    #[tokio::test]
    async fn upload_over_the_injected_limit_is_413_and_leaves_no_temp() {
        let st = state("ff-upload-limit");
        let work = work_dir(&st);
        let target = work.join("too-big.bin");
        let err = upload_with_limit(
            st,
            identity(),
            "127.0.0.1".into(),
            no_headers(),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: None,
            },
            Body::from(b"0123456789A".to_vec()),
            10,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(err.message.contains("上限 10 字节"), "{}", err.message);
        assert!(!target.exists());
        assert!(leftovers(&work).is_empty(), "超限后必须删掉临时文件");
    }

    #[tokio::test]
    async fn upload_body_error_aborts_and_removes_the_partial_temp() {
        let st = state("ff-upload-abort");
        let work = work_dir(&st);
        let target = work.join("interrupted.bin");
        let chunks = stream::iter(vec![
            Ok(Bytes::from_static(b"abc")),
            Err(axum::Error::new(std::io::Error::other("connection reset"))),
        ]);
        let err = upload_with_limit(
            st,
            identity(),
            "127.0.0.1".into(),
            no_headers(),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: None,
            },
            Body::from_stream(chunks),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("上传中断"), "{}", err.message);
        assert!(!target.exists());
        assert!(leftovers(&work).is_empty(), "中断后必须删掉半截文件");
    }

    #[tokio::test]
    async fn upload_with_overwrite_replaces_and_keeps_the_backup_for_host_config() {
        let st = state("ff-upload-host");
        let host = st.cfg.data_dir.join("host-config");
        fs::create_dir_all(&host).unwrap();
        let host = host.canonicalize().unwrap();
        let st = state_with_roots("ff-upload-host-roots", vec![host.clone()]);
        let target = host.join("nginx.conf");
        fs::write(&target, "old").unwrap();
        let Json(value) = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            no_headers(),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: Some("1".into()),
            },
            Body::from(b"new".to_vec()),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(value["bytes"], 3);
        let backup = value["backup"].as_str().expect("宿主配置覆盖必须备份");
        assert_eq!(fs::read_to_string(backup).unwrap(), "old");
        assert_eq!(fs::read_to_string(&target).unwrap(), "new");
        assert_audit(&st, "file_upload", "nginx.conf");
    }

    #[tokio::test]
    async fn upload_route_streams_more_than_the_global_one_mb_limit() {
        let f = fixture("ff-upload-router").await;
        let target = f.work.join("big.bin");
        let payload = vec![b'k'; 1536 * 1024];
        let uri = format!(
            "/api/files/upload?path={}&overwrite=0",
            enc(&target.display().to_string())
        );
        let req = Request::builder()
            .method("PUT")
            .uri(uri)
            .header(header::COOKIE, &f.cookie)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(payload.clone()))
            .unwrap();
        let (status, _, bytes) = send_raw(&f, req).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        assert_eq!(fs::read(&target).unwrap(), payload);
        assert!(leftovers(&f.work).is_empty());
    }

    #[tokio::test]
    async fn upload_guard_drop_aborts_the_temp_file() {
        let st = state("ff-upload-guard");
        let work = work_dir(&st);
        let fs = st.files.clone();
        let slot = fs.begin_upload(&work.join("guard.bin"), false).unwrap();
        let temp = slot.temp.clone();
        assert!(temp.exists());
        {
            let _guard = UploadGuard::new(fs, slot);
        }
        assert!(!temp.exists(), "守卫离开作用域必须删临时文件");
    }

    #[test]
    fn upload_guard_commit_conflict_aborts_the_temp_file() {
        let st = state("ff-upload-guard-commit");
        let work = work_dir(&st);
        let fs = st.files.clone();
        let dest = work.join("raced.bin");
        let slot = fs.begin_upload(&dest, false).unwrap();
        let temp = slot.temp.clone();
        // 槽位占下之后，目标被别人创建：commit 的二次冲突检查会失败。
        fs::write(&dest, "someone else").unwrap();
        let guard = UploadGuard::new(fs.clone(), slot);
        let err = guard.commit(&fs.backup_dir()).unwrap_err();
        assert_eq!(err.kind(), "conflict");
        assert!(!temp.exists(), "commit 提前返回也必须删临时文件");
        assert_eq!(fs::read_to_string(&dest).unwrap(), "someone else");
    }

    // ---------------- 下载 ----------------

    fn sample_bytes() -> Vec<u8> {
        (0..4096u32).map(|i| (i % 251) as u8).collect()
    }

    fn download_request(f: &Fixture, path: &Path, range: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder()
            .uri(url("/api/files/download", path))
            .header(header::COOKIE, &f.cookie)
            // 压缩层只有在看到 Accept-Encoding 时才会考虑压缩；测试必须带上它。
            .header(header::ACCEPT_ENCODING, "gzip");
        if let Some(range) = range {
            builder = builder.header(header::RANGE, range);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn pdf_inline_download_uses_pdf_content_type_and_inline_disposition() {
        let f = fixture("ff-download-pdf-inline").await;
        let file = f.work.join("manual.pdf");
        fs::write(
            &file,
            b"%PDF-1.4
",
        )
        .unwrap();
        let uri = format!("{}&inline=1", url("/api/files/download", &file));
        let req = Request::builder()
            .uri(uri)
            .header(header::COOKIE, &f.cookie)
            .body(Body::empty())
            .unwrap();
        let (status, headers, bytes) = send_raw(&f, req).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers.get(header::CONTENT_TYPE).unwrap(),
            "application/pdf"
        );
        assert!(
            headers
                .get(header::CONTENT_DISPOSITION)
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("inline;"),
            "{headers:?}"
        );
        assert_eq!(
            bytes.as_ref(),
            b"%PDF-1.4
"
        );
    }

    #[tokio::test]
    async fn full_download_is_identity_encoded_with_exact_bytes_and_length() {
        let f = fixture("ff-download-full").await;
        let file = f.work.join("payload.bin");
        let data = sample_bytes();
        fs::write(&file, &data).unwrap();

        let (status, headers, bytes) = send_raw(&f, download_request(&f, &file, None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            bytes.as_ref(),
            data.as_slice(),
            "带 Accept-Encoding: gzip 时下载字节也不能被压缩"
        );
        let content_length: usize = headers
            .get(header::CONTENT_LENGTH)
            .expect("未压缩的下载必须有 Content-Length")
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(content_length, data.len());
        assert_eq!(
            headers.get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(headers.get(header::ACCEPT_RANGES).unwrap(), "bytes");
        let disposition = headers
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            disposition.contains("filename=\"payload.bin\""),
            "{disposition}"
        );
        assert!(
            disposition.contains("filename*=UTF-8''payload.bin"),
            "{disposition}"
        );
    }

    #[tokio::test]
    async fn range_first_ten_bytes_is_206_with_ten_bytes() {
        let f = fixture("ff-download-range0").await;
        let file = f.work.join("payload.bin");
        let data = sample_bytes();
        fs::write(&file, &data).unwrap();

        let (status, headers, bytes) =
            send_raw(&f, download_request(&f, &file, Some("bytes=0-9"))).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(bytes.len(), 10);
        assert_eq!(bytes.as_ref(), &data[..10]);
        assert_eq!(
            headers.get(header::CONTENT_RANGE).unwrap(),
            format!("bytes 0-9/{}", data.len()).as_str()
        );
        assert_eq!(headers.get(header::CONTENT_LENGTH).unwrap(), "10");
    }

    #[tokio::test]
    async fn range_from_offset_to_end_is_206_with_the_right_tail() {
        let f = fixture("ff-download-range100").await;
        let file = f.work.join("payload.bin");
        let data = sample_bytes();
        fs::write(&file, &data).unwrap();

        let (status, headers, bytes) =
            send_raw(&f, download_request(&f, &file, Some("bytes=100-"))).await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT);
        assert_eq!(bytes.as_ref(), &data[100..]);
        assert_eq!(
            headers.get(header::CONTENT_RANGE).unwrap(),
            format!("bytes 100-{}/{}", data.len() - 1, data.len()).as_str()
        );
    }

    #[tokio::test]
    async fn multi_range_is_ignored_and_returns_the_full_file() {
        let f = fixture("ff-download-multi").await;
        let file = f.work.join("payload.bin");
        let data = sample_bytes();
        fs::write(&file, &data).unwrap();
        let (status, _, bytes) =
            send_raw(&f, download_request(&f, &file, Some("bytes=0-1,3-4"))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(bytes.as_ref(), data.as_slice());
    }

    #[tokio::test]
    async fn chinese_filename_uses_percent_encoded_disposition_with_ascii_fallback() {
        let f = fixture("ff-download-chinese").await;
        let file = f.work.join("中文文件.txt");
        fs::write(&file, "内容").unwrap();
        let (status, headers, _) = send_raw(&f, download_request(&f, &file, None)).await;
        assert_eq!(status, StatusCode::OK);
        let disposition = headers
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            disposition.contains("filename*=UTF-8''%E4%B8%AD%E6%96%87%E6%96%87%E4%BB%B6.txt"),
            "{disposition}"
        );
        assert!(
            disposition.contains("filename=\"____.txt\""),
            "{disposition}"
        );
    }

    #[tokio::test]
    async fn downloading_a_directory_or_missing_file_is_rejected() {
        let f = fixture("ff-download-errors").await;
        let dir = f.work.join("a-directory");
        fs::create_dir(&dir).unwrap();
        let (status, _, bytes) = send_raw(&f, download_request(&f, &dir, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(
            String::from_utf8_lossy(&bytes).contains("先压缩"),
            "{}",
            String::from_utf8_lossy(&bytes)
        );

        let missing = f.work.join("missing.bin");
        let (status, _, _) = send_raw(&f, download_request(&f, &missing, None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn read_list_and_download_do_not_audit() {
        let f = fixture("ff-no-audit").await;
        let file = f.work.join("x.txt");
        fs::write(&file, "x").unwrap();
        let (status, _) = send_json(&f, "GET", &url("/api/files/list", &f.work), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send_json(&f, "GET", &url("/api/files/read", &file), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = send_raw(&f, download_request(&f, &file, None)).await;
        assert_eq!(status, StatusCode::OK);
        assert_no_file_audit(&f.st);
    }

    // ---------------- 压缩 / 解压 ----------------

    #[tokio::test]
    async fn compress_and_extract_roundtrip_audits_both_actions() {
        let st = state("ff-archive");
        let work = work_dir(&st);
        let src = work.join("tree");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), "hello archive").unwrap();
        let archive = work.join("tree.tar.gz");
        let restored = work.join("restored");

        let compressed = compress(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: archive.display().to_string(),
                format: "tar.gz".into(),
            }),
        )
        .await;
        let Json(compressed) = match compressed {
            Ok(value) => value,
            Err(err) if err.status == StatusCode::SERVICE_UNAVAILABLE => {
                eprintln!("跳过：构建机没有 tar");
                return;
            }
            Err(err) => panic!("压缩失败：{} {}", err.status, err.message),
        };
        assert_eq!(compressed["dest"], json!(archive.display().to_string()));
        assert!(archive.is_file());

        let Json(report) = extract(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(ExtractRequest {
                archive: archive.display().to_string(),
                dest: restored.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(report["files"], 1);
        assert_eq!(
            fs::read_to_string(restored.join("tree/a.txt")).unwrap(),
            "hello archive"
        );
        assert_audit(&st, "file_compress", "tree.tar.gz");
        assert_audit(&st, "file_extract", "restored");
    }

    #[tokio::test]
    async fn compress_command_failure_is_500_with_the_first_stderr_line_as_hint() {
        let mock = Arc::new(
            MockRunner::new().stub("tar", CmdOutput::fail(2, "tar: disk full\nsecond line")),
        );
        let st = state_with_runner("ff-compress-fail", mock);
        let work = work_dir(&st);
        let src = work.join("src");
        fs::create_dir(&src).unwrap();
        let dest = work.join("out.tar.gz");
        let err = compress(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: dest.display().to_string(),
                format: "tar.gz".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(err.message.contains("退出码 2"), "{}", err.message);
        assert_eq!(err.hint.as_deref(), Some("tar: disk full"));
    }

    #[tokio::test]
    async fn missing_archive_tool_is_503() {
        let mock = Arc::new(MockRunner::new());
        let st = state_with_runner("ff-compress-unavailable", mock);
        let work = work_dir(&st);
        let src = work.join("src");
        fs::create_dir(&src).unwrap();
        let dest = work.join("out.tar.gz");
        let err = compress(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: dest.display().to_string(),
                format: "tar.gz".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(err.message.contains("未安装 tar"), "{}", err.message);
    }

    #[test]
    fn parse_format_normalizes_aliases_and_lists_every_supported_format() {
        for (raw, want) in [
            ("tar", Format::Tar),
            ("TAR", Format::Tar),
            (" .tar ", Format::Tar),
            ("tar.gz", Format::TarGz),
            ("TGZ", Format::TarGz),
            ("targz", Format::TarGz),
            (".tar.gz", Format::TarGz),
            ("tar.bz2", Format::TarBz2),
            ("TBZ2", Format::TarBz2),
            ("tbz", Format::TarBz2),
            ("tar.xz", Format::TarXz),
            ("TXZ", Format::TarXz),
            ("tar.zst", Format::TarZst),
            ("TZST", Format::TarZst),
            ("gz", Format::Gz),
            ("GZIP", Format::Gz),
            ("zip", Format::Zip),
            ("7z", Format::SevenZ),
            ("7ZIP", Format::SevenZ),
            ("sevenz", Format::SevenZ),
        ] {
            assert_eq!(parse_format(raw).unwrap(), want, "{raw:?}");
        }

        let err = parse_format("rar").unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("rar"), "{}", err.message);
        for needle in [
            "tar", "tgz", "tar.bz2", "tbz2", "tar.xz", "txz", "tar.zst", "tzst", "gz", "zip", "7z",
            "zstd",
        ] {
            assert!(
                err.message.contains(needle),
                "{} 缺少 {needle}",
                err.message
            );
        }
    }

    #[tokio::test]
    async fn seven_zip_missing_is_503_with_a_clear_message() {
        let mock = Arc::new(MockRunner::new());
        let st = state_with_runner("ff-compress-no7z", mock);
        let work = work_dir(&st);
        let src = work.join("src");
        fs::create_dir(&src).unwrap();
        let err = compress(
            State(st),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: work.join("out.7z").display().to_string(),
                format: "7z".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(err.message.contains("未安装 7z"), "{}", err.message);
    }

    #[tokio::test]
    async fn compress_and_extract_roundtrip_for_uncompressed_tar() {
        let st = state("ff-archive-tar");
        let work = work_dir(&st);
        let src = work.join("tree");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), "plain tar").unwrap();
        let archive = work.join("tree.tar");
        let restored = work.join("restored");

        let compressed = compress(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: archive.display().to_string(),
                // 大小写与别名的规范化：路由层接受 TAR。
                format: "TAR".into(),
            }),
        )
        .await;
        let Json(compressed) = match compressed {
            Ok(value) => value,
            Err(err) if err.status == StatusCode::SERVICE_UNAVAILABLE => {
                eprintln!("跳过：构建机没有 tar");
                return;
            }
            Err(err) => panic!("压缩失败：{} {}", err.status, err.message),
        };
        assert_eq!(compressed["dest"], json!(archive.display().to_string()));

        let Json(report) = extract(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(ExtractRequest {
                archive: archive.display().to_string(),
                dest: restored.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(report["files"], 1);
        assert_eq!(
            fs::read_to_string(restored.join("tree/a.txt")).unwrap(),
            "plain tar"
        );
        assert_audit(&st, "file_compress", "tree.tar");
        assert_audit(&st, "file_extract", "restored");
    }

    // ---------------- M15-08 再认证 ----------------

    #[tokio::test]
    async fn reauth_route_requires_the_current_password_and_issues_a_one_time_token() {
        let hash = zaobot_core::auth::hash_password("Admin-Pass-123").unwrap();
        let f = fixture_with_hash("ff-reauth-route", &hash).await;

        // 缺密码 → 400 reauth_required，不写审计（与 C2b 同一语义）。
        let (status, value) = send_json(&f, "POST", "/api/files/reauth", Some(json!({}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_required");
        assert!(
            audit_rows(&f.st, "reauth_failed").is_empty(),
            "缺密码不审计"
        );

        // 完全没有 body（老脚本）也是 400 reauth_required，不是 415。
        let (status, value) = send_json(&f, "POST", "/api/files/reauth", None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_required");

        // 错误密码 → 400 reauth_failed，审计只有 scope，不含口令。
        let (status, value) = send_json(
            &f,
            "POST",
            "/api/files/reauth",
            Some(json!({ "password": "Wrong-Pass-999", "scope": "write" })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_failed");
        let rows = audit_rows(&f.st, "reauth_failed");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].detail.as_deref(), Some("files.reauth"));
        assert!(
            !audit_text(&f.st).contains("Wrong-Pass-999"),
            "口令不能进审计"
        );

        // 正确密码 → 一次性 token；响应只有 token 与 expires_in。
        let (status, value) = send_json(
            &f,
            "POST",
            "/api/files/reauth",
            Some(json!({ "password": "Admin-Pass-123", "scope": "write" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let token = value["token"]
            .as_str()
            .expect("成功必须回 token")
            .to_string();
        assert_eq!(token.len(), 64, "32 字节 hex");
        assert!(token.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(value["expires_in"], 60);
        assert_eq!(
            value.as_object().unwrap().len(),
            2,
            "响应不能夹带其它字段：{value}"
        );

        // token 可用于敏感写入；普通审计只写路径。
        let compose = compose_dir(&f.st);
        let target = compose.join("app.conf");
        let uri = "/api/files/write";
        let (status, value) = send_json_with(
            &f,
            "PUT",
            uri,
            Some(json!({ "path": target.display().to_string(), "content": "saved" })),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(fs::read_to_string(&target).unwrap(), "saved");
        assert!(!audit_text(&f.st).contains(&token), "token 不能进审计");

        // 一次性：同一 token 第二次 → reauth_failed，文件不变。
        let (status, value) = send_json_with(
            &f,
            "PUT",
            uri,
            Some(json!({ "path": target.display().to_string(), "content": "second" })),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_failed");
        assert_eq!(fs::read_to_string(&target).unwrap(), "saved");
    }

    #[tokio::test]
    async fn reauth_route_requires_a_known_scope_and_tokens_are_scope_bound() {
        let hash = zaobot_core::auth::hash_password("Admin-Pass-123").unwrap();
        let f = fixture_with_hash("ff-reauth-scope", &hash).await;

        // scope 缺失/空白/未知：400 reauth_required；不签发、不审计。
        // 密码本身是对的，拒绝只来自 scope，因此不该制造 reauth_failed 噪音。
        for body in [
            json!({ "password": "Admin-Pass-123" }),
            json!({ "password": "Admin-Pass-123", "scope": "" }),
            json!({ "password": "Admin-Pass-123", "scope": "   " }),
            json!({ "password": "Admin-Pass-123", "scope": "Write" }),
            json!({ "password": "Admin-Pass-123", "scope": "bogus" }),
        ] {
            let (status, value) = send_json(&f, "POST", "/api/files/reauth", Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
            assert_eq!(value["code"], "reauth_required", "{value}");
            assert!(value.get("token").is_none(), "无效 scope 不签发：{value}");
            assert!(f.st.file_reauth.is_empty(), "无效 scope 不进表：{value}");
            assert!(
                audit_rows(&f.st, "reauth_failed").is_empty(),
                "无效 scope 不审计：{value}"
            );
        }

        // 正确 scope 签发的 token 只认 write。
        let (status, value) = send_json(
            &f,
            "POST",
            "/api/files/reauth",
            Some(json!({ "password": "Admin-Pass-123", "scope": "write" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let token = value["token"].as_str().unwrap().to_string();

        // 跨操作：write token 不能用于 delete；失败即消费，目标不动，
        // 审计只写 files.delete，不含 token。
        let compose = compose_dir(&f.st);
        let target = compose.join("app.conf");
        fs::write(&target, "keep").unwrap();
        let delete_body = json!({
            "path": target.display().to_string(),
            "confirm": "app.conf",
        });
        let (status, value) = send_json_with(
            &f,
            "DELETE",
            "/api/files",
            Some(delete_body.clone()),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
        assert_eq!(value["code"], "reauth_failed");
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");
        assert!(f.st.file_reauth.is_empty(), "scope 不匹配也要取出即删");
        let rows = audit_rows(&f.st, "reauth_failed");
        assert_eq!(rows.last().unwrap().detail.as_deref(), Some("files.delete"));
        assert!(!audit_text(&f.st).contains(&token), "token 不能进审计");

        // 被跨操作消费掉的 token，连原 scope 也不能再用。
        let (status, value) = send_json_with(
            &f,
            "PUT",
            "/api/files/write",
            Some(json!({ "path": target.display().to_string(), "content": "x" })),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_failed");
        assert_eq!(fs::read_to_string(&target).unwrap(), "keep");

        // 正确 scope 才放行：换 delete token 后删除成功。
        let (status, value) = send_json(
            &f,
            "POST",
            "/api/files/reauth",
            Some(json!({ "password": "Admin-Pass-123", "scope": "delete" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        let token = value["token"].as_str().unwrap().to_string();
        let (status, value) = send_json_with(
            &f,
            "DELETE",
            "/api/files",
            Some(delete_body),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert!(!target.exists());
        assert_audit(&f.st, "file_delete", "app.conf");
    }

    #[tokio::test]
    async fn write_to_sensitive_path_without_token_is_400_and_writes_nothing() {
        let st = state("ff-reauth-write-missing");
        let compose = compose_dir(&st);
        let apps = st.cfg.data_dir.join("apps");
        fs::create_dir_all(&apps).unwrap();
        // compose 与 apps（应用实例 compose 根）同属敏感数据目录。
        for target in [compose.join("app.conf"), apps.join("site.yml")] {
            let err = write(
                State(st.clone()),
                auth_user(),
                client_ip(),
                no_headers(),
                Json(write_request(&target, "x", None)),
            )
            .await
            .unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST);
            assert_eq!(err.code, Some("reauth_required"));
            assert!(
                !target.exists(),
                "缺 token 时不能落盘：{}",
                target.display()
            );
        }
        assert!(
            audit_rows(&st, "reauth_failed").is_empty(),
            "缺头不是凭据失败，不写审计"
        );
    }

    #[tokio::test]
    async fn write_to_sensitive_path_with_token_succeeds_once() {
        let st = state("ff-reauth-write-ok");
        let compose = compose_dir(&st);
        let target = compose.join("app.conf");
        let token = issue_token(&st, 1, "session-a", "write");
        let Json(value) = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            headers_with(Some("session-a"), Some(&token)),
            Json(write_request(&target, "hello", None)),
        )
        .await
        .unwrap();
        assert_eq!(value["rev"].as_str().unwrap().len(), 64);
        assert_eq!(fs::read_to_string(&target).unwrap(), "hello");
        assert_audit(&st, "file_write", "app.conf");
        assert!(!audit_text(&st).contains(&token), "token 不能进审计");

        let err = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            headers_with(Some("session-a"), Some(&token)),
            Json(write_request(&target, "second", None)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, Some("reauth_failed"));
        assert_eq!(fs::read_to_string(&target).unwrap(), "hello");
    }

    #[tokio::test]
    async fn ordinary_write_ignores_the_reauth_header() {
        let st = state("ff-reauth-ordinary");
        let work = work_dir(&st);
        let target = work.join("plain.txt");
        let Json(_) = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            headers_with(None, Some("bogus-token")),
            Json(write_request(&target, "ok", None)),
        )
        .await
        .unwrap();
        assert_eq!(fs::read_to_string(&target).unwrap(), "ok");
    }

    #[tokio::test]
    async fn sensitive_mkdir_chmod_delete_and_rename_require_reauth() {
        let st = state("ff-reauth-ops");
        let compose = compose_dir(&st);
        let work = work_dir(&st);

        // mkdir
        let new_dir = compose.join("new-dir");
        let err = mkdir(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(MkdirRequest {
                path: new_dir.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(!new_dir.exists());

        // chmod
        let conf = compose.join("app.conf");
        fs::write(&conf, "x").unwrap();
        fs::set_permissions(&conf, fs::Permissions::from_mode(0o644)).unwrap();
        let err = chmod(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(ChmodRequest {
                path: conf.display().to_string(),
                mode: "0600".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert_eq!(fs::metadata(&conf).unwrap().mode() & 0o7777, 0o644);

        // delete
        let err = delete(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(DeleteRequest {
                path: conf.display().to_string(),
                confirm: "app.conf".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(conf.exists());

        // rename 的 from 敏感
        let moved = work.join("app.conf");
        let err = rename(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(RenameRequest {
                from: conf.display().to_string(),
                to: moved.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(conf.exists());
        assert!(!moved.exists());

        // rename 的 to 敏感
        let plain = work.join("plain.txt");
        fs::write(&plain, "p").unwrap();
        let dest = compose.join("plain.txt");
        let err = rename(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(RenameRequest {
                from: plain.display().to_string(),
                to: dest.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(plain.exists());
        assert!(!dest.exists());

        // 带 token 时 mkdir 生效（说明闸门只拦敏感目标）。
        let token = issue_token(&st, 1, "session-a", "mkdir");
        let _ = mkdir(
            State(st.clone()),
            auth_user(),
            client_ip(),
            headers_with(Some("session-a"), Some(&token)),
            Json(MkdirRequest {
                path: new_dir.display().to_string(),
            }),
        )
        .await
        .unwrap();
        assert!(new_dir.is_dir());
    }

    #[tokio::test]
    async fn copy_needs_reauth_only_for_a_sensitive_destination() {
        let st = state("ff-reauth-copy");
        let compose = compose_dir(&st);
        let work = work_dir(&st);

        let src = work.join("a.txt");
        fs::write(&src, "a").unwrap();
        let dest = compose.join("a.txt");
        let err = copy(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CopyRequest {
                from: src.display().to_string(),
                to: dest.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(!dest.exists());

        // 从敏感路径复制出去不改动敏感目标：不要求再认证。
        let secret = compose.join("secret.txt");
        fs::write(&secret, "s").unwrap();
        let out = work.join("copied.txt");
        let Json(value) = copy(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CopyRequest {
                from: secret.display().to_string(),
                to: out.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(value["bytes"], 1);
        assert_eq!(fs::read_to_string(&out).unwrap(), "s");
    }

    #[tokio::test]
    async fn upload_to_sensitive_path_without_token_reads_no_body_and_leaves_no_temp() {
        let st = state("ff-reauth-upload-missing");
        let compose = compose_dir(&st);
        let target = compose.join("payload.bin");
        let polled = Arc::new(AtomicBool::new(false));
        let flag = polled.clone();
        let chunks = stream::once(async move {
            flag.store(true, Ordering::SeqCst);
            Ok::<_, axum::Error>(Bytes::from_static(b"PAYLOAD"))
        });
        let err = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            no_headers(),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: None,
            },
            Body::from_stream(chunks),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, Some("reauth_required"));
        assert!(!polled.load(Ordering::SeqCst), "400 时一个字节都不能读");
        assert!(!target.exists(), "400 时不能落盘");
        assert!(
            leftovers(&compose).is_empty(),
            "400 时不能建临时文件（begin_upload 之前校验）"
        );
        assert!(audit_rows(&st, "reauth_failed").is_empty());
    }

    #[tokio::test]
    async fn upload_with_a_wrong_scope_token_is_400_reads_no_body_and_leaves_no_temp() {
        let st = state("ff-reauth-upload-scope");
        let compose = compose_dir(&st);
        let target = compose.join("payload.bin");
        let polled = Arc::new(AtomicBool::new(false));
        let flag = polled.clone();
        let chunks = stream::once(async move {
            flag.store(true, Ordering::SeqCst);
            Ok::<_, axum::Error>(Bytes::from_static(b"PAYLOAD"))
        });
        // write token 拿去上传：scope 不匹配，必须在读 body/建临时文件之前拒绝。
        let token = issue_token(&st, 1, "session-a", "write");
        let err = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            headers_with(Some("session-a"), Some(&token)),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: None,
            },
            Body::from_stream(chunks),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, Some("reauth_failed"));
        assert!(
            !polled.load(Ordering::SeqCst),
            "scope 不匹配时一个字节都不能读"
        );
        assert!(!target.exists(), "400 时不能落盘");
        assert!(leftovers(&compose).is_empty(), "400 时不能建临时文件");
        assert!(st.file_reauth.is_empty(), "scope 不匹配也要取出即删");
        let rows = audit_rows(&st, "reauth_failed");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].detail.as_deref(), Some("files.upload"));
        assert!(!audit_text(&st).contains(&token), "审计不含 token");
    }

    #[tokio::test]
    async fn upload_with_a_bad_token_is_400_audits_scope_and_writes_nothing() {
        let st = state("ff-reauth-upload-bad");
        let compose = compose_dir(&st);
        let target = compose.join("payload.bin");
        let polled = Arc::new(AtomicBool::new(false));
        let flag = polled.clone();
        let chunks = stream::once(async move {
            flag.store(true, Ordering::SeqCst);
            Ok::<_, axum::Error>(Bytes::from_static(b"PAYLOAD"))
        });
        let bogus = "f".repeat(64);
        let err = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            headers_with(Some("session-a"), Some(&bogus)),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: None,
            },
            Body::from_stream(chunks),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, Some("reauth_failed"));
        assert!(!polled.load(Ordering::SeqCst), "凭据失败时也不能读 body");
        assert!(!target.exists());
        assert!(leftovers(&compose).is_empty());
        let rows = audit_rows(&st, "reauth_failed");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].detail.as_deref(), Some("files.upload"));
        assert!(!audit_text(&st).contains(&bogus), "审计不含 token");
    }

    #[tokio::test]
    async fn upload_with_a_valid_token_succeeds_and_consumes_it() {
        let st = state("ff-reauth-upload-ok");
        let compose = compose_dir(&st);
        let target = compose.join("payload.bin");
        let token = issue_token(&st, 1, "session-a", "upload");
        let Json(value) = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            headers_with(Some("session-a"), Some(&token)),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: None,
            },
            Body::from(b"1234567890".to_vec()),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(value["bytes"], 10);
        assert_eq!(fs::read(&target).unwrap(), b"1234567890");
        assert!(leftovers(&compose).is_empty());
        assert_audit(&st, "file_upload", "payload.bin");
        assert!(!audit_text(&st).contains(&token));

        let err = upload_with_limit(
            st.clone(),
            identity(),
            "127.0.0.1".into(),
            headers_with(Some("session-a"), Some(&token)),
            UploadQuery {
                path: target.display().to_string(),
                overwrite: Some("1".into()),
            },
            Body::from(b"second".to_vec()),
            UPLOAD_MAX_BYTES,
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_failed"));
        assert_eq!(fs::read(&target).unwrap(), b"1234567890");
    }

    #[tokio::test]
    async fn compress_and_extract_to_sensitive_destination_require_reauth() {
        let st = state("ff-reauth-archive");
        let compose = compose_dir(&st);
        let work = work_dir(&st);
        let src = work.join("tree");
        fs::create_dir(&src).unwrap();
        fs::write(src.join("a.txt"), "hello").unwrap();
        let dest = compose.join("tree.tar.gz");

        let err = compress(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: dest.display().to_string(),
                format: "tar.gz".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(!dest.exists());

        let restored = compose.join("restored");
        let err = extract(
            State(st.clone()),
            auth_user(),
            client_ip(),
            no_headers(),
            Json(ExtractRequest {
                archive: dest.display().to_string(),
                dest: restored.display().to_string(),
                overwrite: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, Some("reauth_required"));
        assert!(!restored.exists());

        // 带 token 的压缩真跑；没装 tar 就与既有测试同样跳过。
        let token = issue_token(&st, 1, "session-a", "compress");
        let outcome = compress(
            State(st.clone()),
            auth_user(),
            client_ip(),
            headers_with(Some("session-a"), Some(&token)),
            Json(CompressRequest {
                sources: vec![src.display().to_string()],
                dest: dest.display().to_string(),
                format: "tar.gz".into(),
            }),
        )
        .await;
        match outcome {
            Ok(_) => assert!(dest.is_file()),
            Err(err) if err.status == StatusCode::SERVICE_UNAVAILABLE => {
                eprintln!("跳过：构建机没有 tar");
            }
            Err(err) => panic!("压缩失败：{} {}", err.status, err.message),
        }
    }

    #[tokio::test]
    async fn reauth_token_expires_after_sixty_seconds() {
        let t = Arc::new(AtomicI64::new(1_000_000));
        let clock = {
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        };
        let mut st = state("ff-reauth-ttl");
        st.file_reauth = Arc::new(crate::state::FileReauthStore::with_clock(clock));
        let compose = compose_dir(&st);
        let target = compose.join("app.conf");
        let token = issue_token(&st, 1, "session-a", "write");
        t.fetch_add(crate::state::FILE_REAUTH_TTL_SECS + 1, Ordering::SeqCst);

        let err = write(
            State(st.clone()),
            auth_user(),
            client_ip(),
            headers_with(Some("session-a"), Some(&token)),
            Json(write_request(&target, "x", None)),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.code, Some("reauth_failed"));
        assert!(!target.exists());
        let rows = audit_rows(&st, "reauth_failed");
        assert_eq!(rows.first().unwrap().detail.as_deref(), Some("files.write"));
        assert!(!audit_text(&st).contains(&token));
    }

    #[tokio::test]
    async fn reauth_token_is_bound_to_the_login_session_and_user() {
        let f = fixture("ff-reauth-binding").await;
        let compose = compose_dir(&f.st);
        let target = compose.join("app.conf");
        let body = json!({ "path": target.display().to_string(), "content": "x" });
        let uri = "/api/files/write";

        // 同一用户的另一个会话不能复用凭据。
        let other_token = zaobot_core::auth::generate_token();
        let other_cookie = format!("{}={other_token}", crate::auth::COOKIE_NAME);
        f.st.db
            .create_session(
                1,
                &zaobot_core::auth::hash_token(&other_token),
                3600,
                Some("127.0.0.1"),
                None,
            )
            .unwrap();
        let session_bound = f.st.file_reauth.issue(1, &f.session_hash, "write");
        let (status, value) = send_json_as(
            &f,
            &other_cookie,
            "PUT",
            uri,
            Some(body.clone()),
            &[(REAUTH_HEADER, session_bound.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_failed");
        assert!(!target.exists());

        // 跨用户：会话绑定对上，但 user_id 不是签发者。
        let bob =
            f.st.db
                .create_user("bob", "unused-password-hash", false)
                .unwrap();
        let bob_token = zaobot_core::auth::generate_token();
        f.st.db
            .create_session(
                bob,
                &zaobot_core::auth::hash_token(&bob_token),
                3600,
                Some("127.0.0.1"),
                None,
            )
            .unwrap();
        let bob_cookie = format!("{}={bob_token}", crate::auth::COOKIE_NAME);
        let cross_user =
            f.st.file_reauth
                .issue(1, &zaobot_core::auth::hash_token(&bob_token), "write");
        let (status, value) = send_json_as(
            &f,
            &bob_cookie,
            "PUT",
            uri,
            Some(body.clone()),
            &[(REAUTH_HEADER, cross_user.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_failed");
        assert!(!target.exists());

        // 两次失败都只写 scope，不含 token。
        let rows = audit_rows(&f.st, "reauth_failed");
        assert_eq!(rows.len(), 2);
        for row in &rows {
            assert_eq!(row.detail.as_deref(), Some("files.write"));
        }
        let text = audit_text(&f.st);
        assert!(!text.contains(&session_bound));
        assert!(!text.contains(&cross_user));
    }

    // ---------------- 历史版本（M15-09） ----------------

    fn backup_read_uri(path: &Path, name: &str) -> String {
        format!(
            "/api/files/backups/read?path={}&name={}",
            enc(&path.display().to_string()),
            enc(name)
        )
    }

    #[tokio::test]
    async fn backup_list_and_preview_return_history_without_auditing() {
        let (f, host) = fixture_with_host_root("ff-backups-list", "host-history").await;
        let target = host.join("nginx.conf");
        let name = make_backup(&f.st, &target, "v1\n", "v2\n");

        let (status, body) = send_json(&f, "GET", &url("/api/files/backups", &target), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body["path"],
            json!(target.canonicalize().unwrap().to_string_lossy())
        );
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{body}");
        assert_eq!(items[0]["name"], json!(name));
        assert_eq!(items[0]["bytes"], 3);
        assert!(items[0]["mtime"].as_i64().unwrap() > 0);

        let (status, text) = send_json(&f, "GET", &backup_read_uri(&target, &name), None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(text["content"], "v1\n");
        assert_eq!(text["size"], 3);
        assert_eq!(text["access"], "host_config");
        assert_eq!(text["mode"], 0o600, "预览的是备份文件本身（0600）");
        assert_eq!(text["rev"].as_str().unwrap().len(), 64);

        // 从没保存过的路径：空历史，不是错误。
        let fresh = host.join("fresh.conf");
        fs::write(&fresh, "x").unwrap();
        let (status, body) = send_json(&f, "GET", &url("/api/files/backups", &fresh), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"], json!([]));
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn backup_routes_map_forbidden_missing_and_bad_names() {
        let f = fixture("ff-backups-errors").await;
        let secret = f.st.cfg.data_dir.join("master.key");
        fs::write(&secret, "TOP-SECRET-MASTER-KEY").unwrap();
        let (status, body) = send_json(&f, "GET", &url("/api/files/backups", &secret), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], FORBIDDEN_MESSAGE);
        assert!(!body.to_string().contains("TOP-SECRET"), "{body}");

        let missing = f.work.join("no-such-dir/x.conf");
        let (status, _) = send_json(&f, "GET", &url("/api/files/backups", &missing), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let file = f.work.join("a.conf");
        fs::write(&file, "x").unwrap();
        // 空 name 是参数形态问题 → 400。
        let uri = format!(
            "/api/files/backups/read?path={}&name=",
            enc(&file.display().to_string())
        );
        let (status, body) = send_json(&f, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // 穿越 / 不属于该路径的名字 → 404（不区分「格式错」与「不存在」）。
        for bad in ["..", "../../master.key", "%2Fetc%2Fpasswd-20260101-000000"] {
            let (status, _) = send_json(&f, "GET", &backup_read_uri(&file, bad), None).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "name={bad}");
        }
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn backup_preview_maps_oversize_and_non_text_backups() {
        let (f, host) = fixture_with_host_root("ff-backups-limits", "host-limits").await;
        let target = host.join("app.conf");
        let name = make_backup(&f.st, &target, "v1\n", "v2\n");
        let backup_path = f.st.files.backup_dir().join(&name);

        fs::write(&backup_path, vec![b'a'; MAX_TEXT_BYTES as usize + 1]).unwrap();
        let (status, body) = send_json(&f, "GET", &backup_read_uri(&target, &name), None).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
        assert!(body["error"].as_str().unwrap().contains("过大"), "{body}");

        fs::write(&backup_path, [0xC4u8, 0xE3, 0xBA, 0xC3]).unwrap();
        let (status, body) = send_json(&f, "GET", &backup_read_uri(&target, &name), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("UTF-8"), "{body}");

        fs::write(&backup_path, b"abc\0def").unwrap();
        let (status, body) = send_json(&f, "GET", &backup_read_uri(&target, &name), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body["error"].as_str().unwrap().contains("二进制"), "{body}");
    }

    #[tokio::test]
    async fn restoring_a_free_path_needs_no_token_and_audits_path_and_name() {
        let st = state("ff-restore-free");
        let host = st.cfg.data_dir.join("was-host");
        fs::create_dir_all(&host).unwrap();
        let host = host.canonicalize().unwrap();
        let files = zaobot_files::FileSystem::new(st.cfg.data_dir.clone(), vec![host.clone()])
            .unwrap()
            .with_runner(st.runner.clone());
        let st = st.with_files(Arc::new(files));
        let target = host.join("nginx.conf");
        let name = make_backup(&st, &target, "v1\n", "v2\n");

        // 宿主根从策略里拿掉后，这个目标就是普通路径：恢复不该要 token。
        let free = zaobot_files::FileSystem::new(st.cfg.data_dir.clone(), vec![])
            .unwrap()
            .with_runner(st.runner.clone());
        let f = fixture_from_state(st.with_files(Arc::new(free))).await;

        let (status, body) = send_json(
            &f,
            "POST",
            "/api/files/restore",
            Some(json!({
                "path": target.display().to_string(),
                "name": name,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["bytes"], 3);
        assert!(body["backup"].is_null(), "免费路径恢复不先备份");
        assert_eq!(fs::read_to_string(&target).unwrap(), "v1\n");

        let rows = audit_rows(&f.st, "file_restore");
        assert_eq!(rows.len(), 1);
        let detail = rows[0].detail.as_deref().unwrap();
        assert!(detail.contains("nginx.conf"), "{detail}");
        assert!(detail.contains(&name), "{detail}");
        assert!(!detail.contains("v1"), "审计不含内容：{detail}");
        assert!(!audit_text(&f.st).contains("v1\n"), "审计含内容");
    }

    #[tokio::test]
    async fn restoring_sensitive_host_config_requires_a_token_and_saves_the_current_file() {
        let st = state("ff-restore-host");
        let compose = compose_dir(&st);
        // 既在宿主配置根（HostConfig，恢复前备份），又在敏感清单
        // （<data_dir>/compose，需要再认证）。
        let files = zaobot_files::FileSystem::new(st.cfg.data_dir.clone(), vec![compose.clone()])
            .unwrap()
            .with_runner(st.runner.clone());
        let st = st.with_files(Arc::new(files));
        let target = compose.join("nginx.conf");
        let name = make_backup(&st, &target, "v1\n", "v2\n");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        let f = fixture_from_state(st).await;

        let body = json!({ "path": target.display().to_string(), "name": name });
        let (status, value) = send_json(&f, "POST", "/api/files/restore", Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_required");
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "v2\n",
            "缺 token 不写"
        );
        assert!(
            audit_rows(&f.st, "file_restore").is_empty(),
            "缺 token 不写成功审计"
        );

        let token = fixture_reauth(&f, "restore");
        let (status, value) = send_json_with(
            &f,
            "POST",
            "/api/files/restore",
            Some(body.clone()),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["bytes"], 3);
        let saved = value["backup"]
            .as_str()
            .expect("HostConfig 恢复前必须备份当前文件");
        assert_eq!(fs::read_to_string(saved).unwrap(), "v2\n");
        assert_eq!(fs::read_to_string(&target).unwrap(), "v1\n");
        assert_eq!(
            fs::metadata(&target).unwrap().mode() & 0o7777,
            0o640,
            "恢复保留目标 mode"
        );
        let rows = audit_rows(&f.st, "file_restore");
        assert_eq!(rows.len(), 1);
        let detail = rows[0].detail.as_deref().unwrap();
        assert!(detail.contains("nginx.conf"), "{detail}");
        assert!(detail.contains(&name), "{detail}");
        assert!(!audit_text(&f.st).contains(&token), "token 不进审计");

        // 一次性：同一 token 第二次 → reauth_failed，目标不变。
        let (status, value) = send_json_with(
            &f,
            "POST",
            "/api/files/restore",
            Some(body),
            &[(REAUTH_HEADER, token.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(value["code"], "reauth_failed");
        assert_eq!(fs::read_to_string(&target).unwrap(), "v1\n");
        assert_eq!(audit_rows(&f.st, "file_restore").len(), 1);
    }

    #[tokio::test]
    async fn restoring_a_forbidden_or_bad_target_writes_nothing() {
        let (f, host) = fixture_with_host_root("ff-restore-refused", "host-refused").await;
        let secret = f.st.cfg.data_dir.join("master.key");
        fs::write(&secret, "keep").unwrap();
        let (status, body) = send_json(
            &f,
            "POST",
            "/api/files/restore",
            Some(json!({
                "path": secret.display().to_string(),
                "name": "anything",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"], FORBIDDEN_MESSAGE);
        assert_eq!(fs::read_to_string(&secret).unwrap(), "keep");

        let file = f.work.join("a.conf");
        fs::write(&file, "x").unwrap();
        // 穿越名 → 404；空 name → 400；两者都不写。
        for (name, expected) in [
            ("../../master.key", StatusCode::NOT_FOUND),
            ("", StatusCode::BAD_REQUEST),
        ] {
            let (status, body) = send_json(
                &f,
                "POST",
                "/api/files/restore",
                Some(json!({
                    "path": file.display().to_string(),
                    "name": name,
                })),
            )
            .await;
            assert_eq!(status, expected, "name={name} {body}");
        }
        assert_eq!(fs::read_to_string(&file).unwrap(), "x");
        assert!(audit_rows(&f.st, "file_restore").is_empty());

        // 不属于该路径的合法名字（另一个目标的备份）→ 404，目标不变。
        let mine = host.join("a.conf");
        let theirs = host.join("b.conf");
        let other_name = make_backup(&f.st, &theirs, "b1", "b2");
        let (status, _) = send_json(
            &f,
            "POST",
            "/api/files/restore",
            Some(json!({
                "path": mine.display().to_string(),
                "name": other_name,
            })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(!mine.exists(), "错配的备份名不能创建目标");
        assert_eq!(fs::read_to_string(&theirs).unwrap(), "b2");
        assert!(audit_rows(&f.st, "file_restore").is_empty());
    }

    // ---------------- 映射与工程约束 ----------------

    #[test]
    fn file_errors_map_to_documented_status_codes() {
        let cases = [
            (
                FileError::Forbidden("该路径受面板保护".into()),
                StatusCode::FORBIDDEN,
            ),
            (FileError::NotFound("/nope".into()), StatusCode::NOT_FOUND),
            (
                FileError::Conflict {
                    path: "/a".into(),
                    current: None,
                },
                StatusCode::CONFLICT,
            ),
            (
                FileError::TooLarge { size: 3, max: 2 },
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (FileError::Binary("二进制".into()), StatusCode::BAD_REQUEST),
            (
                FileError::BadEncoding("不是 UTF-8".into()),
                StatusCode::BAD_REQUEST,
            ),
            (
                FileError::Command {
                    code: 2,
                    stderr: String::new(),
                },
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                FileError::Io("磁盘失败".into()),
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            (
                FileError::Unavailable("未安装 unzip".into()),
                StatusCode::SERVICE_UNAVAILABLE,
            ),
            (FileError::Secret("凭据".into()), StatusCode::FORBIDDEN),
        ];
        for (err, status) in cases {
            assert_eq!(FilesError::from(err).status, status);
        }

        let conflict = FilesError::from(FileError::Conflict {
            path: "/a".into(),
            current: Some("current".into()),
        });
        assert_eq!(conflict.status, StatusCode::CONFLICT);
        assert_eq!(conflict.current, Some(json!("current")));
    }

    #[test]
    fn range_parser_is_single_range_only() {
        assert!(matches!(parse_range(None, 100), ByteRange::Full));
        assert!(matches!(
            parse_range(Some("bytes=0-9"), 100),
            ByteRange::Partial { start: 0, end: 9 }
        ));
        assert!(matches!(
            parse_range(Some("bytes=100-"), 200),
            ByteRange::Partial {
                start: 100,
                end: 199
            }
        ));
        assert!(matches!(
            parse_range(Some("bytes=0-1,3-4"), 100),
            ByteRange::Full
        ));
        assert!(matches!(
            parse_range(Some("bytes=-5"), 100),
            ByteRange::Full
        ));
        assert!(matches!(
            parse_range(Some("items=0-1"), 100),
            ByteRange::Full
        ));
        assert!(matches!(
            parse_range(Some("bytes=200-"), 100),
            ByteRange::Unsatisfiable
        ));
        assert!(matches!(
            parse_range(Some("bytes=0-0"), 0),
            ByteRange::Unsatisfiable
        ));
    }

    #[test]
    fn filesystem_is_send_and_sync_for_spawn_blocking() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<zaobot_files::FileSystem>();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_reads_use_the_blocking_pool_without_failing() {
        let st = Arc::new(state("ff-concurrent"));
        let work = work_dir(&st);
        let mut paths = Vec::new();
        for i in 0..12 {
            let file = work.join(format!("f{i}.txt"));
            fs::write(&file, format!("file-{i}")).unwrap();
            paths.push(file);
        }
        let mut tasks = Vec::new();
        for (i, file) in paths.into_iter().enumerate() {
            let st = st.clone();
            tasks.push(tokio::spawn(async move {
                let Json(value) = read(
                    State((*st).clone()),
                    auth_user(),
                    Query(PathQuery {
                        path: file.display().to_string(),
                    }),
                )
                .await
                .unwrap();
                assert_eq!(value["content"], format!("file-{i}"));
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
    }

    // ---------------- 用量与名称搜索 ----------------

    #[tokio::test]
    async fn usage_reports_files_directories_and_does_not_audit() {
        let f = fixture("ff-usage").await;
        let file = f.work.join("a.bin");
        fs::write(&file, vec![b'x'; 123]).unwrap();

        let (status, body) = send_json(&f, "GET", &url("/api/files/usage", &file), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "file");
        assert_eq!(body["bytes"], 123);
        assert_eq!(body["files"], 1);
        assert_eq!(body["dirs"], 0);
        assert_eq!(body["errors"], 0);
        assert!(!body["truncated"].as_bool().unwrap());
        assert_eq!(
            body["path"].as_str().unwrap(),
            file.canonicalize().unwrap().display().to_string()
        );

        fs::create_dir_all(f.work.join("sub")).unwrap();
        fs::write(f.work.join("b.txt"), vec![b'b'; 7]).unwrap();
        fs::write(f.work.join("sub/c.txt"), vec![b'c'; 5]).unwrap();
        let (status, body) = send_json(&f, "GET", &url("/api/files/usage", &f.work), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["kind"], "dir");
        assert_eq!(body["bytes"], 123 + 7 + 5);
        assert_eq!(body["files"], 3);
        assert_eq!(body["dirs"], 1);
        assert!(!body["truncated"].as_bool().unwrap());
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn usage_does_not_count_forbidden_entries() {
        let f = fixture("ff-usage-forbidden").await;
        let data = f.st.cfg.data_dir.clone();
        fs::create_dir_all(data.join("tls")).unwrap();
        fs::write(f.work.join("normal.bin"), vec![b'n'; 10]).unwrap();
        let (status, base) = send_json(&f, "GET", &url("/api/files/usage", &data), None).await;
        assert_eq!(status, StatusCode::OK);

        fs::write(data.join("master.key"), vec![b's'; 5000]).unwrap();
        fs::write(data.join("zaobot.db"), vec![b'd'; 4000]).unwrap();
        fs::write(data.join("tls/selfsigned.key"), vec![b'k'; 6000]).unwrap();
        let (status, after) = send_json(&f, "GET", &url("/api/files/usage", &data), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(after["bytes"], base["bytes"], "禁区内容不能计入字节");
        assert_eq!(after["files"], base["files"]);
        assert_eq!(after["dirs"], base["dirs"]);
        assert!(!after.to_string().contains("master.key"));

        let (status, body) = send_json(
            &f,
            "GET",
            &url("/api/files/usage", &data.join("master.key")),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "该路径受面板保护");
        assert!(!body.to_string().contains("5000"));
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn search_matches_names_case_insensitively_and_returns_metadata() {
        let f = fixture("ff-search").await;
        fs::create_dir_all(f.work.join("sub/deep")).unwrap();
        fs::write(f.work.join("Alpha.TXT"), b"hello").unwrap();
        fs::write(f.work.join("sub/beta-alpha.log"), b"x").unwrap();
        fs::write(f.work.join("sub/deep/gamma.txt"), b"y").unwrap();
        // 内容里有 alpha，但文件名不含——不能命中（不读内容）。
        fs::write(f.work.join("note.md"), b"alpha").unwrap();
        fs::set_permissions(f.work.join("Alpha.TXT"), fs::Permissions::from_mode(0o640)).unwrap();

        let uri = format!(
            "/api/files/search?path={}&q={}",
            enc(&f.work.display().to_string()),
            enc("ALPHA")
        );
        let (status, body) = send_json(&f, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["root"].as_str().unwrap(), f.work.display().to_string());
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let mut names: Vec<&str> = items
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, vec!["Alpha.TXT", "beta-alpha.log"]);
        assert!(!body["truncated"].as_bool().unwrap());
        assert!(body["scanned"].as_u64().unwrap() >= 5);
        assert_eq!(body["errors"], 0);

        let alpha = items
            .iter()
            .find(|item| item["name"] == "Alpha.TXT")
            .unwrap();
        assert_eq!(alpha["kind"], "file");
        assert_eq!(alpha["size"], 5);
        assert_eq!(alpha["mode"], 0o640);
        assert!(
            alpha["path"]
                .as_str()
                .unwrap()
                .starts_with(&f.work.display().to_string())
        );
        assert!(alpha["mtime"].is_i64());
        assert!(alpha["uid"].is_u64() || alpha["uid"].is_i64());
        assert!(alpha["gid"].is_u64() || alpha["gid"].is_i64());

        // limit 生效：两条命中时 limit=1 必须标记截断。
        let (status, body) = send_json(&f, "GET", &format!("{uri}&limit=1"), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"].as_array().unwrap().len(), 1);
        assert!(body["truncated"].as_bool().unwrap());
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn search_rejects_blank_and_oversized_queries_and_bad_limits() {
        let f = fixture("ff-search-bad").await;
        fs::write(f.work.join("a.txt"), b"x").unwrap();
        let base = format!(
            "/api/files/search?path={}",
            enc(&f.work.display().to_string())
        );

        let (status, body) = send_json(&f, "GET", &base, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(body["error"].as_str().unwrap().contains('q'));

        let (status, _) = send_json(&f, "GET", &format!("{base}&q=%20%20"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let long = "a".repeat(201);
        let (status, _) = send_json(&f, "GET", &format!("{base}&q={long}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "q 超过 200 字节应当 400");

        for bad in ["0", "501", "abc"] {
            let (status, _) = send_json(&f, "GET", &format!("{base}&q=a&limit={bad}"), None).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "limit={bad} 应当 400");
        }

        // 空 limit = 缺省 100；q 大小写不敏感。
        let (status, body) = send_json(&f, "GET", &format!("{base}&q=A&limit="), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["items"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn search_and_usage_reject_missing_non_dirs_and_forbidden_roots() {
        let f = fixture("ff-search-root").await;
        let file = f.work.join("plain.txt");
        fs::write(&file, b"x").unwrap();

        let uri = format!(
            "/api/files/search?path={}&q=x",
            enc(&file.display().to_string())
        );
        let (status, _) = send_json(&f, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "文件不是可搜索目录");

        let missing = f.work.join("gone");
        let uri = format!(
            "/api/files/search?path={}&q=x",
            enc(&missing.display().to_string())
        );
        let (status, _) = send_json(&f, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = send_json(&f, "GET", &url("/api/files/usage", &missing), None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let secret = f.st.cfg.data_dir.join("master.key");
        fs::write(&secret, b"TOP-SECRET").unwrap();
        let (status, body) = send_json(&f, "GET", &url("/api/files/usage", &secret), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"], "该路径受面板保护");
        assert!(!body.to_string().contains("TOP-SECRET"));

        let uri = format!(
            "/api/files/search?path={}&q=master",
            enc(&secret.display().to_string())
        );
        let (status, body) = send_json(&f, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(!body.to_string().contains("TOP-SECRET"));
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn search_never_returns_forbidden_names() {
        let f = fixture("ff-search-forbidden").await;
        let data = f.st.cfg.data_dir.clone();
        fs::write(data.join("master.key"), b"secret").unwrap();
        fs::write(data.join("zaobot.db"), b"db").unwrap();
        fs::write(f.work.join("master-plan.txt"), b"ok").unwrap();

        let uri = format!(
            "/api/files/search?path={}&q=master",
            enc(&data.display().to_string())
        );
        let (status, body) = send_json(&f, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"master-plan.txt"), "{names:?}");
        assert!(!names.contains(&"master.key"), "{names:?}");
        assert!(!body.to_string().contains("master.key"));
    }

    #[tokio::test]
    async fn usage_and_search_require_login() {
        let f = fixture("ff-usage-auth").await;
        for endpoint in ["usage", "search"] {
            let req = Request::builder()
                .uri(format!(
                    "/api/files/{endpoint}?path={}&q=x",
                    enc(&f.work.display().to_string())
                ))
                .body(Body::empty())
                .unwrap();
            let (status, _, _) = send_raw(&f, req).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{endpoint} 未登录应当 401"
            );
        }
    }

    // ---------------- 格式化 ----------------

    /// 换掉 `state.runner`（不是 files 的 runner）：格式化 handler 只走它。
    fn state_with_format_runner(name: &str, runner: Arc<MockRunner>) -> AppState {
        let dyn_runner: Arc<dyn CommandRunner> = runner;
        state(name).with_runner(dyn_runner)
    }

    #[tokio::test]
    async fn format_json_pretty_success() {
        let f = fixture("ff-format-json").await;
        let path = f.work.join("data.json");
        let (status, body) = send_json(
            &f,
            "POST",
            "/api/files/format",
            Some(json!({
                "path": path.display().to_string(),
                "content": "{\"b\":1,\"a\":[1,2]}",
                "language": "json",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["formatter"], "serde_json");
        assert_eq!(body["changed"], true);
        let content = body["content"].as_str().unwrap();
        assert!(content.contains("\"a\": ["), "{content}");
        assert!(content.contains("\n  \"a\""), "{content}");
        assert!(content.ends_with('\n'), "{content}");
        // 只读：不落盘、不写审计。
        assert!(!path.exists());
        assert_no_file_audit(&f.st);
    }

    #[tokio::test]
    async fn format_unknown_language_is_400() {
        let f = fixture("ff-format-unknown").await;
        let (status, body) = send_json(
            &f,
            "POST",
            "/api/files/format",
            Some(json!({
                "path": f.work.join("x.txt").display().to_string(),
                "content": "hello",
                "language": "brainfuck",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("不支持"), "{error}");
    }

    #[tokio::test]
    async fn format_missing_formatter_is_501() {
        // 空 MockRunner：rustfmt 没有桩，resolve 返回 Unavailable。
        let runner = Arc::new(MockRunner::new());
        let st = state_with_format_runner("ff-format-missing", runner);
        let f = fixture_from_state(st).await;
        let (status, body) = send_json(
            &f,
            "POST",
            "/api/files/format",
            Some(json!({
                "path": f.work.join("main.rs").display().to_string(),
                "content": "fn main(){}\n",
                "language": "rust",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("rustfmt"), "{error}");
        assert!(body["hint"].is_string(), "{body}");
    }

    #[tokio::test]
    async fn format_rust_uses_fixed_argv_and_stdin() {
        let runner = Arc::new(MockRunner::new().stub_ok("rustfmt", "fn main() {}\n"));
        let st = state_with_format_runner("ff-format-rust", runner.clone());
        let f = fixture_from_state(st).await;
        let path = f.work.join("main.rs");
        let source = "fn main(){}\n";
        let (status, body) = send_json(
            &f,
            "POST",
            "/api/files/format",
            Some(json!({
                "path": path.display().to_string(),
                "content": source,
                "language": "rust",
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["content"], "fn main() {}\n");
        assert_eq!(body["formatter"], "rustfmt");
        assert_eq!(body["changed"], true);
        assert!(!path.exists(), "格式化不得写文件");

        let specs = runner.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].program, "rustfmt");
        assert_eq!(specs[0].args, vec!["--edition", "2024", "--emit", "stdout"]);
        assert_eq!(specs[0].stdin.as_deref(), Some(source.as_bytes()));
    }
}
