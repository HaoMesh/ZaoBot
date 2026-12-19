# Zao Bot 移动端 / PC 端对接调研（2026-12-10）

- 状态：**调研结论，未实现**
- 关联：ADR-059、ADR-014、ADR-044
- 方法：核对 OpenClaw、Rakazo、Matrix、Home Assistant 的官方文档/源码
- 重要口径：下文“当前项目事实”来自本轮只读调研，实施前仍需按代码复核；竞品信息会变化。

## 1. 结论

未来移动端与桌面端应作为 **Zao Bot 第一方客户端**，不是现有自动化 API Key 的扩展。

推荐顺序：

1. 保留现有 `/api/bot/*` 与浏览器会话；
2. Bot/运行持久化时引入稳定 `bot_id`、`session_id`、`message_id`、`run_id`；
3. 新增小型 `/api/v1/*` 客户端契约；
4. 使用 HTTPS JSON + 可恢复 SSE；
5. 只有出现明确双向/低延迟需求时才增加 WebSocket，且复用同一运行/事件契约。

不要现在开发 iOS/Android/Tauri 外壳，也不要把 API Key 当设备凭证。

## 2. 竞品可借鉴点

### OpenClaw

- JSON WebSocket 网关，显式协议版本协商、scope 与设备挑战。
- 新设备通常需要批准；批准后签发绑定设备与角色的 token。
- 配对批准不等于永久连接授权，重连仍检查当前设备状态。
- 事件带序号/状态版本与快照恢复，不假设所有历史帧永久可重放。

来源：

- https://github.com/openclaw/openclaw/blob/main/docs/gateway/protocol.md
- https://github.com/openclaw/openclaw/blob/main/docs/gateway/protocol/handshake.md
- https://github.com/openclaw/openclaw/blob/main/docs/gateway/protocol/auth.md
- https://github.com/openclaw/openclaw/blob/main/packages/gateway-client/src/reconnect-policy.ts

**取舍**：借鉴身份、撤销、序号与快照语义；不照搬复杂协议范围协商，Zao Bot 当前只有少量第一方客户端。

### Rakazo

- 原生应用可配置自托管服务地址；桌面支持连接已有实例。
- API Key 是自动化身份，与客户端登录身份分开。
- 长任务采用：创建任务 → 读取任务状态 → SSE 订阅事件 → 后续消息独立端点。
- 事件 schema 有稳定 event id 与会话内 `seq`。
- 桌面配对使用短时、一次性二维码/深链，服务端只存哈希；手机可单独断开。
- Electron 设备 token 优先放 OS 安全存储；Linux 无真实 keyring 时拒绝持久化，不退化成固定密钥。

来源：

- https://github.com/elie222/rakazo/blob/main/docs/bot-api.md
- https://github.com/elie222/rakazo/blob/main/docs/self-host-clients.md
- https://github.com/elie222/rakazo/blob/main/packages/contracts/src/threads/events.ts
- https://github.com/elie222/rakazo/blob/main/apps/desktop/src/main/auth/device-token-cipher.ts

**取舍**：借鉴任务/事件契约与安全存储；不照搬其 sandbox/computer 高权限模型。

### Matrix / Home Assistant

- Matrix 的初始同步、增量 `since`、分页历史、稳定事件 ID、设备事务 ID 与独立 access/refresh token 适合多设备一致性。
- Home Assistant 展示较轻量的 WebSocket 认证与请求 ID 关联模式。

来源：

- https://spec.matrix.org/latest/client-server-api/
- https://developers.home-assistant.io/docs/api/websocket/

**取舍**：Zao Bot 先做单管理员、少量客户端，不需要完整 Matrix 同步体系；保留游标与幂等思想即可。

## 3. 现有 Zao Bot 的关键缺口

现有对话入口是 `POST /api/bot/chat`，SSE 绑定在发起 POST 上。事件包括 session、step、delta、tool_call、tool_result、assistant、done、failed；取消是 `POST /api/bot/chat/{chat_id}/cancel`。

这意味着：

- 另一台设备无法直接附着到正在运行的对话；
- 断线重连原 POST 可能创建第二轮对话，需要幂等机制；
- `RunHub` 有内存重放与滞后补偿，但事件没有持久序号，进程重启后不可恢复；
- Agent 消息目前主要持久化最终 user/assistant 文本，不是可恢复事件日志。

因此后续客户端契约不能只“改事件名”，必须先有持久运行身份与游标。

## 4. 推荐最小契约

### 4.1 版本与能力发现

```http
GET /api/v1/capabilities
Authorization: Bearer <device-access-token>
```

```json
{
  "api_version": 1,
  "min_client_version": "1.0.0",
  "features": ["bot.runs", "events.sse", "device.revoke"],
  "event_types": ["run.started", "message.delta", "run.completed"]
}
```

- 主版本不支持：明确要求升级；
-  additive 字段可增加，不改变旧字段含义；
- 发布版本、数据库 schema 版本、客户端构建版本分开。

### 4.2 三类身份分离

| 身份 | 用途 | 存储 |
|---|---|---|
| 浏览器会话 `zaobot_sid` | Web 管理端 | HttpOnly cookie |
| 设备 access/refresh token | 官方 PC/移动客户端 | 客户端 OS keychain/keystore；服务端只存哈希 |
| API Key | 外部自动化/MCP | 现有 scope：read/backups/propose/execute |

设备凭证必须绑定用户、安装 ID、平台、scope 与撤销状态。refresh token 轮换并检测重用；危险操作仍要求新鲜的人类再认证，refresh token 不能替代。

### 4.3 配对

二维码/深链只是便利入口，不是唯一方式：

1. 已登录管理员创建短时、一次性 pairing；
2. 客户端提交自己的公钥与设备元数据；
3. 管理员明确批准；
4. 客户端一次性获取 access/refresh token；
5. 设备可单独撤销，下次请求立即失效。

配对码需限速、哈希存储、绑定预期设备信息并审计。公钥证明设备身份，**批准仍是人类动作**。

### 4.4 发送与跟随分离

```http
POST /api/v1/bots/{bot_id}/sessions/{session_id}/messages
Idempotency-Key: 01J…
{"content":{"type":"text","text":"检查磁盘"}}
```

```http
202 Accepted
{"message_id":"msg_…","run_id":"run_…","status":"queued"}
```

```http
GET /api/v1/runs/{run_id}
GET /api/v1/runs/{run_id}/events?after=41
POST /api/v1/runs/{run_id}/cancel
```

- 持久化 `(run_id, idempotency_key)`，重试返回原结果；
- 每个会话明确单写者或队列语义，避免交错执行；
- HTTP 响应丢失不得产生第二条用户消息或第二次副作用。

### 4.5 持久、有序、可去重事件

每个会话使用单调序号：

```text
id: 184
event: bot
data: {"id":"evt_…","seq":184,"type":"message.delta","run_id":"run_…","text":"磁盘"}
```

推荐事件：`run.started`、`message.delta`、`tool.started`、`tool.completed`、
`approval.required`、`run.waiting_input`、`run.completed`、`run.failed`、`run.cancelled`。

规则：

- delta 只用于显示；最终消息内容与 message id 是权威状态；
- SSE `Last-Event-ID` 是提示，原生网络栈不一定暴露，需同时支持 `?after=`；
- 游标超出保留窗口时返回明确 `resync_required`，客户端拉快照；
- 传输可至少一次，客户端必须按 event id 去重；
- 清理历史不能让旧游标“看起来有效”。

### 4.6 传输选择

默认 SSE：

- 输入、取消、审批用普通认证 POST；
- 服务端到客户端用 SSE；
- 后台运行脱离 HTTP 连接；
- 重连使用有上限的指数退避与抖动；
- 401/403/撤销/版本不匹配等终止错误不无限重试。

WebSocket 只在打字状态、语音、协作 computer 控制等明确双向场景加入，且必须复用同一运行/事件契约。

### 4.7 附件与推送

附件使用可续传上传，绑定 owner/session，校验大小、类型、哈希与保留期；下载逐次授权，不暴露任意宿主路径。

推送只是唤醒提示：

- APNs/FCM token 按设备注册、轮换、失效清理；
- payload 只带 opaque id 与通用文案；
- 不带消息正文、命令输出、凭据或 secret；
- 打开推送后从服务端拉快照/游标；
- 多设备去重，重装后重新注册。

## 5. 现在应做、不应做

### 现在应做

- 定义 Bot、conversation、message、run、event、device 的稳定 schema；
- 给运行与事件加稳定 ID、会话序号、持久游标与幂等创建；
- 增加 `/api/v1/capabilities` 与快照/SSE 重放语义；
- 用无头 HTTP/SSE 客户端测试断线、重启、双设备与撤销；
- 为附件与推送注册留接口，不实现原生外壳。

### 不应做

- 不把现有 API Key 直接当原生客户端凭证；
- 不为了“实时”早上第二套 WebSocket 业务通道；
- 不把 token delta 当 canonical message；
- 不把推送当可靠传输或授权；
- 不在服务端契约稳定前开发多个原生外壳。

## 6. 对 ZAO-01 的影响

ZAO-01 先交付持久 Bot 与隔离记忆，不需要同时实现设备配对。但必须留下接缝：

- 所有资源有稳定 ID 与 `bot_id`；
- 对话/运行事件能关联会话与运行；
- 错误码稳定，secret 不进入错误；
- 模型 Key 只在后端；
- 不新增无 scope 永久 token。

后续 ZAO-03 再实现 `/api/v1`、设备凭证、持久事件游标与幂等运行创建。
