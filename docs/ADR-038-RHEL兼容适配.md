# ADR-038：Red Hat Enterprise Linux（RHEL 系）兼容适配

- 状态：已采纳
- 日期：2026-12-07
- 关联：ADR-021（运行时受控安装）、ADR-025（PHP 多版本）、C29（系统更新只读检查）

## 1. 背景

面板早期以 Debian 12/13 与 Ubuntu 22.04/24.04 为主要目标平台，RHEL 9 / Rocky Linux 9 / AlmaLinux 9 / CentOS Stream 9 / Oracle Linux / Anolis / OpenCloudOS 上存在五处结构性缺口：

1. **系统更新只读探测（`GET /api/system/updates`）**：此前硬编码 `apt-get -s dist-upgrade`、`/var/lib/apt/lists` 与 `/run/reboot-required`，在 RHEL 系宿主机上恒定返回 `available=false`。
2. **SELinux 可见性**：RHEL 9 默认开启 SELinux Enforcing，面板未探测 SELinux 运行模式，管理员与 Agent 排查 Nginx 反代 502、非标准端口或 `/usr/local/bin/zaobot` 启动失败时缺少关键事实。
3. **PHP-FPM 布局探测（`crates/discover/src/php.rs`）**：仅识别 Debian 的 `/etc/php/<v>/fpm` + `php<v>-fpm` 单元，在 RHEL 标准布局（`/etc/php-fpm.conf`、`/etc/php-fpm.d/`、`/run/php-fpm/www.sock`、`php-fpm` 单元）上误报「未发现 FPM 配置」。
4. **RHEL PHP 运行时安装配方（`crates/playbook/src/runtimes.rs`）**：RHEL 安装 `php-fpm` 后默认不自动启动服务，缺少可选的 `systemctl enable --now php-fpm` 步骤；且发行版家族列表未覆盖国产 RHEL 派生版（Anolis / OpenCloudOS）。
5. **安装与升级脚本（`scripts/install.sh`）**：最小化 Rocky 9 / RHEL 9 镜像常不预装 `diffutils`（缺少 `cmp`），且未在 SELinux Enforcing 宿主机上对 `/usr/local/bin/zaobot`、unit 与数据目录执行 `restorecon`。

## 2. 决策

### 2.1 只读 `dnf` 系统更新与重启探测（`crates/server/src/system_updates.rs`）
- 按 `/etc/os-release`（`parse_distro_family == "rhel"`）与 `/var/cache/dnf` 自动识别包管理器，响应新增 `"manager": "apt" | "dnf"`（向后兼容，不破坏既有字段）。
- RHEL 侧仅执行固定 argv 的只读命令（`LC_ALL=C`、`LANG=C`、30s 超时、512 KiB 输出上限）：
  1. `dnf -q -C check-update`（`--cacheonly`）：绝不联网刷新或修改缓存；退出码 `0` = 无更新，`100` = 有更新，其余按失败降级。
  2. 仅当退出码为 `100` 时执行 `dnf -q -C updateinfo list --updates --security`，标记安全更新；若仓库元数据不支持 `updateinfo`，优雅降级为 `security_known=false`，不伪造 `0`。
  3. 重启检测优先检查 `/run/reboot-required`，否则执行只读 `needs-restarting -r`（退出码 `1` = 需要重启并提取触发包，`0` = 无需重启；未安装 `dnf-utils` 时如实说明，不猜状态）。
  4. 缓存新鲜度从 `/var/cache/dnf`（`*.solv` / `repodata/repomd.xml`）mtime 计算，超过 48 小时或为空标记 `stale=true`。
- 保持原则不变：**面板绝不代执行 `dnf makecache`、`dnf upgrade` 或重启系统**。

### 2.2 SELinux 与发行版家族探测（`crates/discover/src/system.rs`）
- 新增纯只读 `probe_selinux(root)`：依次读取 `/sys/fs/selinux/enforce`（`1` → `enforcing`，`0` → `permissive`）与 `/etc/selinux/config`（`disabled` / `not_installed`），不启动子进程、绝不修改 SELinux 状态。
- `Inventory` 与 `GET /api/overview`（`host.distro_family`、`host.selinux`）透出发行版家族与 SELinux 模式。

### 2.3 RHEL PHP-FPM 布局探测与启动（`crates/discover/src/php.rs`、`crates/playbook/src/runtimes.rs`）
- `discover::php` 在 `/etc/php` 不存在时自动探测 `/etc/php-fpm.conf` 与 `/etc/php-fpm.d`，查询 `php-fpm` systemd 单元、统计自定义池（排除 `www.conf`）并检查 `/run/php-fpm/www.sock`。
- `runtimes::php_recipe` 对 `DistroFamily::Rhel` 补充可选步骤 `systemctl enable --now php-fpm`；`OsRelease::family()` 与 `install.sh` 扩展支持 `anolis` / `opencloudos` / `ol`。
- RHEL Docker 仍延续 ADR-021 决策：不代加第三方仓库、不执行远程脚本。

### 2.4 安装脚本 RHEL 稳健性（`scripts/install.sh`）
- 新增 `files_equal()`：`cmp -s` 不可用时回退 `sha256sum` / `cksum`，消除最小化 Rocky 9 / RHEL 9 镜像的 `cmp: command not found` 告警。
- 新增 `selinux_relabel()`：非测试模式下检测到 `selinuxenabled` 且存在 `restorecon` 时，对二进制、systemd unit 与数据目录执行非致命 `restorecon -RF`。

### 2.5 Agent 发行版与 SELinux 感知
- Agent 系统提示词注入宿主机发行版家族、包管理器（`apt`/`dnf`）与 SELinux 模式摘要，并新增 `system_updates` 与 `host_environment` 两个只读工具，使 Agent 在 RHEL 宿主机上能直接给出准确的 `dnf` / `firewall-cmd` / `php-fpm` / SELinux 诊断建议。

## 3. 后果

- 正面：RHEL 9 / Rocky 9 / AlmaLinux 9 / CentOS Stream / Oracle / Anolis / OpenCloudOS 获得一等公民体验（系统更新、SELinux、PHP-FPM、安装脚本、Agent 诊断全链路打通），同时保持 Debian/Ubuntu 既有行为与契约 100% 向后兼容。
- 约束：RHEL 系统更新依赖宿主机自身的 dnf 本地缓存（`dnf makecache` 或 `dnf-makecache.timer`）与可选 `dnf-utils`（`needs-restarting`），缓存为空或陈旧时界面明确提示，不越权写系统缓存。

## 4. 发布构建基线

- **官方发布包必须用 `.rhel/Containerfile.build`（ubi9 构建层，glibc ≤ 2.34）构建**，
  不得直接使用 Debian 13 宿主（glibc 2.41）产物作为发布二进制。唯一发布入口是
  `python scripts/release.py --version <v> --container`：它同步源码到构建机、
  在 ubi9 容器里编译、取回产物并在打包前校验。
- 验收标准由 `release.py` 自动执行并写入 `dist/verify/*/`：`zaobot --version` 为目标版本；
  `objdump -T` 解析出的最高 GLIBC 符号 **≤ 2.34**，且 `GLIBC_2.35+` 引用为空
  （MANIFEST 记录 `weak_glibc_2_35_plus: none`）；ELF 为 x86-64；体积在预算内。
- `MANIFEST` 必须记录 `build_method: container`、`build_image`/`build_image_id`、
  构建容器 OS 与 glibc、`binary_glibc_max`；`dist/verify/*/objdump-glibc.txt`
  保留完整 GLIBC 符号清单作为证据。
- 1.10.18 起所有官方包（含后续版本）都走该基线；宿主构建仅用于开发与全量冒烟
  （验证行为与内嵌资产），不作为发布制品。
