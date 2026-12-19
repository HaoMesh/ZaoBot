//! Anthropic Messages 协议客户端。
//!
//! 与 OpenAI 的四处结构性差异，全部在这里吸收，不污染上层：
//! 1. system 是顶层字段，不在 messages 里
//! 2. tool 定义用 `input_schema`，参数是对象而非字符串
//! 3. 工具结果必须包在 user message 的 `tool_result` block 里，
//!    且连续的多个结果要合并成一条 user message（否则 400）
//! 4. max_tokens 必填

use crate::client::{LlmClient, build_http, join_endpoint};
use crate::error::{LlmError, Result};
use crate::openai::truncate;
use crate::registry::ProviderConfig;
use crate::sse::SseDecoder;
use crate::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_MAX_TOKENS: u32 = 4096;

pub struct AnthropicClient {
    cfg: ProviderConfig,
    http: reqwest::Client,
}

impl AnthropicClient {
    pub fn new(cfg: ProviderConfig) -> Result<Self> {
        let http = build_http(&cfg)?;
        Ok(Self { cfg, http })
    }

    fn endpoint(&self) -> String {
        join_endpoint(&self.cfg.base_url, self.cfg.protocol.default_path())
    }

    fn request_builder(&self) -> reqwest::RequestBuilder {
        let mut rb = self
            .http
            .post(self.endpoint())
            .header("x-api-key", &self.cfg.api_key)
            .header("anthropic-version", ANTHROPIC_VERSION);
        for (k, v) in &self.cfg.extra_headers {
            rb = rb.header(k, v);
        }
        rb
    }

    fn build_body(&self, req: &ChatRequest, stream: bool) -> Value {
        let (system, messages) = to_anthropic_messages(&req.messages);
        let mut map = Map::new();
        map.insert("model".into(), json!(self.cfg.model));
        map.insert("messages".into(), json!(messages));
        map.insert(
            "max_tokens".into(),
            json!(
                req.max_tokens
                    .or(self.cfg.max_tokens)
                    .unwrap_or(DEFAULT_MAX_TOKENS)
            ),
        );
        if let Some(sys) = system {
            map.insert("system".into(), json!(sys));
        }
        if stream {
            map.insert("stream".into(), json!(true));
        }
        if !req.tools.is_empty() {
            let tools: Vec<Value> = req
                .tools
                .iter()
                .map(|t| {
                    json!({
                        "name": t.name,
                        "description": t.description,
                        "input_schema": t.schema
                    })
                })
                .collect();
            map.insert("tools".into(), json!(tools));
        }
        for (k, v) in &self.cfg.extra_body {
            map.insert(k.clone(), v.clone());
        }
        for (k, v) in &req.extra_body {
            map.insert(k.clone(), v.clone());
        }
        // 思考模式要求 temperature=1，交给用户通过 extra_body 控制，不擅自改
        if !map.contains_key("temperature") && map.get("thinking").is_none() {
            map.insert("temperature".into(), json!(req.temperature));
        }
        Value::Object(map)
    }
}

#[async_trait]
impl LlmClient for AnthropicClient {
    fn provider_name(&self) -> &str {
        &self.cfg.name
    }

    fn model(&self) -> &str {
        &self.cfg.model
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        let body = self.build_body(&req, false);
        let resp = self.request_builder().json(&body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(LlmError::Upstream {
                provider: self.cfg.name.clone(),
                status: status.as_u16(),
                body: truncate(&text, 2000),
            });
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| LlmError::Decode {
            provider: self.cfg.name.clone(),
            raw: truncate(&text, 4000),
            source: e,
        })?;
        parse_full(&self.cfg.name, v)
    }

    async fn chat_stream(
        &self,
        req: ChatRequest,
        tx: mpsc::Sender<StreamEvent>,
    ) -> Result<ChatResponse> {
        let body = self.build_body(&req, true);
        let resp = self.request_builder().json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await?;
            return Err(LlmError::Upstream {
                provider: self.cfg.name.clone(),
                status: status.as_u16(),
                body: truncate(&text, 2000),
            });
        }

        let mut stream = resp.bytes_stream();
        let mut decoder = SseDecoder::new();
        let mut content = String::new();
        let mut reasoning = String::new();
        let mut acc = ToolCallAccumulator::default();
        let mut usage = Usage::default();
        let mut finish_reason = String::new();

        while let Some(item) = stream.next().await {
            let bytes = item.map_err(|e| LlmError::Stream(e.to_string()))?;
            for frame in decoder.push(&bytes) {
                let data = frame.data.trim();
                if data.is_empty() {
                    continue;
                }
                let v: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::debug!(provider = %self.cfg.name, error = %e, "跳过无法解析的流帧");
                        continue;
                    }
                };

                let kind = v
                    .get("type")
                    .and_then(Value::as_str)
                    .or(frame.event.as_deref());
                match kind {
                    Some("error") => {
                        return Err(LlmError::Upstream {
                            provider: self.cfg.name.clone(),
                            status: 200,
                            body: truncate(&v.to_string(), 1000),
                        });
                    }
                    Some("message_start") => {
                        if let Some(u) = v
                            .pointer("/message/usage/input_tokens")
                            .and_then(Value::as_u64)
                        {
                            usage.input_tokens = u as u32;
                        }
                    }
                    Some("content_block_start") => {
                        let index = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let block = v.get("content_block").cloned().unwrap_or(Value::Null);
                        match block.get("type").and_then(Value::as_str) {
                            Some("tool_use") => {
                                let id =
                                    block.get("id").and_then(Value::as_str).unwrap_or_default();
                                let name = block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default();
                                let preview =
                                    if block.get("input").map(|i| i != &json!({})).unwrap_or(false)
                                    {
                                        Some(block.get("input").unwrap().to_string())
                                    } else {
                                        None
                                    };
                                let _ = tx
                                    .send(StreamEvent::ToolCallStart {
                                        index,
                                        id: id.to_string(),
                                        name: name.to_string(),
                                    })
                                    .await;
                                acc.push(index, Some(id), Some(name), preview.as_deref());
                            }
                            Some("thinking") => {
                                if let Some(t) = block.get("thinking").and_then(Value::as_str) {
                                    if !t.is_empty() {
                                        reasoning.push_str(t);
                                        let _ =
                                            tx.send(StreamEvent::Reasoning(t.to_string())).await;
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some("content_block_delta") => {
                        let index = v.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let delta = v.get("delta").cloned().unwrap_or(Value::Null);
                        match delta.get("type").and_then(Value::as_str) {
                            Some("text_delta") => {
                                if let Some(t) = delta.get("text").and_then(Value::as_str) {
                                    if !t.is_empty() {
                                        content.push_str(t);
                                        let _ = tx.send(StreamEvent::Text(t.to_string())).await;
                                    }
                                }
                            }
                            Some("thinking_delta") => {
                                if let Some(t) = delta.get("thinking").and_then(Value::as_str) {
                                    if !t.is_empty() {
                                        reasoning.push_str(t);
                                        let _ =
                                            tx.send(StreamEvent::Reasoning(t.to_string())).await;
                                    }
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(j) = delta.get("partial_json").and_then(Value::as_str) {
                                    if !j.is_empty() {
                                        let _ = tx
                                            .send(StreamEvent::ToolCallArgs {
                                                index,
                                                delta: j.to_string(),
                                            })
                                            .await;
                                        acc.push(index, None, None, Some(j));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    Some("message_delta") => {
                        if let Some(r) = v.pointer("/delta/stop_reason").and_then(Value::as_str) {
                            finish_reason = r.to_string();
                        }
                        if let Some(o) = v.pointer("/usage/output_tokens").and_then(Value::as_u64) {
                            usage.output_tokens = o as u32;
                        }
                    }
                    _ => {}
                }
            }
        }

        let tool_calls = acc.finish();
        if content.is_empty() && tool_calls.is_empty() {
            return Err(LlmError::EmptyResponse {
                provider: self.cfg.name.clone(),
            });
        }
        if finish_reason.is_empty() {
            finish_reason = if tool_calls.is_empty() {
                "end_turn".into()
            } else {
                "tool_use".into()
            };
        }
        let _ = tx
            .send(StreamEvent::Done {
                finish_reason: finish_reason.clone(),
            })
            .await;

        Ok(ChatResponse {
            content,
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            tool_calls,
            usage,
            finish_reason,
            raw: None,
        })
    }
}

fn to_anthropic_messages(msgs: &[Message]) -> (Option<String>, Vec<Value>) {
    let mut system_parts: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    let mut pending_tool_results: Vec<Value> = Vec::new();

    let flush = |out: &mut Vec<Value>, pending: &mut Vec<Value>| {
        if !pending.is_empty() {
            out.push(json!({ "role": "user", "content": std::mem::take(pending) }));
        }
    };

    for m in msgs {
        match m.role {
            Role::System => system_parts.push(m.content.clone()),
            Role::Tool => {
                pending_tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": m.tool_call_id.clone().unwrap_or_default(),
                    "content": m.content,
                }));
            }
            Role::Assistant => {
                flush(&mut out, &mut pending_tool_results);
                let mut blocks: Vec<Value> = Vec::new();
                if !m.content.is_empty() {
                    blocks.push(json!({ "type": "text", "text": m.content }));
                }
                for c in &m.tool_calls {
                    let input: Value =
                        serde_json::from_str(&c.arguments).unwrap_or_else(|_| json!({}));
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": c.id,
                        "name": c.name,
                        "input": input,
                    }));
                }
                if blocks.is_empty() {
                    blocks.push(json!({ "type": "text", "text": "" }));
                }
                out.push(json!({ "role": "assistant", "content": blocks }));
            }
            Role::User => {
                flush(&mut out, &mut pending_tool_results);
                out.push(
                    json!({ "role": "user", "content": [{ "type": "text", "text": m.content }] }),
                );
            }
        }
    }
    flush(&mut out, &mut pending_tool_results);

    let system = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };
    (system, out)
}

fn parse_full(provider: &str, v: Value) -> Result<ChatResponse> {
    let blocks = v
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| LlmError::Decode {
            provider: provider.into(),
            raw: truncate(&v.to_string(), 2000),
            source: serde::de::Error::custom("缺少 content 数组"),
        })?;

    let mut content = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();

    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = b.get("text").and_then(Value::as_str) {
                    content.push_str(t);
                }
            }
            Some("thinking") => {
                if let Some(t) = b.get("thinking").and_then(Value::as_str) {
                    reasoning.push_str(t);
                }
            }
            Some("tool_use") => {
                if let (Some(id), Some(name)) = (
                    b.get("id").and_then(Value::as_str),
                    b.get("name").and_then(Value::as_str),
                ) {
                    let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(ToolCall {
                        id: id.to_string(),
                        name: name.to_string(),
                        arguments: input.to_string(),
                    });
                }
            }
            _ => {}
        }
    }

    if content.is_empty() && tool_calls.is_empty() {
        return Err(LlmError::EmptyResponse {
            provider: provider.into(),
        });
    }

    let usage = Usage {
        input_tokens: v
            .pointer("/usage/input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
        output_tokens: v
            .pointer("/usage/output_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
    };

    Ok(ChatResponse {
        content,
        reasoning: if reasoning.is_empty() {
            None
        } else {
            Some(reasoning)
        },
        tool_calls,
        usage,
        finish_reason: v
            .get("stop_reason")
            .and_then(Value::as_str)
            .unwrap_or("end_turn")
            .to_string(),
        raw: Some(v),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_is_hoisted_and_tool_results_merge() {
        let msgs = vec![
            Message::system("you are ops"),
            Message::user("check disk"),
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: vec![
                    ToolCall {
                        id: "t1".into(),
                        name: "df".into(),
                        arguments: "{}".into(),
                    },
                    ToolCall {
                        id: "t2".into(),
                        name: "du".into(),
                        arguments: "{}".into(),
                    },
                ],
                tool_call_id: None,
            },
            Message::tool_result("t1", "80%"),
            Message::tool_result("t2", "12G"),
        ];
        let (system, wire) = to_anthropic_messages(&msgs);
        assert_eq!(system.as_deref(), Some("you are ops"));
        // system 不进 messages
        assert!(wire.iter().all(|m| m["role"] != "system"));
        // 两个 tool_result 合并成一条 user
        let last = wire.last().unwrap();
        assert_eq!(last["role"], "user");
        assert_eq!(last["content"].as_array().unwrap().len(), 2);
        // assistant 的 tool_use 参数是对象，不是 JSON 字符串
        assert_eq!(wire[1]["role"], "assistant");
        assert!(wire[1]["content"][0]["input"].is_object());
    }

    #[test]
    fn parses_tool_use_block() {
        let v = json!({
            "content": [
                { "type": "text", "text": "ok" },
                { "type": "tool_use", "id": "t1", "name": "site_create", "input": { "domain": "a.com" } }
            ],
            "stop_reason": "tool_use",
            "usage": { "input_tokens": 9, "output_tokens": 4 }
        });
        let r = parse_full("a", v).unwrap();
        assert_eq!(r.tool_calls.len(), 1);
        assert!(r.tool_calls[0].arguments.contains("a.com"));
        assert_eq!(r.usage.output_tokens, 4);
    }
}
