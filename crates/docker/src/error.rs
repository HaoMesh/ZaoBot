//! Docker 错误分类。
//!
//! 分类只看两处：进程退出码与 stderr 文本。CLI 的报错本来就是写给人看的
//! （ADR-015 决策一），所以这里不发明错误码，只把最常见的几种收成稳定的
//! 枚举，其余原样带上第一行 stderr。

use std::fmt;
use zaobot_tools::ToolError;

/// docker 调用失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DockerError {
    /// PATH 里没有 docker，或 `docker --version` 跑不起来。
    NotInstalled,
    /// 常见于面板进程不在 docker 组：stderr 含 "permission denied while trying to connect"
    /// 或 "connect: no such file"。
    DaemonUnavailable(String),
    /// 容器 / 镜像 / 卷 / 网络不存在。
    NotFound(String),
    /// 其它非零退出。`stderr` 只保留第一行。
    Command { code: i32, stderr: String },
    /// docker 输出不是预期格式（含 newtype 校验失败，即「不能交给 docker 的输入」）。
    BadOutput(String),
    /// 超过 `CmdSpec::timeout`。
    Timeout,
}

/// stderr 的第一行（跳过空行、去两端空白）。
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

impl DockerError {
    /// 非零退出 → 分类。规则全部基于 stderr 文本，写死在测试里。
    pub(crate) fn from_stderr(code: i32, stderr: &str) -> Self {
        let low = stderr.to_ascii_lowercase();
        let line = first_line(stderr);

        if low.contains("command not found")
            || low.contains("is not recognized as an internal or external command")
        {
            return Self::NotInstalled;
        }

        // daemon 要先于 NotFound 判断：连接失败时 stderr 里也可能出现 file 之类
        // 的字样，但根因是「连不上」而不是「对象不存在」。
        if low.contains("cannot connect to the docker daemon")
            || low.contains("permission denied while trying to connect")
            || low.contains("connect: no such file")
            || low.contains("is the docker daemon running")
        {
            return Self::DaemonUnavailable(line);
        }

        for needle in [
            "no such container",
            "no such image",
            "no such volume",
            "no such network",
            // Docker 29 的 `docker inspect` 对不存在的对象只回
            // `Error: no such object: <name>`，没有更具体的名词。
            "no such object",
        ] {
            if low.contains(needle) {
                return Self::NotFound(line);
            }
        }

        Self::Command { code, stderr: line }
    }

    /// 执行器本身的错误 → docker 语义。
    ///
    /// 执行器 spawn 失败时给的是 `Unavailable`（二进制不存在），这正是
    /// `NotInstalled`；超时在 M12-02 的 runner 里表现为 `Command` + reason
    /// 含「超时」。
    pub(crate) fn from_tool_error(err: ToolError) -> Self {
        match err {
            ToolError::Unavailable(_) => Self::NotInstalled,
            ToolError::Command { reason, .. } if reason.contains("超时") => Self::Timeout,
            ToolError::Command { reason, .. } => Self::Command {
                code: -1,
                stderr: first_line(&reason),
            },
            ToolError::BadArgs(msg)
            | ToolError::Internal(msg)
            | ToolError::Unknown(msg)
            | ToolError::PermissionDenied(msg) => Self::BadOutput(msg),
        }
    }
}

impl fmt::Display for DockerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled => {
                write!(
                    f,
                    "没找到 docker 命令：面板进程的 PATH 里没有它，或不在宿主上运行。"
                )
            }
            Self::DaemonUnavailable(line) => write!(
                f,
                "连不上 Docker daemon：{line}。面板进程可能不在 docker 组，或 daemon 没启动。"
            ),
            Self::NotFound(line) => write!(f, "对象不存在：{line}"),
            Self::Command { code, stderr } if stderr.is_empty() => {
                write!(f, "docker 执行失败（退出码 {code}），没有 stderr 输出")
            }
            Self::Command { code, stderr } => {
                write!(f, "docker 执行失败（退出码 {code}）：{stderr}")
            }
            Self::BadOutput(msg) => write!(f, "docker 数据无法使用：{msg}"),
            Self::Timeout => {
                write!(f, "docker 命令超时：宿主繁忙或 daemon 无响应。")
            }
        }
    }
}

impl std::error::Error for DockerError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_is_not_installed() {
        assert_eq!(
            DockerError::from_stderr(127, "docker: command not found"),
            DockerError::NotInstalled
        );
    }

    #[test]
    fn permission_denied_is_daemon_unavailable() {
        let err = DockerError::from_stderr(
            1,
            "permission denied while trying to connect to the Docker daemon socket at unix:///var/run/docker.sock",
        );
        match err {
            DockerError::DaemonUnavailable(line) => {
                assert!(line.contains("permission denied"), "{line}");
            }
            other => panic!("分类错了：{other:?}"),
        }
    }

    #[test]
    fn cannot_connect_and_missing_socket_are_daemon_unavailable() {
        for stderr in [
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            "connect: no such file or directory",
        ] {
            assert!(
                matches!(
                    DockerError::from_stderr(1, stderr),
                    DockerError::DaemonUnavailable(_)
                ),
                "没分到 daemon：{stderr}"
            );
        }
    }

    #[test]
    fn no_such_object_is_not_found() {
        for stderr in [
            "Error response from daemon: No such container: web",
            "Error response from daemon: No such image: nginx:missing",
            "Error response from daemon: No such volume: data",
            "Error response from daemon: No such network: frontend",
        ] {
            assert!(
                matches!(
                    DockerError::from_stderr(1, stderr),
                    DockerError::NotFound(_)
                ),
                "没分到 not found：{stderr}"
            );
        }
    }

    #[test]
    fn docker_29_no_such_object_is_not_found() {
        // Docker 29 的 inspect 只回这一句，没有 "no such container"。
        let stderr = "Error: no such object: web-1";
        assert_eq!(
            DockerError::from_stderr(1, stderr),
            DockerError::NotFound(stderr.to_string())
        );
    }

    #[test]
    fn other_failure_keeps_code_and_first_line() {
        let err = DockerError::from_stderr(2, "\n  something odd happened  \nsecond line");
        assert_eq!(
            err,
            DockerError::Command {
                code: 2,
                stderr: "something odd happened".into()
            }
        );
    }

    #[test]
    fn runner_timeout_maps_to_timeout() {
        let err = ToolError::Command {
            program: "docker".into(),
            reason: "超时（20s）".into(),
        };
        assert_eq!(DockerError::from_tool_error(err), DockerError::Timeout);
    }

    #[test]
    fn runner_unavailable_maps_to_not_installed() {
        let err = ToolError::Unavailable("机器上没有 `docker`（未安装或不在 PATH）".into());
        assert_eq!(DockerError::from_tool_error(err), DockerError::NotInstalled);
    }

    #[test]
    fn display_is_human_readable() {
        assert!(
            DockerError::NotInstalled
                .to_string()
                .contains("没找到 docker")
        );
        assert!(
            DockerError::DaemonUnavailable("permission denied".into())
                .to_string()
                .contains("docker 组")
        );
        assert!(
            DockerError::NotFound("No such container: x".into())
                .to_string()
                .contains("不存在")
        );
        assert!(
            DockerError::Command {
                code: 1,
                stderr: "boom".into()
            }
            .to_string()
            .contains("退出码 1")
        );
        assert!(DockerError::Timeout.to_string().contains("超时"));
    }
}
