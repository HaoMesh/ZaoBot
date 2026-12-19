#!/usr/bin/env python3
"""本机开发循环：改代码 -> 自动重编译 -> 自动重启 -> 刷新浏览器。

    python scripts/dev.py                 # 127.0.0.1:20000，数据在 .dev-data
    python scripts/dev.py --port 20100    # 换端口
    python scripts/dev.py --release       # 用 release 配置
    python scripts/dev.py --no-watch      # 只跑一次，不监听

为什么要有这个脚本：

    面板 95% 的代码（HTTP 路由、鉴权、SQLite、前端、LLM 接入）与操作系统
    无关，在 Windows 上和 Debian 上行为一致。这部分改动在本机验证就够了，
    推到测试机去验证是白花时间。

    只有碰这些才需要去 Linux 上验：/proc 解析、systemctl、apt、
    文件权限与属主、信号语义、systemd 单元、防火墙。

    所以本脚本负责快，deploy.py 负责真。两者不该混为一谈。
"""

from __future__ import annotations

import argparse
import os
import pathlib
import socket
import subprocess
import sys
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
SKIP_DIRS = {"target", ".git", "dist", ".dev-data", ".workbuddy", "node_modules", "__pycache__"}
WATCH_SUFFIX = {".rs", ".toml", ".html", ".css", ".js", ".md"}
BIN_NAME = "zaobot.exe" if os.name == "nt" else "zaobot"


def binary(release: bool) -> pathlib.Path:
    profile = "release" if release else "debug"
    return ROOT / "target" / profile / BIN_NAME


def snapshot() -> dict[pathlib.Path, float]:
    """记录全部源文件的 mtime。用来判断"有没有人改了东西"。"""
    state: dict[pathlib.Path, float] = {}
    for root, dirs, files in os.walk(ROOT):
        dirs[:] = [d for d in dirs if d not in SKIP_DIRS]
        for name in files:
            p = pathlib.Path(root) / name
            if p.suffix not in WATCH_SUFFIX:
                continue
            try:
                state[p] = p.stat().st_mtime_ns
            except OSError:
                pass
    return state


def changed_files(old: dict, new: dict) -> list[str]:
    touched = {k for k in set(old) | set(new) if old.get(k) != new.get(k)}
    return sorted(str(p.relative_to(ROOT)).replace("\\", "/") for p in touched)


def build(release: bool) -> bool:
    cmd = ["cargo", "build", "-p", "zaobot-cli"]
    if release:
        cmd.append("--release")
    started = time.perf_counter()
    proc = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace")
    elapsed = time.perf_counter() - started
    if proc.returncode != 0:
        sys.stdout.write(proc.stdout[-4000:])
        sys.stdout.write(proc.stderr[-4000:])
        print(f"\n编译失败（{elapsed:.1f}s），等下一次改动。")
        return False
    warnings = [ln for ln in proc.stderr.splitlines() if ln.startswith("warning:")]
    print(f"编译通过 {elapsed:.1f}s" + (f"（{len(warnings)} 条警告）" if warnings else ""))
    return True


def port_busy(port: int) -> bool:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        return s.connect_ex(("127.0.0.1", port)) == 0


def start(release: bool, port: int, data_dir: pathlib.Path) -> subprocess.Popen:
    data_dir.mkdir(parents=True, exist_ok=True)
    cmd = [str(binary(release)), "--data-dir", str(data_dir), "--port", str(port), "serve"]
    # 子进程直接继承终端，面板自己打印的首启密码才能被看见
    return subprocess.Popen(cmd, cwd=ROOT)


def stop(proc: subprocess.Popen) -> None:
    if proc.poll() is not None:
        return
    if os.name == "nt":
        # ZaoBot 自己不派生子进程，但 taskkill 更彻底，避免端口被占
        subprocess.run(["taskkill", "/F", "/T", "/PID", str(proc.pid)],
                       capture_output=True)
    else:
        proc.terminate()
    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()


def wait_for_change(base: dict) -> None:
    print("等待文件变更…", end="", flush=True)
    while True:
        time.sleep(0.6)
        current = snapshot()
        if current != base:
            touched = changed_files(base, current)
            print(f"\r检测到改动: {', '.join(touched[:3])}" + (f" 等 {len(touched)} 个文件" if len(touched) > 3 else ""))
            return


def main() -> None:
    # stdout 被重定向到文件时默认块缓冲，日志会糊在一起看不清时序
    try:
        sys.stdout.reconfigure(line_buffering=True)  # type: ignore[attr-defined]
    except AttributeError:
        pass

    ap = argparse.ArgumentParser(description="本机开发循环")
    ap.add_argument("--port", type=int, default=20000)
    ap.add_argument("--data-dir", default=".dev-data")
    ap.add_argument("--release", action="store_true")
    ap.add_argument("--no-watch", action="store_true")
    args = ap.parse_args()

    data_dir = (ROOT / args.data_dir).resolve()
    if port_busy(args.port):
        sys.exit(f"端口 {args.port} 已被占用，换一个：--port {args.port + 1}")

    build(args.release)
    proc = start(args.release, args.port, data_dir)
    print(f"面板已启动: http://127.0.0.1:{args.port}   数据: {data_dir}")

    try:
        while True:
            base = snapshot()
            if args.no_watch:
                proc.wait()
                return

            reason = None
            while True:
                time.sleep(0.6)
                code = proc.poll()
                if code is not None:
                    print(f"面板已退出（code={code}）")
                    reason = "exited"
                    break
                if snapshot() != base:
                    touched = changed_files(base, snapshot())
                    head = ", ".join(touched[:3])
                    more = f" 等 {len(touched)} 个文件" if len(touched) > 3 else ""
                    print(f"改动: {head}{more}")
                    reason = "changed"
                    break

            stop(proc)
            if reason == "exited":
                wait_for_change(base)
                if not build(args.release):
                    continue
            else:
                if not build(args.release):
                    wait_for_change(snapshot())
                    continue
            proc = start(args.release, args.port, data_dir)
    except KeyboardInterrupt:
        print("\n停止")
    finally:
        stop(proc)


if __name__ == "__main__":
    main()
