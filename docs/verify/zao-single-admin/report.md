# 单管理员方向回滚验收记录

- 日期：2026-12-12
- 范围：ADR-071；移除面板成员账号（`/accounts`、设置 › 成员）与云电脑共享租约（leases、viewer-access、共享链接、viewer/controller 模式、服务端 RFB 输入过滤）；查看器恢复 owner-only。保留管理员自有设备（设置 › 设备、`/api/v1`，ZAO-03）、例行任务/通知、连接器健康、浏览器 worker、process/P2 rootless Podman 运行时。
- 结论：**后端全量 `check`、前端全量测试/标准构建、最终 release 单管理员 E2E 均通过；成员账号与共享租约无 API/UI 入口，设备页与 owner-only 查看器保留。未部署、未 git 提交。**

## 代码回滚

### 后端

- 删除 `crates/server/src/routes_accounts.rs` 及全部 `/accounts` 路由注册、账号路由测试。
- `crates/server/src/lib.rs` 移除 `/accounts`、`/computers/{id}/leases`、`/computers/{id}/viewer-access`。
- `crates/server/src/routes_computers.rs` 删除 lease/viewer-access handlers、lease 校验、viewer RFB 只读过滤；`viewer`/`viewer-password`/WS 统一用 owner 查询，跨用户/不存在 404。
- 保留兼容层但无 API/UI：`users.is_admin/disabled`、`computer_leases` 表及 core DB 方法；单管理员登录、CLI `panel passwd`、设备配对/`/api/v1`、P2 Podman 未改。
- 新增路由测试：退役账号/租约/`viewer-access` 路由 404；owner viewer 302、viewer-password 200，跨用户 404。

### 前端

- 删除设置 › 成员页、`lib/accounts.ts` 与对应测试；设置页签固定为 账户/设备/API/面板/安全/备份/系统。
- 删除云电脑共享对话框、分享链接、租约查询/撤销、lease/viewer-access 类型与 API。
- 查看器只使用 owner 的电脑详情与 viewer-password；移除 mode/viewOnly/resizeSession 分支。
- 设备页、通知、连接器、运行时选择保留。

### 对话交互（shadcn AI Elements）

- 新增 `web-next/src/components/ui/input-group.tsx` 与 `item.tsx`（shadcn registry 源码，`cn` 改为仓库 `@/lib/utils`）。
- 对话输入改为 `InputGroup` + `InputGroupTextarea` + 输入区语音/发送/停止按钮；首个 token 到达前显示 `TraceLine status="running"` 的「正在思考」，文本到达即消失。
- 工具调用待批准改用 `Item` + `ItemActions` 的确认结构；仍使用 `MessageScroller`/`Message`/`Bubble`/`Trace`/`Marker`/`CodeBlock`，未手写滚动或气泡。

## 门禁

- 后端（FRF 全量 `check`）：`fmt-check` 通过、`clippy --all-targets -D warnings` 通过；workspace **3812 passed / 0 failed**（其中 `panel-server` 1676 + 集成 10/8，`panel-core` 264，`panel-cli` 36；忽略项均为既有）。
- 前端（FRF）：`tsc` 通过；全量 `vitest` 116 文件 / 2626 测试通过；标准构建 140 文件，`index.html` sha1 `c4b0d164…`。
- 最终 release（FRF）：`cargo build --release -p panel-cli` 221.9s，`panel 1.11.3` 20,484,168 B，sha256 `060dbd3d…8f24`；release 内嵌前端为上述构建产物。
- 真实 E2E：**19/19 通过**（最终 release，临时 data_dir `/tmp/zao-single-*`、端口 20103；结束清理进程/端口/目录）。
- 后续：同一脚本已扩展到 40 项（375 视口、会话云电脑），最新结果见 `docs/verify/zao-session-computer/report.md`。

## 真实单管理员 E2E

- 脚本：`.claude/zao-real/single_admin_acceptance.mjs`，连接 FRF 临时 release 实例（独立 data_dir/端口），结束后停止进程并删除临时目录。
- 覆盖：admin 登录、设置七档无成员且 `?tab=members` 回落、`/api/accounts` GET/POST 404、`/api/v1/devices` 保留、创建/列出/删除云电脑、owner viewer-password 200、leases/viewer-access 404、云电脑页无共享/租约/仅观看入口、无页面异常。
- 结果：**19/19 PASS**。设置页签为账户/设备/API/面板/安全/备份/系统；`?tab=members` 回落账户且不渲染成员内容；`/api/accounts` GET/POST 404；`/api/v1/devices` 200；云电脑创建/列表/删除与 owner viewer-password 200；leases 与 viewer-access 四种请求全部 404；云电脑页无共享/租约/仅观看；无页面异常与 console error。截图见 `settings-tabs.png`、`computer-tab.png`。

## 残余

- `computer_leases` 表、账号列与 core 方法作为未使用兼容层保留；没有路由/UI 入口。
- 单管理员下无法通过真实 HTTP 构造“第二个管理员”做跨用户 E2E；owner-only 跨用户 404 由后端路由测试覆盖。
- 未部署、未 git 提交。
