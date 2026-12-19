# 例行任务通知（ZAO-NOTIFY-01）验收记录

- 日期：2026-12-12
- 范围：v31 按 routine 的 Webhook 通知配置、执行后异步投递、测试发送、前端通知设置与投递状态；不读取全局 alert_rules。
- 结论：**后端聚焦测试与前端本地测试通过；全量 core 出现一个由 v29 外键引起的既有测试夹具失败，正在由 ZAO-03B 修复。按用户要求，统一构建与真实 E2E 在修复及全部功能收敛后执行。**

## 后端

- v31：`bot_routines.notify_enabled/notify_webhook_enc/notify_on_success/notify_on_failure/notify_on_skipped`；`bot_routine_runs.delivery_error/delivery_attempted_at`；逐列幂等，`LATEST_SCHEMA_VERSION=31`。
- API：`GET/PUT /api/bots/{id}/routines/{routine_id}/notification`、`POST .../test`；GET 不含 URL/密文；URL 只写、空串清除并停用、启用必须有地址；复用告警 Webhook URL 校验/SSRF 边界，MasterKey 加密；归档 GET 可读，PUT/test 409；审计不含 URL。
- 投递：run 终态 ok/failed/skipped/interrupted 提交后异步发送；成功/失败只更新该回执 `delivery_status/delivery_error/delivery_attempted_at`，不改执行/报告/不重跑；失败重试一次（10s 超时/3s 间隔）；每 run 至多一次；覆盖手动/计划/所有 skip；启动恢复只对本次新 interrupted 尝试，pending 不补发。
- Payload 严格 `source/bot/routine/run/text`，无报告/params/路径/库名/URL/token/secret；不读取 alert_rules/不写 alert_events；抽取通用 WebhookTransport 供告警与 routine 共用。
- 测试：`panel-core --filter routine_notify` 3、`panel-server --filter routine_notify` 8、`--filter bot_routine` 39、`--filter webhook` 6；fmt-check/clippy 通过。
- **全量 panel-core：264 passed / 0 failed**（此前 `upgrades_v7_database_and_keeps_rows` 因 v29 `client_message_ids` 外键的测试夹具回退失败，已在测试夹具关闭 FK 修复，生产迁移未改）。

## 前端

- `lib/agent/bots.ts`：通知配置 GET/PUT/test 类型/API、URL 只写/遮盖、delivery error 归一化/300 字符上限、安全错误映射。
- `bot-routine-notification.tsx`：通知设置对话框（启用、Webhook URL、成功/失败/跳过、保存、测试、清除地址、最近投递/错误）；归档只读。
- `bot-routines.tsx`：列表通知徽标/最近投递/安全错误；历史回执投递状态/尝试时间/失败原因。
- 验证：本地 `tsc` 0；`bots.test.ts` + `bot-routines.test.tsx` 36 项、agent 全量 61 项通过。统一阶段 FRF 全量前端 116 文件 / 2626 tests 连续两次通过，标准构建 44.155s、140 文件 / 7,848,046 B、sha1 一致（index `d60eea49…`）。

## 残余

1. 主密钥轮换未重加密 `notify_webhook_enc`；轮换后需重新填写 URL（安全失败，不外发）。
2. 恢复后到投递 spawn 之间若再次崩溃，该 interrupted 通知会丢（符合不补发 pending）。
3. `delivery_error` 只保留传输摘要（如 HTTP 500），不含接收端响应体。
4. 前端列表每条 routine 单独 GET 通知配置（N+1），随列表轮询。
5. 未 build/release、未部署、未 git 提交。
