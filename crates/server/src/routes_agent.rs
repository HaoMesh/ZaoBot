//! Agent 对话接口（SSE）。
//!
//! 为什么用 SSE 而不是 WebSocket：这条链路是**单向**的——服务端推事件，
//! 客户端只在开头发一次请求。SSE 走普通 HTTP，能过任何反代，不需要协议升级，
//! 也不会因为面板前面挂了个 nginx 就整段失效。
//!
//! 为什么用 POST 而不是 EventSource：EventSource 只能 GET，带不了消息体，
//! 把整段对话塞进 query string 既不安全也没法看。所以前端用 fetch + 手工解析。

use crate::agent_approvals::{ApprovalBroker, ApprovalDecision, DecideResult};
use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::provider::to_llm_config;
use crate::state::{AppState, ChatApprovalEntry, ChatCancel};
use axum::Json;
use axum::extract::{Path, State};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use zaobot_bot::error::AgentError;
use zaobot_bot::{Agent, AgentEvent, RunControl};
use zaobot_core::auth::generate_token;
use zaobot_core::db::AgentMessageRow;
use zaobot_core::model::{Identity, ProviderRow};
use zaobot_tools::ToolProvider;

/// 单条消息上限。用户粘贴一整本手册进来不是我们的问题，但会烧掉预算。
const MAX_CHARS_PER_MESSAGE: usize = 8000;

/// `context` 的边界（M13-04b 契约）。超出就是参数错误，不静默截断：
/// 截断会让模型看到一半对象、前端却以为上报成功。
const MAX_CONTEXT_PAGE_CHARS: usize = 40;
const MAX_CONTEXT_OBJECTS: usize = 2;
const MAX_CONTEXT_ID_CHARS: usize = 200;
const MAX_CONTEXT_LABEL_CHARS: usize = 100;
const MAX_CONTEXT_JSON_BYTES: usize = 2 * 1024;
/// 与前端 `SELECTION_KINDS` 一致。未知 kind 不接受：拼出来的键名会误导模型。
const CONTEXT_KINDS: [&str; 4] = ["site", "run", "draft", "container"];

fn agent_config(state: &AppState) -> zaobot_bot::AgentConfig {
    zaobot_bot::AgentConfig {
        max_steps: state.settings.get_int("agent.max_steps") as usize,
        max_tool_result_chars: state.settings.get_int("agent.max_tool_result_chars") as usize,
        max_history_messages: state.settings.get_int("agent.max_history_messages") as usize,
        ..zaobot_bot::AgentConfig::default()
    }
}

/// Bot limits are ceilings: NULL inherits the current global value.
pub(crate) fn agent_config_for(
    state: &AppState,
    bot: &zaobot_core::db::BotProfileRow,
) -> zaobot_bot::AgentConfig {
    let global = agent_config(state);
    zaobot_bot::AgentConfig {
        max_steps: bot
            .max_steps
            .map(|v| v as usize)
            .unwrap_or(global.max_steps)
            .min(global.max_steps)
            .max(1),
        max_history_messages: bot
            .max_history_messages
            .map(|v| v as usize)
            .unwrap_or(global.max_history_messages)
            .min(global.max_history_messages)
            .max(1),
        max_tool_result_chars: bot
            .max_tool_result_chars
            .map(|v| v as usize)
            .unwrap_or(global.max_tool_result_chars)
            .min(global.max_tool_result_chars)
            .max(200),
        ..global
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatReq {
    /// 续写已有会话；缺省时新建会话。
    #[serde(default)]
    pub session_id: Option<String>,
    /// 本轮用户输入。缺省 `session_id` 时用它新建会话。
    #[serde(default)]
    pub message: Option<String>,
    /// 不填则用默认 provider
    #[serde(default)]
    pub provider_id: Option<String>,
    /// 页面上下文作为结构化字段传来，服务端拼给模型。
    #[serde(default)]
    pub context: Option<ChatContext>,
    /// Agent 执行权限：read / plan / bypass。缺省 read。
    #[serde(default)]
    pub permission: Option<String>,
    /// Optional persistent Bot. Missing means the user's default Bot.
    #[serde(default)]
    pub bot_id: Option<String>,
}

/// 页面上下文。只有 page / objects 两个字段，与前端 `selections` 同构。
/// `deny_unknown_fields` 让拼错的字段名变成 400，而不是被静默忽略。
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ChatContext {
    /// 页面名，≤ 40 字符。没有页面时可以缺省。
    #[serde(default)]
    pub page: Option<String>,
    /// 最多两个。顺序就是上报顺序，拼进文本时也按这个顺序。
    #[serde(default)]
    pub objects: Vec<ContextObject>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContextObject {
    /// site | run | draft | container
    pub kind: String,
    #[serde(default)]
    pub id: String,
    /// 没有时用「站点 example.com」这种默认显示名兜底。
    #[serde(default)]
    pub label: Option<String>,
}

/// 解析后的聊天请求。解析只在这里做一次，后面统一按这个结果走。
#[derive(Debug)]
pub(crate) enum ChatMode {
    Session {
        session_id: Option<String>,
        message: String,
        /// 已经过校验的页面上下文；只影响这一轮喂给模型的文本。
        context: Option<ChatContext>,
    },
}

fn parse_mode(req: ChatReq) -> ApiResult<(ChatMode, Option<String>)> {
    let provider_id = req.provider_id;
    // 空字符串按「没给」处理：前端清空输入框后可能带一个 ""。
    let session_id = req.session_id.filter(|s| !s.trim().is_empty());

    let Some(message) = req.message else {
        return Err(ApiError::BadRequest("消息不能为空".into()));
    };
    if message.trim().is_empty() {
        return Err(ApiError::BadRequest("消息不能为空".into()));
    }
    if message.chars().count() > MAX_CHARS_PER_MESSAGE {
        return Err(ApiError::BadRequest(format!(
            "message 最多 {MAX_CHARS_PER_MESSAGE} 个字符"
        )));
    }
    let context = match req.context {
        Some(context) => Some(validate_context(context)?),
        None => None,
    };
    Ok((
        ChatMode::Session {
            session_id,
            message,
            context,
        },
        provider_id,
    ))
}

/// M13-04b 的入参边界。全部在进库/进模型之前检查，错误形状与其它参数错误一致。
fn validate_context(context: ChatContext) -> ApiResult<ChatContext> {
    if let Some(page) = &context.page {
        if page.chars().count() > MAX_CONTEXT_PAGE_CHARS {
            return Err(ApiError::BadRequest(format!(
                "context.page 最多 {MAX_CONTEXT_PAGE_CHARS} 个字符"
            )));
        }
    }
    if context.objects.len() > MAX_CONTEXT_OBJECTS {
        return Err(ApiError::BadRequest(format!(
            "context.objects 最多 {MAX_CONTEXT_OBJECTS} 个"
        )));
    }
    for object in &context.objects {
        if !CONTEXT_KINDS.contains(&object.kind.as_str()) {
            return Err(ApiError::BadRequest(format!(
                "context.objects[].kind 只能是 {}",
                CONTEXT_KINDS.join("|")
            )));
        }
        if object.id.chars().count() > MAX_CONTEXT_ID_CHARS {
            return Err(ApiError::BadRequest(format!(
                "context.objects[].id 最多 {MAX_CONTEXT_ID_CHARS} 个字符"
            )));
        }
        if object
            .label
            .as_deref()
            .is_some_and(|label| label.chars().count() > MAX_CONTEXT_LABEL_CHARS)
        {
            return Err(ApiError::BadRequest(format!(
                "context.objects[].label 最多 {MAX_CONTEXT_LABEL_CHARS} 个字符"
            )));
        }
    }
    // 单字段都合上限时，总量仍可能被多字节字符撑爆（契约要求总 JSON ≤ 2 KB）。
    let bytes = serde_json::to_vec(&context)
        .map_err(|e| ApiError::BadRequest(format!("context 无法序列化：{e}")))?
        .len();
    if bytes > MAX_CONTEXT_JSON_BYTES {
        return Err(ApiError::BadRequest(format!(
            "context 最多 {MAX_CONTEXT_JSON_BYTES} 字节"
        )));
    }
    Ok(context)
}

/// 对象行括号里的键名，与前端 `SELECTION_CONTEXT_FIELDS` 逐字一致。
fn context_field(kind: &str) -> &'static str {
    match kind {
        "site" => "domain",
        "run" => "run",
        "draft" => "draft",
        "container" => "container",
        _ => "",
    }
}

fn context_kind_label(kind: &str) -> &'static str {
    match kind {
        "site" => "站点",
        "run" => "执行记录",
        "draft" => "提案",
        "container" => "容器",
        _ => "",
    }
}

/// 与前端 `defaultSelectionLabel` 相同的兜底：label 优先，其次「中文名 id」，
/// 再次 id，最后中文名。
fn context_object_label(object: &ContextObject) -> String {
    let label = object.label.as_deref().unwrap_or("").trim();
    if !label.is_empty() {
        return label.to_string();
    }
    let prefix = context_kind_label(&object.kind);
    match (prefix.is_empty(), object.id.is_empty()) {
        (false, false) => format!("{prefix} {}", object.id),
        (false, true) => prefix.to_string(),
        _ => object.id.clone(),
    }
}

/// 动态片段里出现 `<`/`>` 时换成全角，防止 label / id 伪造 `</context>`
/// 提前闭合这一块。正常域名、run id 不含尖括号，等价性不受影响。
fn context_fragment(text: &str) -> String {
    text.replace('<', "＜").replace('>', "＞")
}

/// 把结构化 context 拼成 M12-21 的 `<context>` 文本，前置到本轮用户原话之前。
///
/// 页面一行、每个对象一行。只用于这一次 `Message::user`；落库与标题仍然用原话。
fn context_message(message: &str, context: &ChatContext) -> String {
    let page = context.page.as_deref().filter(|page| !page.is_empty());
    if page.is_none() && context.objects.is_empty() {
        return message.to_string();
    }

    let mut out = String::from("<context>\n页面：");
    out.push_str(&context_fragment(page.unwrap_or("未知")));
    out.push('\n');
    for object in &context.objects {
        out.push_str("对象：");
        out.push_str(&context_fragment(&context_object_label(object)));
        let field = context_field(&object.kind);
        if !field.is_empty() && !object.id.is_empty() {
            out.push('（');
            out.push_str(field);
            out.push('=');
            out.push_str(&context_fragment(&object.id));
            out.push('）');
        }
        out.push('\n');
    }
    out.push_str("</context>\n\n");
    out.push_str(message);
    out
}

pub async fn chat(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<ChatReq>,
) -> ApiResult<impl IntoResponse> {
    // 先判模式再解析 provider：互斥错误必须是 400，不能被「还没配置模型」
    // 的另一条 400 抢先。权限值不合法同样是 400。
    let permission = crate::propose::AgentPermission::parse(req.permission.as_deref())
        .map_err(ApiError::BadRequest)?;
    let requested_bot_id = req.bot_id.clone();
    let (mode, provider_id) = parse_mode(req)?;
    let bot = match requested_bot_id.as_deref() {
        Some(id) => crate::routes_bots::owned_bot(&state, who.user_id, id)?,
        None => state.db.ensure_default_bot(who.user_id)?,
    };
    let provider_id = match (&bot.provider_id, provider_id) {
        (Some(id), _) => Some(id.clone()),
        (None, requested) => requested,
    };

    let row = match provider_id.as_deref() {
        Some(id) => state
            .db
            .get_provider(id)?
            .ok_or_else(|| ApiError::NotFound("该 provider".into()))?,
        None => state.db.default_provider()?.ok_or_else(|| {
            ApiError::BadRequest("还没有可用的模型：先到「模型」页填一个 base_url + api_key".into())
        })?,
    };

    let cfg = to_llm_config(&state, &row)?;
    let client: Arc<dyn zaobot_llm::LlmClient> = Arc::from(
        zaobot_llm::build(&cfg)
            .map_err(|e| ApiError::BadRequest(format!("provider 配置有误：{e}")))?,
    );

    run_chat(
        &state,
        &who,
        &ip,
        mode,
        permission,
        client,
        &row,
        Some(bot.id),
    )
    .await
}

/// 真正跑一轮的实现。单独抽出来是为了测试能注入脚本化的 `LlmClient`，
/// 不必起一个假模型服务；HTTP 层只负责解析 provider 与建客户端。
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_chat(
    state: &AppState,
    who: &Identity,
    ip: &str,
    mode: ChatMode,
    permission: crate::propose::AgentPermission,
    client: Arc<dyn zaobot_llm::LlmClient>,
    provider: &ProviderRow,
    bot_id: Option<String>,
) -> ApiResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>> + use<>>> {
    let session_for_write;
    let session_event: Result<Event, Infallible>;
    let bot_gate = state.bot_chat_gate.clone().lock_owned().await;
    let bot_id = bot_id.unwrap_or_else(|| zaobot_core::db::default_bot_id(who.user_id));
    let bot = crate::routes_bots::owned_bot(state, who.user_id, &bot_id)?;
    let capabilities = crate::propose::EffectiveCapabilities {
        can_propose: bot.can_propose,
        can_execute_low_risk: bot.can_execute_low_risk,
        can_execute_dangerous: bot.can_execute_dangerous,
    };
    let cfg = agent_config_for(state, &bot);

    // 每一轮请求一个 chat_id。它只用于「取消这一轮」，不是会话 id：
    // 同一个会话续写多次就有多个 chat_id，各自独立。
    let chat_id = format!("c_{}", &generate_token()[..12]);

    // 逐次审批与取消表同一个生命周期：对话一进入就注册，流结束（成功、
    // 失败、取消）由守卫一起摘掉。broker 在 provider 构造前就位，写工具
    // 不会在缺少审批路径时执行。
    let approvals = Arc::new(ApprovalBroker::new());
    state
        .chat_approvals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            chat_id.clone(),
            ChatApprovalEntry {
                user_id: who.user_id,
                bot_id: Some(bot_id.clone()),
                broker: approvals.clone(),
            },
        );
    let mut guard = ChatCancelGuard::new(
        chat_id.clone(),
        state.chat_cancels.clone(),
        state.chat_approvals.clone(),
    );

    let history = match mode {
        ChatMode::Session {
            session_id,
            message,
            context,
        } => {
            // 1. 有 session_id 就确认存在且属于当前用户；别人的会话按不存在处理。
            let (session, prior) = match session_id {
                Some(id) => {
                    let row = state
                        .db
                        .get_agent_session(&id)?
                        .ok_or_else(|| ApiError::NotFound("该会话".into()))?;
                    if row.user_id != who.user_id {
                        return Err(ApiError::NotFound("该会话".into()));
                    }
                    if row.bot_id.as_str() != bot_id {
                        return Err(ApiError::Coded {
                            status: axum::http::StatusCode::NOT_FOUND,
                            code: "bot_mismatch",
                            message: "找不到该会话".into(),
                        });
                    }
                    let prior = state.db.list_agent_messages(&id)?;
                    (row, prior)
                }
                None => {
                    let row = state.db.create_agent_session_for_bot(
                        who.user_id,
                        &message,
                        Some(&provider.id),
                        &bot_id,
                    )?;
                    (row, Vec::new())
                }
            };

            // 2. 持久会话准入：Web 与 v1 共用 client_session_active，
            //    不能只靠内存 chat_cancels，否则两个通道可以并发写同一会话。
            //    bot_chat_gate 仍握在手里；任何返回错误都会让 guard 释放。
            let web_run_id = format!("web:{chat_id}");
            match state.db.acquire_web_client_session_active(
                &session.id,
                who.user_id,
                &bot_id,
                &web_run_id,
                zaobot_playbook::time::now_secs(),
            )? {
                zaobot_core::db::ClientActiveOutcome::Acquired => {
                    guard.set_web_lock(session.id.clone(), web_run_id, state.db.clone());
                }
                zaobot_core::db::ClientActiveOutcome::Busy { active_run_id } => {
                    return Err(ApiError::Coded {
                        status: axum::http::StatusCode::CONFLICT,
                        code: "session_run_active",
                        message: format!("该会话已有进行中的运行（{active_run_id}）"),
                    });
                }
                zaobot_core::db::ClientActiveOutcome::NotFound => {
                    return Err(ApiError::NotFound("该会话".into()));
                }
            }

            // 3. 先落用户消息，再开流：这一轮确实发生过，模型失败也保留。
            state
                .db
                .append_agent_message(&session.id, "user", &message)?;

            // 4. 历史 = 库里最近 N 条 + 这一条。N 来自设置。
            let max_hist = cfg.max_history_messages;
            let mut prior = prior;
            if prior.len() > max_hist {
                prior = prior.split_off(prior.len() - max_hist);
            }
            let mut history = rows_to_history(prior);
            // 5. 喂给模型的这一条带上下文；落库与标题在上面已经用原话。
            //    拼装只发生在本轮，库里仍只有原话，所以下一轮不会重复堆叠。
            let model_message = match &context {
                Some(context) => context_message(&message, context),
                None => message,
            };
            history.push(zaobot_llm::Message::user(model_message));

            // 6. 传输层的会话帧：告诉前端「这条流属于哪个会话」。
            //    它不进 AgentEvent，旧前端不认识这个 type，会直接忽略。
            let payload = json!({
                "type": "session",
                "id": session.id,
                "bot_id": &bot_id,
                "chat_id": &chat_id,
                "title": session.title,
            });
            session_event = Ok(Event::default().event("agent").data(payload.to_string()));
            session_for_write = session;

            history
        }
    };

    // 每个持久会话自动拥有一台独立云电脑；已有则复用，只确保运行与工具
    // 发现。失败只告警，聊天继续（工具门控另有 session 过滤兜底）。
    // 放在释放全局 bot_chat_gate 之后：首次启动最多等 20 秒健康检查，
    // 但不能让其它 Bot 的对话跟着排队。
    let session_scope = Some(session_for_write.id.clone());

    // Agent 拿到的工具集 = 7 个系统只读工具 + 4 个 Agent 工具。
    // 后者只读数据库/站点目录，或者只写提案表，都不碰系统；
    // 真正执行仍然要人点批准。
    let provider_tools: Arc<dyn zaobot_tools::ToolProvider> = Arc::new(
        crate::propose::AgentTools::new(
            state.tools.clone(),
            state.db.clone(),
            state.engine.clone(),
            who.username.clone(),
            state.cfg.data_dir.clone(),
            permission,
            state.run_gate.clone(),
        )
        .with_bot_policy(Some(bot_id.clone()), capabilities)
        .with_mcp(who.user_id, state.key.clone())
        .with_session(session_scope)
        .with_approvals(approvals.clone())
        .with_updates_cache(state.updates_cache.clone())
        .with_inventory(state.inventory.clone())
        .with_sys_root(state.sys_root.clone()),
    );
    let memories = state
        .db
        .list_bot_memories(who.user_id, &bot_id)?
        .into_iter()
        .map(|m| (m.title, m.content))
        .collect::<Vec<_>>();
    // 只注入已启用的知识文档；知识库全局共用，不区分 Bot。
    let knowledge = state
        .db
        .list_knowledge(who.user_id)?
        .into_iter()
        .filter(|k| k.enabled)
        .map(|k| (k.title, k.content))
        .collect::<Vec<_>>();
    let bot_context =
        zaobot_bot::prompt::bot_context_section(&bot.instructions, &memories, &knowledge);
    let agent = Agent::new(client, provider_tools)
        .with_fallback_clients(crate::provider::fallback_clients(state, &provider.id))
        .with_config(cfg)
        .with_bot_context(bot_context);

    // 取消表：流还没结束就必须已经在表里，否则前端拿到 session 帧后
    // 立刻点停止会 404。守卫在任务收尾时移除（成功、失败、取消都走它）。
    let (cancel_tx, control) = RunControl::cancel_handle();
    state
        .chat_cancels
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            chat_id.clone(),
            ChatCancel {
                sender: cancel_tx,
                user_id: who.user_id,
                bot_id: Some(bot_id.clone()),
                session_id: Some(session_for_write.id.clone()),
            },
        );
    // The active registration above is the commit point. Archive/delete take
    // the same gate, see it, and return 409; neither management operation nor
    // unrelated chats wait for the model call to finish.
    drop(bot_gate);

    if let Err(error) = state
        .computers
        .ensure_session_computer_async(
            who.user_id,
            &bot_id,
            &session_for_write.id,
            &session_for_write.title,
        )
        .await
    {
        tracing::warn!(
            session_id = %session_for_write.id,
            error = %error.message(),
            "会话云电脑准备失败，对话继续"
        );
    }

    let (agent_tx, mut agent_rx) = mpsc::channel::<AgentEvent>(64);
    // SSE 用的通道与 Agent 的通道分开：中间一层 relay 要能先看到事件
    // （取消时把 Done.content 记下来落库），而不管前端有没有在收。
    let (out_tx, mut out_rx) = mpsc::channel::<AgentEvent>(64);
    // 审批事件与对话事件走同一条 SSE 通道；必须在 agent 任务启动前接上，
    // 否则第一个写工具调用会因「没有发送端」被直接拒绝。
    approvals.attach(out_tx.clone());
    // 留一个发送端在自己手里：等助手消息与审计都写完再 drop，
    // 流的结束就意味着「这一轮的库操作已经完成」。
    let out_keep = out_tx.clone();

    let tap = Arc::new(Mutex::new(StreamTap::default()));
    let relay = tokio::spawn({
        let tap = tap.clone();
        async move {
            while let Some(ev) = agent_rx.recv().await {
                {
                    let mut t = tap.lock().unwrap_or_else(|e| e.into_inner());
                    match &ev {
                        AgentEvent::Delta { text } => t.deltas.push_str(text),
                        AgentEvent::Done { content, .. } => t.done = Some(content.clone()),
                        _ => {}
                    }
                }
                // 前端断开也要继续把流读完：取消时的文本仍要落库。
                let _ = out_tx.send(ev).await;
            }
        }
    });

    let db = state.db.clone();
    let user_id = who.user_id;
    let username = who.username.clone();
    let ip = ip.to_string();
    let provider_name = provider.name.clone();
    let bot_id_for_audit = bot_id.clone();
    let msg_count = history.len();

    tokio::spawn(async move {
        let result = agent.run_with(history, Some(agent_tx), control).await;
        // relay 把 Agent 发出的事件全部看过一遍之后才返回；此时 tap 才是完整的。
        let _ = relay.await;
        let streamed = {
            let t = tap.lock().unwrap_or_else(|e| e.into_inner());
            t.done.clone().unwrap_or_else(|| t.deltas.clone())
        };

        let (action, detail) = match &result {
            Ok(outcome) => {
                if !outcome.content.trim().is_empty() {
                    if let Err(e) = db.append_agent_message(
                        &session_for_write.id,
                        "assistant",
                        &outcome.content,
                    ) {
                        tracing::warn!(error = %e, "助手消息落库失败");
                    }
                }
                (
                    "agent_chat",
                    format!(
                        "{} | msgs={} | {}",
                        provider_name,
                        msg_count,
                        outcome.summary()
                    ),
                )
            }
            Err(AgentError::Cancelled) => {
                // 半截回答也留进历史：用户看到的与下一轮模型看到的一致。
                // 内容为空（一个字都没流出来）时不落空消息。
                if !streamed.trim().is_empty() {
                    if let Err(e) =
                        db.append_agent_message(&session_for_write.id, "assistant", &streamed)
                    {
                        tracing::warn!(error = %e, "中止时的助手消息落库失败");
                    }
                }
                (
                    "agent_chat_cancelled",
                    format!("{provider_name} | msgs={msg_count} | stop=cancelled"),
                )
            }
            Err(e) => ("agent_chat_failed", format!("{provider_name} | {e}")),
        };
        let detail = format!("{detail} | bot={bot_id_for_audit}");
        if let Err(e) = db.audit(
            Some(user_id),
            Some(&username),
            Some(&ip),
            action,
            Some(&detail),
        ) {
            tracing::warn!(error = %e, "对话审计写入失败");
        }
        // 先摘掉取消表，再关流：客户端看到流结束时，表里已经没有这一条。
        drop(guard);
        drop(out_keep);
    });

    let events = futures_util::stream::poll_fn(move |cx| out_rx.poll_recv(cx)).map(|ev| {
        let data = serde_json::to_string(&ev)
            .unwrap_or_else(|_| json!({"type": "failed", "message": "事件序列化失败"}).to_string());
        Ok::<_, Infallible>(Event::default().event("agent").data(data))
    });

    let stream = futures_util::stream::iter([session_event]).chain(events);
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

/// relay 在转发事件的同时记下「取消时要落库的文本」。
#[derive(Default)]
struct StreamTap {
    done: Option<String>,
    deltas: String,
}

/// 在飞对话的清理守卫。不写在成功分支里——取消、失败、panic 都要移除。
/// 取消表与审批表必须同进同出：残留的审批入口会让端点答应一个已结束的对话。
struct ChatCancelGuard {
    id: String,
    cancels: Arc<Mutex<HashMap<String, ChatCancel>>>,
    approvals: Arc<Mutex<HashMap<String, ChatApprovalEntry>>>,
    /// Web 有会话时登记的持久准入锁；释放按 (session, run) 精确匹配。
    web_lock: Option<(String, String, zaobot_core::Db)>,
}

impl ChatCancelGuard {
    fn new(
        id: String,
        cancels: Arc<Mutex<HashMap<String, ChatCancel>>>,
        approvals: Arc<Mutex<HashMap<String, ChatApprovalEntry>>>,
    ) -> Self {
        Self {
            id,
            cancels,
            approvals,
            web_lock: None,
        }
    }

    fn set_web_lock(&mut self, session_id: String, run_id: String, db: zaobot_core::Db) {
        self.web_lock = Some((session_id, run_id, db));
    }
}

impl Drop for ChatCancelGuard {
    fn drop(&mut self) {
        if let Some((session_id, run_id, db)) = &self.web_lock {
            if let Err(e) = db.release_client_session_active(session_id, run_id) {
                tracing::warn!(error = %e, session_id, run_id, "Web 会话准入锁释放失败");
            }
        }
        self.cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
        let entry = self
            .approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
        // 还有待决审批时一并取消，不让工具任务空等到 TTL。
        if let Some(entry) = entry {
            entry.broker.cancel_all();
        }
    }
}

/// 取消一轮对话。只有发起者能取消自己的；别人的 id 按不存在处理。
fn cancel_chat_in(
    state: &AppState,
    user_id: i64,
    chat_id: &str,
    bot_id: Option<&str>,
) -> ApiResult<()> {
    let broker = {
        let table = state.chat_cancels.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = table.get(chat_id) else {
            return Err(ApiError::NotFound("该对话".into()));
        };
        if entry.user_id != user_id || (bot_id.is_some() && entry.bot_id.as_deref() != bot_id) {
            return Err(ApiError::NotFound("该对话".into()));
        }
        // 接收端已经被丢弃（任务恰好在收尾）时也按「已经跑完」处理。
        entry
            .sender
            .send(true)
            .map_err(|_| ApiError::NotFound("该对话".into()))?;
        drop(table);
        state
            .chat_approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(chat_id)
            .map(|entry| entry.broker.clone())
    };
    // 取锁之后才取消：cancel_all 只发 oneshot，不做 IO，但不在锁里做更稳。
    if let Some(broker) = broker {
        broker.cancel_all();
    }
    Ok(())
}

/// `POST /api/bot/chat/{chat_id}/cancel`
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelReq {
    pub bot_id: Option<String>,
}

pub async fn cancel_chat(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(chat_id): Path<String>,
    body: Option<Json<CancelReq>>,
) -> ApiResult<Json<Value>> {
    cancel_chat_in(
        &state,
        who.user_id,
        &chat_id,
        body.as_ref().and_then(|Json(r)| r.bot_id.as_deref()),
    )?;
    Ok(Json(json!({ "ok": true })))
}

/// `POST /api/bot/chat/{chat_id}/approve`
///
/// 对一次写/未知风险 MCP 工具调用做出决定。`approval_id` 来自 SSE 的
/// `approval_request` 事件；`bot_id` 与取消接口同语义（可选，跨 Bot 按不存在处理）。
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApproveReq {
    pub approval_id: String,
    pub decision: String,
    #[serde(default)]
    pub bot_id: Option<String>,
}

pub async fn approve_chat(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    Path(chat_id): Path<String>,
    Json(req): Json<ApproveReq>,
) -> ApiResult<Json<Value>> {
    let decision = match req.decision.trim().to_ascii_lowercase().as_str() {
        "approve" => ApprovalDecision::Approved,
        "deny" => ApprovalDecision::Denied,
        _ => {
            return Err(ApiError::BadRequest(
                "decision 只能是 approve 或 deny".into(),
            ));
        }
    };
    let broker = {
        let table = state
            .chat_approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(entry) = table.get(&chat_id) else {
            return Err(ApiError::NotFound("该对话".into()));
        };
        // 与取消同语义：别人的对话、别的 Bot 的对决都按不存在处理。
        if entry.user_id != who.user_id || (req.bot_id.is_some() && entry.bot_id != req.bot_id) {
            return Err(ApiError::NotFound("该对话".into()));
        }
        entry.broker.clone()
    };
    match broker.decide(&req.approval_id, decision) {
        DecideResult::Decided => Ok(Json(json!({ "ok": true }))),
        // 未知、已决、已超时：不泄露是哪种情况。
        DecideResult::Unknown => Err(ApiError::NotFound("该审批".into())),
    }
}

/// 库里的消息转成模型历史。角色在建表时就限制了，这里再走一次
/// `user_history` 的过滤，防御的是手工改库。
fn rows_to_history(rows: Vec<AgentMessageRow>) -> Vec<zaobot_llm::Message> {
    zaobot_bot::user_history(rows.into_iter().map(|m| (m.role, m.content)))
}

/// 工具清单。给前端做调试面板，也给用户一个「它到底能做什么」的明确答案。
pub async fn tools(State(state): State<AppState>, AuthUser(who): AuthUser) -> impl IntoResponse {
    let provider = crate::propose::AgentTools::new(
        state.tools.clone(),
        state.db.clone(),
        state.engine.clone(),
        who.username,
        state.cfg.data_dir.clone(),
        crate::propose::AgentPermission::Bypass,
        state.run_gate.clone(),
    )
    .with_updates_cache(state.updates_cache.clone())
    .with_inventory(state.inventory.clone())
    .with_sys_root(state.sys_root.clone());
    let specs = provider.specs();
    let items: Vec<Value> = specs
        .iter()
        .map(|s| {
            json!({
                "name": s.name.as_ref(),
                "description": s.description.as_ref(),
                "schema": s.schema,
            })
        })
        .collect();

    Json(json!({
        // Global capability directory, not a Bot authorization decision.
        "scope": "global_catalog",
        "direct_writes": true,
        "can_propose": false,
        "permission_modes": [
            { "id": "read", "label": "只读", "description": "只有观测工具，不能执行剧本。" },
            { "id": "plan", "label": "计划", "description": "直接执行低风险剧本（非危险、无敏感参数、无需再认证）；危险 / 敏感 / 再认证剧本只能生成提案。" },
            { "id": "bypass", "label": "绕过权限", "description": "可以执行全部剧本，包括危险剧本。面板以 root 运行，风险由使用者承担。" },
        ],
        "notice": "这是全局能力目录，不代表当前 Bot 可用。实际权限由请求模式与 Bot 上限求交；每次真实执行都会写执行记录与审计。",
        "count": items.len(),
        "tools": items,
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 设置里的 `agent.max_steps` 必须真的传到循环里：`step` 事件的 `max` 是它。
    #[tokio::test]
    async fn step_budget_comes_from_settings() {
        use async_trait::async_trait;
        use std::collections::BTreeMap;
        use tokio::sync::mpsc;
        use zaobot_llm::{ChatRequest, ChatResponse, LlmClient, Message, StreamEvent, Usage};

        struct NoTools;
        #[async_trait]
        impl ToolProvider for NoTools {
            fn specs(&self) -> Vec<zaobot_tools::ToolSpec> {
                Vec::new()
            }
            async fn call_json(&self, _name: &str, _args: &str) -> String {
                "{}".into()
            }
        }

        struct OneAnswer;
        #[async_trait]
        impl LlmClient for OneAnswer {
            fn provider_name(&self) -> &str {
                "scripted"
            }
            fn model(&self) -> &str {
                "mock"
            }
            async fn chat(&self, _req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
                Ok(ChatResponse {
                    content: "好了".into(),
                    reasoning: None,
                    tool_calls: Vec::new(),
                    usage: Usage {
                        input_tokens: 1,
                        output_tokens: 1,
                    },
                    finish_reason: "stop".into(),
                    raw: None,
                })
            }
            async fn chat_stream(
                &self,
                req: ChatRequest,
                _tx: mpsc::Sender<StreamEvent>,
            ) -> zaobot_llm::Result<ChatResponse> {
                self.chat(req).await
            }
        }

        let cfg = zaobot_core::config::test_config("agent_settings");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let state = crate::state::AppState::for_test(cfg, db);
        state
            .settings
            .update(&BTreeMap::from([(
                "agent.max_steps".to_string(),
                "3".to_string(),
            )]))
            .unwrap();

        let (tx, mut rx) = mpsc::channel(16);
        let agent =
            Agent::new(Arc::new(OneAnswer), Arc::new(NoTools)).with_config(agent_config(&state));
        agent
            .run(vec![Message::user("在吗")], Some(tx))
            .await
            .unwrap();

        let mut max = None;
        while let Ok(ev) = rx.try_recv() {
            if let AgentEvent::Step { max: m, .. } = ev {
                max = Some(m);
            }
        }
        assert_eq!(max, Some(3), "step 事件的 max 应来自设置");
    }

    // ---------- M13-01：会话持久化 ----------

    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tokio::sync::watch;
    use zaobot_llm::{ChatRequest, ChatResponse, LlmClient, LlmError, StreamEvent, Usage};

    pub(crate) struct ScriptedClient {
        answers: Mutex<VecDeque<zaobot_llm::Result<ChatResponse>>>,
        plans: Mutex<VecDeque<StreamPlan>>,
        seen: Mutex<Vec<Vec<zaobot_llm::Message>>>,
    }

    #[derive(Default, Clone)]
    struct StreamPlan {
        texts: Vec<String>,
        /// 发完增量后挂起，模拟「模型还在生成」；只有 future 被丢弃才结束。
        block: bool,
        /// 模拟结束。
        empty: bool,
        /// 增量发出去之后通知测试：可以安全地按取消键了。
        started: Option<Arc<tokio::sync::Notify>>,
    }

    impl ScriptedClient {
        pub(crate) fn new(answers: Vec<zaobot_llm::Result<ChatResponse>>) -> Arc<Self> {
            Self::with_plans(answers, Vec::new())
        }

        fn with_plans(
            answers: Vec<zaobot_llm::Result<ChatResponse>>,
            plans: Vec<StreamPlan>,
        ) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers.into()),
                plans: Mutex::new(plans.into()),
                seen: Mutex::new(Vec::new()),
            })
        }

        fn last_messages(&self) -> Vec<zaobot_llm::Message> {
            self.seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        }
    }

    #[async_trait]
    impl LlmClient for ScriptedClient {
        fn provider_name(&self) -> &str {
            "scripted"
        }
        fn model(&self) -> &str {
            "mock"
        }
        async fn chat(&self, req: ChatRequest) -> zaobot_llm::Result<ChatResponse> {
            self.seen.lock().unwrap().push(req.messages.clone());
            self.answers.lock().unwrap().pop_front().unwrap_or_else(|| {
                Err(LlmError::EmptyResponse {
                    provider: "scripted".into(),
                })
            })
        }
        async fn chat_stream(
            &self,
            req: ChatRequest,
            tx: mpsc::Sender<StreamEvent>,
        ) -> zaobot_llm::Result<ChatResponse> {
            let plan = self.plans.lock().unwrap().pop_front().unwrap_or_default();
            for t in plan.texts {
                let _ = tx.send(StreamEvent::Text(t)).await;
            }
            if let Some(n) = &plan.started {
                n.notify_one();
            }
            if plan.empty {
                return Err(LlmError::EmptyResponse {
                    provider: "scripted".into(),
                });
            }
            if plan.block {
                std::future::pending::<()>().await;
            }
            self.chat(req).await
        }
    }

    fn answer(text: &str) -> ChatResponse {
        ChatResponse {
            content: text.into(),
            reasoning: None,
            tool_calls: Vec::new(),
            usage: Usage {
                input_tokens: 3,
                output_tokens: 2,
            },
            finish_reason: "stop".into(),
            raw: None,
        }
    }

    fn chat_state(tag: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(tag);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        db.create_user("admin", "h", false).unwrap();
        db.ensure_default_bot(1).unwrap();
        AppState::for_test(cfg, db)
    }

    fn chat_who() -> Identity {
        Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        }
    }

    pub(crate) fn chat_provider() -> ProviderRow {
        ProviderRow {
            id: "p_x".into(),
            name: "假模型".into(),
            protocol: "openai".into(),
            base_url: "http://127.0.0.1:1".into(),
            api_key_enc: Vec::new(),
            model: "mock".into(),
            temperature: 0.2,
            max_tokens: None,
            timeout_secs: 1,
            extra_body: "{}".into(),
            extra_headers: "[]".into(),
            proxy: None,
            supports_tools: Some(false),
            is_default: true,
            created_at: 0,
        }
    }

    fn req(message: Option<&str>, session_id: Option<&str>) -> ChatReq {
        ChatReq {
            session_id: session_id.map(str::to_string),
            message: message.map(str::to_string),
            provider_id: None,
            context: None,
            permission: None,
            bot_id: None,
        }
    }

    // ---------- M13-04b：新协议携带页面上下文 ----------

    fn object(kind: &str, id: &str, label: &str) -> ContextObject {
        ContextObject {
            kind: kind.into(),
            id: id.into(),
            label: Some(label.into()),
        }
    }

    fn context(page: &str, objects: Vec<ContextObject>) -> ChatContext {
        ChatContext {
            page: Some(page.into()),
            objects,
        }
    }

    fn session_req_with(message: &str, session_id: Option<&str>, context: ChatContext) -> ChatReq {
        ChatReq {
            session_id: session_id.map(str::to_string),
            message: Some(message.into()),
            provider_id: None,
            context: Some(context),
            permission: None,
            bot_id: None,
        }
    }

    /// 把 SSE 响应体拆成 JSON 事件。`keep-alive` 注释行没有 data，自然被丢掉。
    async fn collect_events(resp: impl IntoResponse) -> Vec<Value> {
        let bytes = axum::body::to_bytes(resp.into_response().into_body(), usize::MAX)
            .await
            .unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        let mut out = Vec::new();
        for block in text.split("\n\n") {
            let data: String = block
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(str::trim)
                .collect();
            if data.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(&data) {
                out.push(v);
            }
        }
        out
    }

    async fn run_new(
        state: &AppState,
        who: &Identity,
        message: &str,
        session_id: Option<&str>,
        client: Arc<ScriptedClient>,
    ) -> ApiResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>> + use<>>> {
        let (mode, _) = parse_mode(req(Some(message), session_id))?;
        run_chat(
            state,
            who,
            "127.0.0.1",
            mode,
            crate::propose::AgentPermission::Bypass,
            client,
            &chat_provider(),
            None,
        )
        .await
    }

    /// 与 `run_new` 相同，但请求体可带 context。
    async fn run_mode(
        state: &AppState,
        who: &Identity,
        request: ChatReq,
        client: Arc<ScriptedClient>,
    ) -> ApiResult<Sse<impl futures_util::Stream<Item = Result<Event, Infallible>> + use<>>> {
        let permission =
            crate::propose::AgentPermission::parse(request.permission.as_deref()).unwrap();
        let (mode, _) = parse_mode(request)?;
        run_chat(
            state,
            who,
            "127.0.0.1",
            mode,
            permission,
            client,
            &chat_provider(),
            None,
        )
        .await
    }

    #[test]
    fn mode_requires_a_message_in_the_new_shape() {
        let err = parse_mode(req(None, Some("s_ab12cd34ef56"))).unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(m) if m.contains("消息不能为空")));
        let err = parse_mode(req(Some("   "), None)).unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(m) if m.contains("消息不能为空")));
    }

    #[test]
    fn oversized_message_is_rejected_not_silently_truncated() {
        let long = "字".repeat(MAX_CHARS_PER_MESSAGE + 1);
        let err = parse_mode(req(Some(&long), None)).unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(m) if m.contains("8000")));
        // 边界值恰好 8000 可以过
        let exact = "字".repeat(MAX_CHARS_PER_MESSAGE);
        assert!(parse_mode(req(Some(&exact), None)).is_ok());
    }

    #[tokio::test]
    async fn new_mode_stream_starts_with_session_event() {
        let state = chat_state("agent_session_evt");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("好了"))]);
        let resp = run_new(&state, &who, "磁盘快满了吗？", None, client)
            .await
            .unwrap();
        let events = collect_events(resp).await;

        assert_eq!(events[0]["type"], "session", "{events:?}");
        let id = events[0]["id"].as_str().unwrap();
        assert!(id.starts_with("s_"), "{id}");
        assert_eq!(id.len(), 14, "s_ + 12 hex");
        assert_eq!(events[0]["title"], "磁盘快满了吗？");
        assert!(
            events.iter().skip(1).all(|e| e["type"] != "session"),
            "session 帧只能有一条，且在第一位"
        );
        // 后面仍是原来的事件序列
        assert_eq!(events[1]["type"], "step");
        assert_eq!(events.last().unwrap()["type"], "done");
    }

    #[tokio::test]
    async fn session_chat_creates_and_reuses_one_session_computer() {
        let state = chat_state("agent_session_computer");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("好了"))]);
        let resp = run_new(&state, &who, "磁盘快满了吗？", None, client)
            .await
            .unwrap();
        let events = collect_events(resp).await;
        let session_id = events[0]["id"].as_str().unwrap().to_string();

        let computer = state
            .db
            .get_computer_by_session(1, &session_id)
            .unwrap()
            .expect("新会话必须自动创建云电脑");
        assert_eq!(computer.name, "对话 · 磁盘快满了吗？");
        assert_eq!(computer.bot_id.as_deref(), Some("bot_default_1"));
        // 启动在后台任务里完成；FakeRuntime 下很快，轮询等它到 running。
        let mut status = computer.status.clone();
        for _ in 0..50 {
            if status == "running" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            status = state
                .db
                .get_computer_by_session(1, &session_id)
                .unwrap()
                .map(|row| row.status)
                .unwrap_or_default();
        }
        assert_eq!(status, "running", "自动启动（FakeRuntime，后台任务）");

        let client = ScriptedClient::new(vec![Ok(answer("还在"))]);
        let resp = run_new(&state, &who, "再看一眼", Some(&session_id), client)
            .await
            .unwrap();
        collect_events(resp).await;
        let for_session = state
            .db
            .list_computers(1)
            .unwrap()
            .into_iter()
            .filter(|row| row.session_id.as_deref() == Some(session_id.as_str()))
            .count();
        assert_eq!(for_session, 1, "同一会话只能有一台电脑");
    }

    #[tokio::test]
    async fn new_session_persists_user_then_assistant() {
        let state = chat_state("agent_persist");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("磁盘还有 12G"))]);
        let resp = run_new(&state, &who, "磁盘快满了吗？", None, client)
            .await
            .unwrap();
        let events = collect_events(resp).await;
        let id = events[0]["id"].as_str().unwrap().to_string();

        let sessions = state.db.list_agent_sessions(1, 10).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, id);
        assert_eq!(sessions[0].title, "磁盘快满了吗？");
        assert_eq!(sessions[0].provider_id.as_deref(), Some("p_x"));
        assert_eq!(sessions[0].message_count, 2);

        let msgs = state.db.list_agent_messages(&id).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!((msgs[0].seq, msgs[0].role.as_str()), (1, "user"));
        assert_eq!(msgs[0].content, "磁盘快满了吗？");
        assert_eq!((msgs[1].seq, msgs[1].role.as_str()), (2, "assistant"));
        assert_eq!(msgs[1].content, "磁盘还有 12G");
    }

    #[tokio::test]
    async fn existing_session_gets_db_history_plus_new_message() {
        let state = chat_state("agent_history");
        let who = chat_who();
        let s = state
            .db
            .create_agent_session(1, "旧会话", Some("p_x"))
            .unwrap();
        state
            .db
            .append_agent_message(&s.id, "user", "旧问题")
            .unwrap();
        state
            .db
            .append_agent_message(&s.id, "assistant", "旧回答")
            .unwrap();

        let client = ScriptedClient::new(vec![Ok(answer("新回答"))]);
        let resp = run_new(&state, &who, "新问题", Some(&s.id), client.clone())
            .await
            .unwrap();
        let events = collect_events(resp).await;
        assert_eq!(events[0]["id"], s.id, "续写要沿用同一个会话 id");

        let seen = client.last_messages();
        let texts: Vec<&str> = seen.iter().map(|m| m.content.as_str()).collect();
        assert!(texts.contains(&"旧问题"), "{texts:?}");
        assert!(texts.contains(&"旧回答"), "{texts:?}");
        assert!(texts.contains(&"新问题"), "{texts:?}");

        let msgs = state.db.list_agent_messages(&s.id).unwrap();
        assert_eq!(msgs.len(), 4, "旧两条 + 新 user + 新 assistant");
        assert_eq!(
            msgs.iter().map(|m| m.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(msgs[3].content, "新回答");
    }

    #[tokio::test]
    async fn unknown_session_returns_404_without_touching_db() {
        let state = chat_state("agent_404");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("不会用到"))]);
        let err = run_new(&state, &who, "你好", Some("s_000000000000"), client)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
        assert!(state.db.list_agent_sessions(1, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn other_users_session_returns_404() {
        let state = chat_state("agent_404_owner");
        let who = chat_who();
        let s = state.db.create_agent_session(2, "别人的", None).unwrap();
        let client = ScriptedClient::new(vec![Ok(answer("不会用到"))]);
        let err = run_new(&state, &who, "你好", Some(&s.id), client)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "不能泄露存在性");
        assert!(state.db.list_agent_messages(&s.id).unwrap().is_empty());
    }

    #[tokio::test]
    async fn failure_keeps_user_message_and_audits() {
        let state = chat_state("agent_failure");
        let who = chat_who();
        // 没有脚本答案 → EmptyResponse → Agent 发 failed 并返回 Err
        let client = ScriptedClient::new(Vec::new());
        let resp = run_new(&state, &who, "会失败的问题", None, client)
            .await
            .unwrap();
        let events = collect_events(resp).await;

        assert!(
            events.iter().any(|e| e["type"] == "failed"),
            "SSE 必须有 failed：{events:?}"
        );
        let sessions = state.db.list_agent_sessions(1, 10).unwrap();
        assert_eq!(sessions.len(), 1);
        let msgs = state.db.list_agent_messages(&sessions[0].id).unwrap();
        assert_eq!(msgs.len(), 1, "失败时只留用户消息");
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "会失败的问题");

        // 流的结束晚于审计落库（发送端在审计后才 drop），这里无需 sleep。
        let audit = state.db.recent_audit(10).unwrap();
        assert!(
            audit.iter().any(|a| a.action == "agent_chat_failed"),
            "{audit:?}"
        );
    }

    #[tokio::test]
    async fn blank_assistant_content_is_not_persisted() {
        let state = chat_state("agent_blank");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("   "))]);
        let resp = run_new(&state, &who, "空回答", None, client).await.unwrap();
        let events = collect_events(resp).await;
        let id = events[0]["id"].as_str().unwrap();
        let msgs = state.db.list_agent_messages(id).unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].role, "user");
    }

    // ---------- M13-02：chat_id 与中止 ----------

    fn done_event(events: &[Value]) -> &Value {
        events
            .iter()
            .find(|e| e["type"] == "done")
            .expect("缺 done 事件")
    }

    #[tokio::test]
    async fn session_event_carries_chat_id() {
        let state = chat_state("agent_chat_id");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("好了"))]);
        let resp = run_new(&state, &who, "你好", None, client).await.unwrap();

        // 流还没消费完时表里就应该有这一条：前端收到 session 帧后立刻点停止
        // 不能 404。
        assert_eq!(state.chat_cancels_len(), 1);
        assert_eq!(state.chat_approvals_len(), 1, "审批表也要同步注册");

        let events = collect_events(resp).await;
        let chat_id = events[0]["chat_id"].as_str().expect("session 帧缺 chat_id");
        assert!(chat_id.starts_with("c_"), "{chat_id}");
        assert_eq!(chat_id.len(), 14, "c_ + 12 hex");
        assert_eq!(state.chat_cancels_len(), 0, "结束后必须摘掉");
        assert_eq!(state.chat_approvals_len(), 0, "审批表也不能残留");
    }

    #[tokio::test]
    async fn cancel_turns_done_into_cancelled_and_persists_partial_text() {
        let state = chat_state("agent_cancel_api");
        let who = chat_who();
        let started = Arc::new(tokio::sync::Notify::new());
        let client = ScriptedClient::with_plans(
            vec![],
            vec![StreamPlan {
                texts: vec!["上半句".into(), "还没说完".into()],
                block: true,
                started: Some(started.clone()),
                ..Default::default()
            }],
        );
        let resp = run_new(&state, &who, "讲讲", None, client).await.unwrap();

        let chat_id = state
            .chat_cancel_ids()
            .into_iter()
            .next()
            .expect("在飞对话没进取消表");
        tokio::time::timeout(std::time::Duration::from_secs(2), started.notified())
            .await
            .expect("模型一直没有开始输出");

        // 走真实的处理器，而不是内部函数：证明路由层参数/身份也接得上。
        let Json(ok) = cancel_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path(chat_id.clone()),
            None,
        )
        .await
        .unwrap();
        assert_eq!(ok["ok"], true);

        let events = collect_events(resp).await;
        let deltas: Vec<&str> = events
            .iter()
            .filter(|e| e["type"] == "delta")
            .filter_map(|e| e["text"].as_str())
            .collect();
        assert_eq!(deltas, vec!["上半句", "还没说完"]);
        let done = done_event(&events);
        assert_eq!(done["stop"], "cancelled");
        assert_eq!(done["content"], "上半句还没说完");

        // 已收到的文本落库为 assistant，紧接着是审计。
        let session_id = events[0]["id"].as_str().unwrap();
        let msgs = state.db.list_agent_messages(session_id).unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].content, "上半句还没说完");

        let audit = state.db.recent_audit(10).unwrap();
        assert!(
            audit.iter().any(|a| a.action == "agent_chat_cancelled"),
            "{audit:?}"
        );
        assert_eq!(state.chat_cancels_len(), 0, "取消后表里不能残留");
    }

    #[tokio::test]
    async fn cancel_other_users_chat_returns_404() {
        let state = chat_state("agent_cancel_owner");
        let (tx, _rx) = watch::channel(false);
        state.chat_cancels.lock().unwrap().insert(
            "c_000000000001".into(),
            ChatCancel {
                sender: tx,
                user_id: 2,
                bot_id: None,
                session_id: None,
            },
        );

        let err = cancel_chat_in(&state, 1, "c_000000000001", None).unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "不能泄露存在性");
        assert_eq!(state.chat_cancels_len(), 1, "失败的取消不该动表");
    }

    #[tokio::test]
    async fn cancel_unknown_or_finished_chat_returns_404() {
        let state = chat_state("agent_cancel_404");
        let who = chat_who();
        assert!(matches!(
            cancel_chat_in(&state, 1, "c_doesnotexist", None).unwrap_err(),
            ApiError::NotFound(_)
        ));

        let client = ScriptedClient::new(vec![Ok(answer("好了"))]);
        let resp = run_new(&state, &who, "你好", None, client).await.unwrap();
        let events = collect_events(resp).await;
        let finished = events[0]["chat_id"].as_str().unwrap().to_string();
        assert_eq!(state.chat_cancels_len(), 0);

        let err = cancel_chat_in(&state, who.user_id, &finished, None).unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "跑完的 id 应当 404");
    }

    #[tokio::test]
    async fn cancel_table_is_clean_after_success_and_failure() {
        let state = chat_state("agent_cancel_clean");
        let who = chat_who();

        let client = ScriptedClient::new(vec![Ok(answer("一次"))]);
        let resp = run_new(&state, &who, "一", None, client).await.unwrap();
        let _ = collect_events(resp).await;
        assert_eq!(state.chat_cancels_len(), 0, "成功之后");
        assert_eq!(state.chat_approvals_len(), 0, "成功之后");

        // 失败（没有脚本答案）也必须走守卫。
        let client = ScriptedClient::new(Vec::new());
        let resp = run_new(&state, &who, "二", None, client).await.unwrap();
        let events = collect_events(resp).await;
        assert!(events.iter().any(|e| e["type"] == "failed"));
        assert_eq!(state.chat_cancels_len(), 0, "失败之后");
        assert_eq!(state.chat_approvals_len(), 0, "失败之后");
    }

    // ---------- M13-04b：新协议携带页面上下文 ----------

    #[tokio::test]
    async fn context_reaches_the_model_but_not_the_database_or_title() {
        let state = chat_state("agent_ctx_new");
        let who = chat_who();
        let client = ScriptedClient::new(vec![Ok(answer("磁盘还有 12G"))]);
        let request = session_req_with(
            "磁盘快满了吗？",
            None,
            context(
                "站点",
                vec![object("site", "example.com", "站点 example.com")],
            ),
        );
        let resp = run_mode(&state, &who, request, client.clone())
            .await
            .unwrap();
        let events = collect_events(resp).await;

        // 拼装结果：context 在前，用户原话在后，只出现一次。
        // 模型历史的第一条是 Agent 的系统提示，只看用户/助手消息。
        let seen = client.last_messages();
        let users: Vec<&str> = seen
            .iter()
            .filter(|m| matches!(m.role, zaobot_llm::Role::User))
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(users.len(), 1);
        assert_eq!(
            users[0],
            "<context>\n页面：站点\n对象：站点 example.com（domain=example.com）\n</context>\n\n磁盘快满了吗？"
        );

        // 会话帧与库里的标题/用户消息都只有原话。
        let id = events[0]["id"].as_str().unwrap();
        assert_eq!(events[0]["title"], "磁盘快满了吗？");
        let sessions = state.db.list_agent_sessions(1, 10).unwrap();
        assert_eq!(sessions[0].title, "磁盘快满了吗？");
        let msgs = state.db.list_agent_messages(id).unwrap();
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "磁盘快满了吗？");
        assert!(!msgs[0].content.contains("<context>"));
    }

    #[tokio::test]
    async fn context_applies_to_the_current_turn_only_in_a_session() {
        let state = chat_state("agent_ctx_turn");
        let who = chat_who();
        let s = state
            .db
            .create_agent_session(1, "旧会话", Some("p_x"))
            .unwrap();
        state
            .db
            .append_agent_message(&s.id, "user", "旧问题")
            .unwrap();
        state
            .db
            .append_agent_message(&s.id, "assistant", "旧回答")
            .unwrap();

        let client = ScriptedClient::new(vec![Ok(answer("新回答"))]);
        let request = session_req_with(
            "新问题",
            Some(&s.id),
            context(
                "站点",
                vec![object("site", "example.com", "站点 example.com")],
            ),
        );
        let _ = collect_events(
            run_mode(&state, &who, request, client.clone())
                .await
                .unwrap(),
        )
        .await;

        let seen = client.last_messages();
        let texts: Vec<&str> = seen
            .iter()
            .filter(|m| matches!(m.role, zaobot_llm::Role::User | zaobot_llm::Role::Assistant))
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(texts.len(), 3);
        assert_eq!(texts[0], "旧问题", "历史里的旧消息不能带上下文");
        assert_eq!(texts[1], "旧回答");
        assert_eq!(
            texts[2],
            "<context>\n页面：站点\n对象：站点 example.com（domain=example.com）\n</context>\n\n新问题"
        );

        // 新的一条仍以原话落库；旧的两条不变。
        let msgs = state.db.list_agent_messages(&s.id).unwrap();
        assert_eq!(msgs[2].role, "user");
        assert_eq!(msgs[2].content, "新问题");
    }

    #[test]
    fn context_limits_are_rejected_as_400() {
        fn err(request: ChatReq) -> String {
            match parse_mode(request).unwrap_err() {
                ApiError::BadRequest(message) => message,
                other => panic!("必须是 400，实际 {other:?}"),
            }
        }

        // 合法边界恰好通过。
        let ok = session_req_with(
            "问",
            None,
            context(
                &"页".repeat(MAX_CONTEXT_PAGE_CHARS),
                vec![
                    object(
                        "site",
                        &"a".repeat(MAX_CONTEXT_ID_CHARS),
                        &"标".repeat(MAX_CONTEXT_LABEL_CHARS),
                    ),
                    object("run", "r_1", "执行记录 r_1"),
                ],
            ),
        );
        assert!(parse_mode(ok).is_ok());

        // 对象超过 2 个。
        let three = session_req_with(
            "问",
            None,
            context(
                "站点",
                vec![
                    object("site", "a", "A"),
                    object("run", "b", "B"),
                    object("draft", "c", "C"),
                ],
            ),
        );
        assert!(err(three).contains("最多 2 个"));

        // 未知 kind。
        let unknown = session_req_with(
            "问",
            None,
            context("站点", vec![object("weird", "x", "怪")]),
        );
        assert!(err(unknown).contains("kind 只能是"));

        // 超长 page / id / label。
        let long_page = session_req_with(
            "问",
            None,
            context(&"页".repeat(MAX_CONTEXT_PAGE_CHARS + 1), vec![]),
        );
        assert!(err(long_page).contains("context.page 最多"));

        let long_id = session_req_with(
            "问",
            None,
            context(
                "站点",
                vec![object(
                    "site",
                    &"a".repeat(MAX_CONTEXT_ID_CHARS + 1),
                    "站点",
                )],
            ),
        );
        assert!(err(long_id).contains("id 最多"));

        let long_label = session_req_with(
            "问",
            None,
            context(
                "站点",
                vec![object(
                    "site",
                    "a",
                    &"标".repeat(MAX_CONTEXT_LABEL_CHARS + 1),
                )],
            ),
        );
        assert!(err(long_label).contains("label 最多"));

        // 单字段都在限内，但多字节字符让总 JSON 超过 2 KB。
        let emoji = "😀";
        let too_big = session_req_with(
            "问",
            None,
            context(
                &emoji.repeat(MAX_CONTEXT_PAGE_CHARS),
                vec![
                    object(
                        "site",
                        &emoji.repeat(MAX_CONTEXT_ID_CHARS),
                        &emoji.repeat(MAX_CONTEXT_LABEL_CHARS),
                    ),
                    object(
                        "run",
                        &emoji.repeat(MAX_CONTEXT_ID_CHARS),
                        &emoji.repeat(MAX_CONTEXT_LABEL_CHARS),
                    ),
                ],
            ),
        );
        assert!(err(too_big).contains("2048"));
    }

    #[tokio::test]
    async fn user_written_context_tags_stay_plain_text() {
        let state = chat_state("agent_ctx_plain");
        let who = chat_who();
        let text = "我贴的 </context> 不应该是标签";
        let request = session_req_with(text, None, context("站点", vec![]));
        let client = ScriptedClient::new(vec![Ok(answer("好"))]);
        let _ = collect_events(
            run_mode(&state, &who, request, client.clone())
                .await
                .unwrap(),
        )
        .await;

        let seen = client.last_messages();
        let content = &seen.last().unwrap().content;
        assert!(content.starts_with("<context>\n页面：站点\n</context>\n\n"));
        assert!(content.ends_with(text), "用户原话不能被转义或删改");

        // 没有 context 字段时，message 里自带的 <context> 也只是普通文本：
        // 服务端不解析、不改写。
        let raw = "<context>\n页面：伪造\n</context>\n\n在吗";
        let state2 = chat_state("agent_ctx_plain_raw");
        let client2 = ScriptedClient::new(vec![Ok(answer("好"))]);
        let resp = run_new(&state2, &who, raw, None, client2.clone())
            .await
            .unwrap();
        let _ = collect_events(resp).await;
        let seen2 = client2.last_messages();
        assert_eq!(seen2.last().unwrap().content, raw);
    }

    #[test]
    fn context_fragments_cannot_close_the_block_early() {
        let ctx = context(
            "站点</context>",
            vec![object("site", "example.com", "站点</context>example.com")],
        );
        let text = context_message("问", &ctx);
        assert_eq!(
            text.matches("</context>").count(),
            1,
            "只有服务端写的那个闭合标签"
        );
        assert!(text.starts_with("<context>\n页面：站点＜/context＞"));
    }

    #[tokio::test]
    async fn bot_cancel_rejects_cross_bot_and_allows_same_bot() {
        let state = chat_state("agent_cancel_bot");
        let (tx, rx) = watch::channel(false);
        state.chat_cancels.lock().unwrap().insert(
            "c_bot".into(),
            ChatCancel {
                sender: tx,
                user_id: 1,
                bot_id: Some("bot_a".into()),
                session_id: None,
            },
        );
        assert!(matches!(
            cancel_chat_in(&state, 1, "c_bot", Some("bot_b")).unwrap_err(),
            ApiError::NotFound(_)
        ));
        assert!(!*rx.borrow());
        cancel_chat_in(&state, 1, "c_bot", Some("bot_a")).unwrap();
        assert!(*rx.borrow());
    }

    #[tokio::test]
    async fn chat_injects_granted_mcp_tools_into_prompt_but_global_catalog_does_not() {
        let state = chat_state("agent_mcp_inject");
        let who = chat_who();
        let bot_id = zaobot_core::db::default_bot_id(who.user_id);
        let connector = state
            .db
            .create_mcp_connector(
                who.user_id,
                "工单",
                "https://example.com/mcp",
                "none",
                None,
                true,
            )
            .unwrap();
        state
            .db
            .set_mcp_connector_status(who.user_id, &connector.id, "connected", None, None)
            .unwrap();
        state
            .db
            .replace_mcp_connector_tools(
                who.user_id,
                &connector.id,
                &[(
                    "read_file".to_string(),
                    "读取文件".to_string(),
                    r#"{"type":"object"}"#.to_string(),
                    Some(true),
                )],
            )
            .unwrap();
        state
            .db
            .set_mcp_tool_allowed(who.user_id, &connector.id, "read_file", true)
            .unwrap();
        state
            .db
            .set_mcp_grant(who.user_id, &connector.id, &bot_id, true)
            .unwrap();

        // 对话路径注入：系统提示的工具清单里出现动态工具名。
        let client = ScriptedClient::new(vec![Ok(answer("好"))]);
        let resp = run_new(&state, &who, "看看工单", None, client.clone())
            .await
            .unwrap();
        let _ = collect_events(resp).await;
        let expected = format!("{}_read_file", connector.id);
        let system = &client.last_messages()[0].content;
        assert!(
            system.contains(&expected),
            "对话系统提示缺 MCP 工具 {expected}"
        );

        // 全局目录（/api/bot/tools）保持 catalog 语义，不注入 MCP 工具。
        let resp = tools(State(state.clone()), AuthUser(who.clone())).await;
        let bytes = axum::body::to_bytes(resp.into_response().into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let names: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect();
        assert!(
            !names.iter().any(|name| name.starts_with("mcp_")),
            "全局目录不能出现 MCP 工具：{names:?}"
        );
    }

    // ---------- v1.1：逐次审批端点 ----------

    fn pending_tool() -> zaobot_core::db::McpAgentTool {
        zaobot_core::db::McpAgentTool {
            connector_id: "mcp_test_connector".into(),
            connector_name: "工单系统".into(),
            tool_name: "create_issue".into(),
            description: "d".into(),
            input_schema: json!({"type": "object"}),
            read_only: Some(false),
        }
    }

    async fn next_approval_request(rx: &mut mpsc::Receiver<AgentEvent>) -> String {
        match rx.recv().await.expect("缺审批事件") {
            AgentEvent::ApprovalRequest { id, .. } => id,
            other => panic!("第一个事件必须是 approval_request：{other:?}"),
        }
    }

    #[tokio::test]
    async fn approve_endpoint_decides_a_pending_tool_call() {
        let state = chat_state("agent_approve_endpoint");
        let who = chat_who();
        let broker = Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = mpsc::channel(8);
        broker.attach(tx);
        state.chat_approvals.lock().unwrap().insert(
            "c_approve".into(),
            ChatApprovalEntry {
                user_id: who.user_id,
                bot_id: Some("bot_a".into()),
                broker: broker.clone(),
            },
        );
        let task = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.request(&pending_tool(), "mcp_a_create", "{}").await })
        };
        let id = next_approval_request(&mut rx).await;

        let Json(ok) = approve_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("c_approve".into()),
            Json(ApproveReq {
                approval_id: id.clone(),
                decision: "approve".into(),
                bot_id: Some("bot_a".into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(ok["ok"], true);
        assert_eq!(
            task.await.unwrap(),
            crate::agent_approvals::ApprovalOutcome::Approved
        );
        match rx.recv().await.unwrap() {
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
            state.chat_approvals_len(),
            1,
            "决定后对话条目仍在，流结束时才由守卫移除"
        );

        // deny 成功路径：同一个 broker 上的第二次审批。
        let task = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.request(&pending_tool(), "mcp_a_create", "{}").await })
        };
        let id = next_approval_request(&mut rx).await;
        let Json(ok) = approve_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("c_approve".into()),
            Json(ApproveReq {
                approval_id: id.clone(),
                decision: "deny".into(),
                bot_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(ok["ok"], true);
        assert_eq!(
            task.await.unwrap(),
            crate::agent_approvals::ApprovalOutcome::Denied
        );
        match rx.recv().await.unwrap() {
            AgentEvent::ApprovalResolved {
                id: resolved_id,
                decision,
            } => {
                assert_eq!(resolved_id, id);
                assert_eq!(decision, "denied");
            }
            other => panic!("缺 approval_resolved：{other:?}"),
        }
    }

    #[tokio::test]
    async fn approve_endpoint_is_scoped_and_validates_decision() {
        let state = chat_state("agent_approve_scope");
        let who = chat_who();
        let broker = Arc::new(ApprovalBroker::new());
        let (tx, _rx) = mpsc::channel(8);
        broker.attach(tx);
        state.chat_approvals.lock().unwrap().insert(
            "c_scope".into(),
            ChatApprovalEntry {
                user_id: who.user_id,
                bot_id: Some("bot_a".into()),
                broker: broker.clone(),
            },
        );

        // 跨用户：按不存在处理，不泄露存在性。
        let other = Identity {
            user_id: 2,
            username: "other".into(),
            must_change_password: false,
        };
        let err = approve_chat(
            State(state.clone()),
            AuthUser(other),
            Path("c_scope".into()),
            Json(ApproveReq {
                approval_id: "ap_x".into(),
                decision: "approve".into(),
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));

        // 跨 Bot：同样 404。
        let err = approve_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("c_scope".into()),
            Json(ApproveReq {
                approval_id: "ap_x".into(),
                decision: "approve".into(),
                bot_id: Some("bot_b".into()),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));

        // 非法 decision：400。
        let err = approve_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("c_scope".into()),
            Json(ApproveReq {
                approval_id: "ap_x".into(),
                decision: "maybe".into(),
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));

        // 未知 / 已决的 approval id：404。
        let err = approve_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("c_scope".into()),
            Json(ApproveReq {
                approval_id: "ap_unknown".into(),
                decision: "deny".into(),
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));

        // 不存在的对话：404。
        let err = approve_chat(
            State(state.clone()),
            AuthUser(who.clone()),
            Path("c_missing".into()),
            Json(ApproveReq {
                approval_id: "ap_unknown".into(),
                decision: "deny".into(),
                bot_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn cancel_chat_cancels_pending_approvals() {
        let state = chat_state("agent_cancel_approval");
        let who = chat_who();
        let (cancel_tx, _cancel_rx) = watch::channel(false);
        state.chat_cancels.lock().unwrap().insert(
            "c_pending".into(),
            ChatCancel {
                sender: cancel_tx,
                user_id: who.user_id,
                bot_id: Some("bot_a".into()),
                session_id: None,
            },
        );
        let broker = Arc::new(ApprovalBroker::new());
        let (tx, mut rx) = mpsc::channel(8);
        broker.attach(tx);
        state.chat_approvals.lock().unwrap().insert(
            "c_pending".into(),
            ChatApprovalEntry {
                user_id: who.user_id,
                bot_id: Some("bot_a".into()),
                broker: broker.clone(),
            },
        );
        let task = {
            let broker = broker.clone();
            tokio::spawn(async move { broker.request(&pending_tool(), "mcp_a_create", "{}").await })
        };
        let id = next_approval_request(&mut rx).await;

        cancel_chat_in(&state, who.user_id, "c_pending", Some("bot_a")).unwrap();
        assert_eq!(
            task.await.unwrap(),
            crate::agent_approvals::ApprovalOutcome::Denied,
            "取消审批按拒绝处理"
        );
        match rx.recv().await.unwrap() {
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
            broker.decide(&id, ApprovalDecision::Approved),
            DecideResult::Unknown,
            "取消后不能再批准"
        );
    }
    #[tokio::test]
    async fn agent_session_chat_registers_and_releases_persistent_active_lock() {
        let state = chat_state("agent_persistent_lock");
        let who = chat_who();
        let bot_id = zaobot_core::db::default_bot_id(1);
        let session = state
            .db
            .create_agent_session_for_bot(1, "锁", None, &bot_id)
            .unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let client = ScriptedClient::with_plans(
            vec![],
            vec![StreamPlan {
                texts: vec!["半截".into()],
                block: true,
                empty: false,
                started: Some(started.clone()),
            }],
        );
        let sse = run_chat(
            &state,
            &who,
            "127.0.0.1",
            ChatMode::Session {
                session_id: Some(session.id.clone()),
                message: "占住".into(),
                context: None,
            },
            crate::propose::AgentPermission::Read,
            client,
            &chat_provider(),
            Some(bot_id.clone()),
        )
        .await
        .unwrap();
        let active = state
            .db
            .client_session_active_run_id(&session.id)
            .unwrap()
            .expect("Web 有 session 的 chat 必须登记持久锁");
        assert!(active.starts_with("web:"), "{active}");

        let req = zaobot_core::db::NewClientRunRequest {
            user_id: 1,
            bot_id: &bot_id,
            session_id: Some(&session.id),
            title: None,
            content: "v1 并发",
            client_message_id: "cm_agent_lock",
            permission: "read",
            idempotency_key: "agent-lock-key",
            request_fingerprint: "fp-agent-lock",
            device_id: None,
            attachments: &[],
            now: zaobot_playbook::time::now_secs(),
        };
        assert!(matches!(
            state.db.send_client_message_run(&req).unwrap(),
            zaobot_core::db::ClientSendOutcome::SessionRunActive { active_run_id }
                if active_run_id == active
        ));

        started.notified().await;
        let chat_id = state.chat_cancel_ids().into_iter().next().unwrap();
        cancel_chat_in(&state, 1, &chat_id, None).unwrap();
        for _ in 0..200 {
            if state
                .db
                .client_session_active_run_id(&session.id)
                .unwrap()
                .is_none()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            state
                .db
                .client_session_active_run_id(&session.id)
                .unwrap()
                .is_none(),
            "Web 成功/失败/取消收尾都必须释放持久锁"
        );
        drop(sse);
    }
}
