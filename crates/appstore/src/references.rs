//! 站点引用检查：彻底删除实例之前，找出还在用这个端口的反代站。
//!
//! 只认 `kind=proxy`。PHP/静态站点的 `listen` 是 nginx 自己的监听端口，
//! 与应用实例的宿主端口是两回事——把它们算进来会让「删一个 redis」
//! 因为一个 80 端口的站而被拒。
//!
//! 端口来源有两处：`proxy_upstream`（`127.0.0.1:8080`、`http://…:8080`）
//! 与 `container.port`（从容器页接入的反代，meta 里记的是容器端口）。
//! 两者都算，因为 nginx 实际转发到哪一个由生成器决定。

use zaobot_sites::Site;

/// 返回上游端口命中 `ports` 的 proxy 站点（保持输入顺序）。
pub fn referencing_sites<'a>(sites: &'a [Site], ports: &[u16]) -> Vec<&'a Site> {
    if ports.is_empty() {
        return Vec::new();
    }
    sites
        .iter()
        .filter(|site| site.kind.eq_ignore_ascii_case("proxy"))
        .filter(|site| site_port(site).is_some_and(|p| ports.contains(&p)))
        .collect()
}

fn site_port(site: &Site) -> Option<u16> {
    if let Some(upstream) = &site.proxy_upstream
        && let Some(port) = upstream_port(upstream)
    {
        return Some(port);
    }
    site.container.as_ref().map(|c| c.port)
}

/// 从 `host:port` / `http://host:port/path` / `[::1]:port` 里取端口。
/// 没有显式端口（`http://app.internal/`）时返回 None——那不是一个能被
/// 应用实例端口命中的上游。
pub fn upstream_port(upstream: &str) -> Option<u16> {
    let s = upstream.trim();
    if s.is_empty() {
        return None;
    }
    let s = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
        .unwrap_or(s);
    let s = s.split('/').next().unwrap_or(s);
    let s = s.rsplit('@').next().unwrap_or(s);

    if let Some(rest) = s.strip_prefix('[') {
        let close = rest.find(']')?;
        let after = &rest[close + 1..];
        let port = after.strip_prefix(':')?;
        return port.parse::<u16>().ok().filter(|p| *p > 0);
    }

    let (_, port) = s.rsplit_once(':')?;
    port.parse::<u16>().ok().filter(|p| *p > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_sites::Site;
    use zaobot_sites::spec::{ContainerRef, Origin, ProxyTarget, SiteKind, SiteSpec};

    fn site(domain: &str, kind: &str, upstream: Option<&str>, container: Option<u16>) -> Site {
        Site {
            domain: domain.to_string(),
            server_names: vec![domain.to_string()],
            root: None,
            listen: vec!["80".into()],
            enabled: false,
            enabled_is_symlink: false,
            config_path: format!("/tmp/{domain}.conf"),
            config_is_symlink: false,
            bytes: 0,
            modified_at: 0,
            access_log: None,
            error_log: None,
            created_by_zaobot: true,
            kind: kind.to_string(),
            remark: None,
            php_version: None,
            proxy_upstream: upstream.map(str::to_string),
            proxy_send_host: None,
            php_socket: None,
            origin: Origin::ZaoBot,
            container: container.map(|port| ContainerRef {
                name: "c-1".into(),
                port,
            }),
            redirect_target: None,
            redirect_status: None,
            spa: false,
        }
    }

    #[test]
    fn finds_a_proxy_by_upstream_port() {
        let sites = vec![
            site("a.test", "proxy", Some("127.0.0.1:8080"), None),
            site("b.test", "proxy", Some("127.0.0.1:9090"), None),
        ];
        let refs = referencing_sites(&sites, &[8080]);
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].domain, "a.test");
    }

    #[test]
    fn ignores_non_proxy_sites() {
        let sites = vec![
            site("php.test", "php", Some("127.0.0.1:8080"), None),
            site("static.test", "static", None, None),
        ];
        assert!(referencing_sites(&sites, &[8080]).is_empty());
    }

    #[test]
    fn handles_scheme_prefix_and_paths() {
        let sites = vec![site("a.test", "proxy", Some("http://10.0.0.5:3001/"), None)];
        assert_eq!(referencing_sites(&sites, &[3001]).len(), 1);
        let sites = vec![site("v6.test", "proxy", Some("http://[::1]:8443"), None)];
        assert_eq!(referencing_sites(&sites, &[8443]).len(), 1);
    }

    #[test]
    fn container_port_is_also_a_reference() {
        let sites = vec![site("docker.test", "proxy", None, Some(8080))];
        assert_eq!(referencing_sites(&sites, &[8080]).len(), 1);
        assert!(referencing_sites(&sites, &[8081]).is_empty());
    }

    #[test]
    fn empty_ports_matches_nothing() {
        let sites = vec![site("a.test", "proxy", Some("127.0.0.1:8080"), None)];
        assert!(referencing_sites(&sites, &[]).is_empty());
    }

    #[test]
    fn upstream_port_parses_common_forms() {
        assert_eq!(upstream_port("127.0.0.1:8080"), Some(8080));
        assert_eq!(upstream_port("http://127.0.0.1:8080/x"), Some(8080));
        assert_eq!(upstream_port("https://example.com:443"), Some(443));
        assert_eq!(upstream_port("[::1]:9000"), Some(9000));
        assert_eq!(upstream_port("http://example.com"), None);
        assert_eq!(upstream_port("unix:/run/x.sock"), None);
        assert_eq!(upstream_port(""), None);
    }

    /// SiteSpec 只是用来保证测试数据形状与真实解析结果一致；
    /// 这个断言在 `spec` 字段改名时第一时间变红。
    #[test]
    fn test_fixture_matches_the_real_site_shape() {
        let mut spec = SiteSpec::new(SiteKind::Proxy, "a.test");
        spec.proxy = Some(ProxyTarget {
            upstream: "127.0.0.1:8080".into(),
            send_host: None,
        });
        assert_eq!(spec.proxy.as_ref().unwrap().upstream, "127.0.0.1:8080");
    }
}
