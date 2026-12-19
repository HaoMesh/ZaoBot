//! 审计日志查询与导出（M20-02）。
//!
//! 三条接口：
//! - `GET /api/audit?limit=&offset=&action=&username=&since=&until=`：列表 + 同条件总数
//! - `GET /api/audit/actions`：动作下拉的取值（DISTINCT + 排序）
//! - `GET /api/audit/export?since=&until=`：CSV 附件，最多 10 万行
//!
//! 旧行为（`/audit?limit=` 只回 `{items}`）是概览页依赖的契约；这里只是多加
//! 一个 `total`，字段与顺序保持不变，`useAudit` 不需要改。
//!
//! 设计取舍：
//! - 过滤值全部经 rusqlite 占位符（core 的 `query_audit`），不拼用户输入；
//! - `total` 与列表共用同一组 WHERE。大表上 COUNT 会扫命中区间，`ts` 条件
//!   可以走已有的 `idx_audit_ts`；动作/用户过滤没有单独索引，按 M20-02 的
//!   决定不额外加索引（百万行下 COUNT 是几十到几百毫秒，与导出同一量级）；
//! - CSV 带 UTF-8 BOM：Excel 直接双击打开中文不乱码，代价是文件头多 3 字节，
//!   `cat`/脚本读取时按普通 UTF-8 处理即可；
//! - 导出先按新→旧取 `max+1` 行判断截断，再反转成正序写出：保留的是最新的
//!   10 万行，文件本身按时间正序读起来更自然。10 万行 AuditEntry 大约十几 MB，
//!   拼成 CSV 后峰值内存约 2~3 倍（行对象 + 字符串），仍在面板进程可接受范围；
//!   导出的 SQL 只 `LIMIT 100001`，不会把整张表读进内存。
//! - 导出可能跑几秒，路由放在「长」组；列表与动作在「短」组。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::{HeaderName, HeaderValue, header};
use axum::response::Response;
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::model::AuditEntry;
use zaobot_playbook::time;

/// 列表缺省 100，上限 500（M20-02 硬约束：列表接口不返回超过 500 条）。
const DEFAULT_LIMIT: u32 = 100;
const MAX_LIMIT: u32 = 500;
/// 导出上限。超过时通过 `X-Truncated: true` 告诉前端，CSV 本身保持纯数据。
pub const EXPORT_MAX_ROWS: usize = 100_000;

#[derive(Debug, Default, Deserialize)]
pub struct AuditListQuery {
    pub limit: Option<u32>,
    pub offset: Option<u32>,
    pub action: Option<String>,
    pub username: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
pub struct AuditExportQuery {
    pub since: Option<i64>,
    pub until: Option<i64>,
}

/// 空串与纯空白按「没填」处理：前端清空输入后仍会带 `action=`。
fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<AuditListQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let offset = q.offset.unwrap_or(0);
    let action = clean(q.action);
    let username = clean(q.username);
    let (items, total) = state.db.query_audit(
        limit,
        offset,
        action.as_deref(),
        username.as_deref(),
        q.since,
        q.until,
    )?;
    Ok(Json(json!({ "items": items, "total": total })))
}

pub async fn actions(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let actions = state.db.audit_actions()?;
    Ok(Json(json!({ "actions": actions })))
}

pub async fn export(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<AuditExportQuery>,
) -> ApiResult<Response> {
    export_with_max(&state, q.since, q.until, EXPORT_MAX_ROWS)
}

/// 导出主体。`max` 单独做参数，测试用小上限验证截断头，不必插 10 万行。
fn export_with_max(
    state: &AppState,
    since: Option<i64>,
    until: Option<i64>,
    max: usize,
) -> ApiResult<Response> {
    let (rows, truncated) = state.db.export_audit(since, until, max)?;
    let csv = csv_text(&rows);
    let mut resp = Response::new(Body::from(csv));
    let filename = export_filename(time::now_secs());
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename={filename}"))
            .map_err(ApiError::internal)?,
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if truncated {
        resp.headers_mut().insert(
            HeaderName::from_static("x-truncated"),
            HeaderValue::from_static("true"),
        );
    }
    Ok(resp)
}

/// `audit-YYYY-MM-DD.csv`，用服务器本地日期（与用户在日历上看到的同一天）。
fn export_filename(now: i64) -> String {
    let p = time::parts_local(now);
    format!("audit-{:04}-{:02}-{:02}.csv", p.year, p.month, p.day)
}

fn csv_text(rows: &[AuditEntry]) -> String {
    // UTF-8 BOM：Excel 靠它识别编码；没有 BOM 时中文会按本地代码页解成乱码。
    let mut out = String::from("\u{feff}");
    out.push_str("ts,time,username,ip,action,detail\r\n");
    for entry in rows {
        let p = time::parts_local(entry.ts);
        out.push_str(&entry.ts.to_string());
        out.push(',');
        out.push_str(&format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            p.year, p.month, p.day, p.hour, p.minute, p.second
        ));
        out.push(',');
        out.push_str(&csv_field(entry.username.as_deref().unwrap_or("")));
        out.push(',');
        out.push_str(&csv_field(entry.ip.as_deref().unwrap_or("")));
        out.push(',');
        out.push_str(&csv_field(&entry.action));
        out.push(',');
        out.push_str(&csv_field(entry.detail.as_deref().unwrap_or("")));
        out.push_str("\r\n");
    }
    out
}

/// RFC 4180：字段含逗号 / 双引号 / CR / LF 时整体加引号，内部 `"` 写两遍。
fn csv_field(value: &str) -> String {
    if value.chars().any(|c| matches!(c, ',' | '"' | '\r' | '\n')) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_router;
    use std::net::SocketAddr;
    use tower::ServiceExt;
    use zaobot_core::auth::hash_token;
    use zaobot_core::db::Db;

    const TOKEN: &str = "m20-02-test-token";
    const COOKIE: &str = "zaobot_sid=m20-02-test-token";

    /// 直接建会话，跳过 Argon2：这些测试关心的是查询与 CSV，不是登录。
    fn setup(name: &str) -> (axum::Router, AppState, Db) {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        let user_id = db.create_user("admin", "not-a-real-hash", false).unwrap();
        db.create_session(user_id, &hash_token(TOKEN), 3600, None, None)
            .unwrap();
        let state = AppState::for_test(cfg, db.clone());
        (build_router(state.clone()), state, db)
    }

    fn seed(
        db: &Db,
        ts: i64,
        user: Option<&str>,
        ip: Option<&str>,
        action: &str,
        detail: Option<&str>,
    ) {
        db.audit_at(ts, None, user, ip, action, detail).unwrap();
    }

    async fn get(app: &axum::Router, uri: &str) -> Response {
        let mut req = axum::http::Request::builder()
            .uri(uri)
            .header(header::COOKIE, COOKIE)
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(SocketAddr::from((
                [203, 0, 113, 7],
                5000,
            ))));
        app.clone().oneshot(req).await.unwrap()
    }

    async fn json_body(resp: Response) -> Value {
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn text_body(resp: Response) -> String {
        let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn list_requires_login() {
        let (app, _, _) = setup("audit-auth");
        for uri in ["/api/audit", "/api/audit/actions", "/api/audit/export"] {
            let resp = app
                .clone()
                .oneshot(
                    axum::http::Request::builder()
                        .uri(uri)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), axum::http::StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    /// `?limit=` 只限制 items，total 仍是完整计数。
    #[tokio::test]
    async fn limit_query_keeps_items_and_adds_total() {
        let (app, _, db) = setup("audit-limit");
        for i in 0..5 {
            seed(
                &db,
                1_700_000_000 + i,
                Some("admin"),
                Some("10.0.0.1"),
                "login",
                None,
            );
        }
        let body = json_body(get(&app, "/api/audit?limit=3").await).await;
        assert_eq!(body["items"].as_array().unwrap().len(), 3);
        assert_eq!(body["total"], 5);
        // 最新的在前（ts/id DESC）。
        assert_eq!(body["items"][0]["ts"], 1_700_000_004_i64);
    }

    #[tokio::test]
    async fn pagination_offset_and_limit() {
        let (app, _, db) = setup("audit-pages");
        for i in 0..10 {
            seed(&db, 1_700_000_000 + i, Some("admin"), None, "login", None);
        }
        let page1 = json_body(get(&app, "/api/audit?limit=4&offset=0").await).await;
        let page2 = json_body(get(&app, "/api/audit?limit=4&offset=4").await).await;
        let page3 = json_body(get(&app, "/api/audit?limit=4&offset=8").await).await;
        assert_eq!(page1["items"].as_array().unwrap().len(), 4);
        assert_eq!(page2["items"].as_array().unwrap().len(), 4);
        assert_eq!(page3["items"].as_array().unwrap().len(), 2);
        assert_eq!(page1["total"], 10);
        let first_ids: Vec<i64> = page1["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect();
        let second_ids: Vec<i64> = page2["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["id"].as_i64().unwrap())
            .collect();
        assert!(first_ids.iter().all(|id| !second_ids.contains(id)));
    }

    #[tokio::test]
    async fn limit_is_clamped_to_one_and_five_hundred() {
        let (app, _, db) = setup("audit-clamp");
        for i in 0..3 {
            seed(&db, 1_700_000_000 + i, None, None, "login", None);
        }
        let zero = json_body(get(&app, "/api/audit?limit=0").await).await;
        assert_eq!(zero["items"].as_array().unwrap().len(), 1);

        for i in 0..600 {
            seed(&db, 1_700_100_000 + i, None, None, "login", None);
        }
        let huge = json_body(get(&app, "/api/audit?limit=9999").await).await;
        assert_eq!(huge["items"].as_array().unwrap().len(), 500);
        assert_eq!(huge["total"], 603);
    }

    #[tokio::test]
    async fn filters_by_action_username_and_time_window() {
        let (app, _, db) = setup("audit-filters");
        seed(&db, 1_700_000_100, Some("alice"), None, "login", None);
        seed(&db, 1_700_000_200, Some("bob"), None, "login_failed", None);
        seed(
            &db,
            1_700_000_300,
            Some("alice"),
            None,
            "login_failed",
            None,
        );
        seed(&db, 1_700_000_400, Some("mallory"), None, "login", None);

        let by_action = json_body(get(&app, "/api/audit?action=login_failed").await).await;
        assert_eq!(by_action["total"], 2);
        assert!(
            by_action["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|v| v["action"] == "login_failed")
        );

        // 用户名是字面子串：`ali` 命中 alice，`%` 不当作通配符。
        let by_user = json_body(get(&app, "/api/audit?username=ali").await).await;
        assert_eq!(by_user["total"], 2);
        let literal_pct = json_body(get(&app, "/api/audit?username=%25").await).await;
        assert_eq!(literal_pct["total"], 0);

        let window =
            json_body(get(&app, "/api/audit?since=1700000200&until=1700000300").await).await;
        assert_eq!(window["total"], 2);

        let combined = json_body(
            get(
                &app,
                "/api/audit?action=login_failed&username=alice&since=1700000150&until=1700000350",
            )
            .await,
        )
        .await;
        assert_eq!(combined["total"], 1);
        assert_eq!(combined["items"][0]["username"], "alice");
    }

    #[tokio::test]
    async fn empty_filter_values_are_ignored() {
        let (app, _, db) = setup("audit-empty-filters");
        seed(&db, 1_700_000_000, Some("admin"), None, "login", None);
        let body =
            json_body(get(&app, "/api/audit?action=&username=&limit=100&offset=0").await).await;
        assert_eq!(body["total"], 1);
    }

    #[tokio::test]
    async fn actions_are_distinct_and_sorted() {
        let (app, _, db) = setup("audit-actions");
        seed(&db, 1, None, None, "login", None);
        seed(&db, 2, None, None, "login_failed", None);
        seed(&db, 3, None, None, "deploy", None);
        seed(&db, 4, None, None, "login", None);
        let body = json_body(get(&app, "/api/audit/actions").await).await;
        assert_eq!(body["actions"], json!(["deploy", "login", "login_failed"]));
    }

    #[tokio::test]
    async fn export_csv_has_bom_header_and_escaping() {
        let (app, _, db) = setup("audit-csv");
        seed(
            &db,
            1_700_000_000,
            Some("a,b"),
            Some("10.0.0.1"),
            "login",
            Some("line1\nline2 \"quoted\", comma"),
        );
        let resp = get(&app, "/api/audit/export").await;
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .unwrap()
                .to_str()
                .unwrap(),
            "text/csv; charset=utf-8"
        );
        let disposition = resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(disposition.starts_with("attachment; filename=audit-"));
        assert!(disposition.ends_with(".csv"));
        assert!(resp.headers().get("x-truncated").is_none());

        let text = text_body(resp).await;
        assert!(text.starts_with('\u{feff}'), "CSV 必须带 UTF-8 BOM");
        let body = text.trim_start_matches('\u{feff}');
        let mut lines = body.split("\r\n");
        assert_eq!(lines.next(), Some("ts,time,username,ip,action,detail"));
        let row = lines.next().unwrap();
        assert!(row.starts_with("1700000000,"));
        assert!(row.contains("\"a,b\""));
        assert!(row.contains("\"line1\nline2 \"\"quoted\"\", comma\""));
        // 输出顺序保持时间正序。
        assert_eq!(lines.next(), Some(""));
    }

    #[tokio::test]
    async fn export_is_chronological_and_respects_window() {
        let (app, _, db) = setup("audit-csv-order");
        seed(&db, 300, None, None, "c", None);
        seed(&db, 100, None, None, "a", None);
        seed(&db, 200, None, None, "b", None);
        let text = text_body(get(&app, "/api/audit/export?since=150").await).await;
        let rows: Vec<&str> = text
            .trim_start_matches('\u{feff}')
            .split("\r\n")
            .filter(|line| !line.is_empty())
            .collect();
        assert_eq!(rows.len(), 3, "表头 + 两条");
        assert!(rows[1].starts_with("200,"));
        assert!(rows[2].starts_with("300,"));
    }

    #[tokio::test]
    async fn export_sets_truncated_header_when_over_cap() {
        let (_app, state, db) = setup("audit-truncated");
        for i in 0..3 {
            seed(&db, 1_700_000_000 + i, None, None, "login", None);
        }
        let resp = export_with_max(&state, None, None, 2).unwrap();
        assert_eq!(
            resp.headers().get("x-truncated").unwrap().to_str().unwrap(),
            "true"
        );
        let text = text_body(resp).await;
        let data_rows = text
            .trim_start_matches('\u{feff}')
            .split("\r\n")
            .filter(|line| !line.is_empty())
            .count();
        assert_eq!(data_rows, 3, "表头 + 2 行数据");

        // 没超过上限时不能有截断头。
        let resp = export_with_max(&state, None, None, 10).unwrap();
        assert!(resp.headers().get("x-truncated").is_none());
    }

    #[tokio::test]
    async fn export_with_no_rows_still_has_bom_and_header() {
        let (app, _, _) = setup("audit-csv-empty");
        let text = text_body(get(&app, "/api/audit/export").await).await;
        assert_eq!(text, "\u{feff}ts,time,username,ip,action,detail\r\n");
    }
}
