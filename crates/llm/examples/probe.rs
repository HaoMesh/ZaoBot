//! 连通性探测工具。拿你自己的 key 跑一遍，确认端点能不能用。
//!
//! 用法：
//!   cargo run -p zaobot-llm --example probe -- https://api.deepseek.com/v1 sk-xxx deepseek-chat
//!
//! 第三个参数省略时按 OpenAI 兼容探测。跑完会告诉你三件事：
//! 通不通、支不支持工具调用、往返多少毫秒。

use std::time::Instant;
use zaobot_llm::{ChatRequest, Message, Protocol, ProviderConfig};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("用法: probe <base_url> <api_key> [model] [openai|anthropic]");
        eprintln!("例:   probe https://api.deepseek.com/v1 sk-xxx deepseek-chat");
        std::process::exit(2);
    }

    let base_url = args[0].clone();
    let api_key = args[1].clone();
    let model = args.get(2).cloned().unwrap_or_else(|| "gpt-4o-mini".into());
    let protocol = match args.get(3).map(String::as_str) {
        Some("anthropic") => Protocol::Anthropic,
        _ => Protocol::OpenAi,
    };

    let cfg = ProviderConfig {
        id: "probe".into(),
        name: "probe".into(),
        protocol,
        base_url: base_url.clone(),
        api_key,
        model: model.clone(),
        temperature: 0.0,
        max_tokens: Some(64),
        timeout_secs: 60,
        extra_body: Default::default(),
        extra_headers: vec![],
        proxy: std::env::var("HTTPS_PROXY").ok(),
        supports_tools: None,
    };

    let client = match zaobot_llm::build(&cfg) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("配置有误: {e}");
            std::process::exit(1);
        }
    };

    println!("→ {base_url}  model={model}  protocol={:?}", protocol);

    let started = Instant::now();
    let result = client
        .chat(ChatRequest::new(vec![
            Message::system("你是运维助手。回答不超过十个字。"),
            Message::user("用一句话说明 nginx 是什么"),
        ]))
        .await;
    let elapsed = started.elapsed().as_millis();

    match result {
        Ok(resp) => {
            println!("✓ 连通  {elapsed}ms");
            println!("  内容: {}", resp.content.trim());
            println!(
                "  token: in={} out={}",
                resp.usage.input_tokens, resp.usage.output_tokens
            );
            if let Some(r) = &resp.reasoning {
                println!("  推理: {}", r.chars().take(80).collect::<String>());
            }
        }
        Err(e) => {
            println!("✗ 失败  {elapsed}ms");
            println!("  {e}");
            if let Some(h) = e.hint() {
                println!("  建议: {h}");
            }
            std::process::exit(1);
        }
    }

    println!("\n→ 探测工具调用能力");
    match client.probe().await {
        Ok(p) => {
            println!(
                "  {}  工具调用={}  延迟={}ms",
                if p.supports_tools { "✓" } else { "!" },
                p.supports_tools,
                p.latency_ms
            );
            println!("  {}", p.note);
            if !p.supports_tools {
                println!("\n  该模型不能作为 Agent 主模型。可以当「纯对话」用，但跑不了剧本编排。");
            }
        }
        Err(e) => println!("  探测失败: {e}"),
    }
}
