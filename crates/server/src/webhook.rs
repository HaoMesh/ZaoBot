//! 告警发送器（M19-03 / ADR-020 决策三）。
//!
//! v1.0 只有 Webhook：`POST` 一个按 ADR 决策三固定形状的 JSON。邮件不做
//! SMTP 客户端（ADR 已经把理由写清楚），规则里 `channel` 目前只接受
//! `webhook`。
//!
//! 三条纪律：
//!
//! 1. **URL 按 secret 管理**。它可能存在 `target_enc` 的 AES-256-GCM 密文里，
//!    发送时才解密。任何错误信息、日志、事件 detail 都**不得包含 URL**——
//!    `reqwest::Error` 的 `Display` 会带上完整 URL（含 token），这里只翻译成
//!    「连接失败 / 超时 / HTTP 状态」这几类事实。
//! 2. **超时 10 秒，失败重试一次（间隔 3 秒）**，两次都失败就放弃；状态由
//!    调用方决定（评估器不回退，只写 `alert_events(kind='error')`）。
//! 3. **响应体只保留前 500 字符**用于排查，不解析——各家 webhook 的返回格式
//!    不一样，解析它只会把「对方改了一个字段」变成「发送失败」。

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use zaobot_core::MasterKey;
use zaobot_core::db::AlertRuleRow;

/// ADR-020 决策三：超时 10 秒。
pub const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);
/// 两次尝试之间的间隔。
pub const WEBHOOK_RETRY_DELAY: Duration = Duration::from_secs(3);
/// 响应体/错误文本进 detail 时最多保留的字符数（ADR：500）。
pub const DETAIL_MAX_CHARS: usize = 500;

/// 一条待发送的通知。`kind` 同时是 JSON 里的 `status`
/// （`firing` / `resolved` / `disabled` / `test`）。
#[derive(Debug, Clone)]
pub struct AlertEvent {
    pub kind: String,
    pub value: Option<f64>,
    /// 条件开始成立的时间（pending_since / firing_since）。
    pub started_at: Option<i64>,
    /// 给人看的一句话；与 JSON 里的 `text` 是同一份。
    pub text: String,
}

/// 渠道发送器。每个渠道一个实现，评估器与接口只依赖这个 trait。
///
/// `Ok(Some(detail))` 的 detail 是**截断后的响应体**（前 500 字符），由调用方
/// 原样存进 `alert_events.detail`；`Err` 是已经脱敏（不含 URL）的失败原因。
#[async_trait]
pub trait Notifier: Send + Sync {
    async fn send(
        &self,
        rule: &AlertRuleRow,
        event: &AlertEvent,
        text: &str,
    ) -> Result<Option<String>, String>;
}

/// 通用 Webhook 传输层：固定 10 秒超时、失败重试一次（间隔 3 秒），错误
/// 只保留「超时 / 连接失败 / HTTP 状态」这类不含 URL 的事实。告警规则与
/// Bot 例行任务通知共用这一层；各自的配置归属和 payload 不在这里。
#[derive(Clone)]
pub struct WebhookTransport {
    client: reqwest::Client,
    retry_delay: Duration,
}

/// 一次成功投递的结果。`detail` 是截断后的响应体（可能为空），仅供告警
/// 事件排查；例行任务通知不使用它，避免把接收端回显内容写进回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookResponse {
    pub status: u16,
    pub detail: Option<String>,
}

/// 最终失败（已重试一次）。`reason`/`status` 永远不含 URL；`detail` 是
/// 接收端响应体，只允许告警事件使用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookFailure {
    pub status: Option<u16>,
    pub reason: String,
    pub detail: Option<String>,
}

impl WebhookFailure {
    /// 不含 URL、也不含响应体的安全摘要。
    pub fn summary(&self) -> String {
        self.reason.clone()
    }
}

impl std::fmt::Display for WebhookFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "发送失败（已重试一次）：{}", self.reason)?;
        if let Some(detail) = &self.detail {
            write!(f, "：{detail}")?;
        }
        Ok(())
    }
}

impl Default for WebhookTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl WebhookTransport {
    pub fn new() -> Self {
        // `Client::builder().timeout` 覆盖「连接 + 读完整响应」的总时长。
        // build 失败只可能是 TLS 后端初始化失败；退化成默认 client 也比
        // 让整个进程起不来好。
        let client = reqwest::Client::builder()
            .timeout(WEBHOOK_TIMEOUT)
            .build()
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "Webhook 客户端初始化失败，改用默认配置");
                reqwest::Client::new()
            });
        Self {
            client,
            retry_delay: WEBHOOK_RETRY_DELAY,
        }
    }

    /// 测试钩子：把重试间隔缩到毫秒级，不真的等 3 秒。
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.retry_delay = delay;
        self
    }

    /// POST 一个 JSON，失败重试一次。返回最后一次失败的脱敏原因。
    pub async fn post_json(
        &self,
        url: &str,
        body: &Value,
    ) -> Result<WebhookResponse, WebhookFailure> {
        let mut last = WebhookFailure {
            status: None,
            reason: "请求失败".to_string(),
            detail: None,
        };
        for attempt in 0..2 {
            if attempt > 0 {
                tokio::time::sleep(self.retry_delay).await;
            }
            match self.post_once(url, body).await {
                Ok(response) => return Ok(response),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// 单次投递。成功返回截断后的响应体（可能为空）。
    async fn post_once(&self, url: &str, body: &Value) -> Result<WebhookResponse, WebhookFailure> {
        let resp = self
            .client
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(|e| WebhookFailure {
                status: None,
                reason: sanitize_reqwest(e),
                detail: None,
            })?;
        let status = resp.status();
        // 读取失败不该把「对方已收到」变成「发送失败」：响应体只是排查材料。
        let text = resp.text().await.unwrap_or_default();
        let detail = truncate_chars(text.trim(), DETAIL_MAX_CHARS);
        let code = status.as_u16();
        if status.is_success() {
            Ok(WebhookResponse {
                status: code,
                detail: (!detail.is_empty()).then_some(detail),
            })
        } else {
            Err(WebhookFailure {
                status: Some(code),
                reason: format!("HTTP {code}"),
                detail: (!detail.is_empty()).then_some(detail),
            })
        }
    }
}

/// Webhook 发送器。`transport` 在构造时定好 10 秒超时；`host` 是面板所在
/// 主机名，写进 JSON 的 `host` 字段。
pub struct WebhookNotifier {
    transport: WebhookTransport,
    key: Arc<MasterKey>,
    host: String,
}

impl WebhookNotifier {
    pub fn new(key: Arc<MasterKey>, host: impl Into<String>) -> Self {
        Self {
            transport: WebhookTransport::new(),
            key,
            host: host.into(),
        }
    }

    /// 测试钩子：把重试间隔缩到毫秒级，不真的等 3 秒。
    #[cfg(test)]
    pub fn with_retry_delay(mut self, delay: Duration) -> Self {
        self.transport = self.transport.with_retry_delay(delay);
        self
    }

    /// 解密 `target_enc`。错误信息故意不含任何密文/明文片段。
    fn target_url(&self, rule: &AlertRuleRow) -> Result<String, String> {
        let enc = rule
            .target_enc
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "规则没有配置 webhook 地址".to_string())?;
        let blob =
            hex::decode(enc).map_err(|_| "webhook 地址密文已损坏，请重新填写".to_string())?;
        self.key
            .decrypt_str(&blob)
            .map_err(|_| "webhook 地址无法解密（主密钥可能已更换），请重新填写".to_string())
    }
}

#[async_trait]
impl Notifier for WebhookNotifier {
    async fn send(
        &self,
        rule: &AlertRuleRow,
        event: &AlertEvent,
        text: &str,
    ) -> Result<Option<String>, String> {
        let url = self.target_url(rule)?;
        let body = payload(rule, event, text, &self.host);
        self.transport
            .post_json(&url, &body)
            .await
            .map(|response| response.detail)
            .map_err(|e| e.to_string())
    }
}

/// ADR-020 决策三的 JSON 形状。字段名与示例逐一对应；`value` 为 `None`
/// 时序列化成 `null`（例如「规则已停用」没有当前值）。
pub fn payload(rule: &AlertRuleRow, event: &AlertEvent, text: &str, host: &str) -> Value {
    json!({
        "zaobot": "ZaoBot",
        "host": host,
        "rule": rule.name,
        "status": event.kind,
        "metric": rule.metric,
        "value": event.value.map(round2),
        "threshold": round2(rule.threshold),
        "duration_min": rule.duration_min,
        "started_at": event.started_at,
        "text": text,
    })
}

/// 面板主机名。取不到就用 `unknown`，不让发送路径失败。
pub fn default_host() -> String {
    sysinfo::System::host_name()
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// 两位小数：指标是从 f32 平均出来的，直接序列化会出现 93.1999969…。
pub fn round2(v: f64) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    (v * 100.0).round() / 100.0
}

/// 把 reqwest 的错误翻译成不含 URL 的事实。
///
/// **不要** `format!("{e}")`：那个字符串里有完整请求 URL（含 token）。
fn sanitize_reqwest(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "请求超时（10 秒）".into()
    } else if e.is_connect() {
        "连接失败（目标不可达或被拒绝）".into()
    } else if e.is_body() || e.is_decode() {
        "响应读取失败".into()
    } else {
        "请求失败".into()
    }
}

/// 按字符边界截断。`max` 是上限本身（截断后总长 ≤ max）。
pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::post;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn rule(target_enc: Option<String>) -> AlertRuleRow {
        AlertRuleRow {
            id: "a_test".into(),
            name: "磁盘使用率".into(),
            metric: "disk".into(),
            op: "gt".into(),
            threshold: 90.0,
            duration_min: 10,
            aggregate: "avg".into(),
            channel: "webhook".into(),
            target_enc,
            enabled: true,
            state: "firing".into(),
            pending_since: Some(1_794_999_000),
            firing_since: Some(1_794_999_600),
            last_notified_at: None,
            last_resolved_at: None,
            created_at: 1,
        }
    }

    fn enc(key: &MasterKey, url: &str) -> String {
        hex::encode(key.encrypt_str(url).unwrap())
    }

    fn event(kind: &str) -> AlertEvent {
        AlertEvent {
            kind: kind.into(),
            value: Some(93.2),
            started_at: Some(1_794_999_000),
            text: "磁盘使用率 93.2%，已持续 10 分钟（阈值 90%）".into(),
        }
    }

    /// 一个记录请求次数、前 `fail_first` 次回 500 的本地接收器。
    async fn receiver(fail_first: usize) -> (String, Arc<AtomicUsize>) {
        struct Counters {
            calls: Arc<AtomicUsize>,
            fail_first: usize,
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let counters = Arc::new(Counters {
            calls: calls.clone(),
            fail_first,
        });
        let app = Router::new().route(
            "/hook",
            post({
                let counters = counters.clone();
                move || {
                    let counters = counters.clone();
                    async move {
                        let n = counters.calls.fetch_add(1, Ordering::SeqCst);
                        if n < counters.fail_first {
                            (StatusCode::INTERNAL_SERVER_ERROR, "boom")
                        } else {
                            (StatusCode::OK, "accepted")
                        }
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/hook"), calls)
    }

    #[test]
    fn payload_matches_adr_shape() {
        let r = rule(None);
        let v = payload(&r, &event("firing"), "一句话", "FRF");
        for key in [
            "zaobot",
            "host",
            "rule",
            "status",
            "metric",
            "value",
            "threshold",
            "duration_min",
            "started_at",
            "text",
        ] {
            assert!(v.get(key).is_some(), "缺字段 {key}");
        }
        assert_eq!(v["zaobot"], "ZaoBot");
        assert_eq!(v["host"], "FRF");
        assert_eq!(v["rule"], "磁盘使用率");
        assert_eq!(v["status"], "firing");
        assert_eq!(v["metric"], "disk");
        assert_eq!(v["value"], 93.2);
        assert_eq!(v["threshold"], 90.0);
        assert_eq!(v["duration_min"], 10);
        assert_eq!(v["started_at"], 1_794_999_000i64);
        assert_eq!(v["text"], "一句话");

        // 没有当前值（例如 disabled）时 value 是 null，不是缺字段。
        let mut ev = event("disabled");
        ev.value = None;
        assert!(payload(&r, &ev, "停用", "h")["value"].is_null());
    }

    #[test]
    fn detail_truncates_to_500_chars() {
        assert_eq!(truncate_chars("abc", 500), "abc");
        let long = "x".repeat(800);
        let cut = truncate_chars(&long, DETAIL_MAX_CHARS);
        assert_eq!(cut.chars().count(), DETAIL_MAX_CHARS);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn missing_or_broken_target_is_a_clean_error() {
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let n = WebhookNotifier::new(key.clone(), "h");
        let e = event("firing");
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt.block_on(n.send(&rule(None), &e, "t")).unwrap_err();
        assert!(err.contains("没有配置"), "{err}");

        let err = rt
            .block_on(n.send(&rule(Some("zzzz".into())), &e, "t"))
            .unwrap_err();
        assert!(err.contains("损坏"), "{err}");
        assert!(!err.contains("zzzz"), "错误里不能回显密文");

        let other = MasterKey::ephemeral().unwrap();
        let err = rt
            .block_on(n.send(&rule(Some(enc(&other, "http://1.2.3.4/x"))), &e, "t"))
            .unwrap_err();
        assert!(err.contains("无法解密"), "{err}");
    }

    /// 第一次 500、重试成功：调用两次，返回截断后的响应体。
    #[tokio::test]
    async fn retries_once_then_reports_response_detail() {
        let (url, calls) = receiver(1).await;
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let n = WebhookNotifier::new(key.clone(), "h").with_retry_delay(Duration::from_millis(5));
        let detail = n
            .send(&rule(Some(enc(&key, &url))), &event("firing"), "t")
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "失败后必须重试一次");
        assert_eq!(detail.as_deref(), Some("accepted"));
    }

    /// 两次都失败：错误里不能出现 URL（token 就在路径里），重试总共两次。
    #[tokio::test]
    async fn two_failures_are_sanitized_and_leave_no_url() {
        let (url, calls) = receiver(2).await;
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let n = WebhookNotifier::new(key.clone(), "h").with_retry_delay(Duration::from_millis(5));
        let token_url = format!("{url}?token=super-secret-token");
        let err = n
            .send(&rule(Some(enc(&key, &token_url))), &event("firing"), "t")
            .await
            .unwrap_err();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(err.contains("HTTP 500"), "{err}");
        assert!(
            !err.contains("super-secret-token"),
            "错误不能带 token：{err}"
        );
        assert!(!err.contains("127.0.0.1"), "错误不能带目标地址：{err}");
    }

    /// 连接不上是可预期的失败：重试一次后返回事实，不 panic 也不回显 URL。
    #[tokio::test]
    async fn connection_failure_is_reported_without_url() {
        // 先占一个端口再放掉，保证 127.0.0.1:port 上没人监听。
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            l.local_addr().unwrap().port()
        };
        let key = Arc::new(MasterKey::ephemeral().unwrap());
        let n = WebhookNotifier::new(key.clone(), "h").with_retry_delay(Duration::from_millis(5));
        let url = format!("http://127.0.0.1:{port}/hook?token=abc");
        let err = n
            .send(&rule(Some(enc(&key, &url))), &event("firing"), "t")
            .await
            .unwrap_err();
        assert!(err.contains("连接失败"), "{err}");
        assert!(!err.contains("token=abc"), "{err}");
    }
}
