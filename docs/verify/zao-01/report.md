# ZAO-01 独立集成验收报告

- 日期：2026-12-11
- 角色：独立验收子会话；规划者最终审阅
- 状态：**安全与真实后端验收通过；官方前端全量门禁仍 FAIL，ZAO-01 尚未整体验收**
- 范围：ZAO-01 / ZAO-01W；不包含 ZAO-02、ZAO-03、Vault、导航改造或生产部署。

本报告只记录实际执行的证据。实现者自测、mock API 浏览器结果和未执行的检查均不作为最终通过依据。

## 1. 最终后端门禁（FRF）

| 命令 | 实际结果 | 证据 |
|---|---|---|
| `devbox.py test -p panel-server` | **1495 unit + 8 integration passed；1 ignored** | `frf/backend/post-null-server.log` |
| `devbox.py test -p panel-core` | **204 passed / 0 failed** | `frf/backend/post-null-regression.log` |
| `devbox.py test -p panel-bot` | **41 passed / 0 failed** | `frf/backend/post-null-regression.log` |
| `devbox.py clippy -p panel-core -p panel-server -p panel-bot` | **通过** | `frf/backend/post-null-regression.log` |
| `devbox.py fmt-check` | **通过** | `frf/backend/post-null-regression.log` |

说明：`post-null-regression.log` 中第一次 server 命令遇到 SSH 连接中断，未执行任何测试；该环境失败没有计为通过。随后串行重跑完整 server，取得上表结果。

早期聚焦证据保留在 `frf/backend/01.log`–`14.log`、`post-fix-focused.log` 与 `null-patch-regression.log`。最终完整 server/core/agent 与 clippy/fmt 是修补后门禁；`post-fix-focused.log` 中两项 Agent 旧失败已在后续修复并由完整 41/41 覆盖。

## 2. 真实 Rust 后端 HTTP 验收

- 隔离数据目录：以 `.claude/zao-real/state.json` 与 `frf/preview-start.log` 记录的最新 `/tmp/zao01v-*` 为准；每次验收脚本重建均使用新目录。
- Panel：FRF `20190`；脚本化本地模型：FRF `20192`。
- 数据目录、模型账号和测试会话均独立；未访问生产数据、生产模型 Key 或 `/app/github` 下其他项目。
- 命令：`python .claude/zao-real/live_api_check.py`。
- 证据：`frf/live-api.log`。

**结果：53/53 PASS。** 覆盖默认 Bot/继承上限、limits 显式值/显式 null/省略保持兄弟字段、legacy NULL 会话、多行文本、记忆隔离与显式 null、routine dormant 与 schedule null、归档停用、未知/归档错误、SSE Bot 归属、旧客户端兼容、跨 Bot 会话、错误 Bot 取消、API Key 拒绝、provider 引用删除、`pnl_` canary 的 HTTP/SQLite/WAL 检查、跨用户运行/提案读取与 cancel/ack、legacy NULL run/draft 创建者边界、审计 Bot 归属，以及模型请求中的 A/B 记忆隔离。五类 secret 形状的完整模型/SSE/HTTP/审计/SQLite 回归由后端与 Agent 自动化测试覆盖。

真实 HTTP 发现并修复的产品缺陷：

1. routine 显式 `schedule:null` 未清空；
2. Bot 显式 `provider_id:null` 未清除固定模型；
3. 因而解除引用后 provider 仍不能删除。

修补采用自定义 `nested_option` 反序列化，区分 omitted / JSON null / 显式值；四项聚焦回归通过，新实例 HTTP 复验三项全部通过。

## 3. R01–R22 复验

| 编号 | 状态 | 复验证据 |
|---|---|---|
| R01 | PASS | 完整 server 1495 + 8 integration，clippy/fmt-check 通过 |
| R02 | PASS | 完整 server；draft 列表/详情/拒绝/批准、跨用户与 legacy NULL 回归 |
| R03 | PASS | `bot_every_advertised_tool_passes_the_dispatch_gate`；隐藏提案与工具负测 |
| R04 | PASS | `bot_scope_isolates_sessions_and_mismatches_detail_delete_and_continue`；跨 Bot detail/delete/续聊 404 |
| R05 | PASS | run/draft 归属与审计回归；真实 HTTP 跨用户、legacy NULL、cancel/ack 和 `bot=` 旁证 |
| R06 | PASS | `bot_only_run_reference_delete_returns_conflict`；session/run/draft 引用删除 409 |
| R07 | PASS | `archive_and_delete_return_409_while_model_is_still_running`；`archive_and_chat_admission_are_serialized` |
| R08 | PASS | provider 绑定/删除双顺序串行测试；真实 HTTP 409、清除引用后 200 |
| R09 | PASS | 五类 secret 覆盖模型/SSE/HTTP/审计/SQLite/WAL；真实 HTTP canary 与 A/B 模型上下文检查通过 |
| R10 | PASS | v20 真 fixture 保留旧数据；默认 Bot limits=NULL 且继承全局 `agent.max_steps=9` |
| R11 | PASS | `bot_memory_is_delimited_bounded_and_before_final_security` 专门断言省略数量；`prompt-omitted-count.log` |
| R12 | PASS | `/api/bot/tools` 明确返回 `scope=global_catalog` 与权限提示；真实 HTTP 旁证通过 |
| R13 | PASS | `bot_dangerous_only_can_run_danger_but_not_low_risk` |
| R14 | PASS | Bot capabilities/limits、memory source、routine schedule/enabled 三态测试；真实 HTTP omitted/null 复验 |
| R15 | PASS | ZAO-01 聚焦 5 文件/70 tests（`frf/frontend/zao01-focused-node24.log`）：乱序、忙态、旧响应、fallback；完整前端剩余失败不在 Agent 文件 |
| R16 | PASS | `bot_dangerous_ceiling_still_rejects_reauth_without_side_effect` |
| R17 | PASS | 归档同事务停用 routine；`bot_archive_and_routine_admission_are_serialized_both_orders` |
| R18 | PASS | `bot_audit_failure_rolls_back_create_and_capability_elevation` 触发器失败注入 |
| R19 | PASS | 未知 404/归档 409；provider 绑定/删除双顺序测试；真实 HTTP 旁证 |
| R20 | PASS | LF/CRLF/Tab 接受，NUL/ESC/secret 拒绝；多行 memory/instructions 测试与真实 HTTP |
| R21 | PASS | 准入后释放 gate；活动 archive/delete/session-delete 立即 409；取消跨用户/跨 Bot 隔离 |
| R22 | PASS | 最终 Rust 实际编译、clippy、fmt-check；provider 门禁与死分支检查 |

## 4. 前端门禁

- FRF 使用项目级 Node 24.15.0；系统 Node 20/22 不满足当前 Vitest/Undici 要求。
- ZAO-01 聚焦：**5 文件 / 70 tests 通过**；2026-12-11 使用恢复并校验的 Node 24.15.0 直接运行 Vitest，证据为 `frf/frontend/zao01-focused-node24.log`。早先一次 npm 聚焦复跑因 `/tmp` 项目 Node 被系统清理、回退到 Node 20 而未启动 worker，属于环境失败，未计为产品结果。
- 官方完整门禁第二轮：**tsc 退出 2；vitest 2588 passed / 83 failed；`npm run build` 退出 2**。
- 当前树最终 `npm run build` 复跑仍退出 2，tsc 报 8 个错误：缺 `sonner`、files `contentSearch`/`ContentHit`/两个隐式 any、perf-bench props、playbooks `onSchedule`/隐式 any；`store.ts` 旧未使用变量错误已消失。证据：`frf/frontend/final-build.log`。
- 剩余 83 项集中在 5 个非 ZAO-01 文件：
  - `src/pages/overview.test.tsx`
  - `src/test/guards.test.ts`
  - `src/pages/alerts/alerts.test.tsx`
  - `src/pages/files/perf-bench.test.tsx`
  - `src/pages/security/logs.test.tsx`
- tsc/build 仍有共享工作区既有问题：缺 `sonner`、files `contentSearch`/`ContentHit`、perf-bench props、playbooks `onSchedule`。
- 证据：`frf/frontend/full-regression.log`、`full-gates.log`、`final-build.log`。
- 隔离预览使用 `npx vite build` 仅为浏览器验收生成可运行 bundle，**不等同于官方 `npm run build` 通过**。

因此，不得把 ZAO-01 整体标记为已验收，也不得把隔离预览当作正式前端门禁。

## 5. 真实后端浏览器验收

**结果：33/33 PASS。** 自动化脚本：`.claude/zao-real/browser_acceptance.mjs`；结果与结构化证据：`frf/browser-acceptance.log`、`browser-acceptance.json`。

覆盖项：真实后端登录、legacy NULL-Bot 历史、创建/切换 Bot、URL/会话/记忆同步、记忆新增/编辑/删除、secret 安全拒绝、A/B 会话与记忆隔离、忙态切换拒绝、停止、新建对话、归档只读、`provider_in_use` 中文提示、375/960/1440 无页面级横向溢出、明暗主题、键盘删除、Esc/焦点恢复/取消零写入、Dock 与整页共享当前 Bot、无未处理 page/console 错误、无 5xx。预期的记忆校验 400 与 provider 冲突 409 被单独记录并验证，不计为未处理错误。

截图：

- `browser-default-legacy-1440.png`
- `browser-memory-created-1440.png`
- `browser-memory-375.png`、`browser-memory-960.png`、`browser-memory-1440.png`
- `browser-conversation-375.png`、`browser-conversation-960.png`、`browser-conversation-1440.png`
- `browser-memory-dark-1440.png`
- `browser-dock-1440.png`

验收脚本早期失败均为脚本定位/时序假设问题，不是产品失败：创建 Bot 后按设计留在记忆页、URL 已有默认 Bot、管理弹窗未关闭、会话按钮可访问名称包含元数据、Dock 在 `/bot` 整页模式不渲染、整页重载会重置单例 store。最终脚本使用 SPA 导航与明确角色定位，已取得 33/33；失败日志与截图保留，未将环境/脚本失败算作产品通过。

## 6. 修补文件清单

后端：

- `crates/server/src/routes_bots.rs`：PATCH 三态、PEM 清洗、归档/routine 与 chat 竞态、审计原子性；
- `crates/server/src/routes_agent.rs`：准入 gate 生命周期、取消归属、clippy 清理；
- `crates/server/src/routes_agent_sessions.rs`：Bot scope detail/delete/续聊负测；
- `crates/server/src/routes_playbook.rs`：run 所有权、cancel/ack 归属、参数/报告清洗；
- `crates/server/src/routes_draft.rs`：draft 所有权、拒绝原因清洗与审计；
- `crates/server/src/propose.rs`：运行参数/报告/审计清洗与 Bot 归属；
- `crates/server/src/routes_provider.rs`：provider 绑定/删除串行与引用门禁；
- `crates/server/src/mcp.rs`：更新旧权限错误断言；
- `crates/core/src/db.rs`：迁移 fixture、并发默认 Bot、记忆 CRUD/隔离；
- `crates/bot/src/secrets.rs`、`lib.rs`、`prompt.rs`：Agent 输入/SSE/历史清洗与有界记忆。

前端：

- `web-next/src/lib/agent/store.ts`：Bot fallback 收尾与快速发送竞态；
- `web-next/src/lib/agent/store-bots.test.ts`、`store.test.ts`；
- `web-next/src/components/agent/agent-chat.test.tsx`、`agent-dock.test.tsx`。

验收辅助：

- `.claude/zao-real/start_real_preview.py`、`live_api_check.py`、`browser_acceptance.mjs`、`stop_real_preview.py`、`playwright-config.json`。

验收结束后已按 `state.json` 中记录的隔离目录精确停止 Panel 与脚本化模型进程，并确认 20190 健康检查不可达；`/tmp/zao01v-*` 证据目录保留。未触碰生产服务或其他项目。

## 7. 当前结论

**尚未整体通过。** 后端完整门禁、真实 HTTP 53/53、真实后端浏览器 33/33 与 R01–R22 已通过；唯一阻断项是官方前端完整 `tsc/vitest/build` 仍 FAIL。该全量门禁通过前，不把 ADR-060 标记为已验收，也不进入 ZAO-02 编码。

残余风险：

- run/draft 列表先加载后按所有者过滤再 `take(limit)`，行为正确但大数据量下未优化；
- Bot 隔离是单管理员产品边界，不是完整多租户 RBAC；
- root 或运行中 Panel 失陷的风险仍由既有部署边界承担；
- ZAO-02 的 systemd timer、SQL claim、时区与重启语义尚未实施或验收。

## 8. ZAO-02 规划

仅完成开工前接缝复核与切片规划，未开始编码，见 `docs/verify/zao-01/zao-02-plan.md`。当前唯一实施门槛是 ZAO-01 官方前端全量门禁收口；不得提前创建 v22 迁移或执行 dormant routine。
