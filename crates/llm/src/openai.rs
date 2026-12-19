//! OpenAI Chat Completions 协议客户端。
//!
//! 覆盖面：OpenAI、DeepSeek、通义（compatible-mode）、Kimi、智谱、
//! 硅基流动、Groq、one-api / new-api 聚合站、vLLM、SGLang、
//! LM Studio、Ollama —— 都是同一套 `/chat/completions`。
//!
//! 容错取向：解码失败的帧跳过而不是整条流报废。
//! 中转站会插心跳、注释行、非标准字段，一次 400 就让用户丢掉整段回答
//! 是不可接受的。

use crate::client::{LlmClient, build_http, join_endpoint};
use crate::error::{LlmError, Result};
use crate::registry::ProviderConfig;
use crate::sse::SseDecoder;
use crate::types::*;
use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

pub struct OpenAiClient {
    cfg: ProviderConfig,
    http: reqwest::Client,
}

impl OpenAiClient {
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
            .bearer_auth(&self.cfg.api_key);
        for (k, v) in &self.cfg.extra_headers {
            rb = rb.header(k, v);
        }
        rb
    }

    fn build_body(&self, req: &ChatRequest, stream: bool) -> Value {
        let mut map = Map::new();
        map.insert("model".into(), json!(self.cfg.model));
        map.insert("messages".into(), json!(to_wire_messages(&req.messages)));
        map.insert("temperature".into(), json!(req.temperature));

        if let Some(mt) = req.max_tokens.or(self.cfg.max_tokens) {
            map.insert("max_tokens".into(), json!(mt));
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
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.schema
                        }
                    })
                })
                .collect();
            map.insert("tools".into(), json!(tools));
            map.insert("tool_choice".into(), json!("auto"));
        }

        // provider 级默认值先铺，请求级覆盖
        for (k, v) in &self.cfg.extra_body {
            map.insert(k.clone(), v.clone());
        }
        for (k, v) in &req.extra_body {
            map.insert(k.clone(), v.clone());
        }
        Value::Object(map)
    }

    async fn send_checked(&self, rb: reqwest::RequestBuilder, body: &Value) -> Result<String> {
        let resp = rb.json(body).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(LlmError::Upstream {
                provider: self.cfg.name.clone(),
                status: status.as_u16(),
                body: truncate(&text, 2000),
            });
        }
        Ok(text)
    }
}

#[async_trait]
impl LlmClient for OpenAiClient {
    fn provider_name(&self) -> &str {
        &self.cfg.name
    }

    fn model(&self) -> &str {
        &self.cfg.model
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        let body = self.build_body(&req, false);
        let text = self.send_checked(self.request_builder(), &body).await?;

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
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                let v: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(e) => {
                        // 心跳、注释、厂商私货——跳过，不炸整条流
                        tracing::debug!(provider = %self.cfg.name, error = %e, "跳过无法解析的流帧");
                        continue;
                    }
                };

                if let Some(err) = v.get("error") {
                    return Err(LlmError::Upstream {
                        provider: self.cfg.name.clone(),
                        status: 200,
                        body: truncate(&err.to_string(), 1000),
                    });
                }

                if let Some(u) = parse_usage(&v) {
                    usage.add(&u);
                    let _ = tx.send(StreamEvent::Usage(u)).await;
                }

                let Some(choice) = v.pointer("/choices/0") else {
                    continue;
                };

                if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                    if !fr.is_empty() {
                        finish_reason = fr.to_string();
                    }
                }

                let Some(delta) = choice.get("delta") else {
                    continue;
                };

                if let Some(c) = delta.get("content").and_then(Value::as_str) {
                    if !c.is_empty() {
                        content.push_str(c);
                        let _ = tx.send(StreamEvent::Text(c.to_string())).await;
                    }
                }
                // DeepSeek R1 / Qwen thinking / GLM 的推理字段
                if let Some(r) = delta
                    .get("reasoning_content")
                    .or_else(|| delta.get("reasoning"))
                    .and_then(Value::as_str)
                {
                    if !r.is_empty() {
                        reasoning.push_str(r);
                        let _ = tx.send(StreamEvent::Reasoning(r.to_string())).await;
                    }
                }

                if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                    for tc in calls {
                        let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let id = tc.get("id").and_then(Value::as_str);
                        let name = tc.pointer("/function/name").and_then(Value::as_str);
                        let args = tc.pointer("/function/arguments").and_then(Value::as_str);

                        if let Some(id) = id.filter(|s| !s.is_empty()) {
                            let _ = tx
                                .send(StreamEvent::ToolCallStart {
                                    index,
                                    id: id.to_string(),
                                    name: name.unwrap_or_default().to_string(),
                                })
                                .await;
                        }
                        if let Some(a) = args.filter(|s| !s.is_empty()) {
                            let _ = tx
                                .send(StreamEvent::ToolCallArgs {
                                    index,
                                    delta: a.to_string(),
                                })
                                .await;
                        }
                        acc.push(index, id, name, args);
                    }
                }
            }
        }

        if let Some(frame) = decoder.finish() {
            tracing::debug!(provider = %self.cfg.name, tail = %frame.data, "流尾部残留帧");
        }

        let tool_calls = acc.finish();
        if content.is_empty() && tool_calls.is_empty() {
            return Err(LlmError::EmptyResponse {
                provider: self.cfg.name.clone(),
            });
        }
        if finish_reason.is_empty() {
            finish_reason = if tool_calls.is_empty() {
                "stop".into()
            } else {
                "tool_calls".into()
            };
        }
        let _ = tx
            .send(StreamEvent::Done {
                finish_reason: finish_reason.clone(),
            })
            .await;

        Ok(ChatResponse {
            content,
            reasoning: non_empty(reasoning),
            tool_calls,
            usage,
            finish_reason,
            raw: None,
        })
    }
}

fn parse_full(provider: &str, v: Value) -> Result<ChatResponse> {
    let choice = v.pointer("/choices/0").ok_or_else(|| LlmError::Decode {
        provider: provider.into(),
        raw: truncate(&v.to_string(), 2000),
        source: serde::de::Error::custom("缺少 choices[0]"),
    })?;

    let msg = choice.get("message");
    let content = msg
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let reasoning = msg
        .and_then(|m| m.get("reasoning_content").or_else(|| m.get("reasoning")))
        .and_then(Value::as_str)
        .map(str::to_string);

    let tool_calls = msg
        .and_then(|m| m.get("tool_calls"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let id = c.get("id").and_then(Value::as_str)?.to_string();
                    let f = c.get("function")?;
                    let name = f.get("name").and_then(Value::as_str)?.to_string();
                    let arguments = f
                        .get("arguments")
                        .map(|a| match a {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                        .unwrap_or_else(|| "{}".into());
                    Some(ToolCall {
                        id,
                        name,
                        arguments,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if content.is_empty() && tool_calls.is_empty() {
        return Err(LlmError::EmptyResponse {
            provider: provider.into(),
        });
    }

    Ok(ChatResponse {
        content,
        reasoning: reasoning.filter(|s| !s.is_empty()),
        tool_calls,
        usage: parse_usage(&v).unwrap_or_default(),
        finish_reason: choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .unwrap_or("stop")
            .to_string(),
        raw: Some(v),
    })
}

fn parse_usage(v: &Value) -> Option<Usage> {
    let u = v.get("usage")?;
    if u.is_null() {
        return None;
    }
    let input = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0) as u32;
    let output = u
        .get("completion_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if input == 0 && output == 0 {
        return None;
    }
    Some(Usage {
        input_tokens: input,
        output_tokens: output,
    })
}

fn to_wire_messages(msgs: &[Message]) -> Vec<Value> {
    msgs.iter()
        .map(|m| match m.role {
            Role::Tool => json!({
                "role": "tool",
                "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
                "content": m.content,
            }),
            Role::Assistant if !m.tool_calls.is_empty() => json!({
                "role": "assistant",
                // 空字符串而非 null：部分国内端点不接受 null content
                "content": m.content,
                "tool_calls": m.tool_calls.iter().map(|c| json!({
                    "id": c.id,
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments }
                })).collect::<Vec<_>>(),
            }),
            Role::System => json!({ "role": "system", "content": m.content }),
            Role::User => json!({ "role": "user", "content": m.content }),
            Role::Assistant => json!({ "role": "assistant", "content": m.content }),
        })
        .collect()
}

fn non_empty(s: String) -> Option<String> {
    if s.is_empty() { None } else { Some(s) }
}

pub(crate) fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…（截断，原长 {} 字节）", &s[..end], s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> ProviderConfig {
        ProviderConfig {
            id: "t".into(),
            name: "test".into(),
            protocol: crate::registry::Protocol::OpenAi,
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: "sk-x".into(),
            model: "deepseek-chat".into(),
            temperature: 0.2,
            max_tokens: None,
            timeout_secs: 30,
            extra_body: Default::default(),
            extra_headers: vec![],
            proxy: None,
            supports_tools: None,
        }
    }

    #[test]
    fn tool_message_wire_shape() {
        let msgs = vec![
            Message::user("hi"),
            Message {
                role: Role::Assistant,
                content: String::new(),
                tool_calls: vec![ToolCall {
                    id: "c1".into(),
                    name: "f".into(),
                    arguments: "{}".into(),
                }],
                tool_call_id: None,
            },
            Message::tool_result("c1", "{\"ok\":1}"),
        ];
        let wire = to_wire_messages(&msgs);
        assert_eq!(wire[1]["tool_calls"][0]["function"]["name"], "f");
        assert_eq!(wire[2]["role"], "tool");
        assert_eq!(wire[2]["tool_call_id"], "c1");
    }

    #[test]
    fn extra_body_overrides_provider_default() {
        let client = OpenAiClient::new(cfg()).unwrap();
        let mut req = ChatRequest::new(vec![Message::user("x")]);
        req.extra_body.insert("temperature".into(), json!(0.9));
        let body = client.build_body(&req, false);
        assert_eq!(body["temperature"], 0.9);
        assert_eq!(body["model"], "deepseek-chat");
    }

    #[test]
    fn parses_full_response_with_tool_calls() {
        let v = json!({
            "model": "deepseek-chat",
            "choices": [{
                "message": {
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "site_create", "arguments": "{\"domain\":\"a.com\"}" }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 12, "completion_tokens": 7 }
        });
        let r = parse_full("t", v).unwrap();
        assert_eq!(r.tool_calls.len(), 1);
        assert_eq!(r.usage.input_tokens, 12);
        assert!(r.content.is_empty());
    }

    #[test]
    fn truncate_respects_char_boundary() {
        let s = "中文中文中文";
        let t = truncate(s, 7);
        assert!(t.starts_with('中'));
    }
}
