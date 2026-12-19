//! 定时任务 / 定时器只读接口（M22-08）。
//!
//! ```text
//! GET /api/timers → { timers, cron, notes, skipped, truncated }
//! ```
//!
//! **没有查询参数，也没有写端点。** 创建 / 修改 / 删除 cron、启停或编辑
//! systemd timer、立即执行任务都不在这里：面板不调用 `crontab`、不调用
//! `systemctl start|stop|enable|disable`，也不执行 crontab 里的任何命令。
//!
//! 数据来源只有两块：
//!
//! - `systemd` timer：固定 argv
//!   `systemctl list-timers --all --no-pager --plain --no-legend --timestamp=unix`
//!   （`LC_ALL=C` 只影响输出语言，不经过 shell），解析
//!   unit / activates / next / last / left / passed。systemd 257 实测仍输出
//!   日期 + 时间 + 时区（LEFT 是没有 `left` 字面量的纯时长），因此解析同时接受
//!   `@<epoch>` 与日期列两种形态。**不读** timer unit 文件，不读 `ExecStart`，
//!   不读 systemd journal；非 systemd / 受限容器返回 `timers: null` + note，
//!   不伪造 0 个。
//! - `cron`：固定路径 `/etc/crontab`、`/etc/cron.d/*`、用户 crontab 根
//!   `/var/spool/cron/crontabs` 与 `/var/spool/cron`，以及 run-parts 目录
//!   `/etc/cron.{hourly,daily,weekly,monthly}/*`。系统文件是 6 段格式
//!   （5 段 schedule + user + command），用户 crontab 是 5 段格式；支持
//!   `@reboot` / `@daily` 等宏。run-parts 目录只列出**文件名 / 来源 / 周期 /
//!   mode / 可执行位**，不读取脚本内容。**不读** `/etc/cron.allow|deny`、
//!   `/etc/environment`、`/etc/default/*`、at 队列或 anacron spool。
//!
//! 文件安全：固定根、文件名白名单 `[A-Za-z0-9._-]{1,64}`；Unix 上以
//! `O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` 打开，`fstat` 必须是普通文件；
//! 每个文件最多读取 256 KiB、每行最多 4 KiB，超限截断 / 跳过并计数。
//! 缺失 / 无权限 / 非普通文件逐文件降级为 note，不让整页失败。
//!
//! 命令脱敏**先于截断**：键名包含 `pass` / `pwd` / `secret` / `token` /
//! `cred` / `key` / `auth` 的值、`--password` / `-p` 后的值、`-p<value>` /
//! `-p=<value>`、URL userinfo（`scheme://user:pass@host`）替换为 `<redacted>`，
//! 然后截断到 400 字符。**原始命令不进日志、不进响应。** 环境变量行只计数，
//! 不返回变量名或值。残余：`Authorization: Bearer …`、`-u user:pass` 等凭据
//! 不在规则内；引号多词值只覆盖首词；`-p` 可能误伤端口参数，`PWD=` 也会被
//! 脱敏（安全侧优先）。
//!
//! 只有 GET：未登录 401、写方法 405、编造的 `/api/timers/...` 写路径 404。
//! cron 文件快照在 `spawn_blocking` 里执行；其它读取错误是 502 泛化文案，
//! 原始错误只进面板日志。前端页面测试的 mock 只断言方法与路径。

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use zaobot_tools::CmdSpec;

use crate::auth::AuthUser;
use crate::state::AppState;

/// systemctl 固定 argv（不含程序名）。**不经过 shell。**
const TIMERS_ARGV: [&str; 6] = [
    "list-timers",
    "--all",
    "--no-pager",
    "--plain",
    "--no-legend",
    // systemd 219 / 249 / 257 差异：有时间戳实现会输出 `@<epoch>`；不支持该
    // 选项或忽略它的版本仍输出日期 + 时间 + 时区。解析两种形态都支持。
    "--timestamp=unix",
];
/// 只读列 timer 的超时；短组 30 秒上限内。
const TIMERS_TIMEOUT: Duration = Duration::from_secs(8);
/// timer 行数上限。正常机器远小于此；超过时停止解析并计数。
const MAX_TIMER_ROWS: usize = 2000;
/// cron 单文件读取上限。
const MAX_CRON_FILE_BYTES: usize = 256 * 1024;
/// cron 单行上限。超长行跳过并计数。
const MAX_CRON_LINE_BYTES: usize = 4096;
/// cron 条目总数上限。超过时停止并标记 truncated。
const MAX_CRON_ENTRIES: usize = 5000;
/// 命令展示上限（按字符，不是字节）。
const MAX_COMMAND_CHARS: usize = 400;
/// 脱敏占位符。
const REDACTED: &str = "<redacted>";

const TIMERS_UNAVAILABLE_NOTE: &str =
    "无法读取 systemd timers（systemctl 不可用，非 systemd 主机或受限容器）；未伪造定时器列表";
const TIMERS_EMPTY_NOTE: &str = "systemctl 没有列出任何 timer";
const CRON_UNAVAILABLE_NOTE: &str =
    "没有可读的 cron 来源（固定路径都不存在或不可读）；未伪造 cron 条目";
const RUN_PARTS_NOTE: &str = "run-parts 目录只列出脚本名称 / 周期 / 权限，不读取脚本内容";

/// 定时任务接口专用错误。形状与 `ApiError` 一致（`{error, hint?}`）。
#[derive(Debug)]
pub struct TimersError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl TimersError {
    fn upstream_failure() -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: "读取定时任务失败".into(),
            hint: Some("详情已记入面板日志".into()),
        }
    }
}

impl IntoResponse for TimersError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

type TimersResult<T> = std::result::Result<T, TimersError>;

/// 一个只读块的结果：`(行数组或 null, note, skipped, truncated)`。
type SnapshotBlock = (Option<Vec<Value>>, Option<String>, usize, usize);

/// 固定只读路径。生产始终是这组路径；测试通过临时目录注入。
#[derive(Debug, Clone)]
struct CronPaths {
    crontab: PathBuf,
    cron_d: PathBuf,
    user_roots: Vec<PathBuf>,
    run_parts: Vec<(&'static str, PathBuf)>,
}

impl CronPaths {
    fn system() -> Self {
        Self {
            crontab: PathBuf::from("/etc/crontab"),
            cron_d: PathBuf::from("/etc/cron.d"),
            user_roots: vec![
                PathBuf::from("/var/spool/cron/crontabs"),
                PathBuf::from("/var/spool/cron"),
            ],
            run_parts: vec![
                ("hourly", PathBuf::from("/etc/cron.hourly")),
                ("daily", PathBuf::from("/etc/cron.daily")),
                ("weekly", PathBuf::from("/etc/cron.weekly")),
                ("monthly", PathBuf::from("/etc/cron.monthly")),
            ],
        }
    }
}

/// 文件缺失 / 不是普通文件 / 无权限 / 叶子是符号链接：都按「这项读不到」
/// 处理（200 + note）；其它 IO 错误才是 502。
fn is_unavailable(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        if code == libc::ELOOP
            || code == libc::ENOTDIR
            || code == libc::EACCES
            || code == libc::ENOENT
        {
            return true;
        }
    }
    false
}

fn push_note(notes: &mut Vec<String>, note: impl Into<String>) {
    let note = note.into();
    if !note.is_empty() {
        notes.push(note);
    }
}

fn join_notes(notes: Vec<String>) -> Option<String> {
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("；"))
    }
}

// ---------- 命令脱敏 ----------

/// 键名是否敏感。需求是「包含」匹配（大小写不敏感）；`pass` 同时覆盖
/// `password` / `passwd`。
fn key_is_sensitive(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["pass", "pwd", "secret", "token", "cred", "key", "auth"]
        .iter()
        .any(|needle| key.contains(needle))
}

/// 只替换 URL 的 userinfo（`scheme://user:pass@host` → `scheme://<redacted>@host`）。
/// 没有 `://` 或 `@` 的 token 原样返回；无 userinfo 的普通 URL 不动。
fn redact_url_userinfo(token: &str) -> String {
    let Some(scheme_end) = token.find("://") else {
        return token.to_string();
    };
    let rest_start = scheme_end + 3;
    let rest = &token[rest_start..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else {
        return token.to_string();
    };
    format!(
        "{}://{}@{}",
        &token[..scheme_end],
        REDACTED,
        &rest[at + 1..]
    )
}

/// 对一个命令 token 做键值脱敏：`KEY=value` / `--flag=value` 中敏感键的值
/// 替换为 `<redacted>`。
fn redact_token_value(token: &str) -> String {
    let Some((key, _value)) = token.split_once('=') else {
        return token.to_string();
    };
    let bare_key = key.trim_start_matches('-');
    if key_is_sensitive(bare_key) {
        format!("{key}={REDACTED}")
    } else {
        token.to_string()
    }
}

/// 附在短选项上的口令：`-p<value>` / `-p=<value>` → `-p<redacted>` /
/// `-p=<redacted>`。只认小写 `-p`，`-P` 不是密码选项。独立 `-p` 返回
/// None，由调用方脱敏下一个 token。
fn redact_attached_short_password(token: &str) -> Option<String> {
    let rest = token.strip_prefix("-p")?;
    if rest.is_empty() || rest.starts_with('-') {
        return None;
    }
    if rest.starts_with('=') {
        return Some(format!("-p={REDACTED}"));
    }
    Some(format!("-p{REDACTED}"))
}

/// 完整命令脱敏。先处理 URL userinfo、键值与 `-p<value>`，再处理「独立
/// `-p` / `--password` 等敏感 flag + 下一个 token」；**脱敏完成后**才截断到
/// 400 字符（[`redact_and_trim_command`]）。
///
/// 残余：`Authorization: Bearer …` 头、`-u user:pass` 等凭据不在词表内；
/// 引号包裹的多词值只覆盖首词；`-p` 也可能误伤 `docker -p 80:80` /
/// `ssh -p 22` 一类端口参数（安全侧优先）。
fn redact_command(raw: &str) -> String {
    let raw_tokens: Vec<String> = raw
        .split_whitespace()
        .map(|token| redact_token_value(&redact_url_userinfo(token)))
        .collect();

    let mut tokens: Vec<String> = Vec::with_capacity(raw_tokens.len());
    let mut index = 0usize;
    while index < raw_tokens.len() {
        let token = &raw_tokens[index];
        if let Some(redacted) = redact_attached_short_password(token) {
            tokens.push(redacted);
            index += 1;
            continue;
        }
        tokens.push(token.clone());
        let standalone_short_password = token == "-p";
        let sensitive_long_flag = token.starts_with("--")
            && !token.contains('=')
            && key_is_sensitive(token.trim_start_matches('-'));
        if (standalone_short_password || sensitive_long_flag) && index + 1 < raw_tokens.len() {
            tokens.push(REDACTED.to_string());
            index += 2;
            continue;
        }
        index += 1;
    }

    tokens.join(" ")
}

/// 按字符截断，避免切坏 UTF-8；超过上限时以 `…` 结尾，总长不超过 `max`。
fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 先脱敏、再截断。顺序不能反过来：否则 `--password <长串>` 的后半段会
/// 在脱敏前被截掉，值以片段形式留在响应里。
fn redact_and_trim_command(raw: &str) -> String {
    truncate_chars(&redact_command(raw), MAX_COMMAND_CHARS)
}

// ---------- systemd timers ----------

fn valid_unit_token(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 256
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | ':' | '-'))
}

fn is_na(token: &str) -> bool {
    token.eq_ignore_ascii_case("n/a")
}

fn is_weekday(token: &str) -> bool {
    matches!(token, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun")
}

fn is_iso_date(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit())
}

fn is_iso_time(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() == 8
        && bytes[2] == b':'
        && bytes[5] == b':'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 2 | 5) || byte.is_ascii_digit())
}

fn is_epoch(token: &str) -> bool {
    let digits = token.strip_prefix('@').unwrap_or("");
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

/// 时长 token 以数字开头（`17min`、`1`、`2h`）；时区 token（`CST`、`UTC`、
/// `+08`）不是。
fn looks_like_duration(token: &str) -> bool {
    token.chars().next().is_some_and(|c| c.is_ascii_digit())
}

/// 日期列长度：`Weekday YYYY-MM-DD HH:MM:SS`（3 个 token），后面若还有时区
/// （`CST` / `UTC` / `+08`）则 4 个。epoch 形态（`@1700000000`）是 1 个。
fn date_span_len(tokens: &[&str], index: usize) -> Option<usize> {
    if index + 2 >= tokens.len()
        || !is_weekday(tokens[index])
        || !is_iso_date(tokens[index + 1])
        || !is_iso_time(tokens[index + 2])
    {
        return None;
    }
    let with_timezone = tokens.get(index + 3).is_some_and(|token| {
        !looks_like_duration(token)
            && !is_na(token)
            && *token != "-"
            && !token.eq_ignore_ascii_case("ago")
    });
    Some(if with_timezone { 4 } else { 3 })
}

/// NEXT：`n/a`、`@epoch` 或日期列（3 / 4 个 token）。
fn take_date_field(tokens: &[&str], index: &mut usize) -> Option<String> {
    let token = *tokens.get(*index)?;
    if is_na(token) {
        *index += 1;
        return Some("n/a".into());
    }
    if is_epoch(token) {
        *index += 1;
        return Some(token.to_string());
    }
    let len = date_span_len(tokens, *index)?;
    let value = tokens[*index..*index + len].join(" ");
    *index += len;
    Some(value)
}

/// 找到 LAST 列的起点与长度。LEFT 是纯时长（`17min` / `1 day 20h`），不含
/// 日期形态；epoch 形态则以 `@` 开头，均可确定定位。
fn find_last_start(tokens: &[&str], from: usize) -> Option<(usize, usize)> {
    let mut index = from;
    while index < tokens.len() {
        if is_epoch(tokens[index]) {
            return Some((index, 1));
        }
        if let Some(len) = date_span_len(tokens, index) {
            return Some((index, len));
        }
        index += 1;
    }
    None
}

/// 解析一行 `systemctl list-timers` 输出。最后两列固定是 unit / activates；
/// 前四列是 NEXT / LEFT / LAST / PASSED。真实 systemd 257 的 LEFT 只有
/// `17min`、`1 day 20h` 这类时长（**没有** `left` 字面量），PASSED 可能是
/// `12min ago`、`1 day 1h ago` 或 `-`，NEXT / LAST 可能是 `n/a`。
fn parse_timer_line(line: &str) -> Option<Value> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }
    if tokens[0].eq_ignore_ascii_case("next") {
        // `--no-legend` 不应输出表头；容忍旧版本 / 测试夹具里出现一次。
        return None;
    }
    let activates = tokens[tokens.len() - 1];
    let unit = tokens[tokens.len() - 2];
    if !valid_unit_token(unit)
        || !unit.ends_with(".timer")
        || !(valid_unit_token(activates) || is_na(activates))
    {
        return None;
    }
    let middle = &tokens[..tokens.len() - 2];
    let mut index = 0usize;
    let next = take_date_field(middle, &mut index)?;

    let (left, last, passed) = if let Some((start, len)) = find_last_start(middle, index) {
        let left = middle[index..start].join(" ");
        if left.is_empty() {
            return None;
        }
        let last = middle[start..start + len].join(" ");
        let passed = middle[start + len..].join(" ");
        if passed.is_empty() {
            return None;
        }
        (left, last, passed)
    } else {
        // LAST 是 `n/a`。LEFT 可能是时长，也可能是 `n/a`；后者后面还必须
        // 再有一个 `n/a` 作为 LAST，剩余 token 才是 PASSED。
        let mut cursor = index;
        let left = if middle.get(cursor).is_some_and(|token| is_na(token)) {
            cursor += 1;
            "n/a".to_string()
        } else {
            let relative = middle[cursor..].iter().position(|token| is_na(token))?;
            let na_index = cursor + relative;
            let left = middle[cursor..na_index].join(" ");
            cursor = na_index;
            if left.is_empty() {
                return None;
            }
            left
        };
        if !middle.get(cursor).is_some_and(|token| is_na(token)) {
            return None;
        }
        cursor += 1;
        let passed = middle[cursor..].join(" ");
        if passed.is_empty() {
            return None;
        }
        (left, "n/a".to_string(), passed)
    };

    Some(json!({
        "source": "systemd",
        "unit": unit,
        "activates": activates,
        "next": next,
        "last": last,
        "left": left,
        "passed": passed,
    }))
}

struct TimerScan {
    rows: Vec<Value>,
    skipped: usize,
    truncated: bool,
}

fn parse_timers_output(text: &str) -> TimerScan {
    let mut scan = TimerScan {
        rows: Vec::new(),
        skipped: 0,
        truncated: false,
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if scan.rows.len() >= MAX_TIMER_ROWS {
            scan.truncated = true;
            break;
        }
        match parse_timer_line(line) {
            Some(row) => scan.rows.push(row),
            None => {
                // 表头不算坏行；其它无法解析的行计数。
                if !line
                    .split_whitespace()
                    .next()
                    .is_some_and(|first| first.eq_ignore_ascii_case("next"))
                {
                    scan.skipped += 1;
                }
            }
        }
    }
    scan
}

/// 调用固定 argv 的 `systemctl list-timers`。执行失败 / 非 systemd 是
/// 200 + note，不是 500；原始 stderr 不进响应。
async fn scan_timers(state: &AppState) -> SnapshotBlock {
    let spec = CmdSpec::new("systemctl")
        .args(TIMERS_ARGV)
        // 只影响 systemd 的输出语言（left / ago 等），不改 argv，不经过 shell。
        .env("LC_ALL", "C")
        .timeout(TIMERS_TIMEOUT);
    let output = match state.runner.exec(spec).await {
        Ok(output) => output,
        Err(err) => {
            tracing::warn!(error = %err, "systemctl list-timers 不可用");
            return (None, Some(TIMERS_UNAVAILABLE_NOTE.to_string()), 0, 0);
        }
    };
    if !output.success() {
        tracing::warn!(code = output.code, "systemctl list-timers 退出码非 0");
        return (
            None,
            Some(format!(
                "systemctl list-timers 执行失败（退出码 {}）；可能不是 systemd 主机或权限不足",
                output.code
            )),
            0,
            0,
        );
    }

    let scan = parse_timers_output(&output.stdout);
    let note = if scan.rows.is_empty() && !scan.truncated {
        Some(TIMERS_EMPTY_NOTE.to_string())
    } else {
        None
    };
    let truncated = usize::from(scan.truncated);
    (Some(scan.rows), note, scan.skipped, truncated)
}

// ---------- cron ----------

/// 文件名白名单：`[A-Za-z0-9._-]{1,64}`，拒绝 `.` / `..`。
fn valid_cron_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    name.len() <= 64
        && (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// cron 环境赋值行（`NAME=value` / `NAME = value`）。只计数，不返回值。
fn is_env_assignment(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(eq) = trimmed.find('=') else {
        return false;
    };
    let name = trimmed[..eq].trim();
    valid_env_name(name)
}

fn valid_cron_field(field: &str) -> bool {
    !field.is_empty()
        && field
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '*' | '/' | ',' | '-'))
}

const CRON_MACROS: [&str; 8] = [
    "@reboot",
    "@yearly",
    "@annually",
    "@monthly",
    "@weekly",
    "@daily",
    "@midnight",
    "@hourly",
];

fn valid_cron_macro(token: &str) -> bool {
    CRON_MACROS
        .iter()
        .any(|candidate| token.eq_ignore_ascii_case(candidate))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CronKind {
    System,
    CronD,
    User,
}

impl CronKind {
    fn source(self) -> &'static str {
        match self {
            CronKind::System => "system",
            CronKind::CronD => "cron.d",
            CronKind::User => "user",
        }
    }

    /// 系统文件（`/etc/crontab`、`/etc/cron.d/*`）在 schedule 后多一个 user 字段。
    fn has_user_field(self) -> bool {
        matches!(self, CronKind::System | CronKind::CronD)
    }
}

#[derive(Debug, Default)]
struct CronStats {
    rows: Vec<Value>,
    skipped: usize,
    truncated: usize,
    env_lines: usize,
    comments: usize,
    blanks: usize,
    unreadable_files: usize,
    symlinks_skipped: usize,
    sources_read: usize,
    limit_hit: bool,
    run_parts_listed: usize,
}

/// 解析一条 cron 记录；返回 None 表示非法行（调用方计数）。
fn parse_cron_record(line: &str, kind: CronKind, path: &str) -> Option<Value> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.is_empty() {
        return None;
    }

    let (schedule, user, command_start) = if fields[0].starts_with('@') {
        if !valid_cron_macro(fields[0]) {
            return None;
        }
        if kind.has_user_field() {
            if fields.len() < 3 {
                return None;
            }
            if !valid_unit_token(fields[1]) {
                return None;
            }
            (fields[0].to_string(), Some(fields[1].to_string()), 2)
        } else {
            if fields.len() < 2 {
                return None;
            }
            (fields[0].to_string(), None, 1)
        }
    } else {
        if fields.len() < 5 || !fields[..5].iter().all(|field| valid_cron_field(field)) {
            return None;
        }
        let schedule = fields[..5].join(" ");
        if kind.has_user_field() {
            if fields.len() < 7 || !valid_unit_token(fields[5]) {
                return None;
            }
            (schedule, Some(fields[5].to_string()), 6)
        } else {
            if fields.len() < 6 {
                return None;
            }
            (schedule, None, 5)
        }
    };

    if command_start >= fields.len() {
        return None;
    }
    let command = fields[command_start..].join(" ");
    let command = redact_and_trim_command(&command);
    if command.is_empty() {
        return None;
    }

    Some(json!({
        "source": kind.source(),
        "kind": "crontab",
        "path": path,
        "schedule": schedule,
        "user": user,
        "command": command,
        "period": Value::Null,
        "name": Value::Null,
        "mode": Value::Null,
        "executable": Value::Null,
        // cron 文件没有启用位；不伪造 true / false。
        "enabled": Value::Null,
    }))
}

fn parse_cron_bytes(bytes: &[u8], kind: CronKind, path: &str, stats: &mut CronStats) -> bool {
    for raw in bytes.split(|byte| *byte == b'\n') {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.len() > MAX_CRON_LINE_BYTES {
            stats.skipped += 1;
            stats.truncated += 1;
            continue;
        }
        let trimmed = raw
            .iter()
            .copied()
            .skip_while(u8::is_ascii_whitespace)
            .collect::<Vec<u8>>();
        if trimmed.is_empty() {
            stats.blanks += 1;
            continue;
        }
        if trimmed.first() == Some(&b'#') {
            stats.comments += 1;
            continue;
        }
        let Ok(line) = std::str::from_utf8(raw) else {
            stats.skipped += 1;
            continue;
        };
        if is_env_assignment(line) {
            // 环境变量的名称和值都不返回；只计数。
            stats.env_lines += 1;
            continue;
        }
        if stats.rows.len() >= MAX_CRON_ENTRIES {
            stats.limit_hit = true;
            return false;
        }
        match parse_cron_record(line, kind, path) {
            Some(row) => stats.rows.push(row),
            None => stats.skipped += 1,
        }
    }
    true
}

/// 以只读、不跟随叶子软链的方式打开，并 `fstat` 确认是普通文件。
fn open_regular_file(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path)?;

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cron 文件不是普通文件",
        ));
    }
    Ok(file)
}

/// 读取一个 cron 文件；返回 `(bytes, truncated)`。
fn read_cron_file(path: &Path) -> io::Result<(Vec<u8>, bool)> {
    let mut file = open_regular_file(path)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_CRON_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    let truncated = bytes.len() > MAX_CRON_FILE_BYTES;
    if truncated {
        bytes.truncate(MAX_CRON_FILE_BYTES);
    }
    Ok((bytes, truncated))
}

fn scan_cron_file(path: &Path, kind: CronKind, stats: &mut CronStats) -> TimersResult<()> {
    match read_cron_file(path) {
        Ok((bytes, truncated)) => {
            stats.sources_read += 1;
            if truncated {
                stats.truncated += 1;
            }
            let display = path.to_string_lossy();
            parse_cron_bytes(&bytes, kind, &display, stats);
            Ok(())
        }
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, path = %path.display(), "cron 文件不可读");
            stats.unreadable_files += 1;
            Ok(())
        }
        Err(err) => {
            tracing::error!(error = %err, path = %path.display(), "读取 cron 文件失败");
            Err(TimersError::upstream_failure())
        }
    }
}

/// 目录根必须是真实目录（`symlink_metadata`，不跟随根软链）。
fn directory_state(root: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(root)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cron 根不是目录或本身是符号链接",
        ));
    }
    Ok(())
}

fn scan_crontab_directory(
    root: &Path,
    kind: CronKind,
    stats: &mut CronStats,
) -> TimersResult<bool> {
    match directory_state(root) {
        Ok(()) => {}
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, path = %root.display(), "cron 目录不可读");
            return Ok(false);
        }
        Err(err) => {
            tracing::error!(error = %err, path = %root.display(), "检查 cron 目录失败");
            return Err(TimersError::upstream_failure());
        }
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, path = %root.display(), "cron 目录不可读");
            return Ok(false);
        }
        Err(err) => {
            tracing::error!(error = %err, path = %root.display(), "读取 cron 目录失败");
            return Err(TimersError::upstream_failure());
        }
    };
    stats.sources_read += 1;

    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if is_unavailable(&err) => {
                stats.unreadable_files += 1;
                continue;
            }
            Err(err) => {
                tracing::error!(error = %err, path = %root.display(), "遍历 cron 目录失败");
                return Err(TimersError::upstream_failure());
            }
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if is_unavailable(&err) => {
                stats.unreadable_files += 1;
                continue;
            }
            Err(err) => {
                tracing::error!(error = %err, "读取 cron 目录项类型失败");
                return Err(TimersError::upstream_failure());
            }
        };
        if !file_type.is_file() {
            // 符号链接 / 子目录 / FIFO / 设备一律不进入读取队列。
            if file_type.is_symlink() {
                stats.symlinks_skipped += 1;
            }
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            stats.skipped += 1;
            continue;
        };
        if !valid_cron_file_name(&name) {
            stats.skipped += 1;
            continue;
        }
        names.push(name);
    }
    names.sort();

    for name in names {
        if stats.limit_hit {
            break;
        }
        scan_cron_file(&root.join(name), kind, stats)?;
    }
    Ok(true)
}

/// run-parts 目录只列文件名 / 周期 / mode / 可执行位，不读脚本内容。
fn scan_run_parts_directory(
    root: &Path,
    period: &'static str,
    stats: &mut CronStats,
) -> TimersResult<bool> {
    match directory_state(root) {
        Ok(()) => {}
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, path = %root.display(), "run-parts 目录不可读");
            return Ok(false);
        }
        Err(err) => {
            tracing::error!(error = %err, path = %root.display(), "检查 run-parts 目录失败");
            return Err(TimersError::upstream_failure());
        }
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, path = %root.display(), "run-parts 目录不可读");
            return Ok(false);
        }
        Err(err) => {
            tracing::error!(error = %err, path = %root.display(), "读取 run-parts 目录失败");
            return Err(TimersError::upstream_failure());
        }
    };
    stats.sources_read += 1;

    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if is_unavailable(&err) => {
                stats.unreadable_files += 1;
                continue;
            }
            Err(err) => {
                tracing::error!(error = %err, path = %root.display(), "遍历 run-parts 目录失败");
                return Err(TimersError::upstream_failure());
            }
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if is_unavailable(&err) => {
                stats.unreadable_files += 1;
                continue;
            }
            Err(err) => {
                tracing::error!(error = %err, "读取 run-parts 目录项类型失败");
                return Err(TimersError::upstream_failure());
            }
        };
        if !file_type.is_file() {
            if file_type.is_symlink() {
                stats.symlinks_skipped += 1;
            }
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            stats.skipped += 1;
            continue;
        };
        if !valid_cron_file_name(&name) {
            stats.skipped += 1;
            continue;
        }
        names.push(name);
    }
    names.sort();

    for name in names {
        if stats.rows.len() >= MAX_CRON_ENTRIES {
            stats.limit_hit = true;
            break;
        }
        let path = root.join(&name);
        // 只打开 + fstat 确认普通文件，不读取内容；O_NOFOLLOW 同样拒绝叶子软链。
        let meta = match open_regular_file(&path).and_then(|file| file.metadata()) {
            Ok(meta) => meta,
            Err(err) if is_unavailable(&err) => {
                stats.unreadable_files += 1;
                continue;
            }
            Err(err) => {
                tracing::error!(error = %err, "读取 run-parts 文件属性失败");
                return Err(TimersError::upstream_failure());
            }
        };
        #[cfg(unix)]
        let (mode, executable) = {
            use std::os::unix::fs::PermissionsExt;
            let mode = meta.permissions().mode() & 0o7777;
            (Some(format!("{mode:04o}")), Some(mode & 0o111 != 0))
        };
        #[cfg(not(unix))]
        let (mode, executable) = (None, None);
        stats.rows.push(json!({
            "source": "run-parts",
            "kind": "script",
            "path": path.to_string_lossy(),
            "schedule": Value::Null,
            "user": Value::Null,
            "command": Value::Null,
            "period": period,
            "name": name,
            "mode": mode,
            "executable": executable,
            "enabled": Value::Null,
        }));
        stats.run_parts_listed += 1;
    }
    Ok(true)
}

/// 读取全部 cron 来源。缺失 / 无权限逐项 note；其它 IO 错误 502。
fn scan_cron(paths: &CronPaths) -> TimersResult<SnapshotBlock> {
    let mut stats = CronStats::default();
    let mut notes = Vec::new();
    let mut missing_roots: Vec<String> = Vec::new();
    let mut unreadable_roots: Vec<String> = Vec::new();

    match read_cron_file(&paths.crontab) {
        Ok((bytes, truncated)) => {
            stats.sources_read += 1;
            if truncated {
                stats.truncated += 1;
            }
            let display = paths.crontab.to_string_lossy();
            parse_cron_bytes(&bytes, CronKind::System, &display, &mut stats);
        }
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, path = %paths.crontab.display(), "/etc/crontab 不可读");
            missing_roots.push(paths.crontab.display().to_string());
        }
        Err(err) => {
            tracing::error!(error = %err, path = %paths.crontab.display(), "读取 /etc/crontab 失败");
            return Err(TimersError::upstream_failure());
        }
    }

    if scan_crontab_directory(&paths.cron_d, CronKind::CronD, &mut stats)? {
        // 可读目录；空目录是真实结果。
    } else {
        unreadable_roots.push(paths.cron_d.display().to_string());
    }

    // 用户 crontab：读取存在的每个根，避免 Debian / RHEL 两种布局互相遮挡。
    let mut user_root_readable = false;
    for root in &paths.user_roots {
        match directory_state(root) {
            Ok(()) => {
                if scan_crontab_directory(root, CronKind::User, &mut stats)? {
                    user_root_readable = true;
                } else {
                    unreadable_roots.push(root.display().to_string());
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) if is_unavailable(&err) => {
                tracing::warn!(error = %err, path = %root.display(), "用户 crontab 根不可用");
                unreadable_roots.push(root.display().to_string());
            }
            Err(err) => {
                tracing::error!(error = %err, path = %root.display(), "检查用户 crontab 根失败");
                return Err(TimersError::upstream_failure());
            }
        }
    }
    if !user_root_readable && !paths.user_roots.iter().any(|root| root.is_dir()) {
        notes.push(
            "没有可读的用户 crontab 目录（/var/spool/cron/crontabs 或 /var/spool/cron）"
                .to_string(),
        );
    }

    // run-parts：只列脚本元数据。目录缺失是常见情况，只有全部缺失时提示一次。
    let mut run_parts_readable = false;
    for (period, root) in &paths.run_parts {
        match directory_state(root) {
            Ok(()) => {
                if scan_run_parts_directory(root, period, &mut stats)? {
                    run_parts_readable = true;
                } else {
                    unreadable_roots.push(root.display().to_string());
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) if is_unavailable(&err) => {
                tracing::warn!(error = %err, path = %root.display(), "run-parts 目录不可用");
                unreadable_roots.push(root.display().to_string());
            }
            Err(err) => {
                tracing::error!(error = %err, path = %root.display(), "检查 run-parts 目录失败");
                return Err(TimersError::upstream_failure());
            }
        }
    }
    if !run_parts_readable {
        notes.push("没有可读的 /etc/cron.{hourly,daily,weekly,monthly} 目录".to_string());
    } else if stats.run_parts_listed > 0 {
        notes.push(RUN_PARTS_NOTE.to_string());
    }

    if !missing_roots.is_empty() {
        push_note(
            &mut notes,
            format!("未找到固定路径：{}", missing_roots.join("、")),
        );
    }
    if !unreadable_roots.is_empty() {
        push_note(
            &mut notes,
            format!("固定路径不可读或不是目录：{}", unreadable_roots.join("、")),
        );
    }
    if stats.unreadable_files > 0 {
        push_note(
            &mut notes,
            format!(
                "{} 个 cron / run-parts 文件无法读取（权限不足或不是普通文件）",
                stats.unreadable_files
            ),
        );
    }
    if stats.symlinks_skipped > 0 {
        push_note(
            &mut notes,
            format!(
                "{} 个 cron / run-parts 条目是符号链接，未跟随",
                stats.symlinks_skipped
            ),
        );
    }
    if stats.env_lines > 0 {
        push_note(
            &mut notes,
            format!(
                "已忽略 {} 行 cron 环境变量设置（不返回变量名或值）",
                stats.env_lines
            ),
        );
    }
    if stats.skipped > 0 {
        push_note(
            &mut notes,
            format!("已跳过 {} 行无法解析或超长的 cron 记录", stats.skipped),
        );
    }
    if stats.truncated > 0 {
        push_note(
            &mut notes,
            format!(
                "{} 个 cron 文件或超长行因 256 KiB / 4 KiB 上限被截断或跳过",
                stats.truncated
            ),
        );
    }
    if stats.limit_hit {
        push_note(
            &mut notes,
            format!("cron 条目超过 {MAX_CRON_ENTRIES} 条，其余未显示"),
        );
    }

    if stats.sources_read == 0 {
        let mut all = vec![CRON_UNAVAILABLE_NOTE.to_string()];
        all.extend(notes);
        return Ok((None, join_notes(all), stats.skipped, stats.truncated));
    }

    // 注释与空行只用于解析，不进入响应。
    let _ = (stats.comments, stats.blanks);
    Ok((
        Some(stats.rows),
        join_notes(notes),
        stats.skipped,
        stats.truncated,
    ))
}

// ---------- 快照与路由 ----------

/// `GET /api/timers`。固定无参数；搜索 / 过滤 / 排序在前端。
/// cron 文件扫描放进 `spawn_blocking`；systemctl 通过既有的无 shell runner。
pub async fn show(
    AuthUser(_): AuthUser,
    State(state): State<AppState>,
) -> TimersResult<Json<Value>> {
    let paths = CronPaths::system();
    let cron_task = tokio::task::spawn_blocking(move || scan_cron(&paths));

    let (timers, timers_note, timers_skipped, timers_truncated) = scan_timers(&state).await;

    let (cron, cron_note, cron_skipped, cron_truncated) = match cron_task.await {
        Ok(result) => result?,
        Err(err) => {
            tracing::error!(error = %err, "定时任务只读快照任务失败");
            return Err(TimersError::upstream_failure());
        }
    };

    let mut notes: Map<String, Value> = Map::new();
    if let Some(note) = timers_note {
        notes.insert("timers".into(), json!(note));
    }
    if let Some(note) = cron_note {
        notes.insert("cron".into(), json!(note));
    }

    Ok(Json(json!({
        "timers": timers,
        "cron": cron,
        "notes": Value::Object(notes),
        "skipped": timers_skipped + cron_skipped,
        "truncated": timers_truncated + cron_truncated,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner, SystemRunner};

    fn state(name: &str, runner: Arc<dyn CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-timers-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        dir: PathBuf,
        paths: CronPaths,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let dir = unique_dir(tag);
            let etc = dir.join("etc");
            let spool = dir.join("var/spool/cron");
            let cron_d = etc.join("cron.d");
            let user_crontabs = spool.join("crontabs");
            std::fs::create_dir_all(&cron_d).unwrap();
            std::fs::create_dir_all(&user_crontabs).unwrap();
            let run_parts = ["hourly", "daily", "weekly", "monthly"]
                .iter()
                .map(|period| {
                    let path = etc.join(format!("cron.{period}"));
                    std::fs::create_dir_all(&path).unwrap();
                    (*period, path)
                })
                .collect();
            let paths = CronPaths {
                crontab: etc.join("crontab"),
                cron_d,
                user_roots: vec![user_crontabs, spool],
                run_parts,
            };
            Self { dir, paths }
        }

        fn write(&self, path: &Path, text: &str) {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(path, text).unwrap();
        }

        #[cfg(unix)]
        fn write_mode(&self, path: &Path, text: &str, mode: u32) {
            use std::os::unix::fs::PermissionsExt;
            self.write(path, text);
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    fn rows_text(rows: &[Value]) -> String {
        serde_json::to_string(rows).unwrap()
    }

    // ---------- 命令脱敏 ----------

    #[test]
    fn redaction_handles_keys_flags_and_url_userinfo() {
        let out = redact_command(
            "run --password hunter2 --token=abc DB_PASSWORD=secret --api-key XYZ \
             https://user:pw@example.com/x https://plain.example/y",
        );
        for secret in ["hunter2", "abc", "secret", "XYZ", "user:pw"] {
            assert!(!out.contains(secret), "{secret} 必须被脱敏：{out}");
        }
        assert!(out.contains("--password <redacted>"), "{out}");
        assert!(out.contains("--token=<redacted>"), "{out}");
        assert!(out.contains("DB_PASSWORD=<redacted>"), "{out}");
        assert!(out.contains("https://<redacted>@example.com/x"), "{out}");
        assert!(
            out.contains("https://plain.example/y"),
            "普通 URL 不变：{out}"
        );
    }

    #[test]
    fn redaction_treats_dash_p_as_secret_flag() {
        let out = redact_command("mysql --host db -p hunter2 -u admin");
        assert_eq!(out, "mysql --host db -p <redacted> -u admin");
    }

    #[test]
    fn pwd_key_is_sensitive_including_mysql_pwd_and_lowercase() {
        assert_eq!(redact_command("MYSQL_PWD=secret"), "MYSQL_PWD=<redacted>");
        assert_eq!(redact_command("mysql_pwd=hunter2"), "mysql_pwd=<redacted>");
        // PWD=/tmp 是普通路径，但按安全侧优先也会被脱敏（文档已注明）。
        assert_eq!(redact_command("PWD=/tmp"), "PWD=<redacted>");
        assert!(!redact_command("MYSQL_PWD=secret").contains("secret"));
    }

    #[test]
    fn short_password_attached_values_are_redacted() {
        // `-p<value>` 与 `-p=<value>` 都是短口令选项；不能只脱敏下一个 token。
        assert_eq!(redact_command("-phunter2"), "-p<redacted>");
        assert_eq!(redact_command("-p=secret"), "-p=<redacted>");
        assert_eq!(
            redact_command("-phunter2 next-token"),
            "-p<redacted> next-token"
        );
        assert_eq!(
            redact_command("mysql -psecret -u admin"),
            "mysql -p<redacted> -u admin"
        );
        // 独立 -p / --password 仍按下一个 token 处理。
        assert_eq!(redact_command("-p secret"), "-p <redacted>");
        assert_eq!(redact_command("--password secret"), "--password <redacted>");
        // 只认小写 -p；-P 不是密码选项，不能被误判。
        assert_eq!(redact_command("-P 3306"), "-P 3306");
        assert_eq!(redact_command("-P3306"), "-P3306");
        assert_eq!(redact_command("ssh -p 22 host"), "ssh -p <redacted> host");
    }

    #[test]
    fn attached_short_password_redaction_precedes_truncation() {
        // 若先截断再脱敏，会留下 399 个 S；先脱敏则结果很短且无口令片段。
        let raw = format!("tool -p{}", "S".repeat(450));
        let out = redact_and_trim_command(&raw);
        assert_eq!(out, "tool -p<redacted>");
        assert!(!out.contains('S'), "{out}");
    }

    #[test]
    fn redaction_precedes_truncation() {
        // 值很长：先截断再脱敏会留下一段口令；正确顺序是先脱敏，结果很短。
        let raw = format!("tool --password {}", "S".repeat(450));
        let out = redact_and_trim_command(&raw);
        assert_eq!(out, "tool --password <redacted>");
        assert!(!out.contains('S'), "{out}");
    }

    #[test]
    fn command_is_truncated_to_400_characters_without_breaking_utf8() {
        let out = redact_and_trim_command(&"中".repeat(401));
        assert_eq!(out.chars().count(), 400);
        assert!(out.ends_with('…'), "{out}");
        assert!(!out.contains('\u{FFFD}'));
    }

    // ---------- systemd timers ----------

    /// FRF 主机 systemd 257 的**真实**输出（`--all --no-pager --plain
    /// --no-legend`，空格原样）。LEFT 只含时长（`17min`、`1 day 20h`），没有
    /// `left` 字面量；PASSED 可能是 `1 day 1h ago` 或 `-`。
    const TIMERS_OUT: &str = concat!(
        "Sat 2026-11-28 05:07:31 CST     17min Sat 2026-11-28 04:37:44 CST    12min ago fwupd-refresh.timer          fwupd-refresh.service\n",
        "Sat 2026-11-28 07:31:26 CST  2h 41min Fri 2026-11-27 23:30:03 CST 5h 20min ago anacron.timer                anacron.service\n",
        "Sat 2026-11-28 10:11:16 CST  5h 21min Fri 2026-11-27 03:02:41 CST 1 day 1h ago man-db.timer                 man-db.service\n",
        "Sat 2026-11-28 14:42:48 CST        9h Fri 2026-11-27 14:42:48 CST      14h ago systemd-tmpfiles-clean.timer systemd-tmpfiles-clean.service\n",
        "Sun 2026-11-29 00:00:00 CST       19h Sat 2026-11-28 00:00:00 CST 4h 50min ago dpkg-db-backup.timer         dpkg-db-backup.service\n",
        "Sun 2026-11-29 00:28:39 CST       19h Sat 2026-11-28 00:33:32 CST 4h 16min ago logrotate.timer              logrotate.service\n",
        "Sun 2026-11-29 03:10:40 CST       22h Sun 2026-11-22 03:11:00 CST            - e2scrub_all.timer            e2scrub_all.service\n",
        "Sun 2026-11-29 03:10:43 CST       22h Sun 2026-11-22 03:10:29 CST            - xfs_scrub_all.timer          xfs_scrub_all.service\n",
        "Mon 2026-11-30 01:04:58 CST 1 day 20h Mon 2026-11-23 00:44:07 CST            - fstrim.timer                 fstrim.service\n",
    );

    #[test]
    fn timer_parser_extracts_real_systemd_257_columns() {
        let scan = parse_timers_output(TIMERS_OUT);
        assert_eq!(scan.rows.len(), 9, "真实夹具必须解析出非空 timer 列表");
        assert_eq!(scan.skipped, 0);
        assert!(!scan.truncated);

        let first = &scan.rows[0];
        assert_eq!(first["source"], "systemd");
        assert_eq!(first["unit"], "fwupd-refresh.timer");
        assert_eq!(first["activates"], "fwupd-refresh.service");
        assert_eq!(first["next"], "Sat 2026-11-28 05:07:31 CST");
        assert_eq!(first["left"], "17min");
        assert_eq!(first["last"], "Sat 2026-11-28 04:37:44 CST");
        assert_eq!(first["passed"], "12min ago");

        // 多词时长：LEFT `5h 21min`、PASSED `1 day 1h ago`。
        let man_db = &scan.rows[2];
        assert_eq!(man_db["unit"], "man-db.timer");
        assert_eq!(man_db["left"], "5h 21min");
        assert_eq!(man_db["passed"], "1 day 1h ago");

        // 旧 LAST 的 PASSED 是 `-`；LEFT 可以有 `1 day 20h`。
        let fstrim = &scan.rows[8];
        assert_eq!(fstrim["unit"], "fstrim.timer");
        assert_eq!(fstrim["left"], "1 day 20h");
        assert_eq!(fstrim["passed"], "-");
    }

    #[test]
    fn timer_parser_accepts_na_rows() {
        let text = concat!(
            "n/a                          n/a           Sun 2026-11-22 03:11:00 CST            - inactive.timer inactive.service\n",
            "n/a                          n/a           n/a                          n/a          dead.timer     dead.service\n",
            "n/a                          1h            n/a                          1h ago       half.timer     half.service\n",
        );
        let scan = parse_timers_output(text);
        assert_eq!(scan.rows.len(), 3, "{:?}", scan.rows);

        let inactive = &scan.rows[0];
        assert_eq!(inactive["next"], "n/a");
        assert_eq!(inactive["left"], "n/a");
        assert_eq!(inactive["last"], "Sun 2026-11-22 03:11:00 CST");
        assert_eq!(inactive["passed"], "-");

        let dead = &scan.rows[1];
        assert_eq!(dead["next"], "n/a");
        assert_eq!(dead["left"], "n/a");
        assert_eq!(dead["last"], "n/a");
        assert_eq!(dead["passed"], "n/a");

        let half = &scan.rows[2];
        assert_eq!(half["next"], "n/a");
        assert_eq!(half["left"], "1h");
        assert_eq!(half["last"], "n/a");
        assert_eq!(half["passed"], "1h ago");
    }

    /// 旧版 systemd（如 219）仍可能输出 `1h 23min left` / `1h ago` 标记。
    #[test]
    fn timer_parser_keeps_old_left_ago_marker_format_working() {
        let line = concat!(
            "Wed 2024-01-03 00:00:00 UTC  1h 23min left ",
            "Wed 2024-01-03 00:00:00 UTC  1h 23min ago fstrim.timer fstrim.service\n",
        );
        let scan = parse_timers_output(line);
        assert_eq!(scan.rows.len(), 1);
        assert_eq!(scan.rows[0]["left"], "1h 23min left");
        assert_eq!(scan.rows[0]["passed"], "1h 23min ago");
    }

    /// 若 `--timestamp=unix` 生效，NEXT / LAST 是 `@<epoch>` 单 token。
    #[test]
    fn timer_parser_accepts_epoch_next_and_last() {
        let text = concat!(
            "@1764306451  17min @1764304664  12min ago fwupd.timer fwupd.service\n",
            "@1764306451  1 day 1h @1764300000  1 day 1h ago man-db.timer man-db.service\n",
            "n/a          n/a     n/a          n/a          dead.timer  dead.service\n",
        );
        let scan = parse_timers_output(text);
        assert_eq!(scan.rows.len(), 3);
        assert_eq!(scan.rows[0]["next"], "@1764306451");
        assert_eq!(scan.rows[0]["left"], "17min");
        assert_eq!(scan.rows[0]["last"], "@1764304664");
        assert_eq!(scan.rows[0]["passed"], "12min ago");
        assert_eq!(scan.rows[1]["left"], "1 day 1h");
        assert_eq!(scan.rows[1]["passed"], "1 day 1h ago");
        assert_eq!(scan.rows[2]["next"], "n/a");
    }

    /// 更老的 systemd 可能省略时区（3 个 token 的日期列）。
    #[test]
    fn timer_parser_accepts_date_columns_without_timezone() {
        let line = concat!(
            "Mon 2024-01-01 00:00:00  1h ",
            "Mon 2024-01-01 00:00:00  1h ago foo.timer foo.service\n",
        );
        let scan = parse_timers_output(line);
        assert_eq!(scan.rows.len(), 1);
        assert_eq!(scan.rows[0]["next"], "Mon 2024-01-01 00:00:00");
        assert_eq!(scan.rows[0]["left"], "1h");
        assert_eq!(scan.rows[0]["last"], "Mon 2024-01-01 00:00:00");
        assert_eq!(scan.rows[0]["passed"], "1h ago");
    }

    #[test]
    fn timer_parser_rejects_non_timer_units_and_never_reads_execstart() {
        let text = concat!(
            "Sat 2026-11-28 05:07:31 CST  17min Sat 2026-11-28 04:37:44 CST  ",
            "12min ago nginx.service nginx.service\n",
            "broken line\n",
        );
        let scan = parse_timers_output(text);
        assert!(scan.rows.is_empty());
        assert_eq!(scan.skipped, 2, "非 timer unit 与坏行都要计数");
        let serialized = rows_text(&scan.rows);
        assert!(!serialized.contains("ExecStart"));
        assert!(!serialized.contains("/usr/"));
    }

    #[tokio::test]
    async fn timer_scan_empty_output_is_a_real_empty_list_with_note() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", ""));
        let st = state("timers-empty", runner);
        let (timers, note, skipped, truncated) = scan_timers(&st).await;
        assert_eq!(timers, Some(Vec::new()), "成功但无输出是真实的 0 条");
        assert_eq!(skipped, 0);
        assert_eq!(truncated, 0);
        assert!(note.unwrap().contains("没有列出任何 timer"));
    }

    #[tokio::test]
    async fn timer_scan_uses_fixed_argv_and_degrades_to_note() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", TIMERS_OUT));
        let st = state("timers-argv", runner.clone());
        let (timers, note, skipped, truncated) = scan_timers(&st).await;
        assert_eq!(timers.unwrap().len(), 9);
        assert!(note.is_none(), "{note:?}");
        assert_eq!(skipped, 0);
        assert_eq!(truncated, 0);
        assert_eq!(
            runner.calls(),
            vec!["systemctl list-timers --all --no-pager --plain --no-legend --timestamp=unix"]
        );
        let specs = runner.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].program, "systemctl");
        assert!(
            specs[0]
                .env
                .contains(&("LC_ALL".to_string(), "C".to_string()))
        );

        // 未打桩：MockRunner 返回 Unavailable → 200 + note，不是 502。
        let st = state("timers-unavailable", Arc::new(MockRunner::new()));
        let (timers, note, _, _) = scan_timers(&st).await;
        assert!(timers.is_none());
        assert!(note.unwrap().contains("systemctl"));

        // 非 0 退出码同样降级为 note，不回显 stderr。
        let st = state(
            "timers-fail",
            Arc::new(
                MockRunner::new().stub("systemctl", CmdOutput::fail(1, "stderr with /host/path")),
            ),
        );
        let (timers, note, _, _) = scan_timers(&st).await;
        assert!(timers.is_none());
        let note = note.unwrap();
        assert!(note.contains("退出码 1"), "{note}");
        assert!(!note.contains("/host/path"), "{note}");
    }

    // ---------- cron 解析 ----------

    #[test]
    fn cron_system_file_parses_six_fields_macros_and_redacts_commands() {
        let fixture = Fixture::new("cron-system");
        fixture.write(
            &fixture.paths.crontab,
            "# comment\n\
             SHELL=/bin/sh\n\
             PATH=/usr/local/sbin:/usr/local/bin\n\
             API_TOKEN=SECRET-ENV-VALUE\n\
             \n\
             17 * * * * root cd / && run-parts --report /etc/cron.hourly\n\
             @reboot root /usr/bin/start --flag\n\
             0 3 * * * root /usr/bin/backup --password hunter2\n\
             bad line here\n",
        );

        let (rows, note, skipped, truncated) = scan_cron(&fixture.paths).unwrap();
        let rows = rows.expect("crontab 可读就应有数组");
        assert_eq!(rows.len(), 3);
        assert_eq!(skipped, 1, "只有 bad line 是坏行");
        assert_eq!(truncated, 0);

        assert_eq!(rows[0]["source"], "system");
        assert_eq!(rows[0]["kind"], "crontab");
        assert_eq!(rows[0]["schedule"], "17 * * * *");
        assert_eq!(rows[0]["user"], "root");
        assert!(
            rows[0]["command"]
                .as_str()
                .unwrap()
                .starts_with("cd / && run-parts")
        );
        assert_eq!(rows[1]["schedule"], "@reboot");
        assert_eq!(rows[2]["schedule"], "0 3 * * *");
        let serialized = rows_text(&rows);
        assert!(!serialized.contains("hunter2"));
        assert!(
            !serialized.contains("SECRET-ENV-VALUE"),
            "环境变量值不能返回"
        );
        assert!(serialized.contains("<redacted>"));
        assert!(rows.iter().all(|row| row["enabled"].is_null()));

        let note = note.unwrap();
        assert!(note.contains("环境变量"), "{note}");
        assert!(!note.contains("SHELL"), "环境变量名也不返回：{note}");
        assert!(
            !note.contains("SECRET-ENV-VALUE"),
            "环境变量值也不能进 note：{note}"
        );
    }

    #[test]
    fn cron_d_user_and_run_parts_sources_are_labelled() {
        let fixture = Fixture::new("cron-sources");
        fixture.write(
            &fixture.paths.crontab,
            "0 1 * * * root /usr/bin/system-job\n",
        );
        fixture.write(
            &fixture.paths.cron_d.join("app"),
            "*/5 * * * * www-data /usr/bin/app --token=abc\n",
        );
        fixture.write(
            &fixture.paths.user_roots[0].join("alice"),
            "@daily /home/alice/bin/job --secret xyz\n",
        );
        #[cfg(unix)]
        fixture.write_mode(
            &fixture.paths.run_parts[1].1.join("cleanup"),
            "#!/bin/sh\necho SECRET-SCRIPT-CONTENT\n",
            0o755,
        );
        #[cfg(not(unix))]
        fixture.write(
            &fixture.paths.run_parts[1].1.join("cleanup"),
            "#!/bin/sh\necho SECRET-SCRIPT-CONTENT\n",
        );

        let (rows, note, _, _) = scan_cron(&fixture.paths).unwrap();
        let rows = rows.expect("至少 crontab 可读");
        assert_eq!(rows.len(), 4, "{rows:?}");

        let system = rows.iter().find(|row| row["source"] == "system").unwrap();
        assert_eq!(system["user"], "root");
        let cron_d = rows.iter().find(|row| row["source"] == "cron.d").unwrap();
        assert_eq!(cron_d["user"], "www-data");
        assert!(cron_d["path"].as_str().unwrap().contains("/etc/cron.d/app"));
        let user = rows.iter().find(|row| row["source"] == "user").unwrap();
        assert!(user["user"].is_null(), "用户 crontab 没有 user 列");
        assert!(user["path"].as_str().unwrap().ends_with("/crontabs/alice"));
        assert_eq!(user["schedule"], "@daily");

        let script = rows
            .iter()
            .find(|row| row["source"] == "run-parts")
            .unwrap();
        assert_eq!(script["kind"], "script");
        assert_eq!(script["name"], "cleanup");
        assert_eq!(script["period"], "daily");
        assert!(script["schedule"].is_null());
        assert!(script["command"].is_null(), "不读取脚本内容");
        #[cfg(unix)]
        {
            assert_eq!(script["mode"], "0755");
            assert_eq!(script["executable"], true);
        }

        let serialized = rows_text(&rows);
        assert!(!serialized.contains("SECRET-SCRIPT-CONTENT"));
        assert!(!serialized.contains("xyz"));
        assert!(!serialized.contains("abc"));
        let note = note.unwrap();
        assert!(note.contains("run-parts"), "{note}");
        assert!(note.contains("不读取脚本内容"), "{note}");
    }

    #[test]
    fn cron_macros_are_accepted_and_unknown_macros_skipped() {
        for macro_name in CRON_MACROS {
            let line = format!("{macro_name} root /usr/bin/job");
            assert!(
                parse_cron_record(&line, CronKind::System, "/etc/crontab").is_some(),
                "{macro_name}"
            );
        }
        assert!(
            parse_cron_record(
                "@every 5m root /usr/bin/job",
                CronKind::System,
                "/etc/crontab"
            )
            .is_none()
        );
        assert!(valid_cron_macro("@daily"));
        assert!(valid_cron_macro("@DAILY"));
        assert!(!valid_cron_macro("@sometimes"));
    }

    #[test]
    fn cron_line_and_file_limits_are_counted() {
        let fixture = Fixture::new("cron-limits");
        let long_line = "x".repeat(MAX_CRON_LINE_BYTES + 1);
        fixture.write(
            &fixture.paths.crontab,
            &format!("0 0 * * * root /usr/bin/ok\n{long_line}\n"),
        );
        let (rows, note, skipped, truncated) = scan_cron(&fixture.paths).unwrap();
        let rows = rows.expect("仍需返回可解析条目");
        assert_eq!(rows.len(), 1);
        assert_eq!(skipped, 1);
        assert!(truncated >= 1);
        assert!(note.unwrap().contains("上限"));

        // 文件超过 256 KiB：只读取前 256 KiB，并计入 truncated。
        let fixture = Fixture::new("cron-file-limit");
        let mut text = String::from("0 0 * * * root /usr/bin/first\n");
        while text.len() <= MAX_CRON_FILE_BYTES + 1024 {
            text.push_str("# padding padding padding padding padding\n");
        }
        fixture.write(&fixture.paths.crontab, &text);
        let (rows, _, _, truncated) = scan_cron(&fixture.paths).unwrap();
        assert_eq!(rows.unwrap().len(), 1);
        assert!(truncated >= 1);
    }

    #[test]
    fn cron_file_name_whitelist_is_exact() {
        for ok in ["logrotate", "0anacron", "app.d", "a_b-c", &"x".repeat(64)] {
            assert!(valid_cron_file_name(ok), "{ok}");
        }
        for bad in ["", ".", "..", "a/b", "a b", "a:b", "用户", &"x".repeat(65)] {
            assert!(!valid_cron_file_name(bad), "{bad}");
        }
    }

    #[test]
    fn missing_roots_return_null_with_note_not_fake_zero() {
        let fixture = Fixture::new("cron-missing");
        std::fs::remove_dir_all(fixture.paths.cron_d.parent().unwrap()).unwrap();
        std::fs::remove_dir_all(
            fixture.paths.user_roots[0]
                .parent()
                .unwrap()
                .parent()
                .unwrap(),
        )
        .unwrap();
        for (_, root) in &fixture.paths.run_parts {
            let _ = std::fs::remove_dir_all(root);
        }

        let (rows, note, skipped, truncated) = scan_cron(&fixture.paths).unwrap();
        assert!(rows.is_none(), "没有可读来源时必须是 null：{rows:?}");
        assert_eq!(skipped, 0);
        assert_eq!(truncated, 0);
        let note = note.expect("必须给 note");
        assert!(note.contains("cron"), "{note}");
        assert!(note.contains("/etc/crontab"), "{note}");
    }

    #[test]
    fn empty_readable_directory_is_a_real_empty_list_not_null() {
        let fixture = Fixture::new("cron-empty");
        let (rows, _, _, _) = scan_cron(&fixture.paths).unwrap();
        assert_eq!(rows, Some(Vec::new()), "目录可读但为空是真实的 0 条");
    }

    #[test]
    fn upstream_failure_is_generic_and_hides_paths() {
        let err = TimersError::upstream_failure();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
        assert!(!err.message.contains("/etc/"));
        assert!(err.hint.as_deref().unwrap_or("").contains("日志"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_cron_file_is_not_followed() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new("cron-symlink");
        let outside = fixture.dir.join("outside.cron");
        fixture.write(&outside, "0 0 * * * root /usr/bin/leak --password SECRET\n");
        let link = fixture.paths.cron_d.join("link");
        symlink(&outside, &link).unwrap();

        let (rows, note, _, _) = scan_cron(&fixture.paths).unwrap();
        let rows = rows.expect("cron.d 目录本身可读");
        assert!(rows.is_empty(), "软链不能被跟随：{rows:?}");
        assert!(!rows_text(&rows).contains("SECRET"));
        assert!(!rows_text(&rows).contains("leak"));
        let note = note.unwrap();
        assert!(
            note.contains("符号链接") || note.contains("无法读取"),
            "{note}"
        );

        // 直接调用也必须被 O_NOFOLLOW 拒绝。
        let err = read_cron_file(&link).unwrap_err();
        assert!(is_unavailable(&err), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn fifo_cron_file_is_rejected_without_blocking() {
        use std::time::Duration;
        let fixture = Fixture::new("cron-fifo");
        let fifo = fixture.paths.cron_d.join("fifo");
        let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: c_path 是有效的 NUL 结尾路径；mkfifo 只创建文件节点。
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo 失败：{}", io::Error::last_os_error());

        let (tx, rx) = std::sync::mpsc::channel();
        let path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_cron_file(&path));
        });
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("FIFO 不能被阻塞打开（O_NONBLOCK 缺失？）");
        let err = result.expect_err("FIFO 不是普通文件");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");

        let (rows, _, _, _) = scan_cron(&fixture.paths).unwrap();
        assert!(rows.unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn run_parts_symlink_is_not_listed() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new("run-parts-symlink");
        let outside = fixture.dir.join("outside-script");
        fixture.write(&outside, "#!/bin/sh\necho SECRET\n");
        symlink(&outside, fixture.paths.run_parts[1].1.join("link")).unwrap();
        let (rows, _, _, _) = scan_cron(&fixture.paths).unwrap();
        let rows = rows.unwrap();
        assert!(rows.is_empty());
        assert!(!rows_text(&rows).contains("SECRET"));
    }

    // ---------- HTTP 边界 ----------

    async fn login_cookie(app: &axum::Router) -> String {
        let body = json!({ "username": "admin", "password": "Admin-12345" });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get("set-cookie")
            .and_then(|value| value.to_str().ok())
            .expect("登录响应必须带 Set-Cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn timers_route_requires_login() {
        let app = crate::build_router(state("timers-auth", Arc::new(MockRunner::new())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/timers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn timers_route_is_get_only_with_no_write_paths() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", TIMERS_OUT));
        let app = crate::build_router(state("timers-405", runner));
        let cookie = login_cookie(&app).await;

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/timers")
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} /api/timers 不该存在"
            );
        }

        for uri in [
            "/api/timers/run",
            "/api/timers/cron",
            "/api/timers/crontab",
            "/api/timers/systemctl",
            "/api/timers/t1/run",
            "/api/timers/enable",
        ] {
            for method in ["POST", "PUT", "DELETE", "PATCH"] {
                let resp = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(uri)
                            .header("cookie", &cookie)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::NOT_FOUND,
                    "{method} {uri} 不该存在"
                );
            }
        }
    }

    #[tokio::test]
    async fn timers_route_returns_shape_and_ignores_query_parameters() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", TIMERS_OUT));
        let app = crate::build_router(state("timers-shape", runner.clone()));
        let cookie = login_cookie(&app).await;

        let plain = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/timers")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(plain.status(), StatusCode::OK);
        let plain_body = axum::body::to_bytes(plain.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();

        let with_query = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/timers?filter=cron&sort=next&q=root")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(with_query.status(), StatusCode::OK);
        let query_body = axum::body::to_bytes(with_query.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(plain_body, query_body, "查询参数不能改变响应");

        let body: Value = serde_json::from_slice(&plain_body).unwrap();
        for key in ["timers", "cron", "notes", "skipped", "truncated"] {
            assert!(body.get(key).is_some(), "缺少 {key}：{body}");
        }
        assert!(body["notes"].is_object(), "{body}");
        assert!(body["skipped"].is_u64(), "{body}");
        assert!(body["truncated"].is_u64(), "{body}");
        let timers = body["timers"].as_array().expect("打桩后 timers 是数组");
        assert_eq!(timers.len(), 9);
        for item in timers {
            for key in [
                "source",
                "unit",
                "activates",
                "next",
                "last",
                "left",
                "passed",
            ] {
                assert!(item.get(key).is_some(), "缺少 {key}：{item}");
            }
            assert!(
                item.get("exec_start").is_none(),
                "不能返回 ExecStart：{item}"
            );
        }
        let serialized = serde_json::to_string(&timers).unwrap();
        assert!(!serialized.contains("ExecStart"));
        let calls = runner.calls();
        assert!(!calls.is_empty());
        assert!(
            calls.iter().all(|call| call
                == "systemctl list-timers --all --no-pager --plain --no-legend --timestamp=unix"),
            "{calls:?}"
        );
    }

    /// 真实 systemd 主机上的 API 回归（FRF）：`cargo test -p zaobot-server --lib
    /// timers_route_real_systemd -- --ignored --nocapture`。普通 CI 没有 systemd，
    /// 因此标为 ignored；不打印原始 cron 命令，只打印 API 已脱敏后的 timer 样例。
    #[tokio::test]
    #[ignore = "需要真实 systemd 主机；在 FRF 上手动运行 --ignored"]
    async fn timers_route_real_systemd_returns_non_empty() {
        let st = state("timers-real-api", Arc::new(SystemRunner::new()));
        let app = crate::build_router(st);
        let cookie = login_cookie(&app).await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/timers")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let timers = body["timers"]
            .as_array()
            .expect("真实 systemd 主机必须返回 timers 数组");
        assert!(!timers.is_empty(), "真实 API 的 timers 不能为空：{body}");
        for item in timers {
            assert!(
                item["unit"]
                    .as_str()
                    .is_some_and(|unit| unit.ends_with(".timer"))
            );
            assert!(item.get("exec_start").is_none());
        }
        let cron = body["cron"]
            .as_array()
            .map(|items| items.len())
            .unwrap_or(0);
        let redacted_sample = redact_and_trim_command(
            "mysql --password hunter2 -p3306 MYSQL_PWD=secret https://user:pw@example/x",
        );
        assert!(!redacted_sample.contains("hunter2"));
        assert!(!redacted_sample.contains("secret"));
        assert!(!redacted_sample.contains("user:pw"));
        eprintln!(
            "REAL_TIMERS_COUNT={} REAL_CRON_COUNT={} FIRST_TIMER={} REDACTED_SAMPLE={}",
            timers.len(),
            cron,
            timers[0],
            redacted_sample
        );
    }

    #[tokio::test]
    async fn timers_route_without_systemd_is_200_null_with_note() {
        let app = crate::build_router(state("timers-nosd", Arc::new(MockRunner::new())));
        let cookie = login_cookie(&app).await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/timers")
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body["timers"].is_null(), "{body}");
        assert!(
            body["notes"]["timers"]
                .as_str()
                .unwrap()
                .contains("systemctl")
        );
    }
}
