# M21-01 一键安装 Nginx（受控运行时扩展）

> 路线图 M21：白名单内的受控包安装。Docker / PHP / Node 已有；本任务加 **Nginx**，因为站点功能依赖它。
> 只装不删、不跑远程脚本、不加第三方仓库；配方是代码里的固定 argv 表。

## 后端（`crates/playbook/src/runtimes.rs`、`actions.rs`、builtin 剧本、`crates/server/src/routes_runtimes.rs`）

1. `Runtime` 加 `Nginx`：
   - `as_str="nginx"`、`label="Nginx"`、`playbook="runtime_nginx"`、`parse` 接受 `nginx`；`ALL` 四个。
   - `recipe`：Debian/Ubuntu `apt-get install -y --no-install-recommends nginx`；RHEL `dnf install -y nginx`；未知发行版拒绝。只装包，不删/不升级。
   - 可选步骤 `systemctl enable --now nginx`（失败只警告，不把安装判失败；说明「配置已有错误时可能启动失败」）。
   - 验证：`nginx -v`（stderr 输出）只记版本/警告，不因输出到 stderr 判失败；如命令不可用则失败。
   - `installable`：Debian/Ubuntu/RHEL supported，notes；无版本选择。
2. `probe_status` 加 `nginx: NginxStatus { installed, version, running, notes }`：
   - `nginx -v` 解析 `nginx/1.24.0`；`systemctl is-active nginx`（active/inactive/失败只 note）；非 root 下 200 + 空状态。
   - `routes_runtimes` 响应 items 加 nginx；`runtime_status` 动作同样返回。
3. 内置剧本 `runtime_nginx.yaml`（与 runtime_docker 同构，参数为空，danger 按现有安装剧本；`runtime_install` 执行）。
4. 测试：Debian/RHEL 配方 argv（无 remove/upgrade/sh/curl）、未知发行版拒绝、服务启动可选、probe 解析 active/inactive/未安装、API items 含 nginx、runtime_status。

## 前端（`web-next/src/lib/apps.ts`、`pages/apps/runtimes-section.tsx`、测试）

1. `RuntimeId` 加 `'nginx'`；`NginxStatus` 类型；`RUNTIME_COPY` 文案；`runtimeSummary` 已装/运行/未运行；`runtimeInstallRequest` 映射 `runtime_nginx`。
2. 卡片：图标用 `GlobeIcon`/`ServerIcon`；说明「站点页需要 Nginx；安装只来自发行版仓库，可选启动服务」；状态点、版本、安装按钮与现有 Docker/PHP/Node 一致；375 布局不溢出。
3. 安装对话框复用现有预演/确认流程，显示将执行命令与新增包；不得出现「启动服务」以外的系统写入。
4. 测试：RuntimeId 四段、summary、安装请求、预演文案、未知发行版 reason、375 类名；不伪造 nginx 状态。

## 验收（局部，L3 前）

```bash
python scripts/devbox.py test -p zaobot-playbook --filter runtime
python scripts/devbox.py test -p zaobot-server --filter runtim
cd web-next && npx tsc --noEmit && npx vitest run src/pages/apps src/lib/apps.test.ts
```

不跑全量/构建/冒烟；不改数据库/证书/站点/文件线；真实安装留给 L3 的容器矩阵（不装宿主）。

## 发布说明（下版）

- 运行环境新增 Nginx：来自发行版仓库，安装前预演命令与包；可选启动服务；不执行远程脚本、不加第三方仓库、不删除/升级现有包。
- Debian/Ubuntu 包名 `nginx`；RHEL 包名 `nginx`；未知发行版不提供安装。