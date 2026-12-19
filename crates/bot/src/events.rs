//! 前端可见的过程事件。
//!
//! 之所以把这些事件单独列出来，而不是让前端只拿最终答案：Agent 的可信度
//! 建立在「用户看得见它做了什么」。哪一步、调了哪个工具、参数是什么、
//! 结果对不对——全在流里，才不会给人一种「它直接改了我的机器」的恐惧。

use serde::Serialize;
use zaobot_llm::Usage;

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// 一轮开始
    Step { index: usize, max: usize },

    /// 流式文本增量。只用于展示，最终全文以 `Done.content` 为准。
    ///
    /// 不在这里做 Markdown 或任何加工——前端自己拼。拼接结果与 `Done.content`
    /// 不一致时（理论上不该发生），以 `Done` 覆盖。
    Delta { text: String },

    /// 模型请求可恢复失败，正在退避重试。
    Retry {
        /// 第几次重试，从 1 开始。
        attempt: usize,
        max: usize,
        delay_ms: u64,
        reason: String,
    },

    /// 主模型重试耗尽，正在切换到备用 provider。
    Fallback { to: String, reason: String },

    /// 决定调用工具（参数已截断，只用于展示）
    ToolCall {
        id: String,
        name: String,
        args: String,
    },

    /// 工具返回
    ToolResult {
        id: String,
        name: String,
        ok: bool,
        elapsed_ms: u64,
        /// 结果摘要，不含完整数据
        preview: String,
        /// 需要人处理的东西，例如 `draft:dr_abc123`。
        /// 前端据此渲染「去批准」卡片，而不是只给一行文字。
        #[serde(skip_serializing_if = "Option::is_none")]
        artifact: Option<String>,
    },

    /// 模型的最终文本
    Assistant { content: String },

    /// 写/未知风险 MCP 工具需要用户逐次批准。`tool` 是模型看到的规格名
    /// （`mcp_...`），`name` 是连接器原始工具名（如 `create_issue`）。
    ApprovalRequest {
        id: String,
        tool: String,
        name: String,
        connector: String,
        /// "write" | "unknown"
        risk: String,
        /// 已脱敏、截断的参数预览
        args: String,
        /// 审批有效期（秒）
        expires_in: u64,
    },

    /// 审批结束（批准、拒绝、超时或对话取消）。
    ApprovalResolved {
        id: String,
        /// "approved" | "denied" | "expired" | "cancelled"
        decision: String,
    },

    /// 结束
    Done {
        content: String,
        steps: usize,
        stop: String,
        usage: Usage,
    },

    /// 中断
    Failed { message: String },
}

impl AgentEvent {
    pub fn kind(&self) -> &'static str {
        match self {
            AgentEvent::Step { .. } => "step",
            AgentEvent::Delta { .. } => "delta",
            AgentEvent::Retry { .. } => "retry",
            AgentEvent::Fallback { .. } => "fallback",
            AgentEvent::ToolCall { .. } => "tool_call",
            AgentEvent::ToolResult { .. } => "tool_result",
            AgentEvent::Assistant { .. } => "assistant",
            AgentEvent::ApprovalRequest { .. } => "approval_request",
            AgentEvent::ApprovalResolved { .. } => "approval_resolved",
            AgentEvent::Done { .. } => "done",
            AgentEvent::Failed { .. } => "failed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn fallback_event_serializes_for_the_frontend() {
        let event = AgentEvent::Fallback {
            to: "备用模型".into(),
            reason: "上游 503".into(),
        };
        assert_eq!(event.kind(), "fallback");
        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({"type": "fallback", "to": "备用模型", "reason": "上游 503"})
        );
    }

    #[test]
    fn retry_event_serializes_for_the_frontend() {
        let event = AgentEvent::Retry {
            attempt: 1,
            max: 2,
            delay_ms: 400,
            reason: "上游 503".into(),
        };
        assert_eq!(event.kind(), "retry");
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({
                "type": "retry",
                "attempt": 1,
                "max": 2,
                "delay_ms": 400,
                "reason": "上游 503",
            })
        );
    }

    #[test]
    fn approval_events_serialize_with_the_frontend_contract() {
        let request = AgentEvent::ApprovalRequest {
            id: "ap_0123456789abcdef".into(),
            tool: "mcp_abc_create_issue".into(),
            name: "create_issue".into(),
            connector: "工单系统".into(),
            risk: "write".into(),
            args: "{\"title\":\"<redacted>\"}".into(),
            expires_in: 120,
        };
        assert_eq!(request.kind(), "approval_request");
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "type": "approval_request",
                "id": "ap_0123456789abcdef",
                "tool": "mcp_abc_create_issue",
                "name": "create_issue",
                "connector": "工单系统",
                "risk": "write",
                "args": "{\"title\":\"<redacted>\"}",
                "expires_in": 120,
            })
        );

        let resolved = AgentEvent::ApprovalResolved {
            id: "ap_0123456789abcdef".into(),
            decision: "approved".into(),
        };
        assert_eq!(resolved.kind(), "approval_resolved");
        assert_eq!(
            serde_json::to_value(&resolved).unwrap(),
            json!({
                "type": "approval_resolved",
                "id": "ap_0123456789abcdef",
                "decision": "approved",
            })
        );
    }
}
