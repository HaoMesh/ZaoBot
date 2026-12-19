//! nginx 与 apache2。这两个是「已有环境」矛盾最集中的地方：
//! 一台跑了三年的机器，`/etc/nginx/sites-enabled` 里躺着七八个别人的站点。

use crate::probe::{self, find_binary, list_dir, read_text, text, unit_info};
use crate::{Adopted, Component, Item, Managed};
use std::path::Path;
use std::sync::Arc;
use zaobot_tools::CommandRunner;

/// 从配置文本里抽出所有 `include` 的路径。
///
/// 手写而不是正则：配置行格式简单（`include <path>;`，`#` 之后是注释），
/// 为这点事引一个正则引擎不划算。
fn includes(conf: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in conf.lines() {
        let code = line.split('#').next().unwrap_or("").trim();
        let Some(rest) = code.strip_prefix("include ") else {
            continue;
        };
        let p = rest.trim().trim_end_matches(';').trim();
        if !p.is_empty() {
            out.push(p.to_string());
        }
    }
    out
}

/// 从 include 里抽目录级的路径。
///
/// 只认 `<dir>/*` 与 `<dir>/*.conf` 两种形状——`include mime.types;` 这种
/// 文件级 include 不是站点目录。
fn site_dirs(includes: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for inc in includes {
        let Some(dir) = inc
            .strip_suffix("*.conf")
            .or_else(|| inc.strip_suffix('*'))
            .or_else(|| inc.strip_suffix("/*"))
        else {
            continue;
        };
        let dir = dir.trim_end_matches('/').trim();
        if dir.is_empty() || dir.ends_with(".conf") || dir.ends_with(".types") {
            continue;
        }
        if !out.iter().any(|x| x == dir) {
            out.push(dir.to_string());
        }
    }
    out
}

/// 挑一个最像「站点清单」的目录。
///
/// 优先级是 `sites-enabled` > `vhost` > 其他。这不是审美偏好：
/// - Debian/Ubuntu 用 sites-enabled
/// - 宝塔把站点放 `/www/server/zaobot/vhost/nginx`
/// - RHEL 系可能直接丢 conf.d
///
/// 同为 `vhost` 时取**最浅**的那个：宝塔的主配置同时 include 了
/// `vhost/nginx/*.conf` 和 `vhost/nginx/tcp/*.conf`（stream 的转发配置），
/// 而 `tcp/` 往往写在前面。按出现顺序取会得到 `vhost/nginx/tcp`——
/// 那是个子集合，导入功能照着它列站点会漏掉几乎所有站。
///
/// 三个都不硬编码路径，全部来自主配置里真实写了什么。
fn pick_site_dir(includes: &[String]) -> Option<String> {
    let dirs = site_dirs(includes);
    if let Some(d) = dirs.iter().find(|d| d.contains("sites-enabled")) {
        return Some(d.clone());
    }
    let mut vhost: Vec<&String> = dirs.iter().filter(|d| d.contains("vhost")).collect();
    vhost.sort_by_key(|d| path_depth(d));
    if let Some(d) = vhost.first() {
        return Some((*d).clone());
    }
    dirs.into_iter().next()
}

/// 路径有几段。`/www/server/zaobot/vhost/nginx` = 5，`.../nginx/tcp` = 6。
fn path_depth(p: &str) -> usize {
    p.split('/').filter(|s| !s.is_empty()).count()
}

/// systemd ExecStart 里的路径与探测二进制是否同一个文件。
/// 符号链接按文件系统结果比较；假路径按字符串比较。
fn same_binary_path(left: &str, right: &str) -> bool {
    left == right
        || matches!(
            (
                std::fs::canonicalize(left).ok(),
                std::fs::canonicalize(right).ok()
            ),
            (Some(a), Some(b)) if a == b
        )
}

/// 挑一个最像「站点清单」的目录，取不到再退 Debian 惯例的 `sites-available`。
///
/// 顺序不能反：`enabled` 来自 include，是 nginx 真的在读的目录；`available`
/// 是 `{conf_root}/sites-available` 硬拼出来的。宝塔上 `conf_root` 是
/// `/www/server/nginx/conf`，那个 `sites-available` **不存在**，而真实站点
/// 全在 include 指向的 `/www/server/zaobot/vhost/nginx`。
///
/// `available` 只在真的是个目录时才用它——否则返回一个不存在的路径，
/// 调用方会以为「有个目录只是空的」。
fn resolve_site_dir(enabled: Option<String>, available: &str) -> Option<String> {
    enabled.or_else(|| Path::new(available).is_dir().then(|| available.to_string()))
}

/// ZaoBot 纳管 nginx 后自动化的能力边界。
///
/// 写能力只覆盖 ZaoBot 自己的站点目录；宿主文件走文件页的手动编辑通道
/// （保存前再认证、自动备份），所以 cannot 里不再说「不能改 nginx.conf」。
fn zaobot_capabilities() -> (Vec<String>, Vec<String>) {
    (
        vec![
            "新建站点（写自己的目录，不动宿主配置）".into(),
            "启用/停用站点（建/删自己的软链）".into(),
            "nginx -t 校验后重载".into(),
            "主配置与宿主站点可在文件页原地编辑（保存自动备份，需再认证）".into(),
            "宿主站点可在「站点 → 宿主站点」原地启用/停用（只增删 sites-enabled 软链）".into(),
        ],
        vec![
            "不会自动重写 nginx.conf；改主配置请走文件页（有备份与再认证）".into(),
            "不会自动改写宿主站点内容；启停只动启用软链，失败自动回滚".into(),
        ],
    )
}

/// 宿主管理 nginx 时的能力边界：自动写入仍然没有，但文件页可以手动编辑。
fn host_capabilities() -> (Vec<String>, Vec<String>, Vec<String>) {
    (
        vec![
            "读配置与站点清单（只读）".into(),
            "读 access / error 日志".into(),
            "跑 nginx -t 看语法是否正常（只读）".into(),
            "在文件页原地编辑 nginx.conf 与宿主站点配置（自动备份，需再认证）".into(),
            "在「站点 → 宿主站点」原地启用/停用（只增删 sites-enabled 软链，nginx -t 失败自动回滚）".into(),
        ],
        vec![
            "不会自动新建或改写宿主站点配置".into(),
            "不会删除宿主站点文件或 sites-enabled 里的普通文件".into(),
            "扁平目录（宝塔 vhost 一类）没有启用入口，不提供启停".into(),
        ],
        vec![
            "这台机器上的 nginx 是宿主自己装的。面板默认不接管——纳管需要你点一下，\
             届时只新增一个 include 文件，不改 nginx.conf。"
                .into(),
            "纳管只影响 ZaoBot 自己的站点目录；宿主文件仍可在文件页手动编辑，\
             卸载 ZaoBot 不会删除宿主配置。"
                .into(),
        ],
    )
}

async fn version_of(runner: &Arc<dyn CommandRunner>, bin: &str) -> Option<String> {
    // nginx 把版本打到 stderr，apache 打到 stdout，统一拼起来找 "nginx/1.24"
    let raw = text(runner, bin, &["-v"]).await;
    let line = probe::first_line(&raw);
    if line.is_empty() {
        return None;
    }
    Some(
        line.split_once(": ")
            .map(|(_, v)| v.to_string())
            .unwrap_or(line),
    )
}

pub async fn probe_nginx(runner: Arc<dyn CommandRunner>, adopted: Arc<Adopted>) -> Component {
    let is_adopted = adopted.has("nginx");
    let mut c = Component::absent("nginx", "Nginx");
    let Some(bin) = find_binary("nginx") else {
        c.summary = "未安装 nginx".into();
        c.can = vec!["安装后可以建站、改配置、签发证书".into()];
        c.notes = vec!["面板不会替你装 nginx。装好之后重新扫描即可纳管。".into()];
        return c;
    };

    c.present = true;
    // 用绝对路径而不是裸命令名：systemd 服务的 PATH 与登录 shell 不同，
    // 「我这儿能跑」不等于「面板里能跑」。
    let bin_str = bin.to_string_lossy().to_string();
    c.binary = Some(bin_str.clone());
    c.version = version_of(&runner, &bin_str).await;

    // 配置路径必须问二进制自己。硬编码 /etc/nginx 会在自编译或
    // 自定义 prefix 的机器上给出错误结论，而错误结论会变成「写错地方」。
    let verbose = text(&runner, &bin_str, &["-V"]).await;

    // 主配置路径三级推导，每一级都以「文件真的存在」为准：
    //   1. `--conf-path`（编译时显式指定，最可靠）
    //   2. `{prefix}/conf/nginx.conf`（未指定时的编译默认值）
    //   3. `/etc/nginx/nginx.conf`（发行版打包惯例）
    //
    // 为什么不能直接猜 /etc/nginx：宝塔把 nginx 装在 /www/server/nginx，
    // 猜错会让面板去写一个真实的 nginx 根本不读的目录。
    let prefix =
        probe::take_flag(&verbose, "--prefix").unwrap_or_else(|| "/usr/share/nginx".into());
    let conf_path = probe::take_flag(&verbose, "--conf-path").unwrap_or_else(|| {
        let from_prefix = format!("{prefix}/conf/nginx.conf");
        if Path::new(&from_prefix).is_file() {
            from_prefix
        } else {
            "/etc/nginx/nginx.conf".to_string()
        }
    });
    let conf_root = Path::new(&conf_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "/etc/nginx".into());
    c.config_root = Some(conf_root.clone());
    c.main_config = Some(conf_path.clone());

    let unit = unit_info(&runner, "nginx").await;
    if unit.exists {
        c.running = Some(unit.active);
        match probe::unit_exec_start(&runner, "nginx").await {
            Some(exec) => {
                let exec_binary = probe::exec_start_binary(&exec);
                let exec_config = probe::exec_start_config(&exec);
                if exec_binary
                    .as_deref()
                    .is_some_and(|binary| same_binary_path(binary, &bin_str))
                {
                    // 只有 ExecStart 与探测二进制一致时才绑定这个单元。
                    c.service_unit = Some("nginx".into());
                    c.service_binary = exec_binary;
                    c.service_main_config = exec_config;
                } else {
                    c.notes.push(format!(
                        "systemd nginx 单元的 ExecStart（{}）与探测二进制（{}）不一致：\
                         面板不会自动重载该单元，避免校验 A、重载 B。",
                        exec_binary.as_deref().unwrap_or("未解析到路径"),
                        bin_str
                    ));
                }
            }
            None => c
                .notes
                .push("无法读取 systemd nginx 单元的 ExecStart：面板不会自动重载该单元。".into()),
        }
    }

    let conf_text = read_text(&conf_path).unwrap_or_default();
    let inc = includes(&conf_text);
    let enabled_dir = pick_site_dir(&inc).or_else(|| {
        let p = format!("{conf_root}/sites-enabled");
        Path::new(&p).is_dir().then_some(p)
    });
    let available_dir = format!("{conf_root}/sites-available");

    // 导入功能靠这个目录列「宿主上有哪些站可以导入」。
    // 用 include 推导出来的那个，不用硬拼的 sites-available（见 resolve_site_dir）。
    c.site_dir = resolve_site_dir(enabled_dir.clone(), &available_dir);
    if let Some(d) = &c.site_dir {
        c.notes.push(if d == &available_dir {
            format!("站点清单目录：{d}（include 里没写站点目录，按 Debian 惯例取 {conf_root}）")
        } else {
            format!("站点清单目录：{d}（来自 include，不是 {available_dir}）")
        });
    }

    let enabled = match &enabled_dir {
        Some(d) => list_dir(d),
        None => Vec::new(),
    };
    let available = list_dir(&available_dir);

    for name in &available {
        let on = enabled.iter().any(|e| e == name);
        c.items.push(Item::new(
            name.trim_end_matches(".conf"),
            available_dir.clone(),
            if on { "enabled" } else { "disabled" },
        ));
    }
    // enabled 里有、available 里没有的（配置可能直接放在 enabled 里）
    for name in &enabled {
        if !available.contains(name) {
            c.items.push(Item::new(
                name.trim_end_matches(".conf"),
                enabled_dir.clone().unwrap_or_default(),
                "enabled",
            ));
        }
    }

    // ---- 归属 ----
    //
    // 数据库说纳管只是「意图」，磁盘上是事实。两者必须对上：
    // 记录在但 include 文件没了 → 降级为宿主，宁可少管不可错管。
    let include_file = format!("{conf_root}/conf.d/00-zaobot.conf");
    let disk_says_adopted = includes(&conf_text).iter().any(|i| i.contains("zaobot"))
        || Path::new(&include_file).is_file();

    if is_adopted && disk_says_adopted {
        c.managed = Managed::ZaoBot;
        c.summary = format!("ZaoBot 纳管，{} 个站点", c.items.len());
        // 白名单 = 数据库登记的路径 + 那个 include 入口文件
        c.zaobot_paths = adopted.paths("nginx");
        c.zaobot_paths.push(include_file.clone());
        let (can, cannot) = zaobot_capabilities();
        c.can = can;
        c.cannot = cannot;
    } else {
        c.managed = Managed::Host;
        c.summary = if is_adopted {
            "纳管记录存在，但配置里找不到 ZaoBot 的 include——按宿主管理".into()
        } else {
            format!(
                "宿主管理，{} 个已启用站点",
                c.items.iter().filter(|i| i.status == "enabled").count()
            )
        };
        let (can, cannot, boundary_notes) = host_capabilities();
        c.can = can;
        c.cannot = cannot;
        c.notes.extend(boundary_notes);
    }

    // 只有真存在的目录才占路。不存在的东西不该凭空挡住用户写 /etc/nginx。
    if Path::new(&conf_root).is_dir() {
        c.config_paths = vec![conf_root];
    }
    if !c.zaobot_paths.is_empty() {
        let dirs: Vec<&str> = c
            .zaobot_paths
            .iter()
            .map(String::as_str)
            .filter(|p| !p.ends_with(".conf"))
            .collect();
        c.notes.push(format!(
            "ZaoBot 的站点目录：{}（include 入口 {include_file}）",
            dirs.join(", ")
        ));
    }

    c
}

pub async fn probe_apache(runner: Arc<dyn CommandRunner>, _adopted: Arc<Adopted>) -> Component {
    let mut c = Component::absent("apache2", "Apache");
    let Some(bin) = find_binary("apache2").or_else(|| find_binary("httpd")) else {
        c.summary = "未安装 Apache".into();
        return c;
    };
    let bin_str = bin.to_string_lossy().to_string();
    // -V 里的 SERVER_CONFIG_FILE 是相对 HTTPD_ROOT 的，需要拆两段信息
    let unit_name = bin
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "apache2".into());

    c.present = true;
    c.binary = Some(bin_str.clone());
    c.version = version_of(&runner, &bin_str).await;

    let verbose = text(&runner, &bin_str, &["-V"]).await;
    let root = probe::take_flag(&verbose, "-DHTTPD_ROOT")
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_else(|| "/etc/apache2".into());
    let conf_file = probe::take_flag(&verbose, "-DSERVER_CONFIG_FILE")
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_else(|| "apache2.conf".into());
    let conf_path = if conf_file.starts_with('/') {
        conf_file
    } else {
        format!("{root}/{conf_file}")
    };
    c.config_root = Some(root.clone());
    c.main_config = Some(conf_path.clone());

    let unit = unit_info(&runner, &unit_name).await;
    if unit.exists {
        c.running = Some(unit.active);
    }

    let enabled = list_dir(format!("{root}/sites-enabled"));
    let available = list_dir(format!("{root}/sites-available"));
    for name in &available {
        let on = enabled.iter().any(|e| e == name);
        c.items.push(Item::new(
            name.trim_end_matches(".conf"),
            format!("{root}/sites-available"),
            if on { "enabled" } else { "disabled" },
        ));
    }

    c.managed = Managed::Host;
    c.summary = format!("宿主管理，{} 个已启用站点", enabled.len());
    c.can = vec!["读配置与站点清单（只读）".into(), "读日志".into()];
    c.cannot = vec![
        "新建或修改站点配置".into(),
        "a2ensite / a2dissite".into(),
        "重载 apache".into(),
    ];
    c.notes.push(
        "Apache 不在面板的写能力范围内。它的配置模型（模块、.htaccess、目录级 AllowOverride）\
         与 nginx 差异太大，硬套一个抽象只会两头都不对。"
            .into(),
    );
    c.config_paths = vec![root];
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_include_lines() {
        let conf = r#"
user www-data;
http {
    include /etc/nginx/mime.types;
    include /etc/nginx/conf.d/*.conf;
    include /etc/nginx/sites-enabled/*;   # 站点
    # include /etc/nginx/disabled.conf;
}
"#;
        let v = includes(conf);
        assert_eq!(v.len(), 3, "{v:?}");
        assert!(v.contains(&"/etc/nginx/sites-enabled/*".to_string()));
        assert!(
            !v.iter().any(|x| x.contains("disabled")),
            "注释行不该被当成 include"
        );
    }

    #[test]
    fn derives_site_dir_from_include() {
        let debian = vec![
            "/etc/nginx/mime.types".to_string(),
            "/etc/nginx/conf.d/*.conf".to_string(),
            "/etc/nginx/sites-enabled/*".to_string(),
        ];
        // sites-enabled 优先于 conf.d
        assert_eq!(
            pick_site_dir(&debian).as_deref(),
            Some("/etc/nginx/sites-enabled")
        );

        // 宝塔布局
        let baota = vec![
            "mime.types".to_string(),
            "/www/server/zaobot/vhost/nginx/*.conf".to_string(),
        ];
        assert_eq!(
            pick_site_dir(&baota).as_deref(),
            Some("/www/server/zaobot/vhost/nginx")
        );

        // 只有 conf.d（RHEL 系）
        let rhel = vec!["/etc/nginx/conf.d/*.conf".to_string()];
        assert_eq!(pick_site_dir(&rhel).as_deref(), Some("/etc/nginx/conf.d"));

        // 宝塔主配置先 include tcp/ 再 include 站点目录：要取浅的那个，
        // 否则导入列表会指向 stream 的转发配置目录（几乎是空的）。
        let baota_with_tcp = vec![
            "/www/server/zaobot/vhost/nginx/tcp/*.conf".to_string(),
            "/www/server/zaobot/vhost/nginx/*.conf".to_string(),
        ];
        assert_eq!(
            pick_site_dir(&baota_with_tcp).as_deref(),
            Some("/www/server/zaobot/vhost/nginx"),
            "vhost 里取最浅的目录才是站点清单"
        );

        assert_eq!(pick_site_dir(&[]), None);
        // 文件级 include 不算目录
        assert!(site_dirs(&["mime.types".into(), "proxy.conf".into()]).is_empty());
    }

    /// 宝塔上 `sites-available` 不存在，绝不能因此丢掉 include 给的目录——
    /// 丢了就意味着导入功能列不出任何站。
    #[test]
    fn site_dir_prefers_include_over_hardcoded_available() {
        let baota = "/www/server/zaobot/vhost/nginx".to_string();
        let missing = "/www/server/nginx/conf/sites-available";
        assert_eq!(
            resolve_site_dir(Some(baota.clone()), missing).as_deref(),
            Some(baota.as_str())
        );

        // 没有 include 依据、sites-available 也不存在 → 宁可不给，也不给一个假路径
        let nowhere = "/nonexistent-zaobot-test/nginx/sites-available";
        assert_eq!(resolve_site_dir(None, nowhere), None);
    }

    /// 没有 include 依据时才退 sites-available，而且必须真的存在。
    #[test]
    fn site_dir_falls_back_to_existing_available_dir() {
        let root = std::env::temp_dir().join(format!("zaobot-discover-{}", std::process::id()));
        let avail = root.join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        let avail_str = avail.display().to_string();

        assert_eq!(
            resolve_site_dir(None, &avail_str).as_deref(),
            Some(avail_str.as_str())
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 纳管后的自动写能力仍只覆盖 ZaoBot 站点目录；宿主主配置的口子是文件页，
    /// 不能再对外宣称「不能修改 nginx.conf 本体」。
    #[test]
    fn zaobot_capabilities_keep_own_writes_and_point_to_file_editor() {
        let (can, cannot) = zaobot_capabilities();
        assert!(can.iter().any(|s| s.contains("新建站点")), "{can:?}");
        assert!(can.iter().any(|s| s.contains("启用/停用站点")), "{can:?}");
        assert!(
            can.iter().any(|s| s.contains("文件页原地编辑")
                && s.contains("自动备份")
                && s.contains("再认证")),
            "{can:?}"
        );
        assert!(
            !cannot
                .iter()
                .any(|s| s.contains("修改 /etc/nginx/nginx.conf 本体")),
            "能力文案不该再说主配置完全不能改：{cannot:?}"
        );
        assert!(
            cannot
                .iter()
                .any(|s| s.contains("不会自动重写 nginx.conf") && s.contains("文件页")),
            "{cannot:?}"
        );
    }

    /// 宿主管理分支：不自动改写配置，但可以在文件页编辑、在站点页原地启停；
    /// 纳管与卸载都不会动宿主配置。
    #[test]
    fn host_capabilities_keep_real_boundaries_and_offer_in_place_actions() {
        let (can, cannot, notes) = host_capabilities();
        assert!(
            can.iter()
                .any(|s| s.contains("文件页原地编辑 nginx.conf") && s.contains("再认证")),
            "{can:?}"
        );
        assert!(
            can.iter().any(|s| s.contains("宿主站点")
                && s.contains("原地启用/停用")
                && s.contains("回滚")),
            "{can:?}"
        );
        assert!(
            cannot
                .iter()
                .any(|s| s.contains("不会自动新建或改写宿主站点配置")),
            "{cannot:?}"
        );
        assert!(
            cannot
                .iter()
                .any(|s| s.contains("不会删除宿主站点文件") && s.contains("普通文件")),
            "{cannot:?}"
        );
        assert!(
            notes
                .iter()
                .any(|s| s.contains("纳管只影响 ZaoBot 自己的站点目录")
                    && s.contains("卸载 ZaoBot 不会删除宿主配置")),
            "{notes:?}"
        );
    }
}
