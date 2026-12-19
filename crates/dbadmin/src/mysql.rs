//! MySQL / MariaDB 的只读清单。
//!
//! 固定语句 + `mysql --batch --skip-column-names`。每条语句都是写死的，
//! 没有任何「把用户字符串拼进 SQL」的入口（ADR-018 决策三、决策四）。
//! 口令走 `--defaults-extra-file`，路径在 argv 里，口令不在。

use crate::creds::TempCred;
use crate::error::DbError;
use crate::types::{
    Credentials, DbCounters, DbDiagnostics, DbName, DbProcess, DbSummary, DbUser, DbUserInfo,
    Endpoint, GrantHost, Privilege, Secret,
};
use std::collections::HashMap;
use zaobot_tools::CmdSpec;

pub(crate) const VERSION_SQL: &str = "SELECT VERSION()";

pub(crate) const DATABASES_SQL: &str = "SHOW DATABASES";

/// 与任务书逐字一致；`ROUND(…/1024/1024)` 以 MiB 为单位聚合。
pub(crate) const DATABASES_WITH_SIZES_SQL: &str = "SELECT schema_name, IFNULL(ROUND(SUM(data_length+index_length)/1024/1024),0) FROM information_schema.schemata s LEFT JOIN information_schema.tables t ON t.table_schema=s.schema_name GROUP BY schema_name ORDER BY schema_name";

pub(crate) const USERS_SQL: &str = "SELECT user, host FROM mysql.user ORDER BY user, host";

pub(crate) const CONNECTIONS_SQL: &str = "SHOW STATUS LIKE 'Threads_connected'";

/// 诊断用状态变量。全部是数值计数器；`SHOW GLOBAL STATUS WHERE` 在
/// MySQL 5.7+ / 8.x 与 MariaDB 10.x 上都可用，不需要拼用户输入。
pub(crate) const DIAGNOSTICS_STATUS_SQL: &str = "SHOW GLOBAL STATUS WHERE Variable_name IN ('Uptime','Threads_connected','Threads_running','Slow_queries','Questions','Aborted_connects','Innodb_buffer_pool_read_requests','Innodb_buffer_pool_reads')";

pub(crate) const MAX_CONNECTIONS_SQL: &str =
    "SHOW GLOBAL VARIABLES WHERE Variable_name='max_connections'";

/// 只读进程快照；没有 LIMIT 语法，条数在解析后按调用方的 limit 截断。
pub(crate) const PROCESSLIST_SQL: &str = "SHOW FULL PROCESSLIST";

/// 构造一次 `mysql` 调用。第二个返回值是凭证临时文件 guard，
/// 调用方必须让它活到命令结束（见 `Client::query`）。
pub(crate) fn command(
    endpoint: &Endpoint,
    creds: &Credentials,
    sql: &str,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let mut spec = CmdSpec::new("mysql");
    let guard = match &creds.password {
        Some(password) => {
            let file = TempCred::create_mysql(&creds.user, password)?;
            // MySQL 要求 --defaults-extra-file 出现在其它参数之前。
            spec = spec.arg(format!(
                "--defaults-extra-file={}",
                file.path().to_string_lossy()
            ));
            Some(file)
        }
        None => None,
    };

    spec = spec.arg("--batch").arg("--skip-column-names");

    match &endpoint.socket {
        Some(socket) => {
            spec = spec
                .arg("--socket")
                .arg(socket.to_string_lossy().to_string());
        }
        None => {
            spec = spec
                .arg("-h")
                .arg(&endpoint.host)
                .arg("-P")
                .arg(endpoint.port.to_string());
        }
    }

    // socket 认证是「以哪个数据库用户登录」，与操作系统用户无关，所以 -u 始终显式给出。
    spec = spec.arg("-u").arg(&creds.user).arg("-e").arg(sql);
    Ok((spec, guard))
}

/// 凭证临时文件参数必须排在其它参数之前（MySQL 的 option file 语义）。
fn with_credentials(
    mut spec: CmdSpec,
    creds: &Credentials,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    match &creds.password {
        Some(password) => {
            let file = TempCred::create_mysql(&creds.user, password)?;
            spec = spec.arg(format!(
                "--defaults-extra-file={}",
                file.path().to_string_lossy()
            ));
            Ok((spec, Some(file)))
        }
        None => Ok((spec, None)),
    }
}

fn with_endpoint(spec: CmdSpec, endpoint: &Endpoint) -> CmdSpec {
    match &endpoint.socket {
        Some(socket) => spec
            .arg("--socket")
            .arg(socket.to_string_lossy().to_string()),
        None => spec
            .arg("-h")
            .arg(&endpoint.host)
            .arg("-P")
            .arg(endpoint.port.to_string()),
    }
}

/// 写语句走 stdin，**不走 `-e`**：带口令的 `CREATE USER … IDENTIFIED BY '…'`
/// 如果进 argv，同机任何用户 `ps aux` 都看得到。stdin 里也只有一个临时进程
/// 读得到它，语句执行完进程即退出，不落临时文件。
pub(crate) fn write_command(
    endpoint: &Endpoint,
    creds: &Credentials,
    sql: &str,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let (mut spec, guard) = with_credentials(CmdSpec::new("mysql"), creds)?;
    spec = spec.arg("--batch");
    spec = with_endpoint(spec, endpoint);
    spec = spec.arg("-u").arg(&creds.user);
    spec = spec.stdin(sql.as_bytes().to_vec());
    Ok((spec, guard))
}

/// `mysqldump -r <文件>`：`-r` 由客户端自己打开文件写入，不经过内存，
/// 也不经过 shell 重定向（重定向需要 `sh -c`，而本面板没有 shell）。
pub(crate) fn dump_command(
    endpoint: &Endpoint,
    creds: &Credentials,
    db: &DbName,
    dest: &std::path::Path,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let (mut spec, guard) = with_credentials(CmdSpec::new("mysqldump"), creds)?;
    spec = spec
        .arg("--single-transaction")
        .arg("--routines")
        .arg("--triggers")
        .arg("-r")
        .arg(dest.to_string_lossy().to_string())
        .arg("--databases")
        .arg(db.as_str());
    spec = with_endpoint(spec, endpoint);
    spec = spec.arg("-u").arg(&creds.user);
    Ok((spec, guard))
}

/// 恢复：`mysql <db>`，备份文件的内容作为 stdin。没有 `stdin_file`，
/// 调用方已把文件读进内存并限制在 64 MB 以内（见 `Client::restore`）。
pub(crate) fn restore_command(
    endpoint: &Endpoint,
    creds: &Credentials,
    db: &DbName,
    bytes: Vec<u8>,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let (mut spec, guard) = with_credentials(CmdSpec::new("mysql"), creds)?;
    spec = spec.arg("--batch");
    spec = with_endpoint(spec, endpoint);
    spec = spec.arg("-u").arg(&creds.user).arg(db.as_str());
    spec = spec.stdin(bytes);
    Ok((spec, guard))
}

/// `CHARACTER SET` 子句。只接受任务书里的两个值；`utf8mb4_unicode_ci` 是
/// 排序规则而不是字符集，必须写成 `CHARACTER SET utf8mb4 COLLATE …`，
/// 否则 MySQL 会报 Unknown character set。
fn charset_clause(charset: &str) -> Result<&'static str, DbError> {
    match charset.trim() {
        "utf8mb4" => Ok("CHARACTER SET utf8mb4"),
        "utf8mb4_unicode_ci" => Ok("CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"),
        other => Err(DbError::Invalid(format!(
            "charset 只能是 utf8mb4 或 utf8mb4_unicode_ci，收到 `{other}`"
        ))),
    }
}

pub(crate) fn create_database_sql(db: &DbName, charset: &str) -> Result<String, DbError> {
    Ok(format!(
        "CREATE DATABASE {} {}",
        db.as_str(),
        charset_clause(charset)?
    ))
}

pub(crate) fn drop_database_sql(db: &DbName) -> String {
    format!("DROP DATABASE {}", db.as_str())
}

/// 真正带口令的语句。`Secret` 保证单引号/反斜杠/换行不可能出现。
fn create_user_sql(user: &DbUser, host: GrantHost, password: &Secret) -> String {
    format!(
        "CREATE USER '{}'@'{}' IDENTIFIED BY '{}'",
        user.as_str(),
        host.as_str(),
        password.as_str()
    )
}

fn alter_password_sql(user: &DbUser, host: GrantHost, password: &Secret) -> String {
    format!(
        "ALTER USER '{}'@'{}' IDENTIFIED BY '{}'",
        user.as_str(),
        host.as_str(),
        password.as_str()
    )
}

pub(crate) fn create_user_statement(user: &DbUser, host: GrantHost, password: &Secret) -> String {
    create_user_sql(user, host, password)
}

pub(crate) fn alter_password_statement(
    user: &DbUser,
    host: GrantHost,
    password: &Secret,
) -> String {
    alter_password_sql(user, host, password)
}

pub(crate) fn drop_user_sql(user: &DbUser, host: GrantHost) -> String {
    format!("DROP USER '{}'@'{}'", user.as_str(), host.as_str())
}

fn privileges_sql(privs: &[Privilege]) -> Result<String, DbError> {
    if privs.is_empty() {
        return Err(DbError::Invalid("至少要给一项权限".into()));
    }
    Ok(privs
        .iter()
        .map(|p| p.as_sql())
        .collect::<Vec<_>>()
        .join(", "))
}

pub(crate) fn grant_sql(
    user: &DbUser,
    host: GrantHost,
    db: &DbName,
    privs: &[Privilege],
) -> Result<String, DbError> {
    Ok(format!(
        "GRANT {} ON {}.* TO '{}'@'{}'",
        privileges_sql(privs)?,
        db.as_str(),
        user.as_str(),
        host.as_str()
    ))
}

pub(crate) fn revoke_sql(
    user: &DbUser,
    host: GrantHost,
    db: &DbName,
    privs: &[Privilege],
) -> Result<String, DbError> {
    Ok(format!(
        "REVOKE {} ON {}.* FROM '{}'@'{}'",
        privileges_sql(privs)?,
        db.as_str(),
        user.as_str(),
        host.as_str()
    ))
}

/// 预演/报告里给人看的命令行。口令永远不参与：新建用户与改密的计划
/// 固定显示 `<redacted>`。
pub(crate) fn create_user_plan(user: &DbUser, host: GrantHost) -> String {
    format!(
        "CREATE USER '{}'@'{}' IDENTIFIED BY '<redacted>'",
        user.as_str(),
        host.as_str()
    )
}

pub(crate) fn alter_password_plan(user: &DbUser, host: GrantHost) -> String {
    format!(
        "ALTER USER '{}'@'{}' IDENTIFIED BY '<redacted>'",
        user.as_str(),
        host.as_str()
    )
}

/// `mysql --batch` 的 TSV → 库清单。大小列以 MiB 返回，这里换算成字节。
pub(crate) fn parse_databases(stdout: &str, with_sizes: bool) -> (Vec<DbSummary>, usize) {
    let parsed = crate::parse_tsv(stdout, if with_sizes { 2 } else { 1 });
    let mut skipped = parsed.skipped;
    let mut out = Vec::with_capacity(parsed.rows.len());
    for row in parsed.rows {
        let size_bytes = if with_sizes {
            match row[1].as_str() {
                "NULL" => None,
                raw => match raw.parse::<f64>() {
                    Ok(mb) if mb.is_finite() && mb >= 0.0 => {
                        Some((mb * 1024.0 * 1024.0).round() as u64)
                    }
                    _ => {
                        skipped += 1;
                        continue;
                    }
                },
            }
        } else {
            None
        };
        out.push(DbSummary {
            name: row[0].clone(),
            size_bytes,
        });
    }
    (out, skipped)
}

/// `SELECT user, host` → 用户清单。
///
/// 固定语句只取两列，没有 `Super_priv`。这里把 `root` 视为超级用户：
/// 它是 MySQL 系默认的初始管理账号；其余账号的真实权限级别不在只读清单的
/// 承诺范围内（M17-02 的授权操作才是权威）。
pub(crate) fn parse_users(stdout: &str) -> (Vec<DbUserInfo>, usize) {
    let parsed = crate::parse_tsv(stdout, 2);
    let users = parsed
        .rows
        .into_iter()
        .map(|row| DbUserInfo {
            superuser: row[0] == "root",
            name: row[0].clone(),
            host: Some(row[1].clone()),
        })
        .collect();
    (users, parsed.skipped)
}

/// `SHOW STATUS LIKE 'Threads_connected'` → 第二列。
pub(crate) fn parse_connections(stdout: &str) -> Result<u64, DbError> {
    let parsed = crate::parse_tsv(stdout, 2);
    let Some(row) = parsed.rows.first() else {
        return Err(DbError::Parse("连接数输出为空".into()));
    };
    row[1]
        .parse::<u64>()
        .map_err(|_| DbError::Parse(format!("Threads_connected 不是数字：{}", row[1])))
}

/// `SHOW GLOBAL STATUS` 的两列输出 → `Variable_name → Value`。重复键保留第一条。
fn status_map(stdout: &str) -> HashMap<String, String> {
    crate::parse_tsv(stdout, 2)
        .rows
        .into_iter()
        .fold(HashMap::new(), |mut map, row| {
            map.entry(row[0].clone()).or_insert(row[1].clone());
            map
        })
}

fn status_u64(map: &HashMap<String, String>, name: &str) -> Option<u64> {
    map.get(name).and_then(|v| crate::parse_opt_u64(v))
}

/// MySQL 诊断。`Threads_connected` 是核心读数，缺失或非数字即解析失败；
/// 其余变量（版本差异、MariaDB 变量名差异）缺失时返回 `None`。
///
/// 缓存命中率的公式是 `(read_requests - reads) / read_requests`：
/// `Innodb_buffer_pool_reads` 是真正落到磁盘的读，逻辑读减去它即命中数。
/// 分母为 0 或物理读大于逻辑读（异常/重置）时返回 `None`，不伪造比率。
pub(crate) fn parse_diagnostics(
    version: String,
    status_stdout: &str,
    variables_stdout: &str,
) -> Result<DbDiagnostics, DbError> {
    let status = status_map(status_stdout);
    let connections = status_u64(&status, "Threads_connected")
        .ok_or_else(|| DbError::Parse("Threads_connected 缺失或不是数字".into()))?;

    let uptime_secs = status_u64(&status, "Uptime");
    let questions = status_u64(&status, "Questions");
    let read_requests = status_u64(&status, "Innodb_buffer_pool_read_requests");
    let reads = status_u64(&status, "Innodb_buffer_pool_reads");

    let max_connections = crate::parse_tsv(variables_stdout, 2)
        .rows
        .iter()
        .find(|row| row[0] == "max_connections")
        .and_then(|row| crate::parse_opt_u64(&row[1]));

    let qps = match (questions, uptime_secs) {
        (Some(questions), Some(uptime)) if uptime > 0 => Some(questions as f64 / uptime as f64),
        _ => None,
    };
    let cache_hit_ratio = match (read_requests, reads) {
        (Some(total), Some(miss)) if total > 0 && miss <= total => {
            Some((total - miss) as f64 / total as f64)
        }
        _ => None,
    };

    Ok(DbDiagnostics {
        engine: crate::Engine::MySql,
        version,
        uptime_secs,
        connections,
        max_connections,
        active_sessions: status_u64(&status, "Threads_running"),
        slow_queries: status_u64(&status, "Slow_queries"),
        deadlocks: None,
        qps,
        commits: None,
        rollbacks: None,
        cache_hit_ratio,
        counters: DbCounters {
            questions,
            aborted_connects: status_u64(&status, "Aborted_connects"),
            buffer_pool_read_requests: read_requests,
            buffer_pool_reads: reads,
            ..DbCounters::default()
        },
    })
}

/// `mysql --batch` 对字段里的制表、换行、反斜杠做转义；展示前还原。
fn unescape_batch(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// `SHOW FULL PROCESSLIST` → 进程清单。
///
/// 列顺序固定：Id / User / Host / db / Command / Time / State / Info。
/// `db`、`State`、`Info` 的 `NULL` 映射为 `None`；`Info` 先还原文中的
/// 转义，再由 [`crate::clean_query`] 归一控制符并截断到 2000 字符。
pub(crate) fn parse_processes(stdout: &str, limit: u32) -> (Vec<DbProcess>, usize) {
    let limit = limit as usize;
    let mut rows = Vec::new();
    let mut skipped = 0usize;
    for line in stdout.lines() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        if rows.len() >= limit {
            break;
        }
        let Some(cols) = crate::split_process_line(line, 8) else {
            skipped += 1;
            continue;
        };
        let id = cols[0].trim();
        if id.is_empty() {
            skipped += 1;
            continue;
        }
        let query =
            crate::optional_field(&cols[7]).map(|raw| crate::clean_query(&unescape_batch(&raw)));
        rows.push(DbProcess {
            id: id.to_string(),
            user: cols[1].clone(),
            host: crate::optional_field(&cols[2]),
            database: crate::optional_field(&cols[3]),
            command: crate::optional_field(&cols[4]),
            time_secs: crate::parse_opt_u64(&cols[5]),
            state: crate::optional_field(&cols[6]),
            query,
        });
    }
    (rows, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Client, Engine};
    use std::path::PathBuf;
    use std::sync::Arc;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn socket_endpoint() -> Endpoint {
        Endpoint {
            socket: Some(PathBuf::from("/run/mysqld/mysqld.sock")),
            host: "127.0.0.1".into(),
            port: 3306,
        }
    }

    fn creds(password: Option<&str>) -> Credentials {
        Credentials {
            user: "app".into(),
            password: password.map(str::to_string),
        }
    }

    fn make_client(runner: Arc<MockRunner>, endpoint: Endpoint, password: Option<&str>) -> Client {
        Client::new(runner, Engine::MySql, endpoint, creds(password))
    }

    fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let pos = args.iter().position(|a| a == flag)?;
        args.get(pos + 1).map(String::as_str)
    }

    #[tokio::test]
    async fn socket_argv_has_batch_skip_names_and_socket() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "8.0.36\n"));
        make_client(runner.clone(), socket_endpoint(), None)
            .version()
            .await
            .unwrap();
        let spec = &runner.specs()[0];
        assert_eq!(spec.program, "mysql");
        assert!(spec.args.contains(&"--batch".to_string()));
        assert!(spec.args.contains(&"--skip-column-names".to_string()));
        assert_eq!(
            arg_after(&spec.args, "--socket"),
            Some("/run/mysqld/mysqld.sock")
        );
        assert!(!spec.args.contains(&"-h".to_string()));
        assert!(!spec.args.contains(&"-P".to_string()));
        assert_eq!(arg_after(&spec.args, "-u"), Some("app"));
    }

    #[tokio::test]
    async fn tcp_argv_uses_host_and_port() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "8.0.36\n"));
        let endpoint = Endpoint {
            socket: None,
            host: "db.internal".into(),
            port: 3307,
        };
        make_client(runner.clone(), endpoint, None)
            .version()
            .await
            .unwrap();
        let args = &runner.specs()[0].args;
        assert_eq!(arg_after(args, "-h"), Some("db.internal"));
        assert_eq!(arg_after(args, "-P"), Some("3307"));
        assert!(!args.contains(&"--socket".to_string()));
    }

    #[tokio::test]
    async fn password_goes_to_temp_file_not_argv() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "8.0.36\n"));
        let password = "s3cret-value";
        make_client(runner.clone(), socket_endpoint(), Some(password))
            .version()
            .await
            .unwrap();
        let spec = &runner.specs()[0];
        assert!(
            spec.args[0].starts_with("--defaults-extra-file="),
            "凭证参数必须排在最前：{:?}",
            spec.args
        );
        let joined = spec.args.join(" ");
        assert!(!joined.contains(password), "口令不能进 argv：{joined}");
        assert!(!spec.display().contains(password), "display 不能带口令");

        let path = spec.args[0].strip_prefix("--defaults-extra-file=").unwrap();
        assert!(
            !std::path::Path::new(path).exists(),
            "命令结束后凭证文件必须删除"
        );
        assert!(
            !std::path::Path::new(path).parent().unwrap().exists(),
            "命令结束后临时目录必须删除"
        );
    }

    #[tokio::test]
    async fn temp_file_is_removed_even_on_failure() {
        let runner = Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 1045 (28000): Access denied for user 'app'@'localhost'",
            ),
        ));
        let result = make_client(runner.clone(), socket_endpoint(), Some("bad"))
            .version()
            .await;
        assert!(matches!(result, Err(DbError::Auth(_))));
        let spec = &runner.specs()[0];
        let path = spec.args[0].strip_prefix("--defaults-extra-file=").unwrap();
        assert!(
            !std::path::Path::new(path).exists(),
            "失败路径也必须删除凭证文件"
        );
    }

    #[tokio::test]
    async fn version_sql_is_exact_and_result_verbatim() {
        let version = "8.0.36-0ubuntu0.22.04.1";
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", &format!("{version}\n")));
        let got = make_client(runner.clone(), socket_endpoint(), None)
            .version()
            .await
            .unwrap();
        assert_eq!(got, version, "版本字符串原样返回");
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(VERSION_SQL)
        );
    }

    #[tokio::test]
    async fn list_databases_sql_is_exact() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "app\t12\n"));
        let c = make_client(runner.clone(), socket_endpoint(), None);
        c.list_databases(true).await.unwrap();
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(DATABASES_WITH_SIZES_SQL)
        );

        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "app\n"));
        let c = make_client(runner.clone(), socket_endpoint(), None);
        c.list_databases(false).await.unwrap();
        let specs = runner.specs();
        let sql = specs[0].args.last().unwrap();
        assert_eq!(sql, DATABASES_SQL);
        assert!(
            !sql.contains("information_schema"),
            "with_sizes=false 不该碰 information_schema"
        );
    }

    #[tokio::test]
    async fn list_databases_parses_sizes_and_null() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "app\t2\nlogs\tNULL\nmysql\t0\n"));
        let rows = make_client(runner, socket_endpoint(), None)
            .list_databases(true)
            .await
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].name, "app");
        assert_eq!(rows[0].size_bytes, Some(2 * 1024 * 1024));
        assert_eq!(rows[1].size_bytes, None, "字面 NULL 表示大小未知");
        assert_eq!(rows[2].size_bytes, Some(0));
    }

    #[tokio::test]
    async fn list_databases_without_sizes_has_no_size() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "app\nmysql\n"));
        let rows = make_client(runner, socket_endpoint(), None)
            .list_databases(false)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.size_bytes.is_none()));
    }

    #[tokio::test]
    async fn list_users_sql_is_exact_and_parses_host() {
        let runner =
            Arc::new(MockRunner::new().stub_ok("mysql", "app\tlocalhost\nroot\tlocalhost\n"));
        let rows = make_client(runner.clone(), socket_endpoint(), None)
            .list_users()
            .await
            .unwrap();
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(USERS_SQL)
        );
        assert_eq!(
            rows,
            vec![
                DbUserInfo {
                    name: "app".into(),
                    host: Some("localhost".into()),
                    superuser: false,
                },
                DbUserInfo {
                    name: "root".into(),
                    host: Some("localhost".into()),
                    superuser: true,
                },
            ]
        );
    }

    #[tokio::test]
    async fn connections_sql_and_parse() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", "Threads_connected\t7\n"));
        let n = make_client(runner.clone(), socket_endpoint(), None)
            .connections()
            .await
            .unwrap();
        assert_eq!(n, 7);
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(CONNECTIONS_SQL)
        );
    }

    #[tokio::test]
    async fn empty_database_list_is_empty_vec() {
        let runner = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let rows = make_client(runner, socket_endpoint(), None)
            .list_databases(false)
            .await
            .unwrap();
        assert!(rows.is_empty());
    }

    #[test]
    fn parser_skips_wrong_column_rows() {
        let (rows, skipped) = parse_databases("app\t1\nbroken\nlogs\t2\textra\n", true);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "app");
        assert_eq!(skipped, 2);
    }

    #[test]
    fn parser_skips_non_numeric_sizes() {
        let (rows, skipped) = parse_databases("app\tnope\nlogs\t1\n", true);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "logs");
        assert_eq!(skipped, 1);
    }

    #[tokio::test]
    async fn access_denied_is_auth() {
        let runner = Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 1045 (28000): Access denied for user 'app'@'localhost' (using password: YES)",
            ),
        ));
        let err = make_client(runner, socket_endpoint(), None)
            .version()
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Auth(_)), "{err:?}");
    }

    #[tokio::test]
    async fn cant_connect_is_unavailable() {
        let runner = Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 2002 (HY000): Can't connect to local MySQL server through socket '/run/mysqld/mysqld.sock' (2)",
            ),
        ));
        let err = make_client(runner, socket_endpoint(), None)
            .version()
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Unavailable(_)), "{err:?}");
    }

    // ---------------- 运行态诊断 / 进程 ----------------

    fn status_sample() -> &'static str {
        "Uptime\t100\nThreads_connected\t7\nThreads_running\t2\nSlow_queries\t3\nQuestions\t500\nAborted_connects\t1\nInnodb_buffer_pool_read_requests\t1000\nInnodb_buffer_pool_reads\t100\n"
    }

    #[tokio::test]
    async fn diagnostics_uses_fixed_sql_and_parses_all_counters() {
        let runner = Arc::new(MockRunner::new().stub_seq(
            "mysql",
            vec![
                CmdOutput::ok("8.0.36\n"),
                CmdOutput::ok(status_sample()),
                CmdOutput::ok("max_connections\t151\n"),
            ],
        ));
        let d = make_client(runner.clone(), socket_endpoint(), None)
            .diagnostics()
            .await
            .unwrap();

        assert_eq!(d.engine, Engine::MySql);
        assert_eq!(d.version, "8.0.36");
        assert_eq!(d.uptime_secs, Some(100));
        assert_eq!(d.connections, 7);
        assert_eq!(d.max_connections, Some(151));
        assert_eq!(d.active_sessions, Some(2));
        assert_eq!(d.slow_queries, Some(3));
        assert_eq!(d.deadlocks, None);
        assert_eq!(d.qps, Some(5.0));
        assert_eq!(d.commits, None);
        assert_eq!(d.rollbacks, None);
        assert_eq!(d.cache_hit_ratio, Some(0.9));
        assert_eq!(d.counters.questions, Some(500));
        assert_eq!(d.counters.aborted_connects, Some(1));
        assert_eq!(d.counters.buffer_pool_read_requests, Some(1000));
        assert_eq!(d.counters.buffer_pool_reads, Some(100));

        let specs = runner.specs();
        assert_eq!(specs.len(), 3, "版本 / 状态 / 变量各一次");
        assert_eq!(specs[0].args.last().map(String::as_str), Some(VERSION_SQL));
        assert_eq!(
            specs[1].args.last().map(String::as_str),
            Some(DIAGNOSTICS_STATUS_SQL)
        );
        assert_eq!(
            specs[2].args.last().map(String::as_str),
            Some(MAX_CONNECTIONS_SQL)
        );
    }

    #[test]
    fn diagnostics_missing_optionals_are_none_and_core_is_required() {
        let d = parse_diagnostics(
            "8.0.36".into(),
            "Threads_connected\t7\nUptime\tabc\nInnodb_buffer_pool_read_requests\t0\nInnodb_buffer_pool_reads\t0\n",
            "",
        )
        .unwrap();
        assert_eq!(d.connections, 7);
        assert_eq!(d.uptime_secs, None, "非数字的可选值按未知处理");
        assert_eq!(d.max_connections, None);
        assert_eq!(d.qps, None);
        assert_eq!(d.cache_hit_ratio, None, "分母 0 不能算成 0% 命中");

        let err = parse_diagnostics("8.0.36".into(), "Uptime\t1\n", "").unwrap_err();
        assert!(matches!(err, DbError::Parse(_)), "{err:?}");
    }

    #[test]
    fn diagnostics_uptime_zero_has_no_qps_and_high_miss_has_no_ratio() {
        let d = parse_diagnostics(
            "8.0.36".into(),
            "Uptime\t0\nThreads_connected\t1\nQuestions\t10\nInnodb_buffer_pool_read_requests\t10\nInnodb_buffer_pool_reads\t20\n",
            "max_connections\t151\n",
        )
        .unwrap();
        assert_eq!(d.qps, None, "Uptime 为 0 时不能除零");
        assert_eq!(
            d.cache_hit_ratio, None,
            "物理读多于逻辑读是异常，不伪造比率"
        );
    }

    #[tokio::test]
    async fn diagnostics_failure_is_classified_via_version_query() {
        let runner = Arc::new(MockRunner::new().stub(
            "mysql",
            CmdOutput::fail(
                1,
                "ERROR 1045 (28000): Access denied for user 'app'@'localhost' (using password: YES)",
            ),
        ));
        let err = make_client(runner, socket_endpoint(), None)
            .diagnostics()
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Auth(_)), "{err:?}");
    }

    #[test]
    fn processlist_parses_nulls_escapes_and_columns() {
        let out = "1\troot\tlocalhost:1234\tapp\tQuery\t5\tSending data\tSELECT 1\n\
                   2\teve\t10.0.0.2:555\tNULL\tSleep\t12\t\tNULL\n\
                   3\tapp\t10.0.0.3:4\tshop\tQuery\t1\t\tSELECT\\t1\\nFROM t\n";
        let (rows, skipped) = parse_processes(out, 10);
        assert_eq!(skipped, 0);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].id, "1");
        assert_eq!(rows[0].user, "root");
        assert_eq!(rows[0].host.as_deref(), Some("localhost:1234"));
        assert_eq!(rows[0].database.as_deref(), Some("app"));
        assert_eq!(rows[0].command.as_deref(), Some("Query"));
        assert_eq!(rows[0].time_secs, Some(5));
        assert_eq!(rows[0].state.as_deref(), Some("Sending data"));
        assert_eq!(rows[0].query.as_deref(), Some("SELECT 1"));

        assert_eq!(rows[1].database, None, "字面 NULL 是未知");
        assert_eq!(rows[1].state, None);
        assert_eq!(rows[1].query, None);
        assert_eq!(
            rows[2].query.as_deref(),
            Some("SELECT 1 FROM t"),
            "转义后的换行/制表归一成空格"
        );
    }

    #[test]
    fn processlist_truncates_query_to_2000_chars() {
        let long = "x".repeat(2500);
        let out = format!("9\tu\th\td\tQuery\t1\t\t{long}\n");
        let (rows, _) = parse_processes(&out, 10);
        let query = rows[0].query.as_deref().unwrap();
        assert_eq!(query.chars().count(), crate::MAX_PROCESS_QUERY_CHARS);
    }

    #[test]
    fn processlist_applies_limit_and_skips_bad_rows() {
        let out = "1\ta\th\td\tQuery\t1\t\tq1\nbroken\n2\tb\th\td\tQuery\t1\t\tq2\n";
        let (rows, skipped) = parse_processes(out, 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "1");
        assert_eq!(skipped, 0, "达到 limit 后不再继续解析，坏行也不会被计数");
    }

    #[tokio::test]
    async fn processes_clamps_limit_and_uses_processlist_sql() {
        let runner = Arc::new(MockRunner::new().stub_ok(
            "mysql",
            "1\ta\th\td\tQuery\t1\t\tq1\n2\tb\th\td\tQuery\t1\t\tq2\n",
        ));
        let c = make_client(runner.clone(), socket_endpoint(), None);

        let rows = c.processes(0).await.unwrap();
        assert_eq!(rows.len(), 1, "0 夹到 1");
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(PROCESSLIST_SQL)
        );

        let rows = c.processes(9999).await.unwrap();
        assert_eq!(rows.len(), 2, "只看得到两行；上限 200 不是错误");
    }
}
