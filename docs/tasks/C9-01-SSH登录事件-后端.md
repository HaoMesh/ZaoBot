# C9-01：SSH 最近登录事件（后端只读）

> 状态：**待派发**。Cycle 9，2026-12-05。
> 范围：`crates/server/src/routes_ssh.rs`、`crates/server/src/lib.rs`（只加一条路由）。
> **不部署生产**。

## 0. 为什么

C5 已能看到「当前登录会话」，但看不到**最近成功/失败登录**。journal 在 Debian 13 上比
utmp/wtmpdb 更稳定（FRF 就没有 wtmp/btmp，wtmpdb 输出格式也不同）；`sshd` 的
`Accepted ...` / `Failed ...` 行足以回答「最近谁登录过、谁在试密码」。

只读，不新增写能力，不依赖 utmp/wtmpdb。

## 1. 接口

```
GET /api/ssh/logins      （short 组，AuthUser；只读，不写审计、不建 run）
```

成功：

```json
{
  "available": true,
  "note": null,
  "events": [
    {"at":"2026-12-05T02:07:45+0800","kind":"success","user":"root",
     "ip":"192.168.5.10","port":52344,"method":"publickey"},
    {"at":"2026-12-05T02:08:01+0800","kind":"failed","user":"admin",
     "ip":"203.0.113.9","port":40000,"method":"password"}
  ]
}
```

- `kind`: `"success"` | `"failed"`。
- `at`：journal `short-iso` 的时间戳原文（截 40 字符）；找不到 ISO 时间戳的行丢弃。
- `user` ≤64、`ip` ≤45、`method` ≤32；控制字符剔除。
- 最多 **20** 条，**最新在前**。
- 命令失败/无 journal 权限 → `available=false`、`events=[]`、`note` 为原因（截 200）；**不要 500**。
- 命令成功但没有任何 sshd 登录行 → `available=true`、`events=[]`。

## 2. 取数（argv，禁止 shell）

首选：

```rust
CmdSpec::new("journalctl")
    .args(["-u", "ssh.service", "-u", "sshd.service", "--no-pager",
           "-o", "short-iso", "-n", "500"])
    .env([("LC_ALL","C".into()), ("LANG","C".into())])
    .timeout(Duration::from_secs(10))
```

- 首选失败（unit 不存在/非 0）→ 回退：
  `["-t","sshd","-t","sshd-session","--no-pager","-o","short-iso","-n","500"]`
- 两次都失败 → `available=false` + note（优先第一次 stderr 首行，截 200；否则通用文案）。
- 不读 `/var/log/auth.log`、不读 utmp/wtmp、不调用 `last`。

## 3. 解析（`parse_login_events`）

对每行：

- 必须包含 `Accepted ` 或 `Failed `；否则跳过。
- 时间：找第一个以 `YYYY-MM-DDTHH:MM:SS` 开头的 token（journal short-iso 行首），截 40；
  找不到则跳过该行。
- `Accepted <method> for <user> from <ip> port <port>`：
  - `kind=success`，method 为 `Accepted ` 后、` for ` 前的第一个 token；
  - user 为 ` for ` 后、` from ` 前的内容（正常无空格；若有空格取首 token）。
- `Failed <method> for [invalid user ]<user> from <ip> port <port>`：
  - `kind=failed`；
  - 若 `for ` 后以 `invalid user ` 开头，user 取其后到 ` from ` 的内容；否则同 success。
- `ip` 用 `std::net::IpAddr` 校验，非法则丢弃该事件；`port` 解析 `u16`，失败为 `null`。
- method 缺失为 `null`。
- 事件收集后按 journal 输出（旧→新）反转，取前 20 条（最新在前）。
- 坏行跳过，不 panic；不因单行缺字段丢整批。

## 4. 路由

`lib.rs` short 组，与 `/ssh/status`、`/ssh/sessions` 并列：

```rust
.route("/ssh/logins", get(routes_ssh::logins))
```

## 5. 测试（≥ 9）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 未登录 | 401 |
| 2 | Accepted publickey | kind/user/ip/port/method/at 正确 |
| 3 | Failed password + invalid user | user 为 `admin`，kind=failed，method=password |
| 4 | IPv6 来源 | ip 保留，port 正确 |
| 5 | 坏行/缺时间/非法 IP | 跳过；其它事件保留 |
| 6 | 最新在前 + 上限 20 | 25 条输入 → 20 条，首条为最新 |
| 7 | 首选失败回退 `-t` | 回退调用发生，`available=true` |
| 8 | 两次都失败 | 200、`available=false`、note 非空 |
| 9 | 空输出 | `available=true`、events=[] |
| 10 | argv/env | `MockRunner.specs()` 断言 `journalctl` 参数与 `LC_ALL=C`；无 shell |
| 11 | 截断/控制字符 | 超长 user/method 截断，控制字符剔除 |

照抄 `routes_ssh.rs` 现有 `state()` / cookie / `MockRunner` 夹具；既有测试不改。

## 6. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter ssh
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server
```

报告：handler/parser 最终代码、路由行、测试名与 `--filter ssh` 计数（改前→改后）、命令尾部、偏离。

## 7. 硬约束

- 只改 `routes_ssh.rs` 与 `lib.rs` 一行路由；不碰 playbook/前端/docs/scripts。
- 只读；外部命令 argv；不新增依赖；失败降级不 500；不部署。
