//! PHP-FPM 上游 socket 的决策层：**不再按版本猜一条路径**。
//!
//! 审计 S2：只给 `php.version` 时，生成器原先硬编码
//! `unix:/run/php/php{version}-fpm.sock`。Debian / Ubuntu 的 `php{version}-fpm`
//! 包确实用这个路径，但 RHEL / Rocky / Alma / Fedora 的默认池是
//! `/run/php-fpm/www.sock`（`/etc/php-fpm.d/www.conf` 里的 `listen`，整机一个池、
//! 与版本无关）。猜错的后果不是 `nginx -t` 失败——它不连接 FastCGI 上游——而是
//! 运行期整站 502：配置「合法」，服务「全挂」。
//!
//! 所以这里把三件事拆开，各自只做一件：
//!
//! 1. [`socket_candidates`]：**纯函数**，给出版本对应的候选绝对路径，不碰文件系统；
//! 2. [`probe_sockets`] / [`probe_connectable`] / [`probe_all`]：唯一碰宿主 FS 的
//!    部分——`stat` 判类型（必须是 Unix socket，不是普通文件/目录），再试连判可达；
//! 3. [`resolve`]：唯一决策入口。显式给的 socket 原样通过（与修复前逐字相同）；
//!    只给版本时**必须**命中一个「已确认存在」的候选，否则报错让用户显式指定。
//!    宁可报错，也不写一条很可能 502 的路径。
//!
//! 生成器 `generate` 是纯函数，不自己去 `stat`。带探测结果的入口是
//! `generate::generate_with_php_sockets(spec, ctx, known)`（`known` 就是这里的
//! `probe` / `probe_all` 输出）；要在生成时现探本机用
//! `generate::generate_probing_host`。传给 `generate()` 的等价于 `known = &[]`：
//! 只给版本的站点被拒绝，由错误信息引导用户显式指定 socket。这样同一份规格 +
//! 同一份探测结果永远产出同一份配置，黄金测试不会因为「开发机恰好装了 php-fpm」
//! 而漂移。

use crate::spec::PhpTarget;
use crate::validate::{FastcgiTarget, parse_socket};

/// RHEL / Rocky / Alma / Fedora 的默认池。`/etc/php-fpm.d/www.conf` 里
/// `listen = /run/php-fpm/www.sock`；RHEL 家族不分版本，只有一个池。
pub const RHEL_DEFAULT_POOL: &str = "/run/php-fpm/www.sock";

/// Debian / Ubuntu 的池目录（版本专属：`/run/php/php8.3-fpm.sock`）。
const DEBIAN_POOL_DIR: &str = "/run/php";

/// 老系统上 `/var/run` 不是软链到 `/run` 时的同形路径。
const DEBIAN_POOL_DIR_LEGACY: &str = "/var/run/php";

/// 版本号 → 路径里用的 `主.次`。
///
/// `8.3.10` 与 `8.3` 都归到 `8.3`（Debian 的池名只带主.次，补丁号不进路径）；
/// `8` 归到 `8`；取不出数字返回 `None`，调用方据此跳过版本相关的候选。
pub fn version_branch(version: &str) -> Option<String> {
    let mut parts = version
        .split('.')
        .take(2)
        .map(|part| {
            part.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .take_while(|part| !part.is_empty());
    let major = parts.next()?;
    match parts.next() {
        Some(minor) => Some(format!("{major}.{minor}")),
        None => Some(major),
    }
}

/// 版本对应的候选 socket 路径，按**优先级**排列并去重。
///
/// 顺序的取舍：版本专属的池排前面——用户选了 8.3，`php8.3-fpm.sock` 比通用池更
/// 贴合；`www.sock` 这类通用池兜底（RHEL 家族只有它一个）。版本缺失时跳过版本
/// 相关的两项，只留通用池。
pub fn socket_candidates(version: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |path: String| {
        if !out.iter().any(|known| known == &path) {
            out.push(path);
        }
    };
    if let Some(branch) = version.and_then(version_branch) {
        push(format!("{DEBIAN_POOL_DIR}/php{branch}-fpm.sock"));
        push(format!("{DEBIAN_POOL_DIR_LEGACY}/php{branch}-fpm.sock"));
    }
    push(RHEL_DEFAULT_POOL.to_string());
    push("/var/run/php-fpm/www.sock".to_string());
    push("/run/php-fpm/php-fpm.sock".to_string());
    push("/run/php/php-fpm.sock".to_string());
    out
}

/// 一个候选路径在宿主上的实际状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketHealth {
    /// 存在、是 Unix socket、能连上：可以直接写进 `fastcgi_pass`。
    Ready,
    /// 存在且是 Unix socket，但连不上（pool 没跑、权限不够）。
    NotConnectable,
    /// 存在但不是 Unix socket（普通文件、目录、别的类型的 socket）。
    NotASocket,
    /// 不存在（或没有权限 stat）。
    Missing,
}

/// 探测一个路径：先 `stat` 判类型，类型对了再试连。
///
/// 试连对 php-fpm 是无害的：连上之后我们立刻关闭，不发 FastCGI 请求，池那边
/// 只会看到一个空连接。用它区分「池在跑」与「文件是上次崩溃留下的僵尸 socket」。
pub fn socket_health(path: &str) -> SocketHealth {
    let Ok(meta) = std::fs::metadata(path) else {
        return SocketHealth::Missing;
    };
    if !is_socket_meta(&meta) {
        return SocketHealth::NotASocket;
    }
    if is_connectable(path) {
        SocketHealth::Ready
    } else {
        SocketHealth::NotConnectable
    }
}

/// 路径是否存在且是 Unix socket（不试连）。
pub fn is_unix_socket(path: &str) -> bool {
    is_unix_socket_path(std::path::Path::new(path))
}

/// 能否连上这个 Unix socket。非 Unix 平台恒为 `false`。
#[cfg(unix)]
pub fn is_connectable(path: &str) -> bool {
    std::os::unix::net::UnixStream::connect(path).is_ok()
}

#[cfg(not(unix))]
pub fn is_connectable(_path: &str) -> bool {
    false
}

/// 候选里**确实存在且是 Unix socket** 的那些，保持候选顺序。
///
/// 只判类型不试连：池暂时停着，路径依然是这台机器上正确的路径，写进配置后等池
/// 起来就能用；试连只作为 [`SocketHealth`] 的诊断信息给界面用。
pub fn probe_sockets(candidates: &[String]) -> Vec<String> {
    candidates
        .iter()
        .filter(|path| is_unix_socket(path.as_str()))
        .cloned()
        .collect()
}

/// 候选里存在、是 Unix socket、**且当前能连上**的那些。
pub fn probe_connectable(candidates: &[String]) -> Vec<String> {
    candidates
        .iter()
        .filter(|path| socket_health(path.as_str()) == SocketHealth::Ready)
        .cloned()
        .collect()
}

/// 按版本探一次本机（[`socket_candidates`] 的顺序）。
pub fn probe(version: Option<&str>) -> Vec<String> {
    probe_sockets(&socket_candidates(version))
}

/// 扫一遍本机常见的池目录，返回所有确认是 Unix socket 的绝对路径（字典序）。
///
/// 不知道版本时用它：目录不存在就跳过，读不到就跳过，不报错——这是给调用方
/// 一次性拿到「这台机器上有哪些池」用的，不该因为某个目录不存在而失败。
pub fn probe_all() -> Vec<String> {
    const DIRS: [&str; 4] = [
        "/run/php",
        "/var/run/php",
        "/run/php-fpm",
        "/var/run/php-fpm",
    ];
    let mut out: Vec<String> = Vec::new();
    for dir in DIRS {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("sock") {
                continue;
            }
            if !is_unix_socket_path(&path) {
                continue;
            }
            let path = path.to_string_lossy().into_owned();
            if !out.iter().any(|known| known == &path) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// 历史默认路径。**只用于展示兜底，不再用于生成配置**（见模块文档）。
pub fn legacy_socket_for(version: &str) -> String {
    format!("{DEBIAN_POOL_DIR}/php{version}-fpm.sock")
}

/// 站点列表里 `php_socket` 字段的取值。
///
/// 探测到了就用宿主上真实的那个（RHEL 家族于是显示 `/run/php-fpm/www.sock`）；
/// 一个都没探测到才退回历史默认路径——接口契约与修复前逐字相同，界面不会因为
/// 「这台机器没装 php-fpm」突然变空。
pub fn display_socket(version: &str, known: &[String]) -> String {
    first_known(&socket_candidates(Some(version)), known)
        .unwrap_or_else(|| legacy_socket_for(version))
}

/// [`resolve`] 失败的两类原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// 显式给的 socket 写法不合法（原样转出 `parse_socket` 的判断）。
    Invalid { socket: String, reason: String },
    /// 只给了版本，但没有任何候选被确认存在——不能猜。
    Unconfirmed {
        version: Option<String>,
        candidates: Vec<String>,
        known: Vec<String>,
    },
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid { socket, reason } => {
                write!(f, "php_socket `{socket}` 不合法：{reason}")
            }
            Self::Unconfirmed {
                version,
                candidates,
                known,
            } => {
                let asked = match version {
                    Some(v) => format!("规格只给了版本 `{v}`"),
                    None => "规格没有可用的版本号".to_string(),
                };
                write!(
                    f,
                    "{asked}，但本机没有任何一个候选 socket 被确认存在：{}。\
                     Debian / Ubuntu 的池是 /run/php/php<版本>-fpm.sock，\
                     RHEL / Rocky / Alma 的默认池是 {RHEL_DEFAULT_POOL}；\
                     只按版本猜一条路径会让 `nginx -t` 通过、运行期整站 502。\
                     请显式指定 php_socket（例如 unix:{RHEL_DEFAULT_POOL}）。",
                    candidates.join("、")
                )?;
                if !known.is_empty() {
                    write!(f, "已探测到的 socket：{}。", known.join("、"))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ResolveError {}

/// 唯一决策入口：把 `PhpTarget` 变成 `fastcgi_pass` 的右值。
///
/// - 显式 socket：`parse_socket` 的结果原样渲染（`unix:` 补一次，TCP 不动）。
///   **这条路径与修复前逐字相同**，不看 `known`，也不做任何宿主判断。
/// - 只给版本：在 [`socket_candidates`] 的优先级里找第一个同时出现在 `known`
///   （宿主上已确认存在的 socket）里的候选；找不到就报 `Unconfirmed`。
///
/// `known` 为空表示「没探测过」，与「探测过但一个都没有」一样都落到报错——纯
/// 生成阶段无法确认，就不该替用户猜。
pub fn resolve(php: &PhpTarget, known: &[String]) -> Result<String, ResolveError> {
    if let Some(socket) = &php.socket {
        return match parse_socket(socket).map_err(|reason| ResolveError::Invalid {
            socket: socket.clone(),
            reason,
        })? {
            FastcgiTarget::Unix(path) => Ok(format!("unix:{path}")),
            FastcgiTarget::Tcp(addr) => Ok(addr),
        };
    }
    let candidates = socket_candidates(php.version.as_deref());
    if let Some(hit) = first_known(&candidates, known) {
        return Ok(format!("unix:{hit}"));
    }
    Err(ResolveError::Unconfirmed {
        version: php.version.clone(),
        candidates,
        known: known.to_vec(),
    })
}

fn first_known(candidates: &[String], known: &[String]) -> Option<String> {
    candidates
        .iter()
        .find(|candidate| known.iter().any(|path| path == *candidate))
        .cloned()
}

fn is_unix_socket_path(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| is_socket_meta(&meta))
}

#[cfg(unix)]
fn is_socket_meta(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    meta.file_type().is_socket()
}

#[cfg(not(unix))]
fn is_socket_meta(_meta: &std::fs::Metadata) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn php(version: Option<&str>, socket: Option<&str>) -> PhpTarget {
        PhpTarget {
            version: version.map(str::to_string),
            socket: socket.map(str::to_string),
        }
    }

    #[test]
    fn version_branch_keeps_major_minor_only() {
        assert_eq!(version_branch("8.3").as_deref(), Some("8.3"));
        assert_eq!(version_branch("8.3.10").as_deref(), Some("8.3"));
        assert_eq!(version_branch("8").as_deref(), Some("8"));
        assert_eq!(version_branch("8.3rc1").as_deref(), Some("8.3"));
        assert_eq!(version_branch(""), None);
        assert_eq!(version_branch("php"), None);
        assert_eq!(version_branch("."), None);
    }

    #[test]
    fn candidates_cover_both_distro_families_and_put_the_version_first() {
        let candidates = socket_candidates(Some("8.3"));
        assert_eq!(
            candidates.first().map(String::as_str),
            Some("/run/php/php8.3-fpm.sock"),
            "版本专属的池优先：{candidates:?}"
        );
        assert!(
            candidates.iter().any(|p| p.as_str() == RHEL_DEFAULT_POOL),
            "RHEL 默认池必须在候选里：{candidates:?}"
        );
        // 去重：`/var/run` 在多数系统上是 `/run` 的软链，但同一路径不能出现两次。
        let mut deduped = candidates.clone();
        deduped.dedup();
        assert_eq!(deduped, candidates);
    }

    #[test]
    fn candidates_normalize_patch_version_and_skip_versioned_paths_without_version() {
        let candidates = socket_candidates(Some("8.3.10"));
        assert!(
            candidates
                .iter()
                .any(|p| p.as_str() == "/run/php/php8.3-fpm.sock"),
            "{candidates:?}"
        );
        assert!(
            !candidates.iter().any(|p| p.contains("8.3.10")),
            "补丁号不进池名：{candidates:?}"
        );

        let no_version = socket_candidates(None);
        // 没有版本时不能拼出「带版本号」的池名（php8.3-fpm.sock 这类）；
        // /run/php/php-fpm.sock 是无版本号的通用池，必须保留。
        let versioned = |p: &str| {
            p.rsplit('/')
                .next()
                .unwrap_or("")
                .strip_prefix("php")
                .and_then(|rest| rest.split('-').next())
                .is_some_and(|v| v.chars().any(|c| c.is_ascii_digit()))
        };
        assert!(
            !no_version.iter().any(|p| versioned(p)),
            "没有版本时不能拼出带版本号的池路径：{no_version:?}"
        );
        assert!(no_version.iter().any(|p| p.as_str() == RHEL_DEFAULT_POOL));
    }

    #[test]
    fn explicit_socket_wins_and_is_rendered_exactly_as_before() {
        let known = vec![RHEL_DEFAULT_POOL.to_string()];
        assert_eq!(
            resolve(&php(Some("8.3"), Some("/run/php/custom.sock")), &known).unwrap(),
            "unix:/run/php/custom.sock"
        );
        // 已经带 unix: 前缀时不能补第二次。
        assert_eq!(
            resolve(&php(None, Some("unix:/run/php/x.sock")), &[]).unwrap(),
            "unix:/run/php/x.sock"
        );
        // TCP 目标不参与任何 socket 决策。
        assert_eq!(
            resolve(&php(Some("8.3"), Some("127.0.0.1:9000")), &known).unwrap(),
            "127.0.0.1:9000"
        );
        assert_eq!(
            resolve(&php(None, Some("[::1]:9000")), &known).unwrap(),
            "[::1]:9000"
        );
    }

    #[test]
    fn explicit_socket_rejects_bad_shapes() {
        for bad in ["relative.sock", "/run/php/x.sock;", "0.0.0.0:9000"] {
            let err = resolve(&php(None, Some(bad)), &[]).unwrap_err();
            assert!(
                matches!(err, ResolveError::Invalid { .. }),
                "{bad} 应被拒：{err:?}"
            );
            assert!(err.to_string().contains("php_socket"), "{err}");
        }
    }

    #[test]
    fn version_only_resolves_the_debian_pool_when_it_exists() {
        let known = vec![
            RHEL_DEFAULT_POOL.to_string(),
            "/run/php/php8.3-fpm.sock".to_string(),
        ];
        assert_eq!(
            resolve(&php(Some("8.3"), None), &known).unwrap(),
            "unix:/run/php/php8.3-fpm.sock",
            "两个池都在时，版本专属的那个更贴合用户选的版本"
        );
    }

    #[test]
    fn version_only_resolves_the_rhel_pool_when_the_versioned_one_is_absent() {
        let known = vec![RHEL_DEFAULT_POOL.to_string()];
        assert_eq!(
            resolve(&php(Some("8.3"), None), &known).unwrap(),
            "unix:/run/php-fpm/www.sock",
            "RHEL / Rocky / Alma 只有 www.sock"
        );
    }

    #[test]
    fn version_only_refuses_to_guess_when_nothing_is_confirmed() {
        let err = resolve(&php(Some("8.3"), None), &[]).unwrap_err();
        assert!(matches!(err, ResolveError::Unconfirmed { .. }), "{err:?}");
        let message = err.to_string();
        assert!(message.contains("php_socket"), "{message}");
        assert!(message.contains("/run/php/php8.3-fpm.sock"), "{message}");
        assert!(message.contains(RHEL_DEFAULT_POOL), "{message}");
        assert!(message.contains("502"), "要说清后果：{message}");
    }

    #[test]
    fn version_only_does_not_accept_a_socket_of_another_version() {
        // 机器上只有 8.2 的池：给 8.3 的站点用它等于让 8.3 的代码跑在 8.2 上，
        // 静默错配比报错更难查。
        let known = vec!["/run/php/php8.2-fpm.sock".to_string()];
        let err = resolve(&php(Some("8.3"), None), &known).unwrap_err();
        assert!(matches!(err, ResolveError::Unconfirmed { .. }), "{err:?}");
        assert!(
            err.to_string().contains("/run/php/php8.2-fpm.sock"),
            "要把探测到的池写进错误信息：{err}"
        );
    }

    #[test]
    fn display_socket_prefers_a_probed_pool_and_falls_back_to_the_legacy_path() {
        assert_eq!(
            display_socket("8.3", &[]),
            "/run/php/php8.3-fpm.sock",
            "探测不到时保持接口的历史取值"
        );
        assert_eq!(
            display_socket("8.3", &[RHEL_DEFAULT_POOL.to_string()]),
            "/run/php-fpm/www.sock",
            "RHEL 上界面必须显示真实池"
        );
        assert_eq!(
            display_socket("8.3.10", &[]),
            "/run/php/php8.3.10-fpm.sock",
            "展示沿用规格里的原始版本号，不改写用户输入"
        );
    }

    #[cfg(unix)]
    mod fs {
        use super::super::{
            SocketHealth, is_connectable, is_unix_socket, probe_connectable, probe_sockets,
            socket_health,
        };
        use std::os::unix::net::UnixListener;
        use std::path::{Path, PathBuf};

        fn temp_dir(tag: &str) -> PathBuf {
            let dir = std::env::temp_dir().join(format!(
                "zaobot-sites-php-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("建临时目录");
            dir
        }

        fn sock_path(dir: &Path) -> String {
            dir.join("php8.3-fpm.sock").to_string_lossy().into_owned()
        }

        #[test]
        fn probe_detects_a_live_unix_socket() {
            let dir = temp_dir("live");
            let _listener = UnixListener::bind(dir.join("php8.3-fpm.sock")).expect("bind");
            let path = sock_path(&dir);

            assert_eq!(socket_health(&path), SocketHealth::Ready);
            assert!(is_unix_socket(&path));
            assert!(is_connectable(&path));
            assert_eq!(
                probe_sockets(std::slice::from_ref(&path)),
                vec![path.clone()]
            );
            assert_eq!(probe_connectable(std::slice::from_ref(&path)), vec![path]);

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn probe_rejects_regular_files_and_missing_paths() {
            let dir = temp_dir("plain");
            let file = dir.join("not-a-socket.sock");
            std::fs::write(&file, b"x").expect("写普通文件");
            let file = file.to_string_lossy().into_owned();

            assert_eq!(socket_health(&file), SocketHealth::NotASocket);
            assert!(!is_unix_socket(&file), "普通文件不是 socket");
            assert!(probe_sockets(&[file]).is_empty());

            let missing = dir.join("gone.sock").to_string_lossy().into_owned();
            assert_eq!(socket_health(&missing), SocketHealth::Missing);
            assert!(probe_sockets(&[missing]).is_empty());

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn a_stale_socket_is_a_socket_but_not_connectable() {
            let dir = temp_dir("stale");
            // bind 之后立刻丢弃 listener：文件还在，但没有进程 accept。
            drop(UnixListener::bind(dir.join("php8.3-fpm.sock")).expect("bind"));
            let path = sock_path(&dir);

            assert_eq!(socket_health(&path), SocketHealth::NotConnectable);
            assert!(
                is_unix_socket(&path),
                "僵尸 socket 的类型仍然对，配置里写它是合理的"
            );
            assert_eq!(
                probe_sockets(std::slice::from_ref(&path)),
                vec![path.clone()],
                "只判类型的探测接受它"
            );
            assert!(
                probe_connectable(&[path]).is_empty(),
                "要求可连接时不能接受它"
            );

            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
