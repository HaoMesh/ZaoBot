# 知识库验收清单（ZAO-KB）

- 日期：2026-12-11
- 范围：ADR-066；后端 v22 迁移与 `/bots/{id}/knowledge` CRUD；对话注入；`/assistants/knowledge` Web 页。
- 状态：**已通过**（真实 Rust 后端浏览器 E2E 除外，见 `report.md`）。

## 结果

1. ✅ `panel-core` 206 passed（v22 迁移、幂等、数据保留）。
2. ✅ `panel-server --filter bot` 45 passed（所有权 404、invalid_knowledge、PATCH 子集、enabled）。
3. ✅ `panel-bot --filter bot` 5 passed（注入预算、省略提示、转义、安全节位置）。
4. ✅ 本次触碰文件 `tsc --noEmit` 0 错误。
5. ✅ 前端聚焦测试 2 files / 16 tests passed。
6. ✅ 浏览器（mock API）：新建/编辑/启停/删除、Markdown 预览、空状态、375px 无页面级横向溢出（scrollWidth=375）。
7. ✅ 注入边界由 Rust 测试覆盖（仅启用、10 篇/15000 字、省略提示、`<`/`>` 转义、位于 `## 安全` 之前）。
8. ✅ 未修改无关文件；未提交 git；未部署。

## 明确失败条件（均未发生）

- 跨用户读取/修改知识成功（应为 404）。
- 知识内容可提前闭合 `<untrusted_bot_knowledge>` 或改变工具权限。
- Web 页出现假开关、假计数或把 `enabled` 仅存在前端。
- 新增依赖或宿主文件访问。
