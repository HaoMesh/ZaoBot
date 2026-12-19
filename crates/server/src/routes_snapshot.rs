//! 主机快照查询接口（M19-02）。
//!
//! 只读。数据由 [`crate::sampler`] 每 5 分钟写入，维护任务保留 24 小时。
//! 默认返回最近 6 小时；`kind` 必填，只有 `processes` / `failed_services`。
//!
//! `payload` 在库里是 JSON 文本，响应里**嵌成 JSON 值**而不是字符串：
//! 调用方不必对每个元素再做一次 `JSON.parse`。将来 payload 加字段时这里
//! 不用改（原样透传），只有换形态才需要新的 kind。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_playbook::time;

/// 缺省窗口：最近 6 小时。
const DEFAULT_WINDOW_SECS: i64 = 6 * 3_600;
/// 一次最多返回 288 条 = 24 小时 × 每 5 分钟 1 条。
const MAX_LIMIT: u32 = 288;

const KIND_PROCESSES: &str = "processes";
const KIND_FAILED_SERVICES: &str = "failed_services";

#[derive(Debug, Deserialize)]
pub struct SnapshotsQuery {
    pub kind: Option<String>,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: Option<u32>,
}

/// `kind` 必填且只接受两个值。缺失也按 400 处理——没有「默认种类」，
/// 猜错会让调用方以为拿到了进程快照，实际是 failed 服务。
fn parse_kind(raw: Option<&str>) -> ApiResult<&'static str> {
    let Some(kind) = raw.map(str::trim) else {
        return Err(ApiError::BadRequest(
            "缺少参数 `kind`。可用值：processes、failed_services".into(),
        ));
    };
    match kind {
        KIND_PROCESSES => Ok(KIND_PROCESSES),
        KIND_FAILED_SERVICES => Ok(KIND_FAILED_SERVICES),
        other => Err(ApiError::BadRequest(format!(
            "kind 取值无效：`{other}`。可用值：processes、failed_services"
        ))),
    }
}

/// unix 秒。空串按「没给」处理，非数字是 400。
fn parse_ts(name: &str, raw: Option<&str>) -> ApiResult<Option<i64>> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => s.parse::<i64>().map(Some).map_err(|_| {
            ApiError::BadRequest(format!("参数 `{name}` 需要 unix 秒整数，收到 `{s}`"))
        }),
    }
}

/// 库里的 payload 由我们自己写入；万一损坏，返回 null 并留一条日志，
/// 不让整个查询 500。
fn payload_value(raw: &str) -> Value {
    serde_json::from_str(raw).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "快照 payload 不是合法 JSON，按 null 返回");
        Value::Null
    })
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<SnapshotsQuery>,
) -> ApiResult<Json<Value>> {
    let kind = parse_kind(q.kind.as_deref())?;
    let now = time::now_secs();
    let until = parse_ts("until", q.until.as_deref())?.unwrap_or(now);
    // 只给了 until 时，默认窗口相对 until 而不是 now——查历史窗口时
    // 「最近 6 小时」指的应该是那个窗口的末尾。
    let since = match parse_ts("since", q.since.as_deref())? {
        Some(since) => since,
        None => until - DEFAULT_WINDOW_SECS,
    };
    let limit = q.limit.unwrap_or(MAX_LIMIT).clamp(1, MAX_LIMIT);

    let rows = state.db.snapshots(kind, since, until, limit)?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "ts": r.ts,
                "payload": payload_value(&r.payload),
            })
        })
        .collect();

    Ok(Json(json!({ "items": items })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_core::model::Identity;

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    fn query(
        kind: Option<&str>,
        since: Option<&str>,
        until: Option<&str>,
        limit: Option<u32>,
    ) -> SnapshotsQuery {
        SnapshotsQuery {
            kind: kind.map(str::to_string),
            since: since.map(str::to_string),
            until: until.map(str::to_string),
            limit,
        }
    }

    async fn call(st: AppState, q: SnapshotsQuery) -> ApiResult<Value> {
        let Json(v) = list(State(st), auth(), Query(q)).await?;
        Ok(v)
    }

    #[tokio::test]
    async fn kind_is_required_and_validated() {
        for kind in [None, Some("cpu"), Some("")] {
            let err = call(state("snap-kind"), query(kind, None, None, None))
                .await
                .unwrap_err();
            match err {
                ApiError::BadRequest(msg) => {
                    assert!(
                        msg.contains("processes") && msg.contains("failed_services"),
                        "提示里应列出可用值：{msg}"
                    );
                }
                other => panic!("kind={kind:?} 应当是 400，实际 {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn default_window_is_the_last_six_hours() {
        let st = state("snap-window");
        let now = time::now_secs();
        st.db
            .insert_snapshot(now - 7 * 3_600, KIND_PROCESSES, "[]")
            .unwrap();
        st.db
            .insert_snapshot(now - 3_600, KIND_PROCESSES, "[]")
            .unwrap();

        let v = call(st, query(Some(KIND_PROCESSES), None, None, None))
            .await
            .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "7 小时前的不该出现");
        assert_eq!(items[0]["ts"], now - 3_600);
    }

    #[tokio::test]
    async fn since_and_until_filter_the_window() {
        let st = state("snap-range");
        for ts in [100, 200, 300] {
            st.db
                .insert_snapshot(ts, KIND_FAILED_SERVICES, r#"[{"unit":"x.service"}]"#)
                .unwrap();
        }

        let v = call(
            st,
            query(Some(KIND_FAILED_SERVICES), Some("150"), Some("250"), None),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["ts"], 200);
        assert_eq!(
            items[0]["payload"][0]["unit"], "x.service",
            "payload 必须以 JSON 值返回，而不是字符串"
        );
    }

    #[tokio::test]
    async fn limit_clamps_to_288_and_keeps_the_newest() {
        let st = state("snap-limit");
        for ts in 0..300 {
            st.db.insert_snapshot(ts, KIND_PROCESSES, "[]").unwrap();
        }

        let v = call(
            st.clone(),
            query(Some(KIND_PROCESSES), Some("0"), Some("999"), Some(1_000)),
        )
        .await
        .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), MAX_LIMIT as usize, "limit 上限 288");
        assert_eq!(items[0]["ts"], 12, "截的是最旧的，保留最新 288 条");
        assert_eq!(items[287]["ts"], 299, "返回按 ts 升序");

        let v = call(
            st,
            query(Some(KIND_PROCESSES), Some("0"), Some("999"), Some(0)),
        )
        .await
        .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 1, "limit 至少 1 条");
    }

    #[tokio::test]
    async fn empty_table_is_normal_not_an_error() {
        let v = call(
            state("snap-empty"),
            query(Some(KIND_PROCESSES), None, None, None),
        )
        .await
        .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn bad_timestamps_are_400() {
        for (since, until) in [(Some("yesterday"), None), (None, Some("1.5"))] {
            let err = call(
                state("snap-ts"),
                query(Some(KIND_PROCESSES), since, until, None),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "since={since:?} until={until:?} 应当是 400，实际 {err:?}"
            );
        }
    }
}
