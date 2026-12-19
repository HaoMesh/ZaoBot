# ZAO-03C 可恢复 SSE、附件与运行过期验收记录

- 日期：2026-12-12
- 范围：ZAO-03 步骤 5+6；v30 事件预算/附件/outbox/tombstone、SSE、会话删除、附件上传下载、运行过期、`start_run_allowlist` 修复。
- 结论：**后端聚焦测试、fmt/clippy 通过；ZAO-03 代码层面的 A/B/C 阶段完成。按用户要求，统一标准构建与全量真实 E2E 在全部功能收敛后执行。**

## v30 迁移

- `client_runs` 增加 `delta_gap_at/delta_gap_reason/event_count/event_bytes`（列存在性判断并回填既有统计）。
- `client_attachments`（owner/bot/session/message/run、filename/mime/size/sha256/object_path/status/时间戳与 CHECK）、`client_attachment_cleanup`（无附件外键，级联删除后仍能回收物理对象）、`client_run_tombstones`。
- `LATEST_SCHEMA_VERSION=30`；迁移可重跑/版本回拨幂等，`PRAGMA foreign_key_check` 干净。

## SSE 与事件

- `GET /api/v1/runs/{id}/events/stream`：严格解析 `after`/`Last-Event-ID`（`<seq>` 或 `<event_id>:<seq>`）；`invalid_cursor`/`cursor_conflict`/`cursor_ahead`/`cursor_expired`；410 带 `oldest_available_seq`/`snapshot_url`。
- 历史页读事务 + 事件通知 + 1s 水位兜底；`id: <evt_id>:<seq>`、`event: <type>`、完整 envelope；15s keepalive；终态发完关闭；每设备 4 连接 429；5s 认证复核，撤销/过期发 error 后关闭；慢消费者 256 帧有界队列 + 5s 发送超时 → `run.resync_required`。
- 单 run 20,000 条/8MiB 预算；超限只丢最旧 delta，`delta_gap` 标记实时控制帧；终态/最终消息永不删；`oldest_event_seq` 单调持久水位。
- `run_expired` 404、`snapshot_expired` 410；他人 tombstone 不可见。

## 会话删除与附件

- `DELETE /api/v1/sessions/{id}`：`bot_chat_gate` + IMMEDIATE 检查 active lock/run，409 `session_chat_active`；级联消息/run/事件/附件/锁；审计；旧 Web 删除路径也写附件 outbox。
- 附件：申请元数据 → 24h upload_url；`PUT /attachments/{id}/content` 流式 `.part`、边写边 SHA-256、10MiB、magic/MIME、原子 rename、同内容重试；下载逐次 owner/ready、nosniff、Content-Disposition；未引用可删（tombstone+outbox），引用中 409；发送引用 ≤4、ready/同 user/bot/session，指纹含 id+sha256；路径不出现在响应。
- 过期/删除后立即 404；物理对象由 maintenance outbox 异步回收；pending 过期由维护清理。

## API/能力

- capabilities 只新增 `events.sse`、`attachments.reference_only` 与真实事件类型；OpenAPI 与路由防漂移测试通过。
- 修复 `start_run_allowlist`：加入 `bot_routines::execute_inner -> start_run_with_gate` 合法调用点。

## 测试原文（FRF）

```
panel-core --filter client_                 30 passed
panel-server --filter client_               15 passed（含 restart）
panel-server --filter v1_                   22 passed
panel-server --filter sse                   95 passed
panel-server --filter attachment             5 passed
panel-server --filter agent_                15 passed
panel-server --filter playbook_             25 passed
panel-server --filter production_start_run_and_engine_calls_are_all_allowlisted  1 passed
panel-server --filter openapi                9 passed
fmt-check / clippy (core/server/cli)        通过
```

## 残余风险

1. `client_run_tombstones` 暂不清理，会随过期 run 累积（每 run 一行）。
2. SSE 建流后游标过期/run 删除只能以 `event: error` 关闭（HTTP 头已发），无法改 410；TCP 完全僵死的慢消费者可能收不到 resync 帧，但连接额度会释放。
3. 上传 rename 成功、DB ready 提交前崩溃会留下孤儿对象；用户删除导致会话级联时未写附件 outbox。
4. 事件 8MiB 预算只算 payload，不含 envelope/id/type 开销。
5. `message.delta_gap` 只实时发送，重连不重放；客户端需靠 seq 缺口/snapshot 恢复。
6. keepalive/resync 的 15s 端到端定时未做长跑验收；其余 SSE 场景有集成测试。
7. 附件申请/上传/删除未单独写审计（会话删除/设备操作有审计），后续可补。
8. 未 build/release、未改 web-next/docs、未部署、未 git 提交；统一构建与全量 E2E 待全部功能收敛。
