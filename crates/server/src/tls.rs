//! 面板自身的 TLS：自签证书生成、文件证书配对校验、SHA-256 指纹与 HTTPS 监听。
//!
//! 证书处理全部走 `openssl` 命令行（经 `CmdSpec`），不引 x509 解析 crate。
//! 私钥只在内存里经过：不写日志、不进错误信息。
//!
//! 两条部署路径互斥（ADR-019 决策二）：面板自己终止 TLS 时不再信任反代转发头；
//! 反代部署用 `--tls off`，由反代终止 TLS。

use axum::Router;
use axum_server::Handle;
use sha2::{Digest, Sha256};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zaobot_core::config::{Config, TlsConfig};
use zaobot_tools::{CmdSpec, CommandRunner, SystemRunner};

/// 自签证书有效期：10 年。面板的 IP 访问场景下换证书的成本高于风险。
const SELF_SIGNED_DAYS: u32 = 3650;

/// openssl 是阻塞式短命令，但别让一个卡住的进程拖住启动。
const OPENSSL_TIMEOUT: Duration = Duration::from_secs(30);

/// 退出时给在飞请求的排空时间。与 HTTP 监听的行为对齐。
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// 启动时准备好的 TLS 监听配置。
///
/// 字段私有：调用方只需要把它交给 [`serve_tls`]，不该碰 rustls 的内部结构。
pub struct PreparedTls {
    config: axum_server::tls_rustls::RustlsConfig,
}

/// 读配置、准备证书/私钥、构造 rustls 配置。`Off` 返回 `None`。
///
/// 所有失败都发生在监听端口之前：证书读不了、配不上对，都不该带着半个
/// HTTPS 服务跑起来。
pub async fn prepare(cfg: &Config) -> Result<Option<PreparedTls>, String> {
    let runner = SystemRunner::new();

    match &cfg.tls {
        TlsConfig::Off => Ok(None),
        TlsConfig::SelfSigned => {
            let (cert, key, generated) = ensure_selfsigned(&runner, cfg).await?;
            let pem = std::fs::read(&cert)
                .map_err(|e| format!("自签证书读不了（{}）：{e}", cert.display()))?;
            let fingerprint = sha256_fingerprint(&pem)?;

            if generated {
                tracing::info!(
                    fingerprint = %fingerprint,
                    path = %cert.display(),
                    "已生成自签证书（ECDSA P-256，10 年）。浏览器告警属正常，信任一次即可"
                );
            } else {
                tracing::info!(
                    fingerprint = %fingerprint,
                    path = %cert.display(),
                    "沿用已有自签证书。浏览器告警属正常"
                );
            }

            let config = axum_server::tls_rustls::RustlsConfig::from_pem_file(&cert, &key)
                .await
                .map_err(|e| format!("自签证书加载失败（{}）：{e}", cert.display()))?;
            Ok(Some(PreparedTls { config }))
        }
        TlsConfig::Files { cert, key } => {
            check_pair(&runner, cert, key).await?;
            let config = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key)
                .await
                .map_err(|e| format!("证书加载失败（{}）：{e}", cert.display()))?;
            tracing::info!(cert = %cert.display(), key = %key.display(), "TLS 证书已校验并加载");
            Ok(Some(PreparedTls { config }))
        }
    }
}

/// 在已绑定的地址上只服务 HTTPS。
///
/// 不做 HTTP → HTTPS 重定向：启用 TLS 后同一端口只有 HTTPS（ADR-019 决策一）。
/// `app` 带上 `ConnectInfo<SocketAddr>` 交给 axum-server——它把 TCP 对端地址
/// 作为 make-service 的目标传入，因此直连限流仍能拿到真实来源。
pub async fn serve_tls<F>(
    app: Router,
    addr: String,
    prepared: PreparedTls,
    shutdown: F,
) -> io::Result<()>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    let sock = resolve_addr(&addr).await?;
    let handle = Handle::new();
    let stopper = handle.clone();
    tokio::spawn(async move {
        shutdown.await;
        // 先停止接受新连接，再给在飞请求一点时间；超时就断开。
        stopper.graceful_shutdown(Some(DRAIN_TIMEOUT));
    });

    axum_server::bind_rustls(sock, prepared.config)
        .handle(handle)
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await
}

async fn resolve_addr(addr: &str) -> io::Result<SocketAddr> {
    tokio::net::lookup_host(addr).await?.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("无法解析监听地址 {addr}"),
        )
    })
}

/// 自签证书的 SAN 串。
///
/// 顺序固定：hostname、127.0.0.1、各非回环 IPv4、各非回环 IPv6。
/// 回环永远在名单里——面板最常见的访问方式就是本机/隧道。
fn san_string(hostname: &str, ips: &[IpAddr]) -> String {
    let host = hostname.trim();
    let host = if host.is_empty() || host == "unknown" {
        "localhost"
    } else {
        host
    };

    let mut v4 = vec![Ipv4Addr::LOCALHOST];
    let mut v6 = vec![Ipv6Addr::LOCALHOST];
    for ip in ips {
        match ip {
            IpAddr::V4(a) if !a.is_loopback() && !a.is_unspecified() && !v4.contains(a) => {
                v4.push(*a);
            }
            IpAddr::V6(a)
                if !a.is_loopback()
                    && !a.is_unspecified()
                    // 链路本地地址带不了 zone，浏览器永远不会用它匹配 SAN；写进去只是噪音
                    && !a.is_unicast_link_local()
                    && !v6.contains(a) =>
            {
                v6.push(*a);
            }
            _ => {}
        }
    }

    let mut entries = Vec::with_capacity(1 + v4.len() + v6.len());
    entries.push(format!("DNS:{host}"));
    entries.extend(v4.iter().map(|ip| format!("IP:{ip}")));
    entries.extend(v6.iter().map(|ip| format!("IP:{ip}")));
    entries.join(",")
}

/// 本机非回环地址。拿不到就返回空——SAN 里至少还有回环和 hostname。
#[cfg(unix)]
fn local_ips() -> Vec<IpAddr> {
    let mut out = Vec::new();
    // getifaddrs/freeifaddrs 是一对；指针在释放前只读。unsafe 仅覆盖这段 FFI。
    unsafe {
        let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
        if libc::getifaddrs(&mut head) != 0 {
            return out;
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() {
                let sa = &*ifa.ifa_addr;
                match sa.sa_family as i32 {
                    libc::AF_INET => {
                        let sin = &*(ifa.ifa_addr.cast::<libc::sockaddr_in>());
                        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                        if !ip.is_loopback()
                            && !ip.is_unspecified()
                            && !out.contains(&IpAddr::V4(ip))
                        {
                            out.push(IpAddr::V4(ip));
                        }
                    }
                    libc::AF_INET6 => {
                        let sin6 = &*(ifa.ifa_addr.cast::<libc::sockaddr_in6>());
                        let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                        if !ip.is_loopback()
                            && !ip.is_unspecified()
                            && !out.contains(&IpAddr::V6(ip))
                        {
                            out.push(IpAddr::V6(ip));
                        }
                    }
                    _ => {}
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }
    out
}

#[cfg(not(unix))]
fn local_ips() -> Vec<IpAddr> {
    Vec::new()
}

fn hostname() -> String {
    match sysinfo::System::host_name() {
        Ok(h) if !h.trim().is_empty() && h.trim() != "unknown" => h.trim().to_string(),
        _ => "localhost".into(),
    }
}

/// 生成自签证书的 argv。单独暴露出来是为了让测试断言参数：
/// 曲线、有效期、SAN 都是安全属性，拼错了不该靠肉眼审查。
fn selfsigned_spec(cert: &Path, key: &Path, host: &str, san: &str) -> CmdSpec {
    let days = SELF_SIGNED_DAYS.to_string();
    let key = key.to_string_lossy().into_owned();
    let cert = cert.to_string_lossy().into_owned();
    let subj = format!("/CN={host}");
    let addext = format!("subjectAltName={san}");

    CmdSpec::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-sha256",
            "-days",
            days.as_str(),
            "-keyout",
            key.as_str(),
            "-out",
            cert.as_str(),
            "-subj",
            subj.as_str(),
            "-addext",
            addext.as_str(),
        ])
        .timeout(OPENSSL_TIMEOUT)
}

/// 确保 `<data_dir>/tls/selfsigned.crt|key` 存在且可读。
///
/// 已存在（哪怕只有一个）就**不重新生成**：换掉证书会让所有已经信任过旧证书的
/// 用户重新遇到告警。读不了就启动失败，把选择权交还给人。
/// 返回 `(cert, key, 是否本次生成)`。
async fn ensure_selfsigned(
    runner: &dyn CommandRunner,
    cfg: &Config,
) -> Result<(PathBuf, PathBuf, bool), String> {
    let (cert, key) = cfg.selfsigned_paths();
    let dir = cert
        .parent()
        .ok_or_else(|| format!("自签证书路径没有父目录：{}", cert.display()))?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("建 TLS 目录失败（{}）：{e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }

    let cert_exists = cert.exists();
    let key_exists = key.exists();
    if cert_exists || key_exists {
        if !cert_exists {
            return Err(format!(
                "自签证书缺失但私钥存在（{}）。不自动重新生成——删掉私钥后重启才会生成新证书",
                key.display()
            ));
        }
        if !key_exists {
            return Err(format!(
                "自签私钥缺失但证书存在（{}）。不自动重新生成——删掉证书后重启才会生成新证书",
                cert.display()
            ));
        }
        read_nonempty(&cert)?;
        read_nonempty(&key)?;
        return Ok((cert, key, false));
    }

    let host = hostname();
    let san = san_string(&host, &local_ips());
    let spec = selfsigned_spec(&cert, &key, &host, &san);
    let out = runner
        .exec(spec)
        .await
        .map_err(|e| format!("openssl 生成自签证书失败：{e}"))?;
    if !out.success() {
        return Err(format!(
            "openssl 生成自签证书失败（退出码 {}）：{}",
            out.code,
            out.stderr.trim()
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("收紧私钥权限失败（{}）：{e}", key.display()))?;
    }

    // 生成命令退出码为 0 也可能没写出文件（权限、磁盘满）。当场验证。
    read_nonempty(&cert)?;
    read_nonempty(&key)?;
    Ok((cert, key, true))
}

/// 校验证书与私钥是一对。两边的公钥逐字节比较——不解析 ASN.1，不引 crate。
async fn check_pair(runner: &dyn CommandRunner, cert: &Path, key: &Path) -> Result<(), String> {
    read_nonempty(cert)?;
    read_nonempty(key)?;

    let cert_arg = cert.to_string_lossy().into_owned();
    let key_arg = key.to_string_lossy().into_owned();
    let cert_pub = openssl(runner, &["x509", "-pubkey", "-noout", "-in", &cert_arg]).await?;
    let key_pub = openssl(runner, &["pkey", "-pubout", "-in", &key_arg]).await?;

    if cert_pub.trim() != key_pub.trim() {
        return Err(format!(
            "证书与私钥不配对：{} 与 {} 的公钥不一致",
            cert.display(),
            key.display()
        ));
    }
    Ok(())
}

async fn openssl(runner: &dyn CommandRunner, args: &[&str]) -> Result<String, String> {
    let spec = CmdSpec::new("openssl")
        .args(args.iter().copied())
        .timeout(OPENSSL_TIMEOUT);
    let out = runner
        .exec(spec)
        .await
        .map_err(|e| format!("openssl 执行失败：{e}"))?;
    if !out.success() {
        return Err(format!(
            "openssl {} 失败（退出码 {}）：{}",
            args.join(" "),
            out.code,
            out.stderr.trim()
        ));
    }
    Ok(out.stdout)
}

fn read_nonempty(path: &Path) -> Result<Vec<u8>, String> {
    let bytes =
        std::fs::read(path).map_err(|e| format!("读不了证书文件（{}）：{e}", path.display()))?;
    if bytes.is_empty() {
        return Err(format!("证书文件是空的：{}", path.display()));
    }
    Ok(bytes)
}

/// PEM 证书 → DER → SHA-256 → `AA:BB:…`（大写）。
///
/// 指纹用于日志里给人核对「这次连的是不是上次那张证书」。自己算而不是
/// 让 openssl 输出，是为了测试能拿两条独立路径互证。
fn sha256_fingerprint(pem: &[u8]) -> Result<String, String> {
    let der = pem_to_der(pem)?;
    let digest = Sha256::digest(&der);
    Ok(digest
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":"))
}

fn pem_to_der(pem: &[u8]) -> Result<Vec<u8>, String> {
    let text = std::str::from_utf8(pem).map_err(|_| "证书不是 UTF-8 PEM".to_string())?;
    let mut body = String::new();
    let mut inside = false;
    for line in text.lines() {
        let line = line.trim();
        if line == "-----BEGIN CERTIFICATE-----" {
            inside = true;
            continue;
        }
        if line == "-----END CERTIFICATE-----" {
            break;
        }
        if inside {
            body.push_str(line);
        }
    }
    if body.is_empty() {
        return Err("PEM 里没有 CERTIFICATE 块".into());
    }
    b64_decode(&body)
}

fn b64_decode(s: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(s.len() / 4 * 3);
    let mut buf: u64 = 0;
    let mut bits: u32 = 0;

    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return Err(format!("PEM 里有非法 base64 字符：{c:?}")),
        };
        buf = (buf << 6) | u64::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1u64 << bits) - 1;
        }
    }

    if bits > 0 && buf != 0 {
        return Err("PEM base64 尾部有未对齐的位".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(name: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zaobot-tls-{name}-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn openssl_ready() -> bool {
        zaobot_discover::probe::find_binary("openssl").is_some()
    }

    fn selfsigned_cfg(name: &str) -> Config {
        let mut cfg = zaobot_core::config::test_config(name);
        cfg.tls = TlsConfig::SelfSigned;
        cfg.ensure_dirs().unwrap();
        cfg
    }

    #[test]
    fn san_contains_hostname_and_loopbacks() {
        let san = san_string("zaobot.example", &[]);
        assert_eq!(san, "DNS:zaobot.example,IP:127.0.0.1,IP:::1");
    }

    #[test]
    fn san_includes_non_loopback_v4_and_v6() {
        let ips = vec![
            "192.168.1.20".parse().unwrap(),
            "10.0.0.5".parse().unwrap(),
            "127.0.0.1".parse().unwrap(),
            "0.0.0.0".parse().unwrap(),
            "2001:db8::7".parse().unwrap(),
            "fe80::1".parse().unwrap(),
            "::1".parse().unwrap(),
            "::".parse().unwrap(),
        ];
        let san = san_string("host", &ips);
        assert_eq!(
            san,
            "DNS:host,IP:127.0.0.1,IP:192.168.1.20,IP:10.0.0.5,IP:::1,IP:2001:db8::7"
        );
    }

    #[test]
    fn san_falls_back_to_localhost() {
        for host in ["", "   ", "unknown"] {
            assert!(san_string(host, &[]).starts_with("DNS:localhost,"));
        }
        // 同一个 IP 出现两次只写一次
        let ips: Vec<IpAddr> = vec!["8.8.8.8".parse().unwrap(), "8.8.8.8".parse().unwrap()];
        assert_eq!(san_string("h", &ips).matches("IP:8.8.8.8").count(), 1);
    }

    #[test]
    fn selfsigned_argv_pins_ec_and_san() {
        let spec = selfsigned_spec(
            Path::new("/data/tls/selfsigned.crt"),
            Path::new("/data/tls/selfsigned.key"),
            "zaobot.example",
            "DNS:zaobot.example,IP:127.0.0.1",
        );
        assert_eq!(spec.program, "openssl");
        assert!(spec.args.iter().any(|a| a == "req"));
        assert!(spec.args.iter().any(|a| a == "-x509"));
        assert!(spec.args.iter().any(|a| a == "-newkey"));
        assert!(
            spec.args
                .iter()
                .any(|a| a == "ec_paramgen_curve:prime256v1"),
            "必须是 ECDSA P-256"
        );
        assert!(spec.args.iter().any(|a| a == "-nodes"), "自签私钥不能加密");
        assert!(spec.args.iter().any(|a| a == "3650"), "有效期 10 年");
        assert!(spec.args.iter().any(|a| a == "-keyout"));
        assert!(spec.args.iter().any(|a| a == "-out"));
        assert!(spec.args.iter().any(|a| a == "-subj"));
        assert!(spec.args.iter().any(|a| a == "/CN=zaobot.example"));
        assert!(
            spec.args
                .iter()
                .any(|a| a == "subjectAltName=DNS:zaobot.example,IP:127.0.0.1"),
            "SAN 必须原样进 argv"
        );
    }

    #[tokio::test]
    async fn selfsigned_generation_creates_pair() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        let cfg = selfsigned_cfg("gen");
        let (cert, key, generated) = ensure_selfsigned(&SystemRunner::new(), &cfg).await.unwrap();
        assert!(generated);
        assert!(cert.is_file());
        assert!(key.is_file());
        assert!(std::fs::read(&cert).unwrap().len() > 100);
        assert!(std::fs::read(&key).unwrap().len() > 100);
        // 生成的证书能被 openssl 解析，并且 SAN 里确实有主机名与回环
        let cert_arg = cert.to_string_lossy().into_owned();
        let text = openssl(
            &SystemRunner::new(),
            &["x509", "-noout", "-text", "-in", cert_arg.as_str()],
        )
        .await
        .unwrap();
        assert!(text.contains("prime256v1"), "应是 P-256");
        assert!(text.contains("DNS:"));
        assert!(text.contains("IP Address:127.0.0.1"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn selfsigned_key_is_0600() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let cfg = selfsigned_cfg("gen_mode");
        let (_, key, _) = ensure_selfsigned(&SystemRunner::new(), &cfg).await.unwrap();
        let mode = std::fs::metadata(&key).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "私钥必须只有属主可读");
    }

    #[tokio::test]
    async fn existing_selfsigned_is_not_regenerated() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        let cfg = selfsigned_cfg("reuse");
        let runner = SystemRunner::new();
        let (cert, key, first) = ensure_selfsigned(&runner, &cfg).await.unwrap();
        assert!(first);
        let before = (
            std::fs::metadata(&cert).unwrap().modified().unwrap(),
            std::fs::metadata(&key).unwrap().modified().unwrap(),
        );

        let (cert2, key2, second) = ensure_selfsigned(&runner, &cfg).await.unwrap();
        assert!(!second, "已存在时不该重新生成");
        assert_eq!(cert2, cert);
        assert_eq!(key2, key);
        assert_eq!(
            (
                std::fs::metadata(&cert).unwrap().modified().unwrap(),
                std::fs::metadata(&key).unwrap().modified().unwrap()
            ),
            before,
            "文件 mtime 不该变化"
        );
    }

    #[tokio::test]
    async fn broken_selfsigned_state_fails_instead_of_regenerating() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        let cfg = selfsigned_cfg("broken");
        let (cert, _) = cfg.selfsigned_paths();
        std::fs::create_dir_all(&cert).unwrap();
        let err = ensure_selfsigned(&SystemRunner::new(), &cfg)
            .await
            .unwrap_err();
        assert!(err.contains("读不了") || err.contains("缺失"), "{err}");
    }

    #[tokio::test]
    async fn matching_pair_passes() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        let cfg = selfsigned_cfg("pair_ok");
        let (cert, key, _) = ensure_selfsigned(&SystemRunner::new(), &cfg).await.unwrap();
        check_pair(&SystemRunner::new(), &cert, &key)
            .await
            .expect("自己生成的一对必须配对");
    }

    #[tokio::test]
    async fn mismatched_pair_fails() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        let a = selfsigned_cfg("pair_a");
        let b = selfsigned_cfg("pair_b");
        let (cert_a, _, _) = ensure_selfsigned(&SystemRunner::new(), &a).await.unwrap();
        let (_, key_b, _) = ensure_selfsigned(&SystemRunner::new(), &b).await.unwrap();
        let err = check_pair(&SystemRunner::new(), &cert_a, &key_b)
            .await
            .unwrap_err();
        assert!(err.contains("不配对"), "{err}");
    }

    #[tokio::test]
    async fn missing_files_fail_pair_check() {
        let dir = temp_dir("missing");
        let err = check_pair(
            &SystemRunner::new(),
            &dir.join("nope.crt"),
            &dir.join("nope.key"),
        )
        .await
        .unwrap_err();
        assert!(err.contains("读不了"), "{err}");
    }

    #[tokio::test]
    async fn fingerprint_matches_openssl() {
        if !openssl_ready() {
            eprintln!("跳过：没有 openssl");
            return;
        }
        let cfg = selfsigned_cfg("fp");
        let (cert, _, _) = ensure_selfsigned(&SystemRunner::new(), &cfg).await.unwrap();
        let pem = std::fs::read(&cert).unwrap();
        let ours = sha256_fingerprint(&pem).unwrap();

        let cert_arg = cert.to_string_lossy().into_owned();
        let out = openssl(
            &SystemRunner::new(),
            &[
                "x509",
                "-fingerprint",
                "-sha256",
                "-noout",
                "-in",
                cert_arg.as_str(),
            ],
        )
        .await
        .unwrap();
        let expected = out.trim().split_once('=').unwrap().1.to_ascii_uppercase();
        assert_eq!(ours, expected);
        assert_eq!(ours.matches(':').count(), 31, "SHA-256 指纹有 32 段");
    }

    #[tokio::test]
    async fn prepare_off_touches_nothing() {
        let cfg = zaobot_core::config::test_config("prepare_off");
        let prepared = prepare(&cfg).await.unwrap();
        assert!(prepared.is_none());
        assert!(!cfg.data_dir.join("tls").exists(), "Off 不该建 tls 目录");
    }

    #[test]
    fn b64_roundtrip_shape() {
        // "hello" = aGVsbG8=
        assert_eq!(b64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(b64_decode("aGVs\nbG8=").unwrap(), b"hello");
        assert!(b64_decode("a$b").is_err());
        assert!(b64_decode("aGVsbG9").is_err(), "尾部残留位必须拒绝");
    }
}
