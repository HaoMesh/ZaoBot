# 内置助理（多 Bot）验收记录

> **2026-12-12 已撤销**：用户决定切换回单 Bot，v35 会把多 Bot 数据合回默认 Bot 并删除其余 Bot。本文仅作多 Bot 阶段的历史记录，现行验收见 `docs/verify/zao-single-bot/report.md`。

- 日期：2026-12-12
- 范围：单管理员保留多 Bot；为管理员自动种入 3 个内置助理（网站/数据库/安全），与默认 Bot 一起出现在「助理工作台」和 Bot 选择器里。
- 结论：**已完成。后端 workspace 全量 `check` 3827 passed / 0 failed（fmt/clippy 通过）；前端沿用现有构建（115 文件 / 2617 测试）；release 重建并真实 E2E 50/50 通过，确认默认 Bot + 网站/数据库/安全 3 个内置助理在「管理 Bot」与「助理工作台」可见。未部署、未 git 提交。**

## 设计

- 「多 Bot」就是**多个助理**：每个 Bot 有自己的会话、记忆、例行任务和云电脑，共享同一个管理员与同一份全局知识库。
- v34 迁移：为所有 `is_admin=1` 的既有账号插入 3 个内置助理；新装由 `bootstrap_admin` 在创建管理员后立即种入。
- id 稳定：`bot_site_{user_id}`、`bot_database_{user_id}`、`bot_security_{user_id}`；`ON CONFLICT DO NOTHING`，重复迁移/启动不会重复创建，也不会把已归档的助理恢复。
- 助理能力：`can_propose=1`，`can_execute_low_risk=0`，`can_execute_dangerous=0`；说明里明确「先只读观察，改动走提案与人工批准」。管理员可在「管理 Bot」里改名、调能力、归档或删除。
- 非管理员历史账号不再种入助理（单管理员产品下没有成员入口）。

## 门禁

- 后端（FRF 全量 `check`）：fmt-check、clippy 通过；workspace **3827 passed / 0 failed**（`panel-core` 270，`panel-server` 1685 + 集成 2/8，其余 crate 既有；忽略项均为既有）。新增：内置助理幂等/归属/归档不复活、v34 只给管理员种入、bootstrap 后 4 个 Bot。
- 前端（FRF，沿用上一构建）：115 文件 / 2617 测试、标准构建 134 文件，`index.html` sha1 `f141a999…`。
- release（FRF）：`panel 1.11.3`，20,534,984 B，sha256 `5c17afc6…78613`。
- 真实 release E2E：**50/50 通过**，新增「内置助理已种入（网站/数据库/安全）」「助理工作台列出内置助理」；「管理 Bot」列表顺序为 默认 Bot → 网站助理 → 数据库助理 → 安全助理；截图 `docs/verify/zao-single-admin/builtin-assistants.png`。

## 残余

- 未部署、未 git 提交。
