//! 连接参数与类型化标识符。
//!
//! 库名、用户名、授权主机、权限全部是 newtype 或枚举：拼进固定 SQL 模板的
//! 永远是已经通过白名单的字符集，不接受任何用户直接提供的字符串（ADR-018
//! 决策三）。标识符的规则故意窄——不含连字符与 `$`，于是永远不需要引号，
//! 也就不存在「引号包裹的标识符在不同版本上大小写语义不同」的坑。

use crate::error::DbError;
use std::fmt;
use std::path::PathBuf;

/// `[A-Za-z0-9_]{1,64}` 的库名。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DbName(String);

impl DbName {
    /// 按 MySQL 的规则解析（`[A-Za-z0-9_]{1,64}`）。PostgreSQL 另用
    /// [`DbName::parse_for`]。
    pub fn parse(raw: &str) -> Result<Self, DbError> {
        validate_ident(raw, 64, "库名", "64")?;
        Ok(Self(raw.to_string()))
    }

    /// 按引擎校验。PostgreSQL 拒绝大写：未加引号的标识符会被折叠成小写，
    /// `CREATE DATABASE AppDB` 实际建的是 `appdb`，面板随后按 `AppDB` 查不到。
    pub fn validate_for(engine: Engine, raw: &str) -> Result<(), DbError> {
        validate_ident_for(engine, raw, IdentKind::DbName)
    }

    pub fn parse_for(engine: Engine, raw: &str) -> Result<Self, DbError> {
        Self::validate_for(engine, raw)?;
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DbName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for DbName {
    type Error = DbError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

/// `[A-Za-z0-9_]{1,32}` 的用户名。上限 32 来自 MySQL 的 `user` 列长度。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DbUser(String);

impl DbUser {
    /// 按 MySQL 的规则解析（`[A-Za-z0-9_]{1,32}`）。PostgreSQL 另用
    /// [`DbUser::parse_for`]。
    pub fn parse(raw: &str) -> Result<Self, DbError> {
        validate_ident(raw, 32, "用户名", "32")?;
        Ok(Self(raw.to_string()))
    }

    /// 按引擎校验。PostgreSQL 分支与库名同规则：只接受 `[a-z0-9_]`。
    pub fn validate_for(engine: Engine, raw: &str) -> Result<(), DbError> {
        validate_ident_for(engine, raw, IdentKind::DbUser)
    }

    pub fn parse_for(engine: Engine, raw: &str) -> Result<Self, DbError> {
        Self::validate_for(engine, raw)?;
        Ok(Self(raw.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DbUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<&str> for DbUser {
    type Error = DbError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

/// PostgreSQL 的标识符提示。库名与用户名共用同一句（任务书原文）。
const PG_IDENT_HINT: &str =
    "PostgreSQL 的库名与用户名只能用小写字母、数字与下划线（未加引号的标识符会被折叠成小写）";

#[derive(Clone, Copy)]
enum IdentKind {
    DbName,
    DbUser,
}

impl IdentKind {
    fn limits(self) -> (usize, &'static str, &'static str) {
        match self {
            Self::DbName => (64, "库名", "64"),
            // 上限 32 来自 MySQL 的 user 列长度；PostgreSQL 沿用同一个面板限制。
            Self::DbUser => (32, "用户名", "32"),
        }
    }
}

fn validate_ident(raw: &str, max: usize, what: &str, max_text: &str) -> Result<(), DbError> {
    if raw.is_empty() {
        return Err(DbError::Invalid(format!("{what}不能为空")));
    }
    if raw.len() > max {
        return Err(DbError::Invalid(format!(
            "{what}最长 {max_text} 个字符：`{raw}`"
        )));
    }
    if !raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(DbError::Invalid(format!(
            "{what}只能包含字母、数字与下划线（不含连字符与 $）：`{raw}`"
        )));
    }
    Ok(())
}

/// 按引擎校验。MySQL 分支维持原有规则；PostgreSQL 分支先查长度，
/// 再统一按 `[a-z0-9_]` 检查——大写、连字符、`$` 都报同一句 PG 提示，
/// 用户看到的是「为什么」而不是两种不同的白名单文案。
fn validate_ident_for(engine: Engine, raw: &str, kind: IdentKind) -> Result<(), DbError> {
    let (max, what, max_text) = kind.limits();
    if engine == Engine::MySql {
        return validate_ident(raw, max, what, max_text);
    }
    if raw.is_empty() {
        return Err(DbError::Invalid(format!("{what}不能为空")));
    }
    if raw.len() > max {
        return Err(DbError::Invalid(format!(
            "{what}最长 {max_text} 个字符：`{raw}`"
        )));
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err(DbError::Invalid(PG_IDENT_HINT.into()));
    }
    Ok(())
}

/// 口令：[A-Za-z0-9!@#%^&*()_+=-]{8,64}。
///
/// 只允许这一组字符不是「防注入」（语句是模板，口令位置本来就在单引号里），
/// 而是让转义规则简单到不会写错：这一组里没有单引号、反斜杠、换行、空格，
/// 拼进语句后不需要任何转义。`Debug` 不打印内容。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Secret(String);

impl Secret {
    pub fn parse(raw: &str) -> Result<Self, DbError> {
        let chars = raw.chars().count();
        if !(8..=64).contains(&chars) {
            return Err(DbError::Invalid(format!(
                "口令长度应为 8 到 64 个字符（收到 {chars} 个）"
            )));
        }
        if !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!@#%^&*()_+=-".contains(&b))
        {
            return Err(DbError::Invalid(
                "口令只能包含字母、数字与 !@#%^&*()_+=-".into(),
            ));
        }
        Ok(Self(raw.to_string()))
    }

    /// 只在 dbadmin 内部拼语句时读取。
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl TryFrom<&str> for Secret {
    type Error = DbError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

/// 授权主机。自由文本会带出引号与通配符的歧义，所以只允许四个值。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GrantHost {
    /// `localhost`
    Localhost,
    /// `127.0.0.1`
    Loopback,
    /// `::1`
    LoopbackV6,
    /// `%`：任何主机。表单要提示「确认防火墙与数据库层面都受控」。
    Any,
}

impl GrantHost {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Localhost => "localhost",
            Self::Loopback => "127.0.0.1",
            Self::LoopbackV6 => "::1",
            Self::Any => "%",
        }
    }

    /// 剧本参数里的写法：`localhost` / `loopback` / `any`（也接受三个字面量）。
    pub fn parse(raw: &str) -> Result<Self, DbError> {
        match raw.trim() {
            "localhost" => Ok(Self::Localhost),
            "loopback" | "127.0.0.1" => Ok(Self::Loopback),
            "::1" => Ok(Self::LoopbackV6),
            "any" | "%" => Ok(Self::Any),
            other => Err(DbError::Invalid(format!(
                "host 只能是 localhost、loopback 或 any，收到 `{other}`"
            ))),
        }
    }
}

impl fmt::Display for GrantHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 权限白名单。到 SQL 关键字的映射唯一，不接受自由文本。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Privilege {
    All,
    Select,
    Insert,
    Update,
    Delete,
    Create,
    Drop,
    Index,
    Alter,
    References,
}

impl Privilege {
    pub fn as_sql(self) -> &'static str {
        match self {
            Self::All => "ALL PRIVILEGES",
            Self::Select => "SELECT",
            Self::Insert => "INSERT",
            Self::Update => "UPDATE",
            Self::Delete => "DELETE",
            Self::Create => "CREATE",
            Self::Drop => "DROP",
            Self::Index => "INDEX",
            Self::Alter => "ALTER",
            Self::References => "REFERENCES",
        }
    }

    /// 剧本参数里的权限名（大小写不敏感）。未知值返回 None，由调用方拒绝。
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim().to_ascii_lowercase().as_str() {
            "all" => Self::All,
            "select" => Self::Select,
            "insert" => Self::Insert,
            "update" => Self::Update,
            "delete" => Self::Delete,
            "create" => Self::Create,
            "drop" => Self::Drop,
            "index" => Self::Index,
            "alter" => Self::Alter,
            "references" => Self::References,
            _ => return None,
        })
    }
}

impl fmt::Display for Privilege {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_sql())
    }
}

/// 支持的数据库引擎。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    MySql,
    Postgres,
}

impl Engine {
    /// 存进 `db_connections.engine` 的稳定值。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::Postgres => "postgres",
        }
    }

    /// 命令行客户端的程序名。
    pub fn program(self) -> &'static str {
        match self {
            Self::MySql => "mysql",
            Self::Postgres => "psql",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Self::MySql => 3306,
            Self::Postgres => 5432,
        }
    }
}

/// 连接端点。
///
/// `socket` 对 MySQL 是 unix socket 文件路径，对 PostgreSQL 是 socket **目录**
/// （libpq 的 `-h /var/run/postgresql` 语义）；`Some` 时优先于 host/port。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub socket: Option<PathBuf>,
    /// 缺省 127.0.0.1。
    pub host: String,
    /// 缺省 3306 / 5432。
    pub port: u16,
}

impl Endpoint {
    /// TCP 端点：主机 + 默认端口。
    pub fn tcp(engine: Engine) -> Self {
        Self {
            socket: None,
            host: "127.0.0.1".into(),
            port: engine.default_port(),
        }
    }

    pub fn default_for(engine: Engine) -> Self {
        Self::tcp(engine)
    }

    pub fn with_socket(mut self, path: impl Into<PathBuf>) -> Self {
        self.socket = Some(path.into());
        self
    }
}

/// 登录凭证。`Debug` 不打印口令。
#[derive(Clone)]
pub struct Credentials {
    pub user: String,
    /// `None` 表示免密：MySQL 的 unix_socket 认证或 PostgreSQL 的 peer 认证。
    pub password: Option<String>,
}

impl Credentials {
    pub fn new(user: impl Into<String>, password: Option<impl Into<String>>) -> Self {
        Self {
            user: user.into(),
            password: password.map(Into::into),
        }
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "***"))
            .finish()
    }
}

/// `list_databases` 的一行。`size_bytes` 是 None 表示这次没查大小。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbSummary {
    pub name: String,
    /// MySQL 的固定 SQL 以 MiB 为单位聚合，换算成字节后精度为 1 MiB；
    /// PostgreSQL 的 `pg_database_size` 本身就是字节。
    pub size_bytes: Option<u64>,
}

/// `list_users` 的一行。`host` 只有 MySQL 有。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbUserInfo {
    pub name: String,
    pub host: Option<String>,
    pub superuser: bool,
}

/// 运行态诊断里的原始计数。展示用的比率都由这里推导，避免浮点累计误差。
///
/// 字段按引擎填：MySQL 只有前四项，PostgreSQL 只有后四项；不适用的一律
/// `None`，不写 0（0 是真实读数的语义，未知不能用 0 冒充）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DbCounters {
    /// MySQL `Questions`。
    pub questions: Option<u64>,
    /// MySQL `Aborted_connects`。
    pub aborted_connects: Option<u64>,
    /// MySQL `Innodb_buffer_pool_read_requests`（逻辑读）。
    pub buffer_pool_read_requests: Option<u64>,
    /// MySQL `Innodb_buffer_pool_reads`（物理读）。
    pub buffer_pool_reads: Option<u64>,
    /// PostgreSQL `pg_stat_database` 聚合的 `xact_commit`。
    pub xact_commit: Option<u64>,
    /// PostgreSQL `pg_stat_database` 聚合的 `xact_rollback`。
    pub xact_rollback: Option<u64>,
    /// PostgreSQL 块缓存命中。
    pub blks_hit: Option<u64>,
    /// PostgreSQL 块缓存物理读。
    pub blks_read: Option<u64>,
}

/// 数据库运行态诊断（只读）。字段是否适用由引擎决定，不适用时为 `None`。
///
/// MySQL 提供 `slow_queries` 与 `qps`，PostgreSQL 提供 `deadlocks`、
/// `commits` / `rollbacks`。`cache_hit_ratio` 两侧都提供，但分母为 0 时
/// 返回 `None`——没有读数不等于 0% 命中。
#[derive(Debug, Clone, PartialEq)]
pub struct DbDiagnostics {
    pub engine: Engine,
    /// 服务端版本，原样字符串（与 [`crate::Client::version`] 一致）。
    pub version: String,
    /// 服务已运行秒数。
    pub uptime_secs: Option<u64>,
    /// 当前连接数；这是诊断的核心读数，拿不到即视为解析失败。
    pub connections: u64,
    /// 连接上限（MySQL `max_connections` / PostgreSQL 同名设置）。
    pub max_connections: Option<u64>,
    /// MySQL `Threads_running`；PostgreSQL `pg_stat_activity` 里 active 会话数。
    pub active_sessions: Option<u64>,
    /// MySQL `Slow_queries`。
    pub slow_queries: Option<u64>,
    /// PostgreSQL `pg_stat_database.deadlocks` 聚合。
    pub deadlocks: Option<u64>,
    /// MySQL `Questions / Uptime`；PostgreSQL 不提供（用 commits/rollbacks）。
    pub qps: Option<f64>,
    /// PostgreSQL 事务提交总数。
    pub commits: Option<u64>,
    /// PostgreSQL 事务回滚总数。
    pub rollbacks: Option<u64>,
    /// 缓存命中率，范围 0..1；分母为 0 时为 `None`。
    pub cache_hit_ratio: Option<f64>,
    /// 推导比率的原始计数。
    pub counters: DbCounters,
}

/// 一条数据库会话/进程。**只读快照**：没有 kill、没有 SQL 回填。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbProcess {
    /// MySQL `Id` / PostgreSQL `pid`，统一成字符串。
    pub id: String,
    pub user: String,
    /// MySQL `Host` / PostgreSQL `client_addr`（经 `host()` 规范化）。
    pub host: Option<String>,
    pub database: Option<String>,
    /// MySQL `Command` / PostgreSQL `state`（active / idle / …）。
    pub command: Option<String>,
    /// 已持续秒数：MySQL `Time` / PostgreSQL `now() - query_start`。
    pub time_secs: Option<u64>,
    /// MySQL `State` / PostgreSQL `wait_event_type`。
    pub state: Option<String>,
    /// 已截断到 [`crate::MAX_PROCESS_QUERY_CHARS`] 个字符，换行等控制符已归一成空格。
    pub query: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_name_accepts_legal_names() {
        for raw in ["app", "app_2", "A1_b2", "x", &"a".repeat(64)] {
            assert_eq!(DbName::parse(raw).unwrap().as_str(), raw);
        }
    }

    #[test]
    fn db_name_rejects_hyphen_and_dollar() {
        for raw in ["my-app", "app$", "app name", "app.db"] {
            assert!(DbName::parse(raw).is_err(), "应当拒绝 `{raw}`");
        }
    }

    #[test]
    fn db_name_rejects_empty_and_too_long() {
        assert!(DbName::parse("").is_err());
        assert!(DbName::parse(&"a".repeat(65)).is_err());
    }

    #[test]
    fn db_user_is_limited_to_32_chars() {
        assert_eq!(DbUser::parse(&"u".repeat(32)).unwrap().as_str().len(), 32);
        assert!(DbUser::parse(&"u".repeat(33)).is_err());
        assert!(DbUser::parse("").is_err());
    }

    // ---------------- M17-03：PostgreSQL 标识符 ----------------

    const PG_HINT: &str =
        "PostgreSQL 的库名与用户名只能用小写字母、数字与下划线（未加引号的标识符会被折叠成小写）";

    #[test]
    fn pg_db_name_accepts_lowercase_and_rejects_uppercase_hyphen_dollar() {
        for raw in ["appdb", "app_2", "a1_b2", "x"] {
            assert_eq!(
                DbName::parse_for(Engine::Postgres, raw).unwrap().as_str(),
                raw
            );
        }
        for raw in ["AppDB", "app-db", "app$", "APP"] {
            let err = DbName::parse_for(Engine::Postgres, raw).unwrap_err();
            assert_eq!(err.to_string(), format!("参数不合法：{PG_HINT}"), "`{raw}`");
        }
    }

    #[test]
    fn pg_user_name_uses_the_same_lowercase_rule() {
        assert!(DbUser::parse_for(Engine::Postgres, "appuser").is_ok());
        for raw in ["AppUser", "app-user", "app$"] {
            let err = DbUser::parse_for(Engine::Postgres, raw).unwrap_err();
            assert_eq!(err.to_string(), format!("参数不合法：{PG_HINT}"), "`{raw}`");
        }
        assert!(
            DbUser::parse_for(Engine::Postgres, "")
                .unwrap_err()
                .to_string()
                .contains("不能为空")
        );
    }

    #[test]
    fn mysql_validation_still_accepts_uppercase_names() {
        assert_eq!(
            DbName::parse_for(Engine::MySql, "AppDB").unwrap().as_str(),
            "AppDB"
        );
        assert_eq!(
            DbUser::parse_for(Engine::MySql, "AppUser")
                .unwrap()
                .as_str(),
            "AppUser"
        );
        assert_eq!(DbName::parse("AppDB").unwrap().as_str(), "AppDB");
    }

    #[test]
    fn grant_hosts_have_fixed_text() {
        assert_eq!(GrantHost::Localhost.as_str(), "localhost");
        assert_eq!(GrantHost::Loopback.as_str(), "127.0.0.1");
        assert_eq!(GrantHost::LoopbackV6.as_str(), "::1");
        assert_eq!(GrantHost::Any.as_str(), "%");
    }

    #[test]
    fn privileges_map_to_unique_sql_keywords() {
        let all = [
            Privilege::All,
            Privilege::Select,
            Privilege::Insert,
            Privilege::Update,
            Privilege::Delete,
            Privilege::Create,
            Privilege::Drop,
            Privilege::Index,
            Privilege::Alter,
            Privilege::References,
        ];
        let mut seen: Vec<&str> = all.iter().map(|p| p.as_sql()).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), all.len(), "权限到 SQL 的映射必须唯一");
        assert_eq!(Privilege::All.as_sql(), "ALL PRIVILEGES");
    }

    #[test]
    fn credentials_debug_hides_password() {
        let c = Credentials::new("app", Some("s3cret"));
        let text = format!("{c:?}");
        assert!(!text.contains("s3cret"));
        assert!(text.contains("app"));
    }

    #[test]
    fn endpoint_defaults_per_engine() {
        assert_eq!(Endpoint::default_for(Engine::MySql).port, 3306);
        assert_eq!(Endpoint::default_for(Engine::Postgres).port, 5432);
    }

    #[test]
    fn secret_accepts_the_full_character_set_and_8_to_64() {
        for raw in [
            "abcdefgh",
            "Ab1!@#%^&*()_+=-",
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(Secret::parse(raw).unwrap().len(), raw.len(), "{raw}");
        }
    }

    #[test]
    fn secret_rejects_short_long_and_empty() {
        assert!(Secret::parse("").is_err());
        assert!(Secret::parse("1234567").is_err(), "7 位必须拒绝");
        assert!(Secret::parse(&"a".repeat(65)).is_err(), "65 位必须拒绝");
        assert!(Secret::parse(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn secret_rejects_quotes_spaces_backslash_and_non_ascii() {
        for raw in [
            "abcd'efgh",
            "abcd\"efgh",
            "abcd efgh",
            "abcd\\efgh",
            "abcd\nefgh",
            "abcd$efgh",
            "abcd口令efgh",
        ] {
            let err = Secret::parse(raw).unwrap_err().to_string();
            assert!(
                err.contains("只能包含字母、数字与 !@#%^&*()_+=-"),
                "错误消息要说清允许的字符：{err}"
            );
        }
        let err = Secret::parse("short").unwrap_err().to_string();
        assert!(err.contains("8 到 64"), "{err}");
    }

    #[test]
    fn secret_debug_never_prints_the_value() {
        let secret = Secret::parse("Sup3r-Secret!").unwrap();
        let text = format!("{secret:?}");
        assert!(!text.contains("Sup3r"), "{text}");
        assert_eq!(text, "Secret(***)");
    }

    #[test]
    fn grant_host_and_privilege_parse_scripts_names() {
        assert_eq!(GrantHost::parse("localhost").unwrap(), GrantHost::Localhost);
        assert_eq!(GrantHost::parse("loopback").unwrap(), GrantHost::Loopback);
        assert_eq!(GrantHost::parse("any").unwrap(), GrantHost::Any);
        assert!(GrantHost::parse("192.0.2.1").is_err());

        assert_eq!(Privilege::parse("ALL").unwrap(), Privilege::All);
        assert_eq!(Privilege::parse("Select").unwrap(), Privilege::Select);
        assert_eq!(
            Privilege::parse("references").unwrap(),
            Privilege::References
        );
        assert!(Privilege::parse("super").is_none());
    }
}
