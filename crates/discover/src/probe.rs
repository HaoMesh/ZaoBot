//! 探测用的小工具。全部只读。
//!
//! 刻意不提供 `sh -c`：探测是面板启动时自动跑的代码，一旦能拼 shell，
//! 一个从配置文件里读出来的字符串就可能变成命令。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zaobot_tools::{CmdOutput, CommandRunner};

/// 探测命令的超时。宁可不报，也不让面板启动卡在某个挂住的二进制上。
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 在 PATH 里找一个可执行文件。
///
/// 不用 `command -v`：那是 shell 内建，得走 `sh -c`，而这个模块的原则是
/// 不拼 shell。自己扫 PATH 还更快，且能在 PATH 异常时给出准确结论。
pub fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// PATH 找不到就试几个常见目录。
///
/// systemd 服务的 PATH 通常不含 `/usr/local/sbin`，但用户手工装的 nginx
/// 恰恰常在那里。漏掉会让面板以为「没装 nginx」，然后去动宿主的配置。
pub fn find_binary(name: &str) -> Option<PathBuf> {
    if let Some(p) = find_in_path(name) {
        return Some(p);
    }
    for dir in [
        "/usr/local/sbin",
        "/usr/local/bin",
        "/usr/sbin",
        "/usr/bin",
        "/sbin",
        "/bin",
    ] {
        let p = Path::new(dir).join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// 跑一条探测命令。失败返回 None——探测不该有「错误路径」，只有「没拿到」。
pub async fn run(runner: &Arc<dyn CommandRunner>, prog: &str, args: &[&str]) -> Option<CmdOutput> {
    let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    runner.run(prog, &argv, PROBE_TIMEOUT).await.ok()
}

/// 跑命令并把 stdout+stderr 当一段文本返回（`nginx -v` 这类把版本打到 stderr 的要用）。
pub async fn text(runner: &Arc<dyn CommandRunner>, prog: &str, args: &[&str]) -> String {
    match run(runner, prog, args).await {
        Some(o) => format!("{}{}", o.stdout, o.stderr),
        None => String::new(),
    }
}

pub fn read_text(path: impl AsRef<Path>) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// 列目录里的文件名（不含路径），排序。目录不存在返回空。
pub fn list_dir(path: impl AsRef<Path>) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_file() || e.path().is_symlink())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    out.sort();
    out
}

/// 只列出子目录名（拿 php 版本号那种场景）。
pub fn list_dirs(path: impl AsRef<Path>) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut out: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_string))
        .collect();
    out.sort();
    out
}

pub fn first_line(s: &str) -> String {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// 从 `nginx -V` 那串编译参数里取 `--conf-path=` / `--prefix=`。
pub fn take_flag(haystack: &str, flag: &str) -> Option<String> {
    let needle = format!("{flag}=");
    let at = haystack.find(&needle)?;
    let rest = &haystack[at + needle.len()..];
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let v = rest[..end].trim_matches('"').trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// systemd 单元状态。一次调用拿齐「存在与否」与「是否在跑」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitInfo {
    /// LoadState == loaded
    pub exists: bool,
    /// ActiveState == active
    pub active: bool,
    pub state: String,
}

pub async fn unit_info(runner: &Arc<dyn CommandRunner>, unit: &str) -> UnitInfo {
    let out = run(
        runner,
        "systemctl",
        &[
            "show",
            "-p",
            "LoadState",
            "-p",
            "ActiveState",
            "--value",
            unit,
        ],
    )
    .await;

    let Some(out) = out else {
        return UnitInfo {
            exists: false,
            active: false,
            state: "unknown".into(),
        };
    };

    // 输出两行：LoadState、ActiveState。顺序按 -p 的给法，但老版本可能不同，
    // 所以按内容判断而不是按行号——"loaded" 只会出现在 LoadState 上。
    let lines: Vec<&str> = out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let load = lines.iter().find(|l| **l == "loaded" || **l == "not-found");
    let active_line = lines
        .iter()
        .find(|l| !matches!(**l, "loaded" | "not-found"));

    UnitInfo {
        exists: load.is_some_and(|l| *l == "loaded"),
        active: active_line.is_some_and(|l| *l == "active"),
        state: active_line
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".into()),
    }
}

/// 从 `systemctl show <unit> -p ExecStart --value` 取原始 ExecStart 描述。
pub async fn unit_exec_start(runner: &Arc<dyn CommandRunner>, unit: &str) -> Option<String> {
    let out = run(
        runner,
        "systemctl",
        &["show", unit, "-p", "ExecStart", "--value"],
    )
    .await?;
    let line = first_line(&out.stdout);
    (!line.is_empty()).then_some(line)
}

/// 从 systemd 的 `{ path=/... ; argv[]=/... ; ... }` 描述里取实际可执行文件。
pub fn exec_start_binary(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let inner = raw
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or(raw);
    inner
        .split(';')
        .find_map(|part| part.trim().strip_prefix("path="))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// 从 ExecStart 参数里取 `-c` / `--conf-path` 指定的主配置。
pub fn exec_start_config(raw: &str) -> Option<String> {
    let args: Vec<&str> = raw.split_whitespace().collect();
    args.iter()
        .position(|arg| *arg == "-c" || *arg == "--conf-path")
        .and_then(|at| {
            args.get(at + 1).map(|value| {
                value
                    .trim_matches('"')
                    .trim_end_matches(';')
                    .trim()
                    .to_string()
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_system_binaries() {
        // /bin/sh 在任何 Linux 上都有；找不到说明 PATH 被动过，测试该红
        assert!(find_binary("sh").is_some(), "PATH 里连 sh 都没有，环境异常");
    }

    #[test]
    fn missing_binary_is_none() {
        assert!(find_binary("no-such-binary-zzz-zaobot").is_none());
    }

    #[test]
    fn take_flag_extracts_compile_options() {
        let v = r#"nginx version: nginx/1.24.0
built with: --prefix=/usr/share/nginx --conf-path=/etc/nginx/nginx.conf --http-log-path=/var/log/nginx/access.log"#;
        assert_eq!(
            take_flag(v, "--conf-path").as_deref(),
            Some("/etc/nginx/nginx.conf")
        );
        assert_eq!(
            take_flag(v, "--prefix").as_deref(),
            Some("/usr/share/nginx")
        );
        assert_eq!(take_flag(v, "--no-such"), None);
    }

    #[test]
    fn first_line_skips_blanks() {
        assert_eq!(first_line("\n\n  hello  \nworld"), "hello");
        assert_eq!(first_line("   "), "");
    }

    #[test]
    fn exec_start_parses_binary_and_config() {
        let raw = "{ path=/usr/local/nginx/sbin/nginx ; argv[]=/usr/local/nginx/sbin/nginx -c /usr/local/nginx/conf/nginx.conf -g daemon on; master_process on; ; ignore_errors=no }";
        assert_eq!(
            exec_start_binary(raw).as_deref(),
            Some("/usr/local/nginx/sbin/nginx")
        );
        assert_eq!(
            exec_start_config(raw).as_deref(),
            Some("/usr/local/nginx/conf/nginx.conf")
        );
        assert_eq!(exec_start_binary("not a unit description"), None);
        assert_eq!(
            exec_start_config("{ path=/usr/sbin/nginx ; argv[]=/usr/sbin/nginx -g daemon on; }"),
            None
        );
    }

    #[test]
    fn list_dir_of_missing_is_empty() {
        assert!(list_dir("/definitely-not-here-zzz").is_empty());
    }
}
