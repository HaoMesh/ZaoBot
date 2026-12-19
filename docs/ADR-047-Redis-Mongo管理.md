# ADR-047：Redis / MongoDB 管理（Phase 1：Docker 应用与只读诊断）

- 状态：**已移除**（2026-12-09 用户确认 NoSQL 页与 ACL/用户管理冗余，完整移除；以下为历史设计）
- 原状态：已采纳（2026-12-08，用户要求 Redis/MongoDB 管理）
- 关联：ADR-025（应用商店）、ADR-041（数据库来源/绑定）、ADR-045（MCP）、
  ADR-046（OpenAPI）

## 1. 背景

现有数据库管理只覆盖 MySQL/PostgreSQL（ADR-018/041）。Redis 已能作为 Docker
应用安装，但没有进入数据库管理；MongoDB 既没有 App Store 模板，也没有状态页。
用户要求 Redis/MongoDB 管理，并希望多应用/多用户能统一查看。

数据库页的 SQL 模型（库、用户、授权、导出/恢复）不能直接套到 Redis/MongoDB：
Redis 是键空间 + ACL，MongoDB 是数据库 + 集合 + 角色；直接把 SQL 写操作映射
过去会造成不可逆的权限/数据风险。因此分阶段：

- **Phase 1（本 ADR）**：App Store 支持 MongoDB；NoSQL 来源发现（ZaoBot 安装的
  Docker Redis/Mongo）；只读状态/拓扑诊断；固定命令、凭据不经 argv。
- Phase 2：ACL/用户/角色的受控写操作、备份/恢复、远程连接、应用绑定。

## 2. 决策

### 2.1 App Store

- 新增内置 MongoDB 应用（Docker，`mongo:8.0` 固定 tag），参数：
  `PORT`、`MONGO_USER`（默认 `zaobot`）、`MONGO_PASSWORD`（生成）；
  数据卷 `mongo_data:/data/db`；TCP healthcheck。
- Redis 继续使用现有 `redis:8.12-alpine` 应用。
- 不新增系统级 Redis/MongoDB 安装配方；系统包/仓库差异大，Phase 1 只管理
  ZaoBot 安装的 Docker 应用。

### 2.2 NoSQL 来源

`GET /api/nosql/sources`（登录）：

- 只列 ZaoBot `app_instances` 中 `app_key` 为 `redis` / `mongo` 的实例；
- 来源 id：`app:<instance>`；返回 `engine`、`app_key`、`version`、`status`
  （running/stopped/missing，复用 `/api/apps/instances` 的容器状态判定）、
  `host`/`port`（端口来自实例 `.env`）、`username`、`has_password`；
- 不返回口令；不列宿主手工 Redis/Mongo 或远程连接（Phase 2）。

### 2.3 只读诊断

`GET /api/nosql/sources/{id}/status`（登录）：

- 只接受 `app:<instance>` 且实例必须是 redis/mongo；实例不存在/已停止/容器不可用
  时返回 `available=false` + 可读 note，不伪造 0。
- **Redis**（`docker exec -i <container> redis-cli`）：
  - 固定命令：`INFO`、`ACL USERS`（不读 key 名/值，不执行写命令）；
  - 解析 server version、uptime、used_memory、connected_clients、keyspace
    （每 db 的 keys/expires）、ACL 用户名；
  - 口令通过 **stdin 的 `AUTH`** 送入，不进 argv/日志；无口令时跳过 AUTH。
- **MongoDB**（`docker exec -i <container> mongosh --quiet`）：
  - 固定 JS 脚本（不是用户输入）：admin auth、`serverStatus`、
    `listDatabases`、`getUsers`；
  - 返回 version/uptime、数据库名/sizeOnDisk、用户名/roles；
  - 用户名/口令以 JSON 字符串嵌入 stdin 脚本，不进 argv/日志；脚本只读。
- 所有命令固定 argv、10 秒超时、256 KiB 输出上限；容器名只来自 Docker API
  的 compose 项目/服务匹配，不拼接用户输入。
- 响应只含诊断计数/名称/大小/角色，不含 key、文档、口令、ACL 密钥哈希或连接串。

### 2.4 前端

新增「NoSQL」页（`/nosql`，资源组）：

- 列出 Docker Redis/Mongo 实例卡片：引擎、版本、状态、端口、用户名、
  `has_password`；点击查看只读诊断；
- Redis：版本/uptime/内存/客户端/keyspace 表/ACL 用户名；
- MongoDB：版本/uptime/数据库表/用户 roles；
- 空态引导去应用商店安装 Redis/MongoDB；
- 只读提示：Phase 1 不提供 ACL/用户写、键浏览、备份/恢复、远程连接；
- 不新增写按钮、不把口令放入 URL/state。

## 3. 安全边界

- 只读命令；无 arbitary Redis 命令、无任意 Mongo JS、无 key/文档读取。
- 凭据只经 stdin；`CmdSpec` 不含口令；错误/日志/响应不复制凭据。
- 容器名来自 Docker API 的 compose 项目/服务，不接受用户输入。
- 只管理 ZaoBot 安装的 Docker 应用；不接管宿主手工 Redis/Mongo。
- 不新增数据库表；不改变 SQL 数据库页/API Key 面。
- 无备份/恢复、ACL 写、远程连接；这些需要单独的权限/回滚/审计设计。

## 4. 后果

- 用户可在 NoSQL 页看到 Redis/Mongo 的版本、running 状态、keyspace/ACL 用户
  （Redis）或 database/user（Mongo），并可从 App Store 安装 MongoDB。
- 不能创建/删除 Redis ACL 用户、Mongo 用户，不能浏览 key/文档，不能备份恢复；
  这些是 Phase 2。
- 远程/宿主手工 Redis/Mongo 尚未纳管；Phase 2 需扩展来源模型与连接测试。

## 5. 测试

- App Store：Mongo 模板固定 tag/卷/端口/healthcheck；catalog id/version 清单不回归。
- NoSQL 来源：只列 redis/mongo 实例；状态 running/stopped/missing；不返回密码。
- 诊断：MockRunner 固定 argv/stdin；Redis INFO/keyspace/ACL 解析；Mongo 固定 JS
  和 JSON 解析；口令不出现在 args/响应；不可用/停止/容器缺失返回 available=false。
- 前端：来源卡片、选中加载、Redis/Mongo 诊断表、空态/错误、只读无写按钮；
  路由/侧栏与现有页面不回归。


## 6. 实测（2026-12-08，工作区，未发布）

- **Rust 全量**：`devbox.py check` **CHECK OK fmt clippy test=3341**（0 失败）。
- **聚焦**：`zaobot-appstore` **99/0**（含 MongoDB 模板/五个应用清单）；`--filter
  mongo` 2/0；`zaobot-server --filter nosql` **14/0**（来源过滤、Docker/停止/缺失/
  冲突、Redis/Mongo 成功与认证失败、口令只出现在 stdin、id 校验、登录）；
  `routes_apps` 23/0、`routes_dbadmin` 60/0、`openapi` 6/0、`mcp` 19/0；
  appstore/server clippy 通过。
- **前端**：96 个测试文件、**2314** 用例通过；`npm run build`（tsc + vite）通过。
- **未验证**：真实 Docker Redis/Mongo 容器上的 `docker exec` 诊断、`mongosh`
  stdin 脚本、MongoDB 8.0 镜像实际启动/健康检查、离线包打包；**未部署**。
  测试服务器 139.159.162.131 仍运行 1.10.23（schema 17）；真实生产地址未提供。
- **Phase 1 边界**：无 ACL/用户写、键/文档浏览、备份/恢复、远程或宿主手工来源。
- **后续**：ACL/用户写已由 ADR-048（C49）补齐；备份/恢复按用户要求暂缓，
  键/文档浏览与远程/宿主来源仍未做。
