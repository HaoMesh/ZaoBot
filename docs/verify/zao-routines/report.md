# Bot 例行任务（ZAO-02）验收记录

- 日期：2026-12-11
- 范围：ADR-061 / ZAO-02；v27 迁移、`bot_routine_runs` 回执、固定 timer 抢占、`host_inspect` / `site_backup` / `db_dump`、API 与 Agent 例行任务页。
- 结论：**后端聚焦门禁、前端 FRF tsc/59 项测试/标准构建、独立审查 9 项修复与修复后真实 release 二进制 E2E 全部通过。**

## 后端

改动文件：

- `crates/core/src/db.rs`：v27 迁移（`bot_routines` 六个运行态列、`bot_routine_runs` 表与索引、旧行 dormant 化、回退幂等）；`BotRoutineRow`/`BotRoutineRunRow`；due/claim/skip/manual/start/finish/recover/prune；删除 Bot 回执检查、routine 删除保留回执；core 9 条测试。
- `crates/server/src/bot_routines.rs`（新）：统一校验器、policy snapshot/比较（副作用前复检）、固定参数映射、`host_inspect` 有界只读采集、备份/导出执行、`tick_due`、DTO、23 条测试。
- `crates/server/src/routes_bots.rs`：routine CRUD/detail、runs 游标分页、manual 202；三态 PATCH/active 语义/错误码/负测。
- `crates/server/src/scheduler.rs`：schedules 后 routines，schedules 为空也执行；每类上限 32；测试。
- `crates/server/src/lib.rs`：注册模块与路由。
- `crates/server/src/maintenance.rs`：按 `runs.retention_days` 清理终态回执。
- `crates/server/src/routes_overview.rs`：失败 unit 只读 helper 提为 `pub(crate)`，输出不变。
- `crates/cli/src/main.rs`：启动时 queued/running → interrupted，不续跑。

API：

```
GET/POST /api/bots/{id}/routines
GET/PATCH/DELETE /api/bots/{id}/routines/{routine_id}
GET  /api/bots/{id}/routines/{routine_id}/runs?limit=20&cursor=
POST /api/bots/{id}/routines/{routine_id}/run   -> 202
```

runs 返回 `{"items":[...], "next_cursor": "<opaque>|null"}`；routine JSON 含 `execution_supported=true`、`effective_enabled`、`blocked_reason`、`next_run_at/last_run_at/last_status/config_revision/schedule_timezone`。错误码：`invalid_routine`/`permission_denied`、`bot_archived`、`routine_active`、`routine_busy`、`routine_not_managed`、`routine_policy_changed`。

测试原文（FRF，退出码均为 0）：

```
panel-core --filter bot_routine          9 passed
panel-server --filter bot_routine       33 passed
panel-server --filter scheduler        17 passed
panel-server --filter schedule         44 passed
panel-server --filter routes_bots      23 passed
panel-core --filter migrated_version_equals_latest_constant  1 passed
fmt-check 通过 2.9s
clippy --all-targets -p panel-core -p panel-server -p panel-cli -D warnings 通过 29.4s
```

覆盖：v26→v27 升级/旧行停用/回退幂等、并发 claim 只一次、状态约束/终态不可回写、重启 interrupted、599/600/601 迟到、overlap、gate busy、时区变化、策略收紧（含副作用前复检）、参数篡改、archived/低风险拒绝、报告 ≤16KiB、审计无 params/路径、跨用户 404、active 只允许暂停、手动同秒去重且不改 next、备份/导出关联 playbook run、delivery 恒 `not_requested`。

## 前端

改动：

- `web-next/src/lib/agent/bots.ts` + `bots.test.ts`：Routine 运行态字段、runs 游标、manual API、错误码/状态映射、旧 dormant 兼容。
- `web-next/src/components/agent/bot-routines.tsx` + 测试（新）：列表、表单、启用/暂停、删除、手动执行、历史、报告折叠、站点/连接选择、归档只读、dormant 禁用、30s 可见轮询。
- `web-next/src/pages/agent/index.tsx` + `agent.test.tsx`：新增「例行任务」tab；隐藏/未激活不请求；窄屏页签滚动。
- `web-next/src/test/bot-fixtures.ts`：routine/runs 夹具。
- `web-next/src/components/agent/bot-manager.tsx`：归档/例行任务提示。

门禁（FRF，退出码均为 0）：

```
npx tsc --noEmit                         通过（28.564s）
vitest（bots/bot-routines/agent/bot-memory） 4 files / 59 tests passed（5.552s）
npm run build                            通过（vite built in 13.71s，43.266s）
产物 139 文件本地/远端 sha1 一致（7,803,263 B，聚合 sha1 a4e435a6…）
index.html sha1 52c213f9c5676b601e8b3a8a859fd49987230f64
```

- 测试明细：bots 8、bot-routines 16、agent 28、bot-memory 7，共 59。
- Node v20.19.2 下 vitest undici/forks worker 无法启动；使用 /tmp 官方 Node v22.22.2（sha256 校验）跑门禁，未改系统 Node。
- 产物含「Docker 托管连接暂不支持例行导出」「时区已变化，本次跳过」；Vite 仅既有大 chunk 提示。
- API 契约核对无差异：`next_cursor`、`execution_supported=true`、effective/blocked/active、runs/manual 形状、timezone_changed 均一致。

## 独立审查与修复

独立只读审查未发现跨用户/跨 Bot 越权、未授权执行或 secret 外发的高危漏洞；发现 9 项真实缺陷，均已按严重度处理（第 8 项为有意设计并已记录）：

1. tick 陈旧时钟：前序 schedule 耗时后，后续 routine 仍用 tick 起点时间判断迟到/next；已改为 `tick_due` 入口与 claim 前重新取时钟，并用新鲜值重算迟到/next/claim；新增 601s 前序与 claim 前时钟跳变测试。
2. db_dump 连接原地换绑：快照 target 增加非密连接指纹 `host/port/socket/username/origin/app_instance`；同 id 同 engine 改 host 会 `policy_changed`，仅轮换口令不失效；已补测试。
3. 历史 params 回显：`routine_view` 复用 `validate_params`，成功返回规范化 params，未知键/secret/坏 JSON 返回 `{}`；详情与列表均不回显；已补 view/API 测试。
4. 失效目标无法暂停/改名：纯 `{enabled:false}` 直接 pause，不校验站点/连接；仅改 name/instruction 且不启用、不改执行字段时跳过目标校验并保留 next/时区/快照；启用或改 task_type/params/schedule 仍完整校验；已补测试。
5. Docker 托管连接：任务书禁止 `app:<instance>` 来源别名；后端继续拒绝，前端过滤 Docker 连接并提示“暂不支持例行导出”，不再出现可选但保存必失败。
6. active 判定被 skipped 覆盖：routine JSON 新增权威 `active`（存在 queued/running 回执）；skip 两分支更新 `last_run_at`；前端优先用 `active` 禁用编辑/删除/手动执行；已补后端 overlap+active 与前端 active+skipped 测试。
7. degraded 主机采样：disks 改为 `available:false/items:null` + `partial=true`，不再用空数组冒充正常；已补测试。
8. manual 授权快照：保留“用户在场、按当前策略执行”，不比较启用快照（archived/低风险/剧本安全仍硬限制）；已在代码/测试/记录中明确，而非静默例外。
9. 审计关联：运行类审计 detail 追加 opaque `run=<brr id>` 与 `playbook_run=<r id|->`，仍不含参数/路径；已补断言。

## 真实 API E2E（2026-12-11，FRF）

- `python scripts/devbox.py build --fresh`：通过 209.58s，release `panel` 19M，强制 RustEmbed 重新内嵌刚回拉的新前端资产。
- 隔离运行：临时数据目录，`127.0.0.1:20095`（启动前确认空闲）；结束后端口释放、临时数据删除、无 panel serve 进程/构建锁残留。
- 结果 `E2E ALL REQUIRED CHECKS PASSED`，覆盖：
  - CLI 首启 admin 登录/改密；默认 Bot 开启低风险执行。
  - 创建 `host_inspect` routine 201；运行态字段 `rev=1 tz=Asia/Shanghai`；列表/详情 200。
  - 手动执行 202；回执 `ok`，报告 1353 B（含 host/resources/disks），`delivery=not_requested`、`playbook_run_id=null`、started/finished 非空；runs 返回 `next_cursor=null`。
  - 创建第二个 Bot 并归档；归档后创建 routine、手动执行均 409 `bot_archived`。
  - 创建 member→登录→改密；跨用户读 routine/详情均 404。
  - 审计 5 条 routine 事件，detail 无 params/密码/路径/secret。
  - 可选真实调度：把 routine 改为每分钟 cron，等下一分钟向面板发 SIGUSR1；产生 `execution_kind=schedule` 的 `ok` 回执。
- 初始管理员/成员临时密码只在远端进程内存中解析，未打印或写入报告。
- **审查修复后复跑（23:08，端口 20096）**：`build --fresh` 211.07s（release 19M，重新内嵌最终前端）；管理员首启/改密、低风险、host_inspect 创建/手动 ok（报告 1353 B、`delivery=not_requested`、`playbook=null`）、终态 `active=false`、归档 Bot 409、member 跨用户 404、审计含 opaque `run=`/`playbook_run=` 且无敏感信息、每分钟 cron + 真实 SIGUSR1 scheduled ok；`E2E ALL REQUIRED CHECKS PASSED`。端口/临时数据/进程/构建锁全部清理。

## 独立审查

待回填。

## 已知边界

1. 第一版不发送通知，`delivery_status` 恒 `not_requested`；不读取 `alert_rules`、不调用 Notifier。
2. `run_gate` 仅进程内互斥；跨进程 exactly-once 依赖 SQL claim + DataDirLock，未验证多副本。
3. 策略比较与外部执行无法置于同一事务，仍有纳秒级窗口；已在副作用前 fail closed 到可检查的最外层。
4. 崩溃窗口：副作用完成但回执未落库会留下 interrupted，不自动重跑。
5. 手动执行允许对 paused 定义触发（用户在场），仍校验 Bot 能力、目标归属与剧本安全。
6. `db_connections` 当前无 user_id，所有成员可见已保存连接；与本产品“成员拥有完整运维能力”一致，但不是资源级 ACL。
7. 真实 panel 进程的 SIGUSR1 tick 已通过（含 schedule 回执）；systemd timer 单元本身未在本次 E2E 重新验证（复用 ADR-042 现有单元）；未部署。
8. 未 git 提交。
