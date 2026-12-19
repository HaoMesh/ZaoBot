# C5-01：SSH 活跃会话（后端只读接口 + 解析）

> 状态：**待派发**。Cycle 5，2026-12-05。
> 范围：`crates/server/src/routes_ssh.rs`、`crates/server/src/lib.rs`（只加一条路由）。
> **不部署生产**。

## 0. 为什么

SSH 页签已有配置与 fail2ban（封禁/解封），但看不到**当前谁登录着**。fail2ban 只拦新连接，
已经建立的会话不会消失；管理员需要能确认「这台机器上现在有哪些 SSH 会话、来自哪里」。
只读，不做踢人（`process_control` 的保护名单包含 ssh，踢人需要另一套设计，不在本轮）。

参考需求：1Panel #13841（SSH 登录 IP 异常告警失效）、#13669（SSH 会话断开/键）。本面板只做只读可见性。

## 1. 接口（逐字）

```
GET /api/ssh/sessions      （short 组，AuthUser 即可；只读，不写审计、不产生 run）
```

成功（`who` 可执行）：

```json
{
  "available": true,
  "note": null,
  "sessions": [
    {"user":"root","tty":"pts/0","login_at":"2026-12-04 23:12","idle":".","pid":1234,"host":"192.168.5.10"},
    {"user":"admin","tty":"pts/1","login_at":"2026-12-04 22:50","idle":"00:05","pid":1235,"host":null}
  ]
}
```

- `available=false` 且 `sessions=[]`、`note` 为失败原因（截断到 200 字符）——**不要** 500。
- `host`：`who` 注释里的来源；本地控制台/无注释时为 `null`。
- 字段长度上限：user/tty ≤64、login_at ≤32、idle ≤8、host ≤253；超长截断，控制字符剔除。

## 2. 取数（固定 argv，禁止 shell）

```rust
let spec = CmdSpec::new("who")
    .args(["-u", "--ips"])
    .env([("LC_ALL", "C".into()), ("LANG", "C".into())])
    .timeout(Duration::from_secs(5));
state.runner.exec(spec).await
```

- 先 `who -u --ips`；若命令失败/非 0（老 coreutils / busybox 不认 `--ips`），再试 `who -u`（同样 env）。
- 两次都失败 → `available=false` + note（优先第一次的 stderr 首行；为空则用通用文案）。
- 命令成功但输出为空 → `available=true`、`sessions=[]`（这是合法的「没有会话」）。
- 不读 `/var/run/utmp` 文件、不新增依赖、不调用 `ss`/`last`。

## 3. 解析（`parse_who`）

按空白切 token，**结构不符就跳过该行**，不猜：

- 前两列：`user`、`tty`。
- 找到形如 `YYYY-MM-DD` 的日期 token，紧跟一个 `HH:MM` 时间 token → `login_at = "日期 时间"`；
  找不到就跳过该行。
- 时间之后的 token：
  - `"."` / `"old"` / `HH:MM` → `idle`；
  - 其后的纯数字 token → `pid`；
  - 最后一个形如 `(host)` 的 token → `host`（去掉括号；IPv6 原样保留）。
- `pid`/`host` 缺失允许为 `None`。
- 示例（LC_ALL=C）：

```
root     pts/0        2026-12-04 23:12   .          1234 (192.168.5.10)
root     pts/1        2026-12-04 23:12   old        1235 (host.example)
root     pts/2        2026-12-04 23:12   00:05      1236
admin    pts/3        2026-12-04 22:50   .          1237 (2001:db8::1)
```

## 4. 路由注册

`crates/server/src/lib.rs` 的 short 组（与 `/ssh/status` 并列）：

```rust
.route("/ssh/sessions", get(routes_ssh::sessions))
```

## 5. 测试（`routes_ssh.rs` 的 `mod tests`，≥ 8）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 未登录 | 401 |
| 2 | 正常 4 行样本 | 字段逐个正确；无 host 的行 `host=null`；IPv6 保留 |
| 3 | idle 三种形态 | `.` / `old` / `00:05` 都解析 |
| 4 | `--ips` 失败回退 | 第一次返回失败、第二次（`-u`）成功 → `available=true`；两次调用都记录 |
| 5 | 两次都失败 | 200、`available=false`、`sessions=[]`、note 非空 |
| 6 | argv/env | `MockRunner.specs()` 里 `who` 的 args 为 `["-u","--ips"]`（或回退时的 `["-u"]`），env 含 `LC_ALL=C`；没有 `sh -c` |
| 7 | 畸形行 | 缺日期/时间、空行、乱码行被跳过，不 panic |
| 8 | 截断 | 超长 user/tty/host 被截到上限；控制字符被剔除 |
| 9 | 空输出 | `available=true`、`sessions=[]`（与失败区分） |

用现成夹具：`state(name)`、`login`/cookie 方式照抄 `status` 的测试、`MockRunner::stub_args`/`stub`、`specs()`。

## 6. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter ssh
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server
```

报告：handler 与 `parse_who` 最终代码、路由新增行、新增测试名与 `--filter ssh` 计数（改前→改后）、命令尾部、任何偏离。

## 7. 硬约束

- 只改 `routes_ssh.rs` 与 `lib.rs` 一行路由；不碰 playbook / 前端 / docs / scripts。
- 只读：不写文件、不写审计、不建 run、不改 host 配置；不新增依赖。
- 外部命令一律 argv + env，禁止 shell 字符串。
- 失败降级为 `available=false`，不要 500。
- 不部署；不碰 FRF 其它项目。
