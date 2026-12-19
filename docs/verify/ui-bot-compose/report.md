# 单 Bot 工作台与 Compose 编辑 UI 验收

- 日期：2026-12-13
- 反馈来源：用户截图（助理工作台「Bot 设置」重复入口；新建 Compose 只有 textarea、没有 `.env`）
- 结论：**已完成，未部署**。前端 `tsc`、110 文件 / 2528 测试、标准构建通过；后端全量 `check` 3747 tests 通过；真实预览实例逐页操作通过。

## 产品方向记录

用户明确方向：**Bot 管理服务器，Web 面板既是 Bot 管理端，也是服务器的全方面监控/资产视图**（文件、软件、应用、运行状态都要能看清并可直接操作）。本轮只处理截图里的两个具体缺口，未扩展新的资产/监控模块。

## 1. 单 Bot 模式不再有第二层“Bot 设置”

- 助理工作台页头移除「Bot 设置」，底部 Bot 区块移除「管理 Bot」；两个入口原本都打开同一个单 Bot 列表弹窗，再点一次「编辑」，多一层且无意义。
- Bot 卡片保留唯一的「编辑」入口，直接把该 Bot 的编辑表单打开（`BotManager` 新增 `bot` 属性，跳过列表层）。
- 保留内部列表模式仅作无 Bot 时的兜底；页面不再暴露。
- 空态改为「刷新」，不再引导打开设置。

验证：真实预览中页面上 `Bot 设置` 与 `管理 Bot` 按钮数量均为 0；点「编辑」直接出现「编辑 Bot」弹窗，没有中间列表弹窗。截图 `dist/verify/ui/bot-direct-edit.png`、`assistants-single-bot.png`。

## 2. Compose 新建/编辑使用文件页同一编辑器，并支持 `.env`

- 新增 `web-next/src/pages/containers/compose-project-dialog.tsx`：
  - `compose.yaml` 使用 CodeMirror（YAML 高亮、行号、与文件页相同的主题/换行偏好）。
  - `.env` 使用 CodeMirror 纯文本，行格式前端校验（`envContentError`）。
  - 创建与编辑共用同一表单；编辑模式项目名只读，初始内容来自 `GET /compose/projects/{name}/config`。
- 「新建编排」与「快速部署」的职责不变；新表单通过 `composeDeployParams` 传递 `env_content`，`.env` 内容不会出现在确认框、toast、运行报告或审计里。
- 编排工作台右侧配置面板新增「编辑配置」：仅面板纳管、文件存在且非软链、非多配置文件、非过大时出现；外部项目保持只读。
- 编辑保存走既有 `compose_apply`（写 compose.yaml/.env + pull + up -d），成功后刷新项目列表、容器与配置。
- `.env` 清空：编辑模式下若原文件非空，禁止直接清空并提示到文件页删除，避免“看起来删了、实际旧值还在”。
- 编辑器内核从 `pages/files/` 移到 `components/editor/`（codemirror-editor / languages / settings / find），满足分层守卫 `pages 互引` 禁止规则；文件页、容器页共用同一实现。

验证：真实预览中选中 `demo` 项目 → 编辑配置，编辑器预填 compose 与 `.env`；`ShadowRoot` 文本确认包含 `nginx:1.27` 与 `TZ=Asia/Shanghai`。截图 `dist/verify/ui/compose-edit.png`、`compose-create.png`。

## 3. 助理工作台整页移除

- 用户确认单 Bot 模式下工作台仍与 Bot 页/侧栏重复。移除 `pages/bot/assistants.tsx` 与导航「助理」入口。
- `/assistants` 保留在 clean URL 白名单，客户端 **302 式重定向** 到 `/bot`（书签可用）；`/assistants/apps`、`/assistants/knowledge` 不变。
- Bot 组的页签入口（能做什么 / 记忆 / 例行任务 / 设置）改挂在「对话」之后，不再依赖助理页做导航锚点。
- 工作台原摘要去向：待批准 → `/approvals`，定时任务 → `/timers` 或 Bot 的例行任务页签，最近运行 → `/logs`；Bot 编辑 → `/bot?tab=settings`。
- 路由表仍为 28 条（`/assistants` 为隐藏重定向）；相关路由/导航/App 测试通过。

## 门禁

- `npm test`：**110 文件 / 2528 tests 通过**（删掉助理工作台后少 1 文件 / 5 测试）
- `tsc --noEmit`：通过
- `npm run build`：通过（产物进 `crates/server/web/next`）
- `python scripts/devbox.py check`：fmt / clippy / **3747 tests 通过**

## 预览

- 在 FRF 启动 host 预览（`/tmp/zaobot-preview`，HTTP 20090），用真实 Chrome 登录并逐页操作。
- 验证后已停止预览并删除 `/tmp/zaobot-preview`。
- 当前 139 仍运行已部署的 1.11.4，不包含本轮 UI 改动；下次打包/部署生效。
