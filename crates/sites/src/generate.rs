//! nginx 配置生成器。纯函数：同一份规格永远产出同一份文件。
//!
//! 本期上线四种类型（`static` / `html` / `php` / `proxy`）；其余类型返回
//! 「该站点类型尚未上线」。
//!
//! **ACME 验证路径对每个 server 块都生效。** 无论站点是否启用 HTTPS，每个
//! server 块最前面都写 `location /.well-known/acme-challenge/ { root …; }`：
//! 纯 HTTP 站也能直接签发证书，启用 HTTPS 的站续期时 HTTP 块依然留着一个
//! 验证入口（ADR-017 决策三）。`acme_webroot` 由调用方给（生产是
//! `<site_root>/acme`），生成器不自己推导。
//!
//! HTTPS 是两个 server 块：80 块只留 ACME 与 301 跳转，443 块承载证书、
//! TLS 参数、日志、WAF 与类型内容。两个块的 HTTP 内容共用同一组渲染函数
//! （`render_kind_setup` / `render_kind_content`），不允许复制分叉。
//!
//! **http2 的写法随 nginx 版本变**：1.25.1 起是独立指令 `http2 on;`，之前是
//! `listen 443 ssl http2;`。写错 nginx 会以 `unknown directive` 拒绝启动，
//! 所以版本未知时退回旧写法（能启动，最坏是没开 h2）。
//!
//! **WAF include 必须写在承载内容的 server 块里。** WAF 的覆盖扫描靠逐字匹配
//! `include <data_dir>/waf/server.conf;` 判断站点是否受保护；少了这一行，站点
//! 会出现在「未防护」清单里——而重写配置正是最容易丢掉它的时刻。
//! `GenCtx.waf_include` 由调用方给完整路径，生成器不自己推导 data_dir。

use crate::php;
use crate::spec::{HttpsFiles, PhpTarget, ProxyTarget, SiteKind, SiteSpec, render_meta};
use crate::validate::{check_absolute_path, validate};

/// 生成上下文。
///
/// - `site_root` 是 `{data_dir}/nginx`，`waf_include` 是完整的
///   `{data_dir}/waf/server.conf`；`None` 明确表示「不写这一行」（测试与未接入
///   WAF 的场景），生成器不会偷偷猜一个路径。
/// - `nginx_version` 决定 http2 的写法；`None` 用旧写法。
/// - `acme_webroot` 是 ACME 验证文件的根；生产恒为 `<site_root>/acme`。
///
/// 字段集合保持不变：其它 crate 用结构体字面量构造它。PHP-FPM socket 的宿主
/// 探测结果不走这里，而是走 [`generate_with_php_sockets`] 的独立参数（审计 S2）。
#[derive(Debug, Clone, Default)]
pub struct GenCtx {
    pub site_root: String,
    pub waf_include: Option<String>,
    pub nginx_version: Option<(u16, u16, u16)>,
    pub acme_webroot: Option<String>,
}

impl GenCtx {
    pub fn new(site_root: impl Into<String>) -> Self {
        Self {
            site_root: site_root.into(),
            waf_include: None,
            nginx_version: None,
            acme_webroot: None,
        }
    }

    pub fn with_waf(mut self, path: impl Into<String>) -> Self {
        self.waf_include = Some(path.into());
        self
    }

    pub fn with_acme_webroot(mut self, path: impl Into<String>) -> Self {
        self.acme_webroot = Some(path.into());
        self
    }

    pub fn with_nginx_version(mut self, version: (u16, u16, u16)) -> Self {
        self.nginx_version = Some(version);
        self
    }
}

/// 解析 `nginx -v` 的输出。stdout / stderr 可以一起传进来。
///
/// 例：`nginx version: nginx/1.26.1`、`nginx version: nginx/1.24.0 (Ubuntu)`、
/// `nginx/1.25.3.1`（OpenResty 之类的多段补丁号）。`nginx/` 之后的第一段
/// 主.次.补丁 三位数字；后缀（发行版标记、第四段）一律忽略。解析不了返回
/// `None`，调用方退回旧写法。
pub fn parse_nginx_version(raw: &str) -> Option<(u16, u16, u16)> {
    let rest = raw.split("nginx/").nth(1)?;
    let mut parts = rest.split('.');
    let major: u16 = parts.next()?.trim().parse().ok()?;
    let minor: u16 = parts.next()?.trim().parse().ok()?;
    let patch: u16 = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()?;
    Some((major, minor, patch))
}

fn uses_http2_directive(version: Option<(u16, u16, u16)>) -> bool {
    version.is_some_and(|v| v >= (1, 25, 1))
}

/// 生成完整配置。输出以换行结尾，可直接原子写入磁盘。
///
/// 没有宿主探测结果：只给 `php.version` 的 PHP 站点会报错，要求显式
/// `php_socket`（审计 S2）。调用方能拿到宿主上真实存在的 socket 时用
/// [`generate_with_php_sockets`]；要在生成时现探本机用 [`generate_probing_host`]。
pub fn generate(spec: &SiteSpec, ctx: &GenCtx) -> Result<String, String> {
    generate_with_php_sockets(spec, ctx, &[])
}

/// 带宿主探测结果的生成入口。
///
/// `known_php_sockets` 是宿主上**已确认存在且是 Unix socket** 的绝对路径
/// （`php::probe` / `php::probe_all` 的输出）。只有「只给版本、没给 socket」的
/// PHP 站点用得上它：必须命中其中一个候选，否则报错——不再按发行版猜路径。
/// 显式给了 `php.socket` 的站点完全不看这个参数，产物与修复前逐字相同。
pub fn generate_with_php_sockets(
    spec: &SiteSpec,
    ctx: &GenCtx,
    known_php_sockets: &[String],
) -> Result<String, String> {
    let mut errs = validate(spec).err().unwrap_or_default();
    if !spec.kind.is_implemented() {
        return Err(format!("该站点类型尚未上线：{}", spec.kind.as_str()));
    }
    if ctx.site_root.trim().is_empty() || !ctx.site_root.starts_with('/') {
        errs.push(crate::validate::FieldError {
            field: "site_root",
            message: format!("`{}` 必须是绝对路径", ctx.site_root),
        });
    }
    if let Some(waf) = &ctx.waf_include
        && let Err(e) = check_absolute_path(waf)
    {
        errs.push(crate::validate::FieldError {
            field: "waf_include",
            message: e,
        });
    }
    if let Some(acme) = &ctx.acme_webroot
        && let Err(e) = check_absolute_path(acme)
    {
        errs.push(crate::validate::FieldError {
            field: "acme_webroot",
            message: e,
        });
    }
    if !errs.is_empty() {
        let joined = errs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("；");
        return Err(format!("站点规格不合法：{joined}"));
    }

    let mut out = String::new();
    out.push_str("# 由 ZaoBot 生成 —— 手改会被下一次保存覆盖\n");
    out.push_str(&render_meta(spec));
    out.push('\n');
    out.push('\n');

    match &spec.https {
        None => {
            render_http_server(spec, ctx, known_php_sockets, &mut out)?;
        }
        Some(crate::spec::Https::Files(files)) => {
            // 80 块只保留 ACME 与跳转：证书到期续签时验证请求永远走 HTTP。
            render_http_redirect_server(spec, ctx, &mut out);
            out.push('\n');
            render_tls_server(spec, ctx, files, known_php_sockets, &mut out)?;
        }
    }

    Ok(out)
}

/// 现探一次本机再生成（`php::probe_all()`）。**会碰宿主文件系统**：只该在
/// 「为运行 nginx 的这台机器生成配置」的调用方那里用；测试与离线生成请用
/// [`generate_with_php_sockets`] 显式传探测结果。
pub fn generate_probing_host(spec: &SiteSpec, ctx: &GenCtx) -> Result<String, String> {
    let known = php::probe_all();
    generate_with_php_sockets(spec, ctx, &known)
}

/// 纯 HTTP 站点的单个 server 块。
fn render_http_server(
    spec: &SiteSpec,
    ctx: &GenCtx,
    known_php_sockets: &[String],
    out: &mut String,
) -> Result<(), String> {
    out.push_str("server {\n");
    render_listens(spec, out);
    render_server_name(spec, out);
    out.push('\n');
    render_acme_location(ctx, out);

    if spec.redirect.is_some() {
        render_logs(spec, ctx, out);
        out.push('\n');
        render_redirect_location(spec, out);
        out.push_str("}\n");
        return Ok(());
    }

    render_kind_setup(spec, out);
    if spec.kind != SiteKind::Proxy {
        out.push('\n');
    }
    render_logs(spec, ctx, out);
    out.push('\n');
    render_waf(ctx, out);
    render_snippets(spec, ctx, out);
    render_kind_content(spec, ctx, known_php_sockets, out)?;
    out.push_str("}\n");
    Ok(())
}

/// HTTPS 站点的 80 块：只留 ACME 验证入口与跳转。
fn render_http_redirect_server(spec: &SiteSpec, ctx: &GenCtx, out: &mut String) {
    out.push_str("server {\n");
    render_listens(spec, out);
    render_server_name(spec, out);
    out.push('\n');
    render_acme_location(ctx, out);
    if spec.redirect.is_some() {
        render_redirect_location(spec, out);
    } else {
        out.push_str("    location / {\n");
        out.push_str("        return 301 https://$host$request_uri;\n");
        out.push_str("    }\n");
    }
    out.push_str("}\n");
}

/// HTTPS 站点的 443 块：证书、TLS 参数、日志、WAF 与类型内容。
fn render_tls_server(
    spec: &SiteSpec,
    ctx: &GenCtx,
    files: &HttpsFiles,
    known_php_sockets: &[String],
    out: &mut String,
) -> Result<(), String> {
    out.push_str("server {\n");
    if uses_http2_directive(ctx.nginx_version) {
        out.push_str("    listen 443 ssl;\n");
        out.push_str("    http2 on;\n");
    } else {
        // 1.25.1 之前只有这一种写法；版本未知时也用它，确保 nginx 能启动。
        out.push_str("    listen 443 ssl http2;\n");
    }
    render_server_name(spec, out);
    out.push('\n');
    render_acme_location(ctx, out);

    out.push_str(&format!("    ssl_certificate {};\n", files.cert));
    out.push_str(&format!("    ssl_certificate_key {};\n", files.key));
    out.push_str("    ssl_protocols TLSv1.2 TLSv1.3;\n");
    out.push_str("    ssl_session_cache shared:SSL:10m;\n");
    out.push_str("    ssl_session_timeout 1d;\n");
    out.push_str("    ssl_prefer_server_ciphers off;\n");
    if files.hsts {
        out.push_str("    add_header Strict-Transport-Security \"max-age=31536000\" always;\n");
    }
    out.push('\n');

    if spec.redirect.is_some() {
        render_logs(spec, ctx, out);
        out.push('\n');
        render_redirect_location(spec, out);
        out.push_str("}\n");
        return Ok(());
    }

    render_kind_setup(spec, out);
    if spec.kind != SiteKind::Proxy {
        out.push('\n');
    }
    render_logs(spec, ctx, out);
    out.push('\n');
    render_waf(ctx, out);
    render_snippets(spec, ctx, out);
    render_kind_content(spec, ctx, known_php_sockets, out)?;
    out.push_str("}\n");
    Ok(())
}

fn render_listens(spec: &SiteSpec, out: &mut String) {
    let port = spec.listen_port();
    out.push_str(&format!("    listen {port};\n"));
    out.push_str(&format!("    listen [::]:{port};\n"));
}

fn render_server_name(spec: &SiteSpec, out: &mut String) {
    out.push_str(&format!(
        "    server_name {};\n",
        spec.server_names().join(" ")
    ));
}

/// ACME 验证入口。放在 server 块内最前、类型内容之前；`None` 表示不写
/// （测试与没有预留验证目录的调用方）。
fn render_acme_location(ctx: &GenCtx, out: &mut String) {
    let Some(root) = &ctx.acme_webroot else {
        return;
    };
    out.push_str(&format!(
        "    location /.well-known/acme-challenge/ {{ root {root}; }}\n"
    ));
    out.push('\n');
}

/// 类型自己的 `root` / `index` / `client_max_body_size`。HTTP 与 TLS 块共用。
fn render_kind_setup(spec: &SiteSpec, out: &mut String) {
    match spec.kind {
        SiteKind::Static | SiteKind::Html => {
            let root = spec.root.as_deref().expect("校验保证 static/html 有 root");
            out.push_str(&format!("    root {root};\n"));
            out.push_str("    index index.html index.htm;\n");
            if let Some(max) = &spec.max_body {
                out.push_str(&format!("    client_max_body_size {max};\n"));
            }
        }
        SiteKind::Php => {
            let root = spec.root.as_deref().expect("校验保证 php 有 root");
            out.push_str(&format!("    root {root};\n"));
            out.push_str("    index index.php index.html;\n");
            if let Some(max) = &spec.max_body {
                out.push_str(&format!("    client_max_body_size {max};\n"));
            }
        }
        SiteKind::Proxy => {
            if let Some(max) = &spec.max_body {
                out.push_str(&format!("    client_max_body_size {max};\n"));
                out.push('\n');
            }
        }
        // 未上线的类型在 generate 入口已经返回，不会走到这里。
        _ => unreachable!("未上线类型已提前返回"),
    }
}

fn render_logs(spec: &SiteSpec, ctx: &GenCtx, out: &mut String) {
    let domain = &spec.domain;
    out.push_str(&format!(
        "    access_log {}/logs/{domain}.access.log;\n",
        ctx.site_root
    ));
    out.push_str(&format!(
        "    error_log  {}/logs/{domain}.error.log;\n",
        ctx.site_root
    ));
}

/// WAF include 在日志行之后、类型内容之前。与 site_create.yaml 的模板逐字一致：
/// 覆盖扫描按 `include <data_dir>/waf/server.conf;` 匹配。
fn render_waf(ctx: &GenCtx, out: &mut String) {
    if let Some(waf) = &ctx.waf_include {
        out.push_str(&format!("    include {waf};\n"));
        out.push('\n');
    }
}

/// 自定义片段 include。位置固定在 WAF include 之后、类型内容之前，
/// 按规格里的数组顺序逐行输出（ADR-017 决策七）。
///
/// 纯 HTTP 站（`render_http_server`）与 HTTPS 站的内容块
/// （`render_tls_server`）都要写；HTTPS 的 80 跳转块只留 ACME 与 301，
/// 那里既没有 WAF include 也没有类型内容，片段放进去会与 `location /`
/// 冲突（片段内容不受面板控制）。片段名已在 `validate` 里过文件名规则，
/// `site_root` 也已校验为干净绝对路径。
fn render_snippets(spec: &SiteSpec, ctx: &GenCtx, out: &mut String) {
    if spec.snippets.is_empty() {
        return;
    }
    for name in &spec.snippets {
        out.push_str(&format!(
            "    include {}/snippets/{name}.conf;\n",
            ctx.site_root
        ));
    }
    out.push('\n');
}

/// 整站重定向：放在 `location /` 里，让更精确的 ACME location 仍然优先。
/// 目标与状态码已在校验里过安全字符集，这里只渲染。
fn render_redirect_location(spec: &SiteSpec, out: &mut String) {
    if let Some(redirect) = &spec.redirect {
        out.push_str("    location / {\n");
        out.push_str(&format!(
            "        return {} {};\n",
            redirect.status, redirect.target
        ));
        out.push_str("    }\n");
    }
}

/// 类型的 location 内容。HTTP 块与 TLS 块共用这一份，不允许复制分叉。
fn render_kind_content(
    spec: &SiteSpec,
    _ctx: &GenCtx,
    known_php_sockets: &[String],
    out: &mut String,
) -> Result<(), String> {
    match spec.kind {
        SiteKind::Static | SiteKind::Html => {
            out.push_str("    location / {\n");
            if spec.spa {
                out.push_str("        try_files $uri $uri/ /index.html;\n");
            } else {
                out.push_str("        try_files $uri $uri/ =404;\n");
            }
            out.push_str("    }\n\n");
            out.push_str("    location ~ /\\. {\n");
            out.push_str("        deny all;\n");
            out.push_str("    }\n");
        }
        SiteKind::Php => {
            let target = php_target(
                spec.php.as_ref().expect("校验保证 php 有目标"),
                known_php_sockets,
            )?;
            // 伪静态模板是代码常量：只改变 `try_files` 的 index 目标，不拼接
            // 用户输入。未知值在 validate 已被拒绝，这里按默认模板兜底。
            let index = match spec.rewrite.as_deref() {
                Some("wordpress") => "/index.php?$args",
                Some("thinkphp") => "/index.php?s=$uri&$args",
                _ => "/index.php?$query_string",
            };
            out.push_str("    location / {\n");
            out.push_str(&format!("        try_files $uri $uri/ {index};\n"));
            out.push_str("    }\n\n");
            out.push_str("    location ~ \\.php$ {\n");
            out.push_str("        include fastcgi_params;\n");
            out.push_str(
                "        fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;\n",
            );
            out.push_str(&format!("        fastcgi_pass {target};\n"));
            out.push_str("    }\n\n");
            out.push_str("    location ~ /\\. {\n");
            out.push_str("        deny all;\n");
            out.push_str("    }\n");
        }
        SiteKind::Proxy => {
            let proxy = spec.proxy.as_ref().expect("校验保证 proxy 有 upstream");
            render_proxy(proxy, out);
        }
        _ => unreachable!("未上线类型已提前返回"),
    }
    Ok(())
}

/// `fastcgi_pass` 的渲染。决策全部交给 `php::resolve`：
///
/// - 显式 socket 原样渲染（与修复前逐字相同）；
/// - 只给版本时必须命中 `known` 里已确认存在的候选，否则报错——不再
///   按版本猜 `/run/php/php<version>-fpm.sock`（RHEL / Rocky / Alma 的默认池是
///   `/run/php-fpm/www.sock`，猜错的结果是 `nginx -t` 通过、运行期整站 502）。
fn php_target(php: &PhpTarget, known_php_sockets: &[String]) -> Result<String, String> {
    crate::php::resolve(php, known_php_sockets).map_err(|e| e.to_string())
}

fn render_proxy(proxy: &ProxyTarget, out: &mut String) {
    let send_host = proxy.send_host.as_deref().unwrap_or("$host");
    out.push_str("    location / {\n");
    out.push_str(&format!("        proxy_pass http://{};\n", proxy.upstream));
    out.push_str(&format!("        proxy_set_header Host {send_host};\n"));
    out.push_str("        proxy_set_header X-Real-IP $remote_addr;\n");
    out.push_str("        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;\n");
    out.push_str("        proxy_set_header X-Forwarded-Proto $scheme;\n");
    out.push_str("    }\n");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{ContainerRef, Https, Origin, PhpTarget, ProxyTarget};

    const SITE_ROOT: &str = "/var/lib/zaobot/nginx";
    const WAF: &str = "/var/lib/zaobot/waf/server.conf";
    const ACME: &str = "/var/lib/zaobot/nginx/acme";

    fn ctx(waf: bool) -> GenCtx {
        let c = GenCtx::new(SITE_ROOT).with_acme_webroot(ACME);
        if waf { c.with_waf(WAF) } else { c }
    }

    fn static_spec(domain: &str, root: &str) -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Static, domain);
        s.root = Some(root.into());
        s
    }

    fn php_spec(domain: &str, root: &str, socket: Option<&str>) -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Php, domain);
        s.root = Some(root.into());
        s.php = Some(PhpTarget {
            version: Some("8.3".into()),
            socket: socket.map(str::to_string),
        });
        s
    }

    /// 只给版本、不给 socket 的 PHP 站点（审计 S2 的触发形态）。
    fn php_spec_version_only(domain: &str, root: &str, version: &str) -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Php, domain);
        s.root = Some(root.into());
        s.php = Some(PhpTarget {
            version: Some(version.into()),
            socket: None,
        });
        s
    }

    /// 按「宿主上已确认存在的 socket」跑一次生成：不碰本机 FS，结果只由入参决定。
    fn generate_with(spec: &SiteSpec, known: &[&str]) -> Result<String, String> {
        let known: Vec<String> = known.iter().map(|s| s.to_string()).collect();
        generate_with_php_sockets(spec, &ctx(false), &known)
    }

    fn proxy_spec(domain: &str, upstream: &str, send_host: Option<&str>) -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Proxy, domain);
        s.proxy = Some(ProxyTarget {
            upstream: upstream.into(),
            send_host: send_host.map(str::to_string),
        });
        s
    }

    fn https_files(cert: &str, key: &str, hsts: bool) -> Https {
        Https::Files(crate::spec::HttpsFiles {
            cert: cert.into(),
            key: key.into(),
            hsts,
        })
    }

    fn redirect(target: &str, status: u16) -> crate::spec::RedirectTarget {
        crate::spec::RedirectTarget {
            target: target.into(),
            status,
        }
    }

    #[test]
    fn redirect_overrides_kind_content_even_without_root() {
        let mut spec = SiteSpec::new(SiteKind::Static, "old.example.com");
        spec.redirect = Some(redirect("https://new.example.com/new", 301));
        spec.snippets = vec!["should-not-be-included".into()];
        let got = generate(&spec, &ctx(true)).unwrap();
        assert!(
            got.contains("return 301 https://new.example.com/new;"),
            "{got}"
        );
        assert!(got.contains("/.well-known/acme-challenge/"), "{got}");
        assert!(!got.contains("root /var/www"), "{got}");
        assert!(!got.contains("try_files"), "{got}");
        assert!(!got.contains("snippets/"), "{got}");
        assert!(!got.contains("waf/server.conf"), "{got}");
    }

    #[test]
    fn redirect_with_https_redirects_both_80_and_443_to_target() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        spec.redirect = Some(redirect("https://new.example.com/", 302));
        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got.matches("server {").count(), 2, "{got}");
        assert_eq!(
            got.matches("return 302 https://new.example.com/;").count(),
            2,
            "{got}"
        );
        assert!(!got.contains("https://$host$request_uri"), "{got}");
    }

    #[test]
    fn spa_static_falls_back_to_index_html() {
        let mut spec = static_spec("spa.example.com", "/srv/spa");
        spec.spa = true;
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(got.contains("try_files $uri $uri/ /index.html;"), "{got}");
        assert!(!got.contains("=404"), "{got}");
    }

    #[test]
    fn golden_php_socket_with_waf() {
        let spec = php_spec(
            "example.com",
            "/var/www/example.com",
            Some("/run/php/php8.3-fpm.sock"),
        );
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/php-socket.conf"));
    }

    #[test]
    fn golden_php_tcp_without_waf() {
        let spec = php_spec("tcp.example.com", "/var/www/tcp", Some("127.0.0.1:9000"));
        let got = generate(&spec, &ctx(false)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/php-tcp.conf"));
    }

    #[test]
    fn golden_proxy_default_send_host() {
        let spec = proxy_spec("app.example.com", "127.0.0.1:3000", None);
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/proxy-default.conf"));
    }

    #[test]
    fn golden_proxy_explicit_send_host() {
        let spec = proxy_spec(
            "app2.example.com",
            "app.internal:8080",
            Some("internal.example"),
        );
        let got = generate(&spec, &ctx(false)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/proxy-send-host.conf"));
    }

    #[test]
    fn golden_static_with_snippets() {
        let mut spec = static_spec("snippets.example.com", "/srv/snippets");
        spec.snippets = vec!["proxy-headers".into(), "security-headers".into()];
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/snippets.conf"));
    }

    #[test]
    fn snippets_follow_waf_and_precede_kind_content_in_order() {
        let mut spec = static_spec("a.example.com", "/srv/a");
        spec.snippets = vec!["first".into(), "second".into()];
        let got = generate(&spec, &ctx(true)).unwrap();
        let waf_at = got
            .find("include /var/lib/zaobot/waf/server.conf;")
            .unwrap();
        let first_at = got
            .find("include /var/lib/zaobot/nginx/snippets/first.conf;")
            .unwrap();
        let second_at = got
            .find("include /var/lib/zaobot/nginx/snippets/second.conf;")
            .unwrap();
        let location_at = got.find("    location / {").unwrap();
        assert!(
            waf_at < first_at && first_at < second_at && second_at < location_at,
            "片段必须在 WAF 之后、类型内容之前且保持数组顺序：\n{got}"
        );
        assert_eq!(
            got.matches("    include /var/lib/zaobot/nginx/snippets/")
                .count(),
            2,
            "每项一行：\n{got}"
        );
    }

    #[test]
    fn snippets_reach_the_tls_content_block() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        spec.snippets = vec!["tls-extra".into()];
        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got.matches("server {").count(), 2, "{got}");
        assert_eq!(
            got.matches("    include /var/lib/zaobot/nginx/snippets/tls-extra.conf;")
                .count(),
            1,
            "内容块必须有片段：\n{got}"
        );
        // 80 跳转块只有 ACME 与 301：片段里有 location 时会与 `location /`
        // 冲突，所以不放进去。
        let redirect_block = got.split("server {").nth(1).unwrap();
        let redirect_block = redirect_block.split("}\n").next().unwrap();
        assert!(!redirect_block.contains("/snippets/"), "{redirect_block}");
        assert!(
            redirect_block.contains("location /.well-known/acme-challenge/"),
            "{redirect_block}"
        );
    }

    #[test]
    fn no_snippets_means_no_include_lines() {
        let spec = static_spec("a.example.com", "/srv/a");
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(!got.contains("/snippets/"), "{got}");
        assert!(!got.contains("snippets"), "{got}");
    }

    #[test]
    fn invalid_snippet_name_fails_before_rendering() {
        let mut spec = static_spec("a.example.com", "/srv/a");
        spec.snippets = vec!["../escape".into()];
        let err = generate(&spec, &ctx(false)).unwrap_err();
        assert!(err.contains("snippets"), "{err}");
    }

    #[test]
    fn golden_static_with_waf() {
        let spec = static_spec("static.example.com", "/srv/static");
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/static-waf.conf"));
    }

    #[test]
    fn golden_static_without_waf() {
        let spec = static_spec("static2.example.com", "/srv/static2");
        let got = generate(&spec, &ctx(false)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/static-no-waf.conf"));
    }

    #[test]
    fn golden_html_with_waf() {
        let mut spec = static_spec("html.example.com", "/srv/html");
        spec.kind = SiteKind::Html;
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got, include_str!("../tests/golden/html-waf.conf"));
    }

    #[test]
    fn golden_https_static_without_hsts() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        spec.https = Some(https_files(
            "/etc/letsencrypt/live/secure.example.com/fullchain.pem",
            "/etc/letsencrypt/live/secure.example.com/privkey.pem",
            false,
        ));
        let c = ctx(true).with_nginx_version((1, 26, 1));
        let got = generate(&spec, &c).unwrap();
        assert_eq!(got, include_str!("../tests/golden/https-static.conf"));
    }

    #[test]
    fn golden_https_proxy_with_hsts() {
        let mut spec = proxy_spec("app.example.com", "127.0.0.1:3000", None);
        spec.https = Some(https_files(
            "/etc/ssl/app/fullchain.pem",
            "/etc/ssl/app/privkey.pem",
            true,
        ));
        let c = ctx(true).with_nginx_version((1, 24, 0));
        let got = generate(&spec, &c).unwrap();
        assert_eq!(got, include_str!("../tests/golden/https-proxy.conf"));
    }

    #[test]
    fn waf_include_is_exactly_the_scanned_line() {
        let spec = static_spec("a.example.com", "/srv/a");
        let got = generate(&spec, &ctx(true)).unwrap();
        let needle = format!("include {}/waf/server.conf;", "/var/lib/zaobot");
        assert!(
            got.lines().any(|l| l.trim() == needle),
            "缺少 WAF include：{got}"
        );
        let without = generate(&spec, &ctx(false)).unwrap();
        assert!(!without.contains("waf/server.conf"), "{without}");
    }

    #[test]
    fn php_version_only_is_refused_when_no_socket_is_confirmed() {
        // 审计 S2：只给版本时不再按发行版猜路径。RHEL / Rocky / Alma 的默认池是
        // /run/php-fpm/www.sock，猜成 Debian 路径的结果是 nginx -t 通过、运行期 502。
        let spec = php_spec_version_only("blog.example.com", "/var/www/blog", "8.2");
        let err = generate(&spec, &ctx(false)).unwrap_err();
        assert!(err.contains("php_socket"), "{err}");
        assert!(err.contains("/run/php/php8.2-fpm.sock"), "{err}");
        assert!(err.contains("/run/php-fpm/www.sock"), "{err}");
    }

    #[test]
    fn php_version_only_uses_the_probed_debian_pool() {
        let spec = php_spec_version_only("blog.example.com", "/var/www/blog", "8.2");
        let got = generate_with(&spec, &["/run/php/php8.2-fpm.sock"]).unwrap();
        assert!(
            got.contains("fastcgi_pass unix:/run/php/php8.2-fpm.sock;"),
            "{got}"
        );
        assert!(got.contains("index index.php index.html;"), "{got}");
        assert!(got.contains("SCRIPT_FILENAME"), "{got}");
    }

    #[test]
    fn php_version_only_uses_the_probed_rhel_pool() {
        let spec = php_spec_version_only("rocky.example.com", "/var/www/rocky", "8.3");
        let got = generate_with(&spec, &["/run/php-fpm/www.sock"]).unwrap();
        assert!(
            got.contains("fastcgi_pass unix:/run/php-fpm/www.sock;"),
            "{got}"
        );
        assert!(!got.contains("/run/php/php8.3-fpm.sock"), "{got}");
    }

    #[test]
    fn php_version_only_prefers_the_versioned_pool_when_both_exist() {
        let spec = php_spec_version_only("a.example.com", "/srv/a", "8.3");
        let got = generate_with(
            &spec,
            &["/run/php-fpm/www.sock", "/run/php/php8.3-fpm.sock"],
        )
        .unwrap();
        assert!(
            got.contains("fastcgi_pass unix:/run/php/php8.3-fpm.sock;"),
            "{got}"
        );
    }

    #[test]
    fn php_version_only_ignores_a_probed_socket_of_another_version() {
        let spec = php_spec_version_only("a.example.com", "/srv/a", "8.3");
        let err = generate_with(&spec, &["/run/php/php8.2-fpm.sock"]).unwrap_err();
        assert!(err.contains("php_socket"), "{err}");
    }

    #[test]
    fn php_version_with_patch_number_matches_the_major_minor_pool() {
        let spec = php_spec_version_only("a.example.com", "/srv/a", "8.3.10");
        let got = generate_with(&spec, &["/run/php/php8.3-fpm.sock"]).unwrap();
        assert!(
            got.contains("fastcgi_pass unix:/run/php/php8.3-fpm.sock;"),
            "{got}"
        );
    }

    #[test]
    fn php_explicit_socket_is_byte_identical_with_or_without_a_probe() {
        let spec = php_spec("u.example.com", "/srv/u", Some("/run/php/php8.3-fpm.sock"));
        let plain = generate(&spec, &ctx(false)).unwrap();
        let probed = generate_with(&spec, &["/run/php-fpm/www.sock"]).unwrap();
        assert_eq!(probed, plain, "显式 socket 的产物不能被探测结果改变");
        assert!(
            plain.contains("fastcgi_pass unix:/run/php/php8.3-fpm.sock;"),
            "{plain}"
        );
    }

    #[test]
    fn php_socket_decision_reaches_the_tls_block_too() {
        let mut spec = php_spec_version_only("secure.example.com", "/srv/secure", "8.3");
        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));
        let got = generate_with(&spec, &["/run/php-fpm/www.sock"]).unwrap();
        assert_eq!(
            got.matches("fastcgi_pass unix:/run/php-fpm/www.sock;")
                .count(),
            1,
            "{got}"
        );
        // 未确认时 443 块同样要挡住，不能只挡 80 块。
        let err = generate(&spec, &ctx(false)).unwrap_err();
        assert!(err.contains("php_socket"), "{err}");

        // 同一份 HTTPS 规格，显式 socket 时无探测也能生成，且只渲染一次。
        let mut explicit = spec.clone();
        explicit.php = Some(PhpTarget {
            version: Some("8.3".into()),
            socket: Some("/run/php/php8.3-fpm.sock".into()),
        });
        let got = generate(&explicit, &ctx(false)).unwrap();
        assert_eq!(
            got.matches("fastcgi_pass unix:/run/php/php8.3-fpm.sock;")
                .count(),
            1,
            "{got}"
        );
    }

    #[test]
    fn generate_probing_host_matches_plain_generate_for_explicit_sockets() {
        let spec = php_spec("u.example.com", "/srv/u", Some("/run/php/php8.3-fpm.sock"));
        let plain = generate(&spec, &ctx(false)).unwrap();
        let probed = generate_probing_host(&spec, &ctx(false)).unwrap();
        assert_eq!(probed, plain, "现探本机不能改变显式 socket 的产物");
    }

    #[test]
    fn generate_probing_host_never_guesses_for_version_only() {
        // 本机装没装 php-fpm、装的是哪种池都不影响断言：要么命中本机真实存在
        // 的候选池，要么拒绝生成让用户显式指定——不会出现「按版本猜的路径」。
        let spec = php_spec_version_only("a.example.com", "/srv/a", "8.3");
        let known = php::probe_all();
        match generate_probing_host(&spec, &ctx(false)) {
            Ok(got) => {
                let chosen = php::socket_candidates(Some("8.3"))
                    .into_iter()
                    .find(|candidate| known.iter().any(|k| k == candidate))
                    .expect("Ok 说明命中了一个候选池");
                assert!(
                    got.contains(&format!("fastcgi_pass unix:{chosen};")),
                    "生成结果必须用探测到的 {chosen}：{got}"
                );
            }
            Err(err) => assert!(err.contains("php_socket"), "{err}"),
        }
    }

    #[test]
    fn empty_probe_list_behaves_exactly_like_generate() {
        let spec = php_spec_version_only("a.example.com", "/srv/a", "8.3");
        let a = generate(&spec, &ctx(false)).unwrap_err();
        let b = generate_with_php_sockets(&spec, &ctx(false), &[]).unwrap_err();
        assert_eq!(a, b);
    }

    #[test]
    fn redirect_only_php_site_does_not_need_a_confirmed_socket() {
        let mut spec = php_spec_version_only("old.example.com", "/srv/old", "8.3");
        spec.redirect = Some(redirect("https://new.example.com/", 301));
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(!got.contains("fastcgi_pass"), "{got}");
    }

    #[test]
    fn php_rewrite_presets_only_change_try_files() {
        for (preset, target) in [
            ("wordpress", "/index.php?$args"),
            ("laravel", "/index.php?$query_string"),
            ("thinkphp", "/index.php?s=$uri&$args"),
        ] {
            let mut spec = php_spec(
                "rw.example.com",
                "/srv/rw",
                Some("/run/php/php8.3-fpm.sock"),
            );
            spec.rewrite = Some(preset.into());
            let got = generate(&spec, &ctx(false)).unwrap();
            assert!(
                got.contains(&format!("try_files $uri $uri/ {target};")),
                "{preset}: {got}"
            );
            assert!(
                got.contains("fastcgi_pass unix:/run/php/php8.3-fpm.sock;"),
                "{preset}: {got}"
            );
            assert!(!got.contains("if ("), "预设不能生成 if：{got}");
        }
    }

    #[test]
    fn php_accepts_unix_prefix_and_renders_once() {
        let spec = php_spec("u.example.com", "/srv/u", Some("unix:/run/php/x.sock"));
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(got.contains("fastcgi_pass unix:/run/php/x.sock;"), "{got}");
        assert!(!got.contains("unix:unix:"), "{got}");
    }

    #[test]
    fn proxy_has_the_four_forwarding_headers() {
        let spec = proxy_spec("p.example.com", "127.0.0.1:8080", None);
        let got = generate(&spec, &ctx(false)).unwrap();
        for line in [
            "proxy_pass http://127.0.0.1:8080;",
            "proxy_set_header Host $host;",
            "proxy_set_header X-Real-IP $remote_addr;",
            "proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;",
            "proxy_set_header X-Forwarded-Proto $scheme;",
        ] {
            assert!(got.contains(line), "缺 {line}：\n{got}");
        }
        // 反代不生成 . deny：应用自己处理点文件（M16-01 的决定）。
        assert!(!got.contains("location ~ /\\. {"), "{got}");
    }

    #[test]
    fn aliases_listen_and_max_body_reach_the_config() {
        let mut spec = static_spec("a.example.com", "/srv/a");
        spec.aliases = vec!["www.a.example.com".into()];
        spec.listen = Some("8080".into());
        spec.max_body = Some("50m".into());
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(
            got.contains("server_name a.example.com www.a.example.com;"),
            "{got}"
        );
        assert!(got.contains("listen 8080;"), "{got}");
        assert!(got.contains("listen [::]:8080;"), "{got}");
        assert!(got.contains("client_max_body_size 50m;"), "{got}");
    }

    #[test]
    fn meta_line_is_in_the_header_and_reads_back() {
        let mut spec = proxy_spec("app.example.com", "127.0.0.1:3000", None);
        spec.origin = Some(Origin::Docker);
        spec.container = Some(ContainerRef {
            name: "web-1".into(),
            port: 3000,
        });
        spec.remark = Some("来自容器 web-1".into());
        let got = generate(&spec, &ctx(true)).unwrap();
        let back = crate::spec::parse_meta(&got).unwrap().unwrap();
        assert_eq!(back, spec);
        assert!(got.starts_with("# 由 ZaoBot 生成"), "{got}");
    }

    #[test]
    fn unsupported_kinds_fail_with_a_clear_message() {
        for kind in [
            SiteKind::Java,
            SiteKind::Node,
            SiteKind::Go,
            SiteKind::Python,
            SiteKind::Other,
        ] {
            let mut spec = SiteSpec::new(kind, "x.example.com");
            spec.root = Some("/srv/x".into());
            let err = generate(&spec, &ctx(false)).unwrap_err();
            assert!(err.contains("尚未上线"), "{err}");
        }
    }

    #[test]
    fn invalid_upstream_is_rejected_before_rendering() {
        let spec = proxy_spec("p.example.com", "http://127.0.0.1:3000", None);
        let err = generate(&spec, &ctx(false)).unwrap_err();
        assert!(err.contains("http://"), "{err}");
    }

    #[test]
    fn invalid_waf_path_is_rejected() {
        let spec = static_spec("a.example.com", "/srv/a");
        let bad = GenCtx::new(SITE_ROOT).with_waf("relative/waf.conf");
        assert!(generate(&spec, &bad).unwrap_err().contains("waf_include"));
    }

    #[test]
    fn relative_site_root_is_rejected() {
        let spec = static_spec("a.example.com", "/srv/a");
        let err = generate(&spec, &GenCtx::new("nginx")).unwrap_err();
        assert!(err.contains("site_root"), "{err}");
    }

    // ---------------- 修订段（HTTPS / ACME） ----------------

    #[test]
    fn plain_http_site_still_gets_the_acme_location() {
        let spec = static_spec("plain.example.com", "/srv/plain");
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(
            got.contains(
                "location /.well-known/acme-challenge/ { root /var/lib/zaobot/nginx/acme; }"
            ),
            "{got}"
        );
        assert_eq!(
            got.matches("location /.well-known/acme-challenge/").count(),
            1,
            "纯 HTTP 站只有一个 server 块：{got}"
        );
    }

    #[test]
    fn missing_acme_webroot_means_no_location() {
        let spec = static_spec("plain.example.com", "/srv/plain");
        let got = generate(&spec, &GenCtx::new(SITE_ROOT)).unwrap();
        assert!(!got.contains("/.well-known"), "{got}");
    }

    #[test]
    fn https_makes_two_server_blocks_with_acme_in_both() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));
        let got = generate(&spec, &ctx(true)).unwrap();
        assert_eq!(got.matches("server {").count(), 2, "{got}");
        assert_eq!(
            got.matches("location /.well-known/acme-challenge/").count(),
            2,
            "两个 server 块都要留 ACME 入口：{got}"
        );
        assert!(
            got.contains("return 301 https://$host$request_uri;"),
            "{got}"
        );
        // 80 块只有 ACME 与跳转：没有日志、没有 WAF、没有类型内容。
        let http_block = got.split("server {").nth(1).unwrap();
        let http_block = http_block.split("}\n").next().unwrap();
        assert!(!http_block.contains("access_log"), "{http_block}");
        assert!(!http_block.contains("waf/server.conf"), "{http_block}");
        assert!(!http_block.contains("try_files"), "{http_block}");
    }

    #[test]
    fn https_renders_certificate_and_key_lines() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        spec.https = Some(https_files(
            "/etc/letsencrypt/live/secure.example.com/fullchain.pem",
            "/etc/letsencrypt/live/secure.example.com/privkey.pem",
            false,
        ));
        let got = generate(&spec, &ctx(false)).unwrap();
        assert!(
            got.contains(
                "    ssl_certificate /etc/letsencrypt/live/secure.example.com/fullchain.pem;\n"
            ),
            "{got}"
        );
        assert!(
            got.contains(
                "    ssl_certificate_key /etc/letsencrypt/live/secure.example.com/privkey.pem;\n"
            ),
            "{got}"
        );
        for line in [
            "ssl_protocols TLSv1.2 TLSv1.3;",
            "ssl_session_cache shared:SSL:10m;",
            "ssl_session_timeout 1d;",
            "ssl_prefer_server_ciphers off;",
        ] {
            assert!(got.contains(line), "缺 {line}：{got}");
        }
    }

    #[test]
    fn hsts_is_written_only_when_enabled() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        let c = ctx(false).with_nginx_version((1, 26, 1));

        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));
        let without = generate(&spec, &c).unwrap();
        assert!(!without.contains("Strict-Transport-Security"), "{without}");

        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", true));
        let with = generate(&spec, &c).unwrap();
        assert!(
            with.contains("add_header Strict-Transport-Security \"max-age=31536000\" always;"),
            "{with}"
        );
    }

    #[test]
    fn http2_style_follows_nginx_version() {
        let mut spec = static_spec("secure.example.com", "/srv/secure");
        spec.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));

        let new = generate(&spec, &ctx(false).with_nginx_version((1, 25, 1))).unwrap();
        assert!(new.contains("    listen 443 ssl;\n"), "{new}");
        assert!(new.contains("    http2 on;\n"), "{new}");
        assert!(!new.contains("listen 443 ssl http2;"), "{new}");

        let newer = generate(&spec, &ctx(false).with_nginx_version((1, 26, 1))).unwrap();
        assert!(newer.contains("http2 on;"), "{newer}");

        let old = generate(&spec, &ctx(false).with_nginx_version((1, 24, 0))).unwrap();
        assert!(old.contains("    listen 443 ssl http2;\n"), "{old}");
        assert!(!old.contains("http2 on;"), "{old}");

        let unknown = generate(&spec, &ctx(false)).unwrap();
        assert!(
            unknown.contains("    listen 443 ssl http2;\n"),
            "版本未知时用旧写法：{unknown}"
        );
        assert!(!unknown.contains("http2 on;"), "{unknown}");
    }

    #[test]
    fn https_and_http_render_the_same_kind_content() {
        // 同一份类型内容（try_files / fastcgi / proxy）在纯 HTTP 与 TLS 块里
        // 必须逐字一致：两个块共用渲染函数，不是复制出来的两份。
        for spec in [
            static_spec("a.example.com", "/srv/a"),
            php_spec("b.example.com", "/srv/b", Some("/run/php/php8.3-fpm.sock")),
            proxy_spec("c.example.com", "127.0.0.1:3000", None),
        ] {
            let plain = generate(&spec, &ctx(false)).unwrap();
            let mut secure = spec.clone();
            secure.https = Some(https_files("/etc/a/cert.pem", "/etc/a/key.pem", false));
            let tls = generate(&secure, &ctx(false)).unwrap();

            let body = plain
                .split("server {")
                .nth(1)
                .unwrap()
                .split_once("    access_log")
                .unwrap()
                .1;
            let tls_block = tls.split("server {").nth(2).unwrap();
            let tail = tls_block.split_once("    access_log").unwrap().1;
            assert_eq!(body, tail, "{} 的 HTTP/TLS 类型内容出现分叉", spec.domain);
        }
    }

    #[test]
    fn invalid_acme_webroot_is_rejected() {
        let spec = static_spec("a.example.com", "/srv/a");
        let bad = GenCtx::new(SITE_ROOT).with_acme_webroot("acme");
        let err = generate(&spec, &bad).unwrap_err();
        assert!(err.contains("acme_webroot"), "{err}");
    }

    #[test]
    fn nginx_version_parser_handles_suffixes_and_junk() {
        assert_eq!(
            parse_nginx_version("nginx version: nginx/1.26.1"),
            Some((1, 26, 1))
        );
        assert_eq!(
            parse_nginx_version("nginxxxx version: nginx/1.24.0 (Ubuntu)\n"),
            Some((1, 24, 0))
        );
        assert_eq!(parse_nginx_version("nginx/1.25.3.1"), Some((1, 25, 3)));
        assert_eq!(parse_nginx_version("nginx version: nginx/1.26"), None);
        assert_eq!(parse_nginx_version("command not found"), None);
        assert_eq!(parse_nginx_version(""), None);
    }
}
