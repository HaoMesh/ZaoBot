# M12-03 HTTP 加固：真实 IP、跨站防护、响应头、上限

## 先读

- `docs/ADR-013-上线基线.md`（全文。§2 ~ §6 是这个任务要落地的部分）
- `crates/server/src/lib.rs`、`auth.rs`、`state.rs`、`routes.rs`、`error.rs`
- `crates/cli/src/main.rs`、`crates/core/src/config.rs`

## 要修的是什么

一句话：面板是 root 入口，但它现在相信请求头里写的任何东西。

最要紧的一条可以直接复现：

```bash
# 每次换一个伪造的来源，登录锁定永远不触发
for i in $(seq 1 100); do
  curl -s -X POST http://面板/api/auth/login -H "X-Forwarded-For: 10.0.0.$i" \
       -H 'content-type: application/json' -d '{"username":"admin","password":"guess'$i'"}'
done
```

`client_ip()`（`auth.rs:74`）无条件取 `X-Forwarded-For` 首段，而锁定的键是「IP + 用户名」。
审计日志里记的来源 IP 也是攻击者自己填的。

## 可改文件

```
Cargo.toml                              只改 tower-http 那一行的 features
crates/core/src/config.rs               加两个字段
crates/cli/src/main.rs                  CLI 参数、ConnectInfo
crates/server/Cargo.toml                如需开 tower 的 feature
crates/server/src/lib.rs                中间件栈、路由分组
crates/server/src/http_guard.rs         新建：CIDR、XFF 解析、跨站判定、响应头
crates/server/src/auth.rs               ClientIp 提取器、cookie 的 Secure 判定；删掉 client_ip()
crates/server/src/error.rs              新增三个变体
crates/server/src/state.rs              LoginGuard 重写、口令校验闸
crates/server/src/routes.rs             登录的三处收紧 + 换提取器
crates/server/src/routes_agent.rs       ┐
crates/server/src/routes_draft.rs       │
crates/server/src/routes_env.rs         ├ 只把 client_ip(&headers) 换成 ClientIp 提取器，别的不动
crates/server/src/routes_playbook.rs    │
crates/server/src/routes_schedule.rs    ┘
crates/server/src/routes_provider.rs    只补审计的用户与 IP，见第七节
```

不许碰：`crates/server/web/**`、`crates/server/web-tests/**`（前端任务在并行改）、`scripts/**`、
其余 crate。冒烟脚本里的端到端验证由 M12-13 补，不在这个任务里。

## 一、真实客户端 IP（ADR-013 §2）

### 配置

`Config` 加：

```rust
/// 可信代理的 CIDR 列表。只有对端地址落在这里面，才看 X-Forwarded-*。
pub trusted_proxies: Vec<String>,      // 默认 ["127.0.0.1/32", "::1/128"]
/// 强制给会话 cookie 加 Secure。读自 ZAOBOT_SECURE_COOKIE=1。
pub force_secure_cookie: bool,
```

CLI：`--trusted-proxy <CIDR>`（可重复，`global = true`），环境变量 `ZAOBOT_TRUSTED_PROXIES`（逗号分隔）。
给了就**替换**默认值而不是追加（想去掉回环的人得有办法）。启动时逐条解析，
写错的直接启动失败并指出是哪一条——带着一个解析不了的信任名单跑起来，比起不来危险。

`zaobot info` 多打印一行可信代理。

`auth.rs:58` 里每次请求读环境变量的那一行删掉，改读 `cfg.force_secure_cookie`。

### 解析（`http_guard.rs`）

```rust
pub struct Cidr { … }                              // 自己写，IPv4 / IPv6，不引 crate
impl Cidr { pub fn parse(s: &str) -> Result<Self, String>; pub fn contains(&self, ip: IpAddr) -> bool; }

/// peer：TCP 对端。xff：X-Forwarded-For 的原始值（可能没有）。
pub fn resolve_client_ip(peer: IpAddr, xff: Option<&str>, trusted: &[Cidr]) -> IpAddr
```

规则：对端不可信 → 返回对端，头一律忽略。对端可信 → 把 XFF 按逗号拆开，**从右往左**，
返回第一个不在可信名单里的地址；全都可信或全都解析不了 → 返回对端。

IPv4 映射的 IPv6 地址（`::ffff:1.2.3.4`）先归一成 IPv4 再比。裸 IP（不带 `/前缀`）当作 `/32` 或 `/128`。

### 提取器

```rust
pub struct ClientIp(pub String);
impl FromRequestParts<AppState> for ClientIp { … }
```

对端地址从 `parts.extensions` 里的 `ConnectInfo<SocketAddr>` 取。取不到（单元测试里 `oneshot` 没有连接）
时返回 `"local"`，与现在的兜底值一致。

`main.rs`：`axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())`。

**`client_ip(headers)` 这个函数要删掉，不是标记弃用。** 留着它，下一个写路由的人还会用它。
17 处调用点全部改成在处理函数签名里加 `ClientIp(ip): ClientIp`。改完后
`grep -rnw "client_ip(" crates/` 必须为空（词边界匹配；新的 `resolve_client_ip`
是任务书指定的函数名，不受这条影响）。

## 二、跨站请求防护（ADR-013 §3）

`http_guard.rs`：

```rust
pub enum CrossSite { Allow, Deny(&'static str) }
pub fn check_cross_site(method: &Method, headers: &HeaderMap, peer_trusted: bool) -> CrossSite
```

判定表照 ADR-013 §3 那五行。作为中间件挂在 `/api` 子路由上，只对 POST / PUT / PATCH / DELETE 生效。
拒绝时返回 403：

```json
{ "error": "跨站请求被拒绝", "hint": "请从面板自己的页面发起操作" }
```

`Origin` 与 `Host` 的比较：取 `Origin` 的主机与端口部分（去掉 scheme），与 `Host` 头做不区分大小写的比较。
对端是可信代理时，`Host` 不匹配但 `X-Forwarded-Host` 匹配也放行（nginx 默认会把 `Host` 改成上游地址）。

## 三、响应头（ADR-013 §4）

一个中间件，挂在最外层（静态资源与 API 都要有）。头已经存在时不覆盖。

```
X-Content-Type-Options: nosniff
X-Frame-Options: DENY
Referrer-Policy: no-referrer
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Resource-Policy: same-origin
Permissions-Policy: camera=(), microphone=(), geolocation=(), payment=(), usb=()
Content-Security-Policy: <见下>
```

路径以 `/api/` 开头且响应没有 `Cache-Control` 时，补 `Cache-Control: no-store`。
（SSE 响应自己带 `no-cache`，不要盖掉。）

CSP 由一个函数生成：

```rust
pub enum CspProfile { Legacy, Strict }
pub fn content_security_policy(p: CspProfile) -> String
```

| 指令 | Legacy（现在用） | Strict（M12-30 切换后用） |
|---|---|---|
| `default-src` | `'self'` | `'self'` |
| `script-src` | `'self' 'unsafe-inline'` | `'self'` |
| `style-src` | `'self' 'unsafe-inline'` | `'self'` |
| `img-src` | `'self' data:` | `'self' data:` |
| `font-src` | `'self'` | `'self'` |
| `connect-src` | `'self'` | `'self'` |
| `object-src` | `'none'` | `'none'` |
| `frame-ancestors` | `'none'` | `'none'` |
| `base-uri` | `'none'` | `'none'` |
| `form-action` | `'self'` | `'self'` |

本任务里写死用 `Legacy`，用一个 `const CSP_PROFILE` 表达，注释里写明「M12-30 改成 Strict」。
两个档位都要有单测——Strict 现在不用，但它的字符串现在就该是对的。

## 四、上限与兜底（ADR-013 §5）

路由分成两组：

| 组 | 路由 | 处理时间上限 |
|---|---|---|
| 长 | `/bot/chat`、`/playbooks/{id}/run`、`/drafts/{id}/approve`、`/schedules/{id}/run`、`/env/scan`、`/env/adopt`、`/env/release` | 无 |
| 短 | 其余全部 | 30 s |

超时返回 504 与统一错误体（不要用 `TimeoutLayer` 默认的空 body 408）：

```json
{ "error": "处理超时（30 秒）", "hint": "稍后重试；持续出现请查看面板日志" }
```

请求体上限：`/api` 整体 `DefaultBodyLimit::max(1 MB)`，超出时的 413 也要是统一错误体。

panic：`CatchPanicLayer`，返回 500 `{"error":"服务器内部错误","hint":"详情已记入面板日志"}`，
`tracing::error!` 记下 panic 信息。

`error.rs` 新增变体：`Forbidden(String)` → 403、`Timeout` → 504、`Busy(String)` → 429。

## 五、登录的三处收紧（ADR-013 §6）

### 1. 时序

`routes.rs:65` 现在是「用户不存在 → 直接 `false`」。改成：用户不存在时对一个假哈希做一次真的 Argon2 校验。
假哈希用进程级 `OnceLock<String>` 懒初始化（对一个固定字符串调 `hash_password` 一次），
不要每次请求现算——那样反而让「用户不存在」这条路径更慢，方向反了。

### 2. `LoginGuard` 重写

现在的实现有三个问题：`fails` 只增不减（三天前输错的两次到今天还算数）；`sweep()` 从来没人调，
而且它的保留条件是 `fails > 0`，等于永不清理；键的数量没有上限。

新的语义：

- 窗口计数：15 分钟内的失败次数。窗口外的失败不算
- 两个键：`{ip}|{username}` 阈值 5、`{ip}|*` 阈值 20，任一达到都锁 300 秒
- 登录成功只清 `{ip}|{username}`，不清 `{ip}|*`
- 表项上限 10000。超出时先清过期项，还超就淘汰最久没更新的
- `sweep` 由一个每 60 秒的后台任务调用（在 `main.rs` 里与 scheduler、sampler 一起起）

对外方法名尽量不变（`check` / `record_fail` / `clear`），现有两条单测 `locks_after_five_failures`、
`clear_unlocks` 的断言不许改（实现可以改）。

### 3. 口令校验进阻塞池，并限并发

`verify_password` 与 `hash_password` 是 CPU 密集的，现在直接在异步处理函数里调，
每次占住一个运行时线程几十毫秒。改成：

```rust
// state.rs
pub struct PasswordGate { sem: Semaphore /* 4 */ }
impl PasswordGate {
    pub async fn verify(&self, password: String, hash: String) -> Result<bool, ApiError>;
    pub async fn hash(&self, password: String) -> Result<String, ApiError>;
}
```

内部 `acquire` 最多等 5 秒，拿不到返回 `ApiError::Busy("登录请求过多，请稍后重试")`；
拿到后 `spawn_blocking`。登录与改密都走它。

### 4. 登录接口不外泄内部错误

`login` 里所有 `?` 抛出的内部错误（数据库、审计写入）映射成
`ApiError::Internal("登录服务暂时不可用")`，原始错误 `tracing::error!`。
别的接口不动——那些是已登录的管理员在排障，细节对他有用。

## 六、cookie 的 `Secure`

```rust
pub fn session_cookie(token: &str, secure: bool) -> HeaderValue
pub fn clear_cookie(secure: bool) -> HeaderValue
```

`secure` 的判定收成一个提取器 `IsHttps(bool)`：`cfg.force_secure_cookie`，
或者「对端可信 且 `X-Forwarded-Proto` 是 `https`」。内置 TLS 是 M18 的事，到时在这里加第三个条件。

## 七、模型配置的审计没有记是谁改的

`routes_provider.rs` 里六处 `state.db.audit(None, None, None, …)`：新增、修改、删除、设默认、探测模型配置，
审计记录里**用户与来源 IP 都是空的**。这些操作动的是按量计费的 API Key——恰恰是最该知道「谁、从哪」的。

每个处理函数已经有 `AuthUser(_)`，把下划线换成名字、加上 `ClientIp`，传进 `audit`。别的一行不动。
加一条测试：新增一个 provider 之后，最近一条审计的 `username` 与 `ip` 都不为空。

顺手 `grep -rn "audit(None, None, None" crates/server/src/`，把结果列进回复（不在本任务范围内的不要改）。

## 单测（≥ 30，全部写在 `crates/server`）

处理函数级的测试用 `oneshot`，需要对端地址时手工塞扩展：

```rust
let mut req = Request::builder()…body(…).unwrap();
req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([203,0,113,7], 40000))));
```

| 组 | 用例 |
|---|---|
| CIDR | `10.0.0.0/8` 含 `10.1.2.3`；不含 `11.0.0.1`；`/32`；`/0`；IPv6 `fd00::/8`；`::ffff:10.0.0.1` 命中 `10.0.0.0/8`；`10.0.0.0/33`、`abc`、空串解析失败 |
| XFF | 对端不可信 + 伪造头 → 对端；对端可信 + 单跳；对端可信 + 多跳取最右的不可信；全部可信 → 对端；头是垃圾 → 对端；没有头 → 对端 |
| **绕过** | 同一个对端地址、每次不同的 `X-Forwarded-For`、同一个用户名连错 5 次 → 第 6 次是 429。**这条是本任务存在的理由，必须有** |
| 审计 | 上一条之后，审计表里 `login_failed` 记录的 IP 是对端地址，不是伪造的那些 |
| 按 IP 计数 | 同一个对端、20 个不同用户名各错一次 → 第 21 次是 429 |
| 窗口 | 4 次失败后把时间拨过 15 分钟，再失败 1 次不锁（`LoginGuard` 的时钟要可注入） |
| 上限 | 塞 10001 个键，表的大小不超过 10000 |
| 跨站 | ADR-013 §3 表里的五行各一条；GET 不受影响；`Origin: null` 拒绝；可信代理 + `X-Forwarded-Host` 匹配放行 |
| 响应头 | `/api/health` 与 `/` 各自带齐七个头；`/api/health` 有 `no-store`；SSE 路由的 `Cache-Control` 没被改 |
| CSP | 两个档位的完整字符串；Strict 里没有 `unsafe-inline` |
| 上限 | 2 MB 的 JSON body → 413 且是统一错误体 |
| 超时 | 测试里挂一个 `sleep` 的路由进「短」组，时间上限调成 50ms → 504 且是统一错误体 |
| panic | 测试里挂一个 `panic!` 的路由 → 500 且是统一错误体，后续请求照常服务 |
| 口令闸 | 并发 12 个校验，同时在跑的不超过 4（用计数器断言） |
| cookie | `force_secure_cookie` → 有 `Secure`；可信代理 + XFP https → 有；不可信对端 + XFP https → 没有 |
| 登录 | 用户不存在与口令错误返回同样的状态码与 body；现有四条路由测试原样通过 |

## 验收

```bash
python scripts/devbox.py check                 # CHECK OK …
grep -rnw "client_ip(" crates/                 # 空（用词边界：resolve_client_ip 是保留的新函数）
grep -rn "ZAOBOT_SECURE_COOKIE" crates/server/  # 空（只该出现在 core/config.rs 与 cli）
python scripts/smoke-agent.py                  # 16 段 208 用例全过——curl 不带 Origin / Sec-Fetch-Site，应全部放行
node scripts/check-web.mjs                     # 308 条全过
```

然后手工验一次那个绕过（在 FRF 的冒烟实例或预览实例上，用一个不存在的用户名，不要把 admin 锁住）：

```bash
python scripts/devbox.py preview start
for i in 1 2 3 4 5 6; do
  curl -s -o /dev/null -w '%{http_code}\n' -X POST http://192.168.5.105:20090/api/auth/login \
    -H "X-Forwarded-For: 10.9.9.$i" -H 'content-type: application/json' \
    -d '{"username":"nobody-m1203","password":"x"}'
done                                            # 应为 401 ×5 然后 429
curl -sI http://192.168.5.105:20090/ | grep -i -E 'content-security|x-frame|nosniff'
python scripts/devbox.py preview stop
```

把这两段的真实输出贴进回复。

## 硬约束

1. 不在 Windows 上跑 cargo，一切走 `python scripts/devbox.py`
2. 不引新的第三方 crate。`tower-http` 开 feature 可以（`catch-panic`、`timeout`、`limit`、`set-header` 按需）
3. 路由的**路径与响应体形状一个都不许变**——前端正在并行重写，它依赖现有契约。
   新增的只有：三种新的错误状态码（403 / 504 / 429 Busy），body 仍是 `{error, hint}`
4. 旧前端必须照常工作：Legacy CSP 允许内联，跨站判定对同源请求放行
5. 「可改文件」之外不改。`routes_*.rs` 里除了换提取器，别的一行不动
6. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `check` 的最后一行；测试数从多少到多少
- 手工验证那两段的输出
- `resolve_client_ip` 的实现贴出来；「从右往左」你是怎么理解的，为什么不取首段
- 跨站判定里「两个头都没有就放行」你是否同意（**不同意就说理由**）
- `LoginGuard` 旧实现你确认了哪些问题（`sweep` 是否真的没人调）
- 路由分组时有没有拿不准该放「长」还是「短」的
- 这次改动之后，面板放在 nginx 反代后面时，用户需要在 nginx 里配什么才能正常工作（给一段最小配置）
- 你在读代码时看到的、不在本任务范围内的其他安全问题（列出来，不要修）
