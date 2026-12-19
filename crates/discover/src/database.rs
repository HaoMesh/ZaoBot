//! MySQL / MariaDB 与 PostgreSQL。
//!
//! **只探测，不连接。** 一旦面板去连数据库，就要处理凭证存放、连接池、
//! SQL 注入面——那是独立一个模块的量级。这里给出的信息（装了什么版本、
//! 服务在不在跑、配置在哪、有几个 cluster）已经足够让人判断「能不能动」。

use crate::probe::{find_binary, list_dirs, text, unit_info};
use crate::{Adopted, Component, Item, Managed};
use std::path::Path;
use std::sync::Arc;
use zaobot_tools::CommandRunner;

pub async fn probe(runner: Arc<dyn CommandRunner>, _adopted: Arc<Adopted>) -> Vec<Component> {
    vec![mysql(&runner).await, postgres(&runner).await]
}

async fn mysql(runner: &Arc<dyn CommandRunner>) -> Component {
    let mut c = Component::absent("mysql", "MySQL / MariaDB");

    let bin = find_binary("mysqld")
        .or_else(|| find_binary("mariadbd"))
        .or_else(|| find_binary("mysql"));
    if bin.is_none() {
        c.summary = "未安装数据库服务".into();
        return c;
    }

    c.present = true;
    let client = find_binary("mysql")
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "mysql".into());
    let raw = text(runner, &client, &["--version"]).await;

    // "mysql  Ver 8.0.36 for Linux on x86_64" / "mysql  Ver 15.1 Distrib 10.11.6-MariaDB"
    let line = raw.trim();
    let is_mariadb = line.to_ascii_lowercase().contains("mariadb");
    c.version = line
        .split("Distrib ")
        .nth(1)
        .map(|s| s.split_whitespace().next().unwrap_or("").to_string())
        .or_else(|| {
            line.split("Ver ")
                .nth(1)
                .map(|s| s.split_whitespace().next().unwrap_or("").to_string())
        });
    if is_mariadb {
        c.label = "MariaDB";
    }

    // 两个单元名都试：Debian 装 mariadb 时单元叫 mariadb，装 oracle 版叫 mysql
    let m1 = unit_info(runner, "mysql").await;
    let m2 = unit_info(runner, "mariadb").await;
    let unit = if m1.exists {
        Some(m1)
    } else if m2.exists {
        Some(m2)
    } else {
        None
    };
    if let Some(u) = &unit {
        c.running = Some(u.active);
    }

    let conf = ["/etc/mysql/my.cnf", "/etc/my.cnf"]
        .iter()
        .find(|p| Path::new(p).is_file())
        .map(|p| p.to_string());
    c.config_root = conf.clone().map(|p| {
        Path::new(&p)
            .parent()
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or(p)
    });

    let socket = [
        "/run/mysqld/mysqld.sock",
        "/var/run/mysqld/mysqld.sock",
        "/tmp/mysql.sock",
    ]
    .iter()
    .find(|p| Path::new(p).exists())
    .map(|p| p.to_string());

    c.items.push(Item::new(
        c.label,
        format!(
            "{}{}",
            c.version.clone().unwrap_or_else(|| "版本未知".into()),
            socket
                .as_ref()
                .map(|s| format!(" · socket {s}"))
                .unwrap_or_default()
        ),
        match c.running {
            Some(true) => "running",
            Some(false) => "stopped",
            None => "unknown",
        },
    ));

    c.managed = Managed::Host;
    // 只装了客户端（mysql 命令在、服务不在）是常见情况，
    // 说成「宿主管理，服务停止」会让人以为有个库在跑。
    let has_server = find_binary("mysqld").is_some() || find_binary("mariadbd").is_some();
    c.summary = match (unit.is_some(), c.running) {
        (true, Some(true)) => "宿主管理，服务运行中".into(),
        (true, Some(false)) => "宿主管理，服务已停止".into(),
        _ if !has_server => "只有客户端，没有服务端".into(),
        _ => "宿主管理，未发现 systemd 单元".into(),
    };
    c.can = vec!["查看版本、socket、配置位置（只读）".into()];
    c.cannot = vec![
        "建库、建用户、改权限".into(),
        "执行任意 SQL".into(),
        "备份与恢复".into(),
    ];
    c.notes.push(
        "数据库管理需要连接池、凭证保管与 SQL 执行面，是独立一个模块的事。\
         面板不拿到数据库口令，也不代你执行 SQL。"
            .into(),
    );
    if let Some(p) = conf {
        c.config_paths = vec![p];
    }

    c
}

async fn postgres(runner: &Arc<dyn CommandRunner>) -> Component {
    let mut c = Component::absent("postgres", "PostgreSQL");

    let bin = find_binary("psql").or_else(|| find_binary("postgres"));
    if bin.is_none() && !Path::new("/etc/postgresql").is_dir() {
        c.summary = "未安装".into();
        return c;
    }

    c.present = true;
    if let Some(b) = &bin {
        let raw = text(runner, &b.to_string_lossy(), &["--version"]).await;
        c.version = Some(
            raw.trim()
                .replace("psql (PostgreSQL) ", "")
                .trim()
                .to_string(),
        );
    }

    let unit = unit_info(runner, "postgresql").await;
    if unit.exists {
        c.running = Some(unit.active);
    }

    // /etc/postgresql/<major>/<cluster>/  —— Debian 用 cluster 概念，一台机器可以有多个
    let mut clusters = 0;
    for major in list_dirs("/etc/postgresql") {
        for cluster in list_dirs(format!("/etc/postgresql/{major}")) {
            clusters += 1;
            let running = Path::new(&format!("/var/lib/postgresql/{major}/{cluster}")).is_dir();
            c.items.push(Item::new(
                format!("{major}/{cluster}"),
                format!(
                    "/etc/postgresql/{major}/{cluster}{}",
                    if running { " · 有数据目录" } else { "" }
                ),
                "unknown",
            ));
        }
    }

    c.config_root = Some("/etc/postgresql".into());
    c.managed = Managed::Host;
    c.summary = if clusters > 0 {
        format!("宿主管理，{clusters} 个 cluster")
    } else {
        "宿主管理".into()
    };
    c.can = vec!["查看版本与 cluster 清单（只读）".into()];
    c.cannot = vec![
        "建库建用户".into(),
        "执行 SQL".into(),
        "改 pg_hba.conf".into(),
    ];
    c.notes
        .push("pg_hba.conf 是访问控制的核心，面板不碰——改错等于把库暴露到公网。".into());
    c.config_paths = vec!["/etc/postgresql".into()];

    c
}
