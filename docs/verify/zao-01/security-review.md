# ZAO-01 独立安全审查记录

- 日期：2026-12-10
- 范围：ZAO-01 后端与契约；前端代码仍在实现
- 结论：**R01–R22 修补与独立复验通过；整体发布验收仍被官方前端全量门禁阻断**
- 说明：行号对应审查时的工作区快照，实现者正在修改，最终以验收测试与最新 diff 为准。
- 2026-12-11 复验：完整 server 1495 unit + 8 integration、core 204、agent 41、clippy/fmt-check 通过；真实 Rust 后端 HTTP 53/53、真实后端浏览器 33/33 通过。R01–R22 均有自动化与/或真实 HTTP 证据，详见 `report.md`。官方前端完整 tsc/vitest/build 仍为 FAIL，因此本记录不等于 ZAO-01 整体验收或发布批准。

## P0：发布阻断

| 编号 | 位置 | 发现 | 必须验证 |
|---|---|---|---|
| R01 | `crates/server/src/propose.rs` | 运行记录/请求结构存在重复 `acked_at`、`run_id` 字段，编译报 E0062 | `cargo check`/受影响 crate 测试通过 |
| R02 | `crates/core/src/db.rs` | `get_draft`/`list_drafts` SELECT 未包含 `bot_id`，`map_draft` 却读取索引 13 | 草稿列表、详情、拒绝、批准均有回归测试 |

## P1：安全与正确性

| 编号 | 位置 | 发现 | 必须验证 |
|---|---|---|---|
| R03 | `crates/server/src/propose.rs` | 分发守卫未覆盖 `specs()` 广告的 Agent 只读工具，合法工具被误拒 | 每个广告只读工具均可调用；未广告工具仍拒绝 |
| R04 | `crates/server/src/routes_agent_sessions.rs` | detail/delete 只校验用户，未校验请求 Bot 范围 | 跨 Bot 会话 detail/delete/续聊统一 404 |
| R05 | `routes_agent.rs`、`routes_draft.rs`、`scheduler.rs` | 直接运行与审批运行丢失 Bot 归属 | 运行、提案与审计均保留正确 `bot_id`；`playbook_run` 审计及 `draft_created`/`draft_rejected`/`draft_approved` 审计 detail 均含 `bot=` 归属，拒绝路径也不遗漏 |
| R06 | `crates/core/src/db.rs`、`routes_bots.rs` | Bot 被运行/提案引用时删除可能触发 RESTRICT 并返回 500 | 删除返回 409 `bot_has_sessions`，零孤儿记录 |
| R07 | `routes_bots.rs`、`routes_agent.rs` | 归档只提前检查 active chat，存在新对话在检查后准入的竞态 | 活动 Bot 归档返回 `bot_chat_active`；并发准入负测 |
| R08 | `crates/core/src/db.rs`、`routes_provider.rs` | provider 删除会触发 Bot 外键 `SET NULL`，静默改变模型路由 | 引用期间返回 409 `provider_in_use`；解除引用后可删除 |
| R09 | `propose.rs`、`routes_draft.rs` | secret 形状过滤未覆盖提案/运行原因等文本出口 | canary 不出现在响应、SSE、审计或模型输入 |
| R10 | `crates/core/src/db.rs` | v21 默认 Bot 固化了 6/40/8000，升级会改变自定义全局预算 | 默认 Bot limits 为 NULL，升级后继承全局 |

## P2：产品与契约

| 编号 | 位置 | 发现 | 必须验证 |
|---|---|---|---|
| R11 | Agent prompt 构建 | 超长记忆静默截断，用户无法知道哪些上下文未注入 | 截断带明确标记与省略数量 |
| R12 | `routes_agent.rs::tools` | `/api/bot/tools` 构造 Bypass provider 并返回不真实能力 | 返回 Bot 有效能力或明确标注为全局目录 |
| R13 | 能力配置/运行守卫 | `execute_dangerous=true` 但低风险关闭可能成为 inert 配置 | 两种执行上限分别判断，负测覆盖组合 |
| R14 | `routes_bots.rs` | create capabilities、limits、memory PATCH、routine schedule/enabled 等契约偏差 | 最新 HTTP 契约逐项通过 |
| R15 | `web-next/src/lib/agent/store.ts` | Bot 刷新/URL 异步选择存在乱序与忙态清空对话风险 | 快速切换、忙态刷新、旧响应丢弃测试 |
| R16 | `crates/server/src/propose.rs` | 直接执行工具可能在打开危险上限后绕过 `requires_reauth` 剧本的新鲜人类再认证 | 危险上限 + reauth 剧本直接调用仍拒绝且零副作用；只能走人类审批 |
| R17 | `routes_bots.rs`、`db.rs` | 归档的新原子更新路径遗漏例行任务停用；创建例行任务忽略显式 `enabled` | 归档同事务停用定义；create 保存显式布尔值；例行任务 create/update/delete 与归档共用 `bot_chat_gate`，不能在归档检查后重新写入定义 |
| R18 | `routes_bots.rs`、`db.rs` | 创建高权限 Bot 与审计非原子，审计失败可能留下已创建 Bot | 创建与审计同事务；失败零残留，详情含能力值 |
| R19 | `routes_agent.rs`、`db.rs` | 未知 Bot 被误报为归档；provider 删除与 Bot 绑定存在竞态 | 未知 404、归档 409；provider 绑定/删除串行化并事务复核 |
| R20 | `routes_bots.rs` | 控制字符校验拒绝换行/制表符，多行指令与记忆无法保存 | 文本允许 LF/CRLF/Tab，拒绝 NUL/ESC 等危险控制字符 |
| R21 | `routes_agent_sessions.rs`、`routes_bots.rs` | 会话/Bot 删除的 active 检查与 chat 准入未完全串行化，可能检查后接纳新对话 | 删除与 chat 准入共用 gate；活动对话/legacy 无会话 Bot 删除失败关闭；取消请求带 `bot_id` 时校验对话归属，带错 Bot 返回 404 且原对话不受影响 |
| R22 | `routes_bots.rs`、`db.rs`、`routes_provider.rs` | 修补中出现跨行字符字面量、重复归档 UPDATE、provider 删除死分支/缺门禁 | Rust 实际编译通过；无重复语句；provider 删除与绑定互斥 |

## 修补纪律

1. 先修 P0，再修安全边界，最后修 P2；不把 UI 完成当作后端安全完成。
2. 每个发现必须有聚焦自动化测试；环境失败不能算通过。
3. 提高执行上限与审计必须同成同败；不能先提交高权限再尝试审计。
4. 删除进行中的会话需拒绝或原子取消并阻止后续写入，不能留下悬空 SSE 写入。
5. 修复后由独立 ZAO-01V 验收者复核，不由实现者自证全部安全项。
6. 创建/修改 Bot 的高权限配置与审计同成同败；归档与例行任务停用同事务。
7. 例行任务在 ZAO-01 只保存定义，但定义字段必须忠实保存，不能以“不执行”为理由丢弃 schedule/enabled。
8. 未知 Bot 与归档 Bot 使用不同错误；provider 绑定与删除不得竞态。
9. 多行指令/记忆允许换行与制表符，仍拒绝 NUL、ESC 等控制字符与明显 secret。
