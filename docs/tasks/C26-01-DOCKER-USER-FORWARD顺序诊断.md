# C26-01：DOCKER-USER / FORWARD 顺序只读诊断

> 状态：**已完成**。Cycle 26，2026-12-06。
> 范围：`crates/server/src/routes_firewall.rs` 与测试。**只读，不写 iptables/nft、不接管链。**

## 0. 背景

现有 `/api/firewall` 的 `docker_user` 只报链是否存在、后端与规则数。moby #43974 说明
Docker 重启/自定义网络/live-restore 后，`DOCKER-USER` 可能被排到
`DOCKER-ISOLATION-STAGE-1` 之后，规则写了也可能不生效；ufw-docker 也多次报告“加了规则
仍公网可达”。页面需要先诚实展示 FORWARD 顺序，而不是只显示“链有 N 条规则”。

## 1. 接口扩展（只读）

`GET /api/firewall` 的 `item.docker_user`（仅当有 Docker 发布端口时非 null）新增：

```json
{
  "available": true, "backend": "iptables", "chain_exists": true, "rules": 0, "note": null,
  "order_ok": true,            // true | false | null（无法判定）
  "order_note": "FORWARD 中 DOCKER-USER 在 Docker 规则之前",
  "forward_jumps": ["DOCKER-USER", "DOCKER-ISOLATION-STAGE-1", "DOCKER"]
}
```

- `order_ok=true`：FORWARD 中首个 `DOCKER-USER` 跳转早于所有 `DOCKER*`/`DOCKER-ISOLATION*` 跳转。
- `order_ok=false`：`DOCKER-USER` 缺失，或排在 Docker/隔离跳转之后；`order_note` 给用户可读说明。
- `order_ok=null`：`iptables -S FORWARD` 不可用，或链由 nft 回退读取（本轮只对 iptables
  后端判定顺序）；`order_note` 说明未判定。
- `forward_jumps` 只列 FORWARD 中的 `-j` 目标（最多 12 个，按出现顺序）；不返回完整规则。
- 无 docker 发布端口时 `docker_user=null`，不跑 FORWARD 命令。

## 2. 实现

- 在 `docker_user_json` 的 iptables 成功分支中，追加固定 argv
  `iptables -S FORWARD`（5s），解析 `-A FORWARD ... -j <target>`。
- 判定：
  - `du = 首个 DOCKER-USER 位置`；
  - `docker = 首个目标以 `DOCKER` 开头且非 DOCKER-USER 的位置`（含 DOCKER-ISOLATION-STAGE-1）；
  - `du` 不存在 → false；`docker` 不存在 → true；`du < docker` → true，否则 false。
- iptables FORWARD 失败 → `order_ok=null` + 泛化 note；不 500。
- nft 回退读取链时 → `order_ok=null` + “nftables 后端未判定 FORWARD 顺序”。
- `docker_user_unavailable` 同样补 `order_ok=null/order_note/forward_jumps:[]`。
- 更新文件顶部注释：默认期望 DOCKER-USER 在 Docker 之前；#43974 是顺序异常的来源。
- 不新增依赖、不拼 shell、不写任何链。

## 3. 测试

`MockRunner` 夹具：
1. `iptables -S DOCKER-USER` + `iptables -S FORWARD`（DOCKER-USER 在前）→ order_ok=true，forward_jumps 正确。
2. DOCKER-USER 在 DOCKER-ISOLATION/DOCKER 之后 → false，note 含顺序异常。
3. FORWARD 没有 DOCKER-USER → false。
4. FORWARD 只有 DOCKER-USER → true。
5. FORWARD 命令失败 → null + note。
6. nft 回退链存在 → order_ok=null + note。
7. 无 docker ports → docker_user=null，不跑 FORWARD。
8. 现有链状态测试更新新字段；401/405 不变；无 shell/无写命令断言。
9. 最多 12 个 jump 截断。

## 4. 验收

```bash
python scripts/devbox.py test -p zaobot-server --filter firewall
python scripts/devbox.py fmt-check
python scripts/devbox.py clippy -p zaobot-server
```

报告：解析/判定函数位置、测试计数、命令尾部、偏离。不要贴大段代码。
