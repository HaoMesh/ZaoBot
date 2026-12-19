# Cycle 29 运维缺口调研：候选、证据与推荐

- 日期：2026-12-06
- 范围：只读调研；未改业务代码
- 方法：ZaoBot 源码/文档 + GitHub 公开 issue/PR + 官方文档；编号、标题、状态来自实际页面
- ZaoBot 基线：1.10.16 源码 + Cycle 21–28（列表 UI、DOCKER-USER 顺序诊断、备份校验、SMART 告警等）

## 0. 结论先行

| 排名 | 候选 | 收益 | 风险 | 工作量 | 建议 |
|---|---|---|---|---|---|
| 1 | 系统更新 / 需重启只读概览 | 高：单机 Debian 日常最常做的动作，ZaoBot 完全没有 | 中：apt 模拟输出、缓存、列表陈旧、误报 | 1 Cycle | **主选** |
| 2 | 总览聚合 systemd 失败单元 | 中高：服务失败是最常见故障；现有总览只查纳管组件 | 低：只读 `systemctl --failed`；需过滤 not-found / 去重 | 0.5 Cycle | **备选** |
| 3 | 告警事件“值”列关联 metric + 触控 / 390 收尾 | 中：C28 残余；事件值语义正确 | 低：DB 迁移 + UI；纯收尾 | 0.3–0.5 Cycle | 仅作 C29 收尾，不单独成 Cycle |
| 4 | 证书 / 安全列表操作收敛 | 低：证书页已有校验、续期、删除与自动续期 | 低 | 0.2 Cycle | **不建议（不是缺口）** |
| 5 | NTP 时间同步状态 | 中低：时钟错误影响证书、TOTP、日志 | 低：只读 `timedatectl` | 0.3 Cycle | 观察，下一轮 |
| 6 | 远端备份 / 自动升级 / 漏洞扫描 | 高但越界 | 高 | >1 Cycle | **本轮不做** |

**推荐：主选“系统更新 / 需重启只读概览”，备选“总览聚合 systemd 失败单元”。**
若只能做一个，做更新；若团队不接受在面板进程内执行 `apt-get -s` 这一只读包管理器调用，则主选换成失败单元。两者都不要引入 scheduler、任意 cron/shell、DOCKER-USER 写规则或远端备份。

C27 已把“待安装系统更新 / 需重启提示”列为观察项；C28 完成后它是少数**没有被 ADR 直接挡住、又能明显改善日常运维**的缺口。Cockpit、Coolify、Beszel 三个成熟项目都把宿主包更新作为独立运维面，证据充分。

---

## 1. 主选：系统更新 / 需重启只读概览

### 1.1 现象与为什么日常必需

ZaoBot 目前没有任何“系统还有多少包要升级、有没有安全更新、是否需要重启”的信息：

- `crates/server/src/routes_system.rs` 只有时区、主机名的读取与写入；没有更新检测。
- `crates/server/src/routes_overview.rs` 的总览聚合有主机、网络、资源计数、服务、证书、备份、磁盘、安全发现，但没有更新/重启块。
- `docs/ADR-021-受限的包安装.md` 明确把“卸载、升级、系统更新”排除在包安装能力之外；`crates/playbook/src/actions.rs` 只有 `pkg_install`、`apt_cache` 等固定动作，没有 `apt upgrade`。
- `docs/使用手册.md` 没有“系统更新”章节；用户只能自己 SSH 执行 `apt update && apt upgrade`，再自己判断要不要重启。

对单机 Debian 13 自用面板，这是每天/每周都会遇到的动作：安全更新是否待装、内核更新后是否要重启、Docker/内核升级会不会重启服务。ZaoBot 不能替用户升级（ADR-021 红线），但至少应该**如实告诉用户当前状态**，而不是让用户登录终端才发现。

这不是“监控大屏”，而是总览页缺的一张状态卡。

### 1.2 真实证据

| 证据 | 关键行为 |
|---|---|
| [Beszel #617 Info on pending package updates](https://github.com/henrygd/beszel/issues/617)（closed，2025-02-23 开，2026-09-25 关） | 用户要求“overview 一列显示待更新数 + 服务器页列出包名”；由 #2357/#2427 落地。说明这是监控工具的常见需求。 |
| [Beszel #2357 feat: show pending package updates](https://github.com/henrygd/beszel/pull/2357)（merged，2026-09-25） | agent 每小时后台跑只读检查，缓存结果，“slow package manager never delays metrics”；apt 用 `apt-get -s dist-upgrade`，数 `Inst` 行；origin 为 `-security` suite 才算安全更新；用 `dist-upgrade` 因为 `upgrade` 会漏 kept-back 的内核更新；Docker agent 跳过；overview 列红/黄/绿点。 |
| [Beszel #2427 feat: list pending package updates on the system page](https://github.com/henrygd/beszel/pull/2427)（merged，2026-09-27） | 系统页包表；`GetPackageUpdates` 只返回上次检查结果，不启动检查、不跑包管理器、不刷新元数据；表只在 count>0 时懒加载，count 变化才重取。 |
| [Beszel Package Updates 文档](https://beszel.dev/guide/package-updates) | 红点=有待装安全更新，黄点=只有普通更新，绿点=最新；每小时后台检查；不安装包；Docker agent 跳过；Debian/Ubuntu 用 `apt-get -s dist-upgrade`，`-security` 仓库算安全更新；APT 列表需 `apt-daily.timer` 或 `apt update` 刷新。 |
| [Beszel #2606 debian based system shows "Up to date" in hub while there are package updates](https://github.com/henrygd/beszel/issues/2606)（closed，2026-10-13） | 根因是 apt lists 未刷新；维护者确认 agent 按设计不跑 `apt update`，结果“只和 `/var/lib/apt/lists` 一样新”；有主机没有 `update-success-stamp`、`APT::Periodic::Update-Package-Lists` 未开，于是显示 “Up to date” 但实际有更新。**ZaoBot 不能把 0 当“最新”。** |
| [Beszel #2634 Don't count deferred packages and categorize them as "phased"](https://github.com/henrygd/beszel/issues/2634)（open，2026-10-16） | Ubuntu phased 包被算成可安装；`apt-get upgrade -s` 输出 “The following upgrades have been deferred due to phasing” 列表；需要单独标记并从可安装计数中排除。 |
| [Beszel #2679 fix(agent): report apt packages deferred by phased rollouts and exclude them from update counts](https://github.com/henrygd/beszel/pull/2679)（open，2026-10-22） | 解析 phasing 段；phased 包从总数与安全数排除，但仍在明细里展示；覆盖“deferred 与 Inst 并存”“只有 deferred”两种真实 apt 输出。 |
| [Coolify Server Patching 文档](https://coolify.io/docs/core/infrastructure/servers/server-patching) | 检查 OS 包更新并标记 security；Docker/kernel/reboot 风险有警告图标；需要重启时显示 `Reboot required`；检查在后台跑，可能数分钟，保存 `Last checked`；默认每周、每小时最多一次；服务器列表显示补丁状态；默认不自动安装。**这是最接近 ZaoBot 的产品级行为。** |
| [Cockpit Package Updates 文档](https://github.com/cockpit-project/cockpit/blob/main/doc/modules/guide/pages/feature-packagekit.adoc) | Cockpit 用 PackageKit D-Bus（`pkcon refresh` / `get-updates`）提供独立 Package Updates 页；Debian 上也可直接用 `apt upgrade`。说明“独立更新页”是成熟面板的标配。 |
| [Cockpit #14455 packagekit: Require a system reboot only when necessary](https://github.com/cockpit-project/cockpit/pull/14455)（closed，2020） / [#14581 packagekit: Use tracer to check if reboot or service restart is required](https://github.com/cockpit-project/cockpit/pull/14581)（closed，2021） | 不是每次更新都要求重启；用 tracer/包清单区分“真需重启”与“只需重启服务”；需要时在更新前警告。ZaoBot 首版只读标记，不推断。 |
| [Cockpit #18693 Software Updates Status always reports reboot required](https://github.com/cockpit-project/cockpit/issues/18693)（closed，2023-04-24） | 288.1 在 Fedora 38 上始终报 “reboot required”，而 `dnf needs-restarting -r` 说不需要；重启判断会假阳性。 |
| [Cockpit #23756 Software Updates lists phased Ubuntu updates that PackageKit cannot install](https://github.com/cockpit-project/cockpit/issues/23756)（open，2026-09-18） / [#23909 Cockpit 360 on Ubuntu 26.04 attempts to install blocked phased updates](https://github.com/cockpit-project/cockpit/issues/23909)（open，2026-11-05） | PackageKit 列出被 phasing 挡住的包并允许“Install all”；实际 `apt -s upgrade` 显示 “Not upgrading yet due to phasing”，点击安装失败且整批事务中止。**PackageKit 与 APT 口径不一致，是误报的直接来源。** |
| [Cockpit #23603 Health and Software Updates Status about System Updates not syncron](https://github.com/cockpit-project/cockpit/issues/23603)（open，2026-08，Debian trixie） | Health 显示 “up to date”，但 Software Updates 的 `Last checked: 23 hours ago`，必须手动刷新才是真实状态；没有刷新时间的绿色“最新”会误导。 |
| [Cockpit #8477 Ubuntu: packagekit cannot refresh cache whilst offline](https://github.com/cockpit-project/cockpit/issues/8477)（closed，2018） | 离线时 PackageKit 报 “Cannot refresh cache whilst offline”，但 `pkcon get-updates` 能看到更新；缓存刷新失败必须可见，不能当成“无更新”。 |
| [apt-get(8)](https://manpages.debian.org/trixie/apt/apt-get.8.en.html) | `-s/--simulate/--dry-run` 不改变系统，**locking is disabled**，非 root 也可运行；但系统状态可能在模拟期间变化。支持“用模拟而不是真升级”。 |
| [needrestart(1)](https://manpages.debian.org/trixie/needrestart/needrestart.1.en.html) | `needrestart` 检查库升级后需要重启的 daemon；`-b` 是批量模式，不重启任何东西、输出机器可读结果。说明“需重启服务”与“需重启系统”是两种状态，首版可只做 reboot 标记。 |

### 1.3 其他面板怎么做

- **Beszel**：overview 一列显示待更新数，红/黄/绿点；系统页列出包名、当前/可用版本、security 标记；每小时后台检查并缓存；不安装包；Docker agent 跳过。踩过 apt lists 陈旧、phased 包误计数的坑。
- **Coolify**：Server Patching（Beta）检查 OS 包更新、标记 security、提示 Docker/kernel/reboot 风险、显示 `Reboot required`、保存 `Last checked`；默认不自动安装，可选自动安全更新。检查在后台跑，可能数分钟，每小时最多一次。
- **Cockpit**：PackageKit 独立更新页；用 tracer 区分 reboot 与 service restart；有 phased 包与 reboot 假阳性问题，说明“口径必须跟 APT 对齐”。
- **1Panel / aaPanel**：公开文档里的升级入口主要是面板自身 Online Upgrade、应用商店/运行时升级；本轮没有找到它们面向宿主 apt 的只读更新清单，因此不作为正例或反例。
- **Dokploy**：更新提示主要是 Traefik/应用（[Dokploy #6091](https://github.com/Dokploy/dokploy/issues/6091)），不是宿主 OS 包。
- **ZaoBot**：目前为空白。

### 1.4 ZaoBot 落地风险与硬线

- **只读，不是升级**：只做 `apt-get -s` 模拟；绝不执行 `apt-get update`、`upgrade`、`dist-upgrade`、`install`、`remove`、`autoremove`，不写 `/etc/apt`、不写包数据库、不配置 `unattended-upgrades`、不重启。ADR-021 的“不做系统更新”指执行升级；建议在 ADR-021 追加一句边界说明，避免歧义。
- **固定 argv**：`apt-get` + `["-s", "dist-upgrade"]`；环境固定 `LC_ALL=C`、`LANG=C`、`DEBIAN_FRONTEND=noninteractive`；超时 30 秒；stdout 上限 512 KiB；不拼 shell、不接受用户传包名/参数/路径。
- **为什么用 `dist-upgrade`**：Beszel #2357 的经验是 `upgrade` 会漏掉 kept-back 的内核更新；`dist-upgrade` 更接近“系统实际可升级的全集”。只统计 `Inst <name> [<old>] (...)` 这种“已有包升级”的行；`Inst <name> (...)` 的新依赖不算更新；`Remv` 行单独计数并在界面标注“仅为模拟，面板不会执行”。
- **缓存与单飞**：总览每 10 秒轮询，绝不能每 10 秒跑 apt。新增独立 `GET /api/system/updates`，内存缓存 30 分钟；同一时刻只允许一个探测（single-flight）；错误缓存 60 秒，避免失败重试风暴；返回 `checked_at`。可用 `/proc/sys/kernel/random/boot_id` 变化使缓存失效。
- **apt 列表新鲜度**：`apt-get -s` 不会刷新 `/var/lib/apt/lists`（Beszel #2606）。读取 `/var/lib/apt/periodic/update-success-stamp`，缺失时读 `/var/lib/apt/lists` 目录 mtime；超过 48 小时或列表为空时显示“列表可能不完整，面板不会自动 apt update”，**不能显示绿色“已是最新”**。0 个更新且列表陈旧时，文案必须是“无法确认”，不是“最新”。
- **安全更新口径**：只把 origin/suite 含 `-security`（或 `Debian-Security` / `Ubuntu-Security`）的 `Inst` 行算安全更新；解析失败就 `security_known=false`，显示“安全更新数不可用”，绝不把普通更新算成安全更新，也不引入外部 CVE 数据。
- **phased / held 包**：解析 “The following upgrades have been deferred due to phasing” 段，phased 包从可安装数与安全数中排除，但单独列出并标注；解析 “kept back” 段同样单独显示。参考 Beszel #2634/#2679 与 Cockpit #23756/#23909。
- **重启标记**：只读 `/run/reboot-required`（回退 `/var/run/reboot-required`）与 `.pkgs`；固定路径、最大 64 KiB、最多 50 行；拒绝符号链接；文件存在时 `reboot_required=true`，不存在时显示“未检测到重启标记”，**不据此断言不需要重启**。不根据“有内核包更新”推断重启，不自动重启。后续可选用 `needrestart -b`，但首版不做。
- **容器边界**：若 `/.dockerenv` 或 `/run/.containerenv` 存在，直接 `available=false` + “面板运行在容器中，容器包状态不能代表宿主”；Beszel #2357 明确跳过 Docker agent。不要把容器里的 apt 列表当宿主。
- **降级**：`apt-get` 不存在、非 Debian/Ubuntu、模拟超时、输出无法解析、列表为空，都返回 200 + `available=false` / `note`，不 500，不伪造 0。stderr 原文只进面板日志，响应体不带宿主路径或完整命令输出。
- **锁与状态变化**：apt man page 明确 `-s` 禁用 locking；但模拟期间系统状态可能变化。显示 `checked_at`，stderr 出现 `dpkg` 中断/锁相关提示时在卡片上标注“检查时系统可能正在变更”，不等待锁、不重试。
- **无新执行面**：不新增 `shell`、不新增用户可输入命令、不把 apt 模拟做成剧本动作；它只是 server 内固定 argv 的只读探测。
- **单管理员 / 审计**：读接口走登录鉴权，不需要再认证；不写审计（与磁盘/服务只读探测一致），失败只 `warn!` 日志。
- **仅 Overview 展示**：不新增侧栏页面；不做“一键升级”按钮；可保留“重新检查”只读按钮，但不能出现“安装更新/重启”按钮。首版不接告警规则，避免把更新缓存与 alerting 采样耦合；后续若要告警，复用现有规则/事件，不新建通知器。

### 1.5 粗略任务拆分（1 Cycle）

| 编号 | 任务 | 产出 | 门禁 |
|---|---|---|---|
| C29-01 | 边界与纯解析器 | ADR-021 边界补注（只读检测不算升级）；解析 apt 模拟输出（普通/安全/phased/kept back/新依赖/空/错误）、reboot 标记、apt 列表时间；全部纯函数 + 真实 Debian 13 夹具 | 单测覆盖上列分支；确认无 shell、无用户输入 |
| C29-02 | 只读探测与缓存 | `probe_updates` + 30 分钟单飞缓存 + `GET /api/system/updates`；固定 argv/env/timeout；容器检测；错误缓存；`checked_at` | 路由 401/405/404；缓存命中只执行一次；失败 200+note；确认不运行 `apt update/upgrade` |
| C29-03 | 前端 UpdatesCard | 总览新增卡片：红/黄/绿点、总数、安全数、需重启、前 N 个包、`checked_at`、列表年龄、phased/held 说明；390 卡片布局 | 前端测试；1440/390 截图；无页面级横向溢出；无升级/重启按钮 |
| C29-04 | 集成 / 冒烟 | 真实 Debian 13 或假 `apt-get` 冒烟；断言 apt lists / dpkg 状态前后不变；boot_id 失效；容器/非 Debian 降级 | 冒烟 PASS；无写入；无锁等待 |
| C29-05 | 文档 | 使用手册 §2.1 总览、§9 环境/系统相关；写清只读、不 apt update/upgrade、安全数启发式、reboot 标记不权威、容器跳过 | 文档评审；与 ADR-021 口径一致 |

工作量判断：5 个任务，后端为主，前端是总览增量，**适合一个 Cycle**。

### 1.6 验收口径

- 总览能看到“可升级 N 个、其中安全 M 个、需重启/未检测到重启标记、上次检查时间、apt 列表时间”。
- 列表陈旧或为空时，不显示绿色“最新”；显示“无法确认/列表可能不完整”。
- phased/held 包不被算成可安装；单独可见。
- 任何情况下不执行升级、不刷新 apt 列表、不安装/卸载包、不重启、不写包数据库。
- `apt-get` 缺失、非 Debian、容器、超时都诚实降级，不 500、不伪造 0。

---

## 2. 备选：总览聚合 systemd 失败单元

### 2.1 现象与为什么日常必需

总览的「需要处理」卡片现在只检查环境探测里的已安装组件是否运行（`crates/server/src/routes_overview.rs` 的 `attention_json` 遍历 `inventory.components`），再加上证书、模型、安全发现、暴露端口、面板备份、磁盘使用率。它**没有检查 `systemctl --failed`**。

- 服务页（`web-next/src/pages/services/index.tsx` + `crates/server/src/routes_services.rs`）支持 `state=failed`，也能列出失败单元；但用户必须先想到去服务页、再手动切筛选。
- 总览空态文案写的是“服务、证书、备份、模型与磁盘检查正常”（`web-next/src/pages/overview/attention.tsx`），但它没有检查任意 `.service` 失败；`cron.service`、`ssh.service`、`systemd-resolved.service`、`docker.socket`、某个应用单元失败时，总览仍可能显示“没有需要处理的事项”。
- 这不是重复 C22 的服务页，而是**总览缺少一个失败汇总**；Cockpit 明确把失败单元放到 host overview 并设置页面 warning 状态（[Cockpit #12600](https://github.com/cockpit-project/cockpit/pull/12600)：failed services 置顶、section header 警告图标、列在 host overview、页面状态 warning）。

### 2.2 真实证据

| 证据 | 关键行为 |
|---|---|
| [Cockpit #12600 systemd: Highlight failed services](https://github.com/cockpit-project/cockpit/pull/12600)（merged，2019-09-21） | 失败服务置顶；section header 警告图标；**列在 host overview 页面**；页面状态置为 warning。正好对应 ZaoBot 总览缺口。 |
| [Cockpit #14825 "Services" page shows failures without failed units](https://github.com/cockpit-project/cockpit/issues/14825)（closed，2021-01-14） | systemd 有 4 个 failed 计数，但页面列不出单元，因为它们是 `not-found` 的残留单元；Cockpit 最终选择忽略不会展示的失败单元。**ZaoBot 必须过滤 `load=not-found`，否则会误报。** |
| [Cockpit #14581 packagekit: Use tracer to check if reboot or service restart is required](https://github.com/cockpit-project/cockpit/pull/14581)（closed，2021） | 除系统重启外，还会提示“服务需要重启”；说明“失败单元”和“需重启服务”都是日常运维状态，但首版先做失败单元更简单、更确定。 |
| ZaoBot 现有实现 | `crates/tools/src/tools/service.rs` 的 `service_list` 已支持 `--state=failed`，固定 argv、12 秒超时；`routes_services.rs` 只读，无写端点。复用它可以做到“不新增命令、不新增 shell”。 |

### 2.3 落地边界与硬线

- **复用只读工具**：调用 `service_list`（`state=failed`），不要新拼 `systemctl`，不要新增 shell；命令与超时沿用既有 12 秒。
- **过滤误报**：只计 `load=loaded` 且 `active=failed` 的 `.service`；忽略 `load=not-found` 的残留单元（Cockpit #14825 的教训）。`--type=service` 不含 timer，首版明确“只覆盖 .service”，不冒充 timer 状态。
- **缓存**：总览 10 秒轮询，失败单元探测缓存 60 秒；最多 200 条；超过时 note。
- **降级**：非 systemd / `systemctl` 不可用 → 200 + 空结果 + note，不 500、不伪造 0。
- **去重**：组件级“nginx 未运行”和 failed 列表可能重复；首版允许聚合项与组件项并存，但同名 unit 只列一次；后续再做组件到 unit 的映射。不要为了去重引入复杂推断。
- **跳转**：attention 项 href 指向 `/services?state=failed`；服务页增加从 URL 初始化筛选（`useSearchParams` 或现有路由工具），不要只给 `/services` 让用户再点一次。
- **无写操作**：不提供“一键重启失败服务”；用户到服务页走既有受控动作（再认证/剧本），总览只读。
- **文案**：总览空态从“服务……正常”改为“纳管组件、systemd 失败单元、证书、备份、模型与磁盘检查正常”，避免把“没查”说成“正常”。
- **无新页面/无告警**：不新增侧栏；不接告警规则。失败单元是总览可见性，不是通知系统。

### 2.4 粗略任务拆分（0.5 Cycle）

| 编号 | 任务 | 产出 | 门禁 |
|---|---|---|---|
| C29-A1 | 后端失败单元探测 | 复用 `service_list` state=failed；过滤 `load=loaded`/`active=failed`；60 秒缓存；overview `attention` 增加“N 个 systemd 服务失败”项（最多列 3 个名字）；systemd 缺失降级 | 单测：loaded failed / not-found / 空 / systemd 不可用；无新命令 |
| C29-A2 | 前端总览与服务页 | attention 项 + 空态文案；`/services?state=failed` 深链初始化筛选；390 可用 | 前端测试 + 1440/390 截图；无页面级横向溢出 |
| C29-A3 | 冒烟/文档 | 假 `systemctl` 夹具 + 真实 systemd 冒烟；使用手册 §2.1/§9.3 | 冒烟 PASS；确认不写 systemctl、不重启服务 |

验收：任意一个 `loaded/failed` 的 `.service` 会在总览出现；`not-found` 残留不报警；systemd 不可用不 500；点击能到已筛选的服务页；没有任何写操作。

---

## 3. 候选 2：证书 / 安全列表操作收敛（不建议）

### 3.1 现状

- `crates/server/src/cert_renewal.rs` 每小时维护循环，30 天内到期的面板签发证书自动 `certbot renew` + `nginx -t` + reload；成功 7 天节流、失败 6 小时重试。
- `crates/server/src/alerting.rs` 有 `cert_days_left` 规则，取证书库可用证书的最小剩余天数；`routes_overview.rs` 的 attention 也会报“已过期 / 30 天内到期”。
- `web-next/src/pages/sites/certs.tsx` 已有上传、引用宿主路径、ACME 签发、校验、续期、删除；行内 3 个按钮在 390 会走表格内横向滚动。

### 3.2 判断

- 到期提醒、续期、校验都已覆盖，C25 已明确“不是缺口”。重复做只会增加 UI 改动。
- 真正的小问题是：证书行有“校验 / 续期 / 删除”三个按钮，桌面操作列 168px，窄屏要靠表格内横向滚动；按设计系统 §12.4，操作列应收成“一个图标 + 更多菜单”。这是列表 UI 收尾，不是日常运维能力。
- 导入宿主已有站点时，证书不会被自动登记到证书库；用户需要手动“引用宿主路径”。这是导入 onboarding 的缺口，但自动登记涉及共享证书、多站点引用、路径失效等语义，不能顺手做；本轮不做。
- **结论：不建议作为 C29 主选/备选；可并入 UI 收尾任务，最多 0.2 Cycle。**

---

## 4. 候选 3：告警事件“值”列关联 metric + 触控 / 390 收尾（只作收尾）

### 4.1 告警事件“值”列（C28 残余，真实小 bug）

- `web-next/src/pages/alerts/events.tsx` 的“值”列调用 `eventValueText(event.value)`，没有传 metric；文件头注释仍写“值没有 metric 可推断”。
- `web-next/src/lib/alerts.ts` 的 `eventValueText(value, metric?)` 其实已经支持 metric：disk_health 0/1 → 通过/存在失败，disk_temp 补 °C；但调用方从不传。
- `crates/server/src/routes_alerts.rs` 的 `events` 响应只给 `ts/rule_id/rule_name/kind/value/detail`，没有 metric；`crates/core/src/db.rs` 的 `alert_events` 表也只有这六列，事件落库时没有抄 metric。
- 结果：`disk_health` 触发事件在“最近发送”里显示裸 `1`，而不是“存在失败”；`disk_temp` 显示 `55` 而不是 `55°C`；CPU/磁盘显示裸数、load 显示裸数。detail 文案可能带单位，但“值”列本身语义错误，事故复盘时容易误读。

**修法建议**：
1. DB 迁移 v17：`alert_events` 增加 `metric TEXT`；`insert_alert_event` 增加 metric 参数，所有真实调用点传 `rule.metric`；老行 NULL。
2. `AlertEventRow` / `alert_events` SELECT / `routes_alerts::events` 返回 `metric`。
3. `AlertEvent` 类型加 `metric?`；`events.tsx` 调 `eventValueText(event.value, event.metric)`；`eventValueText` 为 cpu/mem/disk 补 `%`、load 补 `倍`、cert_days_left 补 `天`，未知 metric 保持原样。
4. 测试：disk_health 0/1、disk_temp 55、load 4.2、旧行 metric=NULL、规则删除后事件仍保留 metric、API 401/405。

工作量：0.3 Cycle。**建议作为 C29-06 收尾任务，不单独占一个 Cycle，也不占备选名额。**

### 4.2 触控目标 / 390 表格（已知残余）

- C24 残余：进程 / 磁盘窄屏 `xs` 按钮高约 21px，低于设计系统 §10 的“<960px 不小于 36×36px”；`docs/前端-设计系统.md` §12.4 也要求窄屏触摸目标 36–40。
- C28 残余：390 规则表内部横向滚动；这是 `DataTable` 的既有设计，不是页面级溢出，不必重写表格。真正要修的是操作按钮触控高度和“操作列可达”。
- 建议：只把进程/磁盘等窄屏行内操作按钮改成 `max-[959px]:h-9 max-[959px]:min-h-9`（或统一 `size` variant），并加一条前端测试；桌面 28/32px 不变，宽屏不许退步。不要为 390 重做 DataTable。
- 工作量：0.1–0.2 Cycle，和 4.1 一起做 0.5 Cycle 以内。

---

## 5. 其他已排查、不建议本轮做的方向

### 5.1 NTP / 时间同步状态（观察，下一轮）

- ZaoBot `routes_system.rs` 只管理时区与主机名，没有 `NTPSynchronized` 状态；`SystemInfo` 也只有 timezone。
- 1Panel 有真实事故：[#2747 系统时间变化导致计划任务执行时间不正确](https://github.com/1Panel-dev/1Panel/issues/2747)（断电后时钟错乱，任务一启动并行跑；1.8.0 加启动时 NTP 同步）、[#14265 NTP 同步忽略 UTC offset，DST 回退时回滚一小时](https://github.com/1Panel-dev/1Panel/issues/14265)、[#5208 服务器同步时间问题](https://github.com/1Panel-dev/1Panel/issues/5208)。Cockpit 也有 NTP 模块需求（[#23954](https://github.com/cockpit-project/cockpit/issues/23954)）。
- 价值：时钟错误会影响证书、TOTP、日志与审计时间。ZaoBot 没有 scheduler，影响比 1Panel 小；systemd-timesyncd 在多数 Debian 上默认工作。只读实现是 `timedatectl show -p NTPSynchronized --value` + `timedatectl timesync-status`，0.3 Cycle。
- **本轮不做**；如果主选更新卡片已经显示 `checked_at`，时间同步可以作为下一轮小卡片，或合并到“系统状态”卡片。

### 5.2 远端 / 异地备份目标（S3/SFTP/WebDAV）

- Coolify/Dokploy/1Panel 都支持远端目的地；ZaoBot 只落地本机。C27 已判定这是真实的 3-2-1 缺口，但会引入凭证管理、外部网络传输、rclone/SFTP 运行时与新的失败面，违反“无外部运行时”硬线。**本轮不做；要做需单独立 ADR。**

### 5.3 自动升级 / 自动安全更新

- Coolify 支持 APT `unattended-upgrades` 只装 security origin，但也明确警告 Docker/内核更新会重启服务、需要维护窗口；Cockpit 也提供自动更新入口。
- ADR-021 明确不做升级；ZaoBot 的写操作模型也不允许无人值守 apt。**本轮不做；也不在更新卡片里提供“一键升级/一键重启”。**

### 5.4 漏洞扫描（CVE）/ 容器镜像更新

- Coolify #12482 用 Syft/Grype 扫描宿主包数据库，复制 dpkg/rpm/apk/pacman 数据库后用 Syft 读副本、Grype 出 CVE；结果存表、最多 500 条。它需要外部扫描器与漏洞库，不是单机 Debian 面板的日常基础能力。
- 1Panel #14579 用 crane/go-containerregistry 检查容器镜像更新，需要 registry 网络与认证。
- **本轮不做**；会引入外部工具、外部数据与新的供应链面。

### 5.5 DOCKER-USER 写规则 / 任意 cron / 调度器

- C25/C26 已明确：DOCKER-USER 写规则需单独立 ADR（顺序、IPv6、持久化、防自锁），C29 不做。
- ADR-028 明确 1.8.1 起不 spawn scheduler；ADR-006 §8 明确不加任意 shell。定时备份计划、cron CRUD、任意 shell 都不做。
- 更新检查也不能用 scheduler；只能用请求触发 + 内存缓存，或挂到既有维护循环的只读探测（首版建议独立 endpoint + 缓存，不新增后台常驻任务）。

### 5.6 RAID / ZFS / 温度 / 面板自更新

- RAID/ZFS 健康对部分单机用户有价值，但 ZaoBot 目前只有 lsblk/SMART；`mdadm --detail`、`zpool status` 是另一套设备与权限模型，且 RAID 虚拟盘 SMART 可能读不到。没有强到进入 C29。
- CPU/风扇温度依赖 lm-sensors、硬件与传感器命名，误报/缺失多；SMART 温度已覆盖磁盘。
- 面板自身更新检查需要外部 release API/网络；本轮不做。

---

## 6. 明确不建议做的方向

1. **自动 `apt update` / `apt upgrade` / 配置 `unattended-upgrades`**：ADR-021 红线；Coolify 也警告 Docker/内核更新会重启服务。
2. **在更新探测里顺手 `apt-get update`**：写 `/var/lib/apt/lists`、需要 root/网络/锁；Beszel #2606 明确按设计不做。列表陈旧就诚实显示“可能不完整”。
3. **把 0 个可升级包显示成绿色“已是最新”**：apt lists 可能陈旧；必须看 `update-success-stamp` / lists mtime，陈旧时显示“无法确认”。
4. **把普通更新算成安全更新，或引入外部 CVE 数据库**：只认 `-security` origin；解析失败显示未知。
5. **把 phased / held 包算成可安装**：解析 phasing/kept-back 段，单独展示；Cockpit #23756/#23909、Beszel #2634/#2679 都是失败样本。
6. **根据“有内核包更新”推断必须重启 / 自动重启**：只读 `/run/reboot-required` + `.pkgs`；不存在时显示“未检测到标记”，不冒充“无需重启”。
7. **在容器里把容器 apt 列表当宿主**：`/.dockerenv` / `/run/.containerenv` 直接降级；Beszel 的 Docker agent 明确跳过。
8. **新增任意 shell / 用户输入包名 / 用户输入路径**：固定 argv，参数只来自代码常量与已解析的固定输出。
9. **用 scheduler 定时检查更新、或做 cron 编辑器**：ADR-028 / ADR-006 §8。
10. **DOCKER-USER 写规则、远端备份、漏洞扫描、镜像更新检查**：都需要单独立 ADR 或外部运行时；C29 不碰。
11. **证书自动登记导入站点的宿主证书**：涉及共享证书、多站点引用、路径失效；先保持手动“引用宿主路径”，不要顺手写。
12. **为 390 重写 DataTable**：内部横向滚动是既有设计；只修触控目标与操作列可达，宽屏不许退步。

---

## 7. 建议的 Cycle 29 任务书骨架

### 主选（系统更新只读概览）

| 编号 | 任务 | 产出 | 门禁 |
|---|---|---|---|
| C29-01 | 边界与解析器 | ADR-021 边界补注；apt 模拟/reboot/列表时间纯解析器 + 真实 Debian 13 夹具 | 单测分支齐全；无 shell |
| C29-02 | 只读探测与缓存 | `probe_updates`、30 分钟单飞缓存、`GET /api/system/updates`、容器检测、错误缓存 | 路由 401/405/404；缓存命中只执行一次；无 apt update/upgrade |
| C29-03 | 前端 UpdatesCard | 总览卡片：红/黄/绿、总数/安全数/需重启、包列表、checked_at、列表年龄、phased/held | 前端测试 + 1440/390 截图；无升级按钮 |
| C29-04 | 集成 / 冒烟 | 真实 Debian 13 或假 apt-get；确认 apt lists/dpkg 不变；boot_id 失效；降级 | 冒烟 PASS；无写入 |
| C29-05 | 文档 | 使用手册 §2.1/§9；边界与口径 | 文档评审 |

### 备选（失败单元聚合）

| 编号 | 任务 | 产出 | 门禁 |
|---|---|---|---|
| C29-A1 | 后端失败单元探测 | 复用 `service_list` state=failed；过滤 not-found；60 秒缓存；overview attention | 单测夹具；systemd 缺失降级 |
| C29-A2 | 前端总览/服务页 | attention 项 + 空态文案；`/services?state=failed` 深链 | 前端测试 + 1440/390 |
| C29-A3 | 冒烟/文档 | 假 systemctl + 真实 systemd；手册 §2.1/§9.3 | 冒烟 PASS；不重启服务 |

### 可选收尾（不占备选名额）

- C29-06：告警事件 `metric` 列迁移 + API + UI + 单位（0.3 Cycle）。
- C29-07：进程/磁盘窄屏触控目标（0.1–0.2 Cycle）；390 表格不改结构。

---

## 8. 证据可信度说明

- 所有 issue/PR 编号、标题、状态与合并时间来自 2026-12-06 抓取的 GitHub 公开 API/页面；未使用未核实的记忆编号。
- Coolify、Beszel、Cockpit 的行为来自官方文档或仓库页面；Coolify Server Patching 文档标注 Beta，作为产品行为参考，不作为标准契约。
- 1Panel/aaPanel/Dokploy/Komodo/CasaOS/Portainer 只作为“竞品是否把宿主 apt 更新作为核心面”的背景核对；没有把未证实的功能写成契约。Dokploy 的更新提示是 Traefik/应用，不是宿主 OS。
- ZaoBot 代码引用只写文件与模块职责，不把行号当契约；C24/C28 残余来自 `docs/交接-下一次会话.md` 与现有代码注释。
- `apt-get -s` 输出随 apt 版本与发行版变化；C29-01 必须用真实 Debian 13 / Ubuntu 输出做夹具，不能只靠手写样例。
