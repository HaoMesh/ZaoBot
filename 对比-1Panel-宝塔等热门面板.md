# ZaoBot 与 1Panel / 宝塔等热门面板对比

> 文档日期：2026-12-08  
> 被评估版本：**ZaoBot 1.10.23**（测试服务器，非生产；真实生产环境未提供）  
> 对比对象：1Panel v2.5.1、宝塔面板（bt.cn）、aaPanel（宝塔国际版）；扩展参考 Coolify、Dokploy、Cockpit、Portainer  
> 口径：ZaoBot 部分来自本仓库源码、`docs/` 与 ADR-001～ADR-041；竞品部分来自官方 GitHub README/Release、1Panel 版本对比页、宝塔官网等公开资料（访问日期 2026-12-08）。竞品功能与版本会变化，**以官方文档为准**；本文不是安全测评或性能基准。  
> **2026-12-08 修订**：按用户方向补充目标能力、WAF/AI GitHub 调研；资源占用/单二进制不再是设计目标，安全优先。

---

## 0. 结论摘要

- **ZaoBot 当前不是 1Panel / 宝塔的“全功能平替”**。1.10.23 仍是一条更窄的产品线：**单机、单管理员、Agent 优先、安全与审计边界优先**；2026-12-08 方向是补齐应用商店、计划任务、云备份、Redis/Mongo、MCP/API 等能力，但仍以单机安全和可审计为第一目标，不追求多租户/多机/云生态。
- **1Panel** 是当前最接近“现代开源宝塔”的全面型面板：GPL-3.0、应用商店、网站/数据库/容器/计划任务/备份/防火墙/日志审计齐全，AI 门户/网关/智能体/MCP 是它的新方向；WAF、网站监控、防篡改、移动端、多机等主要在专业版/企业版。
- **宝塔（bt.cn）** 是覆盖 Linux + Windows、LAMP/LNMP、FTP、网站、数据库、SSL、Docker、AI 助手/Skills/MCP 的商业化全功能面板；WAF、防篡改、PHP 安全、入侵防御、多机管理等以商业产品/插件形式提供，生态与用户量最大。
- **Coolify / Dokploy** 是 Git 驱动的 PaaS（更接近 Vercel/Heroku 自托管替代），强在应用部署、团队、多机、数据库容器与 S3 备份；不做传统“主机运维面板”和 WAF。
- **Cockpit / Portainer** 分别是系统控制台和容器/K8s 控制台，不是网站/数据库面板。
- ZaoBot 当前优势：**Agent 22 个受控工具 + 剧本审计、WAF/防火墙/SSH/审计闭环、数据库来源与应用绑定、RHEL 9 / glibc 2.34 基线**。当前形态是 Rust 单二进制 + SQLite + 离线安装，但按 2026-12-08 方向**不再以最低资源占用/单二进制为目标，安全优先**。最明显的短板：**多用户/RBAC、云/异地备份、应用商店生态、Redis/MongoDB、Node/Java/Python 站点、移动端/i18n、在线升级、多机/HA、根目录 README/LICENSE**；计划任务首批（站点/DB 备份）已在 C43 工作区实现，待发布。
- **2026-12-08 目标补充**：补齐 Web 服务器 OpenResty/Nginx、SSL 自动续期、PHP 扩展管理、数据库主从复制、Redis/MongoDB、DB 管理/终端、计划任务/Cron、一键/云/计划备份、WAF 增强、AI/Agent、应用商店系统级+Docker 双模式、公开 API/CLI/MCP；资源占用让位于安全与功能。详见 §6。

---

## 1. 项目全景（全方位检索）

### 1.1 仓库结构

| 路径 | 作用 | 清理后大小 |
|---|---|---:|
| `crates/` | Rust workspace，16 个 crate（见下表） | 15M |
| `web-next/` | React 19 + Vite + Tailwind v4 + shadcn/Radix 前端；源码保留，`node_modules` 已清理 | 8.7M |
| `scripts/` | `devbox.py`（FRF 构建/测试）、`release.py`、`smoke-agent.py`、`matrix.py`、`install.sh`、`remote.py` 等 | 1.4M |
| `docs/` | 使用手册、安全中心、安装升级、发布清单、交接文档、41 个 ADR、任务书、研究记录 | 5.1M |
| `.rhel/` | RHEL/UBI9 容器构建、RHEL 9 冒烟、SELinux 补救脚本 | 44K |
| `.agents` / `.claude` / `.workbuddy` | 本地 Agent/Claude/WorkBuddy 配置 | <300K |
| `.remote.env` | 测试服务器 SSH 凭据（**不入库、不公开**） | — |
| `Cargo.toml` / `Cargo.lock` | Rust workspace 定义，版本 **1.10.23**，license 标 MIT | — |
| `dist/` | 清理后仅保留：`release/1.10.23`、最新快照 `c42-02-pre`、`verify/r-64` | 29M |

> 当前仓库**不是 git 仓库**；回退依赖 `dist/snapshots` 快照。根目录暂无 `README.md` 和 `LICENSE` 文件（Cargo.toml 只声明 MIT），对外分发前应补齐。
> 深度清理后 `web-next/node_modules` 与 `target/` 已删除；前端重新构建前需要 `cd web-next && npm ci`。

### 1.2 Rust 模块

| crate | 职责 |
|---|---|
| `zaobot-llm` | OpenAI 兼容 / Anthropic 模型客户端 |
| `zaobot-core` | 配置、SQLite、schema/迁移、用户、设置、master.key、审计 |
| `zaobot-tools` | 命令执行器、工具注册表、ToolSpec |
| `zaobot-bot` | 系统提示词与 Bot 循环 |
| `zaobot-playbook` | YAML 剧本引擎、动作、确认/再认证、回滚、维护任务 |
| `zaobot-appstore` | 应用 catalog、Compose 渲染、参数校验、镜像安全 |
| `zaobot-waf` | 原生 nginx WAF 配置生成 |
| `zaobot-discover` | 主机/发行版/PHP/数据库/nginx/Docker/SELinux 探测 |
| `zaobot-dbadmin` | MySQL/MariaDB、PostgreSQL 的 CLI 封装与只读诊断 |
| `zaobot-docker` | Docker/Compose CLI、容器/镜像/卷/网络 |
| `zaobot-files` | 路径策略、文件操作、上传/下载、压缩、历史备份 |
| `zaobot-sites` | 站点生成、导入、证书、日志/片段 |
| `zaobot-backup` | 面板数据备份、ZAOBOTENC 加密、恢复 |
| `zaobot-server` | axum 路由、状态、WebSocket 终端、告警、后台维护 |
| `zaobot-cli` | `zaobot` 单二进制入口（serve/passwd/backup/restore/rekey 等） |
| `editor-wasm` | 文件编辑器的 Rust/WASM 核心 |

### 1.3 技术架构

- **后端**：Rust 2024 edition，axum 0.8，tokio；SQLite（rusqlite bundled）；Argon2 口令；AES-256-GCM + master.key 加密敏感字段；rust-embed 把前端与静态资源编进二进制。
- **前端**：React 19、Vite、Tailwind v4、shadcn/Radix、TanStack Query、React Router、Recharts、xterm.js、CodeMirror 6、Shiki、Rust/WASM 编辑器。
- **形态**：**单二进制 + SQLite + 内嵌前端**，不依赖 Node/Python/nginx 才能启动；systemd 管理；默认自签 TLS；支持 systemd 之外无依赖的离线包。
- **数据**：当前 schema **v17**；`db_connections` 有 `origin/app_instance`，新增 `db_bindings`；应用实例、指标、告警、审计、站点均在 SQLite。
- **Agent**：22 个工具（系统只读工具 + 站点/趋势/安全/运行详情/容器/文件/数据库清单/系统更新/主机环境 + `run_playbook` + `playbook_status`）；权限 read/plan/auto/bypass；写操作只走剧本，Agent 没有任意 shell/文件写工具。
- **安全模型**：root 运行、单管理员；危险剧本再认证；敏感路径写 token；审计与运行记录；WAF/防火墙/SSH 写操作均走剧本并可回滚；Agent 文件读取有凭据拒绝清单（不是白名单）。

### 1.4 功能清单（ZaoBot 当前）

| 领域 | 已实现 |
|---|---|
| 站点 | 静态/HTML、反向代理、PHP；宿主站点导入；启用/停用/删除；整站重定向、SPA 回退、WordPress/Laravel/ThinkPHP 伪静态预设；站点日志/片段/备份（每站 10 份） |
| SSL | 自签 TLS；上传/引用宿主证书；ACME HTTP-01 签发与手动续期；不支持通配符/DNS-01 |
| 数据库 | MySQL/MariaDB、PostgreSQL 本机/远程连接；建库/建用户/授权/改密/删库；备份/恢复/校验/诊断；**数据库来源统一**（本机/Docker/远程）；**Docker PostgreSQL 自动纳管**；**应用绑定**（站点/应用/手动）；无任意 SQL 入口 |
| 容器 | Docker/Compose 容器、镜像、卷、网络；外部 Compose 原地启停/拉取；容器日志/详情/终端；不提供 build/push/registry 登录/Swarm/多机 |
| 文件 | 资源管理器式列表/大图标、框选、详情、上传（≤512MB）、下载、压缩/解压、权限、历史版本、内嵌编辑器、宿主机终端、容器终端；不做公开分享/远程 URL 下载 |
| 安全 | 原生 nginx WAF（IP 黑白、CC、方法/路径/扩展名/UA、SQLi/XSS/LFI/RCE 签名、自定义正则、误报豁免、拦截日志/趋势、Top IP；不检查 POST body、不做 JS 挑战）；ufw/firewalld 管理；SSH 端口/加固/公钥/会话封禁/踢出；fail2ban 面板 jail；TLS/TOTP/会话/IP 白名单；安全体检（SSH、端口、防火墙、cron、密钥权限、SUID/SGID、文件权限） |
| 监控/日志 | 30 秒指标采样、默认保留 7 天；总览/监控/进程/服务/磁盘 SMART；告警规则（系统/日志/证书/磁盘健康/温度，Webhook 通知，无 SMTP）；统一日志中心；审计与导出 |
| Agent | 22 工具、四种权限模式、OpenAI 兼容/Anthropic 模型、执行审计、文件读取凭据拒绝 |
| 应用/运行时 | App Store 5 个应用（PostgreSQL 19、MongoDB 8.0、Redis 8.12、Uptime Kuma 2.5.13、whoami 1.12.0）；Nginx/PHP/Node/Docker 受控安装；PHP 多版本（Debian SURY 8.1–8.5）；PHP 扩展诊断与固定目录管理（C44 工作区）；Redis/Mongo 以 Docker 应用形式安装和管理（原 NoSQL 诊断/ACL 页已于 2026-12-09 移除） |
| 系统 | 服务/进程受控动作；磁盘/挂载/清理；用户/网络/定时器只读；系统更新只读；主机名/时区；面板整机备份（AES-256-GCM + Argon2id）与恢复 CLI |
| 平台 | Debian 12/13、Ubuntu 22.04/24.04、RHEL 9、Rocky 9、Alma 9、CentOS Stream 9、Fedora；x86_64；glibc 2.34+；systemd；root；离线安装 |

### 1.5 当前限制（1.10.23）与目标差异

> 以下是 1.10.23 的现状；用户 2026-12-08 已把计划任务、云/计划备份、Redis/MongoDB、DB 终端、MCP/API、PHP 扩展、OpenResty、SSL 自动续期等列入目标（§6），这些**不再是永久“不做”边界**。仍保留的硬安全边界：Agent 无任意 shell/文件写工具、写操作只走剧本、单管理员（多用户/RBAC 仍未列入本轮目标）。
>
> 2026-12-08 C43 工作区已实现固定 systemd timer 的计划任务（仅站点备份/数据库导出），尚未打包/部署；1.10.23 运行版本仍是只读定时器页。

- **单管理员**：没有 RBAC、团队、租户、用户创建/权限分配；面板登录等于主机 root。
- **计划任务/定时备份**：1.10.23 前端只读 systemd timers；**C43 工作区已实现**固定 `zaobot-jobs.timer` + `SIGUSR1` 单次 tick，只允许 `site_backup` / `db_dump`，前端有「计划任务」页签；尚未发布/部署。云/异地备份仍未做（§6）。
- **异地/云备份**：备份只在本机数据目录；远端 S3/SFTP/WebDAV 当前未做。**已列入目标（§6）**。
- **在线升级**：离线包升级；无在线更新检查/一键升级。
- **应用商店/插件**：App Store 有 5 个精选应用，catalog 编译进二进制，不从远端解析版本。**目标扩展为系统级+Docker 双模式（§6）**。
- **Windows 面板宿主 / ARM 产物**：仅 Linux amd64；RHEL 系 glibc 2.34 基线。
- **Node/Java/Go/Python 站点类型**：站点仅 static/html/proxy/PHP；Node 只作为运行时安装/管理，不作为站点 kind。
- **SQL 数据库只覆盖 MySQL/PostgreSQL**：SQL Server/SQLite 页面显示“暂不支持”。Docker 安装的 Redis/MongoDB 已可只读诊断并受控管理 ACL/数据库用户（固定权限模板，C48/C49 工作区）；备份/恢复、键/文档浏览、远程或宿主手工来源仍未提供。
- **Docker 只做运维不接管构建**：不 build/push、不登录 registry、不做多机/Swarm；DOCKER-USER 只读诊断，不写 iptables/nft。
- **WAF 当前是 nginx 规则层**：不检查 POST body，不做 JS/验证码挑战。**增强方案见 §6.2**。
- **公开 API Key/MCP Server**：C45 API Key、C46 MCP Server、C47 `GET /api/openapi.json`（OpenAPI 3.1，公开只读，限 API Key 面）；IP allowlist/限流仍待做（§6.5）。
- **中文单语 UI**（当前仓库）；没有移动端 App，仅响应式 Web。
- **不承诺 HA、多租户、SLA**（ADR/文档明确）。

### 1.6 验证与发布状态

- Rust：`devbox.py check` **3243 tests**（1.10.23 包门禁）。
- 前端：约 90 个测试文件、2200+ 用例（1.10.22/1.10.23 相关门禁；databases 81、apps 91 等）。
- RHEL 9.9 / glibc 2.34 安装冒烟 **7 PASS / 0 FAIL**。
- 六系统矩阵（Debian 12/13、Ubuntu 22.04/24.04、Rocky 9、Rocky 9 升级）**6/6 OK**。
- 全量冒烟 26 段 **948 PASS / 0 FAIL / 10 NOTE**（1.10.22 门禁；1.10.23 为同代码 + PG19 补丁）。
- **1.10.23 已部署到测试服务器并验证 PG19 来源/绑定 E2E 73/0**；真实生产环境地址未提供，未部署生产。

---

## 2. 与 1Panel、宝塔的功能对比

图例：✅ 内置可用；◐ 部分/需插件/专业版/商业版；❌ 不提供或当前未实现；— 不属于该产品定位。  
脚注见文末；竞品功能以官方文档为准。

| 维度 | **ZaoBot（本项目）** | **1Panel** | **宝塔（bt.cn）** |
|---|---|---|---|
| 产品定位 | 单机运维 + Agent，安全/审计边界优先 | 现代化开源 Linux 面板 + AI 管理平台 | Linux/Windows 商业建站运维面板 |
| 开源/许可 | Cargo 标 **MIT**；根目录暂缺 LICENSE | **GPL-3.0**；专业版/企业版商业授权 | 免费版 + 商业插件/服务；核心源码未公开（以官网许可为准） |
| 宿主系统 | Debian 12/13、Ubuntu 22.04/24.04、RHEL 9 / Rocky 9 / Alma 9 / CentOS Stream 9 / Fedora；x86_64 | Linux（具体发行版以官方安装文档为准） | **Linux + Windows** |
| 安装/运行依赖 | **离线单二进制 + SQLite**；不依赖 Node/Python/nginx；systemd | 一键脚本/在线安装；应用主要跑在 Docker | 一键脚本 + LAMP/LNMP；Python/面板与宿主服务 |
| 建站类型 | 静态/HTML、反代、PHP；Node/Java/Go/Python 未上线 | 网站管理、WordPress/Halo 一键部署、运行环境 | LAMP/LNMP、WordPress/ThinkPHP/Halo、Java 等 100+ 能力 |
| Web 服务器 | 自管 nginx + 宿主站点导入 | OpenResty/Nginx | Nginx/Apache |
| SSL | ✅ 上传/引用宿主证书、ACME HTTP-01；面板签发证书到期前 30 天自动续期并 reload；无 DNS-01/通配符 | 证书申请/上传/自动续期 | 证书申请/上传/自动续期 |
| PHP | Debian SURY 8.1–8.5、RHEL 发行版；**扩展只读诊断** | 多版本/运行环境管理 | 多版本/扩展管理 |
| 数据库（内置） | MySQL/MariaDB、PostgreSQL；建库/用户/授权/备份/恢复/校验/诊断 | MySQL/PostgreSQL 等（以版本为准）；专业版支持主从复制 | MySQL/MariaDB 等；PG/Redis/Mongo 以插件/版本为准 |
| 数据库来源/应用绑定 | **✅ 本机/Docker/远程统一来源；Docker PG 自动纳管；绑定站点/应用/手动；删除守卫** | ◐ 应用商店/数据库管理，未见同等的来源绑定模型 | ◐ 插件/应用部署层面支持，未形成统一来源/绑定 |
| Redis/MongoDB 管理 | ◐ Docker Redis/Mongo 来源 + 只读诊断 + ACL/数据库用户管理（固定只读/读写模板，口令仅 stdin；无备份/键浏览/远程） | ◐ 以版本/应用商店为准 | ◐ 以插件/版本为准 |
| 任意 SQL | ❌ 不提供（固定参数剧本） | ✅ 数据库管理/终端 | ✅ 数据库管理/终端 |
| Docker/Compose | ✅ 容器/镜像/卷/网络/Compose；外部项目原地启停/拉取；容器终端 | ✅ | ✅ |
| 容器构建/推送/多机/Swarm | ❌ 不做 | ◐ 以版本为准 | ◐ 以版本/插件为准 |
| 文件管理/编辑器 | ✅ 资源管理器、CodeMirror/Shiki/WASM、上传/压缩/权限/历史 | ✅ | ✅（含 FTP） |
| 终端 | ✅ 宿主 + 容器终端 | ✅ | ✅ |
| 计划任务/Cron | ✅ 固定 systemd timer 的站点/DB 备份（C43 工作区，1.10.23 未发布）；❌ 任意命令/云任务 | ✅ 计划任务 | ✅ 计划任务 |
| 备份/恢复 | ✅ 站点/数据库/面板备份；面板备份加密；每站/每库保留 10 份；✅ 定时站点/DB 备份（C43 工作区，未发布）；❌ 异地/云 | ✅ 一键备份、云存储、计划备份 | ✅ 备份/云备份/计划任务（含商业能力） |
| 系统防火墙 | ✅ ufw/firewalld；nftables/DOCKER-USER 只读 | ✅ 防火墙 | ✅ 防火墙 |
| WAF | ✅ 原生 nginx WAF；❌ POST body/JS 挑战 | ◐ 专业版 WAF | ◐ 商业 WAF/防篡改/PHP 安全/入侵防御 |
| SSH 安全 | ✅ 端口/加固/公钥/封禁/踢出/fail2ban | ✅ SSH 管理 | ✅ SSH 管理/终端 |
| 访问控制 | ✅ TLS、TOTP、会话、IP 白名单 | ✅ | ✅ |
| 监控/告警 | ✅ 指标/磁盘 SMART/告警（**仅 Webhook**）/日志/审计 | ✅ 监控；告警渠道专业版更丰富 | ✅ 监控/告警（商业插件更丰富） |
| AI/Agent | ✅ 22 工具、read/plan/auto/bypass、剧本执行、审计；无公开 MCP | ✅ AI 门户/网关/智能体/MCP；社区版有数量限制 | ✅ AI 助手/Skills/MCP；部分能力商业版 |
| 多用户/RBAC | ❌ 单管理员 | ◐ 专业版/企业版（公开对比页未明确列出用户/RBAC，需以官方为准） | ◐ 商业版/插件（公开页未明确列出，需以官方为准） |
| 多机/HA | ❌ 单机 | ◐ 专业版多机管理 | ◐ 堡塔多机管理（独立商业产品） |
| 应用商店/插件 | ◐ 4 个精选 App；无插件市场 | ✅ 应用商店（专业版应用更多） | ✅ 应用商店/插件市场（100+ 能力） |
| 公开 API/CLI/MCP | ◐ 内部 HTTP API + `zaobot` CLI；C45 API Key + C46 MCP Server + C47 OpenAPI 3.1 | ✅ MCP；API 以官方为准 | ✅ API/MCP |
| 在线升级 | ❌ 离线包 | ✅ | ✅ |
| 移动端 | ❌ 响应式 Web | ◐ 专业版 App | ◐ 以官网/商业版为准 |
| Windows 宿主 | ❌ | ❌ | ✅ |
| 资源占用 | **不作为设计目标**：当前单二进制 ~17MB；安全优先，可接受 OpenResty/WAF/Redis/Mongo/MCP 等服务与资源开销 | 中高：面板 + Docker/应用 | 中高：面板 + LNMP/应用 |
| 社区/成熟度 | 早期自用项目，1.0.0 于 2026-11-24；无公开仓库/社区数据 | 37.6k GitHub stars（2026-12-08），v2.5.1 | 官网宣称 2000 万+ 安装、300 万+ 注册用户、10 年+ |

> 说明：1Panel 的社区版/专业版/企业版差异较大；表中“◐ 专业版/企业版”表示公开版本对比页列出的能力，具体以购买版本为准。宝塔的 WAF、防篡改、PHP 安全、入侵防御、多机管理等是独立商业产品/插件，不等同于免费版内置能力。  
> **ZaoBot 列为 1.10.23 现状**；2026-12-08 要求补齐的 OpenResty/Nginx、SSL 自动续期、PHP 扩展、主从复制、Redis/Mongo、DB 终端、计划任务、云/计划备份、增强 WAF、MCP/API、应用商店双模式见 §6，不代表已经实现。  
> ZaoBot 的“数据库来源/应用绑定”是当前差异点，但只覆盖 PostgreSQL/MySQL；Redis/MongoDB 管理、自动依赖注入仍在路线图 Phase 2/3。

---

## 3. 与 PaaS / 系统控制台对比（扩展参考）

| 维度 | **Coolify** | **Dokploy** | **Cockpit** | **Portainer** |
|---|---|---|---|---|
| 定位 | 自托管 PaaS（Vercel/Heroku 替代） | 自托管 PaaS + AI/团队 | Linux 系统 Web 控制台 | Docker/K8s 管理 |
| 许可 | Apache-2.0 | GitHub 标注 Other（源码可见，以仓库为准） | 开源（发行版集成） | zlib |
| 部署方式 | Docker；SSH 管理多服务器 | Docker；多服务器/集群 | 发行版包，直接管理本机 | 容器/Agent |
| 应用部署 | Git/GitHub/GitLab/Gitea、Dockerfile、Compose、Railpack | Git、Dockerfile、Nixpacks/Railpack、Compose、700+ 模板 | ❌ | 容器/Stack/K8s |
| 网站/域名/HTTPS | 域名 + 自动 HTTPS + Traefik | 域名 + Let's Encrypt + Traefik | ❌ | ❌ |
| 数据库 | 部署 Postgres/Mongo/Redis 等服务 | 部署 PG/MySQL/MariaDB/Mongo/Redis/libSQL | ❌ | 部署容器，非 DB 管理 |
| 备份/计划任务 | ✅ 计划备份/任务、S3 等 | ✅ 计划备份到 S3、计划任务 | ❌/系统层 | ❌ |
| 多机/HA | ✅ 多服务器 | ✅ 多服务器、Swarm/HA | 每台实例 | K8s/多环境 |
| 团队/RBAC | ✅ Teams/权限 | ✅ 组织/角色 | OS 用户 | ✅ RBAC/Teams |
| AI/MCP | ✅ API/CLI/MCP | ✅ AI 助手/MCP/API/CLI/SDK | ❌ | ✅ API |
| WAF/主机安全 | ❌ 无传统 WAF；基本认证/中间件 | ◐ Fail2ban/SSH 加固；Traefik 中间件 | ❌ | ❌（K8s 策略另计） |
| 主机系统管理 | ❌ 主要管应用/容器 | ◐ 服务器/容器运维 | ✅ systemd/存储/网络/日志/终端/Podman | ❌ 只做容器/K8s |
| 容器终端 | ✅ Web terminal | ✅ Web terminal | ✅ 终端 | ✅ Console |
| 最适合 | 团队 Git 部署、PaaS 工作流 | 团队 PaaS/AI/MCP、模板生态 | 单机 Linux 系统管理 | Docker/K8s 运维 |

> Coolify/Dokploy 与传统“服务器面板”不是同一类产品：它们以应用/容器为部署单元，不管理宿主 LNMP 站点、系统服务、WAF；Cockpit/Portainer 也不是网站/数据库面板。把它们放在同一张表里逐项比较会失真，因此单列。

---

## 4. ZaoBot 的优势与短板

### 4.1 优势

1. **当前形态：单二进制、离线、低依赖**：Rust + SQLite + 内嵌前端，~17MB 二进制；不需要 Node/Python/nginx 才能启动；适合内网、离线、RHEL 9 / glibc 2.34 环境。**按 2026-12-08 方向这不是产品目标**：安全/功能优先，可拆分 OpenResty/WAF/Redis/Mongo/MCP 等服务，资源占用不作为约束。
2. **安全边界清晰**：Agent 只有 22 个工具，写操作只走剧本；危险操作再认证；敏感路径写 token；审计/运行记录完整；WAF/防火墙/SSH 写操作可回滚；文件读取有凭据拒绝清单。
3. **安全中心闭环**：WAF + ufw/firewalld + SSH 加固/封禁/踢出 + fail2ban + 安全体检（cron、SSH 密钥、SUID/SGID、文件权限）+ TLS/TOTP/会话/IP 白名单，单机安全运维覆盖度高。
4. **数据库来源/绑定**：本机/远程/Docker PostgreSQL 统一来源；Docker PG 自动纳管；站点/应用/手动绑定；删除守卫；这是 1Panel/宝塔当前没有等价物的地方。
5. **RHEL 兼容基线**：官方包在 ubi9（glibc 2.34）构建，RHEL 9 / Rocky 9 / Alma 9 无 GLIBC 2.39 警告；六系统矩阵覆盖。
6. **可测/可审计的工程化**：3243 Rust 测试、2200+ 前端用例、RHEL 冒烟、六系统矩阵、26 段真实冒烟；发布包 MANIFEST/SHA256SUMS/离线校验。
7. **MIT 许可**（Cargo 声明）比 1Panel 的 GPL-3.0 更宽松；但根目录尚未放 LICENSE 文件。

### 4.2 短板

> 以下为 1.10.23 现状差距；用户 2026-12-08 已要求补齐，目标见 §6。

1. **生态与功能广度**：App Store 有 5 个应用；没有插件市场、没有 Node/Java/Go/Python 站点 kind、没有 FTP/邮件/DNS、Redis/MongoDB 目前覆盖 Docker 应用的只读诊断与固定模板用户管理（无备份/键浏览/远程）。
2. **计划任务/备份**：C43 工作区已有固定 systemd timer 的站点/DB 备份计划（待发布）；仍只有本机备份，没有 S3/SFTP/WebDAV；这是与 1Panel/宝塔最大的日常运维差距之一。
3. **多用户/多机/HA**：单管理员、单机；没有 RBAC、团队、租户、多机、集群、SLA；不适合团队协作或大规模环境。
4. **在线升级/移动端/i18n**：离线包升级；仅中文 UI；仅响应式 Web，无 App。
5. **平台限制**：仅 Linux amd64；不支持 Windows 宿主/ARM；RHEL 真机四项（SELinux Enforcing 建站、firewalld、AppStream nginx、dnf 运行时）仍需订阅机验证。
6. **WAF 深度**：不检查 POST body、不做 JS/验证码挑战；DOCKER-USER/ nftables 只读，Docker 发布端口仍可能绕过系统防火墙。
7. **公开接口/生态**：C45 API Key + C46 MCP Server + C47 OpenAPI 3.1 已落地；仍无 SSE MCP、IP allowlist/限流；Agent 仍是内置对话，不是完整的 MCP 工具生态。
8. **工程/文档入口**：根目录没有 README/LICENSE，仓库不是 git；对外分发、协作、许可证合规需要先补齐。

### 4.3 适用场景

- **当前适合 ZaoBot**：单台 Linux 服务器、root 管理员、重视安全/审计/可回滚、需要离线或 RHEL 9 兼容、希望用 Agent 但不愿把任意 shell 交给模型、需要 WAF/防火墙/SSH/数据库一体化但不需要插件市场。**目标扩展后（§6）**也覆盖需要计划任务、云备份、Redis/Mongo、DB 终端、OpenResty/WAF、MCP/API 的单机用户；仍不以多租户/多机/HA 为首要目标。
- **适合 1Panel**：想要开源、现代 UI、应用商店、计划任务、云备份、AI/MCP，且能接受 GPL-3.0 与专业版付费能力边界。
- **适合宝塔**：Linux/Windows 混合、LAMP/LNMP、FTP、商业 WAF/防篡改/多机管理、中文生态与付费支持。
- **适合 Coolify/Dokploy**：团队 Git 部署/PaaS、应用与数据库容器、多机/HA/S3 备份、API/MCP。
- **适合 Cockpit/Portainer**：系统控制台或容器/K8s 管理，而不是网站运维面板。

---

## 5. 若要正面竞争 1Panel/宝塔，建议补齐的顺序

> 2026-12-08 方向补充后，建议按 §6.7 的 P0/P1/P2 顺序执行；本节保留早期“补差距”视角。

1. **计划任务 + 定时备份/保留策略**：这是宝塔/1Panel 用户最常用的日常能力；需在 ADR-028 的“不启动进程内 scheduler”前提下，用固定 systemd timer 或受控任务模型重新设计，不能直接恢复旧 scheduler。
2. **多用户/RBAC/审计归属**：至少支持只读/运维/管理员角色与操作归属；否则无法团队使用。
3. **异地/云备份**：S3/SFTP/WebDAV 目标、凭证加密、失败重试、保留策略。
4. **应用商店/运行时生态**：更多精选应用、版本目录、依赖声明、数据库自动注入（ADR-041 Phase 3）；Node/Java/Go/Python 站点类型。
5. **Redis/MongoDB**：Docker 来源的只读诊断与 ACL/用户管理已实现（ADR-047/048）；备份/恢复、键/文档浏览、远程/宿主手工来源与应用绑定仍未提供。
6. **在线升级/签名校验**：离线包仍是基线，但需一条可信的在线更新通道。
7. **WAF 深化**：OpenResty/Lua 的 body/JS 挑战；DOCKER-USER 受控写规则（需单独 ADR）。
8. **多机/HA/移动端/i18n**：属于产品路线选择，不是单点补丁；需明确是否进入范围。
9. **工程收口**：根 README、LICENSE、公开仓库/发布页、版本支持矩阵、贡献指南。

---

## 6. 目标能力补强（2026-12-08 方向）

### 6.0 设计原则调整

- **安全优先于资源占用**：不再以“最低内存、单二进制、~17MB”为设计目标。允许引入 OpenResty、WAF 引擎、CrowdSec、Redis/Mongo 客户端、备份代理、MCP 服务等；用 systemd/容器隔离、最小权限、资源限制、签名校验、审计与回滚控制新增攻击面。
- **写能力仍只走剧本/受控 API**：新增计划任务、DB 终端、MCP/API、系统级应用安装，不得给 Agent 任意 shell/任意 SQL/任意文件写；危险操作保留再认证、审批、审计、预检与回滚。
- **许可证边界**：ZaoBot Cargo 标 MIT。引入 GPL/AGPL 项目（SafeLine、BunkerWeb、1Panel MCP 等）时只做独立进程/可选外部服务，不链接/复制进 MIT 二进制；分发前做法务确认。

### 6.1 目标能力清单

| # | 能力 | 当前 1.10.23 | 目标 | 关键安全/架构约束 | 建议优先级 |
|---|---|---|---|---|---|
| 1 | **Web 服务器 OpenResty/Nginx** | 只管理 Nginx + 宿主站点导入 | 可选 OpenResty 或 Nginx；OpenResty 用于 Lua/请求体检查/限流，Nginx 保留默认与回退 | 配置生成保持站点兼容；不开放任意 Lua 注入；切换前备份/`nginx -t`/失败回滚；系统包受控安装 | P1 |
| 2 | **SSL 证书申请/上传/自动续期** | **已具备**：ACME HTTP-01 签发、到期前 30 天自动续期并 reload（维护任务）、手动“现在续期”、上传/引用宿主证书 | 补续期状态/失败告警、更多 CA/验证方式（DNS-01/通配符后置） | 续期前 `nginx -t`；失败不替换现有证书；私钥 0600；不默认接管用户自定义 certbot 配置 | 已具备，补可见性/告警 |
| 3 | **PHP 多版本/运行环境/扩展管理** | Debian SURY 8.1–8.5、RHEL 发行版；**C44 工作区**新增固定目录扩展安装/启用/停用/卸载（Debian/Ubuntu），RHEL 只读 | 运行环境安装/切换；扩展目录扩容；依赖/版本冲突提示；RHEL 扩展后续单独设计 | 固定包名/仓库（SURY/EPEL/发行版）；`apt` 受控安装；FPM reload；再认证；扩展白名单；不 PECL/不加仓库/不 purge/不 autoremove | P0（首批已实现，待发布） |
| 4 | **数据库主从复制** | 未提供 | MySQL/MariaDB、PostgreSQL 主从复制配置、状态监控、延迟/错误告警；不自动故障切换 | 需单独 ADR；拓扑/凭据/网络/TLS；变更前备份；禁止自动 failover；复制账号最小权限；RPO/RTO 明示 | P2 |
| 5 | **Redis / MongoDB 管理** | **C49 工作区**：MongoDB 8.0 App Store + Docker Redis/Mongo 来源 + 只读诊断 + ACL/Mongo 用户管理（固定只读/读写模板、dry-run + 再认证、删除逐字确认）；无备份/键浏览/远程/宿主手工 | 本机/Docker/远程来源、逻辑库/DB、应用绑定、受控备份/恢复 | 口令 stdin、固定命令、无任意查询/键浏览；写操作需 Phase 2 ADR；只读诊断优先 | P1（只读+用户管理已实现，备份/远程待做） |
| 6 | **数据库管理/终端** | 固定参数剧本（建库/用户/授权/备份/恢复/诊断），无任意 SQL | Web SQL 终端/查询控制台（MySQL/PG），支持只读查询、受控写、结果导出、历史 | 修订 ADR-018：再认证、只读默认、语句分类、超时/行数上限、事务、审计（敏感值脱敏）；DDL/DML 需显式模式；Agent 仍无任意 SQL 工具 | P1 |
| 7 | **计划任务/Cron** | C43 工作区：固定 `zaobot-jobs.timer` + `SIGUSR1` 单次 tick；仅 `site_backup`/`db_dump`；前端计划任务页签 | 更多固定任务目录（证书续期、清理、校验、更新检查）+ 可选受控 playbook 任务；systemd timer 调度 | 不恢复进程内 scheduler（ADR-028/042）；任务类型/参数白名单；不开放任意 shell；错过/重叠/重试策略；审计与运行记录 | P0（首批已实现） |
| 8 | **一键/云/计划备份** | 本机站点/DB/面板备份，加密，保留 10 份；无计划/云 | 一键备份；S3/SFTP/WebDAV 目标；计划备份/保留策略；加密、校验、恢复演练、失败告警 | 凭据加密（master.key/独立封装）；客户端加密；带宽/并发限制；失败重试；恢复必须停机/确认；云目标 SSRF 防护 | P0 |
| 9 | **WAF 增强** | 原生 nginx 规则；无 POST body/JS 挑战 | 请求体检查、OWASP CRS/规则包、Bot/CC、误报豁免、审计与回滚；可选独立 WAF 服务 | 见 §6.2；GPL/AGPL 只做独立服务；不把规则引擎直接链入 MIT 二进制；性能/误报压测；配置回滚 | P1 |
| 10 | **AI/Agent 增强** | 22 工具、四种权限、无公开 MCP | MCP Server/Client、工具 scope/审批、更多运维工具、外部 Agent 调用；保留剧本执行与审计 | 见 §6.3；MCP 工具只映射只读工具/剧本；API Key scope/审批/审计；禁止任意 shell；危险操作人审 | P1 |
| 11 | **应用商店/插件：系统级+Docker** | 5 个 Docker 应用 + 运行时安装；catalog 静态 | 应用 manifest 支持 `system`/`docker` 变体；系统包（apt/dnf）与 Compose 双模式；依赖声明（DB/Redis）、版本锁定、安装/卸载隔离 | 系统级安装受 ADR-021 包白名单约束；签名/校验和；卸载不影响其他项目；Docker 与系统来源统一进数据库来源模型 | P1 |
| 12 | **公开 API/CLI/MCP** | **C45/C46/C47 工作区**：API Key + scope + MCP Server + 公开 OpenAPI 3.1（`/api/openapi.json`）；无 CLI 子命令 | CLI 子命令、更多受控工具/scope、SSE/会话、IP allowlist/限流 | Key 哈希、scope 最小化、审计；OpenAPI 只描述 API Key 面并做防漂移测试；MCP 只映射固定工具；不提供任意 shell/HTTP/SQL/文件 | P0（首批已实现，待发布） |
| 13 | **资源策略** | 单二进制/SQLite，~17MB | **不以最低占用为目标**；安全、隔离、可审计优先；可拆分服务 | systemd unit/容器隔离、capability 最小化、资源限制、签名包/校验、日志与告警；避免无必要的攻击面，但不以体积牺牲安全 | 原则 |

> 优先级是建议顺序，不是对用户需求的删减；所有项目都需要立项 ADR、威胁建模和验收门禁。

### 6.2 WAF 增强：GitHub 方案调研

| 项目 | Stars（2026-12-08） | License | 定位/可借鉴点 | 结论 |
|---|---:|---|---|---|
| [chaitin/SafeLine](https://github.com/chaitin/SafeLine) | 23.6k | GPL-3.0 | 独立 WAF/反向代理，规则/UI/报表成熟 | 能力强，但 GPL-3.0；**只宜作为可选外部服务**，不嵌入 MIT 二进制 |
| [corazawaf/coraza](https://github.com/corazawaf/coraza) | 4.1k | Apache-2.0 | Go 的 ModSecurity 兼容 WAF 库 | 许可证友好，但无原生 Nginx 连接器；适合 Go sidecar/Caddy，非首选 |
| [owasp-modsecurity/ModSecurity](https://github.com/owasp-modsecurity/ModSecurity) | 9.9k | Apache-2.0 | 成熟 WAF 引擎 + OWASP CRS，可做请求体检查 | **首选候选**；需评估 Nginx/OpenResty 连接器编译、性能与 CRS 误报 |
| [bunkerity/bunkerweb](https://github.com/bunkerity/bunkerweb) | 11.4k | AGPL-3.0 | 全功能 WAF/反向代理，云原生 | 完整但 AGPL；**可选外部服务**，需法务确认 |
| [crowdsecurity/crowdsec](https://github.com/crowdsecurity/crowdsec) | 16.0k | MIT | IDS/IPS、行为检测、社区 IP 封禁列表 | **强推荐补充**；与 fail2ban/WAF 互补，做自动封禁/威胁情报 |
| [nbs-system/naxsi](https://github.com/nbs-system/naxsi) | 4.8k | GPL-3.0 | Nginx WAF、低规则维护 | 最近提交停留在 2023；**不建议作为新底座** |
| [openresty/openresty](https://github.com/openresty/openresty) | 14.2k | Other（BSD 系，具体以项目为准） | Nginx + LuaJIT，适合 Lua/限流/请求体处理 | **Web 服务器候选**；不开放任意 Lua，只运行面板内置模块 |

**建议路线**：
1. **OpenResty 可选 + ModSecurity v3/OWASP CRS（Apache-2.0）** 做请求体/规则检查；保留现有原生 nginx 规则作为轻量默认与回退。
2. **CrowdSec（MIT）** 做 IP 信誉/自动封禁，与现有 fail2ban/SSH/WAF 日志联动。
3. SafeLine / BunkerWeb 作为**可选外部 WAF/反代**集成（独立容器/进程），避免 GPL/AGPL 与 MIT 二进制的链接问题。
4. NAXSI 停止演进，不作为新底座；Coraza 仅在 Go sidecar/Caddy 方案成立时考虑。
5. 验收：请求体/JSON/form 限制、CRS 调优、误报豁免、审计、配置回滚、性能压测；所有 WAF 规则变更可回滚。

### 6.3 AI/Agent 增强：GitHub 方案调研

| 项目 | Stars（2026-12-08） | License | 用途/结论 |
|---|---:|---|---|
| [modelcontextprotocol/rust-sdk](https://github.com/modelcontextprotocol/rust-sdk) | 4.2k | Other（NOASSERTION） | 官方 Rust MCP SDK，活跃；用于 ZaoBot MCP Server/Client |
| [1Panel-dev/mcp-1panel](https://github.com/1Panel-dev/mcp-1panel) | 172 | GPL-3.0 | 1Panel MCP 实现，**只做设计参考**，不复制 GPL 代码 |
| [langchain-ai/langgraph](https://github.com/langchain-ai/langgraph) | 46.0k | MIT | Python 智能体编排；Rust 核心不需要引入，借鉴审批/工作流设计 |

**建议路线**：
1. 用官方 Rust MCP SDK 提供 **`zaobot mcp serve`**（stdio/HTTP）：只暴露只读工具与受控 `run_playbook`；工具带 scope/描述，危险剧本要求人类审批或 API Key 高权限。
2. API Key + scope + 审计/限流；默认只读，写操作 scope 显式授予；不提供任意 shell/任意 SQL 工具。
3. Agent 增加工具 scope/审批、执行前 dry-run、结果脱敏、模型路由；保留现有 read/plan/auto/bypass。
4. 外部 Agent（Claude/Cursor/Codex 等）通过 MCP 调用 ZaoBot；不把模型密钥/主机凭据暴露给外部。
5. 1Panel MCP 仅参考工具命名/审批模式；LangGraph 仅在需要复杂多步编排时评估，不作为 Rust 依赖。

### 6.4 应用商店：系统级 + Docker 双模式

- Manifest 增加 `variants`/`install_mode`：同一应用可提供 `system`（apt/dnf 固定包 + systemd）与 `docker`（Compose）两种安装方式。
- 系统级安装必须受 ADR-021 包白名单/版本锁定/签名校验约束；Docker 侧沿用 Compose 渲染与安全复检。
- 应用声明依赖（数据库/Redis/端口/卷）、版本、健康检查、升级/卸载脚本；数据库依赖可走 ADR-041 的自动建库/绑定（Phase 3）。
- 卸载隔离：系统级只移除自己安装的包/单元，Docker 只删自己的容器/卷；不影响其他项目。
- 首批候选：Nginx/OpenResty、PHP、Redis、PostgreSQL/MySQL（系统 vs Docker）、常见建站应用。

### 6.5 公开 API / CLI / MCP

- API Key：**C45 已实现**哈希存储、`read`/`backups` scope、有效期/撤销、审计；**C46 MCP Server**；**C47 OpenAPI 3.1**（`GET /api/openapi.json`，公开只读，只描述 API Key 面）。IP 白名单、限流、更多 scope/tool 待做。
- OpenAPI 3.1 文档（C47，`GET /api/openapi.json`）+ `zaobot` CLI 子命令（jobs/backup/db/sites/agent）；MCP Server（C46）作为一层适配，不绕过现有鉴权/剧本/审计。
- 默认只读；首批写操作只有站点备份/数据库导出；更多写操作要求 scope + 再认证或审批；外部 Agent 不得获得任意 shell/任意 SQL。
- 审计记录调用者（API Key/用户名）、来源 IP、工具/剧本、脱敏参数、结果状态。

### 6.6 资源与安全策略

- **不以最低内存/单二进制为目标**：允许 OpenResty、WAF、CrowdSec、Redis/Mongo 客户端、备份代理、MCP 服务等额外进程；用 systemd/容器隔离、资源限制、capability 最小化、只读文件系统（可行时）、签名包/校验。
- 每个新增服务必须有：威胁模型、默认关闭/显式启用、监听回环/最小暴露、凭据加密、审计、失败回滚、升级/卸载清理。
- 继续避免无必要功能；安全优先不等于扩大攻击面。

### 6.7 建议落地顺序与所需 ADR

- **P0**：计划任务/固定 systemd timer（C43）+ 云/异地备份 + PHP 扩展管理（C44）+ 公开 API Key（C45）+ MCP Server（C46）+ OpenAPI（C47）；SSL 自动续期已具备，只补状态/失败告警。
- **P1**：OpenResty/Nginx 选择 + WAF（ModSecurity/CRS + CrowdSec）+ Redis/Mongo + DB 终端 + 应用商店双模式 + AI/MCP 工具扩展。
- **P2**：数据库主从复制、多用户/RBAC、多机/HA、移动端/i18n、Node/Java/Go/Python 站点类型。
- **已落地 ADR**：ADR-042 计划任务与定时备份、ADR-043 PHP 扩展管理、ADR-044 公开 API Key 与作用域、ADR-045 MCP Server、ADR-046 OpenAPI 文档、ADR-047 Redis/Mongo Phase 1（Docker + 只读诊断）。**待建**：数据库终端/任意 SQL（修订 ADR-018）、OpenResty/WAF 与许可证、更多 MCP 工具/CLI 子命令、云备份目标与凭据、应用商店系统级/Docker 双模式、Redis/Mongo Phase 2（ACL/备份/远程）；主从复制单独 ADR。

---

## 7. 来源与口径

- ZaoBot：本仓库 `docs/使用手册.md`、`docs/安全中心.md`、`docs/安装与升级.md`、`docs/ADR-001`～`ADR-041`、`crates/`、`web-next/`；版本 1.10.23；测试服务器部署与 E2E 记录在 `docs/交接-下一次会话.md`、`dist/verify/r-64/`。
- 1Panel：<https://github.com/1Panel-dev/1Panel>（README、GPL-3.0、v2.5.1、约 37.6k stars，2026-12-08）；<https://1panel.cn/versions.html>（社区版/专业版/企业版功能对比）。
- 宝塔：<https://www.bt.cn/>（Linux/Windows、LAMP/LNMP、WAF/防篡改/PHP 安全/入侵防御、AI/Skills/MCP、多机管理、2000 万+ 安装等官网表述）；<https://www.aapanel.com/>（国际版）。
- Coolify：<https://github.com/coollabsio/coolify>（README、Apache-2.0、约 68k stars，2026-12-08）。
- Dokploy：<https://github.com/Dokploy/dokploy>（README、GitHub 标注 Other、约 39k stars，2026-12-08）。
- Cockpit：<https://github.com/cockpit-project/cockpit>（约 15.5k stars，2026-12-08）。
- Portainer：<https://github.com/portainer/portainer>（zlib、约 39k stars，2026-12-08）。
- WAF 调研（Stars/License 均为 2026-12-08 快照）：[SafeLine](https://github.com/chaitin/SafeLine) 23.6k/GPL-3.0；[Coraza](https://github.com/corazawaf/coraza) 4.1k/Apache-2.0；[ModSecurity](https://github.com/owasp-modsecurity/ModSecurity) 9.9k/Apache-2.0；[BunkerWeb](https://github.com/bunkerity/bunkerweb) 11.4k/AGPL-3.0；[CrowdSec](https://github.com/crowdsecurity/crowdsec) 16.0k/MIT；[NAXSI](https://github.com/nbs-system/naxsi) 4.8k/GPL-3.0；[OpenResty](https://github.com/openresty/openresty) 14.2k/Other（BSD 系，具体以项目为准）。
- AI/Agent 调研（2026-12-08 快照）：[MCP Rust SDK](https://github.com/modelcontextprotocol/rust-sdk) 4.2k/Other（NOASSERTION）；[1Panel MCP](https://github.com/1Panel-dev/mcp-1panel) 172/GPL-3.0（仅设计参考）；[LangGraph](https://github.com/langchain-ai/langgraph) 46.0k/MIT。

> 免责声明：竞品功能、版本、价格、Stars 与官网表述会随时间变化；表中“未核实/以版本为准”的项目请在采购或迁移前以官方文档/试用为准。本文不构成对任何产品的安全认证、性能结论或商业建议。
