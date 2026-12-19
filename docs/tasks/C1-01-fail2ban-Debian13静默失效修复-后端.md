# C1-01：fail2ban SSH 防爆破在 Debian 13 / OpenSSH 10 上静默失效的修复（后端）

> **2026-12-04 21:1x 修订（R1）**：编码期间在 FRF 上用临时配置副本做 `fail2ban-client -t/-d` 只读 dump，
> **推翻了本文 §1.2 的根因描述**，并发现两个会让修复失效的问题。修订内容见 §2.5，以 §2.5 为准。
> 状态：已派发后端子代理（第一版 9 个新测试、603 绿）；R1 修订已交付（43 个 f2b 测试、608 绿）。
> **审查发现两处缺陷，已派补丁（R2）**：`parse_get_value` 没剥掉 `fail2ban-client get` 的
> beautifier 装饰头（真实输出是 `Current match filter:\n<expr>` 与
> `Current monitored log file(s):\n|- <path>`，且「无文件」哨兵是 `No file is currently monitored`，
> 不在现有哨兵集合里）；`evaluate_health` 在两次 `get` 都失败时把「读不到」判成「没有日志来源」
> → 误报不健康。R2 要求见 §2.6。
> 快照：`dist/snapshots/zaobot-20261204-200604-cycle1-pre.tar.gz`（派发前已建）。
> 依据：见文末「证据」。**未部署生产**；本任务只改代码与测试，不碰生产（139.159.162.131）。

## 0. 一句话

ZaoBot 生成的 SSH 防爆破 jail 在 Debian 13 + OpenSSH 10 上读不到任何认证失败日志，
界面却显示「已启用」——用户以为有防爆破，实际一条都没封。修好它，并让状态接口**如实**
报告 jail 实际在读什么、匹配到多少。

## 1. 缺陷（已实证，不是推测）

### 1.1 根因一：日志源选错

`crates/playbook/src/f2b.rs:747-773` 的 `sshd_jail_text`：

```rust
let backend = if auth_log.is_file() { "auto" } else { "systemd" };
```

- **Debian 13 默认不装 rsyslog，没有 `/var/log/auth.log`**。此时写 `backend = systemd`。
  但 `systemd` 后端必须靠 `journalmatch` 选日志，而 ZaoBot 生成的 jail **没有写 `journalmatch`**，
  于是落到 fail2ban 的 filter 默认值。
- 反过来，机器上**有** `/var/log/auth.log` 时写 `backend = auto` + 无 `logpath`，
  `auto` 会选文件后端但没有文件可读 → jail 同样读不到东西。

两种情况都静默失效。`apply()` 的成功判据只有「reload 后 `status <jail>` 能返回」
（`f2b.rs:499-514`），**不检查 jail 是否真的在读日志**，所以失败被当成成功。

### 1.2 根因二（**已被 R1 实测推翻，保留原文以记录判断过程**）

> **R1 更正**：这一节的结论**不成立**。Debian 13 官方包的 `filter.d/sshd.conf` 自带
> `journalmatch = _SYSTEMD_UNIT=ssh.service + _COMM=sshd + _COMM=sshd-session`（已含 `sshd-session`），
> `_daemon = sshd(?:-session)?`。jail 段不写 `journalmatch` 时**继承**这个正确的值（dump 实测）。
> 早先的 `Lines: 0` 是用 `-m` 人为传入的 match 串测出来的，不代表 ZaoBot 的真实配置。
> 真正的根因见 §2.5 的 F1（**jail 根本没有日志来源**）。
> 1Panel [#14466](https://github.com/1Panel-dev/1Panel/issues/14466) 的成因是 Debian 的
> `jail.d/defaults-debian.conf` 用 `[sshd]` 段的 `journalmatch` **覆盖**了过滤器里正确的值——
> 它只对名为 `sshd` 的 jail 生效，ZaoBot 的 jail 叫 `zaobot-sshd`，**不受影响**。

原文（已作废）：


OpenSSH 9.8 起把每连接进程拆成 `sshd-session`，认证日志的 `_COMM` 变成 `sshd-session`；
Debian 的单元名是 `ssh.service`（`sshd.service` 只是 alias，journal 里记的是前者）。
上游 `filter.d/sshd.conf` 的 `journalmatch` 若只写 `_SYSTEMD_UNIT=sshd.service + _COMM=sshd`
就几乎选不中任何行。

**FRF 实测（Debian 13.7 / OpenSSH 10.0p2 / fail2ban 1.1.1.dev1）**：

| journalmatch | 选中行数 |
|---|---|
| `_SYSTEMD_UNIT=sshd.service + _COMM=sshd` | **0** |
| `_COMM=sshd` | 26（14 天） |
| `_COMM=sshd-session` | 99,056（14 天） |

`journalctl _SYSTEMD_UNIT=sshd.service` 直接返回 `-- No entries --`。

同机 `fail2ban-regex systemd-journal <sshd.conf> -m ...` 同口径对照：
`_SYSTEMD_UNIT=sshd.service + _COMM=sshd` → `Lines: 0`；加上 `+ _COMM=sshd-session` → `Lines: 7247`。

### 1.3 根因三：UI 文案声称有 `ignoreip`，实际没有

`web-next/src/lib/waf.ts:52` 写着「fail2ban 的 ignoreip 覆盖私网网段：私网 IP 永不自动封禁」。
`waf_jail_text` / `sshd_jail_text`（`f2b.rs:749-788`）**都没有 `ignoreip`**。
后果：管理员从内网/跳板机连 SSH，输错几次密码会被自己的面板封掉。

### 1.4 上游对照（GitHub）

| 仓库 | Issue / PR | 内容 |
|---|---|---|
| 1Panel-dev/1Panel | [#14466](https://github.com/1Panel-dev/1Panel/issues/14466)（open） | Debian 13 + OpenSSH 10 下 fail2ban 只匹配 3.8% 的 SSH 失败；`journalmatch` 缺 `sshd-session`；`banaction` 只看 service active 不看实际生效 |
| 1Panel-dev/1Panel | [#14467](https://github.com/1Panel-dev/1Panel/issues/14467)（open） | 用 `strings.HasPrefix` 改 jail 配置，把 `bantime.increment` 等同前缀键一起覆盖成重复行 |
| fail2ban/fail2ban | [#3785](https://github.com/fail2ban/fail2ban/issues/3785) / [PR #3782](https://github.com/fail2ban/fail2ban/pull/3782) | sshd filter 因 `sshd-session` 不再匹配；修 `_daemon = sshd(?:-session)?` 与 `journalmatch` |
| fail2ban/fail2ban | [#4028](https://github.com/fail2ban/fail2ban/issues/4028) | 1.1.0 升级后 sshd jail 停止记录命中 |
| fail2ban/fail2ban | [#4250](https://github.com/fail2ban/fail2ban/issues/4250)（open） | sshd jail 跑 1–2 天后不再封禁 |

ZaoBot 与 1Panel 的 #14466 是**同一类缺陷**（都托管 fail2ban、都不校验实际生效），
但 ZaoBot 的实现更弱：连 `journalmatch` 都没写。

## 2. 设计决策

### 2.1 确定性梯度归属

| 能力 | 档位 | 落点 |
|---|---|---|
| 读 jail 实际日志源 / 匹配统计 | **只读** | `f2b.rs` 的 `status()`，经现有 `GET /api/fail2ban` 暴露 |
| 生成并应用修正后的 jail | **确定档**（人写模板，参数化） | 现有 `f2b_apply` 动作 + `fail2ban_enable` 剧本，**不新增动作、不新增剧本、不新增写端点** |

不新增任何写能力，不触碰 `ACTION_REAUTH`（`f2b_apply` 已在清单内，`actions.rs:270`）。

### 2.2 jail 生成规则（`sshd_jail_text` 重写）

**一律使用 journal 后端，不再依赖 `/var/log/auth.log` 是否存在。** 理由：Debian 12+/Ubuntu 22.04+/RHEL 9
的 sshd 都由 systemd 管理，journal 是唯一稳定存在的日志源；`auth.log` 在这些系统上可有可无。

```ini
# 由 ZaoBot 生成，手工修改会在下一次应用时被覆盖
# 只管理这一个 jail；其他 jail 与 fail2ban.conf 不属于面板
[zaobot-sshd]
enabled = true
filter = sshd
port = <ssh 生效端口>
backend = systemd
journalmatch = _SYSTEMD_UNIT=ssh.service + _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session
maxretry = <n>
findtime = <Nm>
bantime = <Nm>
ignoreip = 127.0.0.1/8 ::1 <RFC1918 与 IPv6 ULA>
```

逐条要求：

1. **`journalmatch` 必须同时覆盖两种单元名与两种进程名**（`+` 在 fail2ban 里是 OR）。
   多写不会漏匹配，少写会静默失效——这是本任务的核心。
2. **`ignoreip` 必须包含**：`127.0.0.1/8`、`::1`、`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`、`fc00::/7`。
   - 与 `web-next/src/lib/waf.ts:52` 的既有文案对齐，让文案变成真的。
   - **私网整段放行是刻意的**：单机运维场景下管理员从内网连入，误封自己的代价远大于放过内网爆破。
   - **不得**把 `ignoreip` 写进 `[DEFAULT]`，只写进 `[zaobot-sshd]` 与 `[zaobot-waf]`——面板只管自己的 jail。
3. **`waf_jail_text` 同步加 `ignoreip`**（同一常量），其余不动（`logpath` + `backend = auto` 对文件日志是正确的）。
4. **不写 `banaction` / `action`**：沿用宿主 fail2ban 的默认（Debian 13 是 nftables）。
   理由见 §2.4。
5. **不写 `mode = aggressive`**：normal 模式已覆盖 `Failed password` / `Invalid user`；
   aggressive 会把「连接后立即断开」也算失败，误封风险上升。
6. 生成文本里**不得**出现 `logpath`（journal 后端与 logpath 互斥）。

### 2.3 状态接口如实报告（只读扩展）

`GET /api/fail2ban` 的每个 jail 增加字段（**新增，不改已有字段语义**）：

```jsonc
"jails": {
  "sshd": {
    "enabled": true, "file": "...", "filter": "sshd", "backend": "systemd",
    "port": "22", "logpath": null, "maxretry": 5, "findtime": "10m", "bantime": "120m",
    // —— 新增 ——
    "journalmatch": "_SYSTEMD_UNIT=ssh.service + ...",   // 本地文件里的值
    "ignoreip": "127.0.0.1/8 ::1 10.0.0.0/8 ...",
    "effective_journalmatch": "…",   // 运行时实际值（见下）
    "effective_logpath": null,       // 运行时实际值
    "total_failed": 0,               // jail 累计匹配到的失败数
    "currently_banned": 0,
    "healthy": true,                 // 见下
    "health_detail": ""              // 不健康时的一句中文原因
  }
}
```

取值方式（**全部只读 argv**）：

| 字段 | 来源 |
|---|---|
| `effective_journalmatch` | `fail2ban-client get <jail> journalmatch` |
| `effective_logpath` | `fail2ban-client get <jail> logpath` |
| `total_failed` / `currently_banned` | `fail2ban-client status <jail>` 输出里的 `Total failed:` / `Currently banned:`（`parse_banned` 旁边加解析） |
| `healthy` | 见下 |

`healthy` 判定（**这是让「静默失效」变成「看得见」的关键**）：

- jail 文件不存在或 `enabled != true` → `healthy = null`（未启用，不算不健康）
- `backend == "systemd"` 且 `effective_journalmatch` **不含** `sshd-session` → `healthy = false`，
  `health_detail = "jail 读不到 OpenSSH 9.8+ 的认证日志（journalmatch 缺 sshd-session），防爆破实际未生效"`
- `backend == "systemd"` 且 `effective_journalmatch` 选中 0 行且 `total_failed == 0` 且 jail 启动超过 10 分钟
  → `healthy = false`，`health_detail = "jail 已启动但没有匹配到任何认证失败，请确认 SSH 有失败记录"`
  （拿不到 jail 启动时长就**不要**判这一条，只在能确定时判）
- 其余 → `healthy = true`

**任何 `fail2ban-client get` 失败都不得让整个状态接口 500**：字段退化为 `null`，`healthy` 退化为 `null`
（未知），`health_detail` 写明「无法读取」。这与 `routes_fail2ban.rs` 现有「降级不报错」的契约一致。

**向后兼容**：`installed` / `running` / `message` / `jails.{sshd,waf}` 已有字段 / `banned` 一个都不能删、语义不能改。
现有前端与冒烟（`scripts/smoke-agent.py:1631-1674`）必须零改动通过。

### 2.4 明确不做（本轮）

| 不做 | 理由 |
|---|---|
| 探测并改写 `banaction` | 1Panel #14466 的教训：只看 `systemctl is-active ufw` 会误判。正确做法是运行时探测，跨 ufw/firewalld/nftables 三种后端，属独立任务 |
| 面板自己实现封禁（不用 fail2ban） | ADR-019「拒绝的功能」：fail2ban / 入侵防御与系统重复 |
| 自动封禁高频攻击 IP | 用户红线：只生成待确认剧本，严禁自动封禁 |
| Docker `DOCKER-USER` 链治理 | Cycle 2 候选，见 `docs/tasks/C1-02-*.md`（尚未写） |
| fail2ban `mode = aggressive` | 误封风险 |
| 改 `ACTION_REAUTH` / 新增剧本 / 新增写端点 | 超出本缺陷修复范围 |
| 真实启用 FRF 上的 fail2ban 做验证 | FRF 是共享构建机，且跑着第三方面板自己的 fail2ban |

## 2.5 修订 R1：实测事实与修正要求（**以此节为准，覆盖 §1.2 与 §2.2/§2.3 中的冲突条目**）

方法：FRF 上 `cp -a /etc/fail2ban` 到临时目录，把 `logtarget/socket/pidfile/dbfile` 重定向到临时路径，
只跑 `fail2ban-client -t -c <副本>` 与 `-d -c <副本>`（不启动 daemon、不写 `/etc`），
对比「现有 ZaoBot jail」与「新 jail」各自会被 fail2ban 加载成什么。`/etc/fail2ban` 的 md5 前后一致。

| # | 场景 | `-t` | dump 关键行 | 结论 |
|---|---|---|---|---|
| H | 现有 jail，`backend=auto`（auth.log 存在），干净 Debian | rc=0 | `add zaobot-sshd auto`；**无 `addlogpath`、无 `addjournalmatch`** | **F1：jail 没有任何日志来源 → 静默失效。这是主因** |
| I | 现有 jail，`backend=systemd`（无 auth.log） | rc=0 | `addjournalmatch _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session` | 继承过滤器默认值，**能读到日志**（`+` 是 OR） |
| A/B | 现有 jail，宿主 `[DEFAULT] action = %(action_mwl)s`（宝塔/1Panel 类） | **rc=255** | `Bad value substitution: option 'action' ... interpolation key 'logpath'` | **F2：没有 `logpath` 的 jail 在目标用户机器上加载失败 → 启用必失败** |
| C | 新 jail（systemd + journalmatch + ignoreip，无 `action`） | **rc=255** | 同上 | 新 jail 若不加 `action` 行，同样加载失败 |
| D | 新 jail + `action = %(action_)s` | **rc=0** | `addaction ufw`（宿主 banaction 仍继承）；`addjournalmatch` 四项；`addignoreip` 六项 | **修法确定** |
| K | 同 D，干净 Debian | rc=0 | `addaction nftables` | 干净机走 nftables，符合预期 |
| P1 | jail 段 `ignoreip = 10.0.0.0/8`，宿主 `[DEFAULT] ignoreip = 127.0.0.1/8 203.0.113.5` | rc=0 | `addignoreip 10.0.0.0/8` **仅一项** | **F3：jail 段 `ignoreip` 替换而非叠加宿主值 → 静默丢掉管理员的忽略 IP** |
| P3/P4 | WAF jail，`logpath` 指向不存在的 `block.log`，宿主 `action_mwl` | **rc=255** | — | WAF jail 在 `block.log` 不存在时加载失败（既有行为，本轮不修） |

### F1 修正：真正的主因与健康判据

「jail 没有任何日志来源」必须能被状态接口检出：

- `backend = auto` 且 `effective_logpath` 为空 **且** `effective_journalmatch` 为空
  → `healthy = false`，`health_detail = "jail 没有配置任何日志来源，防爆破不会生效"`。
  这条对**已经存在的坏 jail** 也要成立（升级后立刻看得见）。
- 原「`effective_journalmatch` 缺 `sshd-session` → 不健康」保留（显式写错时仍要能发现）。

### F2 修正：jail 文本必须加 `action = %(action_)s`

sshd 与 WAF 两套 jail 都在 `backend` 之后加一行：

```ini
action = %(action_)s
```

- 作用：去掉 `action_mwl` 对 `logpath` 的插值依赖，使无 `logpath` 的 journal jail 能通过 `-t`。
- **不写 `banaction`**：`banaction` 仍继承宿主（ufw / nftables），面板不替用户选封禁后端。
- **不写 `action = %(action_mwl)s`**，也不写 `action_mw` / `action_xarf`。

### F3 修正：`ignoreip` 必须与宿主合并，不能固定写死

`ZAOBOT_IGNOREIP` 固定写进 jail 会**替换**宿主 `[DEFAULT]` 的 `ignoreip`（P1 实测），等于静默丢掉管理员配置的忽略 IP——
这是给管理员埋自锁。改为在生成 jail 文本时合并：

1. 按 fail2ban 自己的读取优先级读宿主配置：`<root>/etc/fail2ban/jail.conf` → `jail.local` → `jail.d/*.conf`（字典序），
   **只取 `[DEFAULT]` 段的 `ignoreip`**（沿用 `parse_key_values` 的读法，但必须区分段）。
2. 输出 = `ZAOBOT_IGNOREIP` 六项在前 + 宿主里尚未出现的项按原顺序追加，**去重**。
3. 读不到 / 没有 `ignoreip` → 退化为 `ZAOBOT_IGNOREIP` 本身，**不得因此让 apply 失败**。
4. 只允许**读** `jail.conf` / `jail.local` / `jail.d/*.conf`；写入仍然只限面板自己的三个文件。

### R1 追加测试

| # | 用例 | 断言 |
|---|---|---|
| R1-1 | sshd jail 文本 | 含 `action = %(action_)s`；不含 `banaction`；不含 `logpath` |
| R1-2 | WAF jail 文本 | 含 `action = %(action_)s`；仍含 `logpath = <data_dir>/waf/block.log` |
| R1-3 | 宿主 `jail.local` 有 `[DEFAULT] ignoreip = 203.0.113.5` | 生成的 `ignoreip` 含六项 **且** 含 `203.0.113.5`，顺序为六项在前，无重复 |
| R1-4 | 宿主值来自 `jail.d/10-x.conf` | 同上 |
| R1-5 | 宿主无 `ignoreip` | 输出恰为 `ZAOBOT_IGNOREIP` |
| R1-6 | 宿主 `jail.local` 读不到（不存在/权限拒绝） | apply 仍成功，输出为 `ZAOBOT_IGNOREIP` |
| R1-7 | 宿主文件不被改 | apply 后 `jail.conf`、`jail.local`、外来 `jail.d/01-other.local` 逐字节不变 |
| R1-8 | 无日志来源 | `backend=auto` + 两者皆空 → `healthy=false`，detail 含「没有配置任何日志来源」 |

### 已接受的子代理判断（不再要求改回）

- `healthy` 的 null 化按后端分域：`systemd` jail 看 `get journalmatch`，文件/auto jail 看 `get logpath`；
  不相关的 `get` 失败只让该字段为 `null`，不让 `healthy` 变 `null`。
- fail2ban 的哨兵串（`No journal match filter set` / `No file logging enabled`）按「读不到」处理为 `null`，
  不当作有效值。
- 「jail 启动超过 10 分钟且 `total_failed == 0`」这条判据**休眠**（`fail2ban-client` 不暴露 jail 启动时长）；
  F1 的新判据已覆盖真实缺陷。

### 2.6 修订 R2：审查发现的两处缺陷（**补丁任务，以此节为准**）

R1 交付后审查代码发现两处缺陷，均已在真实 fail2ban 1.1.1（Debian 13）上核实输出格式。

#### R2-1 `parse_get_value` 没剥掉 beautifier 的装饰头

`fail2ban-client get` **不返回裸值**。`client/beautifier.py` 会装饰响应（源码实测）：

| 命令 | 真实输出 |
|---|---|
| `get <jail> journalmatch`（有值） | `Current match filter:\n_SYSTEMD_UNIT=ssh.service + _COMM=sshd + _COMM=sshd-session`（每个析取一行） |
| `get <jail> journalmatch`（无值） | `No journal match filter set` |
| `get <jail> logpath`（有值） | `Current monitored log file(s):\n\|- /var/log/auth.log\n\`- /var/log/other.log` |
| `get <jail> logpath`（无值） | `No file is currently monitored` |

后果：`effective_journalmatch` 变成 `"Current match filter: _SYSTEMD_UNIT=…"`（污染 UI 展示）；
`No file is currently monitored` 不在现有哨兵集合里，**没有日志文件的 jail 被当成有**。

修法：剥掉 `Current match filter:` / `Current monitored log file(s):` 头行与 `|- ` / `` `- `` 列表标记；
`journalmatch` 用 `" + "` 连接各析取行，`logpath` 用 `", "` 连接各路径；
哨兵集合补 `No file is currently monitored`。函数保持纯函数、全定义域不 panic。

#### R2-2 `evaluate_health` 把「读不到」判成「没有日志来源」

现非 systemd 分支在 `effective_logpath` 与 `effective_journalmatch` **都**为 `None` 时返回 `Some(false)`。
但两者同为 `None` 有两种成因：client 明确回答「没有配置」（哨兵）与**两次 `get` 都失败**（旧版 fail2ban 没有
`get <jail> logpath`、或 client 抖动）。后者是数据缺失，不是缺陷证据；`backend == None`（jail 文件没有
`backend` 键或解析失败）也会落进这个分支。

修法：新增「运行时是否可读」标志（两次 `get` 中至少一次返回可用响应即 true，**含识别出的哨兵**）；
`runtime_readable == false` → 一律 `(None, "无法读取 fail2ban 运行时状态，无法确认防爆破是否生效")`，
**在任何分支之前**，绝不因读不到而返回 `Some(false)`。
`runtime_readable == true` 时其余判定不变（systemd 缺 `sshd-session` → 不健康；auto 两者皆空 → 不健康）。

### 2.7 R2 追加测试

| # | 用例 | 断言 |
|---|---|---|
| R2-1 | 真实装饰过的 journalmatch 输出 | 返回**恰好** `_SYSTEMD_UNIT=ssh.service + _COMM=sshd + _COMM=sshd-session` |
| R2-2 | 两行析取 | `A + B` |
| R2-3 | 真实装饰过的 logpath 两文件输出 | `/var/log/auth.log, /var/log/other.log` |
| R2-4 | 哨兵 | `No journal match filter set` / `No file is currently monitored` / `No file logging enabled` / 空 / 纯空白 / 只有 `|- ` 标记 → 全部 `None` |
| R2-5 | `runtime_readable == false` × backend 三态 × effective 两态 | 恒为 `(None, 非空 detail)`，**绝不** `Some(false)` |
| R2-6 | `runtime_readable == true` + `auto` + 两者皆空 | `Some(false)`，detail 含「没有配置任何日志来源」（真实缺陷必须仍可检出） |
| R2-7 | `runtime_readable == true` + `backend == None` + 两者皆空 | 不是 `Some(false)` |
| R2-8 | 端到端 `status()`，两次 `get` 都失败 | `healthy == None`（不是 `Some(false)`），detail 非空，`status()` 仍 `Ok` |
| R2-9 | 端到端 `status()`，logpath 返回装饰过的两文件 | `effective_logpath == Some("/var/log/auth.log, /var/log/other.log")`，`healthy == Some(true)` |

## 3. 可改文件（越界即打回）

```
crates/playbook/src/f2b.rs            # jail 生成 + 状态解析 + 单测
crates/server/src/routes_fail2ban.rs  # 仅当需要透传新字段时（序列化由 F2bStatus 决定，优先不改）
```

**不得修改**：`crates/playbook/src/actions.rs`、`crates/playbook/src/guard.rs`、
`crates/playbook/playbooks/*.yaml`、`crates/playbook/src/builtin.rs`、
`crates/server/src/routes_ssh.rs`、`crates/server/src/routes_waf.rs`、
`crates/discover/**`、`web-next/**`、`scripts/**`、`docs/**`、`Cargo.toml`、`Cargo.lock`。

若你确信必须改上述某个文件才能完成，**停下来在报告里说明原因**，不要自行修改。

## 4. 实现要点

1. **jail 文本是纯函数**：`sshd_jail_text` 的 `auth_log: &Path` 参数不再需要判断 backend，
   但**保留参数签名或改成无参都可以**——只要 `build_plan`（`f2b.rs:361-439`）与现有单测的调用点同步更新。
2. **`ignoreip` 用一个 `const ZAOBOT_IGNOREIP: &str`**，两套 jail 共用，避免两处漂移。
3. **原子写沿用现有 `atomic_write`**（`f2b.rs:873-889`，已 0600 + rename）。不引新依赖。
4. **`apply()` 的成功判据要收紧**：reload + jail 起来之后，再做一次 §2.3 的 `healthy` 检查；
   若 `healthy == false`，`apply` **仍然返回成功**（配置已写入，不该回滚），
   但 `F2bApplyReport` 增加 `health_detail: Option<String>`，由状态接口与前端展示。
   理由：健康与否取决于宿主 sshd 版本与 journal 内容，回滚 jail 文件解决不了「读不到日志」。
5. **命令全部 argv**：`fail2ban-client get <jail> journalmatch` / `get <jail> logpath` / `status <jail>`。
   不得出现 `sh -c`、不得拼接字符串进命令。`CommandRunner` 的 `program` 固定 `fail2ban-client`。
6. **只读路径不得有副作用**：`status()` 现在多调两条 `get`，确认它们不会被 `apply()` 的备份/回滚逻辑碰到。
7. **`get` 在旧版 fail2ban 上可能不存在**（0.10.x 没有 `get <jail> journalmatch`）。
   失败即退化 `null`，**不报错、不 panic**。可以参考 `client_test()`（`f2b.rs:597-622`）对「unknown option」的宽容处理。

## 5. 单元测试要求（写在 `f2b.rs` 的 `mod tests`）

沿用现有 `temp_root` / `cfg` / `ready` 夹具（`f2b.rs:928-983`）。至少覆盖：

| # | 用例 | 断言 |
|---|---|---|
| 1 | `sshd_jail_text` 输出 | 含 `backend = systemd`；含 `journalmatch` 且**同时**含 `ssh.service`、`sshd.service`、`sshd`、`sshd-session`；**不含** `logpath`；不含 `banaction`；不含 `mode` |
| 2 | `sshd_jail_text` 与 `/var/log/auth.log` 存在与否无关 | 临时根下建/不建 `var/log/auth.log`，生成文本**逐字节相同** |
| 3 | `ignoreip` | 两套 jail 都含 `127.0.0.1/8`、`::1`、`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`、`fc00::/7`；`[DEFAULT]` 段没有被写入 |
| 4 | 边界不回归 | 现有 `apply_writes_only_zaobot_owned_files`（`f2b.rs:1300-1336`）仍过：`jail.local` / `jail.conf` / 其他 jail 文件字节不变 |
| 5 | 失败恢复不回归 | 现有 `reload_failure_restores_the_original_file_and_reloads_again`（`f2b.rs:1529`）仍过 |
| 6 | 状态新增字段 | `status()` 返回 `journalmatch` / `ignoreip`（来自本地文件解析）、`effective_journalmatch` / `effective_logpath` / `total_failed` / `currently_banned`（来自 MockRunner 桩） |
| 7 | `healthy` 判定 | 桩 `get sshd journalmatch` 返回不含 `sshd-session` → `healthy == false` 且 `health_detail` 非空；含 `sshd-session` → `healthy == true` |
| 8 | `get` 不可用 | 桩让 `get` 返回失败 / unknown option → 对应字段 `null`，`healthy == null`，`status()` 仍 `Ok`，不 panic |
| 9 | 只读无副作用 | `status()` 之后 `runner.calls()` 里**没有** `reload` / `set` / `-t` |
| 10 | 解析健壮 | `status <jail>` 输出里 `Total failed:` / `Currently banned:` 缺失或格式异常 → 字段为 `0`，不 panic |

**不得**为了让测试通过而放宽断言、删测试或改现有测试的语义。

## 6. 验收标准

1. `python scripts/devbox.py test -p zaobot-playbook --filter f2b` 全绿，新增用例数 ≥ 8。
2. `python scripts/devbox.py test -p zaobot-playbook` 全绿（**不回归**同 crate 的 sshconf / actions / guard）。
3. `python scripts/devbox.py test -p zaobot-server --filter fail2ban` 全绿。
4. `python scripts/devbox.py fmt-check` 通过；`python scripts/devbox.py clippy` 对 `zaobot-playbook` 无新警告。
5. 不跑全量 `check`、不跑冒烟、不跑 `npm`（本任务不碰前端）——那是 C1-03 的事。
6. 报告里逐条列出：改了哪些文件、每个新测试的名字与断言要点、`f2b` 相关测试的前后数量、
   `fmt`/`clippy` 的真实输出尾部。

## 7. 硬性约束（违反即打回）

- 写能力仍然只能在 `crates/playbook`；本任务**不新增**任何写动作、写端点、剧本。
- 外部命令一律 argv，禁止 `sh -c` / 字符串拼接命令。
- 路径校验在 `canonicalize` 之后（若你新增任何文件写入，必须走 `atomic_write` 与既有备份/回滚）。
- 不触碰 `ACTION_REAUTH`、不新增 `danger` 剧本、不改确认门。
- 不在 Windows 本机跑 cargo / npm；构建测试只在 FRF（`python scripts/devbox.py ...`）。
- 不触碰 FRF 上 `/app/github` 下除 ZaoBot 外的任何项目；不在 FRF 真实启用/改写 fail2ban（它是共享机且跑着第三方 fail2ban）。
- **不部署生产**。

## 8. 证据

FRF 实测（2026-12-04，只读，未改 `/etc/fail2ban`，未动第三方 fail2ban）：

- OS `Debian GNU/Linux 13 (trixie) 13.7`，kernel `6.12.111+deb13-amd64`。
- `openssh-server 1:10.0p1-7+deb13u4`；`sshd -V` → `OpenSSH_10.0p2`；`/usr/lib/openssh/sshd-session` 存在。
- `ssh.service` enabled；`sshd.service` 是 alias。
- 14 天 journal：`_COMM=sshd-session` 99,056 条，`_COMM=sshd` 26 条；`_SYSTEMD_UNIT=sshd.service` **0 条**。
- 第三方 fail2ban `1.1.1.dev1` 的 `filter.d/sshd.conf`：`_daemon = sshd(?:-session)?`（**前缀能匹配**），
  `journalmatch = _SYSTEMD_UNIT=sshd.service + _COMM=sshd + _COMM=sshd-session`（Debian 已打补丁）；
  但该机 jail 走 `logpath=/var/log/auth.log` 文件后端，`get sshd journalmatch` → `No journal match filter set`。
- `fail2ban-regex systemd-journal /etc/fail2ban/filter.d/sshd.conf -m "_SYSTEMD_UNIT=sshd.service + _COMM=sshd"`
  → `Lines: 0 lines`；加 `+ _COMM=sshd-session` → `Lines: 7247 lines`。
- fail2ban 源码 `server/filtersystemd.py:313-345` `formatJournalEntry`：用 `SYSLOG_IDENTIFIER`（回退 `_COMM`）
  拼出 `<daemon>[<pid>]: <message>`，与 `common.conf` 的 `__daemon_combs_re` 前缀正则对应——
  证实「journalmatch 选不中 → 一条日志都读不到」。
- `/etc/fail2ban/jail.d/` 为空；无 `00-zaobot-*` 文件；FRF 上没有 ZaoBot 生成的 jail（未部署过 1.10.14 的 fail2ban 功能到这台机）。
- 未能确定：真实爆破流量的漏封比例（FRF 14 天内 0 次密码失败，只有 12 次 preauth 断开）。
  这不影响根因成立——`Lines: 0` 是同口径对照的直接证据。
