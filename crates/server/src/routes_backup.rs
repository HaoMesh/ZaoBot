//! 面板整体备份管理（Web 侧）。
//!
//! 与 CLI `zaobot backup` 共用 `zaobot-backup` 的归档格式与 ZAOBOTENC 加密：
//!
//! ```text
//! GET    /api/backups                         → { dir, data_dir, items, truncated }
//! POST   /api/backups                         → 创建加密备份（需当前密码）
//! POST   /api/backups/{file}/verify           → 只读校验（当前密码 + 口令；解包到临时目录）
//! POST   /api/backups/{file}/download         → 当前密码换一次性下载票据
//! GET    /api/backups/{file}/download?ticket= → 流式下载
//! DELETE /api/backups/{file}                  → 删除（需当前密码 + confirm=文件名）
//! ```
//!
//! **恢复不在这里做。** 恢复会整体替换数据目录，必须面板停止后由
//! `zaobot restore` 执行；Web 只能校验归档并给出离线恢复命令。
//!
//! 备份文件固定放在数据目录的同级 `<data_dir-name>-backups/`，权限 0700；
//! 文件名由服务端生成，接口不接受任意路径。归档内含 `master.key`，等价于
//! 全部凭证，所以创建/校验/下载/删除都要求当前密码，下载票据一次性且 60 秒过期。

use crate::auth::{AuthUser, COOKIE_NAME, ClientIp, read_cookie, require_reauth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io;
use std::path::{Path as StdPath, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::io::AsyncReadExt;
use zaobot_backup::backup;
use zaobot_backup::backup_crypto::{ArchiveKind, Passphrase, detect_archive};
use zaobot_core::auth::generate_token;

const FILE_PREFIX: &str = "zaobot-backup-";
const FILE_SUFFIX: &str = ".zaobotbackup";
const LIST_LIMIT: usize = 500;
const BACKUP_BUSY: &str = "已有备份或校验任务在进行，请稍后再试";

#[derive(Debug, Clone)]
struct BackupItem {
    file: String,
    bytes: u64,
    modified_at: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReq {
    /// 当前账号密码；只用于这次再认证，不落盘、不进审计。
    pub password: String,
    /// 备份口令；运行期只在本请求内存中存在。
    pub passphrase: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyReq {
    /// 备份口令，至少 8 字节。
    pub passphrase: String,
    /// 当前账号密码。校验会解密归档并解包，和创建一样要求再认证。
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DownloadReq {
    pub password: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct TicketQuery {
    pub ticket: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteReq {
    pub password: String,
    pub confirm: String,
}

/// `<data_dir>` 的同级 `<name>-backups/`。只计算路径，不创建、不检查。
pub(crate) fn managed_backup_dir(data_dir: &StdPath) -> Result<PathBuf, String> {
    let data = fs::canonicalize(data_dir)
        .map_err(|e| format!("数据目录不可访问：{}：{e}", data_dir.display()))?;
    let parent = data
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| "数据目录不能是文件系统根目录".to_string())?;
    let name = data
        .file_name()
        .ok_or_else(|| "数据目录没有合法名称".to_string())?;
    let mut dir_name = name.to_os_string();
    dir_name.push("-backups");
    Ok(parent.join(dir_name))
}

/// 只读摘要：归档数量与最新修改时间（unix 秒）。目录不存在返回 (0, None)。
/// 供总览“需要处理”使用，**不创建目录**。
pub(crate) fn backup_summary(data_dir: &StdPath) -> Option<(usize, Option<i64>)> {
    let dir = managed_backup_dir(data_dir).ok()?;
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => {}
        Ok(_) | Err(_) => return Some((0, None)),
    }
    let mut count = 0usize;
    let mut latest: Option<i64> = None;
    for entry in fs::read_dir(&dir).ok()?.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if checked_file(&name).is_err() {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        count += 1;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        if let Some(modified) = modified
            && latest.is_none_or(|old| modified > old)
        {
            latest = Some(modified);
        }
    }
    Some((count, latest))
}

/// `<data_dir>` 的同级 `<name>-backups/`，0700，拒绝软链。
fn ensure_backup_dir(data_dir: &StdPath) -> Result<PathBuf, String> {
    let dir = managed_backup_dir(data_dir)?;
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "备份目录不是普通目录：{}。请移除它或改为真正的目录",
                    dir.display()
                ));
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder
                .create(&dir)
                .map_err(|e| format!("无法创建备份目录 {}：{e}", dir.display()))?;
        }
        Err(e) => return Err(format!("无法检查备份目录 {}：{e}", dir.display())),
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("无法收紧备份目录权限 {}：{e}", dir.display()))?;
    }
    Ok(dir)
}

fn checked_file(raw: &str) -> Result<String, String> {
    if raw.len() > 255
        || !raw.starts_with(FILE_PREFIX)
        || !raw.ends_with(FILE_SUFFIX)
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('\0')
    {
        return Err("备份文件名不合法".into());
    }
    Ok(raw.to_string())
}

fn file_path(dir: &StdPath, file: &str) -> PathBuf {
    dir.join(file)
}

fn item_for(path: &StdPath, file: &str) -> Option<BackupItem> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let modified_at = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some(BackupItem {
        file: file.to_string(),
        bytes: meta.len(),
        modified_at,
    })
}

fn list_sync(data_dir: &StdPath) -> Result<(PathBuf, Vec<BackupItem>, bool), String> {
    let dir = ensure_backup_dir(data_dir)?;
    let mut items = Vec::new();
    let mut truncated = false;
    let entries =
        fs::read_dir(&dir).map_err(|e| format!("无法读取备份目录 {}：{e}", dir.display()))?;
    for entry in entries {
        let Ok(entry) = entry else { continue };
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if checked_file(&name).is_err() {
            continue;
        }
        if let Some(item) = item_for(&entry.path(), &name) {
            items.push(item);
        }
    }
    items.sort_by(|a, b| {
        b.modified_at
            .cmp(&a.modified_at)
            .then_with(|| b.file.cmp(&a.file))
    });
    if items.len() > LIST_LIMIT {
        items.truncate(LIST_LIMIT);
        truncated = true;
    }
    Ok((dir, items, truncated))
}

fn checked_existing(dir: &StdPath, raw: &str) -> Result<(String, PathBuf), String> {
    let file = checked_file(raw)?;
    let path = file_path(dir, &file);
    let meta = fs::symlink_metadata(&path).map_err(|_| format!("备份 {file} 不存在"))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("备份 {file} 不是普通文件"));
    }
    Ok((file, path))
}

fn new_backup_name() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let token = generate_token();
    let suffix: String = token.chars().take(8).collect();
    format!(
        "{FILE_PREFIX}{}-{suffix}-{}{FILE_SUFFIX}",
        backup::stamp_compact(now),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

async fn blocking<T, F>(f: F) -> ApiResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(message)) => Err(ApiError::Internal(message)),
        Err(e) => Err(ApiError::Internal(format!("备份任务异常退出：{e}"))),
    }
}

/// 创建/校验共用的互斥闸。锁在 blocking 闭包里拿，闭包跑完才释放：
/// 即使 HTTP 请求被客户端取消，后台任务也不会把锁提前放掉。
async fn gated<T, F>(gate: std::sync::Arc<std::sync::Mutex<()>>, f: F) -> ApiResult<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(move || {
        let _guard = match gate.try_lock() {
            Ok(guard) => guard,
            // 上一次任务 panic 会毒化锁；续用即可，不能因此永久关闭备份功能。
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(BACKUP_BUSY.to_string());
            }
        };
        f()
    })
    .await
    {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(message)) if message == BACKUP_BUSY => Err(ApiError::Busy(message)),
        Ok(Err(message)) => Err(ApiError::Internal(message)),
        Err(e) => Err(ApiError::Internal(format!("备份任务异常退出：{e}"))),
    }
}

fn audit(state: &AppState, user_id: i64, username: &str, ip: &str, action: &str, detail: &str) {
    if let Err(e) = state.db.audit(
        Some(user_id),
        Some(username),
        Some(ip),
        action,
        Some(detail),
    ) {
        tracing::warn!(error = %e, action, "写备份审计失败");
    }
}

pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let data_dir = state.cfg.data_dir.clone();
    let (dir, items, truncated) = blocking(move || list_sync(&data_dir)).await?;
    let items: Vec<Value> = items
        .into_iter()
        .map(|item| {
            json!({
                "file": item.file,
                "bytes": item.bytes,
                "modified_at": item.modified_at,
            })
        })
        .collect();
    Ok(Json(json!({
        "dir": dir.to_string_lossy(),
        "data_dir": state.cfg.data_dir.to_string_lossy(),
        "items": items,
        "truncated": truncated,
        "warning": backup::KEY_WARNING,
    })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<CreateReq>,
) -> ApiResult<Json<Value>> {
    require_reauth(&state, &who, &ip, Some(&req.password), "backups.create").await?;
    let passphrase = Passphrase::from_bytes(req.passphrase.into_bytes())
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;

    let data_dir = state.cfg.data_dir.clone();
    let result = gated(state.backup_gate.clone(), move || {
        let dir = ensure_backup_dir(&data_dir)?;
        let file = new_backup_name();
        let output = dir.join(&file);
        if output.exists() {
            return Err("生成的备份文件名已存在，请稍后再试".to_string());
        }
        let report = backup::create_encrypted_backup(&data_dir, &output, passphrase)
            .map_err(|e| format!("创建备份失败：{e}"))?;
        Ok((file, report))
    })
    .await;

    match result {
        Ok((file, report)) => {
            audit(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "backup_created",
                &format!("{} {} 字节", file, report.bytes),
            );
            Ok(Json(json!({
                "file": file,
                "bytes": report.bytes,
                "sha256": report.sha256,
                "schema_version": report.schema_version,
                "created_at": report.created_at,
                "total_files": report.total_files,
                "encrypted": report.encrypted,
                "weak_passphrase": report.weak_passphrase,
                "checkpoint_waited": report.checkpoint_waited,
            })))
        }
        Err(ApiError::Busy(message)) => Err(ApiError::Busy(message)),
        Err(e) => {
            audit(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "backup_create_failed",
                "创建面板完整备份失败",
            );
            Err(e)
        }
    }
}

pub async fn verify(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(file): Path<String>,
    Json(req): Json<VerifyReq>,
) -> ApiResult<Json<Value>> {
    require_reauth(&state, &who, &ip, req.password.as_deref(), "backups.verify").await?;
    // 口令先原样带进阻塞任务：是否必需取决于归档头，只有探测之后才知道。
    let passphrase_bytes = req.passphrase.into_bytes();
    let data_dir = state.cfg.data_dir.clone();
    let file_for_blocking = file.clone();
    let result = gated(state.backup_gate.clone(), move || {
        let dir = ensure_backup_dir(&data_dir)?;
        let (_, path) = checked_existing(&dir, &file_for_blocking)?;
        // 只接受 ZAOBOTENC 加密归档；先验头，无法识别时直接拒绝，不动任何文件。
        let kind = detect_archive(&path).map_err(|e| format!("校验失败：{e}"))?;
        if matches!(kind, ArchiveKind::Unknown) {
            return Err("校验失败：只接受 ZAOBOTENC 加密备份".to_string());
        }
        let passphrase = Passphrase::from_bytes(passphrase_bytes)
            .map_err(|e| format!("加密归档需要备份口令：{e}"))?;
        let report = backup::inspect_backup(&path, &data_dir, passphrase)
            .map_err(|e| format!("校验失败：{e}"))?;
        Ok(report)
    })
    .await;

    match result {
        Ok(report) => {
            audit(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "backup_verified",
                &format!("{} {} 个文件", file, report.total_files),
            );
            let counts: Vec<Value> = report
                .counts
                .iter()
                .map(|(name, count)| json!({ "name": name, "count": count }))
                .collect();
            Ok(Json(json!({
                "file": file,
                "bytes": report.bytes,
                "sha256": report.sha256,
                "schema_version": report.schema_version,
                "total_files": report.total_files,
                "created_at": report.created_at,
                "hostname": report.hostname,
                "zaobot_version": report.zaobot_version,
                "encrypted": report.encrypted,
                "counts": counts,
            })))
        }
        Err(ApiError::Busy(message)) => Err(ApiError::Busy(message)),
        Err(error) => {
            audit(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "backup_verify_failed",
                &file,
            );
            match error {
                ApiError::Internal(message) => Err(ApiError::BadRequest(message)),
                other => Err(other),
            }
        }
    }
}

fn download_scope(file: &str) -> String {
    format!("backups.download:{file}")
}

pub async fn download_ticket(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(file): Path<String>,
    Json(req): Json<DownloadReq>,
) -> ApiResult<Json<Value>> {
    require_reauth(&state, &who, &ip, Some(&req.password), "backups.download").await?;
    let data_dir = state.cfg.data_dir.clone();
    let file_for_check = file.clone();
    tokio::task::spawn_blocking(move || {
        let dir = ensure_backup_dir(&data_dir)?;
        checked_existing(&dir, &file_for_check).map(|_| ())
    })
    .await
    .map_err(|e| ApiError::Internal(format!("检查备份异常退出：{e}")))?
    .map_err(ApiError::NotFound)?;

    let session = read_cookie(&headers, COOKIE_NAME).ok_or(ApiError::Unauthorized)?;
    let session_hash = zaobot_core::auth::hash_token(&session);
    let token = state
        .file_reauth
        .issue(who.user_id, &session_hash, &download_scope(&file));
    audit(
        &state,
        who.user_id,
        &who.username,
        &ip,
        "backup_download_ticket",
        &file,
    );
    Ok(Json(json!({
        "url": format!("/api/backups/{file}/download?ticket={token}"),
        "expires_in": crate::state::FILE_REAUTH_TTL_SECS,
    })))
}

fn content_disposition(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("attachment; filename=\"{safe}\"")
}

pub async fn download(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Path(file): Path<String>,
    Query(query): Query<TicketQuery>,
) -> ApiResult<Response> {
    let ticket = query
        .ticket
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| ApiError::Forbidden("下载凭据缺失，请重新验证当前密码".into()))?;
    let session = read_cookie(&headers, COOKIE_NAME).ok_or(ApiError::Unauthorized)?;
    let session_hash = zaobot_core::auth::hash_token(&session);
    let scope = download_scope(&file);
    if !state
        .file_reauth
        .consume(ticket, who.user_id, &session_hash, &scope)
    {
        audit(
            &state,
            who.user_id,
            &who.username,
            &ip,
            "backup_download_denied",
            "backups.download",
        );
        return Err(ApiError::Forbidden(
            "下载凭据无效或已过期，请重新验证当前密码".into(),
        ));
    }

    let data_dir = state.cfg.data_dir.clone();
    let file_for_open = file.clone();
    let (std_file, length) = tokio::task::spawn_blocking(move || {
        let dir = ensure_backup_dir(&data_dir)?;
        let (_, path) = checked_existing(&dir, &file_for_open)?;
        let mut opts = fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let file = opts
            .open(&path)
            .map_err(|e| format!("无法打开备份 {}：{e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("无法读取备份信息：{e}"))?;
        if !meta.is_file() {
            return Err("备份不是普通文件".to_string());
        }
        Ok((file, meta.len()))
    })
    .await
    .map_err(|e| ApiError::Internal(format!("下载任务异常退出：{e}")))?
    .map_err(ApiError::Internal)?;

    audit(
        &state,
        who.user_id,
        &who.username,
        &ip,
        "backup_downloaded",
        &format!("{file} {length} 字节"),
    );

    let tokio_file = tokio::fs::File::from_std(std_file);
    let stream = tokio_util::io::ReaderStream::with_capacity(tokio_file.take(length), 64 * 1024);
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&content_disposition(&file))
                .expect("Content-Disposition 只含 ASCII"),
        )
        .header(header::CONTENT_LENGTH, length.to_string())
        .header(header::CONTENT_ENCODING, "identity")
        .body(Body::from_stream(stream))
        .map_err(|e| ApiError::Internal(format!("构造下载响应失败：{e}")))?;
    Ok(response.into_response())
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(file): Path<String>,
    Json(req): Json<DeleteReq>,
) -> ApiResult<Json<Value>> {
    let file = checked_file(&file).map_err(ApiError::BadRequest)?;
    if req.confirm != file {
        return Err(ApiError::BadRequest(
            "确认文件名与要删除的备份不一致".into(),
        ));
    }
    require_reauth(&state, &who, &ip, Some(&req.password), "backups.delete").await?;

    let data_dir = state.cfg.data_dir.clone();
    let file_for_blocking = file.clone();
    let removed = blocking(move || {
        let dir = ensure_backup_dir(&data_dir)?;
        let (_, path) = checked_existing(&dir, &file_for_blocking)?;
        fs::remove_file(&path).map_err(|e| format!("无法删除备份 {}：{e}", path.display()))?;
        Ok(())
    })
    .await;

    match removed {
        Ok(()) => {
            audit(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "backup_deleted",
                &file,
            );
            Ok(Json(json!({ "deleted": file })))
        }
        Err(e) => {
            audit(
                &state,
                who.user_id,
                &who.username,
                &ip,
                "backup_delete_failed",
                &file,
            );
            Err(e)
        }
    }
}

#[cfg(test)]
#[path = "routes_backup_tests.rs"]
mod tests;
