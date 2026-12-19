//! 文件操作的错误。
//!
//! 每条 `Display` 都是一句能给人看的中文。前端拿到的 `kind` 是变体名，
//! 文案只负责「说清楚发生了什么」，不暴露内部原因——禁区尤其如此：
//! `master.key` 与 `zaobot.db*` 的拒绝一律是同一句「该路径受面板保护」，
//! 不告诉调用方是哪一个、为什么。

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileError {
    /// 禁区，或内核接口的写。文案由调用点决定，大多数是「该路径受面板保护」。
    Forbidden(String),
    /// 路径不存在（含「目标不存在，父目录也不存在」）。
    NotFound(String),
    /// 目标已存在或文件在编辑期间被改过。
    Conflict {
        path: String,
        /// 当前内容，供前端展示「已被改过」。读不出来时是 `None`。
        current: Option<String>,
    },
    TooLarge {
        size: u64,
        max: u64,
    },
    /// 看起来是二进制。
    Binary(String),
    /// 不是 UTF-8 文本。
    BadEncoding(String),
    /// 本地 IO 失败（文案里带路径）。
    Io(String),
    /// 子进程失败。
    Command {
        code: i32,
        stderr: String,
    },
    /// 机器上没有这个命令或工具。
    Unavailable(String),
    /// Agent 专属：这是凭据类文件，不交给模型。
    Secret(String),
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Forbidden(msg) => f.write_str(msg),
            Self::NotFound(path) => write!(f, "路径不存在：{path}"),
            Self::Conflict { path, .. } => write!(f, "目标已存在或已被改过：{path}"),
            Self::TooLarge { size, max } => {
                write!(f, "内容过大（{size} 字节，上限 {max} 字节）")
            }
            Self::Binary(msg) => f.write_str(msg),
            Self::BadEncoding(msg) => f.write_str(msg),
            Self::Io(msg) => f.write_str(msg),
            Self::Command { code, stderr } => {
                let detail = stderr.trim();
                if detail.is_empty() {
                    write!(f, "命令失败（退出码 {code}）")
                } else {
                    write!(f, "命令失败（退出码 {code}）：{detail}")
                }
            }
            Self::Unavailable(msg) => f.write_str(msg),
            Self::Secret(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FileError {}

impl FileError {
    /// 稳定的机器可读分类。与 `crates/tools` 的 `ToolError::kind` 同风格。
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Forbidden(_) => "forbidden",
            Self::NotFound(_) => "not_found",
            Self::Conflict { .. } => "conflict",
            Self::TooLarge { .. } => "too_large",
            Self::Binary(_) => "binary",
            Self::BadEncoding(_) => "bad_encoding",
            Self::Io(_) => "io",
            Self::Command { .. } => "command_failed",
            Self::Unavailable(_) => "unavailable",
            Self::Secret(_) => "secret",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_variants() -> Vec<FileError> {
        vec![
            FileError::Forbidden("该路径受面板保护".into()),
            FileError::NotFound("/nope".into()),
            FileError::Conflict {
                path: "/etc/nginx/nginx.conf".into(),
                current: Some("changed".into()),
            },
            FileError::Conflict {
                path: "/tmp/x".into(),
                current: None,
            },
            FileError::TooLarge { size: 10, max: 5 },
            FileError::Binary("二进制文件".into()),
            FileError::BadEncoding("不是 UTF-8".into()),
            FileError::Io("读取失败".into()),
            FileError::Command {
                code: 2,
                stderr: "tar: bad".into(),
            },
            FileError::Command {
                code: 1,
                stderr: String::new(),
            },
            FileError::Unavailable("未安装 unzip".into()),
            FileError::Secret("凭据文件".into()),
        ]
    }

    #[test]
    fn every_display_is_nonempty_and_calm() {
        for err in all_variants() {
            let text = err.to_string();
            assert!(!text.is_empty(), "Display 为空：{err:?}");
            for bad in ["panicked", "unwrap", "RUST_BACKTRACE", "thread '"] {
                assert!(!text.contains(bad), "文案里出现了 {bad}：{text}");
            }
        }
    }

    #[test]
    fn kinds_are_stable() {
        let kinds: Vec<&str> = all_variants().iter().map(FileError::kind).collect();
        assert_eq!(
            kinds,
            vec![
                "forbidden",
                "not_found",
                "conflict",
                "conflict",
                "too_large",
                "binary",
                "bad_encoding",
                "io",
                "command_failed",
                "command_failed",
                "unavailable",
                "secret",
            ]
        );
    }

    #[test]
    fn forbidden_does_not_leak_the_reason() {
        let err = FileError::Forbidden("该路径受面板保护".into());
        assert_eq!(err.to_string(), "该路径受面板保护");
        assert!(!err.to_string().contains("master.key"));
    }
}
