# S-04a `crates/waf`：规则模型、配置生成与拦截日志解析

> 上线冲刺（ADR-022 决策二）。这是 WAF v1 的纯逻辑层：**不执行任何命令、不写文件、不依赖网络**。
> 上一条任务（S-04b）负责把这里生成的文本落盘、`nginx -t`、reload 与接口。
> 先读：`docs/ADR-022-上线冲刺与安全中心.md` 决策二、
> `crates/playbook/playbooks/site_create.yaml`（现有站点配置的形状）、
> `crates/discover/src/webserver.rs`（include 文件路径的探测）。

## 做到什么

一个纯函数 crate：输入 `WafSettings` 与路径参数，输出三份 nginx 配置文本
（`http.conf` / `server.conf` / `ip-lists.conf`）与一个拦截日志解析器。
所有输出可被 golden 测试逐字锁定；任何用户输入都不能产生语法上会破坏
nginx 配置的文本。

## 可改文件

```
Cargo.toml                        workspace members 加 crates/waf
crates/waf/Cargo.toml             新建（package name = zaobot-waf）
crates/waf/src/lib.rs             公开 API
crates/waf/src/settings.rs        设置模型、默认值、校验
crates/waf/src/generate.rs        nginx 配置生成
crates/waf/src/logs.rs            block.log 解析与统计
```

不许碰：`crates/playbook`、`crates/server`、`crates/discover`、`crates/tools`、`scripts/**`、web/**。
依赖只用 workspace 已有的 `serde` / `serde_json`，**不引新 crate**（不引 regex；nginx 模式本身是 PCRE，
用字符集校验 + 由后续 `nginx -t` 兜底）。

## 一、设置模型（`settings.rs`）

```rust
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WafSettings {
    pub enabled: bool,                 // 默认 false
    pub rate: RateLimit,               // enabled/rps/burst/conn
    pub allow_methods: Vec<String>,    // 默认 GET/POST/HEAD
    pub block_empty_ua: bool,          // 默认 true
    pub blocked_uas: Vec<String>,      // 逐条 nginx 模式（不区分大小写）
    pub sensitive_paths: Vec<String>,  // 逐条模式，匹配 $request_uri
    pub blocked_exts: Vec<String>,     // 如 .bak .sql .tar.gz（后缀匹配）
    pub rules: Vec<SignatureRule>,     // 内置签名，可逐条 disable
    pub custom_rules: Vec<CustomRule>, // 自定义，逐条 enabled
    pub ip_whitelist: Vec<String>,     // 单 IP 或 CIDR
    pub ip_blacklist: Vec<String>,
    pub http: HttpLimits,              // 超时与体积
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RateLimit { pub enabled: bool, pub rps: u32, pub burst: u32, pub conn: u32 }
// 默认 enabled=true, rps=20, burst=40, conn=50
```

内置签名（`rules` 初始值；id 固定，UI 用 id 开关）：

| id | 名称 | 目标 | 说明 |
|---|---|---|---|
| `sqli` | SQL 注入 | args | 引号 + union/select/benchmark/sleep/信息模式 等组合 |
| `xss` | XSS | args | `<script`、`onerror=`、`javascript:`、`document.cookie` 等 |
| `lfi` | 文件包含/穿越 | uri + args | `../` 编码形式、`/etc/passwd`、`php://` |
| `rce` | 命令执行 | args | `;wget`、`|curl`、`` ` ` ``、`$(`、`/bin/sh` 等 |
| `scanner` | 扫描器 UA | ua | sqlmap/nikto/nmap/masscan/acunetix 等 |
| `sensitive` | 敏感文件 | uri | `/.git/`、`/.env`、`/.svn/`、`/wp-config.php`、备份后缀 |

- 规则模式统一写成 nginx `map` 的正则；大小写不敏感用 `~*`
- `validate()`：
  - IP/CIDR 用 `std::net::IpAddr` 解析（CIDR 段校验前缀长度）
  - 用户模式：长度 ≤ 512；**禁止** `\r` `\n` `;` `{` `}` `"` 与 NUL；
    禁止以 `{` 开头；`custom_rules` 最多 50 条，`ip_*` 各最多 500 条
  - 方法只允许 `GET/POST/HEAD/PUT/DELETE/OPTIONS/PATCH/CONNECT/TRACE` 中出现的子集
  - rps 1..=10000、burst 0..=10000、conn 0..=1000；超时 5..=120 秒；max body 1KB..=100MB
- 提供 `WafSettings::default()` 与 `validate() -> Result<(), String>`（错误消息直接可展示）

## 二、配置生成（`generate.rs`）

```rust
pub struct WafPaths {
    pub data_dir: String,        // 例如 /var/lib/zaobot
}
pub struct WafConfig { pub http: String, pub server: String, pub ip_lists: String }

pub fn generate(s: &WafSettings, p: &WafPaths) -> Result<WafConfig, String>;
```

`http.conf`（被 `00-zaobot.conf` include，http 上下文）：

```
# 由 ZaoBot 生成（WAF v1）—— 手改会被下一次应用覆盖
server_tokens off;
client_body_timeout <n>s;
client_header_timeout <n>s;
client_max_body_size <n>;

# IP 白名单先行（第一个匹配生效），其后才是黑名单
allow <cidr|ip>;
...
deny <ip>;
...

limit_req_zone $binary_remote_addr zone=zaobot_waf_req:10m rate=<rps>r/s;
limit_conn_zone $binary_remote_addr zone=zaobot_waf_conn:10m;

map $http_user_agent $waf_ua_hit { default 0; "" 1; ~*"pattern" 1; ... }
map "$request_method" $waf_method_hit { default 1; "GET" 0; ... }
map $request_uri $waf_path_hit { default 0; ~*"pattern" 1; ... }
map $request_uri $waf_ext_hit { default 0; ~*"\.(bak|sql|tar\.gz)$" 1; }
map $args $waf_args_hit { default 0; <每条启用的 args 规则> }
map $uri $waf_uri_hit { default 0; <每条启用的 uri 规则> }
map $waf_rule $waf_loggable { default 0; "" 0; ~.+ 1; }
```

`server.conf`（被面板管理的站点 server 块 include，server 上下文）：

```
access_log <data_dir>/waf/block.log zaobot_waf if=$waf_loggable;
limit_req zone=zaobot_waf_req burst=<burst> nodelay;
limit_conn zaobot_waf_conn <conn>;

if ($waf_method_hit) { set $waf_rule "method"; return 403; }
if ($waf_ua_hit)     { set $waf_rule "ua";     return 403; }
if ($waf_ext_hit)    { set $waf_rule "ext";    return 403; }
if ($waf_path_hit)   { set $waf_rule "path";   return 403; }
if ($waf_args_hit)   { set $waf_rule "signature"; return 403; }
if ($waf_uri_hit)    { set $waf_rule "uri";    return 403; }
```

`ip-lists.conf`：只含 `allow`/`deny` 两段（供运行时快速替换；`http.conf` 里
`include` 它，而不是把列表直接写进 `http.conf`，这样封禁不需要重写整份配置）。

`log_format` 定义放 `http.conf`（必须在 `server.conf` 使用之前）：

```
log_format zaobot_waf '$time_iso8601\t$remote_addr\t$host\t"$request"\t$status\t$waf_rule\t"$http_user_agent"';
```

- 生成时对模式里的双引号等字符做拒绝（见上），不做转义——**拒绝比转义可预测**
- `enabled=false` 时 `http.conf`/`server.conf` 输出一段「WAF 已关闭」注释 +
  仅 `server_tokens` 等中性指令；`ip-lists.conf` 仍输出空列表（便于「只封 IP」）
- 所有输出以 `\n` 结尾，UTF-8

## 三、日志解析（`logs.rs`）

`block.log` 每行由上面的 format 产生，字段以 `\t` 分隔（UA 引号内）：

```rust
pub struct BlockEntry { pub at: String, pub ip: String, pub host: String,
                        pub request: String, pub status: u16, pub rule: String,
                        pub user_agent: String }
pub fn parse_line(line: &str) -> Option<BlockEntry>;
pub fn summarize(lines: &[&str], now_unix: i64) -> WafStats;
pub struct WafStats { pub today: u64, pub total: u64, pub last_hour: u64,
                      pub by_rule: Vec<(String,u64)>, pub top_ips: Vec<(String,u64)>,
                      pub trend_24h: Vec<u64> }
```

- 解析失败的行跳过（不 panic），统计只算解析成功的
- `today` 按 `at` 的日期前缀比较（UTC ISO 时间）
- `top_ips` 取前 10；`trend_24h` 固定 24 桶
- UA 里可能有空格和引号；按「最后一个引号前」的字段规则解析（request 是 `"GET /x HTTP/1.1"`，
  UA 是 `"..."`），不简单 `split`

## 四、测试（≥ 24，全部纯函数）

| 组 | 用例 |
|---|---|
| 默认值 | default 序列化稳定；未知字段拒绝 |
| 校验 | 非法 IP/CIDR；模式含 `;{}"\n` 拒绝；方法非法拒绝；rps/burst/conn 越界；自定义规则 >50 拒绝 |
| http 生成 | 默认设置 golden；白名单在 deny 前；每类 map 的分支数量；`rate=20r/s` |
| server 生成 | 规则禁用后对应 `if` 消失；log 行在全部 if 之前；burst/conn 反映设置 |
| ip-lists | 空列表输出空段；IPv6；CIDR |
| 关闭 | enabled=false 时不产生任何 `if` 与 `access_log` |
| 路径 | data_dir 带空格也原样出现在引号里（路径来自服务端配置，不来自用户） |
| 日志 | 正常行、UA 含空格、request 含引号、IPv6、坏行跳过 |
| 统计 | today/total/last_hour/top/trend 的边界（跨日、空输入、300 行） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-waf
python scripts/devbox.py check          # 若其他线都在安静时（不确定就只跑 test -p）
```

crate 必须 `cargo fmt` 干净、clippy 零警告（`devbox.py check` 会查）。

## 硬约束

1. 纯函数，不执行命令、不读写文件系统（测试也不）
2. 不引第三方 crate
3. 用户输入不能产生破坏 nginx 语法的文本——拒绝字符，不做「聪明转义」
4. 生成文本必须可由 S-04b 原样落盘；不要在 crate 里拼绝对路径之外的逻辑
5. `zaobot-waf` 只依赖 serde/serde_json

## 回复里说明

- 内置签名你最终选了哪些模式（逐条列出），以及为什么不在 Rust 侧编译 PCRE
- `server.conf` 里 6 个 `if` 的顺序依据（哪类命中优先）
- `ip-lists.conf` 单独成文件对「封禁不重写整份配置」的作用
- `block.log` 解析里最容易错的一种行（贴出来）
