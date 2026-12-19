#!/bin/sh
# uninstall nginx 接管配置清理的演练脚本。
#
# 所有路径都在 mktemp 创建的一次性目录下；通过 ZAOBOT_TEST_ROOT + ZAOBOT_NO_SYSTEMD=1
# 运行 install.sh，并用 PATH 里的假 nginx / 假 systemctl 记录调用。
# 不碰真实 /etc/nginx、真实 systemd、Docker 或任何宿主配置。
#
# 用法：sh scripts/test-uninstall-nginx.sh
#      dash scripts/test-uninstall-nginx.sh   （可选，验证 POSIX sh 兼容）

set -u

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd) || exit 1
INSTALL="$SCRIPT_DIR/install.sh"
[ -f "$INSTALL" ] || {
    printf '[错误] 找不到 %s\n' "$INSTALL" >&2
    exit 1
}

TMP=$(mktemp -d "${TMPDIR:-/tmp}/zaobot-uninstall-test-XXXXXX") || exit 1
trap 'rm -rf "$TMP"' EXIT HUP INT TERM

# install.sh purge 的临时备份目录也放进本次测试目录，trap 统一清理。
mkdir -p "$TMP/tmp" || exit 1
TMPDIR="$TMP/tmp"
export TMPDIR

# Windows/MSYS 下 ln -s 默认会退化成普通文件复制；符号链接用例需要真实链接。
case "$(uname -s 2>/dev/null || true)" in
    MINGW*|MSYS*)
        MSYS=winsymlinks:nativestrict
        export MSYS
        ;;
esac

FAKE_BIN="$TMP/fake-bin"
mkdir -p "$FAKE_BIN" || exit 1

cat > "$FAKE_BIN/nginx" <<'FAKE_NGINX'
#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_NGINX_LOG"
if [ "${FAKE_NGINX_RESULT:-ok}" = "fail" ]; then
    printf 'nginx: [emerg] fake nginx -t failure for test\n' >&2
    exit 1
fi
exit 0
FAKE_NGINX
chmod +x "$FAKE_BIN/nginx"

cat > "$FAKE_BIN/systemctl" <<'FAKE_SYSTEMCTL'
#!/bin/sh
printf '%s\n' "$*" >> "$FAKE_SYSTEMCTL_LOG"
case "$1" in
    is-active)
        exit 0
        ;;
    reload)
        fake_n=0
        if [ -f "$FAKE_SYSTEMCTL_STATE" ]; then
            fake_n=$(cat "$FAKE_SYSTEMCTL_STATE" 2>/dev/null || printf '0')
        fi
        fake_n=$((fake_n + 1))
        printf '%s\n' "$fake_n" > "$FAKE_SYSTEMCTL_STATE"
        case "${FAKE_SYSTEMCTL_RELOAD_RESULT:-ok}" in
            fail)
                exit 1
                ;;
            fail-first)
                [ "$fake_n" -eq 1 ] && exit 1
                exit 0
                ;;
            *)
                exit 0
                ;;
        esac
        ;;
esac
exit 0
FAKE_SYSTEMCTL
chmod +x "$FAKE_BIN/systemctl"

# 只用于演练“恢复符号链接失败”：默认透传给真实 ln。
REAL_LN=$(command -v ln 2>/dev/null || true)
FAKE_LN_OK=1
if [ -n "$REAL_LN" ]; then
    {
        printf '#!/bin/sh\n'
        printf 'if [ "${FAKE_LN_RESULT:-ok}" = "fail" ]; then\n'
        printf '    printf "fake ln failure\\n" >&2\n'
        printf '    exit 1\n'
        printf 'fi\n'
        printf 'exec "%s" "$@"\n' "$REAL_LN"
    } > "$FAKE_BIN/ln" 2>/dev/null || FAKE_LN_OK=0
    [ "$FAKE_LN_OK" -eq 1 ] && { chmod +x "$FAKE_BIN/ln" 2>/dev/null || FAKE_LN_OK=0; }
else
    FAKE_LN_OK=0
fi

# 探测当前环境能否创建真实符号链接（MSYS 已开启 nativestrict）。
SYMLINK_OK=1
printf 'probe\n' > "$TMP/symlink-probe-target" || SYMLINK_OK=0
if [ "$SYMLINK_OK" -eq 1 ]; then
    if ! ln -s symlink-probe-target "$TMP/symlink-probe-link" 2>/dev/null || \
       [ ! -L "$TMP/symlink-probe-link" ]; then
        SYMLINK_OK=0
    fi
fi
rm -f "$TMP/symlink-probe-link" "$TMP/symlink-probe-target"

ORIG_PATH=$PATH
SH_BIN=$(command -v sh 2>/dev/null || true)
[ -n "$SH_BIN" ] || SH_BIN=sh

# 演练“找不到 nginx 命令”时，需要一条不含 nginx 的最小 PATH。
# 只把 uninstall 需要的命令放到一次性目录里；构造失败就跳过该用例。
MIN_BIN="$TMP/min-bin"
MIN_BIN_OK=1
mkdir -p "$MIN_BIN" || MIN_BIN_OK=0
for min_cmd in dirname sed id cat rm ls mktemp mkdir cp stat tr sleep chmod; do
    [ "$MIN_BIN_OK" -eq 1 ] || break
    min_path=$(command -v "$min_cmd" 2>/dev/null || true)
    if [ -z "$min_path" ]; then
        MIN_BIN_OK=0
        break
    fi
    # 用绝对路径 wrapper，而不是复制二进制：Windows/MSYS 下复制会丢 DLL 搜索路径。
    if ! {
        printf '#!/bin/sh\n'
        printf 'exec "%s" "$@"\n' "$min_path"
    } > "$MIN_BIN/$min_cmd" 2>/dev/null; then
        MIN_BIN_OK=0
        break
    fi
    chmod +x "$MIN_BIN/$min_cmd" 2>/dev/null || MIN_BIN_OK=0
done

MARKER='# 由 ZaoBot 生成，删除本文件即可让 ZaoBot 停止接管 nginx。'

PASS=0
FAIL=0
ok()  { printf 'PASS  %s\n' "$*"; PASS=$((PASS + 1)); }
bad() { printf 'FAIL  %s\n' "$*"; FAIL=$((FAIL + 1)); }

mk_marked_include() {
    mkdir -p "$(dirname "$1")" || return 1
    {
        printf '%s\n' "$MARKER"
        printf '%s\n' '# 站点文件在 /test/zaobot/nginx/sites-available，与系统原有的 sites-available 物理隔离。'
        printf '%s\n' 'include /test/zaobot/nginx/sites-enabled/*.conf;'
    } > "$1"
}

mk_data() {
    mkdir -p "$1/var/lib/zaobot" || return 1
    printf '%s\n' 'test-sentinel' > "$1/var/lib/zaobot/master.key"
}

check_absent() {
    if [ -e "$1" ]; then
        bad "$2（仍存在：$1）"
    else
        ok "$2"
    fi
}

check_present() {
    if [ -e "$1" ]; then
        ok "$2"
    else
        bad "$2（不存在：$1）"
    fi
}

check_same() {
    if cmp -s "$1" "$2"; then
        ok "$3"
    else
        bad "$3（内容或路径不一致：$1）"
    fi
}

check_contains() {
    if grep -Fq -- "$2" "$1" 2>/dev/null; then
        ok "$3"
    else
        bad "$3（输出里找不到：$2）"
    fi
}

check_link_target() {
    if [ -L "$1" ] && [ "$(readlink "$1" 2>/dev/null || true)" = "$2" ]; then
        ok "$3"
    else
        check_actual_link=$(readlink "$1" 2>/dev/null || true)
        bad "$3（期望链接 $2，实际：${check_actual_link:-不是符号链接}）"
    fi
}

check_line_count() {
    check_n=$(grep -c -- "$2" "$1" 2>/dev/null || true)
    [ -n "$check_n" ] || check_n=0
    if [ "$check_n" -eq "$3" ]; then
        ok "$4"
    else
        bad "$4（期望 $3 行，实际 $check_n 行）"
    fi
}

# 每个用例独立的环境。
CASE_NGINX_RESULT=ok
CASE_SYSTEMCTL_RESULT=ok
CASE_LN_RESULT=ok
CASE_TEST_RELOAD=0
CASE_CONF_ROOTS=""
CASE_MINIMAL_PATH=0
CASE_NGINX_LOG=""
CASE_SYSTEMCTL_LOG=""
CASE_SYSTEMCTL_STATE=""

run_uninstall() {
    case_root=$1
    shift
    if [ "$CASE_MINIMAL_PATH" -eq 1 ]; then
        case_path=$MIN_BIN
    else
        case_path="$FAKE_BIN:$ORIG_PATH"
    fi
    PATH="$case_path" \
    ZAOBOT_TEST_ROOT="$case_root" \
    ZAOBOT_NO_SYSTEMD=1 \
    ZAOBOT_TEST_NGINX_RELOAD="$CASE_TEST_RELOAD" \
    ZAOBOT_NGINX_CONF_ROOTS="$CASE_CONF_ROOTS" \
    FAKE_NGINX_LOG="$CASE_NGINX_LOG" \
    FAKE_NGINX_RESULT="$CASE_NGINX_RESULT" \
    FAKE_LN_RESULT="$CASE_LN_RESULT" \
    FAKE_SYSTEMCTL_LOG="$CASE_SYSTEMCTL_LOG" \
    FAKE_SYSTEMCTL_RELOAD_RESULT="$CASE_SYSTEMCTL_RESULT" \
    FAKE_SYSTEMCTL_STATE="$CASE_SYSTEMCTL_STATE" \
    "$SH_BIN" "$INSTALL" uninstall "$@"
}

reset_case_env() {
    CASE_NGINX_RESULT=ok
    CASE_SYSTEMCTL_RESULT=ok
    CASE_LN_RESULT=ok
    CASE_TEST_RELOAD=0
    CASE_CONF_ROOTS=""
    CASE_MINIMAL_PATH=0
    CASE_NGINX_LOG="$1/nginx-args.log"
    CASE_SYSTEMCTL_LOG="$1/systemctl-args.log"
    CASE_SYSTEMCTL_STATE="$1/systemctl-reload.count"
    : > "$CASE_NGINX_LOG"
    : > "$CASE_SYSTEMCTL_LOG"
}

printf '== 1. 带标记的 include：purge 删除文件、nginx -t 通过、数据目录被删 ==\n'
R="$TMP/case1"
mkdir -p "$R" || exit 1
reset_case_env "$R"
INC="$R/etc/nginx/conf.d/00-zaobot.conf"
mk_marked_include "$INC" || exit 1
cp "$INC" "$R/expected.conf"
mk_data "$R" || exit 1
mkdir -p "$R/etc/nginx/sites-available" "$R/etc/nginx/certs"
printf 'host site\n' > "$R/etc/nginx/sites-available/host.conf"
printf 'host cert\n' > "$R/etc/nginx/certs/host.pem"
run_uninstall "$R" --purge > "$R/out.log" 2>&1
rc=$?
[ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
check_absent "$INC" "ZaoBot include 已删除"
check_absent "$R/var/lib/zaobot" "数据目录已删除"
check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "只调用一次 nginx -t"
check_present "$R/etc/nginx/sites-available/host.conf" "宿主站点配置未被触碰"
check_present "$R/etc/nginx/certs/host.pem" "宿主证书未被触碰"

printf '\n== 2. 多个 conf root：先全部移除，nginx -t 失败后全部恢复并保留数据 ==\n'
R="$TMP/case2"
mkdir -p "$R" || exit 1
reset_case_env "$R"
ROOT_A="$R/etc/nginx"
ROOT_B="$R/www/server/nginx/conf"
INC_A="$ROOT_A/conf.d/00-zaobot.conf"
INC_B="$ROOT_B/00-zaobot.conf"
mk_marked_include "$INC_A" || exit 1
mk_marked_include "$INC_B" || exit 1
cp "$INC_A" "$R/expected-a.conf"
cp "$INC_B" "$R/expected-b.conf"
mk_data "$R" || exit 1
CASE_NGINX_RESULT=fail
CASE_CONF_ROOTS="$ROOT_A:$ROOT_B"
run_uninstall "$R" --purge > "$R/out.log" 2>&1
rc=$?
[ "$rc" -ne 0 ] && ok "nginx -t 失败时退出码非 0：$rc" || bad "nginx -t 失败却返回 0"
check_present "$INC_A" "第一个 include 已恢复"
check_present "$INC_B" "第二个 include 已恢复"
check_same "$INC_A" "$R/expected-a.conf" "第一个 include 内容一致"
check_same "$INC_B" "$R/expected-b.conf" "第二个 include 内容一致"
check_present "$R/var/lib/zaobot/master.key" "数据目录仍保留"
check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "全部移除后只统一校验一次"
check_contains "$R/out.log" "nginx -t 校验失败" "错误里说明了 nginx -t 失败"
check_contains "$R/out.log" "purge 已中止" "输出明确说明 purge 已中止"

printf '\n== 3. 同名但没有 ZaoBot 标记：保留文件，数据清理继续 ==\n'
R="$TMP/case3"
mkdir -p "$R" || exit 1
reset_case_env "$R"
INC="$R/etc/nginx/conf.d/00-zaobot.conf"
mkdir -p "$(dirname "$INC")"
printf '%s\n' '# 用户自己维护的配置' 'server { listen 8080; }' > "$INC"
cp "$INC" "$R/expected.conf"
mk_data "$R" || exit 1
run_uninstall "$R" --purge > "$R/out.log" 2>&1
rc=$?
[ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
check_present "$INC" "无标记文件被保留"
check_same "$INC" "$R/expected.conf" "无标记文件内容未变"
check_absent "$R/var/lib/zaobot" "数据目录仍按 purge 删除"
check_contains "$R/out.log" "没有 ZaoBot 生成标记" "输出给出了保留警告"
check_line_count "$CASE_NGINX_LOG" '^-t$' 0 "没有移除文件时不调用 nginx -t"

printf '\n== 4. 默认 uninstall：保留 include 与数据目录，站点继续由 nginx 服务 ==\n'
R="$TMP/case4"
mkdir -p "$R" || exit 1
reset_case_env "$R"
INC="$R/etc/nginx/conf.d/00-zaobot.conf"
mk_marked_include "$INC" || exit 1
cp "$INC" "$R/expected.conf"
mk_data "$R" || exit 1
mkdir -p "$R/var/lib/zaobot/nginx/sites-enabled"
printf 'server {}\n' > "$R/var/lib/zaobot/nginx/sites-enabled/site.conf"
run_uninstall "$R" > "$R/out.log" 2>&1
rc=$?
[ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
check_present "$INC" "include 被保留"
check_same "$INC" "$R/expected.conf" "include 内容未变"
check_present "$R/var/lib/zaobot/master.key" "数据目录被保留"
check_contains "$R/out.log" "ZaoBot 管理的站点仍在服务" "输出说明站点仍在服务"
check_contains "$R/out.log" "nginx 可以继续读取" "输出说明 nginx 仍能读取站点配置"
check_contains "$R/out.log" "uninstall --purge" "输出提示彻底移除方式"
check_line_count "$CASE_NGINX_LOG" '^-t$' 0 "默认卸载不调用 nginx -t"

printf '\n== 5. reload 失败：恢复 include、尝试 reload 回旧配置、中止删数据 ==\n'
R="$TMP/case5"
mkdir -p "$R" || exit 1
reset_case_env "$R"
INC="$R/etc/nginx/conf.d/00-zaobot.conf"
mk_marked_include "$INC" || exit 1
cp "$INC" "$R/expected.conf"
mk_data "$R" || exit 1
CASE_TEST_RELOAD=1
CASE_SYSTEMCTL_RESULT=fail-first
run_uninstall "$R" --purge > "$R/out.log" 2>&1
rc=$?
[ "$rc" -ne 0 ] && ok "reload 失败时退出码非 0：$rc" || bad "reload 失败却返回 0"
check_present "$INC" "reload 失败后 include 已恢复"
check_same "$INC" "$R/expected.conf" "恢复的 include 内容一致"
check_present "$R/var/lib/zaobot/master.key" "reload 失败后数据目录仍保留"
check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "reload 前执行过一次 nginx -t"
check_line_count "$CASE_SYSTEMCTL_LOG" '^reload nginx$' 2 "失败后再次 reload 回旧配置"
check_contains "$R/out.log" "nginx reload 失败" "输出说明 reload 失败"
check_contains "$R/out.log" "已重新 reload nginx" "输出说明已尝试 reload 回旧配置"

printf '\n== 6. 多个 conf root 都带标记且校验通过：全部删除，只校验一次 ==\n'
R="$TMP/case6"
mkdir -p "$R" || exit 1
reset_case_env "$R"
ROOT_A="$R/etc/nginx"
ROOT_B="$R/www/server/nginx/conf"
INC_A="$ROOT_A/conf.d/00-zaobot.conf"
INC_B="$ROOT_B/00-zaobot.conf"
mk_marked_include "$INC_A" || exit 1
mk_marked_include "$INC_B" || exit 1
mk_data "$R" || exit 1
CASE_CONF_ROOTS="$ROOT_A:$ROOT_B"
run_uninstall "$R" --purge > "$R/out.log" 2>&1
rc=$?
[ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
check_absent "$INC_A" "第一个 include 已删除"
check_absent "$INC_B" "第二个 include 已删除"
check_absent "$R/var/lib/zaobot" "数据目录已删除"
check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "全部移除后只统一校验一次"

printf '\n== 7. 找不到 nginx 命令：警告但仍移除 include，数据清理继续 ==\n'
if [ "$MIN_BIN_OK" -ne 1 ]; then
    printf 'SKIP  当前环境无法构造不含 nginx 的最小 PATH\n'
else
    R="$TMP/case7"
    mkdir -p "$R" || exit 1
    reset_case_env "$R"
    INC="$R/etc/nginx/conf.d/00-zaobot.conf"
    mk_marked_include "$INC" || exit 1
    mk_data "$R" || exit 1
    CASE_MINIMAL_PATH=1
    run_uninstall "$R" --purge > "$R/out.log" 2>&1
    rc=$?
    [ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
    check_absent "$INC" "找不到 nginx 时仍删除 ZaoBot include"
    check_absent "$R/var/lib/zaobot" "数据目录仍按 purge 删除"
    check_contains "$R/out.log" "找不到 nginx 命令" "输出警告找不到 nginx 命令"
    check_contains "$R/out.log" "仍会移除 ZaoBot include" "输出说明仍会移除 include"
    check_line_count "$CASE_NGINX_LOG" '^-t$' 0 "没有 nginx 时不执行 nginx -t"
fi

printf '\n== 8. include 是符号链接（相对目标）：nginx -t 失败后按原目标恢复链接 ==\n'
if [ "$SYMLINK_OK" -ne 1 ]; then
    printf 'SKIP  当前环境无法创建真实符号链接（ln -s 退化或不可用）\n'
else
    R="$TMP/case8"
    mkdir -p "$R" || exit 1
    reset_case_env "$R"
    INC="$R/etc/nginx/conf.d/00-zaobot.conf"
    REAL="$R/etc/nginx/zaobot-include.conf"
    mkdir -p "$(dirname "$INC")" || exit 1
    mk_marked_include "$REAL" || exit 1
    ln -s ../zaobot-include.conf "$INC" || exit 1
    cp "$REAL" "$R/expected.conf"
    mk_data "$R" || exit 1
    CASE_NGINX_RESULT=fail
    run_uninstall "$R" --purge > "$R/out.log" 2>&1
    rc=$?
    [ "$rc" -ne 0 ] && ok "nginx -t 失败时退出码非 0：$rc" || bad "nginx -t 失败却返回 0"
    check_link_target "$INC" "../zaobot-include.conf" "include 恢复为符号链接且目标为原相对路径"
    check_same "$INC" "$R/expected.conf" "链接解析后的内容一致"
    check_present "$REAL" "链接目标文件未被删除"
    check_present "$R/var/lib/zaobot/master.key" "数据目录仍保留"
    check_contains "$R/out.log" "已恢复 include 符号链接" "输出说明已按符号链接恢复"
    check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "只统一校验一次"
fi

printf '\n== 9. 符号链接 include 且校验通过：只删链接，不动链接目标 ==\n'
if [ "$SYMLINK_OK" -ne 1 ]; then
    printf 'SKIP  当前环境无法创建真实符号链接（ln -s 退化或不可用）\n'
else
    R="$TMP/case9"
    mkdir -p "$R" || exit 1
    reset_case_env "$R"
    INC="$R/etc/nginx/conf.d/00-zaobot.conf"
    REAL="$R/etc/nginx/zaobot-include.conf"
    mkdir -p "$(dirname "$INC")" || exit 1
    mk_marked_include "$REAL" || exit 1
    ln -s "$REAL" "$INC" || exit 1
    cp "$REAL" "$R/expected.conf"
    mk_data "$R" || exit 1
    run_uninstall "$R" --purge > "$R/out.log" 2>&1
    rc=$?
    [ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
    check_absent "$INC" "符号链接 include 已删除"
    check_present "$REAL" "链接目标文件仍保留"
    check_same "$REAL" "$R/expected.conf" "链接目标内容未变"
    check_absent "$R/var/lib/zaobot" "数据目录已删除"
    check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "只统一校验一次"
fi

printf '\n== 10. 符号链接恢复失败：报错、保留备份、中止 purge 与删数据 ==\n'
if [ "$SYMLINK_OK" -ne 1 ] || [ "$FAKE_LN_OK" -ne 1 ]; then
    printf 'SKIP  当前环境无法创建符号链接或无法构造假 ln\n'
else
    R="$TMP/case10"
    mkdir -p "$R" || exit 1
    reset_case_env "$R"
    INC="$R/etc/nginx/conf.d/00-zaobot.conf"
    REAL="$R/etc/nginx/zaobot-include.conf"
    mkdir -p "$(dirname "$INC")" || exit 1
    mk_marked_include "$REAL" || exit 1
    ln -s ../zaobot-include.conf "$INC" || exit 1
    mk_data "$R" || exit 1
    CASE_NGINX_RESULT=fail
    CASE_LN_RESULT=fail
    run_uninstall "$R" --purge > "$R/out.log" 2>&1
    rc=$?
    [ "$rc" -ne 0 ] && ok "恢复失败时退出码非 0：$rc" || bad "恢复失败却返回 0"
    check_present "$R/var/lib/zaobot/master.key" "数据目录未删除"
    check_contains "$R/out.log" "无法恢复 include 符号链接" "输出明确说明链接恢复失败"
    check_contains "$R/out.log" "备份保留在" "输出给出备份保留位置"
    check_contains "$R/out.log" "数据目录未删除" "输出明确说明数据目录未删除"
fi

printf '\n== 11. 自定义 conf root 不在默认扫描列表：仅靠纳管元数据找到并删除 include ==\n'
R="$TMP/case11"
mkdir -p "$R" || exit 1
reset_case_env "$R"
CUSTOM_ROOT="$R/opt/nginx/conf"
INC="$CUSTOM_ROOT/conf.d/00-zaobot.conf"
HOST_CONF="$CUSTOM_ROOT/conf.d/host.conf"
mk_marked_include "$INC" || exit 1
mkdir -p "$(dirname "$HOST_CONF")" || exit 1
printf 'server { listen 8081; }\n' > "$HOST_CONF" || exit 1
cp "$HOST_CONF" "$R/expected-host.conf"
mk_data "$R" || exit 1
mkdir -p "$R/var/lib/zaobot/nginx" || exit 1
printf '%s\n' "$INC" > "$R/var/lib/zaobot/nginx/zaobot-include-path" || exit 1
run_uninstall "$R" --purge > "$R/out.log" 2>&1
rc=$?
[ "$rc" -eq 0 ] && ok "退出码为 0" || bad "退出码非 0：$rc"
check_absent "$INC" "元数据指向的自定义 include 已删除"
check_present "$HOST_CONF" "自定义配置根里的宿主配置未被触碰"
check_same "$HOST_CONF" "$R/expected-host.conf" "宿主配置内容未变"
check_absent "$R/var/lib/zaobot" "数据目录按 purge 删除（含纳管元数据）"
check_line_count "$CASE_NGINX_LOG" '^-t$' 1 "只调用一次 nginx -t"
check_contains "$R/out.log" "已移除 ZaoBot 生成的 nginx include：$INC" "输出记录了被移除的自定义 include"

printf '\n==== 结果：通过 %d 项，失败 %d 项 ====\n' "$PASS" "$FAIL"
[ "$FAIL" -eq 0 ]
