#!/bin/sh
# ZaoBot 安装 / 升级 / 卸载脚本（0.1.0 起）。
#
# 设计取向：不下载任何东西、不安装依赖、不碰别人的服务。
# 安装：放二进制、建数据目录、写 systemd 单元。
# 升级：校验 sha256 → 停服务 → 备份旧二进制 → 替换 → 健康检查 → 失败自动回滚。
#
# 用法：
#   sh install.sh install [package.tar.gz]
#   sh install.sh upgrade <package.tar.gz>
#   sh install.sh uninstall [--purge]
#
# 测试根模式（只在 /tmp 等目录下演练，不碰系统目录、不碰 systemd）：
#   ZAOBOT_TEST_ROOT=/tmp/zaobot-install-test ZAOBOT_NO_SYSTEMD=1 \
#     sh install.sh install
#
# 环境变量：
#   ZAOBOT_TEST_ROOT   非空时所有系统路径加该前缀（二进制、数据、unit、备份、说明）
#   ZAOBOT_NO_SYSTEMD  1：跳过所有 systemctl 调用（测试根模式下自动视为 1）
#   ZAOBOT_PORT        监听端口（默认 20000）
#   ZAOBOT_BIND        监听地址（默认 0.0.0.0）
#   ZAOBOT_PUBLIC_HOST 安装完成时展示的公网地址/域名（不含协议与端口；默认取 hostname -I 第一项）
#   ZAOBOT_HEALTH_TIMEOUT  启动健康检查等待秒数（默认 30）
#   ZAOBOT_FORCE_UNIT  1：用包内单元覆盖已存在的、内容不同的 unit
#   ZAOBOT_TEST_EXTRA_ARGS  仅测试根模式：追加到手动启动面板的参数（如 "--tls selfsigned"）
#   ZAOBOT_NGINX_CONF_ROOTS  uninstall --purge 扫描的 nginx 配置根（冒号分隔，覆盖默认扫描根）
#   ZAOBOT_NGINX_CONF_ROOT   同上，单个路径；ZAOBOT_NGINX_CONF_ROOTS 优先
#                           默认扫描：生产 /etc/nginx、宝塔 /www/server/nginx/conf；
#                           测试根模式只扫描 $ZAOBOT_TEST_ROOT/etc/nginx（除非显式设置上面两个变量）
#   ZAOBOT_TEST_NGINX_RELOAD 仅测试根模式：1 时允许 purge 用 PATH 里的假 systemctl 演练 reload
#
# 本脚本只用 POSIX sh / dash 语法，Debian 12 的 /bin/sh 可直接运行。

set -u

# ── 路径与模式 ───────────────────────────────────────────────────────────
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd) || exit 1

TEST_ROOT=""
TEST_MODE=0
if [ -n "${ZAOBOT_TEST_ROOT:-}" ]; then
    case "$ZAOBOT_TEST_ROOT" in
        /*) ;;
        *) printf 'ZAOBOT_TEST_ROOT 必须是绝对路径：%s\n' "$ZAOBOT_TEST_ROOT" >&2; exit 1 ;;
    esac
    TEST_ROOT=$(printf '%s' "$ZAOBOT_TEST_ROOT" | sed 's|/*$||')
    if [ -z "$TEST_ROOT" ]; then
        printf 'ZAOBOT_TEST_ROOT 不能是 /\n' >&2
        exit 1
    fi
    TEST_MODE=1
fi

NO_SYSTEMD=0
if [ "${ZAOBOT_NO_SYSTEMD:-}" = "1" ]; then
    NO_SYSTEMD=1
fi
FORCED_NO_SYSTEMD=0
# 安全阀：测试根模式下绝不能碰真实 systemd（unit 在前缀目录里，systemd 根本看不到，
# 但 enable/start 仍可能误操作真实服务）。因此测试根模式自动跳过 systemctl。
if [ "$TEST_MODE" -eq 1 ] && [ "$NO_SYSTEMD" -eq 0 ]; then
    NO_SYSTEMD=1
    FORCED_NO_SYSTEMD=1
fi

if [ "$TEST_MODE" -eq 1 ]; then
    BIN="$TEST_ROOT/usr/local/bin/zaobot"
    DATA="$TEST_ROOT/var/lib/zaobot"
    UNIT_DIR="$TEST_ROOT/etc/systemd/system"
    UNIT="$UNIT_DIR/zaobot.service"
    JOBS_SERVICE="$UNIT_DIR/zaobot-jobs.service"
    JOBS_TIMER="$UNIT_DIR/zaobot-jobs.timer"
    SHARE_DIR="$TEST_ROOT/usr/local/share/zaobot"
    LOG_DIR="$TEST_ROOT/var/log/zaobot"
else
    BIN="/usr/local/bin/zaobot"
    DATA="/var/lib/zaobot"
    UNIT_DIR="/etc/systemd/system"
    UNIT="$UNIT_DIR/zaobot.service"
    JOBS_SERVICE="$UNIT_DIR/zaobot-jobs.service"
    JOBS_TIMER="$UNIT_DIR/zaobot-jobs.timer"
    SHARE_DIR="/usr/local/share/zaobot"
    LOG_DIR="/var/log/zaobot"
fi
VERSION_FILE="$BIN.version"
PID_FILE="$DATA/.zaobot-test.pid"
PORT="${ZAOBOT_PORT:-20000}"
BIND="${ZAOBOT_BIND:-0.0.0.0}"
# 默认由面板自己用自签证书终止 TLS；同一个端口只服务 HTTPS。
# 只有明确设置 ZAOBOT_TLS=off（给本机反代终止 TLS）时才允许，且必须绑定回环。
TLS="${ZAOBOT_TLS:-selfsigned}"
fail_early() {
    printf '错误：%s
' "$*" >&2
    exit 1
}
case "$TLS" in
    selfsigned|files|off) ;;
    *) fail_early "ZAOBOT_TLS 只能是 selfsigned / files / off，收到：$TLS" ;;
esac
if [ "$TLS" = "files" ]; then
    [ -n "${ZAOBOT_TLS_CERT:-}" ] && [ -n "${ZAOBOT_TLS_KEY:-}" ]         || fail_early "ZAOBOT_TLS=files 需要 ZAOBOT_TLS_CERT 与 ZAOBOT_TLS_KEY 指向证书/私钥"
    case "$ZAOBOT_TLS_CERT$ZAOBOT_TLS_KEY" in
        *" "*|*"|"*|*"&"*) fail_early "ZAOBOT_TLS_CERT / ZAOBOT_TLS_KEY 不能含空格、| 或 &" ;;
    esac
fi
if [ "$TLS" = "off" ]; then
    case "$BIND" in
        127.0.0.1|localhost|::1) ;;
        *) fail_early "ZAOBOT_TLS=off 时只允许 --bind 127.0.0.1（由本机反代终止 TLS）；拒绝 HTTP 直接暴露" ;;
    esac
fi
if [ "$TLS" = "selfsigned" ] && ! command -v openssl >/dev/null 2>&1; then
    fail_early "自签 TLS 需要 openssl；请先安装 openssl，或改用自有证书 / 本机反代"
fi
PORT_EXPLICIT=0
if [ -n "${ZAOBOT_PORT:-}" ]; then
    PORT_EXPLICIT=1
fi
HEALTH_TIMEOUT="${ZAOBOT_HEALTH_TIMEOUT:-30}"
RUN_LOG=""

WORK=""
TEST_STARTED=0

# ZaoBot 纳管 nginx 时写入 conf.d/00-zaobot.conf 的第一行标记。
# uninstall --purge 只清理第一行带此标记的文件，绝不碰宿主自己的配置。
ZAOBOT_NGINX_MARKER='# 由 ZaoBot 生成，删除本文件即可让 ZaoBot 停止接管 nginx。'
NGX_WORK=""

# ── 输出 ─────────────────────────────────────────────────────────────────
say()  { printf '%s\n' "$*"; }
step() { printf '\n==> %s\n' "$*"; }
warn() { printf '[警告] %s\n' "$*" >&2; }
err()  { printf '[错误] %s\n' "$*" >&2; }
die()  { err "$*"; exit 1; }

mode_banner() {
    if [ "$TEST_MODE" -eq 1 ]; then
        say "[测试模式] 所有路径都在 $TEST_ROOT 下，未注册 / 未操作真实 systemd。"
        if [ "$FORCED_NO_SYSTEMD" -eq 1 ]; then
            say "[测试模式] 已自动设置 ZAOBOT_NO_SYSTEMD=1（测试根模式不碰系统服务）。"
        fi
    elif [ "$NO_SYSTEMD" -eq 1 ]; then
        say "[测试模式] ZAOBOT_NO_SYSTEMD=1：跳过 systemctl，仅做文件与手动进程操作。"
    fi
}

# ── 前置检查 ─────────────────────────────────────────────────────────────
require_root() {
    if [ "$TEST_MODE" -eq 1 ]; then
        if [ "$(id -u)" -ne 0 ]; then
            say "测试模式：以普通用户运行（$(id -un)），写入仅限 $TEST_ROOT。"
        fi
        return 0
    fi
    if [ "$(id -u)" -ne 0 ]; then
        err "需要 root 权限（安装会写 /usr/local、/var/lib、/etc/systemd）。"
        err "请用：sudo sh $0 ..."
        exit 1
    fi
}

check_os() {
    if [ -r /etc/os-release ]; then
        # shellcheck disable=SC1091
        . /etc/os-release
    fi
    case "${ID:-} ${ID_LIKE:-}" in
        *debian*|*ubuntu*|*rhel*|*centos*|*fedora*|*rocky*|*almalinux*|*ol*|*anolis*|*opencloudos*)
            ;;
        *)
            if [ "$TEST_MODE" -eq 1 ]; then
                warn "未识别的发行版（${ID:-unknown}），测试模式继续。"
            else
                err "仅支持 Debian / Ubuntu / RHEL / Rocky / AlmaLinux / CentOS / Oracle / Anolis / Fedora。"
                err "检测到：${PRETTY_NAME:-${ID:-unknown}}"
                exit 1
            fi
            ;;
    esac
}

check_arch() {
    machine=$(uname -m 2>/dev/null || echo unknown)
    case "$machine" in
        x86_64|amd64) ;;
        *)
            die "此离线包是 linux/amd64，当前机器是 $machine。"
            ;;
    esac
}

check_systemd() {
    [ "$NO_SYSTEMD" -eq 1 ] && return 0
    command -v systemctl >/dev/null 2>&1 || {
        err "未检测到 systemctl。本脚本不安装依赖，也不在容器里假装有 systemd。"
        err "容器/无 systemd 环境请用测试根模式演练，或直接运行二进制。"
        exit 1
    }
    if [ ! -d /run/systemd/system ]; then
        err "systemctl 存在但 systemd 没有运行（常见于容器）。"
        err "真实安装请在带 systemd 的虚机/主机上执行。"
        exit 1
    fi
}

# ── 临时目录与进程清理 ───────────────────────────────────────────────────
cleanup() {
    if [ "$TEST_STARTED" -eq 1 ]; then
        test_stop
    fi
    if [ -n "$WORK" ] && [ -d "$WORK" ]; then
        rm -rf "$WORK"
    fi
    WORK=""
    if [ -n "$NGX_WORK" ] && [ -d "$NGX_WORK" ]; then
        rm -rf "$NGX_WORK"
    fi
    NGX_WORK=""
}
trap cleanup EXIT

# ── 服务控制 ─────────────────────────────────────────────────────────────
service_active() {
    [ "$NO_SYSTEMD" -eq 1 ] && return 1
    systemctl is-active --quiet zaobot 2>/dev/null
}

service_stop() {
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        test_stop
        return 0
    fi
    if systemctl is-active --quiet zaobot 2>/dev/null; then
        systemctl stop zaobot || die "停止 ZaoBot 服务失败"
    fi
    return 0
}

service_disable() {
    [ "$NO_SYSTEMD" -eq 1 ] && return 0
    systemctl disable zaobot >/dev/null 2>&1 || true
}

service_start() {
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        test_start
        return 0
    fi
    systemctl start zaobot
}

test_start() {
    mkdir -p "$DATA" "$LOG_DIR" || die "无法创建测试目录"
    : > "$RUN_LOG" 2>/dev/null || die "无法写入测试日志：$RUN_LOG"
    # 仅测试根模式支持追加参数（如演练内置 TLS）；生产分支不使用。
    extra=""
    if [ "$TEST_MODE" -eq 1 ] && [ -n "${ZAOBOT_TEST_EXTRA_ARGS:-}" ]; then
        extra=$ZAOBOT_TEST_EXTRA_ARGS
        say "[测试模式] 追加启动参数：$extra"
    fi
    # shellcheck disable=SC2086  # 有意按空格拆分成多个参数
    "$BIN" --data-dir "$DATA" --port "$PORT" --bind 127.0.0.1 $extra serve \
        >>"$RUN_LOG" 2>&1 &
    pid=$!
    printf '%s\n' "$pid" > "$PID_FILE"
    TEST_STARTED=1
}

test_stop() {
    TEST_STARTED=0
    if [ -f "$PID_FILE" ]; then
        pid=$(cat "$PID_FILE" 2>/dev/null || true)
        case "$pid" in
            ''|*[!0-9]*) pid="" ;;
        esac
        if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
            n=0
            while [ "$n" -lt 25 ] && kill -0 "$pid" 2>/dev/null; do
                sleep 1
                n=$((n + 1))
            done
            if kill -0 "$pid" 2>/dev/null; then
                kill -9 "$pid" 2>/dev/null || true
            fi
        fi
        rm -f "$PID_FILE"
    fi
}

# ── 健康检查 ─────────────────────────────────────────────────────────────
# 生产环境可能通过 drop-in 改了端口；以 systemd 实际生效的 ExecStart 为准。
health_port() {
    if [ "$NO_SYSTEMD" -eq 1 ] || [ "$PORT_EXPLICIT" -eq 1 ]; then
        printf '%s' "$PORT"
        return 0
    fi
    p=$(systemctl show zaobot --property=ExecStart --value 2>/dev/null \
        | grep -o -- '--port [0-9][0-9]*' | awk '{ print $2 }' | head -n 1)
    if [ -n "$p" ]; then
        printf '%s' "$p"
    else
        printf '%s' "$PORT"
    fi
}

health_body() {
    hp=${1:-$PORT}
    # 双协议：先 HTTP；失败再 HTTPS。启用内置 TLS 后同一端口只服务 HTTPS，
    # 自签或自备证书在这里都只需验证本机进程存活，因此用 curl -k /
    # wget --no-check-certificate，不涉及外部信任判断。
    if command -v curl >/dev/null 2>&1; then
        body=$(curl -fsS --max-time 2 "http://127.0.0.1:$hp/api/health" 2>/dev/null) && {
            printf '%s' "$body"
            return 0
        }
        body=$(curl -fsSk --max-time 2 "https://127.0.0.1:$hp/api/health" 2>/dev/null) && {
            printf '%s' "$body"
            return 0
        }
        return 1
    elif command -v wget >/dev/null 2>&1; then
        body=$(wget -q -T 2 -O - "http://127.0.0.1:$hp/api/health" 2>/dev/null) && {
            printf '%s' "$body"
            return 0
        }
        body=$(wget -q -T 2 --no-check-certificate -O - "https://127.0.0.1:$hp/api/health" 2>/dev/null) && {
            printf '%s' "$body"
            return 0
        }
        return 1
    else
        return 1
    fi
}

health_ok() {
    hp=${1:-$PORT}
    body=$(health_body "$hp") || return 1
    printf '%s' "$body" | grep -Eq '"ok"[[:space:]]*:[[:space:]]*true'
}

wait_health() {
    hp=$(health_port)
    n=0
    while [ "$n" -lt "$HEALTH_TIMEOUT" ]; do
        if [ "$NO_SYSTEMD" -eq 1 ]; then
            health_ok "$hp" && return 0
        else
            if systemctl is-active --quiet zaobot 2>/dev/null && health_ok "$hp"; then
                return 0
            fi
        fi
        sleep 1
        n=$((n + 1))
    done
    return 1
}

show_log_hint() {
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        say "启动日志：${RUN_LOG:-（无）}"
    else
        say "启动日志：journalctl -u zaobot -n 100 --no-pager"
    fi
}

# ── 包解析与校验 ─────────────────────────────────────────────────────────
pkg_version_from_name() {
    printf '%s' "$1" | sed -n 's|.*/zaobot_\(.*\)_linux_amd64\.tar\.gz$|\1|p'
}

find_pkg_near_script() {
    for d in "$SCRIPT_DIR" "$(pwd)"; do
        if ls "$d"/zaobot_*_linux_amd64.tar.gz >/dev/null 2>&1; then
            ls -1t "$d"/zaobot_*_linux_amd64.tar.gz 2>/dev/null | head -n 1
            return 0
        fi
    done
    return 1
}

verify_checksum() {
    pkg=$1
    strict=${2:-optional}
    what=${3:-升级}
    dir=$(dirname "$pkg")
    base=$(basename "$pkg")
    expected=""

    if [ -f "$pkg.sha256" ]; then
        expected=$(awk 'NF { print $1; exit }' "$pkg.sha256")
    elif [ -f "$dir/SHA256SUMS" ]; then
        expected=$(awk -v f="$base" '$2 == f { print $1; exit }' "$dir/SHA256SUMS")
    fi

    if [ -z "$expected" ]; then
        if [ "$strict" = "required" ]; then
            err "找不到 $base 的 sha256 校验和；${what}拒绝执行。请使用发布目录中的 .sha256 或 SHA256SUMS。"
            return 1
        fi
        warn "未找到校验和文件，跳过 sha256 校验。"
        return 0
    fi

    if ! command -v sha256sum >/dev/null 2>&1; then
        err "找不到 sha256sum，无法校验产物。"
        return 1
    fi
    actual=$(sha256sum "$pkg" | awk '{ print $1 }')
    if [ "$actual" != "$expected" ]; then
        err "sha256 不匹配，包可能损坏或被篡改。"
        err "  期望 $expected"
        err "  实际 $actual"
        return 1
    fi
    say "sha256 校验通过：$actual"
    return 0
}

# 解析待安装内容。设置 SRC_BIN / SRC_UNIT / SRC_README / VER / PKG_PATH。
# $1：显式包路径（可空）；$2：required = 必须有校验和；$3：动作名（安装 / 升级），用于拒绝文案。
resolve_payload() {
    arg=${1:-}
    strict=${2:-optional}
    what=${3:-升级}
    PKG_PATH=""
    VER=""
    SRC_DIR=""

    if [ -n "$arg" ]; then
        [ -f "$arg" ] || die "找不到包：$arg"
        case "$arg" in
            *.tar.gz) PKG_PATH="$arg" ;;
            *) die "只接受 .tar.gz 离线包：$arg" ;;
        esac
    elif [ -f "$SCRIPT_DIR/zaobot" ]; then
        SRC_DIR="$SCRIPT_DIR"
    elif [ -f "./zaobot" ]; then
        SRC_DIR=$(pwd)
    else
        PKG_PATH=$(find_pkg_near_script) || {
            err "找不到安装内容：既没有 ./zaobot，也没有 zaobot_*_linux_amd64.tar.gz。"
            err "请先解包，或把 zaobot_install.sh 与离线包放在同一目录。"
            exit 1
        }
    fi

    if [ -n "$PKG_PATH" ]; then
        [ -f "$PKG_PATH" ] || die "找不到包：$PKG_PATH"
        verify_checksum "$PKG_PATH" "$strict" "$what" || exit 1
        WORK=$(mktemp -d "${TMPDIR:-/tmp}/zaobot-install-XXXXXX") || die "无法创建临时目录"
        tar xzf "$PKG_PATH" -C "$WORK" || die "解包失败：$PKG_PATH"
        if [ -f "$WORK/zaobot" ]; then
            SRC_DIR="$WORK"
        else
            found=$(find "$WORK" -maxdepth 2 -type f -name zaobot 2>/dev/null | head -n 1)
            [ -n "$found" ] || die "包里没有 zaobot 二进制"
            SRC_DIR=$(dirname "$found")
        fi
        VER=$(pkg_version_from_name "$PKG_PATH")
    fi

    SRC_BIN="$SRC_DIR/zaobot"
    [ -f "$SRC_BIN" ] || die "找不到二进制：$SRC_BIN"
    # Windows 上打包可能丢执行位；解到临时目录后补回来。
    chmod 0755 "$SRC_BIN" 2>/dev/null || true

    SRC_UNIT="$SRC_DIR/zaobot.service"
    if [ ! -f "$SRC_UNIT" ] && [ -f "$SCRIPT_DIR/zaobot.service" ]; then
        SRC_UNIT="$SCRIPT_DIR/zaobot.service"
    fi
    [ -f "$SRC_UNIT" ] || die "找不到 zaobot.service（包不完整）"

    SRC_README="$SRC_DIR/README"
    [ -f "$SRC_README" ] || SRC_README=""

    # 1.11.1 起包内带 LICENSE；旧包没有时静默跳过，不影响安装。
    SRC_LICENSE="$SRC_DIR/LICENSE"
    [ -f "$SRC_LICENSE" ] || SRC_LICENSE=""

    if [ -z "$VER" ]; then
        ver_out=$("$SRC_BIN" --version 2>/dev/null | head -n 1 || true)
        VER=$(printf '%s' "$ver_out" | awk '{ print $NF }')
    fi
    if [ -z "$VER" ]; then
        VER="${ZAOBOT_VERSION:-}"
    fi
    case "$VER" in
        ''|*[!A-Za-z0-9._-]*) die "无法确定包版本号（二进制 --version 与文件名都不可用）" ;;
    esac
    say "包版本：$VER"
}

# ── 单元与文件 ───────────────────────────────────────────────────────────
render_unit() {
    sed -e "s|/usr/local/bin/zaobot|$BIN|g" \
        -e "s|/var/lib/zaobot|$DATA|g" \
        -e "s|/usr/local/share/zaobot|$SHARE_DIR|g" \
        -e "s|--port [0-9][0-9]*|--port $PORT|" \
        -e "s|--bind [^ ]*|--bind $BIND|" \
        "$1"
}

# 最小化 RHEL/Rocky 镜像常不带 diffutils（没有 cmp），按可用工具做降级比较。
files_equal() {
    if command -v cmp >/dev/null 2>&1; then
        cmp -s "$1" "$2"
        return $?
    fi
    if command -v sha256sum >/dev/null 2>&1; then
        h1=$(sha256sum "$1" 2>/dev/null | awk '{print $1}')
        h2=$(sha256sum "$2" 2>/dev/null | awk '{print $1}')
        [ -n "$h1" ] && [ "$h1" = "$h2" ]
        return $?
    fi
    if command -v cksum >/dev/null 2>&1; then
        c1=$(cksum "$1" 2>/dev/null | awk '{print $1 ":" $2}')
        c2=$(cksum "$2" 2>/dev/null | awk '{print $1 ":" $2}')
        [ -n "$c1" ] && [ "$c1" = "$c2" ]
        return $?
    fi
    return 1
}

# RHEL / Rocky / AlmaLinux 开启 SELinux Enforcing 时，恢复二进制与 unit 的安全上下文，
# 避免 systemd 启动 /usr/local/bin/zaobot 时被 AVC 拒绝。非致命：失败只告警。
selinux_relabel() {
    [ "$TEST_MODE" -eq 1 ] && return 0
    command -v selinuxenabled >/dev/null 2>&1 || return 0
    selinuxenabled 2>/dev/null || return 0
    command -v restorecon >/dev/null 2>&1 || return 0
    restorecon -RF "$BIN" "$UNIT" "$JOBS_SERVICE" "$JOBS_TIMER" "$DATA" 2>/dev/null || warn "SELinux restorecon 失败（请检查安全上下文）"
}

install_unit() {
    mkdir -p "$UNIT_DIR" || die "无法创建 $UNIT_DIR"
    tmp="$UNIT.tmp.$$"
    render_unit "$SRC_UNIT" > "$tmp" || {
        rm -f "$tmp"
        die "生成 unit 失败"
    }
    if [ "$TLS" = "files" ]; then
        sed -i "s|--tls files|--tls files --tls-cert $ZAOBOT_TLS_CERT --tls-key $ZAOBOT_TLS_KEY|" "$tmp"             || { rm -f "$tmp"; die "写入证书参数失败"; }
    fi
    grep -q '^ExecStart=' "$tmp" || {
        rm -f "$tmp"
        die "unit 模板缺少 ExecStart"
    }

    if [ -f "$UNIT" ]; then
        if files_equal "$tmp" "$UNIT"; then
            rm -f "$tmp"
            say "unit 无变化，跳过：$UNIT"
            return 0
        fi
        if [ "${ZAOBOT_FORCE_UNIT:-0}" = "1" ]; then
            mkdir -p "$UNIT_DIR"
            cp -p "$UNIT" "$UNIT.bak-$(date -u +%Y%m%dT%H%M%SZ)" 2>/dev/null || true
            command install -m 0644 "$tmp" "$UNIT" || die "写入 unit 失败"
            rm -f "$tmp"
            say "已按 ZAOBOT_FORCE_UNIT=1 更新 unit：$UNIT"
            return 0
        fi
        rm -f "$tmp"
        warn "已存在内容不同的 unit，保留现有文件：$UNIT"
        warn "如需使用包内模板：ZAOBOT_FORCE_UNIT=1 重新执行 install。"
        return 0
    fi

    mkdir -p "$UNIT_DIR" || die "无法创建 $UNIT_DIR"
    command install -m 0644 "$tmp" "$UNIT" || die "写入 unit 失败"
    rm -f "$tmp"
    say "unit 已写入：$UNIT"
}

install_jobs_units() {
    mkdir -p "$UNIT_DIR" || die "无法创建 $UNIT_DIR"
    for name in zaobot-jobs.service zaobot-jobs.timer; do
        src="$SRC_DIR/$name"
        [ -f "$src" ] || src="$SCRIPT_DIR/$name"
        [ -f "$src" ] || die "找不到 $name（包不完整）"
        case "$name" in
            zaobot-jobs.service) dst="$JOBS_SERVICE" ;;
            *) dst="$JOBS_TIMER" ;;
        esac
        command install -m 0644 "$src" "$dst" || die "写入 $name 失败"
    done
    # 测试根模式同样只写文件：不 enable、不 start、不碰真实 systemd。
    say "计划任务单元已写入：$JOBS_SERVICE、$JOBS_TIMER"
}

install_readme() {
    if [ -n "$SRC_README" ]; then
        mkdir -p "$SHARE_DIR" || die "无法创建 $SHARE_DIR"
        command install -m 0644 "$SRC_README" "$SHARE_DIR/README" || die "写入 README 失败"
        say "说明文件：$SHARE_DIR/README"
    else
        warn "包内没有 README，跳过说明文件安装。"
    fi
    # 旧包没有 LICENSE：跳过即可，不告警也不失败。
    if [ -n "$SRC_LICENSE" ]; then
        mkdir -p "$SHARE_DIR" || die "无法创建 $SHARE_DIR"
        command install -m 0644 "$SRC_LICENSE" "$SHARE_DIR/LICENSE" || die "写入 LICENSE 失败"
    fi
}

write_version() {
    printf '%s\n' "$1" > "$VERSION_FILE.tmp" || die "写入版本文件失败"
    mv -f "$VERSION_FILE.tmp" "$VERSION_FILE" || die "更新版本文件失败"
}

read_installed_version() {
    if [ -f "$VERSION_FILE" ]; then
        v=$(cat "$VERSION_FILE" 2>/dev/null | head -n 1)
        case "$v" in
            ''|*[!A-Za-z0-9._-]*) v="" ;;
        esac
        if [ -n "$v" ]; then
            printf '%s' "$v"
            return 0
        fi
    fi
    if [ -x "$BIN" ]; then
        v=$("$BIN" --version 2>/dev/null | head -n 1 | awk '{ print $NF }' || true)
        case "$v" in
            ''|*[!A-Za-z0-9._-]*) v="" ;;
        esac
        if [ -n "$v" ]; then
            printf '%s' "$v"
            return 0
        fi
    fi
    printf 'unknown'
}

safe_name() {
    printf '%s' "$1" | tr -c 'A-Za-z0-9._-' '_'
}

backup_binary() {
    oldver=$1
    safe=$(safe_name "$oldver")
    bak="$BIN.bak-$safe"
    cp -p "$BIN" "$bak" || die "备份旧二进制失败：$bak"
    printf '%s\n' "$bak"
}

keep_two_backups() {
    # 保留最近 2 个 zaobot.bak-*；文件名里没有空格。
    if ls "$BIN".bak-* >/dev/null 2>&1; then
        ls -1t "$BIN".bak-* 2>/dev/null | tail -n +3 | while IFS= read -r old; do
            rm -f "$old"
        done
    fi
}

install_zaobot_user() {
    if [ "$TEST_MODE" -eq 1 ]; then
        say "测试模式：跳过创建系统用户 zaobot。"
        return 0
    fi
    if ! command -v useradd >/dev/null 2>&1; then
        warn "找不到 useradd，跳过创建 zaobot 用户。"
        return 0
    fi
    if ! getent group zaobot >/dev/null 2>&1; then
        groupadd -r zaobot 2>/dev/null || warn "创建 zaobot 组失败（可能已存在）"
    fi
    if ! id zaobot >/dev/null 2>&1; then
        useradd -r -g zaobot -M -d "$DATA" -s /usr/sbin/nologin \
            -c "ZaoBot service account" zaobot 2>/dev/null || \
            die "创建系统用户 zaobot 失败"
        say "已创建系统用户 zaobot（无登录 shell）。"
    fi
}

preflight_common() {
    mode_banner
    check_arch
    check_os
    check_systemd
}

print_access() {
    if [ "$TEST_MODE" -eq 1 ]; then
        say "  访问地址  http://127.0.0.1:$PORT（测试模式，进程已停止）"
        return 0
    fi
    if [ -n "${ZAOBOT_PUBLIC_HOST:-}" ]; then
        # 允许传 https://host/ 或 host；端口统一由安装配置决定。
        host=${ZAOBOT_PUBLIC_HOST#http://}
        host=${host#https://}
        host=${host%%/*}
        public=1
    else
        host=$(hostname -I 2>/dev/null | awk '{ print $1 }')
        [ -z "$host" ] && host="<本机IP>"
        public=0
    fi
    # 默认由面板自己终止 TLS，同一端口只服务 HTTPS；只有 ZAOBOT_TLS=off（本机反代）才是 HTTP。
    case "$TLS" in
        off) scheme="http" ;;
        *) scheme="https" ;;
    esac
    say "  访问地址  $scheme://$host:$PORT"
    if [ "$public" -eq 0 ]; then
        case "$host" in
            10.*|127.*|192.168.*|172.1[6-9].*|172.2[0-9].*|172.3[0-1].*)
                say "            （内网地址；公网访问请设置 ZAOBOT_PUBLIC_HOST=<公网IP或域名> 后重新安装）"
                ;;
        esac
    fi
    if [ "$TLS" = "files" ]; then
        say "            （使用自有证书，浏览器应信任该证书）"
    fi
    if command -v firewall-cmd >/dev/null 2>&1 && \
       systemctl is-active --quiet firewalld 2>/dev/null; then
        say "  放行端口  firewall-cmd --permanent --add-port=$PORT/tcp && firewall-cmd --reload"
    elif command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q '^Status: active'; then
        say "  放行端口  ufw allow $PORT/tcp"
    fi
}

print_initial_password_hint() {
    say "  初始口令  首次启动只写入服务日志（不在安装输出里猜/回显）："
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        say "            grep -A3 '初始管理员' ${RUN_LOG:-<测试日志>}"
    else
        say "            journalctl -u zaobot -n 50 --no-pager | grep -A3 '初始管理员'"
    fi
    say "  重置密码  sudo zaobot passwd --user admin"
}

check_data_permissions() {
    dperm=$(stat -c '%a' "$DATA" 2>/dev/null || echo '?')
    if [ -f "$DATA/master.key" ]; then
        kperm=$(stat -c '%a' "$DATA/master.key" 2>/dev/null || echo '?')
    else
        kperm="不存在"
    fi
    say "  权限检查  数据目录 $dperm，master.key $kperm"
    [ "$dperm" = "700" ] || warn "数据目录权限不是 0700：$dperm"
    if [ "$kperm" != "不存在" ] && [ "$kperm" != "600" ]; then
        warn "master.key 权限不是 0600：$kperm"
    fi
}

# ── install ──────────────────────────────────────────────────────────────
do_install() {
    require_root
    preflight_common
    # 包形式安装同样必须有校验和（找不到就拒绝）；解包目录形式没有校验对象。
    resolve_payload "${1:-}" required "安装"
    install_zaobot_user

    step "安装二进制到 $BIN"
    mkdir -p "$(dirname "$BIN")" || die "无法创建 $(dirname "$BIN")"
    service_stop
    if [ -f "$BIN" ]; then
        oldver=$(read_installed_version)
        bak=$(backup_binary "$oldver")
        say "已备份现有二进制：$bak"
        keep_two_backups
    fi
    command install -m 0755 "$SRC_BIN" "$BIN" || die "写入二进制失败"

    step "准备数据目录 $DATA"
    mkdir -p "$DATA" || die "无法创建数据目录"
    chmod 0700 "$DATA" || die "无法设置数据目录权限"
    if [ "$TEST_MODE" -eq 0 ] && id zaobot >/dev/null 2>&1; then
        chown zaobot:zaobot "$DATA" 2>/dev/null || true
    fi

    step "写入 systemd 单元"
    install_unit
    install_jobs_units
    install_readme
    write_version "$VER"
    selinux_relabel

    step "启动并检查"
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        RUN_LOG="$LOG_DIR/install-smoke-${VER}.log"
        say "测试模式：手动启动一次做冒烟检查（不注册 systemd）。"
        test_start
    else
        systemctl daemon-reload || die "systemctl daemon-reload 失败"
        systemctl enable zaobot >/dev/null 2>&1 || warn "systemctl enable zaobot 失败"
        service_start || die "systemctl start zaobot 失败"
    fi

    if ! wait_health; then
        err "服务没有通过健康检查（$PORT/api/health）。"
        show_log_hint
        if [ "$NO_SYSTEMD" -eq 1 ]; then
            test_stop
        else
            systemctl stop zaobot >/dev/null 2>&1 || true
        fi
        exit 1
    fi
    say "健康检查通过：127.0.0.1:$PORT/api/health（HTTP 或 HTTPS）"

    # 面板健康后才启动 timer：第一次 tick 在 15 秒后，不会撞上正在启动的服务。
    # timer 启动失败不影响面板本身，只告警。
    if [ "$NO_SYSTEMD" -eq 0 ]; then
        if systemctl enable --now zaobot-jobs.timer >/dev/null 2>&1; then
            say "计划任务定时器已启用：zaobot-jobs.timer（每 30 秒触发一次）"
        else
            warn "启用 zaobot-jobs.timer 失败：计划任务不会自动触发（面板其他功能不受影响）"
        fi
    fi

    check_data_permissions

    if [ "$NO_SYSTEMD" -eq 1 ]; then
        say "测试模式：冒烟检查通过，停止手动启动的进程。"
        test_stop
        print_initial_password_hint
        print_access
        say "  数据目录  $DATA"
        say "  单元文件  $UNIT"
        say "  安装版本  $(cat "$VERSION_FILE")"
        say "测试模式完成：未创建用户、未注册、未启动任何系统服务。"
        return 0
    fi

    say ""
    say "ZaoBot $VER 已安装并启动"
    print_access
    say "  数据目录  $DATA"
    say "  服务管理  systemctl {status,restart,stop} zaobot"
    print_initial_password_hint
    say ""
    say "下一步：登录后立即修改密码；忘记时可执行 sudo zaobot passwd --user admin"
}

# ── upgrade ──────────────────────────────────────────────────────────────
do_upgrade() {
    pkg=${1:-}
    [ -n "$pkg" ] || die "用法：sh $0 upgrade <zaobot_版本_linux_amd64.tar.gz>"
    [ -f "$pkg" ] || die "找不到升级包：$pkg"

    require_root
    preflight_common
    [ -f "$BIN" ] || die "面板尚未安装（$BIN 不存在），请先执行 install。"

    oldver=$(read_installed_version)
    say "当前版本：$oldver"

    # 校验和必须通过，且在停服务之前完成；找不到校验和同样拒绝，不提供绕过开关。
    resolve_payload "$pkg" required "升级"
    newver=$VER
    say "升级到：$newver"

    step "停止服务"
    service_stop

    step "备份旧二进制"
    bak=$(backup_binary "$oldver")
    say "备份：$bak"

    step "替换二进制（先写临时文件再 rename，避免半截文件）"
    command install -m 0755 "$SRC_BIN" "$BIN.new" || die "写入新二进制失败"
    mv -f "$BIN.new" "$BIN" || die "替换二进制失败"

    install_unit >/dev/null || true
    install_jobs_units >/dev/null || true
    selinux_relabel

    step "启动并做健康检查"
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        RUN_LOG="$LOG_DIR/upgrade-${newver}.attempt.log"
        test_start
    else
        systemctl daemon-reload >/dev/null 2>&1 || true
        service_start || {
            err "systemctl start zaobot 失败，开始回滚。"
            show_log_hint
            rollback "$bak" "$oldver" "${RUN_LOG:-}"
            exit 1
        }
    fi

    if ! wait_health; then
        err "新版本启动失败（健康检查超时）。"
        show_log_hint
        rollback "$bak" "$oldver" "${RUN_LOG:-}"
        exit 1
    fi

    write_version "$newver"
    install_readme
    keep_two_backups

    say "健康检查通过：127.0.0.1:$PORT/api/health（HTTP 或 HTTPS）"
    check_data_permissions

    # 老版本安装没有 jobs timer；升级成功后补注册。失败只告警。
    if [ "$NO_SYSTEMD" -eq 0 ]; then
        if systemctl enable --now zaobot-jobs.timer >/dev/null 2>&1; then
            say "计划任务定时器已启用：zaobot-jobs.timer"
        else
            warn "启用 zaobot-jobs.timer 失败：计划任务不会自动触发（面板其他功能不受影响）"
        fi
    fi

    if [ "$NO_SYSTEMD" -eq 1 ]; then
        say "测试模式：升级验证通过，停止手动启动的进程。"
        test_stop
        say "  旧二进制备份  $bak"
        say "  安装版本      $(cat "$VERSION_FILE")"
        say "测试模式完成：未操作任何系统服务。"
        return 0
    fi

    say ""
    say "升级完成：$oldver -> $newver"
    say "  旧二进制备份  $bak（保留最近 2 个 zaobot.bak-*）"
    say "  健康检查      http:// 或 https://127.0.0.1:$PORT/api/health"
    say "  回滚方法      sudo systemctl stop zaobot && sudo cp -p $bak $BIN && sudo systemctl start zaobot"
}

rollback() {
    bak=$1
    oldver=$2
    attempt_log=$3

    say "正在回滚到 $oldver ..."
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        test_stop
        RUN_LOG="$LOG_DIR/rollback-${oldver}.log"
    else
        systemctl stop zaobot >/dev/null 2>&1 || true
    fi

    if [ ! -f "$bak" ]; then
        err "找不到备份 $bak，无法自动回滚。请人工处理。"
        show_log_hint
        return 1
    fi
    command install -m 0755 "$bak" "$BIN" || {
        err "回滚复制失败：$bak -> $BIN"
        return 1
    }

    if [ "$NO_SYSTEMD" -eq 1 ]; then
        test_start
    else
        systemctl start zaobot || err "回滚后启动旧版本失败"
    fi

    if wait_health; then
        say "回滚成功：当前运行 $oldver。"
    else
        err "回滚后旧版本也没有通过健康检查，请人工介入。"
    fi

    if [ -n "$attempt_log" ] && [ -f "$attempt_log" ]; then
        say "新版本启动日志：$attempt_log"
    fi
    show_log_hint

    if [ "$NO_SYSTEMD" -eq 1 ]; then
        test_stop
    fi
    return 0
}

# ── nginx include 清理（uninstall --purge） ───────────────────────────────
# ZaoBot 纳管 nginx 时只新增 {conf_root}/conf.d/00-zaobot.conf，不改宿主 nginx.conf。
# 默认卸载保留这个 include；--purge 时只删除第一行带 ZaoBot 标记的文件，
# 除默认配置根外还读取 $DATA/nginx/zaobot-include-path（自定义 prefix 的线索），
# 删前先备份，nginx -t / reload 任一失败都会恢复文件并中止删数据。

nginx_conf_roots() {
    if [ -n "${ZAOBOT_NGINX_CONF_ROOTS:-}" ]; then
        printf '%s\n' "$ZAOBOT_NGINX_CONF_ROOTS" | tr ':' '\n'
        return 0
    fi
    if [ -n "${ZAOBOT_NGINX_CONF_ROOT:-}" ]; then
        printf '%s\n' "$ZAOBOT_NGINX_CONF_ROOT"
        return 0
    fi
    if [ "$TEST_MODE" -eq 1 ]; then
        # 测试根模式绝不能碰真实 /etc/nginx。
        printf '%s\n' "$TEST_ROOT/etc/nginx"
        return 0
    fi
    printf '%s\n' "/etc/nginx"
    printf '%s\n' "/www/server/nginx/conf"
}

nginx_include_is_zaobot() {
    [ -f "$1" ] || return 1
    ngx_first=$(sed -n '1p' "$1" 2>/dev/null | tr -d '\r')
    [ "$ngx_first" = "$ZAOBOT_NGINX_MARKER" ]
}

# ZaoBot 纳管时把 include 的绝对路径记录在数据目录里（自定义 prefix 如
# /opt/nginx/conf 不在默认扫描根里）。只认第一行且必须是绝对路径；
# 缺失 / 为空 / 相对路径都只警告并忽略，绝不阻断 purge。
nginx_recorded_include_path() {
    ngx_meta="$DATA/nginx/zaobot-include-path"
    if [ ! -f "$ngx_meta" ]; then
        warn "未找到 nginx 纳管元数据：$ngx_meta（未纳管 nginx 时属正常）。"
        return 0
    fi
    ngx_recorded=$(sed -n '1p' "$ngx_meta" 2>/dev/null | tr -d '\r')
    if [ -z "$ngx_recorded" ]; then
        warn "nginx 纳管元数据为空，忽略：$ngx_meta"
        return 0
    fi
    case "$ngx_recorded" in
        /*) printf '%s\n' "$ngx_recorded" ;;
        *)
            warn "nginx 纳管元数据不是绝对路径，忽略：$ngx_recorded（来自 $ngx_meta）"
            ;;
    esac
}

find_nginx_cmd() {
    if command -v nginx >/dev/null 2>&1; then
        command -v nginx
        return 0
    fi
    # 生产环境常见安装位置；测试根模式不查这些真实路径。
    if [ "$TEST_MODE" -eq 0 ]; then
        for ngx_candidate in /usr/sbin/nginx /usr/local/sbin/nginx \
            /usr/local/nginx/sbin/nginx /www/server/nginx/sbin/nginx; do
            if [ -x "$ngx_candidate" ]; then
                printf '%s' "$ngx_candidate"
                return 0
            fi
        done
    fi
    return 1
}

# 返回：0 = reload 成功；2 = 无需/不适用（测试、无 systemd、nginx 未运行）；
#       1 = nginx 在运行但 reload 失败。
reload_nginx_if_running() {
    if [ "$NO_SYSTEMD" -eq 1 ]; then
        if [ "$TEST_MODE" -eq 1 ] && [ "${ZAOBOT_TEST_NGINX_RELOAD:-0}" = "1" ]; then
            : # 仅测试根模式：用 PATH 里的假 systemctl 演练 reload
        else
            say "测试/无 systemd 模式：跳过 nginx reload。"
            return 2
        fi
    fi
    if ! command -v systemctl >/dev/null 2>&1; then
        warn "找不到 systemctl，跳过 nginx reload。"
        return 2
    fi
    if ! systemctl is-active --quiet nginx 2>/dev/null; then
        say "nginx 服务未在运行，跳过 reload。"
        return 2
    fi
    if systemctl reload nginx >/dev/null 2>&1; then
        say "已 reload nginx，使配置变更生效。"
        return 0
    fi
    warn "nginx 服务正在运行，但 systemctl reload nginx 失败。"
    return 1
}

# 恢复失败时保留 NGX_SAVED_DIR（调用方据此保留临时目录），返回 1。
restore_saved_nginx_includes() {
    [ -n "${NGX_SAVED_DIR:-}" ] || return 0
    [ -d "$NGX_SAVED_DIR" ] || return 0
    ngx_restore_failed=0
    ngx_ridx=0
    if [ -f "$NGX_SAVED_DIR/paths" ]; then
        while IFS= read -r ngx_rpath; do
            [ -n "$ngx_rpath" ] || continue
            ngx_ridx=$((ngx_ridx + 1))
            ngx_rtype=$(cat "$NGX_SAVED_DIR/type.$ngx_ridx" 2>/dev/null || true)
            if [ "$ngx_rtype" = "symlink" ]; then
                # 符号链接必须按原位置、原目标重建；相对目标仍相对链接所在目录。
                ngx_rlink=$(cat "$NGX_SAVED_DIR/link.$ngx_ridx" 2>/dev/null || true)
                if [ -z "$ngx_rlink" ]; then
                    err "找不到保存的符号链接目标，无法精确恢复：$ngx_rpath"
                    ngx_restore_failed=1
                    continue
                fi
                # 清掉可能残留的同名文件或链接，确保创建的是链接本身。
                rm -f "$ngx_rpath" 2>/dev/null || true
                if ! ln -s "$ngx_rlink" "$ngx_rpath" 2>/dev/null; then
                    err "无法恢复 include 符号链接（应为 $ngx_rpath -> $ngx_rlink）"
                    ngx_restore_failed=1
                    continue
                fi
                if [ ! -L "$ngx_rpath" ] || \
                   [ "$(readlink "$ngx_rpath" 2>/dev/null || true)" != "$ngx_rlink" ]; then
                    err "include 符号链接恢复后校验失败（应为 $ngx_rpath -> $ngx_rlink）"
                    ngx_restore_failed=1
                    continue
                fi
                say "已恢复 include 符号链接：$ngx_rpath -> $ngx_rlink"
                continue
            fi

            # 普通文件：内容 + 权限位恢复（保持原有语义）。
            ngx_rsrc="$NGX_SAVED_DIR/content.$ngx_ridx"
            if [ ! -f "$ngx_rsrc" ]; then
                err "找不到保存的 include 内容，无法恢复：$ngx_rpath"
                ngx_restore_failed=1
                continue
            fi
            ngx_rmode=$(cat "$NGX_SAVED_DIR/mode.$ngx_ridx" 2>/dev/null || true)
            case "$ngx_rmode" in
                ''|*[!0-7]*) ngx_rmode=644 ;;
            esac
            if cp -p "$ngx_rsrc" "$ngx_rpath" 2>/dev/null; then
                :
            elif cat "$ngx_rsrc" > "$ngx_rpath" 2>/dev/null; then
                :
            else
                err "恢复 include 失败：$ngx_rpath"
                ngx_restore_failed=1
                continue
            fi
            # 即使 cp -p 受文件系统限制没保住权限，也按保存的 mode 补一次。
            chmod "$ngx_rmode" "$ngx_rpath" 2>/dev/null || true
            say "已恢复 include：$ngx_rpath"
        done < "$NGX_SAVED_DIR/paths"
    fi
    if [ "$ngx_restore_failed" -ne 0 ]; then
        err "部分 nginx include 未能精确恢复，备份保留在：$NGX_SAVED_DIR"
        return 1
    fi
    rm -rf "$NGX_SAVED_DIR"
    NGX_SAVED_DIR=""
    return 0
}

# 失败回滚：能精确恢复就清掉临时目录；恢复不了则保留备份并中止 purge。
abort_nginx_purge_after_restore() {
    if restore_saved_nginx_includes; then
        rm -rf "$NGX_WORK"
        NGX_WORK=""
    else
        err "nginx include 未能全部精确恢复，已保留备份目录：$NGX_SAVED_DIR"
        err "请按 paths/type/link/content 记录人工恢复后，重新执行 uninstall --purge。"
        err "数据目录未删除：$DATA"
    fi
    return 1
}

save_and_remove_nginx_include() {
    ngx_file=$1
    [ -f "$ngx_file" ] || return 0

    # 同一个文件可能既落在默认扫描根里、又被纳管元数据指向；只处理一次。
    ngx_seen=0
    if [ -f "$NGX_WORK/seen" ]; then
        while IFS= read -r ngx_seen_path; do
            if [ "$ngx_seen_path" = "$ngx_file" ]; then
                ngx_seen=1
                break
            fi
        done < "$NGX_WORK/seen"
    fi
    [ "$ngx_seen" -eq 1 ] && return 0
    if ! printf '%s\n' "$ngx_file" >> "$NGX_WORK/seen"; then
        err "无法写入临时去重清单，中止 purge：$ngx_file"
        return 1
    fi

    if ! nginx_include_is_zaobot "$ngx_file"; then
        warn "发现 $ngx_file，但第一行没有 ZaoBot 生成标记，已保留（不删除）。"
        return 0
    fi

    ngx_save_idx=$((NGX_SAVED + 1))
    ngx_saved_type="$NGX_SAVED_DIR/type.$ngx_save_idx"
    ngx_saved_content="$NGX_SAVED_DIR/content.$ngx_save_idx"
    ngx_saved_mode="$NGX_SAVED_DIR/mode.$ngx_save_idx"
    ngx_saved_link="$NGX_SAVED_DIR/link.$ngx_save_idx"

    if [ -L "$ngx_file" ]; then
        # 符号链接：记录链接目标（可能是相对路径），恢复时按原位置重建。
        # 内容属于链接目标，删除链接不会影响它，因此不需要备份内容。
        if ! ngx_link_target=$(readlink "$ngx_file" 2>/dev/null) || \
           [ -z "$ngx_link_target" ]; then
            err "无法读取 include 符号链接目标，中止 purge：$ngx_file"
            return 1
        fi
        if ! printf '%s\n' "symlink" > "$ngx_saved_type" || \
           ! printf '%s\n' "$ngx_link_target" > "$ngx_saved_link"; then
            rm -f "$ngx_saved_type" "$ngx_saved_link"
            err "无法保存 include 符号链接信息，中止 purge：$ngx_file"
            return 1
        fi
    else
        if ! printf '%s\n' "file" > "$ngx_saved_type"; then
            err "无法写入 include 类型记录，中止 purge：$ngx_file"
            return 1
        fi
        if ! cp -p "$ngx_file" "$ngx_saved_content" 2>/dev/null; then
            if ! cp "$ngx_file" "$ngx_saved_content" 2>/dev/null; then
                rm -f "$ngx_saved_content"
                err "无法保存 include 内容，中止 purge：$ngx_file"
                return 1
            fi
        fi
        ngx_mode=$(stat -c '%a' "$ngx_file" 2>/dev/null || true)
        case "$ngx_mode" in
            ''|*[!0-7]*) ngx_mode=644 ;;
        esac
        if ! printf '%s\n' "$ngx_mode" > "$ngx_saved_mode"; then
            err "无法写入临时权限记录，中止 purge：$ngx_file"
            return 1
        fi
    fi
    if ! printf '%s\n' "$ngx_file" >> "$NGX_SAVED_DIR/paths"; then
        err "无法写入临时恢复清单，中止 purge：$ngx_file"
        return 1
    fi
    NGX_SAVED=$ngx_save_idx

    if ! rm -f "$ngx_file"; then
        err "无法删除 include，中止 purge：$ngx_file"
        return 1
    fi
    NGX_REMOVED=$((NGX_REMOVED + 1))
    say "已移除 ZaoBot 生成的 nginx include：$ngx_file"
    return 0
}

purge_zaobot_nginx_includes() {
    NGX_SAVED=0
    NGX_REMOVED=0
    NGX_VALIDATED=0
    NGX_SAVED_DIR=""

    NGX_WORK=$(mktemp -d "${TMPDIR:-/tmp}/zaobot-nginx-purge-XXXXXX") || {
        err "无法创建临时目录，中止 purge（数据目录未删除）。"
        return 1
    }
    NGX_SAVED_DIR="$NGX_WORK/includes"
    if ! mkdir -p "$NGX_SAVED_DIR" || ! : > "$NGX_SAVED_DIR/paths"; then
        err "无法准备临时目录，中止 purge（数据目录未删除）。"
        rm -rf "$NGX_WORK"
        NGX_WORK=""
        return 1
    fi
    if ! nginx_conf_roots > "$NGX_WORK/roots"; then
        err "无法读取 nginx 配置根列表，中止 purge（数据目录未删除）。"
        rm -rf "$NGX_WORK"
        NGX_WORK=""
        return 1
    fi

    # 先移除所有 conf root 下的 ZaoBot include，最后只做一次 nginx -t。
    while IFS= read -r NGX_ROOT; do
        [ -n "$NGX_ROOT" ] || continue
        while :; do
            case "$NGX_ROOT" in
                */) NGX_ROOT=${NGX_ROOT%/} ;;
                *) break ;;
            esac
        done
        [ -n "$NGX_ROOT" ] || continue
        [ -d "$NGX_ROOT" ] || continue

        if ! save_and_remove_nginx_include "$NGX_ROOT/conf.d/00-zaobot.conf" || \
           ! save_and_remove_nginx_include "$NGX_ROOT/00-zaobot.conf"; then
            abort_nginx_purge_after_restore
            return 1
        fi
    done < "$NGX_WORK/roots"

    # 纳管时记录的 include 可能位于默认扫描根之外（自定义 nginx prefix）。
    # 仍然只删第一行带 ZaoBot 标记的文件；与上面扫描到的路径自动去重。
    NGX_RECORDED=$(nginx_recorded_include_path)
    if [ -n "$NGX_RECORDED" ]; then
        if ! save_and_remove_nginx_include "$NGX_RECORDED"; then
            abort_nginx_purge_after_restore
            return 1
        fi
    fi

    if [ "$NGX_REMOVED" -eq 0 ]; then
        say "未发现带 ZaoBot 标记的 nginx include（00-zaobot.conf），跳过 nginx 配置清理。"
        rm -rf "$NGX_WORK"
        NGX_WORK=""
        return 0
    fi

    NGX_CMD=$(find_nginx_cmd 2>/dev/null || true)
    if [ -n "$NGX_CMD" ]; then
        "$NGX_CMD" -t > "$NGX_WORK/nginx-t.log" 2>&1
        ngx_rc=$?
        if [ "$ngx_rc" -ne 0 ]; then
            err "nginx -t 校验失败（退出码 $ngx_rc）：很可能由宿主原有 nginx 配置引起。"
            if [ -s "$NGX_WORK/nginx-t.log" ]; then
                sed -n '1,20p' "$NGX_WORK/nginx-t.log" >&2
            else
                err "nginx -t 没有输出详细信息。"
            fi
            abort_nginx_purge_after_restore
            return 1
        fi
        say "nginx -t 校验通过。"
        NGX_VALIDATED=1
    else
        warn "找不到 nginx 命令，无法执行 nginx -t 校验。"
        warn "仍会移除 ZaoBot include，避免 purge 后 nginx 引用已删除的 ZaoBot 目录。"
    fi

    if [ "$NGX_VALIDATED" -eq 1 ]; then
        reload_nginx_if_running
        ngx_reload_rc=$?
        if [ "$ngx_reload_rc" -eq 1 ]; then
            err "nginx reload 失败，按失败处理：恢复 ZaoBot include 并回滚到清理前的配置。"
            if restore_saved_nginx_includes; then
                reload_nginx_if_running
                ngx_reload_back_rc=$?
                if [ "$ngx_reload_back_rc" -eq 0 ]; then
                    say "已重新 reload nginx，恢复到清理前的旧配置。"
                elif [ "$ngx_reload_back_rc" -eq 2 ]; then
                    say "当前环境无法自动 reload，include 已恢复；请手动确认 nginx 状态。"
                else
                    warn "恢复 include 后再次 reload 仍失败，请人工检查 nginx 配置与运行状态。"
                fi
                rm -rf "$NGX_WORK"
                NGX_WORK=""
            else
                err "include 未能全部精确恢复，已保留备份目录：$NGX_SAVED_DIR"
                err "请按 paths/type/link/content 记录人工恢复后，重新执行 uninstall --purge。"
                err "数据目录未删除：$DATA"
            fi
            return 1
        fi
    else
        say "未执行 nginx -t 校验，跳过自动 reload；请手动确认配置后 reload nginx。"
    fi

    rm -rf "$NGX_WORK"
    NGX_WORK=""
    return 0
}

# ── uninstall ────────────────────────────────────────────────────────────
do_uninstall() {
    arg=${1:-}
    case "$arg" in
        ''|--purge) ;;
        *) die "用法：sh $0 uninstall [--purge]" ;;
    esac

    require_root
    mode_banner
    step "停止服务"
    if [ "$NO_SYSTEMD" -eq 0 ]; then
        if command -v systemctl >/dev/null 2>&1; then
            # 先停计划任务，避免卸载过程中 timer 再发 SIGUSR1。
            systemctl disable --now zaobot-jobs.timer >/dev/null 2>&1 || true
            systemctl stop zaobot >/dev/null 2>&1 || true
            systemctl disable zaobot >/dev/null 2>&1 || true
        else
            warn "没有 systemctl，跳过停止/禁用。"
        fi
    else
        test_stop
    fi

    # purge 的 nginx 清理放在删二进制/单元之前：校验或 reload 失败时
    # 安装文件和数据目录都还在，不会留下“二进制已删、数据还在”的半卸载状态。
    if [ "$arg" = "--purge" ]; then
        step "清理 ZaoBot 生成的 nginx include"
        if ! purge_zaobot_nginx_includes; then
            err "purge 已中止，数据目录未删除：$DATA"
            exit 1
        fi
    fi

    step "删除单元与二进制"
    rm -f "$UNIT" "$JOBS_SERVICE" "$JOBS_TIMER"
    if [ "$NO_SYSTEMD" -eq 0 ] && command -v systemctl >/dev/null 2>&1; then
        systemctl daemon-reload >/dev/null 2>&1 || true
    fi
    rm -f "$BIN" "$BIN.new" "$VERSION_FILE" "$PID_FILE"
    if ls "$BIN".bak-* >/dev/null 2>&1; then
        rm -f "$BIN".bak-*
    fi
    rm -rf "$SHARE_DIR"

    if [ "$arg" = "--purge" ]; then
        step "清除数据目录 $DATA"
        rm -rf "$DATA"
        say "数据目录已删除。"
        say "系统用户 zaobot 未自动删除；确认不需要后可执行：userdel zaobot"
    else
        say "二进制与 unit 已删除；数据目录保留：$DATA"
        say "ZaoBot 生成的 nginx 接管配置（conf.d/00-zaobot.conf，如存在）未做改动。"
        say "ZaoBot 管理的站点仍在服务。"
        if [ -d "$DATA/nginx/sites-enabled" ] && \
           ls "$DATA/nginx/sites-enabled"/*.conf >/dev/null 2>&1; then
            say "ZaoBot 站点配置仍保留在 $DATA/nginx/sites-enabled，nginx 可以继续读取。"
        fi
        say "彻底移除（包括 nginx 接管配置和数据目录）：sh $0 uninstall --purge"
    fi
    say "卸载完成。"
}

usage() {
    cat <<'EOF'
ZaoBot 安装脚本

用法：
  sh install.sh install [package.tar.gz]     安装（或覆盖安装）
  sh install.sh upgrade <package.tar.gz>     升级（自动校验 + 失败回滚）
  sh install.sh uninstall [--purge]          卸载（默认保留数据目录与 nginx 接管配置）

测试根模式（不碰系统目录、不碰 systemd）：
  ZAOBOT_TEST_ROOT=/tmp/zaobot-install-test ZAOBOT_NO_SYSTEMD=1 \
    sh install.sh install
  ZAOBOT_TEST_ROOT=/tmp/zaobot-install-test ZAOBOT_NO_SYSTEMD=1 \
    sh install.sh upgrade ./zaobot_0.1.1_linux_amd64.tar.gz

环境变量见脚本头部注释。
EOF
}

case "${1:-}" in
    install)   do_install "${2:-}" ;;
    upgrade)   do_upgrade "${2:-}" ;;
    uninstall) do_uninstall "${2:-}" ;;
    -h|--help|"") usage ;;
    *) die "未知命令：$1（可用：install / upgrade / uninstall）" ;;
esac
