//! 执行提案：确认门的接口层。
//!
//! 三条不变量，任何一条破了这个门就形同虚设：
//!
//! 1. **Agent 不能批自己的提案**。`/approve` 需要登录会话，Agent 只有工具，
//!    工具里没有「批准」这个能力。
//! 2. **状态迁移只能从 draft 出发**。`decide_draft` 带 `WHERE status='draft'`，
//!    两个人同时点只有一个能成功，重复点击不会执行第二次。
//! 3. **过期就是过期**。30 分钟前的提案不能批准——那是另一个时刻的意图。

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::routes_playbook::{
    ReauthProof, RunRequest, all_playbooks, await_done, find_playbook, run_view, start_run,
};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use zaobot_core::model::DraftRecord;
use zaobot_playbook::Playbook;

#[derive(Deserialize)]
pub struct DraftsQuery {
    pub bot_id: Option<String>,
    /// draft | approved | rejected | expired | all
    pub status: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct ApproveReq {
    /// 危险剧本必须显式带 true
    #[serde(default)]
    pub confirm: bool,
    /// true 时立刻返回 202，执行在后台继续。
    #[serde(default)]
    pub detach: bool,
    /// 当前账户密码。`requires_reauth` 的提案必填；非 reauth 提案忽略。
    /// **刻意不 derive Debug**：口令不能被日志打印。
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct RejectReq {
    #[serde(default)]
    pub note: String,
}

/// 一条草稿读取端的清洗结果。历史草稿可能是在 B-08 之前由 Agent 写入的，
/// 明文只在库里；对外返回的每个字符串出口都先过这里。
struct CleanDraft {
    params: Value,
    dry_report: Value,
    title: String,
    reason: String,
}

fn redact_text(text: &str, secrets: &[String]) -> String {
    let mut out = crate::routes_bots::redact_secret_shapes(text);
    for secret in secrets {
        if !secret.is_empty() {
            out = out.replace(secret.as_str(), "<redacted>");
        }
    }
    out
}

fn redact_json_leaves(value: &mut Value, secrets: &[String]) {
    match value {
        Value::String(s) => *s = redact_text(s, secrets),
        Value::Array(items) => items
            .iter_mut()
            .for_each(|v| redact_json_leaves(v, secrets)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|v| redact_json_leaves(v, secrets)),
        _ => {}
    }
}

fn collect_leaf_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(s) => {
            let s = s.trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
        }
        Value::Array(items) => items.iter().for_each(|v| collect_leaf_strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| collect_leaf_strings(v, out)),
        _ => {}
    }
}

/// 敏感参数的值可能是一整段 JSON（例如 `app_deploy` 的 `params`）。
/// 旧报告里泄露的往往是 JSON **里面的**口令，所以把叶子字符串也加入清洗名单。
fn expand_json_secrets(mut secrets: Vec<String>) -> Vec<String> {
    let mut extra = Vec::new();
    for secret in &secrets {
        if let Ok(v) = serde_json::from_str::<Value>(secret) {
            collect_leaf_strings(&v, &mut extra);
        }
    }
    for leaf in extra {
        if !secrets.contains(&leaf) {
            secrets.push(leaf);
        }
    }
    secrets
}

/// 读取端脱敏（B-08）：
///
/// - `params` 里凡是剧本声明为 `sensitive: true` 的键，一律变成 `<redacted>`；
/// - 从旧 params 里取出这些键的实际值（并补上剧本默认值），把 `dry_report`
///   的叶子字符串、`title` / `reason` 里出现的同一个值替换掉；
/// - 剧本已删除时拿不到敏感名单，保持原样——不能靠猜字段名清洗，否则会误伤。
fn clean_draft(d: &DraftRecord, pb: Option<&Playbook>) -> CleanDraft {
    let mut params: Value = serde_json::from_str(&d.params).unwrap_or(Value::Null);
    let names: Vec<String> = pb
        .map(|p| {
            p.sensitive_names()
                .into_iter()
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    // 先收集旧值再改 params：清洗报告靠值替换，之后 params 里就只剩 <redacted> 了。
    let mut provided = BTreeMap::new();
    if let Value::Object(map) = &params {
        for (k, v) in map {
            if let Value::String(s) = v {
                provided.insert(k.clone(), s.clone());
            }
        }
    }
    let secrets = expand_json_secrets(
        pb.map(|p| p.sensitive_values(&provided))
            .unwrap_or_default(),
    );

    if let Value::Object(map) = &mut params {
        for name in &names {
            if map.contains_key(name) {
                map.insert(name.clone(), Value::String("<redacted>".into()));
            }
        }
        redact_json_leaves(&mut params, &[]);
    }

    let mut dry_report: Value = serde_json::from_str(&d.dry_report).unwrap_or(Value::Null);
    redact_json_leaves(&mut dry_report, &secrets);

    CleanDraft {
        params,
        dry_report,
        title: redact_text(&d.title, &secrets),
        reason: redact_text(&d.reason, &secrets),
    }
}

fn view(d: &DraftRecord, pb: Option<&Playbook>) -> Value {
    let now = now_secs();
    let danger = pb.is_some_and(|p| p.danger);
    let requires_reauth = pb.is_some_and(|p| p.requires_reauth());
    let clean = clean_draft(d, pb);
    json!({
        "id": d.id,
        "bot_id": d.bot_id,
        "playbook_id": d.playbook_id,
        "playbook_name": d.playbook_name,
        "title": clean.title,
        "reason": clean.reason,
        "params": clean.params,
        "dry_report": clean.dry_report,
        "status": d.status,
        "created_by": d.created_by,
        "created_at": d.created_at,
        "expires_at": d.created_at + DraftRecord::TTL_SECS,
        "expires_in_secs": (d.created_at + DraftRecord::TTL_SECS - now).max(0),
        "decided_at": d.decided_at,
        "decided_by": d.decided_by,
        "run_id": d.run_id,
        "danger": danger,
        "requires_reauth": requires_reauth,
    })
}

/// Drafts without a Bot owner have no Bot owner. Only the recorded creator may read them;
/// `agent`, `system`, and every other user fail closed.
fn owned_draft(
    state: &AppState,
    user_id: i64,
    username: &str,
    draft: &DraftRecord,
) -> ApiResult<()> {
    match draft.bot_id.as_deref() {
        Some(bot_id) => crate::routes_bots::owned_bot(state, user_id, bot_id).map(|_| ()),
        None if draft.created_by == username => Ok(()),
        None => Err(ApiError::NotFound("该提案".into())),
    }
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Query(q): Query<DraftsQuery>,
) -> ApiResult<impl IntoResponse> {
    state.db.expire_drafts()?;
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
    }
    let status = q.status.unwrap_or_else(|| "draft".into());
    let filter = if status == "all" {
        None
    } else {
        Some(status.as_str())
    };

    // 危险标记与敏感参数都来自剧本定义，不是提案里的字段——提案方（Agent）
    // 不该能自己声明「我不危险」「我的参数不敏感」。自定义剧本被删后，
    // 名单里查不到它，读取端只能保持原样（无法凭空知道哪些键敏感）。
    let books: BTreeMap<String, Playbook> = all_playbooks(&state)?
        .into_iter()
        .map(|p| (p.id.clone(), p))
        .collect();

    let drafts = match q.bot_id.as_deref() {
        Some(bot_id) => state.db.list_drafts_for_bot(filter, u32::MAX, bot_id)?,
        None => state.db.list_drafts(filter, u32::MAX)?,
    };
    let items: Vec<Value> = drafts
        .iter()
        .filter(|draft| owned_draft(&state, who.user_id, &who.username, draft).is_ok())
        .take(50)
        .map(|draft| view(draft, books.get(&draft.playbook_id)))
        .collect();

    Ok(Json(json!({ "items": items })))
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<DraftsQuery>,
) -> ApiResult<impl IntoResponse> {
    state.db.expire_drafts()?;
    let d = state
        .db
        .get_draft(&id)?
        .ok_or_else(|| ApiError::NotFound("该提案".into()))?;
    owned_draft(&state, who.user_id, &who.username, &d)?;
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
        if d.bot_id.as_deref() != Some(bot_id) {
            return Err(ApiError::NotFound("该提案".into()));
        }
    }
    let pb = all_playbooks(&state)?
        .into_iter()
        .find(|p| p.id == d.playbook_id);
    Ok(Json(json!({ "draft": view(&d, pb.as_ref()) })))
}

pub async fn approve(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<ApproveReq>,
) -> ApiResult<Response> {
    state.db.expire_drafts()?;

    let d = state
        .db
        .get_draft(&id)?
        .ok_or_else(|| ApiError::NotFound("该提案".into()))?;
    owned_draft(&state, who.user_id, &who.username, &d)?;

    if d.status != "draft" {
        return Err(ApiError::BadRequest(format!(
            "该提案当前状态是 `{}`，不能批准",
            d.status
        )));
    }

    let pb = find_playbook(&state, &d.playbook_id)?;
    if pb.danger && !req.confirm {
        return Err(ApiError::BadRequest(
            "这是标记为「谨慎」的剧本，批准时需要在请求里带 confirm=true".into(),
        ));
    }

    // 密码校验在 decide_draft 之前：失败时提案仍是 draft，可重试。
    // danger 与非 danger 的 reauth 提案都要求密码；confirm 语义不变。
    if pb.requires_reauth() {
        crate::auth::require_reauth(
            &state,
            &who,
            &ip,
            req.password.as_deref(),
            &format!("draft.approve:{}", pb.id),
        )
        .await?;
    }

    let params: BTreeMap<String, String> = serde_json::from_str(&d.params).unwrap_or_default();

    // 抢占：先改状态再执行。改失败说明另一处（或过期清理）已经动过它。
    if !state
        .db
        .decide_draft(&id, "approved", &who.username, None)?
    {
        return Err(ApiError::BadRequest(
            "该提案已被处理（可能刚被批准或已过期）".into(),
        ));
    }

    let started = start_run(
        &state,
        RunRequest {
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "draft",
            bot_id: d.bot_id.clone(),
            reauth: if pb.requires_reauth() {
                ReauthProof::Verified
            } else {
                ReauthProof::NotRequired
            },
        },
    )?;
    let run_id = started.record.id.clone();
    // 运行 id 现在一开始就有：批准后立刻回填，detach 时前端马上能订阅。
    state.db.attach_draft_run(&id, &run_id)?;

    if req.detach {
        // detach 时审计写排队状态：执行还没结束，不能写一个尚不存在的结论。
        state.db.audit(
            Some(who.user_id),
            Some(&who.username),
            Some(&ip),
            "draft_approved",
            Some(&format!(
                "{} | queued | run={run_id} | bot={}",
                d.playbook_id,
                d.bot_id.as_deref().unwrap_or("none")
            )),
        )?;
        let fresh = state.db.get_draft(&id)?.unwrap_or(d);
        return Ok((
            StatusCode::ACCEPTED,
            Json(json!({
                "run": run_view(&started.record),
                "draft": view(&fresh, Some(&pb)),
            })),
        )
            .into_response());
    }

    let record = await_done(&state, started).await?;

    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "draft_approved",
        Some(&format!(
            "{} | {} | run={} | bot={}",
            d.playbook_id,
            record.status,
            record.id,
            d.bot_id.as_deref().unwrap_or("none")
        )),
    )?;

    Ok(Json(json!({
        "run": run_view(&record),
        "draft": view(&state.db.get_draft(&id)?.unwrap_or(d), Some(&pb)),
    }))
    .into_response())
}

pub async fn reject(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<RejectReq>,
) -> ApiResult<impl IntoResponse> {
    state.db.expire_drafts()?;

    let d = state
        .db
        .get_draft(&id)?
        .ok_or_else(|| ApiError::NotFound("该提案".into()))?;
    owned_draft(&state, who.user_id, &who.username, &d)?;

    if d.status != "draft" {
        return Err(ApiError::BadRequest(format!(
            "该提案当前状态是 `{}`，不能驳回",
            d.status
        )));
    }

    if !state
        .db
        .decide_draft(&id, "rejected", &who.username, None)?
    {
        return Err(ApiError::BadRequest("该提案已被处理".into()));
    }

    let historical_values: Vec<String> = serde_json::from_str::<Value>(&d.params)
        .ok()
        .and_then(|value| match value {
            Value::Object(values) => Some(
                values
                    .into_values()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default();
    let mut detail = if req.note.trim().is_empty() {
        d.playbook_id.clone()
    } else {
        format!(
            "{} | note={}",
            d.playbook_id,
            redact_text(req.note.trim(), &historical_values)
        )
    };
    if crate::routes_bots::contains_secret_shape(&detail) {
        detail = format!("{} | note=<redacted>", d.playbook_id);
    }
    detail.push_str(&format!(" | bot={}", d.bot_id.as_deref().unwrap_or("none")));
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "draft_rejected",
        Some(&detail),
    )?;

    Ok(Json(json!({ "ok": true })))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// B-08 哨兵：任何列表/详情/审计/数据库字节里都不该出现它。
    const SENTINEL: &str = "ZAOBOT-DRAFT-SENTINEL-b08-7f3a9c";

    const SENSITIVE_CUSTOM: &str = r#"
id: b08_secret_custom
name: B08 敏感剧本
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

    fn app_state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        db.create_user("admin", "h", false).unwrap();
        AppState::for_test(cfg, db)
    }

    fn auth_user() -> AuthUser {
        auth_for(1, "admin")
    }

    fn auth_for(user_id: i64, username: &str) -> AuthUser {
        AuthUser(Identity {
            user_id,
            username: username.into(),
            must_change_password: false,
        })
    }

    #[tokio::test]
    async fn bot_owner_isolation_covers_draft_list_and_detail() {
        let st = app_state("draft-owner-isolation");
        st.db.create_user("other", "h", false).unwrap();
        let bot = st.db.ensure_default_bot(1).unwrap();
        let mut foreign = unowned_draft(
            "dr_foreign",
            "backup_dir",
            json!({"dir":"/private"}),
            json!([]),
        );
        foreign.bot_id = Some(bot.id);
        st.db.insert_draft(&foreign).unwrap();
        let resp = list(
            State(st.clone()),
            auth_for(2, "other"),
            Query(DraftsQuery {
                bot_id: None,
                status: Some("all".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(body_json(resp).await["items"], json!([]));
        let err = detail(
            State(st.clone()),
            auth_for(2, "other"),
            Path(foreign.id.clone()),
            Query(DraftsQuery {
                bot_id: None,
                status: None,
            }),
        )
        .await
        .err()
        .unwrap();
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "other user's draft must be hidden"
        );
        detail(
            State(st.clone()),
            auth_for(2, "other"),
            Path(foreign.id.clone()),
            Query(DraftsQuery {
                bot_id: Some("bot_bad_scope".into()),
                status: None,
            }),
        )
        .await
        .err()
        .unwrap();
        let err = approve(
            State(st.clone()),
            auth_for(2, "other"),
            ClientIp("127.0.0.1".into()),
            Path(foreign.id),
            Json(ApproveReq::default()),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, ApiError::NotFound(_)));
        assert_eq!(st.db.list_runs(5).unwrap().len(), 0);
    }

    #[tokio::test]
    async fn unowned_null_draft_requires_matching_creator() {
        let st = app_state("draft-unowned-owner");
        st.db.create_user("other", "h", false).unwrap();
        let mut unowned =
            unowned_draft("dr_unowned", "backup_dir", json!({"dir":"/tmp"}), json!([]));
        unowned.created_by = "admin".into();
        st.db.insert_draft(&unowned).unwrap();
        assert!(
            detail(
                State(st.clone()),
                auth_user(),
                Path(unowned.id.clone()),
                Query(DraftsQuery {
                    bot_id: None,
                    status: None
                })
            )
            .await
            .is_ok()
        );
        let err = detail(
            State(st.clone()),
            auth_for(2, "other"),
            Path(unowned.id.clone()),
            Query(DraftsQuery {
                bot_id: None,
                status: None,
            }),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, ApiError::NotFound(_)));
        let mut agent = unowned_draft("dr_agent", "backup_dir", json!({"dir":"/tmp"}), json!([]));
        agent.created_by = "agent".into();
        st.db.insert_draft(&agent).unwrap();
        let err = detail(
            State(st),
            auth_user(),
            Path(agent.id),
            Query(DraftsQuery {
                bot_id: None,
                status: None,
            }),
        )
        .await
        .err()
        .unwrap();
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    async fn body_json(resp: impl IntoResponse) -> Value {
        let bytes = axum::body::to_bytes(resp.into_response().into_body(), usize::MAX)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn unowned_draft(id: &str, playbook_id: &str, params: Value, dry_report: Value) -> DraftRecord {
        DraftRecord {
            id: id.into(),
            playbook_id: playbook_id.into(),
            playbook_name: playbook_id.into(),
            title: format!("历史提案 {id}"),
            reason: "历史提案".into(),
            params: params.to_string(),
            dry_report: dry_report.to_string(),
            status: "draft".into(),
            created_by: "admin".into(),
            created_at: now_secs(),
            decided_at: None,
            decided_by: None,
            run_id: None,
            bot_id: None,
        }
    }

    /// 一条合法的待批准提案。刻意不接参数——上一版把第一个参数当 id 用，
    /// 结果 status 被写成了 "old"，测试红得莫名其妙。
    fn draft() -> DraftRecord {
        DraftRecord {
            id: "dr_test".into(),
            playbook_id: "backup_dir".into(),
            playbook_name: "目录备份".into(),
            title: "备份 /var/www".into(),
            reason: "磁盘告警".into(),
            params: r#"{"dir":"/tmp"}"#.into(),
            dry_report: "[]".into(),
            status: "draft".into(),
            created_by: "agent".into(),
            created_at: now_secs(),
            decided_at: None,
            decided_by: None,
            run_id: None,
            bot_id: None,
        }
    }

    #[test]
    fn view_reports_remaining_ttl() {
        let now = now_secs();
        let v = view(
            &DraftRecord {
                created_at: now - 60,
                ..draft()
            },
            None,
        );
        assert_eq!(v["expires_in_secs"], DraftRecord::TTL_SECS - 60);
        assert_eq!(v["params"]["dir"], "/tmp");
    }

    #[test]
    fn view_clamps_expired_to_zero() {
        let v = view(
            &DraftRecord {
                created_at: now_secs() - DraftRecord::TTL_SECS - 10,
                ..draft()
            },
            None,
        );
        assert_eq!(v["expires_in_secs"], 0);
    }

    #[test]
    fn only_draft_can_transition() {
        let db = zaobot_core::Db::open_memory().unwrap();
        db.insert_draft(&draft()).unwrap();

        assert!(
            db.decide_draft("dr_test", "approved", "admin", None)
                .unwrap()
        );
        assert!(
            !db.decide_draft("dr_test", "rejected", "admin", None)
                .unwrap(),
            "已决策的不能再改"
        );
        assert!(!db.decide_draft("nope", "approved", "admin", None).unwrap());
    }

    #[test]
    fn expiry_only_hits_stale_drafts() {
        let db = zaobot_core::Db::open_memory().unwrap();
        db.insert_draft(&draft()).unwrap();
        db.insert_draft(&DraftRecord {
            id: "old".into(),
            created_at: now_secs() - DraftRecord::TTL_SECS - 5,
            ..draft()
        })
        .unwrap();

        assert_eq!(db.expire_drafts().unwrap(), 1, "只该清理那一条过期的");
        assert_eq!(db.get_draft("old").unwrap().unwrap().status, "expired");
        assert_eq!(db.get_draft("dr_test").unwrap().unwrap().status, "draft");
    }

    // ---------------- B-08：历史草稿读取端脱敏 ----------------

    /// 内置剧本（app_deploy 的 params 整体 sensitive）的旧草稿：
    /// 参数值、预演报告的叶子串都必须在列表响应里消失。
    #[tokio::test]
    async fn list_redacts_unowned_sensitive_params_and_dry_report() {
        let st = app_state("b08-list-builtin");
        st.db
            .insert_draft(&unowned_draft(
                "dr_unowned_app",
                "app_deploy",
                json!({
                    "app": "redis",
                    "instance": "sample",
                    "params": format!(r#"{{"REDIS_PASSWORD":"{SENTINEL}"}}"#),
                    "mode": "deploy",
                }),
                json!([{
                    "id": "deploy",
                    "name": "部署 redis",
                    "status": "ok",
                    "duration_ms": 3,
                    "deferred": false,
                    "text": format!("写入 .env REDIS_PASSWORD={SENTINEL}"),
                    "plan": [format!("docker compose up # {SENTINEL}")],
                }]),
            ))
            .unwrap();

        let resp = list(
            State(st),
            auth_user(),
            Query(DraftsQuery {
                bot_id: None,
                status: Some("all".into()),
            }),
        )
        .await
        .unwrap();
        let v = body_json(resp).await;
        let raw = v.to_string();
        assert!(!raw.contains(SENTINEL), "列表响应泄露哨兵：{raw}");

        let item = &v["items"][0];
        assert_eq!(item["params"]["params"], "<redacted>");
        assert_eq!(item["params"]["app"], "redis", "非敏感参数必须原样");
        assert_eq!(
            item["dry_report"][0]["text"],
            "写入 .env REDIS_PASSWORD=<redacted>"
        );
        assert_eq!(
            item["dry_report"][0]["plan"][0],
            "docker compose up # <redacted>"
        );
        assert_eq!(item["danger"], false, "危险标记仍来自剧本定义");
    }

    /// 自定义敏感剧本的详情：params 的敏感键、嵌套报告叶子、title/reason
    /// 都清洗；非敏感键不动。
    #[tokio::test]
    async fn detail_redacts_unowned_custom_sensitive_draft_everywhere() {
        let st = app_state("b08-detail-custom");
        st.db
            .upsert_custom_playbook("b08_secret_custom", SENSITIVE_CUSTOM)
            .unwrap();
        let mut rec = unowned_draft(
            "dr_unowned_secret",
            "b08_secret_custom",
            json!({
                "token": SENTINEL,
                "project": "shop",
            }),
            json!([{
                "id": "s",
                "name": "检查",
                "status": "ok",
                "duration_ms": 1,
                "deferred": false,
                "text": format!("token={SENTINEL}"),
                "error": format!("失败：{SENTINEL}"),
                "nested": { "plan": [SENTINEL] },
            }]),
        );
        rec.title = format!("整改 {SENTINEL}");
        rec.reason = format!("旧提案里带着 {SENTINEL}");
        st.db.insert_draft(&rec).unwrap();

        let resp = detail(
            State(st),
            auth_user(),
            Path("dr_unowned_secret".into()),
            Query(DraftsQuery {
                status: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap();
        let v = body_json(resp).await;
        let raw = v.to_string();
        assert!(!raw.contains(SENTINEL), "详情响应泄露哨兵：{raw}");

        let d = &v["draft"];
        assert_eq!(d["params"]["token"], "<redacted>");
        assert_eq!(d["params"]["project"], "shop");
        assert_eq!(d["dry_report"][0]["text"], "token=<redacted>");
        assert_eq!(d["dry_report"][0]["error"], "失败：<redacted>");
        assert_eq!(d["dry_report"][0]["nested"]["plan"][0], "<redacted>");
        assert_eq!(d["title"], "整改 <redacted>");
        assert_eq!(d["reason"], "旧提案里带着 <redacted>");
    }

    /// 非敏感剧本的历史草稿不能被误伤：params 与报告原样返回。
    #[tokio::test]
    async fn unowned_non_sensitive_draft_is_not_redacted() {
        let st = app_state("b08-nonsensitive");
        st.db
            .insert_draft(&unowned_draft(
                "dr_plain",
                "backup_dir",
                json!({ "dir": "/tmp", "dest": "/var/backups", "keep": "3" }),
                json!([{
                    "id": "backup",
                    "name": "备份",
                    "status": "ok",
                    "duration_ms": 2,
                    "deferred": false,
                    "text": "将执行 tar",
                    "plan": ["tar -czf /var/backups/x.tar.gz /tmp"],
                }]),
            ))
            .unwrap();

        let resp = list(
            State(st),
            auth_user(),
            Query(DraftsQuery {
                bot_id: None,
                status: Some("all".into()),
            }),
        )
        .await
        .unwrap();
        let v = body_json(resp).await;
        assert_eq!(v["items"][0]["params"]["dir"], "/tmp");
        assert_eq!(v["items"][0]["params"]["keep"], "3");
        assert_eq!(
            v["items"][0]["dry_report"][0]["plan"][0],
            "tar -czf /var/backups/x.tar.gz /tmp"
        );
        assert!(
            !v.to_string().contains("<redacted>"),
            "非敏感草稿不该出现脱敏占位：{v}"
        );
    }

    /// 人工驳回历史敏感草稿：审计 detail 只有剧本 id 与备注，不含 params 里的哨兵。
    #[tokio::test]
    async fn reject_audit_of_unowned_sensitive_draft_stays_clean() {
        let st = app_state("b08-reject-audit");
        st.db
            .upsert_custom_playbook("b08_secret_custom", SENSITIVE_CUSTOM)
            .unwrap();
        st.db
            .insert_draft(&unowned_draft(
                "dr_unowned_reject",
                "b08_secret_custom",
                json!({ "token": SENTINEL, "project": "shop" }),
                json!([]),
            ))
            .unwrap();

        reject(
            State(st.clone()),
            auth_user(),
            ClientIp("127.0.0.1".into()),
            Path("dr_unowned_reject".into()),
            Json(RejectReq {
                note: "冒烟测试".into(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(
            st.db
                .get_draft("dr_unowned_reject")
                .unwrap()
                .unwrap()
                .status,
            "rejected"
        );
        let audit = st.db.recent_audit(20).unwrap();
        let entry = audit
            .iter()
            .find(|a| a.action == "draft_rejected")
            .expect("驳回必须写审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("b08_secret_custom"), "{detail}");
        assert!(detail.contains("冒烟测试"), "{detail}");
        assert!(!detail.contains(SENTINEL), "审计 detail 泄露哨兵：{detail}");
        assert!(
            !detail.contains("<redacted>"),
            "审计不应出现任何参数值：{detail}"
        );
    }

    #[tokio::test]
    async fn reject_note_secret_is_redacted_and_bot_ownership_recorded() {
        let st = draft_state("bot-reject-secret");
        st.db
            .upsert_custom_playbook("plain_draft_demo", PLAIN_DRAFT_PLAYBOOK)
            .unwrap();
        let bot = st.db.ensure_default_bot(1).unwrap();
        st.db
            .insert_draft(&DraftRecord {
                id: "dr_bot_reject".into(),
                playbook_id: "plain_draft_demo".into(),
                playbook_name: "plain".into(),
                title: "t".into(),
                reason: "r".into(),
                params: "{}".into(),
                dry_report: "[]".into(),
                status: "draft".into(),
                created_by: "agent".into(),
                created_at: now_secs(),
                decided_at: None,
                decided_by: None,
                run_id: None,
                bot_id: Some(bot.id.clone()),
            })
            .unwrap();
        reject(
            State(st.clone()),
            draft_auth(),
            ClientIp("127.0.0.1".into()),
            Path("dr_bot_reject".into()),
            Json(RejectReq {
                note: "zb_reject_canary".into(),
            }),
        )
        .await
        .unwrap();
        let detail = st
            .db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .find(|a| a.action == "draft_rejected")
            .unwrap()
            .detail
            .unwrap();
        assert!(!detail.contains("zb_reject_canary"), "{detail}");
        assert!(detail.contains("<redacted>"), "{detail}");
        assert!(detail.contains(&format!("bot={}", bot.id)), "{detail}");
    }
    #[tokio::test]
    async fn reject_note_redacts_historical_sensitive_value_and_keeps_bot() {
        let st = draft_state("bot-reject-historical-secret");
        st.db
            .upsert_custom_playbook("b08_secret_custom", SENSITIVE_CUSTOM)
            .unwrap();
        let bot = st.db.ensure_default_bot(1).unwrap();
        st.db
            .insert_draft(&DraftRecord {
                id: "dr_bot_history_secret".into(),
                playbook_id: "b08_secret_custom".into(),
                playbook_name: "plain".into(),
                title: "t".into(),
                reason: "r".into(),
                params: json!({ "token": SENTINEL, "project": "shop" }).to_string(),
                dry_report: "[]".into(),
                status: "draft".into(),
                created_by: "agent".into(),
                created_at: now_secs(),
                decided_at: None,
                decided_by: None,
                run_id: None,
                bot_id: Some(bot.id.clone()),
            })
            .unwrap();
        reject(
            State(st.clone()),
            draft_auth(),
            ClientIp("127.0.0.1".into()),
            Path("dr_bot_history_secret".into()),
            Json(RejectReq {
                note: format!("operator copied {SENTINEL}"),
            }),
        )
        .await
        .unwrap();
        let detail = st
            .db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .find(|entry| entry.action == "draft_rejected")
            .unwrap()
            .detail
            .unwrap();
        assert!(
            !detail.contains(SENTINEL),
            "audit leaked historical value: {detail}"
        );
        assert!(detail.contains("<redacted>"), "{detail}");
        assert!(detail.contains(&format!("bot={}", bot.id)), "{detail}");
    }

    // ---------------- C2b：危险提案批准需要当前密码 ----------------

    use crate::auth::ClientIp;
    use crate::error::ApiError;
    use std::sync::Arc;
    use zaobot_core::model::Identity;
    use zaobot_playbook::Engine;
    use zaobot_tools::MockRunner;

    const TEST_PASSWORD: &str = "ZaoBot-Test-12345";
    const REAUTH_DRAFT_PLAYBOOK: &str = r#"
id: reauth_draft_demo
name: 再认证提案
reauth: true
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;
    const PLAIN_DRAFT_PLAYBOOK: &str = r#"
id: plain_draft_demo
name: 普通提案
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;

    const DANGER_DRAFT_PLAYBOOK: &str = r#"
id: danger_draft_demo
name: 危险提案
danger: true
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;

    fn draft_state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let hash = zaobot_core::auth::hash_password(TEST_PASSWORD).unwrap();
        db.create_user("admin", &hash, false).unwrap();
        let st = AppState::for_test(cfg, db);
        let runner: Arc<dyn zaobot_tools::CommandRunner> = Arc::new(MockRunner::new());
        let st = AppState {
            runner: runner.clone(),
            engine: Arc::new(Engine::new(runner)),
            ..st
        };
        st.engine
            .set_ownership(zaobot_playbook::Ownership::permissive());
        st
    }

    fn draft_auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn insert_draft_row(st: &AppState, id: &str, pb: &str) {
        st.db
            .insert_draft(&DraftRecord {
                id: id.into(),
                playbook_id: pb.into(),
                playbook_name: pb.into(),
                title: "t".into(),
                reason: "r".into(),
                params: "{}".into(),
                dry_report: "[]".into(),
                status: "draft".into(),
                created_by: "admin".into(),
                created_at: now_secs(),
                decided_at: None,
                decided_by: None,
                run_id: None,
                bot_id: None,
            })
            .unwrap();
    }

    async fn approve_call(st: &AppState, id: &str, req: ApproveReq) -> ApiResult<Response> {
        approve(
            State(st.clone()),
            draft_auth(),
            ClientIp("127.0.0.1".into()),
            Path(id.into()),
            Json(req),
        )
        .await
    }

    #[tokio::test]
    async fn reauth_draft_without_password_stays_draft_and_creates_no_run() {
        let st = draft_state("c2b-draft-missing");
        st.db
            .upsert_custom_playbook("reauth_draft_demo", REAUTH_DRAFT_PLAYBOOK)
            .unwrap();
        insert_draft_row(&st, "dr_reauth", "reauth_draft_demo");

        let err = approve_call(
            &st,
            "dr_reauth",
            ApproveReq {
                confirm: false,
                detach: false,
                password: None,
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert_eq!(
            st.db.get_draft("dr_reauth").unwrap().unwrap().status,
            "draft"
        );
        assert!(st.db.list_runs(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn reauth_draft_wrong_password_audits_scope_and_stays_draft() {
        let st = draft_state("c2b-draft-wrong");
        st.db
            .upsert_custom_playbook("reauth_draft_demo", REAUTH_DRAFT_PLAYBOOK)
            .unwrap();
        insert_draft_row(&st, "dr_reauth_wrong", "reauth_draft_demo");

        let err = approve_call(
            &st,
            "dr_reauth_wrong",
            ApproveReq {
                confirm: false,
                detach: false,
                password: Some("Wrong-Pass-1".into()),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert_eq!(
            st.db.get_draft("dr_reauth_wrong").unwrap().unwrap().status,
            "draft"
        );
        let aud = st.db.recent_audit(20).unwrap();
        let failed = aud
            .iter()
            .find(|a| a.action == "reauth_failed")
            .expect("错密码必须审计");
        assert_eq!(
            failed.detail.as_deref(),
            Some("draft.approve:reauth_draft_demo")
        );
        assert!(st.db.list_runs(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn reauth_draft_correct_password_approves_and_runs() {
        let st = draft_state("c2b-draft-correct");
        st.db
            .upsert_custom_playbook("reauth_draft_demo", REAUTH_DRAFT_PLAYBOOK)
            .unwrap();
        insert_draft_row(&st, "dr_reauth_ok", "reauth_draft_demo");

        let resp = approve_call(
            &st,
            "dr_reauth_ok",
            ApproveReq {
                confirm: false,
                detach: false,
                password: Some(TEST_PASSWORD.into()),
            },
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
        assert_eq!(v["draft"]["status"], "approved");
    }

    #[tokio::test]
    async fn non_reauth_draft_ignores_password_and_confirm() {
        let st = draft_state("c2b-draft-plain");
        st.db
            .upsert_custom_playbook("plain_draft_demo", PLAIN_DRAFT_PLAYBOOK)
            .unwrap();
        insert_draft_row(&st, "dr_plain", "plain_draft_demo");

        // 非 reauth、非 danger：旧请求体（无 confirm、无密码）完全不变。
        let resp = approve_call(
            &st,
            "dr_plain",
            ApproveReq {
                confirm: false,
                detach: false,
                password: None,
            },
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn danger_draft_still_requires_confirm_and_password() {
        let st = draft_state("c2b-draft-danger");
        st.db
            .upsert_custom_playbook("danger_draft_demo", DANGER_DRAFT_PLAYBOOK)
            .unwrap();
        insert_draft_row(&st, "dr_danger", "danger_draft_demo");

        let err = approve_call(
            &st,
            "dr_danger",
            ApproveReq {
                confirm: false,
                detach: false,
                password: Some(TEST_PASSWORD.into()),
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
        assert_eq!(
            st.db.get_draft("dr_danger").unwrap().unwrap().status,
            "draft"
        );

        let resp = approve_call(
            &st,
            "dr_danger",
            ApproveReq {
                confirm: true,
                detach: false,
                password: Some(TEST_PASSWORD.into()),
            },
        )
        .await
        .unwrap()
        .into_response();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn draft_view_exposes_requires_reauth_from_playbook() {
        let st = draft_state("c2b-draft-view");
        st.db
            .upsert_custom_playbook("reauth_draft_demo", REAUTH_DRAFT_PLAYBOOK)
            .unwrap();
        insert_draft_row(&st, "dr_view", "reauth_draft_demo");
        let d = st.db.get_draft("dr_view").unwrap().unwrap();
        let pb = find_playbook(&st, "reauth_draft_demo").unwrap();
        let v = view(&d, Some(&pb));
        assert_eq!(v["requires_reauth"], true);
        assert_eq!(v["danger"], false);

        let plain = find_playbook(&st, "backup_dir").unwrap();
        let v = view(&d, Some(&plain));
        assert_eq!(v["requires_reauth"], false);
    }
}
