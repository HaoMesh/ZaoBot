//! ACME 证书自动续期（维护循环的一部分）。
//!
//! 每小时的维护循环在刷新完 `not_after` 之后调用 [`spawn_due`]：把「面板签发、
//! 30 天内到期、且不在节流窗口里」的证书挑出来，逐个放进独立的 tokio 任务。
//! 维护循环**不等**它们结束——certbot 可能跑几分钟，不能把清理任务卡住。
//!
//! 续期本身走内置剧本 `cert_renew_auto`：`certbot renew --cert-name <name>`
//! → `nginx -t` → `systemctl reload nginx`。任一步失败整次执行就是 failed：
//! 证书换了但 nginx 还在用旧证书，不能报成功。
//!
//! 两条安全边界：
//!
//! 1. **只动 certbot 默认目录**。`cert_path` 不在 `/etc/letsencrypt/live/` 下
//!    （沙箱 / 自定义 `--config-dir` / 外部证书）一律跳过并 `warn!`，不调用
//!    certbot——自动任务没有用户在旁边确认，不能对沙箱或别人的证书下手。
//! 2. **不写私钥**。审计与日志只写证书 id / 名称 / 到期时间；私钥文件一个
//!    字节都不读。
//!
//! 节流是内存表（重启清零）：
//! - 成功一次后 7 天内不再尝试（certbot 说「无需续期」也按成功记）；
//! - 失败后至少 6 小时再试，避免每小时轰炸 CA 和日志；
//! - 同一张证书正在执行时不会重复启动。
//!
//! 自动任务用 `start_run` 走与手工执行同一条路径（排队、报告、`playbook_run`
//! 审计、SSE），但再认证用 [`ReauthProof::Verified`]：系统任务没有密码可输，
//! 手工 HTTP 入口仍然受再认证约束。

use crate::routes_playbook::{ReauthProof, RunRequest, await_done, find_playbook, start_run};
use crate::state::AppState;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use zaobot_core::cert::CertInfo;
use zaobot_core::db::CertificateRow;
use zaobot_core::model::RunRecord;

const DAY_SECS: i64 = 86_400;

/// 到期前多久开始自动续期。
pub(crate) const RENEW_BEFORE_SECS: i64 = 30 * DAY_SECS;

/// 成功（含「本次无需续签」）后的节流窗口。
pub(crate) const SUCCESS_THROTTLE_SECS: i64 = 7 * DAY_SECS;

/// 失败后的重试间隔。比成功窗口短：证书可能真的快过期了。
pub(crate) const FAILURE_THROTTLE_SECS: i64 = 6 * 3_600;

/// certbot 的默认 live 根。自动续期只操作这里的证书。
const DEFAULT_LIVE_ROOT: &str = "/etc/letsencrypt/live/";

const AUTO_PLAYBOOK: &str = "cert_renew_auto";
const AUTO_TRIGGER: &str = "cert_auto_renew";
/// 系统任务在审计与运行记录里的用户名。与普通登录用户区分开。
const AUTO_USER: &str = "zaobot";
const AUTO_IP: &str = "127.0.0.1";

/// 维护循环共用的节流表。进程重启即清空，这是特性。
static THROTTLE: LazyLock<Arc<RenewalThrottle>> =
    LazyLock::new(|| Arc::new(RenewalThrottle::default()));

/// 一张证书为什么没有进入自动续期。纯枚举，测试直接判等。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkipReason {
    /// 不是面板签发的（`source != "acme"`）。
    NotAcme,
    /// 还没解析出到期时间（`not_after <= 0`）。
    NoExpiry,
    /// 离到期还早（严格大于 30 天）。
    NotDue,
    /// `cert_path` 不在 certbot 默认 live 根下（沙箱 / 外部证书）。
    NonDefaultPath,
    /// 证书名不符合 certbot 的字符限制，传进去会被动作层拒绝。
    InvalidName,
    /// 同一张证书正在续期。
    InFlight,
    /// 在成功 7 天 / 失败 6 小时的节流窗口里。
    Throttled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    Due,
    Skip(SkipReason),
}

impl Decision {
    pub(crate) fn is_due(self) -> bool {
        matches!(self, Decision::Due)
    }
}

#[derive(Debug, Clone, Copy)]
struct Attempt {
    at: i64,
    ok: bool,
}

/// 内存节流表。`attempts` 记录最近一次结果，`in_flight` 防止同一证书并发续期。
#[derive(Default)]
pub(crate) struct RenewalThrottle {
    attempts: Mutex<HashMap<String, Attempt>>,
    in_flight: Mutex<HashSet<String>>,
}

impl RenewalThrottle {
    /// 在节流窗口内返回 true。成功的窗口是 7 天，失败的是 6 小时。
    pub(crate) fn is_throttled(&self, id: &str, now: i64) -> bool {
        let attempts = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        attempts.get(id).is_some_and(|attempt| {
            let window = if attempt.ok {
                SUCCESS_THROTTLE_SECS
            } else {
                FAILURE_THROTTLE_SECS
            };
            now.saturating_sub(attempt.at) < window
        })
    }

    pub(crate) fn is_in_flight(&self, id: &str) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(id)
    }

    /// 抢占一张证书。已经在跑时返回 false——调用方拿到 false 就不启动。
    pub(crate) fn try_claim(&self, id: &str) -> bool {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.to_string())
    }

    fn release(&self, id: &str) {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    /// 记录一次尝试的结果。顺手清掉超过成功窗口的旧记录，避免表无限增长。
    fn record(&self, id: &str, at: i64, ok: bool) {
        let mut attempts = self.attempts.lock().unwrap_or_else(|e| e.into_inner());
        attempts.retain(|_, attempt| at.saturating_sub(attempt.at) < SUCCESS_THROTTLE_SECS);
        attempts.insert(id.to_string(), Attempt { at, ok });
    }
}

/// 纯选择逻辑：一张证书现在该不该自动续期。
///
/// 顺序是有意的：先排除根本不该碰的（来源、到期时间、非默认路径、非法名字），
/// 再看并发与节流。这样节流表里即使残留了已删除证书的 id 也不影响判断。
pub(crate) fn decision(row: &CertificateRow, now: i64, throttle: &RenewalThrottle) -> Decision {
    if row.source != "acme" {
        return Decision::Skip(SkipReason::NotAcme);
    }
    if row.not_after <= 0 {
        return Decision::Skip(SkipReason::NoExpiry);
    }
    // 含已过期：not_after - now 为负，天然 <= 30 天。
    if row.not_after - now > RENEW_BEFORE_SECS {
        return Decision::Skip(SkipReason::NotDue);
    }
    if !is_default_live_path(&row.cert_path) {
        return Decision::Skip(SkipReason::NonDefaultPath);
    }
    if !valid_cert_name(&row.name) {
        return Decision::Skip(SkipReason::InvalidName);
    }
    if throttle.is_in_flight(&row.id) {
        return Decision::Skip(SkipReason::InFlight);
    }
    if throttle.is_throttled(&row.id, now) {
        return Decision::Skip(SkipReason::Throttled);
    }
    Decision::Due
}

/// 只接受 certbot 默认 live 根下的路径。
///
/// 用字符串前缀而不是 `Path::starts_with`：`/etc/letsencrypt/live/../../x`
/// 在组件比较下仍以该前缀开头。这里额外拒绝空段、`.`、`..` 与反斜杠。
pub(crate) fn is_default_live_path(cert_path: &str) -> bool {
    let Some(rest) = cert_path.strip_prefix(DEFAULT_LIVE_ROOT) else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains('\\')
        && !rest
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
}

/// 与 `certbot_renew` 动作层完全一致的证书名限制。
///
/// 维护模块提前筛一遍，避免为一个注定被拒的名字启动一次运行、写两条审计。
pub(crate) fn valid_cert_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '*'))
}

/// 生产入口：用全局节流表扫描并发起续期。
pub(crate) fn spawn_due(state: &AppState, now: i64) {
    let _ = spawn_due_with(state, now, THROTTLE.clone());
}

/// 可注入节流表的版本，返回后台任务的句柄（生产路径直接丢弃）。
///
/// 没有 tokio 运行时（同步测试、极早期启动）时只 `warn!` 并跳过，绝不 panic；
/// 维护循环里的清理已经跑完，不会因为自动续期缺席而中断。
pub(crate) fn spawn_due_with(
    state: &AppState,
    now: i64,
    throttle: Arc<RenewalThrottle>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let rows = match state.db.list_certificates() {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "自动续期：读取证书列表失败，跳过本轮");
            return Vec::new();
        }
    };
    let handle = tokio::runtime::Handle::try_current().ok();
    let mut started = Vec::new();
    for row in rows {
        let dec = decision(&row, now, &throttle);
        if !dec.is_due() {
            if dec == Decision::Skip(SkipReason::NonDefaultPath) {
                tracing::warn!(
                    id = %row.id,
                    path = %row.cert_path,
                    "自动续期：证书不在 certbot 默认目录下，跳过（不调用 certbot）"
                );
            }
            continue;
        }
        // 决策之后、启动之前可能被同一轮的另一个扫描抢走；claim 是原子闸。
        if !throttle.try_claim(&row.id) {
            continue;
        }
        let Some(handle) = handle.clone() else {
            throttle.release(&row.id);
            tracing::warn!(id = %row.id, "自动续期：没有 tokio 运行时，跳过本轮");
            continue;
        };
        let bg_state = state.clone();
        let bg_throttle = throttle.clone();
        started.push(handle.spawn(async move {
            run_auto_renew(&bg_state, &row, now, bg_throttle).await;
        }));
    }
    if !started.is_empty() {
        tracing::info!(count = started.len(), "自动续期：已启动证书续期任务");
    }
    started
}

/// 续期一张证书并落审计。调用方必须已经 `try_claim`；结束后这里负责释放。
pub(crate) async fn run_auto_renew(
    state: &AppState,
    row: &CertificateRow,
    now: i64,
    throttle: Arc<RenewalThrottle>,
) {
    let old_not_after = row.not_after;
    let outcome = execute(state, row, old_not_after).await;
    match outcome {
        Ok(new_info) => {
            throttle.record(&row.id, now, true);
            audit_renewed(state, row, old_not_after, new_info.not_after);
            tracing::info!(
                id = %row.id,
                name = %row.name,
                old_not_after,
                new_not_after = new_info.not_after,
                "自动续期完成：证书已续期并重载 Nginx"
            );
        }
        Err(failure) => {
            throttle.record(&row.id, now, false);
            tracing::warn!(
                id = %row.id,
                name = %row.name,
                old_not_after,
                new_not_after = failure.new_not_after.unwrap_or(old_not_after),
                renewed = failure.renewed,
                error = %failure.reason,
                "自动续期失败：{}",
                failure.hint
            );
            audit_failed(state, row, old_not_after, &failure);
        }
    }
    throttle.release(&row.id);
}

struct Failure {
    reason: String,
    hint: &'static str,
    /// certbot 步骤成功时，新证书的到期时间（读得到的话）。
    new_not_after: Option<i64>,
    /// certbot 是否已经成功。决定失败提示与元数据是否刷新。
    renewed: bool,
}

/// 跑剧本并处理结果。`Ok` 表示续期、校验、重载都成功且元数据已刷新。
async fn execute(
    state: &AppState,
    row: &CertificateRow,
    old_not_after: i64,
) -> Result<CertInfo, Failure> {
    let pb = find_playbook(state, AUTO_PLAYBOOK).map_err(|e| Failure {
        reason: format!("{e:?}"),
        hint: "内置剧本 cert_renew_auto 不可用，未调用 certbot。",
        new_not_after: None,
        renewed: false,
    })?;
    let params = BTreeMap::from([("cert_name".to_string(), row.name.clone())]);
    let started = start_run(
        state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: AUTO_USER,
            ip: AUTO_IP,
            trigger: AUTO_TRIGGER,
            // 系统任务没有交互式密码；这是本模块唯一使用 Verified 的地方。
            reauth: ReauthProof::Verified,
        },
    )
    .map_err(|e| Failure {
        reason: format!("{e:?}"),
        hint: "未能启动续期任务，证书未变更。",
        new_not_after: None,
        renewed: false,
    })?;

    let record = await_done(state, started).await.map_err(|e| Failure {
        reason: format!("{e:?}"),
        hint: "续期任务异常退出，请检查执行记录与面板日志。",
        new_not_after: None,
        renewed: false,
    })?;

    let renew_ok = step_ok(&record, "renew");
    // 只要 certbot 成功，就尝试读新证书。即使后面 nginx 失败，元数据也该是新的；
    // 失败运行里读不到文件只 warn，不改变「整次失败」的结论。
    let mut new_info = None;
    if renew_ok {
        match refresh_meta(state, row) {
            Ok(info) => new_info = Some(info),
            Err(e) => tracing::warn!(
                id = %row.id,
                error = %e,
                "自动续期：证书已续签，但刷新元数据失败"
            ),
        }
    }
    let new_not_after = new_info.as_ref().map(|info| info.not_after);

    if record.status == "ok" {
        return match new_info {
            Some(info) => Ok(info),
            None => Err(Failure {
                reason: "剧本报告成功，但读不到续期后的证书文件".into(),
                hint: "证书可能已续签，但面板无法确认；请检查证书文件路径与权限后手动重新校验。",
                new_not_after,
                renewed: true,
            }),
        };
    }

    let (step, message) = first_failure(&record);
    let (hint, renewed) = if renew_ok {
        (
            "证书已续签，但 Nginx 校验或重载失败：证书文件是新的，nginx 仍在用旧证书。\
             修复 nginx -t 的报错后执行 `systemctl reload nginx` 让新证书生效。",
            true,
        )
    } else {
        ("证书未续签：certbot 步骤失败。", false)
    };
    let reason = if step.is_empty() {
        format!("status={} old_not_after={old_not_after}", record.status)
    } else {
        format!("status={} step={step} error={message}", record.status)
    };
    Err(Failure {
        reason,
        hint,
        new_not_after,
        renewed,
    })
}

/// 读续期后的证书文件并写回 `not_after` / `fingerprint`。
fn refresh_meta(state: &AppState, row: &CertificateRow) -> Result<CertInfo, String> {
    let pem = std::fs::read_to_string(&row.cert_path)
        .map_err(|e| format!("读取 {} 失败：{e}", row.cert_path))?;
    let tmp = state.cfg.data_dir.join("certs").join(".tmp");
    let info = zaobot_core::cert::inspect_cert_in(&pem, &tmp)?;
    let updated = state
        .db
        .update_certificate_meta(&row.id, info.not_after, &info.fingerprint)
        .map_err(|e| format!("写回证书元数据失败：{e}"))?;
    if !updated {
        return Err(format!("证书记录 {} 已不存在", row.id));
    }
    Ok(info)
}

fn step_ok(record: &RunRecord, id: &str) -> bool {
    report_steps(record)
        .iter()
        .any(|step| step["id"] == id && step["status"] == "ok")
}

/// 报告里第一条失败步骤的 (id, 错误文本)。
fn first_failure(record: &RunRecord) -> (String, String) {
    for step in report_steps(record) {
        if step["status"] == "failed" || step["status"] == "rollback_failed" {
            let id = step["id"].as_str().unwrap_or("-").to_string();
            let message = step["error"]
                .as_str()
                .or_else(|| step["text"].as_str())
                .unwrap_or("未知错误");
            return (id, truncate(message, 300));
        }
    }
    (String::new(), String::new())
}

fn report_steps(record: &RunRecord) -> Vec<Value> {
    serde_json::from_str(&record.report).unwrap_or_default()
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect::<String>() + "…"
}

fn audit_renewed(state: &AppState, row: &CertificateRow, old_not_after: i64, new_not_after: i64) {
    audit(
        state,
        "cert_auto_renew",
        &format!(
            "id={} name={} old_not_after={old_not_after} new_not_after={new_not_after}",
            row.id, row.name
        ),
    );
}

fn audit_failed(state: &AppState, row: &CertificateRow, old_not_after: i64, failure: &Failure) {
    audit(
        state,
        "cert_auto_renew_failed",
        &format!(
            "id={} name={} old_not_after={old_not_after} new_not_after={} renewed={} reason={} hint={}",
            row.id,
            row.name,
            failure
                .new_not_after
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".into()),
            failure.renewed,
            failure.reason,
            failure.hint
        ),
    );
}

fn audit(state: &AppState, action: &str, detail: &str) {
    if let Err(e) = state
        .db
        .audit(None, Some(AUTO_USER), Some(AUTO_IP), action, Some(detail))
    {
        tracing::warn!(action, error = %e, "自动续期审计写入失败");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zaobot_core::Db;
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    const NOW: i64 = 20_000 * DAY_SECS;

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    fn state_with_runner(name: &str, runner: Arc<MockRunner>) -> AppState {
        let st = state(name);
        let engine = Engine::new(runner.clone());
        engine.set_ownership(Ownership::permissive());
        let dyn_runner: Arc<dyn CommandRunner> = runner;
        AppState {
            engine: Arc::new(engine),
            runner: dyn_runner,
            ..st
        }
    }

    fn cert_row(id: &str, cert_path: &str, not_after: i64) -> CertificateRow {
        CertificateRow {
            id: id.into(),
            name: "example.com".into(),
            domain: "example.com".into(),
            source: "acme".into(),
            cert_path: cert_path.into(),
            key_path: "/etc/letsencrypt/live/example.com/privkey.pem".into(),
            not_after,
            fingerprint: "OLD".into(),
            created_at: 1,
        }
    }

    fn live_path(domain: &str) -> String {
        format!("/etc/letsencrypt/live/{domain}/fullchain.pem")
    }

    fn fixture_dir(tag: &str) -> std::path::PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target")
            });
        let dir = base.join("test-certs").join(format!(
            "cert-renewal-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn gen_cert(dir: &std::path::Path, cn: &str, days: u32) -> std::path::PathBuf {
        let cert_path = dir.join(format!("{cn}-{days}.pem"));
        let key_path = dir.join(format!("{cn}-{days}.key"));
        let out = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-days",
                &days.to_string(),
                "-subj",
                &format!("/CN={cn}"),
                "-addext",
                &format!("subjectAltName=DNS:{cn}"),
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "生成测试证书失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        cert_path
    }

    fn ok_runner() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub(
                    "certbot",
                    CmdOutput::ok("Successfully renewed certificate\n"),
                )
                .stub(
                    "nginx",
                    CmdOutput::ok(
                        "nginx: configuration file /etc/nginx/nginx.conf test is successful\n",
                    ),
                )
                .stub_args("systemctl", &["reload"], CmdOutput::ok(""))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        )
    }

    fn insert(st: &AppState, row: &CertificateRow) {
        st.db.insert_certificate(row).unwrap();
    }

    // ---------------- 纯选择逻辑 ----------------

    #[test]
    fn due_selection_covers_boundaries_and_sources() {
        let throttle = RenewalThrottle::default();
        let path = live_path("example.com");

        let mut row = cert_row("c", &path, NOW + RENEW_BEFORE_SECS);
        assert!(decision(&row, NOW, &throttle).is_due(), "恰好 30 天应续期");

        row.not_after = NOW + RENEW_BEFORE_SECS + 1;
        assert_eq!(
            decision(&row, NOW, &throttle),
            Decision::Skip(SkipReason::NotDue)
        );

        row.not_after = NOW - DAY_SECS;
        assert!(decision(&row, NOW, &throttle).is_due(), "已过期应续期");

        row.not_after = 0;
        assert_eq!(
            decision(&row, NOW, &throttle),
            Decision::Skip(SkipReason::NoExpiry)
        );

        row.not_after = NOW + DAY_SECS;
        row.source = "path".into();
        assert_eq!(
            decision(&row, NOW, &throttle),
            Decision::Skip(SkipReason::NotAcme)
        );
    }

    #[test]
    fn non_default_path_and_invalid_name_are_skipped() {
        let throttle = RenewalThrottle::default();
        let mut row = cert_row(
            "c",
            "/tmp/certbot/live/example.com/fullchain.pem",
            NOW + DAY_SECS,
        );
        assert_eq!(
            decision(&row, NOW, &throttle),
            Decision::Skip(SkipReason::NonDefaultPath)
        );

        row.cert_path = live_path("example.com");
        row.name = "bad name".into();
        assert_eq!(
            decision(&row, NOW, &throttle),
            Decision::Skip(SkipReason::InvalidName)
        );

        for (path, want) in [
            ("/etc/letsencrypt/live/example.com/fullchain.pem", true),
            ("/etc/letsencrypt/live", false),
            ("/etc/letsencrypt/live/", false),
            ("/etc/letsencrypt/live/../evil/fullchain.pem", false),
            ("/etc/letsencrypt/live//fullchain.pem", false),
            (
                "/etc/letsencrypt/live/example.com/../other/fullchain.pem",
                false,
            ),
            ("/tmp/letsencrypt/live/example.com/fullchain.pem", false),
        ] {
            assert_eq!(is_default_live_path(path), want, "{path}");
        }

        for (name, want) in [
            ("example.com", true),
            ("*.example.com", true),
            ("a_b-c.d", true),
            ("", false),
            ("-evil", false),
            ("has space", false),
        ] {
            assert_eq!(valid_cert_name(name), want, "{name:?}");
        }
    }

    #[test]
    fn throttle_separates_success_week_failure_six_hours_and_in_flight() {
        let throttle = RenewalThrottle::default();
        let row = cert_row("c_throttle", &live_path("example.com"), NOW + DAY_SECS);

        throttle.record("c_throttle", NOW, true);
        assert_eq!(
            decision(&row, NOW + SUCCESS_THROTTLE_SECS - 1, &throttle),
            Decision::Skip(SkipReason::Throttled),
            "成功后在 7 天内不再尝试"
        );
        assert!(
            decision(&row, NOW + SUCCESS_THROTTLE_SECS, &throttle).is_due(),
            "7 天后恢复"
        );

        throttle.record("c_throttle", NOW, false);
        assert_eq!(
            decision(&row, NOW + FAILURE_THROTTLE_SECS - 1, &throttle),
            Decision::Skip(SkipReason::Throttled),
            "失败后 6 小时内不重试"
        );
        assert!(
            decision(&row, NOW + FAILURE_THROTTLE_SECS, &throttle).is_due(),
            "失败 6 小时后可以重试"
        );

        assert!(throttle.try_claim("c_throttle"), "第一次抢占成功");
        assert!(!throttle.try_claim("c_throttle"), "正在执行时不能重复启动");
        assert_eq!(
            decision(&row, NOW, &throttle),
            Decision::Skip(SkipReason::InFlight),
            "执行中的证书跳过"
        );
        throttle.release("c_throttle");
        assert!(
            decision(&row, NOW + FAILURE_THROTTLE_SECS, &throttle).is_due(),
            "释放后在失败节流窗口外恢复"
        );
    }

    // ---------------- 执行：成功 / 失败 ----------------

    #[tokio::test]
    async fn successful_renewal_refreshes_meta_and_audits() {
        let runner = ok_runner();
        let st = state_with_runner("cert-auto-ok", runner.clone());
        let dir = fixture_dir("ok");
        let path = gen_cert(&dir, "example.com", 30);
        let row = cert_row("c_auto_ok", path.to_str().unwrap(), 1);
        insert(&st, &row);

        let throttle = Arc::new(RenewalThrottle::default());
        run_auto_renew(&st, &row, NOW, throttle.clone()).await;

        let runs = st.db.list_runs_filtered(10, Some(AUTO_PLAYBOOK)).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "ok", "{}", runs[0].report);
        assert_eq!(runs[0].trigger, AUTO_TRIGGER);
        assert_eq!(runs[0].username, "zaobot");
        assert!(!runs[0].dry_run);
        let params: Value = serde_json::from_str(&runs[0].params).unwrap();
        assert_eq!(params["cert_name"], "example.com");

        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "certbot renew --non-interactive --cert-name example.com"),
            "真实续期且用证书行的 name：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains("--dry-run")),
            "自动续期不能只用 --dry-run：{calls:?}"
        );
        assert!(calls.iter().any(|c| c == "nginx -t"), "{calls:?}");
        assert!(
            calls.iter().any(|c| c == "systemctl reload nginx"),
            "{calls:?}"
        );

        let refreshed = st.db.get_certificate("c_auto_ok").unwrap().unwrap();
        assert!(refreshed.not_after > 1, "not_after 应刷新");
        assert_ne!(refreshed.fingerprint, "OLD", "fingerprint 应刷新");

        let audit = st.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "cert_auto_renew")
            .expect("成功必须写 cert_auto_renew 审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("id=c_auto_ok"), "{detail}");
        assert!(detail.contains("name=example.com"), "{detail}");
        assert!(detail.contains("old_not_after=1"), "{detail}");
        assert!(
            detail.contains(&format!("new_not_after={}", refreshed.not_after)),
            "{detail}"
        );
        assert!(!detail.to_lowercase().contains("private key"), "{detail}");
        assert!(!detail.contains("privkey"), "{detail}");

        assert!(
            throttle.is_throttled("c_auto_ok", NOW + 1),
            "成功后进入 7 天节流"
        );
        assert!(
            !throttle.is_throttled("c_auto_ok", NOW + SUCCESS_THROTTLE_SECS),
            "7 天后解除"
        );
        assert!(!throttle.is_in_flight("c_auto_ok"), "执行结束必须释放");
    }

    #[tokio::test]
    async fn certbot_failure_keeps_record_audits_and_throttles_six_hours() {
        let runner = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::fail(1, "Failed to renew certificate example.com\n"),
        ));
        let st = state_with_runner("cert-auto-fail", runner.clone());
        let row = cert_row("c_auto_fail", &live_path("example.com"), NOW - DAY_SECS);
        insert(&st, &row);

        let throttle = Arc::new(RenewalThrottle::default());
        run_auto_renew(&st, &row, NOW, throttle.clone()).await;

        let runs = st.db.list_runs_filtered(10, Some(AUTO_PLAYBOOK)).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "failed");

        let kept = st
            .db
            .get_certificate("c_auto_fail")
            .unwrap()
            .expect("失败不能删除记录");
        assert_eq!(kept.not_after, NOW - DAY_SECS, "失败不改旧元数据");

        let audit = st.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "cert_auto_renew_failed")
            .expect("失败必须写审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("id=c_auto_fail"), "{detail}");
        assert!(detail.contains("renewed=false"), "{detail}");
        assert!(!detail.contains("PRIVATE KEY"), "{detail}");

        assert!(
            throttle.is_throttled("c_auto_fail", NOW + FAILURE_THROTTLE_SECS - 1),
            "失败后 6 小时内不重试"
        );
        assert!(
            !throttle.is_throttled("c_auto_fail", NOW + FAILURE_THROTTLE_SECS),
            "6 小时后解除"
        );
        // 证书仍然过期，6 小时后扫描应当再次选中。
        assert!(decision(&kept, NOW + FAILURE_THROTTLE_SECS, &throttle).is_due());
        // 本轮只调用一次 certbot：失败后没有继续跑 nginx。
        assert_eq!(
            runner
                .calls()
                .iter()
                .filter(|c| c.starts_with("certbot "))
                .count(),
            1
        );
        assert!(
            !runner
                .calls()
                .iter()
                .any(|c| c.starts_with("nginx ") || c.starts_with("systemctl ")),
            "certbot 失败后不应继续校验/重载：{:?}",
            runner.calls()
        );
        assert!(!throttle.is_in_flight("c_auto_fail"));
    }

    #[tokio::test]
    async fn nginx_failure_after_renew_is_reported_but_meta_is_refreshed() {
        let runner = Arc::new(
            MockRunner::new()
                .stub(
                    "certbot",
                    CmdOutput::ok("Successfully renewed certificate\n"),
                )
                .stub(
                    "nginx",
                    CmdOutput::fail(1, "nginx: [emerg] invalid parameter\\n"),
                ),
        );
        let st = state_with_runner("cert-auto-nginx-fail", runner.clone());
        let dir = fixture_dir("nginx-fail");
        let path = gen_cert(&dir, "example.com", 30);
        let row = cert_row("c_nginx_fail", path.to_str().unwrap(), 1);
        insert(&st, &row);

        let throttle = Arc::new(RenewalThrottle::default());
        run_auto_renew(&st, &row, NOW, throttle.clone()).await;

        let runs = st.db.list_runs_filtered(10, Some(AUTO_PLAYBOOK)).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(
            runs[0].status, "failed",
            "证书换了但 nginx 没重载，不能报成功"
        );

        let refreshed = st.db.get_certificate("c_nginx_fail").unwrap().unwrap();
        assert!(refreshed.not_after > 1, "certbot 成功就应刷新元数据");
        assert_ne!(refreshed.fingerprint, "OLD");

        let audit = st.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "cert_auto_renew_failed")
            .expect("必须写失败审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("renewed=true"), "{detail}");
        assert!(
            detail.contains(&format!("new_not_after={}", refreshed.not_after)),
            "{detail}"
        );
        assert!(
            detail.contains("step=test"),
            "应指出失败在 nginx 校验步骤：{detail}"
        );
        assert!(
            detail.contains("hint=") && detail.contains("reload nginx"),
            "审计要带「证书已续但未重载」的修复提示：{detail}"
        );
        assert!(!detail.contains("PRIVATE KEY"), "{detail}");

        assert!(
            !runner.calls().iter().any(|c| c == "systemctl reload nginx"),
            "nginx -t 失败后不能重载：{:?}",
            runner.calls()
        );
        assert!(
            throttle.is_throttled("c_nginx_fail", NOW + 1),
            "失败后进入 6 小时节流"
        );
    }

    // ---------------- 扫描 / 维护集成 ----------------

    #[tokio::test]
    async fn non_default_cert_path_is_not_spawned_and_never_calls_certbot() {
        let runner = ok_runner();
        let st = state_with_runner("cert-auto-skip-path", runner.clone());
        let dir = fixture_dir("skip-path");
        let path = gen_cert(&dir, "sandbox.example.com", 30);
        let row = cert_row("c_sandbox", path.to_str().unwrap(), NOW + DAY_SECS);
        insert(&st, &row);

        let handles = spawn_due_with(&st, NOW, Arc::new(RenewalThrottle::default()));
        assert!(handles.is_empty(), "非默认目录不应启动任务");
        assert!(runner.calls().is_empty(), "跳过时不能调用 certbot");
        assert!(
            st.db
                .get_certificate("c_sandbox")
                .unwrap()
                .unwrap()
                .not_after
                == NOW + DAY_SECS
        );
    }

    #[tokio::test]
    async fn spawn_due_starts_one_task_and_throttles_the_next_scan() {
        // 路径在默认 live 根下但文件不存在：certbot 失败即可，测试不写 /etc。
        let runner = Arc::new(
            MockRunner::new().stub("certbot", CmdOutput::fail(1, "simulated certbot failure\n")),
        );
        let st = state_with_runner("cert-auto-spawn", runner.clone());
        let row = cert_row("c_spawn", &live_path("spawn.example.com"), NOW + DAY_SECS);
        insert(&st, &row);

        let throttle = Arc::new(RenewalThrottle::default());
        let handles = spawn_due_with(&st, NOW, throttle.clone());
        assert_eq!(handles.len(), 1, "只有一张到期证书");
        for handle in handles {
            handle.await.unwrap();
        }
        assert_eq!(
            st.db
                .list_runs_filtered(10, Some(AUTO_PLAYBOOK))
                .unwrap()
                .len(),
            1
        );

        // 失败后 6 小时内再扫：不再启动，也不再调用 certbot。
        let calls_after_first = runner.calls().len();
        let again = spawn_due_with(&st, NOW + 3_600, throttle.clone());
        assert!(again.is_empty(), "失败节流窗口内不应重复启动");
        assert_eq!(
            runner.calls().len(),
            calls_after_first,
            "不应再次调用 certbot"
        );
    }

    #[tokio::test]
    async fn maintenance_cleanup_completes_even_when_auto_renewal_is_due_and_fails() {
        use zaobot_core::metrics::MetricSample;

        let runner = Arc::new(
            MockRunner::new().stub("certbot", CmdOutput::fail(1, "simulated certbot failure\n")),
        );
        let st = state_with_runner("cert-auto-maintenance", runner);
        let row = cert_row(
            "c_maintenance",
            &live_path("maintenance.example.com"),
            NOW + DAY_SECS,
        );
        insert(&st, &row);

        let old = MetricSample {
            ts: NOW - 8 * DAY_SECS,
            cpu: 1.0,
            mem_used: 1,
            mem_total: 2,
            swap_used: 0,
            swap_total: 0,
            load1: 0.0,
            load5: 0.0,
            load15: 0.0,
            disk_used: 1,
            disk_total: 2,
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        };
        st.db.insert_metric(&old).unwrap();

        // run_once 是同步函数：自动续期在后台任务里跑，清理必须先完成、且不 panic。
        crate::maintenance::run_once(&st, NOW);
        assert_eq!(
            st.db.metrics_since(0, 1).unwrap().len(),
            0,
            "自动续期不能挡住清理"
        );

        // 后台任务最终把失败落进审计（给它一点时间；certbot 桩是立即返回的）。
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if st
                .db
                .recent_audit(20)
                .unwrap()
                .iter()
                .any(|a| a.action == "cert_auto_renew_failed")
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "后台续期任务没有完成"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
}
