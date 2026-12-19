# C5-03：SSH 活跃会话的合并门禁与冒烟

> 状态：**待派发**。Cycle 5，2026-12-05。
> 依赖：C5-01（后端）、C5-02（前端）都已交付并通过主模型审查。
> 范围：**只改 `scripts/smoke-agent.py` 的测试断言**；跑门禁；不改产品代码。
> **不部署生产**。

## 1. 顺序

1. `python scripts/devbox.py build`（先构建；冒烟用 release 二进制）。
2. `python scripts/devbox.py check` → `CHECK OK fmt clippy test=N`。
3. 前端：`cd web-next && npm test`（两轮）、`npx tsc --noEmit`、`npm run build`。
4. 冒烟：先加假 `who` 与断言（§2），再跑 `python scripts/smoke-agent.py --sections 18`。

## 2. 冒烟新增（第 18 段）

### 2.1 假 `who`

在 `_section_security()` 装假二进制处（`FAKE_SSHD` 那一组）加：

```python
put(f"{FAKEBIN}/who", FAKE_WHO.replace("__LOG__", SSH_WHO_LOG))
```

在模块顶部常量区加：

```python
SSH_WHO_LOG = f"{DIR}-who.log"

FAKE_WHO = """#!/bin/sh
echo "who $*" >> __LOG__
cat <<'OUT'
root     pts/0        2026-12-04 23:12   .          1234 (192.168.5.10)
admin    pts/1        2026-12-04 22:50   old        1235 (host.example)
deploy   pts/2        2026-12-04 22:40   00:05      1236
OUT
exit 0
"""
```

- 同时把它加入 `chmod +x` 列表、`_clear(...)` 列表，以及段尾清理
  （`rm -f {FAKEBIN}/ufw … {FAKEBIN}/who`）；清理清单要在报告里逐字给出。
- `SSH_WHO_LOG` 用独立文件，不要复用 `FW_LOG`（后者在段内被多次清空）。

### 2.2 断言（放在 SSH 状态/说明区之后，`api("GET", "/api/ssh/status")` 附近）

```python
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
```

- 只加断言，不改既有断言；若既有「所有 GET 计数」类断言受影响，按实际值更新并在报告里说明。
- 段尾清理必须删掉 `{FAKEBIN}/who` 与 `SSH_WHO_LOG`，避免影响后续段。

## 3. 运行冒烟

```
python scripts/smoke-agent.py --sections 18
```

- 判据：exit 0、`0 FAIL`；新增 5 条 PASS。
- 第 18 段约 1–2 分钟；日志 `dist/verify/c5-03/smoke-18.log`。

## 4. 报告

1. build 结论与二进制 mtime；
2. `CHECK OK … test=N`；
3. 两轮 npm 文件/用例数、tsc 退出码、build 入口；
4. 冒烟 PASS/FAIL、新增 5 条断言原文与结果、段尾清理清单；
5. 冒烟脚本精确 diff；
6. 任何失败 / NOTE / 与预期不符。

## 5. 硬约束

- 只改 `scripts/smoke-agent.py` 的测试断言与假二进制；不碰产品代码、docs、构建脚本。
- 不部署；不碰生产与 FRF 其它项目；不写宿主 `/etc/ssh`、`/etc/fail2ban`。
- 失败如实报告，不得放宽断言。
