# S-03 fail2ban：SSH 防爆破与 WAF 自动封禁

> 上线冲刺（ADR-022 决策五）。参考实现：KunPanel `internal/secmgr/fail2ban.go`（MIT）。
> 先读：`docs/ADR-022-上线冲刺与安全中心.md` 决策五、S-02 任务书（SSH 端口与配置）、
> S-04 任务书（WAF 的 `block.log` 格式）、`crates/playbook/src/actions.rs`、
> `crates/server/src/routes_firewall.rs`（若 M18-04 已合入）或现有只读路由风格。

## 做到什么

面板能管理两套 fail2ban jail：

- `zaobot-sshd`：SSH 登录失败超阈值 → 封 IP（读 journald 或 auth.log）
- `zaobot-waf`：WAF 拦截日志里超阈值 → 封 IP（读 `<data_dir>/waf/block.log`）

查看状态、封禁列表、解封；启停与参数调整。**不自动安装 fail2ban**（M21 未实现），
未安装时接口返回 `installed:false` 与一条手动安装命令。

## 可改文件

```
crates/playbook/src/f2b.rs                新建：jail/filter 生成与解析（可测试根）
crates/playbook/src/actions.rs            f2b_status / f2b_apply / f2b_unban / f2b_ban
crates/playbook/src/lib.rs                pub mod f2b;
crates/playbook/playbooks/fail2ban_*.yaml 内置剧本
crates/playbook/src/builtin.rs            清单 +N
crates/server/src/routes_fail2ban.rs      新建：只读状态接口
crates/server/src/lib.rs                  路由
```

不许碰：`crates/server/web/**`（页面在 S-01）、`crates/discover`、`crates/tools`、`scripts/**`。
如果 M18-04 的防火墙动作尚未合入，不要在本任务实现防火墙。

## 一、文件边界（硬约束）

只写这些文件（测试根下同理）：

```
/etc/fail2ban/jail.d/00-zaobot-sshd.local      [zaobot-sshd] 段
/etc/fail2ban/jail.d/00-zaobot-waf.local       [zaobot-waf] 段
/etc/fail2ban/filter.d/zaobot-waf.conf         WAF 日志的 failregex
```

- 其余 jail、filter、fail2ban.conf 一概不碰
- 文件名固定 `00-zaobot-` 前缀；启停只操作我们自己这两个 jail
- 关闭 = 删除对应 jail 文件并 `fail2ban-client reload`（保留 fail2ban 本体与其他 jail）

## 二、生成内容

`zaobot-sshd`（backend 选择：`/var/log/auth.log` 存在 → `auto`，否则 `systemd`）：

```ini
[zaobot-sshd]
enabled = true
filter = sshd
port = <当前 SSH 端口，来自 sshconf>
backend = systemd
maxretry = 5
findtime = 10m
bantime = 120m
```

`zaobot-waf`（filter 读 `block.log`，格式由 S-04 固定；若 S-04 未合入，按任务书约定的格式写）：

```ini
[zaobot-waf]
enabled = true
filter = zaobot-waf
logpath = <data_dir>/waf/block.log
backend = auto
maxretry = 20
findtime = 5m
bantime = 60m
```

`filter.d/zaobot-waf.conf`（与 S-04a 的日志格式逐字对齐：`$time_iso8601\t$remote_addr\t…`）：

```ini
[Definition]
datepattern = ^%%Y-%%m-%%dT%%H:%%M:%%S
failregex = ^\S+\t<HOST>\t
ignoreregex =
```

（`block.log` 每行以 ISO 时间开头、IP 是第二个 tab 字段。测试里用一行真实样例锁定；
写成 `^<HOST> … [blocked]` 是错的——`<HOST>` 默认要求行首就是 IP。）

## 三、动作

| 动作 | 写? | 参数 | 说明 |
|---|---|---|---|
| `f2b_status` | 否 | `jail?`(sshd/waf) | installed/running、两套 jail 是否启用、参数、封禁 IP 列表 |
| `f2b_apply` | 是 | `jail`(sshd/waf), `enabled`(bool), `maxretry?`(1..100), `findtime?`(1..1440 分钟), `bantime?`(1..525600 分钟) | 写对应文件 → `fail2ban-client -t`（若支持）→ `reload`；失败恢复原文件 |
| `f2b_unban` | 是 | `jail`, `ip` | `fail2ban-client set <jail> unbanip <ip>` |
| `f2b_ban` | 是 | `jail`, `ip` | `fail2ban-client set <jail> banip <ip>`（WAF 拦截日志一键封禁用） |

- 先探测 `fail2ban-client` 是否存在；不存在时 `f2b_status` 返回 `installed:false`，
  写动作返回 Err「未安装 fail2ban：apt install fail2ban（或 dnf/yum/zypper）」
- `f2b_apply` 的 `enabled:false` 只删我们自己的 jail 文件，不 stop 整个服务
- 参数范围校验在动作层；预演输出将写入的文件内容与命令，不碰文件
- reload 后轮询 `fail2ban-client status <jail>`（最多 10 秒）确认 jail 起来；失败回滚文件并 reload

## 四、内置剧本

| id | danger | 参数 |
|---|---|---|
| `fail2ban_enable` | true | jail, maxretry, findtime, bantime |
| `fail2ban_disable` | true | jail |
| `fail2ban_unban` | false | jail, ip |
| `fail2ban_ban` | true | jail, ip |

单步。页面上的「一键封禁」调 `fail2ban_ban`；解封调 `fail2ban_unban`。

## 五、接口（只读）

```
GET /api/fail2ban → { installed, running, jails: { sshd: {...}|null, waf: {...}|null },
                      banned: { sshd: [ip...], waf: [ip...] } }
```

`AuthUser` + 短组；直接调用 `zaobot_playbook::f2b` 的只读函数。

## 六、测试（≥ 18）

| 组 | 用例 |
|---|---|
| 状态 | 未安装；已安装未运行；两套 jail 各自启用；封禁列表解析（`Banned IP list:`） |
| 生成 | sshd jail 的 backend 判定（有/无 auth.log）；waf jail 的 logpath 用 data_dir；filter 文本逐字 |
| 边界 | 只写 00-zaobot-* 文件；其他 jail 文件不读不写 |
| 参数 | 越界拒绝；enabled:false 删除文件；jail 名非法拒绝 |
| 命令 | apply/unban/ban 的 argv 逐字；reload 后用 status 轮询（MockRunner 序列） |
| 回滚 | reload 失败 → 恢复原文件并再 reload |
| 预演 | 不写文件、不执行 fail2ban-client |
| 剧本 | 四个剧本可加载、danger 正确 |
| 接口 | 形状；未安装文案 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
```

不要在 FRF 上真实安装或在生产 jail 上演练；单元测试用临时根 + MockRunner。
真实链路留给用户服务器。

## 硬约束

1. 只管理 `00-zaobot-sshd.local` / `00-zaobot-waf.local` / `filter.d/zaobot-waf.conf`
2. 不自动装包、不 stop 整个 fail2ban 服务
3. 所有命令 argv，无 shell
4. 写文件前备份、失败恢复
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- backend 的选择依据，以及 journald 下 fail2ban 需要哪些 Python 依赖（不装，只提示）
- `fail2ban-client -t` 是否存在于目标版本；不存在时你用什么替代校验
- WAF jail 的 failregex 与 S-04 的日志格式如何对齐（贴一行样例）
- 为什么关闭 jail 不 stop 服务
