# RHEL 9 适配记录（ZaoBot 1.10.18）

这份目录做两件事：在没有 RHEL 虚机的情况下也能验 RHEL 9，并把「真机才能测」的部分
明确列出来，不要靠猜。

> 2026-12-13 品牌收口：二进制、systemd 单元与发布包名已从 `zaobot` 改为 `zaobot`。
> 下面 1.10.18 的实测记录保留了当时的产物名（`zaobot_1.10.18_…`、`zaobot info` 等），
> 当前命令与路径按 `zaobot` 书写。

## 已经验过的环境

| | |
| :--- | :--- |
| 构建机 | FRF（Debian 13，Docker 29.6，20 核 / 31G） |
| 构建镜像 | `registry.access.redhat.com/ubi9/ubi:9.5` = **RHEL 9.5 (Plow)**，glibc **2.34** |
| 冒烟镜像 | `registry.access.redhat.com/ubi9/ubi-init:latest` = **RHEL 9.9 (Plow)**，glibc **2.34** |
| 为什么用 `ubi-init` | `install.sh` 的 `check_systemd()` 要求 `/run/systemd/system` 存在，普通容器会被它直接拒掉；`ubi-init` 里 systemd 就是 PID 1 |
| 被测包 | `dist/release/1.10.18/zaobot_1.10.18_linux_amd64.tar.gz`（当时命名） |

## 结论：安装链路本身在 RHEL 9 上是通的

`sh install.sh install` 零改动跑完，输出与 Ubuntu 上一致：

- 创建 `zaobot` 系统用户（`-r -M -s /usr/sbin/nologin`，RHEL 上路径存在）
- 二进制落到 `/usr/local/bin/zaobot`，数据目录 `/var/lib/zaobot`，unit 落 `/etc/systemd/system/zaobot.service`
- `systemctl is-active zaobot` → **active**，`ExecMainStatus=0`，`NRestarts=0`
- 自签证书生成（ECDSA P-256）、DB 迁移全过、`master.key` 0600
- `ss -lnt` 20000 在监听，`curl -sk https://127.0.0.1:20000/api/health` → **200**
- `zaobot info` 正常；数据目录 700 / `master.key` 600

一个容易误判的点：用 `http://` 探 `/api/health` 会拿到 `000`（面板自己终止 TLS），
必须用 `https` 或 `-k`。install.sh 的“HTTP 或 HTTPS”检查是对的，是手工验的时候容易踩。

## 已进发布流程：在 glibc 2.34 容器里构建正式二进制

1.10.17 的包是在 glibc 2.39+（Debian 13）上编的，带两个 2.39 才有的弱符号：

```
w  (GLIBC_2.39) pidfd_getpid
w  (GLIBC_2.39) pidfd_spawnp
```

在 RHEL 9（glibc 2.34）上每次启动都会在 journal 里刷 `weak version 'GLIBC_2.39'`
warning；因为是弱符号主流程还能跑，但走 pidfd 的那条路（终端 pty / 进程枚举）随时
可能拿到 NULL 函数指针。修法只有一个：**在 glibc ≤ 2.34 的环境里编**。

这条路径已经做进 `scripts/release.py`，正式发布用：

```bash
python scripts/release.py --version 1.10.18 --container
```

它会：

1. `python scripts/devbox.py sync` 把源码同步到 FRF `/app/github/ZaoBot`；
2. 在 FRF 上用 Docker 执行
   `docker build -f .rhel/Containerfile.build --target build -t <tag> .`；
3. `docker create` + `docker cp` 从容器里取出 `/src/target/release/zaobot`，删除临时容器
   （Docker 不支持 podman 的 `-o type=local`；不要用 `docker run ... > file`）；
4. 在 FRF 上校验 `zaobot --version`、GLIBC 上限与 2.35+ 引用、ELF 架构、16–19 MB 体积；
5. 拉回 Windows，产出 `dist/release/1.10.18/` 全套文件（zaobot / zaobot.service /
   install.sh / README + MANIFEST / SHA256SUMS）；
6. 把构建日志、版本与 GLIBC 检查写到 `dist/verify/c30-01/`。

构建镜像默认是 `registry.access.redhat.com/ubi9/ubi:9.5`（glibc 2.34）。拉不到时可换
`ZAOBOT_BASE_IMAGE=rockylinux:9` 或 `almalinux:9`（glibc 2.34）/ `debian:11`（glibc 2.31），
最终只认产物：最高 GLIBC ≤ 2.34、无 2.35+ 引用。

默认沿用 `Cargo.toml` 的官方 release profile：`opt-level="z"`、`lto="fat"`、
`codegen-units=1`、`strip="symbols"`。内存不足时只调低 `CARGO_BUILD_JOBS`
（`--build-arg JOBS=N`），不要关 LTO。

验收命令就两行：

```bash
objdump -T zaobot | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1   # 必须 ≤ GLIBC_2.34
objdump -T zaobot | grep -E 'GLIBC_2\.(3[5-9]|4[0-9])'             # 必须无输出
```

1.10.18 实测（详见 `dist/verify/c30-01/`）：

| | |
| :--- | :--- |
| 构建镜像 | `registry.access.redhat.com/ubi9/ubi:9.5`（RHEL 9.5，glibc 2.34） |
| 构建方式 | `docker build --target build` + `docker create/cp` |
| 产物 | `17180208` 字节（16.4 MB），sha256 `f49969c8e7f014eb4f7890e0eadade98b42045b84f17902451b989b596052b80` |
| 最高 GLIBC 需求 | **GLIBC_2.34** |
| GLIBC 2.35+ 引用（含 weak） | **无** |
| 离线包 | `9223782` 字节（8.8 MB），sha256 `231b5cb010bc41a8fb34aa8d8ba2d6d96345085eb52a32cd87824d8d38a65c88` |
| RHEL 9.9 安装冒烟 | **7 项全 PASS**（install.sh RC=0、unit active、无 GLIBC 弱符号、health 200、20000 监听、zaobot info、数据目录 700/master.key 600） |

手工构建（与正式流程等价，便于排查）：

```bash
docker build -f .rhel/Containerfile.build --target build \
    -t zaobot-rhel9-build:manual .
id=$(docker create zaobot-rhel9-build:manual)
docker cp "$id":/src/target/release/zaobot ./zaobot
docker rm "$id"
objdump -T ./zaobot | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1
```

`.rhel/build-in-rhel9.sh` 仍是容器内手工脚本；正式构建默认也用官方 profile，
只有显式 `ZAOBOT_SMALL_MEMORY=1` 才关闭 fat LTO，且该模式仅供小内存机器本地验证，
不用于发布包。

顺带一提：`rust-version = "1.85"` + `edition = "2024"` 意味着 RHEL 9 自带的
`rust-toolchain` 包版本不够，构建机上的 Rust 一律用 rustup 装，别指望 dnf。

## RHEL 与 Debian 的差异，逐项核对过的现状

| 面 | Debian/Ubuntu | RHEL 9 | 代码现状 |
| :--- | :--- | :--- | :--- |
| 包管理器 | `apt` | `dnf` | ✅ `playbook/src/runtimes.rs:514` 已按 `DistroFamily::Rhel` 分支 |
| php-fpm socket | `/run/php/php8.x-fpm.sock` | `/run/php-fpm/www.sock` | ✅ 同上，两个目录都在候选里 |
| 防火墙 | `ufw` | `firewalld` | ✅ `routes_firewall.rs` 支持写操作并区分 permanent/runtime；`install.sh:691-693` 也已经会打印 `firewall-cmd --permanent --add-port=` |
| nginx 站点布局 | `sites-available`/`sites-enabled` | RHEL 的 nginx 没有这套 | ✅ 面板自己建 `{data_dir}/nginx/`，不依赖宿主布局 |
| nginx 运行用户 | `www-data` | `nginx` | ⚠️ 生成的配置里若写死 `www-data` 会在 RHEL 上告警；`discover/src/webserver.rs` 里的 `user www-data;` 目前是测试夹具，需确认线上路径 |
| **SELinux** | 无（AppArmor 对这类路径基本不拦） | **Enforcing** | ❌ **零覆盖**：全仓库搜不到 selinux/getenforce 相关代码 |
| fail2ban | apt 源 | EPEL | ⚠️ 未验证 |

SELinux 这条是真会挡业务的：面板写 `{data_dir}/nginx/sites-available/*.conf` 再软链进
`/etc/nginx/conf.d`，真正读文件的是 `httpd_t`。RHEL 默认 Enforcing，路径没标签就是一堆
AVC 拒绝，表现成 `nginx -t` 报 Permission denied、站点 403/502，跟权限位看起来无关，
很难查。`.rhel/selinux/` 下面给了补救：`zaobot.fc`（文件上下文）+ `zaobot-selinux-setup.sh`
（打标签、开 `httpd_can_network_connect`、用 `runuser -u nginx` 实测能不能读到、收 AVC 日志）。

注意 SELinux 之外还有一半：`{data_dir}` 是 **0700**，nginx 连进都进不去。setup 脚本会先
查这个。

## 只能在真机（订阅机）上做的四件事

容器里没法伪造的部分，按这个顺序补：

1. **SELinux Enforcing 建第一个站**：`setenforce 1` → 建站 → `nginx -t` → `.rhel/selinux/zaobot-selinux-setup.sh --probe`
2. **firewalld 真放行**：`firewall-cmd --permanent --add-port=20000/tcp && --reload`，然后看面板 firewall 页的 `permanent` 与 `runtime` 是否一致（代码里已按这个差异建模）
3. **AppStream 的 nginx**：`dnf install -y nginx`，RHEL 9.9 给的是 1.20/1.22，比 Ubuntu 的版本老，`nginx -t` 可能对某些指令插不上
4. **dnf 侧运行时**：`dnf install -y php-fpm php-cli mariadb-server`，确认 unit 名（`php-fpm.service` vs `php8.x-fpm`）和 socket 路径与 `runtimes.rs` 的假设一致

## 怎么跑

```bash
# 1) 正式发布（容器构建 + 打包）
python scripts/release.py --version 1.10.18 --container

# 2) RHEL 9 安装冒烟（在 FRF 上，用包；podman/docker 自动探测）
ZAOBOT_PKG_TGZ=/tmp/zaobot_1.11.3_linux_amd64.tar.gz \
    bash .rhel/rhel9-smoke.sh

# 3) 手工检查产物
objdump -T zaobot | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1
objdump -T zaobot | grep -E 'GLIBC_2\.(3[5-9]|4[0-9])'

# 4) 真机 SELinux
sudo .rhel/selinux/zaobot-selinux-setup.sh --site-root /var/www
```

## 真机怎么来（订阅已开通的情况下）

`console.redhat.com/insights/image-builder` 直接生成 qcow2/vhd（比下 ISO 快，内置 cloud-init），
起机后：

```bash
sudo subscription-manager register --username <红帽账号> --auto-attach
sudo dnf -y install nginx php-fpm php-cli firewalld policycoreutils-python-utils
sudo systemctl enable --now firewalld
getenforce    # 必须是 Enforcing，Permissive 测不到 SELinux 那关
```

RHEL 8 也要支持的话，构建镜像换 `ubi8/ubi:8.10`，glibc 下限变 2.28。
