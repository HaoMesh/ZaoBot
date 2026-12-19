//! WAF 设置模型、内置签名与校验。
//!
//! 所有用户可写的模式在这里过一遍**字符集检查**：拒绝 `\r` `\n` `;` `{` `}`
//! `"` 与 NUL。这些字符足以提前闭合 `map` 的引号或指令，提前拒绝比「聪明转义」
//! 可预测得多。真正的 nginx 语法兜底是 S-04b 落盘后的 `nginx -t`。
//!
//! 内置签名（[`builtin_rules`]）的 id 固定，UI 用 id 开关。模式本身带 `;` 之类的
//! 字符——它们是我们写的、放在引号里的 PCRE，不经过用户输入校验；用户在
//! `rules` 里改写内置 id 的模式时，按用户模式校验。

use serde::{Deserialize, Serialize};
use std::net::IpAddr;

/// 允许出现在 HTTP 方法白名单里的方法。
pub const ALLOWED_METHODS: [&str; 9] = [
    "GET", "POST", "HEAD", "PUT", "DELETE", "OPTIONS", "PATCH", "CONNECT", "TRACE",
];

/// 单条模式的字符上限。
pub const MAX_PATTERN_LEN: usize = 512;
/// 自定义规则条数上限。
pub const MAX_CUSTOM_RULES: usize = 50;
/// IP 白名单 / 黑名单各自的条数上限。
pub const MAX_IP_ENTRIES: usize = 500;
/// 误报豁免的条数上限。
pub const MAX_URI_EXEMPTIONS: usize = 50;
/// 豁免条目里 host 的长度上限。
pub const MAX_EXEMPT_HOST: usize = 253;
/// 豁免条目里 path 的长度上限。
pub const MAX_EXEMPT_PATH: usize = 512;

/// `client_max_body_size` 的下限：1 KB。
pub const MIN_MAX_BODY: u64 = 1024;
/// `client_max_body_size` 的上限：100 MB。
pub const MAX_MAX_BODY: u64 = 100 * 1024 * 1024;

/// `block.log` 单份上限的下限：1 MiB。
pub const MIN_BLOCK_LOG_BYTES: u64 = 1024 * 1024;
/// `block.log` 单份上限的上限：100 MiB。轮转是 copy+truncate，盘上最多再多一份。
pub const MAX_BLOCK_LOG_BYTES: u64 = 100 * 1024 * 1024;
/// `block.log` 单份上限的默认值：10 MiB。
pub const DEFAULT_BLOCK_LOG_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// 保留份数的下限。
pub const MIN_BLOCK_LOG_KEEP: u32 = 1;
/// 保留份数的硬上限：最多 10 份 `.1..10`。
pub const MAX_BLOCK_LOG_KEEP: u32 = 10;
/// 保留份数的默认值。
pub const DEFAULT_BLOCK_LOG_KEEP: u32 = 7;

/// 「超大重复」的阈值：`{1000}` 以上的量词给提示，不阻断。
const LARGE_REPEAT: u64 = 1000;

const P_SQLI: &str = r#"('|%27)(\s|%20|\+)*(or|and)(\s|%20|\+)+('|%27)?\d+|union(\s|%20|\+)+select|select(\s|%20|\+)+.*(\s|%20|\+)+from|sleep\s*\(|benchmark\s*\(|information_schema"#;
const P_XSS: &str = r#"<script|%3cscript|on(error|load|focus|mouseover|click)\s*=|javascript:|document\.cookie|alert\s*\("#;
const P_LFI: &str =
    r#"\.\./|\.\.%2f|%2e%2e%2f|%2e%2e/|/etc/(passwd|shadow)|/proc/self|php://|file://|data://"#;
const P_RCE: &str = r#";\s*(wget|curl)|`[^`]*`|\$\(|\|\s*(wget|curl)|/bin/(sh|bash|zsh)|bash\s+-[ic]|nc\s+-e|chmod\s+\+x"#;
const P_SCANNER: &str =
    r#"(sqlmap|nikto|nmap|masscan|acunetix|nessus|openvas|gobuster|dirbuster|wpscan|zgrab|nuclei)"#;
const P_SENSITIVE: &str = r#"/(\.git|\.svn|\.hg)(/|$)|/\.env|/\.DS_Store|/\.htaccess|/\.htpasswd|/wp-config\.php|/id_rsa|/\.aws/"#;

/// 规则作用在哪个 nginx 变量上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RuleTarget {
    /// `map $args`（查询串）
    #[default]
    #[serde(rename = "args")]
    Args,
    /// `map $uri`（已解码、已归一化的路径）
    #[serde(rename = "uri")]
    Uri,
    /// 参数与 URI 各放一份
    #[serde(rename = "both")]
    Both,
    /// `map $http_user_agent`
    #[serde(rename = "ua")]
    Ua,
}

/// 一条内置签名。`id` 固定，是 UI 的开关句柄。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SignatureRule {
    pub id: String,
    pub name: String,
    pub target: RuleTarget,
    /// nginx `map` 正则（PCRE）。空串表示「沿用该 id 的内置模式」。
    pub pattern: String,
    pub enabled: bool,
}

impl Default for SignatureRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            target: RuleTarget::Args,
            pattern: String::new(),
            enabled: true,
        }
    }
}

/// 用户自定义规则。`enabled=false` 时不进入任何 map。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomRule {
    pub id: String,
    pub name: String,
    pub target: RuleTarget,
    pub pattern: String,
    pub enabled: bool,
}

impl Default for CustomRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            target: RuleTarget::Args,
            pattern: String::new(),
            enabled: true,
        }
    }
}

/// 路径匹配方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UriMatch {
    #[default]
    #[serde(rename = "exact")]
    Exact,
    #[serde(rename = "prefix")]
    Prefix,
}

/// 一条误报豁免。`host` 为空 = 所有站点；`path` 按 nginx `$uri`（已解码、不含查询串）匹配。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UriExemption {
    pub host: String,
    pub path: String,
    pub match_kind: UriMatch,
}

impl Default for UriExemption {
    fn default() -> Self {
        Self {
            host: String::new(),
            path: String::new(),
            match_kind: UriMatch::Exact,
        }
    }
}

/// 按 IP 的限流。`enabled=false` 时既不生成 zone 也不生成 limit 指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RateLimit {
    pub enabled: bool,
    pub rps: u32,
    pub burst: u32,
    pub conn: u32,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            enabled: true,
            rps: 20,
            burst: 40,
            conn: 50,
        }
    }
}

/// 超时与请求体上限。超时单位是秒，体积单位是字节。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HttpLimits {
    pub body_timeout: u32,
    pub header_timeout: u32,
    pub max_body_bytes: u64,
}

impl Default for HttpLimits {
    fn default() -> Self {
        Self {
            body_timeout: 30,
            header_timeout: 30,
            max_body_bytes: 10 * 1024 * 1024,
        }
    }
}

/// 完整的 WAF 设置。默认 `enabled=false`——面板不替用户开门。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WafSettings {
    pub enabled: bool,
    pub rate: RateLimit,
    pub allow_methods: Vec<String>,
    pub block_empty_ua: bool,
    pub blocked_uas: Vec<String>,
    pub sensitive_paths: Vec<String>,
    pub blocked_exts: Vec<String>,
    pub rules: Vec<SignatureRule>,
    pub custom_rules: Vec<CustomRule>,
    /// 误报豁免：按站点 + 路径跳过六类 WAF 命中；见 [`UriExemption`]。
    pub exempt_uris: Vec<UriExemption>,
    pub ip_whitelist: Vec<String>,
    pub ip_blacklist: Vec<String>,
    pub http: HttpLimits,
    /// `{data_dir}/waf/block.log` 超过该字节数时由维护任务轮转。
    pub block_log_max_bytes: u64,
    /// 保留的轮转副本数（`.1` 最新）。
    pub block_log_keep: u32,
}

impl Default for WafSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            rate: RateLimit::default(),
            allow_methods: vec!["GET".into(), "POST".into(), "HEAD".into()],
            block_empty_ua: true,
            blocked_uas: Vec::new(),
            sensitive_paths: vec!["/server-status".into(), "/server-info".into()],
            blocked_exts: [
                ".bak", ".sql", ".tar.gz", ".tgz", ".old", ".swp", ".orig", ".save",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
            rules: builtin_rules(),
            custom_rules: Vec::new(),
            exempt_uris: Vec::new(),
            ip_whitelist: Vec::new(),
            ip_blacklist: Vec::new(),
            http: HttpLimits::default(),
            block_log_max_bytes: DEFAULT_BLOCK_LOG_MAX_BYTES,
            block_log_keep: DEFAULT_BLOCK_LOG_KEEP,
        }
    }
}

/// 内置签名清单。顺序即生成 map 时的顺序（golden 测试锁定）。
pub fn builtin_rules() -> Vec<SignatureRule> {
    let mut out = Vec::new();
    for (id, name, target, pattern) in [
        ("sqli", "SQL 注入", RuleTarget::Args, P_SQLI),
        ("xss", "XSS", RuleTarget::Args, P_XSS),
        ("lfi", "文件包含/穿越", RuleTarget::Both, P_LFI),
        ("rce", "命令执行", RuleTarget::Args, P_RCE),
        ("scanner", "扫描器 UA", RuleTarget::Ua, P_SCANNER),
        ("sensitive", "敏感文件", RuleTarget::Uri, P_SENSITIVE),
    ] {
        out.push(SignatureRule {
            id: id.into(),
            name: name.into(),
            target,
            pattern: pattern.into(),
            enabled: true,
        });
    }
    out
}

/// 按 id 取内置模式。`rules` 里只写了 `{id, enabled}` 时用它补齐。
pub fn builtin_pattern(id: &str) -> Option<&'static str> {
    match id {
        "sqli" => Some(P_SQLI),
        "xss" => Some(P_XSS),
        "lfi" => Some(P_LFI),
        "rce" => Some(P_RCE),
        "scanner" => Some(P_SCANNER),
        "sensitive" => Some(P_SENSITIVE),
        _ => None,
    }
}

/// 按 id 取内置目标。id 固定意味着类别也固定，不允许把 scanner 改挂到 args。
pub fn builtin_target(id: &str) -> Option<RuleTarget> {
    builtin_rules()
        .into_iter()
        .find(|r| r.id == id)
        .map(|r| r.target)
}

impl WafSettings {
    /// 配置生成前必须通过的检查。错误消息直接展示给用户。
    pub fn validate(&self) -> Result<(), String> {
        self.rate.validate()?;
        self.http.validate()?;

        if !(MIN_BLOCK_LOG_BYTES..=MAX_BLOCK_LOG_BYTES).contains(&self.block_log_max_bytes) {
            return Err(format!(
                "block_log_max_bytes 应在 {MIN_BLOCK_LOG_BYTES}-{MAX_BLOCK_LOG_BYTES} 字节（1-100 MB），收到 {}",
                self.block_log_max_bytes
            ));
        }
        if !(MIN_BLOCK_LOG_KEEP..=MAX_BLOCK_LOG_KEEP).contains(&self.block_log_keep) {
            return Err(format!(
                "block_log_keep 应在 {MIN_BLOCK_LOG_KEEP}-{MAX_BLOCK_LOG_KEEP} 份，收到 {}",
                self.block_log_keep
            ));
        }

        if self.allow_methods.is_empty() {
            return Err("allow_methods 至少要允许一种 HTTP 方法".into());
        }
        for m in &self.allow_methods {
            if !ALLOWED_METHODS
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(m.trim()))
            {
                return Err(format!(
                    "不支持的方法 `{m}`，只能是 {}",
                    ALLOWED_METHODS.join("/")
                ));
            }
        }

        for pattern in &self.blocked_uas {
            check_pattern(pattern, "blocked_uas")?;
        }
        for pattern in &self.sensitive_paths {
            check_pattern(pattern, "sensitive_paths")?;
        }
        for ext in &self.blocked_exts {
            check_ext(ext)?;
        }

        for rule in &self.rules {
            if rule.id.trim().is_empty() {
                return Err("rules 里的规则缺少 id".into());
            }
            if rule.pattern.is_empty() {
                // 只写了开关，生成时按 id 补齐内置模式。
                continue;
            }
            if rule.pattern.chars().count() > MAX_PATTERN_LEN {
                return Err(format!(
                    "rules[{}] 的模式超过 {MAX_PATTERN_LEN} 字符",
                    rule.id
                ));
            }
            let trusted = builtin_pattern(&rule.id).is_some_and(|p| p == rule.pattern.as_str());
            if !trusted {
                check_pattern(&rule.pattern, &format!("rules[{}]", rule.id))?;
            }
        }

        if self.custom_rules.len() > MAX_CUSTOM_RULES {
            return Err(format!(
                "custom_rules 最多 {MAX_CUSTOM_RULES} 条，收到 {}",
                self.custom_rules.len()
            ));
        }
        for (i, rule) in self.custom_rules.iter().enumerate() {
            if rule.pattern.trim().is_empty() {
                return Err(format!("custom_rules[{i}] 的模式不能为空"));
            }
            check_pattern(&rule.pattern, &format!("custom_rules[{i}]"))?;
        }

        if self.exempt_uris.len() > MAX_URI_EXEMPTIONS {
            return Err(format!(
                "exempt_uris 最多 {MAX_URI_EXEMPTIONS} 条，收到 {}",
                self.exempt_uris.len()
            ));
        }
        for (i, exempt) in self.exempt_uris.iter().enumerate() {
            let label = format!("exempt_uris[{i}]");
            check_exempt_host(&exempt.host, &label)?;
            check_exempt_path(&exempt.path, &label)?;
            if exempt.match_kind == UriMatch::Prefix && exempt.path == "/" {
                return Err(format!(
                    "{label} 的 path 为 / 时不能用 prefix：那等于整站关闭 WAF"
                ));
            }
            if self.exempt_uris[..i].contains(exempt) {
                return Err(format!("{label} 与前面的条目重复"));
            }
        }

        if self.ip_whitelist.len() > MAX_IP_ENTRIES {
            return Err(format!(
                "ip_whitelist 最多 {MAX_IP_ENTRIES} 条，收到 {}",
                self.ip_whitelist.len()
            ));
        }
        if self.ip_blacklist.len() > MAX_IP_ENTRIES {
            return Err(format!(
                "ip_blacklist 最多 {MAX_IP_ENTRIES} 条，收到 {}",
                self.ip_blacklist.len()
            ));
        }
        for ip in &self.ip_whitelist {
            check_ip_entry(ip, "ip_whitelist")?;
        }
        for ip in &self.ip_blacklist {
            check_ip_entry(ip, "ip_blacklist")?;
        }
        Ok(())
    }
}

impl RateLimit {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=10_000).contains(&self.rps) {
            return Err(format!("rps 应在 1-10000，收到 {}", self.rps));
        }
        if self.burst > 10_000 {
            return Err(format!("burst 应在 0-10000，收到 {}", self.burst));
        }
        if self.conn > 1_000 {
            return Err(format!("conn 应在 0-1000，收到 {}", self.conn));
        }
        Ok(())
    }
}

impl HttpLimits {
    pub fn validate(&self) -> Result<(), String> {
        if !(5..=120).contains(&self.body_timeout) {
            return Err(format!(
                "client_body_timeout 应在 5-120 秒，收到 {}",
                self.body_timeout
            ));
        }
        if !(5..=120).contains(&self.header_timeout) {
            return Err(format!(
                "client_header_timeout 应在 5-120 秒，收到 {}",
                self.header_timeout
            ));
        }
        if !(MIN_MAX_BODY..=MAX_MAX_BODY).contains(&self.max_body_bytes) {
            return Err(format!(
                "client_max_body_size 应在 {MIN_MAX_BODY}-{MAX_MAX_BODY} 字节（1KB-100MB），收到 {}",
                self.max_body_bytes
            ));
        }
        Ok(())
    }
}

/// 用户模式的字符集检查。空模式（仅空白）也拒绝——它会变成 `~*""` 匹配一切。
pub fn check_pattern(raw: &str, label: &str) -> Result<(), String> {
    if raw.trim().is_empty() {
        return Err(format!("{label} 里的模式不能为空"));
    }
    if raw.chars().count() > MAX_PATTERN_LEN {
        return Err(format!("{label} 里的模式超过 {MAX_PATTERN_LEN} 字符"));
    }
    for ch in raw.chars() {
        if matches!(ch, '\r' | '\n' | ';' | '{' | '}' | '"' | '\0') || ch.is_control() {
            return Err(format!(
                "{label} 里的模式包含不允许的字符 {ch:?}（禁止控制字符、; {{ }} \"）"
            ));
        }
    }
    Ok(())
}

/// 豁免 host：空串 = 所有站点；否则必须是小写域名，允许 `a-z 0-9 . -`。
/// 大写不在 validate 里静默改写——直接报错，提示用户改成小写。
fn check_exempt_host(host: &str, label: &str) -> Result<(), String> {
    if host.is_empty() {
        return Ok(());
    }
    if host.chars().count() > MAX_EXEMPT_HOST {
        return Err(format!("{label} 的 host 超过 {MAX_EXEMPT_HOST} 字符"));
    }
    if host.chars().any(|ch| ch.is_ascii_uppercase()) {
        return Err(format!("{label} 的 host 不能含大写字母，请改用小写"));
    }
    if let Some(ch) = host
        .chars()
        .find(|ch| !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || *ch == '.' || *ch == '-'))
    {
        return Err(format!(
            "{label} 的 host 含不允许的字符 {ch:?}：只能用小写字母、数字、点和短横线"
        ));
    }
    if host.starts_with('.') || host.ends_with('.') {
        return Err(format!("{label} 的 host 不能以点开头或结尾"));
    }
    if host.contains("..") {
        return Err(format!("{label} 的 host 不能包含连续的点"));
    }
    Ok(())
}

/// 豁免 path：按 nginx `$uri` 填写，非空、以 `/` 开头、只含 ASCII 可见字符。
fn check_exempt_path(path: &str, label: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err(format!("{label} 的 path 不能为空"));
    }
    if !path.starts_with('/') {
        return Err(format!("{label} 的 path 必须以 / 开头"));
    }
    if path.chars().count() > MAX_EXEMPT_PATH {
        return Err(format!("{label} 的 path 超过 {MAX_EXEMPT_PATH} 字符"));
    }
    for ch in path.chars() {
        if matches!(ch, '?' | '#') {
            return Err(format!(
                "{label} 的 path 按 $uri 填写，不含查询串（不能含 `?` 或 `#`）"
            ));
        }
        if !matches!(ch, '\u{21}'..='\u{7E}') || matches!(ch, '"' | ';' | '{' | '}' | '\\' | '%') {
            return Err(format!(
                "{label} 的 path 含不允许的字符 {ch:?}：只能使用 ASCII 可见字符，禁止空白、控制字符、\" ; {{ }} \\ %"
            ));
        }
    }
    Ok(())
}

impl WafSettings {
    /// 只做静态提示、**不阻断保存**：明显可能拖垮 PCRE 的模式清单。
    ///
    /// 只检查用户可改的模式：`custom_rules` 与覆盖了内置 id 的 `rules`。
    /// 内置模式是我们自己写的、已随版本评审，不在此列。返回文案直接展示给用户，
    /// 明确说明这是启发式判断，可能误报。
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for rule in &self.rules {
            if rule.pattern.is_empty() {
                continue;
            }
            if builtin_pattern(&rule.id).is_some_and(|p| p == rule.pattern.as_str()) {
                continue;
            }
            for warning in pattern_warnings(&rule.pattern) {
                out.push(format!("rules[{}]：{warning}", rule.id));
            }
        }
        for (index, rule) in self.custom_rules.iter().enumerate() {
            for warning in pattern_warnings(&rule.pattern) {
                out.push(format!("custom_rules[{index}]：{warning}"));
            }
        }
        out
    }
}

/// 明显危险的正则结构提示（纯静态、启发式）。
///
/// 覆盖两类最常见的 ReDoS 形状：
/// - 嵌套量词 `(a+)+` / `(\w*)*` / `(?:ab+){2,}`；
/// - 超大重复 `a{1001}` / `(x|y){500,}`。
///
/// 不做完整的正则复杂度分析：可能有误报（复杂但安全的模式）与漏报。
/// 不修改也不拒绝用户模式——保存路径只把返回值当提示。
pub fn pattern_warnings(pattern: &str) -> Vec<String> {
    let bytes = pattern.as_bytes();
    let mut out: Vec<String> = Vec::new();
    // 每个组：(左括号字节位置, 组内是否出现过量词)
    let mut groups: Vec<(usize, bool)> = Vec::new();
    let mut in_class = false;
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' if !in_class => {
                in_class = true;
                i += 1;
            }
            b']' if in_class => {
                in_class = false;
                i += 1;
            }
            _ if in_class => i += 1,
            b'(' => {
                groups.push((i, false));
                i += 1;
            }
            b')' => {
                let mut next = i + 1;
                if let Some((start, has_quantifier)) = groups.pop() {
                    if has_quantifier {
                        if let Some((end, _)) = outer_quantifier(bytes, i + 1) {
                            push_unique(
                                &mut out,
                                format!(
                                    "疑似嵌套量词 `{}`：可能造成灾难性回溯（ReDoS）",
                                    snippet(pattern, start, end)
                                ),
                            );
                            // 被量词修饰的组本身也是外层组里的一个量词原子。
                            if let Some(outer) = groups.last_mut() {
                                outer.1 = true;
                            }
                            next = end;
                        }
                    }
                }
                i = next;
            }
            b'*' | b'+' | b'{' => {
                if let Some(group) = groups.last_mut() {
                    group.1 = true;
                }
                if bytes[i] == b'{' {
                    if let Some((end, repeat)) = brace_repeat(bytes, i) {
                        if repeat >= LARGE_REPEAT {
                            push_unique(
                                &mut out,
                                format!(
                                    "重复次数过大 `{}`：可能拖慢匹配（阈值 {LARGE_REPEAT}）",
                                    snippet(pattern, i, end)
                                ),
                            );
                        }
                        i = end;
                        continue;
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    out
}

/// 闭括号后的量词。返回 `(结束位置, 最大重复次数)`；`?` 不算危险（可选/懒惰）。
fn outer_quantifier(bytes: &[u8], start: usize) -> Option<(usize, u64)> {
    match bytes.get(start)? {
        b'*' | b'+' => Some((start + 1, u64::MAX)),
        b'{' => {
            let (end, max) = brace_repeat(bytes, start)?;
            (max >= 2).then_some((end, max))
        }
        _ => None,
    }
}

/// 解析 `{m}` / `{m,}` / `{m,n}`，返回 `(结束位置, 最大重复次数)`；无上限用 `u64::MAX`。
fn brace_repeat(bytes: &[u8], start: usize) -> Option<(usize, u64)> {
    let offset = bytes.get(start + 1..)?.iter().position(|b| *b == b'}')?;
    let end = start + 1 + offset;
    let body = std::str::from_utf8(bytes.get(start + 1..end)?).ok()?;
    let parse = |part: &str| -> Option<u64> {
        if part.is_empty() {
            None
        } else if part.bytes().all(|b| b.is_ascii_digit()) {
            part.parse().ok()
        } else {
            None
        }
    };
    let max = match body.split_once(',') {
        Some((min, max)) => {
            parse(min)?;
            if max.is_empty() {
                u64::MAX
            } else {
                parse(max)?
            }
        }
        None => parse(body)?,
    };
    Some((end + 1, max))
}

fn push_unique(out: &mut Vec<String>, warning: String) {
    if !out.contains(&warning) {
        out.push(warning);
    }
}

/// 截取片段用于提示；按字符截断，避免切坏 UTF-8。
fn snippet(pattern: &str, start: usize, end: usize) -> String {
    let slice = &pattern[start..end];
    let mut out: String = slice.chars().take(32).collect();
    if slice.chars().count() > 32 {
        out.push('…');
    }
    out
}

/// 扩展名只接受字面量字符：生成时会做正则转义，但也别让反斜杠之类的东西
/// 钻进 PCRE。
fn check_ext(raw: &str) -> Result<(), String> {
    let ext = raw.trim();
    if ext.is_empty() {
        return Err("blocked_exts 里有空扩展名".into());
    }
    if ext.chars().count() > MAX_PATTERN_LEN {
        return Err(format!(
            "blocked_exts 里的扩展名超过 {MAX_PATTERN_LEN} 字符"
        ));
    }
    let bare = ext.trim_start_matches('.');
    if bare.is_empty() {
        return Err(format!("blocked_exts 里的 `{ext}` 只有点，没有扩展名"));
    }
    for ch in bare.chars() {
        if !(ch.is_ascii_alphanumeric() || ch == '.' || ch == '_' || ch == '-') {
            return Err(format!(
                "blocked_exts 里的扩展名 `{ext}` 只能是字母、数字、点、下划线或短横线"
            ));
        }
    }
    Ok(())
}

fn check_ip_entry(raw: &str, label: &str) -> Result<(), String> {
    let entry = raw.trim();
    if entry.is_empty() {
        return Err(format!("{label} 里有空条目"));
    }
    match entry.split_once('/') {
        None => entry
            .parse::<IpAddr>()
            .map(|_| ())
            .map_err(|_| format!("{label} 里的 `{entry}` 不是合法 IP")),
        Some((addr, prefix)) => {
            if entry.matches('/').count() != 1 {
                return Err(format!("{label} 里的 `{entry}` 不是合法 CIDR"));
            }
            let ip = addr
                .parse::<IpAddr>()
                .map_err(|_| format!("{label} 里的 `{entry}` 网络地址不合法"))?;
            if prefix.is_empty() || !prefix.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("{label} 里的 `{entry}` 前缀长度不合法"));
            }
            let bits: u8 = prefix
                .parse()
                .map_err(|_| format!("{label} 里的 `{entry}` 前缀长度不合法"))?;
            let max = if ip.is_ipv4() { 32 } else { 128 };
            if bits > max {
                return Err(format!(
                    "{label} 里的 `{entry}` 前缀长度应在 0-{max}（收到 {bits}）"
                ));
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_json() -> serde_json::Value {
        serde_json::to_value(WafSettings::default()).unwrap()
    }

    #[test]
    fn defaults_are_the_documented_ones() {
        let s = WafSettings::default();
        assert!(!s.enabled);
        assert!(s.rate.enabled);
        assert_eq!(s.rate.rps, 20);
        assert_eq!(s.rate.burst, 40);
        assert_eq!(s.rate.conn, 50);
        assert_eq!(s.allow_methods, vec!["GET", "POST", "HEAD"]);
        assert!(s.block_empty_ua);
        assert_eq!(s.http.body_timeout, 30);
        assert_eq!(s.http.max_body_bytes, 10 * 1024 * 1024);
        assert_eq!(s.block_log_max_bytes, 10 * 1024 * 1024);
        assert_eq!(s.block_log_keep, 7);
    }

    #[test]
    fn default_serialization_round_trips_and_is_ordered() {
        let json = default_json();
        assert_eq!(json["enabled"], false);
        assert_eq!(json["rate"]["rps"], 20);
        assert_eq!(json["rules"][0]["id"], "sqli");
        assert_eq!(json["rules"][5]["id"], "sensitive");
        let text = serde_json::to_string(&WafSettings::default()).unwrap();
        assert!(text.starts_with(r#"{"enabled":false,"rate":{"#), "{text}");
        let back: WafSettings = serde_json::from_str(&text).unwrap();
        assert_eq!(back, WafSettings::default());
    }

    #[test]
    fn unknown_top_level_fields_are_rejected() {
        let err = serde_json::from_str::<WafSettings>(r#"{"enabled":true,"bogus":1}"#)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field"), "{err}");
    }

    #[test]
    fn invalid_ips_and_cidrs_are_rejected() {
        for bad in [
            "999.1.1.1",
            "1.2.3",
            "not-an-ip",
            "1.2.3.4/33",
            "2001:db8::/129",
        ] {
            let mut s = WafSettings::default();
            s.ip_blacklist.push(bad.into());
            let err = s.validate().unwrap_err();
            assert!(err.contains("ip_blacklist"), "{bad}: {err}");
        }
    }

    #[test]
    fn ipv4_cidr_and_ipv6_are_accepted() {
        let s = WafSettings {
            ip_whitelist: vec!["10.0.0.0/8".into(), "2001:db8::/32".into()],
            ip_blacklist: vec!["203.0.113.9".into(), "::1".into()],
            ..Default::default()
        };
        s.validate().unwrap();
    }

    #[test]
    fn user_patterns_with_dangerous_characters_are_rejected() {
        for bad in ["a;b", "a{b", "a}b", "a\"b", "a\nb", "a\rb", "a\0b", "a\tb"] {
            let mut s = WafSettings::default();
            s.blocked_uas.push(bad.into());
            let err = s.validate().unwrap_err();
            assert!(err.contains("blocked_uas"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn overlong_patterns_are_rejected() {
        let s = WafSettings {
            sensitive_paths: vec!["a".repeat(MAX_PATTERN_LEN + 1)],
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("512"), "{err}");
    }

    #[test]
    fn empty_custom_rule_pattern_is_rejected() {
        let mut s = WafSettings::default();
        s.custom_rules.push(CustomRule {
            pattern: "  ".into(),
            ..Default::default()
        });
        let err = s.validate().unwrap_err();
        assert!(err.contains("不能为空"), "{err}");
    }

    #[test]
    fn builtin_patterns_are_trusted_even_with_semicolons() {
        // RCE 模式里带 `;`：它在引号内，是合法的 PCRE；默认设置必须能通过校验。
        WafSettings::default().validate().unwrap();
        assert!(builtin_pattern("rce").unwrap().contains(';'));
    }

    #[test]
    fn a_user_override_of_a_builtin_id_is_validated() {
        let mut s = WafSettings::default();
        s.rules[0].pattern = "x;y".into();
        let err = s.validate().unwrap_err();
        assert!(err.contains("rules[sqli]"), "{err}");
    }

    #[test]
    fn unknown_methods_are_rejected() {
        for bad in ["BREW", "PUTT", ""] {
            let s = WafSettings {
                allow_methods: vec![bad.into()],
                ..Default::default()
            };
            let err = s.validate().unwrap_err();
            assert!(err.contains("不支持的方法"), "{bad:?}: {err}");
        }
    }

    #[test]
    fn method_names_are_case_insensitive() {
        let s = WafSettings {
            allow_methods: vec!["get".into(), "Post".into(), "HEAD".into()],
            ..Default::default()
        };
        s.validate().unwrap();
    }

    #[test]
    fn empty_method_list_is_rejected() {
        let mut s = WafSettings::default();
        s.allow_methods.clear();
        assert!(s.validate().unwrap_err().contains("至少"));
    }

    #[test]
    fn rate_ranges_are_enforced() {
        for (rps, burst, conn) in [
            (0, 40, 50),
            (10_001, 40, 50),
            (20, 10_001, 50),
            (20, 40, 1001),
        ] {
            let s = WafSettings {
                rate: RateLimit {
                    enabled: true,
                    rps,
                    burst,
                    conn,
                },
                ..Default::default()
            };
            let err = s.validate().unwrap_err();
            assert!(err.contains("应在"), "{rps}/{burst}/{conn}: {err}");
        }
    }

    #[test]
    fn http_limit_ranges_are_enforced() {
        for limits in [
            HttpLimits {
                body_timeout: 4,
                ..Default::default()
            },
            HttpLimits {
                header_timeout: 121,
                ..Default::default()
            },
            HttpLimits {
                max_body_bytes: 1023,
                ..Default::default()
            },
            HttpLimits {
                max_body_bytes: MAX_MAX_BODY + 1,
                ..Default::default()
            },
        ] {
            let s = WafSettings {
                http: limits,
                ..Default::default()
            };
            assert!(s.validate().unwrap_err().contains("应在"), "{limits:?}");
        }
    }

    #[test]
    fn custom_rule_count_is_capped_at_fifty() {
        let s = WafSettings {
            custom_rules: (0..=MAX_CUSTOM_RULES)
                .map(|i| CustomRule {
                    id: format!("r{i}"),
                    pattern: "x".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("最多 50 条"), "{err}");
    }

    #[test]
    fn ip_list_count_is_capped_at_five_hundred() {
        let s = WafSettings {
            ip_whitelist: (0..=MAX_IP_ENTRIES)
                .map(|_| "10.0.0.1".to_string())
                .collect(),
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("最多 500 条"), "{err}");
    }

    #[test]
    fn blocked_ext_must_be_a_literal_suffix() {
        for bad in ["", ".", "a/b", "a\\b", "a?b"] {
            let s = WafSettings {
                blocked_exts: vec![bad.into()],
                ..Default::default()
            };
            assert!(s.validate().is_err(), "{bad:?} 应被拒绝");
        }
    }

    // ---------- block.log 轮转设置 ----------

    #[test]
    fn block_log_ranges_accept_the_boundaries() {
        for (max_bytes, keep) in [
            (MIN_BLOCK_LOG_BYTES, MIN_BLOCK_LOG_KEEP),
            (MAX_BLOCK_LOG_BYTES, MAX_BLOCK_LOG_KEEP),
            (DEFAULT_BLOCK_LOG_MAX_BYTES, DEFAULT_BLOCK_LOG_KEEP),
        ] {
            let s = WafSettings {
                block_log_max_bytes: max_bytes,
                block_log_keep: keep,
                ..Default::default()
            };
            s.validate().unwrap();
        }
    }

    #[test]
    fn block_log_ranges_reject_out_of_bounds() {
        for (max_bytes, keep) in [
            (MIN_BLOCK_LOG_BYTES - 1, DEFAULT_BLOCK_LOG_KEEP),
            (0, DEFAULT_BLOCK_LOG_KEEP),
            (MAX_BLOCK_LOG_BYTES + 1, DEFAULT_BLOCK_LOG_KEEP),
            (DEFAULT_BLOCK_LOG_MAX_BYTES, 0),
            (DEFAULT_BLOCK_LOG_MAX_BYTES, MAX_BLOCK_LOG_KEEP + 1),
        ] {
            let s = WafSettings {
                block_log_max_bytes: max_bytes,
                block_log_keep: keep,
                ..Default::default()
            };
            let err = s.validate().unwrap_err();
            let field = if !(MIN_BLOCK_LOG_BYTES..=MAX_BLOCK_LOG_BYTES).contains(&max_bytes) {
                "block_log_max_bytes"
            } else {
                "block_log_keep"
            };
            assert!(err.contains(field), "{max_bytes}/{keep}: {err}");
        }
    }

    #[test]
    fn old_settings_without_block_log_fields_get_the_defaults() {
        let raw = r#"{"enabled":true}"#;
        let s: WafSettings = serde_json::from_str(raw).unwrap();
        assert_eq!(s.block_log_max_bytes, DEFAULT_BLOCK_LOG_MAX_BYTES);
        assert_eq!(s.block_log_keep, DEFAULT_BLOCK_LOG_KEEP);
        s.validate().unwrap();
    }

    // ---------- 危险正则提示（只警告） ----------

    #[test]
    fn nested_quantifiers_are_flagged() {
        for pattern in ["(a+)+", "(a*)*", "(\\w+)+", "(?:ab+){2,}", "(a+){2,10}"] {
            let warnings = pattern_warnings(pattern);
            assert!(
                warnings.iter().any(|w| w.contains("嵌套量词")),
                "{pattern}: {warnings:?}"
            );
        }
    }

    #[test]
    fn safe_looking_patterns_are_not_flagged() {
        for pattern in [
            "a+b",
            "(abc)+",
            "(a)(b)*",
            "[a-z]+@[a-z]+\\.com",
            "(?:foo|bar)+",
            "a{10}",
            "\\(a+\\)+",
        ] {
            assert!(
                pattern_warnings(pattern).is_empty(),
                "{pattern}: {:?}",
                pattern_warnings(pattern)
            );
        }
    }

    #[test]
    fn huge_repeats_are_flagged_but_small_ones_are_not() {
        assert!(
            pattern_warnings("a{1000}")
                .iter()
                .any(|w| w.contains("重复次数过大")),
            "{:?}",
            pattern_warnings("a{1000}")
        );
        assert!(pattern_warnings("a{999}").is_empty());
        assert!(
            pattern_warnings("(ab){500,}")
                .iter()
                .any(|w| w.contains("重复次数过大"))
        );
    }

    #[test]
    fn warnings_skip_trusted_builtin_patterns() {
        assert!(WafSettings::default().warnings().is_empty());
        let mut s = WafSettings::default();
        s.custom_rules.push(CustomRule {
            id: "c1".into(),
            name: "坏正则".into(),
            target: RuleTarget::Args,
            pattern: "(a+)+".into(),
            enabled: true,
        });
        let warnings = s.warnings();
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("custom_rules[0]"), "{warnings:?}");
        // 只提示，不阻断：模式仍能通过 validate。
        s.validate().unwrap();
    }

    #[test]
    fn overridden_builtin_patterns_are_checked_too() {
        let mut s = WafSettings::default();
        s.rules[0].pattern = "(a+)+".into();
        let warnings = s.warnings();
        assert!(
            warnings.iter().any(|w| w.contains("rules[sqli]")),
            "{warnings:?}"
        );
    }

    // ---------- 误报豁免（exempt_uris） ----------

    #[test]
    fn default_settings_have_no_uri_exemptions() {
        assert!(WafSettings::default().exempt_uris.is_empty());
    }

    #[test]
    fn old_json_without_exempt_uris_still_parses() {
        // 旧库里的完整设置 JSON 没有 exempt_uris 字段。
        let mut json = default_json();
        json.as_object_mut().unwrap().remove("exempt_uris");
        let s: WafSettings = serde_json::from_value(json).unwrap();
        assert!(s.exempt_uris.is_empty());
        s.validate().unwrap();
    }

    #[test]
    fn valid_uri_exemptions_pass_validation() {
        let s = WafSettings {
            exempt_uris: vec![
                UriExemption {
                    host: "example.com".into(),
                    path: "/api/webhook".into(),
                    match_kind: UriMatch::Prefix,
                },
                UriExemption {
                    host: String::new(),
                    path: "/healthz".into(),
                    match_kind: UriMatch::Exact,
                },
            ],
            ..Default::default()
        };
        s.validate().unwrap();
    }

    #[test]
    fn uri_exemption_json_uses_the_documented_match_kind_names() {
        let json = serde_json::to_value(UriExemption {
            host: "example.com".into(),
            path: "/api/webhook".into(),
            match_kind: UriMatch::Prefix,
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "host": "example.com",
                "path": "/api/webhook",
                "match_kind": "prefix",
            })
        );
        // match_kind 缺省为 exact，兼容手写配置。
        let exact: UriExemption = serde_json::from_str(r#"{"host":"","path":"/healthz"}"#).unwrap();
        assert_eq!(exact.match_kind, UriMatch::Exact);
    }

    #[test]
    fn invalid_uri_exemption_hosts_are_rejected() {
        for (host, needle) in [
            ("Example.com", "小写"),
            ("example.com:443", "host"),
            ("*.example.com", "host"),
            (".example.com", "点"),
            ("example..com", "连续"),
        ] {
            let s = WafSettings {
                exempt_uris: vec![UriExemption {
                    host: host.into(),
                    path: "/api".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let err = s.validate().unwrap_err();
            assert!(err.contains("exempt_uris[0]"), "{host}: {err}");
            assert!(err.contains(needle), "{host}: {err}");
        }
    }

    #[test]
    fn invalid_uri_exemption_paths_are_rejected() {
        for (path, needle) in [
            ("api/health", "以 / 开头"),
            ("/api?x=1", "查询串"),
            ("/api#frag", "查询串"),
            ("/api x", "path"),
            ("/api%2f", "path"),
        ] {
            let s = WafSettings {
                exempt_uris: vec![UriExemption {
                    path: path.into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let err = s.validate().unwrap_err();
            assert!(err.contains("exempt_uris[0]"), "{path:?}: {err}");
            assert!(err.contains(needle), "{path:?}: {err}");
        }
        // `?` / `#` 不是 $uri 的一部分，提示必须说明按 $uri 填写。
        let s = WafSettings {
            exempt_uris: vec![UriExemption {
                path: "/api?x=1".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("$uri"), "{err}");
    }

    #[test]
    fn prefix_root_exemption_is_rejected_but_exact_root_is_allowed() {
        let s = WafSettings {
            exempt_uris: vec![UriExemption {
                path: "/".into(),
                match_kind: UriMatch::Prefix,
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("整站关闭 WAF"), "{err}");

        let s = WafSettings {
            exempt_uris: vec![UriExemption {
                path: "/".into(),
                match_kind: UriMatch::Exact,
                ..Default::default()
            }],
            ..Default::default()
        };
        s.validate().unwrap();
    }

    #[test]
    fn uri_exemption_count_is_capped_at_fifty() {
        let s = WafSettings {
            exempt_uris: (0..=MAX_URI_EXEMPTIONS)
                .map(|i| UriExemption {
                    host: String::new(),
                    path: format!("/api/{i}"),
                    match_kind: UriMatch::Exact,
                })
                .collect(),
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("exempt_uris 最多 50 条"), "{err}");
    }

    #[test]
    fn duplicate_uri_exemptions_are_rejected() {
        let entry = UriExemption {
            host: "example.com".into(),
            path: "/api".into(),
            match_kind: UriMatch::Prefix,
        };
        let s = WafSettings {
            exempt_uris: vec![entry.clone(), entry],
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("exempt_uris[1]"), "{err}");
        assert!(err.contains("与前面的条目重复"), "{err}");
    }

    #[test]
    fn uri_exemption_lengths_are_capped() {
        let s = WafSettings {
            exempt_uris: vec![UriExemption {
                host: "a".repeat(MAX_EXEMPT_HOST + 1),
                path: "/api".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("host 超过 253"), "{err}");

        let s = WafSettings {
            exempt_uris: vec![UriExemption {
                path: format!("/{}", "a".repeat(MAX_EXEMPT_PATH)),
                ..Default::default()
            }],
            ..Default::default()
        };
        let err = s.validate().unwrap_err();
        assert!(err.contains("path 超过 512"), "{err}");
    }
}
