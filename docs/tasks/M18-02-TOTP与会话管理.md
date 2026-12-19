# M18-02 两步验证（TOTP）与会话管理

> 依赖 M12-03（LoginGuard、口令闸、ClientIp）、M18-01（无耦合）。
> 先读 `docs/ADR-019-面板访问控制与防火墙.md` 决策三、决策四，
> `crates/server/src/routes.rs` 的登录与改密，`crates/core/src/auth.rs`。
> 迁移编号：**v9**（当前库到 v8；M16-03 证书表、M17-01 数据库凭证都还没实现。
> 迁移号不再预留，一律取落地时的下一个空号；后续任务顺延到 v10、v11…）。
>
> **界面**：本任务只做后端。登录第二步与 TOTP 设置界面由后续前端任务做；
> 在界面落地前，**不要在生产环境用 API 手工开启 TOTP**（当前登录页不认识
> `totp_required`，开启后会无法在页面登录）。

## 可改文件

```
Cargo.toml                         hmac、sha1 两个小 crate
crates/core/Cargo.toml
crates/core/src/totp.rs            新建：base32、HMAC-SHA1、TOTP、恢复码
crates/core/src/lib.rs             pub mod totp
crates/core/src/db.rs              v11 迁移 + TOTP/会话方法
crates/server/src/routes_auth_totp.rs   新建
crates/server/src/routes.rs        登录第一步的分支
crates/server/src/auth.rs          会话 last_seen 更新
crates/server/src/state.rs         challenge 表
crates/server/src/lib.rs           路由
crates/server/src/maintenance.rs   清理过期 challenge？不需要（内存表自己过期）
```

不许碰 `crates/server/web/**`（M18-05 做界面）、`scripts/**`。

## 一、TOTP 算法（`core/src/totp.rs`）

RFC 6238：HMAC-SHA1、6 位、30 秒步长。不自己写 HMAC——用 `hmac` + `sha1` crate。

```rust
pub struct Secret(Vec<u8>);            // 20 字节随机
impl Secret {
    pub fn generate() -> Self;
    pub fn to_base32(&self) -> String;     // RFC 4648 小写无填充
    pub fn from_base32(s: &str) -> Result<Self, String>;   // 大小写不敏感、忽略空格与填充
}
/// now 是 unix 秒，可注入（测试）
pub fn code_at(secret: &Secret, now: u64) -> String;
/// 允许前后各一个窗口（±30 秒）
pub fn verify(secret: &Secret, code: &str, now: u64) -> bool;
/// otpauth://totp/ZaoBot:<user>?secret=<b32>&issuer=ZaoBot&digits=6&period=30
pub fn otpauth_uri(secret: &Secret, username: &str) -> String;
```

- 比较用常量时间（对两个 6 位字符串逐字节异或后判零）
- base32 编解码带 RFC 4648 测试向量（`"12345678901234567890"` 的已知输出）
- 恢复码：10 个，每 10 位，字符集 `[A-Z2-9]`（去掉易混的 0/O/1/I）；
  生成用 `zaobot_core::auth::generate_token` 的随机源，转换即可

## 二、表（v11）

```sql
ALTER TABLE users ADD COLUMN totp_secret_enc TEXT;      -- 主密钥加密；注册中也可以有值
ALTER TABLE users ADD COLUMN totp_enabled INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN totp_recovery_hashes TEXT; -- JSON 数组，SHA-256 十六进制
ALTER TABLE sessions ADD COLUMN last_seen_at INTEGER NOT NULL DEFAULT 0;
```

迁移函数是 **v9**（不是 v11）：库当前到 v8，v9/v10 还没有被别人占用。

- `totp_secret_enc` 用 `MasterKey`（server 层加解密；core 只存取字符串）
- `last_seen_at` 更新：鉴权成功时，如果 `now - last_seen_at >= 3600` 才写；
  写失败只 `warn!`，不影响请求

## 三、登录两步

```
POST /api/auth/login  {username,password}
  → 未开 TOTP：同现在
  → 已开：200 { "totp_required": true, "challenge": "<64 hex>" }
POST /api/auth/login/totp  {challenge, code}
  → 200 {user}（同 login）
```

- challenge 存 `AppState` 的内存表：`Mutex<HashMap<String,(username, ip, expires_at, user_verified)>>`，
  TTL 120 秒，单次使用（取出即删）。上限 10000，超出清过期再淘汰最旧
- 第一步的密码校验照旧走 `PasswordGate`、`LoginGuard`、审计（`login` 审计只在第二步成功时写；
  第一步成功但未完成时写 `login_totp_pending`？——**不写**，避免日志噪音）
- 第二步错误：`LoginGuard::record_fail(ip, username)`；达到阈值照旧锁定。响应 401
  「验证码不正确」，body 与密码错误同形（不区分「验证码错」与「用户不存在」）
- `code` 也接受恢复码：匹配任一 SHA-256 哈希 → 通过并从数组移除该哈希
- challenge 绑定 username 与 IP：提交时不一致 → 401（不提示绑定了什么）

## 四、管理接口

```
POST /auth/totp/setup       （已登录）
→ { secret: "<base32>", uri: "otpauth://…" }        // 生成并加密存入 totp_secret_enc，enabled 仍 0
POST /auth/totp/enable      { code }
→ { recovery_codes: ["…" ×10] }                     // 只显示这一次；enabled=1
POST /auth/totp/disable     { password, code }       // 密码 + (TOTP 或恢复码)
→ { ok: true }
GET  /auth/totp/status      → { enabled, recovery_left }
```

- setup 重复调用会覆盖未启用的 secret；已启用时 setup → 400「先关闭两步验证」
- enable 的 code 用刚生成的 secret 校验；失败 401
- disable 后清空三个字段
- 审计：`totp_enabled`、`totp_disabled`（user + ip）

## 五、会话管理

```
GET    /api/auth/sessions          → { items: [ {id, created_at, last_seen_at, ip, user_agent, current} ] }
DELETE /api/auth/sessions/{id}     → { ok }        // 不存在或别人的 → 404
DELETE /api/auth/sessions          → { ok, revoked: N }   // 除当前之外全部
```

- `id` 是 token 哈希的前 8 位（够辨识，不能反推；接口只在该用户自己的会话里匹配）
- 审计：`session_revoked`（detail 里是 id 与「单个/全部」）
- 改密后全量失效的既有行为不变

## 六、测试（≥ 24）

| 组 | 用例 |
|---|---|
| base32 | RFC 向量编解码往返；小写输入；带空格；非法字符 |
| TOTP | 固定时间与固定密钥的已知 6 位值；±30 秒内通过、±60 秒拒绝；前导零保留 |
| 恢复码 | 生成 10 个、字符集正确；哈希匹配一次后不再通过 |
| 迁移 | 空库到 v9；v8 升级保留数据 |
| 登录 | 未开 TOTP 同现在；已开返回 challenge；challenge 单次（第二次 401）；过期（注入时钟）；IP 不符 401；第二步错误计入锁定（连错 5 次后 429） |
| 管理 | setup 返回 uri 且 secret 入库加密；enable 错误码 401；enable 成功后 recovery 10 个且只返回一次；disable 要密码+码；已启用再 setup 400 |
| 状态 | recovery_left 随使用减少 |
| 会话 | 列表含 current；踢单个；踢全部（当前保留）；别人的 id 404；last_seen 一小时节流（两次调用只写一次，用计数桩） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-core
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check
```

## 硬约束

1. 不写 HMAC 实现；用 `hmac`+`sha1`
2. 两步验证失败不得给攻击者任何额外信息（统一 401 文案）
3. challenge 只在内存，进程重启即失效（这是特性，不是缺陷）
4. 恢复码只存哈希，且只在生成时返回一次
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- 第一步成功、第二步不来的 challenge 你怎么清理的（表的上限与淘汰）
- verify 的 ±1 窗口会不会让同一个码在 90 秒内被重放两次（同一 challenge 单次已挡住；
  不同 challenge 呢？）
- 恢复码用 SHA-256 而不是 Argon2 的理由
- 会话 id 取哈希前 8 位，碰撞的可能性与后果
