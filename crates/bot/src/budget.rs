//! 上下文预算。
//!
//! 一次 `journalctl` 可能吐出十万行，一张 `docker ps` 可能有两百个容器。
//! 不设上限的 Agent 只有两种结局：撑爆上下文窗口，或者烧光用户的 token 预算。
//!
//! 三处需要节制：单个工具结果、历史消息条数、事件里的预览摘要。

use serde_json::Value;
use zaobot_llm::{Message, Role};

/// 截断到 `max_chars` 个字符（按 char，不按字节——中文不会切坏）。
/// 截断时明确告诉模型「后面还有」，否则它会以为数据就这么多。
pub fn cap(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}\n…（结果被截断：已显示前 {max_chars} 字符，原始共 {total} 字符）")
}

/// 只保留最近 `max` 条，并保证开头是 user。
///
/// 为什么必须调整起点：OpenAI 与 Anthropic 都要求 tool 消息紧跟对应的
/// assistant tool_calls。截断在中间会让整轮请求 400——宁可多带几条历史，
/// 也不能发出一个非法序列。**合法请求优先于预算。**
pub fn trim_history(history: Vec<Message>, max: usize) -> Vec<Message> {
    if max == 0 {
        return Vec::new();
    }
    if history.len() <= max {
        return history;
    }

    let preferred = history.len() - max;

    // 正常情况：从预算起点往后找到第一条 user
    if let Some(pos) = (preferred..history.len()).find(|&i| history[i].role == Role::User) {
        return history[pos..].to_vec();
    }

    // 极端情况：后段一条 user 都没有（例如一大串工具往返）。
    // 退回到最近的那条 user，超出预算也认——非法序列的代价更高。
    if let Some(pos) = (0..preferred)
        .rev()
        .find(|&i| history[i].role == Role::User)
    {
        return history[pos..].to_vec();
    }

    // 完全没有 user：没有可发的上下文
    Vec::new()
}

/// 按字符预算裁剪历史，保持第一条为 user。
///
/// 消息条数不是充分条件：一条粘贴的大文本就能吃掉整个上下文窗口。
/// 这里从最新消息向前累计，超出预算就从下一条开始；如果起点不是 user，
/// 向前找到最近的 user——宁可多带一条，也不发出非法的 tool 序列。
pub fn trim_history_chars(history: Vec<Message>, max_chars: usize) -> Vec<Message> {
    if max_chars == 0 || history.is_empty() {
        return Vec::new();
    }
    let total: usize = history.iter().map(message_chars).sum();
    if total <= max_chars {
        return history;
    }

    let mut start = history.len();
    let mut used = 0usize;
    for idx in (0..history.len()).rev() {
        let size = message_chars(&history[idx]);
        if used + size > max_chars && start < history.len() {
            break;
        }
        used += size;
        start = idx;
    }

    let pos = (start..history.len())
        .find(|&i| history[i].role == Role::User)
        .or_else(|| (0..start).rev().find(|&i| history[i].role == Role::User));
    match pos {
        Some(pos) => history[pos..].to_vec(),
        None => Vec::new(),
    }
}

fn message_chars(message: &Message) -> usize {
    let mut chars = message.content.chars().count();
    for call in &message.tool_calls {
        chars += call.name.chars().count() + call.arguments.chars().count() + 8;
    }
    if let Some(id) = &message.tool_call_id {
        chars += id.chars().count() + 8;
    }
    chars
}

/// 事件流里的结果摘要。给人看的，不是给模型看的——所以要短、要人话。
pub fn preview(raw: &str) -> String {
    let v: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    match v.get("ok").and_then(Value::as_bool) {
        Some(true) => {
            let data = v.get("data").cloned().unwrap_or(Value::Null);
            let compact = serde_json::to_string(&data).unwrap_or_default();
            format!("成功 · {}", cap(&compact, 160))
        }
        Some(false) => {
            let err = v.get("error").and_then(Value::as_str).unwrap_or("未知错误");
            format!("失败 · {}", cap(err, 160))
        }
        None => cap(raw, 160),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(c: &str) -> Message {
        Message::user(c)
    }

    fn asst(c: &str) -> Message {
        Message::assistant(c)
    }

    #[test]
    fn short_text_is_untouched() {
        assert_eq!(cap("hello", 10), "hello");
    }

    #[test]
    fn long_text_is_capped_with_notice() {
        let s = "a".repeat(100);
        let out = cap(&s, 10);
        assert!(out.starts_with(&"a".repeat(10)));
        assert!(out.contains("原始共 100 字符"));
    }

    #[test]
    fn cap_is_utf8_safe() {
        let s = "中".repeat(50);
        let out = cap(&s, 7);
        assert_eq!(out.chars().filter(|c| *c == '中').count(), 7);
    }

    #[test]
    fn trim_keeps_recent_and_starts_at_user() {
        let mut h = Vec::new();
        for i in 0..30 {
            h.push(user(&format!("u{i}")));
            h.push(asst(&format!("a{i}")));
        }
        let out = trim_history(h, 10);
        assert_eq!(out.len(), 10);
        assert!(matches!(out[0].role, Role::User), "起点必须是 user");
    }

    #[test]
    fn trim_never_starts_with_tool() {
        let mut h = vec![user("q")];
        for i in 0..10 {
            h.push(asst(&format!("a{i}")));
            h.push(Message::tool_result(format!("c{i}"), "{}"));
        }
        let out = trim_history(h, 6);
        assert!(!matches!(out[0].role, Role::Tool), "不能以 tool 开头");
        assert!(matches!(out[0].role, Role::User));
    }

    #[test]
    fn trim_is_noop_when_within_budget() {
        let h = vec![user("a"), asst("b")];
        assert_eq!(trim_history(h, 10).len(), 2);
    }

    #[test]
    fn char_budget_keeps_latest_user_turn() {
        let h = vec![
            user(&"a".repeat(100)),
            asst(&"b".repeat(100)),
            user(&"c".repeat(100)),
            asst(&"d".repeat(100)),
        ];
        let out = trim_history_chars(h, 220);
        assert!(out.len() <= 4);
        assert!(matches!(out[0].role, Role::User));
        assert!(out.last().is_some());
    }

    #[test]
    fn char_budget_does_not_start_with_tool() {
        let mut h = vec![user(&"q".repeat(100))];
        h.push(Message::assistant("a".repeat(100)));
        h.push(Message::tool_result("call_1", "t".repeat(200)));
        let out = trim_history_chars(h, 120);
        assert!(!matches!(out[0].role, Role::Tool));
        assert!(matches!(out[0].role, Role::User));
    }

    #[test]
    fn preview_reads_ok_flag() {
        assert!(preview(r#"{"ok":true,"data":{"x":1}}"#).starts_with("成功"));
        assert!(preview(r#"{"ok":false,"error":"没有这个工具"}"#).contains("没有这个工具"));
        assert!(preview("not json").chars().count() <= 160);
    }
}
