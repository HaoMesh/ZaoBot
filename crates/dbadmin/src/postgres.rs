//! PostgreSQL 的只读清单与写操作。
//!
//! 固定语句 + `psql -At -F '\t'`。连接参数分开传（`-h -p -U -d`），不用 URL：
//! URL 会把口令带进 argv。口令走 `PGPASSFILE`（环境变量的值是临时文件路径，
//! 不是口令本身）。本地默认用 `run_as = postgres` + peer 认证，没有凭证文件。
//!
//! 写操作（M17-03）的语句只经 **stdin** 送进
//! `psql -X -q -At -v ON_ERROR_STOP=1`：带口令的 `CREATE ROLE … PASSWORD`
//! 不进 argv；`ON_ERROR_STOP` 让第一个错误就退出，否则 psql 会执行完余下
//! 语句并可能返回 0。

use crate::creds::TempCred;
use crate::error::DbError;
use crate::types::{
    Credentials, DbCounters, DbDiagnostics, DbName, DbProcess, DbSummary, DbUser, DbUserInfo,
    Endpoint, Privilege, Secret,
};
use std::path::Path;
use std::time::SystemTime;
use zaobot_tools::CmdSpec;

pub(crate) const VERSION_SQL: &str = "SHOW server_version";

pub(crate) const DATABASES_SQL: &str =
    "SELECT datname FROM pg_database WHERE datistemplate = false ORDER BY datname";

pub(crate) const DATABASES_WITH_SIZES_SQL: &str = "SELECT datname, pg_database_size(datname) FROM pg_database WHERE datistemplate = false ORDER BY datname";

pub(crate) const USERS_SQL: &str = "SELECT rolname, rolsuper::text FROM pg_roles ORDER BY rolname";

pub(crate) const CONNECTIONS_SQL: &str = "SELECT count(*) FROM pg_stat_activity";

/// 诊断一次性取回：运行时长、连接上限、连接数、活跃会话数，以及
/// `pg_stat_database` 的事务/缓存聚合。顺序与 [`parse_diagnostics`] 一致。
pub(crate) const DIAGNOSTICS_SQL: &str = "SELECT EXTRACT(EPOCH FROM (now() - pg_postmaster_start_time()))::bigint::text, current_setting('max_connections'), (SELECT count(*) FROM pg_stat_activity)::text, (SELECT count(*) FROM pg_stat_activity WHERE state = 'active')::text, COALESCE(SUM(xact_commit), 0)::text, COALESCE(SUM(xact_rollback), 0)::text, COALESCE(SUM(deadlocks), 0)::text, COALESCE(SUM(blks_hit), 0)::text, COALESCE(SUM(blks_read), 0)::text FROM pg_stat_database";

/// 进程清单。`query` 里的换行/回车/制表必须先经 `regexp_replace` 归一成
/// 空格，否则 `psql -At -F '\t'` 的一条记录会被拆成多行、列数对不上。
/// `limit` 已由调用方夹到 1..=200，是整数而不是用户字符串。
pub(crate) fn processes_sql(limit: u32) -> String {
    format!(
        "SELECT pid::text, COALESCE(usename, ''), COALESCE(host(client_addr), ''), COALESCE(datname, ''), COALESCE(state, ''), COALESCE(wait_event_type, ''), COALESCE(GREATEST(EXTRACT(EPOCH FROM (now() - query_start)), 0)::bigint, 0)::text, COALESCE(left(regexp_replace(query, E'[\\n\\r\\t]+', ' ', 'g'), 2000), '') FROM pg_stat_activity WHERE pid <> pg_backend_pid() ORDER BY (state = 'active') DESC, query_start DESC NULLS LAST LIMIT {limit}"
    )
}

/// `PGPASSFILE` 的首字段：Unix socket 连接匹配的是**目录名**，TCP 用主机名。
fn host_for_pgpass(endpoint: &Endpoint) -> String {
    match &endpoint.socket {
        Some(socket) => socket.to_string_lossy().to_string(),
        None => endpoint.host.clone(),
    }
}

/// 有口令时建 `PGPASSFILE` 并把**路径**放进环境变量；免密（peer）时不带。
/// 返回的 guard 必须活到命令结束。
fn with_credentials(
    mut spec: CmdSpec,
    endpoint: &Endpoint,
    creds: &Credentials,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let host = host_for_pgpass(endpoint);
    let guard = match &creds.password {
        Some(password) => {
            let file = TempCred::create_pg(&host, endpoint.port, &creds.user, password)?;
            spec = spec.env("PGPASSFILE", file.path().to_string_lossy().to_string());
            Some(file)
        }
        None => None,
    };
    Ok((spec, guard))
}

/// `-h -p -U`。socket 目录作为 `-h` 传给 libpq。
fn with_endpoint(spec: CmdSpec, endpoint: &Endpoint, creds: &Credentials) -> CmdSpec {
    spec.arg("-h")
        .arg(host_for_pgpass(endpoint))
        .arg("-p")
        .arg(endpoint.port.to_string())
        .arg("-U")
        .arg(&creds.user)
}

/// 构造一次 `psql` 只读调用。第二个返回值是 PGPASSFILE 的 guard，
/// 调用方必须让它活到命令结束。
///
/// `endpoint.socket` 是 socket **目录**，作为 `-h` 传给 libpq；`PGPASSFILE`
/// 的首字段也用同一个值，因为 libpq 对 Unix socket 连接匹配的是目录名。
pub(crate) fn command(
    endpoint: &Endpoint,
    creds: &Credentials,
    sql: &str,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let spec = CmdSpec::new("psql").arg("-At").arg("-F").arg("\t");
    let (spec, guard) = with_credentials(spec, endpoint, creds)?;
    let spec = with_endpoint(spec, endpoint, creds)
        .arg("-d")
        .arg("postgres")
        .arg("-c")
        .arg(sql);
    Ok((spec, guard))
}

/// 写语句走 stdin，**不走 `-c`**：带口令的 `CREATE ROLE … PASSWORD '…'`
/// 如果进 argv，同机任何用户 `ps aux` 都看得到。
///
/// `-X` 不读 psqlrc（用户主目录的配置不能改变行为）；`-q` 静默非错误提示；
/// `-At` 与只读查询一致；`-v ON_ERROR_STOP=1` 让第一条失败语句就中止。
pub(crate) fn write_command(
    endpoint: &Endpoint,
    creds: &Credentials,
    sql: &str,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let spec = CmdSpec::new("psql")
        .arg("-X")
        .arg("-q")
        .arg("-At")
        .arg("-v")
        .arg("ON_ERROR_STOP=1");
    let (spec, guard) = with_credentials(spec, endpoint, creds)?;
    let spec = with_endpoint(spec, endpoint, creds)
        .arg("-d")
        .arg("postgres")
        .stdin(sql.as_bytes().to_vec());
    Ok((spec, guard))
}

/// `pg_dump -Fc -d <db> -f <文件>`：自定义格式（`-Fc`），由客户端直接写盘，
/// 不把库读进内存。
pub(crate) fn dump_command(
    endpoint: &Endpoint,
    creds: &Credentials,
    db: &DbName,
    dest: &Path,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let spec = CmdSpec::new("pg_dump")
        .arg("-Fc")
        .arg("-d")
        .arg(db.as_str())
        .arg("-f")
        .arg(dest.to_string_lossy().to_string());
    let (spec, guard) = with_credentials(spec, endpoint, creds)?;
    Ok((with_endpoint(spec, endpoint, creds), guard))
}

/// `pg_restore -d <db> <文件>`。默认**不加** `--clean`：恢复到空库/新库是
/// 常见场景，`--clean` 会先删对象，对已有库是破坏性的。只有 `clean: true`
/// 才带 `--clean --if-exists`。
pub(crate) fn restore_command(
    endpoint: &Endpoint,
    creds: &Credentials,
    db: &DbName,
    src: &Path,
    clean: bool,
) -> Result<(CmdSpec, Option<TempCred>), DbError> {
    let mut spec = CmdSpec::new("pg_restore");
    if clean {
        spec = spec.arg("--clean").arg("--if-exists");
    }
    let spec = spec
        .arg("-d")
        .arg(db.as_str())
        .arg(src.to_string_lossy().to_string());
    let (spec, guard) = with_credentials(spec, endpoint, creds)?;
    Ok((with_endpoint(spec, endpoint, creds), guard))
}

/// 导出前记录目标文件的状态，失败后据此判断它是不是被 pg_dump 动过。
pub(crate) fn dump_target_state(dest: &Path) -> Option<(u64, Option<SystemTime>)> {
    std::fs::metadata(dest)
        .ok()
        .map(|m| (m.len(), m.modified().ok()))
}

/// 清理中断的 `pg_dump` 留下的半截文件。
///
/// `pg_dump -f` 直接写目标文件：进程被杀、磁盘写满或超时会留下半截的
/// 自定义格式归档（`pg_restore` 打开时会报 "unexpected end of file"）。
/// 处理原则：
///
/// - 目标是本次新建的 → 删掉；
/// - 目标原本存在且大小/修改时间变了 → pg_dump 已经截断或写过它，内容
///   不再可信 → 删掉；
/// - 目标原本存在且完全没变 → 连接失败等场景 pg_dump 还没打开输出文件，
///   不能误删已有备份 → 保留。
pub(crate) fn remove_partial_dump(dest: &Path, before: Option<(u64, Option<SystemTime>)>) {
    let after = dump_target_state(dest);
    let touched = match (before, after) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(before), Some(after)) => before != after,
    };
    if touched {
        let _ = std::fs::remove_file(dest);
    }
}

/// `CREATE DATABASE <db>`。PostgreSQL 没有字符集概念，`charset` 参数由
/// 调用方忽略（不在语句里出现）。
pub(crate) fn create_database_sql(db: &DbName) -> String {
    format!("CREATE DATABASE {}", db.as_str())
}

pub(crate) fn drop_database_sql(db: &DbName) -> String {
    format!("DROP DATABASE {}", db.as_str())
}

/// 真正带口令的语句。`Secret` 保证单引号/反斜杠/换行不可能出现。
pub(crate) fn create_user_sql(user: &DbUser, password: &Secret) -> String {
    format!(
        "CREATE ROLE {} LOGIN PASSWORD '{}'",
        user.as_str(),
        password.as_str()
    )
}

pub(crate) fn alter_password_sql(user: &DbUser, password: &Secret) -> String {
    format!(
        "ALTER ROLE {} PASSWORD '{}'",
        user.as_str(),
        password.as_str()
    )
}

/// PostgreSQL 没有 user@host，`DROP ROLE` 只认角色名。
pub(crate) fn drop_user_sql(user: &DbUser) -> String {
    format!("DROP ROLE {}", user.as_str())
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

/// `GRANT <PRIVS> ON DATABASE <db> TO <u>`。`ALL` 由 `Privilege` 映射成
/// `ALL PRIVILEGES`；`ON DATABASE` 只覆盖「连接到该库」级别的权限，
/// 表级授权不在 v1.0（ADR-018 拒绝清单）。
pub(crate) fn grant_sql(
    user: &DbUser,
    db: &DbName,
    privs: &[Privilege],
) -> Result<String, DbError> {
    Ok(format!(
        "GRANT {} ON DATABASE {} TO {}",
        privileges_sql(privs)?,
        db.as_str(),
        user.as_str()
    ))
}

pub(crate) fn revoke_sql(
    user: &DbUser,
    db: &DbName,
    privs: &[Privilege],
) -> Result<String, DbError> {
    Ok(format!(
        "REVOKE {} ON DATABASE {} FROM {}",
        privileges_sql(privs)?,
        db.as_str(),
        user.as_str()
    ))
}

/// 预演/报告里给人看的语句。口令永远不参与：新建角色与改密固定显示
/// `<redacted>`，与 MySQL 分支一致。
pub(crate) fn create_user_plan(user: &DbUser) -> String {
    format!("CREATE ROLE {} LOGIN PASSWORD '<redacted>'", user.as_str())
}

pub(crate) fn alter_password_plan(user: &DbUser) -> String {
    format!("ALTER ROLE {} PASSWORD '<redacted>'", user.as_str())
}

/// `psql -At` 的 TSV → 库清单。`pg_database_size` 本身就是字节。
pub(crate) fn parse_databases(stdout: &str, with_sizes: bool) -> (Vec<DbSummary>, usize) {
    let parsed = crate::parse_tsv(stdout, if with_sizes { 2 } else { 1 });
    let mut skipped = parsed.skipped;
    let mut out = Vec::with_capacity(parsed.rows.len());
    for row in parsed.rows {
        let size_bytes = if with_sizes {
            match row[1].as_str() {
                "NULL" => None,
                raw => match raw.parse::<u64>() {
                    Ok(bytes) => Some(bytes),
                    Err(_) => {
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

/// `SELECT rolname, rolsuper::text` → 用户清单。布尔文本是 `t` / `f`。
pub(crate) fn parse_users(stdout: &str) -> (Vec<DbUserInfo>, usize) {
    let parsed = crate::parse_tsv(stdout, 2);
    let mut skipped = parsed.skipped;
    let mut out = Vec::with_capacity(parsed.rows.len());
    for row in parsed.rows {
        let superuser = match row[1].as_str() {
            "t" | "true" => true,
            "f" | "false" => false,
            _ => {
                skipped += 1;
                continue;
            }
        };
        out.push(DbUserInfo {
            name: row[0].clone(),
            host: None,
            superuser,
        });
    }
    (out, skipped)
}

/// `SELECT count(*) FROM pg_stat_activity` → 第一列。
pub(crate) fn parse_connections(stdout: &str) -> Result<u64, DbError> {
    let parsed = crate::parse_tsv(stdout, 1);
    let Some(row) = parsed.rows.first() else {
        return Err(DbError::Parse("连接数输出为空".into()));
    };
    row[0]
        .parse::<u64>()
        .map_err(|_| DbError::Parse(format!("连接数不是数字：{}", row[0])))
}

/// PostgreSQL 诊断。连接数是核心读数，缺失或非数字即解析失败；其余
/// 聚合值缺失（例如权限不足导致 `pg_stat_database` 部分列为空）返回 `None`。
///
/// 缓存命中率 = `blks_hit / (blks_hit + blks_read)`；分母为 0 时 `None`。
pub(crate) fn parse_diagnostics(version: String, stdout: &str) -> Result<DbDiagnostics, DbError> {
    let parsed = crate::parse_tsv(stdout, 9);
    let row = parsed
        .rows
        .first()
        .ok_or_else(|| DbError::Parse("诊断输出为空".into()))?;

    let connections = crate::parse_opt_u64(&row[2])
        .ok_or_else(|| DbError::Parse(format!("连接数不是数字：{}", row[2])))?;
    let uptime_secs = crate::parse_opt_u64(&row[0]);
    let max_connections = crate::parse_opt_u64(&row[1]);
    let active_sessions = crate::parse_opt_u64(&row[3]);
    let commits = crate::parse_opt_u64(&row[4]);
    let rollbacks = crate::parse_opt_u64(&row[5]);
    let deadlocks = crate::parse_opt_u64(&row[6]);
    let blks_hit = crate::parse_opt_u64(&row[7]);
    let blks_read = crate::parse_opt_u64(&row[8]);

    let cache_hit_ratio = match (blks_hit, blks_read) {
        (Some(hit), Some(read)) if hit.saturating_add(read) > 0 => {
            Some(hit as f64 / (hit + read) as f64)
        }
        _ => None,
    };

    Ok(DbDiagnostics {
        engine: crate::Engine::Postgres,
        version,
        uptime_secs,
        connections,
        max_connections,
        active_sessions,
        slow_queries: None,
        deadlocks,
        qps: None,
        commits,
        rollbacks,
        cache_hit_ratio,
        counters: DbCounters {
            xact_commit: commits,
            xact_rollback: rollbacks,
            blks_hit,
            blks_read,
            ..DbCounters::default()
        },
    })
}

/// `pg_stat_activity` → 进程清单。列顺序与 [`processes_sql`] 一致：
/// pid / usename / client_addr / datname / state / wait_event_type /
/// 持续秒数 / query。`query` 已在 SQL 里归一成单行，这里仍再走一次
/// [`crate::clean_query`] 作为纵深防御。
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
        rows.push(DbProcess {
            id: id.to_string(),
            user: cols[1].clone(),
            host: crate::optional_field(&cols[2]),
            database: crate::optional_field(&cols[3]),
            command: crate::optional_field(&cols[4]),
            state: crate::optional_field(&cols[5]),
            time_secs: crate::parse_opt_u64(&cols[6]),
            query: crate::optional_field(&cols[7]).map(|raw| crate::clean_query(&raw)),
        });
    }
    (rows, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::GrantHost;
    use crate::{Client, Engine};
    use std::path::PathBuf;
    use std::sync::Arc;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    fn tcp_endpoint() -> Endpoint {
        Endpoint {
            socket: None,
            host: "db.internal".into(),
            port: 5432,
        }
    }

    fn client(runner: Arc<MockRunner>, endpoint: Endpoint, password: Option<&str>) -> Client {
        Client::new(
            runner,
            Engine::Postgres,
            endpoint,
            Credentials {
                user: "app".into(),
                password: password.map(str::to_string),
            },
        )
    }

    fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
        let pos = args.iter().position(|a| a == flag)?;
        args.get(pos + 1).map(String::as_str)
    }

    fn pgpass_path(spec: &CmdSpec) -> &str {
        spec.env
            .iter()
            .find(|(k, _)| k == "PGPASSFILE")
            .map(|(_, v)| v.as_str())
            .expect("缺少 PGPASSFILE")
    }

    #[tokio::test]
    async fn argv_has_at_and_tab_separator() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "16.4\n"));
        client(runner.clone(), tcp_endpoint(), None)
            .version()
            .await
            .unwrap();
        let spec = &runner.specs()[0];
        assert_eq!(spec.program, "psql");
        assert_eq!(spec.args[0], "-At");
        assert_eq!(arg_after(&spec.args, "-F"), Some("\t"));
        assert_eq!(arg_after(&spec.args, "-h"), Some("db.internal"));
        assert_eq!(arg_after(&spec.args, "-p"), Some("5432"));
        assert_eq!(arg_after(&spec.args, "-U"), Some("app"));
        assert_eq!(arg_after(&spec.args, "-d"), Some("postgres"));
    }

    #[tokio::test]
    async fn password_is_in_pgpassfile_not_argv() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "16.4\n"));
        let password = "s3cret-value";
        client(runner.clone(), tcp_endpoint(), Some(password))
            .version()
            .await
            .unwrap();
        let spec = &runner.specs()[0];
        let path = pgpass_path(spec);
        assert!(
            !path.contains(password),
            "PGPASSFILE 的值是路径，不是口令：{path}"
        );
        assert!(
            !spec.args.join(" ").contains(password),
            "口令不能进 argv：{:?}",
            spec.args
        );
        assert!(
            !spec.env.iter().any(|(_, v)| v.contains(password)),
            "口令不能进任何环境变量的值"
        );
        assert!(!spec.display().contains(password));

        assert!(!std::path::Path::new(path).exists(), "命令结束后必须删除");
        assert!(
            !std::path::Path::new(path).parent().unwrap().exists(),
            "临时目录也必须删除"
        );
    }

    #[tokio::test]
    async fn temp_pgpass_is_0600_and_cleaned_on_failure() {
        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(
                2,
                "psql: error: connection to server failed: FATAL:  password authentication failed for user \"app\"",
            ),
        ));
        let result = client(runner.clone(), tcp_endpoint(), Some("bad"))
            .version()
            .await;
        assert!(matches!(result, Err(DbError::Auth(_))));
        let spec = &runner.specs()[0];
        let path = pgpass_path(spec);
        assert!(!std::path::Path::new(path).exists(), "失败路径也要删除");
    }

    /// 有口令时不再切换系统用户：PGPASSFILE 属主是面板进程，切到
    /// postgres 后反而读不到文件。
    #[tokio::test]
    async fn password_connection_stays_as_zaobot_user() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "16.4\n"));
        client(runner.clone(), tcp_endpoint(), Some("s3cret"))
            .with_run_as("postgres")
            .version()
            .await
            .unwrap();
        let spec = &runner.specs()[0];
        assert_eq!(spec.run_as, None);
        assert!(!pgpass_path(spec).is_empty());
    }

    #[tokio::test]
    async fn local_default_uses_peer_auth_as_postgres() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "16.4\n"));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        assert_eq!(c.credentials().user, "postgres");
        assert_eq!(c.credentials().password, None);
        assert_eq!(c.run_as(), Some("postgres"));
        c.version().await.unwrap();

        let spec = &runner.specs()[0];
        assert_eq!(spec.run_as.as_deref(), Some("postgres"));
        assert!(spec.env.is_empty(), "peer 认证不该有 PGPASSFILE");
    }

    #[test]
    fn local_default_uses_a_socket_directory() {
        let c = Client::local_default(Arc::new(MockRunner::new()), Engine::Postgres);
        assert!(
            c.endpoint().socket.is_some(),
            "本地默认必须走 unix socket，而不是 127.0.0.1 的 TCP"
        );
    }

    #[tokio::test]
    async fn socket_endpoint_is_passed_as_minus_h() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "16.4\n"));
        let endpoint = Endpoint {
            socket: Some(PathBuf::from("/var/run/postgresql")),
            host: "127.0.0.1".into(),
            port: 5432,
        };
        client(runner.clone(), endpoint, None)
            .version()
            .await
            .unwrap();
        assert_eq!(
            arg_after(&runner.specs()[0].args, "-h"),
            Some("/var/run/postgresql")
        );
    }

    #[tokio::test]
    async fn version_sql_is_exact_and_result_verbatim() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "16.4\n"));
        let got = client(runner.clone(), tcp_endpoint(), None)
            .version()
            .await
            .unwrap();
        assert_eq!(got, "16.4");
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(VERSION_SQL)
        );
    }

    #[tokio::test]
    async fn list_databases_sqls_are_exact() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "app\n"));
        client(runner.clone(), tcp_endpoint(), None)
            .list_databases(false)
            .await
            .unwrap();
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(DATABASES_SQL)
        );

        let runner = Arc::new(MockRunner::new().stub_ok("psql", "app\t1024\n"));
        client(runner.clone(), tcp_endpoint(), None)
            .list_databases(true)
            .await
            .unwrap();
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(DATABASES_WITH_SIZES_SQL)
        );
    }

    #[tokio::test]
    async fn databases_parse_size_bytes() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "app\t2048\nlogs\tNULL\n"));
        let rows = client(runner, tcp_endpoint(), None)
            .list_databases(true)
            .await
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].size_bytes, Some(2048));
        assert_eq!(rows[1].size_bytes, None);
    }

    #[tokio::test]
    async fn list_users_parses_rolsuper() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "app\tf\npostgres\tt\n"));
        let rows = client(runner.clone(), tcp_endpoint(), None)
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
                    host: None,
                    superuser: false,
                },
                DbUserInfo {
                    name: "postgres".into(),
                    host: None,
                    superuser: true,
                },
            ]
        );
    }

    #[tokio::test]
    async fn connections_sql_and_parse() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", "3\n"));
        let n = client(runner.clone(), tcp_endpoint(), None)
            .connections()
            .await
            .unwrap();
        assert_eq!(n, 3);
        assert_eq!(
            runner.specs()[0].args.last().map(String::as_str),
            Some(CONNECTIONS_SQL)
        );
    }

    #[tokio::test]
    async fn auth_failure_is_auth() {
        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(
                2,
                "psql: error: connection to server failed: FATAL:  password authentication failed for user \"app\"",
            ),
        ));
        let err = client(runner, tcp_endpoint(), None)
            .version()
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Auth(_)), "{err:?}");
    }

    #[tokio::test]
    async fn could_not_connect_is_unavailable() {
        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(
                2,
                "psql: error: could not connect to server: Connection refused",
            ),
        ));
        let err = client(runner, tcp_endpoint(), None)
            .version()
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Unavailable(_)), "{err:?}");
    }

    // ---------------- M17-03：写操作 ----------------

    fn tmp(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("zaobot-pgadmin-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn stdin_text(spec: &CmdSpec) -> String {
        String::from_utf8(spec.stdin.clone().unwrap_or_default()).unwrap()
    }

    fn has_on_error_stop(spec: &CmdSpec) -> bool {
        spec.args
            .windows(2)
            .any(|w| w[0] == "-v" && w[1] == "ON_ERROR_STOP=1")
    }

    #[tokio::test]
    async fn write_psql_argv_has_x_q_at_and_on_error_stop() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        c.create_database(&DbName::parse("app").unwrap(), "utf8mb4")
            .await
            .unwrap();

        let spec = &runner.specs()[0];
        assert_eq!(spec.program, "psql");
        for flag in ["-X", "-q", "-At"] {
            assert!(
                spec.args.iter().any(|a| a == flag),
                "缺少 {flag}：{:?}",
                spec.args
            );
        }
        assert!(
            has_on_error_stop(spec),
            "缺少 ON_ERROR_STOP：{:?}",
            spec.args
        );
        assert!(
            !spec.args.iter().any(|a| a == "-c"),
            "写语句不能走 -c：{:?}",
            spec.args
        );
        assert_eq!(stdin_text(spec), "CREATE DATABASE app");
        assert_eq!(arg_after(&spec.args, "-d"), Some("postgres"));
    }

    /// PostgreSQL 没有字符集概念、也没有 user@host：两个参数都不进语句。
    #[tokio::test]
    async fn statement_forms_are_exact_and_charset_and_host_are_ignored() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        let db = DbName::parse("shop").unwrap();
        let user = DbUser::parse("app").unwrap();
        let secret = Secret::parse("Sup3r-Secret!").unwrap();

        // charset 是 MySQL 的参数；PostgreSQL 连校验都不做。
        c.create_database(&db, "latin1; DROP").await.unwrap();
        assert_eq!(stdin_text(&runner.specs()[0]), "CREATE DATABASE shop");

        c.create_user(&user, GrantHost::Any, &secret).await.unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[1]),
            "CREATE ROLE app LOGIN PASSWORD 'Sup3r-Secret!'"
        );
        assert!(
            !stdin_text(&runner.specs()[1]).contains('@'),
            "PostgreSQL 没有 user@host"
        );

        c.set_password(&user, GrantHost::Loopback, &secret)
            .await
            .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[2]),
            "ALTER ROLE app PASSWORD 'Sup3r-Secret!'"
        );

        c.drop_user(&user, GrantHost::Localhost).await.unwrap();
        assert_eq!(stdin_text(&runner.specs()[3]), "DROP ROLE app");

        c.drop_database(&db).await.unwrap();
        assert_eq!(stdin_text(&runner.specs()[4]), "DROP DATABASE shop");
    }

    #[tokio::test]
    async fn role_password_stays_out_of_argv_env_and_display() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        let password = "Sup3r-Secret!";
        let secret = Secret::parse(password).unwrap();

        c.create_user(
            &DbUser::parse("app").unwrap(),
            GrantHost::Localhost,
            &secret,
        )
        .await
        .unwrap();

        let spec = &runner.specs()[0];
        assert!(!spec.args.iter().any(|a| a.contains(password)));
        assert!(!spec.env.iter().any(|(_, v)| v.contains(password)));
        assert!(!spec.display().contains(password));
        assert!(stdin_text(spec).contains(password), "口令只走 stdin");
        // local_default 是免密 peer 认证：run_as=postgres，且没有 PGPASSFILE。
        assert_eq!(spec.run_as.as_deref(), Some("postgres"));
        assert!(spec.env.is_empty(), "peer 认证不该有 PGPASSFILE");
    }

    #[tokio::test]
    async fn grant_revoke_use_on_database_and_join_privileges() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        let user = DbUser::parse("app").unwrap();
        let db = DbName::parse("shop").unwrap();

        c.grant(&user, GrantHost::Any, &db, &[Privilege::All])
            .await
            .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[0]),
            "GRANT ALL PRIVILEGES ON DATABASE shop TO app"
        );

        c.grant(
            &user,
            GrantHost::Any,
            &db,
            &[Privilege::Select, Privilege::Insert],
        )
        .await
        .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[1]),
            "GRANT SELECT, INSERT ON DATABASE shop TO app"
        );

        c.revoke(&user, GrantHost::Any, &db, &[Privilege::Select])
            .await
            .unwrap();
        assert_eq!(
            stdin_text(&runner.specs()[2]),
            "REVOKE SELECT ON DATABASE shop FROM app"
        );

        let err = c.grant(&user, GrantHost::Any, &db, &[]).await.unwrap_err();
        assert!(err.to_string().contains("至少要给一项权限"), "{err}");
        assert_eq!(runner.specs().len(), 3, "空权限列表不该启动 psql");
    }

    /// 会写文件的 `pg_dump` 替身：记录完整 spec，按 `fail` 决定退出码。
    struct PgDumpRunner {
        fail: bool,
        calls: std::sync::Mutex<Vec<CmdSpec>>,
    }

    #[async_trait::async_trait]
    impl CommandRunner for PgDumpRunner {
        async fn run(
            &self,
            _program: &str,
            _args: &[String],
            _timeout: std::time::Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            unreachable!("测试只走 exec")
        }

        async fn exec(&self, spec: CmdSpec) -> zaobot_tools::error::ToolResult<CmdOutput> {
            assert_eq!(spec.program, "pg_dump");
            let pos = spec.args.iter().position(|a| a == "-f").unwrap();
            std::fs::write(&spec.args[pos + 1], b"PGDMP partial archive").unwrap();
            self.calls.lock().unwrap().push(spec);
            Ok(if self.fail {
                CmdOutput::fail(
                    1,
                    "pg_dump: error: could not write to output file: No space left on device",
                )
            } else {
                CmdOutput::ok("")
            })
        }
    }

    #[tokio::test]
    async fn dump_uses_pg_dump_fc_and_returns_the_file_size() {
        let dir = tmp("dump");
        let dest = dir.join("app.dump");
        let runner = Arc::new(PgDumpRunner {
            fail: false,
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let c = Client::local_default(runner.clone(), Engine::Postgres);

        let bytes = c.dump(&DbName::parse("app").unwrap(), &dest).await.unwrap();
        assert_eq!(bytes, std::fs::metadata(&dest).unwrap().len());

        let calls = runner.calls.lock().unwrap();
        let args: Vec<&str> = calls[0].args.iter().map(String::as_str).collect();
        assert_eq!(&args[..4], &["-Fc", "-d", "app", "-f"][..], "{args:?}");
        assert_eq!(args[4], dest.to_string_lossy().as_ref());
        assert_eq!(arg_after(&calls[0].args, "-U"), Some("postgres"));
        assert_eq!(calls[0].run_as.as_deref(), Some("postgres"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn failed_dump_deletes_the_partial_archive() {
        let dir = tmp("dump-fail");
        let dest = dir.join("app.dump");
        let runner = Arc::new(PgDumpRunner {
            fail: true,
            calls: std::sync::Mutex::new(Vec::new()),
        });
        let c = Client::local_default(runner.clone(), Engine::Postgres);

        let err = c
            .dump(&DbName::parse("app").unwrap(), &dest)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                DbError::Failed {
                    program: "pg_dump",
                    code: 1,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(!dest.exists(), "中断的 pg_dump 留下的半截归档必须删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn partial_dump_cleanup_keeps_an_untouched_existing_file() {
        let dir = tmp("dump-keep");
        let dest = dir.join("old.dump");
        std::fs::write(&dest, b"old-but-valid").unwrap();
        let before = dump_target_state(&dest);

        // 连接失败时 pg_dump 还没打开输出文件：已有备份不能误删。
        remove_partial_dump(&dest, before);
        assert!(dest.exists());

        // 文件被截断过（pg_dump 已经开始写）：内容不可信，删掉。
        std::fs::write(&dest, b"trunc").unwrap();
        remove_partial_dump(&dest, before);
        assert!(!dest.exists(), "被 pg_dump 改写过的文件必须清理");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn restore_defaults_without_clean_and_clean_adds_it() {
        let dir = tmp("restore");
        let src = dir.join("app.dump");
        std::fs::write(&src, b"PGDMP").unwrap();
        let runner = Arc::new(MockRunner::new().stub_ok("pg_restore", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        let db = DbName::parse("app").unwrap();

        c.restore(&db, &src, false).await.unwrap();
        let args = &runner.specs()[0].args;
        assert!(!args.contains(&"--clean".to_string()));
        assert!(!args.contains(&"--if-exists".to_string()));
        assert_eq!(arg_after(args, "-d"), Some("app"));
        let src_text = src.to_string_lossy().to_string();
        assert!(
            args.iter().any(|a| a == &src_text),
            "备份文件路径要在 argv 里：{args:?}"
        );

        c.restore(&db, &src, true).await.unwrap();
        let args = &runner.specs()[1].args;
        let clean = args.iter().position(|a| a == "--clean").unwrap();
        assert_eq!(args.get(clean + 1).map(String::as_str), Some("--if-exists"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// PostgreSQL 的恢复直接读文件路径，不把整个备份读进内存，因此不套
    /// MySQL 的 64 MB 上限。
    #[tokio::test]
    async fn restore_does_not_enforce_the_mysql_64_mb_limit() {
        let dir = tmp("restore-big");
        let src = dir.join("big.dump");
        let f = std::fs::File::create(&src).unwrap();
        f.set_len(crate::MAX_RESTORE_BYTES + 1).unwrap();
        drop(f);

        let runner = Arc::new(MockRunner::new().stub_ok("pg_restore", ""));
        let c = Client::local_default(runner.clone(), Engine::Postgres);
        c.restore(&DbName::parse("app").unwrap(), &src, false)
            .await
            .unwrap();

        let spec = &runner.specs()[0];
        assert!(spec.stdin.is_none(), "pg_restore 直接读文件，不经过 stdin");
        let src_text = src.to_string_lossy().to_string();
        assert!(
            spec.args.iter().any(|a| a == &src_text),
            "备份文件路径要在 argv 里：{:?}",
            spec.args
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn password_write_uses_pgpassfile_and_keeps_zaobot_uid() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = Client::new(
            runner.clone(),
            Engine::Postgres,
            tcp_endpoint(),
            Credentials {
                user: "app".into(),
                password: Some("s3cret-value".into()),
            },
        )
        .with_run_as("postgres");

        c.create_database(&DbName::parse("app").unwrap(), "utf8mb4")
            .await
            .unwrap();

        let spec = &runner.specs()[0];
        assert_eq!(spec.run_as, None, "有口令时切换用户会读不到 PGPASSFILE");
        let path = pgpass_path(spec);
        assert!(!std::path::Path::new(path).exists(), "命令结束后必须删除");
        assert!(!spec.args.join(" ").contains("s3cret-value"));
        assert!(!spec.env.iter().any(|(_, v)| v.contains("s3cret-value")));
    }

    #[tokio::test]
    async fn write_failures_are_classified_with_the_first_stderr_line() {
        let user = DbUser::parse("app").unwrap();

        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(3, "ERROR:  role \"ghost\" does not exist\n"),
        ));
        let err = Client::local_default(runner, Engine::Postgres)
            .drop_user(&user, GrantHost::Localhost)
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound(_)), "{err:?}");

        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(
                3,
                "ERROR:  permission denied for database \"shop\"\nLINE 1: GRANT ...",
            ),
        ));
        let err = Client::local_default(runner, Engine::Postgres)
            .grant(
                &user,
                GrantHost::Localhost,
                &DbName::parse("shop").unwrap(),
                &[Privilege::Select],
            )
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Auth(_)), "{err:?}");

        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(
                2,
                "psql: error: could not connect to server: Connection refused",
            ),
        ));
        let err = Client::local_default(runner, Engine::Postgres)
            .drop_database(&DbName::parse("app").unwrap())
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::Unavailable(_)), "{err:?}");

        let runner = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(
                3,
                "\n  ERROR:  database \"app\" does not exist  \nsecond line",
            ),
        ));
        let err = Client::local_default(runner, Engine::Postgres)
            .drop_database(&DbName::parse("app").unwrap())
            .await
            .unwrap_err();
        assert_eq!(
            err,
            DbError::Failed {
                program: "psql",
                code: 3,
                message: "ERROR:  database \"app\" does not exist".into(),
            }
        );
    }

    // ---------------- 运行态诊断 / 进程 ----------------

    #[tokio::test]
    async fn diagnostics_uses_one_fixed_query_and_parses_aggregates() {
        let runner = Arc::new(MockRunner::new().stub_seq(
            "psql",
            vec![
                CmdOutput::ok("16.4\n"),
                CmdOutput::ok("86400\t100\t5\t2\t1000\t10\t0\t999\t1\n"),
            ],
        ));
        let d = client(runner.clone(), tcp_endpoint(), None)
            .diagnostics()
            .await
            .unwrap();

        assert_eq!(d.engine, Engine::Postgres);
        assert_eq!(d.version, "16.4");
        assert_eq!(d.uptime_secs, Some(86_400));
        assert_eq!(d.connections, 5);
        assert_eq!(d.max_connections, Some(100));
        assert_eq!(d.active_sessions, Some(2));
        assert_eq!(d.slow_queries, None);
        assert_eq!(d.deadlocks, Some(0));
        assert_eq!(d.qps, None);
        assert_eq!(d.commits, Some(1000));
        assert_eq!(d.rollbacks, Some(10));
        assert_eq!(d.cache_hit_ratio, Some(999.0 / 1000.0));
        assert_eq!(d.counters.xact_commit, Some(1000));
        assert_eq!(d.counters.xact_rollback, Some(10));
        assert_eq!(d.counters.blks_hit, Some(999));
        assert_eq!(d.counters.blks_read, Some(1));

        let specs = runner.specs();
        assert_eq!(specs.len(), 2, "版本 + 聚合状态");
        assert_eq!(specs[0].args.last().map(String::as_str), Some(VERSION_SQL));
        assert_eq!(
            specs[1].args.last().map(String::as_str),
            Some(DIAGNOSTICS_SQL)
        );
    }

    #[test]
    fn diagnostics_missing_values_and_zero_denominator_are_none() {
        let d = parse_diagnostics(
            "16.4".into(),
            "NULL\tNULL\t3\tNULL\tNULL\tNULL\tNULL\t0\t0\n",
        )
        .unwrap();
        assert_eq!(d.connections, 3);
        assert_eq!(d.uptime_secs, None);
        assert_eq!(d.max_connections, None);
        assert_eq!(d.active_sessions, None);
        assert_eq!(d.commits, None);
        assert_eq!(d.deadlocks, None);
        assert_eq!(d.cache_hit_ratio, None, "分母 0 不能算成 0% 命中");

        let err = parse_diagnostics("16.4".into(), "1\t2\tNULL\t3\t4\t5\t6\t7\t8\n").unwrap_err();
        assert!(matches!(err, DbError::Parse(_)), "{err:?}");
        assert!(matches!(
            parse_diagnostics("16.4".into(), ""),
            Err(DbError::Parse(_))
        ));
    }

    #[test]
    fn processes_sql_is_single_line_and_embeds_only_the_clamped_limit() {
        let sql = processes_sql(200);
        assert!(sql.contains("regexp_replace(query, E'[\\n\\r\\t]+', ' ', 'g')"));
        assert!(sql.contains("left("), "query 在 SQL 里截到 2000：{sql}");
        assert!(sql.contains("2000"));
        assert!(sql.contains("ORDER BY (state = 'active') DESC"));
        assert!(
            sql.contains("pid <> pg_backend_pid()"),
            "不把诊断查询自己列进去"
        );
        assert!(sql.ends_with("LIMIT 200"), "{sql}");
        assert!(!sql.contains("1..=200"), "{sql}");
    }

    #[tokio::test]
    async fn processes_clamps_limit_and_uses_the_generated_sql() {
        let runner = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let c = client(runner.clone(), tcp_endpoint(), None);
        c.processes(0).await.unwrap();
        c.processes(9999).await.unwrap();

        let specs = runner.specs();
        assert!(
            specs[0].args.last().unwrap().ends_with("LIMIT 1"),
            "{:?}",
            specs[0].args.last()
        );
        assert!(
            specs[1].args.last().unwrap().ends_with("LIMIT 200"),
            "{:?}",
            specs[1].args.last()
        );
    }

    #[test]
    fn processes_parse_null_fields_and_apply_limit() {
        let out = "42\tpostgres\t10.0.0.5\tapp\tactive\tClient\t3\tSELECT 1\n\
                   43\tapp\t\t\tidle\t\t0\t\n\
                   44\tother\t10.0.0.6\tlogs\tactive\tIO\t1\tSELECT 2\n";
        let (rows, skipped) = parse_processes(out, 2);
        assert_eq!(skipped, 0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "42");
        assert_eq!(rows[0].host.as_deref(), Some("10.0.0.5"));
        assert_eq!(rows[0].database.as_deref(), Some("app"));
        assert_eq!(rows[0].command.as_deref(), Some("active"));
        assert_eq!(rows[0].state.as_deref(), Some("Client"));
        assert_eq!(rows[0].time_secs, Some(3));
        assert_eq!(rows[0].query.as_deref(), Some("SELECT 1"));

        assert_eq!(rows[1].host, None);
        assert_eq!(rows[1].database, None);
        assert_eq!(rows[1].state, None);
        assert_eq!(rows[1].query, None);
    }

    #[test]
    fn processes_clean_query_defensively_truncates_and_flattens_control_chars() {
        let long = "y".repeat(2500);
        let out = format!("9\tu\th\td\tactive\t\t1\t{long}\\nnext\n");
        let (rows, _) = parse_processes(&out, 10);
        let query = rows[0].query.as_deref().unwrap();
        assert_eq!(query.chars().count(), crate::MAX_PROCESS_QUERY_CHARS);
        assert!(!query.contains('\n'));
    }
}
