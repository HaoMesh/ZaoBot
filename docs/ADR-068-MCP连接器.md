# ADR-068：MCP 连接器（Bot 消费外部工具）

- 日期：2026-12-11
- 状态：**v1 已实现并验收；健康检查与 schema 差异提示 2026-12-11 已实现并验收（`docs/verify/zao-connectors/report.md`）**
- 修订（2026-12-13）：**legacy SSE 与 `transport` 字段已删除**；连接器固定使用 Streamable HTTP。以下提及 SSE 的 v1.1 段落仅作历史记录。
- 关联：ADR-045（面板作为 MCP Server）、ADR-060（Bot 能力上限）、ADR-063（应用/Computer 授权）、ADR-064（密码库与机器连接）
- 参考：MCP 规范的 Streamable HTTP 传输与 tool annotations（`readOnlyHint` / `destructiveHint`）

## 1. 背景

Zao Bot 已通过固定工具与剧本执行受控操作。用户希望接入 MCP 生态：GitHub、内部知识检索、工单、监控等外部工具服务。

这与 ADR-045 方向相反：那里是**面板对外暴露** MCP Server；这里是**Bot 作为 MCP Client 消费外部服务**。后者会引入新的信任边界：外部服务器返回的工具描述与执行结果都是不可信数据，工具调用可能产生真实副作用。

## 2. 核心决定

1. **连接器是账号级配置，默认停用**：名称、传输方式、端点、凭据引用；保存后先测试连接，成功也不自动启用。
2. **传输方式**：v1 只支持 Streamable HTTP；v1.1 增加 legacy SSE（2024-11-05 传输，GET 事件流首帧 `endpoint` + POST 消息 URL），供仍使用旧协议的服务使用。**不支持 stdio**：stdio 意味着在面板主机上启动任意进程，超出固定工具的执行模型。
   - 端点必须为 `https`；`http` 仅允许 `localhost` / `127.0.0.1` / `::1`（本地开发与自建服务）。
3. **两层默认拒绝**：
   - 连接器级工具 allowlist：未允许的工具不发现、不调用；
   - Bot 级 grant：每个 Bot 需单独授权连接器/工具，未授权时工具不进入该 Bot 的工具列表。
4. **凭据只保存引用**：复用 MasterKey/Vault 加密，响应、日志、提示词、审计里都不出现明文；编辑时留空表示不修改。
5. **工具调用进入现有审计；v1 只直接执行只读工具**：仅暴露 `readOnlyHint=true` 且通过连接器 allowlist 与 Bot grant 的工具，按 Bot 权限模式直接执行。`readOnlyHint=false` 或缺失（未知风险）的工具在 v1 只展示、不允许启用、也不会进入模型工具列表；待逐次人工批准的审批链路完成后开放，`bypass` 不可绕过。
6. **外部内容是不可信数据**：工具描述、返回结果与资源内容都不能改变系统提示、权限、审批规则或工具白名单。
7. **网络边界**：仅 https；拒绝 `file:`、`javascript:`、`data:`、link-local/云元数据地址（如 `169.254.169.254`）；回环/私网端点只在管理员显式确认后允许（用于自建服务）。
8. **有界调用**：连接与调用超时（连接 10s、单次调用 30s）、响应体上限、工具结果截断、每 Bot 并发上限；失败不自动重试。
9. **名字空间**：暴露给模型的工具名为 `mcp__{connector_id}__{tool_name}`，避免与内置工具或不同连接器冲突；服务器返回的 schema 只用于参数校验，不能注册新代码。

## 3. 数据模型（建议 v24）

```sql
CREATE TABLE mcp_connectors (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 60),
  transport TEXT NOT NULL CHECK (transport IN ('http','sse')),
  endpoint TEXT NOT NULL CHECK (length(endpoint) <= 300),
  auth_mode TEXT NOT NULL DEFAULT 'none' CHECK (auth_mode IN ('none','bearer','header')),
  credential_enc BLOB,               -- 加密后的凭据；响应只给 auth_mode
  enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
  status TEXT NOT NULL DEFAULT 'untested' CHECK (status IN ('connected','error','untested')),
  last_error TEXT,
  last_checked_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);

CREATE TABLE mcp_connector_tools (
  connector_id TEXT NOT NULL REFERENCES mcp_connectors(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  description TEXT NOT NULL DEFAULT '',
  input_schema TEXT NOT NULL DEFAULT '{}',
  read_only INTEGER,                 -- NULL = 未知
  allowed INTEGER NOT NULL DEFAULT 0 CHECK (allowed IN (0,1)),
  discovered_at INTEGER NOT NULL,
  PRIMARY KEY (connector_id, name)
);

CREATE TABLE bot_connector_grants (
  bot_id TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
  connector_id TEXT NOT NULL REFERENCES mcp_connectors(id) ON DELETE CASCADE,
  tool_name TEXT NOT NULL DEFAULT '*',
  enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
  created_at INTEGER NOT NULL,
  PRIMARY KEY (bot_id, connector_id, tool_name)
);
```

- 连接器与工具按 `user_id` 隔离；Bot grant 需同时验证 Bot 与连接器属于同一用户。
- 每用户连接器上限（建议 20）、每连接器工具上限（建议 200）。

## 4. API

前端已按以下契约实现（`/assistants/apps?tab=connectors`，设计评审中；旧 `/assistants/connectors` 重定向）：

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/connectors` | 列表（摘要） |
| POST | `/connectors` | 新建，默认停用、`untested` |
| GET | `/connectors/{id}` | 详情含工具 |
| PATCH | `/connectors/{id}` | 名称/端点/传输/认证/启停 |
| DELETE | `/connectors/{id}` | 删除连接器与工具、grant |
| POST | `/connectors/{id}/test` | 连接测试 + `tools/list` 刷新 |
| PATCH | `/connectors/{id}/tools/{name}` | 工具 allowlist |
| GET | `/connectors/{id}/grants` | Bot 级授权列表（`bot_id`, `enabled`） |
| PUT | `/connectors/{id}/grants/{bot_id}` | 开启/停用某个 Bot 的授权 |

后续补充：工具调用经由 Agent 工具层，不新增公开执行端点；`ConnectorDetail` 一并返回 `grants`，列表返回 `grant_count`。v1.1 起 `transport` 接受 `http` 与 `sse`；SSE 仅接受 `200 text/event-stream` 且消息 URL 同样通过端点校验（https 或回环 http）。

## 5. 执行流程

```text
Bot 对话
  → Agent 工具层（固定内置工具 + 已授权的 mcp__* 工具）
  → 连接器解析（Bot grant ∩ 连接器 allowlist ∩ 只读/审批规则）
  → MCP Client（Streamable HTTP/SSE，凭据来自引用）
  → 超时/大小/并发限制
  → 审计（Bot、连接器、工具、参数摘要、结果状态）
```

- 请求参数中的敏感字段按现有 `secret_shape` 规则拒绝或脱敏；不把凭据作为工具参数暴露给模型。
- 审批界面展示连接器名、工具名与参数摘要；模型输出不能伪造审批。
- 发现失败只影响该连接器；不影响面板主进程与其它连接器。

## 6. 明确不做

- 不支持 stdio / 本地进程启动；不读取本机 MCP 客户端配置。
- 不自动安装或信任第三方连接器市场条目。
- 不做 OAuth 授权码流程（v1 只有无认证/Bearer/自定义 Header；OAuth 另立 ADR）。
- 不把连接器工具结果写入记忆或知识库（除非用户显式复制）。
- 不允许跨用户共享连接器或凭据。

## 7. 分阶段

1. **v1**：连接器 CRUD、Streamable HTTP 连接测试与工具发现、工具 allowlist、Bot grant、只读工具自动执行、审计。
2. **v1.1**：可写入/未知风险工具的逐次审批、legacy SSE 传输、连接器健康检查（手动/低频）、工具 schema 变化提示。
   - 审批：写/未知工具每次调用在对话中展示 `approval_request`（工具、连接器、风险、脱敏参数、120 秒有效）；用户批准后才发起 MCP 调用。取消对话会拒绝所有待批准请求；审批未决不写库、进程重启即失效（与当前内存态对话一致）。审计记录 approved/denied/expired/cancelled，不含参数明文。
   - legacy SSE：GET 事件流首帧 `endpoint` 给出消息 URL，JSON-RPC 响应从流中按 id 匹配；一次会话失败即失败，不自动重连。
3. **v2**：OAuth、资源与提示（resources/prompts）能力、按工具的结果大小策略。

## 8. 验收底线

- 未授权的 Bot 看不到也调用不了任何连接器工具；跨用户操作一律 404。
- v1 只暴露只读工具；可写入/未知风险工具不可启用、不进入工具列表。
- 凭据明文不出现在响应、日志、审计、提示词或前端 DOM。
- 未知风险工具必须审批；`bypass` 不能绕过。
- 超时、断线、错误响应不影响面板主进程；工具结果按上限截断。
- 连接器不可用时，Bot 对话仍可使用内置工具正常进行。

## 9. 健康检查与 schema 变化（2026-12-11）

- 复用 `POST /connectors/{id}/test`：发现成功后替换工具前，对比旧工具与新工具的 `description`、序列化 `input_schema`、`read_only`，返回顶层 `health`：`{status, error, checked_at, latency_ms, tools_count, added, removed, changed, truncated}`；`allowed` 不参与比较，白名单不会被自动修改。
- 名称列表每类上限 100，只返回工具名，不返回 schema/description 原文、端点或凭据；失败时也返回 health（安全错误文案 + 延迟），并保留旧工具与 allowlist。
- 不新增 DB 迁移、不自动轮询外部服务；`status/last_checked_at/last_error` 继续持久化，详细 diff 只在本次测试响应与页面中展示。
- 前端测试结果展示延迟、工具数和 schema 变化警告，提示用户复核 allowlist/Bot 授权；不自动启停连接器。