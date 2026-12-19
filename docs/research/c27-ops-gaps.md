# Cycle 27 运维缺口调研：候选、证据与推荐

- 日期：2026-12-06
- 范围：只读调研；未改业务代码
- 方法：ZaoBot 源码/文档 + GitHub issue/官方文档；编号与标题来自实际页面
- ZaoBot 基线：1.10.16 源码 + Cycle 21–26（SMART 只读、DOCKER-USER 顺序诊断、SSH 封禁、文件权限审计、列表 UI）

## 0. 结论先行

| 排名 | 候选 | 收益 | 风险 | 工作量 | 建议 |
|---|---|---|---|---|---|
| 1 | 定时备份计划（只调度类型化剧本）+ 备份后校验 + 漏跑/失败告警 + 管理 UI | 很高：ZaoBot 已有备份/校验/调度器，但调度器 1.8.1 起未 spawn、UI 已移除，等于“每天要人点备份” | 中：调度故障模式多；但动作是枚举剧本，不是任意命令 | 1 Cycle（偏满） | **主选** |
| 2 | SMART 健康接入告警（C25 只读 API 之上） | 高：盘坏是单机数据丢失头号原因；Beszel 已默认做 | 低–中：扫描成本、休眠盘唤醒、温度阈值因盘而异 | 0.5–1 Cycle | **备选** |
| 3 | 站点/数据库备份的完整性校验与保留策略 UI | 中–高：当前站点 tar、DB dump 均无校验；面板整机备份已有 verify | 低：只读校验 + 已有限制 | 0.5 Cycle | 可并入主选，或下一轮 |
| 4 | 待安装系统更新 / 需重启提示（只读） | 中：Debian 日常运维常见 | 中：包管理器执行面、误报 | 0.5–1 Cycle | 观察，不建议本轮 |
| 5 | 远端/异地备份目标（S3/SFTP） | 高（3-2-1） | 高：凭证、外部传输、新执行面 | >1 Cycle | **本轮不做** |

**推荐：主选“定时备份计划 + 校验 + 告警”，备选 SMART 告警。** 若只做一件事：先恢复 scheduler 的“到点自动跑类型化备份”并让失败可见；SMART 告警可留到下一轮。

---

## 1. 主选：定时备份计划（类型化剧本）+ 备份后校验 + 失败/漏跑告警

### 1.1 现象与为什么日常必需

ZaoBot 的备份能力已经存在，但全部是**手动触发**：

- 站点备份：`POST /api/sites/{domain}/backups` → `site_backup` 剧本；页面在站点详情里手动点。
- 数据库备份：`db_dump` / `db_restore` 剧本 + 数据库页手动导出/恢复；每库保留 10 份（`DB_BACKUP_KEEP`）。
- 面板整机备份：CLI `zaobot backup` / 设置页创建、verify、下载、删除；无自动清理。
- 调度器：`crates/server/src/scheduler.rs` 已实现重叠跳过、失败不重试、迟到 10 分钟窗口、本地时区、乐观锁抢占；`routes_schedule.rs` 已有 CRUD/立即执行 API。但 `crates/cli/src/main.rs` 明确写着 **1.8.1 起不再 `scheduler::spawn`**，自动化页面已移除；`web-next` 只剩 `lib/schedules.ts`，没有页面使用。
- 结果：用户必须每天/每周手动点备份。对单机自用面板，“忘记备份”比“不会备份”更常见；而备份失败/漏跑目前没有告警规则（`alerting.rs` 只有 cpu/mem/disk/load/cert_days_left 与安全事件）。

因此缺口不是“没有备份功能”，而是**没有可信的到点自动备份，以及失败后没人知道**。

### 1.2 真实证据

| 证据 | 关键行为 |
|---|---|
| [Coolify #10623 Scheduled backups for coolify-db stopped working after v4.1.2](https://github.com/coollabsio/coolify/issues/10623)（closed completed，PR #11249） | 内置实例备份行 `id=0`，调度器 keyset 分页从 0 开始，`id > 0` 永远选不到 → **不派发、无执行记录、无日志、无通知，UI 仍显示 enabled**；用户数周后才发现。直接证明“调度器静默漏跑”是最危险的失败模式。 |
| [Coolify #3355 Upgrading coolify version causes scheduled database backups to fail](https://github.com/coollabsio/coolify/issues/3355)（closed completed） | 升级后 helper 镜像缺失 + 拉取限流，定时备份失败；手动跑一次后又恢复。说明调度链路依赖外部状态，失败必须可见。 |
| [Coolify #4539 Scheduled tasks not executing on schedule](https://github.com/coollabsio/coolify/issues/4539)（长线程） | 非法 cron、Horizon/Redis 锁、残留任务都可能导致全部计划停摆；维护者给的排查步骤是“看执行记录/队列/日志”。 |
| [Dokploy #452 Backup settings changes not applied](https://github.com/Dokploy/dokploy/issues/452)（closed completed，v0.8.1） | 改 cron、停用、删除数据库后旧计划仍继续跑，只有重启服务器才停；根因是更新时没有删除旧 schedule。**调度 CRUD 必须与执行器状态一致。** |
| [Dokploy #5835 Allow multiple backup destinations/schedules for the global system backup](https://github.com/Dokploy/dokploy/issues/5835)（open） | 当前全局备份只支持一个 S3 目的地 + 一个 cron；用户要 3-2-1 只能外挂 crontab/rclone。说明“一个计划”往往不够，但多计划是增强，不是首版必需。 |
| [1Panel #8705 V2 scheduled task failed to execute website backup](https://github.com/1Panel-dev/1Panel/issues/8705)（closed completed） | 计划任务报 `init sites config failed` 与 `cronjob alert push failed, err: record not found`；连告警推送本身也会因记录缺失失败。 |
| [1Panel #3290 计划任务备份所有数据库显示成功但没有备份文件](https://github.com/1Panel-dev/1Panel/issues/3290)（closed completed） | 任务显示成功但任务级无文件可下载；设计是“每个库单独一份”，但 UI 让人误判失败/成功。**“成功”必须能对应到可校验的产物。** |
| [1Panel #5414 升级后计划任务不自动执行](https://github.com/1Panel-dev/1Panel/issues/5414)（closed）与 [#11030 计划任务备份应用被跳过](https://github.com/1Panel-dev/1Panel/issues/11030)（closed） | 任务看似启用但漏跑；勾选项与执行日志不一致。C25 已引用，仍适用于“调度可见性”。 |
| [1Panel #10256 备份失败但通知一直重试](https://github.com/1Panel-dev/1Panel/issues/10256)（open，v2.0.10） | 备份失败后通知卡在发送中；1Panel 社区版计划任务通知还被指为 Pro 功能（[#614](https://github.com/1Panel-dev/1Panel/issues/614)）。**告警链路本身要可观测、可停。** |
| aaPanel 论坛：[WebDAV 自动备份 403 却标记成功](https://www.bt.cn/bbs/thread-155882-1-2.html)、[自动任务不工作](https://www.aapanel.com/forum/d/23690-automatic-task-is-doesnt-work/1)、[Backup Site ALL 因已删除站点失败](https://forum.aapanel.com/d/25323-backup-task-backup-site-all-fails-due-to-unknown/1) | 远端上传失败仍显示“成功”；Unicode/环境错误导致任务失败；配置里残留已删站点导致整批失败。 |
| [Komodo Schedules 文档](https://komo.do/docs/automate/schedules) / [Backup 文档](https://komo.do/docs/setup/backup) | 计划支持 `schedule_timezone`、`schedule_enabled`、**`schedule_alert` / `failure_alert`**；默认每日 01:00 备份 Core DB，保留 14 份。竞品把“失败告警”作为计划的一等字段。 |
| [Restic check 文档](https://manpages.ubuntu.com/manpages/resolute/man1/restic-check.1.html) / [Restic 0.16.4](https://restic.net/blog/2024-02-04/restic-0.16.4-released) | `restic check` 默认校仓库结构；`--read-data` 模拟恢复读全量；0.16.4 之前压缩 bug 会**静默损坏**仓库，之后才加写入前校验。说明“备份成功”不等于“可恢复”。 |
| [Borg check 文档](https://borgbackup.readthedocs.io/en/stable/usage/check.html) | `borg check` 校仓库/归档；`--verify-data` 做加密数据完整性验证；`--max-duration` 支持分批检查。 |
| [1Panel 网站备份文档](https://1panel.pro/docs/v2/user_manual/websites/website_backup/) | 只有备份/恢复/下载/导入，没有内建“校验/恢复演练”章节；第三方教程明确提醒“备份成功 ≠ 能恢复”。 |

### 1.3 其他面板怎么做

- **Komodo**：Procedure/Action 的计划是类型化对象，带时区、启用开关、成功/失败告警；默认自动备份自身数据库并保留 14 份。
- **Coolify/Dokploy**：数据库/实例备份有 cron、保留策略、S3 目的地；但都出现过“改计划不生效”“id=0 静默不派发”“helper 镜像失败”等调度 bug，说明实现不难、**可观测性难**。
- **1Panel/aaPanel**：计划任务覆盖网站/数据库/目录/快照，保留份数可配；常见问题是任务显示成功但无产物、失败通知不送达、远端凭证过期静默失败。
- **Restic/Borg**：把 `check` 作为独立动作，支持全量/抽样/分批；社区共识是需要定期校验 + 恢复演练。

### 1.4 ZaoBot 落地边界与硬线

- **只调度类型化剧本**：允许清单首版建议 `site_backup`、`db_dump`（可加 `backup_dir`、清理类只读/低危剧本）；**不新增 `shell`/内联命令/cron 编辑器**，遵守 ADR-006 §8。
- **不允许的计划**：`requires_reauth`、敏感参数、`db_restore`/`site_restore`/防火墙/服务重启等危险动作。创建、更新、立即执行、tick 四处都要拒绝（现有 `reject_reauth` / `reject_sensitive` 可复用）。
- **面板整机备份不纳入定时**：`zaobot backup` 需要备份口令；口令不能落库、不能进 argv。首版只做站点/数据库；整机备份仍手动 + 下载。
- **调度器重启**：恢复 `scheduler::spawn`，但必须先补齐“漏跑/失败”可见性；tick 仍是 30 秒、失败不重试、迟到 10 分钟跳过。启动时不要补跑历史。
- **备份后校验**：在剧本内或调度完成后做**只读**校验：
  - 站点：`tar -tzf` 可读、非空、包含预期站点配置；不接受用户传任意路径。
  - 数据库：文件非空；MySQL `.sql` 可读首尾/大小合理，PostgreSQL `.dump` 用固定 argv 的 `pg_restore --list` 校验（不连接数据库）；历史 `.sql.gz` 做 `gzip -t`。
  - 面板归档：复用现有 `inspect_backup`（解密/解包/schema/quick_check/master.key 0600）。
  - 校验失败 → run 标 failed，**不能只 warn**；不自动删除失败产物（保留现场）。
- **告警**：不新建外部通知器；复用 `alerting.rs` 的规则/事件表。新增“备份新鲜度/失败”规则（例如“最近 N 小时无成功备份”或“最近一次 backup 剧本失败”），由现有 60 秒评估循环读取 runs 表；告警发送失败不能影响备份本身。
- **保留策略**：站点 10、DB 10 已存在；面板整机备份目前无自动清理，首版可只显示“不会自动删除”，不引入新策略。若加清理，必须只删面板自己命名格式的普通文件，且不删最新成功份。
- **单管理员/审计**：计划的创建/修改/删除/立即执行都写审计；tick 产生的 run 用 `trigger=scheduler`，跳过写 `schedule_skipped`。
- **无外部运行时**：不引入 cron 守护进程、不调用 rclone、不访问远端；仅本机固定 argv。

### 1.5 粗略任务拆分（1 Cycle，偏满）

1. **后端-调度恢复**：`scheduler::spawn` 接回启动；只对允许清单剧本生效；创建/更新/tick 三重拒绝 reauth/敏感/危险剧本；保留现有三条策略与测试。
2. **后端-校验**：为 `site_backup`、`db_dump` 增加“产物存在 + 可读 + 非空 + 格式校验”的固定 argv 校验；失败 run 明确标 failed；覆盖损坏/截断/空文件/权限/超时。
3. **后端-告警/可见性**：新增备份新鲜度/失败规则（读 runs + 计划 last_status）；漏跑/跳过/失败都能在页面与告警事件中看到；不因告警发送失败阻断备份。
4. **前端-计划管理**：恢复「自动化/定时计划」页面（列表、创建、编辑、暂停、立即执行、最近状态、下次时间、跳过原因），复用 `lib/schedules.ts` 与 `useClientPage`；危险/敏感剧本不可选；390 卡片。
5. **前端-备份状态**：站点详情/数据库备份分段显示“最近自动备份时间/结果/校验”；失败给明确文案与重试入口（手动）。
6. **测试/冒烟/文档**：调度策略、拒绝路径、校验夹具、漏跑告警；假 runner 冒烟；使用手册 §11.5/§11.6 与站点/数据库备份节补“自动备份、校验、失败可见性”。

**验收口径**：到点自动产生一次 `trigger=scheduler` 的备份 run；产物通过校验；失败/校验失败/漏跑在计划页和告警里可见；没有任何任意命令入口；面板整机备份仍需口令。

---

## 2. 备选：SMART 健康告警（在 C25 只读之上）

### 2.1 现象与为什么日常必需

C25 已有 `GET /api/disks/health`：`lsblk` 枚举 + `smartctl -aj` 固定 argv、5 秒超时、最多 8 块、60 秒缓存、PASSED/FAILED/unknown 归一化。但它只是“用户打开磁盘页时看一眼”，不会主动告警。单机 Debian 最怕的是盘坏在无人值守的夜里；用户需要“从通过变失败”“温度过高”“待定扇区增长”时收到告警，而不是下次登录才发现。

### 2.2 真实证据

| 证据 | 关键行为 |
|---|---|
| [Beszel #1326 Send alert if SMART fails](https://github.com/henrygd/beszel/issues/1326)（closed completed，0.17.0） | 维护者把 SMART 采集改为后台约 20 分钟一次，持久化数据，并在设备**从 passing 变 failing** 时默认发通知，无需用户开启。说明“SMART 告警”是监控工具的标配，且实现方式是后台轮询而非 smartd 日志。 |
| [Beszel #373 Smartd support](https://github.com/henrygd/beszel/issues/373)（closed，0.15.0） | 使用 `smartctl -aj`；讨论 Docker 设备暴露、`privileged` 过大、NVMe、非零退出但有效 JSON 等坑。 |
| [Beszel #1345 SMART broken after 0.15.1](https://github.com/henrygd/beszel/issues/1345)（closed） | 把 `smartctl --scan` 的 SCSI 误判当权威类型，导致 ZFS/Btrfs/Proxmox 全部读不到；0.15.2 修正。设备类型探测是主要 bug 源。 |
| [Beszel #1545 smartctl ignores megaraid](https://github.com/henrygd/beszel/issues/1545)（closed） | RAID 虚拟盘读不到 SMART，需要 `-d megaraid,N` 与 ioctl 权限；ZaoBot 应如实显示“不可见”，不承诺覆盖。 |
| [1Panel #3122 希望增加硬盘健康检测](https://github.com/1Panel-dev/1Panel/issues/3122)（closed not planned） | 竞品空白；用户明确要 SMART + 低健康告警。 |

### 2.3 落地边界与硬线

- **只读**：复用 C25 探测；绝不 `smartctl -t`（自检写盘）、不装包、不改盘。
- **告警条件要诚实**：只对 `passed→failed`、`unknown→failed`、温度超过用户阈值、NVMe `percentage_used` 超阈值发；`unknown` 本身不告警（否则无 smartctl 的机器天天响）。
- **扫描成本/缓存**：`smartctl` 可能唤醒休眠盘；按 C25 的 60 秒缓存太频繁。告警评估建议 10–20 分钟一次，且仅在“磁盘页/维护循环已有缓存”时读；最多 8 块、串行、5 秒超时，避免阻塞。
- **温度阈值因盘而异**：HDD 与 NVMe 不同，默认值必须保守（如 HDD 55°C、NVMe 70°C）并可关闭；不要用单一硬编码。
- **无外部运行时**：不依赖 smartd、不读 smartd 日志、不发邮件；复用现有告警规则/事件。
- **数据模型**：优先在 alerting 内做专用缓存，不把每盘指标塞进固定列 metrics 表（避免 schema 迁移）；告警事件记录设备名（不含序列号）。

### 2.4 粗略任务拆分（0.5–1 Cycle）

1. 抽出 C25 的 health 探测为可复用、带 TTL 的函数；告警评估按 10–20 分钟调用，限制设备数与超时。
2. alerting 增加 `disk_health`（0/1/unknown）与 `disk_temp` 规则；只对状态迁移与阈值触发；事件去重/恢复。
3. 前端告警规则页增加磁盘健康/温度选项；磁盘页显示“已接入告警/未安装 smartctl 无法告警”。
4. 测试：ATA/NVMe/USB/RAID/缺工具/超时/状态迁移/温度边界；确认不写盘、不装包。

---

## 3. 第 3 候选：站点/数据库备份的校验与保留可见性

- 现状：站点备份 `site_backup` 产 tar.gz，保留 10 份；DB `db_dump` 保留 10 份；两者都**没有**“可读/完整”校验，也没有在 UI 显示“上次校验结果”。面板整机备份已有 `inspect_backup`（解密/解包/schema/quick_check）。
- 证据：Restic/Borg 把 `check` 作为独立动作；1Panel #5288 恢复显示成功但只导入镜像、日志却有 `Unexpected EOF`；1Panel #3290 成功但无产物；aaPanel 远端 403 仍标成功。
- 判断：适合作为主选的一部分（备份后校验），也可独立成 0.5 Cycle；若主选已经包含校验，不再单列。
- 边界：只读校验；`pg_restore --list` 不连库；`tar -tzf`/`gzip -t` 固定 argv；不自动修复/不自动恢复。

---

## 4. 其他缺口（观察项）

### 4.1 待安装系统更新 / 需重启提示（只读）

- ZaoBot 目前没有“有安全更新待安装 / 需要重启”的提示；Cockpit 用 PackageKit 提供 Updates 页（更新数、安全更新数、上次检查时间），并提示重启。
- 价值：单机 Debian 日常运维常见；只读读取 `/var/run/reboot-required`、`apt-get -s upgrade`（或 `apt list --upgradable`）即可，不自动升级。
- 风险：`apt-get -s` 仍是包管理器执行面；需要固定 argv、超时、缓存；不要把“可升级”误报成“有安全更新”（Debian 需要解析源/优先级）。
- 建议：本轮不做；若做，先做“需重启 + 可升级数量”的只读卡片，不提供升级按钮。

### 4.2 远端/异地备份目标（S3/SFTP/WebDAV）

- Coolify/Dokploy/1Panel 都支持远端目的地；ZaoBot 目前只落地本机 `<data_dir>-backups/`、`backups/sites`、`backups/db`。
- 这是真实的 3-2-1 缺口，但会引入凭证管理、外部网络传输、rclone/SFTP 运行时与新的失败面；违反“无外部运行时”硬线。**不建议本轮做**；若做需单独立 ADR。

### 4.3 任意 cron / 用户 crontab CRUD

- 仍不建议：ADR-006 §8 明确“任意命令动作永远不会加”；1Panel/Coolify 的调度故障也说明维护成本。只做类型化剧本计划。

---

## 5. 明确不建议做的方向

1. **任意命令 cron / crontab 编辑器 / 内联 shell**：新增持久化任意执行面，违反 ADR-006 §8。
2. **把 `zaobot backup`（整机、含 master.key）纳入定时**：口令必须可被无人值守读取，等于把备份口令落库/落盘，破坏现有“口令只在内存/终端”的设计。整机备份继续手动。
3. **自动恢复演练 / 自动 restore**：恢复会整体替换数据目录，必须停服；自动恢复风险远大于收益。只做离线只读校验 + 人工恢复。
4. **依赖外部 cron/systemd timer 承载面板计划**：计划状态会分裂到两处，且无法复用 ZaoBot 的重叠/迟到/审计策略；维护循环已足够。
5. **自动安装 smartmontools / 自动升级系统包**：与 ADR-021 受限包安装冲突；只提示命令。
6. **远端 S3/SFTP 备份目标**：本轮不做；需单独立 ADR（凭证、传输、失败可见性）。
7. **SMART 自检（`smartctl -t`）**：会写盘、可能影响在用盘；只读健康足矣。

---

## 6. 建议的 Cycle 27 任务书骨架（主选）

| 编号 | 任务 | 产出 | 门禁 |
|---|---|---|---|
| C27-01 | 恢复 scheduler + 允许清单 | `scheduler::spawn` 接回启动；只允许 `site_backup`/`db_dump`；拒绝 reauth/敏感/危险剧本 | 现有调度策略测试 + 拒绝路径；tick 不补跑历史 |
| C27-02 | 备份后校验 | 站点 tar、DB dump、gzip 的固定 argv 只读校验；失败 run=failed | 损坏/截断/空/超时夹具；无 shell |
| C27-03 | 漏跑/失败告警 | 备份新鲜度/最近失败规则；跳过原因可见；告警失败不阻断备份 | 规则单测；事件去重/恢复 |
| C27-04 | 计划管理 UI | 列表/创建/编辑/暂停/立即执行/状态；危险剧本不可选；390 卡片 | 前端测试 + 1440/390 截图 |
| C27-05 | 备份状态 UI | 站点/数据库显示最近自动备份与校验结果 | 前端测试 |
| C27-06 | 冒烟/文档 | 假 runner 到点触发 + 失败告警；手册 §11.5/§11.6 | 冒烟断言；无任意命令入口 |

**验收口径**：到点自动跑类型化备份并通过校验；失败/漏跑/校验失败在计划页与告警中可见；没有任意 cron/shell；整机备份仍需口令且不自动执行。

---

## 7. 证据可信度说明

- 所有 issue 标题、编号、状态与关键行为来自 2026-12-06 抓取的 GitHub/官方文档页面；部分页面经 Git Memory 镜像读取，已尽量用 github.com 原文核对。
- 1Panel/aaPanel 的论坛与第三方教程只作为“现象存在”的辅证，不作为功能契约。
- ZaoBot 代码引用只写文件与模块职责，不把行号当契约。
