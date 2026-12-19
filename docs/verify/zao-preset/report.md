# Bot 预设验收记录（ZAO-PRESET）

- 日期：2026-12-11
- 范围：ADR-067；后端 v23 `bot_presets` 与 `/presets` CRUD；`/assistants/presets` 页面；Bot 管理弹窗「载入预设」。
- 页面位置：已并入「应用」页的 预设 标签（`/assistants/apps?tab=presets`）；旧 `/assistants/presets` 重定向。
- 结论：**后端与前端聚焦测试全绿，浏览器验收在 mock API 上通过；真实 Rust 后端浏览器 E2E 未做。**

## 后端

改动文件：`crates/core/src/db.rs`、`crates/server/src/routes_presets.rs`（新）、`crates/server/src/lib.rs`。

- `LATEST_SCHEMA_VERSION = 23`；`migrate_v23` 在 IMMEDIATE 事务内建 `bot_presets`（用户级、30 条上限、名称 80 / 指令 4000）与索引；幂等，可重复打开。
- CRUD 全部按 `user_id` 过滤；跨用户 404；`PresetWrite` 拒绝未知字段；PATCH 支持字段子集；30 条上限统一映射为 `invalid_preset` 400。
- 响应不含 `user_id`、capabilities、limits 或 provider；预设不写 Bot 表、不触发执行。

FRF 测试结果（原文）：

```
python scripts/devbox.py test -p panel-core
  test result: ok. 208 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
python scripts/devbox.py test -p panel-server --filter preset
  test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 1497 filtered out
python scripts/devbox.py fmt-check
  fmt-check 通过  2.6s
```

新增测试覆盖：创建/列表/部分 PATCH/空 PATCH/删除、跨用户隔离与 404、删除后再删 404、空/超长/纯空白/控制字符/密钥样式（消息不回显）、30 条上限按用户隔离、响应无能力字段。

## 前端

改动文件：`web-next/src/lib/agent/presets.ts`（新）、`web-next/src/pages/bot/presets.tsx`（新）、`web-next/src/pages/bot/presets.test.tsx`（新）、`web-next/src/pages/bot/assistants.tsx`、`web-next/src/pages/bot/assistants.test.tsx`、`web-next/src/components/agent/bot-manager.tsx`、`web-next/src/components/agent/bot-manager.test.tsx`（新）、`.claude/zao-browser/mock-api.mjs`。

- 预设面板（应用页 · 预设标签）：列表、名称/指令计数器、新建/编辑/删除确认、空状态、加载/错误/重试；无「应用到 Bot」写操作。
- Bot 管理弹窗：编辑/创建时从 `GET /presets` 载入下拉；选中只填 `instructions`，不自动保存、不改 capabilities/limits；无预设或请求失败时不渲染。
- `invalid_preset` 只显示安全文案并清空输入，不回显原文。

FRF 测试（Node v24.20.0）：

```
npx tsc --noEmit   → 本次触碰文件 0 错误（既有无关错误：sonner、files、playbooks）
vitest presets.test.tsx assistants.test.tsx bot-manager.test.tsx
  Test Files  3 passed (3)
  Tests       17 passed (17)
```

## 浏览器验收（mock API）

- 1440px：预设列表两列、新建对话框、删除确认；Bot 编辑弹窗「载入预设」选中「只读巡检」后指令文本被填入，能力复选框不变。
- 密钥样式输入：保存后显示「疑似密钥」安全提示、输入清空、对话框保持打开，DOM 中不出现 `sk-do-not-echo`。
- 375px 暗色：单列卡片，`innerWidth=375`、`scrollWidth=375`，无页面级横向溢出；刷新后无失败请求。
- 截图：`docs/verify/zao-preset/presets-1440.jpg`、`presets-375-dark.jpg`、`bot-manager-preset-1440.jpg`。

## 未验证 / 风险

1. **真实 Rust 后端浏览器 E2E 未做**：浏览器验收使用 mock API；后端契约由 Rust 路由测试覆盖，仍需在真实实例上复验一次。
2. 编辑预设未改任何字段时会发送空 PATCH `{}`，后端按现状返回并刷新 `updated_at`；无功能影响。
3. `bot_presets` 的 `updated_at` 为秒级，同一秒内多次更新按 id 排序。
4. FRF 默认 Node 20 与当前 Vitest 5 不兼容，前端测试需显式使用 Node 24 路径。
5. 未提交 git，未部署生产。
