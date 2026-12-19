# ZAO-NOTIFY-01：Bot 例行任务通知（任务书）

- 日期：2026-12-12
- 状态：**已实现并聚焦验收（2026-12-12；后端/前端测试通过；统一构建/E2E 待全部功能收敛）**
- 依据：ADR-061 §2.7 / ZAO-02 第一版“明确不发通知”的扩展点；本任务只补齐显式、按 routine 归属的通知，不引入全局规则借用。
- 目标：用户为单个例行任务配置一个 Webhook 接收端和通知事件；执行结果先落库，投递独立于执行，失败不重跑、不改执行结果。

## 数据（v31）

`bot_routines` 增加：

- `notify_enabled INTEGER NOT NULL DEFAULT 0 CHECK(...)`；
- `notify_webhook_enc TEXT`（server 用 MasterKey AES-256-GCM 加密；core 不解释）；
- `notify_on_success INTEGER NOT NULL DEFAULT 1`；
- `notify_on_failure INTEGER NOT NULL DEFAULT 1`；
- `notify_on_skipped INTEGER NOT NULL DEFAULT 0`。

`bot_routine_runs` 增加：

- `delivery_error TEXT`（安全摘要，≤300 字符，绝不含 URL）；`delivery_attempted_at INTEGER`。
- 继续使用已有 `delivery_status (not_requested|pending|sent|failed)`。

迁移逐列判断、可重跑；旧 routine 默认关闭；既有回执 `delivery_status` 不变。

## API（owner scope，复用 routine 归属）

```
GET  /api/bots/{id}/routines/{routine_id}/notification
PUT  /api/bots/{id}/routines/{routine_id}/notification
POST /api/bots/{id}/routines/{routine_id}/notification/test
```

- GET：`{item:{enabled, configured, on_success, on_failure, on_skipped, last_status, last_error?}}`；绝不返回 Webhook URL/密文。
- PUT：`{enabled?, webhook_url?, on_success?, on_failure?, on_skipped?}`。URL 只写；`enabled=true` 时必须已有或本次提供 URL；URL 用现有告警 Webhook 的 URL 校验/长度/协议规则（含 SSRF 既有边界），加密后落库；空字符串清除 URL 并禁用。审计 `bot_routine_notify_configured`，detail 不含 URL。
- POST test：发送固定测试 payload，返回 `{ok, status}`；失败安全文案；审计 `bot_routine_notify_test`。
- 跨用户/跨 Bot 404；归档 Bot 不可修改配置但仍可读。

## 投递

- 触发：routine run 进入终态 `ok/failed/skipped/interrupted`；按 `notify_enabled` 与对应事件开关。
- 执行先提交终态/报告；投递独立后台任务；投递成功/失败只更新该回执 `delivery_status/delivery_error/delivery_attempted_at`，绝不改 execution、不重跑。
- 投递失败重试一次（复用现有 webhook 10s 超时/3s 间隔/安全错误翻译）；最终 failed。重启不补发 pending。
- Payload 固定且有界：
  ```json
  {"source":"zao_bot_routine","bot":{"id","name"},"routine":{"id","name","task_type"},
   "run":{"id","status","scheduled_at","started_at","finished_at","error_code"},
   "text":"..."}
  ```
  不含报告正文、params、路径、数据库名、URL、token、secret、工具参数。
- 手动执行同样通知；同一次 run 每个事件只发一次。
- 不读取 `alert_rules`、不复用全局规则、不写 `alert_events`；只使用与告警 Webhook 相同的传输/校验/重试/脱敏实现（必要时抽通用 helper）。

## 前端

- Agent 例行任务列表/详情显示 `delivery_status` 中文；已配置通知时显示“通知已启用”与最近结果。
- 新增通知设置对话框：启用开关、Webhook URL（只写，已配置时占位“已配置，留空不修改”）、成功/失败/跳过事件复选、测试发送；保存/测试错误按安全文案；URL 不进入 toast/localStorage/URL。
- 只有 routine 所属 Bot 可编辑；归档 Bot 只读；与现有 active/409 语义一致。
- 375px 不溢出，所有服务端文本按文本渲染。

## 非目标

- 全局通知规则、邮件/SMTP、通知模板、重试队列、跨机投递、移动推送；
- 执行中通知、报告正文外发、模型生成通知内容；
- 统一构建/E2E 暂不做（用户要求全部功能收敛后统一执行）。

## 验收

- v31 迁移/幂等；配置 owner/跨用户/归档/URL 校验/加密无回显；测试发送成功/失败。
- run 终态后 delivery 独立更新；执行结果与报告不受投递失败影响；成功/失败/跳过事件开关；手动/计划覆盖；重启不补发。
- 不读取 alert_rules/不调用旧 Notifier 规则形状；审计/日志/响应无 URL/secret。
- 后端聚焦测试、fmt/clippy；前端本地 tsc/vitest 通过；统一构建/E2E 后续。
