//! 数据库管理客户端封装。
//!
//! 不链驱动，只调 `mysql` / `psql` 命令行客户端（ADR-018 决策一）；每条语句
//! 都是写死的，没有任意 SQL 入口（决策三、四）。口令只出现在 0600 的临时
//! 文件里：MySQL 用 `--defaults-extra-file`，PostgreSQL 用 `PGPASSFILE`
//! 的**路径**——argv 与 `CmdSpec.env` 的值里都没有口令。
//!
//! 写操作（M17-02）多一条约束：带口令的 SQL **只经 stdin** 送进客户端，
//! 不进 argv、不进临时文件。语句由 newtype 拼装，没有未校验字符串进入 SQL。
//!
//! 本 crate 不依赖 `zaobot-core`，连接配置怎么存由 server 层决定。

pub mod error;
pub mod types;

mod creds;
mod mysql;
mod postgres;

pub use error::DbError;
pub use types::{
    Credentials, DbCounters, DbDiagnostics, DbName, DbProcess, DbSummary, DbUser, DbUserInfo,
    Endpoint, Engine, GrantHost, Privilege, Secret,
};

use std::path::{Path, PathBuf};
use std::sync::Arc;
use zaobot_tools::{CmdOutput, CmdSpec, CommandRunner};

/// MySQL 恢复的内存上限：备份文件超过 64 MB 时拒绝，提示走命令行恢复。
/// PostgreSQL 的 `pg_restore` 直接读文件路径，不经过内存，不受这个上限约束。
/// 流式 stdin（`stdin_file`）是 M17-02b 的范围，本任务不扩 `crates/tools`。
pub const MAX_RESTORE_BYTES: u64 = 64 * 1024 * 1024;

/// 进程清单一次最多返回的条数；`Client::processes` 会先把调用方的 limit
/// 夹到这个范围，再决定是否把数字写进 PostgreSQL 的 `LIMIT`。
pub const MAX_PROCESSES: u32 = 200;

/// 单条 query 的字符上限（含 MySQL 与 PostgreSQL 两侧）。
pub const MAX_PROCESS_QUERY_CHARS: usize = 2000;

/// 探测本地 MySQL socket 时看的路径，顺序与 `crates/discover` 一致。
const MYSQL_SOCKETS: [&str; 3] = [
    "/run/mysqld/mysqld.sock",
    "/var/run/mysqld/mysqld.sock",
    "/tmp/mysql.sock",
];

/// Debian / Ubuntu 的 PostgreSQL socket 目录。
const PG_SOCKET_DIRS: [&str; 2] = ["/var/run/postgresql", "/run/postgresql"];

/// 一个数据库连接。只读清单与固定语句写操作的集合（MySQL / PostgreSQL）。
///
/// `run_as` 用于 PostgreSQL 的本地 peer 认证：面板以 root 运行时通过
/// `runuser -u postgres` 启动 psql。MySQL 本地 socket 认证不需要切换用户。
pub struct Client {
    runner: Arc<dyn CommandRunner>,
    engine: Engine,
    endpoint: Endpoint,
    creds: Credentials,
    run_as: Option<String>,
}

impl Client {
    pub fn new(
        runner: Arc<dyn CommandRunner>,
        engine: Engine,
        endpoint: Endpoint,
        creds: Credentials,
    ) -> Self {
        Self {
            runner,
            engine,
            endpoint,
            creds,
            run_as: None,
        }
    }

    /// 发行版默认的免密方式：
    ///
    /// - MySQL：root + unix socket（Debian/Ubuntu 的 `unix_socket` 插件）
    /// - PostgreSQL：postgres + peer（`run_as = postgres`，不建 PGPASSFILE）
    ///
    /// socket 路径先看常见位置，找不到时退回 Debian 的默认路径；真正的
    /// 连接失败会带着客户端原文返回，不会被这里静默吞掉。
    pub fn local_default(runner: Arc<dyn CommandRunner>, engine: Engine) -> Self {
        match engine {
            Engine::MySql => {
                let socket = MYSQL_SOCKETS
                    .iter()
                    .map(PathBuf::from)
                    .find(|p| p.exists())
                    .unwrap_or_else(|| PathBuf::from(MYSQL_SOCKETS[0]));
                Self {
                    runner,
                    engine,
                    endpoint: Endpoint {
                        socket: Some(socket),
                        host: "127.0.0.1".into(),
                        port: Engine::MySql.default_port(),
                    },
                    creds: Credentials {
                        user: "root".into(),
                        password: None,
                    },
                    run_as: None,
                }
            }
            Engine::Postgres => {
                let socket = PG_SOCKET_DIRS
                    .iter()
                    .map(PathBuf::from)
                    .find(|p| p.is_dir())
                    .unwrap_or_else(|| PathBuf::from(PG_SOCKET_DIRS[0]));
                Self {
                    runner,
                    engine,
                    endpoint: Endpoint {
                        socket: Some(socket),
                        host: "127.0.0.1".into(),
                        port: Engine::Postgres.default_port(),
                    },
                    creds: Credentials {
                        user: "postgres".into(),
                        password: None,
                    },
                    run_as: Some("postgres".into()),
                }
            }
        }
    }

    /// 以指定系统用户运行客户端。PostgreSQL 本地 peer 认证用。
    ///
    /// 只对**免密**连接生效：有口令时客户端依赖 PGPASSFILE，而临时文件的属主
    /// 是面板进程，切换用户后目标用户反而读不到它。
    pub fn with_run_as(mut self, user: impl Into<String>) -> Self {
        self.run_as = Some(user.into());
        self
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    pub fn credentials(&self) -> &Credentials {
        &self.creds
    }

    pub fn run_as(&self) -> Option<&str> {
        self.run_as.as_deref()
    }

    /// 服务端版本。**原样返回**，不做语义化版本解析——MySQL 的
    /// `8.0.36-0ubuntu0.22.04.1`、MariaDB 的 `10.11.6-MariaDB` 与
    /// PostgreSQL 的 `16.4` 都不是同一个语法。
    pub async fn version(&self) -> Result<String, DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::VERSION_SQL,
            Engine::Postgres => postgres::VERSION_SQL,
        };
        let out = self.query(sql).await?;
        out.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_string)
            .ok_or_else(|| DbError::Parse("版本输出为空".into()))
    }

    /// 库清单。`with_sizes=false` 时 MySQL 只发 `SHOW DATABASES`——大库上
    /// `information_schema` 的聚合要秒级，ADR-018 决策五把它留给「详情」按需加载。
    pub async fn list_databases(&self, with_sizes: bool) -> Result<Vec<DbSummary>, DbError> {
        let sql = match (self.engine, with_sizes) {
            (Engine::MySql, false) => mysql::DATABASES_SQL,
            (Engine::MySql, true) => mysql::DATABASES_WITH_SIZES_SQL,
            (Engine::Postgres, false) => postgres::DATABASES_SQL,
            (Engine::Postgres, true) => postgres::DATABASES_WITH_SIZES_SQL,
        };
        let out = self.query(sql).await?;
        let (rows, skipped) = match self.engine {
            Engine::MySql => mysql::parse_databases(&out, with_sizes),
            Engine::Postgres => postgres::parse_databases(&out, with_sizes),
        };
        warn_skipped(self.engine, "databases", skipped);
        Ok(rows)
    }

    /// 用户清单。MySQL 带 host，PostgreSQL 带 `rolsuper`。
    pub async fn list_users(&self) -> Result<Vec<DbUserInfo>, DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::USERS_SQL,
            Engine::Postgres => postgres::USERS_SQL,
        };
        let out = self.query(sql).await?;
        let (rows, skipped) = match self.engine {
            Engine::MySql => mysql::parse_users(&out),
            Engine::Postgres => postgres::parse_users(&out),
        };
        warn_skipped(self.engine, "users", skipped);
        Ok(rows)
    }

    /// 当前连接数。
    pub async fn connections(&self) -> Result<u64, DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::CONNECTIONS_SQL,
            Engine::Postgres => postgres::CONNECTIONS_SQL,
        };
        let out = self.query(sql).await?;
        match self.engine {
            Engine::MySql => mysql::parse_connections(&out),
            Engine::Postgres => postgres::parse_connections(&out),
        }
    }

    /// 运行态诊断。只调固定语句；MySQL 需要三次客户端调用（版本、状态、
    /// 连接上限），PostgreSQL 两次（版本、聚合状态）。
    ///
    /// 除 `connections` 外的读数都是可选的：服务端版本差异或权限限制导致
    /// 某个变量缺失时返回 `None`，不伪造 0。
    pub async fn diagnostics(&self) -> Result<DbDiagnostics, DbError> {
        let version = self.version().await?;
        match self.engine {
            Engine::MySql => {
                let status = self.query(mysql::DIAGNOSTICS_STATUS_SQL).await?;
                let variables = self.query(mysql::MAX_CONNECTIONS_SQL).await?;
                mysql::parse_diagnostics(version, &status, &variables)
            }
            Engine::Postgres => {
                let out = self.query(postgres::DIAGNOSTICS_SQL).await?;
                postgres::parse_diagnostics(version, &out)
            }
        }
    }

    /// 会话/进程快照。`limit` 夹到 `1..=MAX_PROCESSES`；不接受任何 SQL 参数。
    pub async fn processes(&self, limit: u32) -> Result<Vec<DbProcess>, DbError> {
        let limit = limit.clamp(1, MAX_PROCESSES);
        match self.engine {
            Engine::MySql => {
                let out = self.query(mysql::PROCESSLIST_SQL).await?;
                let (rows, skipped) = mysql::parse_processes(&out, limit);
                warn_skipped(self.engine, "processes", skipped);
                Ok(rows)
            }
            Engine::Postgres => {
                // limit 是已经夹到 1..=200 的整数，不是用户字符串；写进 LIMIT
                // 只是让服务端少返回一些行，与「任意 SQL」无关。
                let sql = postgres::processes_sql(limit);
                let out = self.query(&sql).await?;
                let (rows, skipped) = postgres::parse_processes(&out, limit);
                warn_skipped(self.engine, "processes", skipped);
                Ok(rows)
            }
        }
    }

    /// 执行一条固定语句。凭证 guard 活到命令结束（含错误路径）。
    async fn query(&self, sql: &str) -> Result<String, DbError> {
        let (spec, _cred_guard) = match self.engine {
            Engine::MySql => mysql::command(&self.endpoint, &self.creds, sql)?,
            Engine::Postgres => postgres::command(&self.endpoint, &self.creds, sql)?,
        };
        Ok(self.run_spec(spec).await?.stdout)
    }

    /// 统一执行路径：套 `run_as`（仅免密时）、执行、非零退出分类。
    async fn run_spec(&self, mut spec: CmdSpec) -> Result<CmdOutput, DbError> {
        if let Some(user) = &self.run_as {
            if self.creds.password.is_none() {
                spec = spec.run_as(user);
            }
        }
        let out = self
            .runner
            .exec(spec)
            .await
            .map_err(error::from_tool_error)?;
        if !out.success() {
            return Err(error::classify_failure(self.engine, out.code, &out.stderr));
        }
        Ok(out)
    }

    /// 写语句：MySQL 走 `mysql --batch`，PostgreSQL 走 `psql … ON_ERROR_STOP=1`，
    /// 两者的语句都只经 stdin。
    async fn execute_write(&self, sql: &str) -> Result<(), DbError> {
        let (spec, _cred_guard) = match self.engine {
            Engine::MySql => mysql::write_command(&self.endpoint, &self.creds, sql)?,
            Engine::Postgres => postgres::write_command(&self.endpoint, &self.creds, sql)?,
        };
        self.run_spec(spec).await?;
        Ok(())
    }

    /// 建库。MySQL 的 `charset` 只接受 `utf8mb4` / `utf8mb4_unicode_ci`；
    /// PostgreSQL 没有字符集概念，`charset` 被忽略（调用方在计划里注明）。
    pub async fn create_database(&self, db: &DbName, charset: &str) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::create_database_sql(db, charset)?,
            Engine::Postgres => postgres::create_database_sql(db),
        };
        self.execute_write(&sql).await
    }

    pub async fn drop_database(&self, db: &DbName) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::drop_database_sql(db),
            Engine::Postgres => postgres::drop_database_sql(db),
        };
        self.execute_write(&sql).await
    }

    /// 建用户。PostgreSQL 没有 `user@host`，`host` 被忽略；语句里的口令
    /// 只出现在 stdin。
    pub async fn create_user(
        &self,
        user: &DbUser,
        host: GrantHost,
        password: &Secret,
    ) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::create_user_statement(user, host, password),
            Engine::Postgres => postgres::create_user_sql(user, password),
        };
        self.execute_write(&sql).await
    }

    pub async fn set_password(
        &self,
        user: &DbUser,
        host: GrantHost,
        password: &Secret,
    ) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::alter_password_statement(user, host, password),
            Engine::Postgres => postgres::alter_password_sql(user, password),
        };
        self.execute_write(&sql).await
    }

    pub async fn drop_user(&self, user: &DbUser, host: GrantHost) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::drop_user_sql(user, host),
            Engine::Postgres => postgres::drop_user_sql(user),
        };
        self.execute_write(&sql).await
    }

    pub async fn grant(
        &self,
        user: &DbUser,
        host: GrantHost,
        db: &DbName,
        privs: &[Privilege],
    ) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::grant_sql(user, host, db, privs)?,
            Engine::Postgres => postgres::grant_sql(user, db, privs)?,
        };
        self.execute_write(&sql).await
    }

    pub async fn revoke(
        &self,
        user: &DbUser,
        host: GrantHost,
        db: &DbName,
        privs: &[Privilege],
    ) -> Result<(), DbError> {
        let sql = match self.engine {
            Engine::MySql => mysql::revoke_sql(user, host, db, privs)?,
            Engine::Postgres => postgres::revoke_sql(user, db, privs)?,
        };
        self.execute_write(&sql).await
    }

    /// 导出到 `dest`。MySQL 用 `mysqldump -r <文件>`，PostgreSQL 用
    /// `pg_dump -Fc -f <文件>`；两者都由客户端直接写盘，不把库读进内存。
    /// 返回产物字节数；命令成功却没写文件是异常，报错而不是返回 0。
    pub async fn dump(&self, db: &DbName, dest: &Path) -> Result<u64, DbError> {
        let (spec, _cred_guard) = match self.engine {
            Engine::MySql => mysql::dump_command(&self.endpoint, &self.creds, db, dest)?,
            Engine::Postgres => postgres::dump_command(&self.endpoint, &self.creds, db, dest)?,
        };
        // pg_dump 直接写 `-f` 目标；失败时清掉半截归档。MySQL 分支保持原行为。
        let before = (self.engine == Engine::Postgres).then(|| postgres::dump_target_state(dest));
        if let Err(err) = self.run_spec(spec).await {
            if let Some(before) = before {
                postgres::remove_partial_dump(dest, before);
                return Err(error::with_program(err, "pg_dump"));
            }
            return Err(err);
        }
        std::fs::metadata(dest)
            .map(|m| m.len())
            .map_err(|e| DbError::Io(format!("导出文件 {} 不可读：{e}", dest.display())))
    }

    /// 从 `src` 恢复。
    ///
    /// - MySQL：文件 ≤ 64 MB，整份读进内存后经 stdin 喂给 `mysql <db>`。
    /// - PostgreSQL：`pg_restore -d <db> <文件>` 直接读文件，不受 64 MB 限制；
    ///   `clean=true` 时加 `--clean --if-exists`（先删库内已有对象，破坏性）。
    pub async fn restore(&self, db: &DbName, src: &Path, clean: bool) -> Result<(), DbError> {
        if self.engine == Engine::MySql {
            if clean {
                return Err(DbError::Invalid(
                    "clean 只对 PostgreSQL 有效：MySQL 的恢复不会先删除已有对象".into(),
                ));
            }
            let meta = std::fs::metadata(src).map_err(|e| {
                DbError::Invalid(format!("备份文件不可读：{}（{e}）", src.display()))
            })?;
            if meta.len() > MAX_RESTORE_BYTES {
                return Err(DbError::Invalid(format!(
                    "备份过大，请在命令行恢复（{} 字节，上限 64 MB）",
                    meta.len()
                )));
            }
            let bytes = std::fs::read(src).map_err(|e| {
                DbError::Invalid(format!("备份文件不可读：{}（{e}）", src.display()))
            })?;
            let (spec, _cred_guard) =
                mysql::restore_command(&self.endpoint, &self.creds, db, bytes)?;
            self.run_spec(spec).await?;
            return Ok(());
        }

        let (spec, _cred_guard) =
            postgres::restore_command(&self.endpoint, &self.creds, db, src, clean)?;
        self.run_spec(spec)
            .await
            .map_err(|e| error::with_program(e, "pg_restore"))?;
        Ok(())
    }
}

/// 纯语句/命令行展示，供剧本动作的预演使用。**没有任何带口令的版本**：
/// 口令只由 [`Client`] 的写方法在 stdin 语句里使用。
pub fn create_database_statement(
    engine: Engine,
    db: &DbName,
    charset: &str,
) -> Result<String, DbError> {
    match engine {
        Engine::MySql => mysql::create_database_sql(db, charset),
        // PostgreSQL 没有字符集概念：charset 被忽略，语句里不出现。
        Engine::Postgres => Ok(postgres::create_database_sql(db)),
    }
}

pub fn drop_database_statement(engine: Engine, db: &DbName) -> String {
    match engine {
        Engine::MySql => mysql::drop_database_sql(db),
        Engine::Postgres => postgres::drop_database_sql(db),
    }
}

pub fn create_user_plan(engine: Engine, user: &DbUser, host: GrantHost) -> String {
    match engine {
        Engine::MySql => mysql::create_user_plan(user, host),
        Engine::Postgres => postgres::create_user_plan(user),
    }
}

pub fn alter_password_plan(engine: Engine, user: &DbUser, host: GrantHost) -> String {
    match engine {
        Engine::MySql => mysql::alter_password_plan(user, host),
        Engine::Postgres => postgres::alter_password_plan(user),
    }
}

pub fn drop_user_statement(engine: Engine, user: &DbUser, host: GrantHost) -> String {
    match engine {
        Engine::MySql => mysql::drop_user_sql(user, host),
        Engine::Postgres => postgres::drop_user_sql(user),
    }
}

pub fn grant_statement(
    engine: Engine,
    user: &DbUser,
    host: GrantHost,
    db: &DbName,
    privs: &[Privilege],
) -> Result<String, DbError> {
    match engine {
        Engine::MySql => mysql::grant_sql(user, host, db, privs),
        Engine::Postgres => postgres::grant_sql(user, db, privs),
    }
}

pub fn revoke_statement(
    engine: Engine,
    user: &DbUser,
    host: GrantHost,
    db: &DbName,
    privs: &[Privilege],
) -> Result<String, DbError> {
    match engine {
        Engine::MySql => mysql::revoke_sql(user, host, db, privs),
        Engine::Postgres => postgres::revoke_sql(user, db, privs),
    }
}

pub fn dump_command_line(engine: Engine, db: &DbName, dest: &Path) -> String {
    match engine {
        Engine::MySql => format!(
            "mysqldump --single-transaction --routines --triggers -r {} --databases {}",
            dest.display(),
            db.as_str()
        ),
        Engine::Postgres => format!("pg_dump -Fc -d {} -f {}", db.as_str(), dest.display()),
    }
}

pub fn restore_command_line(engine: Engine, db: &DbName, src: &Path, clean: bool) -> String {
    match engine {
        Engine::MySql => format!("mysql {} < {}", db.as_str(), src.display()),
        Engine::Postgres => {
            let flags = if clean { "--clean --if-exists " } else { "" };
            format!("pg_restore {flags}-d {} {}", db.as_str(), src.display())
        }
    }
}

/// 一行一条记录、制表符分隔。`NULL` 保持为字面量，由各引擎的解析器决定
/// 它是不是「未知」。
pub(crate) struct ParsedTable {
    pub(crate) rows: Vec<Vec<String>>,
    pub(crate) skipped: usize,
}

/// `mysql --batch` / `psql -At` 的共用 TSV 解析。
///
/// 列数不是 `expected_cols` 的行跳过并计数；空行不算记录。输出末尾的
/// CRLF 与空行不影响结果。**不做列名映射**：查询里 `SELECT` 的列顺序就是
/// 解析顺序（ADR-018 决策五）。
pub(crate) fn parse_tsv(stdout: &str, expected_cols: usize) -> ParsedTable {
    let mut rows = Vec::new();
    let mut skipped = 0usize;
    for line in stdout.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let cols: Vec<String> = line.split('\t').map(str::to_string).collect();
        if cols.len() != expected_cols {
            skipped += 1;
            continue;
        }
        rows.push(cols);
    }
    ParsedTable { rows, skipped }
}

fn warn_skipped(engine: Engine, what: &str, skipped: usize) {
    if skipped > 0 {
        tracing::warn!(
            engine = engine.as_str(),
            table = what,
            skipped,
            "跳过列数不匹配或值非法的输出行"
        );
    }
}

/// 进程清单的一行：最多切成 `cols` 段，最后一段吃掉剩余内容。
///
/// `SHOW FULL PROCESSLIST` 的 `Info` 与 `pg_stat_activity.query` 都可能
/// 含制表符；MySQL `--batch` 会转义，但这里仍按「最后一列兜底」解析，
/// 避免一个真实的制表符让整行被当成列数不匹配而丢掉。
pub(crate) fn split_process_line(line: &str, cols: usize) -> Option<Vec<String>> {
    let parts: Vec<String> = line.splitn(cols, '\t').map(str::to_string).collect();
    (parts.len() == cols).then_some(parts)
}

/// 进程 query 的归一化：控制符（换行、制表、回车等）一律变空格，
/// 再按**字符**截断到上限。展示层不会再看到破坏行结构的字符。
pub(crate) fn clean_query(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_PROCESS_QUERY_CHARS)
        .collect()
}

/// 空字段与 MySQL 的字面量 `NULL` 都视为未知。
pub(crate) fn optional_field(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() || text == "NULL" {
        None
    } else {
        Some(text.to_string())
    }
}

/// 可选计数列；空 / `NULL` / 非数字都返回 `None`（未知不是 0）。
pub(crate) fn parse_opt_u64(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_tools::MockRunner;

    #[test]
    fn parse_tsv_reads_rows_and_keeps_null_literal() {
        let parsed = parse_tsv("app\t12\nlogs\tNULL\n", 2);
        assert_eq!(parsed.skipped, 0);
        assert_eq!(
            parsed.rows,
            vec![
                vec!["app".to_string(), "12".to_string()],
                vec!["logs".to_string(), "NULL".to_string()],
            ]
        );
    }

    #[test]
    fn parse_tsv_counts_wrong_column_rows() {
        let parsed = parse_tsv("a\tb\nonly-one\na\tb\tc\n", 2);
        assert_eq!(parsed.rows, vec![vec!["a".to_string(), "b".to_string()]]);
        assert_eq!(parsed.skipped, 2, "少列与多列都要计数");
    }

    #[test]
    fn parse_tsv_empty_output_is_empty() {
        for stdout in ["", "\n", "\n\n"] {
            let parsed = parse_tsv(stdout, 2);
            assert!(parsed.rows.is_empty());
            assert_eq!(parsed.skipped, 0);
        }
    }

    #[test]
    fn parse_tsv_tolerates_crlf() {
        let parsed = parse_tsv("app\t12\r\nlogs\t3\r\n", 2);
        assert_eq!(parsed.rows.len(), 2);
        assert_eq!(parsed.rows[0][1], "12", "行尾的 \\r 不能混进最后一个字段");
    }

    #[test]
    fn local_default_mysql_is_root_on_socket_without_password() {
        let c = Client::local_default(Arc::new(MockRunner::new()), Engine::MySql);
        assert_eq!(c.credentials().user, "root");
        assert_eq!(c.credentials().password, None);
        assert!(c.endpoint().socket.is_some());
        assert_eq!(c.run_as(), None);
    }

    #[test]
    fn credentials_are_not_debug_printed() {
        let c = Credentials {
            user: "app".into(),
            password: Some("top-secret".into()),
        };
        assert!(!format!("{c:?}").contains("top-secret"));
    }

    // ---------------- M17-02 写方法 ----------------

    use crate::types::{DbName, DbUser, GrantHost, Privilege, Secret};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use zaobot_tools::{CmdOutput, CommandRunner};

    fn write_client(runner: Arc<MockRunner>) -> Client {
        Client::local_default(runner, Engine::MySql)
    }

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("zaobot-dbadmin-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn stdin_text(spec: &CmdSpec) -> String {
        String::from_utf8(spec.stdin.clone().unwrap_or_default()).unwrap()
    }

    fn joined_args(spec: &CmdSpec) -> String {
        spec.args.join(" ")
    }

    #[tokio::test]
    async fn create_and_drop_database_use_stdin_and_fixed_sql() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let db = DbName::parse("app").unwrap();

        c.create_database(&db, "utf8mb4").await.unwrap();
        let spec = &runner.specs()[0];
        assert_eq!(
            stdin_text(spec),
            "CREATE DATABASE app CHARACTER SET utf8mb4"
        );
        assert!(
            !joined_args(spec).contains("CREATE DATABASE"),
            "语句不能进 argv：{}",
            joined_args(spec)
        );
        assert!(!spec.args.contains(&"-e".to_string()));

        c.create_database(&db, "utf8mb4_unicode_ci").await.unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[1]),
            "CREATE DATABASE app CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        );

        c.drop_database(&db).await.unwrap();
        assert_eq!(stdin_text(&runner.specs()[2]), "DROP DATABASE app");
    }

    #[tokio::test]
    async fn unknown_charset_is_rejected_before_any_command() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let err = c
            .create_database(&DbName::parse("app").unwrap(), "utf8mb4; DROP")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("utf8mb4"), "{err}");
        assert!(runner.specs().is_empty(), "非法字符集不该启动客户端");
    }

    #[tokio::test]
    async fn create_user_keeps_the_password_out_of_argv() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let secret = Secret::parse("Sup3r-Secret!").unwrap();

        c.create_user(
            &DbUser::parse("app").unwrap(),
            GrantHost::Localhost,
            &secret,
        )
        .await
        .unwrap();

        let spec = &runner.specs()[0];
        assert!(spec.args.contains(&"--batch".into()));
        assert!(!joined_args(spec).contains("Sup3r-Secret!"));
        assert!(!spec.display().contains("Sup3r-Secret!"));
        assert_eq!(
            stdin_text(spec),
            "CREATE USER 'app'@'localhost' IDENTIFIED BY 'Sup3r-Secret!'"
        );
        assert!(
            !spec.args.iter().any(|a| a == "-e"),
            "带口令的语句绝不能走 -e"
        );
    }

    #[tokio::test]
    async fn set_password_and_drop_user_statements_are_exact() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let user = DbUser::parse("app").unwrap();
        let secret = Secret::parse("N3w-Pass!").unwrap();

        c.set_password(&user, GrantHost::Loopback, &secret)
            .await
            .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[0]),
            "ALTER USER 'app'@'127.0.0.1' IDENTIFIED BY 'N3w-Pass!'"
        );

        c.drop_user(&user, GrantHost::Any).await.unwrap();
        assert_eq!(stdin_text(&runner.specs()[1]), "DROP USER 'app'@'%'");
    }

    #[tokio::test]
    async fn grant_and_revoke_statements_use_type_mapped_privileges() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let user = DbUser::parse("app").unwrap();
        let db = DbName::parse("shop").unwrap();

        c.grant(
            &user,
            GrantHost::Localhost,
            &db,
            &[Privilege::Select, Privilege::Insert],
        )
        .await
        .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[0]),
            "GRANT SELECT, INSERT ON shop.* TO 'app'@'localhost'"
        );

        c.revoke(&user, GrantHost::Localhost, &db, &[Privilege::All])
            .await
            .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[1]),
            "REVOKE ALL PRIVILEGES ON shop.* FROM 'app'@'localhost'"
        );

        let err = c
            .grant(&user, GrantHost::Localhost, &db, &[])
            .await
            .unwrap_err();
        assert!(err.to_string().contains("至少要给一项权限"), "{err}");
    }

    /// `dump` 不走内存：`mysqldump -r <文件>` 由客户端自己写盘。
    struct DumpRunner {
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl CommandRunner for DumpRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(program, "mysqldump");
            let pos = args.iter().position(|a| a == "-r").unwrap();
            std::fs::write(&args[pos + 1], b"-- dump\n").unwrap();
            Ok(CmdOutput::ok(""))
        }
    }

    #[tokio::test]
    async fn dump_uses_mysqldump_r_and_returns_the_file_size() {
        let runner = Arc::new(DumpRunner {
            calls: AtomicUsize::new(0),
        });
        let c = Client::local_default(runner.clone(), Engine::MySql);
        let dir = tmp("dump");
        let dest = dir.join("app.sql");

        let bytes = c.dump(&DbName::parse("app").unwrap(), &dest).await.unwrap();
        assert_eq!(bytes, std::fs::metadata(&dest).unwrap().len());
        assert!(bytes > 0);
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_feeds_the_file_through_stdin_without_e() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let dir = tmp("restore");
        let src = dir.join("app.sql");
        std::fs::write(&src, b"INSERT INTO t VALUES (1);\n").unwrap();

        c.restore(&DbName::parse("app").unwrap(), &src, false)
            .await
            .unwrap();
        let spec = &runner.specs()[0];
        assert_eq!(stdin_text(spec), "INSERT INTO t VALUES (1);\n");
        assert_eq!(spec.args.last().map(String::as_str), Some("app"));
        assert!(!spec.args.iter().any(|a| a == "-e"));
        assert!(!joined_args(spec).contains("INSERT"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_refuses_backups_over_64_mb() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let dir = tmp("restore-big");
        let src = dir.join("big.sql");
        let f = std::fs::File::create(&src).unwrap();
        // 稀疏文件：不真的占 64 MB 磁盘。
        f.set_len(MAX_RESTORE_BYTES + 1).unwrap();
        drop(f);

        let err = c
            .restore(&DbName::parse("app").unwrap(), &src, false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("备份过大，请在命令行恢复"),
            "{err}"
        );
        assert!(runner.specs().is_empty(), "超限时不该启动 mysql");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn postgres_write_operations_now_dispatch_to_psql_stdin() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        let db = DbName::parse("app").unwrap();
        let user = DbUser::parse("app").unwrap();

        c.create_database(&db, "utf8mb4").await.unwrap();
        c.drop_database(&db).await.unwrap();
        c.drop_user(&user, GrantHost::Localhost).await.unwrap();

        let specs = runner.specs();
        assert_eq!(specs.len(), 3);
        assert_eq!(stdin_text(&specs[0]), "CREATE DATABASE app");
        assert_eq!(stdin_text(&specs[1]), "DROP DATABASE app");
        assert_eq!(stdin_text(&specs[2]), "DROP ROLE app");
        assert!(
            specs.iter().all(|s| s.program == "psql"),
            "PostgreSQL 写操作必须走 psql：{specs:?}"
        );
    }

    #[tokio::test]
    async fn mysql_restore_rejects_clean_instead_of_ignoring_it() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let c = write_client(runner.clone());
        let dir = tmp("restore-clean");
        let src = dir.join("app.sql");
        std::fs::write(&src, b"SELECT 1;\n").unwrap();

        let err = c
            .restore(&DbName::parse("app").unwrap(), &src, true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("clean 只对 PostgreSQL 有效"),
            "{err}"
        );
        assert!(runner.specs().is_empty(), "拒绝时不该启动 mysql");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
