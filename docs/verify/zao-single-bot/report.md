# 单 Bot 回退验收记录

- 日期：2026-12-12
- 范围：取消多 Bot / 多助理模式，回到管理员只有一个默认 Bot；会话、记忆、例行任务、云电脑不再按 Bot 切换，页面不再出现 Bot 选择器。
- 结论：**已完成。后端 workspace 全量 `check` 3826 passed / 0 failed（fmt/clippy 通过）；前端 115 文件 / 2615 测试与标准构建通过；release 1.11.3 重建并真实 E2E 50/50 通过，确认只有一个默认 Bot、无 Bot 选择器、Bot 设置无创建入口。未部署、未 git 提交。**

## 设计

- v35 迁移：为每个用户确保默认 Bot 存在且未归档；把所有非默认 Bot 名下的 `agent_sessions`、`bot_memories`、`bot_routines`、`bot_connector_grants`、`computers`、`bot_routine_runs`、`playbook_runs`、`playbook_drafts`、`client_*` 运行记录改挂到该用户的默认 Bot，然后删除其余 Bot。重复执行无副作用。
- 移除前端 Bot 选择器（对话页头、Dock）、Bot 创建/归档/删除与「管理助理」入口；「助理工作台」只展示唯一 Bot、待批准、定时任务与最近运行。「Bot 设置」只保留编辑（名称、指令、能力上限、模型）。
- 会话、记忆、例行任务列表天然只来自默认 Bot；知识库保持全局共用。
- 迁移前的多 Bot 数据不会丢：旧会话、记忆、例行任务和电脑都归到默认 Bot，历史仍可查看。

## 门禁

- 后端（FRF 全量 `check`）：fmt-check、clippy 通过；workspace **3826 passed / 0 failed**。新增 v35 测试：多 Bot 的会话/记忆归到默认 Bot，其余 Bot 删除，默认 Bot 解除归档。
- 前端（FRF）：`tsc` 通过；115 文件 / 2615 测试通过；标准构建 134 文件，`index.html` sha1 `8928cad5…`。
- release（FRF）：`panel 1.11.3`，20,538,376 B，sha256 `a9c339e1…066b`。
- 真实 release E2E：**50/50 通过**，新增「单 Bot 模式只有一个 Bot」「Bot 设置可打开且没有创建入口」「助理工作台列出唯一 Bot」；截图 `docs/verify/zao-single-admin/single-bot-settings.png`。其余单管理员/会话电脑检查同前。

## 残余

- 未部署、未 git 提交。
