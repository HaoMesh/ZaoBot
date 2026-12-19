//! 定时计划接口。
//!
//! 一条计划 = 剧本 + 参数 + cron。**没有内联命令**——定时触发放大的是
//! 已有剧本的频率，不是给系统开一个新的执行面。

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::routes_playbook::{
    ReauthProof, RunRequest, Started, await_done, find_playbook, run_view, start_run,
};
use crate::scheduler::{self, is_schedulable};
use crate::state::AppState;
use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use zaobot_core::model::ScheduleRecord;
use zaobot_playbook::cron::CronSpec;
use zaobot_playbook::time;
use zaobot_playbook::{Engine, Playbook};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReq {
    pub playbook_id: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    pub cron: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

fn default_enabled() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateReq {
    pub cron: String,
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

#[derive(Serialize)]
pub struct ScheduleView {
    pub id: String,
    pub playbook_id: String,
    pub playbook_name: String,
    pub params: Value,
    pub cron: String,
    pub enabled: bool,
    pub next_run_at: i64,
    pub next_run_in_secs: i64,
    pub last_run_at: Option<i64>,
    pub last_status: Option<String>,
    pub created_by: String,
    pub created_at: i64,
    /// 剧本需要当前密码才能真实执行 → 该计划被暂停/不可立即执行。
    pub requires_reauth: bool,
}

/// 敏感剧本不能定时执行：到点无人在场输入口令，排程会把「需要人」的门槛绕过去。
const SENSITIVE_SCHEDULE_MSG: &str = "该剧本需要口令等敏感参数，不能定时执行";

/// `kind: secret` 的口令参数给出更直接的拒绝文案（任务书 M17-02 的原文）。
const SECRET_SCHEDULE_MSG: &str = "该剧本需要口令，不能定时执行";

/// ADR-042：allowlist 之外的剧本（包括 `backup_dir`、自定义剧本）不能新建/更新/立即执行。
const NOT_SCHEDULABLE_MSG: &str = "该剧本不支持定时执行；当前只允许站点备份和数据库导出";

/// `db_dump` 的定时计划必须写 `{timestamp}`：每次导出落新文件，重复执行不冲突。
const DB_DUMP_TOKEN_MSG: &str = "数据库导出的文件名必须包含 {timestamp} 占位符，例如 mydb-{timestamp}.sql；\
     否则第二次执行会因同名文件冲突失败";

fn reject_not_schedulable(playbook_id: &str) -> ApiResult<()> {
    if is_schedulable(playbook_id) {
        Ok(())
    } else {
        Err(ApiError::BadRequest(NOT_SCHEDULABLE_MSG.into()))
    }
}

fn require_db_dump_timestamp(
    playbook_id: &str,
    params: &BTreeMap<String, String>,
) -> ApiResult<()> {
    if playbook_id == "db_dump"
        && !params
            .get("dump_file")
            .is_some_and(|f| f.contains("{timestamp}"))
    {
        return Err(ApiError::BadRequest(DB_DUMP_TOKEN_MSG.into()));
    }
    Ok(())
}

fn reject_sensitive(pb: &Playbook) -> ApiResult<()> {
    if pb.has_secret_params() {
        Err(ApiError::BadRequest(SECRET_SCHEDULE_MSG.into()))
    } else if !pb.sensitive_names().is_empty() {
        Err(ApiError::BadRequest(SENSITIVE_SCHEDULE_MSG.into()))
    } else {
        Ok(())
    }
}

/// 危险/再认证剧本不允许定时：到点无人在场输入密码，排程会绕过
/// 「需要人」的门槛。与现有「敏感参数不能定时」同一理由。
fn reject_reauth(pb: &Playbook) -> ApiResult<()> {
    if pb.requires_reauth() {
        Err(ApiError::ReauthNotSchedulable)
    } else {
        Ok(())
    }
}

/// 列表读取端脱敏（B-09）：参数里凡被剧本声明为 `sensitive: true` 的键，
/// 一律显示 `<redacted>`，与草稿的读取端规则一致。历史行只在响应里清洗，
/// 不重写库里的旧值。剧本已删除时拿不到敏感名单，只能保持原样。
fn redact_sensitive_keys(params: &mut Value, pb: Option<&Playbook>) {
    let Some(pb) = pb else { return };
    let Value::Object(map) = params else { return };
    for name in pb.sensitive_names() {
        if map.contains_key(name) {
            map.insert(name.to_string(), Value::String("<redacted>".into()));
        }
    }
}

fn view(state: &AppState, sc: &ScheduleRecord) -> ScheduleView {
    let pb = find_playbook(state, &sc.playbook_id).ok();
    let name = pb
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| sc.playbook_id.clone());
    let now = time::now_secs();
    let mut params: Value = serde_json::from_str(&sc.params).unwrap_or(Value::Null);
    redact_sensitive_keys(&mut params, pb.as_ref());
    let requires_reauth = pb.as_ref().is_some_and(|p| p.requires_reauth());

    ScheduleView {
        id: sc.id.clone(),
        playbook_id: sc.playbook_id.clone(),
        playbook_name: name,
        params,
        cron: sc.cron.clone(),
        enabled: sc.enabled,
        next_run_at: sc.next_run_at,
        // 停用的计划用 i64::MAX 占位，直接算差值会得到一个荒谬的大数
        next_run_in_secs: if sc.enabled {
            (sc.next_run_at - now).max(0)
        } else {
            0
        },
        last_run_at: sc.last_run_at,
        last_status: sc.last_status.clone(),
        created_by: sc.created_by.clone(),
        created_at: sc.created_at,
        requires_reauth,
    }
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<impl IntoResponse> {
    let items: Vec<ScheduleView> = state
        .db
        .list_schedules()?
        .iter()
        .map(|sc| view(&state, sc))
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<CreateReq>,
) -> ApiResult<impl IntoResponse> {
    let spec = CronSpec::parse(&req.cron).map_err(ApiError::BadRequest)?;
    let pb = find_playbook(&state, &req.playbook_id)?;
    reject_reauth(&pb)?;
    reject_sensitive(&pb)?;
    reject_not_schedulable(&pb.id)?;
    let params = Engine::check_params(&pb, req.params.clone())
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    require_db_dump_timestamp(&pb.id, &params)?;
    // 创建时就跑一遍与 tick 相同的参数准备（只校验克隆，不把展开后的时间戳
    // 存进计划）：避免 `{database}` 展开后带 `/` 等非法文件名，等到第一次
    // 执行才停用。site_backup 是 no-op。
    let mut checked = params.clone();
    scheduler::prepare_scheduled_params(&pb.id, &mut checked).map_err(ApiError::BadRequest)?;

    let now = time::now_secs();
    let next = spec.next_after(now).ok_or_else(|| {
        ApiError::BadRequest("这个 cron 在未来五年内都不会触发，检查一下日期组合".into())
    })?;

    let sc = ScheduleRecord {
        id: format!("sc_{}", &zaobot_core::auth::generate_token()[..12]),
        playbook_id: pb.id.clone(),
        params: serde_json::to_string(&params).unwrap_or_else(|_| "{}".into()),
        cron: req.cron.clone(),
        enabled: req.enabled,
        next_run_at: if req.enabled { next } else { i64::MAX },
        last_run_at: None,
        last_status: None,
        created_by: who.username.clone(),
        created_at: now,
    };
    state.db.insert_schedule(&sc)?;

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "schedule_created",
        Some(&format!("{} | {}", sc.playbook_id, sc.cron)),
    )?;

    Ok(Json(json!({ "item": view(&state, &sc) })))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<UpdateReq>,
) -> ApiResult<impl IntoResponse> {
    let existing = state
        .db
        .get_schedule(&id)?
        .ok_or_else(|| ApiError::NotFound("该定时计划".into()))?;

    let spec = CronSpec::parse(&req.cron).map_err(ApiError::BadRequest)?;
    let pb = find_playbook(&state, &existing.playbook_id)?;
    reject_reauth(&pb)?;
    reject_sensitive(&pb)?;
    reject_not_schedulable(&pb.id)?;
    let params = Engine::check_params(&pb, req.params.clone())
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    require_db_dump_timestamp(&pb.id, &params)?;
    let mut checked = params.clone();
    scheduler::prepare_scheduled_params(&pb.id, &mut checked).map_err(ApiError::BadRequest)?;

    let now = time::now_secs();
    let next = if req.enabled {
        spec.next_after(now)
            .ok_or_else(|| ApiError::BadRequest("这个 cron 在未来五年内都不会触发".into()))?
    } else {
        i64::MAX
    };

    let params_json = serde_json::to_string(&params).unwrap_or_else(|_| "{}".into());
    if !state
        .db
        .update_schedule(&id, &req.cron, &params_json, req.enabled, next)?
    {
        return Err(ApiError::NotFound("该定时计划".into()));
    }

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        None,
        "schedule_updated",
        Some(&format!(
            "{} | {} | enabled={}",
            existing.playbook_id, req.cron, req.enabled
        )),
    )?;

    let fresh = state.db.get_schedule(&id)?.unwrap_or(existing);
    Ok(Json(json!({ "item": view(&state, &fresh) })))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    if !state.db.delete_schedule(&id)? {
        return Err(ApiError::NotFound("该定时计划".into()));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        None,
        "schedule_deleted",
        Some(&id),
    )?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize, Default)]
pub struct RunNowReq {
    /// true 时立刻返回 202，执行在后台继续。
    #[serde(default)]
    pub detach: bool,
}

/// 立即执行一次，不动 next_run_at——「现在就跑一遍」不该打乱原有节奏。
pub async fn run_now(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    body: Bytes,
) -> ApiResult<Response> {
    // 旧调用方可能不带请求体；`{}` 与空体都等价于 detach=false。
    let req: RunNowReq = if body.is_empty() {
        RunNowReq::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };

    let sc = state
        .db
        .get_schedule(&id)?
        .ok_or_else(|| ApiError::NotFound("该定时计划".into()))?;
    let pb = find_playbook(&state, &sc.playbook_id)?;
    // 危险剧本不允许「立即执行」：与创建/更新同一门槛，避免历史行成为后门。
    reject_reauth(&pb)?;
    // B-09b：历史遗留的敏感计划点「立即执行」也必须挡住——否则会拿库里
    // 存着的旧参数直接跑，绕过 tick 对敏感计划的跳过。
    reject_sensitive(&pb)?;
    // ADR-042：非 allowlist 的历史计划（backup_dir 等）不能立即执行。
    reject_not_schedulable(&pb.id)?;
    let mut params: BTreeMap<String, String> = serde_json::from_str(&sc.params).unwrap_or_default();
    // 历史行的 db_dump 可能没有 `{timestamp}`；拒绝而不是覆盖成固定文件名。
    require_db_dump_timestamp(&pb.id, &params)?;
    // tick 路径在执行前展开时间戳；「立即执行」必须走同一套参数准备，
    // 否则会写出一份名字里带字面 `{timestamp}` 的文件。
    scheduler::prepare_scheduled_params(&pb.id, &mut params).map_err(ApiError::BadRequest)?;

    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "scheduler",
            // 能走到这里的一定不是 reauth 剧本（上面已拒绝）。
            reauth: ReauthProof::NotRequired,
        },
    )?;

    if req.detach {
        // finish_schedule 必须在运行结束后写：排队时的状态不是结果。
        // detach 下把它接在 done 后面，放进一个后台任务。
        let Started { record, done } = started;
        let snapshot = record.clone();
        let bg = state.clone();
        let sid = sc.id.clone();
        tokio::spawn(async move {
            let status = match await_done(&bg, Started { record, done }).await {
                Ok(r) => r.status,
                Err(_) => "failed".to_string(),
            };
            let _ = bg.db.finish_schedule(&sid, time::now_secs(), &status);
        });

        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "run": run_view(&snapshot) })),
        )
            .into_response());
    }

    let record = await_done(&state, started).await?;
    state
        .db
        .finish_schedule(&sc.id, time::now_secs(), &record.status)?;
    Ok(Json(json!({ "run": run_view(&record) })).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_rejects_impossible_expression() {
        assert!(
            CronSpec::parse("0 0 31 2 *")
                .unwrap()
                .next_after(time::now_secs())
                .is_none()
        );
    }

    #[test]
    fn next_run_is_computed_at_creation() {
        let spec = CronSpec::parse("*/10 * * * *").unwrap();
        let now = time::now_secs();
        let next = spec.next_after(now).unwrap();
        let delta = next - now;
        assert!(delta > 0 && delta <= 600, "delta={delta}");
        assert_eq!(next % 60, 0, "必须对齐到整分");
        assert_eq!(time::parts_local(next).minute % 10, 0);
    }

    // ---------------- B-09：定时计划不得承载敏感参数 ----------------

    use zaobot_core::model::Identity;

    /// B-09 哨兵：创建/更新响应、列表响应、审计里都不该出现它。
    const B09_SENTINEL: &str = "ZAOBOT-SCHEDULE-SECRET-b09-9d2f";

    const SENSITIVE_CUSTOM: &str = r#"
id: b09_secret_custom
name: B09 敏感剧本
params:
  - name: token
    sensitive: true
  - name: project
    kind: string
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        AppState::for_test(cfg, zaobot_core::Db::open_memory().unwrap())
    }

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    async fn body_json(resp: impl IntoResponse) -> Value {
        let bytes = axum::body::to_bytes(resp.into_response().into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn insert_unchecked_schedule(st: &AppState, id: &str, pb: &str, params: &str) {
        let now = time::now_secs();
        st.db
            .insert_schedule(&ScheduleRecord {
                id: id.into(),
                playbook_id: pb.into(),
                params: params.into(),
                cron: "*/5 * * * *".into(),
                enabled: true,
                next_run_at: now + 300,
                last_run_at: None,
                last_status: None,
                created_by: "admin".into(),
                created_at: now,
            })
            .unwrap();
    }

    fn expect_bad_request<T>(result: ApiResult<T>) -> String {
        match result {
            Err(ApiError::BadRequest(msg)) => msg,
            Err(other) => panic!("期望 400，得到 {other:?}"),
            Ok(_) => panic!("敏感剧本不能创建/更新定时计划"),
        }
    }

    fn audit_texts(st: &AppState) -> String {
        st.db
            .recent_audit(50)
            .unwrap()
            .iter()
            .filter_map(|a| a.detail.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 内置 app_deploy 的 `params` 整体 sensitive：即使请求没有提供值，也拒绝。
    #[tokio::test]
    async fn create_rejects_sensitive_builtin_and_does_not_persist() {
        let st = state("b09-create-builtin");
        let msg = expect_bad_request(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "app_deploy".into(),
                    params: BTreeMap::from([(
                        "params".to_string(),
                        format!(r#"{{"REDIS_PASSWORD":"{B09_SENTINEL}"}}"#),
                    )]),
                    cron: "*/5 * * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        assert_eq!(msg, SENSITIVE_SCHEDULE_MSG);
        assert!(
            st.db.list_schedules().unwrap().is_empty(),
            "被拒的计划不能落库"
        );
        assert!(
            !audit_texts(&st).contains(B09_SENTINEL),
            "拒绝路径不该把参数值写进审计"
        );
    }

    /// 自定义剧本同样按 `sensitive_names()` 判断，与请求里带没带值无关。
    #[tokio::test]
    async fn create_rejects_custom_sensitive_playbook_even_without_values() {
        let st = state("b09-create-custom");
        st.db
            .upsert_custom_playbook("b09_secret_custom", SENSITIVE_CUSTOM)
            .unwrap();

        let msg = expect_bad_request(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "b09_secret_custom".into(),
                    params: BTreeMap::new(),
                    cron: "*/5 * * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        assert_eq!(msg, SENSITIVE_SCHEDULE_MSG);
        assert!(st.db.list_schedules().unwrap().is_empty());
    }

    /// 更新已有（历史遗留）敏感计划也要拒绝，而且不能改动原行。
    #[tokio::test]
    async fn update_rejects_sensitive_playbook_and_keeps_the_old_row() {
        let st = state("b09-update");
        let original = json!({
            "app": "redis",
            "instance": "sample",
            "params": format!(r#"{{"REDIS_PASSWORD":"{B09_SENTINEL}"}}"#),
        })
        .to_string();
        insert_unchecked_schedule(&st, "sc_b09_update", "app_deploy", &original);

        let msg = expect_bad_request(
            update(
                State(st.clone()),
                auth(),
                Path("sc_b09_update".into()),
                Json(UpdateReq {
                    cron: "*/10 * * * *".into(),
                    params: BTreeMap::from([("app".to_string(), "redis".to_string())]),
                    enabled: false,
                }),
            )
            .await,
        );
        assert_eq!(msg, SENSITIVE_SCHEDULE_MSG);

        let after = st.db.get_schedule("sc_b09_update").unwrap().unwrap();
        assert_eq!(after.params, original, "更新被拒后原行不能变");
        assert_eq!(after.cron, "*/5 * * * *");
        assert!(after.enabled, "停用状态也不能被这次请求改掉");
        assert!(!audit_texts(&st).contains(B09_SENTINEL));
    }

    /// 历史行读取脱敏：敏感键在响应里是 `<redacted>`，非敏感键原样；
    /// 库里旧明文不重写、计划也不自动删除。
    #[tokio::test]
    async fn list_redacts_unchecked_sensitive_params_without_rewriting() {
        let st = state("b09-list");
        let params = json!({
            "app": "redis",
            "instance": "sample",
            "params": format!(r#"{{"REDIS_PASSWORD":"{B09_SENTINEL}"}}"#),
            "mode": "deploy",
        })
        .to_string();
        insert_unchecked_schedule(&st, "sc_b09_list", "app_deploy", &params);

        let resp = list(State(st.clone()), auth()).await.unwrap();
        let v = body_json(resp).await;
        let raw = v.to_string();
        assert!(!raw.contains(B09_SENTINEL), "列表响应泄露哨兵：{raw}");

        let item = &v["items"][0];
        assert_eq!(item["params"]["params"], "<redacted>");
        assert_eq!(item["params"]["app"], "redis", "非敏感参数必须原样");
        assert_eq!(item["params"]["instance"], "sample");
        assert_eq!(item["params"]["mode"], "deploy");

        let row = st.db.get_schedule("sc_b09_list").unwrap().unwrap();
        assert!(
            row.params.contains(B09_SENTINEL),
            "读取端脱敏不能重写历史行"
        );
        assert_eq!(
            st.db.list_schedules().unwrap().len(),
            1,
            "不能自动删历史计划"
        );
    }

    /// 允许范围内的非敏感剧本不受影响：创建成功、参数原样返回。
    #[tokio::test]
    async fn create_still_accepts_allowlisted_playbook() {
        let st = state("b09-create-plain");
        let resp = create(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(CreateReq {
                playbook_id: "site_backup".into(),
                params: BTreeMap::from([("domain".to_string(), "example.com".to_string())]),
                cron: "0 0 1 1 *".into(),
                enabled: true,
            }),
        )
        .await
        .unwrap()
        .into_response();
        let v = body_json(resp).await;
        let item = &v["item"];
        assert!(item["id"].as_str().is_some());
        assert_eq!(item["playbook_id"], "site_backup");
        assert_eq!(
            item["params"]["domain"], "example.com",
            "非敏感参数不能被动过"
        );
        assert!(item["next_run_in_secs"].as_i64().unwrap() > 0);
        assert_eq!(st.db.list_schedules().unwrap().len(), 1);
    }

    // ---------------- B-09b：「立即执行」也拒绝敏感计划 ----------------

    /// 历史遗留的敏感计划点「立即执行」必须 400：不执行、不落运行记录、
    /// 审计里搜不到旧参数里的哨兵；计划的 last_run_* 也不能被这次拒绝动到。
    #[tokio::test]
    async fn run_now_rejects_unchecked_sensitive_schedule_without_running() {
        let st = state("b09b-run-sensitive");
        let params = json!({
            "app": "redis",
            "instance": "sample",
            "params": format!(r#"{{"REDIS_PASSWORD":"{B09_SENTINEL}"}}"#),
        })
        .to_string();
        insert_unchecked_schedule(&st, "sc_b09b_secret", "app_deploy", &params);

        let msg = expect_bad_request(
            run_now(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("sc_b09b_secret".into()),
                Bytes::new(),
            )
            .await,
        );
        assert_eq!(msg, SENSITIVE_SCHEDULE_MSG);
        assert!(
            st.db.list_runs(10).unwrap().is_empty(),
            "被拒的立即执行不能落运行记录"
        );
        let after = st.db.get_schedule("sc_b09b_secret").unwrap().unwrap();
        assert!(after.last_run_at.is_none(), "拒绝时不该写 last_run_at");
        assert_eq!(after.last_status, None, "拒绝时不该写 last_status");
        assert!(
            !audit_texts(&st).contains(B09_SENTINEL),
            "拒绝路径不该把参数值写进审计"
        );
        assert!(
            st.db
                .recent_audit(50)
                .unwrap()
                .iter()
                .all(|a| a.action != "playbook_run"),
            "拒绝路径不该写执行审计"
        );
    }

    /// 允许范围内的计划的立即执行不受影响：照常落运行记录并跑完
    /// （环境探测未完成，所以执行结果是 failed——这是执行失败，不是被边界拒绝）。
    #[tokio::test]
    async fn run_now_still_runs_allowed_schedule() {
        let st = state("b09b-run-plain");
        insert_unchecked_schedule(
            &st,
            "sc_b09b_allowed",
            "site_backup",
            r#"{"domain":"example.com","site_root":"/nonexistent-zaobot-b09b-run-2b9d","backup_dir":"/nonexistent-zaobot-b09b-backups"}"#,
        );

        let resp = run_now(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("sc_b09b_allowed".into()),
            Bytes::new(),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["run"]["trigger"], "scheduler");
        assert_eq!(
            v["run"]["status"], "failed",
            "用例前提：环境探测未完成/站点目录不存在让执行失败"
        );

        let runs = st.db.list_runs(10).unwrap();
        assert_eq!(runs.len(), 1, "允许范围内的立即执行必须落运行记录");
        assert_eq!(runs[0].playbook_id, "site_backup");

        let after = st.db.get_schedule("sc_b09b_allowed").unwrap().unwrap();
        assert!(after.last_run_at.is_some(), "执行结束后应回写 last_run_at");
        assert_eq!(after.last_status.as_deref(), Some("failed"));
    }

    // ---------------- M17-02：kind: secret 的剧本不得定时执行 ----------------

    const M17_SENTINEL: &str = "ZAOBOT-DB-SENTINEL-9f3a";

    const M17_SECRET_PLAYBOOK: &str = r#"
id: m17_secret_sched
name: M17 口令定时
params:
  - name: password
    kind: secret
    required: true
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;

    fn insert_m17_secret_playbook(st: &AppState) {
        st.db
            .upsert_custom_playbook("m17_secret_sched", M17_SECRET_PLAYBOOK)
            .unwrap();
    }

    #[tokio::test]
    async fn create_rejects_secret_kind_with_the_m17_message() {
        let st = state("m17-secret-create");
        insert_m17_secret_playbook(&st);

        let msg = expect_bad_request(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "m17_secret_sched".into(),
                    params: BTreeMap::from([("password".to_string(), M17_SENTINEL.to_string())]),
                    cron: "*/5 * * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        assert_eq!(msg, SECRET_SCHEDULE_MSG);
        assert_eq!(msg, "该剧本需要口令，不能定时执行");
        assert!(st.db.list_schedules().unwrap().is_empty());
        assert!(!audit_texts(&st).contains(M17_SENTINEL));
    }

    #[tokio::test]
    async fn update_rejects_secret_kind_and_keeps_the_old_row() {
        let st = state("m17-secret-update");
        insert_m17_secret_playbook(&st);
        // 历史行（剧本当时还没被标 secret 时落库）也要挡住更新。
        insert_unchecked_schedule(
            &st,
            "sc_m17_secret",
            "m17_secret_sched",
            &format!(r#"{{"password":"{M17_SENTINEL}"}}"#),
        );

        let msg = expect_bad_request(
            update(
                State(st.clone()),
                auth(),
                Path("sc_m17_secret".into()),
                Json(UpdateReq {
                    cron: "*/10 * * * *".into(),
                    params: BTreeMap::from([(
                        "password".to_string(),
                        "Another-Secret-1".to_string(),
                    )]),
                    enabled: false,
                }),
            )
            .await,
        );
        assert_eq!(msg, SECRET_SCHEDULE_MSG);

        let after = st.db.get_schedule("sc_m17_secret").unwrap().unwrap();
        assert_eq!(after.cron, "*/5 * * * *");
        assert!(after.enabled);
        assert!(after.params.contains(M17_SENTINEL), "更新被拒不能改旧行");
        assert!(!audit_texts(&st).contains(M17_SENTINEL));
    }

    #[tokio::test]
    async fn run_now_rejects_secret_kind_schedule() {
        let st = state("m17-secret-run-now");
        insert_m17_secret_playbook(&st);
        insert_unchecked_schedule(
            &st,
            "sc_m17_secret_now",
            "m17_secret_sched",
            &format!(r#"{{"password":"{M17_SENTINEL}"}}"#),
        );

        let msg = expect_bad_request(
            run_now(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("sc_m17_secret_now".into()),
                Bytes::new(),
            )
            .await,
        );
        assert_eq!(msg, SECRET_SCHEDULE_MSG);
        assert!(st.db.list_runs(10).unwrap().is_empty());
        assert!(!audit_texts(&st).contains(M17_SENTINEL));
    }

    // ---------------- C2b：危险剧本不能定时 ----------------

    fn expect_not_schedulable<T>(result: ApiResult<T>) -> ApiError {
        match result {
            Err(e @ ApiError::ReauthNotSchedulable) => e,
            Err(other) => panic!("期望 reauth_not_schedulable，得到 {other:?}"),
            Ok(_) => panic!("危险剧本不能创建/更新/立即执行定时计划"),
        }
    }

    const REAUTH_CUSTOM: &str = r#"
id: c2b_sched_reauth
name: C2b 定时再认证
reauth: true
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;

    #[test]
    fn reauth_custom_fixture_is_a_reauth_playbook() {
        let pb = Playbook::from_yaml(REAUTH_CUSTOM).unwrap();
        assert!(pb.requires_reauth());
    }

    #[tokio::test]
    async fn create_rejects_reauth_playbook_without_persisting() {
        let st = state("c2b-sched-create");
        let err = expect_not_schedulable(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "firewall_enable".into(),
                    params: BTreeMap::from([
                        ("manager".into(), "ufw".into()),
                        ("zaobot_port".into(), "8443".into()),
                    ]),
                    cron: "*/5 * * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        let body = err.into_response();
        assert_eq!(body.status(), StatusCode::BAD_REQUEST);
        let v: Value = serde_json::from_slice(
            &axum::body::to_bytes(body.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(v["code"], "reauth_not_schedulable", "{v}");
        assert!(st.db.list_schedules().unwrap().is_empty());
        assert!(
            st.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .all(|a| a.action != "schedule_created")
        );
    }

    #[tokio::test]
    async fn create_rejects_service_control_playbooks() {
        let st = state("m22-sched-service");
        for (id, params) in [
            (
                "service_start",
                BTreeMap::from([("unit".into(), "nginx.service".into())]),
            ),
            (
                "service_restart",
                BTreeMap::from([("unit".into(), "nginx.service".into())]),
            ),
            (
                "service_enable",
                BTreeMap::from([
                    ("unit".into(), "nginx.service".into()),
                    ("confirm_unit".into(), "nginx.service".into()),
                ]),
            ),
            (
                "process_terminate",
                BTreeMap::from([
                    ("pid".into(), "1234".into()),
                    ("name".into(), "worker".into()),
                    ("start_ticks".into(), "500".into()),
                    ("start_time".into(), "1700000002".into()),
                    ("confirm".into(), "1234:worker".into()),
                ]),
            ),
            (
                "process_kill",
                BTreeMap::from([
                    ("pid".into(), "1234".into()),
                    ("name".into(), "worker".into()),
                    ("start_ticks".into(), "500".into()),
                    ("start_time".into(), "1700000002".into()),
                    ("confirm".into(), "1234:worker".into()),
                ]),
            ),
            (
                "process_renice",
                BTreeMap::from([
                    ("pid".into(), "1234".into()),
                    ("name".into(), "worker".into()),
                    ("start_ticks".into(), "500".into()),
                    ("start_time".into(), "1700000002".into()),
                    ("nice".into(), "5".into()),
                    ("confirm".into(), "1234:worker".into()),
                ]),
            ),
        ] {
            let err = expect_not_schedulable(
                create(
                    State(st.clone()),
                    auth(),
                    ClientIp("127.0.0.1".into()),
                    Json(CreateReq {
                        playbook_id: id.into(),
                        params,
                        cron: "*/5 * * * *".into(),
                        enabled: true,
                    }),
                )
                .await,
            );
            assert_eq!(
                err.into_response().status(),
                StatusCode::BAD_REQUEST,
                "{id}"
            );
        }
        assert!(st.db.list_schedules().unwrap().is_empty());
    }

    #[tokio::test]
    async fn update_rejects_reauth_playbook_and_keeps_the_old_row() {
        let st = state("c2b-sched-update");
        insert_unchecked_schedule(&st, "sc_c2b_fw", "firewall_enable", "{}");
        let before = st.db.get_schedule("sc_c2b_fw").unwrap().unwrap();

        let err = expect_not_schedulable(
            update(
                State(st.clone()),
                auth(),
                Path("sc_c2b_fw".into()),
                Json(UpdateReq {
                    cron: "*/10 * * * *".into(),
                    params: BTreeMap::new(),
                    enabled: false,
                }),
            )
            .await,
        );
        assert!(matches!(err, ApiError::ReauthNotSchedulable));

        let after = st.db.get_schedule("sc_c2b_fw").unwrap().unwrap();
        assert_eq!(after.cron, before.cron, "拒绝时不能改行");
        assert_eq!(after.enabled, before.enabled);
        assert!(
            st.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .all(|a| a.action != "schedule_updated")
        );
    }

    #[tokio::test]
    async fn run_now_rejects_reauth_playbook_without_running() {
        let st = state("c2b-sched-run");
        insert_unchecked_schedule(&st, "sc_c2b_fw_now", "firewall_enable", "{}");

        let err = expect_not_schedulable(
            run_now(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("sc_c2b_fw_now".into()),
                Bytes::new(),
            )
            .await,
        );
        assert!(matches!(err, ApiError::ReauthNotSchedulable));
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let after = st.db.get_schedule("sc_c2b_fw_now").unwrap().unwrap();
        assert!(after.last_run_at.is_none());
        assert_eq!(after.last_status, None);
    }

    #[tokio::test]
    async fn schedule_view_exposes_requires_reauth() {
        let st = state("c2b-sched-view");
        insert_unchecked_schedule(&st, "sc_c2b_view_fw", "firewall_enable", "{}");
        insert_unchecked_schedule(&st, "sc_c2b_view_backup", "backup_dir", "{}");
        let resp = list(State(st.clone()), auth()).await.unwrap();
        let v: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_response().into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        let item = |id: &str| {
            v["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == id)
                .unwrap()
        };
        assert_eq!(item("sc_c2b_view_fw")["requires_reauth"], true);
        assert_eq!(item("sc_c2b_view_backup")["requires_reauth"], false);
    }

    // ---------------- ADR-042：可调度范围与 db_dump 时间戳 ----------------

    #[tokio::test]
    async fn create_rejects_non_allowlisted_playbook() {
        let st = state("adr042-create-backup-dir");
        let msg = expect_bad_request(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "backup_dir".into(),
                    params: BTreeMap::from([("dir".to_string(), "/tmp".to_string())]),
                    cron: "*/5 * * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        assert_eq!(msg, NOT_SCHEDULABLE_MSG);
        assert!(st.db.list_schedules().unwrap().is_empty());
        assert!(!audit_texts(&st).contains("schedule_created"));
    }

    #[tokio::test]
    async fn update_rejects_non_allowlisted_playbook_and_keeps_the_old_row() {
        let st = state("adr042-update-backup-dir");
        insert_unchecked_schedule(
            &st,
            "sc_adr042_backup_dir",
            "backup_dir",
            r#"{"dir":"/tmp"}"#,
        );
        let before = st.db.get_schedule("sc_adr042_backup_dir").unwrap().unwrap();

        let msg = expect_bad_request(
            update(
                State(st.clone()),
                auth(),
                Path("sc_adr042_backup_dir".into()),
                Json(UpdateReq {
                    cron: "*/10 * * * *".into(),
                    params: BTreeMap::from([("dir".to_string(), "/var".to_string())]),
                    enabled: false,
                }),
            )
            .await,
        );
        assert_eq!(msg, NOT_SCHEDULABLE_MSG);

        let after = st.db.get_schedule("sc_adr042_backup_dir").unwrap().unwrap();
        assert_eq!(after.cron, before.cron);
        assert_eq!(after.params, before.params);
        assert_eq!(after.enabled, before.enabled);
        assert!(
            st.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .all(|a| a.action != "schedule_updated")
        );
    }

    #[tokio::test]
    async fn run_now_rejects_non_allowlisted_playbook_without_running() {
        let st = state("adr042-run-backup-dir");
        insert_unchecked_schedule(
            &st,
            "sc_adr042_backup_dir_now",
            "backup_dir",
            r#"{"dir":"/tmp"}"#,
        );

        let msg = expect_bad_request(
            run_now(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("sc_adr042_backup_dir_now".into()),
                Bytes::new(),
            )
            .await,
        );
        assert_eq!(msg, NOT_SCHEDULABLE_MSG);
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let after = st
            .db
            .get_schedule("sc_adr042_backup_dir_now")
            .unwrap()
            .unwrap();
        assert!(after.last_run_at.is_none());
        assert_eq!(after.last_status, None);
    }

    #[tokio::test]
    async fn create_rejects_db_dump_without_timestamp() {
        let st = state("adr042-create-dump-no-token");
        let msg = expect_bad_request(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "db_dump".into(),
                    params: BTreeMap::from([
                        ("database".to_string(), "app".to_string()),
                        ("dump_file".to_string(), "app.sql".to_string()),
                    ]),
                    cron: "0 3 * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        assert_eq!(msg, DB_DUMP_TOKEN_MSG);
        assert!(st.db.list_schedules().unwrap().is_empty());
    }

    #[tokio::test]
    async fn create_accepts_db_dump_with_timestamp() {
        let st = state("adr042-create-dump-token");
        let resp = create(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Json(CreateReq {
                playbook_id: "db_dump".into(),
                params: BTreeMap::from([
                    ("database".to_string(), "app".to_string()),
                    ("dump_file".to_string(), "app-{timestamp}.sql".to_string()),
                ]),
                cron: "0 3 * * *".into(),
                enabled: true,
            }),
        )
        .await
        .unwrap()
        .into_response();
        let v = body_json(resp).await;
        assert_eq!(v["item"]["playbook_id"], "db_dump");
        assert_eq!(
            v["item"]["params"]["dump_file"], "app-{timestamp}.sql",
            "创建时保留占位符，执行前才展开"
        );
        assert_eq!(st.db.list_schedules().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn create_rejects_unsafe_db_dump_database_expansion() {
        let st = state("adr042-create-dump-unsafe-db");
        let msg = expect_bad_request(
            create(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Json(CreateReq {
                    playbook_id: "db_dump".into(),
                    params: BTreeMap::from([
                        ("database".to_string(), "../escape".to_string()),
                        (
                            "dump_file".to_string(),
                            "{database}-{timestamp}.sql".to_string(),
                        ),
                    ]),
                    cron: "0 3 * * *".into(),
                    enabled: true,
                }),
            )
            .await,
        );
        assert!(msg.contains("安全的文件名"), "{msg}");
        assert!(
            st.db.list_schedules().unwrap().is_empty(),
            "展开后带路径分隔符的计划不能落库"
        );
    }

    #[tokio::test]
    async fn update_rejects_db_dump_without_timestamp() {
        let st = state("adr042-update-dump-no-token");
        insert_unchecked_schedule(
            &st,
            "sc_adr042_dump_update",
            "db_dump",
            r#"{"engine":"mysql","database":"app","dump_file":"app-{timestamp}.sql"}"#,
        );
        let before = st
            .db
            .get_schedule("sc_adr042_dump_update")
            .unwrap()
            .unwrap();

        let msg = expect_bad_request(
            update(
                State(st.clone()),
                auth(),
                Path("sc_adr042_dump_update".into()),
                Json(UpdateReq {
                    cron: "0 4 * * *".into(),
                    params: BTreeMap::from([
                        ("database".to_string(), "app".to_string()),
                        ("dump_file".to_string(), "app.sql".to_string()),
                    ]),
                    enabled: true,
                }),
            )
            .await,
        );
        assert_eq!(msg, DB_DUMP_TOKEN_MSG);

        let after = st
            .db
            .get_schedule("sc_adr042_dump_update")
            .unwrap()
            .unwrap();
        assert_eq!(after.cron, before.cron);
        assert_eq!(after.params, before.params);
    }

    #[tokio::test]
    async fn run_now_rejects_db_dump_unchecked_params_without_timestamp() {
        let st = state("adr042-run-dump-no-token");
        insert_unchecked_schedule(
            &st,
            "sc_adr042_dump_now",
            "db_dump",
            r#"{"engine":"mysql","database":"app","dump_file":"app.sql"}"#,
        );

        let msg = expect_bad_request(
            run_now(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("sc_adr042_dump_now".into()),
                Bytes::new(),
            )
            .await,
        );
        assert_eq!(msg, DB_DUMP_TOKEN_MSG);
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let after = st.db.get_schedule("sc_adr042_dump_now").unwrap().unwrap();
        assert!(after.last_run_at.is_none());
        assert_eq!(after.last_status, None);
    }
}
