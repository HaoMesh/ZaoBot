# ZAO-01W 前端实现初审

- 日期：2026-12-10
- 角色：规划者初审；不是 ZAO-01V 最终集成验收
- 实现报告：Bot 选择/管理、Bot 级会话、显式记忆、Dock 共享、能力展示、provider 下拉
- 结论：**前端实现与收尾通过初审；真实后端联调仍待 ZAO-01V**。默认权限与 provider 错误提示已修复并复验。

## 已核对的证据

- TypeScript：`npx tsc --noEmit` 通过。
- 定向测试：7 个文件、93 项通过；SSE 13 项通过。
- 完整前端：102 个文件、2448 项通过（收尾后）。
- `npm run build` 通过；保留既有 >500 kB chunk 警告。
- 浏览器：隔离 Vite + mock API；最终控制台 0 error / 0 warning。
- 网络：会话列表/详情带 `bot_id`，发送体带 `bot_id`，记忆 PATCH 只提交变更字段。

日志与截图位于 `.claude/zao-browser/`。这些证据证明前端组件与 mock 契约一致，
**不证明**真实 Rust API、迁移、SSE 与权限交集已经通过。

执行纪律偏差：前端执行者在本机 Windows 运行了 npm 测试与构建，不符合“Windows 只编辑、
FRF 构建/测试”的项目纪律。上述数字仅作为实现者自测的辅助证据；ZAO-01V 必须在 FRF 重跑
TypeScript、测试与 build，并以远端结果作为正式门槛。

## 截图审查

已亲自查看：

- `default-bot-1440.png`、`default-bot-final-dark.png`
- `memory-1440.png`、`memory-dark-1440.png`
- `mobile-375.png`、`tablet-960.png`
- `bot-manager-error-dark.png`

观察：

- 375px 无页面级横向滚动，主要操作可达；会话列表使用抽屉。
- 960px 保留会话列；1440px 对话宽度约 881.5px，未因 Bot 工作区明显退步。
- 明暗主题沿用现有 token；记忆与管理弹窗结构清晰，键盘/Esc 行为有测试证据。
- 发现默认仍显示“绕过权限”，并宣传“直接执行”，与默认 Bot 的只读+提案上限不符。
  已修：无存储值时默认“计划”，已有合法偏好（包括 bypass）原样保留；同步空态、Dock、能力边界与权限提示。
- 模型设置页删除 provider 未映射 `provider_in_use`，可能只显示通用 409。
  已修：`ModelsSection` 显示“该模型仍被 Bot 使用，请先在 Bot 管理中清除固定模型选择”，并补测试。

## 已知边界

- Routine 管理 UI 未实现；页面只说明例行任务仅保存定义、不会执行。
- 归档 Bot 通过“管理 Bot → 查看历史”只读访问；直接访问归档 URL 会归一到默认 Bot。
- mock API 不能覆盖真实 SQLite 迁移、跨用户隔离、SSE 停止/重试、provider 删除竞态。
- 上述项目必须由 ZAO-01V 使用真实后端重新验证，不能沿用本报告的 PASS。

## 收尾后再验

- 默认权限与文案不再暗示默认 Bot 可直接执行。
- `provider_in_use` 在模型设置页显示可操作提示。
- 更新后的 1440/375/暗色截图与控制台证据。
- 真实后端 E2E 仍单独验收。

收尾结果：

- `final-default-1440.png`、`final-default-375.png`、`final-default-dark-1440.png` 已亲自查看。
- 默认显示“计划”，副标题明确“实际能力 = 请求模式 ∩ Bot 上限”与“默认 Bot 只观测与提案”。
- 无存储值默认 plan 且不写回；已有 bypass 刷新后仍保留，不被前端静默覆盖。
- 375px 无页面级横向滚动；1440px 会话列 260px、对话 881.5px。
- 最终控制台 0 error / 0 warning；完整前端 102 文件 / 2448 测试通过。
- 以上仍为 mock 后端证据；真实 Rust API、SQLite 迁移与 SSE 必须由 ZAO-01V 验证。
