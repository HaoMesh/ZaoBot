//! 导入前的外部依赖扫描。回答一个问题：**这份配置还依赖宿主上的哪些东西。**
//!
//! 导入是复制（ADR-011 决策一）：配置进了 ZaoBot 的目录，但里面写的绝对路径
//! 仍然指着宿主。证书、`include` 的 snippet、`root` 指向的站点目录、php-fpm
//! 的 socket 全都不搬——不搬是对的（证书要跟着续期、站点文件太大、snippet
//! 可能被多个站共用），但用户必须知道「迁移并不彻底」。这里把那些引用列出来，
//! 供导入预览展示。
//!
//! 与 [`crate::parse_conf`] 的分工很明确：那个只看第一个 `server` 块自己那一层
//! （提取站点摘要），这个**走遍所有块、所有深度**——`location` 里的
//! `fastcgi_pass`、`http` 块里的 `ssl_certificate` 都要收。所以两套遍历不能
//! 合并：一个是「摘要」，一个是「全貌」，深度判据正好相反。
//!
//! 三条约定：
//!
//! 1. **只读**。给一段文本、返回一个列表；不碰磁盘、不调命令、不走网络。
//! 2. **不装作扫全了**。含 `$` 的值静态解析不出来，归到 [`DepKind::Variable`]
//!    保留原文——静默丢掉会让用户以为「没有依赖」，那是最坏的一种漏报。
//! 3. **相对路径要标出来**。`include mime.types;` 里的 `mime.types` 相对 nginx
//!    prefix，是 nginx 自己的文件，不是宿主上的站点依赖。
//!
//! 已知简化（与 `parse_conf` 共用）：`strip_comment` 把引号内的 `#` 也当注释起点。
//! 导入场景下这个取舍可以接受——宿主写的配置里 `include "a#b.conf"` 极其罕见，
//! 而且误判的后果是**少扫到一条**，不是凭空多一条；少扫到的那条会体现在
//! 「这份配置看起来不自包含」的观感上，不会变成假的依赖清单。

use std::collections::BTreeMap;

use serde::Serialize;

use crate::{strip_comment, tokens};

/// 相对路径的补充说明。不写「不存在」——它只是不在配置目录里。
const NOTE_RELATIVE: &str = "相对 nginx prefix，通常无需复制";
/// `alias` 与 `root` 同 kind（都是路径映射），靠 note 区分语义。
const NOTE_ALIAS: &str = "alias：location 内的路径映射，不是站点根目录";
const NOTE_PRIVATE_KEY: &str = "私钥，不要复制";
const NOTE_TRUSTED_CHAIN: &str = "信任链证书，不复制";
const NOTE_CLIENT_CERT: &str = "客户端证书，不复制";
const NOTE_VARIABLE: &str = "含变量，无法静态解析";
/// 缓存目录是**写**依赖：目录不在，nginx 起不来（`proxy_cache_path` 在宝塔配置第一行）。
const NOTE_CACHE_DIR: &str = "nginx 需要可写这个目录，导入后建议改成 ZaoBot 自己的路径";
/// 日志目录同样是写依赖，但缺目录通常只影响 reload 那一步。
const NOTE_LOG: &str = "日志目录不存在会导致 reload 失败";

/// 一条外部依赖。`value` 是配置里原样的值（未做路径规范化）。
///
/// 「原样」是有意的：`unix:/run/php.sock` 带着 scheme、`conf.d/*.conf` 带着
/// 通配符、相对路径没有前导 `/`。这些细节本身就是用户判断「这条要不要处理」
/// 的依据，规整掉反而丢信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dep {
    pub kind: DepKind,
    pub value: String,
    /// 给用户看的补充说明。比如「相对 nginx prefix」「含变量，无法静态解析」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DepKind {
    /// include 指向的路径（含目录通配）
    Include,
    /// ssl_certificate / ssl_certificate_key
    Certificate,
    /// root / alias
    Root,
    /// fastcgi_pass / proxy_pass 里的 unix socket
    Socket,
    /// 含 `$` 变量，无法静态解析（保留下来让人知道这里没扫到）
    Variable,
    /// nginx 需要**可写**的目录（`proxy_cache_path` / `fastcgi_cache_path` /
    /// `client_body_temp_path` / `*_temp_path`）。这些和 `root` 不同：`root` 只读也行，
    /// 目录不在会直接让 `nginx -t` 报错。
    CacheDir,
    /// `access_log` / `error_log` 指向的日志文件。目录不存在或不可写，reload 失败。
    Log,
}

impl DepKind {
    /// 序列化用的名字。`counts` 的键也用它，避免前端在两个地方见到两套写法。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Include => "include",
            Self::Certificate => "certificate",
            Self::Root => "root",
            Self::Socket => "socket",
            Self::Variable => "variable",
            Self::CacheDir => "cache_dir",
            Self::Log => "log",
        }
    }
}

/// 扫描结果
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DepReport {
    /// 按在配置里出现的顺序排列；同一 (kind, value, note) 只留一条
    pub deps: Vec<Dep>,
    /// 去重后的种类计数，方便前端做摘要
    pub counts: BTreeMap<String, usize>,
}

impl DepReport {
    /// 一条依赖都没有。前端用它决定「导入后完全自包含」还是「要提示迁移不彻底」。
    pub fn is_empty(&self) -> bool {
        self.deps.is_empty()
    }
}

/// 全量遍历配置文本，收集外部路径引用。
///
/// 与 `parse_conf` 的区别：那个只看第一个 `server` 块的顶层指令（提取摘要），
/// 这个**走遍所有块所有深度**（提取依赖）——`location` 里的 `fastcgi_pass`、
/// `http` 块里的 `ssl_certificate` 都要收。
pub fn scan_deps(text: &str) -> DepReport {
    let mut deps: Vec<Dep> = Vec::new();
    // 未闭合的语句片段：值和方法名可能分处两行（宝塔配置里 `server\n{` 很常见）。
    let mut pending = String::new();

    for raw in text.lines() {
        let line = strip_comment(raw);
        let mut quote: Option<char> = None;

        for ch in line.chars() {
            // 引号内的 `{ } ;` 是普通字符：`root "/srv/a;b"` 不该在 `;` 处被切断。
            if let Some(q) = quote {
                pending.push(ch);
                if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    pending.push(ch);
                }
                // 块边界。块头（`location ~ \.php$`）不是指令，`}` 也不是，
                // 直接丢；这里不记深度——依赖属于哪个块不影响「它依赖什么」。
                '{' | '}' => pending.clear(),
                ';' => {
                    if let Some(dep) = classify(&pending) {
                        push_unique(&mut deps, dep);
                    }
                    pending.clear();
                }
                _ => pending.push(ch),
            }
        }
        // 行与行之间补分隔符，避免 `ssl_certificate\n/path;` 被拼成一个词。
        pending.push(' ');
    }

    DepReport {
        counts: count(&deps),
        deps,
    }
}

/// 把一条指令变成依赖。未知指令返回 `None`——nginx 有几百条指令，
/// 只有能指出「宿主上的哪个文件 / 哪个进程」的才值得报。
fn classify(stmt: &str) -> Option<Dep> {
    let mut words = tokens(stmt);
    if words.is_empty() {
        return None;
    }
    let name = words.remove(0).to_ascii_lowercase();
    let value = words.into_iter().next()?;

    let (kind, note) = match name.as_str() {
        "include" => (DepKind::Include, relative_note(&value)),
        "ssl_certificate" => (DepKind::Certificate, None),
        "ssl_certificate_key" => (DepKind::Certificate, Some(NOTE_PRIVATE_KEY)),
        "ssl_trusted_certificate" => (DepKind::Certificate, Some(NOTE_TRUSTED_CHAIN)),
        "ssl_client_certificate" => (DepKind::Certificate, Some(NOTE_CLIENT_CERT)),
        "root" => (DepKind::Root, relative_note(&value)),
        "alias" => (DepKind::Root, Some(NOTE_ALIAS)),
        // 缓存 / 临时目录是**写**依赖：`nginx -t` 不检查它们，但启动/reload 时
        // 打不开目录会直接失败。参数列表很长（`levels=1:2 keys_zone=k:10m ...`），
        // 只有第一个是路径——上面的 `value` 取的正是第一个词，不是整条语句。
        "proxy_cache_path"
        | "fastcgi_cache_path"
        | "client_body_temp_path"
        | "proxy_temp_path"
        | "fastcgi_temp_path"
        | "uwsgi_temp_path"
        | "scgi_temp_path" => (DepKind::CacheDir, Some(NOTE_CACHE_DIR)),
        // `access_log /path main;` 的第二个参数是 format 名，`error_log /path warn;`
        // 的第二个参数是级别——同样只取第一个词就对了（`tokens()` 已保证）。
        //
        // 三种值不是文件路径，报出来就是假依赖：
        //   off            关闭日志（合法写法）
        //   stderr         写到标准错误，容器里很常见
        //   syslog:...     写到 syslog（可能是 server=、也可能是 unix: socket）
        //   memory:32m     写到内存缓冲区
        "access_log" | "error_log" => {
            let lower = value.to_ascii_lowercase();
            if lower == "off"
                || lower == "stderr"
                || lower.starts_with("syslog:")
                || lower.starts_with("memory:")
            {
                return None;
            }
            (DepKind::Log, Some(NOTE_LOG))
        }
        // 只有 `unix:` 才是本地文件依赖。`127.0.0.1:9000` 和 `http://backend`
        // 都是网络端点：宿主上的 socket 没了，它们照样通；反过来复制过去也不会
        // 因为它们而「迁移不彻底」。
        "fastcgi_pass" | "proxy_pass" | "uwsgi_pass" => {
            if !value.starts_with("unix:") {
                return None;
            }
            (DepKind::Socket, None)
        }
        _ => return None,
    };

    // 含变量的值静态解析不出来，但**不能丢**：丢掉之后预览会显示「没有依赖」，
    // 用户以为搬完就完事，启用后才发现指向了不存在的路径。
    if value.contains('$') {
        return Some(Dep {
            kind: DepKind::Variable,
            value,
            note: Some(NOTE_VARIABLE.to_string()),
        });
    }

    Some(Dep {
        kind,
        value,
        note: note.map(str::to_string),
    })
}

/// 相对路径的判据：值不以 `/` 开头就是相对 nginx prefix。
///
/// 只认这一条规则，因为项目只支持 Linux（ADR-011 的部署范围），不用为 Windows
/// 盘符和 `\\server\share` 留分支。`include mime.types;` 这种是 nginx 自己的
/// 文件，不是宿主上的站点依赖，所以只加 note、不剔除——剔除了用户就看不出
/// 「配置里到底引了什么」。
fn relative_note(value: &str) -> Option<&'static str> {
    (!value.starts_with('/')).then_some(NOTE_RELATIVE)
}

/// 同一份配置里 `include fastcgi_params;` 常常出现在每个 location 里，但它只是
/// 一条依赖。按整个 `Dep` 去重：`root /x` 与 `alias /x` 的 note 不同，仍然分开留。
fn push_unique(deps: &mut Vec<Dep>, dep: Dep) {
    if deps.contains(&dep) {
        return;
    }
    deps.push(dep);
}

fn count(deps: &[Dep]) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for dep in deps {
        *counts.entry(dep.kind.as_str().to_string()).or_insert(0) += 1;
    }
    counts
}

/// 配置由哪个第三方面板生成。
///
/// 这是导入前必须警告的：宝塔 / 1Panel 的标记说明「那边还在管这份配置」，
/// 复制过来会变成双头管理——两边各有一份副本，各自演化。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Generator {
    /// 机器可读标识：`baota` / `1panel` / `certbot`
    pub kind: String,
    /// 给用户看的名字：`宝塔` / `1Panel` / `certbot`
    pub label: String,
    /// 命中的原始行，给用户看证据
    pub evidence: Vec<String>,
    /// 是否构成双头管理。certbot 只管证书续期、不管整份配置，所以是 false。
    pub conflicts: bool,
}

/// 宝塔把自己的 SSL / 错误页 / 伪静态 / 安全配置切成带注释的段落，
/// 这些注释就是指纹（ADR-011「已知边界 3」）。
const BAOTA_MARKS: [&str; 5] = [
    "#ssl-start",
    "#error-page-start",
    "#rewrite-start",
    "#pathinfo",
    "#security-start",
];
/// 1Panel 写在文件头的标记。两种写法都见过。
const PANEL1_MARKS: [&str; 2] = ["# 1panel", "# created by 1panel"];
/// certbot 只插入自己那几行，不接管配置——有它不等于双头管理。
const CERTBOT_MARKS: [&str; 1] = ["# managed by certbot"];

/// 识别配置由哪个第三方面板生成。返回 `None` 表示没认出。
///
/// 指纹按整行匹配比较（大小写不敏感）：`#SSL-START` 是行首注释，但宝塔会
/// 在同一行后面跟说明（`#SSL-START SSL相关配置，请勿删除`），所以用「包含」。
pub fn detect_generator(text: &str) -> Option<Generator> {
    let mut baota: Vec<String> = Vec::new();
    let mut panel1: Vec<String> = Vec::new();
    let mut certbot: Vec<String> = Vec::new();

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if BAOTA_MARKS.iter().any(|m| lower.contains(m)) {
            push_once(&mut baota, line);
        }
        if PANEL1_MARKS.iter().any(|m| lower.contains(m)) {
            push_once(&mut panel1, line);
        }
        if CERTBOT_MARKS.iter().any(|m| lower.contains(m)) {
            push_once(&mut certbot, line);
        }
    }

    // 优先级：谁管得更多谁靠前。宝塔管的是一整份配置，certbot 只管证书。
    if !baota.is_empty() {
        return Some(Generator {
            kind: "baota".to_string(),
            label: "宝塔".to_string(),
            evidence: baota,
            conflicts: true,
        });
    }
    if !panel1.is_empty() {
        return Some(Generator {
            kind: "1panel".to_string(),
            label: "1Panel".to_string(),
            evidence: panel1,
            conflicts: true,
        });
    }
    if !certbot.is_empty() {
        return Some(Generator {
            kind: "certbot".to_string(),
            label: "certbot".to_string(),
            evidence: certbot,
            conflicts: false,
        });
    }
    None
}

fn push_once(v: &mut Vec<String>, line: &str) {
    if !v.iter().any(|e| e == line) {
        v.push(line.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取一条指定依赖；没有就让断言给出完整清单，省得猜漏在哪。
    fn dep<'a>(r: &'a DepReport, kind: DepKind, value: &str) -> &'a Dep {
        r.deps
            .iter()
            .find(|d| d.kind == kind && d.value == value)
            .unwrap_or_else(|| panic!("没扫到 {kind:?} {value:?}，实际清单：{:#?}", r.deps))
    }

    fn note_has(d: &Dep, needle: &str) -> bool {
        d.note.as_deref().is_some_and(|n| n.contains(needle))
    }

    // 1
    #[test]
    fn include_absolute_path_is_a_host_dependency() {
        let r = scan_deps("server {\n    include /etc/nginx/snippets/ssl-params.conf;\n}\n");
        let d = dep(&r, DepKind::Include, "/etc/nginx/snippets/ssl-params.conf");
        assert_eq!(d.note, None, "绝对路径就是宿主的文件，不需要额外解释");
        assert_eq!(r.counts.get("include"), Some(&1));
    }

    // 2
    #[test]
    fn include_relative_path_is_noted() {
        let r = scan_deps("server {\n    include mime.types;\n}\n");
        let d = dep(&r, DepKind::Include, "mime.types");
        assert!(note_has(d, "相对"), "相对 include 必须标出来：{:?}", d.note);
        assert!(note_has(d, "nginx prefix"));
    }

    // 3
    #[test]
    fn include_wildcard_keeps_star() {
        let r = scan_deps("http {\n    include /etc/nginx/conf.d/*.conf;\n}\n");
        dep(&r, DepKind::Include, "/etc/nginx/conf.d/*.conf");
    }

    // 4
    #[test]
    fn certificate_and_private_key_are_two_deps() {
        let r = scan_deps(
            "server {\n\
             \x20   ssl_certificate     /etc/letsencrypt/live/foo.com/fullchain.pem;\n\
             \x20   ssl_certificate_key /etc/letsencrypt/live/foo.com/privkey.pem;\n\
             }\n",
        );
        assert_eq!(r.counts.get("certificate"), Some(&2));
        let cert = dep(
            &r,
            DepKind::Certificate,
            "/etc/letsencrypt/live/foo.com/fullchain.pem",
        );
        assert_eq!(cert.note, None);
        let key = dep(
            &r,
            DepKind::Certificate,
            "/etc/letsencrypt/live/foo.com/privkey.pem",
        );
        assert!(note_has(key, "私钥"), "私钥要和证书区分开：{:?}", key.note);
    }

    // 5
    #[test]
    fn root_is_a_dependency() {
        let r = scan_deps("server {\n    root /var/www/foo;\n}\n");
        let d = dep(&r, DepKind::Root, "/var/www/foo");
        assert_eq!(d.note, None, "绝对 root 不需要解释");
    }

    // 6
    #[test]
    fn alias_is_root_kind_with_note() {
        let r = scan_deps(
            "server {\n    location /static/ {\n        alias /data/static/;\n    }\n}\n",
        );
        let d = dep(&r, DepKind::Root, "/data/static/");
        assert!(
            note_has(d, "alias"),
            "alias 必须在 note 里标出来：{:?}",
            d.note
        );
    }

    // 7
    #[test]
    fn fastcgi_unix_socket_is_a_dependency() {
        let r = scan_deps(
            "server {\n    location ~ \\.php$ {\n        fastcgi_pass unix:/run/php/php8.2-fpm.sock;\n    }\n}\n",
        );
        dep(&r, DepKind::Socket, "unix:/run/php/php8.2-fpm.sock");
        assert_eq!(r.counts.get("socket"), Some(&1));
    }

    // 8
    #[test]
    fn fastcgi_tcp_endpoint_is_not_a_file_dependency() {
        let r = scan_deps(
            "server {\n    location ~ \\.php$ {\n        fastcgi_pass 127.0.0.1:9000;\n    }\n}\n",
        );
        assert!(r.deps.is_empty(), "TCP 端点不是文件依赖：{:?}", r.deps);
    }

    // 9
    #[test]
    fn proxy_pass_http_is_not_a_file_dependency() {
        // 宝塔的反代配置里 `proxy_pass http://127.0.0.1:8317;` 到处都是，
        // 报成依赖会把噪音当风险。
        let r = scan_deps(
            "server {\n\
             \x20   location ^~ / {\n\
             \x20       proxy_pass http://backend;\n\
             \x20       proxy_set_header Host $http_host;\n\
             \x20   }\n\
             }\n",
        );
        assert!(r.deps.is_empty(), "{:?}", r.deps);
    }

    // 10
    #[test]
    fn variable_value_is_kept_as_variable() {
        let r = scan_deps("server {\n    ssl_certificate $cert_dir/fullchain.pem;\n}\n");
        let d = dep(&r, DepKind::Variable, "$cert_dir/fullchain.pem");
        assert!(note_has(d, "无法静态解析"));
        assert!(
            !r.counts.contains_key("certificate"),
            "变量值不能算成证书路径"
        );
        assert_eq!(r.counts.get("variable"), Some(&1));
    }

    // 11
    #[test]
    fn commented_directives_are_ignored() {
        let r = scan_deps(
            "server {\n\
             \x20   # include /etc/x.conf;\n\
             \x20   #root /commented;\n\
             }\n",
        );
        assert!(r.deps.is_empty(), "注释掉的行不是依赖：{:?}", r.deps);
    }

    // 12 —— 最重要的一条：证明扫描器走遍所有块，不是只看顶层。
    #[test]
    fn directives_inside_location_block_are_scanned() {
        let text = "server {\n\
                    \x20   listen 443 ssl;\n\
                    \x20   server_name foo.com;\n\
                    \x20   location ~ \\.php$ {\n\
                    \x20       include fastcgi_params;\n\
                    \x20       fastcgi_pass unix:/run/php/php8.2-fpm.sock;\n\
                    \x20   }\n\
                    }\n";
        let r = scan_deps(text);
        // 相对 include 也收得到，且带着「相对」的说明。
        assert!(note_has(
            dep(&r, DepKind::Include, "fastcgi_params"),
            "相对"
        ));
        dep(&r, DepKind::Socket, "unix:/run/php/php8.2-fpm.sock");
        assert_eq!(r.deps.len(), 2, "块内两条依赖都要在：{:#?}", r.deps);
    }

    // 13
    #[test]
    fn empty_text_has_no_deps() {
        let r = scan_deps("");
        assert!(r.deps.is_empty());
        assert!(r.counts.is_empty());
        assert!(r.is_empty());

        let r = scan_deps("\n\n# 只有注释\n");
        assert!(r.deps.is_empty());
        assert!(r.counts.is_empty());
    }

    // 14
    #[test]
    fn detects_baota_as_conflict() {
        let text =
            "server {\n    #SSL-START SSL相关配置\n    root /www/wwwroot/a.com;\n    #SSL-END\n}\n";
        let g = detect_generator(text).expect("宝塔指纹应该能认出来");
        assert_eq!(g.kind, "baota");
        assert_eq!(g.label, "宝塔");
        assert!(g.conflicts, "宝塔还在管这份配置，复制过来就是双头管理");
        assert_eq!(g.evidence.len(), 1);
        assert!(g.evidence[0].contains("#SSL-START"));
    }

    // 15
    #[test]
    fn detects_certbot_without_conflict() {
        let text = "server {\n    # managed by Certbot\n    ssl_certificate /etc/letsencrypt/live/a.com/fullchain.pem;\n}\n";
        let g = detect_generator(text).expect("certbot 指纹应该能认出来");
        assert_eq!(g.kind, "certbot");
        assert!(!g.conflicts, "certbot 只管续期，不是双头管理");
    }

    // 16
    #[test]
    fn plain_config_has_no_generator() {
        let text =
            "server {\n    listen 80;\n    server_name a.com;\n    root /var/www/a.com;\n}\n";
        assert_eq!(detect_generator(text), None);
        assert_eq!(detect_generator(""), None);
    }

    // 17
    #[test]
    fn quoted_value_keeps_spaces() {
        let r = scan_deps("server {\n    root \"/srv/my site\";\n}\n");
        dep(&r, DepKind::Root, "/srv/my site");
    }

    // 18
    #[test]
    fn repeated_include_counts_once() {
        // 每个 location 都 include 同一个 snippet，但依赖只有一条。
        let text = "server {\n\
                    \x20   location /a { include fastcgi_params; fastcgi_pass unix:/run/php.sock; }\n\
                    \x20   location /b { include fastcgi_params; fastcgi_pass unix:/run/php.sock; }\n\
                    }\n";
        let r = scan_deps(text);
        assert_eq!(
            r.deps.len(),
            2,
            "重复的 include/socket 只算一条：{:#?}",
            r.deps
        );
        assert_eq!(r.counts.get("include"), Some(&1));
        assert_eq!(r.counts.get("socket"), Some(&1));
    }

    // 19 —— 真实素材：宝塔 ai_cpamp.conf 的形态（已删掉与本模块无关的行）。
    #[test]
    fn baota_site_config_shape() {
        let text = "\
server
{

    server_name cpamp;
    index index.html index.htm default.htm default.html;
    root /www/wwwroot/cpamp;
    #CERT-APPLY-CHECK--START
    # 用于SSL证书申请时的文件验证相关配置 -- 请勿删除
    include /www/server/zaobot/vhost/nginx/well-known/cpamp.conf;
    #CERT-APPLY-CHECK--END

    #SSL-START SSL相关配置
    #error_page 404/404.html;
    #SSL-END

    # 一键申请SSL证书验证目录相关设置
    location /.well-known/ {
        root /www/wwwroot/java_node_ssl;
    }

    # 禁止访问的敏感文件
    location ~* (\\.user.ini|\\.htaccess|\\.env.*)$
    {
        return 404;
    }

    access_log  /www/wwwlogs/ai/cpamp.log;
    error_log  /www/wwwlogs/ai/cpamp.error.log;
}
";
        let r = scan_deps(text);
        dep(
            &r,
            DepKind::Include,
            "/www/server/zaobot/vhost/nginx/well-known/cpamp.conf",
        );
        dep(&r, DepKind::Root, "/www/wwwroot/cpamp");
        // location 里的第二个 root 也是宿主路径，同样要列。
        dep(&r, DepKind::Root, "/www/wwwroot/java_node_ssl");
        assert_eq!(r.counts.get("root"), Some(&2));
        assert_eq!(r.counts.get("include"), Some(&1));
        // 宝塔每个站都写 wwwlogs，这两条以前是漏的。
        assert_eq!(r.counts.get("log"), Some(&2));
        dep(&r, DepKind::Log, "/www/wwwlogs/ai/cpamp.log");
        dep(&r, DepKind::Log, "/www/wwwlogs/ai/cpamp.error.log");
        assert_eq!(
            detect_generator(text).map(|g| g.kind),
            Some("baota".to_string())
        );
    }

    // 20 —— 真实素材：宝塔的 phpfpm_status.conf，5 个 location 各一个 socket。
    #[test]
    fn baota_phpfpm_status_shape() {
        let text = "\
server {
\tlisten 80;
\tserver_name 127.0.0.1;
\tallow 127.0.0.1;
\tlocation /nginx_status {
\t\tstub_status on;
\t\taccess_log off;
\t}
\tlocation /phpfpm_82_status {
\t\tfastcgi_pass unix:/tmp/php-cgi-82.sock;
\t\tinclude fastcgi_params;
\t\tfastcgi_param SCRIPT_FILENAME $fastcgi_script_name;
\t}
}
";
        let r = scan_deps(text);
        dep(&r, DepKind::Socket, "unix:/tmp/php-cgi-82.sock");
        dep(&r, DepKind::Include, "fastcgi_params");
        // `fastcgi_param SCRIPT_FILENAME $fastcgi_script_name;` 里的 `$` 不该
        // 造出一条 Variable：fastcgi_param 本身不是路径指令。
        assert!(!r.counts.contains_key("variable"), "{:#?}", r.deps);
        assert_eq!(r.deps.len(), 2);
    }

    // 21
    #[test]
    fn http_level_certificate_is_collected() {
        // 证书常写在 http 块里（一份给所有 server 用），深度和 server 块不同。
        let r = scan_deps(
            "http {\n\
             \x20   ssl_certificate     /etc/ssl/site.pem;\n\
             \x20   ssl_certificate_key /etc/ssl/site.key;\n\
             \x20   server { server_name a.com; }\n\
             }\n",
        );
        assert_eq!(r.counts.get("certificate"), Some(&2));
    }

    // 22
    #[test]
    fn zaobot_generated_config_only_depends_on_its_root() {
        // ZaoBot 自己建的站没有 include / 证书 / socket，只有用户给的站点目录。
        let text = "\
# 由 ZaoBot 生成于 1700000000  —— 手改会被下一次建站覆盖
server {
    listen 80;
    listen [::]:80;
    server_name example.com;

    root /var/www/example.com;
    index index.html index.htm;

    access_log /var/lib/zaobot/nginx/logs/example.com.access.log;
    error_log  /var/lib/zaobot/nginx/logs/example.com.error.log;

    location / {
        try_files $uri $uri/ =404;
    }

    location ~ /\\. {
        deny all;
    }
}
";
        let r = scan_deps(text);
        assert_eq!(
            r.deps.len(),
            3,
            "root + access_log + error_log：{:#?}",
            r.deps
        );
        dep(&r, DepKind::Root, "/var/www/example.com");
        // ZaoBot 自己的站也写日志，日志目录同样是导入后要落地的写依赖。
        dep(
            &r,
            DepKind::Log,
            "/var/lib/zaobot/nginx/logs/example.com.access.log",
        );
        dep(
            &r,
            DepKind::Log,
            "/var/lib/zaobot/nginx/logs/example.com.error.log",
        );
        assert_eq!(
            detect_generator(text),
            None,
            "ZaoBot 自己的配置不该被判成第三方面板"
        );
    }

    // 24 —— 宝塔配置的第一行。参数列表很长，只有第一个词是路径。
    #[test]
    fn proxy_cache_path_takes_only_the_first_argument() {
        let r = scan_deps(
            "proxy_cache_path /www/wwwroot/x/proxy_cache_dir levels=1:2 \
             keys_zone=cache:10m inactive=60m max_size=1g;\n",
        );
        let d = dep(&r, DepKind::CacheDir, "/www/wwwroot/x/proxy_cache_dir");
        assert!(
            note_has(d, "可写"),
            "缓存目录的 note 要说明 nginx 要写它：{:?}",
            d.note
        );
        // 整条语句（含 levels/keys_zone）当 value 就是错的。
        assert!(
            r.deps.iter().all(|d| !d.value.contains("levels=")),
            "{:#?}",
            r.deps
        );
        assert_eq!(r.deps.len(), 1, "一条指令只产出一条依赖：{:#?}", r.deps);
        assert_eq!(r.counts.get("cache_dir"), Some(&1));
    }

    // 25 —— 六个 `*_path` 指令都是「nginx 要可写的目录」。
    #[test]
    fn all_cache_and_temp_path_directives_are_cache_dirs() {
        let text = "\
fastcgi_cache_path  /www/server/fastcgi_cache levels=1:2 keys_zone=WORDPRESS:100m;
client_body_temp_path /var/lib/nginx/body;
proxy_temp_path       /var/lib/nginx/proxy;
fastcgi_temp_path     /var/lib/nginx/fastcgi;
uwsgi_temp_path       /var/lib/nginx/uwsgi;
scgi_temp_path        /var/lib/nginx/scgi;
";
        let r = scan_deps(text);
        for p in [
            "/www/server/fastcgi_cache",
            "/var/lib/nginx/body",
            "/var/lib/nginx/proxy",
            "/var/lib/nginx/fastcgi",
            "/var/lib/nginx/uwsgi",
            "/var/lib/nginx/scgi",
        ] {
            dep(&r, DepKind::CacheDir, p);
        }
        assert_eq!(r.deps.len(), 6, "{:#?}", r.deps);
        assert_eq!(r.counts.get("cache_dir"), Some(&6));
    }

    // 26 —— `access_log /p main;`：第二个参数是 format 名，不是路径。
    #[test]
    fn access_log_takes_path_not_format_name() {
        let r = scan_deps("server {\n    access_log /www/wwwlogs/x.log main;\n}\n");
        let d = dep(&r, DepKind::Log, "/www/wwwlogs/x.log");
        assert!(
            note_has(d, "reload"),
            "日志依赖要说明 reload 会失败：{:?}",
            d.note
        );
        assert_eq!(r.deps.len(), 1, "{:#?}", r.deps);
        assert_eq!(r.counts.get("log"), Some(&1));
    }

    // 27 —— `access_log off;` 关闭日志，值不是路径，不能报。
    #[test]
    fn access_log_off_is_not_a_dependency() {
        let r = scan_deps(
            "server {\n    location /nginx_status {\n        access_log off;\n    }\n}\n",
        );
        assert!(
            r.deps.is_empty(),
            "access_log off 不是路径依赖：{:#?}",
            r.deps
        );
        assert!(!r.counts.contains_key("log"));
    }

    // 28 —— `error_log /p warn;`：第二个参数是日志级别，不是路径。
    #[test]
    fn error_log_takes_path_not_level() {
        let r = scan_deps("server {\n    error_log /var/log/nginx/x.error.log warn;\n}\n");
        let d = dep(&r, DepKind::Log, "/var/log/nginx/x.error.log");
        assert!(note_has(d, "reload"));
        assert!(
            r.deps.iter().all(|d| d.value != "warn"),
            "warn 是级别：{:#?}",
            r.deps
        );
        assert_eq!(r.counts.get("log"), Some(&1));
    }

    // 28b —— 三种不是文件路径的值：stderr / syslog: / memory:
    //
    // 这三种报出来都是假依赖。`error_log stderr;` 在容器部署里很常见，
    // `access_log syslog:server=unix:/dev/log;` 是 syslog 到 socket（不是文件），
    // `error_log memory:32m;` 是内存缓冲。用户看到「依赖 stderr」只会困惑。
    #[test]
    fn log_targets_that_are_not_paths_are_skipped() {
        for text in [
            "server {\n    error_log stderr;\n}\n",
            "server {\n    error_log STDERR;\n}\n",
            "http {\n    access_log syslog:server=unix:/dev/log;\n}\n",
            "server {\n    error_log memory:32m;\n}\n",
        ] {
            let r = scan_deps(text);
            assert!(
                r.deps.is_empty(),
                "不该报成文件依赖：{text} → {:#?}",
                r.deps
            );
            assert!(!r.counts.contains_key("log"), "{text}");
        }
    }

    // 28c —— 但 `stderr` 只对 error_log 是特例，路径里含 "stderr" 不该被误杀
    #[test]
    fn path_containing_stderr_is_still_a_dependency() {
        let r = scan_deps("server {\n    access_log /var/log/stderr.log;\n}\n");
        dep(&r, DepKind::Log, "/var/log/stderr.log");
    }

    // 29 —— counts 的键是 `as_str()` 的值，不是 enum 的 Debug 名。
    #[test]
    fn counts_keys_are_snake_case_names() {
        let r = scan_deps(
            "proxy_cache_path /www/wwwroot/x/cache levels=1:2 keys_zone=k:10m;\n\
             server {\n    access_log /www/wwwlogs/x.log;\n}\n",
        );
        let keys: Vec<&str> = r.counts.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec!["cache_dir", "log"],
            "counts 的键：{:?}",
            r.counts
        );
        assert!(!keys.contains(&"CacheDir"), "{:?}", r.counts);
        assert!(!keys.contains(&"Log"), "{:?}", r.counts);
    }

    // 30 —— 真实素材：宝塔 bt-scp 站的开头与结尾（第一行 proxy_cache_path，
    // 末尾两个 wwwlogs）在改前一条都收不到。
    #[test]
    fn baota_site_cache_and_logs_are_collected() {
        let text = "\
proxy_cache_path /www/wwwroot/bt-scp.803344.xyz/proxy_cache_dir levels=1:2 keys_zone=bt-scp_803344_xyz_cache:20m inactive=1d max_size=5g;
server
{
    listen 80;
    server_name bt-scp.803344.xyz;
    root /www/wwwroot/bt-scp.803344.xyz;

    access_log  /www/wwwlogs/bt-scp.803344.xyz.log;
    error_log  /www/wwwlogs/bt-scp.803344.xyz.error.log;
}
";
        let r = scan_deps(text);
        dep(
            &r,
            DepKind::CacheDir,
            "/www/wwwroot/bt-scp.803344.xyz/proxy_cache_dir",
        );
        dep(&r, DepKind::Log, "/www/wwwlogs/bt-scp.803344.xyz.log");
        dep(&r, DepKind::Log, "/www/wwwlogs/bt-scp.803344.xyz.error.log");
        assert_eq!(r.deps.len(), 4, "{:#?}", r.deps);
        assert_eq!(r.counts.get("log"), Some(&2));
        assert_eq!(r.counts.get("cache_dir"), Some(&1));
    }

    // 23
    #[test]
    fn serde_contract() {
        // 前端按 snake_case 取 kind，按 dep 的字段名取值——这是契约。
        let r = scan_deps("server { include /etc/x.conf; }\n");
        let json = serde_json::to_string(&r).unwrap();
        assert!(json.contains("\"kind\":\"include\""), "{json}");
        assert!(json.contains("\"counts\":{\"include\":1}"), "{json}");
        assert!(
            !json.contains("\"note\""),
            "没有 note 时不输出该字段：{json}"
        );
    }
}
