# C9-03：SSH 登录事件的合并门禁与冒烟

> 状态：**待派发**。Cycle 9，2026-12-05。
> 依赖：C9-01（后端）、C9-02（前端）已交付并通过审查。
> 范围：**只改 `scripts/smoke-agent.py` 的测试断言与假二进制**；跑门禁；不改产品代码。
> **不部署生产**。

## 1. 顺序

1. `python scripts/devbox.py build`（先构建；冒烟用 release 二进制）。
2. `python scripts/devbox.py check` → `CHECK OK fmt clippy test=N`。
3. `cd web-next && npm test`（两轮）、`npx tsc --noEmit`、`npm run build`。
4. 冒烟：先加假 `journalctl` 与断言（§2），再 `python scripts/smoke-agent.py --sections 18`。

## 2. 冒烟新增（第 18 段）

### 2.1 假 `journalctl`

在装假二进制处加 `put(f"{FAKEBIN}/journalctl", FAKE_JOURNAL.replace("__LOG__", SSH_LOGIN_LOG))`，
模块顶部加独立日志常量（不要复用 FW_LOG）：

```python
SSH_LOGIN_LOG = f"{DIR}-journal.log"

FAKE_JOURNAL = """#!/bin/sh
echo "journalctl $*" >> __LOG__
cat <<'OUT'
2026-12-05T02:07:45+0800 host sshd-session[11]: Accepted publickey for root from 192.168.5.10 port 52344 ssh2: ED25519 SHA256:abc
2026-12-05T02:08:01+0800 host sshd-session[12]: Failed password for invalid user admin from 203.0.113.9 port 40000 ssh2
OUT
exit 0
"""
```

- 加入 `chmod +x`、`_clear`、段尾清理（`rm -f {FAKEBIN}/journalctl` 与 `SSH_LOGIN_LOG`）。

### 2.2 断言（放在 SSH 会话断言之后）

```python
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
```

- 只加断言，不改既有断言；fake 输出旧→新，接口应最新在前（admin 在前）。
- 段尾清理必须删除假 `journalctl` 与日志，避免影响后续段。

## 3. 运行冒烟

`python scripts/smoke-agent.py --sections 18`；判据 exit 0、0 FAIL；新增 4 条 PASS；
日志 `dist/verify/c9-03/smoke-18.log`。

## 4. 报告

build 与 mtime；`CHECK OK … test=N`；两轮 npm 数、tsc、build 入口；第 18 段 PASS/FAIL 与新增 4 条结果；
smoke 精确 diff（含清理清单）；任何失败/NOTE。

## 5. 硬约束

- 只改冒烟断言/假二进制；不碰产品代码/docs/构建脚本；不部署；不碰 FRF 其它项目。
- 失败如实报告，不放宽断言。
