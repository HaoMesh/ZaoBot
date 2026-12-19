# ZAO-MCP-03：legacy SSE 传输（v1.1）

- 日期：2026-12-11
- 状态：**已实现并验收（`docs/verify/zao-connectors/report.md`）**
- 依据：`docs/ADR-068-MCP连接器.md` v1.1

## 目标

除 Streamable HTTP 外，支持 MCP 2024-11-05 的 HTTP+SSE 传输（legacy SSE），用于仍使用旧协议的 MCP 服务。安全边界与 Streamable HTTP 相同：https（回环 http）、凭据引用、超时、大小上限、重定向禁用、DNS 固定。

## 协议流程

1. `GET endpoint`，`Accept: text/event-stream`，带认证；响应必须是 `200 text/event-stream`。
2. 首个 SSE 事件 `event: endpoint` 的 data 是 POST 消息 URL（绝对或相对，按端点 `Url::join` 解析）。
3. 向 message URL POST JSON-RPC `initialize`（id 1），期待 2xx；JSON-RPC 响应从 GET 流返回。
4. 从流中读到 id 1 的响应；协议版本取响应或默认 `2025-06-18`。
5. POST `notifications/initialized`（无 id）。
6. `tools/list` / `tools/call` 通过 POST 发出，响应从 GET 流按 id 匹配；`tools/list` 支持 cursor 分页（≤20 页/200 工具）。
7. 关闭/结束时丢弃 GET 流并 abort reader；不重试。

## 实现

- `mcp_client.rs` 新增 `pub enum McpTransport { StreamableHttp, LegacySse }`；`McpClient::new(endpoint, auth, transport)`。
- 共享 URL/认证/超时/大小上限/工具清洗逻辑；legacy 分支：
  - 一个 reader task 读取 GET SSE，解析 `endpoint` 与 `data:` JSON 消息，送入 mpsc；带总字节上限。
  - `LegacySession` 保存 message URL、POST client、认证头、receiver；`request()` POST 后按 id 等响应，`notify()` 只 POST。
  - 401/非 2xx、流关闭、超时、大小超限都映射为现有 `McpError` 安全文案；不包含响应体/凭据。
- `discover()` / `call()` 按 transport 分派；Streamable HTTP 行为不变。
- `routes_connectors.rs`：`validate_transport` 接受 `sse`；`discover_for` 传 `row.transport`；`/test` 删除「SSE 暂未支持」分支。
- `propose.rs` 的 `call_mcp_tool` 传连接器 transport。
- 前端 `connectors.tsx`：SSE 选项恢复可选，说明「legacy SSE（旧协议）」；端点帮助不变；mock 接受 `sse`，可保留一个 SSE 种子用于展示；测试更新。
- ADR-068 状态与 v1.1 段落更新。

## 测试

- 本地 axum legacy SSE mock：GET `/sse` 返回 `event: endpoint\ndata: /messages` 与后续消息；POST `/messages` 按 JSON-RPC 请求把响应推送进流；校验 Bearer。
- 成功：initialize → tools/list（含分页）→ tools/call；相对 endpoint 解析；认证头；202 通知。
- 失败：GET 非 200、无 endpoint 事件、POST 401、流提前关闭、超时、超大小上限；错误文案不含凭据/响应体。
- `routes_connectors --filter connector`：SSE 创建/更新可成功、测试连接走 legacy mock、失败状态。
- 既有 Streamable HTTP、审批、只读/写工具门控回归。
- 前端：SSE 可选、创建请求发送 sse、mock/测试通过；375px 无横向溢出。

## 不做

- 不做 SSE 重连/断线续传；一次会话失败即失败。
- 不做 stdio。
