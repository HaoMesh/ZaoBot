# Bot 知识库验收记录（ZAO-KB）

> **2026-12-12 已由全局知识库取代**：知识库不再按 Bot 隔离，改为所有 Bot 共用（v33、`/api/knowledge`）。本文仅作 v22 历史验收追溯；现行验收见 `docs/verify/zao-global-knowledge/report.md`。

- 日期：2026-12-11
- 范围：ADR-066；后端 v22 迁移与 `/bots/{id}/knowledge` CRUD；对话提示注入；`/assistants/knowledge` Web 页。
- 结论：**后端与前端聚焦测试全绿，浏览器验收在 mock API 上通过；真实 Rust 后端浏览器 E2E 未做。**

## 后端

改动文件：`crates/core/src/db.rs`、`crates/server/src/routes_bots.rs`、`crates/server/src/routes_agent.rs`、`crates/server/src/lib.rs`、`crates/bot/src/prompt.rs`。

- `LATEST_SCHEMA_VERSION = 22`；`migrate_v22` 在 IMMEDIATE 事务内建 `bot_knowledge`（50 篇/120 字标题/5000 字正文/启用位）与索引；锁内重读版本，`IF NOT EXISTS` 保证旧夹具回退后可重复打开。
- CRUD 全部按 `bot_profiles.user_id` 过滤；跨用户返回 404。PATCH 支持 title/content/enabled 任意子集，`"enabled": null` 按省略处理（契约只定义布尔子集）。
- 提示注入仅取 `enabled` 文档：`<untrusted_bot_knowledge>` 区块位于记忆之后、`## 安全` 之前；`<`/`>` 转全角；按顺序最多 10 篇 / 15000 字符，超出输出 `[已省略 N 篇知识：受数量或字符上限约束]`。

FRF 测试结果（原文）：

```
python scripts/devbox.py test -p panel-core
  test result: ok. 206 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
python scripts/devbox.py test -p panel-server --filter bot
  test result: ok. 45 passed; 0 failed; 0 ignored; 0 measured; 1452 filtered out
python scripts/devbox.py test -p panel-bot --filter bot
  test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 38 filtered out
python scripts/devbox.py fmt-check
  fmt-check 通过  2.6s
```

新增测试覆盖：v22 新库/升级/幂等，跨用户隔离、50 篇上限、删 Bot 级联；路由跨用户 404、`invalid_knowledge`（控制字符/密钥样式/超长/空）、PATCH 部分字段、enabled 开关、非法 PATCH 不落库、删除后再删 404；prompt 预算与省略提示、转义、知识块位于末尾安全节之前。

## 前端

改动文件：`web-next/src/lib/agent/bots.ts`、`web-next/src/pages/bot/knowledge.tsx`（新）、`web-next/src/pages/bot/knowledge.test.tsx`（新）、`web-next/src/pages/bot/assistants.tsx`、`web-next/src/pages/bot/assistants.test.tsx`、`.claude/zao-browser/mock-api.mjs`。

- `/assistants/knowledge` 为真实页面：当前 Bot 选择、文档列表（启用状态、更新时间、摘要）、新建/编辑（Markdown 实时预览、计数器、密钥警示）、启停（乐观更新、失败回滚）、删除确认、空状态与错误态。
- 技能页「知识库」改为已启用，入口「管理知识库」；预设与连接器仍为占位，不伪造能力。
- `invalid_knowledge` 只显示安全文案，输入框清空，不回显原文。

FRF 测试（Node v24.20.0；默认 `/usr/bin/node` v20 与 Vitest 5/jsdom 31 不兼容，无法启动 worker）：

```
npx tsc --noEmit   → 本次触碰文件 0 错误（既有无关错误：sonner、files、playbooks）
npm test -- src/pages/bot/knowledge.test.tsx src/pages/bot/assistants.test.tsx
  Test Files  2 passed (2)
  Tests       16 passed (16)
```

## 浏览器验收（mock API）

- 1440px：列表两列、启用/停用徽标与开关、时间显示、空状态与新建对话框（Markdown 预览两栏）。
- 实际操作：新建文档 → 保存 → 列表出现；编辑正文 → 保存 → 卡片更新；Switch 启停；删除确认后移除。
- 375px 暗色：单列卡片、按钮换行正常；`innerWidth=375`、`scrollWidth=375`，无页面级横向溢出。
- 控制台：仅出现 mock 服务被主动重启窗口内的 `system/info` 500（Vite 代理连接拒绝），恢复后 `/api/system/info` 与知识接口均为 200；页面逻辑无运行时错误。
- 截图：`docs/verify/zao-knowledge/knowledge-1440.jpg`、`knowledge-375-dark.jpg`；技能页截图已更新 `docs/verify/zao-workbench/skills-1440.jpg`。

## 未验证 / 风险

1. **真实 Rust 后端浏览器 E2E 未做**：浏览器验收使用 mock API；后端契约由 Rust 路由测试覆盖，仍需在真实实例上复验一次。
2. **知识注入对模型行为的影响未评测**：预算与位置已由单元测试保证，未做真实模型对话对比。
3. FRF 默认 Node 20 与当前 Vitest 5 不兼容，前端测试需显式使用 Node 24 路径；本次未修改系统环境。
4. 未提交 git，未部署生产。
