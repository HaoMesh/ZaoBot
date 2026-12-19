# 云电脑 P2：rootless Podman 运行时验收记录

- 日期：2026-12-12
- 范围：ADR-069 P2；`PodmanRuntime`、运行时路由、Dockerfile/镜像、专用 `zao-box`/subuid、systemd-run 加固、资源限额、前端运行时选择。
- 结论：**Rust 全量 server 1694/0、CLI 36/0、fmt/clippy；前端全量 2631/2631、标准构建 140 文件；release `build --fresh` 与真实 rootless Podman 冒烟均通过。未部署、未 git 提交。**

## 实现

- `crates/server/src/computer_supervisor.rs`：`RuntimeKind`、`ComputerSpec.runtime`、trait stop/is_active 显式 runtime；新增 `PodmanRuntimeConfig/PodmanRuntime/RuntimeRouter`、podman 固定 argv/env/preflight/stop；process 行为不变。
- Rootless：专用 `zao-box` + `/etc/subuid`/`subgid`（300000:65536）、`systemd-run --uid/--gid`、`podman run --rm --pull=never --network=slirp4netns`；host 仅发布 `127.0.0.1:{mcp}`/`127.0.0.1:{vnc}`；容器内 worker bind 0.0.0.0（仅容器网络）、x11vnc 仍 localhost。
- 容器加固：`--read-only`、tmpfs `/tmp,/run,/home/zao`、`--user=1001:1001`、`--cap-drop=ALL`、`no-new-privileges`、`--memory/--cpus/--pids-limit`；systemd-run MemoryMax/CPUQuota/TasksMax/ProtectSystem/ProtectHome/NoNewPrivileges/PrivateTmp/Delegate=yes/DelegateSubgroup=init/KillMode。
- 关键 cgroup 修复：rootless cgroupfs 需要 `DelegateSubgroup=init` + `podman --cgroup-parent=/system.slice/{unit}.service`，限额才在 unit/leaf 同时生效。
- Secrets 仅经 0600 `EnvironmentFile` → `podman --env NAME` 继承，不进入 argv/日志；stop 幂等清理 unit/容器/env/该 id 运行目录。
- `workers/browser/Dockerfile`/`.dockerignore`/`build-image.sh`：Node 24 + Chromium + Xvfb/fluxbox/x11vnc/websockify/noVNC + worker，非 root uid 1001；固定 tag，脚本写 `image.lock` digest；README 安装/升级说明。
- `routes_computers.rs` 接受 `process|podman`（默认 process）；`state.rs` 生产使用 `RuntimeRouter::from_env()`。
- 前端：新建对话框运行时选择（进程/容器）、容器说明与 preflight hint；`computer.test.tsx` 18 项通过。最终 FRF：`tsc` 0（50s）、全量 `npm test` 116 文件 **2631/2631**（68.18s）、标准构建 45s（vite 14.12s），140 文件 / index `7076cc6f…` 本地/远端 sha1 一致；产物含「rootless Podman」文案。全量前两次在高负载下有 ssh/waf 超时，隔离重跑 212/212、第三次全量 2631/2631，确认非生产缺陷。

## 测试（FRF）

```
panel-server（全量）            1694 passed / 0 failed（含 39 个 computer、7 viewer、12 connector）
panel-cli                       36 passed / 0 failed
fmt-check / clippy(core/server/cli) 通过
```

- P2 单元/API：podman argv/env/preflight/start/stop/router + process 回归。
- 前端全量/标准构建：回填中。

## 真实 rootless Podman E2E（FRF）

- 宿主：Debian 13、Podman 5.4.2、runc 1.3.6；安装 `podman uidmap slirp4netns crun`，创建 `zao-box` (uid 995/gid 981) 与 subuid/gid；未改其它用户/服务；镜像 digest `d6420566…ee20`。
- 面板 release 1.11.3 配置 `PANEL_PODMAN_IMAGE/_DIGEST` 启动：
  - 创建 podman 电脑 → running；env 0600；worker `/health` desktop true；MCP `browser_open https://www.iana.org/` 成功。
  - `podman inspect`：user 1001:1001、readonly、no-new-privileges、slirp4netns、Memory 1G、NanoCpus 1、PidsLimit 512、privileged=false、Mounts=0、tmpfs 3、端口仅 127.0.0.1。
  - 容器内 17 进程，宿主 uid 301000（映射 1001），CapEff=0，无 docker/podman socket。
  - unit/cgroup 限额生效；仅回环发布（局域网访问 MCP/VNC 000），noVNC 本机正常。
  - 两台 podman 电脑端口互异、并存；停 A 后 unit/容器/env/运行目录/端口清理，B 不受影响；process 回归通过。
- 清理：无残留 unit/容器/端口；保留 zao-box/subuid/podman/镜像供复验。

## 最终 release 与冒烟（2026-12-12）

- `build --fresh` 232.8s，`panel 1.11.3` 20,590,440 B（sha256 `06137547…`）；`GET /` 内容 sha1 `7076cc6f…` 与本地/远端 `crates/server/web/next/index.html` 一致，P2 运行时选择已嵌入。
- 临时 data_dir/端口 20102：创建 `runtime=podman` → running；`/health` desktop true；MCP `browser_open https://www.iana.org/` 成功；`podman inspect` user 1001:1001、readonly、no-new-privileges、Mounts=0、Memory 1G、NanoCpus 1、PidsLimit 512、端口仅 127.0.0.1:{8800,6081}；17 个容器进程非 root、CapEff=0、无 docker/podman socket。
- 停止后 unit inactive、容器/env/运行目录删除、端口释放；`zao-computer-*` unit 0、zao-box 容器 0、临时数据/脚本清理。
- 保留宿主前置：zao-box/subuid 300000:65536、podman/uidmap/slirp4netns/crun、镜像 digest `d6420566…`。

## 残余风险

1. 需 systemd ≥254（DelegateSubgroup）；preflight 提示；验证平台 Debian 13/Podman 5.4.2/runc。
2. 该 cgroup 布局下 `podman exec` 因 leaf cgroup 权限失败；面板不使用 exec，容器内无终端。
3. 容器内 Chromium 使用 `BROWSER_NO_SANDBOX=1`（受控镜像兜底），降低 Chromium 自身沙箱。
4. `/home/zao` tmpfs 1777（Podman tmpfs 不接受 uid/gid），仅在容器命名空间。
5. digest 是构建机本地镜像 ID；`image.lock` 未提交，升级需显式重建/更新 digest/停止后重启。
6. 前端运行时选择已通过全量测试/标准构建并嵌入最终二进制；未做真实浏览器 UI 点击/截图验收。未部署、未 git 提交。
