//! 用户与权限只读接口（M22-06）。
//!
//! ```text
//! GET /api/users        → { items, returned, summary, note? }
//! GET /api/users/{name} → { item, summary, note? }
//! ```
//!
//! **没有查询参数，也没有写端点。** 创建 / 删除用户、改口令、改组、改 sudoers
//! 都不在这里，也不调用 `useradd` / `usermod` / `userdel` / `groupadd` /
//! `passwd` / `chpasswd` / `sudoers` / `getent` / `id` / `groups`。数据只来自
//! 本机两个普通文件：
//!
//! - `/etc/passwd`：用户名、UID、GID、GECOS、家目录、shell；
//! - `/etc/group`：组名、GID、成员（用于「用户属于哪些组」）。
//!
//! **不读** `/etc/shadow`、`/etc/gshadow`、`/etc/sudoers*`、
//! `authorized_keys` 或任何私钥。passwd / group 的第 2 字段（口令占位）在读入
//! 后立即丢弃，既不返回也不写日志。文件用 `O_NOFOLLOW | O_NONBLOCK` 打开
//! （Unix），再用 `fstat` 确认是普通文件。
//!
//! `sudo_member` **只表示**该用户在 `/etc/group` 里属于 `sudo` 或 `wheel`
//! 组；它不读 sudoers，也不代表拥有完整 sudo 权限。`is_system` 是按
//! UID < 1000 或 shell 为 nologin/false 的**启发式**，不是安全判定。
//! 只覆盖这两个本地文件：NIS/LDAP/SSSD 账户不在其中；容器里只看到容器自己的
//! `/etc/passwd`。
//!
//! 家目录只用 `symlink_metadata` 判断存在 / 类型 / mode / uid / gid，不
//! `read_dir`、不读内容、不跟随叶子符号链接；权限不足时 `home_exists` 为
//! `null`（未知），不伪造 `false`。
//!
//! 非 UTF-8、超长、`+`/`-` NIS 行与格式错误的行逐行跳过并计数，不让整页
//! 失败；重复用户名 / 重复 UID / 多个 UID 0 逐条保留并打标记。文件缺失、
//! 不是普通文件或没有权限时返回 200 + 空 + `note`（非 Linux / 受限容器不是
//! 面板故障）；其它读取错误是 502 泛化文案，详情只进面板日志。

use std::collections::{BTreeSet, HashMap};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::Path as UrlPath;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::auth::AuthUser;

/// 只读账户数据库；测试通过 [`DbPaths`] 指向临时文件。
const PASSWD_PATH: &str = "/etc/passwd";
const GROUP_PATH: &str = "/etc/group";
/// 单行上限。正常行几十字节；超长行跳过并计数，避免把异常文件当账户数据。
const MAX_LINE_BYTES: usize = 4096;
/// 单文件读取上限。账户数据库远小于此；超过时截断并在 note 里说明。
const MAX_DB_BYTES: usize = 4 * 1024 * 1024;
/// 用户名白名单长度。
const MAX_USER_NAME: usize = 32;
/// UID 启发式：小于此值视为系统账户（与 shadow-utils 的默认分界一致）。
const SYSTEM_UID_BELOW: u32 = 1000;
/// 只有这两个组的成员会被标成 `sudo_member`；不读 sudoers。
const SUDO_GROUPS: [&str; 2] = ["sudo", "wheel"];

const PASSWD_UNAVAILABLE_NOTE: &str = "无法读取 /etc/passwd（文件不存在、不是普通文件或没有权限）；非 Linux 主机或受限容器可能没有该文件，账户列表为空。";
const GROUP_UNAVAILABLE_NOTE: &str =
    "无法读取 /etc/group（文件不存在、不是普通文件或没有权限）；组列表与 sudo/wheel 标记为空。";

/// 用户接口专用错误。形状与 `ApiError` 一致（`{error, hint?}`）。
#[derive(Debug)]
pub struct UsersError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl UsersError {
    fn new(status: StatusCode, message: impl Into<String>, hint: Option<&str>) -> Self {
        Self {
            status,
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message, None)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            message,
            Some("若列表为空，可能不是 Linux 或 /etc/passwd 不可读"),
        )
    }

    fn upstream_failure() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "读取系统账户信息失败",
            Some("详情已记入面板日志"),
        )
    }
}

impl IntoResponse for UsersError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

type UsersResult<T> = std::result::Result<T, UsersError>;

/// 账户数据库路径。生产固定为 `/etc/passwd` 与 `/etc/group`；测试用临时文件。
#[derive(Debug, Clone)]
struct DbPaths {
    passwd: PathBuf,
    group: PathBuf,
}

impl DbPaths {
    fn system() -> Self {
        Self {
            passwd: PathBuf::from(PASSWD_PATH),
            group: PathBuf::from(GROUP_PATH),
        }
    }
}

#[derive(Debug, Clone)]
struct PasswdEntry {
    name: String,
    uid: u32,
    gid: u32,
    gecos: String,
    home: String,
    shell: String,
}

#[derive(Debug, Clone)]
struct GroupEntry {
    name: String,
    gid: u32,
    members: Vec<String>,
}

#[derive(Debug, Default)]
struct ParseStats {
    skipped_invalid: usize,
    skipped_oversize: usize,
    skipped_nis: usize,
    skipped_malformed: usize,
}

impl ParseStats {
    fn skipped_lines(&self) -> usize {
        self.skipped_invalid + self.skipped_oversize + self.skipped_malformed
    }
}

#[derive(Debug, Default, Clone, serde::Serialize)]
struct Summary {
    total: usize,
    human: usize,
    system: usize,
    sudo: usize,
    duplicate_names: usize,
    duplicate_uids: usize,
    uid_zero: usize,
    skipped_lines: usize,
    skipped_nis_lines: usize,
}

#[derive(Debug)]
struct Snapshot {
    items: Vec<Value>,
    summary: Summary,
    note: Option<String>,
}

/// 打开并读取账户文件。
///
/// Unix 上带 `O_NOFOLLOW`：最终路径是符号链接时直接失败（ELOOP），不会顺着
/// 链接读到别的文件；同时带 `O_NONBLOCK`：即使路径被换成 FIFO，`open` 也不会
/// 等写端而阻塞（对普通文件无影响）。打开后用 `metadata()`（即 `fstat`）确认是
/// 普通文件，避免 `/etc/passwd` 被换成目录 / 设备 / FIFO。读取量有上限。
fn read_db_file(path: &Path) -> io::Result<(Vec<u8>, bool)> {
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?
    };
    #[cfg(not(unix))]
    let mut file = std::fs::File::open(path)?;

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "账户数据库不是普通文件",
        ));
    }

    let mut buf = Vec::new();
    file.by_ref()
        .take(MAX_DB_BYTES as u64 + 1)
        .read_to_end(&mut buf)?;
    let truncated = buf.len() > MAX_DB_BYTES;
    if truncated {
        buf.truncate(MAX_DB_BYTES);
    }
    Ok((buf, truncated))
}

/// 文件缺失 / 不是普通文件 / 无权限 / 叶子是符号链接：都按「这台机器没有
/// 可读的账户数据库」处理，返回 200 空列表；其它 IO 错误才是 502。
fn is_unavailable(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        if code == libc::ELOOP || code == libc::ENOTDIR || code == libc::EACCES {
            return true;
        }
    }
    false
}

/// 逐行切分字节。非 UTF-8、超长、NIS 行跳过并计数；空行与注释忽略。
fn utf8_lines<'a>(bytes: &'a [u8], stats: &mut ParseStats) -> Vec<&'a str> {
    let mut out = Vec::new();
    for raw in bytes.split(|b| *b == b'\n') {
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if raw.is_empty() || raw.first() == Some(&b'#') {
            continue;
        }
        if raw.len() > MAX_LINE_BYTES {
            stats.skipped_oversize += 1;
            continue;
        }
        if matches!(raw.first(), Some(b'+') | Some(b'-')) {
            // NIS / compat 行不是本地账户记录，也不是普通格式错误。
            stats.skipped_nis += 1;
            continue;
        }
        match std::str::from_utf8(raw) {
            Ok(line) => out.push(line),
            Err(_) => stats.skipped_invalid += 1,
        }
    }
    out
}

/// `/etc/passwd`：`name:passwd:uid:gid:gecos:home:shell`。
/// 第 2 字段（口令占位）**不读**，直接丢弃。
fn parse_passwd(bytes: &[u8], stats: &mut ParseStats) -> Vec<PasswdEntry> {
    let mut out = Vec::new();
    for line in utf8_lines(bytes, stats) {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() != 7 || fields[0].is_empty() {
            stats.skipped_malformed += 1;
            continue;
        }
        let name = plain_field(fields[0]);
        if name.is_empty() || name != fields[0] {
            stats.skipped_malformed += 1;
            continue;
        }
        let (Ok(uid), Ok(gid)) = (fields[2].parse::<u32>(), fields[3].parse::<u32>()) else {
            stats.skipped_malformed += 1;
            continue;
        };
        out.push(PasswdEntry {
            name,
            uid,
            gid,
            gecos: plain_field(fields[4]),
            home: plain_field(fields[5]),
            shell: plain_field(fields[6]),
        });
    }
    out
}

/// `/etc/group`：`name:passwd:gid:member1,member2`。
/// 第 2 字段（口令占位）**不读**，直接丢弃。
fn parse_group(bytes: &[u8], stats: &mut ParseStats) -> Vec<GroupEntry> {
    let mut out = Vec::new();
    for line in utf8_lines(bytes, stats) {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() != 4 || fields[0].is_empty() {
            stats.skipped_malformed += 1;
            continue;
        }
        let name = plain_field(fields[0]);
        if name.is_empty() || name != fields[0] {
            stats.skipped_malformed += 1;
            continue;
        }
        let Ok(gid) = fields[2].parse::<u32>() else {
            stats.skipped_malformed += 1;
            continue;
        };
        let members = fields[3]
            .split(',')
            .map(plain_field)
            .filter(|member| !member.is_empty())
            .collect();
        out.push(GroupEntry { name, gid, members });
    }
    out
}

/// 纯文本字段：去掉控制字符并 trim。GECOS 里的逗号、空格原样保留。
fn plain_field(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

fn shell_is_login_disabled(shell: &str) -> bool {
    let base = shell.rsplit('/').next().unwrap_or(shell);
    base.eq_ignore_ascii_case("nologin") || base.eq_ignore_ascii_case("false")
}

#[derive(Debug, Clone)]
struct HomeState {
    /// `None` = 权限不足或其它错误，状态未知；不伪造 `false`。
    exists: Option<bool>,
    kind: &'static str,
    mode: Option<String>,
    uid: Option<u32>,
    gid: Option<u32>,
}

/// 家目录只用 `symlink_metadata`：判断存在 / 类型 / mode / uid / gid，不
/// `read_dir`、不读内容。叶子是符号链接时只看链接本身，不跟随。
///
/// 只接受**绝对路径**。相对路径（含空串）不按面板进程的 CWD 解析，直接返回
/// `exists: None` / `kind: "unknown"`：passwd 里的相对 home 是异常数据，按
/// CWD 解析会读出与账户无关的目录。
fn home_state(home: &str) -> HomeState {
    let home = home.trim();
    if home.is_empty() || !Path::new(home).is_absolute() {
        return HomeState {
            exists: None,
            kind: "unknown",
            mode: None,
            uid: None,
            gid: None,
        };
    }
    match std::fs::symlink_metadata(home) {
        Ok(meta) => {
            let file_type = meta.file_type();
            let kind = if file_type.is_dir() {
                "dir"
            } else if file_type.is_file() {
                "file"
            } else if file_type.is_symlink() {
                "symlink"
            } else {
                "other"
            };
            #[cfg(unix)]
            let (mode, uid, gid) = {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                (
                    Some(format!("{:04o}", meta.permissions().mode() & 0o7777)),
                    Some(meta.uid()),
                    Some(meta.gid()),
                )
            };
            #[cfg(not(unix))]
            let (mode, uid, gid) = (None, None, None);
            HomeState {
                exists: Some(true),
                kind,
                mode,
                uid,
                gid,
            }
        }
        Err(err) => {
            let kind = if err.kind() == io::ErrorKind::NotFound {
                "missing"
            } else {
                "unknown"
            };
            HomeState {
                exists: if err.kind() == io::ErrorKind::NotFound {
                    Some(false)
                } else {
                    None
                },
                kind,
                mode: None,
                uid: None,
                gid: None,
            }
        }
    }
}

fn group_names_for(
    entry: &PasswdEntry,
    gid_names: &HashMap<u32, String>,
    memberships: &HashMap<String, BTreeSet<String>>,
) -> (Vec<String>, Option<String>) {
    let primary = gid_names.get(&entry.gid).cloned();
    let mut groups = BTreeSet::new();
    if let Some(primary) = &primary {
        groups.insert(primary.clone());
    }
    if let Some(listed) = memberships.get(&entry.name) {
        for group in listed {
            groups.insert(group.clone());
        }
    }
    (groups.into_iter().collect(), primary)
}

fn user_value(
    entry: &PasswdEntry,
    groups: Vec<String>,
    primary_group: Option<String>,
    duplicate_name: bool,
    duplicate_uid: bool,
) -> Value {
    let home = home_state(&entry.home);
    let is_system = entry.uid < SYSTEM_UID_BELOW || shell_is_login_disabled(&entry.shell);
    let sudo_member = groups
        .iter()
        .any(|group| SUDO_GROUPS.iter().any(|name| name == group));
    json!({
        "name": entry.name,
        "uid": entry.uid,
        "gid": entry.gid,
        "gecos": entry.gecos,
        "home": entry.home,
        "shell": entry.shell,
        "groups": groups,
        "primary_group": primary_group,
        "is_system": is_system,
        "sudo_member": sudo_member,
        "home_exists": home.exists,
        "home_kind": home.kind,
        "home_mode": home.mode,
        "home_uid": home.uid,
        "home_gid": home.gid,
        "duplicate_name": duplicate_name,
        "duplicate_uid": duplicate_uid,
        "uid_zero": entry.uid == 0,
    })
}

fn join_note(notes: Vec<String>) -> Option<String> {
    let notes: Vec<String> = notes.into_iter().filter(|note| !note.is_empty()).collect();
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("；"))
    }
}

/// 读取并组装整个账户快照。缺失 / 无权限逐文件降级为 note；其它 IO 错误 502。
fn snapshot(paths: &DbPaths) -> UsersResult<Snapshot> {
    let (passwd_bytes, passwd_truncated) = match read_db_file(&paths.passwd) {
        Ok(value) => value,
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, "账户数据库不可用，返回空列表");
            return Ok(Snapshot {
                items: Vec::new(),
                summary: Summary::default(),
                note: Some(PASSWD_UNAVAILABLE_NOTE.to_string()),
            });
        }
        Err(err) => {
            tracing::error!(error = %err, "读取账户数据库失败");
            return Err(UsersError::upstream_failure());
        }
    };

    let mut notes = Vec::new();
    if passwd_truncated {
        notes.push("账户数据库超过 4 MiB，只读取了前 4 MiB".to_string());
    }

    let (group_bytes, group_truncated) = match read_db_file(&paths.group) {
        Ok(value) => (Some(value.0), value.1),
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, "组数据库不可用，组字段为空");
            notes.push(GROUP_UNAVAILABLE_NOTE.to_string());
            (None, false)
        }
        Err(err) => {
            tracing::error!(error = %err, "读取组数据库失败");
            return Err(UsersError::upstream_failure());
        }
    };
    if group_bytes.is_some() && group_truncated {
        notes.push("组数据库超过 4 MiB，只读取了前 4 MiB".to_string());
    }

    let mut stats = ParseStats::default();
    let users = parse_passwd(&passwd_bytes, &mut stats);
    let groups = group_bytes
        .as_deref()
        .map(|bytes| parse_group(bytes, &mut stats))
        .unwrap_or_default();

    let mut name_counts: HashMap<&str, usize> = HashMap::new();
    let mut uid_counts: HashMap<u32, usize> = HashMap::new();
    for user in &users {
        *name_counts.entry(user.name.as_str()).or_insert(0) += 1;
        *uid_counts.entry(user.uid).or_insert(0) += 1;
    }

    let mut gid_names: HashMap<u32, String> = HashMap::new();
    let mut memberships: HashMap<String, BTreeSet<String>> = HashMap::new();
    for group in &groups {
        gid_names
            .entry(group.gid)
            .or_insert_with(|| group.name.clone());
        for member in &group.members {
            memberships
                .entry(member.clone())
                .or_default()
                .insert(group.name.clone());
        }
    }

    let mut summary = Summary {
        duplicate_names: name_counts.values().filter(|count| **count > 1).count(),
        duplicate_uids: uid_counts.values().filter(|count| **count > 1).count(),
        skipped_lines: stats.skipped_lines(),
        skipped_nis_lines: stats.skipped_nis,
        ..Summary::default()
    };

    let mut items = Vec::with_capacity(users.len());
    for user in &users {
        let (user_groups, primary_group) = group_names_for(user, &gid_names, &memberships);
        let value = user_value(
            user,
            user_groups,
            primary_group,
            name_counts.get(user.name.as_str()).copied().unwrap_or(0) > 1,
            uid_counts.get(&user.uid).copied().unwrap_or(0) > 1,
        );
        if value["is_system"].as_bool() == Some(true) {
            summary.system += 1;
        } else {
            summary.human += 1;
        }
        if value["sudo_member"].as_bool() == Some(true) {
            summary.sudo += 1;
        }
        if user.uid == 0 {
            summary.uid_zero += 1;
        }
        items.push(value);
    }
    summary.total = items.len();

    if stats.skipped_lines() > 0 {
        notes.push(format!(
            "已跳过 {} 行无法解析或过长的账户 / 组记录",
            stats.skipped_lines()
        ));
    }
    if stats.skipped_nis > 0 {
        notes.push(format!(
            "已跳过 {} 行 NIS（+/-）记录，它们不是本地账户",
            stats.skipped_nis
        ));
    }
    if summary.duplicate_names > 0 || summary.duplicate_uids > 0 {
        notes.push(format!(
            "发现 {} 个重复用户名、{} 个重复 UID；同名 / 同 UID 的记录均按原样保留",
            summary.duplicate_names, summary.duplicate_uids
        ));
    }
    if summary.uid_zero > 1 {
        notes.push(format!(
            "有 {} 个 UID 0 账户；请按原样核对，面板不判断哪个是预期的 root",
            summary.uid_zero
        ));
    }

    Ok(Snapshot {
        items,
        summary,
        note: join_note(notes),
    })
}

fn summary_value(summary: &Summary) -> Value {
    json!({
        "total": summary.total,
        "human": summary.human,
        "system": summary.system,
        "sudo": summary.sudo,
        "duplicate_names": summary.duplicate_names,
        "duplicate_uids": summary.duplicate_uids,
        "uid_zero": summary.uid_zero,
        "skipped_lines": summary.skipped_lines,
        "skipped_nis_lines": summary.skipped_nis_lines,
    })
}

/// 详情用户名白名单：`[a-zA-Z0-9._-]{1,32}`；`.` / `..` 也拒绝。
fn valid_user_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_USER_NAME
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// 在阻塞线程池里读文件并探测每个家目录。
///
/// `symlink_metadata` 可能卡在无响应的 NFS / autofs 家目录上；放进
/// `spawn_blocking` 后，卡住的是 blocking 线程，不会占住 tokio worker 让
/// 整个 HTTP 服务排队到 30 秒超时。错误映射不变：缺失 / 无权限等由
/// [`snapshot`] 降级成 200 空 + note，其它仍是 502 泛化。
async fn load_snapshot() -> UsersResult<Snapshot> {
    let paths = DbPaths::system();
    match tokio::task::spawn_blocking(move || snapshot(&paths)).await {
        Ok(result) => result,
        Err(err) => {
            tracing::error!(error = %err, "用户只读快照任务失败");
            Err(UsersError::upstream_failure())
        }
    }
}

/// `GET /api/users`。无参数；排序 / 过滤在前端。
pub async fn list(AuthUser(_): AuthUser) -> UsersResult<Json<Value>> {
    let snapshot = load_snapshot().await?;
    let mut body = json!({
        "items": snapshot.items,
        "returned": snapshot.summary.total,
        "summary": summary_value(&snapshot.summary),
    });
    if let Some(note) = snapshot.note {
        body["note"] = json!(note);
    }
    Ok(Json(body))
}

/// `GET /api/users/{name}`。只按本机 `/etc/passwd` 查找；不存在 404。
pub async fn detail(
    AuthUser(_): AuthUser,
    UrlPath(raw_name): UrlPath<String>,
) -> UsersResult<Json<Value>> {
    if !valid_user_name(&raw_name) {
        return Err(UsersError::bad_request(
            "用户名不合法：只允许 1-32 位字母、数字、点、下划线或连字符",
        ));
    }

    let snapshot = load_snapshot().await?;
    let item = snapshot
        .items
        .into_iter()
        .find(|item| item["name"].as_str() == Some(raw_name.as_str()));
    match item {
        Some(item) => {
            let mut body = json!({
                "item": item,
                "summary": summary_value(&snapshot.summary),
            });
            if let Some(note) = snapshot.note {
                body["note"] = json!(note);
            }
            Ok(Json(body))
        }
        None => Err(UsersError::not_found(format!(
            "用户 `{raw_name}` 不存在于本机 /etc/passwd"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::MockRunner;

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> crate::state::AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        crate::state::AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new()))
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-users-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        dir: PathBuf,
        paths: DbPaths,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fixture {
        fn new(tag: &str, passwd: &[u8], group: &[u8]) -> Self {
            let dir = unique_dir(tag);
            let passwd_path = dir.join("passwd");
            let group_path = dir.join("group");
            std::fs::write(&passwd_path, passwd).unwrap();
            std::fs::write(&group_path, group).unwrap();
            Self {
                paths: DbPaths {
                    passwd: passwd_path,
                    group: group_path,
                },
                dir,
            }
        }
    }

    const PASSWD: &str = "\
root:PASSWORD-FIELD-ROOT:0:0:root:/root:/bin/bash
daemon:PASSWORD-FIELD-DAEMON:1:1:daemon:/usr/sbin:/usr/sbin/nologin
alice:PASSWORD-FIELD-ALICE:1000:1000:Alice A.,,,:/home/alice:/bin/bash
bob:PASSWORD-FIELD-BOB:1001:1001:Bob:/home/bob:/bin/sh
carol:PASSWORD-FIELD-CAROL:1002:1002:Carol:/home/carol:/usr/sbin/nologin
";

    const GROUP: &str = "\
root:PASSWORD-FIELD-GROUP-ROOT:0:
sudo:PASSWORD-FIELD-GROUP-SUDO:27:alice
wheel:PASSWORD-FIELD-GROUP-WHEEL:10:alice,bob
users:PASSWORD-FIELD-GROUP-USERS:100:alice,bob
alice:PASSWORD-FIELD-GROUP-ALICE:1000:
bob:PASSWORD-FIELD-GROUP-BOB:1001:
carol:PASSWORD-FIELD-GROUP-CAROL:1002:
sudoers:PASSWORD-FIELD-GROUP-SUDOERS:50:carol
";

    fn item<'a>(snapshot: &'a Snapshot, name: &str) -> &'a Value {
        snapshot
            .items
            .iter()
            .find(|item| item["name"] == name)
            .unwrap_or_else(|| panic!("缺少用户 {name}"))
    }

    // ---------- 解析与字段 ----------

    #[test]
    fn parses_passwd_and_group_and_drops_password_fields() {
        let fixture = Fixture::new("parse", PASSWD.as_bytes(), GROUP.as_bytes());
        let snapshot = snapshot(&fixture.paths).unwrap();

        assert_eq!(snapshot.summary.total, 5);
        assert_eq!(snapshot.summary.system, 3, "root / daemon / carol");
        assert_eq!(snapshot.summary.human, 2, "alice / bob");
        assert_eq!(snapshot.summary.sudo, 2, "alice(sudo,wheel) / bob(wheel)");
        assert_eq!(item(&snapshot, "root")["uid"], 0);
        assert_eq!(item(&snapshot, "root")["gid"], 0);
        assert_eq!(item(&snapshot, "alice")["uid"], 1000);
        assert_eq!(item(&snapshot, "alice")["gid"], 1000);
        assert_eq!(item(&snapshot, "alice")["gecos"], "Alice A.,,,");
        assert_eq!(item(&snapshot, "alice")["home"], "/home/alice");
        assert_eq!(item(&snapshot, "alice")["shell"], "/bin/bash");
        assert_eq!(item(&snapshot, "alice")["primary_group"], "alice");
        assert_eq!(
            item(&snapshot, "alice")["groups"],
            json!(["alice", "sudo", "users", "wheel"])
        );
        assert_eq!(
            item(&snapshot, "bob")["groups"],
            json!(["bob", "users", "wheel"])
        );
        assert_eq!(item(&snapshot, "carol")["primary_group"], "carol");

        let serialized = serde_json::to_string(&snapshot.items).unwrap();
        assert!(
            !serialized.contains("PASSWORD-FIELD"),
            "passwd / group 第 2 字段绝不能出现在响应里"
        );
        assert!(!serialized.contains("shadow"));
        assert!(snapshot.note.is_none(), "{:?}", snapshot.note);
    }

    #[test]
    fn system_flag_is_uid_threshold_or_nologin_heuristic() {
        let fixture = Fixture::new("system", PASSWD.as_bytes(), GROUP.as_bytes());
        let snapshot = snapshot(&fixture.paths).unwrap();

        assert_eq!(item(&snapshot, "root")["is_system"], true);
        assert_eq!(item(&snapshot, "daemon")["is_system"], true);
        assert_eq!(
            item(&snapshot, "carol")["is_system"],
            true,
            "nologin 即系统账户"
        );
        assert_eq!(item(&snapshot, "alice")["is_system"], false);
        assert_eq!(item(&snapshot, "bob")["is_system"], false);
    }

    #[test]
    fn sudo_member_only_counts_sudo_or_wheel_group_membership() {
        let fixture = Fixture::new("sudo", PASSWD.as_bytes(), GROUP.as_bytes());
        let snapshot = snapshot(&fixture.paths).unwrap();

        assert_eq!(item(&snapshot, "alice")["sudo_member"], true);
        assert_eq!(item(&snapshot, "bob")["sudo_member"], true);
        assert_eq!(item(&snapshot, "root")["sudo_member"], false);
        assert_eq!(
            item(&snapshot, "carol")["sudo_member"],
            false,
            "sudoers 组不是 sudo/wheel，不能被当成 sudo 权限"
        );
    }

    #[test]
    fn primary_group_being_sudo_counts_as_member() {
        let passwd = "ops:x:1000:27:Ops:/home/ops:/bin/bash\n";
        let group = "sudo:x:27:\n";
        let fixture = Fixture::new("primary-sudo", passwd.as_bytes(), group.as_bytes());
        let snapshot = snapshot(&fixture.paths).unwrap();
        assert_eq!(item(&snapshot, "ops")["groups"], json!(["sudo"]));
        assert_eq!(item(&snapshot, "ops")["sudo_member"], true);
    }

    #[test]
    fn duplicate_names_uids_and_multiple_uid_zero_are_kept_and_flagged() {
        let passwd = "\
root:x:0:0:root:/root:/bin/bash
root:x:0:0:duplicate root:/root:/bin/sh
one:x:1000:1000:One:/home/one:/bin/sh
two:x:1000:1000:Two:/home/two:/bin/sh
";
        let fixture = Fixture::new("dup", passwd.as_bytes(), b"");
        let snapshot = snapshot(&fixture.paths).unwrap();

        assert_eq!(snapshot.items.len(), 4, "重复记录不丢弃");
        assert_eq!(snapshot.summary.duplicate_names, 1);
        assert_eq!(
            snapshot.summary.duplicate_uids, 2,
            "UID 0 与 UID 1000 都重复"
        );
        assert_eq!(snapshot.summary.uid_zero, 2);
        let roots: Vec<&Value> = snapshot
            .items
            .iter()
            .filter(|item| item["name"] == "root")
            .collect();
        assert_eq!(roots.len(), 2);
        assert!(roots.iter().all(|item| item["duplicate_name"] == true));
        let one = item(&snapshot, "one");
        let two = item(&snapshot, "two");
        assert_eq!(one["duplicate_uid"], true);
        assert_eq!(two["duplicate_uid"], true);
        assert_eq!(one["uid_zero"], false);
        let note = snapshot.note.as_deref().expect("必须给出 note");
        assert!(note.contains("重复用户名"), "{note}");
        assert!(note.contains("UID 0"), "{note}");
    }

    // ---------- 异常行与降级 ----------

    #[test]
    fn invalid_utf8_oversize_nis_and_malformed_lines_are_skipped_and_counted() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"good:x:1000:1000:Good:/home/good:/bin/bash\n");
        bytes.extend_from_slice(b"+nisuser::::::\n-nisuser::::::\n");
        bytes.extend_from_slice(b"badline\n");
        bytes.push(0xff);
        bytes.push(b'\n');
        bytes.extend(std::iter::repeat_n(b'a', MAX_LINE_BYTES + 1));
        bytes.push(b'\n');

        let fixture = Fixture::new("skip", &bytes, b"");
        let snapshot = snapshot(&fixture.paths).unwrap();

        assert_eq!(snapshot.summary.total, 1, "只保留可解析的本地账户");
        assert_eq!(item(&snapshot, "good")["uid"], 1000);
        assert_eq!(snapshot.summary.skipped_nis_lines, 2);
        assert_eq!(snapshot.summary.skipped_lines, 3);
        let note = snapshot.note.as_deref().expect("必须给出 note");
        assert!(note.contains("无法解析或过长"), "{note}");
        assert!(note.contains("NIS"), "{note}");
    }

    #[test]
    fn missing_passwd_is_200_style_empty_with_note() {
        let dir = unique_dir("missing");
        let paths = DbPaths {
            passwd: dir.join("no-such-passwd"),
            group: dir.join("no-such-group"),
        };
        let snapshot = snapshot(&paths).unwrap();
        assert!(snapshot.items.is_empty());
        assert_eq!(snapshot.summary.total, 0);
        let note = snapshot.note.as_deref().expect("必须给出 note");
        assert!(note.contains("/etc/passwd"), "{note}");
        assert!(note.contains("非 Linux"), "{note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_group_keeps_users_and_notes_group_unavailable() {
        let dir = unique_dir("no-group");
        let passwd = dir.join("passwd");
        std::fs::write(&passwd, PASSWD.as_bytes()).unwrap();
        let paths = DbPaths {
            passwd,
            group: dir.join("no-such-group"),
        };
        let snapshot = snapshot(&paths).unwrap();
        assert_eq!(snapshot.summary.total, 5);
        assert_eq!(
            item(&snapshot, "alice")["groups"],
            json!([]),
            "组不可用时不能编造组"
        );
        assert_eq!(item(&snapshot, "alice")["sudo_member"], false);
        assert!(
            snapshot
                .note
                .as_deref()
                .unwrap_or("")
                .contains("/etc/group")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn permission_denied_maps_to_unavailable_not_502() {
        // 权限不足与文件缺失同属「这台机器没有可读账户数据库」；其它 IO 错误
        // 才应走 502，避免把真正的内部故障伪装成空列表。
        assert!(is_unavailable(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(is_unavailable(&io::Error::from(io::ErrorKind::NotFound)));
        assert!(is_unavailable(&io::Error::new(
            io::ErrorKind::InvalidData,
            "不是普通文件"
        )));
        assert!(!is_unavailable(&io::Error::other("EIO")));
    }

    #[test]
    fn non_regular_file_is_unavailable_not_parsed() {
        let dir = unique_dir("not-file");
        let passwd_dir = dir.join("passwd-is-a-dir");
        std::fs::create_dir_all(&passwd_dir).unwrap();
        let paths = DbPaths {
            passwd: passwd_dir,
            group: dir.join("group"),
        };
        let snapshot = snapshot(&paths).unwrap();
        assert!(snapshot.items.is_empty());
        assert!(
            snapshot
                .note
                .as_deref()
                .unwrap_or("")
                .contains("/etc/passwd")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn fifo_passwd_is_rejected_without_blocking() {
        use std::time::Duration;
        let dir = unique_dir("fifo");
        let fifo = dir.join("passwd-fifo");
        let c_path = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: c_path 是有效的 NUL 结尾路径；mkfifo 只创建文件节点。
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo 失败：{}", io::Error::last_os_error());
        let meta = std::fs::symlink_metadata(&fifo).unwrap();
        {
            use std::os::unix::fs::FileTypeExt;
            assert!(meta.file_type().is_fifo(), "测试必须真的创建 FIFO");
        }

        // 没有写端时，阻塞式 open(O_RDONLY) 会永远等下去；O_NONBLOCK 必须立即
        // 返回，再由 fstat 拒绝。用 2 秒超时把「回归成阻塞」变成失败而不是挂死。
        let (tx, rx) = std::sync::mpsc::channel();
        let fifo_path = fifo.clone();
        std::thread::spawn(move || {
            let _ = tx.send(read_db_file(&fifo_path));
        });
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("FIFO 不能被阻塞打开（O_NONBLOCK 缺失？）");
        let err = result.expect_err("FIFO 不是普通文件，必须读取失败");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{err}");

        let paths = DbPaths {
            passwd: fifo,
            group: dir.join("no-group"),
        };
        let snapshot = snapshot(&paths).unwrap();
        assert!(snapshot.items.is_empty());
        assert!(
            snapshot
                .note
                .as_deref()
                .unwrap_or("")
                .contains("/etc/passwd")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_passwd_is_rejected_without_following() {
        use std::os::unix::fs::symlink;
        let dir = unique_dir("symlink");
        let real = dir.join("real-passwd");
        std::fs::write(&real, PASSWD.as_bytes()).unwrap();
        let link = dir.join("passwd-link");
        symlink(&real, &link).unwrap();
        let paths = DbPaths {
            passwd: link,
            group: dir.join("no-group"),
        };
        let snapshot = snapshot(&paths).unwrap();
        assert!(
            snapshot.items.is_empty(),
            "O_NOFOLLOW 必须拒绝符号链接，不能跟随到目标文件"
        );
        assert!(
            snapshot
                .note
                .as_deref()
                .unwrap_or("")
                .contains("/etc/passwd")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------- 家目录 ----------

    #[test]
    fn home_metadata_reports_existence_type_and_does_not_traverse() {
        let dir = unique_dir("home");
        let home = dir.join("alice-home");
        std::fs::create_dir_all(&home).unwrap();
        let file_home = dir.join("a-file");
        std::fs::write(&file_home, b"not a home").unwrap();
        let missing = dir.join("missing-home");

        let passwd = format!(
            "alice:x:1000:1000:Alice:{}:/bin/bash\nfileuser:x:1001:1001:File:{}:/bin/sh\nmiss:x:1002:1002:Miss:{}:/bin/sh\nempty:x:1003:1003:Empty::/bin/sh\n",
            home.display(),
            file_home.display(),
            missing.display()
        );
        let fixture = Fixture::new("home-cases", passwd.as_bytes(), b"");
        let snapshot = snapshot(&fixture.paths).unwrap();

        let alice = item(&snapshot, "alice");
        assert_eq!(alice["home_exists"], true);
        assert_eq!(alice["home_kind"], "dir");
        assert!(alice["home_mode"].as_str().is_some(), "{alice}");

        let file_user = item(&snapshot, "fileuser");
        assert_eq!(file_user["home_exists"], true);
        assert_eq!(file_user["home_kind"], "file");
        assert!(
            file_user.get("home_content").is_none(),
            "家目录内容绝不能被读取"
        );

        let miss = item(&snapshot, "miss");
        assert_eq!(miss["home_exists"], false);
        assert_eq!(miss["home_kind"], "missing");

        let empty = item(&snapshot, "empty");
        assert!(empty["home_exists"].is_null(), "{empty}");
        assert_eq!(empty["home_kind"], "unknown", "空 home 不是绝对路径");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_home_is_unknown_and_not_resolved_against_cwd() {
        let passwd = "\
rel:x:1000:1000:Rel:home/rel:/bin/sh
dot:x:1001:1001:Dot:./dot:/bin/sh
up:x:1002:1002:Up:../up:/bin/sh
";
        let fixture = Fixture::new("relative-home", passwd.as_bytes(), b"");
        let snapshot = snapshot(&fixture.paths).unwrap();
        for name in ["rel", "dot", "up"] {
            let user = item(&snapshot, name);
            assert!(
                user["home_exists"].is_null(),
                "{name} 的相对 home 必须是未知，不能按 CWD 解析：{user}"
            );
            assert_eq!(user["home_kind"], "unknown", "{name}：{user}");
        }
        let _ = std::fs::remove_dir_all(&fixture.dir);
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_home_is_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = unique_dir("home-symlink");
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let link = dir.join("home-link");
        symlink(&target, &link).unwrap();

        let passwd = format!("linkuser:x:1000:1000:Link:{}:/bin/bash\n", link.display());
        let fixture = Fixture::new("home-link", passwd.as_bytes(), b"");
        let snapshot = snapshot(&fixture.paths).unwrap();
        let user = item(&snapshot, "linkuser");
        assert_eq!(user["home_exists"], true);
        assert_eq!(user["home_kind"], "symlink", "只描述链接本身，不跟随到目录");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------- 用户名白名单 / 详情 ----------

    #[test]
    fn user_name_whitelist_is_exact() {
        for ok in ["root", "a", "a.b_c-d", "A1", &"x".repeat(32)] {
            assert!(valid_user_name(ok), "{ok} 应合法");
        }
        for bad in [
            "",
            ".",
            "..",
            "../etc",
            "a/b",
            "a b",
            "a:b",
            "a;b",
            "a$b",
            "用户",
            &"x".repeat(33),
        ] {
            assert!(!valid_user_name(bad), "{bad} 应不合法");
        }
    }

    #[tokio::test]
    async fn detail_rejects_bad_names_without_reading_files() {
        for bad in ["../etc", "a b", "a;b", &"x".repeat(33)] {
            let err = detail(auth(), UrlPath(bad.to_string())).await.unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{bad}");
            let response = err.into_response();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(!body.contains("etc"), "错误体不回显输入：{body}");
        }
    }

    #[tokio::test]
    async fn detail_missing_user_is_404() {
        let err = detail(auth(), UrlPath("zaobot-no-such-user".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert!(!err.message.contains("PASSWORD-FIELD"));
    }

    #[test]
    fn upstream_failure_is_generic_and_hides_detail() {
        let err = UsersError::upstream_failure();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
        assert!(!err.message.contains("/etc/"));
        assert!(err.hint.as_deref().unwrap_or("").contains("日志"));
    }

    // ---------- 路由边界 ----------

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
        assert_eq!(resp.status(), StatusCode::OK, "测试管理员登录应成功");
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
    async fn users_routes_require_login() {
        let app = crate::build_router(state("users-auth"));
        for uri in ["/api/users", "/api/users/root"] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    #[tokio::test]
    async fn there_are_no_write_endpoints() {
        let app = crate::build_router(state("users-405"));
        let cookie = login_cookie(&app).await;

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            for uri in [
                "/api/users",
                "/api/users/root",
                "/api/users/create",
                "/api/users/delete",
            ] {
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
                    StatusCode::METHOD_NOT_ALLOWED,
                    "{method} {uri} 不该存在"
                );
            }
        }

        // 编造的子路径（改密、改组、sudoers、密钥、创建/删除）一律 404。
        for uri in [
            "/api/users/root/password",
            "/api/users/root/passwd",
            "/api/users/root/sudo",
            "/api/users/root/sudoers",
            "/api/users/root/groups",
            "/api/users/root/authorized_keys",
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
    async fn list_and_detail_ignore_query_parameters() {
        let app = crate::build_router(state("users-query"));
        let cookie = login_cookie(&app).await;

        let plain = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/users")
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
                    .uri("/api/users?sort=uid&filter=system&q=root")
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

        // 详情同样忽略查询参数；用列表里真实存在的第一个用户。
        let parsed: Value = serde_json::from_slice(&plain_body).unwrap();
        let name = parsed["items"][0]["name"].as_str().unwrap().to_string();
        let first = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/users/{name}"))
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let first_body = axum::body::to_bytes(first.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let second = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/users/{name}?sort=uid"))
                    .header("cookie", &cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        let second_body = axum::body::to_bytes(second.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(first_body, second_body);
    }

    #[tokio::test]
    async fn list_returns_read_only_shape() {
        let app = crate::build_router(state("users-shape"));
        let cookie = login_cookie(&app).await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/users")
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
        let items = body["items"].as_array().expect("items 必须是数组");
        assert_eq!(body["returned"].as_u64().unwrap(), items.len() as u64);
        assert!(body["summary"].is_object());
        for item in items {
            for key in [
                "name",
                "uid",
                "gid",
                "gecos",
                "home",
                "shell",
                "groups",
                "primary_group",
                "is_system",
                "sudo_member",
                "home_exists",
                "home_kind",
                "home_mode",
                "home_uid",
                "home_gid",
                "duplicate_name",
                "duplicate_uid",
                "uid_zero",
            ] {
                assert!(item.get(key).is_some(), "缺少字段 {key}：{item}");
            }
            assert!(item["groups"].is_array());
            assert!(item["is_system"].is_boolean());
            assert!(item["sudo_member"].is_boolean());
            assert!(
                item["home_exists"].is_boolean() || item["home_exists"].is_null(),
                "权限不足时必须允许未知：{item}"
            );
            for forbidden in [
                "password",
                "passwd",
                "shadow",
                "gshadow",
                "sudoers",
                "authorized_keys",
            ] {
                assert!(
                    item.get(forbidden).is_none(),
                    "响应不能包含字段 {forbidden}：{item}"
                );
            }
        }
    }
}
