#!/usr/bin/env python3
"""把代码推到测试机、编译、替换、重启、验活 —— 这是**外循环**。

    python scripts/deploy.py            # 完整流程（实测约 17 秒）
    python scripts/deploy.py --build    # 只编译，不重启
    python scripts/deploy.py --logs     # 看服务日志

日常改代码请用 scripts/dev.py（本机跑，约 8 秒，不碰网络）。
只有改到 Linux 专有逻辑时才需要跑本脚本：/proc、systemd、apt、
文件属主与权限、信号、防火墙。

判据很简单：这次改动在 Windows 上跑出来的行为和 Linux 上会不一样吗？
不会 -> dev.py。会 -> deploy.py。
"""

import os
import pathlib
import sys
import tarfile
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from remote import connect, run  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parent.parent
REMOTE_DIR = "/opt/zaobot"
REMOTE_BIN = "/usr/local/bin/zaobot"
BUILD_LOG = "/root/build.log"

SKIP_DIRS = {"target", ".git", "dist", ".workbuddy", "node_modules"}
SKIP_FILES = {".remote.env"}


def pack() -> pathlib.Path:
    out = ROOT / "dist" / "zaobot-src.tar.gz"
    out.parent.mkdir(exist_ok=True)
    n = 0
    with tarfile.open(out, "w:gz") as tf:
        for root, dirs, files in os.walk(ROOT):
            dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
            for f in files:
                p = pathlib.Path(root) / f
                rel = p.relative_to(ROOT).as_posix()
                if rel in SKIP_FILES or rel.endswith((".db", ".db-wal", ".db-shm", ".png")):
                    continue
                tf.add(p, arcname=rel)
                n += 1
    print(f"  打包 {n} 个文件，{out.stat().st_size / 1024:.0f} KB")
    return out


def upload(client, local: pathlib.Path, remote: str):
    """SFTP 直传。6.8MB 二进制秒级完成，比 base64 分块快两个数量级。"""
    data = local.read_bytes()
    sftp = client.open_sftp()
    try:
        with sftp.open(remote, "wb") as f:
            f.write(data)
        size = sftp.stat(remote).st_size
    finally:
        sftp.close()
    if size != len(data):
        sys.exit(f"上传不完整：本地 {len(data)} 字节，远端 {size} 字节")


def build(client) -> bool:
    run(
        client,
        f"(cd {REMOTE_DIR} && setsid nohup env PATH=/root/.cargo/bin:/usr/local/bin:/usr/bin:/bin "
        f"cargo build --release > {BUILD_LOG} 2>&1 < /dev/null &) ; echo started",
    )
    print("  编译中", end="", flush=True)
    for _ in range(300):
        time.sleep(1)
        tail = run_capture(client, f"tail -3 {BUILD_LOG}")
        if "error[" in tail or "error:" in tail:
            print("\n编译失败：")
            run(client, f"tail -40 {BUILD_LOG}")
            return False
        if "Finished" in tail:
            print(" 完成")
            return True
        print(".", end="", flush=True)
    print("\n编译超时，查看日志：python scripts/deploy.py --logs")
    return False


def run_capture(client, cmd) -> str:
    stdin, stdout, stderr = client.exec_command(cmd, timeout=60)
    return stdout.read().decode("utf-8", "replace") + stderr.read().decode("utf-8", "replace")


def install_and_restart(client, local_bin: str | None, t_start: float) -> None:
    """重启并验活。local_bin 为 None 表示二进制已经就位，只重启。"""
    t = time.perf_counter()
    print("[4/4] 重启", end="", flush=True)
    run(client, "systemctl stop zaobot 2>/dev/null")
    if local_bin:
        run(client, f"command install -m 0755 {local_bin} {REMOTE_BIN}")
    run(client, "systemctl start zaobot")
    time.sleep(2)
    run(client, 'systemctl is-active zaobot && curl -s -m 5 http://127.0.0.1:20000/api/health')
    print()
    rss = run_capture(client, "ps -o rss= -p $(pgrep -f 'zaobot --data-dir' | head -1) 2>/dev/null")
    if rss.strip().isdigit():
        print(f"  内存占用 {int(rss) / 1024:.1f} MB")
    print(f"      {time.perf_counter() - t:.1f}s")
    print(f"完成，总计 {time.perf_counter() - t_start:.1f}s")


def main():
    # 被管道捕获时默认块缓冲，日志顺序会乱
    try:
        sys.stdout.reconfigure(line_buffering=True)  # type: ignore[attr-defined]
    except AttributeError:
        pass

    arg = sys.argv[1] if len(sys.argv) > 1 else ""
    client = connect()
    try:
        if arg == "--logs":
            run(client, "journalctl -u zaobot -n 60 --no-pager")
            return

        t0 = time.perf_counter()

        # --binary：跳过源码打包与远端编译，直接投递现成产物。
        # 产物由 scripts/devbox.py 在 FRF 上交叉/原生编译得到，仅需 6.8MB 上传。
        if arg == "--binary":
            import gzip

            local = pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else "dist/zaobot-linux-amd64")
            if not local.exists():
                sys.exit(f"找不到产物：{local}")
            raw = local.read_bytes()
            packed = gzip.compress(raw, 9)
            tmpgz = local.with_suffix(local.suffix + ".gz")
            tmpgz.write_bytes(packed)
            print(
                f"[1/3] 上传产物 {local.name}  "
                f"{len(raw) / 1048576:.1f}MB → {len(packed) / 1048576:.1f}MB",
                end="", flush=True,
            )
            upload(client, tmpgz, "/root/zaobot.gz")
            tmpgz.unlink(missing_ok=True)
            print(f"      {time.perf_counter() - t0:.1f}s")
            # 必须先停服务：正在运行的二进制是 busy 状态，写不进去
            run(client, "systemctl stop zaobot 2>/dev/null")
            run(client, "gunzip -c /root/zaobot.gz > /usr/local/bin/zaobot "
                        "&& chmod 755 /usr/local/bin/zaobot && rm -f /root/zaobot.gz")
            install_and_restart(client, None, t0)
            return

        print("[1/4] 打包", end="", flush=True)
        local = pack()
        print(f"      {time.perf_counter() - t0:.1f}s")

        t1 = time.perf_counter()
        print("[2/4] 上传", end="", flush=True)
        upload(client, local, "/root/zaobot-src.tar.gz")
        print(f"      {time.perf_counter() - t1:.1f}s")

        t2 = time.perf_counter()
        print("[3/4] 解压编译")
        run(client, f"mkdir -p {REMOTE_DIR} && tar xzf /root/zaobot-src.tar.gz -C {REMOTE_DIR}")
        if not build(client):
            sys.exit(1)
        print(f"      合计 {time.perf_counter() - t2:.1f}s")

        if arg == "--build":
            print("仅编译，未重启。")
            return

        install_and_restart(client, f"{REMOTE_DIR}/target/release/zaobot", t0)
    finally:
        client.close()


if __name__ == "__main__":
    main()
