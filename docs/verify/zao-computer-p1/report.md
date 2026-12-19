# 云电脑 P1 实施验收记录（历史）

> **2026-12-12：P1.2 共享租约已撤销（ADR-071）。** P1/P1.1 的 process 运行时、配额、查看器代理仍有效；查看器现为 owner-only。下列 per-user/共享描述仅作历史追溯。

- 日期：2026-12-11
- 范围：ADR-069 P1；`computers` 资源、process 运行时、per-user 电脑、面板内原生 noVNC 查看器（WebSocket 代理）。
- 结论：**后端、前端、查看器测试通过；真实面板二进制 ↔ systemd ↔ 原生 RFB 查看器整链 E2E 已通过。E2E 发现的查看器全屏、标准构建门禁与运行目录清理均已修复并验证；共享观看/接管租约随后由 P1.2 补齐（见 `docs/verify/zao-computer-lease/report.md`）。**

## 后端

改动：`crates/core/src/db.rs`（v25）、`crates/server/src/computer_supervisor.rs`（新）、`routes_computers.rs`（新/扩展）、`state.rs`、`lib.rs`、`routes_connectors.rs`、`http_guard.rs`、`Cargo.toml`。

- v25：`computers`（owner、可选 bot、runtime、status、display/mcp/vnc/rfb、connector、allowed_hosts、memory/cpu、VNC 密码密文）、`computer_leases`；`mcp_connectors` 增加 `owner_kind`/`owner_ref`；manual 列表隐藏自动连接器，按 id 的 detail/test/tools/grants 仍可用。
- `ComputerSupervisor`：端口/display 分配、每用户 3/整机 8 配额、自动连接器（bearer token 加密）、Bot grant 改绑、start/stop/restart/status、`viewer_password`、`reconcile` 方法；CPUQuota 由 cpus 换算并 clamp。
- `ProcessRuntime`：固定 argv 的 `systemd-run`/`systemctl`；0600 env 文件；预检 user/worker/node；20s 健康轮询；`PrivateTmp`、`ProtectSystem=strict`、`ProtectHome=read-only`、`NoNewPrivileges`、`MemoryMax`、`CPUQuota`、`TasksMax`、`KillMode=control-group`。
- 路由：computers CRUD/start/stop/restart/viewer/viewer-password；owner scope；审计；viewer 302 到 `/assistants/apps?tab=computer&view={id}`。
- 查看器只保留 **WebSocket 代理** `/computers/{id}/vnc/websockify`（长组，无 30s 超时）；静态 noVNC 代理已删除，避免同源第三方脚本。CSP `connect-src 'self' ws: wss:`。
- 测试：`panel-core` 217、`--filter computer` 20、`--filter viewer` 4、`--filter connector` 9、`--filter csp` 8；fmt-check、clippy 通过。

## 前端

- `lib/agent/computers.ts`、`pages/bot/computer.tsx`：电脑列表/空态、新建（绑定 Bot、域名白名单、内存/CPU）、详情（启停/重启、工具 allow、Bot 授权、删除、查看密码）；启动后自动测试连接器。
- `pages/bot/computer-viewer.tsx`：`@novnc/novnc@1.6.0` RFB 原生客户端，自动取查看密码，连接 `ws(s)://{host}/api/computers/{id}/vnc/websockify`；`createPortal` 到 `document.body` 的全屏层（规避祖先 transform 包含块）、连接/错误/重连、断开清理；无内联脚本。
- Vite 配置加入 noVNC CJS 顶层 await 的转换（H.264 检测异步回填）；生产构建通过。
- 构建门禁：清理 FRF 远端 `web-next` 62 个历史残留文件（sonner/files/playbooks）后，远端与本地 checksum 一致；`npx tsc --noEmit` 退出 0；`npm run build` 通过（2799 modules，12.52s）；14 个文件 / 424 tests 通过。
- 测试：computer/apps/viewer 27 项 + 此前 computer/apps/skills/connectors 32 项；portal 全屏在 1440×900/375×812 实测 rect 覆盖整个视口。

## 真实 systemd 手工 E2E（FRF）

- 创建 `zao-computer` 系统用户；部署 worker 到 `/opt/zao/workers/browser`。
- env 文件 `/run/zao/computers/cmp_e2e.env` 0600；`systemd-run` 完整加固参数启动。
- 结果：unit active；`/health` desktop true；MCP `browser_open https://www.iana.org/` 成功；`xwininfo` 看到 1279×799 Chromium 窗口；`CPUQuotaPerSecUSec=1s`、`MemoryMax=1073741824`、`TasksMax=512`；`systemctl stop` 后 unit inactive、8811/6111/5911 全部释放、无 Xvfb/server.mjs 残留。
- 说明：首次完整加固启动出现过一次 Chromium core dump（随后同样参数重跑成功）；属于一次未复现的瞬态，面板 start 失败可由用户重试。手工停止后 env 文件由人工删除（supervisor 会删除）。

## P1.1 空闲停止与 reconcile

- `HealthProbe` 改为返回 `HealthStatus { healthy, active_contexts }`；`HttpHealthProbe` 解析 worker `/health` 的 `activeContexts`。
- 查看器 WS 连接用 guard 计数（`viewer_connected/disconnected`）；连接期间不自动停止。
- `PANEL_COMPUTER_IDLE_SECS`（默认 1800，0 禁用）；`reaper_tick` 同步 running/starting/stopping 状态，starting 超过 300s 置 error，stopping 且单元不活跃落 stopped；running 且无 viewer、activeContexts=0、空闲超时则自动 stop（审计 `computer_auto_stopped`）。
- `serve()` 启动 `spawn_reaper`：首轮 30s，之后每 60s；错误只 warn。
- 测试：`--filter computer` 28 passed（含运行目录清理）、`--filter viewer` 5 passed；fmt-check、`clippy -p panel-server`、`clippy -p panel-cli` 通过。
- 说明：idle 判定先看时间戳，过期后才探测 health；health 不可达按 contexts=0；stop 前持 `op_gate` 复查 viewer/最新行，仍有极小竞态窗口。

## 真实整链 E2E（2026-12-11）

- 前端构建：`npx vite build` 12.71s；标准 `npm run build` 被既有 tsc 错误阻塞（sonner/files/playbooks），已另开修复。
- release：`panel 1.11.3`，19,195,432 B；二进制嵌入新前端（`curl /` 的 index sha256 与本地一致）。
- 面板以 root + `PANEL_COMPUTER_*` 启动，端口 20092；API 健康、登录、`/api/computers` 正常。
- UI 新建「E2E 云电脑」→ 启动：unit active，CGroup 含 node/Xvfb `:120`/fluxbox/x11vnc/websockify/chromium；env 600 root；Memory 240MB/1G、Tasks 127/512。
- MCP：initialize 200；`browser_open https://www.iana.org/` 200，title 正确；health `activeContexts:1`。
- 查看器：新标签，状态「已连接」，canvas 1280×800、颜色采样 491；`xwininfo` 可见 Chromium 窗口；截图 `docs/verify/zao-computer-p1/e2e-viewer.jpg`。
- `browser_close` → `activeContexts:0`；关闭查看器。
- 空闲：status running→stopped；审计 `computer_auto_stopped` detail `reason=idle idle_secs=60`，与 last_active 相差 73s；连接器 disabled/untested；unit inactive；端口/进程/env 清理。
- 审计 `computer_viewer_opened` 2 条（GET + WS 握手）；面板日志无 panic/ERROR/500。
- **E2E 发现的缺陷（均已修复）**：
  1. 查看器 fixed 层受祖先 `.panel-enter` 残留 transform 影响，实际 rect 772×331，未全屏。已改为 `createPortal` 到 `document.body`；Vite+mock 实测 1440×900 rect `(0,0,1440,900)`、375×812 rect `(0,0,375,812)`、`parentElement===body`、关闭后 portal 移除；截图 `viewer-1440.png`、`viewer-375.png`。
  2. 标准 `npm run build` 被 tsc 错误阻塞。根因是 FRF 远端 `web-next` 残留 62 个本地不存在的旧文件（sonner/files/playbooks），`devbox.py sync` 不清理 web-next。已清理远端，远端与本地 530 个文件 checksum 一致；`npx tsc --noEmit` 退出 0；`npm run build` 通过（2799 modules，12.52s）；14 个前端文件 / 424 tests 通过。构建产物已回拉 `crates/server/web/next`。
  3. stop 后保留空的 `/run/zao/computers/{id}` 目录（已修复：stop/delete 只清理该 id 的非符号链接空目录，非递归；测试 `process_runtime_stop_removes_only_its_run_dir`、`delete_cleans_up_leftover_run_dir_for_stopped_computer`；`--filter computer` 28 passed）。
- 说明：真实整链 E2E 在查看器全屏修复前执行；修复几何已用 mock 视口验证，后端/WS/RFB 链路未变，未再次重建二进制复跑整链。
- 测试面板与单元/端口/临时数据已清理；`zao-computer` 用户与 worker 保留。

## 未完成 / 风险

1. **整链 E2E 已通过**（见上）；查看器全屏布局、构建门禁与运行目录清理均已修复并验证（全屏用 mock 视口验证；未再次重建二进制复跑整链）。
2. **共享观看/接管租约**：面板账号管理已由 ADR-070 补齐；P1.2 已实现 owner viewer/controller 租约、controller 独占、服务端 viewer 输入过滤与共享 UI，验收 `docs/verify/zao-computer-lease/report.md`。
3. 原生 RFB 浏览器 E2E 已通过（真实面板查看器 canvas 非空）；单元测试仍用 mock RFB。
4. `connect-src` 放开 `ws: wss:` 是为原生查看器；后续可收窄到同源 WebSocket。
5. noVNC 1.6.0 npm 包的顶层 await workaround 需在升级时复查。
6. P2 rootless Podman、每 Bot 独立电脑、远程机器桌面未实施。
7. 未提交 git，未部署。

## 截图

- `docs/verify/zao-computer-p1/computer-list.jpg`（云电脑列表）
- `docs/verify/zao-computer-p1/e2e-viewer.jpg`（真实整链 E2E，全屏修复前）
- `docs/verify/zao-computer-p1/viewer-1440.png`、`viewer-375.png`（portal 全屏验证）
