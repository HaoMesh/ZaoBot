//! 日常维护：按保留期清掉过期数据。
//!
//! 启动后 60 秒跑第一次（等环境探测、迁移与首批请求先跑完），之后每小时一次。
//! 保留期**每次循环现读**设置，改了设置下个小时就生效，不用重启。
//!
//! 不写审计：理由同采样器——每小时一条的噪音会淹没真正要追溯的记录。
//! 例外是证书自动续期：续期会真实替换生产证书、失败后需要人跟进，
//! 因此 `cert_renewal` 会写 `cert_auto_renew` / `cert_auto_renew_failed` 两条
//! 专用审计（只在真正尝试续期时写，不是每小时一条）。
//! 提案（`playbook_drafts`）不清：ADR-005 明确说它们是审计材料。
//!
//! 每一项独立处理：一项失败只 `warn!`，不影响别的项，也不退出循环。
//! 有删除时 `info!` 一行数量；什么都没删就不出声。
//!
//! 证书刷新也挂在这一轮里：每小时重读每张证书，更新 `not_after/fingerprint`。
//! 文件没了就保留记录（列表按路径现算 `usable`），只刷新成功的项会写库。
//!
//! 主机快照（M19-02）保留 24 小时，硬编码：它是调试数据，不是审计，
//! 不像指标/审计那样需要用户可调。
//!
//! 告警发送记录（M19-03）保留 90 天，同样硬编码（ADR-020 决策四）：它是通知历史，
//! 不是审计保留期；失败只 `warn!`，与其它项互不影响。
//!
//! 站点日志轮转同样每小时一次（M16-05）：`<site_root>/logs/*.log` 超过
//! 50 MB → 覆盖同名 `.1`，再建一个同 mode 的空 `.log`。失败只 `warn!`，
//! 不写审计（与其它维护任务一致）：这是面板自己做的事，不是用户操作。
//!
//! WAF 拦截日志轮转（R-21b / C5）也挂在这里：只操作 `{data_dir}/waf/block.log`，
//! 用 copy+truncate（copytruncate）而不是 rename——nginx 一直握着日志句柄，
//! 面板又**不发信号**，rename 会让后续写入继续落在 `.1` 里。代价是复制与截断
//! 之间新写入的极少量行会丢。全程不碰 nginx/logrotate 配置、不跑外部命令。

use crate::routes_playbook::{ReauthProof, RunRequest, await_done, find_playbook, start_run};
use crate::state::AppState;
use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use zaobot_core::Result;
use zaobot_waf::{
    DEFAULT_BLOCK_LOG_KEEP, DEFAULT_BLOCK_LOG_MAX_BYTES, MAX_BLOCK_LOG_BYTES, MAX_BLOCK_LOG_KEEP,
    MIN_BLOCK_LOG_BYTES, MIN_BLOCK_LOG_KEEP,
};

/// 第一次运行前的等待。迁移与首次启动的准备工作不该和清理抢。
const FIRST_DELAY_SECS: u64 = 60;
const INTERVAL_SECS: u64 = 3_600;
const DAY_SECS: i64 = 86_400;

/// 告警发送记录保留天数（ADR-020 决策四：固定值，不进设置）。
const ALERT_EVENTS_KEEP_DAYS: i64 = 90;

/// 站点日志轮转阈值。严格大于才轮转；只保留一份 `.1`，不无限累积。
const LOG_ROTATE_BYTES: u64 = 50 * 1024 * 1024;

/// 每个站点保留的站点备份份数（M16-06）。主备份与 pre-restore 一起计数：
/// 它们都是「能拿回来的一份配置」，安全网不该无限膨胀。
pub(crate) const SITE_BACKUP_KEEP: usize = 10;

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(FIRST_DELAY_SECS)).await;
        loop {
            run_once(&state, zaobot_playbook::time::now_secs());
            tokio::time::sleep(Duration::from_secs(INTERVAL_SECS)).await;
        }
    });
}

/// 清理操作。抽出来是为了测试能注入失败，验证「一项失败不影响别的项」。
trait Ops {
    fn prune_metrics(&self, before: i64) -> Result<usize>;
    fn prune_audit(&self, before: i64) -> Result<usize>;
    fn prune_runs(&self, before: i64) -> Result<usize>;
    fn purge_expired_sessions(&self) -> Result<usize>;
    fn prune_agent_sessions(&self, before: i64) -> Result<u64>;
    fn prune_client_events(&self, before: i64) -> Result<usize>;
    fn prune_client_runs(&self, before: i64) -> Result<usize>;
    fn prune_snapshots(&self, before: i64) -> Result<usize>;
    fn prune_alert_events(&self, before: i64) -> Result<usize>;
    fn prune_bot_routine_runs(&self, before: i64) -> Result<usize>;
}

impl Ops for AppState {
    fn prune_metrics(&self, before: i64) -> Result<usize> {
        self.db.prune_metrics(before)
    }
    fn prune_audit(&self, before: i64) -> Result<usize> {
        self.db.prune_audit(before)
    }
    fn prune_runs(&self, before: i64) -> Result<usize> {
        self.db.prune_runs(before)
    }
    fn purge_expired_sessions(&self) -> Result<usize> {
        self.db.purge_expired_sessions()
    }
    fn prune_agent_sessions(&self, before: i64) -> Result<u64> {
        self.db.prune_agent_sessions(before)
    }
    fn prune_client_events(&self, before: i64) -> Result<usize> {
        self.db.prune_client_events(before)
    }
    fn prune_client_runs(&self, before: i64) -> Result<usize> {
        self.db.prune_client_runs(before)
    }
    fn prune_snapshots(&self, before: i64) -> Result<usize> {
        self.db.prune_snapshots(before)
    }
    fn prune_alert_events(&self, before: i64) -> Result<usize> {
        self.db.prune_alert_events(before)
    }
    fn prune_bot_routine_runs(&self, before: i64) -> Result<usize> {
        self.db.prune_bot_routine_runs(before)
    }
}

/// 跑一轮。`now` 显式传入，测试可以站在任意时间点上。
pub fn run_once(state: &AppState, now: i64) {
    run_with(state, state, now);
}

fn run_with<O: Ops>(state: &AppState, ops: &O, now: i64) {
    let metrics_before = now - state.settings.get_int("metrics.retention_days") * DAY_SECS;
    match ops.prune_metrics(metrics_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期指标"),
        Err(e) => tracing::warn!(error = %e, "清理过期指标失败"),
    }

    let audit_before = now - state.settings.get_int("audit.retention_days") * DAY_SECS;
    match ops.prune_audit(audit_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期审计"),
        Err(e) => tracing::warn!(error = %e, "清理过期审计失败"),
    }

    let runs_before = now - state.settings.get_int("runs.retention_days") * DAY_SECS;
    match ops.prune_runs(runs_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期执行记录"),
        Err(e) => tracing::warn!(error = %e, "清理过期执行记录失败"),
    }
    // 例行任务回执与剧本运行共用 `runs.retention_days`。只删已终结的回执；
    // ok/failed/interrupted 按 finished_at，skipped 没有完成时间，按 updated_at。
    match ops.prune_bot_routine_runs(runs_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期例行任务回执"),
        Err(e) => tracing::warn!(error = %e, "清理过期例行任务回执失败"),
    }

    // 会话按自身的 `expires_at` 判断，不按天。
    match ops.purge_expired_sessions() {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期会话"),
        Err(e) => tracing::warn!(error = %e, "清理过期会话失败"),
    }

    let agent_before = now - state.settings.get_int("agent.retention_days") * DAY_SECS;
    match ops.prune_agent_sessions(agent_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期 Bot 会话"),
        Err(e) => tracing::warn!(error = %e, "清理过期 Bot 会话失败"),
    }

    // ZAO-03B：事件先于 run 清理；run 删除后事件由外键级联。oldest 水位在
    // 同一事务内单调前进，为 ZAO-03C 的 410/resync 提供持久依据。
    match ops.prune_client_events(agent_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期客户端事件"),
        Err(e) => tracing::warn!(error = %e, "清理过期客户端事件失败"),
    }
    match ops.prune_client_runs(runs_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期客户端运行"),
        Err(e) => tracing::warn!(error = %e, "清理过期客户端运行失败"),
    }
    // ZAO-03C：pending 附件 24 小时过期后立即 tombstone 并进 outbox；
    // 随后重试物理对象回收。失败留在 outbox，不影响下一次维护或其他清理。
    match state.db.expire_client_attachments(now) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已过期未完成上传的附件"),
        Err(e) => tracing::warn!(error = %e, "过期待上传附件失败"),
    }
    let (attachment_cleaned, attachment_failed) = crate::client_attachments::process_cleanup(state);
    if attachment_cleaned + attachment_failed > 0 {
        tracing::info!(
            cleaned = attachment_cleaned,
            failed = attachment_failed,
            "附件物理对象清理完成"
        );
    }

    // 主机快照固定保留 24 小时（调试数据，不进设置）
    let snapshots_before = now - DAY_SECS;
    match ops.prune_snapshots(snapshots_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期主机快照"),
        Err(e) => tracing::warn!(error = %e, "清理过期主机快照失败"),
    }

    // 告警发送记录固定保留 90 天（ADR-020 决策四，不进设置）
    let alert_events_before = now - ALERT_EVENTS_KEEP_DAYS * DAY_SECS;
    match ops.prune_alert_events(alert_events_before) {
        Ok(0) => {}
        Ok(n) => tracing::info!(rows = n, "已清理过期告警事件"),
        Err(e) => tracing::warn!(error = %e, "清理过期告警事件失败"),
    }

    refresh_certificates(state);
    // 先刷新 not_after，再按最新值挑出 30 天内到期的 ACME 证书。续期在独立的
    // tokio 任务里跑：certbot 可能耗时几分钟，不能把清理循环卡住。失败只影响
    // 那一张证书（后台任务自己写审计/日志），这里不等结果。
    crate::cert_renewal::spawn_due(state, now);
    // ADR-037：待回滚记录对账。定时器在 /run（tmpfs），重启会丢；记录在盘上。
    // 与证书续期一样放到独立任务，不阻塞清理循环。没有记录是常态，先同步看
    // 一眼，避免每轮都起一个空任务；同步测试没有 tokio 运行时时只告警跳过。
    if !zaobot_playbook::firewall_pending::list_records(&state.cfg.data_dir).is_empty() {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let bg_state = state.clone();
                handle.spawn(async move {
                    revert_firewall_pending(&bg_state, now).await;
                });
            }
            Err(_) => tracing::warn!("待回滚记录对账：没有 tokio 运行时，跳过本轮"),
        }
    }
    // ADR-057 §3.7：SSH 访问变更的待回滚记录对账。与防火墙同一套理由——
    // 定时器在 /run（tmpfs），重启会丢；记录在盘上。没有记录是常态。
    if !zaobot_playbook::access_pending::list_records(&state.cfg.data_dir).is_empty() {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let bg_state = state.clone();
                handle.spawn(async move {
                    reconcile_access_pending(&bg_state, now).await;
                });
            }
            Err(_) => tracing::warn!("访问配置待回滚记录对账：没有 tokio 运行时，跳过本轮"),
        }
    }
    rotate_logs(state);
    rotate_waf_block_log(state);
    prune_site_backups(state);
}

/// 对账待回滚记录。定时器在 `/run`（tmpfs），重启会丢；记录在盘上。
///
/// - 过期 → 立即回滚（走 `firewall_revert_now` 剧本，与手工入口同一路径）；
/// - 未过期但定时器不在 → 按剩余秒数重挂；
/// - `attempts >= MAX_ATTEMPTS` → 只 `warn!`，不再重试（避免坏记录每小时刷屏）。
///
/// 每一条独立处理，失败只 `warn!`：下一轮再试，不中断整轮维护。
async fn revert_firewall_pending(state: &AppState, now: i64) {
    use zaobot_playbook::firewall_pending::{MAX_ATTEMPTS, arm, remaining_secs, timer_active};

    for rec in zaobot_playbook::firewall_pending::list_records(&state.cfg.data_dir) {
        if rec.attempts >= MAX_ATTEMPTS {
            tracing::warn!(
                id = %rec.id,
                attempts = rec.attempts,
                "待回滚记录重试次数已用尽，不再自动重试"
            );
            continue;
        }

        if now >= rec.deadline_at {
            let pb = match find_playbook(state, "firewall_revert_now") {
                Ok(pb) => pb,
                Err(e) => {
                    tracing::warn!(id = %rec.id, error = ?e, "维护对账：找不到 firewall_revert_now");
                    continue;
                }
            };
            let started = match start_run(
                state,
                RunRequest {
                    bot_id: None,
                    pb: &pb,
                    params: BTreeMap::from([("id".to_string(), rec.id.clone())]),
                    dry: false,
                    username: "zaobot",
                    ip: "127.0.0.1",
                    trigger: "firewall_revert_reconcile",
                    reauth: ReauthProof::Verified,
                },
            ) {
                Ok(started) => started,
                Err(e) => {
                    tracing::warn!(id = %rec.id, error = ?e, "维护对账：启动自动回滚失败");
                    continue;
                }
            };
            match await_done(state, started).await {
                Ok(done) if done.status == "ok" => {}
                Ok(done) => tracing::warn!(
                    id = %rec.id,
                    status = %done.status,
                    "维护对账：自动回滚未成功，下一轮重试"
                ),
                Err(e) => tracing::warn!(id = %rec.id, error = ?e, "维护对账：自动回滚执行失败"),
            }
            continue;
        }

        if !timer_active(&state.runner, &rec.unit).await {
            let bin = match std::env::current_exe() {
                Ok(bin) => bin,
                Err(e) => {
                    tracing::warn!(
                        id = %rec.id,
                        error = %e,
                        "维护对账：无法确定 zaobot 可执行文件，跳过重挂"
                    );
                    continue;
                }
            };
            let secs = remaining_secs(&rec, now).max(1) as u64;
            if let Err(e) = arm(&state.runner, &state.cfg.data_dir, &rec, &bin, secs).await {
                tracing::warn!(id = %rec.id, error = %e, "维护对账：重挂自动回滚定时器失败");
            }
        }
    }
}

/// ADR-057 §3.7：SSH 访问变更的待回滚记录对账。
///
/// 与 [`revert_firewall_pending`] 同一套理由：systemd 瞬时定时器在 `/run`
/// （tmpfs），主机重启后丢失，而记录与快照留在盘上。判定顺序与 CLI
/// `zaobot access-revert <id>` 完全一致，避免两条路径给出不同结论：
///
/// - `attempts >= MAX_ATTEMPTS` → 只 `warn!`，不再重试、不删记录；
/// - 已过期 → 面板新会话 / sshd journal 新登录视为确认（删记录 + 审计
///   `access_revert_confirmed`）；否则恢复快照 + reload（删记录 + 审计
///   `access_auto_revert`）；恢复失败 `bump_attempts` 并 `warn!`；
/// - 未过期但定时器不在 → 按剩余秒数重挂。
///
/// 每一条独立处理，单条失败只 `warn!`，不中断整轮。
pub async fn reconcile_access_pending(state: &AppState, now: i64) {
    reconcile_access_pending_with(state, now, &state.runner, Path::new("/")).await;
}

/// 启动时立即对账（后台任务）。`serve()` 在 state 构建完成后调用一次，
/// 不等结果——重启后 `/run` 里的定时器已丢失，必须尽快重挂或回滚。
pub fn reconcile_access_pending_now(state: AppState) {
    if zaobot_playbook::access_pending::list_records(&state.cfg.data_dir).is_empty() {
        return;
    }
    let now = zaobot_playbook::time::now_secs();
    tokio::spawn(async move {
        reconcile_access_pending(&state, now).await;
    });
}

/// 可注入 runner 与配置根的对账实现：生产 `root` 固定 `/`，测试用临时目录，
/// 绝不真碰宿主的 `/etc/ssh`。
pub async fn reconcile_access_pending_with(
    state: &AppState,
    now: i64,
    runner: &std::sync::Arc<dyn zaobot_tools::CommandRunner>,
    root: &Path,
) {
    use zaobot_playbook::access_pending::{
        MAX_ATTEMPTS, arm, bump_attempts, delete_all, list_records, remaining_secs, restore,
        ssh_login_since, zaobot_session_since,
    };

    for rec in list_records(&state.cfg.data_dir) {
        // 先看定时器：仍在活动就整条跳过（过期与未过期都跳过），交给定时器
        // 自己触发。否则启动对账与 systemd 定时器可能同时恢复、双重 reload。
        // 定时器触发后（`--collect`）会消失，下一轮对账自然接管。
        if zaobot_playbook::firewall_pending::timer_active(runner, &rec.unit).await {
            continue;
        }

        if rec.attempts >= MAX_ATTEMPTS {
            tracing::warn!(
                id = %rec.id,
                attempts = rec.attempts,
                trigger = %rec.trigger,
                "访问配置待回滚记录重试次数已用尽，不再自动重试"
            );
            continue;
        }

        if now >= rec.deadline_at {
            // 与 CLI 相同顺序：先面板会话，没有再查 sshd journal。两者
            // 查询失败都按「没有新登录」降级并告警——宁可多回滚一次。
            let mut new_login = false;
            match zaobot_session_since(&state.cfg.db_path(), rec.created_at) {
                Ok(v) => new_login = v,
                Err(e) => tracing::warn!(
                    id = %rec.id,
                    error = %e,
                    "维护对账：检查面板登录失败，按没有新登录处理"
                ),
            }
            if !new_login {
                match ssh_login_since(runner, rec.created_at).await {
                    Ok(v) => new_login = v,
                    Err(e) => tracing::warn!(
                        id = %rec.id,
                        error = %e,
                        "维护对账：检查 SSH 登录失败，按没有新登录处理"
                    ),
                }
            }

            let detail = format!(
                "id={} trigger={} service={}",
                rec.id, rec.trigger, rec.service
            );
            if new_login {
                match delete_all(&state.cfg.data_dir, &rec.id) {
                    Ok(()) => {
                        access_audit(state, "access_revert_confirmed", &detail);
                        tracing::info!(
                            id = %rec.id,
                            trigger = %rec.trigger,
                            "维护对账：检测到变更后的新登录，已保留 SSH 变更"
                        );
                    }
                    Err(e) => tracing::warn!(
                        id = %rec.id,
                        error = %e,
                        "维护对账：确认后删除记录失败，下一轮重试"
                    ),
                }
                continue;
            }

            match restore(runner, &state.cfg.data_dir, &rec, root).await {
                Ok(()) => match delete_all(&state.cfg.data_dir, &rec.id) {
                    Ok(()) => {
                        access_audit(state, "access_auto_revert", &detail);
                        tracing::info!(
                            id = %rec.id,
                            trigger = %rec.trigger,
                            "维护对账：已自动回滚 SSH 变更"
                        );
                    }
                    Err(e) => tracing::warn!(
                        id = %rec.id,
                        error = %e,
                        "维护对账：回滚成功但删除记录失败，下一轮重试"
                    ),
                },
                Err(e) => {
                    if let Err(bump) = bump_attempts(&state.cfg.data_dir, &rec.id) {
                        tracing::warn!(
                            id = %rec.id,
                            error = %bump,
                            "维护对账：更新重试次数失败"
                        );
                    }
                    tracing::warn!(
                        id = %rec.id,
                        error = %e,
                        "维护对账：自动回滚 SSH 变更失败，下一轮重试"
                    );
                }
            }
            continue;
        }

        // 未过期且上面已确认定时器不在（重启后 /run 丢失）：按剩余秒数重挂。
        // `timer_active` 会拼 `{unit}.timer`；access 记录的 unit 已是
        // `zaobot-access-revert-<id>`，可直接复用。
        let bin = match std::env::current_exe() {
            Ok(bin) => bin,
            Err(e) => {
                tracing::warn!(
                    id = %rec.id,
                    error = %e,
                    "维护对账：无法确定 zaobot 可执行文件，跳过重挂"
                );
                continue;
            }
        };
        let secs = remaining_secs(&rec, now).max(1) as u64;
        if let Err(e) = arm(runner, &state.cfg.data_dir, &rec, &bin, secs).await {
            tracing::warn!(id = %rec.id, error = %e, "维护对账：重挂自动回滚定时器失败");
        }
    }
}

/// 对账写审计是 best-effort：回滚/确认已经完成，写库失败只告警。
fn access_audit(state: &AppState, action: &str, detail: &str) {
    if let Err(e) = state
        .db
        .audit(None, Some("zaobot"), Some("local"), action, Some(detail))
    {
        tracing::warn!(error = %e, action, "维护对账：写审计失败");
    }
}

/// 每小时重读一遍证书文件，把 `not_after` / `fingerprint` 更新到最新。
///
/// `path` / `acme` 源的文件归外部管、`upload` 的文件可能被用户手动换掉；
/// 两种情况都靠这次重读追上变化。文件不存在或解析失败只 `warn!`：记录留着，
/// 列表靠路径现算 `usable: false`，用户能在界面上看到「文件不存在」并决定删除。
fn refresh_certificates(state: &AppState) {
    let rows = match state.db.list_certificates() {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "读取证书列表失败，跳过本轮刷新");
            return;
        }
    };
    if rows.is_empty() {
        return;
    }
    let tmp = state.cfg.data_dir.join("certs").join(".tmp");
    for row in rows {
        let pem = match std::fs::read_to_string(&row.cert_path) {
            Ok(pem) => pem,
            Err(e) => {
                tracing::warn!(
                    id = %row.id,
                    path = %row.cert_path,
                    error = %e,
                    "证书文件不可读，保留原记录"
                );
                continue;
            }
        };
        match zaobot_core::cert::inspect_cert_in(&pem, &tmp) {
            Ok(info) => {
                if info.not_after == row.not_after && info.fingerprint == row.fingerprint {
                    continue;
                }
                match state
                    .db
                    .update_certificate_meta(&row.id, info.not_after, &info.fingerprint)
                {
                    Ok(true) => tracing::info!(id = %row.id, "已刷新证书到期时间与指纹"),
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(id = %row.id, error = %e, "写回证书元数据失败")
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    id = %row.id,
                    path = %row.cert_path,
                    error = %e,
                    "证书解析失败，保留原记录"
                );
            }
        }
    }
}

// ---------------- 站点日志轮转（M16-05） ----------------

/// 扫 `<site_root>/logs/*.log`，逐个尝试轮转。
///
/// 只认扩展名恰为 `log` 的普通文件：`.1` 自己的扩展名是 `1`，天然不会
/// 被再次轮转。目录不存在（还没建过站）直接返回。
fn rotate_logs(state: &AppState) {
    let dir = state.cfg.data_dir.join("nginx").join("logs");
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("log"))
        .collect();
    entries.sort();
    for path in entries {
        match rotate_one(&path) {
            Ok(true) => tracing::info!(path = %path.display(), "站点日志已轮转"),
            Ok(false) => {}
            Err(e) => tracing::warn!(path = %path.display(), error = %e, "站点日志轮转失败"),
        }
    }
}

/// 单个文件：> 50 MB → rename 覆盖同名 `.1`，再建空 `.log` 并保留原 mode。
///
/// 顺序固定为「先 rename 再 create」：rename 是原子的，旧 `.1` 被整份替换；
/// 新文件立刻补上，nginx 下一次打开路径时拿到的是新的 inode。正在写旧
/// inode 的 nginx worker 会继续写 `.1`，直到 reload（回复里说明）。
/// 创建新文件失败时原日志已经在 `.1` 里，不丢数据——只是 `nginx` 需要
/// 重新打开日志，面板只 `warn!`。
fn rotate_one(path: &Path) -> io::Result<bool> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() || meta.len() <= LOG_ROTATE_BYTES {
        return Ok(false);
    }
    let mode = meta.permissions().mode() & 0o7777;
    let mut rotated = path.as_os_str().to_os_string();
    rotated.push(".1");
    let rotated = PathBuf::from(rotated);
    std::fs::rename(path, &rotated)?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    Ok(true)
}

// ---------------- WAF 拦截日志轮转（R-21b / C5） ----------------

/// 与 `routes_waf` 相同的设置键。
const WAF_SETTINGS_KEY: &str = "waf.settings";

/// 串行化轮转：维护循环本身单线程，但并发/重复调用要幂等。重复执行时
/// 第一次已把当前文件截断为 0，第二次看到 0 字节直接返回。
static WAF_ROTATE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, PartialEq, Eq)]
enum BlockLogOutcome {
    Missing,
    NonRegular,
    BelowLimit { bytes: u64 },
    Rotated { bytes: u64, keep: u32 },
}

/// 每轮现读 `waf.settings`；缺失用默认值，解析失败/读库失败 warn 后回落默认。
/// 存进去的值也可能被手改，防御性地 clamp 到硬上限。
fn waf_block_log_policy(state: &AppState) -> (u64, u32) {
    let defaults = (DEFAULT_BLOCK_LOG_MAX_BYTES, DEFAULT_BLOCK_LOG_KEEP);
    match state.db.get_setting(WAF_SETTINGS_KEY) {
        Ok(Some(raw)) => match serde_json::from_str::<zaobot_waf::WafSettings>(&raw) {
            Ok(s) => (
                s.block_log_max_bytes
                    .clamp(MIN_BLOCK_LOG_BYTES, MAX_BLOCK_LOG_BYTES),
                s.block_log_keep
                    .clamp(MIN_BLOCK_LOG_KEEP, MAX_BLOCK_LOG_KEEP),
            ),
            Err(e) => {
                tracing::warn!(error = %e, "WAF 设置无法解析，日志轮转使用默认值");
                defaults
            }
        },
        Ok(None) => defaults,
        Err(e) => {
            tracing::warn!(error = %e, "读取 WAF 设置失败，日志轮转使用默认值");
            defaults
        }
    }
}

/// 只轮转 `{data_dir}/waf/block.log`：canonicalize 数据目录与 `waf/` 目录后
/// 校验前缀，任何越界（例如 `waf` 被换成指向外部的符号链接）都拒绝。
/// 不写 nginx/logrotate 配置、不发信号、不跑外部命令。
fn rotate_waf_block_log(state: &AppState) {
    let (max_bytes, keep) = waf_block_log_policy(state);
    let _guard = WAF_ROTATE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let root = match std::fs::canonicalize(&state.cfg.data_dir) {
        Ok(root) => root,
        Err(e) => {
            tracing::warn!(
                dir = %state.cfg.data_dir.display(),
                error = %e,
                "WAF 日志轮转：数据目录不可用，跳过"
            );
            return;
        }
    };
    let waf_dir = state.cfg.data_dir.join("waf");
    let real_dir = match std::fs::canonicalize(&waf_dir) {
        Ok(dir) => dir,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!(
                dir = %waf_dir.display(),
                error = %e,
                "WAF 日志轮转：读取日志目录失败，跳过"
            );
            return;
        }
    };
    if !real_dir.starts_with(&root) {
        tracing::warn!(
            dir = %real_dir.display(),
            root = %root.display(),
            "WAF 日志轮转：日志目录不在面板数据目录内，拒绝"
        );
        return;
    }

    let path = real_dir.join("block.log");
    match rotate_block_log_file(&path, max_bytes, keep) {
        Ok(BlockLogOutcome::Missing | BlockLogOutcome::BelowLimit { .. }) => {}
        Ok(BlockLogOutcome::NonRegular) => {
            tracing::warn!(path = %path.display(), "WAF 拦截日志不是普通文件，跳过轮转");
        }
        Ok(BlockLogOutcome::Rotated { bytes, keep }) => {
            tracing::info!(
                path = %path.display(),
                bytes,
                keep,
                "WAF 拦截日志已轮转（copy+truncate）"
            );
        }
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                max_bytes,
                keep,
                error = %e,
                "WAF 拦截日志轮转失败，跳过"
            );
        }
    }
}

/// 单个文件的轮转判断。只认普通文件；符号链接/目录/设备等跳过。
fn rotate_block_log_file(path: &Path, max_bytes: u64, keep: u32) -> io::Result<BlockLogOutcome> {
    let Some(meta) = symlink_meta_if_exists(path)? else {
        return Ok(BlockLogOutcome::Missing);
    };
    if !meta.file_type().is_file() {
        return Ok(BlockLogOutcome::NonRegular);
    }
    let bytes = meta.len();
    if bytes <= max_bytes {
        return Ok(BlockLogOutcome::BelowLimit { bytes });
    }

    shift_archives(path, keep)?;
    copy_to_dot_one(path, &meta)?;
    // 截断失败时保留 `.1`（完整副本），当前文件也可能已被截断；不删副本，
    // 避免丢数据。下一次维护会继续尝试。
    truncate_block_log(path)?;
    // 只有在轮转成功后才清理超出新 keep 的旧副本（例如把保留份数从 10 调成 1）。
    // 清理尽力而为：失败只 warn，不改变本次轮转结果。
    cleanup_old_archives(path, keep);
    Ok(BlockLogOutcome::Rotated { bytes, keep })
}

/// 删掉 `block.log.<N>` 中 `N > keep` 的旧副本。只删同一目录内的普通文件；
/// 目录/符号链接占位 warn 后跳过（不中止）；单个删除失败也只 warn。
fn cleanup_old_archives(path: &Path, keep: u32) {
    cleanup_old_archives_with(path, keep, |slot| std::fs::remove_file(slot));
}

/// 可注入删除动作的版本，测试用来模拟清理失败。
fn cleanup_old_archives_with<F>(path: &Path, keep: u32, remove: F)
where
    F: Fn(&Path) -> io::Result<()>,
{
    let Some(dir) = path.parent() else {
        return;
    };
    let Some(base) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let prefix = format!("{base}.");
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "读取 WAF 日志目录失败，跳过旧副本清理");
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "读取 WAF 日志目录项失败，继续");
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(suffix) = name.strip_prefix(&prefix) else {
            continue;
        };
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(index) = suffix.parse::<u32>() else {
            continue;
        };
        if index <= keep {
            continue;
        }
        let slot = entry.path();
        match std::fs::symlink_metadata(&slot) {
            Ok(meta) if meta.file_type().is_file() => {
                if let Err(e) = remove(&slot) {
                    tracing::warn!(
                        path = %slot.display(),
                        error = %e,
                        "清理旧 WAF 日志副本失败，继续"
                    );
                }
            }
            Ok(_) => {
                tracing::warn!(
                    path = %slot.display(),
                    "旧 WAF 日志副本不是普通文件，跳过清理"
                );
            }
            Err(e) => {
                tracing::warn!(
                    path = %slot.display(),
                    error = %e,
                    "读取旧 WAF 日志副本信息失败，继续"
                );
            }
        }
    }
}

/// 把 `.1..keep-1` 依次后移一位，删掉最旧的 `.keep`。任一槽位不是普通文件就
/// 报错中止——不 move 目录/符号链接，也不截断当前日志。
fn shift_archives(path: &Path, keep: u32) -> io::Result<()> {
    // 先验证所有槽位（不存在或普通文件），再动任何一个：避免移到一半才发现
    // 目录/符号链接占位，留下断裂的副本链。
    for index in 1..=keep {
        let slot = archived_path(path, index);
        if let Some(meta) = symlink_meta_if_exists(&slot)? {
            if !meta.file_type().is_file() {
                return Err(io::Error::other(format!("{} 不是普通文件", slot.display())));
            }
        }
    }
    let oldest = archived_path(path, keep);
    if symlink_meta_if_exists(&oldest)?.is_some() {
        std::fs::remove_file(&oldest)?;
    }
    for index in (1..keep).rev() {
        let from = archived_path(path, index);
        if symlink_meta_if_exists(&from)?.is_some() {
            std::fs::rename(&from, archived_path(path, index + 1))?;
        }
    }
    Ok(())
}

/// 复制当前日志到 `.1`，保留源文件 mode，并 `sync_all` 后再返回。
/// 失败时删掉半份 `.1`，当前文件不动。
fn copy_to_dot_one(path: &Path, meta: &std::fs::Metadata) -> io::Result<()> {
    let dest = archived_path(path, 1);
    let mut src = std::fs::File::open(path)?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&dest)?;
    if let Err(e) = io::copy(&mut src, &mut out).and_then(|_| out.sync_all()) {
        drop(out);
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    let mode = meta.permissions().mode() & 0o7777;
    if let Err(e) = out.set_permissions(std::fs::Permissions::from_mode(mode)) {
        drop(out);
        let _ = std::fs::remove_file(&dest);
        return Err(e);
    }
    Ok(())
}

/// 原地截断：保持同一 inode，nginx 手里的句柄继续有效。
fn truncate_block_log(path: &Path) -> io::Result<()> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)?;
    file.sync_all()
}

fn archived_path(path: &Path, index: u32) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

fn symlink_meta_if_exists(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// ---------------- 站点备份保留（M16-06） ----------------

/// 备份文件名里的可排序键。**按文件名里的时间戳排，不按 mtime**：
/// 同一秒内连点两次备份时，两份文件的 mtime 可能相同，而名字里带
/// `-1` / `-2` 的碰撞后缀与 pre-restore 标记才是稳定的先后依据。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SiteBackupKey {
    /// `YYYYmmdd-HHMMSS`（UTC，字典序即时间序）
    stamp: String,
    /// 同一时间戳内，pre-restore 是恢复动作刚生成的，应排在主备份之后
    /// （false < true）。
    pre_restore: bool,
    /// 同秒碰撞后缀序号，越大越新。
    seq: u32,
    mtime: i64,
    name: String,
}

/// `<domain>-<YYYYmmdd-HHMMSS>[-N][-pre-restore].tar.gz`。
///
/// 域名自己可以带连字符（`my-site.com`），所以先剥固定后缀，再从末尾找
/// 时间戳；只有「去掉 `-N` 之后仍以合法时间戳结尾」时才承认 `N` 是碰撞
/// 后缀——否则会把 `...-000000` 的秒数错当成序号。
fn parse_site_backup_name(name: &str, mtime: i64) -> Option<(String, SiteBackupKey)> {
    let stem = name.strip_suffix(".tar.gz")?;
    let (stem, pre_restore) = match stem.strip_suffix("-pre-restore") {
        Some(rest) => (rest, true),
        None => (stem, false),
    };
    let (stem, seq) = match stem.rsplit_once('-') {
        Some((head, tail))
            if !tail.is_empty()
                && tail.len() <= 6
                && tail.chars().all(|c| c.is_ascii_digit())
                && has_stamp_suffix(head) =>
        {
            (head, tail.parse::<u32>().ok()?)
        }
        _ => (stem, 0),
    };
    if stem.len() < 17 {
        return None;
    }
    let (domain, stamp) = stem.split_at(stem.len() - 15);
    let domain = domain.strip_suffix('-')?;
    if !valid_stamp(stamp) || !safe_backup_domain(domain) {
        return None;
    }
    Some((
        domain.to_string(),
        SiteBackupKey {
            stamp: stamp.to_string(),
            pre_restore,
            seq,
            mtime,
            name: name.to_string(),
        },
    ))
}

fn valid_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 15
        && b[8] == b'-'
        && b[..8].iter().all(|c| c.is_ascii_digit())
        && b[9..].iter().all(|c| c.is_ascii_digit())
}

fn has_stamp_suffix(s: &str) -> bool {
    if s.len() < 17 {
        return false;
    }
    let (head, stamp) = s.split_at(s.len() - 15);
    head.ends_with('-') && valid_stamp(stamp)
}

fn safe_backup_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 253
        && !domain.contains("..")
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn site_backups_dir(state: &AppState) -> PathBuf {
    state.cfg.data_dir.join("backups").join("sites")
}

/// 每站保留最新 10 份，超出按文件名时间戳删最旧。**每站**而不是全局：
/// 一个天天备份的站点不该把另一个站点的恢复点挤掉。
///
/// 由每小时维护调用；备份 / 恢复接口在跑完后也顺手调一次，理由是 F-18b
/// 的「连续 11 次备份只留 10 份」不该等一个小时。删除失败只 `warn!`：
/// 少删一份不是故障，下一轮还会再试。
pub(crate) fn prune_site_backups(state: &AppState) {
    let dir = site_backups_dir(state);
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut groups: std::collections::BTreeMap<String, Vec<(SiteBackupKey, PathBuf)>> =
        std::collections::BTreeMap::new();
    for entry in rd.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) => {
                tracing::warn!(file = %path.display(), error = %e, "读取站点备份信息失败");
                continue;
            }
        };
        // 只删普通文件：软链（无论指向哪）与目录都不碰。
        if !meta.file_type().is_file() {
            continue;
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let Some((domain, key)) = parse_site_backup_name(name, mtime) else {
            continue;
        };
        groups.entry(domain).or_default().push((key, path));
    }

    for (domain, mut files) in groups {
        if files.len() <= SITE_BACKUP_KEEP {
            continue;
        }
        // 新的在前；稳定排序后前 10 份留下，其余删除。
        files.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, path) in files.drain(SITE_BACKUP_KEEP..) {
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    tracing::info!(domain = %domain, file = %path.display(), "已清理旧站点备份")
                }
                Err(e) => {
                    tracing::warn!(domain = %domain, file = %path.display(), error = %e, "清理旧站点备份失败")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use zaobot_core::Db;
    use zaobot_core::metrics::MetricSample;
    use zaobot_core::model::RunRecord;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn state() -> (AppState, Db) {
        let cfg = zaobot_core::config::test_config("maintenance");
        cfg.ensure_dirs().unwrap();
        let db = Db::open(&cfg.db_path()).unwrap();
        let state = AppState::for_test(cfg, db.clone());
        (state, db)
    }

    fn metric(ts: i64) -> MetricSample {
        MetricSample {
            ts,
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
            // M19-01 新增列，与本用例无关，取 0
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        }
    }

    fn run(id: &str, status: &str, started_at: i64) -> RunRecord {
        RunRecord {
            id: id.into(),
            playbook_id: "pb".into(),
            playbook_name: "测试剧本".into(),
            status: status.into(),
            dry_run: false,
            trigger: "manual".into(),
            started_at,
            finished_at: Some(started_at + 1),
            username: "admin".into(),
            params: "{}".into(),
            report: "[]".into(),
            acked_at: None,
            bot_id: None,
        }
    }

    const NOW: i64 = 10_000 * DAY_SECS;

    #[test]
    fn run_once_prunes_expired_rows_from_every_table() {
        let (state, db) = state();

        // 指标：缺省保留 7 天
        db.insert_metric(&metric(NOW - 8 * DAY_SECS)).unwrap();
        db.insert_metric(&metric(NOW - DAY_SECS)).unwrap();

        // 审计：缺省保留 365 天
        db.audit_at(NOW - 366 * DAY_SECS, None, None, None, "old", None)
            .unwrap();
        db.audit_at(NOW - DAY_SECS, None, None, None, "fresh", None)
            .unwrap();

        // 执行记录：缺省保留 180 天（running / queued 的保护在 db 单测里）
        db.insert_run(&run("old-ok", "ok", NOW - 181 * DAY_SECS))
            .unwrap();
        db.insert_run(&run("fresh-ok", "ok", NOW - DAY_SECS))
            .unwrap();

        // 会话：按 expires_at 判断
        let user = db
            .create_user(
                "admin",
                &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
                false,
            )
            .unwrap();
        db.create_session(
            user,
            &zaobot_core::auth::hash_token("old"),
            -DAY_SECS,
            None,
            None,
        )
        .unwrap();
        db.create_session(
            user,
            &zaobot_core::auth::hash_token("live"),
            DAY_SECS,
            None,
            None,
        )
        .unwrap();

        run_once(&state, NOW);

        assert_eq!(db.metrics_since(0, 1).unwrap().len(), 1, "指标应剩一条");
        assert_eq!(db.recent_audit(10).unwrap().len(), 1, "审计应剩一条");
        let runs = db.list_runs(10).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].id, "fresh-ok");

        assert!(
            db.session_identity(&zaobot_core::auth::hash_token("old"), 0)
                .unwrap()
                .is_none()
        );
        assert!(
            db.session_identity(&zaobot_core::auth::hash_token("live"), 0)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn host_snapshots_keep_23_hours_and_drop_25_hours() {
        let (state, db) = state();
        db.insert_snapshot(NOW - 25 * 3_600, "processes", r#"[{"pid":1}]"#)
            .unwrap();
        db.insert_snapshot(NOW - 23 * 3_600, "failed_services", "[]")
            .unwrap();

        run_once(&state, NOW);

        assert!(
            db.snapshots("processes", 0, i64::MAX, 10)
                .unwrap()
                .is_empty(),
            "25 小时前的快照必须清掉"
        );
        let kept = db.snapshots("failed_services", 0, i64::MAX, 10).unwrap();
        assert_eq!(kept.len(), 1, "23 小时前的必须保留");
        assert_eq!(kept[0].ts, NOW - 23 * 3_600);
    }

    #[test]
    fn alert_events_keep_89_days_and_drop_91_days() {
        let (state, db) = state();
        let edge = NOW - ALERT_EVENTS_KEEP_DAYS * DAY_SECS;
        db.insert_alert_event(
            NOW - 91 * DAY_SECS,
            "a_old",
            "旧规则",
            "firing",
            Some(91.0),
            None,
        )
        .unwrap();
        db.insert_alert_event(edge, "a_edge", "边界规则", "resolved", Some(90.0), None)
            .unwrap();
        db.insert_alert_event(
            NOW - 89 * DAY_SECS,
            "a_new",
            "新规则",
            "firing",
            Some(89.0),
            None,
        )
        .unwrap();

        run_once(&state, NOW);

        let rows = db.alert_events(10).unwrap();
        let ids: Vec<&str> = rows.iter().map(|r| r.rule_id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["a_new", "a_edge"],
            "超过 90 天的删掉；恰好 90 天与 89 天的保留"
        );
        assert_eq!(rows[1].ts, edge, "cutoff 是 `ts < before`，恰好 90 天不删");
    }

    #[test]
    fn run_once_prunes_bot_routine_receipts_with_the_runs_retention() {
        let (state, _db) = state();
        struct Counting<'a> {
            state: &'a AppState,
            called: std::cell::Cell<Option<i64>>,
        }
        impl Ops for Counting<'_> {
            fn prune_metrics(&self, before: i64) -> Result<usize> {
                self.state.db.prune_metrics(before)
            }
            fn prune_audit(&self, before: i64) -> Result<usize> {
                self.state.db.prune_audit(before)
            }
            fn prune_runs(&self, before: i64) -> Result<usize> {
                self.state.db.prune_runs(before)
            }
            fn purge_expired_sessions(&self) -> Result<usize> {
                self.state.db.purge_expired_sessions()
            }
            fn prune_agent_sessions(&self, before: i64) -> Result<u64> {
                self.state.db.prune_agent_sessions(before)
            }
            fn prune_client_events(&self, before: i64) -> Result<usize> {
                self.state.db.prune_client_events(before)
            }
            fn prune_client_runs(&self, before: i64) -> Result<usize> {
                self.state.db.prune_client_runs(before)
            }
            fn prune_snapshots(&self, before: i64) -> Result<usize> {
                self.state.db.prune_snapshots(before)
            }
            fn prune_alert_events(&self, before: i64) -> Result<usize> {
                self.state.db.prune_alert_events(before)
            }
            fn prune_bot_routine_runs(&self, before: i64) -> Result<usize> {
                self.called.set(Some(before));
                Ok(0)
            }
        }
        let ops = Counting {
            state: &state,
            called: std::cell::Cell::new(None),
        };
        run_with(&state, &ops, NOW);
        let expected = NOW - state.settings.get_int("runs.retention_days") * DAY_SECS;
        assert_eq!(
            ops.called.get(),
            Some(expected),
            "例行回执必须与 runs 共用保留期并被维护循环调用"
        );
    }

    #[test]
    fn run_once_respects_changed_retention() {
        let (state, db) = state();
        // 监控保留期改成 1 天：8 天前的点现在该删。
        state
            .settings
            .update(&BTreeMap::from([(
                "metrics.retention_days".to_string(),
                "1".to_string(),
            )]))
            .unwrap();
        db.insert_metric(&metric(NOW - 8 * DAY_SECS)).unwrap();
        db.insert_metric(&metric(NOW - 12 * 3_600)).unwrap();

        run_once(&state, NOW);
        let left = db.metrics_since(0, 1).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].ts, NOW - 12 * 3_600);
    }

    #[test]
    fn one_failure_does_not_stop_others() {
        let (state, db) = state();
        db.insert_metric(&metric(NOW - 8 * DAY_SECS)).unwrap();

        // 审计这一步注入失败，其余项必须照常执行。
        struct Flaky<'a>(&'a AppState);
        impl Ops for Flaky<'_> {
            fn prune_metrics(&self, before: i64) -> Result<usize> {
                self.0.db.prune_metrics(before)
            }
            fn prune_audit(&self, _before: i64) -> Result<usize> {
                Err(zaobot_core::CoreError::Invalid("注入的失败".into()))
            }
            fn prune_runs(&self, before: i64) -> Result<usize> {
                self.0.db.prune_runs(before)
            }
            fn purge_expired_sessions(&self) -> Result<usize> {
                self.0.db.purge_expired_sessions()
            }
            fn prune_agent_sessions(&self, before: i64) -> Result<u64> {
                self.0.db.prune_agent_sessions(before)
            }
            fn prune_client_events(&self, before: i64) -> Result<usize> {
                self.0.db.prune_client_events(before)
            }
            fn prune_client_runs(&self, before: i64) -> Result<usize> {
                self.0.db.prune_client_runs(before)
            }
            fn prune_snapshots(&self, before: i64) -> Result<usize> {
                self.0.db.prune_snapshots(before)
            }
            fn prune_alert_events(&self, before: i64) -> Result<usize> {
                self.0.db.prune_alert_events(before)
            }
            fn prune_bot_routine_runs(&self, before: i64) -> Result<usize> {
                self.0.db.prune_bot_routine_runs(before)
            }
        }

        run_with(&state, &Flaky(&state), NOW);
        assert_eq!(
            db.metrics_since(0, 1).unwrap().len(),
            0,
            "审计失败不该挡住指标清理"
        );
    }

    // ---------------- ADR-057：SSH 访问待回滚记录对账 ----------------

    fn access_record(
        id: &str,
        deadline_at: i64,
        attempts: u32,
    ) -> zaobot_playbook::access_pending::AccessRevertRecord {
        use zaobot_playbook::access_pending as ap;
        ap::AccessRevertRecord {
            version: ap::RECORD_VERSION,
            id: id.into(),
            unit: ap::unit_name(id).unwrap(),
            trigger: ap::TRIGGER_SSH_HARDEN.into(),
            created_at: deadline_at - 600,
            deadline_at,
            attempts,
            service: "ssh".into(),
            files: vec![ap::SnapshotFile {
                path: "/etc/ssh/sshd_config".into(),
                existed: false,
                snapshot_name: "sshd_config".into(),
            }],
        }
    }

    /// 定时器不在（`is-active` 失败）、恢复所需的命令全部成功。
    fn restore_runner() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args(
                    "systemctl",
                    &["is-active"],
                    CmdOutput::fail(3, "inactive\n"),
                )
                .stub_args("systemctl", &["reload"], CmdOutput::ok(""))
                .stub_ok("journalctl", "")
                .stub_ok("sshd", ""),
        )
    }

    /// 已过期记录：定时器不在 → 恢复快照、写 `access_auto_revert` 审计并删记录。
    #[tokio::test]
    async fn reconcile_access_expired_restores_and_deletes() {
        use zaobot_playbook::access_pending;
        let runner = restore_runner();
        let (st, db) = state_with_runner("access-reconcile-expired", runner.clone());
        let root = tempfile_root("access-reconcile-expired");
        std::fs::create_dir_all(root.join("etc/ssh")).unwrap();
        std::fs::write(root.join("etc/ssh/sshd_config"), b"Port 22\n").unwrap();
        let id = "0123456789abcdef";
        let files = access_pending::snapshot_files(
            &st.cfg.data_dir,
            id,
            &root,
            access_pending::SSH_CONFIG_FILES,
        )
        .unwrap();
        let mut rec = access_record(id, NOW - 1, 0);
        rec.files = files;
        access_pending::write_record(&st.cfg.data_dir, &rec).unwrap();
        // 模拟变更后的盘面。
        std::fs::write(root.join("etc/ssh/sshd_config"), b"Port 2222\n").unwrap();

        reconcile_access_pending_with(&st, NOW, &(runner.clone() as Arc<dyn CommandRunner>), &root)
            .await;

        assert_eq!(
            std::fs::read(root.join("etc/ssh/sshd_config")).unwrap(),
            b"Port 22\n",
            "过期记录必须恢复快照"
        );
        assert!(
            !access_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "回滚成功后记录必须删除"
        );
        let actions: Vec<String> = db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .map(|e| e.action)
            .collect();
        assert!(
            actions.iter().any(|a| a == "access_auto_revert"),
            "{actions:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 未过期且定时器不在（重启后 /run 丢失）→ 按剩余秒数重挂，不恢复。
    #[tokio::test]
    async fn reconcile_access_unexpired_arms_a_timer() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "systemctl",
                    &["is-active"],
                    CmdOutput::fail(3, "inactive\n"),
                )
                .stub_ok("systemd-run", ""),
        );
        let (st, _db) = state_with_runner("access-reconcile-arm", runner.clone());
        let id = "abcdef0123456789";
        zaobot_playbook::access_pending::write_record(
            &st.cfg.data_dir,
            &access_record(id, NOW + 120, 0),
        )
        .unwrap();

        reconcile_access_pending_with(
            &st,
            NOW,
            &(runner.clone() as Arc<dyn CommandRunner>),
            Path::new("/"),
        )
        .await;

        let calls = runner.calls();
        let arm_call = calls
            .iter()
            .find(|c| c.starts_with("systemd-run "))
            .unwrap_or_else(|| panic!("定时器不在时必须重挂：{calls:?}"));
        assert!(arm_call.contains("--on-active=120s"), "{arm_call}");
        assert!(
            arm_call.contains(&format!("--unit=zaobot-access-revert-{id}")),
            "{arm_call}"
        );
        assert!(
            zaobot_playbook::access_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "重挂不能删除记录"
        );
    }

    /// 次数用尽：既不重挂也不恢复，记录留盘。
    #[tokio::test]
    async fn reconcile_access_gives_up_after_max_attempts() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args(
                    "systemctl",
                    &["is-active"],
                    CmdOutput::fail(3, "inactive\n"),
                )
                .stub_ok("systemd-run", "")
                .stub_ok("journalctl", "")
                .stub_ok("sshd", ""),
        );
        let (st, _db) = state_with_runner("access-reconcile-max", runner.clone());
        let id = "fedcba9876543210";
        zaobot_playbook::access_pending::write_record(
            &st.cfg.data_dir,
            &access_record(id, NOW - 1, zaobot_playbook::access_pending::MAX_ATTEMPTS),
        )
        .unwrap();

        reconcile_access_pending_with(
            &st,
            NOW,
            &(runner.clone() as Arc<dyn CommandRunner>),
            Path::new("/"),
        )
        .await;

        let calls = runner.calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("systemd-run ")),
            "次数用尽后不能再挂定时器：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("journalctl")),
            "次数用尽后不再查登录：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("sshd ")),
            "次数用尽后不再恢复：{calls:?}"
        );
        assert!(
            zaobot_playbook::access_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "记录留在盘上供人工排查"
        );
    }

    /// 定时器仍活跃：整条跳过，交给 systemd 定时器自己触发——不恢复、不重挂。
    #[tokio::test]
    async fn reconcile_access_skips_when_the_timer_is_still_active() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n"))
                .stub_ok("systemd-run", "")
                .stub_ok("journalctl", "")
                .stub_ok("sshd", ""),
        );
        let (st, _db) = state_with_runner("access-reconcile-active", runner.clone());
        let id = "0123456789abcdea";
        // 已过期也要跳过：定时器会自己触发 CLI 回滚。
        zaobot_playbook::access_pending::write_record(
            &st.cfg.data_dir,
            &access_record(id, NOW - 1, 0),
        )
        .unwrap();

        reconcile_access_pending_with(
            &st,
            NOW,
            &(runner.clone() as Arc<dyn CommandRunner>),
            Path::new("/"),
        )
        .await;

        let calls = runner.calls();
        assert!(
            calls.contains(&format!(
                "systemctl is-active zaobot-access-revert-{id}.timer"
            )),
            "必须查定时器状态：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("journalctl")),
            "定时器活跃时不能自行判定登录：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("sshd ")),
            "定时器活跃时不能自行恢复：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("systemd-run ")),
            "定时器活跃时不能重挂：{calls:?}"
        );
        assert!(
            zaobot_playbook::access_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "跳过不能删记录"
        );
    }

    // ---------------- 证书刷新（M16-03） ----------------

    fn cert_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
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
            "maintenance-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn gen_cert(dir: &std::path::Path, cn: &str) -> std::path::PathBuf {
        let cert_path = dir.join(format!("{cn}.pem"));
        let key_path = dir.join(format!("{cn}.key"));
        let out = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-days",
                "3",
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

    fn certificate(id: &str, cert_path: &std::path::Path) -> zaobot_core::db::CertificateRow {
        zaobot_core::db::CertificateRow {
            id: id.into(),
            name: id.into(),
            domain: "example.com".into(),
            source: "path".into(),
            cert_path: cert_path.to_string_lossy().to_string(),
            key_path: cert_path
                .with_extension("key")
                .to_string_lossy()
                .to_string(),
            not_after: 1,
            fingerprint: "OLD".into(),
            created_at: 1,
        }
    }

    #[test]
    fn refresh_updates_not_after_and_fingerprint() {
        let (state, db) = self::state();
        let dir = cert_dir("refresh");
        let path = gen_cert(&dir, "refresh.example.com");
        db.insert_certificate(&certificate("c_refresh", &path))
            .unwrap();

        refresh_certificates(&state);

        let row = db.get_certificate("c_refresh").unwrap().unwrap();
        assert!(row.not_after > 1, "not_after 应当被刷新");
        assert_ne!(row.fingerprint, "OLD", "fingerprint 应当被刷新");
        assert_eq!(row.fingerprint.len(), 95);
        assert_eq!(row.fingerprint, row.fingerprint.to_ascii_uppercase());
    }

    #[test]
    fn missing_file_keeps_record_and_old_values() {
        let (state, db) = self::state();
        let missing = cert_dir("missing").join("gone.pem");
        db.insert_certificate(&certificate("c_missing", &missing))
            .unwrap();

        refresh_certificates(&state);

        let row = db
            .get_certificate("c_missing")
            .unwrap()
            .expect("记录不能删");
        assert_eq!(row.not_after, 1, "读不到文件时不改旧值");
        assert_eq!(row.fingerprint, "OLD");
    }

    #[test]
    fn one_broken_certificate_does_not_stop_others() {
        let (state, db) = self::state();
        let dir = cert_dir("mixed");
        let good = gen_cert(&dir, "good.example.com");
        let bad = dir.join("broken.pem");
        std::fs::write(&bad, "not a certificate").unwrap();
        db.insert_certificate(&certificate("c_bad", &bad)).unwrap();
        db.insert_certificate(&certificate("c_good", &good))
            .unwrap();

        refresh_certificates(&state);

        let good_row = db.get_certificate("c_good").unwrap().unwrap();
        assert!(good_row.not_after > 1, "坏证书不该挡住好证书");
        let bad_row = db.get_certificate("c_bad").unwrap().unwrap();
        assert_eq!(bad_row.not_after, 1);
    }

    // ---------------- 站点日志轮转（M16-05） ----------------

    fn logs_dir(state: &AppState) -> std::path::PathBuf {
        let dir = state.cfg.data_dir.join("nginx").join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 稀疏文件：只写开头 marker，再用 set_len 拉到大尺寸。
    /// 51 MB 的实数据在测试里没必要，轮转只看 metadata 与 rename。
    fn sparse_log(path: &Path, bytes: u64, marker: &[u8]) {
        use std::io::Write;
        let mut file = std::fs::File::create(path).unwrap();
        file.write_all(marker).unwrap();
        file.set_len(bytes).unwrap();
    }

    fn head(path: &Path, n: usize) -> Vec<u8> {
        use std::io::Read;
        let mut buf = vec![0u8; n];
        std::fs::File::open(path)
            .unwrap()
            .read_exact(&mut buf)
            .unwrap();
        buf
    }

    #[test]
    fn rotation_moves_51mb_to_dot_one_and_keeps_mode() {
        let (state, _db) = self::state();
        let dir = logs_dir(&state);
        let log = dir.join("a.com.access.log");
        sparse_log(&log, LOG_ROTATE_BYTES + 1024 * 1024, b"old-beginning");
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o640)).unwrap();

        rotate_logs(&state);

        let rotated = dir.join("a.com.access.log.1");
        assert_eq!(
            std::fs::metadata(&rotated).unwrap().len(),
            LOG_ROTATE_BYTES + 1024 * 1024,
            ".1 应保留原大小"
        );
        assert_eq!(&head(&rotated, 13), b"old-beginning");
        let fresh = std::fs::metadata(&log).unwrap();
        assert_eq!(fresh.len(), 0, "新日志必须是空文件");
        assert_eq!(fresh.permissions().mode() & 0o777, 0o640, "mode 要保留");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn rotation_overwrites_previous_dot_one_instead_of_growing() {
        let (state, _db) = self::state();
        let dir = logs_dir(&state);
        let log = dir.join("b.com.error.log");
        let rotated = dir.join("b.com.error.log.1");

        sparse_log(&log, LOG_ROTATE_BYTES + 1, b"first");
        std::fs::write(&rotated, b"stale").unwrap();
        rotate_logs(&state);
        assert_eq!(
            std::fs::metadata(&rotated).unwrap().len(),
            LOG_ROTATE_BYTES + 1
        );
        assert_eq!(&head(&rotated, 5), b"first");

        // 第二次：新日志再超限，旧 `.1` 被整份替换，不产生 `.2`。
        sparse_log(&log, LOG_ROTATE_BYTES + 2, b"second");
        rotate_logs(&state);
        assert_eq!(
            std::fs::metadata(&rotated).unwrap().len(),
            LOG_ROTATE_BYTES + 2
        );
        assert_eq!(&head(&rotated, 6), b"second");
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        assert!(
            !dir.join("b.com.error.log.2").exists(),
            "只保留一份 .1，不无限累积"
        );
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn rotation_leaves_49mb_alone() {
        let (state, _db) = self::state();
        let dir = logs_dir(&state);
        let log = dir.join("c.com.access.log");
        let size = 49 * 1024 * 1024;
        sparse_log(&log, size, b"keep");

        rotate_logs(&state);

        assert!(log.exists());
        assert_eq!(std::fs::metadata(&log).unwrap().len(), size);
        assert!(!dir.join("c.com.access.log.1").exists(), "没超限不该轮转");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- 站点备份保留（M16-06） ----------------

    #[test]
    fn site_backup_name_parser_handles_hyphens_collisions_and_pre_restore() {
        let (domain, key) =
            parse_site_backup_name("my-site.com-20261122-120000.tar.gz", 1).unwrap();
        assert_eq!(domain, "my-site.com", "域名里的连字符不能被当成序号");
        assert_eq!(key.stamp, "20261122-120000");
        assert_eq!(key.seq, 0);
        assert!(!key.pre_restore);

        let (_, key) = parse_site_backup_name("my-site.com-20261122-120000-2.tar.gz", 1).unwrap();
        assert_eq!(key.seq, 2, "同秒碰撞后缀");

        let (_, key) =
            parse_site_backup_name("my-site.com-20261122-120000-pre-restore.tar.gz", 1).unwrap();
        assert!(key.pre_restore);
        assert_eq!(key.seq, 0);

        let (_, key) =
            parse_site_backup_name("my-site.com-20261122-120000-3-pre-restore.tar.gz", 1).unwrap();
        assert!(key.pre_restore);
        assert_eq!(key.seq, 3);

        for bad in [
            "my-site.com-20261122-120000.zip",
            "my-site.com.tar.gz",
            "my-site.com-20261122-12000.tar.gz",
            "a.com-20261122-120000.tar.gz.bak",
            "../a.com-20261122-120000.tar.gz",
            "a.com-2026x122-120000.tar.gz",
        ] {
            assert!(
                parse_site_backup_name(bad, 0).is_none(),
                "{bad} 不该被认成备份"
            );
        }
    }

    #[test]
    fn site_backup_retention_keeps_ten_newest_per_site() {
        let (state, _db) = self::state();
        let dir = site_backups_dir(&state);
        std::fs::create_dir_all(&dir).unwrap();

        for i in 0..12u32 {
            std::fs::write(dir.join(format!("a.com-20261122-12{i:04}.tar.gz")), b"x").unwrap();
        }
        for i in 0..3u32 {
            std::fs::write(dir.join(format!("b.com-20261122-12{i:04}.tar.gz")), b"x").unwrap();
        }
        // 干扰项：不是备份的文件不能计数，也不能被删。
        std::fs::write(dir.join("notes.txt"), b"keep").unwrap();
        std::fs::write(dir.join("a.com-not-a-stamp.tar.gz"), b"keep").unwrap();
        std::fs::create_dir_all(dir.join("a.com-20261122-120099.tar.gz")).unwrap();

        prune_site_backups(&state);

        let names = |prefix: &str| -> Vec<String> {
            let mut out: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .filter(|e| e.file_type().unwrap().is_file())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with(prefix))
                .collect();
            out.sort();
            out
        };

        let a = names("a.com-2026");
        assert_eq!(a.len(), SITE_BACKUP_KEEP, "每站只留 10 份：{a:?}");
        assert!(!a.contains(&"a.com-20261122-120000.tar.gz".to_string()));
        assert!(!a.contains(&"a.com-20261122-120001.tar.gz".to_string()));
        assert!(
            a.contains(&"a.com-20261122-120011.tar.gz".to_string()),
            "最新的必须留下"
        );
        assert!(dir.join("notes.txt").exists(), "非备份文件不碰");
        assert!(dir.join("a.com-not-a-stamp.tar.gz").exists());
        assert!(
            dir.join("a.com-20261122-120099.tar.gz").is_dir(),
            "目录不碰"
        );
        assert_eq!(names("b.com-").len(), 3, "保留份数是每站，不是全局");

        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- WAF block.log 轮转（R-21b / C5） ----------------

    fn waf_dir(state: &AppState) -> std::path::PathBuf {
        let dir = state.cfg.data_dir.join("waf");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn store_waf_settings(state: &AppState, max_bytes: u64, keep: u32) {
        let settings = zaobot_waf::WafSettings {
            block_log_max_bytes: max_bytes,
            block_log_keep: keep,
            ..Default::default()
        };
        state
            .db
            .set_setting(WAF_SETTINGS_KEY, &serde_json::to_string(&settings).unwrap())
            .unwrap();
    }

    #[test]
    fn waf_rotation_threshold_is_strictly_greater_than() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");

        std::fs::write(&log, vec![b'x'; 1024]).unwrap();
        assert_eq!(
            rotate_block_log_file(&log, 1024, 3).unwrap(),
            BlockLogOutcome::BelowLimit { bytes: 1024 },
            "恰好等于上限不轮转"
        );
        assert!(!dir.join("block.log.1").exists());

        std::fs::write(&log, vec![b'x'; 1025]).unwrap();
        assert_eq!(
            rotate_block_log_file(&log, 1024, 3).unwrap(),
            BlockLogOutcome::Rotated {
                bytes: 1025,
                keep: 3
            }
        );
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        assert_eq!(
            std::fs::metadata(dir.join("block.log.1")).unwrap().len(),
            1025
        );
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_keeps_newest_in_dot_one_and_drops_the_oldest() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        std::fs::write(dir.join("block.log.1"), b"one").unwrap();
        std::fs::write(dir.join("block.log.2"), b"two").unwrap();
        std::fs::write(dir.join("block.log.3"), b"three").unwrap();
        std::fs::write(&log, b"current").unwrap();

        assert_eq!(
            rotate_block_log_file(&log, 4, 3).unwrap(),
            BlockLogOutcome::Rotated { bytes: 7, keep: 3 }
        );
        assert_eq!(std::fs::read(dir.join("block.log.1")).unwrap(), b"current");
        assert_eq!(std::fs::read(dir.join("block.log.2")).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("block.log.3")).unwrap(), b"two");
        assert!(!dir.join("block.log.4").exists(), "保留份数上限内不产生 .4");
        assert_eq!(std::fs::read(&log).unwrap(), b"");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_copytruncate_keeps_current_writable_and_copy_mode() {
        use std::io::Write;

        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        std::fs::write(&log, b"old line\n").unwrap();
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o640)).unwrap();

        assert_eq!(
            rotate_block_log_file(&log, 1, 2).unwrap(),
            BlockLogOutcome::Rotated { bytes: 9, keep: 2 }
        );
        assert_eq!(
            std::fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o640,
            "truncate 保留原 inode 与 mode"
        );
        assert_eq!(
            std::fs::metadata(dir.join("block.log.1"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640,
            "副本沿用源文件 mode"
        );

        let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        file.write_all(b"new line\n").unwrap();
        assert_eq!(
            std::fs::read(&log).unwrap(),
            b"new line\n",
            "轮转后当前文件可写"
        );
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_skips_a_symlinked_block_log() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let outside = state.cfg.data_dir.join("outside.log");
        sparse_log(&outside, MIN_BLOCK_LOG_BYTES + 1, b"outside");
        std::os::unix::fs::symlink(&outside, dir.join("block.log")).unwrap();
        store_waf_settings(&state, MIN_BLOCK_LOG_BYTES, 3);

        rotate_waf_block_log(&state);

        assert_eq!(
            std::fs::metadata(&outside).unwrap().len(),
            MIN_BLOCK_LOG_BYTES + 1,
            "符号链接指向的文件不能被轮转"
        );
        assert!(!dir.join("block.log.1").exists());
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_refuses_a_waf_dir_outside_the_data_dir() {
        let (state, _db) = self::state();
        let outside = state
            .cfg
            .data_dir
            .parent()
            .unwrap()
            .join(format!("zaobot-waf-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        let log = outside.join("block.log");
        sparse_log(&log, MIN_BLOCK_LOG_BYTES + 1, b"outside");
        std::os::unix::fs::symlink(&outside, state.cfg.data_dir.join("waf")).unwrap();
        store_waf_settings(&state, MIN_BLOCK_LOG_BYTES, 3);

        rotate_waf_block_log(&state);

        assert_eq!(
            std::fs::metadata(&log).unwrap().len(),
            MIN_BLOCK_LOG_BYTES + 1,
            "数据目录外的日志不能被动"
        );
        assert!(!outside.join("block.log.1").exists());
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn waf_rotation_failure_leaves_the_current_log_untouched() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        std::fs::write(&log, b"keep me\n").unwrap();
        // 槽位被目录占用：拒绝 move，也不截断当前文件。
        std::fs::create_dir_all(dir.join("block.log.1")).unwrap();

        let err = rotate_block_log_file(&log, 1, 3).unwrap_err();
        assert!(err.to_string().contains("不是普通文件"), "{err}");
        assert_eq!(std::fs::read(&log).unwrap(), b"keep me\n");
        assert!(!dir.join("block.log.2").exists());
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_uses_saved_policy_and_is_idempotent() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        store_waf_settings(&state, MIN_BLOCK_LOG_BYTES, 2);
        let log = dir.join("block.log");
        sparse_log(&log, MIN_BLOCK_LOG_BYTES + 1, b"first\n");

        rotate_waf_block_log(&state);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        assert!(dir.join("block.log.1").exists());
        assert!(!dir.join("block.log.2").exists());
        let archived_len = std::fs::metadata(dir.join("block.log.1")).unwrap().len();

        // 重复执行：当前文件 0 字节，直接跳过，不动任何副本。
        rotate_waf_block_log(&state);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 0);
        assert_eq!(
            std::fs::metadata(dir.join("block.log.1")).unwrap().len(),
            archived_len
        );
        assert!(!dir.join("block.log.2").exists());
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_falls_back_to_defaults_on_bad_settings() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        state.db.set_setting(WAF_SETTINGS_KEY, "{broken").unwrap();
        let log = dir.join("block.log");
        // 默认上限 10 MiB：1 MiB 不应轮转。
        sparse_log(&log, MIN_BLOCK_LOG_BYTES, b"keep");

        rotate_waf_block_log(&state);

        assert_eq!(std::fs::metadata(&log).unwrap().len(), MIN_BLOCK_LOG_BYTES);
        assert!(!dir.join("block.log.1").exists());
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_missing_file_is_a_noop() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        assert_eq!(
            rotate_block_log_file(&dir.join("block.log"), 1, 2).unwrap(),
            BlockLogOutcome::Missing
        );
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_leaves_current_log_empty_for_readers() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        let line =
            "2026-11-20T12:00:00Z\t203.0.113.9\texample.com\t\"GET / HTTP/1.1\"\t403\tua\t\"x\"\n";
        std::fs::write(&log, line.repeat(10)).unwrap();

        rotate_block_log_file(&log, 16, 2).unwrap();

        // 统计/告警只读当前文件：轮转后为 0，不会拿旧窗口误报。
        let current = std::fs::read_to_string(&log).unwrap();
        let refs: Vec<&str> = current.lines().collect();
        assert_eq!(zaobot_waf::summarize(&refs, 0).total, 0);
        // 旧记录完整落在 .1 里，没有被丢掉。
        let archived = std::fs::read_to_string(dir.join("block.log.1")).unwrap();
        assert_eq!(
            archived.lines().filter_map(zaobot_waf::parse_line).count(),
            10
        );
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_dropping_keep_to_one_removes_older_archives() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        for index in 1..=10u32 {
            std::fs::write(
                dir.join(format!("block.log.{index}")),
                format!("old-{index}"),
            )
            .unwrap();
        }
        std::fs::write(&log, b"current").unwrap();

        assert_eq!(
            rotate_block_log_file(&log, 4, 1).unwrap(),
            BlockLogOutcome::Rotated { bytes: 7, keep: 1 }
        );
        assert_eq!(std::fs::read(dir.join("block.log.1")).unwrap(), b"current");
        for index in 2..=10u32 {
            assert!(
                !dir.join(format!("block.log.{index}")).exists(),
                "keep 下调后 .{index} 必须被清理"
            );
        }
        assert_eq!(std::fs::read(&log).unwrap(), b"");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_rotation_cleanup_skips_non_regular_stale_slots() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        for index in 1..=10u32 {
            std::fs::write(
                dir.join(format!("block.log.{index}")),
                format!("old-{index}"),
            )
            .unwrap();
        }
        std::fs::remove_file(dir.join("block.log.5")).unwrap();
        std::fs::create_dir_all(dir.join("block.log.5")).unwrap();
        let target = state.cfg.data_dir.join("outside-archive.log");
        std::fs::write(&target, b"target").unwrap();
        std::fs::remove_file(dir.join("block.log.7")).unwrap();
        std::os::unix::fs::symlink(&target, dir.join("block.log.7")).unwrap();
        std::fs::write(&log, b"current").unwrap();

        assert_eq!(
            rotate_block_log_file(&log, 4, 1).unwrap(),
            BlockLogOutcome::Rotated { bytes: 7, keep: 1 },
            "非普通文件占位不能中止轮转"
        );
        assert!(dir.join("block.log.5").is_dir(), "目录不删");
        let link = dir.join("block.log.7");
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "符号链接不删"
        );
        assert_eq!(std::fs::read(&target).unwrap(), b"target");
        for index in [2u32, 3, 4, 6, 8, 9, 10] {
            assert!(
                !dir.join(format!("block.log.{index}")).exists(),
                ".{index} 是普通文件，应被清理"
            );
        }
        assert_eq!(std::fs::read(dir.join("block.log.1")).unwrap(), b"current");
        assert_eq!(std::fs::read(&log).unwrap(), b"");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[test]
    fn waf_archive_cleanup_failure_is_best_effort() {
        let (state, _db) = self::state();
        let dir = waf_dir(&state);
        let log = dir.join("block.log");
        std::fs::write(dir.join("block.log.2"), b"two").unwrap();
        std::fs::write(dir.join("block.log.3"), b"three").unwrap();

        // 注入删除失败：只 warn，不 panic，旧副本保留。
        cleanup_old_archives_with(&log, 1, |_| Err(io::Error::other("注入的删除失败")));
        assert!(dir.join("block.log.2").exists());
        assert!(dir.join("block.log.3").exists());

        // 清理失败不影响后续轮转：真实轮转仍成功，并在清理阶段删掉超限副本。
        std::fs::write(&log, b"current").unwrap();
        assert_eq!(
            rotate_block_log_file(&log, 4, 1).unwrap(),
            BlockLogOutcome::Rotated { bytes: 7, keep: 1 }
        );
        assert!(!dir.join("block.log.2").exists());
        assert!(!dir.join("block.log.3").exists());
        assert_eq!(std::fs::read(dir.join("block.log.1")).unwrap(), b"current");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------------- ADR-037：待回滚记录对账 ----------------

    fn state_named(name: &str) -> (AppState, Db) {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open(&cfg.db_path()).unwrap();
        let state = AppState::for_test(cfg, db.clone());
        (state, db)
    }

    fn tempfile_root(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "zaobot-access-root-{tag}-{}-{nanos}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// HTTP 层与剧本引擎都换成桩执行器：对账会经 `start_run` 真跑
    /// `firewall_revert_now`，绝不能碰宿主命令。
    fn state_with_runner(name: &str, runner: Arc<MockRunner>) -> (AppState, Db) {
        let (mut state, db) = state_named(name);
        let dyn_runner: Arc<dyn CommandRunner> = runner;
        state.runner = dyn_runner.clone();
        state.engine = Arc::new(zaobot_playbook::Engine::new(dyn_runner));
        state
            .engine
            .set_ownership(zaobot_playbook::Ownership::permissive());
        state
            .engine
            .set_zaobot_value("data_dir", state.cfg.data_dir.to_string_lossy().to_string());
        (state, db)
    }

    fn pending_record(
        id: &str,
        deadline_at: i64,
        attempts: u32,
    ) -> zaobot_playbook::firewall_pending::PendingRevert {
        use zaobot_playbook::firewall_pending::{self, PendingRevert, RECORD_VERSION, RevertOp};
        let forward = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        PendingRevert {
            version: RECORD_VERSION,
            id: id.into(),
            unit: firewall_pending::unit_name(id).unwrap(),
            manager: "ufw".into(),
            trigger: "firewall_deny".into(),
            inverse: firewall_pending::inverse_of(&forward).expect("deny 必须有逆向操作"),
            forward,
            created_at: deadline_at - 300,
            deadline_at,
            attempts,
            username: "admin".into(),
        }
    }

    /// 过期记录：走 `firewall_revert_now` 剧本，用户名与来源固定为系统任务，
    /// 成功后记录被删除。
    #[tokio::test]
    async fn reconcile_expired_record_runs_firewall_revert_now() {
        // 回滚动作要求能探测到防火墙管理器；给它一个 active 的 ufw。
        let runner = Arc::new(MockRunner::new().stub_ok("ufw", "Status: active\n"));
        let (st, db) = state_with_runner("fw-reconcile-expired", runner.clone());
        let id = "0123456789abcdef";
        zaobot_playbook::firewall_pending::write_record(
            &st.cfg.data_dir,
            &pending_record(id, NOW - 1, 0),
        )
        .unwrap();

        revert_firewall_pending(&st, NOW).await;

        let runs = db
            .list_runs_filtered(10, Some("firewall_revert_now"))
            .unwrap();
        assert_eq!(runs.len(), 1, "过期记录必须触发 firewall_revert_now");
        assert_eq!(runs[0].trigger, "firewall_revert_reconcile");
        assert_eq!(runs[0].username, "zaobot");
        assert_eq!(runs[0].status, "ok", "{}", runs[0].report);
        assert!(
            !zaobot_playbook::firewall_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "回滚成功后记录必须删除"
        );
    }

    /// 未过期且定时器不在（重启后 /run 丢失）：按剩余秒数重挂。
    #[tokio::test]
    async fn reconcile_arms_a_timer_with_the_remaining_seconds() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemd-run", ""));
        let (st, _db) = state_with_runner("fw-reconcile-arm", runner.clone());
        let id = "abcdef0123456789";
        zaobot_playbook::firewall_pending::write_record(
            &st.cfg.data_dir,
            &pending_record(id, NOW + 120, 0),
        )
        .unwrap();

        revert_firewall_pending(&st, NOW).await;

        let calls = runner.calls();
        let arm_call = calls
            .iter()
            .find(|c| c.starts_with("systemd-run "))
            .unwrap_or_else(|| panic!("定时器不在时必须重挂：{calls:?}"));
        assert!(arm_call.contains("--on-active=120s"), "{arm_call}");
        assert!(
            arm_call.contains(&format!("--unit=zaobot-fw-revert-{id}")),
            "{arm_call}"
        );
        assert!(
            zaobot_playbook::firewall_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "重挂不能删除记录"
        );
    }

    /// 次数用尽：既不重挂也不再产生 run（避免坏记录每小时刷一次）。
    #[tokio::test]
    async fn reconcile_gives_up_after_max_attempts() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemd-run", ""));
        let (st, db) = state_with_runner("fw-reconcile-max", runner.clone());
        let id = "fedcba9876543210";
        zaobot_playbook::firewall_pending::write_record(
            &st.cfg.data_dir,
            &pending_record(id, NOW - 1, zaobot_playbook::firewall_pending::MAX_ATTEMPTS),
        )
        .unwrap();

        revert_firewall_pending(&st, NOW).await;

        assert!(
            db.list_runs(10).unwrap().is_empty(),
            "次数用尽后不能再产生 run 记录"
        );
        assert!(
            !runner.calls().iter().any(|c| c.starts_with("systemd-run ")),
            "次数用尽后不能再挂定时器：{:?}",
            runner.calls()
        );
        assert!(
            zaobot_playbook::firewall_pending::record_path(&st.cfg.data_dir, id)
                .unwrap()
                .exists(),
            "记录留在盘上供人工排查"
        );
    }
}
