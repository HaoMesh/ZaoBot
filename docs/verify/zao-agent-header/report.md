# Agent 顶部工具条与页签移除验收

- 日期：2026-12-12
- 范围：删除 Agent 页面右上角五个页签；新增模型选择、上下文、权限同一工具条；能做什么/例行任务改为侧栏入口。
- 结论：**已完成。页签移除，模型/上下文/权限先落页头、随后移入输入框底栏（见 `zao-composer-toolbar`）；前端全量 115 文件 / 2616 测试与标准构建通过；release 20,531,208 B 与真实 E2E 40/40 通过（含 375 视口）。未部署、未 git 提交。**

## 改动

- 新增 `src/components/agent/model-selector.tsx`：shadcn DropdownMenu，读取 `/providers`，快速切换当前 Bot 固定模型/跟随全局；不改变 Bot 能力与再认证。
- 新增 `src/components/agent/context-card.tsx`：shadcn HoverCard + Progress，显示当前页面、手动挂载对象（最多 2 个）与数量；不伪造 token 用量。
- 新增 `src/components/agent/agent-toolbar.tsx`：模型 / 上下文 / 权限同组。
- `src/pages/agent/index.tsx`：删除 `Tabs` 页签；chat/abilities 显示工具条；保留 Bot 选择器、收起侧栏、会话/新建对话。
- `src/lib/routes.ts`：Bot 侧栏新增「能做什么」「例行任务」；`pageLabelForLocation` 补 routines。
- 新增 `components/ui/hover-card.tsx`、`progress.tsx`。

## 门禁

- 前端（FRF 全量）：`tsc` 通过；115 文件 / 2616 测试通过；标准构建 138 文件，`index.html` sha1 `92ea1f24…`。
- 浏览器：1440 对话页、模型下拉、上下文 HoverCard 已目检；375 无横向溢出。
- release 构建与真实 E2E：随会话云电脑一起跑（release 20,531,208 B / sha256 `03202d4a…`；E2E 40/40，含「无顶部页签」「375 无溢出」，模型/上下文/权限位置检查见下条），见 `docs/verify/zao-session-computer/report.md`。

## 残余

- **2026-12-12 后续**：模型/上下文/权限已从页头工具条移入输入框底栏，`agent-toolbar.tsx` 删除；见 `docs/verify/zao-composer-toolbar/report.md`。页签移除与侧栏入口仍以此报告为准。
- 未部署、未 git 提交。
- 上下文卡片只显示页面与手动对象，不伪造 token 用量；真实用量需要后端事件补齐后再扩展。
