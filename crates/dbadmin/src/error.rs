//! 数据库客户端错误。
//!
//! 分类只看退出码与 stderr 文本：命令行客户端本来就只说人话（ADR-018 决策一），
//! 所以这里不发明错误码，只把「认证失败」与「连不上」两种需要区别对待的
//! 情况收成稳定枚举，其余原样带上第一行 stderr。

use crate::types::Engine;
use thiserror::Error;
use zaobot_tools::ToolError;

/// 一次数据库查询失败。
///
/// `Clone + PartialEq` 是为了测试与后续接口层做精确断言；错误里只放文本，
/// **永远不放口令**（客户端的 stderr 不会回显口令）。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DbError {
    /// 服务没启动、socket 不存在、端口不通、主机名解析失败。
    #[error("数据库不可用：{0}")]
    Unavailable(String),

    /// 用户名/口令不对，或 pg_hba / 认证插件拒绝，或 SQL 层的
    /// `permission denied`。
    #[error("数据库认证失败：{0}")]
    Auth(String),

    /// 目标对象不存在（PostgreSQL 的 `role "x" does not exist`）。
    /// 与认证失败分开：删用户时最常见的「用户已经被删过」不该提示成口令问题。
    #[error("数据库对象不存在：{0}")]
    NotFound(String),

    /// 非零退出，且不属于上面两类。`message` 是 stderr 第一条非空行。
    #[error("{program} 退出码 {code}：{message}")]
    Failed {
        program: &'static str,
        code: i32,
        message: String,
    },

    /// 输出不是预期形状（版本为空、连接数不是数字等）。
    #[error("数据库输出无法解析：{0}")]
    Parse(String),

    /// 调用方给的标识符不合法。
    #[error("参数不合法：{0}")]
    Invalid(String),

    /// 临时凭证文件无法创建或写入。
    #[error("临时凭证文件操作失败：{0}")]
    Io(String),

    /// `CommandRunner` 自身失败（二进制不存在、超时、平台不支持 run_as）。
    #[error("执行器错误：{0}")]
    Runner(String),
}

impl From<std::io::Error> for DbError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// stderr 的第一条非空行，去掉两端空白。
pub(crate) fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

/// 非零退出 → 稳定的语义分类。
///
/// 依据的是客户端源码里写死的报错前缀，而不是版本号或错误码：
///
/// - MySQL / MariaDB：`Access denied for user`（1045）、`Can't connect to …`
///   （2002/2003）。这两句在 MySQL 5.7 / 8.0 / 8.4 与 MariaDB 10.x 都是同一
///   文案；runner 固定 `LC_ALL=C`，不会随系统语言漂移。
/// - PostgreSQL：`role "x" does not exist`（删用户时最常见的失败）单独归到
///   `NotFound`；`password authentication failed for user`、`no password
///   supplied`、`no pg_hba.conf entry` 与 SQL 层的 `permission denied` 归到
///   `Auth`；`could not connect to server` 归到 `Unavailable`。这些在 9.x 起
///   没有变过。
///
/// 用子串而不是整句匹配，版本之间多出前后缀也不会掉档。认证要在「连不上」
/// 之前判断：个别认证失败的 stderr 里也带 connection 字样。
pub(crate) fn classify_failure(engine: Engine, code: i32, stderr: &str) -> DbError {
    let low = stderr.to_ascii_lowercase();
    let line = first_line(stderr);
    let line = if line.is_empty() {
        "没有 stderr 输出".to_string()
    } else {
        line
    };

    // `DROP ROLE nope` / 连接时 `FATAL: role "nope" does not exist`。
    // 必须先于 Auth：旧版分类把 role does not exist 当认证失败，删用户时会
    // 提示成「口令不对」，误导用户去改口令。
    if engine == Engine::Postgres && low.contains("role") && low.contains("does not exist") {
        return DbError::NotFound(line);
    }

    let auth = match engine {
        Engine::MySql => {
            low.contains("access denied")
                || low.contains("authentication plugin")
                || low.contains("authentication failed")
        }
        Engine::Postgres => {
            low.contains("password authentication failed")
                || low.contains("no password supplied")
                || low.contains("peer authentication failed")
                || low.contains("no pg_hba.conf entry")
                // SQL 层的 `ERROR: permission denied for database "shop"` /
                // `must be superuser` 之类归授权问题；任务书把它与认证归一类。
                || low.contains("permission denied")
        }
    };
    if auth {
        return DbError::Auth(line);
    }

    let unavailable = [
        "can't connect",
        "cannot connect",
        "connection refused",
        "could not connect",
        "could not translate host",
        "unknown mysql server host",
        "unknown server host",
        "no such file or directory",
        "server closed the connection",
        "connection timed out",
        "timeout expired",
        "network is unreachable",
    ]
    .iter()
    .any(|marker| low.contains(marker));
    if unavailable {
        return DbError::Unavailable(line);
    }

    DbError::Failed {
        program: engine.program(),
        code,
        message: line,
    }
}

/// 执行器自身的失败 → 数据库语义。
pub(crate) fn from_tool_error(err: ToolError) -> DbError {
    match err {
        ToolError::Unavailable(msg) => DbError::Unavailable(msg),
        ToolError::BadArgs(msg) => DbError::Invalid(msg),
        ToolError::Command { program, reason } => DbError::Runner(format!("{program}：{reason}")),
        ToolError::Unknown(msg) | ToolError::Internal(msg) | ToolError::PermissionDenied(msg) => {
            DbError::Runner(msg)
        }
    }
}

/// 把 `Failed` 里的程序名换成实际跑的命令。
///
/// `classify_failure` 只能从引擎推出 `psql` / `mysql`，而导出与恢复跑的是
/// `pg_dump` / `pg_restore`。报错写成「psql 退出码 1」会让用户去查错程序。
pub(crate) fn with_program(err: DbError, program: &'static str) -> DbError {
    match err {
        DbError::Failed { code, message, .. } => DbError::Failed {
            program,
            code,
            message,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_access_denied_is_auth() {
        assert!(matches!(
            classify_failure(
                Engine::MySql,
                1,
                "ERROR 1045 (28000): Access denied for user 'app'@'localhost' (using password: YES)\n"
            ),
            DbError::Auth(msg) if msg.contains("Access denied")
        ));
    }

    #[test]
    fn mysql_cant_connect_is_unavailable() {
        for stderr in [
            "ERROR 2002 (HY000): Can't connect to local MySQL server through socket '/run/mysqld/mysqld.sock' (2)",
            "ERROR 2003 (HY000): Can't connect to MySQL server on '127.0.0.1:3306' (111)",
        ] {
            assert!(
                matches!(
                    classify_failure(Engine::MySql, 1, stderr),
                    DbError::Unavailable(_)
                ),
                "没分到 unavailable：{stderr}"
            );
        }
    }

    #[test]
    fn postgres_auth_failures_are_auth() {
        for stderr in [
            "psql: error: connection to server on socket \"/var/run/postgresql/.s.PGSQL.5432\" failed: FATAL:  password authentication failed for user \"app\"",
            "psql: error: connection to server on socket \"/var/run/postgresql/.s.PGSQL.5432\" failed: FATAL:  no pg_hba.conf entry for host \"127.0.0.1\", user \"app\", database \"postgres\", no encryption",
            "psql: error: connection to server failed: fe_sendauth: no password supplied",
            "ERROR:  permission denied for database \"shop\"\nLINE 1: GRANT SELECT ON DATABASE shop TO app;",
        ] {
            assert!(
                matches!(
                    classify_failure(Engine::Postgres, 2, stderr),
                    DbError::Auth(_)
                ),
                "没分到 auth：{stderr}"
            );
        }
    }

    #[test]
    fn postgres_role_does_not_exist_is_not_found() {
        for stderr in [
            "ERROR:  role \"ghost\" does not exist",
            "psql: error: connection to server failed: FATAL:  role \"ghost\" does not exist",
        ] {
            assert!(
                matches!(
                    classify_failure(Engine::Postgres, 3, stderr),
                    DbError::NotFound(msg) if msg.contains("does not exist")
                ),
                "没分到 not_found：{stderr}"
            );
        }
        // 只有 PG 有这个语义；MySQL 的同类文本仍走普通失败。
        assert!(matches!(
            classify_failure(Engine::MySql, 1, "ERROR: role \"x\" does not exist"),
            DbError::Failed { .. }
        ));
    }

    #[test]
    fn failed_error_can_be_relabelled_to_the_real_program() {
        let err = classify_failure(Engine::Postgres, 1, "pg_dump: error: connection failed");
        assert_eq!(
            with_program(err, "pg_dump"),
            DbError::Failed {
                program: "pg_dump",
                code: 1,
                message: "pg_dump: error: connection failed".into(),
            }
        );
        assert!(matches!(
            with_program(DbError::NotFound("x".into()), "pg_dump"),
            DbError::NotFound(_)
        ));
    }

    #[test]
    fn postgres_could_not_connect_is_unavailable() {
        for stderr in [
            "psql: error: connection to server at \"127.0.0.1\", port 5432 failed: Connection refused",
            "psql: error: could not connect to server: No such file or directory",
            "psql: error: could not translate host name \"db.invalid\" to address: Name or service not known",
        ] {
            assert!(
                matches!(
                    classify_failure(Engine::Postgres, 2, stderr),
                    DbError::Unavailable(_)
                ),
                "没分到 unavailable：{stderr}"
            );
        }
    }

    #[test]
    fn other_failures_keep_code_and_first_line() {
        let err = classify_failure(
            Engine::MySql,
            1,
            "\n  ERROR 1049 (42000): Unknown database 'nope'  \nsecond line",
        );
        assert_eq!(
            err,
            DbError::Failed {
                program: "mysql",
                code: 1,
                message: "ERROR 1049 (42000): Unknown database 'nope'".into(),
            }
        );
    }

    #[test]
    fn tool_unavailable_is_unavailable() {
        assert!(matches!(
            from_tool_error(ToolError::Unavailable("没有 psql".into())),
            DbError::Unavailable(_)
        ));
    }
}
