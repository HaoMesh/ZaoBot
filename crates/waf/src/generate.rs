//! nginx 配置生成。三份文本分别落在
//! `<data_dir>/waf/{http,server,ip-lists}.conf`（落盘由 S-04b 负责）。
//!
//! 生成是纯函数：只吃 [`WafSettings`] 与 [`WafPaths`]，只吐字符串。
//! 用户输入在 [`WafSettings::validate`] 已经过字符集检查，这里不再「转义」，
//! 直接拼接——拒绝比转义可预测。
//!
//! 两个上下文：
//!
//! - `http.conf` 被 `00-zaobot.conf` include，属于 **http 上下文**：
//!   `server_tokens`、超时、IP 名单、限流区、`log_format`、全部 `map`。
//! - `server.conf` 被面板管理的站点 server 块 include：`access_log`、限流应用、
//!   六个 `if` 拦截。include 行由站点模板（S-04b）写。
//!
//! `enabled=false` 时两份主文件只留中性指令/注释；`ip-lists.conf` 照常输出，
//! 于是「只封 IP、不开 WAF」也能工作。

use crate::settings::{
    RuleTarget, UriExemption, UriMatch, WafSettings, builtin_pattern, builtin_target,
};

/// 生成所需的路径。`data_dir` 来自服务端配置，不来自用户输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WafPaths {
    pub data_dir: String,
}

/// 三份配置文本。全部 UTF-8、以 `\n` 结尾。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WafConfig {
    pub http: String,
    pub server: String,
    pub ip_lists: String,
}

const HEADER: &str = "# 由 ZaoBot 生成（WAF v1）—— 手改会被下一次应用覆盖\n";

/// 与 S-03 fail2ban 的 `zaobot-waf` filter 逐字对齐：
/// 时间在行首、IP 是第二个 tab 字段，UA 在最后一对引号里。
pub const LOG_FORMAT: &str = "log_format zaobot_waf '$time_iso8601\\t$remote_addr\\t$host\\t\"$request\"\\t$status\\t$waf_rule\\t\"$http_user_agent\"';\n";

/// 生成三份文本。校验失败时返回用户可读的错误，不产生半份配置。
pub fn generate(s: &WafSettings, p: &WafPaths) -> Result<WafConfig, String> {
    s.validate()?;
    let data_dir = normalize_data_dir(&p.data_dir)?;
    let ip_lists = ip_lists_conf(s, &data_dir);

    if !s.enabled {
        return Ok(WafConfig {
            http: format!(
                "{HEADER}# WAF 已关闭：仅保留中性的响应头设置\n\
                 server_tokens off;\n\
                 \n\
                 include \"{data_dir}/waf/ip-lists.conf\";\n"
            ),
            server: format!(
                "{HEADER}# WAF 已关闭：站点 include 本文件不产生任何拦截、限流或日志\n"
            ),
            ip_lists,
        });
    }

    let rules = resolved_rules(s);
    let use_exempt = !s.exempt_uris.is_empty();
    let (maps, active) = http_maps(s, &rules, use_exempt);

    let mut http = String::new();
    http.push_str(HEADER);
    http.push_str("server_tokens off;\n");
    http.push_str(&format!("client_body_timeout {}s;\n", s.http.body_timeout));
    http.push_str(&format!(
        "client_header_timeout {}s;\n",
        s.http.header_timeout
    ));
    http.push_str(&format!(
        "client_max_body_size {};\n",
        s.http.max_body_bytes
    ));
    http.push_str(&format!("\ninclude \"{data_dir}/waf/ip-lists.conf\";\n"));
    if s.rate.enabled {
        http.push_str(&format!(
            "\nlimit_req_zone $binary_remote_addr zone=zaobot_waf_req:10m rate={}r/s;\n",
            s.rate.rps
        ));
        http.push_str("limit_conn_zone $binary_remote_addr zone=zaobot_waf_conn:10m;\n");
    }
    http.push('\n');
    http.push_str(LOG_FORMAT);
    for map in &maps {
        http.push('\n');
        http.push_str(map);
    }

    let mut server = String::new();
    server.push_str(HEADER);
    server.push_str(&format!(
        "access_log \"{data_dir}/waf/block.log\" zaobot_waf if=$waf_loggable;\n"
    ));
    if s.rate.enabled {
        server.push_str(&format!(
            "limit_req zone=zaobot_waf_req burst={} nodelay;\n",
            s.rate.burst
        ));
        server.push_str(&format!("limit_conn zaobot_waf_conn {};\n", s.rate.conn));
    }
    server.push('\n');
    // 顺序即归因优先级：先方法白名单（最便宜、无正则），再 UA、扩展名、
    // 敏感路径，最后才是参数与 URI 签名。第一个命中的 if 设置 $waf_rule
    // 并 return 403，后面的 if 不再执行。
    //
    // 有豁免时改看 `$waf_*_block`（命中且未豁免 = 1），其余文本逐字不变。
    let hit = |name: &str| {
        if use_exempt {
            format!("$waf_{name}_block")
        } else {
            format!("$waf_{name}_hit")
        }
    };
    server.push_str(&format!(
        "if ({}) {{ set $waf_rule \"method\"; return 403; }}\n",
        hit("method")
    ));
    if active.ua {
        server.push_str(&format!(
            "if ({})     {{ set $waf_rule \"ua\";     return 403; }}\n",
            hit("ua")
        ));
    }
    if active.ext {
        server.push_str(&format!(
            "if ({})    {{ set $waf_rule \"ext\";    return 403; }}\n",
            hit("ext")
        ));
    }
    if active.path {
        server.push_str(&format!(
            "if ({})   {{ set $waf_rule \"path\";   return 403; }}\n",
            hit("path")
        ));
    }
    if active.args {
        server.push_str(&format!(
            "if ({})   {{ set $waf_rule \"signature\"; return 403; }}\n",
            hit("args")
        ));
    }
    if active.uri {
        server.push_str(&format!(
            "if ({})    {{ set $waf_rule \"uri\";    return 403; }}\n",
            hit("uri")
        ));
    }

    Ok(WafConfig {
        http,
        server,
        ip_lists,
    })
}

/// 一条在生成阶段已经补齐模式的规则。
struct ResolvedRule<'a> {
    target: RuleTarget,
    pattern: &'a str,
}

/// 把 `rules` 与 `custom_rules` 展开成「目标 + 模式」。内置 id 的空模式
/// 用内置模式补齐，目标也以内置为准（id 是固定身份）。
fn resolved_rules(s: &WafSettings) -> Vec<ResolvedRule<'_>> {
    let mut out = Vec::new();
    for rule in s.rules.iter().filter(|r| r.enabled) {
        let pattern = if rule.pattern.is_empty() {
            match builtin_pattern(&rule.id) {
                Some(p) => p,
                None => continue,
            }
        } else {
            rule.pattern.as_str()
        };
        let target = builtin_target(&rule.id).unwrap_or(rule.target);
        out.push(ResolvedRule { target, pattern });
    }
    for rule in s.custom_rules.iter().filter(|r| r.enabled) {
        if rule.pattern.trim().is_empty() {
            continue;
        }
        out.push(ResolvedRule {
            target: rule.target,
            pattern: rule.pattern.as_str(),
        });
    }
    out
}

/// 哪些 `if` 有实际命中可能。
#[derive(Debug, Clone, Copy, Default)]
struct Active {
    ua: bool,
    ext: bool,
    path: bool,
    args: bool,
    uri: bool,
}

fn http_maps(
    s: &WafSettings,
    rules: &[ResolvedRule<'_>],
    use_exempt: bool,
) -> (Vec<String>, Active) {
    let mut maps = Vec::new();
    let mut active = Active::default();

    let mut ua = Vec::new();
    if s.block_empty_ua {
        ua.push("\"\" 1;".to_string());
    }
    for pattern in &s.blocked_uas {
        ua.push(format!("~*\"{pattern}\" 1;"));
    }
    for rule in rules.iter().filter(|r| r.target == RuleTarget::Ua) {
        ua.push(format!("~*\"{}\" 1;", rule.pattern));
    }
    if !ua.is_empty() {
        active.ua = true;
        maps.push(map_block("$http_user_agent", "$waf_ua_hit", "0", &ua));
    }

    // 方法白名单始终生成：`default 1` 拦截白名单之外的方法，即使九种全允许，
    // 也还有自定义方法会被挡。
    let methods: Vec<String> = normalized_methods(s)
        .into_iter()
        .map(|m| format!("\"{m}\" 0;"))
        .collect();
    maps.push(map_block(
        "\"$request_method\"",
        "$waf_method_hit",
        "1",
        &methods,
    ));

    let paths: Vec<String> = s
        .sensitive_paths
        .iter()
        .map(|p| format!("~*\"{p}\" 1;"))
        .collect();
    if !paths.is_empty() {
        active.path = true;
        maps.push(map_block("$request_uri", "$waf_path_hit", "0", &paths));
    }

    if !s.blocked_exts.is_empty() {
        active.ext = true;
        maps.push(map_block(
            "$request_uri",
            "$waf_ext_hit",
            "0",
            &[format!("~*\"{}\" 1;", ext_regex(&s.blocked_exts))],
        ));
    }

    let args: Vec<String> = rules
        .iter()
        .filter(|r| matches!(r.target, RuleTarget::Args | RuleTarget::Both))
        .map(|r| format!("~*\"{}\" 1;", r.pattern))
        .collect();
    if !args.is_empty() {
        active.args = true;
        maps.push(map_block("$args", "$waf_args_hit", "0", &args));
    }

    let uri: Vec<String> = rules
        .iter()
        .filter(|r| matches!(r.target, RuleTarget::Uri | RuleTarget::Both))
        .map(|r| format!("~*\"{}\" 1;", r.pattern))
        .collect();
    if !uri.is_empty() {
        active.uri = true;
        maps.push(map_block("$uri", "$waf_uri_hit", "0", &uri));
    }

    if use_exempt {
        // 豁免先算成 `$waf_exempt`，再把每类命中中和成 `$waf_*_block`。
        // 放在所有 `$waf_*_hit` 之后、`$waf_loggable` 之前。
        let entries = exempt_entries(&s.exempt_uris);
        maps.push(map_block("\"$host$uri\"", "$waf_exempt", "0", &entries));
        maps.push(neutralized_map("method"));
        for (on, name) in [
            (active.ua, "ua"),
            (active.ext, "ext"),
            (active.path, "path"),
            (active.args, "args"),
            (active.uri, "uri"),
        ] {
            if on {
                maps.push(neutralized_map(name));
            }
        }
    }

    // `access_log ... if=$waf_loggable` 的开关：$waf_rule 为空 = 不记。
    maps.push(map_block(
        "$waf_rule",
        "$waf_loggable",
        "0",
        &["\"\" 0;".to_string(), "~.+ 1;".to_string()],
    ));

    (maps, active)
}

/// `$waf_exempt` 的条目：站点精确用普通键，其余用锚定开头的正则。
fn exempt_entries(exemptions: &[UriExemption]) -> Vec<String> {
    exemptions
        .iter()
        .map(|entry| match (entry.host.is_empty(), entry.match_kind) {
            (false, UriMatch::Exact) => format!("\"{}{}\" 1;", entry.host, entry.path),
            (false, UriMatch::Prefix) => format!(
                "~^{} 1;",
                escape_regex(&format!("{}{}", entry.host, entry.path))
            ),
            (true, UriMatch::Exact) => format!("~^[^/]+{}$ 1;", escape_regex(&entry.path)),
            (true, UriMatch::Prefix) => format!("~^[^/]+{} 1;", escape_regex(&entry.path)),
        })
        .collect()
}

/// 命中=1 且豁免=1 → 0；命中=1 且未豁免 → 1；未命中 → 0。
fn neutralized_map(name: &str) -> String {
    map_block(
        &format!("\"$waf_{name}_hit$waf_exempt\""),
        &format!("$waf_{name}_block"),
        "0",
        &["\"10\" 1;".to_string()],
    )
}

fn map_block(source: &str, target: &str, default: &str, entries: &[String]) -> String {
    let mut out = format!("map {source} {target} {{\n    default {default};\n");
    for entry in entries {
        out.push_str("    ");
        out.push_str(entry);
        out.push('\n');
    }
    out.push_str("}\n");
    out
}

/// 大写、去重、保持设置里的先后顺序。
fn normalized_methods(s: &WafSettings) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for method in &s.allow_methods {
        let upper = method.trim().to_ascii_uppercase();
        if !out.contains(&upper) {
            out.push(upper);
        }
    }
    out
}

/// `.bak` / `tar.gz` → `\.(bak|tar\.gz)$`：点转义，其余按字面量。
fn ext_regex(exts: &[String]) -> String {
    let mut parts = Vec::new();
    for ext in exts {
        let bare = ext.trim().trim_start_matches('.');
        if bare.is_empty() {
            continue;
        }
        parts.push(escape_regex(bare));
    }
    format!(r"\.({})$", parts.join("|"))
}

fn escape_regex(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '^' | '$' | '|' | '-'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn ip_lists_conf(s: &WafSettings, _data_dir: &str) -> String {
    let mut out = String::from(HEADER);
    out.push_str("# 白名单先行：命中 allow 后不再检查黑名单\n");
    for ip in &s.ip_whitelist {
        out.push_str(&format!("allow {};\n", ip.trim()));
    }
    out.push_str("\n# 黑名单\n");
    for ip in &s.ip_blacklist {
        out.push_str(&format!("deny {};\n", ip.trim()));
    }
    out
}

/// `data_dir` 会被放进双引号：拒绝能提前闭合引号或指令的字符。
/// 末尾的 `/` 去掉，避免 `//waf`。
fn normalize_data_dir(raw: &str) -> Result<String, String> {
    let dir = raw.trim();
    if dir.is_empty() {
        return Err("data_dir 不能为空".into());
    }
    for ch in dir.chars() {
        if matches!(ch, '\r' | '\n' | '"' | ';' | '\0' | '{' | '}') || ch.is_control() {
            return Err(format!("data_dir 包含不允许的字符 {ch:?}：`{dir}`"));
        }
    }
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err("data_dir 不能是根目录 `/`".into());
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> WafSettings {
        WafSettings {
            enabled: true,
            ..Default::default()
        }
    }

    fn with_exemptions(entries: Vec<UriExemption>) -> WafSettings {
        WafSettings {
            enabled: true,
            exempt_uris: entries,
            ..Default::default()
        }
    }

    fn cfg(s: &WafSettings) -> WafConfig {
        generate(
            s,
            &WafPaths {
                data_dir: "/var/lib/zaobot".into(),
            },
        )
        .unwrap()
    }

    fn default_http_golden() -> String {
        let want = r#"# 由 ZaoBot 生成（WAF v1）—— 手改会被下一次应用覆盖
server_tokens off;
client_body_timeout 30s;
client_header_timeout 30s;
client_max_body_size 10485760;

include "@DATA@/waf/ip-lists.conf";

limit_req_zone $binary_remote_addr zone=zaobot_waf_req:10m rate=20r/s;
limit_conn_zone $binary_remote_addr zone=zaobot_waf_conn:10m;

log_format zaobot_waf '$time_iso8601\t$remote_addr\t$host\t"$request"\t$status\t$waf_rule\t"$http_user_agent"';

map $http_user_agent $waf_ua_hit {
    default 0;
    "" 1;
    ~*"(sqlmap|nikto|nmap|masscan|acunetix|nessus|openvas|gobuster|dirbuster|wpscan|zgrab|nuclei)" 1;
}

map "$request_method" $waf_method_hit {
    default 1;
    "GET" 0;
    "POST" 0;
    "HEAD" 0;
}

map $request_uri $waf_path_hit {
    default 0;
    ~*"/server-status" 1;
    ~*"/server-info" 1;
}

map $request_uri $waf_ext_hit {
    default 0;
    ~*"\.(bak|sql|tar\.gz|tgz|old|swp|orig|save)$" 1;
}

map $args $waf_args_hit {
    default 0;
    ~*"('|%27)(\s|%20|\+)*(or|and)(\s|%20|\+)+('|%27)?\d+|union(\s|%20|\+)+select|select(\s|%20|\+)+.*(\s|%20|\+)+from|sleep\s*\(|benchmark\s*\(|information_schema" 1;
    ~*"<script|%3cscript|on(error|load|focus|mouseover|click)\s*=|javascript:|document\.cookie|alert\s*\(" 1;
    ~*"\.\./|\.\.%2f|%2e%2e%2f|%2e%2e/|/etc/(passwd|shadow)|/proc/self|php://|file://|data://" 1;
    ~*";\s*(wget|curl)|`[^`]*`|\$\(|\|\s*(wget|curl)|/bin/(sh|bash|zsh)|bash\s+-[ic]|nc\s+-e|chmod\s+\+x" 1;
}

map $uri $waf_uri_hit {
    default 0;
    ~*"\.\./|\.\.%2f|%2e%2e%2f|%2e%2e/|/etc/(passwd|shadow)|/proc/self|php://|file://|data://" 1;
    ~*"/(\.git|\.svn|\.hg)(/|$)|/\.env|/\.DS_Store|/\.htaccess|/\.htpasswd|/wp-config\.php|/id_rsa|/\.aws/" 1;
}

map $waf_rule $waf_loggable {
    default 0;
    "" 0;
    ~.+ 1;
}
"#;
        want.replace("@DATA@", "/var/lib/zaobot")
    }

    fn default_server_golden() -> String {
        r#"# 由 ZaoBot 生成（WAF v1）—— 手改会被下一次应用覆盖
access_log "@DATA@/waf/block.log" zaobot_waf if=$waf_loggable;
limit_req zone=zaobot_waf_req burst=40 nodelay;
limit_conn zaobot_waf_conn 50;

if ($waf_method_hit) { set $waf_rule "method"; return 403; }
if ($waf_ua_hit)     { set $waf_rule "ua";     return 403; }
if ($waf_ext_hit)    { set $waf_rule "ext";    return 403; }
if ($waf_path_hit)   { set $waf_rule "path";   return 403; }
if ($waf_args_hit)   { set $waf_rule "signature"; return 403; }
if ($waf_uri_hit)    { set $waf_rule "uri";    return 403; }
"#
        .replace("@DATA@", "/var/lib/zaobot")
    }

    // ---------- http ----------

    #[test]
    fn default_http_is_locked_verbatim() {
        assert_eq!(cfg(&on()).http, default_http_golden());
    }

    #[test]
    fn default_server_is_locked_verbatim() {
        assert_eq!(cfg(&on()).server, default_server_golden());
    }

    #[test]
    fn default_ip_lists_is_locked_verbatim() {
        assert_eq!(
            cfg(&on()).ip_lists,
            "# 由 ZaoBot 生成（WAF v1）—— 手改会被下一次应用覆盖\n\
             # 白名单先行：命中 allow 后不再检查黑名单\n\
             \n\
             # 黑名单\n"
        );
    }

    #[test]
    fn rate_line_uses_configured_rps() {
        let mut s = on();
        s.rate.rps = 120;
        assert!(cfg(&s).http.contains("rate=120r/s;"));
    }

    #[test]
    fn maps_have_the_expected_branch_counts() {
        let http = cfg(&on()).http;
        assert_eq!(http.matches("map ").count(), 7, "{http}");
        assert_eq!(http.matches("    ~*").count(), 2 + 1 + 4 + 2 + 1, "{http}");
        assert_eq!(http.matches("    default ").count(), 7);
    }

    #[test]
    fn disabled_waf_has_no_zones_maps_or_log_format() {
        let cfg = cfg(&WafSettings::default());
        assert!(!cfg.http.contains("limit_req_zone"), "{}", cfg.http);
        assert!(!cfg.http.contains("map "), "{}", cfg.http);
        assert!(!cfg.http.contains("log_format"), "{}", cfg.http);
        assert!(cfg.http.contains("server_tokens off;"));
        assert!(
            cfg.http
                .contains("include \"/var/lib/zaobot/waf/ip-lists.conf\";")
        );
        assert!(!cfg.server.contains("if ("), "{}", cfg.server);
        assert!(!cfg.server.contains("access_log"), "{}", cfg.server);
        assert!(cfg.server.contains("WAF 已关闭"));
    }

    #[test]
    fn disabled_waf_still_emits_ip_lists() {
        let s = WafSettings {
            ip_blacklist: vec!["203.0.113.9".into()],
            ..Default::default()
        };
        let cfg = cfg(&s);
        assert!(
            cfg.ip_lists.contains("deny 203.0.113.9;"),
            "{}",
            cfg.ip_lists
        );
    }

    #[test]
    fn ip_lists_put_allow_before_deny_and_keep_ipv6() {
        let s = WafSettings {
            ip_whitelist: vec!["10.0.0.0/8".into(), "2001:db8::/32".into()],
            ip_blacklist: vec!["203.0.113.9".into(), "::1".into()],
            ..Default::default()
        };
        let ip = cfg(&s).ip_lists;
        let allow = ip.find("allow 10.0.0.0/8;").unwrap();
        let allow6 = ip.find("allow 2001:db8::/32;").unwrap();
        let deny = ip.find("deny 203.0.113.9;").unwrap();
        let deny6 = ip.find("deny ::1;").unwrap();
        assert!(allow < allow6 && allow6 < deny && deny < deny6, "{ip}");
    }

    #[test]
    fn rate_disabled_removes_zones_and_limit_directives() {
        let mut s = on();
        s.rate.enabled = false;
        let cfg = cfg(&s);
        assert!(!cfg.http.contains("limit_req_zone"), "{}", cfg.http);
        assert!(!cfg.http.contains("limit_conn_zone"), "{}", cfg.http);
        assert!(!cfg.server.contains("limit_req "), "{}", cfg.server);
        assert!(!cfg.server.contains("limit_conn "), "{}", cfg.server);
        assert!(cfg.server.contains("access_log"));
    }

    #[test]
    fn burst_and_conn_reflect_settings() {
        let mut s = on();
        s.rate.burst = 7;
        s.rate.conn = 9;
        let server = cfg(&s).server;
        assert!(
            server.contains("limit_req zone=zaobot_waf_req burst=7 nodelay;"),
            "{server}"
        );
        assert!(server.contains("limit_conn zaobot_waf_conn 9;"), "{server}");
    }

    #[test]
    fn every_output_ends_with_a_newline_in_both_modes() {
        for s in [WafSettings::default(), on()] {
            let cfg = cfg(&s);
            for text in [&cfg.http, &cfg.server, &cfg.ip_lists] {
                assert!(text.ends_with('\n'), "输出必须以换行结尾：{text:?}");
            }
        }
    }

    // ---------- server ----------

    #[test]
    fn access_log_and_if_lines_have_the_right_order() {
        let server = cfg(&on()).server;
        let log = server.find("access_log ").unwrap();
        let first_if = server.find("if (").unwrap();
        assert!(log < first_if);
        let order = [
            "$waf_method_hit",
            "$waf_ua_hit",
            "$waf_ext_hit",
            "$waf_path_hit",
            "$waf_args_hit",
            "$waf_uri_hit",
        ];
        let mut last = 0;
        for needle in order {
            let pos = server
                .find(needle)
                .unwrap_or_else(|| panic!("缺少 {needle}"));
            assert!(pos > last, "{needle} 顺序错：{server}");
            last = pos;
        }
    }

    #[test]
    fn disabling_all_args_rules_removes_the_args_if() {
        let mut s = on();
        for rule in &mut s.rules {
            if matches!(rule.id.as_str(), "sqli" | "xss" | "lfi" | "rce") {
                rule.enabled = false;
            }
        }
        let cfg = cfg(&s);
        assert!(!cfg.server.contains("$waf_args_hit"), "{}", cfg.server);
        assert!(
            !cfg.http.contains("map $args $waf_args_hit"),
            "{}",
            cfg.http
        );
        assert!(cfg.server.contains("$waf_uri_hit"));
    }

    #[test]
    fn rule_switch_can_be_a_partial_entry_keyed_by_id() {
        let mut s = on();
        s.rules = vec![crate::settings::SignatureRule {
            id: "scanner".into(),
            enabled: false,
            ..Default::default()
        }];
        let cfg = cfg(&s);
        // 只剩空 UA 检查：ua if 还在，但扫描器模式不出现。
        assert!(!cfg.http.contains("sqlmap"), "{}", cfg.http);
        assert!(cfg.server.contains("$waf_ua_hit"));
        assert!(!cfg.server.contains("$waf_args_hit"));
    }

    #[test]
    fn ua_if_disappears_when_nothing_can_hit() {
        let mut s = on();
        s.rules.retain(|r| r.id != "scanner");
        s.block_empty_ua = false;
        s.blocked_uas.clear();
        let cfg = cfg(&s);
        assert!(!cfg.http.contains("$waf_ua_hit"), "{}", cfg.http);
        assert!(!cfg.server.contains("$waf_ua_hit"), "{}", cfg.server);
    }

    #[test]
    fn empty_ua_check_can_be_switched_off() {
        let mut s = on();
        s.block_empty_ua = false;
        let http = cfg(&s).http;
        assert!(!http.contains("\"\" 1;"), "{http}");
    }

    #[test]
    fn empty_sensitive_paths_removes_the_path_map_and_if() {
        let mut s = on();
        s.sensitive_paths.clear();
        let cfg = cfg(&s);
        assert!(!cfg.http.contains("$waf_path_hit"), "{}", cfg.http);
        assert!(!cfg.server.contains("$waf_path_hit"), "{}", cfg.server);
    }

    #[test]
    fn blocked_exts_regex_escapes_dots() {
        let mut s = on();
        s.blocked_exts = vec![".php5".into(), "tar.bz2".into()];
        let http = cfg(&s).http;
        assert!(http.contains(r#"~*"\.(php5|tar\.bz2)$" 1;"#), "{http}");
    }

    #[test]
    fn methods_are_uppercased_and_deduplicated() {
        let mut s = on();
        s.allow_methods = vec!["get".into(), "POST".into(), "get".into()];
        let http = cfg(&s).http;
        assert!(http.contains("    \"GET\" 0;\n"), "{http}");
        assert!(http.contains("    \"POST\" 0;\n"), "{http}");
        assert!(!http.contains("    \"get\" 0;"), "{http}");
        assert_eq!(http.matches("\"GET\" 0;").count(), 1, "{http}");
    }

    #[test]
    fn custom_rules_land_in_their_target_map() {
        use crate::settings::CustomRule;

        let mut s = on();
        s.custom_rules = vec![
            CustomRule {
                id: "a".into(),
                pattern: "foo".into(),
                target: RuleTarget::Args,
                ..Default::default()
            },
            CustomRule {
                id: "b".into(),
                pattern: "bar".into(),
                target: RuleTarget::Uri,
                ..Default::default()
            },
            CustomRule {
                id: "c".into(),
                pattern: "baz".into(),
                target: RuleTarget::Both,
                ..Default::default()
            },
            CustomRule {
                id: "d".into(),
                pattern: "qux".into(),
                target: RuleTarget::Ua,
                ..Default::default()
            },
            CustomRule {
                id: "e".into(),
                pattern: "off".into(),
                target: RuleTarget::Args,
                enabled: false,
                ..Default::default()
            },
        ];
        let cfg = cfg(&s);
        assert!(cfg.http.contains("~*\"foo\" 1;"));
        assert!(cfg.http.contains("~*\"bar\" 1;"));
        assert!(cfg.http.contains("~*\"baz\" 1;"));
        assert!(cfg.http.contains("~*\"qux\" 1;"));
        assert!(!cfg.http.contains("~*\"off\" 1;"));
        let args = cfg.http.split("map $args").nth(1).unwrap();
        assert!(args.contains("foo") && args.contains("baz"));
        let uri = cfg.http.split("map $uri ").nth(1).unwrap();
        assert!(uri.contains("bar") && uri.contains("baz"));
        let ua = cfg.http.split("map $http_user_agent").nth(1).unwrap();
        assert!(ua.contains("qux"));
    }

    #[test]
    fn lfi_lands_in_both_args_and_uri_maps() {
        let http = cfg(&on()).http;
        let args = http.split("map $args").nth(1).unwrap();
        let uri = http.split("map $uri ").nth(1).unwrap();
        assert!(args.contains("php://"));
        assert!(uri.contains("php://"));
    }

    // ---------- 路径 ----------

    #[test]
    fn data_dir_with_spaces_is_quoted_verbatim() {
        let cfg = generate(
            &on(),
            &WafPaths {
                data_dir: "/srv/zaobot data".into(),
            },
        )
        .unwrap();
        assert!(
            cfg.http
                .contains("include \"/srv/zaobot data/waf/ip-lists.conf\";")
        );
        assert!(
            cfg.server
                .contains("access_log \"/srv/zaobot data/waf/block.log\" zaobot_waf")
        );
    }

    #[test]
    fn trailing_slash_in_data_dir_is_trimmed() {
        let cfg = generate(
            &on(),
            &WafPaths {
                data_dir: "/var/lib/zaobot/".into(),
            },
        )
        .unwrap();
        assert!(cfg.http.contains("\"/var/lib/zaobot/waf/ip-lists.conf\""));
        assert!(!cfg.http.contains("//waf"), "{}", cfg.http);
    }

    #[test]
    fn dangerous_data_dir_is_rejected() {
        for bad in ["", "/var/zaobot\"", "/var/zaobot\nx", "/", "/var;zaobot"] {
            let err = generate(
                &on(),
                &WafPaths {
                    data_dir: bad.into(),
                },
            )
            .unwrap_err();
            assert!(err.contains("data_dir"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn validation_runs_before_any_text_is_built() {
        let mut s = on();
        s.ip_blacklist = vec!["not-an-ip".into()];
        let err = generate(
            &s,
            &WafPaths {
                data_dir: "/var/lib/zaobot".into(),
            },
        )
        .unwrap_err();
        assert!(err.contains("ip_blacklist"), "{err}");
    }

    // ---------- 误报豁免（exempt_uris） ----------

    #[test]
    fn empty_exemptions_keep_the_golden_output_byte_identical() {
        let cfg = cfg(&on());
        assert_eq!(cfg.http, default_http_golden());
        assert_eq!(cfg.server, default_server_golden());
        for text in [&cfg.http, &cfg.server] {
            assert!(!text.contains("$waf_exempt"), "{text}");
            assert!(!text.contains("_block"), "{text}");
        }
    }

    #[test]
    fn site_exact_exemption_uses_a_plain_map_key() {
        let cfg = cfg(&with_exemptions(vec![UriExemption {
            host: "example.com".into(),
            path: "/api/health".into(),
            match_kind: UriMatch::Exact,
        }]));
        assert!(
            cfg.http.contains("map \"$host$uri\" $waf_exempt {"),
            "{}",
            cfg.http
        );
        assert!(
            cfg.http.contains("    \"example.com/api/health\" 1;\n"),
            "{}",
            cfg.http
        );
    }

    #[test]
    fn site_prefix_exemption_is_regex_escaped() {
        let cfg = cfg(&with_exemptions(vec![UriExemption {
            host: "example.com".into(),
            path: "/api/webhook/".into(),
            match_kind: UriMatch::Prefix,
        }]));
        assert!(
            cfg.http.contains(r#"    ~^example\.com/api/webhook/ 1;"#),
            "{}",
            cfg.http
        );
    }

    #[test]
    fn all_site_exact_and_prefix_exemptions_are_generated() {
        let cfg = cfg(&with_exemptions(vec![
            UriExemption {
                host: String::new(),
                path: "/api/health".into(),
                match_kind: UriMatch::Exact,
            },
            UriExemption {
                host: String::new(),
                path: "/api/webhook/".into(),
                match_kind: UriMatch::Prefix,
            },
        ]));
        assert!(
            cfg.http.contains(r#"    ~^[^/]+/api/health$ 1;"#),
            "{}",
            cfg.http
        );
        assert!(
            cfg.http.contains(r#"    ~^[^/]+/api/webhook/ 1;"#),
            "{}",
            cfg.http
        );
    }

    #[test]
    fn exemptions_neutralize_the_six_hit_variables() {
        let cfg = cfg(&with_exemptions(vec![UriExemption {
            host: "example.com".into(),
            path: "/api/health".into(),
            ..Default::default()
        }]));
        assert!(
            cfg.http.contains("map \"$host$uri\" $waf_exempt {"),
            "{}",
            cfg.http
        );
        for name in ["method", "ua", "ext", "path", "args", "uri"] {
            assert!(
                cfg.http.contains(&format!(
                    "map \"$waf_{name}_hit$waf_exempt\" $waf_{name}_block {{"
                )),
                "{name} 缺少中和 map：{}",
                cfg.http
            );
            assert!(
                cfg.server.contains(&format!("$waf_{name}_block")),
                "{name}: {}",
                cfg.server
            );
            assert!(
                !cfg.server.contains(&format!("$waf_{name}_hit")),
                "{name}: {}",
                cfg.server
            );
        }
        // set/return 文本与顺序不变，只换条件变量。
        assert!(
            cfg.server
                .contains("if ($waf_method_block) { set $waf_rule \"method\"; return 403; }")
        );
        assert!(
            cfg.server
                .contains("if ($waf_args_block)   { set $waf_rule \"signature\"; return 403; }")
        );
        let order = [
            "$waf_method_block",
            "$waf_ua_block",
            "$waf_ext_block",
            "$waf_path_block",
            "$waf_args_block",
            "$waf_uri_block",
        ];
        let mut last = 0;
        for needle in order {
            let pos = cfg.server.find(needle).unwrap();
            assert!(pos > last, "{needle} 顺序错：{}", cfg.server);
            last = pos;
        }
        // 中和 map 全部在 $waf_loggable 之前。
        let last_block = cfg.http.rfind("$waf_uri_block").unwrap();
        let loggable = cfg.http.find("map $waf_rule $waf_loggable").unwrap();
        assert!(last_block < loggable, "{}", cfg.http);
    }

    #[test]
    fn disabled_waf_ignores_uri_exemptions() {
        let mut s = WafSettings::default();
        s.exempt_uris.push(UriExemption {
            host: "example.com".into(),
            path: "/api/health".into(),
            ..Default::default()
        });
        let cfg = cfg(&s);
        assert!(!cfg.http.contains("$waf_exempt"), "{}", cfg.http);
        assert!(!cfg.http.contains("_block"), "{}", cfg.http);
        assert!(!cfg.http.contains("map "), "{}", cfg.http);
        assert!(!cfg.server.contains("if ("), "{}", cfg.server);
    }

    #[test]
    fn exemptions_leave_ip_lists_and_rate_zones_alone() {
        let mut s = with_exemptions(vec![UriExemption {
            host: "example.com".into(),
            path: "/api/health".into(),
            ..Default::default()
        }]);
        s.ip_whitelist = vec!["10.0.0.0/8".into()];
        s.ip_blacklist = vec!["203.0.113.9".into()];
        let first = cfg(&s);
        assert!(
            first.ip_lists.contains("allow 10.0.0.0/8;"),
            "{}",
            first.ip_lists
        );
        assert!(
            first.ip_lists.contains("deny 203.0.113.9;"),
            "{}",
            first.ip_lists
        );
        assert!(first.http.contains("limit_req_zone"), "{}", first.http);
        assert!(first.server.contains("limit_req "), "{}", first.server);

        s.rate.enabled = false;
        let cfg = cfg(&s);
        assert!(!cfg.http.contains("limit_req_zone"), "{}", cfg.http);
        assert!(!cfg.http.contains("limit_conn_zone"), "{}", cfg.http);
        assert!(!cfg.server.contains("limit_req "), "{}", cfg.server);
        assert!(!cfg.server.contains("limit_conn "), "{}", cfg.server);
        // 豁免不受限流开关影响。
        assert!(cfg.http.contains("$waf_exempt"), "{}", cfg.http);
    }

    #[test]
    fn prefix_exemption_escapes_regex_metacharacters_in_path() {
        let cfg = cfg(&with_exemptions(vec![UriExemption {
            host: "example.com".into(),
            path: "/api/v1/a+b(1).json".into(),
            match_kind: UriMatch::Prefix,
        }]));
        assert!(
            cfg.http
                .contains(r"    ~^example\.com/api/v1/a\+b\(1\)\.json 1;"),
            "{}",
            cfg.http
        );
    }
}
