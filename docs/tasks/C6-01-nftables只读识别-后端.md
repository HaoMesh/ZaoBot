# C6-01：nftables 只读识别（后端）

> 状态：**待派发**。Cycle 6，2026-12-05。
> 范围：`crates/server/src/routes_firewall.rs`（含测试）。
> **不部署生产**。

## 0. 为什么

Debian 13 原生用 nftables；没有 ufw / firewalld 的机器上，防火墙页现在显示
「系统里没有可管理的防火墙（ufw / firewalld）」，让管理员以为**没有防火墙**，而实际可能有
nftables 规则在生效。面板不接管 nftables（写操作仍只支持 ufw/firewalld），但**必须如实说明**
检测到了什么。

依据：1Panel #13813（nftables 初始化忽略宿主防火墙规则导致锁死的教训）、
moby #48568（nftables 下 Docker 行为差异）。本任务**只读**，不新增任何写能力。

## 1. 接口变化

`GET /api/firewall`（与 `recheck`）的 `item` 增加字段：

```json
"nftables": {
  "available": true,
  "tables": 2,
  "chains": 5,
  "rules": 17,
  "note": null
}
```

- **只在 `manager` 为空时探测**；有 ufw/firewalld 时该字段为 `null`（不额外跑命令）。
- 探测命令（argv，禁止 shell）：

```rust
CmdSpec::new("nft")
    .args(["-j", "list", "ruleset"])
    .timeout(Duration::from_secs(5))
```

- `nft -j list ruleset` 的 JSON 形如：

```json
{"nftables":[{"metainfo":{"version":"1.0.9"}},{"table":{"family":"inet","name":"filter"}},
 {"chain":{"family":"inet","table":"filter","name":"input"}},
 {"rule":{"family":"inet","table":"filter","chain":"input","expr":[]}}]}
```

- 计数：`nftables` 数组里含 `table` / `chain` / `rule` 键的对象个数；其它键（metainfo/set/map）忽略。
- 命令失败、非 0、JSON 非法 → `available=false`、计数全 0、`note` 为 stderr 首行（截断 200 字符）
  或 `"nft 不可用"`；**不要** 500。
- 成功但数组为空 → `available=true`、计数 0（合法的「nft 可用但无规则」）。
- 字段名与类型固定：`available` bool、`tables/chains/rules` u64、`note` 字符串或 null。

## 2. 实现要点

- 在 `item()` 里：先拿 `manager`；`manager.is_null()` 时才调用 `nftables_probe(&state.runner)`，
  否则 `json!(null)`。
- `nftables_probe` 用 `state.runner.exec(spec).await`；解析用 `serde_json::Value`，
  不新增依赖。
- 只读：不写文件、不写审计、不建 run。
- 现有的 `recheck` / `ssh_port` / `pending` 行为不变；`show` 与 `recheck` 都走 `item()`，自动带新字段。

## 3. 测试（`routes_firewall.rs` 的 `mod tests`，≥ 6）

| # | 用例 | 断言 |
|---|---|---|
| 1 | 有 ufw（现有 `with_ufw`） | `nftables` 为 null；runner 调用里没有 `nft` |
| 2 | 无管理器 + nft JSON（2 表 / 3 链 / 5 规则） | `manager` null；`available=true`；计数正确 |
| 3 | 无管理器 + nft 失败（非 0 / Err） | `available=false`；计数 0；note 非空；HTTP 200 |
| 4 | 无管理器 + nft JSON 非法 | `available=false`；不 panic |
| 5 | 无管理器 + 空 `{"nftables":[]}` | `available=true`；计数 0 |
| 6 | argv | `MockRunner.specs()` 里 nft 的 args 精确为 `["-j","list","ruleset"]`；无 `sh -c` |
| 7 | recheck 同样带 nftables | 与 show 形状一致 |

- 无管理器夹具：`MockRunner::new()` 不给 ufw / firewall-cmd 桩（现有 `with_ufw` 的反面）。
  先确认 `Action::FirewallStatus` 在这种 runner 上返回 `manager=null` 而不是 Err；若它 Err，
  在报告里说明并调整夹具（不要改产品语义）。
- 既有断言不放宽。

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter firewall
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server
```

报告：`nftables_probe` 最终代码、`item()` 改动前后各 5 行、测试名与 `--filter firewall` 计数、
命令尾部、任何偏离。

## 5. 硬性约束

- 只改 `crates/server/src/routes_firewall.rs`；不碰前端 / playbook / docs / scripts。
- 不新增依赖；外部命令一律 argv；只读。
- 不部署；不碰 FRF 其它项目。
