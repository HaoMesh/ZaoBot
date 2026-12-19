//! Bot presets (ADR-067): reusable, user-scoped instruction templates.
//!
//! Session-authenticated CRUD only. A preset is plain text — it never stores
//! capabilities, limits, a provider or an executor, and no endpoint here
//! writes the Bot table or triggers a run.
use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::routes_bots::{invalid, validate_text};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode as AxumStatusCode;
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::db::BotPresetRow;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresetWrite {
    pub name: Option<String>,
    pub instructions: Option<String>,
}

/// Wire shape shared by every preset response. `user_id` is internal and never
/// leaves the server; presets carry no capability or limit fields at all.
fn preset_view(p: &BotPresetRow) -> Value {
    json!({
        "id": p.id,
        "name": p.name,
        "instructions": p.instructions,
        "created_at": p.created_at,
        "updated_at": p.updated_at,
    })
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<Json<Value>> {
    let items = state
        .db
        .list_bot_presets(who.user_id)?
        .iter()
        .map(preset_view)
        .collect::<Vec<_>>();
    Ok(Json(json!({"items": items})))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Json(req): Json<PresetWrite>,
) -> ApiResult<(AxumStatusCode, Json<Value>)> {
    let name = req
        .name
        .ok_or_else(|| invalid("invalid_preset", "name 必填"))?;
    let instructions = req
        .instructions
        .ok_or_else(|| invalid("invalid_preset", "instructions 必填"))?;
    validate_text("invalid_preset", &name, 80, true)?;
    validate_text("invalid_preset", &instructions, 4000, true)?;
    // The quota is enforced inside the create transaction. Translate it to the
    // same coded error as the field checks so the client has one code to show.
    let preset = state
        .db
        .create_bot_preset(who.user_id, &name, &instructions)
        .map_err(|e| match e {
            zaobot_core::CoreError::Invalid(message) => invalid("invalid_preset", &message),
            other => other.into(),
        })?;
    Ok((
        AxumStatusCode::CREATED,
        Json(json!({"item": preset_view(&preset)})),
    ))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
    Json(req): Json<PresetWrite>,
) -> ApiResult<Json<Value>> {
    // Cross-user ids simply do not appear in this user's list: 404, never 403,
    // so existence is not leaked.
    let current = state
        .db
        .list_bot_presets(who.user_id)?
        .into_iter()
        .find(|p| p.id == id)
        .ok_or_else(|| ApiError::NotFound("该预设".into()))?;
    let name = req.name.as_deref().unwrap_or(&current.name);
    let instructions = req.instructions.as_deref().unwrap_or(&current.instructions);
    validate_text("invalid_preset", name, 80, true)?;
    validate_text("invalid_preset", instructions, 4000, true)?;
    let preset = state
        .db
        .update_bot_preset(who.user_id, &id, name, instructions)?
        .ok_or_else(|| ApiError::NotFound("该预设".into()))?;
    Ok(Json(json!({"item": preset_view(&preset)})))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    if !state
        .db
        .list_bot_presets(who.user_id)?
        .iter()
        .any(|p| p.id == id)
    {
        return Err(ApiError::NotFound("该预设".into()));
    }
    if !state.db.delete_bot_preset(who.user_id, &id)? {
        return Err(ApiError::NotFound("该预设".into()));
    }
    Ok(Json(json!({"ok": true})))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_core::config::test_config;

    fn state(tag: &str) -> AppState {
        let cfg = test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        AppState::for_test(cfg, db)
    }

    fn identity() -> zaobot_core::model::Identity {
        zaobot_core::model::Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        }
    }

    fn identity_for(user_id: i64, username: &str) -> zaobot_core::model::Identity {
        zaobot_core::model::Identity {
            user_id,
            username: username.into(),
            must_change_password: false,
        }
    }

    fn write(name: Option<&str>, instructions: Option<&str>) -> PresetWrite {
        PresetWrite {
            name: name.map(str::to_string),
            instructions: instructions.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn preset_create_list_partial_patch_and_delete() {
        let state = state("presets-crud");
        state.db.create_user("admin", "h", false).unwrap();

        let (status, Json(v)) = create(
            State(state.clone()),
            AuthUser(identity()),
            Json(write(Some("巡检"), Some("只读巡检\n第二行"))),
        )
        .await
        .unwrap();
        assert_eq!(status, AxumStatusCode::CREATED);
        let id = v["item"]["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("pr_"), "预设 id 应当带 pr_ 前缀: {id}");
        assert_eq!(v["item"]["name"], "巡检");
        assert_eq!(v["item"]["instructions"], "只读巡检\n第二行");
        assert!(v["item"].get("user_id").is_none(), "不暴露 user_id");
        assert!(
            v["item"].get("capabilities").is_none() && v["item"].get("limits").is_none(),
            "预设不携带能力或上限"
        );
        assert!(v["item"]["created_at"].is_i64());
        assert!(v["item"]["updated_at"].is_i64());

        let Json(v) = list(State(state.clone()), AuthUser(identity()))
            .await
            .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1);
        assert_eq!(v["items"][0]["id"], id);

        // PATCH name only: instructions stay as stored.
        let Json(v) = update(
            State(state.clone()),
            AuthUser(identity()),
            Path(id.clone()),
            Json(write(Some("改名"), None)),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["name"], "改名");
        assert_eq!(
            v["item"]["instructions"], "只读巡检\n第二行",
            "省略的字段必须保留原值"
        );

        // PATCH instructions only: name stays as stored.
        let Json(v) = update(
            State(state.clone()),
            AuthUser(identity()),
            Path(id.clone()),
            Json(write(None, Some("新指令"))),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["name"], "改名", "省略的字段必须保留原值");
        assert_eq!(v["item"]["instructions"], "新指令");

        // Empty PATCH is a no-op apart from updated_at.
        let Json(v) = update(
            State(state.clone()),
            AuthUser(identity()),
            Path(id.clone()),
            Json(write(None, None)),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["name"], "改名");
        assert_eq!(v["item"]["instructions"], "新指令");

        let Json(v) = delete(State(state.clone()), AuthUser(identity()), Path(id.clone()))
            .await
            .unwrap();
        assert_eq!(v["ok"], true);
        assert!(state.db.list_bot_presets(1).unwrap().is_empty());

        let err = delete(State(state), AuthUser(identity()), Path(id))
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "删除后再删必须 404: {err:?}"
        );
    }

    #[tokio::test]
    async fn preset_cross_user_reads_writes_and_delete_are_404() {
        let state = state("presets-isolation");
        state.db.create_user("admin", "h", false).unwrap();
        let bob = state.db.create_user("bob", "h", false).unwrap();

        let (_, Json(v)) = create(
            State(state.clone()),
            AuthUser(identity()),
            Json(write(Some("私有"), Some("只给 admin"))),
        )
        .await
        .unwrap();
        let id = v["item"]["id"].as_str().unwrap().to_string();

        let Json(v) = list(State(state.clone()), AuthUser(identity_for(bob, "bob")))
            .await
            .unwrap();
        assert!(
            v["items"].as_array().unwrap().is_empty(),
            "别人的预设不出现在列表里"
        );

        let err = update(
            State(state.clone()),
            AuthUser(identity_for(bob, "bob")),
            Path(id.clone()),
            Json(write(Some("hijack"), None)),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "跨用户 PATCH 必须 404"
        );

        let err = delete(
            State(state.clone()),
            AuthUser(identity_for(bob, "bob")),
            Path(id.clone()),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "跨用户 DELETE 必须 404"
        );

        let admin = state.db.list_bot_presets(1).unwrap();
        assert_eq!(admin.len(), 1, "跨用户请求不能改动数据");
        assert_eq!(admin[0].name, "私有");
    }

    #[tokio::test]
    async fn preset_validation_is_invalid_preset_without_echoing_input() {
        let state = state("presets-validation");
        state.db.create_user("admin", "h", false).unwrap();

        let long_name = "n".repeat(81);
        let long_instructions = "c".repeat(4001);
        let cases: Vec<(Option<String>, Option<String>)> = vec![
            (None, Some("c".into())),
            (Some("t".into()), None),
            (Some(String::new()), Some("c".into())),
            (Some("t".into()), Some(String::new())),
            (Some("   ".into()), Some("c".into())),
            (Some(long_name), Some("c".into())),
            (Some("t".into()), Some(long_instructions)),
            (Some("bad\u{0}".into()), Some("c".into())),
            (Some("t".into()), Some("bad\u{1b}".into())),
            (Some("zb_canary123".into()), Some("c".into())),
            (Some("t".into()), Some("sk-canary123".into())),
            (Some("t".into()), Some("ghp_canary123".into())),
            (Some("t".into()), Some("-----BEGIN PRIVATE KEY-----".into())),
        ];
        for (name, instructions) in cases {
            let err = create(
                State(state.clone()),
                AuthUser(identity()),
                Json(PresetWrite { name, instructions }),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    ApiError::Coded {
                        status: AxumStatusCode::BAD_REQUEST,
                        code: "invalid_preset",
                        ref message,
                    } if !message.contains("zb_canary123")
                        && !message.contains("sk-canary123")
                        && !message.contains("ghp_canary123")
                        && !message.contains("BEGIN")
                ),
                "校验失败必须返回 invalid_preset 且不回显输入: {err:?}"
            );
        }
        assert!(
            state.db.list_bot_presets(1).unwrap().is_empty(),
            "校验失败不能落库"
        );

        let (_, Json(v)) = create(
            State(state.clone()),
            AuthUser(identity()),
            Json(write(Some("合法"), Some("保留原值"))),
        )
        .await
        .unwrap();
        let id = v["item"]["id"].as_str().unwrap().to_string();
        for (name, instructions) in [
            (Some("t"), Some("zb_canary123")),
            (Some("bad\u{0}"), None),
            (None, Some("   ")),
        ] {
            let err = update(
                State(state.clone()),
                AuthUser(identity()),
                Path(id.clone()),
                Json(write(name, instructions)),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(
                    err,
                    ApiError::Coded {
                        code: "invalid_preset",
                        ..
                    }
                ),
                "非法 PATCH 必须返回 invalid_preset: {err:?}"
            );
        }
        let stored = state.db.list_bot_presets(1).unwrap();
        assert_eq!(stored[0].name, "合法", "非法 PATCH 不能改动已有预设");
        assert_eq!(stored[0].instructions, "保留原值");
    }

    #[tokio::test]
    async fn preset_limit_is_per_user_and_coded() {
        let state = state("presets-limit");
        state.db.create_user("admin", "h", false).unwrap();
        let bob = state.db.create_user("bob", "h", false).unwrap();
        for i in 0..30 {
            state
                .db
                .create_bot_preset(1, &format!("p{i}"), "c")
                .unwrap();
        }
        let err = create(
            State(state.clone()),
            AuthUser(identity()),
            Json(write(Some("overflow"), Some("c"))),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                ApiError::Coded {
                    status: AxumStatusCode::BAD_REQUEST,
                    code: "invalid_preset",
                    ref message,
                } if message.contains("30")
            ),
            "第 31 条必须返回 invalid_preset: {err:?}"
        );
        let (status, _) = create(
            State(state.clone()),
            AuthUser(identity_for(bob, "bob")),
            Json(write(Some("own"), Some("c"))),
        )
        .await
        .unwrap();
        assert_eq!(status, AxumStatusCode::CREATED, "上限按用户隔离");
        assert_eq!(state.db.list_bot_presets(1).unwrap().len(), 30);
        assert_eq!(state.db.list_bot_presets(bob).unwrap().len(), 1);
    }
}
