# Zao Bot 领域模型与归属规则

- 日期：2026-12-10
- 状态：**产品/架构模型；仅 ZAO-01 子集正在实现**
- 关联：ADR-059、ADR-060、ADR-063
- 目的：防止 Bot、记忆、例行任务、应用、computer 与客户端各自实现一套身份/归属。

## 1. 核心实体

| 实体 | 含义 | 关键归属 | 第一版状态 |
|---|---|---|---|
| Bot | 可长期存在的智能体身份 | 用户/空间 | ZAO-01 实现 |
| Conversation | Bot 的一次对话线程 | Bot + 用户 | 现有会话增加 Bot 归属 |
| Message | 对话中的用户/助手内容 | Conversation | 复用现有消息表 |
| Run | 一次模型/工具执行尝试 | Bot + Conversation，可关联剧本运行 | ZAO-01 先保留现有 SSE；持久 run 后续 |
| Memory | 显式保存、跨对话可复用的上下文 | Bot | ZAO-01 实现 |
| Routine | Bot 的例行任务定义 | Bot | ZAO-01 只建定义，ZAO-02 实现执行 |
| App | Bot 可使用的应用/集成 | Bot 或用户共享，需显式授权 | 后续 |
| Computer | Bot 可操作的工作环境/执行目标 | Bot + 用户，需能力约束 | 后续 |
| Device | 访问 Zao Bot 的 PC/手机客户端 | 用户 + 安装 ID | ZAO-03 |
| CredentialRef | 密码库中凭据的引用 | 用户/空间 + 明确授权 | ADR-064 分阶段设计；未实现 |

## 2. 关系

```text
User / Space
  ├─ Bot
  │    ├─ Conversation
  │    │    └─ Message
  │    ├─ Run（可关联 Conversation）
  │    ├─ Memory
  │    ├─ Routine
  │    ├─ AppGrant
  │    └─ ComputerGrant
  ├─ Device
  ├─ ProviderAccount（加密，全局或按 Bot 选择）
  └─ VaultCredential（加密，只向授权执行提供引用）

Client（Web / Desktop / Mobile）
  └─ 使用 User Session 或 Device Credential 访问同一后端
```

## 3. 身份不变量

- Bot 不等于 Conversation；一个 Bot 可以有多个对话线程。
- Conversation 必须属于且只属于一个 Bot；旧数据通过默认 Bot 回填。
- Message 不直接拥有跨 Bot 生命周期；删除 Conversation 级联删除其 Message。
- Run 必须记录发起 Bot；涉及主机写操作时还必须关联 PlaybookRun/审批/审计。
- Memory 属于 Bot，不属于某一次 Conversation；`source_session_id` 只是来源，可空。
- Routine 属于 Bot；Bot 归档/删除时必须停用并明确处理。
- App/Computer 的“可用”是授权关系，不是把 root 或 secret 放进 Bot。
- Device 是客户端身份，不是 Bot；一个 Device 可访问多个被授权的 Bot。
- VaultCredential 是机器连接凭据，不是 Memory；Bot 只能使用凭据引用。

## 4. 生命周期

### Bot

`active → archived`；删除是独立且更严格的行动。

- archived Bot 不能继续对话、创建会话或执行例行任务；
- 历史只读数据按保留策略处理；
- 默认 Bot 不可删除；
- 有会话的 Bot 第一版不可直接删除，先迁移/删除会话；
- 删除只处理 Bot 自己的显式数据，不触碰站点、备份、模型账号或密码库。

### Memory

`create/edit/delete`，第一版无自动抽取。

- 始终带 Bot 归属；
- 编辑不改变来源会话的权威历史；
- 删除不可被模型通过聊天自行完成，除非后续明确授予受控能力；
- 记忆是数据，不是权限。

### Routine

第一版：`definition only / disabled`。

- 可创建、编辑、暂停、删除定义；
- 不注册执行、不发模型请求、不跑剧本；
- ZAO-02 再增加状态机、下一次运行与执行记录。

### App / Computer

后续必须使用 grant 模型：

- `deny` 是默认；
- grant 绑定 Bot、资源、能力范围、参数约束、有效期与审批策略；
- Computer 不自动等于宿主 root 或 Docker socket；
- App 安装/卸载/配置变更仍走现有受控动作与审计。

## 5. 授权模型

有效能力由三层共同决定：

1. 人类管理员配置的 Bot 上限；
2. 当前请求的权限模式；
3. 具体工具/剧本自身的危险、敏感参数与再认证要求。

有效能力 = 三者交集，任何一层拒绝都不能被另一层绕过。

| 能力 | 默认 Bot | 说明 |
|---|---|---|
| 只读工具 | 允许 | 固定工具，参数校验 |
| 创建提案 | 允许 | 必须人类批准，Bot 不能自批 |
| 低风险剧本直执行 | 拒绝 | 管理员显式打开后才可能允许 |
| 危险/敏感/再认证剧本直执行 | 拒绝 | 即使打开，也仍需遵守具体剧本规则 |
| 任意 shell/SQL/文件 | 不存在 | 不为 Bot 新增 |
| 读取模型 Key/密码库 secret | 拒绝 | 只使用后端引用 |

## 6. 客户端视图

Web 当前视图：

- Bot 选择器；
- 当前 Bot 的会话列表；
- 对话/能力/设置/记忆；
- Bot 管理。

未来 PC/移动端：

- 同一 Bot/Conversation/Run 资源；
- 独立 Device 身份；
- 通过游标恢复事件，不复制后端逻辑；
- 本地缓存必须标记 Bot/用户归属，退出或撤销时清理。

## 7. 保留与删除

- Conversation 按现有 Agent 保留策略清理；
- Memory/Routine 不随 Conversation 自动删除；
- Run/审计按既有审计与运行保留策略处理，不因 Bot 删除静默抹掉责任记录；
- Bot 删除必须先处理会话，且保留必要审计关联；
- 任何清理都要可解释、可审计，不能把“删 Bot”做成批量删除主机资产。

## 8. 后续实现顺序

1. ZAO-01：Bot、Conversation 归属、Memory、Routine 定义、Run/Draft 归属；
2. ZAO-02：Routine 执行状态机与白名单任务；
3. ZAO-03：持久 Run/Event、设备身份与可恢复客户端 API；
4. App/Computer grant 与密码库引用（ADR-063/064）；
5. 密码库阶段 A → HTTPS 只读 → SSH 只读 → 获批写操作；
6. 原生客户端与跨机器直连（复用同一后端，不建设被控节点）。
