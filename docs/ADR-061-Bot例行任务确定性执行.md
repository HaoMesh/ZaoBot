# ADR-061：Bot 例行任务的确定性执行与回执

- 日期：2026-12-10
- 状态：**已实现并验收（2026-12-11；v27、后端/前端门禁、真实 E2E、独立审查 9 项修复；2026-12-12 增加按 routine 显式 Webhook 通知；`docs/verify/zao-routines/report.md`、`docs/verify/zao-notify/report.md`）**
- 关联：ADR-042（固定 systemd timer）、ADR-060（Bot/例行任务定义）、ADR-059、ADR-028
- 目标：让例行任务真正可运行，但不为无人值守场景新增模型自由执行面。

> 本文的“仓库事实”是编写时对工作区代码的只读核对，不是对未发布版本的运行验收。
> ZAO-01 可能仍在修改；实施前必须重读相关文件。具体 schema、SQL 抢占条件、HTTP 形状、
> 文件清单与测试步骤以 [ZAO-02 任务书](tasks/ZAO-02-Bot例行任务.md) 为准。
> 本文不改变 ADR-042 已采纳的固定 timer、allowlist、敏感/再认证拒绝和失败不重试决策。

## 1. 背景与代码事实

ZAO-01 已有 Bot 例行任务定义，但定义仍是 dormant。现有代码事实如下：

1. `crates/core/src/db.rs` 的 `LATEST_SCHEMA_VERSION` 编写时为 **21**，`migrate_v21`
   创建 `bot_profiles`、`bot_memories`、`bot_routines` 等；没有 `bot_routine_runs`。
2. `bot_routines` 已有 `id/bot_id/name/instructions/plan/task_type/params/schedule/enabled/
   created_at/updated_at`，FK 是 `bot_profiles(id) ON DELETE CASCADE`，没有运行态、
   revision、时区或下次运行字段。
3. `crates/server/src/scheduler.rs` 的 `tick_once` → `tick` 已串行处理
   `playbook_schedules`；`run_one` 在真正启动剧本前用 `state.run_gate.try_lock_owned()`
   实现“忙则跳过”。`scheduler::spawn` 仍保留、仍未被调用。
4. 真正接线的入口是 `crates/cli/src/main.rs`：`serve` 在数据目录锁、数据库打开、
   `recover_orphan_runs` 与状态组装之后调用
   `scheduler::spawn_signal_listener_with`。`register_signal_listener` 在更早的启动阶段安装。
5. `scripts/zaobot-jobs.timer` 为 `OnBootSec=15s`、`OnUnitActiveSec=30s`、
   `Persistent=false`；`scripts/zaobot-jobs.service` 为 oneshot，执行固定命令
   `systemctl kill --signal=SIGUSR1 --kill-whom=main zaobot.service`。没有业务参数、
   环境变量命令或 HTTP 触发入口。
6. `playbook_runs` 没有 FK 指向 Bot；其 `bot_id` 只是可空来源标记。启动恢复
   `recover_orphan_runs` 会把 queued 改为 cancelled、running 改为 interrupted，
   不自动回滚或续跑。
7. 当前 Bot 的前端仅有 Bot/记忆组件，例行任务没有 UI；ZAO-01 API 始终返回
   `execution_supported=false`。

## 2. 决策

### 2.1 第一版只执行确定性任务

| task_type | 执行方式 | 是否允许写主机 |
|---|---|---|
| `host_inspect` | 固定只读采集：主机读数、服务失败、磁盘、安全检测摘要 | 否 |
| `site_backup` | 复用内置 `site_backup` 剧本，仅打包 ZaoBot 管理的站点配置与引用片段 | 是，写备份产物 |
| `db_dump` | 复用内置 `db_dump` 剧本，导出已有数据库连接或本机数据库 | 是，写导出产物 |

`instruction` 只作为报告说明或通知文本，不作为 shell、模型提示或权限来源。
第一版例行任务**不调用 LLM**。模型驱动的主动任务等持久运行、策略快照与成本控制成熟后另立 ADR。

### 2.2 增量扩表，不做表重建

- 保留 `bot_routines` 及其 id，**增量增加**运行态字段；不得为 ZAO-02 重建表、
  改 id 或让 ZAO-01 定义变成孤儿。
- 新增 `bot_routine_runs` 持久回执；回执不随 routine 或 Bot 删除级联消失。
- `bot_routine_runs.bot_id` 使用 `ON DELETE RESTRICT`，不可改成 CASCADE。
  当前 `delete_bot` 已拒绝仍有 `playbook_runs`/`playbook_drafts` 的 Bot，因此新增回执后，
  已有例行回执的 Bot 也会按既有 `bot_has_sessions` 语义被拒绝删除。这是保留审计的
  有意结果；ZAO-02 不新增“强制删 Bot 并抹掉回执”的旁路。
- 完整 DDL、索引和迁移注意事项见 ZAO-02 §3。

### 2.3 触发仍是一次 tick，不新增调度器

真实调用路径保持为：

```text
zaobot-jobs.timer（30s，Persistent=false）
  → zaobot-jobs.service（oneshot）
  → systemctl kill --signal=SIGUSR1 --kill-whom=main zaobot.service
  → serve 预先注册的 tokio SignalListener
  → spawn_signal_listener_with 的串行循环
  → scheduler::tick_once(state)
  → tick(state)：先处理 playbook schedules，再处理 Bot routines
```

- 不调用 `scheduler::spawn`，不增加 interval，不在启动时补跑。
- 一个 tick 内先串行处理 schedules，再串行处理 routines；不建立两类任务并行执行的流水线。
- 两类执行都使用 `AppState.run_gate`。tick 在执行前 `try_lock_owned`，拿不到就 skipped；
  普通 HTTP/Agent 剧本入口仍按既有语义等待同一把锁，ZAO-02 不改它们的排队行为。
- `spawn_signal_listener_with` 的 mutex 只防止同一进程多个 tick 并发；数据库抢占条件
  仍是重复信号、并发调用和未来多进程的最终去重依据。

### 2.4 状态与抢占

`bot_routines` 增加：

- `next_run_at`、`last_run_at`、`last_status`；
- `config_revision`：任何执行语义字段变化都递增；
- `schedule_timezone`：保存计算 `next_run_at` 时使用的宿主时区标识；
- `policy_snapshot_json`：保存启用/更新时的 Bot 能力、上限与剧本策略快照，tick 重读并比较。

`bot_routine_runs` 记录：

- `id`、`routine_id`、`bot_id`、`scheduled_at`、`started_at`、`finished_at`；
- `task_type`、`config_revision`、`policy_revision`；
- `execution_status`：queued/running/ok/failed/skipped/interrupted；
- `delivery_status`：第一版固定 `not_requested`；pending/sent/failed 仅为后续扩展枚举；
- `execution_kind`：schedule/manual；
- `error_code`、有界报告，不含 secret；
- `playbook_run_id` 仅在备份/导出实际创建剧本运行时写入。

同一 routine 同一 `scheduled_at` 只能有一个回执。唯一键
`(routine_id, scheduled_at, execution_kind)` 与事务内条件更新共同防止重复副作用：
必须在同一个 IMMEDIATE 事务中验证 enabled、配置 revision、Bot active/上限、时间和
时区，推进 `next_run_at`，再插入该 occurrence 的回执。抢占失败或发现 active 回执时
不执行、不再插入第二条。

“同一 occurrence 最多执行一次”只适用于同一 routine 定义。暂停后恢复、或改名/改说明后
恢复，可能跨 revision 再触发同一墙钟分钟；这仍是一个合法的新 occurrence。第一版不把
暂停时间窗口内被错过的任务补跑出来。

### 2.5 时间、重叠与重启语义

- cron 沿用现有五段语法、别名与服务器本地时间；保存绝对 `next_run_at` 与宿主时区标识。
- 启用和配置变更时从严格晚于当前时间重新计算，不立刻执行，也不回填暂停期间的任务。
- 每次 tick 比较当前时区标识与缓存；不一致时重算 `next_run_at`，不沿用错误绝对时间。
- 迟到超过 10 分钟：skipped，不补跑，并推进到未来触发点。
- 同一 routine 有 queued/running 回执：skipped，不排队；全局 `run_gate` 忙：skipped，不排队。
- 执行失败：不自动重试，等下个周期。
- 暂停/归档：enabled=0、next_run_at=NULL；不取消已经启动的执行。
- 进程重启：queued → interrupted（第一版不保留 cancelled，以免出现两个中断类别）、
  running → interrupted；不自动续跑。对关联 `playbook_runs` 同时执行现有
  `recover_orphan_runs`，两边结果以回执表为准，恢复失败不得静默放行。
- 状态时间约束：queued/skipped 的 started_at 与 finished_at 均为 NULL；running 必须
  started_at 非空、finished_at 为 NULL；ok/failed/interrupted 必须两者非空且
  finished_at >= started_at。queued 重启恢复为 interrupted 时，started_at 与 finished_at
  均取恢复时间，表示开始前已存在未决回执，不表示副作用已经发生。
- 合法转换为 queued→running/skipped/interrupted、running→ok/failed/interrupted；
  skipped/ok/failed/interrupted 为终态，更新 helper 必须带原状态条件，不能反向改写。
- 取消只作为后续增强，第一版不提供“执行中取消”的 API 或 UI 承诺。

### 2.6 固定参数与执行策略

- API 创建/更新与 tick 执行侧都检查 task_type allowlist，并检查 Bot active 与执行上限。
- `host_inspect` 只接受有界白名单 sections，不接受主机、路径、单位、命令、脚本、URL 或 secret。
- `site_backup` 只接受域名；`site_root` 由服务端固定为 `<data_dir>/nginx`，备份落点由动作
  自身固定。调用方不能传 `backup_dir`。
- `db_dump` 只接受已保存的 connection id（可省略以表示本机）与数据库名；engine 由连接记录
  推导，dump_file 由服务端按数据库与时间戳生成，调用方不能传文件名模板或路径。
  Bot routine 的 params 不接受 `{timestamp}`/`dump_file`；历史 schedules 的占位符规则不变。
- 执行侧再次展开/生成安全 basename，并拒绝历史参数中的路径、命令、未知键和 secret。
  固定文件名规则为 `<database>-YYYYMMDD-HHMMSS.sql/.dump`；连接引用只允许 `local` 或
  已有连接 id，不接收主机、用户名、密码或 DSN。
- Bot 必须 active，且 `can_execute_low_risk=true` 才可运行任一例行任务。巡检是固定只读工具，
  不借用对话权限；备份/导出是写主机动作，显式打开低风险执行上限是启用前提。
  `execute_dangerous=true` 不能绕过敏感、危险、再认证或无人值守限制。
- 任何需要审批、人类确认、再认证或含敏感/secret 参数的剧本都不得进入无人值守执行。
- 内置剧本定义若被改成敏感/危险/再认证或引入未批准步骤，运行时应 fail closed，不能只信 id。
- Bot 归档时例行任务停用；恢复归档不自动启用。提高 Bot 执行能力或启用 routine 都写审计。
- 第一版保留 `plan` 列兼容旧数据，但 API 不接受它，执行器永不读取它。

### 2.7 执行与投递分离

- 执行完成先落 `execution_status`；投递状态独立保存，不参与执行结果。
- **第一版不自动发送 routine 通知**。现有 `alert_rules` 没有 Bot/routine 归属，也没有明确
  用户归属；不得自动选择面板第一条 webhook、借用其它 Bot/告警渠道或静默外发任务名/状态。
- 所有回执保持 `delivery_status=not_requested`。`pending/sent/failed` 枚举与字段仅作为扩展点；
  ZAO-02 不提供绑定配置、不调用 Notifier、不新增通知 API/UI、不写假 `alert_events`。
- 未来只有显式绑定到该 Bot/routine 的已有通知配置才可发送；通知正文只带 Bot 名、任务名、
  结果状态与 opaque run id，不带日志原文、路径、数据库名或 secret。
- 未来发送失败只能更新 delivery，不能改变 execution、不能重跑任务，并继续复用现有
  webhook 超时/重试与 URL 脱敏。绑定与归属需独立授权设计。

## 3. API 与 Web

沿用 ZAO-01 的 `/api/bots/{id}/routines`，响应增加：

- `next_run_at`、`last_run_at`、`last_status`、`config_revision`；
- `execution_supported=true`；
- `effective_enabled`、`blocked_reason`：区分用户开关与 Bot 归档/上限造成的不可运行；
- `GET /api/bots/{id}/routines/{routine_id}/runs` 查看回执；
- 可选手动执行入口只允许 active Bot、有效上限和已保存配置，仍走同一抢占/锁。

PATCH 使用“省略保留、显式 null 清空”的三态语义；具体请求、响应、错误码见 ZAO-02 §6。
Bot 工作区展示下次运行、最近结果与通知结果；dormant 页面不轮询，归档 Bot 只读。

## 4. 已知差异、边界与未决问题

1. **ADR-042 的时区承诺大于当前 schedules 事实**：当前 `ScheduleRecord` 没有时区字段，
   也没有 tick 时区变化检测。ZAO-02 必须为 Bot routines 实现时区快照/重算，但不能声称
   现有 playbook schedules 已经具备该能力。是否同步升级 schedules 属于独立改动。
2. **ADR-042 的部分路径描述与剧本事实不完全一致**：内置 `db_dump.yaml` 没有 `backup_dir`
   参数；server 在 Engine 中覆盖该值，固定根来自 `zaobot.data_dir`。本 ADR 的 Bot 映射按
   实际代码执行，不把默认 `/var/lib/zaobot` 硬编码为唯一生产路径。
3. **现有 `prepare_scheduled_params` 只检查 basename**：没有拒绝未知参数，也没有把展开后
   字符限制为安全集合。ZAO-02 的服务端生成文件名必须比这个历史函数更严格，不能直接
   放宽所有 schedules 的参数规则。
4. **现有 `Notifier` 不能原样用于 routine 事件，且现有规则没有 Bot/routine 归属**。
   第一版因此不发送 routine 通知，所有回执保持 `not_requested`；不得借用全局第一条规则，
   不得伪造 alert 审计或为了复用而扩大 Bot 对规则/密钥的访问。显式绑定与授权另立设计。
5. **审计保留与 Bot 删除存在张力**：保留回执意味着有例行历史的 Bot 可能长期无法删除。
   这是当前 fail-closed 删除策略与保留责任记录的交叉结果，需要产品后续明确归档/匿名化方案；
   ZAO-02 不擅自加清除回执接口。
6. **“同时只执行一个”是单进程/单数据目录保证**：真实多进程部署未提供，也不在 ZAO-02
   验证范围。`run_gate` 是进程内锁；SQL 抢占防重复 occurrence，不替代跨进程执行互斥。
   现有 DataDirLock 限制同一数据目录一个 serve。

## 5. 测试要求

- 非 allowlist 任务在创建、更新、手动入口与 tick 两侧都拒绝；
- 同一 occurrence 并发 tick 只执行一次，revision/时区变化不能绕过抢占；
- 重复信号、进程重启、迟到、重叠与失败不重试；
- Bot 归档/删除、权限收紧、参数篡改与 secret 拒绝；
- 时区变化重算，旧绝对时间不被误用；
- 执行状态时间约束的合法/非法迁移测试，特别是 queued → running（finished_at 仍 NULL）；
- 执行成功但通知失败的状态分离留作未来扩展测试；第一版验收所有结果均保持
  `delivery_status=not_requested`，且不读取规则、不调用 Notifier、不外发；
- routine 删除后回执保留；
- 前端启用/暂停/历史/错误与 dormant 页面未激活不请求。

所有测试命令必须在 FRF 通过 `scripts/devbox.py` 执行；本任务不运行测试、不部署生产。

## 6. 非目标

- 不让模型定时自由调用工具；
- 不执行任意 shell/SQL/脚本；
- 不自动升级、改防火墙、SSH 或删除站点/数据库；
- 不引入新的常驻调度进程；
- 不承诺 exactly-once 投递或跨机调度；
- 不承诺崩溃瞬间已完成写动作的 exactly-once；重启后的 interrupted 必须人工检查。

## 7. 实施记录（2026-12-11）

- 当前 schema 已含多账号/云电脑，实施使用 **v27**（任务书写于 v22）：逐列扩展 `bot_routines`，新增 `bot_routine_runs`（`bot_id ON DELETE RESTRICT`、routine_id 无物理 FK）、回执索引与旧行 dormant 化。
- 实现 `host_inspect` / `site_backup` / `db_dump` 三种固定任务、统一参数/站点/连接/剧本策略校验、`tick_due` 事务抢占、queued/running 重启 interrupted、终态回执与按 `runs.retention_days` 清理；不新增常驻循环，不发送通知（`delivery_status` 恒 `not_requested`）。
- 手动执行有意使用**当前** Bot/剧本策略，不比较启用时的快照；用户在场且 archived/低风险/剧本安全边界仍硬拒绝。
- Docker 托管 `app:<instance>` 连接不开放给例行数据库导出（任务书禁止来源别名），前端过滤并提示；`db_dump` 快照包含连接的非密绑定指纹，host/port/socket/username/origin 变化会 `policy_changed`，口令轮换不失效。
- 独立审查 9 项已修复或明确为设计：tick 陈旧时钟、连接换绑、params 回显、失效目标下暂停/改名、active 判定、degraded disks、审计关联等。
- 验收：`docs/verify/zao-routines/report.md`。
- **通知扩展（2026-12-12，ZAO-NOTIFY-01）**：v31 为每个 routine 增加显式 Webhook 配置（URL 加密、URL 只写、成功/失败/跳过开关、测试发送）；执行终态先落库，再异步投递，投递结果只更新回执 `delivery_status/delivery_error`，失败重试一次、不改执行/不重跑；不读取 `alert_rules`/不写 `alert_events`，payload 只含 Bot/任务/run/状态。验收 `docs/verify/zao-notify/report.md`。
