//! 剧本接口：列表、详情、执行、历史、导入自定义。
//!
//! 权限模型很简单：**登录用户可以做任何剧本操作**。这与「Agent 只能读」
//! 并不矛盾——梯度里的「确定」档本来就是「人写、人点」，人在这里是决策者。
//! 真正把风险压下去的，是剧本本身被限制在 12 个类型化动作里。

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::run_hub::RunLive;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::OwnedMutexGuard;
use zaobot_appstore::{
    catalog as app_catalog, manifest::ParamType as AppParamType, params as app_params,
};
use zaobot_core::model::RunRecord;
use zaobot_docker::{ImageId, ProjectName};
use zaobot_playbook::{Engine, Playbook, Redactor, RunCtl, RunEvent, RunObserver};

#[derive(Deserialize)]
pub struct RunReq {
    #[serde(default)]
    pub params: BTreeMap<String, String>,
    /// true 时只出计划，不动系统
    #[serde(default)]
    pub dry_run: bool,
    /// true 时立刻返回 202，客户端随后订阅事件流。
    /// 缺省 false：旧前端与冒烟脚本的行为与改动前一致。
    #[serde(default)]
    pub detach: bool,
    /// 当前账户密码。只在 `requires_reauth` 的真实执行里读取；
    /// 预演与其他剧本一律忽略（不校验、不审计）。
    /// **刻意不 derive Debug**：口令不能被日志打印。
    #[serde(default)]
    pub password: Option<String>,
    /// 键入确认：`confirm_only` 剧本的真实执行必须逐字等于对象名
    /// （第一个 required 参数的提交值）。预演忽略，与 password 同一语义。
    /// 只在本路由校验，Engine 与 `start_run_inner` 不看它——草案批准、
    /// MCP、定时等其它入口不承担这条校验（它们本来就拒绝 danger 或
    /// 要求人工批准）。
    #[serde(default)]
    pub confirm: Option<String>,
}

#[derive(Deserialize)]
pub struct ImportReq {
    pub yaml: String,
}

#[derive(Deserialize)]
pub struct RunsQuery {
    pub bot_id: Option<String>,
    pub limit: Option<u32>,
    pub playbook_id: Option<String>,
    /// `active=1`：只要 queued / running。
    pub active: Option<String>,
    /// `attention=1`：只要需要人看一眼的（重启中断、定时失败）。
    pub attention: Option<String>,
}

#[derive(Serialize)]
pub struct RunView {
    pub bot_id: Option<String>,
    pub id: String,
    pub playbook_id: String,
    pub playbook_name: String,
    pub status: String,
    pub dry_run: bool,
    pub trigger: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub username: String,
    pub params: Value,
    pub report: Value,
    pub acked_at: Option<i64>,
}

pub(crate) fn run_view(r: &RunRecord) -> RunView {
    RunView {
        bot_id: r.bot_id.clone(),
        id: r.id.clone(),
        playbook_id: r.playbook_id.clone(),
        playbook_name: r.playbook_name.clone(),
        status: r.status.clone(),
        dry_run: r.dry_run,
        trigger: r.trigger.clone(),
        started_at: r.started_at,
        finished_at: r.finished_at,
        username: r.username.clone(),
        params: redact_json_secret_shapes(serde_json::from_str(&r.params).unwrap_or(Value::Null)),
        report: redact_json_secret_shapes(serde_json::from_str(&r.report).unwrap_or(Value::Null)),
        acked_at: r.acked_at,
    }
}

/// Historical runs predate shape filtering. Never expose credential-shaped
/// strings even when reading an old row directly from the database.
fn redact_json_secret_shapes(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(crate::routes_bots::redact_secret_shapes(&text)),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(redact_json_secret_shapes).collect())
        }
        Value::Object(items) => Value::Object(
            items
                .into_iter()
                .map(|(key, value)| (key, redact_json_secret_shapes(value)))
                .collect(),
        ),
        other => other,
    }
}

/// Runs created before Bot ownership existed have no Bot owner. Only their
/// recorded creator may read them; `system` and every other user fail closed.
pub(crate) fn owned_run(
    state: &AppState,
    user_id: i64,
    username: &str,
    run: &RunRecord,
) -> ApiResult<()> {
    match run.bot_id.as_deref() {
        Some(bot_id) => crate::routes_bots::owned_bot(state, user_id, bot_id).map(|_| ()),
        None if run.username == username => Ok(()),
        None => Err(ApiError::NotFound("该执行记录".into())),
    }
}

/// 内置 + 自定义，按 id 合并。自定义不能覆盖内置 id（导入时已拒绝），
/// 所以这里不存在谁盖谁的问题。
pub(crate) fn all_playbooks(state: &AppState) -> ApiResult<Vec<Playbook>> {
    let mut list = zaobot_playbook::builtin::load().map_err(ApiError::internal)?;
    for (id, yaml) in state.db.list_custom_playbooks()? {
        match Playbook::from_yaml(&yaml) {
            Ok(pb) => list.push(pb),
            Err(e) => {
                // 库里的 YAML 坏了不该让整页 500：跳过并留日志。
                tracing::warn!(id = %id, error = %e, "自定义剧本无法解析，已跳过");
            }
        }
    }
    Ok(list)
}

pub(crate) fn find_playbook(state: &AppState, id: &str) -> ApiResult<Playbook> {
    all_playbooks(state)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::NotFound(format!("剧本 {id}")))
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<impl IntoResponse> {
    let books = all_playbooks(&state)?;
    // 每个剧本各查一条。剧本只有十几个，N+1 在这个量级换来的正确性很划算：
    // 先取最近 200 条再在内存里找，冷门剧本只要最近一次执行早于这 200 条，
    // `last_run` 就会变成 null，界面会误以为它从没跑过。
    let mut items = Vec::with_capacity(books.len());
    for p in &books {
        let last = state
            .db
            .list_runs_filtered(u32::MAX, Some(p.id.as_str()))?
            .into_iter()
            .find(|r| owned_run(&state, who.user_id, &who.username, r).is_ok());
        items.push(json!({
            "id": p.id,
            "name": p.name,
            "description": p.description,
            "category": p.category,
            "danger": p.danger,
            "requires_reauth": p.requires_reauth(),
            "confirm_only": p.confirm_only,
            "builtin": zaobot_playbook::builtin::is_builtin(&p.id),
            "step_count": p.steps.len(),
            "params": p.params,
            "last_run": last.map(|r| json!({
                "id": r.id,
                "status": r.status,
                "started_at": r.started_at,
                "dry_run": r.dry_run,
            })),
        }));
    }

    Ok(Json(json!({ "items": items })))
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let pb = find_playbook(&state, &id)?;
    let mut playbook = serde_json::to_value(&pb).map_err(ApiError::internal)?;
    playbook["requires_reauth"] = json!(pb.requires_reauth());
    Ok(Json(json!({
        "playbook": playbook,
        "builtin": zaobot_playbook::builtin::is_builtin(&id),
    })))
}

pub async fn run(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<RunReq>,
) -> ApiResult<Response> {
    let pb = find_playbook(&state, &id)?;
    // 删除/卸载类剧本在启动前做只读绑定检查；命中 409，查询失败 500。
    // 预演同样检查：守卫只读，提前告诉用户「真跑也会被拦」比先给计划再失败好。
    if let Err(resp) = binding_guard(&state, &pb.id, &req.params) {
        return Ok(*resp);
    }
    // 键入确认：`confirm_only` 剧本的真实执行要求 `confirm` 逐字等于对象名
    // （第一个 required 参数的提交值）。预演豁免，与 password 同一语义。
    // 校验只在这里做，不放进 Engine / start_run_inner：草案批准、MCP、定时
    // 等入口本来就拒绝 danger 或要求人工批准，不应被这条入口规则影响。
    // 失败时没有 run 记录、没有 queued 事件、没有 playbook_run 审计。
    if !req.dry_run
        && let Some(param) = pb.confirm_param()
    {
        let submitted = req.params.get(&param.name).map(String::as_str);
        if req.confirm.as_deref() != submitted || submitted.is_none() {
            return Err(ApiError::ConfirmRequired);
        }
    }
    // 预演一律豁免：不带密码、带了也不校验、不写 reauth 审计。
    // 非危险剧本保持原样。真实执行危险剧本必须在 start_run 之前完成校验，
    // 失败时没有 run 记录、没有 queued 事件、没有 playbook_run 审计。
    let proof = if req.dry_run || !pb.requires_reauth() {
        ReauthProof::NotRequired
    } else {
        crate::auth::require_reauth(
            &state,
            &who,
            &ip,
            req.password.as_deref(),
            &format!("playbook.run:{}", pb.id),
        )
        .await?;
        ReauthProof::Verified
    };
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params: req.params,
            dry: req.dry_run,
            username: &who.username,
            ip: &ip,
            trigger: "manual",
            reauth: proof,
        },
    )?;

    if req.detach {
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({ "run": run_view(&started.record) })),
        )
            .into_response());
    }

    let record = await_done(&state, started).await?;
    Ok(Json(json!({ "run": run_view(&record) })).into_response())
}

/// 再认证凭据。由入口层在**校验完当前密码之后**显式传入。
///
/// 这是防止未来新路由绕过 step-up 的第二道闸：`start_run_inner` 会拒绝
/// 「非预演 + requires_reauth + NotRequired」的组合。编译器逼着每个新增
/// 调用点表态，而不是默认放行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReauthProof {
    NotRequired,
    Verified,
}

/// 四条入口（手动执行、批准提案、定时立即执行、定时器）共用的请求描述。
pub(crate) struct RunRequest<'a> {
    pub bot_id: Option<String>,
    pub pb: &'a Playbook,
    pub params: BTreeMap<String, String>,
    pub dry: bool,
    pub username: &'a str,
    pub ip: &'a str,
    pub trigger: &'a str,
    /// 见 [`ReauthProof`]。
    pub reauth: ReauthProof,
}

pub(crate) struct Started {
    /// 刚创建时的记录（queued）。
    pub record: RunRecord,
    /// 结束后的记录。任务在自己的 tokio task 里跑，与请求生命周期无关。
    pub done: tokio::task::JoinHandle<RunRecord>,
}

/// 排队执行。**执行从这一刻起有自己的生命周期，与请求无关**——
/// 请求 future 被 hyper 丢弃时，执行任务照常跑完、回滚、落库。
pub(crate) fn start_run(state: &AppState, req: RunRequest<'_>) -> ApiResult<Started> {
    start_run_inner(state, req, None)
}

/// 调用方已经拿到执行锁（定时器用 `try_lock_owned` 抢到的），任务里跳过等锁。
pub(crate) fn start_run_with_gate(
    state: &AppState,
    req: RunRequest<'_>,
    gate: OwnedMutexGuard<()>,
) -> ApiResult<Started> {
    start_run_inner(state, req, Some(gate))
}

fn start_run_inner(
    state: &AppState,
    req: RunRequest<'_>,
    gate: Option<OwnedMutexGuard<()>>,
) -> ApiResult<Started> {
    let RunRequest {
        bot_id,
        pb,
        params,
        dry,
        username,
        ip,
        trigger,
        reauth,
    } = req;

    // 单入口不变量：危险剧本的真实执行必须有已验证凭据。
    // 预演豁免；非危险剧本不受影响。密码校验必须已经发生在调用这里之前，
    // 所以这条失败是编程错误（500），不是用户可触发的 400。
    if !dry && pb.requires_reauth() && reauth != ReauthProof::Verified {
        return Err(ApiError::Internal(
            "内部错误：危险剧本缺少已验证的再认证凭据".into(),
        ));
    }

    // 1. 落一条 queued 的记录；注册；发 queued（ahead = 此刻其它未结束的运行数）。
    let run_id = format!("r_{}", &zaobot_core::auth::generate_token()[..16]);
    // 敏感参数（`sensitive: true` 或 `kind: secret`）参与执行，但**不落库**：
    // `runs.params` 只存清洗后的副本。同一个 Redactor 还交给报告、审计与 SSE，
    // server 层不另写替换逻辑。
    let redactor = Engine::redactor(pb, &params);
    let stored_params = redactor.redact_params(&params);
    let stored_params: BTreeMap<String, String> = stored_params
        .into_iter()
        .map(|(key, value)| (key, crate::routes_bots::redact_secret_shapes(&value)))
        .collect();
    let record = RunRecord {
        id: run_id.clone(),
        playbook_id: pb.id.clone(),
        playbook_name: pb.name.clone(),
        status: "queued".into(),
        dry_run: dry,
        trigger: trigger.to_string(),
        started_at: now_secs(),
        finished_at: None,
        username: username.to_string(),
        params: serde_json::to_string(&stored_params).unwrap_or_else(|_| "{}".into()),
        report: "[]".into(),
        acked_at: None,
        bot_id,
    };
    state.db.insert_run(&record)?;

    // 注册与 queued 事件都在返回前同步完成：订阅者不会漏掉开头。
    let live = state.hub.register(&run_id);
    let ahead = state.hub.active_count().saturating_sub(1);
    live.emit(json!({ "type": "queued", "run_id": run_id, "ahead": ahead }));

    // 2. spawn：以下全部在任务里。
    let fallback = record.clone();
    let pb = pb.clone();
    let username = username.to_string();
    let ip = ip.to_string();
    let trigger = trigger.to_string();
    let bg_state = state.clone();
    let id = run_id.clone();
    let done = tokio::spawn(async move {
        // 再套一层 spawn：任何意料之外的 panic 都落成 failed 记录，
        // 绝不让它停在 running。
        let inner_state = bg_state.clone();
        let inner_live = live.clone();
        let inner_id = id.clone();
        let joined = tokio::spawn(async move {
            run_body(
                inner_state,
                inner_id,
                pb,
                params,
                dry,
                username,
                ip,
                trigger,
                redactor,
                inner_live,
                gate,
            )
            .await
        })
        .await;

        match joined {
            Ok(rec) => rec,
            Err(e) => {
                tracing::error!(run_id = %id, error = %e, "执行任务异常退出");
                fail_unexpected(&bg_state, &id, &live, fallback).await
            }
        }
    });

    Ok(Started { record, done })
}

#[allow(clippy::too_many_arguments)]
async fn run_body(
    state: AppState,
    run_id: String,
    pb: Playbook,
    params: BTreeMap<String, String>,
    dry: bool,
    username: String,
    ip: String,
    trigger: String,
    redactor: Redactor,
    live: Arc<RunLive>,
    gate: Option<OwnedMutexGuard<()>>,
) -> RunRecord {
    let observer: Arc<dyn RunObserver> = Arc::new(DbObserver::with_redactor(
        live.clone(),
        state.db.clone(),
        run_id.clone(),
        redactor.clone(),
    ));
    let ctl = RunCtl {
        observer: Some(observer),
        cancel: live.cancel_token(),
    };

    // 3. 等执行锁。排队期间被中止 → cancelled，从不进入 running。
    let gate = match gate {
        Some(g) => Some(g),
        None => {
            let mutex = state.run_gate.clone();
            tokio::select! {
                g = mutex.lock_owned() => Some(g),
                _ = ctl.cancel.cancelled() => None,
            }
        }
    };
    let Some(_gate) = gate else {
        let report = serde_json::to_string(&json!([{
            "id": "-",
            "name": "排队",
            "status": "cancelled",
            "deferred": false,
            "text": "排队中被中止，没有开始执行",
        }]))
        .unwrap_or_else(|_| "[]".into());
        let _ = state.db.finish_run(&run_id, "cancelled", &report);
        return finalize(
            &state, &run_id, &pb, &trigger, dry, &username, &ip, &params, &redactor, &live,
        );
    };

    // 4. running
    if let Err(e) = state.db.set_run_status(&run_id, "running") {
        tracing::warn!(run_id = %run_id, error = %e, "状态写入失败");
    }

    // 镜像删除之后要清备注。先把「这次删的是哪个镜像 ID」解析出来——删除
    // 成功之后镜像已不在 `docker image ls` 里，用 ref 就再也对不上 ID 了。
    // 只在真跑时解析（预演不删任何东西）。
    let note_targets = if !dry && pb.id == "image_remove" {
        image_note_targets(&state, params.get("image").map(String::as_str)).await
    } else {
        Vec::new()
    };

    // 5. 引擎。放到独立任务里：panic 变成 JoinError，而不是把收尾逻辑一起带走。
    let engine = state.engine.clone();
    let pb_for_run = pb.clone();
    let params_for_run = params.clone();
    let joined = tokio::spawn(async move {
        engine
            .run_with(&pb_for_run, params_for_run, dry, &ctl)
            .await
    })
    .await;

    let (status, report_json) = match joined {
        Ok(Ok(result)) => {
            // 回滚记录并入 steps：报告只有「一串步骤」这一种形状，
            // 前端与 agent 都不用为多一个数组写分支。
            let mut all = result.steps.clone();
            all.extend(result.rollbacks.clone());
            let mut value = serde_json::to_value(&all).unwrap_or_else(|_| json!([]));
            redactor.redact_json(&mut value);
            (
                result.status.as_str().to_string(),
                serde_json::to_string(&value).unwrap_or_else(|_| "[]".into()),
            )
        }
        Ok(Err(e)) => {
            // 手写的这条也要带 `deferred`：前端按 `s.deferred === true` 决定
            // 要不要标「预演未验」。缺键会让它落进 undefined，虽然判等是 false，
            // 但「报告里每条 step 形状一致」这个约定就不成立了。
            let mut value = json!([{
                "id": "-",
                "name": "参数校验",
                "status": "failed",
                "deferred": false,
                "error": e.to_string(),
            }]);
            redactor.redact_json(&mut value);
            (
                "failed".to_string(),
                serde_json::to_string(&value).unwrap_or_else(|_| "[]".into()),
            )
        }
        Err(e) => {
            tracing::error!(run_id = %run_id, error = %e, "执行任务异常退出");
            let mut value = append_task_failure_value(&state, &run_id);
            redactor.redact_json(&mut value);
            (
                "failed".to_string(),
                serde_json::to_string(&value).unwrap_or_else(|_| "[]".into()),
            )
        }
    };

    // 镜像删除成功后清掉备注行（键是删除前解析出的镜像 ID）。
    if !dry && status == "ok" {
        for id in &note_targets {
            if let Err(e) = state.db.delete_image_note(id) {
                tracing::warn!(run_id = %run_id, image = %id, error = %e, "清理镜像备注失败");
            }
        }
    }

    // 6. 合并落库
    let report_json = match serde_json::from_str::<Value>(&report_json) {
        Ok(value) => {
            serde_json::to_string(&redact_json_secret_shapes(value)).unwrap_or_else(|_| "[]".into())
        }
        Err(_) => report_json,
    };
    if let Err(e) = state.db.finish_run(&run_id, &status, &report_json) {
        tracing::warn!(run_id = %run_id, error = %e, "结果写入失败");
    }

    // 应用商店实例登记与专用审计（B-05）。放在动作成功之后：compose 层
    // 的失败已经在动作里回滚；这里只把成功的状态写进 app_instances。
    if !dry && status == "ok" {
        sync_app_after_run(&state, &pb, &params, &username, &ip);

        // runtime_nginx 成功后自动接管：用户不需要再去环境页手动点纳管。
        // 后台执行，不阻塞本次运行结果；失败只写日志，环境页可重试。
        if pb.id == "runtime_nginx" {
            let state = state.clone();
            tokio::spawn(async move {
                match crate::routes_env::auto_adopt_nginx(&state).await {
                    Ok(true) => tracing::info!("runtime_nginx 安装后已自动接管 nginx"),
                    Ok(false) => {}
                    Err(e) => tracing::warn!(error = %e, "runtime_nginx 安装后自动接管失败"),
                }
            });
        }
    }

    // 7. 审计 + finished 事件 + live.finish + 返回最终记录
    finalize(
        &state, &run_id, &pb, &trigger, dry, &username, &ip, &params, &redactor, &live,
    )
}

#[allow(clippy::too_many_arguments)]
fn finalize(
    state: &AppState,
    run_id: &str,
    pb: &Playbook,
    trigger: &str,
    dry: bool,
    username: &str,
    ip: &str,
    params: &BTreeMap<String, String>,
    redactor: &Redactor,
    live: &RunLive,
) -> RunRecord {
    let now = now_secs();
    let record = state
        .db
        .get_run(run_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| RunRecord {
            id: run_id.to_string(),
            playbook_id: pb.id.clone(),
            playbook_name: pb.name.clone(),
            status: "failed".into(),
            dry_run: dry,
            trigger: trigger.to_string(),
            started_at: now,
            finished_at: Some(now),
            username: username.to_string(),
            params: "{}".into(),
            report: "[]".into(),
            acked_at: None,
            bot_id: state
                .db
                .get_run(run_id)
                .ok()
                .flatten()
                .and_then(|r| r.bot_id),
        });

    let record_bot_id = state
        .db
        .get_run(run_id)
        .ok()
        .flatten()
        .and_then(|r| r.bot_id);
    let mut detail = format!(
        "{} | {} | {} | dry={} | {}",
        pb.id,
        record.status,
        trigger,
        dry,
        params
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    // M22-04：`process_control` 的 op 写死在剧本 args 里（不是参数），
    // 但审计要求带上 pid/name/op/start_time/start_ticks/nice。把 op 追加到
    // detail 末尾；值只来自剧本 YAML，不会回显命令或环境。
    if let Some(op) = process_action_op(pb) {
        detail.push_str(&format!(" | op={op}"));
    }
    // 审计是六个出口之一：敏感值在这里也必须被替换。参数键可能重复出现，
    // 用同一个 Redactor 做全文替换（报告与 SSE 在引擎侧已清洗，这里再兜一层）。
    if let Some(bot_id) = &record_bot_id {
        detail.push_str(&format!(" | bot={bot_id}"));
    }
    let detail = redactor.redact_text(&detail);
    let detail = crate::routes_bots::redact_secret_shapes(&detail);
    if let Err(e) = state.db.audit(
        None,
        Some(username),
        Some(ip),
        "playbook_run",
        Some(&detail),
    ) {
        tracing::warn!(run_id = %run_id, error = %e, "执行审计写入失败");
    }

    // C2c：on-disk 内容复检拒绝的专用审计。detail 只有 playbook / project /
    // file / dry（app_start 用 app / instance），**不含错误原因、compose 或
    // .env 内容**。扫描的是最终报告（steps 与 rollback 已在 run_body 合并），
    // 因此主步骤与回滚拒绝都能覆盖到。
    if let Some(rejected) = compose_check_rejected_detail(state, &record, params) {
        let rejected = redactor.redact_text(&rejected);
        if let Err(e) = state.db.audit(
            None,
            Some(username),
            Some(ip),
            "compose_check_rejected",
            Some(&rejected),
        ) {
            tracing::warn!(run_id = %run_id, error = %e, "compose 复检审计写入失败");
        }
    }

    live.emit(json!({ "type": "finished", "run": run_view(&record) }));
    live.finish();
    record
}

/// 报告里的 on-disk 复检拒绝 → 审计 detail。没有拒绝返回 `None`。
fn compose_check_rejected_detail(
    state: &AppState,
    record: &RunRecord,
    params: &BTreeMap<String, String>,
) -> Option<String> {
    let steps: Vec<Value> = serde_json::from_str(&record.report).ok()?;
    let step = steps.iter().find(|step| {
        let status = step.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "failed" && status != "rollback_failed" {
            return false;
        }
        let action = step.get("action").and_then(Value::as_str).unwrap_or("");
        if !matches!(action, "compose_up" | "compose_pull" | "app_start") {
            return false;
        }
        step.get("error")
            .and_then(Value::as_str)
            .is_some_and(|e| e.starts_with(zaobot_playbook::on_disk::REJECT_PREFIX))
    })?;
    let action = step
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let param = |key: &str| {
        params
            .get(key)
            .map(String::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("-")
            .to_string()
    };
    let dry = record.dry_run;
    Some(if action == "app_start" {
        let app = param("app");
        // 与动作一致：instance 留空时退回 app id。
        let instance = params
            .get("instance")
            .map(String::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| app.clone());
        format!(
            "playbook={} app={} instance={} dry={dry}",
            record.playbook_id, app, instance
        )
    } else {
        let project = param("project");
        let mut file = param("file");
        // `compose_apply` 的 pull/up 没有 params.file（路径由 zaobot.compose_root
        // 拼出）；审计仍给出完整文件，而不是 `-`。
        if file == "-"
            && project != "-"
            && let Some(root) = state
                .engine
                .zaobot_value("compose_root")
                .filter(|r| !r.trim().is_empty())
        {
            file = format!("{root}/{project}/compose.yaml");
        }
        format!(
            "playbook={} project={} file={} dry={dry}",
            record.playbook_id, project, file
        )
    })
}

fn append_task_failure(state: &AppState, run_id: &str) -> String {
    serde_json::to_string(&append_task_failure_value(state, run_id)).unwrap_or_else(|_| "[]".into())
}

fn append_task_failure_value(state: &AppState, run_id: &str) -> Value {
    let current = state
        .db
        .get_run(run_id)
        .ok()
        .flatten()
        .map(|r| r.report)
        .unwrap_or_default();
    let mut report: Vec<Value> = serde_json::from_str(&current).unwrap_or_default();
    report.push(json!({
        "id": "-",
        "name": "执行任务",
        "status": "failed",
        "deferred": false,
        "error": "执行任务异常退出",
    }));
    Value::Array(report)
}

/// `image_remove` 的清理目标：删除前把参数解析成镜像 ID。
///
/// 参数可以是引用（`nginx:1.27`）、digest 或 ID。引用只能通过当前的
/// `docker image ls` 对应到 ID；直接给的 ID 无论镜像是否还在清单里都原样
/// 保留一份（镜像已 dangling/查不到时也能清掉旧备注）。
async fn image_note_targets(state: &AppState, target: Option<&str>) -> Vec<String> {
    let Some(target) = target.map(str::trim).filter(|t| !t.is_empty()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(client) = state.docker.get(state.runner.clone()).await {
        match client.list_images().await {
            Ok(images) => {
                for image in images {
                    if crate::routes_containers::container_uses_image(target, &image) {
                        out.push(image.id.clone());
                    }
                }
            }
            Err(err) => tracing::warn!(error = %err, "解析镜像备注清理目标失败，继续执行删除"),
        }
    }
    if let Ok(id) = ImageId::parse(target) {
        out.push(crate::routes_containers::canonical_image_id(id.as_str()));
    }
    out.sort();
    out.dedup();
    out
}

/// 应用商店动作成功之后的 DB 登记与专用审计（B-05 / ADR-025 §1.4）。
///
/// 动作层（`app_deploy` / `app_destroy`）只碰文件系统与 docker，不持有
/// `Db`；实例登记因此放在这里。参数已经过动作的 manifest 校验与安全
/// 检查，这里只做确定性重算（实例名、端口、目录），不改变执行结果。
///
/// 三个动作各一条审计：`app_deploy`（安装/重新部署）、`app_destroy`
/// （停止并移除，保留数据）、`app_purge`（彻底删除）。detail 只含
/// app / instance / ports / mode / purge，**不含任何参数值**。
fn sync_app_after_run(
    state: &AppState,
    pb: &Playbook,
    params: &BTreeMap<String, String>,
    username: &str,
    ip: &str,
) {
    match pb.id.as_str() {
        "app_deploy" => sync_app_deployed(state, params, username, ip),
        "app_destroy" => sync_app_destroyed(state, params, username, ip),
        _ => {}
    }
}

fn app_param<'a>(params: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

// ---------- 删除/卸载前的数据库绑定守卫（ADR-041 §2.3 / C41-02） ----------

/// 在剧本启动前做一次只读的绑定检查。不改剧本引擎、不写宿主数据库；
/// 命中时返回 409，查询失败返回 500（宁可拒绝也不绕过守卫）。
///
/// 只对三个会删用户/库/应用的动作生效；其余剧本完全不受影响。
fn binding_guard(
    state: &AppState,
    playbook_id: &str,
    params: &BTreeMap<String, String>,
) -> Result<(), Box<Response>> {
    match playbook_id {
        "app_destroy" => {
            // purge=false 只停容器、保留卷与目录，绑定仍然有效，不拦。
            if !guard_flag(params.get("purge")) {
                return Ok(());
            }
            let app = app_param(params, "app").unwrap_or("");
            let instance = app_param(params, "instance").unwrap_or(app);
            let source = format!("app:{instance}");
            let n = state
                .db
                .count_db_bindings_for_source(&source)
                .map_err(guard_internal)?;
            if n > 0 {
                return Err(guard_conflict(format!(
                    "该应用还有 {n} 个数据库绑定，请先在数据库页解除绑定，再彻底删除"
                )));
            }
        }
        "db_user_drop" => {
            let source = guard_source(state, params)?;
            let user = app_param(params, "user").unwrap_or("");
            let n = state
                .db
                .count_db_bindings_for_source_user(&source, user)
                .map_err(guard_internal)?;
            if n > 0 {
                return Err(guard_conflict(format!(
                    "该用户还有 {n} 个数据库绑定，请先在数据库页解除绑定或改密"
                )));
            }
        }
        "db_drop" => {
            let source = guard_source(state, params)?;
            let database = app_param(params, "database").unwrap_or("");
            let n = state
                .db
                .count_db_bindings_for_source_database(&source, database)
                .map_err(guard_internal)?;
            if n > 0 {
                return Err(guard_conflict(format!(
                    "该库仍有 {n} 个应用绑定，请先在数据库页解除绑定"
                )));
            }
        }
        _ => {}
    }
    Ok(())
}

/// 把 `db_drop` / `db_user_drop` 的 `engine` + `connection` 解析成来源 id。
/// 规则与 `/api/db/sources` 一致：本机 `local:<engine>`；Docker 受管连接
/// `app:<instance>`；手工连接 `conn:<id>`。连接不存在时不在这里报错——
/// 后续剧本会给出更具体的失败信息；按 `conn:<id>` 查绑定不会误放行。
fn guard_source(
    state: &AppState,
    params: &BTreeMap<String, String>,
) -> Result<String, Box<Response>> {
    let engine = app_param(params, "engine")
        .unwrap_or("mysql")
        .to_ascii_lowercase();
    let connection = app_param(params, "connection").unwrap_or("local");
    if connection == "local" {
        return Ok(format!("local:{engine}"));
    }
    match state.db.get_db_connection(connection) {
        Ok(Some(row)) if row.origin == "docker" => {
            Ok(crate::routes_dbadmin::docker_source_id(&row))
        }
        Ok(_) => Ok(format!("conn:{connection}")),
        Err(e) => Err(guard_internal(e)),
    }
}

fn guard_flag(value: Option<&String>) -> bool {
    matches!(
        value.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("true" | "1" | "yes" | "on")
    )
}

fn guard_conflict(message: impl Into<String>) -> Box<Response> {
    Box::new(
        (
            StatusCode::CONFLICT,
            Json(json!({ "error": message.into(), "kind": "conflict" })),
        )
            .into_response(),
    )
}

fn guard_internal(err: zaobot_core::CoreError) -> Box<Response> {
    tracing::error!(error = %err, "数据库绑定守卫查询失败");
    Box::new(
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "error": "服务器内部错误",
                "hint": "数据库绑定检查失败，已拒绝执行以免绕过守卫；详情见面板日志",
            })),
        )
            .into_response(),
    )
}

fn sync_app_deployed(
    state: &AppState,
    params: &BTreeMap<String, String>,
    username: &str,
    ip: &str,
) {
    let Some(app) = app_param(params, "app") else {
        return;
    };
    let Some(manifest) = app_catalog::get(app) else {
        tracing::warn!(app, "app_deploy 成功但 catalog 里没有该应用，跳过实例登记");
        return;
    };
    let instance = app_param(params, "instance").unwrap_or(app);
    if ProjectName::parse(instance).is_err() {
        tracing::warn!(instance, "app_deploy 的实例名不合法，跳过实例登记");
        return;
    }
    let mut provided =
        match app_params::parse_json(params.get("params").map(String::as_str).unwrap_or("{}")) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(app, error = %e, "app_deploy 的参数无法重算，跳过实例登记");
                return;
            }
        };
    // 与 app_deploy 动作保持一致：redeploy 允许口令留空，password 参数
    // 缺失/空白时从实例 .env 补旧值。只补 password；没有旧值就保持缺失，
    // 让下面的 resolve 以原有错误失败并 warn（不改变其他类型的语义）。
    if app_param(params, "mode").is_some_and(|m| m.eq_ignore_ascii_case("redeploy")) {
        let env_path = state.cfg.data_dir.join("apps").join(instance).join(".env");
        if let Ok(env_text) = std::fs::read_to_string(&env_path) {
            let existing = app_params::env_values(&env_text);
            for p in manifest
                .params
                .iter()
                .filter(|p| p.kind == AppParamType::Password)
            {
                let blank = provided.get(&p.key).is_none_or(|v| v.trim().is_empty());
                if blank {
                    match existing.get(&p.key).filter(|v| !v.is_empty()) {
                        Some(value) => {
                            provided.insert(p.key.clone(), value.clone());
                        }
                        None => {
                            provided.remove(&p.key);
                        }
                    }
                }
            }
        }
    }
    let values = match app_params::resolve(&manifest, &provided) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(app, error = %e, "app_deploy 的参数无法重算，跳过实例登记");
            return;
        }
    };
    let ports = app_params::ports_of(&manifest, &values).unwrap_or_default();
    let dir = state.cfg.data_dir.join("apps").join(instance);
    let dir = dir.to_string_lossy().into_owned();
    let created_at = state
        .db
        .get_app_instance(instance)
        .ok()
        .flatten()
        .map(|r| r.created_at)
        .unwrap_or_else(now_secs);
    let row = zaobot_core::AppInstanceRow {
        id: instance.to_string(),
        app_key: manifest.id.clone(),
        app_version: manifest.version.clone(),
        dir,
        ports_json: serde_json::to_string(&ports).unwrap_or_else(|_| "[]".into()),
        created_at,
        status: "running".into(),
    };
    if let Err(e) = state.db.upsert_app_instance(&row) {
        tracing::warn!(instance, error = %e, "应用实例登记失败");
    }
    // PostgreSQL 应用部署成功后同步一条受管数据库连接（ADR-041 §2.2）：
    // 现有 db_create / db_user_create / db_dump 剧本因此可以直接选到它。
    // Redis / MySQL Docker 应用不在本任务范围。
    if manifest.id == "postgres" {
        sync_managed_postgres_connection(state, instance, &values, &ports);
    }
    audit_app(
        state,
        username,
        ip,
        "app_deploy",
        &format!(
            "app={} instance={} mode={} ports={}",
            manifest.id,
            instance,
            app_param(params, "mode").unwrap_or("deploy"),
            ports_text(&ports)
        ),
    );
}

/// 把 PostgreSQL App Store 实例同步成受管连接 `app:<instance>`。
///
/// 名称/地址/凭据全部来自已解析的参数与 `.env` 对应值，**不重复询问用户**。
/// 口令用主密钥加密后写入 `password_enc`，绝不进日志或审计。redeploy 时
/// 更新端口/用户名/口令但保留旧的 `created_at`；缺少必需值时只 warn 跳过，
/// 不伪造连接，也不影响应用部署结果。
fn sync_managed_postgres_connection(
    state: &AppState,
    instance: &str,
    values: &BTreeMap<String, String>,
    ports: &[u16],
) {
    let Some(username) = values
        .get("POSTGRES_USER")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        tracing::warn!(
            instance,
            "PostgreSQL 实例缺少 POSTGRES_USER，跳过受管连接同步"
        );
        return;
    };
    let Some(password) = values
        .get("POSTGRES_PASSWORD")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
    else {
        tracing::warn!(
            instance,
            "PostgreSQL 实例缺少 POSTGRES_PASSWORD，跳过受管连接同步"
        );
        return;
    };
    let Some(port) = ports.first().copied() else {
        tracing::warn!(instance, "PostgreSQL 实例没有可用端口，跳过受管连接同步");
        return;
    };
    let password_enc = match state.key.encrypt_str(password) {
        Ok(enc) => Some(hex::encode(enc)),
        Err(e) => {
            // 错误里只有加密实现的信息，不含明文。
            tracing::warn!(instance, error = %e, "受管数据库连接口令加密失败");
            return;
        }
    };

    let id = format!("app:{instance}");
    let created_at = state
        .db
        .get_db_connection(&id)
        .ok()
        .flatten()
        .map(|r| r.created_at)
        .unwrap_or_else(now_secs);
    let row = zaobot_core::db::DbConnectionRow {
        id,
        engine: "postgres".into(),
        name: format!("PostgreSQL · {instance}"),
        socket: None,
        host: "127.0.0.1".into(),
        port: i64::from(port),
        username: username.to_string(),
        password_enc,
        created_at,
        origin: "docker".into(),
        app_instance: Some(instance.to_string()),
    };
    if let Err(e) = state.db.upsert_db_connection(&row) {
        tracing::warn!(instance, error = %e, "受管数据库连接同步失败");
    }
}

fn sync_app_destroyed(
    state: &AppState,
    params: &BTreeMap<String, String>,
    username: &str,
    ip: &str,
) {
    let Some(app) = app_param(params, "app") else {
        return;
    };
    let instance = app_param(params, "instance").unwrap_or(app);
    let purge = matches!(
        app_param(params, "purge")
            .unwrap_or("false")
            .to_ascii_lowercase()
            .as_str(),
        "true" | "1" | "yes" | "on"
    );
    let existing = state.db.get_app_instance(instance).ok().flatten();
    let ports: Vec<u16> = existing
        .as_ref()
        .and_then(|r| serde_json::from_str(&r.ports_json).ok())
        .unwrap_or_default();
    if purge {
        // 彻底删除 PostgreSQL 应用时清掉受管连接，避免留下死连接；只删
        // `origin=docker` 的行，手工连接不因 id 撞车被误删。C41-02 会在
        // 动作执行前用 db_bindings 拦截仍有引用的来源。
        if app.eq_ignore_ascii_case("postgres") {
            let id = format!("app:{instance}");
            match state.db.get_db_connection(&id) {
                Ok(Some(row)) if row.origin == "docker" => {
                    if let Err(e) = state.db.delete_db_connection(&id) {
                        tracing::warn!(instance, error = %e, "删除受管数据库连接失败");
                    }
                }
                Ok(_) => {}
                Err(e) => tracing::warn!(instance, error = %e, "读取受管数据库连接失败"),
            }
        }
        if let Err(e) = state.db.delete_app_instance(instance) {
            tracing::warn!(instance, error = %e, "删除应用实例登记失败");
        }
        audit_app(
            state,
            username,
            ip,
            "app_purge",
            &format!(
                "app={app} instance={instance} purge=true ports={}",
                ports_text(&ports)
            ),
        );
    } else {
        if let Err(e) = state.db.set_app_instance_status(instance, "stopped") {
            tracing::warn!(instance, error = %e, "更新应用实例状态失败");
        }
        audit_app(
            state,
            username,
            ip,
            "app_destroy",
            &format!(
                "app={app} instance={instance} purge=false ports={}",
                ports_text(&ports)
            ),
        );
    }
}

fn ports_text(ports: &[u16]) -> String {
    ports
        .iter()
        .map(|p| p.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn audit_app(state: &AppState, username: &str, ip: &str, action: &str, detail: &str) {
    if let Err(e) = state
        .db
        .audit(None, Some(username), Some(ip), action, Some(detail))
    {
        tracing::warn!(action, error = %e, "应用商店审计写入失败");
    }
}

/// 任务 panic 的兜底：记录必须变成 failed，不能停在 running。
async fn fail_unexpected(
    state: &AppState,
    run_id: &str,
    live: &RunLive,
    fallback: RunRecord,
) -> RunRecord {
    let report = append_task_failure(state, run_id);
    let _ = state.db.finish_run(run_id, "failed", &report);
    let record = state.db.get_run(run_id).ok().flatten().unwrap_or(fallback);
    live.emit(json!({ "type": "finished", "run": run_view(&record) }));
    live.finish();
    record
}

/// 等执行结束。任务 panic 时返回 500，并把记录标成 failed——不能停在 running。
pub(crate) async fn await_done(state: &AppState, started: Started) -> ApiResult<RunRecord> {
    let Started { record, done } = started;
    match done.await {
        Ok(rec) => Ok(rec),
        Err(e) => {
            tracing::error!(run_id = %record.id, error = %e, "执行任务异常退出");
            let report = append_task_failure(state, &record.id);
            state.db.finish_run(&record.id, "failed", &report)?;
            // 同步路径拿不到 finished 事件会让人以为还活着；顺手收尾 hub。
            if let Some(live) = state.hub.get(&record.id) {
                if let Some(rec) = state.db.get_run(&record.id).ok().flatten() {
                    live.emit(json!({ "type": "finished", "run": run_view(&rec) }));
                }
                live.finish();
            }
            Err(ApiError::Internal("执行任务异常退出".into()))
        }
    }
}

struct DbObserver {
    live: Arc<RunLive>,
    db: zaobot_core::Db,
    run_id: String,
    reports: Mutex<Vec<Value>>,
    /// 与引擎内部、审计用的是同一个 Redactor。引擎已在事件离开前清洗过，
    /// 这里再洗一遍是防御纵深：观察者写库与推流共用一份干净的报告。
    redactor: Redactor,
}

impl DbObserver {
    /// 旧入口：只有值列表（测试与外部调用）。保留它避免调用方各写一份清洗。
    #[cfg(test)]
    fn new(live: Arc<RunLive>, db: zaobot_core::Db, run_id: String, secrets: Vec<String>) -> Self {
        Self::with_redactor(live, db, run_id, Redactor::from_values(secrets))
    }

    fn with_redactor(
        live: Arc<RunLive>,
        db: zaobot_core::Db,
        run_id: String,
        redactor: Redactor,
    ) -> Self {
        Self {
            live,
            db,
            run_id,
            reports: Mutex::new(Vec::new()),
            redactor,
        }
    }

    /// 把目前已完成的步骤写回库。写库失败只 warn——执行本身比进度重要。
    fn record(&self, report: Value) {
        let snapshot = {
            let mut g = self.reports.lock().unwrap_or_else(|e| e.into_inner());
            g.push(report);
            serde_json::to_string(&*g).unwrap_or_else(|_| "[]".into())
        };
        if let Err(e) = self.db.update_run_report(&self.run_id, &snapshot) {
            tracing::warn!(run_id = %self.run_id, error = %e, "进度写库失败");
        }
    }
}

impl RunObserver for DbObserver {
    fn on_event(&self, ev: RunEvent) {
        let data = match ev {
            RunEvent::Started { steps } => {
                let mut value = serde_json::to_value(steps).unwrap_or(Value::Null);
                self.redactor.redact_json(&mut value);
                json!({
                    "type": "started",
                    "run_id": self.run_id,
                    "steps": value,
                })
            }
            RunEvent::StepStarted { index } => {
                json!({ "type": "step_started", "index": index })
            }
            RunEvent::StepFinished { index, report } => {
                let mut report = serde_json::to_value(report).unwrap_or(Value::Null);
                self.redactor.redact_json(&mut report);
                self.record(report.clone());
                json!({ "type": "step_finished", "index": index, "report": report })
            }
            RunEvent::RollbackFinished { report } => {
                let mut report = serde_json::to_value(report).unwrap_or(Value::Null);
                self.redactor.redact_json(&mut report);
                self.record(report.clone());
                json!({ "type": "rollback_finished", "report": report })
            }
        };
        self.live.emit(data);
    }
}

fn sse_event(v: Value) -> Event {
    Event::default().event("run").data(v.to_string())
}

pub async fn runs(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Query(q): Query<RunsQuery>,
) -> ApiResult<impl IntoResponse> {
    let limit = q.limit.unwrap_or(20).clamp(1, 200);
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
    }
    // Ownership is filtered before the response limit so another user's rows
    // cannot crowd out the caller's history. Query without a response cap,
    // then apply the existing limit after fail-closed ownership checks.
    let rows = if let Some(bot_id) = q.bot_id.as_deref() {
        state
            .db
            .list_runs_for_bot(u32::MAX, q.playbook_id.as_deref(), bot_id)?
    } else if q.active.as_deref() == Some("1") {
        state.db.list_active_runs()?
    } else if q.attention.as_deref() == Some("1") {
        state.db.list_runs_needing_attention(u32::MAX)?
    } else {
        state
            .db
            .list_runs_filtered(u32::MAX, q.playbook_id.as_deref())?
    };
    let items: Vec<RunView> = rows
        .iter()
        .filter(|run| owned_run(&state, who.user_id, &who.username, run).is_ok())
        .take(limit as usize)
        .map(run_view)
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn run_detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<RunsQuery>,
) -> ApiResult<impl IntoResponse> {
    let r = state
        .db
        .get_run(&id)?
        .ok_or_else(|| ApiError::NotFound("该执行记录".into()))?;
    owned_run(&state, who.user_id, &who.username, &r)?;
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
        if r.bot_id.as_deref() != Some(bot_id) {
            return Err(ApiError::NotFound("该执行记录".into()));
        }
    }
    Ok(Json(json!({ "run": run_view(&r) })))
}

/// 运行进度事件流。
///
/// 运行中（hub 里有未结束条目）→ 先重放历史再跟随，收到 `finished` 结束；
/// 已结束 → 从库里读一条 `snapshot` 后结束（即使 hub 里还留着条目）；
/// 库里也没有 → 404。
pub async fn run_events(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    // Check ownership before touching the live hub: its replay history is just
    // as sensitive as the persisted snapshot.
    let rec = state
        .db
        .get_run(&id)?
        .ok_or_else(|| ApiError::NotFound("该执行记录".into()))?;
    owned_run(&state, who.user_id, &who.username, &rec)?;
    let stream: futures_util::stream::BoxStream<'static, Result<Event, Infallible>> =
        if let Some(live) = state.hub.get(&id).filter(|l| !l.is_done()) {
            let (history, rx) = live.subscribe();
            let sse_id = id.clone();
            futures_util::stream::unfold(
                (history.into_iter(), rx, false),
                move |(mut hist, mut rx, stopped)| {
                    let run_id = sse_id.clone();
                    async move {
                        if stopped {
                            return None;
                        }
                        // 先重放订阅前的历史。
                        if let Some(v) = hist.next() {
                            let stop = v.get("type").and_then(Value::as_str) == Some("finished");
                            return Some((Ok(sse_event(v)), (hist, rx, stop)));
                        }
                        match rx.recv().await {
                            Ok(v) => {
                                let stop =
                                    v.get("type").and_then(Value::as_str) == Some("finished");
                                Some((Ok(sse_event(v)), (hist, rx, stop)))
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                                // 客户端跟不上：发一条 resync 后结束，重连即可重新重放。
                                tracing::warn!(
                                    run_id = %run_id,
                                    skipped = n,
                                    "事件订阅落后，要求客户端重连"
                                );
                                Some((Ok(sse_event(json!({ "type": "resync" }))), (hist, rx, true)))
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => None,
                        }
                    }
                },
            )
            .boxed()
        } else {
            futures_util::stream::once(async move {
                Ok(sse_event(
                    json!({ "type": "snapshot", "run": run_view(&rec) }),
                ))
            })
            .boxed()
        };

    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response())
}

/// 中止一次运行。`queued` 直接取消；`running` 让当前步骤失败并照常回滚。
pub async fn cancel_run(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let rec = state
        .db
        .get_run(&id)?
        .ok_or_else(|| ApiError::NotFound("该执行记录".into()))?;
    owned_run(&state, who.user_id, &who.username, &rec)?;
    let Some(live) = state.hub.get(&id) else {
        return Err(ApiError::BadRequest("这次执行已经结束，无法中止".into()));
    };
    if live.is_done() {
        return Err(ApiError::BadRequest("这次执行已经结束，无法中止".into()));
    }
    if rec.dry_run {
        return Err(ApiError::BadRequest(
            "预演不会真正改动系统，不需要中止".into(),
        ));
    }

    live.cancel_token().cancel();
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "run_cancelled",
        Some(&id),
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// 把一条 interrupted / failed / cancelled 记录标记为「已检查」。
pub async fn ack_run(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let rec = state
        .db
        .get_run(&id)?
        .ok_or_else(|| ApiError::NotFound("该执行记录".into()))?;
    owned_run(&state, who.user_id, &who.username, &rec)?;
    if !state.db.ack_run(&id)? {
        return Err(ApiError::BadRequest(
            "这条记录不需要确认，或已经确认过了".into(),
        ));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "run_acked",
        Some(&id),
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// 导入自定义剧本。id 与内置冲突直接拒——内置剧本必须保持只读，
/// 否则「升级后行为变了」这种事故查都没法查。
pub async fn import(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ImportReq>,
) -> ApiResult<impl IntoResponse> {
    let pb = Playbook::from_yaml(&req.yaml).map_err(|e| ApiError::BadRequest(e.to_string()))?;

    if zaobot_playbook::builtin::is_builtin(&pb.id) {
        return Err(ApiError::BadRequest(format!(
            "`{}` 是内置剧本的 id，换一个（例如 {}_copy）",
            pb.id, pb.id
        )));
    }

    state.db.upsert_custom_playbook(&pb.id, &req.yaml)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "playbook_imported",
        Some(&pb.id),
    )?;

    Ok(Json(json!({ "ok": true, "id": pb.id, "name": pb.name })))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    if zaobot_playbook::builtin::is_builtin(&id) {
        return Err(ApiError::BadRequest("内置剧本不能删除".into()));
    }
    if !state.db.delete_custom_playbook(&id)? {
        return Err(ApiError::NotFound("该剧本".into()));
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "playbook_deleted",
        Some(&id),
    )?;
    Ok(Json(json!({ "ok": true })))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 剧本里第一个 `process_control` 步骤的 op。只用于审计 detail；
/// 动作层仍会校验 op 是 terminate/kill/renice。
fn process_action_op(pb: &Playbook) -> Option<&str> {
    pb.steps
        .iter()
        .find(|s| s.action == "process_control")
        .and_then(|s| s.args.get("op"))
        .map(String::as_str)
        .filter(|op| !op.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use zaobot_core::model::Identity;
    use zaobot_playbook::Playbook;
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::error::ToolResult;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    /// 慢步骤的来源：每次命令调用先睡一会儿再返回成功。
    /// 不碰真实命令，断线/中止这些时间窗才可控。
    struct SlowRunner {
        delay: Duration,
        calls: AtomicUsize,
    }

    impl SlowRunner {
        fn new(delay: Duration) -> Self {
            Self {
                delay,
                calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl CommandRunner for SlowRunner {
        async fn run(
            &self,
            _program: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> ToolResult<CmdOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(CmdOutput::ok("active\n"))
        }
    }

    const SLOW_PLAYBOOK: &str = r#"
id: slow_demo
name: 慢剧本
steps:
  - id: first
    action: service_status
    args: { unit: nginx.service }
  - id: second
    action: service_status
    args: { unit: nginx.service }
"#;

    /// 引擎换成慢执行器，且写入边界放行。
    /// 用只读的 `service_status` 当慢动作：`service_restart` 自 M22-02 起
    /// 需要再认证，不能再拿来当普通剧本的测试替身。
    fn slow_state(name: &str, delay: Duration) -> (AppState, Arc<SlowRunner>) {
        let mut st = state(name);
        let runner = Arc::new(SlowRunner::new(delay));
        let dyn_runner: Arc<dyn CommandRunner> = runner.clone();
        st.engine = Arc::new(Engine::new(dyn_runner));
        st.engine.set_ownership(Ownership::permissive());
        (st, runner)
    }

    fn insert_playbook(st: &AppState, id: &str, yaml: &str) {
        st.db.upsert_custom_playbook(id, yaml).unwrap();
    }

    /// 断线不砍执行：请求 future 被 hyper 丢弃后，执行必须照常跑完，
    /// 记录变成 `ok`、报告步骤齐全、不触发回滚。
    ///
    /// 改动前这是红的：`engine.run()` 就在请求 future 里，被 drop 时
    /// 引擎在两步之间消失，记录永远停在 `running`。
    #[tokio::test]
    async fn disconnect_does_not_abort_execution() {
        let (st, _runner) = slow_state("disconnect", Duration::from_millis(80));
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);

        let req = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("slow_demo".into()),
            Json(RunReq {
                params: BTreeMap::new(),
                dry_run: false,
                detach: false,
                password: None,
                confirm: None,
            }),
        );
        // 模拟浏览器关闭：请求 future 被直接丢弃。
        let dropped = tokio::time::timeout(Duration::from_millis(50), req).await;
        assert!(dropped.is_err(), "请求还没结束就应当被截断");

        // 给后台执行足够时间跑完两步（每步一次命令调用，各 80ms）。
        tokio::time::sleep(Duration::from_millis(800)).await;

        let rec = st
            .db
            .list_runs_filtered(10, Some("slow_demo"))
            .unwrap()
            .into_iter()
            .next()
            .expect("请求被丢弃不代表记录不存在");
        assert_eq!(
            rec.status, "ok",
            "断线把执行拦腰砍断了：记录停在 {}",
            rec.status
        );
        let report: Value = serde_json::from_str(&rec.report).unwrap();
        let steps = report.as_array().expect("报告应当是步骤数组");
        assert_eq!(steps.len(), 2, "两步都应当有报告：{report}");
        assert!(
            steps.iter().all(|s| s["status"] == "ok"),
            "步骤应当全部成功：{report}"
        );
        assert!(
            !rec.report.contains("undo_"),
            "成功的执行不应出现回滚记录：{report}"
        );
    }

    fn auth_for(user_id: i64, username: &str) -> AuthUser {
        AuthUser(Identity {
            user_id,
            username: username.into(),
            must_change_password: false,
        })
    }

    #[tokio::test]
    async fn bot_owner_isolation_covers_runs_list_detail_and_live_sse() {
        let st = state("run-owner-isolation");
        st.db.create_user("admin", "h", false).unwrap();
        st.db.create_user("other", "h", false).unwrap();
        let other = auth_for(2, "other");
        let mut foreign = run_record("r_foreign", "demo", 20);
        foreign.bot_id = Some(st.db.ensure_default_bot(1).unwrap().id);
        foreign.params = r#"{"token":"private-params"}"#.into();
        foreign.report = r#"[{"error":"private-report"}]"#.into();
        st.db.insert_run(&foreign).unwrap();
        let live = st.hub.register(&foreign.id);
        live.emit(json!({"type":"started","private":"live-event"}));
        live.finish();

        let response = runs(
            State(st.clone()),
            auth_for(2, "other"),
            Query(RunsQuery {
                bot_id: None,
                limit: None,
                playbook_id: None,
                active: None,
                attention: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(body_json(response).await["items"], json!([]));
        let err = run_detail(
            State(st.clone()),
            auth_for(2, "other"),
            Path(foreign.id.clone()),
            Query(RunsQuery {
                bot_id: None,
                limit: None,
                playbook_id: None,
                active: None,
                attention: None,
            }),
        )
        .await
        .err()
        .expect("other user's run must be hidden");
        assert!(matches!(err, ApiError::NotFound(_)));
        let err = run_events(
            State(st.clone()),
            auth_for(2, "other"),
            Path(foreign.id.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "live replay must not leak"
        );
        let err = run_detail(
            State(st),
            other,
            Path(foreign.id),
            Query(RunsQuery {
                bot_id: Some("bot_missing_scope".into()),
                limit: None,
                playbook_id: None,
                active: None,
                attention: None,
            }),
        )
        .await
        .err()
        .expect("invalid scope must not reveal the run");
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "invalid Bot scope must not reveal the run"
        );
    }

    #[tokio::test]
    async fn other_user_cannot_cancel_or_ack_owned_runs() {
        let st = state("run-mutation-owner");
        st.db.create_user("admin", "h", false).unwrap();
        st.db.create_user("other", "h", false).unwrap();
        let mut foreign = run_record("r_foreign_mutation", "demo", 20);
        foreign.status = "running".into();
        foreign.bot_id = Some(st.db.ensure_default_bot(1).unwrap().id);
        st.db.insert_run(&foreign).unwrap();
        let live = st.hub.register(&foreign.id);
        let err = cancel_run(
            State(st.clone()),
            auth_for(2, "other"),
            ClientIp("127.0.0.1".into()),
            Path(foreign.id.clone()),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, ApiError::NotFound(_)));
        assert!(
            !live.cancel_token().is_cancelled(),
            "foreign cancellation must not cancel the run"
        );
        assert!(st.db.recent_audit(20).unwrap().is_empty());

        st.db.finish_run(&foreign.id, "failed", "[]").unwrap();
        let err = ack_run(
            State(st.clone()),
            auth_for(2, "other"),
            ClientIp("127.0.0.1".into()),
            Path(foreign.id.clone()),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, ApiError::NotFound(_)));
        assert_eq!(st.db.get_run(&foreign.id).unwrap().unwrap().acked_at, None);
        assert!(st.db.recent_audit(20).unwrap().is_empty());
        let _ = st.db.ack_run(&foreign.id).unwrap();
        assert!(
            st.db
                .get_run(&foreign.id)
                .unwrap()
                .unwrap()
                .acked_at
                .is_some()
        );
    }

    #[tokio::test]
    async fn unowned_null_run_requires_matching_creator() {
        let st = state("run-unowned-owner");
        st.db.create_user("admin", "h", false).unwrap();
        st.db.create_user("other", "h", false).unwrap();
        let mut unowned = run_record("r_unowned", "demo", 20);
        unowned.username = "admin".into();
        st.db.insert_run(&unowned).unwrap();
        assert!(
            run_detail(
                State(st.clone()),
                auth(),
                Path(unowned.id.clone()),
                Query(RunsQuery {
                    bot_id: None,
                    limit: None,
                    playbook_id: None,
                    active: None,
                    attention: None,
                })
            )
            .await
            .is_ok()
        );
        let err = run_detail(
            State(st.clone()),
            auth_for(2, "other"),
            Path(unowned.id.clone()),
            Query(RunsQuery {
                bot_id: None,
                limit: None,
                playbook_id: None,
                active: None,
                attention: None,
            }),
        )
        .await
        .err()
        .expect("other user's run must be hidden");
        assert!(matches!(err, ApiError::NotFound(_)));
        let mut system = run_record("r_system", "demo", 21);
        system.username = "system".into();
        st.db.insert_run(&system).unwrap();
        let err = run_detail(
            State(st),
            auth(),
            Path(system.id),
            Query(RunsQuery {
                bot_id: None,
                limit: None,
                playbook_id: None,
                active: None,
                attention: None,
            }),
        )
        .await
        .err()
        .expect("other user's run must be hidden");
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn ordinary_secret_shaped_params_are_clean_in_run_bytes_http_and_sse() {
        let st = state_with_engine("run-secret-shapes", Arc::new(MockRunner::new()));
        insert_playbook(
            &st,
            "shape_demo",
            "id: shape_demo\nname: Shapes\nparams:\n  - name: keep\n    kind: string\nsteps:\n  - id: look\n    action: dir_stat\n    args: { path: /tmp }\n",
        );
        let canaries = [
            "zb_RUN_CANARY",
            "sk-run-canary",
            "ghp_run_canary",
            "AKIARUNCANARY",
            "-----BEGIN PRIVATE KEY-----\nABC\n-----END PRIVATE KEY-----",
        ];
        for canary in &canaries {
            let resp = run(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("shape_demo".into()),
                Json(RunReq {
                    params: BTreeMap::from([("keep".to_string(), (*canary).into())]),
                    dry_run: true,
                    detach: false,
                    password: None,
                    confirm: None,
                }),
            )
            .await
            .unwrap()
            .into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            let body = String::from_utf8_lossy(&bytes);
            assert!(!body.contains(canary), "HTTP leaked {canary}");
            let runs = st.db.list_runs_filtered(1, Some("shape_demo")).unwrap();
            assert!(
                !runs[0].params.contains(canary),
                "run table leaked {canary}"
            );
            assert!(
                !runs[0].report.contains(canary),
                "run report leaked {canary}"
            );
            let audit = st.db.recent_audit(20).unwrap();
            assert!(
                !audit
                    .iter()
                    .any(|a| a.detail.as_deref().is_some_and(|d| d.contains(canary))),
                "audit leaked {canary}: {audit:?}"
            );
            let resp = run_events(State(st.clone()), auth(), Path(runs[0].id.clone()))
                .await
                .unwrap()
                .into_response();
            let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap();
            assert!(
                !String::from_utf8_lossy(&bytes).contains(canary),
                "SSE leaked {canary}"
            );
        }
    }

    fn auth() -> AuthUser {
        auth_for(1, "admin")
    }

    /// C2b 测试用口令。只在测试进程内存里；不写日志/审计。
    const TEST_PASSWORD: &str = "ZaoBot-Test-12345";

    /// 给测试库建一个与 `auth()` 对应的管理员（Argon2 真校验）。
    fn seed_admin(st: &AppState) {
        if st.db.find_user("admin").unwrap().is_none() {
            let hash = zaobot_core::auth::hash_password(TEST_PASSWORD).unwrap();
            let id = st.db.create_user("admin", &hash, false).unwrap();
            assert_eq!(id, 1, "测试依赖 admin 的 user_id = 1");
        }
    }

    fn run_record(id: &str, playbook_id: &str, started_at: i64) -> RunRecord {
        RunRecord {
            id: id.into(),
            playbook_id: playbook_id.into(),
            playbook_name: playbook_id.into(),
            status: "ok".into(),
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

    async fn items(st: AppState, limit: Option<u32>, pid: Option<&str>) -> Vec<Value> {
        let resp = runs(
            State(st),
            auth(),
            Query(RunsQuery {
                bot_id: None,
                limit,
                playbook_id: pid.map(str::to_string),
                active: None,
                attention: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["items"].as_array().unwrap().clone()
    }

    async fn playbook_items(st: AppState) -> Vec<Value> {
        let resp = list(State(st), auth_for(1, "admin"))
            .await
            .unwrap()
            .into_response();
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        v["items"].as_array().unwrap().clone()
    }

    /// 每个剧本的 `last_run` 必须独立查询：热门剧本堆了 201 条记录后，
    /// 冷门剧本更早的那条仍要出现在列表里，而不是变成 null。
    #[tokio::test]
    async fn last_run_reaches_past_two_hundred_other_runs() {
        let st = state("playbooks-last-run");
        let books = zaobot_playbook::builtin::load().unwrap();
        let hot = books[0].id.clone();
        let cold = books[1].id.clone();

        // 201 条热门记录，最旧的一条（1000）也晚于冷门剧本的最近执行（10）。
        for i in 0..201 {
            st.db
                .insert_run(&run_record(&format!("hot{i}"), &hot, 1000 + i))
                .unwrap();
        }
        st.db
            .insert_run(&run_record("cold-latest", &cold, 10))
            .unwrap();
        st.db
            .insert_run(&run_record("cold-older", &cold, 5))
            .unwrap();

        let items = playbook_items(st).await;
        assert_eq!(items.len(), books.len(), "列表不能漏剧本");

        let by_id = |id: &str| items.iter().find(|i| i["id"] == id).unwrap().clone();

        let cold_item = by_id(&cold);
        assert_eq!(
            cold_item["last_run"]["id"], "cold-latest",
            "冷门剧本的 last_run 应命中它自己的最近一条，与热门剧本的记录数无关"
        );
        assert_eq!(cold_item["last_run"]["started_at"], 10);

        let hot_item = by_id(&hot);
        assert_eq!(hot_item["last_run"]["id"], "hot200");

        // 没跑过的剧本仍是 null，响应形状不变。
        let never = books
            .iter()
            .map(|b| b.id.as_str())
            .find(|id| *id != hot && *id != cold)
            .unwrap();
        assert!(by_id(never)["last_run"].is_null());
        for key in [
            "id",
            "name",
            "description",
            "category",
            "danger",
            "builtin",
            "step_count",
            "params",
            "last_run",
        ] {
            assert!(cold_item.get(key).is_some(), "响应缺字段 {key}");
        }
    }

    /// 与 core 里那条同构：筛选结果不能受「先取最近 N 条」影响。
    #[tokio::test]
    async fn playbook_filter_reaches_past_the_limit() {
        let st = state("runs-filter");
        for (i, id) in ["hot1", "hot2", "hot3"].iter().enumerate() {
            st.db
                .insert_run(&run_record(id, "hot", 100 + i as i64))
                .unwrap();
        }
        for (i, id) in ["cold1", "cold2"].iter().enumerate() {
            st.db
                .insert_run(&run_record(id, "cold", 10 + i as i64))
                .unwrap();
        }

        let all = items(st.clone(), Some(3), None).await;
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|r| r["playbook_id"] == "hot"));

        let cold = items(st, Some(3), Some("cold")).await;
        let ids: Vec<&str> = cold.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(
            ids,
            ["cold2", "cold1"],
            "?playbook_id= 应命中不在最近 3 条里的记录"
        );
        assert!(cold.iter().all(|r| r["playbook_id"] == "cold"));
    }

    /// 不带参数时行为与改前一致：跨剧本的最近 N 条。
    #[tokio::test]
    async fn without_filter_returns_recent_n_across_playbooks() {
        let st = state("runs-unfiltered");
        for i in 0..5 {
            let pid = if i % 2 == 0 { "a" } else { "b" };
            st.db
                .insert_run(&run_record(&format!("r{i}"), pid, 100 + i))
                .unwrap();
        }

        let list = items(st, Some(3), None).await;
        let ids: Vec<&str> = list.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["r4", "r3", "r2"], "应当是最近 3 条，不分剧本");

        // 响应形状不变：RunView 的键一个不少
        for key in [
            "id",
            "playbook_id",
            "playbook_name",
            "status",
            "dry_run",
            "trigger",
            "started_at",
            "finished_at",
            "username",
            "params",
            "report",
        ] {
            assert!(list[0].get(key).is_some(), "响应缺字段 {key}");
        }
    }

    #[test]
    fn builtin_loads_through_the_same_path_as_custom() {
        // 这条断言看起来没意义，直到有人把内置剧本改成运行时从磁盘读——
        // 那时候它会立刻失败，提醒「内置必须编进二进制」。
        let list = zaobot_playbook::builtin::load().unwrap();
        // 数量从 SOURCES 派生，不在测试里写死（M22-04 起）。
        assert_eq!(list.len(), zaobot_playbook::builtin::SOURCES.len());
        for pb in list {
            assert!(!pb.category.is_empty(), "{} 缺分类", pb.id);
        }
    }

    #[test]
    fn import_rejects_builtin_id() {
        let yaml = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../playbook/playbooks/backup_dir.yaml"
        ))
        .unwrap();
        let pb = Playbook::from_yaml(&yaml).unwrap();
        assert!(
            zaobot_playbook::builtin::is_builtin(&pb.id),
            "这套路径必须认得出内置 id"
        );
    }

    // ---------------- 异步执行：detach / 排队 / 中止 / 事件流 ----------------

    const ROLLBACK_PLAYBOOK: &str = r#"
id: cancel_demo
name: 可中止
steps:
  - id: first
    action: service_status
    args: { unit: nginx.service }
    rollback: { action: service_status, args: { unit: nginx.service } }
  - id: second
    action: service_status
    args: { unit: nginx.service }
  - id: third
    action: service_status
    args: { unit: nginx.service }
"#;

    fn run_req<'a>(pb: &'a Playbook) -> RunRequest<'a> {
        RunRequest {
            bot_id: None,
            pb,
            params: BTreeMap::new(),
            dry: false,
            username: "admin",
            ip: "127.0.0.1",
            trigger: "manual",
            reauth: ReauthProof::NotRequired,
        }
    }

    async fn body_json(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn wait_status(st: &AppState, pb: &str, want: &str, ms: u64) -> RunRecord {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            if let Some(r) = st
                .db
                .list_runs_filtered(1, Some(pb))
                .unwrap()
                .into_iter()
                .next()
                && r.status == want
            {
                return r;
            }
            if tokio::time::Instant::now() >= deadline {
                let got = st
                    .db
                    .list_runs_filtered(5, Some(pb))
                    .unwrap()
                    .into_iter()
                    .map(|r| (r.id, r.status))
                    .collect::<Vec<_>>();
                panic!("等 {want} 超时，当前记录：{got:?}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    async fn wait_calls(runner: &SlowRunner, n: usize, ms: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        while runner.calls.load(Ordering::SeqCst) < n {
            assert!(
                tokio::time::Instant::now() < deadline,
                "等命令调用超时（只到 {}）",
                runner.calls.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn sse_datas(body: &[u8]) -> Vec<Value> {
        String::from_utf8_lossy(body)
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .filter_map(|d| serde_json::from_str(d).ok())
            .collect()
    }

    /// detach: true → 202 + queued/running，执行随后跑完并落库为 ok。
    #[tokio::test]
    async fn detach_returns_202_and_run_finishes() {
        let (st, _runner) = slow_state("detach", Duration::from_millis(40));
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("slow_demo".into()),
            Json(RunReq {
                params: BTreeMap::new(),
                dry_run: false,
                detach: true,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let v = body_json(resp).await;
        let status = v["run"]["status"].as_str().unwrap();
        assert!(
            status == "queued" || status == "running",
            "detach 返回时不该已经结束：{status}"
        );

        let rec = wait_status(&st, "slow_demo", "ok", 3000).await;
        let steps: Value = serde_json::from_str(&rec.report).unwrap();
        assert_eq!(steps.as_array().unwrap().len(), 2);
    }

    /// detach: false 的响应形状与改动前一致：200 + run.status/report。
    #[tokio::test]
    async fn sync_response_keeps_old_shape() {
        let (st, _runner) = slow_state("sync-shape", Duration::from_millis(1));
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("slow_demo".into()),
            Json(RunReq {
                params: BTreeMap::new(),
                dry_run: false,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["run"]["status"], "ok");
        assert_eq!(v["run"]["report"].as_array().unwrap().len(), 2);
        for key in [
            "id",
            "playbook_id",
            "playbook_name",
            "status",
            "dry_run",
            "trigger",
            "started_at",
            "finished_at",
            "username",
            "params",
            "report",
            "acked_at",
        ] {
            assert!(v["run"].get(key).is_some(), "响应缺字段 {key}");
        }
    }

    /// 两个执行先后提交：第二个的 queued 事件 ahead=1，且第一个结束前不 running。
    #[tokio::test]
    async fn second_run_reports_one_ahead_and_waits() {
        let (st, _runner) = slow_state("queue", Duration::from_millis(60));
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);
        let pb = find_playbook(&st, "slow_demo").unwrap();

        let first = start_run(&st, run_req(&pb)).unwrap();
        wait_status(&st, "slow_demo", "running", 2000).await;

        let second = start_run(&st, run_req(&pb)).unwrap();
        let live = st.hub.get(&second.record.id).unwrap();
        let (history, _rx) = live.subscribe();
        let queued = history
            .iter()
            .find(|v| v["type"] == "queued")
            .expect("queued 事件应当同步落进 hub");
        assert_eq!(queued["ahead"], 1, "前面还有一个未结束的运行");

        tokio::time::sleep(Duration::from_millis(60)).await;
        let now = st.db.get_run(&second.record.id).unwrap().unwrap();
        assert_eq!(now.status, "queued", "第一个没结束，第二个必须排队");

        let a = first.done.await.unwrap();
        let b = second.done.await.unwrap();
        assert_eq!((a.status.as_str(), b.status.as_str()), ("ok", "ok"));
    }

    /// 排队中的被中止：从未进入 running，引擎一次都没被调用。
    #[tokio::test]
    async fn cancelled_while_queued_never_runs() {
        let (st, runner) = slow_state("cancel-queued", Duration::from_millis(20));
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);
        let pb = find_playbook(&st, "slow_demo").unwrap();

        // 人为占住执行锁，让运行停在 queued。
        let hold = st.run_gate.clone().lock_owned().await;
        let started = start_run(&st, run_req(&pb)).unwrap();
        st.hub
            .get(&started.record.id)
            .unwrap()
            .cancel_token()
            .cancel();

        let rec = tokio::time::timeout(Duration::from_secs(3), started.done)
            .await
            .unwrap()
            .unwrap();
        drop(hold);

        assert_eq!(rec.status, "cancelled");
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            0,
            "排队中被中止，引擎不该开始"
        );
        let steps: Value = serde_json::from_str(&rec.report).unwrap();
        assert_eq!(steps[0]["text"], "排队中被中止，没有开始执行");
    }

    /// 运行中的被中止：最终 cancelled，报告里有已完成步骤的回滚。
    #[tokio::test]
    async fn cancelled_while_running_rolls_back() {
        let (st, runner) = slow_state("cancel-running", Duration::from_millis(60));
        insert_playbook(&st, "cancel_demo", ROLLBACK_PLAYBOOK);
        let pb = find_playbook(&st, "cancel_demo").unwrap();

        let started = start_run(&st, run_req(&pb)).unwrap();
        // 第一步两次命令（约 120ms）完成后，第二步刚开始。
        wait_calls(&runner, 3, 3000).await;
        st.hub
            .get(&started.record.id)
            .unwrap()
            .cancel_token()
            .cancel();

        let rec = tokio::time::timeout(Duration::from_secs(5), started.done)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rec.status, "cancelled");
        let steps: Value = serde_json::from_str(&rec.report).unwrap();
        let arr = steps.as_array().unwrap();
        assert!(
            arr.iter().any(|s| s["status"] == "rolled_back"
                && s["id"].as_str().unwrap_or("").starts_with("undo_")),
            "中止必须走与失败相同的回滚路径：{steps}"
        );
    }

    /// 事件流：运行中订阅拿到重放 + 后续；结束后（hub 里没有）拿到 snapshot；不存在是 404。
    #[tokio::test]
    async fn event_stream_replays_then_snapshots() {
        let (st, _runner) = slow_state("events", Duration::from_millis(50));
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);
        let pb = find_playbook(&st, "slow_demo").unwrap();
        let started = start_run(&st, run_req(&pb)).unwrap();
        wait_status(&st, "slow_demo", "running", 2000).await;

        // 运行中：先重放 queued/started，再跟随到 finished。
        let resp = run_events(State(st.clone()), auth(), Path(started.record.id.clone()))
            .await
            .unwrap()
            .into_response();
        let bytes = tokio::time::timeout(
            Duration::from_secs(5),
            axum::body::to_bytes(resp.into_body(), usize::MAX),
        )
        .await
        .unwrap()
        .unwrap();
        let events = sse_datas(&bytes);
        assert_eq!(events[0]["type"], "queued", "晚到的订阅者也要看到开头");
        assert!(events.iter().any(|e| e["type"] == "started"));
        assert!(events.iter().any(|e| e["type"] == "step_started"));
        assert!(events.iter().any(|e| e["type"] == "step_finished"));
        assert_eq!(events.last().unwrap()["type"], "finished");
        assert_eq!(events.last().unwrap()["run"]["status"], "ok");

        // 确认执行任务已经收尾，再验证「结束后订阅」。
        let done = started.done.await.unwrap();
        assert_eq!(done.status, "ok");

        // 结束后再订阅 → 一条 snapshot（即使 hub 条目还会保留 10 分钟）。
        let resp = run_events(State(st.clone()), auth(), Path(started.record.id.clone()))
            .await
            .unwrap()
            .into_response();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let events = sse_datas(&bytes);
        assert_eq!(events.len(), 1, "结束后应当只发一条 snapshot：{events:?}");
        assert_eq!(events[0]["type"], "snapshot");
        assert_eq!(events[0]["run"]["id"], started.record.id);
        assert_eq!(events[0]["run"]["status"], "ok");

        // 库里也没有 → 404。
        let err = run_events(State(st), auth(), Path("nope".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "{err:?}");
    }

    /// 增量落库：第二步还在跑时，报告里已经有第一步。
    #[tokio::test]
    async fn report_is_written_step_by_step() {
        let (st, _runner) = slow_state("incremental", Duration::from_millis(60));
        insert_playbook(&st, "cancel_demo", ROLLBACK_PLAYBOOK);
        let pb = find_playbook(&st, "cancel_demo").unwrap();
        let started = start_run(&st, run_req(&pb)).unwrap();
        let run_id = started.record.id.clone();

        let deadline = tokio::time::Instant::now() + Duration::from_millis(3000);
        loop {
            let rec = st.db.get_run(&run_id).unwrap().unwrap();
            let report: Value = serde_json::from_str(&rec.report).unwrap_or(Value::Null);
            if report.as_array().is_some_and(|a| !a.is_empty()) {
                assert_eq!(rec.status, "running", "第一步完成时整体还在跑");
                assert_eq!(report[0]["id"], "first");
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "第一步的报告一直没落库"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        started.done.await.unwrap();
    }

    /// 批准提案 detach：提案的 run_id 立刻有值。
    #[tokio::test]
    async fn draft_approve_detach_attaches_run_immediately() {
        use crate::routes_draft::{ApproveReq, approve};
        use zaobot_core::model::DraftRecord;

        let (st, _runner) = slow_state("draft-detach", Duration::from_millis(40));
        st.db.create_user("admin", "h", false).unwrap();
        st.db.ensure_default_bot(1).unwrap();
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);
        st.db
            .insert_draft(&DraftRecord {
                id: "dr_async".into(),
                playbook_id: "slow_demo".into(),
                playbook_name: "慢剧本".into(),
                title: "测试".into(),
                reason: "测试".into(),
                params: "{}".into(),
                dry_report: "[]".into(),
                status: "draft".into(),
                created_by: "agent".into(),
                created_at: now_secs(),
                decided_at: None,
                decided_by: None,
                run_id: None,
                bot_id: Some(st.db.ensure_default_bot(1).unwrap().id),
            })
            .unwrap();

        let resp = approve(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("dr_async".into()),
            Json(ApproveReq {
                confirm: false,
                detach: true,
                password: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);

        let d = st.db.get_draft("dr_async").unwrap().unwrap();
        assert!(d.run_id.is_some(), "detach 时 run_id 必须立刻回填");
        let run_id = d.run_id.unwrap();
        let status = st.db.get_run(&run_id).unwrap().unwrap().status;
        assert!(
            status == "queued" || status == "running",
            "detach 返回时运行不该已经结束：{status}"
        );

        wait_status(&st, "slow_demo", "ok", 3000).await;
    }

    /// 执行任务 panic：记录变 failed，绝不停在 running。
    #[tokio::test]
    async fn panicking_execution_marks_the_record_failed() {
        struct PanicRunner;

        #[async_trait]
        impl CommandRunner for PanicRunner {
            async fn run(
                &self,
                _program: &str,
                _args: &[String],
                _timeout: Duration,
            ) -> ToolResult<CmdOutput> {
                panic!("模拟执行器崩溃");
            }
        }

        let mut st = state("panic");
        let r: Arc<dyn CommandRunner> = Arc::new(PanicRunner);
        st.engine = Arc::new(Engine::new(r));
        st.engine.set_ownership(Ownership::permissive());
        insert_playbook(&st, "slow_demo", SLOW_PLAYBOOK);
        let pb = find_playbook(&st, "slow_demo").unwrap();

        let started = start_run(&st, run_req(&pb)).unwrap();
        let rec = tokio::time::timeout(Duration::from_secs(5), await_done(&st, started))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(rec.status, "failed");
        assert!(
            rec.report.contains("执行任务异常退出"),
            "报告要写明原因：{}",
            rec.report
        );
    }

    // ---------------- B-03：sensitive 参数与镜像备注清理 ----------------

    const SECRET_SENTINEL: &str = "ZAOBOT-SECRET-SENTINEL-b03-123";

    const SECRET_PLAYBOOK: &str = r#"
id: secret_demo
name: 敏感参数演示
params:
  - name: secret
    kind: string
    sensitive: true
steps:
  - id: boom
    action: file_write
    args: { path: "{{ params.secret }}/x.conf", content: "x" }
"#;

    fn state_with_engine(name: &str, runner: Arc<dyn CommandRunner>) -> AppState {
        let mut st = state(name);
        st.runner = runner.clone();
        st.engine = Arc::new(Engine::new(runner));
        st.engine.set_ownership(Ownership::permissive());
        st
    }

    /// 敏感值会出现在失败报告里（父目录不存在，错误包含路径）。四个出口：
    /// `runs.params`、审计、执行报告、SSE（库内 snapshot 与实时事件）都必须
    /// 搜不到它；实时事件由下面单独的 DbObserver 用例钉住。
    #[tokio::test]
    async fn sensitive_value_is_redacted_in_params_audit_report_and_sse() {
        let st = state_with_engine("sensitive-redact", Arc::new(MockRunner::new()));
        insert_playbook(&st, "secret_demo", SECRET_PLAYBOOK);
        let secret = format!("/nonexistent-{SECRET_SENTINEL}");

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("secret_demo".into()),
            Json(RunReq {
                params: BTreeMap::from([("secret".to_string(), secret)]),
                dry_run: false,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);

        let rec = st
            .db
            .list_runs_filtered(1, Some("secret_demo"))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(rec.status, "failed", "用例前提：报告里确实有错误文本");
        assert!(
            !rec.params.contains(SECRET_SENTINEL),
            "params 泄露：{}",
            rec.params
        );
        assert!(rec.params.contains("<redacted>"), "{}", rec.params);
        assert!(
            !rec.report.contains(SECRET_SENTINEL),
            "报告泄露：{}",
            rec.report
        );

        let audit = st.db.recent_audit(20).unwrap();
        let run_audit = audit
            .iter()
            .find(|a| a.action == "playbook_run")
            .expect("必须写执行审计");
        let detail = run_audit.detail.clone().unwrap_or_default();
        assert!(!detail.contains(SECRET_SENTINEL), "审计泄露：{detail}");
        assert!(detail.contains("<redacted>"), "{detail}");

        // SSE 重放：结束后订阅走库内 snapshot，params/report 都从库里读。
        let resp = run_events(State(st), auth(), Path(rec.id.clone()))
            .await
            .unwrap()
            .into_response();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&bytes);
        assert!(!body.contains(SECRET_SENTINEL), "SSE snapshot 泄露：{body}");
        assert!(body.contains("<redacted>"), "{body}");
    }

    /// DbObserver 的实时事件（SSE 的另一个来源）在 emit 前清洗。
    #[tokio::test]
    async fn db_observer_redacts_live_sse_events_and_progress() {
        let st = state("sensitive-live");
        let live = st.hub.register("r_live_sensitive");
        let (history, mut rx) = live.subscribe();
        assert!(history.is_empty());
        let observer = DbObserver::new(
            live.clone(),
            st.db.clone(),
            "r_live_sensitive".into(),
            vec![SECRET_SENTINEL.to_string()],
        );
        observer.on_event(RunEvent::StepFinished {
            index: 0,
            report: zaobot_playbook::StepReport {
                id: "boom".into(),
                name: "boom".into(),
                action: "file_write".into(),
                status: "failed".into(),
                duration_ms: 1,
                text: format!("leak {SECRET_SENTINEL}"),
                deferred: false,
                error: Some(format!("path /x/{SECRET_SENTINEL}/y")),
                plan: vec![],
            },
        });
        let event = rx.try_recv().expect("事件必须已经进入 hub");
        assert!(
            !event.to_string().contains(SECRET_SENTINEL),
            "实时 SSE 泄露：{event}"
        );
        assert!(event.to_string().contains("<redacted>"), "{event}");
        live.finish();
    }

    #[tokio::test]
    async fn successful_image_remove_clears_the_note_by_reference() {
        const IMAGE_ID: &str =
            "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let image = json!({
            "ID": IMAGE_ID,
            "Repository": "nginx",
            "Tag": "1.27",
            "Size": "187MB",
        })
        .to_string();
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.1.1, build abc\n"),
                )
                .stub_args(
                    "docker",
                    &["image", "ls"],
                    CmdOutput::ok(format!("{image}\n")),
                )
                .stub_args(
                    "docker",
                    &["image", "rm"],
                    CmdOutput::ok("Untagged: nginx:1.27\nDeleted: sha256:abc\n"),
                ),
        );
        let st = state_with_engine("image-note-cleanup", mock);
        seed_admin(&st);
        st.db
            .upsert_image_note(IMAGE_ID, "删除前的备注", true)
            .unwrap();

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("image_remove".into()),
            Json(RunReq {
                params: BTreeMap::from([
                    ("image".to_string(), "nginx:1.27".to_string()),
                    ("force".to_string(), "false".to_string()),
                ]),
                dry_run: false,
                detach: false,
                // image_remove 是 confirm_only：不再要当前密码，但必须键入镜像引用。
                password: None,
                confirm: Some("nginx:1.27".into()),
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let rec = st
            .db
            .list_runs_filtered(1, Some("image_remove"))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(rec.status, "ok", "{}", rec.report);
        assert!(
            st.db.get_image_note(IMAGE_ID).unwrap().is_none(),
            "镜像删除成功后备注必须清掉（引用 → ID 在删除前解析）"
        );
    }

    #[tokio::test]
    async fn docker_create_playbooks_run_without_password_and_use_exact_argv() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["network"], CmdOutput::ok("net-id\n"))
                .stub_args("docker", &["volume"], CmdOutput::ok("appdata\n")),
        );
        let st = state_with_engine("docker-create-playbooks", mock.clone());

        for (id, name) in [("network_create", "frontend"), ("volume_create", "appdata")] {
            let resp = run(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path(id.into()),
                Json(RunReq {
                    params: BTreeMap::from([("name".to_string(), name.to_string())]),
                    dry_run: false,
                    detach: false,
                    // 低风险创建：不给当前密码也必须能跑。
                    password: None,
                    confirm: None,
                }),
            )
            .await
            .unwrap()
            .into_response();
            assert_eq!(resp.status(), StatusCode::OK, "{id}");
            let rec = st
                .db
                .list_runs_filtered(1, Some(id))
                .unwrap()
                .into_iter()
                .next()
                .unwrap();
            assert_eq!(rec.status, "ok", "{id}：{}", rec.report);
        }

        let docker_calls: Vec<String> = mock
            .calls()
            .into_iter()
            .filter(|c| c.starts_with("docker "))
            .collect();
        assert_eq!(
            docker_calls,
            vec![
                "docker network create --driver bridge frontend",
                "docker volume create appdata",
            ],
            "创建动作必须是固定 argv"
        );
        let audit = st.db.recent_audit(20).unwrap();
        assert!(
            audit.iter().all(|a| a.action != "reauth_failed"),
            "低风险创建不该触发密码校验"
        );
    }

    // ---------------- B-05：应用实例登记与审计 ----------------

    const APP_SECRET: &str = "Super-Secret-12345";

    fn app_deploy_params(instance: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("app".to_string(), "redis".to_string()),
            ("instance".to_string(), instance.to_string()),
            (
                "params".to_string(),
                format!(r#"{{"PORT":"6390","REDIS_PASSWORD":"{APP_SECRET}"}}"#),
            ),
            ("mode".to_string(), "deploy".to_string()),
        ])
    }

    const PG_SECRET: &str = "Postgres-Secret-42";

    fn postgres_deploy_params(
        instance: &str,
        port: &str,
        password: &str,
        mode: &str,
    ) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("app".to_string(), "postgres".to_string()),
            ("instance".to_string(), instance.to_string()),
            (
                "params".to_string(),
                format!(
                    r#"{{"PORT":"{port}","POSTGRES_PASSWORD":"{password}","POSTGRES_DB":"app","POSTGRES_USER":"zaobot"}}"#
                ),
            ),
            ("mode".to_string(), mode.to_string()),
        ])
    }

    fn decrypt_password(st: &AppState, enc: &str) -> String {
        let blob = hex::decode(enc).unwrap();
        st.key.decrypt_str(&blob).unwrap()
    }

    #[test]
    fn postgres_deploy_syncs_managed_connection_with_encrypted_password() {
        let st = state("pg-sync-deploy");
        let pb = zaobot_playbook::builtin::get("app_deploy").unwrap();
        sync_app_after_run(
            &st,
            &pb,
            &postgres_deploy_params("pg-app", "55432", PG_SECRET, "deploy"),
            "admin",
            "127.0.0.1",
        );

        let row = st.db.get_db_connection("app:pg-app").unwrap().unwrap();
        assert_eq!(row.engine, "postgres");
        assert_eq!(row.name, "PostgreSQL · pg-app");
        assert_eq!(row.host, "127.0.0.1");
        assert_eq!(row.port, 55432);
        assert_eq!(row.username, "zaobot");
        assert_eq!(row.socket, None);
        assert_eq!(row.origin, "docker");
        assert_eq!(row.app_instance.as_deref(), Some("pg-app"));
        assert!(row.created_at > 0);

        let enc = row.password_enc.expect("受管连接必须保存加密口令");
        assert_ne!(enc, PG_SECRET, "库里不能是明文");
        assert_eq!(decrypt_password(&st, &enc), PG_SECRET);

        let app = st.db.get_app_instance("pg-app").unwrap().unwrap();
        assert_eq!(app.app_key, "postgres");
        assert_eq!(app.ports_json, "[55432]");

        let audit = st.db.recent_audit(20).unwrap();
        assert!(
            audit
                .iter()
                .all(|a| !a.detail.as_deref().unwrap_or("").contains(PG_SECRET)),
            "审计不能出现口令"
        );
        let all = format!("{:?}", audit);
        assert!(!all.contains(&enc), "审计不能出现密文");
    }

    #[test]
    fn postgres_redeploy_updates_connection_and_keeps_created_at() {
        let st = state("pg-sync-redeploy");
        let pb = zaobot_playbook::builtin::get("app_deploy").unwrap();
        sync_app_after_run(
            &st,
            &pb,
            &postgres_deploy_params("pg-app", "55432", PG_SECRET, "deploy"),
            "admin",
            "127.0.0.1",
        );

        // 固定一个旧创建时间，验证 redeploy 不重置。upsert 的更新分支
        // 有意不写 created_at，所以这里先删再插，走插入分支。
        let mut existing = st.db.get_db_connection("app:pg-app").unwrap().unwrap();
        existing.created_at = 42;
        st.db.delete_db_connection("app:pg-app").unwrap();
        st.db.upsert_db_connection(&existing).unwrap();
        assert_eq!(
            st.db
                .get_db_connection("app:pg-app")
                .unwrap()
                .unwrap()
                .created_at,
            42
        );

        sync_app_after_run(
            &st,
            &pb,
            &postgres_deploy_params("pg-app", "55433", "Another-PG-Secret-7", "redeploy"),
            "admin",
            "127.0.0.1",
        );

        let rows = st
            .db
            .list_db_connections()
            .unwrap()
            .into_iter()
            .filter(|r| r.origin == "docker")
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), 1, "redeploy 不能产生第二条受管连接");
        let row = &rows[0];
        assert_eq!(row.port, 55433, "端口要随 redeploy 更新");
        assert_eq!(row.created_at, 42, "created_at 不重置");
        assert_eq!(
            decrypt_password(&st, row.password_enc.as_deref().unwrap()),
            "Another-PG-Secret-7"
        );
    }

    #[test]
    fn postgres_destroy_keeps_connection_unless_purged() {
        let st = state("pg-sync-destroy");
        let deploy = zaobot_playbook::builtin::get("app_deploy").unwrap();
        sync_app_after_run(
            &st,
            &deploy,
            &postgres_deploy_params("pg-app", "55432", PG_SECRET, "deploy"),
            "admin",
            "127.0.0.1",
        );
        let destroy = zaobot_playbook::builtin::get("app_destroy").unwrap();
        let stop_params = BTreeMap::from([
            ("app".to_string(), "postgres".to_string()),
            ("instance".to_string(), "pg-app".to_string()),
            ("purge".to_string(), "false".to_string()),
        ]);
        sync_app_after_run(&st, &destroy, &stop_params, "admin", "127.0.0.1");

        let app = st.db.get_app_instance("pg-app").unwrap().unwrap();
        assert_eq!(app.status, "stopped");
        assert!(
            st.db.get_db_connection("app:pg-app").unwrap().is_some(),
            "purge=false 保留受管连接"
        );

        let purge_params = BTreeMap::from([
            ("app".to_string(), "postgres".to_string()),
            ("instance".to_string(), "pg-app".to_string()),
            ("purge".to_string(), "true".to_string()),
        ]);
        sync_app_after_run(&st, &destroy, &purge_params, "admin", "127.0.0.1");
        assert!(st.db.get_app_instance("pg-app").unwrap().is_none());
        assert!(
            st.db.get_db_connection("app:pg-app").unwrap().is_none(),
            "purge=true 删除受管连接"
        );
    }

    #[test]
    fn successful_app_deploy_registers_the_instance_and_audits() {
        let st = state("app-sync-deploy");
        let pb = zaobot_playbook::builtin::get("app_deploy").unwrap();
        sync_app_after_run(
            &st,
            &pb,
            &app_deploy_params("zaobot-smoke-t"),
            "admin",
            "127.0.0.1",
        );

        let row = st.db.get_app_instance("zaobot-smoke-t").unwrap().unwrap();
        assert_eq!(row.app_key, "redis");
        assert_eq!(row.app_version, "8.12");
        assert_eq!(row.status, "running");
        assert_eq!(row.ports_json, "[6390]");
        assert!(row.dir.ends_with("/apps/zaobot-smoke-t"), "{}", row.dir);
        assert!(row.created_at > 0);

        let audit = st.db.recent_audit(20).unwrap();
        let entry = audit.iter().find(|a| a.action == "app_deploy").unwrap();
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("app=redis"), "{detail}");
        assert!(detail.contains("instance=zaobot-smoke-t"), "{detail}");
        assert!(detail.contains("ports=6390"), "{detail}");
        assert!(
            !detail.contains(APP_SECRET),
            "审计 detail 不能出现口令：{detail}"
        );
    }

    #[test]
    fn app_deploy_sync_is_idempotent_and_keeps_created_at() {
        let st = state("app-sync-idempotent");
        let pb = zaobot_playbook::builtin::get("app_deploy").unwrap();
        let params = app_deploy_params("redis");
        sync_app_after_run(&st, &pb, &params, "admin", "127.0.0.1");
        let first = st.db.get_app_instance("redis").unwrap().unwrap();

        let mut redeploy = params.clone();
        redeploy.insert("mode".to_string(), "redeploy".to_string());
        redeploy.insert(
            "params".to_string(),
            r#"{"PORT":"6391","REDIS_PASSWORD":"Another-Secret-123"}"#.to_string(),
        );
        sync_app_after_run(&st, &pb, &redeploy, "admin", "127.0.0.1");
        let rows = st.db.list_app_instances().unwrap();
        assert_eq!(rows.len(), 1, "redeploy 不能产生第二行");
        assert_eq!(rows[0].ports_json, "[6391]");
        assert_eq!(rows[0].created_at, first.created_at, "创建时间不重置");
        let audits = st.db.recent_audit(20).unwrap();
        assert_eq!(
            audits.iter().filter(|a| a.action == "app_deploy").count(),
            2,
            "每次成功的部署各一条审计"
        );
        assert!(
            audits
                .iter()
                .all(|a| !a.detail.as_deref().unwrap_or("").contains("Secret")),
            "审计里不能出现任何口令"
        );
    }

    #[test]
    fn redeploy_with_blank_password_reuses_env_and_refreshes_the_row() {
        let st = state("app-sync-redeploy-blank");
        let instance = "redeploy-blank";
        let dir = st.cfg.data_dir.join("apps").join(instance);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".env"),
            format!("PORT='6390'\nREDIS_PASSWORD='{APP_SECRET}'\n"),
        )
        .unwrap();

        // 旧行故意用旧版本/旧端口/stopped：redeploy 后必须全部刷新。
        st.db
            .upsert_app_instance(&zaobot_core::AppInstanceRow {
                id: instance.to_string(),
                app_key: "redis".to_string(),
                app_version: "1.0".to_string(),
                dir: dir.to_string_lossy().into_owned(),
                ports_json: "[6390]".to_string(),
                created_at: 42,
                status: "stopped".to_string(),
            })
            .unwrap();

        let pb = zaobot_playbook::builtin::get("app_deploy").unwrap();
        let params = BTreeMap::from([
            ("app".to_string(), "redis".to_string()),
            ("instance".to_string(), instance.to_string()),
            (
                "params".to_string(),
                r#"{"PORT":"6391","REDIS_PASSWORD":""}"#.to_string(),
            ),
            ("mode".to_string(), "redeploy".to_string()),
        ]);
        sync_app_after_run(&st, &pb, &params, "admin", "127.0.0.1");

        let row = st.db.get_app_instance(instance).unwrap().unwrap();
        assert_eq!(row.app_version, "8.12", "redeploy 必须刷新版本");
        assert_eq!(row.ports_json, "[6391]", "redeploy 必须刷新端口");
        assert_eq!(row.status, "running");
        assert_eq!(row.created_at, 42, "创建时间不重置");

        let audits = st.db.recent_audit(20).unwrap();
        let entry = audits
            .iter()
            .find(|a| a.action == "app_deploy")
            .expect("必须写 app_deploy 审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("mode=redeploy"), "{detail}");
        assert!(detail.contains("ports=6391"), "{detail}");
        assert!(!detail.contains(APP_SECRET), "审计不能出现旧口令：{detail}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_destroy_without_purge_marks_stopped() {
        let st = state("app-sync-stop");
        let deploy = zaobot_playbook::builtin::get("app_deploy").unwrap();
        sync_app_after_run(
            &st,
            &deploy,
            &app_deploy_params("zaobot-smoke-t"),
            "admin",
            "127.0.0.1",
        );

        let destroy = zaobot_playbook::builtin::get("app_destroy").unwrap();
        let params = BTreeMap::from([
            ("app".to_string(), "redis".to_string()),
            ("instance".to_string(), "zaobot-smoke-t".to_string()),
            ("purge".to_string(), "false".to_string()),
        ]);
        sync_app_after_run(&st, &destroy, &params, "admin", "127.0.0.1");

        let row = st.db.get_app_instance("zaobot-smoke-t").unwrap().unwrap();
        assert_eq!(row.status, "stopped");
        let audit = st.db.recent_audit(20).unwrap();
        assert!(audit.iter().any(|a| a.action == "app_destroy"));
        assert!(!audit.iter().any(|a| a.action == "app_purge"));
    }

    #[test]
    fn app_destroy_with_purge_removes_the_row() {
        let st = state("app-sync-purge");
        let deploy = zaobot_playbook::builtin::get("app_deploy").unwrap();
        sync_app_after_run(
            &st,
            &deploy,
            &app_deploy_params("zaobot-smoke-t"),
            "admin",
            "127.0.0.1",
        );

        let destroy = zaobot_playbook::builtin::get("app_destroy").unwrap();
        let params = BTreeMap::from([
            ("app".to_string(), "redis".to_string()),
            ("instance".to_string(), "zaobot-smoke-t".to_string()),
            ("purge".to_string(), "true".to_string()),
        ]);
        sync_app_after_run(&st, &destroy, &params, "admin", "127.0.0.1");

        assert!(st.db.get_app_instance("zaobot-smoke-t").unwrap().is_none());
        let audit = st.db.recent_audit(20).unwrap();
        let entry = audit.iter().find(|a| a.action == "app_purge").unwrap();
        assert!(entry.detail.as_deref().unwrap_or("").contains("purge=true"));
    }

    #[test]
    fn other_playbooks_do_not_touch_app_instances() {
        let st = state("app-sync-other");
        let pb = zaobot_playbook::builtin::get("backup_dir").unwrap();
        sync_app_after_run(&st, &pb, &BTreeMap::new(), "admin", "127.0.0.1");
        assert!(st.db.list_app_instances().unwrap().is_empty());
        assert!(st.db.recent_audit(10).unwrap().is_empty());
    }

    // ---------------- C41-02：数据库绑定守卫 ----------------

    fn insert_binding(
        st: &AppState,
        id: &str,
        source: &str,
        engine: &str,
        database: &str,
        username: &str,
    ) {
        st.db
            .insert_db_binding(&zaobot_core::db::DbBindingRow {
                id: id.into(),
                source_id: source.into(),
                engine: engine.into(),
                database: database.into(),
                username: username.into(),
                target_kind: "site".into(),
                target_id: "example.com".into(),
                note: None,
                created_at: 1,
                updated_at: 1,
            })
            .unwrap();
    }

    fn guard_status(
        st: &AppState,
        playbook: &str,
        params: &[(&str, &str)],
    ) -> Result<(), StatusCode> {
        let params = params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<BTreeMap<_, _>>();
        binding_guard(st, playbook, &params).map_err(|resp| resp.status())
    }

    #[test]
    fn app_destroy_purge_is_blocked_by_bindings_but_stop_is_not() {
        let st = state("c41-guard-app");
        insert_binding(&st, "b1", "app:pg-one", "postgres", "app", "appuser");
        insert_binding(&st, "b2", "app:pg-one", "postgres", "app", "reader");

        assert_eq!(
            guard_status(
                &st,
                "app_destroy",
                &[
                    ("app", "postgres"),
                    ("instance", "pg-one"),
                    ("purge", "true")
                ]
            ),
            Err(StatusCode::CONFLICT)
        );
        // 缺省 instance = app id；purge 缺省 false 只停容器。
        assert_eq!(
            guard_status(&st, "app_destroy", &[("app", "pg-one"), ("purge", "1")]),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(
            guard_status(
                &st,
                "app_destroy",
                &[
                    ("app", "postgres"),
                    ("instance", "pg-one"),
                    ("purge", "false")
                ]
            ),
            Ok(())
        );
        // 别的实例不受影响。
        assert_eq!(
            guard_status(
                &st,
                "app_destroy",
                &[
                    ("app", "postgres"),
                    ("instance", "pg-two"),
                    ("purge", "true")
                ]
            ),
            Ok(())
        );

        st.db.delete_db_binding("b1").unwrap();
        assert_eq!(
            guard_status(
                &st,
                "app_destroy",
                &[
                    ("app", "postgres"),
                    ("instance", "pg-one"),
                    ("purge", "true")
                ]
            ),
            Err(StatusCode::CONFLICT),
            "还有一条绑定就必须继续拦"
        );
        st.db.delete_db_binding("b2").unwrap();
        assert_eq!(
            guard_status(
                &st,
                "app_destroy",
                &[
                    ("app", "postgres"),
                    ("instance", "pg-one"),
                    ("purge", "true")
                ]
            ),
            Ok(()),
            "解除绑定后放行"
        );
    }

    #[test]
    fn db_user_drop_guard_resolves_local_docker_and_manual_sources() {
        let st = state("c41-guard-user");
        // local:mysql
        insert_binding(&st, "b_local", "local:mysql", "mysql", "app", "appuser");
        assert_eq!(
            guard_status(
                &st,
                "db_user_drop",
                &[
                    ("engine", "mysql"),
                    ("connection", "local"),
                    ("user", "appuser")
                ]
            ),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(
            guard_status(
                &st,
                "db_user_drop",
                &[
                    ("engine", "mysql"),
                    ("connection", "local"),
                    ("user", "other")
                ]
            ),
            Ok(())
        );

        // 手工连接 → conn:<id>
        st.db
            .upsert_db_connection(&zaobot_core::db::DbConnectionRow {
                id: "d_remote".into(),
                engine: "postgres".into(),
                name: "远程".into(),
                socket: None,
                host: "pg.internal".into(),
                port: 5432,
                username: "postgres".into(),
                password_enc: None,
                created_at: 1,
                origin: "manual".into(),
                app_instance: None,
            })
            .unwrap();
        insert_binding(
            &st,
            "b_remote",
            "conn:d_remote",
            "postgres",
            "app",
            "reader",
        );
        assert_eq!(
            guard_status(
                &st,
                "db_user_drop",
                &[
                    ("engine", "postgres"),
                    ("connection", "d_remote"),
                    ("user", "reader")
                ]
            ),
            Err(StatusCode::CONFLICT)
        );

        // Docker 受管连接 → app:<instance>（连接 id 也是 app:pg-one）。
        st.db
            .upsert_db_connection(&zaobot_core::db::DbConnectionRow {
                id: "app:pg-one".into(),
                engine: "postgres".into(),
                name: "PostgreSQL · pg-one".into(),
                socket: None,
                host: "127.0.0.1".into(),
                port: 55432,
                username: "zaobot".into(),
                password_enc: None,
                created_at: 1,
                origin: "docker".into(),
                app_instance: Some("pg-one".into()),
            })
            .unwrap();
        insert_binding(&st, "b_docker", "app:pg-one", "postgres", "shop", "appuser");
        assert_eq!(
            guard_status(
                &st,
                "db_user_drop",
                &[
                    ("engine", "postgres"),
                    ("connection", "app:pg-one"),
                    ("user", "appuser")
                ]
            ),
            Err(StatusCode::CONFLICT)
        );

        st.db.delete_db_binding("b_local").unwrap();
        assert_eq!(
            guard_status(
                &st,
                "db_user_drop",
                &[
                    ("engine", "mysql"),
                    ("connection", "local"),
                    ("user", "appuser")
                ]
            ),
            Ok(()),
            "解除绑定后放行"
        );
    }

    #[test]
    fn db_drop_guard_blocks_any_binding_on_the_database() {
        let st = state("c41-guard-db");
        insert_binding(
            &st,
            "b_shop",
            "local:postgres",
            "postgres",
            "shop",
            "appuser",
        );
        insert_binding(
            &st,
            "b_shop2",
            "local:postgres",
            "postgres",
            "shop",
            "reader",
        );

        assert_eq!(
            guard_status(
                &st,
                "db_drop",
                &[
                    ("engine", "postgres"),
                    ("connection", "local"),
                    ("database", "shop")
                ]
            ),
            Err(StatusCode::CONFLICT)
        );
        assert_eq!(
            guard_status(
                &st,
                "db_drop",
                &[
                    ("engine", "postgres"),
                    ("connection", "local"),
                    ("database", "other")
                ]
            ),
            Ok(())
        );
        // 非相关剧本一律不查。
        assert_eq!(
            guard_status(&st, "db_create", &[("database", "shop")]),
            Ok(())
        );

        st.db.delete_db_binding("b_shop").unwrap();
        st.db.delete_db_binding("b_shop2").unwrap();
        assert_eq!(
            guard_status(
                &st,
                "db_drop",
                &[
                    ("engine", "postgres"),
                    ("connection", "local"),
                    ("database", "shop")
                ]
            ),
            Ok(()),
            "解除绑定后放行"
        );
    }

    // ---------------- 键入确认（confirm_only）----------------

    /// 内置五个 confirm_only 剧本的「真实执行」入口校验。
    ///
    /// 全部使用 MockRunner：不带 confirm / 带错 confirm 在 `start_run` 之前
    /// 就被拦住，根本不碰 docker；带对 confirm 的路径只验证「进入原执行路径」，
    /// 不要求执行成功（MockRunner 的 docker 输出与真实 daemon 不同）。
    #[tokio::test]
    async fn confirm_only_playbooks_require_the_typed_object_name() {
        // (剧本, 对象参数, 对象值)
        let cases = [
            ("container_remove", "name", "web-nginx-1"),
            ("container_stop_remove", "name", "web-nginx-1"),
            ("image_remove", "image", "nginx:1.27"),
            ("volume_remove", "volume", "appdata"),
            ("network_remove", "network", "frontend"),
        ];
        let mock = Arc::new(MockRunner::new());
        let st = state_with_engine("confirm-only", mock.clone());
        seed_admin(&st);

        for (id, key, value) in cases {
            let params = || BTreeMap::from([(key.to_string(), value.to_string())]);
            // 审计是累积的：前面的用例成功执行过别的剧本，这里只比较本用例前后的
            // playbook_run 条数，断言「确认失败不新增执行审计」。
            let runs_before = audit_actions(&st)
                .iter()
                .filter(|(a, _)| a == "playbook_run")
                .count();
            let docker_before = mock
                .calls()
                .iter()
                .filter(|c| c.starts_with("docker "))
                .count();

            // 缺失 confirm：400 confirm_required，零 run。
            let err = expect_run_err(
                &st,
                id,
                RunReq {
                    params: params(),
                    dry_run: false,
                    detach: false,
                    password: None,
                    confirm: None,
                },
            )
            .await;
            assert!(matches!(err, ApiError::ConfirmRequired), "{id}: {err:?}");

            // 错误 confirm：400 confirm_required，零 run。
            let err = expect_run_err(
                &st,
                id,
                RunReq {
                    params: params(),
                    dry_run: false,
                    detach: false,
                    password: None,
                    confirm: Some("not-the-object".into()),
                },
            )
            .await;
            assert!(matches!(err, ApiError::ConfirmRequired), "{id}: {err:?}");

            assert!(
                st.db.list_runs_filtered(10, Some(id)).unwrap().is_empty(),
                "{id}: 确认失败不能留下 run 记录"
            );
            assert_eq!(
                audit_actions(&st)
                    .iter()
                    .filter(|(a, _)| a == "playbook_run")
                    .count(),
                runs_before,
                "{id}: 确认失败不能新增执行审计"
            );
            assert_eq!(
                mock.calls()
                    .iter()
                    .filter(|c| c.starts_with("docker "))
                    .count(),
                docker_before,
                "{id}: 确认失败不能调用 docker"
            );

            // 正确 confirm：走原路径（不要求成功，只要求进入执行）。
            let resp = run(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path(id.into()),
                Json(RunReq {
                    params: params(),
                    dry_run: false,
                    detach: false,
                    password: None,
                    confirm: Some(value.into()),
                }),
            )
            .await
            .unwrap()
            .into_response();
            assert_eq!(resp.status(), StatusCode::OK, "{id}");
            let v = body_json(resp).await;
            assert_eq!(v["run"]["playbook_id"], id, "{id}: {v}");
        }
    }

    /// 预演忽略 confirm：不带也能出计划，且不碰 docker。
    #[tokio::test]
    async fn confirm_only_dry_run_ignores_confirm() {
        let mock = Arc::new(MockRunner::new());
        let st = state_with_engine("confirm-only-dry", mock.clone());

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("container_remove".into()),
            Json(RunReq {
                params: BTreeMap::from([("name".into(), "web-nginx-1".into())]),
                dry_run: true,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["run"]["status"], "dry_run", "{v}");
        assert!(mock.calls().is_empty(), "预演必须零 docker");
    }

    /// 非 confirm_only 剧本不需要 confirm：container_ctl 不带也能执行。
    #[tokio::test]
    async fn non_confirm_only_playbook_runs_without_confirm() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["start"], CmdOutput::ok("web-nginx-1\n"))
                .stub_args("docker", &["inspect"], CmdOutput::ok("[]\n")),
        );
        let st = state_with_engine("confirm-only-plain", mock);

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("container_ctl".into()),
            Json(RunReq {
                params: BTreeMap::from([
                    ("name".into(), "web-nginx-1".into()),
                    ("verb".into(), "start".into()),
                ]),
                dry_run: false,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["run"]["playbook_id"], "container_ctl", "{v}");
    }

    /// 守卫在 `start_run` 之前：请求返回 409，且没有生成 run 记录。
    #[tokio::test]
    async fn run_endpoint_returns_409_and_creates_no_run_when_bound() {
        let st = state("c41-guard-run");
        insert_binding(&st, "b1", "app:pg-one", "postgres", "app", "appuser");

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("app_destroy".into()),
            Json(RunReq {
                params: BTreeMap::from([
                    ("app".to_string(), "postgres".to_string()),
                    ("instance".to_string(), "pg-one".to_string()),
                    ("purge".to_string(), "true".to_string()),
                ]),
                dry_run: true,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&body).unwrap();
        assert!(
            v["error"].as_str().unwrap_or("").contains("数据库绑定"),
            "{v}"
        );
        assert!(
            st.db
                .list_runs_filtered(10, Some("app_destroy"))
                .unwrap()
                .is_empty(),
            "被守卫拦下的请求不能留下 run 记录"
        );
    }

    // ---------------- M17-02：kind: secret 与六个出口 ----------------

    const M17_SENTINEL: &str = "ZAOBOT-DB-SENTINEL-9f3a";

    const M17_SECRET_PLAYBOOK: &str = r#"
id: m17_secret_run
name: M17 口令运行
params:
  - name: password
    kind: secret
    required: true
steps:
  - id: first
    action: dir_stat
    args: { path: /tmp }
    rollback: { action: dir_stat, args: { path: /tmp } }
  - id: boom
    action: file_write
    args: { path: "/nonexistent-{{ params.password }}/x.conf", content: "x" }
"#;

    /// 端到端：哨兵口令跑一次「有成功步骤 + 失败步骤 + 回滚」的剧本，
    /// 然后在 SQLite 主库字节、WAL 字节、运行详情、SSE 重放与审计里搜它。
    #[tokio::test]
    async fn secret_kind_leaves_no_plaintext_in_sqlite_bytes_detail_or_audit() {
        let cfg = zaobot_core::config::test_config("m17-secret-bytes");
        cfg.ensure_dirs().unwrap();
        let db_path = cfg.db_path();
        let db = zaobot_core::Db::open(&db_path).unwrap();
        let mut st = AppState::for_test(cfg, db);
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        st.runner = runner.clone();
        st.engine = Arc::new(Engine::new(runner));
        st.engine.set_ownership(Ownership::permissive());
        insert_playbook(&st, "m17_secret_run", M17_SECRET_PLAYBOOK);

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("m17_secret_run".into()),
            Json(RunReq {
                params: BTreeMap::from([("password".to_string(), M17_SENTINEL.to_string())]),
                dry_run: false,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);

        let rec = st
            .db
            .list_runs_filtered(1, Some("m17_secret_run"))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(rec.status, "failed", "用例前提：失败报告里原本有口令");

        // 出口 1：runs.params（入库前清洗）
        assert!(
            !rec.params.contains(M17_SENTINEL),
            "params 泄露：{}",
            rec.params
        );
        assert!(rec.params.contains("<redacted>"), "{}", rec.params);
        // 出口 3 的落库侧：报告（含回滚）在写入 runs.report 前已干净
        assert!(
            !rec.report.contains(M17_SENTINEL),
            "报告泄露：{}",
            rec.report
        );
        assert!(rec.report.contains("<redacted>"), "{}", rec.report);
        assert!(
            rec.report.contains("undo_first"),
            "用例前提：失败必须触发回滚：{}",
            rec.report
        );

        // 出口 2：审计 detail
        let audit = st.db.recent_audit(50).unwrap();
        let run_audit = audit
            .iter()
            .find(|a| a.action == "playbook_run")
            .expect("必须写执行审计");
        assert!(
            !run_audit
                .detail
                .as_deref()
                .unwrap_or("")
                .contains(M17_SENTINEL),
            "审计泄露：{}",
            run_audit.detail.as_deref().unwrap_or("")
        );
        assert!(
            audit
                .iter()
                .all(|a| !a.detail.as_deref().unwrap_or("").contains(M17_SENTINEL)),
            "任何审计 detail 都不能带哨兵"
        );

        // 出口 4：定时计划读取端（历史行防御）——本用例没有计划，只确认
        // `sensitive_names()` 已把 secret 参数算进去（schedule 的拒绝见其单测）。
        assert!(
            find_playbook(&st, "m17_secret_run")
                .unwrap()
                .has_secret_params()
        );

        // 出口 5：草稿层（propose 拒绝见 propose 单测；这里确认剧本被识别）
        assert!(
            !find_playbook(&st, "m17_secret_run")
                .unwrap()
                .sensitive_names()
                .is_empty()
        );

        // 出口 6：运行详情接口
        let detail = run_detail(
            State(st.clone()),
            auth(),
            Path(rec.id.clone()),
            Query(RunsQuery {
                limit: None,
                playbook_id: None,
                active: None,
                attention: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        let body = String::from_utf8_lossy(
            &axum::body::to_bytes(detail.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .to_string();
        assert!(!body.contains(M17_SENTINEL), "运行详情泄露：{body}");
        assert!(body.contains("<redacted>"), "{body}");

        // 出口 3：SSE 重放（结束后走 snapshot，从库里读）
        let sse = run_events(State(st.clone()), auth(), Path(rec.id.clone()))
            .await
            .unwrap()
            .into_response();
        let body = String::from_utf8_lossy(
            &axum::body::to_bytes(sse.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .to_string();
        assert!(!body.contains(M17_SENTINEL), "SSE 重放泄露：{body}");
        assert!(body.contains("<redacted>"), "{body}");

        // 库文件字节：主库 + WAL 都搜。WAL 在连接仍打开时几乎必然存在；
        // 若已被 checkpoint 合并，主库那一次搜索仍然覆盖同一份数据。
        let sentinel = M17_SENTINEL.as_bytes();
        let main = std::fs::read(&db_path).unwrap();
        assert!(
            !main.windows(sentinel.len()).any(|w| w == sentinel),
            "SQLite 主库字节里出现了哨兵"
        );
        let wal_path = std::path::PathBuf::from(format!("{}-wal", db_path.display()));
        assert!(
            wal_path.exists(),
            "WAL 未生成，字节搜索没有覆盖 WAL（若 SQLite 已 checkpoint，删掉这条断言前的写入时机要重新评估）"
        );
        let wal = std::fs::read(&wal_path).unwrap();
        assert!(
            !wal.windows(sentinel.len()).any(|w| w == sentinel),
            "SQLite WAL 字节里出现了哨兵"
        );
    }

    // ---------------- C2b：危险剧本 step-up ----------------

    const REAUTH_PLAYBOOK: &str = r#"
id: reauth_demo
name: 再认证测试
reauth: true
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;

    const PLAIN_DEMO_PLAYBOOK: &str = r#"
id: plain_demo
name: 普通测试
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;

    fn runnable_state(name: &str) -> AppState {
        let st = state_with_engine(name, Arc::new(MockRunner::new()));
        seed_admin(&st);
        st
    }

    fn reauth_req(password: Option<&str>, dry: bool, detach: bool) -> RunReq {
        RunReq {
            params: BTreeMap::new(),
            dry_run: dry,
            detach,
            password: password.map(str::to_string),
            confirm: None,
        }
    }

    async fn expect_run_err(st: &AppState, id: &str, req: RunReq) -> ApiError {
        match run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path(id.into()),
            Json(req),
        )
        .await
        {
            Err(e) => e,
            Ok(_) => panic!("期望被再认证拦住"),
        }
    }

    fn audit_actions(st: &AppState) -> Vec<(String, Option<String>)> {
        st.db
            .recent_audit(50)
            .unwrap()
            .into_iter()
            .map(|a| (a.action, a.detail))
            .collect()
    }

    #[tokio::test]
    async fn reauth_run_without_password_is_400_and_has_no_side_effects() {
        let st = runnable_state("c2b-missing");
        insert_playbook(&st, "reauth_demo", REAUTH_PLAYBOOK);

        let err = expect_run_err(&st, "reauth_demo", reauth_req(None, false, false)).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty(), "不能创建 run");
        let actions = audit_actions(&st);
        assert!(
            actions
                .iter()
                .all(|(a, _)| a != "playbook_run" && a != "reauth_failed"),
            "缺密码不能写执行/再认证审计：{actions:?}"
        );
    }

    #[tokio::test]
    async fn reauth_run_wrong_password_audits_scope_only_and_creates_no_run() {
        let st = runnable_state("c2b-wrong");
        insert_playbook(&st, "reauth_demo", REAUTH_PLAYBOOK);

        let err = expect_run_err(
            &st,
            "reauth_demo",
            reauth_req(Some("Wrong-Pass-1"), false, false),
        )
        .await;
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());

        let actions = audit_actions(&st);
        let failed = actions
            .iter()
            .find(|(a, _)| a == "reauth_failed")
            .expect("错密码必须写 reauth_failed");
        assert_eq!(
            failed.1.as_deref(),
            Some("playbook.run:reauth_demo"),
            "detail 只允许 scope"
        );
        assert!(actions.iter().all(|(a, _)| a != "playbook_run"));

        // 空字符串按「缺失」处理：400 reauth_required，不写失败审计。
        let n_before = audit_actions(&st)
            .iter()
            .filter(|(a, _)| a == "reauth_failed")
            .count();
        let err = expect_run_err(&st, "reauth_demo", reauth_req(Some("   "), false, false)).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert_eq!(
            audit_actions(&st)
                .iter()
                .filter(|(a, _)| a == "reauth_failed")
                .count(),
            n_before
        );

        // 再认证失败不增加登录锁定计数：从同一 IP 正常登录仍被允许。
        assert!(
            st.guard.check_login("127.0.0.1", "admin").is_ok(),
            "reauth_failed 不能计入登录锁定"
        );
    }

    #[tokio::test]
    async fn reauth_run_correct_password_executes_normally() {
        let st = runnable_state("c2b-correct");
        insert_playbook(&st, "reauth_demo", REAUTH_PLAYBOOK);

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("reauth_demo".into()),
            Json(reauth_req(Some(TEST_PASSWORD), false, false)),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(v["run"]["status"], "ok", "{v}");
        let actions = audit_actions(&st);
        assert!(actions.iter().any(|(a, _)| a == "playbook_run"));
        assert!(actions.iter().all(|(a, _)| a != "reauth_failed"));
    }

    /// 内置 `fail2ban_trusted`：动作 ∈ ACTION_REAUTH + YAML reauth: true，
    /// 真实执行缺当前密码必须 400 reauth_required，且零 run / 零审计。
    #[tokio::test]
    async fn fail2ban_trusted_requires_current_password_and_creates_no_run() {
        let st = runnable_state("f2b-trusted-reauth");
        let req = RunReq {
            params: BTreeMap::from([("ips".to_string(), "203.0.113.9".to_string())]),
            dry_run: false,
            detach: false,
            password: None,
            confirm: None,
        };
        let err = expect_run_err(&st, "fail2ban_trusted", req).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        assert!(
            !audit_actions(&st)
                .iter()
                .any(|(a, _)| a == "playbook_run" || a == "reauth_failed")
        );

        // 空字符串密码同样按「缺失」处理。
        let req = RunReq {
            params: BTreeMap::from([("ips".to_string(), "203.0.113.9".to_string())]),
            dry_run: false,
            detach: false,
            password: Some("   ".into()),
            confirm: None,
        };
        let err = expect_run_err(&st, "fail2ban_trusted", req).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn reauth_dry_run_needs_no_password_and_ignores_one() {
        let st = runnable_state("c2b-dry");
        insert_playbook(&st, "reauth_demo", REAUTH_PLAYBOOK);

        for password in [None, Some("Wrong-Pass-1")] {
            let resp = run(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("reauth_demo".into()),
                Json(reauth_req(password, true, false)),
            )
            .await
            .unwrap()
            .into_response();
            assert_eq!(resp.status(), StatusCode::OK);
            let v: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(v["run"]["status"], "dry_run", "{v}");
        }
        assert!(
            audit_actions(&st).iter().all(|(a, _)| a != "reauth_failed"),
            "预演即使带错密码也不能写审计"
        );
    }

    #[tokio::test]
    async fn service_restart_dry_run_plans_without_password_and_zero_systemctl() {
        let runner = Arc::new(MockRunner::new());
        let st = state_with_engine("svc-dry", runner.clone());
        let resp = run(
            State(st),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("service_restart".into()),
            Json(RunReq {
                params: BTreeMap::from([("unit".into(), "nginx.service".into())]),
                dry_run: true,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_json(resp).await;
        assert_eq!(v["run"]["status"], "dry_run", "{v}");
        assert_eq!(
            v["run"]["report"][0]["plan"][0],
            "systemctl restart nginx.service"
        );
        assert!(runner.calls().is_empty(), "服务预演必须零 systemctl");
    }

    #[tokio::test]
    async fn service_stop_without_password_is_400_and_has_no_side_effects() {
        let st = runnable_state("svc-missing-pw");
        let req = RunReq {
            params: BTreeMap::from([("unit".into(), "nginx.service".into())]),
            dry_run: false,
            detach: false,
            password: None,
            confirm: None,
        };
        let err = expect_run_err(&st, "service_stop", req).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(
            st.db
                .list_runs_filtered(10, Some("service_stop"))
                .unwrap()
                .is_empty(),
            "缺密码时不能创建运行记录"
        );
        assert!(
            audit_actions(&st)
                .iter()
                .all(|(a, _)| a != "playbook_run" && a != "reauth_failed"),
            "缺密码时不能写执行/失败审计"
        );
    }

    #[tokio::test]
    async fn non_reauth_playbook_still_runs_without_password() {
        let st = runnable_state("c2b-plain");
        insert_playbook(&st, "plain_demo", PLAIN_DEMO_PLAYBOOK);
        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("plain_demo".into()),
            Json(reauth_req(None, false, false)),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn reauth_detach_checks_password_before_accepting() {
        let st = runnable_state("c2b-detach");
        insert_playbook(&st, "reauth_demo", REAUTH_PLAYBOOK);

        let err = expect_run_err(&st, "reauth_demo", reauth_req(None, false, true)).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("reauth_demo".into()),
            Json(reauth_req(Some(TEST_PASSWORD), false, true)),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
    }

    #[tokio::test]
    async fn list_and_detail_expose_requires_reauth() {
        let st = state("c2b-list");
        let items = playbook_items(st.clone()).await;
        let find = |id: &str| items.iter().find(|p| p["id"] == id).unwrap();
        assert_eq!(find("firewall_enable")["requires_reauth"], true);
        assert_eq!(find("waf_disable")["requires_reauth"], true);
        assert_eq!(find("service_restart")["requires_reauth"], true);
        assert_eq!(find("service_start")["requires_reauth"], true);
        assert_eq!(find("process_terminate")["requires_reauth"], true);
        assert_eq!(find("process_kill")["requires_reauth"], true);
        assert_eq!(find("process_renice")["requires_reauth"], true);
        assert_eq!(find("backup_dir")["requires_reauth"], false);
        assert_eq!(find("compose_apply")["requires_reauth"], false);

        // confirm_only：五个 Docker 单对象删除为 true（脚本据此带 confirm），
        // 其余（含 container_ctl）为 false。
        for id in [
            "container_remove",
            "container_stop_remove",
            "image_remove",
            "volume_remove",
            "network_remove",
        ] {
            assert_eq!(find(id)["confirm_only"], true, "{id}");
        }
        assert_eq!(find("container_ctl")["confirm_only"], false);
        assert_eq!(find("docker_cleanup")["confirm_only"], false);

        let resp = detail(State(st), auth(), Path("firewall_enable".into()))
            .await
            .unwrap()
            .into_response();
        let v: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(v["playbook"]["requires_reauth"], true);
    }

    // ---------------- M22-04：进程受控剧本端到端（fake /proc，零信号） ----------------

    fn fake_proc_route_root(tag: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "zaobot-m2204-proc-{tag}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("stat"), "cpu 1 2 3\nbtime 1700000000\n").unwrap();
        let zaobot = std::process::id();
        std::fs::create_dir_all(root.join("self")).unwrap();
        std::fs::write(
            root.join("self").join("stat"),
            format!("{zaobot} (zaobot) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0\n"),
        )
        .unwrap();
        // 目标：普通进程 worker，pid 1234，nice 0，start_ticks 500。
        let dir = root.join("1234");
        std::fs::create_dir_all(&dir).unwrap();
        let mut fields = vec!["S".to_string(), "1".to_string()];
        fields.extend((0..4).map(|_| "0".to_string()));
        fields.push("0".into()); // flags
        fields.extend((0..9).map(|_| "0".to_string()));
        fields.push("0".into()); // nice
        fields.extend((0..2).map(|_| "0".to_string()));
        fields.push("500".into()); // starttime
        fields.extend((0..20).map(|_| "0".to_string()));
        std::fs::write(
            dir.join("stat"),
            format!("1234 (worker) {}\n", fields.join(" ")),
        )
        .unwrap();
        std::fs::write(dir.join("cmdline"), b"worker\0").unwrap();
        root
    }

    fn process_run_params() -> BTreeMap<String, String> {
        let start_time = 1_700_000_000 + 500 / zaobot_playbook::process_policy::clock_ticks();
        BTreeMap::from([
            ("pid".to_string(), "1234".to_string()),
            ("name".to_string(), "worker".to_string()),
            ("start_ticks".to_string(), "500".to_string()),
            ("start_time".to_string(), start_time.to_string()),
            ("confirm".to_string(), "1234:worker".to_string()),
        ])
    }

    async fn body_value(resp: Response) -> Value {
        serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn process_playbook_dry_run_uses_fake_proc_and_redacts_confirm() {
        let st = runnable_state("m2204-dry");
        let root = fake_proc_route_root("dry");
        st.engine.set_proc_root(root.to_string_lossy().to_string());

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("process_terminate".into()),
            Json(RunReq {
                params: process_run_params(),
                dry_run: true,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
        let v = body_value(resp).await;
        assert_eq!(v["run"]["status"], "dry_run", "{v}");
        let report = v["run"]["report"].as_array().unwrap();
        assert_eq!(report.len(), 1);
        assert_eq!(report[0]["action"], "process_control");
        assert_eq!(report[0]["status"], "ok");
        assert!(
            report[0]["plan"].as_array().unwrap().iter().any(|p| p
                .as_str()
                .unwrap_or("")
                .contains("SIGTERM → PID 1234（worker）")),
            "{report:?}"
        );

        // confirm 是 sensitive：runs.params 与审计 detail 都只能是 <redacted>。
        let rec = st
            .db
            .list_runs_filtered(1, Some("process_terminate"))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert!(
            !rec.params.contains("1234:worker"),
            "params 泄露：{}",
            rec.params
        );
        assert!(rec.params.contains("<redacted>"), "{}", rec.params);
        assert!(
            rec.params.contains("start_ticks") && rec.params.contains("start_time"),
            "身份参数必须进审计/记录：{}",
            rec.params
        );
        assert!(
            !rec.params.contains("cmd") && !rec.params.contains("environ"),
            "不得记录 cmd/environ：{}",
            rec.params
        );

        let audits = audit_actions(&st);
        let (_, detail) = audits
            .iter()
            .find(|(action, _)| action == "playbook_run")
            .expect("必须写 playbook_run 审计");
        let detail = detail.clone().unwrap_or_default();
        assert!(detail.contains("pid=1234"), "{detail}");
        assert!(detail.contains("name=worker"), "{detail}");
        assert!(detail.contains("op=terminate"), "{detail}");
        assert!(
            !detail.contains("1234:worker"),
            "审计泄露 confirm：{detail}"
        );
        assert!(detail.contains("<redacted>"), "{detail}");

        // 预演零信号：fake 进程仍在、stat 未被改动。
        assert_eq!(report[0]["plan"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn process_playbook_real_run_requires_password_and_writes_no_run_on_failure() {
        let st = runnable_state("m2204-reauth");
        let root = fake_proc_route_root("reauth");
        st.engine.set_proc_root(root.to_string_lossy().to_string());

        // 缺密码：400 reauth_required，没有 run、没有 playbook_run 审计。
        let req = RunReq {
            params: process_run_params(),
            dry_run: false,
            detach: false,
            password: None,
            confirm: None,
        };
        let err = expect_run_err(&st, "process_terminate", req).await;
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        assert!(!audit_actions(&st).iter().any(|(a, _)| a == "playbook_run"));

        // 错密码：reauth_failed，仍然零 run / 零信号。
        let req = RunReq {
            params: process_run_params(),
            dry_run: false,
            detach: false,
            password: Some("definitely-wrong-password".into()),
            confirm: None,
        };
        let err = expect_run_err(&st, "process_terminate", req).await;
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        assert!(!audit_actions(&st).iter().any(|(a, _)| a == "playbook_run"));

        // 预演不需要密码（已在上一条测试覆盖），这里确认真实执行仍被拦住。
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn start_run_invariant_rejects_unverified_reauth_but_allows_dry() {
        let st = runnable_state("c2b-invariant");
        let pb = Playbook::from_yaml(REAUTH_PLAYBOOK).unwrap();

        let err = match start_run(
            &st,
            RunRequest {
                bot_id: None,
                pb: &pb,
                params: BTreeMap::new(),
                dry: false,
                username: "admin",
                ip: "127.0.0.1",
                trigger: "manual",
                reauth: ReauthProof::NotRequired,
            },
        ) {
            Err(e) => e,
            Ok(_) => panic!("未验证凭据必须被拒绝"),
        };
        assert!(matches!(err, ApiError::Internal(_)), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());

        let started = start_run(
            &st,
            RunRequest {
                bot_id: None,
                pb: &pb,
                params: BTreeMap::new(),
                dry: true,
                username: "admin",
                ip: "127.0.0.1",
                trigger: "manual",
                reauth: ReauthProof::NotRequired,
            },
        )
        .unwrap();
        let rec = await_done(&st, started).await.unwrap();
        assert_eq!(rec.status, "dry_run");
    }

    #[tokio::test]
    async fn reauth_password_sentinel_never_reaches_audit_run_or_response() {
        const SENTINEL: &str = "ZAOBOT-C2B-PASSWORD-SENTINEL-81d2";
        let st = runnable_state("c2b-sentinel");
        insert_playbook(&st, "reauth_demo", REAUTH_PLAYBOOK);

        let err =
            expect_run_err(&st, "reauth_demo", reauth_req(Some(SENTINEL), false, false)).await;
        let body = err.into_response();
        let text = format!(
            "{:?}",
            axum::body::to_bytes(body.into_body(), 1024 * 1024)
                .await
                .unwrap()
        );
        assert!(!text.contains(SENTINEL), "响应泄露口令");
        for (action, detail) in audit_actions(&st) {
            assert!(
                !action.contains(SENTINEL) && !detail.unwrap_or_default().contains(SENTINEL),
                "审计泄露口令"
            );
        }
        assert!(st.db.list_runs(10).unwrap().is_empty());
    }

    // ---------------- C2c：on-disk 复检拒绝的专用审计 ----------------

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!(
            "zaobot-server-{tag}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    const ONDISK_AUDIT_SENTINEL: &str = "ZAOBOT-C2C-AUDIT-SENTINEL-7c31";

    #[tokio::test]
    async fn on_disk_rejection_is_audited_without_content() {
        let st = state_with_engine("ondisk-audit", Arc::new(MockRunner::new()));
        let root = temp_dir("ondisk-audit");
        let dir = root.join("myapp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        std::fs::write(
            &file,
            format!(
                "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n    environment:\n      TOKEN: {ONDISK_AUDIT_SENTINEL}\n"
            ),
        )
        .unwrap();
        st.engine
            .set_zaobot_value("compose_root", root.to_string_lossy().to_string());
        let params = BTreeMap::from([
            ("project".to_string(), "myapp".to_string()),
            ("file".to_string(), file.to_string_lossy().to_string()),
        ]);

        for dry in [true, false] {
            let resp = run(
                State(st.clone()),
                auth(),
                ClientIp("127.0.0.1".into()),
                Path("compose_up".into()),
                Json(RunReq {
                    params: params.clone(),
                    dry_run: dry,
                    detach: false,
                    password: None,
                    confirm: None,
                }),
            )
            .await
            .unwrap()
            .into_response();
            assert_eq!(resp.status(), StatusCode::OK, "失败也是 200 + 报告");
        }

        let rec = st
            .db
            .list_runs_filtered(1, Some("compose_up"))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(rec.status, "failed");
        assert!(
            rec.report.contains(zaobot_playbook::on_disk::REJECT_PREFIX),
            "报告要带复检前缀：{}",
            rec.report
        );
        assert!(
            !rec.report.contains(ONDISK_AUDIT_SENTINEL),
            "报告泄露内容：{}",
            rec.report
        );

        let audits = st.db.recent_audit(50).unwrap();
        let rejected: Vec<_> = audits
            .iter()
            .filter(|a| a.action == "compose_check_rejected")
            .collect();
        assert_eq!(rejected.len(), 2, "dry 与真跑各一条：{audits:?}");
        for entry in rejected {
            let detail = entry.detail.as_deref().unwrap_or("");
            assert!(detail.contains("playbook=compose_up"), "{detail}");
            assert!(detail.contains("project=myapp"), "{detail}");
            assert!(
                detail.contains(&format!("file={}", file.to_string_lossy())),
                "{detail}"
            );
            assert!(detail.contains("dry="), "{detail}");
            assert!(!detail.contains(ONDISK_AUDIT_SENTINEL), "{detail}");
            assert!(!detail.contains("privileged"), "审计不含原因：{detail}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn compose_check_rejected_detail_derives_the_file_for_compose_apply() {
        let st = state("ondisk-audit-detail");
        st.engine
            .set_zaobot_value("compose_root", "/var/lib/zaobot/compose");
        let record = RunRecord {
            dry_run: true,
            playbook_id: "compose_apply".into(),
            report: serde_json::to_string(&vec![json!({
                "id": "pull",
                "action": "compose_pull",
                "status": "failed",
                "error": "compose 内容复检未通过：x；本次未执行 docker。"
            })])
            .unwrap(),
            ..run_record("r_detail", "compose_apply", 1)
        };
        let params = BTreeMap::from([("project".to_string(), "myapp".to_string())]);
        let detail = compose_check_rejected_detail(&st, &record, &params).unwrap();
        assert!(
            detail.contains("file=/var/lib/zaobot/compose/myapp/compose.yaml"),
            "{detail}"
        );
        assert!(detail.contains("dry=true"), "{detail}");
        assert!(!detail.contains("内容复检"), "detail 不含原因：{detail}");

        let plain = RunRecord {
            report: "[]".into(),
            ..record.clone()
        };
        assert!(compose_check_rejected_detail(&st, &plain, &params).is_none());
    }

    #[tokio::test]
    async fn app_start_rejection_is_audited_with_app_and_instance() {
        let st = state_with_engine("app-ondisk-audit", Arc::new(MockRunner::new()));
        let data = st.cfg.data_dir.clone();
        let instance = format!("zaobot-smoke-appaudit-{}", std::process::id());
        let dir = data.join("apps").join(&instance);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("compose.yaml"),
            format!(
                "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n    environment:\n      TOKEN: {ONDISK_AUDIT_SENTINEL}\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join(".env"), "PORT=6390\n").unwrap();
        st.engine
            .set_zaobot_value("data_dir", data.to_string_lossy().to_string());

        let resp = run(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("app_start".into()),
            Json(RunReq {
                params: BTreeMap::from([
                    ("app".to_string(), "whoami".to_string()),
                    ("instance".to_string(), instance.clone()),
                ]),
                dry_run: false,
                detach: false,
                password: None,
                confirm: None,
            }),
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);

        let rec = st
            .db
            .list_runs_filtered(1, Some("app_start"))
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(rec.status, "failed", "{}", rec.report);
        assert!(!rec.report.contains(ONDISK_AUDIT_SENTINEL));

        let audits = st.db.recent_audit(50).unwrap();
        let entry = audits
            .iter()
            .find(|a| a.action == "compose_check_rejected")
            .expect("必须写 compose_check_rejected 审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("playbook=app_start"), "{detail}");
        assert!(detail.contains("app=whoami"), "{detail}");
        assert!(detail.contains(&format!("instance={instance}")), "{detail}");
        assert!(detail.contains("dry=false"), "{detail}");
        assert!(!detail.contains(ONDISK_AUDIT_SENTINEL), "{detail}");
        assert!(!detail.contains("privileged"), "{detail}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
