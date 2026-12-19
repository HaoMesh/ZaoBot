//! Agent 会话管理：列表 / 详情 / 删除。
//!
//! 这里没有任何写操作产生会话——会话由对话接口（`routes_agent`）创建。
//! 三条路由都在「短」组：全是小查询，一条 SQL 能答完。
//!
//! 归属判定统一走 [`owned`]：**别人的会话按不存在处理**。返回 403 等于
//! 告诉对方「这个 id 是真的，只是不属于你」，而 id 本身就是不该泄露的信息。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::db::{AgentMessageRow, AgentSessionRow};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub limit: Option<u32>,
    pub bot_id: Option<String>,
}

fn session_view(s: &AgentSessionRow, message_count: i64) -> Value {
    json!({
        "id": s.id,
        "bot_id": s.bot_id,
        "title": s.title,
        "created_at": s.created_at,
        "updated_at": s.updated_at,
        "message_count": message_count,
    })
}

fn message_view(m: &AgentMessageRow) -> Value {
    json!({
        "role": m.role,
        "content": m.content,
        "created_at": m.created_at,
    })
}

/// 取会话并确认属于当前用户。不存在与不属于你走同一条 404。
fn owned(state: &AppState, user_id: i64, id: &str) -> ApiResult<AgentSessionRow> {
    match state.db.get_agent_session(id)? {
        Some(s) if s.user_id == user_id => Ok(s),
        _ => Err(ApiError::NotFound("该会话".into())),
    }
}

/// `GET /api/bot/sessions?limit=20`。按 `updated_at` 降序，limit 夹到 1~100。
pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
    }
    let rows = state
        .db
        .list_agent_sessions_for_bot(who.user_id, limit, q.bot_id.as_deref())?;
    let items: Vec<Value> = rows
        .iter()
        .map(|s| session_view(s, s.message_count))
        .collect();
    Ok(Json(json!({ "items": items })))
}

/// `GET /api/bot/sessions/{id}`。消息按 seq 升序、不截断。
pub async fn detail(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let session = owned(&state, who.user_id, &id)?;
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
        if session.bot_id.as_str() != bot_id {
            return Err(ApiError::Coded {
                status: axum::http::StatusCode::NOT_FOUND,
                code: "bot_mismatch",
                message: "找不到该会话".into(),
            });
        }
    }
    let messages = state.db.list_agent_messages(&id)?;
    Ok(Json(json!({
        "item": session_view(&session, messages.len() as i64),
        "messages": messages.iter().map(message_view).collect::<Vec<_>>(),
    })))
}

/// `DELETE /api/bot/sessions/{id}`。消息由外键级联删除。
pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    let _gate = state.bot_chat_gate.clone().lock_owned().await;
    let session = owned(&state, who.user_id, &id)?;
    if let Some(bot_id) = q.bot_id.as_deref() {
        crate::routes_bots::owned_bot(&state, who.user_id, bot_id)?;
        if session.bot_id.as_str() != bot_id {
            return Err(ApiError::Coded {
                status: axum::http::StatusCode::NOT_FOUND,
                code: "bot_mismatch",
                message: "找不到该会话".into(),
            });
        }
    }
    let active = state
        .chat_cancels
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|c| c.session_id.as_deref() == Some(id.as_str()));
    if active {
        return Err(ApiError::Coded {
            status: axum::http::StatusCode::CONFLICT,
            code: "session_chat_active",
            message: "该会话有进行中的对话，请先停止".into(),
        });
    }
    // 跨进程/重启可恢复的唯一事实：client_session_active 与 client_runs
    // 的 active 状态。不能依赖外键 CASCADE 自动删锁绕过 409。
    if state.db.client_session_active_run_id(&id)?.is_some() {
        return Err(ApiError::Coded {
            status: axum::http::StatusCode::CONFLICT,
            code: "session_chat_active",
            message: "该会话有进行中的运行，请先停止".into(),
        });
    }
    // Snapshot the session computer before the cascade removes its row; the
    // runtime still needs a stop and the automatic connector is not cascaded.
    let session_computer = state.db.get_computer_by_session(who.user_id, &id)?;
    state.db.delete_agent_session(&id)?;
    if let Some(computer) = session_computer {
        state.computers.cleanup_session_computer(&computer).await;
    }
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use zaobot_core::model::Identity;

    fn state(tag: &str) -> (AppState, Identity) {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let state = AppState::for_test(cfg, db);
        let who = Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        };
        (state, who)
    }

    fn other() -> Identity {
        Identity {
            user_id: 2,
            username: "other".into(),
            must_change_password: false,
        }
    }

    async fn list_with(state: &AppState, who: &Identity, limit: Option<u32>) -> Vec<Value> {
        list_with_bot(state, who, limit, None).await
    }

    async fn list_with_bot(
        state: &AppState,
        who: &Identity,
        limit: Option<u32>,
        bot_id: Option<String>,
    ) -> Vec<Value> {
        let Json(v) = list(
            State(state.clone()),
            AuthUser(who.clone()),
            Query(ListQuery { limit, bot_id }),
        )
        .await
        .unwrap();
        v["items"].as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn list_returns_only_current_users_sessions() {
        let (state, who) = state("sessions_list");
        let mine = state.db.create_agent_session(1, "我的会话", None).unwrap();
        state
            .db
            .create_agent_session(2, "别人的会话", None)
            .unwrap();
        state
            .db
            .append_agent_message(&mine.id, "user", "你好")
            .unwrap();

        let items = list_with(&state, &who, None).await;
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], mine.id);
        assert_eq!(items[0]["title"], "我的会话");
        assert_eq!(items[0]["message_count"], 1);
    }

    #[tokio::test]
    async fn list_clamps_limit() {
        let (state, who) = state("sessions_limit");
        for i in 0..3 {
            state
                .db
                .create_agent_session(1, &format!("会话 {i}"), None)
                .unwrap();
        }

        assert_eq!(
            list_with(&state, &who, Some(0)).await.len(),
            1,
            "0 应夹到 1"
        );
        assert_eq!(
            list_with(&state, &who, Some(999)).await.len(),
            3,
            "超过 100 也不该报错，最多返回全部"
        );
        assert_eq!(list_with(&state, &who, None).await.len(), 3);
    }

    #[tokio::test]
    async fn detail_lists_messages_in_seq_order_without_truncating() {
        let (state, who) = state("sessions_detail");
        let s = state.db.create_agent_session(1, "长会话", None).unwrap();
        for i in 0..25 {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            state
                .db
                .append_agent_message(&s.id, role, &format!("第 {i} 条"))
                .unwrap();
        }

        let Json(v) = detail(
            State(state.clone()),
            AuthUser(who),
            Path(s.id.clone()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap();
        let msgs = v["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 25, "详情不截断（不套 20 条历史上限）");
        assert_eq!(msgs[0]["content"], "第 0 条");
        assert_eq!(msgs[24]["content"], "第 24 条");
        assert_eq!(msgs[0]["role"], "user");
        assert_eq!(msgs[1]["role"], "assistant");
        assert_eq!(v["item"]["message_count"], 25);
    }

    #[tokio::test]
    async fn unknown_session_is_404() {
        let (state, who) = state("sessions_missing");
        let err = detail(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("s_nope".into()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));

        let err = delete(
            State(state),
            AuthUser(who),
            Path("s_nope".into()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn other_users_session_is_404_for_both_read_and_delete() {
        let (state, _) = state("sessions_owner");
        let s = state.db.create_agent_session(1, "我的", None).unwrap();

        let err = detail(
            State(state.clone()),
            AuthUser(other()),
            Path(s.id.clone()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "不能泄露存在性");

        let err = delete(
            State(state.clone()),
            AuthUser(other()),
            Path(s.id.clone()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        assert!(
            state.db.get_agent_session(&s.id).unwrap().is_some(),
            "别人的删除不能生效"
        );
    }

    #[tokio::test]
    async fn delete_removes_session_and_cascades_messages() {
        let (state, who) = state("sessions_delete");
        let s = state.db.create_agent_session(1, "待删除", None).unwrap();
        state.db.append_agent_message(&s.id, "user", "一").unwrap();
        state
            .db
            .append_agent_message(&s.id, "assistant", "二")
            .unwrap();

        let Json(v) = delete(
            State(state.clone()),
            AuthUser(who.clone()),
            Path(s.id.clone()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(state.db.get_agent_session(&s.id).unwrap().is_none());
        assert!(state.db.list_agent_messages(&s.id).unwrap().is_empty());
        assert!(list_with(&state, &who, None).await.is_empty());
    }

    #[tokio::test]
    async fn delete_stops_and_removes_the_session_computer_and_connector() {
        let (state, who) = state("sessions_delete_computer");
        state.db.create_user("admin", "h", false).unwrap();
        let bot = state.db.ensure_default_bot(1).unwrap();
        let session = state
            .db
            .create_agent_session_for_bot(1, "带电脑的会话", None, &bot.id)
            .unwrap();
        let fake = Arc::new(crate::computer_supervisor::testing::FakeRuntime::new());
        let state = state.with_computer_runtime(fake.clone());
        let computer = state
            .db
            .create_computer(
                1,
                "对话 · 带电脑的会话",
                Some(&bot.id),
                Some(&session.id),
                "process",
                ":120",
                8800,
                6080,
                5900,
                None,
                "",
                None,
                None,
                None,
            )
            .unwrap();
        let connector = state
            .db
            .create_computer_connector(
                1,
                &computer.id,
                "云电脑：带电脑的会话",
                "http://127.0.0.1:8800/mcp",
                b"ciphertext",
            )
            .unwrap();
        state
            .db
            .set_computer_connector(1, &computer.id, &connector.id)
            .unwrap();

        let Json(v) = delete(
            State(state.clone()),
            AuthUser(who),
            Path(session.id.clone()),
            Query(ListQuery {
                limit: None,
                bot_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(state.db.get_computer(1, &computer.id).unwrap().is_none());
        assert!(
            state
                .db
                .get_mcp_connector(1, &connector.id)
                .unwrap()
                .is_none()
        );
        assert_eq!(fake.stops(), vec![computer.id]);
    }
}
