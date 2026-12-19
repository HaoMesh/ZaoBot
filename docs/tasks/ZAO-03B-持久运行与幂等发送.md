# ZAO-03B：持久运行与幂等发送（阶段任务书）

- 日期：2026-12-12
- 状态：**可派发实施**（ZAO-03 步骤 3+4）
- 依据：`docs/tasks/ZAO-03-统一客户端API与可恢复事件.md` §5-§8；依赖 ZAO-03A 设备认证（v28）已完成。
- 目标：先交付 v1 Bot/会话/消息读取、幂等发送、持久 run/event 与后台 Agent worker；SSE/附件留到 ZAO-03C。

## 范围

1. v29 迁移：`client_session_creations`、`client_runs`、`client_run_events`、`client_session_counters`、`client_message_ids`、`client_session_active`（按任务书 §5.1/§6.1；不含附件表）。
2. 持久事件 seq、稳定 `evt_`/`msg_`/`run_` ID、消息 seq 与事件 seq 分离、counter 行、恢复/保留清理。
3. API：`GET /api/v1/bots`、`/bots/{id}`；sessions 列表/详情/消息；创建会话+首条消息；向已有会话发消息；`GET /runs/{id}`、`/snapshot`、`/events?after=`；`POST /runs/{id}/cancel`。全部设备 `bot.chat` scope。
4. 幂等发送/创建：`Idempotency-Key`、请求指纹、`client_message_id`、同 key 并发/丢响应重放、不同 body 冲突；单会话 FIFO active 锁；旧 Web 有 session 的 chat 共用 `client_session_active`，旧事件名/取消行为不变。
5. Agent worker：从持久 run 重建执行、映射事件、写库后再流/通知、取消传播、启动恢复（queued→cancelled、running/cancel_requested→interrupted，不续跑）。
6. 无头 HTTP 集成测试：丢响应重试、并发同 key、双设备、跨渠道互斥、重启恢复、越权/secret；不实现 SSE/附件。

## 非目标

- 不实现 `/runs/{id}/events/stream` SSE、resync 流、附件上传/下载（ZAO-03C）。
- 不迁移 Web/不改现有 Agent SSE parser 或 Playbook UI；配对 UI 已独立完成。
- capabilities/OpenAPI 只宣称本阶段真实能力，不宣称 events.sse/attachments。
- 不部署、不 build/release（统一构建另做）。

## 完成定义

- core `client_*`、server `client_*`/`v1_*` 聚焦测试、fmt-check、clippy 通过；测试数非 0。
- 无头 HTTP 集成测试覆盖任务书 §14.3 中本阶段相关场景；旧 Agent/Playbook 回归测试通过。
- 真实启动恢复测试（子进程/临时 data_dir）通过，不自动续跑。
- 报告迁移版本、API 形状、测试原文、未实现项。
