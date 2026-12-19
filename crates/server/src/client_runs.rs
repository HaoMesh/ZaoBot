//! ZAO-03B background Agent worker.
//!
//! The v1 send transaction commits the run and its queued events before this
//! worker starts. The worker never runs inside the request: it reconstructs
//! Bot policy, history and provider from the database, maps `AgentEvent`s to
//! persisted `client_run_events`, and finalizes message + run + session lock
//! in one terminal transaction. SSE notification is ZAO-03C.
//!
//! Cancellation is cooperative: the POST cancel route commits
//! `cancel_requested` first, then signals the in-memory watch channel. A run
//! whose worker is gone is recovered at startup, never resumed.

use crate::propose::{AgentTools, EffectiveCapabilities};
use crate::provider::to_llm_config;
use crate::state::AppState;
use serde_json::json;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;
use zaobot_bot::{Agent, AgentEvent, RunControl};
use zaobot_core::db::{ClientEventAppendOutcome, ClientRunStartOutcome, ClientTerminal};
use zaobot_llm::LlmClient;
use zaobot_playbook::CancelToken;
use zaobot_tools::ToolProvider;

/// One persisted `message.delta` event is at most 16 KiB; larger model chunks
/// are split on UTF-8 boundaries.
const DELTA_EVENT_MAX_BYTES: usize = 16 * 1024;
/// Per-run delta budget. After this, deltas stop being persisted; the final
/// message and terminal events are never dropped.
const DELTA_RUN_BUDGET_BYTES: usize = 32 * 1024;
const ARGS_PREVIEW_CHARS: usize = 400;
const PREVIEW_CHARS: usize = 400;
const PUBLIC_ERROR_CHARS: usize = 500;
const NAME_CHARS: usize = 160;

fn now() -> i64 {
    zaobot_playbook::time::now_secs()
}

fn cap_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn safe(text: &str, max: usize) -> String {
    cap_chars(&crate::routes_bots::redact_secret_shapes(text), max)
}

/// Spawn one worker. The outer task observes panics; the inner task owns all
/// normal/error finalization.
pub fn spawn(state: AppState, run_id: String) {
    tokio::spawn(async move {
        let inner_state = state.clone();
        let inner_run = run_id.clone();
        let handle = tokio::spawn(async move {
            execute(inner_state, inner_run).await;
        });
        if let Err(err) = handle.await {
            tracing::error!(run_id = %run_id, error = %err, "v1 Bot worker panic");
            let term = ClientTerminal::Failed {
                code: "worker_panic".into(),
                message: "后台执行异常结束，请检查运行状态".into(),
            };
            if let Err(e) = state.db.finalize_client_run(&run_id, term) {
                tracing::error!(run_id = %run_id, error = %e, "panic 收尾失败");
            }
            state.client_event_notify.notify_waiters();
        }
    });
}

struct CancelMapGuard {
    state: AppState,
    run_id: String,
}

impl Drop for CancelMapGuard {
    fn drop(&mut self) {
        self.state
            .client_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.run_id);
    }
}

#[derive(Default)]
struct Tap {
    done: Option<String>,
    failed: Option<String>,
    deltas: String,
}

async fn execute(state: AppState, run_id: String) {
    let Some(run) = state.db.get_client_run_any(&run_id).ok().flatten() else {
        return;
    };
    if !is_active(&run.status) {
        return;
    }

    let (cancel_tx, control) = RunControl::cancel_handle();
    let poll_sender = cancel_tx.clone();
    state
        .client_cancels
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(run_id.clone(), cancel_tx);
    let _cancel_guard = CancelMapGuard {
        state: state.clone(),
        run_id: run_id.clone(),
    };
    // DB checkpoint: even if the in-memory signal is missed (e.g. the cancel
    // route committed while this worker was between steps), every second we
    // re-read the durable status and wake the Agent loop.
    tokio::spawn({
        let db = state.db.clone();
        let poll_run = run_id.clone();
        async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                match db.get_client_run_any(&poll_run) {
                    Ok(Some(run)) if run.status == "cancel_requested" => {
                        let _ = poll_sender.send(true);
                        return;
                    }
                    Ok(Some(run)) if !is_active(&run.status) => return,
                    Ok(None) => return,
                    Err(_) => return,
                    Ok(Some(_)) => {}
                }
            }
        }
    });

    match state.db.mark_client_run_started(&run_id) {
        Ok(ClientRunStartOutcome::Started(_)) => {}
        Ok(ClientRunStartOutcome::Cancelled(_))
        | Ok(ClientRunStartOutcome::Terminal(_))
        | Ok(ClientRunStartOutcome::NotFound) => return,
        Err(e) => {
            tracing::error!(run_id = %run_id, error = %e, "启动运行状态失败");
            finalize_failed(&state, &run_id, "state_failed", "运行状态更新失败");
            return;
        }
    }

    let Some(run) = state.db.get_client_run_any(&run_id).ok().flatten() else {
        return;
    };
    let Some(bot) = state.db.get_bot_any(&run.bot_id).ok().flatten() else {
        finalize_failed(&state, &run_id, "bot_unavailable", "Bot 不存在或已不可用");
        return;
    };

    let (client, _provider_name) = match build_client(&state, &bot.provider_id) {
        Ok(value) => value,
        Err((code, message)) => {
            finalize_failed(&state, &run_id, &code, &message);
            return;
        }
    };

    let permission = match crate::propose::AgentPermission::parse(Some(&run.permission)) {
        Ok(permission) => permission,
        Err(_) => {
            finalize_failed(&state, &run_id, "permission_invalid", "运行权限无效");
            return;
        }
    };
    let config = crate::routes_agent::agent_config_for(&state, &bot);

    let user_seq = match state
        .db
        .client_message_seq(&run.session_id, &run.message_id)
    {
        Ok(Some(seq)) => seq,
        _ => {
            finalize_failed(&state, &run_id, "message_missing", "用户消息不存在");
            return;
        }
    };
    let rows = match state.db.list_agent_messages(&run.session_id) {
        Ok(rows) => rows,
        Err(_) => {
            finalize_failed(&state, &run_id, "history_failed", "读取会话历史失败");
            return;
        }
    };
    let mut pairs: Vec<(String, String)> = rows
        .into_iter()
        .filter(|m| m.seq <= user_seq)
        .map(|m| (m.role, m.content))
        .collect();
    if pairs.len() > config.max_history_messages {
        pairs = pairs.split_off(pairs.len() - config.max_history_messages);
    }
    let history = zaobot_bot::user_history(pairs);
    if history.is_empty() {
        finalize_failed(&state, &run_id, "history_failed", "会话历史为空");
        return;
    }

    let username = state
        .db
        .username_by_id(run.user_id)
        .ok()
        .flatten()
        .unwrap_or_else(|| format!("user:{}", run.user_id));
    let capabilities = EffectiveCapabilities {
        can_propose: bot.can_propose,
        can_execute_low_risk: bot.can_execute_low_risk,
        can_execute_dangerous: bot.can_execute_dangerous,
    };
    let playbook_cancel = CancelToken::default();
    let provider_tools: Arc<dyn ToolProvider> = Arc::new(
        AgentTools::new(
            state.tools.clone(),
            state.db.clone(),
            state.engine.clone(),
            username,
            state.cfg.data_dir.clone(),
            permission,
            state.run_gate.clone(),
        )
        .with_bot_policy(Some(bot.id.clone()), capabilities)
        .with_mcp(run.user_id, state.key.clone())
        .with_session(Some(run.session_id.clone()))
        .with_updates_cache(state.updates_cache.clone())
        .with_inventory(state.inventory.clone())
        .with_sys_root(state.sys_root.clone())
        .with_cancel_token(playbook_cancel.clone()),
    );

    let memories = match state.db.list_bot_memories(run.user_id, &bot.id) {
        Ok(rows) => rows
            .into_iter()
            .map(|m| (m.title, m.content))
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let knowledge = match state.db.list_knowledge(run.user_id) {
        Ok(rows) => rows
            .into_iter()
            .filter(|k| k.enabled)
            .map(|k| (k.title, k.content))
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let bot_context =
        zaobot_bot::prompt::bot_context_section(&bot.instructions, &memories, &knowledge);
    let agent = Agent::new(client, provider_tools)
        .with_config(config)
        .with_bot_context(bot_context);

    // A watch receiver can be cloned: one copy goes to the Agent loop, the
    // other cancels an in-flight playbook sub-run to its next safe point.
    let mut playbook_watch = control.cancel.clone();
    let playbook_token = playbook_cancel.clone();
    tokio::spawn(async move {
        loop {
            if *playbook_watch.borrow() {
                playbook_token.cancel();
                return;
            }
            if playbook_watch.changed().await.is_err() {
                return;
            }
        }
    });

    let (agent_tx, mut agent_rx) = mpsc::channel::<AgentEvent>(64);
    let tap = Arc::new(Mutex::new(Tap::default()));
    let relay = tokio::spawn({
        let db = state.db.clone();
        let notify = state.client_event_notify.clone();
        let run_id = run_id.clone();
        let tap = tap.clone();
        async move {
            let mut persisted_delta = 0usize;
            let mut delta_gap_marked = false;
            while let Some(event) = agent_rx.recv().await {
                match event {
                    AgentEvent::Delta { text } => {
                        let text = crate::routes_bots::redact_secret_shapes(&text);
                        {
                            let mut t = tap.lock().unwrap_or_else(|e| e.into_inner());
                            t.deltas.push_str(&text);
                        }
                        if persisted_delta >= DELTA_RUN_BUDGET_BYTES {
                            if !delta_gap_marked {
                                delta_gap_marked = true;
                                if let Err(e) =
                                    db.mark_client_run_delta_gap(&run_id, "delta_budget", now())
                                {
                                    tracing::warn!(run_id = %run_id, error = %e, "delta gap 写入失败");
                                } else {
                                    notify.notify_waiters();
                                }
                            }
                            continue;
                        }
                        let mut dropped = false;
                        for chunk in utf8_chunks(&text, DELTA_EVENT_MAX_BYTES) {
                            let remaining = DELTA_RUN_BUDGET_BYTES - persisted_delta;
                            if remaining == 0 {
                                dropped = true;
                                break;
                            }
                            let part = utf8_prefix(chunk, remaining);
                            if part.is_empty() {
                                dropped = true;
                                break;
                            }
                            if part.len() < chunk.len() {
                                dropped = true;
                            }
                            let payload = json!({
                                "message_id": zaobot_core::db::client_assistant_message_id(&run_id),
                                "text": part,
                            });
                            match db.append_client_run_event(
                                &run_id,
                                "message.delta",
                                &payload,
                                now(),
                            ) {
                                Ok(ClientEventAppendOutcome::Stored(_)) => {
                                    persisted_delta += part.len();
                                    notify.notify_waiters();
                                }
                                Ok(ClientEventAppendOutcome::Dropped) => {
                                    // The DB already persisted the live gap marker.
                                    dropped = true;
                                    notify.notify_waiters();
                                }
                                Ok(ClientEventAppendOutcome::Closed) => return,
                                Err(e) => {
                                    tracing::warn!(run_id = %run_id, error = %e, "delta 写入失败");
                                }
                            }
                            if dropped {
                                break;
                            }
                        }
                        if dropped && !delta_gap_marked {
                            delta_gap_marked = true;
                            if let Err(e) =
                                db.mark_client_run_delta_gap(&run_id, "delta_budget", now())
                            {
                                tracing::warn!(run_id = %run_id, error = %e, "delta gap 写入失败");
                            } else {
                                notify.notify_waiters();
                            }
                        }
                    }
                    AgentEvent::ToolCall { id, name, args } => {
                        let payload = json!({
                            "tool_call_id": id,
                            "name": safe(&name, NAME_CHARS),
                            "args_preview": safe(&args, ARGS_PREVIEW_CHARS),
                        });
                        match db.append_client_run_event(&run_id, "tool.started", &payload, now()) {
                            Ok(ClientEventAppendOutcome::Stored(_)) => notify.notify_waiters(),
                            Ok(ClientEventAppendOutcome::Closed) => return,
                            _ => {}
                        }
                    }
                    AgentEvent::ToolResult {
                        id,
                        name,
                        ok,
                        elapsed_ms,
                        preview,
                        artifact,
                    } => {
                        let mut payload = json!({
                            "tool_call_id": id,
                            "name": safe(&name, NAME_CHARS),
                            "ok": ok,
                            "elapsed_ms": elapsed_ms,
                            "preview": safe(&preview, PREVIEW_CHARS),
                        });
                        if let Some(artifact) = artifact {
                            let artifact = safe(&artifact, NAME_CHARS);
                            if let Some(run_ref) = artifact.strip_prefix("run:") {
                                payload["run_ref"] = json!(run_ref);
                            }
                            payload["artifact"] = json!(artifact);
                        }
                        match db.append_client_run_event(&run_id, "tool.completed", &payload, now())
                        {
                            Ok(ClientEventAppendOutcome::Stored(_)) => notify.notify_waiters(),
                            Ok(ClientEventAppendOutcome::Closed) => return,
                            _ => {}
                        }
                    }
                    AgentEvent::ApprovalRequest { id, .. } => {
                        let payload = json!({
                            "approval_id": id,
                            "kind": "draft",
                            "status": "pending",
                        });
                        match db.append_client_run_event(
                            &run_id,
                            "approval.required",
                            &payload,
                            now(),
                        ) {
                            Ok(ClientEventAppendOutcome::Stored(_)) => notify.notify_waiters(),
                            Ok(ClientEventAppendOutcome::Closed) => return,
                            _ => {}
                        }
                    }
                    AgentEvent::Assistant { content } => {
                        if !content.trim().is_empty() {
                            let mut t = tap.lock().unwrap_or_else(|e| e.into_inner());
                            if t.done.is_none() {
                                t.done = Some(crate::routes_bots::redact_secret_shapes(&content));
                            }
                        }
                    }
                    AgentEvent::Done { content, .. } => {
                        let mut t = tap.lock().unwrap_or_else(|e| e.into_inner());
                        t.done = Some(crate::routes_bots::redact_secret_shapes(&content));
                    }
                    AgentEvent::Failed { message } => {
                        let mut t = tap.lock().unwrap_or_else(|e| e.into_inner());
                        t.failed = Some(safe(&message, PUBLIC_ERROR_CHARS));
                    }
                    AgentEvent::Step { .. }
                    | AgentEvent::Retry { .. }
                    | AgentEvent::Fallback { .. }
                    | AgentEvent::ApprovalResolved { .. } => {}
                }
            }
        }
    });

    let result = agent.run_with(history, Some(agent_tx), control).await;
    let _ = relay.await;
    let (streamed, done, failed_event) = {
        let t = tap.lock().unwrap_or_else(|e| e.into_inner());
        (t.deltas.clone(), t.done.clone(), t.failed.clone())
    };

    // A committed cancel intent wins over a late completion: the client already
    // saw/topped the run as cancelled.
    let current = state.db.get_client_run_any(&run_id).ok().flatten();
    let cancel_requested = current
        .as_ref()
        .is_some_and(|r| r.status == "cancel_requested");
    let term = if cancel_requested {
        ClientTerminal::Cancelled {
            content: safe(&streamed, usize::MAX),
        }
    } else {
        match result {
            Ok(outcome) => ClientTerminal::Completed {
                content: crate::routes_bots::redact_secret_shapes(&outcome.content),
            },
            Err(zaobot_bot::error::AgentError::Cancelled) => ClientTerminal::Cancelled {
                content: safe(&streamed, usize::MAX),
            },
            Err(err) => ClientTerminal::Failed {
                code: "agent_failed".into(),
                message: failed_event.unwrap_or_else(|| safe(&err.to_string(), PUBLIC_ERROR_CHARS)),
            },
        }
    };
    if let Err(e) = state.db.finalize_client_run(&run_id, term) {
        tracing::error!(run_id = %run_id, error = %e, "运行终态写入失败");
        let _ = state.db.finalize_client_run(
            &run_id,
            ClientTerminal::Failed {
                code: "finalize_failed".into(),
                message: "运行收尾失败，请人工检查".into(),
            },
        );
    }
    state.client_event_notify.notify_waiters();
    let _ = done;
}

fn is_active(status: &str) -> bool {
    matches!(status, "queued" | "running" | "cancel_requested")
}

fn finalize_failed(state: &AppState, run_id: &str, code: &str, message: &str) {
    let term = ClientTerminal::Failed {
        code: code.to_string(),
        message: safe(message, PUBLIC_ERROR_CHARS),
    };
    if let Err(e) = state.db.finalize_client_run(run_id, term) {
        tracing::error!(run_id = %run_id, error = %e, "失败收尾写入失败");
    }
    state.client_event_notify.notify_waiters();
}

fn build_client(
    state: &AppState,
    bot_provider_id: &Option<String>,
) -> Result<(Arc<dyn LlmClient>, String), (String, String)> {
    if let Some(factory) = &state.client_llm_factory {
        return Ok((factory(), "scripted".to_string()));
    }
    let row = match bot_provider_id {
        Some(id) => state.db.get_provider(id).map_err(|_| {
            (
                "provider_unavailable".to_string(),
                "模型配置读取失败".to_string(),
            )
        })?,
        None => state.db.default_provider().map_err(|_| {
            (
                "provider_unavailable".to_string(),
                "模型配置读取失败".to_string(),
            )
        })?,
    };
    let Some(row) = row else {
        return Err((
            "provider_unavailable".into(),
            "还没有可用的模型，请先在面板配置 provider".into(),
        ));
    };
    let cfg = to_llm_config(state, &row).map_err(|_| {
        (
            "provider_unavailable".into(),
            "模型 provider 配置无效".into(),
        )
    })?;
    let client: Arc<dyn LlmClient> = Arc::from(
        zaobot_llm::build(&cfg)
            .map_err(|_| ("provider_unavailable".into(), "模型客户端创建失败".into()))?,
    );
    Ok((client, row.name))
}

/// Split on UTF-8 boundaries; never cut a multi-byte character.
fn utf8_chunks(text: &str, max_bytes: usize) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        if index == start {
            continue;
        }
        // `start..index` is within budget by the loop invariant; cut before
        // this character only when adding it would exceed the limit.
        if index - start + ch.len_utf8() > max_bytes {
            out.push(&text[start..index]);
            start = index;
        }
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

fn utf8_prefix(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_worker_splits_deltas_on_utf8_boundaries() {
        let text = "磁盘".repeat(4000); // 24000 bytes
        let chunks = utf8_chunks(&text, DELTA_EVENT_MAX_BYTES);
        assert!(chunks.len() >= 2);
        for chunk in &chunks {
            assert!(chunk.len() <= DELTA_EVENT_MAX_BYTES);
            assert!(std::str::from_utf8(chunk.as_bytes()).is_ok());
        }
        let rejoined: String = chunks.concat();
        assert_eq!(rejoined, text);
        assert_eq!(utf8_prefix("磁盘", 4), "磁");
        assert_eq!(utf8_prefix("磁盘", 1), "");
    }

    #[test]
    fn client_worker_event_previews_are_redacted_and_truncated() {
        let secret = "token zb_live_abcdefghijklmnop";
        let safe_text = safe(secret, 400);
        assert!(!safe_text.contains("zb_"), "{safe_text}");
        assert!(safe_text.chars().count() <= 400);
        let long = safe(&"a".repeat(1000), 40);
        assert_eq!(long.chars().count(), 40);
        assert_eq!(safe("short", 400), "short");
    }

    #[test]
    fn client_worker_delta_budget_is_bounded() {
        let chunk = "a".repeat(DELTA_EVENT_MAX_BYTES);
        let mut persisted = 0usize;
        let mut pieces = 0usize;
        for _ in 0..10 {
            for part in utf8_chunks(&chunk, DELTA_EVENT_MAX_BYTES) {
                let remaining = DELTA_RUN_BUDGET_BYTES - persisted;
                if remaining == 0 {
                    break;
                }
                let part = utf8_prefix(part, remaining);
                persisted += part.len();
                pieces += 1;
            }
        }
        assert!(persisted <= DELTA_RUN_BUDGET_BYTES);
        assert_eq!(pieces, 2, "32 KiB 预算最多两条 16 KiB delta");
    }
}
