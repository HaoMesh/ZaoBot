//! PHP / PHP-FPM。
//!
//! 面板不做 PHP 管理：fpm 池涉及用户、权限、chroot，一旦改错就是整个站点的
//! 500。这里只回答「装了哪些版本、在跑没在跑、池在哪」，让人心里有数。
//!
//! 兼容两套主流布局：
//! - Debian / Ubuntu：`/etc/php/<v>/fpm/pool.d`，systemd 单元 `php<v>-fpm`
//! - RHEL / Rocky / Alma / Fedora：`/etc/php-fpm.conf` + `/etc/php-fpm.d`，systemd 单元 `php-fpm`

use crate::probe::{find_binary, list_dir, list_dirs, text, unit_info};
use crate::{Adopted, Component, Item, Managed};
use std::path::Path;
use std::sync::Arc;
use zaobot_tools::CommandRunner;

pub async fn probe(runner: Arc<dyn CommandRunner>, _adopted: Arc<Adopted>) -> Vec<Component> {
    probe_with_root(runner, Path::new("/"), find_binary("php").as_deref()).await
}

async fn probe_with_root(
    runner: Arc<dyn CommandRunner>,
    root: &Path,
    cli: Option<&Path>,
) -> Vec<Component> {
    let mut c = Component::absent("php", "PHP");
    let deb_root = root.join("etc/php");
    let versions = list_dirs(&deb_root);
    let rhel_conf = root.join("etc/php-fpm.conf");
    let rhel_pool_dir = root.join("etc/php-fpm.d");
    let has_rhel_fpm = rhel_conf.exists() || rhel_pool_dir.is_dir();

    if cli.is_none() && versions.is_empty() && !has_rhel_fpm {
        c.summary = "未安装 PHP".into();
        return vec![c];
    }

    c.present = true;

    let mut running_any = false;
    let mut unknown_state = true;

    if !versions.is_empty() {
        // Debian / Ubuntu 标准多版本布局：/etc/php/<v>/fpm
        c.config_root = Some("/etc/php".into());
        for v in &versions {
            let unit = format!("php{v}-fpm");
            let info = unit_info(&runner, &unit).await;
            let mut detail = format!("/etc/php/{v}/fpm");
            if info.exists {
                unknown_state = false;
                if info.active {
                    running_any = true;
                }
                detail.push_str(if info.active {
                    " · 运行中"
                } else {
                    " · 已停止"
                });
            }

            // 池数量比版本号更有信息量：8 个池意味着 8 个站点在用它
            let pools = list_dir(deb_root.join(format!("{v}/fpm/pool.d")));
            let pool_n = pools.iter().filter(|p| p.as_str() != "www.conf").count();
            if pool_n > 0 {
                detail.push_str(&format!(" · {pool_n} 个自定义池"));
            }

            c.items.push(Item::new(
                format!("PHP {v}"),
                detail,
                if info.active {
                    "running"
                } else if info.exists {
                    "stopped"
                } else {
                    "unknown"
                },
            ));
        }
        c.version = Some(versions.join(" / "));
        c.config_paths = vec!["/etc/php".into()];
        c.summary = format!("宿主管理，{} 个版本", versions.len());
    } else if has_rhel_fpm {
        // RHEL / Rocky / AlmaLinux / Fedora 标准布局：/etc/php-fpm.d + php-fpm 单元
        c.config_root = Some("/etc/php-fpm.d".into());
        if let Some(bin) = cli {
            let raw = text(&runner, &bin.to_string_lossy(), &["-v"]).await;
            let line = raw.lines().next().unwrap_or("").trim().to_string();
            if !line.is_empty() {
                c.version = Some(line);
            }
        }
        let info = unit_info(&runner, "php-fpm").await;
        let mut detail = "/etc/php-fpm.d".to_string();
        if info.exists {
            unknown_state = false;
            if info.active {
                running_any = true;
            }
            detail.push_str(if info.active {
                " · 运行中"
            } else {
                " · 已停止"
            });
        }
        let pools = list_dir(&rhel_pool_dir);
        let pool_n = pools
            .iter()
            .filter(|p| p.ends_with(".conf") && p.as_str() != "www.conf")
            .count();
        if pool_n > 0 {
            detail.push_str(&format!(" · {pool_n} 个自定义池"));
        }
        if root.join("run/php-fpm/www.sock").exists() {
            detail.push_str(" · /run/php-fpm/www.sock");
        }
        c.items.push(Item::new(
            "PHP-FPM（RHEL）",
            detail,
            if info.active {
                "running"
            } else if info.exists {
                "stopped"
            } else {
                "unknown"
            },
        ));
        c.config_paths = vec!["/etc/php-fpm.conf".into(), "/etc/php-fpm.d".into()];
        c.summary = if info.active {
            "宿主管理，php-fpm 运行中（RHEL 布局）".into()
        } else {
            "宿主管理，已发现 RHEL php-fpm 配置".into()
        };
    } else {
        c.config_root = Some("/etc/php".into());
        if let Some(bin) = cli {
            let raw = text(&runner, &bin.to_string_lossy(), &["-v"]).await;
            c.version = Some(raw.lines().next().unwrap_or("").trim().to_string());
        }
        c.items.push(Item::new(
            "PHP",
            "未检测到 /etc/php 或 /etc/php-fpm.d 目录".to_string(),
            "unknown",
        ));
        c.config_paths = vec!["/etc/php".into()];
        c.summary = "宿主安装，未发现 FPM 配置".into();
    }

    if unknown_state {
        c.running = None;
    } else {
        c.running = Some(running_any);
    }

    c.managed = Managed::Host;
    c.can = vec![
        "查看版本、FPM 池与运行状态（只读）".into(),
        "读 PHP 错误日志".into(),
    ];
    c.cannot = vec!["改 fpm 池配置".into(), "启停 php-fpm".into()];
    c.notes.push(
        "FPM 池涉及运行用户与权限，改错的后果是整个站点 500。面板只管到「看得见」这一层。".into(),
    );

    vec![c]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use zaobot_tools::MockRunner;

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "zaobot-discover-php-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[tokio::test]
    async fn detects_rhel_php_fpm_layout_and_custom_pools() {
        let root = tmp_root("rhel");
        std::fs::create_dir_all(root.join("etc/php-fpm.d")).unwrap();
        std::fs::write(
            root.join("etc/php-fpm.conf"),
            "include=/etc/php-fpm.d/*.conf\n",
        )
        .unwrap();
        std::fs::write(root.join("etc/php-fpm.d/www.conf"), "[www]\n").unwrap();
        std::fs::write(root.join("etc/php-fpm.d/blog.conf"), "[blog]\n").unwrap();

        let mock = MockRunner::new()
            .stub_ok("php", "PHP 8.3.14 (cli) (built: Nov 20 2024)\n")
            .stub_ok("systemctl", "loaded\nactive\n");

        let comps = probe_with_root(Arc::new(mock), &root, Some(Path::new("php"))).await;
        let php = &comps[0];
        assert!(php.present);
        assert_eq!(php.running, Some(true));
        assert_eq!(php.config_root.as_deref(), Some("/etc/php-fpm.d"));
        assert!(php.config_paths.iter().any(|p| p == "/etc/php-fpm.d"));
        assert!(php.items[0].detail.contains("1 个自定义池"));
        assert!(php.items[0].detail.contains("运行中"));
        assert_eq!(php.items[0].status, "running");

        let _ = std::fs::remove_dir_all(&root);
    }
}
