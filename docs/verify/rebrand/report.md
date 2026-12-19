# 品牌与标识收口（ZaoBot / Bot）

日期：2026-12-13

## 结论

对外品牌统一为 **ZaoBot**，用户可见助手统一称 **Bot**。技术标识全部切换：crate、API、页面路由、二进制、systemd 服务名、再认证请求头、数据目录/数据库/系统用户、环境变量与 nginx 标记均按 ZaoBot 收口，不保留旧名兼容层。

## 范围

- Web：标题、登录页、外壳品牌、favicon、设置组、服务标签 `Panel` → `ZaoBot`。
- 用户可见 Assistant：`Agent` → `Bot`（对话栏、设置、体检、能力目录、权限提示、审批文案）。
- Settings section `Agent` → `Bot`。
- TOTP issuer、MCP 说明、Webhook `panel` 值、OpenAPI 标题、CLI `--version/--help`：`ZaoBot`。
- `crates/agent` → `crates/bot`；Cargo 包 `panel-agent` → `panel-bot`。
- API `/api/agent/*` → `/api/bot/*`；前端页面 `/agent` → `/bot`。
- 二进制 `panel` → `zaobot`；服务 `panel.service` → `zaobot.service`，定时器 `zaobot-jobs.timer`。
- 再认证请求头 `X-Panel-Reauth` → `X-ZaoBot-Reauth`。

## 验证

- `python scripts/devbox.py check`：通过（后端 3747 passed / 0 failed / 3 ignored）
- `npm test`：111 files / 2530 passed
- `tsc --noEmit`：通过
- `npm run build`：通过
- 139：`zaobot` active，`/api/health` 200，首页 `<title>ZaoBot</title>`，`/api/bot/tools` 需认证、旧 `/api/agent/tools` 404

## 产物

- 产物：`dist/zaobot-linux-amd64` 20,387,784 B
- 开发包：`dist/release/1.11.3/zaobot_1.11.3_linux_amd64.tar.gz` 10,658,416 B
- sha256：`c763118f…`

## 补充：路径与运行期标识（2026-12-13）

- FRF 源码目录 `/app/github/Panel` → `/app/github/ZaoBot`，缓存目录
  `/zao/app/zao-build/Panel` → `/zao/app/zao-build/ZaoBot`，`target` 符号链接同步重建。
- `scripts/devbox.py`、`release.py`、`deploy.py`、`matrix.py`、`smoke-agent.py` 的远端路径、
  临时目录、容器/镜像前缀改为 ZaoBot；devbox 远端辅助目录改为 `~/.zaobot-devbox`。
- RHEL 管线（`.rhel/Containerfile.build`、`build-in-rhel9.sh`、`rhel9-smoke.sh`）按
  `target/release/zaobot` 与 `zaobot_<版本>_linux_amd64.tar.gz` 收口；SELinux 脚本改名
  `zaobot-selinux-setup.sh` / `zaobot.fc`。
- 运行期提示改为 `zaobot`：日志页 journal 单元、备份/恢复 CLI 提示、安装帮助、
  Web 备份恢复命令与服务标签（`zaobot.service`）。
- 二次收口（同日）：数据目录 `/var/lib/zaobot`、日志 `/var/log/zaobot`、系统用户/组
  `zaobot`、数据库 `zaobot.db`、锁 `zaobot.lock`、会话 cookie `zaobot_sid`、crate 前缀
  `zaobot-*`、`ZAOBOT_*` 环境变量、nginx `00-zaobot.conf` / `zaobot-meta` /
  「由 ZaoBot 生成」标记、瞬时单元 `zaobot-fw-revert-*` / `zaobot-access-revert-*`。
  备份格式与文件名前缀同步改为 `zaobot-backup` / `ZAOBOTENC`，API Key 前缀改为 `zb_`。
- 139 测试机旧部署与旧数据已全部删除：服务/单元/二进制、`/var/lib/panel`（224 MB）、
  `/var/lib/panel-backups`、`/var/log/panel`、`/usr/local/share/panel`、nginx
  `00-panel.conf`、`/root` 下全部历史包/备份/旧二进制、`/tmp` 旧实例与 DB 副本。
  FRF 的旧 `target` 缓存也已清空，按新 crate 名重建。

验证：`python scripts/devbox.py check` 通过（fmt / clippy / 3747 tests）；前端
`npm test` 111 files / 2530 tests 通过；`tsc --noEmit` 与 `npm run build` 通过。
`Cargo.lock` 已按 `zaobot-*` 包名重建；Linux 脚本、systemd 单元与 nginx golden 固件统一 LF。

## 1.11.4 打包与部署

- NAS（FRF）清理：源码目录、`/zao/app/zao-build/ZaoBot/target`、`~/.zaobot-devbox`、
  `/tmp` 旧测试目录与旧 Docker 容器/镜像全部清空后按需重建。
- 139 清理：旧服务/单元/二进制、`/var/lib/zaobot`、`/var/log/zaobot`、
  `/usr/local/share/zaobot`、nginx 接管文件、`/root` 历史包与 `/tmp` 实例。
- 版本：`Cargo.toml` 1.11.3 → **1.11.4**，`Cargo.lock` 同步；容器构建（UBI 9.5，
  glibc 2.34）打包。
- 产物：`dist/release/1.11.4/zaobot_1.11.4_linux_amd64.tar.gz`
  （10,656,985 B，sha256 `f63f4e909a15796d8d3ad41aa0d509ff6b1dcd086ce43c023a758b33ec603d5d`）。
- 139 全新安装：`zaobot` active/enabled，`zaobot-jobs.timer` active，`--version`
  为 `ZaoBot 1.11.4`，`/api/health` → `{"ok":true,"version":"1.11.4"}`；
  数据目录 `/var/lib/zaobot`（700），`master.key` / `zaobot.db` 0600；
  nginx 自动接管为 `conf.d/00-zaobot.conf`（标记「由 ZaoBot 生成」）。
- 初始口令：只写服务日志，已转存 `/root/zaobot-initial-password.txt`（0600）。
- `release.py` 二进制体积 sanity 上界 19 → 22 MiB（1.11.x 实际约 20.4 MB，旧上界已误报）。
- 下一版本待发布：`install.sh` 新增 `ZAOBOT_PUBLIC_HOST`，安装输出直接显示公网地址/域名；
  未设置时回退 `hostname -I`，若为 RFC1918 内网地址会额外提示。已随源码验证，未重新打包，
  当前 139 的 1.11.4 安装输出仍是内网地址。
