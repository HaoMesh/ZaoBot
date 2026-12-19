//! Global knowledge base (v33): Markdown documents owned by the administrator,
//! shared by every Bot. Not bound to any Bot.
//!
//! Documents are untrusted context: they never register tools or change
//! permissions. Only enabled documents are injected, at most 10 / 15000 chars,
//! by the Agent and first-party client run paths.

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::routes_bots::validate_text;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode as AxumStatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::db::KnowledgeRow;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeWrite {
    pub title: Option<String>,
    pub content: Option<String>,
    pub enabled: Option<bool>,
}

fn knowledge_view(k: &KnowledgeRow) -> Value {
    json!({
        "id": k.id,
        "title": k.title,
        "content": k.content,
        "enabled": k.enabled,
        "created_at": k.created_at,
        "updated_at": k.updated_at,
    })
}

/// `GET /api/knowledge` — the administrator's global knowledge documents.
pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<Json<Value>> {
    let items = state
        .db
        .list_knowledge(who.user_id)?
        .iter()
        .map(knowledge_view)
        .collect::<Vec<_>>();
    Ok(Json(json!({"items": items})))
}

/// `POST /api/knowledge` — create one document.
pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Json(req): Json<KnowledgeWrite>,
) -> ApiResult<(AxumStatusCode, Json<Value>)> {
    validate_text(
        "invalid_knowledge",
        req.title.as_deref().unwrap_or(""),
        120,
        true,
    )?;
    validate_text(
        "invalid_knowledge",
        req.content.as_deref().unwrap_or(""),
        5000,
        true,
    )?;
    let knowledge = state
        .db
        .create_knowledge(
            who.user_id,
            req.title.as_deref().unwrap_or(""),
            req.content.as_deref().unwrap_or(""),
            req.enabled.unwrap_or(true),
        )?
        .ok_or_else(|| ApiError::NotFound("该用户".into()))?;
    Ok((
        AxumStatusCode::CREATED,
        Json(json!({"item": knowledge_view(&knowledge)})),
    ))
}

/// `PATCH /api/knowledge/{id}` — partial update; omitted fields keep values.
pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<KnowledgeWrite>,
) -> ApiResult<Json<Value>> {
    let current = state
        .db
        .list_knowledge(who.user_id)?
        .into_iter()
        .find(|k| k.id == id)
        .ok_or_else(|| ApiError::NotFound("该知识".into()))?;
    let title = req.title.as_deref().unwrap_or(&current.title);
    let content = req.content.as_deref().unwrap_or(&current.content);
    let enabled = req.enabled.unwrap_or(current.enabled);
    validate_text("invalid_knowledge", title, 120, true)?;
    validate_text("invalid_knowledge", content, 5000, true)?;
    let knowledge = state
        .db
        .update_knowledge(who.user_id, &id, title, content, enabled)?
        .ok_or_else(|| ApiError::NotFound("该知识".into()))?;
    Ok(Json(json!({"item": knowledge_view(&knowledge)})))
}

/// `DELETE /api/knowledge/{id}` — delete one document.
pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !state
        .db
        .list_knowledge(who.user_id)?
        .iter()
        .any(|k| k.id == id)
    {
        return Err(ApiError::NotFound("该知识".into()));
    }
    state.db.delete_knowledge(who.user_id, &id)?;
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_core::model::Identity;

    fn state(tag: &str) -> (AppState, Identity) {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let user_id = db.create_user("admin", "h", false).unwrap();
        let state = AppState::for_test(cfg, db);
        let who = Identity {
            user_id,
            username: "admin".into(),
            must_change_password: false,
        };
        (state, who)
    }

    async fn create_doc(
        state: &AppState,
        who: &Identity,
        title: &str,
        content: &str,
        enabled: Option<bool>,
    ) -> KnowledgeRow {
        let (_, Json(v)) = create(
            State(state.clone()),
            AuthUser(who.clone()),
            Json(KnowledgeWrite {
                title: Some(title.into()),
                content: Some(content.into()),
                enabled,
            }),
        )
        .await
        .unwrap();
        let id = v["item"]["id"].as_str().unwrap().to_string();
        state
            .db
            .list_knowledge(who.user_id)
            .unwrap()
            .into_iter()
            .find(|k| k.id == id)
            .unwrap()
    }

    #[tokio::test]
    async fn knowledge_crud_validation_toggle_and_ownership() {
        let (state, who) = state("knowledge-routes");
        let doc = create_doc(&state, &who, "磁盘检查", "先看 df -h", None).await;
        assert!(doc.id.starts_with("kd_"));

        let Json(v) = list(State(state.clone()), AuthUser(who.clone()))
            .await
            .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1);

        let Json(v) = update(
            State(state.clone()),
            AuthUser(who.clone()),
            Path(doc.id.clone()),
            Json(KnowledgeWrite {
                enabled: Some(false),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["enabled"], false);
        assert_eq!(v["item"]["title"], "磁盘检查");

        for (kind, req) in [
            (
                "empty title",
                KnowledgeWrite {
                    title: Some(" ".into()),
                    content: Some("c".into()),
                    enabled: None,
                },
            ),
            (
                "secret",
                KnowledgeWrite {
                    title: Some("k".into()),
                    content: Some("sk-abcdefghijklmnopqrstuvwxyz123456".into()),
                    enabled: None,
                },
            ),
        ] {
            let err = create(State(state.clone()), AuthUser(who.clone()), Json(req))
                .await
                .unwrap_err();
            assert!(
                matches!(
                    err,
                    ApiError::Coded {
                        code: "invalid_knowledge",
                        ..
                    }
                ),
                "{kind} must be rejected as invalid_knowledge: {err:?}"
            );
        }

        // Another user cannot see, update or delete it.
        let other_id = state.db.create_user("other", "h", false).unwrap();
        let other = Identity {
            user_id: other_id,
            username: "other".into(),
            must_change_password: false,
        };
        let Json(v) = list(State(state.clone()), AuthUser(other.clone()))
            .await
            .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
        let err = update(
            State(state.clone()),
            AuthUser(other.clone()),
            Path(doc.id.clone()),
            Json(KnowledgeWrite {
                title: Some("t".into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        let err = delete(State(state.clone()), AuthUser(other), Path(doc.id.clone()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));

        let Json(v) = delete(
            State(state.clone()),
            AuthUser(who.clone()),
            Path(doc.id.clone()),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert!(state.db.list_knowledge(who.user_id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn knowledge_limit_is_per_user() {
        let (state, who) = state("knowledge-routes-limit");
        for i in 0..50 {
            create_doc(&state, &who, &format!("t{i}"), "c", Some(true)).await;
        }
        let err = create(
            State(state.clone()),
            AuthUser(who),
            Json(KnowledgeWrite {
                title: Some("overflow".into()),
                content: Some("c".into()),
                enabled: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref message) if message == "知识库最多 50 篇文档")
                || format!("{err:?}").contains("知识库最多 50 篇文档"),
            "第 51 篇必须被拒绝: {err:?}"
        );
    }
}
