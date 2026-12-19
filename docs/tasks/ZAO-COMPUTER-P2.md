# ZAO-COMPUTER-P2：rootless Podman 运行时（任务书）

- 日期：2026-12-12
- 状态：**已实现并验收（真实 rootless Podman E2E + 最终 release 冒烟通过；`docs/verify/zao-computer-p2/report.md`）；未部署**
- 依据：`docs/ADR-069-云电脑资源与多用户编排.md` P2；P1 process 运行时已验收；P1.2 共享租约已撤销（ADR-071）。
- 目标：在保留 process 运行时的同时，增加 rootless Podman 运行时；容器内跑同一个 browser/desktop worker，不挂载宿主目录/socket，非 root、限额、按需启停、停止即清理。

## 运行时决策

- 新增 `PodmanRuntime`（实现现有 `ComputerRuntime` 或经运行时路由分发），专用系统用户 `zao-box` + `/etc/subuid`/`/etc/subgid`；面板以 root 通过 `systemd-run --uid=zao-box --gid=zao-box` 启动 `podman run`。
- 镜像 `workers/browser/Dockerfile`：Node 24 + Chromium + Xvfb/fluxbox/x11vnc/websockify/noVNC + worker；镜像内非 root 用户；固定 tag + 构建后记录 digest，配置可选 `ZAOBOT_PODMAN_IMAGE_DIGEST` 校验。
- `podman run --rm --pull=never --network=slirp4netns --publish 127.0.0.1:{mcp}:{mcp} --publish 127.0.0.1:{vnc}:{vnc}`；**不挂载任何宿主目录/socket**；容器内 worker `BROWSER_BIND=0.0.0.0`、VNC websockify bind `0.0.0.0`（仅容器网络，host 只发布回环）；RFB 仍只回环容器内。
- 容器：`--read-only`，`/tmp`、`/run`、`/home/zao` tmpfs；`--cap-drop=ALL`、`--security-opt no-new-privileges`、非 root user；`--memory`、`--cpus`、`--pids-limit`；systemd-run 再加 MemoryMax/CPUQuota/TasksMax、ProtectSystem/ProtectHome/NoNewPrivileges。
- process 运行时行为不变；`computers.runtime` 已允许 `process|podman`，**无需迁移**；创建 API 接受 podman，启动前 preflight（用户/subuid/podman/镜像/digest），缺失返回 `computer_runtime_unavailable` + hint。
- 整机配额、端口/显示分配、连接器、reaper、owner-only 查看器逻辑复用；container 与 process 使用同一 unit 命名和 stop 清理。
- 镜像升级/回滚：显式重建/切换 tag+digest，停止后重启生效；不做自动更新。

## 前端

- 新建云电脑增加运行时选择（进程 / 容器），容器项说明 rootless Podman、镜像由管理员安装、启动前预检；已有详情显示运行时。
- 失败展示 preflight hint；不暴露镜像 digest/宿主路径；375 不溢出。

## 非目标

- 不自动为每个 Bot 常驻创建电脑；仍按用户/手动创建。
- 不引入 Kubernetes/Compose/镜像仓库登录；不挂载 Docker socket；不做 microVM。
- 不改变 process 运行时、owner-only 查看器/连接器语义；不恢复共享租约。

## 验收

- 单测：podman argv/env 固定、runtime 路由、preflight 错误、创建 API runtime、stop/is_active/health、无宿主挂载/socket、限额字段。
- 前端 runtime 选择与错误提示测试。
- FRF 真实 E2E（安装/构建条件满足时）：创建 podman 电脑→启动→health/MCP `browser_open`→检查非 root、无 mounts/socket、内存/CPU/PIDs；查看器；停止后容器/端口/临时数据清理；两台电脑互不影响；process 回归。
- 若宿主 rootless Podman 条件不满足，明确报告阻塞点与已完成单测，不伪称通过。
