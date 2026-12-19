# ZAO-02 / ZAO-03 / Vault 阶段 A 设计审查

- 日期：2026-12-10
- 角色：规划者设计审查；不是实现验收
- 结论：三份任务书已达到可派发粒度；**实施前必须重核 ZAO-01 合并后的代码接缝**，本记录不代表功能已实现。

## ZAO-02：确定性例行任务

审查文件：

- `docs/ADR-061-Bot例行任务确定性执行.md`
- `docs/tasks/ZAO-02-Bot例行任务.md`

已确认：

- 复用固定 systemd timer → SIGUSR1 → `tick_once`；不调用常驻 `scheduler::spawn`，不启动补跑。
- 仅 `host_inspect`、`site_backup`、`db_dump`；不调用 LLM，不允许任意 shell/SQL/脚本/路径。
- schedules 与 routines 串行，执行前共用 `run_gate`，忙则 skipped。
- occurrence、revision、策略快照、时区、迟到与重启语义明确；SQL 抢占防重复。
- `running` 状态约束已修正；`skipped` 的起止时间均为 NULL，保留清理使用 `updated_at`。
- 第一版所有回执保持 `delivery_status=not_requested`，不读取借用全局 webhook，不外发、不写假 alert。
- 有回执的 Bot 暂不可删除，保留责任记录；这是一项有意但需后续产品处理的边界。

实施门槛：ZAO-01 的 Bot/schema/归档/删除/审计接缝稳定后，重新核对 v22 迁移号与 API。

## ZAO-03：第一方客户端与可恢复运行

审查文件：

- `docs/ADR-062-第一方客户端契约与可恢复运行.md`
- `docs/tasks/ZAO-03-统一客户端API与可恢复事件.md`

已确认：

- 浏览器会话、设备 token、API Key 三类身份分离；设备仅 `bot.chat`，不能访问管理/secret。
- 配对 code + claim secret + approve 后 Ed25519 exchange challenge/proof；claim 前拒绝/过期合法。
- claim secret 只走 `X-ZAO-Claim-Secret` 响应头/请求头；exchange body 为 `{challenge,proof}`。
- access 15 分钟、refresh 90 天；刷新在 IMMEDIATE 事务中轮换，重用撤销整个设备。
- 消息 seq 与事件 seq 独立；接口统一 `last_event_seq`，不保留叠加式 `last_seq`。
- 发送、消息、run、事件、幂等记录与 active 准入同事务；旧 Web 与 v1 共用 `client_session_active`。
- 消息写入新增接收事务的 helper，旧公有函数保留单语句包装，禁止嵌套事务。
- SSE 支持 `after`/`Last-Event-ID`、去重、缺口、410/resync、撤销复核与慢消费者上限。
- 附件采用 tombstone + cleanup outbox；删除后立即拒绝访问，物理对象异步回收。
- Web 本阶段不迁移；配对审批 UI 不在范围，用无头 HTTP 验证。

实施门槛：ZAO-01 稳定后确认 message id、Bot/session active run、归档与 `run_gate` 接缝；不得双写 ID 或复制第二套授权逻辑。

## Vault 阶段 A：凭据与机器元数据

审查文件：

- `docs/ADR-064-密码库机器连接与跨机器直连.md`
- `docs/tasks/ZAO-V1-密码库与机器直连.md`

已确认：

- `ZVLT` v1 envelope 固定字节布局与 103 字节 canonical AAD，绑定版本、算法、kind、key id、credential id、owner。
- AES-256-GCM 随机 nonce；严格长度/版本/编码，拒绝截断、尾随、密文交换与错误绑定。
- credential 与 machine 分离；被机器引用时禁止改 kind；删除引用资源在同事务复核。
- 仅浏览器 session；任何 Bearer/X-API-Key 头存在即拒绝，不回退 cookie。
- 响应不含 secret/ciphertext；审计只含 opaque id、kind 与结果。
- host key 严格解析单行 OpenSSH 公钥，服务端重算 fingerprint，不调用 `ssh-keygen`。
- 不存冗余 host-key 状态缓存，响应通过 owner + ref JOIN 实时派生。
- rekey 同事务覆盖旧五类与 vault；备份恢复执行有界完整性校验，失败回滚。
- SecretString/SecretBytes 阻止意外 Debug/Clone/Serialize/Display，但不承诺 serde/第三方零副本。
- 阶段 A 不实现 grant、Bot 工具、SSH/HTTPS adapter、远程执行或主控/被控。

实施门槛：ZAO-01 稳定后取实际 `LATEST_SCHEMA_VERSION + 1`；阶段 B/C/D 必须分别独立评审。

## 共同残余风险

- root 或运行中 Panel 失陷可解密 Vault secret；加密只保护静态数据库/备份泄露。
- SQLite 单数据目录与进程内 `run_gate` 不构成跨进程执行互斥；现有 DataDirLock 仍适用。
- 崩溃窗口不能保证 exactly-once；中断记录必须提示人工检查，不能自动续跑或盲目重试。
- 设计文档中的负测尚未执行；不得把本审查记录当作测试通过证据。
