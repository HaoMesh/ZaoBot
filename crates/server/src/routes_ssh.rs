//! SSH 安全接口：**只读**。
//!
//! ```text
//! GET /api/ssh/status   → { item: SshStatus }
//! GET /api/ssh/sessions → { available, note, sessions: [...] }
//! GET /api/ssh/logins   → { available, note, events: [...] }
//! GET /api/ssh/users    → { items: [{ name, uid, gid, home }] }
//! GET /api/ssh/keys?user= → { user, keys: [...] }
//! ```
//!
//! `users` / `keys` 同样只读：列出可管理公钥的本机账号（root + UID≥1000、
//! 真实 home、可登录 shell），并读取该用户的 `authorized_keys`。增删公钥仍然
//! 只走内置剧本，这里不提供写端点。
//!
//! 与防火墙页同一个原则：这里只回答「现在是什么状态」，不提供任何写端点。
//! 加固、改端口、增删公钥**只走内置剧本**（`ssh_harden` / `ssh_port_set` /
//! `ssh_key_add` / `ssh_key_remove`），这样每一次写入都经过参数校验、预演、
//! 审计与危险确认，并且由 `zaobot_playbook::sshconf` 统一做备份 / `sshd -t` /
//! reload / 回滚。这里开一条直连写路由，等于绕开整套回滚逻辑。
//!
//! 读取直接调用 `sshconf` 的 `status()`，不产生执行记录——读不是写，也不该
//! 在「运行记录」里留下一条什么都改不了的条目。活跃会话同理：只跑
//! `who -u --ips`（失败回退 `who -u`），不写文件、不写审计、不建 run。

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zaobot_playbook::sshconf::{SshConfigRoot, SshStatus};
use zaobot_tools::{CmdOutput, CmdSpec, CommandRunner};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 生产根固定 `/`；路径不接受请求参数。抽成函数是为了接口测试能用临时根。
/// authorized_keys 读不到（例如非 root 预览环境）时 `status()` 仍成功：
/// 公钥降级为空表，说明放在 `SshStatus::keys_error`，路由保持 200。
async fn item(root: &SshConfigRoot) -> ApiResult<SshStatus> {
    root.status().await.map_err(ApiError::internal)
}

pub async fn status(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let root = SshConfigRoot::production(state.runner.clone());
    Ok(Json(json!({ "item": item(&root).await? })))
}

/// 一条当前登录会话。字段只用于展示，全部有长度上限。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Session {
    pub user: String,
    pub tty: String,
    pub login_at: String,
    pub idle: String,
    pub pid: Option<u32>,
    pub host: Option<String>,
}

/// `who` 的固定 argv + locale。失败时尝试去掉 `--ips`（老 coreutils / busybox）。
fn who_spec(ips: bool) -> CmdSpec {
    let args: &[&str] = if ips { &["-u", "--ips"] } else { &["-u"] };
    CmdSpec::new("who")
        .args(args.iter().copied())
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .timeout(Duration::from_secs(5))
}

/// 失败原因取 stderr 首行；没有就返回 `None`，由调用方给通用文案。
fn failure_note(out: &CmdOutput) -> Option<String> {
    out.stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| clip(line, 200))
}

/// 截断到 `max` 个字符并剔除控制字符。按字符而不是字节，避免切坏 UTF-8。
fn clip(text: &str, max: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

fn is_date(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..].iter().all(u8::is_ascii_digit)
}

fn is_time(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[..2].iter().all(u8::is_ascii_digit)
        && b[3..].iter().all(u8::is_ascii_digit)
}

/// 解析 `who -u` 的一行；结构不符返回 `None`（跳过该行，不猜）。
fn parse_who_line(line: &str) -> Option<Session> {
    let toks: Vec<&str> = line.split_whitespace().collect();
    if toks.len() < 5 {
        return None;
    }

    // 从第三列开始找「日期 时间」；前面的 user / tty 固定在前两列。
    let date_at = (2..toks.len() - 1).find(|&i| is_date(toks[i]) && is_time(toks[i + 1]))?;
    let login_at = format!("{} {}", toks[date_at], toks[date_at + 1]);
    let rest = &toks[date_at + 2..];

    // `who -u` 的 idle 在时间之后：`.` / `old` / `HH:MM`，空闲时间无法判定时是 `?`。
    // 缺失视为结构不符。
    let (idle, rest) = match rest.first() {
        Some(token) if *token == "." || *token == "old" || *token == "?" || is_time(token) => {
            ((*token).to_string(), &rest[1..])
        }
        _ => return None,
    };

    // pid 紧跟在 idle 之后；允许缺失。
    let (pid, rest) = match rest.first().and_then(|t| t.parse::<u32>().ok()) {
        Some(pid) => (Some(pid), &rest[1..]),
        None => (None, rest),
    };

    // 来源取最后一个 `(host)`；IPv6 原样保留。本地控制台无注释 → None。
    let host = rest.iter().rev().find_map(|token| {
        token
            .strip_prefix('(')
            .and_then(|inner| inner.strip_suffix(')'))
            .map(|inner| clip(inner, 253))
    });

    Some(Session {
        user: clip(toks[0], 64),
        tty: clip(toks[1], 64),
        login_at: clip(&login_at, 32),
        idle: clip(&idle, 8),
        pid,
        host,
    })
}

fn parse_who(stdout: &str) -> Vec<Session> {
    stdout.lines().filter_map(parse_who_line).collect()
}

/// 先 `who -u --ips`，失败再 `who -u`；两次都失败也只降级为
/// `available=false`，不把「命令不可用」变成 500。
async fn sessions_payload(runner: Arc<dyn CommandRunner>) -> Value {
    let first = runner.exec(who_spec(true)).await;
    let first_note = match &first {
        Ok(out) if out.success() => None,
        Ok(out) => failure_note(out),
        Err(err) => Some(clip(&err.to_string(), 200)),
    };

    let output = match first {
        Ok(out) if out.success() => out,
        _ => match runner.exec(who_spec(false)).await {
            Ok(out) if out.success() => out,
            // 优先第一次的失败原因；第一次没有 stderr 时交给通用文案。
            Ok(_) | Err(_) => return unavailable(first_note),
        },
    };

    // 输出为空是合法的「当前没有会话」，与命令失败区分。
    json!({
        "available": true,
        "note": Value::Null,
        "sessions": parse_who(&output.stdout),
    })
}

fn unavailable(note: Option<String>) -> Value {
    json!({
        "available": false,
        "note": note.unwrap_or_else(|| "无法读取登录会话（who 不可用）".to_string()),
        "sessions": [],
    })
}

pub async fn sessions(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(sessions_payload(state.runner.clone()).await))
}

// ---------- C9-01：最近 SSH 登录事件（只读 journal） ----------

/// 一条 sshd 登录事件。字段只用于展示，全部有长度上限。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LoginEvent {
    pub at: String,
    pub kind: String,
    pub user: String,
    pub ip: String,
    pub port: Option<u16>,
    pub method: Option<String>,
}

/// `journalctl` 固定 argv + locale。首选按 unit 过滤；unit 不存在或非 0
/// 时回退到按 syslog 标识过滤（`-t sshd -t sshd-session`）。
fn journal_spec(fallback: bool) -> CmdSpec {
    let args: &[&str] = if fallback {
        &[
            "-t",
            "sshd",
            "-t",
            "sshd-session",
            "--no-pager",
            "-o",
            "short-iso",
            "-n",
            "500",
        ]
    } else {
        &[
            "-u",
            "ssh.service",
            "-u",
            "sshd.service",
            "--no-pager",
            "-o",
            "short-iso",
            "-n",
            "500",
        ]
    };
    CmdSpec::new("journalctl")
        .args(args.iter().copied())
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .timeout(Duration::from_secs(10))
}

/// journal `short-iso` 的时间戳：以 `YYYY-MM-DDTHH:MM:SS` 开头
/// （后面可接时区 / 微秒）。按空格分隔的 token 判断。
fn is_iso_timestamp(token: &str) -> bool {
    let b = token.as_bytes();
    b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[14..16].iter().all(u8::is_ascii_digit)
        && b[17..19].iter().all(u8::is_ascii_digit)
}

/// 解析一行 sshd 登录记录；结构不符返回 `None`（跳过该行，不猜）。
///
/// 形如（journal `short-iso`）：
/// `2026-12-05T02:07:45+0800 host sshd[123]: Accepted publickey for root from 192.168.5.10 port 52344 ssh2`
/// `2026-12-05T02:08:01+0800 host sshd[124]: Failed password for invalid user admin from 203.0.113.9 port 40000 ssh2`
fn parse_login_line(line: &str) -> Option<LoginEvent> {
    let at = line
        .split_whitespace()
        .find(|token| is_iso_timestamp(token))?;

    // 只认 sshd 自己打的 `Accepted` / `Failed` 行。
    let (kind, rest) = if let Some(idx) = line.find("Accepted ") {
        ("success", &line[idx + "Accepted ".len()..])
    } else {
        let idx = line.find("Failed ")?;
        ("failed", &line[idx + "Failed ".len()..])
    };

    let for_at = rest.find(" for ")?;
    let method = rest[..for_at]
        .split_whitespace()
        .next()
        .map(|token| clip(token, 32));
    let rest = &rest[for_at + " for ".len()..];

    // `Failed ... for invalid user <user> from ...`：前缀不是用户名本身。
    let rest = if kind == "failed" {
        rest.strip_prefix("invalid user ").unwrap_or(rest)
    } else {
        rest
    };

    let from_at = rest.find(" from ")?;
    let user = rest[..from_at].split_whitespace().next()?;
    let rest = &rest[from_at + " from ".len()..];

    let ip_token = rest.split_whitespace().next()?;
    // 非法 IP（含被截断的 IPv6）整条丢弃；合法但保留原文展示。
    ip_token.parse::<IpAddr>().ok()?;
    let port = rest
        .split_once(" port ")
        .and_then(|(_, tail)| tail.split_whitespace().next())
        .and_then(|value| value.parse::<u16>().ok());

    Some(LoginEvent {
        at: clip(at, 40),
        kind: kind.to_string(),
        user: clip(user, 64),
        ip: clip(ip_token, 45),
        port,
        method,
    })
}

/// journal 输出是旧→新；API 要最新在前，最多 20 条。坏行逐条跳过。
fn parse_login_events(stdout: &str) -> Vec<LoginEvent> {
    let mut events: Vec<LoginEvent> = stdout.lines().filter_map(parse_login_line).collect();
    events.reverse();
    events.truncate(20);
    events
}

/// 先按 unit 过滤，失败再按 syslog 标识过滤；两次都失败也只降级为
/// `available=false`，不把「journal 不可用」变成 500。
async fn logins_payload(runner: Arc<dyn CommandRunner>) -> Value {
    let first = runner.exec(journal_spec(false)).await;
    let first_note = match &first {
        Ok(out) if out.success() => None,
        Ok(out) => failure_note(out),
        Err(err) => Some(clip(&err.to_string(), 200)),
    };

    let output = match first {
        Ok(out) if out.success() => out,
        _ => match runner.exec(journal_spec(true)).await {
            Ok(out) if out.success() => out,
            // 优先第一次的失败原因；第一次没有 stderr 时交给通用文案。
            Ok(_) | Err(_) => return logins_unavailable(first_note),
        },
    };

    // 输出为空是合法的「journal 里没有 sshd 登录行」，与命令失败区分。
    json!({
        "available": true,
        "note": Value::Null,
        "events": parse_login_events(&output.stdout),
    })
}

fn logins_unavailable(note: Option<String>) -> Value {
    json!({
        "available": false,
        "note": note.unwrap_or_else(|| "无法读取 SSH 登录事件（journalctl 不可用）".to_string()),
        "events": [],
    })
}

pub async fn logins(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    Ok(Json(logins_payload(state.runner.clone()).await))
}

// ---------- C17-02：多用户公钥（只读） ----------

/// `GET /api/ssh/users` 的 payload。顺序由 `list_users()` 保证：
/// root 在前，其余按 name 升序。
fn users_payload(root: &SshConfigRoot) -> Result<Value, String> {
    let items: Vec<Value> = root
        .list_users()?
        .into_iter()
        .map(|user| {
            json!({
                "name": user.name,
                "uid": user.uid,
                "gid": user.gid,
                "home": user.home,
            })
        })
        .collect();
    Ok(json!({ "items": items }))
}

/// 缺省 / 空串 / 全空白都按 root（与剧本 `user` 参数的默认值一致）。
fn effective_user(raw: Option<&str>) -> String {
    match raw.map(str::trim) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => "root".to_string(),
    }
}

/// `GET /api/ssh/keys?user=` 的查询参数。缺失或空串按 root。
#[derive(Debug, Deserialize)]
pub struct KeysQuery {
    user: Option<String>,
}

/// `GET /api/ssh/keys?user=` 的 payload。用户侧的问题（未知账号、系统账号、
/// 软链）由 `keys_for` 返回；空 user 在这里落成 root。
fn keys_payload(root: &SshConfigRoot, user: &str) -> Result<Value, String> {
    let user = effective_user(Some(user));
    let keys = root.keys_for(&user)?;
    Ok(json!({ "user": user, "keys": keys }))
}

/// 错误映射：先单独做用户侧校验——失败是 400（原因可读）；校验通过后的
/// 读取失败才是 500，不把权限问题伪装成「用户不存在」。
fn keys_result(root: &SshConfigRoot, user: Option<&str>) -> ApiResult<Value> {
    let user = effective_user(user);
    root.key_path_for(&user).map_err(ApiError::BadRequest)?;
    keys_payload(root, &user).map_err(ApiError::internal)
}

pub async fn users(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let root = SshConfigRoot::production(state.runner.clone());
    Ok(Json(users_payload(&root).map_err(ApiError::internal)?))
}

pub async fn keys(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<KeysQuery>,
) -> ApiResult<Json<Value>> {
    let root = SshConfigRoot::production(state.runner.clone());
    Ok(Json(keys_result(&root, query.user.as_deref())?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_tools::{CmdOutput, MockRunner};

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyBlob admin@test";

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    fn temp_root(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("zaobot-ssh-route-{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/ssh")).unwrap();
        std::fs::create_dir_all(root.join("root/.ssh")).unwrap();
        root
    }

    fn cfg(root: &Path, runner: &Arc<MockRunner>) -> SshConfigRoot {
        let runner: Arc<dyn zaobot_tools::CommandRunner> = runner.clone();
        SshConfigRoot::new(root, runner)
    }

    #[tokio::test]
    async fn status_returns_the_interface_shape() {
        let root = temp_root("shape");
        std::fs::write(
            root.join("etc/ssh/sshd_config"),
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        )
        .unwrap();
        std::fs::write(root.join("root/.ssh/authorized_keys"), format!("{KEY}\n")).unwrap();
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "sshd",
                    &["-T"],
                    CmdOutput::ok(
                        "port 2222\npermitrootlogin no\n\
                         passwordauthentication no\npubkeyauthentication yes\n",
                    ),
                )
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );

        let s = item(&cfg(&root, &runner)).await.unwrap();
        assert_eq!(s.service, "ssh");
        assert_eq!(s.port, 2222);
        assert_eq!(s.permit_root_login, "no");
        assert_eq!(s.password_authentication, "no");
        assert_eq!(s.pubkey_authentication, "yes");
        assert!(s.config_file.ends_with("/etc/ssh/sshd_config"));
        assert!(!s.dropin_used);
        assert_eq!(s.keys, vec![KEY.to_string()]);
        assert!(s.keys_error.is_none());
        // JSON item 里正常状态必须是 keys_error: null，而不是缺字段。
        let payload = serde_json::to_value(&s).unwrap();
        assert_eq!(payload["keys_error"], Value::Null);
        assert_eq!(s.source, "sshd -T");
    }

    #[tokio::test]
    async fn status_falls_back_to_config_when_sshd_t_fails() {
        let root = temp_root("fallback");
        std::fs::write(
            root.join("etc/ssh/sshd_config"),
            "Port 2222\nPasswordAuthentication no\nPermitRootLogin no\n",
        )
        .unwrap();
        let runner = Arc::new(MockRunner::new()); // sshd 不可用

        let s = item(&cfg(&root, &runner)).await.unwrap();
        assert_eq!(s.source, "config");
        assert_eq!(s.port, 2222);
        assert_eq!(s.password_authentication, "no");
        assert_eq!(s.permit_root_login, "no");
        assert!(s.keys.is_empty());
        assert!(s.keys_error.is_none(), "没有 authorized_keys 文件不算错误");
    }

    /// authorized_keys 读不出来（权限、软链、损坏）时接口仍 200：
    /// 服务/配置字段正常，keys 为空，keys_error 带一条短说明。
    #[tokio::test]
    async fn status_succeeds_with_unreadable_authorized_keys() {
        let root = temp_root("keys-unreadable");
        std::fs::write(
            root.join("etc/ssh/sshd_config"),
            "Port 2222\nPasswordAuthentication yes\n",
        )
        .unwrap();
        // 目录占住 authorized_keys 路径：路径合法、不是软链，但读不出文本。
        std::fs::remove_file(root.join("root/.ssh/authorized_keys")).ok();
        std::fs::create_dir_all(root.join("root/.ssh/authorized_keys")).unwrap();

        let s = item(&cfg(&root, &Arc::new(MockRunner::new())))
            .await
            .expect("公钥读不到不能把状态接口变成 500");
        assert_eq!(s.source, "config");
        assert_eq!(s.port, 2222);
        assert_eq!(s.password_authentication, "yes");
        assert!(s.keys.is_empty());

        let note = s.keys_error.as_deref().expect("必须带 keys_error");
        assert!(!note.is_empty());
        assert!(note.chars().count() <= 200, "提示必须有长度上限：{note}");
        assert!(!note.chars().any(char::is_control), "提示必须剔除控制字符");
        let payload = serde_json::to_value(&s).unwrap();
        assert!(
            payload["keys_error"].as_str().is_some(),
            "JSON item 必须带 keys_error：{payload}"
        );
    }

    #[tokio::test]
    async fn status_failure_explains_both_ways() {
        let root = temp_root("failure");
        // 没有 sshd_config，也没有 sshd
        let err = item(&cfg(&root, &Arc::new(MockRunner::new())))
            .await
            .unwrap_err();
        let msg = match err {
            ApiError::Internal(msg) => msg,
            other => panic!("应为 Internal：{other:?}"),
        };
        assert!(msg.contains("sshd -T"), "{msg}");
        assert!(msg.contains("sshd_config"), "{msg}");
    }

    #[tokio::test]
    async fn ssh_status_route_requires_login() {
        let app = crate::build_router(state("ssh-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/ssh/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    /// 没有写端点：POST /api/ssh/status 必须是 405，而不是某个隐藏的写接口。
    #[tokio::test]
    async fn post_ssh_status_is_method_not_allowed() {
        let app = crate::build_router(state("ssh-405"));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/ssh/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    /// 只读路由不产生执行记录：item 直接调用 sshconf，不经过 engine。
    #[tokio::test]
    async fn status_does_not_create_a_run_record() {
        let root = temp_root("no-run");
        std::fs::write(
            root.join("etc/ssh/sshd_config"),
            "Port 22\nPasswordAuthentication yes\n",
        )
        .unwrap();
        let st = state("ssh-no-run");
        let before = st.db.list_runs(10).unwrap().len();
        let _ = item(&cfg(&root, &Arc::new(MockRunner::new()))).await;
        assert_eq!(st.db.list_runs(10).unwrap().len(), before);
    }

    // ---------- C5-01：SSH 活跃会话 ----------

    const WHO_OUT: &str = "\
root     pts/0        2026-12-04 23:12   .          1234 (192.168.5.10)
root     pts/1        2026-12-04 23:12   old        1235 (host.example)
root     pts/2        2026-12-04 23:12   00:05      1236
admin    pts/3        2026-12-04 22:50   .          1237 (2001:db8::1)
";

    /// 路由测试要能登录，所以这里建一个用户；执行器换成桩。
    fn state_with_runner(name: &str, runner: Arc<MockRunner>) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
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

    async fn get_sessions(app: &axum::Router, cookie: &str) -> Value {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/sessions")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn sessions_route_requires_login() {
        let app = crate::build_router(state("ssh-sessions-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/sessions")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn parse_who_reads_every_field() {
        let rows = parse_who(WHO_OUT);
        assert_eq!(rows.len(), 4);

        assert_eq!(rows[0].user, "root");
        assert_eq!(rows[0].tty, "pts/0");
        assert_eq!(rows[0].login_at, "2026-12-04 23:12");
        assert_eq!(rows[0].idle, ".");
        assert_eq!(rows[0].pid, Some(1234));
        assert_eq!(rows[0].host.as_deref(), Some("192.168.5.10"));

        assert_eq!(rows[1].idle, "old");
        assert_eq!(rows[1].host.as_deref(), Some("host.example"));

        // 无注释（本地控制台 / 无来源）→ host=null，但 pid 仍在。
        assert_eq!(rows[2].idle, "00:05");
        assert_eq!(rows[2].pid, Some(1236));
        assert_eq!(rows[2].host, None);

        // IPv6 原样保留。
        assert_eq!(rows[3].user, "admin");
        assert_eq!(rows[3].host.as_deref(), Some("2001:db8::1"));
    }

    #[tokio::test]
    async fn parse_who_accepts_three_idle_forms() {
        let rows = parse_who(
            "a pts/0 2026-12-04 23:12 . 1 (h1)\n\
             b pts/1 2026-12-04 23:12 old 2 (h2)\n\
             c pts/2 2026-12-04 23:12 00:05 3 (h3)\n",
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter().map(|r| r.idle.as_str()).collect::<Vec<_>>(),
            vec![".", "old", "00:05"]
        );
    }

    /// GNU `who -u` 无法判定空闲时间时输出 `?`；不能把这类会话当成畸形行吞掉。
    #[tokio::test]
    async fn parse_who_accepts_unknown_idle_marker() {
        let rows = parse_who("root pts/4 2026-12-04 23:12 ? 1238 (10.0.0.8)\n");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].idle, "?");
        assert_eq!(rows[0].pid, Some(1238));
        assert_eq!(rows[0].host.as_deref(), Some("10.0.0.8"));
    }

    #[tokio::test]
    async fn sessions_falls_back_when_ips_is_rejected() {
        let runner = Arc::new(MockRunner::new().stub_seq(
            "who",
            vec![
                CmdOutput::fail(1, "who: unrecognized option '--ips'"),
                CmdOutput::ok(WHO_OUT),
            ],
        ));
        let app = crate::build_router(state_with_runner("ssh-sessions-fallback", runner.clone()));
        let cookie = login_cookie(&app).await;

        let body = get_sessions(&app, &cookie).await;
        assert_eq!(body["available"], true);
        assert_eq!(body["note"], Value::Null);
        assert_eq!(body["sessions"].as_array().unwrap().len(), 4);

        let specs = runner.specs();
        assert_eq!(specs.len(), 2, "两次调用都必须被记录");
        assert_eq!(specs[0].args, vec!["-u", "--ips"]);
        assert_eq!(specs[1].args, vec!["-u"]);
    }

    #[tokio::test]
    async fn sessions_degrades_when_who_fails_twice() {
        let runner = Arc::new(MockRunner::new().stub_seq(
            "who",
            vec![
                CmdOutput::fail(1, "who: unrecognized option '--ips'"),
                CmdOutput::fail(1, ""),
            ],
        ));
        let app = crate::build_router(state_with_runner("ssh-sessions-fail", runner));
        let cookie = login_cookie(&app).await;

        // 不是 500：请求本身成功，只把 available 置 false。
        let body = get_sessions(&app, &cookie).await;
        assert_eq!(body["available"], false);
        assert_eq!(body["sessions"], json!([]));
        let note = body["note"].as_str().unwrap();
        assert!(!note.is_empty());
        assert!(note.contains("unrecognized option"), "{note}");
    }

    #[tokio::test]
    async fn sessions_uses_fixed_argv_and_locale() {
        let runner =
            Arc::new(MockRunner::new().stub_args("who", &["-u", "--ips"], CmdOutput::ok(WHO_OUT)));
        let app = crate::build_router(state_with_runner("ssh-sessions-argv", runner.clone()));
        let cookie = login_cookie(&app).await;
        let _ = get_sessions(&app, &cookie).await;

        let specs = runner.specs();
        assert_eq!(specs.len(), 1);
        let spec = &specs[0];
        assert_eq!(spec.program, "who");
        assert_eq!(spec.args, vec!["-u", "--ips"]);
        assert_eq!(spec.timeout, Duration::from_secs(5));
        assert!(
            spec.env.contains(&("LC_ALL".to_string(), "C".to_string())),
            "env 必须固定 locale：{:?}",
            spec.env
        );
        assert!(
            spec.env.contains(&("LANG".to_string(), "C".to_string())),
            "env 必须固定 locale：{:?}",
            spec.env
        );
        // 禁止 shell 包装：既没有 `sh -c`，也没有任何 `-c` 参数。
        assert!(specs.iter().all(|s| s.program != "sh"));
        assert!(specs.iter().all(|s| !s.args.iter().any(|a| a == "-c")));
    }

    #[tokio::test]
    async fn parse_who_skips_malformed_lines() {
        let rows = parse_who(
            "\n\
             \u{1}\u{2}\n\
             root pts/9 2026-12-04\n\
             bogus line without anything\n\
             root pts/9 2026/12/04 23:12 . 1 (h)\n\
             root pts/9 2026-12-04 23:12 . 12 (h)\n",
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].user, "root");
        assert_eq!(rows[0].pid, Some(12));
        assert_eq!(rows[0].host.as_deref(), Some("h"));
    }

    #[tokio::test]
    async fn parse_who_truncates_and_strips_control_chars() {
        let user = "u".repeat(80);
        let tty = format!("\u{1}{}", "t".repeat(80));
        let host = "h".repeat(300);
        let line = format!("{user} {tty} 2026-12-04 23:12 . 42 ({host})\n");

        let rows = parse_who(&line);
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.user.chars().count(), 64);
        assert_eq!(row.tty.chars().count(), 64);
        assert_eq!(row.host.as_deref().unwrap().chars().count(), 253);
        for field in [
            row.user.as_str(),
            row.tty.as_str(),
            row.login_at.as_str(),
            row.idle.as_str(),
            row.host.as_deref().unwrap(),
        ] {
            assert!(!field.chars().any(char::is_control), "控制字符未剔除");
        }
    }

    #[tokio::test]
    async fn sessions_empty_output_means_no_sessions() {
        let runner =
            Arc::new(MockRunner::new().stub_args("who", &["-u", "--ips"], CmdOutput::ok("")));
        let app = crate::build_router(state_with_runner("ssh-sessions-empty", runner));
        let cookie = login_cookie(&app).await;

        let body = get_sessions(&app, &cookie).await;
        assert_eq!(body["available"], true);
        assert_eq!(body["note"], Value::Null);
        assert_eq!(body["sessions"], json!([]));
    }

    // ---------- C9-01：最近 SSH 登录事件 ----------

    const SSH_LOGINS: &str = "\
2026-12-05T02:07:45+0800 host sshd[123]: Accepted publickey for root from 192.168.5.10 port 52344 ssh2: ED25519 SHA256:abc
2026-12-05T02:08:01+0800 host sshd[124]: Failed password for invalid user admin from 203.0.113.9 port 40000 ssh2
";

    async fn get_logins(app: &axum::Router, cookie: &str) -> Value {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/logins")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn logins_route_requires_login() {
        let app = crate::build_router(state("ssh-logins-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/logins")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn parse_login_reads_accepted_publickey() {
        let events = parse_login_events(
            "2026-12-05T02:07:45+0800 host sshd[123]: Accepted publickey for root \
             from 192.168.5.10 port 52344 ssh2: ED25519 SHA256:abc\n",
        );
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.at, "2026-12-05T02:07:45+0800");
        assert_eq!(event.kind, "success");
        assert_eq!(event.user, "root");
        assert_eq!(event.ip, "192.168.5.10");
        assert_eq!(event.port, Some(52344));
        assert_eq!(event.method.as_deref(), Some("publickey"));
    }

    #[tokio::test]
    async fn parse_login_reads_failed_and_invalid_user() {
        let events = parse_login_events(
            "2026-12-05T02:08:01+0800 host sshd[124]: Failed password for invalid user admin \
             from 203.0.113.9 port 40000 ssh2\n\
             2026-12-05T02:08:02+0800 host sshd[125]: Failed publickey for deploy \
             from 198.51.100.7 port 22 ssh2\n",
        );
        assert_eq!(events.len(), 2);

        // 没有 `invalid user` 前缀时，用户名紧跟在 `for ` 后；它更新，排在前。
        assert_eq!(events[0].kind, "failed");
        assert_eq!(events[0].user, "deploy");

        assert_eq!(events[1].kind, "failed");
        assert_eq!(events[1].user, "admin");
        assert_eq!(events[1].method.as_deref(), Some("password"));
        assert_eq!(events[1].ip, "203.0.113.9");
        assert_eq!(events[1].port, Some(40000));
    }

    #[tokio::test]
    async fn parse_login_keeps_ipv6_source() {
        let events = parse_login_events(
            "2026-12-05T02:09:00+0800 host sshd[126]: Accepted password for admin \
             from 2001:db8::1 port 41000 ssh2\n",
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].ip, "2001:db8::1");
        assert_eq!(events[0].port, Some(41000));
    }

    #[tokio::test]
    async fn parse_login_skips_malformed_lines() {
        let events = parse_login_events(
            "\n\
             \u{1}\u{2}\n\
             not a journal line\n\
             2026-12-05T02:10:00+0800 host sshd[1]: Accepted publickey for root \
             from not-an-ip port 22 ssh2\n\
             2026-12-05T02:10:01+0800 host sshd[2]: Accepted publickey for root \
             from 2001:db8::zz port 22 ssh2\n\
             Accepted publickey for root from 10.0.0.2 port 22 ssh2\n\
             2026-12-05T02:10:02+0800 host sshd[3]: some unrelated message\n\
             2026-12-05T02:10:03+0800 host sshd[4]: Accepted publickey for root \
             from 10.0.0.5 ssh2\n\
             2026-12-05T02:10:04+0800 host sshd[5]: Accepted publickey for root \
             from 10.0.0.1 port 22 ssh2\n",
        );
        assert_eq!(events.len(), 2);

        // 没有 port 字段仍保留，port=null。
        assert_eq!(events[1].ip, "10.0.0.5");
        assert_eq!(events[1].port, None);
        assert_eq!(events[0].ip, "10.0.0.1");
        assert_eq!(events[0].port, Some(22));
    }

    #[tokio::test]
    async fn parse_login_newest_first_and_caps_twenty() {
        let mut stdout = String::new();
        for i in 0..25 {
            stdout.push_str(&format!(
                "2026-12-05T02:00:{i:02}+0800 host sshd[{i}]: Accepted publickey for u{i} \
                 from 10.0.0.{i} port {i}\n"
            ));
        }

        let events = parse_login_events(&stdout);
        assert_eq!(events.len(), 20);
        assert_eq!(events[0].user, "u24", "最新一条必须在前");
        assert_eq!(events[19].user, "u5", "只保留最新的 20 条");
    }

    #[tokio::test]
    async fn parse_login_truncates_and_strips_control_chars() {
        let user = format!("\u{1}{}", "u".repeat(80));
        let method = format!("\u{1}{}", "m".repeat(50));
        let line = format!(
            "2026-12-05T02:11:00+0800 host sshd[9]: Accepted {method} for {user} \
             from 10.0.0.9 port 22 ssh2\n"
        );

        let events = parse_login_events(&line);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.user.chars().count(), 64);
        assert_eq!(event.method.as_deref().unwrap().chars().count(), 32);
        for field in [
            event.at.as_str(),
            event.user.as_str(),
            event.ip.as_str(),
            event.method.as_deref().unwrap(),
        ] {
            assert!(!field.chars().any(char::is_control), "控制字符未剔除");
        }
    }

    #[tokio::test]
    async fn logins_falls_back_to_syslog_ident_match() {
        let runner = Arc::new(MockRunner::new().stub_seq(
            "journalctl",
            vec![
                CmdOutput::fail(1, "No journal files were found."),
                CmdOutput::ok(SSH_LOGINS),
            ],
        ));
        let app = crate::build_router(state_with_runner("ssh-logins-fallback", runner.clone()));
        let cookie = login_cookie(&app).await;

        let body = get_logins(&app, &cookie).await;
        assert_eq!(body["available"], true);
        assert_eq!(body["note"], Value::Null);
        let events = body["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        // journal 旧→新，反转后最新（Failed）在前。
        assert_eq!(events[0]["kind"], "failed");
        assert_eq!(events[0]["user"], "admin");
        assert_eq!(events[0]["ip"], "203.0.113.9");
        assert_eq!(events[0]["port"], 40000);
        assert_eq!(events[0]["method"], "password");
        assert_eq!(events[1]["kind"], "success");

        let specs = runner.specs();
        assert_eq!(specs.len(), 2, "首选与回退都必须被记录");
        assert_eq!(specs[0].args[0], "-u");
        assert!(specs[1].args.contains(&"-t".to_string()));
        assert!(specs[1].args.contains(&"sshd-session".to_string()));
    }

    #[tokio::test]
    async fn logins_degrades_when_journalctl_fails_twice() {
        let runner = Arc::new(MockRunner::new().stub_seq(
            "journalctl",
            vec![
                CmdOutput::fail(1, "No journal files were found."),
                CmdOutput::fail(1, "no match"),
            ],
        ));
        let app = crate::build_router(state_with_runner("ssh-logins-fail", runner));
        let cookie = login_cookie(&app).await;

        // 不是 500：请求本身成功，只把 available 置 false。
        let body = get_logins(&app, &cookie).await;
        assert_eq!(body["available"], false);
        assert_eq!(body["events"], json!([]));
        let note = body["note"].as_str().unwrap();
        assert!(!note.is_empty());
        assert!(note.contains("No journal files"), "{note}");
    }

    #[tokio::test]
    async fn logins_empty_output_means_no_events() {
        let runner =
            Arc::new(MockRunner::new().stub_args("journalctl", &["-u"], CmdOutput::ok("")));
        let app = crate::build_router(state_with_runner("ssh-logins-empty", runner));
        let cookie = login_cookie(&app).await;

        let body = get_logins(&app, &cookie).await;
        assert_eq!(body["available"], true);
        assert_eq!(body["note"], Value::Null);
        assert_eq!(body["events"], json!([]));
    }

    #[tokio::test]
    async fn logins_uses_fixed_argv_and_locale() {
        let runner = Arc::new(MockRunner::new().stub_args(
            "journalctl",
            &["-u", "ssh.service"],
            CmdOutput::ok(""),
        ));
        let app = crate::build_router(state_with_runner("ssh-logins-argv", runner.clone()));
        let cookie = login_cookie(&app).await;
        let _ = get_logins(&app, &cookie).await;

        let specs = runner.specs();
        assert_eq!(specs.len(), 1);
        let spec = &specs[0];
        assert_eq!(spec.program, "journalctl");
        assert_eq!(
            spec.args,
            vec![
                "-u",
                "ssh.service",
                "-u",
                "sshd.service",
                "--no-pager",
                "-o",
                "short-iso",
                "-n",
                "500"
            ]
        );
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert!(
            spec.env.contains(&("LC_ALL".to_string(), "C".to_string())),
            "env 必须固定 locale：{:?}",
            spec.env
        );
        assert!(
            spec.env.contains(&("LANG".to_string(), "C".to_string())),
            "env 必须固定 locale：{:?}",
            spec.env
        );
        // 禁止 shell 包装：既没有 `sh -c`，也没有任何 `-c` 参数。
        assert!(specs.iter().all(|s| s.program != "sh"));
        assert!(specs.iter().all(|s| !s.args.iter().any(|a| a == "-c")));
    }

    // ---------- C17-02：多用户公钥 ----------

    /// root + 两个正常用户 + 系统 / nologin / home 缺失用户。
    const PASSWD_MULTI: &str = "\
root:x:0:0:root:/root:/bin/bash
alice:x:1003:1003:Alice:/home/alice:/bin/bash
bob:x:1000:1000:Bob:/home/bob:/bin/bash
sys:x:999:999:System:/home/sys:/bin/bash
nologin:x:1001:1001:No Login:/home/nologin:/usr/sbin/nologin
ghost:x:1002:1002:Ghost:/home/ghost:/bin/bash
";

    const ALICE_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAliceKeyBlob alice@test";

    /// 写 `<root>/etc/passwd`，并按 `homes`（passwd 里的绝对路径）建目录。
    fn users_root(tag: &str, passwd: &str, homes: &[&str]) -> PathBuf {
        let root = temp_root(tag);
        std::fs::write(root.join("etc/passwd"), passwd).unwrap();
        for home in homes {
            std::fs::create_dir_all(root.join(home.trim_start_matches('/'))).unwrap();
        }
        root
    }

    #[test]
    fn users_payload_lists_root_and_real_login_users_root_first() {
        let root = users_root(
            "users-list",
            PASSWD_MULTI,
            &[
                "/root",
                "/home/alice",
                "/home/bob",
                "/home/sys",
                "/home/nologin",
            ],
        );
        let cfg = cfg(&root, &Arc::new(MockRunner::new()));
        let payload = users_payload(&cfg).unwrap();
        let items = payload["items"].as_array().unwrap();

        let names: Vec<&str> = items
            .iter()
            .map(|item| item["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["root", "alice", "bob"]);
        assert_eq!(
            items[0],
            json!({"name": "root", "uid": 0, "gid": 0, "home": "/root"})
        );
        assert_eq!(items[1]["uid"], 1003);
        assert_eq!(items[1]["gid"], 1003);
        assert_eq!(items[1]["home"], "/home/alice");
        assert_eq!(items[2]["uid"], 1000);
    }

    #[test]
    fn users_payload_without_passwd_is_empty_not_error() {
        let root = temp_root("users-no-passwd");
        let cfg = cfg(&root, &Arc::new(MockRunner::new()));
        let payload = users_payload(&cfg).unwrap();
        assert_eq!(payload["items"], json!([]));
    }

    #[test]
    fn keys_payload_reads_root_and_regular_user() {
        let root = users_root("keys-read", PASSWD_MULTI, &["/root", "/home/alice"]);
        std::fs::write(root.join("root/.ssh/authorized_keys"), format!("{KEY}\n")).unwrap();
        std::fs::create_dir_all(root.join("home/alice/.ssh")).unwrap();
        std::fs::write(
            root.join("home/alice/.ssh/authorized_keys"),
            format!("# comment\n{ALICE_KEY}\n"),
        )
        .unwrap();
        let cfg = cfg(&root, &Arc::new(MockRunner::new()));

        let payload = keys_payload(&cfg, "root").unwrap();
        assert_eq!(payload["user"], "root");
        assert_eq!(payload["keys"], json!([KEY]));

        let payload = keys_payload(&cfg, "alice").unwrap();
        assert_eq!(payload["user"], "alice");
        assert_eq!(payload["keys"], json!([ALICE_KEY]));
    }

    #[test]
    fn keys_payload_rejects_unknown_and_system_users() {
        let root = users_root(
            "keys-bad-user",
            PASSWD_MULTI,
            &["/root", "/home/alice", "/home/sys", "/home/nologin"],
        );
        let cfg = cfg(&root, &Arc::new(MockRunner::new()));

        for user in ["nobody", "sys", "nologin", "ghost", "../etc/passwd"] {
            assert!(keys_payload(&cfg, user).is_err(), "`{user}` 不应能读公钥");
            match keys_result(&cfg, Some(user)) {
                Err(ApiError::BadRequest(msg)) => assert!(!msg.is_empty()),
                other => panic!("`{user}` 应为 400：{other:?}"),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn keys_payload_rejects_symlinked_ssh_and_authorized_keys() {
        let root = users_root(
            "keys-symlink",
            PASSWD_MULTI,
            &["/root", "/home/alice", "/home/bob"],
        );
        // alice：`.ssh` 是软链。
        let outside = root.join("outside-ssh");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("home/alice/.ssh")).unwrap();

        // bob：`authorized_keys` 是软链。
        std::fs::create_dir_all(root.join("home/bob/.ssh")).unwrap();
        let target = root.join("outside-keys");
        std::fs::write(&target, format!("{KEY}\n")).unwrap();
        std::os::unix::fs::symlink(&target, root.join("home/bob/.ssh/authorized_keys")).unwrap();

        let cfg = cfg(&root, &Arc::new(MockRunner::new()));
        for user in ["alice", "bob"] {
            let err = keys_payload(&cfg, user).unwrap_err();
            assert!(err.contains("软链"), "{user}: {err}");
            assert!(
                matches!(keys_result(&cfg, Some(user)), Err(ApiError::BadRequest(_))),
                "{user} 的软链应为 400"
            );
        }
    }

    #[test]
    fn keys_payload_empty_user_defaults_to_root() {
        let root = users_root("keys-empty-user", PASSWD_MULTI, &["/root", "/home/alice"]);
        std::fs::write(root.join("root/.ssh/authorized_keys"), format!("{KEY}\n")).unwrap();
        let cfg = cfg(&root, &Arc::new(MockRunner::new()));

        for raw in ["", "   "] {
            let payload = keys_payload(&cfg, raw).unwrap();
            assert_eq!(payload["user"], "root");
            assert_eq!(payload["keys"], json!([KEY]));
        }
    }

    #[test]
    fn keys_read_failure_maps_to_internal_not_bad_request() {
        let root = users_root("keys-read-fail", PASSWD_MULTI, &["/root", "/home/alice"]);
        // authorized_keys 是目录：路径合法、不是软链，但读不出来 → 500。
        std::fs::create_dir_all(root.join("home/alice/.ssh/authorized_keys")).unwrap();
        let cfg = cfg(&root, &Arc::new(MockRunner::new()));

        match keys_result(&cfg, Some("alice")) {
            Err(ApiError::Internal(msg)) => assert!(!msg.is_empty()),
            other => panic!("读取失败应为 500：{other:?}"),
        }
    }

    #[tokio::test]
    async fn ssh_users_route_requires_login() {
        let app = crate::build_router(state("ssh-users-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/users")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn ssh_keys_route_requires_login() {
        let app = crate::build_router(state("ssh-keys-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/keys?user=root")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn keys_route_maps_unknown_user_to_bad_request() {
        let app = crate::build_router(state_with_runner(
            "ssh-keys-400",
            Arc::new(MockRunner::new()),
        ));
        let cookie = login_cookie(&app).await;
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/ssh/keys?user=c17-no-such-user")
                    .header("cookie", cookie)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }
}
