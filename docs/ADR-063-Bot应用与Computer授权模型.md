# ADR-063：Bot 应用与 Computer 的显式授权模型

- 日期：2026-12-10
- 状态：**设计草案，待核心 Bot/客户端闭环稳定后实施**
- 关联：ADR-059、ADR-060、ADR-062、ZAO-Bot 领域模型
- 输入：Rakazo/OpenClaw 调研；现有应用商店、Docker、文件与剧本能力

## 1. 目标

每个 Bot 可以有自己的应用与 computer，但“拥有”必须是可检查、可撤销的授权关系，
不是把 root、Docker socket、模型 Key 或密码库内容放进 Bot。

本 ADR 只定义领域边界与安全规则，不一次性实现所有 provider。

## 2. 两类“应用”必须分开

### 2.1 主机托管应用

现有应用商店安装的 Redis、PostgreSQL、Uptime Kuma 等，属于主机资产。

- 安装/卸载/启停继续走现有受控剧本；
- Bot 可以通过显式 grant 读取状态或执行被授权的动作；
- Bot 不能因为“安装了应用”就自动获得其管理凭据；
- 应用删除前检查 Bot grant 与站点引用。

### 2.2 Bot 集成应用

未来连接邮件、聊天渠道、日历、Webhook 等。

- 每个集成有独立 provider/connection id；
- 凭据加密保存，Bot 只持有引用；
- grant 绑定 Bot、集成、允许动作、参数约束与有效期；
- 外部内容是不可信数据，不能提升主机权限；
- 第一版只做内置受控集成，不引入特权插件加载器。

## 3. Computer 是执行环境，不是 root 别名

Computer 类型：

| 类型 | 含义 | 第一版策略 |
|---|---|---|
| `none` | 无独立执行环境 | 默认 |
| `host` | 当前 Zao Bot 宿主 | 仅通过固定工具/剧本，不授予任意 shell |
| `container` | 专用隔离容器 | 后续；非 root、最小 capabilities、有界网络/资源 |
| `remote` | 通过密码库直连的远程机器 | 后续；固定 capability，不建设被控节点 |

明确不做：

- 不把宿主桌面/终端直接作为 Bot computer；
- 不把 Docker socket 交给 Bot；
- 不默认 privileged、宿主网络、敏感目录挂载；
- 不把 VM/容器当作绝对安全边界；
- 不让模型通过 computer 自提权。

## 4. Grant 模型

```text
bot_grants
  id, bot_id, resource_type, resource_id
  capabilities, parameter_policy, expires_at
  granted_by, granted_at, revoked_at, revision
```

规则：

- 默认拒绝；
- grant 必须绑定具体资源与能力，不能使用全局通配符作为默认；
- Bot 只能使用当前有效 grant；
- 资源删除/归档/Bot 归档时 grant 失效；
- 提高能力或扩大参数范围必须重新授权并审计；
- grant 不包含明文 secret，只引用 vault credential；
- 模型不能创建、修改或批准自己的 grant。

有效能力 = 用户会话/设备权限 ∩ Bot 上限 ∩ grant ∩ 具体动作规则。

## 5. App/Computer 的生命周期

- 创建 grant → 可选有效期 → 使用 → 撤销/过期；
- 撤销立即阻止新调用，不自动撤回已经产生的副作用；
- 正在运行的任务是否取消必须明确，不能假装撤销等于回滚；
- 资源迁移/删除时检查引用，不能留下孤儿高权限 grant；
- 所有 grant 变更与使用记录审计，敏感参数脱敏。

## 6. 运行记录

每次 Bot 使用 App/Computer 必须记录：

- Bot、用户/设备、grant id 与 revision；
- App/Computer 类型与资源 id；
- 实际 capability、参数摘要、策略快照；
- 执行状态、结果与错误类型；
- 关联 PlaybookRun/审批（如适用）。

记录用于解释“哪个 Bot 在什么授权下做了什么”，不能只记模型对话。

## 7. 实施顺序

1. ZAO-01 先完成 Bot/会话/记忆/工具授权；
2. ZAO-03 完成持久 run/event 与设备身份；
3. 密码库与远程连接先建立凭据引用；
4. 再实现最小 App grant；
5. Computer 先做 `none`/受控 `host`，独立容器与远程能力后置；
6. 每新增 provider 都需要威胁模型、测试与回滚。

## 8. 验收底线

- 无 grant 的 Bot 不能访问 App/Computer；
- 跨 Bot、跨用户、过期/撤销 grant 均失败关闭；
- 模型不能自授权或读取 secret；
- 删除资源后 grant 不可继续使用；
- 运行记录能还原授权与策略版本；
- 不新增任意 shell、Docker exec、任意 SQL 或文件写工具。
