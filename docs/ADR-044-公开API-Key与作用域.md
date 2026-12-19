# ADR-044：公开 API Key 与作用域

- 状态：**已采纳**（2026-12-08，用户要求公开 API/CLI/MCP 的安全基础）
- 关联：ADR-010（单管理员/root）、ADR-026（写操作再认证）、ADR-043（PHP 扩展）、
  ADR-042（计划任务）

## 1. 背景

面板目前只有浏览器会话 cookie（`zaobot_sid`）一种身份。其他 Agent、CLI 或 MCP
客户端无法在不持有浏览器会话的情况下调用面板；直接把会话 cookie 复制给外部
Agent 既不可撤销，也没有作用域，泄露后等于永久 root 入口。

用户要求「公开 API/CLI/MCP，方便其他 agent 直接调用操作」。第一步必须是**可撤销、
可限制、只存哈希、可审计**的 API Key。完整 MCP Server 与更多公开端点后置，但 Key
的模型要能承载后续 MCP。

## 2. 决策

### 2.1 Key 格式与存储

- 格式：`zb_<8位prefix>_<64位随机hex>`；prefix 取自 secret 前 8 位，只用于列表识别。
- 数据库只存整把 key 的 SHA-256（`token_hash`），**不存明文**；创建响应只返回一次。
- 列表返回 `id/name/prefix/scopes/created_at/created_by/last_used_at/last_used_ip/
  expires_at/revoked_at`，永不返回 hash 或明文。
- 默认有效期 **90 天**；可选 30/90/365 天或永不过期（`expires_in_days=0`）。
- 撤销是软删除（`revoked_at`），保留审计与列表可见性。

### 2.2 作用域（首批）

| scope | 允许 |
|---|---|
| `read` | 只读白名单的 GET/HEAD：概览、当前身份、站点列表/详情、应用列表/实例/详情、数据库来源/绑定、运行时状态、运行记录 |
| `backups` | `POST /api/playbooks/site_backup/run`、`POST /api/playbooks/db_dump/run`；读取运行记录/事件 |
| `propose` | 只允许 `POST /api/mcp`：用 `zaobot_propose_playbook` 创建待人工批准的提案（草稿），不能执行剧本，也不能批准/驳回提案 |
| `execute` | 只允许 `POST /api/mcp`：额外允许 `zaobot_run_safe_playbook` 真实执行低风险剧本（非 `danger`、无敏感参数、无需再认证）；不能创建提案，也不能批准/驳回提案 |

`propose` 与 `execute` 是**相互独立**的：只有 `propose` 的 Key 不能执行任何剧本；
只有 `execute` 的 Key 不能创建提案。需要「先提议、低风险直接跑」时应同时授予两者。
批准 / 驳回提案永远不开放给 API Key，只能用人的登录会话在面板界面完成。

**已发出的旧 Key 不会自动获得 `execute`**：scope 在创建时落库，升级后
已有 Key 的 scopes 不变；需要直执行时必须新建或重新创建一把带 `execute`
的 Key（旧的 `propose` Key 继续保持「只能创建提案」）。

明确**不**开放：设置、审计、安全中心、文件、日志、终端、剧本定义（列表/详情会
暴露步骤参数、默认值与内部路径/unit 名）、数据库建库/删库/改密、服务/进程/
防火墙/SSH 动作、API Key 管理本身。写操作仍只走受控剧本；API Key
不能绕过剧本的敏感参数/再认证（需要当前密码的剧本会被拒绝，因为 Key 没有密码）。

后续 MCP 使用同一 Key 模型；新增 scope 必须单独评审，不默认给全量管理权限。
`POST /api/mcp` 只要 Key 有 `read` / `backups` / `propose` / `execute` 中任一
scope 即允许进入，具体工具再按 scope 在 MCP 层过滤/拒绝。

### 2.3 读白名单（精确匹配，query 忽略）

- `/api/overview`
- `/api/auth/me`
- `/api/sites`；`/api/sites/{domain}`（仅 3 段，不含 `/logs`、`/backup`）
- `/api/apps`；`/api/apps/instances`；`/api/apps/{id}`
- `/api/db/sources`；`/api/db/bindings`
- `/api/runtimes`；`/api/runtimes/php/extensions`；`/api/runtimes/php/extension-catalog`
- `/api/runs`；`/api/runs/{id}`

`backups` 额外允许：

- `POST /api/playbooks/site_backup/run`
- `POST /api/playbooks/db_dump/run`
- `GET /api/runs`、`/api/runs/{id}`、`/api/runs/{id}/events`

路径按 `OriginalUri` 的 path 判断；不允许前缀通配到未列出的子路径。

### 2.4 认证

- 请求头优先 `Authorization: Bearer zb_...`；兼容 `X-API-Key: zb_...`。
- 有 API Key 头时**不回退**到 cookie；无效/过期/撤销 → 401。
- scope 不允许 → 403，响应说明 Key 缺少 scope。
- 验证成功：`Identity { user_id: created_by_id, username: "api:<name>" }`，
  运行记录/审计因此能区分人工会话与 Key。
- 更新 `last_used_at/last_used_ip`，节流 60 秒；失败只告警，不影响请求。
- API Key 不经过 TOTP/会话空闲超时；它的生命周期由撤销与有效期控制。
- 浏览器 cookie 路径完全不变。

### 2.5 管理接口

- `GET /api/api-keys`：会话登录，列出 Key（含已撤销）。
- `POST /api/api-keys`：会话登录 + 当前密码（scope `api_key.create`）；body
  `{name, scopes, expires_in_days, password}`；返回 `{item, key}`，key 只出现一次。
- `DELETE /api/api-keys/{id}`：会话登录，软撤销；不需要密码（紧急撤销应尽量快）。
- 三个接口本身不在 API Key 的 scope 白名单里，Key 不能自我提权/创建新 Key。
- 审计：`api_key_created`（name/prefix/scopes）、`api_key_revoked`；不记录明文。

### 2.6 数据库

schema **v18** 新增：

```sql
CREATE TABLE IF NOT EXISTS api_keys (
  id            TEXT PRIMARY KEY,
  name          TEXT NOT NULL,
  prefix        TEXT NOT NULL,
  token_hash    TEXT NOT NULL UNIQUE,
  scopes        TEXT NOT NULL,           -- JSON string array
  created_at    INTEGER NOT NULL,
  created_by_id INTEGER NOT NULL,
  created_by    TEXT NOT NULL,
  last_used_at  INTEGER,
  last_used_ip  TEXT,
  expires_at    INTEGER,
  revoked_at    INTEGER
);
CREATE INDEX IF NOT EXISTS idx_api_keys_hash ON api_keys(token_hash);
CREATE INDEX IF NOT EXISTS idx_api_keys_revoked ON api_keys(revoked_at);
```

- 查询 active key 时同时校验 `revoked_at IS NULL` 与 `expires_at`。
- **不**把 Key 放入会话表；不改变现有会话/TOTP/IP 白名单逻辑。
- 面板备份/恢复会自然包含该表；恢复后 Key 仍按哈希匹配。

## 3. 安全边界与非目标

- 不存明文、不写日志、不在列表/审计返回 secret；创建响应是唯一一次。
- 不提供 `admin`/全量 scope；不默认暴露文件、日志、终端、审计或设置。
- 不在本 ADR 做 IP allowlist 与速率限制；后续可加（需要单独的失败计数与审计策略）。
- 不接受 API Key 执行需要当前密码的剧本；不能绕过再认证。
- Key 泄露的处置：撤销即可；撤销立即生效（下次请求查库）。
- TOTP 不适用于 API Key；这是让自动化可用的代价，用短有效期、scope、撤销和审计抵消。

## 4. 后果

- 外部 Agent 可以安全地读取状态并触发站点/数据库备份；更多写 scope 需 ADR。
- MCP Server 可复用本 Key 认证与 scope 模型，不需要第二套凭证。
- 首批没有速率限制/IP 绑定；高价值部署建议放在可信网络或反代后。
- 需要管理 UI（设置 → API）与文档；Key 明文只在创建弹窗出现一次。

## 5. 测试

- DB：v17→v18 迁移、fresh v18、active/expired/revoked 查询、scopes JSON、
  last_used 节流、撤销幂等；并发迁移测试更新到 18。
- Auth：Bearer/X-API-Key、无效/过期/撤销 401、scope 403、cookie 路径不回归、
  `api:<name>` 身份、read/backups 白名单精确匹配。
- Routes：创建需要当前密码、只返回一次明文、列表不含 hash/明文、撤销软删除、
  Key 不能访问管理接口。
- 前端：设置 → API 列表/创建/一次性密钥展示/撤销；未激活页签不发请求；
  现有设置页测试不回归。

## 6. 实测（2026-12-08，工作区，未发布）

- **Rust 全量**：`devbox.py check` **CHECK OK fmt clippy test=3300**（0 失败）。
- **聚焦**：`zaobot-core --filter api_key` **7/0**、`migrated_version` **1/0**、
  `concurrent` **2/0**、`upgrades_v` **11/0**；`zaobot-server --filter api_key`
  **14/0**、`--filter auth` **87/0**；`zaobot-core`/`zaobot-server` clippy 通过。
- **前端**：94 个测试文件、**2289** 个用例通过；`npm run build`（tsc + vite）通过。
- **未验证**：真实 HTTP 客户端/Bearer 冒烟、MCP Server/OpenAPI、IP allowlist、
  速率限制、离线包打包；**未部署**。测试服务器 139.159.162.131 仍运行 1.10.23
  （schema 17）；真实生产地址未提供。
