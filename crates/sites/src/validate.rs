//! 站点规格校验。
//!
//! 生成器的输出会直接写进 nginx 并 `nginx -t`，所以这里的每条规则都是在
//! 「用户输入会原样出现在配置里」的前提下写的：
//!
//! - 域名只允许 DNS 字符，标签 ≤63、总长 ≤253；
//! - 根目录/socket 必须是绝对路径，不含空白与 `; { } $`（否则能提前结束指令
//!   或注入变量）；
//! - 反代 upstream 只接受 `host[:port]`，**不接受 scheme、路径、查询串**。
//!   `upstream` 块与负载均衡不在本产品范围内（ADR-017），带变量的上游名
//!   一律拒绝——生成器不会替它生成 `upstream` 块。
//!
//! 错误收集成列表而不是遇到第一条就返回：表单要一次标红所有字段，
//! 用户不必「改一个、提交、再标红下一个」。

use crate::spec::{Https, PhpTarget, SiteKind, SiteSpec};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: &'static str,
    pub message: String,
}

impl FieldError {
    fn new(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            field,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for FieldError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}：{}", self.field, self.message)
    }
}

/// 校验一份规格。空列表 = 通过。
pub fn validate(spec: &SiteSpec) -> Result<(), Vec<FieldError>> {
    let mut errs = Vec::new();

    if spec.v != crate::spec::SPEC_VERSION {
        errs.push(FieldError::new(
            "v",
            format!("只支持规格版本 {}", crate::spec::SPEC_VERSION),
        ));
    }

    validate_domain("domain", &spec.domain, &mut errs);
    for (i, alias) in spec.aliases.iter().enumerate() {
        let field = "aliases";
        let before = errs.len();
        // 字段名在结构里是 aliases，错误信息里带上序号便于前端定位。
        validate_domain("aliases", alias, &mut errs);
        if errs.len() > before {
            let last = errs.last_mut().expect("刚 push 过");
            last.message = format!("第 {} 个附加域名：{}", i + 1, last.message);
        }
        if alias.eq_ignore_ascii_case(&spec.domain) {
            errs.push(FieldError::new(field, "附加域名不能与主域名相同"));
        }
    }

    if let Some(remark) = &spec.remark {
        if remark.chars().count() > 200 {
            errs.push(FieldError::new("remark", "备注不能超过 200 个字符"));
        }
        if remark.contains(['\n', '\r', '\0']) {
            errs.push(FieldError::new(
                "remark",
                "备注不能包含换行或 NUL（zaobot-meta 必须是一行 JSON）",
            ));
        }
    }

    if let Some(listen) = &spec.listen
        && let Err(e) = check_port(listen)
    {
        errs.push(FieldError::new("listen", format!("`{listen}` {e}")));
    }

    if let Some(root) = &spec.root {
        if let Err(e) = check_absolute_path(root) {
            errs.push(FieldError::new("root", e));
        }
    } else if spec.kind.needs_root() && spec.redirect.is_none() {
        errs.push(FieldError::new(
            "root",
            format!("{} 站点的根目录必填", spec.kind.as_str()),
        ));
    }

    if let Some(redirect) = &spec.redirect {
        if let Err(e) = check_redirect_target(&redirect.target) {
            errs.push(FieldError::new("redirect.target", e));
        }
        if !matches!(redirect.status, 301 | 302) {
            errs.push(FieldError::new(
                "redirect.status",
                "重定向状态码只能是 301（永久）或 302（临时）",
            ));
        }
    }

    if spec.spa && !matches!(spec.kind, SiteKind::Static | SiteKind::Html) {
        errs.push(FieldError::new(
            "spa",
            "SPA 回退只适用于 static / html 站点；PHP 站点已内置 index.php 回退",
        ));
    }

    if let Some(rewrite) = &spec.rewrite {
        if spec.kind != SiteKind::Php {
            errs.push(FieldError::new(
                "rewrite",
                "伪静态预设只适用于 PHP 站点；static / html 请使用 SPA 回退",
            ));
        } else if !matches!(rewrite.as_str(), "wordpress" | "laravel" | "thinkphp") {
            errs.push(FieldError::new(
                "rewrite",
                format!("不支持的伪静态预设 `{rewrite}`（可用：wordpress / laravel / thinkphp）"),
            ));
        }
    }

    if let Some(max_body) = &spec.max_body
        && !valid_max_body(max_body)
    {
        errs.push(FieldError::new(
            "max_body",
            format!("`{max_body}` 不是合法尺寸（例如 50m、512k）"),
        ));
    }

    // 片段名会原样拼进 `<site_root>/snippets/<name>.conf` 与 nginx 的
    // include 行，规则与文件名一致：小写字母/数字开头，其余只允许
    // 小写字母、数字、`_`、`-`，最长 32 个字符（不含 `.conf`）。
    for (i, name) in spec.snippets.iter().enumerate() {
        if !valid_snippet_name(name) {
            errs.push(FieldError::new(
                "snippets",
                format!(
                    "第 {} 个片段名 `{name}` 不合法：只允许小写字母、数字、_ -，\
                     以字母或数字开头，最长 32 个字符（不含 .conf）",
                    i + 1
                ),
            ));
        }
    }

    // HTTPS 只引用宿主文件：两条路径都会原样进 nginx 的 ssl_certificate 行，
    // 所以和 root 同一套规则（绝对路径、无空白、无 ; { } $）。
    if let Some(Https::Files(files)) = &spec.https {
        if let Err(e) = check_absolute_path(&files.cert) {
            errs.push(FieldError::new("https.cert", e));
        }
        if let Err(e) = check_absolute_path(&files.key) {
            errs.push(FieldError::new("https.key", e));
        }
    }

    match spec.kind {
        SiteKind::Php => {
            if spec.redirect.is_some() {
                // 重定向覆盖类型内容；保留的 PHP 字段不必满足运行时要求。
            } else if let Some(php) = &spec.php {
                validate_php(php, &mut errs);
            } else {
                errs.push(FieldError::new(
                    "php",
                    "php 站点需要 php_version 或 php_socket",
                ));
            }
        }
        SiteKind::Proxy => {
            if spec.redirect.is_some() {
                // 同上：重定向站点不生成 proxy_pass。
            } else if let Some(proxy) = &spec.proxy {
                if let Err(e) = check_upstream(&proxy.upstream) {
                    errs.push(FieldError::new("proxy.upstream", e));
                }
                if let Some(host) = &proxy.send_host
                    && let Err(e) = check_send_host(host)
                {
                    errs.push(FieldError::new("proxy.send_host", e));
                }
            } else {
                errs.push(FieldError::new("proxy", "proxy 站点需要 upstream"));
            }
        }
        // static / html 的 root 已在上面的通用检查里处理；未上线类型只校验
        // 通用字段，生成器会在下一步给出「尚未上线」。
        SiteKind::Static | SiteKind::Html => {}
        SiteKind::Java | SiteKind::Node | SiteKind::Go | SiteKind::Python | SiteKind::Other => {}
    }

    if let Some(c) = &spec.container {
        if c.name.trim().is_empty() || c.name.chars().count() > 255 {
            errs.push(FieldError::new(
                "container.name",
                "容器名不能为空且不能超过 255 个字符",
            ));
        }
        if !c
            .name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
        {
            errs.push(FieldError::new(
                "container.name",
                "容器名只允许字母、数字与 _ . -",
            ));
        }
        if c.port == 0 {
            errs.push(FieldError::new("container.port", "端口不能是 0"));
        }
    }

    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

fn validate_php(php: &PhpTarget, errs: &mut Vec<FieldError>) {
    if let Some(version) = &php.version
        && !valid_version(version)
    {
        errs.push(FieldError::new(
            "php.version",
            format!("`{version}` 不是合法 PHP 版本号"),
        ));
    }
    if let Some(socket) = &php.socket
        && let Err(e) = check_socket(socket)
    {
        errs.push(FieldError::new("php.socket", e));
    }
    if php.version.is_none() && php.socket.is_none() {
        errs.push(FieldError::new(
            "php",
            "php 站点需要 php_version 或 php_socket",
        ));
    }
}

/// 带宿主探测结果的 PHP 目标校验：规格本身合法（`validate` 放行「只给版本」）
/// 的基础上，再要求「只给版本」时本机至少有一个候选 socket 被确认存在。
///
/// 规格层面「只给版本」是合法输入（表单一直这么收）；能不能渲染出一份不会
/// 502 的配置是另一件事——`php::resolve` 在生成时拒绝猜测（审计 S2）。这里是
/// 给想在写库/写文件之前就报错的调用方用的同一条判断，不改变 [`validate`]
/// 的既有行为。
pub fn validate_php_target(php: &PhpTarget, known: &[String]) -> Result<(), Vec<FieldError>> {
    let mut errs = Vec::new();
    validate_php(php, &mut errs);
    if errs.is_empty()
        && let Err(e) = crate::php::resolve(php, known)
    {
        errs.push(FieldError::new("php.socket", e.to_string()));
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

fn valid_version(v: &str) -> bool {
    !v.is_empty()
        && v.chars().all(|c| c.is_ascii_digit() || c == '.')
        && !v.starts_with('.')
        && !v.ends_with('.')
        && !v.contains("..")
}

/// 片段名：`[a-z0-9][a-z0-9_-]*`，≤32 个字符（不含 `.conf`）。
///
/// 这是 `snippets/<name>.conf` 的文件名规则，也是站点规格与 HTTP 接口
/// 共用的唯一一份——server 层不重复实现（M16-05）。
pub fn valid_snippet_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 32 {
        return false;
    }
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// 域名：小写字母数字连字符与点；标签 1..63；总长 ≤253；无 `_`、无首尾 `-`。
pub fn valid_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 253 {
        return false;
    }
    if domain.contains('_')
        || domain.contains("..")
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

fn validate_domain(field: &'static str, domain: &str, errs: &mut Vec<FieldError>) {
    if valid_domain(domain) {
        return;
    }
    let reason = if domain.is_empty() {
        "不能为空".to_string()
    } else if domain.len() > 253 {
        "总长不能超过 253".to_string()
    } else if domain.contains('_') {
        "不能包含下划线".to_string()
    } else if domain.contains("..") {
        "不能包含连续的点".to_string()
    } else if domain.split('.').any(|l| l.len() > 63) {
        "每个标签不能超过 63 个字符".to_string()
    } else {
        "只允许小写字母、数字、连字符与点，且标签不能以连字符开头或结尾".to_string()
    };
    errs.push(FieldError::new(field, format!("`{domain}` {reason}")));
}

/// 端口：纯数字 1..=65535。
pub fn check_port(raw: &str) -> Result<u16, String> {
    let v: u16 = raw
        .trim()
        .parse()
        .map_err(|_| "不是 1-65535 的端口".to_string())?;
    if v == 0 {
        return Err("不是 1-65535 的端口".into());
    }
    Ok(v)
}

/// 绝对路径且不含可提前结束指令/注入变量的字符；拒绝 `..` 路径段。
pub fn check_absolute_path(raw: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err("不能为空".into());
    }
    if !raw.starts_with('/') {
        return Err(format!("`{raw}` 必须是绝对路径"));
    }
    if raw.chars().any(char::is_whitespace) {
        return Err("不能包含空白".into());
    }
    if raw
        .chars()
        .any(|c| matches!(c, ';' | '{' | '}' | '$' | '\0'))
    {
        return Err("不能包含 ; { } $ 或 NUL".into());
    }
    if raw.split('/').any(|seg| seg == "..") {
        return Err("不能包含 ..".into());
    }
    Ok(())
}

/// 重定向目标：绝对 http(s) URL，且不能含能提前结束 return 指令或注入变量的字符。
pub fn check_redirect_target(raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err("重定向目标不能为空".into());
    }
    if raw != raw.trim() {
        return Err("重定向目标不能有首尾空白".into());
    }
    if raw.len() > 2048 {
        return Err("重定向目标不能超过 2048 字节".into());
    }
    let rest = raw
        .strip_prefix("http://")
        .or_else(|| raw.strip_prefix("https://"))
        .ok_or_else(|| "重定向目标必须以 http:// 或 https:// 开头".to_string())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.starts_with(':') {
        return Err("重定向目标缺少主机名".into());
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("重定向目标不能包含空白或控制字符".into());
    }
    if raw
        .chars()
        .any(|c| matches!(c, '"' | '\'' | ';' | '{' | '}' | '$' | '\\' | '`'))
    {
        return Err("重定向目标不能包含引号、; { } $ \\ 或反引号".into());
    }
    Ok(())
}

/// `unix:/path.sock` 或回环 `127.0.0.1:9000` / `[::1]:9000`。
pub fn check_socket(raw: &str) -> Result<(), String> {
    parse_socket(raw).map(|_| ())
}

/// fastcgi_pass 的目标形态。生成器据此决定要不要补 `unix:` 前缀。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FastcgiTarget {
    Unix(String),
    Tcp(String),
}

pub fn parse_socket(raw: &str) -> Result<FastcgiTarget, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("socket 不能为空".into());
    }
    if let Some(path) = raw.strip_prefix("unix:") {
        check_socket_path(path)?;
        return Ok(FastcgiTarget::Unix(path.to_string()));
    }
    if raw.starts_with('[') {
        let close = raw.find(']').ok_or_else(|| "IPv6 地址缺少 ]".to_string())?;
        let host = &raw[1..close];
        let rest = &raw[close + 1..];
        if host != "::1" {
            return Err("TCP socket 只允许回环地址 127.0.0.1 或 [::1]".into());
        }
        let port = rest
            .strip_prefix(':')
            .ok_or_else(|| format!("`{raw}` 缺少端口"))?;
        check_port(port)?;
        return Ok(FastcgiTarget::Tcp(raw.to_string()));
    }
    let colons = raw.matches(':').count();
    if colons == 1 {
        let (host, port) = raw.split_once(':').expect("只有一个冒号");
        if host != "127.0.0.1" {
            return Err("TCP socket 只允许回环地址 127.0.0.1 或 [::1]".into());
        }
        check_port(port)?;
        return Ok(FastcgiTarget::Tcp(raw.to_string()));
    }
    if colons > 1 {
        return Err("IPv6 地址要写成 [::1]:端口".into());
    }
    check_socket_path(raw)?;
    Ok(FastcgiTarget::Unix(raw.to_string()))
}

fn check_socket_path(path: &str) -> Result<(), String> {
    check_absolute_path(path)?;
    if !path.ends_with(".sock") {
        return Err(format!("`{path}` 必须以 .sock 结尾"));
    }
    if path.len() > MAX_UNIX_SOCKET_PATH {
        return Err(format!(
            "`{path}` 超过 {MAX_UNIX_SOCKET_PATH} 字节（当前 {}）：Linux 的 sun_path 只有 108 字节，\
             再长 nginx 启动时会报路径过长",
            path.len()
        ));
    }
    Ok(())
}

/// Linux `sockaddr_un.sun_path` 是 108 字节（含结尾 NUL），所以可用路径最长 107 字节。
/// 超长的 `fastcgi_pass unix:…` 能通过 `nginx -t` 的前半段却在 bind/connect 时报一句
/// 很难懂的 `path too long`——在表单这一层就拦下来。
pub const MAX_UNIX_SOCKET_PATH: usize = 107;

/// upstream：`host[:port]`，host 是域名/IPv4/IPv6 字面量。
pub fn check_upstream(raw: &str) -> Result<(), String> {
    parse_upstream(raw).map(|_| ())
}

/// 解析出的上游：host 与可选端口。渲染时统一补 `http://`。
pub fn parse_upstream(raw: &str) -> Result<(String, Option<u16>), String> {
    if raw.trim() != raw {
        return Err("upstream 不能含空白".into());
    }
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("upstream 不能为空".into());
    }
    if raw.contains("://") {
        return Err(format!(
            "`{raw}` 带了协议前缀；upstream 只接受 host[:port]，不要写 http://"
        ));
    }
    if raw.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '/' | '?' | '#' | '@' | ';' | '$' | '{' | '}' | '\\' | '\0'
            )
    }) {
        return Err(format!(
            "`{raw}` 含非法字符；upstream 只接受 host[:port]，不要带路径或查询串"
        ));
    }

    if let Some(rest) = raw.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| format!("`{raw}` 的 IPv6 地址缺少 ]"))?;
        let host = &rest[..close];
        if host.is_empty()
            || !host
                .chars()
                .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '.'))
        {
            return Err(format!("`{host}` 不是合法的 IPv6 字面量"));
        }
        let tail = &rest[close + 1..];
        if tail.is_empty() {
            return Ok((format!("[{host}]"), None));
        }
        let port = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("`{raw}` 的 ] 之后只能是 :端口"))?;
        return Ok((format!("[{host}]"), Some(check_port(port)?)));
    }

    let colons = raw.matches(':').count();
    if colons == 0 {
        check_upstream_host(raw)?;
        return Ok((raw.to_string(), None));
    }
    if colons > 1 {
        return Err(format!("`{raw}` 像未加方括号的 IPv6；请写成 [地址]:端口"));
    }
    let (host, port) = raw.split_once(':').expect("一个冒号");
    check_upstream_host(host)?;
    Ok((host.to_string(), Some(check_port(port)?)))
}

fn check_upstream_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("upstream 的 host 不能为空".into());
    }
    // IPv4 字面量：四段十进制，每段 ≤255。`999.1.1.1` 不是 IP，也不该退化成
    // 域名放行——它会进 nginx 的 proxy_pass，语义完全不同。
    if host.chars().all(|c| c.is_ascii_digit() || c == '.') && host.contains('.') {
        let parts: Vec<&str> = host.split('.').collect();
        let ok = parts.len() == 4
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u16>().is_ok_and(|n| n <= 255));
        return if ok {
            Ok(())
        } else {
            Err(format!("`{host}` 不是合法 IPv4 地址"))
        };
    }
    // 域名（允许单标签，例如 localhost / backend）。
    let ok = host.len() <= 253
        && !host.contains('_')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    if ok {
        Ok(())
    } else {
        Err(format!("`{host}` 不是合法域名或 IP 地址"))
    }
}

/// proxy_set_header Host 的值：主机名/IP，或 nginx 变量（`$host`）。
fn check_send_host(raw: &str) -> Result<(), String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("send_host 不能为空".into());
    }
    if raw
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, ';' | '{' | '}' | '\0'))
    {
        return Err("send_host 含非法字符".into());
    }
    if let Some(var) = raw.strip_prefix('$') {
        if !var.is_empty() && var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Ok(());
        }
        return Err(format!("`{raw}` 不是合法的 nginx 变量"));
    }
    check_upstream_host(raw)
}

fn valid_max_body(raw: &str) -> bool {
    let raw = raw.trim();
    let Some(last) = raw.chars().last() else {
        return false;
    };
    let digits = if last.is_ascii_digit() {
        raw
    } else if matches!(last, 'k' | 'K' | 'm' | 'M' | 'g' | 'G') {
        &raw[..raw.len() - 1]
    } else {
        return false;
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(spec: &SiteSpec) -> bool {
        validate(spec).is_ok()
    }

    fn errs(spec: &SiteSpec) -> Vec<String> {
        validate(spec)
            .unwrap_err()
            .into_iter()
            .map(|e| e.to_string())
            .collect()
    }

    fn static_spec() -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Static, "example.com");
        s.root = Some("/var/www/example.com".into());
        s
    }

    #[test]
    fn valid_static_spec_passes() {
        assert!(ok(&static_spec()));
    }

    #[test]
    fn redirect_target_allows_redirect_only_sites_and_rejects_injection() {
        let mut s = SiteSpec::new(SiteKind::Static, "old.example.com");
        s.root = None;
        s.redirect = Some(crate::spec::RedirectTarget {
            target: "https://new.example.com/path?q=1".into(),
            status: 301,
        });
        assert!(ok(&s), "{:?}", errs(&s));

        for (target, status) in [
            ("new.example.com", 301),
            ("ftp://new.example.com", 301),
            ("https://", 301),
            (" https://new.example.com", 301),
            ("https://new.example.com/a b", 301),
            ("https://new.example.com/a;b", 301),
            ("https://new.example.com/$host", 301),
            ("https://new.example.com/{x}", 301),
            ("https://new.example.com/\"x\"", 301),
            ("https://new.example.com/", 307),
        ] {
            let mut bad = s.clone();
            bad.redirect = Some(crate::spec::RedirectTarget {
                target: target.into(),
                status,
            });
            assert!(!ok(&bad), "{target} / {status} 应被拒");
        }
    }

    #[test]
    fn redirect_lifts_php_and_proxy_requirements() {
        let mut php = SiteSpec::new(SiteKind::Php, "old.example.com");
        php.redirect = Some(crate::spec::RedirectTarget {
            target: "https://new.example.com".into(),
            status: 302,
        });
        assert!(ok(&php), "{:?}", errs(&php));

        let mut proxy = SiteSpec::new(SiteKind::Proxy, "old.example.com");
        proxy.redirect = Some(crate::spec::RedirectTarget {
            target: "https://new.example.com".into(),
            status: 301,
        });
        assert!(ok(&proxy), "{:?}", errs(&proxy));
    }

    #[test]
    fn spa_is_only_for_static_and_html() {
        let mut static_spec = static_spec();
        static_spec.spa = true;
        assert!(ok(&static_spec));

        let mut php = SiteSpec::new(SiteKind::Php, "php.example.com");
        php.root = Some("/var/www/php".into());
        php.php = Some(crate::spec::PhpTarget {
            version: Some("8.3".into()),
            socket: None,
        });
        php.spa = true;
        let e = errs(&php);
        assert!(e.iter().any(|m| m.starts_with("spa")), "{e:?}");
    }

    #[test]
    fn rewrite_is_a_fixed_php_only_preset() {
        let mut php = SiteSpec::new(SiteKind::Php, "php.example.com");
        php.root = Some("/var/www/php".into());
        php.php = Some(crate::spec::PhpTarget {
            version: Some("8.3".into()),
            socket: None,
        });
        for preset in ["wordpress", "laravel", "thinkphp"] {
            php.rewrite = Some(preset.into());
            assert!(ok(&php), "{preset}: {:?}", errs(&php));
        }
        php.rewrite = Some("custom".into());
        assert!(
            errs(&php).iter().any(|m| m.starts_with("rewrite")),
            "未知预设必须拒绝"
        );

        let mut static_spec = static_spec();
        static_spec.rewrite = Some("wordpress".into());
        assert!(
            errs(&static_spec).iter().any(|m| m.starts_with("rewrite")),
            "非 PHP 站点不能带 rewrite"
        );
    }

    #[test]
    fn domain_rejects_uppercase_underscore_dots_and_long_labels() {
        for bad in [
            "Example.com",
            "a_b.com",
            "a..b.com",
            "-a.com",
            "a-.com",
            &format!("{}.com", "a".repeat(64)),
        ] {
            let mut s = static_spec();
            s.domain = bad.to_string();
            assert!(!ok(&s), "{bad} 应被拒");
            assert!(!errs(&s).is_empty());
        }
    }

    #[test]
    fn alias_equal_to_domain_is_rejected() {
        let mut s = static_spec();
        s.aliases = vec!["example.com".into()];
        let e = errs(&s);
        assert!(e.iter().any(|m| m.contains("不能与主域名相同")), "{e:?}");
    }

    #[test]
    fn root_must_be_absolute_without_traversal_or_directive_chars() {
        let mut s = static_spec();
        for bad in ["relative/path", "/srv/a;b", "/srv/a$b", "/srv/../etc"] {
            s.root = Some(bad.into());
            assert!(!ok(&s), "{bad} 应被拒");
        }
    }

    #[test]
    fn php_socket_rules() {
        let mut s = SiteSpec::new(SiteKind::Php, "blog.example.com");
        s.root = Some("/var/www/blog".into());
        for bad in [
            "relative.sock",
            "/run/php/x.sock;",
            "/run/php/../x.sock",
            "0.0.0.0:9000",
        ] {
            s.php = Some(PhpTarget {
                version: Some("8.3".into()),
                socket: Some(bad.into()),
            });
            assert!(!ok(&s), "{bad} 应被拒");
        }
        for good in [
            "/run/php/php8.3-fpm.sock",
            "unix:/run/php/x.sock",
            "127.0.0.1:9000",
        ] {
            s.php = Some(PhpTarget {
                version: None,
                socket: Some(good.into()),
            });
            assert!(ok(&s), "{good} 应被接受");
        }
        // 只给版本：规格层面合法，校验层放行；能不能生成由 php::resolve 决定
        // （审计 S2：没有确认存在的候选 socket 时拒绝猜测）。
        s.php = Some(PhpTarget {
            version: Some("8.3".into()),
            socket: None,
        });
        assert!(ok(&s));
        // 两个都没有：报错。
        s.php = None;
        assert!(errs(&s).iter().any(|m| m.contains("php_version")));
    }

    #[test]
    fn unix_socket_path_longer_than_sun_path_is_rejected() {
        let make = |n: usize| format!("/run/{}.sock", "a".repeat(n));
        let edge = MAX_UNIX_SOCKET_PATH - "/run/".len() - ".sock".len();
        let exact = make(edge);
        assert_eq!(exact.len(), MAX_UNIX_SOCKET_PATH);
        assert!(check_socket(&exact).is_ok(), "107 字节整好可用：{exact}");
        let too_long = make(edge + 1);
        assert_eq!(too_long.len(), MAX_UNIX_SOCKET_PATH + 1);
        let err = check_socket(&too_long).unwrap_err();
        assert!(err.contains("sun_path"), "{err}");
        // 带 unix: 前缀的写法走同一条检查。
        assert!(check_socket(&format!("unix:{too_long}")).is_err());
        // 显式 TCP 目标不受路径长度影响。
        assert!(check_socket("127.0.0.1:9000").is_ok());
    }

    #[test]
    fn php_target_validation_carries_the_socket_confirmation() {
        let only_version = PhpTarget {
            version: Some("8.3".into()),
            socket: None,
        };
        let e = validate_php_target(&only_version, &[]).unwrap_err();
        assert_eq!(e.len(), 1, "{e:?}");
        assert_eq!(e[0].field, "php.socket");
        assert!(e[0].message.contains("/run/php-fpm/www.sock"), "{e:?}");

        // 宿主确认了池：通过。
        assert!(validate_php_target(&only_version, &["/run/php-fpm/www.sock".to_string()]).is_ok());
        // 显式 socket：不看探测结果。
        let explicit = PhpTarget {
            version: None,
            socket: Some("127.0.0.1:9000".into()),
        };
        assert!(validate_php_target(&explicit, &[]).is_ok());
        // 显式写法不合法：仍由 validate_php 报。
        let bad = PhpTarget {
            version: None,
            socket: Some("0.0.0.0:9000".into()),
        };
        assert!(validate_php_target(&bad, &[]).is_err());
        // 两个都没有：仍由 validate_php 报。
        let empty = PhpTarget {
            version: None,
            socket: None,
        };
        let e = validate_php_target(&empty, &[]).unwrap_err();
        assert_eq!(e[0].field, "php", "{e:?}");
    }

    #[test]
    fn upstream_rejects_scheme_path_query_and_bad_ports() {
        for bad in [
            "http://127.0.0.1:3000",
            "https://app.example.com",
            "127.0.0.1:3000/app",
            "127.0.0.1:3000?a=1",
            "app.example.com:0",
            "999.1.1.1:80",
            "::1:3000",
            "unix:/tmp/x.sock",
            " app:80",
        ] {
            assert!(check_upstream(bad).is_err(), "{bad} 应被拒");
        }
        for good in [
            "127.0.0.1:8080",
            "127.0.0.1",
            "app.internal:3000",
            "localhost:9000",
            "[::1]:8080",
            "[2001:db8::1]",
        ] {
            assert!(check_upstream(good).is_ok(), "{good} 应被接受");
        }
    }

    #[test]
    fn upstream_accepts_no_port_and_bracketed_ipv6() {
        assert_eq!(
            parse_upstream("app.internal").unwrap(),
            ("app.internal".into(), None)
        );
        assert_eq!(
            parse_upstream("[::1]:8080").unwrap(),
            ("[::1]".into(), Some(8080))
        );
    }

    #[test]
    fn max_body_shape() {
        let mut s = static_spec();
        for good in ["50m", "512k", "1G", "1048576"] {
            s.max_body = Some(good.into());
            assert!(ok(&s), "{good} 应被接受");
        }
        for bad in ["", "m", "50mb", "-1", "1.5m"] {
            s.max_body = Some(bad.into());
            assert!(!ok(&s), "{bad:?} 应被拒");
        }
    }

    #[test]
    fn listen_must_be_a_real_port() {
        let mut s = static_spec();
        for bad in ["0", "65536", "http", "-1"] {
            s.listen = Some(bad.into());
            assert!(!ok(&s), "{bad} 应被拒");
        }
        s.listen = Some("8080".into());
        assert!(ok(&s));
    }

    #[test]
    fn proxy_requires_upstream_and_valid_send_host() {
        let mut s = SiteSpec::new(SiteKind::Proxy, "app.example.com");
        assert!(errs(&s).iter().any(|m| m.contains("upstream")));
        s.proxy = Some(crate::spec::ProxyTarget {
            upstream: "127.0.0.1:3000".into(),
            send_host: Some("bad host".into()),
        });
        assert!(errs(&s).iter().any(|m| m.contains("send_host")));
        s.proxy = Some(crate::spec::ProxyTarget {
            upstream: "127.0.0.1:3000".into(),
            send_host: Some("$host".into()),
        });
        assert!(ok(&s));
    }

    #[test]
    fn https_cert_and_key_must_be_clean_absolute_paths() {
        use crate::spec::{Https, HttpsFiles};

        let mut s = static_spec();
        let files = |cert: &str, key: &str| HttpsFiles {
            cert: cert.into(),
            key: key.into(),
            hsts: true,
        };
        let good_cert = "/etc/letsencrypt/live/a/fullchain.pem";
        let good_key = "/etc/letsencrypt/live/a/privkey.pem";
        s.https = Some(Https::Files(files(good_cert, good_key)));
        assert!(ok(&s), "合法路径应通过");

        for bad in [
            "relative/fullchain.pem",
            "/etc/a/full;chain.pem",
            "/etc/a/full$chain.pem",
            "/etc/a/full chain.pem",
            "/etc/a/{full}.pem",
            "/etc/a/../key.pem",
        ] {
            s.https = Some(Https::Files(files(bad, good_key)));
            let e = errs(&s);
            assert!(
                e.iter().any(|m| m.starts_with("https.cert")),
                "{bad} 应被拒：{e:?}"
            );
        }
        for bad in [
            "relative/privkey.pem",
            "/etc/a/key;.pem",
            "/etc/a/{key}.pem",
        ] {
            s.https = Some(Https::Files(files(good_cert, bad)));
            let e = errs(&s);
            assert!(
                e.iter().any(|m| m.starts_with("https.key")),
                "{bad} 应被拒：{e:?}"
            );
        }
    }

    #[test]
    fn snippet_names_follow_the_file_name_rule() {
        let mut s = static_spec();
        for good in ["a", "0", "proxy-headers", "a_b-1", "x9", &"a".repeat(32)] {
            s.snippets = vec![good.to_string()];
            assert!(ok(&s), "{good} 应被接受");
        }
        for bad in [
            "",
            "A",
            "-a",
            "_a",
            "a b",
            "a.conf",
            "a/b",
            "a.b",
            "a\nb",
            &"a".repeat(33),
        ] {
            s.snippets = vec![bad.to_string()];
            let e = errs(&s);
            assert!(
                e.iter().any(|m| m.starts_with("snippets")),
                "{bad:?} 应被拒：{e:?}"
            );
        }
        // 多个片段：每项独立校验，错误信息带序号。
        s.snippets = vec!["ok".into(), "Bad".into()];
        let e = errs(&s);
        assert!(
            e.iter().any(|m| m.starts_with("snippets：第 2 个")),
            "{e:?}"
        );
        assert!(ok(&static_spec()), "空列表照常通过");
    }

    #[test]
    fn valid_snippet_name_is_shared_with_the_http_layer() {
        // server 层直接调这个函数；行为与本文件的校验必须一致。
        assert!(valid_snippet_name("proxy-headers"));
        assert!(!valid_snippet_name("Proxy"));
        assert!(!valid_snippet_name(&"a".repeat(33)));
    }
}
