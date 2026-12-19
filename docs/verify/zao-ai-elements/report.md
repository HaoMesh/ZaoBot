# AI Elements 二期验收记录

- 日期：2026-12-12
- 范围：在对话页之外，用 shadcn/AI Elements 原语完善 Bot 工作台、待批准、例行任务、连接器、云电脑、预设、知识库与记忆页。
- 结论：**前端全量 `tsc`/116 文件 2628 测试/标准构建通过；最终 release 22/22 E2E 通过；桌面与 375px 浏览器目检通过。新增 AI Elements 组合组件与页面改造均未改变权限、执行或安全语义。未部署、未 git 提交。**

## 页面改造

- 待批准详情：参数/预演计划/预演报告改为 `CodeBlock`（标题、复制、wrap、限高）；底部改为 `Confirmation`（Item + Actions）确认条，保留「关闭/拒绝/批准」、风险/密码/有效期与 reauth 流程。
- 例行任务历史：回执改为 `Item` + `ItemContent`，通知用 `Marker`，报告用 `TraceCollapsible` + `CodeBlock`；保留 `data-run-id`、运行详情入口与所有通知文案。
- 连接器 / 云电脑：新增 `ToolRow`（Item + Badge + Switch，外层仍为 `<li>`），统一工具名/风险/允许开关；连接器健康变化改用 `Trace`/`TraceLine`。
- 工作台：待批准行用 `Item`；计划/运行行用 `TraceLine`；空态用 `Marker`。
- 预设：预设卡片改为 `Item`，保留编辑/删除与 `data-preset-id`。
- 知识库：新增 `TraceCollapsible` 的「对话时注入的文档（N）」摘要（只列启用文档标题），文档卡片改为 `Item`。
- 记忆：记忆卡片改为 `Item`，保留编辑/删除与 `data-memory-id`。
- 新增组合组件：`components/ai-elements/confirmation.tsx`、`components/ai-elements/tool.tsx`；其余复用现有 `Item`/`Trace`/`Marker`/`CodeBlock`。

## 门禁

- 前端（FRF）：`tsc` 通过；`vitest` **116 文件 / 2628 测试**通过；标准构建 140 文件，`index.html` sha1 `d8e1f271…`。
- 定向测试（本地）：8 文件 / 92 测试通过（待批准、例行、连接器、云电脑、工作台、预设、知识库、记忆）。
- 浏览器目检：本地 mock 预览 1440 与 375；375 页面 `scrollWidth=375`，无横向溢出；工作台/预设/知识库/连接器工具/云电脑详情/待批准详情截图见本目录。待批准详情用 Playwright route stub 注入一条只用于截图的草稿，未写真实数据。
- 最终 release（FRF）：`cargo build --release -p panel-cli` 221.1s，`panel 1.11.3` 20,483,912 B，sha256 `384ba6c5…2d15`；内嵌上述前端构建产物。
- 真实 release E2E：**22/22 通过**（单管理员临时实例；新增工作台/知识库/预设页可渲染断言，其余账号/租约/云电脑检查同前；结束清理进程/端口/目录）。
- 残余：待批准详情用 Playwright route stub 目检，未使用真实 draft；该组件由定向测试覆盖。Vite dev 预览的 noVNC 依赖有 `exports is not defined` 开发态告警，既有且不影响页面渲染/生产构建。
