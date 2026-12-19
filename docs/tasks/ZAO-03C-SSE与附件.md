# ZAO-03C：可恢复 SSE、附件与运行过期（阶段任务书）

- 日期：2026-12-12
- 状态：**可派发实施**（ZAO-03 步骤 5+6 收尾）
- 依据：`docs/tasks/ZAO-03-统一客户端API与可恢复事件.md` §5.4/§5.5/§7/§14.3；依赖 ZAO-03A/B（v29）。
- 目标：交付 v1 可恢复事件流、resync、附件最小实现、会话删除/运行过期与事件上限，并修复 `start_run_allowlist` 既有扫描失败。

## 范围

1. SSE `GET /api/v1/runs/{id}/events/stream`：`after`/`Last-Event-ID` 解析与冲突、事件 id/seq、历史页后订阅、1s 水位兜底、15s keepalive、终态关闭、慢消费者有界队列 + `run.resync_required`、每设备 4 连接、5s 认证复核（撤销即关）。
2. 事件上限/resync：单 run 20,000 条或 8 MiB 上限、delta_gap 控制帧、`oldest_event_seq` 水位、410 `cursor_expired` 带 `oldest_available_seq`/`snapshot_url`、`cursor_ahead`/`invalid_cursor`/`cursor_conflict`。
3. 会话删除 `DELETE /api/v1/sessions/{id}`：active run/lock 时 409 `session_chat_active`；删除关联消息/run/事件/附件/锁，保留审计。
4. 附件最小实现：v30 `client_attachments` + cleanup outbox；元数据申请/流式上传/哈希/MIME/大小（10MiB）/owner-bot-session 校验/授权下载/pending 24h 过期/引用保留/tombstone+异步物理删除；消息发送 `attachments` 引用（≤4）。
5. 运行过期：run/snapshot 过期返回 `run_expired`/`snapshot_expired`（tombstone 或等价持久标记），普通未知 ID 仍 `not_found`。
6. capabilities/OpenAPI 增加真实 `events.sse`、`attachments.reference_only` 与对应事件类型；不得宣称多模态/原生上传。
7. 修复 `crates/server/tests/start_run_allowlist.rs`：把 `bot_routines::execute_inner -> start_run_with_gate` 加入允许清单（例行任务合法调用点），不得用忽略/跳过。
8. 测试：SSE 断线重放/重复/乱序/缺口/过期/重启/撤销关闭/429；附件越权、MIME/哈希/超限、pending 过期、删除/outbox、路径不可见；会话删除 409；旧 Web/Playbook 回归；allowlist 扫描全绿。

## 非目标

- 不迁移 Web、不改旧 SSE parser/Playbook UI；不做原生 App/推送/多模态。
- 不实现 ZAO-03 之外的 Bot 管理/记忆/例行/vault/终端；设备仍只有 `bot.chat`。
- 不 build/release、不部署、不 git 提交（统一构建/E2E 等全部功能收敛）。

## 完成定义

- `zaobot-core --filter client_`、`zaobot-server --filter client_`/`v1_`/`sse`/`attachment`、fmt-check、clippy 通过；测试数非 0。
- 无头 HTTP/SSE 与附件边界测试通过；旧 Agent/Playbook 回归通过。
- 报告 v30 迁移、API/事件/附件形状、测试原文、残余风险。
