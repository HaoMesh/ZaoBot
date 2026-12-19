# ZAO-03：统一客户端 API 与可恢复事件（实施任务书）

- 状态：**ZAO-03A/B/C 均已实现（2026-12-12）；统一构建与全量真实 E2E 待全部功能收敛**
- 日期：2026-12-10
- 关联：ADR-014、ADR-044、ADR-059、ADR-060、ADR-062、ADR-063、ADR-064
- 需求：`docs/research/zao-client-contract-requirements.md`
- 调研：`docs/research/zao-mobile-desktop-research.md`
- 领域模型：`docs/ZAO-Bot领域模型.md`
- 目标：为 PC/移动第一方客户端提供稳定、可撤销、幂等、可从任意游标恢复的 HTTPS JSON + SSE 契约；不开发原生外壳。
- 依赖：只依赖 ZAO-01 已稳定的资源 ID、归属、错误码接缝。**ZAO-01 的字段、schema 版本和路由细节仍在另一任务修改，本文不把其未来形状当作已存在事实。**

## 0. 事实、结论与设计建议的口径

### 0.1 仓库事实（2026-12-10 只读核对）

| 事实 | 证据 |
|---|---|
| `zaobot_sid` 是 HttpOnly cookie；会话 token 只存 SHA-256，有 7 天绝对 TTL 与可配置空闲超时 | `crates/server/src/auth.rs:15-99`、`crates/core/src/db.rs:536-676` |
| `AuthUser` 见到任何 Bearer / `X-API-Key` 就只走 API Key，失败绝不回退 cookie；API Key scope 是 `read/backups/propose/execute` | `crates/server/src/auth.rs:52-100`、`crates/server/src/api_keys.rs:25-35,130-195` |
| Agent SSE 是 `POST /api/bot/chat` 的响应；用户消息在开流前落库，最终助手消息在后台落库；客户端断开不停止后台执行 | `crates/server/src/routes_agent.rs:331-627` |
| 每轮有 `chat_id`，仅用于内存取消；`bot_chat_gate` 串行化对话接纳，`run_gate` 串行化剧本执行 | `crates/server/src/routes_agent.rs:386-398,502-518,657-681`、`crates/server/src/state.rs:19-25,50-72` |
| 现有 Agent 事件为 `session/step/delta/tool_call/tool_result/assistant/done/failed`，没有持久 seq；没有 agent SSE `id:` | `crates/bot/src/events.rs:12-55`、`crates/server/src/routes_agent.rs:460-469,618-626` |
| Playbook 使用持久 `playbook_runs`，内存 `RunHub` 有 2000 条/10 分钟有界重放；GET 进度流可回放、lag 时发 `resync`、结束后读快照 | `crates/server/src/run_hub.rs:13-139`、`crates/server/src/routes_playbook.rs:1283-1391` |
| 当前 schema 版本为 21；会话默认保留 90 天，剧本记录默认 180 天 | `crates/core/src/db.rs:3563,4113-4206`、`crates/core/src/settings.rs:102-136` |
| Playbook 启动时 `queued → cancelled`、`running → interrupted`，不自动续跑或补偿 | `crates/cli/src/main.rs:298-308`、`crates/core/src/db.rs:2218-2265` |
| Agent 会话/消息已有会话内 `seq`，但消息 id 是表内整数；事件和运行没有同样的持久身份 | `crates/core/src/db.rs:64-88,4395-4428,3153-3187` |
| 全局 `/api` body 上限 1 MiB；Agent 文本上限 8000 字符；SSE 属长路由组 | `crates/server/src/lib.rs:117-128,591-595`、`crates/server/src/routes_agent.rs:35-37` |
| 设备凭证、配对、幂等表、持久 run/event 表均尚不存在 | 本轮代码核对 |
| `scripts/devbox.py` 同步源码到 FRF `/app/github/ZaoBot`，`test -p CRATE --filter 子串` 实际执行 `cargo test -p CRATE -- 子串` | `scripts/devbox.py:1-29,388-400,682-696` |

### 0.2 官方文档/标准可借鉴的结论

以下来自 `docs/research/zao-mobile-desktop-research.md` 已核对的官方来源，不是 Zao Bot 现状：

- OpenClaw 官方协议文档：显式协议版本、scope、设备批准、事件序号与快照；批准不等于永久免检。
- Rakazo 官方文档/契约：自动化 API Key 与桌面设备身份分离；任务创建、状态读取、SSE 跟随分离；事件 id/seq；桌面 token 走 OS 安全存储。
- Matrix 官方规范：稳定事件 ID、增量同步游标、设备事务 ID；不需要在本项目复制完整 Matrix 同步体系。
- Home Assistant 官方文档：WebSocket 请求关联模式；本项目只借鉴契约思路，不引入 WebSocket。
- HTTP SSE 的 `Last-Event-ID` 是重连提示，不保证所有原生网络栈暴露，因此必须同时提供显式 `after` 参数。

### 0.3 本任务的设计建议（下文均为待实现契约）

- 单管理员产品，不新增多租户 RBAC；设备是用户下的客户端身份。
- v1 只做文本消息与附件引用；不做语音、协作 computer 控制、推送服务、原生 App。
- v1 不提供独立创建空会话能力：`POST /sessions` 内部原子创建会话 + 首条消息 + run，避免产生永远没有 run 的孤儿会话。
- 创建会话端点内部复用发送事务，但幂等记录独立保存在 `client_session_creations`，按 `(user_id,bot_id,key)` 唯一；不能仅靠 session ID 查询，否则响应丢失后无法恢复。
- Web 本阶段不迁移，保留旧 Agent SSE；新旧通道在一个明确兼容窗口内并存。
- 所有新增副作用先提交数据库，再触发后台执行；进程重启不自动重放模型或工具副作用。
- 以本任务书为 API v1 单一事实来源；ZAO-01 的 `/api/*` 与现有 `/api/bot/*` 仍是独立兼容面。

## 1. 交付范围与硬边界

### 1.1 本阶段交付

1. `/api/v1` 能力发现、设备配对/刷新/撤销、Bot/会话/消息/run/snapshot/events/SSE。
2. 设备 access/refresh token、哈希存储、轮换、重用检测、范围与即时撤销。
3. 持久 `client_runs/client_run_events`、独立的消息 seq 与事件 seq、稳定事件 ID、保留与 resync；旧 Web 与 v1 共用持久会话准入锁。
4. 文本消息发送与跟随分离，`Idempotency-Key` 持久化及并发安全。
5. 与现有 Agent、Playbook run、停止、失败、重启中断的映射。
6. 附件最小描述契约与有界上传实现（可只落 schema/接口占位但不得伪造可用能力）。
7. 无头 HTTP/SSE 集成测试、OpenAPI v1、精确实施与 FRF 验收步骤。

### 1.2 硬边界

- 浏览器会话、设备凭证、API Key 三者分离；任一认证头存在时不得尝试另一种身份。
- 设备只能访问 Bot 对话与明确授权的会话资源，不能访问 Bot 管理、vault secret、模型 Key、密码库、终端、宿主文件、审计管理、API Key 管理、设备管理或系统设置。
- 设备不能自批提案、批准危险操作或绕过 Bot 上限；危险操作仍需人类新鲜再认证。v1 不接受 `bypass`，即使 Bot 配置允许危险执行，设备也只能产生提案/审批提示，由浏览器人类完成再认证与批准。
- 不新增 WebSocket 执行通道；输入/取消均普通认证 POST，输出走 SSE。
- 不做原生 App、主控/被控、节点证书、主动出站连接或生产部署。
- 不在事件、错误、日志、推送中记录 token、密码、secret 或未脱敏命令输出。

## 2. 版本、传输、认证与通用响应

### 2.1 版本与能力发现

`GET /api/v1/capabilities` 使用设备 access token。它必须反映**当前真实实现**，未实现的功能不得出现在 `features` 中。

```json
{
  "item": {
    "api_version": 1,
    "min_client_version": "1.0.0",
    "build_version": "0.0.0",
    "features": [
      "bots.read", "sessions.read", "messages.text", "runs.follow",
      "events.sse", "events.replay", "idempotency", "runs.cancel",
      "devices.refresh", "devices.revoke", "attachments.reference_only"
    ],
    "event_types": [
      "run.queued", "run.started", "message.user.created",
      "message.delta", "message.finalized", "message.delta_gap", "tool.started",
      "tool.completed", "approval.required", "run.cancel_requested",
      "run.completed", "run.failed", "run.cancelled", "run.interrupted",
      "run.resync_required"
    ],
    "limits": {
      "text_chars": 8000,
      "events_page_max": 500,
      "message_history_page_max": 200,
      "sse_connections_per_device": 4,
      "attachment_bytes": 10485760
    },
    "retention": { "events_days": 90, "runs_days": 180 }
  }
}
```

- URL 主版本固定为 `1`。客户端声明 `X-ZAO-Client-Version`（语义版本）与 `X-ZAO-Client-Platform`（`desktop/mobile/test`），缺失按 `0.0.0`/`unknown`。`test` 只是无头客户端标签；配对请求的持久 `platform` 只接受 `desktop/mobile`，测试必须声明 `desktop`，不能写入 `test`。
- 低于 `min_client_version` 返回 400 `client_upgrade_required`，响应 hint 为最低版本；主版本不匹配由路由返回 404 `api_version_not_supported`。
- 字段只增不改；未知枚举客户端必须忽略，不能因未来新增事件类型崩溃。
- `build_version`、数据库 schema 版本、客户端版本是三个概念，不互相替代。
- v1 不新增 API Header 版本开关，避免同一路径出现两套隐式行为。

### 2.2 通用形状

- 单资源：`{ "item": {...} }`；列表：`{ "items": [...], "next_cursor": string|null }`。
- 列表 `cursor` 是不透明字符串，v1 编码为 base64url(`updated_at DESC,id ASC` 或 `created_at ASC,id ASC` 的最后一项）；服务端必须校验 cursor 的归属与排序字段，非法值 400 `invalid_cursor`，不得跨用户复用。
- 命令结果可返回 `{ "item": {...} }` 或 `{ "ok": true, ... }`，但同一端点形状固定。
- 时间统一 Unix 秒 UTC；ID 为不透明字符串；分页/seq 均为十进制字符串。
- 错误沿用 `{ "error": string, "hint"?: string, "code": string }`。本任务所有错误必须有稳定 `code`，不得只靠中文文案。
- 资源不存在与越权统一 404 `not_found`；设备访问被策略明确禁止为 403 `device_scope_denied`；不能借此确认资源存在性。
- JSON 拒绝未知字段（`deny_unknown_fields`），除明确声明的兼容资源外。
- 所有响应 `Cache-Control: no-store`；SSE 为 `text/event-stream; charset=utf-8`、`X-Accel-Buffering: no`。

### 2.3 三类认证的判定顺序

新增提取器 `V1Authn`，只用于 `/api/v1/*`：

1. `Authorization: Bearer` 存在：
   - `zao_at_` 前缀 → 设备 access token；
   - `zb_` 前缀或任何其它 Bearer → API Key 路径；对 `/api/v1` 一律 401 `credential_type_not_allowed`，即使该 Key 在旧 API 有权限。
2. 没有 Bearer 但有 `X-API-Key` → 同样拒绝，不访问设备表、不回退 cookie。
3. 没有上述头且路径是设备 refresh 端点 → 仅接受 JSON 中的 refresh token；同时带 Bearer 时按 Bearer 类型处理，不读取 body。
4. 其它 `/api/v1` 请求即使有有效 `zaobot_sid` cookie 也返回 401 `device_credentials_required`。
5. 设备管理端点要求独立 `BrowserAuth`，只接受 cookie；Bearer/API Key 一律拒绝，不能回退。
6. `GET /api/v1/openapi.json` 是公开路由，不经过 `V1Authn`；它只返回静态契约，不读取设备/用户状态。其余未明确标为公开的 `/api/v1/*` 都必须认证。

设备 access token 使用 `Authorization: Bearer`。一次性配对材料与长期 token 的传输例外必须严格区分：

- claim 响应通过响应头 `X-ZAO-Claim-Secret` 返回明文 claim secret（只返回一次，`Cache-Control: no-store`，并通过 `Access-Control-Expose-Headers` 暴露给第一方客户端）；JSON body 不含 secret。
- status 轮询与 exchange 请求都只通过请求头 `X-ZAO-Claim-Secret` 携带 secret，不得放 query，也不得在 JSON body 重复。exchange body 为 `{challenge,proof}`；challenge 是非 secret 的一次性明文材料，用于让服务端重建签名消息，proof 是签名。
- refresh 是唯一接受长期 token body 的端点：`POST /device/token/refresh` body 为 `{refresh_token}`，不接受 query/header；该 token 不能当 access 使用。
- revoke 无 body，只接受 `Authorization: Bearer <access|refresh>`。设备管理不能由设备调用。

## 3. 精确 `/api/v1` 端点

下表 `D` = 设备 access token，`B` = 浏览器 cookie，`P` = 公开但需一次性材料。所有 ID 路径参数均为不透明 ID。

### 3.1 设备与能力

| 方法 | 路径 | 认证 | 请求 | 成功响应 |
|---|---|---|---|---|
| GET | `/api/v1/capabilities` | D | 无 | 200 `{item: Capabilities}` |
| GET | `/api/v1/openapi.json` | 公开 | 无 | 200 OpenAPI 3.1 JSON；`Cache-Control: no-store`，不含 token/secret |
| POST | `/api/v1/device/pairings` | B | `{name:string}`，name 1..80 | 201 `{item:{pairing_id,code,expires_at,poll_after_seconds}}`；code 明文只返回一次 |
| GET | `/api/v1/device/pairings` | B | 无 | 200 `{items:[{pairing_id,name,status,created_at,expires_at,device_name?,platform?,approved_at?,consumed_at?}]}`；默认最近 100 条 |
| POST | `/api/v1/device/pairings/{id}/approve` | B | 无 | 200 `{item:{pairing_id,device_id,status:"approved"}}`；生成 5 分钟一次性 exchange challenge |
| POST | `/api/v1/device/pairings/{id}/reject` | B | 无 | 200 `{item:{pairing_id,status:"rejected"}}` |
| POST | `/api/v1/device/pairings/{id}/claim` | P | `{code,install_id,public_key,device_name,platform,client_version}` | 200；响应头 `X-ZAO-Claim-Secret` 返回一次性明文，body 为 `{item:{pairing_id,device_id,status:"pending",expires_at}}`；无 claim challenge |
| GET | `/api/v1/device/pairings/{id}` | P | `X-ZAO-Claim-Secret` header；仅轮询状态 | 200 `{item:{pairing_id,status,device_id?,expires_at?,exchange_challenge?}}`；approved 且 5 分钟挑战有效时返回 challenge 明文，不返回 token；secret 不得记日志 |
| POST | `/api/v1/device/pairings/{id}/exchange` | P | `X-ZAO-Claim-Secret` header；body `{challenge,proof}` | 200 `{item:{device_id,access_token,refresh_token,access_expires_at,refresh_expires_at,scopes}}`；仅 approved 且未消费 |
| POST | `/api/v1/device/token/refresh` | P | `{refresh_token}` | 200 `{item:{device_id,access_token,refresh_token,access_expires_at,refresh_expires_at}}`；轮换 |
| POST | `/api/v1/device/token/revoke` | D 或 refresh token | 无 body；Bearer 可是 access 或 refresh | 200 `{ok:true}`；撤销整个设备，幂等 |
| GET | `/api/v1/devices` | B | 无 | 200 `{items:[DeviceView]}` |
| DELETE | `/api/v1/devices/{device_id}` | B | 无 | 200 `{ok:true}`；幂等，撤销设备及全部 token |

`claim` 通过响应头返回 `claim_secret`，body 返回 pairing/device 状态。客户端保存 claim secret（只允许内存或 OS keychain），之后 status 轮询与 exchange 都只放 `X-ZAO-Claim-Secret` header。v1 没有 claim challenge 或 claim proof；唯一签名证明是管理员 approve 后 exchange 的 Ed25519 proof：

客户端用 Ed25519 私钥对 UTF-8 字符串 `ZAO-DEVICE-EXCHANGE\n{pairing_id}\n{exchange_challenge}` 签名；exchange body 提交 `{challenge,proof}`，其中 challenge 为 status 轮询取得的非 secret 明文，proof 为 base64url(raw 64-byte signature)，claim secret 只走 header。服务端只存 challenge 的 SHA-256，收到 challenge 后先比对哈希/过期，再用它重建签名消息验证 proof。公钥为 base64url(raw 32-byte Ed25519 key)，服务端拒绝弱格式、非规范编码与错误长度。配对批准只证明管理员批准了该安装，不取消签名校验。

`DeviceView`：

```json
{
  "id": "dev_...", "name": "办公 Mac", "platform": "desktop",
  "client_version": "1.0.0", "public_key_fingerprint": "sha256:...",
  "scopes": ["bot.chat"], "status": "active", "created_at": 1760000000,
  "approved_at": 1760000000, "last_seen_at": 1760000000,
  "revoked_at": null, "revoke_reason": null
}
```

### 3.2 Bot 与会话

| 方法 | 路径 | 认证 | 请求/查询 | 成功响应 |
|---|---|---|---|---|
| GET | `/api/v1/bots` | D | `include_archived=false`、`limit=1..100`、`cursor` | 200 `{items:[BotView],next_cursor}` |
| GET | `/api/v1/bots/{bot_id}` | D | 无 | 200 `{item:BotView}`；仅 id/name/avatar/archived/instructions，不返回 provider 配置 |
| GET | `/api/v1/bots/{bot_id}/sessions` | D | `limit=1..100`、`cursor` | 200 `{items:[SessionView],next_cursor}` |
| POST | `/api/v1/bots/{bot_id}/sessions` | D | `{title?:string,content:{type:"text",text:string},client_message_id:string,permission?:string}`；必须 `Idempotency-Key` | 201 `{item:{session:SessionView,message_id,run_id,status:"queued"}}`；同 key/body 重试返回同一 session/message/run，HTTP 仍 201 |
| GET | `/api/v1/sessions/{session_id}` | D | 无 | 200 `{item:SessionView}`；校验 `bot_id` 归属 |
| GET | `/api/v1/sessions/{session_id}/messages` | D | `after_seq=0`、`limit=1..200` | 200 `{items:[MessageView],next_after_seq}`；只返回 user/assistant 权威消息 |
| DELETE | `/api/v1/sessions/{session_id}` | D | 无 | 200 `{ok:true}`；有 active run 时 409 `session_chat_active` |

`BotView` 不包含 provider id/Key、执行上限内部值、Memory/Routine 或宿主信息。`bot.chat` 只表示可对话，不表示可执行危险操作。

`SessionView`：

```json
{ "id":"s_...", "bot_id":"bot_...", "title":"...", "created_at":1760000000,
  "updated_at":1760000000, "message_count":2, "last_event_seq":"184", "latest_run_id":"run_..." }
```

`MessageView`：

```json
{ "id":"msg_...", "session_id":"s_...", "bot_id":"bot_...", "run_id":"run_...",
  "role":"user", "content":"检查磁盘", "seq":"180", "status":"committed",
  "client_message_id":"01J...", "created_at":1760000000, "finalized_at":1760000000 }
```

助手 `status` 为 `streaming|committed|cancelled|failed`；`content` 对 streaming 可空，最终以 committed/cancelled/failed 事件与消息表为准。

### 3.3 发送与跟随

| 方法 | 路径 | 认证 | 请求 | 成功响应 |
|---|---|---|---|---|
| POST | `/api/v1/bots/{bot_id}/sessions/{session_id}/messages` | D | 见下；必须 `Idempotency-Key` | 202 `{item:{message_id,run_id,client_message_id,status:"queued",session_seq}}` |
| GET | `/api/v1/runs/{run_id}` | D | 无 | 200 `{item:RunView}` |
| GET | `/api/v1/runs/{run_id}/snapshot` | D | 无 | 200 `{item:RunSnapshot}` |
| GET | `/api/v1/runs/{run_id}/events` | D | `after=0`、`limit=1..500` | 200 `{items:[Event],next_after,has_more,resync_required:false}` |
| GET | `/api/v1/runs/{run_id}/events/stream` | D | `after=0` 或 `Last-Event-ID` | 200 SSE，终态/过期后按约定结束 |
| POST | `/api/v1/runs/{run_id}/cancel` | D | `{}` 或 `{reason?:string}` | 202 `{item:{run_id,status:"cancel_requested"}}`；终态 200 `{item:RunView}` |

发送请求：

```json
{
  "content": { "type": "text", "text": "检查磁盘" },
  "client_message_id": "01J...",
  "permission": "read",
  "attachments": ["att_..."]
}
```

- `content.type` v1 只接受 `text`；text 1..8000 字符，拒绝纯空白、控制字符与明显 secret 形状。
- 新建会话时 `title` 可空，服务端从首条消息生成；提供时 1..80 字符，规则与旧会话标题一致。创建会话与发送首条消息使用同一个幂等事务，不能分成两个非原子请求。
- `client_message_id` 必填，1..80，仅 `[A-Za-z0-9_-]`。同一会话内唯一，用于跨请求丢失恢复。
- `permission` 缺省 `read`；v1 只接受 `read/plan/auto`，最终与 Bot 上限求交，客户端不能提权。`bypass` 返回 403 `device_scope_denied`，避免设备借助已有 Bot 上限绕过危险操作再认证。
- 当 `plan/auto` 与 Bot 上限或剧本危险属性交集后仍不足以执行时：若 Bot `can_propose=true`，Agent 可生成提案并返回 `approval.required`；否则保持只读或返回权限不足，不能创建提案。设备不得收到可执行的审批 token，也不能调用 `/approve`。
- 对话中的文本、附件内容、页面上下文都只是模型输入，不构成权限；模型不能通过文本要求客户端自报已再认证。
- `attachments` 最多 4 个；每个必须属于同一 user、Bot、session 且状态为 `ready`。
- 发送不返回 SSE，不等待模型；202 只表示消息、run 和事件已持久化并进入队列。

`RunView` 与 `RunSnapshot.run` 形状一致，包含 `id/bot_id/session_id/message_id/status/permission/queued_at/started_at/finished_at/cancel_requested/last_event_seq`；不得增加 `last_seq`。

```json
{
  "id":"run_...", "bot_id":"bot_...", "session_id":"s_...", "message_id":"msg_...",
  "status":"queued", "permission":"read", "queued_at":1760000000,
  "started_at":null, "finished_at":null, "cancel_requested":false,
  "last_event_seq":"2"
}
```

### 3.4 附件（本阶段最小实现）

> 2026-12-12 实现校准：本表以实际实现/OpenAPI 为准（无外部客户端前完成），使用 `content_type`/`status` 字段、`X-ZAO-Content-SHA256` 头，`GET /attachments/{id}` 直接返回原始字节。

| 方法 | 路径 | 认证 | 请求 | 成功响应 |
|---|---|---|---|---|
| POST | `/api/v1/bots/{bot_id}/sessions/{session_id}/attachments` | D | `{filename,content_type,size_bytes,sha256}` | 201 `{item:{id,filename,content_type,size_bytes,sha256,status:"pending",expires_at,upload_url}}` |
| PUT | `/api/v1/attachments/{id}/content` | D | `Content-Type` 必须是申请的 MIME；`X-ZAO-Content-SHA256` 与 `Content-Length` 必填 | 200 `{item:AttachmentView}`；校验后 `status="ready"` |
| GET | `/api/v1/attachments/{id}` | D | 无 | 200 原始字节；`Content-Type` 为批准的 MIME、`Content-Disposition`、`nosniff`；元数据在创建/上传响应中返回 |
| DELETE | `/api/v1/attachments/{id}` | D | 无 | 200 `{ok:true}`；幂等清理；已被消息引用返回 409 `attachment_in_use` |

`AttachmentView` 字段：`id/filename/content_type/size_bytes/sha256/status/message_id?/created_at/expires_at/ready_at?`。当前不提供单独的 `GET .../content` 下载路径（该路径仅 PUT 上传）。

附件约束：

- 附件元数据与引用表：

```sql
CREATE TABLE client_attachments (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
  session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
  device_id TEXT REFERENCES client_devices(id) ON DELETE SET NULL,
  filename TEXT NOT NULL,
  media_type TEXT NOT NULL,
  size_bytes INTEGER NOT NULL CHECK(size_bytes BETWEEN 0 AND 10485760),
  sha256 TEXT NOT NULL CHECK(length(sha256)=64),
  state TEXT NOT NULL CHECK(state IN ('pending','ready','deleted')),
  created_at INTEGER NOT NULL,
  ready_at INTEGER,
  expires_at INTEGER NOT NULL
);
CREATE INDEX idx_client_attachments_session ON client_attachments(session_id,state,created_at);
CREATE TABLE client_attachment_cleanup (
  attachment_id TEXT PRIMARY KEY,
  object_path_relative TEXT NOT NULL,
  state TEXT NOT NULL CHECK(state IN ('pending','done')),
  attempts INTEGER NOT NULL DEFAULT 0,
  next_attempt_at INTEGER NOT NULL,
  last_error TEXT,
  created_at INTEGER NOT NULL,
  completed_at INTEGER
);

CREATE TABLE client_message_attachments (
  session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
  message_id TEXT NOT NULL,
  attachment_id TEXT NOT NULL REFERENCES client_attachments(id) ON DELETE RESTRICT,
  ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 3),
  PRIMARY KEY(session_id,message_id,attachment_id),
  UNIQUE(session_id,message_id,ordinal),
  FOREIGN KEY(session_id,message_id) REFERENCES client_runs(session_id,message_id) ON DELETE CASCADE
);
```

- `client_message_attachments` 通过 `client_runs(session_id,message_id)` 的复合唯一键约束消息归属；run 删除或会话删除会级联清理引用，附件则按 tombstone/cleanup outbox 异步回收，避免 `ON DELETE RESTRICT` 造成级联失败。
- `client_attachment_cleanup` 没有附件外键，也不依赖 `client_attachments` 行存在；`object_path_relative` 是独立清理凭据。会话删除事务必须先为该会话每个附件写入 outbox（pending 附件没有对象时仍记录路径），再允许 `client_attachments.session_id ON DELETE CASCADE` 删除附件行；outbox 行保留，维护任务继续异步回收。
- 清理时若附件行仍存在，重新校验 owner/session；若附件行已因会话 CASCADE 不存在，只允许严格校验 `client-attachments/objects/<user_id>/<attachment_id>` 形状、attachment_id 与 outbox 主键一致、无 `..`/绝对路径/符号链接后删除，不再要求附件行存在。outbox 完成前附件不可访问。
- **附件删除采用 tombstone/cleanup outbox，不能承诺先删物理对象再删元数据**：附件删除、过期清理、会话删除都先在数据库事务中把附件标为 `deleted` 并写入 `client_attachment_cleanup(attachment_id,object_path_relative,state,attempts,next_attempt_at)`，提交后由维护任务删除物理对象；对象删除成功才把 cleanup 行标为 `done`，失败保留待重试。会话删除先写 outbox，再让附件行 CASCADE；outbox 不依赖附件行存在。下载/上传在 `deleted` 状态立即拒绝，会话删除后立即拒绝新请求，即使物理文件尚未回收也不可访问。
- 附件对象路径只由服务端根据 ID 计算；`device_id` 是创建者审计字段，不限制同一用户的其他设备读取已绑定会话的附件。物理对象由 cleanup outbox 异步删除，客户端不可见。

- 单文件最大 10 MiB，单消息最多 4 个；v1 MIME 白名单为 `image/png`、`image/jpeg`、`image/webp`、`image/gif`、`text/plain`、`application/pdf`（GIF 为实现已支持的扩展）。
- 文件名只作展示，1..160 字符；拒绝路径分隔符、控制字符与隐藏文件扩展名伪装。
- `sha256` 为 64 位小写 hex；流式读取时累计哈希与字节数，超限立即中止并删除临时文件；不信任客户端声明的类型，做 magic-byte 嗅探，不一致返回 415 `attachment_type_mismatch`。
- 临时文件只放 `<data_dir>/client-attachments/tmp/<device_id>/`，完成后原子 rename 到 `<data_dir>/client-attachments/objects/<user_id>/<attachment_id>`；目录 0700、文件 0600、禁止符号链接。原始路径绝不暴露。
- `pending` 24 小时过期；`ready` 附件随会话保留（默认 90 天）；未被消息引用的 ready 附件 24 小时后清理；被引用的附件随会话删除。所有清理都先写 tombstone + cleanup outbox，再异步删对象；不得越过 owner/session 边界。
- 本阶段只让消息引用附件；模型多模态输入、原生上传 UI、断点续传和推送不在范围内。能力发现不得宣称支持多模态。

## 4. 设备身份、scope 与配对安全模型

### 4.1 数据表

在 `db.rs` 现有迁移体系新增一个版本（以 ZAO-01 合入后的最新版本 +1 为准，不写死 v22）。所有表使用 `BEGIN IMMEDIATE` 迁移，禁止只改常量不改测试。

```sql
CREATE TABLE client_devices (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL CHECK(length(name) BETWEEN 1 AND 80),
  platform TEXT NOT NULL CHECK(platform IN ('desktop','mobile')),
  client_version TEXT NOT NULL,
  install_id TEXT NOT NULL,
  public_key BLOB NOT NULL CHECK(length(public_key)=32),
  public_key_fingerprint TEXT NOT NULL,
  scopes_json TEXT NOT NULL DEFAULT '["bot.chat"]',
  status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','active','revoked')),
  created_at INTEGER NOT NULL,
  approved_at INTEGER NOT NULL,
  last_seen_at INTEGER,
  revoked_at INTEGER,
  revoked_by_user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  revoke_reason TEXT,
  CHECK(status != 'revoked' OR revoked_at IS NOT NULL),
  UNIQUE(user_id, install_id)
);
CREATE INDEX idx_client_devices_user ON client_devices(user_id,status,created_at);

CREATE TABLE client_pairings (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  code_hash TEXT NOT NULL,
  claim_secret_hash TEXT,
  claim_attempts INTEGER NOT NULL DEFAULT 0 CHECK(claim_attempts BETWEEN 0 AND 5),
  exchange_attempts INTEGER NOT NULL DEFAULT 0 CHECK(exchange_attempts BETWEEN 0 AND 5),
  status TEXT NOT NULL CHECK(status IN ('pending','claimed','approved','rejected','expired','consumed')),
  device_id TEXT REFERENCES client_devices(id) ON DELETE SET NULL,
  public_key BLOB,
  device_name TEXT,
  platform TEXT,
  client_version TEXT,
  install_id TEXT,
  exchange_challenge_hash TEXT,
  exchange_challenge_expires_at INTEGER,
  created_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  approved_at INTEGER,
  approved_by_user_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
  consumed_at INTEGER,
  CHECK(status IN ('pending','rejected','expired') OR claim_secret_hash IS NOT NULL),
  CHECK(status NOT IN ('approved','consumed') OR exchange_challenge_hash IS NOT NULL),
  UNIQUE(code_hash)
);
CREATE INDEX idx_client_pairings_user ON client_pairings(user_id,created_at);

CREATE TABLE client_device_tokens (
  id TEXT PRIMARY KEY,
  device_id TEXT NOT NULL REFERENCES client_devices(id) ON DELETE CASCADE,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK(kind IN ('access','refresh')),
  token_hash TEXT NOT NULL UNIQUE,
  family_id TEXT NOT NULL,
  generation INTEGER NOT NULL CHECK(generation>=0),
  scopes_json TEXT NOT NULL,
  issued_at INTEGER NOT NULL,
  expires_at INTEGER NOT NULL,
  used_at INTEGER,
  replaced_by_token_id TEXT REFERENCES client_device_tokens(id) ON DELETE SET NULL,
  revoked_at INTEGER,
  revoke_reason TEXT,
  CHECK(kind='access' OR used_at IS NULL OR revoked_at IS NOT NULL)
);
CREATE INDEX idx_client_device_tokens_device ON client_device_tokens(device_id,kind,expires_at);
CREATE INDEX idx_client_device_tokens_family ON client_device_tokens(family_id,generation);
```

- 用户删除时级联设备与 token；设备撤销保留审计与 token 行，不静默抹掉责任记录。
- 配对码与 claim secret 只存 SHA-256。claim secret、exchange_challenge 均由 CSPRNG 生成 **32 字节随机数**，使用**无 padding 的 base64url**编码（43 个 ASCII 字符）；exchange challenge 5 分钟过期。创建 pairing 时 `claim_secret_hash=NULL`，claim 成功时原子写入真实哈希，禁止空字符串或固定占位 hash 被当作有效凭证。
- claim/exchange 尝试次数持久保存在 `client_pairings.claim_attempts/exchange_attempts`（CHECK 0..5）。每次 claim/exchange 尝试（包括成功）都在同一 `BEGIN IMMEDIATE` 事务中先检查再递增并提交，达到 5 次后限流；不得依赖可能被保留清理删掉的审计行计数。claim 成功后 pairing 已 claimed，后续 claim 因状态非法拒绝；exchange 成功后 consumed，重复消费拒绝。
- token 明文使用 CSPRNG 32 字节，无 padding base64url 编码；access 前缀 `zao_at_`，refresh 前缀 `zao_rt_`。服务端只存整串 SHA-256 hex，与现有 `hash_token` 一致；日志、审计、DTO 禁止带明文。
- access TTL 15 分钟，refresh TTL 90 天；正常轮换可延长 refresh 绝对到期时间，但每次新 refresh 的到期不得超过原设备会话起点 + 90 天。时间判断只用服务端时间。
- `install_id` 是用户下稳定的客户端安装 UUID，使用小写 canonical UUID 格式 `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`（8-4-4-4-12 十六进制），服务端拒绝大写、URN、花括号等非规范形式。桌面与手机是不同安装；同一 install 重新配对必须继承同一 device 记录，不能静默覆盖已撤销设备，撤销后重新配对需生成新 install_id。
- 配对请求的 `platform` 只接受 `desktop/mobile`，与 schema CHECK 一致；无头测试声明 `desktop`。`X-ZAO-Client-Platform: test` 只用于请求标签/审计，不得写入 device/pairing 的 platform 字段。
- 配对 claim 时创建/复用 device 行，`status=pending`、`approved_at=claim 时间`、`scopes_json=["bot.chat"]`；pending 设备没有 token，任何业务认证都拒绝。claim 只保存公钥/安装信息并返回 claim secret，不生成或消费 challenge。
- **device 可用的唯一判据是 `status='active'` 且本次请求的 token 行有效**（未过期、未撤销、user/device/scope 匹配）；业务认证 SQL 必须 JOIN `client_device_tokens` 并同时校验 device/token，不能仅凭 device.status 放行。exchange 成功才在同一事务把 device 置 active 并签发首对 token。撤销把 device 置 revoked 并撤销全部 token；pending/revoked 都不可用。
- 配对码 10 分钟有效、一次性、最多 5 次 claim/verify 尝试，按真实 IP + user 限速；exchange 最多 5 次。失败返回统一 400 `pairing_invalid`，具体过期/错误/已消费只在状态轮询给出，避免探测。
- claim 绑定 `user_id + pairing_id + install_id + public_key`；更换公钥或安装信息必须重新配对。批准时服务端再次核对 user、device、key、过期状态。
- `approve` 在一个 `BEGIN IMMEDIATE` 事务中核对 pairing/device 仍为 **claimed/pending device**、未过期、user/key/install 匹配，生成 `exchange_challenge`（32 字节随机数，5 分钟有效、一次性消费），把 pairing 置 approved 并记录 approved_at。challenge 只保存 SHA-256 哈希；status 轮询在 approved、未过期、未消费期间可重复返回同一明文，避免客户端丢失响应后无法 exchange。轮询返回不等于消费，challenge 只在 exchange 成功时原子消费。
- exchange body 必须包含 `{challenge,proof}`；服务端在单个 `BEGIN IMMEDIATE` 中验证 header secret 哈希、提交的 challenge 明文哈希/过期、用它重建签名消息后的 Ed25519 proof、pairing/device 归属；成功后才把 pairing 置 consumed、清空 challenge hash、记录 consumed_at、把 device 置 active、插入 token 与审计并提交。失败不消费 challenge、不签发 token；并发 exchange 只有一个成功，第二个返回 `pairing_invalid`，不得出现 active 设备无 token 或 challenge 重复使用。
- 迁移与状态测试必须覆盖：pending 且 hash=NULL 可 reject；pending 且 hash=NULL 可惰性过期为 expired；claimed/approved/consumed 缺 hash 被 CHECK 拒绝；claim 前 reject/expired 不产生 device/token。`client_pairings` 的旧 CHECK 不得阻止 claim 前的正常管理操作。

### 4.2 Scope

设备 v1 只签发 `bot.chat`。scope 存于设备与 token，认证时取交集；空交集即 403。device 必须为 active，且 token 行本身有效；pending 设备即使构造了 token 字符串也不能通过认证。

| Scope | 允许 |
|---|---|
| `bot.chat` | capabilities、Bot/会话/消息读写、run 读取/跟随/取消、附件、自身 refresh/revoke |

明确不在任何设备 scope 中：`bot.manage`、`memory.manage`、`routine.manage`、`vault.read`、`provider.manage`、`device.manage`、`audit.read`、`terminal`、`files.host`、`playbook.execute`。即使未来增加 scope，也必须单独评审，不能复用 API Key 的 `execute` 语义。

### 4.3 刷新与重用检测（关键算法）

1. 对 refresh token 计算 hash，在 `BEGIN IMMEDIATE` 事务中查行；设备、用户、token、过期、撤销、scope 全部有效才继续。
2. 若 `used_at IS NOT NULL` 或 `replaced_by_token_id IS NOT NULL`：这是重用。**同一 `BEGIN IMMEDIATE` 事务内撤销该设备全部 access/refresh token，设备状态改 revoked，原因 `refresh_reuse_detected`，并写入 `device_refresh_reuse` 审计后一起提交**；返回 401 `refresh_token_reused`。审计写失败则整个事务回滚，不能出现“已撤销但无安全审计”。不能因新 token 已过期而跳过重用撤销。
3. 若已过期/撤销/设备已撤销：返回 401 `refresh_token_invalid`；不得轮换。
4. 正常路径：旧 refresh 标记 `used_at/replaced_by_token_id`，同时设置 `revoked_at` 与 `revoke_reason='rotated'`（满足 token 表 CHECK），插入 generation+1 的新 refresh 与 access，提交后才返回明文。
5. 两个并发刷新只有一个成功；另一个看到已使用记录，按重用处理并撤销整个设备 family。客户端必须串行刷新，不能并行请求。
6. refresh 端点的网络重试有歧义：旧 token 已使用时不能返回“成功”，因为无法安全恢复新 token。客户端必须丢弃该设备凭证并重新配对，不能自动循环。
7. refresh 成功响应带 `device_id`；若客户端保存的 device_id 与服务端不一致，立即停止使用并重新配对。正常刷新不改变 install_id/公钥。
8. access 校验每请求查库（不做纯内存缓存），因此撤销在下一次请求/下一次订阅复核时生效；SSE 已建立连接在 5 秒认证复核周期内关闭。长连接内部允许每 5 秒复用一次认证结果，但每次复核都查库，不能用跨请求的长期缓存。
9. SSE 的 5 秒认证复核与 15 秒 keepalive 是两条独立计时器；keepalive 不能替代鉴权，也不能让撤销连接多活 15 秒。
10. 浏览器改密调用现有 `delete_user_sessions` 的同时，必须撤销该用户全部设备与 token；新建浏览器会话不影响设备恢复流程。普通浏览器 logout 不撤销设备。

### 4.4 审计

只记录 device/pairing/token id、user、IP、动作、结果与原因，不记录 code、claim secret、challenge、proof、token、密码。

- 配对过期/消费/撤销状态由服务端惰性更新并写审计；不得通过删除配对行来“清理”。
- refresh reuse 的撤销与审计按 §4.3 第 2 步同事务提交；普通设备撤销、改密全撤销在提交后写审计，审计失败只告警，不回滚已生效的撤销。两条路径不得混用。

动作至少包含：`device_pairing_created`、`device_pairing_claimed`、`device_pairing_approved`、`device_pairing_rejected`、`device_pairing_exchanged`、`device_login`、`device_refresh`、`device_refresh_reuse`、`device_revoked`、`device_reauth_failed`。配对拒绝/批准/过期清理均保留可追踪记录。

## 5. 持久 Run/Event 与会话序号

### 5.1 表结构

```sql
CREATE TABLE client_session_creations (
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE CASCADE,
  idempotency_key TEXT NOT NULL,
  request_fingerprint TEXT NOT NULL,
  session_id TEXT NOT NULL UNIQUE REFERENCES agent_sessions(id) ON DELETE CASCADE,
  message_id TEXT NOT NULL,
  run_id TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY(user_id,bot_id,idempotency_key)
);

CREATE TABLE client_runs (
  id TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
  session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
  message_id TEXT NOT NULL,
  device_id TEXT REFERENCES client_devices(id) ON DELETE SET NULL,
  kind TEXT NOT NULL CHECK(kind IN ('agent')),
  status TEXT NOT NULL CHECK(status IN ('queued','running','cancel_requested','completed','failed','cancelled','interrupted')),
  permission TEXT NOT NULL,
  idempotency_key TEXT NOT NULL,
  request_fingerprint TEXT NOT NULL,
  client_message_id TEXT NOT NULL,
  cancel_requested_at INTEGER,
  cancel_reason TEXT,
  queued_at INTEGER NOT NULL,
  started_at INTEGER,
  finished_at INTEGER,
  heartbeat_at INTEGER,
  recovery_reason TEXT,
  error_code TEXT,
  error_public TEXT,
  UNIQUE(session_id,idempotency_key),
  UNIQUE(session_id,client_message_id),
  UNIQUE(session_id,message_id)
);
CREATE INDEX idx_client_runs_session ON client_runs(session_id,queued_at);
CREATE INDEX idx_client_runs_status ON client_runs(status,heartbeat_at);

CREATE TABLE client_run_events (
  id TEXT PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES client_runs(id) ON DELETE CASCADE,
  session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
  seq INTEGER NOT NULL,
  type TEXT NOT NULL,
  schema_version INTEGER NOT NULL DEFAULT 1,
  payload_json TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  UNIQUE(run_id,seq),
  UNIQUE(session_id,seq)
);
CREATE INDEX idx_client_run_events_session_seq ON client_run_events(session_id,seq);
CREATE INDEX idx_client_run_events_created ON client_run_events(created_at);

CREATE TABLE client_session_counters (
  session_id TEXT PRIMARY KEY REFERENCES agent_sessions(id) ON DELETE CASCADE,
  last_event_seq INTEGER NOT NULL DEFAULT 0,
  oldest_event_seq INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE client_message_ids (
  session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  message_id TEXT NOT NULL UNIQUE,
  agent_message_id INTEGER NOT NULL UNIQUE REFERENCES agent_messages(id) ON DELETE CASCADE,
  PRIMARY KEY(session_id,seq),
  FOREIGN KEY(session_id,seq) REFERENCES agent_messages(session_id,seq) ON DELETE CASCADE
);
```

实现注意：

- `agent_messages.id` 当前是整数，不能直接作外键；新增 `client_message_ids` 做稳定字符串 ID 映射。桥接表同时绑定整数主键与会话消息 seq：`agent_message_id UNIQUE` 防一条消息映射多个字符串 ID，`(session_id,seq)` 复合外键利用现有 `UNIQUE(session_id,seq)` 防串会话。助手最终消息（completed/cancelled/failed）也必须与用户消息一样建立映射；禁止只给 user 消息建映射。
- 若 ZAO-01 最终将 message id 改为稳定字符串主键，按真实 schema 删除整数桥接列/表，但 HTTP `MessageView.id` 与消息/事件 seq 分离规则不变。实施前必须复核，不能双写两套 ID。
- 桥接表只映射 v1 创建的 client 消息；旧 `/api/bot/chat` 消息没有 `msg_` 映射时，v1 读取历史用 `legacy_msg_<agent_messages.id>` 作为只读兼容 ID，不得为其补写新事件或伪装成 v1 run 产物。
- `client_run_events.session_id` 是 `agent_sessions.id` 的字符串；事件表必须用 `TEXT`，最终迁移以类型检查与跨表归属测试为准。
- **消息与事件不是同一个序列空间**：`agent_messages.seq` 保持现有会话消息序号，`client_session_counters.last_event_seq` 只分配事件 seq。快照的 `last_event_seq` 与 `messages[].seq` 分别返回，客户端不得互相推算。
- 新会话的 counter 行必须与 `agent_sessions` 创建同事务插入，初值 `last_event_seq=0, oldest_event_seq=1`；迁移时为每个既有会话执行 `INSERT ... SELECT id, 0, 1 FROM agent_sessions`，不得依赖首次事件写入时懒建，避免并发首事件竞争。
- 事件 seq 在 `BEGIN IMMEDIATE` 中分配：先锁 counter 行，再 `last_event_seq+1`，写事件，更新 counter，提交。不得用时间戳、进程内计数或 `MAX+1` 无锁猜测。
- 事件 ID 使用 `evt_` + 32 字节随机 base64url，与 seq 独立；稳定 ID 不随重放改变。
- 所有写入必须校验 run 的 user/bot/session 与事件一致；跨会话事件直接拒绝。

**发送事务的 seq 分配（与上文不变量一致）**：

1. 在 counter 行锁内用 `last_event_seq+1` 分配事件 seq；`message.user.created` 的 `data.seq` 是消息 seq，不是事件 seq。
2. 用户/助手消息使用新增的内部 helper `append_agent_message_in_tx(tx: &mut Transaction<'_>, session_id: &str, role: &str, content: &str, ts: i64) -> Result<i64>` 分配消息 seq、插入消息并更新会话时间，返回消息 seq；该 helper 不自行开启事务。公有 `append_agent_message` 保留为单语句事务包装（开启 `IMMEDIATE`、调用 helper、提交），供旧调用方使用。**禁止在外层 `BEGIN IMMEDIATE` 中调用现有公有函数**，否则会嵌套开事务造成锁等待/非原子。
3. 不再维护 `last_seq` 或任何消息/事件 seq 相加的水位；所有事件接口统一暴露 `last_event_seq`。

### 5.2 消息 seq 与事件 seq 的边界（实现必须遵守）

现有 `agent_messages.seq` 是消息序号，v1 SSE 游标是事件序号，两者**不是同一个序列空间**。

- `agent_messages.seq`：会话内 user/assistant 消息从 1 递增；`GET messages?after_seq=` 使用它。
- `client_run_events.seq`：会话内事件从 1 递增；`Last-Event-ID`、`after`、`next_after`、快照 `last_event_seq` 使用它。
- `message.user.created`/`message.finalized` 的 `data.seq` 是**消息 seq**；envelope 的 `seq` 是**事件 seq**。两者可以不同。
- **事件游标与消息游标分离**：SSE/事件分页只接受 `last_event_seq`；SessionView、RunView、RunSnapshot 只暴露 `last_event_seq`，不提供展示用 `last_seq`。
- 客户端看到 `message.delta` envelope seq=184、message data seq=180 时，不能据此判断缺口；只比较相邻 envelope seq。

### 5.3 事件 envelope 与语义

```json
{
  "id":"evt_...", "seq":"184", "type":"message.delta", "schema_version":1,
  "run_id":"run_...", "bot_id":"bot_...", "session_id":"s_...",
  "occurred_at":1760000000, "data":{"message_id":"msg_...","text":"磁盘"}
}
```

必须持久化的事件：

| type | data | 说明 |
|---|---|---|
| `run.queued` | `{message_id,permission}` | 与 run/message 同事务提交 |
| `run.started` | `{started_at}` | 后台开始执行 |
| `message.user.created` | `{message_id,seq,content}` | 权威用户消息；text 不超 8000 |
| `message.delta` | `{message_id,text}` | 只用于显示，可高 volume；不持久化本地绝对路径/secret |
| `message.finalized` | `{message_id,seq,content,status}` | 权威最终消息，覆盖 delta |
| `message.delta_gap` | `{message_id,reason}` | 流控制事件，不占业务 seq；delta 预算耗尽 |
| `tool.started` | `{tool_call_id,name,args_preview}` | args 必须截断并脱敏，不存完整敏感参数 |
| `tool.completed` | `{tool_call_id,name,ok,elapsed_ms,preview,artifact?,run_ref?}` | `run_ref` 是已存在的 playbook run id |
| `approval.required` | `{approval_id,kind:"draft",status:"pending"}` | 只提示，不提供设备批准能力 |
| `run.cancel_requested` | `{requested_at,reason?}` | 取消意图已持久化 |
| `run.completed` | `{message_id,stop:"completed",status:"completed"}` | 终态 |
| `run.failed` | `{code,message}` | 终态，message 为脱敏公开错误 |
| `run.cancelled` | `{message_id,status:"cancelled"}` | 终态 |
| `run.interrupted` | `{reason:"process_restart"}` | 服务重启后的终态，不伪装仍在运行 |
| `run.resync_required` | `{reason,oldest_available_seq,snapshot_url}` | 流控制事件，不占会话业务 seq；不是 run 终态 |

事件 payload 必须在写库前清洗。工具预览沿用现有 Redactor；不能把 `ToolCall.args` 原文或完整 ToolResult 写入持久事件。持久事件是展示/同步日志，不是审计或完整执行报告。

- 对 `message.delta` 做有界聚合：同一 run 最多 32 KiB delta 文本，超过后停止持久化后续 delta，补一条 `message.delta_gap` 流控制事件并继续保留最终消息；不得因丢 delta 丢失 run 终态。该控制事件只在实时 SSE 发送，不写 `client_run_events`，因此重连不会再次出现；客户端收到后清空当前 delta 展示并等待 `message.finalized`。
- 若一次性 delta 本身超过 16 KiB，按 UTF-8 边界拆成多条持久事件；单条 SSE data 目标不超过 64 KiB。不得按字节截断多字节字符。

### 5.4 保留、清理与 resync

- 事件默认保留 `agent.retention_days`（当前 90 天）；run 默认保留 `runs.retention_days`（当前 180 天）。这两个现有设置继续复用，不新增一套冲突设置。
- 终态事件永不因短期保留删除；进行中 run 的事件按数量/字节有界：单 run 最多 20,000 条或 8 MiB，超出时丢弃最旧的非权威 `message.delta` 并记录 gap。不得删除 run 终态或最终消息事件。
- 清理顺序：先删过期事件，再删过期 run；run 删除后级联事件。不能先删 run 导致 FK 失败或留下孤儿。
- 清理后更新/插入会话 gap 水位。只要请求 `after < oldest_available_seq - 1`，即返回 410 `cursor_expired`；不得返回空列表伪装“没有新事件”。
- `oldest_available_seq` 必须来自持久水位表/最小保留 seq，不能仅用当前 `MIN(seq)` 推算：事件全被删除时 MIN 为 NULL，不能把游标误判为有效。建议在 `client_session_counters` 增加 `oldest_event_seq INTEGER NOT NULL DEFAULT 1`，清理事务中单调前进。
- 会话删除：先检查 `client_session_active` 与 `client_runs` active 状态，再级联 messages/runs/events/counter；历史审计保留。Bot 归档/删除必须检查同一持久 active 状态，不能绕过现有活跃对话守卫。
- run 过期删除后，读取 run 返回 404 `run_expired`；普通未知 ID 返回 `not_found`。客户端不得依赖错误码区分隐私边界。

### 5.5 快照与 resync

`RunSnapshot`：

```json
{
  "run": {
    "id":"run_...", "bot_id":"bot_...", "session_id":"s_...", "message_id":"msg_...",
    "status":"running", "permission":"read", "queued_at":1760000000,
    "started_at":1760000001, "finished_at":null,
    "cancel_requested":false, "last_event_seq":"184"
  },
  "messages": [
    { "id":"msg_...", "role":"assistant", "status":"streaming", "content":"...", "seq":"183" }
  ],
  "last_event_seq":"184",
  "oldest_available_seq":"12",
  "resync_required":false
}
```

- 快照必须在一次 SQLite 读事务中读取 run、权威消息与水位，避免“状态 running、消息已 final”撕裂。
- 客户端收到 `cursor_expired` 或 `run.resync_required` 后：停止旧流 → GET snapshot → 用返回的 `last_event_seq` 作为新 `after` → 重连 SSE。
- 快照只给权威状态，不把已丢失的 delta 重造为连续历史；UI 可显示“已从快照恢复”。
- 若快照自身已过期/会话已删除，返回 410 `snapshot_expired` 或 404 `not_found`，客户端清理本地缓存。

## 6. 发送、跟随、幂等与并发

### 6.1 单写者/队列策略

- 会话 FIFO 单写者：同一 session 最多一个 active run（`queued/running/cancel_requested`）。v1 不自动排队等待；若已有 active run，新发送返回 409 `session_run_active`，响应带 `active_run_id`，客户端应先跟随或取消。
- **旧 Web 与 v1 共用持久会话准入表，不能只检查 `chat_cancels`**：有 session 的 `/api/bot/chat` 与 v1 都在接纳事务中登记同一条 `client_session_active`，否则仍可同会话并发。旧 Web 无 session 的 `messages` 历史模式不产生持久 session，无法登记该表；它仅由现有 `bot_chat_gate` 与 `chat_cancels` 保护，明确不参与同会话 v1 互斥。
- 跨会话可并行 Agent 对话，但真实 Playbook 写操作继续受全局 `run_gate` 串行约束。

```sql
CREATE TABLE client_session_active (
  session_id TEXT PRIMARY KEY REFERENCES agent_sessions(id) ON DELETE CASCADE,
  run_id TEXT NOT NULL,
  channel TEXT NOT NULL CHECK(channel IN ('web','v1')),
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  bot_id TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
  status TEXT NOT NULL CHECK(status IN ('queued','running','cancel_requested')),
  started_at INTEGER NOT NULL,
  heartbeat_at INTEGER
);
CREATE INDEX idx_client_session_active_bot ON client_session_active(bot_id,status);
```

- `client_session_active` 是跨渠道、跨进程重启可恢复的唯一事实。v1 发送与旧 Web **有 session** 的 chat 都在持有 `bot_chat_gate` 后，于 `BEGIN IMMEDIATE` 中检查/插入该表；旧 Web 不能因没有 `client_runs` 而跳过登记。旧 Web 的 `run_id` 使用现有 `chat_id` 并加 `web:` 前缀，仅用于锁/审计关联，不伪造 v1 run。
- `client_session_active.session_id ... ON DELETE CASCADE` 只是数据清理，不是授权检查。会话删除入口必须先在 `bot_chat_gate` + `BEGIN IMMEDIATE` 中确认没有 active 行，再执行删除；不能依赖 CASCADE 自动删锁来绕过 409 检查。归档/删除同样先检查后写入。
- 锁释放必须幂等且防误删：正常完成、失败、取消、panic 收尾和启动恢复都按 `DELETE WHERE session_id=? AND run_id=?` 释放；旧任务迟到收尾不能删除新会话轮次的锁。
- v1 的终态事件、权威最终消息、run 终态与 `client_session_active` 释放必须在同一事务提交；不能先删锁让新 run 开始、再补写旧终态事件。旧 Web 收尾在 `finally`/幂等释放路径中处理：助手消息写入失败按现有语义告警，审计失败也告警，但都必须释放锁，不能永久占用；释放后不得再写该轮消息/事件，迟到任务也不能删除新轮次锁。
- Bot 归档/删除、会话删除必须同时检查 `client_session_active` 与 `client_runs` 的 active 状态，并在同一 `bot_chat_gate` 临界区内以 `BEGIN IMMEDIATE` 确认；归档/删除不得与接纳并发穿透。恢复时 active 表按 run 状态清理，不能遗留永久锁。

### 6.2 发送事务（必须原子）

在 `BEGIN IMMEDIATE` 中：

1. 校验设备 active、scope、user；读取 session 并验证 user/bot/archived。
2. 请求指纹只覆盖 `(content.type, content.text, client_message_id, permission, attachments 按 ordinal 排列的 id+sha256)`，计算规范化 JSON 的 SHA-256；不把 token、IP、时间戳纳入。`title` 不纳入发送请求指纹；新会话创建端点另将 title 纳入创建指纹，保证同 key 改 title 也会冲突。
3. 查 `(session_id,idempotency_key)`：
   - 存在且 fingerprint 相同：直接返回已存的 message/run/client_message_id/status，**不新建消息、不分配新 seq、不触发执行**；HTTP 始终 202，并加 `Idempotency-Replayed: true`。
   - 存在但 fingerprint 不同：409 `idempotency_key_reused`。
4. 查 `(session_id,client_message_id)`：
   - 已存在且请求内容相同：返回原结果（客户端丢了 key 也能恢复）；
   - 内容不同：409 `client_message_id_reused`。
5. 校验附件 ready/owner/session/Bot；校验文本、权限与 Bot 上限。
6. 检查 `client_session_active` 与 `client_runs` active 状态；有则 409 `session_run_active`。
7. 分配稳定 message id、消息 seq、run id、`run.queued` 与 `message.user.created` 事件；通过 `append_agent_message_in_tx` 插入 user message，立即写 `client_message_ids`（含 agent_message_id 与 session/seq），再插入 run、event、counter，并在同一事务插入/更新 `client_session_active`。助手最终消息使用同一 helper，并在同一事务写映射与 `message.finalized`。创建会话端点另写 `client_session_creations`，与 session/message/run 同事务提交。
8. 提交。提交后才 spawn/唤醒后台 worker；spawn 失败也必须落 `run.failed` 或 `run.interrupted`，不能留下永久 queued。

`Idempotency-Key`：8..128 ASCII，允许 `[A-Za-z0-9._:-]`，缺少/非法返回 400 `idempotency_key_required`。幂等记录与 run 同生命周期保留；run 删除后同一 key 可重新使用，但会话已删除时不能恢复旧结果，这是明确边界。创建会话端点的幂等记录独立按 `(user_id,bot_id,key)` 保存，不与发送端点共享 key 空间。

### 6.3 请求丢失与客户端重试

- 客户端在本地持久化 `client_message_id + Idempotency-Key + request fingerprint`，发送前落本地 outbox；崩溃重启后先重发同一请求。
- 网络超时/断线/5xx：使用同一 key 和同一 body 重试，指数退避 1s、2s、4s…上限 30s，带抖动，最多 8 次；不要新建 key。
- 400/401/403/404/409/410/413/415 不自动重试；401 先刷新一次 access，再重试原请求；刷新失败转重新配对。
- 同 key 并发重试由 SQLite `BEGIN IMMEDIATE` 与唯一约束串行化；赢家提交，后者看到同一记录并重放。
- 202 响应丢失时，服务端执行已经脱离请求生命周期；客户端不得因超时调用 cancel 或再发一条新消息，应先重试原 key。
- v1 不提供“重试失败 run”按钮/端点。重试是**新消息 + 新 Idempotency-Key + 新 run**，必须由用户显式发起，避免自动重放副作用。

## 7. SSE 精确语义

### 7.1 建流

`GET /api/v1/runs/{run_id}/events/stream`：

- `after` 与 `Last-Event-ID` 同时存在：必须一致（解析为同一会话 seq），否则 400 `cursor_conflict`。
- 只有 `Last-Event-ID`：规范格式为 `<seq>`，兼容 `<event_id>:<seq>`。服务端解析 seq；若提供 event_id 且对应事件仍在保留窗口，必须与存储 ID 一致，否则 400 `invalid_cursor`。无法解析返回 400 `invalid_cursor`。
- 都没有：默认 `after=0`，从当前保留窗口的起点重放。
- `after > last_event_seq`：400 `cursor_ahead`；不能静默夹到最新。此处及所有 SSE 判断统一使用事件水位 `last_event_seq`。
- `after`、`next_after`、`Last-Event-ID` 都是**有符号 64 位十进制 seq**；解析溢出、负数、非数字均为 400 `invalid_cursor`。v1 不接受任意字符串事件 ID 作为游标。
- `after < oldest_available_seq-1`：HTTP 410 `cursor_expired`，body 带 `oldest_available_seq` 与 `snapshot_url`。
- 建立流前验证 device/user/bot/session/run 归属；他人 run 404。
- 每个设备最多 4 条并发 SSE，超过返回 429 `sse_connection_limit` 与 `Retry-After`。

### 7.2 帧格式

```text
id: evt_01J...:184
event: message.delta
data: {"id":"evt_01J...","seq":"184","type":"message.delta",...}

```

- `id:` 同时含稳定事件 id 与 seq，`event:` 等于 `type`，`data:` 是完整 envelope 单行 JSON。
- 服务端按 seq 升序发送；重复帧可发生，客户端按 `(session_id,seq)` 与 event id 去重，同 seq 不同 id 视为协议错误并 resync。
- 客户端收到 seq 缺口（例如 184 → 186）：不要阻塞等待，记录 gap、继续收集，随后调用 snapshot 或 `events?after=184` 补齐。
- `Last-Event-ID` 由浏览器 EventSource 自动管理；原生网络栈若不暴露，客户端必须保存最后成功应用的 seq 并显式传 `after`。
- keepalive 每 15 秒发送注释帧 `: keepalive`，不占 seq、不更新 Last-Event-ID。

### 7.3 历史与直播衔接

- 在单个 SQLite 读事务中读取 `after` 后的事件页，并记录一个 DB 通知/订阅令牌；提交后先发历史页，再订阅 worker 通知。
- worker 写事件与通知必须满足：事件先提交，后通知；订阅者漏通知时通过周期 1 秒的 DB 水位轮询兜底。
- 不能照搬现有 `RunHub` 的“内存历史 + broadcast 恰好一次”作为持久正确性依据；它没有跨进程/重启语义。
- 允许至少一次传输。分页 `has_more=true` 时客户端用 `next_after` 继续；SSE 可在页间短暂等待，不得跳 seq。
- 慢消费者内存队列有界（建议 256 帧）；超过时发送 `run.resync_required` 控制帧并关闭，不无限占用内存。

### 7.4 终止、过期与重启

- run 进入终态且所有该 run 事件已发送：发送终态事件后正常关闭 SSE；不得一直挂到反代超时。
- 控制帧 `run.resync_required` 不占业务 seq，发送后关闭；客户端按 hint 拉 snapshot。
- 401/403 若发生在建流前返回普通 JSON 错误；建流后设备撤销/过期通过认证复核发现时，发送 `event: error` + `{"code":"device_revoked"}` 或 `{"code":"access_token_expired"}` 后关闭。客户端不无限重连。
- 服务重启：旧连接断开；新连接读到持久终态或快照。启动时将 `queued → cancelled`、`running/cancel_requested → interrupted`（与现有 playbook 策略一致），补 `run.cancelled/run.interrupted` 事件；不自动续跑、不自动回滚。
- 已结束 run 的 SSE：先重放 `after` 后仍保留的事件，再发终态（若未包含在窗口中）并关闭；若历史已过期则 410。
- 重连退避：1s 起指数增长至 30s，带全抖动，最大 120 秒持续后提示用户手动刷新；401/403/404/410/400 为终止错误，不自动重连。

## 8. 与现有 Agent SSE / Playbook run / 停止 / 重试的映射

### 8.1 映射表

| 现有实现 | v1 映射 | 约束 |
|---|---|---|
| `POST /api/bot/chat` 的 session 帧 | `SessionView` + `message.user.created` | v1 不依赖 POST 响应 SSE |
| 每轮 `chat_id` | 持久 `run_id` | 不再把 chat_id 当会话 ID；旧取消路由保留 |
| `AgentEvent::Step` | `run.started`/`tool.*` 的 step 元数据 | 不新增第二套 step 状态机 |
| `Delta` | `message.delta` | 只用于显示；按 seq 持久化 |
| `Assistant` / `Done.content` | `message.finalized` + `agent_messages` assistant | 最终内容唯一权威来源 |
| `ToolCall` | `tool.started` | args 截断脱敏，不能直接序列化原对象 |
| `ToolResult` | `tool.completed` | preview/artifact 脱敏；完整结果不落事件 |
| `Failed` | `run.failed` + 权威 failed 消息 | 错误 code 稳定，message 公开脱敏 |
| `Cancelled` + 半截 assistant | `run.cancelled` + cancelled 消息 | 保留已生成内容，不能丢历史 |
| `propose_playbook` 生成 draft | `approval.required` + artifact `draft:<id>` | 设备只能看见提示，不能批准 |
| `AgentTools::run_playbook` | `tool.completed.run_ref` + 现有 playbook run | 继续写 `playbook_runs`、复用 `run_gate` 与 Redactor |
| 手动 Playbook run | 仍走 `/api/playbooks/{id}/run` 与 `/api/runs/{id}` | 不强制包成 client run；设备 v1 不直接调用 |
| `POST /api/bot/chat/{chat_id}/cancel` | 旧 Web 保留；v1 用 `POST /api/v1/runs/{id}/cancel` | v1 取消持久 run id，不依赖内存 chat_id |
| Playbook `queued/running/interrupted` | client run 状态映射 | Playbook 明细仍在原 run；client run 只关联，不复制执行引擎 |

### 8.2 Agent 执行器改造

- 抽取可复用的 `execute_agent_run(run_id, ...)`，由 v1 worker 调用；旧 `/api/bot/chat` 可继续走原路径，或逐步适配为同一执行器，但不得改变旧事件名/含义。
- v1 worker 在 spawn 后从 DB 读取已提交的 run，重建 provider、Bot 策略、history、permission；执行过程中通过统一事件 sink 先写库，再推 SSE。
- 旧 Agent 的“客户端断开继续执行”语义保留；v1 的“发送请求结束继续执行”语义由后台 worker 保证。
- v1 取消：事务写 `cancel_requested` + 事件，再调用内存 cancel handle；内存不存在时以 DB 状态为准，worker 每次 checkpoint 检查。不能因进程重启丢失取消意图。
- 取消是协作式：已开始的工具/剧本步骤可能继续到安全点；完成后写 cancelled。Playbook 子 run 的取消仍需通过其 `RunControl/CancelToken` 传播，不能只改 client run 状态。
- Playbook 子 run 失败应映射为 `tool.completed.ok=false` 或 `run.failed`，由 Agent 后续决定是否继续；不能把子 run 的 `ok` 当作整个 Agent run 的完成。

### 8.3 启动恢复

- 保留现有 `recover_orphan_runs()` 对 `playbook_runs` 的处理。
- 新增 `recover_orphan_client_runs()`：供 CLI 与重启测试子进程共用；在 `Db::open` 后、监听前执行。client `queued → cancelled`，`running/cancel_requested → interrupted`，补终态事件与消息状态，写审计；同时删除/收尾 `client_session_active`，避免旧 Web 或 v1 的会话锁在重启后残留。
- 启动恢复在单实例数据目录锁下执行：先完成 `recover_orphan_runs()` 与 `recover_orphan_client_runs()`，最后清除所有遗留 `client_session_active` 行（旧 Web 与 v1 的进程内任务都已死亡）；不得自动恢复旧流或续跑。清除操作写审计，后续新请求可重新获取会话锁。
- 恢复只依据数据库，不自动重新调用模型/工具；`running` 的最后副作用未知，公开提示人工检查。
- 启动恢复与 v1 worker 启动必须串行，避免旧任务和恢复同时写同一 run。

## 9. Web 迁移建议与兼容窗口

**建议：本阶段不迁移 Web，不重写现有 SSE。** 理由：Web 已依赖 `POST /api/bot/chat` 的会话帧、旧事件名和 `chat_id` 取消；ZAO-03 的主要消费者是未来第一方客户端。同时改 Web 会扩大回归面，且当前没有 Web 多端恢复的紧迫需求。

兼容窗口建议：

- ZAO-03 合入起至少保留两个应用 minor 版本或 6 个月（取较长者）的 `/api/bot/*` 与 `/api/runs/*` 旧行为。
- 窗口内允许两者共存，但共享 Bot 归属、权限、审计、`run_gate` 和 `client_session_active` 持久会话准入，不能出现绕过。
- 窗口内 Web 可以继续用旧 SSE；新能力只通过 `/api/v1` 提供，OpenAPI v1 与旧 `/api/openapi.json` 分开。
- 窗口结束时再单独评估 Web 迁移：先保留旧字段别名，再切换发送到 v1 并消费稳定 run/event；不得在同一次发布中删除旧端点。
- 本任务允许修改 `web-next` 仅限添加 v1 类型/测试（如确有必要）；**不允许改现有 Agent SSE parser、会话组件或 Playbook UI 行为**。默认实现只改后端、测试与文档。任何 `web-next` 改动必须在 PR/任务记录中逐文件说明理由。
- **配对审批 UI 不在本阶段实现范围**：浏览器创建/批准通过无头 HTTP 客户端或既有会话脚本完成；未来第一方客户端仍必须由已登录管理员明确批准。若后续要求页面，再单独批准 `web-next` 文件与 UI 验收。


## 10. 精确允许修改文件

以下为**允许清单**；新增文件必须落在对应目录，禁止顺手重构无关模块。ZAO-01 正在修改的 `routes_bots.rs`、`db.rs`、其 schema/测试只做最小接缝，不覆盖并行改动。

### 10.1 核心与执行 crate

- `crates/core/src/db.rs`：新增 schema/row types/事务方法/恢复/清理测试；新增接收 `&mut Transaction` 的内部 `append_agent_message_in_tx`，保留公有 `append_agent_message` 作为单语句事务包装。
- `crates/core/src/model.rs`：仅新增 client run/device DTO row（若需要）。
- `crates/core/src/settings.rs`：仅复用现有保留设置；如新增限制项需同步测试。
- `crates/core/Cargo.toml`：仅在确需新依赖时修改（优先复用现有 `sha2/rand/hex`）。
- `crates/bot/src/events.rs`、`crates/bot/src/lib.rs`：仅抽取可复用执行入口/事件映射，不改旧事件序列化形状。
- `crates/bot/Cargo.toml`：仅必要时。
- `crates/server/src/propose.rs`：仅增加 client run 关联/取消传播接缝，不放宽权限。

### 10.2 Server

- `crates/server/src/lib.rs`：注册 `/api/v1` 路由、长/短组、body limit；旧路由不变。
- `crates/server/src/auth.rs`：新增 `V1Authn`、`BrowserAuth`、device scope 校验；保留现有 `AuthUser` 行为。
- `crates/server/src/error.rs`：增加稳定 coded errors；不得改变旧错误文案/状态。
- `crates/server/src/state.rs`：新增设备/worker/SSE 限额状态；保留 `hub/chat_cancels/bot_chat_gate/run_gate`。
- `crates/server/src/run_hub.rs`：仅复用类型或新增持久事件通知，不把旧内存重放当 v1 正确性来源。
- `crates/server/src/routes_bots.rs`：仅复用 ZAO-01 的 Bot 归属/归档/删除接缝，加入持久 active 锁检查；不得重写 Bot 管理逻辑。
- `crates/server/src/routes_agent.rs`：抽取执行器接缝；旧 chat/cancel 行为回归测试必须通过。旧 Web 有 session 的 chat 必须登记/释放 `client_session_active`，不得只写内存 `chat_cancels`；无 session 的 messages 模式保持现有保护。
- `crates/server/src/routes_agent_sessions.rs`：持久 active run 检查、稳定 message ID 映射接缝。
- `crates/server/src/routes_playbook.rs`：client run 关联/取消传播；旧 run API 行为不变。
- `crates/server/src/routes_draft.rs`：只增加 bot/run 归属接缝；设备不能调用 approve。
- `crates/server/src/maintenance.rs`：新增事件/run 清理与 `client_attachment_cleanup` outbox 重试 hook，保留现有失败隔离。
- `crates/server/src/routes.rs`：改密时撤销设备；不改旧 login/logout 语义。
- `crates/cli/src/main.rs`：启动恢复 client runs；不改 playbook 恢复策略。
- 新增 `crates/server/src/client_contract.rs`：v1 DTO、错误码、scope 与映射。
- 新增 `crates/server/src/device_auth.rs`：配对、token、刷新重用检测。
- 新增 `crates/server/src/client_runs.rs`：run/event 事务、worker、快照、启动恢复、跨渠道 `client_session_active` 准入。
- 新增 `crates/server/src/client_sse.rs`：游标、历史/直播、resync。
- 新增 `crates/server/src/routes_v1.rs`（或 `routes_v1/{mod,devices,bots,runs,attachments}.rs`）：精确路由。
- `crates/server/Cargo.toml`：添加 Ed25519/base64 依赖时优先 workspace 已有版本；必须更新 `Cargo.lock`。
- `Cargo.toml`：workspace 依赖去重（仅必要时）。

### 10.3 契约与测试

- 新增 `crates/server/assets/openapi-v1.json`：OpenAPI 3.1，只描述真实 v1 面；设备管理用 cookie security scheme，设备 API 用 `deviceBearerAuth`。
- `crates/server/src/openapi.rs`：增加 v1 文档路由/防漂移测试，旧 `/api/openapi.json` 保持不变。
- 新增 `crates/server/tests/client_contract.rs`：无头 HTTP/SSE 正常与负测。
- 新增 `crates/server/tests/client_restart.rs`：真实子进程重启/孤儿恢复。
- 新增 `crates/server/tests/client_attachments.rs`：边界、哈希、越权、清理。
- 新增 `crates/server/tests/client_openapi.rs`：能力发现、scope、路由与 OpenAPI 对齐。
- 允许在 `crates/server/src/*` 对应模块内新增 `#[cfg(test)]`，不为测试修改生产行为。

### 10.4 文档

- `docs/tasks/ZAO-03-统一客户端API与可恢复事件.md`：本文件。
- `docs/ADR-062-第一方客户端契约与可恢复运行.md`：仅增加实现附录/状态更新。
- 新增 `docs/tasks/ZAO-03-验收记录.md`：实施后由执行者填写，不在本设计阶段创建。

### 10.5 明确不允许

- 不修改 `crates/server/web/**`、`web-next/src/**` 的现有业务组件/SSE parser（除非后续单独批准 Web 迁移）。
- 不修改 API Key scope 白名单以兼容设备；不把 `/api/v1` 加入 `api_keys.rs` 的允许路径。
- 不修改 playbook 动作、Docker/Nginx/数据库执行逻辑、vault 加密、TOTP 算法、反代配置。
- 不部署生产、不改 FRF 系统服务、不执行破坏性命令。

## 11. 分步实施顺序（每步独立可验，禁止一次铺满）

### 步骤 1：ZAO-01 接缝复核与契约骨架

- 确认最终 `bot_profiles/agent_sessions/agent_messages/playbook_runs` 字段与稳定 ID；记录差异，更新本任务书的“接缝决定”。
- 添加 v1 模块、DTO、错误码、`V1Authn` 拒绝骨架、capabilities 与 OpenAPI v1 路径。
- 未注册的 v1 路径统一 404 `api_version_not_supported`，不得落入静态资源 fallback 返回 HTML。
- 通过：未实现功能不在 capabilities；三类身份负测通过。

### 步骤 2：设备表、配对与 token

- 实现 schema、配对创建/claim/challenge/approve/exchange、设备列表/撤销。
- 实现 access 校验、refresh 轮换、重用检测、改密全撤销、审计与限速。
- 通过：配对全流程、过期、并发刷新、重用撤销、撤销后 access/refresh 失败、跨用户负测。

### 步骤 3：持久 run/event/seq 与恢复

- 实现 counter、message ID 映射、run/event 事务方法、恢复、保留清理。
- 实现 snapshot 与 `events?after=` 分页；先不接真实 Agent。
- 通过：并发 seq 唯一、稳定 ID、乱序/重复模拟、过期 410、重启恢复测试；迁移后 `PRAGMA foreign_key_check` 无错误，附件复合外键可建表。

### 步骤 4：幂等发送与 Agent worker

- 实现发送事务、FIFO 单写者、后台执行器、事件映射、取消传播。
- 保持旧 `/api/bot/chat` 行为；旧 Web 回归通过。
- 通过：丢响应重试、同 key 并发、不同 body 冲突、client_message_id 恢复、双设备跟随、取消。

### 步骤 5：SSE 与 resync

- 实现历史/直播衔接、Last-Event-ID/after、认证复核、连接限额、慢消费者 resync、终态关闭。
- 通过：断线续传、缺口、重复、乱序、过期、重启、撤销关闭、错误不重连。

### 步骤 6：附件最小实现

- 实现元数据、流式上传、哈希/MIME/大小校验、授权下载、清理。
- 通过：越权、伪造 MIME、超限、哈希不符、pending 过期、引用保留、路径不可见。

### 步骤 7：OpenAPI、聚焦测试与验收记录

- 对齐 capabilities/OpenAPI/路由；补无头 HTTP/SSE 与真实重启测试。
- 在 FRF 只跑本任务聚焦测试与构建；不跑全量运维冒烟，不部署生产。

## 12. 稳定错误码表

| HTTP | code | 场景/客户端动作 |
|---:|---|---|
| 400 | `invalid_request` | JSON/字段非法；不重试 |
| 400 | `invalid_json` | 请求体不是合法 JSON；不重试 |
| 400 | `client_upgrade_required` | 客户端版本过低；提示升级 |
| 404 | `api_version_not_supported` | URL 主版本不支持，或 v1 路由尚未注册；不得返回 HTML |
| 400 | `idempotency_key_required` | 缺少/非法 Idempotency-Key |
| 409 | `idempotency_key_reused` | 同 key 不同 body；不重试 |
| 409 | `client_message_id_reused` | 同会话 client id 不同内容 |
| 409 | `session_run_active` | 已有 active run；跟随/取消后由用户决定 |
| 409 | `session_chat_active` | 删除会话时有 active run |
| 409 | `bot_archived` | Bot 已归档 |
| 400 | `invalid_cursor` | after/Last-Event-ID 非法 |
| 400 | `cursor_conflict` | 两个游标不一致 |
| 400 | `cursor_ahead` | 游标超过当前水位 |
| 410 | `cursor_expired` | 游标超出保留窗口；拉 snapshot |
| 410 | `snapshot_expired` | 快照不可用；清理本地状态 |
| 404 | `run_expired` | run 已过保留期 |
| 401 | `device_credentials_required` | 不接受 cookie/API Key |
| 401 | `credential_type_not_allowed` | API Key 访问 v1 |
| 401 | `invalid_access_token` | access 无效/过期/撤销 |
| 401 | `refresh_token_invalid` | refresh 无效/过期/撤销 |
| 401 | `refresh_token_reused` | 检测重用，设备已撤销；重新配对 |
| 403 | `device_scope_denied` | scope 不足，或设备请求 `bypass` 权限 |
| 403 | `device_revoked` | 设备已撤销；停止重连 |
| 400 | `reauth_required` | 危险操作需人类再认证；设备不能自证 |
| 400 | `pairing_invalid` | 配对材料无效/过期/已消费 |
| 429 | `pairing_rate_limited` | 配对尝试过多；带 Retry-After |
| 429 | `sse_connection_limit` | SSE 连接过多；带 Retry-After |
| 409 | `run_not_cancellable` | run 已终态/正在收尾；返回当前 RunView |
| 409 | `attachment_not_ready` | 附件尚未 ready 或已过期 |
| 409 | `attachment_in_use` | 附件已被消息引用，不能单独删除 |
| 413 | `attachment_too_large` | 附件超限 |
| 415 | `attachment_type_mismatch` | MIME/magic 不符 |
| 400 | `attachment_hash_mismatch` | 哈希不符 |
| 404 | `not_found` | 不存在或越权，统一文案 |
| 500 | `internal_error` | 不泄露内部详情；可有限重试 |

现有 `ApiError::Unauthorized/NotFound/BadRequest` 没有统一 code；v1 必须使用新的 coded error 或包装响应，不能直接复用后遗漏 code。

## 13. 安全风险与必须验证的负测

| 风险 | 防护 | 必测 |
|---|---|---|
| Bearer 回退 cookie / API Key 越权 | 认证头存在即单一来源；v1 拒绝 API Key | 有效 cookie + 无效 Bearer；有效 API Key 访问 v1；refresh 当 access |
| 设备访问管理/secret | scope 精确白名单；v1 不挂管理路由 | `/api/v1/bots` 不泄 provider/vault；管理路径 403/404；跨用户 Bot/session/run |
| 配对码爆破/重放 | 哈希、限次、限速、challenge 签名、一次性消费 | 错误码 5 次后限流；重复 claim/exchange；改公钥；过期 |
| refresh 重用漏撤销 | IMMEDIATE 事务、family 全撤销、已过期也查重用 | 并发刷新、旧 token 重放、撤销后 refresh |
| 撤销不立即生效 | 每请求查库 + SSE 周期复核 | 撤销进行中的 access 请求与 SSE；5 秒内关闭 |
| 危险操作绕过 | 设备不能批 draft；危险 run 仍需人类再认证 | 设备调用 approve/playbook 管理；伪造 permission；缺少 reauth |
| 事件泄密 | 写库前 Redactor、结构化白名单、日志脱敏 | tool args/preview、错误、审计不含 token/密码/路径 |
| 序号竞争/重复执行 | IMMEDIATE counter + 唯一约束 + 同事务幂等 | 并发同 key、同 client id、不同 key；seq 连续唯一 |
| 清理后假连续 | gap 水位 + 410 + snapshot | 清理最旧事件后旧游标；快照恢复 |
| 重启后假运行 | 启动恢复终态事件、不自动续跑 | kill -9 后 queued/running/cancel_requested 的终态 |
| 附件任意文件/路径穿越 | 服务端对象路径、magic、哈希、owner 校验 | `../` 文件名、伪造 MIME、越权下载、符号链接、超限 |
| SSE 慢消费者/内存耗尽 | 有界队列、连接限额、resync | 慢客户端、超 4 连接、重复/乱序/缺口 |
| 旧 Web 回归 | 不改旧事件/取消语义；跨渠道共用持久准入锁 | 现有 Agent/Playbook 测试与手式冒烟；旧 Web/v1 双向并发拒绝 |

## 14. FRF 聚焦测试与无头验收

所有命令从仓库根目录执行；Windows 只编辑，通过 `scripts/devbox.py` 同步到 FRF。禁止在 Windows 跑 cargo，禁止跑全量 `check`、全量 workspace 测试或生产部署。

### 14.1 聚焦单测

```bash
python scripts/devbox.py test -p zaobot-core --filter client_
python scripts/devbox.py test -p zaobot-core --filter recover_orphan
python scripts/devbox.py test -p zaobot-server --filter device_
python scripts/devbox.py test -p zaobot-server --filter client_
python scripts/devbox.py test -p zaobot-server --filter v1_
```

实施者应将新增测试命名为带 `client_`/`device_`/`v1_` 的名称，确保 filter 真能选中。`--filter` 是 cargo test 子串，不是测试文件名；若为 0 个测试必须视为失败。

### 14.2 集成测试与构建

```bash
python scripts/devbox.py test -p zaobot-server --filter client_contract::
python scripts/devbox.py test -p zaobot-server --filter client_restart::
python scripts/devbox.py test -p zaobot-server --filter client_attachments::
python scripts/devbox.py test -p zaobot-server --filter client_openapi::
python scripts/devbox.py build -p zaobot-cli
python scripts/devbox.py fmt-check
```

`fmt-check` 只做格式检查；若失败，用 `python scripts/devbox.py fmt` 在 FRF 格式化并拉回后检查差异。不要用全量 `check` 代替聚焦测试。

`devbox.py test` 当前没有 `--test` 参数，只能传 `--filter`；上面的 `client_contract::` 等 filter 会选中对应集成测试文件。执行者必须确认输出中的测试数量非 0。

`client_restart.rs` 采用测试二进制自身作为子进程服务器：父测试以 `--exact client_restart::child_server --nocapture` 加环境变量启动子进程，子进程用临时 `data_dir` 构建 `AppState/build_router`、调用 client 恢复并监听随机端口；父测试发送请求后 kill -9 子进程，再以同一 data_dir 启动新子进程验证恢复。这样不需要依赖 `CARGO_BIN_EXE_zaobot-cli`，也不操作 FRF 真实服务。普通运行该测试文件时，`child_server` 用例直接返回，避免递归。

child_server 必须用与生产相同的启动顺序：`Db::open → recover_orphan_runs → recover_orphan_client_runs → AppState::new/build_router → bind/listen`，并在 stdout 打印就绪端口。父测试等待就绪行后再发请求；超时、启动失败、非预期退出都视为测试失败，不能跳过。

### 14.3 无头 HTTP/SSE 验收场景

使用 Rust 集成测试（reqwest 已在 server 依赖中）或 Python 标准库脚本；不得引入浏览器自动化或原生外壳。测试服务使用临时 `data_dir`、独立端口、mock LLM/mock runner，不能触碰 FRF 真实站点/数据库。

1. **能力与身份**：匿名 capabilities 401；设备 access 200；API Key 401 `credential_type_not_allowed`；cookie 401；低版本 400；公开 openapi 无需认证；capabilities 与 OpenAPI 路径一致。
2. **配对全流程**：浏览器创建 pairing → 客户端 claim → 浏览器 approve → status 轮询取得 exchange challenge → 客户端提交 `{challenge,proof}` exchange → 设备列表出现；claim 前 reject/expired、错误/过期/重复 exchange 失败。
3. **刷新与撤销**：refresh 轮换后旧 refresh 重用 → 设备全撤销；单独撤销后 access/refresh 都失败；进行中的 SSE 关闭。
4. **发送幂等**：模拟 202 响应丢失，同 key 重试返回同 message/run；数据库只有一条 user message、一个 run、一次 worker 执行。并发 10 个同 key 请求结果一致。
5. **冲突**：同 key 不同 body → 409；同 client_message_id 不同内容 → 409；active run 时第二个 key → 409 `session_run_active`；旧 Web 正在运行时 v1 发送同一 session → 409，反向亦然。
6. **双端跟随**：设备 A 发送，设备 B GET run/events/SSE，从 `after=0` 收到相同稳定 ID/seq；A 断开不影响 B 与执行。
7. **断线恢复**：B 收到 seq N 后断开，重连带 `Last-Event-ID` 与 `after=N`；无重复应用、无缺口；模拟重复/乱序帧客户端去重。
8. **过期与 resync**：注入保留清理，使 after 低于水位 → 410 `cursor_expired`；snapshot 返回权威状态，新 after 可继续。
9. **重启**：发送后 kill -9 服务进程，重启后 GET run/snapshot 为 cancelled/interrupted；SSE 不假装旧流存活；不自动重放模型/工具。
10. **停止**：queued 取消不进入 running；running 取消传播到 Playbook 子 run；终态取消幂等；旧 `/api/bot/chat/{chat_id}/cancel` 仍可用。
11. **越权与 secret**：跨 user/bot/session/device 全部 404/403；事件、错误、审计扫描 token/密码形状；vault/provider/management 路径不可达。
12. **附件**：10 MiB 边界、哈希错误、MIME 伪造、pending 过期、越权读取、会话删除级联、路径不可见；删除后 outbox 重试失败仍不可下载，物理对象最终回收。
13. **SSE 终止错误**：401/403/404/410 不重连；429 遵守 Retry-After；正常终态关闭；慢消费者收到 resync。
14. **旧 Web 兼容**：现有 Agent chat 的 session/step/delta/done/failed 与 Playbook run SSE 测试通过；不要求 Web 调用 v1。
15. **跨渠道准入**：旧 Web 运行中 v1 同会话发送、v1 运行中旧 Web 同会话发送均 409；终态消息/事件与锁释放同事务；重启后无残留 active 锁，旧 Web 流仍保留原事件名。
16. **契约防漂移**：SessionView/RunView/RunSnapshot 不含 `last_seq`；`last_event_seq` 与事件 envelope 一致；消息 seq 与事件 seq 故意不同且客户端不混用。
17. **配对/事务边界**：claim secret 不出现在配对 JSON body/query；exchange body 为 `{challenge,proof}`；pending device 无 token 不可用；并发 exchange 只有一个成功；助手最终消息有完整桥接映射；外层事务不调用公有 `append_agent_message`。
18. **会话/附件级联**：active 会话删除返回 409 而不是被 CASCADE 静默删锁；无 session 旧 Web 模式保持原保护；会话删除先写附件 outbox，附件行 CASCADE 后 outbox 仍可清理物理对象。
19. **配对状态机**：claim 不产生 challenge/proof；claim_secret_hash 创建时 NULL、claim 原子替换；claim 前 reject/expired 合法，claimed/approved/consumed 必须有 hash；attempts 持久计数；status 返回 challenge 明文、exchange 提交 `{challenge,proof}` 后原子消费；业务认证 JOIN 有效 token；旧 Web 收尾失败仍释放锁且释放后停止写入。

### 14.4 完成定义

- 上述聚焦测试全部通过，且测试数量非 0；OpenAPI v1 与 capabilities/路由一致。
- 无头验收记录写入 `docs/tasks/ZAO-03-验收记录.md`，包含命令、测试数、失败/修复、FRF 环境与未验证项。
- 不部署生产；不以“未来客户端会适配”为由省略错误码、scope、撤销或 resync。

## 15. 实施前必须复核的未决接缝

以下 1-4 是 ZAO-01 合入后的**代码接缝复核项**，不是 API 契约待定项；契约本身已定稿。

### 15.1 ZAO-01 代码接缝（步骤 3 前必须确认）

1. ZAO-01 最终是否保留 `agent_messages.id INTEGER`，还是改为稳定字符串；决定 `client_message_ids` 桥接表是否必要。
2. ZAO-01 是否已有统一 Bot/session active run 检查与归档事务；v1 必须复用而不是复制。
3. `agent_sessions.bot_id` 最终是否仍允许 NULL；v1 只接受非空归属，旧数据回填由 ZAO-01 负责。
4. 现有 `run_gate` 是否仍为全局串行；若是，v1 不得新开并行写执行锁。

### 15.2 本阶段已固定的范围决定

5. 设备配对审批 UI 不在 ZAO-03 范围；本阶段用无头 HTTP 客户端完成管理员批准，未来原生客户端同样必须经过人类明确批准。若要求页面，另开任务。
6. 附件不要求模型实际读取；本阶段只存/取/引用，能力发现明确 `attachments.reference_only`，多模态不在范围。
7. Web 不迁移；兼容窗口按第 9 节执行。

以上接缝不阻塞骨架与设备/事件实现，但步骤 3/4 开始前必须把 1-4 的结论写回本文件，避免基于未稳定的 ZAO-01 细节双写 schema。
