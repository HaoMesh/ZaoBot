//! 公开 API Key 的生成、请求头解析与 scope 白名单（ADR-044）。
//!
//! Key 格式：`zb_<8 位 prefix>_<64 位随机 hex>`。数据库只存整把 key 的
//! SHA-256；明文只在创建响应里出现一次。认证成功后的身份是
//! `api:<name>`，运行记录与审计因此能区分人工会话和自动化客户端。
//!
//! 这里只做**认证与授权**，管理接口在 [`crate::routes_api_keys`]。
//! API Key 不经过 cookie / 会话空闲 / TOTP / must-change 闸；它的生命周期
//! 由撤销与有效期控制。

use crate::error::ApiError;
use crate::state::AppState;
use axum::http::{HeaderMap, Method, header::AUTHORIZATION};
use zaobot_core::auth::{generate_token, hash_token};
use zaobot_core::model::Identity;

/// 允许的 scope。新增 scope 必须单独评审（ADR-044 §2.2）。
///
/// `propose` 只允许走 MCP 的 `zaobot_propose_playbook` 创建执行提案（草稿），
/// 不附带任何普通 HTTP 写路径，也不能执行剧本。
///
/// `execute` 在 `propose` 之上额外允许 MCP 的 `zaobot_run_safe_playbook`
/// 真实执行低风险剧本（非 danger、无敏感参数、无需再认证）；危险剧本仍只能
/// 生成提案。批准 / 驳回提案永远不开放给 API Key。
pub const SCOPES: [&str; 4] = ["read", "backups", "propose", "execute"];

/// 所有公开 API Key 的固定前缀。
pub const API_KEY_PREFIX: &str = "zb_";

/// 兼容的第二个请求头。`Authorization: Bearer` 优先。
pub const API_KEY_HEADER: &str = "x-api-key";

/// 请求头里的 token 上限。正常 key 是 3 + 8 + 1 + 64 = 76 字节，
/// 256 已经足够宽，同时挡住把整个文件塞进头里的请求。
pub const MAX_TOKEN_LEN: usize = 256;

/// 生成结果。`token` 只能出现在创建响应里，调用方不得写库或写日志。
/// **不实现 `Debug`**：结构体里持有明文 token，避免被 `{:?}` 意外打印。
#[derive(Clone)]
pub struct GeneratedKey {
    pub id: String,
    pub prefix: String,
    pub token: String,
    pub token_hash: String,
}

/// 生成一把新 Key。id 与 secret 各自独立随机。
pub fn generate_key() -> GeneratedKey {
    let secret = generate_token();
    // `generate_token()` 是 64 位十六进制 ASCII，前 8 位一定落在字符边界。
    let prefix = secret[..8].to_string();
    let token = format!("{API_KEY_PREFIX}{prefix}_{secret}");
    let token_hash = hash_token(&token);
    let id_seed = generate_token();
    let id = format!("ak_{}", &id_seed[..12]);
    GeneratedKey {
        id,
        prefix,
        token,
        token_hash,
    }
}

/// 校验并去重 scopes。顺序按提交顺序保留；空列表与未知值都报错。
pub fn validate_scopes(raw: &[String]) -> Result<Vec<String>, String> {
    if raw.is_empty() {
        return Err("至少需要一个 scope（read / backups / propose / execute）".into());
    }
    let mut out: Vec<String> = Vec::with_capacity(raw.len());
    for scope in raw {
        if !SCOPES.contains(&scope.as_str()) {
            return Err(format!(
                "未知 scope `{scope}`，只支持 {}",
                SCOPES.join(" / ")
            ));
        }
        if !out.iter().any(|s| s == scope) {
            out.push(scope.clone());
        }
    }
    Ok(out)
}

/// `Authorization: Bearer` 或 `X-API-Key` 是否存在。
///
/// 非 Bearer 的 `Authorization`（例如反向代理塞的 Basic）不算 API Key 头，
/// 仍然走 cookie 路径。只要 Bearer 头存在（哪怕 token 为空/超长），
/// 就视为「客户端想用 API Key」，认证失败时不能回退到 cookie。
pub fn has_api_key_header(headers: &HeaderMap) -> bool {
    let bearer = headers
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| raw.split_whitespace().next())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("bearer"));
    bearer || headers.contains_key(API_KEY_HEADER)
}

/// 取出 token。优先 `Authorization: Bearer <token>`（scheme 大小写不敏感），
/// 没有 Bearer 时回退 `X-API-Key`。空值或超过 256 字节视为无效。
pub fn extract_api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(raw) = headers.get(AUTHORIZATION).and_then(|v| v.to_str().ok()) {
        let raw = raw.trim();
        if let Some((scheme, rest)) = raw.split_once(|c: char| c.is_whitespace()) {
            if scheme.eq_ignore_ascii_case("bearer") {
                // Bearer 存在但 token 非法时直接失败，不再回退到 X-API-Key：
                // 「优先 Bearer」也意味着不要混用两种来源。
                return trimmed_token(rest);
            }
        }
    }
    trimmed_token(headers.get(API_KEY_HEADER)?.to_str().ok()?)
}

fn trimmed_token(raw: &str) -> Option<String> {
    let token = raw.trim();
    if token.is_empty() || token.len() > MAX_TOKEN_LEN {
        None
    } else {
        Some(token.to_string())
    }
}

/// MCP 入口路径（ADR-045）。工具级 scope 过滤在 [`crate::mcp`]。
pub const MCP_PATH: &str = "/api/mcp";

/// 认证一把 API Key，返回身份与 Key 当前的 scopes。
///
/// 失败语义：找不到 / 过期 / 已撤销 → 401；scope 不允许 → 403。
/// `last_used_at/last_used_ip` 的写入失败只告警，不影响请求。
pub fn authenticate_scoped(
    state: &AppState,
    token: &str,
    method: &Method,
    path: &str,
    ip: &str,
) -> Result<(Identity, Vec<String>), ApiError> {
    let now = zaobot_playbook::time::now_secs();
    let auth = state
        .db
        .api_key_by_hash(&hash_token(token), now)?
        .ok_or(ApiError::Unauthorized)?;

    if !scope_allows(&auth.scopes, method, path) {
        return Err(ApiError::Forbidden(
            "API Key 的 scope 不允许访问该接口".into(),
        ));
    }

    if let Err(e) = state.db.touch_api_key(&auth.id, now, ip) {
        tracing::warn!(key = %auth.id, error = %e, "更新 API Key 最后使用时间失败");
    }

    let identity = Identity {
        user_id: auth.user_id,
        username: format!("api:{}", auth.name),
        must_change_password: false,
    };
    Ok((identity, auth.scopes))
}

/// 只关心身份的调用方（浏览器侧现有 API）。MCP 用
/// [`authenticate_scoped`] 拿 scopes 做工具级过滤。
pub fn authenticate(
    state: &AppState,
    token: &str,
    method: &Method,
    path: &str,
    ip: &str,
) -> Result<Identity, ApiError> {
    authenticate_scoped(state, token, method, path, ip).map(|(identity, _)| identity)
}

/// scope 是否允许这个请求。
///
/// 路径来自 `OriginalUri` 的 path（query 不参与判断），尾部斜杠归一化。
/// 白名单是**精确匹配**：没有任何前缀通配。
pub fn scope_allows(scopes: &[String], method: &Method, path: &str) -> bool {
    let path = normalize_path(path);
    let has = |scope: &str| scopes.iter().any(|s| s == scope);
    // ADR-045：MCP 入口只要求 Key 至少有一个可用 scope。具体能调用哪些
    // 工具由 `crate::mcp` 按 scope 过滤/拒绝，这里不做工具级判断。
    // 只放行 POST；GET（SSE）与 DELETE（会话）不在这个口子里。
    if method.as_str() == "POST"
        && path == MCP_PATH
        && (has("read") || has("backups") || has("propose") || has("execute"))
    {
        return true;
    }
    if has("read") && is_read_method(method) && read_allowed(path) {
        return true;
    }
    if has("backups") && backups_allowed(method, path) {
        return true;
    }
    false
}

fn is_read_method(method: &Method) -> bool {
    matches!(method.as_str(), "GET" | "HEAD")
}

fn normalize_path(path: &str) -> &str {
    let path = path.split('?').next().unwrap_or(path);
    let path = path.trim_end_matches('/');
    if path.is_empty() { "/" } else { path }
}

/// `base` 后面必须恰好跟一个非空且不含 `/` 的段。
fn one_segment(path: &str, base: &str) -> bool {
    path.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|seg| !seg.is_empty() && !seg.contains('/'))
}

const READ_EXACT: [&str; 11] = [
    "/api/overview",
    "/api/auth/me",
    "/api/sites",
    "/api/apps",
    "/api/apps/instances",
    "/api/db/sources",
    "/api/db/bindings",
    "/api/runtimes",
    "/api/runtimes/php/extensions",
    "/api/runtimes/php/extension-catalog",
    "/api/runs",
];

fn read_allowed(path: &str) -> bool {
    READ_EXACT.contains(&path)
        || one_segment(path, "/api/sites")
        || one_segment(path, "/api/apps")
        || one_segment(path, "/api/runs")
}

fn backups_allowed(method: &Method, path: &str) -> bool {
    if method.as_str() == "POST"
        && matches!(
            path,
            "/api/playbooks/site_backup/run" | "/api/playbooks/db_dump/run"
        )
    {
        return true;
    }
    method.as_str() == "GET" && runs_read_allowed(path)
}

/// `backups` 对运行记录的额外读取权限：列表、详情、事件。
fn runs_read_allowed(path: &str) -> bool {
    if path == "/api/runs" {
        return true;
    }
    let Some(rest) = path.strip_prefix("/api/runs/") else {
        return false;
    };
    let mut parts = rest.split('/');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(id), None, None) => !id.is_empty(),
        (Some(id), Some("events"), None) => !id.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn scopes(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn scope_validation_dedupes_and_rejects_unknown() {
        assert_eq!(
            validate_scopes(&scopes(&["read", "backups", "read"])).unwrap(),
            scopes(&["read", "backups"])
        );
        assert_eq!(
            validate_scopes(&scopes(&["backups"])).unwrap(),
            scopes(&["backups"])
        );
        assert_eq!(
            validate_scopes(&scopes(&["propose", "read", "propose"])).unwrap(),
            scopes(&["propose", "read"]),
            "propose 是合法 scope"
        );
        assert_eq!(
            validate_scopes(&scopes(&["execute", "read", "execute"])).unwrap(),
            scopes(&["execute", "read"]),
            "execute 是合法 scope"
        );
        assert!(validate_scopes(&[]).is_err(), "空 scope 必须拒绝");
        assert!(validate_scopes(&scopes(&["admin"])).is_err());
        assert!(
            validate_scopes(&scopes(&["execute "])).is_err(),
            "execute 也不做 trim"
        );
        assert!(validate_scopes(&scopes(&["read "])).is_err(), "不做 trim");
        assert!(
            validate_scopes(&scopes(&["propose "])).is_err(),
            "propose 也不做 trim"
        );
    }

    #[test]
    fn generated_key_has_expected_shape_and_hash() {
        let key = generate_key();
        assert!(key.token.starts_with("zb_"), "{}", key.token);
        assert_eq!(key.token.len(), 3 + 8 + 1 + 64);
        assert_eq!(&key.token[3..11], key.prefix, "prefix 是 secret 前 8 位");
        assert_eq!(key.token_hash, hash_token(&key.token));
        assert_ne!(key.token_hash, key.token, "库里只能存哈希");
        assert!(key.id.starts_with("ak_"));
        assert_eq!(key.id.len(), 3 + 12);
    }

    #[test]
    fn header_parser_prefers_bearer_and_falls_back_to_x_api_key() {
        let mut h = HeaderMap::new();
        h.insert(AUTHORIZATION, HeaderValue::from_static("bearer  zb_a_b "));
        h.insert(API_KEY_HEADER, HeaderValue::from_static("zb_x_y"));
        assert!(has_api_key_header(&h));
        assert_eq!(extract_api_key(&h).as_deref(), Some("zb_a_b"));

        let mut h = HeaderMap::new();
        h.insert(API_KEY_HEADER, HeaderValue::from_static("  zb_x_y  "));
        assert!(has_api_key_header(&h));
        assert_eq!(extract_api_key(&h).as_deref(), Some("zb_x_y"));

        // 非 Bearer 的 Authorization 不是 API Key 头，可以继续走 cookie。
        let mut h = HeaderMap::new();
        h.insert(AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert!(!has_api_key_header(&h));
        assert_eq!(extract_api_key(&h), None);
    }

    #[test]
    fn header_parser_rejects_empty_and_oversized_tokens() {
        let mut h = HeaderMap::new();
        h.insert(AUTHORIZATION, HeaderValue::from_static("Bearer   "));
        assert!(has_api_key_header(&h), "空 Bearer 也算「想用 Key」");
        assert_eq!(extract_api_key(&h), None);

        let mut h = HeaderMap::new();
        h.insert(API_KEY_HEADER, HeaderValue::from_static(""));
        assert!(has_api_key_header(&h));
        assert_eq!(extract_api_key(&h), None);

        let long = "a".repeat(MAX_TOKEN_LEN + 1);
        let mut h = HeaderMap::new();
        h.insert(API_KEY_HEADER, HeaderValue::from_str(&long).unwrap());
        assert_eq!(extract_api_key(&h), None);
    }

    #[test]
    fn read_scope_allows_only_the_exact_get_allowlist() {
        let read = scopes(&["read"]);
        for path in READ_EXACT {
            assert!(
                scope_allows(&read, &Method::GET, path),
                "read 应允许 GET {path}"
            );
            assert!(
                scope_allows(&read, &Method::HEAD, path),
                "read 应允许 HEAD {path}"
            );
        }
        for path in ["/api/sites/example.com", "/api/apps/pg", "/api/runs/r_1"] {
            assert!(
                scope_allows(&read, &Method::GET, path),
                "read 应允许详情 {path}"
            );
        }
        // query 忽略、尾部斜杠归一化。
        assert!(scope_allows(&read, &Method::GET, "/api/overview?x=1"));
        assert!(scope_allows(&read, &Method::GET, "/api/sites/"));
        assert!(scope_allows(&read, &Method::GET, "/api/sites/example.com/"));

        for path in [
            "/api/sites/example.com/logs",
            "/api/sites/example.com/logs/clear",
            "/api/sites/example.com/backups",
            "/api/db/bindings/b_1",
            "/api/runs/r_1/events",
            "/api/runs/r_1/cancel",
            // 剧本定义含步骤参数、默认值与内部路径/unit 名，不开放给外部 Key。
            "/api/playbooks",
            "/api/playbooks/site_backup",
            "/api/playbooks/nginx_reload",
            "/api/settings",
            "/api/audit",
            "/api/security",
            "/api/files/list",
            "/api/logs/tail",
            "/api/terminal",
            "/api/ssh/status",
            "/api/db/connections",
            "/api/api-keys",
            "/api/api-keys/ak_1",
        ] {
            assert!(
                !scope_allows(&read, &Method::GET, path),
                "read 不应允许 GET {path}"
            );
        }

        for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
            assert!(
                !scope_allows(&read, &method, "/api/sites"),
                "read 只读：{method} 必须拒绝"
            );
        }
    }

    #[test]
    fn backups_scope_is_exact_and_get_only_where_listed() {
        let backups = scopes(&["backups"]);
        assert!(scope_allows(
            &backups,
            &Method::POST,
            "/api/playbooks/site_backup/run"
        ));
        assert!(scope_allows(
            &backups,
            &Method::POST,
            "/api/playbooks/db_dump/run"
        ));
        for path in ["/api/runs", "/api/runs/r_1", "/api/runs/r_1/events"] {
            assert!(
                scope_allows(&backups, &Method::GET, path),
                "backups 应允许 GET {path}"
            );
        }

        assert!(
            !scope_allows(&backups, &Method::GET, "/api/playbooks/site_backup/run"),
            "触发备份只允许 POST"
        );
        for path in [
            "/api/sites",
            "/api/overview",
            "/api/playbooks",
            "/api/db/sources",
            "/api/runs/r_1/cancel",
            "/api/runs/r_1/ack",
            "/api/settings",
            "/api/api-keys",
        ] {
            assert!(
                !scope_allows(&backups, &Method::GET, path),
                "backups 不应允许 {path}"
            );
        }
        assert!(!scope_allows(&backups, &Method::POST, "/api/runs"));
        assert!(!scope_allows(
            &backups,
            &Method::POST,
            "/api/playbooks/nginx_reload/run"
        ));
        assert!(
            !scope_allows(
                &scopes(&["read"]),
                &Method::POST,
                "/api/playbooks/site_backup/run"
            ),
            "read 不能触发备份"
        );
    }

    #[test]
    fn scopes_union_and_unknown_values_grant_nothing() {
        let both = scopes(&["read", "backups"]);
        assert!(scope_allows(&both, &Method::GET, "/api/sites"));
        assert!(scope_allows(
            &both,
            &Method::POST,
            "/api/playbooks/site_backup/run"
        ));
        assert!(!scope_allows(
            &scopes(&["admin"]),
            &Method::GET,
            "/api/sites"
        ));
    }

    /// ADR-045：`POST /api/mcp` 只要 Key 有 `read`、`backups`、`propose` 或
    /// `execute` 就放行；工具级过滤在 mcp 模块。其它方法不借这个口子。
    #[test]
    fn mcp_entry_allows_known_scopes_for_post_only() {
        for list in [
            scopes(&["read"]),
            scopes(&["backups"]),
            scopes(&["propose"]),
            scopes(&["execute"]),
            scopes(&["read", "backups"]),
            scopes(&["read", "propose"]),
            scopes(&["propose", "execute"]),
        ] {
            assert!(
                scope_allows(&list, &Method::POST, MCP_PATH),
                "POST {MCP_PATH} 应放行：{list:?}"
            );
            assert!(
                scope_allows(&list, &Method::POST, "/api/mcp/"),
                "尾部斜杠归一化后同样放行"
            );
            for method in [Method::GET, Method::HEAD, Method::DELETE, Method::PUT] {
                assert!(
                    !scope_allows(&list, &method, MCP_PATH),
                    "{method} {MCP_PATH} 不借 MCP 规则"
                );
            }
        }

        // 没有任何已知 scope（含空列表）的 Key 进不了 MCP。
        assert!(!scope_allows(&scopes(&["admin"]), &Method::POST, MCP_PATH));
        assert!(!scope_allows(&[], &Method::POST, MCP_PATH));

        // MCP 规则不放宽普通路径：read 仍不能触发备份剧本。
        assert!(!scope_allows(
            &scopes(&["read"]),
            &Method::POST,
            "/api/playbooks/site_backup/run"
        ));
        // 普通路径也不会被误认为 MCP。
        assert!(!scope_allows(
            &scopes(&["read"]),
            &Method::POST,
            "/api/mcp/other"
        ));
    }

    /// `propose` 只开 `POST /api/mcp`：普通 HTTP 的读写路径一律拒绝，
    /// 尤其不能批准 / 驳回提案或直接运行剧本。审批仍只走人的登录会话。
    #[test]
    fn propose_scope_only_opens_the_mcp_entry() {
        let propose = scopes(&["propose"]);
        assert!(
            scope_allows(&propose, &Method::POST, MCP_PATH),
            "propose 必须能进 MCP 创建提案"
        );
        for method in [Method::GET, Method::HEAD, Method::DELETE, Method::PUT] {
            assert!(
                !scope_allows(&propose, &method, MCP_PATH),
                "{method} {MCP_PATH} 不借 MCP 规则"
            );
        }

        for (method, path) in [
            (Method::POST, "/api/drafts/dr_1/approve"),
            (Method::POST, "/api/drafts/dr_1/reject"),
            (Method::POST, "/api/playbooks/site_backup/run"),
            (Method::POST, "/api/playbooks/db_create/run"),
            (Method::POST, "/api/playbooks/nginx_reload/run"),
            (Method::POST, "/api/runs/r_1/cancel"),
            (Method::GET, "/api/drafts"),
            (Method::GET, "/api/drafts/dr_1"),
            (Method::GET, "/api/sites"),
            (Method::GET, "/api/runs"),
            (Method::GET, "/api/overview"),
        ] {
            assert!(
                !scope_allows(&propose, &method, path),
                "propose 不应允许 {method} {path}"
            );
        }

        // read / backups 也不会获得提案路径的 HTTP 写权限。
        for list in [scopes(&["read"]), scopes(&["backups"])] {
            for path in ["/api/drafts/dr_1/approve", "/api/drafts/dr_1/reject"] {
                assert!(
                    !scope_allows(&list, &Method::POST, path),
                    "{list:?} 不应允许 POST {path}"
                );
            }
        }
    }

    /// `execute` 也只开 `POST /api/mcp`：它只增加 MCP 的低风险直执行工具，
    /// 不获得任何普通 HTTP 写路径，也不能批准 / 驳回提案。
    #[test]
    fn execute_scope_only_opens_the_mcp_entry() {
        let execute = scopes(&["execute"]);
        assert!(
            scope_allows(&execute, &Method::POST, MCP_PATH),
            "execute 必须能进 MCP 执行低风险剧本"
        );
        for method in [Method::GET, Method::HEAD, Method::DELETE, Method::PUT] {
            assert!(
                !scope_allows(&execute, &method, MCP_PATH),
                "{method} {MCP_PATH} 不借 MCP 规则"
            );
        }

        for (method, path) in [
            (Method::POST, "/api/drafts/dr_1/approve"),
            (Method::POST, "/api/drafts/dr_1/reject"),
            (Method::POST, "/api/playbooks/site_backup/run"),
            (Method::POST, "/api/playbooks/nginx_reload/run"),
            (Method::GET, "/api/sites"),
            (Method::GET, "/api/runs"),
            (Method::GET, "/api/api-keys"),
        ] {
            assert!(
                !scope_allows(&execute, &method, path),
                "execute 不应允许 {method} {path}"
            );
        }
    }
}
