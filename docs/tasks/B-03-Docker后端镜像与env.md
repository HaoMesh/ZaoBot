# B-03 Docker 后端：镜像备注与使用关系、compose + env、Docker 设置只读

> 依据 `docs/ADR-024` §2.3。依赖 B-01（站点容器字段）可选；与 F-12 配套。
> 先读：`crates/docker/src/{lib.rs,parse.rs,types.rs}`、`crates/server/src/routes_containers.rs`、
> `crates/playbook/playbooks/compose_apply.yaml`、`crates/playbook/src/{engine.rs,actions.rs}`、
> `crates/server/src/routes_playbook.rs`（审计与运行记录里的 params）、`crates/core/src/db.rs`（迁移）。

## 一、镜像备注与「使用中」

1. v10 迁移：`docker_image_notes(image_id TEXT PRIMARY KEY, note TEXT NOT NULL DEFAULT '', keep INTEGER NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL)`；
   迁移编号取 `grep -n "fn migrate_v" crates/core/src/db.rs` 的最大值加一（当前 v9）。
2. `GET /api/images` 增加每个条目的：`used_by: [容器名]`、`used_count`、`note`、`keep`、`cleanable`
   （=未被引用且 !keep）。使用关系由 `GET /containers?all=1` 的镜像 ID/名字匹配计算，**不猜**。
3. `PUT /api/images/{id}/note`：`{note, keep}`；note ≤ 200 字符（按字符计），keep bool；写库 + 审计
   `docker_image_note`（只记镜像 ID 与 keep，不记 note 全文？note 是用户写的备注，可以记；
   但不要记成整段检索噪声 —— 记 `image <id> keep=<0|1> note_len=N`）。
4. 镜像删除后清掉备注行（在 `image_remove` 动作成功后，server 层或动作回调；写在回复里说明位置）。

## 二、compose + env 快速部署

5. `compose_apply` 剧本增加可选参数 `env_content`（kind: string，允许空）。新增引擎能力：
   **`sensitive: true` 的参数**——参与渲染与写入，但**不进审计 detail、不进运行记录 params、不进报告与 SSE**。
   实现点：`routes_playbook` 落 `runs.params` 前、审计拼 detail 前、`DbObserver` 报告里，按剧本定义的
   `sensitive` 列表清洗（替换为 `<redacted>`）。写一条测试：哨兵值不出现在 `runs.params`、审计、报告、SSE 重放里。
6. `compose_apply.yaml` 增加一步：`env_content` 非空时原子写 `<compose_root>/<project>/.env`（0600）；
   预演只显示「将写入 .env（内容不展示）」。`written_paths` 登记 `.env`。
7. 不提供独立的 `/compose/deploy` 路由；沿用 `/playbooks/compose_apply/run`。

## 三、Docker 设置只读

8. `GET /api/docker/settings`：
   - `docker info` 的版本、存储驱动、日志驱动、cgroup 驱动（只读）
   - `/etc/docker/daemon.json` 的 `registry-mirrors`（读不到则为空，不报错；**不返回任何凭据**）
   - compose 根（`<data_dir>/compose`）
   - `writable: false` 与 `unsupported: ["registry-mirrors","log-driver","ipv6"]`（前端据此标「未上线」）
9. 长组路由（`docker info` 可能 1~3 秒）。

## 四、测试与冒烟

- `zaobot-core` 迁移与备注 CRUD（≥6）；`zaobot-server` 镜像字段/使用关系/PUT/settings/params 清洗（≥14）；
  `zaobot-playbook` env 写入与 sensitive 渲染（≥6）。
- 冒烟：第 20 段之后新增（或并入容器段）：本地镜像备注写入与读回；同一镜像被容器引用时 `used_count>0`；
  compose_apply 带 env 后沙箱目录里有 `.env`（0600），且报告/运行详情/审计里搜不到 env 哨兵值。
- **不许** 在宿主真实 daemon.json 上写；只读 `/etc/docker/daemon.json` 或不存在时返回空。

## 验收

```bash
python scripts/devbox.py test -p zaobot-core
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py check     # 基线（B-01 之后）只增不减，fmt 必须绿
python scripts/smoke-agent.py      # 连跑两次有效轮次 0 FAIL
```

## 可改文件

```
crates/core/src/{db.rs,settings.rs?}
crates/docker/src/{lib.rs,parse.rs,types.rs}
crates/playbook/src/{engine.rs,actions.rs,guard.rs}
crates/playbook/playbooks/compose_apply.yaml
crates/server/src/{routes_containers.rs,routes_playbook.rs,lib.rs,state.rs}
crates/server/web-tests? 不涉及（旧前端）
scripts/smoke-agent.py
docs/ADR-024-网站与Docker信息架构.md（仅补实现细节，若需要）
```

不碰 `web-next/**`、旧前端、`crates/sites`。

## 回复里说明

- v10 表与迁移；备注清理的位置
- `used_by` 的计算来源与匹配规则
- sensitive 参数在四个出口（params/审计/报告/SSE）各自的清洗位置与测试
- env 写入的路径、权限、预演表现
- settings 的只读边界与 unsupported 清单
- 测试数、check 总数、冒烟两轮数字；未验证项