//! 数据目录互斥锁：同一个数据目录同时只允许一个 `zaobot serve`。
//!
//! 为什么是 `flock` 而不是「写 pid 再判断进程活没活」：锁由内核随打开的文件
//! 描述符释放，进程退出（包括 `kill -9`）时自动放锁，既没有陈旧锁要清理，也
//! 不会因为 pid 复用误判。锁文件保留在数据目录里，永不删除——删掉它会在
//! 「A 删除、B 新建并锁住另一个 inode、C 再新建一个」之间制造三个进程各锁
//! 各的窗口；留着它，所有进程永远锁同一个 inode。
//!
//! 这是建议锁（advisory）：只约束主动拿它的进程。本项目的所有 `serve` 都拿，
//! 所以同一数据目录下不会有两个 serve；`passwd` / `info` 等子命令不拿，它们
//! 在面板运行时照常执行。

use std::path::{Path, PathBuf};

/// 锁文件名（位于数据目录下）。ADR-016 已把它列入禁止删除的数据文件。
pub const LOCK_FILE_NAME: &str = "zaobot.lock";

/// 拿不到锁或无法创建锁文件时的错误。
///
/// `Debug` 故意与 `Display` 相同：`main` 返回 `Box<dyn Error>`，Rust 运行时用
/// `Debug` 打印以 `Error: ` 开头的终止信息。这样用户只看到一句人话，不会看到
/// `Custom { kind: ... }` 之类的噪音。
pub struct LockError {
    message: String,
}

impl LockError {
    fn new(message: String) -> Self {
        Self { message }
    }

    fn busy(data_dir: &Path) -> Self {
        Self::new(format!(
            "数据目录 {} 正被另一个面板进程使用。如果是 systemd 服务，用 systemctl status zaobot 查看；\
             要另起一个实例，请换一个 --data-dir。",
            data_dir.display()
        ))
    }
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::fmt::Debug for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LockError {}

/// 数据目录锁。持有打开的锁文件直到 drop；进程结束时由内核放锁。
pub struct DataDirLock {
    path: PathBuf,
    /// 只为持有文件描述符：不读内容，字段名以下划线开头避免未读告警。
    #[cfg(unix)]
    _file: std::fs::File,
}

impl DataDirLock {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl std::fmt::Debug for DataDirLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("DataDirLock").field(&self.path).finish()
    }
}

#[cfg(unix)]
impl DataDirLock {
    /// 对 `<data_dir>/zaobot.lock` 做 `flock(LOCK_EX | LOCK_NB)`。
    ///
    /// 数据目录必须已经存在（serve 在 `ensure_dirs` 之后调用）。锁文件不删除。
    pub fn acquire(data_dir: &Path) -> Result<Self, LockError> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;

        let path = data_dir.join(LOCK_FILE_NAME);
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false) // 锁文件内容没有意义；不要截断别人正在用的同一 inode
            .mode(0o600)
            .open(&path)
            .map_err(|e| {
                LockError::new(format!(
                    "无法打开数据目录锁文件 {}：{e}。请确认数据目录存在且可写",
                    path.display()
                ))
            })?;

        // umask 与「上次进程留下的旧锁文件」都可能让模式不是 0600；每次启动
        // 都收紧一次。锁文件里没有内容，但权限仍按敏感文件对待。
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
            LockError::new(format!("无法设置锁文件 {} 的权限：{e}", path.display()))
        })?;

        // SAFETY: flock 只操作本进程刚打开的有效 fd，参数是合法常量。
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                return Err(LockError::busy(data_dir));
            }
            return Err(LockError::new(format!(
                "为数据目录 {} 加锁失败：{err}",
                data_dir.display()
            )));
        }

        Ok(Self { path, _file: file })
    }
}

#[cfg(not(unix))]
impl DataDirLock {
    /// 非 unix 平台空实现：项目不在 Windows 上运行，但代码要能编译。
    pub fn acquire(data_dir: &Path) -> Result<Self, LockError> {
        Ok(Self {
            path: data_dir.join(LOCK_FILE_NAME),
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader};

    fn fresh_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zaobot-lock-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn second_acquire_fails_and_mentions_data_dir() {
        let dir = fresh_dir("second");
        let first = DataDirLock::acquire(&dir).unwrap();
        assert_eq!(first.path(), dir.join(LOCK_FILE_NAME));

        let err = DataDirLock::acquire(&dir).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(&dir.display().to_string()), "{msg}");
        assert!(msg.contains("正被另一个面板进程使用"), "{msg}");
        assert!(msg.contains("--data-dir"), "{msg}");
    }

    #[test]
    fn drop_allows_acquire_again() {
        let dir = fresh_dir("drop");
        let first = DataDirLock::acquire(&dir).unwrap();
        drop(first);
        assert!(DataDirLock::acquire(&dir).is_ok());
    }

    #[test]
    fn lock_file_is_0600_even_if_it_preexists() {
        use std::os::unix::fs::PermissionsExt;

        let dir = fresh_dir("mode");
        let path = dir.join(LOCK_FILE_NAME);
        std::fs::write(&path, b"stale").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let _lock = DataDirLock::acquire(&dir).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let fresh = fresh_dir("mode-new");
        let _fresh_lock = DataDirLock::acquire(&fresh).unwrap();
        let mode = std::fs::metadata(fresh.join(LOCK_FILE_NAME))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn preexisting_lock_file_does_not_block() {
        let dir = fresh_dir("stale");
        std::fs::write(dir.join(LOCK_FILE_NAME), b"12345\n").unwrap();
        let first = DataDirLock::acquire(&dir).unwrap();
        drop(first);
        assert!(DataDirLock::acquire(&dir).is_ok());
    }

    #[test]
    fn missing_data_dir_is_an_error_not_a_panic() {
        let dir = fresh_dir("missing").join("no-such-dir");
        let err = DataDirLock::acquire(&dir).unwrap_err();
        assert!(err.to_string().contains("锁文件"), "{err}");
        assert!(
            err.to_string().contains(&dir.display().to_string()),
            "{err}"
        );
    }

    #[test]
    fn lock_file_survives_drop() {
        let dir = fresh_dir("survives");
        drop(DataDirLock::acquire(&dir).unwrap());
        assert!(dir.join(LOCK_FILE_NAME).exists());
    }

    #[test]
    fn kill_9_child_releases_lock_immediately() {
        let dir = fresh_dir("child");
        let path = dir.join(LOCK_FILE_NAME);

        // 子进程用 shell 自己打开 fd 9，`flock -x 9` 退出后锁仍挂在 fd 9 对应的
        // open file description 上——shell 活着锁就在，SIGKILL 掉 shell 就释放。
        // 必须用 `exec sleep 60`：如果写成 `sleep 60`，sleep 是 fork 出来的子进程，
        // 会继承 fd 9；被 SIGKILL 的只是 shell，孤儿 sleep 仍持有锁，测试会假失败。
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg("exec 9>\"$1\" || exit 1; flock -x 9 || exit 1; echo locked; exec sleep 60")
            .arg("sh")
            .arg(&path)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .expect("spawn sh");
        let stdout = child.stdout.take().expect("stdout pipe");
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "locked", "子进程没有拿到锁（flock 可用吗？）");

        let err = DataDirLock::acquire(&dir).unwrap_err();
        assert!(err.to_string().contains("正被另一个面板进程使用"), "{err}");

        // SAFETY: child.id() 是本进程刚 spawn 的子进程 pid；SIGKILL 是合法信号。
        let killed = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGKILL) };
        assert_eq!(killed, 0, "kill -9 失败");
        child.wait().unwrap();

        let lock = DataDirLock::acquire(&dir);
        assert!(lock.is_ok(), "kill -9 之后仍拿不到锁：{:?}", lock.err());
    }
}
