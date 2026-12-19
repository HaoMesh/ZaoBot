# ADR-045：MCP Server（HTTP，API Key scope）

- 状态：**已采纳**（2026-12-08，用户要求 MCP Server）
- 关联：ADR-044（公开 API Key 与作用域）、ADR-026（写操作再认证）、
  ADR-021（受控运行时安装）、ADR-042（计划任务）

## 1. 背景

ADR-044 已提供可撤销、可限制 scope 的 API Key。用户要求 MCP Server，让外部
Agent/MCP 客户端直接调用面板。MCP 不能成为绕过 scope 的第二个写入口：

- 不提供任意 HTTP、任意 shell、任意 SQL、任意文件路径工具；
- 只映射到已有的只读查询与两个备份剧本；
- 写操作必须在 API Key scope 内，沿用剧本审计；
- 浏览器 cookie 不用于 MCP；MCP 只接受 API Key。

## 2. 决策

### 2.1 传输

- 端点：`POST /api/mcp`（JSON-RPC 2.0，Streamable HTTP 的 JSON 响应模式）。
- `GET /api/mcp` 返回 405（不提供 SSE 流），`DELETE /api/mcp` 返回 204。
- 无状态：不保存 MCP 会话；`initialize` 可返回 `Mcp-Session-Id`，后续请求头忽略。
- 认证：只接受 `Authorization: Bearer zb_...` 或 `X-API-Key`；没有 Key 头
  （包括只有 cookie）返回 401。认证复用 ADR-044 的哈希校验与
  `last_used` 更新。

### 2.2 MCP 方法

| 方法 | 行为 |
|---|---|
| `initialize` | 返回协议版本、`tools` capability、`serverInfo`（`zaobot-mcp`）、scope 说明 |
| `notifications/initialized` | 202，无响应体 |
| `ping` | `{}` |
| `tools/list` | 按 Key scope 过滤后的工具定义 |
| `tools/call` | 执行白名单工具；工具错误放 `isError:true` 的 content |
| 未知方法 | JSON-RPC `-32601` |

协议版本优先支持 `2025-06-18` 与 `2025-03-26`；客户端请求受支持版本时回显，
否则返回 `2025-06-18`。不实现 prompts/resources/采样/elicitation。

### 2.3 工具与 scope

`read` scope：

- `zaobot_whoami`（API Key 身份与 scope）
- `zaobot_overview`
- `zaobot_sites_list`、`zaobot_site_get(domain)`
- `zaobot_apps_list`、`zaobot_app_instances`、`zaobot_app_get(id)`
- `zaobot_runtimes`
- `zaobot_runs_list(limit?, playbook_id?)`、`zaobot_run_get(id)`

`backups` scope：

- `zaobot_site_backup(domain, site_root?, backup_dir?)`
- `zaobot_db_dump(engine?, connection?, database, dump_file?)`
- `zaobot_runs_list`、`zaobot_run_get`

`propose` scope（只创建提案，绝不执行）：

- `zaobot_playbooks_list(filter?, limit?)`（只读目录；`read` / `propose` / `execute` 都可见）
- `zaobot_propose_playbook(playbook_id, params?, reason)`：为危险 / 敏感 / 再认证
  剧本创建待人工批准的 draft；不提供 run / approve / reject 工具。

`execute` scope（低风险直执行）：

- `zaobot_playbooks_list(filter?, limit?)`（同一份只读目录）
- `zaobot_run_safe_playbook(playbook_id, params?, reason)`：只真实执行非 `danger`、
  无敏感参数、无需再认证的剧本，写运行记录与 `playbook_run` 审计；危险 / 敏感 /
  再认证剧本被同一道低风险护栏拒绝，改用 `propose`。

`propose` 与 `execute` 相互独立：只有 `propose` 的 Key 不能执行任何剧本；只有
`execute` 的 Key 不能创建提案。批准 / 驳回永远不开放给 MCP。

工具实现只调用现有只读 handler 或 `routes_playbook::run`（内置
`site_backup`/`db_dump`，`detach=true`），不拼接命令、不访问 `/api` 之外的网络：

- 备份工具返回 run id/状态，客户端用 `zaobot_run_get` 轮询；不等待长备份。
- `zaobot_db_dump` 未给 `dump_file` 时生成
  `<database>-<YYYYMMDD-HHMMSS>.<sql|dump>`，避免重复撞名。
- `site_backup`/`db_dump` 的路径/参数继续由动作层校验；MCP 不额外开放任意路径。

明确**不**提供：文件读写、终端、日志、设置、审计、安全中心、服务/进程/
防火墙/SSH、数据库建库/删库/改密、任意剧本、任意 HTTP。需要当前密码的剧本
不能通过 MCP 触发（无密码输入面）。

### 2.4 认证与授权

- MCP 路由使用独立 `McpAuth` extractor：必须有 API Key 头；无 cookie 回退。
- ADR-044 的 `scope_allows` 对 `POST /api/mcp` 特殊放行：只要 Key 有 `read`、
  `backups`、`propose` 或 `execute` 即允许进入 MCP；工具级再按 scope 过滤/拒绝。
- 工具与 scope 矩阵：`read` → 只读工具；`backups` → 两个备份工具 + 运行记录；
  `propose` → 剧本目录 + `zaobot_propose_playbook`；`execute` → 剧本目录 +
  `zaobot_run_safe_playbook`。`zaobot_playbooks_list` 对 `read` / `propose` /
  `execute` 都可见（只读元数据，敏感默认值已省略）。
- 工具调用复用 `AuthUser` 身份 `api:<name>` 与调用来源 IP，运行记录/审计可追溯。
- scope 不足时 `tools/list` 不显示该工具；直接调用返回工具错误，不执行。

### 2.5 数据与错误

- 只读工具返回 JSON 文本（`content:[{type:"text",text:"..."}]`）；不新增
  结构化响应字段，保持与旧 MCP 客户端兼容。
- 工具执行失败返回 `isError:true` 与可读中文原因；JSON-RPC 协议错误用标准
  错误码。
- HTTP 401 用于 Key 缺失/无效/过期/撤销；MCP 内 scope 不足用工具错误，
  避免客户端把业务错误当成重新认证。
- 不新增数据库表；API Key 的 `last_used` 节流沿用 ADR-044。

## 3. 安全边界

- 无任意 shell/HTTP/SQL/文件写工具；工具集合是代码内固定表。
- 写操作只有两个备份剧本，以及 `execute` scope 下的低风险剧本直执行；
  仍走 `playbook_run`、审计、参数清洗与动作层校验。
- `propose` 只创建 draft，不执行；`execute` 只能执行低风险剧本，不能批准 / 驳回。
- 已发出的旧 Key 不会自动获得 `execute`；scope 在创建时落库，升级不改旧 Key。
- MCP 不接受 cookie，避免浏览器 CSRF 与「复制 cookie 给 Agent」。
- 不提供 SSE 长连接；减少连接/心跳攻击面。
- 不实现 MCP 会话状态；不做跨请求授权缓存，每次请求重新查 Key/scope。
- 无 IP allowlist/限流（ADR-044 的后续项）；部署在可信网络或反代后。

## 4. 后果

- 外部 MCP 客户端可通过一个 API Key 读取面板状态、触发站点/数据库备份并轮询
  运行记录；`execute` Key 还能直执行低风险剧本，写操作仍受限。
- 需要 MCP 客户端配置：URL `https://<zaobot>:20000/api/mcp`，Header
  `Authorization: Bearer zb_...`，transport `streamable-http`（JSON 模式）。
- SSE、prompts/resources、更多写工具、IP allowlist/限流后置；新增工具必须
  单独评审 scope。

## 5. 测试

- MCP 协议：initialize/protocol version、ping、notifications、tools/list、
  tools/call、未知方法、无 id、批量/非法 JSON。
- Auth：无 Key/仅 cookie 401、无效/过期/撤销 401、read/backups scope 工具
  过滤与拒绝、`api:<name>` 身份。
- 工具：whoami/overview/sites/apps/runtimes/runs 调用；备份工具生成 run 并
  返回 id；db_dump 默认文件名；禁止任意工具/路径。
- 回归：ADR-044 API Key 测试与现有路由测试不回归；`/api/mcp` 不在普通
  read/backups 路径白名单之外产生副作用。


## 6. 实测（2026-12-08，工作区，未发布）

- **Rust 全量**：`devbox.py check` **CHECK OK fmt clippy test=3319**（0 失败）。
- **聚焦**：`zaobot-server --filter mcp` **19/0**（协议、通知、非法 JSON-RPC、
  cookie/无 Key 401、read/backups scope 双向过滤、whoami/overview/runs、备份
  run 身份 `api:ops` 与 run id、`db_dump` 默认文件名、任意工具拒绝）；
  `--filter api_key` **15/0**（含 MCP 特殊 scope 规则）；`--filter auth` **87/0**；
  `zaobot-server` clippy 通过。
- **前端**：本轮无前端改动；沿用 C45 的 94 文件 **2289** 用例与构建结果。
- **未验证**：真实 MCP 客户端（非浏览器 HTTP）冒烟、SSE/会话、OpenAPI、
  IP allowlist、限流、离线包打包；**未部署**。测试服务器 139.159.162.131
  仍运行 1.10.23（schema 17）；真实生产地址未提供。
- **已知界外**：现有跨站中间件会拒绝带不匹配 `Origin`/`Sec-Fetch-Site` 的浏览器
  请求；非浏览器 MCP 客户端（无这些头）不受影响。本轮不新增 MCP 专用 CORS。
