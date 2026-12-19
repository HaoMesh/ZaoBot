use crate::error::Result;
use std::path::{Path, PathBuf};

/// 面板自己的 TLS 从哪里拿证书。
///
/// 默认 `Off`：与 0.1 完全一样的明文 HTTP。反代部署也走 `Off`——
/// 那种部署里 TLS 由反代负责，面板不该再自己解一层。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TlsConfig {
    /// 不启用 TLS，行为与 0.1 完全一致。
    Off,
    /// `<data_dir>/tls/selfsigned.crt` + `.key`：不存在就生成，存在就沿用。
    SelfSigned,
    /// 用户提供的文件；启动时校验可读、配对。
    Files { cert: PathBuf, key: PathBuf },
}

impl TlsConfig {
    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::Off)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::SelfSigned => "自签",
            Self::Files { .. } => "文件",
        }
    }
}

/// 把命令行/环境变量里的三份输入归一成 `TlsConfig`。
///
/// 校验放在这里而不是 clap 里：非法组合的报错要说清楚「为什么」，
/// 而不只是一个 clap 的 usage 串。所有失败都在启动前发生。
pub fn resolve_tls(
    mode: &str,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    trusted_proxy_given: bool,
) -> std::result::Result<TlsConfig, String> {
    let mode = mode.trim().to_ascii_lowercase();
    let mode = if mode.is_empty() { "off" } else { &mode };

    if mode == "off" {
        if cert.is_some() || key.is_some() {
            return Err(
                "`--tls-cert` / `--tls-key` 只在 `--tls files` 时使用；当前是 `--tls off`".into(),
            );
        }
        return Ok(TlsConfig::Off);
    }

    if mode != "selfsigned" && mode != "files" {
        return Err(format!(
            "`--tls {mode}` 无效：合法值是 off / selfsigned / files"
        ));
    }

    // ADR-019 决策二：两条部署路径不混合。
    if trusted_proxy_given {
        return Err(
            "`--tls` 与 `--trusted-proxy` 不能同时使用：面板自己做 TLS 时不应再信任反代的转发头。\
             反代部署请用 `--tls off`，由反代终止 TLS"
                .into(),
        );
    }

    if mode == "selfsigned" {
        if cert.is_some() || key.is_some() {
            return Err(
                "`--tls-cert` / `--tls-key` 只在 `--tls files` 时使用；自签证书由面板生成".into(),
            );
        }
        return Ok(TlsConfig::SelfSigned);
    }

    match (cert, key) {
        (Some(cert), Some(key)) => Ok(TlsConfig::Files { cert, key }),
        (None, Some(_)) => Err("`--tls files` 缺少 `--tls-cert`".into()),
        (Some(_), None) => Err("`--tls files` 缺少 `--tls-key`".into()),
        (None, None) => Err("`--tls files` 需要同时给出 `--tls-cert` 与 `--tls-key`".into()),
    }
}

/// 运行期配置。优先级：命令行参数 > 环境变量 > 默认值。
#[derive(Debug, Clone)]
pub struct Config {
    pub bind: String,
    pub port: u16,
    pub data_dir: PathBuf,
    /// 首次启动生成的初始密码是否必须修改
    pub force_password_change: bool,
    /// 可信代理的 CIDR 列表。只有对端地址落在这里面，才看 X-Forwarded-*。
    pub trusted_proxies: Vec<String>,
    /// 强制给会话 cookie 加 Secure。读自 ZAOBOT_SECURE_COOKIE=1。
    pub force_secure_cookie: bool,
    /// 面板自身 TLS。默认 `Off`，与 0.1 行为一致。
    pub tls: TlsConfig,
}

/// 默认只信回环：面板前面挂本机 nginx 是唯一的常见形态。
pub const DEFAULT_TRUSTED_PROXIES: [&str; 2] = ["127.0.0.1/32", "::1/128"];

pub const DEFAULT_PORT: u16 = 20000;
pub const DEFAULT_BIND: &str = "0.0.0.0";

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.into(),
            port: env_port().unwrap_or(DEFAULT_PORT),
            data_dir: env_data_dir().unwrap_or_else(default_data_dir),
            force_password_change: true,
            trusted_proxies: DEFAULT_TRUSTED_PROXIES
                .iter()
                .map(|s| s.to_string())
                .collect(),
            force_secure_cookie: env_secure_cookie(),
            tls: TlsConfig::Off,
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        Self::default()
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("zaobot.db")
    }

    pub fn key_path(&self) -> PathBuf {
        self.data_dir.join("master.key")
    }

    pub fn log_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    /// 建目录。权限在 Linux 上收紧到 0700——里面放 key 和数据库。
    pub fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(self.log_dir())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ =
                std::fs::set_permissions(&self.data_dir, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    pub fn addr(&self) -> String {
        format!("{}:{}", self.bind, self.port)
    }

    /// 默认数据目录：root 用 /var/lib/zaobot，普通用户用当前目录下的 data。
    pub fn resolved(mut self, override_dir: Option<PathBuf>) -> Self {
        if let Some(d) = override_dir {
            self.data_dir = d;
        }
        self
    }

    pub fn with_port(mut self, port: Option<u16>) -> Self {
        if let Some(p) = port {
            self.port = p;
        }
        self
    }

    pub fn with_bind(mut self, bind: Option<String>) -> Self {
        if let Some(b) = bind {
            self.bind = b;
        }
        self
    }

    /// 给了就替换默认值而不是追加——想去掉回环的人得有办法。
    pub fn with_trusted_proxies(mut self, list: Vec<String>) -> Self {
        if !list.is_empty() {
            self.trusted_proxies = list;
        }
        self
    }

    pub fn with_tls(mut self, tls: TlsConfig) -> Self {
        self.tls = tls;
        self
    }

    /// 自签证书的落盘位置。只在 `SelfSigned` 时有意义。
    pub fn selfsigned_paths(&self) -> (PathBuf, PathBuf) {
        let dir = self.data_dir.join("tls");
        (dir.join("selfsigned.crt"), dir.join("selfsigned.key"))
    }

    /// 当前生效的证书与私钥。`Files` 用它，`SelfSigned` 用落盘位置，`Off` 无。
    pub fn tls_files(&self) -> Option<(PathBuf, PathBuf)> {
        match &self.tls {
            TlsConfig::Off => None,
            TlsConfig::SelfSigned => Some(self.selfsigned_paths()),
            TlsConfig::Files { cert, key } => Some((cert.clone(), key.clone())),
        }
    }

    pub fn tls_enabled(&self) -> bool {
        self.tls.is_enabled()
    }
}

fn default_data_dir() -> PathBuf {
    if cfg!(unix) && is_root() {
        PathBuf::from("/var/lib/zaobot")
    } else {
        PathBuf::from("data")
    }
}

fn is_root() -> bool {
    #[cfg(unix)]
    {
        // libc_geteuid 是安全封装，unsafe 收敛在它内部，调用点不需要再包一层
        libc_geteuid() == 0
    }
    #[cfg(not(unix))]
    {
        false
    }
}

#[cfg(unix)]
fn libc_geteuid() -> u32 {
    // 避免为一个 syscall 引入 libc crate
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() }
}

fn env_port() -> Option<u16> {
    std::env::var("ZAOBOT_PORT").ok()?.parse().ok()
}

fn env_data_dir() -> Option<PathBuf> {
    std::env::var("ZAOBOT_DATA_DIR").ok().map(PathBuf::from)
}

fn env_secure_cookie() -> bool {
    std::env::var("ZAOBOT_SECURE_COOKIE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

/// 供测试用：每个调用拿到独立目录，避免并行测试互相污染。
/// 进程结束不自动清理（Windows 上删不掉正在打开的 sqlite）。
pub fn test_config(name: &str) -> Config {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("zaobot-test-{}-{}-{}", name, std::process::id(), n));
    Config {
        bind: "127.0.0.1".into(),
        port: 0,
        data_dir: dir,
        force_password_change: true,
        trusted_proxies: DEFAULT_TRUSTED_PROXIES
            .iter()
            .map(|s| s.to_string())
            .collect(),
        force_secure_cookie: false,
        tls: TlsConfig::Off,
    }
}

pub fn db_exists(dir: &Path) -> bool {
    dir.join("zaobot.db").exists()
}

#[cfg(test)]
mod tls_tests {
    use super::*;

    #[test]
    fn default_is_off() {
        assert_eq!(Config::default().tls, TlsConfig::Off);
        assert!(!Config::default().tls_enabled());
    }

    #[test]
    fn off_keeps_old_behavior() {
        let tls = resolve_tls("off", None, None, false).unwrap();
        assert_eq!(tls, TlsConfig::Off);
        assert!(!tls.is_enabled());
    }

    #[test]
    fn files_requires_cert_and_key() {
        let cert = PathBuf::from("/tmp/a.crt");
        let key = PathBuf::from("/tmp/a.key");

        assert!(resolve_tls("files", None, None, false).is_err());
        let err = resolve_tls("files", None, Some(key.clone()), false).unwrap_err();
        assert!(err.contains("--tls-cert"), "{err}");
        let err = resolve_tls("files", Some(cert.clone()), None, false).unwrap_err();
        assert!(err.contains("--tls-key"), "{err}");

        let ok = resolve_tls("files", Some(cert.clone()), Some(key.clone()), false).unwrap();
        assert_eq!(ok, TlsConfig::Files { cert, key });
    }

    #[test]
    fn tls_and_trusted_proxy_conflict() {
        for mode in ["selfsigned", "files"] {
            let err = resolve_tls(mode, None, None, true).unwrap_err();
            assert!(err.contains("不应再信任反代的转发头"), "{mode}: {err}");
        }
    }

    #[test]
    fn invalid_mode_is_rejected() {
        let err = resolve_tls("acme", None, None, false).unwrap_err();
        assert!(err.contains("合法值是 off / selfsigned / files"), "{err}");
        // 空串按默认值处理，不是「非法」
        assert_eq!(resolve_tls("", None, None, false).unwrap(), TlsConfig::Off);
    }

    #[test]
    fn cert_flags_only_with_files() {
        let cert = Some(PathBuf::from("/tmp/a.crt"));
        let key = Some(PathBuf::from("/tmp/a.key"));
        assert!(resolve_tls("off", cert.clone(), key.clone(), false).is_err());
        assert!(resolve_tls("selfsigned", cert, key, false).is_err());
    }

    #[test]
    fn mode_is_case_and_space_insensitive() {
        assert_eq!(
            resolve_tls(" SelfSigned ", None, None, false).unwrap(),
            TlsConfig::SelfSigned
        );
        assert_eq!(
            resolve_tls("FILES", Some("/tmp/c".into()), Some("/tmp/k".into()), false).unwrap(),
            TlsConfig::Files {
                cert: "/tmp/c".into(),
                key: "/tmp/k".into()
            }
        );
    }

    #[test]
    fn selfsigned_paths_live_under_data_dir() {
        let cfg = test_config("tls_paths");
        let (cert, key) = cfg.selfsigned_paths();
        assert_eq!(cert, cfg.data_dir.join("tls/selfsigned.crt"));
        assert_eq!(key, cfg.data_dir.join("tls/selfsigned.key"));
        assert_eq!(cfg.tls_files(), None, "Off 时不该有文件");
    }
}
