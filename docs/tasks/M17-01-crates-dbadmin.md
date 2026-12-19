# M17-01 `crates/dbadmin`：客户端封装与只读清单

> **修订（2026-11-23，0.8.0 之后）**：迁移编号用 **v13**——v12 已被 M16-03 证书库占用
> （`LATEST_SCHEMA_VERSION = 12`），v9 = TOTP。动手前仍用
> `grep -n "fn migrate_v" crates/core/src/db.rs` 复核，取最大值 +1。
> 0.8.0 已发布，当前无其它后端任务；`scripts/smoke-agent.py` 的计数已动态派生，本任务不碰脚本。
> 生产已有证书库 v12；本任务只追加 `db_connections`，不改证书表。

> **修订（2026-11-21）**：下文的「v10」不要写死。迁移编号在落地时取下一个空号
> （`grep -n "fn migrate_v" crates/core/src/db.rs` 的最大值加一；当前已用到 v9 = M18-02 TOTP）。

> M17 的第一份。先读 `docs/ADR-018-数据库管理.md`（全文）、
> `crates/discover/src/database.rs`（现有探测，复用结论不重复找）、M12-02 的 `CmdSpec`。
> 迁移编号：**v10**（v9 = M16-03 证书库）。

## 做到什么

- 用 `mysql` / `psql` 命令行执行**固定的几条语句**：列库、库大小、用户、版本、连接数
- 口令走临时文件（`--defaults-extra-file` / `PGPASSFILE`），不进 argv、不进 env 值
- 连接配置入库（`db_connections`），口令用主密钥加密
- 不做任何写操作（建库/建用户等在 M17-02/03）

## 可改文件

```
Cargo.toml                          workspace members + crates/dbadmin
crates/dbadmin/Cargo.toml           新建
crates/dbadmin/src/lib.rs           Client 门面
crates/dbadmin/src/types.rs         newtype 与结构体
crates/dbadmin/src/mysql.rs         MySQL 实现
crates/dbadmin/src/postgres.rs      PG 实现
crates/dbadmin/src/creds.rs         临时凭证文件
crates/dbadmin/src/error.rs
crates/core/src/db.rs               v10 迁移 + db_connections CRUD
```

不许碰 `crates/server`、`crates/server/web/**`、`scripts/**`。`crates/dbadmin` 不依赖 core。

## 一、newtype（`types.rs`）

```rust
/// [A-Za-z0-9_]{1,64}。不含连字符与 $——见 ADR-018 决策三。
pub struct DbName(String);
pub struct DbUser(String);       // ≤ 32
/// 授权主机：只允许四个值
pub enum GrantHost { Localhost, Loopback, LoopbackV6, Any }
/// 权限集合，白名单枚举，不自由文本
pub enum Privilege { All, Select, Insert, Update, Delete, Create, Drop, Index, Alter, References }
```

`DbName`/`DbUser` 的解析拒绝一切白名单外字符；`Privilege` 到 SQL 关键字的映射唯一。

## 二、连接（`types.rs` + `lib.rs`）

```rust
pub enum Engine { MySql, Postgres }

pub struct Endpoint {
    /// MySQL 的 unix socket；Some 时优先于 host/port
    pub socket: Option<PathBuf>,
    pub host: String,             // 缺省 127.0.0.1
    pub port: u16,                // 缺省 3306 / 5432
}
pub struct Credentials { pub user: String, pub password: Option<String> }

pub struct Client { runner: Arc<dyn CommandRunner>, engine: Engine, endpoint: Endpoint, creds: Credentials }
impl Client {
    pub fn new(...) -> Self;
    /// 按发行版默认的免密方式连：MySQL root via socket、PG postgres via peer。
    pub fn local_default(runner, engine) -> Self;
}
```

## 三、只读清单

```rust
pub async fn version(&self) -> Result<String, DbError>;
pub async fn list_databases(&self) -> Result<Vec<DbSummary>, DbError>;   // 名字 + 大小（可选）
pub async fn list_users(&self) -> Result<Vec<DbUserInfo>, DbError>;     // 名字、host（MySQL）、是否超级用户
pub async fn connections(&self) -> Result<u64, DbError>;
```

### MySQL

- 客户端：`mysql --batch --skip-column-names`
- 连接：socket 时 `--socket <path>`；否则 `-h host -P port`
- 凭证：`--defaults-extra-file=<临时>`，内容：

  ```
  [client]
  user=root
  password=…
  ```

  文件 0600，目录 0700（`<TMPDIR>` 下的 `zaobot-db-<rand>/`），命令结束（成功或失败）即删
- 语句：

| 方法 | SQL |
|---|---|
| version | `SELECT VERSION()` |
| list_databases | `SELECT schema_name, IFNULL(ROUND(SUM(data_length+index_length)/1024/1024),0) FROM information_schema.schemata s LEFT JOIN information_schema.tables t ON t.table_schema=s.schema_name GROUP BY schema_name ORDER BY schema_name` |
| list_users | `SELECT user, host FROM mysql.user ORDER BY user, host` |
| connections | `SHOW STATUS LIKE 'Threads_connected'` |

- 大库上 size 聚合慢：`list_databases(with_sizes=false)` 只查 `SHOW DATABASES`，大小由调用方按需再查
- 解析：TSV，一行一记录；`NULL` 是字面 `NULL`

### PostgreSQL

- 客户端：`psql -At -F '\t'`，连接串用分离参数 `-h -p -U -d postgres`，不走 URL（URL 会把口令带进 argv）
- 凭证：`PGPASSFILE=<临时>`（0600），格式 `host:port:*:user:password`
- 免密本地：`run_as = Some("postgres")` + 不带 PGPASSFILE（peer 认证）。
  `Client::local_default(Postgres)` 用 `run_as: postgres`
- 语句：

| 方法 | SQL |
|---|---|
| version | `SHOW server_version` |
| list_databases | `SELECT datname, pg_database_size(datname) FROM pg_database WHERE datistemplate = false ORDER BY datname` |
| list_users | `SELECT rolname, rolsuper::text FROM pg_roles ORDER BY rolname` |
| connections | `SELECT count(*) FROM pg_stat_activity` |

**SQL 里的标识符**：本任务的语句不含用户输入，写死。

## 四、凭证存储（v10）

```sql
CREATE TABLE db_connections (
    id           TEXT PRIMARY KEY,       -- d_<12 hex>
    engine       TEXT NOT NULL,          -- 'mysql' | 'postgres'
    name         TEXT NOT NULL,
    socket       TEXT,
    host         TEXT NOT NULL DEFAULT '127.0.0.1',
    port         INTEGER NOT NULL,
    username     TEXT NOT NULL,
    password_enc TEXT,                   -- 主密钥密文；空表示免密（socket/peer）
    created_at   INTEGER NOT NULL
);
```

`db.rs` 加 CRUD：`upsert_db_connection / list_db_connections / get_db_connection / delete_db_connection`。
密文格式与 provider 的 `api_key_enc` 一致（AES-256-GCM，`MasterKey` 在 server 层）。

## 五、测试（≥ 24，MockRunner）

| 组 | 用例 |
|---|---|
| newtype | 合法名；连字符/`$`/空/超 32 拒绝 |
| MySQL argv | socket 连接参数齐全；TCP 参数；`--batch --skip-column-names`；语句与预期逐字一致 |
| PG argv | `-At`；不带口令在 argv；`run_as=postgres` |
| 凭证文件 | 生成的内容正确；权限 0600（检查目录 0700）；调用后文件不存在（成功与失败两条路径） |
| 解析 | TSV 正常；NULL 字面；列数不匹配的行跳过并计数；空输出 → 空数组 |
| 大小 | with_sizes=false 时不查 information_schema |
| 错误 | mysql 报 `Access denied` → `DbError::Auth`；`Can't connect` → `Unavailable`；psql 的对应文本 |
| 版本 | 版本字符串原样返回（不做语义化版本解析） |

## 验收

```bash
python scripts/devbox.py test -p zaobot-dbadmin
python scripts/devbox.py test -p zaobot-core
python scripts/devbox.py check
```

## 硬约束

1. 口令绝不进 argv、绝不进 `CmdSpec.env` 的值（`PGPASSFILE` 的值是路径，可以）
2. 没有任意 SQL 接口；本 crate 的每个语句是写死的
3. 临时凭证文件在任何路径上都要删（含 panic？用 RAII guard 或显式 finally 语义）
4. v10 迁移只追加
5. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- 临时目录的 `TMPDIR` 来源与权限；面板以 root 跑时 `/tmp` 的 sticky 位是否足够
- MySQL socket 与 TCP 两种连接在 argv 上的差异
- `Access denied` / `Can't connect` 的错误文本在各版本是否稳定，你依据什么分类
- `with_sizes` 的接口形态（布尔还是单独方法），为什么
