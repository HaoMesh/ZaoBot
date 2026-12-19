#!/usr/bin/env python3
"""产出 ZaoBot 的 Linux 离线发布包。

    python scripts/release.py --version 0.1.0
    python scripts/release.py --version 1.10.18 --container

流程（宿主构建，兼容旧用法）：
1. 在 FRF（Debian 13）上执行 `python scripts/devbox.py build`，确保二进制来自当前源码；
2. 复制并 strip 一份二进制（不修改远端构建产物），校验 `zaobot --version` 包含目标版本；
3. 打包 zaobot / zaobot.service / zaobot-jobs.service / zaobot-jobs.timer /
   install.sh / README 为 tar.gz
   （README 内含使用、安全与常见问题的精简版；完整文档留在仓库 docs/，不进包）；
4. 产出 .sha256、zaobot_install.sh、SHA256SUMS、MANIFEST。

容器构建（RHEL 9 兼容，推荐用于正式发布）：
    python scripts/release.py --version 1.10.18 --container
  1. `python scripts/devbox.py sync` 同步源码到 FRF `/app/github/ZaoBot`；
  2. 在 FRF 上用 Docker 执行
     `docker build -f .rhel/Containerfile.build --target build -t <tag> .`；
  3. `docker create` + `docker cp` 取出 `/src/target/release/zaobot`，删除临时容器与本次构建镜像；
  4. 在 FRF 上校验版本、GLIBC 上限（≤ 2.34、无 2.35+）、ELF 架构与体积；
  5. 拉回 Windows，沿用同一套打包逻辑产出 dist/release/<version>/。

产物目录：dist/release/<version>/
验收证据：dist/verify/c30-01/（容器模式写入 docker-build.log / version.txt / objdump-glibc.txt）
"""

from __future__ import annotations

import argparse
import hashlib
import io
import os
import pathlib
import secrets
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
HOST = "frf"
REMOTE = "/app/github/ZaoBot"
REMOTE_BIN = f"{REMOTE}/target/release/zaobot"

SCRIPTS = ROOT / "scripts"
DIST_RELEASE = ROOT / "dist" / "release"
EVIDENCE = ROOT / "dist" / "verify" / "c30-01"

DEFAULT_BASE_IMAGE = "registry.access.redhat.com/ubi9/ubi:9.5"
CONTAINERFILE = ".rhel/Containerfile.build"


def fail(msg: str) -> None:
    print(f"[错误] {msg}", file=sys.stderr)
    sys.exit(1)


def run(cmd: list[str], *, timeout: int = 1800, check: bool = True) -> subprocess.CompletedProcess:
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        text=True,
        encoding="utf-8",
        errors="replace",
        capture_output=True,
        timeout=timeout,
    )
    if check and result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        fail(f"命令失败（退出码 {result.returncode}）：{' '.join(cmd)}\n{detail}")
    return result


def ssh(cmd: str, *, timeout: int = 300, check: bool = True) -> str:
    return run(["ssh", "-o", "BatchMode=yes", HOST, cmd], timeout=timeout, check=check).stdout.strip()


def ssh_stream(cmd: str, *, log_path: pathlib.Path | None = None, timeout: int = 7200) -> int:
    """执行远端命令并逐行回显；可同时写日志。返回退出码。"""
    if log_path is not None:
        log_path.parent.mkdir(parents=True, exist_ok=True)
    logf = log_path.open("w", encoding="utf-8", newline="\n") if log_path is not None else None
    proc = subprocess.Popen(
        ["ssh", "-o", "BatchMode=yes", HOST, cmd],
        cwd=ROOT,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
    )

    timed_out = threading.Event()

    def on_timeout() -> None:
        timed_out.set()
        proc.kill()

    timer = threading.Timer(timeout, on_timeout)
    timer.start()
    try:
        assert proc.stdout is not None
        for line in proc.stdout:
            sys.stdout.write(line)
            sys.stdout.flush()
            if logf is not None:
                logf.write(line)
        rc = proc.wait()
    finally:
        timer.cancel()
        if logf is not None:
            logf.close()
    if timed_out.is_set():
        fail(f"远端命令超时（{timeout}s）：{cmd}")
    return rc


def docker(args: list[str], *, timeout: int = 300, check: bool = True) -> str:
    return ssh("docker " + " ".join(shlex.quote(a) for a in args), timeout=timeout, check=check)


def scp_from_remote(remote_path: str, local_path: pathlib.Path) -> None:
    run(["scp", "-q", f"{HOST}:{remote_path}", str(local_path)], timeout=1800)


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def human_size(n: int) -> str:
    if n >= 1024 * 1024:
        return f"{n / 1024 / 1024:.1f} MB"
    if n >= 1024:
        return f"{n / 1024:.0f} KB"
    return f"{n} B"


def prune_release_dirs(current: str, keep: int = 5) -> list[pathlib.Path]:
    """只保留最新 N 个发布目录；当前正在生成的版本永不删除。"""
    root = DIST_RELEASE
    if not root.is_dir():
        return []
    dirs = sorted(
        (p for p in root.iterdir() if p.is_dir()),
        key=lambda p: (p.stat().st_mtime_ns, p.name),
        reverse=True,
    )
    others = [p for p in dirs if p.name != current]
    # 当前版本占一个保留位；其余目录保留最新 keep-1 个。
    keep_others = max(0, keep - 1)
    removed: list[pathlib.Path] = []
    for path in sorted(others, key=lambda p: (p.stat().st_mtime_ns, p.name))[:-keep_others] if keep_others else others:
        shutil.rmtree(path)
        removed.append(path)
    return removed


def glibc_tuple(v: str) -> tuple[int, ...]:
    return tuple(int(x) for x in v.split(".") if x.isdigit())


def write_evidence(name: str, text: str) -> pathlib.Path:
    EVIDENCE.mkdir(parents=True, exist_ok=True)
    path = EVIDENCE / name
    path.write_text(text, encoding="utf-8", newline="\n")
    return path


def add_bytes(tf: tarfile.TarFile, name: str, data: bytes, mode: int, mtime: int) -> None:
    info = tarfile.TarInfo(name)
    info.size = len(data)
    info.mode = mode
    info.mtime = mtime
    info.uid = 0
    info.gid = 0
    info.uname = "root"
    info.gname = "root"
    tf.addfile(info, io.BytesIO(data))


def readme_text(version: str) -> str:
    # 包内只放这一份 README 精简版，不把 docs/ 下的三份完整文档打进 tar.gz：
    # 1) 保持安装文档与 install.sh 约定的
    #    「zaobot / zaobot.service / zaobot-jobs.service / zaobot-jobs.timer / install.sh / README」
    #    文件结构，安装与升级行为不变；
    # 2) 包体积由二进制主导（默认 strip，gzip compresslevel=9）；README 只保留可执行
    #    的摘要，完整文档留在仓库 docs/ 中，按需单独分发。不要用 --no-strip 发布。
    return f"""ZaoBot {version}（自用预览版）

一、安装
  1. 校验：sha256sum -c zaobot_{version}_linux_amd64.tar.gz.sha256
  2. 解包：tar xzf zaobot_{version}_linux_amd64.tar.gz
  3. 安装：sudo sh install.sh install
  默认监听 0.0.0.0:20000 并使用自签 TLS（同一端口只服务 HTTPS，不提供明文 HTTP）；
  浏览器首次访问会提示证书不受信任，核对启动日志里的 SHA-256 指纹后继续。
  如需由本机反代终止 TLS，显式设置 ZAOBOT_TLS=off 且 ZAOBOT_BIND=127.0.0.1。
  如需安装输出显示公网地址，安装前设置 ZAOBOT_PUBLIC_HOST=<公网IP或域名>。
  初始口令只在首次启动日志里出现：
    journalctl -u zaobot -n 50 --no-pager | grep -A3 '初始管理员'
  登录后请立即修改密码。

二、升级
  sudo sh install.sh upgrade zaobot_{version}_linux_amd64.tar.gz
  升级前会校验 sha256，旧二进制备份为 /usr/local/bin/zaobot.bak-<旧版本>；
  新版本健康检查失败会自动回滚，并输出启动日志位置。
  手动回滚：
    sudo systemctl stop zaobot
    sudo cp -p /usr/local/bin/zaobot.bak-<旧版本> /usr/local/bin/zaobot
    sudo systemctl start zaobot

三、卸载
  sudo sh install.sh uninstall          保留数据目录 /var/lib/zaobot 与 ZaoBot 的 nginx include
  sudo sh install.sh uninstall --purge  先校验并清理 ZaoBot 的 nginx include，再删除数据目录（不可恢复）

四、使用手册（精简）
  1. 浏览器打开安装输出里的 https:// 地址。默认自签证书的浏览器告警属正常；
     SHA-256 指纹在 journalctl -u zaobot | grep -i tls。
  2. 账号 admin，初始口令只显示一次（命令见上）。忘记密码：
       sudo zaobot passwd --user admin
  3. 页面分组：总览 / Bot / 网站 / 应用 / 数据库 / Docker / 文件 /
     监控 / 安全 / 日志 / 审计 / 告警 / 环境 / 服务 / 进程 / 磁盘 / 用户 / 网络 /
     定时任务 / 设置。日志页统一查看操作、登录、运行、应用与计划任务日志；
     应用日志覆盖 systemd 服务与 Docker 容器，清理需当前密码。
     文件页为资源管理器式列表/大图标视图，可拖动框选与侧栏详情；文件工作区
     可拖动、缩放和网页全屏。
  4. Bot 顶部可选 read / plan / bypass 权限模式；bypass 是默认最高权限，
     可直接执行剧本，每次执行写入审计与运行记录。不确定时先切 auto 或 read。
  5. 剧本的「预演」只出计划，「执行」才改系统；标「谨慎」的剧本需要二次确认。
  6. 网站页新建、编辑、启停、删除都走内置剧本；导入宿主站点前先在「环境」页纳管 nginx。
     宿主 nginx 的站点可在「网站 → 宿主站点」原地启停，主配置走文件页编辑。
  7. Docker 页管理面板创建的 Compose 项目，也支持外部项目原地启动/停止/拉取；
     不迁移、不改写外部 compose 文件，多配置文件项目只读。
  8. 备份（版本包含 zaobot backup 时；1.3.0 起默认加密）：
       sudo systemctl stop zaobot
       sudo zaobot backup /root/zaobot-backup-$(date +%F-%H%M).tar.gz
       sudo systemctl start zaobot
     交互终端会提示输入两次口令（不回显）；口令丢失后该归档无法恢复。
     自动化请用 0600 口令文件（内容不进 argv/env/日志）：
       sudo zaobot backup <file> --passphrase-file <0600 文件>
     --plaintext 生成未加密归档（含 master.key），仅用于兼容旧流程，不推荐。
     停服 zaobot-data-*.tar.gz 与手工 tar 备份仍是明文，不在加密范围。
     恢复同样要求面板已停止，自动识别加密/旧明文：
       sudo systemctl stop zaobot
       sudo zaobot restore /root/zaobot-backup-<时间>.tar.gz --data-dir /var/lib/zaobot
       sudo systemctl start zaobot
     1.2.0 及更早不能读取 1.3.0 加密归档；回滚前保留 1.3.0 或先做 --plaintext 备份。

五、安全说明（精简）
  1. 面板以 root 运行，登录进面板等于拿到这台机器。不要把它暴露给不信任的人。
  2. 默认监听 0.0.0.0:20000 并使用自签 TLS，同一端口不提供明文 HTTP；浏览器
     告警属正常。若由本机反代终止 TLS，必须显式 ZAOBOT_TLS=off 且绑定 127.0.0.1，
     否则安装脚本拒绝。--tls 与 --trusted-proxy 互斥，同时给会启动失败。
  3. 建议开启两步验证并离线保存 10 个恢复码；恢复码只显示一次。
     验证器与恢复码都丢失时，可在本机以 root 执行
       sudo zaobot passwd --reset-totp --user admin
     关闭两步验证（1.3.1 起支持；不改密码）；详见《常见问题》。
  4. 用防火墙与「安全 → 访问 → IP 白名单」收窄管理来源；回环永远放行。
     Docker 发布的端口绕过 ufw/firewalld，需要时自行在 DOCKER-USER 链限制。
  5. zaobot backup 1.3.0 起默认加密（AES-256-GCM + Argon2id）；口令丢失不可恢复，
     口令只从交互终端或 0600 口令文件读取，不进 argv/env/日志；归档 0600。
     --plaintext、停服 zaobot-data-*.tar.gz 与手工 tar 仍为明文，含 master.key。
     1.2.0 及更早不能读取 1.3.0 加密归档。
  6. Agent 读到的文件内容会发送给你配置的模型服务；凭据拒绝清单挡不全。
  7. 已知局限：单管理员、无 RBAC；WAF 是 nginx 规则层，不检查 POST 请求体，
     不做 JS 挑战，不是完整 WAF/入侵防御；数据库没有任意 SQL 入口；
     不提供 HA、在线更新或 SLA。

六、常见问题（精简）
  端口被占：sudo ss -ltnp | grep ':20000'
  换端口：sudo systemctl edit zaobot（ExecStart= 后重写 --port），
          sudo systemctl daemon-reload && sudo systemctl restart zaobot
  服务状态：sudo systemctl status zaobot --no-pager
            sudo journalctl -u zaobot -n 200 --no-pager
            curl -sk https://127.0.0.1:20000/api/health（ZAOBOT_TLS=off 时用 http）
  数据目录被占用：sudo systemctl status zaobot；pgrep -af 'zaobot .* serve'
                  不要手工删除 zaobot.lock
  升级校验失败：重新复制包与 .sha256，再 sha256sum -c
  升级后健康检查失败：查看 /var/log/zaobot/upgrade-*.attempt.log；
                      脚本会自动回滚，也可按上面的手动回滚步骤处理
  SELinux 拒绝：不要 setenforce 0；用 ausearch -m AVC -ts recent 定位，
                再 semanage fcontext / restorecon 打标签
  Docker 连不上：sudo systemctl status docker --no-pager；sudo docker info；
                 sudo ls -l /var/run/docker.sock。面板以 root 运行，
                 正常不需要 docker 组；rootless Docker 要单独配置。
  反向代理真实 IP：本机反代默认可用；反代在别处时加
                  --trusted-proxy <反代IP>/32，并用 $proxy_add_x_forwarded_for 追加。
  证书签发失败：确认域名指向本机、80 端口可达、站点已应用并含
                /.well-known/acme-challenge/、certbot 已安装；可先用 Staging。

七、完整文档与包体积
  完整说明见仓库 docs/安装与升级.md、docs/使用手册.md、docs/安全说明.md、
  docs/常见问题.md。这些全文不放入离线包，避免改变包内文件结构；四份文档
  压缩后约 90 KB，相对 10 MB 级的二进制不大，但没有它们也能完成安装、升级与
  常用操作。包本身已默认 strip 二进制、gzip compresslevel=9；要控制体积，
  不要用 --no-strip，也不要把构建缓存、日志或数据库导出打进包。
  本版本不提供在线更新。

八、许可证
  本软件以 MIT 许可证发布，全文见包内 LICENSE；安装后同样位于
  /usr/local/share/zaobot/LICENSE。第三方依赖的许可证以各自声明为准。
"""


def container_build(version: str, base_image: str) -> tuple[str, str, dict[str, str]]:
    """在 FRF 上 docker build 并取回二进制到远端临时路径。

    返回 (remote_bin, build_tag, info)，info 含 build_image/build_image_id/
    container_os/container_glibc。失败时清理容器与临时文件并退出。
    """
    rid = f"{time.strftime('%Y%m%d-%H%M%S')}-{os.getpid()}-{secrets.token_hex(3)}"
    tag = f"zaobot-rhel9-build:{version}-{rid}"
    cname = f"zaobot-release-{rid}"
    remote_bin = f"/tmp/zaobot-release-{rid}.zaobot"
    build_log = EVIDENCE / "docker-build.log"

    cmd = (
        f"cd {REMOTE} && docker build -f {CONTAINERFILE} --target build "
        f"-t {shlex.quote(tag)} --build-arg BASE={shlex.quote(base_image)} ."
    )
    print(f"      docker build：{base_image}")
    EVIDENCE.mkdir(parents=True, exist_ok=True)
    rc = ssh_stream(cmd, log_path=build_log, timeout=7200)
    if rc != 0:
        fail(f"docker build 失败（退出码 {rc}），日志：{build_log.relative_to(ROOT)}")

    container_created = False
    try:
        docker(["create", "--name", cname, tag], timeout=120)
        container_created = True
        docker(["cp", f"{cname}:/src/target/release/zaobot", remote_bin], timeout=120)
        ssh(f"chmod 0755 {remote_bin}", timeout=60)
        image_id = docker(["image", "inspect", "-f", "{{.Id}}", tag], timeout=60)
        container_os = docker(
            ["run", "--rm", tag, "sh", "-c",
             '. /etc/os-release 2>/dev/null; printf %s "$PRETTY_NAME"'],
            timeout=120,
        )
        container_glibc = docker(
            ["run", "--rm", tag, "sh", "-c", "ldd --version 2>&1 | sed -n '1p'"],
            timeout=120,
        )
    except BaseException:
        docker(["rm", "-f", cname], timeout=60, check=False)
        ssh(f"rm -f {remote_bin}", timeout=60, check=False)
        raise
    finally:
        if container_created:
            docker(["rm", "-f", cname], timeout=60, check=False)
        # tag 带本次构建的唯一后缀；镜像只是取二进制的临时载体，不保留旧版本。
        # 只移除本次 tag（不会删除共享层或其他 tag），失败不影响已校验的发布包。
        docker(["image", "rm", tag], timeout=120, check=False)

    return remote_bin, tag, {
        "build_image": base_image,
        "build_image_id": image_id,
        "container_os": container_os.strip(),
        "container_glibc": container_glibc.strip(),
    }


def verify_container_binary(remote_bin: str, version: str) -> dict[str, str]:
    """在 FRF 上校验容器产物，写 version.txt / objdump-glibc.txt。失败即退出。"""
    version_output = ssh(f"{remote_bin} --version", timeout=60)
    file_output = ssh(f"file -b {remote_bin}", timeout=60)
    binary_size = int(ssh(f"stat -c '%s' {remote_bin}", timeout=60))
    bin_stat = ssh(f"stat -c '%Y %y' {remote_bin}", timeout=60)
    binary_mtime_epoch, binary_mtime_text = bin_stat.split(" ", 1)

    glibc_listing = ssh(
        f"objdump -T {remote_bin} | grep -o 'GLIBC_[0-9.]*' | sort -uV", timeout=120
    )
    lines = [ln.strip() for ln in glibc_listing.splitlines() if ln.strip()]
    if not lines:
        fail("objdump -T 没有解析到任何 GLIBC 版本符号")
    glibc_max = lines[-1]
    bad = ssh(
        f"objdump -T {remote_bin} | grep -E 'GLIBC_2\\.(3[5-9]|4[0-9])' || true", timeout=120
    ).strip()

    problems: list[str] = []
    if version not in version_output:
        problems.append(f"zaobot --version 不含 {version}（实际：{version_output}）")
    if "ELF 64-bit" not in file_output or "x86-64" not in file_output:
        problems.append(f"不是 x86-64 ELF（file：{file_output}）")
    if glibc_tuple(glibc_max.removeprefix("GLIBC_")) > (2, 34):
        problems.append(f"最高 GLIBC 需求 {glibc_max} > GLIBC_2.34")
    if bad:
        problems.append(f"存在 GLIBC 2.35+ 引用：\n{bad}")
    # 体积只用来拦截 debug/未 strip 构建（那种会到 100 MB 级）；1.11.x 的
    # opt-level=z + fat LTO 产物实际约 20.4 MB，旧上界 19 MiB 已不适用。
    if not (16 * 1024 * 1024 <= binary_size <= 22 * 1024 * 1024):
        problems.append(f"二进制体积 {binary_size} 不在 16–22 MB 区间")

    write_evidence("version.txt", "\n".join([
        f"zaobot_version_output: {version_output}",
        f"file: {file_output}",
        f"binary_size_bytes: {binary_size}",
        f"binary_mtime: {binary_mtime_text}",
        "",
    ]))
    write_evidence("objdump-glibc.txt", "\n".join([
        f"binary: {remote_bin}",
        f"glibc_max: {glibc_max}",
        f"required_max: GLIBC_2.34",
        f"glibc_2_35_plus: {'FOUND' if bad else 'none'}",
        "",
        "--- objdump -T | grep -o 'GLIBC_[0-9.]*' | sort -uV ---",
        *lines,
        "",
        "--- objdump -T | grep -E 'GLIBC_2\\.(3[5-9]|4[0-9])' ---",
        bad or "(no output)",
        "",
    ]))

    if problems:
        fail("容器产物校验失败：\n  - " + "\n  - ".join(problems))

    return {
        "version_output": version_output,
        "file_output": file_output,
        "binary_size": str(binary_size),
        "binary_mtime_epoch": binary_mtime_epoch,
        "binary_mtime_text": binary_mtime_text,
        "glibc_max": glibc_max,
        "glibc_2_35_plus": "none" if not bad else "FOUND",
    }


def main() -> None:
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)  # type: ignore[attr-defined]
        sys.stderr.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)  # type: ignore[attr-defined]
    except AttributeError:
        pass

    parser = argparse.ArgumentParser(description="构建 ZaoBot 离线发布包")
    parser.add_argument("--version", required=True, help="发布版本，例如 0.1.0")
    parser.add_argument("--skip-build", action="store_true", help="跳过构建（只重新打包）")
    parser.add_argument("--no-strip", action="store_true", help="不 strip 二进制副本")
    parser.add_argument(
        "--container", action="store_true",
        help="在 FRF 的 Docker（RHEL 9 兼容镜像）里构建，产出 glibc ≤ 2.34 的正式二进制",
    )
    parser.add_argument(
        "--skip-sync", action="store_true",
        help="容器模式下跳过 devbox.py sync（默认会同步）",
    )
    parser.add_argument(
        "--base-image", default=os.environ.get("ZAOBOT_BASE_IMAGE", DEFAULT_BASE_IMAGE),
        help=f"容器构建基础镜像（默认 {DEFAULT_BASE_IMAGE}）",
    )
    args = parser.parse_args()

    version: str = args.version.strip()
    if not version or any(c not in "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-" for c in version):
        fail(f"版本号不合法：{version!r}")

    if args.container and args.skip_build:
        # 容器产物不会落到 target/release/zaobot；两者同用只会静默打出宿主二进制。
        fail("--container 不能与 --skip-build 同用：请去掉 --skip-build 完整构建，"
             "或去掉 --container 复用 FRF 上的宿主产物重新打包")

    install_src = SCRIPTS / "install.sh"
    unit_src = SCRIPTS / "zaobot.service"
    jobs_service_src = SCRIPTS / "zaobot-jobs.service"
    jobs_timer_src = SCRIPTS / "zaobot-jobs.timer"
    for p in (install_src, unit_src, jobs_service_src, jobs_timer_src):
        if not p.is_file():
            fail(f"缺少发布文件：{p}")

    container_info: dict[str, str] | None = None
    remote_cleanup: list[str] = []
    remote_bin = REMOTE_BIN
    rid = f"{time.strftime('%Y%m%d-%H%M%S')}-{os.getpid()}-{secrets.token_hex(3)}"
    remote_strip = f"/tmp/zaobot-release-{rid}.zaobot"
    stripped_remote = False
    binary_label = "unstripped target/release/zaobot"

    # ── 1. 构建 ──────────────────────────────────────────────────────────
    if args.container and not args.skip_build:
        print("[1/6] 容器模式：同步源码到 FRF")
        if args.skip_sync:
            print("      跳过同步（--skip-sync）")
        else:
            run([sys.executable, str(SCRIPTS / "devbox.py"), "sync"], timeout=3600)
        print(f"[2/6] 在 FRF 上用 Docker 构建（{CONTAINERFILE}）")
        remote_bin, build_tag, container_info = container_build(version, args.base_image)
        remote_cleanup.append(remote_bin)
        binary_label = "container build (release profile, strip=symbols)"
        print(f"      临时镜像 {build_tag} 已删除；临时容器已删除")
    elif args.skip_build:
        print("[1/6] 跳过构建（--skip-build），使用 FRF 上已有的 target/release/zaobot")
    else:
        print("[1/6] 在 FRF 上构建当前源码（python scripts/devbox.py build）")
        run([sys.executable, str(SCRIPTS / "devbox.py"), "build"], timeout=3600)

    try:
        # ── 2. strip（宿主构建的产物才需要；容器 profile 已 strip） ─────
        if args.skip_build or not args.container:
            if not args.no_strip:
                print("[2/6] 在 FRF 上 strip 二进制副本（不改 target/release/zaobot）")
                r = run(
                    ["ssh", "-o", "BatchMode=yes", HOST,
                     f"strip -o {remote_strip} {REMOTE_BIN} && chmod 0755 {remote_strip}"],
                    check=False,
                )
                if r.returncode == 0:
                    remote_bin = remote_strip
                    remote_cleanup.append(remote_strip)
                    stripped_remote = True
                    binary_label = "stripped copy"
                else:
                    print("      strip 失败，使用未 strip 的产物：" + (r.stderr or r.stdout).strip())
            else:
                print("[2/6] 跳过 strip（--no-strip）")
        else:
            print("[2/6] 容器产物已按 release profile strip，跳过二次 strip")

        # ── 3. 校验版本与构建机信息 ──────────────────────────────────────
        if args.container and container_info is not None:
            print("[3/6] 校验容器产物（版本 / GLIBC / ELF / 体积）")
            checked = verify_container_binary(remote_bin, version)
            version_output = checked["version_output"]
            file_output = checked["file_output"]
            binary_mtime_epoch = checked["binary_mtime_epoch"]
            binary_mtime_text = checked["binary_mtime_text"]
            binary_size = int(checked["binary_size"])
            print(f"      {version_output}")
            print(f"      {file_output}")
            print(f"      最高 GLIBC：{checked['glibc_max']}；2.35+：{checked['glibc_2_35_plus']}")
            print(f"      体积：{human_size(binary_size)}（{binary_size} 字节）")
            build_epoch = int(ssh("date -u +%s", timeout=60))
            build_os = container_info["container_os"]
            glibc_line = container_info["container_glibc"]
        else:
            version_output = ssh(f"{remote_bin} --version", timeout=60)
            print(f"      二进制版本输出：{version_output}")
            if version not in version_output:
                fail(f"二进制 --version 输出不包含目标版本 {version}（实际：{version_output}）")
            glibc_line = ssh("ldd --version 2>&1 | head -n 1", timeout=60)
            build_os = ssh("sh -c '. /etc/os-release 2>/dev/null; printf %s \"$PRETTY_NAME\"'", timeout=60)
            bin_stat = ssh(f"stat -c '%Y %y' {remote_bin}", timeout=60)
            binary_mtime_epoch, binary_mtime_text = bin_stat.split(" ", 1)
            build_epoch = int(ssh("date -u +%s", timeout=60))
            binary_size = int(ssh(f"stat -c '%s' {remote_bin}", timeout=60))
            file_output = ""

        hostname = ssh("hostname", timeout=60)
        machine = ssh("uname -m", timeout=60)

        # ── 4. 拉取并打包 ────────────────────────────────────────────────
        print("[4/6] 拉取二进制并打包")
        out_dir = DIST_RELEASE / version
        out_dir.mkdir(parents=True, exist_ok=True)
        staging = pathlib.Path(tempfile.mkdtemp(prefix=".zaobot-release-", dir=str(out_dir)))
        local_bin = staging / "zaobot"
        scp_from_remote(remote_bin, local_bin)
        if not local_bin.is_file():
            fail("拉取二进制失败")
        os.chmod(local_bin, 0o755)
        binary_sha = sha256_file(local_bin)
        local_bin_size = local_bin.stat().st_size

        readme = readme_text(version)
        package_name = f"zaobot_{version}_linux_amd64.tar.gz"
        package_path = out_dir / package_name
        package_tmp = out_dir / (package_name + ".tmp")

        # 包内固定文件，文件模式也固定，避免受 Windows 权限影响。
        def lf_file(path: pathlib.Path) -> bytes:
            return path.read_text(encoding="utf-8").replace("\r\n", "\n").encode("utf-8")

        contents: list[tuple[str, bytes, int]] = [
            ("zaobot", local_bin.read_bytes(), 0o755),
            ("zaobot.service", lf_file(unit_src), 0o644),
            ("zaobot-jobs.service", lf_file(jobs_service_src), 0o644),
            ("zaobot-jobs.timer", lf_file(jobs_timer_src), 0o644),
            ("install.sh", lf_file(install_src), 0o755),
            ("README", readme.encode("utf-8"), 0o644),
            # MIT 许可证随包分发：二进制与脚本都按 MIT 发布，缺 LICENSE 的包
            # 在再分发时不完整。
            ("LICENSE", (ROOT / "LICENSE").read_bytes(), 0o644),
        ]
        with tarfile.open(package_tmp, "w:gz", compresslevel=9) as tf:
            for name, data, mode in contents:
                add_bytes(tf, name, data, mode, build_epoch)
        os.replace(package_tmp, package_path)

        package_sha = sha256_file(package_path)
        package_size = package_path.stat().st_size

        # 发布目录里的独立安装脚本（与包内 install.sh 相同内容）。
        install_out = out_dir / "zaobot_install.sh"
        install_out.write_bytes(lf_file(install_src))
        os.chmod(install_out, 0o755)
        install_sha = sha256_file(install_out)

        (out_dir / (package_name + ".sha256")).write_text(
            f"{package_sha}  {package_name}\n", encoding="utf-8", newline="\n"
        )

        # ── 5. MANIFEST / SHA256SUMS ─────────────────────────────────────
        if args.container and container_info is not None:
            build_method = f"container (docker build -f {CONTAINERFILE})"
            baseline_note = "目标 Debian 12+ / RHEL 9+ / Rocky 9+ / Alma 9+（glibc 2.34+，x86_64）"
            glibc_field = f"glibc (build container, ldd --version first line): {glibc_line}"
        else:
            build_method = "host (python scripts/devbox.py build)"
            baseline_note = "目标 Debian 12+（glibc 2.36+，x86_64）；构建机较新时以本文件的 glibc 行为准。"
            glibc_field = f"glibc (build machine, ldd --version first line): {glibc_line}"

        manifest_lines = [
            "ZAOBOT RELEASE MANIFEST",
            f"version: {version}",
            f"target: linux/{machine}",
            f"built_on: {build_os}",
            f"build_host: {HOST} ({hostname})",
            f"built_at_utc: {time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(build_epoch))}",
            f"build_method: {build_method}",
        ]
        if container_info is not None:
            manifest_lines += [
                f"build_image: {container_info['build_image']}",
                f"build_image_id: {container_info['build_image_id']}",
            ]
        manifest_lines += [
            f"binary_mtime: {binary_mtime_text}",
            glibc_field,
            f"zaobot_version_output: {version_output}",
            f"binary: {binary_label}",
            f"binary_size_bytes: {local_bin_size}",
            f"binary_sha256: {binary_sha}",
            f"package: {package_name}",
            f"package_size_bytes: {package_size}",
            f"package_sha256: {package_sha}",
            "package_contents: zaobot, zaobot.service, zaobot-jobs.service, zaobot-jobs.timer, install.sh, README, LICENSE",
            "readme_contents: 安装/升级/卸载 + 使用/安全/常见问题精简版",
            "docs_in_package: README + LICENSE（完整文档留在仓库 docs/，不随包分发）",
            f"baseline_note: {baseline_note}",
        ]
        if args.container and container_info is not None:
            manifest_lines += [
                f"binary_glibc_max: {checked['glibc_max']}",
                f"weak_glibc_2_35_plus: {checked['glibc_2_35_plus']}",
            ]
        manifest = "\n".join(manifest_lines + [""])

        manifest_path = out_dir / "MANIFEST"
        manifest_path.write_text(manifest, encoding="utf-8", newline="\n")
        manifest_sha = sha256_file(manifest_path)

        sums = "\n".join([
            f"{package_sha}  {package_name}",
            f"{install_sha}  zaobot_install.sh",
            f"{manifest_sha}  MANIFEST",
            "",
        ])
        sums_path = out_dir / "SHA256SUMS"
        sums_path.write_text(sums, encoding="utf-8", newline="\n")

        if args.container:
            shutil.copyfile(manifest_path, EVIDENCE / "MANIFEST")
            shutil.copyfile(sums_path, EVIDENCE / "SHA256SUMS")

        shutil.rmtree(staging, ignore_errors=True)
        removed_releases = prune_release_dirs(version)
        if removed_releases:
            print(f"      已清理旧发布包：{', '.join(p.name for p in removed_releases)}（最多保留 5 个版本）")

        print("[5/6] 产物")
        print(f"      目录      {out_dir}")
        print(f"      包        {package_name}")
        print(f"      大小      {human_size(package_size)}（{package_size} 字节）")
        print(f"      sha256    {package_sha}")
        print(f"      二进制    {version_output}，{binary_label}")
        print(f"      glibc     {glibc_line}")
        if args.container and container_info is not None:
            print(f"      最高GLIBC {checked['glibc_max']}（2.35+：{checked['glibc_2_35_plus']}）")
        print()
        print("[6/6] 完成：")
        for name in ("MANIFEST", "SHA256SUMS", package_name, package_name + ".sha256", "zaobot_install.sh"):
            print(f"      dist/release/{version}/{name}")
        if args.container:
            print(f"      证据      {EVIDENCE.relative_to(ROOT)}/")
    finally:
        for path in remote_cleanup:
            ssh(f"rm -f {path}", timeout=60, check=False)


if __name__ == "__main__":
    main()
