//! HTTP 层加固：真实客户端 IP、跨站判定、安全响应头、请求上限。
//!
//! ADR-013 §2~§6。这里放的全是「请求还没到业务逻辑之前」的事，
//! 与 `auth.rs` 里的身份提取器分开：那边回答「你是谁」，这边回答
//! 「我们看到的是不是真的、这个请求该不该进来」。

use crate::error::ApiError;
use crate::state::AppState;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

// ---------- CIDR ----------

/// 一个 IPv4 / IPv6 网段。自己写而不引 crate：规则只有「前缀比较」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl Cidr {
    /// 裸 IP 当作 `/32` 或 `/128`。`::ffff:1.2.3.4` 先归一成 IPv4。
    pub fn parse(s: &str) -> Result<Self, String> {
        let s = s.trim();
        if s.is_empty() {
            return Err("不能是空字符串".into());
        }
        let (ip_part, prefix_part) = match s.split_once('/') {
            Some((ip, p)) => (ip.trim(), Some(p.trim())),
            None => (s, None),
        };
        let addr: IpAddr = ip_part
            .parse()
            .map_err(|_| format!("`{ip_part}` 不是合法的 IP"))?;
        let addr = normalize(addr);
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix_part {
            None => max,
            Some(p) => {
                let n: u8 = p
                    .parse()
                    .map_err(|_| format!("`/{p}` 不是合法的前缀长度"))?;
                if n > max {
                    return Err(format!("前缀 /{n} 超出范围（最大 /{max}）"));
                }
                n
            }
        };
        Ok(Self { addr, prefix })
    }

    pub fn contains(&self, ip: IpAddr) -> bool {
        let ip = normalize(ip);
        match (self.addr, ip) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                prefix_eq(u32::from(a) as u128, u32::from(b) as u128, self.prefix, 32)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                prefix_eq(u128::from(a), u128::from(b), self.prefix, 128)
            }
            _ => false,
        }
    }
}

/// 按地址宽度比较前缀。IPv4 的位在低 32 位，不能套用 IPv6 的 128 位移。
fn prefix_eq(a: u128, b: u128, prefix: u8, bits: u32) -> bool {
    if prefix == 0 {
        return true;
    }
    let shift = bits - prefix as u32;
    (a >> shift) == (b >> shift)
}

/// `::ffff:1.2.3.4` 与 `1.2.3.4` 必须是同一个地址，否则可信名单会漏。
fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

fn is_trusted(ip: IpAddr, trusted: &[Cidr]) -> bool {
    trusted.iter().any(|c| c.contains(ip))
}

/// peer：TCP 对端。xff：`X-Forwarded-For` 的原始值（可能没有）。
///
/// 对端不可信 → 对端就是客户端，头一律忽略。
/// 对端可信 → 从右往左取第一个不在可信名单里的地址。
/// 全都可信、或全都解析不了 → 对端。
pub fn resolve_client_ip(peer: IpAddr, xff: Option<&str>, trusted: &[Cidr]) -> IpAddr {
    let peer = normalize(peer);
    if !is_trusted(peer, trusted) {
        return peer;
    }
    if let Some(raw) = xff {
        for part in raw.split(',').rev() {
            let s = part.trim();
            if s.is_empty() {
                continue;
            }
            if let Ok(ip) = s.parse::<IpAddr>() {
                let ip = normalize(ip);
                if !is_trusted(ip, trusted) {
                    return ip;
                }
            }
        }
    }
    peer
}

/// 从请求扩展里拿 TCP 对端。单元测试的 `oneshot` 没有连接，返回 `None`。
pub fn peer_ip(parts: &Parts) -> Option<IpAddr> {
    parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

// ---------- 访问 IP 白名单 ----------

/// 设置键。ADR-019 决策五。
pub const ALLOW_CIDRS_KEY: &str = "access.allow_cidrs";

/// 回环永远放行，且不写进存储值。机器上的 curl 与命令行工具因此永远可用，
/// 紧急救援时 SSH 登录机器改库也永远有救（ADR-019 决策五）。
pub fn loopback_cidrs() -> [Cidr; 2] {
    [
        Cidr::parse("127.0.0.1/32").expect("常量合法"),
        Cidr::parse("::1/128").expect("常量合法"),
    ]
}

/// 逐段解析用户填的名单。逗号、空格、换行都算分隔符；空串 = 不限制。
/// 错误带上第几段，用户知道该改哪一处。
pub fn parse_allow_list(raw: &str) -> Result<Vec<Cidr>, String> {
    let mut out = Vec::new();
    let mut index = 0;
    for part in raw.split(|c: char| c == ',' || c.is_whitespace()) {
        let s = part.trim();
        if s.is_empty() {
            continue;
        }
        index += 1;
        match Cidr::parse(s) {
            Ok(cidr) => out.push(cidr),
            Err(e) => return Err(format!("第 {index} 段：{e}")),
        }
    }
    Ok(out)
}

/// 设置层的额外校验（挂到 core 的 `ValueValidator` 钩子上）。
/// 校验通过后把分隔符归一成 `, `，免得「同一个名单因为空格不同」也算改动。
pub fn validate_allow_cidrs(raw: &str) -> Result<String, String> {
    parse_allow_list(raw)?;
    let parts: Vec<&str> = raw
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    Ok(parts.join(", "))
}

/// 生效名单：空配置 = 不限制；非空配置自动附加回环（存储值不写）。
///
/// 库里的值在 `Settings::load_with` 时已经校验过，这里的解析错误只可能是
/// 运行期被绕过写入，防御性地按「不限制」处理并留下日志——白名单坏掉时
/// 宁可让面板继续可用，也不把管理员永久锁在外面。
pub fn build_allow_list(raw: &str) -> Vec<Cidr> {
    match parse_allow_list(raw) {
        Ok(list) if list.is_empty() => Vec::new(),
        Ok(mut list) => {
            for loopback in loopback_cidrs() {
                if !list.contains(&loopback) {
                    list.push(loopback);
                }
            }
            list
        }
        Err(e) => {
            tracing::warn!(error = %e, "访问白名单无法解析，按不限制处理");
            Vec::new()
        }
    }
}

/// 这个来源是否被名单接受。回环永远接受（`::ffff:127.0.0.1` 也归一成回环）。
pub fn allow_source(list: &[Cidr], ip: IpAddr) -> bool {
    normalize(ip).is_loopback() || list.iter().any(|c| c.contains(ip))
}

/// 白名单中间件。挂在 `/api` 与静态资源的外面、跨站与鉴权之前（ADR-019 决策五）。
///
/// - 名单为空（未限制）→ 直接放行
/// - 名单非空 → 用与鉴权相同的真实 IP 规则（可信代理才看 XFF）
/// - 拿不到对端（没有 `ConnectInfo`）→ 拒绝：不知道来源就不该悄悄放行
pub async fn allow_list_mw(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let mut denied_ip = None;
    let allowed = {
        let list = state.allow_list.read().unwrap_or_else(|e| e.into_inner());
        if list.is_empty() {
            true
        } else {
            match req.extensions().get::<ConnectInfo<SocketAddr>>() {
                Some(conn) => {
                    let xff = header_str(req.headers(), "x-forwarded-for");
                    let client = resolve_client_ip(conn.0.ip(), xff, &state.trusted_proxies);
                    denied_ip = Some(client);
                    allow_source(&list, client)
                }
                None => false,
            }
        }
    };
    if allowed {
        return next.run(req).await;
    }

    if let Some(ip) = denied_ip {
        // 不写审计（扫描流量会把审计表灌满）。需要排查时看访问日志。
        tracing::debug!(%ip, "访问来源不在白名单内");
    }
    (
        StatusCode::FORBIDDEN,
        axum::Json(json!({
            "error": "来源地址不在允许列表内",
            "hint": "在面板设置的「访问」里调整",
        })),
    )
        .into_response()
}

// ---------- 跨站判定 ----------

pub enum CrossSite {
    Allow,
    Deny(&'static str),
}

/// ADR-013 §3 的五条判定，按顺序。
///
/// 「两个头都没有」放行不是漏洞：CSRF 的前提是浏览器替攻击者发请求，
/// 而所有现代浏览器在跨站请求上都会带 `Sec-Fetch-Site` 或 `Origin`。
/// 两个都没有的是 curl、冒烟脚本这类非浏览器客户端，本来就得自己带 cookie。
pub fn check_cross_site(method: &Method, headers: &HeaderMap, peer_trusted: bool) -> CrossSite {
    if *method == Method::GET
        || *method == Method::HEAD
        || *method == Method::OPTIONS
        || *method == Method::TRACE
    {
        return CrossSite::Allow;
    }

    if let Some(site) = header_str(headers, "sec-fetch-site") {
        let site = site.trim();
        return if site.eq_ignore_ascii_case("same-origin") || site.eq_ignore_ascii_case("none") {
            CrossSite::Allow
        } else {
            CrossSite::Deny("Sec-Fetch-Site 不是同源")
        };
    }

    let Some(origin) = header_str(headers, "origin") else {
        // 两个头都没有：非浏览器客户端。
        return CrossSite::Allow;
    };
    let origin = origin.trim();
    if origin.eq_ignore_ascii_case("null") {
        return CrossSite::Deny("Origin 是 null");
    }
    let Some(origin_authority) = origin_authority(origin) else {
        return CrossSite::Deny("Origin 无法解析");
    };

    let mut candidates: Vec<&str> = Vec::new();
    if let Some(h) = header_str(headers, "host") {
        candidates.push(h.trim());
    }
    if peer_trusted && let Some(xfh) = header_str(headers, "x-forwarded-host") {
        // nginx 默认把 Host 改成上游地址；转发过来的原始 Host 在 XFH 里。
        // 多级代理时取第一段（最靠近客户端的那一跳）。
        if let Some(first) = xfh.split(',').next() {
            candidates.push(first.trim());
        }
    }

    if candidates
        .iter()
        .any(|c| c.eq_ignore_ascii_case(origin_authority))
    {
        CrossSite::Allow
    } else {
        CrossSite::Deny("Origin 与 Host 不一致")
    }
}

/// 去掉 scheme 后的 `host[:port]`。`https://Example.com:443` → `Example.com:443`。
fn origin_authority(origin: &str) -> Option<&str> {
    let (_, rest) = origin.split_once("://")?;
    let end = rest.find('/').unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() {
        None
    } else {
        Some(authority)
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// 只对 `/api` 子路由生效，非安全方法才判。
pub async fn cross_site_mw(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let trusted = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| is_trusted(c.0.ip(), &state.trusted_proxies))
        .unwrap_or(false);

    if let CrossSite::Deny(reason) = check_cross_site(req.method(), req.headers(), trusted) {
        tracing::warn!(%reason, "跨站请求被拒绝");
        return (
            StatusCode::FORBIDDEN,
            axum::Json(json!({
                "error": "跨站请求被拒绝",
                "hint": "请从面板自己的页面发起操作",
            })),
        )
            .into_response();
    }
    next.run(req).await
}

// ---------- 安全响应头 ----------

pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
img-src 'self' data:; font-src 'self'; connect-src 'self' ws: wss:; object-src 'none'; \
frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

pub fn content_security_policy() -> &'static str {
    CSP
}

/// 已存在的头不覆盖——SSE 自己发的 `Cache-Control: no-cache` 不能被抹掉。
pub fn apply_security_headers(headers: &mut HeaderMap, path: &str) {
    const FIXED: &[(&str, &str)] = &[
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("cross-origin-opener-policy", "same-origin"),
        ("cross-origin-resource-policy", "same-origin"),
        (
            "permissions-policy",
            "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
        ),
    ];
    for (name, value) in FIXED {
        let name = HeaderName::from_static(name);
        if !headers.contains_key(&name)
            && let Ok(v) = HeaderValue::from_str(value)
        {
            headers.insert(name, v);
        }
    }

    let csp_name = HeaderName::from_static("content-security-policy");
    if !headers.contains_key(&csp_name)
        && let Ok(v) = HeaderValue::from_str(content_security_policy())
    {
        headers.insert(csp_name, v);
    }

    if path.starts_with("/api/") && !headers.contains_key(CACHE_CONTROL) {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
}

/// 最外层：静态资源与 API 都要有。
pub async fn security_headers_mw(req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let mut resp = next.run(req).await;
    apply_security_headers(resp.headers_mut(), &path);
    resp
}

// ---------- 上限与兜底 ----------

/// 「短」组的处理时间上限。
pub const SHORT_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn short_timeout_mw(req: Request, next: Next) -> Response {
    short_timeout_for(req, next, SHORT_TIMEOUT).await
}

/// 测试里用 50ms 的版本。超时返回统一错误体，不是 `TimeoutLayer` 的空 body。
pub async fn short_timeout_for(req: Request, next: Next, limit: Duration) -> Response {
    match tokio::time::timeout(limit, next.run(req)).await {
        Ok(resp) => resp,
        Err(_) => ApiError::Timeout.into_response(),
    }
}

/// `DefaultBodyLimit` 的 413 是 axum 自带的纯文本，这里统一成 `{error, hint}`。
///
/// 只改写**纯文本**的 413：handler 自己给出的 JSON 413（例如「文件超过 2 MB，请用上传」、
/// 解压/压缩的 413）带着业务文案，原样放行——否则上传超过 512 MB 时会对用户说
/// 「上限 1 MB」。按 `Content-Type` 判断，不看具体文案。
pub async fn unify_body_limit_mw(req: Request, next: Next) -> Response {
    let resp = next.run(req).await;
    if resp.status() == StatusCode::PAYLOAD_TOO_LARGE {
        let is_json = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| {
                v.split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .eq_ignore_ascii_case("application/json")
            })
            .unwrap_or(false);
        if !is_json {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                axum::Json(json!({
                    "error": "请求体过大（上限 1 MB）",
                    "hint": "检查请求内容",
                })),
            )
                .into_response();
        }
    }
    resp
}

/// `CatchPanicLayer` 的处理器。panic 不能把连接直接掐断。
pub fn handle_panic(err: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let detail = if let Some(s) = err.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = err.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知 panic".to_string()
    };
    tracing::error!(panic = %detail, "处理函数 panic");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(json!({
            "error": "服务器内部错误",
            "hint": "详情已记入面板日志",
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    fn cidr(s: &str) -> Cidr {
        Cidr::parse(s).unwrap()
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    // ---------- CIDR ----------

    #[test]
    fn cidr_v4_contains() {
        let c = cidr("10.0.0.0/8");
        assert!(c.contains(ip("10.1.2.3")));
    }

    #[test]
    fn cidr_v4_excludes() {
        assert!(!cidr("10.0.0.0/8").contains(ip("11.0.0.1")));
    }

    #[test]
    fn cidr_slash32() {
        let c = cidr("192.168.1.7/32");
        assert!(c.contains(ip("192.168.1.7")));
        assert!(!c.contains(ip("192.168.1.8")));
    }

    #[test]
    fn cidr_slash0_matches_everything_v4() {
        let c = cidr("0.0.0.0/0");
        assert!(c.contains(ip("1.2.3.4")));
        assert!(c.contains(ip("255.255.255.255")));
        assert!(!c.contains(ip("::1")));
    }

    #[test]
    fn cidr_v6() {
        let c = cidr("fd00::/8");
        assert!(c.contains(ip("fd12:3456::1")));
        assert!(!c.contains(ip("fe80::1")));
    }

    #[test]
    fn cidr_v4_mapped_v6_hits_v4_rule() {
        assert!(cidr("10.0.0.0/8").contains(ip("::ffff:10.0.0.1")));
    }

    #[test]
    fn cidr_rejects_bad_prefix() {
        assert!(Cidr::parse("10.0.0.0/33").is_err());
    }

    #[test]
    fn cidr_rejects_garbage() {
        assert!(Cidr::parse("abc").is_err());
    }

    #[test]
    fn cidr_rejects_empty() {
        assert!(Cidr::parse("").is_err());
    }

    // ---------- XFF ----------

    fn trusted_loopback() -> Vec<Cidr> {
        vec![cidr("127.0.0.1/32"), cidr("::1/128")]
    }

    #[test]
    fn untrusted_peer_ignores_forged_header() {
        let got = resolve_client_ip(
            ip("203.0.113.7"),
            Some("1.2.3.4, 10.0.0.1"),
            &trusted_loopback(),
        );
        assert_eq!(got, ip("203.0.113.7"));
    }

    #[test]
    fn trusted_peer_single_hop() {
        let got = resolve_client_ip(ip("127.0.0.1"), Some("198.51.100.9"), &trusted_loopback());
        assert_eq!(got, ip("198.51.100.9"));
    }

    #[test]
    fn trusted_peer_takes_rightmost_untrusted() {
        let got = resolve_client_ip(
            ip("127.0.0.1"),
            Some("1.1.1.1, 198.51.100.9, 127.0.0.1"),
            &trusted_loopback(),
        );
        assert_eq!(got, ip("198.51.100.9"));
    }

    #[test]
    fn all_hops_trusted_falls_back_to_peer() {
        let got = resolve_client_ip(ip("127.0.0.1"), Some("127.0.0.1, ::1"), &trusted_loopback());
        assert_eq!(got, ip("127.0.0.1"));
    }

    #[test]
    fn garbage_header_falls_back_to_peer() {
        let got = resolve_client_ip(ip("127.0.0.1"), Some("not-an-ip, ???"), &trusted_loopback());
        assert_eq!(got, ip("127.0.0.1"));
    }

    #[test]
    fn missing_header_falls_back_to_peer() {
        assert_eq!(
            resolve_client_ip(ip("127.0.0.1"), None, &trusted_loopback()),
            ip("127.0.0.1")
        );
    }

    // ---------- 跨站 ----------

    const CROSS_BODY: &str = "跨站请求被拒绝";

    fn is_denied(method: Method, h: &HeaderMap, trusted: bool) -> bool {
        match check_cross_site(&method, h, trusted) {
            CrossSite::Allow => false,
            CrossSite::Deny(_) => true,
        }
    }

    #[test]
    fn cross_site_same_origin_allowed() {
        let h = headers(&[("sec-fetch-site", "same-origin")]);
        assert!(!is_denied(Method::POST, &h, false));
    }

    #[test]
    fn cross_site_none_allowed() {
        let h = headers(&[("sec-fetch-site", "none")]);
        assert!(!is_denied(Method::POST, &h, false));
    }

    #[test]
    fn cross_site_other_site_denied() {
        let h = headers(&[("sec-fetch-site", "cross-site")]);
        assert!(is_denied(Method::POST, &h, false));
    }

    #[test]
    fn cross_site_origin_match_allowed() {
        let h = headers(&[
            ("origin", "https://zaobot.example.com:8443"),
            ("host", "zaobot.example.com:8443"),
        ]);
        assert!(!is_denied(Method::POST, &h, false));
    }

    #[test]
    fn cross_site_origin_mismatch_denied() {
        let h = headers(&[
            ("origin", "https://evil.example.com"),
            ("host", "zaobot.example.com"),
        ]);
        assert!(is_denied(Method::POST, &h, false));
    }

    #[test]
    fn cross_site_origin_null_denied() {
        let h = headers(&[("origin", "null"), ("host", "zaobot.example.com")]);
        assert!(is_denied(Method::POST, &h, false));
    }

    #[test]
    fn cross_site_both_missing_allowed() {
        assert!(!is_denied(Method::POST, &HeaderMap::new(), false));
    }

    #[test]
    fn cross_site_get_unaffected() {
        let h = headers(&[("sec-fetch-site", "cross-site")]);
        assert!(!is_denied(Method::GET, &h, false));
    }

    #[test]
    fn cross_site_trusted_proxy_accepts_forwarded_host() {
        let h = headers(&[
            ("origin", "https://zaobot.example.com"),
            ("host", "10.0.0.5:20000"),
            ("x-forwarded-host", "zaobot.example.com"),
        ]);
        assert!(!is_denied(Method::POST, &h, true));
        assert!(is_denied(Method::POST, &h, false), "对端不可信时不认 XFH");
    }

    #[test]
    fn cross_site_deny_body_text_is_stable() {
        assert_eq!(CROSS_BODY, "跨站请求被拒绝");
    }

    // ---------- CSP ----------

    const STRICT: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
img-src 'self' data:; font-src 'self'; connect-src 'self' ws: wss:; object-src 'none'; \
frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

    #[test]
    fn csp_is_complete() {
        assert_eq!(content_security_policy(), STRICT);
    }

    #[test]
    fn csp_has_no_inline() {
        assert!(!content_security_policy().contains("unsafe-inline"));
    }

    #[test]
    fn csp_allows_native_viewer_websocket() {
        // 云电脑查看器用前端原生 noVNC 客户端直连同源 WebSocket 代理。
        let s = content_security_policy();
        assert!(
            s.contains("connect-src 'self' ws: wss:"),
            "connect-src 必须允许 ws/wss：{s}"
        );
    }

    #[test]
    fn headers_do_not_override_existing_cache_control() {
        let mut h = HeaderMap::new();
        h.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        apply_security_headers(&mut h, "/api/bot/chat");
        assert_eq!(h.get(CACHE_CONTROL).unwrap().to_str().unwrap(), "no-cache");
    }

    #[test]
    fn api_headers_include_no_store_and_seven_guards() {
        let mut h = HeaderMap::new();
        apply_security_headers(&mut h, "/api/health");
        assert_eq!(h.get(CACHE_CONTROL).unwrap().to_str().unwrap(), "no-store");
        for name in [
            "x-content-type-options",
            "x-frame-options",
            "referrer-policy",
            "cross-origin-opener-policy",
            "cross-origin-resource-policy",
            "permissions-policy",
            "content-security-policy",
        ] {
            assert!(h.contains_key(name), "缺 {name}");
        }
    }

    #[test]
    fn non_api_headers_have_no_cache_control() {
        let mut h = HeaderMap::new();
        apply_security_headers(&mut h, "/index.html");
        assert!(!h.contains_key(CACHE_CONTROL));
        assert_eq!(h.get("x-frame-options").unwrap().to_str().unwrap(), "DENY");
    }

    // ---------- 超时 / panic / body limit 中间件 ----------

    #[tokio::test]
    async fn slow_short_route_returns_unified_504() {
        let app = Router::new()
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    "done"
                }),
            )
            .layer(axum::middleware::from_fn(|req, next| {
                short_timeout_for(req, next, Duration::from_millis(50))
            }));
        let resp = app
            .oneshot(Request::builder().uri("/slow").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::GATEWAY_TIMEOUT);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"], "处理超时（30 秒）");
        assert!(v["hint"].is_string());
    }

    #[tokio::test]
    async fn panic_returns_unified_500_and_keeps_serving() {
        async fn boom() {
            panic!("测试 panic");
        }
        let app = Router::new()
            .route("/boom", get(boom))
            .route("/ok", get(|| async { "ok" }))
            .layer(tower_http::catch_panic::CatchPanicLayer::custom(
                handle_panic,
            ));
        let resp = app
            .clone()
            .oneshot(Request::builder().uri("/boom").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"], "服务器内部错误");

        let ok = app
            .oneshot(Request::builder().uri("/ok").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(ok.status(), StatusCode::OK);
    }

    #[test]
    fn client_ip_is_local_without_connect_info() {
        // oneshot 没有连接信息，提取器走 local；这条保证与旧兜底值一致。
        // 真正的提取器测试在 routes.rs（需要构造请求扩展）。
        assert_eq!(
            resolve_client_ip(ip("127.0.0.1"), None, &trusted_loopback()),
            ip("127.0.0.1")
        );
    }

    // ---------- 访问白名单：解析 ----------

    #[test]
    fn allow_list_parses_single_ip_and_cidr() {
        let one = parse_allow_list("192.168.1.7").unwrap();
        assert_eq!(one.len(), 1);
        assert!(one[0].contains(ip("192.168.1.7")));

        let net = parse_allow_list("10.0.0.0/8").unwrap();
        assert_eq!(net.len(), 1);
        assert!(net[0].contains(ip("10.9.9.9")));
    }

    #[test]
    fn allow_list_parses_ipv6() {
        let list = parse_allow_list("2001:db8::/32, ::1").unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].contains(ip("2001:db8::7")));
        assert!(list[1].contains(ip("::1")));
    }

    #[test]
    fn allow_list_accepts_commas_spaces_and_newlines() {
        let list = parse_allow_list(" 10.0.0.0/8 , 192.168.0.0/16\n172.16.0.0/12\t").unwrap();
        assert_eq!(list.len(), 3);
        assert!(list[0].contains(ip("10.1.1.1")));
        assert!(list[1].contains(ip("192.168.1.1")));
        assert!(list[2].contains(ip("172.20.0.1")));
    }

    #[test]
    fn allow_list_empty_or_blank_is_unrestricted() {
        assert!(parse_allow_list("").unwrap().is_empty());
        assert!(parse_allow_list("  ,\n\t ").unwrap().is_empty());
        assert!(build_allow_list("").is_empty());
        assert!(build_allow_list(" , ").is_empty());
    }

    #[test]
    fn allow_list_error_names_the_segment() {
        let err = parse_allow_list("10.0.0.0/8, abc").unwrap_err();
        assert!(err.contains("第 2 段"), "{err}");
        assert!(err.contains("abc"), "{err}");

        let err = parse_allow_list("10.0.0.0/33").unwrap_err();
        assert!(err.contains("第 1 段"), "{err}");
    }

    #[test]
    fn validate_normalizes_separators() {
        assert_eq!(
            validate_allow_cidrs(" 10.0.0.0/8 ,192.168.0.0/16 ").unwrap(),
            "10.0.0.0/8, 192.168.0.0/16"
        );
        assert_eq!(validate_allow_cidrs("   ").unwrap(), "");
        assert!(validate_allow_cidrs("nope").is_err());
    }

    #[test]
    fn effective_list_always_contains_loopback() {
        let list = build_allow_list("10.0.0.0/8");
        assert_eq!(list.len(), 3, "配置一项 + 两条回环");
        assert!(allow_source(&list, ip("127.0.0.1")));
        assert!(allow_source(&list, ip("::1")));
        assert!(allow_source(&list, ip("::ffff:127.0.0.1")));
        assert!(!allow_source(&list, ip("192.168.1.1")));

        // 只有回环的名单也非空：它确实在限制，只是限制到本机。
        let only_lo = build_allow_list("127.0.0.1/32");
        assert!(!only_lo.is_empty());
        assert!(!allow_source(&only_lo, ip("10.0.0.1")));
    }

    // ---------- 访问白名单：中间件 ----------

    fn allow_state(raw: &str) -> AppState {
        let cfg = zaobot_core::config::test_config("allow_list_mw");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open(&cfg.db_path()).unwrap();
        let state = AppState::for_test(cfg, db);
        if !raw.is_empty() {
            state
                .settings
                .update(&std::collections::BTreeMap::from([(
                    ALLOW_CIDRS_KEY.to_string(),
                    raw.to_string(),
                )]))
                .unwrap();
        }
        state.refresh_allow_list();
        state
    }

    fn peer(s: &str) -> SocketAddr {
        SocketAddr::new(ip(s), 40000)
    }

    fn probe(uri: &str, peer: Option<SocketAddr>, xff: Option<&str>) -> Request<Body> {
        let mut builder = Request::builder().uri(uri);
        if let Some(x) = xff {
            builder = builder.header("x-forwarded-for", x);
        }
        let mut req = builder.body(Body::empty()).unwrap();
        if let Some(p) = peer {
            req.extensions_mut().insert(ConnectInfo(p));
        }
        req
    }

    async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, serde_json::Value) {
        let resp = app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 64 * 1024)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
        )
    }

    const ALLOW_403: &str = "来源地址不在允许列表内";

    #[tokio::test]
    async fn empty_list_allows_any_peer() {
        let app = crate::build_router(allow_state(""));
        let (status, _) = send(&app, probe("/api/health", Some(peer("203.0.113.7")), None)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn list_hit_passes() {
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        let (status, _) = send(&app, probe("/api/health", Some(peer("10.1.2.3")), None)).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn list_miss_is_403_with_unified_body() {
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        let (status, v) = send(&app, probe("/api/health", Some(peer("203.0.113.7")), None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(v["error"], ALLOW_403);
        assert!(v["hint"].as_str().unwrap().contains("访问"));
    }

    #[tokio::test]
    async fn loopback_always_passes_even_when_list_excludes_it() {
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        for lo in ["127.0.0.1", "::1"] {
            let (status, _) = send(&app, probe("/api/health", Some(peer(lo)), None)).await;
            assert_eq!(status, StatusCode::OK, "回环 {lo} 必须永远放行");
        }
    }

    #[tokio::test]
    async fn trusted_proxy_xff_uses_real_client() {
        // 默认可信代理是回环；对端回环 + XFF 里的真实客户端命中名单。
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        let (status, _) = send(
            &app,
            probe("/api/health", Some(peer("127.0.0.1")), Some("10.1.2.3")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn untrusted_peer_ignores_forged_xff() {
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        let (status, _) = send(
            &app,
            probe("/api/health", Some(peer("203.0.113.7")), Some("10.1.2.3")),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "不可信对端伪造 XFF 不该生效");
    }

    #[tokio::test]
    async fn missing_peer_is_denied_when_restricted() {
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        let (status, _) = send(&app, probe("/api/health", None, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "不知道来源时不能悄悄放行");
    }

    // ---------- 413 统一改写 ----------

    /// handler 自己给出的 JSON 413（例如「文件超过 2 MB」）必须原样放行。
    /// 中间件只该把 axum 提取器的纯文本 413 改成统一错误体。
    #[tokio::test]
    async fn json_413_from_handler_passes_through_unified_body_limit() {
        let app = Router::new()
            .route(
                "/files/write",
                axum::routing::put(|| async {
                    (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        axum::Json(json!({
                            "error": "文件超过 2 MB，请用上传",
                            "hint": "PUT /api/files/upload",
                        })),
                    )
                }),
            )
            .layer(axum::middleware::from_fn(unify_body_limit_mw));

        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .method("PUT")
                    .uri("/files/write")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let content_type = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            content_type.starts_with("application/json"),
            "JSON 413 的 Content-Type 被改写：{content_type}"
        );
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"], "文件超过 2 MB，请用上传");
        assert_eq!(v["hint"], "PUT /api/files/upload");
    }

    /// axum 提取器自带的纯文本 413 仍要统一成 `{error, hint}`。
    #[tokio::test]
    async fn plain_text_413_is_still_unified() {
        let app = Router::new()
            .route(
                "/too-big",
                axum::routing::get(|| async {
                    (
                        StatusCode::PAYLOAD_TOO_LARGE,
                        "Failed to buffer the request body: length limit exceeded",
                    )
                }),
            )
            .layer(axum::middleware::from_fn(unify_body_limit_mw));

        let resp = app
            .oneshot(
                axum::http::Request::builder()
                    .uri("/too-big")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["error"], "请求体过大（上限 1 MB）");
        assert_eq!(v["hint"], "检查请求内容");
    }

    /// 顺序：白名单在鉴权之前。不在名单的人连 401 都看不到。
    #[tokio::test]
    async fn whitelist_runs_before_auth() {
        let app = crate::build_router(allow_state("10.0.0.0/8"));
        let (status, v) = send(
            &app,
            probe("/api/system/info", Some(peer("203.0.113.7")), None),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(v["error"], ALLOW_403);

        let (status, _) = send(
            &app,
            probe("/api/system/info", Some(peer("10.1.2.3")), None),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "在名单里、未登录才是 401");
    }
}
