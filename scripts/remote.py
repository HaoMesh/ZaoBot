#!/usr/bin/env python3
"""远程开发辅助：在测试机上执行命令、传文件。

凭据从仓库根目录的 .remote.env 读取，不写进命令行历史，也不入库。

    python scripts/remote.py run "uname -a"
    python scripts/remote.py put target/release/zaobot /usr/local/bin/zaobot
    python scripts/remote.py get /var/lib/zaobot/zaobot.db ./zaobot.db
    python scripts/remote.py shell          # 交互式
"""

import os
import sys
import pathlib

import paramiko

ROOT = pathlib.Path(__file__).resolve().parent.parent
ENV_FILE = ROOT / ".remote.env"


def load_env():
    if not ENV_FILE.exists():
        sys.exit(f"缺少 {ENV_FILE}，需要 ZAOBOT_SSH_HOST/PORT/USER/PASS")
    cfg = {}
    for line in ENV_FILE.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if "=" in line:
            k, v = line.split("=", 1)
            cfg[k.strip()] = v.strip().strip('"').strip("'")
    return cfg


def connect():
    cfg = load_env()
    client = paramiko.SSHClient()
    client.set_missing_host_key_policy(paramiko.AutoAddPolicy())
    client.connect(
        hostname=cfg["ZAOBOT_SSH_HOST"],
        port=int(cfg.get("ZAOBOT_SSH_PORT", 22)),
        username=cfg["ZAOBOT_SSH_USER"],
        password=cfg["ZAOBOT_SSH_PASS"],
        timeout=20,
        banner_timeout=20,
        auth_timeout=20,
        look_for_keys=False,
        allow_agent=False,
    )
    return client


def run(client, cmd, timeout=600):
    stdin, stdout, stderr = client.exec_command(cmd, timeout=timeout)
    out = stdout.read().decode("utf-8", "replace")
    err = stderr.read().decode("utf-8", "replace")
    code = stdout.channel.recv_exit_status()
    if out:
        sys.stdout.write(out)
    if err:
        sys.stderr.write(err)
    return code


def main():
    if len(sys.argv) < 3 and sys.argv[1:] not in (["shell"], []):
        sys.exit(__doc__)

    action = sys.argv[1] if len(sys.argv) > 1 else "shell"
    client = connect()

    try:
        if action == "run":
            sys.exit(run(client, sys.argv[2]))
        elif action == "put":
            # 走 SFTP 直传。注意：在 Git Bash 里调用本脚本必须设 MSYS_NO_PATHCONV=1，
            # 否则 /root/xxx 会被改写成 C:/Program Files/Git/root/xxx，SFTP 报 ENOENT。
            local, remote = sys.argv[2], sys.argv[3]
            data = pathlib.Path(local).read_bytes()
            sftp = client.open_sftp()
            try:
                with sftp.open(remote, "wb") as f:
                    f.write(data)
                sftp.chmod(remote, 0o755)
                size = sftp.stat(remote).st_size
            finally:
                sftp.close()
            print(f"uploaded {local} -> {remote} ({size} bytes)")
            if size != len(data):
                sys.exit(f"上传不完整：本地 {len(data)} 字节，远端 {size} 字节")
            # 文本文件统一成 LF，避免 CRLF 在 Linux 上报 $'\r': command not found
            if remote.endswith((".sh", ".py", ".toml", ".md")):
                run(client, f"sed -i 's/\\r$//' {remote}")
        elif action == "get":
            sftp = client.open_sftp()
            sftp.get(sys.argv[2], sys.argv[3])
            print(f"downloaded {sys.argv[2]} -> {sys.argv[3]}")
            sftp.close()
        elif action == "shell":
            chan = client.invoke_shell()
            import select
            import threading

            def reader():
                while True:
                    if chan.recv_ready():
                        sys.stdout.write(chan.recv(4096).decode("utf-8", "replace"))
                        sys.stdout.flush()

            threading.Thread(target=reader, daemon=True).start()
            while True:
                line = sys.stdin.readline()
                if not line:
                    break
                chan.send(line)
        else:
            sys.exit(__doc__)
    finally:
        client.close()


if __name__ == "__main__":
    main()
