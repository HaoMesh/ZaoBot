//! MCP Server（ADR-045）：API Key 认证的 JSON-RPC 2.0 over HTTP。
//!
//! 端点固定为 `POST /api/mcp`，使用 Streamable HTTP 的 JSON 响应模式：
//! 不提供 SSE（`GET` 返回 405），不保存会话（`DELETE` 返回 204，
//! `initialize` 不签发也不校验 `Mcp-Session-Id`）。
//!
//! 安全边界：
//!
//! - 只接受 `Authorization: Bearer zb_...` 或 `X-API-Key`，**没有 cookie
//!   回退**。无效 / 过期 / 撤销 → 401；scope 不允许 → 403。
//! - 工具集合是代码里的固定表，只有只读查询（含 `zaobot_playbooks_list`
//!   剧本目录）、`site_backup` / `db_dump` 两个备份剧本、低风险直执行的
//!   `zaobot_run_safe_playbook`（`execute` scope），以及只创建草稿的
//!   `zaobot_propose_playbook`（`propose` scope）；
//!   没有批准 / 驳回 / 执行提案的工具，也没有任意 HTTP / shell / SQL / 文件
//!   工具。低风险剧本在 `execute` scope 下可以直接执行（写运行记录与审计）；
//!   危险 / 敏感 / 再认证剧本只能走提案，批准与执行提案只能由人在面板界面完成。
//! - 工具实现直接调用既有 `pub` handler（`State` + `AuthUser`），不另建
//!   DB/探测层，也不经过 HTTP 代理；运行记录里身份是 `api:<name>`。
//! - `tools/list` 按 scope 过滤；`tools/call` 在 scope 不足时返回
//!   `isError:true`，**不执行**。（ADR-045 §2.4）
//!
//! 备份工具 `detach=true`：只创建运行并入队，立刻返回 `run_id`，客户端用
//! `zaobot_run_get` 轮询，不等待长备份。

use crate::api_keys;
use crate::auth::{AuthUser, ClientIp, request_client_ip, request_path};
use crate::error::ApiError;
use crate::routes_apps;
use crate::routes_overview;
use crate::routes_playbook::{self, RunReq, RunsQuery};
use crate::routes_runtimes;
use crate::routes_site;
use crate::state::AppState;
use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::ALLOW;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use zaobot_core::model::Identity;
use zaobot_tools::ToolProvider;

/// 最新协议版本。客户端请求 [`PROTOCOL_PREVIOUS`] 时回显它，其余一律回最新。
const PROTOCOL_LATEST: &str = "2025-06-18";
const PROTOCOL_PREVIOUS: &str = "2025-03-26";
const JSONRPC_VERSION: &str = "2.0";

/// 工具结果读取上限。运行列表/总览都是小 JSON；8 MiB 足够宽，且避免
/// 一个坏 handler 把内存吃满。
const MAX_TOOL_RESULT_BYTES: usize = 8 * 1024 * 1024;

/// 剧本目录一次最多返回多少条。内置目录只有几十个，200 是防御性上限。
const PLAYBOOK_CATALOG_MAX: u32 = 200;
const PLAYBOOK_CATALOG_DEFAULT: u32 = 100;

// ---------------------------------------------------------------------------
// 认证
// ---------------------------------------------------------------------------

/// MCP 专用认证结果。与 [`AuthUser`] 分开：MCP 需要 scopes 做工具级过滤，
/// 且**绝不**接受浏览器 cookie。
pub struct McpAuth {
    pub identity: Identity,
    pub scopes: Vec<String>,
    pub ip: String,
}

impl FromRequestParts<AppState> for McpAuth {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        // 只接受 API Key。没有 Bearer / X-API-Key（包括只有 cookie）→ 401。
        if !api_keys::has_api_key_header(&parts.headers) {
            return Err(ApiError::Unauthorized);
        }
        let token = api_keys::extract_api_key(&parts.headers).ok_or(ApiError::Unauthorized)?;
        let ip = request_client_ip(parts, state);
        let method = parts.method.clone();
        // nest 之后 `parts.uri` 只剩 `/mcp`；scope 白名单必须用客户端实际
        // 请求的路径（`/api/mcp`），与 AuthUser 的 API Key 分支保持一致。
        let path = request_path(parts).to_string();
        let (identity, scopes) = api_keys::authenticate_scoped(state, &token, &method, &path, &ip)?;
        Ok(Self {
            identity,
            scopes,
            ip,
        })
    }
}

// ---------------------------------------------------------------------------
// JSON-RPC 入口
// ---------------------------------------------------------------------------

/// `POST /api/mcp`。所有 JSON-RPC 响应都是 HTTP 200；通知是 202 空体。
pub async fn handle(
    State(state): State<AppState>,
    auth: McpAuth,
    Json(body): Json<Value>,
) -> Response {
    let Value::Object(req) = body else {
        return rpc_error(
            Value::Null,
            -32600,
            "Invalid Request：请求体必须是 JSON-RPC 2.0 对象（不支持批量）",
        );
    };

    let id = req.get("id").cloned();
    let version_ok = req.get("jsonrpc").and_then(Value::as_str) == Some(JSONRPC_VERSION);
    let method = match req.get("method").and_then(Value::as_str) {
        Some(method) if version_ok && !method.is_empty() => method,
        _ => {
            return rpc_error(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request：需要 jsonrpc=\"2.0\" 与 method",
            );
        }
    };

    // 通知（没有 id）：包括 `notifications/initialized`，一律 202、不回包。
    let Some(id) = id else {
        return StatusCode::ACCEPTED.into_response();
    };

    // id 只能是字符串、数字或 null（JSON-RPC 2.0 §4）。
    if !matches!(id, Value::String(_) | Value::Number(_) | Value::Null) {
        return rpc_error(Value::Null, -32600, "Invalid Request：id 类型不合法");
    }

    match method {
        "initialize" => {
            let requested = req
                .get("params")
                .and_then(Value::as_object)
                .and_then(|p| p.get("protocolVersion"))
                .and_then(Value::as_str);
            let protocol = if requested == Some(PROTOCOL_PREVIOUS) {
                PROTOCOL_PREVIOUS
            } else {
                PROTOCOL_LATEST
            };
            rpc_result(
                id,
                json!({
                    "protocolVersion": protocol,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": "zaobot-mcp",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": INSTRUCTIONS,
                }),
            )
        }
        "ping" => rpc_result(id, json!({})),
        "tools/list" => rpc_result(id, json!({ "tools": tools_for(&auth.scopes) })),
        "tools/call" => tools_call(&state, &auth, id, req.get("params")).await,
        other => rpc_error(id, -32601, format!("Method not found：{other}")),
    }
}

const INSTRUCTIONS: &str = "ZaoBot MCP：只暴露固定表的只读工具、两个备份剧本、低风险直执行与提案工具。工具按 API Key 的 scope 过滤：read、propose、execute 都可调用 zaobot_playbooks_list 查看剧本目录（id、参数元数据，不含敏感值）；read 还提供概览、站点、应用、运行时与运行记录查询；backups 提供 zaobot_site_backup / zaobot_db_dump，并可用 zaobot_runs_list / zaobot_run_get 轮询运行；propose 只提供 zaobot_propose_playbook（为危险 / 敏感 / 再认证剧本创建待人工批准的执行提案，绝不执行；需要口令等敏感参数的剧本会被拒绝）；execute 额外提供 zaobot_run_safe_playbook（直接执行低风险剧本：非 danger、无需当前密码再认证、无敏感参数，写运行记录与审计）。propose 不能执行剧本，execute 不能创建提案，两者可以同时授予。调用前先用 zaobot_playbooks_list 查准剧本 id 与参数名。批准只能在 ZaoBot 界面进行（可能要求当前密码）；MCP 没有批准、驳回或执行全部提案的工具。没有任意 HTTP、shell、SQL 或文件工具。备份工具只启动后台运行并立即返回 run_id，请用 zaobot_run_get 轮询状态。";

async fn tools_call(
    state: &AppState,
    auth: &McpAuth,
    id: Value,
    params: Option<&Value>,
) -> Response {
    let Some(params) = params.and_then(Value::as_object) else {
        return rpc_error(
            id,
            -32602,
            "Invalid params：tools/call 需要 {name, arguments}",
        );
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return rpc_error(id, -32602, "Invalid params：缺少工具名 name");
    };
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(args) = arguments.as_object() else {
        return rpc_result(id, tool_error("工具参数必须是对象"));
    };

    match call_tool(state, auth, name, args).await {
        Ok(text) => rpc_result(id, tool_success(text)),
        Err(message) => rpc_result(id, tool_error(message)),
    }
}

fn rpc_result(id: Value, result: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({ "jsonrpc": JSONRPC_VERSION, "id": id, "result": result })),
    )
        .into_response()
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "error": { "code": code, "message": message.into() },
        })),
    )
        .into_response()
}

fn tool_success(text: String) -> Value {
    json!({ "content": [{ "type": "text", "text": text }] })
}

fn tool_error(text: impl Into<String>) -> Value {
    json!({
        "content": [{ "type": "text", "text": text.into() }],
        "isError": true,
    })
}

// ---------------------------------------------------------------------------
// 传输层：GET 不提供 SSE，DELETE 无状态
// ---------------------------------------------------------------------------

/// `GET /api/mcp`：不提供 SSE 流。
pub async fn method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(ALLOW, "POST, DELETE")],
        Json(json!({ "error": "MCP 只支持 POST（JSON-RPC）；不提供 SSE" })),
    )
        .into_response()
}

/// `DELETE /api/mcp`：无状态会话，没有可终止的东西。
pub async fn delete() -> StatusCode {
    StatusCode::NO_CONTENT
}

// ---------------------------------------------------------------------------
// 工具表与 scope
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolScope {
    /// 只读 scope `read`。
    Read,
    /// 备份 scope `backups`。
    Backups,
    /// 执行提案 scope `propose`：只创建草稿，不能批准 / 执行。
    Propose,
    /// 低风险直执行 scope `execute`：真实执行非危险、无敏感参数、
    /// 无需再认证的剧本；不能批准 / 执行提案。
    Execute,
    /// 剧本目录：`read`、`propose` 或 `execute` 任一即可。propose 需要自查
    /// 剧本 id 与参数名才能构造提案；execute 也需要同一份元数据才能执行，
    /// 所以不要求额外的 read scope。
    Catalog,
    /// 运行记录：`read` 或 `backups` 任一即可（备份客户端要轮询）。
    Runs,
}

/// 固定工具表。新增工具必须在这里登记并单独评审 scope（ADR-045 §3）。
const TOOLS: &[(&str, ToolScope)] = &[
    ("zaobot_whoami", ToolScope::Read),
    ("zaobot_overview", ToolScope::Read),
    ("zaobot_sites_list", ToolScope::Read),
    ("zaobot_site_get", ToolScope::Read),
    ("zaobot_apps_list", ToolScope::Read),
    ("zaobot_app_instances", ToolScope::Read),
    ("zaobot_app_get", ToolScope::Read),
    ("zaobot_runtimes", ToolScope::Read),
    ("zaobot_playbooks_list", ToolScope::Catalog),
    ("zaobot_runs_list", ToolScope::Runs),
    ("zaobot_run_get", ToolScope::Runs),
    ("zaobot_site_backup", ToolScope::Backups),
    ("zaobot_db_dump", ToolScope::Backups),
    ("zaobot_run_safe_playbook", ToolScope::Execute),
    ("zaobot_propose_playbook", ToolScope::Propose),
];

fn tools_for(scopes: &[String]) -> Vec<Value> {
    let has_read = scopes.iter().any(|s| s == "read");
    let has_backups = scopes.iter().any(|s| s == "backups");
    let has_propose = scopes.iter().any(|s| s == "propose");
    let has_execute = scopes.iter().any(|s| s == "execute");
    TOOLS
        .iter()
        .filter(|(_, scope)| match scope {
            ToolScope::Read => has_read,
            ToolScope::Backups => has_backups,
            ToolScope::Propose => has_propose,
            ToolScope::Execute => has_execute,
            ToolScope::Catalog => has_read || has_propose || has_execute,
            ToolScope::Runs => has_read || has_backups,
        })
        .map(|(name, _)| {
            json!({
                "name": name,
                "description": tool_description(name),
                "inputSchema": tool_schema(name),
            })
        })
        .collect()
}

fn tool_description(name: &str) -> &'static str {
    match name {
        "zaobot_whoami" => "当前 API Key 的身份与 scope。",
        "zaobot_overview" => "面板总览：主机指标、站点/容器计数、服务与待处理事项。",
        "zaobot_sites_list" => "站点列表（ZaoBot 管理的 nginx 站点）。",
        "zaobot_site_get" => "单个站点详情，参数 domain。",
        "zaobot_apps_list" => "应用商店目录与可用性。",
        "zaobot_app_instances" => "已部署的应用实例。",
        "zaobot_app_get" => "单个应用详情，参数 id（应用 key）。",
        "zaobot_runtimes" => "运行时状态：PHP/Node/Docker 等探测结果。",
        "zaobot_playbooks_list" => {
            "只读：列出可执行的剧本目录（id、名称、分类、危险/再认证标记与参数元数据）。\
             调用 zaobot_run_safe_playbook / zaobot_propose_playbook 之前先用它查准剧本 id 与参数名；\
             不返回敏感默认值、示例值或任何口令。"
        }
        "zaobot_runs_list" => "运行记录列表，可选 limit 与 playbook_id。",
        "zaobot_run_get" => "单条运行记录详情，参数 id（运行 id）。",
        "zaobot_site_backup" => {
            "启动一次站点备份（后台运行），参数 domain，可选 site_root / backup_dir。"
        }
        "zaobot_db_dump" => {
            "启动一次数据库导出（后台运行），参数 database，可选 engine / connection / dump_file。"
        }
        "zaobot_run_safe_playbook" => {
            "直接执行一个低风险剧本（真实执行，需要 execute scope）：非危险、无敏感参数、\
             无需当前密码再认证，会写运行记录与审计。危险 / 敏感 / 再认证剧本会被拒绝，\
             请改用 zaobot_propose_playbook（propose scope）创建提案。"
        }
        "zaobot_propose_playbook" => {
            "为危险 / 敏感 / 再认证剧本创建待人工批准的执行提案（propose scope），不会执行。\
             低风险剧本需要 execute scope，用 zaobot_run_safe_playbook；需要口令等敏感参数的剧本会被拒绝；\
             批准在 ZaoBot 界面进行，可能要求当前密码。"
        }
        _ => "ZaoBot 工具",
    }
}

fn tool_schema(name: &str) -> Value {
    match name {
        "zaobot_site_get" => schema(
            json!({ "domain": { "type": "string", "description": "站点域名" } }),
            &["domain"],
        ),
        "zaobot_app_get" => schema(
            json!({ "id": { "type": "string", "description": "应用 key" } }),
            &["id"],
        ),
        "zaobot_runs_list" => schema(
            json!({
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 200,
                    "description": "返回条数，默认 20",
                },
                "playbook_id": { "type": "string", "description": "只看某个剧本" },
            }),
            &[],
        ),
        "zaobot_playbooks_list" => strict_schema(
            json!({
                "filter": {
                    "type": "string",
                    "description": "可选：按剧本 id / 名称 / 分类做不区分大小写的子串过滤",
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": PLAYBOOK_CATALOG_MAX,
                    "description": "返回条数，默认 100",
                },
            }),
            &[],
        ),
        "zaobot_run_get" => schema(
            json!({ "id": { "type": "string", "description": "运行 id" } }),
            &["id"],
        ),
        "zaobot_site_backup" => schema(
            json!({
                "domain": { "type": "string", "description": "要备份的站点域名" },
                "site_root": { "type": "string", "description": "ZaoBot 站点目录；缺省用数据目录下的 nginx" },
                "backup_dir": { "type": "string", "description": "备份目录；缺省用数据目录下的 backups/sites" },
            }),
            &["domain"],
        ),
        "zaobot_db_dump" => schema(
            json!({
                "engine": {
                    "type": "string",
                    "enum": ["mysql", "postgres"],
                    "description": "数据库引擎，默认 mysql",
                },
                "connection": { "type": "string", "description": "连接 id，默认 local" },
                "database": { "type": "string", "description": "要导出的库" },
                "dump_file": { "type": "string", "description": "备份文件名；缺省生成 <database>-<时间戳>.<sql|dump>" },
            }),
            &["database"],
        ),
        "zaobot_run_safe_playbook" => strict_schema(
            json!({
                "playbook_id": {
                    "type": "string",
                    "description": "要执行的剧本 id（必须是非危险、无敏感参数、无需当前密码再认证的剧本）",
                },
                "params": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "剧本参数，键名与剧本定义一致",
                },
                "reason": {
                    "type": "string",
                    "description": "为什么执行：一到三句，写进运行审计",
                },
            }),
            &["playbook_id", "reason"],
        ),
        "zaobot_propose_playbook" => strict_schema(
            json!({
                "playbook_id": {
                    "type": "string",
                    "description": "要提议执行的剧本 id",
                },
                "params": {
                    "type": "object",
                    "additionalProperties": { "type": "string" },
                    "description": "剧本参数，键名与剧本定义一致",
                },
                "reason": {
                    "type": "string",
                    "description": "为什么建议执行它：一到三句，给批准的人看",
                },
            }),
            &["playbook_id", "reason"],
        ),
        // 其余工具没有参数。
        _ => schema(json!({}), &[]),
    }
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

/// 严格 schema：根对象不接受额外字段，与 `AgentTools` 的
/// `deny_unknown_fields` 保持一致。旧工具保持原形状，避免改变既有客户端。
fn strict_schema(properties: Value, required: &[&str]) -> Value {
    let mut schema = schema(properties, required);
    if let Some(map) = schema.as_object_mut() {
        map.insert("additionalProperties".into(), json!(false));
    }
    schema
}

// ---------------------------------------------------------------------------
// 工具实现
// ---------------------------------------------------------------------------

async fn call_tool(
    state: &AppState,
    auth: &McpAuth,
    name: &str,
    args: &Map<String, Value>,
) -> Result<String, String> {
    match name {
        "zaobot_whoami" => {
            require_scope(auth, "read")?;
            Ok(pretty(json!({
                "user_id": auth.identity.user_id,
                "username": auth.identity.username,
                "scopes": auth.scopes,
            })))
        }
        "zaobot_overview" => {
            require_scope(auth, "read")?;
            let Json(value) =
                routes_overview::show(State(state.clone()), AuthUser(auth.identity.clone())).await;
            Ok(pretty(value))
        }
        "zaobot_sites_list" => {
            require_scope(auth, "read")?;
            let Json(value) =
                routes_site::list(State(state.clone()), AuthUser(auth.identity.clone()))
                    .await
                    .map_err(api_error_text)?;
            Ok(pretty(value))
        }
        "zaobot_site_get" => {
            require_scope(auth, "read")?;
            let domain = required_str(args, "domain")?.to_string();
            let Json(site) = routes_site::detail(
                State(state.clone()),
                AuthUser(auth.identity.clone()),
                Path(domain),
            )
            .await
            .map_err(api_error_text)?;
            Ok(pretty(json_of(site)?))
        }
        "zaobot_apps_list" => {
            require_scope(auth, "read")?;
            let Json(value) =
                routes_apps::list(State(state.clone()), AuthUser(auth.identity.clone()))
                    .await
                    .map_err(api_error_text)?;
            Ok(pretty(value))
        }
        "zaobot_app_instances" => {
            require_scope(auth, "read")?;
            let Json(value) =
                routes_apps::instances(State(state.clone()), AuthUser(auth.identity.clone()))
                    .await
                    .map_err(api_error_text)?;
            Ok(pretty(value))
        }
        "zaobot_app_get" => {
            require_scope(auth, "read")?;
            let id = required_str(args, "id")?.to_string();
            let Json(value) = routes_apps::detail(
                State(state.clone()),
                AuthUser(auth.identity.clone()),
                Path(id),
            )
            .await
            .map_err(api_error_text)?;
            Ok(pretty(value))
        }
        "zaobot_runtimes" => {
            require_scope(auth, "read")?;
            let Json(value) =
                routes_runtimes::show(State(state.clone()), AuthUser(auth.identity.clone()))
                    .await
                    .map_err(api_error_text)?;
            Ok(pretty(value))
        }
        "zaobot_runs_list" => {
            require_runs_scope(auth)?;
            let limit = optional_u32(args, "limit")?;
            let playbook_id = optional_str(args, "playbook_id")?;
            let response = routes_playbook::runs(
                State(state.clone()),
                AuthUser(auth.identity.clone()),
                Query(RunsQuery {
                    bot_id: None,
                    limit,
                    playbook_id,
                    active: None,
                    attention: None,
                }),
            )
            .await
            .map_err(api_error_text)?
            .into_response();
            Ok(pretty(response_json(response).await?))
        }
        "zaobot_run_get" => {
            require_runs_scope(auth)?;
            let id = required_str(args, "id")?.to_string();
            let response = routes_playbook::run_detail(
                State(state.clone()),
                AuthUser(auth.identity.clone()),
                Path(id),
                Query(RunsQuery {
                    limit: None,
                    playbook_id: None,
                    active: None,
                    attention: None,
                    bot_id: None,
                }),
            )
            .await
            .map_err(api_error_text)?
            .into_response();
            Ok(pretty(response_json(response).await?))
        }
        "zaobot_site_backup" => {
            require_scope(auth, "backups")?;
            let domain = required_str(args, "domain")?.to_string();
            let site_root = optional_str(args, "site_root")?.unwrap_or_else(|| {
                state
                    .cfg
                    .data_dir
                    .join("nginx")
                    .to_string_lossy()
                    .into_owned()
            });
            let backup_dir = optional_str(args, "backup_dir")?.unwrap_or_else(|| {
                state
                    .cfg
                    .data_dir
                    .join("backups/sites")
                    .to_string_lossy()
                    .into_owned()
            });
            let params = BTreeMap::from([
                ("domain".to_string(), domain),
                ("site_root".to_string(), site_root),
                ("backup_dir".to_string(), backup_dir),
            ]);
            let value = start_detached(state, auth, "site_backup", params).await?;
            backup_text(value)
        }
        "zaobot_db_dump" => {
            require_scope(auth, "backups")?;
            let database = required_str(args, "database")?.to_string();
            let engine = match optional_str(args, "engine")? {
                None => "mysql".to_string(),
                Some(raw) => match raw.to_ascii_lowercase().as_str() {
                    "mysql" => "mysql".to_string(),
                    "postgres" => "postgres".to_string(),
                    other => {
                        return Err(format!(
                            "参数 `engine` 只能是 mysql 或 postgres，收到 `{other}`"
                        ));
                    }
                },
            };
            let connection = optional_str(args, "connection")?.unwrap_or_else(|| "local".into());
            let dump_file = match optional_str(args, "dump_file")? {
                Some(file) => file,
                None => {
                    let ext = if engine == "postgres" { "dump" } else { "sql" };
                    let stamp = zaobot_playbook::time::fmt_stamp(zaobot_playbook::time::now_secs());
                    format!("{database}-{stamp}.{ext}")
                }
            };
            let params = BTreeMap::from([
                ("engine".to_string(), engine),
                ("connection".to_string(), connection),
                ("database".to_string(), database),
                ("dump_file".to_string(), dump_file),
            ]);
            let value = start_detached(state, auth, "db_dump", params).await?;
            backup_text(value)
        }
        "zaobot_playbooks_list" => {
            require_catalog_scope(auth)?;
            reject_unknown_args(args, &["filter", "limit"])?;
            let filter = optional_str(args, "filter")?;
            let limit = optional_u32(args, "limit")?
                .unwrap_or(PLAYBOOK_CATALOG_DEFAULT)
                .clamp(1, PLAYBOOK_CATALOG_MAX) as usize;
            let (items, total) = playbook_catalog(state, filter.as_deref(), limit)?;
            Ok(pretty(json!({
                "count": items.len(),
                "total": total,
                "truncated": total > items.len(),
                "items": items,
                "note": "只含能构造提案或执行请求的元数据：没有敏感默认值、示例值或口令。\
                         查准 id 与参数后：低风险剧本用 zaobot_run_safe_playbook（execute scope）直接执行，\
                         危险 / 敏感 / 再认证剧本用 zaobot_propose_playbook（propose scope）创建提案；\
                         批准只能由人在 ZaoBot 界面完成。",
            })))
        }
        "zaobot_run_safe_playbook" => {
            require_execute_scope(auth)?;
            // 与 `RunArgs` 的 `deny_unknown_fields` 对齐：多传字段直接拒绝。
            reject_unknown_args(args, &["playbook_id", "params", "reason"])?;
            let playbook_id = required_str(args, "playbook_id")?.to_string();
            let reason = required_str(args, "reason")?.to_string();
            let params = string_params(args)?;

            // Plan 权限 = 低风险直执行。危险 / 再认证 / 敏感参数剧本由
            // `run_playbook` 里与对话页完全相同的那道护栏拒绝，这里不另写一套。
            let tools = crate::propose::AgentTools::new(
                state.tools.clone(),
                state.db.clone(),
                state.engine.clone(),
                auth.identity.username.clone(),
                state.cfg.data_dir.clone(),
                crate::propose::AgentPermission::Plan,
                state.run_gate.clone(),
            )
            .with_inventory(state.inventory.clone());
            let json_args = json!({
                "playbook_id": playbook_id,
                "params": params,
                "reason": reason,
            });
            let raw = tools
                .call_json(crate::propose::RUN_TOOL, &json_args.to_string())
                .await;
            let envelope: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("执行工具返回了无法解析的结果：{e}"))?;
            if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
                // `run_playbook` 在动作之前拒绝，参数不会进入结果；只透传错误与提示。
                let error = envelope
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("安全剧本执行失败");
                return Err(match envelope.get("hint").and_then(Value::as_str) {
                    Some(hint) if !hint.is_empty() => format!("{error}（{hint}）"),
                    _ => error.to_string(),
                });
            }
            let data = envelope.get("data").cloned().unwrap_or(Value::Null);
            let run_id = data
                .get("run_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if run_id.is_empty() {
                return Err("执行工具没有返回运行 id".into());
            }
            Ok(pretty(json!({
                "run_id": run_id,
                "playbook_id": data.get("playbook_id").cloned().unwrap_or(Value::Null),
                "playbook_name": data.get("playbook_name").cloned().unwrap_or(Value::Null),
                "status": data.get("status").cloned().unwrap_or(Value::Null),
                "steps": data.get("steps").cloned().unwrap_or_else(|| json!([])),
                "next": "低风险剧本已执行并写运行记录与审计（trigger=agent）。\
                         危险 / 敏感 / 再认证动作请用 zaobot_propose_playbook 生成提案；\
                         批准只能在 ZaoBot 界面完成。",
            })))
        }
        "zaobot_propose_playbook" => {
            require_scope(auth, "propose")?;
            // 与 `ProposeArgs` 的 `deny_unknown_fields` 对齐：多传字段直接拒绝，
            // 而不是默默忽略。params 必须是字符串到字符串的对象。
            reject_unknown_args(args, &["playbook_id", "params", "reason"])?;
            let playbook_id = required_str(args, "playbook_id")?.to_string();
            let reason = required_str(args, "reason")?.to_string();
            let params = string_params(args)?;

            // 与对话页「计划」模式同一套工具：只落草稿，没有任何执行入口。
            // 审批流仍走 `/api/drafts/*`，需要登录会话与（必要时）当前密码。
            let tools = crate::propose::AgentTools::new(
                state.tools.clone(),
                state.db.clone(),
                state.engine.clone(),
                auth.identity.username.clone(),
                state.cfg.data_dir.clone(),
                crate::propose::AgentPermission::Plan,
                state.run_gate.clone(),
            )
            .with_inventory(state.inventory.clone());
            let json_args = json!({
                "playbook_id": playbook_id,
                "params": params,
                "reason": reason,
            });
            let raw = tools
                .call_json(crate::propose::PROPOSE_TOOL, &json_args.to_string())
                .await;
            let envelope: Value = serde_json::from_str(&raw)
                .map_err(|e| format!("提案工具返回了无法解析的结果：{e}"))?;
            if envelope.get("ok").and_then(Value::as_bool) != Some(true) {
                // propose 路径已经清洗过敏感值；这里只透传它给出的错误与提示。
                let error = envelope
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("提案创建失败");
                return Err(match envelope.get("hint").and_then(Value::as_str) {
                    Some(hint) if !hint.is_empty() => format!("{error}（{hint}）"),
                    _ => error.to_string(),
                });
            }
            let data = envelope.get("data").cloned().unwrap_or(Value::Null);
            let draft_id = data
                .get("draft_id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if draft_id.is_empty() {
                return Err("提案工具没有返回草稿 id".into());
            }
            Ok(pretty(json!({
                "draft_id": draft_id,
                "playbook_id": data.get("playbook_id").cloned().unwrap_or(Value::Null),
                "playbook_name": data.get("playbook_name").cloned().unwrap_or(Value::Null),
                "status": "draft",
                "dry_run": true,
                "params": data.get("params").cloned().unwrap_or(Value::Null),
                "plan": data.get("plan").cloned().unwrap_or_else(|| json!([])),
                "expires_in_secs": data.get("expires_in_secs").cloned().unwrap_or(Value::Null),
                "next": "提案已生成，等人在 ZaoBot 界面批准。此工具不能批准或执行；批准时可能需要当前密码。",
            })))
        }
        other => Err(format!("未知工具 `{other}`：MCP 只提供固定工具表里的工具")),
    }
}

/// 启动一个 `detach=true` 的内置备份剧本。`routes_playbook::run` 会完成
/// 参数校验、绑定守卫、落库与排队；这里只把 JSON 响应读回来。
async fn start_detached(
    state: &AppState,
    auth: &McpAuth,
    playbook_id: &str,
    params: BTreeMap<String, String>,
) -> Result<Value, String> {
    let response = routes_playbook::run(
        State(state.clone()),
        AuthUser(auth.identity.clone()),
        ClientIp(auth.ip.clone()),
        Path(playbook_id.to_string()),
        Json(RunReq {
            params,
            dry_run: false,
            detach: true,
            password: None,
            // MCP 入口不承担 HTTP 手工执行路径的 confirm 校验。
            confirm: None,
        }),
    )
    .await
    .map_err(api_error_text)?;
    response_json(response).await
}

/// 备份工具的统一响应：run JSON + 显式的 run id（客户端轮询用）。
fn backup_text(value: Value) -> Result<String, String> {
    let run = value
        .get("run")
        .cloned()
        .ok_or_else(|| "启动备份失败：响应里没有运行记录".to_string())?;
    let run_id = run
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if run_id.is_empty() {
        return Err("启动备份失败：运行记录缺少 id".into());
    }
    Ok(pretty(json!({ "run_id": run_id, "run": run })))
}

fn require_scope(auth: &McpAuth, scope: &str) -> Result<(), String> {
    if auth.scopes.iter().any(|s| s == scope) {
        Ok(())
    } else {
        Err(format!("API Key 缺少 `{scope}` scope，工具未执行"))
    }
}

fn require_runs_scope(auth: &McpAuth) -> Result<(), String> {
    if auth.scopes.iter().any(|s| s == "read" || s == "backups") {
        Ok(())
    } else {
        Err("API Key 缺少 `read` 或 `backups` scope，工具未执行".into())
    }
}

/// 低风险直执行需要独立的 `execute` scope。`propose` 只负责创建提案，
/// 不能执行剧本；两者分开是为了让「只能提议」的承诺可被审计与验证。
fn require_execute_scope(auth: &McpAuth) -> Result<(), String> {
    if auth.scopes.iter().any(|s| s == "execute") {
        Ok(())
    } else {
        Err("API Key 缺少 `execute` scope：propose 只能创建提案，执行低风险剧本需要 execute scope，工具未执行".into())
    }
}

/// 剧本目录对 `read`、`propose` 与 `execute` 都开放：propose 要能自查
/// 剧本 id 与参数名才能构造提案，execute 也需要同一份元数据才能执行。
fn require_catalog_scope(auth: &McpAuth) -> Result<(), String> {
    if auth
        .scopes
        .iter()
        .any(|s| s == "read" || s == "propose" || s == "execute")
    {
        Ok(())
    } else {
        Err("API Key 缺少 `read`、`propose` 或 `execute` scope，工具未执行".into())
    }
}

/// 与工具 schema 的 `additionalProperties:false` 对齐：多传字段直接拒绝，
/// 而不是默默忽略。模型下轮就能按错误信息改回正确形状。
fn reject_unknown_args(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in args.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("未知参数 `{key}`"));
        }
    }
    Ok(())
}

/// 可提议的剧本目录：内置 + 自定义，按 `filter`（id / 名称 / 分类，
/// 不区分大小写）过滤后最多取 `limit` 条。
///
/// **只输出元数据**：参数默认值仅在参数非敏感时附带；`sensitive` / secret
/// 参数不输出默认值，也从不输出 placeholder、示例值或任何口令。
fn playbook_catalog(
    state: &AppState,
    filter: Option<&str>,
    limit: usize,
) -> Result<(Vec<Value>, usize), String> {
    let mut books =
        zaobot_playbook::builtin::load().map_err(|e| format!("读取内置剧本失败：{e}"))?;
    for (_, yaml) in state
        .db
        .list_custom_playbooks()
        .map_err(|e| format!("读取自定义剧本失败：{e}"))?
    {
        if let Ok(pb) = zaobot_playbook::Playbook::from_yaml(&yaml) {
            books.push(pb);
        }
    }

    let needle = filter
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(str::to_ascii_lowercase);
    let matching: Vec<&zaobot_playbook::Playbook> = books
        .iter()
        .filter(|pb| {
            needle.as_ref().is_none_or(|needle| {
                pb.id.to_ascii_lowercase().contains(needle)
                    || pb.name.to_ascii_lowercase().contains(needle)
                    || pb.category.to_ascii_lowercase().contains(needle)
            })
        })
        .collect();

    let total = matching.len();
    let items = matching
        .into_iter()
        .take(limit)
        .map(playbook_catalog_item)
        .collect();
    Ok((items, total))
}

fn playbook_catalog_item(pb: &zaobot_playbook::Playbook) -> Value {
    let params: Vec<Value> = pb
        .params
        .iter()
        .map(|p| {
            // 与 Agent `playbook_list` 共用同一个序列化：敏感参数省略 default。
            let mut item = crate::propose::param_metadata(p);
            if !p.options.is_empty() {
                item["options"] = json!(p.options);
            }
            item
        })
        .collect();
    json!({
        "id": pb.id,
        "name": pb.name,
        "category": pb.category,
        "description": pb.description,
        "danger": pb.danger,
        "reauth": pb.requires_reauth(),
        "params": params,
    })
}

// ---------------------------------------------------------------------------
// 参数与响应转换
// ---------------------------------------------------------------------------

fn required_str<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("参数 `{key}` 必须是非空字符串"))
}

fn optional_str(args: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => {
            let value = raw.trim();
            Ok(if value.is_empty() {
                None
            } else {
                Some(value.to_string())
            })
        }
        Some(_) => Err(format!("参数 `{key}` 必须是字符串")),
    }
}

fn optional_u32(args: &Map<String, Value>, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .map(Some)
            .ok_or_else(|| format!("参数 `{key}` 必须是非负整数")),
        Some(_) => Err(format!("参数 `{key}` 必须是整数")),
    }
}

/// `params` 必须是字符串到字符串的对象；缺省是空表。与 `RunArgs` /
/// `ProposeArgs` 的 `BTreeMap<String, String>` 形状一致。
fn string_params(args: &Map<String, Value>) -> Result<BTreeMap<String, String>, String> {
    match args.get("params") {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(map)) => {
            let mut out = BTreeMap::new();
            for (key, value) in map {
                let Some(value) = value.as_str() else {
                    return Err(format!("参数 `params.{key}` 必须是字符串"));
                };
                out.insert(key.clone(), value.to_string());
            }
            Ok(out)
        }
        Some(_) => Err("参数 `params` 必须是字符串到字符串的对象".into()),
    }
}

fn pretty(value: Value) -> String {
    serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
}

fn json_of<T: serde::Serialize>(value: T) -> Result<Value, String> {
    serde_json::to_value(value).map_err(|e| format!("序列化结果失败：{e}"))
}

async fn response_json(response: Response) -> Result<Value, String> {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), MAX_TOOL_RESULT_BYTES)
        .await
        .map_err(|e| format!("读取响应失败：{e}"))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| format!("解析响应失败（HTTP {}）：{e}", status.as_u16()))
}

/// 把 handler 的 [`ApiError`] 变成可读文本。响应体里的 `error`/`hint`
/// 才是给用户看的；这里与 [`ApiError::into_response`] 的文案保持一致，
/// 不打印任何内部细节以外的内容（`Internal` 不含口令/密钥）。
fn api_error_text(err: ApiError) -> String {
    match err {
        ApiError::Unauthorized => "未认证：API Key 无效、已过期或已撤销".into(),
        ApiError::SessionIdleExpired => "会话因长时间未操作已过期".into(),
        ApiError::MustChangePassword => "初始密码尚未修改".into(),
        ApiError::ReauthFailed => "当前密码不正确".into(),
        ApiError::ReauthRequired => "该操作需要输入当前密码；MCP 没有密码输入面，不能执行".into(),
        ApiError::ConfirmRequired => {
            "该剧本需要逐字输入对象名确认；MCP 没有确认输入面，不能执行".into()
        }
        ApiError::ReauthNotSchedulable => "该剧本不能通过 MCP 执行".into(),
        ApiError::BadCredentials => "用户名或密码错误".into(),
        ApiError::BadRequest(message) => message,
        ApiError::Locked { retry_after } => {
            format!("尝试次数过多，请在 {retry_after} 秒后重试")
        }
        ApiError::RateLimited {
            message,
            retry_after,
            ..
        } => format!("{message}（{retry_after} 秒后重试）"),
        ApiError::NotFound(what) => format!("找不到 {what}"),
        ApiError::Internal(message) => format!("服务器内部错误：{message}"),
        ApiError::Forbidden(message) => message,
        ApiError::Timeout => "处理超时".into(),
        ApiError::Busy(message) => message,
        ApiError::Coded { message, .. } => message,
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::Value;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::model::DraftRecord;
    use zaobot_playbook::{Engine, Ownership};
    use zaobot_tools::{CommandRunner, MockRunner};

    /// 带 admin 用户与一把 API Key 的 state。执行器与引擎都换成 MockRunner：
    /// MCP 工具不应碰宿主（overview/apps 的探测走桩，备份剧本跑不起来也无妨，
    /// 用例只关心 run 记录在启动时就已落库）。
    fn key_state(
        scopes: &[&str],
        expires_at: Option<i64>,
        revoked: bool,
    ) -> (AppState, zaobot_core::Db, String) {
        let cfg = zaobot_core::config::test_config("mcp");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let uid = db
            .create_user(
                "admin",
                &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
                false,
            )
            .unwrap();
        let key = api_keys::generate_key();
        let now = zaobot_playbook::time::now_secs();
        let scopes: Vec<String> = scopes.iter().map(|s| (*s).to_string()).collect();
        db.insert_api_key(
            &key.id,
            "ops",
            &key.prefix,
            &key.token_hash,
            &scopes,
            now,
            uid,
            "admin",
            expires_at,
        )
        .unwrap();
        if revoked {
            assert!(db.revoke_api_key(&key.id, now).unwrap());
        }

        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let mut state = AppState::for_test(cfg, db.clone()).with_runner(runner.clone());
        let engine = Engine::new(runner);
        engine.set_ownership(Ownership::permissive());
        engine.set_zaobot_value("data_dir", state.cfg.data_dir.to_string_lossy().to_string());
        engine.set_zaobot_value(
            "db_backup_dir",
            state
                .cfg
                .data_dir
                .join("backups/db")
                .to_string_lossy()
                .to_string(),
        );
        state.engine = Arc::new(engine);
        (state, db, key.token)
    }

    fn app_with(scopes: &[&str]) -> (Router, zaobot_core::Db, String) {
        let (state, db, token) = key_state(scopes, None, false);
        (crate::build_router(state), db, token)
    }

    fn rpc(method: &str, params: Value) -> Value {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params })
    }

    fn tool_call(name: &str, arguments: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments },
        })
    }

    async fn post(app: &Router, token: Option<&str>, body: &Value) -> Response {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/mcp")
            .header("content-type", "application/json");
        if let Some(token) = token {
            builder = builder.header("authorization", format!("Bearer {token}"));
        }
        app.clone()
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap()
    }

    async fn call(app: &Router, token: &str, body: Value) -> (StatusCode, Value) {
        let response = post(app, Some(token), &body).await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    /// 直接给普通 HTTP 端点发一个 API Key 请求，只看状态码。
    async fn api_key_status(
        app: &Router,
        method: &str,
        uri: &str,
        token: &str,
        body: Option<Value>,
    ) -> StatusCode {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        let body = match body {
            Some(value) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        app.clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap()
            .status()
    }

    async fn tool_result(app: &Router, token: &str, name: &str, args: Value) -> Value {
        let (status, body) = call(app, token, tool_call(name, args)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["jsonrpc"], "2.0");
        body["result"].clone()
    }

    fn result_text(result: &Value) -> &str {
        result["content"][0]["text"].as_str().unwrap_or_default()
    }

    fn result_json(result: &Value) -> Value {
        serde_json::from_str(result_text(result))
            .unwrap_or_else(|e| panic!("工具结果不是 JSON：{e}\n{}", result_text(result)))
    }

    fn is_error(result: &Value) -> bool {
        result["isError"].as_bool() == Some(true)
    }

    fn tool_names(body: &Value) -> Vec<String> {
        body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    async fn login_cookie(app: &Router) -> String {
        let body = json!({"username": "admin", "password": "Admin-12345"});
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        response
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    // ---------------- 协议 ----------------

    #[tokio::test]
    async fn initialize_reports_version_capabilities_and_server_info() {
        let (app, _db, token) = app_with(&["read"]);

        let (status, body) = call(
            &app,
            &token,
            rpc("initialize", json!({ "protocolVersion": "2025-06-18" })),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], 1);
        assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(
            body["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert_eq!(body["result"]["serverInfo"]["name"], "zaobot-mcp");
        assert_eq!(
            body["result"]["serverInfo"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        let instructions = body["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("read"), "{instructions}");
        assert!(instructions.contains("backups"), "{instructions}");

        // 客户端请求上一个受支持版本时回显。
        let (_, body) = call(
            &app,
            &token,
            rpc("initialize", json!({ "protocolVersion": "2025-03-26" })),
        )
        .await;
        assert_eq!(body["result"]["protocolVersion"], "2025-03-26");

        // 不支持/缺省 → 最新版本。
        for params in [json!({ "protocolVersion": "2024-11-05" }), json!({})] {
            let (_, body) = call(&app, &token, rpc("initialize", params)).await;
            assert_eq!(body["result"]["protocolVersion"], PROTOCOL_LATEST);
        }
    }

    #[tokio::test]
    async fn ping_returns_empty_result() {
        let (app, _db, token) = app_with(&["read"]);
        let (status, body) = call(&app, &token, rpc("ping", json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["result"], json!({}));
    }

    #[tokio::test]
    async fn notifications_are_202_with_empty_body() {
        let (app, _db, token) = app_with(&["read"]);
        for method in ["notifications/initialized", "notifications/cancelled"] {
            let response = post(
                &app,
                Some(&token),
                &json!({ "jsonrpc": "2.0", "method": method }),
            )
            .await;
            assert_eq!(response.status(), StatusCode::ACCEPTED, "{method}");
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            assert!(bytes.is_empty(), "通知不能有响应体：{method}");
        }
    }

    #[tokio::test]
    async fn unknown_method_is_32601() {
        let (app, _db, token) = app_with(&["read"]);
        let (status, body) = call(&app, &token, rpc("resources/list", json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["error"]["code"], -32601);
        assert!(body.get("result").is_none());
    }

    #[tokio::test]
    async fn invalid_json_rpc_requests_are_32600() {
        let (app, _db, token) = app_with(&["read"]);

        // id 可识别时回显它（客户端才能对上号）；完全无法识别才是 null。
        for (body, expected_id) in [
            (json!({ "foo": "bar" }), Value::Null),
            (json!({ "jsonrpc": "2.0", "id": 1 }), json!(1)),
            (
                json!({ "jsonrpc": "1.0", "id": 1, "method": "ping" }),
                json!(1),
            ),
        ] {
            let (status, response) = call(&app, &token, body).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(response["error"]["code"], -32600, "{response}");
            assert_eq!(response["id"], expected_id, "{response}");
        }

        // 批量请求不支持：JSON 数组本身就是 Invalid Request。
        let response = post(&app, Some(&token), &json!([])).await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"]["code"], -32600);
    }

    #[tokio::test]
    async fn tools_call_requires_a_tool_name() {
        let (app, _db, token) = app_with(&["read"]);
        let (status, body) = call(
            &app,
            &token,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": { "arguments": {} },
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], 7);
        assert_eq!(body["error"]["code"], -32602);
    }

    #[tokio::test]
    async fn get_is_405_and_delete_is_204() {
        let (state, _db, _token) = key_state(&["read"], None, false);
        let app = crate::build_router(state);

        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/mcp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);

        let response = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/mcp")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
    }

    // ---------------- 认证与 scope ----------------

    #[tokio::test]
    async fn missing_or_cookie_only_credentials_are_401() {
        let (state, _db, _token) = key_state(&["read"], None, false);
        let app = crate::build_router(state);

        // 没有 Key 头。
        let response = post(&app, None, &rpc("ping", json!({}))).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

        // 有效浏览器 cookie 也不能用于 MCP。
        let cookie = login_cookie(&app).await;
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/mcp")
                    .header("content-type", "application/json")
                    .header("cookie", &cookie)
                    .body(Body::from(rpc("ping", json!({})).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn invalid_expired_and_revoked_keys_are_401() {
        let (state, _db, _token) = key_state(&["read"], None, false);
        let app = crate::build_router(state);
        let response = post(&app, Some("zb_dead_beef"), &rpc("ping", json!({}))).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "无效 Key");

        let past = zaobot_playbook::time::now_secs() - 10;
        let (state, _db, token) = key_state(&["read"], Some(past), false);
        let app = crate::build_router(state);
        let response = post(&app, Some(&token), &rpc("ping", json!({}))).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "过期 Key");

        let (state, _db, token) = key_state(&["read"], None, true);
        let app = crate::build_router(state);
        let response = post(&app, Some(&token), &rpc("ping", json!({}))).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "已撤销 Key");
    }

    #[tokio::test]
    async fn read_key_lists_only_read_tools_and_cannot_start_backups() {
        let (app, db, token) = app_with(&["read"]);

        let (status, body) = call(&app, &token, rpc("tools/list", json!({}))).await;
        assert_eq!(status, StatusCode::OK);
        let names = tool_names(&body);
        for name in [
            "zaobot_whoami",
            "zaobot_overview",
            "zaobot_sites_list",
            "zaobot_site_get",
            "zaobot_apps_list",
            "zaobot_app_instances",
            "zaobot_app_get",
            "zaobot_runtimes",
            "zaobot_playbooks_list",
            "zaobot_runs_list",
            "zaobot_run_get",
        ] {
            assert!(
                names.iter().any(|n| n == name),
                "read 应看到 {name}：{names:?}"
            );
        }
        for name in [
            "zaobot_site_backup",
            "zaobot_db_dump",
            "zaobot_run_safe_playbook",
            "zaobot_propose_playbook",
        ] {
            assert!(!names.iter().any(|n| n == name), "read 不应看到 {name}");
        }

        // 直接调用备份工具：scope 不足，工具错误，且没有产生运行记录。
        for (name, args) in [
            ("zaobot_site_backup", json!({ "domain": "example.com" })),
            ("zaobot_db_dump", json!({ "database": "mydb" })),
        ] {
            let result = tool_result(&app, &token, name, args).await;
            assert!(is_error(&result), "{name} 应以工具错误拒绝");
            assert!(result_text(&result).contains("backups"), "{result}");
        }
        // read Key 也不能调用提案工具：不产生草稿。
        let result = tool_result(
            &app,
            &token,
            "zaobot_propose_playbook",
            json!({
                "playbook_id": "db_create",
                "params": { "database": "app" },
                "reason": "read 不该能提案"
            }),
        )
        .await;
        assert!(is_error(&result), "read 不应能提案");
        assert!(result_text(&result).contains("propose"), "{result}");
        // read Key 也不能调用安全直执行工具。
        let result = tool_result(
            &app,
            &token,
            "zaobot_run_safe_playbook",
            json!({
                "playbook_id": "nginx_test",
                "params": {},
                "reason": "read 不该能执行"
            }),
        )
        .await;
        assert!(is_error(&result), "read 不应能执行安全剧本");
        assert!(result_text(&result).contains("execute"), "{result}");
        assert!(
            result_text(&result).contains("propose 只能创建提案"),
            "{result}"
        );
        assert!(db.list_drafts(None, 10).unwrap().is_empty());
        assert!(
            db.list_runs_filtered(10, None).unwrap().is_empty(),
            "scope 不足时不能执行任何剧本"
        );
    }

    #[tokio::test]
    async fn backups_key_sees_backup_and_run_tools_but_not_read_tools() {
        let (app, _db, token) = app_with(&["backups"]);

        let (_, body) = call(&app, &token, rpc("tools/list", json!({}))).await;
        let names = tool_names(&body);
        assert_eq!(
            names,
            vec![
                "zaobot_runs_list",
                "zaobot_run_get",
                "zaobot_site_backup",
                "zaobot_db_dump"
            ],
            "backups 只看得到运行记录与两个备份工具"
        );

        // 只读工具直接调用被拒绝，不执行。
        for (name, args) in [
            ("zaobot_whoami", json!({})),
            ("zaobot_sites_list", json!({})),
            ("zaobot_overview", json!({})),
        ] {
            let result = tool_result(&app, &token, name, args).await;
            assert!(is_error(&result), "{name} 应以工具错误拒绝");
            assert!(result_text(&result).contains("read"), "{result}");
        }

        // 运行记录轮询可用。
        let result = tool_result(&app, &token, "zaobot_runs_list", json!({})).await;
        assert!(!is_error(&result), "{result}");
        assert_eq!(result_json(&result)["items"], json!([]));

        // backups 单独也不够：剧本目录只对 read / propose / execute 开放。
        let result = tool_result(&app, &token, "zaobot_playbooks_list", json!({})).await;
        assert!(is_error(&result), "{result}");
        assert!(result_text(&result).contains("execute"), "{result}");
    }

    // ---------------- 提案工具（propose scope） ----------------

    #[tokio::test]
    async fn propose_key_sees_catalog_and_propose_tool_and_creates_a_draft() {
        let (app, db, token) = app_with(&["propose"]);

        // propose 也能进 MCP；目录 + 提案工具，且不借 read / execute 的工具。
        let (status, body) = call(&app, &token, rpc("tools/list", json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            tool_names(&body),
            vec!["zaobot_playbooks_list", "zaobot_propose_playbook"],
            "propose 只看得到目录与提案工具，看不到低风险直执行"
        );
        let catalog_tool = &body["result"]["tools"][0];
        assert_eq!(catalog_tool["inputSchema"]["additionalProperties"], false);
        let tool = &body["result"]["tools"][1];
        assert_eq!(tool["inputSchema"]["type"], "object");
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(
            tool["inputSchema"]["required"],
            json!(["playbook_id", "reason"])
        );
        assert_eq!(
            tool["inputSchema"]["properties"]["params"]["additionalProperties"]["type"],
            "string"
        );

        // 提案 Key 能自查目录，propose scope 自足。
        let result = tool_result(
            &app,
            &token,
            "zaobot_playbooks_list",
            json!({ "filter": "db_create" }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        assert_eq!(value["count"], 1, "{value}");
        assert_eq!(value["items"][0]["id"], "db_create");
        assert!(
            value["items"][0]["params"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "database" && p["required"] == true),
            "{value}"
        );

        // 只读 / 备份工具直接调用被 scope 拒绝，不执行任何东西。
        for (name, scope) in [
            ("zaobot_whoami", "read"),
            ("zaobot_runs_list", "read"),
            ("zaobot_site_backup", "backups"),
        ] {
            let result = tool_result(&app, &token, name, json!({})).await;
            assert!(is_error(&result), "{name} 应以工具错误拒绝");
            assert!(result_text(&result).contains(scope), "{result}");
        }
        assert!(db.list_runs_filtered(10, None).unwrap().is_empty());

        // propose-only 不获得 execute：低风险直执行被拒且不产生运行记录。
        let result = tool_result(
            &app,
            &token,
            "zaobot_run_safe_playbook",
            json!({
                "playbook_id": "nginx_test",
                "params": {},
                "reason": "propose-only 不该能执行"
            }),
        )
        .await;
        assert!(is_error(&result), "propose-only 不应能执行安全剧本");
        assert!(result_text(&result).contains("execute"), "{result}");
        assert!(
            result_text(&result).contains("propose 只能创建提案"),
            "{result}"
        );
        assert!(
            db.list_runs_filtered(10, None).unwrap().is_empty(),
            "被拒的直执行不能写运行记录"
        );

        // 非敏感剧本：落草稿、返回 draft id 与预演计划，不创建运行记录。
        let result = tool_result(
            &app,
            &token,
            "zaobot_propose_playbook",
            json!({
                "playbook_id": "db_create",
                "params": { "database": "app" },
                "reason": "用户要求新建一个库"
            }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        let draft_id = value["draft_id"].as_str().unwrap();
        assert!(draft_id.starts_with("dr_"), "{value}");
        assert_eq!(value["playbook_id"], "db_create");
        assert_eq!(value["status"], "draft");
        assert_eq!(value["dry_run"], true);
        assert!(
            value["plan"].to_string().contains("CREATE DATABASE app"),
            "{value}"
        );
        assert_eq!(value["expires_in_secs"], DraftRecord::TTL_SECS);

        let drafts = db.list_drafts(Some("draft"), 10).unwrap();
        assert_eq!(drafts.len(), 1, "必须落一条草稿");
        assert_eq!(drafts[0].id, draft_id);
        assert_eq!(drafts[0].playbook_id, "db_create");
        assert_eq!(drafts[0].status, "draft");
        assert_eq!(drafts[0].created_by, "api:ops", "身份必须可追溯");
        assert!(
            db.list_runs_filtered(10, None).unwrap().is_empty(),
            "提案不能创建运行记录"
        );
    }

    /// execute Key 看得到目录与低风险直执行工具，但看不到提案工具；
    /// 目录元数据对 execute 自足，直接调用提案工具被拒且不落草稿。
    #[tokio::test]
    async fn execute_key_sees_catalog_and_run_tool_but_not_propose_tool() {
        let (app, db, token) = app_with(&["execute"]);

        let (status, body) = call(&app, &token, rpc("tools/list", json!({}))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            tool_names(&body),
            vec!["zaobot_playbooks_list", "zaobot_run_safe_playbook"],
            "execute 只看得到目录与低风险直执行"
        );

        let result = tool_result(
            &app,
            &token,
            "zaobot_playbooks_list",
            json!({ "filter": "db_create" }),
        )
        .await;
        assert!(!is_error(&result), "execute 必须能自查剧本目录：{result}");

        let result = tool_result(
            &app,
            &token,
            "zaobot_propose_playbook",
            json!({
                "playbook_id": "db_create",
                "params": { "database": "app" },
                "reason": "execute 不该能提案"
            }),
        )
        .await;
        assert!(is_error(&result), "execute 不应能提案");
        assert!(result_text(&result).contains("propose"), "{result}");
        assert!(
            db.list_drafts(None, 10).unwrap().is_empty(),
            "被拒的提案不能落草稿"
        );

        let result = tool_result(&app, &token, "zaobot_overview", json!({})).await;
        assert!(is_error(&result), "execute 不附带 read 工具");
        assert!(result_text(&result).contains("read"), "{result}");
    }

    #[tokio::test]
    async fn propose_tool_rejects_sensitive_and_secret_playbooks_without_leak() {
        const SENTINEL: &str = "ZAOBOT-MCP-PROPOSE-SENTINEL-7c1e";
        const SENSITIVE_CUSTOM: &str = r#"
id: mcp_sensitive_custom
name: MCP 敏感剧本
params:
  - name: token
    sensitive: true
  - name: dir
    kind: path
steps:
  - id: look
    action: dir_stat
    args: { path: "{{ params.dir }}" }
"#;

        let (app, db, token) = app_with(&["propose"]);
        db.upsert_custom_playbook("mcp_sensitive_custom", SENSITIVE_CUSTOM)
            .unwrap();

        for (playbook, params) in [
            (
                "app_deploy",
                json!({
                    "app": "redis",
                    "params": format!(r#"{{"REDIS_PASSWORD":"{SENTINEL}"}}"#),
                    "mode": "deploy",
                }),
            ),
            (
                "db_user_create",
                json!({ "user": "app", "password": SENTINEL }),
            ),
            (
                "mcp_sensitive_custom",
                json!({ "token": SENTINEL, "dir": "/tmp" }),
            ),
        ] {
            let result = tool_result(
                &app,
                &token,
                "zaobot_propose_playbook",
                json!({
                    "playbook_id": playbook,
                    "params": params,
                    "reason": "测试敏感剧本",
                }),
            )
            .await;
            assert!(is_error(&result), "{playbook} 必须被拒绝：{result}");
            assert!(
                result_text(&result).contains("只能由人直接执行"),
                "{playbook}：{result}"
            );
            assert!(
                !result.to_string().contains(SENTINEL),
                "{playbook} 的拒绝结果泄露口令：{result}"
            );
        }

        assert!(
            db.list_drafts(None, 10).unwrap().is_empty(),
            "被拒绝的提案不能落草稿"
        );
        assert!(db.list_runs_filtered(10, None).unwrap().is_empty());
        for entry in db.recent_audit(50).unwrap() {
            let detail = entry.detail.unwrap_or_default();
            assert!(!detail.contains(SENTINEL), "审计泄露口令：{detail}");
        }
    }

    /// execute Key 可以直执行低风险剧本；危险 / 再认证 / 敏感剧本走同一道
    /// 低风险护栏被拒，不留下运行记录，也不把口令带进工具结果。
    #[tokio::test]
    async fn execute_key_runs_safe_playbook_and_rejects_risky_ones() {
        const SENTINEL: &str = "ZAOBOT-MCP-RUN-SENTINEL-3ab9";

        let (app, db, token) = app_with(&["execute"]);

        // 低风险夹具：只读目录检查，MockRunner 下也能成功。
        let dir = std::env::temp_dir().join(format!("zaobot-mcp-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        db.upsert_custom_playbook(
            "mcp_safe_probe",
            &format!(
                "id: mcp_safe_probe
name: MCP 安全探针
description: 只读目录检查
steps:
  - id: stat
    name: 检查目录
    action: dir_stat
    args:
      path: \"{}\"
",
                dir.display()
            ),
        )
        .unwrap();
        // danger: false 但动作 `firewall_toggle` 在 ACTION_REAUTH 里：应按再认证拒绝。
        db.upsert_custom_playbook(
            "mcp_reauth_probe",
            "id: mcp_reauth_probe
name: MCP 再认证探针
params:
  - name: manager
    kind: string
steps:
  - id: toggle
    name: 切换防火墙
    action: firewall_toggle
    args:
      manager: \"{{ params.manager }}\"
      enable: \"false\"
",
        )
        .unwrap();

        // 安全剧本：直接执行，返回 run id / status / steps，写运行记录与审计。
        let result = tool_result(
            &app,
            &token,
            "zaobot_run_safe_playbook",
            json!({
                "playbook_id": "mcp_safe_probe",
                "params": {},
                "reason": "检查数据目录是否可读"
            }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        let run_id = value["run_id"].as_str().unwrap().to_string();
        assert!(run_id.starts_with("r_"), "{value}");
        assert_eq!(value["playbook_id"], "mcp_safe_probe");
        assert_eq!(value["status"], "ok", "{value}");
        assert!(value["steps"].is_array(), "{value}");
        let record = db.get_run(&run_id).unwrap().expect("运行记录必须已落库");
        assert_eq!(record.playbook_id, "mcp_safe_probe");
        assert_eq!(record.username, "api:ops", "身份必须可追溯");
        assert_eq!(record.trigger, "agent");
        assert!(!record.dry_run);
        assert!(
            db.recent_audit(20)
                .unwrap()
                .iter()
                .any(|a| a.action == "playbook_run"),
            "安全直执行必须写审计"
        );

        // 危险 / 再认证 / 口令参数：全部拒绝，不新增运行记录。
        for (playbook, params) in [
            ("site_delete", json!({ "domain": "example.com" })),
            ("app_destroy", json!({ "app": "redis" })),
            (
                "firewall_enable",
                json!({ "manager": "ufw", "zaobot_port": "20000" }),
            ),
            ("mcp_reauth_probe", json!({ "manager": "ufw" })),
            (
                "db_user_create",
                json!({ "user": "app", "password": SENTINEL }),
            ),
            (
                "app_deploy",
                json!({
                    "app": "redis",
                    "params": format!(r#"{{"REDIS_PASSWORD":"{SENTINEL}"}}"#),
                }),
            ),
        ] {
            let result = tool_result(
                &app,
                &token,
                "zaobot_run_safe_playbook",
                json!({
                    "playbook_id": playbook,
                    "params": params,
                    "reason": "越权直执行尝试"
                }),
            )
            .await;
            assert!(is_error(&result), "{playbook} 必须被拒绝：{result}");
            let text = result_text(&result);
            assert!(
                text.contains("低风险模式") || text.contains("再认证") || text.contains("敏感参数"),
                "{playbook}：{result}"
            );
            assert!(
                !result.to_string().contains(SENTINEL),
                "{playbook} 泄露了口令：{result}"
            );
        }

        let runs = db.list_runs_filtered(10, None).unwrap();
        assert_eq!(runs.len(), 1, "被拒的安全执行不能写运行记录");
        assert_eq!(runs[0].id, run_id);
        for entry in db.recent_audit(50).unwrap() {
            assert!(
                !entry.detail.unwrap_or_default().contains(SENTINEL),
                "审计泄露口令"
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// propose 只开 POST /api/mcp；普通 HTTP 的批准、驳回与剧本执行一律 403，
    /// 现有的 `/api/drafts/*` 人工审批语义不变。
    #[tokio::test]
    async fn propose_key_cannot_approve_reject_or_run_over_http() {
        let (app, db, token) = app_with(&["propose"]);
        db.insert_draft(&DraftRecord {
            id: "dr_http".into(),
            playbook_id: "db_create".into(),
            playbook_name: "新建数据库".into(),
            title: "测试提案".into(),
            reason: "测试".into(),
            params: r#"{"database":"app"}"#.into(),
            dry_report: "[]".into(),
            status: "draft".into(),
            created_by: "api:ops".into(),
            created_at: zaobot_playbook::time::now_secs(),
            decided_at: None,
            decided_by: None,
            run_id: None,
            bot_id: None,
        })
        .unwrap();

        for uri in [
            "/api/drafts/dr_http/approve",
            "/api/drafts/dr_http/reject",
            "/api/playbooks/db_create/run",
            "/api/playbooks/site_backup/run",
        ] {
            let status = api_key_status(&app, "POST", uri, &token, Some(json!({}))).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "POST {uri}");
        }
        for uri in [
            "/api/drafts",
            "/api/drafts/dr_http",
            "/api/sites",
            "/api/runs",
        ] {
            let status = api_key_status(&app, "GET", uri, &token, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "GET {uri}");
        }

        assert_eq!(
            db.get_draft("dr_http").unwrap().unwrap().status,
            "draft",
            "403 不能改变提案状态"
        );
        assert!(
            db.list_runs_filtered(10, None).unwrap().is_empty(),
            "403 不能启动任何剧本"
        );
    }

    // ---------------- 剧本目录（read / propose 只读工具） ----------------

    const CATALOG_SENTINEL: &str = "ZAOBOT-CATALOG-SENTINEL-a17f";

    #[tokio::test]
    async fn playbook_catalog_is_metadata_only_and_hides_sensitive_defaults() {
        const CUSTOM: &str = r#"
id: mcp_catalog_demo
name: MCP 目录示例
description: 用于测试目录脱敏
category: 测试
danger: true
reauth: true
params:
  - name: project
    label: 项目
    kind: string
    required: true
    default: keep-me
  - name: token
    label: 令牌
    kind: string
    sensitive: true
    default: ZAOBOT-CATALOG-SENTINEL-a17f
  - name: password
    label: 口令
    kind: secret
    default: ZAOBOT-CATALOG-SENTINEL-a17f
  - name: engine
    label: 引擎
    kind: choice
    options: [mysql, postgres]
steps:
  - id: look
    action: dir_stat
    args: { path: /tmp }
"#;
        let (app, db, token) = app_with(&["read"]);
        db.upsert_custom_playbook("mcp_catalog_demo", CUSTOM)
            .unwrap();

        let result = tool_result(
            &app,
            &token,
            "zaobot_playbooks_list",
            json!({ "filter": "mcp_catalog_demo" }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let text = result_text(&result);
        assert!(
            !text.contains(CATALOG_SENTINEL),
            "目录泄露敏感默认值：{text}"
        );
        assert!(
            !text.contains("placeholder"),
            "目录不输出 placeholder：{text}"
        );

        let value = result_json(&result);
        assert_eq!(value["count"], 1, "{value}");
        let item = &value["items"][0];
        assert_eq!(item["id"], "mcp_catalog_demo");
        assert_eq!(item["name"], "MCP 目录示例");
        assert_eq!(item["category"], "测试");
        assert_eq!(item["description"], "用于测试目录脱敏");
        assert_eq!(item["danger"], true);
        assert_eq!(item["reauth"], true);

        let params = item["params"].as_array().unwrap();
        assert_eq!(params.len(), 4);
        let project = params.iter().find(|p| p["name"] == "project").unwrap();
        assert_eq!(project["required"], true);
        assert_eq!(project["default"], "keep-me", "非敏感默认值可以给");
        let token_param = params.iter().find(|p| p["name"] == "token").unwrap();
        assert_eq!(token_param["sensitive"], true);
        assert!(
            token_param.get("default").is_none(),
            "敏感默认值必须省略：{token_param}"
        );
        let password = params.iter().find(|p| p["name"] == "password").unwrap();
        assert_eq!(password["kind"], "secret");
        assert_eq!(password["sensitive"], true, "kind: secret 隐式敏感");
        assert!(
            password.get("default").is_none(),
            "口令默认值必须省略：{password}"
        );
        let engine = params.iter().find(|p| p["name"] == "engine").unwrap();
        assert_eq!(engine["options"], json!(["mysql", "postgres"]));
    }

    #[tokio::test]
    async fn playbook_catalog_filter_limit_and_unknown_args_are_strict() {
        let (app, _db, token) = app_with(&["read"]);

        // 过滤 + 截断：内置的 db_* 剧本多于两条。
        let result = tool_result(
            &app,
            &token,
            "zaobot_playbooks_list",
            json!({ "filter": "db", "limit": 2 }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        assert_eq!(value["count"], 2, "{value}");
        assert!(value["total"].as_u64().unwrap() > 2, "{value}");
        assert_eq!(value["truncated"], true);
        for item in value["items"].as_array().unwrap() {
            let id = item["id"].as_str().unwrap().to_ascii_lowercase();
            assert!(id.contains("db"), "过滤结果不对：{id}");
        }

        // 严格 schema：未知参数直接拒绝。
        let result = tool_result(
            &app,
            &token,
            "zaobot_playbooks_list",
            json!({ "bogus": true }),
        )
        .await;
        assert!(is_error(&result), "{result}");
        assert!(result_text(&result).contains("未知参数"), "{result}");
    }

    #[tokio::test]
    async fn read_key_can_call_whoami_and_overview() {
        let (app, _db, token) = app_with(&["read"]);

        let result = tool_result(&app, &token, "zaobot_whoami", json!({})).await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        assert_eq!(value["username"], "api:ops");
        assert_eq!(value["user_id"], 1);
        assert_eq!(value["scopes"], json!(["read"]));

        let result = tool_result(&app, &token, "zaobot_overview", json!({})).await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        assert!(value.get("host").is_some(), "{value}");
        assert!(value.get("counts").is_some(), "{value}");
    }

    #[tokio::test]
    async fn runs_list_and_detail_are_json() {
        let (app, db, token) = app_with(&["read"]);
        db.insert_run(&zaobot_core::model::RunRecord {
            id: "r_mcp_1".into(),
            playbook_id: "site_backup".into(),
            playbook_name: "站点备份".into(),
            status: "ok".into(),
            dry_run: false,
            trigger: "manual".into(),
            started_at: 1,
            finished_at: Some(2),
            username: "api:ops".into(),
            params: "{}".into(),
            report: "[]".into(),
            acked_at: None,
            bot_id: None,
        })
        .unwrap();

        let result = tool_result(&app, &token, "zaobot_runs_list", json!({})).await;
        let value = result_json(&result);
        assert_eq!(value["items"][0]["id"], "r_mcp_1");

        let result = tool_result(&app, &token, "zaobot_run_get", json!({ "id": "r_mcp_1" })).await;
        assert!(!is_error(&result), "{result}");
        assert_eq!(result_json(&result)["run"]["id"], "r_mcp_1");

        // 不存在 → handler 错误转成工具错误，不是 500。
        let result = tool_result(&app, &token, "zaobot_run_get", json!({ "id": "nope" })).await;
        assert!(is_error(&result));
        assert!(result_text(&result).contains("找不到"), "{result}");
    }

    // ---------------- 备份工具 ----------------

    #[tokio::test]
    async fn site_backup_starts_a_detached_run_with_api_identity() {
        let (app, db, token) = app_with(&["backups"]);

        let result = tool_result(
            &app,
            &token,
            "zaobot_site_backup",
            json!({ "domain": "example.com" }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        let run_id = value["run_id"].as_str().unwrap();
        assert!(run_id.starts_with("r_"), "{run_id}");
        assert_eq!(value["run"]["id"], run_id);

        let record = db.get_run(run_id).unwrap().expect("运行记录必须已落库");
        assert_eq!(record.playbook_id, "site_backup");
        assert_eq!(record.username, "api:ops", "身份必须可追溯");
        assert_eq!(record.trigger, "manual");
        assert!(!record.dry_run);
        // site_root / backup_dir 缺省由 server 从数据目录计算。
        let params: Value = serde_json::from_str(&record.params).unwrap();
        assert_eq!(params["domain"], "example.com");
        assert!(
            params["site_root"].as_str().unwrap().ends_with("nginx"),
            "{params}"
        );
        assert!(
            params["backup_dir"]
                .as_str()
                .unwrap()
                .ends_with("backups/sites")
                || params["backup_dir"]
                    .as_str()
                    .unwrap()
                    .ends_with("backups\\sites"),
            "{params}"
        );
    }

    #[tokio::test]
    async fn db_dump_generates_the_default_filename_by_engine() {
        let (app, db, token) = app_with(&["backups"]);

        let result = tool_result(
            &app,
            &token,
            "zaobot_db_dump",
            json!({ "database": "mydb" }),
        )
        .await;
        assert!(!is_error(&result), "{result}");
        let value = result_json(&result);
        let record = db
            .get_run(value["run_id"].as_str().unwrap())
            .unwrap()
            .expect("db_dump 运行记录必须已落库");
        assert_eq!(record.playbook_id, "db_dump");
        assert_eq!(record.username, "api:ops");
        let params: Value = serde_json::from_str(&record.params).unwrap();
        assert_eq!(params["engine"], "mysql");
        assert_eq!(params["connection"], "local");
        let dump = params["dump_file"].as_str().unwrap();
        let rest = dump
            .strip_prefix("mydb-")
            .and_then(|s| s.strip_suffix(".sql"))
            .unwrap_or_else(|| panic!("缺省文件名形状不对：{dump}"));
        let (date, time) = rest.split_once('-').unwrap();
        assert_eq!(date.len(), 8, "{dump}");
        assert!(date.chars().all(|c| c.is_ascii_digit()), "{dump}");
        assert_eq!(time.len(), 6, "{dump}");
        assert!(time.chars().all(|c| c.is_ascii_digit()), "{dump}");

        // PostgreSQL 用 .dump 扩展名。
        let result = tool_result(
            &app,
            &token,
            "zaobot_db_dump",
            json!({ "engine": "postgres", "database": "mydb2" }),
        )
        .await;
        let value = result_json(&result);
        let record = db
            .get_run(value["run_id"].as_str().unwrap())
            .unwrap()
            .unwrap();
        let params: Value = serde_json::from_str(&record.params).unwrap();
        assert!(
            params["dump_file"].as_str().unwrap().starts_with("mydb2-"),
            "{params}"
        );
        assert!(
            params["dump_file"].as_str().unwrap().ends_with(".dump"),
            "{params}"
        );
    }

    #[tokio::test]
    async fn db_dump_rejects_missing_database_without_running() {
        let (app, db, token) = app_with(&["backups"]);
        let result = tool_result(&app, &token, "zaobot_db_dump", json!({})).await;
        assert!(is_error(&result));
        assert!(result_text(&result).contains("database"), "{result}");
        assert!(db.list_runs_filtered(10, None).unwrap().is_empty());
    }

    // ---------------- 固定工具表 ----------------

    #[tokio::test]
    async fn arbitrary_tools_are_rejected_without_running() {
        let (app, db, token) = app_with(&["read", "backups"]);
        for name in [
            "zaobot_shell",
            "http_request",
            "sql_query",
            "file_read",
            "zaobot_run_playbook",
            "zaobot_draft_approve",
            "zaobot_execute_all",
        ] {
            let result = tool_result(&app, &token, name, json!({})).await;
            assert!(is_error(&result), "{name} 必须被拒绝");
            assert!(result_text(&result).contains("未知工具"), "{result}");
        }
        assert!(db.list_runs_filtered(10, None).unwrap().is_empty());
    }

    #[tokio::test]
    async fn all_scopes_see_the_full_fixed_table() {
        let (app, _db, token) = app_with(&["read", "backups", "propose", "execute"]);
        let (_, body) = call(&app, &token, rpc("tools/list", json!({}))).await;
        let names = tool_names(&body);
        assert_eq!(names.len(), TOOLS.len());
        for (name, _) in TOOLS {
            assert!(names.iter().any(|n| n == name), "缺 {name}");
            assert!(
                body["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t["name"] == *name && t["inputSchema"]["type"] == "object"),
                "{name} 缺 inputSchema"
            );
        }
    }
}
