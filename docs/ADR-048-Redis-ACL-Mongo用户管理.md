# ADR-048：Redis ACL 与 MongoDB 用户/角色管理（Phase 2，不含备份）

- 状态：**已移除**（2026-12-09 用户确认 NoSQL 页与 ACL/用户管理冗余，完整移除；以下为历史设计）
- 原状态：已采纳（2026-12-08，用户要求 Redis/Mongo 管理；明确**备份先不做**）
- 关联：ADR-047（Redis/Mongo Phase 1 只读诊断）、ADR-026（写操作再认证）、
  ADR-030（内置剧本）

## 1. 背景

Phase 1 只提供 Docker Redis/MongoDB 的只读诊断。用户要求继续管理 Redis/Mongo，
但明确**备份先不做**。因此本阶段只做：

- Redis ACL 用户的新建/更新/删除；
- MongoDB 数据库用户的创建/更新/删除（固定内置角色）。

不做备份/恢复、键/文档浏览、远程/宿主手工来源、任意命令/JS。

## 2. 决策

### 2.1 写入口：内置剧本 `nosql_user`

新增 `nosql_user`（`danger: true`、`reauth: true`），动作 `nosql_user`：

```
source=app:<instance>, op=create|update|delete,
username, access=readonly|readwrite, database?, key_prefix?, password?, confirm?
```

- 只接受 Phase 1 的 `app:<instance>` 来源（Docker Redis/MongoDB）；引擎由实例
  `app_key` 决定，不能由请求伪造。
- `create` 需要口令；`update` 口令可留空（保留原口令）；`delete` 必须
  `confirm == username`。
- `password` 在剧本参数中声明为 `sensitive`：运行记录/审计/报告脱敏；定时任务
  拒绝该剧本（本 ADR 不接计划任务）。
- 真实执行需要当前密码；dry-run 不需要。
- 固定角色/权限，不接受任意 ACL 规则、任意 Mongo role 或任意 JS。

### 2.2 Redis ACL

- 用户名：`[A-Za-z0-9._-]{1,64}`，拒绝 `default`（面板/应用管理账号）。
- `access`：
  - `readonly`：`-@all +@read`；
  - `readwrite`：`-@all +@read +@write`；
  - 不提供 `+@all`、`allkeys`、`~*`、`+@admin`、`+@dangerous` 或任意命令。
- `key_prefix`：`[A-Za-z0-9:_-]{1,64}`；ACL key pattern 固定为 `~<prefix>*`，
  不允许 `*`/`?`/`[`/空格（避免意外授予全库）。
- 命令（固定 argv/单条 stdin；口令只经 stdin）：
  - create/update：`ACL SETUSER <user> on [resetpass ><pass>] resetkeys ~<prefix>* <perms>`
  - delete：`ACL DELUSER <user>`
- 更新口令时 `resetpass` + 新口令；口令为空时不重置。
- 不读取 ACL GETUSER/hash；只通过 `ACL USERS` 验证用户是否存在（只读）。

### 2.3 MongoDB 用户

- 用户名：`[A-Za-z0-9._-]{1,64}`；拒绝应用 `.env` 中的管理员 `MONGO_USER`
  （防止把自己锁在外面）。
- 数据库名：`[A-Za-z0-9_-]{1,64}`。
- `access` 映射固定内置角色：
  - `readonly` → `read`
  - `readwrite` → `readWrite`
- 固定 JS（admin auth + `createUser`/`updateUser`/`dropUser`），用户名/库/角色/
  口令全部 JSON 转义后放在 stdin；不执行任意 JS，不定义自定义 role，不授予
  `dbOwner`/`root`/`userAdminAnyDatabase`。认证结果同时接受 `1` 与
  `{ok: 1}`（mongosh 不同版本的返回形态）。
- `delete` 必须逐字输入 username，并需要该用户的认证库：`dropUser` 在目标库内
  执行，缺少 `database` 时后端直接报错，不猜测。
- `update` 可改角色/口令；数据库名不可改（改库等同于在另一个库建用户）。

### 2.3.1 只读诊断补齐（为写操作提供事实）

Phase 1 的 Mongo 用户列表来自 `admin.getUsers()`，只覆盖 `admin` 库；应用库里的
用户不会出现，前端也就无法知道删除/编辑该用哪个认证库。本阶段把固定 JS 改为
`admin.runCommand({usersInfo: {forAllDBs: true}})`，每个用户返回
`user`、`db`（认证库）、`roles`（只含角色名，不含口令哈希）。`db` 只用于界面
展示、编辑预填与删除定位，不改变 Phase 1 的只读边界。

### 2.4 前端

在 `/nosql` 页的 Redis/Mongo 诊断面板：

- 用户列表旁增加「新建用户」；每行「编辑」「删除」（`default`/管理员行禁用）。
- 表单：
  - Redis：用户名、只读/读写、key 前缀、口令（新建必填，编辑可留空）；
  - Mongo：用户名、数据库（编辑时由诊断的 `db` 预填）、只读/读写、口令
    （新建必填，编辑可留空）；
- **Redis 编辑必须重新选择权限模板**：只读诊断只返回 ACL 用户名、读不到现有权限，
  对话框不预选任何模板并禁止在未选择时提交，避免把读写用户静默降级为只读。
- Mongo 删除把用户认证库作为 `database` 发送；诊断里没有该字段时拒绝删除并提示
  刷新，不猜测库名。
- 提交走 `runs.dryThenRun('nosql_user', params)`：先 dry-run，再全局当前密码；
- 删除逐字确认用户名；成功后刷新只读诊断；
- 不提供备份/键浏览/任意命令/任意角色。

### 2.5 审计与失败

- 继续使用 `playbook_run` / `reauth_*` 审计；`username=api/登录用户`；
- 口令不进入 argv/env/日志/审计/响应；剧本参数脱敏；
- 单步失败即停止；不回滚已完成的权限变更，报告列出命令与实际输出摘要；
- 不自动删除 `default`/管理员用户；不提供“清空所有用户”的批量操作。

## 3. 安全边界

- 固定权限模板/角色，不接受任意 ACL 规则或 Mongo role；
- 用户名/库/前缀/口令做字符集与长度校验；口令控制在可安全嵌入 stdin 的范围；
- 容器名来自 Docker API；不接管远程/宿主手工实例；
- 不提供备份/恢复、键浏览、文档读取、任意命令/JS；
- 没有批量删除、没有 `+@all`/`root`、没有删除管理员。

## 4. 后果

- Docker Redis/MongoDB 用户可由面板受控创建/改权限/删除，仍需当前密码与 dry-run；
- 备份、远程/宿主来源、键/文档管理仍不在本阶段；
- 需要 Phase 3 单独设计备份/恢复（用户明确暂缓）。

## 5. 测试

- 剧本注册/danger/reauth/sensitive；action 固定命令/JS；dry-run 不执行；
- Redis 模板 `readonly/readwrite`、key prefix 校验、default 拒绝、口令为空保留；
- Mongo 固定 role 映射、管理员拒绝、JSON 转义、无任意 JS；
- Mongo 用户列表用 `usersInfo: {forAllDBs: true}`（固定脚本，无用户输入），返回
  `user`/`db`/角色名，不含口令哈希；
- 前端表单/确认/再认证/刷新/无写后置；Redis 编辑未选模板不可提交；Mongo 删除按
  认证库定位、认证库未知时拒绝；同名用户跨库时编辑/删除各按 `user@db` 定位；
  现有 NoSQL/DB/MCP/OpenAPI 不回归。
## 6. 实测（2026-12-08，工作区，未发布）

- **Rust 全量**：`devbox.py check` **CHECK OK fmt clippy test=3352**（0 失败）。
- **聚焦**：`zaobot-playbook -- nosql_user` **11/0**、`builtin` **53/0**、
  `action_reauth` 1/0；`zaobot-server -- nosql` **14/0**；`fmt` 与两包 `clippy`
  （`-D warnings`）通过。
- **前端**：97 个测试文件、**2331** 用例通过；`npm run build`（tsc + vite）通过。
- **未验证**：真实 Docker Redis/Mongo 容器上的 `redis-cli`/`mongosh` 执行、
  MongoDB 8.0 `usersInfo` 的实际返回形态、轮换口令后既有连接的 AUTH 行为、
  备份/恢复、键/文档浏览、远程/宿主手工来源、离线包打包；**未部署**。
  测试服务器 139.159.162.131 仍运行 1.10.23（schema 17）；真实生产未提供。
- **范围**：备份/恢复按用户要求暂缓（“备份先不做”），不在本阶段。
