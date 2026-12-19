# M17-03 PostgreSQL 支持

> 依赖 M17-01、M17-02。先读 `docs/ADR-018-数据库管理.md`、`crates/dbadmin/src/postgres.rs`、
> M17-02 的九个动作。

## 做到什么

M17-02 的动作接受 `engine: postgres`，并真正可用：建库、删库、建用户、改密、删用户、
授权、撤权、备份、恢复。

## 可改文件

```
crates/dbadmin/src/postgres.rs      只读方法旁的写方法
crates/dbadmin/src/types.rs         如需要：PG 的标识符规则
crates/playbook/src/actions.rs      去掉 engine=postgres 的「未提供」分支
```

不许碰 `crates/server`、`crates/server/web/**`、`scripts/**`。

## 一、PG 的标识符

PostgreSQL 把**未加引号的标识符折叠成小写**。`CREATE DATABASE MyDB` 实际建的是 `mydb`，
而面板随后按 `MyDB` 查就找不到。三种解法里选最简单的一种：

- **拒绝大写**：`engine=postgres` 时，`DbName`/`DbUser` 只接受 `[a-z0-9_]`。
  错误消息：「PostgreSQL 的库名与用户名只能用小写字母、数字与下划线
  （未加引号的标识符会被折叠成小写）」
- 不选「自动加双引号」：那会让大小写变得有意义，用户更容易困惑
- 不选「自动转小写」：静默改变用户输入比报错更糟

`types.rs` 增加 `fn validate_for(engine: Engine, name: &str) -> Result<(), String>`，
MySQL 分支维持现状。

## 二、语句

| 动作 | 语句 |
|---|---|
| `db_create` | `CREATE DATABASE <db>`（PG 没有字符集概念，`charset` 参数忽略并在计划里注明） |
| `db_drop` | `DROP DATABASE <db>` |
| `db_user_create` | `CREATE ROLE <u> LOGIN PASSWORD '<p>'` |
| `db_user_password` | `ALTER ROLE <u> PASSWORD '<p>'` |
| `db_user_drop` | `DROP ROLE <u>` |
| `db_grant` | `GRANT <PRIVS> ON DATABASE <db> TO <u>` |
| `db_revoke` | `REVOKE <PRIVS> ON DATABASE <db> FROM <u>` |
| `db_dump` | `pg_dump -Fc -d <db> -f <file>` |
| `db_restore` | `pg_restore -d <db> <file>`（加 `--clean --if-exists`？见下） |

- 语句经 stdin 喂给 `psql -v ON_ERROR_STOP=1 -At`：`ON_ERROR_STOP` 让第一个错误就退出，
  否则 psql 会继续执行后面的语句并返回 0
- `db_restore` 默认**不加** `--clean`：恢复到空库 / 新库是常见场景，`--clean` 会先删除对象，
  对已有库是破坏性的。表单/剧本参数提供 `clean: true` 再带
- `db_grant` 的权限映射：`ALL` → `ALL PRIVILEGES`，其余大写原样。
  PG 的 `ON DATABASE` 授权不包含表级权限——文档写明这是「连接到该库」的权限，
  表级授权不在 v1.0（ADR-018 的拒绝清单）
- `host` 参数在 PG 分支无意义（没有 user@host），忽略并在计划里注明

## 三、连接

- 本地默认：`run_as = Some("postgres")` + 不带 `PGPASSFILE`（peer 认证）。
  M17-01 的 `Client::local_default` 已这样做
- 远程 / 口令：`PGPASSFILE` 临时文件（M17-01）
- `psql` 参数：`-X`（不读 psqlrc）、`-q`、`-At`

## 四、测试（≥ 18）

| 组 | 用例 |
|---|---|
| 标识符 | `appdb` 通过；`AppDB`、`app-db`、`app$` 在 PG 分支拒绝且消息正确；MySQL 分支仍接受大写 |
| argv | 每条语句的 psql 调用含 `-v ON_ERROR_STOP=1 -At -X`；口令不在 argv |
| 语句 | 九个语句逐字；`charset` 在 PG 下被忽略且有注明；`host` 被忽略 |
| dump/restore | `pg_dump -Fc -d db -f file`；restore 默认无 `--clean`，`clean: true` 有时 |
| 授权 | `ALL` → `ALL PRIVILEGES`；多权限逗号连接 |
| 引擎分派 | `engine: postgres` 不再返回「M17-03 提供」；未知 engine 仍拒绝 |
| 免密 | local_default 的 `run_as=postgres`；有口令时 `PGPASSFILE` |
| 错误 | `role "x" does not exist` → not_found；`permission denied` → auth；连接失败 → unavailable |
| 回填 | 动作失败时 `StepOutput.stderr` 首行是 psql 的错误（不含口令） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-dbadmin
python scripts/devbox.py test -p zaobot-playbook
python scripts/devbox.py check
```

真实 PG 的执行在 M17-06 冒烟（Docker）里验证。

## 硬约束

1. 不引新 crate；psql / pg_dump / pg_restore 命令行
2. 口令不进 argv、不进剧本参数记录（沿用 M17-02 的 secret 机制）
3. PG 分支拒绝大写标识符，不静默转换
4. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- `ON_ERROR_STOP` 不加会怎样（举一个具体例子）
- `pg_dump -Fc` 与 `-f` 的组合在慢盘上的中断行为（文件会不会留下半截，你怎么处理）
- restore 的 `--clean` 取舍
- 表级授权不做，用户可能会问什么
