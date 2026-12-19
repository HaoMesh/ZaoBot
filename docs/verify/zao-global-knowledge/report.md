# 全局知识库验收记录

- 日期：2026-12-12
- 范围：知识库从「按 Bot 隔离」改为「管理员全局共用」，所有 Bot 读取同一份文档；v33 迁移、`/api/knowledge`、提示词区块、前端页面。
- 结论：**已完成。后端 `panel-core` 268 / `panel-server` 1685（含集成）/ `panel-bot` 45 / `panel-cli` 36，fmt 与 clippy 通过；前端 115 文件 / 2617 测试与标准构建通过；release 1.11.3（20,531,112 B）重建并跑真实 E2E 48/48 通过（含知识库全局 API 与旧路由 404）。未部署、未 git 提交。**

## 设计

- v33 `knowledge_documents`（`id,user_id,title,content,enabled,created_at,updated_at`），按用户归属，不再有 `bot_id`；单用户最多 50 篇。
- 旧的 `bot_knowledge` 数据在迁移时按原 id 复制到全局表，旧表保留为休眠兼容层，不再有路由/UI。
- API：`GET/POST /api/knowledge`、`PATCH/DELETE /api/knowledge/{id}`；旧的 `/api/bots/{id}/knowledge` 已移除（404）。
- 对话注入：所有 Bot 都只注入已启用文档（≤10 篇 / 15000 字）；提示词区块标题改为「知识库（所有 Bot 共用）」，标签 `<untrusted_knowledge>`，其余安全语义不变（转义、位于安全规则之前、不扩大权限）。
- 前端：知识库页去掉 Bot 选择器与「当前 Bot」文案，明确「全局共用」。

## 门禁

- 前端（Windows 局部）：`tsc` 通过；知识库页 / 技能页 / 外壳 **28 测试**通过；全量测试通过。
- 后端（FRF）：`panel-core` 268 / `panel-server` 1685（1 ignored，含集成 2/8）/ `panel-bot` 45，共 **2008 passed / 0 failed**；`panel-cli` 36 通过；`fmt-check` 与 clippy 通过（fmt 修正了 `routes_knowledge.rs` 与 `db.rs` 的换行）。
- 前端（FRF）：`tsc` 通过；全量 **115 文件 / 2617 测试**通过；标准构建 **134 文件**，`index.html` sha1 `b537aadd…`。
- release（FRF）：`panel 1.11.3`，20,531,112 B，sha256 `413625fb…1bf09`。
- 真实 release E2E：**48/48 通过**，新增「知识库页无 Bot 选择器」「说明全局共用」「旧 `/api/bots/{id}/knowledge` 404」「创建/停用/列表/删除全局知识文档」「响应不含 bot_id」；截图 `docs/verify/zao-single-admin/knowledge-global.png`。其余单管理员/会话电脑检查同前。

## 后续：Bot 选择器文案澄清（同日）

单管理员确认后，用户误以为「选择 Bot」是成员账号入口。产品决定保留管理员自己的多 Bot（ADR-071 明确单管理员不削弱多 Bot），只澄清文案：

- Bot 下拉增加「你的 Bot（管理员自己的助手）」标题；
- 无当前 Bot 时的回退文案由「选择 Bot」改为「选择你的 Bot」；
- 「管理 Bot」说明改为「这里管理的是你（管理员）自己的 Bot，不涉及成员账号或其他用户」；
- 记忆/例行任务页说明补充「Bot 都属于你本人」；
- 使用手册补充单管理员 ≠ 单 Bot 的说明。

复跑：前端全量 115 文件 / 2617 测试、标准构建（index sha1 `f141a999…`）与 release 重建通过；真实 E2E 48/48 通过；新 release `panel 1.11.3`，20,531,112 B，sha256 `b188cfb1…`。

## 残余

- 未部署、未 git 提交。
