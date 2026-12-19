#!/usr/bin/env python3
"""Agent 全链路冒烟测试。

    python scripts/smoke-agent.py                    # 24 段，跑完清理
    python scripts/smoke-agent.py --capture DIR      # 顺手采集真实接口夹具
    python scripts/smoke-agent.py --keep             # 跑完不清理，留一个可打开的实例
    python scripts/smoke-agent.py --cleanup          # 只清理上次 --keep 留下的实例
    python scripts/smoke-agent.py --sections 18      # 只跑第 18 段；第 1-2 段作前置自动跑
    python scripts/smoke-agent.py --sections 18,24   # 只跑第 18、24 段（也可重复传）

--sections 只接受独立成函数的第 18-26 段（编号或名字：security / containers /
site-types / appstore / runtimes / files / m16 / m17-db / m19-alerts）。
第 3-17 段与 _run() 的线性流程交织，没有独立入口，不能单独选；第 18/20/24 段
会前置纳管沙箱 nginx，第 23/25 段会前置建一个假 provider。

退出码：0 全部通过；1 有断言 FAIL（产品问题）；3 本轮无效（传输在命令开始
后中断或重发耗尽——什么也没证明，可重跑；重发只发生在「命令确定没开始」时）。

在 FRF 上用**真实二进制 + 独立数据目录**跑一遍完整链路：

    假模型服务 ← zaobot-bot 循环 → zaobot-tools → systemctl / sysinfo → SSE
                                        ↓
                              propose_playbook → playbook_drafts
                                        ↓（人批准）
                                  zaobot-playbook → tar / systemctl

为什么不用单元测试代替：单测里 `MockRunner` 和 `ScriptedClient` 证明的是
「逻辑对」；这个脚本证明的是「装到机器上、点下去真的能跑」。两者的失效方式
完全不同——前者看不见端口、权限、SSE 缓冲、systemctl 输出格式，
后者看不见分支覆盖。

为什么在 FRF 而不是云端测试机：FRF 有 python3、有 systemd、有 docker，
而且不碰用户正在用的面板实例（独立端口 + /tmp 数据目录）。
云端的验收由 `devbox deploy` + 健康检查负责。

`--capture` 把每个真实响应存成夹具，进仓库之前先过脱敏与自检——冒烟读的是
FRF 的真实环境，主机名、内网 IP、别人的容器与路径都不能带进前端测试。
"""

from __future__ import annotations

import argparse
import atexit
import copy
import hashlib
import json
import os
import pathlib
import re
import socket
import subprocess
import sys
import time
import uuid

try:
    import paramiko  # type: ignore[import-untyped]
except ImportError:
    paramiko = None  # type: ignore[assignment]

HOST = "frf"
PORT = 20077
FAKE_PORT = 18998
DIR = "/tmp/zaobot-smoke"
PASS = "Smoke-Test-12345"

FIXTURE = f"{DIR}-fixture"
BDEST = f"{DIR}-backups"
GDEST = f"{DIR}-gate"
SITE = f"{DIR}-site"
CONTAINER = "zaobot-smoke-cx"

# 第 23 段（文件链路）的沙箱：冒烟实例 data_dir 下的子目录。
# 所有写操作只发生在它里面，本段收尾整棵删除并断言不存在。
SMOKE_FILES = f"{DIR}/smoke-files"

# 站点生命周期段用的沙箱。三者都随 {DIR} 一起被清理。
#
# 为什么必须造假 nginx：FRF 上跑着宝塔装的 nginx，正服务另外 6 个项目。
# 冒烟要可重复、零副作用，就不能去读改宿主那份配置。把假二进制放进
# 一个目录、启动 zaobot 时把它前置进 PATH，探测与 nginx_test 就只会看到它。
FAKEBIN = f"{DIR}-bin"
NGX = f"{DIR}-ngx"
WWW = f"{DIR}-www"
NGX_SITE = f"{DIR}/nginx"          # 与 GET /api/sites 的 root 一致
DOMAIN = "smoke.example.com"

# 站点导入段（ADR-011）用的宿主沙箱。
#
# 形状是宿主上最常见的那一种：真文件在 `sites-available`，被 include 的目录里
# 只有一条软链。这里的「被 include 的目录」是 `{NGX}/conf.d`——它等价于 Debian
# 的 `sites-enabled`（`pick_site_dir` 就是按主配置里 include 了什么推出来的），
# 所以 `conf.d/import-me.test.conf -> sites-available/import-me.test.conf`
# 就是 sites-enabled → sites-available 那个形状，只是目录名不同。
#
# 这条软链是必须的：`require_path` 用 `symlink_metadata` 不跟随，剧本里若写
# `expect: file` 会把最常见的导入源直接拒掉。
IMP_DOMAIN = "import-me.test"
HOSTW = f"{DIR}-host"                                      # 配置里 include / 证书 / 日志指向的宿主目录
IMP_SRC = f"{NGX}/sites-available/{IMP_DOMAIN}.conf"       # 真文件
IMP_LINK = f"{NGX}/conf.d/{IMP_DOMAIN}.conf"               # 软链，也是导入的 source
IMP_DST = f"{NGX_SITE}/sites-available/{IMP_DOMAIN}.conf"  # ZaoBot 侧的产物
SYSTEMCTL_LOG = f"{DIR}/systemctl-calls.log"
# 放行窗口：这个文件在 = 允许记录器把 reload 变成「模拟成功」。默认不在。
# 见 FAKE_SYSTEMCTL 的头注释——导入那一段必须保持「reload 会被拒」，否则它的
# 「没 reload」判据就没了；只有启用/停用那一段需要 reload 真的「成功」。
SYSTEMCTL_ALLOW = f"{DIR}/systemctl-allow-simulate"

# 安全冲刺段（S-09）的沙箱。这里的每一条命令都由假二进制接收，
# 面板进程的 PATH 在最前面就是 {FAKEBIN}，所以后放进去的脚本同样生效。
#
# 假的 sshd 报端口 2222，而 firewall_enable 的自检是真的 TCP connect
# 127.0.0.1:2222——所以冒烟期间必须有一个真实 listener 在监听那个端口。
SEC_SSH_PORT = 2222
FW_LOG = f"{DIR}/fw-calls.log"                 # ufw / firewall-cmd / sshd / fail2ban-client 的 argv
SSH_WHO_LOG = f"{DIR}-who.log"                 # 假 who 的 argv（独立文件，FW_LOG 段内会被多次清空）
SSH_LOGIN_LOG = f"{DIR}-journal.log"           # 假 journalctl 的 argv（独立日志，不复用 FW_LOG）
# C34-03：终止会话的沙箱。假 loginctl / pkill 只记录 argv；终止成功后把 tty
# 写进「已终止」状态文件，假 who 读它过滤——本段任何时刻宿主都不会收到
# 真实的 loginctl terminate-session / pkill。
SSH_TERM_STATE = f"{DIR}/ssh-terminated-ttys"
SSH_LOGINCTL_LOG = f"{DIR}/loginctl-calls.log"
SSH_PKILL_LOG = f"{DIR}/pkill-calls.log"
FW_UFW_STATE = f"{DIR}/ufw-state"              # 假 ufw 的 deny 规则状态（ADR-037）
NGINX_LOG = f"{DIR}/nginx-calls.log"           # 假 nginx 的每次调用（含 -t）
SEC_SYSTEMCTL_LOG = f"{DIR}/sec-systemctl.log" # 本段独立的 systemctl 记录器
SEC_SYSTEMCTL_ALLOW = f"{DIR}/sec-systemctl-allow"
LISTENER = f"{DIR}/listener.py"
CONNECT_SEC = ('python3 -c \'import socket; '
               'socket.create_connection(("127.0.0.1", 2222), 1).close()\'')

# 假 ufw：状态查询回一段固定规则；写命令一律返回 0，argv 落盘。
# 规则里故意只有 22/80，没有 2222 与 20077——firewall_enable 才会真的去补。
# ADR-037：deny 规则落一份状态，status 时读回，/revert 才能看到「正向规则仍在」
# 并执行 delete deny；delete deny 从状态里删掉同一行。基线与既有断言逐字不变。
FAKE_UFW = '''#!/bin/sh
STATE=__STATE__
echo "ufw $*" >> __LOG__
case "$1" in
  status)
    echo "Status: active"
    echo "22/tcp                     ALLOW       Anywhere"
    echo "80/tcp                     ALLOW       Anywhere"
    [ -f "$STATE" ] && cat "$STATE"
    ;;
  deny)
    echo "$2 DENY Anywhere" >> "$STATE"
    ;;
  delete)
    if [ "$2" = "deny" ]; then
      grep -vxF "$3 DENY Anywhere" "$STATE" > "$STATE.tmp" 2>/dev/null
      mv "$STATE.tmp" "$STATE" 2>/dev/null
    fi
    ;;
esac
exit 0
'''

# 假 firewall-cmd：只回答 --state / --list-all。它在 ufw 段里只用来验证
# 「两个管理器并存 → 拒绝选择」，验完就删，免得把 ufw 的探测搅成冲突。
FAKE_FIREWALLC = '''#!/bin/sh
echo "firewall-cmd $*" >> __LOG__
case "$*" in
  --state) echo running ;;
  "--list-all"|"--list-all --permanent")
    echo "public (active)"
    echo "  services: ssh"
    echo "  ports: 8080/tcp" ;;
esac
exit 0
'''

# 假 sshd：-T 报固定配置（端口 2222），-t 返回 0。两种调用都记录 argv——
# 新段要能证明「SSH 写路径的校验命令 sshd -t 一次都没出现」。
FAKE_SSHD = '''#!/bin/sh
echo "sshd $*" >> __LOG__
case "$1" in
  -T)
    printf 'port 2222\\npermitrootlogin prohibit-password\\npasswordauthentication yes\\npubkeyauthentication yes\\n'
    exit 0 ;;
  -t)
    exit 0 ;;
esac
exit 0
'''

# 假 who：固定 3 条登录会话（root 带 IP、admin 带主机名、deploy 无来源），
# argv 落独立日志，证明面板用的是 `who -u --ips`。C34-03 起读取
# {SSH_TERM_STATE}：里面记过的 tty 不再输出——「踢出」后 who 真的少一行，
# 会话列表与终止动作的确认轮询都靠它。状态文件为空时输出与原来一致。
FAKE_WHO = """#!/bin/sh
echo "who $*" >> __LOG__
STATE=__STATE__
emit() {
  if [ -f "$STATE" ] && grep -qxF "$1" "$STATE" 2>/dev/null; then
    return 0
  fi
  printf '%s\\n' "$2"
}
emit pts/0 'root     pts/0        2026-12-04 23:12   .          1234 (192.168.5.10)'
emit pts/1 'admin    pts/1        2026-12-04 22:50   old        1235 (host.example)'
emit pts/2 'deploy   pts/2        2026-12-04 22:40   00:05      1236'
exit 0
"""

# 假 loginctl（C34-03）：list-sessions 只列出 pts/0 的 session 2；
# terminate-session 2 成功后把 pts/0 写进已终止状态文件。宿主真实 loginctl
# 永远收不到 terminate-session——面板进程的 PATH 最前面是 {FAKEBIN}。
FAKE_LOGINCTL = """#!/bin/sh
echo "loginctl $*" >> __LOG__
case "$1" in
  list-sessions)
    echo "2 0 root seat0 pts/0"
    exit 0 ;;
  terminate-session)
    if [ "$2" = "2" ]; then
      echo "pts/0" >> __STATE__
      exit 0
    fi
    exit 1 ;;
esac
exit 0
"""

# loginctl 整体失败的桩：真跑 pts/1 时用来验证回退 pkill。仍然记录 argv，
# 证明面板先尝试了 loginctl（list-sessions）而不是直接 pkill。
FAKE_LOGINCTL_FAIL = """#!/bin/sh
echo "loginctl $*" >> __LOG__
exit 1
"""

# 假 pkill：只认 `-TERM -t <tty>`，把 tty 写入已终止状态；其他调用一律失败。
FAKE_PKILL = """#!/bin/sh
echo "pkill $*" >> __LOG__
if [ "$1" = "-TERM" ] && [ "$2" = "-t" ] && [ -n "$3" ]; then
  echo "$3" >> __STATE__
  exit 0
fi
exit 1
"""

# 假 journalctl：回一条 Accepted、一条 Failed（旧→新，与 journal 输出一致），
# argv 落独立日志，证明面板用 `-u ssh.service -u sshd.service` 而非 syslog 回退。
FAKE_JOURNAL = """#!/bin/sh
echo "journalctl $*" >> __LOG__
cat <<'OUT'
2026-12-05T02:07:45+0800 host sshd-session[11]: Accepted publickey for root from 192.168.5.10 port 52344 ssh2: ED25519 SHA256:abc
2026-12-05T02:08:01+0800 host sshd-session[12]: Failed password for invalid user admin from 203.0.113.9 port 40000 ssh2
OUT
exit 0
"""

# 假 fail2ban-client：installed/running 走 --version 与 ping；两个 jail 的
# 封禁列表用固定 IP；set/reload 返回 0 并记录 argv。
FAKE_F2B = '''#!/bin/sh
echo "fail2ban-client $*" >> __LOG__
case "$1" in
  --version|-h)
    echo "fail2ban-client v0.11.2-smoke" ;;
  ping)
    echo "Server replied: pong" ;;
  status)
    case "$2" in
      zaobot-sshd) printf 'Status for the jail: zaobot-sshd\\n|- Banned IP list:\\t198.51.100.7\\n' ;;
      zaobot-waf)  printf 'Status for the jail: zaobot-waf\\n|- Banned IP list:\\t203.0.113.9\\n' ;;
    esac ;;
  get)
    case "$3" in
      journalmatch)
        case "$2" in
          zaobot-sshd) printf 'Current match filter:\\n_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session\\n' ;;
          zaobot-waf)  printf 'No journal match filter set\\n' ;;
        esac ;;
      logpath)
        case "$2" in
          zaobot-sshd) printf 'No file is currently monitored\\n' ;;
          zaobot-waf)  printf 'Current monitored log file(s):\\n|- /var/lib/zaobot/waf/block.log\\n' ;;
        esac ;;
    esac ;;
esac
exit 0
'''

# 假 systemd-run（ADR-037）：只记录 argv（落 FW_LOG），永远成功。冒烟绝不能
# 在 FRF 上挂真实的瞬时定时器——自动回滚单元只应存在于这个假二进制里。
FAKE_SYSTEMD_RUN = '''#!/bin/sh
echo "systemd-run $*" >> __LOG__
exit 0
'''

# B-06a：运行环境段专用的假命令。全部只读或拒绝执行，安装路径只做预演。
# 包管理器桩**故意 exit 1**：万一哪天真在预演里执行了安装，剧本会红，
# 而不是在 FRF 上悄悄装 Docker/PHP/Node。
RT_LOG = f"{DIR}/runtime-calls.log"
RT_PKG_LOG = f"{DIR}/runtime-pkg.log"

FAKE_RT_DOCKER = '''#!/bin/sh
echo "docker $*" >> __LOG__
case "$1" in
  --version) echo "Docker version 27.3.1-smoke, build smoke" ;;
  version) echo "27.3.1-smoke" ;;
  compose) echo "v2.29.7-smoke" ;;
  *) echo "zaobot-smoke: unexpected docker call: $*" >&2; exit 1 ;;
esac
'''

FAKE_RT_PHP = '''#!/bin/sh
echo "php $*" >> __LOG__
case "$1" in
  -v) echo "PHP 8.2.20-smoke (cli) (built: smoke)" ;;
  -m)
    echo "[PHP Modules]"
    echo "Core"
    echo "ctype"
    echo "curl"
    echo "json"
    echo "mbstring"
    echo "openssl"
    echo "PDO"
    echo "[Zend Modules]"
    echo "Zend OPcache"
    ;;
  --ini)
    echo "Configuration File (php.ini) Path: /etc/php/8.2/fpm"
    echo "Loaded Configuration File:         /etc/php/8.2/fpm/php.ini"
    echo "Scan for additional .ini files in: /etc/php/8.2/fpm/conf.d"
    echo "Additional .ini files parsed:      /etc/php/8.2/fpm/conf.d/10-opcache.ini"
    ;;
  *) exit 0 ;;
esac
'''

FAKE_RT_PHP_FPM = '''#!/bin/sh
echo "php-fpm $*" >> __LOG__
case "$1" in
  -v) echo "PHP 8.2.20-smoke (fpm-fcgi) (built: smoke)" ;;
  *) exit 0 ;;
esac
'''

# B-06a：假 nginx。只回答 -v（真实 nginx 也把版本写 stderr）；不监听端口。
FAKE_RT_NGINX = '''#!/bin/sh
echo "nginx $*" >> __LOG__
case "$1" in
  -v) echo "nginx version: nginx/1.24.0-smoke" >&2 ;;
  *) echo "zaobot-smoke: unexpected nginx call: $*" >&2; exit 1 ;;
esac
'''

# 只回答两个沙箱路径，其余转给真 ls（只读）。这一段只跑一个状态接口，
# 没有并发任务在调 ls。
FAKE_RT_LS = '''#!/bin/sh
case "$*" in
  "-1 /etc/php") printf '8.2\\n' ;;
  "-1 /run/php") printf 'php8.2-fpm.sock\\n' ;;
  *) exec /bin/ls "$@" ;;
esac
'''

FAKE_RT_SYSTEMCTL = '''#!/bin/sh
echo "systemctl $*" >> __LOG__
if [ "$1" = "is-active" ] && [ "$2" = "php8.2-fpm" ]; then
  echo active; exit 0
fi
if [ "$1" = "is-active" ] && [ "$2" = "nginx" ]; then
  echo active; exit 0
fi
exec __REAL__ "$@"
'''

FAKE_RT_PKG = '''#!/bin/sh
echo "$0 $*" >> __PKGLOG__
echo "zaobot-smoke: 拒绝执行包管理器（本段只预演）" >&2
exit 1
'''

# 本段独立的 systemctl 记录器：日志与放行文件都和导入段分开，互不影响。
# 默认照旧拒绝改写宿主服务状态；放行文件在 = 记录并模拟成功。is-active
# 只在放行窗口内对 nginx 回答 active，其余转发真身。
#
# ADR-037：`zaobot-fw-revert-*.timer` 是面板自己的瞬时单元，不是宿主服务——
# stop 无条件成功；is-active 由放行文件决定，绝不落到真实 systemctl。
FAKE_SEC_SYSTEMCTL = '''#!/bin/sh
echo "$*" >> __LOG__
case "$1" in
  reload|restart|start)
    if [ -f __ALLOW__ ]; then
      echo "zaobot-smoke: 模拟 systemctl $* 成功（未触碰宿主服务）" >&2
      exit 0
    fi
    echo "zaobot-smoke: 拒绝改写宿主服务状态（systemctl $*）" >&2
    exit 1 ;;
  stop)
    case "$2" in
      zaobot-fw-revert-*.timer)
        exit 0 ;;
    esac
    if [ -f __ALLOW__ ]; then
      echo "zaobot-smoke: 模拟 systemctl $* 成功（未触碰宿主服务）" >&2
      exit 0
    fi
    echo "zaobot-smoke: 拒绝改写宿主服务状态（systemctl $*）" >&2
    exit 1 ;;
  is-active)
    case "$2" in
      zaobot-fw-revert-*)
        if [ -f __ALLOW__ ]; then
          echo active; exit 0
        fi
        echo inactive; exit 3 ;;
    esac
    if [ -f __ALLOW__ ] && [ "$2" = "nginx" ]; then
      echo active; exit 0
    fi ;;
esac
exec __REAL__ "$@"
'''

# 127.0.0.1:2222 的纯粹监听器：让 firewall_enable 的自检有真实的连接对象。
# 上一次冒烟刚结束时，2222 可能还有未释放的连接；连续两次运行曾因此让这里
# bind 失败，随后 firewall_enable 的三条断言连带失败。这里做有界重试：
# 先清掉残留进程，再由监听器自己重试 bind 最多 10 秒。
LISTENER_SRC = '''import socket, time
s = None
for i in range(50):
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    try:
        s.bind(("127.0.0.1", 2222))
        s.listen(16)
        break
    except OSError:
        s.close()
        s = None
        if i == 49:
            raise
        time.sleep(0.2)
while True:
    conn, _ = s.accept()
    conn.close()
'''

# 假 nginx：只回答 -v / -V / -t。
#
# -t 的判定刻意简单：配置里出现 999999（一个非法端口）就报 emerg 并 exit 1。
# 真实 nginx 会顺着 include 链读 sites-enabled；这里直接扫 conf.d 与
# sites-available——站点源文件在后者，等价于「被 include 的配置里有没有坏端口」。
# 这样「坏配置 → 引擎回滚」才有东西可测。
FAKE_NGINX = '''#!/bin/sh
# 冒烟专用假 nginx。它不监听端口、不读系统配置，只让 ZaoBot 以为装了个 nginx。
# 每次调用记一行：安全冲刺段要靠它证明 waf_apply 真的跑过 `nginx -t`。
echo "$*" >> __NGLOG__
case "$1" in
  -v) echo "nginx version: nginx/1.24.0-smoke" >&2 ;;
  -V) echo "nginx version: nginx/1.24.0-smoke" >&2
      echo "configure arguments: --prefix=__NGX__ --conf-path=__NGX__/nginx.conf" >&2 ;;
  -t) # 检查所有沙箱站点目录：第 8 段用 __SITE__，第 12 段用 __NGX__/conf.d，
      # 第 15 段用 __NGX__/sites-available（还有 conf.d 里指向它的软链），
      # 第 15 段末尾的启用/停用用 __PENABLED__——启用唯一的产物就是那里的一条链。
      # 只查一处会让另一处的坏配置被当成合法（假绿），比不测更危险（M7 踩过）。
      # `-R` 跟随软链，否则 conf.d 里那条软链、sites-enabled 里那条启用链都读不到。
      for d in __NGX__/conf.d __NGX__/sites-available __PENABLED__ __SITER__ __SITE__/sites-available __SITE__/sites-enabled; do
        if [ -d "$d" ] && grep -Rqs "999999" "$d" 2>/dev/null; then
          echo "nginx: [emerg] invalid port in listen" >&2; exit 1
        fi
      done
      echo "nginx: configuration file __NGX__/nginx.conf test is successful" >&2; exit 0 ;;
esac
'''.replace("__NGX__", NGX).replace("__PENABLED__", f"{NGX_SITE}/sites-enabled").replace(
    "__SITER__", f"{DIR}/nginx/sites-available").replace("__SITE__", SITE).replace(
    "__NGLOG__", NGINX_LOG)

# 假 nginx 的「编译时主配置」。它的 include 链与 Debian 布局同构：
# 主配置 → conf.d/*.conf → 00-zaobot.conf → ZaoBot 的 sites-enabled。
FAKE_NGINX_CONF = (
    "# 冒烟专用 nginx 主配置。只有假 nginx 关心它，不参与任何真实服务。\n"
    "worker_processes 1;\n"
    "events { worker_connections 64; }\n"
    "http {\n"
    f"    include {NGX}/conf.d/*.conf;\n"
    "}\n"
)

# 假 systemctl：记录每一次调用，默认**拒绝**改写宿主服务的状态。
#
# 为什么不能只靠推理：ADR-011 决策五说导入不 reload，判据本该是「假 nginx 沙箱里
# `systemctl reload` 会失败，所以剧本成功就说明没 reload」。这台机器上不成立——
# FRF 上真有一个 active 的 nginx（宝塔那套，`/www/server/zaobot/vhost/nginx` 里 6 个
# 站在用），`systemctl reload nginx` 会**成功**，于是「剧本成功」既可能是没 reload，
# 也可能是 reload 了但没人发现。那是假绿。
#
# 所以把 `systemctl` 也前置进 PATH（FAKEBIN 已经在 zaobot 进程的 PATH 最前面）：
#   - 每次调用记一行 → 「一次 reload 都没有」是可读的证据，不是推断
#   - 默认 reload/restart/start/stop 直接 exit 1 → 哪天真把 reload 加回导入剧本，
#     剧本会红、日志里留痕，而不是悄悄重载宿主的 6 个生产站
#   - `show -p LoadState/ActiveState` 等其余子命令原样转给真 systemctl，探测行为不变
#
# `site_enable` / `site_disable` 各自都含一步 `nginx_reload`（reload → is-active），
# 它们要真跑就得让这两步「成功」。用一个**显式的放行文件**、而不是永久放行：
#   - 文件不在 = 拒绝（导入那一段的判据原样保留，不因为后面要用就整体松掉）
#   - 文件在   = reload/restart/start/stop 只记录并返回 0，一个字节都不发给宿主的 nginx
# 调用方只在第 15 段末尾开窗口、跑完立刻关；日志照记，所以「reload 到底被调了几次」
# 仍然数得出来（下面按条数断言，而不是按「没红」断言）。
#
# is-active 单独处理：`nginx_reload` 成功后要再问一次单元是否活着。沙箱里没有真单元，
# 转给真身的话它回答的是**宿主那台** nginx——把「沙箱里重载成功」和「宿主 nginx 活着」
# 混成同一个肯定答案，等于拿别人的健康证明自己。所以窗口内只对 nginx 答 active，
# 窗口外与别的单元一律转真身（探测那两个子命令的行为不变）。
FAKE_SYSTEMCTL = '''#!/bin/sh
# 冒烟专用 systemctl 记录器。只记录 + 挡住/模拟状态改写，其余转发给真身。
echo "$*" >> __LOG__
case "$1" in
  reload|restart|start|stop)
    if [ -f __ALLOW__ ]; then
      echo "zaobot-smoke: 模拟 systemctl $* 成功（未触碰宿主服务）" >&2
      exit 0
    fi
    echo "zaobot-smoke: 拒绝改写宿主服务状态（systemctl $*）" >&2
    exit 1 ;;
  is-active)
    if [ -f __ALLOW__ ] && [ "$2" = "nginx" ]; then
      echo active; exit 0
    fi ;;
esac
exec __REAL__ "$@"
'''

# 截断版 site_create / site_delete：参数名与步骤照抄内置剧本，**去掉 nginx_reload**。
#
# 内置的那两个剧本最后一步是 `systemctl reload nginx`。FRF 上这条会走宝塔的
# init 脚本，把另外 6 个项目的配置一起重载——冒烟每次跑都动别人的生产配置，
# 不合规矩。reload 的成功路径由人一次性验证，冒烟只覆盖到 `nginx_test`：
# 写配置 → 启用 → 校验（失败回滚）。
#
# 两份剧本都保留 `requires: adopted: nginx`，否则「解除纳管后建站被拒」就测不到了。
TRUNC_CREATE = """
id: smoke_site_create
name: 冒烟建站（截断：不含 reload）
description: 与内置 site_create 同参数、同步骤，去掉 nginx_reload——冒烟不能碰宿主的 nginx。
category: 站点
requires:
  adopted: nginx
params:
  - name: domain
    label: 域名
    kind: domain
    required: true
  - name: root
    label: 站点根目录
    kind: path
    required: true
  - name: site_root
    label: ZaoBot 站点目录
    kind: path
    required: true
    default: __SITE__
  - name: listen
    label: 监听端口
    kind: int
    default: "80"
steps:
  - id: check_root
    name: 检查站点目录
    action: dir_stat
    args:
      path: "{{ params.root }}"
  - id: prepare_logs
    name: 准备日志目录
    action: mkdir_p
    args:
      path: "{{ params.site_root }}/logs"
  - id: write_conf
    name: 写入站点配置
    action: file_write
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      mode: "0644"
      content: |
        # 由 ZaoBot 生成于 {{ now }}  —— 手改会被下一次建站覆盖
        server {
            listen {{ params.listen }};
            listen [::]:{{ params.listen }};
            server_name {{ params.domain }};

            root {{ params.root }};
            index index.html index.htm;

            access_log {{ params.site_root }}/logs/{{ params.domain }}.access.log;
            error_log  {{ params.site_root }}/logs/{{ params.domain }}.error.log;

            location / {
                try_files $uri $uri/ =404;
            }
        }
    rollback:
      action: unlink
      args:
        path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
  - id: enable
    name: 启用站点
    action: symlink
    args:
      target: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      link: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
    rollback:
      action: unlink
      args:
        path: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
  - id: test
    name: 校验配置
    action: nginx_test
    args: {}
  - id: verify
    name: 确认已启用
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
      expect: symlink
      origin: output
""".replace("__SITE__", NGX_SITE)

TRUNC_DELETE = """
id: smoke_site_delete
name: 冒烟删站（截断：不含 reload）
description: 与内置 site_delete 同参数、同步骤，去掉 nginx_reload。
category: 站点
danger: true
requires:
  adopted: nginx
params:
  - name: domain
    label: 域名
    kind: domain
    required: true
  - name: site_root
    label: ZaoBot 站点目录
    kind: path
    required: true
    default: __SITE__
steps:
  - id: check_conf
    name: 检查站点配置存在
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
  - id: check_enabled
    name: 检查站点已启用
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
      expect: symlink
  - id: disable
    name: 停用站点
    action: unlink
    args:
      path: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
    rollback:
      action: symlink
      args:
        target: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
        link: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
  - id: test
    name: 校验配置
    action: nginx_test
    args: {}
  - id: remove_conf
    name: 删除站点配置
    action: unlink
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
  - id: verify
    name: 确认配置已删除
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      expect: absent
      origin: output
""".replace("__SITE__", NGX_SITE)

# 站点类型段（B-01）的截断剧本：与内置 site_create 走同一条 site_write 路径，
# **去掉 nginx_reload**。这一段只碰假 nginx 沙箱，不能碰宿主的 systemd。
SMOKE_SITE_WRITE = """
id: smoke_site_write
name: 冒烟站点类型（截断：不含 reload）
description: 与内置 site_create 同参数、同步骤，走 site_write 生成配置；去掉 reload。
category: 站点
requires:
  adopted: nginx
params:
  - name: domain
    label: 域名
    kind: domain
    required: true
  - name: kind
    label: 类型
    kind: string
    default: static
  - name: root
    label: 根目录
    kind: path
    default: ""
  - name: listen
    label: 端口
    kind: int
    default: "80"
  - name: remark
    label: 备注
    kind: string
    default: ""
  - name: php_version
    label: PHP 版本
    kind: string
    default: ""
  - name: php_socket
    label: PHP socket
    kind: string
    default: ""
  - name: proxy_upstream
    label: 上游
    kind: string
    default: ""
  - name: proxy_send_host
    label: Host 头
    kind: string
    default: ""
  - name: origin
    label: 站点来源
    kind: string
    default: zaobot
  - name: container
    label: 容器名
    kind: string
    default: ""
  - name: site_root
    label: ZaoBot 站点目录
    kind: path
    required: true
    default: __SITE__
  - name: mode
    label: 模式
    kind: string
    default: create
steps:
  - id: prepare_logs
    name: 准备日志目录
    action: mkdir_p
    args:
      path: "{{ params.site_root }}/logs"
  - id: write_conf
    name: 写入站点配置
    action: site_write
    args:
      domain: "{{ params.domain }}"
      kind: "{{ params.kind }}"
      root: "{{ params.root }}"
      listen: "{{ params.listen }}"
      remark: "{{ params.remark }}"
      php_version: "{{ params.php_version }}"
      php_socket: "{{ params.php_socket }}"
      proxy_upstream: "{{ params.proxy_upstream }}"
      proxy_send_host: "{{ params.proxy_send_host }}"
      origin: "{{ params.origin }}"
      container: "{{ params.container }}"
      site_root: "{{ params.site_root }}"
      mode: "{{ params.mode }}"
      waf_include: "{{ zaobot.data_dir }}/waf/server.conf"
  - id: enable
    name: 启用站点
    action: symlink
    args:
      target: "{{ params.site_root }}/sites-available/{{ params.domain }}.conf"
      link: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
  - id: test
    name: 校验配置
    action: nginx_test
    args: {}
  - id: verify
    name: 确认已启用
    action: require_path
    args:
      path: "{{ params.site_root }}/sites-enabled/{{ params.domain }}.conf"
      expect: symlink
      origin: output
""".replace("__SITE__", NGX_SITE)

# 子进程里所有路径参数都按字面传，别让 Git Bash 改写 /tmp/...
ENV = {**os.environ, "MSYS_NO_PATHCONV": "1"}

FAKE_SERVER = f'''
import json
import http.server

FIXTURE = "{FIXTURE}"
GDEST = "{GDEST}"
TOOL_LOG = "{DIR}/fake-tool-results.log"
SECRET_ENV = "{SMOKE_FILES}/secret/.env"
# 第 25 段：Agent 的 database_list 要知道连哪个连接；id 是运行时生成的，
# 冒烟在聊天前把它写进这个文件，假模型再读出来。
DB_CONN_FILE = "{DIR}/fake-db-connection"

def db_connection():
    try:
        with open(DB_CONN_FILE, encoding="utf-8") as f:
            return f.read().strip()
    except OSError:
        return ""

def tool_msg(call_id, name, args):
    return {{"role": "assistant", "content": "", "tool_calls": [
        {{"id": call_id, "type": "function", "function": {{"name": name, "arguments": args}}}}]}}

class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        body = json.loads(self.rfile.read(n) or b"{{}}")
        tools = [m for m in body.get("messages", []) if m.get("role") == "tool"]
        # 第 23 段：把模型收到的工具结果原样落盘。凭据读取是否被拒（kind=secret）
        # 与「秘密有没有进模型上下文」都从这份日志看。只写数据目录，随沙箱删除。
        if tools:
            with open(TOOL_LOG, "a", encoding="utf-8") as log:
                for m in tools:
                    log.write((m.get("content") or "") + "\\n---\\n")
        # 采集 chat-observe 用：带「只读」的提问只走两轮工具就收尾，不产生提案。
        readonly = any("只读" in (m.get("content") or "")
                       for m in body.get("messages", []) if m.get("role") == "user")
        # B-08：带「敏感」的提问让假模型提议 app_deploy（params 整体 sensitive）。
        # 产品的正确行为是拒绝、不产生草稿。
        sensitive = any("敏感" in (m.get("content") or "")
                        for m in body.get("messages", []) if m.get("role") == "user")
        # 第 23 段：带「文件凭据」的提问指定一次 file_read，读沙箱里的 .env。
        fileprobe = any("文件凭据" in (m.get("content") or "")
                        for m in body.get("messages", []) if m.get("role") == "user")
        # 第 25 段：数据库清单（database_list 工具）与「带口令建用户」的提议。
        # 提示词是中文关键词，与其它段的触发词不重叠。
        dblist = any("数据库工具" in (m.get("content") or "")
                     for m in body.get("messages", []) if m.get("role") == "user")
        dbpropose = any("数据库口令提议" in (m.get("content") or "")
                        for m in body.get("messages", []) if m.get("role") == "user")

        # 四轮脚本：看概况 → 查服务 → 提议备份 → 收尾
        if fileprobe and len(tools) == 0:
            msg, finish = tool_msg("call_file", "file_read",
                                   json.dumps({{"path": SECRET_ENV}})), "tool_calls"
        elif fileprobe:
            msg = {{"role": "assistant", "content": "凭据文件被拒绝读取，我不会再尝试。"}}
            finish = "stop"
        elif dblist and len(tools) == 0:
            args = json.dumps({{"connection": db_connection(), "sizes": False}},
                              ensure_ascii=False)
            msg, finish = tool_msg("call_db_list", "database_list", args), "tool_calls"
        elif dblist:
            msg = {{"role": "assistant", "content": "数据库清单读取完成。"}}
            finish = "stop"
        elif dbpropose and len(tools) == 0:
            args = json.dumps({{
                "playbook_id": "db_user_create",
                "params": {{"engine": "mysql", "connection": db_connection(),
                            "user": "smoke_user_proposed", "host": "localhost",
                            "password": "SmokePropose" + "Sentinel17"}},
                "reason": "冒烟：带口令的建用户剧本不应由 Agent 提议",
            }}, ensure_ascii=False)
            msg, finish = tool_msg("call_db_propose", "propose_playbook", args), "tool_calls"
        elif dbpropose:
            msg = {{"role": "assistant", "content": "带口令的数据库操作请用户自己执行。"}}
            finish = "stop"
        elif sensitive and len(tools) == 0:
            args = json.dumps({{
                "playbook_id": "app_deploy",
                "params": {{"app": "redis",
                            "params": "{{\\"REDIS_PASSWORD\\":\\"SMOKE-SENSITIVE-SENTINEL\\"}}"}},
                "reason": "冒烟：敏感参数只能由人填，这次提议应当被拒绝",
            }}, ensure_ascii=False)
            msg, finish = tool_msg("call_sensitive", "propose_playbook", args), "tool_calls"
        elif sensitive:
            msg = {{"role": "assistant", "content": "敏感参数剧本不能由我提议，请用户自己在应用页操作。"}}
            finish = "stop"
        elif len(tools) == 0:
            msg, finish = tool_msg("call_1", "system_overview", "{{}}"), "tool_calls"
        elif len(tools) == 1:
            msg, finish = tool_msg("call_2", "service_list", '{{"limit": 5}}'), "tool_calls"
        elif len(tools) == 2 and readonly:
            msg = {{"role": "assistant", "content": "只读查看完成：概况与服务都在上面。"}}
            finish = "stop"
        elif len(tools) == 2:
            args = json.dumps({{
                "playbook_id": "backup_dir",
                "params": {{"dir": FIXTURE, "dest": GDEST, "keep": "2"}},
                "reason": "冒烟：这个目录需要一份可回放的备份",
            }}, ensure_ascii=False)
            msg, finish = tool_msg("call_3", "propose_playbook", args), "tool_calls"
        else:
            msg = {{"role": "assistant", "content": "我已经提交了备份提案，等你在剧本页批准。资料：" + tools[-1]["content"][:180]}}
            finish = "stop"

        out = {{"id": "x", "object": "chat.completion", "created": 0,
               "model": body.get("model", "fake"),
               "choices": [{{"index": 0, "message": msg, "finish_reason": finish}}],
               "usage": {{"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}}}}
        data = json.dumps(out).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *a):
        pass

http.server.ThreadingHTTPServer(("127.0.0.1", {FAKE_PORT}), H).serve_forever()
'''


# 第 23 段（文件链路）的远端现场夹具。坏包与超限 JSON 都用 python3 现做，
# 不进仓库、不放二进制；脚本参数是沙箱路径，避免把花括号带进 f-string。
BAD_ARCHIVES_PY = '''import io
import sys
import tarfile
import zipfile

S = sys.argv[1]

def add(tf, name, data=None, kind=tarfile.REGTYPE, link=""):
    ti = tarfile.TarInfo(name)
    ti.type = kind
    ti.linkname = link
    if data is None:
        ti.size = 0
        tf.addfile(ti)
    else:
        ti.size = len(data)
        tf.addfile(ti, io.BytesIO(data))

with tarfile.open(S + "/evil.tar.gz", "w:gz", format=tarfile.GNU_FORMAT) as tf:
    add(tf, "../../escape", b"pwn\\n")
with tarfile.open(S + "/link.tar.gz", "w:gz", format=tarfile.GNU_FORMAT) as tf:
    add(tf, "lnk", kind=tarfile.SYMTYPE, link="/tmp")
    add(tf, "ok.txt", b"ok\\n")
with tarfile.open(S + "/hardlink.tar.gz", "w:gz", format=tarfile.GNU_FORMAT) as tf:
    add(tf, "aaa.txt", b"aaa\\n")
    add(tf, "hard", kind=tarfile.LNKTYPE, link="aaa.txt")

with zipfile.ZipFile(S + "/evil.zip", "w") as z:
    z.writestr("../zip-escape", "pwn\\n")
'''

BIG_JSON_PY = '''import json
import sys

S = sys.argv[1]
json.dump({"path": S + "/big.txt", "content": "a" * (2 * 1024 * 1024 + 1)},
          open(S + "/big-write.json", "w"))
# mkdir 只用到 path；pad 只是把请求体推过全局 1 MB。
json.dump({"path": S + "/too-big-dir", "pad": "x" * (2 * 1024 * 1024)},
          open(S + "/big-mkdir.json", "w"))
'''

KEY_CHECK_PY = '''import sys

key = open(sys.argv[1], "rb").read()
body = open(sys.argv[2], "rb").read()
print("leak" if key and key in body else "clean")
'''


# R-04e：远端命令的起止标记。每轮随机生成，正常输出不可能撞上。
# 标记走 stderr，stdout 保持命令原样；`ssh()` 返回前把标记行剥掉。
MARK = "__ZAOBOT_SMOKE_" + uuid.uuid4().hex[:12] + "__"
MARK_BEGIN = MARK + "BEGIN"
MARK_END = MARK + "END"

# 一次调用最多重发几次（只重发「确定没开始」的传输失败）。
TRANSPORT_RETRIES_MAX = 3
TRANSPORT_RETRIES = 0


class InvalidRound(Exception):
    """本轮什么也没证明：传输在命令开始后中断，或重发耗尽。退出码 3，重跑是正当的。"""

    def __init__(self, reason: str, cmd: str):
        super().__init__(reason)
        self.reason = reason
        self.cmd = cmd
        self.section = SECTION


def _wrap(cmd: str) -> str:
    """在远端命令外包一层：先打起始标记，再在子 shell 里跑命令，最后打结束标记。

    子 shell 让命令自己的 `exit` 只退出它自己，wrapper 仍能记录它的退出码。
    标记用 printf 直接写 stderr：命令自己的 stderr 重定向不会吞掉它们。
    判据：没有起始标记且 rc 非零 ⇒ 命令没有开始（标记是 shell 的第一件事）；
    有起始标记但没有结束标记 ⇒ 命令开始了、结果未知。
    """
    return (f"printf '%s\\n' '{MARK_BEGIN}' >&2; ( {cmd}\n); __smoke_rc=$?; "
            f"printf '%s %d\\n' '{MARK_END}' \"$__smoke_rc\" >&2; exit $__smoke_rc")


def _strip_marks(err: str) -> tuple[bool, "int | None", str]:
    """剥掉 stderr 里的标记行，返回 (是否见到起始标记, 结束标记里的 rc, 干净 stderr)。"""
    began = False
    ended = None
    keep: list[str] = []
    for line in err.splitlines(keepends=True):
        s = line.rstrip("\r\n")
        if s == MARK_BEGIN:
            began = True
            continue
        if s.startswith(MARK_END + " "):
            try:
                ended = int(s[len(MARK_END) + 1:])
            except ValueError:
                ended = None
            continue
        keep.append(line)
    return began, ended, "".join(keep)


def _one_line(s: str, n: int = 400) -> str:
    return (s.strip().replace("\r", "").replace("\n", " | ") or "(空)")[:n]


_SSH_CLIENT = None
_SFTP_CLIENT = None


def _close_ssh() -> None:
    global _SSH_CLIENT, _SFTP_CLIENT
    for obj in (_SFTP_CLIENT, _SSH_CLIENT):
        if obj is not None:
            try:
                obj.close()
            except Exception:
                pass
    _SFTP_CLIENT = None
    _SSH_CLIENT = None


atexit.register(_close_ssh)


def _use_paramiko() -> bool:
    return paramiko is not None and os.environ.get("ZAOBOT_SMOKE_SSH_CLI") != "1"


def _ensure_ssh():
    """返回复用中的 paramiko.SSHClient；复用同一条 TCP/PAM 会话避免千次短连接阻塞。"""
    global _SSH_CLIENT
    if _SSH_CLIENT is not None:
        tr = _SSH_CLIENT.get_transport()
        if tr is not None and tr.is_active():
            return _SSH_CLIENT
        _close_ssh()

    cfg_path = pathlib.Path.home() / ".ssh" / "config"
    host_cfg: dict = {}
    if cfg_path.is_file():
        cfg = paramiko.SSHConfig.from_path(str(cfg_path))
        host_cfg = cfg.lookup(HOST)

    hostname = host_cfg.get("hostname", HOST)
    port = int(host_cfg.get("port", 22))
    username = host_cfg.get("user")
    key_files = host_cfg.get("identityfile")

    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(
        hostname=hostname,
        port=port,
        username=username,
        key_filename=key_files,
        timeout=15,
        banner_timeout=15,
        auth_timeout=15,
        allow_agent=True,
        look_for_keys=True,
    )
    tr = client.get_transport()
    if tr is not None:
        tr.set_keepalive(20)
    _SSH_CLIENT = client
    return client


def _ensure_sftp():
    global _SFTP_CLIENT
    client = _ensure_ssh()
    if _SFTP_CLIENT is not None:
        chan = _SFTP_CLIENT.get_channel()
        if chan is not None and not chan.closed:
            return _SFTP_CLIENT
    _SFTP_CLIENT = client.open_sftp()
    return _SFTP_CLIENT


def _exec_paramiko(cmd: str, timeout: int) -> tuple[bool, int, str, str]:
    """在复用连接上执行命令；返回 (是否成功送出命令, rc, stdout, stderr)。"""
    wrapped = _wrap(cmd)
    try:
        client = _ensure_ssh()
        tr = client.get_transport()
        if tr is None or not tr.is_active():
            _close_ssh()
            return False, 255, "", "ssh transport not active"
        chan = tr.open_session(timeout=15)
        chan.settimeout(0.2)
        chan.exec_command(wrapped)
    except (OSError, paramiko.SSHException, EOFError) as e:
        _close_ssh()
        return False, 255, "", str(e)

    out_chunks: list[bytes] = []
    err_chunks: list[bytes] = []
    deadline = time.monotonic() + timeout
    try:
        while True:
            got = False
            while chan.recv_ready():
                data = chan.recv(65536)
                if data:
                    out_chunks.append(data)
                    got = True
                else:
                    break
            while chan.recv_stderr_ready():
                data = chan.recv_stderr(65536)
                if data:
                    err_chunks.append(data)
                    got = True
                else:
                    break
            if chan.exit_status_ready() and not chan.recv_ready() and not chan.recv_stderr_ready():
                break
            if time.monotonic() >= deadline:
                _close_ssh()
                raise InvalidRound(f"ssh 超过 {timeout}s 没有返回（结果未知）", cmd)
            if not got:
                time.sleep(0.005)

        # exit-status 到达后排空通道尾部缓冲，避免标记行尚未到达。
        drain_deadline = min(deadline, time.monotonic() + 2.0)
        while not (chan.eof_received or time.monotonic() >= drain_deadline):
            got = False
            while chan.recv_ready():
                data = chan.recv(65536)
                if data:
                    out_chunks.append(data)
                    got = True
                else:
                    break
            while chan.recv_stderr_ready():
                data = chan.recv_stderr(65536)
                if data:
                    err_chunks.append(data)
                    got = True
                else:
                    break
            if not got:
                if chan.eof_received:
                    break
                time.sleep(0.005)
        while chan.recv_ready():
            out_chunks.append(chan.recv(65536))
        while chan.recv_stderr_ready():
            err_chunks.append(chan.recv_stderr(65536))

        rc = chan.recv_exit_status()
    except (OSError, paramiko.SSHException, EOFError, socket.timeout) as e:
        err_so_far = b"".join(err_chunks).decode("utf-8", "replace")
        _close_ssh()
        if MARK_BEGIN in err_so_far:
            raise InvalidRound(
                f"命令已开始，但通道中途断开（结果未知）；stderr: {_one_line(err_so_far)}",
                cmd,
            ) from e
        return False, 255, "", str(e)
    finally:
        try:
            chan.close()
        except Exception:
            pass

    return (
        True,
        rc,
        b"".join(out_chunks).decode("utf-8", "replace"),
        b"".join(err_chunks).decode("utf-8", "replace"),
    )


def ssh(cmd: str, timeout: int = 120) -> tuple[int, str, str]:
    # Windows 上不指定编码会按 GBK 解码远端的 UTF-8，中文日志直接变乱码。
    global TRANSPORT_RETRIES
    attempt = 0
    while True:
        if _use_paramiko():
            sent, rc, stdout, stderr = _exec_paramiko(cmd, timeout)
            if not sent:
                began, ended, err = False, None, stderr
            else:
                began, ended, err = _strip_marks(stderr)
        else:
            try:
                r = subprocess.run(
                    ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=15", HOST, _wrap(cmd)],
                    capture_output=True, text=True, timeout=timeout, env=ENV,
                    encoding="utf-8", errors="replace",
                )
            except subprocess.TimeoutExpired as e:
                raise InvalidRound(f"ssh 超过 {timeout}s 没有返回（结果未知）", cmd) from e
            rc, stdout = r.returncode, r.stdout
            began, ended, err = _strip_marks(r.stderr)

        if began and ended is not None:
            if ended != rc:
                raise InvalidRound(
                    f"结束标记 rc={ended} 与 ssh 返回码 {rc} 不一致", cmd)
            return rc, stdout, err
        if began:
            raise InvalidRound(
                "命令已开始，但结束标记没有回来（会话中途断开，结果未知）；"
                f"stderr: {_one_line(err)}", cmd)
        if ended is not None:
            raise InvalidRound(
                f"收到结束标记却没有起始标记（输出顺序异常）；stderr: {_one_line(err)}", cmd)
        if rc == 0:
            raise InvalidRound(
                f"ssh 返回 0 但没有起始标记（输出不完整）；stderr: {_one_line(err)}", cmd)
        # 没有起始标记 + 非零：远端命令确定没有开始，可以重发。
        _close_ssh()
        if attempt >= TRANSPORT_RETRIES_MAX:
            raise InvalidRound(
                f"连接失败，重发 {attempt} 次仍未开始（rc={rc}）", cmd)
        attempt += 1
        TRANSPORT_RETRIES += 1
        print(f"  NOTE  传输失败、命令未开始（rc={rc}），"
              f"第 {attempt}/{TRANSPORT_RETRIES_MAX} 次重发：{cmd[:100]}")
        print(f"        stderr: {_one_line(err)}")
        time.sleep(0.5 * attempt)


def curl(args: str, timeout: int = 90) -> tuple[int, str]:
    code, out, err = ssh(f"curl -s -m 60 {args}", timeout=timeout)
    if code != 0:
        return code, err.strip() or out.strip()
    return code, out.strip()


def put(remote: str, content: str) -> None:
    """把一段文本落到远端。换行统一成 LF——heredoc 经 ssh 过一层容易带 CR。

    R-04e：scp/sftp 传输失败重发——重传是覆盖写，本身幂等；重发后
    核对远端字节数与本地一致，确认落下的是完整文件而不是半截。无法确认时
    本轮判为无效，不是 FAIL。
    """
    global TRANSPORT_RETRIES
    data = content.replace("\r\n", "\n").encode("utf-8")
    size = len(data)
    attempt = 0
    while True:
        if _use_paramiko():
            try:
                sftp = _ensure_sftp()
                with sftp.open(remote, "wb") as f:
                    f.write(data)
                got = ssh(f"wc -c < {remote}")[1].strip()
                if got.isdigit() and int(got) == size:
                    return
                why = f"重传后远端 {got or '?'} 字节 ≠ 本地 {size} 字节"
            except (OSError, paramiko.SSHException, EOFError) as e:
                _close_ssh()
                why = f"sftp 失败：{e}"
        else:
            tmp = os.path.join(os.environ.get("TEMP", "."), "zaobot-smoke-put.tmp")
            with open(tmp, "wb") as f:
                f.write(data)
            try:
                r = subprocess.run(
                    ["scp", "-q", tmp, f"{HOST}:{remote}"],
                    capture_output=True, text=True, encoding="utf-8",
                    errors="replace", env=ENV,
                )
            finally:
                if os.path.exists(tmp):
                    os.unlink(tmp)
            if r.returncode == 0:
                got = ssh(f"wc -c < {remote}")[1].strip()
                if got.isdigit() and int(got) == size:
                    return
                why = f"重传后远端 {got or '?'} 字节 ≠ 本地 {size} 字节"
            elif r.returncode != 255:
                # 1 之类是 scp 自己报的确定错误（路径不存在等），不是传输层。
                raise SystemExit(
                    f"scp 失败（rc={r.returncode}）：{remote}: {_one_line(r.stderr)}")
            else:
                why = f"scp rc=255：{_one_line(r.stderr)}"
        if attempt >= TRANSPORT_RETRIES_MAX:
            raise InvalidRound(f"文件写入重发 {attempt} 次仍未落地完整文件（{why}）", remote)
        attempt += 1
        TRANSPORT_RETRIES += 1
        print(f"  NOTE  传输失败（{why}），第 {attempt}/{TRANSPORT_RETRIES_MAX} 次重发：{remote}")
        time.sleep(0.5 * attempt)


def host_nginx_snapshot() -> list[str]:
    """宿主真实 nginx 的配置清单（名字 + 大小 + mtime）。冒烟前后必须逐行相同。

    FRF 上的 nginx 是宝塔装的：配置根在 `/www/server/nginx/conf`，`/etc/nginx`
    根本不存在。真正在服务那 6 个项目的站点目录是 `/www/server/zaobot/vhost/nginx`
    ——它只有 root 读得到，所以那一处走 `sudo -n`（拿不到就退回普通 ls，不该因为
    快照取不到而把冒烟跑红）。三处都记，哪处在就比哪处——全程只有 `ls`，不碰内容。
    加上 mtime 是为了连「同名文件被改写」也能抓到，而不只是「有没有多文件」。
    """
    _, out, _ = ssh(
        'for d in /etc/nginx/conf.d /www/server/nginx/conf /www/server/zaobot/vhost/nginx; do '
        'echo "[$d]"; sudo -n ls -l --time-style=+%F_%T "$d" 2>/dev/null '
        '|| ls -l --time-style=+%F_%T "$d" 2>/dev/null; done'
    )
    return out.splitlines()


def login_timing(username: str, password: str) -> float:
    """一次登录的耗时（秒）。用于「未知用户不是瞬间返回」的比较。

    单次 curl 偶尔会拿不到 time_total（远端瞬时故障）；重试两次，仍失败返回 -1，
    由调用方按「有效样本」过滤，避免一条异常把整条断言打成 FAIL。
    """
    payload = json.dumps({"username": username, "password": password})
    for _ in range(3):
        _, out = curl(
            f"-b {DIR}/c.txt -o /dev/null -w '%{{time_total}}' "
            f"-X POST -H 'content-type: application/json' -d '{payload}' "
            f"http://127.0.0.1:{PORT}/api/auth/login"
        )
        try:
            value = float(out)
        except ValueError:
            value = -1.0
        if value > 0:
            return value
        time.sleep(0.2)
    return -1.0


def response_headers(path: str, accept: str | None = None) -> dict[str, str]:
    """只取响应头。名字统一小写，值原样（大小写敏感的 CSP 也能看）。

    `accept` 用于 clean URL：它只认显式 `Accept: text/html`，curl 默认 `*/*` 会 404。
    """
    hdr = f" -H 'Accept: {accept}'" if accept else ""
    _, out, _ = ssh(f"curl -s -D - -o /dev/null{hdr} http://127.0.0.1:{PORT}{path}")
    headers: dict[str, str] = {}
    for line in out.splitlines():
        if ":" not in line:
            continue
        name, _, value = line.partition(":")
        headers[name.strip().lower()] = value.strip()
    return headers


def post_raw_code(remote_file: str, path: str) -> str:
    """直接把远端文件当请求体发出去，只回状态码。"""
    _, out = curl(
        f"-o /dev/null -w '%{{http_code}}' -X POST -H 'content-type: application/json' "
        f"--data-binary @{remote_file} http://127.0.0.1:{PORT}{path}"
    )
    return out.strip()


# ---------------------------------------------------------------------------
# 夹具采集（--capture）
#
# 冒烟把每个接口都真实调了一遍，把响应原样存下来就是最准的夹具。存盘前必须
# 脱敏：这份脚本读的是 FRF 的真实环境，主机名、内网 IP、别人的容器与路径不能
# 进仓库。采集结束后再对产物做一次自检，命中就非 0 退出。
# ---------------------------------------------------------------------------

CAPTURE_DIR: str | None = None
RAW_DIR: str | None = None
KEEP = False
SECTION = 1
# --sections 过滤：None = 跑全部 26 段；否则只跑集合里的独立段（18-26）。
SELECTED_SECTIONS: set[int] | None = None
SEQ = 0
EXIT_FAIL = 1     # 至少一条断言失败：本轮证明了产品有问题
EXIT_INVALID = 3  # 本轮无效：传输在命令开始后中断/重发耗尽，什么也没证明，可重跑
INDEX: list[dict] = []

SCRUB_COUNTS = {
    "hostname": 0, "ip_private": 0, "ip_public": 0, "project_path": 0,
    "docker_item": 0, "cert_domain": 0, "port_process": 0,
    "container_ref": 0, "cert_domain_ref": 0,
}
SCRUB_CTX: dict = {
    "hostname": "",
    "containers": {},   # 原始容器名 → svc-N
    "certs": {},        # 原始域名 → site-N.example
    "procs": {},        # 原始进程名 → proc-N
    "projects": {},     # /app/github/<项目> → /srv/app-N
}

PORT_WHITELIST = {
    "sshd", "nginx", "docker-proxy", "mysqld", "mariadbd", "postgres",
    "redis-server", "zaobot", "systemd-resolve",
}
IP_RE = re.compile(r"(?<![\d.])(\d{1,3}(?:\.\d{1,3}){3})(?![\d.])")


def section(n: int, title: str) -> None:
    global SECTION
    SECTION = n
    print(f"[{n}/24] {title}")


def _stable_n(seed: str) -> int:
    """同一个原始值每次映射到同一个结果（1..254）。"""
    h = hashlib.sha256(seed.encode("utf-8")).digest()
    return int.from_bytes(h[:4], "big") % 254 + 1


def _map_ip(ip: str) -> str:
    parts = ip.split(".")
    try:
        octs = [int(p) for p in parts]
    except ValueError:
        return ip
    if len(octs) != 4 or any(o > 255 for o in octs):
        return ip
    # 语义地址保留：回环与通配地址本身说明问题
    if ip in ("127.0.0.1", "0.0.0.0"):
        return ip
    # 已经是保留段就别再映射（幂等）
    if ip.startswith("192.0.2.") or ip.startswith("198.51.100."):
        return ip
    if (ip.startswith("10.") or ip.startswith("192.168.")
            or (ip.startswith("172.") and 16 <= octs[1] <= 31)):
        SCRUB_COUNTS["ip_private"] += 1
        return f"192.0.2.{_stable_n(ip)}"
    SCRUB_COUNTS["ip_public"] += 1
    return f"198.51.100.{_stable_n(ip)}"


def _container_label(name: str) -> str:
    m = SCRUB_CTX["containers"]
    if name not in m:
        m[name] = f"svc-{len(m) + 1}"
    return m[name]


def _cert_label(domain: str) -> str:
    m = SCRUB_CTX["certs"]
    if domain not in m:
        m[domain] = f"site-{len(m) + 1}.example"
    return m[domain]


def _proc_label(proc: str) -> str:
    m = SCRUB_CTX["procs"]
    if proc not in m:
        m[proc] = f"proc-{len(m) + 1}"
    return m[proc]


def _project_label(project: str) -> str:
    m = SCRUB_CTX["projects"]
    if project not in m:
        m[project] = f"/srv/app-{len(m) + 1}"
    return m[project]


def _scrub_components(comps: list) -> None:
    for c in comps:
        if not isinstance(c, dict):
            continue
        items = c.get("items")
        if not isinstance(items, list):
            continue
        kind = c.get("kind")
        if kind == "docker":
            for it in items:
                if not isinstance(it, dict):
                    continue
                name = str(it.get("name") or "")
                label = _container_label(name)
                SCRUB_COUNTS["docker_item"] += 1
                it["name"] = label
                # detail 形如 "<镜像> · <状态文字>"。镜像换掉，状态原样保留。
                detail = str(it.get("detail") or "")
                status = ""
                if " · " in detail:
                    _, _, status = detail.partition(" · ")
                n = label.rsplit("-", 1)[-1]
                it["detail"] = f"registry.example/app-{n}:latest" + (
                    f" · {status}" if status else "")
        elif kind == "certbot":
            for it in items:
                if not isinstance(it, dict):
                    continue
                domain = str(it.get("name") or "")
                if not domain:
                    continue
                it["name"] = _cert_label(domain)
                SCRUB_COUNTS["cert_domain"] += 1


def _scrub_ports(ports: list) -> None:
    for p in ports:
        if not isinstance(p, dict):
            continue
        raw = p.get("process")
        if not raw:
            continue
        out = []
        for tok in str(raw).split(","):
            tok = tok.strip()
            if not tok:
                continue
            if tok in PORT_WHITELIST:
                out.append(tok)
            else:
                out.append(_proc_label(tok))
                SCRUB_COUNTS["port_process"] += 1
        p["process"] = ",".join(out)


def _scrub_text(s: str) -> str:
    if not s:
        return s
    host = SCRUB_CTX["hostname"]
    if host:
        # 边界匹配：主机名是短词时别把别的单词一起换掉
        pat = re.compile(r"(?<![A-Za-z0-9-])" + re.escape(host) + r"(?![A-Za-z0-9-])", re.I)
        s, n = pat.subn("demo-host", s)
        SCRUB_COUNTS["hostname"] += n

    def _proj(m: re.Match) -> str:
        SCRUB_COUNTS["project_path"] += 1
        return _project_label(m.group(1))

    s = re.sub(r"/app/github/([A-Za-z0-9._-]+)", _proj, s)

    # 容器名只在 docker 组件的 items 里做结构化替换（见 _scrub_components）。
    # 不做全局文本替换：宿主机上恰好有个容器叫 `postgres`，而 `postgres` 同时
    # 是 /env 里的组件 kind——全局替换会把契约本身改坏。

    for domain, label in SCRUB_CTX["certs"].items():
        if domain and domain in s:
            s, n = re.subn(re.escape(domain), label, s)
            SCRUB_COUNTS["cert_domain_ref"] += n

    s = IP_RE.sub(lambda m: _map_ip(m.group(1)), s)
    return s


def _walk_text(v):
    if isinstance(v, str):
        return _scrub_text(v)
    if isinstance(v, list):
        return [_walk_text(x) for x in v]
    if isinstance(v, dict):
        return {k: _walk_text(x) for k, x in v.items()}
    return v


def scrub_doc(obj):
    """返回脱敏后的副本（调用方拿到的原响应保持真实，断言不受影响）。"""
    doc = copy.deepcopy(obj)
    if isinstance(doc, dict):
        comps = doc.get("components")
        if isinstance(comps, list):
            # 先走结构，把容器/证书的映射建起来，文本替换才能前后一致
            _scrub_components(comps)
        facts = doc.get("facts")
        if isinstance(facts, dict) and isinstance(facts.get("ports"), list):
            _scrub_ports(facts["ports"])
    return _walk_text(doc)


def _api_relative(path: str) -> str:
    if path.startswith("/api/"):
        return path[len("/api/"):]
    if path == "/api":
        return ""
    return path


def _fixture_base(method: str, path: str) -> str:
    p = _api_relative(path)
    # 动态 id 归一。先处理命名前缀，再处理通用的「前缀_长 hex」。
    p = re.sub(r"(?<![A-Za-z0-9])r_[0-9a-fA-F]{12,}", "RUN", p)
    p = re.sub(r"(?<![A-Za-z0-9])dr_[0-9a-fA-F]{12,}", "DRAFT", p)
    p = re.sub(
        r"(?<![A-Za-z0-9])([A-Za-z][A-Za-z0-9]*)_[0-9a-fA-F]{12,}",
        lambda m: m.group(1).upper(), p,
    )
    p = re.sub(r"[^A-Za-z0-9._-]+", "_", p).strip("_")
    p = re.sub(r"_+", "_", p)
    return f"{method.upper()}_{p or 'root'}"


def _write_json(name: str, obj, raw: bool = False) -> None:
    assert CAPTURE_DIR is not None
    base = RAW_DIR if raw else CAPTURE_DIR
    assert base is not None
    path = os.path.join(base, name)
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(obj, f, ensure_ascii=False, indent=2)
        f.write("\n")


def capture_response(method: str, path: str, obj, raw: bool = False,
                     label: str | None = None, filename: str | None = None) -> None:
    global SEQ
    if CAPTURE_DIR is None:
        return
    SEQ += 1
    seq = SEQ
    base = filename or _fixture_base(method, path)
    fname = f"{base}.{seq}.json"
    clean = scrub_doc(obj)
    _write_json(fname, clean, raw=True)
    entry = {
        "file": fname,
        "method": method.upper(),
        "path": path,
        "section": SECTION,
        "seq": seq,
    }
    if raw:
        entry["raw"] = True
    if label:
        entry["label"] = label
        _write_json(f"{label}.json", clean)
    INDEX.append(entry)


def api_http(method: str, path: str, body: dict | None = None,
             headers: list[str] | None = None, auth: bool = True,
             label: str | None = None, timeout: int = 90) -> tuple[int, dict]:
    """发请求并返回 (HTTP 状态码, 解析后的响应)。响应会进采集。"""
    if not path.startswith("/api"):
        path = "/api" + path
    jar = f"-b {DIR}/c.txt -c {DIR}/c.txt" if auth else ""
    hdr = "".join(f" -H '{h}'" for h in (headers or []))
    data = ""
    if body is not None:
        data = f" -H 'content-type: application/json' -d '{json.dumps(body)}'"
    code, out, err = ssh(
        f"curl -s -m 60 {jar}{hdr} -X {method}{data} "
        f"-w '\\n%{{http_code}}' http://127.0.0.1:{PORT}{path}",
        timeout=timeout,
    )
    status = 0
    text = out.strip()
    if code == 0:
        body_text, sep, code_text = text.rpartition("\n")
        if sep and code_text.strip().isdigit():
            text = body_text
            status = int(code_text.strip())
    else:
        text = err.strip() or text
    try:
        obj = json.loads(text) if text else {}
    except json.JSONDecodeError:
        obj = {"_raw": text}
    capture_response(method, path, obj, raw="_raw" in obj, label=label)
    return (status or code), obj


def api(method: str, path: str, body: dict | None = None,
        label: str | None = None, headers: list[str] | None = None,
        auth: bool = True) -> dict:
    _, obj = api_http(method, path, body=body, headers=headers, auth=auth, label=label)
    return obj


def chat(text: str, label: str | None = None) -> list[dict]:
    payload = json.dumps({"messages": [{"role": "user", "content": text}]})
    jar = f"-b {DIR}/c.txt"
    _, out, _ = ssh(
        f"curl -sN -m 60 {jar} -H 'content-type: application/json' "
        f"-d '{payload}' http://127.0.0.1:{PORT}/api/bot/chat",
        timeout=120,
    )
    events = []
    for block in out.split("\n\n"):
        data = "".join(l[5:].strip() for l in block.splitlines() if l.startswith("data:"))
        if data:
            try:
                events.append(json.loads(data))
            except json.JSONDecodeError:
                pass
    capture_response("POST", "/api/bot/chat", events, label=label,
                     filename="agent-chat")
    return events


def chat_session(text: str) -> tuple[list[dict], str]:
    """新协议对话（只传 message）：会话与消息会落库，供第 23 段验「秘密不落库」。"""
    payload = json.dumps({"message": text})
    jar = f"-b {DIR}/c.txt"
    _, out, _ = ssh(
        f"curl -sN -m 60 {jar} -H 'content-type: application/json' "
        f"-d '{payload}' http://127.0.0.1:{PORT}/api/bot/chat",
        timeout=120,
    )
    events = []
    for block in out.split("\n\n"):
        data = "".join(l[5:].strip() for l in block.splitlines() if l.startswith("data:"))
        if data:
            try:
                events.append(json.loads(data))
            except json.JSONDecodeError:
                pass
    capture_response("POST", "/api/bot/chat", events, filename="agent-chat")
    sid = next((e.get("id") for e in events if e.get("type") == "session"), "")
    return events, sid or ""


failures: list[str] = []


def check(name: str, ok: bool, detail: str = "") -> None:
    print(f"  {'PASS' if ok else 'FAIL'}  {name}" + (f"   {detail}" if detail else ""))
    if not ok:
        failures.append(name)


def _fw_calls() -> list[str]:
    """假 ufw / firewall-cmd / sshd / fail2ban-client 收到的 argv（按时间）。"""
    return [l for l in ssh(f"cat {FW_LOG} 2>/dev/null")[1].splitlines() if l.strip()]


def _sec_calls() -> list[str]:
    """本节独立 systemctl 记录器的调用记录。"""
    return [l for l in ssh(f"cat {SEC_SYSTEMCTL_LOG} 2>/dev/null")[1].splitlines()
            if l.strip()]


def _clear(*paths: str) -> None:
    ssh("; ".join(f": > {p}" for p in paths) + "; echo ok")


def _wait_port_closed(port: int, timeout: float = 5.0,
                      interval: float = 0.2) -> tuple[bool, str]:
    """`pkill` 之后轮询端口真正没人监听（不是固定 sleep）。

    发信号不等于进程已退：SIGTERM 之后优雅停机可能还要占着监听端口一段时间。
    每 `interval` 秒做一次真实 TCP connect；超时返回 False，并带上
    `ss -ltnp` 里该端口那一行（仍在监听的进程），供断言失败信息直接使用。
    """
    probe = (f"python3 -c 'import socket; "
             f"socket.create_connection((\"127.0.0.1\", {port}), 1).close()'")
    deadline = time.time() + timeout
    while True:
        if ssh(f"{probe} >/dev/null 2>&1 && echo y || echo n")[1].strip() == "n":
            return True, ""
        if time.time() >= deadline:
            line = ssh(f"ss -ltnp 2>/dev/null | grep '127.0.0.1:{port} ' || true")[1].strip()
            return False, line or f"ss 无 127.0.0.1:{port} 行，但连接仍成功"
        time.sleep(interval)


def _api_query(path: str) -> tuple[int, dict]:
    """GET + query。URL 用单引号包住：多参数里的 `&` 不能被远端 shell 解释。"""
    _, out, _ = ssh(
        f"curl -s -m 60 -b {DIR}/c.txt -w '\\n%{{http_code}}' "
        f"'http://127.0.0.1:{PORT}{path}'")
    status = 0
    text = out.strip()
    body, sep, code = text.rpartition("\n")
    if sep and code.strip().isdigit():
        text, status = body, int(code.strip())
    try:
        obj = json.loads(text) if text else {}
    except json.JSONDecodeError:
        obj = {"_raw": text}
    return status, obj


def _section_security() -> None:
    """S-09：防火墙 / SSH 状态 / fail2ban / WAF / 日志。

    整段只用沙箱假二进制：ufw、firewall-cmd、sshd、fail2ban-client、systemctl
    全部落在 {FAKEBIN}，argv 写 {FW_LOG} / {SEC_SYSTEMCTL_LOG}。不写 /etc/ssh、
    /etc/fail2ban，不启停任何系统服务；宿主 nginx 全程只读快照比对。
    """
    section(18, "安全冲刺：防火墙 / SSH / fail2ban / WAF / 日志（假二进制）")
    host_before = host_nginx_snapshot()

    # ---- 装假二进制。ufw 与 firewall-cmd 先同时在场，验证冲突判定。 ----
    put(f"{FAKEBIN}/ufw", FAKE_UFW
        .replace("__LOG__", FW_LOG).replace("__STATE__", FW_UFW_STATE))
    put(f"{FAKEBIN}/firewall-cmd", FAKE_FIREWALLC.replace("__LOG__", FW_LOG))
    put(f"{FAKEBIN}/sshd", FAKE_SSHD.replace("__LOG__", FW_LOG))
    put(f"{FAKEBIN}/who", FAKE_WHO.replace("__LOG__", SSH_WHO_LOG)
        .replace("__STATE__", SSH_TERM_STATE))
    put(f"{FAKEBIN}/loginctl", FAKE_LOGINCTL.replace("__LOG__", SSH_LOGINCTL_LOG)
        .replace("__STATE__", SSH_TERM_STATE))
    put(f"{FAKEBIN}/pkill", FAKE_PKILL.replace("__LOG__", SSH_PKILL_LOG)
        .replace("__STATE__", SSH_TERM_STATE))
    put(f"{FAKEBIN}/journalctl", FAKE_JOURNAL.replace("__LOG__", SSH_LOGIN_LOG))
    put(f"{FAKEBIN}/fail2ban-client", FAKE_F2B.replace("__LOG__", FW_LOG))
    put(f"{FAKEBIN}/systemd-run", FAKE_SYSTEMD_RUN.replace("__LOG__", FW_LOG))
    real_systemctl = ssh("command -v systemctl")[1].strip() or "/usr/bin/systemctl"
    put(f"{FAKEBIN}/systemctl", FAKE_SEC_SYSTEMCTL
        .replace("__REAL__", real_systemctl).replace("__LOG__", SEC_SYSTEMCTL_LOG)
        .replace("__ALLOW__", SEC_SYSTEMCTL_ALLOW))
    _clear(FW_LOG, SEC_SYSTEMCTL_LOG, FW_UFW_STATE, SSH_WHO_LOG, SSH_LOGIN_LOG,
           SSH_TERM_STATE, SSH_LOGINCTL_LOG, SSH_PKILL_LOG)
    ssh(f"chmod +x {FAKEBIN}/ufw {FAKEBIN}/firewall-cmd {FAKEBIN}/sshd "
        f"{FAKEBIN}/who {FAKEBIN}/loginctl {FAKEBIN}/pkill {FAKEBIN}/journalctl "
        f"{FAKEBIN}/fail2ban-client "
        f"{FAKEBIN}/systemctl {FAKEBIN}/systemd-run && rm -f {SEC_SYSTEMCTL_ALLOW}")

    # ---- 1. 防火墙（假 ufw） ----
    conflict = api("GET", "/api/firewall", label="firewall-conflict")
    ci = conflict.get("item") or {}
    check("ufw 与 firewalld 并存时拒绝选择管理器",
          ci.get("manager") is None and "同时安装" in (ci.get("message") or ""),
          str(ci.get("message"))[:60])
    ssh(f"rm -f {FAKEBIN}/firewall-cmd")
    _clear(FW_LOG)

    # ssh_port 在接口里来自 discover 的配置解析（只读 /etc/ssh），不是 sshd -T；
    # 宿主真实配置是 Port 56180，改了它才能看到 2222——那是红线，不做。
    cfg_raw = ssh("awk '/^[[:space:]]*Port[[:space:]]/{print $2; exit}' "
                  "/etc/ssh/sshd_config")[1].strip()
    cfg_port = int(cfg_raw) if cfg_raw.isdigit() else 22

    fw = api("GET", "/api/firewall", label="firewall")
    fi = fw.get("item") or {}
    fw_rules = fi.get("rules") or []
    check("manager=ufw", fi.get("manager") == "ufw", str(fi.get("manager")))
    check("active / running 均为 true",
          fi.get("active") is True and fi.get("running") is True,
          f"{fi.get('active')}/{fi.get('running')}")
    check("规则数组解析出 22/tcp allow",
          any(r.get("to") == "22/tcp" and r.get("action") == "allow" for r in fw_rules),
          str(fw_rules[:2]))
    check("zaobot_port 是面板监听端口", fi.get("zaobot_port") == PORT, str(fi.get("zaobot_port")))
    check("ssh_port 来自宿主 sshd 配置（只读）", fi.get("ssh_port") == cfg_port,
          f"{fi.get('ssh_port')}（/etc/ssh Port {cfg_port}；接口不走 sshd -T）")

    # 405 的响应体是空的；api_http 会把「纯状态码」当成 JSON 数字解析，
    # 所以这里直接看 curl 的 %{http_code}，不经过响应体解析。
    fw_405 = ssh(f"curl -s -o /dev/null -w '%{{http_code}}' -b {DIR}/c.txt "
                 f"-X POST http://127.0.0.1:{PORT}/api/firewall")[1].strip()
    check("POST /api/firewall 仍 405（无写端点）", fw_405 == "405", fw_405)

    # 预演：计划里必须有命令，磁盘上的 argv 里必须没有
    _clear(FW_LOG)
    allow_dry = api("POST", "/playbooks/firewall_allow/run", {
        "params": {"manager": "ufw", "port": "8080", "protocol": "tcp"},
        "dry_run": True,
    })
    ad = allow_dry.get("run") or {}
    plans = [p for s in (ad.get("report") or []) for p in (s.get("plan") or [])]
    check("firewall_allow 预演状态", ad.get("status") == "dry_run", str(ad.get("status")))
    check("预演计划含 ufw allow 8080/tcp",
          any("ufw allow 8080/tcp" in p for p in plans), str(plans)[:70])
    check("预演没有真实调用", not any("allow 8080" in l for l in _fw_calls()))

    # C2b 负向：危险剧本缺密码/错密码必须 400 且不落运行记录。
    runs_before = len(api("GET", "/runs?limit=5").get("items") or [])
    missing_code, missing_body = api_http("POST", "/playbooks/firewall_allow/run", {
        "params": {"manager": "ufw", "port": "8080", "protocol": "tcp"},
        "dry_run": False,
    }, label="reauth-missing")
    check("危险剧本缺密码 400 reauth_required",
          missing_code == 400 and missing_body.get("code") == "reauth_required",
          f"{missing_code} {missing_body.get('code')}")
    wrong_code, wrong_body = api_http("POST", "/playbooks/firewall_allow/run", {
        "params": {"manager": "ufw", "port": "8080", "protocol": "tcp"},
        "dry_run": False, "password": "Definitely-Wrong-1",
    }, label="reauth-wrong")
    check("危险剧本错密码 400 reauth_failed",
          wrong_code == 400 and wrong_body.get("code") == "reauth_failed",
          f"{wrong_code} {wrong_body.get('code')}")
    runs_after = len(api("GET", "/runs?limit=5").get("items") or [])
    check("被拒绝的再认证没有创建运行记录",
          runs_after == runs_before, f"{runs_before} -> {runs_after}")
    check("被拒绝时假 ufw 没收到命令",
          not any("allow 8080" in l for l in _fw_calls()), str(_fw_calls()[-2:]))

    allow = api("POST", "/playbooks/firewall_allow/run", {
        "params": {"manager": "ufw", "port": "8080", "protocol": "tcp"},
        "dry_run": False, "password": PASS,
    })
    check("firewall_allow 真跑成功", (allow.get("run") or {}).get("status") == "ok",
          str((allow.get("run") or {}).get("status")))
    check("假 ufw 收到 allow 8080/tcp",
          any("ufw allow 8080/tcp" in l for l in _fw_calls()), str(_fw_calls()[-2:]))

    # 删 SSH 端口：动作层硬拒绝，且拒绝发生在拼命令之前
    _clear(FW_LOG)
    delete_ssh = api("POST", "/playbooks/firewall_delete/run", {
        "params": {"manager": "ufw", "port": "2222", "protocol": "tcp",
                   "zaobot_port": str(PORT)},
        "dry_run": False, "password": PASS,
    })
    dr = delete_ssh.get("run") or {}
    derr = next((s.get("error") for s in (dr.get("report") or []) if s.get("error")), "")
    check("删 SSH 端口被动作层拒绝",
          dr.get("status") == "failed" and "SSH" in derr and "失去远程访问" in derr,
          derr[:70])
    check("拒绝时没有 ufw delete 命令",
          not any("ufw delete" in l for l in _fw_calls()), str(_fw_calls()))

    # ---- 2222 listener：firewall_enable 的自检需要真实监听 ----
    # 先清掉上一次运行可能残留的监听进程并删旧日志；LISTENER_SRC 自身还会
    # 重试 bind（最多 10 秒），避免连续两次冒烟时因端口尚未完全释放而误报。
    put(LISTENER, LISTENER_SRC)
    ssh(f"pkill -f '[p]anel-smoke/listener.py' 2>/dev/null; rm -f {DIR}/listener.log; echo ok")
    ssh(f"(setsid nohup python3 {LISTENER} > {DIR}/listener.log 2>&1 < /dev/null &); echo ok")
    up = False
    listener_log = ""
    for _ in range(75):
        if ssh(f"{CONNECT_SEC} >/dev/null 2>&1 && echo y || echo n")[1].strip() == "y":
            up = True
            break
        time.sleep(0.2)
    if not up:
        listener_log = ssh(f"cat {DIR}/listener.log 2>/dev/null | tail -n 5")[1].strip()
    check("127.0.0.1:2222 listener 已启动", up, listener_log[:200])

    # 启用：补 2222 与 20077 → --force enable → 自检
    _clear(FW_LOG)
    enable = api("POST", "/playbooks/firewall_enable/run", {
        "params": {"manager": "ufw", "zaobot_port": str(PORT)}, "dry_run": False,
        "password": PASS,
    })
    er = enable.get("run") or {}
    etext = " ".join(s.get("text") or "" for s in (er.get("report") or []))
    calls = _fw_calls()
    try:
        i_ssh = calls.index("ufw allow 2222/tcp")
        i_panel = calls.index("ufw allow 20077/tcp")
        i_force = calls.index("ufw --force enable")
        ordered = i_ssh < i_panel < i_force
    except ValueError:
        ordered = False
    check("firewall_enable 成功", er.get("status") == "ok", str(er.get("status")))
    check("顺序：补 2222 → 补 20077 → --force enable", ordered, " / ".join(calls))
    check("SSH 端口取自 sshd -T（2222）",
          any("sshd -T" in l for l in calls))
    check("启用后自检通过", "自检均通过" in etext, etext[:70])

    # 负向：停掉 listener 再启用 → 自检失败 → 自动 ufw disable
    ssh(f"pkill -f '[p]anel-smoke/listener.py' 2>/dev/null; echo ok")
    down, down_line = _wait_port_closed(SEC_SSH_PORT)
    check("listener 已停止", down, down_line)

    _clear(FW_LOG)
    enable_bad = api("POST", "/playbooks/firewall_enable/run", {
        "params": {"manager": "ufw", "zaobot_port": str(PORT)}, "dry_run": False,
        "password": PASS,
    })
    ebr = enable_bad.get("run") or {}
    eberr = next((s.get("error") for s in (ebr.get("report") or []) if s.get("error")), "")
    bad_calls = _fw_calls()
    disabled_after = ("ufw disable" in bad_calls
                      and bad_calls.index("ufw disable") > bad_calls.index("ufw --force enable")
                      if "ufw --force enable" in bad_calls else False)
    check("自检失败时启用失败", ebr.get("status") == "failed", str(ebr.get("status")))
    check("失败文案说明已自动停用", "已自动停用" in eberr and "失去访问" in eberr,
          eberr[:80])
    check("失败后自动执行了 ufw disable", disabled_after, " / ".join(bad_calls))

    # ---- 1b. 防火墙防自锁回滚（ADR-037 / C2-02） ----
    # 假 ufw 报 Status: active，因此 firewall_enable 属于「启用一个本来就在
    # 生效的防火墙」：playbook crate 不再挂回滚（挂上会在 300 秒后把本来开着
    # 的防火墙关掉）。这里顺带钉住：enable 没有留下待回滚记录。
    pending0 = api("GET", "/api/firewall/pending", label="fw-pending-before")
    check("GET /api/firewall/pending 返回 items 数组",
          isinstance(pending0.get("items"), list), str(pending0))
    check("启用已 active 的防火墙不挂回滚（无待回滚记录）",
          pending0.get("items") == [], str(pending0.get("items")))

    # 列表只读；两个写操作走通用 `POST /playbooks/{id}/run`（入口自己做
    # require_reauth、run 记录与审计），不再有专用 /confirm、/revert 路由。
    anon_pending, _ = api_http("GET", "/api/firewall/pending", auth=False,
                               label="fw-pending-anon")
    anon_confirm_code, _ = api_http(
        "POST", "/playbooks/firewall_revert_confirm/run",
        {"params": {"id": "0" * 16}, "dry_run": False},
        auth=False, label="fw-confirm-anon")
    anon_revert_code, _ = api_http(
        "POST", "/playbooks/firewall_revert_now/run",
        {"params": {"id": "0" * 16}, "dry_run": False},
        auth=False, label="fw-revert-anon")
    check("GET /api/firewall/pending 未登录 401", anon_pending == 401, str(anon_pending))
    check("确认保留剧本未登录 401", anon_confirm_code == 401, str(anon_confirm_code))
    check("立即回滚剧本未登录 401", anon_revert_code == 401, str(anon_revert_code))

    # 只读：清空日志后单独请求一次，不能出现任何外部命令调用。
    _clear(FW_LOG)
    api("GET", "/api/firewall/pending", label="fw-pending-readonly")
    check("GET /api/firewall/pending 只读（无 ufw / fail2ban 调用）",
          not any(l.startswith(("ufw ", "fail2ban-client ")) for l in _fw_calls()),
          str(_fw_calls()))

    # 非生命线端口：不进触发集，不挂定时器。
    _clear(FW_LOG)
    deny_other = api("POST", "/playbooks/firewall_deny/run", {
        "params": {"manager": "ufw", "port": "18080", "protocol": "tcp",
                   "zaobot_port": str(PORT)},
        "dry_run": False, "password": PASS,
    })
    dor = deny_other.get("run") or {}
    check("deny 非生命线端口 18080 成功", dor.get("status") == "ok", str(dor.get("status")))
    check("非生命线 deny 没有 systemd-run",
          not any(l.startswith("systemd-run ") for l in _fw_calls()),
          str(_fw_calls()))

    # 越界的 revert_after_secs：动作层在挂定时器 / 改规则之前拒绝。
    # 必须放在第一次 deny 2222 之前：端口已有 blanket deny 时 R1-6 会跳过
    # 回滚分支，越界参数就轮不到校验了。
    _clear(FW_LOG)
    bad_code, bad_run_body = api_http("POST", "/playbooks/firewall_deny/run", {
        "params": {"manager": "ufw", "port": "2222", "protocol": "tcp",
                   "zaobot_port": str(PORT), "revert_after_secs": "10"},
        "dry_run": False, "password": PASS,
    }, label="fw-revert-secs-10")
    bad_run = bad_run_body.get("run") or {}
    bad_err = next((s.get("error") for s in (bad_run.get("report") or [])
                    if s.get("error")), "")
    check("revert_after_secs=10 被拒绝（run failed）",
          bad_run.get("status") == "failed" and "60-3600" in bad_err,
          f"HTTP {bad_code} {bad_err[:60]}")
    check("越界参数没有执行 ufw deny / systemd-run",
          not any(l.startswith(("ufw deny", "systemd-run ")) for l in _fw_calls()),
          str(_fw_calls()))

    # 生命线端口（假 sshd 报 2222）：先挂 300 秒自动回滚，再执行 deny。
    _clear(FW_LOG)
    deny_ssh = api("POST", "/playbooks/firewall_deny/run", {
        "params": {"manager": "ufw", "port": "2222", "protocol": "tcp",
                   "zaobot_port": str(PORT)},
        "dry_run": False, "password": PASS,
    })
    dsr = deny_ssh.get("run") or {}
    check("deny SSH 端口 2222 成功", dsr.get("status") == "ok", str(dsr.get("status")))
    srun = [l for l in _fw_calls() if l.startswith("systemd-run ")]
    first_arm = next((l for l in srun if "--on-active=300s" in l), "")
    check("deny 2222 挂上了 systemd-run 自动回滚", bool(first_arm), str(_fw_calls()[-3:]))
    check("systemd-run argv 完整（300s / AccuracySec=1s / --collect / firewall-revert）",
          bool(first_arm)
          and "--timer-property=AccuracySec=1s" in first_arm
          and "--collect" in first_arm and "firewall-revert" in first_arm,
          first_arm)

    pending_deny = api("GET", "/api/firewall/pending", label="fw-pending-deny")
    deny_items = [i for i in (pending_deny.get("items") or [])
                  if i.get("trigger") == "firewall_deny"
                  and (i.get("forward") or {}).get("port") == 2222]
    item = deny_items[-1] if deny_items else {}
    rid = str(item.get("id") or "")
    check("pending 列表含这条 deny 记录且 trigger=firewall_deny",
          bool(rid) and item.get("unit") == f"zaobot-fw-revert-{rid}", str(item))
    check("systemd-run 的单元与记录 ID 一致",
          bool(rid) and any(f"--unit=zaobot-fw-revert-{rid}" in l for l in srun)
          and any(l.split()[-1] == rid for l in srun),
          str(srun[-2:]))

    # 立即回滚第一条记录：先核对正向规则仍在，再删除该 deny 规则
    # （ADR-037 修订：deny 的逆向是 delete deny，不是追加 allow——ufw 的 allow
    # 会被更早的 deny 遮蔽，firewalld 的 accept 也压不过 _deny 链）。
    rev = api("POST", "/playbooks/firewall_revert_now/run",
              {"params": {"id": rid}, "dry_run": False, "password": PASS},
              label="fw-revert")
    rr = rev.get("run") or {}
    check("立即回滚成功", rr.get("status") == "ok", str(rr.get("status")))
    check("立即回滚执行了 ufw delete deny 2222/tcp（逆向）",
          any(l == "ufw delete deny 2222/tcp" for l in _fw_calls()),
          str(_fw_calls()[-4:]))
    state_after = ssh(
        f"grep -c '^2222/tcp DENY Anywhere$' {FW_UFW_STATE} 2>/dev/null || true"
    )[1].strip()
    check("立即回滚后假 ufw 状态里不再有 deny 2222/tcp",
          state_after in ("", "0"), state_after)
    after_revert = api("GET", "/api/firewall/pending", label="fw-pending-reverted")
    check("立即回滚后记录已删除",
          all(i.get("id") != rid for i in (after_revert.get("items") or [])),
          str(after_revert.get("items")))

    # 再 deny 一次 2222（状态已清空，会重新挂回滚），然后走确认保留。
    _clear(FW_LOG)
    deny2 = api("POST", "/playbooks/firewall_deny/run", {
        "params": {"manager": "ufw", "port": "2222", "protocol": "tcp",
                   "zaobot_port": str(PORT)},
        "dry_run": False, "password": PASS,
    })
    d2r = deny2.get("run") or {}
    check("再次 deny 2222 成功", d2r.get("status") == "ok", str(d2r.get("status")))
    items2 = (api("GET", "/api/firewall/pending", label="fw-pending-deny2")
              .get("items") or [])
    rid2 = next((str(i.get("id")) for i in items2
                 if i.get("trigger") == "firewall_deny"
                 and (i.get("forward") or {}).get("port") == 2222), "")
    check("再次 deny 生成了第二条待回滚记录",
          bool(rid2) and rid2 != rid, f"{rid} -> {rid2}")

    # 确认保留缺密码：通用入口 400 reauth_required，且不产生 run 记录。
    runs_before = len(api("GET", "/runs?playbook_id=firewall_revert_confirm&limit=5")
                      .get("items") or [])
    _clear(SEC_SYSTEMCTL_LOG)
    miss_code, miss_body = api_http(
        "POST", "/playbooks/firewall_revert_confirm/run",
        {"params": {"id": rid2}, "dry_run": False},
        label="fw-confirm-missing-password")
    check("确认保留缺密码 400 reauth_required",
          miss_code == 400 and miss_body.get("code") == "reauth_required",
          f"{miss_code} {miss_body.get('code')}")
    runs_after = len(api("GET", "/runs?playbook_id=firewall_revert_confirm&limit=5")
                     .get("items") or [])
    check("被拒绝的再认证没有创建运行记录",
          runs_after == runs_before, f"{runs_before} -> {runs_after}")
    check("缺密码没有停定时器",
          not any(l.startswith("stop zaobot-fw-revert-") for l in _sec_calls()),
          " / ".join(_sec_calls()))

    # R1-6：同端口/proto 的 blanket deny 已存在时，重复 deny 不再挂回滚
    # （否则 firewalld 去重后的回滚会删掉唯一那条 deny、把端口打开）。
    _clear(FW_LOG)
    dup = api("POST", "/playbooks/firewall_deny/run", {
        "params": {"manager": "ufw", "port": "2222", "protocol": "tcp",
                   "zaobot_port": str(PORT)},
        "dry_run": False, "password": PASS,
    })
    dup_run = dup.get("run") or {}
    items_dup = (api("GET", "/api/firewall/pending", label="fw-pending-dup")
                 .get("items") or [])
    check("重复 deny 已存在的规则不再挂回滚",
          dup_run.get("status") == "ok"
          and not any(l.startswith("systemd-run ") for l in _fw_calls())
          and {str(i.get("id")) for i in items_dup} == {rid2},
          f"{dup_run.get('status')} {str(_fw_calls()[-3:])}")

    # 正确密码：确认保留 → 停定时器 + 删记录；规则本身保留。
    conf = api("POST", "/playbooks/firewall_revert_confirm/run",
               {"params": {"id": rid2}, "dry_run": False, "password": PASS},
               label="fw-confirm")
    cr = conf.get("run") or {}
    check("确认保留成功", cr.get("status") == "ok", str(cr.get("status")))
    check("确认保留停了 zaobot-fw-revert-<id>.timer",
          any(l == f"stop zaobot-fw-revert-{rid2}.timer" for l in _sec_calls()),
          " / ".join(_sec_calls()))
    after_confirm = api("GET", "/api/firewall/pending", label="fw-pending-confirmed")
    check("确认保留后记录已删除",
          all(i.get("id") != rid2 for i in (after_confirm.get("items") or [])),
          str(after_confirm.get("items")))
    kept = ssh(
        f"grep -c '^2222/tcp DENY Anywhere$' {FW_UFW_STATE} 2>/dev/null || true"
    )[1].strip()
    check("确认保留不回滚规则（假 ufw 仍有 deny 2222/tcp）",
          kept.isdigit() and int(kept) >= 1, kept)

    # 非法 id 由动作层拒绝（通用入口返回 200 + run.status=failed，不是 400）。
    bad_id = api("POST", "/playbooks/firewall_revert_confirm/run", {
        "params": {"id": "../etc"}, "dry_run": False, "password": PASS,
    }, label="fw-revert-bad-id")
    bir = bad_id.get("run") or {}
    bierr = next((s.get("error") for s in (bir.get("report") or [])
                  if s.get("error")), "")
    check("非法 id 的确认 run failed 且说明原因",
          bir.get("status") == "failed" and "不合法" in bierr,
          f"{bir.get('status')} {bierr[:60]}")

    # 只读（续）：最后再看一次列表请求本身不产生任何写调用。
    _clear(FW_LOG)
    api("GET", "/api/firewall/pending", label="fw-pending-final")
    check("GET /api/firewall/pending 全程无 fail2ban / ufw 写调用",
          not any(l.startswith(("fail2ban-client reload", "fail2ban-client set ",
                                "ufw allow", "ufw deny", "ufw delete",
                                "ufw enable", "ufw disable"))
                  for l in _fw_calls()),
          str(_fw_calls()))

    # ---- 2. SSH（只读） ----
    _clear(FW_LOG)
    ssh_code, ssh_status = api_http("GET", "/api/ssh/status", label="ssh-status")
    si = ssh_status.get("item") or {}
    ssh_err = ssh_status.get("error") or ""
    ssh_calls = _fw_calls()
    if si:
        check("SSH 状态端口 2222（来自 sshd -T）", si.get("port") == 2222, str(si.get("port")))
        check("permit_root_login=prohibit-password",
              si.get("permit_root_login") == "prohibit-password",
              str(si.get("permit_root_login")))
        check("密码登录 yes", si.get("password_authentication") == "yes",
              str(si.get("password_authentication")))
        check("公钥登录 yes", si.get("pubkey_authentication") == "yes",
              str(si.get("pubkey_authentication")))
        check("来源标记为 sshd -T", si.get("source") == "sshd -T", str(si.get("source")))
        check("读取调用了 sshd -T", "sshd -T" in ssh_calls)
    else:
        # 面板以非 root 运行，/root/.ssh 不可读，status() 在 keys() 处直接 500，
        # 连 sshd -T 都走不到。改权限或换 root 都是红线外操作，只能如实记录。
        print("  NOTE  SSH 状态字段未验证：面板以非 root 运行，/root/.ssh 不可读，"
              "SshConfigRoot::status 在 keys() 处返回 500（接口把内部错误统一成"
              "「服务器内部错误」）；不改权限、不换 root")
        check("SSH 状态接口只读失败而不是产生写动作",
              ssh_code == 500 and bool(ssh_err), f"{ssh_code} {ssh_err[:40]}")
    check("没有 sshd -t（写路径未触发）",
          not any(l.startswith("sshd -t") for l in ssh_calls), str(ssh_calls[-2:]))
    ssh_runs = [r.get("playbook_id") for r in (api("GET", "/runs?limit=60").get("items") or [])]
    check("SSH 写剧本从未执行",
          not any(str(r).startswith("ssh_") for r in ssh_runs), str(ssh_runs[:6]))

    # ---- 2b. SSH 活跃会话（只读，假 who） ----
    sess = api("GET", "/api/ssh/sessions", label="ssh-sessions")
    ss = sess.get("sessions") or []
    check("SSH 会话接口可用", sess.get("available") is True, str(sess.get("note")))
    check("SSH 会话解析出 3 条", len(ss) == 3, str(len(ss)))
    check("SSH 会话字段正确",
          ss and ss[0].get("user") == "root" and ss[0].get("tty") == "pts/0"
          and ss[0].get("pid") == 1234 and ss[0].get("host") == "192.168.5.10",
          str(ss[:1])[:160])
    check("SSH 会话本地/无来源行 host 为 null",
          len(ss) == 3 and ss[2].get("host") is None, str(ss[2:])[:160])
    who_calls = ssh(f"cat {SSH_WHO_LOG} 2>/dev/null")[1]
    check("who 用 argv -u --ips", "who -u --ips" in who_calls, who_calls.strip()[:80])

    # ---- 2b-2. SSH 活跃会话终止（C34-03，假 loginctl / pkill） ----
    # 终止命令只允许落在 {FAKEBIN}：面板进程 PATH 前置了它，所以真跑的
    # loginctl terminate-session / pkill 都只是写日志与状态文件；宿主真实的
    # 同名二进制一次也不会收到调用。每轮前清空日志，断言只看本轮。
    def _ssh_term_calls(path: str) -> list[str]:
        return [l for l in ssh(f"cat {path} 2>/dev/null")[1].splitlines() if l.strip()]

    def _ssh_term_kills() -> list[str]:
        return ([l for l in _ssh_term_calls(SSH_LOGINCTL_LOG) if "terminate-session" in l]
                + _ssh_term_calls(SSH_PKILL_LOG))

    def _ssh_term_error(run: dict) -> str:
        return next((s.get("error") for s in (run.get("report") or [])
                     if s.get("error")), "")

    _clear(SSH_LOGINCTL_LOG, SSH_PKILL_LOG, SSH_TERM_STATE)

    # 三个负向用例：参数缺失 / 非法 tty / tty 不在 who 列表。动作层拒绝时
    # 通用入口返回 200 + run.status=failed（报告里带原因），预检也可能给 400。
    miss_code, miss_body = api_http(
        "POST", "/playbooks/ssh_session_terminate/run",
        {"params": {}, "dry_run": False, "password": PASS},
        label="ssh-term-missing-tty")
    miss_run = miss_body.get("run") or {}
    miss_err = _ssh_term_error(miss_run) or str(miss_body.get("error") or "")
    check("缺 tty 被拒绝（400 或动作失败）",
          (miss_code == 400 and bool(miss_body.get("error")))
          or (miss_run.get("status") == "failed" and "tty" in miss_err),
          f"{miss_code} {miss_err[:80]}")

    bad_tty_code, bad_tty_body = api_http(
        "POST", "/playbooks/ssh_session_terminate/run",
        {"params": {"tty": "../../bin/sh"}, "dry_run": False, "password": PASS},
        label="ssh-term-bad-tty")
    bad_tty_run = bad_tty_body.get("run") or {}
    bad_tty_err = _ssh_term_error(bad_tty_run) or str(bad_tty_body.get("error") or "")
    check("非法 tty 被拒绝（400 或动作失败）",
          (bad_tty_code == 400 and bool(bad_tty_body.get("error")))
          or (bad_tty_run.get("status") == "failed" and "格式无效" in bad_tty_err),
          f"{bad_tty_code} {bad_tty_err[:80]}")

    gone_code, gone_body = api_http(
        "POST", "/playbooks/ssh_session_terminate/run",
        {"params": {"tty": "pts/9"}, "dry_run": False, "password": PASS},
        label="ssh-term-not-listed")
    gone_run = gone_body.get("run") or {}
    gone_err = _ssh_term_error(gone_run) or str(gone_body.get("error") or "")
    check("不在 who 列表的 tty 被拒绝（400 或动作失败）",
          (gone_code == 400 and bool(gone_body.get("error")))
          or (gone_run.get("status") == "failed" and "不存在" in gone_err),
          f"{gone_code} {gone_err[:80]}")
    check("三个负向用例没有发送任何终止命令",
          not _ssh_term_kills(), str(_ssh_term_kills()))
    neg_sessions = api("GET", "/api/ssh/sessions", label="ssh-sessions-after-negatives")
    check("负向用例后会话列表仍为 3 条",
          len(neg_sessions.get("sessions") or []) == 3,
          str([s.get("tty") for s in (neg_sessions.get("sessions") or [])]))

    # 预演：计划里有 terminate 命令，日志里只有只读的 list-sessions。
    _clear(SSH_LOGINCTL_LOG, SSH_PKILL_LOG)
    dry_term = _run_playbook("ssh_session_terminate", {"tty": "pts/0"}, dry_run=True)
    dry_plans = [p for s in (dry_term.get("report") or []) for p in (s.get("plan") or [])]
    check("ssh_session_terminate 预演状态", dry_term.get("status") == "dry_run",
          str(dry_term.get("status")))
    check("预演计划含 loginctl terminate-session 2",
          "loginctl terminate-session 2" in dry_plans, str(dry_plans)[:80])
    check("预演没有真实终止调用（loginctl 只读 list-sessions）",
          any(l.startswith("loginctl list-sessions") for l in _ssh_term_calls(SSH_LOGINCTL_LOG))
          and not _ssh_term_kills(), str(_ssh_term_calls(SSH_LOGINCTL_LOG)))
    dry_sessions = api("GET", "/api/ssh/sessions", label="ssh-sessions-after-dry")
    check("预演后 pts/0 仍在会话列表",
          any(s.get("tty") == "pts/0" for s in (dry_sessions.get("sessions") or [])),
          str([s.get("tty") for s in (dry_sessions.get("sessions") or [])]))

    # 真跑 pts/0：loginctl terminate-session 2；状态文件让 who 少一行。
    _clear(SSH_LOGINCTL_LOG, SSH_PKILL_LOG)
    term0 = _run_playbook("ssh_session_terminate", {"tty": "pts/0"})
    term0_err = _ssh_term_error(term0)
    check("踢出 pts/0 成功（走 loginctl）", term0.get("status") == "ok",
          f"{term0.get('status')} {term0_err[:80]}")
    loginctl0 = _ssh_term_calls(SSH_LOGINCTL_LOG)
    check("假 loginctl 收到 terminate-session 2",
          "loginctl terminate-session 2" in loginctl0, str(loginctl0))
    check("走 loginctl 时没有回退 pkill", not _ssh_term_calls(SSH_PKILL_LOG),
          str(_ssh_term_calls(SSH_PKILL_LOG)))
    after0 = api("GET", "/api/ssh/sessions", label="ssh-sessions-after-pts0")
    ttys0 = [s.get("tty") for s in (after0.get("sessions") or [])]
    check("踢出后 GET /api/ssh/sessions 不再有 pts/0",
          "pts/0" not in ttys0 and len(ttys0) == 2, str(ttys0))

    # 真跑 pts/1：让 loginctl 整体失败，必须回退 pkill -TERM -t pts/1。
    put(f"{FAKEBIN}/loginctl",
        FAKE_LOGINCTL_FAIL.replace("__LOG__", SSH_LOGINCTL_LOG))
    ssh(f"chmod +x {FAKEBIN}/loginctl")
    _clear(SSH_LOGINCTL_LOG, SSH_PKILL_LOG)
    term1 = _run_playbook("ssh_session_terminate", {"tty": "pts/1"})
    term1_err = _ssh_term_error(term1)
    check("踢出 pts/1 成功（loginctl 失败时回退 pkill）", term1.get("status") == "ok",
          f"{term1.get('status')} {term1_err[:80]}")
    pkill1 = _ssh_term_calls(SSH_PKILL_LOG)
    check("回退调用 pkill -TERM -t pts/1",
          "pkill -TERM -t pts/1" in pkill1, str(pkill1))
    check("回退前先尝试了 loginctl list-sessions 且未 terminate",
          any(l.startswith("loginctl list-sessions") for l in _ssh_term_calls(SSH_LOGINCTL_LOG))
          and not any("terminate-session" in l for l in _ssh_term_calls(SSH_LOGINCTL_LOG)),
          str(_ssh_term_calls(SSH_LOGINCTL_LOG)))
    after1 = api("GET", "/api/ssh/sessions", label="ssh-sessions-after-pts1")
    ttys1 = [s.get("tty") for s in (after1.get("sessions") or [])]
    check("踢出后 GET /api/ssh/sessions 只剩 pts/2", ttys1 == ["pts/2"], str(ttys1))

    # 运行记录与审计：有 ssh_session_terminate，参数只有 tty，不含密码。
    term_runs = api("GET", "/runs?playbook_id=ssh_session_terminate&limit=20",
                    label="ssh-term-runs")
    term_items = term_runs.get("items") or []
    ok_items = [r for r in term_items if r.get("status") == "ok"]
    check("运行记录有 ssh_session_terminate 两条成功（loginctl / pkill）",
          len(ok_items) == 2,
          str([(r.get("status"), r.get("params")) for r in term_items[:6]])[:160])
    check("成功运行记录参数只有 tty",
          all(set((r.get("params") or {}).keys()) == {"tty"} for r in ok_items),
          str([r.get("params") for r in ok_items])[:120])
    check("运行记录不含当前密码", PASS not in json.dumps(term_runs, ensure_ascii=False))

    audit_items = api("GET", "/audit?limit=100", label="ssh-term-audit").get("items") or []
    term_details = [a.get("detail") or "" for a in audit_items
                    if a.get("action") == "playbook_run"
                    and "ssh_session_terminate" in (a.get("detail") or "")]
    check("审计有 ssh_session_terminate 的真实执行（tty=pts/0）",
          any("dry=false" in d and "tty=pts/0" in d for d in term_details),
          str(term_details[:4])[:160])
    check("审计不含当前密码",
          all(PASS not in d for d in term_details), str(term_details[:2])[:160])
    check("终止命令全部由假二进制接收（宿主未执行真实 loginctl/pkill）",
          "loginctl terminate-session 2" in loginctl0
          and "pkill -TERM -t pts/1" in pkill1
          and ssh(f"test -x {FAKEBIN}/loginctl && test -x {FAKEBIN}/pkill && echo y")[1].strip() == "y")

    # ---- 2c. SSH 登录事件（只读，假 journalctl） ----
    logins = api("GET", "/api/ssh/logins", label="ssh-logins")
    ev = logins.get("events") or []
    check("SSH 登录事件接口可用", logins.get("available") is True, str(logins.get("note")))
    check("SSH 登录事件解析成功/失败两条", len(ev) == 2, str(len(ev)))
    check("SSH 登录事件字段正确",
          ev and ev[0].get("kind") == "failed" and ev[0].get("user") == "admin"
          and ev[0].get("ip") == "203.0.113.9"
          and ev[1].get("kind") == "success" and ev[1].get("user") == "root"
          and ev[1].get("method") == "publickey",
          str(ev)[:240])
    check("journalctl 用 argv 本地 unit",
          "journalctl -u ssh.service -u sshd.service" in ssh(f"cat {SSH_LOGIN_LOG} 2>/dev/null")[1],
          ssh(f"cat {SSH_LOGIN_LOG} 2>/dev/null")[1][:80])

    # ---- 3. fail2ban（只读 + 封禁/解封剧本的 argv） ----
    _clear(FW_LOG)
    f2b = api("GET", "/api/fail2ban", label="fail2ban")
    check("fail2ban installed=true", f2b.get("installed") is True, str(f2b.get("installed")))
    check("fail2ban running=true", f2b.get("running") is True, str(f2b.get("running")))
    banned = f2b.get("banned") or {}
    check("zaobot-sshd 封禁列表解析正确", banned.get("sshd") == ["198.51.100.7"],
          str(banned.get("sshd")))
    check("zaobot-waf 封禁列表解析正确", banned.get("waf") == ["203.0.113.9"],
          str(banned.get("waf")))
    jails = f2b.get("jails") if isinstance(f2b.get("jails"), dict) else {}
    check("jails 形状含 sshd / waf", {"sshd", "waf"} <= set(jails), str(sorted(jails)))
    if jails.get("sshd") is None or jails.get("waf") is None:
        print("  NOTE  jail 具体状态未验证：FRF 的 /etc/fail2ban/jail.d 为空，"
              "写它违反红线 2（接口仍返回两套 jail 的契约形状）")
    else:
        check("两套 jail 都有启用状态",
              isinstance(jails.get("sshd"), dict) and isinstance(jails.get("waf"), dict))
    f2b_calls = _fw_calls()
    check("只读接口没有 reload / set 调用",
          not any(l.startswith(("fail2ban-client reload", "fail2ban-client set ")) for l in f2b_calls),
          str(f2b_calls))

    # C1-04：jail 运行时字段（假 get 逐字复现 fail2ban 1.1.1 的 beautifier 装饰）。
    # 字段来自 GET /api/fail2ban；jail 文件不存在时接口返回 null，后端不会调用
    # get。冒烟不写宿主 /etc/fail2ban，因此没有文件时只打一条 NOTE、不判失败；
    # 在已启用 zaobot-sshd/zaobot-waf 的机器上，下面 8 条强制执行。
    jails_present = ssh(
        "test -f /etc/fail2ban/jail.d/00-zaobot-sshd.local && "
        "test -f /etc/fail2ban/jail.d/00-zaobot-waf.local")[0] == 0
    if jails_present:
        sshd_jail = jails.get("sshd") if isinstance(jails.get("sshd"), dict) else {}
        waf_jail = jails.get("waf") if isinstance(jails.get("waf"), dict) else {}
        expected_match = ("_SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service "
                          "+ _COMM=sshd + _COMM=sshd-session")
        check("sshd effective_journalmatch 剥掉表头并以 + 连接",
              sshd_jail.get("effective_journalmatch") == expected_match,
              repr(sshd_jail.get("effective_journalmatch")))
        check("sshd 无文件后端：哨兵识别为 None",
              isinstance(jails.get("sshd"), dict) and sshd_jail.get("effective_logpath") is None,
              repr(sshd_jail.get("effective_logpath")))
        check("sshd healthy=true 且 health_detail 为空",
              sshd_jail.get("healthy") is True and sshd_jail.get("health_detail") == "",
              f"{sshd_jail.get('healthy')!r} {sshd_jail.get('health_detail')!r}")
        check("waf effective_logpath 剥掉表头与 |- 标记",
              waf_jail.get("effective_logpath") == "/var/lib/zaobot/waf/block.log",
              repr(waf_jail.get("effective_logpath")))
        check("waf effective_journalmatch 为 None",
              isinstance(jails.get("waf"), dict) and waf_jail.get("effective_journalmatch") is None,
              repr(waf_jail.get("effective_journalmatch")))
        check("waf healthy=true",
              waf_jail.get("healthy") is True,
              f"{waf_jail.get('healthy')!r} {waf_jail.get('health_detail')!r}")
        check("sshd total_failed / currently_banned 为整数 0",
              isinstance(sshd_jail.get("total_failed"), int)
              and sshd_jail.get("total_failed") == 0
              and isinstance(sshd_jail.get("currently_banned"), int)
              and sshd_jail.get("currently_banned") == 0,
              f"{sshd_jail.get('total_failed')!r}/{sshd_jail.get('currently_banned')!r}")
        check("只读 GET 调用了 get 且没有 reload / set / -t",
              any(l.startswith("fail2ban-client get ") for l in f2b_calls)
              and not any(l.startswith(("fail2ban-client reload", "fail2ban-client set ",
                                        "fail2ban-client -t")) for l in f2b_calls),
              str(f2b_calls))
    else:
        print("  NOTE  运行时字段未验证：/etc/fail2ban/jail.d 下没有面板 jail 文件"
              "（第三方 fail2ban，冒烟不写宿主）；在已启用 zaobot-sshd/zaobot-waf 的"
              "机器上这些断言会强制执行")

    _clear(FW_LOG)
    unban = api("POST", "/playbooks/fail2ban_unban/run", {
        "params": {"jail": "waf", "ip": "203.0.113.9"}, "dry_run": False,
        "password": PASS,
    })
    check("fail2ban_unban 成功", (unban.get("run") or {}).get("status") == "ok",
          str((unban.get("run") or {}).get("status")))
    check("假 client 收到 unbanip argv",
          any("fail2ban-client set zaobot-waf unbanip 203.0.113.9" in l for l in _fw_calls()),
          str(_fw_calls()))
    _clear(FW_LOG)
    ban = api("POST", "/playbooks/fail2ban_ban/run", {
        "params": {"jail": "sshd", "ip": "198.51.100.77"}, "dry_run": False,
        "password": PASS,
    })
    check("fail2ban_ban 成功", (ban.get("run") or {}).get("status") == "ok",
          str((ban.get("run") or {}).get("status")))
    check("假 client 收到 banip argv",
          any("fail2ban-client set zaobot-sshd banip 198.51.100.77" in l for l in _fw_calls()),
          str(_fw_calls()))

    # ---- 4. WAF ----
    ssh(f"mkdir -p {DIR}/waf {DIR}/nginx/logs")
    waf_settings = {
        "enabled": True,
        "rate": {"enabled": True, "rps": 5, "burst": 10, "conn": 20},
        "allow_methods": ["GET", "POST", "HEAD"],
        "block_empty_ua": True,
        "blocked_uas": [],
        "sensitive_paths": ["/server-status", "/server-info"],
        "blocked_exts": [".bak", ".sql", ".tar.gz", ".tgz", ".old", ".swp",
                         ".orig", ".save"],
        "rules": [{"id": "sqli", "enabled": True}, {"id": "xss", "enabled": True}],
        "custom_rules": [{"id": "smoke-block", "name": "冒烟规则", "target": "args",
                          "pattern": "smokeblock=1", "enabled": True}],
        "ip_whitelist": [],
        "ip_blacklist": ["203.0.113.50"],
        "http": {"body_timeout": 30, "header_timeout": 30,
                 "max_body_bytes": 10485760},
    }
    pre_waf = api("GET", "/api/waf", label="waf-before")
    check("WAF 页纳管状态为 true", pre_waf.get("nginx_adopted") is True,
          f"adopted={pre_waf.get('nginx_adopted')} include={pre_waf.get('include_present')}")
    code, putv = api_http("PUT", "/api/waf/settings", waf_settings, label="waf-settings")
    preview = putv.get("preview") or {}
    check("WAF 设置保存成功", code == 200, str(code))
    check("预览含 CC 限流",
          "rate=5r/s" in (preview.get("http") or "")
          and "burst=10" in (preview.get("server") or ""))
    check("预览含 sqli / xss / 自定义规则",
          "map $args" in (preview.get("http") or "")
          and "smokeblock=1" in (preview.get("http") or ""))
    check("预览含黑名单", "deny 203.0.113.50;" in (preview.get("ip_lists") or ""))
    check("PUT 只存不应用",
          ssh(f"test -f {DIR}/waf/http.conf && echo y || echo n")[1].strip() == "n")

    waf_exempt = copy.deepcopy(waf_settings)
    waf_exempt["exempt_uris"] = [
        {"host": "smoke.example", "path": "/smoke-exempt/", "match_kind": "prefix"}
    ]
    code_e, put_e = api_http("PUT", "/api/waf/settings", waf_exempt, label="waf-exempt")
    prev_e = put_e.get("preview") or {}
    check("WAF 豁免保存成功", code_e == 200, str(code_e))
    check("豁免进入预览的 $waf_exempt map",
          'map "$host$uri" $waf_exempt {' in (prev_e.get("http") or "")
          and r"~^smoke\.example/smoke\-exempt/ 1;" in (prev_e.get("http") or ""),
          (prev_e.get("http") or "")[:200])
    check("豁免时 server 改用 block 变量",
          "$waf_method_block" in (prev_e.get("server") or "")
          and "$waf_method_hit" not in (prev_e.get("server") or ""),
          (prev_e.get("server") or "")[:200])
    check("状态回读含豁免条目",
          ((put_e.get("settings") or {}).get("exempt_uris") or [{}])[0].get("path")
          == "/smoke-exempt/",
          str((put_e.get("settings") or {}).get("exempt_uris"))[:120])

    # 还原：后续既有断言（如 server.conf 含 if ($waf_args_hit)）依赖无豁免的输出
    code_r, put_r = api_http("PUT", "/api/waf/settings", waf_settings, label="waf-exempt-reset")
    check("豁免还原后预览不再出现 $waf_exempt",
          code_r == 200 and "$waf_exempt" not in ((put_r.get("preview") or {}).get("http") or ""),
          str(code_r))

    bad_waf = copy.deepcopy(waf_settings)
    bad_waf["rate"]["rps"] = 0
    bad_code, bad_body = api_http("PUT", "/api/waf/settings", bad_waf, label="error-400")
    check("rps=0 返回 400 且说明原因",
          bad_code == 400 and "rps" in (bad_body.get("error") or ""),
          str(bad_body.get("error"))[:60])

    _clear(SEC_SYSTEMCTL_LOG, NGINX_LOG)
    ssh(f": > {SEC_SYSTEMCTL_ALLOW}")
    applied = api("POST", "/api/waf/apply", {"password": PASS}, label="waf-apply")
    wr = applied.get("run") or {}
    ids = [s.get("id") for s in (wr.get("report") or [])]
    check("waf_apply 成功", wr.get("status") == "ok", str(wr.get("status")))
    check("waf_apply 七步齐全",
          ids == ["ensure_dir", "write_http", "write_server", "write_ip",
                  "hook", "test", "reload"], ",".join(map(str, ids)))

    counts = {}
    for name in ("http.conf", "server.conf", "ip-lists.conf"):
        counts[name] = ssh(f"wc -l < {DIR}/waf/{name} 2>/dev/null")[1].strip()
    print(f"  WAF 生成文件行数：http.conf {counts['http.conf']} / "
          f"server.conf {counts['server.conf']} / ip-lists.conf {counts['ip-lists.conf']}")
    check("三份 WAF 文件都已落盘",
          all(c.isdigit() and int(c) > 0 for c in counts.values()), str(counts))
    check("http.conf 含限流与规则",
          "limit_req_zone" in ssh(f"cat {DIR}/waf/http.conf")[1]
          and "smokeblock=1" in ssh(f"cat {DIR}/waf/http.conf")[1])
    check("server.conf 含拦截与日志",
          "if ($waf_args_hit)" in ssh(f"cat {DIR}/waf/server.conf")[1]
          and f'access_log "{DIR}/waf/block.log"' in ssh(f"cat {DIR}/waf/server.conf")[1])
    check("ip-lists.conf 含黑名单",
          "deny 203.0.113.50;" in ssh(f"cat {DIR}/waf/ip-lists.conf")[1])
    conf = ssh(f"cat {NGX}/conf.d/00-zaobot.conf")[1]
    check("00-zaobot.conf 多出 waf/http.conf include",
          f"include {DIR}/waf/http.conf;" in conf, conf.strip().splitlines()[-1][:70])
    check("假 nginx 收到 -t", "-t" in ssh(f"cat {NGINX_LOG}")[1].split())
    sec = _sec_calls()
    check("假 systemctl 收到 reload nginx",
          "reload nginx" in sec and "is-active nginx" in sec, " / ".join(sec))

    waf = api("GET", "/api/waf", label="waf-status")
    check("WAF 状态保留刚才的设置且已纳管",
          waf.get("nginx_adopted") is True
          and ((waf.get("settings") or {}).get("rate") or {}).get("rps") == 5,
          f"adopted={waf.get('nginx_adopted')} rate={(waf.get('settings') or {}).get('rate')}")
    # 回归（S-04b）：include 行是单层 {data_dir}/waf/http.conf，
    # 应用成功后接口的 applied / include_present 都应为 true。
    check("WAF 状态 applied/include_present 为 true",
          waf.get("applied") is True and waf.get("include_present") is True,
          f"applied={waf.get('applied')} include={waf.get('include_present')}")
    print("  NOTE  回归：WAF include 路径为单层 {data_dir}/waf/http.conf")

    # block.log 样例：两行，同 IP 不同规则；日期用远端今天
    now = ssh("date -u +%Y-%m-%dT%H:%M:%SZ")[1].strip()
    put(f"{DIR}/waf/block.log",
        f'{now}\t203.0.113.9\texample.com\t"GET /?a=1 HTTP/1.1"\t403\tua\t"smoke-ua"\n'
        f'{now}\t203.0.113.9\texample.com\t"GET /?x=1 HTTP/1.1"\t403\tsignature\t"smoke-ua"\n')
    wlog = api("GET", "/api/waf/logs?lines=10", label="waf-logs")
    check("WAF 日志解析出 2 条", len(wlog.get("items") or []) == 2,
          str(len(wlog.get("items") or [])))
    wlog_ua = api("GET", "/api/waf/logs?rule=ua")
    check("WAF 日志按规则过滤",
          [x.get("rule") for x in (wlog_ua.get("items") or [])] == ["ua"],
          str(wlog_ua.get("items")))
    wstats = api("GET", "/api/waf/stats", label="waf-stats")
    check("WAF 统计 today/total 正确",
          wstats.get("today") == 2 and wstats.get("total") == 2, str(wstats)[:80])
    check("WAF 统计 by_rule / top_ips 正确",
          ["signature", 1] in [list(x) for x in (wstats.get("by_rule") or [])]
          and wstats.get("top_ips") == [["203.0.113.9", 2]],
          f"{wstats.get('by_rule')} / {wstats.get('top_ips')}")
    tp = wstats.get("top_paths") or []
    check("WAF Top 路径按 站点+路径+规则 聚合",
          any(p.get("host") == "example.com" and p.get("path") == "/"
              and p.get("rule") == "signature" and p.get("count") == 1 for p in tp),
          str(tp)[:200])
    check("WAF Top 路径不含查询串",
          all("?" not in str(p.get("path") or "") for p in tp), str(tp)[:200])

    _clear(FW_LOG)
    wban = api("POST", "/api/waf/ban", {"ip": "203.0.113.123", "password": PASS}, label="waf-ban")
    check("WAF 一键封禁成功",
          (wban.get("run") or {}).get("status") == "ok"
          and (wban.get("run") or {}).get("playbook_id") == "fail2ban_ban",
          str(wban.get("run") or {})[:70])
    check("假 client 收到 set zaobot-waf banip",
          any("fail2ban-client set zaobot-waf banip 203.0.113.123" in l for l in _fw_calls()),
          str(_fw_calls()))

    _clear(SEC_SYSTEMCTL_LOG, NGINX_LOG)
    dis = api("POST", "/api/waf/disable", {"password": PASS}, label="waf-disable")
    dr2 = dis.get("run") or {}
    d_ids = [s.get("id") for s in (dr2.get("report") or [])]
    check("waf_disable 成功", dr2.get("status") == "ok", str(dr2.get("status")))
    check("waf_disable 五步齐全",
          d_ids == ["ensure_dir", "write_http", "write_server", "test", "reload"],
          ",".join(map(str, d_ids)))
    http_off = ssh(f"cat {DIR}/waf/http.conf")[1]
    server_off = ssh(f"cat {DIR}/waf/server.conf")[1]
    check("关闭后 http.conf 变中性",
          "WAF 已关闭" in http_off and "limit_req_zone" not in http_off)
    check("关闭后 server.conf 不再拦截",
          "WAF 已关闭" in server_off and "return 403" not in server_off)
    check("关闭后 IP 名单保留",
          "deny 203.0.113.50;" in ssh(f"cat {DIR}/waf/ip-lists.conf")[1])
    check("关闭后 include 行保留（文件中性、行为关闭）",
          f"include {DIR}/waf/http.conf;" in ssh(f"cat {NGX}/conf.d/00-zaobot.conf")[1])
    check("关闭再次 reload nginx",
          "reload nginx" in _sec_calls() and "-t" in ssh(f"cat {NGINX_LOG}")[1].split())
    ssh(f"rm -f {SEC_SYSTEMCTL_ALLOW}")

    # ---- 5. 日志 ----
    put(f"{NGX_SITE}/sites-available/smoke.example.conf",
        "server {\n    listen 18080;\n    server_name smoke.example;\n}\n")
    log_path = f"{DIR}/nginx/logs/smoke.example.access.log"
    put(log_path,
        '10.1.1.1 - - [20/Nov/2026] "GET /one HTTP/1.1" 200 123\n'
        '10.1.1.2 - - [20/Nov/2026] "GET /two HTTP/1.1" 500 456\n'
        '10.1.1.3 - - [20/Nov/2026] "GET /three HTTP/1.1" 200 789\n')

    src = api("GET", "/api/logs/sources", label="logs-sources")
    src_ids = [i.get("id") for i in (src.get("items") or [])]
    check("日志来源含审计 / journal / WAF / 站点",
          {"zaobot-audit", "journal-zaobot", "journal-nginx", "journal-ssh",
           "journal-fail2ban", "waf-block", "nginx-access:smoke.example"} <= set(src_ids),
          ",".join(map(str, src_ids)))
    waf_src = next((i for i in (src.get("items") or []) if i.get("id") == "waf-block"), {})
    check("WAF 日志来源可用", waf_src.get("available") is True, str(waf_src))

    _, tail = _api_query("/api/logs/tail?source=nginx-access:smoke.example&lines=3")
    check("tail 返回 3 行", len(tail.get("lines") or []) == 3
          and tail.get("available") is True, str(tail.get("lines")))
    _, filtered = _api_query(
        "/api/logs/tail?source=nginx-access:smoke.example&filter=500")
    check("tail 过滤命中", (filtered.get("lines") or [])
          and all("500" in l for l in filtered.get("lines") or []),
          str(filtered.get("lines")))

    ssh(f"for i in $(seq 1 2100); do echo \"line-$i\" >> {log_path}; done")
    _, clamped = _api_query(
        "/api/logs/tail?source=nginx-access:smoke.example&lines=99999")
    check("lines 超界被夹到 2000",
          len(clamped.get("lines") or []) == 2000
          and clamped.get("lines", [""])[-1] == "line-2100"
          and clamped.get("truncated") is True,
          f"{len(clamped.get('lines') or [])} 行")

    bad_src_code, bad_src = _api_query(
        "/api/logs/tail?source=..%2F..%2Fetc%2Fpasswd")
    check("非白名单 source 返回 400",
          bad_src_code == 400 and bool(bad_src.get("error")), str(bad_src)[:60])

    ssh(f"curl -s -D {DIR}/dl.hdr -o {DIR}/dl.body -b {DIR}/c.txt "
        f"'http://127.0.0.1:{PORT}/api/logs/download?source=nginx-access:smoke.example'")
    hdr = ssh(f"cat {DIR}/dl.hdr")[1].lower()
    body = ssh(f"cat {DIR}/dl.body")[1]
    check("下载返回 text/plain", "content-type: text/plain" in hdr,
          hdr.splitlines()[1] if len(hdr.splitlines()) > 1 else hdr[:60])
    check("下载内容是站点日志", "line-2100" in body, f"{len(body)} 字节")

    # ---- 收尾：撤假二进制与 listener，宿主 nginx 前后一致 ----
    ssh(f"pkill -f '[p]anel-smoke/listener.py' 2>/dev/null; "
        f"rm -f {FAKEBIN}/ufw {FAKEBIN}/firewall-cmd {FAKEBIN}/sshd "
        f"{FAKEBIN}/who {FAKEBIN}/loginctl {FAKEBIN}/pkill {FAKEBIN}/journalctl "
        f"{FAKEBIN}/fail2ban-client "
        f"{FAKEBIN}/systemctl {FAKEBIN}/systemd-run {FW_UFW_STATE} "
        f"{SEC_SYSTEMCTL_ALLOW} {SSH_WHO_LOG} {SSH_LOGIN_LOG} "
        f"{SSH_TERM_STATE} {SSH_LOGINCTL_LOG} {SSH_PKILL_LOG}; echo ok")
    check("本段假二进制已撤走",
          ssh(f"ls {FAKEBIN}/ufw {FAKEBIN}/firewall-cmd {FAKEBIN}/sshd "
              f"{FAKEBIN}/who {FAKEBIN}/loginctl {FAKEBIN}/pkill {FAKEBIN}/journalctl "
              f"{FAKEBIN}/fail2ban-client "
              f"{FAKEBIN}/systemctl {FAKEBIN}/systemd-run 2>/dev/null | wc -l")[1].strip() == "0")
    # pkill 只发信号；进程优雅退出前端口可能还开着。轮询到真正没人监听再断言，
    # 超时照常红，并把 ss -ltnp 里 2222 那一行放进失败信息。
    closed, listener_line = _wait_port_closed(SEC_SSH_PORT)
    check("2222 listener 已关闭", closed, listener_line)

    host_after = host_nginx_snapshot()
    check("本节前后宿主 nginx 快照一致", host_before == host_after,
          f"{len(host_before)} 行")


# ---------------------------------------------------------------------------
# 第 19 段：容器链路（真实 Docker）
#
# 红线：FRF 上跑着别人的十几个容器。本段只认 `zaobot-smoke-` 前缀——容器名、
# compose 项目名、网络名全部由本段生成并带该前缀，删除时按完整名字逐个
# `docker rm -f`，绝不使用 prune / --all / `-a` 这类批量参数。镜像只碰
# `alpine:3.20`，且只在「本段开始前不存在」时于收尾删除。
#
# 为什么用 `docker run` 直接建容器而不经面板：面板没有「创建容器」的写接口
# （ADR-015：启停删只走内置剧本，而剧本按设计只能操作已有容器）。这一段要
# 验的是面板对「外部已经存在的容器」的观测与启停，所以由脚本造出被测对象，
# 再让面板去操作它——这也正是真实用户在宿主机上手动 `docker run` 后的形态。
# ---------------------------------------------------------------------------

CONTAINER_PREFIX = "zaobot-smoke-"


def _docker_names() -> list[str]:
    """`docker ps -a` 的全部容器名（只读列表，含已停止）。"""
    _, out, _ = ssh("docker ps -a --format '{{.Names}}'")
    return [n.strip() for n in out.splitlines() if n.strip()]


def _docker_state(name: str) -> str:
    _, out, _ = ssh("docker inspect -f '{{.State.Status}}' " + name + " 2>/dev/null")
    return out.strip()


def _docker_image_present(ref: str) -> bool:
    code, _, _ = ssh("docker image inspect " + ref + " >/dev/null 2>&1")
    return code == 0


def _compose_containers(project: str) -> list[str]:
    """按 label 找本项目的容器；不按名字猜，避免误伤同名前缀的其它对象。"""
    _, out, _ = ssh(
        "docker ps -a --filter label=com.docker.compose.project=" + project
        + " --format '{{.Names}}'")
    return [n.strip() for n in out.splitlines() if n.strip()]


def _compose_networks(project: str) -> list[str]:
    _, out, _ = ssh(
        "docker network ls --filter label=com.docker.compose.project=" + project
        + " --format '{{.Name}}'")
    return [n.strip() for n in out.splitlines() if n.strip()]


def _run_playbook(pid: str, params: dict, dry_run: bool = False,
                  timeout: int = 180, password: str | None = PASS) -> dict:
    """执行内置剧本并返回 `run`。RunReq 的 params 是 String→String，布尔要转字符串。

    C2b 起危险剧本真实执行需要当前密码：默认带上 `PASS`（非危险剧本与预演会忽略）。
    负向用例传 `password=None` 明确不带。
    """
    raw = {k: ("true" if v is True else "false" if v is False else str(v))
           for k, v in params.items()}
    body = {"params": raw, "dry_run": dry_run}
    if password is not None:
        body["password"] = password
    code, obj = api_http("POST", f"/playbooks/{pid}/run", body, timeout=timeout)
    if code != 200:
        print(f"  NOTE  {pid} 返回 HTTP {code}：{str(obj)[:120]}")
    return obj.get("run") or {}


def _step_of(run: dict, sid: str) -> dict:
    return next((s for s in (run.get("report") or []) if s.get("id") == sid), {})


def _http_code(method: str, path: str) -> int:
    """只看状态码，不解析响应体。

    `api_http` 用 `-w '\\n%{http_code}'` 取码，但空响应体时输出的前导换行会被
    `strip()` 吃掉，剩下的纯数字会被 `json.loads` 当成整数。405/404 这种
    无响应体的探针走这里，绕开那个解析分支（不改通用辅助函数的行为）。
    """
    _, out, _ = ssh(
        f"curl -s -o /dev/null -w '%{{http_code}}' -b {DIR}/c.txt "
        f"-X {method} http://127.0.0.1:{PORT}/api{path}")
    try:
        return int(out.strip() or "0")
    except ValueError:
        return 0


# C36-03：容器终端的真实 WS 闭环。远端有 python3 + websockets 就做
# 「握手 → ready → 一次 echo」；没有则脚本以退出码 3 返回 no_client，
# 调用方退回 curl 只验 HTTP 升级头，绝不伪造 ready/echo。
WS_TERM_CLIENT = r'''#!/usr/bin/env python3
"""容器终端一次性客户端：握手 → ready → 一次 echo（C36-03 冒烟专用）。"""

import json
import sys
import time

try:
    from websockets.sync.client import connect
except ImportError:
    print(json.dumps({"ok": False, "no_client": True}))
    sys.exit(3)


def cookie_token(path):
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.rstrip("\n")
            if line.startswith("#HttpOnly_"):
                line = line[len("#HttpOnly_"):]
            elif not line or line.startswith("#"):
                continue
            parts = line.split("\t")
            if len(parts) >= 7 and parts[5] == "zaobot_sid":
                return parts[6]
    return ""


def main():
    port, container, jar = sys.argv[1], sys.argv[2], sys.argv[3]
    token = cookie_token(jar)
    result = {"ok": False}
    if not token:
        result["error"] = "cookie jar 里没有 zaobot_sid"
        print(json.dumps(result))
        return 1
    uri = ("ws://127.0.0.1:%s/api/terminal/ws?container=%s&cols=80&rows=24"
           % (port, container))
    headers = {
        "Cookie": "zaobot_sid=" + token,
        "Origin": "http://127.0.0.1:" + port,
    }
    try:
        with connect(uri, additional_headers=headers, open_timeout=10,
                     close_timeout=5) as ws:
            ready = json.loads(ws.recv(timeout=10))
            result["ready"] = ready
            if ready.get("type") != "ready" or ready.get("target") != "container":
                result["error"] = "ready 帧不是容器终端"
                print(json.dumps(result))
                return 1
            ws.send(b"printf 'ZAOBOT_SMOKE_TERM_%s\\n' \"$((6*7))\"\n")
            deadline = time.time() + 10
            buf = b""
            while time.time() < deadline:
                try:
                    msg = ws.recv(timeout=max(0.1, deadline - time.time()))
                except TimeoutError:
                    break
                if isinstance(msg, bytes):
                    buf += msg
                else:
                    try:
                        frame = json.loads(msg)
                    except ValueError:
                        frame = {}
                    if frame.get("type") == "error":
                        result["error"] = frame.get("message") or "服务端 error"
                        print(json.dumps(result))
                        return 1
                if b"ZAOBOT_SMOKE_TERM_42" in buf:
                    break
            result["output"] = buf.decode("utf-8", "replace")
            result["ok"] = "ZAOBOT_SMOKE_TERM_42" in result["output"]
            if not result["ok"]:
                result["error"] = "没有收到命令输出"
            print(json.dumps(result))
            return 0 if result["ok"] else 1
    except Exception as err:  # 连接/协议错误都交给冒烟断言，不在这里吞掉
        result["error"] = "%s: %s" % (type(err).__name__, err)
        print(json.dumps(result))
        return 1


if __name__ == "__main__":
    sys.exit(main())
'''


def _ws_probe(path: str, origin: str | None, auth: bool = True,
              upgrade: bool = True, hold: int = 2) -> tuple[int, str]:
    """对终端 WS 端点发一次 curl 探针，返回 (HTTP 状态码, 响应体)。

    101 时连接会被服务端升级并保持，curl 只能靠 `-m` 超时退出：状态码优先
    读 `-w`，读不到再从 `-D` 响应头首行兜底。400/401/403 会立即返回 JSON。
    """
    jar = f"-b {DIR}/c.txt" if auth else ""
    hdr = f" -H 'Origin: {origin}'" if origin is not None else ""
    if upgrade:
        hdr += (" -H 'Connection: Upgrade' -H 'Upgrade: websocket'"
                " -H 'Sec-WebSocket-Version: 13'"
                " -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ=='")
    ssh(f"rm -f {DIR}/ws.hdr {DIR}/ws.body")
    _, out, _ = ssh(
        f"curl -s --http1.1 -m {hold} {jar}{hdr} "
        f"-D {DIR}/ws.hdr -o {DIR}/ws.body -w '%{{http_code}}' "
        f"'http://127.0.0.1:{PORT}{path}'")
    status = 0
    text = out.strip()
    if text.isdigit():
        status = int(text)
    if not status:
        first = ssh(f"head -1 {DIR}/ws.hdr 2>/dev/null")[1].strip()
        m = re.search(r"\s(\d{3})\s", first)
        if m:
            status = int(m.group(1))
    body = ssh(f"cat {DIR}/ws.body 2>/dev/null")[1].strip()
    return status, body


def _section_containers() -> None:
    """19：容器只读接口 → 真实生命周期 → 安全性 → Compose → 预演安全 → 清理。

    被测对象由脚本用 `docker run` 自己造（见上方注释）。所有名字带随机后缀，
    清理在 finally 里逐名执行，因此这一段中途抛异常或被 Ctrl-C 也会清掉自己
    的容器；`--cleanup` 里同样的前缀清扫是进程被强杀后的兜底。
    """
    section(19, "容器链路（真实 Docker，只碰 zaobot-smoke- 前缀）")
    suffix = os.urandom(3).hex()
    cname = f"{CONTAINER_PREFIX}{suffix}-direct"
    project = f"{CONTAINER_PREFIX}{suffix}"
    ccname = f"{project}-1"
    compose_dir = f"{DIR}/compose/{project}"
    compose_file = f"{compose_dir}/compose.yaml"
    ext_project = f"{project}-ext"
    ext_dir = f"/tmp/zaobot-smoke-ext-{suffix}"
    ext_file = f"{ext_dir}/compose.yaml"
    ext_container = f"{ext_project}-1"
    stoprm_name = f"{CONTAINER_PREFIX}{suffix}-stoprm"
    # C36-03：容器终端只用本段自己的容器与名字；客户端脚本随本段收尾删除。
    term_missing = f"{CONTAINER_PREFIX}{suffix}-term-missing"
    ws_client = f"{DIR}/ws-term-client.py"
    # 快速部署（compose + env）：独立项目名，清理与 base 项目互不影响。
    env_project = f"{project}-env"
    env_dir = f"{DIR}/compose/{env_project}"
    env_file = f"{env_dir}/.env"
    env_container = f"{env_project}-1"
    env_sentinel = f"ZAOBOT_SMOKE_ENV_SECRET_{suffix}"
    # C2c：on-disk 复检。恶意 compose 由脚本直接写到盘上（模拟文件页），
    # 再调用 up / pull / app_start；必须失败且不产生任何 docker 副作用。
    evil_project = f"{project}-evildisk"
    evil_dir = f"{DIR}/compose/{evil_project}"
    evil_file = f"{evil_dir}/compose.yaml"
    evil_sentinel = f"ZAOBOT_SMOKE_ONDISK_SECRET_{suffix}"
    app_evil_instance = f"{project}-appevil"
    app_evil_dir = f"{DIR}/apps/{app_evil_instance}"
    app_evil_file = f"{app_evil_dir}/compose.yaml"

    # 基线必须在本段动任何东西之前取。其它容器用「非前缀」过滤，zaobot-smoke-cx
    # 是第 9 段留下的同一个冒烟自己的容器，不算「别人的」。
    others_before = [n for n in _docker_names() if not n.startswith(CONTAINER_PREFIX)]
    smoke_before = [n for n in _docker_names() if n.startswith(CONTAINER_PREFIX)]
    alpine_before = _docker_image_present("alpine:3.20")
    print(f"  NOTE  基线：其它容器 {len(others_before)} 个，zaobot-smoke 容器 "
          f"{len(smoke_before)} 个；alpine:3.20 "
          f"{'已有（收尾不删）' if alpine_before else '不存在（收尾回收）'}")

    compose_yaml = (
        "services:\n"
        "  web:\n"
        "    image: alpine:3.20\n"
        f"    container_name: {ccname}\n"
        '    command: ["sh", "-c", "echo zaobot-smoke-compose-ready; sleep 600"]\n'
    )

    try:
        # ---- 0. 镜像：只在缺失时拉；是否删除由基线决定 ----
        if not alpine_before:
            code, out, err = ssh("docker pull alpine:3.20", timeout=180)
            present = False
            for _ in range(10):
                if _docker_image_present("alpine:3.20"):
                    present = True
                    break
                time.sleep(0.2)
            tail = (out or err).strip().splitlines()
            check("拉取 alpine:3.20", code == 0 and present,
                  f"rc={code} present={present} "
                  + (tail[-1] if tail else ""))

        # ---- 1. 状态与只读 ----
        st = api("GET", "/containers/status")
        check("status.installed=true", st.get("installed") is True, str(st.get("version")))
        check("status.daemon=true", st.get("daemon") is True, str(st.get("reason")))

        code, out, err = ssh(
            f"docker run -d --name {cname} alpine:3.20 "
            "sh -c 'echo zaobot-smoke-ready; sleep 600'")
        check("直接 docker run 建容器", code == 0 and bool(out.strip()),
              (out or err).strip()[:60])

        running = False
        for _ in range(40):
            if _docker_state(cname) == "running":
                running = True
                break
            time.sleep(0.25)
        check("容器进入 running", running, _docker_state(cname) or "no state")

        listing = api("GET", "/containers")
        names = [x.get("name") for x in (listing.get("items") or [])]
        check("列表按名字找到容器", cname in names, f"{len(names)} 个容器")

        detail = api("GET", f"/containers/{cname}").get("item") or {}
        fields = {"id", "name", "image", "state", "started_at", "restart_count",
                  "exit_code", "health", "mounts", "env_count", "command", "ports"}
        check("详情字段齐全", fields <= set(detail),
              ",".join(sorted(fields - set(detail))))
        check("详情不泄露 env 值",
              "env" not in detail and isinstance(detail.get("env_count"), int),
              f"env_count={detail.get('env_count')}")

        stats = api("GET", f"/containers/{cname}/stats").get("item") or {}
        cpu = stats.get("cpu_percent")
        check("stats 的 CPUPerc 可解析", isinstance(cpu, (int, float)) and cpu >= 0,
              f"cpu_percent={cpu}")

        logs_obj = api("GET", f"/containers/{cname}/logs?tail=20")
        check("日志含 echo 行", "zaobot-smoke-ready" in (logs_obj.get("text") or ""),
              str(logs_obj.get("text"))[:60])

        # ---- 1c. 容器终端（C36-03）：固定 sh + 真实 WS 握手 ----
        # 只碰本段自己造的 cname。真实浏览器不是冒烟的依赖：远端有
        # python3 + websockets 就做「同一 origin/cookie 握手 → ready →
        # 一次 echo」；没有则只用 curl 验升级头与 4xx，并明确打 NOTE，
        # 不伪造 ready/echo（完整 PTY 由 routes_terminal.rs 集成测试覆盖）。
        ws_path = f"/api/terminal/ws?container={cname}&cols=80&rows=24"
        same_origin = f"http://127.0.0.1:{PORT}"
        put(ws_client, WS_TERM_CLIENT)

        no_auth, _ = _ws_probe(ws_path, same_origin, auth=False)
        check("容器终端未登录握手 401", no_auth == 401, f"HTTP {no_auth}")
        bad_origin, _ = _ws_probe(ws_path, "https://evil.example")
        check("容器终端跨源握手 403", bad_origin == 403, f"HTTP {bad_origin}")
        no_origin, _ = _ws_probe(ws_path, None)
        check("容器终端缺少 Origin 403", no_origin == 403, f"HTTP {no_origin}")
        plain_code, _ = _ws_probe(ws_path, same_origin, upgrade=False)
        check("容器终端普通 GET 不是 500（400/426）",
              plain_code in (400, 426), f"HTTP {plain_code}")

        bad_name_code, bad_name_body = _ws_probe(
            "/api/terminal/ws?container=bad%20name", same_origin)
        check("容器终端非法名字 400", bad_name_code == 400,
              f"HTTP {bad_name_code} {bad_name_body[:60]}")
        missing_code, missing_body = _ws_probe(
            f"/api/terminal/ws?container={term_missing}", same_origin)
        # Docker 查不到容器时按 400（有明确 NotFound）或 503（daemon/查询
        # 失败）返回可读错误；500 一律算失败。
        check("容器终端不存在的容器 400/503 且可读",
              missing_code in (400, 503)
              and any(w in missing_body for w in ("不存在", "无法查询", "不可用")),
              f"HTTP {missing_code} {missing_body[:80]}")
        conflict_code, conflict_body = _ws_probe(
            f"/api/terminal/ws?container={cname}&path=/tmp", same_origin)
        check("容器终端 container 与 path 冲突 400",
              conflict_code == 400 and "不能同时使用" in conflict_body,
              f"HTTP {conflict_code} {conflict_body[:80]}")

        ws_rc, ws_out, ws_err = ssh(
            f"python3 {ws_client} {PORT} {cname} {DIR}/c.txt", timeout=30)
        ws_lines = (ws_out or ws_err).strip().splitlines()
        try:
            ws_result = json.loads(ws_lines[-1]) if ws_lines else {}
        except json.JSONDecodeError:
            ws_result = {}
        if ws_rc == 3 or ws_result.get("no_client"):
            print("  NOTE  远端没有 websockets 客户端：真实 ready/echo 由 "
                  "routes_terminal.rs 集成测试覆盖；本节只验 HTTP 升级头。")
            up_code, up_body = _ws_probe(ws_path, same_origin, hold=3)
            check("容器终端 WebSocket 升级 101（curl）", up_code == 101,
                  f"HTTP {up_code} {up_body[:60]}")
        else:
            ready = ws_result.get("ready") or {}
            check("容器终端真实 WS 握手返回容器 ready",
                  ready.get("type") == "ready"
                  and ready.get("target") == "container"
                  and ready.get("container") == cname
                  and ready.get("shell") == "sh",
                  json.dumps(ws_result, ensure_ascii=False)[:160])
            check("容器终端经固定 sh 执行 echo 收到输出",
                  "ZAOBOT_SMOKE_TERM_42" in (ws_result.get("output") or ""),
                  str(ws_result.get("error")
                      or (ws_result.get("output") or "")[-80:]))
        term_audits = [a for a in (api("GET", "/audit?limit=80").get("items") or [])
                       if a.get("action") == "terminal_open"]
        mine_open = [a for a in term_audits
                     if f"container={cname}" in (a.get("detail") or "")]
        check("容器终端打开写入审计（container=…）", bool(mine_open),
              str([a.get("detail") for a in term_audits[-1:]])[:100]
              if term_audits else "无 terminal_open")
        check("容器终端审计不含宿主 cwd",
              all("cwd=" not in (a.get("detail") or "") for a in mine_open),
              str([a.get("detail") for a in mine_open[:1]])[:100])

        for path, label in (("/images", "镜像"), ("/volumes", "卷"),
                            ("/networks", "网络")):
            obj = api("GET", path)
            check(f"{label}列表是数组", isinstance(obj.get("items"), list),
                  f"{len(obj.get('items') or [])} 项")
        check("compose projects 是数组",
              isinstance(api("GET", "/compose/projects").get("items"), list))

        # ---- 1b. 本地镜像：使用关系 + 备注读写（B-03） ----
        image_items = api("GET", "/images").get("items") or []
        alpine_img = next((i for i in image_items
                           if i.get("repository") == "alpine"
                           and i.get("tag") == "3.20"), {})
        check("镜像行含 B-03 字段",
              {"used_by", "used_count", "note", "keep", "cleanable"}
              <= set(alpine_img),
              ",".join(sorted({"used_by", "used_count", "note", "keep",
                               "cleanable"} - set(alpine_img))))
        check("alpine:3.20 被本段容器引用（used_count>0）",
              (alpine_img.get("used_count") or 0) > 0
              and cname in (alpine_img.get("used_by") or []),
              f"used_count={alpine_img.get('used_count')} "
              f"used_by={alpine_img.get('used_by')}")
        check("被引用的镜像不可清理", alpine_img.get("cleanable") is False,
              str(alpine_img.get("cleanable")))

        img_id = alpine_img.get("id") or ""
        note_text = f"冒烟镜像备注 {suffix}"
        put_code, put_body = api_http("PUT", f"/images/{img_id}/note",
                                      {"note": note_text, "keep": True})
        check("镜像备注写入成功", put_code == 200 and put_body.get("ok") is True,
              f"HTTP {put_code} {str(put_body)[:80]}")
        row = next((i for i in (api("GET", "/images").get("items") or [])
                    if i.get("id") == img_id), {})
        check("镜像备注与 keep 读回",
              row.get("note") == note_text and row.get("keep") is True,
              f"note={row.get('note')!r} keep={row.get('keep')}")
        check("keep=true 时即使未引用也不可清理（仍被引用）",
              row.get("cleanable") is False, str(row.get("cleanable")))
        note_audit = [a for a in (api("GET", "/audit?limit=80").get("items") or [])
                      if a.get("action") == "docker_image_note"]
        check("备注写入有审计（只记 id/keep/note_len）",
              any(img_id in (a.get("detail") or "")
                  and "note_len=" in (a.get("detail") or "")
                  and note_text not in (a.get("detail") or "")
                  for a in note_audit),
              str(note_audit[-1].get("detail"))[:100] if note_audit else "无审计")
        api_http("PUT", f"/images/{img_id}/note", {"note": "", "keep": False})
        row = next((i for i in (api("GET", "/images").get("items") or [])
                    if i.get("id") == img_id), {})
        check("清空备注后读回为空", row.get("note") == "" and row.get("keep") is False,
              f"note={row.get('note')!r} keep={row.get('keep')}")

        # ---- 2. 生命周期（内置剧本） ----
        stop = _run_playbook("container_ctl", {"name": cname, "verb": "stop"})
        stop_step = _step_of(stop, "ctl")
        check("container_ctl stop 成功", stop.get("status") == "ok",
              str(stop.get("status")))
        check("stop 后报告 exited", "exited" in (stop_step.get("text") or ""),
              str(stop_step.get("text"))[:60])
        check("API 看到 exited",
              (api("GET", f"/containers/{cname}").get("item") or {}).get("state")
              == "exited")

        # C36-03：停止后的容器必须在握手阶段被 400 拒绝，不能创建 PTY。
        stopped_code, stopped_body = _ws_probe(ws_path, same_origin)
        check("容器终端非运行容器 400 且可读",
              stopped_code == 400 and "不在运行" in stopped_body,
              f"HTTP {stopped_code} {stopped_body[:80]}")

        start = _run_playbook("container_ctl", {"name": cname, "verb": "start"})
        start_step = _step_of(start, "ctl")
        check("container_ctl start 成功", start.get("status") == "ok",
              str(start.get("status")))
        check("start 后报告 running", "running" in (start_step.get("text") or ""),
              str(start_step.get("text"))[:60])

        removed = _run_playbook("container_remove", {"name": cname, "force": True})
        check("container_remove 成功", removed.get("status") == "ok",
              str(_step_of(removed, "remove").get("text"))[:60])
        gone_code, gone_body = api_http("GET", f"/containers/{cname}")
        # 任务书要求 404。Docker 29 的 `docker inspect` 报
        # `Error: no such object: <name>`，而 zaobot-docker 的 NotFound 只匹配
        # `No such container`——于是落进 Command 分支、接口返回 500。产品侧缺口，
        # 这里保持严格断言，失败时把原文打出来（本任务不许改产品代码）。
        check("删除后详情 404", gone_code == 404, str(gone_code))
        if gone_code != 404:
            print(f"  NOTE  docker inspect 的 stderr 未被归入 NotFound；"
                  f"接口返回 {gone_code}：{str(gone_body)[:100]}")
        check("docker ps -a 里没有它", cname not in _docker_names())

        # ---- 2b. 运行中的容器走「停止并删除」（F1） ----
        code, out, err = ssh(
            f"docker run -d --name {stoprm_name} alpine:3.20 sleep 600")
        check("直接 docker run 建停止并删除的容器",
              code == 0 and bool(out.strip()), (out or err).strip()[:60])
        sr_running = False
        for _ in range(40):
            if _docker_state(stoprm_name) == "running":
                sr_running = True
                break
            time.sleep(0.25)
        check("待删除容器 running", sr_running, _docker_state(stoprm_name) or "no state")

        sr = _run_playbook("container_stop_remove", {"name": stoprm_name},
                           timeout=180)
        sr_steps = sr.get("report") or []
        check("container_stop_remove 成功", sr.get("status") == "ok",
              str(sr.get("status")))
        check("container_stop_remove 报告两步",
              [s.get("id") for s in sr_steps] == ["stop", "remove"]
              and all(s.get("status") == "ok" for s in sr_steps),
              ",".join(f"{s.get('id')}={s.get('status')}" for s in sr_steps))
        check("停止并删除后容器消失", stoprm_name not in _docker_names())
        sr_gone_code, _ = api_http("GET", f"/containers/{stoprm_name}")
        check("停止并删除后详情 404", sr_gone_code == 404, str(sr_gone_code))

        missing = f"{CONTAINER_PREFIX}{suffix}-missing"
        bad = _run_playbook("container_ctl", {"name": missing, "verb": "stop"})
        bad_step = (bad.get("report") or [{}])[0]
        err_text = bad_step.get("error") or ""
        check("不存在的容器执行失败", bad.get("status") == "failed",
              str(bad.get("status")))
        check("失败步骤是第一且名字正确",
              bad_step.get("id") == "ctl"
              and bad_step.get("name") == "执行 {{ params.verb }}",
              f"{bad_step.get('id')} / {bad_step.get('name')}")
        # 动作层把 docker 的 stderr 统一本地化为「没有这个容器」；任务书的
        # `No such container` 是原始 stderr 措辞，两种都认，避免产品文案变化
        # 让这条冒烟变成假红。
        check("失败错误指出容器不存在",
              "没有这个容器" in err_text or "no such container" in err_text.lower(),
              err_text[:60])

        # ---- 3. 安全性 ----
        bad_name_code, _ = api_http("GET", "/containers/foo%20bar")
        check("非法容器名 400", bad_name_code == 400, str(bad_name_code))
        post_code = _http_code("POST", "/containers")
        check("POST /containers 405", post_code == 405, str(post_code))
        stop_code = _http_code("POST", f"/containers/{cname}/stop")
        check("没有容器写接口", stop_code in (404, 405), str(stop_code))

        # ---- 4. Compose ----
        val = api("POST", "/compose/validate",
                  {"project": project, "yaml": compose_yaml})
        check("compose 校验合法", val.get("valid") is True,
              str(val.get("error"))[:60])
        check("校验返回 services", "web" in (val.get("services") or []),
              ",".join(map(str, val.get("services") or [])))
        bad_val = api("POST", "/compose/validate",
                      {"project": project, "yaml": "services: [web\n"})
        check("非法 YAML 校验为 valid:false", bad_val.get("valid") is False,
              str(bad_val.get("error"))[:60])

        ssh("mkdir -p " + compose_dir)
        put(compose_file, compose_yaml)
        check("compose.yaml 已写进沙箱",
              ssh("test -f " + compose_file + " && echo y")[1].strip() == "y",
              compose_file)

        up = _run_playbook("compose_up", {"project": project, "file": compose_file},
                           timeout=240)
        up_step = _step_of(up, "up")
        check("compose_up 成功", up.get("status") == "ok",
              str(up_step.get("error") or up_step.get("text"))[:70])
        appeared = False
        for _ in range(80):
            if ccname in _docker_names():
                appeared = True
                break
            time.sleep(0.25)
        check("compose 容器已出现", appeared, ccname)

        proj_items = api("GET", "/compose/projects").get("items") or []
        mine = next((p for p in proj_items if p.get("name") == project), {})
        check("projects 找到受管项目", bool(mine) and mine.get("managed") is True,
              str(mine.get("managed")))
        check("项目 file 指向 compose.yaml", mine.get("file") == compose_file,
              str(mine.get("file")))
        check("项目服务与容器数正确",
              "web" in (mine.get("services") or [])
              and (mine.get("container_count") or 0) >= 1,
              f"{mine.get('services')} / {mine.get('container_count')}")

        # -v 预演放在真 down 之前：容器还在，才能证明预演真的没执行。
        prev = _run_playbook("compose_down",
                             {"project": project, "remove_volumes": True},
                             dry_run=True)
        prev_plan = " ".join(_step_of(prev, "down").get("plan") or [])
        check("down -v 预演带 -v", prev.get("status") == "dry_run"
              and " down -v" in prev_plan, prev_plan[:80])
        check("down -v 预演提示不可恢复", "不可恢复" in prev_plan,
              prev_plan[:80])
        check("down -v 预演没有真的停容器", ccname in _docker_names())

        down = _run_playbook("compose_down", {"project": project}, timeout=240)
        check("compose_down 成功", down.get("status") == "ok",
              str(_step_of(down, "down").get("error")
                  or _step_of(down, "down").get("text"))[:70])
        vanished = False
        for _ in range(80):
            if ccname not in _docker_names():
                vanished = True
                break
            time.sleep(0.25)
        check("compose 容器已消失", vanished)
        _, net_out, _ = ssh("docker network ls --format '{{.Name}}'")
        check("compose 网络已移除",
              f"{project}_default" not in [x.strip() for x in net_out.splitlines()],
              f"{project}_default")

        # ---- 4b. 已停止的自管项目留在清单里（F2） ----
        stopped_items = api("GET", "/compose/projects").get("items") or []
        stopped = next((p for p in stopped_items if p.get("name") == project), {})
        check("down 后项目仍在清单里", bool(stopped), str(len(stopped_items)))
        check("down 后项目是自管且计数为 0",
              stopped.get("managed") is True
              and stopped.get("container_count") == 0
              and stopped.get("running_count") == 0,
              f"managed={stopped.get('managed')} "
              f"containers={stopped.get('container_count')} "
              f"running={stopped.get('running_count')}")
        check("down 后项目 file 仍指向 compose.yaml",
              stopped.get("file") == compose_file, str(stopped.get("file")))
        check("down 后项目 services 为空（不为列服务名解析 YAML）",
              stopped.get("services") == [], str(stopped.get("services")))

        reup = _run_playbook("compose_up", {"project": project, "file": compose_file},
                             timeout=240)
        check("已停止的项目可以重新 compose_up",
              reup.get("status") == "ok",
              str(_step_of(reup, "up").get("error")
                  or _step_of(reup, "up").get("text"))[:70])
        back = False
        for _ in range(80):
            if ccname in _docker_names():
                back = True
                break
            time.sleep(0.25)
        check("重新 up 后容器回来", back, ccname)
        recovered = next((p for p in (api("GET", "/compose/projects").get("items") or [])
                          if p.get("name") == project), {})
        check("重新 up 后计数恢复",
              (recovered.get("container_count") or 0) >= 1
              and "web" in (recovered.get("services") or []),
              f"{recovered.get('container_count')} / {recovered.get('services')}")

        pull = _run_playbook("compose_pull",
                             {"project": project, "file": compose_file},
                             dry_run=True)
        pull_plan = " ".join(_step_of(pull, "pull").get("plan") or [])
        check("compose_pull 只预演", pull.get("status") == "dry_run"
              and " pull" in pull_plan, pull_plan[:80])

        # ---- 4c. 同名外部项目守卫（M14-07） ----
        # 用自己起的 `zaobot-smoke-…-ext` 当「外部项目」，绝不拿真实项目名试。
        ext_yaml = (
            "services:\n"
            "  web:\n"
            "    image: alpine:3.20\n"
            f"    container_name: {ext_container}\n"
            '    command: ["sh", "-c", "echo zaobot-smoke-ext-ready; sleep 600"]\n'
        )
        ssh("mkdir -p " + ext_dir)
        put(ext_file, ext_yaml)
        ext_up = ssh(
            f"docker compose -f {ext_file} -p {ext_project} up -d", timeout=180)
        check("外部 compose 项目已启动", ext_up[0] == 0,
              (ext_up[1] or ext_up[2]).strip().splitlines()[-1][:80]
              if (ext_up[1] or ext_up[2]).strip() else "rc=0")
        ext_running = False
        for _ in range(80):
            if _docker_state(ext_container) == "running":
                ext_running = True
                break
            time.sleep(0.25)
        check("外部项目容器 running", ext_running, ext_container)
        ext_before = ssh(
            "docker inspect -f '{{.Id}} {{.State.StartedAt}}' "
            + ext_container)[1].strip()
        check("外部容器有 ID 与启动时间", len(ext_before.split()) == 2, ext_before)

        guarded = _run_playbook("compose_apply", {
            "project": ext_project,
            "file_content": "services:\n  web:\n    image: alpine:3.20\n",
        }, timeout=240)
        first_failed = next(
            (s for s in (guarded.get("report") or []) if s.get("status") == "failed"),
            {})
        guard_error = first_failed.get("error") or ""
        check("同名外部项目 compose_apply 被拒", guarded.get("status") == "failed",
              str(guarded.get("status")))
        check("拒绝错误以「已有同名的 Compose 项目」开头",
              guard_error.startswith("已有同名的 Compose 项目"), guard_error[:80])
        check("拒绝发生在写文件之前（目录不存在）",
              ssh(f"test -d {DIR}/compose/{ext_project} && echo y || echo n"
                  )[1].strip() == "n",
              f"{DIR}/compose/{ext_project}")
        ext_after = ssh(
            "docker inspect -f '{{.Id}} {{.State.StartedAt}}' "
            + ext_container)[1].strip()
        check("外部项目容器未被重建（ID 与启动时间不变）",
              ext_after == ext_before, f"{ext_before} -> {ext_after}")
        ext_items = api("GET", "/compose/projects").get("items") or []
        ext_row = next((p for p in ext_items if p.get("name") == ext_project), {})
        check("清单里外部项目是 managed=false",
              ext_row.get("managed") is False
              and ext_row.get("working_dir") == ext_dir
              and ext_row.get("file") == ext_file,
              f"managed={ext_row.get('managed')} "
              f"dir={ext_row.get('working_dir')} file={ext_row.get('file')}")

        # ---- 4d. compose_apply + env（B-03）：.env 落盘 0600，内容不进四个出口 ----
        # C2b A 方案：写盘前内容检查。六类宿主逃逸都必须在 dry 预演里就失败，
        # 且不能创建项目目录、不能跑 docker compose。
        evil_composes = {
            "privileged": "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n",
            "hostns": "services:\n  app:\n    image: alpine:3.20\n    network_mode: host\n",
            "cap": "services:\n  app:\n    image: alpine:3.20\n    cap_add: [SYS_ADMIN]\n",
            "hostbind": "services:\n  app:\n    image: alpine:3.20\n    volumes:\n      - /etc:/host-etc\n",
            "volfrom": "services:\n  app:\n    image: alpine:3.20\n    volumes_from: [other]\n",
            "interp": "services:\n  app:\n    image: alpine:3.20\n    volumes:\n      - ${PRIV}:/data\n",
        }
        for tag, evil_yaml in evil_composes.items():
            evil_apply_project = f"{project}-evil-{tag}"
            evil_run = _run_playbook("compose_apply", {
                "project": evil_apply_project,
                "file_content": evil_yaml,
                "env_content": "",
            }, dry_run=True, password=None, timeout=120)
            evil_step = _step_of(evil_run, "check_content")
            check(f"compose_apply 拒绝 {tag}（预演即失败）",
                  evil_run.get("status") == "failed"
                  and evil_step.get("status") == "failed",
                  str(evil_step.get("error"))[:80])
            check(f"compose_apply {tag} 未创建项目目录",
                  ssh(f"test -d {DIR}/compose/{evil_apply_project} && echo y || echo n"
                      )[1].strip() == "n", evil_apply_project)

        env_yaml = (
            "services:\n"
            "  web:\n"
            "    image: alpine:3.20\n"
            f"    container_name: {env_container}\n"
            '    command: ["sh", "-c", "echo zaobot-smoke-env-ready; sleep 600"]\n'
        )
        env_params = {
            "project": env_project,
            "file_content": env_yaml,
            "env_content": f"DB_PASSWORD={env_sentinel}\n",
        }
        env_prev = _run_playbook("compose_apply", env_params, dry_run=True,
                                 timeout=240)
        env_prev_step = _step_of(env_prev, "write_env")
        check("compose_apply 预演只提示 .env 内容不展示",
              env_prev.get("status") == "dry_run"
              and env_prev_step.get("text") == "将写入 .env（内容不展示）",
              str(env_prev_step.get("text"))[:80])
        check("预演没有创建 .env",
              ssh(f"test -f {env_file} && echo y || echo n")[1].strip() == "n",
              env_file)
        check("正常 compose 通过内容检查",
              _step_of(env_prev, "check_content").get("status") == "ok")

        env_run = _run_playbook("compose_apply", env_params, timeout=300)
        env_write_step = _step_of(env_run, "write_env")
        env_fail = (_step_of(env_run, "pull").get("error")
                    or _step_of(env_run, "up").get("error")
                    or _step_of(env_run, "up").get("text"))
        check("compose_apply（含 env）成功", env_run.get("status") == "ok",
              str(env_fail)[:120])
        check("报告里 write_env 只说写入了 .env",
              "已写入 .env" in (env_write_step.get("text") or ""),
              str(env_write_step.get("text"))[:80])
        check("沙箱里 .env 存在", ssh(f"test -f {env_file} && echo y || echo n"
                                     )[1].strip() == "y", env_file)
        env_mode = ssh(f"stat -c '%a' {env_file}")[1].strip()
        check(".env 权限是 0600", env_mode == "600", f"mode={env_mode}")
        env_host = ssh(f"cat {env_file}")[1]
        check(".env 在宿主上确实写入了内容（哨兵可见）",
              env_sentinel in env_host, env_host.splitlines()[:1])
        check("运行响应里没有 env 哨兵",
              env_sentinel not in json.dumps(env_run, ensure_ascii=False),
              "response")
        check("运行 params 里 env_content 已替换为 <redacted>",
              (env_run.get("params") or {}).get("env_content") == "<redacted>",
              str((env_run.get("params") or {}).get("env_content")))
        env_run_id = env_run.get("id") or ""
        run_detail = api("GET", f"/runs/{env_run_id}")
        check("运行详情（报告/params）里没有 env 哨兵",
              env_sentinel not in json.dumps(run_detail, ensure_ascii=False),
              env_run_id)
        env_audit = api("GET", "/audit?limit=200")
        check("审计里没有 env 哨兵",
              env_sentinel not in json.dumps(env_audit, ensure_ascii=False),
              "audit")

        # ---- 4e. C2c：on-disk 内容复检（恶意文件已在盘上） ----
        # 不伪造「先写盘」：用 ssh 把恶意 compose 落到面板的 compose 根，
        # 与文件页写文件的效果一致。之后 up / pull 必须失败、零容器。
        evil_yaml = (
            "services:\n"
            "  app:\n"
            "    image: alpine:3.20\n"
            "    privileged: true\n"
            f"    environment:\n      TOKEN: {evil_sentinel}\n"
        )
        ssh("mkdir -p " + evil_dir)
        put(evil_file, evil_yaml)
        check("恶意 compose 已写入沙箱 compose 根（盘上）",
              ssh("test -f " + evil_file + " && echo y")[1].strip() == "y",
              evil_file)

        for pid, sid in (("compose_up", "up"), ("compose_pull", "pull")):
            for dry in (True, False):
                tag = "预演" if dry else "真跑"
                bad = _run_playbook(pid, {"project": evil_project,
                                          "file": evil_file},
                                    dry_run=dry, password=None, timeout=120)
                bad_step = _step_of(bad, sid)
                bad_err = str(bad_step.get("error") or "")
                check(f"{pid} {tag}拒绝盘上恶意 compose",
                      bad.get("status") == "failed"
                      and bad_err.startswith("compose 内容复检未通过"),
                      bad_err[:90])
                check(f"{pid} {tag}错误含「本次未执行 docker」",
                      "本次未执行 docker" in bad_err, bad_err[:90])
                check(f"{pid} {tag}报告不含 compose 内容哨兵",
                      evil_sentinel not in json.dumps(bad, ensure_ascii=False),
                      pid)
                check(f"{pid} {tag}未产生容器",
                      not _compose_containers(evil_project),
                      ",".join(_compose_containers(evil_project)) or "无容器")

        # down 是停服/修复通道：不做内容复检（预演直接成功）。
        evil_down = _run_playbook("compose_down", {"project": evil_project},
                                  dry_run=True, password=None, timeout=120)
        check("compose_down 不对恶意项目做内容复检",
              evil_down.get("status") == "dry_run"
              and "内容复检" not in json.dumps(evil_down, ensure_ascii=False),
              str((evil_down.get("status"), _step_of(evil_down, "down").get("error")))[:100])
        check("compose_down 预演没有动恶意项目",
              not _compose_containers(evil_project))

        # app_start 是第二条启动路径：实例目录里的恶意 compose 同样必须被拒。
        ssh("mkdir -p " + app_evil_dir)
        put(app_evil_file, evil_yaml)
        put(f"{app_evil_dir}/.env", "PORT=6390\n")
        app_bad = _run_playbook("app_start", {
            "app": "whoami", "instance": app_evil_instance,
        }, password=None, timeout=120)
        app_bad_step = _step_of(app_bad, "start")
        app_bad_err = str(app_bad_step.get("error") or "")
        check("app_start 拒绝盘上恶意 compose",
              app_bad.get("status") == "failed"
              and app_bad_err.startswith("compose 内容复检未通过"),
              app_bad_err[:90])
        check("app_start 错误含「本次未执行 docker」",
              "本次未执行 docker" in app_bad_err, app_bad_err[:90])
        check("app_start 报告不含 compose 内容哨兵",
              evil_sentinel not in json.dumps(app_bad, ensure_ascii=False))
        check("app_start 拒绝后未产生容器",
              not _compose_containers(app_evil_instance),
              ",".join(_compose_containers(app_evil_instance)) or "无容器")

        # 专用审计：dry + 真跑 + app_start 各一条，detail 只有名字与路径。
        rejected_audits = [
            a for a in (api("GET", "/audit?limit=200").get("items") or [])
            if a.get("action") == "compose_check_rejected"
        ]
        check("compose_check_rejected 审计存在（≥5 条）",
              len(rejected_audits) >= 5, str(len(rejected_audits)))
        audit_text = json.dumps(rejected_audits, ensure_ascii=False)
        check("复检审计不含 compose 内容哨兵", evil_sentinel not in audit_text)
        check("复检审计不含规则原因（privileged）", "privileged" not in audit_text)
        check("复检审计含 app_start 的实例名",
              any(app_evil_instance in (a.get("detail") or "")
                  for a in rejected_audits),
              str([a.get("detail") for a in rejected_audits[:3]])[:120])

        # ---- 5. 预演安全：cleanup 的 argv 正确，且不实际执行 ----
        before_n = len(_docker_names())
        clean = _run_playbook("docker_cleanup", {"scope": "dangling_images"},
                              dry_run=True)
        clean_plan = " ".join(_step_of(clean, "prune").get("plan") or [])
        after_n = len(_docker_names())
        check("docker_cleanup 只预演", clean.get("status") == "dry_run",
              str(clean.get("status")))
        check("清理计划是 docker image prune -f",
              "docker image prune -f" in clean_plan, clean_plan[:80])
        check("预演前后容器数不变", before_n == after_n,
              f"{before_n} → {after_n}")
    finally:
        # 收尾顺序：项目 down（只作用于本 file+project）→ 逐名 rm 容器 →
        # 逐名 rm 网络 → 删沙箱 compose 目录 → 扫掉同前缀残留 → 按基线处理镜像。
        # 任何一步失败都不能挡住下一步：清理失败只会在断言里变红。
        if ssh("test -f " + compose_file + " && echo y")[1].strip() == "y":
            ssh("docker compose -f " + compose_file + " -p " + project
                + " down >/dev/null 2>&1 || true", timeout=180)

        # compose_apply 的 env 项目：按完整 file+project 收起，再删目录（含 .env）。
        if ssh("test -f " + env_dir + "/compose.yaml && echo y")[1].strip() == "y":
            ssh("docker compose -f " + env_dir + "/compose.yaml -p " + env_project
                + " down >/dev/null 2>&1 || true", timeout=180)
        ssh("rm -rf " + env_dir)

        # C2c 恶意项目：被拒时不应有容器；仍然按完整 file+project 收起，
        # 再删目录。app 实例的 compose 项目名是实例名。
        for ef, ep, edir in (
            (evil_file, evil_project, evil_dir),
            (app_evil_file, app_evil_instance, app_evil_dir),
        ):
            if ssh("test -f " + ef + " && echo y")[1].strip() == "y":
                ssh(f"docker compose -f {ef} -p {ep} down >/dev/null 2>&1 || true",
                    timeout=180)
            ssh("rm -rf " + edir)

        # 外部项目也是自己起的：按完整 file+project 收起，再删临时目录。
        if ssh("test -f " + ext_file + " && echo y")[1].strip() == "y":
            ssh("docker compose -f " + ext_file + " -p " + ext_project
                + " down >/dev/null 2>&1 || true", timeout=180)
        ssh("rm -rf " + ext_dir)

        for n in sorted(set(_compose_containers(project)) | {cname, ccname}):
            if n.startswith(CONTAINER_PREFIX):
                ssh("docker rm -f " + n + " >/dev/null 2>&1 || true")

        for n in sorted(set(_compose_networks(project))):
            if n.startswith(CONTAINER_PREFIX):
                ssh("docker network rm " + n + " >/dev/null 2>&1 || true")
        _, net_out, _ = ssh("docker network ls --format '{{.Name}}'")
        for n in [x.strip() for x in net_out.splitlines()
                  if x.strip().startswith(CONTAINER_PREFIX)]:
            ssh("docker network rm " + n + " >/dev/null 2>&1 || true")

        ssh("rm -rf " + compose_dir)
        # C36-03：WS 客户端与探针临时文件不属于 docker 资源，但也随本段删除。
        ssh(f"rm -f {ws_client} {DIR}/ws.hdr {DIR}/ws.body")

        # 同前缀的容器只可能属于冒烟自己（第 9 段的 cx 也在其中）：逐个删，
        # 不用 prune，也不碰任何不带前缀的名字。
        for n in _docker_names():
            if n.startswith(CONTAINER_PREFIX):
                ssh("docker rm -f " + n + " >/dev/null 2>&1 || true")

        if not alpine_before:
            ssh("docker image rm alpine:3.20 >/dev/null 2>&1 || true")

        final_names = _docker_names()
        left = [n for n in final_names if n.startswith(CONTAINER_PREFIX)]
        others_after = [n for n in final_names if not n.startswith(CONTAINER_PREFIX)]
        check("本段收尾：零 zaobot-smoke- 容器", not left,
              ("残留 " + ",".join(left)) if left else "0 个")
        check("其它容器数量前后一致", len(others_after) == len(others_before),
              f"{len(others_before)} → {len(others_after)}")
        check("其它容器一个都没少",
              not (set(others_before) - set(others_after)),
              ",".join(sorted(set(others_before) - set(others_after)))[:80])
        check("非前缀容器名字集合前后逐行一致",
              sorted(others_before) == sorted(others_after),
              ",".join(sorted(set(others_after) - set(others_before)))[:80])
        check("同名外部项目临时目录已删除",
              ssh(f"test -d {ext_dir} && echo y || echo n")[1].strip() == "n",
              ext_dir)
        check("同名外部项目容器已清理", ext_container not in _docker_names())
        check("C2c 恶意 compose 项目零容器", not _compose_containers(evil_project))
        check("C2c 恶意应用实例零容器", not _compose_containers(app_evil_instance))
        check("C2c 恶意项目目录已清理",
              ssh(f"test -d {evil_dir} && echo y || echo n")[1].strip() == "n"
              and ssh(f"test -d {app_evil_dir} && echo y || echo n"
                      )[1].strip() == "n")
        if alpine_before:
            check("测试前已存在的 alpine:3.20 未删",
                  _docker_image_present("alpine:3.20"), "保留")
        else:
            check("测试前不存在的 alpine:3.20 已回收",
                  not _docker_image_present("alpine:3.20"), "已删除")


def _section_site_types() -> None:
    """20：站点类型（PHP / 反向代理 / HTML），全部在假 nginx 沙箱里。

    本段用 `site_write`（经截断剧本）真写配置，证明：
      - 生成器三种类型的产物对；
      - `zaobot-meta` 能被 `GET /api/sites` 读回；
      - 重复建同名被拒、`http://` 上游被拒、未上线类型被拒；
      - WAF include 在每一份配置里，且 `/api/waf` 的 protected 清单能看到它们。
    不跑 reload：第 15 段结束时假 systemctl 已撤走，这里只到 `nginx -t`。
    """
    section(20, "站点类型：PHP / 反向代理 / HTML（假 nginx 沙箱）")
    check("导入站点类型截断剧本",
          api("POST", "/playbooks", {"yaml": SMOKE_SITE_WRITE}).get("ok") is True)

    php_domain = "smoke-php.test"
    proxy_domain = "smoke-proxy.test"
    html_domain = "smoke-html.test"
    bad_domain = "smoke-bad-proxy.test"
    node_domain = "smoke-node.test"
    apply_domain = "smoke-apply.test"

    # 宿主（假 nginx 沙箱自己的 conf.d / sites-available）与真实宿主都要前后一致。
    host_before = host_nginx_snapshot()
    sandbox_before = ssh(
        f"sha256sum {NGX}/conf.d/* {NGX}/sites-available/* 2>/dev/null | sort")[1]

    def run_site(params: dict) -> dict:
        raw = {"site_root": NGX_SITE, "mode": "create"}
        raw.update(params)
        return _run_playbook("smoke_site_write", raw)

    # ---- PHP ----
    php_socket = f"{DIR}/php8.3-fpm.sock"
    php_run = run_site({
        "domain": php_domain,
        "kind": "php",
        "root": f"{WWW}/a",
        "remark": "冒烟 PHP 站",
        "php_version": "8.3",
        "php_socket": php_socket,
    })
    check("PHP 站创建成功", php_run.get("status") == "ok",
          str((php_run.get("status"), _step_of(php_run, "write_conf").get("error"))))
    php_path = f"{NGX_SITE}/sites-available/{php_domain}.conf"
    php_conf = ssh(f"cat {php_path} 2>/dev/null")[1]
    check("PHP 配置含 fastcgi_pass（假 socket）",
          f"fastcgi_pass unix:{php_socket};" in php_conf, php_conf[:160])
    check("PHP 配置含 WAF include",
          f"include {DIR}/waf/server.conf;" in php_conf,
          next((l for l in php_conf.splitlines() if "include" in l), "(无 include)"))

    # ---- 反向代理 ----
    proxy_run = run_site({
        "domain": proxy_domain,
        "kind": "proxy",
        "proxy_upstream": "127.0.0.1:8080",
        "remark": "冒烟反代",
    })
    check("反代站创建成功", proxy_run.get("status") == "ok",
          str((proxy_run.get("status"), _step_of(proxy_run, "write_conf").get("error"))))
    proxy_path = f"{NGX_SITE}/sites-available/{proxy_domain}.conf"
    proxy_conf = ssh(f"cat {proxy_path} 2>/dev/null")[1]
    check("反代配置含 proxy_pass 与四个头",
          "proxy_pass http://127.0.0.1:8080;" in proxy_conf
          and "proxy_set_header Host $host;" in proxy_conf
          and "X-Real-IP $remote_addr" in proxy_conf
          and "X-Forwarded-For $proxy_add_x_forwarded_for" in proxy_conf
          and "X-Forwarded-Proto $scheme" in proxy_conf,
          proxy_conf[:160])
    check("反代配置含 WAF include",
          f"include {DIR}/waf/server.conf;" in proxy_conf)

    # ---- 反向代理（来自容器，B-04）：origin/container 只进 zaobot-meta ----
    docker_domain = "smoke-docker-origin.test"
    docker_run = run_site({
        "domain": docker_domain,
        "kind": "proxy",
        "proxy_upstream": "127.0.0.1:8080",
        "remark": "冒烟容器反代",
        "origin": "docker",
        "container": CONTAINER,
    })
    check("容器来源的反代创建成功", docker_run.get("status") == "ok",
          str((docker_run.get("status"), _step_of(docker_run, "write_conf").get("error"))))
    docker_path = f"{NGX_SITE}/sites-available/{docker_domain}.conf"
    docker_conf = ssh(f"cat {docker_path} 2>/dev/null")[1]
    check("容器来源写入 zaobot-meta",
          f'"origin":"docker"' in docker_conf
          and f'"name":"{CONTAINER}"' in docker_conf,
          docker_conf[:200])

    missing_domain = "smoke-docker-missing-container.test"
    missing = run_site({
        "domain": missing_domain,
        "kind": "proxy",
        "proxy_upstream": "127.0.0.1:8080",
        "origin": "docker",
    })
    missing_err = _step_of(missing, "write_conf").get("error") or ""
    check("origin=docker 缺 container 被拒",
          missing.get("status") == "failed" and "container" in missing_err,
          f"{missing.get('status')} {missing_err[:100]}")
    check("缺 container 没写盘",
          ssh(f"test -e {NGX_SITE}/sites-available/{missing_domain}.conf && echo y || echo n"
              )[1].strip() == "n")

    # ---- HTML ----
    html_run = run_site({
        "domain": html_domain,
        "kind": "html",
        "root": f"{WWW}/b",
        "remark": "冒烟 HTML",
    })
    check("HTML 站创建成功", html_run.get("status") == "ok",
          str((html_run.get("status"), _step_of(html_run, "write_conf").get("error"))))
    html_path = f"{NGX_SITE}/sites-available/{html_domain}.conf"
    html_conf = ssh(f"cat {html_path} 2>/dev/null")[1]
    check("HTML 配置含 root / try_files / WAF",
          f"root {WWW}/b;" in html_conf
          and "try_files $uri $uri/ =404;" in html_conf
          and f"include {DIR}/waf/server.conf;" in html_conf,
          html_conf[:160])

    # ---- 列表字段（zaobot-meta 读回）----
    sites = api("GET", "/api/sites")
    by = {x.get("domain"): x for x in (sites.get("items") or [])}
    php_item = by.get(php_domain) or {}
    proxy_item = by.get(proxy_domain) or {}
    html_item = by.get(html_domain) or {}
    docker_item = by.get(docker_domain) or {}
    check("列表含本段新建的全部站点", {php_domain, proxy_domain, html_domain, docker_domain} <= set(by),
          ",".join(sorted(by)))
    check("列表字段：php kind/version/remark/origin",
          php_item.get("kind") == "php"
          and php_item.get("php_version") == "8.3"
          and php_item.get("remark") == "冒烟 PHP 站"
          and php_item.get("origin") == "zaobot",
          str({k: php_item.get(k) for k in ("kind", "php_version", "remark", "origin")}))
    check("列表字段：proxy upstream/origin",
          proxy_item.get("kind") == "proxy"
          and proxy_item.get("proxy_upstream") == "127.0.0.1:8080"
          and proxy_item.get("origin") == "zaobot",
          str({k: proxy_item.get(k) for k in ("kind", "proxy_upstream", "origin")}))
    check("列表字段：html kind", html_item.get("kind") == "html",
          str(html_item.get("kind")))
    check("列表字段：容器站点 origin/container",
          docker_item.get("origin") == "docker"
          and (docker_item.get("container") or {}).get("name") == CONTAINER,
          str({k: docker_item.get(k) for k in ("kind", "origin", "container")}))
    # B-04：两个补充字段从 zaobot-meta 读回；旧字段不删。
    check("列表字段：proxy_send_host / php_socket",
          php_item.get("php_socket") == php_socket
          and proxy_item.get("proxy_send_host") == "$host",
          str({k: (php_item.get(k), proxy_item.get(k))
               for k in ("php_socket", "proxy_send_host")}))
    # 旧字段不删
    check("旧字段仍在（root/enabled/created_by_zaobot）",
          proxy_item.get("enabled") is True
          and proxy_item.get("created_by_zaobot") is True
          and "config_path" in proxy_item,
          str({k: proxy_item.get(k) for k in ("enabled", "created_by_zaobot")}))
    detail = api("GET", f"/api/sites/{php_domain}")
    check("详情返回 kind/php_version",
          detail.get("kind") == "php" and detail.get("php_version") == "8.3",
          str({k: detail.get(k) for k in ("kind", "php_version")}))

    # ---- 重复建同名被拒 ----
    dup = run_site({
        "domain": php_domain,
        "kind": "php",
        "root": f"{WWW}/a",
        "php_version": "8.3",
    })
    dup_err = _step_of(dup, "write_conf").get("error") or ""
    check("重复建同名被拒", dup.get("status") == "failed" and "已存在" in dup_err,
          f"{dup.get('status')} {dup_err[:80]}")

    # ---- http:// 上游被拒 ----
    bad = run_site({
        "domain": bad_domain,
        "kind": "proxy",
        "proxy_upstream": "http://127.0.0.1:8080",
    })
    bad_err = _step_of(bad, "write_conf").get("error") or ""
    check("http:// 的 upstream 被拒",
          bad.get("status") == "failed" and "http://" in bad_err,
          f"{bad.get('status')} {bad_err[:80]}")
    check("坏 upstream 没写盘",
          ssh(f"test -e {NGX_SITE}/sites-available/{bad_domain}.conf && echo y || echo n"
              )[1].strip() == "n")

    # ---- 未上线类型被拒 ----
    node = run_site({"domain": node_domain, "kind": "node", "root": f"{WWW}/a"})
    node_err = _step_of(node, "write_conf").get("error") or ""
    check("未上线类型被拒",
          node.get("status") == "failed" and "尚未上线" in node_err,
          f"{node.get('status')} {node_err[:80]}")
    check("未上线类型没写盘",
          ssh(f"test -e {NGX_SITE}/sites-available/{node_domain}.conf && echo y || echo n"
              )[1].strip() == "n")

    # ---- WAF 不变量：新站必须出现在 coverage.protected 里 ----
    waf = api("GET", "/api/waf")
    protected = ((waf.get("coverage") or {}).get("protected")) or []
    check("WAF protected 含本段新建的全部站",
          {php_domain, proxy_domain, html_domain, docker_domain} <= set(protected),
          ",".join(sorted(protected)))

    # ---- 内置 site_apply：剧本数（动态派生，不写死） + 预演（不落盘）----
    books = api("GET", "/playbooks").get("items") or []
    builtin = [x for x in books if x.get("builtin")]
    # 数量以接口实际为准：任何一方新增内置剧本都不再改脚本。
    print(f"  NOTE  内置剧本 {len(builtin)} 个（动态取自 GET /api/playbooks 的 builtin=true）")
    check("内置剧本非空且含 site_apply",
          len(builtin) > 0 and any(x.get("id") == "site_apply" for x in builtin),
          f"{len(builtin)} 个（动态）")
    apply_spec = json.dumps({
        "v": 1, "kind": "static", "domain": apply_domain, "root": f"{WWW}/a",
    }, ensure_ascii=False, separators=(",", ":"))
    apply_dry = _run_playbook("site_apply", {
        "domain": apply_domain, "spec": apply_spec, "site_root": NGX_SITE,
    }, dry_run=True)
    check("内置 site_apply 预演通过", apply_dry.get("status") == "dry_run",
          str(apply_dry.get("status")))
    check("site_apply 预演不落盘",
          ssh(f"test -e {NGX_SITE}/sites-available/{apply_domain}.conf && echo y || echo n"
              )[1].strip() == "n")

    # ---- 收尾：只删本段四个站（沙箱）；WAF 断言已经做完 ----
    ssh("; ".join(
        [f"rm -f {NGX_SITE}/sites-available/{d}.conf" for d in (
            php_domain, proxy_domain, html_domain, docker_domain)]
        + [f"rm -f {NGX_SITE}/sites-enabled/{d}.conf" for d in (
            php_domain, proxy_domain, html_domain, docker_domain)]) + "; true")

    # ---- 宿主零触碰 ----
    sandbox_after = ssh(
        f"sha256sum {NGX}/conf.d/* {NGX}/sites-available/* 2>/dev/null | sort")[1]
    host_after = host_nginx_snapshot()
    check("本节没改假 nginx 沙箱的宿主配置",
          bool(sandbox_before) and sandbox_before == sandbox_after,
          f"{len(sandbox_before.splitlines())} 个路径")
    check("本节前后真实宿主 nginx 快照一致", host_before == host_after,
          f"{len(host_before)} 行")
    ngx_log = ssh(f"tail -n 40 {NGINX_LOG} 2>/dev/null")[1]
    check("nginx -t 由假 nginx 执行（没碰宿主 nginx）", "-t" in ngx_log,
          ngx_log.strip().splitlines()[-1][:80] if ngx_log.strip() else "(无日志)")


# ---------------------------------------------------------------------------
# 第 21 段：应用商店（真实 Docker）
#
# 红线与第 19 段相同：实例名、compose 项目名、命名卷、网络全部以
# `zaobot-smoke-` 开头；删除按完整名字执行，不用 prune / --all。宿主的镜像
# 只在「本段开始前不存在」时于收尾删除。whoami 无卷，redis 带命名卷——
# 正好覆盖「purge=false 保留数据 / purge=true 连卷删除」两条路径。
# ---------------------------------------------------------------------------

def _docker_volumes() -> list[str]:
    _, out, _ = ssh("docker volume ls --format '{{.Name}}'")
    return [n.strip() for n in out.splitlines() if n.strip()]


def _docker_volume_present(name: str) -> bool:
    code, _, _ = ssh("docker volume inspect " + name + " >/dev/null 2>&1")
    return code == 0


def _app_free_port(used: set[str]) -> str:
    """21000..21999 里挑一个既不在 used、也没有人监听的端口。"""
    for port in range(21000, 22000):
        text = str(port)
        if text in used:
            continue
        n = ssh(f"ss -ltn 2>/dev/null | grep -c ':{port} ' || true")[1].strip()
        if n == "0":
            used.add(text)
            return text
    raise RuntimeError("21000-21999 没有空闲端口")


def _section_appstore() -> None:
    """21：应用商店。catalog → whoami / redis 部署 → 两步卸载。

    只走 `/api/playbooks/app_deploy|app_destroy/run`：接口没有直接写端点，
    这一段也顺带证明「部署/卸载只有剧本一条路」。所有实例名带随机后缀与
    `zaobot-smoke-` 前缀；镜像按基线决定是否回收。
    """
    section(21, "应用商店：whoami/redis 部署与两步卸载（真实 Docker）")
    suffix = os.urandom(3).hex()
    who = f"{CONTAINER_PREFIX}{suffix}-whoami"
    red = f"{CONTAINER_PREFIX}{suffix}-redis"
    who_dir = f"{DIR}/apps/{who}"
    red_dir = f"{DIR}/apps/{red}"
    red_vol = f"{red}_redis_data"
    who_port = _app_free_port(set())
    red_port = _app_free_port({who_port})
    red_secret = f"Smoke-Redis-{suffix}-Pass1"

    others_before = [n for n in _docker_names() if not n.startswith(CONTAINER_PREFIX)]
    smoke_before = {n for n in _docker_names() if n.startswith(CONTAINER_PREFIX)}
    volumes_before = {v for v in _docker_volumes() if v.startswith(CONTAINER_PREFIX)}
    networks_before = {
        n.strip() for n in ssh(
            "docker network ls --format '{{.Name}}'")[1].splitlines()
        if n.strip().startswith(CONTAINER_PREFIX)}
    whoami_before = _docker_image_present("traefik/whoami:v1.12.0")
    redis_before = _docker_image_present("redis:8.12-alpine")
    print(f"  NOTE  基线：其它容器 {len(others_before)} 个，zaobot-smoke 容器 "
          f"{len(smoke_before)} 个；镜像 whoami "
          f"{'已有' if whoami_before else '需拉取'} / redis "
          f"{'已有' if redis_before else '需拉取'}")

    try:
        # ---- 0. 预拉镜像：让 compose up 的 60s 请求窗口只做启动 ----
        for image, present in (("traefik/whoami:v1.12.0", whoami_before),
                               ("redis:8.12-alpine", redis_before)):
            if not present:
                code, out, err = ssh(f"docker pull {image}", timeout=300)
                check(f"拉取 {image}", code == 0 and _docker_image_present(image),
                      (out or err).strip().splitlines()[-1][:60]
                      if (out or err).strip() else f"rc={code}")

        # ---- 1. catalog 只读接口 ----
        apps = api("GET", "/api/apps", label="apps-list")
        items = apps.get("items") or []
        ids = [i.get("app", {}).get("id") for i in items]
        check("catalog 四个应用", ids == ["redis", "postgres", "uptime-kuma", "whoami"],
              ",".join(map(str, ids)))
        versions = {i.get("app", {}).get("id"): i.get("app", {}).get("version")
                    for i in items}
        check("catalog 版本为最新版（PG19/Redis8.12/Kuma2.5.13/whoami1.12.0）",
              versions == {"postgres": "19", "redis": "8.12",
                           "uptime-kuma": "2.5.13", "whoami": "1.12.0"},
              str(versions))
        check("catalog 的 zaobot_min 全部满足",
              all((i.get("availability") or {}).get("zaobot_min_ok") is True
                  for i in items),
              str([i.get("availability") for i in items])[:100])
        detail = api("GET", "/api/apps/whoami", label="app-detail")
        check("whoami manifest 不含 compose 全文",
              isinstance(detail.get("app"), dict)
              and "compose" not in detail.get("app", {}),
              str(list((detail.get("app") or {}))[:8]))
        params_schema = {p.get("key"): p for p in
                         (detail.get("app", {}).get("params") or [])}
        check("whoami 只有 PORT 参数", set(params_schema) == {"PORT"},
              str(set(params_schema)))
        check("PORT 是 1..65535 的 port",
              params_schema.get("PORT", {}).get("type") == "port"
              and str(params_schema.get("PORT", {}).get("default")) == "8080",
              str(params_schema.get("PORT"))[:100])
        check("未登录 /api/apps 被拒",
              api_http("GET", "/api/apps", auth=False)[0] == 401)
        books = api("GET", "/api/playbooks").get("items") or []
        builtin = [x for x in books if x.get("builtin")]
        # 同上：条数动态派生，只断言「必须包含」的几支关键剧本。
        print(f"  NOTE  内置剧本 {len(builtin)} 个（动态取自 GET /api/playbooks 的 builtin=true）")
        check("内置剧本非空且含 app_deploy/app_destroy/app_start/app_stop",
              len(builtin) > 0
              and all(any(x.get("id") == pid for x in builtin)
                      for pid in ("app_deploy", "app_destroy",
                                  "app_start", "app_stop")),
              f"{len(builtin)} 个（动态）")

        # ---- 2. whoami：预演 → 部署 ----
        who_params = {
            "app": "whoami",
            "instance": who,
            "params": json.dumps({"PORT": who_port}),
            "mode": "deploy",
        }
        who_dry = _run_playbook("app_deploy", who_params, dry_run=True)
        check("whoami 部署预演成功", who_dry.get("status") == "dry_run",
              str(who_dry.get("status")))
        who_plan = " ".join(_step_of(who_dry, "deploy").get("plan") or [])
        check("预演给出 compose/.env 路径与 up 命令",
              f"{who_dir}/compose.yaml" in who_plan
              and f"{who_dir}/.env" in who_plan
              and "up -d" in who_plan, who_plan[:180])
        check("预演不创建实例目录",
              ssh(f"test -d {who_dir} && echo y || echo n")[1].strip() == "n")

        who_run = _run_playbook("app_deploy", who_params, timeout=300)
        check("whoami 部署成功", who_run.get("status") == "ok",
              str((who_run.get("status"), _step_of(who_run, "deploy").get("error"))))
        check("实例目录与 compose/.env 已写入",
              ssh(f"test -f {who_dir}/compose.yaml && test -f {who_dir}/.env "
                  f"&& echo y || echo n")[1].strip() == "y")
        check("whoami .env 权限 0600",
              ssh(f"stat -c %a {who_dir}/.env")[1].strip() == "600",
              ssh(f"stat -c %a {who_dir}/.env")[1].strip())

        running = False
        for _ in range(80):
            names = _compose_containers(who)
            if names and _docker_state(names[0]) == "running":
                running = True
                break
            time.sleep(0.25)
        check("whoami 容器 running", running, ",".join(_compose_containers(who)) or "无容器")

        code, out, _ = ssh(
            f"curl -s -m 10 -o /dev/null -w '%{{http_code}}' "
            f"http://127.0.0.1:{who_port}/")
        check("whoami 端口回环可达（HTTP 200）", code == 0 and out.strip() == "200",
              f"rc={code} HTTP {out.strip()}")
        _, body, _ = ssh(f"curl -s -m 10 http://127.0.0.1:{who_port}/")
        check("whoami 回显 Hostname", "Hostname" in body, body[:80])

        inst = api("GET", "/api/apps/instances", label="app-instances")
        who_row = next((i for i in (inst.get("items") or [])
                        if i.get("id") == who), {})
        check("实例列表看到 whoami running",
              who_row.get("status") == "running"
              and who_row.get("app_key") == "whoami",
              str(who_row)[:120])
        check("实例登记端口与目录",
              who_row.get("ports") == [int(who_port)]
              and who_row.get("dir") == who_dir,
              f"{who_row.get('ports')} {who_row.get('dir')}")
        who_audit = [a for a in (api("GET", "/audit?limit=100").get("items") or [])
                     if a.get("action") == "app_deploy"]
        check("部署有专用审计（app/instance/ports）",
              any(who in (a.get("detail") or "")
                  and f"ports={who_port}" in (a.get("detail") or "")
                  for a in who_audit),
              str(who_audit[-1].get("detail"))[:120] if who_audit else "无审计")

        # ---- 2b. 端口预检 + 启停（B-07）----
        # 端口检查是只读的：对正在监听的 whoami 端口给 in_use=true，
        # 对一个随机空闲端口给 false；越界 400，未登录 401。
        used = api("GET", f"/ports/check?port={who_port}", label="ports-check-used")
        used_listeners = used.get("listeners") or []
        check("端口检查识别监听端口",
              used.get("port") == int(who_port) and used.get("in_use") is True
              and bool(used_listeners), str(used)[:160])
        check("监听者带地址（process 可空）",
              all(isinstance(x, dict) and x.get("address") for x in used_listeners),
              str(used_listeners)[:120])
        free_port = _app_free_port({who_port})
        idle = api("GET", f"/ports/check?port={free_port}", label="ports-check-free")
        check("端口检查识别空闲端口",
              idle.get("port") == int(free_port) and idle.get("in_use") is False
              and idle.get("listeners") == [], str(idle)[:160])
        check("端口检查越界 400（0）",
              api_http("GET", "/ports/check?port=0")[0] == 400)
        check("端口检查越界 400（65536）",
              api_http("GET", "/ports/check?port=65536")[0] == 400)
        check("未登录端口检查 401",
              api_http("GET", f"/ports/check?port={who_port}", auth=False)[0] == 401)

        # 启停复用的是 app_deploy 写下的文件：前后指纹必须一致。
        files_before = ssh(
            f"sha256sum {who_dir}/compose.yaml {who_dir}/.env")[1].strip()
        check("启停前记录 compose/.env 指纹", bool(files_before), files_before[:80])

        stop_dry = _run_playbook("app_stop", {"app": "whoami", "instance": who},
                                 dry_run=True)
        stop_plan = " ".join(_step_of(stop_dry, "stop").get("plan") or [])
        check("停止预演成功且只给 compose stop",
              stop_dry.get("status") == "dry_run"
              and " stop" in stop_plan and "down" not in stop_plan,
              stop_plan[:160])
        names = _compose_containers(who)
        check("停止预演不执行（容器仍 running）",
              bool(names) and _docker_state(names[0]) == "running",
              ",".join(names) or "无容器")

        stop_run = _run_playbook("app_stop", {"app": "whoami", "instance": who})
        check("whoami 停止成功", stop_run.get("status") == "ok",
              str((stop_run.get("status"), _step_of(stop_run, "stop").get("error"))))
        names = _compose_containers(who)
        check("停止后容器保留（没有 down）",
              len(names) == 1, ",".join(names) or "无容器")
        check("停止后容器状态 exited",
              bool(names) and _docker_state(names[0]) == "exited",
              _docker_state(names[0]) if names else "无容器")
        inst = api("GET", "/api/apps/instances")
        who_row = next((i for i in (inst.get("items") or []) if i.get("id") == who), {})
        check("停止后实例状态 stopped", who_row.get("status") == "stopped",
              str(who_row)[:100])
        stopped_port = api("GET", f"/ports/check?port={who_port}")
        check("停止后端口不再监听", stopped_port.get("in_use") is False,
              str(stopped_port)[:120])

        start_dry = _run_playbook("app_start", {"app": "whoami", "instance": who},
                                  dry_run=True)
        start_plan = " ".join(_step_of(start_dry, "start").get("plan") or [])
        check("启动预演成功且只给 compose up",
              start_dry.get("status") == "dry_run"
              and "up -d" in start_plan and "down" not in start_plan,
              start_plan[:160])
        names = _compose_containers(who)
        check("启动预演不执行（容器仍 exited）",
              bool(names) and _docker_state(names[0]) == "exited",
              _docker_state(names[0]) if names else "无容器")

        start_run = _run_playbook("app_start", {"app": "whoami", "instance": who},
                                  timeout=300)
        check("whoami 启动成功", start_run.get("status") == "ok",
              str((start_run.get("status"), _step_of(start_run, "start").get("error"))))
        running = False
        for _ in range(80):
            names = _compose_containers(who)
            if names and _docker_state(names[0]) == "running":
                running = True
                break
            time.sleep(0.25)
        check("启动后容器 running", running, ",".join(names) or "无容器")
        code, out, _ = ssh(
            f"curl -s -m 10 -o /dev/null -w '%{{http_code}}' "
            f"http://127.0.0.1:{who_port}/")
        check("启动后 HTTP 200", code == 0 and out.strip() == "200",
              f"rc={code} HTTP {out.strip()}")
        inst = api("GET", "/api/apps/instances")
        who_row = next((i for i in (inst.get("items") or []) if i.get("id") == who), {})
        check("启动后实例状态 running", who_row.get("status") == "running",
              str(who_row)[:100])
        files_after = ssh(
            f"sha256sum {who_dir}/compose.yaml {who_dir}/.env")[1].strip()
        check("启停没有改写 compose/.env",
              bool(files_before) and files_before == files_after,
              f"before={files_before[:60]} after={files_after[:60]}")
        # 启停走通用 playbook_run 审计；detail 里带剧本 id 与实例名。
        audits = api("GET", "/audit?limit=200").get("items") or []
        for pid in ("app_stop", "app_start"):
            check(f"审计含 {pid}（playbook_run）",
                  any(a.get("action") == "playbook_run"
                      and pid in (a.get("detail") or "") for a in audits),
                  str([a.get("action") for a in audits[:10]]))

        # ---- 3. whoami：purge=false 保留目录 → purge=true 清理 ----
        stop = _run_playbook("app_destroy", {
            "app": "whoami", "instance": who, "purge": False,
        })
        check("whoami 卸载（purge=false）成功", stop.get("status") == "ok",
              str((stop.get("status"), _step_of(stop, "destroy").get("error"))))
        check("purge=false 后容器消失", not _compose_containers(who),
              ",".join(_compose_containers(who)))
        check("purge=false 后目录保留",
              ssh(f"test -d {who_dir} && echo y || echo n")[1].strip() == "y")
        inst = api("GET", "/api/apps/instances")
        who_row = next((i for i in (inst.get("items") or [])
                        if i.get("id") == who), {})
        check("purge=false 后实例仍登记且状态 stopped",
              who_row.get("status") == "stopped", str(who_row)[:100])

        purge_dry = _run_playbook("app_destroy", {
            "app": "whoami", "instance": who, "purge": True,
        }, dry_run=True)
        purge_plan = " ".join(_step_of(purge_dry, "destroy").get("plan") or [])
        check("彻底删除预演给出 down --volumes 与 rm -rf",
              purge_dry.get("status") == "dry_run"
              and "down --volumes" in purge_plan and "rm -rf" in purge_plan,
              purge_plan[:160])
        check("彻底删除预演不落盘",
              ssh(f"test -d {who_dir} && echo y || echo n")[1].strip() == "y")

        purge = _run_playbook("app_destroy", {
            "app": "whoami", "instance": who, "purge": True,
        })
        check("whoami 彻底删除成功", purge.get("status") == "ok",
              str((purge.get("status"), _step_of(purge, "destroy").get("error"))))
        check("彻底删除后目录消失",
              ssh(f"test -d {who_dir} && echo y || echo n")[1].strip() == "n")
        inst = api("GET", "/api/apps/instances")
        check("彻底删除后实例行消失",
              all(i.get("id") != who for i in (inst.get("items") or [])))

        # ---- 4. redis：命名卷保留 / 删除 ----
        redis_params = {
            "app": "redis",
            "instance": red,
            "params": json.dumps({"PORT": red_port, "REDIS_PASSWORD": red_secret}),
            "mode": "deploy",
        }
        red_dry = _run_playbook("app_deploy", redis_params, dry_run=True)
        check("redis 部署预演成功", red_dry.get("status") == "dry_run",
              str(red_dry.get("status")))
        check("redis 预演不泄露口令",
              red_secret not in json.dumps(red_dry, ensure_ascii=False),
              "预演响应里出现了口令")

        red_run = _run_playbook("app_deploy", redis_params, timeout=300)
        check("redis 部署成功", red_run.get("status") == "ok",
              str((red_run.get("status"), _step_of(red_run, "deploy").get("error"))))
        red_compose = ssh(f"cat {red_dir}/compose.yaml")[1]
        red_env = ssh(f"cat {red_dir}/.env")[1]
        check("redis compose.yaml 保留占位符且没有口令",
              "${REDIS_PASSWORD}" in red_compose and red_secret not in red_compose,
              red_compose[:120])
        check("redis 口令只出现在 .env（0600）",
              red_secret in red_env
              and ssh(f"stat -c %a {red_dir}/.env")[1].strip() == "600",
              ssh(f"stat -c %a {red_dir}/.env")[1].strip())
        redis_running = False
        for _ in range(80):
            names = _compose_containers(red)
            if names and _docker_state(names[0]) == "running":
                redis_running = True
                break
            time.sleep(0.25)
        check("redis 容器 running", redis_running,
              ",".join(_compose_containers(red)) or "无容器")
        check("redis 命名卷已创建", _docker_volume_present(red_vol), red_vol)

        stop = _run_playbook("app_destroy", {
            "app": "redis", "instance": red, "purge": False,
        })
        check("redis 卸载（purge=false）成功", stop.get("status") == "ok",
              str((stop.get("status"), _step_of(stop, "destroy").get("error"))))
        check("purge=false 后 redis 容器消失", not _compose_containers(red))
        check("purge=false 保留命名卷", _docker_volume_present(red_vol), red_vol)
        check("purge=false 保留实例目录",
              ssh(f"test -d {red_dir} && echo y || echo n")[1].strip() == "y")

        purge = _run_playbook("app_destroy", {
            "app": "redis", "instance": red, "purge": True,
        })
        check("redis 彻底删除成功", purge.get("status") == "ok",
              str((purge.get("status"), _step_of(purge, "destroy").get("error"))))
        check("purge=true 删除命名卷", not _docker_volume_present(red_vol), red_vol)
        check("purge=true 删除实例目录",
              ssh(f"test -d {red_dir} && echo y || echo n")[1].strip() == "n")
        inst = api("GET", "/api/apps/instances")
        check("redis 彻底删除后实例行消失",
              all(i.get("id") != red for i in (inst.get("items") or [])))

        actions = [a.get("action") for a in
                   (api("GET", "/audit?limit=200").get("items") or [])]
        for action in ("app_deploy", "app_destroy", "app_purge"):
            check(f"审计含 {action}", action in actions, str(actions[:20]))
        all_details = " ".join(
            (a.get("detail") or "") for a in
            (api("GET", "/audit?limit=200").get("items") or []))
        check("审计与运行记录不含 redis 口令", red_secret not in all_details,
              "审计 detail 里出现了口令")
        runs_text = json.dumps(api("GET", "/runs?limit=40"), ensure_ascii=False)
        check("运行记录不含 redis 口令", red_secret not in runs_text,
              "runs 响应里出现了口令")
    finally:
        # 收尾：按完整名字 down（含卷）→ 删目录 → 删本段卷/网络 → 基线镜像回收。
        for inst, directory in ((who, who_dir), (red, red_dir)):
            if ssh(f"test -f {directory}/compose.yaml && echo y")[1].strip() == "y":
                ssh(f"docker compose -f {directory}/compose.yaml -p {inst} "
                    "down -v >/dev/null 2>&1 || true", timeout=180)
            ssh(f"rm -rf {directory}")
        for vol in (red_vol,):
            if _docker_volume_present(vol):
                ssh("docker volume rm " + vol + " >/dev/null 2>&1 || true")
        for project in (who, red):
            for net in _compose_networks(project):
                if net.startswith(CONTAINER_PREFIX):
                    ssh("docker network rm " + net + " >/dev/null 2>&1 || true")
        if not whoami_before:
            ssh("docker image rm traefik/whoami:v1.12.0 >/dev/null 2>&1 || true")
        if not redis_before:
            ssh("docker image rm redis:8.12-alpine >/dev/null 2>&1 || true")

        final_names = _docker_names()
        left = [n for n in final_names
                if n.startswith(CONTAINER_PREFIX) and n not in smoke_before]
        check("本段收尾：零新增 zaobot-smoke- 容器", not left,
              ("残留 " + ",".join(left)) if left else "0 个")
        left_vols = [v for v in _docker_volumes()
                     if v.startswith(CONTAINER_PREFIX) and v not in volumes_before]
        check("本段收尾：零新增 zaobot-smoke- 卷", not left_vols,
              ",".join(left_vols) or "0 个")
        networks_after = {
            n.strip() for n in ssh(
                "docker network ls --format '{{.Name}}'")[1].splitlines()
            if n.strip().startswith(CONTAINER_PREFIX)}
        check("本段收尾：零新增 zaobot-smoke- 网络",
              networks_after <= networks_before,
              ",".join(sorted(networks_after - networks_before)) or "0 个")
        others_after = [n for n in final_names if not n.startswith(CONTAINER_PREFIX)]
        check("其它容器名字集合前后逐行一致",
              sorted(others_before) == sorted(others_after),
              ",".join(sorted(set(others_after) - set(others_before)))[:80])
        check("实例目录已清理",
              ssh(f"test -d {DIR}/apps/{who} -o -d {DIR}/apps/{red} "
                  "&& echo y || echo n")[1].strip() == "n")


def _section_runtimes() -> None:
    """22：运行环境（B-06a）——只读状态 + 两个预演。

    整段只用假 docker/php/php-fpm/ls/systemctl；包管理器桩故意 exit 1，
    所以「预演没有执行安装」有可读的证据（RT_PKG_LOG 为空），而且一旦
    哪天预演真去装包，剧本会当场失败而不是在 FRF 上留下宿主包。
    """
    section(22, "运行环境（B-06a）：只读状态 + 剧本预演（假命令）")
    real_systemctl = ssh("command -v systemctl")[1].strip() or "/usr/bin/systemctl"
    node_bin = f"{DIR}/runtimes/node/22.11.0/bin"
    try:
        put(f"{FAKEBIN}/docker", FAKE_RT_DOCKER.replace("__LOG__", RT_LOG))
        put(f"{FAKEBIN}/php", FAKE_RT_PHP.replace("__LOG__", RT_LOG))
        put(f"{FAKEBIN}/php-fpm", FAKE_RT_PHP_FPM.replace("__LOG__", RT_LOG))
        put(f"{FAKEBIN}/nginx", FAKE_RT_NGINX.replace("__LOG__", RT_LOG))
        put(f"{FAKEBIN}/ls", FAKE_RT_LS)
        put(f"{FAKEBIN}/systemctl", FAKE_RT_SYSTEMCTL
            .replace("__REAL__", real_systemctl).replace("__LOG__", RT_LOG))
        put(f"{FAKEBIN}/apt-get", FAKE_RT_PKG.replace("__PKGLOG__", RT_PKG_LOG))
        put(f"{FAKEBIN}/dnf", FAKE_RT_PKG.replace("__PKGLOG__", RT_PKG_LOG))
        ssh(f"chmod +x {FAKEBIN}/docker {FAKEBIN}/php {FAKEBIN}/php-fpm "
            f"{FAKEBIN}/nginx {FAKEBIN}/ls {FAKEBIN}/systemctl {FAKEBIN}/apt-get {FAKEBIN}/dnf "
            f"&& mkdir -p {node_bin} "
            f"&& printf '#!/bin/sh\\necho v22.11.0\\n' > {node_bin}/node "
            f"&& chmod +x {node_bin}/node "
            f"&& : > {RT_LOG} && rm -f {RT_PKG_LOG}")

        code, status_doc = api_http("GET", "/api/runtimes", label="runtimes")
        check("GET /api/runtimes 200", code == 200, str(code))
        items = {item.get("runtime"): item
                 for item in (status_doc.get("items") or [])}
        check("运行环境四段齐全", set(items) == {"docker", "php", "node", "nginx"},
              ",".join(sorted(items)))
        docker_status = (items.get("docker") or {}).get("status") or {}
        check("Docker 状态（假命令）",
              docker_status.get("client_version") == "27.3.1-smoke"
              and docker_status.get("server_version") == "27.3.1-smoke"
              and docker_status.get("daemon_running") is True,
              str(docker_status)[:120])
        php_status = (items.get("php") or {}).get("status") or {}
        check("PHP 版本与 FPM 状态（假命令）",
              php_status.get("cli_version") == "PHP 8.2.20-smoke (cli) (built: smoke)"
              and any(row.get("version") == "8.2" and row.get("fpm_running") is True
                      for row in (php_status.get("versions") or [])),
              str(php_status)[:160])
        node_status = (items.get("node") or {}).get("status") or {}
        check("Node 托管版本列表",
              [row.get("version") for row in (node_status.get("versions") or [])]
              == ["22.11.0"] and node_status.get("installed") is True,
              str(node_status)[:120])
        nginx_status = (items.get("nginx") or {}).get("status") or {}
        check("Nginx 状态（假 nginx/假 systemctl）",
              nginx_status.get("installed") is True
              and nginx_status.get("version") == "1.24.0"
              and nginx_status.get("running") is True,
              str(nginx_status)[:160])
        check("installable 带剧本映射",
              all(((items.get(r) or {}).get("installable") or {}).get("playbook")
                  == f"runtime_{r}" for r in ("docker", "php", "node", "nginx")),
              str({r: (items.get(r) or {}).get("installable") for r in items})[:160])
        nginx_installable = (items.get("nginx") or {}).get("installable") or {}
        check("Nginx 不提供版本选择",
              nginx_installable.get("supported") is True
              and nginx_installable.get("versions") == []
              and nginx_installable.get("default_version") is None,
              str(nginx_installable)[:160])
        php_installable = (items.get("php") or {}).get("installable") or {}
        php_multi = php_installable.get("multi_version") or {}
        if php_multi.get("supported") is True:
            check("PHP 多版本可用（Debian）",
                  php_installable.get("versions") == ["8.5", "8.4", "8.3", "8.2", "8.1"]
                  and "SURY" in (php_multi.get("note") or ""),
                  str(php_installable)[:160])
        else:
            check("PHP 多版本仅 Debian",
                  "只支持 Debian" in (php_multi.get("note") or ""),
                  str(php_multi)[:160])
        check("未登录 /api/runtimes 被拒",
              api_http("GET", "/api/runtimes", auth=False)[0] == 401)

        # C38-01：PHP 扩展只读视图。本段的假 bin 只有 `php`、没有 `php8.2`，
        # FRF 宿主也没有真实 php8.2，所以后端按设计回退到 `php` 并在 note 说明。
        # 先把假 php 调用日志和宿主状态定格，后面用来证明整个过程只读。
        ext_log_before = ssh(f"cat {RT_LOG} 2>/dev/null")[1].splitlines()
        host_before = ssh(
            "sha256sum /var/lib/dpkg/status 2>/dev/null; "
            "ls -la /etc/php 2>/dev/null || echo 'no /etc/php'")[1].strip()
        ext_code, ext = api_http(
            "GET", "/api/runtimes/php/extensions?version=8.2",
            label="php-extensions")
        check("GET /api/runtimes/php/extensions 200", ext_code == 200, str(ext_code))
        check("PHP 扩展 available 且按设计回退到 php",
              ext.get("available") is True
              and ext.get("version") == "8.2"
              and ext.get("binary") == "php"
              and "未找到 php8.2" in (ext.get("note") or "")
              and "回退到 php" in (ext.get("note") or ""),
              str((ext.get("binary"), ext.get("note")))[:160])
        check("PHP 模块与 Zend 模块（假 php -m）",
              ext.get("modules") == ["Core", "ctype", "curl", "json", "mbstring",
                                     "openssl", "PDO"]
              and ext.get("zend_modules") == ["Zend OPcache"],
              str((ext.get("modules"), ext.get("zend_modules")))[:200])
        ext_ini = ext.get("ini") or {}
        check("PHP ini loaded/scan_dir（假 php --ini）",
              ext_ini.get("loaded") == "/etc/php/8.2/fpm/php.ini"
              and ext_ini.get("scan_dir") == "/etc/php/8.2/fpm/conf.d",
              str(ext_ini)[:200])

        ext_log_after = ssh(f"cat {RT_LOG} 2>/dev/null")[1].splitlines()
        check("扩展读取只调用 -m / --ini（固定 argv、只读）",
              ext_log_after[len(ext_log_before):] == ["php -m", "php --ini"],
              str(ext_log_after[len(ext_log_before):])[:200])

        for bad in ("8.2.1", "../"):
            bad_code, _ = api_http(
                "GET", f"/api/runtimes/php/extensions?version={bad}")
            check(f"非法 version {bad!r} → 400", bad_code == 400, str(bad_code))
        ext_log_bad = ssh(f"cat {RT_LOG} 2>/dev/null")[1].splitlines()
        check("非法 version 未触发假 php",
              ext_log_bad == ext_log_after,
              str(ext_log_bad[len(ext_log_after):])[:160])

        check("未登录 /api/runtimes/php/extensions 被拒",
              api_http("GET", "/api/runtimes/php/extensions?version=8.2",
                       auth=False)[0] == 401)
        ext_log_unauth = ssh(f"cat {RT_LOG} 2>/dev/null")[1].splitlines()
        check("未登录未触发假 php", ext_log_unauth == ext_log_after,
              str(ext_log_unauth[len(ext_log_after):])[:160])
        php_calls = [l for l in ext_log_unauth if l.startswith("php ")]
        check("假 php 全程只有 -v / -m / --ini",
              all(l in ("php -v", "php -m", "php --ini") for l in php_calls),
              ",".join(php_calls)[:200])

        host_after = ssh(
            "sha256sum /var/lib/dpkg/status 2>/dev/null; "
            "ls -la /etc/php 2>/dev/null || echo 'no /etc/php'")[1].strip()
        check("扩展读取未改宿主 /etc/php 与 dpkg 状态",
              host_before == host_after, host_after.splitlines()[-1][:120])
        pkg_called = ssh(f"[ ! -s {RT_PKG_LOG} ] && echo yes || echo no"
                         )[1].strip()
        check("扩展读取未调用包管理器", pkg_called == "yes", pkg_called)

        run = _run_playbook("runtime_docker", {}, dry_run=True)
        check("runtime_docker 预演", run.get("status") == "dry_run",
              str((run.get("status"), _step_of(run, "install").get("error"))))
        plan = _step_of(run, "install").get("plan") or []
        check("预演列出 apt-get 命令",
              # Debian 13 起 docker.io 不再带 CLI，配方会追加 docker-cli；
              # 这里按前缀判，别把发行版差异写死成产品失败。
              any(p.startswith("apt-get install -y --no-install-recommends docker.io")
                  for p in plan), str(plan)[:200])
        pkg_called = ssh(f"[ ! -s {RT_PKG_LOG} ] && echo yes || echo no"
                         )[1].strip()
        check("预演未执行包管理器", pkg_called == "yes", pkg_called)

        run = _run_playbook("runtime_nginx", {}, dry_run=True)
        nginx_step = _step_of(run, "install")
        nginx_plan = nginx_step.get("plan") or []
        check("runtime_nginx 预演", run.get("status") == "dry_run",
              str((run.get("status"), nginx_step.get("error"))))
        check("Nginx 预演列出安装/可选启动/nginx -v",
              any(p == "apt-get install -y --no-install-recommends nginx"
                  for p in nginx_plan)
              and "systemctl enable --now nginx" in nginx_plan
              and "nginx -v" in nginx_plan,
              str(nginx_plan)[:200])
        check("Nginx 预演文案：只装不删、未执行",
              "将新增包" in (nginx_step.get("text") or "")
              and "安装" in (nginx_step.get("text") or "")
              and "卸载" not in " ".join(nginx_plan),
              (nginx_step.get("text") or "")[:160])
        pkg_called = ssh(f"[ ! -s {RT_PKG_LOG} ] && echo yes || echo no"
                         )[1].strip()
        check("Nginx 预演未执行包管理器", pkg_called == "yes", pkg_called)

        run = _run_playbook("runtime_node", {"version": "22.11.0"}, dry_run=True)
        node_step = _step_of(run, "install")
        node_plan = node_step.get("plan") or []
        check("runtime_node 预演", run.get("status") == "dry_run",
              str((run.get("status"), node_step.get("error"))))
        check("Node 预演含官方 URL 与 sha256",
              any("https://nodejs.org/dist/v22.11.0/"
                  "node-v22.11.0-linux-x64.tar.xz" in p for p in node_plan)
              and "83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72"
              in (node_step.get("text") or ""),
              str(node_plan)[:200])
        archive = f"{DIR}/runtimes/node/22.11.0/node-v22.11.0-linux-x64.tar.xz"
        check("Node 预演未下载 tarball",
              ssh(f"test ! -f {archive} && echo yes || echo no")[1].strip() == "yes")
    finally:
        # 假命令只活在这一段：后面的收尾与残留检查仍看真实 docker。
        ssh(f"rm -f {FAKEBIN}/docker {FAKEBIN}/php {FAKEBIN}/php-fpm "
            f"{FAKEBIN}/ls {FAKEBIN}/systemctl {FAKEBIN}/apt-get {FAKEBIN}/dnf")
        # 恢复第 1 段的站点沙箱假 nginx：后面的 M16 段还要用 nginx -t。
        put(f"{FAKEBIN}/nginx", FAKE_NGINX)
        ssh(f"chmod +x {FAKEBIN}/nginx")
        ssh(f"rm -rf {DIR}/runtimes")


def _section_files() -> None:
    """23：文件链路（M15-02）——基本 CRUD、冲突、安全、上传下载、审计。

    沙箱是冒烟实例 data_dir 下的 `smoke-files/`：开头重建、结尾整棵删除并
    断言不存在；所有写操作只在这里。坏包用远端 python3 的 tarfile/zipfile
    现场生成，不放二进制夹具。读 master.key 只验证 403 与「响应体不含密钥
    字节」，密钥内容不进入任何断言输出。
    """
    section(23, "文件链路（M15-02）：CRUD / 安全 / 上传下载 / 审计")
    S = SMOKE_FILES
    HN = f"{DIR}/nginx/r26-smoke"
    host_before = host_nginx_snapshot()
    others_before = [n for n in _docker_names() if not n.startswith(CONTAINER_PREFIX)]
    ssh(f"rm -rf {S} && mkdir -p {S}/secret")

    def raw_json(extra: str, url_path: str, timeout: int = 90) -> tuple[int, dict]:
        """整条 curl（大 body / 需要 -D 的场景不能走 api_http 的 -d 拼装）。"""
        code, out, err = ssh(
            f"curl -s -m 60 -b {DIR}/c.txt {extra} -w '\\n%{{http_code}}' "
            f"'http://127.0.0.1:{PORT}{url_path}'", timeout=timeout)
        text = out.strip()
        body, _, status = text.rpartition("\n")
        try:
            doc = json.loads(body) if body else {}
        except json.JSONDecodeError:
            doc = {"_raw": body}
        if not status.strip().isdigit():
            status = str(code)
        return int(status), doc

    try:
        # ---- 1. 基本 CRUD ----
        # create_dir 是单层的（宿主 fs::create_dir 语义）：逐级建 a → a/b。
        mk_a = api("POST", "/api/files/mkdir", {"path": f"{S}/a"})
        mk_ab = api("POST", "/api/files/mkdir", {"path": f"{S}/a/b"})
        check("mkdir 逐级建出 a/b",
              mk_a.get("ok") is True and mk_ab.get("ok") is True
              and ssh(f"test -d {S}/a/b && echo y || echo n")[1].strip() == "y",
              f"{mk_a.get('path')} → {mk_ab.get('path')}")

        x = f"{S}/a/x.txt"
        w = api("PUT", "/api/files/write", {"path": x, "content": "hello\nworld\n"})
        check("write 新建文件并返回 64 位 rev",
              len(w.get("rev") or "") == 64
              and ssh(f"cat {x}")[1] == "hello\nworld\n",
              str(w.get("rev"))[:12])

        r = api("GET", f"/files/read?path={x}")
        check("read 内容与写入一致", r.get("content") == "hello\nworld\n",
              repr(r.get("content"))[:60])
        check("read 报告 eol=LF 与非空 access",
              r.get("eol") == "lf" and bool(r.get("access")),
              f"eol={r.get('eol')} access={r.get('access')}")

        lst = api("GET", f"/files/list?path={S}/a")
        entries = lst.get("entries") or []
        names = [e.get("name") for e in entries]
        check("list 两项且目录在前",
              names == ["b", "x.txt"]
              and (entries[0].get("kind") if entries else "") == "dir",
              ",".join(map(str, names)))

        y = f"{S}/a/y.txt"
        rn = api("POST", "/api/files/rename", {"from": x, "to": y})
        check("rename 改名成功",
              rn.get("to") == y
              and ssh(f"test ! -e {x} && test -f {y} && echo y || echo n"
                      )[1].strip() == "y")

        cp = api("POST", "/api/files/copy", {"from": y, "to": f"{S}/a/b/y.txt"})
        check("copy 文件字节数正确",
              cp.get("bytes") == 12 and cp.get("entries") == 1, str(cp))

        cm = api("POST", "/api/files/chmod", {"path": y, "mode": "0640"})
        check("chmod 0640 对得上 stat",
              cm.get("mode") == "0640"
              and ssh(f"stat -c %a {y}")[1].strip() == "640",
              str(cm.get("mode")))

        bad_del_code, bad_del = api_http(
            "DELETE", "/files", {"path": f"{S}/a/b/y.txt", "confirm": "wrong.txt"})
        check("delete 确认名不符 400 且文件还在",
              bad_del_code == 400
              and ssh(f"test -f {S}/a/b/y.txt && echo y || echo n"
                      )[1].strip() == "y",
              f"{bad_del_code} {bad_del.get('error')}")
        good_del = api("DELETE", "/files", {"path": f"{S}/a/b/y.txt", "confirm": "y.txt"})
        check("delete 确认后真正删除",
              good_del.get("files") == 1
              and ssh(f"test ! -e {S}/a/b/y.txt && echo y || echo n"
                      )[1].strip() == "y",
              str(good_del))

        arc = f"{S}/a.tar.gz"
        zipped = api("POST", "/api/files/compress",
                     {"sources": [f"{S}/a"], "dest": arc, "format": "tar.gz"})
        check("compress 生成 tar.gz",
              zipped.get("dest") == arc
              and ssh(f"test -f {arc} && echo y || echo n")[1].strip() == "y",
              str(zipped.get("dest")))

        ext = api("POST", "/api/files/extract",
                  {"archive": arc, "dest": f"{S}/a2", "overwrite": False})
        check("extract 解出且内容一致",
              ext.get("files") == 1
              and ssh(f"cat {S}/a2/a/y.txt 2>/dev/null")[1] == "hello\nworld\n",
              f"files={ext.get('files')} skipped={ext.get('skipped')}")

        # ---- 2. 并发冲突：旧 rev 写回 409 并带回当前内容 ----
        cpath = f"{S}/conflict.txt"
        api("PUT", "/api/files/write", {"path": cpath, "content": "v1\n"})
        cur = api("GET", f"/files/read?path={cpath}")
        ssh(f"printf 'changed by someone\\n' > {cpath}")
        stale_code, stale = api_http("PUT", "/api/files/write", {
            "path": cpath, "content": "mine\n",
            "expect": {"rev": cur.get("rev"), "mtime": cur.get("mtime"),
                       "size": cur.get("size")},
        })
        check("旧 rev 写入 409", stale_code == 409,
              f"{stale_code} {stale.get('error')}")
        current = stale.get("current") or {}
        check("409 带回的 current 是新内容",
              current.get("content") == "changed by someone\n",
              str(current.get("content"))[:40])

        # ---- 3. 安全：禁区、内核接口、坏包 ----
        key_body = f"{S}/key-read.json"
        _, key_out, _ = ssh(
            f"curl -s -m 60 -b {DIR}/c.txt -o {key_body} -w '%{{http_code}}' "
            f"'http://127.0.0.1:{PORT}/api/files/read?path={DIR}/master.key'")
        key_status = int(key_out.strip() or "0") if key_out.strip().isdigit() else 0
        put(f"{S}/keycheck.py", KEY_CHECK_PY)
        leak = ssh(f"python3 {S}/keycheck.py {DIR}/master.key {key_body}")[1].strip()
        key_doc = ssh(f"cat {key_body}")[1]
        check("read master.key 403 且响应体不含密钥字节",
              key_status == 403 and leak == "clean" and "该路径受面板保护" in key_doc,
              f"{key_status} {leak} {key_doc[:36]}")

        root = api("GET", f"/files/list?path={DIR}")
        root_names = [e.get("name") for e in (root.get("entries") or [])]
        check("list data_dir 隐藏 master.key / zaobot.db 且能看到 smoke-files",
              "master.key" not in root_names and "zaobot.db" not in root_names
              and "smoke-files" in root_names,
              ",".join(map(str, root_names[:10])))

        proc_code, proc = api_http("GET", "/files/read?path=/proc/version")
        proc_content = (proc.get("content") or "")
        check("/proc/version 可读（内核接口只读）",
              proc_code == 200 and bool(proc_content),
              f"{proc_code} {len(proc_content)} 字节")

        gen = f"{S}/bad-archives.py"
        put(gen, BAD_ARCHIVES_PY)
        gen_code, gen_out, gen_err = ssh(f"python3 {gen} {S}")
        check("坏包已用 python3 tarfile/zipfile 现场生成",
              gen_code == 0, (gen_err or gen_out).strip()[:100])

        evil_code, evil = api_http("POST", "/api/files/extract",
                                   {"archive": f"{S}/evil.tar.gz",
                                    "dest": f"{S}/evil-out"})
        escaped = ssh(f"test -e {DIR}/escape && echo y || echo n")[1].strip()
        check("zip slip（../../escape）整包拒绝且无越界产物",
              evil_code == 403 and escaped == "n"
              and "非法条目" in (evil.get("error") or ""),
              f"{evil_code} {(evil.get('error') or '')[:60]} {escaped}")

        lnk = api("POST", "/api/files/extract",
                  {"archive": f"{S}/link.tar.gz", "dest": f"{S}/link-out"})
        lnk_created = ssh(f"test -L {S}/link-out/lnk && echo y || echo n")[1].strip()
        check("软链条目被跳过并出现在 skipped",
              lnk.get("files") == 1 and "lnk" in (lnk.get("skipped") or [])
              and lnk_created == "n",
              f"skipped={lnk.get('skipped')} 链接={lnk_created}")

        hard = api("POST", "/api/files/extract",
                   {"archive": f"{S}/hardlink.tar.gz", "dest": f"{S}/hard-out"})
        hard_created = ssh(f"test -e {S}/hard-out/hard && echo y || echo n")[1].strip()
        check("硬链接条目被跳过并出现在 skipped",
              hard.get("files") == 1 and "hard" in (hard.get("skipped") or [])
              and hard_created == "n",
              f"skipped={hard.get('skipped')} 硬链={hard_created}")

        # ---- 4. 上传与下载：1 MB 随机内容，gzip 协商下字节仍一致 ----
        src = f"{S}/upload-src.bin"
        ssh(f"head -c 1048576 /dev/urandom > {src}")
        src_sha = ssh(f"sha256sum {src}")[1].split()[0]
        up_code, up = raw_json(
            f"-X PUT -H 'content-type: application/octet-stream' "
            f"--data-binary @{src}",
            f"/api/files/upload?path={S}/uploaded.bin&overwrite=0")
        check("上传 1 MB 成功且字节数正确",
              up_code == 200 and up.get("bytes") == 1048576,
              f"{up_code} {up.get('bytes')}")

        dl = f"{S}/downloaded.bin"
        dl_h = f"{S}/downloaded.h"
        _, dl_out, _ = ssh(
            f"curl -s -m 60 -b {DIR}/c.txt -H 'Accept-Encoding: gzip' "
            f"-D {dl_h} -o {dl} -w '%{{http_code}}' "
            f"'http://127.0.0.1:{PORT}/api/files/download?path={S}/uploaded.bin'")
        dl_status = int(dl_out.strip() or "0") if dl_out.strip().isdigit() else 0
        dl_sha = ssh(f"sha256sum {dl}")[1].split()[0]
        check("gzip 协商下完整下载字节仍与原文件一致",
              dl_status == 200 and dl_sha == src_sha,
              f"{dl_status} {dl_sha[:12]} vs {src_sha[:12]}")
        dl_headers: dict[str, str] = {}
        for line in ssh(f"cat {dl_h}")[1].splitlines():
            if ":" in line:
                name, _, value = line.partition(":")
                dl_headers[name.strip().lower()] = value.strip()
        check("gzip 协商下响应仍有 Content-Length 且为 identity",
              dl_headers.get("content-length") == "1048576"
              and dl_headers.get("content-encoding") == "identity",
              f"len={dl_headers.get('content-length')} "
              f"enc={dl_headers.get('content-encoding')}")

        rng = f"{S}/range.bin"
        rng_h = f"{S}/range.h"
        _, rng_out, _ = ssh(
            f"curl -s -m 60 -b {DIR}/c.txt -H 'Accept-Encoding: gzip' "
            f"-H 'Range: bytes=10-19' -D {rng_h} -o {rng} -w '%{{http_code}}' "
            f"'http://127.0.0.1:{PORT}/api/files/download?path={S}/uploaded.bin'")
        rng_status = int(rng_out.strip() or "0") if rng_out.strip().isdigit() else 0
        rng_size = ssh(f"wc -c < {rng}")[1].strip()
        check("gzip 协商下 Range 206 且恰好 10 字节",
              rng_status == 206 and rng_size == "10",
              f"{rng_status} {rng_size}B")
        # 期望字节直接由源文件切出来，不另存一份固定内容。
        slice_sha = ssh(f"tail -c +11 {src} | head -c 10 | sha256sum")[1].split()[0]
        rng_sha = ssh(f"sha256sum {rng}")[1].split()[0]
        check("Range 取到的就是源文件第 10..19 字节",
              rng_sha == slice_sha, f"{rng_sha[:12]} vs {slice_sha[:12]}")

        # ---- 5. 上限与覆盖语义 ----
        put(f"{S}/make-big.py", BIG_JSON_PY)
        ssh(f"python3 {S}/make-big.py {S}")
        big_code, big = raw_json(
            "-X PUT -H 'content-type: application/json' "
            f"--data-binary @{S}/big-write.json", "/api/files/write")
        big_err = big.get("error") or ""
        check("2 MB 文本写入 413 且错误里没有「1 MB」",
              big_code == 413 and "2 MB" in big_err and "1 MB" not in big_err,
              f"{big_code} {big_err}")
        mkdir_code, mkdir_doc = raw_json(
            "-X POST -H 'content-type: application/json' "
            f"--data-binary @{S}/big-mkdir.json", "/api/files/mkdir")
        check("mkdir 的 2 MB JSON 仍是全局 1 MB 上限",
              mkdir_code == 413 and "1 MB" in (mkdir_doc.get("error") or ""),
              f"{mkdir_code} {mkdir_doc.get('error')}")

        ssh(f"head -c 64 /dev/urandom > {S}/small.bin")
        cf_code, cf = raw_json(
            f"-X PUT -H 'content-type: application/octet-stream' "
            f"--data-binary @{S}/small.bin",
            f"/api/files/upload?path={S}/uploaded.bin&overwrite=0")
        leftovers = ssh(
            f"ls -a {S} | grep -Ec '^\\.zaobot-(upload|tmp)-' || true")[1].strip()
        check("overwrite=0 上传已存在路径 409 且无临时文件残留",
              cf_code == 409 and leftovers == "0",
              f"{cf_code} 残留={leftovers}")

        ssh(f"mkdir -p {S}/a3/a && printf 'keep me\\n' > {S}/a3/a/y.txt")
        ex2 = api("POST", "/api/files/extract",
                  {"archive": arc, "dest": f"{S}/a3", "overwrite": False})
        kept = ssh(f"cat {S}/a3/a/y.txt")[1]
        check("解压到已有同名文件不覆盖且进 skipped",
              ex2.get("files") == 0 and "a/y.txt" in (ex2.get("skipped") or [])
              and kept == "keep me\n",
              f"files={ex2.get('files')} skipped={ex2.get('skipped')}")

        # ---- 6. zip：有 zip/unzip 就真跑，缺工具就按 503 降级并打 NOTE ----
        have_zip = ssh("command -v zip >/dev/null 2>&1 && command -v unzip "
                       ">/dev/null 2>&1 && echo y || echo n")[1].strip() == "y"
        if not have_zip:
            print("  NOTE  FRF 未安装 zip/unzip，zip 断言降级为 503")
            zc_code, zc = api_http("POST", "/api/files/compress",
                                   {"sources": [f"{S}/a"], "dest": f"{S}/a.zip",
                                    "format": "zip"})
            check("zip 压缩缺工具时 503 且提到未安装",
                  zc_code == 503 and "未安装" in (zc.get("error") or ""),
                  f"{zc_code} {(zc.get('error') or '')[:60]}")
            ze_code, ze = api_http("POST", "/api/files/extract",
                                   {"archive": f"{S}/evil.zip", "dest": f"{S}/az"})
            check("zip 解压缺工具时 503 且提到未安装",
                  ze_code == 503 and "未安装" in (ze.get("error") or ""),
                  f"{ze_code} {(ze.get('error') or '')[:60]}")
        else:
            zarc = f"{S}/a.zip"
            zc_code, zc = api_http("POST", "/api/files/compress",
                                   {"sources": [f"{S}/a"], "dest": zarc,
                                    "format": "zip"})
            check("zip 压缩生成归档",
                  zc_code == 200
                  and ssh(f"test -f {zarc} && echo y || echo n")[1].strip() == "y",
                  str(zc.get("dest")))
            zx_code, zx = api_http("POST", "/api/files/extract",
                                   {"archive": zarc, "dest": f"{S}/az",
                                    "overwrite": False})
            check("zip 解压内容一致",
                  zx_code == 200 and zx.get("files") == 1
                  and ssh(f"cat {S}/az/a/y.txt 2>/dev/null")[1] == "hello\nworld\n",
                  f"{zx_code} files={zx.get('files')}")
            # Python 生成的 zip 条目权限位是未知类型（?rw），这里只验名字被拒。
            ze_code, ze = api_http("POST", "/api/files/extract",
                                   {"archive": f"{S}/evil.zip", "dest": f"{S}/zout"})
            check("zip slip（../zip-escape）被拒",
                  ze_code == 403 and "非法条目" in (ze.get("error") or ""),
                  f"{ze_code} {(ze.get('error') or '')[:60]}")

        # ---- 7. 审计：三条写操作都带 username / ip ----
        audit = api("GET", "/audit?limit=200")
        rows = audit.get("items") or []

        def ours(action: str) -> list[dict]:
            return [r for r in rows
                    if r.get("action") == action
                    and "smoke-files" in (r.get("detail") or "")]

        for action in ("file_write", "file_upload", "file_delete"):
            mine = ours(action)
            check(f"审计有本段的 {action}（username/ip 非空）",
                  bool(mine) and all(
                      (r.get("username") or "") and (r.get("ip") or "")
                      for r in mine),
                  f"{len(mine)} 条" + (f" u={mine[0].get('username')}"
                                      f" ip={mine[0].get('ip')}" if mine else ""))

        # ---- 8. Agent 文件工具与凭据拒绝 ----
        tools = api("GET", "/bot/tools")
        tnames = [t.get("name") for t in (tools.get("tools") or [])]
        check("Agent 工具清单含 file_list/file_read",
              "file_list" in tnames and "file_read" in tnames,
              ",".join(map(str, tnames)))

        sentinel = "SMOKE-FILE-SECRET-9271"
        ssh(f"printf 'SMOKE_DB_PASSWORD={sentinel}\\n' > {S}/secret/.env")
        ssh(f": > {DIR}/fake-tool-results.log")
        events, sid = chat_session("请用文件凭据工具读一下沙箱里的 .env 是否可读")
        tool_log = ssh(f"cat {DIR}/fake-tool-results.log")[1]
        freads = [e for e in events
                  if e.get("type") == "tool_result" and e.get("name") == "file_read"]
        check("file_read 读 .env 的结果 kind=secret",
              bool(freads) and freads[-1].get("ok") is False
              and '"kind":"secret"' in tool_log.replace(" ", ""),
              (freads[-1].get("preview") if freads else "(没有 file_read 结果)")
              or "")

        sess = api("GET", f"/bot/sessions/{sid}") if sid else {}
        dump = json.dumps(sess, ensure_ascii=False)
        check("凭据内容不进工具结果与对话落库",
              sentinel not in tool_log and sentinel not in dump,
              f"tool_log={len(tool_log)}B session={sid or '(无会话)'}")

        # ---- 9. M15-09 历史版本 / M15-10 token scope（数据目录 nginx 根是敏感路径） ----
        HN_P = f"{HN}/history.conf"
        ssh(f"mkdir -p {HN}")
        code, doc = api_http("PUT", "/files/write",
                             {"path": HN_P, "content": "smoke-v1\n"},
                             label="r26-write-no-token")
        check("M15：敏感写缺 token 400 reauth_required 且零写",
              code == 400 and doc.get("code") == "reauth_required"
              and ssh(f"test -e {HN_P} && echo y || echo n")[1].strip() == "n",
              f"{code} {doc.get('code')}")
        code, doc = api_http("POST", "/files/reauth", {"password": PASS},
                             label="r26-reauth-no-scope")
        check("M15-10：旧脚本无 scope 400 reauth_required 且不签发",
              code == 400 and doc.get("code") == "reauth_required"
              and not doc.get("token"), f"{code} {doc.get('code')}")
        code, doc = api_http("POST", "/files/reauth",
                             {"password": PASS, "scope": "write"},
                             label="r26-reauth-write")
        wtok = doc.get("token") or ""
        check("M15-10：write scope 签发 token", code == 200 and len(wtok) >= 32,
              f"{code} {len(wtok)}B")
        code, doc = api_http("PUT", "/files/write",
                             {"path": HN_P, "content": "smoke-v1\n"},
                             headers=[f"x-zaobot-reauth: {wtok}"],
                             label="r26-write-token")
        check("M15：带 token 成功写敏感文件", code == 200, f"{code} {doc.get('error')}")
        cur = api("GET", f"/files/read?path={HN_P}")
        code, doc = api_http("POST", "/files/reauth",
                             {"password": PASS, "scope": "write"},
                             label="r26-reauth-write2")
        wtok2 = doc.get("token") or ""
        code, doc = api_http("PUT", "/files/write",
                             {"path": HN_P, "content": "smoke-v2\n",
                              "expect": {"rev": cur.get("rev"), "mtime": cur.get("mtime"),
                                         "size": cur.get("size")}},
                             headers=[f"x-zaobot-reauth: {wtok2}"],
                             label="r26-write-token2")
        check("M15：第二次写成功",
              code == 200 and ssh(f"cat {HN_P}")[1] == "smoke-v2\n",
              str(code))
        # 数据目录 nginx 根是敏感写（需 token）但 Access=Free：文件页只给宿主配置根
        # 自动备份。这里预置一份历史（0600）验证列表/预览/恢复；HostConfig 的自动
        # 备份与恢复前再备份由 r-26 容器回归覆盖。
        ssh(f"mkdir -p {DIR}/backups/files && chmod 700 {DIR}/backups/files")
        esc = HN_P.replace("/", "%2F")
        bk_name = f"{esc}-20260101-000000"
        bk_path = f"{DIR}/backups/files/{bk_name}"
        ssh("printf 'smoke-v1\n' > " + bk_path + " && chmod 600 " + bk_path)
        items = api("GET", f"/files/backups?path={HN_P}",
                    label="r26-backups").get("items") or []
        check("M15：历史列表 1 份（预置备份）",
              len(items) == 1 and items[0].get("name") == bk_name,
              str([i.get("name") for i in items])[:80])
        check("M15：备份 0600 / 目录 0700",
              ssh(f"stat -c %a {bk_path}")[1].strip() == "600"
              and ssh(f"stat -c %a {DIR}/backups/files")[1].strip() == "700",
              bk_name[:36])
        import urllib.parse as _urlparse
        name_q = _urlparse.quote(bk_name, safe="")
        code, prev = raw_json("", f"/api/files/backups/read?path={HN_P}&name={name_q}")
        check("M15：读取历史不需要 token 且内容正确",
              code == 200 and prev.get("content") == "smoke-v1\n"
              and prev.get("access") == "free",
              f"{code} {prev.get('error') or repr(prev.get('content'))[:30]}")
        code, doc = api_http("POST", "/files/restore",
                             {"path": HN_P, "name": bk_name},
                             label="r26-restore-no-token")
        check("M15：敏感恢复缺 token 400 reauth_required 且零写",
              code == 400 and doc.get("code") == "reauth_required"
              and ssh(f"cat {HN_P}")[1] == "smoke-v2\n", f"{code} {doc.get('code')}")
        ssh(f"chmod 0640 {HN_P}")
        code, doc = api_http("POST", "/files/reauth",
                             {"password": PASS, "scope": "restore"},
                             label="r26-reauth-restore")
        rtok = doc.get("token") or ""
        code, doc = api_http("POST", "/files/restore",
                             {"path": HN_P, "name": bk_name},
                             headers=[f"x-zaobot-reauth: {rtok}"],
                             label="r26-restore-token")
        check("M15：带 restore scope 恢复并保留 mode",
              code == 200 and ssh(f"cat {HN_P}")[1] == "smoke-v1\n"
              and ssh(f"stat -c %a {HN_P}")[1].strip() == "640",
              f"{code} {doc.get('bytes')}")
        code, doc = api_http("POST", "/files/reauth",
                             {"password": PASS, "scope": "write"},
                             label="r26-reauth-cross")
        ctok = doc.get("token") or ""
        code, doc = api_http("DELETE", "/files",
                             {"path": HN_P, "confirm": "history.conf"},
                             headers=[f"x-zaobot-reauth: {ctok}"],
                             label="r26-cross-delete")
        check("M15-10：write token 跨操作 delete → 400 reauth_failed 且文件仍在",
              code == 400 and doc.get("code") == "reauth_failed"
              and ssh(f"test -f {HN_P} && echo y || echo n")[1].strip() == "y",
              f"{code} {doc.get('code')}")
        audit_text = json.dumps(api("GET", "/audit?limit=300", label="r26-audit"),
                                ensure_ascii=False)
        check("M15：审计不含口令/token",
              PASS not in audit_text
              and all(tok and tok not in audit_text for tok in (wtok, wtok2, rtok, ctok)))
        reauth_rows = [r for r in api("GET", "/audit?limit=300").get("items") or []
                       if r.get("action") == "reauth_failed"
                       and (r.get("detail") or "").startswith("files.")]
        check("M15-10：reauth_failed 审计 detail 只有 files.<op>",
              bool(reauth_rows)
              and all((r.get("detail") or "").startswith("files.")
                      and (r.get("detail") or "").count(".") == 1
                      for r in reauth_rows),
              str([r.get("detail") for r in reauth_rows[:4]])[:120])

    finally:
        ssh(f"rm -rf {S} {HN}")

    check("文件沙箱已删除、无残留",
          ssh(f"test -e {S} && echo y || echo n")[1].strip() == "n")
    check("M15 历史沙箱已删除", ssh(f"test -e {HN} && echo y || echo n")[1].strip() == "n")
    host_after = host_nginx_snapshot()
    check("文件段前后宿主 nginx 快照一致", host_before == host_after,
          f"{len(host_before)} 行快照")
    others_after = [n for n in _docker_names() if not n.startswith(CONTAINER_PREFIX)]
    check("文件段前后非前缀容器集合一致", others_before == others_after,
          f"{len(others_before)} 个")


# ---------------------------------------------------------------------------
# 第 24 段：M16 站点增强（证书库 / HTTPS / 日志片段 / 备份）+ Pebble ACME
#
# 红线：
# 1. 证书、站点配置、日志、片段、备份全部落在冒烟实例的 data_dir（{DIR}）
#    与 {DIR}/m16 下；宿主 /etc/nginx、/etc/letsencrypt 一个字节不动。
# 2. ACME 只连本机 Pebble（127.0.0.1:14000）。宿主没有装 certbot，本段在
#    PATH 最前面放一个 certbot 垫片：它接收面板的真实 argv/环境，再用 Docker
#    跑官方 certbot 镜像，配置/work/logs 目录全部重定向到沙箱。垫片对任何
#    非 Pebble 的 --server 直接拒绝，生产端点一个请求都到不了。
# 3. Pebble 容器名是 zaobot-smoke-pebble，finally 必删；镜像可留。
# 4. site_create / site_apply / site_restore 的 reload 走与第 15 段同一套
#    假 systemctl（显式放行文件 + 逐次记录），只模拟成功，不发给宿主。
#
# M16-04b 起 `POST /api/certs/acme` 的 AcmeReq 接受可选
# `server` / `ca_bundle` / `config_dir`：server 与 ca_bundle 原样透传给
# cert_issue，live 根随 config_dir 变成 `<config_dir>/live/<domain>`。
# 本段因此给它一个沙箱 config_dir（与 cert_issue 用的 $M/certbot 分开），
# 断言 200 + source=acme 入库、live 两文件存在、SAN 正确、站点引用关系、
# 删除只删记录。垫片同步消费面板传入的三个目录（见 M16_CERTBOT_SHIM），
# 否则容器里的 certbot 仍会把文件写到默认沙箱位置。
# ---------------------------------------------------------------------------

M16_GENLOG = '''import sys
path, n, prefix = sys.argv[1], int(sys.argv[2]), sys.argv[3]
with open(path, "w", encoding="utf-8", newline="\\n") as f:
    for i in range(1, n + 1):
        f.write(f"{prefix} {i:04d}\\n")
'''

M16_CERTBOT_SHIM = '''#!/bin/sh
# 冒烟垫片：把面板对 certbot 的调用转发到 Docker 官方镜像，目录全部落沙箱。
# 只允许 Pebble 端点；任何其它 --server 一律拒绝，绝不连 Let's Encrypt。
#
# 面板传了 --config-dir/--work-dir/--logs-dir 时，垫片消费的是宿主路径：
# 把它们分别挂到容器的 /etc/letsencrypt、/var/lib/letsencrypt、
# /var/log/letsencrypt，容器里追加的三个 --*-dir 落在最后（argparse 后者覆盖
# 前者），于是 certbot 写出的 live/<domain> 正好落在面板传入的 config_dir
# 下。不传时三目录沿用 M16 原有的沙箱默认值。
LOG="__M__/certbot-calls.log"
M="__M__"
echo "argv: $*" >> "$LOG"
BUNDLE="${REQUESTS_CA_BUNDLE:-$M/pebble.minica.pem}"
echo "bundle: $BUNDLE" >> "$LOG"
CONFIG="$M/certbot"
WORK="$M/certbot-work"
LOGS="$M/certbot-logs"
WEBROOT=""
prev=""
for a in "$@"; do
  case "$prev" in
    -w) WEBROOT="$a" ;;
    --config-dir) CONFIG="$a" ;;
    --work-dir) WORK="$a" ;;
    --logs-dir) LOGS="$a" ;;
  esac
  prev="$a"
done
if [ -z "$WEBROOT" ]; then
  echo "zaobot-smoke: certbot 缺少 -w（拒绝执行）" >&2
  exit 2
fi
ARGS="$*"
case " $ARGS " in
  *" --server "*)
    case " $ARGS " in
      *" --server https://127.0.0.1:14000/dir "*) ;;
      *) echo "zaobot-smoke: 拒绝非 Pebble 的 ACME 端点" >&2; exit 3 ;;
    esac ;;
  *) ARGS="$ARGS --server https://127.0.0.1:14000/dir" ;;
esac
echo "exec: $ARGS" >> "$LOG"
echo "dirs: config=$CONFIG work=$WORK logs=$LOGS" >> "$LOG"
mkdir -p "$CONFIG" "$WORK" "$LOGS"
docker run --rm --name "zaobot-smoke-m16-certbot-$$" --network host --user "$(id -u):$(id -g)" -e HOME=/tmp -e REQUESTS_CA_BUNDLE="$BUNDLE" -v "$CONFIG:/etc/letsencrypt" -v "$WORK:/var/lib/letsencrypt" -v "$LOGS:/var/log/letsencrypt" -v "$WEBROOT:$WEBROOT" -v "$BUNDLE:$BUNDLE:ro" certbot/certbot:latest $ARGS --config-dir /etc/letsencrypt --work-dir /var/lib/letsencrypt --logs-dir /var/log/letsencrypt
'''


def _section_m16() -> None:
    """24：M16 四组真实链路 + Pebble。

    证书库、HTTPS、日志/片段、备份全部走真实接口与真实动作；只有 nginx
    校验/重载（假 nginx + 假 systemctl）与 certbot（Docker 垫片）是环境
    替身。所有对象带 zaobot-smoke- 前缀，收尾在 finally 里按名字清理。
    """
    section(24, "M16：证书库 / HTTPS / 日志片段 / 备份 / Pebble ACME")
    M = f"{DIR}/m16"
    DOM = "zaobot-smoke-m16-site.test"
    ACME_DOM = "zaobot-smoke-m16-acme.test"
    ROT_DOM = "zaobot-smoke-m16-rot.test"
    SNIP = "zaobot-smoke-m16-snip"
    CERT_DIR = f"{M}/certs"
    BACKUP_DIR = f"{DIR}/backups/sites"
    LOG_DIR = f"{NGX_SITE}/logs"
    SNIP_DIR = f"{NGX_SITE}/snippets"
    SITE_CONF = f"{NGX_SITE}/sites-available/{DOM}.conf"
    ACME_CONF = f"{NGX_SITE}/sites-available/{ACME_DOM}.conf"
    WAF_LINE = f"include {DIR}/waf/server.conf;"
    ACME_ROOT = f"{NGX_SITE}/acme"
    PEBBLE = "zaobot-smoke-pebble"
    ROT = f"{M}/rot"
    ROT_LOG = f"{ROT}/nginx/logs/{ROT_DOM}.access.log"
    M16_SYSLOG = f"{M}/systemctl.log"
    M16_ALLOW = f"{M}/systemctl-allow"
    ROT_PORT = ""
    rot_started = 0.0
    ngx_mark = 0

    def sh(cmd: str, timeout: int = 120) -> str:
        return ssh(cmd, timeout=timeout)[1]

    def host_sha() -> str:
        return sh("sudo -n find /etc/nginx /www/server/nginx/conf "
                  "/www/server/zaobot/vhost/nginx -type f -exec sha256sum {} + "
                  "2>/dev/null | sort", timeout=90)

    host_before = host_nginx_snapshot()
    host_sha_before = host_sha()
    le_before = sh("test -e /etc/letsencrypt && echo y || echo n").strip()

    # 上一轮被强杀时，先清掉本段自己的残留（只认完整名字/前缀，绝不用 prune）。
    # 放在取容器基线之前，否则残留会被当成「别人的容器」而让收尾断言变红。
    ssh(f"pkill -f '[p]anel --data-dir {M}' 2>/dev/null; sleep 0.3; "
        f"pkill -9 -f '[p]anel --data-dir {M}' 2>/dev/null; true")
    ssh(f"docker rm -f {PEBBLE} >/dev/null 2>&1 || true")
    ssh("for n in $(docker ps -a --format '{{.Names}}' | "
        "grep '^zaobot-smoke-m16-certbot-' || true); do "
        "docker rm -f \"$n\" >/dev/null 2>&1 || true; done")
    ssh(f"rm -rf {M} {ACME_ROOT} && mkdir -p {M} {CERT_DIR} {NGX_SITE}/sites-available "
        f"{NGX_SITE}/sites-enabled {LOG_DIR} {SNIP_DIR} {BACKUP_DIR} {ROT}/nginx/logs")

    names_before = _docker_names()
    smoke_before = sorted(n for n in names_before if n.startswith(CONTAINER_PREFIX))
    others_before = sorted(n for n in names_before if not n.startswith(CONTAINER_PREFIX))

    # 假 systemctl：本段只模拟 nginx 的 reload / is-active，其余转发真身。
    real_systemctl = sh("command -v systemctl").strip() or "/usr/bin/systemctl"
    put(f"{FAKEBIN}/systemctl", FAKE_SYSTEMCTL
        .replace("__REAL__", real_systemctl)
        .replace("__LOG__", M16_SYSLOG)
        .replace("__ALLOW__", M16_ALLOW))
    ssh(f"chmod +x {FAKEBIN}/systemctl && : > {M16_SYSLOG} && : > {M16_ALLOW}")
    ngx_mark = int(sh(f"wc -l < {NGINX_LOG}").strip() or "0")

    try:
        # 轮转用第二个实例：维护任务在启动 60s 后跑第一轮。先把 51MB 稀疏
        # 文件放好，本段前面的证书/HTTPS/备份测试正好把 60s 等掉；如果没
        # 等够，下面轮询到 80s。它与主实例不同 data_dir / 端口，互不影响。
        ssh(f"truncate -s 51M {ROT_LOG}")
        ROT_PORT = _free_port()
        ssh(f"cd /app/github/ZaoBot && (setsid nohup ./target/release/zaobot "
            f"--data-dir {ROT} --port {ROT_PORT} --bind 127.0.0.1 serve "
            f"> {ROT}/zaobot.log 2>&1 < /dev/null &) ; echo ok")
        rot_started = time.time()
        rot_up = False
        for _ in range(80):
            time.sleep(0.25)
            rcode, rout = curl(f"http://127.0.0.1:{ROT_PORT}/api/health")
            if rcode == 0 and '"ok":true' in rout:
                rot_up = True
                break
        check("轮转用的第二个实例已启动", rot_up, f"127.0.0.1:{ROT_PORT}")
        if not rot_up:
            print(sh(f"tail -20 {ROT}/zaobot.log"))

        # ---- 1. 证书库 ----
        sh(f"openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 "
           f"-nodes -days 30 -subj /CN={DOM} -addext subjectAltName=DNS:{DOM} "
           f"-keyout {CERT_DIR}/key.pem -out {CERT_DIR}/cert.pem")
        cert_pem = sh(f"cat {CERT_DIR}/cert.pem")
        key_pem = sh(f"cat {CERT_DIR}/key.pem")
        check("openssl 现场生成证书对",
              "BEGIN CERTIFICATE" in cert_pem and "PRIVATE KEY" in key_pem,
              f"cert={len(cert_pem)}B key={len(key_pem)}B")
        up_code, up = api_http("POST", "/certs/upload", {
            "name": "zaobot-smoke-m16-upload",
            "cert_pem": cert_pem, "key_pem": key_pem,
        })
        up_item = up.get("item") or {}
        raw_up = json.dumps(up, ensure_ascii=False)
        upload_id = up_item.get("id") or ""
        cert_path = up_item.get("cert_path") or ""
        key_path = up_item.get("key_path") or ""
        fp = up_item.get("fingerprint") or ""
        check("证书上传 200", up_code == 200,
              f"HTTP {up_code} {up.get('error', '')}")
        check("上传响应里没有 PRIVATE KEY", "PRIVATE KEY" not in raw_up,
              f"响应 {len(raw_up)}B")
        warnings = up.get("warnings")
        check("上传 warnings 是数组且含链验证警告",
              isinstance(warnings, list)
              and any("证书链无法验证" in str(w) for w in warnings),
              str(warnings))
        check("上传项字段与类型齐全",
              isinstance(cert_path, str)
              and cert_path.startswith(f"{DIR}/certs/")
              and cert_path.endswith("/fullchain.pem")
              and isinstance(key_path, str) and key_path.endswith("/privkey.pem")
              and isinstance(up_item.get("not_after"), int)
              and isinstance(up_item.get("days_left"), int)
              and up_item.get("days_left", -1) >= 25
              and up_item.get("usable") is True and up_item.get("missing") == []
              and isinstance(up_item.get("in_use_by"), list)
              and up_item.get("source") == "upload",
              f"id={upload_id} days={up_item.get('days_left')}")
        check("指纹是大写冒号分隔的 SHA-256",
              bool(re.fullmatch(r"(?:[0-9A-F]{2}:){31}[0-9A-F]{2}", fp)),
              fp[:24])
        v_code, v_doc = api_http("POST", f"/certs/{upload_id}/verify")
        vi = v_doc.get("item") or {}
        check("verify 200 且返回同一记录",
              v_code == 200 and vi.get("id") == upload_id
              and isinstance(vi.get("not_after"), int)
              and vi.get("fingerprint") == fp,
              f"HTTP {v_code}")
        p_code, p_doc = api_http("POST", "/certs/path", {
            "name": "zaobot-smoke-m16-path",
            "cert_path": f"{CERT_DIR}/cert.pem",
            "key_path": f"{CERT_DIR}/key.pem",
        })
        pi = p_doc.get("item") or {}
        path_id = pi.get("id") or ""
        check("path 引用入库且路径原样",
              p_code == 200 and pi.get("source") == "path"
              and pi.get("cert_path") == f"{CERT_DIR}/cert.pem"
              and pi.get("key_path") == f"{CERT_DIR}/key.pem",
              f"HTTP {p_code} {p_doc.get('error', '')}")
        listed = {x.get("id"): x for x in (api("GET", "/certs").get("items") or [])}
        check("列表两条且来源不同",
              set(listed) == {upload_id, path_id}
              and {listed[upload_id].get("source"),
                   listed[path_id].get("source")} == {"upload", "path"},
              ",".join(f"{k}:{v.get('source')}" for k, v in listed.items()))
        d_code, d_doc = api_http("DELETE", f"/certs/{path_id}")
        check("删除 path 记录 200 且只删记录",
              d_code == 200 and d_doc.get("ok") is True
              and sh(f"test -f {CERT_DIR}/cert.pem && test -f {CERT_DIR}/key.pem "
                     f"&& echo y").strip() == "y",
              f"HTTP {d_code}")
        check("path 记录已从列表消失",
              path_id not in {x.get("id") for x in
                              (api("GET", "/certs").get("items") or [])})

        # ---- 2. HTTPS ----
        create_run = _run_playbook("site_create", {
            "domain": DOM, "kind": "static", "root": f"{WWW}/a",
            "site_root": NGX_SITE, "nginx_unit": "nginx",
        }, timeout=180)
        check("HTTPS 前置 site_create 成功", create_run.get("status") == "ok",
              str((create_run.get("status"),
                   _step_of(create_run, "write_conf").get("error"))))
        ct = _step_of(create_run, "test")
        check("site_create 报告 nginx_test ok",
              ct.get("status") == "ok" and "配置校验通过" in (ct.get("text") or ""),
              ct.get("error") or "")

        def apply_spec(spec: dict) -> dict:
            return _run_playbook("site_apply", {
                "domain": DOM,
                "spec": json.dumps(spec, ensure_ascii=False,
                                   separators=(",", ":")),
                "site_root": NGX_SITE, "nginx_unit": "nginx",
            }, timeout=180)

        def apply_site(domain: str, spec: dict) -> dict:
            return _run_playbook("site_apply", {
                "domain": domain,
                "spec": json.dumps(spec, ensure_ascii=False,
                                   separators=(",", ":")),
                "site_root": NGX_SITE, "nginx_unit": "nginx",
            }, timeout=180)

        spec_https = {
            "v": 1, "kind": "static", "domain": DOM, "root": f"{WWW}/a",
            "https": {"files": {"cert": cert_path, "key": key_path,
                                "hsts": False}},
        }
        a1 = apply_spec(spec_https)
        check("site_apply 写 HTTPS 成功", a1.get("status") == "ok",
              str((a1.get("status"),
                   _step_of(a1, "write_conf").get("error"))))
        conf = sh(f"cat {SITE_CONF}")
        check("HTTPS 配置两个 server 块", conf.count("server {") == 2,
              f"{conf.count('server {')} 块")
        check("80 块含 ACME location 与 301",
              f"location /.well-known/acme-challenge/ {{ root {ACME_ROOT}; }}"
              in conf
              and "return 301 https://$host$request_uri;" in conf
              and conf.count("listen 80;") == 1,
              conf[:120])
        check("443 块含证书两行 / TLS 参数 / 旧版 http2",
              "listen 443 ssl http2;" in conf
              and "http2 on;" not in conf
              and f"ssl_certificate {cert_path};" in conf
              and f"ssl_certificate_key {key_path};" in conf
              and "ssl_protocols TLSv1.2 TLSv1.3;" in conf
              and "ssl_session_cache shared:SSL:10m;" in conf
              and "ssl_session_timeout 1d;" in conf
              and "ssl_prefer_server_ciphers off;" in conf,
              "")
        check("首次保存没有 HSTS 头", "Strict-Transport-Security" not in conf)
        check("HTTPS 配置保留 WAF include", WAF_LINE in conf,
              next((l.strip() for l in conf.splitlines() if "include" in l), ""))
        at = _step_of(a1, "test")
        check("site_apply 报告 nginx_test ok",
              at.get("status") == "ok"
              and "配置校验通过" in (at.get("text") or ""),
              at.get("error") or "")
        new_ngx = sh(f"tail -n +{ngx_mark + 1} {NGINX_LOG}")
        check("本段 nginx -t 由假 nginx 执行",
              any(l.strip() == "-t" for l in new_ngx.splitlines()),
              f"{len(new_ngx.splitlines())} 次调用")
        check("reload 由假 systemctl 模拟（未碰宿主）",
              "reload nginx" in sh(f"cat {M16_SYSLOG} 2>/dev/null"),
              "假 systemctl 记录")
        waf = api("GET", "/waf")
        protected = ((waf.get("coverage") or {}).get("protected")) or []
        check("WAF coverage 仍包含本段站点", DOM in protected,
              ",".join(protected[:8]))
        up_now = next((x for x in (api("GET", "/certs").get("items") or [])
                       if x.get("id") == upload_id), {})
        check("站点引用后 in_use_by 出现域名",
              up_now.get("in_use_by") == [DOM], str(up_now.get("in_use_by")))

        # ---- 3. 日志 ----
        put(f"{M}/genlog.py", M16_GENLOG)
        sh(f"python3 {M}/genlog.py {LOG_DIR}/{DOM}.access.log 300 "
           f"zaobot-smoke-line")
        expect_lines = [f"zaobot-smoke-line {i:04d}" for i in range(281, 301)]
        expect_text = "\n".join(expect_lines) + "\n"
        expect_size = sum(len(f"zaobot-smoke-line {i:04d}\n")
                          for i in range(1, 301))
        l_code, tail = _api_query(
            f"/api/sites/{DOM}/logs?kind=access&lines=20")
        check("日志尾读最后 20 行 / size / rotated_size",
              l_code == 200 and tail.get("text") == expect_text
              and tail.get("size") == expect_size
              and tail.get("rotated_size") == 0,
              f"HTTP {l_code} size={tail.get('size')}")
        e_code, empty = _api_query(
            f"/api/sites/{DOM}/logs?kind=error&lines=50")
        check("错误日志空态 text/size/rotated_size",
              e_code == 200 and empty.get("text") == ""
              and empty.get("size") == 0 and empty.get("rotated_size") == 0,
              f"HTTP {e_code}")
        c_code, c_doc = api_http("POST", f"/sites/{DOM}/logs/clear", {
            "kind": "access", "confirm": "zaobot-smoke-wrong.test"})
        check("清日志 confirm 不符 400 且文件未截断",
              c_code == 400
              and sh(f"stat -c %s {LOG_DIR}/{DOM}.access.log").strip()
              == str(expect_size),
              f"HTTP {c_code}")
        c_doc = api("POST", f"/sites/{DOM}/logs/clear",
                    {"kind": "access", "confirm": DOM})
        check("清日志后文件 0 字节",
              c_doc.get("ok") is True
              and sh(f"stat -c %s {LOG_DIR}/{DOM}.access.log").strip() == "0")
        sh(f"python3 {M}/genlog.py {LOG_DIR}/{DOM}.access.log 50000 "
           f"zaobot-smoke-big-line")
        big_size = sum(len(f"zaobot-smoke-big-line {i:04d}\n")
                       for i in range(1, 50001))
        b_code, big = _api_query(
            f"/api/sites/{DOM}/logs?kind=access&lines=2000")
        big_text = big.get("text") or ""
        big_lines = big_text.splitlines()
        check("1MB 日志只读尾部（≤512KB，且首行完整）",
              b_code == 200 and big.get("size") == big_size
              and len(big_text.encode()) <= 512 * 1024
              and bool(big_lines)
              and big_lines[-1] == "zaobot-smoke-big-line 50000"
              and all(l.startswith("zaobot-smoke-big-line ")
                      for l in big_lines),
              f"HTTP {b_code} text={len(big_text.encode())}B "
              f"size={big.get('size')}")

        # ---- 3b. 片段 ----
        snip_content = "add_header X-ZaoBot-Smoke-M16 ok;\n"
        w_doc = api("PUT", f"/snippets/{SNIP}", {"content": snip_content, "password": PASS})
        check("片段新建 / 写入成功", w_doc.get("ok") is True, str(w_doc))
        got = api("GET", f"/snippets/{SNIP}")
        check("片段读回内容一致", got.get("content") == snip_content)
        sentry = next((x for x in (api("GET", "/snippets").get("items") or [])
                       if x.get("name") == SNIP), {})
        check("片段列表字段 name/bytes/modified_at/used_by",
              sentry.get("name") == SNIP
              and sentry.get("bytes") == len(snip_content.encode())
              and isinstance(sentry.get("modified_at"), int)
              and sentry.get("used_by") == [],
              str(sentry))
        spec_snip = copy.deepcopy(spec_https)
        spec_snip["snippets"] = [SNIP]
        a2 = apply_spec(spec_snip)
        check("站点引用片段后 apply 成功", a2.get("status") == "ok",
              str((a2.get("status"),
                   _step_of(a2, "write_conf").get("error"))))
        conf = sh(f"cat {SITE_CONF}")
        check("配置含片段 include",
              f"include {NGX_SITE}/snippets/{SNIP}.conf;" in conf)
        sentry = next((x for x in (api("GET", "/snippets").get("items") or [])
                       if x.get("name") == SNIP), {})
        check("片段 used_by 是站点域名",
              sentry.get("used_by") == [DOM], str(sentry.get("used_by")))
        sd_code, sd_doc = api_http("DELETE", f"/snippets/{SNIP}",
                                   {"confirm": SNIP, "password": PASS})
        check("被引用片段删除 400 并列出站点",
              sd_code == 400 and DOM in (sd_doc.get("error") or ""),
              f"HTTP {sd_code} {sd_doc.get('error', '')}")

        # ---- 4. 备份 / 恢复 ----
        b_doc = api("POST", f"/sites/{DOM}/backups")
        b_run = b_doc.get("run") or {}
        check("POST backups 执行成功", b_run.get("status") == "ok",
              str((b_run.get("status"),
                   _step_of(b_run, "backup").get("error"))))
        bitems = api("GET", f"/sites/{DOM}/backups").get("items") or []
        check("备份列表字段 file/bytes/created_at",
              bool(bitems) and all(
                  isinstance(x.get("file"), str)
                  and isinstance(x.get("bytes"), int)
                  and isinstance(x.get("created_at"), int)
                  for x in bitems),
              str(bitems[:1]))
        bfile = bitems[0].get("file") if bitems else ""
        if bfile:
            tarlist = sh(f"tar tzf {BACKUP_DIR}/{bfile} 2>/dev/null").splitlines()
        else:
            tarlist = []
        norm = lambda s: s[2:] if s.startswith("./") else s
        check("tar 只含站点配置与被引用片段",
              sorted(norm(x) for x in tarlist if x.strip())
              == sorted([f"sites-available/{DOM}.conf",
                         f"snippets/{SNIP}.conf"]),
              ",".join(tarlist))
        spec_hsts = copy.deepcopy(spec_snip)
        spec_hsts["https"]["files"]["hsts"] = True
        a3 = apply_spec(spec_hsts)
        conf = sh(f"cat {SITE_CONF}")
        check("HSTS 再保存写入 Strict-Transport-Security",
              a3.get("status") == "ok"
              and 'add_header Strict-Transport-Security "max-age=31536000" '
                  "always;" in conf,
              str(a3.get("status")))
        r_code, r_doc = api_http("POST", f"/sites/{DOM}/restore",
                                 {"file": bfile, "password": PASS}, timeout=240)
        r_run = r_doc.get("run") or {}
        order = [s.get("id") for s in (r_run.get("report") or [])]
        check("restore 200 且步骤顺序 restore→test→reload→verify",
              r_code == 200 and r_run.get("status") == "ok"
              and order == ["restore", "test", "reload", "verify"],
              f"HTTP {r_code} {order}")
        check("restore 报告 nginx_test ok",
              _step_of(r_run, "test").get("status") == "ok",
              _step_of(r_run, "test").get("error") or "")
        conf = sh(f"cat {SITE_CONF}")
        check("恢复后 HSTS 回滚", "Strict-Transport-Security" not in conf)
        pre = sh(f"ls -1 {BACKUP_DIR}/{DOM}-*-pre-restore.tar.gz "
                 f"2>/dev/null | tail -1").strip()
        check("pre-restore 备份存在",
              bool(pre) and sh(f"test -f {pre} && echo y").strip() == "y", pre)
        pre_hsts = sh(f"tar -xOzf {pre} sites-available/{DOM}.conf 2>/dev/null "
                      f"| grep -c 'Strict-Transport-Security' || true") if pre else "0"
        check("pre-restore 里是改过 HSTS 的配置",
              pre_hsts.strip().isdigit() and int(pre_hsts.strip()) >= 1,
              pre_hsts.strip())
        bd_code, _ = api_http("DELETE", f"/sites/{DOM}/backups/{bfile}",
                              {"confirm": "wrong.tar.gz"})
        check("删除备份 confirm 不符 400 且文件仍在",
              bd_code == 400
              and sh(f"test -f {BACKUP_DIR}/{bfile} && echo y").strip() == "y",
              str(bd_code))
        del_doc = api("DELETE", f"/sites/{DOM}/backups/{bfile}",
                      {"confirm": bfile})
        check("删除备份成功且文件消失",
              del_doc.get("ok") is True
              and sh(f"test -f {BACKUP_DIR}/{bfile} && echo y || echo n"
                     ).strip() == "n",
              str(del_doc))

        # ---- 清空证书回纯 HTTP，移除片段引用 ----
        spec_http = {"v": 1, "kind": "static", "domain": DOM,
                     "root": f"{WWW}/a"}
        a4 = apply_spec(spec_http)
        conf = sh(f"cat {SITE_CONF}")
        check("清空证书回纯 HTTP",
              a4.get("status") == "ok"
              and "listen 443" not in conf
              and "ssl_certificate " not in conf
              and "listen 80;" in conf,
              str(a4.get("status")))
        check("纯 HTTP 仍有 ACME location 与 WAF include",
              f"location /.well-known/acme-challenge/ {{ root {ACME_ROOT}; }}"
              in conf and WAF_LINE in conf)
        up_now = next((x for x in (api("GET", "/certs").get("items") or [])
                       if x.get("id") == upload_id), {})
        check("清空证书后 in_use_by 为空",
              up_now.get("in_use_by") == [], str(up_now.get("in_use_by")))
        bs_code, _ = api_http("DELETE", f"/snippets/{SNIP}",
                              {"confirm": "wrong", "password": PASS})
        check("片段删除 confirm 不符 400",
              bs_code == 400
              and sh(f"test -f {SNIP_DIR}/{SNIP}.conf && echo y").strip() == "y",
              str(bs_code))
        sd_doc = api("DELETE", f"/snippets/{SNIP}", {"confirm": SNIP, "password": PASS})
        check("移除引用后片段删除成功",
              sd_doc.get("ok") is True
              and sh(f"test -e {SNIP_DIR}/{SNIP}.conf && echo y || echo n"
                     ).strip() == "n",
              str(sd_doc))
        cert_dir = cert_path.rsplit("/", 1)[0] if cert_path else ""
        cd_code, cd_doc = api_http("DELETE", f"/certs/{upload_id}")
        check("删除 upload 证书：记录与沙箱目录都消失",
              cd_code == 200 and cd_doc.get("ok") is True
              and (not cert_dir
                   or sh(f"test -d {cert_dir} && echo y || echo n"
                         ).strip() == "n"),
              f"HTTP {cd_code} {cert_dir}")
        check("证书库已无本段记录",
              not any(x.get("id") == upload_id for x in
                      (api("GET", "/certs").get("items") or [])))

        # ---- 审计 ----
        audit_items = api("GET", "/audit?limit=200").get("items") or []
        acts = [(x.get("action") or "", x.get("detail") or "")
                for x in audit_items]
        check("清日志审计 site_log_clear",
              any(a == "site_log_clear" and DOM in d for a, d in acts))
        check("片段写审计 detail=snippet:<name>",
              any(a == "file_write" and d == f"snippet:{SNIP}" for a, d in acts))
        check("片段删审计 detail=snippet:<name>",
              any(a == "file_delete" and d == f"snippet:{SNIP}"
                  for a, d in acts))
        check("证书审计含 cert_upload/cert_path/cert_delete",
              {a for a, _ in acts} >= {"cert_upload", "cert_path",
                                       "cert_delete"},
              str(sorted({a for a, _ in acts})[:8]))

        # ---- 4b. 保留 10 份 / 路径穿越 / 恢复失败 ----
        sh(f"rm -f {BACKUP_DIR}/{DOM}-*.tar.gz")
        ok_n = 0
        for _ in range(11):
            doc = api("POST", f"/sites/{DOM}/backups")
            if (doc.get("run") or {}).get("status") == "ok":
                ok_n += 1
        check("连续 11 次备份都成功", ok_n == 11, f"{ok_n}/11")
        kept_items = api("GET", f"/sites/{DOM}/backups").get("items") or []
        disk_kept = int(sh(f"ls -1 {BACKUP_DIR}/{DOM}-*.tar.gz 2>/dev/null "
                           f"| wc -l").strip() or "0")
        check("连续 11 次备份只留 10 份",
              len(kept_items) == 10 and disk_kept == 10,
              f"api={len(kept_items)} disk={disk_kept}")
        t_code, t_doc = api_http("POST", f"/sites/{DOM}/restore",
                                 {"file": "../evil.tar.gz", "password": PASS})
        check("恢复路径穿越 ../evil.tar.gz 400",
              t_code == 400
              and "合法备份文件名" in (t_doc.get("error") or ""),
              f"HTTP {t_code} {t_doc.get('error', '')}")
        bad_name = f"{DOM}-20261122-235959-badsite.tar.gz"
        sh(f"mkdir -p {M}/badtar/snippets && "
           f"printf 'add_header X-Bad 1;\\n' > "
           f"{M}/badtar/snippets/zaobot-smoke-m16-other.conf && "
           f"tar -czf {BACKUP_DIR}/{bad_name} -C {M}/badtar "
           f"snippets/zaobot-smoke-m16-other.conf")
        f_code, f_doc = api_http("POST", f"/sites/{DOM}/restore",
                                 {"file": bad_name, "password": PASS}, timeout=240)
        f_run = f_doc.get("run") or {}
        f_err = _step_of(f_run, "restore").get("error") or ""
        check("缺站点配置的恢复 400 + run",
              f_code == 400 and f_run.get("status") == "failed"
              and f"备份里没有 sites-available/{DOM}.conf" in f_err,
              f"HTTP {f_code} {f_err[:120]}")
        check("恢复失败报告给出 pre-restore", "-pre-restore" in f_err,
              f_err[-160:])
        pre2 = sh(f"ls -1 {BACKUP_DIR}/{DOM}-*-pre-restore.tar.gz "
                  f"2>/dev/null | tail -1").strip()
        check("失败恢复也留下 pre-restore 文件",
              bool(pre2)
              and sh(f"test -f {pre2} && echo y").strip() == "y", pre2)

        # ---- 3c. 维护轮转（第二个实例）----
        if rot_up:
            rot_size = ""
            deadline = time.time() + 80
            while time.time() < deadline:
                rot_size = sh(f"stat -c %s {ROT_LOG}.1 2>/dev/null "
                              f"|| echo 0").strip()
                if rot_size.isdigit() and int(rot_size) == 51 * 1024 * 1024:
                    break
                time.sleep(1)
            new_size = sh(f"stat -c %s {ROT_LOG} 2>/dev/null "
                          f"|| echo missing").strip()
            check("51MB 稀疏日志轮转为 .1 且新 .log 为空",
                  rot_size.isdigit()
                  and int(rot_size) == 51 * 1024 * 1024
                  and new_size == "0",
                  f".1={rot_size} .log={new_size} "
                  f"waited={time.time() - rot_started:.0f}s")
        else:
            check("51MB 稀疏日志轮转为 .1 且新 .log 为空", False,
                  "轮转实例没有启动")
        if ROT_PORT:
            ssh(f"pkill -f '[p]anel --data-dir {ROT}' 2>/dev/null; true")
            closed, line = _wait_port_closed(int(ROT_PORT), timeout=10)
            check("轮转实例已停止、端口释放", closed, line)
            ssh(f"rm -rf {ROT}")

        # ---- 5. Pebble ACME ----
        pebble_ready = _docker_image_present("letsencrypt/pebble:latest")
        if not pebble_ready:
            pcode, _, perr = ssh(
                "timeout 600 docker pull letsencrypt/pebble:latest",
                timeout=620)
            if pcode != 0:
                pcode, _, perr = ssh(
                    "timeout 600 docker pull "
                    "ghcr.io/letsencrypt/pebble:latest && "
                    "docker tag ghcr.io/letsencrypt/pebble:latest "
                    "letsencrypt/pebble:latest", timeout=620)
            pebble_ready = pcode == 0
            check("Pebble 镜像可用", pebble_ready, _one_line(perr))
        else:
            check("Pebble 镜像可用（已存在）", True,
                  "letsencrypt/pebble:latest")
        certbot_ready = _docker_image_present("certbot/certbot:latest")
        if not certbot_ready:
            ccode, _, cerr = ssh(
                "timeout 600 docker pull certbot/certbot:latest",
                timeout=620)
            certbot_ready = ccode == 0
            check("certbot 镜像可用", certbot_ready, _one_line(cerr))
        else:
            check("certbot 镜像可用（已存在）", True, "certbot/certbot:latest")
        ssh(f"docker rm -f {PEBBLE} >/dev/null 2>&1 || true")
        if pebble_ready:
            ssh(f"docker run -d --name {PEBBLE} -p 14000:14000 -p 5002:5002 "
                f"-e PEBBLE_VA_ALWAYS_VALID=1 -e PEBBLE_VA_NOSLEEP=1 "
                f"letsencrypt/pebble:latest")
        pebble_up = False
        if pebble_ready:
            for _ in range(80):
                pcode, pout = curl(
                    "-ks -o /dev/null -w '%{http_code}' "
                    "https://127.0.0.1:14000/dir")
                if pcode == 0 and pout.strip() == "200":
                    pebble_up = True
                    break
                time.sleep(0.25)
        check("Pebble 已监听 14000（/dir 200）", pebble_up)
        bundle = f"{M}/pebble.minica.pem"
        if pebble_up:
            bcode, _, berr = ssh(
                f"docker cp {PEBBLE}:/test/certs/pebble.minica.pem {bundle} "
                f"&& chmod 644 {bundle}")
            check("Pebble 自签根已取到沙箱",
                  bcode == 0
                  and sh(f"test -f {bundle} && echo y").strip() == "y",
                  _one_line(berr))
        else:
            check("Pebble 自签根已取到沙箱", False, "Pebble 未启动")

        acme_create = _run_playbook("site_create", {
            "domain": ACME_DOM, "kind": "static", "root": f"{WWW}/a",
            "site_root": NGX_SITE, "nginx_unit": "nginx",
        }, timeout=180)
        check("ACME 站点 site_create 成功",
              acme_create.get("status") == "ok",
              str((acme_create.get("status"),
                   _step_of(acme_create, "write_conf").get("error"))))
        acme_conf = sh(f"cat {ACME_CONF}")
        check("ACME 站点配置含验证路径",
              f"location /.well-known/acme-challenge/ {{ root {ACME_ROOT}; }}"
              in acme_conf, acme_conf[:100])

        put(f"{FAKEBIN}/certbot", M16_CERTBOT_SHIM.replace("__M__", M))
        ssh(f"chmod +x {FAKEBIN}/certbot && rm -f {M}/certbot-calls.log")
        issue_run = _run_playbook("cert_issue", {
            "domain": ACME_DOM, "webroot": ACME_ROOT, "email": "",
            "staging": False,
            "server": "https://127.0.0.1:14000/dir",
            "ca_bundle": bundle,
        }, timeout=300)
        issue_step = _step_of(issue_run, "issue")
        check("cert_issue 剧本成功", issue_run.get("status") == "ok",
              str((issue_run.get("status"), issue_step.get("error"))))
        check("cert_issue 报告证书已签发",
              "证书已签发" in (issue_step.get("text") or ""),
              (issue_step.get("text") or "")[:120])
        live = f"{M}/certbot/live/{ACME_DOM}"
        check("Pebble 签发的 live 两文件存在",
              sh(f"test -f {live}/fullchain.pem && "
                 f"test -f {live}/privkey.pem && echo y").strip() == "y"
              and sh(f"test -L {live}/fullchain.pem && echo y"
                     ).strip() == "y",
              live)
        san = sh(f"openssl x509 -in {live}/fullchain.pem -noout "
                 f"-ext subjectAltName 2>&1")
        check("签发证书的 SAN 是站点域名",
              f"DNS:{ACME_DOM}" in san, san.strip()[:100])
        calls = sh(f"cat {M}/certbot-calls.log 2>/dev/null")
        check("cert_issue 把 server/ca_bundle 传给 certbot",
              "--server https://127.0.0.1:14000/dir" in calls
              and f"bundle: {bundle}" in calls,
              " | ".join(calls.splitlines()[:2]))

        # 5b. 接口走沙箱参数：server/ca_bundle 透传，live 根随 config_dir。
        # 用独立目录而不是上面 cert_issue 的 $M/certbot：一来真走一遍签发
        # （复用同域名旧 lineage 时 certbot 会跳过续期），二来证明接口读取
        # 的不是写死的 /etc/letsencrypt/live。
        acme_config = f"{M}/acme-config"
        sh(f"rm -rf {acme_config}")
        acme_code, acme_doc = api_http("POST", "/certs/acme", {
            "domain": ACME_DOM,
            "staging": False,
            "server": "https://127.0.0.1:14000/dir",
            "ca_bundle": bundle,
            "config_dir": acme_config,
            "password": PASS,
        }, timeout=300)
        acme_item = acme_doc.get("item") or {}
        acme_run = acme_doc.get("run") or {}
        acme_id = acme_item.get("id") or ""
        # C2b 负向：证书专用入口缺密码/错密码都在 start_run 前被拒绝。
        no_pw_code, no_pw = api_http("POST", "/certs/acme", {
            "domain": ACME_DOM, "staging": False,
            "server": "https://127.0.0.1:14000/dir",
            "ca_bundle": bundle, "config_dir": acme_config,
        }, timeout=60)
        check("证书签发缺密码 400 reauth_required",
              no_pw_code == 400 and no_pw.get("code") == "reauth_required",
              f"{no_pw_code} {no_pw.get('code')}")
        bad_pw_code, bad_pw = api_http("POST", "/certs/acme", {
            "domain": ACME_DOM, "staging": False,
            "server": "https://127.0.0.1:14000/dir",
            "ca_bundle": bundle, "config_dir": acme_config,
            "password": "Definitely-Wrong-1",
        }, timeout=60)
        check("证书签发错密码 400 reauth_failed",
              bad_pw_code == 400 and bad_pw.get("code") == "reauth_failed",
              f"{bad_pw_code} {bad_pw.get('code')}")
        acme_live = f"{acme_config}/live/{ACME_DOM}"
        acme_cert = f"{acme_live}/fullchain.pem"
        acme_key = f"{acme_live}/privkey.pem"
        check("POST /certs/acme 200 且返回 item/run",
              acme_code == 200 and bool(acme_id)
              and acme_run.get("status") == "ok",
              f"HTTP {acme_code} {acme_doc.get('error', '')}")
        check("ACME 项 source=acme 且路径在 config_dir/live/<domain>",
              acme_item.get("source") == "acme"
              and acme_item.get("cert_path") == acme_cert
              and acme_item.get("key_path") == acme_key,
              f"{acme_item.get('cert_path')} | {acme_item.get('key_path')}")
        check("ACME live 两文件存在（fullchain 为软链）",
              sh(f"test -f {acme_cert} && test -f {acme_key} && echo y"
                 ).strip() == "y"
              and sh(f"test -L {acme_cert} && echo y").strip() == "y",
              acme_live)
        acme_san = sh(f"openssl x509 -in {acme_cert} -noout "
                      f"-ext subjectAltName 2>&1")
        check("ACME 证书 SAN 含站点域名",
              f"DNS:{ACME_DOM}" in acme_san, acme_san.strip()[:100])

        acme_now = next((x for x in (api("GET", "/certs").get("items") or [])
                         if x.get("id") == acme_id), {})
        check("证书库出现 acme 行且 usable/days_left 正常",
              acme_now.get("source") == "acme"
              and acme_now.get("usable") is True
              and isinstance(acme_now.get("days_left"), int)
              and acme_now.get("in_use_by") == [],
              str({k: acme_now.get(k)
                   for k in ("source", "usable", "days_left", "in_use_by")}))

        # 绑定到 ACME 站点（此前一直是纯 HTTP），引用关系必须即时出现。
        spec_acme_bind = {
            "v": 1, "kind": "static", "domain": ACME_DOM, "root": f"{WWW}/a",
            "https": {"files": {"cert": acme_cert, "key": acme_key,
                                "hsts": False}},
        }
        bind = apply_site(ACME_DOM, spec_acme_bind)
        check("ACME 站点绑定证书 site_apply 成功",
              bind.get("status") == "ok",
              str((bind.get("status"),
                   _step_of(bind, "write_conf").get("error"))))
        acme_conf_now = sh(f"cat {ACME_CONF}")
        check("ACME 站点 443 使用 certbot live 路径",
              f"ssl_certificate {acme_cert};" in acme_conf_now
              and f"ssl_certificate_key {acme_key};" in acme_conf_now,
              acme_conf_now[:120])
        acme_now = next((x for x in (api("GET", "/certs").get("items") or [])
                         if x.get("id") == acme_id), {})
        check("绑定后 in_use_by 含站点域名",
              ACME_DOM in (acme_now.get("in_use_by") or []),
              str(acme_now.get("in_use_by")))

        # 解绑回纯 HTTP，再删记录：live 文件必须原样保留。
        spec_acme_http = {"v": 1, "kind": "static", "domain": ACME_DOM,
                          "root": f"{WWW}/a"}
        unbind = apply_site(ACME_DOM, spec_acme_http)
        acme_conf_now = sh(f"cat {ACME_CONF}")
        check("ACME 站点恢复纯 HTTP",
              unbind.get("status") == "ok"
              and "listen 443" not in acme_conf_now
              and "ssl_certificate " not in acme_conf_now
              and "listen 80;" in acme_conf_now,
              str(unbind.get("status")))
        acme_now = next((x for x in (api("GET", "/certs").get("items") or [])
                         if x.get("id") == acme_id), {})
        check("解绑后 in_use_by 为空",
              acme_now.get("in_use_by") == [], str(acme_now.get("in_use_by")))
        ad_code, ad_doc = api_http("DELETE", f"/certs/{acme_id}")
        check("删除 acme 记录 200 且只删记录",
              ad_code == 200 and ad_doc.get("ok") is True
              and sh(f"test -f {acme_cert} && test -f {acme_key} && echo y"
                     ).strip() == "y",
              f"HTTP {ad_code}")
        check("acme 记录已从列表消失",
              acme_id not in {x.get("id") for x in
                              (api("GET", "/certs").get("items") or [])})
        calls = sh(f"cat {M}/certbot-calls.log 2>/dev/null")
        check("所有 certbot 执行都只指向 Pebble",
              "exec:" in calls
              and "acme-v02.api.letsencrypt.org" not in calls
              and "acme-staging" not in calls,
              f"{calls.count('exec:')} 次执行")
    finally:
        # 假二进制 / 容器 / 第二个实例 / 全部沙箱对象，按名字清理。
        ssh(f"rm -f {FAKEBIN}/systemctl {FAKEBIN}/certbot")
        ssh(f"docker rm -f {PEBBLE} >/dev/null 2>&1 || true")
        ssh("for n in $(docker ps -a --format '{{.Names}}' | "
            "grep '^zaobot-smoke-m16-certbot-' || true); do "
            "docker rm -f \"$n\" >/dev/null 2>&1 || true; done")
        ssh(f"pkill -f '[p]anel --data-dir {ROT}' 2>/dev/null; true")
        if ROT_PORT:
            try:
                _wait_port_closed(int(ROT_PORT), timeout=8)
            except Exception:
                pass
        ssh(f"rm -rf {M} {ACME_ROOT}; "
            f"rm -f {NGX_SITE}/sites-available/{DOM}.conf* "
            f"{NGX_SITE}/sites-available/{ACME_DOM}.conf* "
            f"{NGX_SITE}/sites-enabled/{DOM}.conf "
            f"{NGX_SITE}/sites-enabled/{ACME_DOM}.conf "
            f"{LOG_DIR}/{DOM}.* {LOG_DIR}/{ACME_DOM}.* "
            f"{SNIP_DIR}/{SNIP}.conf "
            f"{BACKUP_DIR}/{DOM}-*.tar.gz; true")
        host_after = host_nginx_snapshot()
        host_sha_after = host_sha()
        check("M16 站点/日志/片段/备份零残留",
              sh(f"ls -1 {NGX_SITE}/sites-available/{DOM}.conf* "
                 f"{NGX_SITE}/sites-enabled/{DOM}.conf "
                 f"{LOG_DIR}/{DOM}.* {SNIP_DIR}/{SNIP}.conf "
                 f"2>/dev/null | wc -l").strip() == "0"
              and sh(f"ls -1 {BACKUP_DIR}/{DOM}-*.tar.gz 2>/dev/null "
                     f"| wc -l").strip() == "0")
        check("Pebble / certbot 容器已删除",
              PEBBLE not in _docker_names())
        left_prefix = sorted(n for n in _docker_names()
                             if n.startswith(CONTAINER_PREFIX))
        check("本段前后 zaobot-smoke- 容器集合一致",
              left_prefix == smoke_before, ",".join(left_prefix))
        others_after = sorted(n for n in _docker_names()
                              if not n.startswith(CONTAINER_PREFIX))
        check("本段前后非前缀容器集合一致",
              others_after == others_before, f"{len(others_after)} 个")
        check("本段前后宿主 nginx 快照一致",
              host_before == host_after, f"{len(host_before)} 行")
        check("本段前后宿主 nginx 文件 sha256 一致",
              host_sha_before == host_sha_after,
              f"{len(host_sha_before.splitlines())} 个文件")
        le_after = sh("test -e /etc/letsencrypt && echo y || echo n").strip()
        check("宿主 /etc/letsencrypt 不存在或未变",
              le_after == le_before, f"{le_before} → {le_after}")
        check("宿主 /etc/letsencrypt/live 不含本段域名",
              sh(f"test -e /etc/letsencrypt/live/{ACME_DOM} "
                 f"&& echo y || echo n").strip() == "n")


# ---------------------------------------------------------------------------
# 第 25 段（M17-06）：数据库链路。
#
# 两个一次性 Docker 实例：MariaDB 11（33061 起）与 PostgreSQL 16（54321 起），
# 端口只发布到 127.0.0.1。收尾在 finally 里删容器与连接、保留镜像。
#
# FRF 上没有 psql / pg_dump / pg_restore（也没有本机 PG），而产品是用宿主 PATH
# 找客户端的。这里在 FAKEBIN 里放三个薄包装：用 `docker run --rm --network host`
# 调 postgres:16 镜像里的同名客户端，连接 127.0.0.1 上发布的端口。真实客户端
# 打真实服务端，只是客户端在容器里；PGPASSFILE 传的是**路径**，口令仍在临时
# 文件里，不进 argv。MySQL 客户端宿主就有（/usr/bin/mysql），不需要包装。
# ---------------------------------------------------------------------------

DB_SHIM = '''#!/bin/sh
set -eu
dir=""
if [ -n "${__ENV__:-}" ]; then
  dir=$(dirname "$__ENV__")
fi
if [ -n "$dir" ]; then
  exec docker run --rm -i --network host -u 0 \
    -v "__DIR__:__DIR__" -v "$dir:$dir:ro" \
    -e "__ENV__=$__ENV__" postgres:16 __BIN__ "$@"
fi
exec docker run --rm -i --network host -u 0 \
  -v "__DIR__:__DIR__" postgres:16 __BIN__ "$@"
'''


def _db_free_port(base: int) -> int:
    """从 base 起找一个 127.0.0.1 上没人监听的端口（容器只发回环）。"""
    for port in range(base, base + 200):
        n = ssh(f"ss -ltn 2>/dev/null | grep -c ':{port} ' || true")[1].strip()
        if n == "0":
            return port
    raise RuntimeError(f"{base}-{base + 199} 没有空闲端口")


def _db_ready(name: str, probe: str, timeout: float = 60.0) -> tuple[bool, str]:
    """容器内探针循环到成功；超时返回最后一次输出。"""
    deadline = time.time() + timeout
    last = ""
    while True:
        code, out, err = ssh(f"docker exec {name} sh -c '{probe}' 2>&1", timeout=30)
        raw = (out or err).strip()
        last = raw.splitlines()[-1] if raw else ""
        if code == 0:
            return True, last
        if time.time() >= deadline:
            return False, last
        time.sleep(0.5)


def _db_host_dirs() -> str:
    """宿主数据库数据目录的 mtime 快照；不存在的目录也记下来。"""
    _, out, _ = ssh(
        'for d in /var/lib/mysql /var/lib/postgresql; do '
        'if test -e "$d"; then stat -c "%n %Y" "$d"; else echo "$d absent"; fi; done')
    return out.strip()


def _section_m17_db() -> None:
    """25：M17 数据库链路（Docker MariaDB / PostgreSQL，真实实例与真实客户端）。

    清单 → 连接/探测/错误分类 → Agent database_list 与 propose 拒绝 →
    MySQL / PostgreSQL 两个生命周期（建库/用户/授权/导出/删库/恢复）→
    备份删除新接口 → 清理。所有对象带 zaobot-smoke- 前缀，容器收尾必删、
    镜像保留；宿主 /var/lib/{mysql,postgresql} 只取 mtime 快照。
    """
    section(25, "M17 数据库链路（Docker MariaDB / PostgreSQL）")
    MYSQL = "zaobot-smoke-db-mysql"
    PG = "zaobot-smoke-db-pg"
    MYSQL_DB = "smoke_db_mysql"
    MYSQL_USER = "smoke_user_mysql"
    PG_DB = "smoke_db_pg"
    PG_USER = "smoke_user_pg"
    MYSQL_ROOT_PW = uuid.uuid4().hex
    PG_ROOT_PW = uuid.uuid4().hex
    MYSQL_USER_PW = "Sm0ke" + uuid.uuid4().hex[:16]
    PG_USER_PW = "Sm0ke" + uuid.uuid4().hex[:16]
    PROPOSE_SECRET = "SmokePropose" + "Sentinel17"
    ROW = "smoke-row-" + uuid.uuid4().hex[:10]
    EXTRA_ROW = "smoke-extra-" + uuid.uuid4().hex[:10]
    MYSQL_DUMP = f"{MYSQL_DB}-m17.sql"
    PG_DUMP = f"{PG_DB}-m17.dump"
    BACKUP_MYSQL_DIR = f"{DIR}/backups/db/mysql"
    BACKUP_PG_DIR = f"{DIR}/backups/db/postgres"
    SEED_DIR = f"{DIR}/m17"
    conn_ids: list[str] = []
    t_start = time.time()
    t_ready = 0.0

    def sh(cmd: str, timeout: int = 120) -> str:
        return ssh(cmd, timeout=timeout)[1]

    def mysql_scalar(sql: str) -> tuple[int, str]:
        code, out, err = ssh(
            f"docker exec {MYSQL} sh -c 'MYSQL_PWD=\"$MARIADB_ROOT_PASSWORD\" "
            f"mariadb -uroot -N -B {MYSQL_DB} -e \"{sql}\"' 2>&1")
        return code, out.strip()

    def pg_scalar(sql: str) -> tuple[int, str]:
        code, out, err = ssh(
            f"docker exec {PG} psql -U postgres -d {PG_DB} -Atc \"{sql}\" 2>&1")
        return code, out.strip()

    def db_delete(conn_id: str, engine: str, database: str, file: str,
                  confirm: str) -> tuple[int, dict]:
        """DELETE 备份。URL 带 &，必须整体加引号（api_http 不引 URL）。"""
        body = json.dumps({"confirm": confirm})
        _, out, err = ssh(
            f"curl -s -m 60 -b {DIR}/c.txt -H 'content-type: application/json' "
            f"-X DELETE -d '{body}' -w '\\n%{{http_code}}' "
            f"'http://127.0.0.1:{PORT}/api/db/{conn_id}/backups/{file}"
            f"?engine={engine}&database={database}'")
        text = out.strip()
        status = 0
        body_text, sep, code_text = text.rpartition("\n")
        if sep and code_text.strip().isdigit():
            status, text = int(code_text.strip()), body_text
        try:
            doc = json.loads(text) if text else {}
        except json.JSONDecodeError:
            doc = {"_raw": text}
        return status, doc

    def run_ok(label: str, pid: str, params: dict, step: str) -> dict:
        run = _run_playbook(pid, params, timeout=180)
        st = _step_of(run, step)
        detail = st.get("error") or st.get("text") or ""
        check(label, run.get("status") == "ok" and st.get("status") == "ok",
              f"{run.get('status')} {detail}"[:180])
        return run

    host_dirs_before = _db_host_dirs()
    shim = (DB_SHIM
            .replace("__ENV__", "PG" + "PASSFILE")
            .replace("__DIR__", DIR))
    for bin_name in ("psql", "pg_dump", "pg_restore"):
        put(f"{FAKEBIN}/{bin_name}", shim.replace("__BIN__", bin_name))
        ssh(f"chmod +x {FAKEBIN}/{bin_name}")
    ssh(f"mkdir -p {SEED_DIR} && docker rm -f {MYSQL} {PG} >/dev/null 2>&1 || true")

    try:
        # ---- 0. 镜像（本地有就不拉；以 docker pull 成功为准） ----
        missing = [ref for ref in ("mariadb:11", "postgres:16")
                   if not _docker_image_present(ref)]
        for ref in missing:
            code, out, err = ssh(f"docker pull {ref}", timeout=900)
            if code != 0:
                print(f"  NOTE  docker pull {ref} 失败："
                      f"{(err or out).strip()[:160]}")
        images_ok = all(_docker_image_present(ref)
                        for ref in ("mariadb:11", "postgres:16"))
        check("镜像 mariadb:11 / postgres:16 可用", images_ok,
              "拉取" if missing else "本地已有")
        if not images_ok:
            return

        # ---- 1. 一次性容器，端口只发 127.0.0.1 ----
        mysql_port = _db_free_port(33061)
        pg_port = _db_free_port(54321)
        m_code, m_out, m_err = ssh(
            f"docker run -d --name {MYSQL} "
            f"-e MARIADB_ROOT_PASSWORD={MYSQL_ROOT_PW} "
            f"-p 127.0.0.1:{mysql_port}:3306 mariadb:11", timeout=120)
        p_code, p_out, p_err = ssh(
            f"docker run -d --name {PG} "
            f"-e POSTGRES_PASSWORD={PG_ROOT_PW} "
            f"-p 127.0.0.1:{pg_port}:5432 postgres:16", timeout=120)
        check("两个数据库容器都在 running",
              m_code == 0 and p_code == 0
              and _docker_state(MYSQL) == "running"
              and _docker_state(PG) == "running",
              f"mysql 127.0.0.1:{mysql_port} pg 127.0.0.1:{pg_port}"
              if m_code == 0 and p_code == 0
              else (m_err or p_err).strip()[:160])

        m_ready, m_last = _db_ready(
            MYSQL, 'mariadb-admin ping -h 127.0.0.1 -uroot '
                   '-p"$MARIADB_ROOT_PASSWORD" --silent')
        p_ready, p_last = _db_ready(
            PG, 'pg_isready -h 127.0.0.1 -U postgres')
        check("MariaDB 60s 内就绪（mariadb-admin ping）", m_ready, m_last[:100])
        check("PostgreSQL 60s 内就绪（pg_isready）", p_ready, p_last[:100])
        t_ready = time.time()
        if not (m_ready and p_ready):
            print(sh(f"docker logs --tail 20 {MYSQL} 2>&1"))
            print(sh(f"docker logs --tail 20 {PG} 2>&1"))
            return

        # ---- 2. 连接、探测与错误分类 ----
        m_code, m_conn = api_http("POST", "/db/connections", {
            "engine": "mysql", "name": "smoke-mysql",
            "host": "127.0.0.1", "port": mysql_port, "username": "root",
            "password": MYSQL_ROOT_PW,
        }, label="db-connection-mysql")
        m_id = (m_conn.get("item") or {}).get("id") or ""
        if m_id:
            conn_ids.append(m_id)
        p_code, p_conn = api_http("POST", "/db/connections", {
            "engine": "postgres", "name": "smoke-pg",
            "host": "127.0.0.1", "port": pg_port, "username": "postgres",
            "password": PG_ROOT_PW,
        }, label="db-connection-pg")
        p_id = (p_conn.get("item") or {}).get("id") or ""
        if p_id:
            conn_ids.append(p_id)
        raw_conn = json.dumps([m_conn, p_conn], ensure_ascii=False)
        check("两个连接创建成功且只回 has_password",
              m_code == 200 and p_code == 200 and bool(m_id) and bool(p_id)
              and (m_conn.get("item") or {}).get("has_password") is True
              and (p_conn.get("item") or {}).get("has_password") is True
              and MYSQL_ROOT_PW not in raw_conn and PG_ROOT_PW not in raw_conn,
              f"{m_code}/{p_code} {m_id or m_conn.get('error')}")
        if not (m_id and p_id):
            return

        mc, mp = api_http("POST", f"/db/connections/{m_id}/probe",
                          label="db-probe-mysql")
        check("MySQL probe 200 且版本非空",
              mc == 200 and bool(mp.get("version")),
              f"{mc} {mp.get('version') or mp.get('error')}")
        pc, pp = api_http("POST", f"/db/connections/{p_id}/probe",
                          label="db-probe-pg")
        check("PostgreSQL probe 200 且版本非空",
              pc == 200 and bool(pp.get("version")),
              f"{pc} {pp.get('version') or pp.get('error')}")

        # 错误口令：503 + kind=auth（认证失败，而不是连不上）。
        _, badpw = api_http("POST", "/db/connections", {
            "engine": "mysql", "name": "smoke-mysql-badpw",
            "host": "127.0.0.1", "port": mysql_port, "username": "root",
            "password": "wrong-" + uuid.uuid4().hex[:12],
        })
        badpw_id = (badpw.get("item") or {}).get("id") or ""
        if badpw_id:
            conn_ids.append(badpw_id)
        bpc, bpd = api_http("POST", f"/db/connections/{badpw_id}/probe")
        check("错误口令 503 kind=auth 且文案是「认证失败」",
              bpc == 503 and bpd.get("kind") == "auth"
              and "认证失败" in (bpd.get("error") or ""),
              f"{bpc} {bpd.get('kind')} {(bpd.get('error') or '')[:40]}")

        # 无效 host（回环上没人监听的端口）：503 + kind=unavailable。
        _, badh = api_http("POST", "/db/connections", {
            "engine": "mysql", "name": "smoke-mysql-badhost",
            "host": "127.0.0.1", "port": 1, "username": "root",
            "password": "",
        })
        badh_id = (badh.get("item") or {}).get("id") or ""
        if badh_id:
            conn_ids.append(badh_id)
        hpc, hpd = api_http("POST", f"/db/connections/{badh_id}/probe")
        check("无效 host probe 503 kind=unavailable 且文案是「不可用/连不上」",
              hpc == 503 and hpd.get("kind") == "unavailable"
              and ("不可用" in (hpd.get("error") or "")
                   or "连不上" in (hpd.get("error") or "")),
              f"{hpc} {hpd.get('kind')} {(hpd.get('error') or '')[:40]}")

        # ---- 3. 只读清单 ----
        mo = api("GET", f"/db/{m_id}/overview", label="db-overview-mysql")
        check("MySQL overview 版本非空、连接数是整数",
              bool(mo.get("version")) and isinstance(mo.get("connections"), int)
              and mo.get("connections", 0) >= 1,
              f"{mo.get('version')} conns={mo.get('connections')}")
        md = api("GET", f"/db/{m_id}/databases", label="db-databases-mysql")
        m_names = {x.get("name") for x in (md.get("items") or [])}
        check("MySQL databases 含系统库 mysql / information_schema",
              {"mysql", "information_schema"} <= m_names,
              ",".join(sorted(x for x in m_names if x))[:120])
        mu = api("GET", f"/db/{m_id}/users", label="db-users-mysql")
        m_users = {x.get("name") for x in (mu.get("items") or [])}
        check("MySQL users 含 root", "root" in m_users,
              ",".join(sorted(x for x in m_users if x))[:120])

        po = api("GET", f"/db/{p_id}/overview", label="db-overview-pg")
        pd = api("GET", f"/db/{p_id}/databases", label="db-databases-pg")
        p_names = {x.get("name") for x in (pd.get("items") or [])}
        pu = api("GET", f"/db/{p_id}/users", label="db-users-pg")
        p_users = {(x.get("name"), x.get("superuser")) for x in (pu.get("items") or [])}
        check("PostgreSQL overview/databases/users 齐全",
              bool(po.get("version"))
              and isinstance(po.get("connections"), int)
              and "postgres" in p_names
              and ("postgres", True) in p_users,
              f"{po.get('version')} dbs={len(p_names)} users={len(p_users)}")

        # ---- 4. MySQL 生命周期（建表插行 → 导出 → 删库删用户 → 重建 → 恢复） ----
        run_ok("db_create smoke_db_mysql 成功", "db_create", {
            "engine": "mysql", "connection": m_id, "database": MYSQL_DB,
            "charset": "utf8mb4",
        }, "create")
        md = api("GET", f"/db/{m_id}/databases")
        check("新建库出现在 databases 清单",
              MYSQL_DB in {x.get("name") for x in (md.get("items") or [])})

        user_run = run_ok("db_user_create 成功（口令走 secret）", "db_user_create", {
            "engine": "mysql", "connection": m_id, "user": MYSQL_USER,
            "host": "localhost", "password": MYSQL_USER_PW,
        }, "create")
        mu = api("GET", f"/db/{m_id}/users")
        check("新用户出现在 users 清单",
              MYSQL_USER in {x.get("name") for x in (mu.get("items") or [])})

        # 哨兵口令：运行记录 / 报告 / 审计三处都搜不到明文。
        rid = user_run.get("id") or ""
        detail = api("GET", f"/runs/{rid}") if rid else {}
        dblob = json.dumps(detail, ensure_ascii=False)
        rblob = json.dumps(user_run, ensure_ascii=False)
        check("运行记录与报告搜不到哨兵口令，params 记 <redacted>",
              bool(rid) and MYSQL_USER_PW not in dblob
              and MYSQL_USER_PW not in rblob
              and "<redacted>" in dblob,
              f"run={rid} bytes={len(dblob)}")
        audit = api("GET", "/audit?limit=200")
        ablob = json.dumps(audit, ensure_ascii=False)
        check("审计接口搜不到哨兵口令且带 <redacted>",
              MYSQL_USER_PW not in ablob and "<redacted>" in ablob,
              f"{len(ablob)} 字节")

        run_ok("db_grant select on smoke_db_mysql 成功", "db_grant", {
            "engine": "mysql", "connection": m_id, "user": MYSQL_USER,
            "host": "localhost", "database": MYSQL_DB, "privileges": "select",
        }, "grant")

        # ---- 4b. 统一来源与应用绑定（ADR-041 / C41-02） ----
        sc, src = api_http("GET", "/db/sources", label="db-sources")
        src_items = src.get("items") or []
        manual = next((s for s in src_items
                       if s.get("id") == f"conn:{m_id}"), {})
        check("GET /db/sources 200 且含 conn:<id> 手工来源",
              sc == 200 and manual.get("origin") == "remote"
              and manual.get("engine") == "mysql"
              and manual.get("connection_id") == m_id,
              f"{sc} {len(src_items)} 个来源")
        check("来源视图不泄漏口令且带 has_password",
              MYSQL_ROOT_PW not in json.dumps(src, ensure_ascii=False)
              and manual.get("has_password") is True)

        binding = {
            "source_id": f"conn:{m_id}", "database": MYSQL_DB,
            "username": MYSQL_USER, "target_kind": "site",
            "target_id": "smoke.example.test", "note": "smoke binding",
        }
        bc, bd = api_http("POST", "/db/bindings", binding,
                          label="db-binding-create")
        bid = (bd.get("item") or {}).get("id") or ""
        check("创建应用绑定 200 且响应不含口令",
              bc == 200 and bool(bid)
              and MYSQL_USER_PW not in json.dumps(bd, ensure_ascii=False),
              f"{bc} {bid or bd.get('error')}")
        dc, dd = api_http("POST", "/db/bindings", binding,
                          label="db-binding-duplicate")
        check("重复绑定 409 且说明已存在",
              dc == 409 and "已存在" in (dd.get("error") or ""),
              f"{dc} {(dd.get('error') or '')[:60]}")
        pc, pd = api_http("PATCH", f"/db/bindings/{bid}",
                          {"target_id": "smoke2.example.test",
                           "note": "smoke binding updated"},
                          label="db-binding-patch")
        check("PATCH 绑定只改目标/备注 200",
              pc == 200
              and (pd.get("item") or {}).get("target_id") == "smoke2.example.test"
              and (pd.get("item") or {}).get("database") == MYSQL_DB,
              f"{pc} {(pd.get('error') or '')[:60]}")
        lc, ld = _api_query(f"/api/db/bindings?source=conn:{m_id}")
        check("按来源过滤能看到 1 条绑定",
              lc == 200 and len(ld.get("items") or []) == 1
              and (ld.get("items") or [{}])[0].get("id") == bid,
              f"{lc} {len(ld.get('items') or [])}")

        # 删除守卫：有绑定的库/用户被 409 拒绝，解除后可继续。
        gd_body = {"params": {"engine": "mysql", "connection": m_id,
                              "database": MYSQL_DB}, "password": PASS}
        gc, gd = api_http("POST", "/playbooks/db_drop/run", gd_body,
                          label="db-drop-guard")
        check("有绑定的库 db_drop 被 409 拒绝",
              gc == 409 and "仍有 1 个应用绑定" in (gd.get("error") or ""),
              f"{gc} {(gd.get('error') or '')[:60]}")
        gu_body = {"params": {"engine": "mysql", "connection": m_id,
                              "user": MYSQL_USER, "host": "localhost"},
                   "password": PASS}
        uc, ud = api_http("POST", "/playbooks/db_user_drop/run", gu_body,
                          label="db-user-drop-guard")
        check("有绑定的用户 db_user_drop 被 409 拒绝",
              uc == 409 and "还有 1 个数据库绑定" in (ud.get("error") or ""),
              f"{uc} {(ud.get('error') or '')[:60]}")
        xc, xd = api_http("DELETE", f"/db/bindings/{bid}",
                          label="db-binding-delete")
        check("解除绑定 200", xc == 200 and xd.get("ok") is True,
              f"{xc} {(xd.get('error') or '')[:60]}")
        lc, ld = _api_query(f"/api/db/bindings?source=conn:{m_id}")
        check("解除后按来源过滤为空",
              lc == 200 and not (ld.get("items") or []),
              f"{lc} {len(ld.get('items') or [])}")

        # Agent 工具与提议：连接 id 写文件给假模型读。
        ssh(f"printf '%s' {m_id} > {DIR}/fake-db-connection")
        ev = chat("数据库工具：列出这个连接里的所有库。", label="chat-db-list")
        lst = next((r for r in ev if r.get("type") == "tool_result"
                    and r.get("name") == "database_list"), {})
        prev = lst.get("preview") or ""
        check("Agent database_list 工具返回 ok",
              lst.get("ok") is True and "成功" in prev
              and '"engine":"mysql"' in prev,
              prev[:100])
        ev = chat("数据库口令提议：给数据库建一个带口令的用户。",
                  label="chat-db-propose")
        prop = next((r for r in ev if r.get("type") == "tool_result"
                     and r.get("name") == "propose_playbook"), {})
        check("带 secret 的 db_user_create 提议被拒",
              prop.get("ok") is False
              and "只能由人直接执行" in (prop.get("preview") or ""),
              (prop.get("preview") or "")[:100])
        drafts = api("GET", "/drafts?status=all")
        check("被拒的提议没有落草稿，也不含提议里的口令",
              all(d.get("playbook_id") != "db_user_create"
                  for d in (drafts.get("items") or []))
              and PROPOSE_SECRET not in json.dumps(drafts, ensure_ascii=False))

        # 建表插行（容器内的 mariadb 客户端，MYSQL_PWD 在容器内展开）。
        mysql_seed = f"{SEED_DIR}/mysql-seed.sql"
        put(mysql_seed,
            "CREATE TABLE smoke_t (id INT PRIMARY KEY, v VARCHAR(64));\n"
            f"INSERT INTO smoke_t (id, v) VALUES (1, '{ROW}');\n")
        seed_rc = ssh(
            f"docker exec -i {MYSQL} sh -c 'MYSQL_PWD=\"$MARIADB_ROOT_PASSWORD\" "
            f"mariadb -uroot --batch {MYSQL_DB}' < {mysql_seed}")[0]
        row_rc, row_v = mysql_scalar("SELECT v FROM smoke_t WHERE id=1")
        check("MySQL 建表插行成功", seed_rc == 0 and row_rc == 0 and row_v == ROW,
              row_v[:60])

        dump_run = run_ok("db_dump MySQL 成功", "db_dump", {
            "engine": "mysql", "connection": m_id, "database": MYSQL_DB,
            "dump_file": MYSQL_DUMP,
        }, "dump")
        mysql_path = f"{BACKUP_MYSQL_DIR}/{MYSQL_DUMP}"
        try:
            mysql_size = int(sh(f"stat -c %s {mysql_path}").strip() or "0")
        except ValueError:
            mysql_size = 0
        check("MySQL 备份文件 > 0", mysql_size > 0, f"{mysql_size} 字节")
        bst, blist = _api_query(
            f"/api/db/{m_id}/backups?engine=mysql&database={MYSQL_DB}")
        bitem = next((x for x in (blist.get("items") or [])
                      if x.get("file") == MYSQL_DUMP), {})
        check("MySQL 备份在 /backups 可见、后缀 .sql 且 bytes 一致",
              bst == 200 and MYSQL_DUMP.endswith(".sql")
              and bitem.get("bytes") == mysql_size and mysql_size > 0,
              f"{bst} {bitem.get('file')} {bitem.get('bytes')}")

        # M17-06b：MySQL 主后缀是未压缩的 `.sql`；验真实内容，不认后缀。
        # 头两字节不是 gzip 魔数 1f 8b；开头是 dump 头（mysqldump /
        # mariadb-dump，大小写与产品名随版本变，只查 `dump`），正文含
        # CREATE TABLE 与哨兵行走 INSERT。
        magic = " ".join(sh(f"head -c 2 {mysql_path} | od -An -tx1").split())
        head_txt = sh(f"head -c 400 {mysql_path}").strip()
        create_n = sh(f"grep -c -F 'CREATE TABLE' {mysql_path} || true").strip()
        row_n = sh(f"grep -c -F '{ROW}' {mysql_path} || true").strip()
        check("MySQL 备份是未压缩 SQL（非 gzip 魔数、dump 头、CREATE TABLE 与哨兵行）",
              mysql_size > 0 and magic != "1f 8b"
              and "dump" in head_txt.lower()
              and create_n not in ("", "0")
              and row_n not in ("", "0"),
              f"magic={magic} head={head_txt[:40]!r} create={create_n} row={row_n}")

        run_ok("db_drop MySQL 成功", "db_drop", {
            "engine": "mysql", "connection": m_id, "database": MYSQL_DB,
        }, "drop")
        md = api("GET", f"/db/{m_id}/databases")
        check("删库后 databases 清单里没有 smoke_db_mysql",
              MYSQL_DB not in {x.get("name") for x in (md.get("items") or [])})
        run_ok("db_user_drop MySQL 成功", "db_user_drop", {
            "engine": "mysql", "connection": m_id, "user": MYSQL_USER,
            "host": "localhost",
        }, "drop")
        mu = api("GET", f"/db/{m_id}/users")
        check("删用户后 users 清单里没有 smoke_user_mysql",
              MYSQL_USER not in {x.get("name") for x in (mu.get("items") or [])})

        run_ok("重建空库 smoke_db_mysql", "db_create", {
            "engine": "mysql", "connection": m_id, "database": MYSQL_DB,
            "charset": "utf8mb4",
        }, "create")
        row_rc, _ = mysql_scalar("SELECT v FROM smoke_t WHERE id=1")
        check("重建后表不存在（证明恢复前数据确实不在）", row_rc != 0,
              f"rc={row_rc}")
        run_ok("db_restore MySQL 成功", "db_restore", {
            "engine": "mysql", "connection": m_id, "database": MYSQL_DB,
            "dump_file": MYSQL_DUMP, "clean": "false",
        }, "restore")
        row_rc, row_v = mysql_scalar("SELECT v FROM smoke_t WHERE id=1")
        check("MySQL 恢复后表与数据都回来（按哨兵行验证）",
              row_rc == 0 and row_v == ROW, f"rc={row_rc} {row_v[:60]}")

        # M17-06b：MySQL 没有 --clean 的等价物，clean:true 必须明确失败，
        # 不能静默忽略（否则用户以为库被清空，实际只是回放 SQL）。
        clean_mysql = _run_playbook("db_restore", {
            "engine": "mysql", "connection": m_id, "database": MYSQL_DB,
            "dump_file": MYSQL_DUMP, "clean": True,
        })
        cm_err = _step_of(clean_mysql, "restore").get("error") or ""
        check("MySQL db_restore clean:true 失败且说明只对 PostgreSQL 有效",
              clean_mysql.get("status") == "failed"
              and "只对 PostgreSQL 有效" in cm_err
              and "MySQL" in cm_err,
              f"{clean_mysql.get('status')} {cm_err[:100]}")

        # 备份删除新接口：confirm 必须逐字等于文件名。
        del_path = f"{BACKUP_MYSQL_DIR}/{MYSQL_DUMP}"
        dc, dd = db_delete(m_id, "mysql", MYSQL_DB, MYSQL_DUMP,
                           "wrong-confirm.sql")
        check("删除备份 confirm 不符 400 且文件还在",
              dc == 400 and sh(f"test -f {del_path} && echo y || echo n"
                               ).strip() == "y",
              f"{dc} {(dd.get('error') or '')[:50]}")
        dc, dd = db_delete(m_id, "mysql", MYSQL_DB, MYSQL_DUMP, MYSQL_DUMP)
        bst2, blist2 = _api_query(
            f"/api/db/{m_id}/backups?engine=mysql&database={MYSQL_DB}")
        gone = sh(f"test -e {del_path} && echo y || echo n").strip() == "n"
        check("删除备份 200 且文件从磁盘与清单消失",
              dc == 200 and dd.get("ok") is True and gone
              and all(x.get("file") != MYSQL_DUMP
                      for x in (blist2.get("items") or [])),
              f"{dc} gone={gone}")

        # ---- 5. PostgreSQL 生命周期 ----
        # charset / host 在 PG 分支被接受但忽略：预演计划里必须有明确的忽略说明。
        dry_db = _run_playbook("db_create", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
            "charset": "utf8mb4_unicode_ci",
        }, dry_run=True)
        dry_user = _run_playbook("db_user_create", {
            "engine": "postgres", "connection": p_id, "user": PG_USER,
            "host": "any", "password": PG_USER_PW,
        }, dry_run=True)
        db_plan = " ".join(_step_of(dry_db, "create").get("plan") or [])
        user_plan = " ".join(_step_of(dry_user, "create").get("plan") or [])
        check("PG 预演计划注明 charset / host 已忽略",
              "charset 参数已忽略" in db_plan
              and "host 参数已忽略" in user_plan
              and "CHARACTER SET" not in db_plan,
              (db_plan + " | " + user_plan)[:120])

        run_ok("db_create smoke_db_pg 成功（charset 被忽略）", "db_create", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
            "charset": "utf8mb4_unicode_ci",
        }, "create")
        pd = api("GET", f"/db/{p_id}/databases")
        check("PG 新库出现在 databases 清单",
              PG_DB in {x.get("name") for x in (pd.get("items") or [])})
        run_ok("db_user_create PG 角色成功（host 被忽略）", "db_user_create", {
            "engine": "postgres", "connection": p_id, "user": PG_USER,
            "host": "any", "password": PG_USER_PW,
        }, "create")
        pu = api("GET", f"/db/{p_id}/users")
        check("PG 新角色出现在 users 清单",
              PG_USER in {x.get("name") for x in (pu.get("items") or [])})
        run_ok("db_grant PG 成功", "db_grant", {
            "engine": "postgres", "connection": p_id, "user": PG_USER,
            "host": "any", "database": PG_DB, "privileges": "all",
        }, "grant")

        pg_seed = f"{SEED_DIR}/pg-seed.sql"
        put(pg_seed,
            "CREATE TABLE smoke_t (id integer PRIMARY KEY, v text);\n"
            f"INSERT INTO smoke_t (id, v) VALUES (1, '{ROW}');\n")
        seed_rc = ssh(
            f"docker exec -i {PG} psql -U postgres -d {PG_DB} "
            f"-v ON_ERROR_STOP=1 < {pg_seed}")[0]
        row_rc, row_v = pg_scalar("SELECT v FROM smoke_t WHERE id=1")
        check("PostgreSQL 建表插行成功",
              seed_rc == 0 and row_rc == 0 and row_v == ROW, row_v[:60])

        run_ok("db_dump PG 成功", "db_dump", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
            "dump_file": PG_DUMP,
        }, "dump")
        try:
            pg_size = int(sh(f"stat -c %s {BACKUP_PG_DIR}/{PG_DUMP}"
                             ).strip() or "0")
        except ValueError:
            pg_size = 0
        pbst, pblist = _api_query(
            f"/api/db/{p_id}/backups?engine=postgres&database={PG_DB}")
        pbitem = next((x for x in (pblist.get("items") or [])
                       if x.get("file") == PG_DUMP), {})
        check("PG 备份 > 0 且 /backups 可见",
              pg_size > 0 and pbst == 200 and pbitem.get("bytes") == pg_size,
              f"{pg_size} 字节")

        run_ok("db_drop PG 成功", "db_drop", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
        }, "drop")
        pd = api("GET", f"/db/{p_id}/databases")
        check("PG 删库后清单里没有 smoke_db_pg",
              PG_DB not in {x.get("name") for x in (pd.get("items") or [])})
        run_ok("重建空库 smoke_db_pg", "db_create", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
            "charset": "utf8mb4",
        }, "create")
        row_rc, _ = pg_scalar("SELECT v FROM smoke_t WHERE id=1")
        check("PG 重建后表不存在（证明恢复前数据确实不在）", row_rc != 0,
              f"rc={row_rc}")
        run_ok("db_restore PG 成功", "db_restore", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
            "dump_file": PG_DUMP, "clean": "false",
        }, "restore")
        row_rc, row_v = pg_scalar("SELECT v FROM smoke_t WHERE id=1")
        check("PG 恢复后表与数据都回来（按哨兵行验证）",
              row_rc == 0 and row_v == ROW, f"rc={row_rc} {row_v[:60]}")

        # M17-06b：clean 现在真的进 step args（PG 变成
        # `pg_restore --clean --if-exists`）。pg_restore 的 --clean 只对
        # **归档里包含的对象**做 DROP/CREATE，不会清空目标库。所以这里
        # 造两样东西：把同名表换成错误结构/错误行（clean 应换回备份版本），
        # 以及一张备份之外的 extra 表（按 pg_restore 语义应当保留）。
        pg_clean_seed = f"{SEED_DIR}/pg-clean-seed.sql"
        put(pg_clean_seed,
            "DROP TABLE smoke_t;\n"
            "CREATE TABLE smoke_t (id integer PRIMARY KEY, v text, junk text);\n"
            f"INSERT INTO smoke_t (id, v, junk) VALUES (1, 'stale-{EXTRA_ROW}', 'junk');\n"
            "CREATE TABLE smoke_extra (id integer PRIMARY KEY, v text);\n"
            f"INSERT INTO smoke_extra (id, v) VALUES (1, '{EXTRA_ROW}');\n")
        clean_seed_rc = ssh(
            f"docker exec -i {PG} psql -U postgres -d {PG_DB} "
            f"-v ON_ERROR_STOP=1 < {pg_clean_seed}")[0]
        clean_run = _run_playbook("db_restore", {
            "engine": "postgres", "connection": p_id, "database": PG_DB,
            "dump_file": PG_DUMP, "clean": True,
        })
        clean_st = _step_of(clean_run, "restore")
        row_rc, row_v = pg_scalar("SELECT v FROM smoke_t WHERE id=1")
        junk_rc, junk_n = pg_scalar(
            "SELECT count(*) FROM information_schema.columns "
            "WHERE table_name = 'smoke_t' AND column_name = 'junk'")
        check("PG db_restore clean:true 把同名表换回备份版本（clean 传参生效）",
              clean_seed_rc == 0
              and clean_run.get("status") == "ok"
              and clean_st.get("status") == "ok"
              and row_rc == 0 and row_v == ROW
              and junk_rc == 0 and junk_n == "0",
              f"{clean_run.get('status')} row={row_v[:30]} junk={junk_n} "
              f"{(clean_st.get('error') or '')[:60]}")
        # v1.0 限制（由 M17-06b 实现与 pg_restore 定义决定）：clean 不等于
        # 清空库——备份归档之外的表不会删。剧本 help 的「先删除已有对象」
        # 容易被读成清空，文案待改（M17-06c 报告记 backlog）。
        extra_rc, extra_v = pg_scalar("SELECT v FROM smoke_extra WHERE id=1")
        check("PG clean 不删除备份之外的 extra 表（pg_restore 语义，v1.0 限制）",
              extra_rc == 0 and extra_v == EXTRA_ROW,
              f"rc={extra_rc} v={extra_v[:40]}")

        bad_db = _run_playbook("db_create", {
            "engine": "postgres", "connection": p_id, "database": "SmokeDB",
        })
        bad_user = _run_playbook("db_user_create", {
            "engine": "postgres", "connection": p_id, "user": "SmokeUser",
            "host": "localhost", "password": PG_USER_PW,
        })
        bad_err = ((_step_of(bad_db, "create").get("error") or "") + " "
                   + (_step_of(bad_user, "create").get("error") or ""))
        check("PG 拒绝大写库名/用户名并说明折叠规则",
              bad_db.get("status") == "failed"
              and bad_user.get("status") == "failed"
              and "只能用小写" in bad_err,
              bad_err[:120])

        pdel_path = f"{BACKUP_PG_DIR}/{PG_DUMP}"
        dc, dd = db_delete(p_id, "postgres", PG_DB, PG_DUMP, PG_DUMP)
        check("PG 备份经新接口删除 200 且文件消失",
              dc == 200 and dd.get("ok") is True
              and sh(f"test -e {pdel_path} && echo y || echo n"
                     ).strip() == "n",
              f"{dc} {(dd.get('error') or '')[:50]}")
    finally:
        if t_ready:
            print(f"  NOTE  第 25 段用时 {time.time() - t_start:.1f}s；"
                  f"两个容器就绪共 {t_ready - t_start:.1f}s")
        for cid in conn_ids:
            try:
                api("DELETE", f"/db/connections/{cid}")
            except Exception:
                pass
        ssh(f"docker rm -f {MYSQL} {PG} >/dev/null 2>&1 || true")
        ssh(f"rm -f {FAKEBIN}/psql {FAKEBIN}/pg_dump {FAKEBIN}/pg_restore "
            f"{DIR}/fake-db-connection")
        left = [n for n in _docker_names() if n.startswith("zaobot-smoke-db-")]
        check("两个数据库容器已删除（docker ps -a 无 zaobot-smoke-db-）",
              not left, ",".join(left))
        code, conns = api_http("GET", "/db/connections")
        left_conn = {x.get("id") for x in (conns.get("items") or [])}
        if conn_ids:
            check("本段创建的连接已从连接表删除",
                  code == 200 and not (set(conn_ids) & left_conn),
                  f"{code} 剩 {len(set(conn_ids) & left_conn)}")
        check("宿主 /var/lib/mysql、/var/lib/postgresql 的 mtime 未变",
              _db_host_dirs() == host_dirs_before,
              _db_host_dirs().replace("\n", " | ")[:120])
        check("测试镜像保留（mariadb:11 / postgres:16）",
              _docker_image_present("mariadb:11")
              and _docker_image_present("postgres:16"))


def _section_m19_alerts() -> None:
    """26：M19 告警链路（真实评估器 + 回环 Webhook 接收器）。

    规则 CRUD / test / 掩码 → 直写沙箱 SQLite 的 metrics 喂点 → 真实 60 秒
    评估器推动 pending → firing → resolved → 再 firing 后删除（disabled）→
    不可达目标写 error 事件。接收器只绑 127.0.0.1；插入行按 (tag, ts) 记录，
    在 try/finally 里按 ts 删除——不碰产品代码，也不改评估器间隔。
    """
    section(26, "M19 告警链路（真实评估器 + 回环 Webhook 接收器）")
    t_start = time.time()
    DB = f"{DIR}/zaobot.db"
    DBKIT = f"{DIR}/alert-db.py"
    RECV = f"{DIR}/alert-recv.py"
    RECV_PORT_FILE = f"{DIR}/alert-recv.port"
    RECV_LOG = f"{DIR}/alert-recv.jsonl"
    RECV_OUT = f"{DIR}/alert-recv.out"
    FEED_STOP = f"{DIR}/alert-feed.stop"
    FEED_OUT = f"{DIR}/alert-feed.out"
    TSLOG = f"{DIR}/alert-ts.log"
    BK = f"{DIR}/zaobot.m19-05.bak"
    TOKEN = "smoke-" + uuid.uuid4().hex[:12]
    ERR_TOKEN = "smoke-err-" + uuid.uuid4().hex[:12]
    NAME = "冒烟CPU"
    ERR_NAME = "冒烟CPU错误"
    recv_port = 0
    rule_ids: list[str] = []

    # 回环接收器：随机端口，把每次 POST 的路径与 JSON 体按行落盘。
    # 只绑 127.0.0.1；冒烟脚本从 FRF 本机读日志，不对外开端口。
    recv_src = '''import http.server, json, sys, threading

port_file, log_file = sys.argv[1], sys.argv[2]
lock = threading.Lock()


class Handler(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw.decode("utf-8", "replace"))
        except ValueError:
            body = {"_raw": raw.decode("utf-8", "replace")}
        with lock:
            with open(log_file, "a", encoding="utf-8") as f:
                f.write(json.dumps({"path": self.path, "body": body},
                                   ensure_ascii=False) + "\\n")
        self.send_response(200)
        self.send_header("content-type", "text/plain")
        self.end_headers()
        self.wfile.write(b"ok")

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
with open(port_file, "w", encoding="utf-8") as f:
    f.write(str(server.server_address[1]))
server.serve_forever()
'''

    # 沙箱库工具：备份 / 删除插入行 / 统计残留 / 喂点。
    #
    # 为什么直接写库：评估器只读「已入库的采样点」，而 60 秒一轮 + 30 秒
    # 采样意味着等真实负载要按分钟计。插入「最近 170 秒每秒一个点」让
    # duration_min=1 的窗口在任何评估相位都拿得到确定的均值；每秒一个点
    # 是为了压过采样器每 30 秒写入的真实点（60 秒窗口里最多 2~3 个）。
    # 这是测试夹具：行按 tag+ts 记账，段末按 ts 删除；不改评估器间隔。
    db_src = '''import os, sqlite3, sys, time

SQL = ("INSERT OR REPLACE INTO metrics "
       "(ts, cpu, mem_used, mem_total, swap_used, swap_total, "
       "load1, load5, load15, disk_used, disk_total) "
       "VALUES (?, ?, 10, 100, 0, 0, 0, 0, 0, 10, 100)")


def connect(db):
    conn = sqlite3.connect(db, timeout=5)
    conn.execute("PRAGMA busy_timeout = 5000")
    return conn


def backup(db, dest):
    src = connect(db)
    dst = sqlite3.connect(dest)
    with dst:
        src.backup(dst)
    src.close()
    dst.close()


def read_ts(path):
    rows = []
    if not os.path.exists(path):
        return rows
    with open(path, encoding="utf-8") as f:
        for line in f:
            parts = line.split()
            if not parts:
                continue
            try:
                if len(parts) >= 2:
                    rows.append((parts[0], int(parts[1])))
                else:
                    rows.append(("", int(parts[0])))
            except ValueError:
                pass
    return rows


def delete(db, tslog, tag="", floor=""):
    floor = int(floor) if floor.strip() else None
    picked = {ts for t, ts in read_ts(tslog)
              if (not tag or t == tag) and (floor is None or ts >= floor)}
    picked = sorted(picked)
    conn = connect(db)
    n = 0
    for i in range(0, len(picked), 400):
        cur = conn.executemany("DELETE FROM metrics WHERE ts = ?",
                               [(ts,) for ts in picked[i:i + 400]])
        n += max(cur.rowcount, 0)
    conn.commit()
    conn.close()
    print("deleted=%d picked=%d" % (n, len(picked)))


def count(db, tslog):
    all_ts = sorted({ts for _, ts in read_ts(tslog)})
    conn = connect(db)
    n = 0
    for i in range(0, len(all_ts), 400):
        chunk = all_ts[i:i + 400]
        n += conn.execute(
            "SELECT COUNT(*) FROM metrics WHERE cpu IN (10.0, 95.0) "
            "AND ts IN (%s)" % ",".join("?" * len(chunk)), chunk).fetchone()[0]
    conn.close()
    print(n)


def feed(db, cpu, deadline, stop, tslog, tag, prefill):
    cpu = float(cpu)
    end = time.time() + float(deadline)
    prefill = int(prefill)
    now = int(time.time())
    stamps = list(range(now - prefill + 1, now + 1))
    conn = None

    with open(tslog, "a", encoding="utf-8", buffering=1) as log:
        def put(ts):
            nonlocal conn
            for _ in range(2):
                try:
                    if conn is None:
                        conn = connect(db)
                    conn.execute(SQL, (ts, cpu))
                    conn.commit()
                    return True
                except sqlite3.Error:
                    if conn is not None:
                        try:
                            conn.close()
                        except sqlite3.Error:
                            pass
                        conn = None
                    time.sleep(0.3)
            return False

        for ts in stamps:
            if put(ts):
                log.write("%s %d\\n" % (tag, ts))
        while time.time() < end and not os.path.exists(stop):
            ts = int(time.time())
            if put(ts):
                log.write("%s %d\\n" % (tag, ts))
            time.sleep(1.0)
    if conn is not None:
        conn.close()


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "backup":
        backup(sys.argv[2], sys.argv[3])
    elif cmd == "delete":
        delete(sys.argv[2], sys.argv[3],
               sys.argv[4] if len(sys.argv) > 4 else "",
               sys.argv[5] if len(sys.argv) > 5 else "")
    elif cmd == "count":
        count(sys.argv[2], sys.argv[3])
    elif cmd == "feed":
        feed(*sys.argv[2:9])
'''

    def sh(cmd: str, timeout: int = 60) -> str:
        return ssh(cmd, timeout=timeout)[1]

    def kill_pat(name: str) -> str:
        """pkill -f 的模式：给目录名最后一个字符加方括号，自己不匹配自己。

        正式段的 DIR 是 /tmp/zaobot-smoke；预演时换目录也能正确杀掉本段进程。
        """
        path = f"{DIR}/{name}"
        i = path.rfind("/")
        return f"{path[:i - 1]}[{path[i - 1]}]{path[i:]}"

    def recv_events() -> list[dict]:
        rows = []
        for line in sh(f"cat {RECV_LOG} 2>/dev/null").splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                doc = json.loads(line)
            except json.JSONDecodeError:
                continue
            body = doc.get("body") or {}
            rows.append({"path": doc.get("path") or "",
                         "kind": body.get("status") or "",
                         "body": body})
        return rows

    def wait_recv(kind: str, timeout: float = 15.0) -> list[dict]:
        end = time.time() + timeout
        while True:
            rows = [r for r in recv_events() if r["kind"] == kind]
            if rows or time.time() >= end:
                return rows
            time.sleep(0.5)

    def fetch_rule(rid: str) -> dict:
        _, doc = api_http("GET", "/alerts/rules")
        for it in doc.get("items") or []:
            if it.get("id") == rid:
                return it
        return {}

    def wait_state(rid: str, want: str, timeout: float) -> tuple[bool, dict, float]:
        begin = time.time()
        last: dict = {}
        while True:
            last = fetch_rule(rid)
            if last.get("state") == want:
                return True, last, time.time() - begin
            if time.time() - begin >= timeout:
                return False, last, time.time() - begin
            time.sleep(2.0)

    def events_of(rid: str, kind: str | None = None) -> list[dict]:
        _, doc = api_http("GET", "/alerts/events?limit=200")
        return [e for e in (doc.get("items") or [])
                if e.get("rule_id") == rid
                and (kind is None or e.get("kind") == kind)]

    def wait_event(rid: str, kind: str, timeout: float = 12.0) -> list[dict]:
        """等事件落库：发送是状态提交之后才做的，GET 可能比它早一步。"""
        end = time.time() + timeout
        while True:
            rows = events_of(rid, kind)
            if rows or time.time() >= end:
                return rows
            time.sleep(0.5)

    def start_feed(tag: str, cpu: float, prefill: int, deadline: float) -> None:
        sh(f"touch {FEED_STOP}; pkill -f '{kill_pat('alert-db.py')} feed' "
           f"2>/dev/null; true")
        time.sleep(0.3)
        sh(f"rm -f {FEED_STOP}")
        sh(f"(setsid nohup python3 {DBKIT} feed {DB} {cpu} {deadline} "
           f"{FEED_STOP} {TSLOG} {tag} {prefill} "
           f"> {FEED_OUT} 2>&1 < /dev/null &); echo ok")

    def stop_feed() -> None:
        sh(f"touch {FEED_STOP}; pkill -f '{kill_pat('alert-db.py')} feed' "
           f"2>/dev/null; true")

    def db_delete(tag: str, floor: int | None = None) -> str:
        cmd = f"python3 {DBKIT} delete {DB} {TSLOG} {tag}"
        if floor is not None:
            cmd += f" {floor}"
        return sh(cmd)

    try:
        put(DBKIT, db_src)
        put(RECV, recv_src)
        sh(f"pkill -f '{kill_pat('alert-recv.py')}' 2>/dev/null; "
           f"rm -f {RECV_PORT_FILE} {RECV_LOG} {RECV_OUT}; true")
        sh(f"(setsid nohup python3 {RECV} {RECV_PORT_FILE} {RECV_LOG} "
           f"> {RECV_OUT} 2>&1 < /dev/null &); echo ok")
        for _ in range(50):
            out = sh(f"cat {RECV_PORT_FILE} 2>/dev/null").strip()
            if out.isdigit() and int(out) > 0:
                recv_port = int(out)
                break
            time.sleep(0.1)
        listen_line = ""
        local_addrs: set[str] = set()
        if recv_port:
            listen_line = ssh(
                f"ss -ltn 2>/dev/null | grep ':{recv_port} ' || true")[1].strip()
            # `ss -ltn` 的第 4 列才是本地地址；第 5 列是 `0.0.0.0:*`（对端），
            # 不能把它当成通配绑定。只认「本地地址集合恰好是 127.0.0.1:port」。
            for row in listen_line.splitlines():
                parts = row.split()
                if len(parts) >= 4 and parts[3].endswith(f":{recv_port}"):
                    local_addrs.add(parts[3])
        only_loop = (bool(recv_port)
                     and local_addrs == {f"127.0.0.1:{recv_port}"})
        check("Webhook 接收器在 127.0.0.1 随机端口监听（仅回环）", only_loop,
              listen_line[:120]
              or sh(f"tail -n 5 {RECV_OUT} 2>/dev/null").strip()[:120])
        if not only_loop:
            return

        bk_rc, _, bk_err = ssh(f"python3 {DBKIT} backup {DB} {BK}", timeout=60)
        check("直写沙箱 SQLite 前已备份",
              bk_rc == 0 and sh(f"test -s {BK} && echo y || echo n").strip() == "y",
              (bk_err or "").strip()[:100])

        # ---- 1. 规则管理 ----
        target = f"http://127.0.0.1:{recv_port}/hook?token={TOKEN}"
        code, created = api_http("POST", "/alerts/rules", {
            "name": NAME, "metric": "cpu", "op": "gt", "threshold": 80,
            "duration_min": 1, "aggregate": "avg", "channel": "webhook",
            "target": target,
        })
        item = created.get("item") or {}
        rid = item.get("id") or ""
        if rid:
            rule_ids.append(rid)
        raw_created = json.dumps(created, ensure_ascii=False)
        hint = item.get("target_hint") or ""
        check("创建规则 200 且返回 id",
              code == 200 and bool(rid), f"{code} {rid or created.get('error')}")
        check("响应 target 只有掩码：无路径/token/明文/密文",
              hint.endswith("/****") and "/hook" not in raw_created
              and TOKEN not in raw_created and target not in raw_created
              and "target_enc" not in raw_created,
              f"hint={hint[:60]}")
        # 产品契约是 `scheme://host[:port]/****`（routes_alerts::mask_target
        # 的注释）：端口保留、路径与 token 必须抹掉。任务书里「不含端口」
        # 的旧说法与实现不一致，这里断言实现真正承诺的掩码形状。
        check("掩码保留 host[:port]、抹掉路径（产品契约 host:port/****）",
              hint == f"http://127.0.0.1:{recv_port}/****", hint[:80])
        check("内网/回环目标保存时带 warn",
              bool(created.get("warn")), str(created.get("warn"))[:60])
        if not rid:
            return

        _, listed = api_http("GET", "/alerts/rules")
        got = next((x for x in listed.get("items") or []
                    if x.get("id") == rid), {})
        check("GET rules 一条且 state=ok，字段与创建一致",
              len(listed.get("items") or []) == 1 and got.get("state") == "ok"
              and got.get("metric") == "cpu" and got.get("op") == "gt"
              and got.get("threshold") == 80 and got.get("duration_min") == 1
              and got.get("aggregate") == "avg"
              and got.get("channel") == "webhook"
              and got.get("enabled") is True,
              f"{len(listed.get('items') or [])} 条 state={got.get('state')}")

        tcode, _ = api_http("POST", f"/alerts/rules/{rid}/test")
        check("测试通知接口 200", tcode == 200, str(tcode))
        tests = wait_recv("test", 12)
        tbody = tests[0]["body"] if tests else {}
        check("接收器收到 kind=test（路径 /hook，text 非空）",
              len(tests) == 1 and tests[0]["path"].startswith("/hook")
              and tbody.get("status") == "test" and bool(tbody.get("text")),
              f"{len(tests)} 条 {(tests[0]['path'] if tests else '')[:40]}")
        _, after_test = api_http("GET", "/alerts/rules")
        st = next((x.get("state") for x in after_test.get("items") or []
                   if x.get("id") == rid), "")
        check("测试通知不改规则状态（仍 ok）", st == "ok", str(st))

        ucode, updated = api_http("PUT", f"/alerts/rules/{rid}", {
            "name": NAME, "metric": "cpu", "op": "gt", "threshold": 85,
            "duration_min": 1, "aggregate": "avg", "channel": "webhook",
            "target": "",
        })
        uitem = updated.get("item") or {}
        check("PUT 改阈值 85 生效、沿用掩码地址且状态仍 ok",
              ucode == 200 and uitem.get("threshold") == 85
              and uitem.get("target_hint") == hint and uitem.get("state") == "ok"
              and "/hook" not in json.dumps(updated, ensure_ascii=False),
              f"{ucode} threshold={uitem.get('threshold')}")

        _, audit = api_http("GET", "/audit?limit=200")
        aitems = [a for a in audit.get("items") or []
                  if str(a.get("action") or "").startswith("alert")]
        actions = {a.get("action") for a in aitems}
        apayload = " ".join(str(a.get("detail") or "") for a in aitems)
        check("审计含 created/updated/test 且 detail 不含 URL/token/端口",
              {"alert_rule_created", "alert_rule_updated",
               "alert_test"} <= actions
              and "/hook" not in apayload and TOKEN not in apayload
              and "http://" not in apayload
              and f"127.0.0.1:{recv_port}" not in apayload,
              ",".join(sorted(x for x in actions if x))[:100])

        # ---- 2. 不可达目标：与主规则同一批评估，省一轮 60 秒 ----
        err_target = f"http://127.0.0.1:1/hook?token={ERR_TOKEN}"
        ecode, ecreated = api_http("POST", "/alerts/rules", {
            "name": ERR_NAME, "metric": "cpu", "op": "gt", "threshold": 80,
            "duration_min": 1, "aggregate": "avg", "channel": "webhook",
            "target": err_target,
        })
        eitem = ecreated.get("item") or {}
        err_id = eitem.get("id") or ""
        if err_id:
            rule_ids.append(err_id)
        eraw = json.dumps(ecreated, ensure_ascii=False)
        check("不可达目标规则创建 200 且掩码无路径/token",
              ecode == 200 and bool(err_id)
              and (eitem.get("target_hint") or "").endswith("/****")
              and "/hook" not in eraw and ERR_TOKEN not in eraw,
              f"{ecode} {eitem.get('target_hint')}")
        if not err_id:
            return

        # ---- 3. 触发：直写最近 170 秒的 cpu=95 点 ----
        start_feed("high1", 95, 170, 260)
        time.sleep(2.0)
        ok, main_rule, waited = wait_state(rid, "firing", 160.0)
        check("评估器 ≤160s 把规则推到 firing", ok,
              f"{waited:.0f}s state={main_rule.get('state')}")
        if not ok:
            return

        fires = wait_recv("firing", 15)
        fbody = fires[0]["body"] if fires else {}
        check("接收器收到 kind=firing 且只有一条", len(fires) == 1,
              f"{len(fires)} 条")
        check("firing JSON：rule/status/metric/value/threshold/text 齐全",
              bool(fires) and fbody.get("rule") == NAME
              and fbody.get("status") == "firing"
              and fbody.get("metric") == "cpu"
              and isinstance(fbody.get("value"), (int, float))
              and fbody.get("threshold") == 85
              and isinstance(fbody.get("text"), str) and bool(fbody.get("text")),
              str(fbody)[:120])
        fvalue = (fbody.get("value")
                  if isinstance(fbody.get("value"), (int, float)) else -1)
        check("firing value≈95（真实采样点稀释后仍 ≥90）且 duration_min=1",
              90 <= fvalue <= 100 and fbody.get("duration_min") == 1,
              f"value={fvalue} duration={fbody.get('duration_min')}")
        ps, fs = main_rule.get("pending_since"), main_rule.get("firing_since")
        check("pending→firing 至少跨过一个 duration（≥60s）",
              isinstance(ps, int) and isinstance(fs, int) and fs - ps >= 60,
              f"pending={ps} firing={fs}")

        main_firing_ev = wait_event(rid, "firing", 3)
        ev0 = main_firing_ev[0] if main_firing_ev else {}
        check("事件表 firing 字段齐全且 value≥90",
              len(main_firing_ev) == 1 and isinstance(ev0.get("ts"), int)
              and ev0.get("rule_name") == NAME
              and isinstance(ev0.get("value"), (int, float))
              and ev0.get("value") >= 90 and "detail" in ev0,
              str(ev0)[:120])
        _, allev = api_http("GET", "/alerts/events?limit=200")
        all_kinds = {e.get("kind") for e in allev.get("items") or []}
        check("events 不落 test", "test" not in all_kinds,
              ",".join(sorted(k for k in all_kinds if k)))

        eok, erule, ew = wait_state(err_id, "firing", 20.0)
        err_ev = wait_event(err_id, "error", 12)
        eev = err_ev[0] if err_ev else {}
        edetail = eev.get("detail") or ""
        check("不可达目标：规则 state 仍 firing，events 出现 kind=error",
              eok and erule.get("state") == "firing" and bool(err_ev),
              f"{ew:.0f}s state={erule.get('state')} errors={len(err_ev)}")
        check("error 事件字段齐全（ts/rule_name/kind/value/detail）且 detail 已脱敏",
              bool(err_ev) and isinstance(eev.get("ts"), int)
              and eev.get("rule_name") == ERR_NAME
              and isinstance(eev.get("value"), (int, float))
              and eev.get("value") >= 90
              and bool(edetail) and "连接失败" in edetail
              and "127.0.0.1" not in edetail and "http" not in edetail
              and ERR_TOKEN not in edetail,
              f"value={eev.get('value')} detail={edetail[:60]}")

        # ---- 4. 恢复：不删高点——下一个评估窗口的起点正好越过 firing 时刻，
        # 更早的高点会自然老化出窗口；它们仍留在事故窗口里，作为恢复通知的峰值。
        # 低点不做预填：预填会覆盖 firing 之后的少数高点，把 peak 抹成低值。
        # 先让高点在 firing_since 之后多写 2 秒：若检测与切换落在同一秒，
        # 低点会把事故窗口里唯一的高点覆盖掉。
        time.sleep(2.0)
        stop_feed()
        start_feed("low", 10, 0, 110)
        rok, resolved_rule, rw = wait_state(rid, "ok", 80.0)
        check("改成低点后 ≤80s 状态回 ok", rok,
              f"{rw:.0f}s state={resolved_rule.get('state')}")
        if not rok:
            return
        res = wait_recv("resolved", 15)
        rbody = res[0]["body"] if res else {}
        check("接收器收到 kind=resolved 且只有一条",
              len(res) == 1 and rbody.get("status") == "resolved",
              f"{len(res)} 条")
        rvalue = (rbody.get("value")
                  if isinstance(rbody.get("value"), (int, float)) else -1)
        check("resolved value 是事故峰值≈95 且 text 非空",
              90 <= rvalue <= 100 and bool(rbody.get("text")),
              f"value={rvalue}")
        rev = wait_event(rid, "resolved", 3)
        re0 = rev[0] if rev else {}
        check("事件表 resolved 字段齐全且峰值≥90",
              len(rev) == 1 and isinstance(re0.get("ts"), int)
              and re0.get("rule_name") == NAME
              and isinstance(re0.get("value"), (int, float))
              and re0.get("value") >= 90,
              str(re0)[:120])

        # ---- 5. 再触发后删除：disabled 通知 ----
        stop_feed()
        db_delete("high1")
        db_delete("low")
        start_feed("high2", 95, 170, 260)
        time.sleep(2.0)
        rok2, main2, w2 = wait_state(rid, "firing", 160.0)
        check("再次插入高点后 ≤160s 回到 firing（冷却期内不重复通知）", rok2,
              f"{w2:.0f}s state={main2.get('state')}")
        if not rok2:
            return
        dcode, ddoc = api_http("DELETE", f"/alerts/rules/{rid}")
        check("删除 firing 规则 200", dcode == 200 and ddoc.get("ok") is True,
              str(dcode))
        diss = wait_recv("disabled", 15)
        dbody = diss[0]["body"] if diss else {}
        check("接收器收到 kind=disabled 且只有一条",
              len(diss) == 1 and dbody.get("status") == "disabled",
              f"{len(diss)} 条")
        check("disabled JSON：rule 名保留、value 为 null、text 非空",
              dbody.get("rule") == NAME and dbody.get("value") is None
              and bool(dbody.get("text")), str(dbody)[:100])
        dev = wait_event(rid, "disabled", 3)
        de0 = dev[0] if dev else {}
        check("事件表 disabled 记录 rule_name（规则已删仍可读）",
              len(dev) == 1 and de0.get("rule_name") == NAME
              and de0.get("value") is None,
              str(de0)[:100])

        all_fires = [r for r in recv_events() if r["kind"] == "firing"]
        check("firing 通知全程只发一条（无重复/冷却生效）",
              len(all_fires) == 1, f"{len(all_fires)} 条")

        _, audit2 = api_http("GET", "/audit?limit=200")
        a2 = [a for a in audit2.get("items") or []
              if str(a.get("action") or "").startswith("alert")]
        actions2 = {a.get("action") for a in a2}
        blob2 = " ".join(str(a.get("detail") or "") for a in a2)
        check("审计含 alert_rule_deleted 且全部 alert 审计不含 URL/token",
              "alert_rule_deleted" in actions2 and "/hook" not in blob2
              and TOKEN not in blob2 and "http://" not in blob2
              and f"127.0.0.1:{recv_port}" not in blob2,
              ",".join(sorted(x for x in actions2 if x))[:120])
    finally:
        # 先删规则：规则没了，下一轮评估器就不会再对残留点发通知。
        for rid_ in list(dict.fromkeys(rule_ids)):
            try:
                api_http("DELETE", f"/alerts/rules/{rid_}")
            except InvalidRound:
                raise
        try:
            stop_feed()
        except InvalidRound:
            raise
        try:
            sh(f"pkill -f '{kill_pat('alert-recv.py')}' 2>/dev/null; true")
        except InvalidRound:
            raise
        if recv_port:
            closed, ss_line = _wait_port_closed(recv_port, timeout=5.0)
            check("本段接收器已停止（回环端口关闭）", closed, ss_line[:100])
        else:
            check("本段接收器已停止（未启动视为无残留）", True, "")

        # 按记账的 ts 删除插入行。两次删除之间留一个采样周期内的空隙：
        # 采样器可能恰好在我们删除后写入同一秒，第二次删除把它带走。
        left = "?"
        try:
            for tag in ("high1", "low", "high2"):
                db_delete(tag)
            time.sleep(0.5)
            for tag in ("high1", "low", "high2"):
                db_delete(tag)
            left = sh(f"python3 {DBKIT} count {DB} {TSLOG}").strip()
        except InvalidRound:
            raise
        check("插入的 metrics 行已清零（哨兵 cpu 10/95）", left == "0",
              f"剩 {left}")

        left_ids: set[str] = set()
        try:
            _, lst = api_http("GET", "/alerts/rules")
            left_ids = {x.get("id") for x in lst.get("items") or []} & set(rule_ids)
        except InvalidRound:
            raise
        check("本段规则已全部删除", not left_ids,
              ",".join(sorted(left_ids))[:80])

        try:
            sh(f"rm -f {BK}")
        except InvalidRound:
            raise
        print(f"  NOTE  第 26 段用时 {time.time() - t_start:.1f}s")


def _smoke_instance_alive() -> bool:
    """20077 上的冒烟实例是否还在：进程没退，或端口还有人监听。"""
    _, out, _ = ssh(
        f"pgrep -f '[p]anel --data-dir {DIR} ' >/dev/null 2>&1 && echo proc; "
        f"ss -ltn 2>/dev/null | grep -q '127.0.0.1:{PORT} ' && echo port; true")
    return bool(out.strip())


def _wait_instance_gone(timeout: float = 20.0) -> bool:
    """等上一个实例真正退出，再删数据目录、再起新实例。

    pkill 只是发信号；面板收到 SIGTERM 后走优雅停机，可能还要占着 20077 一段时间。
    不等它退出就删库并启动新实例，会同时出两个问题：
      1. 健康检查可能由尚未退尽的旧实例答复 → 「面板已启动」假绿；
      2. `zaobot passwd` 会与新实例的首次启动并发打开同一个新库——实测一边报
         `用户 admin 不存在`（库已初始化、管理员还没建），或两边同时初始化、一边报
         `table already exists` 直接退出（crates/core/src/db.rs 的 initialize）。
    用「进程没了 + 端口空了」两个条件轮询，而不是固定 sleep。20 秒仍不退时只对
    匹配完整数据目录的这一个进程升级 SIGKILL，再给 5 秒；仍不行就如实失败。
    """
    deadline = time.time() + timeout
    while _smoke_instance_alive():
        if time.time() >= deadline:
            ssh(f"pkill -9 -f '[p]anel --data-dir {DIR} ' 2>/dev/null; true")
            deadline = time.time() + 5
            while _smoke_instance_alive() and time.time() < deadline:
                time.sleep(0.2)
            return not _smoke_instance_alive()
        time.sleep(0.2)
    return True


def _free_port() -> str:
    """R-04d：给第二个 serve 找一个真正空闲的端口。

    显式避开冒烟固定端口与 FRF 上的既有实例；候选范围内还要先用 ss 确认没人监听。
    用另一个端口是有意的：拒绝必须来自数据目录锁，而不是端口冲突。
    """
    for port in range(20078, 20100):
        if port in (PORT, FAKE_PORT, SEC_SSH_PORT, 20079, 20090):
            continue
        n = ssh(f"ss -ltn 2>/dev/null | grep -c ':{port} ' || true")[1].strip()
        if n == "0":
            return str(port)
    raise RuntimeError("20078-20099 没有空闲端口")


def _reset_admin_password(attempts: int = 20, interval: float = 0.3) -> tuple[bool, str]:
    """`zaobot passwd` 撞上实例首次启动时的数据库初始化就重试，直到成功或到上限。

    同一目录下两个 zaobot 进程并发打开新库是真实存在的窗口：CLI 可能报
    `用户 admin 不存在`（迁移已完成、管理员还没建）。迁移本身的并发已由
    R-04a 修掉（IMMEDIATE 写锁内重读版本），但「迁移完成 → 建管理员」之间
    仍有一个短暂的合法窗口，所以重试保留。
    重试有上限；失败时返回 CLI 原文，登录断言照旧会红，不掩盖问题。
    不是第一次就成功会打印一行 NOTE：修复后正常运行里它不该出现，出现了
    说明还有别的启动期竞态，不能让它悄悄过关。
    """
    errors: list[str] = []
    last_rc = 0
    for attempt in range(attempts):
        code, _, e = ssh(
            f"cd /app/github/ZaoBot && ./target/release/zaobot --data-dir {DIR} passwd "
            f"--user admin --password '{PASS}' > /dev/null")
        last_rc = code
        if code == 0:
            if attempt:
                distinct = list(dict.fromkeys(errors))
                print(f"  NOTE  admin 口令重设第 {attempt + 1} 次才成功；"
                      f"此前错误：" + "；".join(distinct))
            return True, ""
        lines = [l.strip() for l in e.splitlines() if l.strip()]
        errors.append(lines[-1] if lines else f"rc={code}")
        time.sleep(interval)
    return False, (errors[-1] if errors else f"rc={last_rc}")


# --sections 可选的独立段：编号 → (命令行名字, 函数)。
#
# 第 1-2 段（启动独立实例、假模型 + 管理员口令）是所有独立段的前置，选中任何
# 一段都会先跑它们；第 3-17 段与 _run() 的线性流程交织（共用局部变量、前后
# 顺序有断言依赖），没有独立入口，不能单独选。第 18-26 段各自成函数，段内
# 自带夹具与清理，可以按文件里的顺序单独运行。
SECTION_RUNNERS = {
    18: ("security", _section_security),
    19: ("containers", _section_containers),
    20: ("site-types", _section_site_types),
    21: ("appstore", _section_appstore),
    22: ("runtimes", _section_runtimes),
    23: ("files", _section_files),
    24: ("m16", _section_m16),
    25: ("m17-db", _section_m17_db),
    26: ("m19-alerts", _section_m19_alerts),
}


def _section_ids_help() -> str:
    """--help 与错误信息里的可选段清单。"""
    return "、".join(f"{n}={name}" for n, (name, _) in sorted(SECTION_RUNNERS.items()))


def _resolve_section_id(raw: str) -> int | None:
    """把 --sections 的一个值解析成段号；名字里的 `_` 与 `-` 等价。"""
    text = raw.strip().lower().replace("_", "-")
    if text.isdigit() and int(text) in SECTION_RUNNERS:
        return int(text)
    for n, (name, _) in SECTION_RUNNERS.items():
        if text == name:
            return n
    return None


def _run() -> int:
    global TRANSPORT_RETRIES
    TRANSPORT_RETRIES = 0
    section(1, "启动独立实例")
    # 先记下宿主 nginx 的 conf.d。整段跑完后要逐项比对，证明一个字节都没动。
    nginx_before = host_nginx_snapshot()

    ssh(f"pkill -f '[p]anel --data-dir {DIR}' 2>/dev/null; pkill -f '[p]anel-smoke/fake.py' 2>/dev/null; "
        f"docker rm -f {CONTAINER} >/dev/null 2>&1")
    # 先等旧实例退干净，再删数据目录：旧进程若还开着 zaobot.db，删除+重建会让
    # 之后打开同一个路径的两个进程看到不同代的库，正是下面改密竞态的温床。
    if not _wait_instance_gone():
        print("  NOTE  旧冒烟实例 20s 内没有退出，放弃本次运行")
        return 1
    ssh(f"rm -rf {DIR} {FIXTURE} {BDEST} {GDEST} {SITE} {FAKEBIN} {NGX} {WWW} {HOSTW} {DIR}-sched; "
        f"mkdir -p {DIR} {FIXTURE}/a {FIXTURE}/b {FAKEBIN} {NGX}/conf.d {WWW}/a {WWW}/b")
    ssh(f"echo hello > {FIXTURE}/a/x.txt && head -c 200000 /dev/urandom > {FIXTURE}/b/blob.bin")

    # 假 nginx：只回答 -v/-V/-t，见文件头注释
    put(f"{FAKEBIN}/nginx", FAKE_NGINX)
    ssh(f"chmod +x {FAKEBIN}/nginx")
    put(f"{NGX}/nginx.conf", FAKE_NGINX_CONF)

    # PATH 前置：面板的探测与 nginx_test 都按 PATH 找 nginx，找到的就是上面这个。
    # --keep 保留实例时也用内嵌 v2 前端（阶段 D4 起没有 --dev-web）。
    #
    # --trusted-proxy 指向一个不存在的网段：默认配置把 127.0.0.1 当成可信代理
    # （给宿主 nginx 反代用），而冒烟是从本机回环直连的——对端「可信」时
    # X-Forwarded-For 会被正常采信，就测不出「伪造 XFF」这件事了。把可信名单
    # 换成别的网段后，回环对端按不可信处理，与真实直连客户端一致。
    ssh(f"cd /app/github/ZaoBot && (PATH={FAKEBIN}:$PATH setsid nohup ./target/release/zaobot "
        f"--data-dir {DIR} --port {PORT} --bind 127.0.0.1 --trusted-proxy 203.0.113.0/24"
        f" serve > {DIR}/zaobot.log 2>&1 < /dev/null &) ; echo started")

    up = False
    for _ in range(60):
        time.sleep(0.3)
        code, out = curl(f"http://127.0.0.1:{PORT}/api/health")
        if code == 0 and '"ok":true' in out:
            up = True
            break
    check("面板已启动", up, f"127.0.0.1:{PORT}")
    if not up:
        print(ssh(f"tail -20 {DIR}/zaobot.log")[1])
        return 1
    api("GET", "/api/health", label="health")

    # R-18 clean URL：白名单内带 Accept: text/html 返回同一 v2 壳；未知仍 404；
    # JSON 客户端（Accept: application/json）拿不到 HTML。curl 默认 `*/*`，
    # 必须显式带 header，否则按设计就是 404。
    def _clean_code(path: str, accept: str = "text/html") -> str:
        _, out = curl(
            f"-H 'Accept: {accept}' -o /dev/null -w '%{{http_code}}'"
            f" http://127.0.0.1:{PORT}{path}"
        )
        return out.strip()

    _, root_html = curl(f"-H 'Accept: text/html' http://127.0.0.1:{PORT}/")
    check(
        "clean URL：/ 返回 v2 壳",
        _clean_code("/") == "200" and "/next/assets/" in root_html,
        f"status={_clean_code('/')}",
    )
    root_headers = response_headers("/", "text/html")
    files_headers = response_headers("/files", "text/html")
    check(
        "clean URL：/files 200 且 ETag 与 / 相同",
        _clean_code("/files") == "200"
        and bool(files_headers.get("etag"))
        and files_headers.get("etag") == root_headers.get("etag"),
        f"files_etag={files_headers.get('etag')} root_etag={root_headers.get('etag')}",
    )
    for path in ["/databases", "/alerts", "/audit"]:
        code = _clean_code(path)
        check(f"clean URL：{path} 带 text/html 200", code == "200", f"status={code}")
    unknown_code = _clean_code("/nope")
    check("clean URL：未知路径仍 404", unknown_code == "404", f"status={unknown_code}")
    _, json_body = curl(f"-H 'Accept: application/json' http://127.0.0.1:{PORT}/files")
    check(
        "clean URL：/files 的 JSON Accept 是 404 非 HTML",
        _clean_code("/files", "application/json") == "404"
        and '<div id="root">' not in json_body,
        f"body={json_body[:80]!r}",
    )
    health_headers = response_headers("/api/health")
    check(
        "clean URL：/api/health 仍是 JSON",
        _clean_code("/api/health") == "200"
        and health_headers.get("content-type", "").startswith("application/json"),
        f"content-type={health_headers.get('content-type')}",
    )

    section(2, "假模型服务 + 管理员口令")
    put(f"{DIR}/fake.py", FAKE_SERVER)

    ssh(f"(setsid nohup python3 {DIR}/fake.py > {DIR}/fake.log 2>&1 < /dev/null &) ; echo ok")
    fake_up = False
    for _ in range(40):
        time.sleep(0.25)
        code, _ = curl(f"-o /dev/null -X POST -d '{{}}' http://127.0.0.1:{FAKE_PORT}/v1/chat/completions")
        if code == 0:
            fake_up = True
            break
    check("假模型已监听", fake_up, f"127.0.0.1:{FAKE_PORT}")

    # 改密必须等实例完成首次启动（建管理员）后才有意义；上面的就绪只保证
    # 端口能应答，而旧实例的残留应答或新实例迁移与建管理员之间的窗口都可能
    # 让这一条命令失败。重试到成功，失败时把 CLI 原文交给下面的登录断言。
    pw_ok, pw_err = _reset_admin_password()
    if not pw_ok:
        print(f"  NOTE  admin 口令重设 20 次仍未成功：{pw_err}")

    # 首次登录也做有上限的重试，但只重试「服务还没接上」的形态（传输失败 /
    # 429 / 5xx）。401/400 是凭据问题，继续重试只会把失败次数撞成锁定。
    # 不是第一次就成功同样打 NOTE（第几次成功、此前响应去重），不让重试悄悄过关。
    login = {}
    login_code = 0
    login_errors: list[str] = []
    for attempt in range(20):
        login_code, login = api_http("POST", "/auth/login",
                                     {"username": "admin", "password": PASS})
        if "user" in login:
            if attempt:
                distinct = list(dict.fromkeys(login_errors))
                print(f"  NOTE  首次登录第 {attempt + 1} 次才成功；"
                      f"此前响应：" + "；".join(distinct))
            # 采集标签只挂成功的那次响应：第 0 次若是 5xx，夹具会是失败响应。
            # api_http 已把这次尝试的无标签响应写进 INDEX，这里给成功那条补标签。
            if INDEX:
                INDEX[-1]["label"] = "auth-login"
                _write_json("auth-login.json", scrub_doc(login))
            break
        login_errors.append(f"HTTP {login_code} {json.dumps(login, ensure_ascii=False)}")
        if not (login_code < 100 or login_code in (255, 429) or login_code >= 500):
            break
        time.sleep(0.5)
    check("登录成功", "user" in login,
          f"HTTP {login_code}" + ("" if pw_ok else f"；passwd: {pw_err}"))

    # R-04d：数据目录单实例锁。第二个 serve 换一个空闲端口启动，仍必须被锁拒绝；
    # 换端口是为了证明拒绝来自数据目录锁，而不是端口冲突。计时在远端做，
    # 不把 ssh 往返算进「2 秒内退出」。
    key_before = ssh(
        f"sha256sum {DIR}/master.key; ls -a {DIR} | grep '^master' | sort")[1].strip()
    lock_port = _free_port()
    lock_rc, lock_out, lock_err = ssh(
        f"cd /app/github/ZaoBot && t0=$(date +%s%N); "
        f"timeout 5 ./target/release/zaobot --data-dir {DIR} --port {lock_port} "
        f"--bind 127.0.0.1 serve; rc=$?; t1=$(date +%s%N); "
        f"echo elapsed_ms=$(( (t1-t0)/1000000 )) rc=$rc; exit $rc",
        timeout=15)
    m = re.search(r"elapsed_ms=(\d+) rc=(\d+)", lock_out)
    elapsed_ms = int(m.group(1)) if m else -1
    reported_rc = int(m.group(2)) if m else -1
    check("第二个 serve 被数据目录锁拒绝",
          lock_rc != 0 and reported_rc != 0 and "正被另一个面板进程使用" in lock_err,
          (lock_err.strip() or lock_out.strip())[:200])
    check("第二个 serve 2 秒内退出", 0 <= elapsed_ms < 2000,
          f"{elapsed_ms}ms（rc={reported_rc}）")
    code, out = curl(f"http://127.0.0.1:{PORT}/api/health")
    check("第一个实例仍然健康", code == 0 and '"ok":true' in out, f"HTTP {code}")
    key_after = ssh(
        f"sha256sum {DIR}/master.key; ls -a {DIR} | grep '^master' | sort")[1].strip()
    check("master.key 的 sha256 与目录项前后不变",
          bool(key_before) and key_before == key_after,
          "before=" + key_before.replace("\n", " | ")[:160]
          + " after=" + key_after.replace("\n", " | ")[:160])
    info_rc, info_out, info_err = ssh(
        f"cd /app/github/ZaoBot && ./target/release/zaobot --data-dir {DIR} info",
        timeout=30)
    check("zaobot info 不受数据目录锁影响", info_rc == 0 and DIR in info_out,
          f"rc={info_rc} " + (info_err.strip() or info_out.strip())[:160])
    api("GET", "/auth/me", label="auth-me")
    api("GET", "/system/info", label="system-info")

    if SELECTED_SECTIONS is not None:
        # --sections：第 1-2 段已经作为前置跑完，这里只进用户点名的独立段，
        # 不进入下面的第 3-17 段。第 23/25 段要用 Agent 对话，必须先有一个
        # 默认 provider（没有 provider 时 /api/bot/chat 直接 400）；这里按
        # 第 4 段的同一份配置建一个，只为前置，不做第 4 段的断言。
        pid = None
        if SELECTED_SECTIONS & {23, 25}:
            created = api("POST", "/api/providers", {
                "name": "smoke-fake",
                "protocol": "openai",
                "base_url": f"http://127.0.0.1:{FAKE_PORT}/v1",
                "api_key": "sk-smoke-1234567890abcd",
                "model": "fake-1",
            })
            pid = (created.get("item") or {}).get("id")
        if SELECTED_SECTIONS & {18, 20, 24}:
            # 第 18/20/24 段要读写数据目录下的站点目录，WAF / site_create /
            # site_apply 还带 requires: adopted: nginx。面板启动时会自动纳管，
            # 这里再显式调一次（幂等）把时序钉死，不依赖启动预热何时结束。
            adopted = api("POST", "/env/adopt", {"kind": "nginx"})
            ad_ngx = next((c for c in (adopted.get("components") or [])
                           if c.get("kind") == "nginx"), {})
            if ad_ngx.get("managed") is not True:
                print(f"  NOTE  nginx 前置纳管未成功："
                      f"{ad_ngx.get('summary') or adopted}")
        for _n in sorted(SELECTED_SECTIONS):
            SECTION_RUNNERS[_n][1]()
        return _finish(nginx_before, pid)

    section(3, "工具清单（7 只读 + 15 Agent 工具）")
    tools = api("GET", "/api/bot/tools", label="agent-tools")
    names = [t["name"] for t in tools.get("tools", [])]
    # ADR-028：Agent 直接执行剧本，提案页已移除；这两个字段是旧协议的兼容位。
    check("Agent 有执行权（ADR-028）", tools.get("direct_writes") is True)
    check("不再暴露提案工具", tools.get("can_propose") is False)
    check("二十二个工具", len(names) == 22, ", ".join(names))
    # 只留一条带 detail 的：同一个断言写两遍会让 PASS 计数虚高，
    # 而冒烟的 PASS 数是用来判断「这次跑覆盖了多少」的
    check("有 site_list 工具", "site_list" in names, str(sorted(names)))
    check("有 system_updates 与 host_environment 工具",
          "system_updates" in names and "host_environment" in names,
          str(sorted(names)))
    check("含 run_playbook", "run_playbook" in names)
    check(
        "schema 内联且拒绝未知字段",
        all(t["schema"].get("type") == "object" for t in tools.get("tools", [])),
    )

    section(4, "provider CRUD + 探测")
    created = api("POST", "/api/providers", {
        "name": "smoke-fake",
        "protocol": "openai",
        "base_url": f"http://127.0.0.1:{FAKE_PORT}/v1",
        "api_key": "sk-smoke-1234567890abcd",
        "model": "fake-1",
    })
    item = created.get("item", {})
    pid = item.get("id")
    check("创建成功", bool(pid), str(pid))
    check("key 只露后四位", item.get("key_hint") == "****abcd", str(item.get("key_hint")))
    check("首个自动设为默认", item.get("is_default") is True)

    probed = api("POST", f"/providers/{pid}/probe", label="provider-probe")
    check("探测连通", probed.get("reachable") is True, f"{probed.get('latency_ms')}ms")
    check("探测识别工具调用", probed.get("supports_tools") is True)
    api("GET", "/providers", label="providers-list")
    api("GET", "/providers/presets", label="providers-presets")

    section(5, "Agent 对话：观测 → 提议")
    events = chat("这台机器怎么样？顺便备份一下测试目录。", label="chat-propose")
    kinds = [e.get("type") for e in events]
    calls = [e.get("name") for e in events if e.get("type") == "tool_call"]
    results = [e for e in events if e.get("type") == "tool_result"]
    done = next((e for e in events if e.get("type") == "done"), {})

    check("有 step 事件", "step" in kinds)
    check(
        "三轮工具：概况 / 服务 / 提议",
        calls == ["system_overview", "service_list", "propose_playbook"],
        ", ".join(map(str, calls)),
    )
    check("三次都成功", len(results) == 3 and all(r.get("ok") for r in results))
    check("正常结束", done.get("stop") == "completed", f"{done.get('steps')} 步")

    propose_ev = next((r for r in results if r.get("name") == "propose_playbook"), {})
    artifact = propose_ev.get("artifact") or ""
    check("提议带 artifact", artifact.startswith("draft:"), artifact)

    # B-08：带 sensitive 参数的剧本（app_deploy 的 params）不得由 Agent 提议。
    sens_ev = chat("敏感参数剧本提案：请帮我部署 redis，口令写在 params 里。",
                   label="chat-sensitive-rejected")
    sens_results = [e for e in sens_ev if e.get("type") == "tool_result"]
    sens_prop = next((r for r in sens_results if r.get("name") == "propose_playbook"), {})
    check(
        "敏感参数剧本提议被拒",
        sens_prop.get("ok") is False
        and "只能由人直接执行" in (sens_prop.get("preview") or ""),
        str(sens_prop.get("preview") or sens_prop)[:120],
    )
    all_drafts = api("GET", "/drafts?status=all")
    check(
        "敏感参数剧本提议未落草稿",
        all(d.get("playbook_id") != "app_deploy"
            for d in (all_drafts.get("items") or [])),
        str([i.get("playbook_id") for i in (all_drafts.get("items") or [])])[:120],
    )

    # 只读对话的完整事件序列：页面任务要按它写 SSE 渲染。只在采集时多跑一次，
    # 不带参数时行为与以前一致。
    if CAPTURE_DIR:
        obs = chat("只读：这台机器的概况和服务是什么？", label="chat-observe")
        obs_kinds = {e.get("type") for e in obs}
        check("夹具：只读对话含 tool_call / tool_result / done",
              {"tool_call", "tool_result", "done"} <= obs_kinds,
              ",".join(sorted(k for k in obs_kinds if k)))

    section(6, "确认门：批准 → 真执行")
    drafts = api("GET", "/drafts?status=draft", label="drafts-pending")
    items = drafts.get("items") or []
    check("有一条待批准提案", len(items) == 1, f"{len(items)} 条")
    d = items[0] if items else {}
    if d.get("id"):
        api("GET", f"/drafts/{d.get('id')}", label="draft-detail")
    check("提案带理由", bool((d.get("reason") or "").strip()), str(d.get("reason"))[:50])
    plan = [p for s in (d.get("dry_report") or []) for p in (s.get("plan") or [])]
    check("提案带命令计划", any("tar " in p for p in plan), str(plan)[:80])
    check("提案标注非危险", d.get("danger") is False)
    check("提案有有效期", (d.get("expires_in_secs") or 0) > 0, f"{d.get('expires_in_secs')}s")
    check("批准前没落盘", ssh(f"test -d {GDEST} && echo yes || echo no")[1].strip() == "no")

    approved = api("POST", f"/drafts/{d.get('id')}/approve", {"confirm": False},
                   label="draft-approved")
    run = approved.get("run", {})
    check("批准后执行成功", run.get("status") == "ok", str(run.get("status")))
    check("真的产出了备份", ssh(f"ls {GDEST}/*.tar.gz 2>/dev/null | wc -l")[1].strip() == "1")
    check("提案回填 run_id", (approved.get("draft") or {}).get("run_id") == run.get("id"))

    again = api("POST", f"/drafts/{d.get('id')}/approve", {"confirm": False})
    check("重复批准被拒", "error" in again, str(again.get("error"))[:50])

    section(7, "确认门：拒绝")
    chat("再备份一次")
    drafts2 = api("GET", "/drafts?status=draft")
    items2 = drafts2.get("items") or []
    check("第二次提议生成新提案", len(items2) == 1, f"{len(items2)} 条")
    d2 = items2[0] if items2 else {}

    rej = api("POST", f"/drafts/{d2.get('id')}/reject", {"note": "冒烟测试"},
              label="draft-rejected")
    check("驳回成功", rej.get("ok") is True)
    after = api("GET", "/drafts?status=rejected")
    check("状态变为 rejected", any(x.get("id") == d2.get("id") for x in (after.get("items") or [])))
    bad = api("POST", f"/drafts/{d2.get('id')}/approve", {"confirm": False})
    check("已驳回的不能批准", "error" in bad, str(bad.get("error"))[:50])

    section(8, "站点沙箱：建站 + 失败回滚")
    # 用一个自包含的 nginx prefix，绝不碰系统 nginx
    ssh(f"mkdir -p {SITE}/sites-available {SITE}/sites-enabled {SITE}/logs")
    conf = f"""worker_processes 1;
error_log {SITE}/logs/error.log;
pid {SITE}/logs/nginx.pid;
events {{ worker_connections 64; }}
http {{
    access_log {SITE}/logs/access.log;
    client_body_temp_path {SITE}/logs/body;
    proxy_temp_path {SITE}/logs/proxy;
    fastcgi_temp_path {SITE}/logs/fastcgi;
    uwsgi_temp_path {SITE}/logs/uwsgi;
    scgi_temp_path {SITE}/logs/scgi;
    include {SITE}/sites-enabled/*;
}}
"""
    put(f"{SITE}/nginx.conf", conf)

    site_yaml = f"""
id: smoke_site
name: 冒烟建站
description: 沙箱里写配置、启用、校验，不 reload
params:
  - name: domain
    kind: domain
    required: true
  - name: root
    kind: path
    required: true
  - name: conf_root
    kind: path
    default: {SITE}
steps:
  - id: write
    action: file_write
    args:
      path: "{{{{ params.conf_root }}}}/sites-available/{{{{ params.domain }}}}.conf"
      content: |
        server {{
            listen 18080;
            server_name {{{{ params.domain }}}};
            root {{{{ params.root }}}};
        }}
    rollback:
      action: unlink
      args:
        path: "{{{{ params.conf_root }}}}/sites-available/{{{{ params.domain }}}}.conf"
  - id: enable
    action: symlink
    args:
      target: "{{{{ params.conf_root }}}}/sites-available/{{{{ params.domain }}}}.conf"
      link: "{{{{ params.conf_root }}}}/sites-enabled/{{{{ params.domain }}}}.conf"
    rollback:
      action: unlink
      args:
        path: "{{{{ params.conf_root }}}}/sites-enabled/{{{{ params.domain }}}}.conf"
  - id: test
    action: nginx_test
    args:
      conf: "{{{{ params.conf_root }}}}/nginx.conf"
"""
    bad_yaml = site_yaml.replace("listen 18080;", "listen 999999;").replace("id: smoke_site", "id: smoke_site_bad").replace(
        "name: 冒烟建站", "name: 冒烟建站（坏配置）")

    check("导入沙箱剧本", api("POST", "/playbooks", {"yaml": site_yaml}).get("ok") is True)
    check("导入坏配置剧本", api("POST", "/playbooks", {"yaml": bad_yaml}).get("ok") is True)

    ok_run = api("POST", "/playbooks/smoke_site/run", {
        "params": {"domain": "smoke.test", "root": "/tmp", "conf_root": SITE}, "dry_run": False,
    }, label="run-ok")
    check("建站剧本成功", (ok_run.get("run") or {}).get("status") == "ok",
          str((ok_run.get("run") or {}).get("status")))
    check("配置文件已写入", ssh(f"test -f {SITE}/sites-available/smoke.test.conf && echo y || echo n")[1].strip() == "y")
    check("软链已启用", ssh(f"test -L {SITE}/sites-enabled/smoke.test.conf && echo y || echo n")[1].strip() == "y")
    check("nginx -t 通过", any(
        s.get("id") == "test" and s.get("status") == "ok"
        for s in ((ok_run.get("run") or {}).get("report") or [])
    ))

    bad_run = api("POST", "/playbooks/smoke_site_bad/run", {
        "params": {"domain": "bad.test", "root": "/tmp", "conf_root": SITE}, "dry_run": False,
    }, label="run-failed-rollback")
    bad = bad_run.get("run") or {}
    check("坏配置执行失败", bad.get("status") == "failed", str(bad.get("status")))
    rbs = [x for x in (bad.get("report") or [])
           if x.get("status") in ("rolled_back", "rollback_failed")]
    check("失败后有回滚记录", len(rbs) >= 2, f"{len(rbs)} 条")
    check("坏配置的软链已撤销",
          ssh(f"test -e {SITE}/sites-enabled/bad.test.conf && echo y || echo n")[1].strip() == "n")
    check("坏配置的文件已撤销",
          ssh(f"test -e {SITE}/sites-available/bad.test.conf && echo y || echo n")[1].strip() == "n")

    section(9, "容器：自建 throwaway")
    ssh(f"docker rm -f {CONTAINER} 2>/dev/null; "
        f"docker run -d --name {CONTAINER} --entrypoint /bin/sleep postgres:16-alpine 300 >/dev/null 2>&1; echo ok")
    time.sleep(2)
    ps = api("POST", "/playbooks/docker_restart/run", {
        "params": {"container": CONTAINER}, "dry_run": False,
    })
    run_d = ps.get("run") or {}
    steps_d = {x.get("id"): x for x in (run_d.get("report") or [])}
    check("容器重启剧本成功", run_d.get("status") == "ok", str(run_d.get("status")))
    check("重启后状态为 running", (steps_d.get("after") or {}).get("text", "").find("running") >= 0,
          str((steps_d.get("after") or {}).get("text"))[:40])
    check("抓到了容器日志", "logs" in steps_d)

    bad_c = api("POST", "/playbooks/docker_restart/run", {
        "params": {"container": "no-such-container-zzz"}, "dry_run": False,
    })
    check("不存在的容器会失败", (bad_c.get("run") or {}).get("status") == "failed")
    check("容器名注入被拒",
          (api("POST", "/playbooks/docker_restart/run",
               {"params": {"container": "x; rm -rf /"}, "dry_run": True}).get("run") or {}).get("status") == "failed")

    section(10, "定时任务：立即执行 + 自动触发")
    denied_code, denied = api_http("POST", "/schedules", {
        "playbook_id": "app_deploy",
        "params": {"app": "redis", "instance": "zaobot-smoke-sched",
                   "params": "{}", "mode": "deploy"},
        "cron": "*/1 * * * *",
        "enabled": True,
    })
    check("为 app_deploy 创建定时计划被拒",
          denied_code == 400 and "敏感" in (denied.get("error") or ""),
          f"{denied_code} {denied.get('error')}")
    reauth_code, reauth_body = api_http("POST", "/schedules", {
        "playbook_id": "firewall_enable",
        "params": {"manager": "ufw", "zaobot_port": str(PORT)},
        "cron": "*/1 * * * *",
        "enabled": True,
    })
    check("危险剧本创建定时计划被拒（reauth_not_schedulable）",
          reauth_code == 400 and reauth_body.get("code") == "reauth_not_schedulable",
          f"{reauth_code} {reauth_body.get('code')}")
    sc = api("POST", "/schedules", {
        "playbook_id": "backup_dir",
        "params": {"dir": FIXTURE, "dest": f"{DIR}-sched", "keep": "2"},
        "cron": "*/1 * * * *",
        "enabled": True,
    })
    item_sc = sc.get("item") or {}
    check("创建定时计划", bool(item_sc.get("id")), str(item_sc.get("id")))
    check("已算出下次执行", (item_sc.get("next_run_in_secs") or 0) > 0,
          f"{item_sc.get('next_run_in_secs')}s")

    now_run = api("POST", f"/schedules/{item_sc.get('id')}/run", {})
    now_run_id = (now_run.get("run") or {}).get("id") or ""
    check("立即执行可用", (now_run.get("run") or {}).get("trigger") == "scheduler")

    # ADR-028 起后端不再启动调度器；等待窗口内不应出现 scheduler 触发。
    fired = None
    for _ in range(20):
        time.sleep(5)
        runs_now = api("GET", "/runs?limit=20").get("items") or []
        # 立即执行本身也是 trigger=scheduler；必须排除它，否则脚本会把「我刚点的那次」
        # 当成自动触发。ADR-028 要证明的是没有**额外**的定时触发。
        fired = next((r for r in runs_now
                      if r.get("playbook_id") == "backup_dir"
                      and r.get("trigger") == "scheduler"
                      and r.get("id") != now_run_id
                      and r.get("started_at", 0) > (item_sc.get("created_at") or 0)), None)
        if fired:
            break
    check("定时器保持停用（ADR-028）", fired is None,
          f"意外触发：{fired.get('status')}" if fired else "100 秒内没有触发")

    api("GET", "/schedules", label="schedules-list")

    paused = api("PUT", f"/schedules/{item_sc.get('id')}",
                 {"cron": "*/1 * * * *", "params": item_sc.get("params") or {}, "enabled": False})
    check("可以暂停", (paused.get("item") or {}).get("enabled") is False)
    check("暂停后不再排期", (paused.get("item") or {}).get("next_run_in_secs") == 0)
    check("删除定时计划", api("DELETE", f"/schedules/{item_sc.get('id')}").get("ok") is True)

    section(11, "环境探测与写入边界")
    inv = api("GET", "/env", label="env-host")
    check("环境扫描已完成", inv.get("pending") is False)
    present = [c["kind"] for c in inv.get("components", []) if c.get("present")]
    check("探测到组件", len(present) >= 1, ",".join(present))
    check("边界有禁区", len(inv.get("boundary", {}).get("blocked") or []) >= 1,
          str(inv.get("boundary", {}).get("blocked"))[:80])

    blocked = inv["boundary"]["blocked"]
    dirs = [b for b in blocked if not b.endswith((".conf", ".cnf", ".json"))]
    if dirs:
        target = dirs[0].rstrip("/") + "/zaobot-smoke-should-fail.conf"
        guard_yaml = f"""
id: smoke_guard
name: 守门冒烟
description: 往宿主目录写文件，应当被写入边界拒绝。
steps:
  - id: evil
    action: file_write
    args:
      path: {target}
      content: "should not exist"
"""
        api("POST", "/playbooks", {"yaml": guard_yaml})
        g = api("POST", "/playbooks/smoke_guard/run", {"params": {}, "dry_run": False})
        g_run = g.get("run") or {}
        g_step = (g_run.get("report") or [{}])[0]
        check("写入禁区被拒", g_run.get("status") == "failed", str(g_run.get("status")))
        check("拒绝消息说清了原因", "宿主管理" in (g_step.get("error") or ""),
              (g_step.get("error") or "")[:70])
        check("禁区文件确实没被创建",
              ssh(f"test -f {target} && echo yes || echo no")[1].strip() == "no")
        api("DELETE", "/playbooks/smoke_guard")

    unadopted = api("POST", "/playbooks/site_create/run", {
        "params": {"domain": "smoke.test", "root": "/tmp", "site_root": f"{DIR}/nginx"},
        "dry_run": True,
    })
    u_run = unadopted.get("run") or {}
    u_err = ((u_run.get("report") or [{}])[0].get("error") or "")
    if not any(c.get("managed") for c in inv.get("components", [])):
        check("未纳管时建站被拒", u_run.get("status") == "failed", str(u_run.get("status")))
        check("拒绝提示指向纳管", "纳管" in u_err, u_err[:60])

    section(12, "站点生命周期（假 nginx 沙箱）")
    # 整段都在沙箱里：假 nginx 的 prefix 是 {NGX}，站点目录是 {DIR}/nginx。
    # 宿主真实 nginx（宝塔那套，6 个项目在用）的 conf.d 全程只读一次 `ls`。
    check("导入截断建站剧本", api("POST", "/playbooks", {"yaml": TRUNC_CREATE}).get("ok") is True)
    check("导入截断删站剧本", api("POST", "/playbooks", {"yaml": TRUNC_DELETE}).get("ok") is True)

    # 1) 扫描：nginx 必须被认成沙箱里的那个，而不是 /www 下的宝塔
    scanned = api("POST", "/env/scan")
    sc_ngx = next((c for c in scanned.get("components", []) if c.get("kind") == "nginx"), {})
    check("扫描到的是假 nginx", "smoke" in (sc_ngx.get("version") or ""), str(sc_ngx.get("version")))
    check("config_root 指向沙箱", sc_ngx.get("config_root") == NGX, str(sc_ngx.get("config_root")))

    # 2) 纳管：只新增 {NGX}/conf.d/00-zaobot.conf，不改任何已有文件
    adopted = api("POST", "/env/adopt", {"kind": "nginx"}, label="env-adopted")
    ad_ngx = next((c for c in adopted.get("components", []) if c.get("kind") == "nginx"), {})
    check("纳管成功", ad_ngx.get("managed") is True, str(ad_ngx.get("summary"))[:40])
    writable = adopted.get("boundary", {}).get("writable") or []
    check("写白名单含站点目录与 include", NGX_SITE in writable and len(writable) >= 2,
          ",".join(writable))

    # 3) include 入口指向 ZaoBot 自己的 sites-enabled
    inc = ssh(f"cat {NGX}/conf.d/00-zaobot.conf")[1]
    check("include 指向 sites-enabled",
          f"include {NGX_SITE}/sites-enabled/*.conf;" in inc,
          inc.strip().splitlines()[-1] if inc.strip() else "文件不存在")

    # 4) 内置 site_create 只预演：它最后一步是 nginx_reload，会动宿主的 nginx
    real_dry = api("POST", "/playbooks/site_create/run", {
        "params": {"domain": DOMAIN, "root": f"{WWW}/a", "site_root": NGX_SITE},
        "dry_run": True,
    })
    rd = real_dry.get("run") or {}
    check("内置 site_create 预演通过", rd.get("status") == "dry_run", str(rd.get("status")))
    check("预演没有落盘", ssh(f"ls {NGX_SITE}/sites-available | wc -l")[1].strip() == "0")

    # 5) 截断剧本真跑：写配置 → 启用 → nginx -t（不含 reload）
    made = api("POST", "/playbooks/smoke_site_create/run", {
        "params": {"domain": DOMAIN, "root": f"{WWW}/a", "site_root": NGX_SITE, "listen": "8080"},
        "dry_run": False,
    })
    check("截断建站成功", (made.get("run") or {}).get("status") == "ok",
          str((made.get("run") or {}).get("status")))

    sites = api("GET", "/api/sites")
    items = sites.get("items") or []
    s1 = items[0] if items else {}
    check("站点列表 count=1", sites.get("count") == 1, str(sites.get("count")))
    check("域名对得上", s1.get("domain") == DOMAIN, str(s1.get("domain")))
    check("已启用", s1.get("enabled") is True)
    check("标记为 ZaoBot 生成", s1.get("created_by_zaobot") is True)

    # 6) 改站：同域名换 root 与 listen，重跑建站
    changed = api("POST", "/playbooks/smoke_site_create/run", {
        "params": {"domain": DOMAIN, "root": f"{WWW}/b", "site_root": NGX_SITE, "listen": "8090"},
        "dry_run": False,
    })
    check("改站成功", (changed.get("run") or {}).get("status") == "ok",
          str((changed.get("run") or {}).get("status")))
    sites2 = api("GET", "/api/sites")
    items2 = sites2.get("items") or []
    s2 = items2[0] if items2 else {}
    check("改站后仍是 1 个站", sites2.get("count") == 1, str(sites2.get("count")))
    check("listen 已变", "8090" in (s2.get("listen") or []), str(s2.get("listen")))
    check("root 已变", s2.get("root") == f"{WWW}/b", str(s2.get("root")))

    # 7) 假 nginx 的 -t 必须真的在工作：999999 不是合法端口
    bad = api("POST", "/playbooks/smoke_site_create/run", {
        "params": {"domain": "bad.example.com", "root": f"{WWW}/a",
                   "site_root": NGX_SITE, "listen": "999999"},
        "dry_run": False,
    })
    b = bad.get("run") or {}
    b_steps = {x.get("id"): x for x in (b.get("report") or [])}
    check("坏端口被 nginx -t 拒绝", b.get("status") == "failed", str(b.get("status")))
    check("失败点在校验步骤", (b_steps.get("test") or {}).get("status") == "failed",
          str((b_steps.get("test") or {}).get("error"))[:60])
    check("回滚撤掉了软链",
          ssh(f"test -e {NGX_SITE}/sites-enabled/bad.example.com.conf && echo y || echo n")[1].strip() == "n")
    check("回滚撤掉了配置文件",
          ssh(f"test -e {NGX_SITE}/sites-available/bad.example.com.conf && echo y || echo n")[1].strip() == "n")

    # 8) 非法域名：参数校验阶段就该拒，磁盘上不该多东西
    before_evil = ssh(f"ls -1 {NGX_SITE}/sites-available | sort")[1]
    evil = api("POST", "/playbooks/smoke_site_create/run", {
        "params": {"domain": "../etc/passwd", "root": f"{WWW}/a", "site_root": NGX_SITE},
        "dry_run": False,
    })
    e = evil.get("run") or {}
    e_err = ((e.get("report") or [{}])[0].get("error") or "")
    check("非法域名被拒", e.get("status") == "failed", str(e.get("status")))
    check("拒绝消息指向域名", "域名" in e_err, e_err[:60])
    check("非法域名没多出文件",
          ssh(f"ls -1 {NGX_SITE}/sites-available | sort")[1] == before_evil)

    # 9) 内置 site_delete 也只预演（同样含 reload）
    del_dry = api("POST", "/playbooks/site_delete/run", {
        "params": {"domain": DOMAIN, "site_root": NGX_SITE}, "dry_run": True,
    })
    check("内置 site_delete 预演通过",
          (del_dry.get("run") or {}).get("status") == "dry_run",
          str((del_dry.get("run") or {}).get("status")))

    # 10) 截断剧本真删（danger:true → C2b 起真实执行必须带当前密码）
    gone = api("POST", "/playbooks/smoke_site_delete/run", {
        "params": {"domain": DOMAIN, "site_root": NGX_SITE}, "dry_run": False,
        "password": PASS,
    })
    check("截断删站成功", (gone.get("run") or {}).get("status") == "ok",
          str((gone.get("run") or {}).get("status")))
    sites3 = api("GET", "/api/sites")
    check("删完 count=0", sites3.get("count") == 0, str(sites3.get("count")))
    left = ssh(f"ls {NGX_SITE}/sites-available/*.conf {NGX_SITE}/sites-enabled/*.conf "
               f"2>/dev/null | wc -l")[1].strip()
    check("两个目录没有残留站点配置", left == "0", f"剩 {left} 个 .conf")
    check("sites-enabled 完全空",
          ssh(f"ls -A {NGX_SITE}/sites-enabled | wc -l")[1].strip() == "0")

    # 11) 再删一次：require_path 必须把它拦下来（unlink 本身是幂等的）
    twice = api("POST", "/playbooks/smoke_site_delete/run", {
        "params": {"domain": DOMAIN, "site_root": NGX_SITE}, "dry_run": False,
        "password": PASS,
    })
    t = twice.get("run") or {}
    t_err = ((t.get("report") or [{}])[0].get("error") or "")
    check("再删一次失败", t.get("status") == "failed", str(t.get("status")))
    check("错误说清配置不存在", "不存在" in t_err, t_err[:60])

    # 12) 解除纳管
    released = api("POST", "/env/release", {"kind": "nginx"})
    rel_ngx = next((c for c in released.get("components", []) if c.get("kind") == "nginx"), {})
    check("解除纳管", rel_ngx.get("managed") is False, str(rel_ngx.get("summary"))[:40])
    check("include 文件已删",
          ssh(f"test -f {NGX}/conf.d/00-zaobot.conf && echo y || echo n")[1].strip() == "n")

    # 13) 解除后再建站：requires 必须拦住
    orphan = api("POST", "/playbooks/smoke_site_create/run", {
        "params": {"domain": DOMAIN, "root": f"{WWW}/a", "site_root": NGX_SITE},
        "dry_run": False,
    })
    o = orphan.get("run") or {}
    o_err = ((o.get("report") or [{}])[0].get("error") or "")
    check("解除后建站被拒", o.get("status") == "failed", str(o.get("status")))
    check("拒绝提示指向纳管", "纳管" in o_err, o_err[:60])

    # 14) 宿主 nginx 还在跑——整段确实没碰到它
    check("宿主 nginx 仍 active", ssh("systemctl is-active nginx")[1].strip() == "active")

    api("DELETE", "/playbooks/smoke_site_create")
    api("DELETE", "/playbooks/smoke_site_delete")

    section(13, "监控采样")
    # 这一段是唯一能证明「采样器到底有没有在后台跑」的地方：单测能证明
    # `metrics_since` 的聚合对，但证明不了 tokio 任务真的被 spawn 且每 30 秒落一个点。
    audit_before = len(api("GET", "/audit?limit=100").get("items") or [])

    first = api("GET", "/metrics?range=1h")
    first_count = first.get("count")
    check("监控接口返回 1h", first.get("range") == "1h", str(first)[:60])
    # 空表是正常状态：刚启动还没采到点时必须是 200 + count=0，不是 404/500
    check("首查有 count 且不报错",
          isinstance(first_count, int) and "error" not in first, f"count={first_count}")

    # 30 秒一个周期，等 2.5 个周期。**不能缩到 40 秒**——那样只多一个点，
    # 「递增」和「间隔」两条都退化成恒真。
    time.sleep(75)

    m = api("GET", "/metrics?range=1h", label="metrics-1h")
    pts = m.get("points") or []
    count = m.get("count")
    check("等 75 秒后至少 2 个点", isinstance(count, int) and count >= 2, f"count={count}")

    ts = [p.get("ts") or 0 for p in pts]
    check("ts 严格递增", all(a < b for a, b in zip(ts, ts[1:])), str(ts[:4]))
    # 点上的 ts 是**桶的起点**（`(ts/step)*step`），1h 的 step=60，
    # 所以相邻桶差 60 秒，而不是采样间隔 30 秒。断言给 25–75 的余量，
    # 写死 30 会红、写死 60 会在采样漂移时红。
    gaps = [b - a for a, b in zip(ts, ts[1:])]
    check("相邻间隔 25–75 秒",
          bool(gaps) and all(25 <= g <= 75 for g in gaps),
          "前三个 " + ",".join(map(str, gaps[:3])) + "s")
    check("桶对齐到 60 秒", all(t % 60 == 0 for t in ts), f"{len(ts)} 个点")

    cpu_seen = max((p.get("cpu") or 0.0) for p in pts) if pts else 0.0
    mem_seen = max((p.get("mem") or 0.0) for p in pts) if pts else 0.0
    check("cpu 在 0–100", all(0.0 <= (p.get("cpu") or 0.0) <= 100.0 for p in pts),
          f"峰值 {cpu_seen:.1f}%")
    check("mem 在 0–100", all(0.0 <= (p.get("mem") or 0.0) <= 100.0 for p in pts),
          f"峰值 {mem_seen:.1f}%")

    sm = m.get("summary") or {}
    check("峰值不低于均值",
          (sm.get("cpu_max") or 0.0) >= (sm.get("cpu_avg") or 0.0),
          f"max {sm.get('cpu_max')} / avg {sm.get('cpu_avg')}")

    for rng, step in (("6h", 300), ("24h", 900), ("7d", 3600)):
        got = api("GET", f"/metrics?range={rng}")
        check(f"range={rng} 对应 step {step}", got.get("step_secs") == step,
              str(got.get("step_secs")))

    bad_code, _ = api_http("GET", "/api/metrics?range=bogus", label="error-400")
    check("非法 range 返回 400", bad_code == 400, str(bad_code))

    # 采样不写审计。**不能用 len(items) 前后相等来判**：`limit=100` 满了以后，
    # 70 秒里新写 2 条只会挤掉 2 条旧的，长度仍是 100——那条断言会假绿。
    # 硬判据是直接找最近 100 条里有没有 metric/sample 类的 action。
    items = api("GET", "/audit?limit=100").get("items") or []
    bad = [x for x in items
           if "metric" in (x.get("action") or "").lower()
           or "sample" in (x.get("action") or "").lower()]
    check("采样不写审计", not bad,
          f"审计 {audit_before} → {len(items)} 条，命中 {bad[:2]}")

    section(14, "安全审计")
    # 这一段不验具体 finding：FRF 是宝塔装的机器，配置和云主机不一样，
    # 写死「必须有 ssh-root-password」等于把环境当成判据。只测结构与一致性：
    # counts 对得上、排序降序、evidence 非空、severity 在四个合法值里。
    #
    # 本段唯一的硬证据是只读：任何请求之前先记下 SSH 主配置的摘要，全部结束后
    # 再比一次。sha256 相同 = 扫描（含 ?refresh=1 的重扫）一个字节都没写。
    sshd_before = ssh("sha256sum /etc/ssh/sshd_config")[1].split()
    before_hash = sshd_before[0] if sshd_before else ""

    _, sec_code = curl(f"-o /dev/null -w '%{{http_code}}' http://127.0.0.1:{PORT}/api/security")
    check("未登录访问安全接口被拒", sec_code.strip() == "401", sec_code.strip())

    sec = api("GET", "/security", label="security")
    findings = sec.get("findings")
    if not isinstance(findings, list):
        findings = []
    counts = sec.get("counts") or {}
    facts = sec.get("facts") or {}
    check("返回 counts / findings / facts",
          isinstance(sec.get("findings"), list) and bool(counts) and bool(facts),
          ",".join(sorted(sec)))

    # counts 是后端从 findings 算的。这里不信它，自己按 severity 再数一遍——
    # 两份数字对不上是最容易出的低级错误，而它会让「高危 1 项」直接骗人。
    sev_rank = {"high": 0, "medium": 1, "low": 2, "info": 3}
    got = {k: sum(1 for f in findings if f.get("severity") == k) for k in sev_rank}
    check("counts 与 findings 一致",
          all(counts.get(k) == got[k] for k in sev_rank),
          f"接口 {counts} / 实数 {got}")

    ranks = [sev_rank.get(f.get("severity"), 99) for f in findings]
    check("按 severity 降序（high→info）", ranks == sorted(ranks),
          "→".join(f.get("severity") or "?" for f in findings[:6]))

    missing = [str(f.get("id")) for f in findings
               if not all(str(f.get(k) or "").strip() for k in ("id", "severity", "title", "advice"))]
    check("id/severity/title/advice 非空", not missing, str(missing[:3]))

    # ADR-010 明确要求每条都带原始配置行：没有 evidence 的告警没法核实，
    # 用户只能选择相信或忽略，两种都不对。
    no_ev = [str(f.get("id")) for f in findings
             if not (isinstance(f.get("evidence"), list) and f["evidence"]
                     and all(str(e).strip() for e in f["evidence"]))]
    check("每条 finding 都有 evidence", not no_ev, str(no_ev[:3]))

    bad_sev = sorted({str(f.get("severity")) for f in findings} - set(sev_rank))
    check("severity 只用四个合法值", not bad_sev, ",".join(bad_sev))

    sources = (facts.get("ssh") or {}).get("sources") or []
    check("facts.ssh.sources 非空", isinstance(sources, list) and bool(sources),
          ",".join(str(s) for s in sources[:2]))

    # 空数组会让 all() 恒真。面板自己就在监听端口，ss 不可能一条都没有。
    pts = facts.get("ports")
    ok_ports = (isinstance(pts, list) and bool(pts)
                and all(isinstance(p.get("port"), int) and isinstance(p.get("exposed"), bool)
                        for p in pts))
    check("facts.ports 每项有 port/exposed", ok_ports,
          f"{len(pts) if isinstance(pts, list) else '?'} 个监听")

    fw_kind = (facts.get("firewall") or {}).get("kind")
    check("facts.firewall.kind 合法",
          fw_kind in ("ufw", "firewalld", "nftables", "iptables", "none"), str(fw_kind))

    # 可能是 null（拿不到 metadata），但键必须在——前端按它渲染权限那一格。
    zaobot_facts = facts.get("zaobot") or {}
    check("facts.zaobot.key_mode 字段存在", "key_mode" in zaobot_facts, str(zaobot_facts.get("key_mode")))

    # scanned_at 是秒级时间戳。不跨一秒的话，「重扫」和「命中缓存」返回同一个值，
    # 这条断言就退化成恒真——所以先等过一秒再请求。
    first_at = sec.get("scanned_at")
    time.sleep(1.2)
    sec2 = api("GET", "/security?refresh=1")
    second_at = sec2.get("scanned_at")
    check("?refresh=1 强制重扫",
          isinstance(first_at, int) and isinstance(second_at, int) and second_at > first_at,
          f"{first_at} → {second_at}")

    sshd_after = ssh("sha256sum /etc/ssh/sshd_config")[1].split()
    after_hash = sshd_after[0] if sshd_after else ""
    check("安全扫描没有改 SSH 配置",
          len(before_hash) == 64 and before_hash == after_hash,
          f"{before_hash[:12]} → {after_hash[:12]}")

    # 非致命：加固过的机器上 high+medium 为 0 是好事，不该把冒烟跑红。
    hm = got["high"] + got["medium"]
    print(f"  findings {len(findings)} 条：high={got['high']} medium={got['medium']} "
          f"low={got['low']} info={got['info']}")
    if findings:
        print("  id：" + ", ".join(str(f.get("id")) for f in findings[:5]))
    if hm == 0:
        print("  WARN  高危/中危均为 0 条——机器可能已加固，也可能扫描漏判，请人工确认")

    section(15, "站点导入（ADR-011）")
    # 复用第 12 段的沙箱，不新建独立沙箱。两个硬理由：
    #
    #   1. 假 nginx 是**启动面板时**前置进 PATH 的（`PATH={FAKEBIN}:$PATH`）：
    #      进程起来之后再换 PATH 没用。另造一套沙箱 = 第二个假 nginx 根本不会被
    #      找到，那套沙箱测不到「探测推导出的 host_root」，只剩文件复制能测。
    #   2. 沙箱主配置已经 include 了 `{NGX}/conf.d/*.conf`，`pick_site_dir` 正好
    #      把这个目录当成宿主的站点目录。宿主站放进 conf.d 就能出现在
    #      `GET /api/sites/importable` 里，不需要动主配置（动它会影响第 12 段
    #      已经验过的东西）。
    #
    # 代价是 conf.d 里混着纳管写的 00-zaobot.conf，所以下面每条断言都按域名过滤，
    # 不用 items[0]。
    ssh(f"mkdir -p {HOSTW} {NGX}/sites-available")
    put(f"{HOSTW}/extra.conf", "# snippet\n")
    put(f"{HOSTW}/fake.pem", "fake\n")

    # 三条依赖（include / 证书 / 日志）是**故意**带的：配置自包含的话 deps 是空的，
    # 预览那段就退化成「空列表是不是空列表」。
    put(IMP_SRC, (
        "server {\n"
        "    listen 18099;\n"
        f"    server_name {IMP_DOMAIN};\n"
        f"    root {WWW}/a;\n"
        f"    include {HOSTW}/extra.conf;\n"
        f"    ssl_certificate {HOSTW}/fake.pem;\n"
        f"    access_log {HOSTW}/x.log;\n"
        "}\n"
    ))
    ssh(f"ln -sfn {IMP_SRC} {IMP_LINK}")
    check("导入源是软链", ssh(f"test -L {IMP_LINK} && echo y || echo n")[1].strip() == "y")
    check("软链指向 sites-available 的真文件",
          ssh(f"readlink -f {IMP_LINK}")[1].strip() == IMP_SRC,
          ssh(f"readlink {IMP_LINK}")[1].strip())

    # 假 nginx 的 `-t` 只查它自己列出来的目录，漏掉的地方是「静默假绿」（M7 踩过）。
    # 本段新开了 {NGX}/sites-available，所以先证明它真的被扫到，而不是假定。
    put(f"{NGX}/sites-available/zz-coverage.test.conf", "server {\n    listen 999999;\n}\n")
    code_bad_ngx, _, err_bad_ngx = ssh(f"PATH={FAKEBIN}:$PATH nginx -t")
    check("假 nginx -t 覆盖到宿主 sites-available",
          code_bad_ngx != 0 and "invalid port" in err_bad_ngx, err_bad_ngx.strip()[:60])
    ssh(f"rm -f {NGX}/sites-available/zz-coverage.test.conf")
    check("拿掉坏配置后 -t 恢复成功", ssh(f"PATH={FAKEBIN}:$PATH nginx -t")[0] == 0)

    # 第 12 段结尾 release 过 nginx，而 `site_import` 的 requires 是 adopted: nginx。
    # 重新纳管会写 {NGX}/conf.d/00-zaobot.conf——它只有注释和一行 include、没有
    # server 块，所以不会被当成一个「可导入的站」列出来（下面会验证这一点）。
    re_adopt = api("POST", "/env/adopt", {"kind": "nginx"})
    ra = next((c for c in re_adopt.get("components", []) if c.get("kind") == "nginx"), {})
    check("重新纳管 nginx（导入剧本的前置条件）", ra.get("managed") is True,
          str(ra.get("summary"))[:40])

    # 假 systemctl 必须早于任何探测：纳管后的 rescan 会调 `systemctl show`，
    # 记录器要在那一刻就已经在 PATH 里。真身路径先问一次 shell（此时 PATH 还没被污染）。
    real_systemctl = ssh("command -v systemctl")[1].strip() or "/usr/bin/systemctl"
    put(f"{FAKEBIN}/systemctl", FAKE_SYSTEMCTL
        .replace("__REAL__", real_systemctl).replace("__LOG__", SYSTEMCTL_LOG)
        .replace("__ALLOW__", SYSTEMCTL_ALLOW))
    ssh(f"chmod +x {FAKEBIN}/systemctl && : > {SYSTEMCTL_LOG} && rm -f {SYSTEMCTL_ALLOW}")
    api("POST", "/env/scan")   # 让探测在记录器就位后重跑一遍

    # 导入前后要比的宿主快照。**必须在纳管之后取**：纳管会新增 00-zaobot.conf，
    # 拿纳管前的快照去比，会把纳管自己的写入算成「导入改了宿主」。
    host_before = ssh(f"sha256sum {NGX}/conf.d/* {NGX}/sites-available/* 2>/dev/null | sort")[1]
    confd_before = ssh(f"ls -A {NGX}/conf.d | sort")[1]

    # ---- A. importable ----
    imp = api("GET", "/api/sites/importable", label="sites-importable")
    check("host_root 来自 include，等于 conf.d（不是硬拼的 sites-available）",
          imp.get("host_root") == f"{NGX}/conf.d", str(imp.get("host_root")))
    check("host_root_exists", imp.get("host_root_exists") is True)
    check("纳管状态透出为 true", imp.get("adopted") is True)
    imp_items = imp.get("items") or []
    names_imp = [x.get("domain") for x in imp_items]
    target = next((x for x in imp_items if x.get("domain") == IMP_DOMAIN), None)
    check("列表里有 import-me.test", target is not None, f"{len(imp_items)} 项：{names_imp}")
    check("纳管的 00-zaobot.conf 没被当成站", "00-zaobot" not in names_imp, str(names_imp))
    it_imp = target or {}
    check("host 那份没有宝塔指纹 → generator 为 null", it_imp.get("generator") is None,
          str(it_imp.get("generator")))
    check("ZaoBot 里没有同名站 → importable: true", it_imp.get("importable") is True,
          str(it_imp.get("conflict")))
    check("config_path 指向 conf.d 那条软链", it_imp.get("config_path") == IMP_LINK,
          str(it_imp.get("config_path")))

    # ---- B. preview ----
    pv = api("GET", f"/sites/import/preview?source={it_imp.get('config_path') or IMP_LINK}",
         label="site-import-preview")
    check("预览认出域名", pv.get("domain") == IMP_DOMAIN, str(pv.get("domain")))
    dep_list = pv.get("deps") or []
    dep_kinds = {d.get("kind") for d in dep_list}
    check("deps 里同时有 include / certificate / log",
          {"include", "certificate", "log"} <= dep_kinds, ",".join(sorted(dep_kinds)))
    dep_counts: dict[str, int] = {}
    for d in dep_list:
        dep_counts[d.get("kind")] = dep_counts.get(d.get("kind"), 0) + 1
    check("counts 与 deps 按 kind 一一对上",
          pv.get("counts") == dep_counts and sum(dep_counts.values()) == len(dep_list),
          f"{pv.get('counts')} / {dep_counts}")
    steps_txt = "\n".join(pv.get("next_steps") or [])
    check("next_steps 含 systemctl reload nginx", "systemctl reload nginx" in steps_txt,
          steps_txt[:60])
    check("next_steps 不含 /api/", "/api/" not in steps_txt)
    check("next_steps 写的是宿主真实路径", IMP_LINK in steps_txt, steps_txt[:80])
    check("预览无冲突", pv.get("conflict") is None, str(pv.get("conflict")))

    # ---- C. 真跑 ----
    imp_params = {"domain": IMP_DOMAIN, "source": IMP_LINK, "site_root": NGX_SITE}
    imp_dry = api("POST", "/playbooks/site_import/run", {"params": imp_params, "dry_run": True})
    check("导入预演通过", (imp_dry.get("run") or {}).get("status") == "dry_run",
          str((imp_dry.get("run") or {}).get("status")))
    check("预演没落盘", ssh(f"test -e {IMP_DST} && echo y || echo n")[1].strip() == "n")

    imp_run = api("POST", "/playbooks/site_import/run", {"params": imp_params, "dry_run": False})
    r_imp = imp_run.get("run") or {}
    check("导入成功", r_imp.get("status") == "ok", str(r_imp.get("status")))
    # 步骤清单本身就是 ADR-011 决策二 / 五的机器可读证据：没有 enable、没有
    # nginx_test、没有 nginx_reload。将来谁加回其中一步，这条会红。
    ids_imp = [s.get("id") for s in (r_imp.get("report") or [])]
    check("五步且没有 enable / 校验 / reload",
          ids_imp == ["check_source", "check_conflict", "ensure_dir", "copy", "verify"],
          ",".join(map(str, ids_imp)))

    check("配置落在 ZaoBot 的 sites-available",
          ssh(f"test -f {IMP_DST} && echo y || echo n")[1].strip() == "y")
    head_imp = ssh(f"head -c 512 {IMP_DST}")[1]
    check("文件头含「由 ZaoBot 生成」", "由 ZaoBot 生成" in head_imp)
    check("文件头记下了来源与时间", f"从 {IMP_LINK} 导入于" in head_imp,
          (head_imp.splitlines() or [""])[0][:70])
    check("源配置内容原样复制", "listen 18099;" in ssh(f"cat {IMP_DST}")[1])
    # 决策二：不建 sites-enabled 软链。整目录为空比只看一个文件名更强——
    # 顺带排掉「建了个别的名字」这种情况。
    check("sites-enabled 整目录仍为空（没建任何软链）",
          ssh(f"ls -A {NGX_SITE}/sites-enabled | wc -l")[1].strip() == "0")

    sites_imp = api("GET", "/api/sites")
    mine = next((x for x in (sites_imp.get("items") or []) if x.get("domain") == IMP_DOMAIN), {})
    check("站点列表里看得到导入的站", bool(mine), f"count={sites_imp.get('count')}")
    check("状态是 enabled: false", mine.get("enabled") is False, str(mine.get("enabled")))
    check("标记为 ZaoBot 生成（决策七：注释即来源）",
          mine.get("created_by_zaobot") is True)

    # ---- D. 冲突 ----
    imp_again = api("POST", "/playbooks/site_import/run", {"params": imp_params, "dry_run": False})
    ag = imp_again.get("run") or {}
    ag_steps = {s.get("id"): s for s in (ag.get("report") or [])}
    ag_err = (ag_steps.get("check_conflict") or {}).get("error") or ""
    check("再次导入失败（不覆盖）", ag.get("status") == "failed", str(ag.get("status")))
    check("失败点是 check_conflict", (ag_steps.get("check_conflict") or {}).get("status") == "failed",
          ag_err[:60])
    check("报错说清目标仍然存在", "仍然存在" in ag_err, ag_err[:70])

    # 原子写的自检：源是个目录。file_copy 在读之前就判 `is_file()`，所以这条
    # 失败不会在 ZaoBot 目录里留下 broken.test.conf，也不会留下 *.zaobot-tmp。
    before_dir = ssh(f"ls -A {NGX_SITE}/sites-available | sort")[1]
    imp_bad = api("POST", "/playbooks/site_import/run", {
        "params": {"domain": "broken.test", "source": f"{NGX}/sites-available",
                   "site_root": NGX_SITE},
        "dry_run": False,
    })
    bg = imp_bad.get("run") or {}
    bg_err = next((s.get("error") for s in (bg.get("report") or []) if s.get("error")), "")
    check("源是目录时导入失败", bg.get("status") == "failed", str(bg.get("status")))
    check("失败原因说清不是普通文件", "普通文件" in bg_err, bg_err[:60])
    after_dir = ssh(f"ls -A {NGX_SITE}/sites-available | sort")[1]
    check("失败后没留下半成品或 .zaobot-tmp", after_dir == before_dir,
          f"{len(after_dir.splitlines())} 项")
    check("sites-available 里没有 .zaobot-tmp",
          ssh(f"ls {NGX_SITE}/sites-available/*.zaobot-tmp 2>/dev/null | wc -l")[1].strip() == "0")

    # ---- E. 零副作用 ----
    host_after = ssh(f"sha256sum {NGX}/conf.d/* {NGX}/sites-available/* 2>/dev/null | sort")[1]
    print("  宿主站点目录 sha256（导入前）：")
    for line in host_before.splitlines():
        print(f"    {line}")
    print("  宿主站点目录 sha256（导入后）：")
    for line in host_after.splitlines():
        print(f"    {line}")
    check("宿主站点文件的 sha256 前后一致", bool(host_before) and host_before == host_after,
          f"{len(host_before.splitlines())} 个路径")
    check("宿主 conf.d 没多出文件", ssh(f"ls -A {NGX}/conf.d | sort")[1] == confd_before,
          f"{len(confd_before.splitlines())} 项")

    # ---- 决策五：没 reload。判据是记录器，不是推理 ----
    calls = ssh(f"cat {SYSTEMCTL_LOG} 2>/dev/null")[1]
    reloads = [l for l in calls.splitlines() if "reload" in l]
    print("  systemctl 调用记录（zaobot 进程的 PATH 里那个记录器写的）：")
    for line in calls.splitlines():
        print(f"    {line}")
    check("systemctl 记录器确实在工作（不是空日志假绿）", bool(calls.strip()),
          f"{len(calls.splitlines())} 次调用")
    check("整个导入期间一次 reload 都没调用", not reloads, str(reloads[:2]) or "0 次")
    check("宿主 nginx 仍 active", ssh("systemctl is-active nginx")[1].strip() == "active")

    # ---- F. 启用 / 停用：可逆 ----
    #
    # A–E 证明的是「导入进来了、没启用」。这一段是同一个故事的下一步，不是新故事：
    #
    #     导入 → 未启用 → 启用 → 停用 → 再启用 → 再停用
    #
    # 为什么必须真跑：单测断言的是「site_disable 的步骤里没有 remove_conf」——
    # 那是**剧本文本**的性质。跑完之后配置还在不在、软链指向对不对，只有跑一遍
    # 才知道。这也是「可逆」这个承诺唯一能被证伪的地方。
    #
    # 两个前置必须先处理，否则这一段只会得到假绿：
    #
    #   1. 两个剧本都含 nginx_reload（reload → is-active），真跑会重载宿主那 6 个
    #      生产站。记录器默认拒绝改写状态（导入那一段的判据靠它），这里用一个
    #      显式放行文件把这两步变成「记录 + 返回 0」，一个字节都不发给宿主的 nginx。
    #   2. 假 nginx 的 `-t` 必须能看见 {NGX_SITE}/sites-enabled——启用唯一的产物
    #      就是那里的一条链。只查 sites-available 时，链指向哪里、内容坏不坏都测
    #      不出来（M7 的假绿）。下面先用一条**放在所有被扫目录之外**的坏配置单独
    #      验一次 coverage，再进正题。
    print("  ---- F. 启用 / 停用：可逆 ----")
    en_params = {"domain": IMP_DOMAIN, "site_root": NGX_SITE, "nginx_unit": "nginx"}
    en_link = f"{NGX_SITE}/sites-enabled/{IMP_DOMAIN}.conf"

    # 第 13 条（sha256 不变）的比较基准。取不到就说明前面的导入其实没成，
    # 那时拿两个空串去比会假绿——所以先把基准本身钉住。
    raw_sha = ssh(f"sha256sum {IMP_DST} 2>/dev/null")[1].split()
    sha_import = raw_sha[0] if raw_sha else ""
    check("拿到导入后配置的 sha256（第 13 条的比较基准）", len(sha_import) == 64, sha_import[:12])

    # 起点：配置在、链接不在。后面每条断言都建立在这个前提上，起点错了就全在测别的事。
    pre = ssh(f"test -f {IMP_DST} && echo file || echo -; "
              f"test -e {en_link} && echo link || echo -")[1].split()
    check("启用前：配置在、sites-enabled 没有链接", pre == ["file", "-"], " ".join(pre))

    # 假 nginx -t 对 sites-enabled 的覆盖必须**单独**验证：坏配置放在 {DIR}/ngx-bad
    # 里（不在上面任何被扫目录中），唯一的入口是 sites-enabled 里那条链。若 -t 仍
    # 返回 0，说明它根本没顺着链读过去——那「启用」这一步的校验就是假绿。
    ssh(f"mkdir -p {DIR}/ngx-bad && ln -sfn {DIR}/ngx-bad/zz.conf {NGX_SITE}/sites-enabled/zz-coverage.conf")
    put(f"{DIR}/ngx-bad/zz.conf", "server {\n    listen 999999;\n}\n")
    cov_code, _, cov_err = ssh(f"PATH={FAKEBIN}:$PATH nginx -t")
    check("假 nginx -t 覆盖到 ZaoBot 的 sites-enabled",
          cov_code != 0 and "invalid port" in cov_err, cov_err.strip()[:60])
    ssh(f"rm -f {NGX_SITE}/sites-enabled/zz-coverage.conf {DIR}/ngx-bad/zz.conf")
    check("拿掉坏链接后 -t 恢复成功", ssh(f"PATH={FAKEBIN}:$PATH nginx -t")[0] == 0)
    check("coverage 探针没留下东西",
          ssh(f"ls -A {NGX_SITE}/sites-enabled | wc -l")[1].strip() == "0")

    # 开放行窗口，并把日志清零：下面的 reload 计数只统计启用/停用这一段。
    ssh(f": > {SYSTEMCTL_LOG} && : > {SYSTEMCTL_ALLOW}")

    # 这一段自己的宿主快照：启用/停用只该动 ZaoBot 的 sites-enabled，
    # 一个字节都不该落到宿主的 conf.d / sites-available 上。
    host_cycle_before = ssh(f"sha256sum {NGX}/conf.d/* {NGX}/sites-available/* 2>/dev/null | sort")[1]
    confd_cycle_before = ssh(f"ls -A {NGX}/conf.d | sort")[1]

    # ---- 启用 ----
    en1 = api("POST", "/playbooks/site_enable/run", {"params": en_params, "dry_run": False})
    r_en1 = en1.get("run") or {}
    en1_err = next((s.get("error") for s in (r_en1.get("report") or []) if s.get("error")), "")
    check("启用成功", r_en1.get("status") == "ok",
          f"{r_en1.get('status')} {en1_err[:60]}".strip())
    ids_en1 = [s.get("id") for s in (r_en1.get("report") or [])]
    check("六步全跑（含 test 与 reload）",
          ids_en1 == ["check_conf", "ensure_dir", "enable", "test", "reload", "verify"],
          ",".join(map(str, ids_en1)))

    # test -L 而不是 test -e：普通文件放在 sites-enabled 里也会让「存在」成立，
    # 而那种「启用」不是本剧本做的，site_disable 的 unlink 也收不回来。
    check("sites-enabled 里那条是软链（test -L，不是 test -e）",
          ssh(f"test -L {en_link} && echo y || echo n")[1].strip() == "y")
    check("软链指向 sites-available 的真文件",
          ssh(f"readlink -f {en_link}")[1].strip() == IMP_DST,
          ssh(f"readlink {en_link}")[1].strip()[:70])

    sites_en = api("GET", "/api/sites")
    me_en = next((x for x in (sites_en.get("items") or []) if x.get("domain") == IMP_DOMAIN), {})
    check("GET /api/sites: enabled 变 true", me_en.get("enabled") is True,
          str(me_en.get("enabled")))
    check("启用后列表仍只有一个站", sites_en.get("count") == 1, str(sites_en.get("count")))

    # ---- 停用 ----
    dis1 = api("POST", "/playbooks/site_disable/run", {"params": en_params, "dry_run": False})
    r_dis1 = dis1.get("run") or {}
    dis1_err = next((s.get("error") for s in (r_dis1.get("report") or []) if s.get("error")), "")
    check("停用成功", r_dis1.get("status") == "ok",
          f"{r_dis1.get('status')} {dis1_err[:60]}".strip())
    # 步骤清单是「停用 ≠ 删除」的机器可读证据：没有 remove_conf。将来谁加回去，
    # 这条会红——但仅这条不够（它只看文本），所以下面还有磁盘与 API 的实测。
    ids_dis1 = [s.get("id") for s in (r_dis1.get("report") or [])]
    check("六步且没有 remove_conf",
          ids_dis1 == ["check_conf", "check_enabled", "disable", "test", "reload", "verify"],
          ",".join(map(str, ids_dis1)))

    check("sites-enabled 里那条链接消失",
          ssh(f"test -e {en_link} && echo y || echo n")[1].strip() == "n")
    check("sites-available 的配置还在（停用 ≠ 删除）",
          ssh(f"test -f {IMP_DST} && echo y || echo n")[1].strip() == "y")

    sites_dis = api("GET", "/api/sites")
    items_dis = sites_dis.get("items") or []
    me_dis = next((x for x in items_dis if x.get("domain") == IMP_DOMAIN), {})
    check("停用后列表里仍看得到它（不是消失了）", bool(me_dis),
          f"count={sites_dis.get('count')} 域名={[x.get('domain') for x in items_dis]}")
    check("GET /api/sites: enabled 变 false", me_dis.get("enabled") is False,
          str(me_dis.get("enabled")))

    # ---- 可逆：再来一轮 ----
    en2 = api("POST", "/playbooks/site_enable/run", {"params": en_params, "dry_run": False})
    r_en2 = en2.get("run") or {}
    check("再启用成功", r_en2.get("status") == "ok", str(r_en2.get("status")))
    check("再启用后链接又出现",
          ssh(f"test -L {en_link} && echo y || echo n")[1].strip() == "y")

    dis2 = api("POST", "/playbooks/site_disable/run", {"params": en_params, "dry_run": False})
    r_dis2 = dis2.get("run") or {}
    check("再停用成功", r_dis2.get("status") == "ok", str(r_dis2.get("status")))
    check("两轮后 sites-enabled 整目录为空",
          ssh(f"ls -A {NGX_SITE}/sites-enabled | wc -l")[1].strip() == "0")

    # 第 13 条：两轮下来配置文件的 sha256 与导入时相同。这条证明 enable/disable
    # 只动软链、不碰内容——「配置被静默重写」是这套设计最怕的失败，它不带任何
    # 症状：站点照常上线，证书路径 / snippet include / 宝塔标记全没了。
    raw_sha_after = ssh(f"sha256sum {IMP_DST} 2>/dev/null")[1].split()
    sha_after = raw_sha_after[0] if raw_sha_after else ""
    check("配置内容一个字节没动（sha256 与导入时相同）",
          len(sha_after) == 64 and sha_after == sha_import,
          f"{sha_import[:12]} → {sha_after[:12]}")

    # ---- reload 到底被调了几次 ----
    # 放行窗口里 reload 是「模拟成功」，所以「剧本 ok」证明不了它真被调用过。
    # 这里按日志条数数：四次剧本 = 四次 reload，每次后面紧跟一次 is-active 存活确认。
    cycle_calls = ssh(f"cat {SYSTEMCTL_LOG} 2>/dev/null")[1]
    cycle_reloads = [l for l in cycle_calls.splitlines() if l.startswith("reload ")]
    cycle_actives = [l for l in cycle_calls.splitlines() if l.startswith("is-active ")]
    print("  启用/停用期间的 systemctl 调用（窗口内只记录，不执行）：")
    for line in cycle_calls.splitlines():
        print(f"    {line}")
    check("四次剧本各 reload 一次，且都点名 nginx",
          cycle_reloads == ["reload nginx"] * 4, ",".join(cycle_reloads) or "0 次")
    check("reload 之后的 is-active 存活确认没被跳过",
          cycle_actives == ["is-active nginx"] * 4, ",".join(cycle_actives) or "0 次")
    check("两轮启用/停用后宿主 nginx 仍 active",
          ssh("systemctl is-active nginx")[1].strip() == "active")

    # 关窗口。之后 reload 又会回到「拒绝」——下一段面对的记录器行为与预期一致。
    ssh(f"rm -f {SYSTEMCTL_ALLOW}")
    host_cycle_after = ssh(f"sha256sum {NGX}/conf.d/* {NGX}/sites-available/* 2>/dev/null | sort")[1]
    check("启用/停用没碰宿主的站点目录",
          bool(host_cycle_before) and host_cycle_before == host_cycle_after,
          f"{len(host_cycle_before.splitlines())} 个路径")
    check("启用/停用期间宿主 conf.d 没多出文件",
          ssh(f"ls -A {NGX}/conf.d | sort")[1] == confd_cycle_before,
          f"{len(confd_cycle_before.splitlines())} 项")

    # 撤掉记录器，后面的段落面对的是真 systemctl
    ssh(f"rm -f {FAKEBIN}/systemctl")

    # ------------------------------------------------------------------
    # 16. 上线基线（ADR-013 §11，M12-03 的端到端验证）
    #
    # 全部用一个不存在的用户名。不要拿 admin 试——锁住 admin 后面的段落就全挂了。
    # 顺序有讲究：XFF 那 6 次会把 nobody-smoke 锁住，所以计时比较必须换一个
    # 还没被锁的未知用户（nobody-timing），否则测到的是 429 的快速返回。
    # ------------------------------------------------------------------
    section(16, "上线基线（ADR-013 §11）")

    # 1) 伪造 XFF 不能绕过锁定：每次换一个伪造源地址，第 6 次必须是 429。
    # R-04e：ssh() 的通用重发只在「远端命令确定没开始」时生效；开始了又断的
    # 本轮判为无效。这里不再有专用重发。
    codes: list[int] = []
    for i in range(1, 7):
        code, _ = api_http(
            "POST", "/api/auth/login",
            {"username": "nobody-smoke", "password": "wrong-password-1"},
            headers=[f"X-Forwarded-For: 10.9.9.{i}"], auth=False,
            label="error-429" if i == 6 else None,
        )
        codes.append(code)

    # 2) 审计里记的是真实对端，不是伪造头里的地址。
    # 顺带把 login_failed 条数放进上一条的失败信息：传输失败时「请求到底
    # 有没有到面板并被计一次失败」看 codes 是分不出来的（若被计了，第 6 次
    # 会提前变成 429）。条数能让下次一眼判断，而不用猜。
    audit_rows = api("GET", "/audit?limit=60").get("items") or []
    failed_rows = [x for x in audit_rows
                   if x.get("action") == "login_failed"
                   and x.get("username") == "nobody-smoke"]
    check("伪造 XFF 不能绕过锁定",
          codes == [401, 401, 401, 401, 401, 429],
          ",".join(map(str, codes))
          + f"；审计 login_failed={len(failed_rows)} 条（正常应为 5）")
    last_ip = failed_rows[0].get("ip") if failed_rows else None
    check("审计里记的是真实对端",
          last_ip == "127.0.0.1" and "10.9.9." not in str(last_ip), str(last_ip))

    # 3) 跨站 POST 被拒，同源放行。两个都用同一个新用户，避免污染上面的锁。
    cross_code, _ = api_http(
        "POST", "/api/auth/login",
        {"username": "nobody-smoke-2", "password": "wrong-password-2"},
        headers=["Sec-Fetch-Site: cross-site"], auth=False)
    check("跨站 POST 被拒", cross_code == 403, str(cross_code))

    same_code, _ = api_http(
        "POST", "/api/auth/login",
        {"username": "nobody-smoke-2", "password": "wrong-password-2"},
        headers=["Sec-Fetch-Site: same-origin"], auth=False)
    check("同源 POST 放行（错口令返回 401 而不是 403）", same_code == 401, str(same_code))

    origin_code, _ = api_http(
        "POST", "/api/auth/login",
        {"username": "nobody-smoke-2", "password": "wrong-password-2"},
        headers=["Origin: http://evil.example"], auth=False)
    check("Origin 不匹配被拒", origin_code == 403, str(origin_code))

    # 4) 安全响应头：静态入口与 API 都要有。CSP 只验证存在，内容随前端切换再收紧。
    h_root = response_headers("/")
    h_health = response_headers("/api/health")
    need_headers = ["content-security-policy", "x-frame-options",
                    "x-content-type-options", "referrer-policy"]
    missing = [f"{p}:{k}" for p, h in (("/", h_root), ("/api/health", h_health))
               for k in need_headers if not h.get(k)]
    check("安全响应头齐全（/ 与 /api/health）", not missing, ",".join(missing[:4]))
    check("XFO=DENY、nosniff、referrer-policy",
          h_root.get("x-frame-options") == "DENY"
          and h_root.get("x-content-type-options") == "nosniff"
          and bool(h_root.get("referrer-policy"))
          and h_health.get("x-frame-options") == "DENY"
          and h_health.get("x-content-type-options") == "nosniff",
          f"/={h_root.get('x-frame-options')} api={h_health.get('x-frame-options')}")
    check("/api/health 有 cache-control: no-store",
          h_health.get("cache-control") == "no-store", str(h_health.get("cache-control")))

    # 5) 未知用户与错口令耗时相当。admin 的 5 次里只有 4 次是错的：
    #    错、错、成功（清零）、错、错——不能把 admin 锁住。
    def _median(values: list[float]) -> float:
        values = sorted(values)
        n = len(values)
        return values[n // 2] if n % 2 else (values[n // 2 - 1] + values[n // 2]) / 2

    admin_times = [login_timing("admin", "definitely-wrong") for _ in range(2)]
    admin_times.append(login_timing("admin", PASS))
    admin_times += [login_timing("admin", "definitely-wrong") for _ in range(2)]
    unknown_times = [login_timing("nobody-timing", "definitely-wrong") for _ in range(5)]
    raw_admin, raw_unknown = list(admin_times), list(unknown_times)
    admin_times = [t for t in admin_times if t > 0]
    unknown_times = [t for t in unknown_times if t > 0]
    a_med = _median(admin_times) if admin_times else 0.0
    u_med = _median(unknown_times) if unknown_times else 0.0
    check("未知用户不是瞬间返回",
          len(admin_times) >= 4 and len(unknown_times) >= 4 and u_med >= a_med / 2,
          f"未知 {u_med * 1000:.0f}ms（{len(unknown_times)}/{len(raw_unknown)}）"
          f" vs admin {a_med * 1000:.0f}ms（{len(admin_times)}/{len(raw_admin)}）")

    # 6) 请求体上限：2 MB 的 JSON 打登录接口，必须在进 JSON 解析前就 413。
    put(f"{DIR}/big-login.json",
        '{"username":"nobody-big","password":"' + "A" * (2 * 1024 * 1024) + '"}')
    big_code = post_raw_code(f"{DIR}/big-login.json", "/api/auth/login")
    check("2 MB 请求体被拒", big_code == "413", big_code)
    ssh(f"rm -f {DIR}/big-login.json")

    # 7) 最后确认 admin 没被连带锁住——IP 计数远低于 20。
    final_code, final_login = api_http(
        "POST", "/api/auth/login", {"username": "admin", "password": PASS}, auth=False)
    check("admin 没被连带锁住",
          final_code == 200
          and (final_login.get("user") or {}).get("username") == "admin",
          str(final_code))

    section(17, "手动剧本 + 审计 + 边界")
    dry = api("POST", "/playbooks/backup_dir/run", {
        "params": {"dir": FIXTURE, "dest": BDEST, "keep": "2"},
        "dry_run": True,
    }, label="run-dry")
    check("预演状态正确", (dry.get("run") or {}).get("status") == "dry_run")
    check("预演不落盘", ssh(f"test -d {BDEST} && echo yes || echo no")[1].strip() == "no")

    for _ in range(2):
        time.sleep(1.1)
        api("POST", "/playbooks/backup_dir/run", {
            "params": {"dir": FIXTURE, "dest": BDEST, "keep": "2"},
            "dry_run": False,
        })
    kept = ssh(f"ls {BDEST}/*.tar.gz | wc -l")[1].strip()
    check("按份数清理旧备份", kept == "2", f"剩下 {kept} 份")

    rbad = api("POST", "/playbooks/service_restart/run", {
        "params": {"unit": "nginx; rm -rf /"}, "dry_run": True,
    }, label="run-invalid-params")
    steps = (rbad.get("run") or {}).get("report") or []
    check(
        "非法 unit 被拦",
        (rbad.get("run") or {}).get("status") == "failed",
        str(steps)[:70],
    )

    # 夹具按任务书固定为 limit=60；断言用更大的窗口——第 16 段会写入约 20 条
    # 登录审计，60 条已经装不下第 6 段的批准/驳回记录（这不是行为变化，是窗口问题）。
    audit = api("GET", "/audit?limit=60", label="audit")
    audit_wide = api("GET", "/audit?limit=200")
    actions = [a.get("action") for a in audit_wide.get("items", [])]
    check("批准落审计", "draft_approved" in actions, ",".join(map(str, actions[:6])))
    check("驳回落审计", "draft_rejected" in actions)
    check("执行落审计", "playbook_run" in actions)

    api("GET", "/playbooks", label="playbooks-list")
    api("GET", "/playbooks/backup_dir", label="playbook-detail")
    api("GET", "/runs?limit=60", label="runs-list")
    api("GET", "/api/no-such-endpoint-smoke", label="error-404")

    if CAPTURE_DIR:
        # 三种站点状态（已启用 / 未启用 / 已导入）只在采集时需要同时存在：
        # 第 15 段结束时导入的站（未启用）还在，纳管也还在；这里再用截断剧本
        # 建两个站，其中一个只摘掉沙箱里的软链——不碰宿主的 nginx。
        api("POST", "/playbooks", {"yaml": TRUNC_CREATE})
        for dom in ("fixture-live.test", "fixture-off.test"):
            api("POST", "/playbooks/smoke_site_create/run", {
                "params": {"domain": dom, "root": f"{WWW}/a",
                           "site_root": NGX_SITE, "listen": "8080"},
                "dry_run": False,
            })
        ssh(f"rm -f {NGX_SITE}/sites-enabled/fixture-off.test.conf")
        sites_fx = api("GET", "/api/sites", label="sites-list")
        states = {(x.get("domain"), x.get("enabled"))
                  for x in (sites_fx.get("items") or [])}
        check("夹具：sites-list 含已启用/未启用/已导入三种站",
              ("fixture-live.test", True) in states
              and ("fixture-off.test", False) in states
              and (IMP_DOMAIN, False) in states,
              ",".join(f"{d}:{e}" for d, e in sorted(states)))
        api("GET", "/api/sites/fixture-live.test", label="site-detail")

    unauth_code, _ = api_http("GET", "/api/drafts", auth=False, label="error-401")
    check("未登录访问被拒", unauth_code == 401, str(unauth_code))

    # 18. 安全冲刺（S-09）：全部在假二进制沙箱里，跑完自撤。
    _section_security()

    # 19. 容器链路：真实 Docker，但只碰 zaobot-smoke- 前缀。
    _section_containers()

    # 20. 站点类型（B-01）：PHP / 反代 / HTML，假 nginx 沙箱，不 reload。
    _section_site_types()

    # 21. 应用商店（B-05）：catalog → whoami/redis 部署 → 两步卸载。
    _section_appstore()

    # 22. 运行环境（B-06a）：只读状态 + 两个预演；假命令，不装宿主包。
    _section_runtimes()

    # 23. 文件链路（M15-02）：CRUD → 安全 → 上传下载 → 审计；沙箱自删。
    _section_files()

    # 24. M16 站点增强（M16-03~06）：证书库 / HTTPS / 日志片段 / 备份 +
    #     Pebble ACME（只连本机 Pebble，宿主 nginx/letsencrypt 零触碰）。
    _section_m16()

    # 25. M17 数据库链路（M17-06）：一次性 Docker MariaDB / PostgreSQL；
    #     清单 → 连接/探测 → 两个生命周期 → 备份删除 → 容器与连接清理。
    _section_m17_db()

    # 26. M19 告警链路（M19-05）：规则 CRUD/test → 真实 60 秒评估器
    #     pending→firing→resolved→disabled/error；直写沙箱 metrics 喂点，
    #     接收器只绑 127.0.0.1，段内清理规则/接收器/插入行。
    _section_m19_alerts()

    return _finish(nginx_before, pid)


def _finish(nginx_before: list[str], pid: str | None) -> int:
    """收尾：清理/保留、宿主 nginx 快照比对、汇总与退出码。

    正常全量运行与 --sections 过滤共用这一份，保证汇总格式和退出码语义一致。
    """
    if not KEEP:
        print("清理")
        api("DELETE", f"/providers/{pid}")
        _cleanup_remote()
        check("沙箱已清理",
              ssh(f"ls -d {FAKEBIN} {NGX} {WWW} {HOSTW} 2>/dev/null | wc -l")[1].strip() == "0")
    else:
        print("保留实例（--keep）")

    # 宿主真实 nginx 的配置目录必须逐项一致：这条是整段的免责证明
    nginx_after = host_nginx_snapshot()
    print("  宿主真实 nginx 配置（跑之前）：")
    for line in nginx_before:
        print(f"    {line}")
    print("  宿主真实 nginx 配置（跑之后）：")
    for line in nginx_after:
        print(f"    {line}")
    check("宿主 nginx 配置目录未变", nginx_before == nginx_after,
          f"{len(nginx_before)} 行快照")

    if KEEP:
        print()
        print("实例已保留。在 Windows 上开一条隧道：")
        print("  ssh -N -L 20077:127.0.0.1:20077 frf")
        print("然后打开 http://localhost:20077/")
        print(f"  账号 admin    口令 {PASS}")
        print("用完清理：python scripts/smoke-agent.py --cleanup")

    print()
    if failures:
        print(f"失败 {len(failures)} 项：{', '.join(failures)}"
              f"（本轮传输重发 {TRANSPORT_RETRIES} 次）")
        return EXIT_FAIL
    print(f"全部通过：观测 → 提议 → 人批准 → 真执行，全链路在真实二进制上跑通"
          f"（本轮传输重发 {TRANSPORT_RETRIES} 次）")
    return 0


REQUIRED_FIXTURES = [
    "health", "auth-login", "auth-me", "system-info", "agent-tools",
    "providers-list", "providers-presets", "provider-probe",
    "chat-observe", "chat-propose",
    "drafts-pending", "draft-detail", "draft-approved", "draft-rejected",
    "playbooks-list", "playbook-detail",
    "run-dry", "run-ok", "run-failed-rollback", "run-invalid-params", "runs-list",
    "schedules-list", "env-host", "env-adopted",
    "sites-list", "site-detail", "sites-importable", "site-import-preview",
    "metrics-1h", "security", "audit",
    "error-401", "error-400", "error-404", "error-429",
]


def capture_start(path: str) -> None:
    global CAPTURE_DIR, RAW_DIR
    CAPTURE_DIR = os.path.abspath(path)
    RAW_DIR = os.path.join(CAPTURE_DIR, "raw")
    os.makedirs(RAW_DIR, exist_ok=True)
    # 原始响应与 index 都放 raw/。既有具名夹具（health.json 等）**不删**，
    # 本次采集到的同名夹具会逐个覆盖。
    for name in os.listdir(RAW_DIR):
        if name.endswith(".json"):
            os.unlink(os.path.join(RAW_DIR, name))
    # 早期版本把序列文件写在 fixtures/ 根上，顺手清掉这些采集产物。
    for name in os.listdir(CAPTURE_DIR):
        if not name.endswith(".json"):
            continue
        if name.startswith(("GET_", "POST_", "PUT_", "DELETE_", "agent-chat.")) or name == "index.json":
            os.unlink(os.path.join(CAPTURE_DIR, name))
    SCRUB_CTX["hostname"] = ssh("hostname")[1].strip()
    raw_names = ssh("docker ps -a --format '{{.Names}}'")[1].splitlines()
    SCRUB_CTX["containers"] = {
        n.strip(): f"svc-{i}"
        for i, n in enumerate(
            [x.strip() for x in raw_names if x.strip() and x.strip() != CONTAINER], 1)
    }
    print(f"采集模式：{CAPTURE_DIR}（原始响应 → {RAW_DIR}）")


def _string_values(v, skip_keys=("kind", "label")):
    """递归取所有字符串值。跳过 kind/label 这类声明性字段：它们不是环境数据。

    非要跳过它们的原因是宿主机上有个容器就叫 `postgres`，而 `postgres` 同时
    是 /env 组件的 kind。把 kind 也算作泄漏的话，自检只能靠改坏契约才通过。
    """
    if isinstance(v, str):
        yield v
    elif isinstance(v, list):
        for x in v:
            yield from _string_values(x, skip_keys)
    elif isinstance(v, dict):
        for k, x in v.items():
            if k in skip_keys:
                continue
            yield from _string_values(x, skip_keys)


def _mask_whitelist(s: str) -> str:
    """把安全端口白名单里的进程名抹掉，再做容器名搜索。

    宿主机上有个容器就叫 `postgres`，而 `postgres` 同时是白名单进程名
    （5432 的对端进程）。它是一个合规的系统标识，不是容器泄漏的证据。
    """
    for word in PORT_WHITELIST:
        s = re.sub(r"(?<![A-Za-z0-9_.-])" + re.escape(word) + r"(?![A-Za-z0-9_.-])", "", s)
    return s


def _scan_hits(paths: list[str], needles: list[tuple[str, str]],
               container_names: list[str] | None = None
               ) -> list[tuple[str, str]]:
    container_names = [n for n in (container_names or []) if n]
    patterns = [(n, re.compile(r"(?<![A-Za-z0-9_.-])" + re.escape(n)
                               + r"(?![A-Za-z0-9_.-])")) for n in container_names]
    hits = []
    for path in paths:
        try:
            with open(path, encoding="utf-8", errors="replace") as f:
                raw = f.read()
        except OSError:
            continue
        low = raw.lower()
        needle_hit = next((label for label, needle in needles if needle.lower() in low), None)
        if needle_hit:
            hits.append((os.path.basename(path), needle_hit))
            continue
        if not patterns:
            continue
        try:
            doc = json.loads(raw)
        except json.JSONDecodeError:
            continue
        values = [_mask_whitelist(s) for s in _string_values(doc)]
        for name, pat in patterns:
            if any(pat.search(s) for s in values):
                hits.append((os.path.basename(path), f"容器名 {name}"))
                break
    return hits


def _load_fixture(name: str):
    path = os.path.join(CAPTURE_DIR or "", f"{name}.json")
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def validate_named_fixtures() -> bool:
    missing = [n for n in REQUIRED_FIXTURES
               if not os.path.exists(os.path.join(CAPTURE_DIR or "", f"{n}.json"))]
    if missing:
        print(f"  具名夹具缺失 {len(missing)} 个：{', '.join(missing)}")
        return False

    problems: list[str] = []

    def bad(name: str, why: str) -> None:
        problems.append(f"{name}: {why}")

    f = _load_fixture("health")
    if f.get("ok") is not True:
        bad("health", "ok != true")

    if not (_load_fixture("auth-login").get("user") or {}).get("username"):
        bad("auth-login", "没有 user")

    if not (_load_fixture("system-info").get("hostname")):
        bad("system-info", "没有 hostname")

    if not (_load_fixture("agent-tools").get("tools") or []):
        bad("agent-tools", "tools 为空")

    if not (_load_fixture("providers-list").get("items") or []):
        bad("providers-list", "items 为空")
    if not (_load_fixture("providers-presets").get("presets") or []):
        bad("providers-presets", "presets 为空")
    if _load_fixture("provider-probe").get("reachable") is not True:
        bad("provider-probe", "reachable != true")

    obs = _load_fixture("chat-observe")
    obs_kinds = {e.get("type") for e in obs if isinstance(e, dict)}
    if not {"tool_call", "tool_result", "done"} <= obs_kinds:
        bad("chat-observe", f"事件类型 {sorted(k for k in obs_kinds if k)}")
    if not any(e.get("type") == "tool_result" and e.get("artifact")
               for e in _load_fixture("chat-propose") if isinstance(e, dict)):
        bad("chat-propose", "没有带 artifact 的 tool_result")

    if not (_load_fixture("drafts-pending").get("items") or []):
        bad("drafts-pending", "items 为空")
    if not ((_load_fixture("draft-detail").get("draft") or {}).get("id")):
        bad("draft-detail", "没有 draft.id")
    if not (_load_fixture("draft-approved").get("run") or {}).get("id"):
        bad("draft-approved", "没有 run")
    if _load_fixture("draft-rejected").get("ok") is not True:
        bad("draft-rejected", "ok != true")

    if not (_load_fixture("playbooks-list").get("items") or []):
        bad("playbooks-list", "items 为空")
    if not ((_load_fixture("playbook-detail").get("playbook") or {}).get("id")):
        bad("playbook-detail", "没有 playbook.id")

    dry_report = (_load_fixture("run-dry").get("run") or {}).get("report") or []
    if not any(s.get("deferred") is True for s in dry_report):
        bad("run-dry", "报告里没有 deferred: true 的步骤")
    if (_load_fixture("run-ok").get("run") or {}).get("status") != "ok":
        bad("run-ok", "status != ok")
    rb = _load_fixture("run-failed-rollback").get("run") or {}
    if rb.get("status") != "failed" or not any(
            s.get("status") in ("rolled_back", "rollback_failed")
            for s in (rb.get("report") or [])):
        bad("run-failed-rollback", "不是失败+回滚")
    if (_load_fixture("run-invalid-params").get("run") or {}).get("status") != "failed":
        bad("run-invalid-params", "status != failed")

    runs = _load_fixture("runs-list").get("items") or []
    run_statuses = {r.get("status") for r in runs}
    if not runs or not {"ok", "failed"} <= run_statuses:
        bad("runs-list", f"没有覆盖成功与失败：{sorted(run_statuses)}")

    if not (_load_fixture("schedules-list").get("items") or []):
        bad("schedules-list", "items 为空")

    if not (_load_fixture("env-host").get("components") or []):
        bad("env-host", "components 为空")
    if not (_load_fixture("env-adopted").get("components") or []):
        bad("env-adopted", "components 为空")

    sites = _load_fixture("sites-list").get("items") or []
    states = {(x.get("domain"), x.get("enabled")) for x in sites}
    if not {("fixture-live.test", True), ("fixture-off.test", False),
            (IMP_DOMAIN, False)} <= states:
        bad("sites-list", f"三种状态不齐：{sorted(states)}")
    if _load_fixture("site-detail").get("domain") != "fixture-live.test":
        bad("site-detail", "域名不对")
    if not (_load_fixture("sites-importable").get("items") or []):
        bad("sites-importable", "items 为空")
    if not (_load_fixture("site-import-preview").get("deps") or []):
        bad("site-import-preview", "deps 为空")

    if len(_load_fixture("metrics-1h").get("points") or []) < 2:
        bad("metrics-1h", "采样点少于 2 个")

    if not isinstance(_load_fixture("security").get("findings"), list):
        bad("security", "findings 不是数组")
    if not (_load_fixture("audit").get("items") or []):
        bad("audit", "items 为空")

    for name in ("error-401", "error-400", "error-404", "error-429"):
        if not _load_fixture(name).get("error"):
            bad(name, "没有 error 字段")

    if problems:
        print(f"  具名夹具状态不对 {len(problems)} 个：")
        for p in problems:
            print(f"    {p}")
        return False
    print(f"  具名夹具齐了：{len(REQUIRED_FIXTURES)} 个")
    return True


def capture_finish() -> int:
    assert CAPTURE_DIR is not None and RAW_DIR is not None
    INDEX.sort(key=lambda e: e["seq"])
    _write_json("index.json", INDEX, raw=True)
    raw_names = sorted(n for n in os.listdir(RAW_DIR) if n.endswith(".json"))
    named_names = sorted(n for n in os.listdir(CAPTURE_DIR) if n.endswith(".json"))
    all_paths = [os.path.join(RAW_DIR, n) for n in raw_names]
    all_paths += [os.path.join(CAPTURE_DIR, n) for n in named_names]

    needles: list[tuple[str, str]] = []
    if SCRUB_CTX["hostname"]:
        needles.append(("主机名", SCRUB_CTX["hostname"]))
    needles.append(("私网地址", "192.168."))
    needles.append(("宿主路径", "/app/github/"))
    # 冒烟自己的容器不算宿主泄漏（任务书明确排除）。它仍会在 docker 组件里
    # 被替换成 svc-N，只是不进自检名单。
    container_names = [n for n in SCRUB_CTX["containers"] if n != CONTAINER]

    hits = _scan_hits(all_paths, needles, container_names)

    # 自检的反向验证：往一份临时夹具里写入真实主机名，确认自检会失败，验完删掉。
    sabotage = os.path.join(RAW_DIR, "__sabotage__.json")
    neg_hits: list[tuple[str, str]] = []
    try:
        with open(sabotage, "w", encoding="utf-8", newline="\n") as f:
            json.dump({"hostname": SCRUB_CTX["hostname"]}, f, ensure_ascii=False)
        neg_hits = _scan_hits([sabotage], needles)
    finally:
        if os.path.exists(sabotage):
            os.unlink(sabotage)
    neg_ok = bool(neg_hits)
    print(f"  脱敏自检反向验证：{'PASS' if neg_ok else 'FAIL'}"
          f"（临时夹具写入真实主机名后，自检{'命中' if neg_ok else '没有命中'}）")

    non_zero = [(k, v) for k, v in SCRUB_COUNTS.items() if v]
    print("  脱敏统计：" + ("、".join(f"{k} {v}" for k, v in non_zero) or "无替换"))
    print(f"  共替换 {sum(SCRUB_COUNTS.values())} 处")

    ok = True
    if not neg_ok:
        print("  自检反向验证失败：自检没能抓到故意注入的主机名")
        ok = False
    if hits:
        print(f"  脱敏自检失败：{len(hits)} 个文件命中")
        for fname, label in hits[:50]:
            print(f"    {fname}: {label}")
        ok = False
    else:
        print(f"  脱敏自检通过：raw {len(raw_names)} 个 + 具名 {len(named_names)} 个，"
              "没有主机名/私网地址/容器名/宿主路径")

    if not validate_named_fixtures():
        ok = False
    print(f"  index.json 共 {len(INDEX)} 条（原始响应在 {RAW_DIR}）")
    return 0 if ok else 1


def parse_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="Agent 全链路冒烟测试（24 段）")
    p.add_argument("--capture", metavar="DIR",
                   help="采集真实响应：原始响应写入 DIR/raw，同名具名夹具原地更新")
    p.add_argument("--keep", action="store_true",
                   help="跑完不清理，保留一个可以在浏览器里打开的实例")
    p.add_argument("--cleanup", action="store_true",
                   help="只执行清理（停进程、删容器、删沙箱目录）")
    p.add_argument("--sections", metavar="IDS", action="append", default=None,
                   help="只跑指定段（可重复或逗号分隔）：18-26 的编号或名字，"
                        f"例如 --sections 18 或 --sections 18,24。可选：{_section_ids_help()}；"
                        "第 1-2 段作为前置自动运行")
    args = p.parse_args()
    if args.sections:
        wanted: list[int] = []
        for raw in args.sections:
            for part in raw.split(","):
                part = part.strip()
                if not part:
                    continue
                n = _resolve_section_id(part)
                if n is None:
                    p.error(
                        f"未知段 {part!r}；--sections 只能选独立段：{_section_ids_help()}"
                        "（第 1-2 段是自动前置；第 3-17 段没有独立入口）")
                wanted.append(n)
        if not wanted:
            p.error(f"--sections 没有给出段标识；可选：{_section_ids_help()}")
        args.sections = sorted(set(wanted))
    return args


def _cleanup_remote() -> None:
    """停掉本轮的进程与容器、删沙箱目录。第 19 段、无效轮次的兜底与 `--cleanup` 共用。"""
    # 按前缀逐名清扫，不用 prune、不带 --all。名字来自 docker ps/network ls
    # 的输出过滤，只有 `zaobot-smoke-` 开头的才会被 rm。
    ssh(
        "for n in $(docker ps -a --format '{{.Names}}' | grep '^zaobot-smoke-' || true); do "
        "docker rm -f \"$n\" >/dev/null 2>&1 || true; done; "
        "for n in $(docker network ls --format '{{.Name}}' | grep '^zaobot-smoke-' || true); do "
        "docker network rm \"$n\" >/dev/null 2>&1 || true; done; "
        "for n in $(docker volume ls --format '{{.Name}}' | grep '^zaobot-smoke-' || true); do "
        "docker volume rm \"$n\" >/dev/null 2>&1 || true; done; "
        + f"docker rm -f {CONTAINER} >/dev/null 2>&1; "
        + f"pkill -f '[p]anel --data-dir {DIR}' 2>/dev/null; "
        + f"pkill -f '[p]anel-smoke/fake.py' 2>/dev/null; "
        + f"pkill -f '[p]anel-smoke/listener.py' 2>/dev/null; "
        + f"rm -rf {DIR} {FIXTURE} {BDEST} {GDEST} {SITE} {FAKEBIN} {NGX} {WWW} {HOSTW} {DIR}-sched "
        + "/tmp/zaobot-smoke-ext-*; "
        + "echo cleaned")


def do_cleanup() -> int:
    print("清理")
    # 第 19 段可能死在收尾之前（比如进程被强杀）：兜底同样按前缀逐名清扫。
    _cleanup_remote()
    left = ssh(f"ls -d {FAKEBIN} {NGX} {WWW} {HOSTW} 2>/dev/null | wc -l")[1].strip()
    # pkill 只发信号：listener 优雅退出前 2222 可能还开着。先轮询到端口真正
    # 关闭，再取计数——否则收尾会被一个正在退出的进程判成「没清干净」。
    closed, ss_line = _wait_port_closed(SEC_SSH_PORT)
    port = ssh("ss -ltn 2>/dev/null | grep -c '127.0.0.1:2222'")[1].strip() or "?"
    smoke = ssh("docker ps -a --format '{{.Names}}' | grep -c '^zaobot-smoke-' || true"
                )[1].strip() or "0"
    print(f"  剩余沙箱目录：{left}")
    print(f"  2222 监听数：{port}" + ("" if closed else f"  {ss_line}"))
    print(f"  zaobot-smoke 容器：{smoke}")
    return 0 if left == "0" and port == "0" and smoke == "0" else 1


def main() -> int:
    global KEEP, SELECTED_SECTIONS
    args = parse_args()
    if args.cleanup:
        try:
            return do_cleanup()
        except InvalidRound as e:
            print(f"  NOTE  清理时传输中断，本轮无效：{e.reason}")
            return EXIT_INVALID
    if args.sections is not None and args.capture:
        # 采集要跑完整 26 段才能凑齐 REQUIRED_FIXTURES，过滤后必然缺夹具。
        print("  NOTE  --sections 不能与 --capture 同时使用：采集需要完整 26 段")
        return 2
    KEEP = args.keep
    SELECTED_SECTIONS = set(args.sections) if args.sections is not None else None
    if args.capture:
        capture_start(args.capture)
    invalid: InvalidRound | None = None
    try:
        rc = _run()
    except InvalidRound as e:
        invalid = e
        print()
        print(f"  NOTE  第 {e.section} 段的这次调用结果未知：{e.reason}")
        print(f"        调用：{e.cmd[:200]}")
        print("  NOTE  本轮判为**无效**（不是 PASS，也不是 FAIL）：不重发、不算产品失败，"
              "什么也没证明，重跑一次是正当的")
        if not KEEP:
            print("清理")
            try:
                _cleanup_remote()
                left = ssh(f"ls -d {FAKEBIN} {NGX} {WWW} {HOSTW} 2>/dev/null | wc -l")[1].strip()
                print(f"  剩余沙箱目录：{left}")
            except InvalidRound as e2:
                print(f"  NOTE  清理时传输也断了（{e2.reason}）；请手动跑 --cleanup")
        else:
            print("保留实例（--keep）")
        rc = EXIT_INVALID
    if CAPTURE_DIR is not None and invalid is None:
        rc = capture_finish() or rc
    print()
    if invalid is not None:
        print(f"本轮无效：第 {invalid.section} 段；传输重发 {TRANSPORT_RETRIES} 次；"
              f"退出码 {EXIT_INVALID}")
    return rc


if __name__ == "__main__":
    sys.exit(main())
