//! 站点规格：一份 JSON 就是一份站点的唯一事实来源。
//!
//! 规格写在 nginx 配置的文件头（`# zaobot-meta: {...}`），跟着文件走：用户 `cp`
//! 一份配置到另一台机器，规格也一起过去；面板库丢了，规格还在文件里。
//!
//! 本期只实现 `php` / `proxy` / `static` / `html` 四种生成器；其余类型在枚举里
//! **保留**（前端要显示「未上线」），生成时返回「该站点类型尚未上线」。
//!
//! `parse_meta` 与 `parse_conf` 是两条独立的读取路径：
//! - `parse_conf` 读**别人的** nginx 配置（手写的、导入的），只回答域名/根目录等；
//! - `parse_meta` 只读我们自己的 JSON 头，读不懂就是外部配置，不做「尽力而为」的
//!   反推——反推出来的错误规格会被下一次保存写进真实配置（ADR-017 决策一）。

use serde::{Deserialize, Serialize};

/// 文件头前缀。生成时一行 JSON；解析时按行找这个前缀。
pub const META_PREFIX: &str = "# zaobot-meta: ";

/// 只看前这么多行。文件头正常是前两行，40 行给了用户写注释头的余量；
/// 再往后出现 `zaobot-meta` 更可能是正文里随手写的说明。
pub const META_SCAN_LINES: usize = 40;

/// 规格版本。当前恒为 1；读到不认识的版本按「外部配置」处理。
pub const SPEC_VERSION: u32 = 1;

/// 站点类型。枚举保留全部类型，生成器只认本期上线的四种。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteKind {
    Php,
    Proxy,
    Static,
    Html,
    Java,
    Node,
    Go,
    Python,
    Other,
}

impl SiteKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SiteKind::Php => "php",
            SiteKind::Proxy => "proxy",
            SiteKind::Static => "static",
            SiteKind::Html => "html",
            SiteKind::Java => "java",
            SiteKind::Node => "node",
            SiteKind::Go => "go",
            SiteKind::Python => "python",
            SiteKind::Other => "other",
        }
    }

    /// 从剧本参数（小写字符串）解析。不认识返回 `None`，由调用方报参数错误。
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim().to_ascii_lowercase().as_str() {
            "php" => SiteKind::Php,
            "proxy" => SiteKind::Proxy,
            "static" => SiteKind::Static,
            "html" => SiteKind::Html,
            "java" => SiteKind::Java,
            "node" => SiteKind::Node,
            "go" => SiteKind::Go,
            "python" => SiteKind::Python,
            "other" => SiteKind::Other,
            _ => return None,
        })
    }

    /// 本期是否有生成器。
    pub fn is_implemented(self) -> bool {
        matches!(
            self,
            SiteKind::Php | SiteKind::Proxy | SiteKind::Static | SiteKind::Html
        )
    }

    /// 需要站点根目录的类型。
    pub fn needs_root(self) -> bool {
        matches!(self, SiteKind::Php | SiteKind::Static | SiteKind::Html)
    }
}

/// 站点来源。Docker = 从容器页「接入网站」创建的反代。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    #[default]
    ZaoBot,
    Import,
    Docker,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::ZaoBot => "zaobot",
            Origin::Import => "import",
            Origin::Docker => "docker",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim().to_ascii_lowercase().as_str() {
            "" | "zaobot" => Origin::ZaoBot,
            "import" => Origin::Import,
            "docker" => Origin::Docker,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhpTarget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProxyTarget {
    pub upstream: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_host: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerRef {
    pub name: String,
    pub port: u16,
}

/// 整站重定向。启用后所有非 ACME 请求都返回一条 301/302；
/// 站点原有类型、根目录与 PHP 配置保留，关闭重定向后立即恢复。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedirectTarget {
    /// 绝对 http(s) URL；校验会拒绝空白、引号、分号、花括号与 `$`。
    pub target: String,
    #[serde(default = "default_redirect_status")]
    pub status: u16,
}

fn default_redirect_status() -> u16 {
    301
}

/// HTTPS 的证书文件。`cert_id` 由 server / 前端在写规格**之前**解析成路径：
/// `crates/sites` 不认识证书库（ADR-017 决策四）。
///
/// `hsts` 缺省关闭——开启后浏览器一年内拒绝该域名的 HTTP 访问，
/// 只有确认全站 HTTPS 之后才该打开。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpsFiles {
    pub cert: String,
    pub key: String,
    #[serde(default)]
    pub hsts: bool,
}

/// 站点规格里的 HTTPS 形态。当前只有「引用宿主文件」一种：
/// 证书的存储位置（上传 / ACME / 宿主已有）由证书库负责，规格只记路径。
///
/// 序列化形状：`{"files":{"cert":"…","key":"…","hsts":false}}`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub enum Https {
    Files(HttpsFiles),
}

/// 一份站点规格。字段顺序就是 JSON 里的顺序（黄金测试与文件头都依赖它）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SiteSpec {
    /// 规格版本；当前只认 1。
    pub v: u32,
    pub kind: SiteKind,
    pub domain: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remark: Option<String>,
    /// static / html / php 的站点根目录
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    /// 监听端口，缺省 80
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php: Option<PhpTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<ContainerRef>,
    /// HTTPS 层。`None` = 纯 HTTP；`Some(files)` 生成 80 → 443 的两个
    /// server 块（80 块只留 ACME 与跳转）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https: Option<Https>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body: Option<String>,
    /// 本站 server 块引用的自定义片段名（不含 `.conf`），按数组顺序 include。
    /// 文件在 `<site_root>/snippets/<name>.conf`（ADR-017 决策七）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snippets: Vec<String>,
    /// 整站重定向；`Some` 时生成器忽略类型内容、根目录、PHP、WAF 与片段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<RedirectTarget>,
    /// static / html 的 SPA 回退：未知路径交给 `/index.html` 而不是 404。
    #[serde(default, skip_serializing_if = "is_false")]
    pub spa: bool,
    /// PHP 固定伪静态模板：`wordpress` / `laravel` / `thinkphp`。
    /// 只允许白名单内的固定生成片段，不接受任意 nginx 配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl SiteSpec {
    /// 一个新规格的最小形态。`kind` 与 `domain` 是必填的，其余由调用方补。
    pub fn new(kind: SiteKind, domain: impl Into<String>) -> Self {
        Self {
            v: SPEC_VERSION,
            kind,
            domain: domain.into(),
            aliases: Vec::new(),
            remark: None,
            root: None,
            listen: None,
            php: None,
            proxy: None,
            origin: None,
            container: None,
            https: None,
            max_body: None,
            snippets: Vec::new(),
            redirect: None,
            spa: false,
            rewrite: None,
        }
    }

    /// `server_name` 的全部名字（主域名在前）。
    pub fn server_names(&self) -> Vec<&str> {
        let mut v = Vec::with_capacity(1 + self.aliases.len());
        v.push(self.domain.as_str());
        v.extend(self.aliases.iter().map(String::as_str));
        v
    }

    pub fn listen_port(&self) -> &str {
        self.listen.as_deref().unwrap_or("80")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetaError {
    message: String,
}

impl MetaError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MetaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MetaError {}

/// 读文件头里的规格。
///
/// - 前 40 行没有前缀 → `Ok(None)`（外部配置）
/// - 有前缀但 JSON 坏 / 字段不认识 → `Err`（**不静默当外部**：那等于把一份
///   面板写过又手改坏的规格当成别人的配置，下一次保存会悄悄丢字段）
/// - `v` 不认识 → `Ok(None)`，按外部配置处理（ADR-017 决策一）
pub fn parse_meta(text: &str) -> Result<Option<SiteSpec>, MetaError> {
    for line in text.lines().take(META_SCAN_LINES) {
        let trimmed = line.trim_start();
        let Some(json) = trimmed.strip_prefix(META_PREFIX) else {
            continue;
        };
        let spec: SiteSpec = serde_json::from_str(json.trim())
            .map_err(|e| MetaError::new(format!("zaobot-meta 不是合法规格：{e}")))?;
        if spec.v != SPEC_VERSION {
            return Ok(None);
        }
        return Ok(Some(spec));
    }
    Ok(None)
}

/// 生成文件头那一行（不含换行）。与 `parse_meta` 往返相等。
pub fn render_meta(spec: &SiteSpec) -> String {
    let json = serde_json::to_string(spec).expect("SiteSpec 只含可序列化字段");
    format!("{META_PREFIX}{json}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn php(domain: &str) -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Php, domain);
        s.root = Some("/var/www/example.com".into());
        s.php = Some(PhpTarget {
            version: Some("8.3".into()),
            socket: None,
        });
        s
    }

    fn proxy(domain: &str) -> SiteSpec {
        let mut s = SiteSpec::new(SiteKind::Proxy, domain);
        s.proxy = Some(ProxyTarget {
            upstream: "127.0.0.1:3000".into(),
            send_host: Some("app.internal".into()),
        });
        s.origin = Some(Origin::Docker);
        s.container = Some(ContainerRef {
            name: "web-1".into(),
            port: 3000,
        });
        s
    }

    #[test]
    fn meta_roundtrips_every_implemented_kind() {
        let mut html = SiteSpec::new(SiteKind::Html, "static.example.com");
        html.root = Some("/srv/site".into());
        html.aliases = vec!["www.static.example.com".into()];
        html.remark = Some("静态站".into());
        let cases = [php("example.com"), proxy("app.example.com"), html];
        for spec in cases {
            let line = render_meta(&spec);
            assert!(line.starts_with(META_PREFIX));
            assert!(!line.contains('\n'), "meta 必须单行");
            let text = format!("# 由 ZaoBot 生成\n{line}\nserver {{}}\n");
            let back = parse_meta(&text).unwrap().expect("应读回规格");
            assert_eq!(back, spec);
            assert_eq!(render_meta(&back), line, "往返必须逐字相等");
        }
    }

    #[test]
    fn meta_rejects_unknown_fields_instead_of_dropping_them() {
        let text =
            "# zaobot-meta: {\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\",\"future\":1}\n";
        let err = parse_meta(text).unwrap_err();
        assert!(err.to_string().contains("future"), "{err}");
    }

    #[test]
    fn meta_bad_json_is_an_error_not_external() {
        let err = parse_meta("# zaobot-meta: {oops\n").unwrap_err();
        assert!(err.to_string().contains("zaobot-meta"), "{err}");
    }

    #[test]
    fn meta_without_prefix_is_external_config() {
        assert_eq!(parse_meta("server { listen 80; }\n").unwrap(), None);
    }

    #[test]
    fn meta_is_found_after_other_header_comments() {
        let text = "# 说明一\n# 说明二\n# zaobot-meta: {\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\"}\n";
        assert_eq!(parse_meta(text).unwrap().unwrap().domain, "a.com");
    }

    #[test]
    fn meta_beyond_forty_lines_is_ignored() {
        let mut text = String::new();
        for _ in 0..40 {
            text.push_str("# filler\n");
        }
        text.push_str("# zaobot-meta: {\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\"}\n");
        assert_eq!(parse_meta(&text).unwrap(), None);
    }

    #[test]
    fn unknown_spec_version_is_treated_as_external() {
        let text = "# zaobot-meta: {\"v\":2,\"kind\":\"static\",\"domain\":\"a.com\"}\n";
        assert_eq!(parse_meta(text).unwrap(), None);
    }

    #[test]
    fn https_files_serialize_as_lowercase_files_object_and_roundtrip() {
        let mut spec = SiteSpec::new(SiteKind::Static, "secure.example.com");
        spec.root = Some("/srv/secure".into());
        spec.https = Some(Https::Files(HttpsFiles {
            cert: "/etc/letsencrypt/live/secure.example.com/fullchain.pem".into(),
            key: "/etc/letsencrypt/live/secure.example.com/privkey.pem".into(),
            hsts: true,
        }));

        let line = render_meta(&spec);
        assert!(line.contains("\"https\":{\"files\":{"), "{line}");
        assert!(line.contains("\"hsts\":true"), "{line}");

        let back = parse_meta(&format!("# 头\n{line}\n"))
            .unwrap()
            .expect("应读回规格");
        assert_eq!(back, spec);
        assert_eq!(render_meta(&back), line);
    }

    #[test]
    fn https_hsts_defaults_to_false() {
        let text = concat!(
            "# zaobot-meta: {\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\",",
            "\"https\":{\"files\":{\"cert\":\"/etc/a/cert.pem\",\"key\":\"/etc/a/key.pem\"}}}\n"
        );
        let spec = parse_meta(text).unwrap().unwrap();
        match spec.https.unwrap() {
            Https::Files(files) => {
                assert!(!files.hsts);
                assert_eq!(files.cert, "/etc/a/cert.pem");
                assert_eq!(files.key, "/etc/a/key.pem");
            }
        }
    }

    #[test]
    fn https_rejects_unknown_fields_and_bad_shapes() {
        for raw in [
            r#"{"files":{"cert":"/a","key":"/b","future":1}}"#,
            r#"{"files":{"cert":"/a","key":"/b"},"extra":1}"#,
            r#"{"upload":{"cert":"/a","key":"/b"}}"#,
            r#"true"#,
        ] {
            let text = format!(
                "# zaobot-meta: {{\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\",\"https\":{raw}}}\n"
            );
            assert!(parse_meta(&text).is_err(), "{raw} 应被拒");
        }
    }

    #[test]
    fn snippets_roundtrip_and_are_omitted_when_empty() {
        let mut spec = php("blog.example.com");
        spec.snippets = vec!["proxy-headers".into(), "security_headers-2".into()];

        let line = render_meta(&spec);
        assert!(
            line.contains("\"snippets\":[\"proxy-headers\",\"security_headers-2\"]"),
            "{line}"
        );
        let back = parse_meta(&format!("# 头\n{line}\n")).unwrap().unwrap();
        assert_eq!(back, spec);
        assert_eq!(render_meta(&back), line, "含片段的规格往返必须逐字相等");

        // 空列表不写进 JSON：既有黄金文件的 meta 一行不能变。
        let empty = SiteSpec::new(SiteKind::Static, "plain.example.com");
        assert!(!render_meta(&empty).contains("snippets"));
        // 旧配置（没有 snippets 字段）照常读回空列表。
        let old = parse_meta(
            "# zaobot-meta: {\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\",\"root\":\"/srv/a\"}\n",
        )
        .unwrap()
        .unwrap();
        assert!(old.snippets.is_empty());
    }

    #[test]
    fn snippets_reject_unknown_shapes_instead_of_dropping_them() {
        for raw in [r#""proxy-headers""#, r#"{"name":"proxy-headers"}"#] {
            let text = format!(
                "# zaobot-meta: {{\"v\":1,\"kind\":\"static\",\"domain\":\"a.com\",\"snippets\":{raw}}}\n"
            );
            assert!(parse_meta(&text).is_err(), "{raw} 应被拒");
        }
    }
}
