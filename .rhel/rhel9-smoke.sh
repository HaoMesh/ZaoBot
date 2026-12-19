#!/usr/bin/env bash
# 在真 RHEL 9 用户态里跑一遍 ZaoBot 的安装 + 冒烟。
#
# 环境：Linux 主机上有 podman 或 docker。容器用 ubi9-init + systemd，
# 因为 install.sh 的 check_systemd 要求 /run/systemd/system 存在，普通容器会被它拒掉。
#
# 用法：
#   .rhel/rhel9-smoke.sh [包目录]
#   .rhel/rhel9-smoke.sh /work/pkg                 # 默认：已解压的 release 包目录
#   ZAOBOT_PKG_TGZ=dist/release/1.11.3/zaobot_1.11.3_linux_amd64.tar.gz .rhel/rhel9-smoke.sh
#
# 引擎：默认自动探测（优先 podman，再 docker），也可显式指定
#   ZAOBOT_ENGINE=docker .rhel/rhel9-smoke.sh ...
# 镜像：默认 registry.access.redhat.com/ubi9/ubi-init:latest
#   拉不到时换 rockylinux:9 / almalinux:9：
#   ZAOBOT_IMG=rockylinux:9 .rhel/rhel9-smoke.sh ...
#
# 退出码：0 全过；1 有 FAIL。
set -uo pipefail

SRC=${1:-}
CT=${ZAOBOT_CT:-zaobot-rhel9}
IMG=${ZAOBOT_IMG:-registry.access.redhat.com/ubi9/ubi-init:latest}
WORK=$(mktemp -d /tmp/zaobot-rhel9.XXXXXX)
FAILED=0

say()  { printf '\n\033[1m== %s ==\033[0m\n' "$*"; }
pass() { printf '  \033[32mPASS\033[0m %s\n' "$*"; }
fail() { printf '  \033[31mFAIL\033[0m %s\n' "$*"; FAILED=$((FAILED+1)); }
note() { printf '  ---- %s\n' "$*"; }

# ── 引擎探测 ─────────────────────────────────────────────────────────────
if [ -z "${ZAOBOT_ENGINE:-}" ]; then
    if command -v podman >/dev/null 2>&1; then
        ZAOBOT_ENGINE=podman
    elif command -v docker >/dev/null 2>&1; then
        ZAOBOT_ENGINE=docker
    else
        echo "找不到 podman 或 docker；可显式设置 ZAOBOT_ENGINE=podman|docker" >&2
        exit 1
    fi
fi
command -v "$ZAOBOT_ENGINE" >/dev/null 2>&1 || { echo "引擎不存在：$ZAOBOT_ENGINE" >&2; exit 1; }
eng() { "$ZAOBOT_ENGINE" "$@"; }
dex() { "$ZAOBOT_ENGINE" exec "$CT" "$@"; }
dsh() { "$ZAOBOT_ENGINE" exec "$CT" sh -c "$1"; }

# ── 0. 准备包目录 ────────────────────────────────────────────────────────
if [ -n "${ZAOBOT_PKG_TGZ:-}" ]; then
    tar -xzf "$ZAOBOT_PKG_TGZ" -C "$WORK" || { echo "解压失败：$ZAOBOT_PKG_TGZ"; exit 1; }
    SRC=$WORK
fi
[ -z "$SRC" ] && SRC=$(dirname "$0")/..
[ -x "$SRC/zaobot" ] || { echo "找不到可执行文件：$SRC/zaobot（先传包目录或 ZAOBOT_PKG_TGZ）"; exit 1; }
[ -f "$SRC/install.sh" ] || { echo "找不到 $SRC/install.sh"; exit 1; }
# docker -v 要求绝对路径
SRC=$(cd "$SRC" && pwd)

say "包：$SRC（引擎：$ZAOBOT_ENGINE，镜像：$IMG）"
"$SRC/zaobot" --version 2>/dev/null || note "本机跑不了这个二进制（正常，宿主不是 RHEL）"
note "宿主最高 GLIBC 需求：$(objdump -T "$SRC/zaobot" 2>/dev/null | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1)"

# ── 1. 起 RHEL 9 systemd 容器 ────────────────────────────────────────────
say "启动 RHEL 9 systemd 容器"
eng rm -f -v "$CT" >/dev/null 2>&1 || true
if ! eng image inspect "$IMG" >/dev/null 2>&1; then
    note "本地没有 $IMG，拉取中"
    eng pull "$IMG" >/dev/null 2>&1 || { echo "拉取 $IMG 失败；可换 ZAOBOT_IMG=rockylinux:9（或 almalinux:9）"; exit 1; }
fi

if [ "$ZAOBOT_ENGINE" = podman ]; then
    # podman 原来验证过的写法：--systemd=always，镜像默认 CMD 是 /sbin/init。
    eng run -d --name "$CT" --systemd=always --privileged \
        -v "$SRC":/pkg:z "$IMG" >/dev/null || { echo "容器起不来"; exit 1; }
else
    # Docker + systemd：与 scripts/matrix.py 已验证配方一致。
    # frf 是 cgroup v2，--cgroupns=host + cgroup 只读挂载会让 /sbin/init 立即退出，
    # 所以用默认 private cgroup namespace、不显式挂 cgroup；--privileged 保留。
    SETUP='(command -v systemctl >/dev/null 2>&1 && command -v curl >/dev/null 2>&1) || dnf -y -q install systemd ca-certificates openssl curl-minimal; exec /sbin/init'
    eng run -d --name "$CT" --hostname "$CT" --privileged \
        --stop-signal SIGRTMIN+3 -v /run -v /run/lock \
        -v "$SRC":/pkg "$IMG" /bin/sh -c "$SETUP" >/dev/null || { echo "容器起不来"; exit 1; }
fi

STATE=""
for _ in $(seq 1 180); do
    STATE=$(dsh 'systemctl is-system-running 2>/dev/null' 2>/dev/null || true)
    case "$STATE" in running|degraded) break;; esac
    # 容器已退出就不必等满 180s
    if [ "$(eng inspect -f '{{.State.Running}}' "$CT" 2>/dev/null || echo false)" = "false" ]; then
        STATE=exited
        break
    fi
    sleep 1
done
if [ "$STATE" != running ] && [ "$STATE" != degraded ]; then
    echo "systemd 未就绪（状态：${STATE:-unknown}），容器日志："
    eng logs --tail 40 "$CT" 2>&1 | sed 's/^/  | /'
    eng rm -f -v "$CT" >/dev/null 2>&1
    rm -rf "$WORK"
    exit 1
fi
REL=$(dsh 'cat /etc/redhat-release 2>/dev/null' 2>/dev/null)
GLIBC=$(dsh 'ldd --version 2>/dev/null | sed -n 1p' 2>/dev/null)
note "$REL"
note "$GLIBC"
note "systemd：$STATE"

# ── 2. 安装 ──────────────────────────────────────────────────────────────
say "安装（sh install.sh install）"
if dsh 'cd /pkg && sh ./install.sh install' > "$WORK/install.log" 2>&1; then
    pass "install.sh 退出码 0"
    tail -6 "$WORK/install.log" | sed 's/^/  | /'
else
    fail "install.sh 失败"
    tail -40 "$WORK/install.log" | sed 's/^/  | /'
fi

# ── 3. 冒烟检查 ──────────────────────────────────────────────────────────
say "冒烟"

if dex systemctl is-active --quiet zaobot; then
    pass "systemd 单元 active"
else
    fail "systemd 单元没起来"
    dex journalctl -u zaobot -n 20 --no-pager 2>/dev/null | sed 's/^/  | /'
fi

# glibc 2.39 弱符号是这套环境最典型的坑：RHEL 9 没有它，产物必须按 2.34 构建。
if dsh 'journalctl -u zaobot -n 100 --no-pager | grep -q "weak version .GLIBC_"'; then
    fail "journal 里有 GLIBC 弱符号告警 —— 二进制不是在 glibc 2.34 及以下构建的（用 .rhel/Containerfile.build 重编）"
    dsh 'journalctl -u zaobot -n 100 --no-pager | grep "weak version"' 2>/dev/null | head -3 | sed 's/^/  | /'
else
    pass "无 GLIBC 弱符号告警"
fi

CODE=$(dsh 'curl -sk -m 8 -o /dev/null -w "%{http_code}" https://127.0.0.1:20000/api/health' 2>/dev/null)
[ "$CODE" = "200" ] && pass "https /api/health -> 200" || fail "https /api/health -> $CODE"

if dsh 'ss -lntH "sport = :20000" | grep -q 20000'; then
    pass "20000 端口在监听"
else
    fail "20000 端口没监听"
fi

if dsh '/usr/local/bin/zaobot info >/dev/null 2>&1'; then
    pass "zaobot info 可执行"
else
    fail "zaobot info 失败"
fi

if dsh 'test "$(stat -c %a /var/lib/zaobot)" = 700 && test "$(stat -c %a /var/lib/zaobot/master.key)" = 600'; then
    pass "数据目录 700 / master.key 600"
else
    fail "权限不对（expect 700 / 600）"
fi

# RHEL 用 nginx 用户，Debian 用 www-data；确认面板没把用户写死。
if dsh 'command -v nginx >/dev/null 2>&1'; then
    note "容器里有 nginx，可继续测站点纳管"
else
    note "ubi9 基础镜像没有 nginx（RHEL 订阅机的 AppStream 才有），站点纳管这条路要在真机上测"
fi

say "收尾"
eng rm -f -v "$CT" >/dev/null 2>&1
rm -rf "$WORK"

if [ "$FAILED" -gt 0 ]; then
    printf '\n\033[31m%d 项 FAIL\033[0m\n' "$FAILED"
    exit 1
fi
printf '\n\033[32m全部通过\033[0m\n'
