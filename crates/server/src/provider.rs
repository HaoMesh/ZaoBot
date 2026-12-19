//! `providers` 表 ↔ `zaobot_llm::ProviderConfig` 的转换。
//!
//! 单独成模块的原因：库里存的是密文与 JSON 文本，模型层只认明文配置。
//! 这个转换（含解密）只该有一份实现，否则两处各写一遍迟早对不上。

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use serde_json::{Map, Value};
use std::sync::Arc;
use zaobot_bot::NamedClient;
use zaobot_core::model::ProviderRow;
use zaobot_llm::{Protocol, ProviderConfig};

pub fn protocol_from_str(s: &str) -> ApiResult<Protocol> {
    match s.trim().to_ascii_lowercase().as_str() {
        "openai" | "openai_compatible" => Ok(Protocol::OpenAi),
        "anthropic" | "claude" => Ok(Protocol::Anthropic),
        other => Err(ApiError::BadRequest(format!(
            "未知协议 `{other}`，只支持 openai 与 anthropic"
        ))),
    }
}

pub fn protocol_to_str(p: Protocol) -> &'static str {
    match p {
        Protocol::OpenAi => "openai",
        Protocol::Anthropic => "anthropic",
    }
}

/// 解密 + 反序列化。解密失败要说清是「主密钥换了」，
/// 而不是让用户在 401 里猜半天。
pub fn to_llm_config(state: &AppState, row: &ProviderRow) -> ApiResult<ProviderConfig> {
    let api_key = state.key.decrypt_str(&row.api_key_enc).map_err(|e| {
        ApiError::Internal(format!(
            "API Key 解密失败（{}）：主密钥可能已更换。重新填一次 key 即可恢复",
            e
        ))
    })?;

    let extra_body: Map<String, Value> = serde_json::from_str(&row.extra_body).unwrap_or_default();
    let extra_headers: Vec<(String, String)> =
        serde_json::from_str(&row.extra_headers).unwrap_or_default();

    Ok(ProviderConfig {
        id: row.id.clone(),
        name: row.name.clone(),
        protocol: protocol_from_str(&row.protocol)?,
        base_url: row.base_url.clone(),
        api_key,
        model: row.model.clone(),
        temperature: row.temperature,
        max_tokens: row.max_tokens,
        timeout_secs: row.timeout_secs,
        extra_body,
        extra_headers,
        proxy: row.proxy.clone(),
        supports_tools: row.supports_tools,
    })
}

/// 备用 provider 列表：跳过当前 provider、禁用工具或不支持的配置。
/// 顺序沿用 `list_providers()`（默认 provider 优先，然后按创建时间）。
pub fn fallback_clients(state: &AppState, primary_id: &str) -> Vec<NamedClient> {
    if !state.settings.get_bool("agent.provider_fallback") {
        return Vec::new();
    }
    let rows = match state.db.list_providers() {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "读取备用 provider 失败");
            return Vec::new();
        }
    };
    rows.into_iter()
        .filter(|row| row.id != primary_id && row.supports_tools != Some(false))
        .filter_map(|row| {
            let config = to_llm_config(state, &row).ok()?;
            let client = zaobot_llm::build(&config).ok()?;
            Some(NamedClient {
                name: row.name,
                client: Arc::from(client),
            })
        })
        .collect()
}

/// 只露后四位。前端永不回显完整 key（ADR-001 §9.8）。
pub fn mask_key(key: &str) -> String {
    let n = key.chars().count();
    if n <= 4 {
        return "****".into();
    }
    let tail: String = key.chars().skip(n - 4).collect();
    format!("****{tail}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_all_but_tail() {
        assert_eq!(mask_key("sk-1234567890abcd"), "****abcd");
        assert_eq!(mask_key("abc"), "****");
        assert_eq!(mask_key("abcd"), "****");
    }

    #[test]
    fn protocol_aliases() {
        assert_eq!(protocol_from_str("openai").unwrap(), Protocol::OpenAi);
        assert_eq!(protocol_from_str("OpenAI").unwrap(), Protocol::OpenAi);
        assert_eq!(protocol_from_str("anthropic").unwrap(), Protocol::Anthropic);
        assert_eq!(protocol_from_str("claude").unwrap(), Protocol::Anthropic);
        assert!(protocol_from_str("gemini").is_err());
    }

    #[test]
    fn protocol_strings_roundtrip() {
        for p in [Protocol::OpenAi, Protocol::Anthropic] {
            assert_eq!(protocol_from_str(protocol_to_str(p)).unwrap(), p);
        }
    }
}
