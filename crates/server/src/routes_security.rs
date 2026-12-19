//! 面板自身的安全检查 + `/api/security`。
//!
//! 机器层（SSH / 端口 / 防火墙）由 `zaobot_discover::security` 负责，这里只补
//! 那一层**看不到**的东西：master.key 与 zaobot.db 的权限、面板监听的地址、
//! 当前用户是不是还在用初始密码、有没有人在爆破。
//!
//! 这些数据在 `Config` 和 `Db` 里，而 `crates/discover` 故意不依赖 `core`，
//! 所以只能放在 server 层做，最后把两层合并成一个响应。
//!
//! 两处有讲究的地方：
//!
//! 1. **「初始密码 + 公网监听」只报一条 High**。再补一条 Medium「公网监听」
//!    会让「高危 1 项」变成「高危 1 项 + 中危 1 项」，把真正的信号稀释掉。
//!    代码里是 `if default_password { ... } else if public { ... }`，不是两个
//!    独立的 if——这个顺序就是判据本身。
//! 2. **必须缓存，而且是 stale-while-revalidate**。扫描要跑 `ss` / `ufw` /
//!    读多个配置文件，几百毫秒；前端会轮询。缓存机器层结果 60 秒；过期后
//!    先返回旧报告、只让一个后台任务刷新，绝不把 `/api/overview` 这类长组
//!    请求卡在扫描上。`?refresh=1` 仍能强制刷新，但同一进程 10 秒内只认一次，
//!    避免一个登录会话连续点刷新把扫描排成队。面板层每次现算，读两个
//!    metadata 是微秒级，缓存它反而会把「刚改完权限」的状态藏起来。

use axum::Json;
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use zaobot_core::model::Identity;
use zaobot_discover::security::{Finding, SecurityReport, Severity};
use zaobot_tools::CommandRunner;

use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::state::AppState;

/// 机器层扫描的缓存时长。比前端轮询间隔长一个量级，又不至于让
/// 「刚关掉防火墙」迟迟不反映出来。
const CACHE_TTL_SECS: i64 = 60;

/// 强制刷新的最小间隔。同一进程 10 秒内只认一次 `?refresh=1`，其余请求
/// 直接返回缓存并带 `refresh_skipped` 说明，避免刷新按钮被连点成扫描队列。
const REFRESH_MIN_INTERVAL_SECS: i64 = 10;

/// 近 24 小时登录失败多少次算「正在被爆破」。20 次以上不像手误。
const LOGIN_FAIL_THRESHOLD: usize = 20;

/// 24 小时。
const DAY_SECS: i64 = 86_400;

// ---------------------------------------------------------------------------
// 缓存
// ---------------------------------------------------------------------------
//
// 用模块级 static 而不是 `AppState` 字段：`AppState` 在四个 crate 之间共享，
// 为一次扫描结果给它加字段，收益不抵扩散面。键是数据目录——同一个进程里
// 只有一个面板实例会命中同一个键，单测各用各的临时目录，互不串味。
//
// 两把锁分工明确：
//
// - `CACHE` 是同步锁，只做哈希表读写，**绝不跨 await**；这样前台请求拿旧值
//   时不会被后台扫描堵住。
// - `SCAN_GATES` 是异步单飞闸，只保护「真正跑一次扫描」。过期刷新用
//   `try_lock_owned`：拿不到说明已有任务在刷，直接返回旧值，不排队。

struct Cached {
    /// 这次报告被写入缓存的时刻（调用方传入的时钟，单位秒）。
    at: i64,
    report: Arc<SecurityReport>,
}

#[derive(Default)]
struct ScanCache {
    entries: HashMap<String, Cached>,
    /// 上次真正开始强制刷新的时刻。只用于给 `?refresh=1` 节流。
    last_forced: HashMap<String, i64>,
}

impl ScanCache {
    /// 取未过期的缓存。`now - at < TTL` 而不是 `<=`：正好 60 秒算过期，
    /// 这样时长边界只有一种解释。
    fn get(&self, key: &str, now: i64) -> Option<Arc<SecurityReport>> {
        let c = self.entries.get(key)?;
        (now - c.at < CACHE_TTL_SECS).then(|| c.report.clone())
    }

    /// 取任意一份缓存，包括已经过期的。过期时前台先用它顶住。
    fn peek(&self, key: &str) -> Option<Arc<SecurityReport>> {
        self.entries.get(key).map(|c| c.report.clone())
    }

    fn put(&mut self, key: &str, at: i64, report: Arc<SecurityReport>) {
        // 后台刷新和显式刷新可能并发。更早开始的那次如果晚到，不能覆盖
        // 更新的结果——否则刚刷新完的页面会被上一轮扫描盖回去。
        if let Some(old) = self.entries.get(key)
            && at < old.at
        {
            return;
        }
        self.entries.insert(key.to_string(), Cached { at, report });
    }
}

static CACHE: OnceLock<std::sync::Mutex<ScanCache>> = OnceLock::new();
/// 每个缓存键一把单飞闸。按 key 分开而不是全局一把：不同数据目录（单测）
/// 互不阻塞；生产里只有一个 key，等价于全局单飞。
static SCAN_GATES: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn cache() -> &'static std::sync::Mutex<ScanCache> {
    CACHE.get_or_init(|| std::sync::Mutex::new(ScanCache::default()))
}

fn cache_read<R>(f: impl FnOnce(&ScanCache) -> R) -> R {
    let guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&guard)
}

fn cache_write<R>(f: impl FnOnce(&mut ScanCache) -> R) -> R {
    let mut guard = cache().lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

fn scan_gate(key: &str) -> Arc<tokio::sync::Mutex<()>> {
    let mut gates = SCAN_GATES
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    gates
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// 判断这次强制刷新是否被允许，并在允许时记下开始时刻。
///
/// 检查与记录必须在同一把锁里：否则两个并发 `?refresh=1` 会同时看到
/// 「10 秒内没人刷过」，然后一前一后各扫一遍。
fn claim_forced(key: &str, now: i64) -> bool {
    cache_write(|c| {
        if let Some(at) = c.last_forced.get(key).copied()
            && now - at < REFRESH_MIN_INTERVAL_SECS
        {
            return false;
        }
        c.last_forced.insert(key.to_string(), now);
        true
    })
}

/// 一次扫描的结果，外加「强制刷新是否被节流」。
///
/// `report` 始终有值：即使刷新被忽略，也返回缓存里的旧报告。
struct ScanOutcome {
    report: Arc<SecurityReport>,
    refresh_skipped: bool,
}

/// 机器层报告。命中缓存直接返回；否则按 [`scan_cached_at`] 的规则取一次。
async fn machine_outcome(state: &AppState, refresh: bool) -> ScanOutcome {
    scan_cached_at(
        state.runner.clone(),
        &state.cfg.data_dir,
        refresh,
        zaobot_discover::now(),
    )
    .await
}

/// 取机器层安全报告，走 60 秒缓存。Agent 的 `security_findings` 与
/// `/api/security` 共用这一条路径——工具不能每次调用都重跑 `ss`/`ufw`。
pub async fn scan_cached(state: &AppState) -> Arc<SecurityReport> {
    scan_cached_with(state.runner.clone(), &state.cfg.data_dir, false).await
}

/// [`scan_cached`] 的实现体。用 `(runner, data_dir)` 而不是 `&AppState`：
/// Agent 的工具层拿不到 `AppState`，但它持有同一个服务端 runner 与数据目录，
/// 因此命中同一个缓存键，路由与工具不会各扫一份。
///
/// 语义是 stale-while-revalidate：
///
/// - 新鲜（60 秒内）：直接返回，不碰 runner。
/// - 已过期：**立即返回旧报告**，并尝试用 `try_lock` 启动一个后台刷新；
///   拿不到闸说明已有刷新在跑，直接返回旧值，不排队。
/// - 完全没有缓存：等一次扫描（单飞，并发冷启动只会扫一份）。
/// - `refresh = true`：10 秒内只认一次真正的强制刷新；窗口内返回缓存，
///   调用方可以从 [`machine_outcome`] 看到 `refresh_skipped`。
pub async fn scan_cached_with(
    runner: Arc<dyn CommandRunner>,
    data_dir: &Path,
    refresh: bool,
) -> Arc<SecurityReport> {
    scan_cached_at(runner, data_dir, refresh, zaobot_discover::now())
        .await
        .report
}

/// [`scan_cached_with`] 的实现体，时钟由调用方传入，测试可以借此模拟过期
/// 与节流窗口，不必真的睡 60 秒。
async fn scan_cached_at(
    runner: Arc<dyn CommandRunner>,
    data_dir: &Path,
    refresh: bool,
    now: i64,
) -> ScanOutcome {
    let key = data_dir.display().to_string();

    let mut forced_claimed = false;
    if refresh {
        forced_claimed = claim_forced(&key, now);
        if !forced_claimed && let Some(hit) = cache_read(|c| c.peek(&key)) {
            return ScanOutcome {
                report: hit,
                refresh_skipped: true,
            };
        }
        // 没有缓存就不能节流：冷启动必须能扫到一份报告。
        // 等闸期间别人若扫完，下面会复用那份，不再重扫。
    } else if let Some(hit) = cache_read(|c| c.get(&key, now)) {
        return ScanOutcome {
            report: hit,
            refresh_skipped: false,
        };
    }

    // 过期但还有旧值：先返回旧值，后台最多刷新一次。
    if !refresh && let Some(stale) = cache_read(|c| c.peek(&key)) {
        if let Ok(guard) = scan_gate(&key).try_lock_owned() {
            let key = key.clone();
            tokio::spawn(async move {
                let _guard = guard;
                let report = Arc::new(zaobot_discover::security::scan(runner).await);
                cache_write(|c| c.put(&key, now, report));
            });
        }
        return ScanOutcome {
            report: stale,
            refresh_skipped: false,
        };
    }

    // 冷启动或未被节流的强制刷新：等这一次扫描。
    let _guard = scan_gate(&key).lock_owned().await;

    // 等闸期间别人可能已经把缓存填好（并发冷启动）。非强制刷新直接复用；
    // 一开始就被节流拒掉的强制刷新同样复用——否则双开标签页会在冷启动时
    // 一前一后各扫一遍。只有真正拿到强制刷新资格的调用才重扫。
    if (!refresh || !forced_claimed)
        && let Some(hit) = cache_read(|c| c.get(&key, zaobot_discover::now()))
    {
        return ScanOutcome {
            report: hit,
            refresh_skipped: refresh,
        };
    }

    let report = Arc::new(zaobot_discover::security::scan(runner).await);
    cache_write(|c| c.put(&key, now, report.clone()));
    ScanOutcome {
        report,
        refresh_skipped: false,
    }
}

// ---------------------------------------------------------------------------
// 面板自身的事实
// ---------------------------------------------------------------------------

/// 判据的输入。抽出来是为了两件事：单测不碰真实的 `/var/lib/zaobot`，
/// 以及让「初始密码 + 公网」这类组合能被逐个枚举。
struct ZaoBotInput<'a> {
    bind: &'a str,
    port: u16,
    key_path: &'a str,
    db_path: &'a str,
    key_mode: Option<u32>,
    db_mode: Option<u32>,
    must_change_password: bool,
    username: &'a str,
    login_failures: usize,
    login_success: usize,
    users: usize,
}

#[derive(Debug, Serialize)]
struct ZaoBotFacts {
    bind: String,
    port: u16,
    /// "0600" 这种。拿不到 metadata 时是 null。
    key_mode: Option<String>,
    db_mode: Option<String>,
    /// 近 24 小时的登录失败次数
    login_failures: u32,
    /// 近 24 小时的成功登录次数
    login_success: u32,
    must_change_password: bool,
    /// 用户数
    users: usize,
}

/// 按 ADR-010 的五条判据生成 finding，同时产出界面要展示的事实。
///
/// 顺序就是判据：`zaobot-default-password` 成立时直接跳过
/// `zaobot-public-bind`，两者不是独立的 if。
fn checks(i: &ZaoBotInput<'_>) -> (Vec<Finding>, ZaoBotFacts) {
    let mut out: Vec<Finding> = Vec::new();
    let public = !is_loopback(i.bind);
    let default_password = i.must_change_password && public;

    if let Some(mode) = i.key_mode
        && mode & 0o077 != 0
    {
        out.push(Finding {
            id: "key-perm",
            severity: Severity::High,
            title: "主密钥文件权限过宽".into(),
            detail: format!(
                "{} 的权限是 {}，比 0600 宽。master.key 是解密所有 provider API Key 的\
                 唯一钥匙，多一个可读用户就多一条泄露路径。",
                i.key_path,
                oct(mode)
            ),
            advice: format!(
                "chmod 600 {}。属主应当是运行面板的用户（通常是 root）；\
                 如果组或其他用户需要读，说明部署方式有问题，不要靠加权限绕过。\
                 改完不需要重启面板，权限是每次读文件时生效的。",
                i.key_path
            ),
            evidence: vec![format!("{} 权限为 {}（应为 0600）", i.key_path, oct(mode))],
        });
    }

    if default_password {
        out.push(Finding {
            id: "zaobot-default-password",
            severity: Severity::High,
            title: "初始密码未修改，且面板监听在公网地址".into(),
            detail: format!(
                "bind = {}（非回环），用户 {} 仍然 must_change_password = true。\
                 初始密码只打印过一次，但它可能进了部署日志、工单、终端截图或者聊天记录；\
                 面板本身以 root 身份运行，拿到它等于拿到整台机器。",
                i.bind, i.username
            ),
            advice: "立刻修改密码（面板顶部会拦着你改）。如果初始密码已经在公网暴露过，\
                     改完密码后重启面板让所有旧会话失效。在此之前先把 bind 改回 \
                     127.0.0.1，或在前面挡一层做了 TLS 的反向代理。"
                .into(),
            evidence: vec![
                format!("bind = {}", i.bind),
                "must_change_password = true".into(),
            ],
        });
    } else if public {
        // 与 zaobot-default-password 互斥：初始密码 + 公网时只报上面那条 High。
        // 这里是「已经改过密码，但仍在公网明文监听」——处置办法不同（关端口 vs 配证书）。
        out.push(Finding {
            id: "zaobot-public-bind",
            severity: Severity::Medium,
            title: "面板监听在公网地址".into(),
            detail: format!(
                "bind = {}，端口 {}。面板是 root 入口，自身只讲 HTTP：登录口令与会话 cookie \
                 在网络上是明文。如果前面已有反向代理做了 TLS 终止，这一条可以忽略——\
                 但请确认面板端口只对 127.0.0.1 开放，而不是被反代和公网同时可达。",
                i.bind, i.port
            ),
            advice: "最省事：把 bind 改回 127.0.0.1，用 SSH 隧道访问\
                     （`ssh -L 20000:127.0.0.1:20000 root@<host>`）。\
                     要长期对外：nginx/caddy 配证书，只反代到 127.0.0.1:20000，\
                     并让面板端口本身只监听回环。改完重启面板。"
                .into(),
            evidence: vec![format!("bind = {}", i.bind), format!("port = {}", i.port)],
        });
    }

    if let Some(mode) = i.db_mode
        && mode & 0o077 != 0
    {
        out.push(Finding {
            id: "db-perm",
            severity: Severity::Medium,
            title: "数据库文件权限过宽".into(),
            detail: format!(
                "{} 的权限是 {}，比 0600 宽。库里有会话 token 哈希、审计记录和\
                 provider 的 API Key 密文——读到文件的人可以直接接管现有会话。",
                i.db_path,
                oct(mode)
            ),
            advice: format!(
                "chmod 600 {}，同时确认 `-wal` / `-shm` 同目录下也一样\
                 （SQLite 会把未落盘的数据放在那里）。",
                i.db_path
            ),
            evidence: vec![format!("{} 权限为 {}（应为 0600）", i.db_path, oct(mode))],
        });
    }

    if i.login_failures >= LOGIN_FAIL_THRESHOLD {
        out.push(Finding {
            id: "login-failures",
            severity: Severity::Medium,
            title: "近 24 小时有大量登录失败".into(),
            detail: format!(
                "近 24 小时 login_failed = {} 次（同期成功登录 {} 次）。\
                 这通常不是漏洞，而是正在发生的爆破；20 次以上不像自己输错。",
                i.login_failures, i.login_success
            ),
            advice: "先看审计页里的来源 IP，确认面板端口是否暴露在公网。\
                     处置放在面板外面：在防火墙或云安全组上限制面板端口的来源，\
                     不要做「自动封 IP」——误封自己会让你连不上面板。"
                .into(),
            evidence: vec![
                format!("近 24 小时 login_failed = {} 次", i.login_failures),
                format!("近 24 小时 login = {} 次", i.login_success),
            ],
        });
    }

    let facts = ZaoBotFacts {
        bind: i.bind.to_string(),
        port: i.port,
        key_mode: i.key_mode.map(oct),
        db_mode: i.db_mode.map(oct),
        login_failures: i.login_failures as u32,
        login_success: i.login_success as u32,
        must_change_password: i.must_change_password,
        users: i.users,
    };
    (out, facts)
}

/// 从 `Config` / `Db` / 文件 metadata 拿到面板事实，再走判据。
fn zaobot_findings(state: &AppState, who: &Identity) -> (Vec<Finding>, ZaoBotFacts) {
    let since = zaobot_discover::now() - DAY_SECS;
    // 统计失败按 0 处理：一个只读的展示接口不该因为一条 SQL 报错整页 500。
    let login_failures = state
        .db
        .count_audit_since("login_failed", since)
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "统计登录失败次数失败，按 0 处理");
            0
        });
    let login_success = state.db.count_audit_since("login", since).unwrap_or(0);
    let users = state.db.user_count().unwrap_or(0).max(0) as usize;

    let key_path = state.cfg.key_path();
    let db_path = state.cfg.db_path();
    let key_s = key_path.to_string_lossy().to_string();
    let db_s = db_path.to_string_lossy().to_string();

    checks(&ZaoBotInput {
        bind: &state.cfg.bind,
        port: state.cfg.port,
        key_path: &key_s,
        db_path: &db_s,
        key_mode: mode_of(&key_path),
        db_mode: mode_of(&db_path),
        must_change_password: who.must_change_password,
        username: &who.username,
        login_failures,
        login_success,
        users,
    })
}

/// `127.0.0.1` / `::1` / `localhost`。别的一律按「不是回环」处理——
/// 少报一条 Medium 比漏报一个公网端口代价大。
fn is_loopback(bind: &str) -> bool {
    let b = bind.trim();
    b == "127.0.0.1" || b == "::1" || b == "localhost" || b == "[::1]"
}

#[cfg(unix)]
fn mode_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .ok()
        .map(|m| m.permissions().mode() & 0o777)
}

/// 项目只支持 Linux，但代码要在任何平台编得过。
#[cfg(not(unix))]
fn mode_of(_path: &Path) -> Option<u32> {
    None
}

/// `0o600` → `"0600"`。四位是 chmod 的惯例，少一位会让人怀疑读错了。
fn oct(mode: u32) -> String {
    format!("{mode:04o}")
}

// ---------------------------------------------------------------------------
// 合并与响应
// ---------------------------------------------------------------------------

fn rank(s: Severity) -> u8 {
    match s {
        Severity::High => 0,
        Severity::Medium => 1,
        Severity::Low => 2,
        Severity::Info => 3,
    }
}

/// 高危在前，同级按 id 字典序。**不按发现顺序**——那会让高危项埋在中间，
/// 用户滚动时先看到「端口清单」再看到「root 可密码登录」。
fn sort_findings(items: &mut [Finding]) {
    items.sort_by(|a, b| {
        rank(a.severity)
            .cmp(&rank(b.severity))
            .then_with(|| a.id.cmp(b.id))
    });
}

/// counts 从 findings 算，不另外统计——两份数字对不上是最容易出的低级错误。
fn counts(items: &[Finding]) -> Value {
    let n = |s: Severity| items.iter().filter(|f| f.severity == s).count();
    json!({
        "high": n(Severity::High),
        "medium": n(Severity::Medium),
        "low": n(Severity::Low),
        "info": n(Severity::Info),
    })
}

fn compose(report: &SecurityReport, zaobot: Vec<Finding>, facts: ZaoBotFacts) -> Value {
    let mut all = report.findings.clone();
    all.extend(zaobot);
    sort_findings(&mut all);

    json!({
        "scanned_at": report.scanned_at,
        "counts": counts(&all),
        "findings": all,
        "facts": {
            "ssh": &report.ssh,
            "ports": &report.ports,
            "firewall": &report.firewall,
            "zaobot": facts,
        },
    })
}

async fn view(state: &AppState, who: &Identity, refresh: bool) -> Value {
    let outcome = machine_outcome(state, refresh).await;
    let (zaobot, facts) = zaobot_findings(state, who);
    let mut v = compose(&outcome.report, zaobot, facts);
    if let Some(obj) = v.as_object_mut() {
        // `?refresh=1` 被 10 秒节流挡下时，前端需要知道「这次不是新扫描」，
        // 否则会把旧报告的 scanned_at 当成刷新失败。
        obj.insert("refresh_skipped".into(), json!(outcome.refresh_skipped));
        if outcome.refresh_skipped {
            obj.insert(
                "refresh_note".into(),
                json!("10 秒内已强制刷新过，本次返回缓存结果，请稍后再试"),
            );
        }
    }
    v
}

#[derive(Debug, Deserialize)]
pub struct SecurityQuery {
    /// `?refresh=1` 强制重扫，绕过 60 秒缓存
    pub refresh: Option<String>,
}

pub async fn show(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Query(q): Query<SecurityQuery>,
) -> ApiResult<impl IntoResponse> {
    let refresh = q
        .refresh
        .as_deref()
        .is_some_and(|v| matches!(v, "1" | "true" | "yes"));
    Ok(Json(view(&state, &who, refresh).await))
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;
    use zaobot_discover::security::{FirewallFacts, SshFacts};

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    /// 一份全合规的输入：回环、0600、密码已改、没人爆破。
    fn clean() -> ZaoBotInput<'static> {
        ZaoBotInput {
            bind: "127.0.0.1",
            port: 20000,
            key_path: "/var/lib/zaobot/master.key",
            db_path: "/var/lib/zaobot/zaobot.db",
            key_mode: Some(0o600),
            db_mode: Some(0o600),
            must_change_password: false,
            username: "admin",
            login_failures: 0,
            login_success: 3,
            users: 1,
        }
    }

    fn ids(items: &[Finding]) -> Vec<&'static str> {
        items.iter().map(|f| f.id).collect()
    }

    // --- 判据 ---

    #[test]
    fn default_password_on_public_bind_reports_only_high() {
        let i = ZaoBotInput {
            bind: "0.0.0.0",
            must_change_password: true,
            ..clean()
        };
        let (f, facts) = checks(&i);

        assert_eq!(
            ids(&f),
            vec!["zaobot-default-password"],
            "不能同时出 zaobot-public-bind"
        );
        assert_eq!(f[0].severity, Severity::High);
        assert!(!f[0].evidence.is_empty());
        assert!(f[0].evidence.iter().any(|e| e.contains("0.0.0.0")));
        assert!(facts.must_change_password);
    }

    #[test]
    fn public_bind_after_password_change_is_medium() {
        let i = ZaoBotInput {
            bind: "0.0.0.0",
            ..clean()
        };
        let (f, _) = checks(&i);

        assert_eq!(ids(&f), vec!["zaobot-public-bind"]);
        assert_eq!(f[0].severity, Severity::Medium);
        assert!(!f[0].evidence.is_empty());
    }

    #[test]
    fn loopback_has_neither_zaobot_finding_even_with_initial_password() {
        for must_change in [true, false] {
            let i = ZaoBotInput {
                must_change_password: must_change,
                ..clean()
            };
            assert!(
                checks(&i).0.is_empty(),
                "回环 + must_change={must_change} 不该报警"
            );
        }
        assert!(is_loopback("::1"));
        assert!(is_loopback("localhost"));
        assert!(!is_loopback("0.0.0.0"));
        assert!(!is_loopback("10.0.0.5"));
    }

    #[test]
    fn key_mode_wider_than_0600_is_high() {
        // 其他用户可读
        let i = ZaoBotInput {
            key_mode: Some(0o644),
            ..clean()
        };
        let (f, facts) = checks(&i);
        assert_eq!(ids(&f), vec!["key-perm"]);
        assert_eq!(f[0].severity, Severity::High);
        assert!(f[0].evidence.iter().any(|e| e.contains("0644")));
        assert_eq!(facts.key_mode.as_deref(), Some("0644"));

        // 同组可读也算宽
        assert_eq!(
            ids(&checks(&ZaoBotInput {
                key_mode: Some(0o640),
                ..clean()
            })
            .0),
            vec!["key-perm"]
        );

        // 0600 与更严的 0400 都不报
        for mode in [0o600, 0o400] {
            let (f, _) = checks(&ZaoBotInput {
                key_mode: Some(mode),
                ..clean()
            });
            assert!(f.is_empty(), "{mode:o} 不该报 key-perm");
        }
    }

    #[test]
    fn db_mode_and_login_failures_are_medium() {
        let (f, _) = checks(&ZaoBotInput {
            db_mode: Some(0o664),
            ..clean()
        });
        assert_eq!(ids(&f), vec!["db-perm"]);
        assert_eq!(f[0].severity, Severity::Medium);

        // 19 次还可能是手误，20 次才报
        assert!(
            checks(&ZaoBotInput {
                login_failures: 19,
                ..clean()
            })
            .0
            .is_empty()
        );
        let (f, facts) = checks(&ZaoBotInput {
            login_failures: 20,
            login_success: 1,
            ..clean()
        });
        assert_eq!(ids(&f), vec!["login-failures"]);
        assert_eq!(f[0].severity, Severity::Medium);
        assert!(f[0].evidence.iter().any(|e| e.contains("20")));
        assert_eq!(facts.login_failures, 20);
    }

    #[test]
    fn every_finding_carries_evidence_and_advice() {
        let i = ZaoBotInput {
            bind: "0.0.0.0",
            must_change_password: true,
            key_mode: Some(0o644),
            db_mode: Some(0o644),
            login_failures: 99,
            ..clean()
        };
        let (f, _) = checks(&i);
        assert_eq!(
            ids(&f),
            vec![
                "key-perm",
                "zaobot-default-password",
                "db-perm",
                "login-failures"
            ]
        );
        for x in &f {
            assert!(!x.evidence.is_empty(), "{} 缺 evidence", x.id);
            assert!(!x.advice.is_empty(), "{} 缺 advice", x.id);
            assert!(!x.detail.is_empty(), "{} 缺 detail", x.id);
        }
    }

    #[test]
    fn oct_is_four_digits() {
        assert_eq!(oct(0o600), "0600");
        assert_eq!(oct(0o644), "0644");
        assert_eq!(oct(0o400), "0400");
    }

    // --- 合并 ---

    fn report_with(findings: Vec<Finding>) -> SecurityReport {
        SecurityReport {
            scanned_at: 0,
            ssh: SshFacts::default(),
            ports: vec![],
            firewall: FirewallFacts {
                kind: "none".into(),
                enabled: false,
                summary: String::new(),
                detail: String::new(),
            },
            findings,
            docker_ports: vec![],
        }
    }

    fn f(id: &'static str, severity: Severity) -> Finding {
        Finding {
            id,
            severity,
            title: id.into(),
            detail: id.into(),
            advice: id.into(),
            evidence: vec![id.into()],
        }
    }

    #[test]
    fn merged_findings_are_sorted_by_severity_then_id() {
        let report = report_with(vec![
            f("no-firewall", Severity::Medium),
            f("ssh-root-password", Severity::High),
        ]);
        let zaobot = vec![
            f("db-perm", Severity::Medium),
            f("key-perm", Severity::High),
            f("zaobot-default-password", Severity::High),
        ];
        let (_, facts) = checks(&clean());
        let v = compose(&report, zaobot, facts);

        let ids: Vec<&str> = v["findings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec![
                "key-perm",
                "ssh-root-password",
                "zaobot-default-password",
                "db-perm",
                "no-firewall"
            ]
        );

        // counts 必须与 findings 对得上
        assert_eq!(v["counts"]["high"], 3);
        assert_eq!(v["counts"]["medium"], 2);
        assert_eq!(v["counts"]["low"], 0);
        assert_eq!(v["counts"]["info"], 0);
        assert_eq!(v["scanned_at"], 0);
        assert!(v["facts"]["zaobot"]["bind"].is_string());
        assert!(v["facts"]["ssh"].is_object());
        assert!(v["facts"]["firewall"].is_object());
    }

    // --- 缓存 ---

    fn empty_report() -> SecurityReport {
        report_with(vec![])
    }

    #[test]
    fn cache_holds_for_60_seconds_then_expires() {
        let mut c = ScanCache::default();
        let r = Arc::new(empty_report());
        c.put("k", 1_000, r.clone());

        assert!(Arc::ptr_eq(&c.get("k", 1_000).unwrap(), &r));
        assert!(c.get("k", 1_059).is_some(), "59 秒仍有效");
        assert!(c.get("k", 1_060).is_none(), "60 秒到期");
        assert!(c.get("other", 1_000).is_none(), "不同实例互不串味");
    }

    #[tokio::test]
    async fn second_request_reuses_the_same_scan() {
        let st = state("security-cache");
        let a = machine_outcome(&st, false).await.report;
        let b = machine_outcome(&st, false).await.report;
        assert!(Arc::ptr_eq(&a, &b), "第二次请求应当命中缓存，不重新扫");

        let c = machine_outcome(&st, true).await.report;
        assert!(!Arc::ptr_eq(&a, &c), "?refresh=1 应当强制重扫");
    }

    /// 用 MockRunner 数真实扫描次数。扫描本身是只读的，但每次都会经 runner
    /// 跑 `ss` / `ufw` / `docker` 等，调用数就是「扫了几次」的可靠代理。
    fn mock_state(name: &str) -> (AppState, Arc<zaobot_tools::MockRunner>) {
        let mut st = state(name);
        let runner = Arc::new(zaobot_tools::MockRunner::new());
        st.runner = runner.clone();
        (st, runner)
    }

    #[tokio::test]
    async fn fresh_cache_scans_only_once() {
        let (st, runner) = mock_state("security-scan-once");

        let a = scan_cached(&st).await;
        let calls = runner.calls().len();
        assert!(calls > 0, "第一次调用必须真的执行扫描");

        let b = scan_cached(&st).await;
        assert!(Arc::ptr_eq(&a, &b), "60 秒内第二次必须复用同一份报告");
        assert_eq!(runner.calls().len(), calls, "60 秒内第二次不得重扫");
    }

    #[tokio::test]
    async fn forced_refresh_is_throttled_within_interval() {
        let (st, runner) = mock_state("security-refresh-throttle");

        let first = machine_outcome(&st, true).await;
        assert!(!first.refresh_skipped, "首次强制刷新应当真的扫描");
        let calls = runner.calls().len();
        assert!(calls > 0);

        let second = machine_outcome(&st, true).await;
        assert!(second.refresh_skipped, "10 秒内第二次刷新必须被节流");
        assert!(
            Arc::ptr_eq(&first.report, &second.report),
            "被节流时返回缓存"
        );
        assert_eq!(runner.calls().len(), calls, "节流窗口内不得重扫");

        // 绕过 10 秒窗口后仍能显式刷新（用注入时钟，不真睡）。
        let key = st.cfg.data_dir.display().to_string();
        assert!(claim_forced(
            &key,
            zaobot_discover::now() + REFRESH_MIN_INTERVAL_SECS
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn expired_cache_returns_stale_and_refreshes_in_background() {
        let (st, runner) = mock_state("security-stale");
        let dir = st.cfg.data_dir.clone();
        let r = st.runner.clone();

        let a = scan_cached_at(r.clone(), &dir, false, 1_000).await.report;
        let calls = runner.calls().len();
        assert!(calls > 0);

        // 61 秒后：必须立刻拿到旧报告，不能等扫描。
        let b = scan_cached_at(r, &dir, false, 1_061).await.report;
        assert!(Arc::ptr_eq(&a, &b), "过期时先返回旧报告");

        // 后台任务拿到闸后会把缓存刷新掉。
        let refreshed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::task::yield_now().await;
                if runner.calls().len() > calls {
                    break;
                }
            }
        })
        .await;
        assert!(refreshed.is_ok(), "过期后应当有一个后台刷新任务");
    }

    #[tokio::test]
    async fn concurrent_cold_starts_share_one_scan_without_panicking() {
        let (st, runner) = mock_state("security-concurrent");

        let mut handles = Vec::new();
        for _ in 0..12 {
            let st = st.clone();
            handles.push(tokio::spawn(async move { scan_cached(&st).await }));
        }
        let mut reports = Vec::new();
        for h in handles {
            reports.push(h.await.expect("并发调用不得 panic"));
        }
        assert!(!runner.calls().is_empty(), "并发冷启动至少要扫一次");
        for r in &reports[1..] {
            assert!(
                Arc::ptr_eq(&reports[0], r),
                "无缓存时的并发冷启动应当单飞，只扫一次"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_cold_forced_refreshes_share_one_scan() {
        let (st, runner) = mock_state("security-concurrent-refresh");

        let mut handles = Vec::new();
        for _ in 0..8 {
            let st = st.clone();
            handles.push(tokio::spawn(
                async move { machine_outcome(&st, true).await },
            ));
        }
        let mut reports = Vec::new();
        for h in handles {
            reports.push(h.await.expect("并发调用不得 panic").report);
        }
        assert!(!runner.calls().is_empty(), "并发冷启动至少要扫一次");
        for r in &reports[1..] {
            assert!(
                Arc::ptr_eq(&reports[0], r),
                "冷启动时并发的强制刷新应当单飞，等闸者复用同一份报告"
            );
        }
    }

    // --- 路由 ---

    #[tokio::test]
    async fn requires_login() {
        let app = crate::build_router(state("security-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/security")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // --- 真实文件权限 ---

    #[cfg(unix)]
    #[test]
    fn mode_of_reads_real_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("zaobot-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("master.key");
        std::fs::write(&p, b"x").unwrap();

        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(mode_of(&p).map(oct).as_deref(), Some("0644"));

        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(mode_of(&p).map(oct).as_deref(), Some("0600"));

        assert!(mode_of(&dir.join("nope")).is_none());
        let _ = std::fs::remove_file(&p);
    }
}
