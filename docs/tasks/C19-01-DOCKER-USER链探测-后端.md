# C19-01：DOCKER-USER 链状态探测（只读后端）

> 状态：**待派发**。Cycle 19，2026-12-05。
> 范围：`crates/server/src/routes_firewall.rs`（含测试）。
> **不部署生产**。

## 0. 为什么

C11 已把「哪些容器端口绕过防火墙」放到 `/api/firewall`；但文档接着说「自行在
DOCKER-USER 链加规则」，用户却看不到这条链当前是否存在、有几条规则。
上游：moby #43974（DOCKER 先于 DOCKER-USER 求值）、#48568/#49643（nftables 模式下没有
DOCKER-USER 跳转）、ufw-docker #155。本轮只读探测并展示，不新增写能力。

## 1. 接口

`GET /api/firewall` 的 `item` 增加：

```json
"docker_user": {
  "available": true,
  "backend": "iptables",   // "iptables" | "nftables" | null
  "chain_exists": true,
  "rules": 2,
  "note": null
}
```

- **仅当 `report.docker_ports` 非空时探测**；为空时字段为 `null`（没有 Docker 暴露端口时
  不需要为这条链多跑命令）。
- 探测失败 → `available:false`、`backend:null`、`chain_exists:false`、`rules:0`、
  `note` 为 stderr 首行（截 200）或「无法读取 DOCKER-USER 链」；不 500。
- 只读；不新增 HTTP 端点。

## 2. 探测顺序（argv，禁止 shell）

1. `iptables -S DOCKER-USER`（`args(["-S","DOCKER-USER"])`，超时 5s）：
   - 成功 → `backend:"iptables"`、`chain_exists:true`、`rules = 以 "-A DOCKER-USER" 开头的行数`
     （0 也合法）。
2. 失败/非 0 → `nft -j list chain inet filter DOCKER-USER`（超时 5s）：
   - 成功且 JSON 可解析 → `backend:"nftables"`、`chain_exists:true`、
     `rules = nftables 数组里含 "rule" 键的对象数`。
3. 两次都失败 → 降级字段（见 §1）；`note` 优先第一次 stderr 首行，否则通用文案。

工具不存在/权限不足都走降级；不要 500。实现建议：`docker_user_json(report, runner)`，
在 `item()` 里 `if report.docker_ports.is_empty() { Value::Null } else { probe... }`。

## 3. 测试（`routes_firewall.rs`，≥ 6）

| # | 用例 | 断言 |
|---|---|---|
| 1 | iptables 成功、2 条 `-A DOCKER-USER` | backend iptables、chain_exists true、rules 2 |
| 2 | iptables 成功、0 条规则 | chain_exists true、rules 0 |
| 3 | iptables 失败、nft JSON 有 3 条 rule | backend nftables、chain_exists true、rules 3 |
| 4 | 两者都失败 | available false、chain_exists false、note 非空、HTTP 200 |
| 5 | 无 docker 暴露端口 | `docker_user == null`，且 runner 没有 iptables/nft 调用 |
| 6 | argv | `MockRunner.specs()` 断言 `iptables -S DOCKER-USER` 与
  `nft -j list chain inet filter DOCKER-USER` 精确参数；无 sh |
| 7 | 既有 firewall 测试 | 不回归（有 docker 端口时允许额外探测调用，但断言不受影响） |

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter firewall
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server
```

报告：`docker_user_json` 最终代码、item 插入位置、测试名与 `--filter firewall` 计数、命令尾部、偏离。

## 5. 硬约束

- 只改 `routes_firewall.rs`；不碰前端/playbook/docs/scripts；不新增依赖；只读；不部署。
