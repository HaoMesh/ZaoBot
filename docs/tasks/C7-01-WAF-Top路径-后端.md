# C7-01：WAF 拦截 Top 路径（后端统计）

> 状态：**待派发**。Cycle 7，2026-12-05。
> 范围：`crates/waf/src/logs.rs`（含测试）。`lib.rs` 如需导出 `PathHit` 才改。
> **不部署生产**。

## 0. 为什么

C3 加了按「站点 + 路径」的误报豁免，但管理员要猜哪条路径被拦得最多。`block.log` 的请求行里
已经有路径与规则；统计层只需要按 `(host, path, rule)` 聚合，就能直接指出「这条规则在这条路径
命中 N 次」——这正是误报豁免的决策依据。

参照：SafeLine #1274（点击“命中数”查看被过滤的日志/事件）、Coraza #1503（URI 作用域排除）。
只读统计，不新增写能力。

## 1. 数据模型（逐字）

在 `crates/waf/src/logs.rs`：

```rust
/// 一条 Top 路径：站点 + 去掉查询串的路径 + 命中规则 + 次数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathHit {
    pub host: String,
    pub path: String,
    pub rule: String,
    pub count: u64,
}
```

`WafStats` 增加字段（放在 `top_ips` 之后）：

```rust
    /// 前 10 个 (host, path, rule)，降序；同数按 host/path/rule 升序
    pub top_paths: Vec<PathHit>,
```

`lib.rs` 的 `pub use logs::{BlockEntry, WafStats, parse_line, summarize};` 追加 `PathHit`。

## 2. 解析与聚合

- 从 `BlockEntry.request`（请求行，形如 `GET /a/b?q=1 HTTP/1.1`）取路径：
  - `split_whitespace()` 的第二个 token 为 target；
  - 只接受以 `/` 开头的 target；否则该行**不进入** `top_paths`（但其它统计照常）；
  - 截断 `?` 与 `#` 之后的内容；路径按字符上限 **512** 截断。
- 以 `(host, path, rule)` 为键计数（`BTreeMap`）。
- 排序：次数降序 → host 升序 → path 升序 → rule 升序；取前 **10**。
- 空行/坏行仍按既有逻辑跳过；`total` / `by_rule` / `top_ips` / `today` / `last_hour` / `trend_24h` 的语义不变。
- `top_paths` 在 `summarize` 返回时填充；`WafStats::default()` 下为空数组。

## 3. 测试（≥ 6，写在 `logs.rs` 现有 `mod tests`）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 同 host/path/rule 多行 + 查询串 | 聚合为 1 条，path 不含 `?q=1` |
| 2 | 同路径不同规则 | 分成两条 |
| 3 | 排序与截断 | 11 个不同路径 → 只留 10 条；次数降序，同数按 host/path/rule 升序 |
| 4 | 非 `/` 开头 / 缺 target | 不进 `top_paths`，但 `total/by_rule/top_ips` 正常 |
| 5 | 超长路径 | 截到 512 字符 |
| 6 | 空输入 | `top_paths` 为空 |
| 7 | 既有统计不回归 | `today/total/last_hour/by_rule/top_ips/trend_24h` 与改前一致（可用现有测试保证） |

既有测试一行不改；新增字段是序列化增量，不影响旧断言。

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-waf
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-waf
```

报告：`PathHit` / `request_path` / 聚合代码、新增测试名与 `zaobot-waf` 计数（改前→改后）、
命令尾部、任何偏离。

## 5. 硬约束

- 只改 `crates/waf/src/logs.rs`（`lib.rs` 仅加导出）；不碰 server/web/docs/scripts。
- 不新增依赖；纯逻辑无 I/O；解析失败跳过，不 panic。
- 不改变既有统计字段语义；不部署。
