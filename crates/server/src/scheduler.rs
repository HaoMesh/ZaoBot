//! 定时触发（ADR-042：固定 systemd timer + SIGUSR1 → 一次 tick）。
//!
//! **不恢复进程内常驻循环**：`zaobot-jobs.timer` 每 30 秒触发
//! `zaobot-jobs.service`，后者向主进程发 SIGUSR1；`serve` 注册监听并串行执行
//! `tick_once`。只有 `site_backup` / `db_dump` 两个内置备份剧本可定时执行。
//!
//! 三条策略必须先定，否则定时写入就是在拆「人点批准」这层保护：
//!
//! | 情况 | 处理 | 理由 |
//! |---|---|---|
//! | 到点时上一次还在跑 | **跳过本次**，记一条 skipped | 排队会让「每 5 分钟」变成「每 5 分钟加抖动」 |
//! | 执行失败 | **不自动重试**，下个周期照常 | 失败多半是环境问题，重试只会把同一个错误刷满日志 |
//! | 服务停了一段时间 | 超过 10 分钟只记 skipped | 补跑八小时前的备份没意义，补跑八小时前的重启很危险 |
//!
//! tick 每 30 秒一次。抢占用 `UPDATE … WHERE next_run_at = 期望值`，
//! 保证同一时刻只有一个执行者能推进时间——将来多副本部署也不用改。

use crate::routes_playbook::{RunRequest, await_done, find_playbook, start_run_with_gate};
use crate::state::AppState;
use std::collections::BTreeMap;
use std::time::Duration;
use zaobot_core::model::{RunRecord, ScheduleRecord};
use zaobot_playbook::cron::CronSpec;
use zaobot_playbook::time;

const TICK_SECS: u64 = 30;

/// ADR-042：定时执行只放大两个内置备份动作。自定义剧本、`backup_dir`
/// （任意目录打包）、服务控制、防火墙、进程动作都不能定时执行。
pub const SCHEDULABLE_PLAYBOOKS: &[&str] = &["site_backup", "db_dump"];

pub fn is_schedulable(playbook_id: &str) -> bool {
    SCHEDULABLE_PLAYBOOKS.contains(&playbook_id)
}

/// `db_dump` 的定时计划必须带 `{timestamp}`：每次导出生成新文件名，
/// 避免第二次执行因「目标已存在」失败。前端默认文件名还会带
/// `{database}`（如 `{database}-{timestamp}.sql`），这里一并展开，避免把
/// 字面 `{database}` 写进文件名、也保证同库保留清理仍能按库名前缀匹配。
/// 展开后的结果再按 basename 校验，不允许借占位符拼出目录穿越。
pub fn prepare_scheduled_params(
    playbook_id: &str,
    params: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    if playbook_id != "db_dump" {
        return Ok(());
    }

    let raw = params
        .get("dump_file")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "db_dump 的 dump_file 不能为空，且必须包含 {timestamp}（例如 mydb-{timestamp}.sql）"
                .to_string()
        })?;
    if !raw.contains("{timestamp}") {
        return Err(format!(
            "db_dump 的 dump_file 必须包含 {{timestamp}} 占位符（例如 mydb-{{timestamp}}.sql），\
             否则重复执行会因同名文件冲突失败；收到 `{raw}`"
        ));
    }

    let mut expanded = raw;
    if expanded.contains("{database}") {
        let database = params
            .get("database")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "db_dump 的 dump_file 使用了 {database}，但计划缺少 database 参数".to_string()
            })?;
        expanded = expanded.replace("{database}", database);
    }
    let stamp = zaobot_playbook::time::fmt_stamp(zaobot_playbook::time::now_secs());
    let expanded = expanded.replace("{timestamp}", &stamp);
    if expanded.is_empty()
        || expanded == "."
        || expanded == ".."
        || expanded.len() > 255
        || expanded.contains('/')
        || expanded.contains('\\')
        || expanded.contains('\0')
    {
        return Err(format!(
            "db_dump 的 dump_file 展开后不是安全的文件名（只允许 basename，不能包含 /、\\、NUL，\
             不能是 . 或 ..，长度不超过 255），得到 `{expanded}`"
        ));
    }
    params.insert("dump_file".to_string(), expanded);
    Ok(())
}

/// 由 `zaobot-jobs.timer`（SIGUSR1）触发的一次 tick。**不创建进程内循环**：
/// 面板停机时 timer 的 kill 是 no-op，恢复后按当前时间重新计算，不补跑。
pub async fn tick_once(state: &AppState) -> Result<(), String> {
    match tick(state).await {
        Ok(()) => Ok(()),
        Err(e) => {
            tracing::warn!(error = %e, "定时器本轮出错");
            Err(e)
        }
    }
}

/// 在 `serve` 的最开始注册 SIGUSR1，早于 TLS/DB/bootstrap：在监听器建立前
/// 收到 SIGUSR1 会按默认处置终止进程。先注册、后消费，启动期间到达的信号
/// 会被缓冲（`Signal` 自带合并），不会杀掉正在启动的面板。
#[cfg(unix)]
pub struct SignalListener(tokio::signal::unix::Signal);

#[cfg(not(unix))]
pub struct SignalListener;

/// 只安装信号处理器，不消费。跨平台签名一致，非 unix 是空操作。
pub fn register_signal_listener() -> std::io::Result<SignalListener> {
    #[cfg(unix)]
    {
        let sig = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())?;
        Ok(SignalListener(sig))
    }
    #[cfg(not(unix))]
    {
        Ok(SignalListener)
    }
}

/// 状态就绪后开始消费此前注册的信号。每次信号只跑一次 tick；
/// `tokio::sync::Mutex` 把重叠信号串行化，避免两个 tick 同时抢同一批计划。
pub fn spawn_signal_listener_with(state: AppState, listener: SignalListener) {
    #[cfg(unix)]
    {
        let SignalListener(mut sig) = listener;
        tokio::spawn(async move {
            let lock = tokio::sync::Mutex::new(());
            while sig.recv().await.is_some() {
                let _guard = lock.lock().await;
                // tick_once 自己记录错误；这里只负责不并发。
                let _ = tick_once(&state).await;
            }
        });
    }
    #[cfg(not(unix))]
    {
        let _ = (state, listener);
    }
}

/// 便捷入口：注册并立即消费。CLI 为了消除启动窗口使用
/// `register_signal_listener` + `spawn_signal_listener_with`，这里保留给
/// 其他调用方与测试。
#[cfg(unix)]
pub fn spawn_signal_listener(state: AppState) {
    match register_signal_listener() {
        Ok(listener) => spawn_signal_listener_with(state, listener),
        Err(e) => tracing::warn!(error = %e, "注册 SIGUSR1 监听失败，计划任务不会触发"),
    }
}

#[cfg(not(unix))]
pub fn spawn_signal_listener(_: AppState) {}

/// 历史遗留的敏感计划：创建端现在会拒绝，但库里的旧行可能还带着明文参数。
/// tick 在真正执行前再挡一次，并在运行记录里给出明确的删除提示。
const SENSITIVE_SKIP_MSG: &str = "计划包含敏感参数，已跳过；请删除该计划";

/// C2b：危险/再认证剧本（含升级前创建的历史计划）绝不在后台执行。
const REAUTH_SKIP_MSG: &str =
    "该剧本需要手动再认证，定时执行已跳过；请在剧本库手动执行或删除该计划";

/// 启动定时器。幂等性由 `claim_schedule` 保证——即使被调用两次也不会重复执行。
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        tracing::info!(tick_secs = TICK_SECS, "定时器已启动");
        let mut ticker = tokio::time::interval(Duration::from_secs(TICK_SECS));
        // 落后时直接跳过错过的 tick，不补跑一串
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            ticker.tick().await;
            if let Err(e) = tick(&state).await {
                tracing::warn!(error = %e, "定时器本轮出错");
            }
        }
    });
}

/// 一次 tick 内允许处理的到点上限。大量逾期项留给下一 tick，不能堵住信号循环。
const MAX_SCHEDULES_PER_TICK: usize = 32;

async fn tick(state: &AppState) -> Result<(), String> {
    let now = time::now_secs();
    // 顺序固定：先 playbook schedules，再 Bot routines。两者都串行执行；
    // schedules 为空时也必须继续处理 routines（ZAO-02）。
    let due = state.db.due_schedules(now).map_err(|e| e.to_string())?;
    for sc in due.iter().take(MAX_SCHEDULES_PER_TICK) {
        run_one(state, sc, now).await;
    }
    let routines = state
        .db
        .due_bot_routines(now, crate::bot_routines::MAX_ROUTINES_PER_TICK as u32)
        .map_err(|e| e.to_string())?;
    for routine in routines {
        crate::bot_routines::tick_due(state, &routine).await;
    }
    Ok(())
}

async fn run_one(state: &AppState, sc: &ScheduleRecord, now: i64) {
    let spec = match CronSpec::parse(&sc.cron) {
        Ok(s) => s,
        Err(e) => {
            // 表达式坏了：停用，别每 30 秒刷一次同样的错误
            tracing::warn!(schedule = %sc.id, error = %e, "cron 表达式无效，已停用");
            let _ = state.db.finish_schedule(&sc.id, now, "invalid_cron");
            let _ = state
                .db
                .update_schedule(&sc.id, &sc.cron, &sc.params, false, i64::MAX);
            return;
        }
    };

    let Some(next) = spec.next_after(now) else {
        tracing::warn!(schedule = %sc.id, "cron 在未来五年内都没有触发点，已停用");
        let _ = state
            .db
            .update_schedule(&sc.id, &sc.cron, &sc.params, false, i64::MAX);
        return;
    };

    // 错过窗口：停机太久，只记一笔，不补跑
    let late = now - sc.next_run_at;
    if late > ScheduleRecord::GRACE_SECS {
        if state
            .db
            .claim_schedule(&sc.id, sc.next_run_at, next)
            .unwrap_or(false)
        {
            let _ = record_skip(
                state,
                sc,
                &format!(
                    "错过了触发时间（迟到 {late} 秒，超过 {} 秒宽限），本次不补跑",
                    ScheduleRecord::GRACE_SECS
                ),
            )
            .await;
        }
        return;
    }

    // 抢占：把 next_run_at 推到未来。抢不到说明别的执行者已经接手。
    if !state
        .db
        .claim_schedule(&sc.id, sc.next_run_at, next)
        .unwrap_or(false)
    {
        return;
    }

    let Some(pb) = find_playbook(state, &sc.playbook_id).ok() else {
        let _ = record_skip(state, sc, &format!("剧本 `{}` 已不存在", sc.playbook_id)).await;
        return;
    };

    // C2b：危险/再认证剧本到点无人在场输入密码，跳过并留审计；绝不后台执行。
    // **不创建 run 记录**：这不是一次执行尝试，页面只看计划上的 skipped 状态。
    if pb.requires_reauth() {
        tracing::warn!(
            schedule = %sc.id,
            playbook = %pb.id,
            "定时计划指向需要再认证的剧本，已跳过"
        );
        let _ = record_schedule_skip(state, sc, REAUTH_SKIP_MSG).await;
        return;
    }

    // 执行侧防御（B-09）：创建/更新已经拒绝敏感剧本，但历史行可能是在这之前
    // 落库的（参数里带着明文口令）。到点无人在场，不能执行；只记一条跳过。
    // 运行记录里不复制 `sc.params`——否则明文会借「跳过」再落一次库。
    if !pb.sensitive_names().is_empty() {
        tracing::warn!(
            schedule = %sc.id,
            playbook = %pb.id,
            "定时计划包含敏感参数，已跳过"
        );
        let _ = record_skip_with_params(state, sc, SENSITIVE_SKIP_MSG, "{}").await;
        return;
    }

    // ADR-042：allowlist 之外的历史计划（backup_dir、自定义剧本等）绝不执行。
    // 放在 reauth / sensitive 之后：危险或敏感计划仍按原有语义记 skipped 与
    // 对应的审计原因，这里只处理「不危险、不敏感，但不在允许范围内」的旧行。
    if !is_schedulable(&sc.playbook_id) {
        let reason = format!(
            "剧本 `{}` 不支持定时执行（仅允许 site_backup / db_dump），计划已停用；请删除该计划",
            sc.playbook_id
        );
        tracing::warn!(schedule = %sc.id, playbook = %sc.playbook_id, "定时计划不在允许范围内，已停用");
        let _ = record_schedule_disabled(state, sc, &reason).await;
        return;
    }

    // 重叠策略：拿不到执行锁就跳过，不排队。
    // `try_lock_owned` 拿到的是拥有所有权的 guard，可以跨 await 持有。
    let guard = match state.run_gate.clone().try_lock_owned() {
        Ok(g) => g,
        Err(_) => {
            let _ = record_skip(state, sc, "上一次执行还没结束，本次跳过").await;
            return;
        }
    };

    let mut params: BTreeMap<String, String> = serde_json::from_str(&sc.params).unwrap_or_default();

    // 历史行保护：db_dump 缺 `{timestamp}` 或展开后不是安全 basename 时停用，
    // 不进入执行、不落运行记录。
    if let Err(e) = prepare_scheduled_params(&sc.playbook_id, &mut params) {
        tracing::warn!(schedule = %sc.id, playbook = %sc.playbook_id, error = %e, "定时计划参数无效，已停用");
        let reason = format!("{}；计划已停用，请删除后重建", e);
        let _ = record_schedule_disabled(state, sc, &reason).await;
        return;
    }

    let start_ts = time::now_secs();
    let username = format!("schedule:{}", sc.created_by);
    // 四条入口共用 start_run：拿到锁后直接进任务，不再自己落记录/跑引擎。
    let started = match start_run_with_gate(
        state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &username,
            ip: "scheduler",
            trigger: "scheduler",
            // 上面已经跳过所有 reauth 剧本；能走到这里的不需要密码。
            reauth: crate::routes_playbook::ReauthProof::NotRequired,
        },
        guard,
    ) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(schedule = %sc.id, error = ?e, "定时执行无法启动");
            let status = "failed";
            let _ = state.db.finish_schedule(&sc.id, start_ts, status);
            let _ = state.db.audit(
                None,
                Some("scheduler"),
                None,
                "schedule_run",
                Some(&format!("{} | {}", sc.playbook_id, status)),
            );
            return;
        }
    };
    // 定时器本来就在后台任务里，等它结束是正确做法。
    let status = match await_done(state, started).await {
        Ok(rec) => rec.status,
        Err(e) => {
            tracing::warn!(schedule = %sc.id, error = ?e, "定时执行失败");
            "failed".to_string()
        }
    };
    let _ = state.db.finish_schedule(&sc.id, start_ts, &status);
    let _ = state.db.audit(
        None,
        Some("scheduler"),
        None,
        "schedule_run",
        Some(&format!("{} | {}", sc.playbook_id, status)),
    );
}

async fn record_skip(state: &AppState, sc: &ScheduleRecord, reason: &str) -> Result<(), String> {
    record_skip_with_params(state, sc, reason, &sc.params).await
}

/// ADR-042：不在 allowlist / 参数不合法的历史计划：不执行、不建运行记录，
/// 直接把计划停用（`next_run_at=i64::MAX`），last_status 记 skipped，
/// 审计记 `schedule_disabled` 说明原因，等待用户删除。
async fn record_schedule_disabled(
    state: &AppState,
    sc: &ScheduleRecord,
    reason: &str,
) -> Result<(), String> {
    state
        .db
        .update_schedule(&sc.id, &sc.cron, &sc.params, false, i64::MAX)
        .map_err(|e| e.to_string())?;
    state
        .db
        .finish_schedule(&sc.id, time::now_secs(), "skipped")
        .map_err(|e| e.to_string())?;
    state
        .db
        .audit(
            None,
            Some("scheduler"),
            None,
            "schedule_disabled",
            Some(reason),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// reauth 计划的跳过：只更新计划状态与审计，**不插入运行记录**。
/// 到点跳过不是一次执行，把它塞进运行历史会让「无 run」的验收条件失效。
async fn record_schedule_skip(
    state: &AppState,
    sc: &ScheduleRecord,
    reason: &str,
) -> Result<(), String> {
    state
        .db
        .finish_schedule(&sc.id, time::now_secs(), "skipped")
        .map_err(|e| e.to_string())?;
    state
        .db
        .audit(
            None,
            Some("scheduler"),
            None,
            "schedule_skipped",
            Some(reason),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// `params_json` 是写进运行记录的那一份。敏感计划的跳过必须传 `"{}"`：
/// 历史行里的明文不能借「跳过记录」再复制一遍。
async fn record_skip_with_params(
    state: &AppState,
    sc: &ScheduleRecord,
    reason: &str,
    params_json: &str,
) -> Result<(), String> {
    let id = format!("r_{}", &zaobot_core::auth::generate_token()[..16]);
    let now = time::now_secs();
    let rec = RunRecord {
        id: id.clone(),
        playbook_id: sc.playbook_id.clone(),
        playbook_name: sc.playbook_id.clone(),
        status: "skipped".into(),
        dry_run: false,
        trigger: "scheduler".into(),
        started_at: now,
        finished_at: Some(now),
        username: format!("schedule:{}", sc.created_by),
        params: params_json.to_string(),
        report:
            serde_json::json!([{ "id": "-", "name": "调度", "status": "skipped", "text": reason }])
                .to_string(),
        acked_at: None,
        bot_id: None,
    };
    state.db.insert_run(&rec).map_err(|e| e.to_string())?;
    state
        .db
        .finish_run(&id, "skipped", &rec.report)
        .map_err(|e| e.to_string())?;
    state
        .db
        .finish_schedule(&sc.id, now, "skipped")
        .map_err(|e| e.to_string())?;
    state
        .db
        .audit(
            None,
            Some("scheduler"),
            None,
            "schedule_skipped",
            Some(reason),
        )
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_playbook::CronSpec;

    // ---------------- ZAO-02：schedules 为空也处理 routines ----------------

    async fn due_host_routine(st: &AppState, now: i64) -> (String, String) {
        use crate::bot_routines;
        let user = st.db.create_user("routine-owner", "h", false).unwrap();
        let bot = st.db.ensure_default_bot(user).unwrap();
        let bot = st
            .db
            .update_bot(
                user,
                &bot.id,
                None,
                None,
                None,
                None,
                None,
                Some(true),
                None,
                None,
                None,
                None,
            )
            .unwrap()
            .unwrap();
        let normalized = bot_routines::validate_params(
            st,
            "host_inspect",
            &serde_json::json!({"sections": ["host"]}),
        )
        .await
        .unwrap();
        let snapshot = bot_routines::build_policy_snapshot(st, &bot, &normalized, 1).unwrap();
        let routine = st
            .db
            .create_bot_routine(
                user,
                &bot.id,
                "tick",
                "",
                "host_inspect",
                &normalized.params_json,
                Some("0 9 * * *"),
                true,
                Some(now - 1),
                Some(&zaobot_core::host::current_timezone()),
                &snapshot.to_string(),
            )
            .unwrap()
            .unwrap();
        (bot.id, routine.id)
    }

    /// tick 不能因为 playbook schedules 为空就提前 return；Bot routines 必须
    /// 在同一个 tick 里被处理。
    #[tokio::test]
    async fn tick_processes_bot_routines_when_no_schedules_are_due() {
        let (st, _) = ticking_state("scheduler-routines-only");
        let now = time::now_secs();
        let (bot_id, routine_id) = due_host_routine(&st, now).await;
        tick(&st).await.unwrap();
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot_id, &routine_id, 10, None)
            .unwrap();
        assert_eq!(runs.len(), 1, "没有 schedules 时 routine 也必须执行");
        assert_eq!(runs[0].execution_status, "ok", "{runs:?}");
        assert_eq!(runs[0].delivery_status, "not_requested");
    }

    /// schedules 与 routines 在同一 tick 串行：前者先处理，两者都产生结果。
    #[tokio::test]
    async fn tick_processes_schedules_before_bot_routines() {
        let (st, runner) = ticking_state("scheduler-both");
        let now = time::now_secs();
        insert_due(
            &st,
            "sc_before_routine",
            "backup_dir",
            r#"{"dir":"/tmp"}"#,
            now,
        );
        let (bot_id, routine_id) = due_host_routine(&st, now).await;
        tick(&st).await.unwrap();
        let schedule = st.db.get_schedule("sc_before_routine").unwrap().unwrap();
        assert!(!schedule.enabled, "非 allowlist schedule 先被停用");
        assert_eq!(
            runner.calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "被停用的 schedule 不执行"
        );
        let runs = st
            .db
            .list_bot_routine_runs(1, &bot_id, &routine_id, 10, None)
            .unwrap();
        assert_eq!(runs.len(), 1, "schedule 处理后 routine 仍然执行");
        assert_eq!(runs[0].execution_status, "ok", "{runs:?}");
    }

    #[test]
    fn scheduler_spawn_is_still_not_wired_into_serve() {
        // serve 只调用 spawn_signal_listener_with；spawn 保留给测试/将来。
        // 这条测试钉住模块常量与 CLI 启动路径，防止把 30 秒 interval 偷偷接回来。
        assert_eq!(TICK_SECS, 30);
        let serve_source = include_str!("../../cli/src/main.rs");
        assert!(
            !serve_source.contains("scheduler::spawn("),
            "不得在 serve 路径调用 scheduler::spawn"
        );
        assert!(
            serve_source.contains("spawn_signal_listener_with"),
            "CLI 必须使用固定 SIGUSR1 监听入口"
        );
    }

    #[test]
    fn grace_window_is_ten_minutes() {
        assert_eq!(ScheduleRecord::GRACE_SECS, 600);
    }

    #[test]
    fn allowlist_is_exactly_the_two_backup_playbooks() {
        assert_eq!(SCHEDULABLE_PLAYBOOKS, &["site_backup", "db_dump"]);
        assert!(is_schedulable("site_backup"));
        assert!(is_schedulable("db_dump"));
        for denied in [
            "backup_dir",
            "app_deploy",
            "service_restart",
            "firewall_enable",
        ] {
            assert!(!is_schedulable(denied), "{denied} 不能定时执行");
        }
    }

    #[test]
    fn next_run_is_always_in_the_future() {
        let spec = CronSpec::parse("* * * * *").unwrap();
        let now = time::now_secs();
        let next = spec.next_after(now).unwrap();
        assert!(next > now);
        assert!(next - now <= 60);
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    /// ADR-006 的重叠策略不变：执行锁被占用时仍然跳过并记 skipped，
    /// 而不是排队等——排队会让「每 5 分钟」变成「每 5 分钟加抖动」。
    #[tokio::test]
    async fn gate_occupied_still_skips_the_firing() {
        let st = state("scheduler-skip");
        let now = time::now_secs();
        st.db
            .insert_schedule(&ScheduleRecord {
                id: "sc_skip".into(),
                playbook_id: "db_dump".into(),
                params: r#"{"database":"app","dump_file":"app-{timestamp}.sql"}"#.into(),
                cron: "* * * * *".into(),
                enabled: true,
                next_run_at: now - 10,
                last_run_at: None,
                last_status: None,
                created_by: "admin".into(),
                created_at: now - 100,
            })
            .unwrap();

        let hold = st.run_gate.clone().lock_owned().await;
        let fresh = st.db.get_schedule("sc_skip").unwrap().unwrap();
        run_one(&st, &fresh, now).await;
        drop(hold);

        let after = st.db.get_schedule("sc_skip").unwrap().unwrap();
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert_ne!(after.next_run_at, now - 10, "抢占应当推进 next_run_at");

        let runs = st.db.list_runs_filtered(5, Some("db_dump")).unwrap();
        assert_eq!(runs.len(), 1, "跳过也要留一条记录");
        assert_eq!(runs[0].status, "skipped");
        assert_eq!(runs[0].trigger, "scheduler");
    }

    // ---------------- B-09：执行侧拒绝敏感计划 ----------------

    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::error::ToolResult;
    use zaobot_tools::{CmdOutput, CommandRunner};

    const SENSITIVE_SCHEDULE_PLAYBOOK: &str = r#"
id: b09_sched_secret
name: B09 定时敏感
params:
  - name: token
    sensitive: true
steps:
  - id: status
    action: service_status
    args: { unit: nginx.service }
"#;

    struct CountingRunner {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl CommandRunner for CountingRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: std::time::Duration,
        ) -> ToolResult<CmdOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // db_dump 的 MySQL 分支用 `mysqldump ... -r <file>` 直接写盘；
            // 假执行器也要落一个文件，动作随后会检查产物存在与大小。
            if program == "mysqldump"
                && let Some(pos) = args.iter().position(|a| a == "-r")
                && let Some(target) = args.get(pos + 1)
            {
                std::fs::write(target, b"-- fake MySQL dump\n")
                    .expect("测试假执行器必须能写导出文件");
            }
            Ok(CmdOutput::ok("active\n"))
        }
    }

    fn ticking_state(name: &str) -> (AppState, Arc<CountingRunner>) {
        let mut st = state(name);
        let runner = Arc::new(CountingRunner {
            calls: AtomicUsize::new(0),
        });
        let dyn_runner: Arc<dyn CommandRunner> = runner.clone();
        st.engine = Arc::new(Engine::new(dyn_runner));
        st.engine.set_ownership(Ownership::permissive());
        // 换引擎会丢掉 AppState::assemble 注入的面板变量；db_dump 的备份根
        // 必须留在测试临时目录，不能落到真实的 /var/lib/zaobot。
        st.engine.set_zaobot_value(
            "db_backup_dir",
            st.cfg
                .data_dir
                .join("backups/db")
                .to_string_lossy()
                .to_string(),
        );
        (st, runner)
    }

    fn insert_due(st: &AppState, id: &str, pb: &str, params: &str, now: i64) {
        st.db
            .insert_schedule(&ScheduleRecord {
                id: id.into(),
                playbook_id: pb.into(),
                params: params.into(),
                cron: "* * * * *".into(),
                enabled: true,
                next_run_at: now - 10,
                last_run_at: None,
                last_status: None,
                created_by: "admin".into(),
                created_at: now - 100,
            })
            .unwrap();
    }

    /// 历史遗留的敏感计划到点：记 skipped、不执行、不复制明文参数。
    #[tokio::test]
    async fn tick_skips_sensitive_schedule_and_does_not_execute_or_store_params() {
        const SENTINEL: &str = "ZAOBOT-SCHEDULE-SECRET-b09-tick";
        let (st, runner) = ticking_state("scheduler-sensitive");
        st.db
            .upsert_custom_playbook("b09_sched_secret", SENSITIVE_SCHEDULE_PLAYBOOK)
            .unwrap();
        let now = time::now_secs();
        let params = serde_json::json!({ "token": SENTINEL }).to_string();
        insert_due(&st, "sc_b09_secret", "b09_sched_secret", &params, now);

        tick(&st).await.unwrap();

        let after = st.db.get_schedule("sc_b09_secret").unwrap().unwrap();
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert_ne!(after.next_run_at, now - 10, "跳过也要推进 next_run_at");
        assert!(after.params.contains(SENTINEL), "不自动改写/删除历史行");

        let runs = st
            .db
            .list_runs_filtered(5, Some("b09_sched_secret"))
            .unwrap();
        assert_eq!(runs.len(), 1, "跳过也要留一条运行记录");
        assert_eq!(runs[0].status, "skipped");
        assert_eq!(runs[0].trigger, "scheduler");
        assert_eq!(runs[0].params, "{}", "跳过记录不能复制历史明文参数");
        assert!(
            runs[0].report.contains(SENSITIVE_SKIP_MSG),
            "{}",
            runs[0].report
        );
        assert!(!runs[0].report.contains(SENTINEL));
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "敏感计划绝不能进入执行"
        );

        let audit = st.db.recent_audit(20).unwrap();
        let skip = audit
            .iter()
            .find(|a| a.action == "schedule_skipped")
            .expect("跳过必须写审计");
        let detail = skip.detail.as_deref().unwrap_or("");
        assert!(detail.contains(SENSITIVE_SKIP_MSG), "{detail}");
        assert!(
            audit
                .iter()
                .all(|a| !a.detail.as_deref().unwrap_or("").contains(SENTINEL)),
            "审计里不能出现历史参数值"
        );
    }

    // ---------------- C2b：历史危险计划到点必须跳过 ----------------

    /// 升级前落库的 `firewall_enable` 计划：tick 不执行任何命令、写 skipped
    /// 与带原因的审计；运行记录只有一条 skipped（不是一次真实执行）。
    #[tokio::test]
    async fn tick_skips_unsupported_reauth_schedule_and_never_runs_it() {
        let (st, runner) = ticking_state("scheduler-reauth");
        let now = time::now_secs();
        insert_due(&st, "sc_c2b_fw", "firewall_enable", "{}", now);

        tick(&st).await.unwrap();

        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "危险剧本绝不能进入执行"
        );
        let after = st.db.get_schedule("sc_c2b_fw").unwrap().unwrap();
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert_ne!(after.next_run_at, now - 10, "跳过也要推进 next_run_at");

        let runs = st
            .db
            .list_runs_filtered(5, Some("firewall_enable"))
            .unwrap();
        assert!(
            runs.is_empty(),
            "reauth 计划的跳过不产生 run 记录：{runs:?}"
        );

        let audit = st.db.recent_audit(20).unwrap();
        let skip = audit
            .iter()
            .find(|a| a.action == "schedule_skipped")
            .expect("跳过必须写审计");
        assert!(
            skip.detail.as_deref().unwrap_or("").contains("手动再认证"),
            "{:?}",
            skip.detail
        );
        assert!(
            audit.iter().all(|a| a.action != "playbook_run"),
            "跳过的计划不能写执行审计"
        );
    }

    /// M22-02：历史遗留的 service_* 计划（现在全部 danger + reauth）到点跳过，
    /// 不产生运行记录、不调用任何 systemctl。
    #[tokio::test]
    async fn tick_skips_unsupported_service_control_schedule_and_never_runs_it() {
        let (st, runner) = ticking_state("scheduler-service");
        let now = time::now_secs();
        insert_due(
            &st,
            "sc_m22_service",
            "service_restart",
            r#"{"unit":"nginx.service"}"#,
            now,
        );

        tick(&st).await.unwrap();

        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "服务动作计划绝不能进入执行"
        );
        let after = st.db.get_schedule("sc_m22_service").unwrap().unwrap();
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert!(
            st.db
                .list_runs_filtered(5, Some("service_restart"))
                .unwrap()
                .is_empty(),
            "reauth 计划的跳过不产生 run 记录"
        );
        let audit = st.db.recent_audit(20).unwrap();
        let skip = audit
            .iter()
            .find(|a| a.action == "schedule_skipped")
            .expect("跳过必须写审计");
        assert!(
            skip.detail.as_deref().unwrap_or("").contains("手动再认证"),
            "{:?}",
            skip.detail
        );
    }

    /// M22-04：历史遗留的 process_* 计划到点跳过，不产生运行记录、不碰任何进程。
    #[tokio::test]
    async fn tick_skips_unsupported_process_control_schedule_and_never_signals() {
        let (st, runner) = ticking_state("scheduler-process");
        let now = time::now_secs();
        insert_due(
            &st,
            "sc_m22_process",
            "process_terminate",
            r#"{"pid":"1234","name":"worker","start_ticks":"500","start_time":"1700000002","confirm":"1234:worker"}"#,
            now,
        );

        tick(&st).await.unwrap();

        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "进程动作计划绝不能进入执行"
        );
        let after = st.db.get_schedule("sc_m22_process").unwrap().unwrap();
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert!(
            st.db
                .list_runs_filtered(5, Some("process_terminate"))
                .unwrap()
                .is_empty(),
            "reauth 计划的跳过不产生 run 记录"
        );
        let audit = st.db.recent_audit(20).unwrap();
        let skip = audit
            .iter()
            .find(|a| a.action == "schedule_skipped")
            .expect("跳过必须写审计");
        assert!(
            skip.detail.as_deref().unwrap_or("").contains("手动再认证"),
            "{:?}",
            skip.detail
        );
    }

    /// 允许范围内的计划不受影响：`db_dump` 的 `{timestamp}` 在执行前展开，
    /// 照常执行并成功，运行记录里存的是展开后的安全文件名。
    #[tokio::test]
    async fn tick_still_runs_allowed_db_dump_schedule() {
        let (st, runner) = ticking_state("scheduler-plain");
        let now = time::now_secs();
        insert_due(
            &st,
            "sc_allowed_dump",
            "db_dump",
            r#"{"database":"app","dump_file":"app-{timestamp}.sql"}"#,
            now,
        );

        tick(&st).await.unwrap();

        let after = st.db.get_schedule("sc_allowed_dump").unwrap().unwrap();
        let runs = st.db.list_runs_filtered(5, Some("db_dump")).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(
            after.last_status.as_deref(),
            Some("ok"),
            "db_dump 执行失败，report={}",
            runs[0].report
        );
        assert_eq!(
            runs[0].status, "ok",
            "db_dump 执行失败，report={}",
            runs[0].report
        );
        assert_eq!(runs[0].trigger, "scheduler");
        assert!(
            !runs[0].params.contains("{timestamp}"),
            "运行记录里的文件名必须是展开后的值：{}",
            runs[0].params
        );
        assert!(
            runs[0].params.contains("app-"),
            "文件名应保留前缀：{}",
            runs[0].params
        );
        assert!(
            runner.calls.load(Ordering::SeqCst) > 0,
            "允许范围内的计划必须真正执行"
        );
        assert!(
            !st.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .any(|a| a.action == "schedule_skipped" || a.action == "schedule_disabled"),
            "允许的计划不该走跳过/停用路径"
        );
    }

    // ---------------- ADR-042：allowlist 与 db_dump 时间戳 ----------------

    /// `tick_once` 可以直接调用（测试根模式没有 systemd timer）。
    #[tokio::test]
    async fn tick_once_can_be_called_directly() {
        let st = state("scheduler-tick-once");
        tick_once(&st)
            .await
            .expect("没有到点计划时 tick_once 应成功");

        let now = time::now_secs();
        insert_due(
            &st,
            "sc_once_dump",
            "db_dump",
            r#"{"database":"app","dump_file":"app-{timestamp}.sql"}"#,
            now,
        );
        tick_once(&st)
            .await
            .expect("有到点计划时 tick_once 也应成功");
        assert!(
            st.db
                .get_schedule("sc_once_dump")
                .unwrap()
                .unwrap()
                .last_run_at
                .is_some(),
            "tick_once 必须真正执行一次 tick"
        );
    }

    /// 非 allowlist 的历史计划（`backup_dir`）：不执行、不建运行记录，
    /// 自动停用并审计 `schedule_disabled`。
    #[tokio::test]
    async fn tick_disables_non_allowlisted_schedule_without_running() {
        let (st, runner) = ticking_state("scheduler-non-allowlist");
        let now = time::now_secs();
        insert_due(&st, "sc_backup_dir", "backup_dir", r#"{"dir":"/tmp"}"#, now);

        tick_once(&st).await.unwrap();

        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "非 allowlist 绝不能执行"
        );
        let after = st.db.get_schedule("sc_backup_dir").unwrap().unwrap();
        assert!(!after.enabled, "历史计划应被停用");
        assert_eq!(after.next_run_at, i64::MAX);
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert!(
            st.db
                .list_runs_filtered(5, Some("backup_dir"))
                .unwrap()
                .is_empty(),
            "停用不是一次执行尝试，不建运行记录"
        );
        let audit = st.db.recent_audit(20).unwrap();
        let disabled = audit
            .iter()
            .find(|a| a.action == "schedule_disabled")
            .expect("停用必须写审计");
        let detail = disabled.detail.as_deref().unwrap_or("");
        assert!(detail.contains("不支持定时执行"), "{detail}");
        assert!(
            audit.iter().all(|a| a.action != "playbook_run"),
            "停用的计划不能写执行审计"
        );
    }

    /// db_dump 缺 `{timestamp}`：停用、跳过、无运行记录、不执行。
    #[tokio::test]
    async fn tick_disables_db_dump_without_timestamp() {
        let (st, runner) = ticking_state("scheduler-dump-no-token");
        let now = time::now_secs();
        insert_due(
            &st,
            "sc_dump_no_token",
            "db_dump",
            r#"{"database":"app","dump_file":"app.sql"}"#,
            now,
        );

        tick_once(&st).await.unwrap();

        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "非法参数不能进入执行"
        );
        let after = st.db.get_schedule("sc_dump_no_token").unwrap().unwrap();
        assert!(!after.enabled);
        assert_eq!(after.next_run_at, i64::MAX);
        assert_eq!(after.last_status.as_deref(), Some("skipped"));
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let audit = st.db.recent_audit(20).unwrap();
        let disabled = audit
            .iter()
            .find(|a| a.action == "schedule_disabled")
            .expect("停用必须写审计");
        assert!(
            disabled
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("{timestamp}"),
            "{:?}",
            disabled.detail
        );
    }

    /// `prepare_scheduled_params` 展开时间戳与库名占位符，结果必须是安全 basename。
    #[test]
    fn db_dump_timestamp_expands_to_a_safe_basename() {
        let mut params = BTreeMap::from([
            ("database".to_string(), "shop".to_string()),
            (
                "dump_file".to_string(),
                "{database}-{timestamp}.sql".to_string(),
            ),
        ]);
        prepare_scheduled_params("db_dump", &mut params).unwrap();
        let file = &params["dump_file"];
        assert!(!file.contains("{timestamp}"), "{file}");
        assert!(!file.contains("{database}"), "{file}");
        assert!(file.starts_with("shop-"), "{file}");
        assert!(file.ends_with(".sql"), "{file}");
        assert!(!file.contains('/'), "{file}");
        assert!(!file.contains('\\'), "{file}");
        assert!(file.len() <= 255, "{file}");
        assert!(
            file.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
            "展开结果只应是安全字符：{file}"
        );

        // `{database}` 是可选占位符：不用它时文件名保持原样。
        let mut no_db =
            BTreeMap::from([("dump_file".to_string(), "app-{timestamp}.sql".to_string())]);
        prepare_scheduled_params("db_dump", &mut no_db).unwrap();
        assert!(no_db["dump_file"].starts_with("app-"));
        assert!(!no_db["dump_file"].contains("{timestamp}"));

        // 非 db_dump 原样返回。
        let mut site = BTreeMap::from([("domain".to_string(), "example.com".to_string())]);
        prepare_scheduled_params("site_backup", &mut site).unwrap();
        assert_eq!(site["domain"], "example.com");
    }

    /// 时间戳不能成为目录穿越的跳板：展开后含 `/`、`..` 等一律拒绝。
    #[test]
    fn db_dump_timestamp_cannot_escape_the_backup_dir() {
        for bad in [
            "../{timestamp}.sql",
            "{timestamp}/evil.sql",
            "sub/{timestamp}.sql",
            "{timestamp}\\evil.sql",
        ] {
            let mut params = BTreeMap::from([("dump_file".to_string(), bad.to_string())]);
            assert!(
                prepare_scheduled_params("db_dump", &mut params).is_err(),
                "必须拒绝 `{bad}`"
            );
        }

        let mut missing = BTreeMap::from([("dump_file".to_string(), "app.sql".to_string())]);
        assert!(prepare_scheduled_params("db_dump", &mut missing).is_err());
        let mut empty = BTreeMap::new();
        assert!(prepare_scheduled_params("db_dump", &mut empty).is_err());

        // 用了 {database} 却没有 database 参数：拒绝而不是留下字面占位符。
        let mut missing_db = BTreeMap::from([(
            "dump_file".to_string(),
            "{database}-{timestamp}.sql".to_string(),
        )]);
        let err = prepare_scheduled_params("db_dump", &mut missing_db).unwrap_err();
        assert!(err.contains("{database}"), "{err}");
    }
}
