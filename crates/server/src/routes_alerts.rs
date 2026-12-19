//! 告警规则与发送记录接口（M19-03 / ADR-020）。
//!
//! 规则里唯一敏感的东西是 webhook URL（可能带 token）：**按 secret 管理**。
//! 请求体 `target` 是明文提交，写库前用 `MasterKey` 加密；响应永远只给
//! `https://host/****` 形状的掩码，不回显明文、也不返回密文。审计 detail
//! 同样不含 URL。
//!
//! 删规则 / 停用一条正在 firing 的规则时，先写库再发一条 `disabled` 通知
//! （ADR-020 决策二：「不留下一个永远悬着的告警」）。`test` 只发一条测试
//! 通知并落 `alert_test` 审计，不动规则状态。
//!
//! 全部接口在「短」组：读是一次 SQLite 查询，写是一次小事务。`test` 最坏
//! 是两次 10 秒超时加 3 秒间隔（23 秒），仍在 30 秒上限内。

use crate::alerting;
use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use crate::webhook::AlertEvent;
use axum::Json;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::net::IpAddr;
use zaobot_core::db::AlertRuleRow;
use zaobot_playbook::time;

/// webhook URL 上限（ADR-020 决策三的约定值）。
pub const MAX_URL_CHARS: usize = 2048;
const MAX_NAME_CHARS: usize = 64;
const DEFAULT_EVENT_LIMIT: u32 = 50;
const MAX_EVENT_LIMIT: u32 = 200;

/// 私有/回环地址的提示。**不阻止**保存——管理员自己配置的出站请求，
/// ADR-020 决策三只要求在保存时提示一次。
pub const PRIVATE_TARGET_WARN: &str = "目标看起来是内网地址";

fn default_channel() -> String {
    "webhook".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleReq {
    pub name: String,
    pub metric: String,
    pub op: String,
    pub threshold: f64,
    pub duration_min: i64,
    #[serde(default)]
    pub aggregate: Option<String>,
    #[serde(default = "default_channel")]
    pub channel: String,
    /// 明文 URL；更新时留空表示沿用原地址。
    #[serde(default)]
    pub target: String,
    /// 新建缺省 true；更新缺省沿用原值。
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct AlertRuleView {
    pub id: String,
    pub name: String,
    pub metric: String,
    pub op: String,
    pub threshold: f64,
    pub duration_min: i64,
    pub aggregate: String,
    pub channel: String,
    pub enabled: bool,
    pub state: String,
    pub pending_since: Option<i64>,
    pub firing_since: Option<i64>,
    pub last_notified_at: Option<i64>,
    pub last_resolved_at: Option<i64>,
    /// `https://host/****`。解不开密文时是 `****`。
    pub target_hint: String,
}

#[derive(Debug, Deserialize)]
pub struct EventsQuery {
    pub limit: Option<u32>,
}

// ---------------- URL 处理 ----------------

/// 校验明文 URL。返回 `Some(warn)` 表示是内网/回环地址——保存照常，只是
/// 响应里带一句提示。Bot 例行任务通知复用同一份长度/协议/SSRF 边界。
pub(crate) fn validate_target(raw: &str) -> ApiResult<Option<String>> {
    if raw.chars().count() > MAX_URL_CHARS {
        return Err(ApiError::BadRequest(format!(
            "webhook 地址过长（{} 字符，上限 {MAX_URL_CHARS}）",
            raw.chars().count()
        )));
    }
    let parsed = reqwest::Url::parse(raw)
        .map_err(|_| ApiError::BadRequest("webhook 地址不是合法的 URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::BadRequest(format!(
            "webhook 只接受 http/https，收到 `{}`",
            parsed.scheme()
        )));
    }
    if parsed.host_str().map(|h| h.is_empty()).unwrap_or(true) {
        return Err(ApiError::BadRequest("webhook 地址缺少主机名".into()));
    }
    Ok(is_private_target(&parsed).then(|| PRIVATE_TARGET_WARN.to_string()))
}

/// 私有/回环/链路本地地址判定。域名只认 `localhost` 后缀——对任意域名做
/// DNS 解析既慢又会在保存路径上引入外部依赖，ADR 也不要求。
pub fn is_private_target(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return ip_is_private(ip);
    }
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost" || lower.ends_with(".localhost")
}

fn ip_is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                // fc00::/7（unique local）
                || (first & 0xfe00) == 0xfc00
                // fe80::/10（link local）
                || (first & 0xffc0) == 0xfe80
        }
    }
}

/// `https://host:port/****`。抹掉路径、查询串与分片——token 通常在那里。
/// 解析失败返回 `****`，不泄露无法解析的原文。
pub fn mask_target(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(parsed) => {
            let host = parsed.host_str().unwrap_or("");
            let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{}://{}{}/****", parsed.scheme(), host, port)
        }
        Err(_) => "****".to_string(),
    }
}

fn plain_target(state: &AppState, row: &AlertRuleRow) -> Option<String> {
    let enc = row.target_enc.as_deref()?;
    let blob = hex::decode(enc).ok()?;
    state.key.decrypt_str(&blob).ok()
}

fn view(state: &AppState, row: &AlertRuleRow) -> AlertRuleView {
    AlertRuleView {
        id: row.id.to_string(),
        name: row.name.to_string(),
        metric: row.metric.to_string(),
        op: row.op.to_string(),
        threshold: row.threshold,
        duration_min: row.duration_min,
        aggregate: row.aggregate.to_string(),
        channel: row.channel.to_string(),
        enabled: row.enabled,
        state: row.state.to_string(),
        pending_since: row.pending_since,
        firing_since: row.firing_since,
        last_notified_at: row.last_notified_at,
        last_resolved_at: row.last_resolved_at,
        target_hint: plain_target(state, row)
            .map(|u| mask_target(&u))
            .unwrap_or_else(|| "****".to_string()),
    }
}

fn item_json(state: &AppState, row: &AlertRuleRow, warn: Option<String>) -> Value {
    let mut body = json!({ "item": view(state, row) });
    if let Some(w) = warn {
        body["warn"] = json!(w);
    }
    body
}

/// 审计 detail：名称、指标、比较、阈值、时长。**没有 URL**。
fn audit_detail(row: &AlertRuleRow) -> String {
    format!(
        "{} ({}{} {}{}, {} 分钟)",
        row.name, row.metric, row.op, row.threshold, row.aggregate, row.duration_min
    )
}

fn build_rule(
    state: &AppState,
    id: &str,
    req: &RuleReq,
    existing: Option<&AlertRuleRow>,
    now: i64,
) -> ApiResult<(AlertRuleRow, Option<String>)> {
    let name = req.name.trim();
    if name.is_empty() {
        return Err(ApiError::BadRequest("规则名称不能为空".into()));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(ApiError::BadRequest(format!(
            "规则名称过长（上限 {MAX_NAME_CHARS} 字符）"
        )));
    }
    let metric = req.metric.trim();
    if !matches!(
        metric,
        "cpu"
            | "mem"
            | "disk"
            | "load"
            | "login_failed"
            | "login_new_ip"
            | "waf_block"
            | "security_change"
            | "cert_days_left"
            | "disk_health"
            | "disk_temp"
            | "ssh_login_failed"
            | "ssh_login_success"
    ) {
        return Err(ApiError::BadRequest(format!(
            "metric 取值无效：`{metric}`。可用值：cpu、mem、disk、load、\
             login_failed、login_new_ip、waf_block、security_change、\
             ssh_login_failed、ssh_login_success、\
             cert_days_left、disk_health、disk_temp"
        )));
    }
    if !matches!(req.op.as_str(), "gt" | "lt") {
        return Err(ApiError::BadRequest(format!(
            "op 取值无效：`{}`。可用值：gt、lt",
            req.op
        )));
    }
    if !req.threshold.is_finite() {
        return Err(ApiError::BadRequest("threshold 必须是有限数字".into()));
    }
    if !(1..=1_440).contains(&req.duration_min) {
        return Err(ApiError::BadRequest(
            "duration_min 必须在 1~1440 之间".into(),
        ));
    }
    let aggregate = req.aggregate.as_deref().unwrap_or("avg");
    if !matches!(aggregate, "avg" | "all") {
        return Err(ApiError::BadRequest(format!(
            "aggregate 取值无效：`{aggregate}`。可用值：avg、all"
        )));
    }
    let channel = req.channel.trim();
    if channel != "webhook" {
        return Err(ApiError::BadRequest(
            "v1.0 的通知渠道只有 webhook（邮件请用 webhook 接转发器）".into(),
        ));
    }

    let target = req.target.trim();
    let (target_enc, warn) = if target.is_empty() {
        match existing.and_then(|r| r.target_enc.clone()) {
            Some(enc) => (Some(enc), None),
            None => {
                return Err(ApiError::BadRequest("webhook 地址不能为空".into()));
            }
        }
    } else {
        let warn = validate_target(target)?;
        let blob = state.key.encrypt_str(target).map_err(|e| {
            tracing::error!(error = %e, "加密 webhook 地址失败");
            ApiError::Internal("保存 webhook 地址失败".into())
        })?;
        (Some(hex::encode(blob)), warn)
    };

    let enabled = req
        .enabled
        .unwrap_or(existing.map(|r| r.enabled).unwrap_or(true));
    Ok((
        AlertRuleRow {
            id: id.to_string(),
            name: name.to_string(),
            metric: metric.to_string(),
            op: req.op.to_string(),
            threshold: req.threshold,
            duration_min: req.duration_min,
            aggregate: aggregate.to_string(),
            channel: channel.to_string(),
            target_enc,
            enabled,
            // 运行态从旧行继承：改配置不重置状态机。
            state: existing
                .map(|r| r.state.clone())
                .unwrap_or_else(|| "ok".to_string()),
            pending_since: existing.and_then(|r| r.pending_since),
            firing_since: existing.and_then(|r| r.firing_since),
            last_notified_at: existing.and_then(|r| r.last_notified_at),
            last_resolved_at: existing.and_then(|r| r.last_resolved_at),
            created_at: existing.map(|r| r.created_at).unwrap_or(now),
        },
        warn,
    ))
}

// ---------------- 处理器 ----------------

pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let items: Vec<AlertRuleView> = state
        .db
        .list_alert_rules()?
        .iter()
        .map(|r| view(&state, r))
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<RuleReq>,
) -> ApiResult<Json<Value>> {
    let now = time::now_secs();
    let id = format!("a_{}", &zaobot_core::auth::generate_token()[..12]);
    let (row, warn) = build_rule(&state, &id, &req, None, now)?;
    state.db.insert_alert_rule(&row)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "alert_rule_created",
        Some(&audit_detail(&row)),
    )?;
    Ok(Json(item_json(&state, &row, warn)))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<RuleReq>,
) -> ApiResult<Json<Value>> {
    let existing = state
        .db
        .get_alert_rule(&id)?
        .ok_or_else(|| ApiError::NotFound("该告警规则".into()))?;
    let (row, warn) = build_rule(&state, &id, &req, Some(&existing), existing.created_at)?;
    // 停用一条正在 firing 的规则：先写库（enabled=0），再发 disabled。
    let send_disabled = existing.enabled && !row.enabled && existing.state == "firing";
    if !state.db.update_alert_rule(&row)? {
        return Err(ApiError::NotFound("该告警规则".into()));
    }
    if send_disabled {
        alerting::notify_disabled(&state.db, state.notifier.as_ref(), &row, time::now_secs()).await;
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "alert_rule_updated",
        Some(&audit_detail(&row)),
    )?;
    Ok(Json(item_json(&state, &row, warn)))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let existing = state
        .db
        .get_alert_rule(&id)?
        .ok_or_else(|| ApiError::NotFound("该告警规则".into()))?;
    if !state.db.delete_alert_rule(&id)? {
        return Err(ApiError::NotFound("该告警规则".into()));
    }
    if existing.state == "firing" {
        alerting::notify_disabled(
            &state.db,
            state.notifier.as_ref(),
            &existing,
            time::now_secs(),
        )
        .await;
    }
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "alert_rule_deleted",
        Some(&existing.name),
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// 发一条测试通知。不动规则状态；`target_enc` 解不开或发送失败都只回
/// 脱敏后的原因。
pub async fn test_one(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let rule = state
        .db
        .get_alert_rule(&id)?
        .ok_or_else(|| ApiError::NotFound("该告警规则".into()))?;
    let event = AlertEvent {
        kind: "test".to_string(),
        value: None,
        started_at: None,
        text: format!(
            "这是一条测试通知：规则「{}」当前状态 {}（不会改变告警状态）。",
            rule.name, rule.state
        ),
    };
    let failure = state.notifier.send(&rule, &event, &event.text).await.err();
    let detail = match &failure {
        None => format!("{} 发送成功", rule.name),
        Some(e) => format!("{} 发送失败：{e}", rule.name),
    };
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "alert_test",
        Some(&detail),
    )?;
    match failure {
        None => Ok(Json(json!({ "ok": true }))),
        Some(e) => Err(ApiError::BadRequest(format!("发送失败：{e}"))),
    }
}

pub async fn events(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<EventsQuery>,
) -> ApiResult<Json<Value>> {
    let limit = q
        .limit
        .unwrap_or(DEFAULT_EVENT_LIMIT)
        .clamp(1, MAX_EVENT_LIMIT);
    let items: Vec<Value> = state
        .db
        .alert_events(limit)?
        .iter()
        .map(|e| {
            json!({
                "ts": e.ts,
                "rule_id": e.rule_id,
                "rule_name": e.rule_name,
                "kind": e.kind,
                "value": e.value,
                "detail": e.detail,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webhook::Notifier;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use zaobot_core::db::Db;
    use zaobot_core::model::Identity;

    #[derive(Default)]
    struct Stub {
        calls: Mutex<Vec<(String, String)>>,
        fail: Mutex<Option<String>>,
    }

    impl Stub {
        fn new() -> std::sync::Arc<Self> {
            std::sync::Arc::new(Self::default())
        }
        fn failing(msg: &str) -> std::sync::Arc<Self> {
            let s = Self::default();
            *s.fail.lock().unwrap() = Some(msg.into());
            std::sync::Arc::new(s)
        }
        fn kinds(&self) -> Vec<String> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .map(|(k, _)| k.clone())
                .collect()
        }
    }

    #[async_trait]
    impl Notifier for Stub {
        async fn send(
            &self,
            _rule: &AlertRuleRow,
            event: &AlertEvent,
            text: &str,
        ) -> Result<Option<String>, String> {
            if let Some(msg) = self.fail.lock().unwrap().clone() {
                return Err(msg);
            }
            self.calls
                .lock()
                .unwrap()
                .push((event.kind.clone(), text.to_string()));
            Ok(None)
        }
    }

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn ip() -> ClientIp {
        ClientIp("10.9.8.7".into())
    }

    fn state_with(stub: std::sync::Arc<Stub>) -> (AppState, Db) {
        let cfg = zaobot_core::config::test_config("alerts");
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db.clone()).with_notifier(stub);
        (st, db)
    }

    fn req(target: &str) -> RuleReq {
        RuleReq {
            name: "磁盘使用率".into(),
            metric: "disk".into(),
            op: "gt".into(),
            threshold: 90.0,
            duration_min: 10,
            aggregate: Some("avg".into()),
            channel: "webhook".into(),
            target: target.into(),
            enabled: None,
        }
    }

    async fn create_rule(st: AppState, target: &str) -> Value {
        let Json(v) = create(State(st), auth(), ip(), Json(req(target)))
            .await
            .unwrap();
        v
    }

    /// 新建：响应里只有掩码，没有明文、没有密文、没有 URL 的路径与 token。
    #[tokio::test]
    async fn create_returns_mask_and_never_echoes_the_url() {
        let stub = Stub::new();
        let (st, _db) = state_with(stub);
        let v = create_rule(
            st.clone(),
            "https://hooks.example.com/services/abc?token=super-secret",
        )
        .await;
        assert_eq!(
            v["item"]["target_hint"], "https://hooks.example.com/****",
            "{v}"
        );
        let body = v.to_string();
        assert!(!body.contains("super-secret"), "不能回显 token：{body}");
        assert!(!body.contains("/services/abc"), "不能回显路径：{body}");
        assert!(!body.contains("target_enc"), "不能返回密文列：{body}");
        assert!(v.get("warn").is_none(), "公网地址不该有 warn");
        assert_eq!(st.db.list_alert_rules().unwrap().len(), 1, "规则必须落库");
        let row = &st.db.list_alert_rules().unwrap()[0];
        assert_ne!(
            row.target_enc.as_deref(),
            Some("https://hooks.example.com/services/abc?token=super-secret"),
            "库里必须是密文"
        );
    }

    /// 更新时 target 留空 = 沿用原地址；掩码不变，审计不含 URL。
    #[tokio::test]
    async fn update_keeps_target_when_omitted() {
        let stub = Stub::new();
        let (st, db) = state_with(stub);
        let created = create_rule(st.clone(), "https://hooks.example.com/a/b?token=t1").await;
        let id = created["item"]["id"].as_str().unwrap().to_string();

        let mut body = req("");
        body.name = "磁盘 90".into();
        body.threshold = 92.0;
        let Json(v) = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(id.clone()),
            Json(body),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["target_hint"], "https://hooks.example.com/****");
        assert_eq!(v["item"]["name"], "磁盘 90");

        let audits = db.recent_audit(10).unwrap();
        assert!(audits.iter().any(|a| a.action == "alert_rule_updated"));
        for a in audits {
            let text = format!("{:?}", a.detail);
            assert!(
                !text.contains("hooks.example.com") && !text.contains("token="),
                "审计不能含 URL：{text}"
            );
        }
    }

    /// 创建/更新/删除三条审计都在，detail 不含 URL。
    #[tokio::test]
    async fn crud_writes_three_audits_without_url() {
        let stub = Stub::new();
        let (st, db) = state_with(stub);
        let created = create_rule(st.clone(), "https://secret.example.com/hook?k=v").await;
        let id = created["item"]["id"].as_str().unwrap().to_string();
        let _ = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(id.clone()),
            Json(req("")),
        )
        .await
        .unwrap();
        let _ = delete(State(st.clone()), auth(), ip(), Path(id.clone()))
            .await
            .unwrap();

        let actions: Vec<String> = db
            .recent_audit(20)
            .unwrap()
            .into_iter()
            .map(|a| a.action)
            .collect();
        for expected in [
            "alert_rule_created",
            "alert_rule_updated",
            "alert_rule_deleted",
        ] {
            assert!(
                actions.contains(&expected.to_string()),
                "缺审计 {expected}：{actions:?}"
            );
        }
        for a in db.recent_audit(20).unwrap() {
            let text = format!("{:?}", a.detail);
            assert!(
                !text.contains("secret.example.com"),
                "审计不能含 URL：{text}"
            );
        }
    }

    /// 测试通知：发送器收到 kind=test，落 alert_test 审计，不动状态。
    #[tokio::test]
    async fn test_endpoint_sends_and_audits() {
        let stub = Stub::new();
        let (st, db) = state_with(stub.clone());
        let created = create_rule(st.clone(), "https://hooks.example.com/x").await;
        let id = created["item"]["id"].as_str().unwrap().to_string();

        let _ = test_one(State(st.clone()), auth(), ip(), Path(id.clone()))
            .await
            .unwrap();
        assert_eq!(stub.kinds(), vec!["test"]);
        assert!(
            db.recent_audit(10)
                .unwrap()
                .iter()
                .any(|a| a.action == "alert_test")
        );
        assert_eq!(db.get_alert_rule(&id).unwrap().unwrap().state, "ok");
    }

    /// 测试通知失败：返回 400，错误不含 URL，仍落 alert_test（失败）。
    #[tokio::test]
    async fn failed_test_is_a_clean_error() {
        let stub = Stub::failing("连接失败（目标不可达或被拒绝）");
        let (st, db) = state_with(stub);
        let created = create_rule(st.clone(), "https://hooks.example.com/x?token=abc").await;
        let id = created["item"]["id"].as_str().unwrap().to_string();

        let err = test_one(State(st), auth(), ip(), Path(id))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("连接失败"), "{msg}");
                assert!(!msg.contains("token=abc"), "{msg}");
            }
            other => panic!("应当是 400，实际 {other:?}"),
        }
        assert!(
            db.recent_audit(10)
                .unwrap()
                .iter()
                .any(|a| a.action == "alert_test")
        );
    }

    /// events 列表：最新在前，带 rule_name。
    #[tokio::test]
    async fn events_list_has_rule_name() {
        let (st, db) = state_with(Stub::new());
        db.insert_alert_event(100, "a_x", "磁盘使用率", "firing", Some(93.2), None)
            .unwrap();
        db.insert_alert_event(200, "a_x", "磁盘使用率", "resolved", Some(97.0), Some("ok"))
            .unwrap();
        let Json(v) = events(State(st), auth(), Query(EventsQuery { limit: Some(50) }))
            .await
            .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["kind"], "resolved");
        assert_eq!(items[0]["rule_name"], "磁盘使用率");
        assert_eq!(items[1]["value"], 93.2);
    }

    /// 非法 scheme / 超长 URL / 越界时长都是 400。
    #[tokio::test]
    async fn invalid_urls_and_durations_are_400() {
        let (st, _db) = state_with(Stub::new());
        for target in [
            "ftp://example.com/hook".to_string(),
            "file:///etc/passwd".to_string(),
            "not a url".to_string(),
            format!("https://example.com/{}", "a".repeat(MAX_URL_CHARS)),
        ] {
            let err = create(State(st.clone()), auth(), ip(), Json(req(&target)))
                .await
                .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "{target:.40} 应当是 400，实际 {err:?}"
            );
        }

        let mut bad = req("https://example.com/hook");
        bad.duration_min = 0;
        assert!(matches!(
            create(State(st.clone()), auth(), ip(), Json(bad))
                .await
                .unwrap_err(),
            ApiError::BadRequest(_)
        ));
        let mut bad = req("https://example.com/hook");
        bad.duration_min = 1_441;
        assert!(matches!(
            create(State(st), auth(), ip(), Json(bad))
                .await
                .unwrap_err(),
            ApiError::BadRequest(_)
        ));
    }

    /// 私有/回环地址保存成功，但响应带 warn；公网地址没有。
    #[tokio::test]
    async fn private_target_is_saved_with_warn() {
        let (st, _db) = state_with(Stub::new());
        for target in [
            "http://192.168.1.5:8080/hook",
            "http://10.0.0.7/hook",
            "http://127.0.0.1:9000/hook",
            "http://localhost:8080/hook",
            "http://[::1]:8080/hook",
        ] {
            let v = create_rule(st.clone(), target).await;
            assert_eq!(v["warn"], PRIVATE_TARGET_WARN, "{target} 应当带 warn");
        }
        let v = create_rule(st, "https://hooks.example.com/x").await;
        assert!(v.get("warn").is_none(), "公网地址不该有 warn");
    }

    /// 删除一条 firing 规则：先删库，再发 disabled 通知，审计照常。
    #[tokio::test]
    async fn deleting_firing_rule_sends_disabled() {
        let stub = Stub::new();
        let (st, db) = state_with(stub.clone());
        let created = create_rule(st.clone(), "https://hooks.example.com/x").await;
        let id = created["item"]["id"].as_str().unwrap().to_string();
        // 直接把运行态推到 firing（接口不改状态，这里模拟评估器的结果）
        db.apply_alert_transition(&id, true, 1_000).unwrap();
        let mut r = db.get_alert_rule(&id).unwrap().unwrap();
        r.duration_min = 1;
        db.update_alert_rule(&r).unwrap();
        db.apply_alert_transition(&id, true, 1_000 + 60).unwrap();
        assert_eq!(db.get_alert_rule(&id).unwrap().unwrap().state, "firing");

        let _ = delete(State(st), auth(), ip(), Path(id.clone()))
            .await
            .unwrap();
        assert!(db.get_alert_rule(&id).unwrap().is_none(), "规则必须已删");
        assert_eq!(stub.kinds(), vec!["disabled"]);
        let ev = db.alert_events(10).unwrap();
        assert_eq!(ev[0].kind, "disabled");
        assert_eq!(ev[0].rule_name, "磁盘使用率");
    }

    /// R-21a C4：`cert_days_left` 可创建；未知 metric 仍 400 并列出它。
    #[tokio::test]
    async fn cert_metric_is_accepted_and_unknown_metric_lists_it() {
        let stub = Stub::new();
        let (st, db) = state_with(stub);
        let mut body = req("https://hooks.example.com/hook");
        body.name = "证书剩余天数".into();
        body.metric = "cert_days_left".into();
        body.op = "lt".into();
        body.threshold = 14.0;
        let Json(v) = create(State(st.clone()), auth(), ip(), Json(body))
            .await
            .unwrap();
        assert_eq!(v["item"]["metric"], "cert_days_left");
        assert_eq!(v["item"]["op"], "lt");
        assert_eq!(db.list_alert_rules().unwrap().len(), 1, "规则要落库");

        let mut body = req("https://hooks.example.com/hook");
        body.metric = "cert_days".into();
        let err = create(State(st), auth(), ip(), Json(body))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("cert_days_left"), "{msg}");
                assert!(msg.contains("security_change"), "{msg}");
            }
            other => panic!("应当 400，实际 {other:?}"),
        }
    }

    /// R-19b C1 / SSH journal：六个事件指标都能创建；未知 metric 仍然 400。
    #[tokio::test]
    async fn event_metrics_are_accepted_and_unknown_metric_is_400() {
        let stub = Stub::new();
        let (st, db) = state_with(stub);
        for (i, metric) in [
            "login_failed",
            "login_new_ip",
            "waf_block",
            "security_change",
            "ssh_login_failed",
            "ssh_login_success",
        ]
        .iter()
        .enumerate()
        {
            let mut body = req("https://hooks.example.com/hook");
            body.name = format!("事件规则 {i}");
            body.metric = (*metric).to_string();
            body.threshold = 5.0;
            let Json(v) = create(State(st.clone()), auth(), ip(), Json(body))
                .await
                .unwrap();
            assert_eq!(v["item"]["metric"], *metric);
        }
        assert_eq!(db.list_alert_rules().unwrap().len(), 6, "六条都要落库");

        let mut bad = req("https://hooks.example.com/hook");
        bad.metric = "login_fail".into();
        let err = create(State(st), auth(), ip(), Json(bad))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("login_failed"), "{msg}");
                assert!(msg.contains("security_change"), "{msg}");
                assert!(msg.contains("ssh_login_failed"), "{msg}");
                assert!(msg.contains("ssh_login_success"), "{msg}");
            }
            other => panic!("应当 400，实际 {other:?}"),
        }
    }

    /// C28-01：磁盘健康/温度指标可通过 API 创建、更新并出现在列表里，
    /// metric 原样落库（与 `alerting::MetricKind::parse` 的白名单一致）。
    #[tokio::test]
    async fn disk_metrics_create_update_and_list() {
        let (st, db) = state_with(Stub::new());

        let mut health = req("https://hooks.example.com/hook");
        health.name = "磁盘健康".into();
        health.metric = "disk_health".into();
        health.op = "gt".into();
        health.threshold = 0.0;
        health.duration_min = 1;
        let Json(created_health) = create(State(st.clone()), auth(), ip(), Json(health))
            .await
            .unwrap();
        assert_eq!(created_health["item"]["metric"], "disk_health");
        assert_eq!(created_health["item"]["op"], "gt");
        assert_eq!(created_health["item"]["threshold"], 0.0);
        let health_id = created_health["item"]["id"].as_str().unwrap().to_string();

        let mut temp = req("https://hooks.example.com/hook");
        temp.name = "磁盘温度".into();
        temp.metric = "disk_temp".into();
        temp.op = "gt".into();
        temp.threshold = 55.0;
        temp.duration_min = 5;
        let Json(created_temp) = create(State(st.clone()), auth(), ip(), Json(temp))
            .await
            .unwrap();
        assert_eq!(created_temp["item"]["metric"], "disk_temp");
        assert_eq!(created_temp["item"]["threshold"], 55.0);
        assert_eq!(db.list_alert_rules().unwrap().len(), 2, "两条都要落库");

        // 更新：把 disk_health 规则改成 disk_temp（target 留空沿用原地址）。
        let mut updated = req("");
        updated.name = "磁盘温度（更新）".into();
        updated.metric = "disk_temp".into();
        updated.op = "gt".into();
        updated.threshold = 60.0;
        updated.duration_min = 2;
        let Json(v) = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(health_id.clone()),
            Json(updated),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["metric"], "disk_temp");
        assert_eq!(v["item"]["threshold"], 60.0);

        // 列表：metric 原样返回，不被归一化或丢弃。
        let Json(listed) = list(State(st), auth()).await.unwrap();
        let items = listed["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let metrics: Vec<&str> = items
            .iter()
            .filter_map(|item| item["metric"].as_str())
            .collect();
        assert!(
            metrics.iter().all(|metric| *metric == "disk_temp"),
            "{metrics:?}"
        );
        assert_eq!(
            db.get_alert_rule(&health_id).unwrap().unwrap().metric,
            "disk_temp"
        );
    }

    /// 未知指标的错误文案应列出新增的磁盘指标，前端可据此提示。
    #[tokio::test]
    async fn unknown_metric_message_lists_disk_metrics() {
        let (st, _db) = state_with(Stub::new());
        let mut body = req("https://hooks.example.com/hook");
        body.metric = "disk_smart".into();
        let err = create(State(st), auth(), ip(), Json(body))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("disk_health"), "{msg}");
                assert!(msg.contains("disk_temp"), "{msg}");
            }
            other => panic!("应当 400，实际 {other:?}"),
        }
    }
}
