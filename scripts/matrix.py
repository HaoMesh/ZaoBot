#!/usr/bin/env python3
"""M20-05 六发行版干净安装矩阵。

在 frf 上用一次性特权容器（容器内装 systemd，以 /sbin/init 作为 PID 1）跑六个场景：

    Debian 12 / Debian 13 / Ubuntu 22.04 / Ubuntu 24.04
    Rocky 9 / Rocky 9（0.9.0 -> 0.10.0 升级）

每个场景：
    装夹具（systemd + curl） -> docker cp 离线包 -> install -> 启动
    -> /api/health -> zaobot passwd + 登录 200 -> [升级] -> uninstall（保留数据）
    -> uninstall --purge -> unit/二进制/数据目录/端口/进程残留检查

约束：
- 只用 Python 标准库 + frf 上的 docker CLI（通过 ssh）。
- 容器名 zaobot-matrix-*，无论成败最后 docker rm -f -v；镜像保留。
- 容器内网络/包管理失败记 SKIP，其它失败记 FAIL；都不阻塞后续系统。
- 每个系统的完整日志写 dist/matrix/<系统>.log，含 docker logs 与 journalctl。
- 不在 frf 宿主安装任何东西；开始时 docker cp 到 /root/pkgs（容器 rootfs），
  不往容器 /tmp 里 cp（tmpfs 下 docker cp 在运行中的容器里会静默失效）。

用法：
    python scripts/matrix.py \
        --release dist/release/0.10.0/zaobot_0.10.0_linux_amd64.tar.gz \
        --previous dist/release/0.9.0/zaobot_0.9.0_linux_amd64.tar.gz

只重跑某几行：
    python scripts/matrix.py --only rocky-9-upgrade
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import secrets
import shlex
import subprocess
import sys
import time
import traceback
import unicodedata

ROOT = pathlib.Path(__file__).resolve().parent.parent
HOST = "frf"
MATRIX_DIR = ROOT / "dist" / "matrix"

DEFAULT_RELEASE = ROOT / "dist" / "release" / "0.10.0" / "zaobot_0.10.0_linux_amd64.tar.gz"
DEFAULT_PREVIOUS = ROOT / "dist" / "release" / "0.9.0" / "zaobot_0.9.0_linux_amd64.tar.gz"

OK, FAIL, SKIP, NA = "OK", "FAIL", "SKIP", "—"
STAGES = ("install", "start", "health", "upgrade", "uninstall")

SCENARIOS = [
    {"slug": "debian-12", "title": "Debian 12", "image": "debian:12",
     "family": "debian", "upgrade": False},
    {"slug": "debian-13", "title": "Debian 13", "image": "debian:13",
     "family": "debian", "upgrade": False},
    {"slug": "ubuntu-22.04", "title": "Ubuntu 22.04", "image": "ubuntu:22.04",
     "family": "debian", "upgrade": False},
    {"slug": "ubuntu-24.04", "title": "Ubuntu 24.04", "image": "ubuntu:24.04",
     "family": "debian", "upgrade": False},
    {"slug": "rocky-9", "title": "Rocky 9", "image": "rockylinux:9",
     "family": "rhel", "upgrade": False},
    {"slug": "rocky-9-upgrade", "title": "Rocky 9（升级）", "image": "rockylinux:9",
     "family": "rhel", "upgrade": True},
]

ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
PKG_NAME_RE = re.compile(r"zaobot_(.+)_linux_amd64\.tar\.gz$")

NET_HINTS = [
    "Temporary failure resolving", "Could not resolve", "Failed to fetch",
    "Cannot download", "Connection timed out", "connection timed out",
    "Network is unreachable", "No route to host", "Could not retrieve mirrorlist",
    "Cannot prepare internal mirrorlist", "Failed to download metadata",
    "repomd.xml", "Timeout was reached", "Could not connect",
    "name or service not known", "Failed to download", "Status code: 503",
    "Curl error", "Could not retrieve", "Cannot retrieve", "mirrorlist",
]


def say(line: str = "") -> None:
    print(line, flush=True)


def clean(text: str) -> str:
    text = text.replace("\r\n", "\n").replace("\r", "\n")
    return ANSI.sub("", text)


def tail(text: str, n: int = 12) -> str:
    lines = [ln for ln in clean(text).strip().splitlines() if ln.strip()]
    return "\n".join(lines[-n:])


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def run(cmd: list[str], timeout: int = 120, input_file: str | None = None):
    try:
        if input_file:
            with open(input_file, "rb") as f:
                p = subprocess.run(cmd, stdin=f, capture_output=True, timeout=timeout)
        else:
            p = subprocess.run(cmd, capture_output=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        return 124, f"[超时 {timeout}s] {' '.join(shlex.quote(c) for c in cmd)}"
    except OSError as exc:
        return 125, f"[执行失败] {exc}"
    return p.returncode, clean(p.stdout.decode("utf-8", "replace")
                               + p.stderr.decode("utf-8", "replace"))


def ssh(argv: list[str], timeout: int = 120, input_file: str | None = None):
    return run(["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=20", HOST,
                shlex.join(argv)], timeout, input_file)


def docker(args: list[str], timeout: int = 120):
    return ssh(["docker", *args], timeout)


def dc(name: str, script: str, timeout: int = 120):
    """docker exec <name> sh -c <script>"""
    return ssh(["docker", "exec", name, "sh", "-c", script], timeout)


def looks_network(text: str) -> bool:
    low = clean(text).lower()
    return any(h.lower() in low for h in NET_HINTS)


def first_net_line(text: str) -> str:
    for line in clean(text).splitlines():
        if any(h.lower() in line.lower() for h in NET_HINTS):
            return line.strip()[:160]
    return tail(text, 3)


class Case:
    def __init__(self, spec: dict):
        self.spec = spec
        self.status = {k: NA for k in STAGES}
        self.notes: list[str] = []
        self.lines: list[str] = []
        self.exec_start = ""
        self.skip_reason = ""
        self.pw = ""

    def note(self, text: str) -> None:
        text = clean(text).strip()
        if text and text not in self.notes:
            self.notes.append(text)

    def log(self, text: str = "") -> None:
        # 生成的临时密码不留在日志里（容器用完即删，仍按最小暴露处理）。
        text = re.sub(r"Matrix-[0-9a-f]{16}", "Matrix-<已隐去>", clean(text))
        self.lines.append(text)

    def any_failure(self) -> bool:
        return any(v == FAIL for v in self.status.values())


# ── 容器夹具 ─────────────────────────────────────────────────────────────

def setup_script(family: str) -> str:
    if family == "debian":
        return (
            "export DEBIAN_FRONTEND=noninteractive; "
            # 容器 DNS 同时返回 AAAA；本机容器网络无 IPv6 路由时 apt 会卡在
            # 解析/连接上（R-25c 第一次矩阵 Debian 12/13 均复现）。强制 IPv4
            # 只是容器内拉包，不改变被测包/安装脚本。
            "printf 'Acquire::ForceIPv4 \"true\";\\n' > /etc/apt/apt.conf.d/99force-ipv4; "
            # R-25c：deb.debian.org / archive.ubuntu.com 在本机网络下持续低速，
            # 仅替换容器内 apt 源为阿里云镜像（不声称官方源；被测离线包不变）。
            "sed -i 's|deb.debian.org|mirrors.aliyun.com|g; "
            "s|security.debian.org|mirrors.aliyun.com|g; "
            "s|archive.ubuntu.com|mirrors.aliyun.com|g; "
            "s|security.ubuntu.com|mirrors.aliyun.com|g' "
            "/etc/apt/sources.list /etc/apt/sources.list.d/*.sources 2>/dev/null || true; "
            "apt-get -o Acquire::ForceIPv4=true update -qq && "
            "apt-get -o Acquire::ForceIPv4=true install -y -qq --no-install-recommends "
            "systemd systemd-sysv curl ca-certificates openssl && "
            "exec /sbin/init"
        )
    # rockylinux:9 自带 curl-minimal；再装 curl 会与它冲突。
    return (
        "dnf -y -q install systemd ca-certificates openssl && "
        "(command -v curl >/dev/null 2>&1 || dnf -y -q install curl-minimal) && "
        "exec /sbin/init"
    )


def docker_run_argv(name: str, image: str, family: str) -> list[str]:
    # cgroup v2 主机（frf: Docker 29 / 6.12）上，任务书里的
    # `--cgroupns=host + -v /sys/fs/cgroup:/sys/fs/cgroup:ro` 会让 /sbin/init
    # 立刻退出（exit 255，实测）。用默认的 private cgroup namespace、不显式挂
    # cgroup，systemd 正常起来；--privileged 仍保留。
    return [
        "run", "-d", "--name", name, "--hostname", name,
        "--privileged", "--stop-signal", "SIGRTMIN+3",
        "-v", "/run", "-v", "/run/lock",
        image, "/bin/sh", "-c", setup_script(family),
    ]


def wait_systemd(case: Case, name: str, timeout: int = 600) -> tuple[str, str]:
    deadline = time.time() + timeout
    while time.time() < deadline:
        rc, out = docker(["inspect", "-f", "{{.State.Running}}", name], 30)
        if rc != 0:
            return "missing", out
        if out.strip() == "false":
            return "exited", out
        rc, out = dc(name, "systemctl is-system-running", 30)
        state = out.strip().splitlines()[0].strip() if out.strip() else ""
        if state in ("running", "degraded"):
            if state == "degraded":
                rc_f, failed = dc(name, "systemctl --failed --no-legend", 30)
                case.log(f"systemd 已启动（degraded）；failed units：\n{failed}")
            else:
                case.log("systemd 已启动（running）")
            return "ready", state
        time.sleep(3)
    return "timeout", ""


def exec_logged(case: Case, name: str, label: str, script: str,
                timeout: int = 180) -> tuple[int, str]:
    t0 = time.time()
    rc, out = dc(name, script, timeout)
    dt = time.time() - t0
    case.log(f"\n$ [{label}] docker exec {name} sh -c {shlex.quote(script)}\n"
             f"[rc={rc} {dt:.1f}s]\n{out}")
    return rc, out


def parse_checks(text: str) -> dict[str, int]:
    return {k: int(v) for k, v in re.findall(r"CHECK (\w+)=(\d+)", clean(text))}


UNINSTALL_CHECKS = r"""
b=0; test ! -e /etc/systemd/system/zaobot.service && b=1; echo "CHECK unit_gone=$b"
b=0; test ! -e /usr/local/bin/zaobot && b=1; echo "CHECK bin_gone=$b"
b=0; test -d /var/lib/zaobot && b=1; echo "CHECK data_kept=$b"
b=0; test -f /var/lib/zaobot/master.key && b=1; echo "CHECK key_kept=$b"
b=0; test -f /var/lib/zaobot/zaobot.db && b=1; echo "CHECK db_kept=$b"
b=0; systemctl is-active zaobot >/dev/null 2>&1 || b=1; echo "CHECK active_stopped=$b"
b=0; systemctl list-unit-files zaobot.service --no-legend 2>/dev/null | grep -q . || b=1; echo "CHECK unitfiles_gone=$b"
b=1; (curl -fsS --max-time 2 http://127.0.0.1:20000/api/health >/dev/null 2>&1 || curl -fsSk --max-time 2 https://127.0.0.1:20000/api/health >/dev/null 2>&1) && b=0; echo "CHECK health_down=$b"
"""

UNINSTALL_KEYS = [
    "unit_gone", "bin_gone", "data_kept", "key_kept", "db_kept",
    "active_stopped", "unitfiles_gone", "health_down",
]

PURGE_CHECKS = r"""
b=0; test ! -e /var/lib/zaobot && b=1; echo "CHECK data_gone=$b"
b=0; test ! -e /usr/local/share/zaobot && b=1; echo "CHECK share_gone=$b"
b=0; test ! -e /usr/local/bin/zaobot && b=1; echo "CHECK bin_gone=$b"
b=0; test ! -e /etc/systemd/system/zaobot.service && b=1; echo "CHECK unit_gone=$b"
b=0; ls /usr/local/bin/zaobot.bak-* >/dev/null 2>&1 || b=1; echo "CHECK backups_gone=$b"
b=1; for f in /proc/net/tcp /proc/net/tcp6; do if [ -r "$f" ] && awk '$4=="0A" {print $2}' "$f" | grep -qi ':4E20$'; then b=0; fi; done; echo "CHECK port_free=$b"
found=0; for p in /proc/[0-9]*; do [ -r "$p/cmdline" ] || continue; tr '\0' ' ' < "$p/cmdline" 2>/dev/null | grep -q '^/usr/local/bin/zaobot' && found=1; done; [ "$found" -eq 0 ] && b=1 || b=0; echo "CHECK proc_gone=$b"
b=0; systemctl is-active zaobot >/dev/null 2>&1 || b=1; echo "CHECK active_stopped=$b"
b=0; systemctl list-unit-files zaobot.service --no-legend 2>/dev/null | grep -q . || b=1; echo "CHECK unitfiles_gone=$b"
echo "INFO zaobot_user=$(id -u zaobot 2>/dev/null || echo none)"
"""

PURGE_KEYS = [
    "data_gone", "share_gone", "bin_gone", "unit_gone", "backups_gone",
    "port_free", "proc_gone", "active_stopped", "unitfiles_gone",
]


# ── 检查 ────────────────────────────────────────────────────────────────

def health_probe(case: Case, name: str, expected_version: str,
                 reset_pw: bool = True, pw: str = "") -> tuple[list[str], str]:
    """健康 + 版本 + glibc/ldd + 权限 + passwd/登录。返回 (问题列表, 密码)。"""
    problems: list[str] = []

    rc, out = exec_logged(
        case, name, "health",
        "curl -fsS --max-time 5 http://127.0.0.1:20000/api/health 2>/dev/null "
        "|| curl -fsSk --max-time 5 https://127.0.0.1:20000/api/health", 60)
    if rc != 0 or '"ok":true' not in out:
        problems.append("health 未返回 ok:true")
    elif f'"version":"{expected_version}"' not in out:
        problems.append(f"health 版本不是 {expected_version}")

    rc_b, out_b = exec_logged(case, name, "version", "/usr/local/bin/zaobot --version", 60)
    if rc_b != 0 or f"ZaoBot {expected_version}" not in out_b:
        problems.append(f"zaobot --version 失败或不是 {expected_version}（rc={rc_b}）")

    if reset_pw:
        pw = "Matrix-" + secrets.token_hex(8)
        rc_p, out_p = exec_logged(
            case, name, "passwd",
            "/usr/local/bin/zaobot passwd --user admin --password "
            + shlex.quote(pw), 90)
        if rc_p != 0 or "密码已更新" not in out_p:
            problems.append(f"zaobot passwd 重置失败（rc={rc_p}）")

    if pw:
        body = json.dumps({"username": "admin", "password": pw})
        login_cmd = (
            "code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 10 "
            "-H 'Content-Type: application/json' -d " + shlex.quote(body)
            + " http://127.0.0.1:20000/api/auth/login 2>/dev/null); "
            "[ \"$code\" = 200 ] || code=$(curl -sk -o /dev/null -w '%{http_code}' --max-time 10 "
            "-H 'Content-Type: application/json' -d " + shlex.quote(body)
            + " https://127.0.0.1:20000/api/auth/login 2>/dev/null); echo \"$code\""
        )
        rc_l, out_l = exec_logged(case, name, "login", login_cmd, 60)
        code = out_l.strip().splitlines()[-1].strip() if out_l.strip() else "?"
        if code != "200":
            problems.append(f"登录返回 {code}（期望 200）")

    rc_g, out_g = exec_logged(
        case, name, "glibc/ldd",
        "getconf GNU_LIBC_VERSION; echo '---'; ldd /usr/local/bin/zaobot 2>&1; "
        "echo '---'; grep -aoE 'GLIBC_[0-9]+\\.[0-9]+' /usr/local/bin/zaobot "
        "| sort -Vu | tail -1", 60)
    parts = out_g.split("---")
    actual = parts[0].strip().splitlines()[-1] if parts else "?"
    ldd_text = parts[1] if len(parts) > 1 else ""
    required = parts[2].strip().splitlines()[-1] if len(parts) > 2 else "?"
    missing = [ln.strip() for ln in ldd_text.splitlines() if "=> not found" in ln]
    weak = "weak version" in ldd_text
    if missing:
        problems.append("ldd 缺动态库：" + ", ".join(missing[:3]))
    case.note(f"glibc {actual}；二进制最高 GLIBC {required}"
               + ("（weak 未满足，实测可加载）" if weak else "")
               + ("；ldd 依赖齐全" if not missing else "；ldd 有缺库"))

    rc_s, out_s = exec_logged(
        case, name, "perms",
        "stat -c '%a %U:%G %n' /var/lib/zaobot /var/lib/zaobot/master.key "
        "/usr/local/bin/zaobot /etc/systemd/system/zaobot.service", 60)
    modes: dict[str, str] = {}
    owners: dict[str, str] = {}
    for line in out_s.splitlines():
        f = line.split()
        if len(f) >= 3:
            modes[f[2]] = f[0]
            owners[f[2]] = f[1]
    want = {
        "/var/lib/zaobot": "700",
        "/var/lib/zaobot/master.key": "600",
        "/usr/local/bin/zaobot": "755",
        "/etc/systemd/system/zaobot.service": "644",
    }
    bad_perms = []
    for path, mode in want.items():
        got = modes.get(path, "?")
        if got != mode:
            bad_perms.append(f"{path} {got}≠{mode}")
    if bad_perms:
        problems.append("权限不符：" + ", ".join(bad_perms))
    else:
        case.note("权限：数据 700 / master.key 600 / 二进制 755 / unit 644"
                  + (f"（数据目录属主 {owners.get('/var/lib/zaobot', '?')}）"
                     if owners.get("/var/lib/zaobot") else ""))

    return problems, pw


def version_file_probe(case: Case, name: str,
                       expected: str) -> tuple[list[str], list[str]]:
    """升级后：服务仍 active / zaobot.version 正确 / 备份文件列表。"""
    problems: list[str] = []
    rc, out = exec_logged(
        case, name, "installed-version",
        "systemctl is-active zaobot; echo '---'; "
        "cat /usr/local/bin/zaobot.version 2>/dev/null; echo '---'; "
        "ls -1 /usr/local/bin/zaobot.bak-* 2>/dev/null", 60)
    parts = out.split("---")
    active = parts[0].strip().splitlines()[-1].strip() if parts[0].strip() else "?"
    if active != "active":
        problems.append(f"升级后 systemctl is-active zaobot = {active}")
    version = parts[1].strip().splitlines() if len(parts) > 1 and parts[1].strip() else []
    v = version[-1].strip() if version else ""
    if v != expected:
        problems.append(f"zaobot.version 是 {v or '空'}，期望 {expected}")
    backups = [ln.strip() for ln in parts[2].splitlines() if ln.strip()] \
        if len(parts) > 2 else []
    return problems, backups


# ── 单个系统 ─────────────────────────────────────────────────────────────

def run_scenario(case: Case, ctx: dict, failed_images: dict[str, str]) -> None:
    spec = case.spec
    name = "zaobot-matrix-" + spec["slug"]
    image = spec["image"]
    t0 = time.time()

    def dump_and_remove() -> None:
        rc, out = docker(["logs", "--tail", "120", name], 60)
        if out.strip():
            case.log("== docker logs（tail 120）==\n" + out)
        rc, out = docker(["exec", name, "journalctl", "-u", "zaobot",
                          "--no-pager", "-n", "80"], 60)
        if rc == 0 and out.strip():
            case.log("== journalctl -u zaobot -n 80 ==\n" + out)
        rc, out = docker(["exec", name, "systemctl", "--failed",
                          "--no-legend"], 30)
        if out.strip():
            case.log("== systemd failed units ==\n" + out)
        rc, out = docker(["rm", "-f", "-v", name], 60)
        case.log(f"\n[docker rm -f -v {name}] rc={rc} {out.strip()}")
    try:
        docker(["rm", "-f", "-v", name], 60)

        if image in failed_images:
            case.status["install"] = SKIP
            case.skip_reason = f"镜像 {image} 拉取失败（网络/registry）"
            case.note(case.skip_reason)
            return

        rc, out = docker(docker_run_argv(name, image, spec["family"]), 180)
        case.log("$ docker " + shlex.join(docker_run_argv(name, image, spec["family"])))
        case.log(f"[rc={rc}]\n{out}")
        if rc != 0:
            case.status["install"] = FAIL
            case.note("容器启动失败：" + tail(out, 3))
            return

        state, detail = wait_systemd(case, name, 600)
        case.log(f"systemd 状态：{state} {detail}")
        if state != "ready":
            logs_rc, logs = docker(["logs", "--tail", "200", name], 60)
            if state == "exited" and looks_network(logs):
                case.status["install"] = SKIP
                case.skip_reason = "容器内装 systemd/curl 失败（网络/包管理）：" \
                    + first_net_line(logs)
                case.note(case.skip_reason)
                case.log("== docker logs（fixture 失败）==\n" + tail(logs, 40))
            else:
                case.status["install"] = FAIL
                case.note(f"容器内 systemd 未就绪（{state}）：{tail(logs or detail, 3)}")
            return

        rc, out = exec_logged(case, name, "deps",
                              "command -v curl && command -v systemctl && echo DEPS-OK", 60)
        if "DEPS-OK" not in out:
            case.status["install"] = FAIL
            case.note("容器缺 curl 或 systemctl")
            return

        rc, out = exec_logged(
            case, name, "distro",
            "sh -c '. /etc/os-release; printf \"%s | %s\\n\" \"$PRETTY_NAME\" \"$VERSION_ID\"'; "
            "uname -m", 60)
        case.note("夹具：" + (out.strip().splitlines()[0] if out.strip() else "?"))

        # 复制离线包（/root/pkgs；docker cp 到 /tmp 在运行中的容器里不可靠）
        rc, out = docker(["exec", name, "mkdir", "-p", "/root/pkgs"], 60)
        payload = [
            ctx["remote_install"], ctx["remote_release"],
            ctx["remote_release"] + ".sha256",
        ]
        if ctx.get("remote_previous"):
            payload += [ctx["remote_previous"], ctx["remote_previous"] + ".sha256"]
        for src in payload:
            rc, out = docker(["cp", src, f"{name}:/root/pkgs/"], 180)
            case.log(f"\n$ docker cp {src} {name}:/root/pkgs/\n[rc={rc}] {out.strip()}")
            if rc != 0:
                case.status["install"] = FAIL
                case.note(f"docker cp 失败：{tail(out, 2)}")
                return
        rc, out = exec_logged(case, name, "payload", "ls -l /root/pkgs", 60)

        install_pkg = ctx["previous_pkg_name"] if spec["upgrade"] else ctx["release_pkg_name"]
        expected = ctx["previous_ver"] if spec["upgrade"] else ctx["release_ver"]

        # ── 安装 ─────────────────────────────────────────────────────────
        rc, out = exec_logged(
            case, name, "install",
            f"cd /root/pkgs && sh install.sh install /root/pkgs/{install_pkg}", 360)
        if rc != 0 or "安装并启动" not in out:
            case.status["install"] = FAIL
            case.note(f"install 失败（rc={rc}）：{tail(out, 3)}")
            return
        case.status["install"] = OK

        # ── 启动 ─────────────────────────────────────────────────────────
        rc, out = exec_logged(
            case, name, "start",
            "systemctl is-active zaobot; echo '---'; "
            "sed -n 's/^ExecStart=//p' /etc/systemd/system/zaobot.service", 60)
        lines = out.split("---")
        active = lines[0].strip().splitlines()[-1].strip() if lines else ""
        if len(lines) > 1:
            case.exec_start = lines[1].strip().splitlines()[0].strip() if lines[1].strip() else ""
        if active == "active":
            case.status["start"] = OK
        else:
            case.status["start"] = FAIL
            case.note(f"systemctl is-active zaobot = {active or '?'}")

        # ── 健康 / 登录 / 依赖 / 权限 ────────────────────────────────────
        probs, pw = health_probe(case, name, expected)
        case.pw = pw
        if probs:
            case.status["health"] = FAIL
            case.note("健康检查问题：" + "；".join(probs))
        else:
            case.status["health"] = OK

        # ── 升级（仅 Rocky 9 升级行）─────────────────────────────────────
        if spec["upgrade"]:
            if case.status["install"] != OK or case.status["start"] != OK:
                case.status["upgrade"] = SKIP
                case.note("前置安装/启动失败，未尝试升级")
            else:
                rc, out = exec_logged(
                    case, name, "upgrade",
                    f"cd /root/pkgs && sh install.sh upgrade "
                    f"/root/pkgs/{ctx['release_pkg_name']}", 360)
                up_ok = rc == 0 and "升级完成" in out
                if "cmp: command not found" in out or "cmp: not found" in out:
                    case.note("Rocky 夹具无 diffutils：升级时 cmp 不可用，只产生 "
                              "unit 比较警告（升级未受影响）")
                if not up_ok:
                    case.status["upgrade"] = FAIL
                    case.note(f"upgrade 失败（rc={rc}）：{tail(out, 3)}")
                else:
                    p2, backups = version_file_probe(case, name, ctx["release_ver"])
                    if f"zaobot.bak-{ctx['previous_ver']}" not in " ".join(backups):
                        rc_bk, out_bk = exec_logged(
                            case, name, "backup",
                            f"test -f /usr/local/bin/zaobot.bak-{ctx['previous_ver']} "
                            "&& ls -l /usr/local/bin/zaobot.bak-* && echo BACKUP-OK", 60)
                        if "BACKUP-OK" not in out_bk:
                            p2.append(f"未找到备份 zaobot.bak-{ctx['previous_ver']}")
                    probs2, _ = health_probe(
                        case, name, ctx["release_ver"], reset_pw=False, pw=case.pw)
                    probs2 += p2
                    if probs2:
                        case.status["upgrade"] = FAIL
                        case.note("升级后检查失败：" + "；".join(probs2))
                    else:
                        case.status["upgrade"] = OK
                        case.note(f"升级 {ctx['previous_ver']} → {ctx['release_ver']}；"
                                  f"旧二进制备份 zaobot.bak-{ctx['previous_ver']}；"
                                  "升级后原密码登录 200（数据保留）")

        # ── 卸载 ─────────────────────────────────────────────────────────
        rc, out = exec_logged(
            case, name, "uninstall",
            "cd /root/pkgs && sh install.sh uninstall", 180)
        rc1, out1 = exec_logged(case, name, "uninstall-checks", UNINSTALL_CHECKS, 90)
        checks = parse_checks(out1)
        bad = [k for k in UNINSTALL_KEYS if checks.get(k) != 1]
        missing_keys = [k for k in UNINSTALL_KEYS if k not in checks]
        if rc != 0:
            bad.append(f"uninstall 退出码 {rc}")
        if missing_keys:
            bad.append("检查未执行：" + ",".join(missing_keys))

        # schema 版本：uninstall 已停服务，SQLite 关闭时 checkpoint WAL，主文件头
        # 偏移 60 的 4 字节大端整数才是 PRAGMA user_version（运行中读到的是 0）。
        # 1.10.22 起为 17；升级行升级到 1.10.22 后再卸载，这里同样验 17。
        rc_s, out_s = exec_logged(
            case, name, "schema",
            "od -An -tu4 --endian=big -j60 -N4 /var/lib/zaobot/zaobot.db", 30)
        schema_ver = out_s.strip().splitlines()[-1].strip() if out_s.strip() else ""
        case.note(f"schema user_version={schema_ver or '?'}（期望 17）")
        if schema_ver != "17" and case.status["install"] == OK:
            if spec["upgrade"] and case.status["upgrade"] == OK:
                case.status["upgrade"] = FAIL
                case.note(f"升级后 schema user_version={schema_ver or '?'}"
                          "（期望 17）")
            elif not spec["upgrade"] and case.status["health"] == OK:
                case.status["health"] = FAIL
                case.note(f"schema user_version={schema_ver or '?'}（期望 17）")

        rc2, out2 = exec_logged(
            case, name, "purge",
            "cd /root/pkgs && sh install.sh uninstall --purge", 180)
        rc3, out3 = exec_logged(case, name, "purge-checks", PURGE_CHECKS, 90)
        checks3 = parse_checks(out3)
        if rc2 != 0:
            bad.append(f"uninstall --purge 退出码 {rc2}")
        for k in PURGE_KEYS:
            if checks3.get(k) != 1:
                bad.append(f"purge 检查 {k}={checks3.get(k, 'missing')}")
        if re.search(r"INFO zaobot_user=none", out3):
            case.note("purge 后 zaobot 系统用户不存在")
        else:
            case.note("zaobot 系统用户按脚本设计保留（install.sh 不删用户）")

        if bad:
            case.status["uninstall"] = FAIL
            case.note("卸载残留：" + "；".join(bad[:6]))
        else:
            case.status["uninstall"] = OK
            case.note("uninstall：unit/二进制删除，数据目录+master.key+zaobot.db 保留；"
                      "purge：数据目录/README/备份删除，端口与进程无残留")

    except Exception:  # noqa: BLE001 - 任何系统失败都不阻塞后面的系统
        case.log(traceback.format_exc())
        case.note("矩阵脚本异常：" + tail(traceback.format_exc(), 2))
        if case.status["install"] == NA:
            case.status["install"] = FAIL
    finally:
        dump_and_remove()
        case.log(f"\n总耗时 {time.time() - t0:.1f}s")


# ── 准备 ────────────────────────────────────────────────────────────────

def pkg_version(path: pathlib.Path) -> str:
    m = PKG_NAME_RE.match(path.name)
    if not m:
        raise SystemExit(f"包名不符合 zaobot_<版本>_linux_amd64.tar.gz：{path.name}")
    return m.group(1)


def expected_sha(path: pathlib.Path) -> str:
    side = path.with_name(path.name + ".sha256")
    if side.is_file():
        return side.read_text(encoding="utf-8").split()[0]
    sums = path.parent / "SHA256SUMS"
    if sums.is_file():
        for line in sums.read_text(encoding="utf-8").splitlines():
            fields = line.split()
            if len(fields) >= 2 and fields[1] == path.name:
                return fields[0]
    raise SystemExit(f"找不到 {path.name} 的 sha256（.sha256 / SHA256SUMS）")


def check_local(path: pathlib.Path, label: str) -> str:
    if not path.is_file():
        raise SystemExit(f"找不到{label}：{path}")
    want = expected_sha(path)
    got = sha256_file(path)
    if want != got:
        raise SystemExit(f"{label} sha256 不匹配：期望 {want}，实际 {got}")
    return got


def upload(local: pathlib.Path, remote: str) -> None:
    rc, out = ssh(["sh", "-c", f"cat > {shlex.quote(remote)}"], 600,
                  input_file=str(local))
    if rc != 0:
        raise SystemExit(f"上传失败 {local} -> {remote}：{out.strip()}")
    rc, out = ssh(["stat", "-c", "%s", remote], 60)
    size = out.strip().splitlines()[-1] if out.strip() else ""
    if size != str(local.stat().st_size):
        raise SystemExit(f"上传大小不符 {local} -> {remote}：{size}")


def dbws(text: str) -> int:
    return sum(2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
               for ch in text)


def pad(text: str, width: int) -> str:
    return text + " " * max(0, width - dbws(text))


def brief_notes(case: Case) -> str:
    fail_words = ("失败", "问题", "残留", "异常", "SKIP", "镜像", "未就绪",
                  "不符", "缺", "警告")
    ordered = sorted(case.notes,
                     key=lambda n: 0 if any(w in n for w in fail_words) else 1)
    short = "；".join(ordered[:2]) if ordered else ""
    return short[:89] + "…" if len(short) > 90 else (short or "—")


def print_table(cases: list[Case]) -> None:
    headers = ["系统", "安装", "启动", "健康", "升级", "卸载", "备注"]
    rows: list[list[str]] = []
    for case in cases:
        rows.append([case.spec["title"]] + [case.status[k] for k in STAGES]
                    + [brief_notes(case)])
    widths = [max(dbws(headers[i]), *(dbws(r[i]) for r in rows))
              for i in range(len(headers))]
    sep = "  "
    say(sep.join(pad(h, widths[i]) for i, h in enumerate(headers)))
    say(sep.join("-" * widths[i] for i in range(len(headers))))
    for row in rows:
        say(sep.join(pad(cell, widths[i]) for i, cell in enumerate(row)))


def host_snapshot() -> dict:
    snap = {}
    for key, script in {
        "dpkg_status": "sha256sum /var/lib/dpkg/status 2>/dev/null | awk '{print $1}'",
        "installed_files": "test ! -e /usr/local/bin/zaobot && test ! -e /var/lib/zaobot "
                       "&& test ! -e /etc/systemd/system/zaobot.service "
                       "&& test ! -e /usr/local/share/zaobot && echo HOST-CLEAN",
        "listeners": "for f in /proc/net/tcp /proc/net/tcp6; do "
                     "[ -r \"$f\" ] && awk '$4==\"0A\" {print $2}' \"$f\"; done",
    }.items():
        rc, out = ssh(["sh", "-c", script], 60)
        snap[key] = (rc, out.strip())
    return snap


def main() -> int:
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)
        sys.stderr.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)
    except AttributeError:
        pass

    ap = argparse.ArgumentParser(description="M20-05 六发行版干净安装矩阵")
    ap.add_argument("--release", default=str(DEFAULT_RELEASE),
                    help="新版本离线包（默认 0.10.0）")
    ap.add_argument("--previous", default=str(DEFAULT_PREVIOUS),
                    help="升级路径的旧版本离线包（默认 0.9.0；传空串则跳过升级场景）")
    ap.add_argument("--only", default="",
                    help="只跑指定 slug，逗号分隔（如 rocky-9,rocky-9-upgrade）")
    args = ap.parse_args()

    release = pathlib.Path(args.release).resolve()
    previous = pathlib.Path(args.previous).resolve() if args.previous else None
    release_ver = pkg_version(release)
    release_sha = check_local(release, "新版本包")
    previous_ver = pkg_version(previous) if previous else ""
    previous_sha = check_local(previous, "旧版本包") if previous else ""

    installer = release.parent / "zaobot_install.sh"
    if not installer.is_file():
        raise SystemExit(f"找不到发布目录里的安装脚本：{installer}")

    only = {s.strip() for s in args.only.split(",") if s.strip()}
    scenarios = [s for s in SCENARIOS
                 if (not only or s["slug"] in only)
                 and (previous is not None or not s["upgrade"])]
    if not scenarios:
        raise SystemExit("没有匹配的场景可跑")

    MATRIX_DIR.mkdir(parents=True, exist_ok=True)
    say("=" * 78)
    say(f"M20-05 六发行版干净安装矩阵（宿主 {HOST}，Docker 一次性容器 + systemd）")
    say(f"新版本  {release.name}  sha256 {release_sha}")
    if previous:
        say(f"旧版本  {previous.name}  sha256 {previous_sha}")
    say("=" * 78)

    rc, out = ssh(["df", "-h", "/app"], 60)
    say("\n[磁盘] " + out.strip().replace("\n", " | "))
    rc, ver = ssh(["docker", "version", "--format", "{{.Server.Version}}"], 60)
    say("[Docker] " + (ver.strip() if rc == 0 else "不可用：" + ver.strip()))
    if rc != 0:
        return 1

    before = host_snapshot()

    # 远端暂存目录
    run_id = time.strftime("%Y%m%d-%H%M%S") + "-" + secrets.token_hex(3)
    stage = f"/tmp/zaobot-matrix-{run_id}"
    rc, out = ssh(["sh", "-c", f"rm -rf {shlex.quote(stage)} && "
                               f"mkdir -p {shlex.quote(stage)} && chmod 755 {shlex.quote(stage)}"], 60)
    if rc != 0:
        say("[错误] 无法创建远端暂存目录：" + out)
        return 1
    say(f"[暂存] {HOST}:{stage}")

    ctx = {
        "release_ver": release_ver,
        "previous_ver": previous_ver,
        "release_pkg_name": release.name,
        "previous_pkg_name": previous.name if previous else "",
        "remote_release": f"{stage}/{release.name}",
        "remote_previous": f"{stage}/{previous.name}" if previous else "",
        "remote_install": f"{stage}/install.sh",
    }
    try:
        upload(release, ctx["remote_release"])
        upload(release.with_name(release.name + ".sha256"), ctx["remote_release"] + ".sha256")
        if previous:
            upload(previous, ctx["remote_previous"])
            upload(previous.with_name(previous.name + ".sha256"),
                   ctx["remote_previous"] + ".sha256")
        upload(installer, ctx["remote_install"])

        # 镜像：有就复用，没有就拉；拉取失败的系统记 SKIP
        failed_images: dict[str, str] = {}
        images = list(dict.fromkeys(s["image"] for s in scenarios))
        for image in images:
            rc, _ = docker(["image", "inspect", image], 60)
            if rc == 0:
                say(f"[镜像] {image} 已存在")
                continue
            say(f"[镜像] 拉取 {image} ...")
            rc, out = docker(["pull", image], 900)
            if rc != 0:
                failed_images[image] = tail(out, 3)
                say(f"[镜像] {image} 拉取失败：{first_net_line(out)}")
            else:
                say(f"[镜像] {image} 已拉取")

        # 先清掉上一轮可能残留的同名容器（不碰别的）
        rc, out = docker(["ps", "-a", "--format", "{{.Names}}"], 60)
        for leftover in [n for n in out.splitlines() if n.strip().startswith("zaobot-matrix-")]:
            docker(["rm", "-f", "-v", leftover.strip()], 60)

        cases: list[Case] = []
        for i, spec in enumerate(scenarios, 1):
            say(f"\n[{i}/{len(scenarios)}] {spec['title']}（{spec['image']}）...")
            case = Case(spec)
            cases.append(case)
            try:
                run_scenario(case, ctx, failed_images)
            except Exception:  # noqa: BLE001
                case.log(traceback.format_exc())
                if case.status["install"] == NA:
                    case.status["install"] = FAIL
                case.note("矩阵脚本异常（见日志）")
            row = "  ".join(f"{k}={case.status[k]}" for k in STAGES)
            say(f"    -> {row}")
            log_path = MATRIX_DIR / f"{spec['slug']}.log"
            header = (
                f"# M20-05 {spec['title']}（{spec['image']}）\n"
                f"# {time.strftime('%Y-%m-%d %H:%M:%S')}，宿主 {HOST}\n"
                f"# release {release.name} sha256 {release_sha}\n"
                + (f"# previous {previous.name} sha256 {previous_sha}\n" if previous else "")
                + f"# 结果 " + "  ".join(f"{k}={case.status[k]}" for k in STAGES) + "\n\n"
            )
            log_path.write_text(header + "\n".join(case.lines), encoding="utf-8")
            say(f"    日志 {log_path}")

        # 兜底清理
        rc, out = docker(["ps", "-a", "--format", "{{.Names}}"], 60)
        leftovers = [n.strip() for n in out.splitlines()
                     if n.strip().startswith("zaobot-matrix-")]
        for leftover in leftovers:
            docker(["rm", "-f", "-v", leftover], 60)
    finally:
        ssh(["sh", "-c", f"rm -rf {shlex.quote(stage)}"], 120)

    after = host_snapshot()

    # ── 报告 ────────────────────────────────────────────────────────────
    say("\n" + "=" * 78)
    say("矩阵（系统 | 安装 | 启动 | 健康 | 升级 | 卸载 | 备注）")
    say("=" * 78)
    print_table(cases)

    say("\n每系统的细节：")
    for case in cases:
        say(f"- {case.spec['title']}：")
        for note in case.notes:
            say(f"    · {note}")
        if case.exec_start:
            say(f"    · systemd ExecStart：{case.exec_start}")

    say("\nsystemd 在容器里的启动方式（每个容器都是同一条 docker run 的形态）：")
    sample = SCENARIOS[0]
    say("    docker run -d --name zaobot-matrix-<系统> --hostname zaobot-matrix-<系统> \\")
    say("      --privileged --stop-signal SIGRTMIN+3 -v /run -v /run/lock \\")
    say(f"      {sample['image']} /bin/sh -c '<apt-get/dnf 装 systemd+curl> && exec /sbin/init'")
    say("    容器内：systemctl start zaobot（install.sh 注册的 zaobot.service，root 运行）")
    say("    注意：frf 是 cgroup v2，任务书里的 --cgroupns=host + cgroup 只读挂载会让")
    say("          /sbin/init 立即退出（实测 exit 255）；这里用默认 private cgroupns。")

    say("\n矩阵结束后的清理与宿主检查：")
    rc, out = docker(["ps", "-a", "--format", "{{.Names}}"], 60)
    leftover = [n.strip() for n in out.splitlines() if n.strip().startswith("zaobot-matrix-")]
    say(f"- zaobot-matrix-* 容器残留：{len(leftover)} 个"
        + (f"（{', '.join(leftover)}）" if leftover else ""))
    rc, out = ssh(["sh", "-c", "ls -d /tmp/zaobot-matrix-* 2>/dev/null"], 60)
    say(f"- /tmp/zaobot-matrix-* 暂存残留：{out.strip() or '无'}")
    pfiles_ok = after["installed_files"][1].endswith("HOST-CLEAN")
    say(f"- 宿主未安装 ZaoBot（二进制/数据目录/unit/README 均不存在）："
        f"{'是' if pfiles_ok else '否 -> ' + after['installed_files'][1]}")
    dpkg_same = before["dpkg_status"] == after["dpkg_status"]
    say(f"- 宿主 dpkg 状态未变（未安装任何包）：{'是' if dpkg_same else '否'}"
        f"（{after['dpkg_status'][1] or '不适用'}）")
    host_listen = [ln for ln in after["listeners"][1].splitlines() if ":4e20" in ln.lower()]
    say(f"- 宿主 20000 端口监听：{'有 -> ' + ', '.join(host_listen) if host_listen else '无'}")
    say("- 镜像保留（未删除）；容器均已 docker rm -f -v（含匿名 /run 卷）")

    counts = {s: sum(1 for c in cases if c.status["install"] == s) for s in (OK, FAIL, SKIP)}
    say("\n统计：" + "，".join(f"安装 {k} {v}" for k, v in counts.items())
        + "；" + "，".join(f"{k} {sum(1 for c in cases if c.status[k] == FAIL)}"
                           for k in STAGES) + "（失败数）")

    failed = any(c.any_failure() for c in cases) or leftover or not pfiles_ok or not dpkg_same
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())