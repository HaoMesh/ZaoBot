# Cycle 25 运维缺口调研：候选、证据与推荐

- 日期：2026-12-05
- 范围：只读调研；未改业务代码
- 方法：GitHub 公开 issue/PR 页面 + 官方文档；issue 编号与标题均来自实际页面，未使用记忆编号
- ZaoBot 基线：1.10.16 源码 + Cycle 21–24（列表 UI、防火墙回滚、日志中心、系统应用管理已完成）

## 0. 结论先行

| 排名 | 候选 | 收益 | 风险 | 工作量 | 建议 |
|---|---|---|---|---|---|
| 1 | 磁盘 SMART / 健康只读视图 | 高：单机自用最怕盘坏，当前只有容量没有健康 | 低：只读、固定 argv、无新执行面 | 1 Cycle | **主选** |
| 2 | Docker 发布端口接管 `DOCKER-USER` | 很高：直接补 `docs/安全中心.md` §7 明写的安全缺口 | 很高：规则顺序、Docker 重启、nft/iptables 双后端、可锁死 SSH | 1.5–2 Cycles | **备选；须先写 ADR，不建议硬塞 C25** |
| 3 | 定时备份计划 + 备份后校验 | 高：ZaoBot 已有备份/校验，但没有“到点自动做” | 中：调度失败模式多；但动作是类型化剧本，不是任意命令 | 1 Cycle | 下一轮优先候选 |
| 4 | 任意 cron 任务 CRUD | 中：用户确实需要定时任务 | 禁止级：等于新增任意命令执行面，违反 ADR-006 §8 | 大于 1 Cycle | **不建议做** |
| 5 | fail2ban ignoreip / 证书续期提醒 | 低：ZaoBot 已实现 | 低 | 小 | **不建议做（不是缺口）** |

**推荐组合：主选 SMART 只读健康；备选 DOCKER-USER 受控接管。** 若 C25 只能做一个，做 SMART；若用户明确要求“先补安全缺口”，则把 DOCKER-USER 单独立 ADR，C25 只做“只读诊断 + 诚实告警”，写规则留到 C26。

---

## 1. 主选：磁盘 SMART / 健康只读视图

### 1.1 现象与为什么日常必需

ZaoBot 现在有「磁盘与挂载」页，但只有容量、inode、挂载点与挂载操作；`crates/server/src/routes_disks.rs` 明确只做 `disk_usage` + `lsblk` 只读，没有 SMART。对单机 Debian 13 自用面板，磁盘故障是数据丢失和整机不可用的头号原因之一；用户需要看到：

- 盘是否 `PASSED / FAILED`；
- 温度、通电时间；
- 重分配扇区、待定扇区、不可纠正错误；
- NVMe 的 `percentage_used`、媒体错误；
- 不支持的设备（USB 桥、RAID 虚拟盘）要如实说“读不到”，而不是显示健康。

这不是“监控大屏”，而是磁盘页缺的一列/一个详情。

### 1.2 真实证据

| 证据 | 关键行为 |
|---|---|
| [beszel #373 Smartd support (S.M.A.R.T. / SMART)](https://github.com/henrygd/beszel/issues/373)（closed，2025-11-01） | 社区明确要求 SMART/温度；最终用 `smartctl -aj`（smartmontools），不是 smartd 日志；0.15.0 落地。讨论里提到 Docker 需逐个暴露设备、`privileged` 权限过大、Synology、NVMe、`smartctl` 非零退出码但仍返回有效 JSON 等坑。 |
| [beszel #1345 S.M.A.R.T isnt working after upgrade to 0.15.1](https://github.com/henrygd/beszel/issues/1345)（closed，2025-10-29） | 0.15.1 把 `smartctl --scan` 报成 SCSI 的 ATA 盘当权威类型，导致 ZFS/Btrfs/Proxmox 上 SMART 全部消失；0.15.2 改为对 `scsi`/`ata` 不指定 `-d` 并改进探测。说明“设备类型选择”是主要 bug 源，必须用真实固件夹具测试。 |
| [beszel #1545 smartctl ignores megaraid](https://github.com/henrygd/beszel/issues/1545)（closed，2026-03-18） | RAID 虚拟盘 `/dev/sda` 报 `SMART support is: Unavailable`；物理盘要 `smartctl -a -d megaraid,8 /dev/bus/0`，还要 `SYS_RAWIO`/`SYS_ADMIN` 与 ioctl 设备。ZaoBot 应如实显示“RAID 后不可见”，不要承诺覆盖。 |
| [1Panel #3122 希望增加对硬盘健康的检测](https://github.com/1Panel-dev/1Panel/issues/3122)（closed as not planned，2025-11-20） | 用户 2023 年提出，后续补充希望 SMART + 低健康告警；1Panel 最终未实现。说明这是竞品空白，不是“做了也没人用”。 |
| Debian 13 `smartmontools` | [packages.debian.org/trixie/smartmontools](https://packages.debian.org/trixie/smartmontools)：7.4-3，section utils；页面未声明属于 base/standard 默认安装。ZaoBot 必须把“没装 smartctl”当成正常状态处理，不能假设存在。 |

### 1.3 其他面板怎么做

- **Beszel**：agent 读 `smartctl -aj`，系统详情页出 SMART 表；支持 `SMART_DEVICES` 覆盖、SCSI/SNTASMedia、MegaRAID ioctl；踩过设备类型与 NVMe 的坑。
- **1Panel**：有磁盘容量/挂载，未做 SMART（#3122 not planned）。
- **Cockpit**：存储页依赖 udisks2/smartctl，SMART 是存储设备详情的一部分；Cockpit 也把 cron 需求转成了 systemd Timers（见 §3），说明“系统能力优先”而不是自造调度器。

### 1.4 ZaoBot 落地风险与硬线

- **只读**：`GET /api/disks/health`，无写端点；不运行 `smartctl -t`（自检会写盘）、不改盘、不装包。
- **固定 argv**：`smartctl -aj <device>`；设备路径只能来自现有 `lsblk -J` 结果，必须是 `/dev/...` 且 canonicalize 后仍在 `/dev` 下；不接受用户手填路径、不接受 `-d` 用户输入。
- **不做任意命令**：不拼 shell；`CmdSpec` 固定 argv、超时 5–10 秒。
- **无外部运行时请求**：不访问网络、不调用外部 API；纯本机读取。
- **单管理员/审计**：读接口走登录鉴权即可；如后续加“立即刷新”也仍只读，不需要再认证。
- **诚实降级**：`smartctl` 不存在 → 200 + `available=false` + 安装提示（`apt install smartmontools`）；设备不支持 → 单设备 `note`；JSON 非零退出但可解析 → 保留数据并标注；超时/权限 → 该设备 `unknown`，不能把未知显示成健康。
- **隐私**：序列号可显示但不要进日志/审计；完整 SMART JSON 不回传前端，只回传归一化字段。

### 1.5 粗略任务拆分（1 Cycle）

1. **后端探测**（discover/tools）：新增只读 `disk_health` 探测；设备列表复用 `lsblk -J`，逐盘 `smartctl -aj`，5 秒超时；缓存 60 秒；过滤 loop/rom/swap。
2. **归一化**：ATA/NVMe 两套字段映射；`health`（passed/failed/unknown）、温度、通电小时、重分配/待定/不可纠正、NVMe `percentage_used`/媒体错误；保留原始关键字段但不透传全量 JSON。
3. **接口**：`GET /api/disks/health`（无参数、登录鉴权、只读）；错误形状与 `/api/disks` 一致；`available/notes/devices` 三块。
4. **测试**：夹具覆盖 ATA、NVMe、USB 桥、RAID 虚拟盘、`smartctl` 缺失、非零退出但有效 JSON、坏 JSON、超时；路由 401/405/404；确认无 shell。
5. **前端**：磁盘页加“健康”列/徽标 + 详情对话框；未安装时顶部 Alert 给安装命令；窄屏卡片不溢出；无写按钮。
6. **冒烟/文档**：真实 Debian 13 或 PATH 中放假 `smartctl` 冒烟；`使用手册` 磁盘节补边界（RAID/USB 读不到、需要 smartmontools）。

工作量判断：5–6 个任务，后端为主，前端是现有 Disks 页增量，**适合一个 Cycle**。

---

## 2. 备选：Docker 发布端口接管 `DOCKER-USER`

### 2.1 现象与为什么日常必需

ZaoBot 的防火墙页已经能检测“Docker 发布到 `0.0.0.0`/`[::]` 的端口”，也能只读探测 `DOCKER-USER` 链是否存在、几条规则（`crates/server/src/routes_firewall.rs`）。但 `docs/安全中心.md` §7 明写：**面板不接管 `DOCKER-USER` 链**，Docker 发布端口仍绕过 ufw/firewalld。对把数据库、面板、内部服务用 `-p` 发布到公网的 Docker 用户，这是“防火墙显示已启用，端口实际全网可达”的日常错觉。

### 2.2 真实证据

| 证据 | 关键行为 |
|---|---|
| [moby #4737 docker and ufw serious problems](https://github.com/moby/moby/issues/4737)（closed，2014 开） | UFW 默认 deny，`0.0.0.0:15672->15672/tcp` 仍被外部 nmap 扫到 open；维护者解释 UFW 只写 `filter` 表，Docker 走更早的 `nat` 表；2023 年维护者称这是十余年设计行为，直接改不可行。线程给出的可行做法是 `DOCKER-USER`（`/etc/ufw/after.rules` + `ufw reload`）、绑回环、`--iptables=false`（但可能破坏容器出网）。 |
| [moby #22054 Docker Network bypasses Firewall, no option to disable](https://github.com/moby/moby/issues/22054)（open，2016 开，239+ 评论） | 2016 年报告 UFW 只放行 SSH，容器 6379 仍被外部访问；维护者称 publish 就是“对外可达”，私有服务应不 publish。2025 年维护者提到 v28 增加 `raw-PREROUTING` 防护并改变 `filter-FORWARD` 行为；2026 年仍有用户报告 `DOCKER-USER` 同步方案。 |
| [moby #43974 iptables/netfilter DOCKER chain is evaluated before DOCKER-USER chain](https://github.com/moby/moby/issues/43974)（open） | 文档说 `DOCKER-USER` 先于 Docker 规则，但实际在 `live-restore` + 自定义网络 + 容器重启后，`FORWARD` 变成 `DOCKER-USER` 在 `DOCKER-ISOLATION-STAGE-1` 之后；`DOCKER-USER` 的 DROP 计数为 0，规则不生效。**这是 ZaoBot 接管前必须检测的顺序坑。** |
| [ufw-docker #31 Container restart requires new rules](https://github.com/chaifeng/ufw-docker/issues/31)（open，2020 开） | 容器重启/宿主机重启后 IP 变化，按旧 IP 写的规则失效；维护者建议 `ufw-docker reload`、`ufw-docker install-service`；但“运行中 IP 变化”仍不自动处理。 |
| [ufw-docker #22 Does not work after reboot ?](https://github.com/chaifeng/ufw-docker/issues/22)（open，2019 开） | 重启后 UFW 仍启用，但容器再次公网可达；根因是规则绑定容器“当前 IP”，不是容器身份；社区用 cron 每 2 分钟重跑或 `ufw-docker-automated` 按标签同步。 |
| [ufw-docker #41 containers are still accessible publicly](https://github.com/chaifeng/ufw-docker/issues/41)（open） | 用户按说明配置后容器仍公网可达；说明“加一条 DOCKER-USER 规则”不是一次配置就永久正确。 |
| [Docker 官方 Packet filtering and firewalls](https://docs.docker.com/engine/network/packet-filtering-firewalls/) | 官方明说 Docker 与 ufw “incompatible”：发布流量在 `nat` 表被路由，**早于** ufw 的 `INPUT`/`OUTPUT`；不要修改 Docker 自己创建的规则；关掉 Docker iptables “对多数用户不合适，且可能破坏容器网络”。 |
| [1Panel #13813 启用容器端口守卫（nftables）锁死 SSH](https://github.com/1Panel-dev/1Panel/issues/13813)（closed，2026-09） | 自定义 SSH 端口 54321 已在宿主防火墙放行，但容器端口守卫用静态白名单（默认 22/80/443）初始化 nftables，忽略宿主现有规则，catch-all drop 直接锁死 SSH。**这是 ZaoBot 接管 DOCKER-USER 最现实的失败样本。** |

### 2.3 其他面板怎么做

- **1Panel**：有“容器端口守卫”（nftables 后端）与宿主防火墙两套，曾因初始化不读宿主规则锁死 SSH；说明“接管”必须与现有防火墙状态对账。
- **ufw-docker**：不改 Docker 规则，只在 `DOCKER-USER` 里按容器/端口写规则；重启/换 IP 需要 `reload` 或 systemd service；社区还有按容器标签自动同步的 `ufw-docker-automated`。
- **Coolify/Dokploy**：主要是反代入口 + 容器网络，不把“宿主 ufw 管 Docker 端口”作为主路径；Dokploy 用 Traefik，Coolify 也有大量防火墙/端口暴露讨论。共同点是“默认不发布到 0.0.0.0”比“事后写 DOCKER-USER”更可靠。

### 2.4 ZaoBot 落地风险与硬线

- **写操作只能在 `crates/playbook`**：新增类型化动作（如 `docker_user_rule` / `docker_user_apply`），进 `ACTION_REAUTH`；不能用 `file_write` 直接写 `/etc/ufw/after.rules` 绕过动作校验。
- **argv/stdin、无 shell**：`iptables -w -C/-I/-D`、`nft` 固定 argv；规则参数（端口、协议、来源 CIDR）由动作层重判；禁止用户传任意 iptables 参数。
- **只碰面板自己的链**：建议 `ZAOBOT-DOCKER-USER` 子链，从 `DOCKER-USER` 幂等跳转；绝不改 Docker 的 `DOCKER`/`DOCKER-ISOLATION` 链；`DOCKER-USER` 不存在时先只读诊断，不盲目创建。
- **顺序检测**：每次应用前解析 `iptables -S FORWARD`，确认 `DOCKER-USER` 在 `DOCKER` 之前；命中 #43974 顺序异常时拒绝写入并告警，不能“写了但没生效”。
- **持久化/重启**：Docker 重启、宿主机重启、容器 IP 变化都会让规则失效；只能靠面板启动时 + 维护循环幂等对账（不使用外部常驻守护进程，符合“无外部运行时请求”）。对账失败要可见，不能静默。
- **防自锁**：面板端口/SSH 端口永不进入 Docker 规则目标；任何可能切断管理入口的变更复用 ADR-037 的 dead-man switch；规则应用后做只读自检（链存在、规则计数、顺序），失败回滚。
- **IPv6/双后端**：Docker 可能用 iptables-nft 或原生 nft；`ip6tables` 与 `iptables` 要分别处理；C25 若做，建议只做 IPv4 + 明确提示 IPv6 未覆盖。
- **单管理员/审计**：所有写操作走剧本，执行记录 + 审计；页面不新开直连写端点（沿用 `routes_firewall.rs` 的原则）。

### 2.5 粗略任务拆分（1.5–2 Cycles）

0. **ADR**：威胁模型、只碰 `ZAOBOT-DOCKER-USER`、顺序检测、失败回滚、IPv6 边界。
1. **只读诊断**：`FORWARD` 顺序、`DOCKER-USER` 存在/后端/规则数、Docker 版本、发布端口清单；顺序异常时页面红字“现有规则可能不生效”。
2. **类型化动作**：add/delete/list 面板链规则；`iptables -w`、`-C` 幂等；来源 CIDR 校验；端口仅允许“已检测到的发布端口”。
3. **持久化对账**：启动 + 维护循环（60 秒级）幂等重建；Docker 重启后自动恢复；对账失败写告警。
4. **防自锁**：面板/SSH 端口硬拒绝；dead-man switch；应用后自检。
5. **前端**：防火墙页“Docker 端口”区块，按端口展示“当前可达/已限制”；预览 + 确认 + 回滚倒计时；不提供任意 iptables 编辑。
6. **测试/冒烟**：fake iptables/nft 夹具（含 #43974 顺序、链缺失、重启、重复规则、IPv6）；一次性 VM 冒烟，验证 SSH/面板不断。
7. **文档**：安全中心 §2/§7 更新；明确“只覆盖 IPv4、只覆盖已发布端口、不替代云安全组”。

工作量判断：**不建议塞进一个 Cycle**。若 C25 必须动这块，只做第 1 步“只读诊断 + 诚实告警 + 绑回环建议”，写规则留 C26。

---

## 3. 定时任务：为什么“任意 cron CRUD”不建议做

### 3.1 现状

- `web-next/src/pages/timers/index.tsx` + `crates/server/src/routes_timers.rs`：systemd timers 与系统 cron **全部只读**；不创建/修改/删除/执行。
- `crates/server/src/scheduler.rs` + `routes_schedule.rs`：ZaoBot 自己有一套“剧本 + cron”调度器（重叠跳过、失败不重试、迟到 10 分钟窗口、本地时区），但侧栏「自动化」组已移除，当前没有面向用户的定时计划页面。
- ADR-006 §8 明确：**“任意命令动作。永远不会加。剧本能编排的只有枚举里的动作，加一个 `shell` 等于把前面所有设计一次性作废。”**

### 3.2 真实证据（说明“cron 很难”，不是“cron 很简单”）

| 证据 | 关键行为 |
|---|---|
| [1Panel #2747 系统时间变化导致计划任务执行时间不正确](https://github.com/1Panel-dev/1Panel/issues/2747)（closed） | 断电重启后系统时钟未同步，内部 `robfig/cron` 按错误时间算出“下次执行已过”，任务一启动就并行跑；1.8.0 加启动时 NTP 同步，但首次同步失败仍复现。 |
| [1Panel #5414 升级到 1.10.10-lts 后计划任务不会自动执行](https://github.com/1Panel-dev/1Panel/issues/5414)（closed） | 升级后任务看似启用、记录显示漏跑；重启服务/重存任务/手动跑一次可临时恢复；v1.10.11 修复。 |
| [1Panel #11030 使用计划任务时备份应用被跳过](https://github.com/1Panel-dev/1Panel/issues/11030)（closed） | UI 勾选了应用镜像备份，任务日志仍说“未勾选，跳过”；v2.0.14/v2.0.16 才修。 |
| [Coolify #4539 Scheduled tasks not executing on schedule all of a sudden](https://github.com/coollabsio/coolify/issues/4539)（closed） | 跑一两个月后停止；原因包括非法 cron 表达式（一个非法表达式可能阻塞全部任务）、Horizon 未运行、Redis 锁残留；清锁可恢复。 |
| [Coolify #8435 Scheduled tasks killed after 1 hour despite 10-hour timeout](https://github.com/coollabsio/coolify/issues/8435)（closed/reopened/closed） | 配置的超时没生效，`constants.php` 的 `command_timeout` 覆盖了任务超时；修了两次才关闭。 |
| [Cockpit #1297 Request: Crontab management](https://github.com/cockpit-project/cockpit/issues/1297)（closed） | 用户要 add/remove/设置时间；维护者最终用 **systemd Timers** 实现，而不是 crontab 编辑器。 |

### 3.3 判断

- 用户需要“定时任务”是真的；但**写 `/etc/cron.d` 或用户 crontab 承载任意命令**，等于给面板新增一个“未来某刻执行任意 shell”的持久化执行面，直接违反 ADR-006 §8 与 ZaoBot 的“动作枚举”安全模型。
- 若要做，正确方向是：**只允许调度已有类型化剧本**（备份、清理、证书续期等），复用 `scheduler.rs` 的错过窗口/重叠/时区策略；并且要把“漏跑/失败/系统时钟跳变”做成告警。这属于“定时备份计划”候选，不是 cron 编辑器。
- 因此：**不建议在 C25 做任意 cron CRUD**；也不建议为了 cron 去引入 `cron` 守护进程或外部运行时。

---

## 4. 其他已排查、判定“不是缺口”的方向

### 4.1 证书续期 / 到期提醒

- `crates/server/src/cert_renewal.rs`：每小时维护循环，30 天内到期、面板签发、`/etc/letsencrypt/live/` 下的证书自动 `certbot renew` + `nginx -t` + reload；成功 7 天节流、失败 6 小时重试。
- `crates/server/src/alerting.rs`：`cert_days_left` 规则，证书库可用证书的最小剩余天数，过期值为负；空证书库不伪造 0。
- 结论：**已覆盖**，C25 不需要重复做。

### 4.2 fail2ban 与 Docker / 私网 ignoreip

- `crates/playbook/src/f2b.rs`：`effective_ignoreip()` 把面板固定私网网段与宿主 `/etc/fail2ban/jail.local` 的 `[DEFAULT] ignoreip` 合并；面板只写自己的 `jail.d/00-zaobot-*.local`。
- [fail2ban #2292](https://github.com/fail2ban/fail2ban/issues/2292)（closed）：host 网络模式下 fail2ban 写了 iptables 条目但连接未被阻断；说明“Docker + fail2ban”本身有边界，ZaoBot 不应承诺“一封就断”。
- 结论：ZaoBot 已有私网 ignoreip 与封禁边界说明；**不建议**在 C25 扩成 Docker 日志 jail 或改宿主 jail，收益低、误封风险高。

### 4.3 备份完整性与恢复校验

- `crates/backup/src/backup.rs` + `routes_backup.rs`：面板整体备份有 MANIFEST、`VACUUM INTO`、加密、`verify`（解密/解包/schema/`quick_check`/`master.key` 0600）；站点/数据库备份有 restore 与保留 10 份。
- 真正的缺口是“**到点自动备份 + 备份后校验 + 失败告警**”，不是“没有校验”。
- 证据：[Coolify #2389 Backup Manager in the UI](https://github.com/coollabsio/coolify/issues/2389)（open，2024-06 开，2026-11 仍 open）列出定时/手动备份、恢复、保留、加密、远端存储等完整需求；[1Panel #11030](https://github.com/1Panel-dev/1Panel/issues/11030) 说明计划备份也会静默跳过。
- 结论：这是第 3 候选；若 C25 不做 SMART，可考虑“定时备份计划（只调度类型化 `site_backup`/`db_dump`/`zaobot backup`）+ 备份后 verify + 失败告警”。但需要新的调度 UI 与漏跑告警，工作量不小。

---

## 5. 明确不建议做的方向

1. **任意命令 cron / 用户 crontab CRUD**：违反 ADR-006 §8；新增持久化任意 shell 执行面；1Panel/Coolify 的调度故障说明维护成本高。若要做，只做“类型化剧本的定时计划”。
2. **自动安装 `smartmontools` 或做 OS 包升级**：与 ADR-021“受限包安装/不自动安装”冲突；C25 只做“已安装则读，未安装给命令”。
3. **ZaoBot 自己起常驻 Docker 事件监听器/外部守护进程**：违反“无外部运行时请求”的硬线；用维护循环幂等对账。
4. **接管 Docker 全部 iptables 链或建议 `--iptables=false`**：官方文档明确会破坏容器网络；只碰 `ZAOBOT-DOCKER-USER` 子链。
5. **原生 nftables 全量管理 / firewalld 与 ufw 双写**：现有 ADR-019 只管理“正在运行的那个”，扩成双后端是另一个量级。
6. **fail2ban ignoreip UI / 证书续期提醒**：已实现，重复做没有收益。

---

## 6. 建议的 Cycle 25 任务书骨架（若选 SMART）

| 编号 | 任务 | 产出 | 门禁 |
|---|---|---|---|
| C25-01 | 只读 `disk_health` 探测 | `smartctl -aj` 固定 argv、lsblk 设备交集、60s 缓存、降级 note | 单测夹具 ATA/NVMe/USB/RAID/缺失/坏 JSON/超时 |
| C25-02 | `GET /api/disks/health` | 归一化字段、鉴权、无参数、错误形状 | 路由测试 401/405/404；无 shell 断言 |
| C25-03 | 磁盘页健康列 + 详情 | 健康徽标、温度/通电/坏扇区、未安装 Alert | 前端测试 + 390/1440 截图 |
| C25-04 | 冒烟与文档 | 真实 Debian 13 或假 `smartctl`；使用手册磁盘节 | 冒烟断言 PASS；文档边界（RAID/USB 读不到） |

**验收口径**：没有 `smartctl` 时页面明确说“未安装，无法读取健康”，不显示“健康”；有盘但读不到时逐盘说明原因；任何情况下不写盘、不装包、不执行自检。

---

## 7. 证据可信度说明

- 所有 issue 标题、编号、状态与关键行为均来自 2026-12-05 抓取的 GitHub 公开页面；未使用未核实的记忆编号。
- GitHub 页面上的部分评论日期为 2025/2026，属于公开仓库真实活动；引用时保留“页面可见”的限定。
- Debian 包页面只确认版本/section，未确认“默认安装”；因此本文按“可能未安装”设计。
- ZaoBot 代码行号会随 Cycle 变化，本文只引用文件路径与模块职责，不把行号作为契约。
