//! 站点扫描。回答一个问题：**ZaoBot 目录下现在有哪些站，每个站长什么样。**
//!
//! 建站剧本（`site_create`）把配置写到 `{data_dir}/nginx/sites-available`，
//! 与宿主的 `/etc/nginx` 物理隔离（见 ADR-007）。所以这里只读一个目录：
//! 不需要 nginx 二进制、不需要 root、也不会碰到宿主原有的站点。
//!
//! 三条约定：
//!
//! 1. **只读**。扫描不建目录、不写文件、不调 nginx——它是查询接口的底座，
//!    不该有副作用。目录不存在就老实回答「没有纳管」，不自动创建。
//! 2. **单点失败不扩散**。某个 `.conf` 读不出来就跳过并 `warn`，其余站点照常
//!    返回。一个手滑写坏的配置不该让整页列表空白——那等于用户失去了修复入口。
//! 3. **解析是纯函数**。`parse_conf` 只吃字符串、不碰磁盘，于是 nginx 语法的
//!    边角可以脱离文件系统测干净，也方便以后拿来做「导入已有站点」的预览。
//!
//! 解析器不是 nginx 语法解析器，只是一个**够用的读取器**：按 `;` 切指令、
//! 按 `{}` 跟块深度、只认 server 块自己那一层的指令。它不解释 `map`、`if`、
//! 正则 location 的语义，也不需要——面板只要回答「域名、根目录、端口、日志」。

pub mod deps;
pub mod generate;
pub mod php;
pub mod spec;
pub mod validate;

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::spec::{ContainerRef, Origin, SiteKind, parse_meta};

/// ZaoBot 生成的配置第一行固定带这个标记，用来区分「面板建的站」和「手工放进来
/// 的配置」。只许出现在文件头：正文深处的同名注释不算，否则一份手工配置里
/// 随手写的说明就能冒充面板产物。
const ZAOBOT_MARK: &str = "由 ZaoBot 生成";

/// 只看文件头这么多字节。ZaoBot 的标记在第一行，512 字节足够容纳多行注释头。
const HEAD_BYTES: usize = 512;

/// 站点配置的后缀。nginx 的 `sites-available` 约定，也决定了域名怎么从文件名反推。
const CONF_SUFFIX: &str = ".conf";

/// 一个站点。字段顺序与 serde 输出顺序一致，前端按名字取值。
#[derive(Debug, Clone, Serialize)]
pub struct Site {
    /// 主域名 = 配置文件名去掉 .conf。
    ///
    /// 不用 `server_name` 的第一项：域名是**文件身份**，改名要靠重命名文件；
    /// 而 `server_name` 是内容，可能被手改成别的。二者不一致时以文件名准，
    /// 这样列表里的每一项都能唯一对应磁盘上的一个文件。
    pub domain: String,
    /// 配置里 server_name 的全部值（可能含 www 别名）
    pub server_names: Vec<String>,
    /// 第一个 server 块里的 root 指令
    pub root: Option<String>,
    /// 所有 listen 指令的原始文本，例如 ["80", "[::]:80", "443 ssl"]
    pub listen: Vec<String>,
    /// sites-enabled 里是否存在同名条目（软链、普通文件、悬空软链都算）
    pub enabled: bool,
    /// sites-enabled 里的同名条目是否**软链**。普通文件（管理员手工放的）为 false：
    /// site_disable / site_delete 只处理软链，界面据此禁用会失败的操作。
    pub enabled_is_symlink: bool,
    /// 配置文件绝对路径
    pub config_path: String,
    /// `sites-available/<domain>.conf` 本身是否是软链。
    ///
    /// 管理员可能把这个配置换成指向宿主配置的软链。此时 `site_write` 的
    /// 「临时文件 + rename」会把软链替换成普通文件（目标文件却可能没变），
    /// 等于悄悄改了文件类型；启用/停用/删除的 `check_conf expect: file`
    /// 也会拒绝软链。前端据此提前禁用结构化操作。文件不存在/读不到为 false。
    pub config_is_symlink: bool,
    /// 配置文件字节数
    pub bytes: u64,
    /// 配置文件最后修改时间（unix 秒）；拿不到就是 0
    pub modified_at: i64,
    pub access_log: Option<String>,
    pub error_log: Option<String>,
    /// 文件头含 "由 ZaoBot 生成" 标记。手工放进来的配置为 false
    pub created_by_zaobot: bool,
    // ---- 以下字段来自 zaobot-meta；没有 meta 时按配置内容推断 ----
    /// `php` / `proxy` / `static` / `html` / 其它未上线类型
    pub kind: String,
    pub remark: Option<String>,
    /// php 站点的版本（meta 里没有时从 socket 文件名推导，如 php8.3-fpm.sock）
    pub php_version: Option<String>,
    /// proxy 站点的上游（host[:port]；手写配置里是 proxy_pass 的原始值）
    pub proxy_upstream: Option<String>,
    /// proxy 站点的 `proxy_set_header Host` 值（zaobot-meta 优先；生成器缺省写 $host）
    pub proxy_send_host: Option<String>,
    /// php 站点的 fastcgi 目标（zaobot-meta 优先；只给版本时给宿主上**探测到**
    /// 的真实池，探测不到才退回历史默认路径 `/run/php/php<版本>-fpm.sock`）
    pub php_socket: Option<String>,
    /// zaobot / import / docker。手写配置没有 meta，一律按 import 处理。
    pub origin: Origin,
    /// 从容器页接入的反代所关联的容器
    pub container: Option<ContainerRef>,
    /// 整站重定向目标；未启用为 None。
    pub redirect_target: Option<String>,
    /// 301 / 302；未启用为 None。
    pub redirect_status: Option<u16>,
    /// static / html 的 SPA 回退。
    pub spa: bool,
}

/// 一次扫描的结果。root 不存在时 has_root=false，sites 为空。
///
/// 为什么区分「目录不存在」和「目录空的」：前者是没纳管 nginx（界面该引导纳管），
/// 后者是纳管了但还没建站（界面该引导建站）。两种情况的前端文案完全不同，
/// 所以不能都退化成空列表。
#[derive(Debug, Clone, Serialize)]
pub struct SiteIndex {
    /// {data_dir}/nginx
    pub root: String,
    pub has_root: bool,
    /// 按 domain 升序
    pub sites: Vec<Site>,
}

/// 解析单个配置文件。纯函数，不碰磁盘——这是测试的重点。
///
/// 见模块文档末尾关于「够用的读取器」的说明。约定：
///
/// - `#` 之后整行丢弃（ZaoBot 生成的配置里没有引号内的 `#`）。
/// - 指令不跨行，按行处理；一行可以写多条指令。
/// - 只看**第一个** server 块；出现第二个时给一条 `warn` 并忽略后续。
/// - `server_name` 收该块内所有值；`root` / `access_log` / `error_log` 取
///   第一个出现的值；`listen` 全部收下。
/// - 指令名大小写不敏感：nginx 本身敏感，但放宽不会解析出错，只会少一些
///   「大小写写错就整站看不见」的困惑。
pub fn parse_conf(text: &str) -> ParsedConf {
    let mut out = ParsedConf::default();
    // 未闭合的语句片段：`server` 与 `{` 可能分处两行，所以要跨行保留。
    let mut pending = String::new();
    let mut depth = 0usize;
    // 第一个 server 块**块体**所在的深度；None 表示当前不在那个块里。
    let mut server_depth: Option<usize> = None;
    let mut servers = 0usize;

    for raw in text.lines() {
        let line = strip_comment(raw);
        let mut quote: Option<char> = None;

        for ch in line.chars() {
            // 引号内的 `{ } ;` 是普通字符。`root "/srv/a;b"` 这种写法很少见，
            // 但误判一次就会把后面的结构全带偏，代价比多记一个状态高。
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
                '{' => {
                    let keyword = first_word(&pending).map(str::to_ascii_lowercase);
                    pending.clear();
                    depth += 1;
                    if keyword.as_deref() == Some("server") {
                        servers += 1;
                        if servers == 1 {
                            server_depth = Some(depth);
                        } else if servers == 2 {
                            tracing::warn!(
                                "一个配置文件里出现了多个 server 块；按约定只解析第一个，其余忽略"
                            );
                        }
                    }
                }
                '}' => {
                    pending.clear();
                    depth = depth.saturating_sub(1);
                    // 退出第一个 server 块：后面的块不再收。
                    if server_depth.is_some_and(|d| depth < d) {
                        server_depth = None;
                    }
                }
                ';' => {
                    if server_depth.is_some() {
                        // location 里的 proxy_pass / fastcgi_pass 也算数：判断
                        // 「这是不是反代/PHP 站」只看指令在不在，不管嵌套层级。
                        record_upstreams(&mut out, &pending);
                    }
                    if server_depth == Some(depth) {
                        apply_directive(&mut out, &pending);
                    }
                    pending.clear();
                }
                _ => pending.push(ch),
            }
        }
        // 行与行之间补一个分隔符，避免 `listen\n80;` 被拼成一个词。
        pending.push(' ');
    }

    out
}

/// 解析结果。与 `Site` 分开是因为它不含任何文件系统信息——
/// 这样解析逻辑可以只喂字符串来测。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParsedConf {
    pub server_names: Vec<String>,
    pub root: Option<String>,
    pub listens: Vec<String>,
    pub access_log: Option<String>,
    pub error_log: Option<String>,
    /// 第一个 `proxy_pass` 的目标（原始文本）。用于推断手写配置的类型。
    pub proxy_pass: Option<String>,
    /// 第一个 `fastcgi_pass` 的目标（原始文本）。
    pub fastcgi_pass: Option<String>,
    /// 第一个 `proxy_set_header Host` 的值（原始文本）。
    pub proxy_send_host: Option<String>,
}

/// 扫描站点目录。
///
/// - 目录不存在 → has_root=false，不报错（没纳管时就是这种情况）
/// - 单个文件读失败 → 跳过它并 warn，不让整个列表失败
pub async fn scan(root: impl AsRef<Path>) -> SiteIndex {
    let root = absolutize(root.as_ref());
    let avail = root.join("sites-available");
    let enabled_dir = root.join("sites-enabled");

    let is_dir = tokio::fs::metadata(&root).await.is_ok_and(|m| m.is_dir());
    if !is_dir {
        return SiteIndex {
            root: root.display().to_string(),
            has_root: false,
            sites: Vec::new(),
        };
    }

    let mut domains: Vec<String> = Vec::new();
    match tokio::fs::read_dir(&avail).await {
        Ok(mut rd) => loop {
            match rd.next_entry().await {
                Ok(Some(entry)) => {
                    if entry.file_type().await.is_ok_and(|t| t.is_dir()) {
                        continue;
                    }
                    // 非 UTF-8 文件名没法进 Site.domain；跳过比丢字符好。
                    let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                        continue;
                    };
                    let Some(domain) = name.strip_suffix(CONF_SUFFIX) else {
                        continue;
                    };
                    if !domain.is_empty() {
                        domains.push(domain.to_string());
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    tracing::warn!(dir = %avail.display(), error = %e, "扫描站点目录时中断");
                    break;
                }
            }
        },
        // 目录不存在不是错误：纳管了 nginx 但一个站都没建就是这个状态。
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(dir = %avail.display(), error = %e, "读不到站点目录"),
    }

    let mut sites = Vec::with_capacity(domains.len());
    for domain in domains {
        match load(&avail, &enabled_dir, &domain).await {
            Ok(site) => sites.push(site),
            Err(e) => {
                tracing::warn!(domain = %domain, error = %e, "跳过读不出来的站点配置");
            }
        }
    }
    sites.sort_by(|a, b| a.domain.cmp(&b.domain));

    SiteIndex {
        root: root.display().to_string(),
        has_root: true,
        sites,
    }
}

/// 给 `GET /api/sites/{domain}` 用。domain 里不允许出现 `/` 或 `..`。
///
/// 这个函数是**唯一**把外部字符串拼进文件路径的地方，所以校验放在这里：
/// 路由层漏校验也不会变成目录穿越。
pub async fn one(root: impl AsRef<Path>, domain: &str) -> Option<Site> {
    if !is_plain_domain(domain) {
        tracing::warn!(domain = %domain, "站点名含非法字符，拒绝访问");
        return None;
    }
    let root = absolutize(root.as_ref());
    match load(
        &root.join("sites-available"),
        &root.join("sites-enabled"),
        domain,
    )
    .await
    {
        Ok(site) => Some(site),
        // 文件不存在是正常的 404，不刷日志。
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => {
            tracing::warn!(domain = %domain, error = %e, "读站点配置失败");
            None
        }
    }
}

/// 读一个站点。`domain` 必须是已校验过的裸名字（不含路径分隔符）。
async fn load(avail: &Path, enabled_dir: &Path, domain: &str) -> std::io::Result<Site> {
    let name = format!("{domain}{CONF_SUFFIX}");
    let path = avail.join(&name);
    let text = tokio::fs::read_to_string(&path).await?;
    let parsed = parse_conf(&text);

    let md = tokio::fs::metadata(&path).await.ok();
    let bytes = md.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified_at = md
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // 用 symlink_metadata：软链指向的文件被删了（悬空链接），nginx 该目录里
    // 仍然「有这一项」，界面也应该显示已启用，而不是假装它不存在。
    // 同时记下条目类型：只有软链能由 site_disable / site_delete 安全移除；
    // 普通文件是管理员手工放的，面板不会去删，UI 据此阻止会失败的操作。
    let enabled_meta = tokio::fs::symlink_metadata(enabled_dir.join(&name))
        .await
        .ok();
    let enabled = enabled_meta.is_some();
    let enabled_is_symlink = enabled_meta
        .as_ref()
        .is_some_and(|m| m.file_type().is_symlink());

    // 用 symlink_metadata 看叶子本身：metadata 会跟随软链，回答不了
    // 「配置文件是不是被换成了软链」。读不到就当普通文件（false），
    // 不影响上面已经读到内容的站点。
    let config_is_symlink = tokio::fs::symlink_metadata(&path)
        .await
        .is_ok_and(|m| m.file_type().is_symlink());

    // 文件头的 zaobot-meta 是结构化字段的唯一来源。读坏了不静默当外部配置：
    // 记一条 warn，同时退回「按配置内容推断」——列表仍然要能显示这个站，
    // 否则用户连修复入口都没有。
    let meta = match parse_meta(&text) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(domain = %domain, error = %e, "zaobot-meta 解析失败，按外部配置推断");
            None
        }
    };

    let (
        kind,
        remark,
        php_version,
        proxy_upstream,
        proxy_send_host,
        php_socket,
        origin,
        container,
        redirect_target,
        redirect_status,
        spa,
    ) = match meta {
        Some(spec) => {
            let php_version = spec.php.as_ref().and_then(|p| {
                p.version
                    .clone()
                    .or_else(|| p.socket.as_deref().and_then(version_from_socket))
            });
            // 只给了版本时，接口直接给出最终值，前端不必自己推导。先看宿主上
            // 探测到的真实池（RHEL / Rocky / Alma 是 /run/php-fpm/www.sock，
            // 不是 Debian 的版本路径），一个都没探测到才退回历史默认路径——
            // 接口契约与修复前逐字相同，界面不会因为「本机没装 php-fpm」变空。
            let php_socket = spec
                .php
                .as_ref()
                .and_then(|p| p.socket.clone())
                .or_else(|| {
                    php_version
                        .as_deref()
                        .map(|v| crate::php::display_socket(v, &crate::php::probe(Some(v))))
                });
            let proxy_upstream = spec.proxy.as_ref().map(|p| p.upstream.clone());
            // meta 没写 send_host 时生成器会写 $host；从配置读回真实生效值。
            let proxy_send_host = spec
                .proxy
                .as_ref()
                .and_then(|p| p.send_host.clone())
                .or_else(|| parsed.proxy_send_host.clone());
            (
                spec.kind.as_str().to_string(),
                spec.remark,
                php_version,
                proxy_upstream,
                proxy_send_host,
                php_socket,
                spec.origin.unwrap_or(Origin::ZaoBot),
                spec.container,
                spec.redirect.as_ref().map(|r| r.target.clone()),
                spec.redirect.as_ref().map(|r| r.status),
                spec.spa,
            )
        }
        None => {
            // 手写/导入的配置没有 meta：拿第一个 server 块里的关键指令推断。
            // 只做这三种判断（ADR-017 决策一明确不做「尽力反推规格」）：
            // 有 proxy_pass 是反代，有 fastcgi_pass 是 PHP，否则静态。
            let kind = if parsed.proxy_pass.is_some() {
                SiteKind::Proxy
            } else if parsed.fastcgi_pass.is_some() {
                SiteKind::Php
            } else {
                SiteKind::Static
            };
            (
                kind.as_str().to_string(),
                None,
                parsed.fastcgi_pass.as_deref().and_then(version_from_socket),
                parsed.proxy_pass.clone(),
                parsed.proxy_send_host.clone(),
                parsed.fastcgi_pass.as_deref().map(socket_display),
                Origin::Import,
                None,
                None,
                None,
                false,
            )
        }
    };

    Ok(Site {
        domain: domain.to_string(),
        server_names: parsed.server_names,
        root: parsed.root,
        listen: parsed.listens,
        enabled,
        enabled_is_symlink,
        config_path: path.display().to_string(),
        config_is_symlink,
        bytes,
        modified_at,
        access_log: parsed.access_log,
        error_log: parsed.error_log,
        created_by_zaobot: zaobot_generated(&text),
        kind,
        remark,
        php_version,
        proxy_upstream,
        proxy_send_host,
        php_socket,
        origin,
        container,
        redirect_target,
        redirect_status,
        spa,
    })
}

/// `fastcgi_pass` 的目标 → 面向用户的 socket 写法。
/// nginx 里是 `unix:/run/php/x.sock`；表单与 zaobot-meta 里用裸路径。
fn socket_display(target: &str) -> String {
    target.strip_prefix("unix:").unwrap_or(target).to_string()
}

/// 从 `unix:/run/php/php8.3-fpm.sock` 或 `php8.2-fpm.sock` 里取版本号。
/// 取不到就 `None`——宁可让界面上留空，也不猜一个版本。
fn version_from_socket(target: &str) -> Option<String> {
    // 必须先出现 `php`：否则 `127.0.0.1:9000` 的前半段会被当成版本号。
    let (_, rest) = target.split_once("php")?;
    for part in rest.split("php") {
        let v: String = part
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if v.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            let trimmed = v.trim_end_matches('.');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// 把注释剥掉。`#` 在引号内也算注释起点——这是任务书明确允许的简化，
/// 理由是 ZaoBot 生成的配置里没有引号内的 `#`，而完整实现需要先做词法切分。
///
/// `pub(crate)`：`deps` 也用它（导入的宿主配置同样要按 `#` 切注释），
/// 复制一份到那边两份逻辑迟早会分叉。
pub(crate) fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    }
}

/// 按空白切词，剥掉引号，保留引号内的空格（`root "/srv/my site"`）。
///
/// `pub(crate)`：`deps` 复用同一套切词。两处都要处理「引号里的空格」，
/// 拆成两份一定会出现一边改了一边没改的偏差。
pub(crate) fn tokens(stmt: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut open = false;
    for ch in stmt.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    open = true;
                }
                c if c.is_whitespace() => {
                    if open {
                        out.push(std::mem::take(&mut cur));
                        open = false;
                    }
                }
                c => {
                    cur.push(c);
                    open = true;
                }
            },
        }
    }
    if open {
        out.push(cur);
    }
    // 空的引号串（`server_name "";`）对界面没有意义，丢掉。
    out.retain(|s| !s.is_empty());
    out
}

fn first_word(s: &str) -> Option<&str> {
    s.split_whitespace().next()
}

/// 把一条指令写进结果。未知指令直接忽略——nginx 有几十条指令，
/// 我们只关心能变成结构化字段的那五条。
fn apply_directive(out: &mut ParsedConf, stmt: &str) {
    let mut words = tokens(stmt);
    if words.is_empty() {
        return;
    }
    let name = words.remove(0).to_ascii_lowercase();
    match name.as_str() {
        "server_name" => out.server_names.extend(words),
        "root" => {
            if out.root.is_none() {
                out.root = words.into_iter().next();
            }
        }
        "access_log" => {
            if out.access_log.is_none() {
                // 第二个参数是日志格式名（`access_log /p main;`），不是路径。
                out.access_log = words.into_iter().next();
            }
        }
        "error_log" => {
            if out.error_log.is_none() {
                out.error_log = words.into_iter().next();
            }
        }
        // 保留原始文本：`[::]:443 ssl` 里的参数是端口语义的一部分，
        // 拆成字段就得替 nginx 解释一堆修饰符，反而更容易错。
        "listen" if !words.is_empty() => out.listens.push(words.join(" ")),
        _ => {}
    }
}

/// 记录 `proxy_pass` / `fastcgi_pass` 的目标。只取第一个：一个 server 块里
/// 多条同指令时，第一条足够回答「这是什么类型的站」。
fn record_upstreams(out: &mut ParsedConf, stmt: &str) {
    let mut words = tokens(stmt);
    if words.is_empty() {
        return;
    }
    let name = words.remove(0).to_ascii_lowercase();
    match name.as_str() {
        "proxy_pass" if out.proxy_pass.is_none() => {
            out.proxy_pass = words.into_iter().next();
        }
        "fastcgi_pass" if out.fastcgi_pass.is_none() => {
            out.fastcgi_pass = words.into_iter().next();
        }
        // `proxy_set_header Host app.internal;` 的第二个词是值。
        // 只认 Host（大小写不敏感）；其它头不是站点的结构化属性。
        "proxy_set_header"
            if out.proxy_send_host.is_none()
                && words.len() >= 2
                && words[0].eq_ignore_ascii_case("host") =>
        {
            out.proxy_send_host = Some(words[1].clone());
        }
        _ => {}
    }
}

/// 文件头是否带 ZaoBot 标记。
fn zaobot_generated(text: &str) -> bool {
    let mut head = String::new();
    for line in text.lines() {
        if head.len() >= HEAD_BYTES {
            break;
        }
        head.push_str(line);
        head.push('\n');
    }
    head.contains(ZAOBOT_MARK)
}

/// 站点名是否只是「一个文件名」。拒绝 `/`、`\`、`..`、NUL：
/// 前三个是目录穿越，NUL 会让系统调用直接失败。反斜杠在 Linux 上合法，
/// 但这里宁可多拒一个字符，也不想哪天在 Windows 上被当成分隔符。
fn is_plain_domain(domain: &str) -> bool {
    !domain.is_empty()
        && !domain.contains('/')
        && !domain.contains('\\')
        && !domain.contains("..")
        && !domain.contains('\0')
}

/// 统一成绝对路径：`Site.config_path` 的文档承诺是绝对路径，不该指望每个
/// 调用方都记得传绝对目录。失败就原样返回，让后面的文件操作去报错。
fn absolutize(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static SEQ: AtomicUsize = AtomicUsize::new(0);

    /// 每个测试一个独立目录：测试并行跑，共用路径会互相踩。
    fn tmpdir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "zaobot-sites-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 建好 sites-available / sites-enabled，返回 (root, avail, enabled)。
    fn layout(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let root = tmpdir(tag);
        let avail = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::create_dir_all(&enabled).unwrap();
        (root, avail, enabled)
    }

    fn write(dir: &Path, name: &str, body: &str) {
        std::fs::write(dir.join(name), body).unwrap();
    }

    /// 与 `site_create` 剧本写出来的内容同构。
    const ZAOBOT_CONF: &str = "\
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
}
";

    fn meta_conf(json: &str, body: &str) -> String {
        format!("# 由 ZaoBot 生成\n# zaobot-meta: {json}\n{body}\n")
    }

    // ---------- parse_conf ----------

    #[test]
    fn parse_zaobot_generated_config() {
        let p = parse_conf(ZAOBOT_CONF);
        assert_eq!(p.server_names, vec!["example.com"]);
        assert_eq!(p.root.as_deref(), Some("/var/www/example.com"));
        assert_eq!(p.listens, vec!["80", "[::]:80"]);
        assert_eq!(
            p.access_log.as_deref(),
            Some("/var/lib/zaobot/nginx/logs/example.com.access.log")
        );
        assert_eq!(
            p.error_log.as_deref(),
            Some("/var/lib/zaobot/nginx/logs/example.com.error.log")
        );
    }

    #[test]
    fn parse_collects_every_listen() {
        let p = parse_conf(
            "server {\n\
             \x20 listen 80;\n\
             \x20 listen [::]:80;\n\
             \x20 listen 443 ssl;\n\
             \x20 listen [::]:443 ssl;\n\
             }\n",
        );
        assert_eq!(p.listens, vec!["80", "[::]:80", "443 ssl", "[::]:443 ssl"]);
    }

    #[test]
    fn parse_drops_comments() {
        let p = parse_conf(
            "# root /from-comment;\n\
             server {\n\
             \x20   server_name a.com;  # 行尾注释\n\
             \x20   # root /also-comment;\n\
             }\n",
        );
        assert_eq!(p.server_names, vec!["a.com"]);
        assert_eq!(p.root, None, "注释里的 root 不算数");
    }

    #[test]
    fn parse_strips_quotes() {
        let p = parse_conf("server { server_name \"a.com\" 'b.com' c.com; }");
        assert_eq!(p.server_names, vec!["a.com", "b.com", "c.com"]);
    }

    #[test]
    fn parse_directive_names_case_insensitive() {
        let p = parse_conf(
            "Server {\n\
             \x20 SERVER_NAME A.com;\n\
             \x20 Listen 8080;\n\
             \x20 ROOT /srv/site;\n\
             }\n",
        );
        assert_eq!(p.server_names, vec!["A.com"]);
        assert_eq!(p.listens, vec!["8080"]);
        assert_eq!(p.root.as_deref(), Some("/srv/site"));
    }

    #[test]
    fn parse_keeps_wildcard_names() {
        let p = parse_conf("server { server_name *.a.com www.a.com; }");
        assert_eq!(
            p.server_names,
            vec!["*.a.com", "www.a.com"],
            "通配符原样保留，不做校验"
        );
    }

    #[test]
    fn parse_empty_text_returns_defaults() {
        assert_eq!(parse_conf(""), ParsedConf::default());
        assert_eq!(parse_conf("\n\n# 只有注释\n"), ParsedConf::default());
    }

    #[test]
    fn parse_empty_server_block() {
        let p = parse_conf("server {\n}\n");
        assert_eq!(p, ParsedConf::default());
    }

    #[test]
    fn parse_two_directives_on_one_line() {
        let p = parse_conf("server { listen 80; server_name a.com; root /srv; }");
        assert_eq!(p.listens, vec!["80"]);
        assert_eq!(p.server_names, vec!["a.com"]);
        assert_eq!(p.root.as_deref(), Some("/srv"));
    }

    #[test]
    fn parse_ignores_directives_outside_server() {
        // server 块在 http 块里（完整 nginx.conf 的形态）：非 server 层的
        // root / listen 不该被当成站点属性。
        let p = parse_conf(
            "http {\n\
             \x20   root /http-level;\n\
             \x20   listen 9999;\n\
             \x20   server {\n\
             \x20       server_name a.com;\n\
             \x20       root /srv;\n\
             \x20   }\n\
             }\n",
        );
        assert_eq!(p.server_names, vec!["a.com"]);
        assert_eq!(p.root.as_deref(), Some("/srv"));
        assert!(p.listens.is_empty(), "http 层的 listen 不属于站点");
    }

    #[test]
    fn parse_takes_first_server_block_only() {
        let p = parse_conf(
            "server {\n  server_name first.com;\n  root /one;\n}\n\
             server {\n  server_name second.com;\n  root /two;\n  listen 81;\n}\n",
        );
        assert_eq!(p.server_names, vec!["first.com"]);
        assert_eq!(p.root.as_deref(), Some("/one"));
        assert!(p.listens.is_empty(), "第二个块的 listen 不能被算进第一个站");
    }

    #[test]
    fn parse_root_ignores_location_scope() {
        // location 里的 root 是那段路径的私有配置，不是站点根目录。
        let p = parse_conf(
            "server {\n\
             \x20   server_name a.com;\n\
             \x20   location /deep/ {\n\
             \x20       root /inner;\n\
             \x20   }\n\
             \x20   root /outer;\n\
             }\n",
        );
        assert_eq!(p.root.as_deref(), Some("/outer"));
    }

    #[test]
    fn parse_log_takes_first_token_as_path() {
        let p = parse_conf(
            "server {\n\
             \x20   access_log /var/log/a.log main;\n\
             \x20   error_log /var/log/a.err warn;\n\
             }\n",
        );
        assert_eq!(p.access_log.as_deref(), Some("/var/log/a.log"));
        assert_eq!(p.error_log.as_deref(), Some("/var/log/a.err"));
    }

    // ---------- scan ----------

    #[tokio::test]
    async fn scan_missing_root_is_not_an_error() {
        let dir = tmpdir("missing");
        let root = dir.join("nginx");
        let idx = scan(&root).await;
        assert!(!idx.has_root);
        assert!(idx.sites.is_empty());
        assert!(idx.root.ends_with("nginx"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scan_root_without_site_dirs_is_empty() {
        // 纳管了 nginx 但还没建过站：目录在，sites-available 不在。
        let dir = tmpdir("nodirs");
        let idx = scan(&dir).await;
        assert!(idx.has_root);
        assert!(idx.sites.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn scan_reports_disabled_site() {
        let (root, avail, _enabled) = layout("disabled");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        let idx = scan(&root).await;
        assert_eq!(idx.sites.len(), 1);
        assert!(!idx.sites[0].enabled, "sites-enabled 里没有就是未启用");
        assert!(
            !idx.sites[0].enabled_is_symlink,
            "条目不存在时不能声称是软链"
        );
        assert!(
            !idx.sites[0].config_is_symlink,
            "普通配置文件不能声称是软链"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_reports_symlinked_site_as_enabled() {
        let (root, avail, enabled) = layout("symlink");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        std::os::unix::fs::symlink(avail.join("a.com.conf"), enabled.join("a.com.conf")).unwrap();
        let idx = scan(&root).await;
        assert_eq!(idx.sites.len(), 1);
        assert!(idx.sites[0].enabled);
        assert!(idx.sites[0].enabled_is_symlink, "面板建的启用项是软链");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_reports_dangling_symlink_as_enabled_symlink() {
        // 目标文件被删了，但 sites-enabled 里的软链还在：nginx 会加载这个
        // 悬空链接（通常直接报错），列表要如实显示「已启用 + 软链」。
        let (root, avail, enabled) = layout("dangling");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        std::os::unix::fs::symlink(avail.join("gone.conf"), enabled.join("a.com.conf")).unwrap();
        let idx = scan(&root).await;
        assert_eq!(idx.sites.len(), 1);
        assert!(idx.sites[0].enabled, "悬空软链仍然是 enabled 目录里的一项");
        assert!(idx.sites[0].enabled_is_symlink, "悬空软链的类型仍是软链");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn scan_reports_a_symlinked_config_file() {
        // 管理员把 sites-available 里的配置换成了指向宿主配置的软链：
        // 站点仍然可见（能读到内容），但必须标出叶子是软链，前端据此禁用
        // 结构化编辑/启停/删除——site_write 的 rename 会把软链替换成普通文件。
        let (root, avail, _enabled) = layout("config-symlink");
        write(&root, "host.conf", ZAOBOT_CONF);
        std::os::unix::fs::symlink(root.join("host.conf"), avail.join("a.com.conf")).unwrap();
        let idx = scan(&root).await;
        assert_eq!(idx.sites.len(), 1, "软链能读到内容，站点不能被跳过");
        let s = &idx.sites[0];
        assert!(s.config_is_symlink, "配置文件是软链必须标出来");
        assert_eq!(s.domain, "a.com");
        assert_eq!(s.bytes, ZAOBOT_CONF.len() as u64);
        assert!(
            !s.enabled_is_symlink,
            "sites-enabled 里没有条目，不能与配置文件软链混淆"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn scan_reports_plain_file_in_enabled_as_enabled() {
        // 有人不用软链，直接复制一份到 sites-enabled。存在就算启用，
        // 但要标出它不是软链——面板的停用 / 删除剧本不会碰普通文件。
        let (root, avail, enabled) = layout("plainfile");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        write(&enabled, "a.com.conf", ZAOBOT_CONF);
        let idx = scan(&root).await;
        assert!(idx.sites[0].enabled);
        assert!(
            !idx.sites[0].enabled_is_symlink,
            "普通文件不是软链，UI 要据此禁用停用 / 删除"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn scan_skips_files_without_conf_suffix() {
        let (root, avail, _) = layout("suffix");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        write(&avail, "README.md", "说明");
        write(&avail, "b.com.conf.bak", ZAOBOT_CONF);
        let idx = scan(&root).await;
        let domains: Vec<&str> = idx.sites.iter().map(|s| s.domain.as_str()).collect();
        assert_eq!(domains, vec!["a.com"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn scan_empty_conf_keeps_domain() {
        let (root, avail, _) = layout("empty");
        write(&avail, "empty.test.conf", "");
        let idx = scan(&root).await;
        assert_eq!(idx.sites.len(), 1);
        let s = &idx.sites[0];
        assert_eq!(s.domain, "empty.test", "域名来自文件名，空文件也有域名");
        assert!(s.server_names.is_empty());
        assert_eq!(s.root, None);
        assert_eq!(s.bytes, 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn scan_flags_zaobot_generated_header() {
        let (root, avail, _) = layout("marker");
        write(&avail, "zaobot.com.conf", ZAOBOT_CONF);
        write(
            &avail,
            "hand.com.conf",
            "# 我手工写的，别覆盖\nserver {\n    server_name hand.com;\n}\n",
        );
        let idx = scan(&root).await;
        let zaobot = idx.sites.iter().find(|s| s.domain == "zaobot.com").unwrap();
        let hand = idx.sites.iter().find(|s| s.domain == "hand.com").unwrap();
        assert!(zaobot.created_by_zaobot);
        assert!(!hand.created_by_zaobot, "手工配置不能被误认为面板产物");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn scan_sorts_by_domain() {
        let (root, avail, _) = layout("sort");
        for d in ["c.com", "a.com", "b.com"] {
            write(&avail, &format!("{d}.conf"), ZAOBOT_CONF);
        }
        let idx = scan(&root).await;
        let domains: Vec<&str> = idx.sites.iter().map(|s| s.domain.as_str()).collect();
        assert_eq!(domains, vec!["a.com", "b.com", "c.com"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn scan_reports_size_and_mtime() {
        let (root, avail, _) = layout("meta");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        let idx = scan(&root).await;
        let s = &idx.sites[0];
        assert_eq!(s.bytes, ZAOBOT_CONF.len() as u64);
        assert!(s.modified_at > 0, "刚写的文件应该有 mtime");
        assert!(
            Path::new(&s.config_path).is_absolute(),
            "config_path 必须是绝对路径"
        );
        assert!(s.config_path.ends_with("a.com.conf"));
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------- one ----------

    #[tokio::test]
    async fn one_rejects_path_traversal() {
        let (root, _avail, _) = layout("traversal");
        // 目录外放一个「能读到的秘密」，确认它没被读走。
        write(&root, "secret.conf", ZAOBOT_CONF);
        for bad in ["../secret", "..%2Fsecret", "a/b", "..", "", "a\\b"] {
            assert!(one(&root, bad).await.is_none(), "{bad:?} 必须被拒");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn one_returns_none_for_missing_domain() {
        let (root, _avail, _) = layout("missingone");
        assert!(one(&root, "nope.com").await.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn one_matches_scan_result() {
        let (root, avail, _) = layout("one");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        let site = one(&root, "a.com").await.expect("应能取到站点");
        let idx = scan(&root).await;
        assert_eq!(site.domain, idx.sites[0].domain);
        assert_eq!(site.config_path, idx.sites[0].config_path);
        assert_eq!(site.server_names, idx.sites[0].server_names);
        assert_eq!(site.enabled, idx.sites[0].enabled);
        assert_eq!(site.enabled_is_symlink, idx.sites[0].enabled_is_symlink);
        assert_eq!(site.config_is_symlink, idx.sites[0].config_is_symlink);
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------- 序列化契约 ----------

    #[tokio::test]
    async fn site_serializes_with_contract_field_names() {
        // 前端按名字取值，字段名和顺序都是契约的一部分。
        let (root, avail, _) = layout("json");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        let site = one(&root, "a.com").await.unwrap();
        let json = serde_json::to_string(&site).unwrap();
        for key in [
            "\"domain\"",
            "\"server_names\"",
            "\"root\"",
            "\"listen\"",
            "\"enabled\"",
            "\"enabled_is_symlink\"",
            "\"config_path\"",
            "\"config_is_symlink\"",
            "\"bytes\"",
            "\"modified_at\"",
            "\"access_log\"",
            "\"error_log\"",
            "\"created_by_zaobot\"",
        ] {
            assert!(json.contains(key), "缺少字段 {key}：{json}");
        }
        let domain_at = json.find("\"domain\"").unwrap();
        let names_at = json.find("\"server_names\"").unwrap();
        let enabled_at = json.find("\"enabled\"").unwrap();
        let symlink_at = json.find("\"enabled_is_symlink\"").unwrap();
        let zaobot_at = json.find("\"created_by_zaobot\"").unwrap();
        assert!(
            domain_at < names_at
                && names_at < enabled_at
                && enabled_at < symlink_at
                && symlink_at < zaobot_at,
            "字段顺序与契约不一致"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------- zaobot-meta 读回与手写配置推断 ----------

    #[tokio::test]
    async fn site_reads_php_fields_from_zaobot_meta() {
        let (root, avail, _) = layout("meta-php");
        write(
            &avail,
            "blog.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"php","domain":"blog.example.com","remark":"博客","root":"/var/www/blog","php":{"version":"8.3"}}"#,
                "server {\n    listen 80;\n    server_name blog.example.com;\n    root /var/www/blog;\n}\n",
            ),
        );
        let site = one(&root, "blog.example.com").await.unwrap();
        assert_eq!(site.kind, "php");
        assert_eq!(site.remark.as_deref(), Some("博客"));
        assert_eq!(site.php_version.as_deref(), Some("8.3"));
        assert_eq!(site.origin, Origin::ZaoBot);
        assert!(site.container.is_none());
        assert_eq!(site.root.as_deref(), Some("/var/www/blog"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn site_reads_redirect_and_spa_from_zaobot_meta() {
        let (root, avail, _) = layout("meta-redirect");
        write(
            &avail,
            "old.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"static","domain":"old.example.com","redirect":{"target":"https://new.example.com/","status":302},"spa":true}"#,
                "server {\n    listen 80;\n    server_name old.example.com;\n    location / { return 302 https://new.example.com/; }\n}\n",
            ),
        );
        let site = one(&root, "old.example.com").await.unwrap();
        assert_eq!(site.kind, "static");
        assert_eq!(
            site.redirect_target.as_deref(),
            Some("https://new.example.com/")
        );
        assert_eq!(site.redirect_status, Some(302));
        assert!(site.spa);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn site_reads_proxy_container_and_docker_origin() {
        let (root, avail, _) = layout("meta-proxy");
        write(
            &avail,
            "app.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"proxy","domain":"app.example.com","proxy":{"upstream":"127.0.0.1:3000"},"origin":"docker","container":{"name":"web-1","port":3000}}"#,
                "server {\n    listen 80;\n    server_name app.example.com;\n}\n",
            ),
        );
        let site = one(&root, "app.example.com").await.unwrap();
        assert_eq!(site.kind, "proxy");
        assert_eq!(site.proxy_upstream.as_deref(), Some("127.0.0.1:3000"));
        assert_eq!(site.origin, Origin::Docker);
        let c = site.container.expect("应读回容器关联");
        assert_eq!(c.name, "web-1");
        assert_eq!(c.port, 3000);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn site_reads_send_host_and_socket_from_zaobot_meta() {
        let (root, avail, _) = layout("meta-extra");
        write(
            &avail,
            "app.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"proxy","domain":"app.example.com","proxy":{"upstream":"127.0.0.1:3000","send_host":"app.internal"}}"#,
                "server {\n    server_name app.example.com;\n}\n",
            ),
        );
        write(
            &avail,
            "php.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"php","domain":"php.example.com","root":"/var/www/php","php":{"version":"8.3","socket":"/run/php/custom.sock"}}"#,
                "server {\n    server_name php.example.com;\n}\n",
            ),
        );
        let app = one(&root, "app.example.com").await.unwrap();
        assert_eq!(app.proxy_send_host.as_deref(), Some("app.internal"));
        assert!(app.php_socket.is_none(), "反代站没有 php_socket");
        let php = one(&root, "php.example.com").await.unwrap();
        assert_eq!(php.php_socket.as_deref(), Some("/run/php/custom.sock"));
        assert!(php.proxy_send_host.is_none(), "PHP 站没有 Host 头");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn site_derives_php_socket_from_version_and_default_send_host() {
        let (root, avail, _) = layout("meta-derived");
        write(
            &avail,
            "php.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"php","domain":"php.example.com","root":"/var/www/php","php":{"version":"8.2"}}"#,
                "server {\n    server_name php.example.com;\n}\n",
            ),
        );
        write(
            &avail,
            "app.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"proxy","domain":"app.example.com","proxy":{"upstream":"127.0.0.1:3000"}}"#,
                "server {\n    server_name app.example.com;\n    location / { proxy_pass http://127.0.0.1:3000; proxy_set_header Host $host; }\n}\n",
            ),
        );
        let php = one(&root, "php.example.com").await.unwrap();
        // 展示值取本机探测到的真实池（探测不到才回退版本默认路径），
        // 不能钉死在某一个路径上——宿主可能有通用池，也可能没有。
        let socket = php
            .php_socket
            .as_deref()
            .expect("只给 version 时应有 socket 展示值");
        let candidates = crate::php::socket_candidates(Some("8.2"));
        assert!(
            candidates.iter().any(|candidate| candidate == socket),
            "socket {socket} 不在 8.2 候选清单里：{candidates:?}"
        );
        let app = one(&root, "app.example.com").await.unwrap();
        assert_eq!(
            app.proxy_send_host.as_deref(),
            Some("$host"),
            "meta 未写 send_host 时，生成器与配置里的实际值都是 $host"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn handwritten_config_exposes_send_host_and_socket() {
        let (root, avail, _) = layout("hand-extra");
        write(
            &avail,
            "hand.example.com.conf",
            "server {\n\
             \x20   server_name hand.example.com;\n\
             \x20   location / {\n\
             \x20       proxy_pass http://127.0.0.1:3000;\n\
             \x20       proxy_set_header Host backend.internal;\n\
             \x20   }\n\
             }\n",
        );
        write(
            &avail,
            "php.example.com.conf",
            "server {\n\
             \x20   server_name php.example.com;\n\
             \x20   location ~ \\.php$ {\n\
             \x20       fastcgi_pass unix:/run/php/php8.2-fpm.sock;\n\
             \x20   }\n\
             }\n",
        );
        let hand = one(&root, "hand.example.com").await.unwrap();
        assert_eq!(hand.proxy_send_host.as_deref(), Some("backend.internal"));
        assert_eq!(hand.php_socket, None);
        let php = one(&root, "php.example.com").await.unwrap();
        assert_eq!(
            php.php_socket.as_deref(),
            Some("/run/php/php8.2-fpm.sock"),
            "配置里的 unix: 前缀不暴露给表单"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_conf_records_proxy_set_header_host() {
        let p = parse_conf(
            "server {\n\
             \x20   location / {\n\
             \x20       proxy_set_header X-Real-IP $remote_addr;\n\
             \x20       proxy_set_header Host app.internal;\n\
             \x20       proxy_set_header Host second.internal;\n\
             \x20   }\n\
             }\n",
        );
        assert_eq!(p.proxy_send_host.as_deref(), Some("app.internal"));
    }

    #[tokio::test]
    async fn handwritten_proxy_is_inferred() {
        let (root, avail, _) = layout("hand-proxy");
        write(
            &avail,
            "hand.example.com.conf",
            "server {\n\
             \x20   listen 18080;\n\
             \x20   server_name hand.example.com;\n\
             \x20   location / {\n\
             \x20       proxy_pass http://127.0.0.1:3000;\n\
             \x20   }\n\
             }\n",
        );
        let site = one(&root, "hand.example.com").await.unwrap();
        assert_eq!(site.kind, "proxy", "有 proxy_pass 就是反代");
        assert_eq!(site.origin, Origin::Import);
        assert_eq!(
            site.proxy_upstream.as_deref(),
            Some("http://127.0.0.1:3000")
        );
        assert!(!site.created_by_zaobot);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn handwritten_php_is_inferred_with_version_from_socket() {
        let (root, avail, _) = layout("hand-php");
        write(
            &avail,
            "php.example.com.conf",
            "server {\n\
             \x20   server_name php.example.com;\n\
             \x20   location ~ \\.php$ {\n\
             \x20       fastcgi_pass unix:/run/php/php8.2-fpm.sock;\n\
             \x20   }\n\
             }\n",
        );
        let site = one(&root, "php.example.com").await.unwrap();
        assert_eq!(site.kind, "php", "有 fastcgi_pass 就是 PHP");
        assert_eq!(site.php_version.as_deref(), Some("8.2"));
        assert!(site.proxy_upstream.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn handwritten_static_is_the_default() {
        let (root, avail, _) = layout("hand-static");
        write(&avail, "a.com.conf", ZAOBOT_CONF);
        let site = one(&root, "a.com").await.unwrap();
        assert_eq!(site.kind, "static");
        assert_eq!(site.origin, Origin::Import);
        assert!(site.php_version.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn broken_meta_falls_back_to_inference_but_keeps_the_site_visible() {
        let (root, avail, _) = layout("bad-meta");
        write(
            &avail,
            "bad.example.com.conf",
            "# zaobot-meta: {not json\nserver {\n    server_name bad.example.com;\n    location / { proxy_pass http://127.0.0.1:1; }\n}\n",
        );
        let site = one(&root, "bad.example.com")
            .await
            .expect("坏 meta 不能让站点消失");
        assert_eq!(site.kind, "proxy");
        assert_eq!(site.origin, Origin::Import);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn site_serializes_new_fields_after_the_old_contract() {
        let (root, avail, _) = layout("json-new");
        write(
            &avail,
            "p.example.com.conf",
            &meta_conf(
                r#"{"v":1,"kind":"proxy","domain":"p.example.com","remark":"反代","proxy":{"upstream":"127.0.0.1:8080"},"origin":"docker","container":{"name":"c1","port":8080}}"#,
                "server {\n    server_name p.example.com;\n}\n",
            ),
        );
        let site = one(&root, "p.example.com").await.unwrap();
        let json = serde_json::to_string(&site).unwrap();
        for key in [
            "\"kind\":\"proxy\"",
            "\"remark\":\"反代\"",
            "\"proxy_upstream\":\"127.0.0.1:8080\"",
            "\"origin\":\"docker\"",
            "\"container\":{\"name\":\"c1\",\"port\":8080}",
            "\"enabled_is_symlink\":false",
        ] {
            assert!(json.contains(key), "缺少 {key}：{json}");
        }
        // 旧字段一个都不能少
        for key in ["\"domain\"", "\"server_names\"", "\"created_by_zaobot\""] {
            assert!(json.contains(key), "旧字段 {key} 丢了：{json}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------- parse_conf 的上游记录 ----------

    #[test]
    fn parse_conf_records_proxy_pass_inside_location() {
        let p = parse_conf(
            "server {\n\
             \x20   server_name a.com;\n\
             \x20   location / { proxy_pass http://127.0.0.1:3000; }\n\
             }\n",
        );
        assert_eq!(p.proxy_pass.as_deref(), Some("http://127.0.0.1:3000"));
        assert!(p.fastcgi_pass.is_none());
    }

    #[test]
    fn parse_conf_records_fastcgi_pass() {
        let p = parse_conf(
            "server {\n\
             \x20   location ~ \\.php$ { fastcgi_pass unix:/run/php/php8.3-fpm.sock; }\n\
             }\n",
        );
        assert_eq!(
            p.fastcgi_pass.as_deref(),
            Some("unix:/run/php/php8.3-fpm.sock")
        );
        assert!(p.proxy_pass.is_none());
    }

    #[test]
    fn parse_conf_ignores_upstreams_outside_the_first_server() {
        let p = parse_conf(
            "http {\n\
             \x20   proxy_pass http://outside:1;\n\
             \x20   server { server_name a.com; }\n\
             }\n",
        );
        assert!(p.proxy_pass.is_none(), "http 层的 proxy_pass 不属于站点");
    }

    #[test]
    fn version_from_socket_handles_unix_prefix_and_plain_names() {
        assert_eq!(
            version_from_socket("unix:/run/php/php8.3-fpm.sock").as_deref(),
            Some("8.3")
        );
        assert_eq!(
            version_from_socket("php8.2-fpm.sock").as_deref(),
            Some("8.2")
        );
        assert_eq!(version_from_socket("127.0.0.1:9000"), None);
    }
}
