//! 日志中心：固定来源的读取 + 受控清理。
//!
//! ```text
//! GET  /api/logs/sources                  → { items: [{ id, name, kind, available, note? }] }
//! GET  /api/logs/tail?source=&lines=&filter=&level=
//! GET  /api/logs/download?source=&max=    → text/plain（≤ 5 MB）
//! GET  /api/logs/apps                     → { items: [应用日志], docker: { installed, reason }, note }
//! POST /api/logs/clear                    → 当前密码再认证 + 截断 / journal vacuum
//! ```
//!
//! 一条硬规则贯穿本模块：**请求里没有路径**。`source` 只能来自下面的白名单，
//! 站点日志的 domain 先过站点注册表与字符校验，拼接出的路径再 `canonicalize`，
//! 并确认仍在日志根之下——软链把 `example.com.access.log` 指到 `/etc/shadow`
//! 时，这里会拒绝而不是把宿主的文件读出去。
//!
//! 文件来源一律尾读（最多 512 KB、按块从末尾回读）；journal 用 `journalctl`
//! argv 读取，先多取 `lines × 3` 再在内存里过滤。WAF 日志只做原始行尾读，
//! 结构化解析仍由 `/api/waf/logs` 走 `zaobot_waf::parse_line`，不在这里重复。
//!
//! 应用日志（`app-unit:<unit>` / `app-docker:<name>`）不在固定来源列表里：
//! 单元名先过 `ServiceUnit`，容器名先过 `ContainerName`，再进固定 argv。
//! 清理只接受白名单里的来源，并要求当前密码再认证 + 审计；Docker 只截断
//! `json-file` 驱动、文件名以 `-json.log` 结尾的日志文件，不删除文件本身。

use axum::Json;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zaobot_core::model::AuditEntry;
use zaobot_docker::{ContainerName, DockerError};
use zaobot_playbook::service_policy::ServiceUnit;
use zaobot_tools::ToolError;

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const DEFAULT_LINES: u32 = 200;
const MAX_LINES: u32 = 2000;

/// 文件尾读上限。页面只显示最近几百行，没必要把百 MB 的 access log 装进内存。
const FILE_TAIL_BYTES: u64 = 512 * 1024;
/// 从文件末尾回读的块大小。512 KB 分 8 次读，半行只在第一块出现。
const READ_CHUNK: u64 = 64 * 1024;

const DOWNLOAD_DEFAULT_BYTES: u64 = 1024 * 1024;
const DOWNLOAD_MAX_BYTES: u64 = 5 * 1024 * 1024;

const MAX_FILTER_CHARS: usize = 200;
const JOURNAL_OVERFETCH: usize = 3;

const JOURNAL_TIMEOUT: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `journalctl --vacuum-time` 要扫整段 journal，给足时间；路由在「长」组。
const JOURNAL_VACUUM_TIMEOUT: Duration = Duration::from_secs(120);
/// `service_list` 的 `Limit` 上限就是 200（`zaobot-tools`）。阈值本身不能
/// 调大：传 500 会被工具当成非法参数拒绝。
const SERVICE_LIST_LIMIT: u8 = 200;
/// 清理 journal 时允许保留的天数上限。0 = 全部。
const MAX_KEEP_DAYS: u32 = 365;
const DEFAULT_KEEP_DAYS: u32 = 7;

/// journald 不支持按单元删除。`/api/logs/clear` 对 journal 来源统一给这句话。
const JOURNAL_CLEAR_REFUSED: &str = "journald 不支持按单元删除；请清理全部系统日志";
/// 审计日志由保留期自动清理，提供手动入口只会破坏证据链。
const AUDIT_CLEAR_REFUSED: &str = "审计日志不提供手动清空，按保留期自动清理";

// ---------------- 来源白名单 ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JournalUnit {
    ZaoBot,
    Nginx,
    Ssh,
    Fail2ban,
    Cron,
}

impl JournalUnit {
    fn id(self) -> &'static str {
        match self {
            JournalUnit::ZaoBot => "journal-zaobot",
            JournalUnit::Nginx => "journal-nginx",
            JournalUnit::Ssh => "journal-ssh",
            JournalUnit::Fail2ban => "journal-fail2ban",
            JournalUnit::Cron => "journal-cron",
        }
    }

    fn name(self) -> &'static str {
        match self {
            JournalUnit::ZaoBot => "ZaoBot 服务日志",
            JournalUnit::Nginx => "nginx 服务日志",
            JournalUnit::Ssh => "SSH 服务日志",
            JournalUnit::Fail2ban => "fail2ban 服务日志",
            JournalUnit::Cron => "计划任务服务日志",
        }
    }

    /// `ssh` 优先，缺失时回退 `sshd`；`cron` 优先，缺失时回退 `crond`
    /// （Debian 系与 RHEL 系的单元名差异）。
    fn candidates(self) -> &'static [&'static str] {
        match self {
            JournalUnit::ZaoBot => &["zaobot"],
            JournalUnit::Nginx => &["nginx"],
            JournalUnit::Ssh => &["ssh", "sshd"],
            JournalUnit::Fail2ban => &["fail2ban"],
            JournalUnit::Cron => &["cron", "crond"],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    ZaoBotAudit,
    ZaoBotLogin,
    Journal(JournalUnit),
    Nginx {
        domain: String,
        error: bool,
    },
    WafBlock,
    Fail2banLog,
    /// 任意合法的 systemd `.service` 单元（应用日志列表里的 systemd 项）。
    AppUnit(String),
    /// 任意合法的 Docker 容器名（应用日志列表里的 docker 项）。
    AppDocker(String),
}

impl Source {
    fn id(&self) -> String {
        match self {
            Source::ZaoBotAudit => "zaobot-audit".into(),
            Source::ZaoBotLogin => "zaobot-login".into(),
            Source::Journal(u) => u.id().into(),
            Source::Nginx { domain, error } => {
                format!("nginx-{}:{domain}", if *error { "error" } else { "access" })
            }
            Source::WafBlock => "waf-block".into(),
            Source::Fail2banLog => "fail2ban-log".into(),
            Source::AppUnit(unit) => format!("app-unit:{unit}"),
            Source::AppDocker(name) => format!("app-docker:{name}"),
        }
    }
}

fn parse_source(raw: &str) -> ApiResult<Source> {
    let raw = raw.trim();
    let source = match raw {
        "zaobot-audit" => Source::ZaoBotAudit,
        "zaobot-login" => Source::ZaoBotLogin,
        "journal-zaobot" => Source::Journal(JournalUnit::ZaoBot),
        "journal-nginx" => Source::Journal(JournalUnit::Nginx),
        "journal-ssh" => Source::Journal(JournalUnit::Ssh),
        "journal-fail2ban" => Source::Journal(JournalUnit::Fail2ban),
        "journal-cron" => Source::Journal(JournalUnit::Cron),
        "waf-block" => Source::WafBlock,
        "fail2ban-log" => Source::Fail2banLog,
        other => {
            if let Some(unit) = other.strip_prefix("app-unit:") {
                let unit = ServiceUnit::new(unit)
                    .map_err(|e| ApiError::BadRequest(format!("单元名不合法：{e}")))?;
                Source::AppUnit(unit.as_str().to_string())
            } else if let Some(name) = other.strip_prefix("app-docker:") {
                let name = ContainerName::parse(name)
                    .map_err(|e| ApiError::BadRequest(format!("容器名不合法：{e}")))?;
                Source::AppDocker(name.as_str().to_string())
            } else if let Some(domain) = other.strip_prefix("nginx-access:") {
                Source::Nginx {
                    domain: check_domain_syntax(domain)?,
                    error: false,
                }
            } else if let Some(domain) = other.strip_prefix("nginx-error:") {
                Source::Nginx {
                    domain: check_domain_syntax(domain)?,
                    error: true,
                }
            } else {
                return Err(ApiError::BadRequest(format!(
                    "未知日志来源 `{other}`；source 只能来自来源列表"
                )));
            }
        }
    };
    Ok(source)
}

/// 域名只作为**文件名的一部分**。先挡住路径字符，再要求它确实登记在
/// `sites-available/*.conf`；两步都过了，拼接才允许发生。
fn check_domain_syntax(domain: &str) -> ApiResult<String> {
    let zh = "域名非法：只接受站点配置文件名（不含 .conf），且不能包含路径字符";
    if domain.is_empty() || domain.len() > 253 || domain.contains("..") {
        return Err(ApiError::BadRequest(zh.into()));
    }
    if !domain
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(ApiError::BadRequest(zh.into()));
    }
    if domain.starts_with('.') || domain.ends_with('.') {
        return Err(ApiError::BadRequest(zh.into()));
    }
    Ok(domain.to_string())
}

fn sites_dir(state: &AppState) -> PathBuf {
    state.cfg.data_dir.join("nginx").join("sites-available")
}

fn site_registered(state: &AppState, domain: &str) -> bool {
    sites_dir(state).join(format!("{domain}.conf")).is_file()
}

fn registered_domains(state: &AppState) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(sites_dir(state)) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .filter_map(|p| p.file_stem().and_then(|s| s.to_str()).map(str::to_string))
        .filter(|d| check_domain_syntax(d).is_ok())
        .collect();
    names.sort();
    names
}

/// 拼接路径的安全边界：
///
/// 1. `root` 与候选文件都 `canonicalize`，软链被展开；
/// 2. 展开后的文件必须仍在展开后的 `root` 之下（组件级比较，不是字符串前缀）；
/// 3. 不存在 / 目录 / 根不存在 → `None`（调用方按「不可用」处理）。
///
/// 软链逃逸返回 403，而不是悄悄当成「文件不存在」——后者会让运维以为日志
/// 被轮转掉了。
fn resolve_under(root: &Path, name: &str) -> ApiResult<Option<PathBuf>> {
    let root_real = match root.canonicalize() {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    let candidate = root.join(name);
    let real = match candidate.canonicalize() {
        Ok(p) => p,
        Err(_) => return Ok(None),
    };
    if !real.starts_with(&root_real) {
        return Err(ApiError::Forbidden(format!(
            "日志路径越出允许目录，已拒绝：{name}"
        )));
    }
    if !real.is_file() {
        return Ok(None);
    }
    Ok(Some(real))
}

fn nginx_log_path(state: &AppState, domain: &str, error: bool) -> ApiResult<Option<PathBuf>> {
    if !site_registered(state, domain) {
        return Err(ApiError::BadRequest(format!(
            "站点 `{domain}` 未登记，不能读取其日志"
        )));
    }
    let root = state.cfg.data_dir.join("nginx").join("logs");
    let name = format!("{domain}.{}.log", if error { "error" } else { "access" });
    resolve_under(&root, &name)
}

fn waf_log_path(state: &AppState) -> ApiResult<Option<PathBuf>> {
    let root = state.cfg.data_dir.join("waf");
    resolve_under(&root, "block.log")
}

fn fail2ban_file(state: &AppState) -> ApiResult<Option<PathBuf>> {
    let root = state.sys_root.join("var").join("log");
    resolve_under(&root, "fail2ban.log")
}

// ---------------- 查询参数 ----------------

#[derive(Debug, Deserialize)]
pub struct TailQuery {
    pub source: Option<String>,
    pub lines: Option<u32>,
    pub filter: Option<String>,
    pub level: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DownloadQuery {
    pub source: Option<String>,
    pub max: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    All,
    Error,
    Warn,
    Info,
}

fn parse_level(raw: Option<&str>) -> ApiResult<Level> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(Level::All),
        Some(v) if v.eq_ignore_ascii_case("all") => Ok(Level::All),
        Some(v) if v.eq_ignore_ascii_case("error") => Ok(Level::Error),
        Some(v) if v.eq_ignore_ascii_case("warn") => Ok(Level::Warn),
        Some(v) if v.eq_ignore_ascii_case("info") => Ok(Level::Info),
        Some(v) => Err(ApiError::BadRequest(format!(
            "level 只接受 error / warn / info / all，收到 `{v}`"
        ))),
    }
}

/// 子串过滤，不区分大小写，不是正则。超过 200 字符直接拒绝：
/// 静默截断会让用户以为过滤生效了，实际匹配的是另一段文字。
fn parse_filter(raw: Option<&str>) -> ApiResult<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.chars().count() > MAX_FILTER_CHARS {
        return Err(ApiError::BadRequest(format!(
            "filter 最长 {MAX_FILTER_CHARS} 个字符"
        )));
    }
    Ok(Some(raw.to_lowercase()))
}

fn level_matches(line: &str, level: Level) -> bool {
    if level == Level::All {
        return true;
    }
    let lower = line.to_lowercase();
    match level {
        Level::Error => {
            lower.contains("error")
                || lower.contains("[crit")
                || lower.contains("[alert")
                || lower.contains("[emerg")
        }
        Level::Warn => lower.contains("warn"),
        Level::Info => lower.contains("info") || lower.contains("notice"),
        Level::All => true,
    }
}

// ---------------- 尾读 ----------------

/// 从文件末尾按块回读，最多 `max_bytes`。
///
/// 返回 `(bytes, truncated)`；`truncated = true` 表示文件开头还有没读到的内容。
/// 此时第一块可能从半行中间开始——丢掉第一个换行之前的部分，保证输出从
/// 一条完整的日志行开始。若整段连一个换行都没有（超长单行），返回空数组，
/// 而不是把半截行冒充完整行。
fn read_tail_bytes(path: &Path, max_bytes: u64) -> std::io::Result<(Vec<u8>, bool)> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut pos = len;
    let mut budget = max_bytes;
    let mut chunks: Vec<Vec<u8>> = Vec::new();

    while pos > 0 && budget > 0 {
        let take = pos.min(READ_CHUNK).min(budget);
        pos -= take;
        budget -= take;
        file.seek(SeekFrom::Start(pos))?;
        let mut buf = vec![0u8; take as usize];
        file.read_exact(&mut buf)?;
        chunks.push(buf);
    }

    let truncated = pos > 0;
    chunks.reverse();
    let mut bytes: Vec<u8> = Vec::with_capacity(chunks.iter().map(Vec::len).sum());
    for chunk in chunks {
        bytes.extend_from_slice(&chunk);
    }
    if truncated {
        match bytes.iter().position(|b| *b == b'\n') {
            Some(i) => {
                bytes.drain(..=i);
            }
            None => bytes.clear(),
        }
    }
    Ok((bytes, truncated))
}

/// 把一段字节变成合法 UTF-8 的行数组。坏字节用替换符表示，绝不让一次
/// 日志轮转里的半截 UTF-8 把整个接口打成 500。
fn file_chunk(path: Option<&Path>, max_bytes: u64, level_capable: bool) -> RawChunk {
    let Some(path) = path else {
        return RawChunk::unavailable(level_capable);
    };
    match read_tail_bytes(path, max_bytes) {
        Ok((bytes, truncated)) => {
            let text = String::from_utf8_lossy(&bytes);
            RawChunk {
                lines: text.lines().map(str::to_string).collect(),
                truncated,
                available: true,
                level_capable,
            }
        }
        Err(_) => RawChunk::unavailable(level_capable),
    }
}

struct RawChunk {
    lines: Vec<String>,
    truncated: bool,
    available: bool,
    level_capable: bool,
}

impl RawChunk {
    fn unavailable(level_capable: bool) -> Self {
        Self {
            lines: Vec::new(),
            truncated: false,
            available: false,
            level_capable,
        }
    }
}

// ---------------- 数据库来源 ----------------

/// Unix 秒 → `YYYY-MM-DDTHH:MM:SSZ`。不引 chrono，只为页面上的一列时间。
fn iso_utc(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Howard Hinnant 的 days → civil 算法（1970-01-01 起的天数）。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn audit_line(e: &AuditEntry) -> String {
    format!(
        "{} {} {} {} {}",
        iso_utc(e.ts),
        e.ip.as_deref().unwrap_or("-"),
        e.username.as_deref().unwrap_or("-"),
        e.action,
        e.detail.as_deref().unwrap_or("")
    )
    .trim_end()
    .to_string()
}

fn is_login_action(action: &str) -> bool {
    matches!(action, "login" | "login_failed" | "login_locked")
}

/// 审计查询带 `limit`（不做 OFFSET 深分页）。登录来源在当前库里**有**事件：
/// 成功 `login`、失败 `login_failed`、锁定 `login_locked`，都由
/// `routes::login` 写入；这里只是多取一些再按动作筛。
fn db_chunk(state: &AppState, login: bool, want: usize) -> RawChunk {
    let over = if login { 10 } else { 3 };
    let fetch = want.saturating_mul(over).clamp(1, 10_000) as u32;
    let rows = match state.db.recent_audit(fetch) {
        Ok(rows) => rows,
        Err(_) => return RawChunk::unavailable(false),
    };
    let mut entries: Vec<AuditEntry> = rows
        .into_iter()
        .filter(|e| !login || is_login_action(&e.action))
        .collect();
    entries.reverse(); // 查询是倒序；tail 视图按时间正序展示
    let truncated = entries.len() >= fetch as usize;
    RawChunk {
        lines: entries.iter().map(audit_line).collect(),
        truncated,
        available: true,
        level_capable: false,
    }
}

// ---------------- journal 来源 ----------------

async fn probe_unit(state: &AppState, kind: JournalUnit) -> Option<String> {
    for unit in kind.candidates() {
        let args = vec!["cat".to_string(), unit.to_string()];
        let ok = matches!(
            state.runner.run("systemctl", &args, PROBE_TIMEOUT).await,
            Ok(out) if out.success()
        );
        if ok {
            return Some((*unit).to_string());
        }
    }
    None
}

/// 读指定单元的 journal。调用方负责保证单元名已过 `ServiceUnit`（或来自
/// 固定候选列表），这里只拼固定 argv。
///
/// 先多取 `lines × 3`：过滤发生在 `journalctl` 之后，取回的行数必须留出余量，
/// 否则「过滤后只剩几条」会把更早的匹配行挡在外面。
async fn journal_unit_chunk(state: &AppState, unit: &str, want: usize) -> RawChunk {
    let n = want.saturating_mul(JOURNAL_OVERFETCH).clamp(1, 20_000);
    let argv = vec![
        "-u".to_string(),
        unit.to_string(),
        "-n".to_string(),
        n.to_string(),
        "--no-pager".to_string(),
        "-o".to_string(),
        "short-iso".to_string(),
    ];
    let out = state.runner.run("journalctl", &argv, JOURNAL_TIMEOUT).await;
    match out {
        Ok(out) if out.success() => {
            let lines: Vec<String> = out.stdout.lines().map(str::to_string).collect();
            RawChunk {
                truncated: lines.len() >= n,
                lines,
                available: true,
                level_capable: true,
            }
        }
        _ => RawChunk::unavailable(true),
    }
}

async fn journal_chunk(state: &AppState, kind: JournalUnit, want: usize) -> RawChunk {
    let Some(unit) = probe_unit(state, kind).await else {
        return RawChunk::unavailable(true);
    };
    journal_unit_chunk(state, &unit, want).await
}

// ---------------- 应用日志（任意单元 / 容器） ----------------

/// 读容器日志。客户端不存在或 daemon 不可用都以 `Err` 返回：读取接口把它
/// 降级成 `available=false`，不把 Docker 的 stderr 或 socket 路径带回响应。
async fn docker_logs(state: &AppState, name: &str, want: usize) -> Result<String, DockerError> {
    let client = state
        .docker
        .get(state.runner.clone())
        .await
        .ok_or(DockerError::NotInstalled)?;
    let name = ContainerName::parse(name).map_err(|e| DockerError::BadOutput(e.to_string()))?;
    let tail = want.clamp(1, MAX_LINES as usize) as u32;
    client.logs(&name, tail).await
}

async fn docker_chunk(state: &AppState, name: &str, want: usize) -> RawChunk {
    match docker_logs(state, name, want).await {
        Ok(text) => {
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            RawChunk {
                truncated: lines.len() >= want,
                lines,
                available: true,
                level_capable: false,
            }
        }
        Err(_) => RawChunk::unavailable(false),
    }
}

// ---------------- 读取调度 ----------------

async fn raw_lines(state: &AppState, source: &Source, want: usize) -> ApiResult<RawChunk> {
    match source {
        Source::ZaoBotAudit => Ok(db_chunk(state, false, want)),
        Source::ZaoBotLogin => Ok(db_chunk(state, true, want)),
        Source::Journal(kind) => Ok(journal_chunk(state, *kind, want).await),
        Source::AppUnit(unit) => Ok(journal_unit_chunk(state, unit, want).await),
        Source::AppDocker(name) => Ok(docker_chunk(state, name, want).await),
        Source::Nginx { domain, error } => {
            let path = nginx_log_path(state, domain, *error)?;
            Ok(file_chunk(
                path.as_deref(),
                FILE_TAIL_BYTES,
                *error, // access 日志没有级别字，error 日志有
            ))
        }
        Source::WafBlock => {
            let path = waf_log_path(state)?;
            Ok(file_chunk(path.as_deref(), FILE_TAIL_BYTES, false))
        }
        Source::Fail2banLog => match fail2ban_file(state)? {
            Some(path) => Ok(file_chunk(Some(&path), FILE_TAIL_BYTES, true)),
            None => Ok(journal_chunk(state, JournalUnit::Fail2ban, want).await),
        },
    }
}

// ---------------- 接口 ----------------

pub async fn sources(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let mut items = Vec::new();

    items.push(json!({
        "id": "zaobot-audit",
        "name": "面板审计",
        "kind": "db",
        "available": true,
    }));
    items.push(json!({
        "id": "zaobot-login",
        "name": "登录记录",
        "kind": "db",
        "available": true,
        "note": "审计表中的 login / login_failed / login_locked",
    }));

    for kind in [
        JournalUnit::ZaoBot,
        JournalUnit::Nginx,
        JournalUnit::Ssh,
        JournalUnit::Fail2ban,
        JournalUnit::Cron,
    ] {
        let unit = probe_unit(&state, kind).await;
        let mut item = json!({
            "id": kind.id(),
            "name": kind.name(),
            "kind": "journal",
            "available": unit.is_some(),
        });
        match unit {
            Some(u) if u != kind.candidates()[0] => item["note"] = json!(format!("使用单元 {u}")),
            None => item["note"] = json!("systemd 单元不存在或 systemctl 不可用"),
            _ => {}
        }
        items.push(item);
    }

    for domain in registered_domains(&state) {
        for error in [false, true] {
            let source = Source::Nginx {
                domain: domain.clone(),
                error,
            };
            let path = nginx_log_path(&state, &domain, error).ok().flatten();
            let mut item = json!({
                "id": source.id(),
                "name": format!(
                    "站点{}日志 · {domain}",
                    if error { "错误" } else { "访问" }
                ),
                "kind": "file",
                "available": path.is_some(),
            });
            if path.is_none() {
                item["note"] = json!("日志文件尚未生成");
            }
            items.push(item);
        }
    }

    let waf = waf_log_path(&state).ok().flatten();
    let mut waf_item = json!({
        "id": "waf-block",
        "name": "WAF 拦截日志",
        "kind": "file",
        "available": waf.is_some(),
    });
    if waf.is_none() {
        waf_item["note"] = json!("尚未产生拦截日志");
    }
    items.push(waf_item);

    let fail2ban = fail2ban_file(&state).ok().flatten();
    let fail2ban_item = if fail2ban.is_some() {
        json!({
            "id": "fail2ban-log",
            "name": "fail2ban 日志",
            "kind": "file",
            "available": true,
        })
    } else if probe_unit(&state, JournalUnit::Fail2ban).await.is_some() {
        json!({
            "id": "fail2ban-log",
            "name": "fail2ban 日志",
            "kind": "journal",
            "available": true,
            "note": "没有 /var/log/fail2ban.log，使用 journalctl",
        })
    } else {
        json!({
            "id": "fail2ban-log",
            "name": "fail2ban 日志",
            "kind": "file",
            "available": false,
            "note": "未安装 fail2ban，或日志不可读",
        })
    };
    items.push(fail2ban_item);

    Ok(Json(json!({ "items": items })))
}

/// Docker 错误 → 应用日志列表里的 `docker.reason`。**不带 stderr 原文**：
/// daemon 连接失败的那句会带宿主 socket 路径，不应该出现在响应体里。
fn docker_reason(err: &DockerError) -> String {
    match err {
        DockerError::NotInstalled => "这台机器没有安装 Docker".into(),
        DockerError::DaemonUnavailable(_) => "Docker daemon 无法连接".into(),
        DockerError::Timeout => "Docker 响应超时".into(),
        DockerError::NotFound(_) => "Docker 对象不存在".into(),
        other => {
            tracing::warn!(error = %other, "列出容器失败");
            "Docker 查询失败".into()
        }
    }
}

fn sort_by_name(items: &mut [Value]) {
    items.sort_by_key(|item| {
        item["name"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
    });
}

/// 下载容器日志时的错误映射：404 只给「不存在」，其余统一 400，
/// **绝不把 Docker 的 stderr（可能含 socket / 宿主路径）原样返回**。
fn docker_read_error(name: &str, err: DockerError) -> ApiError {
    match err {
        DockerError::NotFound(_) => ApiError::NotFound(format!("容器 `{name}` 的日志")),
        DockerError::NotInstalled => ApiError::BadRequest("这台机器没有安装 Docker".into()),
        DockerError::DaemonUnavailable(_) => ApiError::BadRequest("Docker daemon 无法连接".into()),
        DockerError::Timeout => ApiError::BadRequest("Docker 响应超时".into()),
        other => {
            tracing::error!(error = %other, "读取容器日志失败");
            ApiError::BadRequest("容器日志暂时不可用".into())
        }
    }
}

/// `GET /api/logs/apps`：应用日志清单（所有 systemd `.service` + 所有容器）。
///
/// 容器在前、systemd 在后，同类按名字不区分大小写排序。两个来源相互独立：
/// Docker 没装或 daemon 连不上只影响 `docker` 字段与容器条目，systemd 列表
/// 照常返回；反之 systemd 不可用时 `note` 给可读原因，不返回 500。
///
/// `service_list` 的 `Limit` 上限是 200：这里传 200，超过时 `note` 说明只
/// 列了前 200 个，而不是把工具拒绝的错误伪装成空列表。
pub async fn apps(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let mut docker_items = Vec::new();
    let (installed, docker_note) = match state.docker.get(state.runner.clone()).await {
        Some(client) => match client.list_containers(true).await {
            Ok(containers) => {
                for c in containers {
                    docker_items.push(json!({
                        "id": format!("app-docker:{}", c.name),
                        "name": c.name,
                        "kind": "docker",
                        "state": c.state,
                        "description": c.image,
                        "available": true,
                        "clearable": true,
                    }));
                }
                (true, None)
            }
            Err(err) => (true, Some(docker_reason(&err))),
        },
        None => {
            let probe = state.docker.probe(state.runner.clone()).await;
            (probe.installed, probe.reason)
        }
    };

    let mut unit_items = Vec::new();
    let mut note: Option<String> = None;
    let args = json!({ "state": "all", "limit": SERVICE_LIST_LIMIT }).to_string();
    match state.tools.call("service_list", &args).await {
        Ok(data) => {
            if let Some(items) = data.get("items").and_then(Value::as_array) {
                for item in items {
                    let Some(unit) = item.get("unit").and_then(Value::as_str) else {
                        continue;
                    };
                    // 只要 ServiceUnit 能接受的单元：恰好一个 `.service` 后缀。
                    let Ok(unit) = ServiceUnit::new(unit) else {
                        continue;
                    };
                    let name = unit
                        .as_str()
                        .strip_suffix(".service")
                        .unwrap_or(unit.as_str())
                        .to_string();
                    unit_items.push(json!({
                        "id": format!("app-unit:{}", unit.as_str()),
                        "name": name,
                        "kind": "systemd",
                        "state": item.get("active").and_then(Value::as_str).unwrap_or(""),
                        "description": item
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                        "available": true,
                        "clearable": false,
                        "note": "journald 不支持按单元删除；请使用“清理系统日志”",
                    }));
                }
            }
            // `service_list` 对未知的 list-units 失败会以 `Ok + note` 返回；
            // note 里可能是原始 stderr，不能透传给响应。
            if data
                .get("note")
                .and_then(Value::as_str)
                .is_some_and(|n| !n.trim().is_empty())
            {
                tracing::warn!("systemctl list-units 失败（应用日志列表降级）");
                note = Some("systemd 服务列表不可用".into());
            }
        }
        Err(ToolError::Unavailable(_)) => {
            note = Some("systemd 不可用，无法列出服务单元".into());
        }
        Err(err) => {
            tracing::warn!(error = %err, "读取服务列表失败");
            note = Some("读取系统服务列表失败".into());
        }
    }
    if unit_items.len() >= SERVICE_LIST_LIMIT as usize {
        note.get_or_insert_with(|| format!("服务单元较多，只列出前 {SERVICE_LIST_LIMIT} 个"));
    }

    sort_by_name(&mut docker_items);
    sort_by_name(&mut unit_items);
    let mut items = docker_items;
    items.extend(unit_items);

    Ok(Json(json!({
        "items": items,
        "docker": { "installed": installed, "reason": docker_note },
        "note": note,
    })))
}

pub async fn tail(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<TailQuery>,
) -> ApiResult<Json<Value>> {
    let raw_source = q
        .source
        .as_deref()
        .ok_or_else(|| ApiError::BadRequest("缺少 source 参数".into()))?;
    let source = parse_source(raw_source)?;
    let want = q.lines.unwrap_or(DEFAULT_LINES).clamp(1, MAX_LINES) as usize;
    let filter = parse_filter(q.filter.as_deref())?;
    let level = parse_level(q.level.as_deref())?;

    let chunk = raw_lines(&state, &source, want).await?;
    let mut lines: Vec<String> = chunk
        .lines
        .into_iter()
        .filter(|line| match &filter {
            Some(f) => line.to_lowercase().contains(f),
            None => true,
        })
        .filter(|line| !chunk.level_capable || level_matches(line, level))
        .collect();
    let truncated = chunk.truncated || lines.len() > want;
    let shown = if lines.len() > want {
        lines.split_off(lines.len() - want)
    } else {
        lines
    };

    Ok(Json(json!({
        "source": source.id(),
        "lines": shown,
        "truncated": truncated,
        "available": chunk.available,
    })))
}

pub async fn download(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<DownloadQuery>,
) -> ApiResult<Response> {
    let raw_source = q
        .source
        .as_deref()
        .ok_or_else(|| ApiError::BadRequest("缺少 source 参数".into()))?;
    let source = parse_source(raw_source)?;
    let max = q
        .max
        .unwrap_or(DOWNLOAD_DEFAULT_BYTES)
        .clamp(1, DOWNLOAD_MAX_BYTES);

    let text = match &source {
        Source::ZaoBotAudit | Source::ZaoBotLogin => {
            let login = matches!(&source, Source::ZaoBotLogin);
            db_chunk(&state, login, MAX_LINES as usize).lines.join("\n")
        }
        Source::Journal(kind) => journal_chunk(&state, *kind, MAX_LINES as usize)
            .await
            .lines
            .join("\n"),
        Source::AppUnit(unit) => {
            let chunk = journal_unit_chunk(&state, unit, MAX_LINES as usize).await;
            if !chunk.available {
                return Err(ApiError::NotFound(format!("单元 `{unit}` 的日志")));
            }
            chunk.lines.join("\n")
        }
        Source::AppDocker(name) => docker_logs(&state, name, MAX_LINES as usize)
            .await
            .map_err(|err| docker_read_error(name, err))?,
        Source::Nginx { domain, error } => {
            let path = nginx_log_path(&state, domain, *error)?;
            let Some(path) = path else {
                return Err(ApiError::NotFound(format!("站点 `{domain}` 的日志文件")));
            };
            let (bytes, _) = read_tail_bytes(&path, max).map_err(ApiError::internal)?;
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Source::WafBlock => {
            let Some(path) = waf_log_path(&state)? else {
                return Err(ApiError::NotFound("WAF 拦截日志".into()));
            };
            let (bytes, _) = read_tail_bytes(&path, max).map_err(ApiError::internal)?;
            String::from_utf8_lossy(&bytes).into_owned()
        }
        Source::Fail2banLog => match fail2ban_file(&state)? {
            Some(path) => {
                let (bytes, _) = read_tail_bytes(&path, max).map_err(ApiError::internal)?;
                String::from_utf8_lossy(&bytes).into_owned()
            }
            None => journal_chunk(&state, JournalUnit::Fail2ban, MAX_LINES as usize)
                .await
                .lines
                .join("\n"),
        },
    };
    let text = clip_text(text, max);

    let filename = format!("{}.log", source.id());
    let disposition = format!("attachment; filename=\"{filename}\"");
    let mut resp = Response::new(Body::from(text));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&disposition).map_err(ApiError::internal)?,
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

/// 把任意来源的文本裁到字节上限，并退回 UTF-8 字符边界。
/// 文件来源已经按 `max` 尾读，这里主要兜住数据库/journal 的多行拼接。
fn clip_text(text: String, max: u64) -> String {
    if text.len() as u64 <= max {
        return text;
    }
    let mut end = (max as usize).min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut text = text;
    text.truncate(end);
    text
}

// ---------------- 受控清理 ----------------

#[derive(Debug, Deserialize)]
pub struct ClearRequest {
    pub source: String,
    pub confirm: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub keep_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ClearTarget {
    Docker(String),
    Nginx { domain: String, error: bool },
    Waf,
    Fail2ban,
    JournalAll { keep_days: u32 },
}

/// 只解析与校验 `source` / `confirm`（以及 `keep_days`），**不碰密码、
/// 不碰磁盘**。校验在再认证之前完成：来源被拒绝时不该白跑一次 Argon2。
fn parse_clear_target(
    source: &str,
    confirm: &str,
    keep_days: Option<u32>,
) -> ApiResult<ClearTarget> {
    let source = source.trim();
    match source {
        "zaobot-audit" | "zaobot-login" => Err(ApiError::BadRequest(AUDIT_CLEAR_REFUSED.into())),
        "journal-all" => {
            if confirm != "journal-all" {
                return Err(ApiError::BadRequest(
                    "确认名与来源不一致：要清理全部系统日志，confirm 必须是 `journal-all`".into(),
                ));
            }
            let keep_days = keep_days.unwrap_or(DEFAULT_KEEP_DAYS);
            if keep_days > MAX_KEEP_DAYS {
                return Err(ApiError::BadRequest(format!(
                    "keep_days 只能是 0（全部）或 1-{MAX_KEEP_DAYS} 天，收到 {keep_days}"
                )));
            }
            Ok(ClearTarget::JournalAll { keep_days })
        }
        "waf-block" => {
            if confirm != "waf-block" {
                return Err(ApiError::BadRequest(
                    "确认名与来源不一致：要清理 WAF 日志，confirm 必须是 `waf-block`".into(),
                ));
            }
            Ok(ClearTarget::Waf)
        }
        "fail2ban-log" => {
            if confirm != "fail2ban-log" {
                return Err(ApiError::BadRequest(
                    "确认名与来源不一致：要清理 fail2ban 日志，confirm 必须是 `fail2ban-log`"
                        .into(),
                ));
            }
            Ok(ClearTarget::Fail2ban)
        }
        other => {
            if let Some(unit) = other.strip_prefix("app-unit:") {
                ServiceUnit::new(unit)
                    .map_err(|e| ApiError::BadRequest(format!("单元名不合法：{e}")))?;
                return Err(ApiError::BadRequest(JOURNAL_CLEAR_REFUSED.into()));
            }
            if other.starts_with("journal-") {
                return Err(ApiError::BadRequest(JOURNAL_CLEAR_REFUSED.into()));
            }
            if let Some(name) = other.strip_prefix("app-docker:") {
                let name = ContainerName::parse(name)
                    .map_err(|e| ApiError::BadRequest(format!("容器名不合法：{e}")))?
                    .as_str()
                    .to_string();
                if confirm != name {
                    return Err(ApiError::BadRequest(format!(
                        "确认名与容器名不一致：要清空 {name} 的日志，confirm 必须是 `{name}`"
                    )));
                }
                return Ok(ClearTarget::Docker(name));
            }
            if let Some(domain) = other.strip_prefix("nginx-access:") {
                let domain = check_domain_syntax(domain)?;
                if confirm != domain {
                    return Err(ApiError::BadRequest(format!(
                        "确认名与站点域名不一致：要清空 {domain} 的日志，confirm 必须是 `{domain}`"
                    )));
                }
                return Ok(ClearTarget::Nginx {
                    domain,
                    error: false,
                });
            }
            if let Some(domain) = other.strip_prefix("nginx-error:") {
                let domain = check_domain_syntax(domain)?;
                if confirm != domain {
                    return Err(ApiError::BadRequest(format!(
                        "确认名与站点域名不一致：要清空 {domain} 的日志，confirm 必须是 `{domain}`"
                    )));
                }
                return Ok(ClearTarget::Nginx {
                    domain,
                    error: true,
                });
            }
            Err(ApiError::BadRequest(format!(
                "未知日志来源 `{source}`；source 只能来自来源列表"
            )))
        }
    }
}

/// 记录原字节数后把文件截断为 0（保留文件本身与权限/属主）。
fn truncate_log(path: &Path) -> std::io::Result<u64> {
    let bytes = std::fs::metadata(path)?.len();
    let file = OpenOptions::new().write(true).truncate(true).open(path)?;
    drop(file);
    Ok(bytes)
}

fn docker_clear_error(err: DockerError) -> ApiError {
    match err {
        DockerError::NotFound(_) => ApiError::NotFound("该容器".into()),
        DockerError::NotInstalled => ApiError::BadRequest("这台机器没有安装 Docker".into()),
        DockerError::DaemonUnavailable(_) => ApiError::BadRequest("Docker daemon 无法连接".into()),
        DockerError::Timeout => ApiError::BadRequest("Docker 响应超时".into()),
        other => {
            tracing::error!(error = %other, "读取容器日志信息失败");
            ApiError::BadRequest("无法读取容器日志信息".into())
        }
    }
}

fn write_clear_audit(
    state: &AppState,
    who: &zaobot_core::model::Identity,
    ip: &str,
    detail: String,
) -> ApiResult<()> {
    // 密码永远不在这里出现；detail 只有来源与字节数/保留天数。
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        "log_clear",
        Some(&detail),
    )?;
    Ok(())
}

fn truncate_or_bad_request(path: &Path, what: &str) -> ApiResult<u64> {
    truncate_log(path).map_err(|e| {
        tracing::warn!(error = %e, path = %path.display(), "截断日志失败");
        ApiError::BadRequest(format!("{what}无法截断"))
    })
}

/// `POST /api/logs/clear`：当前密码再认证后截断受控日志。
///
/// 允许的目标见 [`parse_clear_target`]；审计日志与按单元 journal 删除一律
/// 拒绝。所有成功清理写一条 `log_clear` 审计，detail 只有来源与字节数 /
/// 保留天数，绝不包含密码。
pub async fn clear(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ClearRequest>,
) -> ApiResult<Json<Value>> {
    let target = parse_clear_target(&req.source, &req.confirm, req.keep_days)?;
    crate::auth::require_reauth(&state, &who, &ip, req.password.as_deref(), "logs.clear").await?;

    match target {
        ClearTarget::Docker(name) => {
            let client = state
                .docker
                .get(state.runner.clone())
                .await
                .ok_or_else(|| ApiError::BadRequest("这台机器没有安装 Docker".into()))?;
            let cname = ContainerName::parse(&name)
                .map_err(|e| ApiError::BadRequest(format!("容器名不合法：{e}")))?;
            let info = client.log_info(&cname).await.map_err(docker_clear_error)?;
            if !info.driver.eq_ignore_ascii_case("json-file") {
                return Err(ApiError::BadRequest(format!(
                    "容器日志驱动是 `{}`，只有 json-file 支持手动清空",
                    info.driver
                )));
            }
            let Some(raw_path) = info.path.filter(|p| !p.trim().is_empty()) else {
                return Err(ApiError::BadRequest(
                    "容器没有可截断的日志文件（不是文件日志驱动）".into(),
                ));
            };
            let path = PathBuf::from(raw_path);
            let ok_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.ends_with("-json.log"));
            if !ok_name {
                return Err(ApiError::BadRequest(
                    "容器日志文件不是 json-file 日志（文件名不以 -json.log 结尾）".into(),
                ));
            }
            let is_file = std::fs::metadata(&path)
                .map(|meta| meta.is_file())
                .unwrap_or(false);
            if !is_file {
                return Err(ApiError::BadRequest(
                    "容器日志路径不是普通文件，拒绝截断".into(),
                ));
            }
            let cleared = truncate_or_bad_request(&path, "容器日志文件")?;
            write_clear_audit(
                &state,
                &who,
                &ip,
                format!("app-docker:{name} cleared_bytes={cleared}"),
            )?;
            Ok(Json(json!({ "ok": true, "cleared_bytes": cleared })))
        }
        ClearTarget::Nginx { domain, error } => {
            let path = nginx_log_path(&state, &domain, error)?
                .ok_or_else(|| ApiError::NotFound(format!("站点 `{domain}` 的日志文件")))?;
            let cleared = truncate_or_bad_request(&path, "站点日志文件")?;
            let source_id = format!("nginx-{}:{domain}", if error { "error" } else { "access" });
            write_clear_audit(
                &state,
                &who,
                &ip,
                format!("{source_id} cleared_bytes={cleared}"),
            )?;
            Ok(Json(json!({ "ok": true, "cleared_bytes": cleared })))
        }
        ClearTarget::Waf => {
            let path =
                waf_log_path(&state)?.ok_or_else(|| ApiError::NotFound("WAF 拦截日志".into()))?;
            let cleared = truncate_or_bad_request(&path, "WAF 日志文件")?;
            write_clear_audit(
                &state,
                &who,
                &ip,
                format!("waf-block cleared_bytes={cleared}"),
            )?;
            Ok(Json(json!({ "ok": true, "cleared_bytes": cleared })))
        }
        ClearTarget::Fail2ban => {
            let Some(path) = fail2ban_file(&state)? else {
                return Err(ApiError::BadRequest(
                    "fail2ban 日志只有 journal 来源，不支持手动清空".into(),
                ));
            };
            let cleared = truncate_or_bad_request(&path, "fail2ban 日志文件")?;
            write_clear_audit(
                &state,
                &who,
                &ip,
                format!("fail2ban-log cleared_bytes={cleared}"),
            )?;
            Ok(Json(json!({ "ok": true, "cleared_bytes": cleared })))
        }
        ClearTarget::JournalAll { keep_days } => {
            let rotate_args = ["--rotate".to_string()];
            let rotate_ok = matches!(
                state
                    .runner
                    .run("journalctl", &rotate_args, JOURNAL_TIMEOUT)
                    .await,
                Ok(out) if out.success()
            );
            if !rotate_ok {
                tracing::warn!("journalctl --rotate 失败");
                return Err(ApiError::Internal(
                    "清理系统日志失败：journalctl --rotate 未成功".into(),
                ));
            }
            // 0 = 全部：journalctl 没有「全部删除」的开关，`--vacuum-time=1s`
            // 是官方等价写法。
            let time = if keep_days == 0 {
                "1s".to_string()
            } else {
                format!("{keep_days}d")
            };
            let vacuum_args = ["--vacuum-time".to_string(), time.clone()];
            let vacuum_ok = matches!(
                state
                    .runner
                    .run("journalctl", &vacuum_args, JOURNAL_VACUUM_TIMEOUT)
                    .await,
                Ok(out) if out.success()
            );
            if !vacuum_ok {
                tracing::warn!(time, "journalctl --vacuum-time 失败");
                return Err(ApiError::Internal(format!(
                    "清理系统日志失败：journalctl --vacuum-time={time} 未成功"
                )));
            }
            write_clear_audit(
                &state,
                &who,
                &ip,
                format!("journal-all keep_days={keep_days}"),
            )?;
            Ok(Json(json!({ "ok": true, "keep_days": keep_days })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::Value;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::model::Identity;
    use zaobot_playbook::Engine;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        // `with_runner` 会同时重建只读工具注册表，`/logs/apps` 走的
        // `service_list` 才不会去碰宿主的 systemctl。
        let mut st = AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new()));
        // 测试永远不读宿主的 /var/log/fail2ban.log
        st.sys_root = st.cfg.data_dir.join("host-root");
        std::fs::create_dir_all(st.sys_root.join("var/log")).unwrap();
        st
    }

    fn with_runner(st: AppState, runner: Arc<MockRunner>) -> AppState {
        let dynr: Arc<dyn CommandRunner> = runner;
        let mut st = st.with_runner(dynr.clone());
        st.engine = Arc::new(Engine::new(dynr));
        st
    }

    fn create_site(st: &AppState, domain: &str) {
        let dir = sites_dir(st);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{domain}.conf")),
            format!("server {{ server_name {domain}; }}\n"),
        )
        .unwrap();
    }

    fn logs_dir(st: &AppState) -> PathBuf {
        let dir = st.cfg.data_dir.join("nginx").join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_log(st: &AppState, domain: &str, error: bool, body: &str) -> PathBuf {
        let path = logs_dir(st).join(format!(
            "{domain}.{}.log",
            if error { "error" } else { "access" }
        ));
        std::fs::write(&path, body).unwrap();
        path
    }

    async fn tail_json(
        st: &AppState,
        source: &str,
        lines: Option<u32>,
        filter: Option<&str>,
        level: Option<&str>,
    ) -> ApiResult<Value> {
        let Json(v) = tail(
            State(st.clone()),
            auth(),
            Query(TailQuery {
                source: Some(source.into()),
                lines,
                filter: filter.map(str::to_string),
                level: level.map(str::to_string),
            }),
        )
        .await?;
        Ok(v)
    }

    fn item<'a>(v: &'a Value, id: &str) -> &'a Value {
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == id)
            .unwrap_or_else(|| panic!("来源 {id} 不存在：{v}"))
    }

    #[tokio::test]
    async fn sources_without_nginx_reports_unavailable_units_and_files() {
        let st = state("logs-src-empty");
        let Json(v) = sources(State(st), auth()).await.unwrap();

        assert_eq!(item(&v, "zaobot-audit")["available"], true);
        assert_eq!(item(&v, "zaobot-login")["available"], true);
        assert_eq!(item(&v, "journal-zaobot")["available"], false);
        assert_eq!(item(&v, "journal-nginx")["available"], false);
        assert_eq!(item(&v, "journal-ssh")["available"], false);
        assert_eq!(item(&v, "journal-fail2ban")["available"], false);
        assert_eq!(item(&v, "waf-block")["available"], false);
        assert_eq!(item(&v, "fail2ban-log")["available"], false);
        assert!(
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|i| !i["id"].as_str().unwrap().starts_with("nginx-access:"))
        );
    }

    #[tokio::test]
    async fn sources_lists_registered_sites_and_existing_logs() {
        let st = state("logs-src-sites");
        create_site(&st, "example.com");
        write_log(&st, "example.com", false, "GET / 200\n");
        let Json(v) = sources(State(st), auth()).await.unwrap();

        let access = item(&v, "nginx-access:example.com");
        assert_eq!(access["available"], true, "{access}");
        let error = item(&v, "nginx-error:example.com");
        assert_eq!(error["available"], false);
        assert!(error["note"].as_str().unwrap().contains("尚未生成"));
    }

    #[tokio::test]
    async fn sources_waf_and_fail2ban_files() {
        let st = state("logs-src-files");
        let waf = st.cfg.data_dir.join("waf");
        std::fs::create_dir_all(&waf).unwrap();
        std::fs::write(waf.join("block.log"), "blocked\n").unwrap();
        std::fs::write(st.sys_root.join("var/log/fail2ban.log"), "jail\n").unwrap();

        let Json(v) = sources(State(st), auth()).await.unwrap();
        assert_eq!(item(&v, "waf-block")["available"], true);
        assert_eq!(item(&v, "fail2ban-log")["available"], true);
        assert_eq!(item(&v, "fail2ban-log")["kind"], "file");
    }

    #[tokio::test]
    async fn sources_probes_ssh_then_sshd_and_notes_the_choice() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["cat", "nginx"], CmdOutput::ok(""))
                .stub_args(
                    "systemctl",
                    &["cat", "ssh"],
                    CmdOutput::fail(1, "Unit ssh.service not found."),
                )
                .stub_args("systemctl", &["cat", "sshd"], CmdOutput::ok("")),
        );
        let st = with_runner(state("logs-src-probe"), runner);
        let Json(v) = sources(State(st), auth()).await.unwrap();

        assert_eq!(item(&v, "journal-nginx")["available"], true);
        let ssh = item(&v, "journal-ssh");
        assert_eq!(ssh["available"], true);
        assert!(
            ssh["note"].as_str().unwrap().contains("sshd"),
            "ssh 不存在时应回退 sshd：{ssh}"
        );
        assert_eq!(item(&v, "journal-zaobot")["available"], false);
    }

    #[tokio::test]
    async fn tail_clamps_lines_to_1_and_2000() {
        let st = state("logs-tail-clamp");
        create_site(&st, "example.com");
        let body = (0..2500)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        write_log(&st, "example.com", false, &body);

        let one = tail_json(&st, "nginx-access:example.com", Some(0), None, None)
            .await
            .unwrap();
        assert_eq!(one["lines"].as_array().unwrap().len(), 1);
        assert_eq!(one["truncated"], true);

        let many = tail_json(&st, "nginx-access:example.com", Some(99_999), None, None)
            .await
            .unwrap();
        assert_eq!(many["lines"].as_array().unwrap().len(), 2000);
        assert_eq!(many["truncated"], true);
        assert_eq!(many["lines"][1999], "line 2499");
    }

    #[tokio::test]
    async fn tail_replaces_bad_utf8_instead_of_failing() {
        let st = state("logs-tail-utf8");
        create_site(&st, "example.com");
        std::fs::write(
            logs_dir(&st).join("example.com.access.log"),
            b"ok\n\xff\xfe broken\nend\n",
        )
        .unwrap();

        let v = tail_json(&st, "nginx-access:example.com", Some(10), None, None)
            .await
            .unwrap();
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3);
        assert!(
            lines
                .iter()
                .any(|l| l.as_str().unwrap().contains('\u{FFFD}')),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn tail_reads_at_most_512kb_and_drops_the_partial_first_line() {
        let st = state("logs-tail-512k");
        create_site(&st, "example.com");
        let mut body = String::from("OLD-SENTINEL first line\n");
        while body.len() < 700 * 1024 {
            body.push_str("padding line for the old region\n");
        }
        body.push_str("TAIL-LINE\n");
        write_log(&st, "example.com", false, &body);

        let v = tail_json(&st, "nginx-access:example.com", Some(2000), None, None)
            .await
            .unwrap();
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(v["truncated"], true);
        assert!(
            lines
                .iter()
                .all(|l| !l.as_str().unwrap().contains("OLD-SENTINEL")),
            "512 KB 之外的内容被读进来了"
        );
        assert_eq!(lines.last().unwrap(), "TAIL-LINE");
        assert!(
            lines[0].as_str().unwrap().starts_with("padding line"),
            "被截断的首行必须整行丢弃：{}",
            lines[0]
        );
    }

    #[tokio::test]
    async fn tail_filter_is_case_insensitive_substring() {
        let st = state("logs-tail-filter");
        create_site(&st, "example.com");
        write_log(
            &st,
            "example.com",
            false,
            "ERROR one\nerror two\nINFO three\n",
        );

        let v = tail_json(
            &st,
            "nginx-access:example.com",
            Some(10),
            Some("ErRoR"),
            None,
        )
        .await
        .unwrap();
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|l| l.as_str().unwrap().to_lowercase().contains("error")),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn tail_rejects_overlong_filter_instead_of_truncating() {
        let st = state("logs-tail-filter-long");
        let long = "x".repeat(MAX_FILTER_CHARS + 1);
        let err = tail_json(&st, "zaobot-audit", Some(10), Some(&long), None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m.contains("200")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn tail_level_filter_applies_to_error_logs() {
        let st = state("logs-tail-level");
        create_site(&st, "example.com");
        write_log(
            &st,
            "example.com",
            true,
            "2026/11/20 [error] one\n2026/11/20 [warn] two\n2026/11/20 [info] three\nplain\n",
        );

        let errors = tail_json(
            &st,
            "nginx-error:example.com",
            Some(10),
            None,
            Some("error"),
        )
        .await
        .unwrap();
        let lines = errors["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].as_str().unwrap().contains("[error]"));

        let warns = tail_json(&st, "nginx-error:example.com", Some(10), None, Some("warn"))
            .await
            .unwrap();
        assert_eq!(warns["lines"].as_array().unwrap().len(), 1);

        let bad = tail_json(
            &st,
            "nginx-error:example.com",
            Some(10),
            None,
            Some("fatal"),
        )
        .await
        .unwrap_err();
        assert!(matches!(bad, ApiError::BadRequest(_)));
    }

    #[tokio::test]
    async fn journal_argv_is_exact_and_overfetches_three_times() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["cat", "zaobot"], CmdOutput::ok(""))
                .stub_ok("journalctl", "2026-11-20T12:00:00+0800 zaobot: started\n"),
        );
        let st = with_runner(state("logs-journal-argv"), runner.clone());

        let v = tail_json(&st, "journal-zaobot", Some(10), None, None)
            .await
            .unwrap();
        assert_eq!(v["available"], true);
        assert_eq!(v["lines"].as_array().unwrap().len(), 1);

        let calls = runner.calls();
        assert!(
            calls.iter().any(|c| c == "systemctl cat zaobot"),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c == "journalctl -u zaobot -n 30 --no-pager -o short-iso"),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.contains("sh -c")),
            "不允许经过 shell"
        );
    }

    #[tokio::test]
    async fn journal_ssh_falls_back_to_sshd() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "systemctl",
                    &["cat", "ssh"],
                    CmdOutput::fail(1, "Unit ssh.service not found."),
                )
                .stub_args("systemctl", &["cat", "sshd"], CmdOutput::ok(""))
                .stub_ok("journalctl", "2026-11-20T12:00:00+0800 sshd: accepted\n"),
        );
        let st = with_runner(state("logs-journal-sshd"), runner.clone());

        let v = tail_json(&st, "journal-ssh", Some(5), None, None)
            .await
            .unwrap();
        assert_eq!(v["available"], true);
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "journalctl -u sshd -n 15 --no-pager -o short-iso"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn journal_failure_returns_empty_and_unavailable() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["cat", "zaobot"], CmdOutput::ok(""))
                .stub_args(
                    "journalctl",
                    &["-u", "zaobot"],
                    CmdOutput::fail(1, "Failed to connect to bus"),
                ),
        );
        let st = with_runner(state("logs-journal-fail"), runner);
        let v = tail_json(&st, "journal-zaobot", Some(20), None, None)
            .await
            .unwrap();
        assert_eq!(v["available"], false);
        assert!(v["lines"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn journal_filter_runs_in_memory_after_fetch() {
        let body = (0..9)
            .map(|i| {
                format!(
                    "2026-11-20T12:00:0{i}Z host zaobot[1]: {}",
                    if i % 3 == 0 { "ERROR boom" } else { "info ok" }
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["cat", "zaobot"], CmdOutput::ok(""))
                .stub_ok("journalctl", &body),
        );
        let st = with_runner(state("logs-journal-filter"), runner);
        let v = tail_json(&st, "journal-zaobot", Some(10), None, Some("error"))
            .await
            .unwrap();
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3);
        assert!(lines.iter().all(|l| l.as_str().unwrap().contains("ERROR")));
    }

    #[tokio::test]
    async fn domain_validation_rejects_paths_and_unknown_sites() {
        let st = state("logs-domain-bad");
        create_site(&st, "example.com");
        for source in [
            "nginx-access:..",
            "nginx-access:a/b",
            "nginx-access:a b",
            "nginx-access:a\\b",
            "nginx-access:missing.example",
            "nginx-error:.",
        ] {
            let err = tail_json(&st, source, Some(10), None, None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "{source} 应当被拒绝：{err:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn domain_symlink_escape_is_forbidden() {
        let st = state("logs-symlink");
        create_site(&st, "example.com");
        let outside = st.cfg.data_dir.join("outside-secret.log");
        std::fs::write(&outside, "SECRET\n").unwrap();
        let link = logs_dir(&st).join("example.com.access.log");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let err = tail_json(&st, "nginx-access:example.com", Some(10), None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::Forbidden(_)),
            "软链逃逸必须 403：{err:?}"
        );
    }

    #[tokio::test]
    async fn download_caps_at_5mb_and_sets_headers() {
        let st = state("logs-download");
        create_site(&st, "example.com");
        let mut body = String::from("OLD-SENTINEL\n");
        while body.len() < 6 * 1024 * 1024 {
            body.push_str("0123456789abcdef0123456789abcdef\n");
        }
        body.push_str("TAIL-LINE\n");
        write_log(&st, "example.com", false, &body);

        let resp = download(
            State(st),
            auth(),
            Query(DownloadQuery {
                source: Some("nginx-access:example.com".into()),
                max: Some(99_999_999),
            }),
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let ct = resp
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(ct.starts_with("text/plain"), "{ct}");
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-store"
        );
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_DISPOSITION)
                .unwrap()
                .to_str()
                .unwrap(),
            "attachment; filename=\"nginx-access:example.com.log\""
        );

        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        assert!(
            bytes.len() as u64 <= DOWNLOAD_MAX_BYTES,
            "下载超过 5 MB：{}",
            bytes.len()
        );
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains("OLD-SENTINEL"), "下载读过了 5 MB 窗口");
        assert!(text.trim_end().ends_with("TAIL-LINE"));
    }

    #[tokio::test]
    async fn download_unknown_source_is_400() {
        let st = state("logs-download-bad");
        let err = download(
            State(st),
            auth(),
            Query(DownloadQuery {
                source: Some("/etc/passwd".into()),
                max: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn tail_unknown_source_is_400() {
        let st = state("logs-tail-unknown");
        let err = tail_json(&st, "syslog", Some(10), None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
    }

    #[tokio::test]
    async fn audit_source_returns_recent_n_and_login_source_filters_actions() {
        let st = state("logs-audit");
        for (ts, action) in [
            (1_700_000_000, "site_create"),
            (1_700_000_010, "login_failed"),
            (1_700_000_020, "waf_settings"),
            (1_700_000_030, "login"),
            (1_700_000_040, "login_locked"),
        ] {
            st.db
                .audit_at(ts, Some(1), Some("admin"), Some("1.2.3.4"), action, None)
                .unwrap();
        }

        let audit = tail_json(&st, "zaobot-audit", Some(3), None, None)
            .await
            .unwrap();
        let lines = audit["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[0].as_str().unwrap().contains("waf_settings"));
        assert!(lines[2].as_str().unwrap().contains("login_locked"));
        assert!(lines[0].as_str().unwrap().starts_with("2023-11-14T"));

        let login = tail_json(&st, "zaobot-login", Some(10), None, None)
            .await
            .unwrap();
        let lines = login["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 3, "{lines:?}");
        for line in lines {
            let line = line.as_str().unwrap();
            assert!(
                line.contains("login_failed")
                    || line.contains("login_locked")
                    || line.split(' ').any(|w| w == "login"),
                "{line}"
            );
            assert!(!line.contains("site_create") && !line.contains("waf_settings"));
        }
    }

    #[tokio::test]
    async fn all_log_routes_require_login() {
        let st = state("logs-auth");
        let app = crate::build_router(st);
        for uri in [
            "/api/logs/sources",
            "/api/logs/tail?source=zaobot-audit",
            "/api/logs/download?source=zaobot-audit",
            "/api/logs/apps",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/logs/clear")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"source":"waf-block","confirm":"waf-block"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn log_routes_have_no_write_verbs() {
        let st = state("logs-405");
        let app = crate::build_router(st);
        for uri in [
            "/api/logs/sources",
            "/api/logs/tail",
            "/api/logs/download",
            "/api/logs/apps",
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED, "{uri}");
        }
    }

    // ---------------- 应用日志列表 / 读取 ----------------

    const TEST_PASSWORD: &str = "ZaoBot-Test-12345";

    fn seed_admin(st: &AppState) {
        static HASH: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        let hash = HASH.get_or_init(|| zaobot_core::auth::hash_password(TEST_PASSWORD).unwrap());
        st.db.create_user("admin", hash, false).unwrap();
    }

    fn docker_version() -> CmdOutput {
        CmdOutput::ok("Docker version 27.3.1, build abc\n")
    }

    fn docker_line(name: &str, image: &str, state: &str) -> String {
        json!({
            "Names": name,
            "Image": image,
            "State": state,
            "Status": "Up",
            "Ports": "",
            "CreatedAt": "now",
            "Labels": "",
        })
        .to_string()
    }

    #[tokio::test]
    async fn apps_lists_docker_then_systemd_sorted_and_filtered() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], docker_version())
                .stub_args(
                    "docker",
                    &["ps"],
                    CmdOutput::ok(format!(
                        "{}\n{}\n",
                        docker_line("web", "nginx:latest", "running"),
                        docker_line("Alpha", "redis:7", "exited"),
                    )),
                )
                .stub_args(
                    "systemctl",
                    &["list-units"],
                    CmdOutput::ok(
                        "nginx.service    loaded active running A high performance web server\n\
                         ssh.socket       loaded active running ssh socket\n\
                         bad.service      loaded failed failed  Something broke\n",
                    ),
                ),
        );
        let st = with_runner(state("logs-apps"), runner.clone());

        let Json(v) = apps(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 4, "{v}");

        // 容器在前，同类按名字不区分大小写：Alpha < web。
        assert_eq!(items[0]["id"], "app-docker:Alpha");
        assert_eq!(items[0]["kind"], "docker");
        assert_eq!(items[0]["state"], "exited");
        assert_eq!(items[0]["description"], "redis:7");
        assert_eq!(items[0]["available"], true);
        assert_eq!(items[0]["clearable"], true);
        assert_eq!(items[1]["id"], "app-docker:web");

        // 然后 systemd，只保留 .service：ssh.socket 被过滤。
        assert_eq!(items[2]["id"], "app-unit:bad.service");
        assert_eq!(items[2]["name"], "bad");
        assert_eq!(items[2]["kind"], "systemd");
        assert_eq!(items[2]["state"], "failed");
        assert_eq!(items[2]["clearable"], false);
        assert!(
            items[2]["note"].as_str().unwrap().contains("journald"),
            "{items:?}"
        );
        assert_eq!(items[3]["id"], "app-unit:nginx.service");
        assert_eq!(items[3]["description"], "A high performance web server");

        assert_eq!(v["docker"]["installed"], true);
        assert!(v["docker"]["reason"].is_null());
        assert!(v["note"].is_null());

        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("systemctl list-units --type=service --all")),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c == "docker ps -a --format {{json .}}"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn apps_without_docker_reports_reason_and_still_lists_units() {
        let runner = Arc::new(MockRunner::new().stub_args(
            "systemctl",
            &["list-units"],
            CmdOutput::ok("nginx.service loaded active running web server\n"),
        ));
        let st = with_runner(state("logs-apps-nodocker"), runner);

        let Json(v) = apps(State(st), auth()).await.unwrap();
        assert_eq!(v["docker"]["installed"], false);
        let reason = v["docker"]["reason"].as_str().expect("没装必须给原因");
        assert!(reason.contains("没找到 docker"), "{reason}");
        assert!(!reason.contains("/var/run"), "reason 泄露了路径：{reason}");

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "app-unit:nginx.service");
    }

    #[tokio::test]
    async fn apps_systemd_failure_is_a_note_not_a_500() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], docker_version())
                .stub_args(
                    "docker",
                    &["ps"],
                    CmdOutput::ok(format!(
                        "{}\n",
                        docker_line("web", "nginx:latest", "running")
                    )),
                ),
        );
        // systemctl 没打桩 → 工具返回 Unavailable。
        let st = with_runner(state("logs-apps-nosd"), runner);

        let Json(v) = apps(State(st), auth()).await.unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["items"][0]["id"], "app-docker:web");
        assert!(v["note"].as_str().unwrap().contains("systemd"), "{v}");
    }

    #[tokio::test]
    async fn apps_tool_note_is_hidden_from_the_response() {
        let runner = Arc::new(MockRunner::new().stub_args(
            "systemctl",
            &["list-units"],
            CmdOutput::fail(1, "Failed to get D-Bus connection at /secret/path"),
        ));
        let st = with_runner(state("logs-apps-note"), runner);

        let Json(v) = apps(State(st), auth()).await.unwrap();
        let note = v["note"].as_str().expect("必须给出降级说明");
        assert!(!note.contains("secret") && !note.contains('/'), "{note}");
        assert_eq!(v["docker"]["installed"], false);
    }

    #[tokio::test]
    async fn app_unit_tail_uses_exact_journal_argv_and_level_filter() {
        let body = "2026-11-20T12:00:00Z host nginx[1]: ERROR boom\n\
                    2026-11-20T12:00:01Z host nginx[1]: info ok\n\
                    2026-11-20T12:00:02Z host nginx[1]: error again\n";
        let runner = Arc::new(MockRunner::new().stub_args(
            "journalctl",
            &["-u", "nginx.service"],
            CmdOutput::ok(body),
        ));
        let st = with_runner(state("logs-app-unit"), runner.clone());

        let v = tail_json(&st, "app-unit:nginx.service", Some(2), None, Some("error"))
            .await
            .unwrap();
        assert_eq!(v["source"], "app-unit:nginx.service");
        assert_eq!(v["available"], true);
        let lines = v["lines"].as_array().unwrap();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|l| l.as_str().unwrap().to_lowercase().contains("error"))
        );
        assert!(
            runner
                .calls()
                .iter()
                .any(|c| c == "journalctl -u nginx.service -n 6 --no-pager -o short-iso"),
            "{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn app_sources_validate_names_without_spawning() {
        let runner = Arc::new(MockRunner::new());
        let st = with_runner(state("logs-app-bad"), runner.clone());
        for source in [
            "app-unit:../etc/passwd.service",
            "app-unit:nginx.socket",
            "app-unit:nginx",
            "app-docker:bad name",
            "app-docker:-rf",
        ] {
            let err = tail_json(&st, source, Some(5), None, None)
                .await
                .unwrap_err();
            assert!(matches!(err, ApiError::BadRequest(_)), "{source}: {err:?}");
        }
        assert!(
            runner.calls().is_empty(),
            "非法名字不该起子进程：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn app_docker_tail_reads_logs_and_level_filter_is_ignored() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], docker_version())
                .stub_args(
                    "docker",
                    &["logs"],
                    CmdOutput::ok(
                        "2026-11-20T12:00:00Z ERROR boom\n2026-11-20T12:00:01Z info ok\n",
                    ),
                ),
        );
        let st = with_runner(state("logs-app-docker"), runner.clone());

        let v = tail_json(&st, "app-docker:web-1", Some(2), None, Some("error"))
            .await
            .unwrap();
        assert_eq!(v["source"], "app-docker:web-1");
        assert_eq!(v["available"], true);
        assert_eq!(
            v["lines"].as_array().unwrap().len(),
            2,
            "docker 来源不是 level_capable，level 必须被忽略"
        );
        assert!(
            runner
                .calls()
                .iter()
                .any(|c| c == "docker logs --tail 2 --timestamps web-1"),
            "{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn app_docker_without_docker_is_unavailable_not_500() {
        let st = with_runner(
            state("logs-app-docker-missing"),
            Arc::new(MockRunner::new()),
        );
        let v = tail_json(&st, "app-docker:web-1", Some(5), None, None)
            .await
            .unwrap();
        assert_eq!(v["available"], false);
        assert!(v["lines"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn download_supports_app_unit_and_docker() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "journalctl",
                    &["-u", "nginx.service"],
                    CmdOutput::ok("unit line\n"),
                )
                .stub_args("docker", &["--version"], docker_version())
                .stub_args("docker", &["logs"], CmdOutput::ok("docker line\n")),
        );
        let st = with_runner(state("logs-download-app"), runner);

        let resp = download(
            State(st.clone()),
            auth(),
            Query(DownloadQuery {
                source: Some("app-unit:nginx.service".into()),
                max: None,
            }),
        )
        .await
        .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes), "unit line");

        let resp = download(
            State(st),
            auth(),
            Query(DownloadQuery {
                source: Some("app-docker:web-1".into()),
                max: None,
            }),
        )
        .await
        .unwrap();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(String::from_utf8_lossy(&bytes), "docker line\n");
    }

    #[tokio::test]
    async fn download_docker_daemon_error_hides_the_socket_path() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], docker_version())
                .stub_args(
                    "docker",
                    &["logs"],
                    CmdOutput::fail(
                        1,
                        "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
                    ),
                ),
        );
        let st = with_runner(state("logs-download-daemon"), runner);
        let err = download(
            State(st),
            auth(),
            Query(DownloadQuery {
                source: Some("app-docker:web-1".into()),
                max: None,
            }),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => {
                assert_eq!(msg, "Docker daemon 无法连接");
                assert!(!msg.contains("docker.sock"), "{msg}");
            }
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn download_app_unit_unavailable_is_404() {
        let st = with_runner(
            state("logs-download-unit-missing"),
            Arc::new(MockRunner::new()),
        );
        let err = download(
            State(st),
            auth(),
            Query(DownloadQuery {
                source: Some("app-unit:nginx.service".into()),
                max: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "{err:?}");
    }

    // ---------------- 受控清理 ----------------

    fn clear_req(
        source: &str,
        confirm: &str,
        password: Option<&str>,
        keep_days: Option<u32>,
    ) -> ClearRequest {
        ClearRequest {
            source: source.into(),
            confirm: confirm.into(),
            password: password.map(str::to_string),
            keep_days,
        }
    }

    async fn do_clear(
        st: &AppState,
        source: &str,
        confirm: &str,
        password: Option<&str>,
        keep_days: Option<u32>,
    ) -> ApiResult<Value> {
        let Json(v) = clear(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(clear_req(source, confirm, password, keep_days)),
        )
        .await?;
        Ok(v)
    }

    #[tokio::test]
    async fn clear_docker_json_log_truncates_and_audits_without_password() {
        let st = state("logs-clear-docker");
        seed_admin(&st);
        let path = st.cfg.data_dir.join("web-json.log");
        let body = b"container output\n";
        std::fs::write(&path, body).unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], docker_version())
                .stub_args(
                    "docker",
                    &["inspect"],
                    CmdOutput::ok(format!("json-file\t{}\n", path.display())),
                ),
        );
        let st = with_runner(st, runner);

        let v = do_clear(&st, "app-docker:web", "web", Some(TEST_PASSWORD), None)
            .await
            .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["cleared_bytes"], body.len() as u64);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "文件必须被截断");

        let audit = st.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|a| a.action == "log_clear")
            .expect("清空容器日志必须审计");
        let detail = row.detail.as_deref().unwrap_or("");
        assert!(detail.contains("app-docker:web"), "{detail}");
        assert!(
            detail.contains(&format!("cleared_bytes={}", body.len())),
            "{detail}"
        );
        assert!(
            !detail.contains(TEST_PASSWORD),
            "审计不能包含密码：{detail}"
        );
    }

    #[tokio::test]
    async fn clear_docker_rejects_non_json_driver_bad_suffix_and_bad_output() {
        for (i, (raw, want)) in [
            (
                "local\t/var/lib/docker/containers/a/a-json.log\n",
                "只有 json-file",
            ),
            ("json-file\t/var/lib/docker/not-a-log.txt\n", "-json.log"),
            ("garbage-without-tab\n", "无法读取容器日志信息"),
        ]
        .into_iter()
        .enumerate()
        {
            // 每个用例独立 AppState：Docker 探测结果会缓存，共享缓存会让
            // 后面的用例继续用第一个 runner 的 inspect 输出。
            let st = state(&format!("logs-clear-docker-bad-{i}"));
            seed_admin(&st);
            let runner = Arc::new(
                MockRunner::new()
                    .stub_args("docker", &["--version"], docker_version())
                    .stub_args("docker", &["inspect"], CmdOutput::ok(raw)),
            );
            let st = with_runner(st, runner);
            let err = do_clear(&st, "app-docker:web", "web", Some(TEST_PASSWORD), None)
                .await
                .unwrap_err();
            match err {
                ApiError::BadRequest(msg) => assert!(msg.contains(want), "{raw:?}: {msg}"),
                other => panic!("{raw:?} 应当 400：{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn clear_nginx_waf_and_fail2ban_files() {
        let st = state("logs-clear-files");
        seed_admin(&st);
        create_site(&st, "example.com");
        let access = write_log(&st, "example.com", false, "GET / 200\n");
        let waf_dir = st.cfg.data_dir.join("waf");
        std::fs::create_dir_all(&waf_dir).unwrap();
        let waf = waf_dir.join("block.log");
        std::fs::write(&waf, "blocked\n").unwrap();
        let f2b = st.sys_root.join("var/log/fail2ban.log");
        std::fs::write(&f2b, "jail\n").unwrap();
        let st = with_runner(st, Arc::new(MockRunner::new()));

        let v = do_clear(
            &st,
            "nginx-access:example.com",
            "example.com",
            Some(TEST_PASSWORD),
            None,
        )
        .await
        .unwrap();
        assert_eq!(v["cleared_bytes"], 10);
        assert_eq!(std::fs::metadata(&access).unwrap().len(), 0);

        let v = do_clear(&st, "waf-block", "waf-block", Some(TEST_PASSWORD), None)
            .await
            .unwrap();
        assert_eq!(v["cleared_bytes"], 8);
        assert_eq!(std::fs::metadata(&waf).unwrap().len(), 0);

        let v = do_clear(
            &st,
            "fail2ban-log",
            "fail2ban-log",
            Some(TEST_PASSWORD),
            None,
        )
        .await
        .unwrap();
        assert_eq!(v["cleared_bytes"], 5);
        assert_eq!(std::fs::metadata(&f2b).unwrap().len(), 0);

        let details: Vec<String> = st
            .db
            .recent_audit(20)
            .unwrap()
            .into_iter()
            .filter(|a| a.action == "log_clear")
            .filter_map(|a| a.detail)
            .collect();
        assert_eq!(details.len(), 3, "{details:?}");
        assert!(
            details
                .iter()
                .any(|d| d.contains("nginx-access:example.com"))
        );
        assert!(details.iter().any(|d| d.contains("waf-block")));
        assert!(details.iter().any(|d| d.contains("fail2ban-log")));
    }

    #[tokio::test]
    async fn clear_fail2ban_without_a_file_is_400() {
        let st = state("logs-clear-f2b-journal");
        seed_admin(&st);
        let st = with_runner(st, Arc::new(MockRunner::new()));
        let err = do_clear(
            &st,
            "fail2ban-log",
            "fail2ban-log",
            Some(TEST_PASSWORD),
            None,
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => assert!(msg.contains("journal"), "{msg}"),
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn clear_journal_all_runs_rotate_then_vacuum() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("journalctl", &["--rotate"], CmdOutput::ok(""))
                .stub_args("journalctl", &["--vacuum-time"], CmdOutput::ok("")),
        );
        let st = state("logs-clear-journal-all");
        seed_admin(&st);
        let st = with_runner(st, runner.clone());

        let v = do_clear(
            &st,
            "journal-all",
            "journal-all",
            Some(TEST_PASSWORD),
            Some(0),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["keep_days"], 0);
        let calls = runner.calls();
        let rotate = calls
            .iter()
            .position(|c| c == "journalctl --rotate")
            .expect("必须运行 journalctl --rotate");
        let vacuum = calls
            .iter()
            .position(|c| c == "journalctl --vacuum-time 1s")
            .expect("keep_days=0 必须用 1s");
        assert!(rotate < vacuum, "先 rotate 再 vacuum：{calls:?}");

        let v = do_clear(&st, "journal-all", "journal-all", Some(TEST_PASSWORD), None)
            .await
            .unwrap();
        assert_eq!(v["keep_days"], 7, "缺省保留 7 天");
        assert!(
            runner
                .calls()
                .iter()
                .any(|c| c == "journalctl --vacuum-time 7d")
        );

        let audit = st.db.recent_audit(20).unwrap();
        assert!(
            audit.iter().any(|a| a.action == "log_clear"
                && a.detail.as_deref().unwrap_or("").contains("keep_days=0")),
            "审计必须记录保留天数"
        );
    }

    #[tokio::test]
    async fn clear_journal_all_rotate_failure_is_a_readable_500() {
        let runner = Arc::new(MockRunner::new().stub_args(
            "journalctl",
            &["--rotate"],
            CmdOutput::fail(1, "boom at /var/log/journal"),
        ));
        let st = state("logs-clear-journal-fail");
        seed_admin(&st);
        let st = with_runner(st, runner.clone());

        let err = do_clear(&st, "journal-all", "journal-all", Some(TEST_PASSWORD), None)
            .await
            .unwrap_err();
        match err {
            ApiError::Internal(msg) => {
                assert!(msg.contains("rotate"), "{msg}");
                assert!(!msg.contains("/var/log/journal"), "不能泄露 stderr：{msg}");
            }
            other => panic!("应当 500：{other:?}"),
        }
        assert!(
            runner.calls().iter().all(|c| !c.contains("--vacuum-time")),
            "rotate 失败后不能再 vacuum"
        );
    }

    #[tokio::test]
    async fn clear_journal_all_rejects_bad_keep_days_before_reauth() {
        let runner = Arc::new(MockRunner::new());
        let st = with_runner(state("logs-clear-journal-days"), runner.clone());
        let err = do_clear(&st, "journal-all", "journal-all", None, Some(366))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => assert!(msg.contains("keep_days"), "{msg}"),
            other => panic!("应当 400：{other:?}"),
        }
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn clear_refuses_audit_logs_and_per_unit_journal() {
        let runner = Arc::new(MockRunner::new());
        let st = with_runner(state("logs-clear-refuse"), runner.clone());

        for source in ["zaobot-audit", "zaobot-login"] {
            let err = do_clear(&st, source, source, None, None).await.unwrap_err();
            match err {
                ApiError::BadRequest(msg) => assert!(msg.contains("审计日志"), "{msg}"),
                other => panic!("{source} 应当 400：{other:?}"),
            }
        }
        for source in [
            "journal-zaobot",
            "journal-nginx",
            "journal-cron",
            "app-unit:nginx.service",
        ] {
            let err = do_clear(&st, source, source, None, None).await.unwrap_err();
            match err {
                ApiError::BadRequest(msg) => {
                    assert!(msg.contains("journald"), "{source}: {msg}")
                }
                other => panic!("{source} 应当 400：{other:?}"),
            }
        }
        let err = do_clear(&st, "syslog", "syslog", None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
        assert!(runner.calls().is_empty());
    }

    #[tokio::test]
    async fn clear_confirm_mismatch_is_400_before_password_check() {
        let st = state("logs-clear-confirm");
        let err = do_clear(&st, "app-docker:web", "other", None, None)
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => assert!(msg.contains("confirm"), "{msg}"),
            other => panic!("应当 400：{other:?}"),
        }
        for (source, confirm) in [
            ("waf-block", "other"),
            ("fail2ban-log", "other"),
            ("journal-all", "other"),
            ("nginx-access:example.com", "other"),
        ] {
            let err = do_clear(&st, source, confirm, None, None)
                .await
                .unwrap_err();
            assert!(matches!(err, ApiError::BadRequest(_)), "{source}: {err:?}");
        }
    }

    #[tokio::test]
    async fn clear_requires_password_and_rejects_wrong_password() {
        let st = state("logs-clear-password");
        seed_admin(&st);
        let path = st.cfg.data_dir.join("web-json.log");
        std::fs::write(&path, b"data\n").unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], docker_version())
                .stub_args(
                    "docker",
                    &["inspect"],
                    CmdOutput::ok(format!("json-file\t{}\n", path.display())),
                ),
        );
        let st = with_runner(st, runner);

        let err = do_clear(&st, "app-docker:web", "web", None, None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            5,
            "没有再认证不能截断"
        );

        let err = do_clear(&st, "app-docker:web", "web", Some("wrong-password"), None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 5);

        let audit = st.db.recent_audit(10).unwrap();
        assert!(
            audit
                .iter()
                .any(|a| a.action == "reauth_failed" && a.detail.as_deref() == Some("logs.clear")),
            "失败再认证必须审计"
        );
    }
}
