# ZAO-01 HTTP 契约 v1

- 日期：2026-12-10
- 状态：**ZAO-01 前后端共同契约**
- 关联：ADR-060
- 范围：仅 ZAO-01；不是未来 `/api/v1` 设备客户端契约。

所有端点都需要现有浏览器会话认证。另一个用户的资源统一返回 404。
列表响应统一 `{ "items": [...] }`，单资源响应统一 `{ "item": ... }`。
错误沿用现有 `ApiError` 的 `{ "error": "...", "hint"?: "...", "code"?: "..." }`。

## 1. Bot

### `GET /api/bots`

参数：`include_archived=true` 时包含归档 Bot，默认只返回未归档 Bot。
按 `created_at ASC, id ASC`。默认 Bot 始终存在。

### `POST /api/bots`

```json
{
  "name": "网站助手",
  "avatar": "🤖",
  "instructions": "关注网站可用性与备份。",
  "provider_id": null,
  "capabilities": {
    "propose": true,
    "execute_low_risk": false,
    "execute_dangerous": false
  },
  "limits": {
    "max_steps": null,
    "max_history_messages": null,
    "max_tool_result_chars": null
  }
}
```

约束：

- `name` 必填，1..80 字符；
- `avatar` 可空，<=16 字符；
- `instructions` 可空，<=4000 字符；允许换行与制表符，拒绝 NUL、ESC 等控制字符；
- `provider_id` 可空或当前用户可见的 provider；
- 未提供 `capabilities` 时默认 `propose=true`，两个 execute 为 false；
- `limits` 空值表示继承全局设置；数值必须在全局允许范围内，服务端再夹紧；
- secret 形状拒绝，错误不回显输入。

### `GET /api/bots/{id}`

返回 Bot 详情。

### `PATCH /api/bots/{id}`

部分更新，字段同上；`archived` 可独立更新。未提供的顶层字段不变。
`capabilities` 与 `limits` 提供对象时，对象内未提供的子字段保持不变；`limits` 子字段显式
`null` 表示恢复继承全局。提高任何执行能力上限必须写审计。默认 Bot 不可删除。
归档 Bot 的例行任务定义保持禁用；恢复归档不自动启用任何例行任务。
若 Bot 仍有进行中的对话，归档返回 409 `bot_chat_active`，避免旧任务在归档后继续产生副作用；
历史会话仍可查看，但归档 Bot 不能创建或继续对话。

### `DELETE /api/bots/{id}`

- 默认 Bot：409 `default_bot_protected`；
- 仍有会话、运行或提案引用：409 `bot_has_sessions`，不留下孤儿运行/审批记录；
- 其他用户：404；
- 成功删除 Bot 的显式记忆与休眠例行任务定义，不删除站点、备份、模型账号或审计。

Bot JSON：

```json
{
  "id": "bot_default_1",
  "name": "默认 Bot",
  "avatar": null,
  "instructions": "",
  "provider_id": null,
  "capabilities": {
    "propose": true,
    "execute_low_risk": false,
    "execute_dangerous": false
  },
  "limits": {
    "max_steps": null,
    "max_history_messages": null,
    "max_tool_result_chars": null
  },
  "archived": false,
  "is_default": true,
  "created_at": 1760000000,
  "updated_at": 1760000000
}
```

`limits` 的 null 表示继承；前端展示“跟随全局”，不擅自填一个假值。
`is_default` 由服务端计算，不接受客户端修改。

## 2. 显式记忆

### `GET /api/bots/{id}/memories`

按 `updated_at DESC, id ASC`，第一版上限 100 条。

### `POST /api/bots/{id}/memories`

```json
{
  "title": "备份偏好",
  "content": "站点备份放在 /var/backups/sites，保留最近 7 份。",
  "source_session_id": null
}
```

- title 1..120；content 1..2000；两者允许换行与制表符，拒绝 NUL、ESC 等控制字符；
- `source_session_id` 可空，但必须属于同一用户与同一 Bot；
- PEM private key、`zb_`、`sk-`、`ghp_`、AWS `AKIA` 等明显 secret 拒绝；
- 成功返回 201 + `{item}`。

### `PATCH /api/bots/{id}/memories/{memory_id}` / `DELETE`

同样验证 Bot 归属。PATCH 省略字段保持原值；`source_session_id` 显式 `null` 仅清空来源，
不能把省略来源误解为清空。DELETE 返回 `{ "ok": true }`。

Memory JSON：

```json
{
  "id": "mem_…",
  "bot_id": "bot_default_1",
  "title": "备份偏好",
  "content": "站点备份放在 /var/backups/sites，保留最近 7 份。",
  "source_session_id": null,
  "created_at": 1760000000,
  "updated_at": 1760000000
}
```

## 3. 例行任务定义（不执行）

### `GET/POST /api/bots/{id}/routines`

### `PATCH/DELETE /api/bots/{id}/routines/{routine_id}`

```json
{
  "name": "每日巡检",
  "instruction": "检查站点、磁盘与安全告警，生成摘要。",
  "task_type": "host_inspect",
  "params": {},
  "schedule": "0 9 * * *",
  "enabled": false
}
```

- name 1..120；instruction <=4000；schedule 可空，<=128；
- `task_type` 第一版只接受 `host_inspect`、`site_backup`、`db_dump`；
- `params` 必须是对象，只接受对应任务的白名单参数，不能包含命令、脚本、任意路径或 secret；
- `instruction` 只作为报告说明，不是执行权限来源；
- 第一版只保存定义，`enabled` 不得触发任何执行；
- PATCH 省略 `enabled` 保持原值，省略 `schedule` 保持原值；`schedule:null` 清空计划；
- 响应额外带 `"execution_supported": false`，前端明确展示“尚未支持自动执行”；
- 默认 `enabled=false`。

## 4. 会话与对话兼容

### `GET /api/bot/sessions?bot_id=<id>&limit=20`

- `bot_id` 可空：兼容旧行为，返回该用户全部会话；
- 有 `bot_id` 时验证归属并只返回该 Bot 会话；
- session JSON 增加 `bot_id`，旧会话回填后非空。

### `GET /api/bot/sessions/{id}?bot_id=<id>`

- `bot_id` 可空：兼容旧行为，返回当前用户可见会话；
- 有 `bot_id` 时验证归属并只返回该 Bot 会话；不一致统一 404 `bot_mismatch`。

### `DELETE /api/bot/sessions/{id}?bot_id=<id>`

- Bot scope 与详情相同，不依赖 DELETE 请求体；
- 会话有进行中的对话时返回 409 `session_chat_active`，避免悬空 SSE 写入；
- 成功后消息按外键级联删除，返回 `{ "ok": true }`。

### `POST /api/bot/chat`

请求在现有字段上增加：

```json
{
  "session_id": "s_…",
  "message": "检查磁盘",
  "bot_id": "bot_default_1",
  "permission": "bypass",
  "provider_id": null,
  "context": { "page": "overview", "objects": [] }
}
```

规则：

- `bot_id` 可空：使用当前用户默认 Bot；
- 未知或不属于当前用户的 Bot：404 `not_found`；已归档 Bot：409 `bot_archived`；
- 续聊时 session 的 Bot 必须与请求 Bot 一致；不一致 404 `bot_mismatch`；
- 新会话写入 Bot id；
- SSE 首个 session 帧增加 `bot_id`；
- 后续 SSE 事件类型不变；
- 请求权限与 Bot 上限求交，客户端不能提权。
- Bot 的直接执行工具始终拒绝 `requires_reauth` 剧本，即使打开危险执行上限也不能绕过
  新鲜人类再认证；此类操作只能由人类通过提案审批路径提供再认证后执行。

模型选择优先级：

1. Bot 的 `provider_id` 非空时，始终使用该 provider，忽略请求中的 `provider_id`；
2. Bot 未指定 provider 时，使用请求明确提供的 `provider_id`；
3. 两者都未指定时，使用全局默认 provider；
4. provider 仍被至少一个 Bot 固定引用时，删除返回 409 `provider_in_use`；
   管理员必须先清除 Bot 的 provider 固定选择，再删除 provider，不能静默把 Bot 路由到另一个模型；
5. provider 列表与详情仍不返回 API Key；Bot 表单只保存 provider id。

会话的 `provider_id` 只记录创建时信息，不覆盖上述解析规则。

### `POST /api/bot/chat/{chat_id}/cancel`

可选 JSON body `{ "bot_id": "bot_…" }`。提供时必须与对话所属 Bot 一致，不一致 404；
省略 body/`bot_id` 保持旧客户端兼容，仅校验用户归属。取消只影响当前 chat_id，不跨 Bot。

## 5. 稳定错误码

| HTTP | code | 场景 |
|---:|---|---|
| 400 | `invalid_bot` | 名称/指令/能力/上限非法 |
| 400 | `invalid_memory` | 记忆长度、控制字符或 secret 形状 |
| 400 | `invalid_routine` | 例行任务定义非法 |
| 404 | `not_found` | Bot/记忆/会话不存在或不属于当前用户 |
| 409 | `default_bot_protected` | 删除默认 Bot |
| 409 | `bot_has_sessions` | Bot 仍有会话/运行/提案引用，不能删除 |
| 409 | `bot_chat_active` | Bot 仍有进行中的对话，不能归档 |
| 409 | `bot_archived` | Bot 已归档，不能继续对话 |
| 404 | `bot_mismatch` | 会话与请求 Bot 不一致（不泄露其它用户资源细节） |
| 409 | `session_chat_active` | 会话有进行中的对话，不能删除 |
| 409 | `provider_in_use` | provider 仍被 Bot 固定引用，不能删除 |
| 400 | `permission_denied` | 请求权限或 Bot 上限不足 |

现有 `ApiError` 若不能稳定携带 `code`，ZAO-01 后端需增加最小支持，不能只靠中文 error 字符串让前端判断安全状态。
