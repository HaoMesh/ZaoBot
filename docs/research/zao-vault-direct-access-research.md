# Zao Bot 密码库与跨机器直连安全调研（2026-12-10）

- 状态：**调研结论；尚未实现**
- 关联：ADR-059、ADR-060、ADR-063
- 范围：加密存储、凭据引用、Bot grant、SSH/HTTPS 直连、审计与撤销
- 方法：核对现有加密、数据库凭据、命令执行器与 Agent 工具代码；参考官方安全文档
- 限制：未运行参考实现，未连接真实远程机器；设计不等于已完成安全审计。

## 1. 结论

Zao Bot 应主动使用密码库中的连接信息直连其他机器，不建设主控/被控。
最小安全模型是：

- 密文保存密码、Token、私钥与口令；
- 结构化元数据保存地址、端口、用户名、主机公钥指纹、类型与授权；
- Bot 只获得 opaque credential ref 与明确 grant；
- 后端在窄执行器内解密，返回脱敏结构化结果；
- SSH 使用进程内库、固定操作、显式主机密钥确认与有界通道；
- secret 不进入 argv、URL、日志、审计、记忆或模型输入。

专用 Unix 用户只有与后端 grant、最小权限远端账号、secret wrapper、脱敏、主机验证、
有界执行和审计配合时才有意义，不能单独解决 root/提示注入/凭据泄露。

## 2. 现有基础与缺口

### 可复用

- `MasterKey`：32 字节随机密钥、AES-256-GCM、随机 nonce、隐藏 Debug、尽力 zeroize、
  0600 原子写入与 `O_NOFOLLOW`，见 `crates/core/src/crypto.rs`。
- 数据库连接已经使用“connection id → 执行时解析/解密”的产品先例，见
  `crates/server/src/state.rs`。
- 命令执行器无 shell、有超时/输出上限/进程组 kill，`CmdSpec::display()` 不含 stdin 与 env 值。
- 数据库客户端通过临时 0600 凭据文件传密码，避免直接放入 argv/env。

### 必须补

- 当前 GCM 密文没有 AAD 绑定 credential id、owner、kind、version；同行/跨行密文交换可能
  解出错误凭据。未来 vault envelope 必须绑定这些字段。
- 单一进程级 `MasterKey` 是单点：root 或运行中 ZaoBot 失陷可解密全部秘密。加密保护静态
  数据库/备份泄露，不保护 active compromise。
- 现有 rekey 只覆盖五类 secret 列；vault 必须纳入 rekey、备份与恢复。
- runner 的 `display()`/`Debug` 会包含 argv 值，因此 secret 不能放进参数。
- 现有 Bot/磁盘的 secret 检查是形状规则，不能覆盖任意密码、编码、SSH 输出或远端回显。

## 3. 推荐数据模型

```text
VaultCredential
  id, owner_user_id, kind, name
  encrypted_secret_blob, metadata_version
  key_id, created_at, updated_at
  last_used_at, rotation_due_at, revoked_at

MachineConnection
  id, owner_user_id, adapter
  endpoint_host, port, username
  credential_ref, host_key_ref
  enabled, created_at, updated_at

BotConnectionGrant
  id, bot_id, machine_id, credential_ref
  allowed_operations, parameter_constraints
  expires_at, approval_policy
  created_by, created_at, revoked_at
```

规则：

- endpoint、用户名、主机公钥指纹、类型、授权、过期与策略可以是普通元数据；
- 密码、API Token、私钥与私钥口令只进密文；
- 主机公钥不是 secret，但必须做完整性保护；
- connection 与 credential 分开，撤销机器不破坏其它机器共用的凭据；
- 密文使用版本化 canonical envelope，AAD 至少绑定 schema version、key id、
  credential id、owner、kind；
- 严格限制密文/密钥长度、算法与类型，拒绝尾随数据、错误 kind/version；
- 第一版复用现有主密钥，后续可选 passphrase/KMS wrapper；明确其可用性与恢复代价。

## 4. Bot 与模型能看到什么

只返回 opaque 引用：

```json
{
  "machine_id": "m_…",
  "connection_id": "c_…",
  "credential_ref": "vaultref_…",
  "allowed_operations": ["remote.service.status"],
  "requires_approval": true
}
```

不提供：

- 明文或密文导出；
- 私钥字节、口令、passphrase；
- “读取 secret”工具；
- 任意 remote shell；
- 任意 URL/路径/端口转发。

模型只能选择已授权 machine + 固定 operation id + 受约束参数。后端校验 grant、
解密、执行并返回脱敏结果。人类终端是独立能力，不能自动变成 Bot 工具。

## 5. 有效授权

有效权限是以下交集：

1. 用户会话/设备身份或 API Key scope；
2. Bot 能力上限；
3. machine/credential grant；
4. operation 的危险/敏感/审批规则；
5. credential、machine、grant 的有效性。

默认拒绝。grant 绑定 `bot_id + owner_user_id + machine_id + credential_ref + operation allowlist`，
可带过期与参数约束。撤销立即阻止新连接/操作；长连接需关闭或重新授权。

grant 永远不授权：凭据导出、主机密钥替换、任意 argv、任意 URL、路径穿越、端口转发、
agent forwarding、sudo 或修改目标 SSH 配置。如果保存的凭据是 root，该连接就是 root 等价，
不能提供给只读 Bot；远端账号必须最小权限。

## 6. SSH 主机密钥策略

使用 Zao 自己的 host-key store，不依赖 ambient `~/.ssh/config`、known_hosts、agent 或证书。

推荐 TOFU + 人工确认：

1. 首次连接先不发送用户凭据，获取主机 advertised keys/算法/指纹；
2. 向管理员展示完整 SHA-256 指纹，通过独立可信渠道核对；
3. 确认前 `HostKeyPending`，禁止认证；
4. 按 machine id + 规范 host/port + algorithm 固定已批准密钥；
5. 后续必须精确匹配；未知算法不静默接受；
6. 密钥变化返回 `HostKeyMismatch`，不覆盖，需显式重新登记并记录新旧指纹。

OpenSSH `StrictHostKeyChecking=yes` 拒绝变化且不自动添加；`accept-new` 接受首次接触但拒绝
后续变化。因此 `accept-new` 只能配合带外登记，不能替代首次验证。DNSSEC SSHFP 是可选增强。

禁用 agent/X11/TCP/stdin port forwarding、remote dynamic forwarding、用户配置与 shell 启动配置。
优先进程内临时 key/agent 生命周期。

来源：

- https://man.openbsd.org/ssh_config#StrictHostKeyChecking
- https://man.openbsd.org/ssh_config#VerifyHostKeyDNS
- https://man.openbsd.org/ssh_config#ForwardAgent
- https://man.openbsd.org/ssh-add

## 7. 连接与执行限制

SSH 优先进程内 Rust 库，不 shell out 到 `ssh`，避免密码/私钥进入 argv、继承用户配置与
shell 引号问题。独立 adapter crate + typed trait + fake transport 测试。

建议初始限制：

- TCP 5s；SSH 握手/认证 10s；单操作 30s；空闲会话 60s；
- 每 Bot-machine 2 并发、每 Bot 4、adapter 全局 8；有界队列，忙时快速失败；
- 每操作输出最多 1 MiB，单行更小；不保留无限 scrollback；
- 连接建立最多一次带抖动重试，仅限认证前瞬时失败；
- 写操作结果未知时不盲目重试，必须幂等查询或人工确认；
- DNS 有界解析并固定已验证地址用于实际连接，防止验证/连接目标分离。

HTTPS API：

- 管理员创建 endpoint 与固定 operation template；
- 校验证书/hostname；
- 禁止 userinfo、跨源 redirect、任意模型 URL；
- 默认仅 HTTPS，回环明文需显式例外；
- 有界响应体与超时。

## 8. Secret 防泄露

### argv/日志

密码、Token、passphrase、私钥 PEM、含 secret URL 不得进入 argv、命令、URL、审计、错误、
`Display` 或 `Debug`。CWE-214 明确把敏感 argv/env 视为泄露面。

### 内存

解密边界引入 `SecretString`/`SecretBox` 或 `Zeroizing`，避免普通 `String`、Clone 与通用 serde。
`secrecy` 可隐藏意外 Debug/serde，`zeroize` 可防止优化消除擦除，但都不能保证 stack spill、
realloc 副本或 swap 完全不暴露。不要声称“secret 从不进内存”。

### 脱敏

四个边界统一处理：

1. vault/凭据管理响应；
2. SSH/API 传输错误与结构化结果；
3. 工具结果进入 SSE/history/模型之前；
4. 审计、指标、日志。

使用结构化错误 `auth_failed`、`host_key_mismatch`、`timeout`、`rate_limited`，
不转发原始远端 stderr/HTTP body。可维护有界 secret canary 注册表，在截断/流式/持久化前
精确替换已知 secret；形状检测只是纵深防御。

来源：

- https://cwe.mitre.org/data/definitions/214.html
- https://docs.rs/secrecy/latest/secrecy/
- https://docs.rs/zeroize/latest/zeroize/
- https://cheatsheetseries.owasp.org/cheatsheets/Logging_Cheat_Sheet.html

## 9. 审计、轮换与撤销

审计事件：

- credential create/update/delete/decrypt failure/rotation；
- host-key enroll/verify/unknown/mismatch/replace；
- grant create/change/expire/revoke；
- connection attempt/success/failure；
- operation requested/allowed/denied/approved/completed/failed/timeout；
- revoke 后活动会话终止。

字段包括 actor、Bot/user/session/IP、machine/connection/credential id、operation、policy decision、
approval id、duration、bytes、result、host-key fingerprint。排除 secret、密文、私钥、原始 argv、
远端输出与带 token URL。特权操作审计失败应失败关闭。

本地撤销不等于上游撤销：删除 vault/grant 只停止 Zao 访问，目标密码/Token 仍需在目标侧轮换。
轮换应先 stage 新凭据、验证、切换引用，再撤销上游旧凭据并删除本地密文。

来源：

- https://cheatsheetseries.owasp.org/cheatsheets/Secrets_Management_Cheat_Sheet.html

## 10. 分阶段实施

### A：Vault 基础，不执行远程操作

- vault/machine/grant schema；
- typed adapter；
- AAD + key id envelope；
- rekey 覆盖；
- 仅元数据 API；
- 集中 SecretString/redaction。

测试：迁移、nonce、wrong key、truncation、malformed、超长、密文交换、CRUD 不返回 secret、
Debug/serde/error、rekey 成功/失败回滚/重启、备份不含 canary。

### B：Grant + 只读 HTTPS API

- 一个窄只读 typed adapter；
- 固定 operation template、严格 TLS、无 redirect、有界 body、脱敏错误。

测试：无 grant、跨 Bot/用户、过期/撤销、客户端提权、非法 URL/redirect/证书/超长/慢响应、
canary 不出现在 argv/env/log/model/SSE/history、并发与取消。

### C：SSH 只读 adapter

- 进程内 SSH、显式 TOFU、固定主机密钥、固定只读操作、禁 forwarding、有界 channel。

测试：fake transport 的未知/变化密钥、算法混淆、登记前认证、DNS rebinding、握手超时、
卡住 peer、取消、输出上限、并发、撤销活动会话、脱敏 stderr 与提示注入输出。

### D：获批写操作与生命周期

- typed mutation、参数约束、轮换/撤销、审计过滤、备份恢复演练；
- 人类终端如需要则独立实现。

测试：写操作幂等或阻止盲重试、轮换重叠/失败回滚、上游撤销清单、撤销关闭会话、
审计完整且无 canary、恢复含 active/retired KEK。

## 11. 发布门槛

不能因为“加密能 roundtrip”就发布 vault。必须通过未授权引用、主机密钥变化、撤销、脱敏、
迁移/rekey、超时/并发与审计负测，并明确记录 root/ZaoBot 失陷的残余风险。
