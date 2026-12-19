# Bot 管理 / 会话列表 / 设备页 UI 验收

- 日期：2026-12-12
- 范围：单管理员模式下收敛 Agent 权限模式；Bot 管理、会话列表、设置 › 设备改用 shadcn/UI 组件组织。
- 结论：**前端全量 `tsc`/2628 测试/标准构建通过；最终 release 25/25 E2E 通过；1440 与 375 浏览器目检通过。release 重建期间经历一次 FRF 网络中断，恢复后已重新构建并验证。未部署、未 git 提交。**

## 改动

- Agent 权限：界面由 read/plan/auto/bypass 四档收敛为 **只读 / 标准 / 高信任** 三档（后端值仍为 read/plan/bypass）；旧存储的 `auto` 保留兼容，以隐藏旧项显示，不再提供选择。
- Bot 管理：Bot 列表改用 `Item` + `ItemMedia/ItemContent/ItemActions`，能力摘要用 Badge；能力上限改用 `FieldSet/FieldLegend/Field/FieldContent/FieldLabel/FieldDescription`，每个开关有明确说明。
- 会话列表：搜索框改用 `InputGroup` + `InputGroupInput/Addon/Button`；每条会话用 `Item` 包住标题/元信息/删除操作，保留 `.agent-session`、`data-session-id`、`aria-current` 与删除 aria-label。
- 设备页：顶部摘要改为 `Item`（设备图标、概览、待处理/设备数 Badge）；配对码、配对记录、已配对设备与撤销流程不变。

## 门禁

- 前端（FRF）：`tsc` 通过；116 文件 / 2628 测试通过；标准构建 140 文件，`index.html` sha1 `fa9fe9d8…`。
- 最终 release（FRF 恢复后重建）：`cargo build --release -p panel-cli` 220.4s，`panel 1.11.3` 20,488,264 B，sha256 `2e57628e…5f00`；内嵌上述前端构建产物。
- 真实 release E2E：**25/25 通过**（单管理员临时实例；新增权限三档、Bot 管理、设备概览检查；账号/租约/云电脑检查同前；结束清理进程/端口/目录）。
- 浏览器目检：1440 Bot 管理/编辑/会话/设备，375 Bot 管理无横向溢出；截图 `bot-manager-1440.png`、`bot-editor-1440.png`、`agent-page-1440.png`、`devices-1440.png`、`bot-manager-375.png`。
- 残余：无真实设备数据（mock API 不返回配对/设备），设备页空态截图用 Playwright stub；真实配对/撤销由既有定向测试覆盖。FRF 网络中断一次，恢复后 release 与 E2E 已补齐。未部署、未 git 提交。
