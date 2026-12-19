# ZAO-V1：密码库、机器连接与显式授权（分阶段任务）

- 状态：**阶段 A 可按本任务书实施；B/C/D 待前置闭环与独立安全评审**
- 关联：ADR-059、ADR-063、ADR-064、`docs/research/zao-vault-direct-access-research.md`
- 目标：让 Zao Bot 通过密码库中的连接信息主动直连其他机器；不建设主控/被控。
- 安全基线：默认拒绝、固定操作、凭据引用、显式授权、全程审计、可撤销。
- 实施环境：Windows 只编辑；构建、测试只在 FRF 经 `scripts/devbox.py` 执行。

## 1. 共同不变量

- 密码、Token、私钥与私钥口令只保存在密文中；Bot/模型只看到 opaque credential ref。
- secret 不进入 argv、URL、日志、审计、记忆、模型输入、工具结果或错误响应。
- 有效权限 = 用户/设备权限 ∩ Bot 上限 ∩ grant ∩ operation 规则 ∩ 资源有效性。
- grant 绑定 Bot、owner、machine、credential 与 operation allowlist，默认拒绝，可过期/撤销。
- 不提供凭据导出、任意 remote shell、任意 URL、端口转发、agent forwarding 或 sudo。
- SSH 主机密钥必须显式登记与精确匹配；未知/变化密钥失败关闭，不自动覆盖。
- 远端账号必须最小权限；保存 root 凭据不会使只读 Bot 自动获得 root 等价能力。
- 本地撤销只停止 Zao 访问，不等于上游密码/Token 已轮换。
- root 或运行中 ZaoBot 失陷可解密全部 secret；阶段 A 只保护静态数据库/备份泄露。

## 2. 阶段 A：Vault 与机器元数据（精确实施任务书）

> **派发条件**：ZAO-01 正在其他任务线修改。实施前必须确认其合并状态并重读相关文件，
> 不得覆盖、回退或重命名其改动。若 schema、认证或错误类型已变化，以“合并后的下一版本 +
> 本任务契约”为准更新本任务书。不得把编写时看到的 v21 或未来 schema 当作现存事实。

### 2.0 仓库事实与设计建议的口径

以下为 2026-12-10 的只读核对，**不是阶段 A 已交付能力**：

| 仓库事实 | 证据 |
|---|---|
| `MasterKey` 是随机 32 字节密钥；现有 GCM 输出 `nonce(12) || ciphertext || tag(16)`，没有 AAD | `crates/core/src/crypto.rs` |
| 主密钥写入采用 0600、同目录临时文件、fsync、rename、目录 fsync、读回校验；Debug 隐藏内容 | `crates/core/src/crypto.rs::write_secret` |
| 当前 schema 常量为 21；`migrate_step` 用 BEGIN IMMEDIATE，锁内重读版本 | `crates/core/src/db.rs` |
| `Db::init` 开启 foreign_keys，使用 WAL、单连接 Mutex、运行期 5 秒 busy timeout | `crates/core/src/db.rs` |
| 现有 rekey 在一个 IMMEDIATE 事务中覆盖五类 secret 列，失败整体回滚 | `crates/core/src/db.rs::reencrypt_secrets`、`RekeyReport` |
| CLI rekey 要求本机 root、DataDirLock、旧 key 备份一致、确认词；先写 `rekey.pending`，DB 提交后换 key；serve 见标记拒绝启动 | `crates/cli/src/main.rs::rekey_data_dir/refuse_if_rekey_pending` |
| 审计 detail 是自由文本 | `crates/core/src/db.rs::audit` |
| `AppState.key` 是启动时加载的 `Arc<MasterKey>`；现有 DB 连接在执行时按 id 解密 | `crates/server/src/state.rs` |
| `AuthUser` 见到 Bearer/X-API-Key 就只走 API Key，不回退 cookie；scope 白名单精确匹配 | `crates/server/src/auth.rs`、`api_keys.rs` |
| `/api` 有 1 MiB body 上限、非安全方法同源检查、短路由 30 秒超时 | `crates/server/src/lib.rs`、`http_guard.rs` |
| 备份用 `VACUUM INTO` 一致快照，包含 `master.key`，默认 ZAOBOTENC；恢复要求停面板并保留旧目录 | `crates/backup/src/backup.rs` |
| 恢复检查 quick_check、schema、master.key 类型/0600；不校验 vault 密文可解密 | `crates/backup/src/backup.rs::extract_and_verify/verify_database` |
| 已有局部敏感参数/已知值 redaction；无统一 SecretString 或全局 canary 注册表 | `crates/playbook/src/{model,engine}.rs`、`crates/server/src/routes_draft.rs` |
| devbox `test -p CRATE --filter 子串` 同步 FRF 后执行 `cargo test -p CRATE -- 子串` | `scripts/devbox.py::body_test` |

**下文 envelope、DDL、API、错误码、SecretString 与 host-key 表均为待实施设计，目前不存在。**

### 2.1 范围与硬边界

交付：版本化 envelope、typed secret、SQLite 迁移、owner 隔离 CRUD、软撤销/删除语义、
仅浏览器 session 的元数据 API、事务审计、rekey 与备份恢复覆盖、集中 secret 边界和聚焦测试。

明确不做：

- 不建 `bot_connection_grants`，不做 grant、审批、operation allowlist；
- 不新增 Bot/MCP 工具或 API Key scope，不把 vault 接入 Agent、模型、记忆、SSE/history；
- 不实现 adapter trait 运行时分派、SSH/HTTPS 客户端、DNS/TLS/握手、远程命令或文件操作；
- 不做主控/被控、节点、心跳、远程队列、跨机器注册或同步；
- 不提供“测试连接”、TOFU、主机密钥自动发现/替换；
- 不访问真实生产、不部署、不运行真实远端命令、不输出真实 secret。

本阶段 `adapter` 仅是严格枚举元数据；`pending/rejected` host key 不是可执行能力。没有任何代码路径
可消费凭据进行远程操作。阶段 A 完成不代表阶段 B/C/D 已开始。

### 2.2 Envelope：精确字节格式

新格式只用于 `vault_credentials.encrypted_secret_blob`，**旧五类 secret 列格式不变**。
实现放 `crates/core/src/vault_crypto.rs`。

```text
偏移       长度    字段
0           4       magic，ASCII "ZVLT"
4           1       envelope version = 0x01
5           1       cipher_id = 0x01（AES-256-GCM）
6           1       kind_id：0x01 password / 0x02 token / 0x03 private_key
7           1       payload_version = 0x01
8           2       aad_len，大端 u16，固定 0x0067 = 103
10          2       key_id_len，大端 u16 = 32
12          2       nonce_len，大端 u16 = 12
14          2       tag_len，大端 u16 = 16
16          32      key_id = SHA-256(master key raw bytes)
48          L       nonce，L=12
48+L        N       ciphertext，N>=1
48+L+N     16      GCM tag
总计        76+N    最小合法长度 77 字节（N=1）
```

- 所有多字节整数大端；BLOB 不使用 JSON、CBOR、hex 或 base64。
- flags/reserved 不设置；版本、算法、长度字段非本规范值一律拒绝。
- `aad_len` 固定 103（0x0067）。逐项字节数：`"ZAO-VAULT-AAD"` 13 + NUL 1 + 四个 u8 4
  + 四个 u16 长度字段 8 + key_id 32 + credential id 长度 2 + credential id 35 + owner 8 = 103。
  AAD 不是 header，也不做 hash；解密先按此构造并严格比较长度与内容。实现必须用黄金字节
  测试钉住 103，不得依赖手工计数。
- nonce 每次由 CSPRNG 生成，同一明文/绑定两次加密必须不同；禁止计数器或固定 nonce。

#### Canonical AAD（本阶段唯一定义）

AAD 是下列字段按固定顺序的直接拼接，不序列化对象、不 hash、不做 Unicode 归一化：

```text
"ZAO-VAULT-AAD" || 0x00
|| u8(envelope_version=1)
|| u8(cipher_id=1)
|| u8(kind_id)
|| u8(payload_version=1)
|| u16_be(aad_len)
|| u16_be(32) || u16_be(12) || u16_be(16)
|| key_id[32]
|| u16_be(credential_id_utf8_len) || credential_id_utf8
|| u64_be(owner_user_id)
```

- credential id 固定为服务端生成的 `vc_` + 32 位小写 hex；owner 是正整数 i64 的无符号大端表示。
- AAD 直接绑定 schema/envelope/payload version、算法、kind、key id、credential id、owner 和全部长度。
- 加密前验证 id/owner/kind；解密时从 **DB 行**取 id/owner/kind 重建 AAD，不能信任 envelope 自述。
- 因此把整段密文换到另一 id/owner/kind 下会失败；同时改 DB 行和 header 也不能绕过 GCM tag。
- 密文后面有任何尾随字节都拒绝；tag 和固定字段使用常量时间比较。

#### 长度上限（字节）

| 项目 | 上限 |
|---|---:|
| vault HTTP JSON body | 65,536 |
| credential name | 128 |
| machine host / username | 253 / 128 |
| 解码后的 payload | 65,280 |
| password secret | 1–1,024 |
| token secret | 1–8,192 |
| private_key PEM | 64–32,768 |
| passphrase | 0–1,024 |
| ciphertext/envelope | 77–65,812 |
| key_id / nonce / tag | 32 / 12 / 16 |

password/token 允许前后空格，但禁止 NUL；不 trim、不施加额外口令复杂度规则。PEM 必须是无额外
前导数据、无多个 key 的完整单块 PKCS#8 `BEGIN PRIVATE KEY` 或 RSA/EC `BEGIN ... PRIVATE KEY`。
阶段 A 只校验格式，不调用 SSH 库、不验证私钥与口令匹配，也不证明 future adapter 能使用它。

#### 错误类型

`VaultCryptoError` 只含类别，不含输入值、密钥、密文、原始 header 或底层错误字符串：

```text
InvalidLength          固定字段/整体长度非法或超限
InvalidMagic           非 ZVLT
UnsupportedVersion     envelope/payload version 非 1
UnsupportedCipher      cipher_id 非 1
InvalidHeader          非 canonical header、kind/长度字段非法
KeyMismatch            key_id 与当前 MasterKey 派生值不同
AuthenticationFailed   GCM 失败、截断、篡改、密文交换、尾随数据
InvalidPayloadEncoding 非 canonical framing、字段顺序/长度/重复/缺漏、非 UTF-8
InvalidPayloadValue    typed 值非法、空 secret、未知 kind
TooLarge               超过本任务上限
CryptoIo               CSPRNG/底层加密错误
```

固定解析顺序：整体长度 → magic/version/cipher/固定字段 → key_id → AAD → GCM → payload 严格解码 →
typed 值校验。HTTP 映射见 2.6，不把底层错误拼进响应。

### 2.3 Secret payload 与 key id

#### 2.3.1 Binary framing

```text
payload = u32_be(payload_total_len)
       || u16_be(payload_version=1)
       || u16_be(credential_id_utf8_len) || credential_id_utf8
       || u64_be(owner_user_id)
       || u8(kind_id)
       || u16_be(secret_utf8_len) || secret_utf8
       || u8(has_passphrase，0/1)
       || [u16_be(passphrase_utf8_len) || passphrase_utf8]
```

- `payload_total_len` 从 version 字段开始计算，不含前 4 字节；最大 65,280。
- id/owner/kind 与 AAD 相同，是显式冗余绑定；重新编码必须与解密结果逐字节相等。
- secret/passphrase 按 UTF-8 原字节编码，不 trim、不转换换行、不做 NFC。
- 严格按顺序读，先检查每个长度再取切片；结束后 offset 必须等于 payload.len()。
- 无口令私钥写 `has_passphrase=0`，不写 0 长度字段。

#### 2.3.2 类型规则

| DB/HTTP kind | `secret.value` | `secret.passphrase` | 语义 |
|---|---|---|---|
| `password` | 必填，1–1,024 字节 | 省略或 null | 普通密码，不解析、不转换 |
| `token` | 必填，1–8,192 字节 | 省略或 null | Token 原文，不猜 provider/前缀 |
| `private_key` | 必填，完整 PEM，64–32,768 字节 | 省略/null/空串，或 1–1,024 字节 | 私钥本体；口令在同一 envelope 内独立字段加密 |

- 私钥口令不另建凭据、不派生第二把 key、不单独导出；不进入元数据、审计、日志或响应。
- `password/token` 出现 passphrase、private_key 缺 value、未知 kind/字段、重复 JSON key 均返回
  422 `invalid_vault_secret`。serde `deny_unknown_fields` 不能代替重复 key 检测。
- 不做任意 JSON secret，不用字符串猜测类型。响应只暴露 kind、`secret_present=true` 和
  `passphrase_present`，不暴露 secret 长度、前缀、指纹、PEM 类型或口令长度。

#### 2.3.3 key id

```text
key_id = SHA-256(MasterKey.export_raw())[0..32]
```

- key_id 是非秘密标识，只用于识别错 key/环境/备份；实际 AES key 仍是原 32 字节 MasterKey。
- 加密/rekey 从同一个 MasterKey 计算 key_id，header 与 DB `key_id` 必须一致。
- 读取先校验 DB key_id、header key_id，再比较当前 key 派生值；不同返回 KeyMismatch。
- 不自动生成/替换主密钥，不引入 active/retired KEK、KMS、passphrase wrapper 或多 key 表。

### 2.4 SQLite schema、索引与删除语义

在 `crates/core/src/db.rs` 新增下一顺序迁移 `migrate_vN`；`N` 取实施时 ZAO-01 合并后的
`LATEST_SCHEMA_VERSION + 1`。同步更新常量、`migrate()` 和版本一致性测试。使用 `migrate_step` 的
IMMEDIATE 事务，DDL 与 `PRAGMA user_version=N` 同事务，不修改旧五类表。

以下是**最终 schema 设计**：

```sql
CREATE TABLE vault_credentials (
    id                   TEXT PRIMARY KEY
                         CHECK (length(id)=35 AND id GLOB 'vc_[0-9a-f]*'
                                AND substr(id,4) NOT GLOB '*[^0-9a-f]*'),
    owner_user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    kind                 TEXT NOT NULL CHECK (kind IN ('password','token','private_key')),
    name                 TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 128),
    encrypted_secret_blob BLOB NOT NULL CHECK (typeof(encrypted_secret_blob)='blob')
                         CHECK (length(encrypted_secret_blob) BETWEEN 77 AND 65812),
    metadata_version     INTEGER NOT NULL DEFAULT 1 CHECK (metadata_version=1),
    key_id               TEXT NOT NULL
                         CHECK (length(key_id)=64 AND key_id NOT GLOB '*[^0-9a-f]*'),
    created_at           INTEGER NOT NULL CHECK (created_at>0),
    updated_at           INTEGER NOT NULL CHECK (updated_at>=created_at),
    last_used_at         INTEGER,
    rotation_due_at      INTEGER CHECK (rotation_due_at IS NULL OR rotation_due_at>0),
    revoked_at           INTEGER,
    CHECK (revoked_at IS NULL OR revoked_at>=created_at)
);
CREATE INDEX idx_vault_credentials_owner_active
    ON vault_credentials(owner_user_id,revoked_at,updated_at DESC);
CREATE INDEX idx_vault_credentials_rotation
    ON vault_credentials(owner_user_id,rotation_due_at)
    WHERE revoked_at IS NULL AND rotation_due_at IS NOT NULL;

CREATE TABLE machine_host_keys (
    id                   TEXT PRIMARY KEY
                         CHECK (length(id)=38 AND id GLOB 'mhk_[0-9a-f]*'
                                AND substr(id,5) NOT GLOB '*[^0-9a-f]*'),
    owner_user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    algorithm            TEXT NOT NULL CHECK (algorithm IN
                         ('ssh-ed25519','ecdsa-sha2-nistp256','ecdsa-sha2-nistp384','ssh-rsa')),
    public_key           TEXT NOT NULL CHECK (length(public_key) BETWEEN 64 AND 2048),
    fingerprint_sha256   TEXT NOT NULL
                         CHECK (length(fingerprint_sha256)=64
                                AND fingerprint_sha256 NOT GLOB '*[^0-9a-f]*'),
    state                TEXT NOT NULL DEFAULT 'pending'
                         CHECK (state IN ('pending','verified','rejected')),
    verified_at          INTEGER,
    created_at           INTEGER NOT NULL CHECK (created_at>0),
    updated_at           INTEGER NOT NULL CHECK (updated_at>=created_at),
    CHECK ((state='verified') = (verified_at IS NOT NULL))
);
CREATE INDEX idx_machine_host_keys_owner
    ON machine_host_keys(owner_user_id,algorithm,created_at DESC);
CREATE UNIQUE INDEX idx_machine_host_keys_owner_fingerprint
    ON machine_host_keys(owner_user_id,fingerprint_sha256);

CREATE TABLE machine_connections (
    id                   TEXT PRIMARY KEY
                         CHECK (length(id)=35 AND id GLOB 'mc_[0-9a-f]*'
                                AND substr(id,4) NOT GLOB '*[^0-9a-f]*'),
    owner_user_id        INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    adapter              TEXT NOT NULL DEFAULT 'ssh' CHECK (adapter IN ('ssh')),
    endpoint_host        TEXT NOT NULL CHECK (length(endpoint_host) BETWEEN 1 AND 253),
    port                 INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    username             TEXT NOT NULL CHECK (length(username) BETWEEN 1 AND 128),
    credential_ref       TEXT NOT NULL REFERENCES vault_credentials(id) ON DELETE RESTRICT,
    host_key_ref         TEXT NOT NULL REFERENCES machine_host_keys(id) ON DELETE RESTRICT,
    enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0,1)),
    created_at           INTEGER NOT NULL CHECK (created_at>0),
    updated_at           INTEGER NOT NULL CHECK (updated_at>=created_at),
    revoked_at           INTEGER,
    CHECK (revoked_at IS NULL OR revoked_at>=created_at),
    CHECK (enabled=0 OR revoked_at IS NULL)
);
CREATE INDEX idx_machine_connections_owner_active
    ON machine_connections(owner_user_id,revoked_at,updated_at DESC);
CREATE INDEX idx_machine_connections_credential ON machine_connections(credential_ref);
CREATE UNIQUE INDEX idx_machine_connections_owner_endpoint
    ON machine_connections(owner_user_id,adapter,endpoint_host,port)
    WHERE revoked_at IS NULL;
CREATE UNIQUE INDEX idx_machine_connections_owner_host_key
    ON machine_connections(owner_user_id,host_key_ref) WHERE revoked_at IS NULL;
```

语义：

- 所有 owner 引用 `users(id) ON DELETE RESTRICT`；service 在事务内另验 credential/host-key 同 owner。
- credential 撤销/删除不级联 connection；引用仍保留，未来消费者必须检查 credential.revoked_at。
- machine 撤销只设 `enabled=0, revoked_at=now`，不删除共享 credential 或 host-key。
- `DELETE /machines/{id}` 硬删除机器元数据，不删除 credential/host-key；service 显式 DELETE。
- credential 被未删除 machine 引用时 DELETE 返回 409 `credential_in_use`；host-key 同理返回
  `host_key_in_use`。必须先删除 machine，不能靠删 credential 绕过引用。
- 撤销幂等，不刷新首次 revoked_at；本阶段没有 unrevoke。暂停 `enabled=false` 可恢复。
- `rotation_due_at` 只是提醒，不自动过期/撤销；`last_used_at` 阶段 A 始终 NULL，不伪造使用记录。
- host key 公钥不是 secret，但必须完整性保护。保存完整单行 OpenSSH 公钥；fingerprint 由服务端
  对解码后的公钥 blob 计算 SHA-256，存 64 位小写 hex；客户端不能提交 fingerprint。
- 本阶段不存 connection.host_key_state 冗余缓存；响应中的 `host_key_state` 由 LEFT JOIN
  machine_host_keys 实时派生。所有 machine 读取（单项/列表/创建/PATCH 响应）走同一个 JOIN 查询，
  不存在第二个写入路径或物化状态。JOIN 必须匹配 owner 和 host_key_ref；匹配失败按
  `vault_integrity_failed` 失败关闭，不能返回默认 pending。加一致性测试：直接改 host-key state 后
  所有 machine 响应随 JOIN 变化，且不存在 host_key_state 数据库列。
- 本阶段创建 host-key 只允许 pending/rejected，不能改为 verified、不能替换公钥。machine 只能引用
  pending host-key 并强制 enabled=false；rejected 不可引用，verified 仅供未来阶段显式带外核对流程写入。
- SQLite `length(TEXT)` 是字符数，service 必须在绑定前校验 UTF-8 字节数、控制字符、host/username
  形状和 secret 长度；CHECK 是最后防线。

### 2.5 HTTP API 精确契约

路由放在 `lib.rs` 的 short 组：

```text
GET/POST          /api/vault/credentials
GET/PATCH/DELETE  /api/vault/credentials/{id}
GET/POST          /api/vault/host-keys
GET/DELETE        /api/vault/host-keys/{id}
GET/POST          /api/vault/machines
GET/PATCH/DELETE  /api/vault/machines/{id}
```

通用规则：

- 只接受浏览器 cookie session。**任何** Bearer/X-API-Key 头存在就返回 401 `unauthorized`，
  即使同时有合法 cookie；不得回退 cookie。必须在 vault 路由 handler/extractor 之前加专用中间件
  （如 `routes_vault::reject_api_key_headers`），不能只在 AuthUser 之后检查：否则有效但无 scope 的
  API Key 会先被通用认证判 403，无效 Key 也会先触发认证/touch 副作用。中间件只检查头是否存在，
  不解析 token、不查 API Key。`/api/mcp` 不新增 vault 工具，scope 白名单保持精确匹配。
- 写路由注册时把拒绝中间件放在跨站检查之后、body 解析/AuthUser 之前；认证拒绝优先于 body 解析。
  顺序为 allow_list → security headers/CSP → cross_site → reject_api_key_headers → body limit →
  AuthUser → vault handler。若 Axum 层顺序导致无法满足，拆成独立子 Router 并测试实际顺序。
- owner 永远取 AuthUser；请求出现 owner/created_by 等字段返回 422。POST 的 id 由服务端 CSPRNG 生成。
- 跨用户、不存在、已硬删除统一 404 `vault_not_found`，不泄露存在性。
- PATCH 使用 JSON Merge Patch：省略不变，nullable 字段显式 null 清空；未知字段/重复 key 422；
  空更新 422。时间戳由服务端更新。
- vault 专用 body 上限 65,536 字节；413 返回本任务 JSON 错误体。写响应 `Cache-Control: no-store`，
  不设置 ETag，不把 secret 放进 header。
- 列表 `limit` 默认 50、范围 1–200，`offset` 默认 0、非负；按 `updated_at DESC,id ASC`；默认只列
  未撤销项，`include_revoked=true` 才包含。响应 `{total,limit,offset,items}`。
- 创建 201，读取/更新/撤销 200，硬删除 204 空 body。错误统一：

```json
{"error":"稳定且不含秘密的文案","code":"稳定错误码"}
```

不回显 SQLite/AES/私钥解析器原文、请求 body 或完整 URL。

#### Credential

`POST /credentials`：

```json
{"name":"build-bot","secret":{"kind":"password","value":"<secret>"},"rotation_due_at":1767225600}
```

name/secret 必填；rotation_due_at 可省略/null，提供时大于当前 Unix 秒。password/token 的
passphrase 只能省略/null；private_key 可省略/null/空串。响应：

```json
{"id":"vc_…","owner_user_id":1,"name":"build-bot","kind":"password","secret_present":true,"passphrase_present":false,"rotation_due_at":1767225600,"last_used_at":null,"revoked_at":null,"created_at":1767225600,"updated_at":1767225600}
```

列表 items 是同一对象的白名单字段，但不重复 owner_user_id。任何响应都不得含
encrypted_secret_blob/key_id/metadata_version/secret。

`PATCH /credentials/{id}`：

```json
{"name":"new-name","secret":{"kind":"token","value":"<new-secret>"},"rotation_due_at":null}
```

secret 省略则不更换；提供时完整校验并整体重新加密。不允许更新 id/owner/key_id/
created_at/last_used_at/revoked_at。已撤销 credential 返回 409 `vault_revoked`。

- credential 被**任何尚未硬删除的 machine**引用时（含暂停/已撤销 machine），禁止改变 kind；
  同事务检查返回新错误 409 `credential_kind_locked`。此时只允许同 kind 的 secret 更新、name 和
  rotation_due_at 更新/撤销。只有无任何 machine 引用时，PATCH 才可改变 kind。kind 改变按完整新
  secret 校验并重新加密；测试必须覆盖 active/paused/revoked machine 三种引用。
- credential 更新 secret 保留 id，因此 AAD 的 credential id/owner/kind 绑定不变，但每次更新必须由
  服务端重新生成 nonce、key_id 和完整 envelope；同 secret 重复提交也产生不同密文。客户端不得提交
  ciphertext/key_id/metadata_version，出现即 422 `unknown_vault_field`。更新审计只记录资源 id、
  最终 kind 与 result=ok，不记录旧/新 secret、口令、密文或 key_id。
- 撤销用 `{"revoked":true}`；重复幂等 200。`{"revoked":false}` 返回 400 `invalid_vault_request`。
DELETE：未撤销/已撤销但被 machine 引用都返回 409 `credential_in_use`；无引用硬删除 204；
重复 DELETE 返回 404。本阶段没有 unrevoke。

#### 写事务与锁顺序（强制的并发语义）

所有 vault 写操作只通过 core service 的一个同步入口执行，handler 不拼接多语句事务。HTTP 异步
handler 用 `spawn_blocking` 包住同步 DB service；每个事务使用 `BEGIN IMMEDIATE`，从第一句起拿
SQLite 写锁。禁止在锁外先查引用/归属再单独写入。统一顺序：

1. `BEGIN IMMEDIATE`；busy timeout 到点映射 503 `vault_unavailable`，不自动重试写事务；
2. 在事务内验证 session owner、目标资源、credential/host-key 归属与状态、唯一约束和引用；
3. 执行 DML 与成功审计；
4. 提交。任何错误/审计失败整体回滚；唯一约束/FK 竞态映射为对应 409，不冒泡 500。

因此 machine 创建/改绑与 credential/host-key 删除天然串行化：删除事务持有写锁时，创建/改绑
等待；创建/改绑提交后，删除事务重新看到新引用并返回 409。不能先删资源再检查，也不能仅依赖
应用层 Mutex（重启/多连接/CLI 不共享它）。`DELETE /machines/{id}` 本身只删除 machine 行；
credential/host-key DELETE 的引用检查与 DELETE 同事务，RESTRICT 是竞态兜底而非正常控制流。

补充测试：用两个连接/线程分别竞争“machine 改绑 credential”与“旧 credential DELETE”，结果只能
是改绑成功且旧资源删除 409 in_use，或删除成功且改绑 404；不得出现 500、孤儿或部分更新。
同 owner endpoint/host-key 唯一约束竞争映射 409。

#### Host key

`POST /host-keys`：

```json
{"algorithm":"ssh-ed25519","public_key":"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI… admin@example","state":"pending"}
```

algorithm/public_key 必填；state 仅 pending/rejected，默认 pending。阶段 A 使用严格 OpenSSH
公钥解析，不调用 ssh-keygen 或任何子进程：只接受一行 `type base64 [comment]`；拒空行、多行、
CR/LF/控制字符、非法 base64、非法 SSH wire blob、算法 token 与 wire blob 内算法不一致、重复/缺失
字段、非法 RSA/EC 参数、尾随 token/垃圾字节。注释可省略；有注释时只允许一个空白分隔的字段且
不得再含空白/控制字符。算法仅允许 `ssh-ed25519`、`ecdsa-sha2-nistp256`、`ecdsa-sha2-nistp384`、
`ssh-rsa`，并与请求 algorithm 完全一致。公钥原文 64–2,048 字节；fingerprint 只对解码后的 SSH
public-key wire blob 计算 SHA-256。重复 fingerprint 返回 409 `host_key_exists`。响应：

```json
{"id":"mhk_…","algorithm":"ssh-ed25519","fingerprint_sha256":"<64 lowercase hex>","state":"pending","verified_at":null,"created_at":1767225600,"updated_at":1767225600}
```

列表/单项不返回 public_key。host-key 无撤销字段；列表接受并忽略 include_revoked 以保持客户端
一致。DELETE 被引用返回 409 `host_key_in_use`，否则硬删除 204。本阶段不提供信任/替换/发现动作。

#### Machine

`POST /machines`：

```json
{"adapter":"ssh","endpoint_host":"203.0.113.10","port":22,"username":"deploy","credential_ref":"vc_…","host_key_ref":"mhk_…","enabled":true}
```

- adapter 仅 ssh，默认 ssh；只是枚举元数据，不代表存在 adapter。
- credential/host-key 必须属于当前 owner；不存在或跨 owner 统一 404 `vault_not_found`。
- credential 已撤销返回 409 `credential_revoked`；host-key rejected 返回 409 `host_key_rejected`。
- pending host key 允许保存元数据，但 service 强制 enabled=false 并返回实际值；verified 才允许
  enabled=true（阶段 A 无接口创建 verified）。请求 `name` 等未知字段返回 422。
- host 接受 DNS hostname、IPv4、IPv6 字面量（IPv6 不加方括号）；禁 userinfo、路径、query、
  fragment、控制字符、首尾空格和尾点。不解析 DNS、不发起连接。
- 同 owner+adapter+host+port 未撤销冲突返回 409 `machine_endpoint_exists`；同 owner+host_key_ref
  未撤销冲突返回 409 `machine_host_key_in_use`。

响应：

```json
{"id":"mc_…","owner_user_id":1,"adapter":"ssh","endpoint_host":"203.0.113.10","port":22,"username":"deploy","credential_ref":"vc_…","host_key_ref":"mhk_…","enabled":false,"host_key_state":"pending","revoked_at":null,"created_at":1767225600,"updated_at":1767225600}
```

PATCH 可改 endpoint_host/port/username/credential_ref/host_key_ref/enabled/revoked；不允许改
adapter/owner/id/时间戳/host_key_state。每次改引用都重新校验归属、撤销、状态、唯一约束；响应中的
host_key_state 由 JOIN 实时派生，不写缓存。enabled=false 是暂停；revoked=true 设 enabled=false 且
不可复活。已撤销 machine 的修改返回 409 `vault_revoked`，重复 revoked=true 幂等 200。DELETE 硬删
机器元数据，204；重复 404。

#### 错误码

| HTTP | code | 含义 |
|---:|---|---|
| 400 | `invalid_vault_request` | 空 PATCH、非法 revoked:false 等 |
| 401 | `unauthorized` | 无/失效 session，或存在任何 API Key 认证头 |
| 401 | `session_idle_timeout` | 复用现有空闲超时码 |
| 403 | `must_change_password` | 复用现有 must-change 闸 |
| 404 | `vault_not_found` | 不存在、硬删除、跨 owner、引用不存在/跨 owner |
| 409 | `vault_revoked` | 对已撤销资源做不允许的更新 |
| 409 | `credential_in_use` / `host_key_in_use` | 删除仍被引用的资源 |
| 409 | `credential_kind_locked` | credential 被 machine 引用时尝试改变 kind |
| 409 | `credential_revoked` / `host_key_rejected` | machine 引用无效状态资源 |
| 409 | `host_key_exists` | fingerprint 重复 |
| 409 | `machine_endpoint_exists` / `machine_host_key_in_use` | 唯一约束冲突 |
| 413 | `vault_body_too_large` | body 超过 65,536 |
| 422 | `invalid_vault_secret` | kind/payload/PEM/passphrase 组合非法 |
| 422 | `invalid_vault_metadata` | name/host/port/username/时间/长度非法 |
| 422 | `unknown_vault_field` | 未知或重复 JSON 字段 |
| 500 | `vault_internal_error` | 内部错误，不回显底层原因 |
| 503 | `vault_unavailable` | 主密钥不可用或 busy timeout，不自动初始化/重试写入 |

认证拒绝优先于 body 解析。唯一约束竞态映射为上述 409，不能冒泡 500。

### 2.6 审计与集中 SecretString / redaction

#### 审计

数据变更与成功审计在同一事务，审计失败整个写回滚：

```text
vault_credential_created / updated / revoked / deleted
vault_host_key_created / deleted
vault_machine_created / updated / revoked / deleted
vault_operation_denied
```

detail 只允许固定 JSON，如 `{"resource_id":"vc_…","kind":"password","result":"ok"}` 或
`{"result":"denied","reason":"owner_mismatch"}`。不得含 name、host、username、公钥、fingerprint、
URL、secret、密文、key_id 或原始错误。CLI rekey 的汇总输出只含各表计数；逐行 rekey 不产生含
payload 的审计。拒绝审计不知道 id 时只写固定 reason code。

#### 最小集中实现

`crates/core/src/secret.rs`：

```rust
pub struct SecretString(Zeroizing<String>); // 不实现 Clone/Debug/Display/Serialize
pub struct SecretBytes(Zeroizing<Vec<u8>>); // 不实现 Clone/Debug/Display/Serialize
```

- 只提供受控 expose_secret、UTF-8/字节构造和显式 zeroize；不提供 Deref/AsRef/Into<String>。
- password/token/passphrase 用 SecretString；PEM 用 SecretBytes；payload 缓冲用 Zeroizing<Vec<u8>>。
- HTTP DTO 由 wrapper 的自定义 Deserialize 直接接收，避免业务代码显式先创建普通 String；但 serde_json
  visitor 仍可能产生普通 String/字节副本。wrapper 的价值是阻止意外 Debug/Clone/Serialize/Display
  并尽量减少受控代码中的复制，**不能声称零副本**。serde/第三方内部副本与栈残留仍是残余风险。
- wrapper 不能进 json!、tracing、Db::audit、ApiError 或响应 Serialize；靠不实现 trait 让误用编译失败。
- 不承诺消除栈残留、realloc 副本、swap、core dump 或第三方库内部复制。

`crates/core/src/redaction.rs`：

```text
SecretRedactor::with_capacity(max_entries)
register(&SecretString) -> Result<(), RedactionError>
redact_text(&str, max_output_bytes) -> String
redact_json(&mut Value) -> Result<(), RedactionError>
```

最多 64 个 canary、每个 256 字节；去重后按长度降序精确替换为 `<redacted>`；空值不注册，超限明确
失败。阶段 A 只接 vault 的日志/审计/HTTP 错误边界，不重写 playbook/Bot/磁盘 redaction，不扩大
工具面。形状检测只是纵深防御；响应不构造 secret 字段是主防线。不能声称覆盖任意编码、远端回显、
截断 secret 或第三方副本。

### 2.7 rekey、失败回滚与备份恢复

#### rekey

#### 有界遍历预算（rekey 与备份恢复共用）

vault 验证不得一次性 `SELECT *` 收集全部行或明文。固定上限：

- 最多 10,000 行 credential（含已撤销）；
- 所有行 `encrypted_secret_blob` 长度合计最多 512 MiB（536,870,912 字节）；
- 单次验证最多 30 秒；使用可注入时钟/截止时间，超时即回滚/失败。

实现先在有界批次中读取 `id, owner_user_id, kind, length(encrypted_secret_blob)` 并累计检查，
使用 `ORDER BY id` 的 keyset 分页（每批最多 64 行，id 为主键，更新不改变排序），不使用无限 OFFSET
深分页。单行仍按 65,812 字节上限读取；不能先分配由总字节预算推导的巨大 Vec。计数/字节累计使用
checked 数学；一旦计数/字节和超过上限立即停止并返回稳定错误 `vault_validation_too_large`，时间到返回
`vault_validation_timeout`；这两个是 core/CLI/backup 稳定错误类别，不新增 vault HTTP 路由。
备份恢复把这两类映射为 `vault_integrity_failed` 的稳定原因码，仍触发旧目录回滚。
备份创建端也执行同一 count/sum 预检，超限拒绝生成“看似成功但无法验证”的备份。
CLI/备份错误只带类别和计数，不带行内容。

保持 CLI 现有顺序，只扩展 `Db::reencrypt_secrets`：

1. CLI 预检确认词、root、DataDirLock、旧 key 备份一致，并确认不存在 rekey.pending；
2. 在改 DB 前创建并 fsync 无密钥 `rekey.pending` 标记；
3. 打开事务 `BEGIN IMMEDIATE`，继续重加密旧五类列；
4. 按有界预算遍历 vault 全部行（含已撤销），用 DB id/owner/kind 校验 header/AAD/key_id、GCM、payload；
5. 用同一个新 MasterKey 重新生成 nonce、重新计算 key_id 和完整 envelope，同时更新 BLOB 与 key_id；
6. metadata_version 保持 1；任一行失败全部回滚；
7. `RekeyReport` 增加 `vault_credentials: usize`，total() 与 CLI 输出包含计数；
8. 提交 DB 后原子替换 master.key，校验成功后才删除标记；不得先换 key。

失败语义：

- 提交前失败：DB 回滚、key 未改、标记保留；确认旧 key 正常后人工删标记重试。
- DB 提交后换 key 前失败：DB 已全变，旧 key 仍在；保留标记并拒绝 serve。恢复操作前 DB+key 备份，
  或完成新 key 写入并核验后删标记，不自动选择。
- key 写入结果不确定：沿用 `write_outcome_uncertain`，先比较当前 key 与旧备份，不能仅凭错误判断。
- 标记删除失败：轮换已成功但 serve 继续拒绝；人工核验后删标记。
- rekey 后旧 key 解不开、新 key 能解开，重启后可读；不实现自动回滚已提交事务或后台 rekey。

#### 备份与恢复

- `VACUUM INTO` 自动包含新表，不另建 vault 备份目录。默认 ZAOBOTENC 备份含 DB 与 master.key，
  因此含 vault 密文；继续明示“备份含主密钥，泄露等于泄露全部凭证”。
- staging/临时文件维持 0700/0600；canary 不得进入 MANIFEST、报告、日志或错误。
- 在恢复链路增加不输出明文的 vault 完整性校验：用归档内 master.key 与 DB 行元数据按上一节
  行数/总字节/时间预算逐批验证 header、key_id、GCM、canonical payload 和长度；失败返回稳定
  `vault_integrity_failed` 原因码（含 `vault_validation_too_large` / `vault_validation_timeout`），
  不打印行内容。
- 推荐放在 extract_and_verify 成功路径、tighten_database_modes 之前；失败触发既有旧目录回滚。
  备份创建端至少确认快照表存在、行数一致，不以 roundtrip 代替验收。
- 旧 schema 备份可没有 vault 表：允许恢复后 Db::open 迁移出空表，不伪造数据；新 schema 缺表/错表
  必须失败。错口令、错 master.key、交换行、截断、缺表均失败关闭。
- 恢复必须使用归档内 DB+master.key；停面板、DataDirLock、WAL 检查、旧目录保留、权限收紧和失败
  回滚沿用现有实现，不绕过。

### 2.8 允许修改文件、实施步骤与测试

#### 精确允许清单

```text
Cargo.toml                             仅独立 vault crate 方案下增加 member/dependency
Cargo.lock                             仅实际依赖变化生成
crates/core/Cargo.toml                 仅必要 zeroize feature
crates/core/src/lib.rs                 注册 vault_crypto/secret/redaction
crates/core/src/crypto.rs              仅最小 key_id/MasterKey 访问，不改旧格式
crates/core/src/vault_crypto.rs        新文件：envelope/payload/AAD/错误、严格 OpenSSH 公钥解析与 fingerprint
crates/core/src/secret.rs              新文件
crates/core/src/redaction.rs           新文件
crates/core/src/db.rs                  新迁移、CRUD、事务审计、rekey
crates/core/src/model.rs               仅新增元数据行类型（如不放 db.rs）
crates/server/src/lib.rs               routes_vault 注册、short 组、窄 body limit
crates/server/src/routes_vault.rs       新文件：API/校验/错误映射/测试
crates/server/src/routes_vault_tests.rs 新文件（如不内联）
crates/server/src/error.rs             仅最小错误扩展
crates/server/src/http_guard.rs        仅 vault body-limit 错误映射需要时
crates/cli/src/main.rs                 rekey 计数/输出/测试
crates/backup/src/backup.rs            vault 恢复完整性校验/测试
crates/backup/src/lib.rs               仅新公开函数需要时
```

可选、需在报告说明理由：

```text
crates/vault/Cargo.toml、crates/vault/src/lib.rs  独立 crate，不得依赖 server/agent/tools
crates/server/src/state.rs                       仅集中 vault service 确需时
crates/server/src/auth.rs                        仅可复用 session-only 拒绝辅助函数
docs/ZAO-V1-使用与安全说明.md                    使用、撤销、备份、残余风险
docs/verify/zao-v1-stage-a/                      验收证据
```

默认采用 **core 模块 + server 路由**，不新建 crate。禁止修改 Agent/Bot 工具 allowlist、
`crates/tools/**`、`crates/bot/**`、MCP 工具清单、API Key scope、部署/systemd/Nginx、前端、
无关备份格式、旧五类加密格式。越过清单先停止并请求规划者确认。

#### 实施步骤

1. 接缝复核：确认 ZAO-01 合并，重读 crypto/db/auth/lib/CLI rekey/backup，记录实际迁移号与差异。
2. 核心 crypto：envelope、canonical AAD/payload、typed secret、错误/长度/key_id；先写黄金字节测试。
3. secret 边界：SecretString/SecretBytes/redactor，只接 vault。
4. schema/service：IMMEDIATE 迁移、owner CRUD、事务内引用/kind 锁、撤销/删除、唯一约束、JOIN
   状态派生、事务审计与 DB/并发测试。
5. HTTP：session-only 拒绝、DTO/错误码/分页/body limit、认证与无 secret 响应测试。
6. rekey：同事务扩展、报告/CLI、成功/错 key/损坏/后表失败全回滚测试。
7. 备份恢复：一致快照、完整性校验、错 key/错行/回滚测试。
8. FRF 聚焦测试，保存退出码、测试名和断言；不跑全量 check。
9. 自审：修改文件、canary、无远程路径、无工具面扩大；交接独立验收，不自行推进 B/C/D。

#### FRF 命令

从 `E:\ROOT\ZaoBot` 执行；只用临时 DB/key 和伪 secret，不连接真实机器：

```bash
python scripts/devbox.py test -p zaobot-core --filter vault
python scripts/devbox.py test -p zaobot-core --filter rekey
python scripts/devbox.py test -p zaobot-server --filter vault
python scripts/devbox.py test -p zaobot-server --filter api_key
python scripts/devbox.py test -p zaobot-backup --filter vault
python scripts/devbox.py test -p zaobot-backup --filter restore
python scripts/devbox.py test -p zaobot-cli --filter rekey
python scripts/devbox.py fmt-check
```

旧五类回归加跑：

```bash
python scripts/devbox.py test -p zaobot-core --filter rekey_roundtrips_all_five_secret_columns
python scripts/devbox.py test -p zaobot-cli --filter rekey_rotates_database_and_master_key_without_printing_secrets
```

不运行 devbox check、workspace 全量、无关冒烟、preview、push、deploy；Windows 不运行 cargo/npm。

#### 正测与负测矩阵

| 层 | 正测 | 负测 |
|---|---|---|
| envelope | 黄金字节、三类 roundtrip、nonce 随机、重启可解 | AAD 每字段变化、错 key/key_id/id/owner/kind、截断、尾随、非法 magic/version/cipher、超长、非 canonical、非 UTF-8、空 secret |
| payload | password/token/private_key、有/无口令、PEM 边界 | password/token 带口令、未知 kind/字段、重复 key、多个 PEM、额外前导数据、NUL、超限 |
| host key | 四种严格解析算法、合法 base64/blob/comment、fingerprint 黄金值 | 多行、非法 base64、wire 截断/尾随、算法不一致、非法 RSA/EC 参数、多个尾随 token、调用 ssh-keygen 的静态检查 |
| schema | 新库/旧库升级、重复/并发打开、外键、索引、无 host_key_state 冗余列 | 版本常量漂移、DDL 回滚、跨 owner 引用、唯一冲突、撤销引用、user 删除 RESTRICT、FK RESTRICT 竞态 |
| CRUD | 创建/列表/分页/更新/撤销/硬删、共享 credential、无引用改 kind | 跨用户读写删、不存在、复活、重复撤销、in-use 删除、active/paused/revoked machine 引用时改 kind 返回 credential_kind_locked、同引用更新 secret nonce 改变、客户端传 ciphertext/key_id/metadata_version、非法 host/port/username、空 PATCH、状态矛盾 |
| 并发/一致性 | machine 改绑与资源删除竞争、JOIN 状态一致性 | 引用检查后插入导致 RESTRICT 500、孤儿、host_key_state 列/缓存漂移、两连接竞争无部分更新 |
| 认证 | cookie 正常、must-change、空闲超时码 | 无 cookie、有效/无效/空 Bearer/X-API-Key + cookie、跨站写、MCP 无工具、scope 不放宽 |
| 泄漏 | 白名单响应、固定审计、wrapper 无危险 trait | canary 不进 HTTP/error/Debug/log/audit/MANIFEST/SSE/history；BLOB 无明文；redactor 空值/上限/重叠 |
| rekey | vault+旧五类成功、计数、新 key/重启成功 | 任一 vault 坏行全回滚、后表失败回滚前表、key 写入失败/不确定、pending 阻 serve、空 vault 仍验旧 key、10,001 行/总字节超限/超时稳定失败且无部分更新 |
| 备份 | 加密备份含 vault、恢复可解、旧 schema 恢复后迁移 | 错口令/key、交换/截断/缺表/坏 DB、10,001 行/512 MiB/30 秒预算超限、校验失败回滚旧目录、临时文件清理 |
| 边界 | 无网络、无工具新增、无远程路径 | 静态检查 + 测试断言 vault 不在 Bot/MCP/Agent allowlist |

### 2.9 残余风险与验收门槛

必须原样保留的残余风险：

- root 或运行中 ZaoBot 失陷仍可读取主密钥并解密全部 secret；阶段 A 只保护静态 DB/备份泄露。
- 单一 MasterKey 是单点；备份含 master.key 时，归档泄漏与口令泄漏等于全部凭据泄漏。
- Zeroizing/SecretString 不保证零副本，不保证栈残留、realloc、swap、core dump、serde visitor 或
  第三方副本消失。
- 本地撤销/删除不等于上游凭据已轮换；阶段 A 不做上游撤销。
- host key 完整性保护不等于 SSH 安全；阶段 A 不做 TOFU、网络验证或 adapter。
- 恢复校验只证明当前格式可解密，不替代独立安全审计。

验收门槛：

1. 聚焦测试与负测有实际通过证据，不以设计文档代替测试。
2. 响应/审计/日志/Debug/错误无 secret、ciphertext、真实 canary；私钥口令同样不可见。
3. 跨用户、跨 owner 引用、撤销、错 key/kind/version、交换、截断、尾随全部失败关闭。
4. rekey 成功、事务失败回滚、key 写入不确定、重启恢复有测试；旧五类回归通过。
5. 默认加密备份/恢复验证 vault 可解密；错 key/坏归档拒绝且旧目录保留。
6. API Key/MCP/Bot/Agent 不能访问 vault，无工具面扩大，无 SSH/HTTPS/远程执行路径。
7. 报告列实际修改文件、迁移号、测试命令/退出码、偏差与未决问题。
8. 独立验收通过才关闭阶段 A；B/C/D 仍独立评审，不自动推进。

## 3. 阶段 B：Grant + 只读 HTTPS API（暂不派发）

前置：阶段 A 验收、ZAO-01 Bot 授权闭环、ZAO-03 设备/运行身份稳定。

- 新增 `bot_connection_grants`，绑定 Bot/machine/credential/operation/参数约束/有效期；
- 仅一个窄只读 typed HTTPS adapter，固定 operation template；
- 严格 TLS/hostname 校验，禁 userinfo、跨源 redirect、任意模型 URL；
- 有界响应、超时、并发与结构化脱敏错误；
- Bot 只接收 opaque ref 与授权能力，不接收 secret；
- 测试无 grant、跨 Bot/用户、过期/撤销、客户端提权、redirect、证书、慢响应与 canary。

## 4. 阶段 C：SSH 只读 adapter（暂不派发）

前置：阶段 B 的 grant、审计、撤销与脱敏通过独立审查。

- 进程内 SSH，不 shell out 到 ssh，不继承 ambient 配置/agent/known_hosts；
- TOFU 仅发现密钥；人工通过独立可信渠道核对完整 SHA-256 指纹后才允许认证；
- 固定只读操作，禁 forwarding/X11/TCP/stdin/remote dynamic/sudo；
- 有界 channel、输出、超时、并发与取消；
- DNS 解析与实际连接目标一致，防止验证/连接目标分离；
- fake transport 覆盖未知/变化密钥、算法混淆、登记前认证、DNS rebinding、卡住 peer、
  输出上限、撤销活动会话与远端提示注入。

## 5. 阶段 D：获批写操作与生命周期（暂不派发）

- typed mutation、参数约束、审批与幂等查询；
- 写结果未知不盲目重试；
- 凭据 stage → 验证 → 切换引用 → 上游撤销 → 删除本地密文；
- 撤销关闭活动会话并记录审计；不声称撤销等于回滚；
- 备份恢复与 active/retired key 生命周期演练；
- 任何新增 operation 都需独立威胁模型与负测。

## 6. 测试与发布纪律

- 阶段 A 只跑 core/vault/server 相关聚焦测试与备份/rekey 测试；
- 涉及真实网络前必须使用 fake transport/隔离测试服务，不连接用户真实生产机器；
- 不运行无关全量运维冒烟，不打包、不部署；
- “加密 roundtrip 成功”不等于 vault 可发布；所有安全负测必须有实际证据；
- root 或 ZaoBot 进程失陷可解密全部 secret，是必须明示的残余风险，不能声称已隔离。
