# Zao Bot 自托管产品与架构调研（2026-12-10）

- 状态：**调研结论；ZAO-01 正在按 ADR-060 实施**
- 方法：核对 Rakazo、OpenClaw 的官方文档与固定提交源码
- 限制：未运行参考项目；仓库事实不等于部署验证；竞品信息会变化
- 产品基线：ADR-059（唯一 Zao Bot，一个 Rust 后端，固定工具/剧本/审批/审计）

## 1. 总结论

调研支持 Zao 的方向：**一个自托管后端、多个持久 Bot、隔离且可检查的记忆、
可恢复的运行记录、受控例行任务，以及共享同一后端的 Web/PC/移动客户端。**

不支持的方向：

- 为 Bot 再建独立 ZaoBot 控制面；
- 主控/被控、常驻被控连接器或节点证书；
- 把 Docker socket、宿主 shell、桌面执行权直接交给 Bot；
- 把插件、技能或记忆当作权限来源；
- 为了“像竞品”提前复制 fleet、Pages、协作 computer 等复杂功能。

## 2. Rakazo：产品模型有价值，computer 模型不可照搬

调研固定提交：`41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee`。

### 已验证的产品事实

- Bot 是持久聚合：owner/space、指令及历史、父子关系、记忆范围、provider/model/
  credential 引用、可选 computer、会话模式。
- Thread、Message、Run、Attempt、Group、Routine、App、Task 是独立持久记录。
- Memory 是带路径、来源与 revision 的文档；`expectedRevision` 防止静默覆盖冲突。
- Routine 已真实实现：cron 数组、时区、一次性计划、激活窗口、去重、退避/暂停、
  模型与上下文选择，以及运行回执。
- “数千集成”主要是通用 connection/provider 抽象与可选外部目录，不是数千原生连接器。
- Page Apps 与 Gmail/Slack 式连接器不是同一类能力。

### Computer 与安全边界

- Docker computer 使用非 root UID/GID、丢弃 capabilities、`no-new-privileges`、
  资源限制和独立网络，有值得借鉴的隔离设计。
- Team Bot 共享同一 OS user、文件、浏览器状态、shell 与 display；共享目录不是安全边界。
- 可信 supervisor 挂载 Docker socket 与数据目录。
- `desktop` provider 直接以宿主 OS user 执行命令。

### 对 Zao 的取舍

借鉴：

- Bot/thread/run 分离；
- 有来源、可修订的记忆；
- 持久例行任务回执与时区语义；
- 凭据引用；
- 明确审批与审计。

不借鉴：

- Docker socket supervisor；
- 共享用户的 Team Computer；
- 宿主桌面直接执行；
- 模型驱动的 Auto approval；
- 任意 stdio MCP；
- fleet/delegation；
- 在核心模型稳定前做 Pages-as-apps；
- 把 PostgreSQL/Prisma/RLS 机械移植到 SQLite。

来源：

- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/packages/db/prisma/schema.prisma#L1343-L1436
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/packages/db/prisma/schema.prisma#L1682-L1755
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/packages/db/prisma/schema.prisma#L2317-L2408
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/packages/adapters/src/memory/memory-context.ts#L9-L125
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/packages/db/prisma/schema.prisma#L2000-L2077
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/packages/core/src/routines/schedule.ts#L442-L513
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/infra/sandboxes/supervisor/src/computer-spec.ts#L727-L790
- https://github.com/elie222/rakazo/blob/41c0a4b0bb055f308f2f65aa8bdf627f4b5407ee/SECURITY.md#L30-L44

## 3. OpenClaw：持久性、来源与信任语义

调研固定提交：`f48309c078ea3cafb4c835d1e6de4dd27fac97b1`；官方文档可能描述更新版本。

### 可复用的不变量

- Agent 是持久配置实体；每个 Agent 有独立 state/agentDir，重复目录被拒绝。
- Session 与 Agent 身份分离；SQLite 保存 session key、transcript generation、parentage、
  ownership、archive/pin 等元数据。
- Memory 有 inspectable 内容与结构化 provenance：owner、agent、untrusted、system；
  interactive、cron、heartbeat、subagent 等来源区分。
- untrusted/system 材料与定时/subagent 输出不能自动提升为持久记忆。
- workspace 明确不是安全边界； remembered approval 明确不是 policy。
- Cron job 持久化，run receipt 记录 job、配置 revision、agent、执行/投递状态与终态；
  部分唯一索引保证同一 store/job 只有一个 running receipt，删除 job 后回执仍保留。
- 执行成功与投递成功分开；中断不宣称 exactly-once；定时权限需捕获并重新验证。
- Skill 只是指导，不授予工具；Plugin 是受信任计算基代码，不进入特权 ZaoBot 进程。
- provider、model、runtime、channel 分离；模型路由支持主模型与有序 fallback。

### 对 Zao 的取舍

借鉴：

- `Bot ≠ conversation ≠ run`；
- 显式 remember/forget 与来源记录；
- 例行任务定义/回执/单次执行claim；
- 执行与投递结果分离；
- provider/model/credential reference 分离；
- 每次运行记录实际模型、策略与工具决策；
- 独立工具、文件、sandbox、elevation 策略层，默认拒绝。

不借鉴：

- Gateway 的 host shell / `system.run`；
- 模型驱动提权；
- Docker socket 便利通道；
- VM 当安全边界；
- 把 Gateway 当敌对多租户隔离；
- 在核心 Bot 模型稳定前建设原生插件加载器。

来源：

- https://github.com/openclaw/openclaw/blob/f48309c078ea3cafb4c835d1e6de4dd27fac97b1/src/config/zod-schema.agents.ts
- https://github.com/openclaw/openclaw/blob/f48309c078ea3cafb4c835d1e6de4dd27fac97b1/src/config/agent-dirs.ts
- https://github.com/openclaw/openclaw/blob/f48309c078ea3cafb4c835d1e6de4dd27fac97b1/src/state/openclaw-agent-schema.sql
- https://docs.openclaw.ai/concepts/memory-architecture
- https://github.com/openclaw/openclaw/blob/f48309c078ea3cafb4c835d1e6de4dd27fac97b1/src/memory/memory-artifact-provenance.ts
- https://docs.openclaw.ai/concepts/memory
- https://docs.openclaw.ai/concepts/agent-workspace
- https://github.com/openclaw/openclaw/blob/f48309c078ea3cafb4c835d1e6de4dd27fac97b1/src/state/openclaw-state-schema.sql
- https://docs.openclaw.ai/automation/cron-jobs/how-it-works
- https://docs.openclaw.ai/automation/cron-jobs/payloads
- https://docs.openclaw.ai/gateway/security/trust-model
- https://docs.openclaw.ai/gateway/sandboxing/what-gets-sandboxed

## 4. 对当前 ZAO-01 的映射

ZAO-01 已包含：

- 持久 Bot；
- Bot 级隔离会话与显式记忆；
- 会话/运行/提案的 Bot 归属；
- 默认 Bot 与旧数据兼容；
- 服务端能力上限与工具分发强制授权；
- 例行任务定义（不执行）。

当前刻意简化：

- 记忆第一版只有人工 CRUD、来源会话与时间戳；不做自动提炼、跨 Bot 共享或向量检索；
- 例行任务只建定义，不实现执行；
- 运行仍沿用现有 SSE，不引入持久事件日志；
- provider 账号保持全局加密，Bot 只保存 provider 引用；
- 不做 fallback、成本账本、设备身份或原生客户端。

后续建议：

1. 为记忆增加 `origin_class`、revision、supersedes 与乐观并发；
2. 为每次 Bot 运行记录策略/模型/工具决策快照；
3. ZAO-02 实现持久 routine receipt、单次执行 claim、时区与投递结果；
4. ZAO-03 实现持久 run/event 游标与设备身份；
5. App/Computer 用显式 grant，不复制高权限 sandbox supervisor。

## 5. 最终判断

Rakazo 与 OpenClaw 都支持“一个后端、多个持久 Bot、多客户端”的产品形态，
但都没有证明可以把高权限 computer 直接交给模型。Zao 的差异化仍应是：
**可审计的固定主机能力 + 持久 Bot 记忆/例行任务 + 自托管多客户端。**

因此继续按 ADR-059/060 推进，不因调研扩大为控制面、节点体系或通用计算机平台。
