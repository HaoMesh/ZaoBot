//! 证书。certbot 的 renewal 目录是唯一可靠的事实来源——
//! 不要去解析 `certbot certificates` 的输出，那个格式会随版本变。

use crate::Component;
use crate::probe::{find_binary, list_dir, read_text, text, unit_info};
use crate::{Item, Managed};
use std::path::Path;
use std::sync::Arc;
use zaobot_tools::CommandRunner;

const LIVE: &str = "/etc/letsencrypt/live";
const RENEWAL: &str = "/etc/letsencrypt/renewal";

pub async fn probe(runner: Arc<dyn CommandRunner>) -> Component {
    let mut c = Component::absent("certbot", "证书（Let's Encrypt）");

    let bin = find_binary("certbot");
    let has_live = Path::new(LIVE).is_dir();

    if bin.is_none() && !has_live {
        c.summary = "未安装 certbot".into();
        c.can = vec!["装好 certbot 后可以在这里签发与续签".into()];
        c.notes
            .push("面板不替你装 certbot，也不管理 DNS 挑战。签发要求域名已经指到这台机器。".into());
        return c;
    }

    c.present = true;
    if let Some(b) = &bin {
        c.binary = Some(b.to_string_lossy().to_string());
        let raw = text(&runner, &b.to_string_lossy(), &["--version"]).await;
        c.version = raw
            .lines()
            .find(|l| l.contains("certbot"))
            .map(|l| l.trim().to_string())
            .or_else(|| Some(raw.trim().to_string()).filter(|s| !s.is_empty()));
    }

    // 已签发的证书：live 下一级目录名就是主域名
    let mut live_domains: Vec<String> = list_dir(LIVE)
        .into_iter()
        .filter(|n| Path::new(&format!("{LIVE}/{n}/fullchain.pem")).is_file())
        .collect();
    live_domains.sort();

    for domain in &live_domains {
        let cert = format!("{LIVE}/{domain}/cert.pem");
        let expiry = openssl_enddate(&runner, &cert).await;
        let renewal_conf = format!("{RENEWAL}/{domain}.conf");
        let auto = read_text(&renewal_conf)
            .map(|t| t.contains("authenticator"))
            .unwrap_or(false);

        c.items.push(Item::new(
            domain,
            format!(
                "{}{}",
                expiry.as_deref().unwrap_or("到期时间未知"),
                if auto {
                    " · 有自动续签配置"
                } else {
                    " · 无续签配置"
                }
            ),
            if auto { "enabled" } else { "disabled" },
        ));
    }

    // certbot 自带 timer 是 Debian 包装的；有它说明续签是自动的
    let timer = unit_info(&runner, "certbot.timer").await;
    let has_timer = timer.exists && timer.active;

    c.managed = Managed::Host;
    c.summary = match live_domains.len() {
        0 => "已装 certbot，尚未签发证书".to_string(),
        n => format!(
            "{n} 张证书{}",
            if has_timer {
                "，定时续签已启用"
            } else {
                ""
            }
        ),
    };

    // 证书目录是 certbot 的地盘；面板只在剧本里调 certbot 命令，不直接写这些文件
    c.config_paths = vec!["/etc/letsencrypt".into()];
    c.can = vec![
        "查看证书与到期时间（只读）".into(),
        "用剧本触发续签（certbot 自己写文件）".into(),
    ];
    c.cannot = vec![
        "直接改 /etc/letsencrypt 下的文件".into(),
        "改 DNS 或 webroot 配置".into(),
    ];
    if !has_timer && !live_domains.is_empty() {
        c.notes.push(
            "没有发现 certbot.timer，续签可能要靠 cron 或手工。证书过期前 30 天会体现在这里。"
                .into(),
        );
    }

    c
}

/// 读证书到期时间。没有 openssl 就返回 None——不重要到要为此引一个 x509 解析库。
async fn openssl_enddate(runner: &Arc<dyn CommandRunner>, cert: &str) -> Option<String> {
    // 没有 openssl 就返回 None——不值得为一个到期时间引 x509 解析库
    find_binary("openssl")?;
    let out = crate::probe::run(
        runner,
        "openssl",
        &["x509", "-enddate", "-noout", "-in", cert],
    )
    .await?;
    if !out.success() {
        return None;
    }
    // "notAfter=Jun  1 12:00:00 2027 GMT"
    let v = out.stdout.trim().strip_prefix("notAfter=")?;
    let expired = crate::probe::run(runner, "date", &["-d", v, "+%Y-%m-%d"]).await;
    match expired {
        Some(o) if o.success() => Some(format!("到期 {}", o.stdout.trim())),
        _ => Some(format!("到期 {v}")),
    }
}
