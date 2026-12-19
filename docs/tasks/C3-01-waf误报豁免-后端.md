# C3-01：WAF 误报豁免（后端：设置模型 + nginx 生成）

> 状态：**待派发**。Cycle 3，2026-12-04。
> 范围：**只改 `crates/waf/**`**（`settings.rs` / `generate.rs` / `lib.rs` 与其内联测试）。
> 依赖：无。前端与 server 在 C3-02。
> **不部署生产**。

## 0. 为什么

WAF v1 目前针对误报只有两个选择：关掉整条签名，或关掉整个 WAF。真实场景里更常见的是
「某一条 API / webhook 路径命中了规则，但这条路径本身是可信的」，用户不应该因此削弱全站防护。

设计参照：Coraza #1503（`ctl:ruleRemoveTargetById` 的 URI 作用域排除；CRS 误报管理的通用需求）。
[corazawaf/coraza#1503](https://github.com/corazawaf/coraza/issues/1503)

**本轮新增**：按「站点（host）+ 路径（`$uri`）」的误报豁免，`exact` / `prefix` 两种匹配；
host 留空表示所有站点。

## 1. 不可动摇的安全性质

1. **零回归**：`exempt_uris` 为空时，`generate()` 的三份输出（http / server / ip_lists）
   必须与改动前**逐字相同**。既有 golden 测试的期望值**一行都不许改**，它们通过即证明零回归。
2. **只中和六类 WAF 命中**：method / ua / ext / path / args / uri 签名。
   **不影响**：
   - IP 白名单与黑名单（`ip-lists.conf` 里的 http 级 `allow/deny`，nginx 在 WAF 之前处理）；
   - `limit_req` / `limit_conn` 限流；
   - `$waf_loggable` 与 `block.log` 的既有语义。
3. **不改变命中优先级与归因**：`$waf_rule` 仍然写 `method` / `ua` / `ext` / `path` / `signature` / `uri`，
   顺序不变；豁免命中时 `$waf_rule` 保持空，因此不写拦截日志。
4. **WAF 关闭时不生成任何豁免内容**（与现状一致：关闭态只有中性响应头）。

## 2. 数据模型（逐字）

在 `crates/waf/src/settings.rs` 增加：

```rust
pub const MAX_URI_EXEMPTIONS: usize = 50;
pub const MAX_EXEMPT_HOST: usize = 253;
pub const MAX_EXEMPT_PATH: usize = 512;

/// 路径匹配方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UriMatch {
    #[default]
    #[serde(rename = "exact")]
    Exact,
    #[serde(rename = "prefix")]
    Prefix,
}

/// 一条误报豁免。`host` 为空 = 所有站点；`path` 按 nginx `$uri`（已解码、不含查询串）匹配。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UriExemption {
    pub host: String,
    pub path: String,
    pub match_kind: UriMatch,
}

impl Default for UriExemption {
    fn default() -> Self {
        Self { host: String::new(), path: String::new(), match_kind: UriMatch::Exact }
    }
}
```

`WafSettings` 增加字段（放在 `custom_rules` 之后、`ip_whitelist` 之前都可以，保持 serde 默认）：

```rust
    /// 误报豁免：按站点 + 路径跳过六类 WAF 命中；见 `UriExemption`。
    pub exempt_uris: Vec<UriExemption>,
```

`Default for WafSettings` 里加 `exempt_uris: Vec::new()`。
`lib.rs` 的 `pub use settings::{…}` 追加导出 `UriExemption, UriMatch, MAX_URI_EXEMPTIONS`（及两个长度常量）。

**JSON 契约（C3-02 依赖，不许改）**：

```json
"exempt_uris": [
  { "host": "example.com", "path": "/api/webhook", "match_kind": "prefix" },
  { "host": "", "path": "/healthz", "match_kind": "exact" }
]
```

## 3. 校验（`WafSettings::validate` 内，新增一段）

错误文案直接展示给用户，用中文，前缀 `exempt_uris[i]`。

| # | 规则 | 说明 |
|---|---|---|
| 1 | 最多 50 条 | `exempt_uris 最多 50 条，收到 N` |
| 2 | `host`：空串或小写域名 | 仅 `a-z 0-9 . -`；长度 ≤253；不以 `.` 开头/结尾；不含 `..`；不含 `*`、`:`、`/`、空白。大写直接报错（提示用小写），**不要**在 validate 里静默改写 |
| 3 | `path`：非空、以 `/` 开头 | 长度 ≤512；只允许 ASCII 可见字符（`0x21..=0x7E`）；禁止空白、控制字符、`?`、`#`、`"`、`;`、`{`、`}`、`\`、`%`。`?`/`#` 不是 `$uri` 的一部分，必须明确拒绝并提示「按 $uri 填写，不含查询串」 |
| 4 | `prefix` 不能是根路径 | `path == "/"` 且 `match_kind == Prefix` → 报错「那等于整站关闭 WAF」。`exact` + `/` 允许（只匹配根路径） |
| 5 | 重复条目 | `(host, path, match_kind)` 完全相同 → 报错「与前面的条目重复」 |

## 4. nginx 生成（`crates/waf/src/generate.rs`）

只在 `s.enabled && !s.exempt_uris.is_empty()` 时启用；否则**完全走现有代码路径**。

### 4.1 豁免 map（http 级）

```
map "$host$uri" $waf_exempt {
    default 0;
    …entries…
}
```

条目生成（`esc()` 复用现有正则转义函数，勿另写一份；它已转义 `. + * ? ( ) [ ] ^ $ | - \`）：

| host | match | 条目 |
|---|---|---|
| 非空 | exact | `"example.com/api/health" 1;`（普通键，逐字匹配 `$host$uri`） |
| 非空 | prefix | `~^example\.com/api/webhook/ 1;` |
| 空 | exact | `~^[^/]+/api/health$ 1;`（`$host` 不含 `/`，`[^/]+` 即任意站点） |
| 空 | prefix | `~^[^/]+/api/webhook/ 1;` |

注意：
- 普通键里 `$host` 已是小写、无端口；C3-01 的校验保证 host 只含安全字符。
- prefix 的正则只锚定开头，不锚定结尾。
- `esc()` 若把 `-` 也转义（现状如此），在正则里同样合法，不要为“好看”去掉。

### 4.2 中和 map（放在所有 `$waf_*_hit` map 之后、`$waf_loggable` 之前）

对 method（始终）与 `active` 为真的每一类生成：

```
map "$waf_method_hit$waf_exempt" $waf_method_block {
    default 0;
    "10" 1;
}
```

即：命中=1 且豁免=1 → block=0；命中=1 且未豁免 → block=1；未命中 → 0。

### 4.3 server 片段

`use_exempt = s.enabled && !s.exempt_uris.is_empty()`：

- `use_exempt == false`：六行 `if` 与现状**逐字节相同**（仍用 `$waf_method_hit` 等）。
- `use_exempt == true`：把每一行的条件变量换成 `$waf_method_block` / `$waf_ua_block` / …，
  `set $waf_rule "…"` 与 `return 403` 原样不变；顺序与对齐空格也保持不变。

> 实现建议：在拼 server 的地方用一个局部 `fn hit(active: bool, name: &str) -> String` 或
> `let var = |n: &str| if use_exempt { format!("$waf_{n}_block") } else { format!("$waf_{n}_hit") };`
> 只在 `use_exempt` 分支走新变量；不要重排 if。

## 5. 测试（≥ 14 条，全部 `#[test]`）

### 5.1 settings（≥ 8）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 默认设置 | `exempt_uris` 为空 |
| 2 | 旧 JSON 反序列化 | 不含 `exempt_uris` 的完整设置 JSON 能解析，字段为 `[]`（兼容旧库） |
| 3 | 合法条目 | host + path + prefix / exact 通过 |
| 4 | host 非法 | 大写、带端口、带 `*`、以 `.` 开头、`..` 各自报错 |
| 5 | path 非法 | 不以 `/` 开头、含 `?`、含空格、含 `%` 各自报错 |
| 6 | prefix 根路径 | `/` + prefix 报错；`/` + exact 通过 |
| 7 | 数量上限 | 51 条报错 |
| 8 | 重复条目 | 完全相同的两条报错 |

### 5.2 generate（≥ 6）

| # | 用例 | 断言 |
|---|---|---|
| 9 | 空豁免零回归 | 输出不含 `$waf_exempt`、不含 `_block`；**既有 golden 测试不改且全部通过** |
| 10 | 站点 + 精确 | map 含 `"example.com/api/health" 1;` |
| 11 | 站点 + 前缀转义 | 含 `~^example\.com/api/webhook/ 1;` |
| 12 | 全站精确 / 前缀 | 分别含 `~^[^/]+/api/health$ 1;` 与 `~^[^/]+/api/webhook/ 1;` |
| 13 | 中和引用 | 存在 `map "$waf_method_hit$waf_exempt" $waf_method_block`；server 行使用 `$waf_method_block`，且 `active` 的各 `$waf_*_block` 齐全 |
| 14 | 关闭态 | `enabled=false` + 有豁免条目 → 不出现任何豁免 map（走关闭分支） |
| 15 | IP/限流不受影响 | 有豁免时 `ip_lists` 仍按原规则生成；`limit_req_zone` 存在与否只由 `rate.enabled` 决定 |

**不得**为了让测试通过而放宽既有断言、删除 golden、或修改其它测试的语义。

## 6. 验收命令

```bash
python scripts/devbox.py test -p zaobot-waf
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-waf
```

报告里给出：新增的公开 API、校验错误文案原文、一个包含豁免的 http 片段示例（脱敏无必要）、
新增测试名与总数（改前/改后）、各命令输出尾部，以及任何与本任务书不一致的地方。

## 7. 硬性约束（违反即打回）

- 只改 `crates/waf/**`；**不碰** server / web-next / docs / smoke / Cargo.toml / Cargo.lock。
- 不新增依赖。
- 不重命名或删除既有公开 API；只做增量。
- 不写文件、不执行命令、不引入 I/O——`crates/waf` 保持纯逻辑。
- 生成文本里的注释仍以 `HEADER` 开头；不要新增英文面向用户的文案。
- 既有 golden/快照测试必须原样通过（零回归的唯一证明）。
