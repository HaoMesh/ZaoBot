# 自托管 Bot 控制面与主控/被控方向调研

- 日期：2026-12-10
- 状态：**历史调研资料；产品结论与实施顺序已由 ADR-059 修正**
- 当前决策：见 `docs/ADR-059-单一Zao-Bot产品与多客户端方向.md`
- 重要修正：Zao Bot 是唯一产品，ZaoBot 是其 Web 客户端，同时也是服务端和后台管理。
  用户已明确不采用主控/被控体系；跨机器通过密码库保存的连接信息直连，不部署被控连接器。
  本报告余下内容仅为历史调研证据，不再作为产品架构或实施顺序。
- 目标（原始）：评估 ZaoBot 从“Agent 驱动的服务器面板”扩展为“开源、自托管、可操作主机的 Bot 平台”的方向
- 方法：核对 Rakazo 官方 README、文档与关键源码；核对 ZaoBot 现有 crate、安全边界与协议基础；参考 WebSocket/TLS、Cloudflare Tunnel、Tailscale SSH、WireGuard、OAuth Device Flow、SPIFFE 官方资料
- 重要口径：竞品信息会变化；本文是架构调研，不是安全审计或性能基准。Grok Bot 的官方页面本轮无法稳定访问，相关差异主要来自 Rakazo 的对比页，已单独标注。

---

## 1. 结论

**这个方向成立，但不要复刻 Rakazo，也不要让 Bot 直接继承 ZaoBot 的 root 管理 API。**

ZaoBot 的差异化应当是：

> 一个自托管、可持续存在的 Bot 控制面；Bot 能对话、记忆、执行例行任务，并通过受控能力操作一台或多台主机。所有写操作仍经过 ZaoBot 的能力目录、参数校验、审批/再认证、剧本执行与审计。

推荐的最小架构是：

```text
用户 / 聊天入口
       │
       ▼
Bot 运行时（非 root，独立身份）
       │ 只读 + 提案 + 受限低风险执行
       ▼
ZaoBot 控制面（用户、Bot、节点、授权、审批、审计）
       │
       │ 被控主动出站 WSS + 双向 mTLS
       ▼
节点连接器（非 root）
       │ 本机 Unix socket / 受限 RPC
       ▼
本机执行服务（现有 zaobot serve 或受限 helper）
       │
       └─ 固定 capability / 剧本 / 预检 / 审计 / 结果
```

关键原则：

1. **单二进制可以保留，但信任域必须分开。** 同一发布物提供 `serve`、`control`、`node connect` 等角色；Bot、连接器、root 执行器不共享凭证。
2. **Bot 永不直接获得 root、shell、宿主文件 API 或节点私钥。** 模型输出只是意图；执行的是节点本地注册的固定 capability。
3. **先做主控/被控只读闭环，再接 Bot 写操作。** 协议、身份、重连、幂等、撤销比聊天 UI 更难补。
4. **保留内置 Rust Agent 作为默认运行时。** 外部 Agent（pi、Claude Code 等）继续通过 MCP 接入；不把 TypeScript/Node 运行时变成自托管核心的隐性依赖。
5. **远程节点不开放现有文件管理器和宿主终端。** 那些是人管理员的本机高权限通道，不是 Bot capability。

---

## 2. Rakazo 是什么

### 2.1 仓库事实（2026-12-10）

| 项目 | 事实 |
|---|---|
| 仓库 | https://github.com/elie222/rakazo |
| 描述 | “Open-source Grok Bot alternative. Choose your own model and sandbox.” |
| 主语言 | TypeScript |
| 许可证 | Apache-2.0；NOTICE 还保留 OpenMausBot（Apache-2.0）与 hermes-official-plugins（MIT）的归属 |
| 创建时间 | 2026-08-13 |
| 最新发布 | v0.24.0，2026-12-10 |
| Star / Fork | 约 11.5k / 2.1k |
| 活跃度 | 非 archived；2026-12-10 仍有提交与发布；约 317 个开放 PR |
| 官网 | https://rakazo.com |

**判断**：它不是成熟运维产品，而是一个年轻、迭代极快、已有真实社区关注的 Bot 平台。适合研究产品形态与协议思路，不适合把当前实现当作经过验证的安全基线。

### 2.2 产品形态

Rakazo 不是“一个聊天脚本”，而是：

- 持久 Bot：每个 bot 有独立记忆、例行任务、应用和 computer。
- Space：隐私与配置边界。
- Computer：bot 使用的浏览器、终端、文件与桌面环境。
- 客户端：Web、Electron、iOS、Android。
- 模型：自备 Key，支持多家模型与本地模型。
- 自动化：定时、邮件、webhook、消息触发。
- 多 Bot：群聊、@bot、委派、子 agent。
- Pages：bot 生成可查看、分享和继续追问的页面。

### 2.3 技术架构

官方文档明确的主要组件：

```text
Web / Desktop / Mobile
          │
          ▼
API + Graphile Worker + PostgreSQL
          │
          ├─ Pi agent runtime（进程内 SDK）
          ├─ Sandbox provider
          │    ├─ Docker / Kubernetes / Incus / exe.dev / local-vm
          │    └─ E2B / Novita / Daytona / CreateOS / Boat / DigitalOcean …
          └─ Screen proxy / credential proxy / connectors
```

要点：

- 应用服务端不是静态站点，API 与 worker 常驻。
- Pi 适配层直接使用 `@earendil-works/pi-agent-core`，不是节点侧安全代理。
- Computer provider 是统一沙箱契约；Docker supervisor 持有 Docker socket，权限等同宿主机控制权。
- 文档没有描述统一 API gateway，也没有证明应用服务端支持多副本集群；Kubernetes 安装指南不等于 HA。
- 发布镜像默认依赖 Docker Compose；建议 2 vCPU / 4 GB 起。

### 2.4 安全与隔离事实

值得借鉴：

- computer container 是主要安全边界；Team Computer 内部共享 OS user/workspace，不是互不信任进程的隔离边界。
- 每个 computer 使用独立 Docker 网络；受限出站模式尝试阻断私网与云元数据。
- 屏幕 capability 与执行租约分开；control lease 有 bot/user/fence/到期时间。
- 凭据在服务端加密；对象存储中的 bot home 使用独立数据密钥并分段加密。
- 配对设备 token 只存哈希；桌面端优先使用系统钥匙串，Linux 固定密钥降级路径被视为不可用。
- 被控设备客户端是**主动出站 WebSocket**，Bearer 认证，30 秒心跳，全抖动重连。
- 文档与测试明确区分脚本化回放、真实模型、真实沙箱与 live flow；不把单测当真实可靠性证明。

不能照搬或需要警惕：

- `desktop` provider 在生产被拒绝，但桌面应用的“Use this computer”可直接使用主机；官方明确警告共享服务器不要采用。
- Railway provider 文档明确 bot 命令以 root 运行，代理凭据可被 bot 读取；只适合完全可信部署。
- credential proxy 官方明确“不是 egress control”，客户端可绕过；失败时去掉代理继续运行，属于 fail-open。
- Docker supervisor 持有 Docker socket；control plane 与 sandbox supervisor 同机时，失陷半径很大。
- 设备协议使用随机 request id，但没有跨连接单调序号、持久去重表或 0-RTT 防护；源码注释明确“a command is never retried after a lost response”。
- WebSocket 客户端没有检查 `bufferedAmount` 或实现有界出站队列；runner 池准入不等于完整背压。
- 自动审查只根据用户表述与 URL 判断，不能可靠防提示注入；文档自己列出了记忆/技能/重定向等缺口。

**结论**：Rakazo 证明了产品形态有需求，但其“电脑/终端/文件”能力本质上是高权限 sandbox。ZaoBot 若直接照搬，会把现有root 面板的边界一起复制过去。

---

## 3. 与 Grok Bot 的关系

本轮 `x.ai`、`docs.x.ai`、`help.x.com` 对 Grok Bot 的官方信息访问不稳定（403/重定向/未找到稳定官方页）。因此以下只能作为**二手资料**：

Rakazo 的[对比页](https://rakazo.com/grok-bot-alternative/)（页面标注核查日期 2026-11-22）称：

- Grok Bot 是托管产品，源码未公开，不能自托管。
- 运行在 Cursor 位于美国的云电脑。
- 模型由服务自动选择，用户不能指定或排除。
- 提供命名 bot、云电脑、例行任务、审批。
- 桌面/移动端、X Chat、邮件；Team Bots 支持 Slack/Teams。
- Rakazo 的差异是开源、自托管、自选模型与更多聊天入口。

**ZaoBot 不应把“替代 Grok Bot”理解成复制云电脑体验。** ZaoBot 的差异应是：

| 维度 | 通用 Bot / Rakazo | ZaoBot 方向 |
|---|---|---|
| 主要对象 | 对话、记忆、电脑 | 对话 + 可审计的主机能力 |
| 执行方式 | 通用 shell/文件/桌面 | 固定 capability、剧本、预检、审批 |
| 权限模型 | bot/space/computer | 用户/Bot/节点/capability/参数约束 |
| 运维能力 | 通常没有系统级面板 | 站点、SSL、数据库、Docker、安全、备份、监控 |
| 风险姿态 | 高权限 agent | 默认只读+提案，危险操作人批准 |

---

## 4. ZaoBot 现状与可复用基础

### 4.1 已经有的东西

| 能力 | 现状 | 对主控/被控的价值 |
|---|---|---|
| 强类型工具 | `crates/tools`，argv 直传、无 shell 拼接 | 可直接作为只读 capability 基础 |
| 命令执行器 | 超时、进程组 kill、有界输出、`nice` | 节点执行层可复用 |
| 剧本引擎 | 固定动作、参数校验、失败策略、回滚、脱敏 | 写 capability 的执行核心 |
| 审批/再认证 | draft、danger、reauth、confirm_only | 远程审批的语义基础 |
| 运行记录 | `playbook_runs`、状态、报告、SSE、取消 | 任务状态与结果基础 |
| 审计 | 操作、身份、IP、脱敏 detail | 跨节点审计基础 |
| API Key | scope：read/backups/propose/execute | 可演进为 Bot 凭证，但不能直接当节点凭证 |
| MCP | 固定工具、scope 过滤、无任意 shell/SQL/文件 | 外部 Agent 接入面 |
| Agent 会话 | 持久会话、流式事件、取消、预算 | Bot 对话基础 |
| 前端 | 对话、待批准、运行报告、节点状态展示可复用 | 控制面 UI 基础 |

### 4.2 当前缺少的东西

- Bot 实体：身份、指令、记忆范围、模型/预算、允许节点、允许 capability。
- 节点实体：node_id、证书、状态、能力清单、版本、最后心跳、撤销。
- 控制面数据库：节点、Bot、授权、任务、审批摘要、证书轮换记录。
- 跨节点协议：版本协商、序号、幂等、重连、取消、升级、撤销。
- 节点连接器：主动出站、mTLS、本地队列、结果补传。
- 细粒度授权：Bot × 节点 × capability × 参数约束。
- 跨节点审计关联：user → bot → session → proposal → approval → run → node。
- 聊天渠道、记忆检索、例行任务的产品化。

---

## 5. 推荐架构

### 5.1 角色划分

| 角色 | 运行权限 | 职责 | 明确不做 |
|---|---|---|---|
| `zaobot serve` | root（现有本机模式） | 本机管理 UI、文件、终端、宿主运维 | 不默认暴露为远程 Bot API |
| `zaobot control serve` | 非 root 优先 | 用户、Bot、节点目录、授权、审批、任务、审计分发 | 不保存节点私钥；不代理任意 shell |
| `zaobot node pair` | 管理员一次性执行 | 生成/登记节点身份，输出一次性配对材料 | 不把长期 root token 交给 Bot |
| `zaobot node connect` | 非 root | 主动出站、mTLS、心跳、能力上报、队列、结果流 | 不直接执行 root 动作 |
| 本机执行 broker | root 或最小系统权限 | 固定 capability、参数校验、审批摘要复核、剧本执行 | 不提供通用命令 RPC |
| Bot 运行时 | 非 root / 容器 | 对话、模型调用、任务意图、记忆 | 不读 master.key；不访问 Docker socket |

**第一版不必真的拆成多个二进制。** 同一 Rust 发布物增加子命令即可，但代码路径、凭证、systemd 权限必须分离。

### 5.2 控制面与被控的信任边界

```text
Bot 凭证 ≠ 节点证书 ≠ 用户会话 ≠ 本机 root 凭证
```

- Bot 凭证绑定用户/空间、允许节点、允许 capability、预算与过期时间。
- 节点证书证明“这是已登记的节点”，不代表管理员授权。
- 控制面保存节点公钥/证书指纹，不保存节点私钥。
- 节点本地保存控制面 CA 与自己的私钥；私钥权限 0600，最好由系统钥匙串/TPM 保护。
- 本机 broker 只接受固定 capability id + 结构化参数，不接受 shell 字符串、任意 argv 或任意路径。

### 5.3 连接方式

| 方式 | 无公网被控 | 优点 | 代价 | 建议 |
|---|---|---|---|---|
| **WSS 主动出站 + mTLS** | 是 | 只需节点访问控制面 443；易做证书、消息流、重连 | 自己实现序号、幂等、背压 | **默认主通道** |
| WireGuard | 是，UDP 主动建隧道 | 私网、低开销 | 不提供用户身份、审批、审计 | 可选网络层 |
| Tailscale | 是 | 部署快、NAT 穿越成熟 | 外部协调与身份依赖；ACL 与应用授权是两套 | 可选部署模板 |
| SSH `-R` | 是 | 应急、无需新协议 | 多路复用/重连弱、跳板运维 | 仅应急 |
| Cloudflare Tunnel | 是 | 无公网入站 | 代理层限制、空闲 WS、额外信任 | 可选入口，不替代应用协议 |

不要设计成控制面主动连被控端口。控制面只需入站 443，所有节点主动出站。

---

## 6. 安全设计

### 6.1 身份与凭证

- 每节点独立密钥对与 `node_id`，禁止全环境共享 token。
- 节点证书建议 24 小时有效期并每日轮换；轮换有重叠期。
- 双向 mTLS：节点验证控制面，控制面验证节点并绑定已登记 `node_id`。
- 注册、换证、敏感审批使用服务端 nonce + 客户端签名，防止旧签名移植到新会话。
- Bot 使用独立 scoped credential；默认 `read + propose`，`execute` 只给低风险 capability。
- 用户批准危险操作时仍要求登录会话与再认证；Bot 不能自批。

### 6.2 防重放与幂等

- 每个连接会话生成随机 `session_id` 与单调 `seq`；重连后新序号空间。
- 任务使用全局唯一 `task_id`；节点以 `(node_id, task_id)` 唯一约束去重。
- 控制面重发未确认任务，节点返回原任务状态，不创建第二次执行。
- 审批绑定摘要：

```text
approval_digest = hash(
  canonical(task spec) + node_id + capability_id + capability_version +
  normalized_arguments + risk_class + expires_at
)
```

- 执行前重新计算并比对；节点、参数、剧本版本任一变化都必须重新审批。
- TLS 1.3 0-RTT 明确不保证跨连接防重放；写任务禁止使用 0-RTT。

### 6.3 执行与取消

- 协议只传 capability id、版本、结构化参数，不传 shell/可执行路径/任意 argv。
- 节点不知道的 capability 直接拒绝，不能转通用 shell。
- 取消是请求，不是保证；结果区分 `cancelled`、`cancel_pending`、`cancel_too_late`。
- 节点重启后不自动续跑 `running`；报告 `interrupted/unknown`，与 ZaoBot 现有原则一致。
- 控制面不能把“消息已发出”当作“执行成功”。

### 6.4 背压与资源限制

- 限制每节点、每任务、每连接的队列与日志缓冲。
- 日志超限落本地磁盘或截断，并明确标记 `truncated`。
- WebSocket 本身没有应用层 ACK/重试/幂等；axum 默认写入缓冲也不是业务背压。
- 任务准入、并发、超时、输出字节数、CPU/内存预算都要显式限制。
- 节点断线时本地持久化队列；恢复后按 task_id 补传。

### 6.5 撤销与升级

- 撤销后断开现有连接、拒绝新任务、清理在途授权。
- 离线节点恢复后必须先重新登记或续证，不能使用旧凭证直接接回。
- 升级传签名 manifest、artifact digest、目标版本与 drain timeout。
- 先停止接新任务，等待或明确终止活动任务，再切换二进制；失败可回滚。

### 6.6 控制面失陷后的爆炸半径

即使控制面完全失陷，也应尽量只能“提交已定义任务”：

- 不能读取节点私钥或 `master.key`；
- 不能自动执行危险 capability；
- 不能跨节点横向移动；
- 不能绕过节点本地参数校验与审批摘要；
- 不能获得长期 Bot 模型 Key；
- 审计应可导出到控制面之外的追加存储。

**残余风险必须承认**：如果节点执行服务以 root 运行且暴露通用文件写/终端，控制面失陷仍可造成严重影响。因此远程节点不暴露现有文件管理器和宿主终端。

---

## 7. 最小协议

### 7.1 公共信封

```json
{
  "v": 1,
  "type": "task.result",
  "session_id": "s_…",
  "seq": 42,
  "session_epoch": 7,
  "trace_id": "t_…",
  "node_id": "n_…",
  "ts": "2026-12-10T00:00:00Z",
  "body": {}
}
```

### 7.2 消息表

| 消息 | 方向 | 关键字段 | 语义 |
|---|---|---|---|
| `node.hello` | 双→ | node_id、cert_fingerprint、boot_id、protocol_versions | 建连身份与版本协商 |
| `node.capabilities` | 节点→控制面 | capability_id/version、risk、params_schema、limits | 发现真实能力 |
| `node.heartbeat` | 双→ | seq、time、queue_depth、active_runs | 15–30 秒；超时判离线 |
| `task.submit` | 控制面→节点 | task_id、run_id、capability、version、args、approval_ref、digest、deadline | 持久化后发送；同 task_id 幂等 |
| `task.accepted` | 节点→控制面 | task_id、run_id、state | 已落本地队列 |
| `task.started` | 节点→控制面 | task_id、attempt、started_at | 新 attempt 可见 |
| `approval.requested` | 节点/控制面内部 | proposal、digest、risk、expires_at | 创建审批单 |
| `approval.decided` | 控制面→节点 | proposal_id、decision、approver、reauth_method、digest、expires_at | 节点重算摘要 |
| `task.progress` | 节点→控制面 | task_id、seq、step、message | 可丢弃但不得乱序接受 |
| `task.log` | 节点→控制面 | task_id、stream、seq、chunk、truncated | 有界、脱敏、可补传 |
| `task.result` | 节点→控制面 | task_id、status、error_kind、report_ref | 终态，可重发 |
| `task.cancel` | 控制面→节点 | task_id、reason、requested_at | 尽力取消 |
| `task.cancel_ack` | 节点→控制面 | task_id、outcome | too_late 也要明确 |
| `node.upgrade` | 控制面→节点 | from/to、digest、signature、manifest、drain_timeout | 签名验证后排空 |
| `node.upgrade_status` | 节点→控制面 | stage、health、error、rollback_available | 升级状态 |
| `node.revoke` | 控制面→节点 | node_id、reason、epoch | 断开并拒绝新任务 |

### 7.3 首批 capability

只读阶段：

- `host.overview`
- `process.list`
- `service.status`
- `docker.list`
- `site.inspect`
- `database.status`
- `logs.tail`（限定来源与字节数）
- `security.findings`

受控阶段：

- 现有 `site_backup` / `db_dump`
- 明确白名单的低风险剧本
- 危险剧本只创建审批，执行仍复用 ZaoBot 剧本引擎

**不进入远程 capability：** 任意 shell、任意文件写、宿主终端、任意 SQL、任意 Docker exec。

---

## 8. Bot 产品层

### 8.1 Bot 实体

每个 Bot 至少包含：

```text
id / name / avatar / instructions
model provider + model + fallback
budget（步数、token、成本、工具次数）
memory scope
allowed nodes
allowed capabilities
channels
routines
status / created_at / updated_at
```

Bot 不等于一次模型会话；会话是 Bot 的一次对话线程。

### 8.2 记忆与例行任务

- 记忆按 Bot/空间隔离，保存来源；记忆不是权限。
- 外部网页、邮件、聊天内容都视为不可信输入，不能直接提升权限。
- 例行任务复用现有计划任务/执行记录，但必须绑定 Bot、节点、capability 与审批策略。
- 定时提醒可以自动；修改主机状态仍走 capability 与审批。

### 8.3 聊天渠道

建议顺序：

1. Web（现有 ZaoBot UI）
2. Telegram / Slack / Teams
3. 邮件 / webhook
4. 其他渠道按需求添加

渠道适配器只负责“消息进、消息出”，不直接执行主机操作。

### 8.4 外部 Agent

- 默认保留内置 Rust Agent。
- pi、Claude Code 等通过 MCP 接入，使用独立 Bot credential。
- 外部 Agent 默认 `read + propose`；`execute` 只给低风险 capability。
- 不把 Node/TypeScript 运行时作为自托管核心依赖；可选 sidecar 必须非 root、禁内置 shell/文件工具。

---

## 9. 对 ZaoBot 的落地映射

### 9.1 建议的 crate 边界

```text
crates/protocol   共享消息、schema、版本、错误码、审批摘要
crates/control    控制面实体、授权、节点目录、任务状态
crates/node       被控连接器、mTLS、重连、队列、能力上报
crates/bot        Bot 实体、记忆、例行任务、渠道契约（可按阶段拆分）
```

现有 `core/tools/playbook/server/agent` 继续作为执行与对话基础，不重写。

### 9.2 阶段路线

| 阶段 | 目标 | 验收 |
|---|---|---|
| **0：协议与威胁模型** | capability 清单、风险等级、审批摘要、消息 schema、状态机 | 文档 + 协议夹具 + 故障注入测试设计 |
| **1：单节点只读闭环** | `zaobot node connect` 非 root、出站 WSS + mTLS、心跳、只读任务 | FRF 与 139 两台真实节点；断线/重连/重复/撤销测试通过 |
| **2：受控执行与审批** | 低风险直执行；危险 capability 创建审批；审计关联 | 参数/版本变化使审批失效；取消与中断语义正确 |
| **3：Bot 接入** | Bot 独立凭证、默认 read+propose、会话/记忆/例行任务 | Bot 不能自批；不能调用未授权节点/能力 |
| **4：多节点与恢复** | 本地队列、结果补传、批量登记/撤销/轮换 | 节点离线期间任务不丢失、不重复 |
| **5：升级与生态** | 签名升级、灰度、回滚、SPIFFE/SPIRE 按需 | 升级失败可回滚；证书轮换不中断任务 |

### 9.3 建议的第一个实施批次

1. 写 ADR-058：角色、信任边界、capability 清单、审批摘要、协议版本。
2. 新建 `crates/protocol`，只放类型与纯函数，不碰网络与数据库。
3. 实现协议状态机与故障注入测试：重复、乱序、断线、过期、撤销、取消太晚。
4. 实现 `zaobot node connect` 的本地 mock control 闭环，不先做公网。
5. 接真实 WSS + mTLS，在 FRF 与 139 做只读任务。
6. 控制面节点列表展示真实在线状态与能力，不伪造。

**不要先做**：远程文件管理器、远程终端、通用命令 RPC、Bot 默认 root、把现有 API Key 直接当节点 token。

---

## 10. 测试策略

- **协议纯测试**：schema、版本协商、序号、去重、摘要、状态迁移。
- **故障注入**：断线、重复投递、乱序、超时、证书过期、撤销、节点重启、取消太晚。
- **双节点 E2E**：FRF + 139，真实 WSS/mTLS，不依赖公网被控入站。
- **安全负测**：Bot 自批、跨节点、未授权 capability、参数篡改、旧签名重放。
- **资源测试**：日志洪峰、慢消费者、队列上限、节点离线补传。
- **真实 Bot 评测**：确定性副作用优先，LLM judge 只评自然语言，不覆盖缺失产物或禁止副作用。

---

## 11. 待决策问题

1. 控制面部署在哪里？个人 VPS、局域网，还是与某个节点同机？
2. 是否需要多用户/空间，还是先单管理员 + 多 Bot + 多节点？
3. 节点连接器是否必须独立 systemd 服务，还是作为 `zaobot serve` 的可选模块？
4. 是否允许远程节点提供任何文件读取？建议只提供明确白名单的诊断文件。
5. 证书签发：自建 CA 还是引入 SPIRE？小规模先自建 CA。
6. 是否需要移动端/语音/桌面屏幕？这些应后置，不进入主控/被控关键路径。
7. 记忆、会话、审计的保留与删除策略？
8. 远程节点是否允许定时任务？如果允许，必须绑定 capability 与审批策略。

---

## 12. 参考来源（访问日期：2026-12-10）

### Rakazo

- 仓库与 README：https://github.com/elie222/rakazo
- 自托管：https://github.com/elie222/rakazo/blob/main/docs/self-host.md
- Computer runtime：https://github.com/elie222/rakazo/blob/main/docs/computer-runtime.md
- Sandbox providers：https://github.com/elie222/rakazo/blob/main/docs/self-host-sandbox-providers.md
- Docker computers：https://github.com/elie222/rakazo/blob/main/docs/self-host-docker-computers.md
- Credential proxy：https://github.com/elie222/rakazo/blob/main/docs/self-host-credential-proxy.md
- Storage/encryption：https://github.com/elie222/rakazo/blob/main/docs/self-host-storage.md
- Security：https://github.com/elie222/rakazo/blob/main/SECURITY.md
- Product：https://github.com/elie222/rakazo/blob/main/PRODUCT.md
- Vision：https://github.com/elie222/rakazo/blob/main/VISION.md
- Agent verification：https://github.com/elie222/rakazo/blob/main/docs/agent-verification.md
- Grok Bot 对比页（二手）：https://rakazo.com/grok-bot-alternative/
- 设备协议：https://github.com/elie222/rakazo/blob/main/packages/adapters/src/computers/host/user-device-protocol.ts
- 设备客户端：https://github.com/elie222/rakazo/blob/main/packages/adapters/src/devices/transport/user-device-client.ts
- 设备网关：https://github.com/elie222/rakazo/blob/main/packages/adapters/src/computers/host/user-device-gateway.ts

### 协议与网络

- WebSocket RFC 6455：https://www.rfc-editor.org/rfc/rfc6455.html
- TLS 1.3 RFC 8446：https://www.rfc-editor.org/rfc/rfc8446.html
- OAuth Device Flow RFC 8628：https://datatracker.ietf.org/doc/html/rfc8628
- Cloudflare Tunnel：https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/
- Tailscale SSH：https://tailscale.com/kb/1193/tailscale-ssh
- WireGuard：https://www.wireguard.com/quickstart/
- SPIFFE：https://github.com/spiffe/spiffe/blob/main/README.md
- SPIRE：https://github.com/spiffe/spire/blob/main/README.md

### ZaoBot

- `docs/ADR-003-工具层与Agent循环.md`
- `docs/ADR-005-确认门.md`
- `docs/ADR-014-异步执行与进度流.md`
- `docs/ADR-026-危险剧本再认证.md`
- `docs/ADR-028-Agent权限模式与直接执行.md`
- `docs/ADR-044-公开API-Key与作用域.md`
- `docs/ADR-045-MCP-Server.md`
- `docs/ADR-051-外部Agent-MCP提议.md`
- `docs/安全说明.md`
- `crates/tools`、`crates/playbook`、`crates/server/src/run_hub.rs`、`crates/server/src/mcp.rs`
