//! 与协议无关的对话模型。
//!
//! 设计原则：这里只放「两种协议都能表达」的东西。
//! 任何 provider 私有的字段走 `extra_body` 透传，不污染公共类型。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default)]
    pub content: String,
    /// assistant 发起工具调用时填充
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// role == Tool 时，指向要回复的那次调用
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    /// 工具执行结果回填。`content` 必须是 JSON 或纯文本，长度由调用方截断。
    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: Some(call_id.into()),
        }
    }
}

/// 一次工具调用。`arguments` 保留原始 JSON 字符串，
/// 由 `tools` crate 反序列化到强类型 enum —— 校验失败即拒绝执行。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// 暴露给模型的工具定义。`schema` 由 schemars 从 Rust 类型生成，永手写。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub schema: serde_json::Value,
}

impl ToolDef {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        schema: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            schema,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
    }
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDef>,
    pub temperature: f32,
    pub max_tokens: Option<u32>,
    /// 透传给 provider 请求体的额外字段。
    /// 例：DeepSeek 的 `{"thinking": {"type": "enabled"}}`、
    /// Qwen 的 `{"enable_thinking": false}`、中转站的私有开关。
    pub extra_body: serde_json::Map<String, serde_json::Value>,
}

impl ChatRequest {
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            tools: Vec::new(),
            temperature: 0.2,
            max_tokens: None,
            extra_body: serde_json::Map::new(),
        }
    }

    pub fn with_tools(mut self, tools: Vec<ToolDef>) -> Self {
        self.tools = tools;
        self
    }

    pub fn with_temperature(mut self, t: f32) -> Self {
        self.temperature = t;
        self
    }
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub content: String,
    /// 思考模型的推理过程（DeepSeek R1 / Qwen thinking / GLM 等）。
    /// 不参与后续对话，仅供前端展示。
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    pub finish_reason: String,
    /// 原始响应，出错时用来定位是哪家实现不守规矩。
    pub raw: Option<serde_json::Value>,
}

impl ChatResponse {
    pub fn wants_tools(&self) -> bool {
        !self.tool_calls.is_empty()
    }
}

/// 流式增量。前端通过 SSE 转发，Agent 循环用它做打字机效果。
#[derive(Debug, Clone)]
pub enum StreamEvent {
    Text(String),
    Reasoning(String),
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallArgs {
        index: usize,
        delta: String,
    },
    Usage(Usage),
    Done {
        finish_reason: String,
    },
}

/// 把流式分片按 index 拼回完整工具调用。
/// OpenAI 与 Anthropic 的分片形状不同，但拼接语义一致，故共用。
#[derive(Debug, Default)]
pub struct ToolCallAccumulator {
    inner: std::collections::BTreeMap<usize, PartialToolCall>,
}

#[derive(Debug, Default)]
struct PartialToolCall {
    id: String,
    name: String,
    args: String,
}

impl ToolCallAccumulator {
    pub fn push(&mut self, index: usize, id: Option<&str>, name: Option<&str>, args: Option<&str>) {
        let entry = self.inner.entry(index).or_default();
        if let Some(id) = id {
            if !id.is_empty() {
                entry.id = id.to_string();
            }
        }
        if let Some(name) = name {
            if !name.is_empty() {
                entry.name = name.to_string();
            }
        }
        if let Some(args) = args {
            entry.args.push_str(args);
        }
    }

    pub fn finish(self) -> Vec<ToolCall> {
        self.inner
            .into_iter()
            .filter(|(_, v)| !v.name.is_empty())
            .map(|(_, v)| ToolCall {
                id: v.id,
                name: v.name,
                arguments: v.args,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulator_joins_fragmented_args() {
        let mut acc = ToolCallAccumulator::default();
        acc.push(0, Some("call_1"), Some("site_create"), Some("{\"dom"));
        acc.push(0, None, None, Some("ain\":\"a.com\"}"));
        let calls = acc.finish();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "site_create");
        assert_eq!(calls[0].arguments, "{\"domain\":\"a.com\"}");
    }

    #[test]
    fn accumulator_orders_by_index_not_arrival() {
        let mut acc = ToolCallAccumulator::default();
        acc.push(1, Some("c2"), Some("b"), Some("{}"));
        acc.push(0, Some("c1"), Some("a"), Some("{}"));
        let calls = acc.finish();
        assert_eq!(calls[0].name, "a");
        assert_eq!(calls[1].name, "b");
    }
}
