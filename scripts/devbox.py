#!/usr/bin/env python3
"""把 FRF（Debian 13，20 核 32G）当构建机。Windows 只负责编辑。

命令面：

    python scripts/devbox.py build   [-p CRATE]... [--fresh]  同步 + 编译（默认 zaobot-cli release）
                                           --fresh：先 cargo clean --release -p 全部工作区 crate
    python scripts/devbox.py test    [-p CRATE]... [--filter 子串]
    python scripts/devbox.py clippy  [-p CRATE]...
    python scripts/devbox.py fmt                        远端 cargo fmt --all，改动拉回本地
    python scripts/devbox.py fmt-check                  只检查格式
    python scripts/devbox.py check                      fmt-check → clippy → 全量 test
    python scripts/devbox.py sync                       只做镜像同步
    python scripts/devbox.py preview start|stop|status [--port N]
    python scripts/devbox.py snapshot [标签]            本地快照（最多保留最新 5 个）
    python scripts/devbox.py snapshots                  列出已有快照
    python scripts/devbox.py push | deploy | run | shell | status

同步、编译、测试在远端**同一把 flock** 里完成：两个任务同时跑也不会互相覆盖。
镜像同步会删除远端 crates/、scripts/、docs/ 下不在本次打包清单里的文件，
所以本地删掉的文件（例如被 rust-embed 嵌进二进制的前端脚本）在远端也会消失。

快照恢复（手工）：确认没有未保存改动后执行
    tar xzf dist/snapshots/<快照>.tar.gz -C .
它覆盖当前工作树，不会自动删除快照里不存在的文件。

前提：~/.ssh/config 里已有 Host frf（HostName 192.168.5.105，Port 56180）。
远端工作目录：/app/github/ZaoBot（同机其他 6 个项目不受影响）。
"""

from __future__ import annotations

import argparse
import hashlib
import io
import os
import pathlib
import re
import secrets
import shlex
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib

ROOT = pathlib.Path(__file__).resolve().parent.parent
HOST = "frf"
REMOTE = "/app/github/ZaoBot"
LAN_HOST = "192.168.5.105"

DIST = ROOT / "dist"
SNAPSHOT_DIR = DIST / "snapshots"
BIN_REMOTE = f"{REMOTE}/target/release/zaobot"
BIN_LOCAL = DIST / "zaobot-linux-amd64"

LOCK = f"{REMOTE}/.devbox.lock"
HOLDER = f"{REMOTE}/.devbox.holder"
REMOTE_DEVBOX = "$HOME/.zaobot-devbox"

PREVIEW_DIR = "/tmp/zaobot-preview"
PREVIEW_PORT = 20090
PREVIEW_PASS = "Preview-ZaoBot-12345"

SKIP_DIRS = {
    "target", ".git", "dist", ".workbuddy", "node_modules",
    "__pycache__", ".dev-data", ".claude", "snapshots",
}
SKIP_FILES = {".remote.env", "zaobot-src.tar.gz"}
SKIP_SUFFIX = (".db", ".db-wal", ".db-shm")

# 远端同步时在解包前后各跑一次：sha256 比对，内容变了的文件把 mtime 设成远端当前时刻，
# 内容没变的恢复成解包前的 mtime。参数：pre|post <根目录> <manifest> <状态文件>。
SYNC_HASH_HELPER = r"""
import hashlib
import json
import os
import sys
import time

mode, root, manifest, state = sys.argv[1:5]


def listing(path):
    try:
        with open(path, encoding="utf-8") as f:
            return [ln for ln in f.read().splitlines() if ln]
    except OSError:
        return []


def digest(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1 << 20)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest()


def safe(rel):
    return bool(rel) and not os.path.isabs(rel) and ".." not in rel.split("/")


if mode == "pre":
    snap = {}
    for rel in listing(manifest):
        if not safe(rel):
            continue
        path = os.path.join(root, rel)
        try:
            st = os.stat(path)
            snap[rel] = [digest(path), st.st_mtime_ns]
        except OSError:
            pass
    with open(state, "w", encoding="utf-8") as f:
        json.dump(snap, f)
else:
    with open(state, encoding="utf-8") as f:
        snap = json.load(f)
    changed = []
    unreadable = 0
    for rel in listing(manifest):
        if not safe(rel):
            continue
        path = os.path.join(root, rel)
        try:
            current = digest(path)
        except OSError:
            unreadable += 1
            continue
        old = snap.get(rel)
        if old is not None and old[0] == current:
            os.utime(path, ns=(old[1], old[1]))
        else:
            changed.append(rel)
    now = time.time_ns()
    for rel in changed:
        try:
            os.utime(os.path.join(root, rel), ns=(now, now))
        except OSError:
            pass
    print("本次同步有 %d 个文件内容变化" % len(changed))
    for rel in changed[:8]:
        print("  " + rel)
    if len(changed) > 8:
        print("  …另有 %d 个，未逐一列出" % (len(changed) - 8))
    if unreadable:
        print("警告：%d 个清单文件读取失败，未参与比较" % unreadable)
"""


# ── 本地工具 ─────────────────────────────────────────────────────────────


def new_rid() -> str:
    """时间戳-进程号-随机数：两个任务同时上传不会撞名。"""
    return f"{time.strftime('%Y%m%d-%H%M%S')}-{os.getpid()}-{secrets.token_hex(3)}"


def fmt_size(n: int) -> str:
    if n >= 1024 * 1024:
        return f"{n / 1024 / 1024:.1f} MB"
    if n >= 1024:
        return f"{n / 1024:.0f} KB"
    return f"{n} B"


def ssh_capture(cmd: str, timeout: int = 120, input_text: str | None = None) -> subprocess.CompletedProcess:
    if input_text is None:
        return subprocess.run(
            ["ssh", "-o", "BatchMode=yes", HOST, cmd],
            cwd=ROOT, text=True, encoding="utf-8", errors="replace",
            capture_output=True, timeout=timeout,
        )
    # Windows 文本管道会把 \n 转成 CRLF，远端 bash 会把它当成命令的一部分。
    # 脚本一律按 UTF-8/LF 字节写入 stdin，返回时再解码。
    result = subprocess.run(
        ["ssh", "-o", "BatchMode=yes", HOST, cmd],
        cwd=ROOT, input=input_text.encode("utf-8"),
        capture_output=True, timeout=timeout,
    )
    result.stdout = result.stdout.decode("utf-8", errors="replace")
    result.stderr = result.stderr.decode("utf-8", errors="replace")
    return result


def ssh_ok(cmd: str, timeout: int = 120) -> subprocess.CompletedProcess:
    r = ssh_capture(cmd, timeout=timeout)
    if r.returncode != 0:
        detail = (r.stderr or r.stdout).strip()
        sys.exit(f"远端命令失败（退出码 {r.returncode}）：{cmd}\n{detail}")
    return r


def scp(local: pathlib.Path | str, remote: str, timeout: int = 600) -> None:
    r = subprocess.run(
        ["scp", "-q", str(local), f"{HOST}:{remote}"],
        cwd=ROOT, text=True, encoding="utf-8", errors="replace",
        capture_output=True, timeout=timeout,
    )
    if r.returncode != 0:
        sys.exit(f"上传失败：{r.stderr.strip()}")


# ── 打包与镜像清单 ───────────────────────────────────────────────────────


def iter_pack_files():
    for root, dirs, files in os.walk(ROOT):
        dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS)
        for name in sorted(files):
            p = pathlib.Path(root) / name
            rel = p.relative_to(ROOT).as_posix()
            if rel in SKIP_FILES:
                continue
            if rel.endswith(SKIP_SUFFIX):
                continue
            # .png 只在仓库根目录跳过；crates/server/web 下将来放图片要能同步
            if rel.endswith(".png") and "/" not in rel:
                continue
            yield p, rel


def pack(out: pathlib.Path | None = None) -> tuple[pathlib.Path, int]:
    """打 tar.gz，内含 .devbox-manifest（每行一个正斜杠相对路径）。"""
    out = out or (DIST / "zaobot-src.tar.gz")
    out.parent.mkdir(parents=True, exist_ok=True)
    files = list(iter_pack_files())
    with tarfile.open(out, "w:gz") as tf:
        for p, rel in files:
            tf.add(p, arcname=rel)  # 默认保留 mtime，未变文件不会触发重编译
        data = ("\n".join(rel for _, rel in files) + "\n").encode("utf-8")
        info = tarfile.TarInfo(".devbox-manifest")
        info.size = len(data)
        info.mtime = int(time.time())
        info.mode = 0o644
        tf.addfile(info, io.BytesIO(data))
    return out, len(files)


def _write_temp_script(text: str) -> pathlib.Path:
    fd, path = tempfile.mkstemp(prefix="zaobot-devbox-", suffix=".sh")
    # newline='\n'：Windows 默认 CRLF 会让远端报 $'\r': command not found
    with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    return pathlib.Path(path)


# ── 远端脚本渲染 ─────────────────────────────────────────────────────────


def render_script(rid: str, label: str, body: str) -> str:
    lines = [
        "#!/usr/bin/env bash",
        "set -u",
        f"cd {REMOTE} || exit 97",
        'DEVBOX_DIR="$HOME/.zaobot-devbox"',
        f"LOG=/tmp/zaobot-devbox-{rid}.log",
        "FAILED=0",
        "cleanup() {",
        f'  rm -f "$DEVBOX_DIR/in-{rid}.tar.gz" "$DEVBOX_DIR/run-{rid}.sh"',
        f'  rm -f "$DEVBOX_DIR/sync-{rid}.py" "$DEVBOX_DIR/sync-{rid}.json"',
        f"  rm -f {HOLDER}",
        "}",
        "trap cleanup EXIT",
        # cargo 不在非登录 shell 的 PATH 里；这是用户自己的工具链目录
        'command -v cargo >/dev/null 2>&1 || export PATH="$HOME/.cargo/bin:$PATH"',
        f"printf '%s|%s|%s\\n' {shlex.quote(label)} \"$(date +%s)\" \"$(hostname)\" > {HOLDER}",
        f"echo \"锁已获取：{label}\"",
        "",
        "run_phase() {",
        '  local name="$1"; shift',
        "  local t0 t1 pid tk rc ms",
        "  t0=$(date +%s%N)",
        '  "$@" > "$LOG" 2>&1 &',
        "  pid=$!",
        "  (",
        "    while sleep 2; do",
        '      ms=$(( ($(date +%s%N) - t0) / 1000000 ))',
        "      printf '::tick %s %d.%03d\\n' \"$name\" $((ms/1000)) $((ms%1000))",
        "    done",
        "  ) &",
        "  tk=$!",
        '  wait "$pid"; rc=$?',
        '  kill "$tk" 2>/dev/null; wait "$tk" 2>/dev/null',
        "  t1=$(date +%s%N)",
        "  ms=$(( (t1 - t0) / 1000000 ))",
        "  printf '::phase %s %s %d.%03d\\n' \"$name\" \"$rc\" $((ms/1000)) $((ms%1000))",
        '  if [ "$rc" -ne 0 ]; then FAILED=1; fi',
        "  return 0",
        "}",
        "",
        "sync_phase() {",
        "  local t0 t1 rc ms have want extra man force_touch",
        "  t0=$(date +%s%N)",
        f"  man={REMOTE}/.devbox-manifest",
        "  force_touch=0",
        "  # 解包前：按上一次的清单记下每个文件的内容哈希与 mtime",
        "  if command -v python3 >/dev/null 2>&1; then",
        f'    python3 "$HELPER" pre {REMOTE} "$man" "$STATE" || force_touch=1',
        "  else",
        '    echo "警告：远端没有 python3，无法比对内容哈希"',
        "    force_touch=1",
        "  fi",
        f'  tar xzf "$DEVBOX_DIR/in-{rid}.tar.gz" -C {REMOTE}',
        "  rc=$?",
        "  if [ $rc -ne 0 ]; then",
        "    t1=$(date +%s%N); ms=$(( (t1-t0)/1000000 ))",
        "    printf '::phase sync %s %d.%03d\\n' \"$rc\" $((ms/1000)) $((ms%1000))",
        "    echo 解包失败",
        "    return 1",
        "  fi",
        "  # 解包后：内容变了（或新出现）的文件 touch 到当前时刻；没变的恢复解包前的 mtime",
        '  if [ "$force_touch" -eq 0 ]; then',
        f'    python3 "$HELPER" post {REMOTE} "$man" "$STATE" || force_touch=1',
        "  fi",
        '  if [ "$force_touch" -ne 0 ]; then',
        '    echo "哈希比对不可用：本次把清单里的全部文件按已变化处理（会重编）"',
        '    tr \'\\n\' \'\\0\' < "$man" | xargs -0 -r touch -- || true',
        "  fi",
        f"  have=/tmp/zaobot-devbox-{rid}.have",
        f"  want=/tmp/zaobot-devbox-{rid}.want",
        f"  extra=/tmp/zaobot-devbox-{rid}.extra",
        f"  ( cd {REMOTE} && find crates scripts docs -type f 2>/dev/null ) | LC_ALL=C sort > \"$have\" 2>/dev/null || true",
        '  if [ -f "$man" ]; then',
        "    grep -E '^(crates|scripts|docs)/' \"$man\" | LC_ALL=C sort > \"$want\" || true",
        "  else",
        '    : > "$want"',
        "  fi",
        '  LC_ALL=C comm -23 "$have" "$want" > "$extra" || true',
        '  while IFS= read -r f; do [ -n "$f" ] && rm -f -- "/app/github/ZaoBot/$f"; done < "$extra"',
        f"  ( cd {REMOTE} && find crates scripts docs -depth -type d -empty -delete 2>/dev/null ) || true",
        '  echo "镜像同步：$(wc -l < "$have") 个文件，清理 $(wc -l < "$extra") 个陈旧文件"',
        '  rm -f "$have" "$want" "$extra"',
        "  t1=$(date +%s%N); ms=$(( (t1-t0)/1000000 ))",
        "  printf '::phase sync %s %d.%03d\\n' 0 $((ms/1000)) $((ms%1000))",
        "  return 0",
        "}",
        "",
        f'HELPER="$DEVBOX_DIR/sync-{rid}.py"',
        f'STATE="$DEVBOX_DIR/sync-{rid}.json"',
        "cat > \"$HELPER\" <<'ZAOBOT_DEVBOX_SYNC_PY'",
        *SYNC_HASH_HELPER.strip("\n").splitlines(),
        "ZAOBOT_DEVBOX_SYNC_PY",
        "",
        "sync_phase || exit 98",
        # 必须在本轮源码包解包之后清理，否则会删掉当前任务自己的 in-<rid>.tar.gz。
        # 已持构建锁，先前任务的上传包/脚本不会再有读者；日志只保留最近 7 天。
        'find "$DEVBOX_DIR" -maxdepth 1 -type f \\( -name "in-*.tar.gz" -o -name "run-*.sh" -o -name "sync-*.py" -o -name "sync-*.json" \\) -delete',
        'find /tmp -maxdepth 1 -type f -name "zaobot-devbox-*.log" -mtime +7 -delete',
        # 当前 zaobot 永不删除；只清 7 天未再使用的编译中间产物，Cargo 需要时会重建。
        f'find -L {REMOTE}/target/release -mindepth 2 -maxdepth 2 -type f -mtime +7 -delete 2>/dev/null || true',
        "",
        body,
        "",
        'exit "$FAILED"',
        "",
    ]
    return "\n".join(lines)


def _crate_args(crates: list[str]) -> str:
    return "".join(f" -p {c}" for c in crates)


def body_build(crates: list[str], _rid: str = "", fresh: bool = False) -> str:
    args = _crate_args(crates) if crates else " -p zaobot-cli"
    lines = []
    if fresh:
        # crate 名从各 Cargo.toml 读（workspace_crates），不写死；只清 release、只清这些 crate，
        # 第三方依赖与 target/ 下的其它产物保留。
        names = sorted(workspace_crates())
        clean_args = "".join(f" -p {shlex.quote(n)}" for n in names)
        lines.append(f"run_phase clean cargo clean --release{clean_args}")
        lines.append('if [ "$FAILED" -ne 0 ]; then exit 1; fi')
    lines += [
        f"run_phase build cargo build --release{args}",
        'if [ "$FAILED" -eq 0 ]; then grep -E "^warning:" "$LOG" | head -5 | sed "s/^/  /"; fi',
    ]
    return "\n".join(lines)


def body_test(crates: list[str], test_filter: str | None):
    def make(_rid: str) -> str:
        lines = []
        filt = f" -- {shlex.quote(test_filter)}" if test_filter else ""
        if crates:
            lines.append(f"run_phase test cargo test{_crate_args(crates)}{filt}")
        else:
            lines.append("run_phase build cargo build --release -p zaobot-cli")
            lines.append('if [ "$FAILED" -ne 0 ]; then exit 1; fi')
            lines.append(f"run_phase test cargo test --workspace{filt}")
        lines.append('if [ "$FAILED" -eq 0 ]; then grep -E "^test result:" "$LOG"; fi')
        return "\n".join(lines)
    return make


def body_clippy(crates: list[str]) -> str:
    args = _crate_args(crates)
    return f"run_phase clippy cargo clippy --all-targets{args} -- -D warnings"


def body_fmt(rid: str) -> str:
    return "\n".join([
        "run_phase fmt cargo fmt --all",
        'if [ "$FAILED" -eq 0 ]; then',
        f"  ( cd {REMOTE} && find . -path ./target -prune -o -type f -name '*.rs' -print | sed 's#^\\./##' | LC_ALL=C sort ) > /tmp/zaobot-devbox-{rid}.rslist",
        f"  tar czf /tmp/zaobot-devbox-{rid}-fmt.tar.gz -C {REMOTE} -T /tmp/zaobot-devbox-{rid}.rslist",
        f'  echo "::fmt-tar /tmp/zaobot-devbox-{rid}-fmt.tar.gz"',
        "fi",
    ])


def body_fmt_check(rid: str) -> str:
    return "\n".join([
        "run_phase fmt-check cargo fmt --all --check",
        'if [ "$FAILED" -ne 0 ]; then',
        f"  grep -E '^Diff in ' \"$LOG\" | sed -E 's#^Diff in {REMOTE}/##; s# at line [0-9]+:$##' | LC_ALL=C sort -u",
        "fi",
    ])


def body_sync(_rid: str) -> str:
    return ""


# ── 临界区执行 ───────────────────────────────────────────────────────────


class RunResult:
    def __init__(self, rid: str) -> None:
        self.rid = rid
        self.phases: dict[str, tuple[int, float]] = {}
        self.test_results: list[str] = []
        self.notes: list[str] = []
        self.exit_code = 0

    @property
    def ok(self) -> bool:
        return bool(self.phases) and all(rc == 0 for rc, _ in self.phases.values())

    def phase_failed(self, name: str) -> bool:
        return name in self.phases and self.phases[name][0] != 0

    def phase_seconds(self, name: str) -> float:
        return self.phases.get(name, (0, 0.0))[1]


def _read_holder() -> tuple[str, int] | None:
    try:
        r = ssh_capture(f'if [ -f {HOLDER} ]; then echo "$(cat {HOLDER})|$(date +%s)"; fi', timeout=10)
    except Exception:
        return None
    txt = r.stdout.strip()
    parts = txt.split("|")
    if len(parts) != 4:
        return None
    action, start, _host, now = parts
    try:
        return action, max(0, int(now) - int(start))
    except ValueError:
        return None


def run_critical(label: str, body_builder, tgz: pathlib.Path,
                 extra_uploads: list[tuple[pathlib.Path, str]] | None = None) -> RunResult:
    rid = new_rid()
    body = body_builder(rid)
    script = render_script(rid, label, body)

    ssh_ok(f"mkdir -p {REMOTE_DEVBOX}")
    scp(tgz, f"~/.zaobot-devbox/in-{rid}.tar.gz")
    tmp = _write_temp_script(script)
    try:
        scp(tmp, f"~/.zaobot-devbox/run-{rid}.sh")
    finally:
        tmp.unlink(missing_ok=True)
    for local, remote in (extra_uploads or []):
        scp(local, remote)

    remote_sh = f"~/.zaobot-devbox/run-{rid}.sh"
    cmd = ["ssh", "-o", "BatchMode=yes", HOST, f"flock -w 1800 {LOCK} bash {remote_sh}"]
    res = RunResult(rid)

    # 进锁之前先看一眼：如果已经有人在临界区里，立刻告诉调用方在等谁
    held = _read_holder()
    if held and held[1] >= 1:
        print(f"等待构建锁：{held[0]} 已运行 {held[1]}s", flush=True)

    proc = subprocess.Popen(
        cmd, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        text=True, encoding="utf-8", errors="replace", bufsize=1,
    )

    stop = threading.Event()

    def wait_reporter() -> None:
        while not stop.wait(5):
            h = _read_holder()
            if h and h[1] >= 1:  # 0s 是自己脚本刚写的 holder，不要误报
                print(f"等待构建锁：{h[0]} 已运行 {h[1]}s", flush=True)

    reporter = threading.Thread(target=wait_reporter, daemon=True)
    reporter.start()

    first_line = True
    assert proc.stdout is not None
    for raw in proc.stdout:
        line = raw.rstrip("\n")
        if first_line:
            first_line = False
            stop.set()  # 远端脚本已经在输出了，说明锁已拿到
        if line.startswith("::phase "):
            parts = line.split(None, 3)
            if len(parts) == 4:
                name, rc, secs = parts[1], parts[2], parts[3]
                try:
                    res.phases[name] = (int(rc), float(secs))
                except ValueError:
                    continue
                state = "通过" if int(rc) == 0 else "失败"
                print(f"  [{name}] {state}  {float(secs):.2f}s")
        elif line.startswith("::tick "):
            parts = line.split(None, 2)
            if len(parts) == 3:
                print(f"  … {parts[1]} {parts[2]}s")
        elif line.startswith("::fmt-tar "):
            res.notes.append(line.split(None, 1)[1])
        elif line.startswith("test result:"):
            res.test_results.append(line.strip())
        elif line != "":
            print(line)

    res.exit_code = proc.wait()
    stop.set()
    reporter.join(timeout=1)
    return res


def fetch_log(rid: str) -> str:
    r = ssh_capture(f"cat /tmp/zaobot-devbox-{rid}.log 2>/dev/null", timeout=60)
    return r.stdout


def _log_path_hint(rid: str) -> str:
    return f"ssh frf cat /tmp/zaobot-devbox-{rid}.log"


def require_ran(res: RunResult) -> None:
    """ssh/flock 根本没跑起来，或镜像同步没成功。"""
    if not res.phases:
        sys.exit(
            f"没有执行任何阶段（退出码 {res.exit_code}）："
            "可能等待构建锁超时（30 分钟）或远端不可达。"
        )
    if res.phase_failed("sync"):
        log = fetch_log(res.rid)
        print("\n".join(log.splitlines()[-80:]))
        sys.exit("镜像同步失败")


def report_compile_failure(res: RunResult, phase: str = "") -> None:
    log = fetch_log(res.rid)
    lines = log.splitlines()
    idx = next((i for i, ln in enumerate(lines) if ln.startswith("error")), None)
    if idx is None:
        idx = max(0, len(lines) - 150)
    print()
    print("\n".join(lines[idx:idx + 150]))
    errors = sum(1 for ln in lines if ln.startswith("error"))
    print(f"共 {errors} 个错误，完整日志：{_log_path_hint(res.rid)}")
    sys.exit(1)


def report_test_failure(res: RunResult) -> None:
    log = fetch_log(res.rid)
    if "failures:" not in log:
        report_compile_failure(res)
        return
    lines = log.splitlines()
    first = next(i for i, ln in enumerate(lines) if ln.strip() == "failures:")
    print()
    print("\n".join(lines[first:first + 200]))
    last = max(i for i, ln in enumerate(lines) if ln.strip() == "failures:")
    names = []
    for ln in lines[last + 1:]:
        if ln.strip().startswith("test result:"):
            break
        if re.match(r"^\s{4}\S+$", ln):
            names.append(ln.strip())
    if not names:
        m = re.search(r"test result: FAILED\. \d+ passed; (\d+) failed", log)
        names = [f"{m.group(1)} 个用例" if m else "未知"]
    print(f"失败 {len(names)} 个：{', '.join(names)}")
    sys.exit(1)


def print_test_success(res: RunResult) -> int:
    total = 0
    for line in res.test_results:
        print("  " + line)
        parts = line.split()
        if len(parts) > 3 and parts[3].isdigit():
            total += int(parts[3])
    print(f"全部通过，共 {total} 个测试")
    return total


def update_cargo_lock() -> None:
    local = ROOT / "Cargo.lock"
    r = ssh_capture(f"sha256sum {REMOTE}/Cargo.lock 2>/dev/null | cut -d' ' -f1")
    remote_hash = r.stdout.strip()
    if not remote_hash:
        return
    local_hash = hashlib.sha256(local.read_bytes()).hexdigest() if local.exists() else ""
    if remote_hash == local_hash:
        return
    rr = subprocess.run(
        ["scp", "-q", f"{HOST}:{REMOTE}/Cargo.lock", str(local)],
        cwd=ROOT, text=True, encoding="utf-8", errors="replace", capture_output=True,
    )
    if rr.returncode == 0:
        print("Cargo.lock 已从构建机更新")
    else:
        print(f"Cargo.lock 拉回失败：{rr.stderr.strip()}")


# ── crate 校验 ───────────────────────────────────────────────────────────


def workspace_crates() -> dict[str, str]:
    data = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    members = data.get("workspace", {}).get("members", [])
    names: dict[str, str] = {}
    for member in members:
        manifest = ROOT / member / "Cargo.toml"
        try:
            pkg = tomllib.loads(manifest.read_text(encoding="utf-8")).get("package", {})
        except (OSError, tomllib.TOMLDecodeError):
            continue
        name = pkg.get("name")
        if name:
            names[name] = member
    return names


def validate_crates(crates: list[str]) -> list[str]:
    known = workspace_crates()
    bad = [c for c in crates if c not in known]
    if bad:
        sys.exit(
            f"没有这个 crate：{', '.join(bad)}\n"
            f"可用：{', '.join(sorted(known))}"
        )
    return crates


# ── 动作 ─────────────────────────────────────────────────────────────────


def cmd_build(crates: list[str], fresh: bool = False) -> None:
    crates = validate_crates(crates)
    tgz, _ = pack()
    label = "build" + ("" if crates else " zaobot-cli") + "".join(f" -p {c}" for c in crates)
    if fresh:
        label += " --fresh"
    res = run_critical(label, lambda rid: body_build(crates, rid, fresh), tgz)
    if not res.ok:
        require_ran(res)
        report_compile_failure(res)
    if fresh:
        print(f"清理通过  {res.phase_seconds('clean'):.1f}s（cargo clean --release -p 全部 {len(workspace_crates())} 个工作区 crate）")
    print(f"编译通过  {res.phase_seconds('build'):.1f}s")
    update_cargo_lock()


def cmd_test(crates: list[str], test_filter: str | None) -> int:
    crates = validate_crates(crates)
    tgz, _ = pack()
    label = "test" + "".join(f" -p {c}" for c in crates)
    if test_filter:
        label += f" --filter {test_filter}"
    res = run_critical(label, body_test(crates, test_filter), tgz)
    if not res.ok:
        require_ran(res)
        if res.phase_failed("build"):
            report_compile_failure(res, "build")
        report_test_failure(res)
    total = print_test_success(res)
    update_cargo_lock()
    return total


def cmd_clippy(crates: list[str]) -> None:
    crates = validate_crates(crates)
    tgz, _ = pack()
    label = "clippy" + "".join(f" -p {c}" for c in crates)
    res = run_critical(label, lambda rid: body_clippy(crates), tgz)
    if not res.ok:
        require_ran(res)
        report_compile_failure(res, "clippy")
    print(f"clippy 通过  {res.phase_seconds('clippy'):.1f}s")


def cmd_fmt_check() -> None:
    tgz, _ = pack()
    res = run_critical("fmt-check", body_fmt_check, tgz)
    if not res.ok:
        require_ran(res)
        print("格式检查未通过（文件名见上）")
        sys.exit(1)
    print(f"fmt-check 通过  {res.phase_seconds('fmt-check'):.1f}s")


def cmd_fmt() -> None:
    tgz, _ = pack()
    res = run_critical("fmt", body_fmt, tgz)
    if not res.ok:
        require_ran(res)
        log = fetch_log(res.rid)
        print("\n".join(log.splitlines()[-80:]))
        sys.exit("格式化失败")

    remote_tar = f"/tmp/zaobot-devbox-{res.rid}-fmt.tar.gz"
    fd, local_path = tempfile.mkstemp(prefix="zaobot-devbox-fmt-", suffix=".tar.gz")
    os.close(fd)
    local_tar = pathlib.Path(local_path)
    try:
        r = subprocess.run(
            ["scp", "-q", f"{HOST}:{remote_tar}", str(local_tar)],
            cwd=ROOT, text=True, encoding="utf-8", errors="replace", capture_output=True,
        )
        if r.returncode != 0:
            sys.exit(f"拉回格式化结果失败：{r.stderr.strip()}")
        changed = apply_fmt_tar(local_tar)
    finally:
        local_tar.unlink(missing_ok=True)
        ssh_capture(f"rm -f {remote_tar}")

    print(f"格式化：修改 {len(changed)} 个文件")
    for rel in changed:
        print("  " + rel)


def apply_fmt_tar(local_tar: pathlib.Path) -> list[str]:
    changed: list[str] = []
    with tarfile.open(local_tar, "r:gz") as tf:
        for member in tf.getmembers():
            if not member.isfile():
                continue
            rel = pathlib.PurePosixPath(member.name)
            if rel.is_absolute() or ".." in rel.parts:
                continue
            dest = ROOT.joinpath(*rel.parts)
            fobj = tf.extractfile(member)
            if fobj is None:
                continue
            data = fobj.read()
            old = dest.read_bytes() if dest.exists() else None
            if old != data:
                dest.parent.mkdir(parents=True, exist_ok=True)
                dest.write_bytes(data)
                changed.append(rel.as_posix())
    return sorted(changed)


def cmd_check() -> None:
    cmd_fmt_check()
    cmd_clippy([])
    total = cmd_test([], None)
    # 传输中断/远端重启时 run_critical 可能以「命令没开始」收尾并返回 0 个测试；
    # 这种结果绝不能当成 CHECK OK（R-34 部署前遇到过）。
    if total <= 0:
        sys.exit("CHECK FAILED：测试总数为 0（构建或传输中断），门禁不算通过")
    print(f"CHECK OK  fmt clippy test={total}")


def cmd_sync() -> None:
    tgz, _ = pack()
    res = run_critical("sync", body_sync, tgz)
    if not res.ok:
        require_ran(res)
        log = fetch_log(res.rid)
        print("\n".join(log.splitlines()[-80:]))
        sys.exit("镜像同步失败")
    print(f"同步完成  {res.phase_seconds('sync'):.1f}s")


# ── preview ──────────────────────────────────────────────────────────────


def preview_stop(quiet: bool = False) -> bool:
    script = f"""
pid=$(cat {PREVIEW_DIR}/zaobot.pid 2>/dev/null || true)
if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && tr '\\0' ' ' < /proc/$pid/cmdline 2>/dev/null | grep -q "zaobot-preview"; then
  kill "$pid" 2>/dev/null
  for i in $(seq 1 20); do kill -0 "$pid" 2>/dev/null || break; sleep 0.3; done
  kill -9 "$pid" 2>/dev/null || true
fi
pkill -f "[z]aobot --data-dir {PREVIEW_DIR}" 2>/dev/null || true
rm -f {PREVIEW_DIR}/zaobot.pid
"""
    ssh_ok(script)
    if not quiet:
        print("预览实例已停止（若原先未运行则无操作）")
    return True


def preview_start(port: int) -> None:
    preview_stop(quiet=True)
    cmd_build([])  # 内部包含镜像同步

    ssh_ok(f"mkdir -p {PREVIEW_DIR}")
    ssh_ok(f"rm -f {PREVIEW_DIR}/zaobot.pid {PREVIEW_DIR}/zaobot.port")
    start = (
        f"cd {REMOTE} || exit 97; "
        f"( setsid nohup bash -c 'echo $$ > {PREVIEW_DIR}/zaobot.pid; "
        f"echo {port} > {PREVIEW_DIR}/zaobot.port; "
        f"exec ./target/release/zaobot --data-dir {PREVIEW_DIR} --port {port} "
        f"--bind 0.0.0.0 serve' "
        f"> {PREVIEW_DIR}/zaobot.log 2>&1 < /dev/null & ) ; echo started"
    )
    launched = ssh_capture(start, timeout=30)
    if launched.returncode != 0 or "started" not in launched.stdout:
        print((launched.stderr or launched.stdout).strip())
        sys.exit("预览实例启动命令失败")

    health = ssh_capture(
        f"for i in $(seq 1 60); do "
        f"curl -s -m 2 http://127.0.0.1:{port}/api/health | grep -q '\"ok\":true' && exit 0; "
        f"sleep 0.5; done; exit 1",
        timeout=90,
    )
    if health.returncode != 0:
        log = ssh_capture(f"tail -30 {PREVIEW_DIR}/zaobot.log").stdout
        print(log)
        ssh_ok(f"pkill -f '[p]anel --data-dir {PREVIEW_DIR}' 2>/dev/null || true")
        ssh_ok(f"rm -f {PREVIEW_DIR}/zaobot.pid")
        sys.exit("预览实例启动失败")

    ssh_ok(
        f"cd {REMOTE} && ./target/release/zaobot --data-dir {PREVIEW_DIR} passwd "
        f"--user admin --password '{PREVIEW_PASS}' > /dev/null"
    )
    print(f"预览实例已启动：http://{LAN_HOST}:{port}")
    print(f"  管理员: admin   口令: {PREVIEW_PASS}")
    print(f"  数据目录: {PREVIEW_DIR}   日志: {PREVIEW_DIR}/zaobot.log")


def preview_status() -> None:
    script = f"""
pid=$(cat {PREVIEW_DIR}/zaobot.pid 2>/dev/null || true)
if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && tr '\\0' ' ' < /proc/$pid/cmdline 2>/dev/null | grep -q "zaobot-preview"; then
  et=$(ps -o etimes= -p "$pid" 2>/dev/null | tr -d ' ')
  echo "预览实例：运行中  pid=$pid  端口=$(cat {PREVIEW_DIR}/zaobot.port 2>/dev/null || echo ?)  已运行 ${{et}}s"
else
  echo "预览实例：未运行"
fi
"""
    print(ssh_capture(script).stdout.strip())


# ── 快照 ─────────────────────────────────────────────────────────────────


def cmd_snapshot(tag: str) -> None:
    SNAPSHOT_DIR.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    safe = re.sub(r"[^A-Za-z0-9_.-]+", "-", tag).strip("-")
    name = f"zaobot-{stamp}" + (f"-{safe}" if safe else "") + ".tar.gz"
    out = SNAPSHOT_DIR / name
    _, n = pack(out)
    snaps = sorted(SNAPSHOT_DIR.glob("zaobot-*.tar.gz"))
    for old in snaps[:-5]:
        old.unlink(missing_ok=True)
    print(f"快照 {out.relative_to(ROOT).as_posix()}  {fmt_size(out.stat().st_size)}  （{n} 个文件）")


def cmd_snapshots() -> None:
    snaps = sorted(SNAPSHOT_DIR.glob("zaobot-*.tar.gz"), reverse=True)
    if not snaps:
        print("还没有快照")
        return
    for p in snaps:
        when = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(p.stat().st_mtime))
        print(f"  {p.name}  {fmt_size(p.stat().st_size)}  {when}")
    print(f"共 {len(snaps)} 个（最多保留 5 个）")


# ── 保留动作 ─────────────────────────────────────────────────────────────


def pull() -> pathlib.Path:
    DIST.mkdir(exist_ok=True)
    r = subprocess.run(
        ["scp", "-q", f"{HOST}:{BIN_REMOTE}", str(BIN_LOCAL)],
        cwd=ROOT, text=True, encoding="utf-8", errors="replace", capture_output=True,
    )
    if r.returncode != 0:
        sys.exit(f"拉取产物失败：{r.stderr.strip()}")
    size = BIN_LOCAL.stat().st_size / 1024 / 1024
    print(f"产物 {BIN_LOCAL.relative_to(ROOT).as_posix()}  {size:.1f} MB")
    return BIN_LOCAL


def cmd_run(port: str) -> None:
    cmd_build([])
    print(f"在 FRF 上启动，Ctrl+C 停止。本机访问 http://{LAN_HOST}:{port}")
    subprocess.run([
        "ssh", "-t", HOST,
        f"cd {REMOTE} && ./target/release/zaobot --data-dir ~/.zaobot-dev --port {port} serve",
    ])


def cmd_push() -> None:
    cmd_build([])
    pull()


def cmd_deploy() -> None:
    cmd_build([])
    bin_path = pull()
    print("投递到云端测试机")
    subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "deploy.py"), "--binary", str(bin_path)],
        cwd=ROOT,
    )


def cmd_shell() -> None:
    subprocess.run(["ssh", "-t", HOST, f"cd {REMOTE} && exec bash -l"])


def cmd_status() -> None:
    cmd = f"""export PATH="$HOME/.cargo/bin:$PATH"
echo "主机: $(hostname)"
echo "内核: $(uname -r)"
echo "核心: $(nproc)  内存: $(free -g | awk 'NR==2{{print $2"G"}}')"
echo "源码: $(du -sh {REMOTE} 2>/dev/null | cut -f1 || echo 未同步)"
echo "cargo: $(cargo --version 2>/dev/null || echo 未安装)"
echo "产物: $(ls -lh {BIN_REMOTE} 2>/dev/null | awk '{{print $5}}' || echo 未构建)"
if [ -f {HOLDER} ]; then
  IFS='|' read -r a s h < {HOLDER}
  echo "构建锁: $a 由 $h 持有，已运行 $(( $(date +%s) - s ))s"
else
  echo "构建锁: 空闲"
fi
echo "/app 剩余: $(df -h /app | awk 'NR==2{{print $4}}')"
pid=$(cat {PREVIEW_DIR}/zaobot.pid 2>/dev/null || true)
if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null && tr '\\0' ' ' < /proc/$pid/cmdline 2>/dev/null | grep -q "zaobot-preview"; then
  echo "预览实例: 运行中 pid=$pid 端口=$(cat {PREVIEW_DIR}/zaobot.port 2>/dev/null || echo ?) 已运行 $(ps -o etimes= -p $pid | tr -d ' ')s"
else
  echo "预览实例: 未运行"
fi"""
    # 多行命令经 stdin 交给 bash，避免 Windows OpenSSH 对命令行里的引号/换行二次解析。
    r = ssh_capture("bash -s", input_text=cmd)
    print(r.stdout.strip() or r.stderr.strip())
    if r.returncode != 0:
        sys.exit(r.returncode)


# ── 入口 ─────────────────────────────────────────────────────────────────


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="devbox.py",
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    sub = parser.add_subparsers(dest="action")

    def add_packages(p: argparse.ArgumentParser) -> None:
        p.add_argument("-p", "--package", dest="crates", action="append", default=[],
                       metavar="CRATE", help="只碰指定 crate（可重复；不带则全量）")

    p = sub.add_parser("build", help="同步 + 编译")
    add_packages(p)
    p.add_argument("--fresh", action="store_true",
                   help="构建前 cargo clean --release -p <全部工作区 crate>（发布用，确保不沿用旧产物）")

    p = sub.add_parser("test", help="同步 + 编译 + 测试")
    add_packages(p)
    p.add_argument("--filter", default=None, help="透传给 cargo test -- <子串>")

    p = sub.add_parser("clippy", help="cargo clippy --all-targets -- -D warnings")
    add_packages(p)

    sub.add_parser("fmt", help="远端 cargo fmt --all，改动拉回本地")
    sub.add_parser("fmt-check", help="cargo fmt --all --check")
    sub.add_parser("check", help="fmt-check → clippy → 全量 test")
    sub.add_parser("sync", help="只做镜像同步")

    p = sub.add_parser("preview", help="局域网预览实例")
    p.add_argument("sub", choices=("start", "stop", "status"))
    p.add_argument("--port", type=int, default=PREVIEW_PORT)

    p = sub.add_parser("snapshot", help="本地快照（无 git 时的回退点）")
    p.add_argument("tag", nargs="?", default="")
    sub.add_parser("snapshots", help="列出已有快照")

    for name in ("push", "deploy", "shell", "status"):
        sub.add_parser(name, help=f"保留动作：{name}")

    p = sub.add_parser("run", help="编译 + 前台运行")
    p.add_argument("port", nargs="?", default="20000")

    return parser


def main() -> None:
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)  # type: ignore[attr-defined]
        sys.stderr.reconfigure(encoding="utf-8", errors="replace", line_buffering=True)  # type: ignore[attr-defined]
    except AttributeError:
        pass

    args = build_parser().parse_args(sys.argv[1:] or ["build"])
    action = args.action

    if action == "build":
        cmd_build(args.crates, args.fresh)
    elif action == "test":
        cmd_test(args.crates, args.filter)
    elif action == "clippy":
        cmd_clippy(args.crates)
    elif action == "fmt":
        cmd_fmt()
    elif action == "fmt-check":
        cmd_fmt_check()
    elif action == "check":
        cmd_check()
    elif action == "sync":
        cmd_sync()
    elif action == "preview":
        if args.sub == "start":
            preview_start(args.port)
        elif args.sub == "stop":
            preview_stop()
        else:
            preview_status()
    elif action == "snapshot":
        cmd_snapshot(args.tag)
    elif action == "snapshots":
        cmd_snapshots()
    elif action == "run":
        cmd_run(args.port)
    elif action == "push":
        cmd_push()
    elif action == "deploy":
        cmd_deploy()
    elif action == "shell":
        cmd_shell()
    elif action == "status":
        cmd_status()
    else:
        build_parser().print_help()


if __name__ == "__main__":
    main()
