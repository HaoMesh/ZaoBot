# ZAO-03B 持久运行与幂等发送验收记录

- 日期：2026-12-12
- 范围：ZAO-03 步骤 3+4；v29 持久 run/event、会话消息映射、幂等创建/发送、Agent worker、取消/恢复、旧 Web 共用 active 锁；不含 SSE/附件。
- 结论：**后端聚焦测试、fmt/clippy 通过；真实重启子进程测试通过。SSE/附件/会话删除与最终统一构建/E2E 留到 ZAO-03C 与收敛阶段。**

## 迁移与存储（v29）

- `client_session_creations`、`client_runs`、`client_run_events`、`client_session_counters`、`client_message_ids`、`client_session_active`；`LATEST_SCHEMA_VERSION=29`；唯一约束/外键/索引；既有会话回填 counter；`PRAGMA foreign_key_check` 0 违规。
- 消息 seq 与事件 seq 分离；稳定 `msg_/run_/evt_` ID；事件 seq 在 `BEGIN IMMEDIATE` 中锁 counter 分配；助手消息 ID 由 run id 派生，支持 delta 先于最终消息。
- 新会话创建在 `BEGIN IMMEDIATE` 内同时写 session/counter/消息/run/事件/active 锁/幂等记录。

## API 与 worker

- v1：Bot 列表/详情、会话列表/创建/详情/消息、发送、run 读取/snapshot/events 分页、取消；全部 `V1Authn` + `bot.chat` + 客户端版本头。
- 幂等：`Idempotency-Key` 指纹；同 key 重放、不同 body 409；同 `client_message_id` 恢复/冲突；active run 409。
- 旧 Web 有 session 的 `/api/bot/chat` 与 v1 共用 `client_session_active`，锁按 `(session_id,run_id)` 幂等释放；旧事件名/取消不变。
- Agent worker 从 DB run 重建执行，delta UTF-8 16 KiB 切分/32 KiB 预算；工具事件只写脱敏 preview；终态消息/事件/run/锁同事务。
- 启动恢复：queued→cancelled、running/cancel_requested→interrupted，补消息/事件，清空 active 锁；CLI 在监听前执行，不续跑。
- 保留清理：事件/终态 run 清理与 `oldest_event_seq` 单调水位；活跃 run 事件按保留期清理。

## 测试原文（FRF）

```
panel-core --filter client_              23 passed
panel-server --filter client_            12 passed（含 client_restart）
panel-server --filter v1_                17 passed
panel-server --filter agent_             15 passed
panel-server --filter client_restart::    2 passed
fmt-check                                通过
clippy -p core -p server -p cli          通过
```

额外回归：`routes_agent` 39、`routes_playbook` 57、`routes_bots` 23、`routes_agent_sessions` 7、`propose` 94、`maintenance` 34 通过。覆盖丢响应同 key 重放、10 并发、同 client id 冲突、active 409、双设备、v1/旧 Web 互斥、取消保留半截文本、panic 收尾、跨用户 404、token 不回显、cursor 410、真实子进程重启恢复。

## 已知问题/残余

1. **`crates/server/tests/start_run_allowlist.rs`** 扫描测试仍有既存失败：`bot_routines::execute_inner -> start_run_with_gate` 未列入允许清单；属例行任务新增调用点，ZAO-03C 修补时一并更新，不能忽略。
2. 未实现 SSE `/events/stream`、附件、`message.delta_gap`、`run.resync_required`、`run_expired`/`snapshot_expired` tombstone、单 run 20k 条/8MiB 总上限、`DELETE /sessions/{id}`；归 ZAO-03C。
3. 工具 preview 仍可能含业务数据中的宿主路径（现有脱敏/截断，不做任意路径抽取）。
4. snapshot 最多最近 200 条消息；旧 Web 持久锁由 Drop 释放，进程被 kill 依赖启动恢复清锁。
5. 未 build/release、未改 web-next/docs、未部署、未 git 提交；统一构建与真实 E2E 待全部功能收敛。
