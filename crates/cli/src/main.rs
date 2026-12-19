//! 面板二进制入口。
//!
//! 一个文件包含全部：HTTP 服务、前端资源、数据库。
//! 部署 = scp + systemctl start，没有解释器、venv、node_modules。

use clap::{Parser, Subcommand};
use std::net::{IpAddr, UdpSocket};
use std::path::{Path, PathBuf};
use zaobot_backup::{backup, backup_crypto};
use zaobot_core::MasterKey;
use zaobot_core::auth::{generate_password, hash_password};
use zaobot_core::config::Config;
use zaobot_core::db::{Db, RekeyReport};
use zaobot_server::state::AppState;

#[derive(Parser)]
#[command(
    name = "ZaoBot",
    version,
    about = "Bot 驱动的服务器运维面板",
    long_about = None
)]
struct Cli {
    /// 数据目录（默认 root 用 /var/lib/zaobot，普通用户用 ./data）
    #[arg(long, global = true, env = "ZAOBOT_DATA_DIR")]
    data_dir: Option<PathBuf>,

    /// 监听端口
    #[arg(long, global = true, env = "ZAOBOT_PORT")]
    port: Option<u16>,

    /// 监听地址
    #[arg(long, global = true, env = "ZAOBOT_BIND")]
    bind: Option<String>,

    /// 可信代理 CIDR（可重复；环境变量 ZAOBOT_TRUSTED_PROXIES 用逗号分隔）。
    /// 给了就替换默认的回环名单，而不是追加。
    #[arg(
        long = "trusted-proxy",
        global = true,
        value_name = "CIDR",
        env = "ZAOBOT_TRUSTED_PROXIES",
        value_delimiter = ','
    )]
    trusted_proxy: Vec<String>,

    /// TLS 证书来源：off（默认）/ selfsigned / files。
    /// 与 --trusted-proxy 互斥：面板自己终止 TLS 时由反代终止的那条路就不成立了。
    #[arg(
        long,
        global = true,
        value_name = "MODE",
        env = "ZAOBOT_TLS",
        default_value = "off"
    )]
    tls: String,

    /// 证书文件；只在 --tls files 时使用
    #[arg(
        long = "tls-cert",
        global = true,
        value_name = "PATH",
        env = "ZAOBOT_TLS_CERT"
    )]
    tls_cert: Option<PathBuf>,

    /// 私钥文件；只在 --tls files 时使用
    #[arg(
        long = "tls-key",
        global = true,
        value_name = "PATH",
        env = "ZAOBOT_TLS_KEY"
    )]
    tls_key: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 启动面板服务（默认子命令）
    Serve,
    /// 重置密码；不带 --password 则生成随机密码。--reset-totp 关闭两步验证
    Passwd {
        #[arg(long, default_value = "admin")]
        user: String,
        #[arg(long)]
        password: Option<String>,
        /// 关闭该用户的两步验证并清空全部恢复码（仅本机 root；不改密码）
        #[arg(long, conflicts_with = "password")]
        reset_totp: bool,
    },
    /// 显示当前配置与数据状态
    Info,
    /// 备份面板数据（数据库 + 主密钥 + 站点/证书等）
    ///
    /// 备份始终加密（AES-256-GCM + Argon2id）。口令丢失后备份无法恢复，没有找回机制。
    /// 口令不从命令行参数或环境变量读取：交互终端会提示输入两次（不回显），
    /// 自动化请用 --passphrase-file <0600 文件>；非交互且未给口令文件会直接失败。
    /// 归档始终是 0600。
    Backup {
        /// 输出文件；已存在时默认拒绝
        output: PathBuf,
        /// 覆盖已存在的输出文件
        #[arg(long)]
        force: bool,
        /// 从 0600 权限文件读取口令（内容不进 argv/env/日志）
        #[arg(long, value_name = "PATH")]
        passphrase_file: Option<PathBuf>,
    },
    /// 从备份恢复数据；需要面板已停止（systemctl stop zaobot）
    ///
    /// 只接受 ZAOBOTENC 加密归档。默认在交互终端输入一次口令（不回显）；
    /// 自动化用 --passphrase-file <0600 文件>。归档格式无法识别时直接拒绝。
    Restore {
        /// 备份文件（ZAOBOTENC 加密归档）
        archive: PathBuf,
        /// 从 0600 权限文件读取口令（内容不进 argv/env/日志）
        #[arg(long, value_name = "PATH")]
        passphrase_file: Option<PathBuf>,
    },
    /// 主密钥泄露后的离线轮换：重加密全部密文字段并原子替换 master.key
    ///
    /// 必须在面板停止时执行（持有数据目录锁）。--old-key-backup 是操作前
    /// 复制的 master.key（恰好 0600 普通文件，不能放在数据目录内），必须与当前
    /// master.key 逐字节一致；--confirm 的值必须原样写成 rekey。轮换窗口会
    /// 留下无密钥标记 <数据目录>/rekey.pending；看到它时不要启动面板，先比对
    /// 当前 master.key 与旧 key 备份：不同说明轮换已成功，核验后删标记；相同才
    /// 按备份恢复。成功后旧 key 备份仅用于回滚，验证登录与各渠道后删除。
    /// 轮换主密钥不等于外部凭据已安全，仍需轮换 API Key、DB 口令、Webhook、
    /// 证书私钥与会话。只用于当前 schema，不应触发迁移。
    Rekey {
        /// 旧 master.key 的 0600 副本（不能放在数据目录内）
        #[arg(long, value_name = "PATH")]
        old_key_backup: PathBuf,
        /// 确认词，必须等于 `rekey`
        #[arg(long, value_name = "TEXT")]
        confirm: String,
    },
    /// 应用一条待回滚记录里的逆向操作。由 systemd 瞬时定时器触发；
    /// 面板服务不可达时也必须能跑完。不读密码、不要求 TTY、不获取数据目录锁。
    FirewallRevert {
        /// 待回滚记录 ID（16 位小写十六进制）
        id: String,
    },
    /// 应用一条待回滚的 SSH 访问变更记录（ADR-057）。由 systemd 瞬时定时器
    /// 触发：没有新的面板/SSH 登录就恢复 sshd 配置快照并 reload。
    /// 不读密码、不要求 TTY、不获取数据目录锁。
    #[command(hide = true)]
    AccessRevert {
        /// 待回滚记录 ID（16 位小写十六进制）
        id: String,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,tower_http=warn,zaobot_llm=info".into()),
        )
        .with_target(false)
        .init();

    // TLS 的三份输入先归一。非法组合（尤其与 --trusted-proxy 同时给）在启动前失败。
    let tls = zaobot_core::config::resolve_tls(
        &cli.tls,
        cli.tls_cert,
        cli.tls_key,
        !cli.trusted_proxy.is_empty(),
    )
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;

    let cfg = Config::default()
        .resolved(cli.data_dir)
        .with_port(cli.port)
        .with_bind(cli.bind)
        .with_trusted_proxies(cli.trusted_proxy)
        .with_tls(tls);

    match cli.cmd.unwrap_or(Cmd::Serve) {
        Cmd::Serve => serve(cfg).await?,
        Cmd::Passwd {
            user,
            password,
            reset_totp,
        } => {
            if reset_totp {
                reset_totp_cmd(cfg, &user)?;
            } else {
                reset_password(cfg, &user, password)?;
            }
        }
        Cmd::Info => info(cfg)?,
        Cmd::Backup {
            output,
            force,
            passphrase_file,
        } => {
            let passphrase = match passphrase_file {
                Some(path) => backup_crypto::PassphraseSource::File(path),
                None => backup_crypto::PassphraseSource::Interactive,
            };
            let options = backup::BackupOptions::encrypted(force, passphrase);
            let report =
                backup::create_backup(&cfg.data_dir, &output, options, &backup_crypto::TtyPrompt)?;
            print!("{}", backup::render_backup(&report));
        }
        Cmd::Restore {
            archive,
            passphrase_file,
        } => {
            let passphrase = match passphrase_file {
                Some(path) => backup_crypto::PassphraseSource::File(path),
                None => backup_crypto::PassphraseSource::Interactive,
            };
            let report = backup::restore_backup(
                &archive,
                &cfg.data_dir,
                passphrase,
                &backup_crypto::TtyPrompt,
            )?;
            print!("{}", backup::render_restore(&report));
        }
        Cmd::Rekey {
            old_key_backup,
            confirm,
        } => rekey(&cfg, &old_key_backup, &confirm)?,
        Cmd::FirewallRevert { id } => firewall_revert(cfg, id).await?,
        Cmd::AccessRevert { id } => access_revert(cfg, id).await?,
    }
    Ok(())
}

/// 首次启动造管理员：随机密码只在这一刻出现一次。已有用户时什么都不做。
fn bootstrap_admin(db: &Db) -> Result<Option<(String, String)>, Box<dyn std::error::Error>> {
    if db.user_count()? > 0 {
        return Ok(None);
    }
    let username = "admin".to_string();
    let password = generate_password(16);
    let hash = hash_password(&password)?;
    db.create_user(&username, &hash, true)?;
    db.audit(
        None,
        Some(&username),
        None,
        "bootstrap",
        Some("初始管理员已创建"),
    )?;
    Ok(Some((username, password)))
}

async fn serve(cfg: Config) -> Result<(), Box<dyn std::error::Error>> {
    // ADR-042：SIGUSR1 的默认处置是终止进程。必须在任何慢启动步骤
    // （TLS / 数据库 / bootstrap）之前安装好处理器；15 秒后的第一次 timer
    // tick 绝不能杀掉一个还在启动的面板。此处只注册、不消费，启动期间
    // 到达的信号会被缓冲，state 就绪后再由监听任务串行执行。
    let signal_listener = zaobot_server::scheduler::register_signal_listener()
        .map_err(|e| std::io::Error::other(format!("注册 SIGUSR1 监听失败：{e}")))?;

    // 带着一个解析不了的信任名单跑起来，比起不来危险：写错的条目必须当场失败，
    // 且指出是哪一条。
    for entry in &cfg.trusted_proxies {
        zaobot_server::http_guard::Cidr::parse(entry)
            .map_err(|e| format!("可信代理 `{entry}` 无效：{e}"))?;
    }

    cfg.ensure_dirs()?;

    // 数据目录只允许一个 serve：锁在证书、数据库、管理员之前拿。拿不到就是另一个
    // serve 正用着它，立刻退出——此时我们还没改过任何共享状态。guard 活到 serve
    // 函数结束，进程退出（包括 kill -9）时由内核放锁。
    let _data_lock = zaobot_core::lock::DataDirLock::acquire(&cfg.data_dir)?;

    // M4：上次主密钥轮换可能在中途崩溃，留下 `rekey.pending`。此时数据库与
    // master.key 可能处于「半轮换」状态，带着它启动只会把错误状态继续写下去。
    // 在 `Db::open` 之前拒绝启动，按 `zaobot rekey` 帮助里的恢复步骤人工比对。
    refuse_if_rekey_pending(&cfg.data_dir)?;

    // 证书先于数据库：读不了、配不上对，就在动数据之前失败（ADR-019 决策一）。
    let tls = zaobot_server::tls::prepare(&cfg)
        .await
        .map_err(|e| std::io::Error::other(format!("TLS 初始化失败：{e}")))?;

    let db = Db::open(&cfg.db_path())?;

    // 上次进程可能在执行剧本时消失：queued → cancelled、running → interrupted。
    // 不自动回滚、不续跑——那是基于不确定状态做补偿（ADR-014 §6）。
    match db.recover_orphan_runs() {
        Ok((cancelled, interrupted)) if cancelled + interrupted > 0 => {
            tracing::info!(cancelled, interrupted, "已收尾上次进程留下的悬空执行记录");
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "收尾悬空执行记录失败"),
    }
    // ZAO-03B：v1 客户端的持久 run 同样只收尾、不续跑；同时清空所有遗留
    // 会话准入锁（旧 Web 与 v1 的进程内任务都已死亡）。必须在监听前完成，
    // 且与 worker 启动串行。
    match db.recover_orphan_client_runs() {
        Ok((cancelled, interrupted, locks)) if cancelled + interrupted + locks > 0 => {
            tracing::info!(
                cancelled,
                interrupted,
                locks,
                "已收尾悬空的客户端运行并清理会话准入锁"
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, "收尾悬空客户端运行失败"),
    }
    // ZAO-02：例行任务回执同样只收尾、不续跑。先收尾关联的剧本运行，再收尾
    // 例行回执；两步失败都只告警。本次启动新产生的 interrupted 回执保留下来，
    // 等 AppState（主密钥/发送器）就绪后按各 routine 的通知开关后台投递；
    // 崩溃遗留的 delivery_status=pending 不会被重发。
    let recovered_routine_runs: Vec<zaobot_core::db::BotRoutineRunRow> =
        match db.recover_orphan_bot_routine_runs() {
            Ok((queued, running, runs)) => {
                if queued + running > 0 {
                    tracing::info!(
                        queued,
                        running,
                        "已将未完成的例行任务回执标记为 interrupted"
                    );
                }
                runs
            }
            Err(e) => {
                tracing::warn!(error = %e, "收尾未完成的例行任务回执失败");
                Vec::new()
            }
        };

    // 首次启动：造管理员，随机密码只在这一刻出现一次
    let bootstrap = bootstrap_admin(&db)?;

    let state = AppState::new(cfg.clone(), db.clone())?;
    // ZAO-NOTIFY-01：只对本次启动新标记为 interrupted 的回执投递；执行结果
    // 已提交，投递失败只更新回执的 delivery_* 字段。
    zaobot_server::bot_routines::spawn_recovered_notifications(&state, recovered_routine_runs);
    // ADR-042：定时任务由固定的 systemd timer（zaobot-jobs.timer）发 SIGUSR1
    // 触发一次 tick；没有进程内 interval，也不在启动时自动执行历史计划。
    // `scheduler::spawn` 保持未调用。
    zaobot_server::scheduler::spawn_signal_listener_with(state.clone(), signal_listener);
    tracing::info!(
        "计划任务由 zaobot-jobs.timer 的 SIGUSR1 触发（每 30 秒一次 tick），非进程内循环"
    );
    // 指标采样器独立于调度器：它只写 metrics 表，不碰剧本、不写审计
    zaobot_server::sampler::spawn(state.clone());
    // 告警评估（M19-03）：每 60 秒读历史点推状态机；失败只 warn，不挡启动。
    zaobot_server::alerting::spawn(state.clone());
    // 日常维护：保留期清理 + 过期会话。启动后 60 秒跑第一次，之后每小时一次。
    zaobot_server::maintenance::spawn(state.clone());
    // ADR-057 §3.7：启动时立即对账 SSH 访问待回滚记录。主机重启会清空
    // `/run`（tmpfs）里的瞬时定时器，记录与快照却留在盘上；这里在监听之前
    // 用后台任务补上「过期回滚 / 未过期重挂」，不阻塞启动。
    zaobot_server::maintenance::reconcile_access_pending_now(state.clone());
    // 登录失败计数的过期清理。没有它，表项只增不减。
    spawn_login_sweep(state.clone());
    // ADR-069 P1.1：云电脑 reconcile + 空闲回收。首轮 30 秒后开始，之后每 60
    // 秒一次；错误只 warn，不阻塞主进程，空闲停止默认 30 分钟（ZAOBOT_COMPUTER_IDLE_SECS）。
    zaobot_server::computer_supervisor::spawn_reaper(state.clone());

    // 环境探测放在后台：它要跑十几个子进程，不该挡住监听端口。
    // 探测完成前写入边界是 Pending，剧本的写步骤会被拒——这是有意为之。
    tokio::spawn(zaobot_server::routes_env::bootstrap(state.clone()));
    let app = zaobot_server::build_router(state);
    let addr = cfg.addr();
    // 明文路径保持原样：先绑定再打 banner，端口占用能立刻看到。
    let listener = if tls.is_none() {
        Some(tokio::net::TcpListener::bind(&addr).await?)
    } else {
        None
    };

    print_banner(&cfg, &bootstrap);

    match (tls, listener) {
        // 启用 TLS 后同端口只服务 HTTPS；不做 HTTP → HTTPS 的额外监听。
        (Some(prepared), _) => {
            zaobot_server::tls::serve_tls(app, addr, prepared, shutdown_signal()).await?;
        }
        (None, Some(listener)) => {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await?;
        }
        (None, None) => unreachable!("明文路径必须已经绑定监听地址"),
    }

    tracing::info!("面板已停止");
    Ok(())
}

fn reset_password(
    cfg: Config,
    username: &str,
    password: Option<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    cfg.ensure_dirs()?;
    let db = Db::open(&cfg.db_path())?;

    let (user, _) = db
        .find_user(username)?
        .ok_or_else(|| format!("用户 {username} 不存在"))?;

    let (pw, generated) = match password {
        Some(p) => (p, false),
        None => (generate_password(16), true),
    };
    zaobot_core::auth::validate_password_strength(&pw)?;

    db.set_password(user.id, &hash_password(&pw)?, true)?;
    let kicked = db.delete_user_sessions(user.id)?;
    db.audit(
        Some(user.id),
        Some(username),
        None,
        "password_reset",
        Some("通过 CLI 重置"),
    )?;

    println!();
    println!("  用户    {username}");
    if generated {
        println!("  新密码  {pw}");
        println!();
        println!("  这串密码只显示这一次，请立刻保存。");
    } else {
        println!("  密码已更新。");
    }
    println!("  已下线 {kicked} 个会话。");
    println!();
    Ok(())
}

/// `zaobot passwd --reset-totp --user <name>`：离线关闭两步验证并清空恢复码。
///
/// 只允许本机 root 执行：能在这台机器上以 root 跑命令的人本来就已经拥有它，
/// 这条命令只是不把人锁在门外。**不改密码、不动会话**。
fn reset_totp_cmd(cfg: Config, username: &str) -> Result<(), Box<dyn std::error::Error>> {
    require_local_root("重置两步验证")?;
    cfg.ensure_dirs()?;
    let db = Db::open(&cfg.db_path())?;
    reset_totp_on(&db, username)?;

    println!();
    println!("  用户      {username}");
    println!("  两步验证  已关闭（密钥与恢复码已清空）");
    println!("  密码      未改动");
    println!();
    Ok(())
}

/// `zaobot firewall-revert <id>`：应用一条待回滚记录里的逆向操作。
///
/// 由 systemd 瞬时定时器触发，**不依赖面板服务存活**：不获取数据目录锁、
/// 不读密码、不要求 TTY、不交互。命令拼装留在 `zaobot-playbook`，这里只调
/// 类型化动作 `Action::FirewallRevertNow`，不手写 ufw / firewall-cmd。
async fn firewall_revert(cfg: Config, id: String) -> Result<(), Box<dyn std::error::Error>> {
    // 与 serve() 不同：绝不获取 DataDirLock。回滚必须能在面板停机、或面板
    // 正持有锁时完成——定时器触发时没有人可以来解锁。
    cfg.ensure_dirs()?;

    let path = match zaobot_playbook::firewall_pending::record_path(&cfg.data_dir, &id) {
        Ok(path) => path,
        Err(e) => {
            // 非法 id 不碰文件系统；原文进 stderr，退出码 1。
            eprintln!("{e}");
            return Err("待回滚记录 ID 不合法".into());
        }
    };

    if let Err(e) = zaobot_playbook::firewall_pending::read_record(&path) {
        // 定时器可能已被手动停过、或记录已被确认删除：没有记录不是失败。
        let missing = matches!(
            std::fs::symlink_metadata(&path),
            Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
        );
        if missing {
            eprintln!("待回滚记录 {id} 不存在，无需回滚");
            return Ok(());
        }
        // 坏 JSON / 软链 / 超大 / 版本不符：计入重试次数（更新本身失败也被
        // 容忍），然后报错退出。记录仍在盘上，维护循环按上限重试。
        if let Err(bump) = zaobot_playbook::firewall_pending::bump_attempts(&cfg.data_dir, &id) {
            eprintln!("更新待回滚记录 {id} 的重试次数失败：{bump}");
        }
        eprintln!("{e}");
        return Err(format!("待回滚记录 {id} 无法读取").into());
    }

    // 执行上下文：直接调类型化动作 `Action::FirewallRevertNow`（不经
    // Engine::run）。回滚只需要一个动作的成败；动作层自己校验 id / data_dir，
    // 命令拼装也留在 playbook crate。这里不信任任何外部输入：id 已过
    // record_path 校验。
    let runner: std::sync::Arc<dyn zaobot_tools::CommandRunner> =
        std::sync::Arc::new(zaobot_tools::SystemRunner::new());

    let args = std::collections::BTreeMap::from([
        ("id".to_string(), id.clone()),
        (
            "data_dir".to_string(),
            cfg.data_dir.to_string_lossy().to_string(),
        ),
    ]);
    match zaobot_playbook::Action::FirewallRevertNow
        .execute(&args, &runner, false)
        .await
    {
        Ok(out) => {
            let detail = format!(
                "id={id} trigger={} applied={} skipped={}",
                out.fields.get("trigger").map(String::as_str).unwrap_or(""),
                out.fields.get("applied").map(String::as_str).unwrap_or(""),
                out.fields.get("skipped").map(String::as_str).unwrap_or(""),
            );
            // 审计是 best-effort：面板停机时没有第二个进程争 WAL，但服务若
            // 恰好在跑，SQLITE_BUSY 不该让已经完成的回滚报失败。
            match Db::open(&cfg.db_path()) {
                Ok(db) => {
                    if let Err(e) = db.audit(
                        None,
                        Some("zaobot"),
                        Some("local"),
                        "firewall_auto_revert",
                        Some(&detail),
                    ) {
                        eprintln!("写审计失败（回滚已完成）：{e}");
                    }
                }
                Err(e) => eprintln!("打开数据库写审计失败（回滚已完成）：{e}"),
            }
            if !out.text.is_empty() {
                println!("{}", out.text);
            }
            Ok(())
        }
        Err(e) => {
            // 逆向操作失败：记录留盘，次数 +1，退出 1（systemd 单元显示
            // failed，便于 `systemctl status` 排查）；维护循环按上限重试。
            if let Err(bump) = zaobot_playbook::firewall_pending::bump_attempts(&cfg.data_dir, &id)
            {
                eprintln!("更新待回滚记录 {id} 的重试次数失败：{bump}");
            }
            eprintln!("自动回滚失败：{e}");
            Err(format!("自动回滚 {id} 失败").into())
        }
    }
}

/// `zaobot access-revert <id>`：ADR-057 的 SSH 防自锁回滚。
///
/// 由 systemd 瞬时定时器触发，**不依赖面板服务存活**：不获取数据目录锁、
/// 不读密码、不要求 TTY。判定与恢复逻辑都在 `zaobot-playbook::access_pending`，
/// 这里只负责取配置、选 runner、写审计。
async fn access_revert(cfg: Config, id: String) -> Result<(), Box<dyn std::error::Error>> {
    let runner: std::sync::Arc<dyn zaobot_tools::CommandRunner> =
        std::sync::Arc::new(zaobot_tools::SystemRunner::new());
    // 生产配置根固定 `/`；测试通过 access_revert_with 注入临时根。
    access_revert_with(&cfg, &id, runner, Path::new("/")).await
}

async fn access_revert_with(
    cfg: &Config,
    id: &str,
    runner: std::sync::Arc<dyn zaobot_tools::CommandRunner>,
    root: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    // 与 firewall_revert 相同：绝不获取 DataDirLock。回滚必须能在面板停机、
    // 或面板正持有锁时完成——定时器触发时没有人可以来解锁。
    cfg.ensure_dirs()?;

    let dir = cfg.data_dir.as_path();
    let path = match zaobot_playbook::access_pending::record_path(dir, id) {
        Ok(path) => path,
        Err(e) => {
            // 非法 id 不碰文件系统；原文进 stderr，退出码 1。
            eprintln!("{e}");
            return Err("待回滚记录 ID 不合法".into());
        }
    };

    let rec = match zaobot_playbook::access_pending::read_record(&path) {
        Ok(rec) => rec,
        Err(e) => {
            // 定时器可能已被手动停过、或记录已被确认删除：没有记录不是失败。
            let missing = matches!(
                std::fs::symlink_metadata(&path),
                Err(ref err) if err.kind() == std::io::ErrorKind::NotFound
            );
            if missing {
                eprintln!("待回滚记录 {id} 不存在，无需回滚");
                return Ok(());
            }
            // 坏 JSON / 软链 / 超大 / 版本或字段不符：计入重试次数（更新本身
            // 失败也被容忍），然后报错退出。记录仍在盘上。
            if let Err(bump) = zaobot_playbook::access_pending::bump_attempts(dir, id) {
                eprintln!("更新待回滚记录 {id} 的重试次数失败：{bump}");
            }
            eprintln!("{e}");
            return Err(format!("待回滚记录 {id} 无法读取").into());
        }
    };

    // 1) 面板会话：记录创建之后有没有新的登录。数据库不存在视为没有。
    let mut new_login = false;
    match zaobot_playbook::access_pending::zaobot_session_since(&cfg.db_path(), rec.created_at) {
        Ok(v) => new_login = v,
        Err(e) => eprintln!("无法检查面板登录（按没有新登录处理）：{e}"),
    }
    // 2) SSH 登录：journal 里的 sshd `Accepted` 行。面板已确认时不再查。
    // journal 不可用（非 systemd 系统、无权限）同样按没有登录处理并告警：
    // 宁可多回滚一次，也不能因为查不到日志而放弃安全网。
    if !new_login {
        match zaobot_playbook::access_pending::ssh_login_since(&runner, rec.created_at).await {
            Ok(v) => new_login = v,
            Err(e) => eprintln!("无法检查 SSH 登录（按没有新登录处理）：{e}"),
        }
    }

    let detail = format!(
        "id={} trigger={} service={}",
        rec.id, rec.trigger, rec.service
    );

    if new_login {
        zaobot_playbook::access_pending::delete_all(dir, &rec.id)?;
        access_audit_best_effort(cfg, "access_revert_confirmed", &detail);
        println!("检测到变更后的新登录，已保留本次 SSH 变更（{id}）");
        return Ok(());
    }

    match zaobot_playbook::access_pending::restore(&runner, dir, &rec, root).await {
        Ok(()) => {
            zaobot_playbook::access_pending::delete_all(dir, &rec.id)?;
            access_audit_best_effort(cfg, "access_auto_revert", &detail);
            println!("已自动回滚 SSH 变更 {id}（{detail}）");
            Ok(())
        }
        Err(e) => {
            // 恢复失败：记录留盘，次数 +1（上限 5），退出 1（systemd 单元
            // 显示 failed，便于 `systemctl status` 排查）。
            if let Err(bump) = zaobot_playbook::access_pending::bump_attempts(dir, &rec.id) {
                eprintln!("更新待回滚记录 {id} 的重试次数失败：{bump}");
            }
            eprintln!("自动回滚 SSH 变更失败：{e}");
            Err(format!("自动回滚 SSH 变更 {id} 失败").into())
        }
    }
}

/// 审计是 best-effort：定时器触发时面板可能在跑，SQLITE_BUSY 不该让已经
/// 完成的回滚/确认报失败。
fn access_audit_best_effort(cfg: &Config, action: &str, detail: &str) {
    match Db::open(&cfg.db_path()) {
        Ok(db) => {
            if let Err(e) = db.audit(None, Some("zaobot"), Some("local"), action, Some(detail)) {
                eprintln!("写审计失败（{action} 已完成）：{e}");
            }
        }
        Err(e) => eprintln!("打开数据库写审计失败（{action} 已完成）：{e}"),
    }
}

/// 真正动库的部分与 root 检查分开：测试直接用它，不依赖运行测试的用户身份。
fn reset_totp_on(db: &Db, username: &str) -> Result<(), Box<dyn std::error::Error>> {
    let (user, _) = db
        .find_user(username)?
        .ok_or_else(|| format!("用户 {username} 不存在"))?;

    let state = db.totp_state(user.id)?.unwrap_or_default();
    if !state.enabled {
        return Err(format!("用户 {username} 未启用两步验证，无需重置").into());
    }

    db.disable_totp(user.id)?;
    // actor 与来源写清楚；detail 里只有动作，不出现密钥、恢复码或口令。
    db.audit(
        Some(user.id),
        Some(username),
        Some("local"),
        "totp_reset",
        Some("actor=cli；本机重置，已清空 TOTP 密钥与恢复码"),
    )?;
    Ok(())
}

// ── R-27：主密钥轮换 ────────────────────────────────────────────────

/// `zaobot rekey`：主密钥泄露后的离线轮换。
///
/// 顺序有意固定：确认词 → root → 数据目录/文件存在 → `DataDirLock`
/// （面板运行中直接拒绝）→ 读当前 `master.key` 并与 `--old-key-backup`
/// 逐字节比对 → 单事务重加密 → 原子替换 `master.key`。事务失败时数据库与
/// `master.key` 都保持原样；替换阶段失败会在错误里给出恢复步骤。
fn rekey(
    cfg: &Config,
    old_key_backup: &Path,
    confirm: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if confirm != "rekey" {
        return Err("拒绝轮换：必须用 --confirm rekey 明确确认（此命令会重写全部密文字段）".into());
    }
    require_local_root("轮换主密钥")?;
    let report = rekey_data_dir(cfg, old_key_backup)?;
    print!("{}", render_rekey(&report, old_key_backup));
    Ok(())
}

/// 无密钥的崩溃标记，只在轮换窗口存在：重加密前创建，新 `master.key`
/// 写入并校验成功后删除；失败或崩溃时保留。内容只有时间与阶段。
const REKEY_MARKER: &str = "rekey.pending";

/// `serve()` 启动闸：数据目录里还有轮换未完成标记时拒绝启动。
///
/// 标记只在 `zaobot rekey` 的崩溃窗口里存在。此时数据库与 `master.key` 的
/// 一致性未经确认，带着它启动会继续用可能不匹配的密钥读写。这里只返回
/// 错误，不删标记、不动任何文件——恢复由人按提示比对后完成。
fn refuse_if_rekey_pending(data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let path = data_dir.join(REKEY_MARKER);
    match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("读取轮换标记 {} 失败：{e}", path.display()).into()),
        Ok(_) => Err(format!(
            "检测到未完成的轮换标记 {}：上次主密钥轮换可能中断，拒绝启动面板。\
             先按 `zaobot rekey` 帮助里的恢复步骤比对当前 master.key 与旧 key 备份：\
             两者不同说明轮换已成功，核验数据后人工删除该标记；两者相同说明替换\
             未发生，按操作前的 zaobot.db 与 master.key 备份恢复后再删除标记。\
             不要启动面板",
            path.display()
        )
        .into()),
    }
}

fn write_rekey_marker(data_dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let path = data_dir.join(REKEY_MARKER);
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let body = format!("phase=before-reencrypt\nstarted_unix_seconds={started}\n");

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let mut file = opts.open(&path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "检测到未完成轮换标记 {}：上次轮换可能中断。先比对当前 master.key 与旧 key 备份：\
                 若两者不同，说明轮换已成功，核验数据后人工删除该标记再重试；\
                 若两者相同，说明替换未发生，按操作前的 zaobot.db 与 master.key 备份恢复后\
                 再删除标记。不要启动面板",
                path.display()
            )
        } else {
            format!("无法创建轮换标记 {}：{e}", path.display())
        }
    })?;

    let written = (|| -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // mode(0o600) 会被 umask 削弱；显式收紧到 0600。
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        use std::io::Write;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&path);
        return Err(format!("写入轮换标记 {} 失败：{e}", path.display()).into());
    }
    #[cfg(unix)]
    if let Err(e) = fsync_dir(data_dir) {
        let _ = std::fs::remove_file(&path);
        return Err(format!("同步数据目录 {} 失败：{e}", data_dir.display()).into());
    }
    Ok(path)
}

fn remove_rekey_marker(data_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let path = data_dir.join(REKEY_MARKER);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!(
                "轮换已成功，但无法删除标记 {}：{e}；\
                 请确认 master.key 已是新密钥后手动删除该文件",
                path.display()
            )
            .into());
        }
    }
    #[cfg(unix)]
    fsync_dir(data_dir).map_err(|e| {
        format!(
            "轮换已成功，但同步数据目录 {} 失败：{e}；请确认标记 {} 已删除",
            data_dir.display(),
            path.display()
        )
    })?;
    Ok(())
}

#[cfg(unix)]
fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
        .open(dir)?;
    f.sync_all()
}

/// 常量时间比较两份密钥字节。两份都是固定 32 字节，用异或折叠避免在
/// 第一个不同字节处提前返回。错误信息从不包含任何 key 内容。
fn same_key_bytes(a: &MasterKey, b: &MasterKey) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.export_raw().iter().zip(b.export_raw().iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// 真正动数据目录的部分与 root 检查分开：测试直接用它，不依赖运行测试的用户身份。
fn rekey_data_dir(
    cfg: &Config,
    old_key_backup: &Path,
) -> Result<RekeyReport, Box<dyn std::error::Error>> {
    let data_dir = &cfg.data_dir;
    if !data_dir.is_dir() {
        return Err(format!(
            "数据目录不存在：{}。请用 --data-dir 指定面板数据目录",
            data_dir.display()
        )
        .into());
    }
    let key_path = cfg.key_path();
    // 绝不在这里 ensure_dirs / 建库：指错目录时初始化出一个空库，再被轮换
    // 覆盖掉真实数据目录，是最坏的失败方式。
    if !key_path.is_file() {
        return Err(format!(
            "主密钥文件不存在：{}；拒绝在未初始化的目录上执行轮换",
            key_path.display()
        )
        .into());
    }
    if !cfg.db_path().is_file() {
        return Err(format!(
            "数据库不存在：{}；拒绝在空库上执行轮换",
            cfg.db_path().display()
        )
        .into());
    }

    // 面板运行中绝不改库。锁在打开数据库之前拿，并活到函数结束。
    let _lock = zaobot_core::lock::DataDirLock::acquire(data_dir)?;

    // 旧 key 必须就是当前 master.key 本身。只比较长度（32B）不够：错误但
    // 长度正确的备份在 0 行密文时也能“成功”，会换掉唯一能解密旧数据的 key。
    let current_key = MasterKey::read(&key_path)?;
    let backup_key = read_old_key_backup(old_key_backup, data_dir)?;
    if !same_key_bytes(&current_key, &backup_key) {
        return Err(format!(
            "旧密钥备份 {} 与当前 {} 的内容不一致；拒绝轮换。\
             请确认 --old-key-backup 是当前数据目录 master.key 的原样副本\
             （即使没有任何密文行，错误的旧密钥也不能成功）",
            old_key_backup.display(),
            key_path.display()
        )
        .into());
    }

    let db = Db::open(&cfg.db_path())?;
    let new_key = MasterKey::generate()?;

    // 从这里开始数据库可能已被改写：先落标记，成功写完新 key 后再删除。
    let marker = write_rekey_marker(data_dir)?;
    let report = db.reencrypt_secrets(&current_key, &new_key).map_err(|e| {
        format!(
            "{e}；标记 {} 保留。请先比对当前 master.key 与旧 key 备份：若两者不同，\
             说明轮换实际已成功，核验数据后人工删除标记；若两者相同，说明数据库已回滚，\
             确认无误后可删除标记再重试",
            marker.display()
        )
    })?;

    // 事务已提交：数据库只能由新 key 解开。写入失败可能发生在 rename 之前
    // 或之后，不能仅凭错误判断是否已替换；先比对 key，再决定恢复或继续。
    new_key.write_to(&key_path).map_err(|e| {
        format!(
            "数据库已用新密钥重加密并提交，但 master.key 写入未完成：{e}。\
             请勿启动面板：先比对当前 master.key 与旧 key 备份；若两者不同，\
             说明替换已成功，核验后删除标记 {}；若相同，再按操作前的 zaobot.db 与\
             master.key 备份恢复",
            marker.display()
        )
    })?;

    remove_rekey_marker(data_dir)?;
    Ok(report)
}

/// 读取并校验 `--old-key-backup`：当前用户所有、group/other 无权限的
/// 普通文件，恰好 32 字节，且不在数据目录内。错误只含路径与字节数，
/// 绝不输出文件内容。
fn read_old_key_backup(
    path: &Path,
    data_dir: &Path,
) -> Result<MasterKey, Box<dyn std::error::Error>> {
    // lstat 先拒绝符号链接，错误更直白；检查后被替换的竞态由 O_NOFOLLOW 兜底。
    let link_meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("无法读取旧密钥备份 {}：{e}", path.display()))?;
    if link_meta.file_type().is_symlink() {
        return Err(format!(
            "旧密钥备份不能是符号链接，必须是 0600 普通文件：{}",
            path.display()
        )
        .into());
    }

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = opts.open(path).map_err(|e| {
        format!(
            "无法读取旧密钥备份 {}（必须是当前用户的 0600 普通文件）：{e}",
            path.display()
        )
    })?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(format!(
            "旧密钥备份必须是普通文件（不能是目录/管道/设备）：{}",
            path.display()
        )
        .into());
    }
    if meta.len() != zaobot_core::crypto::KEY_LEN as u64 {
        return Err(format!(
            "旧密钥备份 {} 是 {} 字节，应为 {} 字节（master.key 的原样副本）",
            path.display(),
            meta.len(),
            zaobot_core::crypto::KEY_LEN
        )
        .into());
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let mode = meta.mode() & 0o777;
        if mode != 0o600 {
            return Err(format!(
                "旧密钥备份权限是 {mode:o}，必须恰好是 0600：{}",
                path.display()
            )
            .into());
        }
        let euid = unsafe { libc::geteuid() };
        if meta.uid() != euid {
            return Err(format!(
                "旧密钥备份属主 uid={} 与当前用户 uid={euid} 不一致：{}",
                meta.uid(),
                path.display()
            )
            .into());
        }
    }

    // 备份留在数据目录里会被下一次备份一起打走。
    let real = std::fs::canonicalize(path)
        .map_err(|e| format!("无法解析旧密钥备份路径 {}：{e}", path.display()))?;
    let root = std::fs::canonicalize(data_dir)
        .map_err(|e| format!("无法解析数据目录 {}：{e}", data_dir.display()))?;
    if real.starts_with(&root) {
        return Err(format!(
            "旧密钥备份不能放在数据目录内（会和数据一起被备份/泄露）：{}",
            path.display()
        )
        .into());
    }

    use std::io::Read;
    let mut bytes = zeroize::Zeroizing::new(Vec::with_capacity(zaobot_core::crypto::KEY_LEN));
    file.take(zaobot_core::crypto::KEY_LEN as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("无法读取旧密钥备份 {}：{e}", path.display()))?;
    if bytes.len() != zaobot_core::crypto::KEY_LEN {
        return Err(format!(
            "旧密钥备份 {} 读取到 {} 字节，应为 {} 字节",
            path.display(),
            bytes.len(),
            zaobot_core::crypto::KEY_LEN
        )
        .into());
    }
    let mut raw = [0u8; zaobot_core::crypto::KEY_LEN];
    raw.copy_from_slice(&bytes);
    MasterKey::from_raw(raw).map_err(Into::into)
}

/// 轮换成功后的输出：只有计数、路径与后续动作，绝不出现密钥或明文。
fn render_rekey(report: &RekeyReport, backup: &Path) -> String {
    let mut out = String::new();
    out.push_str("\n  主密钥轮换完成\n");
    out.push_str(&format!(
        "  已重加密  providers {} / users {} / db_connections {} / alert_rules {} / docker_registries {}（共 {} 行）\n",
        report.providers,
        report.users,
        report.db_connections,
        report.alert_rules,
        report.docker_registries,
        report.total()
    ));
    out.push_str(&format!("  旧密钥备份  {}\n", backup.display()));
    out.push_str("\n  下一步\n");
    out.push_str(
        "  1. 启动面板，依次验证：登录（含 TOTP）、provider 调用、数据库连接、告警渠道测试通知、\n     第三方 registry 登录凭据。\n",
    );
    out.push_str(
        "  2. 全部验证通过后删除旧密钥备份（它仍能解开旧备份里的密文），例如 shred -u <备份路径>。\n",
    );
    out.push_str(
        "  3. 轮换主密钥不等于外部凭据已安全：请同时轮换 provider API Key、数据库口令、Webhook、\n",
    );
    out.push_str(
        "     registry 口令、证书私钥，撤销全部会话，并重置 TOTP/恢复码与管理员口令。\n\n",
    );
    out
}

#[cfg(unix)]
fn is_root() -> bool {
    // 与 core 的 config 同一写法：只为 geteuid 一个 syscall 引入 FFI。
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() == 0 }
}

/// 仅本机 root。非 Unix 构建（开发机）没有 root 概念，不做拦截；
/// 发布目标是 Linux，系统服务以 root 运行。
fn require_local_root(action: &str) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(unix)]
    {
        if !is_root() {
            return Err(format!("只有 root 可以在本机{action}").into());
        }
    }
    #[cfg(not(unix))]
    let _ = action;
    Ok(())
}

fn info(cfg: Config) -> Result<(), Box<dyn std::error::Error>> {
    let db = Db::open(&cfg.db_path())?;
    let users = db.user_count()?;
    let ver = env!("CARGO_PKG_VERSION");

    println!("ZaoBot v{ver}");
    println!("  数据目录  {}", cfg.data_dir.display());
    println!("  数据库    {}", cfg.db_path().display());
    println!("  监听      {}", cfg.addr());
    println!("  用户数    {users}");
    println!("  可信代理  {}", cfg.trusted_proxies.join(", "));
    if cfg.tls_enabled() {
        println!("  TLS       {}", tls_label(&cfg));
    }
    println!("  访问地址  {}", access_url(&cfg));
    Ok(())
}

/// 每 60 秒清一次过期的登录失败记录。与 scheduler、sampler 并排起。
fn spawn_login_sweep(state: AppState) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            state.guard.sweep();
            // 运行结束后条目保留 10 分钟；这趟清理在同一节拍里把过期的收掉。
            state.hub.sweep(std::time::Instant::now());
        }
    });
}

fn print_banner(cfg: &Config, bootstrap: &Option<(String, String)>) {
    let line = "─".repeat(52);
    println!();
    println!("{line}");
    println!("  ZaoBot v{} 已启动", env!("CARGO_PKG_VERSION"));
    println!("  访问地址  {}", access_url(cfg));
    println!("  数据目录  {}", cfg.data_dir.display());
    if cfg.tls_enabled() {
        println!(
            "  TLS       {}（自签证书的浏览器告警属正常）",
            tls_label(cfg)
        );
    }

    if let Some((user, pw)) = bootstrap {
        println!();
        println!("  ┌─ 初始管理员 ─────────────────────────────");
        println!("  │ 账号  {user}");
        println!("  │ 密码  {pw}");
        println!("  └──────────────────────────────────────────");
        println!("  这串密码只显示这一次，登录后请立即修改。");
    }
    println!("{line}");
    println!();
}

/// 0.0.0.0 监听时给一个可点的地址。
/// 不真正发包，只让内核查路由表，所以离线环境会失败。
fn access_url(cfg: &Config) -> String {
    let scheme = if cfg.tls_enabled() { "https" } else { "http" };
    if cfg.bind == "0.0.0.0" || cfg.bind == "::" {
        match local_ip() {
            Some(ip) => format!("{scheme}://{ip}:{}", cfg.port),
            None => format!("{scheme}://<本机IP>:{}", cfg.port),
        }
    } else {
        format!("{scheme}://{}:{}", cfg.bind, cfg.port)
    }
}

fn tls_label(cfg: &Config) -> String {
    match &cfg.tls {
        zaobot_core::config::TlsConfig::Off => "关闭".into(),
        zaobot_core::config::TlsConfig::SelfSigned => "自签".into(),
        zaobot_core::config::TlsConfig::Files { cert, .. } => format!("文件 {}", cert.display()),
    }
}

fn local_ip() -> Option<IpAddr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c().await.expect("无法监听 Ctrl+C");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("无法监听 SIGTERM")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("收到退出信号，正在关闭");
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_core::db::{AlertRuleRow, DbConnectionRow, DockerRegistryRow};
    use zaobot_core::model::ProviderRow;
    use zaobot_tools::{CmdOutput, MockRunner};

    /// 首次启动创建的 admin 必须是管理员（ADR-070），且只创建一次。
    #[test]
    fn bootstrap_admin_is_marked_admin_and_only_runs_once() {
        let data = access_temp_dir("bootstrap-admin");
        let cfg = Config::default().resolved(Some(data.clone()));
        cfg.ensure_dirs().unwrap();
        let db = Db::open(&cfg.db_path()).unwrap();

        let (username, password) = bootstrap_admin(&db).unwrap().expect("空库必须创建管理员");
        assert_eq!(username, "admin");
        let (user, hash) = db.find_user("admin").unwrap().unwrap();
        assert!(user.must_change_password, "初始管理员首次登录必须改密");
        assert!(zaobot_core::auth::verify_password(&password, &hash));
        let bots = db.list_bots(user.id).unwrap();
        assert_eq!(bots.len(), 1, "单 Bot 模式只有默认 Bot");
        assert_eq!(bots[0].id, zaobot_core::db::default_bot_id(user.id));

        // 已有用户时不重建、不换密码。
        assert!(bootstrap_admin(&db).unwrap().is_none());
        let (again, _) = db.find_user("admin").unwrap().unwrap();
        assert_eq!(again.id, user.id);
        assert_eq!(db.user_count().unwrap(), 1);

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn passwd_reset_totp_parses_and_defaults_to_admin() {
        let cli = Cli::try_parse_from(["zaobot", "passwd", "--reset-totp"]).unwrap();
        match cli.cmd {
            Some(Cmd::Passwd {
                user,
                password,
                reset_totp,
            }) => {
                assert_eq!(user, "admin");
                assert!(password.is_none());
                assert!(reset_totp, "必须进入重置 TOTP 分支");
            }
            _ => panic!("应当解析为 passwd 子命令"),
        }

        let cli =
            Cli::try_parse_from(["zaobot", "passwd", "--reset-totp", "--user", "bob"]).unwrap();
        match cli.cmd {
            Some(Cmd::Passwd {
                user, reset_totp, ..
            }) => {
                assert_eq!(user, "bob");
                assert!(reset_totp);
            }
            _ => panic!("应当解析为 passwd 子命令"),
        }
    }

    #[test]
    fn reset_totp_conflicts_with_password() {
        let parsed = Cli::try_parse_from([
            "zaobot",
            "passwd",
            "--reset-totp",
            "--password",
            "New-Password-123",
        ]);
        assert!(parsed.is_err(), "重置 TOTP 不应同时改密码");
    }

    #[test]
    fn reset_totp_disables_and_audits_without_secret() {
        let db = Db::open_memory().unwrap();
        let uid = db.create_user("admin", "hash-before", false).unwrap();
        db.set_totp_secret(uid, "enc-secret-should-not-appear")
            .unwrap();
        db.enable_totp(uid, &["recovery-hash-should-not-appear".into()])
            .unwrap();

        reset_totp_on(&db, "admin").unwrap();

        let st = db.totp_state(uid).unwrap().unwrap();
        assert!(!st.enabled);
        assert!(st.secret_enc.is_none());
        assert!(st.recovery_hashes.is_empty());

        let rows = db.recent_audit(10).unwrap();
        let entry = rows
            .iter()
            .find(|r| r.action == "totp_reset")
            .expect("必须写 totp_reset 审计");
        assert_eq!(entry.username.as_deref(), Some("admin"));
        assert_eq!(entry.ip.as_deref(), Some("local"), "来源标记为本机");
        let detail = entry.detail.as_deref().unwrap_or_default();
        assert!(detail.contains("actor=cli"), "{detail}");
        assert!(
            !detail.contains("enc-secret-should-not-appear"),
            "审计不能带密钥：{detail}"
        );
        assert!(
            !detail.contains("recovery-hash-should-not-appear"),
            "审计不能带恢复码：{detail}"
        );
    }

    #[test]
    fn reset_totp_keeps_password_and_sessions() {
        let db = Db::open_memory().unwrap();
        let uid = db.create_user("admin", "hash-before", false).unwrap();
        db.create_session(uid, &"a".repeat(64), 3600, None, None)
            .unwrap();
        db.set_totp_secret(uid, "enc").unwrap();
        db.enable_totp(uid, &[]).unwrap();

        reset_totp_on(&db, "admin").unwrap();

        let (_, hash) = db.find_user("admin").unwrap().unwrap();
        assert_eq!(hash, "hash-before", "reset-totp 不能改密码");
        assert_eq!(
            db.list_sessions(uid).unwrap().len(),
            1,
            "reset-totp 不动会话"
        );
        assert!(
            db.recent_audit(10)
                .unwrap()
                .iter()
                .all(|r| r.action != "password_reset")
        );
    }

    #[test]
    fn reset_totp_unknown_user_or_not_enabled_has_clear_error() {
        let db = Db::open_memory().unwrap();
        db.create_user("admin", "hash-before", false).unwrap();

        let err = reset_totp_on(&db, "ghost").unwrap_err().to_string();
        assert!(err.contains("不存在"), "{err}");

        let err = reset_totp_on(&db, "admin").unwrap_err().to_string();
        assert!(err.contains("未启用"), "{err}");
        // 失败不写审计。
        assert!(db.recent_audit(10).unwrap().is_empty());
    }

    // ── C3：备份加密 CLI ─────────────────────────────────────────────

    #[test]
    fn backup_always_encrypts_and_accepts_passphrase_file() {
        let cli = Cli::try_parse_from(["zaobot", "backup", "/tmp/b.tar.gz"]).unwrap();
        match cli.cmd {
            Some(Cmd::Backup {
                output,
                force,
                passphrase_file,
            }) => {
                assert_eq!(output, PathBuf::from("/tmp/b.tar.gz"));
                assert!(!force);
                assert!(passphrase_file.is_none());
            }
            _ => panic!("应当解析为 backup 子命令"),
        }

        let cli = Cli::try_parse_from([
            "zaobot",
            "backup",
            "/tmp/b.tar.gz",
            "--passphrase-file",
            "/root/zaobot.pass",
        ])
        .unwrap();
        match cli.cmd {
            Some(Cmd::Backup {
                passphrase_file, ..
            }) => {
                assert_eq!(
                    passphrase_file.as_deref(),
                    Some(std::path::Path::new("/root/zaobot.pass"))
                );
            }
            _ => panic!("应当解析为 backup 子命令"),
        }

        // 已移除的明文/显式加密开关不再被接受。
        assert!(Cli::try_parse_from(["zaobot", "backup", "/tmp/b.tar.gz", "--plaintext"]).is_err());
        assert!(Cli::try_parse_from(["zaobot", "backup", "/tmp/b.tar.gz", "--encrypt"]).is_err());
    }

    #[test]
    fn backup_rejects_removed_flags_and_argv_passphrase() {
        // 已移除的明文/显式加密开关。
        assert!(Cli::try_parse_from(["zaobot", "backup", "/tmp/b.tar.gz", "--plaintext"]).is_err());
        assert!(Cli::try_parse_from(["zaobot", "backup", "/tmp/b.tar.gz", "--encrypt"]).is_err());
        // 不提供 --passphrase（口令绝不进 argv）
        assert!(
            Cli::try_parse_from([
                "zaobot",
                "backup",
                "/tmp/b.tar.gz",
                "--passphrase",
                "secret"
            ])
            .is_err()
        );
        assert!(
            Cli::try_parse_from([
                "zaobot",
                "restore",
                "/tmp/b.tar.gz",
                "--passphrase",
                "secret",
            ])
            .is_err()
        );
    }

    #[test]
    fn restore_accepts_passphrase_file_and_has_no_encrypt_flag() {
        let cli = Cli::try_parse_from([
            "zaobot",
            "restore",
            "/tmp/b.tar.gz",
            "--passphrase-file",
            "/root/zaobot.pass",
        ])
        .unwrap();
        match cli.cmd {
            Some(Cmd::Restore {
                archive,
                passphrase_file,
            }) => {
                assert_eq!(archive, PathBuf::from("/tmp/b.tar.gz"));
                assert_eq!(
                    passphrase_file.as_deref(),
                    Some(std::path::Path::new("/root/zaobot.pass"))
                );
            }
            _ => panic!("应当解析为 restore 子命令"),
        }
        assert!(
            Cli::try_parse_from(["zaobot", "restore", "/tmp/b.tar.gz", "--encrypt"]).is_err(),
            "restore 自动识别，不接受 --encrypt"
        );
    }

    #[test]
    fn help_documents_encryption_rules_and_no_recovery() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let backup_help = cmd
            .find_subcommand_mut("backup")
            .unwrap()
            .render_long_help()
            .to_string();
        for want in [
            "口令丢失",
            "无法恢复",
            "0600",
            "--passphrase-file",
            "环境变量",
        ] {
            assert!(
                backup_help.contains(want),
                "backup help 缺少 `{want}`：{backup_help}"
            );
        }
        let restore_help = cmd
            .find_subcommand_mut("restore")
            .unwrap()
            .render_long_help()
            .to_string();
        for want in ["ZAOBOTENC", "--passphrase-file"] {
            assert!(
                restore_help.contains(want),
                "restore help 缺少 `{want}`：{restore_help}"
            );
        }
    }

    // ── R-27：主密钥轮换 CLI ─────────────────────────────────────────

    const CLI_PROVIDER_PLAIN: &str = "sk-cli-provider-should-not-leak";
    const CLI_TOTP_PLAIN: &str = "totp-cli-should-not-leak";
    const CLI_DB_PLAIN: &str = "db-cli-should-not-leak";
    const CLI_ALERT_PLAIN: &str = "https://hooks.example/cli-should-not-leak";
    const CLI_REGISTRY_PLAIN: &str = "registry-cli-should-not-leak";

    fn rekey_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-cli-rekey-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_backup(dir: &Path, name: &str, key: &MasterKey) -> PathBuf {
        let path = dir.join(name);
        key.write_to(&path).unwrap();
        path
    }

    /// 五类密文各一行，全部用 `key` 加密。
    fn seed_cli_rekey_db(db: &Db, key: &MasterKey) {
        db.upsert_provider(&ProviderRow {
            id: "p_cli_rekey".into(),
            name: "rekey provider".into(),
            protocol: "openai".into(),
            base_url: "https://api.example/v1".into(),
            model: "test-model".into(),
            api_key_enc: key.encrypt_str(CLI_PROVIDER_PLAIN).unwrap(),
            temperature: 0.2,
            max_tokens: None,
            timeout_secs: 120,
            extra_body: "{}".into(),
            extra_headers: "[]".into(),
            proxy: None,
            supports_tools: None,
            is_default: false,
            created_at: 1,
        })
        .unwrap();

        let uid = db.create_user("rekey-user", "hash", false).unwrap();
        db.set_totp_secret(uid, &hex::encode(key.encrypt_str(CLI_TOTP_PLAIN).unwrap()))
            .unwrap();

        db.upsert_db_connection(&DbConnectionRow {
            id: "d_cli_rekey".into(),
            engine: "mysql".into(),
            name: "rekey db".into(),
            socket: None,
            host: "127.0.0.1".into(),
            port: 3306,
            username: "root".into(),
            password_enc: Some(hex::encode(key.encrypt_str(CLI_DB_PLAIN).unwrap())),
            created_at: 10,
            origin: "manual".into(),
            app_instance: None,
        })
        .unwrap();

        db.insert_alert_rule(&AlertRuleRow {
            id: "a_cli_rekey".into(),
            name: "rekey alert".into(),
            metric: "cpu".into(),
            op: "gt".into(),
            threshold: 80.0,
            duration_min: 5,
            aggregate: "avg".into(),
            channel: "webhook".into(),
            target_enc: Some(hex::encode(key.encrypt_str(CLI_ALERT_PLAIN).unwrap())),
            enabled: true,
            state: "ok".into(),
            pending_since: None,
            firing_since: None,
            last_notified_at: None,
            last_resolved_at: None,
            created_at: 1_000,
        })
        .unwrap();

        db.upsert_docker_registry(&DockerRegistryRow {
            id: "reg_cli_rekey".into(),
            host: "ghcr.io".into(),
            username: "deploy".into(),
            password_enc: hex::encode(key.encrypt_str(CLI_REGISTRY_PLAIN).unwrap()),
            created_at: 1_000,
            updated_at: 1_000,
        })
        .unwrap();
    }

    #[test]
    fn rekey_parses_only_with_backup_and_confirm() {
        let cli = Cli::try_parse_from([
            "zaobot",
            "rekey",
            "--old-key-backup",
            "/root/zaobot-master.key.pre-rekey",
            "--confirm",
            "rekey",
        ])
        .unwrap();
        match cli.cmd {
            Some(Cmd::Rekey {
                old_key_backup,
                confirm,
            }) => {
                assert_eq!(
                    old_key_backup,
                    PathBuf::from("/root/zaobot-master.key.pre-rekey")
                );
                assert_eq!(confirm, "rekey");
            }
            _ => panic!("应当解析为 rekey 子命令"),
        }

        assert!(
            Cli::try_parse_from(["zaobot", "rekey", "--confirm", "rekey"]).is_err(),
            "缺少 --old-key-backup 必须报错"
        );
        assert!(
            Cli::try_parse_from(["zaobot", "rekey", "--old-key-backup", "/root/k"]).is_err(),
            "缺少 --confirm 必须报错"
        );
    }

    #[test]
    fn rekey_rejects_wrong_confirm_before_touching_anything() {
        let data = rekey_temp_dir("confirm");
        let cfg = Config::default().resolved(Some(data.clone()));
        let err = rekey(&cfg, Path::new("/nonexistent/old.key"), "yes")
            .unwrap_err()
            .to_string();
        assert!(err.contains("--confirm rekey"), "{err}");
        assert!(!cfg.db_path().exists(), "确认词错误时不能创建数据库");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn rekey_refuses_uninitialized_data_dir_without_creating_database() {
        let data = rekey_temp_dir("empty-data");
        let files = rekey_temp_dir("empty-files");
        let key = MasterKey::ephemeral().unwrap();
        let backup = write_backup(&files, "old.key", &key);

        let cfg = Config::default().resolved(Some(data.clone()));
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("主密钥文件不存在"), "{err}");
        assert!(!cfg.db_path().exists(), "轮换失败不能创建空库");

        let missing = data.join("no-such-dir");
        let cfg = Config::default().resolved(Some(missing));
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("数据目录不存在"), "{err}");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn rekey_rotates_database_and_master_key_without_printing_secrets() {
        let data = rekey_temp_dir("roundtrip-data");
        let files = rekey_temp_dir("roundtrip-files");
        let old = MasterKey::ephemeral().unwrap();
        old.write_to(&data.join("master.key")).unwrap();
        {
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            seed_cli_rekey_db(&db, &old);
        }
        let backup = write_backup(&files, "master.key.pre", &old);

        let cfg = Config::default().resolved(Some(data.clone()));
        let report = rekey_data_dir(&cfg, &backup).unwrap();
        assert_eq!(report.providers, 1);
        assert_eq!(report.users, 1);
        assert_eq!(report.db_connections, 1);
        assert_eq!(report.alert_rules, 1);
        assert_eq!(report.docker_registries, 1);
        assert_eq!(report.total(), 5);

        // master.key 已原子替换；新 key 能解五类密文，旧 key 不能。
        let new = MasterKey::read(&cfg.key_path()).unwrap();
        assert_ne!(new.export_raw(), old.export_raw());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(cfg.key_path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "轮换后的 master.key 必须 0600");
        }
        let db = Db::open(&cfg.db_path()).unwrap();

        let p = db.get_provider("p_cli_rekey").unwrap().unwrap();
        assert_eq!(new.decrypt_str(&p.api_key_enc).unwrap(), CLI_PROVIDER_PLAIN);
        assert!(old.decrypt_str(&p.api_key_enc).is_err());

        let uid = db.find_user("rekey-user").unwrap().unwrap().0.id;
        let st = db.totp_state(uid).unwrap().unwrap();
        assert_eq!(
            new.decrypt_str(&hex::decode(st.secret_enc.unwrap()).unwrap())
                .unwrap(),
            CLI_TOTP_PLAIN
        );

        let c = db.get_db_connection("d_cli_rekey").unwrap().unwrap();
        assert_eq!(
            new.decrypt_str(&hex::decode(c.password_enc.unwrap()).unwrap())
                .unwrap(),
            CLI_DB_PLAIN
        );

        let r = db.get_alert_rule("a_cli_rekey").unwrap().unwrap();
        assert_eq!(
            new.decrypt_str(&hex::decode(r.target_enc.unwrap()).unwrap())
                .unwrap(),
            CLI_ALERT_PLAIN
        );

        let reg = db.get_docker_registry("reg_cli_rekey").unwrap().unwrap();
        assert_eq!(
            new.decrypt_str(&hex::decode(reg.password_enc).unwrap())
                .unwrap(),
            CLI_REGISTRY_PLAIN
        );
        assert!(
            old.decrypt_str(
                &hex::decode(
                    db.get_docker_registry("reg_cli_rekey")
                        .unwrap()
                        .unwrap()
                        .password_enc
                )
                .unwrap()
            )
            .is_err(),
            "旧 key 不能解开 registry 新密文"
        );

        // 旧 key 备份原样保留（仅用于回滚），提示里要求验证后删除。
        assert_eq!(std::fs::read(&backup).unwrap(), old.export_raw().as_slice());
        assert!(
            !data.join(REKEY_MARKER).exists(),
            "成功写完新 key 后必须删除 rekey.pending"
        );
        let out = render_rekey(&report, &backup);
        let new_hex = hex::encode(new.export_raw());
        let old_hex = hex::encode(old.export_raw());
        for secret in [
            new_hex.as_str(),
            old_hex.as_str(),
            CLI_PROVIDER_PLAIN,
            CLI_TOTP_PLAIN,
            CLI_DB_PLAIN,
            CLI_ALERT_PLAIN,
            CLI_REGISTRY_PLAIN,
        ] {
            assert!(!out.contains(secret), "输出不能含密钥/明文：{out}");
        }
        assert!(out.contains("主密钥轮换完成"));
        assert!(
            out.contains("docker_registries 1"),
            "输出必须列出 registry 计数：{out}"
        );
        assert!(out.contains("验证"));
        assert!(out.contains("删除旧密钥备份"));
        assert!(out.contains("撤销全部会话"));

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn rekey_wrong_backup_keeps_master_key_and_database_untouched() {
        let data = rekey_temp_dir("wrong-data");
        let files = rekey_temp_dir("wrong-files");
        let real = MasterKey::ephemeral().unwrap();
        let wrong = MasterKey::ephemeral().unwrap();
        real.write_to(&data.join("master.key")).unwrap();
        let stored_before = {
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            seed_cli_rekey_db(&db, &real);
            db.get_provider("p_cli_rekey").unwrap().unwrap().api_key_enc
        };
        let backup = write_backup(&files, "wrong.key", &wrong);

        let cfg = Config::default().resolved(Some(data.clone()));
        let key_before = std::fs::read(cfg.key_path()).unwrap();
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("不一致"), "{err}");
        assert!(err.contains("拒绝轮换"), "{err}");
        assert!(
            err.contains("即使没有任何密文行"),
            "0 行密文也必须拒绝错误旧 key：{err}"
        );
        for plain in [
            CLI_PROVIDER_PLAIN,
            CLI_TOTP_PLAIN,
            CLI_DB_PLAIN,
            CLI_ALERT_PLAIN,
            CLI_REGISTRY_PLAIN,
        ] {
            assert!(!err.contains(plain), "错误信息不能含明文：{err}");
        }

        // 密文本身也不能出现在错误里。
        assert!(
            !err.contains(&hex::encode(&stored_before)),
            "错误信息不能含密文：{err}"
        );
        // 比对失败发生在写标记/开事务之前：不能留下崩溃标记。
        assert!(
            !data.join(REKEY_MARKER).exists(),
            "旧 key 不一致时不能创建 rekey.pending"
        );

        // master.key 与数据库密文都没变；真实旧 key 仍能解开。
        assert_eq!(
            std::fs::read(cfg.key_path()).unwrap(),
            key_before,
            "失败时 master.key 必须保持原样"
        );
        let db = Db::open(&cfg.db_path()).unwrap();
        let p = db.get_provider("p_cli_rekey").unwrap().unwrap();
        assert_eq!(p.api_key_enc, stored_before, "失败时数据库密文必须保持原样");
        assert_eq!(
            real.decrypt_str(&p.api_key_enc).unwrap(),
            CLI_PROVIDER_PLAIN
        );
        assert!(wrong.decrypt_str(&p.api_key_enc).is_err());

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn rekey_rejects_wrong_backup_even_with_zero_ciphertext_rows() {
        let data = rekey_temp_dir("zero-rows-data");
        let files = rekey_temp_dir("zero-rows-files");
        let real = MasterKey::ephemeral().unwrap();
        let wrong = MasterKey::ephemeral().unwrap();
        real.write_to(&data.join("master.key")).unwrap();
        {
            // 只有用户，没有任何密文行：错误的 32B 旧 key 也不能“成功”。
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            db.create_user("zero-rows-user", "hash-before", false)
                .unwrap();
        }
        let backup = write_backup(&files, "wrong.key", &wrong);

        let cfg = Config::default().resolved(Some(data.clone()));
        let key_before = std::fs::read(cfg.key_path()).unwrap();
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("不一致"), "{err}");
        assert!(err.contains("拒绝轮换"), "{err}");

        assert_eq!(
            std::fs::read(cfg.key_path()).unwrap(),
            key_before,
            "0 行密文时错误的旧 key 也不能替换 master.key"
        );
        assert!(!data.join(REKEY_MARKER).exists());
        let db = Db::open(&cfg.db_path()).unwrap();
        assert_eq!(
            db.find_user("zero-rows-user").unwrap().unwrap().1,
            "hash-before",
            "数据库不能被错误旧 key 改动"
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn rekey_keeps_marker_when_reencryption_fails() {
        let data = rekey_temp_dir("marker-fail-data");
        let files = rekey_temp_dir("marker-fail-files");
        let old = MasterKey::ephemeral().unwrap();
        old.write_to(&data.join("master.key")).unwrap();
        let db_path = data.join("zaobot.db");
        {
            let db = Db::open(&db_path).unwrap();
            seed_cli_rekey_db(&db, &old);
        }
        // 弄坏一行密文，让重加密事务必然失败并回滚。
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE providers SET api_key_enc = ?1 WHERE id = 'p_cli_rekey'",
                rusqlite::params![vec![0u8; 8]],
            )
            .unwrap();
        }
        let backup = write_backup(&files, "old.key", &old);

        let cfg = Config::default().resolved(Some(data.clone()));
        let key_before = std::fs::read(cfg.key_path()).unwrap();
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("providers.api_key_enc"), "{err}");
        assert!(err.contains("回滚"), "{err}");
        assert!(err.contains("标记"), "{err}");
        assert!(err.contains("保留"), "{err}");

        let marker = data.join(REKEY_MARKER);
        assert!(marker.is_file(), "失败时 rekey.pending 必须保留");
        let body = std::fs::read_to_string(&marker).unwrap();
        assert!(body.contains("phase=before-reencrypt"), "{body}");
        assert!(body.contains("started_unix_seconds="), "{body}");
        let old_hex = hex::encode(old.export_raw());
        assert!(!body.contains(&old_hex), "标记不能含密钥：{body}");
        assert_eq!(
            std::fs::read(cfg.key_path()).unwrap(),
            key_before,
            "重加密失败时 master.key 不变"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&marker).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "rekey.pending 必须 0600");
        }

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn rekey_refuses_existing_pending_marker() {
        let data = rekey_temp_dir("marker-existing-data");
        let files = rekey_temp_dir("marker-existing-files");
        let old = MasterKey::ephemeral().unwrap();
        old.write_to(&data.join("master.key")).unwrap();
        {
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            seed_cli_rekey_db(&db, &old);
        }
        let backup = write_backup(&files, "old.key", &old);
        let marker = data.join(REKEY_MARKER);
        std::fs::write(&marker, b"phase=crashed\n").unwrap();

        let cfg = Config::default().resolved(Some(data.clone()));
        let key_before = std::fs::read(cfg.key_path()).unwrap();
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("未完成轮换标记"), "{err}");
        assert!(err.contains("不要启动面板"), "{err}");
        assert_eq!(std::fs::read(cfg.key_path()).unwrap(), key_before);
        assert!(marker.is_file(), "拒绝时不能删除已有标记");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[test]
    fn rekey_handles_empty_secrets_and_still_rotates_master_key() {
        let data = rekey_temp_dir("empty-secrets-data");
        let files = rekey_temp_dir("empty-secrets-files");
        let old = MasterKey::ephemeral().unwrap();
        old.write_to(&data.join("master.key")).unwrap();
        {
            let db = Db::open(&data.join("zaobot.db")).unwrap();
            db.create_user("u", "hash", false).unwrap();
        }
        let backup = write_backup(&files, "old.key", &old);

        let cfg = Config::default().resolved(Some(data.clone()));
        let report = rekey_data_dir(&cfg, &backup).unwrap();
        assert_eq!(report, RekeyReport::default());
        assert_eq!(report.total(), 0);

        let new = MasterKey::read(&cfg.key_path()).unwrap();
        assert_ne!(new.export_raw(), old.export_raw(), "空库也要换新密钥");
        assert!(
            !data.join(REKEY_MARKER).exists(),
            "成功路径必须删除 rekey.pending"
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[cfg(unix)]
    #[test]
    fn rekey_validates_old_key_backup_permissions_path_and_type() {
        use std::os::unix::fs::PermissionsExt;

        let data = rekey_temp_dir("validate-data");
        let files = rekey_temp_dir("validate-files");
        let key = MasterKey::ephemeral().unwrap();
        let good = write_backup(&files, "good.key", &key);
        assert!(read_old_key_backup(&good, &data).is_ok(), "0600 副本应通过");

        // 权限必须恰好 0600：0400、0644、0700 都拒绝。
        for mode in [0o400, 0o644, 0o700] {
            std::fs::set_permissions(&good, std::fs::Permissions::from_mode(mode)).unwrap();
            let err = read_old_key_backup(&good, &data).unwrap_err().to_string();
            assert!(
                err.contains("恰好是 0600"),
                "权限 {mode:o} 必须被拒绝：{err}"
            );
        }
        std::fs::set_permissions(&good, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            read_old_key_backup(&good, &data).is_ok(),
            "恰好 0600 的副本应通过"
        );

        // 数据目录内 → 拒绝（会和数据一起被打包）。
        let inside = data.join("master.key");
        key.write_to(&inside).unwrap();
        let err = read_old_key_backup(&inside, &data).unwrap_err().to_string();
        assert!(err.contains("数据目录内"), "{err}");

        // 符号链接 → 拒绝。
        let link = files.join("link.key");
        std::os::unix::fs::symlink(&good, &link).unwrap();
        let err = read_old_key_backup(&link, &data).unwrap_err().to_string();
        assert!(err.contains("符号链接"), "{err}");

        // 目录 → 拒绝。
        let err = read_old_key_backup(&files, &data).unwrap_err().to_string();
        assert!(err.contains("普通文件"), "{err}");

        // 长度不对 → 拒绝，且错误里没有文件内容。
        let short = files.join("short.key");
        std::fs::write(&short, b"0123456789").unwrap();
        std::fs::set_permissions(&short, std::fs::Permissions::from_mode(0o600)).unwrap();
        let err = read_old_key_backup(&short, &data).unwrap_err().to_string();
        assert!(err.contains("32 字节"), "{err}");
        assert!(!err.contains("0123456789"), "{err}");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[cfg(unix)]
    #[test]
    fn rekey_refuses_while_zaobot_is_running() {
        let data = rekey_temp_dir("locked-data");
        let files = rekey_temp_dir("locked-files");
        let old = MasterKey::ephemeral().unwrap();
        old.write_to(&data.join("master.key")).unwrap();
        drop(Db::open(&data.join("zaobot.db")).unwrap());
        let backup = write_backup(&files, "old.key", &old);

        let cfg = Config::default().resolved(Some(data.clone()));
        let _running = zaobot_core::lock::DataDirLock::acquire(&data).unwrap();
        let err = rekey_data_dir(&cfg, &backup).unwrap_err().to_string();
        assert!(err.contains("正被另一个面板进程使用"), "{err}");
        assert_eq!(
            std::fs::read(cfg.key_path()).unwrap(),
            old.export_raw().as_slice(),
            "拒绝时 master.key 不能变"
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&files);
    }

    #[cfg(unix)]
    #[test]
    fn rekey_command_refuses_non_root() {
        if is_root() {
            return;
        }
        let cfg = Config::default();
        let err = rekey(&cfg, Path::new("/nonexistent/old.key"), "rekey")
            .unwrap_err()
            .to_string();
        assert!(err.contains("只有 root"), "{err}");
        assert!(err.contains("轮换主密钥"), "{err}");
    }

    // ── M4：启动拒绝未完成的轮换标记 ────────────────────────────────

    #[test]
    fn serve_refuses_when_a_rekey_marker_is_left_behind() {
        let data = rekey_temp_dir("serve-marker");
        // 没有标记 → 放行。
        assert!(refuse_if_rekey_pending(&data).is_ok());

        std::fs::write(data.join(REKEY_MARKER), b"phase=before-reencrypt\n").unwrap();
        let err = refuse_if_rekey_pending(&data).unwrap_err().to_string();
        assert!(err.contains("轮换"), "{err}");
        assert!(err.contains(REKEY_MARKER), "文案要指明标记文件：{err}");
        assert!(err.contains("不要启动面板"), "{err}");
        assert!(data.join(REKEY_MARKER).exists(), "拒绝启动不能顺手删标记");

        // 删掉标记后恢复放行。
        std::fs::remove_file(data.join(REKEY_MARKER)).unwrap();
        assert!(refuse_if_rekey_pending(&data).is_ok());

        let _ = std::fs::remove_dir_all(&data);
    }

    // ── C2-02：防火墙自动回滚 CLI ────────────────────────────────────

    fn fw_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-cli-fw-revert-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn firewall_revert_parses_id_and_requires_it() {
        let cli = Cli::try_parse_from(["zaobot", "firewall-revert", "0193b2c4d5e6f708"]).unwrap();
        match cli.cmd {
            Some(Cmd::FirewallRevert { id }) => assert_eq!(id, "0193b2c4d5e6f708"),
            _ => panic!("应当解析为 firewall-revert 子命令"),
        }
        assert!(
            Cli::try_parse_from(["zaobot", "firewall-revert"]).is_err(),
            "缺少 id 必须报错"
        );
    }

    #[tokio::test]
    async fn firewall_revert_missing_record_is_ok_and_creates_no_database() {
        let data = fw_temp_dir("missing");
        let cfg = Config::default().resolved(Some(data.clone()));
        firewall_revert(cfg.clone(), "0123456789abcdef".to_string())
            .await
            .unwrap();
        assert!(!cfg.db_path().exists(), "记录不存在时不能初始化数据库");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn firewall_revert_bad_record_is_an_error_and_bump_failure_is_tolerated() {
        let data = fw_temp_dir("bad-json");
        let cfg = Config::default().resolved(Some(data.clone()));
        let id = "0123456789abcdef";
        let path = zaobot_playbook::firewall_pending::record_path(&data, id).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{not json").unwrap();

        let err = firewall_revert(cfg.clone(), id.to_string())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("无法读取"), "{err}");
        // bump_attempts 读的是同一条坏记录，所以它也会失败——失败被容忍，
        // 记录原样留在盘上，维护循环下一轮还会再试。
        assert!(path.exists(), "坏记录不能被静默删除");
        assert!(!cfg.db_path().exists(), "坏记录分支不打开数据库");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn firewall_revert_action_failure_bumps_attempts_and_errors() {
        let data = fw_temp_dir("not-invertible");
        let cfg = Config::default().resolved(Some(data.clone()));
        let id = "abcdef0123456789";
        let rec = zaobot_playbook::firewall_pending::PendingRevert {
            version: zaobot_playbook::firewall_pending::RECORD_VERSION,
            id: id.into(),
            unit: zaobot_playbook::firewall_pending::unit_name(id).unwrap(),
            manager: "ufw".into(),
            trigger: "firewall_deny".into(),
            // allow 没有逆向操作：动作层会在执行任何外部命令之前拒绝。
            forward: zaobot_playbook::firewall_pending::RevertOp::FirewallRule {
                operation: "allow".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
            inverse: zaobot_playbook::firewall_pending::RevertOp::FirewallRule {
                operation: "allow".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
            created_at: 1,
            deadline_at: 2,
            attempts: 0,
            username: "admin".into(),
        };
        zaobot_playbook::firewall_pending::write_record(&data, &rec).unwrap();

        let err = firewall_revert(cfg.clone(), id.to_string())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("失败"), "{err}");
        let after = zaobot_playbook::firewall_pending::read_record(
            &zaobot_playbook::firewall_pending::record_path(&data, id).unwrap(),
        )
        .unwrap();
        assert_eq!(after.attempts, 1, "执行失败必须把重试次数 +1");
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 回滚必须能在面板正持有数据目录锁时完成（定时器触发时没人能解锁）。
    #[cfg(unix)]
    #[tokio::test]
    async fn firewall_revert_does_not_take_the_data_dir_lock() {
        let data = fw_temp_dir("locked");
        let cfg = Config::default().resolved(Some(data.clone()));
        cfg.ensure_dirs().unwrap();
        let _lock = zaobot_core::lock::DataDirLock::acquire(&data).unwrap();
        firewall_revert(cfg, "0123456789abcdef".to_string())
            .await
            .unwrap();
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn firewall_revert_rejects_invalid_id_without_touching_files() {
        let data = fw_temp_dir("bad-id");
        let cfg = Config::default().resolved(Some(data.clone()));
        let err = firewall_revert(cfg.clone(), "../etc".to_string())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ID 不合法"), "{err}");
        assert!(!cfg.db_path().exists(), "非法 id 不能创建数据库");
        assert!(!cfg.key_path().exists(), "非法 id 不能创建主密钥");
        assert!(
            !zaobot_playbook::firewall_pending::pending_dir(&data).exists(),
            "非法 id 不能创建待回滚目录"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    // ── ADR-057：SSH 访问变更自动回滚 CLI ────────────────────────────

    fn access_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-cli-access-revert-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn access_record(
        id: &str,
        created_at: i64,
    ) -> zaobot_playbook::access_pending::AccessRevertRecord {
        use zaobot_playbook::access_pending as ap;
        ap::AccessRevertRecord {
            version: ap::RECORD_VERSION,
            id: id.into(),
            unit: ap::unit_name(id).unwrap(),
            trigger: ap::TRIGGER_SSH_HARDEN.into(),
            created_at,
            deadline_at: created_at + 600,
            attempts: 0,
            service: "ssh".into(),
            files: vec![ap::SnapshotFile {
                path: "/etc/ssh/sshd_config".into(),
                existed: false,
                snapshot_name: "sshd_config".into(),
            }],
        }
    }

    fn access_runner(
        mock: &std::sync::Arc<MockRunner>,
    ) -> std::sync::Arc<dyn zaobot_tools::CommandRunner> {
        mock.clone()
    }

    #[test]
    fn access_revert_parses_id_and_requires_it() {
        let cli = Cli::try_parse_from(["zaobot", "access-revert", "0193b2c4d5e6f708"]).unwrap();
        match cli.cmd {
            Some(Cmd::AccessRevert { id }) => assert_eq!(id, "0193b2c4d5e6f708"),
            _ => panic!("应当解析为 access-revert 子命令"),
        }
        assert!(
            Cli::try_parse_from(["zaobot", "access-revert"]).is_err(),
            "缺少 id 必须报错"
        );
    }

    #[tokio::test]
    async fn access_revert_missing_record_is_ok_and_creates_no_database() {
        let data = access_temp_dir("missing");
        let cfg = Config::default().resolved(Some(data.clone()));
        let mock = std::sync::Arc::new(MockRunner::new());
        access_revert_with(
            &cfg,
            "0123456789abcdef",
            access_runner(&mock),
            Path::new("/"),
        )
        .await
        .unwrap();
        assert!(!cfg.db_path().exists(), "记录不存在时不能初始化数据库");
        assert!(mock.calls().is_empty(), "记录不存在时不查登录");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn access_revert_rejects_invalid_id_without_touching_files() {
        let data = access_temp_dir("bad-id");
        let cfg = Config::default().resolved(Some(data.clone()));
        let mock = std::sync::Arc::new(MockRunner::new());
        let err = access_revert_with(&cfg, "../etc", access_runner(&mock), Path::new("/"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ID 不合法"), "{err}");
        assert!(!cfg.db_path().exists());
        assert!(!zaobot_playbook::access_pending::pending_dir(&data).exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 面板在记录创建之后出现新会话 → 视为确认，保留配置、删记录、写审计。
    /// 面板已确认时不再查 journal。
    #[tokio::test]
    async fn access_revert_confirms_when_a_zaobot_session_is_newer() {
        use zaobot_playbook::access_pending;
        let data = access_temp_dir("zaobot-login");
        let cfg = Config::default().resolved(Some(data.clone()));
        let id = "0123456789abcdef";

        {
            let db = Db::open(&cfg.db_path()).unwrap();
            let uid = db.create_user("admin", "hash", false).unwrap();
            db.create_session(uid, &"a".repeat(64), 3600, None, None)
                .unwrap();
        }
        let created_at = zaobot_playbook::time::now_secs() - 10;
        let rec = access_record(id, created_at);
        access_pending::write_record(&data, &rec).unwrap();

        let mock = std::sync::Arc::new(MockRunner::new());
        access_revert_with(&cfg, id, access_runner(&mock), Path::new("/"))
            .await
            .unwrap();

        assert!(!access_pending::record_path(&data, id).unwrap().exists());
        assert!(
            !mock.calls().iter().any(|c| c.starts_with("journalctl")),
            "面板已确认时不必再查 SSH journal：{:?}",
            mock.calls()
        );
        let db = Db::open(&cfg.db_path()).unwrap();
        let actions: Vec<String> = db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .map(|e| e.action)
            .collect();
        assert!(
            actions.iter().any(|a| a == "access_revert_confirmed"),
            "{actions:?}"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 没有面板会话，但 journal 里有 `Accepted` 行 → 确认。
    #[tokio::test]
    async fn access_revert_confirms_when_ssh_journal_has_accepted() {
        use zaobot_playbook::access_pending;
        let data = access_temp_dir("ssh-login");
        let cfg = Config::default().resolved(Some(data.clone()));
        let id = "0123456789abcdef";
        access_pending::write_record(&data, &access_record(id, 1)).unwrap();

        let mock = std::sync::Arc::new(MockRunner::new().stub_ok(
            "journalctl",
            "Accepted publickey for root from 10.0.0.9 port 40000 ssh2\n",
        ));
        access_revert_with(&cfg, id, access_runner(&mock), Path::new("/"))
            .await
            .unwrap();

        assert!(!access_pending::record_path(&data, id).unwrap().exists());
        let calls = mock.calls();
        assert_eq!(calls.len(), 1, "确认路径只查 journal：{calls:?}");
        assert!(calls[0].starts_with("journalctl --no-pager -o cat --since @1"));
        assert!(calls[0].contains("-u ssh"));
        assert!(calls[0].contains("-u sshd"));

        let db = Db::open(&cfg.db_path()).unwrap();
        let actions: Vec<String> = db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .map(|e| e.action)
            .collect();
        assert!(
            actions.iter().any(|a| a == "access_revert_confirmed"),
            "{actions:?}"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 没有新登录 → 恢复快照、`sshd -t`、`systemctl reload <service>`，
    /// 然后删记录并写 `access_auto_revert` 审计。
    #[tokio::test]
    async fn access_revert_restores_snapshots_and_reloads_on_no_login() {
        use zaobot_playbook::access_pending;
        let data = access_temp_dir("restore-data");
        let cfg_root = access_temp_dir("restore-root");
        let cfg = Config::default().resolved(Some(data.clone()));
        let id = "0123456789abcdef";

        std::fs::create_dir_all(cfg_root.join("etc/ssh")).unwrap();
        let original = b"Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n";
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), original).unwrap();
        let files =
            access_pending::snapshot_files(&data, id, &cfg_root, access_pending::SSH_CONFIG_FILES)
                .unwrap();
        let mut rec = access_record(id, 1);
        rec.files = files;
        access_pending::write_record(&data, &rec).unwrap();
        // 模拟变更后的盘面。
        std::fs::write(cfg_root.join("etc/ssh/sshd_config"), b"Port 2222\n").unwrap();

        let mock = std::sync::Arc::new(
            MockRunner::new()
                .stub_ok("journalctl", "")
                .stub_ok("sshd", "")
                .stub_ok("systemctl", ""),
        );
        access_revert_with(&cfg, id, access_runner(&mock), &cfg_root)
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(cfg_root.join("etc/ssh/sshd_config")).unwrap(),
            original,
            "配置必须恢复成快照"
        );
        assert!(!access_pending::record_path(&data, id).unwrap().exists());
        assert!(!access_pending::snapshot_dir(&data, id).unwrap().exists());

        let calls = mock.calls();
        assert!(calls[0].starts_with("journalctl --no-pager -o cat --since @1"));
        assert_eq!(calls[1], "sshd -t", "固定 argv：{calls:?}");
        assert_eq!(calls[2], "systemctl reload ssh", "固定 argv：{calls:?}");

        let db = Db::open(&cfg.db_path()).unwrap();
        let actions: Vec<String> = db
            .recent_audit(10)
            .unwrap()
            .into_iter()
            .map(|e| e.action)
            .collect();
        assert!(
            actions.iter().any(|a| a == "access_auto_revert"),
            "{actions:?}"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }

    /// 恢复失败（sshd -t 不过）：记录留盘、次数 +1、退出错误。
    #[tokio::test]
    async fn access_revert_restore_failure_bumps_attempts_and_errors() {
        use zaobot_playbook::access_pending;
        let data = access_temp_dir("restore-fail");
        let cfg_root = access_temp_dir("restore-fail-root");
        let cfg = Config::default().resolved(Some(data.clone()));
        let id = "abcdef0123456789";
        access_pending::write_record(&data, &access_record(id, 1)).unwrap();

        let mock = std::sync::Arc::new(
            MockRunner::new()
                .stub_ok("journalctl", "")
                .stub("sshd", CmdOutput::fail(255, "bad config\n")),
        );
        let err = access_revert_with(&cfg, id, access_runner(&mock), &cfg_root)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("自动回滚 SSH 变更"), "{err}");

        let after =
            access_pending::read_record(&access_pending::record_path(&data, id).unwrap()).unwrap();
        assert_eq!(after.attempts, 1, "失败必须把重试次数 +1");
        assert!(
            !after
                .files
                .iter()
                .any(|f| cfg_root.join(f.path.trim_start_matches('/')).exists()),
            "existed=false 且不存在的文件不应被创建"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&cfg_root);
    }
}
