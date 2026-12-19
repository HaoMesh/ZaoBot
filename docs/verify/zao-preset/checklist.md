# 预设验收清单（ZAO-PRESET）

- 日期：2026-12-11
- 范围：ADR-067；后端 v23 `bot_presets` 与 `/presets` CRUD；应用页预设标签（`/assistants/apps?tab=presets`，旧路径重定向）；Bot 管理弹窗载入预设。
- 状态：**已通过**（真实 Rust 后端浏览器 E2E 除外，见 `report.md`）。

## 结果

1. ✅ `panel-core` 208 passed（v23 迁移、幂等、数据保留）。
2. ✅ `panel-server --filter preset` 4 passed（跨用户 404、invalid_preset、PATCH 子集、30 条上限）。
3. ✅ `fmt-check` 通过。
4. ✅ 本次触碰文件 `tsc --noEmit` 0 错误。
5. ✅ 前端聚焦测试 3 files / 17 tests passed。
6. ✅ 浏览器（mock API）：新建/编辑/删除预设、空状态；Bot 管理选择预设后指令被填入；375px 无页面级横向溢出；无失败请求。
7. ✅ 预设不携带/改变 capabilities 与 limits（后端响应无该字段，前端测试断言）。

## 明确失败条件（均未发生）

- 跨用户读取/修改预设成功（应为 404）。
- 预设被当作能力授权，或应用预设直接提升权限。
- 页面出现假开关、假计数或仅前端持久化。
- 新增依赖或宿主文件访问。
