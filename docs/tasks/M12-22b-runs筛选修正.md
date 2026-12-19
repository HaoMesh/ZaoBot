# M12-22b `GET /runs` 的剧本筛选：先过滤再截断

> M12-22 的执行者发现的实际 bug，范围极小。
> 先读 `crates/core/src/db.rs` 的 `list_runs`（第 417 行起）、
> `crates/server/src/routes_playbook.rs` 的 runs 列表处理、`crates/server/src/scheduler.rs`。

## 问题

现在 `GET /runs?playbook_id=X&limit=50` 的实现是：

1. `list_runs(limit)` 取最近 50 条（全部剧本）
2. 在内存里 `retain(|r| r.playbook_id == X)`

一个冷门剧本最近一次执行在 200 条之前时，筛选结果是空——记录明明存在。
「再看 50 条」也看不到它。

## 要改什么

`crates/core/src/db.rs` 新增：

```rust
/// playbook_id 为 None 时等价于 list_runs(limit)。
pub fn list_runs_filtered(&self, limit: u32, playbook_id: Option<&str>) -> Result<Vec<RunRecord>>;
```

- SQL：`SELECT … FROM playbook_runs [WHERE playbook_id = ?] ORDER BY started_at DESC LIMIT ?`
  （列清单与 `list_runs` 一致；抽一个私有 `row_to_run` 避免两份映射）
- 参数仍是位置参数（rusqlite 的 `params!`），不拼字符串
- `routes_playbook.rs` 改调新方法，删掉内存里的 `retain`
- `list_runs` 保留（scheduler 与其它调用点不动），实现可委托给 `list_runs_filtered(limit, None)`

## 可改文件

```
crates/core/src/db.rs
crates/server/src/routes_playbook.rs
```

不许碰其它文件、不改响应形状、不改 `limit` 的夹取规则。

## 测试（≥ 4）

| 组 | 用例 |
|---|---|
| core | 两个剧本各有记录，limit=3、筛冷门剧本 → 返回它的记录（即使不在这 3 条里）；None 等价 list_runs；不存在的 id → 空 |
| server | `?playbook_id=` 的响应只含该剧本；不带参数时与改前一致（最近 N 条） |
| 回归 | 既有 runs 相关测试全过 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-core
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check          # CHECK OK fmt clippy test=533+新增
```

## 回复里说明

- 新查询的执行计划（`EXPLAIN QUERY PLAN`）是否用到了 `idx_runs_started` 之类的索引；
  如果没有索引，要不要加（v15？——先报告，不擅自加迁移）
- `row_to_run` 抽出来后两处列清单是否一致
- 你确认过还有没有别的「先截断后过滤」的地方
