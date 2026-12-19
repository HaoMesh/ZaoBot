//! 站点日志与自定义片段（M16-05）。
//!
//! ```text
//! GET    /api/sites/{domain}/logs?kind=access|error&lines=200
//!        → { text, size, rotated_size }
//! POST   /api/sites/{domain}/logs/clear { kind, confirm: "<domain>" } → { ok }
//! GET    /api/snippets                 → { items: [{ name, bytes, modified_at, used_by }] }
//! GET    /api/snippets/{name}          → { name, content }
//! PUT    /api/snippets/{name} { content }          → { ok }
//! DELETE /api/snippets/{name} { confirm: "<name>" } → { ok }
//! POST   /api/sites/{domain}/backups/{file}/verify → { ok, file, bytes, entries, note }
//! ```
//!
//! 备份校验是**只读** POST：固定 argv `tar -tzf`（30 秒、不经 shell），
//! 不恢复、不删除、不改文件；tar 不可用或归档损坏返回 200 + `ok=false`。
//!
//! 两条硬边界：
//!
//! 1. **请求里没有任意路径。** 日志路径由经过域名校验的 `domain` 与
//!    `access|error` 拼出，固定在 `<site_root>/logs/<domain>.<kind>.log`；
//!    片段名走 `[a-z0-9][a-z0-9_-]*`、≤32（与站点规格共用一个校验函数），
//!    固定在 `<site_root>/snippets/<name>.conf`。
//! 2. **尾读有上限。** 最多 512 KB；文件更大时 seek 到 `size - 512 KB`，
//!    丢掉切在中间的第一行——不把整份 access log 读进内存（ADR-016 决策七
//!    的「日志按文本读、不跟踪」）。
//!
//! 清日志是 `O_TRUNC`，不可恢复：要求 body 里的 `confirm` 与域名逐字相等
//! （ADR-016 决策四的同一档确认）。片段写删落 `file_write` / `file_delete`
//! 审计，detail 是 `snippet:<name>`；清日志也落审计。轮转不在这里做——
//! 它在 `maintenance.rs` 每小时跑一次，不写审计。
//!
//! 片段写入复用 `zaobot_files::FileSystem::write_text`：同目录临时文件 →
//! fsync → rename → fsync 目录；新文件 0644，已有文件保留原 mode 与属主。
//! 片段内容不做 nginx 语法校验（那是 `nginx_test` 的事）；保存片段也不会
//! 自动 reload——片段可能被多个站引用，重载是站点操作（ADR-017 决策七）。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path as FsPath, PathBuf};

use crate::auth::{AuthUser, ClientIp, require_reauth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use zaobot_sites::validate::{valid_domain, valid_snippet_name};
use zaobot_tools::CmdSpec;

const DEFAULT_LOG_LINES: u32 = 200;
const MAX_LOG_LINES: u32 = 2000;

/// 尾读上限（与日志中心 `/api/logs/tail` 同一个数）。
const LOG_TAIL_BYTES: u64 = 512 * 1024;

/// 片段内容上限。片段是 include 进 server 块的一小段配置，不是大文件。
const SNIPPET_MAX_BYTES: usize = 64 * 1024;
const SNIPPET_DIR_MODE: u32 = 0o755;

// ---------------- 路径与名字 ----------------

/// `{data_dir}/nginx`，与 `routes_site` / 生成器同一个根。
fn site_root(state: &AppState) -> PathBuf {
    state.cfg.data_dir.join("nginx")
}

fn logs_dir(state: &AppState) -> PathBuf {
    site_root(state).join("logs")
}

fn snippets_dir(state: &AppState) -> PathBuf {
    site_root(state).join("snippets")
}

fn snippet_path(state: &AppState, name: &str) -> PathBuf {
    snippets_dir(state).join(format!("{name}.conf"))
}

/// 在路径末尾追加后缀（`a.log` → `a.log.1`；不碰扩展名语义）。
fn with_suffix(path: &FsPath, suffix: &str) -> PathBuf {
    let mut raw = path.as_os_str().to_os_string();
    raw.push(suffix);
    PathBuf::from(raw)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogKind {
    Access,
    Error,
}

impl LogKind {
    fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "access" => Some(Self::Access),
            "error" => Some(Self::Error),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Error => "error",
        }
    }
}

fn checked_domain(domain: &str) -> ApiResult<()> {
    if valid_domain(domain) {
        Ok(())
    } else {
        Err(ApiError::BadRequest(format!(
            "`{domain}` 不是合法域名；日志路径只由站点域名拼出"
        )))
    }
}

fn checked_snippet_name(name: &str) -> ApiResult<()> {
    if valid_snippet_name(name) {
        Ok(())
    } else {
        Err(ApiError::BadRequest(format!(
            "`{name}` 不是合法片段名：只允许小写字母、数字、_ -，\
             以字母或数字开头，最长 32 个字符（不含 .conf）"
        )))
    }
}

fn parse_kind(raw: Option<&str>) -> ApiResult<LogKind> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => LogKind::parse(value).ok_or_else(|| {
            ApiError::BadRequest(format!("kind 只能是 access 或 error，收到 `{value}`"))
        }),
        None => Err(ApiError::BadRequest(
            "缺少 kind：只能是 access 或 error".into(),
        )),
    }
}

fn mtime_secs(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------- 日志 ----------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogsQuery {
    pub kind: Option<String>,
    pub lines: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClearLogsReq {
    pub kind: String,
    pub confirm: String,
}

/// 只读文件尾：seek 到 `size - max_bytes`，最多读 `max_bytes`。
///
/// 返回 `(text, size)`；文件不存在时 `(空文本, 0)`。从中间切进去时，第一个
/// 换行之前的内容是半行日志，丢掉——与 `/api/logs/tail` 的约定一致。
/// 非 UTF-8 字节用替换符表示，不让一次半截 UTF-8 把接口打成 500。
fn read_tail(path: &FsPath, max_bytes: u64) -> io::Result<(String, u64)> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((String::new(), 0)),
        Err(err) => return Err(err),
    };
    let size = file.metadata()?.len();
    let start = size.saturating_sub(max_bytes);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    let mut buf = Vec::with_capacity((size - start) as usize);
    file.take(max_bytes).read_to_end(&mut buf)?;
    if start > 0 {
        match buf.iter().position(|b| *b == b'\n') {
            Some(i) => {
                buf.drain(..=i);
            }
            // 超长单行：半截内容不冒充完整行。
            None => buf.clear(),
        }
    }
    Ok((String::from_utf8_lossy(&buf).into_owned(), size))
}

/// 取最后 `want` 行；返回文本以换行结尾（非空时），方便前端直接显示。
fn last_lines(text: &str, want: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    if all.is_empty() {
        return String::new();
    }
    let start = all.len().saturating_sub(want);
    let mut out = all[start..].join("\n");
    out.push('\n');
    out
}

fn rotated_size(path: &FsPath) -> u64 {
    std::fs::metadata(with_suffix(path, ".1"))
        .map(|m| m.len())
        .unwrap_or(0)
}

pub async fn logs(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(domain): Path<String>,
    Query(q): Query<LogsQuery>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let kind = parse_kind(q.kind.as_deref())?;
    let want = q.lines.unwrap_or(DEFAULT_LOG_LINES).clamp(1, MAX_LOG_LINES) as usize;

    let path = logs_dir(&state).join(format!("{domain}.{}.log", kind.as_str()));
    let (text, size) = read_tail(&path, LOG_TAIL_BYTES).map_err(ApiError::internal)?;
    Ok(Json(json!({
        "text": last_lines(&text, want),
        "size": size,
        "rotated_size": rotated_size(&path),
    })))
}

pub async fn clear_logs(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(domain): Path<String>,
    Json(req): Json<ClearLogsReq>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let kind = LogKind::parse(&req.kind).ok_or_else(|| {
        ApiError::BadRequest(format!("kind 只能是 access 或 error，收到 `{}`", req.kind))
    })?;
    if req.confirm != domain {
        return Err(ApiError::BadRequest(format!(
            "确认名与站点域名不一致：要清空 {domain} 的日志，confirm 必须是 `{domain}`"
        )));
    }

    let path = logs_dir(&state).join(format!("{domain}.{}.log", kind.as_str()));
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(ApiError::internal)?;
    }
    let before = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    // O_TRUNC：真截断，不轮转、不保留内容。
    File::create(&path).map_err(ApiError::internal)?;

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "site_log_clear",
        Some(&format!(
            "{}.{}.log 清空（原 {before} 字节）",
            domain,
            kind.as_str()
        )),
    )?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------- 片段 ----------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutSnippetReq {
    pub content: String,
    /// 当前账户密码。片段是 root 级 nginx 配置，写入前必须再认证。
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteSnippetReq {
    pub confirm: String,
    #[serde(default)]
    pub password: Option<String>,
}

/// PUT 片段专用错误：内容超限必须回 413，而 `ApiError` 没有这个变体。
/// 其余错误原样委托给 `ApiError`，保持 `{error, hint?}` 的 JSON 形状。
#[derive(Debug)]
pub enum SnippetError {
    Api(ApiError),
    TooLarge,
}

impl From<ApiError> for SnippetError {
    fn from(err: ApiError) -> Self {
        Self::Api(err)
    }
}

impl From<zaobot_core::CoreError> for SnippetError {
    fn from(err: zaobot_core::CoreError) -> Self {
        Self::Api(ApiError::from(err))
    }
}

impl IntoResponse for SnippetError {
    fn into_response(self) -> Response {
        match self {
            Self::Api(err) => err.into_response(),
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({
                    "error": format!("片段内容超过 {SNIPPET_MAX_BYTES} 字节（64 KB）"),
                    "hint": "片段是 include 进 server 块的一小段配置；大文件请走文件页",
                })),
            )
                .into_response(),
        }
    }
}

/// 扫 `sites-available/*.conf` 的 zaobot-meta，建立 `片段名 → [站点域名]`。
///
/// 成本：站点数 × 一次 KB 级文件读取。与证书页的 `usage_index` 同一模式：
/// 不缓存——`site_apply`、导入、手改文件都会让缓存失效，维护失效点比每次
/// 多读几个小文件更贵。手写配置没有 zaobot-meta，不参与引用统计。
fn snippet_usage(state: &AppState) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let avail = site_root(state).join("sites-available");
    let Ok(rd) = std::fs::read_dir(&avail) else {
        return map;
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .collect();
    entries.sort();
    for path in entries {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Some(spec)) = zaobot_sites::spec::parse_meta(&text) else {
            continue;
        };
        for name in &spec.snippets {
            map.entry(name.clone())
                .or_default()
                .push(spec.domain.clone());
        }
    }
    for domains in map.values_mut() {
        domains.sort();
        domains.dedup();
    }
    map
}

pub async fn list_snippets(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let dir = snippets_dir(&state);
    let usage = snippet_usage(&state);
    let mut items: Vec<Value> = Vec::new();

    match std::fs::read_dir(&dir) {
        Ok(rd) => {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.extension().and_then(|s| s.to_str()) != Some("conf") {
                    continue;
                }
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                // 目录里可能有人放了不合规的文件：不列出来，避免界面给出
                // 一个点了就 400 的条目。
                if !valid_snippet_name(name) {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(&path) else {
                    continue;
                };
                if !meta.is_file() {
                    continue;
                }
                items.push(json!({
                    "name": name,
                    "bytes": meta.len(),
                    "modified_at": mtime_secs(&meta),
                    "used_by": usage.get(name).cloned().unwrap_or_default(),
                }));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(ApiError::internal(err)),
    }

    items.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    Ok(Json(json!({ "items": items })))
}

pub async fn get_snippet(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(name): Path<String>,
) -> ApiResult<Json<Value>> {
    checked_snippet_name(&name)?;
    let path = snippet_path(&state, &name);
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!("片段 {name}")));
        }
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            return Err(ApiError::BadRequest(format!(
                "片段 {name} 不是 UTF-8 文本，不能当配置编辑"
            )));
        }
        Err(err) => return Err(ApiError::internal(err)),
    };
    Ok(Json(json!({ "name": name, "content": content })))
}

pub async fn put_snippet(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(name): Path<String>,
    Json(req): Json<PutSnippetReq>,
) -> Result<Json<Value>, SnippetError> {
    require_reauth(&state, &who, &ip, req.password.as_deref(), "snippets.write")
        .await
        .map_err(SnippetError::Api)?;
    checked_snippet_name(&name)?;
    if req.content.len() > SNIPPET_MAX_BYTES {
        return Err(SnippetError::TooLarge);
    }

    let dir = snippets_dir(&state);
    let existed = dir.is_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|err| SnippetError::Api(ApiError::internal(format!("创建片段目录失败：{err}"))))?;
    if !existed {
        // 目录给 nginx 读、给管理员写；文件本身是 0644。失败只影响展示，
        // 不改写结果，所以忽略返回值。
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(SNIPPET_DIR_MODE));
    }

    let path = snippet_path(&state, &name);
    let fs = state.files.clone();
    let backup_dir = fs.backup_dir();
    let content = req.content;
    // 与文件页同一个写路径：临时文件 → fsync → rename → fsync 目录；
    // 新文件 0644，已有文件保留 mode/属主。片段不在宿主配置根，不触发备份。
    tokio::task::spawn_blocking(move || fs.write_text(&path, &content, None, &backup_dir))
        .await
        .map_err(|err| SnippetError::Api(ApiError::internal(format!("片段写入任务失败：{err}"))))?
        .map_err(|err| SnippetError::Api(ApiError::internal(err)))?;

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "file_write",
        Some(&format!("snippet:{name}")),
    )?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn delete_snippet(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(name): Path<String>,
    Json(req): Json<DeleteSnippetReq>,
) -> ApiResult<Json<Value>> {
    require_reauth(
        &state,
        &who,
        &ip,
        req.password.as_deref(),
        "snippets.delete",
    )
    .await?;
    checked_snippet_name(&name)?;
    if req.confirm != name {
        return Err(ApiError::BadRequest(format!(
            "确认名与片段名不一致：要删除 {name}，confirm 必须是 `{name}`"
        )));
    }

    let used_by = snippet_usage(&state)
        .get(&name)
        .cloned()
        .unwrap_or_default();
    if !used_by.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "片段 `{name}` 正被以下站点引用：{}；先在这些站点的规格里移除再删除",
            used_by.join("、")
        )));
    }

    let path = snippet_path(&state, &name);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!("片段 {name}")));
        }
        Err(err) => return Err(ApiError::internal(err)),
    }

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "file_delete",
        Some(&format!("snippet:{name}")),
    )?;
    Ok(Json(json!({ "ok": true })))
}

// ---------------- 后续任务（M16-06 站点备份等）在此分段追加 ----------------

// ---------------- 站点备份与恢复（M16-06） ----------------

use crate::routes_playbook::{
    ReauthProof, RunRequest, await_done, find_playbook, run_view, start_run,
};

/// `<data_dir>/backups/sites`。站点备份的唯一落点，也是恢复 / 删除只允许
/// 取文件名的目录；接口不接受前端传目录（避免路径注入）。
fn backups_dir(state: &AppState) -> PathBuf {
    state.cfg.data_dir.join("backups").join("sites")
}

/// 备份文件名：`[A-Za-z0-9._-]+`，无 `/`、无 `..`。
fn valid_backup_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn checked_backup_file(name: &str) -> ApiResult<String> {
    if valid_backup_file_name(name) {
        Ok(name.to_string())
    } else {
        Err(ApiError::BadRequest(format!(
            "`{name}` 不是合法备份文件名：只允许 [A-Za-z0-9._-]+，不能带路径分隔符或 `..`"
        )))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupsQuery {
    /// 预演开关。走查询参数而不是请求体：POST 备份不需要别的内容，
    /// `?dry_run=1` 比一个「传了 body 但字段为空」的约定更好读。
    pub dry_run: Option<String>,
}

fn parse_dry_run(raw: Option<&str>) -> ApiResult<bool> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(false),
        Some(value) => match value.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Ok(true),
            "0" | "false" | "no" | "off" => Ok(false),
            _ => Err(ApiError::BadRequest(format!(
                "dry_run 需要布尔值（1/0、true/false），收到 `{value}`"
            ))),
        },
    }
}

pub async fn list_backups(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(domain): Path<String>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let dir = backups_dir(&state);
    let prefix = format!("{domain}-");
    let mut items: Vec<Value> = Vec::new();

    match std::fs::read_dir(&dir) {
        Ok(rd) => {
            for entry in rd.flatten() {
                let path = entry.path();
                let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                // 只列本站的 tar.gz：别的站点的备份不该出现在这个页签；
                // 非法文件名也不列（否则界面会给出一个点了就 400 的条目）。
                if !valid_backup_file_name(name)
                    || !name.ends_with(".tar.gz")
                    || !name.starts_with(&prefix)
                {
                    continue;
                }
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if !meta.file_type().is_file() {
                    continue;
                }
                items.push(json!({
                    "file": name,
                    "bytes": meta.len(),
                    "created_at": mtime_secs(&meta),
                }));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(ApiError::internal(err)),
    }

    // 新的在前。同一秒内连点两次时 created_at 相同，文件名兜底让顺序稳定。
    items.sort_by(|a, b| {
        b["created_at"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["created_at"].as_i64().unwrap_or(0))
            .then_with(|| {
                b["file"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(a["file"].as_str().unwrap_or(""))
            })
    });
    Ok(Json(json!({ "items": items })))
}

/// 触发一次备份。目录由 server 计算：`site_root=<data_dir>/nginx`、
/// `backup_dir=<data_dir>/backups/sites`；前端只给域名与可选预演。
///
/// 失败也回 200 + `{run}`：契约是「跑完给报告」，外部站拒绝、tar 失败都在
/// 报告的步骤里；前端按 `run.status` 决定提示，不靠 HTTP 状态猜。
pub async fn create_backup(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(domain): Path<String>,
    Query(q): Query<BackupsQuery>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let dry = parse_dry_run(q.dry_run.as_deref())?;

    let pb = find_playbook(&state, "site_backup")?;
    let params = BTreeMap::from([
        ("domain".to_string(), domain.clone()),
        (
            "site_root".to_string(),
            site_root(&state).to_string_lossy().to_string(),
        ),
        (
            "backup_dir".to_string(),
            backups_dir(&state).to_string_lossy().to_string(),
        ),
    ]);
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry,
            username: &who.username,
            ip: &ip,
            trigger: "site_backup",
            reauth: ReauthProof::NotRequired,
        },
    )?;
    let record = await_done(&state, started).await?;
    // 11 次连续备份不该等一小时维护才收敛到 10 份（F-18b）。
    if !dry {
        crate::maintenance::prune_site_backups(&state);
    }
    Ok(Json(json!({ "run": run_view(&record) })))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreReq {
    pub file: String,
    /// 当前账户密码。恢复会覆盖当前配置并 reload nginx，必须再认证。
    #[serde(default)]
    pub password: Option<String>,
}

/// 恢复失败 = 400 + `{run}`。`ApiError` 只会给出 `{error}`，而恢复的失败
/// 步骤与 pre-restore 路径都在 run 报告里，必须原样交给前端。
#[derive(Debug)]
pub enum RestoreError {
    Api(ApiError),
    /// 已跑完的失败执行（run_view 的 JSON）。
    FailedRun(Value),
}

impl From<ApiError> for RestoreError {
    fn from(err: ApiError) -> Self {
        Self::Api(err)
    }
}

impl IntoResponse for RestoreError {
    fn into_response(self) -> Response {
        match self {
            Self::Api(err) => err.into_response(),
            Self::FailedRun(run) => {
                (StatusCode::BAD_REQUEST, Json(json!({ "run": run }))).into_response()
            }
        }
    }
}

pub async fn restore(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(domain): Path<String>,
    Json(req): Json<RestoreReq>,
) -> Result<Json<Value>, RestoreError> {
    require_reauth(&state, &who, &ip, req.password.as_deref(), "sites.restore")
        .await
        .map_err(RestoreError::from)?;
    checked_domain(&domain)?;
    let file = checked_backup_file(&req.file)?;

    let pb = find_playbook(&state, "site_restore")?;
    let params = BTreeMap::from([
        ("domain".to_string(), domain.clone()),
        ("file".to_string(), file),
        (
            "site_root".to_string(),
            site_root(&state).to_string_lossy().to_string(),
        ),
        (
            "backup_dir".to_string(),
            backups_dir(&state).to_string_lossy().to_string(),
        ),
    ]);
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "site_restore",
            reauth: ReauthProof::Verified,
        },
    )?;
    let record = await_done(&state, started).await?;
    // 恢复失败也会留下 pre-restore；同样不该等每小时维护。
    crate::maintenance::prune_site_backups(&state);
    if record.status != "ok" {
        return Err(RestoreError::FailedRun(json!(run_view(&record))));
    }
    Ok(Json(json!({ "run": run_view(&record) })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteBackupReq {
    pub confirm: String,
}

pub async fn delete_backup(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path((domain, file)): Path<(String, String)>,
    Json(req): Json<DeleteBackupReq>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let file = checked_backup_file(&file)?;
    if req.confirm != file {
        return Err(ApiError::BadRequest(format!(
            "确认名与文件名不一致：要删除 {file}，confirm 必须是 `{file}`"
        )));
    }

    let path = backups_dir(&state).join(&file);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!("备份 {file}")));
        }
        Err(err) => return Err(ApiError::internal(err)),
    }

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "file_delete",
        Some(&format!("site_backup:{domain}/{file}")),
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// 备份校验的超时：与命令执行器的默认上限一致，放在「长」组里由这里收紧。
const VERIFY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 校验路径只由 `<data_dir>/backups/sites` 与已校验的文件名拼出。
///
/// 1. 备份目录必须是真正的普通目录（软链在此拒绝）；
/// 2. 文件名必须是普通文件（`symlink_metadata`，不跟随软链）；
/// 3. 目录与文件都 canonicalize，展开后必须仍在备份目录内。
///
/// 不存在 → 404；目录/软链/越界 → 400；其余 IO 错误 → 500。
fn existing_backup_path(state: &AppState, file: &str) -> ApiResult<(PathBuf, u64)> {
    let dir = backups_dir(state);
    let dir_meta = match std::fs::symlink_metadata(&dir) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!("备份 {file}")));
        }
        Err(err) => return Err(ApiError::internal(err)),
    };
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(ApiError::BadRequest(
            "备份目录不是普通目录，拒绝校验".into(),
        ));
    }

    let path = dir.join(file);
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!("备份 {file}")));
        }
        Err(err) => return Err(ApiError::internal(err)),
    };
    if !meta.file_type().is_file() {
        return Err(ApiError::BadRequest(format!(
            "备份 {file} 不是普通文件：目录与软链不能校验"
        )));
    }

    let dir_real = std::fs::canonicalize(&dir).map_err(ApiError::internal)?;
    let real = match std::fs::canonicalize(&path) {
        Ok(real) => real,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!("备份 {file}")));
        }
        Err(err) => return Err(ApiError::internal(err)),
    };
    if !real.starts_with(&dir_real) {
        return Err(ApiError::BadRequest(format!(
            "备份 {file} 的路径越出备份目录，已拒绝"
        )));
    }
    Ok((real, meta.len()))
}

/// `POST /api/sites/{domain}/backups/{file}/verify`（「长」组）。
///
/// 只读校验：固定 argv `tar -tzf <path>`，30 秒，不经 shell；tar 退出 0
/// 且至少列出一个条目才算 `ok=true`。tar 缺失/失败与空归档都返回 200 +
/// `ok=false` + 泛化 note——校验失败是结果，不是服务器错误。
///
/// 不删除、不恢复、不写审计；请求里只有域名与文件名，没有任意路径。
pub async fn verify_backup(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path((domain, file)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let file = checked_backup_file(&file)?;
    let prefix = format!("{domain}-");
    if !file.starts_with(&prefix) || !file.ends_with(".tar.gz") {
        return Err(ApiError::BadRequest(format!(
            "`{file}` 不是站点 {domain} 的备份：必须以 `{prefix}` 开头并以 `.tar.gz` 结尾"
        )));
    }

    let (path, bytes) = existing_backup_path(&state, &file)?;
    let spec = CmdSpec::new("tar")
        .arg("-tzf")
        .arg(path.to_string_lossy().to_string())
        .timeout(VERIFY_TIMEOUT);
    let (ok, entries, note) = match state.runner.exec(spec).await {
        Ok(out) if out.success() => {
            let entries = out
                .stdout
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count();
            if entries > 0 {
                (true, entries, String::new())
            } else {
                (false, 0, "归档里没有任何条目".to_string())
            }
        }
        Ok(out) => {
            tracing::warn!(
                code = out.code,
                stderr = %out.stderr.lines().next().unwrap_or(""),
                "站点备份校验失败：tar -tzf 非零退出"
            );
            (false, 0, "tar 无法读取归档（tar -tzf 失败）".to_string())
        }
        Err(err) => {
            tracing::warn!(error = %err, "站点备份校验失败：tar 不可用");
            (false, 0, "tar 不可用或归档不可读".to_string())
        }
    };

    Ok(Json(json!({
        "ok": ok,
        "file": file,
        "bytes": bytes,
        "entries": entries,
        "note": note,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use zaobot_core::db::Db;
    use zaobot_core::model::Identity;

    const PASSWORD: &str = "sites-ext-test-password";

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn ip() -> ClientIp {
        ClientIp("127.0.0.1".into())
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password(PASSWORD).unwrap(),
            false,
        )
        .unwrap();
        AppState::for_test(cfg, db)
    }

    fn ensure_logs(state: &AppState) -> PathBuf {
        let dir = logs_dir(state);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ensure_snippets(state: &AppState) -> PathBuf {
        let dir = snippets_dir(state);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_site(state: &AppState, domain: &str, snippets: &[&str]) {
        let avail = site_root(state).join("sites-available");
        fs::create_dir_all(&avail).unwrap();
        let meta = json!({
            "v": 1,
            "kind": "static",
            "domain": domain,
            "root": format!("/srv/{domain}"),
            "snippets": snippets,
        });
        fs::write(
            avail.join(format!("{domain}.conf")),
            format!(
                "# 由 ZaoBot 生成\n# zaobot-meta: {meta}\nserver {{ server_name {domain}; }}\n"
            ),
        )
        .unwrap();
    }

    fn query(kind: &str, lines: u32) -> Query<LogsQuery> {
        Query(LogsQuery {
            kind: Some(kind.into()),
            lines: Some(lines),
        })
    }

    // ---------------- 日志读 ----------------

    #[tokio::test]
    async fn logs_returns_the_last_lines_and_the_full_size() {
        let state = state("sx-logs-tail");
        let dir = ensure_logs(&state);
        let path = dir.join("a.com.access.log");
        fs::write(&path, "one\ntwo\nthree\nfour\n").unwrap();

        let Json(v) = logs(
            State(state.clone()),
            auth(),
            Path("a.com".into()),
            query("access", 2),
        )
        .await
        .unwrap();

        assert_eq!(v["text"], "three\nfour\n");
        assert_eq!(v["size"], 19);
        assert_eq!(v["rotated_size"], 0);
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn missing_log_is_empty_text_with_zero_sizes() {
        let state = state("sx-logs-missing");
        let Json(v) = logs(
            State(state.clone()),
            auth(),
            Path("nope.com".into()),
            query("error", 200),
        )
        .await
        .unwrap();
        assert_eq!(v["text"], "");
        assert_eq!(v["size"], 0);
        assert_eq!(v["rotated_size"], 0);
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn rotated_size_reports_dot_one() {
        let state = state("sx-logs-rotated");
        let dir = ensure_logs(&state);
        fs::write(dir.join("a.com.access.log"), "live\n").unwrap();
        fs::write(dir.join("a.com.access.log.1"), "rotated-bytes").unwrap();

        let Json(v) = logs(
            State(state.clone()),
            auth(),
            Path("a.com".into()),
            query("access", 10),
        )
        .await
        .unwrap();
        assert_eq!(v["rotated_size"], 13);
        assert_eq!(v["text"], "live\n");
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn logs_over_512kb_read_only_the_tail_and_drop_the_partial_line() {
        let state = state("sx-logs-big");
        let dir = ensure_logs(&state);
        let path = dir.join("big.com.access.log");

        let mut body = String::from("HEAD-SHOULD-BE-DROPPED\n");
        while body.len() < 1024 * 1024 {
            body.push_str("filler-line-0123456789\n");
        }
        body.push_str("TAIL-LINE\n");
        fs::write(&path, &body).unwrap();

        let Json(v) = logs(
            State(state.clone()),
            auth(),
            Path("big.com".into()),
            query("access", 5),
        )
        .await
        .unwrap();

        let text = v["text"].as_str().unwrap();
        assert!(
            !text.contains("HEAD-SHOULD-BE-DROPPED"),
            "只读尾部，开头不该出现：{text}"
        );
        assert!(text.ends_with("TAIL-LINE\n"), "{text}");
        assert_eq!(text.lines().count(), 5, "只要最后 5 行：{text}");
        assert!(
            text.lines()
                .all(|l| l == "TAIL-LINE" || l.starts_with("filler-line-")),
            "半行必须被丢掉：{text}"
        );
        assert_eq!(v["size"], body.len() as u64, "size 是整份文件大小");
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn logs_reject_illegal_domain_and_kind() {
        let state = state("sx-logs-bad");
        for domain in ["..", "a/b", "UPPER.com", "a_b.com"] {
            let err = logs(
                State(state.clone()),
                auth(),
                Path(domain.into()),
                query("access", 10),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, ApiError::BadRequest(_)), "{domain} 应 400");
        }
        let err = logs(
            State(state.clone()),
            auth(),
            Path("a.com".into()),
            query("auth", 10),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- 清空日志 ----------------

    #[tokio::test]
    async fn clear_truncates_the_file_and_audits() {
        let state = state("sx-clear-ok");
        let dir = ensure_logs(&state);
        let path = dir.join("a.com.error.log");
        fs::write(&path, "some errors\n").unwrap();

        let Json(v) = clear_logs(
            State(state.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Json(ClearLogsReq {
                kind: "error".into(),
                confirm: "a.com".into(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(v["ok"], true);
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        let audit = state.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|r| r.action == "site_log_clear")
            .expect("清空日志必须审计");
        assert!(row.detail.as_deref().unwrap().contains("a.com.error.log"));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn clear_confirm_mismatch_is_400_and_keeps_content() {
        let state = state("sx-clear-confirm");
        let dir = ensure_logs(&state);
        let path = dir.join("a.com.access.log");
        fs::write(&path, "keep me\n").unwrap();

        let err = clear_logs(
            State(state.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Json(ClearLogsReq {
                kind: "access".into(),
                confirm: "other.com".into(),
            }),
        )
        .await
        .unwrap_err();

        match err {
            ApiError::BadRequest(msg) => assert!(msg.contains("confirm"), "{msg}"),
            other => panic!("应当 400：{other:?}"),
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "keep me\n");
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn clear_rejects_bad_kind() {
        let state = state("sx-clear-kind");
        let err = clear_logs(
            State(state.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Json(ClearLogsReq {
                kind: "all".into(),
                confirm: "a.com".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- 片段：列表 / 读 ----------------

    #[tokio::test]
    async fn list_snippets_reports_used_by_from_zaobot_meta() {
        let state = state("sx-snips-list");
        let dir = ensure_snippets(&state);
        fs::write(dir.join("shared.conf"), "proxy_set_header X-A 1;\n").unwrap();
        fs::write(dir.join("orphan.conf"), "x;\n").unwrap();
        // 不合规名字与临时文件不列出来。
        fs::write(dir.join("Bad.conf"), "x;\n").unwrap();
        fs::write(dir.join(".zaobot-tmp-1234"), "x").unwrap();
        write_site(&state, "a.com", &["shared"]);
        write_site(&state, "b.com", &["shared"]);
        // 手写配置（无 zaobot-meta）不参与引用统计。
        let avail = site_root(&state).join("sites-available");
        fs::write(
            avail.join("hand.com.conf"),
            "server { server_name hand.com; }\n",
        )
        .unwrap();

        let Json(v) = list_snippets(State(state.clone()), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{v}");
        assert_eq!(items[0]["name"], "orphan");
        assert!(items[0]["used_by"].as_array().unwrap().is_empty());
        assert!(items[0]["modified_at"].as_i64().unwrap() > 0);
        let shared = &items[1];
        assert_eq!(shared["name"], "shared");
        assert_eq!(shared["used_by"], json!(["a.com", "b.com"]));
        assert_eq!(shared["bytes"], "proxy_set_header X-A 1;\n".len() as u64);
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn list_snippets_without_directory_is_empty() {
        let state = state("sx-snips-nodir");
        let Json(v) = list_snippets(State(state.clone()), auth()).await.unwrap();
        assert!(v["items"].as_array().unwrap().is_empty());
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn get_snippet_returns_content_and_missing_is_404() {
        let state = state("sx-snips-get");
        let dir = ensure_snippets(&state);
        fs::write(dir.join("proxy.conf"), "proxy_http_version 1.1;\n").unwrap();

        let Json(v) = get_snippet(State(state.clone()), auth(), Path("proxy".into()))
            .await
            .unwrap();
        assert_eq!(v["name"], "proxy");
        assert_eq!(v["content"], "proxy_http_version 1.1;\n");

        let err = get_snippet(State(state.clone()), auth(), Path("gone".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- 片段：写 ----------------

    #[tokio::test]
    async fn snippet_write_delete_and_restore_require_current_password() {
        let state = state("sx-reauth");
        let err = put_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("x-test".into()),
            Json(PutSnippetReq {
                content: "add_header X 1;".into(),
                password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, SnippetError::Api(ApiError::ReauthRequired)));

        let err = delete_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("x-test".into()),
            Json(DeleteSnippetReq {
                confirm: "x-test".into(),
                password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired));

        let err = restore(
            State(state.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Json(RestoreReq {
                file: "x.tar.gz".into(),
                password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RestoreError::Api(ApiError::ReauthRequired)));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn put_snippet_roundtrips_and_creates_0644_file() {
        let state = state("sx-snips-put");
        let content = "add_header X-Test yes;\n";
        let Json(v) = put_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("x-test".into()),
            Json(PutSnippetReq {
                password: Some(PASSWORD.into()),
                content: content.into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);

        let path = snippet_path(&state, "x-test");
        assert_eq!(fs::read_to_string(&path).unwrap(), content);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert_eq!(
            fs::metadata(snippets_dir(&state))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
        // 目录里不能留下临时文件。
        let leftovers: Vec<String> = fs::read_dir(snippets_dir(&state))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".zaobot-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");

        let Json(back) = get_snippet(State(state.clone()), auth(), Path("x-test".into()))
            .await
            .unwrap();
        assert_eq!(back["content"], content);
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn put_snippet_keeps_existing_mode_on_overwrite() {
        let state = state("sx-snips-mode");
        let dir = ensure_snippets(&state);
        let path = dir.join("locked.conf");
        fs::write(&path, "old;\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let _ = put_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("locked".into()),
            Json(PutSnippetReq {
                password: Some(PASSWORD.into()),
                content: "new;\n".into(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(fs::read_to_string(&path).unwrap(), "new;\n");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600,
            "覆盖保留原 mode（ADR-016 决策二）"
        );
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn put_snippet_over_64kb_is_413() {
        let state = state("sx-snips-large");
        let content = "a".repeat(SNIPPET_MAX_BYTES + 1);
        let err = put_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("too-big".into()),
            Json(PutSnippetReq {
                password: Some(PASSWORD.into()),
                content,
            }),
        )
        .await
        .unwrap_err();

        let resp = err.into_response();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        assert!(!snippet_path(&state, "too-big").exists(), "超限不落盘");
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn put_snippet_exactly_64kb_is_accepted() {
        let state = state("sx-snips-limit");
        let content = "b".repeat(SNIPPET_MAX_BYTES);
        let _ = put_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("limit".into()),
            Json(PutSnippetReq {
                password: Some(PASSWORD.into()),
                content,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            fs::metadata(snippet_path(&state, "limit")).unwrap().len(),
            SNIPPET_MAX_BYTES as u64
        );
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn illegal_snippet_names_are_400_and_do_not_escape_the_directory() {
        let state = state("sx-snips-badname");
        ensure_snippets(&state);
        let names: Vec<String> = ["../escape", "a.b", "UPPER", "-a"]
            .into_iter()
            .map(str::to_string)
            .chain(std::iter::once("a".repeat(33)))
            .collect();
        for name in names {
            let err = put_snippet(
                State(state.clone()),
                auth(),
                ip(),
                Path(name.clone()),
                Json(PutSnippetReq {
                    password: Some(PASSWORD.into()),
                    content: "x;\n".into(),
                }),
            )
            .await
            .unwrap_err();
            let resp = err.into_response();
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{name} 应 400");

            let err = get_snippet(State(state.clone()), auth(), Path(name.clone()))
                .await
                .unwrap_err();
            assert!(matches!(err, ApiError::BadRequest(_)), "{name} 应 400");
        }
        // 目录外没有出现文件。
        assert!(
            !site_root(&state).join("escape.conf").exists(),
            "名字不能穿越片段目录"
        );
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- 片段：删 ----------------

    #[tokio::test]
    async fn delete_referenced_snippet_is_400_and_lists_sites() {
        let state = state("sx-snips-delete-used");
        let dir = ensure_snippets(&state);
        let path = dir.join("shared.conf");
        fs::write(&path, "x;\n").unwrap();
        write_site(&state, "a.com", &["shared"]);
        write_site(&state, "b.com", &["shared"]);

        let err = delete_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("shared".into()),
            Json(DeleteSnippetReq {
                password: Some(PASSWORD.into()),
                confirm: "shared".into(),
            }),
        )
        .await
        .unwrap_err();

        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("a.com") && msg.contains("b.com"), "{msg}");
            }
            other => panic!("应当 400：{other:?}"),
        }
        assert!(path.exists(), "被引用时不能删文件");
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn delete_unreferenced_snippet_succeeds_and_audits_both_actions() {
        let state = state("sx-snips-delete-ok");
        ensure_snippets(&state);
        let _ = put_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("temp".into()),
            Json(PutSnippetReq {
                password: Some(PASSWORD.into()),
                content: "x;\n".into(),
            }),
        )
        .await
        .unwrap();

        let Json(v) = delete_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("temp".into()),
            Json(DeleteSnippetReq {
                password: Some(PASSWORD.into()),
                confirm: "temp".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(!snippet_path(&state, "temp").exists());

        let audit = state.db.recent_audit(10).unwrap();
        let write = audit
            .iter()
            .find(|r| r.action == "file_write")
            .expect("写片段必须审计");
        assert_eq!(write.detail.as_deref(), Some("snippet:temp"));
        let delete = audit
            .iter()
            .find(|r| r.action == "file_delete")
            .expect("删片段必须审计");
        assert_eq!(delete.detail.as_deref(), Some("snippet:temp"));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn delete_confirm_mismatch_is_400() {
        let state = state("sx-snips-delete-confirm");
        let dir = ensure_snippets(&state);
        fs::write(dir.join("keep.conf"), "x;\n").unwrap();

        let err = delete_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("keep".into()),
            Json(DeleteSnippetReq {
                password: Some(PASSWORD.into()),
                confirm: "other".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert!(dir.join("keep.conf").exists());
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn delete_missing_snippet_is_404() {
        let state = state("sx-snips-delete-missing");
        let err = delete_snippet(
            State(state.clone()),
            auth(),
            ip(),
            Path("gone".into()),
            Json(DeleteSnippetReq {
                password: Some(PASSWORD.into()),
                confirm: "gone".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- 路由注册与鉴权 ----------------

    #[tokio::test]
    async fn all_new_routes_require_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = crate::build_router(state("sx-auth"));
        let cases = [
            ("GET", "/api/sites/a.com/logs"),
            ("POST", "/api/sites/a.com/logs/clear"),
            ("GET", "/api/snippets"),
            ("GET", "/api/snippets/proxy"),
            ("PUT", "/api/snippets/proxy"),
            ("DELETE", "/api/snippets/proxy"),
        ];
        for (method, uri) in cases {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri} 必须先过鉴权"
            );
        }
    }

    #[test]
    fn read_tail_handles_a_file_smaller_than_the_limit() {
        let dir = std::env::temp_dir().join(format!("zaobot-sx-tail-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("small.log");
        fs::write(&path, "a\nb\nc\n").unwrap();
        let (text, size) = read_tail(&path, LOG_TAIL_BYTES).unwrap();
        assert_eq!(text, "a\nb\nc\n");
        assert_eq!(size, 6);
        assert_eq!(last_lines(&text, 2), "b\nc\n");
        let _ = fs::remove_dir_all(&dir);
    }

    // ---------------- 站点备份与恢复（M16-06） ----------------

    use std::sync::Arc;
    use std::time::Duration;
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::{CmdOutput, CmdSpec, CommandRunner, MockRunner, SystemRunner};

    /// tar 走真实系统命令（备份内容必须真的可查），nginx / systemctl 用桩。
    /// 这样恢复剧本的「test → reload」能跑通，且不会去动测试机上的 nginx。
    struct MixedRunner {
        system: SystemRunner,
        calls: std::sync::Mutex<Vec<String>>,
        systemctl: std::sync::Mutex<std::collections::VecDeque<CmdOutput>>,
    }

    impl MixedRunner {
        fn new() -> Self {
            Self {
                system: SystemRunner::new(),
                calls: std::sync::Mutex::new(Vec::new()),
                systemctl: std::sync::Mutex::new(std::collections::VecDeque::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for MixedRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("{program} {}", args.join(" ")));
            match program {
                "tar" => self.system.run(program, args, timeout).await,
                "nginx" => Ok(CmdOutput::ok("configuration file test is successful\n")),
                "systemctl" => Ok(self
                    .systemctl
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .pop_front()
                    .unwrap_or_else(|| CmdOutput::ok("active\n"))),
                _ => Ok(CmdOutput::ok("")),
            }
        }

        /// zaobot_files 的安全解压走 `exec` 且带 `LC_ALL=C`；真实 tar 必须
        /// 委托给 SystemRunner（默认的 `exec` 会因为 env 直接返回 unavailable）。
        async fn exec(&self, spec: CmdSpec) -> zaobot_tools::error::ToolResult<CmdOutput> {
            if spec.program == "tar" {
                self.calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(format!("tar {}", spec.args.join(" ")));
                self.system.exec(spec).await
            } else {
                self.run(&spec.program, &spec.args, spec.timeout).await
            }
        }
    }

    /// 引擎换成给定执行器，并把「已纳管 nginx」摆在正确的位置。
    fn with_engine(mut st: AppState, runner: Arc<dyn CommandRunner>) -> AppState {
        let engine = Engine::new(runner.clone());
        engine.set_ownership(Ownership::permissive().adopting(vec!["nginx".into()]));
        st.engine = Arc::new(engine);
        st.runner = runner;
        st.refresh_zaobot_vars();
        st
    }

    fn write_snippet(state: &AppState, name: &str) {
        let dir = ensure_snippets(state);
        fs::write(
            dir.join(format!("{name}.conf")),
            "proxy_set_header X-A 1;\n",
        )
        .unwrap();
    }

    fn tar_entries(archive: &std::path::Path) -> Vec<String> {
        let out = std::process::Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tar -tzf 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        names.sort();
        names
    }

    fn backup_files(state: &AppState, domain: &str) -> Vec<String> {
        let dir = backups_dir(state);
        let Ok(rd) = fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut names: Vec<String> = rd
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(&format!("{domain}-")) && n.ends_with(".tar.gz"))
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn list_backups_returns_fields_and_only_this_sites_tar_gz() {
        let state = state("sx-backups-list");
        let dir = backups_dir(&state);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.com-20261122-120000.tar.gz"), b"12345").unwrap();
        fs::write(dir.join("a.com-20261122-130000.tar.gz"), b"123").unwrap();
        fs::write(dir.join("b.com-20261122-120000.tar.gz"), b"x").unwrap();
        fs::write(dir.join("a.com-notes.txt"), b"x").unwrap();
        fs::write(dir.join("a.com-bad..name.tar.gz"), b"x").unwrap();
        fs::create_dir_all(dir.join("a.com-20261122-140000.tar.gz")).unwrap();

        let Json(v) = list_backups(State(state.clone()), auth(), Path("a.com".into()))
            .await
            .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{v}");
        // created_at 同秒时用文件名倒序，130000 在前。
        assert_eq!(items[0]["file"], "a.com-20261122-130000.tar.gz");
        assert_eq!(items[0]["bytes"], 3);
        assert!(items[0]["created_at"].as_i64().unwrap() > 0);
        assert_eq!(items[1]["file"], "a.com-20261122-120000.tar.gz");
        assert_eq!(items[1]["bytes"], 5);
        let _ = fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn backup_then_list_contains_exactly_config_and_referenced_snippet() {
        let st = state("sx-backup-create");
        let st = with_engine(st, Arc::new(SystemRunner::new()));
        write_site(&st, "a.com", &["shared"]);
        write_snippet(&st, "shared");
        write_snippet(&st, "unused");

        let Json(v) = create_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Query(BackupsQuery { dry_run: None }),
        )
        .await
        .unwrap();
        assert_eq!(v["run"]["status"], "ok", "{v}");
        assert_eq!(v["run"]["playbook_id"], "site_backup");

        let files = backup_files(&st, "a.com");
        assert_eq!(files.len(), 1, "{files:?}");
        let archive = backups_dir(&st).join(&files[0]);
        assert_eq!(
            tar_entries(&archive),
            vec![
                "sites-available/a.com.conf".to_string(),
                "snippets/shared.conf".to_string()
            ],
            "只含配置与被引用片段，不含未引用片段/证书/站点文件/日志"
        );

        let Json(list) = list_backups(State(st.clone()), auth(), Path("a.com".into()))
            .await
            .unwrap();
        assert_eq!(list["items"][0]["file"], files[0].as_str());
        assert!(list["items"][0]["bytes"].as_u64().unwrap() > 0);
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn external_site_backup_returns_a_failed_run_not_a_tar() {
        let st = state("sx-backup-external");
        let st = with_engine(st, Arc::new(SystemRunner::new()));
        let avail = site_root(&st).join("sites-available");
        fs::create_dir_all(&avail).unwrap();
        fs::write(
            avail.join("hand.com.conf"),
            "server { server_name hand.com; }\n",
        )
        .unwrap();

        let Json(v) = create_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path("hand.com".into()),
            Query(BackupsQuery { dry_run: None }),
        )
        .await
        .unwrap();
        assert_eq!(v["run"]["status"], "failed", "{v}");
        let report = v["run"]["report"].as_array().unwrap();
        let text = report
            .iter()
            .filter_map(|s| s["error"].as_str().or_else(|| s["text"].as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("zaobot-meta"), "{text}");
        assert!(backup_files(&st, "hand.com").is_empty(), "不能留下 tar");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn backup_dry_run_query_writes_nothing() {
        let st = state("sx-backup-dry");
        let st = with_engine(st, Arc::new(SystemRunner::new()));
        write_site(&st, "a.com", &[]);

        let Json(v) = create_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Query(BackupsQuery {
                dry_run: Some("1".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["run"]["status"], "dry_run", "{v}");
        assert_eq!(v["run"]["dry_run"], true);
        let plan = v["run"]["report"][0]["plan"].as_array().unwrap();
        assert!(
            plan.iter()
                .any(|p| p.as_str().unwrap_or("").starts_with("tar -czf ")),
            "{plan:?}"
        );
        assert!(backup_files(&st, "a.com").is_empty(), "预演不能落盘");

        let err = create_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Query(BackupsQuery {
                dry_run: Some("maybe".into()),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn restore_success_restores_config_keeps_pre_restore_and_orders_nginx_calls() {
        let runner = Arc::new(MixedRunner::new());
        let st = state("sx-restore-ok");
        let st = with_engine(st, runner.clone());
        write_site(&st, "a.com", &["shared"]);
        write_snippet(&st, "shared");
        let avail = site_root(&st).join("sites-available");
        let original = fs::read_to_string(avail.join("a.com.conf")).unwrap();

        let _ = create_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Query(BackupsQuery { dry_run: None }),
        )
        .await
        .unwrap();
        let file = backup_files(&st, "a.com").pop().unwrap();
        fs::write(
            avail.join("a.com.conf"),
            "server { listen 8080; } # modified\n",
        )
        .unwrap();

        let Json(v) = restore(
            State(st.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Json(RestoreReq {
                password: Some(PASSWORD.into()),
                file: file.clone(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["run"]["status"], "ok", "{v}");
        assert_eq!(
            fs::read_to_string(avail.join("a.com.conf")).unwrap(),
            original,
            "恢复必须把配置覆盖回备份版本"
        );
        let pre = backup_files(&st, "a.com")
            .into_iter()
            .find(|n| n.contains("-pre-restore.tar.gz"))
            .expect("恢复前必须留下 pre-restore 备份");
        let restored_pre = backups_dir(&st).join(&pre);
        let pre_text = std::process::Command::new("tar")
            .args([
                "-xOzf",
                restored_pre.to_str().unwrap(),
                "sites-available/a.com.conf",
            ])
            .output()
            .unwrap();
        assert!(pre_text.status.success());
        assert!(
            String::from_utf8_lossy(&pre_text.stdout).contains("# modified"),
            "pre-restore 里必须是恢复前的（被改过的）配置"
        );

        let report = v["run"]["report"].as_array().unwrap();
        let steps: Vec<&str> = report
            .iter()
            .map(|s| s["action"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(
            steps,
            vec!["site_restore", "nginx_test", "nginx_reload", "require_path"]
        );
        let calls = runner.calls();
        let at = |needle: &str| {
            calls
                .iter()
                .position(|c| c.contains(needle))
                .unwrap_or_else(|| panic!("缺少调用 {needle}：{calls:?}"))
        };
        assert!(at("nginx -t") < at("systemctl reload nginx"));
        assert!(at("systemctl reload nginx") < at("systemctl is-active nginx"));
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn restore_failure_is_400_with_the_run_and_pre_restore_path() {
        let st = state("sx-restore-fail");
        let st = with_engine(st, Arc::new(SystemRunner::new()));
        write_site(&st, "a.com", &[]);
        let dir = backups_dir(&st);
        fs::create_dir_all(&dir).unwrap();
        let bad = "a.com-20261122-120000.tar.gz";
        fs::write(dir.join(bad), b"not a tar").unwrap();

        let err = restore(
            State(st.clone()),
            auth(),
            ip(),
            Path("a.com".into()),
            Json(RestoreReq {
                password: Some(PASSWORD.into()),
                file: bad.into(),
            }),
        )
        .await
        .unwrap_err();
        let RestoreError::FailedRun(run) = err else {
            panic!("恢复失败必须是带 run 的 400");
        };
        let report = run["report"].as_array().unwrap();
        let text = report
            .iter()
            .filter_map(|s| s["error"].as_str().or_else(|| s["text"].as_str()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.contains("pre-restore.tar.gz"), "{text}");
        assert!(text.contains("未自动还原"), "{text}");
        assert!(
            backup_files(&st, "a.com")
                .iter()
                .any(|n| n.contains("-pre-restore.tar.gz")),
            "失败前生成的 pre-restore 必须还在"
        );

        let resp = RestoreError::FailedRun(run).into_response();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn backup_file_names_with_traversal_are_400_before_a_run() {
        let st = state("sx-restore-traversal");
        let st = with_engine(st, Arc::new(SystemRunner::new()));
        for bad in [
            "../escape.tar.gz",
            "a/b.tar.gz",
            "..",
            "a..b.tar.gz",
            "x y.tar.gz",
        ] {
            let err = restore(
                State(st.clone()),
                auth(),
                ip(),
                Path("a.com".into()),
                Json(RestoreReq {
                    password: Some(PASSWORD.into()),
                    file: bad.to_string(),
                }),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, RestoreError::Api(ApiError::BadRequest(_))),
                "{bad} 应当 400"
            );

            let err = delete_backup(
                State(st.clone()),
                auth(),
                ip(),
                Path(("a.com".into(), bad.to_string())),
                Json(DeleteBackupReq {
                    confirm: bad.to_string(),
                }),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, ApiError::BadRequest(_)), "{bad} 应当 400");
        }
        assert!(!site_root(&st).join("escape.tar.gz").exists());
        assert!(
            !st.cfg.data_dir.join("backups").join("sites").exists()
                || fs::read_dir(st.cfg.data_dir.join("backups").join("sites"))
                    .map(|d| d.count())
                    .unwrap_or(0)
                    == 0,
            "非法文件名不能落盘"
        );
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn delete_backup_requires_the_exact_confirm_and_audits() {
        let st = state("sx-backup-delete");
        let dir = backups_dir(&st);
        fs::create_dir_all(&dir).unwrap();
        let name = "a.com-20261122-120000.tar.gz";
        fs::write(dir.join(name), b"x").unwrap();

        let err = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("a.com".into(), name.into())),
            Json(DeleteBackupReq {
                confirm: "other.tar.gz".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert!(dir.join(name).exists(), "confirm 不匹配不能删");

        let Json(v) = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("a.com".into(), name.into())),
            Json(DeleteBackupReq {
                confirm: name.into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(!dir.join(name).exists());
        let audit = st.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|r| r.action == "file_delete")
            .expect("删备份必须审计");
        assert_eq!(
            row.detail.as_deref(),
            Some("site_backup:a.com/a.com-20261122-120000.tar.gz")
        );

        let err = delete_backup(
            State(st.clone()),
            auth(),
            ip(),
            Path(("a.com".into(), name.into())),
            Json(DeleteBackupReq {
                confirm: name.into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn eleven_real_backups_keep_only_ten() {
        let st = state("sx-backup-retention");
        let st = with_engine(st, Arc::new(SystemRunner::new()));
        write_site(&st, "a.com", &[]);

        let mut stamps = Vec::new();
        for _ in 0..11 {
            let Json(v) = create_backup(
                State(st.clone()),
                auth(),
                ip(),
                Path("a.com".into()),
                Query(BackupsQuery { dry_run: None }),
            )
            .await
            .unwrap();
            assert_eq!(v["run"]["status"], "ok", "{v}");
            stamps.push(backup_files(&st, "a.com"));
        }

        let left = backup_files(&st, "a.com");
        assert_eq!(left.len(), 10, "11 次备份后只留 10 份：{left:?}");
        // 第一份（无碰撞后缀）最旧，应被删；同秒的第 10 个后缀还在。
        let first_batch = &stamps[0];
        assert_eq!(first_batch.len(), 1);
        assert!(
            !left.contains(&first_batch[0]),
            "最旧的一份应被清理：{}",
            first_batch[0]
        );
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn backup_routes_require_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = crate::build_router(state("sx-backup-auth"));
        let cases = [
            ("GET", "/api/sites/a.com/backups"),
            ("POST", "/api/sites/a.com/backups"),
            ("POST", "/api/sites/a.com/backups/a.com-1.tar.gz/verify"),
            ("POST", "/api/sites/a.com/restore"),
            ("DELETE", "/api/sites/a.com/backups/a.com-1.tar.gz"),
        ];
        for (method, uri) in cases {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from("{}"))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri} 必须先过鉴权"
            );
        }
    }

    // ---------------- 备份完整性校验（C27-04，只读） ----------------

    fn write_verify_backup(st: &AppState, name: &str, bytes: &[u8]) -> PathBuf {
        let dir = backups_dir(st);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }

    #[tokio::test]
    async fn verify_site_backup_runs_only_fixed_tar_and_reports_entries() {
        let runner = Arc::new(
            MockRunner::new().stub_ok("tar", "sites-available/a.com.conf\nsnippets/shared.conf\n"),
        );
        let st = state("sx-verify-ok").with_runner(runner.clone());
        let name = "a.com-20261206-120000.tar.gz";
        let path = write_verify_backup(&st, name, b"fake tar bytes");

        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), name.into())),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true, "{v}");
        assert_eq!(v["file"], name);
        assert_eq!(v["bytes"], b"fake tar bytes".len() as u64);
        assert_eq!(v["entries"], 2);
        assert_eq!(v["note"], "");

        // 固定 argv、30 秒、无 shell：specs 里只有一条 `tar -tzf <path>`。
        let specs = runner.specs();
        assert_eq!(specs.len(), 1, "校验只能跑一条命令：{specs:?}");
        assert_eq!(specs[0].program, "tar");
        assert_eq!(
            specs[0].args,
            vec![
                "-tzf".to_string(),
                path.canonicalize().unwrap().to_string_lossy().to_string()
            ]
        );
        assert_eq!(specs[0].timeout, Duration::from_secs(30));
        assert!(path.exists(), "校验不能删除或改动备份文件");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn verify_site_backup_empty_corrupt_or_missing_tar_is_200_ok_false() {
        let name = "a.com-20261206-120000.tar.gz";

        // tar 退出 0 但没有任何条目（空归档）。
        let runner = Arc::new(MockRunner::new().stub_ok("tar", "\n\n"));
        let st = state("sx-verify-empty").with_runner(runner);
        write_verify_backup(&st, name, b"empty tar");
        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), name.into())),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert_eq!(v["entries"], 0);
        assert!(!v["note"].as_str().unwrap().is_empty());
        let _ = fs::remove_dir_all(&st.cfg.data_dir);

        // tar 非零退出：损坏 / 非 tar 文件。
        let runner = Arc::new(
            MockRunner::new().stub("tar", CmdOutput::fail(2, "gzip: stdin: not in gzip format")),
        );
        let st = state("sx-verify-bad").with_runner(runner);
        write_verify_backup(&st, name, b"not a tar");
        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), name.into())),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert!(v["note"].as_str().unwrap().contains("tar"), "{v}");
        assert!(backups_dir(&st).join(name).exists(), "坏归档也要保留");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);

        // tar 不可用：MockRunner 没有打桩 → 执行器返回 Unavailable。
        let st = state("sx-verify-no-tar").with_runner(Arc::new(MockRunner::new()));
        write_verify_backup(&st, name, b"x");
        let Json(v) = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), name.into())),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], false, "{v}");
        assert!(v["note"].as_str().unwrap().contains("tar 不可用"), "{v}");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn verify_site_backup_rejects_bad_names_directories_and_missing_files() {
        let st = state("sx-verify-names").with_runner(Arc::new(MockRunner::new()));
        let dir = backups_dir(&st);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.com-1.tar.gz"), b"x").unwrap();

        // 错误前缀 / 后缀 / 穿越：400，且不跑命令。
        for bad in [
            "b.com-1.tar.gz",
            "a.com-1.tar",
            "a.com-1.tar.bz2",
            "../a.com-1.tar.gz",
            "a..b.tar.gz",
            "a.com-1.tar.gz/../../x",
        ] {
            let err = verify_backup(
                State(st.clone()),
                auth(),
                Path(("a.com".into(), bad.into())),
            )
            .await
            .unwrap_err();
            assert!(matches!(err, ApiError::BadRequest(_)), "{bad} 应当 400");
        }

        // 目录冒充备份文件：400。
        let as_dir = "a.com-20261206-dir.tar.gz";
        fs::create_dir_all(dir.join(as_dir)).unwrap();
        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), as_dir.into())),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert!(dir.join(as_dir).is_dir(), "目录不能被当成备份处理");

        // 合法名字但文件不存在：404。
        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), "a.com-20991231-000000.tar.gz".into())),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn verify_site_backup_rejects_a_symlink_and_a_symlinked_backups_dir() {
        use std::os::unix::fs::symlink;

        // 1) 备份文件名本身是软链：400，不跟随、不执行 tar。
        let runner = Arc::new(MockRunner::new().stub_ok("tar", "x\n"));
        let st = state("sx-verify-symlink").with_runner(runner.clone());
        let dir = backups_dir(&st);
        fs::create_dir_all(&dir).unwrap();
        let outside = st.cfg.data_dir.join("outside-target.tar.gz");
        fs::write(&outside, b"keep").unwrap();
        let name = "a.com-20261206-120000.tar.gz";
        symlink(&outside, dir.join(name)).unwrap();

        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), name.into())),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert!(outside.exists(), "软链目标不能被删或改");
        assert!(runner.specs().is_empty(), "软链不能进入 tar");
        let _ = fs::remove_dir_all(&st.cfg.data_dir);

        // 2) 备份目录本身是软链（canonicalize 越界）：400。
        let st = state("sx-verify-escape").with_runner(Arc::new(MockRunner::new()));
        let outside_dir = st.cfg.data_dir.join("outside-sites");
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(outside_dir.join(name), b"x").unwrap();
        let dir = backups_dir(&st);
        fs::create_dir_all(dir.parent().unwrap()).unwrap();
        symlink(&outside_dir, &dir).unwrap();

        let err = verify_backup(
            State(st.clone()),
            auth(),
            Path(("a.com".into(), name.into())),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(_)),
            "备份目录是软链必须拒绝：{err:?}"
        );
        let _ = fs::remove_dir_all(&st.cfg.data_dir);
    }
}
