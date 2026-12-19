# ZAO-02：Bot 例行任务确定性执行（完整任务书）

- 日期：2026-12-10
- 状态：**已实现并验收（2026-12-11，实际迁移为 v27；验收 `docs/verify/zao-routines/report.md`）**
- 版本说明：任务书写于 v21/v22；当前主线已到 v26（多账号/云电脑），实施时按现状新增 v27，表结构与旧行兼容，安全契约不变。
- 关联：ADR-061、ADR-042、ADR-060、ADR-028、ZAO-Bot 领域模型
- 实施环境：Windows 只编辑；Rust/前端构建与测试只在 **FRF** 经 `scripts/devbox.py` 执行
- 安全边界：不执行任意 shell/SQL/脚本，不让 LLM 定时自由调用工具，不建主控/被控，不部署生产

## 1. 目标与非目标

### 1.1 产品闭环

用户为某个 Bot 创建、启用、暂停、编辑、删除例行任务；系统在固定 timer 的一次 tick 中
串行执行确定性任务；页面显示下次运行、最近结果、失败原因和投递结果。任务绑定 Bot，
执行时使用人类管理员保存的固定配置，不使用对话中的自然语言作为执行授权。

### 1.2 第一版范围

| task_type | 输入 | 执行 | 写入 |
|---|---|---|---|
| `host_inspect` | 仅可选 sections | 固定只读采集 | 无 |
| `site_backup` | 域名 | 内置 `site_backup` | 固定备份目录中的产物 |
| `db_dump` | 已有连接 id/本机 + 数据库名 | 内置 `db_dump` | 固定备份目录中的产物 |

### 1.3 非目标

- 任意命令、shell、SQL、脚本、路径、URL、DSN、secret；
- LLM 定时执行、模型自由调用工具、主动提案自动批准；
- 危险/敏感/再认证剧本、升级、防火墙、SSH、站点/数据库删除；
- 执行中取消、补跑、自动重试、常驻 interval、HTTP/公网触发；
- 新通知渠道、exactly-once 投递、跨机调度、生产部署；
- 重建 `bot_routines`、改变 ZAO-01 的 Bot/记忆身份与归属规则。

## 2. 仓库事实（实施前复核，不把这些当成未完成的设计）

以下为编写任务书时对 `E:\ROOT\ZaoBot` 的只读核对；ZAO-01 仍在另一条线上修改。

| 事实 | 证据 |
|---|---|
| 最新 schema 常量为 21，`bot_routines` 在 v21 创建，尚无运行回执表 | `crates/core/src/db.rs` |
| `bot_routines` 已有 id、Bot 归属、name、instructions、plan、task_type、params、schedule、enabled、时间戳；FK CASCADE 到 Bot | `crates/core/src/db.rs::migrate_v21` |
| ZAO-01 后端 routine 定义默认 disabled，响应 `execution_supported=false`；无 runs 路由 | `crates/server/src/routes_bots.rs`、`crates/server/src/lib.rs` |
| `scheduler::tick_once` → `tick` 只处理 playbook schedules；`run_one` 用 `run_gate.try_lock_owned` 忙则跳过 | `crates/server/src/scheduler.rs` |
| `scheduler::spawn` 存在但未调用，不能假设有 30 秒进程内 interval | `crates/cli/src/main.rs` 的注释与调用 |
| 实际信号路径已在 CLI 接线：预注册 listener，状态就绪后 `spawn_signal_listener_with` | `crates/cli/src/main.rs::serve` |
| timer/service 文件存在，固定 30 秒、Persistent=false、SIGUSR1 | `scripts/zaobot-jobs.timer`、`scripts/zaobot-jobs.service` |
| 剧本运行由 `start_run_with_gate` 创建 queued `playbook_runs` 并后台执行；有 `bot_id` 来源标记 | `crates/server/src/routes_playbook.rs` |
| 启动恢复把 queued→cancelled、running→interrupted，不续跑 | `crates/core/src/db.rs::recover_orphan_runs`、`crates/cli/src/main.rs` |
| `playbook_runs.bot_id` 无 FK；删除 Bot 会拒绝仍有 playbook run/draft 的 Bot | `crates/core/src/db.rs` |
| 内置 `db_dump` 无 `backup_dir` 参数；Engine 用 zaobot 注入值覆盖它 | `crates/playbook/playbooks/db_dump.yaml`、`crates/playbook/src/engine.rs`、`crates/server/src/state.rs` |
| 历史 `prepare_scheduled_params` 展开 `{timestamp}`/`{database}`，但只做 basename 检查 | `crates/server/src/scheduler.rs` |
| `host.snapshot()` 提供 CPU/内存/磁盘等；总览另有 60 秒缓存的失败 systemd unit；安全扫描有 60 秒缓存 | `crates/core/src/host.rs`、`crates/server/src/routes_overview.rs`、`crates/server/src/routes_security.rs` |
| `Notifier::send` 依赖 `AlertRuleRow`，webhook payload 是 alert 形状，不能不经适配发 routine 事件 | `crates/server/src/webhook.rs`、`crates/server/src/state.rs` |
| Bot 前端只有 Bot/记忆，routine 无 UI；Agent 页面有独立 tab | `web-next/src/components/agent/`、`web-next/src/pages/agent/index.tsx` |

**已采纳的安全决策不得因实现困难而放宽**：固定 timer、allowlist、敏感/再认证拒绝、
失败不重试、停机不补跑、审批绝不无人值守、无任意执行面。

## 3. 数据库设计（v22，完整 SQLite schema）

### 3.1 决策：保留旧表并增量加字段

**不是新建一张替代表。** `bot_routines` 保留原 id 与 ZAO-01 数据，v22 只增加运行态字段。
理由：定义与执行状态是一对一聚合；保留 id 才能让旧 API、 Bot 归属和未来历史引用连续。
也不把 runs 塞进 JSON 字段或复用 `playbook_runs`：巡检没有剧本，且 schedules 与 Bot
routines 的权限、保留和 UI 语义不同。

### 3.2 迁移约束

在 `crates/core/src/db.rs` 新增 `migrate_v22`，把 `LATEST_SCHEMA_VERSION` 改为 22，并在
`migrate()` 中调用。遵循现有 `migrate_step`/IMMEDIATE 事务模式，DDL 与
`PRAGMA user_version=22` 在同一事务；失败保留 v21。

v21 已在事务中创建 `bot_routines`，v22 面向“空表”和“已存在定义的 v21 库”。测试可能
在已有 v22 列的最新 schema 上回退 `user_version`，因此必须逐列用
`pragma_table_info('bot_routines')` 检查后再 `ALTER TABLE`，不能假设缺列。
旧行迁移值：

- `enabled=0`；
- `next_run_at=NULL`；
- `config_revision=1`；
- `schedule_timezone=NULL`；
- `policy_snapshot_json` 默认 `{}` 表示无快照；
- `last_* = NULL`。

即使旧行意外是 enabled=1，迁移也统一置 0：ZAO-01 的 dormant 语义不允许升级即自动执行。
`plan` 列保留，不再接受新写入，也不得由执行器读取。

### 3.3 完整 schema

以下 SQL 是实施目标。字段类型/约束与现有 rusqlite 风格一致；时间均为 Unix 秒。

```sql
-- migrate_v22：逐列检查后 ALTER；以下展示最终定义
ALTER TABLE bot_routines ADD COLUMN next_run_at INTEGER;
ALTER TABLE bot_routines ADD COLUMN last_run_at INTEGER;
ALTER TABLE bot_routines ADD COLUMN last_status TEXT
  CHECK (last_status IS NULL OR last_status IN
    ('queued','running','ok','failed','skipped','interrupted'));
ALTER TABLE bot_routines ADD COLUMN config_revision INTEGER NOT NULL DEFAULT 1
  CHECK (config_revision >= 1);
ALTER TABLE bot_routines ADD COLUMN schedule_timezone TEXT
  CHECK (schedule_timezone IS NULL OR length(schedule_timezone) <= 128);
ALTER TABLE bot_routines ADD COLUMN policy_snapshot_json TEXT NOT NULL DEFAULT '{}'
  CHECK (length(policy_snapshot_json) <= 16384);

CREATE TABLE IF NOT EXISTS bot_routine_runs (
  id                TEXT PRIMARY KEY,
  routine_id        TEXT NOT NULL,
  bot_id            TEXT NOT NULL REFERENCES bot_profiles(id) ON DELETE RESTRICT,
  scheduled_at      INTEGER NOT NULL,
  started_at        INTEGER,
  finished_at       INTEGER,
  routine_name      TEXT NOT NULL CHECK (length(routine_name) BETWEEN 1 AND 120),
  task_type         TEXT NOT NULL CHECK (task_type IN
                      ('host_inspect','site_backup','db_dump')),
  config_revision   INTEGER NOT NULL CHECK (config_revision >= 1),
  policy_revision   INTEGER NOT NULL CHECK (policy_revision >= 1),
  execution_status  TEXT NOT NULL CHECK (execution_status IN
                      ('queued','running','ok','failed','skipped','interrupted')),
  execution_kind    TEXT NOT NULL CHECK (execution_kind IN ('schedule','manual')),
  delivery_status   TEXT NOT NULL DEFAULT 'not_requested' CHECK (delivery_status IN
                      ('not_requested','pending','sent','failed')),
  error_code        TEXT CHECK (error_code IS NULL OR length(error_code) <= 64),
  report_json       TEXT NOT NULL DEFAULT '{}'
                    CHECK (length(report_json) <= 16384),
  playbook_run_id   TEXT,
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL,
  CHECK (scheduled_at > 0),
  CHECK (started_at IS NULL OR started_at > 0),
  CHECK (finished_at IS NULL OR finished_at > 0),
  CHECK (started_at IS NULL OR finished_at IS NULL OR finished_at >= started_at),
  CHECK (
    (execution_status IN ('queued','skipped')
      AND started_at IS NULL AND finished_at IS NULL)
    OR
    (execution_status = 'running'
      AND started_at IS NOT NULL AND finished_at IS NULL)
    OR
    (execution_status IN ('ok','failed','interrupted')
      AND started_at IS NOT NULL AND finished_at IS NOT NULL
      AND finished_at >= started_at)
  )
);

CREATE UNIQUE INDEX idx_bot_routine_runs_occurrence
  ON bot_routine_runs(routine_id, scheduled_at, execution_kind);
CREATE INDEX idx_bot_routine_runs_bot_time
  ON bot_routine_runs(bot_id, scheduled_at DESC, id DESC);
CREATE INDEX idx_bot_routine_runs_routine_time
  ON bot_routine_runs(routine_id, scheduled_at DESC, id DESC);
CREATE INDEX idx_bot_routine_runs_active
  ON bot_routine_runs(execution_status, routine_id)
  WHERE execution_status IN ('queued','running');
CREATE INDEX idx_bot_routines_due
  ON bot_routines(enabled, next_run_at)
  WHERE enabled = 1 AND next_run_at IS NOT NULL;

-- 可选增强：SQLite 不支持给已有列添加 FK，故 runs.routine_id 不建物理 FK。
-- 应用层所有创建路径必须验证 routine 存在且 bot_id 匹配；删除 routine 时保留回执。
-- playbook_run_id 也不建物理 FK：playbook_runs 有独立保留期，可能先被清理。
```

约束说明：

- `bot_id` **必须 RESTRICT**。不能 CASCADE，否则删 Bot 会静默抹掉责任记录。
- `routine_id` 故意不加 FK：routine 删除后历史仍可读。创建回执必须在事务内验证
  `bot_routines.id=routine_id AND bot_id=目标 Bot`；禁止孤立/跨 Bot 回执。
- `error_code` 使用稳定枚举字符串，如 `invalid_config`、`bot_archived`、
  `capability_denied`、`late`、`overlap`、`gate_busy`、`task_failed`、
  `interrupted`、`policy_changed`、`invalid_params`。报告不得含参数原文或 secret。
- `started_at` 是首次进入 running 的时间；queued/skipped 的 started_at、finished_at 都必须为 NULL。
- `running` 必须 started_at 非空且 finished_at 为 NULL；`ok`/`failed`/`interrupted` 必须两者
  非空且 finished_at >= started_at。`finished_at` 仅 ok/failed/interrupted 必填；queued/skipped
  为 NULL；running 为 NULL。恢复/异常收尾按目标终态写该时间。
- `routine_name` 是创建回执时的名称快照，删除 routine 后仍可显示；长度与定义一致。
- `report_json` 是服务端构造的有界 DTO；数据库长度约束只是兜底，写入前必须截断/拒绝。
- `playbook_run_id` 可空，只对 `site_backup`/`db_dump` 实际启动剧本时写入。
- 若团队坚持物理 FK，可新增 `ON DELETE RESTRICT` 并让删 routine 事务先检查回执，
  但会改变“删除定义后仍保留回执”的产品行为，**不得擅自采用**。
- `playbook_runs` 没有 user_id，不能仅凭 Bot 归属假设其列表权限；runs API 必须先验证路径
  Bot 归属，再只返回该 Bot 的 `playbook_run_id` 关联结果，不复用无 bot_id 过滤的全局详情路由。

### 3.4 保留与删除

- DELETE routine：先禁止新抢占，再删除定义；回执保留，API 不再提供按已删 routine 查历史。
  删除本身仍需 Bot 当前用户归属；有 active 回执时按 §6.3 返回 409，不静默取消。
- 删除 Bot：现有 `delete_bot` 的 run/draft 检查扩展为也检查 `bot_routine_runs`。
  有回执时返回现有 409 `bot_has_sessions`，不删 Bot；不能为了删 Bot 删回执。
- 回执保留期建议复用设置 `runs.retention_days`，但必须加新的 core prune 方法，在现有
  `maintenance::run_once` 中调用；只删已终结且超过保留期的回执，绝不删 active。
  清理时间基准：ok/failed/interrupted 用 `finished_at`；skipped 没有 finished_at，统一用
  `updated_at`（回执状态写入时间），不得读取不存在的 finished_at。删除前不要求
  routine/Bot 仍存在。
- `playbook_runs` 仍按既有 `runs.retention_days` 清理；两者可能一先一后消失。
  回执中的 `playbook_run_id` 变为悬空引用时，API 返回 null/不可用标记，不得 500。

## 4. 调度、状态机与事务

### 4.1 真实调用路径

```text
zaobot-jobs.timer
  → zaobot-jobs.service
  → systemctl kill --signal=SIGUSR1 --kill-whom=main zaobot.service
  → tokio SignalListener
  → scheduler::spawn_signal_listener_with
  → scheduler::tick_once
  → tick
      1. 现有 playbook schedules（保持行为）
      2. due Bot routines（ZAO-02）
```

不得调用 `scheduler::spawn`，不得新增 interval、启动补跑或 HTTP trigger。系统无 systemd /
非 Unix 时只允许测试直接调用 `tick_once`，不能偷偷增加轮询兜底。

### 4.2 共用 run_gate 的串行策略

- 保留 `spawn_signal_listener_with` 的 tick mutex：一个进程内 tick 不重叠。
- tick 按顺序处理 schedules，再处理 routines；每个 routine 在真正执行前
  `state.run_gate.clone().try_lock_owned()`，拿不到立即 skipped，不等待、不排队。
- 备份/导出把已持有的 guard 传给 `start_run_with_gate`，任务在整个运行期间持锁；
  `await_done` 结束后才处理下一个 routine。
- 巡检是固定只读采集，也占用同一 guard，避免与写操作交叉读取不一致状态。
- 普通手动剧本/Agent 入口继续使用 `start_run` 的等待锁语义；ZAO-02 不把全局锁改成
  “所有入口忙都拒绝”。
- 一个 tick 应有处理上限（建议 schedules 32、routines 32，按 due 时间排序），未处理项
  留到下一 tick；不得让大量 overdue 项阻塞信号循环。

### 4.3 occurrence、revision 与抢占事务

`config_revision` 在 name/instruction/task_type/params/schedule/enabled 任一变化时 +1；
暂停、恢复、归档停用也递增。纯运行状态更新不递增。
`policy_revision` 在每次启用/重新启用或更新授权配置时 +1，并与 `policy_snapshot_json`
一起持久化，表示本次授权使用的 Bot 策略版本（active、三个 capabilities、三个 limits、
全局 Agent 上限、对应剧本定义摘要）。第一版不新增全局策略版本表。tick 必须重新读取当前
Bot/剧本策略，若与快照不一致则 skipped + `policy_changed`，不得静默升级权限。
`site_backup` 的策略快照还必须包含目标域名的 ZaoBot 管理身份；`db_dump` 包含 connection id、
engine 与数据库名。站点被删除/转为外部站、连接被删除或换绑时，后续 tick 必须 fail closed。

**抢占必须在一个 `TransactionBehavior::Immediate` 事务内完成以下动作**：

1. 读取 routine；验证 enabled、cron 可解析、`next_run_at=expected`、Bot 归属/active/上限；
2. 验证当前时区标识；若不同，重算并把 `next_run_at` 推进到未来（本次旧 occurrence 跳过）；
3. 计算严格晚于当前时间的 next；迟到 >600 秒也推进到未来；
4. 验证不存在同 `(routine_id, scheduled_at, execution_kind)` 回执；
5. 验证不存在该 routine 的 queued/running 回执；
6. 更新 `next_run_at`、`last_status`；本轮 tick 不刷新 `policy_snapshot_json`，也不递增
   `policy_revision`。策略变化只记录 skipped；必须由用户暂停后重新启用/确认授权才生成新快照；
7. 插入 queued 回执，包含配置/策略 revision 与名称快照；
8. 提交。只有提交成功者可以启动副作用。

伪 SQL（参数省略）：

```sql
UPDATE bot_routines
SET next_run_at = :next
WHERE id = :routine_id
  AND enabled = 1
  AND next_run_at = :expected
  AND config_revision = :expected_revision
  AND EXISTS (SELECT 1 FROM bot_profiles b
              WHERE b.id = bot_routines.bot_id AND b.archived = 0
                AND b.can_execute_low_risk = 1);

-- 仅当上一条 changes()==1 后，在同一事务内：
INSERT INTO bot_routine_runs
  (id,routine_id,bot_id,scheduled_at,task_type,config_revision,policy_revision,
   execution_status,execution_kind,delivery_status,routine_name,report_json,
   playbook_run_id,created_at,updated_at)
VALUES (...);
```

若目标数据库采用 WAL 且 core 连接允许多写事务，仍须以 IMMEDIATE 获取写锁；不要依赖
“先查再插”的非原子检查。抢占事务中的 Bot 验证至少包括 `archived=0` 与
`can_execute_low_risk=1`；更完整的 limits/剧本策略比较可在提交前用同一事务读快照完成，
比较失败则不推进/不插入。抢占成功后才 `try_lock_owned`；锁忙则把刚提交的 queued 回执
终结为 skipped（`started_at=NULL`、`finished_at=NULL`），不留下假 queued。
暂停/归档与抢占竞争时，以事务提交顺序为准；提交后暂停不撤销已发生的执行。

### 4.4 状态机

```text
(无) --抢占成功--> queued --开始采集/剧本--> running --> ok | failed
  |                    |
  |                    +-- 抢占后暂停/归档/策略变化 --> skipped（未开始）
  +-- 迟到/重叠/锁忙/策略拒绝 --> skipped

queued | running -- 下次 serve 恢复 --> interrupted
```

- queued 回执代表已抢占但尚未开始；running 代表采集或剧本已开始。
- 允许的应用层转换只有：
  `queued→running`、`queued→skipped`、`queued→interrupted`（重启恢复）、
  `running→ok`、`running→failed`、`running→interrupted`（重启恢复）。
  skipped/ok/failed/interrupted 都是终态，不允许反向转换；core 的状态更新 helper 必须用
  `WHERE id=? AND execution_status=?` 条件更新，影响 0 行时按冲突处理，不能无 WHERE 改写。
- skipped 不产生 playbook run；failed/ok 的备份任务必须关联 playbook run。
- 执行结果先提交，再更新 routine 的 last_*；delivery 独立保存。第一版始终为
  `not_requested`，不存在待发送队列，也不在结束时触发发送。
- 第一版无 cancelled 状态，也不提供运行中取消 API。
- 任何 catch/panic 都必须把回执终结为 failed 或 interrupted，不能永久 running。

### 4.5 重启、迟到与重叠

- 启动时在现有 `recover_orphan_runs` 附近增加 `recover_orphan_routine_runs`：
  queued → interrupted、running → interrupted；两者 error_code=`interrupted`，不续跑。
- 恢复 UPDATE 必须符合 v22 状态约束。queued 恢复时写
  `started_at=now`、`finished_at=now`；running 恢复保留原 started_at、写
  `finished_at=now`（若原 started_at 因异常晚于 now，则 finished_at 取两者较大值）。
  queued 的 started_at 只记录“未决回执被恢复的时间”，不表示副作用已经发生。
- 关联 playbook run 由既有 `recover_orphan_runs` 处理。先收尾 playbook runs，再收尾
  routine runs；任一步失败只告警，不改变不续跑原则。
- 迟到判断使用 `now - scheduled_at > 600`；等于 600 秒仍可执行。
- 停机期间错过多个周期只处理当前 `next_run_at` 指向的一个 occurrence；执行或跳过后
  推进到未来，不循环补跑所有历史周期。
- 同一 routine 有 active 回执则跳过新 occurrence；不同 routine 仍可依次抢占，但全局
  gate 忙时后来者 skipped。不得排队等前一个 routine。

## 5. 固定采集、参数映射与安全执行

### 5.1 host_inspect 固定内容

`params` 只接受可选 `sections` 字符串数组，取值仅限：
`host`、`resources`、`disks`、`failed_services`、`security`。省略/空数组 = 全选。
禁止 host、unit、path、command、script、url、limit 等额外键。

| section | 数据来源 | 有界输出 |
|---|---|---|
| host | `AppState.host.snapshot()` | hostname、timezone、os、kernel、arch、uptime、cpu_count、sampled_at；降级时字段 null + note |
| resources | 同一快照 | CPU 1 分钟负载、内存/swap 的 total/used/percent |
| disks | 同一快照 | 最多 32 个容量型挂载，name/mount/fs/total/available/used_percent；按 used_percent 降序 |
| failed_services | 提取/复用总览的失败 unit 只读工具路径 | 最多 50 个 `{unit,description}`，60 秒缓存；不可用时 null + `unavailable`，不伪造 0 |
| security | `routes_security::scan_cached` 的机器层 `SecurityReport` | scanned_at、按 severity 计数、最多 20 条 `{id,severity,title}`；**不含 evidence、detail、advice、facts、原始配置/端口/容器清单** |

统一报告外壳：

```json
{
  "schema_version": 1,
  "sampled_at": 1760000000,
  "partial": false,
  "notes": ["security cache is 42s old"],
  "sections": {
    "host": { "hostname": "frf", "timezone": "Asia/Shanghai" },
    "resources": { "cpu_percent": 3.4, "load": [0.1, 0.2, 0.3] },
    "disks": { "items": [], "truncated": false },
    "failed_services": { "count": 0, "units": [], "available": true },
    "security": { "counts": { "high": 0, "medium": 0, "low": 0, "info": 0 }, "items": [] }
  }
}
```

硬上限：序列化后 UTF-8 ≤16KiB；单项文本截断（hostname 255、description 256、title 160），
数组按上述数量封顶，`truncated=true`。截断在服务端完成，不靠前端隐藏。
单 section 失败只把该 section 标为 unavailable 并置 `partial=true`，整体可 ok；
全部失败才 failed。采集不调用 LLM、不发通知正文里的报告原文。

### 5.2 site_backup 固定映射

Bot routine 请求只允许：

```json
{ "task_type": "site_backup", "params": { "site": "example.com" }, "schedule": "0 3 * * *" }
```

服务端映射到内置剧本：

```json
{ "domain": "example.com", "site_root": "<cfg.data_dir>/nginx" }
```

- `site` 必须是当前 ZaoBot 站点清单中存在的域名，且 `created_by_zaobot=true`；否则启用/
  执行拒绝 `site_not_managed`。不能传 `site_root`、`backup_dir` 或任意路径。
- `backup_dir` 由 `site_backup` 动作自身按现有固定规则生成；不读取 routine 参数。
- 执行前确认内置剧本仍是 allowlist 中预期动作、无 sensitive/reauth/danger；否则跳过并
  `policy_changed`，不能因为 id 相同就信任。
- 脚本/域名参数不得包含 `/`、`\\`、NUL、控制字符、shell 元字符；使用现有域名校验器，
  不自己写宽松正则。

### 5.3 db_dump 固定映射与 `{timestamp}` 规则

Bot routine 请求只允许：

```json
{
  "task_type": "db_dump",
  "params": { "connection": "app:pg1", "database": "shop" },
  "schedule": "0 4 * * *"
}
```

服务端映射：

- `connection` 省略或 `"local"` → `connection=local`、`engine=mysql`；
- 否则必须是当前用户可见的 `db_connections.id`，用其 `engine` 推导 mysql/postgres；
  禁止传 `app:<instance>` 等来源别名、host、port、username、password、socket、DSN；
- `database` 必须是合法数据库标识（mysql 1..64，postgres 1..63；字母/数字/下划线，
  允许 `$` 仅按现有动作校验器接受），不得包含路径或 secret 形状；
- `dump_file` **由服务端生成**：
  `<database>-YYYYMMDD-HHMMSS.sql`（MySQL）或 `.dump`（PostgreSQL）。
  时间戳使用现有 `zaobot_playbook::time::fmt_stamp(now)`（UTC，秒级）；
- 不接受客户端 `dump_file`，因此 Bot 配置中**不存在可保存的 `{timestamp}` 模板字段**。
  现有 ADR-042 对 playbook schedules 的“必须含 `{timestamp}`”规则保持不变；
  新 Bot 路径用服务端生成达到同一“每次新文件名”目的，不把模板能力开放给 Bot。

执行侧防御：

1. 重新解析白名单参数、解析 connection 并推导 engine；
2. 服务端生成 dump_file，校验 basename、长度 ≤255、允许字符集合、正确后缀；
3. 调用现有 `prepare_scheduled_params` 前先确认生成值符合其规则；该函数对 Bot 生成值
   不应承担信任边界，不得把原始 routine params 直接交给它；
4. 进入 Engine 后 `backup_dir` 仍被 server 注入值覆盖为 `<data_dir>/backups/db`；
5. 动作再次校验文件名，最终路径为 `<root>/<engine>/<file>`。

历史/篡改数据若含 `dump_file`、`{timestamp}`、任意路径或未知键：执行侧拒绝并停用该 routine，
记 skipped + `invalid_params`，不尝试“修正后执行”。

### 5.4 Bot 执行上限与策略求交

每个 routine 启用时、每次 tick 启动前都验证：

```text
Bot.active
AND bot.can_execute_low_risk = true
AND task_type in allowlist
AND 参数白名单/固定映射通过
AND 对应剧本非 sensitive / secret / danger / requires_reauth / confirm_only
AND 剧本动作仍在预期 allowlist
```

- `host_inspect` 也需要 `can_execute_low_risk=true`：第一版把“可无人值守运行”作为统一的
  管理员显式开关，避免默认 Bot 仅因能读就自动产生后台任务。
- `execute_dangerous=true`、对话 `bypass`、客户端字段都不能绕过上述条件。
- `max_steps/max_history_messages/max_tool_result_chars` 是 Agent 对话上限，不是备份步骤数、
  数据库大小或报告大小上限；不得假装用它们限制 routine。巡检报告用 §5.1 固定上限，
  备份沿用动作超时（site 600s、db_dump 3600s）。
- Bot 归档时事务内停用 routines；恢复归档保持 disabled。删除 Bot 按 §3.4 fail closed。
- API 创建/更新/手动执行与 tick 都调用同一校验器；校验器不读取 instruction/plan 作为权限。

### 5.5 审计、脱敏与通知

启用、暂停、配置变更、删除、手动执行、tick 抢占、跳过、开始、结束都写审计。detail 只含
Bot id、routine id、task_type、revision、状态和稳定 error_code；不写 params 原文、报告正文、
连接密码、webhook URL、完整路径或 secret。现有 `playbook_run` 审计继续由剧本引擎写，
Bot 审计通过 run id 关联，不复制报告。

通知与执行分离：

- 执行终结先落 `execution_status`，再独立更新 `delivery_status`；
- 通知正文只含 Bot 名、routine 名、结果状态、opaque run id；不含报告、参数、数据库名、
  路径、URL、secret；
- 现有 `Notifier` 需要 `AlertRuleRow` 且 payload 是 alert 形状，不能原样复用为 Bot 通知；
- 当前 `alert_rules` 没有 Bot/routine 归属，也没有明确的用户归属字段。**第一版不自动发送
  任何 routine 通知**：所有回执默认且最终保持 `delivery_status=not_requested`，不得选择
  面板第一条规则、不得借用其它 Bot 或告警的渠道、不得静默外发任务名/状态；
- `pending/sent/failed` 状态枚举与独立字段保留为扩展点，但 ZAO-02 不提供绑定配置、不遍历
  规则、不调用 Notifier、不新增通知 API/UI。未来只有显式绑定到该 Bot/routine 的通知配置
  才可触发发送；绑定配置需独立的归属与授权设计；
- 若未来增加发送，必须保持发送失败只改 delivery、不重跑任务、不改 execution，并继续
  复用 webhook 的超时/一次重试和 URL 脱敏；本版不创建规则、不写假 `alert_events`。

## 6. HTTP API 契约

所有端点沿用现有浏览器会话认证。另一个用户的 Bot/routine/run 一律 404。
列表 `{ "items": [...] }`，单资源 `{ "item": ... }`，错误沿用
`{ "error": "...", "hint"?: "...", "code"?: "..." }`。

### 6.1 Routine JSON

```json
{
  "id": "br_…",
  "bot_id": "bot_default_1",
  "name": "每日巡检",
  "instruction": "关注磁盘与失败服务。",
  "task_type": "host_inspect",
  "params": { "sections": ["host", "disks", "failed_services", "security"] },
  "schedule": "0 9 * * *",
  "enabled": false,
  "execution_supported": true,
  "effective_enabled": false,
  "blocked_reason": "disabled",
  "next_run_at": null,
  "last_run_at": null,
  "last_status": null,
  "config_revision": 1,
  "schedule_timezone": null,
  "created_at": 1760000000,
  "updated_at": 1760000000
}
```

- `enabled` 是用户意图；`effective_enabled = enabled && Bot.active && 上限/配置有效`。
- `blocked_reason`：null/`disabled`/`bot_archived`/`capability_denied`/`invalid_schedule`/
  `invalid_params`/`policy_changed`。前端不得把 enabled=true 但 effective=false 显示成正在运行。
- `next_run_at` 为 null 表示未启用/无有效下一次时间，不使用 `i64::MAX` 暴露给前端。
- `params` 始终返回服务端规范化后的对象；未知/坏 JSON 的历史行返回 `{}` 并 blocked。

### 6.2 端点

| 方法 | 路径 | 行为 |
|---|---|---|
| GET | `/api/bots/{id}/routines` | 列出该 Bot 的定义与运行摘要；归档 Bot 可读 |
| POST | `/api/bots/{id}/routines` | 创建；默认 enabled=false；有效启用返回 201 |
| GET | `/api/bots/{id}/routines/{routine_id}` | 单条详情（ZAO-02 新增） |
| PATCH | `/api/bots/{id}/routines/{routine_id}` | 三态部分更新 |
| DELETE | `/api/bots/{id}/routines/{routine_id}` | 删除定义，回执保留；返回 `{ok:true}` |
| GET | `/api/bots/{id}/routines/{routine_id}/runs?limit=20&cursor=<opaque>` | 回执游标分页，按 `scheduled_at DESC,id DESC`；limit 1..100 |
| POST | `/api/bots/{id}/routines/{routine_id}/run` | 手动执行一次已保存配置；不等同于 run-now 改 schedule |

手动执行请求体为空对象 `{}`，不接受 params、password、confirm、dry_run 或任意输入。
手动执行也检查 Bot active、上限和策略；返回 202：

```json
{ "item": { "id": "brr_…", "execution_status": "queued", "execution_kind": "manual" } }
```

`execution_kind=manual` 的 occurrence 使用 `scheduled_at=请求时的 Unix 秒` 作为墙钟时间，
独立 id/去重键，不修改 `next_run_at`。同一 routine 已有 active 回执时返回 409
`routine_active`；同一 routine 在同一秒重复手动调用会命中唯一键，返回 409 `routine_active`，
不能重复触发。tick 仍可独立抢占下一个 scheduled occurrence，但全局 gate 忙时会 skipped，
不能并发执行。需要再次执行时等待当前回执终结并在下一秒重新调用。

### 6.3 POST/PATCH 请求与三态规则

```json
{
  "name": "每日巡检",
  "instruction": "检查站点、磁盘与安全告警。",
  "task_type": "host_inspect",
  "params": { "sections": ["host", "disks"] },
  "schedule": "0 9 * * *",
  "enabled": false
}
```

约束：

- name 必填 1..120；instruction 0..4000；schedule 启用时必填且 <=128；
- task_type 仅三种；params 必须为对象，严格按 task_type 白名单；
- POST 省略 enabled → false；PATCH 省略任何顶层字段 → 保留；
- PATCH `schedule:null` → 清空 schedule 并强制 enabled=false；
- PATCH `params:null`、`name:null`、`task_type:null`、`enabled:null` → 400 `invalid_routine`；
- PATCH `params:{}` → 替换为空参数（host_inspect 全选；备份任务会因缺必需参数拒绝）；
- 切换 task_type 时不允许沿用旧 params；请求必须同时提供完整新 params，否则 400；
- 只改 name/instruction 也递增 config_revision，但不改变已排队/运行回执的快照；
- 更新执行语义字段时先暂停/失效旧调度，再校验新配置；校验失败不部分写入；
- 修改 active routine 的定义返回 409 `routine_active`，要求先暂停；避免运行中配置与
  `config_revision` 竞争。暂停操作本身不受此限制；
- 仅 `{enabled:false}` 可在 active 时成功，语义是“暂停后续运行”，不取消正在执行的备份；
- 删除 routine 在有 active 回执时返回 409 `routine_active`；暂停并等待回执终结后才能删除。
- **暂停后的配置修订**：enabled=false 时允许修改并递增 config_revision，同时保留
  enabled=false；保存成功不自动恢复运行。只有下一次显式启用才重算 next_run_at。
- 启用时重新计算 `next_run_at`、`schedule_timezone`、policy snapshot；禁用清空 next_run_at；
- 不提供 `plan` 输入，不提供 run-now 的任意参数覆盖。

### 6.4 回执 JSON

```json
{
  "id": "brr_…",
  "routine_id": "br_…",
  "routine_name": "每日巡检",
  "bot_id": "bot_default_1",
  "task_type": "host_inspect",
  "scheduled_at": 1760000000,
  "started_at": 1760000001,
  "finished_at": 1760000003,
  "execution_status": "ok",
  "execution_kind": "schedule",
  "delivery_status": "not_requested",
  "config_revision": 2,
  "policy_revision": 1,
  "error_code": null,
  "report": { "schema_version": 1, "partial": false, "sections": {} },
  "playbook_run_id": null,
  "created_at": 1760000000,
  "updated_at": 1760000003
}
```

`routine_name` 为回执创建时持久化的快照，删除定义后仍可显示。报告必须是 JSON 对象/数组且
≤16KiB；API 不返回原始 SQL、文件内容、连接信息、secret。`playbook_run_id` 仅 opaque id，
详细报告仍去现有 run 详情页查看。

### 6.5 错误码

| HTTP | code | 场景 |
|---:|---|---|
| 400 | `invalid_routine` | 名称、cron、task_type（含非 allowlist）、参数形状/白名单/secret 非法 |
| 400 | `invalid_bot` / `permission_denied` | Bot 信息非法 / 低风险执行上限不足 |
| 404 | `not_found` | Bot/routine/run 不存在或不属于当前用户 |
| 409 | `bot_archived` | 归档 Bot 不能创建/启用/修改/手动执行 |
| 409 | `routine_active` | 有 active 回执，不能修改执行配置或再手动执行 |
| 409 | `routine_busy` | 并发暂停/删除与抢占竞争，请重试 |
| 409 | `bot_has_sessions` | Bot 仍有会话/运行/提案/例行回执，不能删除 |
| 409 | `routine_not_managed` | 备份目标不是 ZaoBot 管理的站点/连接 |
| 409 | `routine_policy_changed` | 启用后 Bot 上限或剧本策略收紧 |

后端 `ApiError::Coded` 已存在，继续使用；不得只靠中文 error 字符串。所有拒绝都不回显
原始 secret/命令/路径。

## 7. 前端设计（Bot 工作区内）

### 7.1 位置与 dormant 兼容

- 在 Agent 页面新增“例行任务”tab；不新增顶层自动化导航，不修改现有 Bot/记忆/对话 tab。
- 只有当前 Bot 的 tab 激活且组件可见时才请求 routines；切换 Bot 取消旧请求/忽略旧响应。
- dormant 页面（未打开、隐藏 tab、Bot 未选择）不轮询。激活后默认手动刷新；若提供轮询，
  仅 30 秒且页面隐藏/路由离开即停止。
- 归档 Bot 显示只读历史与“已归档，例行任务已停用”；恢复归档后仍显示 disabled。
- ZAO-01 旧响应没有 `execution_supported` 或为 false 时显示“尚未支持自动执行”，禁用启用/
  手动执行，不影响查看/编辑 dormant 定义。

### 7.2 列表与表单

列表展示：名称、task_type 中文名、schedule/本地时区、enabled/effective 状态、下次运行、
最近结果、投递状态、blocked_reason。操作：新建、编辑、启用、暂停、删除、手动执行、历史。

表单：

- 名称、说明、任务类型、cron、参数分区；
- host_inspect 用 sections 复选，不出现路径/命令输入；
- site_backup 用站点选择器（已有 ZaoBot 站点），显示“仅备份配置与引用片段，不含站点文件”；
- db_dump 用数据库连接选择器 + 数据库名，不出现 dump_file、host、密码、SQL；
- 启用前确认文案明确：“将按计划自动执行【类型】，写入固定备份目录/仅只读采集；
  不会调用模型，不会执行命令；失败不自动重试，停机不补跑”；
- enabled=true 但 blocked 时展示阻塞原因和去 Bot 设置/站点页的链接，不伪造“已启用”。

### 7.3 历史与错误

- 历史按 scheduled_at 倒序分页，显示状态、时间信息、error_code、投递状态；
- started_at/finished_at 仅在值非空时展示；queued/skipped 两者均为 NULL，running 只有
  started_at、finished_at 为 NULL。skipped 的“记录时间”用 updated_at（无则 created_at），
  不能把 NULL finished_at 格式化成 1970 年或伪造结束时间；
- 点击备份 run 可跳转现有 `playbook_run_id` 详情；巡检报告用有界摘要/折叠展示；
- skipped/failed/interrupted 显示稳定中文映射，不直接渲染后端原始 error；
- 暂停/删除有确认；删除提示“定义删除后历史回执仍保留”；
- 所有 mutation 后刷新当前 Bot 列表与历史，不更新其他 Bot 的缓存；
- 前端启用/暂停只发送 `{enabled:true/false}`，验证 PATCH omitted/null 语义。

## 8. 精确允许修改文件清单

ZAO-01 正在另一子智能体修改。**本任务开始前先确认其合并状态；不得覆盖或回退其改动。**
以下为实施允许范围，新增文件仅限明确列出的测试/组件；改公共行为必须补测试。
`crates/server/src/routes_playbook.rs` 默认不在修改范围；若现有 helper 可见性确实阻塞实施，
先在实施记录中提出，由主控决定是否允许 `pub(crate)` 最小调整。

### 后端/core

| 文件 | 允许改动 |
|---|---|
| `crates/core/src/db.rs` | v22 迁移、`BotRoutineRow`/`BotRoutineRunRow`、CRUD、due/claim/finish/recover/prune、删除 Bot 检查、测试 |
| `crates/core/src/model.rs` | 仅在确需共享 DTO/常量时新增 routine run 结构；不得改现有 RunRecord 语义 |
| `crates/server/src/scheduler.rs` | tick 串联 routines、due 处理、调用固定执行器、测试；保留 `spawn` 未调用。启动恢复由 CLI 调用 core，scheduler 不另起恢复线程 |
| `crates/server/src/routes_bots.rs` | routine 三态 API、runs/manual 路由处理、统一校验器、测试 |
| `crates/server/src/routes_playbook.rs` | ZAO-02 **不修改**；通过现有 `start_run_with_gate`/`await_done` 复用。若其内部可见性不够，先在实施记录中说明阻塞，再由主控决定是否做 `pub(crate)` 级最小调整，不自行扩大范围 |
| `crates/server/src/routes_overview.rs` | 提取失败 unit 只读采集 helper 供巡检复用；不改变 API 输出 |
| `crates/server/src/routes_security.rs` | 提取/暴露有界机器层安全摘要 helper；不返回 evidence/facts 给 routine |
| `crates/server/src/state.rs` | 注入/暴露必要只读依赖；保持 run_gate/notifier 单例 |
| `crates/server/src/lib.rs` | 注册新增 routine 路由 |
| `crates/server/src/main.rs`（若实际存在） | 仅在 serve 组装处需要注册 routine 依赖时允许；否则不修改 |
| 新增 `crates/server/src/bot_routines.rs` | 校验、固定映射、执行器、报告构造；由 routes/scheduler 调用，避免继续扩大 `routes_bots.rs`。不包含通知发送适配 |
| `crates/cli/src/main.rs` | 启动恢复 routine runs 的一行调用/日志；不得新增 interval |

对应测试可放在 `bot_routines.rs` 的 `#[cfg(test)]` 或
`crates/server/tests/bot_routines.rs`。

### 前端

| 文件 | 允许改动 |
|---|---|
| `web-next/src/lib/agent/bots.ts` | routine 类型、runs/manual API、错误映射、 dormant 兼容 |
| `web-next/src/lib/agent/bots.test.ts` | API/类型/错误测试 |
| `web-next/src/pages/agent/index.tsx` | 增加 routine tab 与激活条件 |
| `web-next/src/components/agent/bot-manager.tsx` | 仅更新 dormant/归档提示，不扩大本次范围 |
| `web-next/src/test/bot-fixtures.ts` | 新响应 fixture |
| 新增 `web-next/src/components/agent/bot-routines.tsx` | 列表、表单、历史、启用/暂停/手动执行 |
| 新增 `web-next/src/components/agent/bot-routines.test.tsx` | 组件与 dormant 不请求测试 |

### 文档

- `docs/tasks/ZAO-02-Bot例行任务.md`（本文件）
- `docs/ADR-061-Bot例行任务确定性执行.md`（仅记录已采纳实现细节/事实差异）

### 明确不允许

- 不改 `crates/playbook/playbooks/*.yaml` 来“适配”Bot；剧本策略变化应独立评审。
- 不改 `scripts/zaobot-jobs.*`、`scripts/install.sh`、`scripts/release.py`：timer 已存在且固定。
- 不改 Agent 对话工具权限、MCP、playbook schedules API、数据库连接/密码库实现。
- 不新增 shell/SQL/脚本执行 API，不新增顶层自动化页面，不改认证/会话模型。
- 不改 ZAO-01 的 Bot 创建/记忆/会话归属语义，除非为编译或既有冲突所必需且单独说明。

## 9. 逐步实施顺序

1. **冻结接口**：确认 ZAO-01 已合并，重读事实表；若 schema/API 已变化，先更新本任务书。
2. **v22 与 core**：实现增量列、runs 表、row mapping、CRUD/due/claim/finish/recover/prune；
   先写迁移与并发单元测试，不接 HTTP。
3. **统一策略校验器**：task allowlist、固定参数、站点/连接归属、Bot active/低风险上限、
   剧本敏感/再认证/动作检查；API 与 tick 共用。
4. **固定采集**：实现 host_inspect 有界 DTO，提取失败 unit/security helper；全部用 MockRunner。
5. **调度事务**：实现 due/claim/overlap/late/timezone 逻辑，先只做 skipped 路径；
   证明并发/重启不重复，再接真实执行。
6. **执行器**：巡检直接采集；备份/导出映射固定参数后调用 `start_run_with_gate`；
   回执与 playbook run 关联，失败/异常收尾。
7. **API**：routine JSON、三态 PATCH、runs 分页、手动执行、错误码；创建/更新/删除与
   归档/删除 Bot 的事务竞争测试。
8. **通知扩展点**：第一版不发送 routine 通知，不回填 delivery 状态；只保留字段/枚举。
   不修改 `webhook.rs`、不调用 Notifier、不增加通知 API/UI。
9. **前端**：类型/API → routine tab/列表/表单 → 历史/错误/dormant 兼容 → 组件测试。
10. **聚焦回归**：FRF 上按 §10 运行；通过后再做局部 clippy/fmt-check，不做无关全量发布检查。
11. **自审**：核对允许文件清单、安全负测、ADR 事实差异；不部署、不改生产 timer。

## 10. 聚焦测试命令（全部在 FRF，通过 scripts/devbox.py）

以下命令是实施后的执行清单，**本任务书编写阶段不运行**。在 Windows 工作区根目录执行：

```bash
python scripts/devbox.py test -p zaobot-core --filter bot_routine
python scripts/devbox.py test -p zaobot-server --filter bot_routine
python scripts/devbox.py test -p zaobot-server --filter scheduler
python scripts/devbox.py test -p zaobot-server --filter schedule
python scripts/devbox.py test -p zaobot-server --filter routes_bots
python scripts/devbox.py test -p zaobot-core --filter migrated_version_equals_latest_constant
python scripts/devbox.py clippy -p zaobot-core -p zaobot-server
python scripts/devbox.py fmt-check
```

前端在 FRF 的 `/app/github/ZaoBot/web-next` 执行现有工具链（不要另造脚本）：

```bash
npm test -- --run src/lib/agent/bots.test.ts src/components/agent/bot-routines.test.tsx
```

- 若当前 `devbox.py` 没有前端子命令，按仓库既有远端执行方式在 FRF 运行 npm；不得在
  Windows 本机跑构建。小改动不运行 `devbox.py check` 全量、不部署。
- 迁移测试不得依赖真实 timer、systemd 或本机 shell；用内存/临时 SQLite 与注入时钟。
- 真实 timer/SIGUSR1 投递只有在既有 FRF systemd 测试环境允许时才做手工验证，且不属于
  本任务的自动化验收门槛；不得部署生产。

## 11. 验收负测（必须覆盖）

### 数据库/并发

- [ ] v21 空库与含 dormant routine 的库升级到 v22；旧定义 id/内容保留且 enabled=0；
- [ ] 回退 user_version 的重复迁移不因列已存在失败；
- [ ] 两个并发 claim 同 occurrence：只有一个回执、一个 next 推进、一次副作用；
- [ ] 重复信号/重复 tick 不重复；暂停/归档与 claim 竞争结果可解释；
- [ ] routine 删除后回执可查（直接 core 验证）、Bot 删除被 409 拒绝；
- [ ] prune 不删 queued/running；ok/failed/interrupted 按 finished_at 清理，skipped 按
  updated_at 清理；删定义后的旧回执也可按保留期清理；
- [ ] 重启 queued/running 都 interrupted：queued 恢复时 started_at 补为恢复时间，running
  保留原 started_at，两者 finished_at >= started_at；不自动续跑，关联 playbook run 同样收尾。
- [ ] 状态约束负测：queued/skipped 的 started_at 与 finished_at 都必须为 NULL；running 必须有
  started_at 且 finished_at 为 NULL；ok/failed/interrupted 缺任一时间或 finished_at <
  started_at，都必须被数据库拒绝。
- [ ] 状态转换负测：queued → running 时 finished_at 仍 NULL；running → ok/failed 时两者
  非空且 finished_at>=started_at；终态不能回退/重复改写，非法 WHERE 更新影响 0 行。
- [ ] 重启恢复负测：queued 恢复为 interrupted 时 started_at=finished_at=恢复时间；
  running 保留 started_at 且 finished_at 不早于 started_at；不触发任何任务续跑。

### 调度语义

- [ ] 599 秒迟到可执行，601 秒 skipped；600 秒边界正确；
- [ ] active routine overlap skipped，不排队；不同 routine 全局 gate 忙也 skipped；
- [ ] 停机跨多个周期只处理当前 occurrence，不补跑全部；
- [ ] 失败不自动重试，下个周期仍可执行；
- [ ] 时区标识变化重算 next，不使用旧绝对时间；启用/更新/暂停恢复也从当前时间重新计算；
- [ ] schedules 与 routines 同 tick 串行，`scheduler::spawn` 仍无调用。

### 安全/参数

- [ ] 非 allowlist task 在 POST/PATCH/manual/tick 都返回 400 `invalid_routine` 并拒绝；
- [ ] `site_backup` 传 site_root/backup_dir/任意路径被拒；外部站/非 ZaoBot 站被拒；
- [ ] `db_dump` 传 dump_file/主机/密码/DSN/路径/未知键被拒；
- [ ] 服务端生成的 dump_file 符合 `<database>-<stamp>.<ext>`、basename、字符/长度/后缀；
- [ ] 历史 `{timestamp}` 缺模板/路径穿越参数在 Bot 执行侧被拒并停用；
- [ ] Bot archived 或 `can_execute_low_risk=false` 不能启用/执行；execute_dangerous 不能绕过；
- [ ] Bot 上限/剧本策略在启用后变化：tick skipped + policy_changed，不自动刷新授权；
- [ ] 站点被删除/转为外部站、连接删除/换绑后：备份 routine 拒绝执行；
- [ ] 敏感/再认证/danger/confirm_only 剧本或动作变更在执行前 fail closed；
- [ ] instruction/plan 中含“运行命令/读取 secret”不改变执行，也不进入报告/通知；
- [ ] 报告/审计/回执/通知搜不到 secret、密码、webhook URL、原始连接信息；
- [ ] host_inspect 输出 ≤16KiB，数组/文本截断，section 失败 partial，全部失败 failed。

### API/UI

- [ ] PATCH omitted 保留、schedule:null 清空并禁用、其它 null 400；
- [ ] enabled=true + 无 schedule/无效 cron/缺参数返回稳定错误；
- [ ] 跨用户 Bot/routine/run 都 404；跨 Bot routine id 不泄露；playbook 详情只经 Bot 维度访问；
- [ ] active 时修改执行配置 409；仅暂停可成功；暂停后等待回执终结才能删除；
- [ ] 暂停后修改配置保持 disabled，保存成功不自动启用；
- [ ] 手动执行不修改 next_run_at，同一 routine 同一秒重复手动调用只产生一个回执；
- [ ] 全部执行结果（ok/failed/skipped/interrupted）保持 delivery=not_requested；
- [ ] 即使面板存在其它 Bot/告警可用的 webhook 规则，routine 执行也不得读取规则、
  调用 Notifier、产生外发请求、创建假 alert 或修改 delivery；
- [ ] 前端历史对 queued/skipped 不展示开始/结束时间，running 只展示 started_at；
  skipped 的记录时间使用 updated_at（回退 created_at），不读取/格式化 NULL finished_at；
- [ ] 前端启用/暂停/历史/错误/归档只读正确；
- [ ] dormant/隐藏 tab/未选 Bot 不发 routine 请求；旧 execution_supported=false 兼容；
- [ ] 宽屏列表不换行溢出，窄屏操作可换行，不靠 JS 计算布局。

## 12. 未决问题与安全风险（实施时不得静默假定）

1. **ZAO-01 合并状态**：本任务书基于编写时代码；若其 v21 schema、API 或前端已变化，先重读并
   更新事实表，不能把 v22 建立在过期字段上。
2. **通知归属尚未建立**：现有 Notifier 是 alert 专用，`alert_rules` 没有 Bot/routine 归属，
   也没有明确的用户归属字段。第一版因此不自动发送、不借用全局规则，所有回执保持
   `delivery_status=not_requested`。未来只有显式绑定到 Bot/routine 的通知配置才可发送；
   绑定与授权需独立设计，不能伪造 AlertRule/alert_events 或偷加 user_id。
3. **审计保留 vs 删除 Bot**：有例行回执的 Bot 将长期不可删除。当前决策是 fail closed；
   若产品要求删除，需另立匿名化/保留策略 ADR，不在 ZAO-02 开清除口子。
4. **执行中暂停的边界**：暂停/归档只阻止新 occurrence，不取消已经启动的执行；正在运行的
   备份仍会完成并写产物。UI 必须明确“暂停后续运行”，不能暗示正在执行的任务已停止。
5. **多进程**：SQL claim 防重复 occurrence，run_gate 只防单进程并发；现有 DataDirLock 限制
   同数据目录单 serve。未验证多副本，不宣称跨进程 exactly-once。
6. **崩溃窗口**：抢占提交后、副作用前崩溃会留下 interrupted；副作用完成但回执未落库时
   重启无法知道结果。不得自动重跑，必须人工检查。
7. **schedule_timezone 识别**：需实现稳定的宿主时区标识（优先 `/etc/localtime` 规范化信息或
   现有 timezone 配置）；仅比较当前 UTC offset 无法识别同名时区规则变化，需在 core/server
   选择可测试的标识来源并记录局限。
8. **现有 playbook schedules 的时区缺口**：ADR-042 承诺时区变化重算，但当前 schedules 无该
   字段。ZAO-02 只保证 Bot routines，不擅自扩大为 schedules 迁移。
9. **备份保留/磁盘耗尽**：沿用现有每站/每库 10 份保留，但大型数据库仍可能耗尽磁盘；
   第一版不新增容量配额，需在启用文案提示固定目录与保留策略。
10. **安全扫描缓存**：巡检可能使用最长 60 秒旧数据，也可触发一次后台刷新；报告必须标
    scanned_at，不得把缓存当作实时保证。
11. **真实 timer 未实测**：ADR-042 记录真实 SIGUSR1 投递未验证；ZAO-02 不部署生产，
    本地/FRF 只做代码与单元/集成验收，不能宣称生产已验证。
12. **通知是保留扩展点，不是已实现能力**：delivery 字段/枚举不构成发送授权；在显式归属
    配置存在前，任何自动外发都是越界。
