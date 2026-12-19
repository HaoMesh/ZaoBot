//! OpenAPI 文档（ADR-046）：公开 API Key 面的机器可读契约。
//!
//! 文档是编进二进制的静态 JSON（[`RAW`]），只描述 API Key 可用的端点。
//! `GET /api/openapi.json` 公开只读、不带认证；`info.version` 在运行时替换为
//! 本次构建的版本，避免升级后客户端缓存到旧契约。
//!
//! 防漂移：[`crate::api_keys::scope_allows`] 是 API Key 白名单的唯一来源。
//! 本模块的测试把文档中的每个受保护路径/方法逐条对回 `scope_allows`，并断言
//! 文档里没有内部管理端点。新增公开端点或 scope 时必须同步修改
//! `crates/server/assets/openapi.json`，否则测试会红。

use axum::body::Body;
use axum::http::HeaderValue;
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::response::Response;
use serde_json::Value;
use std::sync::OnceLock;

/// 静态契约。版本号由 [`document`] 在运行时覆盖。
const RAW: &str = include_str!("../assets/openapi.json");

/// ZAO-03A `/api/v1` 骨架：只描述本阶段真实存在的设备面。
const RAW_V1: &str = include_str!("../assets/openapi-v1.json");

static DOCUMENT: OnceLock<Value> = OnceLock::new();
static DOCUMENT_V1: OnceLock<Value> = OnceLock::new();

/// 解析后的 OpenAPI 文档（每次返回副本，调用方可自由修改）。
pub fn document() -> Value {
    DOCUMENT
        .get_or_init(|| {
            let mut doc: Value = serde_json::from_str(RAW)
                .expect("crates/server/assets/openapi.json 必须是合法 JSON");
            doc["info"]["version"] = Value::String(env!("CARGO_PKG_VERSION").to_string());
            doc
        })
        .clone()
}

/// `GET /api/openapi.json`。公开、只读、不缓存。
pub async fn document_route() -> Response {
    document_response(document())
}

/// 解析后的 v1 骨架（每次返回副本）。
pub fn v1_document() -> Value {
    DOCUMENT_V1
        .get_or_init(|| {
            let mut doc: Value = serde_json::from_str(RAW_V1)
                .expect("crates/server/assets/openapi-v1.json 必须是合法 JSON");
            doc["info"]["version"] = Value::String(env!("CARGO_PKG_VERSION").to_string());
            doc
        })
        .clone()
}

/// `GET /api/v1/openapi.json`。公开、只读、不缓存；文档里不含 token/secret。
pub async fn v1_document_route() -> Response {
    document_response(v1_document())
}

fn document_response(doc: Value) -> Response {
    let mut resp = Response::new(Body::from(doc.to_string()));
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api_keys::scope_allows;
    use axum::body::Body;
    use axum::http::Method;
    use axum::http::Request;
    use axum::http::StatusCode;
    use serde_json::json;
    use tower::ServiceExt;

    #[test]
    fn v1_openapi_31_describes_only_the_implemented_surface() {
        let doc = v1_document();
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
        let paths = doc["paths"].as_object().expect("paths 必须是对象");
        assert!(!paths.is_empty());
        for path in paths.keys() {
            assert!(
                path.starts_with("/api/v1/"),
                "v1 文档路径必须以 /api/v1/ 开头：{path}"
            );
        }
        for required in [
            "/api/v1/capabilities",
            "/api/v1/openapi.json",
            "/api/v1/device/pairings",
            "/api/v1/device/pairings/{pairing_id}/claim",
            "/api/v1/device/pairings/{pairing_id}/exchange",
            "/api/v1/device/token/refresh",
            "/api/v1/device/token/revoke",
            "/api/v1/devices",
            "/api/v1/bots",
            "/api/v1/bots/{bot_id}",
            "/api/v1/bots/{bot_id}/sessions",
            "/api/v1/bots/{bot_id}/sessions/{session_id}/messages",
            "/api/v1/bots/{bot_id}/sessions/{session_id}/attachments",
            "/api/v1/sessions/{session_id}",
            "/api/v1/sessions/{session_id}/messages",
            "/api/v1/runs/{run_id}",
            "/api/v1/runs/{run_id}/snapshot",
            "/api/v1/runs/{run_id}/events",
            "/api/v1/runs/{run_id}/events/stream",
            "/api/v1/runs/{run_id}/cancel",
            "/api/v1/attachments/{attachment_id}",
            "/api/v1/attachments/{attachment_id}/content",
        ] {
            assert!(paths.contains_key(required), "v1 文档缺少 {required}");
        }
        // Session deletion and stream/attachment methods are real, not just
        // paths: the document must describe the methods the router serves.
        assert!(paths["/api/v1/sessions/{session_id}"]["delete"].is_object());
        assert!(paths["/api/v1/runs/{run_id}/events/stream"]["get"].is_object());
        assert!(paths["/api/v1/attachments/{attachment_id}"]["get"].is_object());
        assert!(paths["/api/v1/attachments/{attachment_id}"]["delete"].is_object());
        assert!(paths["/api/v1/attachments/{attachment_id}/content"]["put"].is_object());
        assert!(
            doc["components"]["schemas"]["SendMessageRequest"]["properties"]["attachments"]["maxItems"]
                == 4
        );
        let schemes = &doc["components"]["securitySchemes"];
        assert_eq!(schemes["cookieAuth"]["in"], "cookie");
        assert_eq!(schemes["cookieAuth"]["name"], "zaobot_sid");
        assert_eq!(schemes["deviceBearerAuth"]["type"], "http");
        assert_eq!(schemes["deviceBearerAuth"]["scheme"], "bearer");
        // 文档只描述前缀，不包含任何可用 token/secret 明文。
        let text = doc.to_string();
        assert!(!text.contains("X-ZAO-Claim-Secret: \""));
        assert!(!text.contains("Bearer zao_at_AAAAAAAA"));
    }

    /// `read` scope 的 GET 白名单（与 ADR-044 §2.3 / `api_keys.rs` 对齐）。
    const READ_PATHS: [&str; 14] = [
        "/api/auth/me",
        "/api/overview",
        "/api/sites",
        "/api/sites/{domain}",
        "/api/apps",
        "/api/apps/instances",
        "/api/apps/{id}",
        "/api/db/sources",
        "/api/db/bindings",
        "/api/runtimes",
        "/api/runtimes/php/extensions",
        "/api/runtimes/php/extension-catalog",
        "/api/runs",
        "/api/runs/{id}",
    ];

    /// `backups` scope 允许触发的两个备份剧本。
    const BACKUP_POST_PATHS: [&str; 2] = [
        "/api/playbooks/site_backup/run",
        "/api/playbooks/db_dump/run",
    ];

    /// `backups` scope 额外允许读取的运行记录与事件。
    const BACKUP_READ_PATHS: [&str; 3] = ["/api/runs", "/api/runs/{id}", "/api/runs/{id}/events"];

    /// 模板参数换成示例值：路径判断只关心形状，不关心具体域名/id。
    fn concrete(path: &str) -> String {
        path.replace("{domain}", "example.com").replace("{id}", "x")
    }

    /// 文档里出现的受保护 operation（method 大写 + 模板路径）。
    fn documented_operations(doc: &Value) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (path, item) in doc["paths"].as_object().expect("paths 必须是对象") {
            for method in ["get", "post"] {
                if item.get(method).is_some() {
                    out.push((method.to_ascii_uppercase(), path.clone()));
                }
            }
        }
        out
    }

    #[test]
    fn document_declares_openapi_31_security_and_tags() {
        let doc = document();
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(doc["servers"], json!([{ "url": "/" }]));
        assert_eq!(
            doc["security"],
            json!([{ "bearerAuth": [] }, { "apiKeyAuth": [] }]),
            "顶层 security 必须是 Bearer 或 X-API-Key"
        );

        let schemes = &doc["components"]["securitySchemes"];
        assert_eq!(schemes["bearerAuth"]["type"], "http");
        assert_eq!(schemes["bearerAuth"]["scheme"], "bearer");
        assert_eq!(schemes["bearerAuth"]["bearerFormat"], "ZaoBot API Key");
        assert_eq!(schemes["apiKeyAuth"]["type"], "apiKey");
        assert_eq!(schemes["apiKeyAuth"]["in"], "header");
        assert_eq!(schemes["apiKeyAuth"]["name"], "X-API-Key");

        let tags: Vec<&str> = doc["tags"]
            .as_array()
            .expect("tags 必须是数组")
            .iter()
            .map(|t| t["name"].as_str().expect("tag 必须有 name"))
            .collect();
        assert_eq!(tags, ["Health", "Read", "Backups"]);

        let description = doc["info"]["description"]
            .as_str()
            .expect("info.description");
        assert!(description.contains("X-API-Key"), "{description}");
        assert!(description.contains("read") && description.contains("backups"));
        assert!(
            description.contains("POST /api/mcp") && description.contains("JSON-RPC"),
            "MCP 不是 OpenAPI 端点，必须在说明里指向 JSON-RPC：{description}"
        );
    }

    #[test]
    fn paths_are_exactly_the_api_key_surface() {
        let doc = document();
        let mut expected: Vec<String> = Vec::new();
        expected.push("/api/health".to_string());
        expected.extend(READ_PATHS.iter().map(|p| (*p).to_string()));
        expected.extend(BACKUP_POST_PATHS.iter().map(|p| (*p).to_string()));
        expected.push("/api/runs/{id}/events".to_string());
        expected.sort();
        expected.dedup();

        let mut got: Vec<String> = doc["paths"]
            .as_object()
            .expect("paths 必须是对象")
            .keys()
            .cloned()
            .collect();
        got.sort();
        assert_eq!(
            got, expected,
            "文档路径必须恰好等于 API Key 公开面；新增/删除端点需同步测试"
        );

        for internal in [
            "/api/mcp",
            "/api/api-keys",
            "/api/settings",
            "/api/audit",
            "/api/security",
            "/api/files",
            "/api/logs",
            "/api/terminal",
        ] {
            assert!(
                doc["paths"].get(internal).is_none(),
                "内部管理端点 {internal} 不能写进公开 OpenAPI"
            );
        }
    }

    /// 防漂移核心：文档中的每个受保护 operation 都必须是 `scope_allows`
    /// 允许的路径/方法，且白名单里的公开路径都不能漏写。
    #[test]
    fn documented_scopes_match_api_key_allowlist() {
        let doc = document();
        let read = vec!["read".to_string()];
        let backups = vec!["backups".to_string()];

        for path in READ_PATHS {
            let path = concrete(path);
            assert!(
                scope_allows(&read, &Method::GET, &path),
                "文档中的 read 路径 {path} 不被 api_keys::scope_allows 允许（防漂移）"
            );
        }
        for path in BACKUP_POST_PATHS {
            assert!(
                scope_allows(&backups, &Method::POST, path),
                "文档中的备份 POST {path} 不被 backups scope 允许（防漂移）"
            );
        }
        for path in BACKUP_READ_PATHS {
            let path = concrete(path);
            assert!(
                scope_allows(&backups, &Method::GET, &path),
                "文档中的 backups 读取路径 {path} 不被 scope_allows 允许（防漂移）"
            );
        }

        let mut allowed: Vec<(String, String)> = Vec::new();
        for path in READ_PATHS {
            allowed.push(("GET".to_string(), path.to_string()));
        }
        for path in BACKUP_POST_PATHS {
            allowed.push(("POST".to_string(), path.to_string()));
        }
        for path in BACKUP_READ_PATHS {
            allowed.push(("GET".to_string(), path.to_string()));
        }
        allowed.sort();
        allowed.dedup();

        let documented = documented_operations(&doc);
        for (method, path) in &documented {
            if path == "/api/health" {
                continue;
            }
            assert!(
                allowed.contains(&(method.clone(), path.clone())),
                "文档新增了不在 API Key 白名单的 {method} {path}"
            );
        }
        for (method, path) in &allowed {
            assert!(
                documented.iter().any(|(m, p)| m == method && p == path),
                "API Key 白名单中的 {method} {path} 未写入 OpenAPI"
            );
        }

        assert_eq!(
            doc["paths"]["/api/health"]["get"]["security"],
            json!([]),
            "健康检查必须覆盖顶层 security 为公开"
        );
    }

    #[test]
    fn operations_document_auth_errors_and_sse_contract() {
        let doc = document();
        for (method, path) in documented_operations(&doc) {
            if path == "/api/health" {
                continue;
            }
            let op = &doc["paths"][path.as_str()][method.to_ascii_lowercase().as_str()];
            assert!(
                op["responses"]["401"].is_object(),
                "{method} {path} 必须声明 401（Key 无效/过期/撤销）"
            );
            assert!(
                op["responses"]["403"].is_object(),
                "{method} {path} 必须声明 403（scope 不足）"
            );
        }

        let sse = &doc["paths"]["/api/runs/{id}/events"]["get"]["responses"]["200"]["content"];
        assert!(
            sse.get("text/event-stream").is_some(),
            "SSE 端点必须声明 text/event-stream"
        );
        assert!(
            sse.get("application/json").is_none(),
            "SSE 端点不能声明为普通 JSON"
        );

        for path in BACKUP_POST_PATHS {
            let op = &doc["paths"][path]["post"];
            assert!(
                op["responses"]["202"].is_object(),
                "{path} 必须声明 detach 的 202"
            );
            assert_eq!(
                op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
                "#/components/schemas/RunRequest"
            );
        }

        for schema in [
            "ApiError",
            "Identity",
            "RunRequest",
            "RunView",
            "RunResponse",
            "Health",
        ] {
            assert!(
                doc["components"]["schemas"].get(schema).is_some(),
                "缺少 schema {schema}"
            );
        }
    }

    #[test]
    fn schemas_contain_no_secret_like_fields() {
        let doc = document();
        let schemas = serde_json::to_string(&doc["components"]["schemas"])
            .expect("schemas 必须可序列化")
            .to_ascii_lowercase();
        for banned in ["password", "token", "hash", "secret"] {
            assert!(
                !schemas.contains(banned),
                "schema 文本不能出现 {banned}：{schemas}"
            );
        }

        let run_request = &doc["components"]["schemas"]["RunRequest"]["properties"];
        for banned in ["password", "token", "hash", "secret"] {
            assert!(
                run_request.get(banned).is_none(),
                "RunRequest 不能暴露 {banned} 字段"
            );
        }

        let whole = serde_json::to_string(&doc)
            .expect("文档必须可序列化")
            .to_ascii_lowercase();
        for banned in ["password", "token", "hash", "secret"] {
            assert!(!whole.contains(banned), "文档不能出现 {banned}");
        }
    }

    #[tokio::test]
    async fn openapi_route_is_public_and_serves_versioned_json() {
        let cfg = zaobot_core::config::test_config("openapi");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let app = crate::build_router(crate::state::AppState::for_test(cfg, db));

        // 不带 cookie / API Key：公开可读。
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/openapi.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "OpenAPI 必须公开可读");
        assert_eq!(
            resp.headers().get(CONTENT_TYPE).unwrap().to_str().unwrap(),
            "application/json"
        );
        assert_eq!(
            resp.headers().get(CACHE_CONTROL).unwrap().to_str().unwrap(),
            "no-store"
        );

        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let doc: Value = serde_json::from_slice(&bytes).expect("响应必须是 JSON");
        assert_eq!(doc["openapi"], "3.1.0");
        assert_eq!(doc["info"]["version"], env!("CARGO_PKG_VERSION"));
    }

    /// OpenAPI 与真实路由防漂移：文档中的每个 v1 路径都必须被路由接住。
    /// 未认证的 v1 请求返回 401/405/400；只有不存在的路径才会落
    /// `api_version_not_supported` 的 JSON 404。
    #[tokio::test]
    async fn v1_openapi_paths_are_served_not_fallback() {
        fn concretize(path: &str) -> String {
            let mut out = String::new();
            let mut in_brace = false;
            for c in path.chars() {
                match c {
                    '{' => in_brace = true,
                    '}' => {
                        in_brace = false;
                        out.push('x');
                    }
                    _ if !in_brace => out.push(c),
                    _ => {}
                }
            }
            out
        }
        let cfg = zaobot_core::config::test_config("v1_openapi_drift");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let app = crate::build_router(crate::state::AppState::for_test(cfg, db));
        let doc = v1_document();
        let paths = doc["paths"].as_object().unwrap();
        assert!(paths.len() >= 20);
        for path in paths.keys() {
            let uri = concretize(path);
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(&uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            if resp.status() == StatusCode::NOT_FOUND {
                let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                assert_ne!(
                    body["code"], "api_version_not_supported",
                    "OpenAPI 声明了未注册路径 {path}"
                );
            }
        }
    }
}
