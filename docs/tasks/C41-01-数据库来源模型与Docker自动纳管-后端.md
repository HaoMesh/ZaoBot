# C41-01：数据库来源模型 + Docker PostgreSQL 自动纳管（后端）

> 状态：**待执行**（等 C40-01 应用商店改动完成后派发，避免同时改 routes_playbook）。
> Cycle 41，2026-12-08。
> 设计：`docs/ADR-041-数据库来源与应用绑定.md` §2.1/§2.2/§3。
> 范围：`crates/core/src/db.rs`、`crates/server/src/routes_dbadmin.rs`、
> `crates/server/src/routes_playbook.rs`、`crates/server/src/lib.rs`、相关测试。
> **不改** 前端、appstore catalog、docs、冒烟；不部署。

## 0. 目标

把「本机 / Docker 应用 / 远程」三类数据库统一成一个来源视图，并让 App Store 的
PostgreSQL 实例在部署后自动变成一条受管数据库连接，现有 db_create/db_user_create/
db_dump 等剧本可以直接使用。

## 1. schema v17

`crates/core/src/db.rs`：

1. `db_connections` 增加：
   ```sql
   ALTER TABLE db_connections ADD COLUMN origin TEXT NOT NULL DEFAULT 'manual';
   ALTER TABLE db_connections ADD COLUMN app_instance TEXT;
   CREATE UNIQUE INDEX IF NOT EXISTS idx_db_connections_app
     ON db_connections(app_instance) WHERE app_instance IS NOT NULL;
   ```
   - `origin`：`manual`（用户连接）/ `docker`（面板受管应用）。
   - 已存在行默认 `manual`。
2. 新建 `db_bindings` 表（本任务只建表与 core 存取方法，接口/守卫在 C41-02）：
   ```sql
   CREATE TABLE IF NOT EXISTS db_bindings (
     id TEXT PRIMARY KEY,
     source_id TEXT NOT NULL,
     engine TEXT NOT NULL,
     database TEXT NOT NULL,
     username TEXT NOT NULL,
     target_kind TEXT NOT NULL,
     target_id TEXT NOT NULL,
     note TEXT,
     created_at INTEGER NOT NULL,
     updated_at INTEGER NOT NULL
   );
   CREATE INDEX ... source; CREATE INDEX ... (target_kind,target_id);
   ```
3. `DbConnectionRow` 增加 `origin: String`、`app_instance: Option<String>`；
   所有 insert/list/get/update/rekey 相关 SQL 与测试同步。
4. `LATEST_SCHEMA_VERSION = 17`；迁移从 16 升 17；迁移测试期望版本更新。
5. 新增 `DbBindingRow` 结构 + 基础方法（list by source/target、insert/update/delete、
   count by source/user、get by id）；C41-02 使用。
6. rekey 的 DB 连接加密字段计数不变（口令密文格式不变）。

## 2. Docker PostgreSQL 自动纳管

`crates/server/src/routes_playbook.rs` 的 `sync_app_deployed` / `sync_app_destroyed`：

1. `sync_app_deployed` 在 app_key == `postgres` 且部署成功后：
   - 从已解析的 `values` 取 `POSTGRES_USER`、`POSTGRES_PASSWORD`、端口
     （`app_params::ports_of` 第一个）；缺任一必需值 → warn 跳过，不伪造。
   - 生成/更新受管连接：
     - id `app:<instance>`（确定性；instance 已过 ProjectName）；
     - engine `postgres`、name `PostgreSQL · <instance>`、host `127.0.0.1`、
       port、username、password_enc（`state.key.encrypt_str`）、socket NULL、
       origin `docker`、app_instance `<instance>`；
     - created_at 保留旧行时间（redeploy 不重置）。
   - 失败只 warn，不影响 app 部署结果；**口令绝不进日志/审计**。
2. `sync_app_destroyed` 在 app_key == `postgres`：
   - `purge=true` → 删除受管连接（若 C41-02 的绑定守卫在跑前已拦截绑定存在的情况）；
   - `purge=false` → 保留连接（容器停止，探测会失败，来源状态显示 stopped）。
3. 受管连接的更新/删除接口保护（`routes_dbadmin.rs`）：
   - `PUT/DELETE /api/db/connections/{id}` 遇到 `origin=docker` → 400
     「该连接由 Docker 应用管理，请到应用页处理」；不能手工改/删。
   - 列表/详情继续包含，`connection_view` 增加 `origin`/`app_instance`。
4. 不需要改 app_deploy/actions；同步在 server 的 run 收尾钩子里完成（与 app_instances 同处）。

## 3. 来源 API

`GET /api/db/sources`（登录鉴权，短组）：

- local：来自 `routes_env::snapshot` 的 mysql/postgres 组件：
  `id=local:<engine>`、`origin=local`、`connection_id="local"`、`engine`、
  `name/label`、`present/running/version`、`address`（socket/本地）、`managed=false`；
  只列 present 的引擎（未安装不列）。
- docker：`db_connections.origin=docker` 的行：
  `id=app:<instance>`、`connection_id=<row.id>`、`origin=docker`、`managed=true`、
  `instance`、`address=host:port`、`status` 取 `app_instances` 行：running→running、
  stopped→stopped、缺失→missing（附 note「应用实例已不存在」）。
- remote/manual：`origin=manual` 的行：
  `id=conn:<id>`、`connection_id=<id>`、`origin=remote`、`managed=false`、
  `address`、`status="unknown"`（不主动探测）。
- 排序：local → docker → remote，同组按 engine/name；响应
  `{items:[...], hints:[...]}`。
- 现有 `/api/db/instances`、`/api/db/connections` 与 `connection=local|<id>` 兼容不变。
- 注册路由；测试 401、空、local/docker/remote、stopped/missing。

## 4. 测试

至少：
1. v16→v17 迁移；`db_connections` 旧行 origin=manual；新表存在；`LATEST_SCHEMA_VERSION=17`。
2. `DbConnectionRow` origin/app_instance 的 insert/list/get/update roundtrip。
3. `sync_app_deployed` postgres：生成受管连接、口令加密、端口/用户正确、created_at 保留；
   redeploy 更新端口/口令；审计/日志不含口令。
4. `sync_app_destroyed` purge=false 保留、purge=true 删除。
5. 受管连接 PUT/DELETE 400；manual 连接正常。
6. `/api/db/sources` local/docker/remote 合并、排序、app 状态 running/stopped/missing；
   401。
7. 既有 dbadmin/playbook 测试不回归。

## 5. 验收

```bash
python scripts/devbox.py test -p zaobot-core
python scripts/devbox.py test -p zaobot-server
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py clippy -p zaobot-server -p zaobot-core
python scripts/devbox.py fmt-check
```
- 全过；证据 `dist/verify/c41-01/`；快照 `c41-01-pre`。
- 不跑前端/冒烟/release.py；不部署。

## 6. 交回

改动文件、schema 最终 DDL、受管连接同步结果、sources 响应样例、测试数量与结果、
未覆盖（Redis/MySQL Docker 应用、绑定守卫属后续任务）。
