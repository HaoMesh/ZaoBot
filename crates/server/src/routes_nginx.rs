//! Nginx 管理接口：只读概览、配置读写、负载、错误日志与版本列表。
//!
//! 与站点页的区别：这里管理**整台机器的 Nginx**，包括宿主 `/etc/nginx`
//! 与 ZaoBot 自己 `{data_dir}/nginx` 下的站点配置。所有写路径都必须先过
//! 文件策略（HostConfig 再认证）与 `nginx -t`；测试不通过自动回滚。
//!
//! 配置写入口没有直接拼 `apt`/`systemctl`：它只写文件，用探测到的实例二进制
//! 与主配置跑 `nginx -t`，需要重载时通过同一实例绑定的 systemd unit 重载。
//! 身份不完整时写操作直接失败，绝不回退到裸 `nginx` 或固定单元名。
//! 卸载 Nginx 走 `runtime_remove` 剧本，不在本模块里直接执行包管理器。
//!
//! 读取的配置文件必须是初始化时从探测结果推导出来的白名单：主配置、
//! 配置根下的 `.conf`、`sites-available/sites-enabled`、ZaoBot 站点目录。
//! 不接受任意绝对路径；软链会先 canonicalize，再检查是否落在白名单根内。

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};
use zaobot_discover::{Component, NginxIdentity};
use zaobot_playbook::runtimes::{DistroFamily, OsRelease};

use crate::auth::{AuthUser, ClientIp};
use crate::error::ApiError;
use crate::state::AppState;

const TEST_TIMEOUT: Duration = Duration::from_secs(30);
const RELOAD_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONFIG_BYTES: u64 = zaobot_files::MAX_TEXT_BYTES;
const MAX_CONFIG_FILES: usize = 200;
const MAX_LOG_BYTES: u64 = 512 * 1024;
const DEFAULT_LOG_LINES: usize = 200;
const MAX_LOG_LINES: usize = 1000;

#[derive(Debug, Clone, Serialize)]
pub struct ConfigFile {
    pub path: String,
    pub name: String,
    pub scope: String,
    pub enabled: bool,
    pub editable: bool,
    pub bytes: u64,
    pub mtime: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SettingsView {
    pub worker_processes: Option<String>,
    pub worker_connections: Option<String>,
    pub keepalive_timeout: Option<String>,
    pub client_max_body_size: Option<String>,
    pub gzip: Option<String>,
    pub gzip_min_length: Option<String>,
    pub gzip_comp_level: Option<String>,
    pub server_names_hash_bucket_size: Option<String>,
    pub client_header_buffer_size: Option<String>,
    pub client_body_buffer_size: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct NginxPaths {
    installed: bool,
    running: bool,
    version: Option<String>,
    /// 只读概览继续展示探测到的二进制路径。
    binary: Option<String>,
    main_config: Option<PathBuf>,
    config_root: Option<PathBuf>,
    site_dir: Option<PathBuf>,
    zaobot_available: PathBuf,
    zaobot_enabled: PathBuf,
    /// 校验与重载共用的实例身份；缺字段时写操作明确失败。
    identity: Option<NginxIdentity>,
    identity_error: Option<String>,
}

impl NginxPaths {
    fn from_component(component: Option<&Component>, data_dir: &Path) -> Self {
        let zaobot_root = data_dir.join("nginx");
        let mut paths = Self {
            zaobot_available: zaobot_root.join("sites-available"),
            zaobot_enabled: zaobot_root.join("sites-enabled"),
            ..Self::default()
        };
        let Some(component) = component else {
            return paths;
        };
        paths.installed = component.present;
        paths.running = component.running.unwrap_or(false);
        paths.version = component.version.clone();
        paths.binary = component.binary.clone();
        paths.main_config = component.main_config.as_deref().map(PathBuf::from);
        paths.config_root = component.config_root.as_deref().map(PathBuf::from);
        paths.site_dir = component.site_dir.as_deref().map(PathBuf::from);
        match NginxIdentity::from_component(component) {
            Ok(identity) => paths.identity = Some(identity),
            Err(error) => paths.identity_error = Some(error),
        }
        paths
    }

    /// 写操作前取实例身份；只读接口不调用它。
    fn require_identity(&self) -> Result<&NginxIdentity, ApiError> {
        let identity = self.identity.as_ref().ok_or_else(|| {
            ApiError::BadRequest(
                self.identity_error
                    .clone()
                    .unwrap_or_else(|| "nginx 实例身份不完整，已拒绝保存配置。".into()),
            )
        })?;
        identity
            .ensure_matches_unit()
            .map_err(ApiError::BadRequest)?;
        Ok(identity)
    }

    fn config_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        for root in [
            self.config_root.as_deref(),
            self.site_dir.as_deref(),
            Some(self.zaobot_available.as_path()),
            Some(self.zaobot_enabled.as_path()),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(real) = fs::canonicalize(root) {
                if real.is_dir() && !roots.contains(&real) {
                    roots.push(real);
                }
            }
        }
        roots
    }

    fn allowed_roots(&self) -> Vec<PathBuf> {
        let mut roots = self.config_roots();
        if let Some(main) = &self.main_config
            && let Some(parent) = main.parent()
            && let Ok(real) = fs::canonicalize(parent)
            && !roots.contains(&real)
        {
            roots.push(real);
        }
        roots
    }

    fn list_configs(&self) -> Vec<ConfigFile> {
        if !self.installed {
            return Vec::new();
        }
        let roots = self.config_roots();
        let mut out = Vec::new();
        let mut seen: HashMap<PathBuf, usize> = HashMap::new();

        if let Some(main) = &self.main_config {
            push_config(&mut out, &mut seen, main, "main", true, &roots);
        }

        let mut dirs: Vec<(PathBuf, &str, bool)> = Vec::new();
        if let Some(root) = &self.config_root {
            dirs.push((root.clone(), "conf", true));
            dirs.push((root.join("conf.d"), "conf", true));
            dirs.push((root.join("sites-enabled"), "site", true));
            dirs.push((root.join("sites-available"), "site", false));
        }
        if let Some(site_dir) = &self.site_dir {
            let enabled = site_dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.contains("enabled"));
            dirs.push((site_dir.clone(), "site", enabled));
        }
        dirs.push((self.zaobot_enabled.clone(), "zaobot-site", true));
        dirs.push((self.zaobot_available.clone(), "zaobot-site", false));

        let mut seen_dirs = HashSet::new();
        for (dir, scope, enabled) in dirs {
            let Ok(real_dir) = fs::canonicalize(&dir) else {
                continue;
            };
            if !seen_dirs.insert(real_dir.clone()) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&real_dir) else {
                continue;
            };
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| is_conf_name(path))
                .collect();
            paths.sort();
            for path in paths {
                if out.len() >= MAX_CONFIG_FILES {
                    break;
                }
                let enabled = enabled || is_enabled_link(&path);
                push_config(&mut out, &mut seen, &path, scope, enabled, &roots);
            }
        }
        out.sort_by(|a, b| {
            scope_rank(&a.scope)
                .cmp(&scope_rank(&b.scope))
                .then_with(|| a.path.cmp(&b.path))
        });
        out
    }
}

fn scope_rank(scope: &str) -> u8 {
    match scope {
        "main" => 0,
        "conf" => 1,
        "site" => 2,
        "zaobot-site" => 3,
        _ => 4,
    }
}

fn is_conf_name(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("conf"))
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "nginx.conf")
}

fn is_enabled_link(path: &Path) -> bool {
    path.parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.contains("enabled"))
}

fn push_config(
    out: &mut Vec<ConfigFile>,
    seen: &mut HashMap<PathBuf, usize>,
    path: &Path,
    scope: &str,
    enabled: bool,
    roots: &[PathBuf],
) {
    let Ok(real) = fs::canonicalize(path) else {
        return;
    };
    if !real.is_file() || !roots.iter().any(|root| real.starts_with(root)) {
        return;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let meta = fs::metadata(&real).ok();
    let bytes = meta.as_ref().map(|meta| meta.len()).unwrap_or(0);
    let mtime = meta
        .as_ref()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    if let Some(index) = seen.get(&real).copied() {
        if enabled && !out[index].enabled {
            out[index].enabled = true;
        }
        return;
    }
    seen.insert(real.clone(), out.len());
    out.push(ConfigFile {
        path: real.to_string_lossy().into_owned(),
        name: name.to_string(),
        scope: scope.to_string(),
        enabled,
        editable: true,
        bytes,
        mtime,
    });
}

fn resolve_allowed_config(paths: &NginxPaths, raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() || !Path::new(raw).is_absolute() {
        return Err("配置路径必须是绝对路径".into());
    }
    let real = fs::canonicalize(raw).map_err(|e| format!("配置不存在或不可读：{e}"))?;
    if !real.is_file() {
        return Err("配置路径不是普通文件".into());
    }
    if !is_conf_name(&real) {
        return Err("只允许打开 Nginx 配置文件（*.conf 或 nginx.conf）".into());
    }
    let roots = paths.allowed_roots();
    if roots.is_empty() || !roots.iter().any(|root| real.starts_with(root)) {
        return Err("配置路径不在 ZaoBot 识别的 Nginx 配置目录内".into());
    }
    Ok(real)
}

fn read_settings(text: &str) -> SettingsView {
    SettingsView {
        worker_processes: directive_value(text, "worker_processes"),
        worker_connections: directive_value(text, "worker_connections"),
        keepalive_timeout: directive_value(text, "keepalive_timeout"),
        client_max_body_size: directive_value(text, "client_max_body_size"),
        gzip: directive_value(text, "gzip"),
        gzip_min_length: directive_value(text, "gzip_min_length"),
        gzip_comp_level: directive_value(text, "gzip_comp_level"),
        server_names_hash_bucket_size: directive_value(text, "server_names_hash_bucket_size"),
        client_header_buffer_size: directive_value(text, "client_header_buffer_size"),
        client_body_buffer_size: directive_value(text, "client_body_buffer_size"),
    }
}

/// 从主配置里取一个简单指令的值。忽略注释行；只接受「指令 + 空白 + 值 + ;」
/// 这种最常见写法；复杂写法（变量、多行块）留给配置文件页手改。
pub fn directive_value(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or("");
        for segment in code.split(';') {
            let segment = segment.trim();
            let mut from = 0;
            while let Some(offset) = segment[from..].find(name) {
                let pos = from + offset;
                let before_ok = pos == 0
                    || !segment[..pos]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                let rest = &segment[pos + name.len()..];
                if before_ok && rest.starts_with(char::is_whitespace) {
                    let value = rest.trim();
                    if !value.is_empty() {
                        return Some(value.to_string());
                    }
                }
                from = pos + name.len();
            }
        }
    }
    None
}
fn file_error(e: zaobot_files::FileError) -> Response {
    crate::routes_files::FilesError::from(e).into_response()
}

pub async fn overview(State(state): State<AppState>, AuthUser(_): AuthUser) -> Response {
    let inventory = crate::routes_env::snapshot(&state).await;
    let component = inventory.get("nginx").cloned();
    let paths = NginxPaths::from_component(component.as_ref(), &state.cfg.data_dir);
    let configs = paths.list_configs();
    let main_text = paths
        .main_config
        .as_ref()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let settings = read_settings(&main_text);
    let error_log = error_log_path(&main_text, &state.cfg.data_dir);
    let notes = component
        .as_ref()
        .map(|component| component.notes.clone())
        .unwrap_or_default();
    let family = OsRelease::read_system()
        .map(|os| os.family())
        .unwrap_or(DistroFamily::Unknown);

    Json(json!({
        "installed": paths.installed,
        "running": paths.running,
        "version": paths.version,
        "binary": paths.binary,
        "main_config": paths.main_config.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "config_root": paths.config_root.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "site_dir": paths.site_dir.as_ref().map(|path| path.to_string_lossy().into_owned()),
        "zaobot_site_dir": paths.zaobot_available.to_string_lossy(),
        "distro": inventory.distro,
        "family": family.as_str(),
        "configs": configs,
        "settings": settings,
        "logs": {
            "error_log": error_log.as_ref().map(|path| path.to_string_lossy().into_owned()),
            "error_log_exists": error_log.as_ref().is_some_and(|path| path.is_file()),
        },
        "notes": notes,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct ConfigQuery {
    pub path: String,
}

pub async fn read_config(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<ConfigQuery>,
) -> Response {
    let inventory = crate::routes_env::snapshot(&state).await;
    let component = inventory.get("nginx").cloned();
    let paths = NginxPaths::from_component(component.as_ref(), &state.cfg.data_dir);
    let path = match resolve_allowed_config(&paths, &query.path) {
        Ok(path) => path,
        Err(message) => return ApiError::BadRequest(message).into_response(),
    };
    match state.files.read_text(&path, MAX_CONFIG_BYTES) {
        Ok(file) => Json(json!({
            "path": path.to_string_lossy(),
            "content": file.content,
            "size": file.size,
            "mtime": file.mtime,
            "rev": file.rev,
            "access": file.access,
        }))
        .into_response(),
        Err(error) => file_error(error),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigExpect {
    pub rev: String,
    pub mtime: i64,
    pub size: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigWriteRequest {
    pub path: String,
    pub content: String,
    pub expect: Option<ConfigExpect>,
    #[serde(default)]
    pub reload: bool,
}

pub async fn write_config(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(req): Json<ConfigWriteRequest>,
) -> Response {
    let inventory = crate::routes_env::snapshot(&state).await;
    let component = inventory.get("nginx").cloned();
    let paths = NginxPaths::from_component(component.as_ref(), &state.cfg.data_dir);
    let identity = match paths.require_identity() {
        Ok(identity) => identity,
        Err(error) => return error.into_response(),
    };
    let path = match resolve_allowed_config(&paths, &req.path) {
        Ok(path) => path,
        Err(message) => return ApiError::BadRequest(message).into_response(),
    };
    if req.content.len() as u64 > MAX_CONFIG_BYTES {
        return ApiError::BadRequest("配置超过 2 MB，拒绝通过编辑器写入".into()).into_response();
    }
    if let Err(error) =
        crate::routes_files::check_reauth(&state, &who, &ip, &headers, &[&path], "write")
    {
        return error.into_response();
    }
    let expected = req.expect.as_ref().map(|expect| zaobot_files::Expect {
        rev: expect.rev.clone(),
        mtime: expect.mtime,
        size: expect.size,
    });
    if expected.is_none() {
        return ApiError::BadRequest("保存配置必须带 expect（rev/mtime/size）".into())
            .into_response();
    }

    let fs = state.files.clone();
    let backup_dir = fs.backup_dir();
    let write_path = path.clone();
    let content = req.content.clone();
    let old = match fs.read_text(&path, MAX_CONFIG_BYTES) {
        Ok(file) => file,
        Err(error) => return file_error(error),
    };
    let outcome = match tokio::task::spawn_blocking(move || {
        fs.write_text(&write_path, &content, expected.as_ref(), &backup_dir)
    })
    .await
    {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(error)) => return file_error(error),
        Err(error) => {
            return ApiError::Internal(format!("配置写入任务失败：{error}")).into_response();
        }
    };

    let test = run_nginx_test(&state, &path, identity).await;
    if let Err(test_error) = &test {
        // 回滚到保存前内容。回滚失败必须明确报告，不能只说「测试失败」。
        let rollback =
            rollback_config(&state, &path, &old.content, &state.files.backup_dir()).await;
        let mut message = format!("nginx -t 未通过，配置已自动回滚：{test_error}");
        if let Err(rollback_error) = rollback {
            message.push_str(&format!("；回滚失败：{rollback_error}"));
        }
        return ApiError::BadRequest(message).into_response();
    }
    let test_output = test.unwrap_or_default();

    let mut reloaded = false;
    let mut note = None;
    if req.reload {
        let unit = &identity.service_unit;
        match state
            .runner
            .run("systemctl", &identity.reload_args(), RELOAD_TIMEOUT)
            .await
        {
            Ok(out) if out.success() => reloaded = true,
            Ok(out) => {
                note = Some(format!(
                    "配置已保存并通过校验，但 nginx 重载失败：{}",
                    output_line(&out)
                ));
            }
            Err(error) => {
                note = Some(format!(
                    "配置已保存并通过校验，但无法执行 systemctl reload {unit}：{error}"
                ));
            }
        }
    }

    if let Err(error) = state.db.audit(
        None,
        Some(&who.username),
        Some(&ip),
        "nginx_config_write",
        Some(&format!(
            "{}（{} 字节{}{}）",
            path.display(),
            req.content.len(),
            if outcome.backup.is_some() {
                "，已备份"
            } else {
                ""
            },
            if reloaded { "，已重载" } else { "" }
        )),
    ) {
        tracing::warn!(error = %error, "记录 nginx 配置写入审计失败");
    }

    let meta = fs::metadata(&path).ok();
    Json(json!({
        "path": path.to_string_lossy(),
        "rev": outcome.rev,
        "mtime": meta
            .as_ref()
            .and_then(|meta| meta.modified().ok())
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0),
        "size": meta.as_ref().map(|meta| meta.len()).unwrap_or(req.content.len() as u64),
        "backup": outcome.backup.map(|path| path.to_string_lossy().into_owned()),
        "tested": true,
        "test_output": test_output,
        "reloaded": reloaded,
        "note": note,
    }))
    .into_response()
}

async fn rollback_config(
    state: &AppState,
    path: &Path,
    content: &str,
    backup_dir: &Path,
) -> Result<(), String> {
    let fs = state.files.clone();
    let path = path.to_path_buf();
    let content = content.to_string();
    let backup_dir = backup_dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let current = fs
            .read_text(&path, MAX_CONFIG_BYTES)
            .map_err(|e| e.to_string())?;
        let expect = zaobot_files::Expect {
            rev: current.rev,
            mtime: current.mtime,
            size: current.size,
        };
        fs.write_text(&path, &content, Some(&expect), &backup_dir)
            .map(|_| ())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("回滚任务失败：{e}"))?
}

async fn run_nginx_test(
    state: &AppState,
    path: &Path,
    identity: &NginxIdentity,
) -> Result<String, String> {
    match state
        .runner
        .run(&identity.binary, &identity.test_args(), TEST_TIMEOUT)
        .await
    {
        Ok(out) if out.success() => Ok(output_line(&out)),
        Ok(out) => Err(format!("{}（配置：{}）", output_line(&out), path.display())),
        Err(error) => Err(format!("无法执行 {} -t：{error}", identity.binary)),
    }
}

fn output_line(out: &zaobot_tools::CmdOutput) -> String {
    let text = if out.stderr.trim().is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    let line = text.lines().next().unwrap_or("").trim();
    if line.is_empty() {
        if out.code == 0 {
            String::new()
        } else {
            format!("退出码 {}", out.code)
        }
    } else {
        line.chars().take(500).collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct NginxVersionRow {
    pub version: String,
    pub repository: String,
}

fn parse_apt_madison(text: &str) -> Vec<NginxVersionRow> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    for line in text.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() < 2 {
            continue;
        }
        let version = parts[1].trim();
        if version.is_empty() || !seen.insert(version.to_string()) {
            continue;
        }
        rows.push(NginxVersionRow {
            version: version.to_string(),
            repository: parts
                .get(2)
                .map(|value| value.trim().to_string())
                .unwrap_or_default(),
        });
    }
    rows
}

pub async fn versions(State(state): State<AppState>, AuthUser(_): AuthUser) -> Response {
    let inventory = crate::routes_env::snapshot(&state).await;
    let component = inventory.get("nginx").cloned();
    let paths = NginxPaths::from_component(component.as_ref(), &state.cfg.data_dir);
    let family = OsRelease::read_system()
        .map(|os| os.family())
        .unwrap_or(DistroFamily::Unknown);
    let mut note: Option<String> = None;
    let mut rows = Vec::new();
    let mut current_package = None;

    if matches!(family, DistroFamily::Debian | DistroFamily::Ubuntu) {
        match state
            .runner
            .run(
                "apt-cache",
                &["madison".into(), "nginx".into()],
                Duration::from_secs(30),
            )
            .await
        {
            Ok(out) if out.success() => rows = parse_apt_madison(&out.stdout),
            Ok(out) => {
                note = Some(format!("读取 apt 版本列表失败：{}", output_line(&out)));
            }
            Err(error) => {
                note = Some(format!("无法执行 apt-cache：{error}"));
            }
        }
        if let Ok(out) = state
            .runner
            .run(
                "dpkg-query",
                &["-W".into(), "-f=${Version}".into(), "nginx".into()],
                Duration::from_secs(10),
            )
            .await
            && out.success()
        {
            let value = out.stdout.trim();
            if !value.is_empty() {
                current_package = Some(value.to_string());
            }
        }
    } else {
        note = Some(format!(
            "Nginx 版本切换目前只支持 Debian/Ubuntu 的发行版仓库；当前发行版家族 {}",
            family.as_str()
        ));
    }

    if rows.is_empty() && note.is_none() {
        note = Some("当前 apt 源没有返回可切换的 Nginx 版本。".into());
    }
    Json(json!({
        "supported": matches!(family, DistroFamily::Debian | DistroFamily::Ubuntu) && !rows.is_empty(),
        "current_version": paths.version,
        "current_package": current_package,
        "versions": rows,
        "note": note,
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct LoadQuery {
    #[serde(default)]
    pub lines: Option<String>,
}

fn parse_lines(raw: Option<&str>) -> Result<usize, String> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_LOG_LINES);
    };
    let value: usize = raw.parse().map_err(|_| "lines 必须是整数".to_string())?;
    if value == 0 || value > MAX_LOG_LINES {
        return Err(format!("lines 必须在 1-{MAX_LOG_LINES} 之间"));
    }
    Ok(value)
}

pub async fn load(State(state): State<AppState>, AuthUser(_): AuthUser) -> Response {
    let mut notes = Vec::new();
    let master_pid = match state
        .runner
        .run(
            "systemctl",
            &[
                "show".into(),
                "-p".into(),
                "MainPID".into(),
                "--value".into(),
                "nginx".into(),
            ],
            Duration::from_secs(5),
        )
        .await
    {
        Ok(out) if out.success() => out.stdout.trim().parse::<i64>().ok().filter(|pid| *pid > 0),
        Ok(out) => {
            notes.push(format!("读取 nginx 主进程失败：{}", output_line(&out)));
            None
        }
        Err(error) => {
            notes.push(format!("无法读取 nginx 主进程：{error}"));
            None
        }
    };

    let rows = match state
        .runner
        .run(
            "ps",
            &[
                "-C".into(),
                "nginx".into(),
                "-o".into(),
                "pid=,ppid=,pcpu=,pmem=,rss=,etime=,comm=".into(),
                "--no-headers".into(),
            ],
            Duration::from_secs(5),
        )
        .await
    {
        Ok(out) if out.success() => parse_ps(&out.stdout),
        Ok(out) => {
            notes.push(format!("读取 nginx 进程失败：{}", output_line(&out)));
            Vec::new()
        }
        Err(error) => {
            notes.push(format!("无法读取 nginx 进程：{error}"));
            Vec::new()
        }
    };

    let (established_http, established_https, established_total) = match state
        .runner
        .run(
            "ss",
            &["-Htn".into(), "state".into(), "established".into()],
            Duration::from_secs(5),
        )
        .await
    {
        Ok(out) if out.success() => count_established(&out.stdout),
        Ok(out) => {
            notes.push(format!("读取 TCP 连接失败：{}", output_line(&out)));
            (0, 0, 0)
        }
        Err(error) => {
            notes.push(format!("无法读取 TCP 连接：{error}"));
            (0, 0, 0)
        }
    };

    let worker_count = rows
        .iter()
        .filter(|row| master_pid.is_some_and(|pid| row.ppid == pid))
        .count();
    let cpu_percent = rows.iter().map(|row| row.cpu).sum::<f64>();
    let memory_percent = rows.iter().map(|row| row.mem).sum::<f64>();
    let rss_bytes = rows.iter().map(|row| row.rss_kb).sum::<u64>() * 1024;
    let uptime = rows
        .iter()
        .find(|row| Some(row.pid) == master_pid)
        .or_else(|| rows.first())
        .map(|row| row.etime.clone());

    Json(json!({
        "available": !rows.is_empty(),
        "master_pid": master_pid,
        "worker_count": worker_count,
        "process_count": rows.len(),
        "cpu_percent": cpu_percent,
        "memory_percent": memory_percent,
        "rss_bytes": rss_bytes,
        "uptime": uptime,
        "established_total": established_total,
        "established_http": established_http,
        "established_https": established_https,
        "notes": notes,
    }))
    .into_response()
}

#[derive(Debug)]
struct PsRow {
    pid: i64,
    ppid: i64,
    cpu: f64,
    mem: f64,
    rss_kb: u64,
    etime: String,
}

fn parse_ps(text: &str) -> Vec<PsRow> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 7 {
            continue;
        }
        let Ok(pid) = cols[0].parse::<i64>() else {
            continue;
        };
        let Ok(ppid) = cols[1].parse::<i64>() else {
            continue;
        };
        rows.push(PsRow {
            pid,
            ppid,
            cpu: cols[2].parse().unwrap_or(0.0),
            mem: cols[3].parse().unwrap_or(0.0),
            rss_kb: cols[4].parse().unwrap_or(0),
            etime: cols[5].to_string(),
        });
    }
    rows
}

fn count_established(text: &str) -> (u64, u64, u64) {
    let mut http = 0;
    let mut https = 0;
    let mut total = 0;
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 {
            continue;
        }
        let local = cols[3];
        let Some(port) = local.rsplit(':').next() else {
            continue;
        };
        total += 1;
        match port {
            "80" => http += 1,
            "443" => https += 1,
            _ => {}
        }
    }
    (http, https, total)
}

fn error_log_path(text: &str, data_dir: &Path) -> Option<PathBuf> {
    let configured = directive_value(text, "error_log")
        .and_then(|value| value.split_whitespace().next().map(str::to_string))
        .filter(|value| value.starts_with('/'));
    let data = fs::canonicalize(data_dir).ok();
    let allowed = |path: &Path| {
        path.starts_with("/var/log")
            || path.starts_with("/www")
            || data.as_ref().is_some_and(|root| path.starts_with(root))
    };
    if let Some(path) = configured {
        let candidate = PathBuf::from(path);
        if allowed(&candidate) {
            return Some(candidate);
        }
    }
    Some(PathBuf::from("/var/log/nginx/error.log"))
}

pub async fn error_log(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<LoadQuery>,
) -> Response {
    let lines = match parse_lines(query.lines.as_deref()) {
        Ok(lines) => lines,
        Err(message) => return ApiError::BadRequest(message).into_response(),
    };
    let inventory = crate::routes_env::snapshot(&state).await;
    let paths = NginxPaths::from_component(inventory.get("nginx"), &state.cfg.data_dir);
    let main_text = paths
        .main_config
        .as_ref()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default();
    let path = error_log_path(&main_text, &state.cfg.data_dir)
        .unwrap_or_else(|| PathBuf::from("/var/log/nginx/error.log"));
    let read_path = path.clone();
    let result =
        tokio::task::spawn_blocking(move || tail_lines(&read_path, lines, MAX_LOG_BYTES)).await;
    match result {
        Ok(Ok(text)) => Json(json!({
            "available": true,
            "path": path.to_string_lossy(),
            "text": text,
            "line_count": text.lines().count(),
            "note": null,
        }))
        .into_response(),
        Ok(Err(error)) => Json(json!({
            "available": false,
            "path": path.to_string_lossy(),
            "text": "",
            "line_count": 0,
            "note": format!("读取 Nginx 错误日志失败：{error}"),
        }))
        .into_response(),
        Err(error) => ApiError::Internal(format!("读取日志任务失败：{error}")).into_response(),
    }
}

fn tail_lines(path: &Path, lines: usize, max_bytes: u64) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| format!("{}：{e}", path.display()))?;
    let len = file.metadata().map_err(|e| e.to_string())?.len();
    let start = len.saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start))
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&bytes);
    let mut out: Vec<&str> = text.lines().collect();
    if out.len() > lines {
        out = out[out.len() - lines..].to_vec();
    }
    Ok(out.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::os::unix::fs::symlink;
    use std::sync::Arc;
    use std::time::SystemTime;
    use zaobot_tools::CmdOutput;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-nginx-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn directive_value_ignores_comments_and_other_directives() {
        let text = "# worker_processes 99;\nuser www-data;\nworker_processes auto;\nworker_connections 2048;\n";
        assert_eq!(
            directive_value(text, "worker_processes").as_deref(),
            Some("auto")
        );
        assert_eq!(
            directive_value(text, "worker_connections").as_deref(),
            Some("2048")
        );
        assert_eq!(directive_value(text, "missing"), None);
    }

    #[test]
    fn list_configs_includes_main_confd_and_enabled_site_once() {
        let root = temp_dir("list");
        let confd = root.join("conf.d");
        let available = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        fs::create_dir_all(&confd).unwrap();
        fs::create_dir_all(&available).unwrap();
        fs::create_dir_all(&enabled).unwrap();
        let main = root.join("nginx.conf");
        fs::write(
            &main,
            "worker_processes auto;\nevents { worker_connections 1024; }\n",
        )
        .unwrap();
        fs::write(confd.join("security.conf"), "add_header X-Test 1;\n").unwrap();
        let site = available.join("example.conf");
        fs::write(&site, "server { listen 80; }\n").unwrap();
        symlink(&site, enabled.join("example.conf")).unwrap();

        let paths = NginxPaths {
            installed: true,
            main_config: Some(main.clone()),
            config_root: Some(root.clone()),
            site_dir: Some(enabled.clone()),
            zaobot_available: root.join("zaobot/sites-available"),
            zaobot_enabled: root.join("zaobot/sites-enabled"),
            ..NginxPaths::default()
        };
        let configs = paths.list_configs();
        assert!(configs.iter().any(|file| file.scope == "main"));
        assert!(configs.iter().any(|file| file.name == "security.conf"));
        let sites: Vec<&ConfigFile> = configs.iter().filter(|file| file.scope == "site").collect();
        assert_eq!(
            sites.len(),
            1,
            "enabled 软链与 available 不能重复：{sites:?}"
        );
        assert!(sites[0].enabled);
        assert_eq!(sites[0].name, "example.conf");
        assert!(
            configs
                .iter()
                .all(|file| file.path.starts_with(&root.to_string_lossy().to_string()))
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn apt_madison_parser_keeps_versions_and_repositories() {
        let rows = parse_apt_madison(
            " nginx | 1.26.3-3+deb13u10 | http://deb.debian.org trixie-security/main amd64 Packages
             nginx | 1.26.3-3+deb13u7 | http://deb.debian.org trixie/main amd64 Packages
             nginx | 1.26.3-3+deb13u10 | duplicate repo
",
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].version, "1.26.3-3+deb13u10");
        assert!(rows[0].repository.contains("trixie-security"));
        assert_eq!(rows[1].version, "1.26.3-3+deb13u7");
    }

    #[test]
    fn resolve_allowed_config_rejects_paths_outside_roots() {
        let root = temp_dir("allow");
        let main = root.join("nginx.conf");
        fs::write(&main, "events {}\n").unwrap();
        let paths = NginxPaths {
            installed: true,
            main_config: Some(main.clone()),
            config_root: Some(root.clone()),
            ..NginxPaths::default()
        };
        assert!(resolve_allowed_config(&paths, &main.to_string_lossy()).is_ok());
        assert!(resolve_allowed_config(&paths, "/etc/passwd").is_err());
        assert!(resolve_allowed_config(&paths, "relative.conf").is_err());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn parse_ps_counts_workers_and_connections() {
        let rows = parse_ps(
            "100 1 0.1 0.2 1024 00:01:02 nginx\n101 100 0.3 0.4 2048 00:01:00 nginx\n102 100 0.2 0.1 1024 00:00:59 nginx\n",
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows.iter().filter(|row| row.ppid == 100).count(), 2);
        let (http, https, total) = count_established(
            "ESTAB 0 0 127.0.0.1:80 127.0.0.1:1234\nESTAB 0 0 [::]:443 [::1]:1235\nESTAB 0 0 127.0.0.1:20000 127.0.0.1:1236\n",
        );
        assert_eq!((http, https, total), (1, 1, 3));
    }
    fn auth() -> AuthUser {
        AuthUser(zaobot_core::model::Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    const TEST_NGINX_BIN: &str = "/usr/sbin/nginx";
    const TEST_NGINX_UNIT: &str = "nginx";

    fn reauth_headers(state: &AppState, cookie: &str) -> HeaderMap {
        let token = state
            .file_reauth
            .issue(1, &zaobot_core::auth::hash_token(cookie), "write");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("zaobot_sid={cookie}")).unwrap(),
        );
        headers.insert(
            axum::http::HeaderName::from_static("x-zaobot-reauth"),
            axum::http::HeaderValue::from_str(&token).unwrap(),
        );
        headers
    }

    async fn nginx_state(tag: &str) -> (AppState, PathBuf, Arc<zaobot_tools::MockRunner>) {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        // 放在 <data_dir>/nginx 下：既走 Nginx 路径白名单，也命中文件策略的
        // 敏感数据根（needs_reauth=true），不需要写宿主 /etc/nginx。
        let root = cfg.data_dir.join("nginx");
        fs::create_dir_all(root.join("conf.d")).unwrap();
        let main = root.join("nginx.conf");
        fs::write(
            &main,
            "worker_processes auto;
events { worker_connections 1024; }
http { gzip on; gzip_min_length 1k; gzip_comp_level 5; server_names_hash_bucket_size 512; client_header_buffer_size 32k; client_body_buffer_size 512k; }
",
        )
        .unwrap();
        fs::write(
            root.join("conf.d/security.conf"),
            "add_header X-Test 1;
",
        )
        .unwrap();

        let files = zaobot_files::FileSystem::new(cfg.data_dir.clone(), Vec::new()).unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let runner = Arc::new(
            zaobot_tools::MockRunner::new()
                .stub_args(
                    TEST_NGINX_BIN,
                    &["-t", "-c"],
                    CmdOutput::ok(
                        "nginx: configuration file test is successful
",
                    ),
                )
                .stub_args("systemctl", &["reload", TEST_NGINX_UNIT], CmdOutput::ok("")),
        );
        let state = AppState::for_test(cfg, db)
            .with_runner(runner.clone())
            .with_files(Arc::new(files));
        let mut component = zaobot_discover::Component::absent("nginx", "Nginx");
        component.present = true;
        component.running = Some(true);
        component.version = Some("1.24.0".into());
        component.binary = Some(TEST_NGINX_BIN.into());
        component.main_config = Some(main.to_string_lossy().into_owned());
        component.config_root = Some(root.to_string_lossy().into_owned());
        component.service_unit = Some(TEST_NGINX_UNIT.into());
        component.service_binary = Some(TEST_NGINX_BIN.into());
        let inventory = zaobot_discover::Inventory {
            scanned_at: 0,
            hostname: "test".into(),
            distro: "Debian GNU/Linux 12".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "test".into(),
            components: vec![component],
        };
        *state.inventory.write().await = Some(inventory);
        (state, root, runner)
    }

    #[tokio::test]
    async fn overview_lists_configs_and_settings() {
        let (state, root, _runner) = nginx_state("overview").await;
        let response = overview(State(state), auth()).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let value = body_json(response).await;
        assert_eq!(value["installed"], true);
        assert_eq!(value["running"], true);
        assert_eq!(value["settings"]["worker_processes"], "auto");
        assert_eq!(value["settings"]["gzip_min_length"], "1k");
        assert_eq!(value["settings"]["gzip_comp_level"], "5");
        assert_eq!(value["settings"]["server_names_hash_bucket_size"], "512");
        assert_eq!(value["settings"]["client_header_buffer_size"], "32k");
        assert_eq!(value["settings"]["client_body_buffer_size"], "512k");
        let configs = value["configs"].as_array().unwrap();
        assert!(
            configs.iter().any(|file| file["scope"] == "main"),
            "{configs:?}"
        );
        assert!(
            configs.iter().any(|file| file["name"] == "security.conf"),
            "{configs:?}"
        );
        fs::remove_dir_all(root.parent().unwrap()).ok();
    }

    #[tokio::test]
    async fn config_write_requires_reauth_before_touching_the_file() {
        let (state, root, _runner) = nginx_state("write-reauth").await;
        let main = root.join("nginx.conf");
        let before = fs::read_to_string(&main).unwrap();
        let response = write_config(
            State(state),
            auth(),
            ClientIp("127.0.0.1".into()),
            HeaderMap::new(),
            Json(ConfigWriteRequest {
                path: main.to_string_lossy().into_owned(),
                content: "events {}
"
                .into(),
                expect: Some(ConfigExpect {
                    rev: "wrong".into(),
                    mtime: 0,
                    size: 0,
                }),
                reload: false,
            }),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(fs::read_to_string(&main).unwrap(), before);
        fs::remove_dir_all(root.parent().unwrap()).ok();
    }

    #[tokio::test]
    async fn config_write_with_reauth_validates_and_reloads() {
        let (state, root, runner) = nginx_state("write-ok").await;
        let main = root.join("nginx.conf");
        let before = state
            .files
            .read_text(&main, zaobot_files::MAX_TEXT_BYTES)
            .unwrap();
        let cookie = "session-for-nginx-test";
        let token = state
            .file_reauth
            .issue(1, &zaobot_core::auth::hash_token(cookie), "write");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("zaobot_sid={cookie}")).unwrap(),
        );
        headers.insert(
            axum::http::HeaderName::from_static("x-zaobot-reauth"),
            axum::http::HeaderValue::from_str(&token).unwrap(),
        );
        let response = write_config(
            State(state),
            auth(),
            ClientIp("127.0.0.1".into()),
            headers,
            Json(ConfigWriteRequest {
                path: main.to_string_lossy().into_owned(),
                content: "worker_processes 2;
events { worker_connections 4096; }
"
                .into(),
                expect: Some(ConfigExpect {
                    rev: before.rev,
                    mtime: before.mtime,
                    size: before.size,
                }),
                reload: true,
            }),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let value = body_json(response).await;
        assert_eq!(value["tested"], true);
        assert_eq!(value["reloaded"], true);
        assert_eq!(
            runner.calls(),
            vec![
                format!("{TEST_NGINX_BIN} -t -c {}", main.display()),
                format!("systemctl reload {TEST_NGINX_UNIT}"),
            ],
            "整机配置校验与重载必须共用探测到的实例身份"
        );
        assert!(value["rev"].as_str().is_some());
        assert!(
            fs::read_to_string(&main)
                .unwrap()
                .contains("worker_processes 2")
        );
        fs::remove_dir_all(root.parent().unwrap()).ok();
    }

    /// 整机编辑同样不能写死系统 nginx：自编译实例的二进制与单元都要来自探测。
    #[tokio::test]
    async fn config_write_uses_custom_detected_identity() {
        const BIN: &str = "/opt/openresty/nginx/sbin/nginx";
        const UNIT: &str = "nginx-openresty";
        let (state, root, _runner) = nginx_state("write-custom-identity").await;
        let main = root.join("nginx.conf");
        {
            let mut inventory = state.inventory.write().await;
            let inventory = inventory.as_mut().unwrap();
            let component = inventory
                .components
                .iter_mut()
                .find(|component| component.kind == "nginx")
                .unwrap();
            component.binary = Some(BIN.into());
            component.main_config = Some(main.display().to_string());
            component.service_unit = Some(UNIT.into());
            component.service_binary = Some(BIN.into());
        }
        let runner = Arc::new(
            zaobot_tools::MockRunner::new()
                .stub_args(
                    BIN,
                    &["-t", "-c"],
                    CmdOutput::ok("nginx: configuration file test is successful\n"),
                )
                .stub_args("systemctl", &["reload", UNIT], CmdOutput::ok("")),
        );
        let state = state.with_runner(runner.clone());
        let before = state
            .files
            .read_text(&main, zaobot_files::MAX_TEXT_BYTES)
            .unwrap();
        let headers = reauth_headers(&state, "session-for-nginx-custom");
        let response = write_config(
            State(state),
            auth(),
            ClientIp("127.0.0.1".into()),
            headers,
            Json(ConfigWriteRequest {
                path: main.to_string_lossy().into_owned(),
                content: "worker_processes 4;\nevents { worker_connections 1024; }\n".into(),
                expect: Some(ConfigExpect {
                    rev: before.rev,
                    mtime: before.mtime,
                    size: before.size,
                }),
                reload: true,
            }),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let value = body_json(response).await;
        assert_eq!(value["reloaded"], true);
        assert_eq!(
            runner.calls(),
            vec![
                format!("{BIN} -t -c {}", main.display()),
                format!("systemctl reload {UNIT}"),
            ]
        );
        fs::remove_dir_all(root.parent().unwrap()).ok();
    }

    /// 身份不完整时直接拒绝，文件不被写入、命令也不发。
    #[tokio::test]
    async fn config_write_rejects_incomplete_identity_before_writing() {
        let (state, root, runner) = nginx_state("write-incomplete-identity").await;
        let main = root.join("nginx.conf");
        let before = fs::read_to_string(&main).unwrap();
        {
            let mut inventory = state.inventory.write().await;
            let inventory = inventory.as_mut().unwrap();
            let component = inventory
                .components
                .iter_mut()
                .find(|component| component.kind == "nginx")
                .unwrap();
            component.service_unit = None;
        }
        let file = state
            .files
            .read_text(&main, zaobot_files::MAX_TEXT_BYTES)
            .unwrap();
        let response = write_config(
            State(state),
            auth(),
            ClientIp("127.0.0.1".into()),
            HeaderMap::new(),
            Json(ConfigWriteRequest {
                path: main.to_string_lossy().into_owned(),
                content: "worker_processes 9;\n".into(),
                expect: Some(ConfigExpect {
                    rev: file.rev,
                    mtime: file.mtime,
                    size: file.size,
                }),
                reload: true,
            }),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
        let body = body_json(response).await;
        assert!(
            body["error"]
                .as_str()
                .unwrap_or("")
                .contains("systemd unit"),
            "{body}"
        );
        assert_eq!(fs::read_to_string(&main).unwrap(), before);
        assert!(runner.calls().is_empty(), "身份不完整时不能跑命令");
        fs::remove_dir_all(root.parent().unwrap()).ok();
    }

    #[tokio::test]
    async fn config_write_rolls_back_when_nginx_test_fails() {
        let (state, root, _runner) = nginx_state("write-rollback").await;
        let main = root.join("nginx.conf");
        let before = state
            .files
            .read_text(&main, zaobot_files::MAX_TEXT_BYTES)
            .unwrap();
        let cookie = "session-for-nginx-rollback";
        let token = state
            .file_reauth
            .issue(1, &zaobot_core::auth::hash_token(cookie), "write");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("zaobot_sid={cookie}")).unwrap(),
        );
        headers.insert(
            axum::http::HeaderName::from_static("x-zaobot-reauth"),
            axum::http::HeaderValue::from_str(&token).unwrap(),
        );
        let state = state.with_runner(Arc::new(zaobot_tools::MockRunner::new().stub_args(
            TEST_NGINX_BIN,
            &["-t", "-c"],
            CmdOutput::fail(
                1,
                "nginx: [emerg] invalid directive
",
            ),
        )));
        let response = write_config(
            State(state),
            auth(),
            ClientIp("127.0.0.1".into()),
            headers,
            Json(ConfigWriteRequest {
                path: main.to_string_lossy().into_owned(),
                content: "this is not nginx;
"
                .into(),
                expect: Some(ConfigExpect {
                    rev: before.rev,
                    mtime: before.mtime,
                    size: before.size,
                }),
                reload: true,
            }),
        )
        .await;
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
        assert_eq!(fs::read_to_string(&main).unwrap(), before.content);
        fs::remove_dir_all(root.parent().unwrap()).ok();
    }

    async fn body_json(response: Response) -> Value {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}
