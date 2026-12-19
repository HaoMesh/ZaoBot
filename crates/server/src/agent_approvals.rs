//! 逐次审批代理：MCP 写/未知风险工具在对话中等用户点「批准」。
//!
//! 一次对话一个 `ApprovalBroker`。`AgentTools` 在真正调用连接器之前调用
//! [`ApprovalBroker::request`]，broker 通过 SSE 的发送端推 `approval_request`，
//! 然后等 `approve` / `deny` 端点（或对话取消 / 超时）。审批只存内存，
//! 进程重启即失效；事件里只有脱敏后的参数预览，完整参数不进事件、日志与审计。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use zaobot_bot::AgentEvent;
use zaobot_core::db::McpAgentTool;

/// 审批有效期。过期即按拒绝处理。
pub const APPROVAL_TTL_SECS: u64 = 120;
/// 事件里的参数预览上限（字符）。完整参数只交给连接器。
pub const APPROVAL_ARGS_MAX_CHARS: usize = 400;

/// 一次审批请求的最终结果。除批准外一律拒绝。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Approved,
    Denied,
}

/// 审批决定的内部形态。HTTP 端点只会产生 Approved / Denied；
/// Cancelled 来自对话取消。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalDecision {
    Approved,
    Denied,
    Cancelled,
}

/// `decide` 的结果。未知或已决的审批一律返回 `Unknown`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecideResult {
    Decided,
    Unknown,
}

/// 风险分类：注解为可写 → write；其它非只读（含缺少注解）→ unknown。
pub fn approval_risk(tool: &McpAgentTool) -> &'static str {
    if tool.read_only == Some(false) {
        "write"
    } else {
        "unknown"
    }
}

/// 一次对话的审批注册表。
///
/// - `sender`：SSE 事件发送端，由 `routes_agent` 在 `out_tx` 建好后 `attach`。
/// - `pending`：`ap_*` → oneshot；`decide` / `cancel_all` 在这里取走发送端。
///
/// 锁只保护表本身；事件发送先克隆发送端再 `await`，不持锁等待。
pub struct ApprovalBroker {
    sender: Mutex<Option<mpsc::Sender<AgentEvent>>>,
    pending: Mutex<HashMap<String, oneshot::Sender<ApprovalDecision>>>,
    ttl: Duration,
}

impl Default for ApprovalBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl ApprovalBroker {
    pub fn new() -> Self {
        Self::with_ttl(Duration::from_secs(APPROVAL_TTL_SECS))
    }

    fn with_ttl(ttl: Duration) -> Self {
        Self {
            sender: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            ttl,
        }
    }

    /// 由对话 handler 在 SSE 发送端建好后调用。替换旧发送端不影响已注册的审批。
    pub fn attach(&self, sender: mpsc::Sender<AgentEvent>) {
        *self.sender.lock().unwrap_or_else(|e| e.into_inner()) = Some(sender);
    }

    fn sender(&self) -> Option<mpsc::Sender<AgentEvent>> {
        self.sender
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn remove_pending(&self, id: &str) {
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
    }

    /// 注册一次审批并等待决定。发送端缺失或发送失败时直接拒绝（不产生事件）。
    pub async fn request(
        &self,
        tool: &McpAgentTool,
        spec_name: &str,
        args_preview: &str,
    ) -> ApprovalOutcome {
        let Some(sender) = self.sender() else {
            return ApprovalOutcome::Denied;
        };

        let id = format!("ap_{}", &zaobot_core::auth::generate_token()[..16]);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), tx);

        let event = AgentEvent::ApprovalRequest {
            id: id.clone(),
            tool: spec_name.to_string(),
            name: tool.tool_name.clone(),
            connector: tool.connector_name.clone(),
            risk: approval_risk(tool).to_string(),
            args: args_preview.chars().take(APPROVAL_ARGS_MAX_CHARS).collect(),
            expires_in: self.ttl.as_secs(),
        };
        if sender.send(event).await.is_err() {
            self.remove_pending(&id);
            tracing::warn!("MCP 审批事件发送失败，按拒绝处理");
            return ApprovalOutcome::Denied;
        }

        match tokio::time::timeout(self.ttl, rx).await {
            Ok(Ok(ApprovalDecision::Approved)) => {
                self.resolve(&id, "approved").await;
                ApprovalOutcome::Approved
            }
            Ok(Ok(ApprovalDecision::Denied)) => {
                self.resolve(&id, "denied").await;
                ApprovalOutcome::Denied
            }
            Ok(Ok(ApprovalDecision::Cancelled)) => {
                self.resolve(&id, "cancelled").await;
                ApprovalOutcome::Denied
            }
            // 发送端被丢弃：等价于取消，不让工具悄悄执行。
            Ok(Err(_)) => {
                self.resolve(&id, "cancelled").await;
                ApprovalOutcome::Denied
            }
            Err(_) => {
                // 超时：取走仍挂着的 oneshot，避免之后 decide 到一条死条目。
                self.remove_pending(&id);
                self.resolve(&id, "expired").await;
                ApprovalOutcome::Denied
            }
        }
    }

    /// 由 HTTP 端点调用。未知或已决（含已超时）的审批返回 `Unknown`。
    pub fn decide(&self, id: &str, decision: ApprovalDecision) -> DecideResult {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(id);
        match sender {
            Some(tx) => {
                // 接收端可能刚好超时；这不影响审批表已被消费的事实。
                let _ = tx.send(decision);
                DecideResult::Decided
            }
            None => DecideResult::Unknown,
        }
    }

    /// 对话取消时调用：取走全部待决审批并通知为 Cancelled。
    /// 每个 `request` 收到后会自己推 `approval_resolved: cancelled`。
    pub fn cancel_all(&self) {
        let drained: Vec<oneshot::Sender<ApprovalDecision>> = {
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            pending.drain().map(|(_, tx)| tx).collect()
        };
        for tx in drained {
            let _ = tx.send(ApprovalDecision::Cancelled);
        }
    }

    async fn resolve(&self, id: &str, decision: &str) {
        let Some(sender) = self.sender() else {
            return;
        };
        let event = AgentEvent::ApprovalResolved {
            id: id.to_string(),
            decision: decision.to_string(),
        };
        if sender.send(event).await.is_err() {
            tracing::warn!(approval = id, decision, "MCP 审批结果事件发送失败");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, read_only: Option<bool>) -> McpAgentTool {
        McpAgentTool {
            connector_id: "mcp_test_connector".into(),
            connector_name: "工单系统".into(),
            tool_name: name.into(),
            description: "d".into(),
            input_schema: serde_json::json!({"type": "object"}),
            read_only,
        }
    }

    async fn next_event(rx: &mut mpsc::Receiver<AgentEvent>) -> AgentEvent {
        rx.recv().await.expect("缺审批事件")
    }

    #[tokio::test]
    async fn approve_returns_approved_and_resolves() {
        let broker = std::sync::Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = mpsc::channel(4);
        broker.attach(tx);

        let task = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .request(&tool("create_issue", Some(false)), "mcp_a_create", "{}")
                    .await
            })
        };
        let AgentEvent::ApprovalRequest {
            id,
            tool: spec,
            name,
            connector,
            risk,
            args,
            expires_in,
        } = next_event(&mut rx).await
        else {
            panic!("第一个事件必须是 approval_request");
        };
        assert!(id.starts_with("ap_"), "{id}");
        assert_eq!(id.len(), 3 + 16);
        assert_eq!(spec, "mcp_a_create");
        assert_eq!(name, "create_issue", "事件要带连接器原始工具名");
        assert_eq!(connector, "工单系统");
        assert_eq!(risk, "write");
        assert_eq!(args, "{}");
        assert_eq!(expires_in, APPROVAL_TTL_SECS);

        assert_eq!(
            broker.decide(&id, ApprovalDecision::Approved),
            DecideResult::Decided
        );
        assert_eq!(task.await.unwrap(), ApprovalOutcome::Approved);
        match next_event(&mut rx).await {
            AgentEvent::ApprovalResolved {
                id: resolved_id,
                decision,
            } => {
                assert_eq!(resolved_id, id);
                assert_eq!(decision, "approved");
            }
            other => panic!("缺 approval_resolved：{other:?}"),
        }
        assert_eq!(
            broker.decide(&id, ApprovalDecision::Approved),
            DecideResult::Unknown,
            "同一个审批不能决定两次"
        );
    }

    #[tokio::test]
    async fn deny_returns_denied_and_resolves() {
        let broker = std::sync::Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = mpsc::channel(4);
        broker.attach(tx);
        let task = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .request(&tool("do_thing", None), "mcp_a_do", "{}")
                    .await
            })
        };
        let id = match next_event(&mut rx).await {
            AgentEvent::ApprovalRequest { id, risk, .. } => {
                assert_eq!(risk, "unknown", "缺少注解必须按未知风险");
                id
            }
            other => panic!("缺 approval_request：{other:?}"),
        };
        assert_eq!(
            broker.decide(&id, ApprovalDecision::Denied),
            DecideResult::Decided
        );
        assert_eq!(task.await.unwrap(), ApprovalOutcome::Denied);
        match next_event(&mut rx).await {
            AgentEvent::ApprovalResolved { decision, .. } => assert_eq!(decision, "denied"),
            other => panic!("缺 approval_resolved：{other:?}"),
        }
    }

    #[tokio::test]
    async fn timeout_returns_denied_and_emits_expired() {
        let broker = std::sync::Arc::new(ApprovalBroker::with_ttl(Duration::from_millis(30)));
        let (tx, mut rx) = mpsc::channel(4);
        broker.attach(tx);
        let task = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .request(&tool("t", Some(false)), "mcp_a_t", "{}")
                    .await
            })
        };
        let id = match next_event(&mut rx).await {
            AgentEvent::ApprovalRequest { id, .. } => id,
            other => panic!("缺 approval_request：{other:?}"),
        };
        assert_eq!(task.await.unwrap(), ApprovalOutcome::Denied);
        match next_event(&mut rx).await {
            AgentEvent::ApprovalResolved {
                id: resolved_id,
                decision,
            } => {
                assert_eq!(resolved_id, id);
                assert_eq!(decision, "expired");
            }
            other => panic!("缺 approval_resolved：{other:?}"),
        }
        assert_eq!(
            broker.decide(&id, ApprovalDecision::Approved),
            DecideResult::Unknown,
            "超时后条目必须已被取走"
        );
    }

    #[tokio::test]
    async fn cancel_all_resolves_cancelled() {
        let broker = std::sync::Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = mpsc::channel(8);
        broker.attach(tx);
        let task = {
            let broker = broker.clone();
            tokio::spawn(async move {
                broker
                    .request(&tool("one", Some(false)), "mcp_a_one", "{}")
                    .await
            })
        };
        let id = match next_event(&mut rx).await {
            AgentEvent::ApprovalRequest { id, .. } => id,
            other => panic!("缺 approval_request：{other:?}"),
        };
        broker.cancel_all();
        assert_eq!(task.await.unwrap(), ApprovalOutcome::Denied);
        match next_event(&mut rx).await {
            AgentEvent::ApprovalResolved {
                id: resolved_id,
                decision,
            } => {
                assert_eq!(resolved_id, id);
                assert_eq!(decision, "cancelled");
            }
            other => panic!("缺 approval_resolved：{other:?}"),
        }
        assert_eq!(
            broker.decide(&id, ApprovalDecision::Denied),
            DecideResult::Unknown
        );
    }

    #[tokio::test]
    async fn missing_sender_is_denied_without_events() {
        let broker = ApprovalBroker::new();
        assert_eq!(
            broker
                .request(&tool("x", Some(false)), "mcp_a_x", "{}")
                .await,
            ApprovalOutcome::Denied
        );
        assert_eq!(
            broker.decide("ap_whatever", ApprovalDecision::Approved),
            DecideResult::Unknown
        );
    }

    #[tokio::test]
    async fn closed_sender_is_denied_and_drops_the_entry() {
        let broker = ApprovalBroker::new();
        let (tx, rx) = mpsc::channel(1);
        broker.attach(tx);
        drop(rx);
        assert_eq!(
            broker
                .request(&tool("x", Some(false)), "mcp_a_x", "{}")
                .await,
            ApprovalOutcome::Denied
        );
        assert_eq!(
            broker.decide("ap_whatever", ApprovalDecision::Approved),
            DecideResult::Unknown
        );
    }

    #[tokio::test]
    async fn args_preview_is_capped_at_400_chars() {
        // `request` 的截断是防御性的；AgentTools 已经先脱敏再传预览。
        let broker = std::sync::Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = mpsc::channel(1);
        broker.attach(tx);
        let long = "参".repeat(APPROVAL_ARGS_MAX_CHARS + 20);
        let task = {
            let broker = broker.clone();
            let long = long.clone();
            tokio::spawn(async move { broker.request(&tool("x", None), "mcp_a_x", &long).await })
        };
        let (id, args) = match next_event(&mut rx).await {
            AgentEvent::ApprovalRequest { id, args, .. } => (id, args),
            other => panic!("缺 approval_request：{other:?}"),
        };
        assert_eq!(
            args.chars().count(),
            APPROVAL_ARGS_MAX_CHARS,
            "事件里的参数预览必须截断到 400 字符"
        );
        assert_eq!(
            broker.decide(&id, ApprovalDecision::Denied),
            DecideResult::Decided
        );
        assert_eq!(task.await.unwrap(), ApprovalOutcome::Denied);
    }
}
