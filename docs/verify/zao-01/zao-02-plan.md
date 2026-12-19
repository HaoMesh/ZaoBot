# ZAO-02 实施前规划与门槛复核

- 日期：2026-12-11
- 状态：**仅规划；ZAO-01 尚未整体验收，不开始编码**
- 依据：`docs/ADR-061-Bot例行任务确定性执行.md`、`docs/tasks/ZAO-02-Bot例行任务.md`、`docs/verify/zao-design-review.md`

## 1. 当前门槛

ZAO-01 的后端完整门禁、真实 Rust 后端 HTTP 53/53、真实后端浏览器 33/33 与 R01–R22 已通过；但官方前端完整 `tsc/vitest/build` 仍为 FAIL。因此：

- 不把 ADR-060 改为已验收；
- 不创建 v22 迁移；
- 不改 scheduler/routine 执行代码；
- 不启用任何 dormant routine；
- 不部署、不打包、不提交 git。

## 2. 已复核的代码接缝

| 接缝 | 当前事实 | ZAO-02 开工时动作 |
|---|---|---|
| schema | `LATEST_SCHEMA_VERSION=21`；`bot_routines` 已存在，字段为定义态 | 新增 `migrate_v22`，逐列检查后 ALTER；不得重建旧表 |
| routine API | `execution_supported=false`；三态 PATCH 已修复 | 保持兼容，再增加运行态与回执字段 |
| 调度入口 | `scheduler::tick_once` → `tick` 仅处理 playbook schedules | 两类任务同 tick 串行；复用 SIGUSR1，不新增常驻循环 |
| 执行锁 | `AppState.run_gate` 为单进程互斥 | 执行前 `try_lock_owned`，忙则 skipped；HTTP/Agent 等待语义不变 |
| 运行记录 | `playbook_runs.bot_id` 可空且无 FK；Bot 删除检查已有引用 | 回执使用独立表与 RESTRICT；不把回执塞进 playbook_runs |
| 任务参数 | ZAO-01 已有 task_type/白名单键校验，但仍为定义态 | API 与 tick 共用统一策略校验器；执行侧再次校验 |
| 恢复 | `recover_orphan_runs` 不续跑 | routine queued/running → interrupted；关联 playbook run 同步收尾 |
| 通知 | Notifier 是 alert 专用，规则无 Bot 归属 | 第一版全部 `delivery_status=not_requested`，不读取规则、不外发 |
| 前端 | Bot/记忆已有；routine 无 UI | 在 Bot 工作区增加 routine 页签；未激活不请求 |

## 3. 第一批实施切片（门槛通过后）

1. **core v22**：增量列、`bot_routine_runs`、row mapping、due/claim/finish/recover/prune；先写空库、含旧定义、重复迁移与并发 claim 测试。
2. **统一策略校验**：task allowlist、固定参数、Bot active/低风险上限、剧本敏感/再认证/动作检查；API 与执行侧共用。
3. **调度状态机**：599/600/601 秒迟到边界、overlap、全局 gate 忙、时区变化、重启恢复、失败不重试；先只做 skipped 路径。
4. **固定执行器**：`host_inspect` 有界只读 DTO；`site_backup`/`db_dump` 映射固定参数后复用现有剧本运行。
5. **API 与 Web**：运行态 JSON、三态 PATCH、回执分页、可选手动执行、启用/暂停/历史/错误；归档只读，dormant 兼容。

每一步只在 FRF 经 `scripts/devbox.py` 运行相关测试；不跑无关全量发布门禁。

## 4. 必须保留的安全不变量

- 不执行任意 shell、SQL、脚本、路径、URL、DSN 或 secret；
- 不让 LLM 定时自由调用工具，不自动批准提案；
- 危险、敏感、再认证、confirm_only 剧本 fail closed；
- `execute_dangerous=true` 不能绕过低风险上限或无人值守限制；
- 同一 occurrence 事务内抢占，重复信号/并发 tick 不重复副作用；
- 停机不补跑，失败不自动重试，崩溃后 interrupted 必须人工检查；
- 不新增主控/被控，不修改生产 timer，不借用其他 Bot 的模型或通知配置；
- 回执保留审计；有回执的 Bot 暂时不能删除，不私加清除口子。

## 5. 开工前必须重新确认

1. ZAO-01 官方前端全量门禁与浏览器验收是否已通过；
2. `bot_routines` 最终 DDL、routine JSON 与 Bot 归档/删除事务是否与当前任务书一致；
3. v22 是否仍为下一个迁移号；
4. `tick` 是否仍只处理 schedules，`spawn` 是否仍未被调用；
5. `start_run_with_gate` 的可见性与 `bot_id` 传递是否仍可复用；
6. 当前 `run_gate` 与 DataDirLock 的单进程边界是否变化。

任一接缝变化都先更新任务书与 ADR-061 的仓库事实，再派发实施。
