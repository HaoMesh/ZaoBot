//! MCP client (ADR-068): Streamable HTTP.
//!
//! Zao Bot consumes external MCP servers; this module owns the wire protocol.
//! Strict choices live here, not in the route:
//!
//! - `https` everywhere except `http` loopback (local development);
//! - link-local / cloud metadata addresses are rejected before any request;
//! - DNS is resolved once and pinned through `ClientBuilder::resolve` so a
//!   rebinding name cannot reach a different address between the check and the
//!   connection;
//! - redirects are disabled, connect timeout 10 s, call timeout 30 s, and
//!   response bodies are bounded (discovery 1 MiB, tool calls 512 KiB);
//!
//! Credentials never appear in errors or logs: [`McpError::safe_message`] only
//! returns fixed Chinese text plus an HTTP status code.

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderName, HeaderValue};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use zaobot_core::MasterKey;

const MAX_ENDPOINT_CHARS: usize = 300;
const MAX_TOKEN_CHARS: usize = 4096;
const DISCOVERY_BODY_LIMIT: usize = 1024 * 1024;
const CALL_BODY_LIMIT: usize = 512 * 1024;
const MAX_TOOL_DESCRIPTION_CHARS: usize = 2000;
const MAX_TOOL_SCHEMA_BYTES: usize = 16 * 1024;
const MAX_TOOL_PAGES: usize = 20;
const MAX_TOOLS: usize = 200;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const PROTOCOL_VERSION: &str = "2025-06-18";
const CLIENT_NAME: &str = "zao-bot";
const METADATA_V6: Ipv6Addr = Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

/// Safe, credential-free error surface for one connector operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpError {
    InvalidUrl,
    Http(u16),
    Timeout,
    TooLarge,
    Protocol(String),
    Network,
}

impl McpError {
    fn protocol(message: &str) -> Self {
        McpError::Protocol(message.to_string())
    }

    /// Text safe for API responses and audit details: no response body, no
    /// endpoint, no token or header value.
    pub fn safe_message(&self) -> String {
        match self {
            McpError::InvalidUrl => "端点无效或不在允许范围内".to_string(),
            McpError::Http(status) => format!("连接失败：HTTP {status}"),
            McpError::Timeout => "连接超时".to_string(),
            McpError::TooLarge => "响应过大".to_string(),
            McpError::Protocol(message) => message.clone(),
            McpError::Network => "连接失败：网络错误".to_string(),
        }
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.safe_message())
    }
}

impl std::error::Error for McpError {}

/// How to authenticate against one connector. `Debug` is redacted on purpose.
#[derive(Clone)]
pub enum McpAuth {
    None,
    Bearer(String),
    Header { name: String, value: String },
}

impl fmt::Debug for McpAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            McpAuth::None => f.write_str("McpAuth::None"),
            McpAuth::Bearer(_) => f.write_str("McpAuth::Bearer(****)"),
            McpAuth::Header { name, .. } => write!(f, "McpAuth::Header({name}, ****)"),
        }
    }
}

/// Stored credential wire format. `token` holds the bearer token or the
/// custom header value; the response never serializes this struct.
#[derive(Deserialize)]
struct StoredAuth {
    mode: String,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    header: Option<String>,
}

/// Encrypt a credential for `mcp_connectors.credential_enc`.
pub fn encrypt_auth(key: &MasterKey, auth: &McpAuth) -> Result<Vec<u8>, McpError> {
    let payload = match auth {
        McpAuth::None => json!({"mode": "none"}),
        McpAuth::Bearer(token) => json!({"mode": "bearer", "token": token}),
        McpAuth::Header { name, value } => {
            json!({"mode": "header", "header": name, "token": value})
        }
    };
    let text =
        serde_json::to_string(&payload).map_err(|_| McpError::protocol("连接器凭据无法序列化"))?;
    key.encrypt_str(&text)
        .map_err(|_| McpError::protocol("连接器凭据加密失败"))
}

/// Decrypt a stored credential. `auth_mode` comes from the connector row and
/// must match the stored payload. Missing/corrupt ciphertext is a safe error;
/// no plaintext is ever included in the message.
pub fn decrypt_auth(
    key: &MasterKey,
    auth_mode: &str,
    blob: Option<&[u8]>,
) -> Result<McpAuth, McpError> {
    if auth_mode == "none" {
        return Ok(McpAuth::None);
    }
    if !matches!(auth_mode, "bearer" | "header") {
        return Err(McpError::protocol("未知的连接器认证方式"));
    }
    let blob = blob.ok_or_else(|| McpError::protocol("连接器凭据缺失或损坏"))?;
    let text = key
        .decrypt_str(blob)
        .map_err(|_| McpError::protocol("连接器凭据无法解密（主密钥可能已更换）"))?;
    let stored: StoredAuth =
        serde_json::from_str(&text).map_err(|_| McpError::protocol("连接器凭据缺失或损坏"))?;
    if stored.mode != auth_mode {
        return Err(McpError::protocol("连接器凭据与认证方式不一致"));
    }
    let token = stored
        .token
        .filter(|token| !token.is_empty())
        .ok_or_else(|| McpError::protocol("连接器凭据缺失或损坏"))?;
    validate_token(&token)?;
    if auth_mode == "bearer" {
        return Ok(McpAuth::Bearer(token));
    }
    let name = stored
        .header
        .ok_or_else(|| McpError::protocol("连接器凭据缺失或损坏"))?;
    validate_auth_header_name(&name).map_err(|_| McpError::protocol("认证头名称不合法"))?;
    Ok(McpAuth::Header { name, value: token })
}

fn validate_token(token: &str) -> Result<(), McpError> {
    if token.is_empty()
        || token.chars().count() > MAX_TOKEN_CHARS
        || token.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(McpError::protocol("连接器凭据格式不合法"));
    }
    Ok(())
}

/// Header names usable as connector credentials. `[A-Za-z0-9-]{1,64}` and a
/// small blocklist for headers reqwest/HTTP owns.
pub fn validate_auth_header_name(name: &str) -> Result<(), String> {
    if !(1..=64).contains(&name.len())
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("认证头名称只能是 1..64 位字母、数字或短横线".into());
    }
    const BLOCKED: [&str; 4] = ["host", "content-length", "transfer-encoding", "connection"];
    if BLOCKED
        .iter()
        .any(|blocked| name.eq_ignore_ascii_case(blocked))
    {
        return Err("该认证头名称不允许自定义".into());
    }
    Ok(())
}

fn strip_brackets(host: &str) -> &str {
    host.trim_start_matches('[').trim_end_matches(']')
}

fn is_metadata_host(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case("metadata.google.internal") || host.eq_ignore_ascii_case("metadata")
}

fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.octets()[0] == 169 && v4.octets()[1] == 254,
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_ip(IpAddr::V4(v4));
            }
            (v6.segments()[0] & 0xffc0) == 0xfe80 || v6 == METADATA_V6
        }
    }
}

fn is_loopback_host(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4 == Ipv4Addr::LOCALHOST,
        Ok(IpAddr::V6(v6)) => v6 == Ipv6Addr::LOCALHOST,
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}

/// Validate and parse a connector endpoint.
///
/// Rules (ADR-068 v1): `https` only, except `http` for loopback. Userinfo is
/// rejected; link-local / cloud metadata addresses and host names are
/// rejected; the host must be present; the raw text is bounded to 300 chars.
pub fn validate_endpoint(raw: &str) -> Result<Url, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("端点不能为空".into());
    }
    if raw.chars().count() > MAX_ENDPOINT_CHARS {
        return Err(format!(
            "端点过长（{} 字符，上限 {MAX_ENDPOINT_CHARS}）",
            raw.chars().count()
        ));
    }
    let url = Url::parse(raw).map_err(|_| "端点不是合法的 URL".to_string())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("端点不能包含用户名或密码".into());
    }
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or_else(|| "端点缺少主机名".to_string())?;
    let bare = strip_brackets(host);
    if is_metadata_host(bare) {
        return Err("端点指向云元数据地址，已拒绝".into());
    }
    if let Ok(ip) = bare.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err("端点指向链路本地或元数据地址，已拒绝".into());
        }
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" => {
            if is_loopback_host(bare) {
                Ok(url)
            } else {
                Err("http 仅允许回环地址（localhost / 127.0.0.1 / ::1）".into())
            }
        }
        other => Err(format!("端点只支持 https（http 仅回环），收到 `{other}`")),
    }
}

/// Resolve the endpoint host once. Literal addresses are only checked; names
/// are resolved, rejected wholesale if any answer is forbidden, and pinned to
/// the chosen address.
async fn resolve_pin(endpoint: &Url) -> Result<Option<(String, SocketAddr)>, McpError> {
    let host = endpoint.host_str().ok_or(McpError::InvalidUrl)?;
    let bare = strip_brackets(host);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(McpError::InvalidUrl);
        }
        return Ok(None);
    }
    let port = endpoint.port_or_known_default().unwrap_or(443);
    let resolved = tokio::net::lookup_host((bare, port))
        .await
        .map_err(|_| McpError::Network)?;
    let addrs: Vec<SocketAddr> = resolved.collect();
    if addrs.is_empty() {
        return Err(McpError::Network);
    }
    if addrs.iter().any(|addr| is_forbidden_ip(addr.ip())) {
        return Err(McpError::InvalidUrl);
    }
    Ok(Some((bare.to_string(), addrs[0])))
}

fn build_client(
    pin: Option<&(String, SocketAddr)>,
    timeout: Option<Duration>,
) -> Result<Client, McpError> {
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(concat!("zao-bot/", env!("CARGO_PKG_VERSION")));
    if let Some(timeout) = timeout {
        builder = builder.timeout(timeout);
    }
    if let Some((host, addr)) = pin {
        builder = builder.resolve(host, *addr);
    }
    builder.build().map_err(|_| McpError::Network)
}

fn build_auth_header(auth: McpAuth) -> Result<Option<(HeaderName, HeaderValue)>, McpError> {
    match auth {
        McpAuth::None => Ok(None),
        McpAuth::Bearer(token) => {
            validate_token(&token)?;
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| McpError::protocol("连接器凭据格式不合法"))?;
            Ok(Some((AUTHORIZATION, value)))
        }
        McpAuth::Header { name, value } => {
            validate_auth_header_name(&name).map_err(|_| McpError::protocol("认证头名称不合法"))?;
            validate_token(&value)?;
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| McpError::protocol("认证头名称不合法"))?;
            let value = HeaderValue::from_str(&value)
                .map_err(|_| McpError::protocol("连接器凭据格式不合法"))?;
            Ok(Some((name, value)))
        }
    }
}

/// One tool discovered from an MCP server.
#[derive(Debug, Clone, PartialEq)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: Option<bool>,
}

struct PostOutcome {
    value: Option<Value>,
    session_id: Option<String>,
}

/// Client for one connector endpoint. Constructing it performs DNS validation
/// and pinning; `discover` / `call` open short MCP sessions.
#[derive(Clone)]
pub struct McpClient {
    endpoint: Url,
    /// Request client: 30 s total timeout per POST.
    client: Client,
    auth_header: Option<(HeaderName, HeaderValue)>,
    /// Extra request headers applied to every POST. Used for session routing
    /// (for example `x-zao-bot`); servers that do not know a header simply
    /// ignore it.
    extra_headers: Vec<(HeaderName, HeaderValue)>,
}

impl McpClient {
    pub async fn new(endpoint: Url, auth: McpAuth) -> Result<Self, McpError> {
        // Re-validate even when the caller already parsed the URL: every entry
        // point must pass the same whitelist.
        let endpoint = validate_endpoint(endpoint.as_str()).map_err(|_| McpError::InvalidUrl)?;
        let pin = resolve_pin(&endpoint).await?;
        let auth_header = build_auth_header(auth)?;
        let client = build_client(pin.as_ref(), Some(CALL_TIMEOUT))?;
        Ok(Self {
            endpoint,
            client,
            auth_header,
            extra_headers: Vec::new(),
        })
    }

    /// Attach one extra request header. Called on every POST, but never
    /// reflected in errors or logs.
    pub fn with_extra_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.extra_headers.push((name, value));
        self
    }

    /// Initialize a session, send `notifications/initialized`, then page
    /// through `tools/list` (at most 20 pages / 200 tools).
    pub async fn discover(&self) -> Result<Vec<McpTool>, McpError> {
        let (session, protocol) = self.initialize().await?;
        let mut tools = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cursor: Option<String> = None;
        for page in 0..MAX_TOOL_PAGES {
            let id = 2 + page as u64;
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let body = rpc_request(id, "tools/list", Some(params));
            let outcome = self
                .post_message(
                    body,
                    session.as_deref(),
                    Some(&protocol),
                    DISCOVERY_BODY_LIMIT,
                )
                .await?;
            let value = outcome
                .value
                .ok_or_else(|| McpError::protocol("MCP 响应缺少 result"))?;
            let result = rpc_result(&value)?;
            merge_tools_page(&result, &mut tools, &mut seen)?;
            if tools.len() >= MAX_TOOLS {
                break;
            }
            cursor = next_tool_cursor(&result);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// Call one tool in a short session. Returns the JSON-RPC `result` and the
    /// MCP `isError` flag (tool-level errors arrive as normal results).
    pub async fn call(&self, tool: &str, args: Value) -> Result<(Value, bool), McpError> {
        if !valid_tool_name(tool) {
            return Err(McpError::protocol("工具名不合法"));
        }
        let (session, protocol) = self.initialize().await?;
        let body = rpc_request(
            2,
            "tools/call",
            Some(json!({ "name": tool, "arguments": args })),
        );
        let outcome = self
            .post_message(body, session.as_deref(), Some(&protocol), CALL_BODY_LIMIT)
            .await?;
        let value = outcome
            .value
            .ok_or_else(|| McpError::protocol("MCP 响应缺少 result"))?;
        let result = rpc_result(&value)?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok((result, is_error))
    }

    async fn initialize(&self) -> Result<(Option<String>, String), McpError> {
        let body = rpc_request(
            1,
            "initialize",
            Some(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {
                    "name": CLIENT_NAME,
                    "version": env!("CARGO_PKG_VERSION"),
                },
            })),
        );
        let outcome = self
            .post_message(body, None, None, DISCOVERY_BODY_LIMIT)
            .await?;
        let value = outcome
            .value
            .ok_or_else(|| McpError::protocol("MCP 初始化缺少响应"))?;
        let result = rpc_result(&value)?;
        let protocol = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(PROTOCOL_VERSION)
            .to_string();
        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        self.post_message(
            notification,
            outcome.session_id.as_deref(),
            Some(&protocol),
            DISCOVERY_BODY_LIMIT,
        )
        .await?;
        Ok((outcome.session_id, protocol))
    }

    async fn post_message(
        &self,
        body: Value,
        session: Option<&str>,
        protocol: Option<&str>,
        limit: usize,
    ) -> Result<PostOutcome, McpError> {
        let mut request = self
            .client
            .post(self.endpoint.clone())
            .header(ACCEPT, "application/json, text/event-stream")
            .header(CONTENT_TYPE, "application/json");
        if let Some((name, value)) = &self.auth_header {
            request = request.header(name.clone(), value.clone());
        }
        for (name, value) in &self.extra_headers {
            request = request.header(name.clone(), value.clone());
        }
        if let Some(protocol) = protocol {
            request = request.header("MCP-Protocol-Version", protocol);
        }
        if let Some(session) = session {
            request = request.header("Mcp-Session-Id", session);
        }
        let response = request.json(&body).send().await.map_err(map_reqwest)?;
        let status = response.status();
        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
            .filter(|value| !value.is_empty());

        if status == StatusCode::ACCEPTED || status == StatusCode::NO_CONTENT {
            return Ok(PostOutcome {
                value: None,
                session_id,
            });
        }
        if !status.is_success() {
            return Err(McpError::Http(status.as_u16()));
        }

        let expected_id = body.get("id").and_then(Value::as_u64);
        let Some(expected_id) = expected_id else {
            // Notification: any 2xx is success; the body carries no response.
            return Ok(PostOutcome {
                value: None,
                session_id,
            });
        };

        let is_sse = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.to_ascii_lowercase().contains("text/event-stream"));
        let value = if is_sse {
            read_sse_response(response, expected_id, limit).await?
        } else {
            let bytes = read_body_limited(response, limit).await?;
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|_| McpError::protocol("MCP 返回的 JSON 无法解析"))?;
            if value.get("id").and_then(Value::as_u64) != Some(expected_id) {
                return Err(McpError::protocol("MCP 响应未匹配请求"));
            }
            value
        };
        Ok(PostOutcome {
            value: Some(value),
            session_id,
        })
    }
}

fn merge_tools_page(
    result: &Value,
    tools: &mut Vec<McpTool>,
    seen: &mut std::collections::HashSet<String>,
) -> Result<(), McpError> {
    let list = result
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| McpError::protocol("MCP 响应缺少工具列表"))?;
    for raw in list {
        if let Some(tool) = parse_tool(raw) {
            if seen.insert(tool.name.clone()) {
                tools.push(tool);
            }
        }
        if tools.len() >= MAX_TOOLS {
            break;
        }
    }
    Ok(())
}

fn next_tool_cursor(result: &Value) -> Option<String> {
    result
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
        .map(str::to_string)
}

fn rpc_request(id: u64, method: &str, params: Option<Value>) -> Value {
    let mut value = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
    });
    if let Some(params) = params {
        value["params"] = params;
    }
    value
}

fn rpc_result(value: &Value) -> Result<Value, McpError> {
    if let Some(error) = value.get("error") {
        let code = error.get("code").and_then(Value::as_i64).unwrap_or(0);
        return Err(McpError::Protocol(format!(
            "MCP 服务端返回错误（code {code}）"
        )));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| McpError::protocol("MCP 响应缺少 result"))
}

fn map_reqwest(error: reqwest::Error) -> McpError {
    if error.is_timeout() {
        McpError::Timeout
    } else {
        McpError::Network
    }
}

fn valid_tool_name(name: &str) -> bool {
    (1..=128).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_tool(raw: &Value) -> Option<McpTool> {
    let name = raw.get("name").and_then(Value::as_str)?;
    if !valid_tool_name(name) {
        return None;
    }
    let description: String = raw
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TOOL_DESCRIPTION_CHARS)
        .collect();
    let mut input_schema = raw.get("inputSchema").cloned().unwrap_or_else(|| json!({}));
    let serialized = serde_json::to_string(&input_schema).unwrap_or_default();
    if serialized.len() > MAX_TOOL_SCHEMA_BYTES {
        input_schema = json!({});
    }
    let read_only = raw
        .get("annotations")
        .and_then(|annotations| annotations.get("readOnlyHint"))
        .and_then(Value::as_bool);
    Some(McpTool {
        name: name.to_string(),
        description,
        input_schema,
        read_only,
    })
}

async fn read_body_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>, McpError> {
    if let Some(length) = response.content_length() {
        if length > limit as u64 {
            return Err(McpError::TooLarge);
        }
    }
    let mut stream = response.bytes_stream();
    let mut body = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(map_reqwest)?;
        if body.len() + chunk.len() > limit {
            return Err(McpError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Parse SSE lines until a JSON-RPC response with `expected_id` arrives.
/// Notifications and other ids are ignored; malformed events are skipped (the
/// session still fails with a protocol error if no response ever matches).
async fn read_sse_response(
    response: reqwest::Response,
    expected_id: u64,
    limit: usize,
) -> Result<Value, McpError> {
    let mut stream = response.bytes_stream();
    let mut line = Vec::new();
    let mut data = String::new();
    let mut total = 0usize;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(map_reqwest)?;
        total += chunk.len();
        if total > limit {
            return Err(McpError::TooLarge);
        }
        for byte in chunk.iter().copied() {
            if byte == b'\n' {
                let value = {
                    let text = String::from_utf8_lossy(&line);
                    sse_line(text.trim_end_matches('\r'), &mut data, expected_id)
                };
                line.clear();
                if let Some(value) = value? {
                    return Ok(value);
                }
            } else {
                line.push(byte);
            }
        }
    }
    if !line.is_empty() {
        let value = {
            let text = String::from_utf8_lossy(&line);
            sse_line(text.trim_end_matches('\r'), &mut data, expected_id)
        };
        if let Some(value) = value? {
            return Ok(value);
        }
    }
    if !data.is_empty() {
        if let Some(value) = parse_sse_event(&data, expected_id) {
            return Ok(value);
        }
    }
    Err(McpError::protocol("MCP 响应未匹配请求"))
}

/// Feed one SSE line. A blank line dispatches the accumulated `data:` payload.
fn sse_line(line: &str, data: &mut String, expected_id: u64) -> Result<Option<Value>, McpError> {
    if line.is_empty() {
        if data.is_empty() {
            return Ok(None);
        }
        let event = std::mem::take(data);
        return Ok(parse_sse_event(&event, expected_id));
    }
    if let Some(payload) = line.strip_prefix("data:") {
        let payload = payload.strip_prefix(' ').unwrap_or(payload);
        if !data.is_empty() {
            data.push('\n');
        }
        data.push_str(payload);
    }
    Ok(None)
}

fn parse_sse_event(data: &str, expected_id: u64) -> Option<Value> {
    let value: Value = serde_json::from_str(data).ok()?;
    (value.get("id").and_then(Value::as_u64) == Some(expected_id)).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};

    #[test]
    fn endpoint_validation_rejects_metadata_and_non_loopback_http() {
        for good in [
            "https://example.com/mcp",
            "https://127.0.0.1:8443/mcp",
            "https://[::1]/mcp",
            "http://localhost:3000/mcp",
            "http://127.0.0.1/mcp",
            "http://[::1]:8080/mcp",
        ] {
            assert!(validate_endpoint(good).is_ok(), "应当允许 {good}");
        }
        for bad in [
            "",
            "ftp://example.com/mcp",
            "http://example.com/mcp",
            "http://192.168.1.10/mcp",
            "https://user:pass@example.com/mcp",
            "https://169.254.169.254/latest",
            "https://[fe80::1]/mcp",
            "https://[fd00:ec2::254]/mcp",
            "https://metadata.google.internal/mcp",
            "https://metadata/mcp",
            "https://",
        ] {
            assert!(validate_endpoint(bad).is_err(), "应当拒绝 {bad}");
        }
        let long = format!("https://example.com/{}", "a".repeat(300));
        assert!(validate_endpoint(&long).is_err(), "超过 300 字符必须拒绝");
    }

    #[test]
    fn auth_header_name_validation() {
        assert!(validate_auth_header_name("X-API-Key").is_ok());
        assert!(validate_auth_header_name("x").is_ok());
        for bad in [
            "",
            "X API Key",
            "X_API",
            "Host",
            "content-length",
            "Transfer-Encoding",
            "Connection",
            &"a".repeat(65),
        ] {
            assert!(
                validate_auth_header_name(bad).is_err(),
                "应当拒绝 header `{bad}`"
            );
        }
    }

    #[test]
    fn sse_frames_ignore_notifications_and_match_ids() {
        let mut data = String::new();
        assert_eq!(sse_line("event: message", &mut data, 7).unwrap(), None);
        assert_eq!(
            sse_line(
                r#"data: {"jsonrpc":"2.0","method":"notifications/progress"}"#,
                &mut data,
                7
            )
            .unwrap(),
            None
        );
        assert_eq!(sse_line("", &mut data, 7).unwrap(), None, "通知必须被忽略");
        sse_line(
            r#"data: {"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#,
            &mut data,
            7,
        )
        .unwrap();
        let value = sse_line("", &mut data, 7)
            .unwrap()
            .expect("id 匹配必须返回");
        assert_eq!(value["result"]["ok"], true);
        // Multiple data lines join with `\n`; other ids stay ignored.
        sse_line("data: {\"jsonrpc\":\"2.0\",", &mut data, 9).unwrap();
        sse_line("data: \"id\":8,\"result\":{}}", &mut data, 9).unwrap();
        assert_eq!(sse_line("", &mut data, 9).unwrap(), None);
        sse_line(
            "data: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":1}",
            &mut data,
            9,
        )
        .unwrap();
        assert!(sse_line("", &mut data, 9).unwrap().is_some());
    }

    #[derive(Clone)]
    struct MockState {
        seen: Arc<Mutex<Vec<(String, String)>>>,
        expected_auth: Option<String>,
        mode: MockMode,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum MockMode {
        Normal,
        Sse,
        Error,
        Huge,
    }

    fn record(state: &MockState, headers: &HeaderMap) {
        let mut seen = state.seen.lock().unwrap();
        for name in [
            "accept",
            "content-type",
            "mcp-session-id",
            "mcp-protocol-version",
            "authorization",
            "x-api-key",
            "x-zao-bot",
        ] {
            if let Some(value) = headers.get(name).and_then(|value| value.to_str().ok()) {
                seen.push((name.to_string(), value.to_string()));
            }
        }
    }

    fn mock_response(state: &MockState, value: Value) -> Response {
        if state.mode == MockMode::Sse {
            let frame = format!(
                "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}}\n\n\
                 event: message\ndata: {value}\n\n"
            );
            Response::builder()
                .header(CONTENT_TYPE, "text/event-stream; charset=utf-8")
                .body(axum::body::Body::from(frame))
                .expect("SSE mock response is valid")
        } else {
            Json(value).into_response()
        }
    }

    async fn mock_handler(
        State(state): State<MockState>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        record(&state, &headers);
        if let Some(expected) = &state.expected_auth {
            let got = headers
                .get(AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            if got != expected {
                return (StatusCode::UNAUTHORIZED, "server-secret-body").into_response();
            }
        }
        if state.mode == MockMode::Error {
            return (StatusCode::INTERNAL_SERVER_ERROR, "server-secret-body").into_response();
        }
        let request: Value = serde_json::from_slice(&body).unwrap();
        let id = request["id"].clone();
        let method = request["method"].as_str().unwrap_or("");
        match method {
            "initialize" => {
                let mut response = mock_response(
                    &state,
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2025-06-18",
                            "capabilities": {},
                            "serverInfo": {"name": "mock"},
                        },
                    }),
                );
                response
                    .headers_mut()
                    .insert("mcp-session-id", HeaderValue::from_static("sess-1"));
                response
            }
            "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
            "tools/list" => {
                if state.mode == MockMode::Huge {
                    return mock_response(
                        &state,
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {"tools": [{
                                "name": "huge",
                                "description": "x".repeat(1_100_000),
                            }]},
                        }),
                    );
                }
                let cursor = request["params"]["cursor"].as_str();
                let result = if cursor == Some("p2") {
                    json!({
                        "tools": [{
                            "name": "get_issue",
                            "description": "issue",
                            "inputSchema": {"type": "object"},
                            "annotations": {"readOnlyHint": true},
                        }],
                    })
                } else {
                    json!({
                        "tools": [
                            {
                                "name": "read_file",
                                "description": "line1\nline2\u{7}",
                                "inputSchema": {"type": "object"},
                                "annotations": {"readOnlyHint": true},
                            },
                            {"name": "bad name!", "description": "skip me"},
                            {
                                "name": "create_issue",
                                "description": "write",
                                "inputSchema": {"type": "object"},
                            },
                            {
                                "name": "big_schema",
                                "description": "huge schema",
                                "inputSchema": {"description": "y".repeat(17_000)},
                                "annotations": {"readOnlyHint": true},
                            },
                        ],
                        "nextCursor": "p2",
                    })
                };
                mock_response(
                    &state,
                    json!({"jsonrpc": "2.0", "id": id, "result": result}),
                )
            }
            "tools/call" => mock_response(
                &state,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{"type": "text", "text": "ok"}],
                        "isError": false,
                    },
                }),
            ),
            other => (StatusCode::BAD_REQUEST, format!("unknown method {other}")).into_response(),
        }
    }

    async fn start_mock(path: &'static str, state: MockState) -> String {
        let app = Router::new()
            .route(path, post(mock_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        format!("http://{addr}{path}")
    }

    fn mock_state(mode: MockMode, expected_auth: Option<&str>) -> MockState {
        MockState {
            seen: Arc::new(Mutex::new(Vec::new())),
            expected_auth: expected_auth.map(str::to_string),
            mode,
        }
    }

    #[tokio::test]
    async fn discover_over_json_mock_checks_headers_and_filters_tools() {
        let state = mock_state(MockMode::Normal, Some("Bearer test-token"));
        let url = start_mock("/mcp", state.clone()).await;
        let client = McpClient::new(
            validate_endpoint(&url).unwrap(),
            McpAuth::Bearer("test-token".into()),
        )
        .await
        .unwrap();
        let tools = client.discover().await.unwrap();
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["read_file", "create_issue", "big_schema", "get_issue"],
            "非法名称跳过，分页按 cursor 继续"
        );
        let read_file = tools.iter().find(|tool| tool.name == "read_file").unwrap();
        assert_eq!(read_file.description, "line1line2", "描述必须去控制字符");
        assert_eq!(read_file.read_only, Some(true));
        let create_issue = tools
            .iter()
            .find(|tool| tool.name == "create_issue")
            .unwrap();
        assert_eq!(create_issue.read_only, None, "缺少注解按未知风险处理");
        let big = tools.iter().find(|tool| tool.name == "big_schema").unwrap();
        assert_eq!(big.input_schema, json!({}), "超过 16KB 的 schema 必须置空");

        let seen = state.seen.lock().unwrap().clone();
        assert!(
            seen.iter()
                .any(|(name, value)| name == "accept" && value.contains("text/event-stream")),
            "必须声明接受 SSE"
        );
        assert!(
            seen.iter()
                .any(|(name, value)| name == "authorization" && value == "Bearer test-token"),
            "Bearer 头必须发出"
        );
        assert!(
            seen.iter()
                .any(|(name, value)| name == "mcp-session-id" && value == "sess-1"),
            "后续请求必须带会话 id"
        );
        assert!(
            seen.iter()
                .any(|(name, value)| name == "mcp-protocol-version" && value == "2025-06-18"),
            "协商后的协议版本必须发出"
        );
    }

    #[tokio::test]
    async fn discover_over_sse_mock_ignores_notifications() {
        let state = mock_state(MockMode::Sse, None);
        let url = start_mock("/sse", state).await;
        let client = McpClient::new(validate_endpoint(&url).unwrap(), McpAuth::None)
            .await
            .unwrap();
        let tools = client.discover().await.unwrap();
        assert!(tools.iter().any(|tool| tool.name == "read_file"));
    }

    #[tokio::test]
    async fn call_returns_result_and_is_error() {
        let state = mock_state(MockMode::Normal, None);
        let url = start_mock("/mcp", state).await;
        let client = McpClient::new(validate_endpoint(&url).unwrap(), McpAuth::None)
            .await
            .unwrap();
        let (result, is_error) = client
            .call("read_file", json!({"path": "/etc/hosts"}))
            .await
            .unwrap();
        assert!(!is_error);
        assert_eq!(result["content"][0]["text"], "ok");
    }

    #[tokio::test]
    async fn extra_headers_are_sent_on_streamable_requests() {
        let state = mock_state(MockMode::Normal, None);
        let url = start_mock("/mcp", state.clone()).await;
        let client = McpClient::new(validate_endpoint(&url).unwrap(), McpAuth::None)
            .await
            .unwrap()
            .with_extra_header(
                HeaderName::from_static("x-zao-bot"),
                HeaderValue::from_static("bot_42"),
            );
        client.discover().await.unwrap();
        let seen = state.seen.lock().unwrap().clone();
        let requests = seen.iter().filter(|(name, _)| name == "accept").count();
        let routed = seen
            .iter()
            .filter(|(name, value)| name == "x-zao-bot" && value == "bot_42")
            .count();
        assert_eq!(routed, requests, "每个 Streamable HTTP 请求都必须带会话头");
    }

    #[tokio::test]
    async fn http_error_and_body_are_not_echoed() {
        let state = mock_state(MockMode::Error, None);
        let url = start_mock("/mcp", state).await;
        let client = McpClient::new(validate_endpoint(&url).unwrap(), McpAuth::None)
            .await
            .unwrap();
        let error = client.discover().await.unwrap_err();
        assert_eq!(error, McpError::Http(500));
        let message = error.safe_message();
        assert_eq!(message, "连接失败：HTTP 500");
        assert!(!message.contains("server-secret-body"));
        assert!(!message.contains("127.0.0.1"));
    }

    #[tokio::test]
    async fn oversized_discovery_body_is_rejected() {
        let state = mock_state(MockMode::Huge, None);
        let url = start_mock("/mcp", state).await;
        let client = McpClient::new(validate_endpoint(&url).unwrap(), McpAuth::None)
            .await
            .unwrap();
        assert_eq!(client.discover().await.unwrap_err(), McpError::TooLarge);
    }

    #[test]
    fn credential_roundtrip_none_bearer_and_header() {
        let key = MasterKey::ephemeral().unwrap();
        let none = encrypt_auth(&key, &McpAuth::None).unwrap();
        assert!(matches!(
            decrypt_auth(&key, "none", Some(&none)).unwrap(),
            McpAuth::None
        ));

        let bearer = encrypt_auth(&key, &McpAuth::Bearer("secret-token".into())).unwrap();
        assert!(
            !bearer
                .windows("secret-token".len())
                .any(|w| w == b"secret-token")
        );
        match decrypt_auth(&key, "bearer", Some(&bearer)).unwrap() {
            McpAuth::Bearer(token) => assert_eq!(token, "secret-token"),
            other => panic!("expected bearer, got {other:?}"),
        }

        let header = encrypt_auth(
            &key,
            &McpAuth::Header {
                name: "X-API-Key".into(),
                value: "header-secret".into(),
            },
        )
        .unwrap();
        match decrypt_auth(&key, "header", Some(&header)).unwrap() {
            McpAuth::Header { name, value } => {
                assert_eq!(name, "X-API-Key");
                assert_eq!(value, "header-secret");
            }
            other => panic!("expected header, got {other:?}"),
        }

        let missing = decrypt_auth(&key, "bearer", None).unwrap_err();
        assert!(!missing.safe_message().contains("secret"));
        let corrupt = decrypt_auth(&key, "bearer", Some(b"not-ciphertext")).unwrap_err();
        assert!(!corrupt.safe_message().contains("secret"));
        let mismatched = decrypt_auth(&key, "header", Some(&bearer)).unwrap_err();
        assert!(!mismatched.safe_message().contains("secret-token"));
    }
}
