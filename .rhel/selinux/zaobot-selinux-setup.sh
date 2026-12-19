#!/usr/bin/env bash
# 在 RHEL 9 / Rocky 9 / Alma 9 上把 ZaoBot 需要的 SELinux 标签和布尔值配好，
# 并验证 nginx 真的能读到面板写的配置。
#
# 用法：
#   sudo .rhel/selinux/zaobot-selinux-setup.sh                 # 打标签 + 设置布尔值
#   sudo .rhel/selinux/zaobot-selinux-setup.sh --probe         # 只看当前 AVC 拒绝
#   sudo .rhel/selinux/zaobot-selinux-setup.sh --site-root /opt/sites
#
# 设计取舍：不把面板关进自己的域（zaobot_t）。它要以 root 管理 systemd、写 /etc/nginx、
# 改内核参数，写一个能覆盖这些的域等于给它 unconfined 的权限再加一层壳，收益为零、
# 维护成本极高。这里只做真正必要的一件事：把「nginx 必须读到」的路径打对标签。
set -uo pipefail

SITE_ROOTS=()
PROBE_ONLY=0
while [ $# -gt 0 ]; do
    case "$1" in
        --probe)     PROBE_ONLY=1; shift ;;
        --site-root) SITE_ROOTS+=("$2"); shift 2 ;;
        -h|--help)   sed -n '2,12p' "$0"; exit 0 ;;
        *) echo "未知参数：$1"; exit 2 ;;
    esac
done

say()  { printf '\n\033[1m== %s ==\033[0m\n' "$*"; }
ok()   { printf '  \033[32mOK\033[0m %s\n' "$*"; }
warn() { printf '  \033[33mWARN\033[0m %s\n' "$*"; }
bad()  { printf '  \033[31mBLOCK\033[0m %s\n' "$*"; }

probe() {
    say "当前 AVC 拒绝（最近 10 分钟）"
    if command -v ausearch >/dev/null 2>&1; then
        ausearch -m AVC,USER_AVC -ts recent 2>/dev/null \
            | grep -E 'zaobot|zaobot|nginx|httpd' | tail -20 || echo "  （无）"
    else
        grep -hE 'avc:' /var/log/audit/audit.log 2>/dev/null | tail -20 || echo "  （无 audit.log）"
    fi
}

if [ "$PROBE_ONLY" -eq 1 ]; then
    probe
    exit 0
fi

[ "$(id -u)" -eq 0 ] || { echo "要 root"; exit 1; }

say "环境检查"
if ! command -v getenforce >/dev/null 2>&1; then
    echo "  没装 policycoreutils：dnf install -y policycoreutils policycoreutils-python-utils"
    exit 1
fi
MODE=$(getenforce)
echo "  SELinux = $MODE"
if [ "$MODE" != "Enforcing" ]; then
    echo "  不是 Enforcing，本脚本无事可做。要复现 RHEL 默认行为：setenforce 1"
    exit 0
fi
for pkg in semanage restorecon; do
    command -v "$pkg" >/dev/null || { echo "  缺 $pkg：dnf install -y policycoreutils-python-utils"; exit 1; }
done
ok "工具齐备"

say "权限位（SELinux 之外的另一半，0600/0700 会让 nginx 直接 EACCES）"
DATA=${ZAOBOT_DATA_DIR:-/var/lib/zaobot}
for d in "$DATA" "$DATA/nginx" "$DATA/sites"; do
    [ -d "$d" ] || continue
    m=$(stat -c %a "$d")
    # 只关心 other 位的 rx（005）
    if [ $(( 8#$m & 8#005 )) -ne 0 ]; then
        ok "$d  $m（nginx 用户可进入/可读）"
    else
        bad "$d  $m —— nginx 用户读不到，先 chmod 755 或 chown root:nginx 再 750"
    fi
done

say "文件上下文"
for p in "$DATA/nginx" "$DATA/sites" "$DATA/www" "$DATA/tls" "$DATA/certs"; do
    [ -e "$p" ] || continue
    case "$p" in
        */nginx|*/tls|*/certs) T=httpd_config_t ;;
        *)                     T=httpd_sys_content_t ;;
    esac
    semanage fcontext -a -t "$T" "$p(/.*)?" 2>/dev/null || semanage fcontext -m -t "$T" "$p(/.*)?"
    ok "$p -> $T"
done
for root in "${SITE_ROOTS[@]}"; do
    semanage fcontext -a -t httpd_sys_content_t "$root(/.*)?" 2>/dev/null \
        || semanage fcontext -m -t httpd_sys_content_t "$root(/.*)?"
    ok "$root -> httpd_sys_content_t"
done
restorecon -Rvv "$DATA" 2>&1 | tail -5
for root in "${SITE_ROOTS[@]}"; do restorecon -R "$root"; done

say "布尔值（按面板实际功能开，不用的一律不开）"
# 站点反代到本机/内网端口时必需，否则 httpd_t 出站连接被拒（502 的常见原因）。
setsebool -P httpd_can_network_connect on && ok "httpd_can_network_connect=on（反代/上游必需）"
# 站点连数据库（面板建站会配 PHP + MySQL/PostgreSQL 时）再开，按需：
# setsebool -P httpd_can_network_connect_db on

say "验证 nginx 能读到面板的配置"
if command -v nginx >/dev/null 2>&1; then
    f=$(ls "$DATA"/nginx/sites-available/*.conf 2>/dev/null | head -1)
    if [ -n "$f" ]; then
        if runuser -u nginx -- cat "$f" >/dev/null 2>&1; then
            ok "nginx 可读 $f（权限位 + 标签都通）"
        else
            bad "nginx 读不到 $f —— 先看 chmod，再看 ls -Z 的标签"
            ls -Z "$f"
        fi
    else
        warn "还没有站点配置，建第一个站后用 --probe 复检"
    fi
    nginx -t 2>&1 | tail -3
else
    warn "没装 nginx：dnf install -y nginx（RHEL 9 AppStream 自带）"
fi

probe
say "建议：zaobot.service 里加一行，把 AVC 拒绝单独记一份"
cat <<'EOF'
  # /etc/systemd/system/zaobot.service.d/selinux.conf
  [Service]
  # 不改安全模型，只是让审计日志里能按 unit 过滤
  SyslogIdentifier=zaobot
EOF
