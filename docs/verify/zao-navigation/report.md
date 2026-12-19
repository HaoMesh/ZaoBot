# Bot 导航与助理工作台验收记录

- 日期：2026-12-11
- 范围：侧栏 Bot 分组、助理工作台、四个规划入口、定时任务归组、clean URL 白名单。
- 结论：**本次导航与工作台改动通过聚焦测试、前端构建和静态浏览器验收；官方全量前端门禁仍受其他在途错误影响，未标记整体通过。**

## 已实现

- 「值班」之后新增 `<p class="px-2 pt-2 pb-1 text-xs text-ink-3">Bot</p>` 分组。
- Bot 分组顺序：对话、助理、记忆、设置、应用、定时任务、知识库。
- 「定时任务」从系统组移至 Bot 组，原 `/timers` 地址保持不变。
- 「对话」复用现有 `/bot`；对话页标题由 Agent 改为“对话”。
- 「助理」新增 `/assistants`，现已改为**助理工作台**：真实待批准、启用计划、助理数量、最近执行四项摘要；需要你处理、定时任务、最近运行三个工作区；下方保留可进入对话的助理卡片。
- 助理卡片与管理弹窗的“查看历史”均进入对应 `/bot?bot=<id>`。
- 工作台数据全部来自现有 `/drafts`、`/runs`、`/schedules`、`/bots`，没有新增伪造指标或外部参考布局。
- 预设、技能、连接器与云电脑合并为「应用」页（`/assistants/apps?tab=presets|skills|connectors|computer`），用标签切换；旧三条路径重定向到对应标签，旧 `?tab=browser` 映射到云电脑。连接器 v1.1 已实现（Streamable HTTP + legacy SSE、只读直调、写/未知工具对话内逐次审批，见 `docs/verify/zao-connectors/report.md`）；云电脑 v1 见 `docs/verify/zao-computer/report.md`；知识库保持独立真实页面（见 `docs/verify/zao-knowledge/report.md`、`docs/verify/zao-preset/report.md`）。
- 新路径已加入 `web-next/src/lib/route-paths.json` 与服务端 clean URL 测试清单。
- 全局搜索补上 Bot 分组标签，并为「应用」增加“预设 / 技能 / 连接器 / MCP”关键词。

## 自动化证据

在 FRF 使用 Node `v24.20.0` 执行：

```bash
npm test -- --reporter=dot src/lib/routes.test.ts src/components/app-shell.test.tsx src/pages/agent/agent.test.tsx src/pages/bot/assistants.test.tsx src/lib/global-search.test.ts
```

结果：**5 files / 68 tests passed，退出码 0**。

助理工作台改造后在 FRF 使用 Node `v24.15.0` 执行：

```bash
npm test -- --reporter=dot src/pages/bot/assistants.test.tsx src/lib/routes.test.ts src/components/app-shell.test.tsx
```

结果：**3 files / 30 tests passed，退出码 0**（其中工作台自身 9 项）。

```bash
npx vite build --outDir /tmp/zao-workbench-visual --emptyOutDir
```

结果：**退出码 0**；仅有既有大 chunk 警告，无编译错误。

```bash
npx vite build --outDir /tmp/zao-nav-final4 --emptyOutDir
```

结果：**退出码 0**；仅有既有大 chunk 警告，无编译错误。构建产物已更新到 `crates/server/web/next/`。

## 浏览器证据

浏览器使用 FRF 构建产物 + 本地确定性 mock API，**不是真实 Rust 后端 E2E**。

- 1440px：工作台四指标、三栏工作区与助理卡片完整显示；`scrollWidth=1440`。
- 960px 暗色：导航宽度 232px，`scrollWidth=960`，工作区自动改为单列，无页面级横向溢出。
- 375px：指标为 2×2、工作区单列、卡片单列；`scrollWidth=375`，无页面级横向溢出。
- 浏览器控制台：0 error。
- 截图：
  - `docs/verify/zao-workbench/workbench-1440.jpg`
  - `docs/verify/zao-workbench/workbench-375.jpg`
  - 导航历史截图仍保留在 `docs/verify/zao-navigation/`。

## 对话页完善（2026-12-11）

- Bot 组新增「记忆」「设置」两个侧栏入口，直接指向 `/bot?tab=memory` 与 `/bot?tab=settings`；「对话」只在没有页签参数时高亮，记忆/设置按 `?tab=` 精确高亮，面包屑分别显示 `Bot › 记忆`、`Bot › 设置`。
- 导航链接改用显式 `aria-current` 计算，避免 React Router 按 pathname 匹配导致三个 `/bot` 入口同时点亮。
- 开发热更新已开启：`.claude/start-vite.cmd` 启动 Vite（`PANEL_DEV_API` 指向 mock API），`launch.json` 提供 `panel-vite` 与 `zao-mock-api` 两个配置。
- 空会话改为居中的欢迎区：Bot 图标、标题、说明、四个快捷建议与三张进阶场景卡，宽度限制在 720px，不再被拉伸到整栏。
- 消息列表与输入区统一 820px 阅读宽度；输入框保持底部固定。
- 会话列表头部增加「新建对话」按钮（忙态/归档禁用并给出原因），窄屏减少一个重复的顶栏按钮。
- 管理 Bot 入口改为图标按钮（保留 `aria-label="管理 Bot"`），释放顶栏空间。
- 权限提示在 <1180px 只在 hover/`title` 中提供，避免顶栏换行。
- 对话页副标题在 <960px 隐藏，改用一行标题，头部高度从 171px 降到约 110px。
- 状态行增加当前会话短 ID 与归档只读标记。
- 会话列表支持按标题本地搜索：大小写不敏感、无匹配提示与两种清除方式（按钮 / Escape），搜索不清空当前选中会话；窄屏抽屉关闭后搜索状态重置（组件本地状态）。
- 技能页新增「指令预设」卡片（已启用，链接 `/assistants/apps?tab=presets`）；知识库卡片改为已启用。

验证：`npm test` 7 files / **89 tests passed**（agent 页面、对话本体、Dock、工作台、路由、外壳、全局搜索）；`npx tsc --noEmit` 在本次触碰的文件中 0 错误。截图：`docs/verify/zao-workbench/chat-1440.jpg`、`chat-375-dark.jpg`、`memory-nav-1440.jpg`、`settings-nav-1440.jpg`。

会话搜索与技能卡片补充验证：`session-list.test.tsx`、`assistants.test.tsx`、`agent.test.tsx` 3 files / **42 tests passed**；截图：`docs/verify/zao-workbench/chat-search-1440.jpg`，技能页现为应用页标签，截图见 `docs/verify/zao-apps/apps-skills-1440.jpg`。

## Bot 语音与技能目录（2026-12-11）

- 对话页新增**语音输入**：使用浏览器 `SpeechRecognition`（含 `webkit` 前缀），转写结果追加到输入框；不支持时隐藏按钮，不经过面板服务器。
- 助手回答下方新增**朗读**：使用浏览器 `SpeechSynthesis`，代码块、链接目标与 Markdown 符号不朗读；音频不写入会话。
- 技能目录（现为应用页的「技能」标签，`/assistants/apps?tab=skills`）不再展示泛化的“尚未开放”，改为真实能力目录：
  - 已启用：语音输入、朗读回答、固定运维工具、定时任务、指令预设、知识库、连接器（MCP，只读直调 + 写工具逐次审批）、云电脑（隔离虚拟桌面）、浏览器（云电脑内）；
  - 规划中：无；
  - 每项显示状态与边界说明，不提供假开关。
- 新增 [ADR-065：浏览器与云电脑能力边界](../../ADR-065-浏览器与云电脑能力边界.md)：隔离浏览器 worker、临时会话上下文、域名 allowlist、私网阻断、云电脑观看/接管分权、Vault 凭据引用与分阶段验收。
- 语音能力验证：2 个测试用例覆盖识别结果追加、朗读 speak/cancel；技能页测试断言真实状态与入口。

## 知识库（2026-12-11）

- `/assistants/knowledge` 升级为真实页面：当前 Bot 的 Markdown 文档 CRUD、启停、实时预览、删除确认与空状态；技能页「知识库」改为已启用。
- 后端新增 v22 `bot_knowledge` 表与 `/bots/{id}/knowledge` CRUD；对话只注入已启用文档（≤10 篇 / 15000 字），作为不可信数据置于安全规则之前，`<`/`>` 转义。
- 验证：`panel-core` 206 passed；`panel-server --filter bot` 45 passed；`panel-bot --filter bot` 5 passed；前端 2 files / 16 tests passed；浏览器在 mock API 上完成新建/编辑/启停/删除，375px 无横向溢出。详见 `docs/verify/zao-knowledge/report.md`。
- 截图：`docs/verify/zao-knowledge/knowledge-1440.jpg`、`knowledge-375-dark.jpg`。

## 预设（2026-12-11）

- 预设（现为应用页的「预设」标签，`/assistants/apps?tab=presets`）升级为真实页面：指令模板 CRUD、计数器、删除确认与空状态；Bot 编辑弹窗新增「载入预设」，选中只填指令，不改变能力或上限。
- 后端新增 v23 `bot_presets` 表与 `/presets` CRUD（用户级隔离、30 条上限、`invalid_preset`）。
- 验证：`panel-core` 208 passed；`panel-server --filter preset` 4 passed；前端 3 files / 17 tests passed；浏览器在 mock API 上完成新建、载入、密钥拒绝与 375px 无横向溢出。详见 `docs/verify/zao-preset/report.md`。
- 截图：`docs/verify/zao-preset/presets-1440.jpg`、`presets-375-dark.jpg`、`bot-manager-preset-1440.jpg`。

## 应用页合并（2026-12-11）

- 侧栏「预设 / 技能 / 连接器 / 云电脑」合并为一个「应用」入口；页内四个标签切换内容，`?tab=presets|skills|connectors|computer` 与深链同步，非法值回落预设；旧 `?tab=browser` 映射到云电脑。
- 旧路径 `/assistants/presets`、`/assistants/skills`、`/assistants/connectors` 保留 clean URL 并在客户端重定向到对应标签。
- 预设、连接器改为页内面板（去掉各自 PageHeader）；技能实现迁到 `skills.tsx`；知识库保持独立页面。
- 全局搜索为应用页增加“预设 / 技能 / 连接器 / MCP”关键词。
- 验证：前端 9 files / **75 tests passed**（apps、presets、skills、connectors、assistants、routes、app-shell、global-search、App）；`panel-server --filter route_manifest` **3 passed**；本次触碰文件 `tsc` 0 错误。
- 浏览器实测：默认预设、切到技能/连接器 URL 更新、深链 `?tab=skills` 直达、旧 `/assistants/connectors` 重定向到 `?tab=connectors`；375px 暗色 `scrollWidth=375`，无页面级横向溢出。
- 截图：
  - `docs/verify/zao-apps/apps-presets-1440.jpg`
  - `docs/verify/zao-apps/apps-skills-1440.jpg`
  - `docs/verify/zao-apps/apps-connectors-1440.jpg`
  - `docs/verify/zao-apps/apps-connectors-375-dark.jpg`

## 云电脑（2026-12-11）

- 应用页第四个标签为「云电脑」：安装引导、worker URL/Token、创建/测试「内置云电脑」连接器、状态与工具数、noVNC 查看器链接；连接器页负责允许工具与 Bot 授权。
- 云电脑是隔离的 Xvfb 虚拟桌面，浏览器在桌面内运行；worker 桌面模式（fluxbox + x11vnc + websockify/noVNC + headed Chromium）由同一个 Playwright MCP worker 提供；click/type 复用写工具逐次审批；`X-Zao-Bot` 隔离上下文；白名单与私网/元数据阻断。
- 验证：worker 在 FRF 用真实 Xvfb/noVNC/Chromium 通过桌面启动、查看器、清理与错误路径；面板 33 项前端测试通过。详见 `docs/verify/zao-computer/report.md`。
- 截图：`docs/verify/zao-computer/computer-tab.jpg`。

## 未通过 / 未验证

1. **真实 Rust 后端浏览器 E2E 未完成**：本次导航只在独立静态预览中完成视觉与跳转验收；未在 ZAO-01V 的真实 Rust 后端实例上复验。
2. **Rust `route_manifest` 聚焦测试已通过**：ZAO-01V 解除冻结后重跑 `python scripts/devbox.py test -p panel-server --filter route_manifest`，**3 passed / 0 failed，退出码 0**，新增 clean URL 白名单有效。
3. **FRF 全量 `npx tsc --noEmit` 未通过**：当前错误位于 `components/ui/sonner.tsx`、`pages/files/*`、`pages/playbooks/index.tsx`，均非本次导航/工作台文件；工作台自身的 TS 错误为 0。
4. 发现既有总览回归：`web-next/src/pages/overview.tsx` 与 `pages/overview/index.tsx` 同时存在，模块解析优先命中前者，导致总览显示旧版内容。本次未改动该问题。

## 修改文件

- `web-next/src/lib/routes.ts`
- `web-next/src/lib/route-paths.json`
- `web-next/src/lib/routes.test.ts`
- `web-next/src/lib/global-search.ts`
- `web-next/src/components/app-shell.tsx`
- `web-next/src/components/app-shell.test.tsx`
- `web-next/src/App.tsx`
- `web-next/src/pages/agent/index.tsx`
- `web-next/src/pages/agent/agent.test.tsx`
- `web-next/src/pages/bot/assistants.tsx`
- `web-next/src/pages/bot/assistants.test.tsx`
- `crates/server/src/assets.rs`
- `crates/server/web/next/**`（FRF 构建产物）
- `.claude/workbench-preview/preview.py`（临时验收工具，已清理）
- `.claude/launch.json`（临时验收配置，已清理）

未提交 Git，未部署生产，未修改 ZAO-01 后端实现文件。
