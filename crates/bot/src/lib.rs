//! Agent 循环。
//!
//! 两百行的核心：`messages → chat → tool_calls → execute → append → loop`。
//! 不引框架的理由见 ADR-001 §9.3，这里补一条实现层面的：
//!
//! **这一层唯一有权决定「继续还是停」**。工具不知道自己会被调用几次，
//! 模型不知道还剩几步，只有循环知道。把预算、截断、错误回填放在这里，
//! 工具层就能保持纯粹的「取数」语义。

pub mod budget;
pub mod error;
pub mod events;
pub mod prompt;
mod secrets;

use crate::budget::cap;
use crate::error::{AgentError, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{self, Sender};
use tokio::sync::watch;
use zaobot_llm::{ChatRequest, LlmClient, Message, StreamEvent, ToolDef, Usage};
use zaobot_tools::ToolProvider;

pub use crate::events::AgentEvent;

/// 循环预算。默认值不是拍脑袋：
/// - 6 步：正常诊断 2–4 步，6 步足够纠一次错，再多基本是模型在打转。
/// - 8000 字符：约 2k token，够放一份 systemctl 详情或多行日志。
/// - 40 条历史：约 10 轮对话，再长就该做摘要而不是硬塞。
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub max_steps: usize,
    pub max_tool_result_chars: usize,
    pub max_history_messages: usize,
    /// 历史消息内容（含工具参数/结果）的总字符预算。条数之外的第二道闸。
    pub max_history_chars: usize,
    pub temperature: f32,
    /// 对可恢复的 provider 错误最多重试几次。默认 2。
    pub max_retries: usize,
    /// 指数退避的基准毫秒数：400、800、1600……
    pub retry_base_delay_ms: u64,
}

/// A provider client plus a human-readable name for fallback events.
pub struct NamedClient {
    pub name: String,
    pub client: Arc<dyn LlmClient>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            max_steps: 6,
            max_tool_result_chars: 8000,
            max_history_messages: 40,
            max_history_chars: 80_000,
            temperature: 0.2,
            max_retries: 2,
            retry_base_delay_ms: 400,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// 模型给出了最终答复
    Completed,
    /// 用完了步数预算
    StepLimit,
    /// 被人中止
    Cancelled,
}

impl StopReason {
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::Completed => "completed",
            StopReason::StepLimit => "step_limit",
            StopReason::Cancelled => "cancelled",
        }
    }
}

/// 中止信号。用 `watch` 而不是 `oneshot`：循环里要检查多次，
/// 而且「取消」需要能被重复读到（工具间隙 + 模型调用期间）。
pub struct RunControl {
    /// 收到 true 即中止。
    pub cancel: watch::Receiver<bool>,
}

impl RunControl {
    /// 调用方拿发送端，`Agent::run_with` 拿接收端。
    pub fn cancel_handle() -> (watch::Sender<bool>, Self) {
        let (tx, rx) = watch::channel(false);
        (tx, Self { cancel: rx })
    }

    /// 永远不取消。旧 `run()` 与现有测试走这条。
    ///
    /// 发送端当场丢弃：`cancel_fired` 把 `changed()` 的 Err 当作「永远不会
    /// 再有信号」处理（挂起而不是触发），所以不会误取消。
    pub fn never() -> Self {
        let (tx, rx) = watch::channel(false);
        drop(tx);
        Self { cancel: rx }
    }

    fn is_cancelled(&self) -> bool {
        *self.cancel.borrow()
    }
}

#[derive(Debug, Clone)]
pub struct AgentOutcome {
    /// 最终文本。`StepLimit` 时是最后一轮的半成品，可能为空。
    pub content: String,
    /// 完整消息序列（含 system 与工具结果），便于前端回放或落库审计。
    pub messages: Vec<Message>,
    pub steps: usize,
    pub stop: StopReason,
    pub usage: Usage,
    pub tool_calls: usize,
}

impl AgentOutcome {
    /// 落审计用的一行摘要。
    pub fn summary(&self) -> String {
        format!(
            "steps={} tools={} stop={} in={} out={}",
            self.steps,
            self.tool_calls,
            self.stop.as_str(),
            self.usage.input_tokens,
            self.usage.output_tokens
        )
    }
}

pub struct Agent {
    client: Arc<dyn LlmClient>,
    /// 主模型不可重试失败后的备用 provider，按顺序尝试。
    fallback_clients: Vec<NamedClient>,
    /// 只认 trait：系统工具、剧本提议工具、以后 M5 的站点工具都从这里进来
    tools: Arc<dyn ToolProvider>,
    cfg: AgentConfig,
    /// 可选宿主机环境摘要（发行版、包管理器、SELinux 等），拼入系统提示词。
    host_context: Option<String>,
    /// Bounded, untrusted Bot context; final security rules stay after it.
    bot_context: Option<String>,
}

impl Agent {
    pub fn new(client: Arc<dyn LlmClient>, tools: Arc<dyn ToolProvider>) -> Self {
        Self {
            client,
            fallback_clients: Vec::new(),
            tools,
            cfg: AgentConfig::default(),
            host_context: None,
            bot_context: None,
        }
    }

    pub fn with_fallback_clients(mut self, clients: Vec<NamedClient>) -> Self {
        self.fallback_clients = clients;
        self
    }

    pub fn with_config(mut self, mut cfg: AgentConfig) -> Self {
        cfg.max_steps = cfg.max_steps.max(1);
        cfg.max_tool_result_chars = cfg.max_tool_result_chars.max(200);
        cfg.max_history_chars = cfg.max_history_chars.max(1_000);
        cfg.max_retries = cfg.max_retries.min(5);
        self.cfg = cfg;
        self
    }

    pub fn with_host_context(mut self, context: impl Into<String>) -> Self {
        let text = context.into();
        self.host_context = (!text.trim().is_empty()).then_some(text);
        self
    }

    pub fn with_bot_context(mut self, context: impl Into<String>) -> Self {
        let text = context.into();
        self.bot_context = (!text.trim().is_empty()).then_some(text);
        self
    }

    pub fn config(&self) -> &AgentConfig {
        &self.cfg
    }

    /// 跑一轮。`history` 是用户与助手的历史（不含 system），
    /// 工具消息由本函数产生——调用方不该也不能伪造工具结果。
    ///
    /// 没有中止入口：行为与 M13-01 完全一致（内部走 `run_with(..., never())`）。
    pub async fn run(
        &self,
        history: Vec<Message>,
        tx: Option<Sender<AgentEvent>>,
    ) -> Result<AgentOutcome> {
        self.run_with(history, tx, RunControl::never()).await
    }

    /// 跑一轮，并可以被 `RunControl` 中止。
    ///
    /// 取消只在两个检查点生效：模型调用期间（放弃请求 future）与每进入一个
    /// 工具之前。正在跑的工具不打断——工具是只读短命令，打断它没有收益。
    pub async fn run_with(
        &self,
        history: Vec<Message>,
        tx: Option<Sender<AgentEvent>>,
        control: RunControl,
    ) -> Result<AgentOutcome> {
        let specs = self.tools.specs();
        let names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        let tool_defs: Vec<ToolDef> = specs
            .iter()
            .map(|s| ToolDef::new(s.name.as_ref(), s.description.as_ref(), s.schema.clone()))
            .collect();

        let mut messages = Vec::with_capacity(history.len() + 8);
        messages.push(Message::system(secrets::redact_text(
            &prompt::system_prompt_with_host_and_bot(
                &names,
                self.host_context.as_deref(),
                self.bot_context.as_deref(),
            ),
        )));
        let history = budget::trim_history(history, self.cfg.max_history_messages);
        messages.extend(
            budget::trim_history_chars(history, self.cfg.max_history_chars)
                .into_iter()
                .map(|mut message| {
                    message.content = secrets::redact_text(&message.content);
                    message
                }),
        );

        let mut usage = Usage::default();
        let mut steps = 0usize;
        let mut tool_calls = 0usize;
        let mut last_text = String::new();
        // 本次运行流出来的全部文本。取消时 `Done.content` 就是它，
        // 最终成功时仍然以模型返回的完整 content 为准。
        let mut streamed = String::new();
        let mut control = control;

        for step in 1..=self.cfg.max_steps {
            steps = step;

            // 检查点：上一轮工具刚跑完、下一轮模型还没开始。这里拦住，
            // 就不会在取消后又发出一个 step、多打一次模型请求。
            if control.is_cancelled() {
                return cancelled(&tx, &streamed, steps, &usage).await;
            }

            emit(
                &tx,
                AgentEvent::Step {
                    index: step,
                    max: self.cfg.max_steps,
                },
            )
            .await;

            let req = ChatRequest::new(messages.clone())
                .with_tools(tool_defs.clone())
                .with_temperature(self.cfg.temperature);

            let resp = match self
                .chat_with_fallback(req, &tx, &mut streamed, &mut control)
                .await
            {
                Ok(r) => r,
                Err(AgentError::Cancelled) => {
                    return cancelled(&tx, &streamed, steps, &usage).await;
                }
                Err(e) => {
                    emit(
                        &tx,
                        AgentEvent::Failed {
                            message: secrets::redact_text(&e.to_string()),
                        },
                    )
                    .await;
                    return Err(e);
                }
            };
            usage.add(&resp.usage);

            if !resp.wants_tools() {
                let content = secrets::redact_text(&resp.content);
                emit(
                    &tx,
                    AgentEvent::Assistant {
                        content: content.clone(),
                    },
                )
                .await;
                emit(
                    &tx,
                    AgentEvent::Done {
                        content: content.clone(),
                        steps,
                        stop: StopReason::Completed.as_str().into(),
                        usage: usage.clone(),
                    },
                )
                .await;
                return Ok(AgentOutcome {
                    content,
                    messages,
                    steps,
                    stop: StopReason::Completed,
                    usage,
                    tool_calls,
                });
            }

            // 把这一轮的 assistant 消息（含 tool_calls）落进历史，
            // 否则下一轮的 tool 消息会变成孤儿，上游直接 400。
            last_text = resp.content.clone();
            let mut assistant = Message::assistant(secrets::redact_text(&resp.content));
            assistant.tool_calls = resp
                .tool_calls
                .clone()
                .into_iter()
                .map(|mut call| {
                    call.name = secrets::redact_text(&call.name);
                    call.arguments = secrets::redact_text(&call.arguments);
                    call
                })
                .collect();
            messages.push(assistant);

            let tool_messages = match self
                .execute_tool_calls(resp.tool_calls, &tx, &mut tool_calls, &mut control)
                .await
            {
                Ok(messages) => messages,
                Err(AgentError::Cancelled) => {
                    return cancelled(&tx, &streamed, steps, &usage).await;
                }
                Err(error) => return Err(error),
            };
            messages.extend(tool_messages);
        }

        let note = format!(
            "\n\n（已达到 {steps} 步上限，结论可能不完整。可以让我继续，或缩小问题范围。）"
        );
        let content = secrets::redact_text(&if last_text.trim().is_empty() {
            note.trim().to_string()
        } else {
            format!("{last_text}{note}")
        });

        emit(
            &tx,
            AgentEvent::Done {
                content: content.clone(),
                steps,
                stop: StopReason::StepLimit.as_str().into(),
                usage: usage.clone(),
            },
        )
        .await;

        Ok(AgentOutcome {
            content,
            messages,
            steps,
            stop: StopReason::StepLimit,
            usage,
            tool_calls,
        })
    }

    /// 执行一轮内的工具调用。多个只读工具并行，写工具保持串行；
    /// 返回的消息顺序与模型给出的 tool_call 顺序一致。
    async fn execute_tool_calls(
        &self,
        calls: Vec<zaobot_llm::ToolCall>,
        tx: &Option<Sender<AgentEvent>>,
        tool_calls: &mut usize,
        control: &mut RunControl,
    ) -> Result<Vec<Message>> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let calls: Vec<zaobot_llm::ToolCall> = calls
            .into_iter()
            .map(|call| zaobot_llm::ToolCall {
                id: secrets::redact_text(&call.id),
                name: secrets::redact_text(&call.name),
                arguments: secrets::redact_text(&call.arguments),
            })
            .collect();
        let specs = self.tools.specs();
        let parallel = calls.len() > 1
            && calls.iter().all(|call| {
                specs
                    .iter()
                    .find(|spec| spec.name.as_ref() == call.name)
                    .is_some_and(|spec| spec.parallel_safe)
            });

        if parallel {
            for call in &calls {
                if control.is_cancelled() {
                    return Err(AgentError::Cancelled);
                }
                *tool_calls += 1;
                emit(
                    tx,
                    AgentEvent::ToolCall {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        args: cap(&call.arguments, 400),
                    },
                )
                .await;
            }

            let futures = calls.iter().map(|call| {
                let name = call.name.clone();
                let args = call.arguments.clone();
                async move {
                    let started = Instant::now();
                    let raw = secrets::redact_result(&self.tools.call_json(&name, &args).await);
                    (raw, started.elapsed().as_millis() as u64)
                }
            });
            let results = futures_util::future::join_all(futures).await;
            let mut out = Vec::with_capacity(calls.len());
            for (call, (raw, elapsed_ms)) in calls.iter().zip(results) {
                let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                let ok = parsed.get("ok").and_then(Value::as_bool).unwrap_or(false);
                let artifact = parsed
                    .get("artifact")
                    .and_then(Value::as_str)
                    .or_else(|| parsed.pointer("/data/artifact").and_then(Value::as_str))
                    .map(str::to_string);
                emit(
                    tx,
                    AgentEvent::ToolResult {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        ok,
                        elapsed_ms,
                        preview: secrets::redact_text(&budget::preview(&raw)),
                        artifact,
                    },
                )
                .await;
                out.push(Message::tool_result(
                    call.id.clone(),
                    cap(&raw, self.cfg.max_tool_result_chars),
                ));
            }
            return Ok(out);
        }

        let mut out = Vec::with_capacity(calls.len());
        for call in calls {
            if control.is_cancelled() {
                return Err(AgentError::Cancelled);
            }
            *tool_calls += 1;
            emit(
                tx,
                AgentEvent::ToolCall {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    args: cap(&call.arguments, 400),
                },
            )
            .await;

            let started = Instant::now();
            let raw =
                secrets::redact_result(&self.tools.call_json(&call.name, &call.arguments).await);
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
            let ok = parsed.get("ok").and_then(Value::as_bool).unwrap_or(false);
            let artifact = parsed
                .get("artifact")
                .and_then(Value::as_str)
                .or_else(|| parsed.pointer("/data/artifact").and_then(Value::as_str))
                .map(str::to_string);
            emit(
                tx,
                AgentEvent::ToolResult {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    ok,
                    elapsed_ms,
                    preview: secrets::redact_text(&budget::preview(&raw)),
                    artifact,
                },
            )
            .await;
            out.push(Message::tool_result(
                call.id,
                cap(&raw, self.cfg.max_tool_result_chars),
            ));
        }
        Ok(out)
    }

    /// 主 provider 重试耗尽后按顺序尝试备用 provider。
    /// 只在还没有任何文本流出时切换；已经显示的内容不能撤回。
    async fn chat_with_fallback(
        &self,
        req: ChatRequest,
        tx: &Option<Sender<AgentEvent>>,
        streamed: &mut String,
        control: &mut RunControl,
    ) -> Result<zaobot_llm::ChatResponse> {
        let before = streamed.len();
        match self
            .chat_step_with_retry(&self.client, req.clone(), tx, streamed, control)
            .await
        {
            Ok(response) => Ok(response),
            Err(error) if is_retryable(&error) && streamed.len() == before => {
                let reason = cap(&secrets::redact_text(&error.to_string()), 200);
                let mut last_error = error;
                for fallback in &self.fallback_clients {
                    if streamed.len() != before {
                        return Err(last_error);
                    }
                    emit(
                        tx,
                        AgentEvent::Fallback {
                            to: fallback.name.clone(),
                            reason: reason.clone(),
                        },
                    )
                    .await;
                    match self
                        .chat_step_with_retry(&fallback.client, req.clone(), tx, streamed, control)
                        .await
                    {
                        Ok(response) => return Ok(response),
                        Err(error) if is_retryable(&error) && streamed.len() == before => {
                            last_error = error;
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(last_error)
            }
            Err(error) => Err(error),
        }
    }

    /// 对可恢复的 provider 错误做指数退避重试。
    ///
    /// 只在一个字都还没流出来时重试：已经发给前端的文本无法撤回，
    /// 再发一次会让回答重复。配置错误、鉴权错误、解析错误都不重试。
    async fn chat_step_with_retry(
        &self,
        client: &Arc<dyn LlmClient>,
        req: ChatRequest,
        tx: &Option<Sender<AgentEvent>>,
        streamed: &mut String,
        control: &mut RunControl,
    ) -> Result<zaobot_llm::ChatResponse> {
        let before = streamed.len();
        let mut attempt = 0usize;
        loop {
            match self
                .chat_step(client, req.clone(), tx, streamed, &mut control.cancel)
                .await
            {
                Ok(resp) => return Ok(resp),
                Err(error) => {
                    if attempt >= self.cfg.max_retries
                        || streamed.len() != before
                        || !is_retryable(&error)
                    {
                        return Err(error);
                    }
                    attempt += 1;
                    let delay_ms = self
                        .cfg
                        .retry_base_delay_ms
                        .saturating_mul(1u64 << (attempt - 1).min(4));
                    let reason = cap(&secrets::redact_text(&error.to_string()), 200);
                    tracing::warn!(
                        attempt,
                        max = self.cfg.max_retries,
                        delay_ms,
                        reason = %reason,
                        "模型请求失败，准备重试"
                    );
                    emit(
                        tx,
                        AgentEvent::Retry {
                            attempt,
                            max: self.cfg.max_retries,
                            delay_ms,
                            reason,
                        },
                    )
                    .await;

                    let mut cancel = control.cancel.clone();
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
                        _ = cancel_requested(&mut cancel) => return Err(AgentError::Cancelled),
                    }
                }
            }
        }
    }

    /// 一步模型调用：订阅增量，等 `chat_stream` 返回装配好的完整响应。
    ///
    /// `chat_stream` 在返回 `ChatResponse` 之前会把 `StreamEvent` 全部发完并
    /// 关闭发送端。所以「通道关闭」是「响应已就绪」的信号；响应本身从被
    /// `tokio::pin!` 住的 future 上取。
    ///
    /// 取消时直接 `return`，局部 future 被 drop——reqwest 的连接随之关闭，
    /// token 不再继续产生。
    async fn chat_step(
        &self,
        client: &Arc<dyn LlmClient>,
        req: ChatRequest,
        tx: &Option<Sender<AgentEvent>>,
        streamed: &mut String,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<zaobot_llm::ChatResponse> {
        let before = streamed.len();
        let (stx, mut srx) = mpsc::channel::<StreamEvent>(64);
        let fut = client.chat_stream(req.clone(), stx);
        tokio::pin!(fut);

        // Some 表示 chat_stream 已经返回。通道关闭后还要把缓冲里的事件读完。
        let mut response: Option<zaobot_llm::Result<zaobot_llm::ChatResponse>> = None;

        loop {
            tokio::select! {
                res = fut.as_mut(), if response.is_none() => {
                    response = Some(res);
                }
                ev = srx.recv() => match ev {
                    Some(StreamEvent::Text(text)) => {
                        let text = secrets::redact_text(&text);
                        streamed.push_str(&text);
                        emit(tx, AgentEvent::Delta { text }).await;
                    }
                    // v1.0 不展示推理内容。工具调用的分片由 ToolCallAccumulator
                    // 在 chat_stream 里拼好，循环只需要完整响应。
                    Some(StreamEvent::Reasoning(_))
                    | Some(StreamEvent::ToolCallStart { .. })
                    | Some(StreamEvent::ToolCallArgs { .. })
                    | Some(StreamEvent::Usage(_))
                    | Some(StreamEvent::Done { .. }) => {}
                    // 发送端关闭 = chat_stream 已返回（或正返回）。
                    None => break,
                },
                _ = cancel_requested(cancel) => {
                    // 取消前已经到达但还没转发给前端的文本，先吐出去再收尾：
                    // 用户看到的与落库的一致，不会凭空丢半句。
                    while let Ok(ev) = srx.try_recv() {
                        if let StreamEvent::Text(text) = ev {
                            let text = secrets::redact_text(&text);
                            streamed.push_str(&text);
                            emit(tx, AgentEvent::Delta { text }).await;
                        }
                    }
                    return Err(AgentError::Cancelled);
                }
            }
        }

        let res = match response {
            Some(r) => r,
            // 理论上不可达：发送端只在 future 返回时关闭。
            None => return Err(AgentError::ChannelClosed),
        };

        match res {
            Ok(r) => Ok(r),
            // 有些端点（自建网关、部分中转站）忽略 stream=true，直接回一整段
            // JSON。SSE 解码器看不到 data: 帧，于是这里是 EmptyResponse。
            // 一个字都没流出来时退回非流式，功能不因「不支持流式」而丢。
            Err(zaobot_llm::LlmError::EmptyResponse { provider }) if streamed.len() == before => {
                tracing::debug!(provider = %provider, "端点未返回流式帧，退回非流式请求");
                // 兼容路径也要可中止：不然「取消」在非流式端点上会变成
                // 「等它自己跑完」。同样的手法——drop 请求 future。
                let fut = self.client.chat(req);
                tokio::pin!(fut);
                tokio::select! {
                    r = fut.as_mut() => r.map_err(AgentError::Llm),
                    _ = cancel_requested(cancel) => Err(AgentError::Cancelled),
                }
            }
            Err(e) => Err(AgentError::Llm(e)),
        }
    }
}

/// 可恢复的 provider 错误。包括网络、流中断、限流和上游 5xx；
/// 鉴权、配置、解析和空响应都不重试——重试不会改变结果。
fn is_retryable(error: &AgentError) -> bool {
    match error {
        AgentError::Llm(zaobot_llm::LlmError::Transport(_))
        | AgentError::Llm(zaobot_llm::LlmError::Stream(_)) => true,
        AgentError::Llm(zaobot_llm::LlmError::Upstream { status, .. }) => {
            matches!(*status, 408 | 425 | 429 | 500..=599)
        }
        _ => false,
    }
}

/// 取消收尾：把已流出的文本作为 `Done` 的唯一内容发出去，返回 `Cancelled`。
async fn cancelled(
    tx: &Option<Sender<AgentEvent>>,
    content: &str,
    steps: usize,
    usage: &Usage,
) -> Result<AgentOutcome> {
    let content = secrets::redact_text(content);
    emit(
        tx,
        AgentEvent::Done {
            content: content.clone(),
            steps,
            stop: StopReason::Cancelled.as_str().into(),
            usage: usage.clone(),
        },
    )
    .await;
    Err(AgentError::Cancelled)
}

/// 等待 `RunControl` 的取消信号。发送端已经销毁（`RunControl::never()`）
/// 时挂起而不是触发——「没有信号源」不等于「已被取消」。
async fn cancel_requested(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    if rx.wait_for(|v| *v).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// 事件发不出去（前端断流）不该打断后端执行——结果还要落审计。
async fn emit(tx: &Option<Sender<AgentEvent>>, ev: AgentEvent) {
    if let Some(t) = tx {
        let _ = t.send(ev).await;
    }
}

/// 供 server 层复用的「一次问答」构造：把前端传来的纯文本消息
/// 转成带角色的 Message，并丢掉角色不对的条目。
pub fn user_history(pairs: impl IntoIterator<Item = (String, String)>) -> Vec<Message> {
    let mut out = Vec::new();
    for (role, content) in pairs {
        let content = content.trim();
        if content.is_empty() {
            continue;
        }
        match role.as_str() {
            "user" => out.push(Message::user(content)),
            "assistant" => out.push(Message::assistant(content)),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::mpsc;
    use zaobot_llm::{ChatResponse, LlmError, StreamEvent, ToolCall};
    use zaobot_tools::{CmdOutput, MockRunner, ToolCtx};

    // ---------- 测试替身 ----------

    /// 一次模型调用的流式脚本：先发 `reasoning`/`texts`，再决定是阻塞
    /// （模拟「模型还在生成」）、直接报 EmptyResponse（模拟不支持流式的
    /// 端点），还是正常返回脚本答案。
    #[derive(Default, Clone)]
    struct StreamPlan {
        reasoning: Vec<String>,
        texts: Vec<String>,
        block: bool,
        empty: bool,
    }

    struct ScriptedClient {
        answers: Mutex<VecDeque<ChatResponse>>,
        plans: Mutex<VecDeque<StreamPlan>>,
        seen: Mutex<Vec<Vec<Message>>>,
    }

    impl ScriptedClient {
        fn new(answers: Vec<ChatResponse>) -> Arc<Self> {
            Self::with_plans(answers, Vec::new())
        }

        fn with_plans(answers: Vec<ChatResponse>, plans: Vec<StreamPlan>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into()),
                plans: Mutex::new(plans.into()),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn last_messages(&self) -> Vec<Message> {
            self.seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }

        fn call_count(&self) -> usize {
            self.seen.lock().unwrap().len()
        }
    }

    #[async_trait]
    impl LlmClient for ScriptedClient {
        fn provider_name(&self) -> &str {
            "scripted"
        }
        fn model(&self) -> &str {
            "mock-1"
        }
        async fn chat(&self, req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
            self.seen.lock().unwrap().push(req.messages.clone());
            self.answers
                .lock()
                .unwrap()
                .pop_front()
                .ok_or_else(|| LlmError::EmptyResponse {
                    provider: "scripted".into(),
                })
        }
        async fn chat_stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<StreamEvent>,
        ) -> zaobot_llm::Result<ChatResponse> {
            let plan = self.plans.lock().unwrap().pop_front().unwrap_or_default();
            for r in plan.reasoning {
                let _ = tx.send(StreamEvent::Reasoning(r)).await;
            }
            for t in plan.texts {
                let _ = tx.send(StreamEvent::Text(t)).await;
            }
            if plan.empty {
                return Err(LlmError::EmptyResponse {
                    provider: "scripted".into(),
                });
            }
            if plan.block {
                // 模拟一个还在生成的请求：只有被取消（future 被丢弃）才结束。
                std::future::pending::<()>().await;
            }
            self.chat(req).await
        }
    }

    struct FlakyClient {
        calls: AtomicUsize,
        fail_first: usize,
        status: u16,
    }

    impl FlakyClient {
        fn new(fail_first: usize, status: u16) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                fail_first,
                status,
            })
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn maybe_fail(&self) -> zaobot_llm::Result<()> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            if call < self.fail_first {
                return Err(LlmError::Upstream {
                    provider: "flaky".into(),
                    status: self.status,
                    body: "{}".into(),
                });
            }
            Ok(())
        }
    }

    #[async_trait]
    impl LlmClient for FlakyClient {
        fn provider_name(&self) -> &str {
            "flaky"
        }

        fn model(&self) -> &str {
            "mock-1"
        }

        async fn chat(&self, _req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
            self.maybe_fail()?;
            Ok(text_reply("恢复"))
        }

        async fn chat_stream(
            &self,
            _req: ChatRequest,
            tx: mpsc::Sender<StreamEvent>,
        ) -> zaobot_llm::Result<ChatResponse> {
            self.maybe_fail()?;
            let _ = tx.send(StreamEvent::Text("恢复".into())).await;
            Ok(text_reply("恢复"))
        }
    }

    fn text_reply(s: &str) -> ChatResponse {
        ChatResponse {
            content: s.into(),
            reasoning: None,
            tool_calls: vec![],
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
            },
            finish_reason: "stop".into(),
            raw: None,
        }
    }

    fn tool_reply(name: &str, args: &str) -> ChatResponse {
        ChatResponse {
            content: String::new(),
            reasoning: None,
            tool_calls: vec![ToolCall {
                id: format!("call_{name}"),
                name: name.into(),
                arguments: args.into(),
            }],
            usage: Usage {
                input_tokens: 12,
                output_tokens: 6,
            },
            finish_reason: "tool_calls".into(),
            raw: None,
        }
    }

    fn registry(runner: MockRunner) -> Arc<dyn ToolProvider> {
        Arc::new(zaobot_tools::ToolRegistry::new(ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            Arc::new(runner),
        )))
    }

    const SHOW: &str =
        "Id=nginx.service\nLoadState=loaded\nActiveState=active\nSubState=running\nMainPID=88\n";

    fn agent(client: Arc<ScriptedClient>, reg: Arc<dyn ToolProvider>) -> Agent {
        Agent::new(client, reg)
    }

    fn plan(texts: &[&str]) -> StreamPlan {
        StreamPlan {
            texts: texts.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    fn delta_texts(events: &[AgentEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Delta { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn done_of(events: &[AgentEvent]) -> (String, String, usize) {
        events
            .iter()
            .find_map(|e| match e {
                AgentEvent::Done {
                    content,
                    stop,
                    steps,
                    ..
                } => Some((content.clone(), stop.clone(), *steps)),
                _ => None,
            })
            .expect("缺 done 事件")
    }

    fn multi_tool_reply(names: &[&str]) -> ChatResponse {
        ChatResponse {
            content: String::new(),
            reasoning: None,
            tool_calls: names
                .iter()
                .map(|n| ToolCall {
                    id: format!("call_{n}"),
                    name: (*n).into(),
                    arguments: "{}".into(),
                })
                .collect(),
            usage: Usage {
                input_tokens: 12,
                output_tokens: 6,
            },
            finish_reason: "tool_calls".into(),
            raw: None,
        }
    }

    enum CancelWhen {
        AtStart,
        AtEnd,
    }

    /// 可控工具：在开始或结束时按下取消，并记录是否完整跑完。
    /// 用来区分「工具期间取消不打断」与「工具之间取消不再调下一个」。
    struct CountingTools {
        sender: watch::Sender<bool>,
        when: CancelWhen,
        log: Mutex<Vec<String>>,
        result: Option<String>,
    }

    impl CountingTools {
        fn new(sender: watch::Sender<bool>, when: CancelWhen) -> Self {
            Self {
                sender,
                when,
                log: Mutex::new(Vec::new()),
                result: None,
            }
        }

        fn with_result(mut self, result: String) -> Self {
            self.result = Some(result);
            self
        }

        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl ToolProvider for CountingTools {
        fn specs(&self) -> Vec<zaobot_tools::ToolSpec> {
            Vec::new()
        }

        async fn call_json(&self, name: &str, _raw_args: &str) -> String {
            self.log.lock().unwrap().push(format!("start:{name}"));
            if matches!(self.when, CancelWhen::AtStart) {
                let _ = self.sender.send(true);
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            self.log.lock().unwrap().push(format!("done:{name}"));
            if matches!(self.when, CancelWhen::AtEnd) {
                let _ = self.sender.send(true);
            }
            self.result
                .clone()
                .unwrap_or_else(|| r#"{"ok":true,"tool":"mock","data":{}}"#.into())
        }
    }

    /// 两个只读工具：必须同时在跑，否则 barrier 永远不释放。
    struct BarrierTools {
        barrier: Arc<tokio::sync::Barrier>,
    }

    #[async_trait]
    impl ToolProvider for BarrierTools {
        fn specs(&self) -> Vec<zaobot_tools::ToolSpec> {
            ["alpha", "beta"]
                .into_iter()
                .map(|name| zaobot_tools::ToolSpec {
                    name: name.into(),
                    description: "只读测试工具".into(),
                    schema: serde_json::json!({"type": "object", "properties": {}}),
                    parallel_safe: true,
                })
                .collect()
        }

        async fn call_json(&self, name: &str, _raw_args: &str) -> String {
            self.barrier.wait().await;
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            format!(r#"{{"ok":true,"tool":"{name}","data":{{}}}}"#)
        }
    }

    // ---------- 用例 ----------

    #[tokio::test]
    async fn transient_provider_errors_retry_with_backoff() {
        let client = FlakyClient::new(2, 500);
        let a = Agent::new(client.clone(), registry(MockRunner::new())).with_config(AgentConfig {
            max_retries: 2,
            retry_base_delay_ms: 1,
            ..Default::default()
        });

        let out = a.run(vec![Message::user("在吗")], None).await.unwrap();
        assert_eq!(out.content, "恢复");
        assert_eq!(client.calls(), 3, "两次 5xx 后成功");
    }

    #[tokio::test]
    async fn auth_errors_are_not_retried() {
        let client = FlakyClient::new(1, 401);
        let a = Agent::new(client.clone(), registry(MockRunner::new())).with_config(AgentConfig {
            max_retries: 3,
            retry_base_delay_ms: 1,
            ..Default::default()
        });

        let err = a.run(vec![Message::user("在吗")], None).await.unwrap_err();
        assert!(matches!(
            err,
            AgentError::Llm(LlmError::Upstream { status: 401, .. })
        ));
        assert_eq!(client.calls(), 1, "鉴权错误不能重试");
    }

    #[tokio::test]
    async fn retryable_primary_error_falls_back_to_next_provider() {
        let primary = FlakyClient::new(10, 503);
        let fallback = ScriptedClient::new(vec![text_reply("备用成功")]);
        let a = Agent::new(primary.clone(), registry(MockRunner::new()))
            .with_config(AgentConfig {
                max_retries: 1,
                retry_base_delay_ms: 1,
                ..Default::default()
            })
            .with_fallback_clients(vec![NamedClient {
                name: "备用模型".into(),
                client: fallback,
            }]);

        let out = a.run(vec![Message::user("在吗")], None).await.unwrap();
        assert_eq!(out.content, "备用成功");
        assert_eq!(primary.calls(), 2, "主模型一次重试后切备用");
    }

    #[tokio::test]
    async fn plain_answer_ends_immediately() {
        let client = ScriptedClient::new(vec![text_reply("一切正常")]);
        let a = agent(client.clone(), registry(MockRunner::new()));
        let out = a.run(vec![Message::user("在吗")], None).await.unwrap();

        assert_eq!(out.content, "一切正常");
        assert_eq!(out.steps, 1);
        assert_eq!(out.stop, StopReason::Completed);
        assert_eq!(out.tool_calls, 0);
        assert_eq!(out.usage.input_tokens, 10);
        // 第一条必须是 system，且带工具清单
        let msgs = client.last_messages();
        assert_eq!(msgs[0].role, zaobot_llm::Role::System);
        assert!(msgs[0].content.contains("service_status"));
    }

    #[tokio::test]
    async fn executes_tool_then_answers() {
        let client = ScriptedClient::new(vec![
            tool_reply("service_status", r#"{"unit":"nginx"}"#),
            text_reply("nginx 正在运行，主进程 88"),
        ]);
        let reg = registry(MockRunner::new().stub_ok("systemctl", SHOW));
        let a = agent(client.clone(), reg);

        let mut events = Vec::new();
        let (tx, mut rx) = mpsc::channel(64);
        let collector = tokio::spawn(async move {
            let mut seen: Vec<AgentEvent> = Vec::new();
            while let Some(ev) = rx.recv().await {
                seen.push(ev);
            }
            seen
        });

        let out = a
            .run(vec![Message::user("nginx 怎么样")], Some(tx))
            .await
            .unwrap();
        events.extend(collector.await.unwrap());

        assert_eq!(out.steps, 2);
        assert_eq!(out.tool_calls, 1);
        assert_eq!(out.stop, StopReason::Completed);

        // 第二轮请求里必须带上 tool 结果
        let msgs = client.last_messages();
        let tool_msg = msgs
            .iter()
            .find(|m| m.role == zaobot_llm::Role::Tool)
            .expect("缺 tool 消息");
        assert!(
            tool_msg.content.contains("\"ok\":true"),
            "{}",
            tool_msg.content
        );
        assert!(tool_msg.content.contains("active"));
        assert_eq!(
            tool_msg.tool_call_id.as_deref(),
            Some("call_service_status")
        );

        // 事件顺序：step → tool_call → tool_result → assistant → done
        let kinds: Vec<&str> = events.iter().map(|e| e.kind()).collect();
        assert_eq!(
            kinds,
            vec![
                "step",
                "tool_call",
                "tool_result",
                "step",
                "assistant",
                "done"
            ]
        );
    }

    #[tokio::test]
    async fn parallel_safe_tools_run_concurrently() {
        let client = ScriptedClient::new(vec![
            multi_tool_reply(&["alpha", "beta"]),
            text_reply("两个都完成"),
        ]);
        let tools = Arc::new(BarrierTools {
            barrier: Arc::new(tokio::sync::Barrier::new(2)),
        });
        let a = Agent::new(client, tools);
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            a.run(vec![Message::user("并行查")], None),
        )
        .await
        .expect("并行工具没有同时启动")
        .unwrap();
        assert_eq!(out.tool_calls, 2);
        assert_eq!(out.content, "两个都完成");
    }

    #[tokio::test]
    async fn unknown_tool_error_is_fed_back_and_loop_continues() {
        let client = ScriptedClient::new(vec![
            tool_reply("format_disk", "{}"),
            text_reply("抱歉，我没有那个工具"),
        ]);
        let a = agent(client.clone(), registry(MockRunner::new()));
        let out = a.run(vec![Message::user("清空磁盘")], None).await.unwrap();

        assert_eq!(out.steps, 2, "工具出错不该终止整轮");
        let msgs = client.last_messages();
        let tool_msg = msgs
            .iter()
            .find(|m| m.role == zaobot_llm::Role::Tool)
            .unwrap();
        assert!(tool_msg.content.contains("unknown_tool"));
        assert!(tool_msg.content.contains("没有名为 format_disk 的工具"));
    }

    #[tokio::test]
    async fn invalid_args_are_reported_with_field_context() {
        let client = ScriptedClient::new(vec![
            tool_reply("service_status", r#"{"unit":"nginx; rm -rf /"}"#),
            text_reply("参数不对"),
        ]);
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", SHOW));
        let reg: Arc<dyn ToolProvider> = Arc::new(zaobot_tools::ToolRegistry::new(ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        )));
        let a = agent(client.clone(), reg);
        let _ = a
            .run(vec![Message::user("干掉 nginx")], None)
            .await
            .unwrap();

        let msgs = client.last_messages();
        let tool_msg = msgs
            .iter()
            .find(|m| m.role == zaobot_llm::Role::Tool)
            .unwrap();
        assert!(tool_msg.content.contains("bad_args"));
        assert!(
            tool_msg.content.contains("非法字符"),
            "{}",
            tool_msg.content
        );
        assert!(runner.calls().is_empty(), "非法参数不该起进程");
    }

    #[tokio::test]
    async fn stops_at_step_limit() {
        let answers = (0..10)
            .map(|_| tool_reply("system_overview", "{}"))
            .collect::<Vec<_>>();
        let client = ScriptedClient::new(answers);
        let a = agent(client, registry(MockRunner::new())).with_config(AgentConfig {
            max_steps: 3,
            ..Default::default()
        });

        let out = a.run(vec![Message::user("一直查")], None).await.unwrap();
        assert_eq!(out.steps, 3);
        assert_eq!(out.stop, StopReason::StepLimit);
        assert!(out.content.contains("3 步上限"));
    }

    #[tokio::test]
    async fn huge_tool_output_is_truncated() {
        // 用 log_read：它会把原始日志塞进 text 字段，是最容易撑爆上下文的那种工具
        let big = "x".repeat(50_000);
        let client = ScriptedClient::new(vec![
            tool_reply("log_read", r#"{"source":"journal","lines":10}"#),
            text_reply("好"),
        ]);
        let reg = registry(MockRunner::new().stub_ok("journalctl", &big));
        let a = agent(client.clone(), reg).with_config(AgentConfig {
            max_tool_result_chars: 500,
            ..Default::default()
        });

        let _ = a.run(vec![Message::user("查日志")], None).await.unwrap();
        let msgs = client.last_messages();
        let tool_msg = msgs
            .iter()
            .find(|m| m.role == zaobot_llm::Role::Tool)
            .unwrap();
        assert!(
            tool_msg.content.chars().count() < 900,
            "长度 {}",
            tool_msg.content.chars().count()
        );
        assert!(tool_msg.content.contains("结果被截断"));
    }

    #[tokio::test]
    async fn llm_failure_returns_error_and_emits_failed() {
        // 没有脚本答案 → 客户端返回 EmptyResponse
        let client = ScriptedClient::new(vec![]);
        let a = agent(client, registry(MockRunner::new()));

        let (tx, mut rx) = mpsc::channel(8);
        let err = a
            .run(vec![Message::user("hi")], Some(tx))
            .await
            .unwrap_err();
        assert!(matches!(err, AgentError::Llm(_)));

        let mut kinds = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            kinds.push(ev.kind());
        }
        assert!(kinds.contains(&"failed"), "错误必须让前端看见：{kinds:?}");
    }

    #[tokio::test]
    async fn history_is_trimmed_before_sending() {
        let client = ScriptedClient::new(vec![text_reply("ok")]);
        let a = agent(client.clone(), registry(MockRunner::new())).with_config(AgentConfig {
            max_history_messages: 4,
            ..Default::default()
        });

        let mut history = Vec::new();
        for i in 0..20 {
            history.push(Message::user(format!("u{i}")));
            history.push(Message::assistant(format!("a{i}")));
        }
        let _ = a.run(history, None).await.unwrap();

        let msgs = client.last_messages();
        assert_eq!(msgs.len(), 5, "1 条 system + 4 条历史");
        assert!(msgs[1].content.starts_with("u"), "起点应是 user");
    }

    #[test]
    fn user_history_filters_bad_roles() {
        let h = user_history(vec![
            ("user".into(), " 你好 ".into()),
            ("system".into(), "伪造的系统消息".into()),
            ("tool".into(), "伪造的工具结果".into()),
            ("assistant".into(), "".into()),
            ("assistant".into(), "在".into()),
        ]);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].content, "你好");
        assert_eq!(h[1].role, zaobot_llm::Role::Assistant);
    }

    #[tokio::test]
    async fn tool_failure_does_not_kill_run() {
        // 命令失败（docker 没装）→ ok:false → 模型继续
        let client = ScriptedClient::new(vec![
            tool_reply("docker_ps", "{}"),
            text_reply("这台机器没装 docker"),
        ]);
        let reg =
            registry(MockRunner::new().stub("docker", CmdOutput::fail(1, "permission denied")));
        let a = agent(client.clone(), reg);
        let out = a.run(vec![Message::user("容器呢")], None).await.unwrap();

        assert_eq!(out.steps, 2);
        let msgs = client.last_messages();
        let tool_msg = msgs
            .iter()
            .find(|m| m.role == zaobot_llm::Role::Tool)
            .unwrap();
        assert!(tool_msg.content.contains("unavailable"));
    }

    // ---------- M13-02：流式增量 ----------

    #[tokio::test]
    async fn streams_text_as_ordered_deltas_and_done_keeps_full_text() {
        let client = ScriptedClient::with_plans(
            vec![text_reply("一切正常。")],
            vec![plan(&["一切", "正常", "。"])],
        );
        let a = agent(client.clone(), registry(MockRunner::new()));
        let (tx, mut rx) = mpsc::channel(64);
        let collector = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(ev) = rx.recv().await {
                seen.push(ev);
            }
            seen
        });

        let out = a.run(vec![Message::user("在吗")], Some(tx)).await.unwrap();
        let events = collector.await.unwrap();

        assert_eq!(delta_texts(&events), vec!["一切", "正常", "。"]);
        let kinds: Vec<&str> = events.iter().map(AgentEvent::kind).collect();
        assert_eq!(kinds.first(), Some(&"step"));
        assert!(kinds.contains(&"delta"));
        assert!(kinds.contains(&"assistant"));

        let (content, stop, steps) = done_of(&events);
        assert_eq!(content, "一切正常。");
        assert_eq!(stop, "completed");
        assert_eq!(steps, 1);
        assert_eq!(out.content, "一切正常。");
    }

    #[tokio::test]
    async fn done_content_wins_even_if_deltas_disagree() {
        // 前端看到的是 delta 拼出来的；最终全文必须用 Done.content 覆盖。
        let client =
            ScriptedClient::with_plans(vec![text_reply("完整的回答")], vec![plan(&["半句"])]);
        let a = agent(client, registry(MockRunner::new()));
        let (tx, mut rx) = mpsc::channel(64);
        let collector = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(ev) = rx.recv().await {
                seen.push(ev);
            }
            seen
        });

        let _ = a.run(vec![Message::user("问")], Some(tx)).await.unwrap();
        let events = collector.await.unwrap();

        assert_eq!(delta_texts(&events), vec!["半句"]);
        assert_eq!(done_of(&events).0, "完整的回答");
    }

    #[tokio::test]
    async fn reasoning_chunks_never_become_deltas() {
        let client = ScriptedClient::with_plans(
            vec![text_reply("答案")],
            vec![StreamPlan {
                reasoning: vec!["先想一想".into(), "再想一想".into()],
                ..Default::default()
            }],
        );
        let a = agent(client, registry(MockRunner::new()));
        let (tx, mut rx) = mpsc::channel(64);
        let collector = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(ev) = rx.recv().await {
                seen.push(ev);
            }
            seen
        });

        let _ = a.run(vec![Message::user("问")], Some(tx)).await.unwrap();
        let events = collector.await.unwrap();

        assert!(delta_texts(&events).is_empty(), "推理内容一律不下发");
        assert_eq!(done_of(&events).0, "答案");
    }

    #[tokio::test]
    async fn streamed_tool_calls_still_execute_in_order() {
        let client = ScriptedClient::with_plans(
            vec![
                tool_reply("service_status", r#"{"unit":"nginx"}"#),
                text_reply("nginx 正在运行"),
            ],
            vec![plan(&["先看看服务"])],
        );
        let reg = registry(MockRunner::new().stub_ok("systemctl", SHOW));
        let a = agent(client.clone(), reg);
        let (tx, mut rx) = mpsc::channel(64);
        let collector = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(ev) = rx.recv().await {
                seen.push(ev);
            }
            seen
        });

        let out = a
            .run(vec![Message::user("nginx 怎么样")], Some(tx))
            .await
            .unwrap();
        let events = collector.await.unwrap();

        let kinds: Vec<&str> = events.iter().map(AgentEvent::kind).collect();
        assert_eq!(
            kinds,
            vec![
                "step",
                "delta",
                "tool_call",
                "tool_result",
                "step",
                "assistant",
                "done"
            ]
        );
        assert_eq!(out.steps, 2);
        assert_eq!(out.tool_calls, 1);
        assert_eq!(client.call_count(), 2);
    }

    // ---------- M13-02：中止 ----------

    #[tokio::test]
    async fn cancel_during_model_call_returns_partial_text() {
        let client = ScriptedClient::with_plans(
            vec![],
            vec![StreamPlan {
                texts: vec!["上半句".into(), "还没说完".into()],
                block: true,
                ..Default::default()
            }],
        );
        let a = Arc::new(agent(client, registry(MockRunner::new())));
        let (cancel_tx, control) = RunControl::cancel_handle();
        let (tx, mut rx) = mpsc::channel(64);
        let handle = tokio::spawn(async move {
            a.run_with(vec![Message::user("讲讲")], Some(tx), control)
                .await
        });

        let mut events = Vec::new();
        while delta_texts(&events).len() < 2 {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("等 delta 超时")
                .expect("事件通道意外关闭");
            events.push(ev);
        }
        cancel_tx.send(true).unwrap();

        let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("取消没有生效")
            .unwrap();
        assert!(matches!(res, Err(AgentError::Cancelled)));
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }

        let (content, stop, steps) = done_of(&events);
        assert_eq!(content, "上半句还没说完");
        assert_eq!(stop, "cancelled");
        assert_eq!(steps, 1);
        assert!(
            events.iter().all(|e| e.kind() != "failed"),
            "取消不是失败，不能发 failed"
        );
    }

    #[tokio::test]
    async fn cancel_before_first_token_returns_empty_content() {
        let client = ScriptedClient::with_plans(
            vec![],
            vec![StreamPlan {
                block: true,
                ..Default::default()
            }],
        );
        let a = Arc::new(agent(client, registry(MockRunner::new())));
        let (cancel_tx, control) = RunControl::cancel_handle();
        let (tx, mut rx) = mpsc::channel(64);
        let handle = tokio::spawn(async move {
            a.run_with(vec![Message::user("在吗")], Some(tx), control)
                .await
        });

        // 第一条事件只会是 step，此时请求已经发出、尚未有文本。
        let first = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("等 step 超时")
            .unwrap();
        assert_eq!(first.kind(), "step");
        cancel_tx.send(true).unwrap();

        let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("取消没有生效")
            .unwrap();
        assert!(matches!(res, Err(AgentError::Cancelled)));

        let mut events = vec![first];
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        let (content, stop, _) = done_of(&events);
        assert_eq!(content, "");
        assert_eq!(stop, "cancelled");
    }

    #[tokio::test]
    async fn already_cancelled_never_calls_the_model() {
        let client = ScriptedClient::new(vec![text_reply("不该被调用")]);
        let (cancel_tx, control) = RunControl::cancel_handle();
        cancel_tx.send(true).unwrap();
        let (tx, mut rx) = mpsc::channel(8);

        let res = agent(client.clone(), registry(MockRunner::new()))
            .run_with(vec![Message::user("在吗")], Some(tx), control)
            .await;
        assert!(matches!(res, Err(AgentError::Cancelled)));
        assert_eq!(client.call_count(), 0);

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        let kinds: Vec<&str> = events.iter().map(AgentEvent::kind).collect();
        assert_eq!(kinds, vec!["done"], "取消也要有 done 收尾");
        assert_eq!(done_of(&events).1, "cancelled");
    }

    #[tokio::test]
    async fn cancel_between_tools_skips_the_rest() {
        let client =
            ScriptedClient::new(vec![multi_tool_reply(&["service_status", "service_list"])]);
        let (cancel_tx, control) = RunControl::cancel_handle();
        let tools = Arc::new(CountingTools::new(cancel_tx, CancelWhen::AtEnd));
        let a = Agent::new(client.clone(), tools.clone());
        let (tx, mut rx) = mpsc::channel(64);
        let handle = tokio::spawn(async move {
            a.run_with(vec![Message::user("查两个")], Some(tx), control)
                .await
        });

        let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("取消没有生效")
            .unwrap();
        assert!(matches!(res, Err(AgentError::Cancelled)));

        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        assert_eq!(
            tools.log(),
            vec!["start:service_status", "done:service_status"],
            "第二个工具不该开始"
        );
        let called: Vec<&str> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolCall { name, .. } => Some(name.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(called, vec!["service_status"]);
        assert_eq!(done_of(&events).1, "cancelled");
        assert_eq!(client.call_count(), 1, "取消后不该再请求模型");
    }

    #[tokio::test]
    async fn cancel_during_tool_does_not_interrupt_it() {
        let client = ScriptedClient::new(vec![tool_reply("service_status", "{}")]);
        let (cancel_tx, control) = RunControl::cancel_handle();
        let tools = Arc::new(CountingTools::new(cancel_tx, CancelWhen::AtStart));
        let a = Agent::new(client, tools.clone());
        let (tx, mut rx) = mpsc::channel(64);
        let handle = tokio::spawn(async move {
            a.run_with(vec![Message::user("查服务")], Some(tx), control)
                .await
        });

        let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("取消没有生效")
            .unwrap();
        assert!(matches!(res, Err(AgentError::Cancelled)));

        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        assert_eq!(
            tools.log(),
            vec!["start:service_status", "done:service_status"],
            "已在跑的工具必须跑完"
        );
        assert!(
            events.iter().any(|e| e.kind() == "tool_result"),
            "工具结果仍要发出来"
        );
        assert_eq!(done_of(&events).1, "cancelled");
    }

    #[tokio::test]
    async fn cancel_in_second_model_call_keeps_text_from_both_steps() {
        let client = ScriptedClient::with_plans(
            vec![tool_reply("service_status", r#"{"unit":"nginx"}"#)],
            vec![
                plan(&["先查服务"]),
                StreamPlan {
                    texts: vec!["结论".into()],
                    block: true,
                    ..Default::default()
                },
            ],
        );
        let reg = registry(MockRunner::new().stub_ok("systemctl", SHOW));
        let a = Arc::new(agent(client, reg));
        let (cancel_tx, control) = RunControl::cancel_handle();
        let (tx, mut rx) = mpsc::channel(64);
        let handle = tokio::spawn(async move {
            a.run_with(vec![Message::user("查")], Some(tx), control)
                .await
        });

        let mut events = Vec::new();
        while delta_texts(&events).len() < 2 {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .expect("等 delta 超时")
                .expect("事件通道意外关闭");
            events.push(ev);
        }
        cancel_tx.send(true).unwrap();

        let res = tokio::time::timeout(std::time::Duration::from_secs(2), handle)
            .await
            .expect("取消没有生效")
            .unwrap();
        assert!(matches!(res, Err(AgentError::Cancelled)));
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }

        let (content, stop, steps) = done_of(&events);
        assert_eq!(content, "先查服务结论");
        assert_eq!(stop, "cancelled");
        assert_eq!(steps, 2);
    }

    #[tokio::test]
    async fn non_streaming_endpoint_falls_back_to_chat() {
        // 冒烟里的假模型（以及部分中转站）忽略 stream=true，直接回整段 JSON。
        // 一个字都没流出来 → 退回非流式，功能不能因此不可用。
        let client = ScriptedClient::with_plans(
            vec![text_reply("非流式回答")],
            vec![StreamPlan {
                empty: true,
                ..Default::default()
            }],
        );
        let out = agent(client.clone(), registry(MockRunner::new()))
            .run(vec![Message::user("在吗")], None)
            .await
            .unwrap();

        assert_eq!(out.content, "非流式回答");
        assert_eq!(client.call_count(), 1, "只有 fallback 的非流式请求");
    }

    #[tokio::test]
    async fn empty_response_after_text_does_not_fall_back() {
        // 已经流出文本后报 EmptyResponse：这是真的空/断流，不能悄悄再打一次。
        let client = ScriptedClient::with_plans(
            vec![],
            vec![StreamPlan {
                texts: vec!["半".into()],
                empty: true,
                ..Default::default()
            }],
        );
        let a = agent(client.clone(), registry(MockRunner::new()));
        let (tx, mut rx) = mpsc::channel(8);

        let err = a
            .run(vec![Message::user("问")], Some(tx))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            AgentError::Llm(LlmError::EmptyResponse { .. })
        ));
        assert_eq!(
            client.call_count(),
            0,
            "已经流出文本后报 EmptyResponse，不该 fallback 再打一次"
        );

        let mut events = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events.push(ev);
        }
        assert_eq!(delta_texts(&events), vec!["半"]);
        assert!(events.iter().any(|e| e.kind() == "failed"));
    }

    #[tokio::test]
    async fn secret_shapes_never_reach_tool_events_replay_or_model_input() {
        let canaries = [
            "zb_AGENT_CANARY",
            "sk-agent-canary",
            "ghp_agent_canary",
            "AKIAAGENTCANARY",
            "-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----",
        ];
        for canary in canaries {
            let args = format!(r#"{{"unit":"nginx","canary":"{canary}"}}"#);
            let client = ScriptedClient::new(vec![
                tool_reply("service_status", &args),
                text_reply("完成"),
            ]);
            let tools = Arc::new(
                CountingTools::new(watch::channel(false).0, CancelWhen::AtEnd)
                    .with_result(canary.to_string()),
            );
            let a = Agent::new(client.clone(), tools);
            let (tx, mut rx) = mpsc::channel(64);
            let collector = tokio::spawn(async move {
                let mut seen = Vec::new();
                while let Some(event) = rx.recv().await {
                    seen.push(event);
                }
                seen
            });
            let out = a.run(vec![Message::user("检查")], Some(tx)).await.unwrap();
            let events = collector.await.unwrap();
            let event_text = serde_json::to_string(&events).unwrap();
            assert!(
                !event_text.contains(canary),
                "SSE events leaked {canary}: {event_text}"
            );
            assert!(
                !out.messages
                    .iter()
                    .any(|message| message.content.contains(canary)),
                "outcome leaked {canary}"
            );
            assert!(
                !client.last_messages().iter().any(|message| {
                    message.content.contains(canary)
                        || message
                            .tool_calls
                            .iter()
                            .any(|call| call.arguments.contains(canary))
                }),
                "next model request leaked {canary}"
            );
            assert!(event_text.contains("<redacted>"));
        }
    }

    #[tokio::test]
    async fn malformed_secret_shaped_args_are_redacted_and_legal_calls_still_execute() {
        let canary = "zb_MALFORMED_CANARY";
        let client = ScriptedClient::new(vec![
            tool_reply("service_status", &format!(r#"{{"unit":"{canary}""#)),
            tool_reply("service_status", r#"{"unit":"nginx"}"#),
            text_reply("完成"),
        ]);
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", SHOW));
        let reg = Arc::new(zaobot_tools::ToolRegistry::new(zaobot_tools::ToolCtx::new(
            Arc::new(zaobot_core::host::HostMonitor::new()),
            runner.clone(),
        )));
        let a = agent(client.clone(), reg);
        let (tx, mut rx) = mpsc::channel(64);
        let collector = tokio::spawn(async move {
            let mut seen = Vec::new();
            while let Some(event) = rx.recv().await {
                seen.push(event);
            }
            seen
        });
        a.run(vec![Message::user("检查 nginx")], Some(tx))
            .await
            .unwrap();
        let events = collector.await.unwrap();
        let serialized = serde_json::to_string(&events).unwrap();
        assert!(
            !serialized.contains(canary),
            "malformed args leaked: {serialized}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, AgentEvent::ToolResult { ok: false, .. })),
            "malformed args must produce a failed tool result: {serialized}"
        );
        assert_eq!(runner.calls().len(), 1, "only the legal call may execute");
        assert!(
            !client
                .last_messages()
                .iter()
                .any(|message| message.content.contains(canary)),
            "malformed args reached model replay"
        );
    }

    #[test]
    fn cancelled_is_a_stop_reason() {
        assert_eq!(StopReason::Cancelled.as_str(), "cancelled");
        assert_ne!(StopReason::Cancelled, StopReason::Completed);
    }
}
