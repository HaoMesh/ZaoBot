# ADR-046：OpenAPI 文档（公开 API Key 面）

- 状态：**已采纳**（2026-12-08，用户要求 OpenAPI）
- 关联：ADR-044（API Key/scope）、ADR-045（MCP Server）

## 1. 背景

C45 提供 API Key 与 scope，C46 提供 MCP。外部 Agent/CLI 仍需要一个机器可读的
接口描述：哪些 HTTP 端点可用、如何认证、请求/响应形状与错误码。手工维护一份
与代码脱节的文档会很快失真，也可能把内部管理端点误标成公开。

## 2. 决策

### 2.1 文档位置与访问

- 新增 `GET /api/openapi.json`，嵌入二进制，**公开只读**，无认证、无 secrets。
- 返回 OpenAPI **3.1.0** JSON；`info.version` 使用 `CARGO_PKG_VERSION`。
- `Cache-Control: no-store`，避免升级后客户端缓存旧版本。
- 不新增 Swagger UI/外部 CDN；客户端自行渲染/下载 JSON。MCP 不是 OpenAPI
  端点，在 `info.description`/外部说明中指向 `POST /api/mcp`。

### 2.2 只描述 API Key 可用的面

文档只包含 C45/C46 公开面，不包含浏览器会话管理端点和内部接口：

- 公共：`GET /api/health`
- `read` scope：
  - `GET /api/auth/me`
  - `GET /api/overview`
  - `GET /api/sites`、`GET /api/sites/{domain}`
  - `GET /api/apps`、`GET /api/apps/instances`、`GET /api/apps/{id}`
  - `GET /api/db/sources`、`GET /api/db/bindings`
  - `GET /api/runtimes`
  - `GET /api/runtimes/php/extensions?version=`
  - `GET /api/runtimes/php/extension-catalog?version=`
  - `GET /api/runs`、`GET /api/runs/{id}`
- `backups` scope：
  - `POST /api/playbooks/site_backup/run`
  - `POST /api/playbooks/db_dump/run`
  - `GET /api/runs`、`GET /api/runs/{id}`、`GET /api/runs/{id}/events`（SSE）
- **不写入**：`/api/api-keys`、设置、审计、安全中心、文件、日志、终端、DB 写、
  服务/进程/防火墙/SSH、任意剧本/任意路径；这些本来就不在 API Key 白名单。
- 不描述 MCP 的 JSON-RPC 方法；MCP 工具表见 ADR-045 与使用手册。

### 2.3 认证与错误

- `components.securitySchemes`：
  - `bearerAuth`：HTTP bearer，`zb_...` API Key；
  - `apiKeyAuth`：`X-API-Key` header。
- 顶层 `security` 为两者 OR；`/api/health` 覆盖为 `security: []`。
- 每个受保护 operation 标注 401（Key 无效/过期/撤销）与 403（scope 不足）；
  写备份额外标注 400/404/409（剧本参数/绑定守卫等）。
- `ApiError` schema：`error`、可选 `hint`、可选 `code`。
- scope 约束写在 `info.description` 与 operation description；OpenAPI 的
  OAuth2 scope 语法不适用于 API Key，不伪造 OAuth2。

### 2.4 请求/响应 schema

- `RunRequest`：`params`（string map）、`dry_run`、`detach`；不提供 `password`
  （API Key 不能执行需要当前密码的剧本）。
- `RunView`/`RunResponse`：run id、playbook、status、trigger、时间、username、
  params、report、acked_at；参数/报告按现有脱敏规则。
- 站点/应用/数据库来源/运行时/健康等使用宽松 object schema，避免把内部字段
  固化进公开契约；关键 id/状态字段在 description 中说明。
- SSE 端点声明 `text/event-stream`；JSON 端点声明 `application/json`。

### 2.5 防漂移

- 规范以静态 JSON 嵌入二进制；测试解析并断言：
  - `openapi=3.1.0`、两个 security scheme、必须有 `health` 与备份路径；
  - 文档中的每个受保护路径与 scope 和 `api_keys::scope_allows` 一致
    （模板参数替换成示例值）；
  - 不包含 API Key 管理/设置/文件/终端/审计等内部路径；
  - JSON 可解析，无 token/hash/secret 字段。
- 新增公开端点或 scope 时必须同步本文件与测试；否则测试会红。

## 3. 安全边界

- 文档公开不等于数据公开：只描述端点/形状，无 host、凭据、用户数据或运行参数。
- 无 CORS/Swagger UI/CDN；不扩大浏览器攻击面。
- OpenAPI 不改变 API Key 的 scope、审计、撤销与 last_used 行为。
- 不把内部管理端点写成“公开但隐藏”；未列入文档的端点仍不在 Key 白名单。

## 4. 后果

- 外部 Agent/CLI 可先 `GET /api/openapi.json` 发现公开面，再带 API Key 调用。
- 文档是静态契约，新增端点需人工同步；测试钉住关键路径/scope。
- MCP 客户端仍需按 ADR-045 配置；OpenAPI 不能描述 JSON-RPC 工具。

## 5. 测试

- 路由：`GET /api/openapi.json` 200、JSON、3.1.0、公开（无 cookie/Key）、
  `Cache-Control: no-store`。
- 内容：paths/security/health/备份/SSE；无内部路径；无 secret/token 字段。
- 一致性：文档中 read/backups 路径与 `scope_allows` 一致；模板参数替换示例。
- 回归：API Key/MCP/现有路由测试不回归。


## 6. 实测（2026-12-08，工作区，未发布）

- **Rust 全量**：`devbox.py check` **CHECK OK fmt clippy test=3325**（0 失败）。
- **聚焦**：`zaobot-server --filter openapi` **6/0**（3.1.0/security/tags、路径集合
  双向精确匹配、防漂移 scope、401/403、SSE、备份 202、无敏感字段、公开路由）；
  `--filter api_key` **17/0**、`--filter mcp` **19/0**；clippy 通过。
- **前端**：本轮无前端改动；沿用 C45 的 94 文件 **2289** 用例与构建结果。
- **未验证**：真实网络/TLS 客户端拉取、OpenAPI 第三方校验器、Swagger UI、
  离线包打包；**未部署**。测试服务器 139.159.162.131 仍运行 1.10.23
  （schema 17）；真实生产地址未提供。
