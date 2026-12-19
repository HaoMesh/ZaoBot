//! 临时凭证文件。
//!
//! 口令绝不进 argv、也不进环境变量的**值**（ADR-018 决策二）。做法是把它
//! 写进 `<TMPDIR>/zaobot-db-<rand>/` 下的 0600 文件，只在命令执行期间存在：
//!
//! - MySQL：`--defaults-extra-file=<路径>`（`[client]` 段）
//! - PostgreSQL：`PGPASSFILE=<路径>`（环境变量的值是路径，不是口令）
//!
//! 目录 0700、文件 0600。`TMPDIR` 取 `std::env::temp_dir()`；面板以 root 跑时
//! `/tmp` 的 sticky 位只防止别人替换本目录的名字，目录本身 0700 已经挡住了
//! 其他用户进入。`TempCred` 是 RAII guard：成功、失败、panic 展开与 future
//! 被取消都会在 Drop 里删掉整个目录。

use crate::error::DbError;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

/// 一次命令期间存在的凭证文件。离开作用域即删除。
#[derive(Debug)]
pub(crate) struct TempCred {
    dir: PathBuf,
    file: PathBuf,
}

impl TempCred {
    /// MySQL 的 `--defaults-extra-file`。
    pub(crate) fn create_mysql(user: &str, password: &str) -> Result<Self, DbError> {
        Self::create("client.cnf", &mysql_file_content(user, password))
    }

    /// PostgreSQL 的 `PGPASSFILE`。`host` 是 psql 实际连接用的主机名或
    /// socket 目录（libpq 对 unix socket 匹配的是目录名）。
    pub(crate) fn create_pg(
        host: &str,
        port: u16,
        user: &str,
        password: &str,
    ) -> Result<Self, DbError> {
        Self::create("pgpass", &pgpass_file_content(host, port, user, password))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.file
    }

    #[cfg(test)]
    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    fn create(name: &str, content: &str) -> Result<Self, DbError> {
        let dir = create_private_dir()?;
        let file = dir.join(name);

        let write = || -> std::io::Result<()> {
            let mut f = open_0600(&file)?;
            f.write_all(content.as_bytes())?;
            f.flush()?;
            // umask 只会让权限更紧；这里显式落成 0600，保证不同 umask 下一致。
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
            }
            Ok(())
        };

        if let Err(e) = write() {
            let _ = fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        Ok(Self { dir, file })
    }
}

impl Drop for TempCred {
    fn drop(&mut self) {
        // 文件在私有的 0700 目录里，删目录即可；失败也不该在 Drop 里 panic。
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// `<TMPDIR>/zaobot-db-<16 hex>/`，目录 0700。
///
/// 每次尝试一个独立随机名；`create_dir`（不是 `create_dir_all`）在名字冲突时
/// 返回 `AlreadyExists`，换一个名字重试。随机名让同机其他用户无法预先占位。
fn create_private_dir() -> Result<PathBuf, DbError> {
    let base = std::env::temp_dir();
    for _ in 0..8 {
        let dir = base.join(format!("zaobot-db-{:016x}", rand::random::<u64>()));
        match create_dir_0700(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(DbError::Io("无法创建临时凭证目录（多次重名）".into()))
}

fn create_dir_0700(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn open_0600(path: &Path) -> std::io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// `[client]` 文件的正文。
pub(crate) fn mysql_file_content(user: &str, password: &str) -> String {
    format!(
        "[client]\nuser={}\npassword={}\n",
        mysql_option_value(user),
        mysql_option_value(password)
    )
}

/// MySQL option file 的值。普通值保持原样（任务书里的 `user=root`），
/// 含空白、引号、反斜杠或注释字符时用双引号包起来并转义，避免口令被
/// option 解析器截断。
fn mysql_option_value(raw: &str) -> String {
    let simple = !raw.is_empty()
        && raw
            .chars()
            .all(|c| !c.is_whitespace() && !matches!(c, '#' | ';' | '"' | '\'' | '\\'));
    if simple {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for c in raw.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// `PGPASSFILE` 的正文：`host:port:database:user:password`。
/// 数据库用 `*`，一份文件对管理库 `postgres` 与临时库都有效。
pub(crate) fn pgpass_file_content(host: &str, port: u16, user: &str, password: &str) -> String {
    format!(
        "{}:{}:*:{}:{}\n",
        pgpass_field(host),
        port,
        pgpass_field(user),
        pgpass_field(password)
    )
}

/// pgpass 里 `:` 与 `\` 需要反斜杠转义。
fn pgpass_field(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c == ':' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mysql_file_content_is_exact_for_simple_values() {
        assert_eq!(
            mysql_file_content("root", "s3cret"),
            "[client]\nuser=root\npassword=s3cret\n"
        );
    }

    #[test]
    fn mysql_values_with_specials_are_quoted() {
        assert_eq!(
            mysql_file_content("root", "a#b c"),
            "[client]\nuser=root\npassword=\"a#b c\"\n"
        );
        assert_eq!(
            mysql_option_value("a\"b\\c"),
            r#""a\"b\\c""#,
            "引号与反斜杠必须转义"
        );
    }

    #[test]
    fn pgpass_file_content_is_exact() {
        assert_eq!(
            pgpass_file_content("127.0.0.1", 5432, "app", "s3cret"),
            "127.0.0.1:5432:*:app:s3cret\n"
        );
    }

    #[test]
    fn pgpass_escapes_colon_and_backslash() {
        assert_eq!(
            pgpass_file_content("/var/run/postgresql", 5432, "app", "p:a\\ss"),
            "/var/run/postgresql:5432:*:app:p\\:a\\\\ss\n"
        );
    }

    #[test]
    fn temp_file_is_created_with_content() {
        let cred = TempCred::create_mysql("root", "s3cret").unwrap();
        let text = fs::read_to_string(cred.path()).unwrap();
        assert_eq!(text, "[client]\nuser=root\npassword=s3cret\n");
    }

    #[cfg(unix)]
    #[test]
    fn dir_is_0700_and_file_is_0600() {
        use std::os::unix::fs::PermissionsExt;
        let cred = TempCred::create_mysql("root", "s3cret").unwrap();
        let dir_mode = fs::metadata(cred.dir()).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(cred.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "目录必须 0700");
        assert_eq!(file_mode, 0o600, "凭证文件必须 0600");
    }

    #[test]
    fn drop_removes_file_and_directory() {
        let (file, dir) = {
            let cred = TempCred::create_pg("127.0.0.1", 5432, "app", "s3cret").unwrap();
            (cred.path().to_path_buf(), cred.dir().to_path_buf())
        };
        assert!(!file.exists(), "调用结束后凭证文件必须删除");
        assert!(!dir.exists(), "调用结束后临时目录必须删除");
    }

    #[test]
    fn drop_cleans_up_when_scope_unwinds() {
        let cred = TempCred::create_mysql("root", "s3cret").unwrap();
        let file = cred.path().to_path_buf();
        let dir = cred.dir().to_path_buf();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _held = cred;
            panic!("模拟调用层 panic");
        }));
        assert!(result.is_err());
        assert!(!file.exists(), "panic 展开也必须删除凭证文件");
        assert!(!dir.exists(), "panic 展开也必须删除临时目录");
    }
}
