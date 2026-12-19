//! 剧本动作。
//!
//! **动作是枚举，不是命令字符串。** 这是本 crate 与「自动化脚本」的根本区别：
//! 剧本能编排的只有这里列出来的动作（M14-07 后 + B-01 的 site_write +
//! B-05 的应用商店 + B-06a 的运行时安装），加一件就要改代码、加测试、
//! 过一遍安全审查。用户拿不到 `sh -c`，所以剧本 YAML 泄露也不等于机器失守。
//!
//! 每个动作分两类：
//! - **读**：任何时候都直接执行，包括预演模式（预演要看到真实数字才有意义）
//! - **写**：预演模式下只产出命令行预览，不碰系统

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use zaobot_appstore::{
    catalog as app_catalog, manifest::ParamType as AppParamType, params as app_params,
    render as app_render,
};
use zaobot_dbadmin::{
    Client as DbClient, DbName, DbUser, Engine as DbEngine, GrantHost, Privilege, Secret,
    alter_password_plan, create_database_statement, create_user_plan, drop_database_statement,
    drop_user_statement, dump_command_line, grant_statement, restore_command_line,
    revoke_statement,
};
use zaobot_docker::parse::parse_containers;
use zaobot_docker::{ContainerName, ImageId, ImageRef, NetworkName, ProjectName, VolumeName};
use zaobot_sites::generate::{
    GenCtx, generate_probing_host, generate_with_php_sockets, parse_nginx_version,
};
use zaobot_sites::spec::{
    ContainerRef, Origin as SiteOrigin, PhpTarget, ProxyTarget, RedirectTarget, SiteKind, SiteSpec,
    parse_meta,
};
use zaobot_sites::validate::validate as validate_spec;
use zaobot_tools::{AbsPath, CmdOutput, CmdSpec, CommandRunner, UnitName};

use crate::access_pending;
use crate::engine::DbConnResolver;
use crate::f2b::{self, F2bRoot, Jail};
use crate::firewall_pending::{
    self, DEFAULT_REVERT_SECS, MAX_REVERT_SECS, MIN_REVERT_SECS, PendingRevert, RECORD_VERSION,
    RevertOp,
};
use crate::process_policy::{
    COMM_MAX, IdentityKey, PostCheck, ProcRoot, ProcessOp as PolicyProcessOp, ProtectionContext,
    classify, cmdline_empty, post_check, read_stat, renice, renice_target, send_signal,
    verify_identity,
};
use crate::runtimes::{
    self, DistroFamily, Options, OsRelease, RecipeStep, Runtime, StepCheck, StepRole,
};
use crate::service_policy::{ServiceUnit, classify as classify_service};
use crate::sshconf::{self, SshChanges, SshConfigRoot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    DirStat,
    FileStat,
    RequirePath,
    DiskFree,
    ServiceStatus,
    JournalTail,
    WaitActive,
    MkdirP,
    TarGz,
    PruneFiles,
    ServiceRestart,
    ServiceReload,
    /// 类型化服务动作：`systemctl <op> <unit>`，op 是封闭枚举。
    /// 六个内置剧本共用这一份实现；旧 `service_restart` / `service_reload`
    /// 保留名字兼容，内部也走这里。
    ServiceControl,
    /// 进程受控动作（M22-04）：terminate/kill 走 pidfd，renice 走 setpriority。
    /// op 封闭，pid/name/start_ticks/start_time/confirm 全部由动作层重判。
    ProcessControl,
    CertbotRenew,
    /// 用 certbot 的 webroot 模式为一个域名签发证书。
    CertbotIssue,
    DockerCtl,
    DockerRemove,
    FileWrite,
    /// 原子写 `.env`（固定 0600）；内容为空时跳过。报告与预演都不展示内容。
    EnvWrite,
    Symlink,
    Unlink,
    NginxTest,
    NginxReload,
    DockerStatus,
    DockerLogs,
    DockerPull,
    DockerPrune,
    ImageRemove,
    VolumeRemove,
    NetworkRemove,
    /// 创建一个 bridge 网络（固定 argv，卷/网络名先过 newtype）。
    NetworkCreate,
    /// 创建一个命名数据卷（固定 argv）。
    VolumeCreate,
    ComposeUp,
    ComposeDown,
    ComposePull,
    /// 只读：同名 compose 项目是不是面板自己的（ADR-015 决策三）。
    ComposeOwned,
    /// 只读：写盘前检查 compose 内容（C2b A 方案）。
    /// 预演也执行；失败时后续的 mkdir/file_write/docker 都不会发生。
    ComposeCheck,
    FileCopy,
    FirewallStatus,
    FirewallRule,
    FirewallToggle,
    SshStatus,
    SshHarden,
    SshPortSet,
    SshKeyAdd,
    SshKeyRemove,
    /// 终止一个当前登录的 SSH/终端会话；tty 白名单 + 执行前二次核对。
    SshSessionTerminate,
    F2bStatus,
    F2bApply,
    F2bUnban,
    F2bBan,
    /// 更新面板自有的 fail2ban 放行列表（ignoreip），并重写已启用的 zaobot jail。
    Fail2banTrustedIps,
    /// 幂等追加一行 `include <绝对路径>;` 到 ZaoBot 拥有的配置文件。
    IncludeEnsure,
    /// 删除一行 `include …;`（`include_ensure` 的回滚）。
    IncludeRemove,
    /// 把 `file_write` 写前备份拷回去；没有备份则删掉新文件。
    FileRestore,
    /// 按站点规格生成 nginx 配置并原子写入 sites-available。
    SiteWrite,
    /// 部署 / 重新部署一个内置 catalog 应用（ADR-025）。
    AppDeploy,
    /// 停止或彻底删除一个应用实例（引用检查 + 卷/目录清理）。
    AppDestroy,
    /// 启动一个已安装实例：复用现有 compose/.env，不重新渲染（B-07）。
    AppStart,
    /// 停止一个已安装实例的容器，保留容器与数据（B-07）。
    AppStop,
    /// 更新一个已安装实例：拉取当前固定 tag 并重建容器，不重写 compose/.env（B-08）。
    AppUpdate,
    /// 把块设备挂载到空目录；persist=true 时写 /etc/fstab 托管块。
    DiskMount,
    /// 卸载一个真实挂载点；remove_fstab=true 时删除对应 /etc/fstab 托管块。
    DiskUnmount,
    /// 先卸载旧挂载点再挂载到新挂载点；第二段失败时尝试恢复旧挂载。
    DiskRemount,
    /// 清理固定安全缓存：APT 下载缓存、7 天前 journal、Docker 悬空镜像/7 天前构建缓存。
    SystemCleanup,
    /// 按代码内置配方安装 Docker / PHP / Node / Nginx（ADR-025 §1.5）。
    RuntimeInstall,
    /// 卸载运行时：停止/禁用服务并移除包或托管目录，保留配置/数据。
    RuntimeRemove,
    /// 管理固定目录中的 PHP 扩展：install / enable / disable / remove（ADR-043）。
    PhpExtension,
    /// 在发行版仓库提供的版本之间切换 Nginx（Debian/Ubuntu）。
    NginxVersionSwitch,
    /// 只读：Docker、PHP-FPM、Node 托管版本与 Nginx 的状态。
    RuntimeStatus,
    /// 把站点配置与被引用片段打包成 tar.gz（M16-06）。
    SiteBackup,
    /// 从站点备份安全解压并覆盖配置（M16-06）。
    SiteRestore,
    /// 建库（MySQL / PostgreSQL）。
    DbCreate,
    /// 删库。
    DbDrop,
    /// 建用户。口令只经 stdin 语句。
    DbUserCreate,
    /// 改用户口令。口令只经 stdin 语句。
    DbUserPassword,
    /// 删用户。
    DbUserDrop,
    /// 授权。
    DbGrant,
    /// 撤权。
    DbRevoke,
    /// 导出：MySQL 用 `mysqldump -r`，PostgreSQL 用 `pg_dump -Fc -f`。
    DbDump,
    /// 恢复：MySQL 把备份经 stdin 喂给 `mysql <db>`；PostgreSQL 用
    /// `pg_restore -d <db>` 直接读文件。
    DbRestore,
    /// 确认保留一次待回滚的防火墙变更：停定时器、删记录（ADR-037）。
    FirewallRevertConfirm,
    /// 立即回滚一次待回滚的防火墙变更（ADR-037）。
    FirewallRevertNow,
}

/// (名字, 是否写操作)
const TABLE: &[(&str, bool)] = &[
    ("dir_stat", false),
    ("file_stat", false),
    ("require_path", false),
    ("disk_free", false),
    ("service_status", false),
    ("journal_tail", false),
    ("wait_active", false),
    ("mkdir_p", true),
    ("tar_gz", true),
    ("prune_files", true),
    ("service_restart", true),
    ("service_reload", true),
    ("service_control", true),
    ("process_control", true),
    ("certbot_renew", true),
    ("certbot_issue", true),
    ("docker_ctl", true),
    ("docker_remove", true),
    ("file_write", true),
    ("env_write", true),
    ("symlink", true),
    ("unlink", true),
    ("nginx_test", false),
    ("nginx_reload", true),
    ("docker_status", false),
    ("docker_logs", false),
    ("docker_pull", true),
    ("docker_prune", true),
    ("image_remove", true),
    ("volume_remove", true),
    ("network_remove", true),
    ("network_create", true),
    ("volume_create", true),
    ("compose_up", true),
    ("compose_down", true),
    ("compose_pull", true),
    ("compose_owned", false),
    ("compose_check", false),
    ("file_copy", true),
    ("firewall_status", false),
    ("firewall_rule", true),
    ("firewall_toggle", true),
    ("ssh_status", false),
    ("ssh_harden", true),
    ("ssh_port_set", true),
    ("ssh_key_add", true),
    ("ssh_key_remove", true),
    ("ssh_session_terminate", true),
    ("f2b_status", false),
    ("f2b_apply", true),
    ("f2b_unban", true),
    ("f2b_ban", true),
    ("fail2ban_trusted_ips", true),
    ("include_ensure", true),
    ("include_remove", true),
    ("file_restore", true),
    ("site_write", true),
    ("app_deploy", true),
    ("app_destroy", true),
    ("app_start", true),
    ("app_stop", true),
    ("app_update", true),
    ("disk_mount", true),
    ("disk_unmount", true),
    ("disk_remount", true),
    ("system_cleanup", true),
    ("runtime_install", true),
    ("runtime_remove", true),
    ("php_extension", true),
    ("nginx_version_switch", true),
    ("runtime_status", false),
    ("site_backup", true),
    ("site_restore", true),
    ("db_create", true),
    ("db_drop", true),
    ("db_user_create", true),
    ("db_user_password", true),
    ("db_user_drop", true),
    ("db_grant", true),
    ("db_revoke", true),
    ("db_dump", true),
    ("db_restore", true),
    ("firewall_revert_confirm", true),
    ("firewall_revert_now", true),
];

pub fn is_known_action(name: &str) -> bool {
    TABLE.iter().any(|(n, _)| *n == name)
}

/// 命中这些动作的剧本必须再输入当前密码（C2b）。
///
/// 这是清单的**第二层**来源：不依赖 YAML 的 `danger` / `reauth` 标记。
/// 内置剧本在 YAML 里也显式写 `reauth: true` 让意图可见，但自定义剧本
/// 只要用了列在这里的动作就自动 step-up，`reauth: false` 也不能降级。
///
/// 不包含：`file_write` / `file_restore`（WAF 等剧本需要 YAML opt-in）、
/// `docker_ctl`（启停只影响可用性）、`site_write`、`db_dump`。完整理由见
/// ADR-026。M22-02 起 `service_control` / `service_restart` / `service_reload`
/// 也在这里：服务动作可能切断管理入口或中断线上业务。
///
/// 也不包含 Docker 的单对象删除（`docker_remove` / `image_remove` /
/// `volume_remove` / `network_remove`）：对应内置剧本用 `danger: true` +
/// `confirm_only: true`，由前端键入对象名确认、不再输入当前密码。批量清理
/// `docker_prune` 仍在这里——它的 `unused_volumes` 范围会删除命名卷。
pub const ACTION_REAUTH: &[&str] = &[
    "firewall_rule",
    "firewall_toggle",
    "ssh_harden",
    "ssh_key_add",
    "ssh_key_remove",
    "ssh_port_set",
    "ssh_session_terminate",
    "f2b_apply",
    "f2b_ban",
    "f2b_unban",
    "fail2ban_trusted_ips",
    "db_drop",
    "db_grant",
    "db_restore",
    "db_user_drop",
    "db_user_password",
    "docker_prune",
    "compose_down",
    "app_destroy",
    "runtime_install",
    "runtime_remove",
    "php_extension",
    "nginx_version_switch",
    "certbot_issue",
    "certbot_renew",
    "service_control",
    "service_restart",
    "service_reload",
    "process_control",
    "disk_mount",
    "disk_unmount",
    "disk_remount",
    "system_cleanup",
    "firewall_revert_confirm",
    "firewall_revert_now",
];

/// 动作名（step 或 rollback）是否需要再认证。
pub fn action_requires_reauth(name: &str) -> bool {
    ACTION_REAUTH.contains(&name)
}

impl Action {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "dir_stat" => Action::DirStat,
            "file_stat" => Action::FileStat,
            "require_path" => Action::RequirePath,
            "disk_free" => Action::DiskFree,
            "service_status" => Action::ServiceStatus,
            "journal_tail" => Action::JournalTail,
            "wait_active" => Action::WaitActive,
            "mkdir_p" => Action::MkdirP,
            "tar_gz" => Action::TarGz,
            "prune_files" => Action::PruneFiles,
            "service_restart" => Action::ServiceRestart,
            "service_reload" => Action::ServiceReload,
            "service_control" => Action::ServiceControl,
            "process_control" => Action::ProcessControl,
            "certbot_renew" => Action::CertbotRenew,
            "certbot_issue" => Action::CertbotIssue,
            "docker_ctl" => Action::DockerCtl,
            "docker_remove" => Action::DockerRemove,
            "file_write" => Action::FileWrite,
            "env_write" => Action::EnvWrite,
            "symlink" => Action::Symlink,
            "unlink" => Action::Unlink,
            "nginx_test" => Action::NginxTest,
            "nginx_reload" => Action::NginxReload,
            "docker_status" => Action::DockerStatus,
            "docker_logs" => Action::DockerLogs,
            "docker_pull" => Action::DockerPull,
            "docker_prune" => Action::DockerPrune,
            "image_remove" => Action::ImageRemove,
            "volume_remove" => Action::VolumeRemove,
            "network_remove" => Action::NetworkRemove,
            "network_create" => Action::NetworkCreate,
            "volume_create" => Action::VolumeCreate,
            "compose_up" => Action::ComposeUp,
            "compose_down" => Action::ComposeDown,
            "compose_pull" => Action::ComposePull,
            "compose_owned" => Action::ComposeOwned,
            "compose_check" => Action::ComposeCheck,
            "file_copy" => Action::FileCopy,
            "firewall_status" => Action::FirewallStatus,
            "firewall_rule" => Action::FirewallRule,
            "firewall_toggle" => Action::FirewallToggle,
            "ssh_status" => Action::SshStatus,
            "ssh_harden" => Action::SshHarden,
            "ssh_port_set" => Action::SshPortSet,
            "ssh_key_add" => Action::SshKeyAdd,
            "ssh_key_remove" => Action::SshKeyRemove,
            "ssh_session_terminate" => Action::SshSessionTerminate,
            "f2b_status" => Action::F2bStatus,
            "f2b_apply" => Action::F2bApply,
            "f2b_unban" => Action::F2bUnban,
            "f2b_ban" => Action::F2bBan,
            "fail2ban_trusted_ips" => Action::Fail2banTrustedIps,
            "include_ensure" => Action::IncludeEnsure,
            "include_remove" => Action::IncludeRemove,
            "file_restore" => Action::FileRestore,
            "site_write" => Action::SiteWrite,
            "app_deploy" => Action::AppDeploy,
            "app_destroy" => Action::AppDestroy,
            "app_start" => Action::AppStart,
            "app_stop" => Action::AppStop,
            "app_update" => Action::AppUpdate,
            "disk_mount" => Action::DiskMount,
            "disk_unmount" => Action::DiskUnmount,
            "disk_remount" => Action::DiskRemount,
            "system_cleanup" => Action::SystemCleanup,
            "runtime_install" => Action::RuntimeInstall,
            "runtime_remove" => Action::RuntimeRemove,
            "php_extension" => Action::PhpExtension,
            "nginx_version_switch" => Action::NginxVersionSwitch,
            "runtime_status" => Action::RuntimeStatus,
            "site_backup" => Action::SiteBackup,
            "site_restore" => Action::SiteRestore,
            "db_create" => Action::DbCreate,
            "db_drop" => Action::DbDrop,
            "db_user_create" => Action::DbUserCreate,
            "db_user_password" => Action::DbUserPassword,
            "db_user_drop" => Action::DbUserDrop,
            "db_grant" => Action::DbGrant,
            "db_revoke" => Action::DbRevoke,
            "db_dump" => Action::DbDump,
            "db_restore" => Action::DbRestore,
            "firewall_revert_confirm" => Action::FirewallRevertConfirm,
            "firewall_revert_now" => Action::FirewallRevertNow,
            _ => return None,
        })
    }

    pub fn is_write(self) -> bool {
        TABLE
            .iter()
            .find(|(n, _)| Action::parse(n) == Some(self))
            .map(|(_, w)| *w)
            .unwrap_or(true)
    }
}

#[derive(Debug, Clone, Default)]
pub struct StepOutput {
    /// 给人看的一行摘要
    pub text: String,
    /// 给后续步骤用的字段
    pub fields: BTreeMap<String, String>,
    /// 预演模式下的命令行预览
    pub plan: Vec<String>,
}

/// 参数取值器。所有类型错误都用中文说清楚是哪个字段、期望什么、收到什么。
pub struct Args<'a>(&'a BTreeMap<String, String>);

impl<'a> Args<'a> {
    pub fn new(m: &'a BTreeMap<String, String>) -> Self {
        Self(m)
    }

    fn raw(&self, key: &str) -> Option<&str> {
        self.0
            .get(key)
            .map(|s| s.as_str())
            .filter(|s| !s.trim().is_empty())
    }

    pub fn req(&self, key: &str) -> Result<&str, String> {
        self.raw(key)
            .ok_or_else(|| format!("缺少参数 `{key}`（或渲染后为空）"))
    }

    pub fn opt(&self, key: &str) -> Option<&str> {
        self.raw(key)
    }

    /// 显式传入的原始值（含空字符串），用于区分「参数缺省」与「显式留空」。
    fn explicit(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    pub fn int(&self, key: &str, default: i64) -> Result<i64, String> {
        match self.raw(key) {
            None => Ok(default),
            Some(v) => v
                .trim()
                .parse::<i64>()
                .map_err(|_| format!("参数 `{key}` 需要整数，收到 `{v}`")),
        }
    }

    pub fn bool(&self, key: &str, default: bool) -> Result<bool, String> {
        match self.raw(key) {
            None => Ok(default),
            Some(v) => match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Ok(true),
                "0" | "false" | "no" | "off" => Ok(false),
                other => Err(format!("参数 `{key}` 需要布尔值，收到 `{other}`")),
            },
        }
    }

    pub fn abs(&self, key: &str) -> Result<AbsPath, String> {
        AbsPath::new(self.req(key)?).map_err(|e| format!("参数 `{key}`：{e}"))
    }

    pub fn unit(&self, key: &str) -> Result<UnitName, String> {
        UnitName::new(self.req(key)?).map_err(|e| format!("参数 `{key}`：{e}"))
    }

    /// 服务动作专用：恰好一个 `.service` 后缀。不要拿它替换 [`Args::unit`]，
    /// 后者仍服务 Agent 工具与只读的 show/journal。
    pub fn service_unit(&self, key: &str) -> Result<ServiceUnit, String> {
        ServiceUnit::new(self.req(key)?).map_err(|e| format!("参数 `{key}`：{e}"))
    }
}

impl Action {
    pub async fn execute(
        self,
        raw: &BTreeMap<String, String>,
        runner: &Arc<dyn CommandRunner>,
        dry: bool,
    ) -> Result<StepOutput, String> {
        self.execute_with(raw, runner, dry, None, None).await
    }

    /// 带连接解析器与 `/proc` 根的执行入口。M17-04 起 `db_*` 动作的
    /// `connection` 可以是任意 `db_connections.id`；解析器由 server 注入
    /// （见 `RunCtx`/`Engine`）。没有解析器时（单元测试、旧调用点）只接受 `local`。
    /// `proc_root` 只有进程受控动作使用；`None` = 生产 `/proc`，测试可指向 fake 根。
    pub async fn execute_with(
        self,
        raw: &BTreeMap<String, String>,
        runner: &Arc<dyn CommandRunner>,
        dry: bool,
        db_conns: Option<&Arc<dyn DbConnResolver>>,
        proc_root: Option<&std::path::Path>,
    ) -> Result<StepOutput, String> {
        let a = Args::new(raw);
        match self {
            Action::DirStat => dir_stat(&a, runner).await,
            Action::FileStat => file_stat(&a).await,
            Action::RequirePath => require_path(&a, dry).await,
            Action::DiskFree => disk_free(&a, runner).await,
            Action::ServiceStatus => service_status(&a, runner).await,
            Action::JournalTail => journal_tail(&a, runner).await,
            Action::WaitActive => wait_active(&a, runner, dry).await,
            Action::MkdirP => mkdir_p(&a, dry).await,
            Action::TarGz => tar_gz(&a, runner, dry).await,
            Action::PruneFiles => prune_files(&a, dry).await,
            Action::ServiceRestart => service_control(&a, runner, ServiceOp::Restart, dry).await,
            Action::ServiceReload => service_control(&a, runner, ServiceOp::Reload, dry).await,
            Action::ServiceControl => {
                let raw = a.req("op")?;
                let op = ServiceOp::parse(raw).ok_or_else(|| {
                    format!(
                        "参数 `op` 只能是 start/stop/restart/reload/enable/disable，收到 `{raw}`"
                    )
                })?;
                service_control(&a, runner, op, dry).await
            }
            Action::ProcessControl => {
                let raw = a.req("op")?;
                let op = PolicyProcessOp::parse(raw).ok_or_else(|| {
                    format!("参数 `op` 只能是 terminate/kill/renice，收到 `{raw}`")
                })?;
                let root = ProcRoot::new(proc_root.unwrap_or(std::path::Path::new("/proc")));
                process_control(&a, op, &root, dry).await
            }
            Action::CertbotRenew => certbot_renew(&a, runner, dry).await,
            Action::CertbotIssue => certbot_issue(&a, runner, dry).await,
            Action::DockerCtl => docker_ctl(&a, runner, dry).await,
            Action::DockerRemove => docker_remove(&a, runner, dry).await,
            Action::FileWrite => file_write(&a, dry).await,
            Action::EnvWrite => env_write(&a, dry).await,
            Action::Symlink => symlink(&a, dry).await,
            Action::Unlink => unlink(&a, dry).await,
            Action::NginxTest => nginx_test(&a, runner).await,
            Action::NginxReload => nginx_reload(&a, runner, dry).await,
            Action::DockerStatus => docker_status(&a, runner).await,
            Action::DockerLogs => docker_logs(&a, runner).await,
            Action::DockerPull => docker_pull(&a, runner, dry).await,
            Action::DockerPrune => docker_prune(&a, runner, dry).await,
            Action::ImageRemove => image_remove(&a, runner, dry).await,
            Action::VolumeRemove => volume_remove(&a, runner, dry).await,
            Action::NetworkRemove => network_remove(&a, runner, dry).await,
            Action::NetworkCreate => network_create(&a, runner, dry).await,
            Action::VolumeCreate => volume_create(&a, runner, dry).await,
            Action::ComposeUp => compose_ctl(&a, runner, dry, ComposeVerb::Up).await,
            Action::ComposeDown => compose_ctl(&a, runner, dry, ComposeVerb::Down).await,
            Action::ComposePull => compose_ctl(&a, runner, dry, ComposeVerb::Pull).await,
            Action::ComposeOwned => compose_owned(&a, runner, dry).await,
            Action::ComposeCheck => compose_check(&a),
            Action::FileCopy => file_copy(&a, dry).await,
            Action::FirewallStatus => firewall_status(runner).await,
            Action::FirewallRule => firewall_rule(&a, runner, dry).await,
            Action::FirewallToggle => {
                let ctx = ToggleCtx {
                    runner,
                    ssh_config: std::path::Path::new(SSH_CONFIG),
                    connect: &tcp_reachable,
                };
                firewall_toggle_with(&a, &ctx, dry).await
            }
            Action::SshStatus => ssh_status(&SshConfigRoot::production(runner.clone())).await,
            Action::SshHarden => {
                let root = SshConfigRoot::production(runner.clone());
                ssh_harden_with(&a, dry, &root, runner).await
            }
            Action::SshPortSet => {
                let root = SshConfigRoot::production(runner.clone());
                ssh_port_set_with(&a, dry, &root, runner).await
            }
            Action::SshKeyAdd => {
                let root = SshConfigRoot::production(runner.clone());
                ssh_key_add_with(&a, dry, &root).await
            }
            Action::SshKeyRemove => {
                let root = SshConfigRoot::production(runner.clone());
                ssh_key_remove_with(&a, dry, &root).await
            }
            Action::SshSessionTerminate => ssh_session_terminate(&a, runner.clone(), dry).await,
            Action::F2bStatus => {
                let root = F2bRoot::production(runner.clone());
                f2b_status(&a, &root).await
            }
            Action::F2bApply => {
                let root = F2bRoot::production(runner.clone());
                f2b_apply(&a, dry, &root).await
            }
            Action::F2bUnban => {
                let root = F2bRoot::production(runner.clone());
                f2b_banish(&a, dry, &root, false).await
            }
            Action::F2bBan => {
                let root = F2bRoot::production(runner.clone());
                f2b_banish(&a, dry, &root, true).await
            }
            Action::Fail2banTrustedIps => {
                let root = F2bRoot::production(runner.clone());
                f2b_trusted_ips(&a, dry, &root).await
            }
            Action::IncludeEnsure => include_ensure(&a, dry).await,
            Action::IncludeRemove => include_remove(&a, dry).await,
            Action::FileRestore => file_restore(&a, dry).await,
            Action::SiteWrite => site_write(&a, runner, dry).await,
            Action::AppDeploy => app_deploy(&a, runner, dry).await,
            Action::AppDestroy => app_destroy(&a, runner, dry).await,
            Action::AppStart => app_start(&a, runner, dry).await,
            Action::AppStop => app_stop(&a, runner, dry).await,
            Action::AppUpdate => app_update(&a, runner, dry).await,
            Action::DiskMount => disk_mount(&a, runner, dry).await,
            Action::DiskUnmount => disk_unmount(&a, runner, dry).await,
            Action::DiskRemount => disk_remount(&a, runner, dry).await,
            Action::SystemCleanup => system_cleanup(&a, runner, dry).await,
            Action::RuntimeInstall => runtime_install(&a, runner, dry).await,
            Action::RuntimeRemove => runtime_remove(&a, runner, dry).await,
            Action::PhpExtension => php_extension(&a, runner, dry).await,
            Action::NginxVersionSwitch => nginx_version_switch(&a, runner, dry).await,
            Action::RuntimeStatus => runtime_status(&a, runner).await,
            Action::SiteBackup => site_backup(&a, runner, dry).await,
            Action::SiteRestore => site_restore(&a, runner, dry).await,
            Action::DbCreate => db_create(&a, runner, dry, db_conns).await,
            Action::DbDrop => db_drop(&a, runner, dry, db_conns).await,
            Action::DbUserCreate => db_user_create(&a, runner, dry, db_conns).await,
            Action::DbUserPassword => db_user_password(&a, runner, dry, db_conns).await,
            Action::DbUserDrop => db_user_drop(&a, runner, dry, db_conns).await,
            Action::DbGrant => db_grant(&a, runner, dry, db_conns).await,
            Action::DbRevoke => db_revoke(&a, runner, dry, db_conns).await,
            Action::DbDump => db_dump(&a, runner, dry, db_conns).await,
            Action::DbRestore => db_restore(&a, runner, dry, db_conns).await,
            Action::FirewallRevertConfirm => firewall_revert_confirm(&a, runner, dry).await,
            Action::FirewallRevertNow => firewall_revert_now(&a, runner, dry).await,
        }
    }
}

// ---------------- 读 ----------------

async fn dir_stat(a: &Args<'_>, runner: &Arc<dyn CommandRunner>) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    let meta = tokio::fs::metadata(path.as_str())
        .await
        .map_err(|e| format!("目录不可访问：{}（{e}）", path.as_str()))?;
    if !meta.is_dir() {
        return Err(format!("{} 不是目录", path.as_str()));
    }

    // 目录确实存在（metadata 过了）之后，体积统计失败不算错误。
    //
    // 真实场景：站点根目录下面有别的服务建的 0700 子目录，`du` 会跳过它
    // 并返回非零退出码。这时「目录存在」才是调用方要的信息——
    // 因为算不出体积就让整个剧本失败，等于把权限问题变成了功能故障。
    let measured = match run(
        runner,
        "du",
        &["-sb".into(), "--".into(), path.as_str().into()],
        60,
    )
    .await
    {
        Ok(out) if out.success() => out
            .stdout
            .split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok()),
        _ => None,
    };

    Ok(StepOutput {
        text: match measured {
            Some(b) => format!("{} 共 {} 字节", path.as_str(), human(b)),
            None => format!(
                "{} 存在（体积无法统计，可能有子目录权限受限）",
                path.as_str()
            ),
        },
        fields: BTreeMap::from([
            ("path".to_string(), path.as_str().to_string()),
            ("bytes".to_string(), measured.unwrap_or(0).to_string()),
            ("size_known".to_string(), measured.is_some().to_string()),
        ]),
        plan: vec![],
    })
}

async fn file_stat(a: &Args<'_>) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    // 文件不存在不是错误——stat 是查询，不是断言。
    // 这条语义让预演模式能跑通「打包 → 校验产物」这种剧本。
    match tokio::fs::metadata(path.as_str()).await {
        Ok(m) => Ok(StepOutput {
            text: format!("{} 存在，{} 字节", path.as_str(), human(m.len())),
            fields: BTreeMap::from([
                ("path".to_string(), path.as_str().to_string()),
                ("exists".to_string(), "true".to_string()),
                ("bytes".to_string(), m.len().to_string()),
                ("is_dir".to_string(), m.is_dir().to_string()),
            ]),
            plan: vec![],
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(StepOutput {
            text: format!("{} 不存在", path.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), path.as_str().to_string()),
                ("exists".to_string(), "false".to_string()),
                ("bytes".to_string(), "0".to_string()),
                ("is_dir".to_string(), "false".to_string()),
            ]),
            plan: vec![],
        }),
        Err(e) => Err(format!("无法读取 {}：{e}", path.as_str())),
    }
}

/// 断言路径存在。不存在就是**失败**，不是 `exists=false`。
///
/// 与 `file_stat` 的分工：`file_stat` 是查询（不存在是有效答案），
/// 这个用来做删除类剧本的前置条件——「删一个输错域名的站」必须当场
/// 失败，否则 `unlink` 的幂等会把「什么都没发生」显示成成功。
///
/// 用 `symlink_metadata` 而不是 `metadata`：**不跟随软链**。
/// `sites-enabled/x.conf` 是指向 `sites-available/x.conf` 的软链，
/// 源文件被别人删掉后 `metadata` 会报 ENOENT，于是「软链还在」这件事
/// 就看不见了；而清理脚本恰恰要据此决定是删链接还是报错。
/// 路径的三种实体类型。一律用 `symlink_metadata` 判定——软链必须算「软链」，
/// 不能被解析成它指向的东西，否则「sites-enabled 里那条链接」永远看不见。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathKind {
    Symlink,
    Dir,
    File,
}

impl PathKind {
    fn of(md: &std::fs::Metadata) -> Self {
        let ft = md.file_type();
        if ft.is_symlink() {
            Self::Symlink
        } else if ft.is_dir() {
            Self::Dir
        } else {
            Self::File
        }
    }

    /// 机器可读，进 `StepOutput.fields`。
    fn code(self) -> &'static str {
        match self {
            Self::Symlink => "symlink",
            Self::Dir => "dir",
            Self::File => "file",
        }
    }

    /// 给人看的。
    fn label(self) -> &'static str {
        match self {
            Self::Symlink => "软链",
            Self::Dir => "目录",
            Self::File => "文件",
        }
    }
}

/// `require_path` 的断言类型。
///
/// 为什么是字符串 `match` 而不是 serde 枚举：`Args` 里的值在运行时全是字符串
/// （剧本模板渲染 + defaults 填充的结果），根本没有反序列化这一层。写成枚举
/// 得先对 `&str` 再反序列化一次，等于把一个 `match` 拆成两步，还会丢掉「把
/// 合法取值列在错误消息里」这个自定义处理。动作的其它取值判定也都是这么写的。
#[derive(Clone, Copy, PartialEq, Eq)]
enum PathExpect {
    /// 存在即可，任意类型。这是加参数之前唯一的行为。
    Exists,
    /// 必须不存在。
    Absent,
    Symlink,
    File,
    Dir,
}

impl PathExpect {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "exists" => Ok(Self::Exists),
            "absent" => Ok(Self::Absent),
            "symlink" => Ok(Self::Symlink),
            "file" => Ok(Self::File),
            "dir" => Ok(Self::Dir),
            other => Err(format!(
                "expect 只能是 exists / absent / symlink / file / dir，收到 `{other}`"
            )),
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Exists => "exists",
            Self::Absent => "absent",
            Self::Symlink => "symlink",
            Self::File => "file",
            Self::Dir => "dir",
        }
    }

    /// 断言成功时，路径该是什么类型。`None` 表示「不挑类型」。
    fn wanted(self) -> Option<PathKind> {
        match self {
            Self::Exists | Self::Absent => None,
            Self::Symlink => Some(PathKind::Symlink),
            Self::File => Some(PathKind::File),
            Self::Dir => Some(PathKind::Dir),
        }
    }
}

/// `require_path` 断言的**来源**：这条路径是外部给的前提，还是本剧本产出的结果。
///
/// 为什么要这个参数：预演（`dry_run`）里写动作只出计划、不落盘，而 `verify` 类步骤
/// 要断言产物存在——不区分两者，预演必然失败，`propose`（预演不过就不建提案）那条
/// 链路就整条堵死。参数拼法分不开：「删站前确认配置在」和「建站后确认软链在」
/// 都是 `{{ params.* }}` 拼的，性质正好相反。所以由剧本作者声明，引擎不猜。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// 外部给的前提。预演也真查——域名写错要在预演阶段就失败。
    Input,
    /// 本剧本自己产出的结果。预演不查盘，真跑照常断言。
    Output,
}

impl Origin {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "input" => Ok(Self::Input),
            "output" => Ok(Self::Output),
            other => Err(format!(
                "origin 只能是 input / output，收到 `{other}`。\
                 input 是外部给的前提（预演也查），output 是本剧本的产物（预演留到真跑）"
            )),
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
}

async fn require_path(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    let expect = match a.opt("expect") {
        Some(e) => PathExpect::parse(e)?,
        None => PathExpect::Exists,
    };
    // 先解析再判预演：`origin` 写错是剧本的错，预演也得报出来，不能因为
    // 「反正这次不查」就放过。
    let origin = match a.opt("origin") {
        Some(o) => Origin::parse(o)?,
        None => Origin::Input,
    };

    // 预演 + output：产物还没生成，这时候去查盘只会得到一次必然的失败。
    // 但**不沉默**——状态仍是 ok（这一步本来就不该失败），text 必须写明
    // 「这里没验」，否则读报告的人会以为产物已经确认过了。
    if dry && origin == Origin::Output {
        return Ok(StepOutput {
            text: format!(
                "预演：{} 由本剧本产出，尚未生成；断言（expect={}）留到真跑，本次未验证",
                path.as_str(),
                expect.code()
            ),
            fields: BTreeMap::from([
                ("path".to_string(), path.as_str().to_string()),
                ("expect".to_string(), expect.code().to_string()),
                ("origin".to_string(), origin.code().to_string()),
                ("deferred".to_string(), "true".to_string()),
                ("verified".to_string(), "false".to_string()),
            ]),
            plan: vec![],
        });
    }

    let md = match tokio::fs::symlink_metadata(path.as_str()).await {
        Ok(md) => Some(md),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("无法检查 {}：{e}", path.as_str())),
    };

    // `absent` 是唯一的反向断言：别的取值都要先拿到 metadata，它偏偏要求拿不到。
    // 没有它，`verify` 那种「确认删掉了」的步骤只能退回 file_stat——而 file_stat
    // 对不存在的路径返回 Ok(exists=false)，步骤永远是 ok，等于没验。
    if expect == PathExpect::Absent {
        return match md {
            None => Ok(StepOutput {
                text: format!("{} 已不存在", path.as_str()),
                fields: BTreeMap::from([
                    ("path".to_string(), path.as_str().to_string()),
                    ("exists".to_string(), "false".to_string()),
                    ("kind".to_string(), "missing".to_string()),
                    ("expect".to_string(), expect.code().to_string()),
                ]),
                plan: vec![],
            }),
            // 消息里带上实际类型：「仍然存在（当前是 dir）」比「仍然存在」
            // 多给一条排查线索。
            //
            // 不带「删除没有生效」：这句话假定调用者在删。导入剧本用 `absent`
            // 检查「目标不能已存在」，断言失败时显示「删除没有生效」，而用户
            // 根本没在删除——和 M10-02 去掉「删除站点前请确认域名」是同一个
            // 方向：断言消息只说事实，上下文交给剧本的 step.name（删站那边
            // 那一步叫「确认配置已删除」，配上「仍然存在」已经够了）。
            Some(md) => Err(format!(
                "{} 仍然存在（当前是 {}）",
                path.as_str(),
                PathKind::of(&md).code()
            )),
        };
    }

    let md = md.ok_or_else(|| match expect.wanted() {
        // 消息只说事实，不假设调用者是谁：这条断言既服务 `site_delete` 的
        // 「配置还在不在」，也服务 `backup_dir` 的「产物写出来没有」。
        // 带上「删除站点前请确认域名」会让备份校验失败的人以为自己在删站。
        None => format!("{} 不存在", path.as_str()),
        Some(want) => format!("{} 不存在（期望是{}）", path.as_str(), want.label()),
    })?;

    let kind = PathKind::of(&md);
    if let Some(want) = expect.wanted() {
        if kind != want {
            // 删站剧本里这条最要命：`unlink` 会删掉任意类型的条目，回滚的
            // `symlink` 又只造软链。类型被换掉之后，所谓「回滚」是把用户的
            // 普通文件变成一条链接——不是原状。
            return Err(format!(
                "{} 不是{}，实际是{}。剧本不会替你换掉路径类型，请人工确认后再执行。",
                path.as_str(),
                want.label(),
                kind.label()
            ));
        }
    }

    Ok(StepOutput {
        text: format!("{} 存在（{}）", path.as_str(), kind.label()),
        fields: BTreeMap::from([
            ("path".to_string(), path.as_str().to_string()),
            ("exists".to_string(), "true".to_string()),
            ("kind".to_string(), kind.code().to_string()),
            ("expect".to_string(), expect.code().to_string()),
        ]),
        plan: vec![],
    })
}

async fn disk_free(a: &Args<'_>, runner: &Arc<dyn CommandRunner>) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    let out = run(
        runner,
        "df",
        &["-P".into(), "-k".into(), path.as_str().into()],
        20,
    )
    .await?;
    if !out.success() {
        return Err(format!("df 失败：{}", first_line(&out.stderr)));
    }
    let line = out
        .stdout
        .lines()
        .rev()
        .find(|l| l.split_whitespace().count() >= 4)
        .ok_or("df 输出为空")?;
    let f: Vec<&str> = line.split_whitespace().collect();
    let total_kb: u64 = f[1].parse().map_err(|_| "无法解析 df 总量")?;
    let avail_kb: u64 = f[3].parse().map_err(|_| "无法解析 df 可用量")?;

    Ok(StepOutput {
        text: format!("可用 {}", human(avail_kb * 1024)),
        fields: BTreeMap::from([
            ("available_bytes".to_string(), (avail_kb * 1024).to_string()),
            ("total_bytes".to_string(), (total_kb * 1024).to_string()),
            ("avail_mb".to_string(), (avail_kb / 1024).to_string()),
        ]),
        plan: vec![],
    })
}

async fn service_status(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
) -> Result<StepOutput, String> {
    let unit = a.unit("unit")?;
    let out = run(
        runner,
        "systemctl",
        &[
            "show".into(),
            unit.as_str().into(),
            "--no-pager".into(),
            "--property=ActiveState,SubState,MainPID,UnitFileState".into(),
        ],
        15,
    )
    .await?;
    if !out.success() {
        return Err(format!("systemctl 失败：{}", first_line(&out.stderr)));
    }
    let map: BTreeMap<String, String> = out
        .stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();

    let active = map.get("ActiveState").cloned().unwrap_or_default();
    Ok(StepOutput {
        text: format!("{} 当前 {active}", unit.as_str()),
        fields: BTreeMap::from([
            ("unit".to_string(), unit.as_str().to_string()),
            ("active".to_string(), active.clone()),
            (
                "sub".to_string(),
                map.get("SubState").cloned().unwrap_or_default(),
            ),
            (
                "pid".to_string(),
                map.get("MainPID").cloned().unwrap_or_default(),
            ),
            (
                "enabled".to_string(),
                map.get("UnitFileState").cloned().unwrap_or_default(),
            ),
        ]),
        plan: vec![],
    })
}

async fn journal_tail(a: &Args<'_>, runner: &Arc<dyn CommandRunner>) -> Result<StepOutput, String> {
    let unit = a.unit("unit")?;
    let lines = a.int("lines", 50)?;
    if !(1..=2000).contains(&lines) {
        return Err("lines 应在 1-2000".into());
    }

    let out = run(
        runner,
        "journalctl",
        &[
            "-u".into(),
            unit.as_str().into(),
            "-n".into(),
            lines.to_string(),
            "--no-pager".into(),
            "-o".into(),
            "short-iso".into(),
        ],
        20,
    )
    .await?;
    if !out.success() {
        return Err(format!("journalctl 失败：{}", first_line(&out.stderr)));
    }

    let text = truncate(&out.stdout, 4000);
    Ok(StepOutput {
        text: format!("取到 {} 行日志", out.stdout.lines().count()),
        fields: BTreeMap::from([
            ("text".to_string(), text),
            ("lines".to_string(), out.stdout.lines().count().to_string()),
        ]),
        plan: vec![],
    })
}

async fn wait_active(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let unit = a.unit("unit")?;
    let timeout = a.int("timeout_secs", 30)?;
    if !(1..=600).contains(&timeout) {
        return Err("timeout_secs 应在 1-600".into());
    }

    // 预演模式下重启并没有真的发生，此刻轮询只会给出「已 active」这种
    // 误导性结论。所以预演里它也只出计划。
    if dry {
        return Ok(StepOutput {
            text: format!("将等待 {} 变为 active（最多 {timeout}s）", unit.as_str()),
            fields: BTreeMap::from([("unit".to_string(), unit.as_str().to_string())]),
            plan: vec![format!("systemctl is-active {}", unit.as_str())],
        });
    }

    let deadline = std::time::Instant::now() + Duration::from_secs(timeout as u64);
    loop {
        let out = run(
            runner,
            "systemctl",
            &["is-active".into(), unit.as_str().into()],
            10,
        )
        .await?;
        let state = out.stdout.trim();
        if state == "active" {
            return Ok(StepOutput {
                text: format!("{} 已 active", unit.as_str()),
                fields: BTreeMap::from([
                    ("unit".to_string(), unit.as_str().to_string()),
                    ("active".to_string(), "active".to_string()),
                ]),
                plan: vec![],
            });
        }
        if std::time::Instant::now() >= deadline {
            return Err(format!(
                "等待 {} 变为 active 超时（{timeout}s），最后状态 {state:?}",
                unit.as_str()
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

// ---------------- 写 ----------------

async fn mkdir_p(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    if dry {
        return Ok(StepOutput {
            text: format!("将创建目录 {}", path.as_str()),
            fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
            plan: vec![format!("mkdir -p {}", path.as_str())],
        });
    }
    tokio::fs::create_dir_all(path.as_str())
        .await
        .map_err(|e| format!("创建 {} 失败：{e}", path.as_str()))?;
    Ok(StepOutput {
        text: format!("已确保目录存在 {}", path.as_str()),
        fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
        plan: vec![],
    })
}

async fn tar_gz(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let src = a.abs("src")?;
    let dest = a.abs("dest")?;

    let meta = tokio::fs::metadata(src.as_str())
        .await
        .map_err(|e| format!("源目录不可访问 {}：{e}", src.as_str()))?;
    if !meta.is_dir() {
        return Err(format!("src 必须是目录：{}", src.as_str()));
    }

    // tar -C parent base：避免绝对路径被 tar 剥掉前导 /，产物里路径更直观
    let src_path = std::path::Path::new(src.as_str());
    let parent = src_path.parent().unwrap_or(std::path::Path::new("/"));
    let base = src_path
        .file_name()
        .ok_or_else(|| format!("无法确定 {} 的目录名", src.as_str()))?;

    let dest_path = std::path::Path::new(dest.as_str());
    let dest_parent = dest_path.parent().unwrap_or(std::path::Path::new("/"));
    // 预演时 mkdir_p 只出了计划、没真建目录，这里不能因此报错——
    // 否则「预演」永远跑不完一个「先建目录再打包」的剧本。
    if !dry && !dest_parent.exists() {
        return Err(format!(
            "目标目录不存在：{}（先加一步 mkdir_p）",
            dest_parent.display()
        ));
    }

    let argv = vec![
        "-czf".to_string(),
        dest.as_str().to_string(),
        "-C".to_string(),
        parent.to_string_lossy().to_string(),
        base.to_string_lossy().to_string(),
    ];

    if dry {
        return Ok(StepOutput {
            text: format!("将打包 {} → {}", src.as_str(), dest.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), dest.as_str().to_string()),
                ("bytes".to_string(), "0".to_string()),
            ]),
            plan: vec![format!("tar {}", argv.join(" "))],
        });
    }

    let out = run(runner, "tar", &argv, 3600).await?;
    if !out.success() {
        return Err(format!("tar 失败：{}", first_line(&out.stderr)));
    }

    let bytes = tokio::fs::metadata(dest.as_str())
        .await
        .map(|m| m.len())
        .map_err(|e| format!("产物不存在 {}：{e}", dest.as_str()))?;

    Ok(StepOutput {
        text: format!("已生成 {}（{}）", dest.as_str(), human(bytes)),
        fields: BTreeMap::from([
            ("path".to_string(), dest.as_str().to_string()),
            ("bytes".to_string(), bytes.to_string()),
            ("src".to_string(), src.as_str().to_string()),
        ]),
        plan: vec![],
    })
}

async fn prune_files(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let dir = a.abs("dir")?;
    let pattern = a.req("pattern")?.to_string();
    let keep = a.int("keep", 7)?;

    if !(1..=500).contains(&keep) {
        return Err("keep 应在 1-500".into());
    }
    if pattern.contains('/') || pattern.contains('\\') {
        return Err("pattern 不能包含路径分隔符".into());
    }
    if pattern.chars().all(|c| c == '*' || c == '?') {
        return Err("pattern 不能全是通配符（会匹配整个目录）".into());
    }

    let mut entries: Vec<(String, std::time::SystemTime, u64)> = Vec::new();
    let rd = tokio::fs::read_dir(dir.as_str()).await;
    let mut rd = match rd {
        Ok(rd) => rd,
        // 预演时上一步的 mkdir_p 只是出了计划，目录还不存在——
        // 「没有旧文件可清」是正确答案，不是错误。
        Err(_) if dry => {
            return Ok(StepOutput {
                text: format!("目录 {} 尚不存在，无旧文件可清", dir.as_str()),
                fields: BTreeMap::from([
                    ("kept".to_string(), "0".to_string()),
                    ("removed".to_string(), "0".to_string()),
                    ("freed_bytes".to_string(), "0".to_string()),
                    ("removed_names".to_string(), String::new()),
                ]),
                plan: vec![],
            });
        }
        Err(e) => return Err(format!("无法列出 {}：{e}", dir.as_str())),
    };
    while let Some(ent) = rd.next_entry().await.map_err(|e| e.to_string())? {
        let name = ent.file_name().to_string_lossy().to_string();
        if !glob_match(&pattern, &name) {
            continue;
        }
        let md = match ent.metadata().await {
            Ok(m) => m,
            Err(_) => continue,
        };
        // 只删普通文件：目录和符号链接一律不碰
        if !md.is_file() || md.file_type().is_symlink() {
            continue;
        }
        let mtime = md.modified().unwrap_or(std::time::UNIX_EPOCH);
        entries.push((name, mtime, md.len()));
    }

    // 新的在前，保留前 keep 个，其余删除
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let (keep_set, drop_set) = entries.split_at(entries.len().min(keep as usize));

    let mut removed = Vec::new();
    let mut freed = 0u64;
    let mut plan = Vec::new();

    for (name, _, size) in drop_set {
        let full = format!("{}/{}", dir.as_str().trim_end_matches('/'), name);
        if dry {
            plan.push(format!("rm -f {full}"));
        } else {
            tokio::fs::remove_file(&full)
                .await
                .map_err(|e| format!("删除 {full} 失败：{e}"))?;
        }
        removed.push(name.clone());
        freed += *size;
    }

    Ok(StepOutput {
        text: if dry {
            format!("将删除 {} 个旧文件，保留 {}", removed.len(), keep_set.len())
        } else {
            format!("删除 {} 个旧文件，释放 {}", removed.len(), human(freed))
        },
        fields: BTreeMap::from([
            ("kept".to_string(), keep_set.len().to_string()),
            ("removed".to_string(), removed.len().to_string()),
            ("freed_bytes".to_string(), freed.to_string()),
            ("removed_names".to_string(), removed.join(",")),
        ]),
        plan,
    })
}

/// 受控服务动作。封闭枚举，`argv` 永远是 `["systemctl", op, unit]` 三元素。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceOp {
    Start,
    Stop,
    Restart,
    Reload,
    Enable,
    Disable,
}

impl ServiceOp {
    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw.trim() {
            "start" => Self::Start,
            "stop" => Self::Stop,
            "restart" => Self::Restart,
            "reload" => Self::Reload,
            "enable" => Self::Enable,
            "disable" => Self::Disable,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::Reload => "reload",
            Self::Enable => "enable",
            Self::Disable => "disable",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Start => "启动",
            Self::Stop => "停止",
            Self::Restart => "重启",
            Self::Reload => "重载",
            Self::Enable => "设置开机自启",
            Self::Disable => "取消开机自启",
        }
    }

    /// enable / disable 必须再次输入完整 unit 名。后端校验，不依赖前端。
    fn requires_confirm(self) -> bool {
        matches!(self, Self::Enable | Self::Disable)
    }

    fn consequence(self) -> &'static str {
        match self {
            Self::Start => "启动后服务立即提供能力；若它监听端口，会对外暴露到网络",
            Self::Stop => "停止会中断该服务正在处理的工作，期间不可用",
            Self::Restart => "重启会中断服务，重启期间不可用",
            Self::Reload => "重载会重新读取配置，期间可能短暂不可用",
            Self::Enable => "设置开机自启：机器重启后该服务会自动运行",
            Self::Disable => "只取消开机自启，不会立即停止；但机器重启后可能不会自动恢复",
        }
    }

    fn expected_enabled(self) -> Option<&'static str> {
        match self {
            Self::Enable => Some("enabled"),
            Self::Disable => Some("disabled"),
            _ => None,
        }
    }
}

fn parse_systemctl_props(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// 读一次状态。`is-active` / `is-enabled` 在非活跃时返回非零，但 stdout
/// 仍有可读值；这里只看 stdout，空输出才报错。
async fn read_service_state(
    runner: &Arc<dyn CommandRunner>,
    unit: &str,
    verb: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let out = run(
        runner,
        "systemctl",
        &[verb.into(), unit.into()],
        timeout_secs,
    )
    .await?;
    let state = out.stdout.lines().next().unwrap_or("").trim().to_string();
    if state.is_empty() {
        return Err(format!(
            "systemctl {verb} {unit} 没有返回状态：{}",
            truncate(&first_line(&out.stderr), 300)
        ));
    }
    Ok(state)
}

/// start / restart 之后等到 active。最多 30 秒，500ms 一轮。
async fn wait_for_active(
    runner: &Arc<dyn CommandRunner>,
    unit: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let state = read_service_state(runner, unit, "is-active", 10).await?;
        if state == "active" {
            return Ok(state);
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "{unit} 未在 {timeout_secs}s 内变为 active（当前 {state}）"
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// 写命令失败后的**一次**只读状态查询，用于报告。查不到就不附状态，
/// 不隐藏原始 stderr，也不重试。
async fn service_failure_snapshot(runner: &Arc<dyn CommandRunner>, unit: &str) -> String {
    let out = run(
        runner,
        "systemctl",
        &[
            "show".into(),
            unit.into(),
            "--no-pager".into(),
            "--property=ActiveState,UnitFileState".into(),
        ],
        10,
    )
    .await;
    match out {
        Ok(out) if out.success() => {
            let map = parse_systemctl_props(&out.stdout);
            let active = map
                .get("ActiveState")
                .map(String::as_str)
                .unwrap_or("unknown");
            let enabled = map
                .get("UnitFileState")
                .map(String::as_str)
                .unwrap_or("unknown");
            format!("（失败后状态：ActiveState={active}, UnitFileState={enabled}）")
        }
        _ => String::new(),
    }
}

async fn service_control(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    op: ServiceOp,
    dry: bool,
) -> Result<StepOutput, String> {
    let unit = a.service_unit("unit")?;
    let unit = unit.as_str();

    // 保护名单：预演也拒，任何 systemctl 之前拒。
    let protection = classify_service(unit);
    if protection.protected {
        return Err(format!(
            "{unit}：{}",
            protection
                .reason
                .unwrap_or("该服务受保护，面板不允许对其执行受控动作")
        ));
    }

    // enable / disable 的确认名也在任何命令之前校验。
    if op.requires_confirm() {
        let confirm = a.req("confirm_unit")?;
        if confirm.trim() != unit {
            return Err(format!(
                "确认名称与目标单元不一致；请输入完整服务名 `{unit}`"
            ));
        }
    }

    let plan_line = format!("systemctl {} {}", op.as_str(), unit);
    if dry {
        return Ok(StepOutput {
            text: format!("将执行 {plan_line}；{}", op.consequence()),
            fields: BTreeMap::from([
                ("unit".to_string(), unit.to_string()),
                ("op".to_string(), op.as_str().to_string()),
            ]),
            plan: vec![plan_line],
        });
    }

    // 写前预检：单元必须存在。show 是只读，但真跑才调用（预演零 systemctl）。
    let pre = run(
        runner,
        "systemctl",
        &[
            "show".into(),
            unit.into(),
            "--no-pager".into(),
            "--property=LoadState,ActiveState,UnitFileState".into(),
        ],
        15,
    )
    .await?;
    if !pre.success() {
        return Err(format!(
            "读取 {unit} 状态失败：{}",
            truncate(&first_line(&pre.stderr), 300)
        ));
    }
    let pre_state = parse_systemctl_props(&pre.stdout);
    if pre_state.get("LoadState").map(String::as_str) == Some("not-found") {
        return Err(format!("单元 {unit} 不存在（LoadState=not-found）"));
    }
    if op == ServiceOp::Reload {
        let active = pre_state
            .get("ActiveState")
            .map(String::as_str)
            .unwrap_or("");
        if active != "active" {
            return Err(format!("{unit} 当前不是 active（{active}），reload 不适用"));
        }
    }

    // 三元素 argv，无 shell、无额外 flag。
    let out = run(runner, "systemctl", &[op.as_str().into(), unit.into()], 120).await?;
    if !out.success() {
        let snapshot = service_failure_snapshot(runner, unit).await;
        return Err(format!(
            "{plan_line} 失败：{}{snapshot}",
            truncate(&first_line(&out.stderr), 300)
        ));
    }

    let (key, value, text) = match op {
        ServiceOp::Start | ServiceOp::Restart => {
            let state = wait_for_active(runner, unit, 30).await?;
            (
                "active",
                state.clone(),
                format!("{unit} 已{}，当前 {state}", op.label()),
            )
        }
        ServiceOp::Stop => {
            let state = read_service_state(runner, unit, "is-active", 15).await?;
            if !matches!(state.as_str(), "inactive" | "failed") {
                return Err(format!(
                    "{plan_line} 返回成功，但 {unit} 当前仍是 {state}（未停止）"
                ));
            }
            (
                "active",
                state.clone(),
                format!("{unit} 已停止，当前 {state}"),
            )
        }
        ServiceOp::Reload => {
            let state = read_service_state(runner, unit, "is-active", 15).await?;
            if state != "active" {
                return Err(format!(
                    "{plan_line} 返回成功，但 {unit} 当前是 {state}（未保持 active）"
                ));
            }
            (
                "active",
                state.clone(),
                format!("{unit} 已重载，当前 {state}"),
            )
        }
        ServiceOp::Enable | ServiceOp::Disable => {
            let expected = op.expected_enabled().unwrap_or("enabled");
            let state = read_service_state(runner, unit, "is-enabled", 15).await?;
            if state != expected {
                return Err(format!(
                    "{plan_line} 返回成功，但 {unit} 的 is-enabled 是 {state}（期望 {expected}）"
                ));
            }
            (
                "enabled",
                state.clone(),
                format!("{unit} 已{}（is-enabled={state}）", op.label()),
            )
        }
    };

    Ok(StepOutput {
        text,
        fields: BTreeMap::from([
            ("unit".to_string(), unit.to_string()),
            ("op".to_string(), op.as_str().to_string()),
            (key.to_string(), value),
        ]),
        plan: vec![],
    })
}

/// 进程受控动作的已校验参数。所有字段都来自剧本参数；`confirm` 必须精确
/// 等于 `"{pid}:{comm}"`（含冒号、空格与大小写）。
struct ProcessRequest {
    pid: i32,
    name: String,
    start_ticks: u64,
    start_time: u64,
    /// 仅 renice：nice 增量 1..=19。
    nice: Option<i32>,
}

impl ProcessRequest {
    fn identity(&self) -> IdentityKey {
        IdentityKey {
            pid: self.pid,
            comm: self.name.clone(),
            start_ticks: self.start_ticks,
            start_time: self.start_time,
        }
    }
}

fn positive_u64(a: &Args<'_>, key: &str) -> Result<u64, String> {
    let raw = a.req(key)?;
    let value = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("参数 `{key}` 需要正整数，收到 `{raw}`"))?;
    if value == 0 {
        return Err(format!("参数 `{key}` 必须是正整数"));
    }
    Ok(value)
}

/// 静态参数校验。**先于任何 `/proc` 读取**：非法 op/pid/nice/confirm 不会
/// 触碰进程表，更不会走到 pidfd。
fn process_request(a: &Args<'_>, op: PolicyProcessOp) -> Result<ProcessRequest, String> {
    let raw_pid = a.req("pid")?;
    let pid = raw_pid
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("参数 `pid` 需要整数，收到 `{raw_pid}`"))?;
    if !(2..=i64::from(i32::MAX)).contains(&pid) {
        return Err(format!(
            "参数 `pid` 必须在 2-{} 之间（拒绝 0/1/负数/进程组/列表），收到 `{raw_pid}`",
            i32::MAX
        ));
    }

    let name = a.req("name")?;
    if name != name.trim() {
        return Err("参数 `name` 不能有首尾空白".into());
    }
    if name.chars().count() > COMM_MAX {
        return Err(format!("参数 `name` 过长（上限 {COMM_MAX} 个字符）"));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("参数 `name` 不能包含控制字符".into());
    }

    let start_ticks = positive_u64(a, "start_ticks")?;
    let start_time = positive_u64(a, "start_time")?;

    let confirm = a.req("confirm")?;
    let expected = format!("{pid}:{name}");
    if confirm != expected {
        return Err(format!(
            "确认串与目标不一致；请精确输入 `{expected}`（含冒号与进程名，大小写敏感）"
        ));
    }

    let nice = match op {
        PolicyProcessOp::Renice => {
            let raw = a.req("nice")?;
            let value = raw
                .trim()
                .parse::<i64>()
                .map_err(|_| format!("参数 `nice` 需要 1-19 的整数，收到 `{raw}`"))?;
            if !(1..=19).contains(&value) {
                return Err(format!(
                    "参数 `nice` 只接受 +1..+19（只降低优先级），收到 `{raw}`"
                ));
            }
            Some(value as i32)
        }
        _ => {
            if a.raw("nice").is_some() {
                return Err("只有 renice 接受 `nice` 参数".into());
            }
            None
        }
    };

    Ok(ProcessRequest {
        pid: pid as i32,
        name: name.to_string(),
        start_ticks,
        start_time,
        nice,
    })
}

/// post-check 的文案与成败。Gone/Zombie 视为已终止；Running 如实失败，
/// 不自动升级为 SIGKILL。
fn signal_outcome_text(
    outcome: PostCheck,
    pid: i32,
    name: &str,
    signal_name: &str,
) -> Result<String, String> {
    match outcome {
        PostCheck::Gone => Ok(format!(
            "已向 PID {pid}（{name}）发送 {signal_name}；进程已退出"
        )),
        PostCheck::Zombie => Ok(format!(
            "已向 PID {pid}（{name}）发送 {signal_name}；进程已终止（僵尸，等待父进程回收）"
        )),
        PostCheck::Running => Err(format!(
            "已向 PID {pid}（{name}）发送 {signal_name}，但 5 秒内进程仍在运行\
             （可能忽略信号或处于不可中断状态）；面板不会自动升级为 SIGKILL"
        )),
        PostCheck::Unknown(reason) => Err(format!(
            "已向 PID {pid}（{name}）发送 {signal_name}，但无法读取 /proc 确认进程状态：{reason}"
        )),
    }
}

/// 进程受控动作。顺序固定：
/// 静态参数 → 解析 PID/读 `/proc` → 身份逐项比对 → 保护判定 → 预演/真实。
///
/// terminate/kill 的真实路径是 `pidfd_open` → 复核 → `pidfd_send_signal`；
/// 非 Linux、pidfd 不可用或复核失败都**失败关闭**，绝不退回裸 `kill(2)`。
/// renice 走 `setpriority` 前后复核。三种 op 都不读 environ、打开的文件或
/// 网络连接，也不拼 shell。
async fn process_control(
    a: &Args<'_>,
    op: PolicyProcessOp,
    root: &ProcRoot,
    dry: bool,
) -> Result<StepOutput, String> {
    let req = process_request(a, op)?;
    let expected = req.identity();

    let stat = read_stat(root, req.pid).map_err(|e| format!("PID {}：{e}", req.pid))?;
    verify_identity(&stat, &expected)?;

    let ctx = ProtectionContext::detect(root)
        .map_err(|e| format!("PID {}（{}）：{e}", req.pid, req.name))?;
    let protection = classify(&stat, &ctx, cmdline_empty(root, req.pid));
    if protection.protected {
        return Err(format!(
            "PID {}（{}）：{}",
            req.pid,
            req.name,
            protection
                .reason
                .unwrap_or_else(|| "该进程受保护，面板不允许对其执行受控动作".into())
        ));
    }

    let nice_target = match op {
        PolicyProcessOp::Renice => Some(renice_target(stat.nice, req.nice.unwrap_or(0))?),
        _ => None,
    };

    let plan_line = match op {
        PolicyProcessOp::Terminate => {
            format!("SIGTERM → PID {}（{}）", req.pid, req.name)
        }
        PolicyProcessOp::Kill => format!("SIGKILL → PID {}（{}）", req.pid, req.name),
        PolicyProcessOp::Renice => format!(
            "setpriority(PRIO_PROCESS, {}, {})（{}；nice {} → {}）",
            req.pid,
            nice_target.unwrap_or(0),
            req.name,
            stat.nice,
            nice_target.unwrap_or(0)
        ),
    };

    let mut fields = BTreeMap::from([
        ("pid".to_string(), req.pid.to_string()),
        ("name".to_string(), req.name.clone()),
        ("op".to_string(), op.as_str().to_string()),
        ("start_ticks".to_string(), req.start_ticks.to_string()),
        ("start_time".to_string(), req.start_time.to_string()),
    ]);
    if let Some(target) = nice_target {
        fields.insert("nice_from".to_string(), stat.nice.to_string());
        fields.insert("nice".to_string(), target.to_string());
    }

    if dry {
        return Ok(StepOutput {
            text: format!("将执行 {plan_line}；{}", op.consequence()),
            fields,
            plan: vec![plan_line],
        });
    }

    match op {
        PolicyProcessOp::Terminate | PolicyProcessOp::Kill => {
            let signal = op
                .signal()
                .ok_or_else(|| "内部错误：该 op 没有信号".to_string())?;
            send_signal(root, &expected, signal)?;

            // post-check ≤5s：消失 / 僵尸都算已终止；仍存活不是「自动升级」，
            // 而是如实失败，让用户决定是否再用 kill。
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut outcome = post_check(root, &expected);
            while outcome == PostCheck::Running && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
                outcome = post_check(root, &expected);
            }
            let signal_name = if signal == crate::process_policy::SIGKILL {
                "SIGKILL"
            } else {
                "SIGTERM"
            };
            let text = signal_outcome_text(outcome, req.pid, &req.name, signal_name)?;
            Ok(StepOutput {
                text,
                fields,
                plan: vec![],
            })
        }
        PolicyProcessOp::Renice => {
            let target = renice(root, &expected, req.nice.unwrap_or(0))?;
            Ok(StepOutput {
                text: format!(
                    "已将 PID {}（{}）的 nice 从 {} 调到 {target}（实际降低 {} 档）",
                    req.pid,
                    req.name,
                    stat.nice,
                    target - stat.nice
                ),
                fields,
                plan: vec![],
            })
        }
    }
}

/// 续期。`check_only` 映射到 certbot 的 `--dry-run`——**刻意不叫 `dry_run`**：
/// 引擎自己的预演也叫 dry_run，两个概念混在一起会让人以为「预演也会向
/// Let's Encrypt 发请求」。区分方式：
///
/// - 引擎预演（`dry`）：**不调用 certbot**，只输出将执行的命令行；
/// - `check_only: true`：真跑，但加 `--dry-run` 向预演端点验证，不消耗限额。
///
/// `cert_name` 给了就只续那一张（`--cert-name`），不给续全部。
async fn certbot_renew(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let check_only = a.bool("check_only", false)?;
    let name = a.opt("cert_name").map(str::to_string);

    let mut argv = vec!["renew".to_string(), "--non-interactive".to_string()];
    if check_only {
        argv.push("--dry-run".to_string());
    }
    if let Some(n) = &name {
        // 证书名会进 argv，限制字符集，避免被当成另一个选项
        if n.is_empty()
            || n.len() > 128
            || n.starts_with('-')
            || !n
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '*'))
        {
            return Err(format!("cert_name 含非法字符：{n}"));
        }
        argv.push("--cert-name".to_string());
        argv.push(n.clone());
    }

    if dry {
        return Ok(StepOutput {
            text: if check_only {
                "将执行证书续签检查（--dry-run）"
            } else {
                "将执行证书续签"
            }
            .into(),
            fields: BTreeMap::from([("check_only".to_string(), check_only.to_string())]),
            plan: vec![format!("certbot {}", argv.join(" "))],
        });
    }

    let out = run(runner, "certbot", &argv, 300).await?;
    if !out.success() {
        return Err(format!(
            "certbot 失败：{}（机器上装了吗？ apt install certbot）",
            first_line(&out.stderr)
        ));
    }

    let text = truncate(&out.stdout, 3000);
    let renewed =
        out.stdout.contains("Successfully renewed") || out.stdout.contains("Congratulations");
    Ok(StepOutput {
        text: if renewed {
            "证书已续签".into()
        } else {
            "本次无需续签".into()
        },
        fields: BTreeMap::from([
            ("renewed".to_string(), renewed.to_string()),
            ("check_only".to_string(), check_only.to_string()),
            ("text".to_string(), text),
        ]),
        plan: vec![],
    })
}

/// certbot 的目录类参数（`--config-dir` / `--work-dir` / `--logs-dir`）。
///
/// 绝对路径，**不要求已经存在**——certbot 会自己创建。空白与 `;` `{}` `$`
/// 会原样进 argv，既不好拼 shell 也容易看错。返回时保留原始形式（`/` 不会
/// 被 trim 成空串）。
fn certbot_dir(a: &Args<'_>, key: &str) -> Result<Option<String>, String> {
    let Some(raw) = a.opt(key) else {
        return Ok(None);
    };
    let path = raw.trim();
    if !path.starts_with('/') {
        return Err(format!("{key} 必须是绝对路径：{path}"));
    }
    if path.contains(char::is_whitespace) || path.contains([';', '{', '}', '$']) {
        return Err(format!("{key} 含非法字符（空白或 ; {{ }} $）：{path}"));
    }
    Ok(Some(path.to_string()))
}

/// 在目录后拼一段子路径。手工拼而不是 `Path::join`：这里处理的是宿主
/// Linux 路径，而测试与开发机可能是 Windows，`Path::join` 会换成反斜杠。
fn under(base: &str, child: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), child)
}

/// 用 certbot 的 webroot 模式签发证书。
///
/// 可选参数的分工写在这里，避免以后混用：
/// - `server` 指定 **ACME 目录**（Pebble 沙箱用 `https://localhost:14000/dir`）；
/// - `ca_bundle` 走 `REQUESTS_CA_BUNDLE`，让 certbot **信任**那个自签端点。
///   只给 `--server` 不给 bundle，certbot 会拒绝 Pebble 的证书链。
/// - `config_dir` / `work_dir` / `logs_dir` 覆盖 certbot 的三个目录。只给
///   `config_dir` 时，work/logs 派生为 `<config_dir>/work`、`<config_dir>/logs`。
///   live 根也随之变成 `<config_dir>/live/<domain>`；生产不传时仍是
///   `/etc/letsencrypt` 与 `/etc/letsencrypt/live/<domain>`。
///
/// 预演**绝不调用 certbot**，只输出完整命令行；webroot 的存在性也留到真跑
/// 再查（剧本里前面的 `mkdir_p` 在预演里没有执行）。
async fn certbot_issue(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let domain = a.req("domain")?.trim().to_ascii_lowercase();
    if !crate::engine::is_domain(&domain) {
        return Err(format!("domain 不是合法域名：{domain}"));
    }

    let webroot = a.abs("webroot")?.as_str().to_string();
    if !dry {
        let meta = tokio::fs::metadata(&webroot)
            .await
            .map_err(|e| format!("webroot 不存在或不可访问：{webroot}（{e}）"))?;
        if !meta.is_dir() {
            return Err(format!("webroot 不是目录：{webroot}"));
        }
    }

    let email = a.opt("email").map(str::trim).filter(|s| !s.is_empty());
    if let Some(email) = email {
        if email.len() > 254
            || email.starts_with('-')
            || email.contains(char::is_whitespace)
            || !email.contains('@')
        {
            return Err(format!("email 不合法：{email}"));
        }
    }

    let staging = a.bool("staging", false)?;
    let server = a.opt("server").map(str::trim).filter(|s| !s.is_empty());
    if let Some(server) = server
        && (!(server.starts_with("http://") || server.starts_with("https://"))
            || server.contains(char::is_whitespace))
    {
        return Err(format!(
            "server 必须是 http(s):// 开头的 ACME 目录地址：{server}"
        ));
    }

    let ca_bundle = match a.opt("ca_bundle").map(str::trim).filter(|s| !s.is_empty()) {
        Some(_) => {
            // 这是「让 certbot 信任哪个 CA」的信任锚。路径必须已经存在；
            // 不存在的 bundle 送进去只会得到一句 `Could not find certificate`。
            let bundle = a.abs("ca_bundle")?.as_str().to_string();
            if !tokio::fs::metadata(&bundle)
                .await
                .is_ok_and(|m| m.is_file())
            {
                return Err(format!("ca_bundle 不存在或不是文件：{bundle}"));
            }
            Some(bundle)
        }
        None => None,
    };

    // 沙箱/多实例用：三个目录可以只给 config_dir，work/logs 按 certbot 的
    // 默认布局派生，少传两个参数也不会和 config_dir 分家。
    let config_dir = certbot_dir(a, "config_dir")?;
    let work_dir = match certbot_dir(a, "work_dir")? {
        Some(dir) => Some(dir),
        None => config_dir.as_deref().map(|dir| under(dir, "work")),
    };
    let logs_dir = match certbot_dir(a, "logs_dir")? {
        Some(dir) => Some(dir),
        None => config_dir.as_deref().map(|dir| under(dir, "logs")),
    };

    let mut argv: Vec<String> = vec![
        "certonly".into(),
        "--webroot".into(),
        "-w".into(),
        webroot.clone(),
        "-d".into(),
        domain.clone(),
        "--non-interactive".into(),
        "--agree-tos".into(),
    ];
    match email {
        Some(email) => {
            argv.push("-m".into());
            argv.push(email.to_string());
        }
        // 不给邮箱也能签，但到期提醒收不到；API 层把「推荐填」写进文案，
        // 这里只负责生成 certbot 认识的参数。
        None => argv.push("--register-unsafely-without-email".into()),
    }
    if staging {
        argv.push("--staging".into());
    }
    if let Some(server) = server {
        argv.push("--server".into());
        argv.push(server.to_string());
    }
    for (flag, dir) in [
        ("--config-dir", &config_dir),
        ("--work-dir", &work_dir),
        ("--logs-dir", &logs_dir),
    ] {
        if let Some(dir) = dir {
            argv.push(flag.to_string());
            argv.push(dir.clone());
        }
    }

    let artifact = match &config_dir {
        Some(dir) => under(dir, &format!("live/{domain}")),
        None => format!("/etc/letsencrypt/live/{domain}"),
    };
    let plan = match &ca_bundle {
        Some(bundle) => format!("REQUESTS_CA_BUNDLE={bundle} certbot {}", argv.join(" ")),
        None => format!("certbot {}", argv.join(" ")),
    };

    if dry {
        return Ok(StepOutput {
            text: format!("将申请证书 {domain}（预演不调用 certbot）"),
            fields: BTreeMap::from([
                ("domain".to_string(), domain),
                ("webroot".to_string(), webroot),
                ("artifact".to_string(), artifact),
                ("staging".to_string(), staging.to_string()),
            ]),
            plan: vec![plan],
        });
    }

    let mut spec = CmdSpec::new("certbot")
        .args(argv)
        .timeout(Duration::from_secs(300));
    if let Some(bundle) = ca_bundle {
        spec = spec.env("REQUESTS_CA_BUNDLE", bundle);
    }
    let out = runner.exec(spec).await.map_err(|e| e.to_string())?;
    if !out.success() {
        return Err(format!(
            "certbot 失败：{}（机器上装了吗？ apt install certbot）",
            first_line(&out.stderr)
        ));
    }

    // certbot 的最后三行是「保存位置 / 到期时间 / 恭喜」，给报告用。
    let lines: Vec<&str> = out.stdout.lines().collect();
    let tail = lines[lines.len().saturating_sub(3)..].join("\n");
    Ok(StepOutput {
        text: format!("证书已签发：{domain}（{artifact}）"),
        fields: BTreeMap::from([
            ("domain".to_string(), domain),
            ("webroot".to_string(), webroot),
            ("artifact".to_string(), artifact),
            ("text".to_string(), tail),
        ]),
        plan: vec![],
    })
}

// ---------------- 容器 ----------------

/// 容器名 / ID 一律过 `zaobot-docker` 的 newtype（ADR-015 决策六）。
/// 以 `-` 开头的「名字」会被 docker 当成选项，这一步必须在解析期拒掉，
/// 而不是靠后面的动作自己记得检查。
fn container_name(a: &Args<'_>, key: &str) -> Result<ContainerName, String> {
    let raw = a.req(key)?;
    ContainerName::parse(raw).map_err(|e| format!("参数 `{key}`：{e}"))
}

async fn docker_ctl(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let name = container_name(a, "container")?;
    let verb = a.req("verb")?.to_ascii_lowercase();
    // pause / unpause 与 start / stop / restart 同属「可逆状态切换」
    // （ADR-015 决策二第一档），直接执行，不额外确认。
    if !matches!(
        verb.as_str(),
        "start" | "stop" | "restart" | "pause" | "unpause"
    ) {
        return Err(format!(
            "verb 只支持 start/stop/restart/pause/unpause，收到 `{verb}`"
        ));
    }

    let name = name.as_str().to_string();
    if dry {
        return Ok(StepOutput {
            text: format!("将执行 docker {verb} {name}"),
            fields: BTreeMap::from([("container".to_string(), name.clone())]),
            plan: vec![format!("docker {verb} {name}")],
        });
    }

    let out = run(runner, "docker", &[verb.clone(), name.clone()], 180).await?;
    if !out.success() {
        return Err(docker_reason(&verb, &out.stderr));
    }

    let state = docker_state(runner, &name).await.unwrap_or_default();
    Ok(StepOutput {
        text: format!("{name} 已 {verb}，当前 {state}"),
        fields: BTreeMap::from([
            ("container".to_string(), name),
            ("state".to_string(), state),
        ]),
        plan: vec![],
    })
}

async fn docker_remove(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let name = container_name(a, "container")?.as_str().to_string();
    let force = a.bool("force", false)?;

    // ADR-015：删卷是单独动作、单独确认。这里**永远**不加 `-v` / `--volumes`，
    // 即使调用方在 args 里写了 `volumes: true` 也不认。
    if dry {
        return Ok(StepOutput {
            text: format!("将删除容器 {name}（不删任何卷）"),
            fields: BTreeMap::from([("container".to_string(), name.clone())]),
            plan: vec![format!(
                "docker rm {}{name}",
                if force { "-f " } else { "" }
            )],
        });
    }

    let mut argv = vec!["rm".to_string()];
    if force {
        argv.push("-f".into());
    }
    argv.push(name.clone());

    let out = run(runner, "docker", &argv, 180).await?;
    if !out.success() {
        return Err(docker_reason("rm", &out.stderr));
    }

    Ok(StepOutput {
        text: format!("已删除容器 {name}"),
        fields: BTreeMap::from([("container".to_string(), name)]),
        plan: vec![],
    })
}

async fn docker_status(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
) -> Result<StepOutput, String> {
    let name = container_name(a, "container")?.as_str().to_string();
    let out = run(runner, "docker", &["inspect".into(), name.clone()], 30).await?;
    if !out.success() {
        return Err(docker_reason("inspect", &out.stderr));
    }
    let v: serde_json::Value = serde_json::from_str(&out.stdout)
        .map_err(|e| format!("docker inspect 输出不是 JSON：{e}"))?;
    let get = |ptr: &str| {
        v.pointer(ptr)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };

    let state = get("/0/State/Status");
    Ok(StepOutput {
        text: format!("{name} 当前 {state}"),
        fields: BTreeMap::from([
            ("container".to_string(), name),
            ("state".to_string(), state),
            ("image".to_string(), get("/0/Config/Image")),
            ("started_at".to_string(), get("/0/State/StartedAt")),
            (
                "restarts".to_string(),
                v.pointer("/0/RestartCount")
                    .map(|x| x.to_string())
                    .unwrap_or_default(),
            ),
        ]),
        plan: vec![],
    })
}

async fn docker_logs(a: &Args<'_>, runner: &Arc<dyn CommandRunner>) -> Result<StepOutput, String> {
    let name = container_name(a, "container")?.as_str().to_string();
    let lines = a.int("lines", 50)?;
    if !(1..=2000).contains(&lines) {
        return Err("lines 应在 1-2000".into());
    }

    let out = run(
        runner,
        "docker",
        &[
            "logs".into(),
            "--tail".into(),
            lines.to_string(),
            name.clone(),
        ],
        30,
    )
    .await?;
    if !out.success() {
        return Err(docker_reason("logs", &out.stderr));
    }
    // docker logs 把容器 stdout 与 stderr 分开给，两条流拼起来才是完整日志
    let text = truncate(&format!("{}{}", out.stdout, out.stderr), 4000);

    Ok(StepOutput {
        text: format!("{name} 最近 {lines} 行"),
        fields: BTreeMap::from([("container".to_string(), name), ("text".to_string(), text)]),
        plan: vec![],
    })
}

// ---------------- 镜像 / 卷 / 网络 / compose ----------------

/// stdout 里第一条非空行。删除类动作的「结论」通常在第一行。
fn first_nonempty_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// stdout 的最后一条非空行。`docker pull` 的结论（`Status: …`）在末尾。
fn last_nonempty_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

/// `image` 参数既接受镜像引用（`nginx:1.27`）也接受镜像 ID
/// （`sha256:…` / 12 位以上十六进制）。两种都过 newtype，解析期拒绝。
fn image_arg(a: &Args<'_>) -> Result<String, String> {
    let raw = a.req("image")?;
    if let Ok(r) = ImageRef::parse(raw) {
        return Ok(r.as_str().to_string());
    }
    if let Ok(id) = ImageId::parse(raw) {
        return Ok(id.as_str().to_string());
    }
    Err(format!(
        "参数 `image` 既不是合法镜像引用，也不是镜像 ID：`{raw}`"
    ))
}

async fn docker_pull(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let image = ImageRef::parse(a.req("image")?)
        .map_err(|e| format!("参数 `image`：{e}"))?
        .as_str()
        .to_string();

    if dry {
        return Ok(StepOutput {
            text: format!("将拉取镜像 {image}"),
            fields: BTreeMap::from([("image".to_string(), image.clone())]),
            plan: vec![format!("docker pull {image}")],
        });
    }

    // 大镜像慢网络：10 分钟。其余 docker 写动作多为 180s，这里单独放宽。
    let out = run(runner, "docker", &["pull".to_string(), image.clone()], 600).await?;
    if !out.success() {
        return Err(docker_reason("pull", &out.stderr));
    }

    let line = last_nonempty_line(&out.stdout);
    Ok(StepOutput {
        text: format!("已拉取镜像 {image}"),
        fields: BTreeMap::from([("image".to_string(), image), ("stdout".to_string(), line)]),
        plan: vec![],
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PruneScope {
    DanglingImages,
    StoppedContainers,
    UnusedNetworks,
    BuildCache,
    UnusedVolumes,
}

impl PruneScope {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dangling_images" => Ok(Self::DanglingImages),
            "stopped_containers" => Ok(Self::StoppedContainers),
            "unused_networks" => Ok(Self::UnusedNetworks),
            "build_cache" => Ok(Self::BuildCache),
            "unused_volumes" => Ok(Self::UnusedVolumes),
            other => Err(format!(
                "scope 只能是 dangling_images / stopped_containers / unused_networks / build_cache / unused_volumes，收到 `{other}`"
            )),
        }
    }

    fn code(self) -> &'static str {
        match self {
            Self::DanglingImages => "dangling_images",
            Self::StoppedContainers => "stopped_containers",
            Self::UnusedNetworks => "unused_networks",
            Self::BuildCache => "build_cache",
            Self::UnusedVolumes => "unused_volumes",
        }
    }

    /// 前四个范围不碰卷：没有 `all`，没有 `-a`，也没有 `--volumes`。
    /// 唯一例外是 `unused_volumes`：固定执行 `docker volume prune -a -f`，
    /// 连命名卷一起删且不可恢复；由剧本的 danger 标记负责二次确认。
    fn argv(self) -> Vec<String> {
        let argv: &[&str] = match self {
            Self::DanglingImages => &["image", "prune", "-f"],
            Self::StoppedContainers => &["container", "prune", "-f"],
            Self::UnusedNetworks => &["network", "prune", "-f"],
            Self::BuildCache => &["builder", "prune", "-f"],
            // `-a` 不能省：没有它只会删匿名卷，命名卷仍会留下。
            Self::UnusedVolumes => &["volume", "prune", "-a", "-f"],
        };
        argv.iter().map(|arg| (*arg).to_string()).collect()
    }
}

async fn docker_prune(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let scope = PruneScope::parse(a.req("scope")?)?;
    let argv = scope.argv();
    let command = format!("docker {}", argv.join(" "));

    if dry {
        let text = if scope == PruneScope::UnusedVolumes {
            format!(
                "将执行 {command}；会删除所有未被容器使用的卷（包括命名卷），\
                 数据不可恢复，可能删掉已卸载应用仍保留的数据"
            )
        } else {
            format!("将执行 {command}；会删除当前未被使用的对象，不可恢复")
        };
        return Ok(StepOutput {
            text,
            fields: BTreeMap::from([("scope".to_string(), scope.code().to_string())]),
            plan: vec![command],
        });
    }

    // 批量清理可能扫全部层（构建缓存尤其慢），给 10 分钟。
    let out = run(runner, "docker", &argv, 600).await?;
    if !out.success() {
        return Err(docker_reason("prune", &out.stderr));
    }

    let reclaimed = out
        .stdout
        .lines()
        .map(str::trim)
        .find(|l| l.contains("Total reclaimed space"))
        .unwrap_or("")
        .to_string();
    Ok(StepOutput {
        text: if reclaimed.is_empty() {
            format!("已清理 {}", scope.code())
        } else {
            format!("已清理 {}：{reclaimed}", scope.code())
        },
        fields: BTreeMap::from([
            ("scope".to_string(), scope.code().to_string()),
            ("stdout".to_string(), reclaimed),
        ]),
        plan: vec![],
    })
}

async fn image_remove(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let image = image_arg(a)?;
    let force = a.bool("force", false)?;

    if dry {
        return Ok(StepOutput {
            text: format!("将删除镜像 {image}"),
            fields: BTreeMap::from([("image".to_string(), image.clone())]),
            plan: vec![format!(
                "docker image rm {}{image}",
                if force { "-f " } else { "" }
            )],
        });
    }

    let mut argv = vec!["image".to_string(), "rm".to_string()];
    if force {
        argv.push("-f".into());
    }
    argv.push(image.clone());

    let out = run(runner, "docker", &argv, 120).await?;
    if !out.success() {
        return Err(docker_reason("image rm", &out.stderr));
    }
    Ok(StepOutput {
        text: format!("已删除镜像 {image}"),
        fields: BTreeMap::from([
            ("image".to_string(), image),
            ("stdout".to_string(), first_nonempty_line(&out.stdout)),
        ]),
        plan: vec![],
    })
}

async fn volume_remove(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let volume = VolumeName::parse(a.req("volume")?)
        .map_err(|e| format!("参数 `volume`：{e}"))?
        .as_str()
        .to_string();

    if dry {
        // 卷里的数据没有第二份。预演必须把这句话说在最显眼的位置，
        // 而不是只给一条 `docker volume rm`。
        return Ok(StepOutput {
            text: format!("将删除数据卷 {volume}，其中的数据不可恢复"),
            fields: BTreeMap::from([("volume".to_string(), volume.clone())]),
            plan: vec![format!("docker volume rm {volume}")],
        });
    }

    let out = run(
        runner,
        "docker",
        &["volume".into(), "rm".into(), volume.clone()],
        120,
    )
    .await?;
    if !out.success() {
        return Err(docker_reason("volume rm", &out.stderr));
    }
    Ok(StepOutput {
        text: format!("已删除数据卷 {volume}"),
        fields: BTreeMap::from([
            ("volume".to_string(), volume),
            ("stdout".to_string(), first_nonempty_line(&out.stdout)),
        ]),
        plan: vec![],
    })
}

async fn network_remove(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let network = NetworkName::parse(a.req("network")?)
        .map_err(|e| format!("参数 `network`：{e}"))?
        .as_str()
        .to_string();

    if dry {
        return Ok(StepOutput {
            text: format!("将删除网络 {network}"),
            fields: BTreeMap::from([("network".to_string(), network.clone())]),
            plan: vec![format!("docker network rm {network}")],
        });
    }

    let out = run(
        runner,
        "docker",
        &["network".into(), "rm".into(), network.clone()],
        120,
    )
    .await?;
    if !out.success() {
        // 网络被容器占用时 docker 拒绝，第一行就是原因（`network ... is in use`）。
        // 不翻译成「删除失败」——那句话没有给出用户能照做的下一步。
        return Err(format!(
            "docker network rm 失败：{}",
            first_line(&out.stderr)
        ));
    }
    Ok(StepOutput {
        text: format!("已删除网络 {network}"),
        fields: BTreeMap::from([
            ("network".to_string(), network),
            ("stdout".to_string(), first_nonempty_line(&out.stdout)),
        ]),
        plan: vec![],
    })
}

async fn network_create(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let name = NetworkName::parse(a.req("name")?)
        .map_err(|e| format!("参数 `name`：{e}"))?
        .as_str()
        .to_string();

    // 低风险创建：driver 固定为 bridge，不接受任何额外 flags。
    if dry {
        return Ok(StepOutput {
            text: format!("将创建网络 {name}（driver bridge）"),
            fields: BTreeMap::from([("name".to_string(), name.clone())]),
            plan: vec![format!("docker network create --driver bridge {name}")],
        });
    }

    let out = run(
        runner,
        "docker",
        &[
            "network".into(),
            "create".into(),
            "--driver".into(),
            "bridge".into(),
            name.clone(),
        ],
        120,
    )
    .await?;
    if !out.success() {
        // 同名网络已存在时 docker 会拒绝；错误首行原样带回，不做猜测。
        return Err(docker_reason("network create", &out.stderr));
    }
    Ok(StepOutput {
        text: format!("已创建网络 {name}"),
        fields: BTreeMap::from([
            ("name".to_string(), name),
            ("stdout".to_string(), first_nonempty_line(&out.stdout)),
        ]),
        plan: vec![],
    })
}

async fn volume_create(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let name = VolumeName::parse(a.req("name")?)
        .map_err(|e| format!("参数 `name`：{e}"))?
        .as_str()
        .to_string();

    if dry {
        return Ok(StepOutput {
            text: format!("将创建数据卷 {name}"),
            fields: BTreeMap::from([("name".to_string(), name.clone())]),
            plan: vec![format!("docker volume create {name}")],
        });
    }

    let out = run(
        runner,
        "docker",
        &["volume".into(), "create".into(), name.clone()],
        120,
    )
    .await?;
    if !out.success() {
        return Err(docker_reason("volume create", &out.stderr));
    }
    Ok(StepOutput {
        text: format!("已创建数据卷 {name}"),
        fields: BTreeMap::from([
            ("name".to_string(), name),
            ("stdout".to_string(), first_nonempty_line(&out.stdout)),
        ]),
        plan: vec![],
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComposeVerb {
    Up,
    Down,
    Pull,
}

impl ComposeVerb {
    fn code(self) -> &'static str {
        match self {
            Self::Up => "up",
            Self::Down => "down",
            Self::Pull => "pull",
        }
    }

    /// 子命令与固定后缀。`down` 默认**不带 `-v`**。
    fn tail(self, remove_volumes: bool) -> Vec<String> {
        match self {
            Self::Up => vec!["up".into(), "-d".into()],
            Self::Pull => vec!["pull".into()],
            Self::Down => {
                let mut v = vec!["down".to_string()];
                if remove_volumes {
                    v.push("-v".into());
                }
                v
            }
        }
    }
}

/// 同名外部项目守卫（ADR-015 决策三）。
///
/// compose 按**项目名**认领容器：用外部已存在的项目名跑 `compose up` 会把别人的
/// 服务按新文件重建。判据是每个同名容器的工作目录标签：只要有一个不等于本次
/// `file` 的父目录，就不是面板的项目，拒绝。没有任何同名容器 → 放行（全新项目，
/// 或自管项目已停止）。
///
/// 预演也查（外部给的前提要查）。预演时 docker 不可用只加一行提示、不失败；
/// 真跑时查询失败则整步失败——不能在不知道的情况下继续。
async fn ensure_compose_project_owned(
    project: &str,
    file: &str,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<Option<String>, String> {
    let expected = crate::engine::normalize_lexical(file)
        .parent()
        .map(std::path::Path::to_path_buf)
        .ok_or_else(|| format!("compose 文件的父目录不可用：{file}"))?;

    let argv = vec![
        "ps".to_string(),
        "-a".to_string(),
        "--filter".to_string(),
        format!("label=com.docker.compose.project={project}"),
        "--format".to_string(),
        "{{json .}}".to_string(),
    ];

    let query = run(runner, "docker", &argv, 30).await;

    let unavailable = |reason: String| {
        if dry {
            Ok(Some(format!("未能检查是否存在同名的外部项目（{reason}）")))
        } else {
            Err(format!(
                "无法确认是否已有同名的 Compose 项目 `{project}`（{reason}）；未做任何改动"
            ))
        }
    };

    let out = match query {
        Ok(out) if out.success() => out,
        Ok(out) => return unavailable(docker_reason("ps", &out.stderr)),
        Err(err) => return unavailable(err),
    };

    let containers = match parse_containers(&out.stdout) {
        Ok(containers) => containers,
        Err(err) => return unavailable(format!("docker ps 输出无法解析：{err}")),
    };

    for container in &containers {
        let working_dir = container
            .compose_working_dir
            .as_deref()
            .unwrap_or("")
            .trim();
        // 工作目录标签为空 = 不知道它是谁的 → 按「不是面板的」拒绝。
        if working_dir.is_empty() {
            return Err(format!(
                "已有同名的 Compose 项目 `{project}`（工作目录为空）不是由面板创建的，\
                 面板不会接管或修改它。请换一个项目名。"
            ));
        }
        if crate::engine::normalize_lexical(working_dir) != expected {
            return Err(format!(
                "已有同名的 Compose 项目 `{project}`（工作目录 `{working_dir}`）\
                 不是由面板创建的，面板不会接管或修改它。请换一个项目名。"
            ));
        }
    }

    Ok(None)
}

/// 只读的前置检查：`compose_apply` 在 `ensure_dir` 之前用它，让拒绝发生在
/// 写文件之前。动作本身不写任何路径（`guard::written_paths` 对它返回空）。
async fn compose_owned(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let project = ProjectName::parse(a.req("project")?)
        .map_err(|e| format!("参数 `project`：{e}"))?
        .as_str()
        .to_string();
    let file = a.abs("file")?.as_str().to_string();

    let note = ensure_compose_project_owned(&project, &file, runner, dry).await?;
    let query = format!(
        "docker ps -a --filter label=com.docker.compose.project={project} --format {{{{json .}}}}"
    );
    let mut plan = vec![format!("检查同名外部项目：{query}")];
    if let Some(note) = &note {
        plan.push(note.clone());
    }

    Ok(StepOutput {
        text: match &note {
            Some(note) => note.clone(),
            None => format!("没有发现工作目录在别处的同名 Compose 项目 `{project}`，可以继续"),
        },
        fields: BTreeMap::from([
            ("project".to_string(), project),
            ("file".to_string(), file),
            (
                "checked".to_string(),
                if note.is_some() { "false" } else { "true" }.to_string(),
            ),
        ]),
        plan,
    })
}

/// 写盘前的 compose 内容安全检查（C2b A 方案）。
///
/// 只读动作：预演也执行。失败时后续 `mkdir_p` / `file_write` / `docker`
/// 都不会发生。报告只含服务名与字段路径，**不回显 compose / env 内容**。
fn compose_check(a: &Args<'_>) -> Result<StepOutput, String> {
    let root = a.req("project_root")?;
    let compose = a.req("compose")?;
    let env = a.opt("env").unwrap_or("");
    let report = zaobot_appstore::safety::check_untrusted_compose(
        compose,
        std::path::Path::new(root),
        env,
        &[],
    )?;

    let seen = if report.services.is_empty() {
        "无服务".to_string()
    } else {
        report.services.join(", ")
    };
    Ok(StepOutput {
        text: format!(
            "compose 内容安全检查通过（{} 个服务：{seen}）",
            report.services.len()
        ),
        fields: BTreeMap::from([
            ("checked".to_string(), "true".to_string()),
            ("services".to_string(), report.services.join(",")),
            ("control_keys".to_string(), report.control_keys.join(",")),
        ]),
        plan: vec![format!(
            "检查 compose 内容（{} 个服务）",
            report.services.len()
        )],
    })
}

/// `docker compose pull` 的重试间隔：第 i 项是第 i+1 次重试前的等待。
///
/// 首次执行不计入重试；最多 3 次重试，最坏等待 2 + 4 + 8 = 14 秒。
const PULL_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// 最终错误里上游 stderr 片段的长度上限。拉取失败时第一行通常就是原因
/// （`manifest unknown` / `TLS handshake timeout`）；整段日志属于日志，不属于报告。
const PULL_STDERR_EXCERPT_MAX: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PullFailure {
    /// 网络抖动：重试一次可能就过。
    Transient,
    /// 认证失败、镜像不存在、manifest 不合法：重试没有意义。
    Permanent,
}

/// 按上游 stderr 给拉取失败分类。
///
/// docker 对「认证失败」和「网络超时」都返回退出码 1，退出码分不出来，只能读文本。
/// **未知错误一律按永久处理**：没有证据表明它瞬态，就不要把一次写操作多跑几遍。
fn classify_pull_failure(stderr: &str) -> PullFailure {
    let s = stderr.to_ascii_lowercase();

    // 永久错误先判：同一段文本里同时出现 `unauthorized` 与 `EOF` 时不该重试。
    const PERMANENT: &[&str] = &[
        "unauthorized",
        "authentication required",
        "authentication failed",
        "no basic auth credentials",
        "permission denied",
        "access denied",
        "pull access denied",
        "requested access to the resource is denied",
        "insufficient_scope",
        "not found",
        "repository does not exist",
        "no such image",
        "manifest unknown",
        "manifest invalid",
        "invalid manifest",
        "no matching manifest",
        "manifest verification failed",
        "invalid reference format",
        "may require 'docker login'",
    ];
    if PERMANENT.iter().any(|p| s.contains(p)) {
        return PullFailure::Permanent;
    }

    // 瞬态只认这几类：网络超时、5xx、连接重置/中断、EOF。
    const TRANSIENT: &[&str] = &[
        "timeout",
        "timed out",
        "context deadline exceeded",
        "tls handshake",
        "i/o timeout",
        "connection reset",
        "reset by peer",
        "connection refused",
        "connection aborted",
        "connection closed",
        "broken pipe",
        "unexpected eof",
        "network is unreachable",
        "no route to host",
        "temporary failure in name resolution",
        "500 internal server error",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
        "received unexpected http status: 5",
    ];
    if TRANSIENT.iter().any(|p| s.contains(p)) || has_eof_token(&s) {
        return PullFailure::Transient;
    }

    PullFailure::Permanent
}

/// stderr 里独立的 `EOF` 记号（Docker 常把 EOF 单独放在行尾，前面没有 `unexpected`）。
fn has_eof_token(s: &str) -> bool {
    s.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| tok == "eof")
}

/// 报告/错误里保留的上游 stderr 片段：首条非空行，截断到
/// [`PULL_STDERR_EXCERPT_MAX`] 字符。
fn pull_stderr_excerpt(stderr: &str) -> String {
    truncate(&first_nonempty_line(stderr), PULL_STDERR_EXCERPT_MAX)
}

fn pull_failure_message(attempts: usize, stderr: &str) -> String {
    let excerpt = pull_stderr_excerpt(stderr);
    if excerpt.is_empty() {
        format!("docker compose pull 失败（{attempts} 次尝试，上游没有输出）")
    } else {
        format!("docker compose pull 失败（{attempts} 次尝试）：{excerpt}")
    }
}

/// 执行 `docker compose pull`，只对瞬态失败重试。
///
/// `backoff[i]` 是第 i+1 次重试前的等待，长度即最大重试次数；生产用
/// [`PULL_RETRY_DELAYS`]（2/4/8s），测试传零时长避免真睡 14 秒。
/// 执行器本身的错误（spawn 失败、面板侧超时）不重试：没有上游输出可分类。
async fn compose_pull_with_retry(
    runner: &Arc<dyn CommandRunner>,
    argv: &[String],
    timeout_secs: u64,
    backoff: &[Duration],
) -> Result<CmdOutput, String> {
    let mut attempt = 0usize;
    loop {
        attempt += 1;
        let out = run(runner, "docker", argv, timeout_secs).await?;
        if out.success() {
            if attempt > 1 {
                tracing::info!("docker compose pull 第 {attempt} 次尝试成功");
            }
            return Ok(out);
        }

        let failure = classify_pull_failure(&out.stderr);
        let retry_delay = if failure == PullFailure::Transient {
            backoff.get(attempt - 1).copied()
        } else {
            None
        };
        let Some(delay) = retry_delay else {
            return Err(pull_failure_message(attempt, &out.stderr));
        };

        let excerpt = pull_stderr_excerpt(&out.stderr);
        tracing::warn!(
            "docker compose pull 第 {attempt} 次尝试瞬态失败，{}s 后重试：{excerpt}",
            delay.as_secs()
        );
        tokio::time::sleep(delay).await;
    }
}

/// compose 的三种写操作。`file` 的「必须在面板 compose 根之下」由 **engine**
/// 在步骤执行前校验（动作拿不到 data_dir），这里只负责拼 argv。
async fn compose_ctl(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    verb: ComposeVerb,
) -> Result<StepOutput, String> {
    compose_ctl_with_backoff(a, runner, dry, verb, &PULL_RETRY_DELAYS).await
}

/// `pull_backoff` 只对 `compose pull` 生效；up/down 永远单次执行，语义不变。
async fn compose_ctl_with_backoff(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    verb: ComposeVerb,
    pull_backoff: &[Duration],
) -> Result<StepOutput, String> {
    let project = ProjectName::parse(a.req("project")?)
        .map_err(|e| format!("参数 `project`：{e}"))?
        .as_str()
        .to_string();
    let file = a.abs("file")?.as_str().to_string();
    // 只有 down 认 remove_volumes；up / pull 传了也不理。
    let remove_volumes = if verb == ComposeVerb::Down {
        a.bool("remove_volumes", false)?
    } else {
        false
    };

    // pull 只拉镜像，不认领容器；up / down 会按项目名操作容器，必须先过守卫。
    let ownership_note = if verb == ComposeVerb::Pull {
        None
    } else {
        ensure_compose_project_owned(&project, &file, runner, dry).await?
    };

    let mut argv = vec![
        "compose".to_string(),
        "-f".to_string(),
        file.clone(),
        "-p".to_string(),
        project.clone(),
    ];
    argv.extend(verb.tail(remove_volumes));
    let command = format!("docker {}", argv.join(" "));

    if dry {
        let mut plan = vec![command.clone()];
        if let Some(note) = &ownership_note {
            plan.push(note.clone());
        }
        let text = match (verb, remove_volumes) {
            (ComposeVerb::Up, _) => format!("将启动项目 {project}（{command}）"),
            (ComposeVerb::Pull, _) => format!("将拉取项目 {project} 的镜像（{command}）"),
            (ComposeVerb::Down, true) => {
                let note = "将同时删除项目的命名卷，数据不可恢复";
                plan.push(note.to_string());
                format!("将停止并移除项目 {project} 的容器；{note}")
            }
            (ComposeVerb::Down, false) => {
                format!("将停止并移除项目 {project} 的容器（保留命名卷）")
            }
        };
        return Ok(StepOutput {
            text,
            fields: BTreeMap::from([("project".to_string(), project), ("file".to_string(), file)]),
            plan,
        });
    }

    // pull 是唯一会重试的 compose 写操作：Docker Hub/网络的瞬态失败很常见，
    // 而 up/down 重试可能重复执行半完成的动作，语义不变、保持单次。
    let out = match verb {
        ComposeVerb::Pull => compose_pull_with_retry(runner, &argv, 600, pull_backoff).await?,
        ComposeVerb::Up | ComposeVerb::Down => {
            let out = run(runner, "docker", &argv, 600).await?;
            if !out.success() {
                return Err(docker_reason(
                    &format!("compose {}", verb.code()),
                    &out.stderr,
                ));
            }
            out
        }
    };

    // compose 的输出可能很长（构建日志）；报告里只留前 4 KB。
    let output = truncate(&format!("{}{}", out.stdout, out.stderr), 4096);
    Ok(StepOutput {
        text: match (verb, remove_volumes) {
            (ComposeVerb::Up, _) => format!("项目 {project} 已启动"),
            (ComposeVerb::Pull, _) => format!("项目 {project} 的镜像已更新"),
            (ComposeVerb::Down, true) => {
                format!("项目 {project} 已停止并移除容器（含命名卷）")
            }
            (ComposeVerb::Down, false) => format!("项目 {project} 已停止并移除容器"),
        },
        fields: BTreeMap::from([
            ("project".to_string(), project),
            ("file".to_string(), file),
            ("stdout".to_string(), output),
            ("removed_volumes".to_string(), remove_volumes.to_string()),
        ]),
        plan: vec![],
    })
}

// ---------------- 应用商店（ADR-025） ----------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Deploy,
    Redeploy,
}

impl AppMode {
    fn parse(raw: Option<&str>) -> Result<Self, String> {
        match raw.unwrap_or("deploy").trim().to_ascii_lowercase().as_str() {
            "deploy" => Ok(Self::Deploy),
            "redeploy" => Ok(Self::Redeploy),
            other => Err(format!("mode 只能是 deploy / redeploy，收到 `{other}`")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Deploy => "deploy",
            Self::Redeploy => "redeploy",
        }
    }
}

fn app_manifest(a: &Args<'_>) -> Result<zaobot_appstore::Manifest, String> {
    let id = a.req("app")?;
    app_catalog::get(id).ok_or_else(|| {
        let ids: Vec<&str> = app_catalog::SOURCES.iter().map(|(id, _)| *id).collect();
        format!("catalog 里没有应用 `{id}`（可用：{}）", ids.join(" / "))
    })
}

fn app_secret_values(
    manifest: &zaobot_appstore::Manifest,
    values: &BTreeMap<String, String>,
) -> Vec<String> {
    manifest
        .params
        .iter()
        .filter(|p| p.kind == AppParamType::Password)
        .filter_map(|p| values.get(&p.key).cloned())
        .filter(|v| !v.is_empty())
        .collect()
}

fn redact_app(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        out = out.replace(secret.as_str(), "<redacted>");
    }
    out
}

/// 实例 `.env` 里的参数值（用于 `app_destroy` 的端口引用检查）。
fn app_instance_values(
    manifest: &zaobot_appstore::Manifest,
    env_text: &str,
) -> BTreeMap<String, String> {
    let mut values = app_params::defaults(manifest);
    for (k, v) in app_params::env_values(env_text) {
        values.insert(k, v);
    }
    values
}

async fn backup_prev(path: &str) -> Result<bool, String> {
    match tokio::fs::metadata(path).await {
        Ok(m) if m.is_file() => {
            let prev = format!("{path}.prev");
            tokio::fs::copy(path, &prev)
                .await
                .map_err(|e| format!("备份 {prev} 失败：{e}"))?;
            Ok(true)
        }
        Ok(_) => Err(format!("{path} 不是普通文件，拒绝覆盖")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("读取 {path} 失败：{e}")),
    }
}

async fn restore_prev(path: &str, had_prev: bool) {
    let prev = format!("{path}.prev");
    if had_prev {
        if let Err(e) = tokio::fs::rename(&prev, path).await {
            tracing::warn!(path = %path, error = %e, "恢复 .prev 失败");
        }
    } else {
        let _ = tokio::fs::remove_file(path).await;
    }
    let _ = tokio::fs::remove_file(&prev).await;
}

/// 原子写：同目录临时文件 + rename。`mode` 只有 `.env` 会传 `0600`。
async fn write_atomic(path: &str, bytes: &[u8], mode: Option<u32>) -> Result<(), String> {
    let tmp = format!("{path}.zaobot-tmp");
    tokio::fs::write(&tmp, bytes)
        .await
        .map_err(|e| format!("写临时文件 {tmp} 失败：{e}"))?;
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) =
            tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).await
        {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("设置 {path} 权限失败：{e}"));
        }
    }
    #[cfg(not(unix))]
    let _ = mode;
    tokio::fs::rename(&tmp, path).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("重命名到 {path} 失败：{e}")
    })
}

struct DeployRollback<'a> {
    runner: &'a Arc<dyn CommandRunner>,
    instance: &'a str,
    dir: &'a str,
    compose_file: &'a str,
    env_file: &'a str,
    created_dir: bool,
    up_attempted: bool,
    compose_backed: bool,
    env_backed: bool,
    compose_written: bool,
    env_written: bool,
}

async fn cleanup_deploy(ctx: DeployRollback<'_>) -> Vec<String> {
    let mut notes = Vec::new();
    if ctx.up_attempted {
        let argv = vec![
            "compose".to_string(),
            "-f".to_string(),
            ctx.compose_file.to_string(),
            "-p".to_string(),
            ctx.instance.to_string(),
            "down".to_string(),
        ];
        match run(ctx.runner, "docker", &argv, 180).await {
            Ok(out) if out.success() => notes.push("已 compose down（保留命名卷）".to_string()),
            Ok(out) => notes.push(format!("compose down 失败：{}", first_line(&out.stderr))),
            Err(e) => notes.push(format!("compose down 未执行：{e}")),
        }
    }
    if ctx.created_dir {
        match tokio::fs::remove_dir_all(ctx.dir).await {
            Ok(()) => notes.push("已删除本次创建的实例目录".to_string()),
            Err(e) => notes.push(format!("删除实例目录失败：{e}")),
        }
    } else {
        if ctx.compose_backed || ctx.compose_written {
            restore_prev(ctx.compose_file, ctx.compose_backed).await;
        }
        if ctx.env_backed || ctx.env_written {
            restore_prev(ctx.env_file, ctx.env_backed).await;
        }
        if ctx.compose_backed || ctx.compose_written || ctx.env_backed || ctx.env_written {
            notes.push("已恢复上一版 compose/.env（.prev）".to_string());
        }
    }
    notes
}

/// 用 `.env` 的真实值校验 compose：`-f -` 从 stdin 读内容，`cwd` 指向实例
/// 目录让 compose 找到 `.env`。`--quiet` 保证成功时不回显插值后的机密。
async fn compose_validate_stdin(
    runner: &Arc<dyn CommandRunner>,
    dir: &str,
    instance: &str,
    compose: &str,
    secrets: &[String],
) -> Result<(), String> {
    let spec = CmdSpec::new("docker")
        .args(["compose", "-f", "-", "-p", instance, "config", "--quiet"])
        .stdin(compose.as_bytes().to_vec())
        .cwd(dir.to_string())
        .timeout(Duration::from_secs(60));
    match runner.exec(spec).await {
        Ok(out) if out.success() => Ok(()),
        Ok(out) => {
            let reason = first_line(&out.stderr);
            let reason = redact_app(&reason, secrets);
            Err(if reason.is_empty() {
                format!("docker compose config 失败（退出码 {}）", out.code)
            } else {
                format!("docker compose config 失败：{reason}")
            })
        }
        Err(e) => Err(format!("docker compose config 没有跑起来：{e}")),
    }
}

async fn app_compose(
    runner: &Arc<dyn CommandRunner>,
    dir: &str,
    instance: &str,
    tail: &[&str],
    timeout_secs: u64,
) -> Result<CmdOutput, String> {
    let mut args = vec![
        "compose".to_string(),
        "-f".to_string(),
        format!("{dir}/compose.yaml"),
        "-p".to_string(),
        instance.to_string(),
    ];
    args.extend(tail.iter().map(|s| s.to_string()));
    let spec = CmdSpec::new("docker")
        .args(args)
        .cwd(dir.to_string())
        .timeout(Duration::from_secs(timeout_secs));
    runner
        .exec(spec)
        .await
        .map_err(|e| format!("docker compose 没有跑起来：{e}"))
}

/// `ss -ltn` 的本地端口集合。只读，用于安装前的宿主端口预检。
fn parse_listen_ports(text: &str) -> BTreeSet<u16> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("LISTEN") {
            continue;
        }
        fields.next();
        fields.next();
        let Some(local) = fields.next() else {
            continue;
        };
        if let Some((_, port)) = local.rsplit_once(':')
            && let Ok(port) = port.parse::<u16>()
        {
            out.insert(port);
        }
    }
    out
}

async fn host_listen_ports(runner: &Arc<dyn CommandRunner>) -> Result<BTreeSet<u16>, String> {
    let out = run(runner, "ss", &["-ltn".to_string()], 10).await?;
    if !out.success() {
        return Err(format!("ss -ltn 失败：{}", first_line(&out.stderr)));
    }
    Ok(parse_listen_ports(&out.stdout))
}

fn http_status_ok(head: &str) -> bool {
    let line = head.lines().next().unwrap_or("");
    let mut parts = line.split_whitespace();
    let proto = parts.next().unwrap_or("");
    let code = parts
        .next()
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    proto.starts_with("HTTP/") && (200..400).contains(&code)
}

async fn http_health_probe(port: u16, path: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let connect = tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
    )
    .await;
    let Ok(Ok(mut stream)) = connect else {
        return false;
    };
    let req = format!("GET {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).await.is_err() {
        return false;
    }
    let mut buf = [0u8; 256];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await;
    match read {
        Ok(Ok(n)) if n > 0 => http_status_ok(&String::from_utf8_lossy(&buf[..n])),
        _ => false,
    }
}

async fn tcp_health_probe(port: u16) -> bool {
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}

async fn wait_app_health(h: &zaobot_appstore::ResolvedHealth) -> bool {
    wait_app_health_for(h, h.timeout_secs).await
}

/// 与 [`wait_app_health`] 相同，但允许测试用更短的等待窗口。
async fn wait_app_health_for(h: &zaobot_appstore::ResolvedHealth, timeout_secs: u64) -> bool {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let ok = match h.kind {
            zaobot_appstore::HealthKind::Http => http_health_probe(h.port, &h.path).await,
            zaobot_appstore::HealthKind::Tcp => tcp_health_probe(h.port).await,
        };
        if ok {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
}

fn app_volumes(manifest: &zaobot_appstore::Manifest, instance: &str) -> Vec<String> {
    manifest
        .volumes
        .iter()
        .map(|v| format!("{instance}_{v}"))
        .collect()
}

/// 从镜像引用里取 tag 的主版本号。处理 `registry:port/name:tag`、镜像加速
/// 前缀，以及 `19-alpine` / `8.12-alpine` / `v1.12.0` / `2.5.13` 这类 tag。
/// 没有 tag、digest-only、或 tag 不以数字开头 → `None`（调用方按 fail-closed
/// 处理）。
fn image_tag_major(image: &str) -> Option<u64> {
    let image = image.trim();
    if image.is_empty() || image.contains('@') {
        return None;
    }
    // tag 只可能出现在最后一个 `/` 之后；registry 的 `host:port` 不能误判。
    let slash = image.rfind('/');
    let colon = image.rfind(':')?;
    if slash.is_some_and(|s| colon < s) {
        return None;
    }
    zaobot_appstore::manifest::version_major(&image[colon + 1..])
}

/// 旧 compose 里所有 `image:` 的值（按出现顺序）。不做 YAML 解析：实例
/// compose 由面板渲染，结构固定；这里只需识别顶格的 `image:` 行。
fn compose_image_values(compose: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in compose.lines() {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let Some(rest) = trimmed.strip_prefix("image:") else {
            continue;
        };
        // `image:foo` 是标量而不是 image 键。
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            continue;
        }
        let value = rest.trim();
        let token = value.split_whitespace().next().unwrap_or("");
        let token = token.trim_matches(['"', '\'']);
        // 空值也保留，让守卫按「无法识别」fail-closed。
        out.push(token.to_string());
    }
    out
}

/// redeploy 的主版本守卫：比较旧 compose 与新版渲染结果的镜像主版本。
///
/// - 旧 compose 不存在：不拦截（`app_status` 指引用户用 redeploy 修复缺失的
///   compose，这条路径不能被堵死）。
/// - 旧 compose 存在但没有可识别的 image / 主版本：拒绝（fail-closed）。
/// - 新旧主版本集合不同：拒绝原地重新部署，提示新建实例迁移。
///
/// 必须在写 compose/.env 与执行任何 `docker compose` 之前调用；dry-run
/// 也要先过这里。
async fn check_redeploy_major_version(
    compose_file: &str,
    new_images: &[String],
) -> Result<(), String> {
    let old_compose = match tokio::fs::read_to_string(compose_file).await {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("读取旧 compose {compose_file} 失败：{e}")),
    };
    let old_images = compose_image_values(&old_compose);
    if old_images.is_empty() {
        return Err(format!(
            "无法确认旧实例的镜像主版本：{compose_file} 中没有可识别的 image。\
             为避免把未知旧数据卷交给新主版本，已拒绝重新部署；请人工确认旧镜像版本后再操作。"
        ));
    }

    let mut old_majors = BTreeSet::new();
    for image in &old_images {
        let Some(major) = image_tag_major(image) else {
            return Err(format!(
                "无法确认旧镜像 `{image}` 的主版本（tag 不是数字开头或缺少 tag）。\
                 为避免把未知旧数据卷交给新主版本，已拒绝重新部署；请人工确认旧镜像版本后再操作。"
            ));
        };
        old_majors.insert(major);
    }

    let mut new_majors = BTreeSet::new();
    for image in new_images {
        let Some(major) = image_tag_major(image) else {
            return Err(format!(
                "无法确认新版镜像 `{image}` 的主版本，已拒绝原地重新部署；请人工确认。"
            ));
        };
        new_majors.insert(major);
    }

    if old_majors != new_majors {
        return Err(format!(
            "主版本升级不能原地重新部署：旧镜像 {}，新镜像 {}。\n\
             请先备份，在应用商店用新实例名安装新版并迁移数据。",
            old_images.join(", "),
            new_images.join(", ")
        ));
    }
    Ok(())
}

fn app_deploy_preview(
    manifest: &zaobot_appstore::Manifest,
    mode: AppMode,
    instance: &str,
    dir: &str,
    rendered: &zaobot_appstore::RenderedCompose,
    ownership_note: Option<&str>,
) -> StepOutput {
    let compose_file = format!("{dir}/compose.yaml");
    let env_file = format!("{dir}/.env");
    let volumes = app_volumes(manifest, instance);
    let verb = if mode == AppMode::Deploy {
        "将部署"
    } else {
        "将重新部署"
    };
    let mut plan = Vec::new();
    if mode == AppMode::Deploy {
        plan.push(format!("mkdir -p {dir}"));
    } else {
        plan.push(format!("backup {compose_file} -> {compose_file}.prev"));
        plan.push(format!("backup {env_file} -> {env_file}.prev"));
    }
    plan.push(format!(
        "write {compose_file} (compose 模板, {} 字节, mode 0644)",
        rendered.compose.len()
    ));
    plan.push(format!(
        "write {env_file} (0600；字段：{}；值不展示)",
        rendered.env_keys.join(", ")
    ));
    plan.push(format!(
        "docker compose -f - -p {instance} config --quiet  # 用 .env 校验，不落盘"
    ));
    plan.push(format!(
        "docker compose -f {compose_file} -p {instance} up -d"
    ));
    if let Some(h) = &rendered.health {
        plan.push(format!(
            "等待健康检查 127.0.0.1:{} {}（最多 {}s）",
            h.port, h.path, h.timeout_secs
        ));
    }
    if let Some(note) = ownership_note {
        plan.push(note.to_string());
    }

    let volume_text = if volumes.is_empty() {
        "无".to_string()
    } else {
        volumes.join(", ")
    };
    let mut text = format!(
        "{verb} {} {}（实例 {instance}，mode {}）：服务 {}；镜像 {}；端口 {}；卷 {volume_text}。\
         写入 {compose_file} 与 {env_file}（字段：{}；值不展示）。",
        manifest.name,
        manifest.version,
        mode.as_str(),
        rendered.facts.services.join(", "),
        rendered.facts.images.join(", "),
        rendered
            .ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        rendered.env_keys.join(", ")
    );
    if mode == AppMode::Redeploy {
        text.push_str("旧 compose/.env 会备份为 .prev，命名卷保留。");
    }
    if let Some(mirror) = &rendered.image_mirror {
        text.push_str(&format!("镜像加速：{mirror}（第三方代理不校验镜像内容）。"));
    }
    StepOutput {
        text,
        fields: BTreeMap::from([
            ("app".to_string(), manifest.id.clone()),
            ("instance".to_string(), instance.to_string()),
            ("mode".to_string(), mode.as_str().to_string()),
            ("dir".to_string(), dir.to_string()),
            ("compose".to_string(), compose_file),
            ("env".to_string(), env_file),
            (
                "ports".to_string(),
                rendered
                    .ports
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            ("services".to_string(), rendered.facts.services.join(",")),
            ("images".to_string(), rendered.facts.images.join(",")),
            ("volumes".to_string(), volumes.join(",")),
            ("env_keys".to_string(), rendered.env_keys.join(",")),
            (
                "image_mirror".to_string(),
                rendered.image_mirror.clone().unwrap_or_default(),
            ),
        ]),
        plan,
    }
}

async fn app_deploy(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    app_deploy_with_health_timeout(a, runner, dry, None).await
}

/// `app_deploy` 的实现。`health_timeout` 只给测试用：成功部署后容器端口
/// 不监听时，测试需要一个短窗口验证失败清理，而不是等待 catalog 的
/// 60/120 秒。生产入口 [`app_deploy`] 永远传 `None`。
async fn app_deploy_with_health_timeout(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    health_timeout: Option<u64>,
) -> Result<StepOutput, String> {
    let manifest = app_manifest(a)?;
    let mode = AppMode::parse(a.opt("mode"))?;
    let data_dir = a.abs("data_dir")?.as_str().to_string();
    let raw_instance = a
        .opt("instance")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(manifest.id.as_str());
    let instance = ProjectName::parse(raw_instance)
        .map_err(|e| format!("参数 `instance`：{e}"))?
        .as_str()
        .to_string();

    let dir = app_render::instance_dir(&data_dir, &instance)?;
    let compose_file = format!("{dir}/compose.yaml");
    let env_file = format!("{dir}/.env");

    // redeploy 必须在 resolve 之前读现有 .env：口令留空 = 沿用现有值，
    // 镜像加速参数缺省 = 沿用 ZAOBOT_IMAGE_MIRROR。deploy 不读任何旧文件。
    let existing_env = if mode == AppMode::Redeploy {
        tokio::fs::read_to_string(&env_file)
            .await
            .unwrap_or_default()
    } else {
        String::new()
    };
    let existing_values = app_params::env_values(&existing_env);

    let mut provided = app_params::parse_json(a.opt("params").unwrap_or("{}"))?;
    if mode == AppMode::Redeploy {
        for p in &manifest.params {
            if p.kind != AppParamType::Password {
                continue;
            }
            let blank = provided.get(&p.key).is_none_or(|v| v.trim().is_empty());
            if blank {
                match existing_values.get(&p.key).filter(|v| !v.is_empty()) {
                    Some(value) => {
                        provided.insert(p.key.clone(), value.clone());
                    }
                    // 没有旧值就不要塞空串，让 required 校验照常报错。
                    None => {
                        provided.remove(&p.key);
                    }
                }
            }
        }
    }

    let values = app_params::resolve(&manifest, &provided)?;
    let secrets = app_secret_values(&manifest, &values);

    // 镜像加速：显式参数（可能是空字符串 = 官方源）优先；参数缺省时
    // redeploy 沿用实例 .env，deploy 缺省即官方源。
    let mirror_arg = a.explicit("image_mirror").map(str::to_string);
    let mirror = match mode {
        AppMode::Deploy => mirror_arg,
        AppMode::Redeploy => match mirror_arg {
            Some(value) => Some(value),
            None => existing_values
                .get("ZAOBOT_IMAGE_MIRROR")
                .filter(|v| !v.is_empty())
                .cloned(),
        },
    };
    let rendered = app_render::render_with_mirror(
        &manifest,
        &instance,
        &data_dir,
        &values,
        mirror.as_deref(),
    )?;

    // 同名外部项目守卫：在写目录之前查。预演也查；docker 不可用时预演只提示。
    let ownership_note =
        ensure_compose_project_owned(&instance, &compose_file, runner, dry).await?;

    let dir_exists = tokio::fs::metadata(&dir)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false);
    match (mode, dir_exists) {
        (AppMode::Deploy, true) => {
            return Err(format!(
                "实例目录已存在：{dir}。要继续管理它请用 mode=redeploy；要换名字请改 instance"
            ));
        }
        (AppMode::Redeploy, false) => {
            return Err(format!(
                "redeploy 需要现有实例目录：{dir} 不存在。首次安装请用 mode=deploy"
            ));
        }
        _ => {}
    }

    // redeploy 的主版本守卫：必须在 dry-run 返回、写 compose/.env 与执行
    // 任何 `docker compose` 之前。新部署（mode=deploy）不受影响。
    if mode == AppMode::Redeploy {
        check_redeploy_major_version(&compose_file, &rendered.facts.images).await?;
    }

    if dry {
        return Ok(app_deploy_preview(
            &manifest,
            mode,
            &instance,
            &dir,
            &rendered,
            ownership_note.as_deref(),
        ));
    }

    // 宿主端口预检。redeploy 的端口本来就被自己占着，跳过。
    let mut warnings = Vec::new();
    if mode == AppMode::Deploy {
        match host_listen_ports(runner).await {
            Ok(listen) => {
                if let Some(port) = rendered.ports.iter().find(|p| listen.contains(p)) {
                    return Err(format!(
                        "宿主端口 {port} 已被占用；请换一个端口后再安装（未做任何改动）"
                    ));
                }
            }
            Err(e) => warnings.push(format!("未能检查宿主端口占用（{e}）")),
        }
    }

    let mut created_dir = false;
    let mut compose_backed = false;
    let mut env_backed = false;
    let mut compose_written = false;
    let mut env_written = false;
    let mut up_attempted = false;

    let outcome: Result<(), String> = async {
        if mode == AppMode::Deploy {
            tokio::fs::create_dir_all(&dir)
                .await
                .map_err(|e| format!("创建实例目录 {dir} 失败：{e}"))?;
            created_dir = true;
        } else {
            compose_backed = backup_prev(&compose_file).await?;
            env_backed = backup_prev(&env_file).await?;
        }

        write_atomic(&compose_file, rendered.compose.as_bytes(), None).await?;
        compose_written = true;
        write_atomic(&env_file, rendered.env.as_bytes(), Some(0o600)).await?;
        env_written = true;

        compose_validate_stdin(runner, &dir, &instance, &rendered.compose, &secrets).await?;

        up_attempted = true;
        let out = app_compose(runner, &dir, &instance, &["up", "-d"], 600).await?;
        if !out.success() {
            return Err(format!(
                "docker compose up 失败：{}",
                redact_app(&first_line(&out.stderr), &secrets)
            ));
        }

        if let Some(health) = &rendered.health {
            let timeout_secs = health_timeout.unwrap_or(health.timeout_secs);
            if !wait_app_health_for(health, timeout_secs).await {
                return Err(format!(
                    "健康检查超时：127.0.0.1:{} {}（{}s）",
                    health.port, health.path, timeout_secs
                ));
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = outcome {
        let notes = cleanup_deploy(DeployRollback {
            runner,
            instance: &instance,
            dir: &dir,
            compose_file: &compose_file,
            env_file: &env_file,
            created_dir,
            up_attempted,
            compose_backed,
            env_backed,
            compose_written,
            env_written,
        })
        .await;
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("；{}", notes.join("；"))
        };
        return Err(format!("{err}{notes}"));
    }

    let volumes = app_volumes(&manifest, &instance);
    let mut text = format!(
        "已{} {} {}（实例 {instance}）：服务 {}；镜像 {}；端口 {}；卷 {}。目录：{dir}",
        if mode == AppMode::Deploy {
            "部署"
        } else {
            "重新部署"
        },
        manifest.name,
        manifest.version,
        rendered.facts.services.join(", "),
        rendered.facts.images.join(", "),
        rendered
            .ports
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        if volumes.is_empty() {
            "无".to_string()
        } else {
            volumes.join(", ")
        }
    );
    if mode == AppMode::Redeploy {
        text.push_str("（上一版 compose/.env 已备份为 .prev）");
    }
    if !warnings.is_empty() {
        text.push_str(&format!("；{}", warnings.join("；")));
    }

    Ok(StepOutput {
        text,
        fields: BTreeMap::from([
            ("app".to_string(), manifest.id.clone()),
            ("instance".to_string(), instance),
            ("version".to_string(), manifest.version.clone()),
            ("mode".to_string(), mode.as_str().to_string()),
            ("dir".to_string(), dir),
            ("compose".to_string(), compose_file),
            ("env".to_string(), env_file),
            (
                "ports".to_string(),
                rendered
                    .ports
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
            ("services".to_string(), rendered.facts.services.join(",")),
            ("images".to_string(), rendered.facts.images.join(",")),
            ("volumes".to_string(), volumes.join(",")),
            (
                "image_mirror".to_string(),
                rendered.image_mirror.clone().unwrap_or_default(),
            ),
            (
                "port_check".to_string(),
                if warnings.is_empty() {
                    "ok".into()
                } else {
                    "unavailable".into()
                },
            ),
        ]),
        plan: vec![],
    })
}

async fn app_destroy(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let manifest = app_manifest(a)?;
    let data_dir = a.abs("data_dir")?.as_str().to_string();
    let raw_instance = a
        .opt("instance")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(manifest.id.as_str());
    let instance = ProjectName::parse(raw_instance)
        .map_err(|e| format!("参数 `instance`：{e}"))?
        .as_str()
        .to_string();
    let purge = a.bool("purge", false)?;

    let dir = app_render::instance_dir(&data_dir, &instance)?;
    let compose_file = format!("{dir}/compose.yaml");
    let env_file = format!("{dir}/.env");
    if !tokio::fs::metadata(&dir)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Err(format!("实例目录不存在：{dir}（没有可卸载的实例）"));
    }
    if !tokio::fs::metadata(&compose_file)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false)
    {
        return Err(format!(
            "实例缺少 compose.yaml：{compose_file}（无法安全停止）"
        ));
    }

    let env_text = tokio::fs::read_to_string(&env_file)
        .await
        .unwrap_or_default();
    let values = app_instance_values(&manifest, &env_text);
    let ports = app_params::ports_of(&manifest, &values).unwrap_or_default();
    let volumes = app_volumes(&manifest, &instance);

    if purge && !ports.is_empty() {
        let site_root = std::path::Path::new(&data_dir).join("nginx");
        let idx = zaobot_sites::scan(site_root).await;
        let refs = zaobot_appstore::referencing_sites(&idx.sites, &ports);
        if !refs.is_empty() {
            let domains: Vec<&str> = refs.iter().map(|s| s.domain.as_str()).collect();
            return Err(format!(
                "实例端口 {} 仍被站点引用：{}。请先改这些站点的反代上游，再彻底删除",
                ports
                    .iter()
                    .map(|p| p.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                domains.join(", ")
            ));
        }
    }

    let mut plan = vec![format!(
        "docker compose -f {compose_file} -p {instance} down{}",
        if purge { " --volumes" } else { "" }
    )];
    if purge {
        plan.push(format!("rm -rf {dir}"));
    }
    if !ports.is_empty() {
        plan.push(format!(
            "检查站点引用：kind=proxy 的上游端口命中 {}",
            ports
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    let volume_text = if volumes.is_empty() {
        "无".to_string()
    } else {
        volumes.join(", ")
    };
    let text = if purge {
        format!(
            "将彻底删除实例 {instance}：停止容器、删除命名卷 {volume_text} 与目录 {dir}，数据不可恢复"
        )
    } else {
        format!("将停止并移除实例 {instance} 的容器；命名卷 {volume_text} 与目录 {dir} 保留")
    };

    let fields = BTreeMap::from([
        ("app".to_string(), manifest.id.clone()),
        ("instance".to_string(), instance.clone()),
        ("dir".to_string(), dir.clone()),
        (
            "ports".to_string(),
            ports
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(","),
        ),
        ("volumes".to_string(), volumes.join(",")),
        ("purged".to_string(), purge.to_string()),
        ("removed_volumes".to_string(), purge.to_string()),
    ]);

    if dry {
        return Ok(StepOutput { text, fields, plan });
    }

    let down_tail: &[&str] = if purge {
        &["down", "--volumes"]
    } else {
        &["down"]
    };
    let out = app_compose(runner, &dir, &instance, down_tail, 600).await?;
    if !out.success() {
        return Err(docker_reason("compose down", &out.stderr));
    }

    if purge {
        tokio::fs::remove_dir_all(&dir)
            .await
            .map_err(|e| format!("容器与卷已删除，但目录 {dir} 删除失败：{e}"))?;
    }

    Ok(StepOutput {
        text: if purge {
            format!("已彻底删除实例 {instance}（容器、命名卷与目录）")
        } else {
            format!("已停止并移除实例 {instance} 的容器（命名卷与目录保留）")
        },
        fields,
        plan: vec![],
    })
}

/// 已安装实例的公共校验与路径推导（`app_start` / `app_stop` / `app_update`）。
///
/// 动作层不持有 `Db`：实例登记在 server 的 `sync_app_after_run` 里（B-05）。
/// 这里把「实例已登记」落成「`<data_dir>/apps/<instance>` 与 `compose.yaml`
/// 都在」——两者缺一都说明实例已被移除或从未安装，启停只会变成对一个不存在
/// 项目的空操作。目录与文件名都由动作按实例名重新推导，不接受任意路径。
struct InstalledApp {
    manifest: zaobot_appstore::Manifest,
    instance: String,
    data_dir: String,
    dir: String,
    compose_file: String,
    env_file: String,
}

async fn installed_app(a: &Args<'_>) -> Result<InstalledApp, String> {
    let manifest = app_manifest(a)?;
    let data_dir = a.abs("data_dir")?.as_str().to_string();
    let raw_instance = a
        .opt("instance")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(manifest.id.as_str());
    let instance = ProjectName::parse(raw_instance)
        .map_err(|e| format!("参数 `instance`：{e}"))?
        .as_str()
        .to_string();

    let dir = app_render::instance_dir(&data_dir, &instance)?;
    let compose_file = format!("{dir}/compose.yaml");
    let env_file = format!("{dir}/.env");

    if !tokio::fs::metadata(&dir)
        .await
        .map(|m| m.is_dir())
        .unwrap_or(false)
    {
        return Err(format!(
            "实例目录不存在：{dir}（实例 {instance} 未登记；请先用 app_deploy 安装）"
        ));
    }
    if !tokio::fs::metadata(&compose_file)
        .await
        .map(|m| m.is_file())
        .unwrap_or(false)
    {
        return Err(format!(
            "实例缺少 compose.yaml：{compose_file}（无法启停；请改用 app_deploy 重新部署）"
        ));
    }

    Ok(InstalledApp {
        manifest,
        instance,
        data_dir,
        dir,
        compose_file,
        env_file,
    })
}

fn app_ctl_fields(
    app: &InstalledApp,
    ports: &[u16],
    status: &str,
    health: &str,
) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("app".to_string(), app.manifest.id.clone()),
        ("instance".to_string(), app.instance.clone()),
        ("dir".to_string(), app.dir.clone()),
        ("compose".to_string(), app.compose_file.clone()),
        (
            "ports".to_string(),
            ports
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(","),
        ),
        ("status".to_string(), status.to_string()),
        ("health".to_string(), health.to_string()),
    ])
}

fn health_kind_label(health: &Option<zaobot_appstore::ResolvedHealth>) -> &'static str {
    match health {
        Some(zaobot_appstore::ResolvedHealth {
            kind: zaobot_appstore::HealthKind::Http,
            ..
        }) => "http",
        Some(zaobot_appstore::ResolvedHealth {
            kind: zaobot_appstore::HealthKind::Tcp,
            ..
        }) => "tcp",
        None => "none",
    }
}

/// `app_start`：复用实例现有的 `compose.yaml` 与 `.env`，只 `compose up -d`。
///
/// **不重写任何文件。** 重新部署（`app_deploy mode=redeploy`）才会渲染并备份
/// `.prev`；启停必须是「口令不用重新输入」的那条路径（B-07 的动机）。
/// 失败不回滚：已有容器、卷、目录都保持现状，错误消息里说清楚这一点。
async fn app_start(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let app = installed_app(a).await?;

    // 健康检查的端口来自 manifest 模板（如 `${PORT}`），值在 `.env` 里。
    // 渲染是纯内存操作：不写盘，也不执行 compose。渲染失败说明实例的 .env
    // 与当前 manifest 对不上，此时启动后无法做健康检查，直接拒绝比假装健康好。
    let env_text = tokio::fs::read_to_string(&app.env_file)
        .await
        .unwrap_or_default();
    let values = app_instance_values(&app.manifest, &env_text);
    let secrets = app_secret_values(&app.manifest, &values);
    let rendered = app_render::render(&app.manifest, &app.instance, &app.data_dir, &values)
        .map_err(|e| {
            format!(
                "实例 {} 的 .env 与当前 manifest 不一致，无法启动：{e}",
                app.instance
            )
        })?;
    let ports = rendered.ports.clone();
    let health = rendered.health.clone();
    let health_kind = health_kind_label(&health);

    let mut plan = vec![format!(
        "docker compose -f {} -p {} up -d",
        app.compose_file, app.instance
    )];
    if let Some(h) = &health {
        plan.push(format!(
            "等待健康检查 127.0.0.1:{} {}（最多 {}s）",
            h.port, h.path, h.timeout_secs
        ));
    }
    let fields = app_ctl_fields(&app, &ports, "running", health_kind);

    if dry {
        let health_note = if health.is_some() {
            "，并按 manifest 做健康检查"
        } else {
            ""
        };
        return Ok(StepOutput {
            text: format!(
                "将启动实例 {}（{} {}）：复用现有 compose.yaml/.env（不重写）；docker compose up -d{health_note}。",
                app.instance, app.manifest.name, app.manifest.version
            ),
            fields,
            plan,
        });
    }

    let out = app_compose(runner, &app.dir, &app.instance, &["up", "-d"], 600).await?;
    if !out.success() {
        return Err(format!(
            "docker compose up 失败：{}；容器未回滚（已有容器保持现状，未删除任何数据）",
            redact_app(&first_line(&out.stderr), &secrets)
        ));
    }
    if let Some(h) = &health {
        if !wait_app_health(h).await {
            return Err(format!(
                "健康检查超时：127.0.0.1:{} {}（{}s）；容器未回滚（不会自动停止或删除，请查看日志）",
                h.port, h.path, h.timeout_secs
            ));
        }
    }

    let health_note = if health.is_some() {
        "，健康检查通过"
    } else {
        "，manifest 未声明健康检查"
    };
    Ok(StepOutput {
        text: format!(
            "已启动实例 {}（{} {}）：docker compose up -d；compose.yaml/.env 未改动{health_note}。",
            app.instance, app.manifest.name, app.manifest.version
        ),
        fields,
        plan: vec![],
    })
}

/// `app_stop`：`docker compose stop`——只停容器，不删容器、网络、卷与目录。
///
/// 用 `stop` 而不是 `down`：卸载（`app_destroy`）才会 `down`。停止后容器仍在，
/// `app_start` 能原地再启动，数据卷不受影响。
async fn app_stop(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let app = installed_app(a).await?;

    let env_text = tokio::fs::read_to_string(&app.env_file)
        .await
        .unwrap_or_default();
    let values = app_instance_values(&app.manifest, &env_text);
    let secrets = app_secret_values(&app.manifest, &values);
    let ports = app_params::ports_of(&app.manifest, &values).unwrap_or_default();

    let plan = vec![format!(
        "docker compose -f {} -p {} stop",
        app.compose_file, app.instance
    )];
    let fields = app_ctl_fields(&app, &ports, "stopped", "none");

    if dry {
        return Ok(StepOutput {
            text: format!(
                "将停止实例 {} 的容器：docker compose stop；容器保留（可再启动），compose.yaml/.env 不重写。",
                app.instance
            ),
            fields,
            plan,
        });
    }

    let out = app_compose(runner, &app.dir, &app.instance, &["stop"], 600).await?;
    if !out.success() {
        return Err(format!(
            "docker compose stop 失败：{}；容器未回滚（已有容器保持现状）",
            redact_app(&first_line(&out.stderr), &secrets)
        ));
    }

    Ok(StepOutput {
        text: format!(
            "已停止实例 {} 的容器；容器保留（可用 app_start 再启动），compose.yaml/.env 未改动。",
            app.instance
        ),
        fields,
        plan: vec![],
    })
}

/// `app_update`：`docker compose pull` 当前固定 tag，再 `up -d` 重建容器。
///
/// **不重写 compose.yaml/.env**：镜像加速地址从现有 `.env` 的
/// `ZAOBOT_IMAGE_MIRROR` 读出，只用于在内存里渲染端口/健康检查。升级 catalog
/// 版本（例如换 tag）仍然走 `app_deploy mode=redeploy`。
/// 失败不回滚：pull 失败时旧容器原封不动；up 失败时同样不自动 down。
async fn app_update(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let app = installed_app(a).await?;

    let env_text = tokio::fs::read_to_string(&app.env_file)
        .await
        .unwrap_or_default();
    let values = app_instance_values(&app.manifest, &env_text);
    let secrets = app_secret_values(&app.manifest, &values);
    let mirror = app_params::env_values(&env_text)
        .get("ZAOBOT_IMAGE_MIRROR")
        .filter(|v| !v.is_empty())
        .cloned();
    let rendered = app_render::render_with_mirror(
        &app.manifest,
        &app.instance,
        &app.data_dir,
        &values,
        mirror.as_deref(),
    )
    .map_err(|e| {
        format!(
            "实例 {} 的 .env 与当前 manifest 不一致，无法更新：{e}",
            app.instance
        )
    })?;
    let ports = rendered.ports.clone();
    let health = rendered.health.clone();
    let health_kind = health_kind_label(&health);

    let plan = vec![
        format!(
            "docker compose -f {} -p {} pull",
            app.compose_file, app.instance
        ),
        format!(
            "docker compose -f {} -p {} up -d",
            app.compose_file, app.instance
        ),
    ];
    let mut fields = app_ctl_fields(&app, &ports, "running", health_kind);
    fields.insert(
        "image_mirror".to_string(),
        rendered.image_mirror.clone().unwrap_or_default(),
    );

    if dry {
        return Ok(StepOutput {
            text: format!(
                "将更新实例 {}（{} {}）：拉取当前固定 tag 并重建容器，保留命名卷；compose.yaml/.env 不改写。如需升级 catalog 版本请用应用设置重新部署。",
                app.instance, app.manifest.name, app.manifest.version
            ),
            fields,
            plan,
        });
    }

    let pull = app_compose(runner, &app.dir, &app.instance, &["pull"], 600).await?;
    if !pull.success() {
        return Err(format!(
            "docker compose pull 失败：{}；未回滚（旧容器保持现状，compose.yaml/.env 未改写）",
            redact_app(&first_line(&pull.stderr), &secrets)
        ));
    }
    let up = app_compose(runner, &app.dir, &app.instance, &["up", "-d"], 600).await?;
    if !up.success() {
        return Err(format!(
            "docker compose up 失败：{}；未回滚（容器未自动停止，compose.yaml/.env 未改写）",
            redact_app(&first_line(&up.stderr), &secrets)
        ));
    }
    if let Some(h) = &health {
        if !wait_app_health(h).await {
            return Err(format!(
                "健康检查超时：127.0.0.1:{} {}（{}s）；容器未回滚（不会自动停止或删除，请查看日志）",
                h.port, h.path, h.timeout_secs
            ));
        }
    }

    let health_note = if health.is_some() {
        "，健康检查通过"
    } else {
        "，manifest 未声明健康检查"
    };
    Ok(StepOutput {
        text: format!(
            "已更新实例 {}（{} {}）：拉取当前固定 tag 并重建容器，命名卷保留；compose.yaml/.env 未改动{health_note}。",
            app.instance, app.manifest.name, app.manifest.version
        ),
        fields,
        plan: vec![],
    })
}

// ---------------- 受控运行时（ADR-025 §1.5） ----------------

/// `runtime_install`：按代码内置配方安装 Docker / PHP / Node / Nginx。
///
/// 配方、argv、下载 URL 与 sha256 全在 `crate::runtimes` 的表里；本函数只负责
/// 预演展示、逐步执行、失败即停与字段汇总。预演**不调用 runner**——任何一条
/// 「预演顺手查一下」都会让预演与真跑共享副作用，这个动作尤其不能开这个口子。
async fn runtime_install(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    // 先校验 runtime，再读宿主信息：参数错误不该依赖 /etc/os-release。
    let runtime = Runtime::parse(a.req("runtime")?)?;
    let version = a.opt("version").map(str::to_string);
    let repo_consent = a.bool("repo_consent", false)?;
    let os = OsRelease::read_system()?;
    let opts = Options {
        version,
        data_dir: a.opt("data_dir").unwrap_or("").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        system_root: "/".into(),
        repo_consent,
    };
    runtime_install_with(runtime, &os, &opts, runner, dry).await
}

/// `runtime_remove`：当前只支持 Nginx。先停止/禁用服务，再移除发行版包；
/// 不做 purge，保留 `/etc/nginx` 与站点文件。预演只列命令，不调用 runner。
async fn nginx_version_switch(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let version = a.req("version")?.trim().to_string();
    validate_package_version(&version)?;
    let os = OsRelease::read_system()?;
    if !matches!(os.family(), DistroFamily::Debian | DistroFamily::Ubuntu) {
        return Err(format!(
            "Nginx 版本切换目前只支持 Debian/Ubuntu 的发行版仓库；{} 请用系统包管理器",
            os.display()
        ));
    }
    let package = format!("nginx={version}");
    let command =
        format!("apt-get install -y --no-install-recommends --allow-downgrades {package}");
    if dry {
        return Ok(StepOutput {
            text: format!(
                "预演：在 {}（{}）上把 Nginx 切换到发行版仓库版本 {}。将执行：{command}；\
                 安装后运行 nginx -t 并 systemctl restart nginx。未执行任何命令。",
                os.display(),
                os.id,
                version
            ),
            fields: BTreeMap::from([
                ("version".into(), version.clone()),
                ("command".into(), command.clone()),
                ("dry_run".into(), "true".into()),
            ]),
            plan: vec![command, "nginx -t".into(), "systemctl restart nginx".into()],
        });
    }

    let spec = CmdSpec::new("apt-get")
        .args([
            "install".to_string(),
            "-y".to_string(),
            "--no-install-recommends".to_string(),
            "--allow-downgrades".to_string(),
            package,
        ])
        .env("DEBIAN_FRONTEND", "noninteractive")
        .timeout(Duration::from_secs(900));
    let out = runner
        .exec(spec)
        .await
        .map_err(|e| format!("安装 Nginx {version} 失败：{e}"))?;
    if !out.success() {
        return Err(format!("安装 Nginx {version} 失败：{}", cmd_failure(&out)));
    }
    let test = run(runner, "nginx", &["-t".to_string()], 30)
        .await
        .map_err(|e| format!("Nginx 已安装，但 nginx -t 无法执行：{e}"))?;
    if !test.success() {
        return Err(format!(
            "Nginx {version} 已安装，但 nginx -t 未通过；未重启服务：{}",
            cmd_failure(&test)
        ));
    }
    let restart = run(
        runner,
        "systemctl",
        &["restart".to_string(), "nginx".to_string()],
        120,
    )
    .await
    .map_err(|e| format!("Nginx {version} 已安装，但重启失败：{e}"))?;
    if !restart.success() {
        return Err(format!(
            "Nginx {version} 已安装，但 systemctl restart nginx 失败：{}",
            cmd_failure(&restart)
        ));
    }
    let version_output = run(runner, "nginx", &["-v".to_string()], 15).await;
    let detected = version_output
        .ok()
        .filter(|out| out.success())
        .and_then(|out| {
            let text = if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            };
            runtimes::parse_nginx_version(text)
        })
        .unwrap_or_else(|| version.clone());
    Ok(StepOutput {
        text: format!(
            "Nginx 已切换到发行版仓库版本 {version}（检测到 {detected}）；nginx -t 通过并已重启服务。"
        ),
        fields: BTreeMap::from([
            ("version".into(), version),
            ("nginx_version".into(), detected),
            ("status".into(), "ok".into()),
        ]),
        plan: Vec::new(),
    })
}

fn validate_package_version(raw: &str) -> Result<(), String> {
    if raw.is_empty()
        || raw.len() > 128
        || !raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".+:~_-".contains(c))
    {
        return Err(format!("包版本不合法：`{raw}`"));
    }
    Ok(())
}

async fn runtime_remove(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let runtime = Runtime::parse(a.req("runtime")?)?;
    let confirm = a.req("confirm")?.trim();
    if confirm != runtime.as_str() {
        return Err(format!(
            "卸载需要逐字输入 `{}` 确认，收到 `{}`",
            runtime.as_str(),
            confirm
        ));
    }
    let version = a
        .opt("version")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let data_dir = a.opt("data_dir").unwrap_or("").to_string();
    let os = OsRelease::read_system()?;
    match runtime {
        Runtime::Nginx => runtime_remove_with(runtime, &os, runner, dry).await,
        Runtime::Docker => docker_remove_with(&os, version.as_deref(), runner, dry).await,
        Runtime::Php => php_remove_with(&os, version.as_deref(), runner, dry).await,
        Runtime::Node => node_remove_with(version.as_deref(), &data_dir, dry),
    }
}

// ---------------- PHP 扩展管理（ADR-043） ----------------

/// 四个封闭操作。与 catalog 的 id 一样，不接受用户拼接的命令名。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PhpExtensionOp {
    Install,
    Enable,
    Disable,
    Remove,
}

impl PhpExtensionOp {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "install" => Some(Self::Install),
            "enable" => Some(Self::Enable),
            "disable" => Some(Self::Disable),
            "remove" => Some(Self::Remove),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Enable => "enable",
            Self::Disable => "disable",
            Self::Remove => "remove",
        }
    }
}

#[derive(Debug, Clone)]
struct PhpExtensionRequest {
    op: PhpExtensionOp,
    version: String,
    spec: &'static runtimes::PhpExtensionSpec,
}

/// 动作层二次校验：op/version/extension/confirm 全部在这里收口。
/// `remove` 的 confirm 必须在预演之前检查，否则预演会放行一次没有确认的卸载。
fn php_extension_args(a: &Args<'_>) -> Result<PhpExtensionRequest, String> {
    let raw = a.req("op")?.trim();
    let op = PhpExtensionOp::parse(raw)
        .ok_or_else(|| format!("参数 `op` 只能是 install/enable/disable/remove，收到 `{raw}`"))?;
    let version = validate_php_version(a.req("version")?)?;
    let extension = a.req("extension")?.trim();
    let spec = runtimes::php_extension_spec(extension).ok_or_else(|| {
        let ids = runtimes::PHP_EXTENSION_CATALOG
            .iter()
            .map(|spec| spec.id)
            .collect::<Vec<_>>()
            .join(" / ");
        format!(
            "参数 `extension` 只接受固定目录中的 id（{ids}），收到 `{extension}`；\
             不接受包名、模块名或 PECL 扩展"
        )
    })?;
    if op == PhpExtensionOp::Remove {
        // 缺失与错误都给出同一条可操作的说明；confirm 不是通用必填参数，
        // 只有 remove 需要它。
        let confirm = a.opt("confirm").unwrap_or("").trim();
        if confirm != spec.id {
            return Err(format!(
                "卸载扩展需要逐字输入 `{}` 确认，收到 `{}`",
                spec.id, confirm
            ));
        }
    }
    Ok(PhpExtensionRequest { op, version, spec })
}

/// `php_extension`：固定目录中的扩展 install / enable / disable / remove。
///
/// 先校验参数再读宿主：参数错误不该依赖 `/etc/os-release` 是否可读。
async fn php_extension(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    php_extension_args(a)?;
    let os = OsRelease::read_system()?;
    php_extension_with(&os, a, runner, dry).await
}

/// 与 `php_extension` 共用实现；`os` 由调用方注入，测试可以固定发行版。
///
/// RHEL 系首批只读：扩展随系统包管理，包名与 `/etc/php.d` 的启停语义因
/// 发行版/Remi 仓库而异，面板不猜测、不执行任何命令。未知发行版同理。
async fn php_extension_with(
    os: &OsRelease,
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let req = php_extension_args(a)?;
    match os.family() {
        DistroFamily::Debian | DistroFamily::Ubuntu => {}
        DistroFamily::Rhel => {
            return Err(format!(
                "PHP 扩展管理首批只读：{} 的扩展随系统包管理，包名与 /etc/php.d 启停语义\
                 因发行版/Remi 仓库而异；面板不执行 install/enable/disable/remove，请用宿主包管理器。",
                os.display()
            ));
        }
        DistroFamily::Unknown => {
            return Err(format!(
                "未知发行版「{}」：PHP 扩展管理只支持 Debian/Ubuntu；面板拒绝执行任何命令。",
                os.display()
            ));
        }
    }

    let PhpExtensionRequest { op, version, spec } = req;
    let package = format!("php{version}-{}", spec.package);
    let service = format!("php{version}-fpm");
    let verify_bin = format!("php{version}");
    let modules: Vec<String> = spec
        .modules
        .iter()
        .map(|module| (*module).to_string())
        .collect();

    // 固定 argv，全部由目录表与已校验的 version 拼出；没有 shell、没有 PECL、
    // 没有 apt-get update / autoremove / purge。
    let (program, args, env, timeout_secs, step_note) = match op {
        PhpExtensionOp::Install => (
            "apt-get",
            vec![
                "install".to_string(),
                "-y".to_string(),
                "--no-install-recommends".to_string(),
                package.clone(),
            ],
            vec![("DEBIAN_FRONTEND", "noninteractive")],
            900,
            format!("安装 {package}（apt-get，不装推荐包、不 update、不加仓库）"),
        ),
        PhpExtensionOp::Enable => (
            "phpenmod",
            {
                let mut args = vec!["-v".to_string(), version.clone()];
                args.extend(modules.iter().cloned());
                args
            },
            Vec::new(),
            120,
            format!("启用 ini 模块 {}", modules.join(" ")),
        ),
        PhpExtensionOp::Disable => (
            "phpdismod",
            {
                let mut args = vec!["-v".to_string(), version.clone()];
                args.extend(modules.iter().cloned());
                args
            },
            Vec::new(),
            120,
            format!("停用 ini 模块 {}", modules.join(" ")),
        ),
        PhpExtensionOp::Remove => (
            "apt-get",
            vec!["remove".to_string(), "-y".to_string(), package.clone()],
            vec![("DEBIAN_FRONTEND", "noninteractive")],
            900,
            format!("移除 {package}（不 purge、不 autoremove）"),
        ),
    };

    let primary_line = format!("{program} {}", args.join(" "));
    let reload_line = format!("systemctl reload {service}");
    let verify_line = format!("{verify_bin} -m");
    let plan = vec![
        primary_line.clone(),
        reload_line.clone(),
        verify_line.clone(),
    ];

    let make_fields =
        |completed: &[String], warnings: &[String], status: &str, loaded: Option<bool>| {
            let mut fields = BTreeMap::from([
                ("op".to_string(), op.as_str().to_string()),
                ("version".to_string(), version.clone()),
                ("extension".to_string(), spec.id.to_string()),
                ("package".to_string(), package.clone()),
                ("module".to_string(), spec.modules.join(" / ")),
                ("service".to_string(), service.clone()),
                ("commands".to_string(), plan.join("；")),
                ("completed".to_string(), completed.join("；")),
                ("warnings".to_string(), warnings.join("；")),
                ("status".to_string(), status.to_string()),
            ]);
            if let Some(loaded) = loaded {
                fields.insert(
                    "loaded".to_string(),
                    if loaded { "true" } else { "false" }.to_string(),
                );
            }
            fields
        };

    if dry {
        return Ok(StepOutput {
            text: format!(
                "预演：在 {}（{}）上对 PHP {version} 执行 {}（扩展 {}，包 {package}）。\
                 将执行：{}；reload 与 php -m 为可选步骤，失败只警告。未执行任何命令。",
                os.display(),
                os.id,
                op.as_str(),
                spec.id,
                plan.join("；")
            ),
            fields: make_fields(&[], &[], "dry_run", None),
            plan,
        });
    }

    let mut completed: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let done_label = |completed: &[String]| {
        if completed.is_empty() {
            "无".to_string()
        } else {
            completed.join("；")
        }
    };

    let mut primary = CmdSpec::new(program)
        .args(args.iter().cloned())
        .timeout(Duration::from_secs(timeout_secs));
    for (key, value) in env {
        primary = primary.env(key, value);
    }
    let out = runner
        .exec(primary)
        .await
        .map_err(|e| format!("{step_note}失败：{e}；已完成：{}", done_label(&completed)))?;
    if !out.success() {
        return Err(format!(
            "{step_note}失败：{}；已完成：{}",
            cmd_failure(&out),
            done_label(&completed)
        ));
    }
    completed.push(primary_line);

    // FPM 只 reload，不 enable/start：不改变用户的服务启用状态。服务不存在
    // 或未运行时只警告。
    let reload = CmdSpec::new("systemctl")
        .args(["reload".to_string(), service.clone()])
        .timeout(Duration::from_secs(120));
    match runner.exec(reload).await {
        Ok(out) if out.success() => completed.push(reload_line),
        Ok(out) => warnings.push(format!(
            "systemctl reload {service} 失败（继续）：{}",
            cmd_failure(&out)
        )),
        Err(e) => warnings.push(format!("systemctl reload {service} 无法执行（继续）：{e}")),
    }

    // 验证是可选步骤：包管理器成功但模块没加载，只警告并提示检查 FPM/ini，
    // 不把一次成功的安装判成失败。
    let mut loaded = None;
    let verify = CmdSpec::new(&verify_bin)
        .arg("-m")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .timeout(Duration::from_secs(60));
    match runner.exec(verify).await {
        Ok(out) if out.success() => {
            let is_loaded = runtimes::php_extension_loaded(spec, &out.stdout);
            loaded = Some(is_loaded);
            completed.push(verify_line);
            let expect_loaded = matches!(op, PhpExtensionOp::Install | PhpExtensionOp::Enable);
            match (expect_loaded, is_loaded) {
                (true, false) => warnings.push(format!(
                    "{}已成功，但 {verify_bin} -m 未看到 {}；请检查 phpenmod 的 ini 扫描目录与 FPM。",
                    step_note,
                    spec.probes.join(" / ")
                )),
                (false, true) => warnings.push(format!(
                    "{}已成功，但 {verify_bin} -m 仍显示 {} 已加载；运行中的 FPM 可能需要 reload 或重启才生效。",
                    step_note,
                    spec.probes.join(" / ")
                )),
                _ => {}
            }
        }
        Ok(out) => warnings.push(format!(
            "{verify_bin} -m 验证失败（继续）：{}",
            cmd_failure(&out)
        )),
        Err(e) => warnings.push(format!("{verify_bin} -m 验证无法执行（继续）：{e}")),
    }

    let text = match op {
        PhpExtensionOp::Install => format!(
            "PHP 扩展 {} 已安装：包 {package}；未执行 apt-get update，未添加仓库。",
            spec.id
        ),
        PhpExtensionOp::Enable => format!(
            "PHP 扩展 {} 已启用（phpenmod -v {version} {}）。",
            spec.id,
            spec.modules.join(" ")
        ),
        PhpExtensionOp::Disable => format!(
            "PHP 扩展 {} 已停用（phpdismod -v {version} {}）；可用 enable 恢复。",
            spec.id,
            spec.modules.join(" ")
        ),
        PhpExtensionOp::Remove => format!(
            "PHP 扩展 {} 的包 {package} 已移除；未 purge、未 autoremove，/etc/php/{version} 配置保留。\
             依赖该扩展的站点/应用可能受影响。",
            spec.id
        ),
    };
    let text = if warnings.is_empty() {
        text
    } else {
        format!("{text} 警告：{}", warnings.join("；"))
    };

    Ok(StepOutput {
        text,
        fields: make_fields(&completed, &warnings, "ok", loaded),
        plan: Vec::new(),
    })
}

async fn runtime_remove_with(
    runtime: Runtime,
    os: &OsRelease,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    if runtime != Runtime::Nginx {
        return Err(format!(
            "{} 暂不支持通过面板卸载；当前只提供 Nginx 卸载配方",
            runtime.label()
        ));
    }
    let steps = runtimes::nginx_remove_recipe(os.family())?;
    let commands: Vec<String> = steps.iter().map(|step| step.command()).collect();
    let packages = steps
        .iter()
        .find(|step| step.role == StepRole::Remove)
        .map(|step| step.packages().join("、"))
        .unwrap_or_default();

    if dry {
        return Ok(StepOutput {
            text: format!(
                "预演：在 {}（{}）上卸载 Nginx。将停止并禁用 nginx，移除包：{}；                 不执行 purge，保留 /etc/nginx 配置与站点文件。共 {} 步，未执行任何命令。",
                os.display(),
                os.id,
                packages,
                steps.len()
            ),
            fields: BTreeMap::from([
                ("runtime".into(), runtime.as_str().into()),
                ("distro".into(), os.display()),
                ("packages".into(), packages),
                ("commands".into(), commands.join("；")),
                ("dry_run".into(), "true".into()),
            ]),
            plan: commands,
        });
    }

    let mut completed = Vec::new();
    let mut warnings = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let result = runner
            .exec(command_spec(step))
            .await
            .map_err(|e| e.to_string())
            .and_then(|out| {
                if out.success() {
                    Ok(out)
                } else {
                    Err(cmd_failure(&out))
                }
            });
        match result {
            Ok(_) => {
                completed.push(step.note.clone());
            }
            Err(detail) if step.optional => {
                warnings.push(format!("可选步骤「{}」失败（继续）：{detail}", step.note));
            }
            Err(detail) => {
                return Err(format!(
                    "卸载在第 {} 步「{}」失败：{detail}；已完成：{}",
                    index + 1,
                    step.note,
                    if completed.is_empty() {
                        "无".to_string()
                    } else {
                        completed.join("；")
                    }
                ));
            }
        }
    }

    Ok(StepOutput {
        text: format!(
            "Nginx 已卸载：停止并禁用服务，移除包 {}；未执行 purge，/etc/nginx 配置与站点文件保留。             {}",
            packages,
            if warnings.is_empty() {
                String::new()
            } else {
                format!("警告：{}", warnings.join("；"))
            }
        ),
        fields: BTreeMap::from([
            ("runtime".into(), runtime.as_str().into()),
            ("distro".into(), os.display()),
            ("packages_removed".into(), packages),
            ("completed".into(), completed.join("；")),
            ("warnings".into(), warnings.join("；")),
            ("status".into(), "ok".into()),
        ]),
        plan: Vec::new(),
    })
}

async fn docker_remove_with(
    os: &OsRelease,
    version: Option<&str>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    if version.is_some() {
        return Err("Docker 卸载不接受版本参数".into());
    }
    let family = os.family();
    let program = remove_program(family)?;
    let candidates = docker_remove_candidates(family)?;
    if dry {
        let steps = remove_steps_for(program, &candidates, Some("docker"));
        return run_remove_steps(
            Runtime::Docker,
            os,
            steps,
            runner,
            true,
            "卸载 Docker 引擎（实际只移除已安装的候选包）",
            "",
        )
        .await;
    }
    let installed = installed_packages(runner, family).await?;
    let packages: Vec<String> = installed
        .into_iter()
        .filter(|name| candidates.iter().any(|candidate| candidate == name))
        .collect();
    if packages.is_empty() {
        return Err(format!(
            "未在系统包管理器里找到 Docker 包（候选：{}）",
            candidates.join("、")
        ));
    }
    let steps = remove_steps_for(program, &packages, Some("docker"));
    run_remove_steps(
        Runtime::Docker,
        os,
        steps,
        runner,
        false,
        "卸载 Docker 引擎",
        "Docker 引擎包已移除；/var/lib/docker 中的镜像、容器与卷未删除，daemon 与容器已停止。",
    )
    .await
}

async fn php_remove_with(
    os: &OsRelease,
    version: Option<&str>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let version = version
        .map(validate_php_version)
        .transpose()?
        .ok_or_else(|| "卸载 PHP 需要指定版本（例如 8.3）".to_string())?;
    if !matches!(os.family(), DistroFamily::Debian | DistroFamily::Ubuntu) {
        return Err(format!(
            "PHP 按版本卸载目前只支持 Debian/Ubuntu；{} 的 PHP 包名不带版本前缀",
            os.display()
        ));
    }
    let program = "apt-get";
    let prefix = format!("php{version}-");
    let service = format!("php{version}-fpm");
    if dry {
        let candidates = vec![format!("{prefix}*")];
        let steps = remove_steps_for(program, &candidates, Some(&service));
        return run_remove_steps(
            Runtime::Php,
            os,
            steps,
            runner,
            true,
            &format!("卸载 PHP {version}（实际只移除已安装的 {prefix}* 包）"),
            "",
        )
        .await;
    }
    let installed = installed_packages(runner, os.family()).await?;
    let packages: Vec<String> = installed
        .into_iter()
        .filter(|name| name.starts_with(&prefix))
        .collect();
    if packages.is_empty() {
        return Err(format!("未找到已安装的 PHP {version} 包（前缀 {prefix}）"));
    }
    let steps = remove_steps_for(program, &packages, Some(&service));
    run_remove_steps(
        Runtime::Php,
        os,
        steps,
        runner,
        false,
        &format!("卸载 PHP {version}"),
        &format!(
            "PHP {version} 包已移除；/etc/php/{version} 配置与站点文件未删除，使用该版本的站点会停止。"
        ),
    )
    .await
}

fn node_remove_with(
    version: Option<&str>,
    data_dir: &str,
    dry: bool,
) -> Result<StepOutput, String> {
    let version = version
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "卸载 Node 需要指定托管版本".to_string())?;
    let release = runtimes::node_release(version)
        .ok_or_else(|| format!("Node 版本 `{version}` 不在托管清单里"))?;
    let data_dir = runtimes::validate_data_dir(data_dir)?;
    let dir = runtimes::node_dir(&data_dir, release.version);
    let path = dir.to_string_lossy().into_owned();
    if dry {
        return Ok(StepOutput {
            text: format!(
                "预演：删除面板托管的 Node {} 目录 {}；不删除站点文件或数据库。未执行任何文件操作。",
                release.version, path
            ),
            fields: BTreeMap::from([
                ("runtime".into(), "node".into()),
                ("version".into(), release.version.to_string()),
                ("path".into(), path.clone()),
                ("dry_run".into(), "true".into()),
            ]),
            plan: vec![format!("remove directory {path}")],
        });
    }
    let meta =
        std::fs::symlink_metadata(&dir).map_err(|e| format!("无法读取托管目录 {path}：{e}"))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{path} 是软链，拒绝删除"));
    }
    if !meta.is_dir() {
        return Err(format!("{path} 不是目录，拒绝删除"));
    }
    std::fs::remove_dir_all(&dir).map_err(|e| format!("删除 {path} 失败：{e}"))?;
    Ok(StepOutput {
        text: format!(
            "Node {} 托管目录已删除：{}；站点文件与数据库未删除，使用该版本的站点会停止。",
            release.version, path
        ),
        fields: BTreeMap::from([
            ("runtime".into(), "node".into()),
            ("version".into(), release.version.to_string()),
            ("path".into(), path),
            ("status".into(), "ok".into()),
        ]),
        plan: Vec::new(),
    })
}

fn remove_program(family: DistroFamily) -> Result<&'static str, String> {
    match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => Ok("apt-get"),
        DistroFamily::Rhel => Ok("dnf"),
        DistroFamily::Unknown => Err("未知发行版：面板拒绝执行卸载配方。".into()),
    }
}

fn docker_remove_candidates(family: DistroFamily) -> Result<Vec<String>, String> {
    let names: &[&str] = match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => &[
            "docker.io",
            "docker-cli",
            "docker-compose",
            "docker-compose-v2",
            "docker-compose-plugin",
            "docker-buildx-plugin",
            "docker-ce",
            "docker-ce-cli",
            "docker-ce-rootless-extras",
        ],
        DistroFamily::Rhel => &[
            "docker-ce",
            "docker-ce-cli",
            "docker-compose-plugin",
            "docker-buildx-plugin",
        ],
        DistroFamily::Unknown => return Err("未知发行版：面板拒绝执行卸载配方。".into()),
    };
    Ok(names.iter().map(|name| (*name).to_string()).collect())
}

fn validate_php_version(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    let parts: Vec<&str> = raw.split('.').collect();
    if parts.len() != 2
        || parts.iter().any(|part| {
            part.is_empty() || part.len() > 2 || !part.chars().all(|c| c.is_ascii_digit())
        })
    {
        return Err(format!("PHP 版本格式应为 `major.minor`，收到 `{raw}`"));
    }
    Ok(raw.to_string())
}

fn remove_steps_for(program: &str, packages: &[String], service: Option<&str>) -> Vec<RecipeStep> {
    let mut steps = Vec::new();
    if let Some(service) = service {
        steps.push(RecipeStep {
            role: StepRole::ServiceStop,
            program: "systemctl".into(),
            args: vec!["stop".into(), service.into()],
            env: Vec::new(),
            note: format!("停止 {service}（服务本来未运行则只警告）"),
            optional: true,
            timeout_secs: 120,
            check: StepCheck::None,
        });
        steps.push(RecipeStep {
            role: StepRole::ServiceDisable,
            program: "systemctl".into(),
            args: vec!["disable".into(), service.into()],
            env: Vec::new(),
            note: format!("取消 {service} 开机自启（本来未启用则只警告）"),
            optional: true,
            timeout_secs: 120,
            check: StepCheck::None,
        });
    }
    let mut args = vec!["remove".to_string(), "-y".to_string()];
    args.extend(packages.iter().cloned());
    let env = if program == "apt-get" {
        vec![("DEBIAN_FRONTEND", "noninteractive")]
    } else {
        Vec::new()
    };
    steps.push(RecipeStep {
        role: StepRole::Remove,
        program: program.into(),
        args,
        env,
        note: format!(
            "移除包 {}；不执行 purge，也不执行 autoremove",
            packages.join(" ")
        ),
        optional: false,
        timeout_secs: 900,
        check: StepCheck::None,
    });
    steps
}

async fn installed_packages(
    runner: &Arc<dyn CommandRunner>,
    family: DistroFamily,
) -> Result<Vec<String>, String> {
    let (program, args): (&str, Vec<String>) = match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => {
            ("dpkg-query", vec!["-W".into(), "-f=${Package}\\n".into()])
        }
        DistroFamily::Rhel => (
            "rpm",
            vec!["-qa".into(), "--qf".into(), "%{NAME}\\n".into()],
        ),
        DistroFamily::Unknown => return Err("未知发行版：无法读取已安装包。".into()),
    };
    let out = runner
        .run(program, &args, Duration::from_secs(60))
        .await
        .map_err(|e| format!("读取已安装包失败：{e}"))?;
    if !out.success() {
        return Err(format!("读取已安装包失败：{}", cmd_failure(&out)));
    }
    Ok(out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

async fn run_remove_steps(
    runtime: Runtime,
    os: &OsRelease,
    steps: Vec<RecipeStep>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    preview_action: &str,
    success_text: &str,
) -> Result<StepOutput, String> {
    let commands: Vec<String> = steps.iter().map(RecipeStep::command).collect();
    let packages = steps
        .iter()
        .filter(|step| step.role == StepRole::Remove)
        .flat_map(|step| step.packages())
        .collect::<Vec<_>>()
        .join("、");
    if dry {
        return Ok(StepOutput {
            text: format!(
                "预演：{preview_action}。移除包：{}；不执行 purge。共 {} 步，未执行任何命令。",
                if packages.is_empty() {
                    "（无系统包）"
                } else {
                    &packages
                },
                steps.len()
            ),
            fields: BTreeMap::from([
                ("runtime".into(), runtime.as_str().into()),
                ("distro".into(), os.display()),
                ("packages".into(), packages),
                ("commands".into(), commands.join("；")),
                ("dry_run".into(), "true".into()),
            ]),
            plan: commands,
        });
    }

    let mut completed = Vec::new();
    let mut warnings = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        let result = runner
            .exec(command_spec(step))
            .await
            .map_err(|e| e.to_string())
            .and_then(|out| {
                if out.success() {
                    Ok(out)
                } else {
                    Err(cmd_failure(&out))
                }
            });
        match result {
            Ok(_) => completed.push(step.note.clone()),
            Err(detail) if step.optional => {
                warnings.push(format!("可选步骤「{}」失败（继续）：{detail}", step.note));
            }
            Err(detail) => {
                return Err(format!(
                    "卸载在第 {} 步「{}」失败：{detail}；已完成：{}",
                    index + 1,
                    step.note,
                    if completed.is_empty() {
                        "无".to_string()
                    } else {
                        completed.join("；")
                    }
                ));
            }
        }
    }
    Ok(StepOutput {
        text: format!(
            "{success_text}{}",
            if warnings.is_empty() {
                String::new()
            } else {
                format!(" 警告：{}", warnings.join("；"))
            }
        ),
        fields: BTreeMap::from([
            ("runtime".into(), runtime.as_str().into()),
            ("distro".into(), os.display()),
            ("packages_removed".into(), packages),
            ("completed".into(), completed.join("；")),
            ("warnings".into(), warnings.join("；")),
            ("status".into(), "ok".into()),
        ]),
        plan: Vec::new(),
    })
}

async fn runtime_install_with(
    runtime: Runtime,
    os: &OsRelease,
    opts: &Options,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let repo = if runtime == Runtime::Php && opts.version.is_some() {
        Some(runtimes::php_multiversion_repo(os, opts)?)
    } else {
        None
    };
    let steps = runtimes::recipe(os, runtime, opts)?;

    if dry {
        return Ok(runtime_install_preview(
            runtime,
            os,
            opts,
            &steps,
            repo.as_ref(),
        ));
    }

    // 仓库文件必须先于 apt；失败时不执行任何包操作。仓库文件保留以便重试，
    // 报告里会给出路径；不会删除或降级任何已有包。
    if let Some(repo) = &repo {
        runtimes::apply_php_repo(repo)?;
    }

    // Docker 已装则只检测与展示（ADR-025 §1.5）。这一步是只读查询，
    // 预演时不走——上面的 dry 分支已经返回。
    if runtime == Runtime::Docker
        && let Ok(out) = run(runner, "docker", &["--version".to_string()], 5).await
        && out.success()
    {
        let status = runtimes::probe_docker(runner).await;
        return Ok(docker_already_installed(runtime, os, opts, &status));
    }

    // Node 的同一版本已解包且能回答 --version：不重复下载（幂等）。
    if runtime == Runtime::Node
        && let Some(release) = opts.version.as_deref().and_then(runtimes::node_release)
    {
        let data_dir = runtimes::validate_data_dir(&opts.data_dir)?;
        let dir = runtimes::node_dir(&data_dir, release.version);
        let bin = dir.join("bin").join("node");
        if bin.is_file() {
            let bin_path = bin.to_string_lossy().into_owned();
            if let Ok(out) = run(runner, &bin_path, &["--version".to_string()], 60).await
                && out.success()
            {
                return Ok(node_already_installed(
                    runtime, os, opts, release, &dir, &out,
                ));
            }
        }
    }

    let mut fields = install_base_fields(runtime, os, opts);
    if let Some(repo) = &repo {
        fields.insert("php_package_version".into(), repo.version.clone());
        fields.insert("repo_url".into(), repo.repo_url.to_string());
        fields.insert("repo_keyring".into(), repo.key_path.clone());
        fields.insert("repo_source".into(), repo.list_path.clone());
        fields.insert("repo_fingerprint".into(), repo.fingerprint.to_string());
    }
    let mut completed: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    for (index, step) in steps.iter().enumerate() {
        let result = runner
            .exec(command_spec(step))
            .await
            .map_err(|e| e.to_string())
            .and_then(|out| {
                if out.success() {
                    runtimes::verify_output(step, &out).map(|()| out)
                } else {
                    Err(cmd_failure(&out))
                }
            });

        match result {
            Ok(out) => {
                record_step_output(step, &out, &mut fields);
                completed.push(step.note.clone());
            }
            Err(detail) => {
                if step.optional {
                    warnings.push(format!("可选步骤「{}」失败（继续）：{detail}", step.note));
                } else {
                    let mut message = install_failure(index, step, &completed, &warnings, &detail);
                    if let Some(repo) = &repo {
                        message.push_str(&repo_disclosure(repo));
                    }
                    return Err(message);
                }
            }
        }
    }

    fields.insert("completed".into(), completed.join("；"));
    fields.insert("warnings".into(), warnings.join("；"));
    fields.insert("status".into(), "ok".into());
    let mut text = install_success_text(runtime, os, &completed, &warnings, &fields);
    if let Some(repo) = &repo {
        text.push_str(&repo_disclosure(repo));
    }
    Ok(StepOutput {
        text,
        fields,
        plan: Vec::new(),
    })
}

/// SURY 仓库文件写到哪、怎么停用。成功与失败报告都要带：失败时 apt 没装成，
/// 但第三方源已经写进去了，不告诉操作者路径等于留下一个隐性配置。
fn repo_disclosure(repo: &runtimes::PhpRepo) -> String {
    format!(
        " SURY 仓库文件：keyring {}、apt source {}（{}，公钥指纹 {}）。\
         文件保留以便重试；删除这两个 ZaoBot 托管文件即可停用第三方源，已安装的包不会自动卸载。",
        repo.key_path, repo.list_path, repo.repo_url, repo.fingerprint
    )
}

fn command_spec(step: &RecipeStep) -> CmdSpec {
    let mut spec = CmdSpec::new(&step.program)
        .args(step.args.iter().cloned())
        .timeout(Duration::from_secs(step.timeout_secs));
    for (key, value) in &step.env {
        spec = spec.env(*key, *value);
    }
    spec
}

fn install_base_fields(
    runtime: Runtime,
    os: &OsRelease,
    opts: &Options,
) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::from([
        ("runtime".to_string(), runtime.as_str().to_string()),
        ("playbook".to_string(), runtime.playbook().to_string()),
        ("distro".to_string(), os.display()),
        ("distro_id".to_string(), os.id.clone()),
        (
            "distro_family".to_string(),
            os.family().as_str().to_string(),
        ),
        ("data_dir".to_string(), opts.data_dir.clone()),
    ]);
    if runtime == Runtime::Node
        && let Some(release) = opts.version.as_deref().and_then(runtimes::node_release)
    {
        fields.insert("version".into(), release.version.to_string());
        fields.insert("download_url".into(), release.url.to_string());
        fields.insert("sha256".into(), release.sha256.to_string());
        if let Ok(data_dir) = runtimes::validate_data_dir(&opts.data_dir) {
            fields.insert(
                "node_dir".into(),
                runtimes::node_dir(&data_dir, release.version)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    fields
}

fn runtime_install_preview(
    runtime: Runtime,
    os: &OsRelease,
    opts: &Options,
    steps: &[RecipeStep],
    repo: Option<&runtimes::PhpRepo>,
) -> StepOutput {
    let (required, optional) = runtimes::planned_packages(steps);
    let mut fields = install_base_fields(runtime, os, opts);
    fields.insert("dry_run".into(), "true".into());
    fields.insert("steps".into(), steps.len().to_string());
    fields.insert("packages".into(), required.join(","));
    fields.insert("optional_packages".into(), optional.join(","));
    if let Some(repo) = repo {
        fields.insert("php_package_version".into(), repo.version.clone());
        fields.insert("repo_url".into(), repo.repo_url.to_string());
        fields.insert("repo_keyring".into(), repo.key_path.clone());
        fields.insert("repo_source".into(), repo.list_path.clone());
        fields.insert("repo_fingerprint".into(), repo.fingerprint.to_string());
    }

    let packages = if required.is_empty() {
        "（无系统包）".to_string()
    } else {
        required.join("、")
    };
    let optional_text = if optional.is_empty() {
        String::new()
    } else {
        format!("；可选包：{}（失败只警告）", optional.join("、"))
    };

    let text = match runtime {
        Runtime::Docker => format!(
            "预演：在 {}（{}）上安装 Docker 引擎。将新增包：{packages}{optional_text}。\
             不写 daemon.json，不添加第三方仓库；安装后验证 `docker version --format \
             {{{{.Server.Version}}}}`。共 {} 步，未执行任何命令。",
            os.display(),
            os.id,
            steps.len()
        ),
        Runtime::Php => match repo {
            Some(repo) => format!(
                "预演：在 {}（{}）上安装 PHP {}（SURY 第三方仓库）。先写入 keyring {} 与 apt source {}（公钥指纹 {}），\
                 再 apt-get update 并安装：{packages}{optional_text}。共 {} 步，未执行任何命令。",
                os.display(),
                os.id,
                repo.version,
                repo.key_path,
                repo.list_path,
                repo.fingerprint,
                steps.len()
            ),
            None => format!(
                "预演：在 {}（{}）上安装发行版 PHP 单版本与常用扩展。将新增包：{packages}{optional_text}。\
                 多版本需要在安装对话框中选择版本并显式同意 SURY 仓库。共 {} 步，未执行任何命令。",
                os.display(),
                os.id,
                steps.len()
            ),
        },
        Runtime::Node => {
            let release = opts.version.as_deref().and_then(runtimes::node_release);
            let (version, url, sha, dir) = match release {
                Some(r) => {
                    let dir = fields.get("node_dir").cloned().unwrap_or_default();
                    (
                        r.version.to_string(),
                        r.url.to_string(),
                        r.sha256.to_string(),
                        dir,
                    )
                }
                None => (
                    opts.version.clone().unwrap_or_default(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
            };
            fields.insert("version".into(), version.clone());
            format!(
                "预演：下载 Node 官方 tarball v{version}：{url}（sha256 {sha}），解包到 {dir}。\
                 不写 /usr/local，不执行 nvm 安装脚本。共 {} 步，未执行任何命令。",
                steps.len()
            )
        }
        Runtime::Nginx => format!(
            "预演：在 {}（{}）上安装 Nginx。将新增包：{packages}{optional_text}。\
             安装只来自发行版仓库，不执行远程脚本、不添加第三方仓库；\
             可选启动服务（systemctl enable --now nginx），配置已有错误时可能启动失败、只警告；\
             安装步骤不删除、不升级已有包，卸载可在 Nginx 管理里单独执行。共 {} 步，未执行任何命令。",
            os.display(),
            os.id,
            steps.len()
        ),
    };

    let mut plan: Vec<String> = Vec::new();
    if let Some(repo) = repo {
        plan.push(format!("write {}", repo.key_path));
        plan.push(format!("write {}", repo.list_path));
    }
    plan.extend(steps.iter().map(RecipeStep::command));
    StepOutput { text, fields, plan }
}

fn docker_already_installed(
    runtime: Runtime,
    os: &OsRelease,
    opts: &Options,
    status: &runtimes::DockerStatus,
) -> StepOutput {
    let mut fields = install_base_fields(runtime, os, opts);
    fields.insert("already_installed".into(), "true".into());
    fields.insert(
        "docker_client_version".into(),
        status.client_version.clone().unwrap_or_default(),
    );
    fields.insert(
        "docker_version".into(),
        status.server_version.clone().unwrap_or_default(),
    );
    fields.insert(
        "docker_daemon".into(),
        if status.daemon_running {
            "running"
        } else {
            "unavailable"
        }
        .into(),
    );
    let client = status.client_version.as_deref().unwrap_or("未知版本");
    let daemon = if status.daemon_running {
        format!(
            "daemon 运行中（Server {}）",
            status.server_version.as_deref().unwrap_or("未知版本")
        )
    } else {
        "daemon 不可用（未启动、当前用户无权限，或 socket 不可访问）".to_string()
    };
    let compose = if status.compose_available {
        format!(
            "docker compose {}",
            status.compose_version.as_deref().unwrap_or("可用")
        )
    } else {
        "docker compose 不可用".to_string()
    };
    let text = format!(
        "Docker 已安装（Client {client}；{daemon}；{compose}）。\
         按 ADR-025「已装只检测与展示」，不重复安装，也不启停服务。"
    );
    StepOutput {
        text,
        fields,
        plan: Vec::new(),
    }
}

fn node_already_installed(
    runtime: Runtime,
    os: &OsRelease,
    opts: &Options,
    release: &runtimes::NodeRelease,
    dir: &std::path::Path,
    out: &CmdOutput,
) -> StepOutput {
    let mut fields = install_base_fields(runtime, os, opts);
    fields.insert("already_installed".into(), "true".into());
    fields.insert("version".into(), release.version.to_string());
    fields.insert("node_dir".into(), dir.to_string_lossy().into_owned());
    fields.insert("node_version".into(), first_line(&out.stdout));
    StepOutput {
        text: format!(
            "Node v{} 已托管在 {}（{}），跳过下载与解包；未写入 /usr/local。",
            release.version,
            dir.display(),
            first_line(&out.stdout)
        ),
        fields,
        plan: Vec::new(),
    }
}

fn record_step_output(step: &RecipeStep, out: &CmdOutput, fields: &mut BTreeMap<String, String>) {
    match step.role {
        StepRole::Install => {
            let packages = step.packages();
            if packages.is_empty() {
                return;
            }
            let key = if step.optional {
                "optional_installed"
            } else {
                "packages_installed"
            };
            let previous = fields.remove(key).unwrap_or_default();
            let current = packages.join(",");
            fields.insert(
                key.into(),
                if previous.is_empty() {
                    current
                } else {
                    format!("{previous},{current}")
                },
            );
        }
        StepRole::Download => {
            if let Some(url) = step.args.last() {
                fields.insert("download_url".into(), url.clone());
            }
        }
        StepRole::Checksum => {
            fields.insert("sha256_verified".into(), "true".into());
        }
        StepRole::VerifyDocker => {
            fields.insert("docker_version".into(), first_line(&out.stdout));
        }
        StepRole::ComposeProbe => {
            fields.insert("compose_version".into(), first_line(&out.stdout));
        }
        StepRole::VerifyPhp => {
            fields.insert("php_version".into(), first_line(&out.stdout));
        }
        StepRole::VerifyFpm => {
            fields.insert("php_fpm_version".into(), first_line(&out.stdout));
        }
        StepRole::SocketProbe => {
            let sockets = out
                .stdout
                .lines()
                .map(str::trim)
                .filter(|line| line.ends_with(".sock"))
                .collect::<Vec<_>>()
                .join(",");
            fields.insert("php_sockets".into(), sockets);
        }
        StepRole::VerifyNode => {
            fields.insert("node_version".into(), first_line(&out.stdout));
        }
        StepRole::ServiceStart => {
            let line = first_line(&out.stdout);
            fields.insert(
                "nginx_service".into(),
                if line.is_empty() {
                    "enabled".to_string()
                } else {
                    line
                },
            );
        }
        StepRole::ServiceStop | StepRole::ServiceDisable => {}
        StepRole::Remove => {
            let packages = step.packages();
            fields.insert("packages_removed".into(), packages.join(","));
        }
        StepRole::StartPhpFpm => {
            let line = first_line(&out.stdout);
            fields.insert(
                "php_fpm_service".into(),
                if line.is_empty() {
                    "enabled".to_string()
                } else {
                    line
                },
            );
        }
        StepRole::VerifyNginx => {
            // nginx -v 的版本与警告都在 stderr；stdout 为空是正常的。
            let text = if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            };
            fields.insert(
                "nginx_version".into(),
                runtimes::parse_nginx_version(text).unwrap_or_else(|| first_line(text)),
            );
        }
        StepRole::Mkdir | StepRole::Extract | StepRole::RepoUpdate => {}
    }
}

fn cmd_failure(out: &CmdOutput) -> String {
    let text = if out.stderr.trim().is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    let line = first_line(text);
    if line.is_empty() {
        format!("退出码 {}", out.code)
    } else {
        format!("退出码 {}：{line}", out.code)
    }
}

fn install_failure(
    index: usize,
    step: &RecipeStep,
    completed: &[String],
    warnings: &[String],
    detail: &str,
) -> String {
    let done = if completed.is_empty() {
        "无".to_string()
    } else {
        completed.join("；")
    };
    let warning = if warnings.is_empty() {
        String::new()
    } else {
        format!("；警告：{}", warnings.join("；"))
    };
    format!(
        "第 {} 步（{}）失败：{detail}{warning}；已完成：{done}。\
         按 ADR-021 安装配方未自动卸载或回滚已完成的包；Nginx 可在管理里显式卸载。",
        index + 1,
        step.note
    )
}

fn install_success_text(
    runtime: Runtime,
    os: &OsRelease,
    completed: &[String],
    warnings: &[String],
    fields: &BTreeMap<String, String>,
) -> String {
    let done = if completed.is_empty() {
        "无步骤".to_string()
    } else {
        format!("{} 步（{}）", completed.len(), completed.join("；"))
    };
    let mut text = format!(
        "已在 {}（{}）上完成 {}：{done}。",
        os.display(),
        os.id,
        runtime.label()
    );
    if let Some(version) = fields.get("docker_version").filter(|v| !v.is_empty()) {
        text.push_str(&format!(" Docker daemon 版本 {version}。"));
    }
    if let Some(compose) = fields.get("compose_version").filter(|v| !v.is_empty()) {
        text.push_str(&format!(" docker compose {compose}。"));
    }
    if let Some(version) = fields.get("php_version").filter(|v| !v.is_empty()) {
        text.push_str(&format!(" {version}。"));
    }
    if let Some(version) = fields.get("node_version").filter(|v| !v.is_empty()) {
        text.push_str(&format!(" 托管 Node {version}。"));
    }
    if let Some(version) = fields.get("nginx_version").filter(|v| !v.is_empty()) {
        text.push_str(&format!(" Nginx {version}。"));
    }
    if !warnings.is_empty() {
        text.push_str(&format!(" 警告：{}。", warnings.join("；")));
    }
    text.push_str(" 按 ADR-021 安装配方不执行 remove/upgrade/autoremove；运行时卸载是独立动作。");
    text
}

/// `runtime_status`：只读。四个探测互不阻塞、互不失败，异常只进 notes。
async fn runtime_status(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
) -> Result<StepOutput, String> {
    let data_dir = a.opt("data_dir").unwrap_or("");
    let status = runtimes::probe_status(runner, data_dir).await;
    let (text, fields) = runtime_status_view(&status);
    Ok(StepOutput {
        text,
        fields,
        plan: Vec::new(),
    })
}

fn runtime_status_view(status: &runtimes::StatusReport) -> (String, BTreeMap<String, String>) {
    let mut fields = BTreeMap::new();
    fields.insert(
        "docker_installed".into(),
        status.docker.installed.to_string(),
    );
    fields.insert(
        "docker_daemon".into(),
        if status.docker.daemon_running {
            "running"
        } else if status.docker.installed {
            "unavailable"
        } else {
            "absent"
        }
        .into(),
    );
    fields.insert(
        "docker_client_version".into(),
        status.docker.client_version.clone().unwrap_or_default(),
    );
    fields.insert(
        "docker_version".into(),
        status.docker.server_version.clone().unwrap_or_default(),
    );
    fields.insert(
        "compose_version".into(),
        status.docker.compose_version.clone().unwrap_or_default(),
    );
    fields.insert("php_installed".into(), status.php.installed.to_string());
    fields.insert(
        "php_version".into(),
        status.php.cli_version.clone().unwrap_or_default(),
    );
    fields.insert(
        "php_fpm_version".into(),
        status.php.fpm_version.clone().unwrap_or_default(),
    );
    fields.insert(
        "php_versions".into(),
        status
            .php
            .versions
            .iter()
            .map(|row| row.version.clone())
            .collect::<Vec<_>>()
            .join(","),
    );
    fields.insert(
        "php_fpm_states".into(),
        status
            .php
            .versions
            .iter()
            .map(|row| format!("{}={}", row.fpm_unit, row.fpm_state))
            .collect::<Vec<_>>()
            .join(","),
    );
    fields.insert(
        "php_socket_dir".into(),
        status.php.socket_dir.clone().unwrap_or_default(),
    );
    fields.insert("node_installed".into(), status.node.installed.to_string());
    fields.insert(
        "node_versions".into(),
        status
            .node
            .versions
            .iter()
            .map(|row| row.version.clone())
            .collect::<Vec<_>>()
            .join(","),
    );
    fields.insert("node_root".into(), status.node.root.clone());
    fields.insert("nginx_installed".into(), status.nginx.installed.to_string());
    fields.insert(
        "nginx_version".into(),
        status.nginx.version.clone().unwrap_or_default(),
    );
    fields.insert("nginx_running".into(), status.nginx.running.to_string());
    let notes: Vec<String> = status
        .docker
        .notes
        .iter()
        .chain(status.php.notes.iter())
        .chain(status.node.notes.iter())
        .chain(status.nginx.notes.iter())
        .cloned()
        .collect();
    fields.insert("notes".into(), notes.join("；"));

    let docker = if status.docker.daemon_running {
        format!(
            "Docker：daemon 运行中（Server {}，Client {}，compose {}）",
            status.docker.server_version.as_deref().unwrap_or("未知"),
            status.docker.client_version.as_deref().unwrap_or("未知"),
            if status.docker.compose_available {
                status.docker.compose_version.as_deref().unwrap_or("可用")
            } else {
                "不可用"
            }
        )
    } else if status.docker.installed {
        format!(
            "Docker：客户端 {}，daemon 不可用",
            status.docker.client_version.as_deref().unwrap_or("未知")
        )
    } else {
        "Docker：未检测到".to_string()
    };

    let php = if status.php.installed || !status.php.versions.is_empty() {
        let rows = status
            .php
            .versions
            .iter()
            .map(|row| format!("{}（{} {}）", row.version, row.fpm_unit, row.fpm_state))
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "PHP：CLI {}；FPM {}；版本 {}",
            status.php.cli_version.as_deref().unwrap_or("未知"),
            status.php.fpm_version.as_deref().unwrap_or("未知"),
            if rows.is_empty() {
                "未发现".to_string()
            } else {
                rows
            }
        )
    } else {
        "PHP：未检测到".to_string()
    };

    let node = if status.node.versions.is_empty() {
        format!("Node 托管：无（{}）", status.node.root)
    } else {
        format!(
            "Node 托管：{}",
            status
                .node
                .versions
                .iter()
                .map(|row| {
                    format!(
                        "{}{}",
                        row.version,
                        if row.bin_present {
                            ""
                        } else {
                            "（缺 bin/node）"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join("、")
        )
    };

    let nginx = if status.nginx.installed {
        format!(
            "Nginx：{}；服务{}",
            status.nginx.version.as_deref().unwrap_or("版本未知"),
            if status.nginx.running {
                "运行中"
            } else {
                "未运行"
            }
        )
    } else {
        "Nginx：未检测到".to_string()
    };

    (format!("{docker}；{php}；{node}；{nginx}"), fields)
}
/// Go 模板里的 `{{.State.Status}}` 会与剧本的变量语法打架。
async fn docker_state(runner: &Arc<dyn CommandRunner>, name: &str) -> Result<String, String> {
    let out = run(runner, "docker", &["inspect".into(), name.to_string()], 30).await?;
    if !out.success() {
        return Ok(String::new());
    }
    let v: serde_json::Value = serde_json::from_str(&out.stdout).map_err(|e| e.to_string())?;
    Ok(v.pointer("/0/State/Status")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string())
}

fn docker_reason(verb: &str, stderr: &str) -> String {
    let s = stderr.to_ascii_lowercase();
    if s.contains("permission denied") {
        "无权访问 docker daemon（需要 root 或在 docker 组里）".into()
    } else if s.contains("no such container") {
        "没有这个容器".into()
    } else if s.contains("cannot connect to the docker daemon") {
        "docker daemon 没有运行".into()
    } else {
        format!("docker {verb} 失败：{}", first_line(stderr))
    }
}

// ---------------- 配置文件 ----------------

/// 配置文件的权限只能是这两档：普通文件，或只有属主可读的机密文件。
/// 允许任意 mode 会让「0644 写成 0777」这种事故没有任何提示。
fn parse_mode(raw: Option<&str>) -> Result<u32, String> {
    match raw.unwrap_or("0644") {
        "0644" => Ok(0o644),
        "0600" => Ok(0o600),
        other => Err(format!("mode 只支持 0644 与 0600，收到 `{other}`")),
    }
}

async fn file_write(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    let content = a.req("content")?.to_string();
    let mode = parse_mode(a.opt("mode"))?;

    if content.len() > 256 * 1024 {
        return Err("content 超过 256KB，配置文件不该这么大".into());
    }
    if let Some(parent) = std::path::Path::new(path.as_str()).parent() {
        if !dry && !parent.exists() {
            return Err(format!(
                "父目录不存在：{}（先加一步 mkdir_p）",
                parent.display()
            ));
        }
    }

    let stamp = crate::time::now_secs();
    let backup = format!("{}.bak-zaobot-{stamp}", path.as_str());

    if dry {
        return Ok(StepOutput {
            text: format!("将写入 {}（{} 字节）", path.as_str(), content.len()),
            fields: BTreeMap::from([
                ("path".to_string(), path.as_str().to_string()),
                ("backup".to_string(), backup.clone()),
                ("bytes".to_string(), content.len().to_string()),
            ]),
            plan: vec![format!(
                "write {} ({} bytes, mode {:o})",
                path.as_str(),
                content.len(),
                mode
            )],
        });
    }

    // 先备份：改配置不回滚等于赌博
    let existed = tokio::fs::metadata(path.as_str()).await.is_ok();
    if existed {
        tokio::fs::copy(path.as_str(), &backup)
            .await
            .map_err(|e| format!("备份 {backup} 失败：{e}"))?;
    }

    // 原子写：临时文件 + rename。中途断电不会留下半个配置文件。
    let tmp = format!("{}.zaobot-tmp", path.as_str());
    tokio::fs::write(&tmp, content.as_bytes())
        .await
        .map_err(|e| format!("写临时文件失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).await;
    }
    tokio::fs::rename(&tmp, path.as_str()).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("重命名到 {} 失败：{e}", path.as_str())
    })?;

    Ok(StepOutput {
        text: if existed {
            format!("已写入 {}（原文件备份为 {}）", path.as_str(), backup)
        } else {
            format!("已创建 {}", path.as_str())
        },
        fields: BTreeMap::from([
            ("path".to_string(), path.as_str().to_string()),
            (
                "backup".to_string(),
                if existed { backup } else { String::new() },
            ),
            ("bytes".to_string(), content.len().to_string()),
        ]),
        plan: vec![],
    })
}

/// 原子写 `.env`。三条硬约束：
///
/// 1. 只写文件名恰好为 `.env` 的路径（动作不能被用来把任意内容写进任意白名单文件）。
/// 2. 内容为空 = 没有要给的环境变量 → 跳过，不创建空文件。
/// 3. **内容永远不进 text / fields / plan / 错误消息**：报告与 SSE 会把这些
///    原样带给前端，`.env` 里的值通常就是数据库口令与 API Key。
async fn env_write(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    let content = a.0.get("content").map(String::as_str).unwrap_or_default();

    let Some(name) = std::path::Path::new(path.as_str())
        .file_name()
        .and_then(|n| n.to_str())
    else {
        return Err(format!("参数 `path` 不是文件路径：{}", path.as_str()));
    };
    if name != ".env" {
        return Err(format!(
            "env_write 只允许写 .env（收到文件名 `{name}`）；路径：{}",
            path.as_str()
        ));
    }

    if content.is_empty() {
        return Ok(StepOutput {
            text: "未提供 .env 内容，跳过".to_string(),
            fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
            plan: vec![],
        });
    }
    if content.len() > 256 * 1024 {
        return Err(".env 内容超过 256KB".into());
    }

    if dry {
        return Ok(StepOutput {
            text: "将写入 .env（内容不展示）".to_string(),
            fields: BTreeMap::from([
                ("path".to_string(), path.as_str().to_string()),
                ("bytes".to_string(), content.len().to_string()),
            ]),
            plan: vec![],
        });
    }

    if let Some(parent) = std::path::Path::new(path.as_str()).parent()
        && !parent.exists()
    {
        return Err(format!(
            "父目录不存在：{}（先加一步 mkdir_p）",
            parent.display()
        ));
    }

    // 原子写：临时文件 + rename；不备份旧 .env——旧文件里同样是机密，
    // 复制一份只会多出一个没人管的 0600 也不保证的副本。
    let tmp = format!("{}.zaobot-tmp", path.as_str());
    tokio::fs::write(&tmp, content.as_bytes())
        .await
        .map_err(|e| format!("写 .env 临时文件失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))
            .await
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("设置 .env 权限失败：{e}")
            })?;
    }
    tokio::fs::rename(&tmp, path.as_str()).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("重命名 .env 失败：{e}")
    })?;

    Ok(StepOutput {
        text: format!("已写入 .env（{} 字节，权限 0600）", content.len()),
        fields: BTreeMap::from([
            ("path".to_string(), path.as_str().to_string()),
            ("bytes".to_string(), content.len().to_string()),
        ]),
        plan: vec![],
    })
}

/// 站点写入的公共字段。`waf_include` 单独给出，剧本与引擎测试都靠它证明
/// WAF 那行确实进了生成器（`fields` 是机器可读的，`text` 只给人看）。
fn site_output_fields(
    path: &str,
    spec: &SiteSpec,
    backup: &str,
    waf: Option<&str>,
    created: bool,
    bytes: usize,
    lines: usize,
) -> BTreeMap<String, String> {
    BTreeMap::from([
        ("path".to_string(), path.to_string()),
        ("domain".to_string(), spec.domain.clone()),
        ("kind".to_string(), spec.kind.as_str().to_string()),
        ("backup".to_string(), backup.to_string()),
        (
            "waf_include".to_string(),
            waf.unwrap_or_default().to_string(),
        ),
        ("created".to_string(), created.to_string()),
        ("bytes".to_string(), bytes.to_string()),
        ("lines".to_string(), lines.to_string()),
    ])
}

fn split_aliases(raw: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.unwrap_or_default().split([',', ' ', '\t', '\n', '\r']) {
        let v = part.trim();
        if !v.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(v)) {
            out.push(v.to_string());
        }
    }
    out
}

/// 扁平参数 → 规格。`spec` JSON 是给 `site_apply` 的；扁平字段是给
/// `site_create` 与旧前端的。两条路最终都落到同一个 `SiteSpec`。
fn spec_from_flat(a: &Args<'_>) -> Result<SiteSpec, String> {
    let kind = match a.opt("kind") {
        None => SiteKind::Static,
        Some(raw) => SiteKind::parse(raw).ok_or_else(|| {
            format!(
                "不认识的站点类型 `{raw}`（可用：php / proxy / static / html / java / node / go / python / other）"
            )
        })?,
    };
    let mut spec = SiteSpec::new(kind, a.req("domain")?.trim());
    spec.aliases = split_aliases(a.opt("aliases"));
    spec.remark = a.opt("remark").map(str::to_string);
    if kind.needs_root() {
        spec.root = a.opt("root").map(str::to_string);
    }
    spec.listen = a.opt("listen").map(str::to_string);
    spec.max_body = a.opt("max_body").map(str::to_string);
    spec.spa = a.bool("spa", false)?;
    spec.rewrite = a
        .opt("rewrite")
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let redirect_target = a
        .opt("redirect_target")
        .map(str::trim)
        .filter(|target| !target.is_empty());
    match redirect_target {
        Some(target) => {
            let status = match a.opt("redirect_status") {
                None => 301,
                Some(raw) => raw
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| format!("redirect_status `{raw}` 不是 301 或 302"))?,
            };
            if !matches!(status, 301 | 302) {
                return Err("redirect_status 只能是 301 或 302".into());
            }
            spec.redirect = Some(RedirectTarget {
                target: target.to_string(),
                status,
            });
        }
        None => {
            // 模板给 redirect_status 一个默认值 301；没有目标时它只是占位，忽略。
        }
    }

    // `site_create` 只接受 zaobot / docker 两种来源。`import` 是给「导入既有站点」
    // 的站点用的，不该从建站剧本传进来。
    let origin = match a.opt("origin") {
        None => SiteOrigin::ZaoBot,
        Some(raw) => match SiteOrigin::parse(raw) {
            Some(SiteOrigin::Import) => {
                return Err(
                    "site_create 的 origin 只能是 zaobot / docker；import 用于导入既有站点".into(),
                );
            }
            Some(origin) => origin,
            None => return Err(format!("不认识 origin `{raw}`（可用：zaobot / docker）")),
        },
    };
    if origin == SiteOrigin::Docker && kind != SiteKind::Proxy {
        return Err(format!(
            "origin=docker 的站点只能是反向代理（kind=proxy），收到 kind={}",
            kind.as_str()
        ));
    }

    // 容器名优先用剧本参数 `container`，沿用旧的 `container_name` 作为等价别名。
    let container = a.opt("container").or_else(|| a.opt("container_name"));
    match (origin, container) {
        (SiteOrigin::Docker, None) => {
            return Err("origin=docker 必须同时给 container（容器名）".into());
        }
        (SiteOrigin::Docker, Some(raw)) => {
            let name = ContainerName::parse(raw)
                .map_err(|e| format!("参数 `container`：{e}"))?
                .as_str()
                .to_string();
            // 端口优先取显式的 container_port；否则从反代目标里读——从容器接入时
            // proxy_upstream 就是「宿主机:发布端口」，两者本来就该一致。
            let port = match a.opt("container_port") {
                Some(raw) => zaobot_sites::validate::check_port(raw)
                    .map_err(|e| format!("参数 `container_port`：{e}"))?,
                None => {
                    let upstream = a.opt("proxy_upstream").ok_or_else(|| {
                        "origin=docker 需要 proxy_upstream（反代目标）来确定容器端口".to_string()
                    })?;
                    match zaobot_sites::validate::parse_upstream(upstream) {
                        Ok((_, Some(port))) => port,
                        Ok((_, None)) => {
                            return Err(
                                "origin=docker 时 proxy_upstream 必须带端口（例如 127.0.0.1:8080），\
                                 否则无法记录容器端口"
                                    .into(),
                            );
                        }
                        Err(e) => return Err(format!("参数 `proxy_upstream`：{e}")),
                    }
                }
            };
            spec.container = Some(ContainerRef { name, port });
        }
        (_, Some(raw)) => {
            return Err(format!(
                "给了 container（{raw}）就必须把 origin 设为 docker"
            ));
        }
        (_, None) => {
            if a.opt("container_port").is_some() {
                return Err("给了 container_port 就必须给 container（容器名）".into());
            }
        }
    }
    // zaobot 是缺省值，不写进 meta，文件头更短。
    spec.origin = (origin != SiteOrigin::ZaoBot).then_some(origin);

    match kind {
        SiteKind::Php => {
            let version = a.opt("php_version").map(str::to_string);
            let socket = a.opt("php_socket").map(str::to_string);
            if version.is_some() || socket.is_some() {
                spec.php = Some(PhpTarget { version, socket });
            }
        }
        SiteKind::Proxy => {
            if let Some(upstream) = a.opt("proxy_upstream") {
                spec.proxy = Some(ProxyTarget {
                    upstream: upstream.to_string(),
                    send_host: a.opt("proxy_send_host").map(str::to_string),
                });
            }
        }
        _ => {}
    }

    Ok(spec)
}

/// 与 `site_root` 下**另一个**站点文件重名（server_name 相交）时返回冲突描述。
///
/// 判定用同一套读取器：zaobot-meta 读不出来就退回 `parse_conf`（导入的站没有
/// meta）。目标文件自己跳过——同文件覆盖是 `site_apply` 的语义。
async fn domain_conflict(
    site_root: &str,
    target: &str,
    spec: &SiteSpec,
) -> Result<Option<String>, String> {
    let dir = std::path::Path::new(site_root).join("sites-available");
    let mut rd = match tokio::fs::read_dir(&dir).await {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("读不到 {}：{e}", dir.display())),
    };
    let wanted: Vec<String> = spec
        .server_names()
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();

    loop {
        let entry = match rd.next_entry().await {
            Ok(Some(e)) => e,
            Ok(None) => break,
            Err(e) => return Err(format!("扫描 {} 失败：{e}", dir.display())),
        };
        let path = entry.path();
        if path.as_path() == std::path::Path::new(target) {
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("conf") {
            continue;
        }
        let Ok(text) = tokio::fs::read_to_string(&path).await else {
            continue;
        };
        let names: Vec<String> = match parse_meta(&text) {
            Ok(Some(meta)) => meta
                .server_names()
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
            _ => zaobot_sites::parse_conf(&text)
                .server_names
                .into_iter()
                .map(|s| s.to_ascii_lowercase())
                .collect(),
        };
        if let Some(hit) = wanted.iter().find(|w| names.contains(w)) {
            let other = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("另一个站点");
            return Ok(Some(format!(
                "{hit} 已被站点 {other} 使用（{}）",
                path.display()
            )));
        }
    }
    Ok(None)
}

/// `nginx -v` 的版本缓存。只缓存**成功解析**的结果：一次探测失败（nginx 还没
/// 装 / 命令不可用）不该把进程钉死在整个生命周期的旧写法上——下次 `site_apply`
/// 再问一次即可。版本只用来选 http2 写法，选错不会泄露任何东西。
fn nginx_version_cache() -> &'static OnceLock<(u16, u16, u16)> {
    static CACHE: OnceLock<(u16, u16, u16)> = OnceLock::new();
    &CACHE
}

async fn detect_nginx_version(runner: &Arc<dyn CommandRunner>) -> Option<(u16, u16, u16)> {
    let cache = nginx_version_cache();
    if let Some(v) = cache.get() {
        return Some(*v);
    }
    // nginx -v 把版本写到 stderr；stdout 也一并收下，别的打包可能写 stdout。
    let out = run(runner, "nginx", &["-v".to_string()], 10).await.ok()?;
    if !out.success() {
        return None;
    }
    let version = parse_nginx_version(&format!("{}\n{}", out.stdout, out.stderr))?;
    let _ = cache.set(version);
    Some(version)
}

/// 同一配置路径的写动作串行化。`existed` 检查、备份、临时文件与 rename 是
/// 一个整体：两个并发的 apply 若在这几步之间交错，可能都基于同一份旧内容
/// 做备份，后 rename 的直接覆盖先 rename 的，丢掉一个版本。
///
/// 锁表按路径常驻：面板管理的站点数量有限，条目只是一个路径字符串加一把
/// 空 Mutex，不做弱引用回收——简单，而且不会出现「锁被回收后另一处又新建
/// 一把」导致互斥失效。
static SITE_WRITE_LOCKS: OnceLock<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

/// 取（必要时创建）某个配置路径的进程内锁。`path` 已是完整绝对路径的字符串。
fn site_write_lock(path: &str) -> Arc<tokio::sync::Mutex<()>> {
    let table = SITE_WRITE_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    // map 的 std Mutex 只在查表时短暂持有，中毒也恢复：锁表本身无业务状态。
    let mut table = table.lock().unwrap_or_else(|e| e.into_inner());
    table
        .entry(path.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// 按站点规格生成配置并原子写入 `<site_root>/sites-available/<domain>.conf`。
///
/// **预演**只输出将写入的路径、配置摘要与总行数，不落盘，也不创建备份。
///
/// **真跑**先备份（同名文件已存在时，`<path>.bak-zaobot-<unix>`，与 `file_write`
/// 同一约定），再用「临时文件 + rename」原子替换。`mode=create` 在目标已存在
/// 时拒绝——重复建站必须明确改成 `mode=apply`（`site_apply` 剧本），否则一次
/// 手滑就会把线上配置覆盖成另一份。
///
/// **启用目录**里的同名项若已存在且不是软链（宿主放的普通文件/目录），
/// 在生成与写盘之前直接拒绝，预演也一样：面板不覆盖、不删除宿主文件，
/// 否则会先改写 `sites-available`，再在后面的 `symlink` 步骤失败。
async fn site_write(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let site_root = a.abs("site_root")?.as_str().to_string();
    if site_root == "/etc" || site_root.starts_with("/etc/") {
        return Err(format!(
            "site_root 不能指向宿主配置根 {site_root}；站点目录必须在 ZaoBot 自己的数据目录下"
        ));
    }

    let waf = a.opt("waf_include").map(str::to_string);
    if let Some(waf) = &waf {
        zaobot_sites::validate::check_absolute_path(waf)
            .map_err(|e| format!("参数 `waf_include`：{e}"))?;
        if !waf.ends_with("/waf/server.conf") {
            return Err(format!(
                "参数 `waf_include` 必须以 /waf/server.conf 结尾（覆盖扫描按这个路径匹配）：{waf}"
            ));
        }
    }

    let spec = match a.opt("spec") {
        Some(raw) => {
            let parsed: SiteSpec = serde_json::from_str(raw)
                .map_err(|e| format!("参数 `spec` 不是合法的站点规格 JSON：{e}"))?;
            if let Some(domain) = a.opt("domain") {
                if !domain.eq_ignore_ascii_case(&parsed.domain) {
                    return Err(format!(
                        "参数 `domain`（{domain}）与 spec.domain（{}）不一致；拒绝写入",
                        parsed.domain
                    ));
                }
            }
            parsed
        }
        None => spec_from_flat(a)?,
    };

    let mode = a.opt("mode").unwrap_or("create");
    if !matches!(mode, "create" | "apply") {
        return Err(format!("参数 `mode` 只支持 create / apply，收到 `{mode}`"));
    }

    if let Err(errs) = validate_spec(&spec) {
        let joined = errs
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("；");
        return Err(format!("站点规格不合法：{joined}"));
    }

    // 启用目录里的同名项必须是软链（或还不存在）。如果是宿主自己放的普通文件/
    // 目录，后面的 symlink 步骤会失败，但那时 sites-available 已经被改写过了；
    // 面板不会覆盖或删除宿主文件，所以必须在 generate、备份和写盘之前就拒绝。
    // 预演同样拒绝——预演成功、真跑才失败是更坏的体验。
    let enabled_path = format!("{site_root}/sites-enabled/{}.conf", spec.domain);
    match tokio::fs::symlink_metadata(&enabled_path).await {
        Ok(md) if md.file_type().is_symlink() => {}
        Ok(_) => {
            return Err(format!(
                "启用目录里的 {enabled_path} 是普通文件/非软链，面板不会覆盖或删除；请到文件页手动处理"
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!("无法检查启用目录 {enabled_path}：{e}"));
        }
    }

    // 配置文件本身只能是普通文件（或还不存在）。site_write 用「临时文件 + rename」
    // 原子替换：若目标路径是软链，rename 会把软链替换成普通文件，而它指向的
    // 宿主机文件却可能没变——等于悄悄改了类型。目录/其他非普通文件同理不能覆盖。
    // 面板不覆盖、不替换，预演也拒绝（预演成功、真跑才失败是更坏的体验）。
    let path = format!("{site_root}/sites-available/{}.conf", spec.domain);
    match tokio::fs::symlink_metadata(&path).await {
        Ok(md) if md.file_type().is_file() => {}
        Ok(_) => {
            return Err(format!(
                "站点 {} 的配置文件 {path} 是软链/非普通文件，面板不会覆盖或替换；请到文件页手动处理",
                spec.domain
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(format!("无法检查配置文件 {path}：{e}"));
        }
    }

    let ctx = GenCtx {
        site_root: site_root.clone(),
        waf_include: waf.clone(),
        // 版本只影响 HTTPS 块的 http2 写法；纯 HTTP 站不必为一次预览去问
        // nginx（预演也可能发生在 nginx 装上之前）。
        nginx_version: if spec.https.is_some() {
            detect_nginx_version(runner).await
        } else {
            None
        },
        // ACME 验证文件永远落在 ZaoBot 自己的目录里；`cert_issue` 负责建它。
        // 所有站点（含纯 HTTP）生成器都写这个 location，签发不依赖先改站点。
        acme_webroot: Some(format!("{site_root}/acme")),
    };
    // PHP 站点的 fastcgi_pass 必须指向真实存在的 FPM socket。剧本若先跑了
    // SocketProbe（fields.php_sockets），优先用它的探测结果；否则现场探测，
    // 绝不按版本号猜一个路径（RHEL 猜 Debian 路径会 nginx -t 过但运行期 502）。
    let content = if let Some(sockets) = a.opt("php_sockets").filter(|s| !s.trim().is_empty()) {
        let known: Vec<String> = sockets
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        generate_with_php_sockets(&spec, &ctx, &known)?
    } else {
        generate_probing_host(&spec, &ctx)?
    };
    let lines = content.lines().count();

    // 同一路径的写入必须串行：existed 检查、备份、临时写与 rename 都在锁内
    // 完成。guard 持有到函数结束（rename 之后才 drop）；site_write 不会递归
    // 调用同路径的 site_write，所以不会自锁。
    let path_lock = site_write_lock(&path);
    let _path_guard = path_lock.lock().await;

    let existed = tokio::fs::metadata(&path).await.is_ok();
    if mode == "create" && existed {
        return Err(format!(
            "站点 {} 的配置已存在：{path}。修改请用 site_apply（同名覆盖并保留备份）",
            spec.domain
        ));
    }
    if let Some(conflict) = domain_conflict(&site_root, &path, &spec).await? {
        return Err(format!("域名冲突：{conflict}"));
    }

    // 真跑才检查根目录存在：预演不该因为目录还没建就失败（前端靠预演做预览），
    // 而真跑写一份 nginx 一定读不到内容的配置没有意义。
    if !dry && spec.redirect.is_none() && spec.kind.needs_root() {
        let root = spec.root.as_deref().expect("校验保证有 root");
        let ok = tokio::fs::metadata(root).await.is_ok_and(|m| m.is_dir());
        if !ok {
            return Err(format!(
                "站点根目录不存在或不是目录：{root}（剧本不替你建站点文件）"
            ));
        }
    }

    if dry {
        let preview: Vec<String> = content.lines().take(5).map(|l| format!("  {l}")).collect();
        let mut plan = vec![
            format!("write {path}"),
            format!(
                "kind={} domain={} origin={}",
                spec.kind.as_str(),
                spec.domain,
                spec.origin.map(SiteOrigin::as_str).unwrap_or("zaobot")
            ),
            format!("{lines} 行，{} 字节", content.len()),
        ];
        if let Some(waf) = &waf {
            plan.push(format!("waf_include={waf}"));
        }
        if let Some(c) = &spec.container {
            plan.push(format!("container={}({})", c.name, c.port));
        }
        plan.extend(preview);
        return Ok(StepOutput {
            text: format!(
                "将写入 {path}（{}，{lines} 行）；预演不落盘",
                spec.kind.as_str()
            ),
            fields: site_output_fields(
                &path,
                &spec,
                "",
                waf.as_deref(),
                false,
                content.len(),
                lines,
            ),
            plan,
        });
    }

    if let Some(parent) = std::path::Path::new(&path).parent() {
        if !parent.exists() {
            return Err(format!(
                "父目录不存在：{}（先纳管 nginx，目录会随纳管创建）",
                parent.display()
            ));
        }
    }

    let nanos = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    };
    // 同一秒内多次 apply 不能互相覆盖 .bak；临时文件也不能是固定名
    // （固定名允许预先放软链/被并发写）。两者都带 pid + 纳秒。
    let stamp = format!("{}-{}", crate::time::now_secs(), nanos());
    let backup = format!("{path}.bak-zaobot-{stamp}");
    if existed {
        tokio::fs::copy(&path, &backup)
            .await
            .map_err(|e| format!("备份 {} 失败：{e}", path))?;
    }

    // 原子写：中途断电不会留下半个 nginx 配置。
    let tmp = format!("{path}.zaobot-tmp-{}-{}", std::process::id(), nanos());
    tokio::fs::write(&tmp, content.as_bytes())
        .await
        .map_err(|e| format!("写临时文件失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)).await;
    }
    tokio::fs::rename(&tmp, &path).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("重命名到 {path} 失败：{e}")
    })?;

    Ok(StepOutput {
        text: if existed {
            format!(
                "已写入 {path}（{}，{lines} 行；原文件备份为 {backup}）",
                spec.kind.as_str()
            )
        } else {
            format!("已创建 {path}（{}，{lines} 行）", spec.kind.as_str())
        },
        fields: site_output_fields(
            &path,
            &spec,
            if existed { &backup } else { "" },
            waf.as_deref(),
            !existed,
            content.len(),
            lines,
        ),
        plan: vec![],
    })
}

// ---------------- 站点备份与恢复（M16-06） ----------------

/// 备份文件名只允许 `[A-Za-z0-9._-]`：它既进 tar 清单，也进接口路径。
/// `..` 单独拒绝——点号本身合法，但连续两点会让「文件名」变成路径段。
fn valid_backup_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// 站点备份只碰 ZaoBot 自己的数据目录。宿主配置根（`/etc`）一个字节都不写。
///
/// 先做词法归一化：`//etc/nginx`、`/./etc` 这类写法在字符串前缀上看起来
/// 不是 `/etc`，落点却是宿主配置根。归一化后的路径还要再过 engine 的写入
/// 边界（`guard::written_paths` 也登记了这两个参数）。
fn guard_not_etc(label: &str, path: &str) -> Result<(), String> {
    let normalized = crate::guard::normalize(path);
    if normalized == std::path::Path::new("/etc") || normalized.starts_with("/etc") {
        return Err(format!(
            "{label} 不能指向宿主配置根 {path}；站点备份只写 ZaoBot 数据目录"
        ));
    }
    Ok(())
}

/// 一次备份要打进 tar 的条目（相对 `<site_root>`）以及跳过/缺失的说明。
struct SiteBackupSet {
    entries: Vec<String>,
    missing: Vec<String>,
}

/// 读配置的 zaobot-meta，解析出「配置 + 被引用片段」的 tar 条目。
///
/// `strict = true`（真正的备份）：读不到 meta、域名不一致、引用片段缺失
/// 都拒绝——备份不是萃取样例，缺一件就不该声称「已备份」。
/// `strict = false`（恢复前的安全网）：尽量把当前状态装进去，读不到 meta
/// 就只备份配置文件本身；宁可多报一条 warning，也不能因为当前配置已经坏了
/// 就拒绝生成 pre-restore。
async fn site_backup_set(
    site_root: &str,
    domain: &str,
    strict: bool,
) -> Result<(String, SiteBackupSet), String> {
    let conf_rel = format!("sites-available/{domain}.conf");
    let conf_path = format!("{site_root}/{conf_rel}");
    let md = match tokio::fs::symlink_metadata(&conf_path).await {
        Ok(md) => md,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "站点 {domain} 的配置不存在：{conf_path}；没有可备份的 ZaoBot 站点"
            ));
        }
        Err(e) => return Err(format!("无法读取 {conf_path}：{e}")),
    };
    if !md.file_type().is_file() {
        return Err(format!("{conf_path} 不是普通文件；拒绝打包"));
    }
    let text = tokio::fs::read_to_string(&conf_path)
        .await
        .map_err(|e| format!("读取 {conf_path} 失败：{e}"))?;
    let spec = match zaobot_sites::spec::parse_meta(&text) {
        Ok(Some(spec)) => {
            if spec.domain.eq_ignore_ascii_case(domain) {
                Some(spec)
            } else if strict {
                return Err(format!(
                    "{conf_path} 的 zaobot-meta 域名是 {}，与 {domain} 不一致；拒绝打包",
                    spec.domain
                ));
            } else {
                None
            }
        }
        Ok(None) => {
            if strict {
                return Err(format!(
                    "{conf_path} 读不到 zaobot-meta：这不是 ZaoBot 管理的站点，外部站不能备份"
                ));
            }
            None
        }
        Err(e) => {
            if strict {
                return Err(format!("{conf_path} 的 zaobot-meta 无法解析：{e}"));
            }
            None
        }
    };

    let mut entries = vec![conf_rel];
    let mut missing = Vec::new();
    let Some(spec) = spec else {
        missing.push("zaobot-meta 读不到或与本域名不一致，只备份配置文件".to_string());
        return Ok((conf_path, SiteBackupSet { entries, missing }));
    };

    let mut names = BTreeSet::new();
    for name in &spec.snippets {
        if !zaobot_sites::validate::valid_snippet_name(name) {
            if strict {
                return Err(format!("站点规格里的片段名 `{name}` 不合法；拒绝打包"));
            }
            missing.push(format!("片段名 `{name}` 不合法，已跳过"));
            continue;
        }
        names.insert(name.clone());
    }
    for name in names {
        let rel = format!("snippets/{name}.conf");
        let path = format!("{site_root}/{rel}");
        match tokio::fs::symlink_metadata(&path).await {
            Ok(md) if md.file_type().is_file() => entries.push(rel),
            Ok(_) => {
                if strict {
                    return Err(format!("{path} 存在但不是普通文件；拒绝打包"));
                }
                missing.push(format!("片段 `{name}` 不是普通文件，已跳过"));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if strict {
                    return Err(format!("站点 {domain} 引用的片段 {name} 不存在：{path}"));
                }
                missing.push(format!("片段 `{name}` 不存在，已跳过"));
            }
            Err(e) => return Err(format!("无法检查片段 {path}：{e}")),
        }
    }
    Ok((conf_path, SiteBackupSet { entries, missing }))
}

/// 同一秒内的第二份备份不能覆盖第一份：`<domain>-<stamp>.tar.gz` 被占用时
/// 依次试 `-1`、`-2`……保底不覆盖已存在的备份（包括 pre-restore 安全网）。
async fn unique_site_backup_path(
    dir: &str,
    domain: &str,
    stamp: &str,
    pre_restore: bool,
) -> String {
    let tail = if pre_restore { "-pre-restore" } else { "" };
    for seq in 0..1000u32 {
        let mid = if seq == 0 {
            String::new()
        } else {
            format!("-{seq}")
        };
        let path = format!("{dir}/{domain}-{stamp}{mid}{tail}.tar.gz");
        if tokio::fs::symlink_metadata(&path).await.is_err() {
            return path;
        }
    }
    format!("{dir}/{domain}-{stamp}-999{tail}.tar.gz")
}

fn tar_create_argv(archive: &str, site_root: &str, entries: &[String]) -> Vec<String> {
    let mut argv = vec![
        "-czf".to_string(),
        archive.to_string(),
        "-C".to_string(),
        site_root.to_string(),
    ];
    argv.extend(entries.iter().cloned());
    argv
}

/// 把站点配置与被引用片段打包成 tar.gz。
///
/// tar 里的路径是**相对 `<site_root>`** 的（`sites-available/<domain>.conf`
/// 与 `snippets/<name>.conf`）：恢复时直接 `-C <site_root>` 解压，换一份
/// 数据目录也能还原；绝对路径既会让 tar 剥掉前导 `/`，也会让恢复依赖
/// 备份机的目录布局。证书、站点文件、日志都不在清单里。
async fn site_backup(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let domain = a.req("domain")?.trim().to_ascii_lowercase();
    if !zaobot_sites::validate::valid_domain(&domain) {
        return Err(format!("`{domain}` 不是合法域名；拒绝备份"));
    }
    let site_root = a.abs("site_root")?.as_str().to_string();
    guard_not_etc("site_root", &site_root)?;
    let backup_dir = a.abs("backup_dir")?.as_str().to_string();
    guard_not_etc("backup_dir", &backup_dir)?;

    let (conf_path, set) = site_backup_set(&site_root, &domain, true).await?;
    let stamp = crate::time::fmt_stamp(crate::time::now_secs());
    let archive = unique_site_backup_path(&backup_dir, &domain, &stamp, false).await;
    let argv = tar_create_argv(&archive, &site_root, &set.entries);
    let command = format!("tar {}", argv.join(" "));
    let snippet_count = set.entries.len().saturating_sub(1);
    let file_count = set.entries.len();

    if dry {
        let mut plan = vec![command];
        for entry in &set.entries {
            plan.push(format!("  {entry}"));
        }
        return Ok(StepOutput {
            text: format!(
                "将备份 {domain} 的配置与 {snippet_count} 个引用片段到 {archive}；预演不落盘"
            ),
            fields: BTreeMap::from([
                ("path".to_string(), archive.clone()),
                ("artifact".to_string(), archive.clone()),
                ("config".to_string(), conf_path),
                ("files".to_string(), set.entries.join(",")),
                ("file_count".to_string(), file_count.to_string()),
                ("bytes".to_string(), "0".to_string()),
            ]),
            plan,
        });
    }

    tokio::fs::create_dir_all(&backup_dir)
        .await
        .map_err(|e| format!("创建备份目录 {backup_dir} 失败：{e}"))?;
    let out = run(runner, "tar", &argv, 3600).await?;
    if !out.success() {
        // tar 中途失败可能留下半截包；它看起来像备份，恢复时才炸。
        let _ = tokio::fs::remove_file(&archive).await;
        return Err(format!("备份 tar 失败：{}", first_line(&out.stderr)));
    }
    let bytes = tokio::fs::metadata(&archive)
        .await
        .map(|m| m.len())
        .map_err(|e| format!("备份产物不存在 {archive}：{e}"))?;

    Ok(StepOutput {
        text: format!(
            "已备份 {domain}：配置 + {snippet_count} 个片段，共 {file_count} 个文件（{}），产物 {archive}",
            human(bytes)
        ),
        fields: BTreeMap::from([
            ("path".to_string(), archive.clone()),
            ("artifact".to_string(), archive),
            ("config".to_string(), conf_path),
            ("files".to_string(), set.entries.join(",")),
            ("file_count".to_string(), file_count.to_string()),
            ("bytes".to_string(), bytes.to_string()),
        ]),
        plan: vec![],
    })
}

/// 恢复接口只接受备份目录下的**文件名**。动作层再查一遍：剧本可以被复制成
/// 自定义剧本，动作不能假设调用方已经做过接口层的校验。
async fn checked_restore_archive(archive: &str, backup_dir: &str) -> Result<String, String> {
    let path = std::path::Path::new(archive);
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| format!("备份路径没有文件名：{archive}"))?;
    if !valid_backup_file_name(name) || !name.ends_with(".tar.gz") {
        return Err(format!(
            "`{name}` 不是合法备份名：只允许 [A-Za-z0-9._-]+ 且以 .tar.gz 结尾"
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("备份路径没有父目录：{archive}"))?;
    let parent_real = tokio::fs::canonicalize(parent)
        .await
        .map_err(|e| format!("备份所在目录不可访问 {}：{e}", parent.display()))?;
    let dir_real = tokio::fs::canonicalize(backup_dir)
        .await
        .map_err(|e| format!("备份目录不可访问 {backup_dir}：{e}"))?;
    if parent_real != dir_real {
        return Err(format!(
            "备份文件必须直接位于 {backup_dir} 下，收到 {archive}"
        ));
    }
    let md = tokio::fs::symlink_metadata(path)
        .await
        .map_err(|e| format!("备份文件不存在 {archive}：{e}"))?;
    if !md.file_type().is_file() {
        return Err(format!("{archive} 不是普通文件；拒绝恢复"));
    }
    Ok(name.to_string())
}

/// 恢复包里允许出现的条目：本站的配置与片段。其余（别的站点、acme/、logs/）
/// 一律拒绝——恢复只负责把备份拿回来，不做任意文件覆盖。
fn restore_entry_allowed(name: &str, domain: &str) -> bool {
    let name = name.strip_prefix("./").unwrap_or(name);
    if let Some(rest) = name.strip_prefix("sites-available/") {
        let want = format!("{domain}.conf");
        return rest == want.as_str();
    }
    if let Some(rest) = name.strip_prefix("snippets/") {
        let Some(stem) = rest.strip_suffix(".conf") else {
            return false;
        };
        return zaobot_sites::validate::valid_snippet_name(stem);
    }
    false
}

/// 清单里的本站配置条目必须恰好一条：`tar -xO` 会把所有同名条目的内容拼在
/// 一起，而解压只会保留最后一份——重复条目会让「校验的那份」与「落盘的那份」
/// 不是同一份，伪造归档可以借此绕过内容归属检查。
fn restore_conf_member<'a>(
    entries: &'a [String],
    conf_rel: &str,
) -> Result<Option<&'a str>, String> {
    let mut found: Option<&str> = None;
    for entry in entries {
        let normalized = entry.strip_prefix("./").unwrap_or(entry.as_str());
        if normalized != conf_rel {
            continue;
        }
        if found.is_some() {
            return Err(format!("备份里的 {conf_rel} 出现多次"));
        }
        found = Some(entry.as_str());
    }
    Ok(found)
}

/// 归档里本站配置的归属检查结果。
enum RestoreConfOwner {
    /// zaobot-meta 的域名与请求一致。
    Owned,
    /// 条目读不出来（缺失、压缩损坏、tar 失败）：按「备份里没有该条目」处理。
    Missing(String),
    /// 配置存在，但 zaobot-meta 缺失/不匹配/解析失败：不属于该域名。
    Foreign(String),
}

/// 读出归档里的本站配置，并要求它的 `# zaobot-meta:` 域名与请求一致。
///
/// 条目名只证明「包里有一个叫 `<domain>.conf` 的文件」；内容可能是别的站
/// 拷来的旧配置或伪造归档。这里用固定 argv（不拼 shell）`tar -xzOf <archive>
/// -- <member>` 把内容读出来解析。配置内容只用于校验，不进入报告或审计。
async fn check_restore_conf_owner(
    runner: &Arc<dyn CommandRunner>,
    archive: &str,
    member: &str,
    domain: &str,
) -> RestoreConfOwner {
    let argv = vec![
        "-xzOf".to_string(),
        archive.to_string(),
        "--".to_string(),
        member.to_string(),
    ];
    let out = match run(runner, "tar", &argv, 300).await {
        Ok(out) => out,
        Err(e) => return RestoreConfOwner::Missing(e),
    };
    if !out.success() {
        return RestoreConfOwner::Missing(first_line(&out.stderr));
    }
    // 正常配置只有几 KB。伪造归档可能塞一个超大条目，读取器会把它整个装进
    // 内存，所以先按大小拒绝，再解析。
    if out.stdout.len() > 4 * 1024 * 1024 {
        return RestoreConfOwner::Foreign(
            "归档里的配置异常大，读不到可信的 zaobot-meta".to_string(),
        );
    }
    match parse_meta(&out.stdout) {
        Ok(Some(spec)) if spec.domain.eq_ignore_ascii_case(domain) => RestoreConfOwner::Owned,
        Ok(Some(spec)) => RestoreConfOwner::Foreign(format!(
            "归档里的配置不属于该域名（zaobot-meta 域名是 {}，请求恢复 {domain}）",
            spec.domain
        )),
        Ok(None) => {
            RestoreConfOwner::Foreign("归档里的配置不属于该域名（读不到 zaobot-meta）".to_string())
        }
        Err(e) => RestoreConfOwner::Foreign(format!(
            "归档里的配置不属于该域名（zaobot-meta 无法解析：{e}）"
        )),
    }
}

/// 只读列出 tar 条目。安全解压自己也会列一遍，这里提前列是为了在**覆盖之前**
/// 就拒绝「条目跳到备份内容之外」的包，并让预演能显示真实清单。
async fn list_tar_entries(
    runner: &Arc<dyn CommandRunner>,
    archive: &str,
) -> Result<Vec<String>, String> {
    let out = run(
        runner,
        "tar",
        &["-tzf".to_string(), archive.to_string()],
        300,
    )
    .await?;
    if !out.success() {
        return Err(format!("读取备份清单失败：{}", first_line(&out.stderr)));
    }
    let mut entries = Vec::new();
    for line in out.stdout.lines() {
        let name = line.trim();
        if name.is_empty() {
            continue;
        }
        entries.push(name.to_string());
        if entries.len() > 100_000 {
            return Err("备份条目超过 10 万个；拒绝恢复".into());
        }
    }
    Ok(entries)
}

/// 从备份恢复站点配置。
///
/// 顺序固定：**先备份当前配置（pre-restore）→ 列条目并校验 → 安全解压**。
/// pre-restore 是失败时唯一能退回的安全网；所以它必须在覆盖之前完成，且
/// 失败时不继续解压。解压走 `zaobot_files` 的 M15-01 实现（zip slip、绝对
/// 路径、软链/硬链接条目都在写盘前拒绝或跳过），这里不另写一套。
///
/// **失败不自动还原。** 与 `site_apply` 的回滚口径一致：已经覆盖的内容
/// 不回滚，报告里给出 pre-restore 路径，让人确认后手动恢复。理由是自动
/// 还原会在 nginx 已经重载、甚至新配置已生效之后，再把盘面改一次；两次
/// 写盘之间任何一步失败都会留下「既不是旧配置也不是新配置」的状态。
#[cfg(unix)]
async fn site_restore(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let domain = a.req("domain")?.trim().to_ascii_lowercase();
    if !zaobot_sites::validate::valid_domain(&domain) {
        return Err(format!("`{domain}` 不是合法域名；拒绝恢复"));
    }
    let site_root = a.abs("site_root")?.as_str().to_string();
    guard_not_etc("site_root", &site_root)?;
    let backup_dir = a.abs("backup_dir")?.as_str().to_string();
    guard_not_etc("backup_dir", &backup_dir)?;
    let data_dir = a.abs("data_dir")?.as_str().to_string();
    guard_not_etc("data_dir", &data_dir)?;
    let archive = a.abs("archive")?.as_str().to_string();
    let file_name = checked_restore_archive(&archive, &backup_dir).await?;

    let conf_rel = format!("sites-available/{domain}.conf");
    let conf_path = format!("{site_root}/{conf_rel}");
    let has_current = match tokio::fs::symlink_metadata(&conf_path).await {
        Ok(md) if md.file_type().is_file() => true,
        Ok(_) => return Err(format!("{conf_path} 存在但不是普通文件；拒绝恢复")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("无法检查 {conf_path}：{e}")),
    };

    let stamp = crate::time::fmt_stamp(crate::time::now_secs());
    let pre_restore = unique_site_backup_path(&backup_dir, &domain, &stamp, true).await;

    if dry {
        let entries = list_tar_entries(runner, &archive).await?;
        let member = match restore_conf_member(&entries, &conf_rel) {
            Ok(Some(member)) => member.to_string(),
            Ok(None) => return Err(format!("备份里没有 {conf_rel}；拒绝恢复")),
            Err(e) => return Err(format!("{e}；拒绝恢复")),
        };
        if let Some(bad) = entries
            .iter()
            .find(|e| !restore_entry_allowed(e.as_str(), &domain))
        {
            return Err(format!("备份包含不允许的条目 `{bad}`；拒绝恢复"));
        }
        match check_restore_conf_owner(runner, &archive, &member, &domain).await {
            RestoreConfOwner::Owned => {}
            RestoreConfOwner::Missing(why) => {
                return Err(format!("备份里没有 {conf_rel}（{why}）；拒绝恢复"));
            }
            RestoreConfOwner::Foreign(why) => return Err(format!("{why}；拒绝恢复")),
        }
        let mut plan = Vec::new();
        let mut planned_skipped = String::new();
        if has_current {
            let (_, set) = site_backup_set(&site_root, &domain, false).await?;
            planned_skipped = set.missing.join("、");
            if !set.missing.is_empty() {
                plan.push(format!("  pre-restore 跳过：{planned_skipped}"));
            }
            let argv = tar_create_argv(&pre_restore, &site_root, &set.entries);
            plan.push(format!("tar {}", argv.join(" ")));
        }
        plan.push(format!(
            "extract {archive} -> {site_root}（zaobot_files 安全解压，覆盖）"
        ));
        for entry in &entries {
            plan.push(format!("  {entry}"));
        }
        return Ok(StepOutput {
            text: format!(
                "将把 {file_name} 恢复到 {site_root}；预演不落盘{}",
                if has_current {
                    "，真跑会先生成 pre-restore 备份"
                } else {
                    "（当前没有配置，不会生成 pre-restore）"
                }
            ),
            fields: BTreeMap::from([
                ("path".to_string(), archive.clone()),
                ("artifact".to_string(), archive),
                ("pre_restore".to_string(), String::new()),
                ("planned_pre_restore".to_string(), pre_restore),
                ("pre_restore_skipped".to_string(), planned_skipped),
                ("file_count".to_string(), entries.len().to_string()),
            ]),
            plan,
        });
    }

    // 1. 覆盖前先把当前配置装进 pre-restore。它失败就不继续——没有安全网
    // 的覆盖，失败后无处可退。
    let mut pre_restore_made = String::new();
    let mut pre_restore_skipped = String::new();
    if has_current {
        tokio::fs::create_dir_all(&backup_dir)
            .await
            .map_err(|e| format!("创建备份目录 {backup_dir} 失败：{e}；未做任何恢复"))?;
        let (_, set) = site_backup_set(&site_root, &domain, false)
            .await
            .map_err(|e| format!("备份当前配置失败：{e}；未做任何恢复"))?;
        pre_restore_skipped = set.missing.join("、");
        let argv = tar_create_argv(&pre_restore, &site_root, &set.entries);
        let out = run(runner, "tar", &argv, 3600).await?;
        if !out.success() {
            let _ = tokio::fs::remove_file(&pre_restore).await;
            return Err(format!(
                "恢复前备份失败：{}；未做任何恢复",
                first_line(&out.stderr)
            ));
        }
        if tokio::fs::symlink_metadata(&pre_restore).await.is_err() {
            return Err(format!("恢复前备份产物不存在：{pre_restore}；未做任何恢复"));
        }
        pre_restore_made = pre_restore.clone();
    }
    let note = if pre_restore_made.is_empty() {
        "当前没有配置，未生成 pre-restore 备份".to_string()
    } else if pre_restore_skipped.is_empty() {
        format!("恢复前配置已备份为 {pre_restore_made}")
    } else {
        format!("恢复前配置已备份为 {pre_restore_made}（跳过：{pre_restore_skipped}）")
    };

    // 2. 列条目。zip slip / 绝对路径由 zaobot_files 在写盘前拒绝；这里额外
    // 拦住「备份里根本没有本站配置」与「多了别的路径」的包，让失败发生在
    // 覆盖之前，而不是把 logs/ 覆盖一遍之后才在 verify 步骤发现。
    let entries = list_tar_entries(runner, &archive)
        .await
        .map_err(|e| format!("{e}；{note}（未自动还原）"))?;
    let member = match restore_conf_member(&entries, &conf_rel) {
        Ok(Some(member)) => member.to_string(),
        Ok(None) => {
            return Err(format!("备份里没有 {conf_rel}；{note}（未自动还原）"));
        }
        Err(e) => return Err(format!("{e}；{note}（未自动还原）")),
    };
    if let Some(bad) = entries
        .iter()
        .find(|e| !restore_entry_allowed(e.as_str(), &domain))
    {
        return Err(format!(
            "备份包含不允许的条目 `{bad}`；{note}（未自动还原）"
        ));
    }
    // 覆盖之前校验内容归属：条目名对得上，不代表内容属于这个域名。
    match check_restore_conf_owner(runner, &archive, &member, &domain).await {
        RestoreConfOwner::Owned => {}
        RestoreConfOwner::Missing(why) => {
            return Err(format!(
                "备份里没有 {conf_rel}（{why}）；{note}（未自动还原）"
            ));
        }
        RestoreConfOwner::Foreign(why) => {
            return Err(format!("{why}；{note}（未自动还原）"));
        }
    }

    // 3. 安全解压（覆盖）。目标固定 site_root，不接受接口传目录。
    let fs = zaobot_files::FileSystem::with_default_roots(std::path::Path::new(&data_dir))
        .map_err(|e| format!("初始化安全解压失败：{e}；{note}（未自动还原）"))?
        .with_runner(runner.clone());
    let report = fs
        .extract(
            std::path::Path::new(&archive),
            std::path::Path::new(&site_root),
            zaobot_files::ExtractOpts { overwrite: true },
        )
        .await
        .map_err(|e| format!("安全解压失败：{e}；{note}（未自动还原）"))?;

    let skipped_conf = report
        .skipped
        .iter()
        .any(|s| s.trim_start_matches("./") == conf_rel.as_str());
    if skipped_conf {
        return Err(format!(
            "备份里的 {conf_rel} 被安全解压跳过（软链/硬链接等特殊条目）；{note}（未自动还原）"
        ));
    }
    match tokio::fs::symlink_metadata(&conf_path).await {
        Ok(md) if md.file_type().is_file() => {}
        Ok(_) => {
            return Err(format!(
                "恢复后 {conf_path} 不是普通文件；{note}（未自动还原）"
            ));
        }
        Err(e) => {
            return Err(format!(
                "恢复后找不到 {conf_path}：{e}；{note}（未自动还原）"
            ));
        }
    }

    let mut text = format!(
        "已从 {file_name} 恢复 {} 个文件（{}）；{note}",
        report.files,
        human(report.bytes)
    );
    if !report.skipped.is_empty() {
        text.push_str(&format!(
            "；跳过 {} 个特殊条目：{}",
            report.skipped.len(),
            report.skipped.join("、")
        ));
    }
    Ok(StepOutput {
        text,
        fields: BTreeMap::from([
            ("path".to_string(), archive.clone()),
            ("artifact".to_string(), archive),
            ("pre_restore".to_string(), pre_restore_made),
            ("pre_restore_skipped".to_string(), pre_restore_skipped),
            ("files".to_string(), report.files.to_string()),
            ("bytes".to_string(), report.bytes.to_string()),
            ("skipped".to_string(), report.skipped.join(",")),
        ]),
        plan: vec![],
    })
}

/// 非 unix 平台没有 `zaobot-files`（整个 crate 是 unix 专用）。动作仍然注册，
/// 但明确失败，而不是静默跳过安全检查。
#[cfg(not(unix))]
async fn site_restore(
    _a: &Args<'_>,
    _runner: &Arc<dyn CommandRunner>,
    _dry: bool,
) -> Result<StepOutput, String> {
    Err("站点恢复依赖 zaobot-files 的安全解压，仅支持 Linux".into())
}

/// 幂等追加一行 `include <绝对路径>;`。
///
/// 这是 WAF 接入 nginx 的唯一写入路径：不覆盖文件、不改已有行，只在末尾
/// 追加那一行。`file` 必须是绝对路径，由现有 `written_paths` 过白名单
/// （生产里就是纳管时登记的 `00-zaobot.conf`）。
///
/// 回滚语义是「仅当这次真的追加了才删除该行」。幂等命中时 `changed=false`，
/// 剧本层的 rollback 调 `include_remove`（同样幂等），不会误删用户早就写进去
/// 的同一行。
async fn include_ensure(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let file = a.abs("file")?;
    let line = a.req("line")?.trim();
    check_include_line(line)?;

    let parent = std::path::Path::new(file.as_str())
        .parent()
        .ok_or_else(|| format!("{} 没有父目录", file.as_str()))?;
    if !dry && !parent.exists() {
        return Err(format!(
            "父目录不存在：{}（先加一步 mkdir_p）",
            parent.display()
        ));
    }

    let existing = if dry {
        tokio::fs::read_to_string(file.as_str())
            .await
            .unwrap_or_default()
    } else {
        match tokio::fs::read_to_string(file.as_str()).await {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("读 {} 失败：{e}", file.as_str())),
        }
    };
    if has_exact_line(&existing, line) {
        return Ok(StepOutput {
            text: format!("{} 已含该 include 行，无需改动", file.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), file.as_str().to_string()),
                ("changed".to_string(), "false".to_string()),
                ("line".to_string(), line.to_string()),
            ]),
            plan: if dry {
                vec![format!("keep include line in {}", file.as_str())]
            } else {
                vec![]
            },
        });
    }

    if dry {
        return Ok(StepOutput {
            text: format!("将追加 include 行到 {}", file.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), file.as_str().to_string()),
                ("changed".to_string(), "true".to_string()),
                ("line".to_string(), line.to_string()),
            ]),
            plan: vec![format!("append `{}` to {}", line, file.as_str())],
        });
    }

    let stamp = crate::time::now_secs();
    let backup = format!("{}.bak-zaobot-{stamp}", file.as_str());
    if !existing.is_empty() {
        tokio::fs::write(&backup, existing.as_bytes())
            .await
            .map_err(|e| format!("备份 {backup} 失败：{e}"))?;
    }

    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(line);
    next.push('\n');

    let tmp = format!("{}.zaobot-tmp", file.as_str());
    tokio::fs::write(&tmp, next.as_bytes())
        .await
        .map_err(|e| format!("写临时文件失败：{e}"))?;
    tokio::fs::rename(&tmp, file.as_str()).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("重命名到 {} 失败：{e}", file.as_str())
    })?;

    Ok(StepOutput {
        text: format!("已追加 include 行到 {}（备份 {}）", file.as_str(), backup),
        fields: BTreeMap::from([
            ("path".to_string(), file.as_str().to_string()),
            ("changed".to_string(), "true".to_string()),
            ("line".to_string(), line.to_string()),
            ("backup".to_string(), backup),
        ]),
        plan: vec![],
    })
}

/// 删除一行 `include …;`。幂等：行不在就不改。
///
/// 给 `include_ensure` 的 rollback 用。只删**完全相同**的那一行，
/// 不会碰到文件里别的 include。
async fn include_remove(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let file = a.abs("file")?;
    let line = a.req("line")?.trim();
    check_include_line(line)?;

    // 只在对应的 include_ensure 真的追加过时才删。幂等命中（changed=false）
    // 走回滚不能把用户原来就有的同一行掀掉。
    if let Some(flag) = a.opt("only_if") {
        let skip = matches!(
            flag.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        );
        if skip {
            return Ok(StepOutput {
                text: format!("{} 上次未追加该行，跳过撤回", file.as_str()),
                fields: BTreeMap::from([
                    ("path".to_string(), file.as_str().to_string()),
                    ("changed".to_string(), "false".to_string()),
                ]),
                plan: vec![],
            });
        }
    }

    let existing = match tokio::fs::read_to_string(file.as_str()).await {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(StepOutput {
                text: format!("{} 不存在，无需撤回 include 行", file.as_str()),
                fields: BTreeMap::from([
                    ("path".to_string(), file.as_str().to_string()),
                    ("changed".to_string(), "false".to_string()),
                ]),
                plan: vec![],
            });
        }
        Err(e) => return Err(format!("读 {} 失败：{e}", file.as_str())),
    };
    if !has_exact_line(&existing, line) {
        return Ok(StepOutput {
            text: format!("{} 不含该 include 行，无需撤回", file.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), file.as_str().to_string()),
                ("changed".to_string(), "false".to_string()),
            ]),
            plan: vec![],
        });
    }

    if dry {
        return Ok(StepOutput {
            text: format!("将从 {} 撤回 include 行", file.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), file.as_str().to_string()),
                ("changed".to_string(), "true".to_string()),
            ]),
            plan: vec![format!("remove `{}` from {}", line, file.as_str())],
        });
    }

    let next: String =
        existing
            .lines()
            .filter(|l| l.trim() != line)
            .fold(String::new(), |mut acc, l| {
                acc.push_str(l);
                acc.push('\n');
                acc
            });
    tokio::fs::write(file.as_str(), next.as_bytes())
        .await
        .map_err(|e| format!("写回 {} 失败：{e}", file.as_str()))?;
    Ok(StepOutput {
        text: format!("已从 {} 撤回 include 行", file.as_str()),
        fields: BTreeMap::from([
            ("path".to_string(), file.as_str().to_string()),
            ("changed".to_string(), "true".to_string()),
        ]),
        plan: vec![],
    })
}

fn check_include_line(line: &str) -> Result<(), String> {
    if line.is_empty() {
        return Err("line 不能为空".into());
    }
    if line
        .chars()
        .any(|c| c.is_control() || c == '\n' || c == '\r')
    {
        return Err("line 不能含换行或控制字符".into());
    }
    if !line.starts_with("include ") || !line.ends_with(';') {
        return Err(format!(
            "line 必须是 `include <绝对路径>;` 一行，收到 `{line}`"
        ));
    }
    let rest = line
        .strip_prefix("include ")
        .unwrap()
        .trim_end_matches(';')
        .trim()
        .trim_matches('"')
        .trim_matches('\'');
    if rest.is_empty() || !rest.starts_with('/') {
        return Err(format!("include 的目标必须是绝对路径，收到 `{line}`"));
    }
    if rest.contains(';') || rest.contains('\n') {
        return Err("include 目标路径含非法字符".into());
    }
    Ok(())
}

fn has_exact_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l.trim() == line)
}

/// 把 `file_write` 写前备份拷回去。没有备份（当时是新建）就把新文件删掉。
///
/// 路径必须绝对、过白名单。备份路径由上一步的 `fields.backup` 注入，
/// 剧本 YAML 里写 `{{ steps.write_http.backup }}`。
///
/// **backup 非空时必须是同目录下、以 `<文件名>.bak-zaobot-` 开头的文件。**
/// 否则等于「把任意可读文件复制到任意可写路径」——`master.key` 拷进站点根
/// 就是这个口子。空 backup 仍表示「当时是新建，删掉新文件」，不读任何源。
async fn file_restore(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let path = a.abs("path")?;
    let backup = a.opt("backup").unwrap_or("").trim();
    if !backup.is_empty() {
        check_restore_backup(path.as_str(), backup)?;
    }
    // P0/P1：目标/备份的软链与真实父目录必须在 copy 之前拆穿。
    check_restore_targets(path.as_str(), backup).await?;

    if dry {
        let plan = if backup.is_empty() {
            format!("unlink {}", path.as_str())
        } else {
            format!("restore {} from {}", path.as_str(), backup)
        };
        return Ok(StepOutput {
            text: format!("将恢复 {}", path.as_str()),
            fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
            plan: vec![plan],
        });
    }

    if backup.is_empty() {
        match tokio::fs::remove_file(path.as_str()).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("删除 {} 失败：{e}", path.as_str())),
        }
        return Ok(StepOutput {
            text: format!("已删除新建的 {}", path.as_str()),
            fields: BTreeMap::from([
                ("path".to_string(), path.as_str().to_string()),
                ("restored".to_string(), "false".to_string()),
            ]),
            plan: vec![],
        });
    }

    // copy 前再复核一次，缩小检查与落盘之间的窗口（仍非原子，见 ADR-027 §9）。
    reject_symlink_leaf(path.as_str()).await?;
    check_backup_regular(backup).await?;
    tokio::fs::copy(backup, path.as_str())
        .await
        .map_err(|e| format!("从 {backup} 恢复 {} 失败：{e}", path.as_str()))?;

    // copy 后复核：目标必须是普通文件而不是被换上的软链，父目录仍是同一个
    // 真实目录。检查失败时文件可能已写入——报错而不是假装成功。
    let md = tokio::fs::symlink_metadata(path.as_str())
        .await
        .map_err(|e| format!("恢复后无法复核 {}：{e}", path.as_str()))?;
    if md.file_type().is_symlink() || !md.is_file() {
        return Err(format!(
            "恢复后复核失败：{} 不是普通文件（可能在检查与写入之间被并发改写）",
            path.as_str()
        ));
    }
    if let Ok(bmd) = tokio::fs::symlink_metadata(backup).await
        && bmd.file_type().is_symlink()
    {
        return Err(format!(
            "恢复后复核失败：备份 {backup} 在写入期间变成了软链（可能被并发改写）"
        ));
    }
    let target_dir = std::path::Path::new(path.as_str())
        .parent()
        .and_then(|p| std::fs::canonicalize(p).ok());
    let backup_dir = std::path::Path::new(backup)
        .parent()
        .and_then(|p| std::fs::canonicalize(p).ok());
    if target_dir.is_none() || target_dir != backup_dir {
        return Err(format!(
            "恢复后复核失败：目标父目录与备份父目录在写入期间不再一致（{}）",
            path.as_str()
        ));
    }

    Ok(StepOutput {
        text: format!("已从 {backup} 恢复 {}", path.as_str()),
        fields: BTreeMap::from([
            ("path".to_string(), path.as_str().to_string()),
            ("restored".to_string(), "true".to_string()),
        ]),
        plan: vec![],
    })
}

/// 目标叶子存在且是软链（含悬空软链）→ 拒绝。不跟随。
async fn reject_symlink_leaf(path: &str) -> Result<(), String> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(md) if md.file_type().is_symlink() => Err(format!(
            "拒绝恢复 {path}：目标路径是软链，面板剧本不直接写；请改用安全动作"
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("无法检查 {path}：{e}")),
    }
}

/// 备份必须存在、是普通文件、不是软链。
async fn check_backup_regular(backup: &str) -> Result<(), String> {
    let md = tokio::fs::symlink_metadata(backup)
        .await
        .map_err(|e| format!("备份文件 {backup} 不可用：{e}"))?;
    if md.file_type().is_symlink() {
        return Err(format!("拒绝从 {backup} 恢复：备份文件是软链"));
    }
    if !md.is_file() {
        return Err(format!("拒绝从 {backup} 恢复：备份不是普通文件"));
    }
    Ok(())
}

/// `file_restore` 落盘前的软链复核（C2c P0/P1）。
///
/// `tokio::fs::copy` 会跟随目标叶子软链：目标若是指向
/// `/etc/nginx/nginx.conf` 的链（无论悬空与否），copy 写穿的是链接目标，
/// 不是链接本身；父目录软链同理会把 copy 引到别的目录。因此：
///
/// 1. 目标祖先、备份祖先不能有软链；
/// 2. 目标叶子不能是软链（悬空也算）；
/// 3. 备份必须是普通文件、非软链；
/// 4. 目标父目录与备份父目录 canonicalize 后必须相同（同目录不能只按词法）。
async fn check_restore_targets(path: &str, backup: &str) -> Result<(), String> {
    let target = std::path::Path::new(path);
    if crate::pathsafe::symlink_in_ancestors(target) {
        return Err(format!(
            "拒绝恢复 {path}：路径包含软链，面板剧本不直接写；请改用安全动作"
        ));
    }
    reject_symlink_leaf(path).await?;

    if backup.is_empty() {
        return Ok(());
    }
    let backup_p = std::path::Path::new(backup);
    if crate::pathsafe::symlink_in_ancestors(backup_p) {
        return Err(format!("拒绝从 {backup} 恢复：备份路径包含软链"));
    }
    check_backup_regular(backup).await?;

    let parent = target
        .parent()
        .ok_or_else(|| format!("{path} 没有父目录"))?;
    // 同目录校验已在 `check_restore_backup` 做过词法版；这里按真实路径再比一次。
    let target_dir = std::fs::canonicalize(parent)
        .map_err(|e| format!("目标父目录不可用 {}：{e}", parent.display()))?;
    let backup_parent = backup_p.parent().unwrap_or(std::path::Path::new("/"));
    let backup_dir = std::fs::canonicalize(backup_parent)
        .map_err(|e| format!("备份父目录不可用 {}：{e}", backup_parent.display()))?;
    if target_dir != backup_dir {
        return Err(format!(
            "backup 必须与目标同目录（解析软链后）：目标在 {}，备份在 {}",
            target_dir.display(),
            backup_dir.display()
        ));
    }
    Ok(())
}

/// `backup` 必须与 `path` 同目录，且文件名以 `<path 的文件名>.bak-zaobot-` 开头。
/// 词法规范化（消掉 `.` / `..`），不做 IO——路径还不存在时也要能拒。
fn check_restore_backup(path: &str, backup: &str) -> Result<(), String> {
    let backup_abs = AbsPath::new(backup).map_err(|e| format!("backup：{e}"))?;
    let path_n = normalize_lex(path);
    let bak_n = normalize_lex(backup_abs.as_str());
    let parent = path_n
        .parent()
        .ok_or_else(|| format!("{} 没有父目录", path))?;
    if bak_n.parent() != Some(parent) {
        return Err(format!(
            "backup 必须与目标同目录（收到 `{backup}`，目标在 {}）",
            parent.display()
        ));
    }
    let want = format!(
        "{}.bak-zaobot-",
        path_n
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
    );
    let name = bak_n
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default();
    if !name.starts_with(&want) {
        return Err(format!("backup 文件名必须以 `{want}` 开头，收到 `{name}`"));
    }
    Ok(())
}

fn normalize_lex(raw: &str) -> std::path::PathBuf {
    use std::path::{Component, Path, PathBuf};
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    for c in Path::new(raw).components() {
        match c {
            Component::RootDir | Component::Prefix(_) => stack.clear(),
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(s) => stack.push(s.to_os_string()),
        }
    }
    let mut out = PathBuf::from("/");
    for s in stack {
        out.push(s);
    }
    out
}

/// 把 `from` 的内容复制到 `to`。**只创建新文件**：目标已存在就拒绝。
///
/// 这是整套动作里唯一「读任意位置、写白名单」的一个（`guard::written_paths`
/// 只登记 `to`）。它存在的理由只有一个场景：把宿主已有的 nginx 配置搬进
/// ZaoBot 的目录（ADR-011）。三种边界都由这个动作本身挡住：
///
/// - 不移动、不删源：`from` 从头到尾只被读。宿主的站还在原地服务，
///   失败最坏的结果是 ZaoBot 目录里多一个文件。
/// - 不覆盖：目标存在就报错。新建和导入是两个语义，覆盖会让用户以为在
///   「刷新」配置，实际丢掉 ZaoBot 里可能有的人工改动（ADR-011 决策六）。
/// - **不备份**：备份是「改写已有内容」的保险。这个动作永远只往空位上落文件，
///   没有旧内容可丢，写 `.bak` 只会让 `sites-available` 里长出一堆没人认领
///   的副本——而那些副本会被 `sites-available/*.conf` 的遍历逻辑看见。
///
/// 顺序：源检查 → 上限 → 目标冲突 → 父目录 → 读 → 原子写。
/// 凡是「不该做」的判断都排在「做」之前，失败时不留下任何痕迹。
async fn file_copy(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let from = a.abs("from")?;
    let to = a.abs("to")?;
    let mode = parse_mode(a.opt("mode"))?;

    // 跟随软链（`metadata` 而不是 `symlink_metadata`）：用户从宿主
    // `sites-enabled/` 里复制的路径十条有九条是软链，而他要的显然是
    // 「那个站的内容」。这与 `require_path` 的不跟随取向不矛盾——那边问
    // 「这条链接还在不在」，这边问「内容是什么」。
    let src = tokio::fs::metadata(from.as_str())
        .await
        .map_err(|e| format!("源文件不可访问：{}（{e}）", from.as_str()))?;
    if !src.is_file() {
        return Err(format!(
            "源不是普通文件：{}（导入只复制配置文件）",
            from.as_str()
        ));
    }

    // header 末尾补换行。`header` 从剧本渲染过来，多行文本的最后一行不一定
    // 有换行符（`header: |-` 会把结尾的换行剥掉，单行写法本来就没有）。
    // 不补就会和源文件的第一个 token 粘成 `# ... 导入于 ...server {`——
    // 那一行被注释掉，`server {` 就没了，产物是坏配置，而且坏得很安静：
    // 文件在、字节数正常、`require_path` 照样说它存在。
    let header = a.opt("header").map(|h| {
        let mut h = h.to_string();
        if !h.ends_with('\n') {
            h.push('\n');
        }
        h
    });

    let total = src.len() + header.as_ref().map_or(0, |h| h.len() as u64);
    // 和 file_write 同一个上限：nginx 配置没有 256KB 的道理，
    // 撞上这个数基本就是「路径写错，复制了一份日志」。
    if total > 256 * 1024 {
        return Err(format!(
            "{} 有 {total} 字节，复制过去超过 256KB，配置文件不该这么大（是不是把日志当成配置了）",
            from.as_str()
        ));
    }

    let bytes_fields = BTreeMap::from([
        ("path".to_string(), to.as_str().to_string()),
        ("src".to_string(), from.as_str().to_string()),
        ("bytes".to_string(), total.to_string()),
        ("header".to_string(), header.is_some().to_string()),
    ]);

    // 预演：源是外部给的前提，读一下大小是对的（只读操作，且能报出真实字节数）。
    // 但**不查目标是否存在、不查父目录**：前面步骤的 mkdir_p / unlink 在预演里
    // 只出了计划，磁盘上还是旧样子。拿旧样子去判「能不能写」，会把「真跑会成功」
    // 的剧本判成失败——`require_path` 的 `origin: output` 是同一个道理。
    if dry {
        return Ok(StepOutput {
            text: format!("将复制 {} → {}（{total} 字节）", from.as_str(), to.as_str()),
            fields: bytes_fields,
            plan: vec![format!(
                "copy {} -> {} ({total} bytes)",
                from.as_str(),
                to.as_str()
            )],
        });
    }

    // 用 `symlink_metadata`：指向空处的一条断链同样占着这个名字，
    // 而 `rename` 会直接把它盖掉——「目标已存在」必须包括这种情况。
    match tokio::fs::symlink_metadata(to.as_str()).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("无法检查 {}：{e}", to.as_str())),
        Ok(_) => {
            return Err(format!(
                "{} 已存在，导入不覆盖已有站点。要更新这个站的配置，请到站点页编辑它（那里有预演、有 diff），\
                 或者先删掉再导入。",
                to.as_str()
            ));
        }
    }

    if let Some(parent) = std::path::Path::new(to.as_str()).parent() {
        if !parent.exists() {
            return Err(format!(
                "父目录不存在：{}（先加一步 mkdir_p）",
                parent.display()
            ));
        }
    }

    let body = tokio::fs::read(from.as_str())
        .await
        .map_err(|e| format!("读取 {} 失败：{e}", from.as_str()))?;
    let mut content = Vec::with_capacity(total as usize);
    if let Some(h) = &header {
        content.extend_from_slice(h.as_bytes());
    }
    content.extend_from_slice(&body);

    // 原子写：临时文件 + rename。中途断电不会在 sites-available 里留下
    // 半个配置文件——那东西会被下一次扫描当成一个坏掉的站。
    let tmp = format!("{}.zaobot-tmp", to.as_str());
    tokio::fs::write(&tmp, &content)
        .await
        .map_err(|e| format!("写临时文件失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = tokio::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).await;
    }
    tokio::fs::rename(&tmp, to.as_str()).await.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("重命名到 {} 失败：{e}", to.as_str())
    })?;

    // 报告里用真正写下去的字节数，不用上面按 metadata 估的那个：
    // 文件在「量大小」与「读内容」之间被改写过的话，两者会差几个字节。
    let mut fields = bytes_fields;
    fields.insert("bytes".to_string(), content.len().to_string());

    Ok(StepOutput {
        text: format!(
            "已从 {} 复制到 {}（{} 字节，mode {:o}）",
            from.as_str(),
            to.as_str(),
            content.len(),
            mode
        ),
        fields,
        plan: vec![],
    })
}

async fn symlink(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let target = a.abs("target")?;
    let link = a.abs("link")?;

    // P0：`link` 只登记了自己，target 不进门。`/tmp/x -> /etc` 再借
    // `file_write /tmp/x/cron.d/zaobot` 就能绕过敏感清单。target 不写，但会把
    // 后续写动作引到别处，所以在这里按真实落点（含父目录软链/悬空链）判定。
    if crate::pathsafe::is_sensitive_host_path(std::path::Path::new(target.as_str())) {
        return Err(format!(
            "拒绝创建软链 {}：目标 {} 解析后是宿主敏感路径，面板剧本不直接写；请改用安全动作",
            link.as_str(),
            target.as_str()
        ));
    }

    if dry {
        return Ok(StepOutput {
            text: format!("将把 {} 链接到 {}", link.as_str(), target.as_str()),
            fields: BTreeMap::from([("link".to_string(), link.as_str().to_string())]),
            plan: vec![format!("ln -sfn {} {}", target.as_str(), link.as_str())],
        });
    }

    match tokio::fs::symlink_metadata(link.as_str()).await {
        Ok(md) if md.is_symlink() => {
            tokio::fs::remove_file(link.as_str())
                .await
                .map_err(|e| format!("移除旧链接失败：{e}"))?;
        }
        Ok(_) => {
            // 同名普通文件：拒绝覆盖。用户的东西不能被一个剧本顺手改掉。
            return Err(format!("{} 已存在且不是软链，拒绝覆盖", link.as_str()));
        }
        Err(_) => {}
    }

    #[cfg(unix)]
    {
        if let Some(parent) = std::path::Path::new(link.as_str()).parent() {
            if !parent.exists() {
                return Err(format!("链接的父目录不存在：{}", parent.display()));
            }
        }
        tokio::fs::symlink(target.as_str(), link.as_str())
            .await
            .map_err(|e| format!("创建软链失败：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        return Err("symlink 只在 Linux 上可用".into());
    }

    Ok(StepOutput {
        text: format!("{} → {}", link.as_str(), target.as_str()),
        fields: BTreeMap::from([("link".to_string(), link.as_str().to_string())]),
        plan: vec![],
    })
}

async fn unlink(a: &Args<'_>, dry: bool) -> Result<StepOutput, String> {
    let path = a.abs("path")?;

    if dry {
        return Ok(StepOutput {
            text: format!("将删除 {}", path.as_str()),
            fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
            plan: vec![format!("rm -f {}", path.as_str())],
        });
    }

    match tokio::fs::symlink_metadata(path.as_str()).await {
        Err(_) => Ok(StepOutput {
            text: format!("{} 不存在（无需删除）", path.as_str()),
            fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
            plan: vec![],
        }),
        Ok(md) if md.is_dir() => Err(format!("{} 是目录，unlink 不删目录", path.as_str())),
        Ok(_) => {
            tokio::fs::remove_file(path.as_str())
                .await
                .map_err(|e| format!("删除失败：{e}"))?;
            Ok(StepOutput {
                text: format!("已删除 {}", path.as_str()),
                fields: BTreeMap::from([("path".to_string(), path.as_str().to_string())]),
                plan: vec![],
            })
        }
    }
}

// ---------------- nginx ----------------

async fn nginx_test(a: &Args<'_>, runner: &Arc<dyn CommandRunner>) -> Result<StepOutput, String> {
    // conf 可选：不传就是 `nginx -t`，用它编译时指定的主配置。
    // 纳管后的站点配置在 conf.d 里，走默认配置才会被检查到。
    let conf = match a.opt("conf") {
        Some(c) => Some(AbsPath::new(c).map_err(|e| format!("conf：{e}"))?),
        None => None,
    };
    let mut argv = vec!["-t".to_string()];
    if let Some(c) = &conf {
        argv.push("-c".into());
        argv.push(c.as_str().to_string());
    }
    let out = run(runner, "nginx", &argv, 30).await?;

    let text = format!("{}{}", out.stdout, out.stderr);
    // 校验不过就是失败：这是所有站点剧本的闸门。
    // 早先这里返回 Ok(ok=false)，结果「配置坏了」被当成执行成功，
    // 下一步的 reload 会把坏配置推上去。
    if !out.success() {
        // 先判权限，再判通用失败。以普通用户跑 `nginx -t` 时 stderr 里同时有
        // `open() ".../nginx.pid" failed (13: Permission denied)` 和
        // `configuration file ... test failed`——先判通用失败会把真正的原因
        // 吞掉，用户拿着「配置校验失败」去查一个并不存在的语法错误。
        if out
            .stderr
            .to_ascii_lowercase()
            .contains("permission denied")
        {
            return Err(format!(
                "没有权限读取 nginx 的运行时文件（pid 文件或日志），校验需要 root。原始输出：{}",
                truncate(&first_line(&out.stderr), 500)
            ));
        }
        return Err(format!(
            "nginx 配置校验失败：{}",
            truncate(&first_line(&out.stderr), 500)
        ));
    }

    Ok(StepOutput {
        text: match &conf {
            Some(c) => format!("配置校验通过（{}）", c.as_str()),
            None => "配置校验通过（默认主配置）".to_string(),
        },
        fields: BTreeMap::from([
            ("ok".to_string(), "true".to_string()),
            ("output".to_string(), truncate(&text, 2000)),
        ]),
        plan: vec![],
    })
}

async fn nginx_reload(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    // 面板纳管的不一定是名为 nginx 的单元。FRF 上实测：机器自带的
    // nginx.service 是个 LSB 脚本，同时还有宝塔的与容器里的两个 master。
    // 硬编码 `reload nginx` 会重载「另一个」。
    let unit = match a.opt("unit") {
        Some(u) => UnitName::new(u).map_err(|e| format!("unit：{e}"))?,
        None => UnitName::new("nginx").expect("默认值不可能是非法的"),
    };
    let unit = unit.as_str().to_string();

    if dry {
        // 预演只出计划：is-active 要等 reload 真的执行过才有意义，
        // 此刻去问只会读到「重载之前」的状态，跟「重载后还活着吗」无关。
        return Ok(StepOutput {
            text: format!("将执行 systemctl reload {unit}"),
            fields: BTreeMap::from([("unit".to_string(), unit.clone())]),
            plan: vec![format!("systemctl reload {unit}")],
        });
    }

    let out = run(
        runner,
        "systemctl",
        &["reload".to_string(), unit.clone()],
        60,
    )
    .await?;
    if !out.success() {
        return Err(reload_reason(&unit, &out.stderr));
    }

    // reload 的退出码只说明「信号送到了」。端口被占、证书读不到、worker 起不来
    // 的 nginx 一样会让 systemctl 返回 0，然后静悄悄下线——`nginx -t` 只看语法，
    // 看不出来这些。所以成功之后再确认一次它还活着。
    let state = run(
        runner,
        "systemctl",
        &["is-active".to_string(), unit.clone()],
        15,
    )
    .await?;
    if !state.success() {
        // is-active 把状态打在 stdout（failed/inactive/activating），失败时
        // 也可能只给 stderr。两处都看一眼，别报一个空的 <state>。
        let now = first_line(&state.stdout);
        let now = if now.is_empty() {
            first_line(&state.stderr)
        } else {
            now
        };
        return Err(format!(
            "reload 命令成功了，但 {unit} 现在是「{now}」。立刻检查日志：journalctl -u {unit} -n 50"
        ));
    }

    Ok(StepOutput {
        text: format!("{unit} 已重载，当前 active"),
        fields: BTreeMap::from([
            ("unit".to_string(), unit),
            ("reloaded".to_string(), "true".to_string()),
            ("active".to_string(), "active".to_string()),
        ]),
        plan: vec![],
    })
}

/// `systemctl reload` 失败的分类。
///
/// 单元没有 `ExecReload` 时 systemd 只说
/// `Job type reload is not applicable for unit nginx.service`，这句话对用户
/// 毫无意义，得翻译成「换个动作」。
///
/// **先判 `not applicable`，再判 `not found`。** 两类消息里都会出现
/// `not ...` 这种片段，不同 systemd 版本的措辞还会互相掺；而这两种结论的
/// 严重程度完全不同：「不存在」是在断言这台机器上没有这个单元，「不支持
/// 平滑重载」只是说这个单元没配 ExecReload。先判 `not found` 会把一个
/// 明明存在、只是不支持 reload 的单元报成「不存在」，用户转而去查一个
/// 根本没丢失的单元，真正该改的 ExecReload 反而没人看。
fn reload_reason(unit: &str, stderr: &str) -> String {
    let s = stderr.to_ascii_lowercase();
    if s.contains("not applicable") {
        return format!(
            "{unit} 没有 ExecReload，不支持平滑重载。用剧本的「重启」代替，或者手工改单元的 ExecReload。"
        );
    }
    if s.contains("not found") || s.contains("not loaded") {
        return format!("{unit} 不存在。这台机器上的 nginx 可能不是 systemd 管理的。");
    }
    if s.contains("permission denied") || s.contains("access denied") {
        return "权限不足。面板需要以 root 运行才能重载服务。".into();
    }
    format!("nginx reload 失败：{}", first_line(stderr))
}

// ---------------- 防火墙（ufw / firewalld） ----------------
//
// 只管理**一个**管理器：ufw 或 firewalld。两个都装时动作层直接拒绝——
// 两个同时生效的防火墙规则会互相覆盖，用户以为是「双保险」，实际结果是
// 哪条生效取决于谁最后 reload。
//
// 启用流程（ADR-019 决策六）的顺序不能改：先补 SSH 与面板端口的放行规则，
// 再启用，再自检；自检失败立刻停用。任何一步反过来，用户都可能被锁在机器外面。
//
// 预演只执行**读**命令（`ufw status` / `firewall-cmd --list-all` / `sshd -T`），
// 所有写命令只进 plan——与其余动作的读写分界一致。

/// sshd 主配置。读不到时回退到它，再读不到就按 22。
const SSH_CONFIG: &str = "/etc/ssh/sshd_config";

/// 自检的超时。回环上 500ms 足够；等更久只会延长「防火墙已启用但访问已断」
/// 的时间窗口。
const SELF_CHECK_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FwManager {
    Ufw,
    Firewalld,
}

impl FwManager {
    fn name(self) -> &'static str {
        match self {
            Self::Ufw => "ufw",
            Self::Firewalld => "firewalld",
        }
    }

    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ufw" => Ok(Self::Ufw),
            "firewalld" => Ok(Self::Firewalld),
            other => Err(format!("manager 只能是 ufw 或 firewalld，收到 `{other}`")),
        }
    }
}

/// 一条规则的展示形状。`to` 里带协议（`22/tcp`）或服务名（`ssh`）。
/// 没有 `comment` 字段：两个管理器里只有 firewalld 有，前端表格只需要这四列。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
struct FwRule {
    to: String,
    action: String,
    from: String,
}

#[derive(Debug, Clone)]
struct UfwSnapshot {
    active: bool,
    rules: Vec<FwRule>,
}

#[derive(Debug, Clone)]
struct FirewalldSnapshot {
    running: bool,
    /// 运行态（`--list-all`）
    rules: Vec<FwRule>,
    /// 永久配置（`--list-all --permanent`）
    permanent_rules: Vec<FwRule>,
}

/// 一次探测的结果。`None` = 命令不可用/没装/非 root，而不是「未启用」。
#[derive(Debug, Clone, Default)]
struct FirewallSnapshot {
    ufw: Option<UfwSnapshot>,
    firewalld: Option<FirewalldSnapshot>,
}

impl FirewallSnapshot {
    /// 当前管理器。两个都装 → 拒绝；都没有 → 拒绝。
    fn manager(&self) -> Result<FwManager, String> {
        match (self.ufw.is_some(), self.firewalld.is_some()) {
            (true, true) => Err(CONFLICT_MESSAGE.into()),
            (true, false) => Ok(FwManager::Ufw),
            (false, true) => Ok(FwManager::Firewalld),
            (false, false) => Err("这台机器上没有可管理的防火墙：ufw 与 firewalld 都不可用。\
                 面板不自动安装防火墙，请先安装并启用其中一个。"
                .into()),
        }
    }

    fn active(&self) -> bool {
        self.ufw.as_ref().is_some_and(|u| u.active)
            || self.firewalld.as_ref().is_some_and(|f| f.running)
    }

    /// 检查某端口是否已有对指定协议的放行规则。
    ///
    /// 同时看运行态与永久配置：firewalld 刚加完 permanent 还没 reload 时，
    /// 只看运行态会重复添加。
    fn has_allow(&self, manager: FwManager, port: u16, proto: &str) -> bool {
        let mut rules: Vec<&FwRule> = Vec::new();
        match manager {
            FwManager::Ufw => {
                if let Some(u) = &self.ufw {
                    rules.extend(u.rules.iter());
                }
            }
            FwManager::Firewalld => {
                if let Some(f) = &self.firewalld {
                    rules.extend(f.rules.iter());
                    rules.extend(f.permanent_rules.iter());
                }
            }
        }
        let proto_any = format!("{port}/{proto}");
        let bare = port.to_string();
        rules.iter().any(|r| {
            // 只把「来源不限制」的规则当作安全网。只放行 10.0.0.0/8 的规则
            // 也算「有 allow」，启用后在外面的人立刻断线——那正是 ADR-019
            // 说的「宁可多一条规则也不能 SSH 连不上」。
            r.action == "allow"
                && r.from == "Anywhere"
                && (r.to == proto_any
                    || r.to == bare
                    // firewalld 用服务名表达：ssh 就是 22/tcp
                    || (manager == FwManager::Firewalld && port == 22 && r.to == "ssh"))
        })
    }
}

const CONFLICT_MESSAGE: &str = "同时安装了 ufw 与 firewalld：面板只管理一个防火墙。\
     请先停用其中一个（ufw disable 或 systemctl disable --now firewalld）再操作。";

async fn firewall_status(runner: &Arc<dyn CommandRunner>) -> Result<StepOutput, String> {
    let snap = probe_firewall(runner).await;
    let (manager, message) = match snap.manager() {
        Ok(m) => (Some(m), String::new()),
        Err(msg) => (None, msg),
    };

    let (rules, permanent_rules) = match manager {
        Some(FwManager::Ufw) => {
            let r = snap
                .ufw
                .as_ref()
                .map(|u| u.rules.clone())
                .unwrap_or_default();
            (r.clone(), r)
        }
        Some(FwManager::Firewalld) => {
            let f = snap.firewalld.as_ref();
            (
                f.map(|x| x.rules.clone()).unwrap_or_default(),
                f.map(|x| x.permanent_rules.clone()).unwrap_or_default(),
            )
        }
        None => (Vec::new(), Vec::new()),
    };
    let diff = rule_diff(&rules, &permanent_rules);
    let active = manager.is_some() && snap.active();
    // 对 ufw 与 firewalld，`active` 与 `running` 同义：ufw 没有守护进程，
    // firewalld 的 `--state running` 就是生效状态。分成两个字段是为了接口
    // 形状与前端「管理器 / 状态」两行显示，不制造两种含义。
    let running = active;

    let value = serde_json::json!({
        "manager": manager.map(FwManager::name),
        "active": active,
        "running": running,
        "rules": rules,
        "permanent_rules": permanent_rules,
        "diff": diff,
        "message": message,
    });

    let text = match manager {
        Some(m) if active => format!(
            "{} 已启用，{} 条规则{}",
            m.name(),
            rules.len(),
            if diff.is_empty() {
                String::new()
            } else {
                format!("；永久配置与运行态存在 {} 处差异", diff.len())
            }
        ),
        Some(m) => format!("{} 已安装但未启用，{} 条规则", m.name(), rules.len()),
        None => message.clone(),
    };

    Ok(StepOutput {
        text,
        fields: BTreeMap::from([
            (
                "manager".to_string(),
                manager.map(FwManager::name).unwrap_or("").to_string(),
            ),
            ("active".to_string(), active.to_string()),
            ("running".to_string(), running.to_string()),
            (
                "rules".to_string(),
                serde_json::to_string(&rules).unwrap_or_else(|_| "[]".into()),
            ),
            (
                "permanent_rules".to_string(),
                serde_json::to_string(&permanent_rules).unwrap_or_else(|_| "[]".into()),
            ),
            (
                "diff".to_string(),
                serde_json::to_string(&diff).unwrap_or_else(|_| "[]".into()),
            ),
            ("message".to_string(), message),
            (
                "json".to_string(),
                serde_json::to_string(&value).unwrap_or_else(|_| "{}".into()),
            ),
        ]),
        plan: vec![],
    })
}

/// 读两个管理器的状态。只读命令，预演里也可以跑。
async fn probe_firewall(runner: &Arc<dyn CommandRunner>) -> FirewallSnapshot {
    let ufw = run(runner, "ufw", &["status".into(), "--porcelain".into()], 20)
        .await
        .ok()
        .and_then(|out| {
            // 非 root 时 ufw 打的是 `ERROR: You need to be root`，没有 `Status:`。
            // 那不是「未启用」，是「读不到」，按未安装处理。
            let text = format!("{}{}", out.stdout, out.stderr);
            text.contains("Status:").then(|| parse_ufw(&text))
        });

    let fw_state = run(runner, "firewall-cmd", &["--state".into()], 20)
        .await
        .ok();
    let firewalld = match fw_state {
        // `--state` 用退出码表达「没在跑」：装了但停着时 stdout 是 `not running`。
        // 只有这两个取值才算「装了 firewalld」；连不上 D-Bus 之类的报错不算。
        Some(out)
            if matches!(
                out.stdout.trim().to_ascii_lowercase().as_str(),
                "running" | "not running"
            ) =>
        {
            let running = out.stdout.trim().eq_ignore_ascii_case("running");
            let rules = list_firewalld(runner, false).await;
            let permanent_rules = list_firewalld(runner, true).await;
            Some(FirewalldSnapshot {
                running,
                // 停着的 firewalld 读不到运行态；这时把永久配置当成规则表，
                // 页面才能回答「下次启动会放行什么」。差异仍是空的（两者同源）。
                rules: if running {
                    rules
                } else {
                    permanent_rules.clone()
                },
                permanent_rules,
            })
        }
        _ => None,
    };

    FirewallSnapshot { ufw, firewalld }
}

async fn list_firewalld(runner: &Arc<dyn CommandRunner>, permanent: bool) -> Vec<FwRule> {
    let mut args = vec!["--list-all".into()];
    if permanent {
        args.push("--permanent".into());
    }
    match run(runner, "firewall-cmd", &args, 20).await {
        Ok(out) if out.success() => parse_firewalld(&out.stdout),
        // firewalld 没运行时 `--list-all` 会失败；永久配置仍读得到。
        _ => Vec::new(),
    }
}

/// ufw `status --porcelain`。每行是 `to action from`，没有表头。
///
/// 不用 `status numbered`：编号会随规则增删漂移，删除时绝不能按编号——
/// 可能删掉别人的规则。这里只需要展示，`to/action/from` 就够了。
fn parse_ufw(text: &str) -> UfwSnapshot {
    let active = text
        .lines()
        .any(|l| l.trim().eq_ignore_ascii_case("Status: active"));
    let mut rules = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // `Status: active` 与 `--verbose` 的 `Default:` 行都是「说明」不是规则
        if cols.is_empty() || cols[0].ends_with(':') {
            continue;
        }
        // 动作列必须紧随目标。这样 `--verbose` 里的表头与 Default 行都不会误入。
        let at = cols.iter().position(|c| {
            matches!(
                c.to_ascii_uppercase().as_str(),
                "ALLOW"
                    | "ALLOW IN"
                    | "DENY"
                    | "DENY IN"
                    | "REJECT"
                    | "REJECT IN"
                    | "LIMIT"
                    | "LIMIT IN"
            )
        });
        let Some(at) = at else { continue };
        if at == 0 || cols.len() < at + 2 {
            continue;
        }
        let to = strip_v6(&cols[..at].join(" "));
        let action = cols[at].to_ascii_lowercase();
        // `ALLOW IN` 拆成两列，动作名取第一段；IN/OUT 是方向，不是动作
        let action = action.split_whitespace().next().unwrap_or("").to_string();
        let mut from = strip_v6(&cols[at + 1..].join(" "));
        // 部分 ufw 版本在动作后带方向（`ALLOW IN`）；方向不影响规则含义
        if from.starts_with("IN ") {
            from = from[3..].to_string();
        }
        if to.is_empty() || action.is_empty() {
            continue;
        }
        rules.push(FwRule {
            to,
            action,
            from: if from.is_empty() {
                "Anywhere".into()
            } else {
                from
            },
        });
    }
    UfwSnapshot { active, rules }
}

/// `22/tcp (v6)` → `22/tcp`；`Anywhere (v6)` → `Anywhere`。
/// IPv6 的 v6 后缀是 `ufw status` 的标记，不是规则的一部分。
fn strip_v6(s: &str) -> String {
    let s = s.trim();
    s.strip_suffix(" (v6)").unwrap_or(s).trim().to_string()
}

/// firewalld `--list-all`。services/ports/rich rules 三类是面板要展示的。
///
/// 只解析规则，不解析 zone 的 sources/interfaces：那些是「哪个网卡属于这个
/// zone」，不是「放行了什么」，混进规则表会让用户以为多放行了端口。
fn parse_firewalld(text: &str) -> Vec<FwRule> {
    let mut out = Vec::new();
    let mut in_rich = false;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("services:") {
            in_rich = false;
            for svc in rest.split_whitespace() {
                out.push(FwRule {
                    to: svc.to_string(),
                    action: "allow".into(),
                    from: "Anywhere".into(),
                });
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("ports:") {
            in_rich = false;
            for p in rest.split_whitespace() {
                out.push(FwRule {
                    to: p.to_string(),
                    action: "allow".into(),
                    from: "Anywhere".into(),
                });
            }
            continue;
        }
        if t.starts_with("rich rules:") {
            in_rich = true;
            continue;
        }
        if in_rich {
            // rich rules 的条目以 `rule ` 开头；下一个键（`forward-ports:` 等）
            // 出现时结束。空行不会结束区块，因为 rich rule 可能折行。
            if t.starts_with("rule ") {
                if let Some(r) = parse_rich_rule(t) {
                    out.push(r);
                }
                continue;
            }
            if t.contains(':') && !t.starts_with("rule ") {
                in_rich = false;
            }
        }
    }
    out
}

/// `rule family="ipv4" source address="10.0.0.0/8" port port="8080" protocol="tcp" accept comment "zaobot"`
fn parse_rich_rule(line: &str) -> Option<FwRule> {
    let action = if line.contains(" reject") || line.contains(" drop") {
        "deny"
    } else if line.contains(" accept") {
        "allow"
    } else {
        return None;
    };

    let port = quoted(line, "port=\"");
    let proto = quoted(line, "protocol=\"").unwrap_or_else(|| "tcp".into());
    let service = quoted(line, "name=\"");
    let from = if line.contains("source address=\"") {
        quoted(line, "source address=\"")
    } else if line.contains("source ipset=\"") || line.contains("source mac=\"") {
        // 集合来源不是 CIDR，展示为原样标记而不是伪造一个网段
        Some(
            line.split("source ")
                .nth(1)
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "Anywhere".into()),
        )
    } else {
        None
    };

    let to = match (&port, &service) {
        (Some(p), _) => format!("{p}/{proto}"),
        (None, Some(s)) => s.clone(),
        (None, None) => return None,
    };

    Some(FwRule {
        to,
        action: action.into(),
        from: from.unwrap_or_else(|| "Anywhere".into()),
    })
}

/// 取 `key "value"` 形态的属性值。`needle` 包含等号与引号，避免
/// `protocol="tcp"` 被 `port=` 误命中。
fn quoted(line: &str, needle: &str) -> Option<String> {
    let start = line.find(needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn rule_diff(rules: &[FwRule], permanent: &[FwRule]) -> Vec<String> {
    let key = |r: &FwRule| format!("{} {} {}", r.to, r.action, r.from);
    let run_set: std::collections::BTreeSet<String> = rules.iter().map(key).collect();
    let perm_set: std::collections::BTreeSet<String> = permanent.iter().map(key).collect();
    let mut out = Vec::new();
    for r in perm_set.difference(&run_set) {
        out.push(format!("仅永久配置：{r}"));
    }
    for r in run_set.difference(&perm_set) {
        out.push(format!("仅运行态：{r}"));
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FwOperation {
    Allow,
    Deny,
    Delete,
    /// 私有操作：删除一条 deny 规则（ADR-037 回滚用）。
    /// `parse` 不接受它——`firewall_rule` 动作的公开参数面不变，
    /// 只有 `firewall_revert_now` 直接构造。
    DeleteDeny,
}

impl FwOperation {
    fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            "delete" => Ok(Self::Delete),
            other => Err(format!(
                "operation 只能是 allow / deny / delete，收到 `{other}`"
            )),
        }
    }

    /// 记录里保存的操作名（ADR-037）。
    fn name(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Delete => "delete",
            Self::DeleteDeny => "delete_deny",
        }
    }
}

fn parse_port(raw: &str) -> Result<u16, String> {
    let n: i64 = raw
        .trim()
        .parse()
        .map_err(|_| format!("port 需要整数 1-65535，收到 `{raw}`"))?;
    if !(1..=65535).contains(&n) {
        return Err(format!("port 应在 1-65535，收到 {n}"));
    }
    Ok(n as u16)
}

fn parse_protocol(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "tcp" => Ok("tcp".into()),
        "udp" => Ok("udp".into()),
        other => Err(format!("protocol 只能是 tcp 或 udp，收到 `{other}`")),
    }
}

/// `from` 只接受 IP 或 CIDR。解析用 `std::net`，不接受主机名——
/// 主机名会在防火墙运行时被解析成「当时的地址」，规则的含义随 DNS 变化。
fn validate_source(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("from 不能为空（不限制来源就不要传这个参数）".into());
    }
    let (ip, prefix) = match s.split_once('/') {
        Some((ip, p)) if !p.is_empty() => (ip, Some(p)),
        Some(_) => return Err(format!("from 的 CIDR 前缀为空：`{s}`")),
        None => (s, None),
    };
    let addr: std::net::IpAddr = ip
        .parse()
        .map_err(|_| format!("from 需要 IP 或 CIDR（IPv4/IPv6），收到 `{s}`"))?;
    if let Some(p) = prefix {
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let n: u8 = p
            .parse()
            .map_err(|_| format!("from 的 CIDR 前缀不是数字：`{s}`"))?;
        if n > max {
            return Err(format!("from 的 CIDR 前缀超过 {max}：`{s}`"));
        }
    }
    Ok(s.to_string())
}

fn source_family(from: Option<&str>) -> &'static str {
    match from {
        Some(cidr) if cidr.contains(':') => "ipv6",
        // 不带来源时默认 ipv4：firewalld 的 rich rule 不写 family 时按 ipv4 处理，
        // 显式写出来能让用户在界面里看到边界（IPv6 的放行需要另加一条）。
        _ => "ipv4",
    }
}

/// ufw 的 argv。`delete` 与 `allow` 的参数完全一致——ufw 没有注释字段，
/// 能匹配上的只有「一模一样的规则」。
fn ufw_argv(op: FwOperation, port: u16, proto: &str, from: Option<&str>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    if matches!(op, FwOperation::Delete | FwOperation::DeleteDeny) {
        v.push("delete".into());
    }
    match op {
        FwOperation::Deny | FwOperation::DeleteDeny => {
            v.push("deny".into());
            v.push(format!("{port}/{proto}"));
        }
        FwOperation::Allow | FwOperation::Delete => {
            v.push("allow".into());
            match from {
                Some(cidr) => {
                    v.extend([
                        "from".into(),
                        cidr.into(),
                        "to".into(),
                        "any".into(),
                        "port".into(),
                        port.to_string(),
                        "proto".into(),
                        proto.into(),
                    ]);
                }
                None => v.push(format!("{port}/{proto}")),
            }
        }
    }
    v
}

/// firewalld 的 rich rule。只拼已校验的 port/proto/cidr；动作 accept / drop；
/// `comment "zaobot"` 是归属标记——删除时也带着它，因此删不到别人手写的规则。
fn rich_rule(op: FwOperation, port: u16, proto: &str, from: Option<&str>) -> String {
    let family = source_family(from);
    let mut s = format!("rule family=\"{family}\" ");
    if let Some(cidr) = from {
        s.push_str(&format!("source address=\"{cidr}\" "));
    }
    let act = if matches!(op, FwOperation::Deny | FwOperation::DeleteDeny) {
        "drop"
    } else {
        "accept"
    };
    s.push_str(&format!(
        "port port=\"{port}\" protocol=\"{proto}\" {act} comment \"zaobot\""
    ));
    s
}

/// 一条写命令。分开 `program` 与 `argv` 是为了既能真跑，又能逐字进 plan。
struct FwCommand {
    program: &'static str,
    argv: Vec<String>,
}

impl FwCommand {
    fn line(&self) -> String {
        let args = self.argv.join(" ");
        match self.program {
            "firewall-cmd" => {
                // rich rule 里的双引号在命令行预览里用单引号包起来，和人手敲的一致
                if let Some((head, rule)) = args.split_once("--add-rich-rule=") {
                    return format!("firewall-cmd {head}--add-rich-rule='{rule}'");
                }
                if let Some((head, rule)) = args.split_once("--remove-rich-rule=") {
                    return format!("firewall-cmd {head}--remove-rich-rule='{rule}'");
                }
                format!("firewall-cmd {args}")
            }
            _ => format!("{} {}", self.program, args),
        }
    }
}

fn rule_commands(
    manager: FwManager,
    op: FwOperation,
    port: u16,
    proto: &str,
    from: Option<&str>,
) -> Vec<FwCommand> {
    match manager {
        FwManager::Ufw => vec![FwCommand {
            program: "ufw",
            argv: ufw_argv(op, port, proto, from),
        }],
        FwManager::Firewalld => {
            let rule = rich_rule(op, port, proto, from);
            let flag = if matches!(op, FwOperation::Delete | FwOperation::DeleteDeny) {
                format!("--remove-rich-rule={rule}")
            } else {
                format!("--add-rich-rule={rule}")
            };
            vec![
                FwCommand {
                    program: "firewall-cmd",
                    argv: vec!["--permanent".into(), flag],
                },
                // rich rule 改的是永久配置；不 reload 运行态不会变，
                // 下一次开机才会生效——那等于「操作成功了但没发生」。
                FwCommand {
                    program: "firewall-cmd",
                    argv: vec!["--reload".into()],
                },
            ]
        }
    }
}

async fn exec_command(
    runner: &Arc<dyn CommandRunner>,
    cmd: &FwCommand,
    timeout_secs: u64,
) -> Result<CmdOutput, String> {
    let out = run(runner, cmd.program, &cmd.argv, timeout_secs).await?;
    if !out.success() {
        return Err(format!("{} 失败：{}", cmd.program, first_line(&out.stderr)));
    }
    Ok(out)
}

/// ADR-037：命中触发集时的等待秒数。缺省 300，范围 60-3600。
fn revert_secs(a: &Args<'_>) -> Result<u64, String> {
    let secs = a.int("revert_after_secs", DEFAULT_REVERT_SECS as i64)?;
    if !(MIN_REVERT_SECS as i64..=MAX_REVERT_SECS as i64).contains(&secs) {
        return Err(format!(
            "参数 `revert_after_secs` 应在 {MIN_REVERT_SECS}-{MAX_REVERT_SECS} 秒，收到 {secs}"
        ));
    }
    Ok(secs as u64)
}

/// 回滚记录必须落在明确的绝对目录里；相对路径交给动作层当场拒绝。
fn revert_data_dir<'a>(a: &'a Args<'_>) -> Result<&'a str, String> {
    let dir = a.req("data_dir")?;
    if !dir.starts_with('/') || dir.contains('\0') {
        return Err("参数 `data_dir` 必须是绝对路径，且不能包含 NUL".into());
    }
    Ok(dir)
}

/// 构造待回滚记录；`inverse_of` 失败视为内部错误。
fn build_pending(
    manager: FwManager,
    trigger: &str,
    forward: RevertOp,
    secs: u64,
    username: &str,
) -> Result<PendingRevert, String> {
    let inverse = firewall_pending::inverse_of(&forward)
        .ok_or_else(|| format!("内部错误：{trigger} 没有可用的逆向操作"))?;
    let now = crate::time::now_secs();
    let id = firewall_pending::new_id();
    let unit = firewall_pending::unit_name(&id)?;
    Ok(PendingRevert {
        version: RECORD_VERSION,
        id,
        unit,
        manager: manager.name().to_string(),
        trigger: trigger.to_string(),
        forward,
        inverse,
        created_at: now,
        deadline_at: now + secs as i64,
        attempts: 0,
        username: username.to_string(),
    })
}

/// 预演里的展示串；`<记录 ID>` 是占位，不产生真实记录。
fn revert_display_line(secs: u64, data_dir: &str) -> String {
    format!(
        "systemd-run --on-active={secs}s --timer-property=AccuracySec=1s \
         --unit=zaobot-fw-revert-<记录 ID> --collect -- <zaobot 可执行文件> \
         --data-dir {data_dir} firewall-revert <记录 ID>"
    )
}

/// 变更失败后的清理：停定时器 + 删记录。错误只追加，不覆盖原始错误。
async fn cleanup_pending(
    runner: &Arc<dyn CommandRunner>,
    data_dir: &std::path::Path,
    rec: &PendingRevert,
    err: &mut String,
) {
    if let Err(e) = firewall_pending::disarm(runner, &rec.unit).await {
        err.push_str(&format!("；停自动回滚定时器失败：{e}"));
    }
    if let Err(e) = firewall_pending::delete_record(data_dir, &rec.id) {
        err.push_str(&format!("；删除待回滚记录失败：{e}"));
    }
}

async fn firewall_rule(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let manager = FwManager::parse(a.req("manager")?)?;
    let op = FwOperation::parse(a.req("operation")?)?;
    let port = parse_port(a.req("port")?)?;
    let proto = parse_protocol(a.opt("protocol").unwrap_or("tcp"))?;
    let from = match a.opt("from") {
        Some(s) => Some(validate_source(s)?),
        None => None,
    };
    if op == FwOperation::Deny && from.is_some() {
        return Err(
            "deny 不接受 from：拒绝规则没有来源，要按来源限制请用 allow + 更小的 CIDR".into(),
        );
    }
    // 面板端口由调用方传入（剧本参数）。它是「不能删」的硬保护输入，
    // 不传就只保护 SSH——这是唯一一处防火墙动作依赖额外参数的地方。
    let zaobot_port = match a.opt("zaobot_port") {
        Some(s) => Some(parse_port(s)?),
        None => None,
    };

    let snap = probe_firewall(runner).await;
    let current = snap.manager()?;
    if current != manager {
        return Err(format!(
            "manager={} 与探测到的当前管理器 {} 不一致；面板只管理正在使用的那个",
            manager.name(),
            current.name()
        ));
    }

    // 删除保护：SSH 与面板端口是两条生命线，删掉放行规则等于把自己锁在外面。
    // 动作层硬拒绝，剧本参数怎么拼都绕不过去。
    if op == FwOperation::Delete && proto == "tcp" {
        let ssh = ssh_ports(runner, std::path::Path::new(SSH_CONFIG)).await;
        if ssh.contains(&port) {
            return Err(format!(
                "不能删除 SSH 端口 {port} 的放行规则，删除后你将失去远程访问"
            ));
        }
        if zaobot_port == Some(port) {
            return Err(format!(
                "不能删除面板端口 {port} 的放行规则，删除后你将失去面板访问"
            ));
        }
    }

    let commands = rule_commands(manager, op, port, proto.as_str(), from.as_deref());
    let mut plan: Vec<String> = commands.iter().map(FwCommand::line).collect();

    // ADR-037：只有 deny 需要读 SSH 端口并判断触发集。allow / delete / udp
    // 不进这条路径，行为与以前逐字相同（不多字段、不读 data_dir、不挂定时器）。
    let mut preview_secs: Option<u64> = None;
    let mut already_denied = false;
    let mut revert: Option<(PendingRevert, std::path::PathBuf)> = None;
    if op == FwOperation::Deny {
        let ssh = ssh_ports(runner, std::path::Path::new(SSH_CONFIG)).await;
        let op_model = RevertOp::FirewallRule {
            operation: op.name().to_string(),
            port,
            protocol: proto.clone(),
            from: from.clone(),
        };
        if firewall_pending::needs_revert(
            "firewall_deny",
            &op_model,
            &ssh,
            zaobot_port.unwrap_or(0),
        ) {
            // 变更前这条 blanket deny 已存在：本次没有新增限制，不挂回滚。
            // 否则 firewalld 去重后，回滚会删掉唯一那条 deny、把端口打开。
            already_denied = snapshot_has_blanket_deny(&snap, manager, port, proto.as_str());
            if !already_denied {
                let secs = revert_secs(a)?;
                preview_secs = Some(secs);
                if !dry {
                    let data_dir = revert_data_dir(a)?;
                    let record = build_pending(
                        manager,
                        "firewall_deny",
                        op_model,
                        secs,
                        a.opt("username").unwrap_or(""),
                    )?;
                    let bin = std::env::current_exe()
                        .map_err(|e| format!("无法确定 zaobot 可执行文件路径：{e}"))?;
                    // 先挂回滚，再改规则：arm 失败时规则一条都不执行。
                    // 记录是刚写的，正向规则未执行、定时器也不存在——删掉孤儿记录，
                    // 不让它出现在待回滚列表里。原始 arm 错误优先。
                    if let Err(e) = firewall_pending::arm(
                        runner,
                        std::path::Path::new(data_dir),
                        &record,
                        &bin,
                        secs,
                    )
                    .await
                    {
                        let _ = firewall_pending::delete_record(
                            std::path::Path::new(data_dir),
                            &record.id,
                        );
                        return Err(e);
                    }
                    revert = Some((record, std::path::PathBuf::from(data_dir)));
                }
            }
        }
    }

    if dry {
        let mut text = format!(
            "将{} {} {port}/{proto}{}",
            match op {
                FwOperation::Allow => "放行",
                FwOperation::Deny => "拒绝",
                FwOperation::Delete => "删除放行",
                FwOperation::DeleteDeny => "删除拒绝",
            },
            manager.name(),
            from.as_deref()
                .map(|f| format!("（来源 {f}）"))
                .unwrap_or_default()
        );
        if let Some(secs) = preview_secs {
            text.push_str(&format!(
                "；本次变更会挂 {secs} 秒自动回滚，未确认将自动撤销"
            ));
            plan.push(revert_display_line(
                secs,
                a.opt("data_dir").unwrap_or("<data_dir>"),
            ));
        } else if already_denied {
            text.push_str("；该拒绝规则已存在，本次不挂自动回滚");
        }
        return Ok(StepOutput {
            text,
            fields: BTreeMap::from([
                ("manager".to_string(), manager.name().to_string()),
                ("port".to_string(), port.to_string()),
                ("protocol".to_string(), proto.clone()),
                ("from".to_string(), from.clone().unwrap_or_default()),
                ("command".to_string(), plan.join(" && ")),
            ]),
            plan,
        });
    }

    if let Some((record, data_dir)) = &revert {
        let mut failure: Option<(String, bool)> = None;
        for (i, cmd) in commands.iter().enumerate() {
            if let Err(e) = exec_command(runner, cmd, 60).await {
                // firewalld 的 deny 是「写永久配置 + reload」两条命令：
                // 第一条成功、第二条失败时 drop 规则已经落盘，删记录会把唯一
                // 的回滚依据一起删掉。此时先尽力撤回已生效的部分。
                failure = Some((e, i > 0));
                break;
            }
        }
        if let Some((mut err, partial_applied)) = failure {
            if partial_applied {
                let inverse_commands =
                    rule_commands(manager, FwOperation::DeleteDeny, port, proto.as_str(), None);
                let mut cleanup_errors: Vec<String> = Vec::new();
                for cmd in &inverse_commands {
                    if let Err(e) = exec_command(runner, cmd, 60).await {
                        cleanup_errors.push(e);
                    }
                }
                if cleanup_errors.is_empty() {
                    err.push_str("；已尝试撤回部分生效的规则");
                } else {
                    err.push_str(&format!(
                        "；撤回部分生效的规则失败：{}",
                        cleanup_errors.join("；")
                    ));
                }
            }
            cleanup_pending(runner, data_dir, record, &mut err).await;
            return Err(err);
        }
        let text = format!(
            "已{} {} {port}/{proto}{}；{secs} 秒内未确认将自动回滚",
            match op {
                FwOperation::Allow => "放行",
                FwOperation::Deny => "拒绝",
                FwOperation::Delete => "删除放行",
                FwOperation::DeleteDeny => "删除拒绝",
            },
            manager.name(),
            from.as_deref()
                .map(|f| format!("（来源 {f}）"))
                .unwrap_or_default(),
            secs = preview_secs.unwrap_or_default(),
        );
        let mut fields = BTreeMap::from([
            ("manager".to_string(), manager.name().to_string()),
            ("port".to_string(), port.to_string()),
            ("protocol".to_string(), proto),
            ("from".to_string(), from.unwrap_or_default()),
        ]);
        fields.insert("revert_id".to_string(), record.id.clone());
        fields.insert("revert_unit".to_string(), record.unit.clone());
        fields.insert(
            "revert_deadline_at".to_string(),
            record.deadline_at.to_string(),
        );
        return Ok(StepOutput {
            text,
            fields,
            plan: vec![],
        });
    }

    for cmd in &commands {
        exec_command(runner, cmd, 60).await?;
    }

    let mut text = format!(
        "已{} {} {port}/{proto}{}",
        match op {
            FwOperation::Allow => "放行",
            FwOperation::Deny => "拒绝",
            FwOperation::Delete => "删除放行",
            FwOperation::DeleteDeny => "删除拒绝",
        },
        manager.name(),
        from.as_deref()
            .map(|f| format!("（来源 {f}）"))
            .unwrap_or_default()
    );
    if already_denied {
        text.push_str("；该拒绝规则已存在，未挂自动回滚");
    }
    Ok(StepOutput {
        text,
        fields: BTreeMap::from([
            ("manager".to_string(), manager.name().to_string()),
            ("port".to_string(), port.to_string()),
            ("protocol".to_string(), proto),
            ("from".to_string(), from.unwrap_or_default()),
        ]),
        plan: vec![],
    })
}

/// 自检用 TCP connect。同步 500ms；这里不引额外 crate。
fn tcp_reachable(port: u16) -> bool {
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, SELF_CHECK_TIMEOUT).is_ok()
}

type Connector<'a> = dyn Fn(u16) -> bool + Sync + 'a;

struct ToggleCtx<'a> {
    runner: &'a Arc<dyn CommandRunner>,
    ssh_config: &'a std::path::Path,
    connect: &'a Connector<'a>,
}

/// 读 sshd 生效端口。顺序：`sshd -T` → 主配置的 `Port` 行 → 22。
///
/// `sshd -T` 在非 root 下常常失败（要读 host key），失败不是错误，只是回退。
async fn ssh_ports(runner: &Arc<dyn CommandRunner>, config: &std::path::Path) -> Vec<u16> {
    if let Ok(out) = run(runner, "sshd", &["-T".into()], 15).await
        && out.success()
    {
        let ports = parse_sshd_t(&out.stdout);
        if !ports.is_empty() {
            return ports;
        }
    }
    if let Ok(text) = tokio::fs::read_to_string(config).await {
        let ports = parse_ssh_config_ports(&text);
        if !ports.is_empty() {
            return ports;
        }
    }
    vec![22]
}

/// `sshd -T` 输出里 `port 2222` 可能出现多次（多端口监听）。
fn parse_sshd_t(text: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        if parts.next().is_some_and(|k| k.eq_ignore_ascii_case("port"))
            && let Some(p) = parts.next().and_then(|v| v.parse::<u16>().ok())
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

fn parse_ssh_config_ports(text: &str) -> Vec<u16> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let mut parts = line.split_whitespace();
        if parts.next().is_some_and(|k| k.eq_ignore_ascii_case("port"))
            && let Some(p) = parts.next().and_then(|v| v.parse::<u16>().ok())
            && !out.contains(&p)
        {
            out.push(p);
        }
    }
    out
}

fn parse_enable(raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => Err(format!("enable 需要布尔值，收到 `{other}`")),
    }
}

async fn firewall_toggle_with(
    a: &Args<'_>,
    ctx: &ToggleCtx<'_>,
    dry: bool,
) -> Result<StepOutput, String> {
    let manager = FwManager::parse(a.req("manager")?)?;
    let enable = parse_enable(a.req("enable")?)?;
    let zaobot_port = match a.opt("zaobot_port") {
        Some(p) => Some(parse_port(p)?),
        None => None,
    };
    if enable && zaobot_port.is_none() {
        return Err(
            "启用防火墙必须提供 zaobot_port：启用前要为面板端口补放行规则，否则你会失去面板访问"
                .into(),
        );
    }

    let snap = probe_firewall(ctx.runner).await;
    let current = snap.manager()?;
    if current != manager {
        return Err(format!(
            "manager={} 与探测到的当前管理器 {} 不一致；面板只管理正在使用的那个",
            manager.name(),
            current.name()
        ));
    }

    if !enable {
        let cmd = match manager {
            FwManager::Ufw => FwCommand {
                program: "ufw",
                argv: vec!["disable".into()],
            },
            FwManager::Firewalld => FwCommand {
                program: "systemctl",
                argv: vec!["disable".into(), "--now".into(), "firewalld".into()],
            },
        };
        let line = cmd.line();
        if dry {
            return Ok(StepOutput {
                text: format!("将停用 {}", manager.name()),
                fields: BTreeMap::from([
                    ("manager".to_string(), manager.name().to_string()),
                    ("enabled".to_string(), "false".to_string()),
                ]),
                plan: vec![line],
            });
        }
        exec_command(ctx.runner, &cmd, 60).await?;
        return Ok(StepOutput {
            text: format!("{} 已停用", manager.name()),
            fields: BTreeMap::from([
                ("manager".to_string(), manager.name().to_string()),
                ("enabled".to_string(), "false".to_string()),
            ]),
            plan: vec![],
        });
    }

    // 1. SSH 生效端口。
    let ssh = ssh_ports(ctx.runner, ctx.ssh_config).await;
    let zaobot = zaobot_port.expect("上面已经检查过 enable 必须有 zaobot_port");

    // 2. 缺哪些放行规则。已有规则不重复加——重复的规则会让规则表越来越长，
    //    而删除时「参数完全一致」只能删掉其中一条。
    let mut ports: Vec<u16> = ssh.clone();
    if !ports.contains(&zaobot) {
        ports.push(zaobot);
    }
    let missing: Vec<u16> = ports
        .into_iter()
        .filter(|p| !snap.has_allow(manager, *p, "tcp"))
        .collect();

    // 3. 命令序列：补规则 → 启用 → 自检。
    let mut steps: Vec<FwCommand> = Vec::new();
    for p in &missing {
        steps.push(match manager {
            FwManager::Ufw => FwCommand {
                program: "ufw",
                argv: ufw_argv(FwOperation::Allow, *p, "tcp", None),
            },
            FwManager::Firewalld => FwCommand {
                program: "firewall-cmd",
                argv: vec![
                    "--permanent".into(),
                    format!(
                        "--add-rich-rule={}",
                        rich_rule(FwOperation::Allow, *p, "tcp", None)
                    ),
                ],
            },
        });
    }
    match manager {
        FwManager::Ufw => steps.push(FwCommand {
            program: "ufw",
            argv: vec!["--force".into(), "enable".into()],
        }),
        FwManager::Firewalld => {
            steps.push(FwCommand {
                program: "systemctl",
                argv: vec!["enable".into(), "--now".into(), "firewalld".into()],
            });
            // 规则是 permanent 加的；单元启动后 reload 一次，保证运行态与
            // 永久配置一致（也覆盖「服务本来就在跑、只是加了规则」的情况）。
            steps.push(FwCommand {
                program: "firewall-cmd",
                argv: vec!["--reload".into()],
            });
        }
    }

    let mut plan: Vec<String> = steps.iter().map(FwCommand::line).collect();
    plan.push(format!(
        "自检：TCP connect 127.0.0.1:{} 与 127.0.0.1:{zaobot}（{}ms 超时）",
        ssh.iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(" / "),
        SELF_CHECK_TIMEOUT.as_millis()
    ));

    // ADR-037：只有「原本未启用」的启用动作才挂自动回滚。已经启用的防火墙
    // 只补 allow 规则，不可能锁人；若仍挂定时器，到点会停用一个本来开着的
    // 防火墙——与安全网的意图相反。
    // inverse 只做 disable，**不删除启用时补的 missing 放行规则**：停用后
    // 这些规则无害，而回滚时删规则会放大「误删别人规则」的风险。
    let already_active = snap.active();
    let mut revert_wait = 0u64;
    let mut revert: Option<(PendingRevert, std::path::PathBuf)> = None;
    if !already_active {
        revert_wait = revert_secs(a)?;
        if !dry {
            let data_dir = revert_data_dir(a)?;
            let record = build_pending(
                manager,
                "firewall_enable",
                RevertOp::FirewallToggle { enable: true },
                revert_wait,
                a.opt("username").unwrap_or(""),
            )?;
            let bin = std::env::current_exe()
                .map_err(|e| format!("无法确定 zaobot 可执行文件路径：{e}"))?;
            // 记录是刚写的，正向规则未执行、定时器也不存在——arm 失败时删掉
            // 孤儿记录，原始 arm 错误优先。
            if let Err(e) = firewall_pending::arm(
                ctx.runner,
                std::path::Path::new(data_dir),
                &record,
                &bin,
                revert_wait,
            )
            .await
            {
                let _ = firewall_pending::delete_record(std::path::Path::new(data_dir), &record.id);
                return Err(e);
            }
            revert = Some((record, std::path::PathBuf::from(data_dir)));
        }
    }

    if dry {
        let mut text = format!(
            "将启用 {}：补 {} 条放行规则，再启用，再自检 SSH {} 与面板 {zaobot}",
            manager.name(),
            missing.len(),
            ssh.iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(",")
        );
        if already_active {
            text.push_str("；防火墙此前已启用，本次不挂自动回滚");
        } else {
            plan.push(revert_display_line(
                revert_wait,
                a.opt("data_dir").unwrap_or("<data_dir>"),
            ));
            text.push_str(&format!(
                "；本次变更会挂 {revert_wait} 秒自动回滚，未确认将自动停用"
            ));
        }
        return Ok(StepOutput {
            text,
            fields: BTreeMap::from([
                ("manager".to_string(), manager.name().to_string()),
                ("enabled".to_string(), "true".to_string()),
                (
                    "ssh_port".to_string(),
                    ssh.first().copied().unwrap_or(22).to_string(),
                ),
                ("zaobot_port".to_string(), zaobot.to_string()),
                (
                    "added".to_string(),
                    missing
                        .iter()
                        .map(|p| p.to_string())
                        .collect::<Vec<_>>()
                        .join(","),
                ),
            ]),
            plan,
        });
    }

    // 4. 执行：补规则与启用。任一步失败都直接报错，不继续自检——防火墙没开起来
    //    时自检必然失败，再把失败归咎于「端口不可达」会误导排查方向。
    for cmd in &steps {
        if let Err(e) = exec_command(ctx.runner, cmd, 60).await {
            let mut err = e;
            if let Some((record, data_dir)) = &revert {
                cleanup_pending(ctx.runner, data_dir, record, &mut err).await;
            }
            return Err(err);
        }
    }

    // 5. 自检。到 127.0.0.1 各连一次；任一失败立刻停用。
    let mut failed: Option<(u16, bool)> = None;
    for p in &ports_failed_list(&ssh, zaobot) {
        if !(ctx.connect)(*p) {
            failed = Some((*p, ssh.contains(p)));
            break;
        }
    }
    if let Some((port, is_ssh)) = failed {
        // 本次启用已经失败，自动回滚不再有意义：先停定时器、删记录，
        // 再运行既有的自动停用逻辑。
        let mut cleanup_note = String::new();
        if let Some((record, data_dir)) = &revert {
            cleanup_pending(ctx.runner, data_dir, record, &mut cleanup_note).await;
        }
        let disable = match manager {
            FwManager::Ufw => FwCommand {
                program: "ufw",
                argv: vec!["disable".into()],
            },
            FwManager::Firewalld => FwCommand {
                program: "systemctl",
                argv: vec!["disable".into(), "--now".into(), "firewalld".into()],
            },
        };
        let disabled = exec_command(ctx.runner, &disable, 60).await;
        let tail = match disabled {
            Ok(_) => format!("{} 已停用", manager.name()),
            Err(e) => format!("自动停用也失败了（{e}），请立刻登录机器检查"),
        };
        return Err(format!(
            "启用 {} 后自检失败：127.0.0.1:{port}（{}）无法连接。\
             已自动停用以避免失去访问；{tail}。{cleanup_note}\
             自动执行的命令：{}",
            manager.name(),
            if is_ssh { "SSH 端口" } else { "面板端口" },
            disable.line()
        ));
    }

    let mut fields = BTreeMap::from([
        ("manager".to_string(), manager.name().to_string()),
        ("enabled".to_string(), "true".to_string()),
        (
            "ssh_port".to_string(),
            ssh.first().copied().unwrap_or(22).to_string(),
        ),
        ("zaobot_port".to_string(), zaobot.to_string()),
        (
            "added".to_string(),
            missing
                .iter()
                .map(|p| p.to_string())
                .collect::<Vec<_>>()
                .join(","),
        ),
    ]);
    if let Some((record, _)) = &revert {
        fields.insert("revert_id".to_string(), record.id.clone());
        fields.insert("revert_unit".to_string(), record.unit.clone());
        fields.insert(
            "revert_deadline_at".to_string(),
            record.deadline_at.to_string(),
        );
    }
    let mut text = format!(
        "{} 已启用；SSH {} 与面板 {zaobot} 的自检均通过",
        manager.name(),
        ssh.iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    if already_active {
        text.push_str("；防火墙此前已启用，未挂自动回滚");
    } else {
        text.push_str(&format!("；{revert_wait} 秒内未确认将自动停用"));
    }
    Ok(StepOutput {
        text,
        fields,
        plan: vec![],
    })
}

/// 当前快照里是否还有与记录匹配的 deny 规则。
fn snapshot_has_deny(snap: &FirewallSnapshot, manager: FwManager, port: u16, proto: &str) -> bool {
    let target = format!("{port}/{proto}");
    let mut rules: Vec<&FwRule> = Vec::new();
    match manager {
        FwManager::Ufw => {
            if let Some(u) = &snap.ufw {
                rules.extend(u.rules.iter());
            }
        }
        FwManager::Firewalld => {
            if let Some(f) = &snap.firewalld {
                rules.extend(f.rules.iter());
                rules.extend(f.permanent_rules.iter());
            }
        }
    }
    rules
        .iter()
        .any(|r| r.to == target && matches!(r.action.as_str(), "deny" | "drop" | "reject"))
}

/// 当前快照里是否已有「不限制来源」的 deny 规则（ADR-037 R1-6）。
///
/// 与 `FirewallSnapshot::has_allow` 一样只看 `from == "Anywhere"`：来源受限的
/// deny 不是同一条规则。若变更前这条 blanket deny 已存在，本次变更没有增加
/// 任何限制；再挂回滚只会把原本就关着的端口重新打开（firewalld 会去重，
/// `--remove-rich-rule` 删掉的就是唯一那条）。
fn snapshot_has_blanket_deny(
    snap: &FirewallSnapshot,
    manager: FwManager,
    port: u16,
    proto: &str,
) -> bool {
    let target = format!("{port}/{proto}");
    let bare = port.to_string();
    let mut rules: Vec<&FwRule> = Vec::new();
    match manager {
        FwManager::Ufw => {
            if let Some(u) = &snap.ufw {
                rules.extend(u.rules.iter());
            }
        }
        FwManager::Firewalld => {
            if let Some(f) = &snap.firewalld {
                rules.extend(f.rules.iter());
                rules.extend(f.permanent_rules.iter());
            }
        }
    }
    rules.iter().any(|r| {
        matches!(r.action.as_str(), "deny" | "drop" | "reject")
            && r.from == "Anywhere"
            && (r.to == target
                || r.to == bare
                || (manager == FwManager::Firewalld && port == 22 && r.to == "ssh"))
    })
}

/// 确认保留：停定时器、删记录。需要当前密码（`ACTION_REAUTH`）。
async fn firewall_revert_confirm(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let id = a.req("id")?.trim().to_string();
    let data_dir = revert_data_dir(a)?;
    let dir = std::path::Path::new(data_dir);
    let path = firewall_pending::record_path(dir, &id)?;
    let rec = firewall_pending::read_record(&path).ok();
    let unit = firewall_pending::unit_name(&id)?;
    let trigger = rec.map(|r| r.trigger).unwrap_or_default();

    if dry {
        return Ok(StepOutput {
            text: format!("将取消自动回滚并删除待回滚记录 {id}"),
            fields: BTreeMap::from([
                ("id".to_string(), id),
                ("trigger".to_string(), trigger),
                ("applied".to_string(), "true".to_string()),
                ("skipped".to_string(), String::new()),
                ("unit".to_string(), unit.clone()),
            ]),
            plan: vec![
                format!("systemctl stop {unit}.timer"),
                format!("rm {}", path.display()),
            ],
        });
    }

    firewall_pending::disarm(runner, &unit).await?;
    firewall_pending::delete_record(dir, &id)?;

    Ok(StepOutput {
        text: format!("已保留本次防火墙变更，自动回滚已取消（{id}）"),
        fields: BTreeMap::from([
            ("id".to_string(), id),
            ("trigger".to_string(), trigger),
            ("applied".to_string(), "true".to_string()),
            ("skipped".to_string(), String::new()),
            ("unit".to_string(), unit),
        ]),
        plan: vec![],
    })
}

/// 立即回滚：核对正向规则仍在 → 应用逆向 → 删记录。需要当前密码。
///
/// **回滚不能放大暴露面**：正向规则已不在（管理员已手工撤掉）时只清理记录，
/// 不执行逆向操作——对一条已经不存在的 deny 规则做删除没有意义，而任何
/// 「重新放行」式的回滚都会把本该关着的端口重新打开。
async fn firewall_revert_now(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let id = a.req("id")?.trim().to_string();
    let data_dir = revert_data_dir(a)?;
    let dir = std::path::Path::new(data_dir);
    let path = firewall_pending::record_path(dir, &id)?;
    let rec = firewall_pending::read_record(&path)
        .map_err(|e| format!("待回滚记录不存在或无法读取：{e}"))?;
    let unit = firewall_pending::unit_name(&rec.id)?;
    let manager = FwManager::parse(&rec.manager)?;
    let inverse = firewall_pending::inverse_of(&rec.forward)
        .ok_or_else(|| format!("待回滚记录 {} 的变更不支持回滚", rec.id))?;

    if !dry {
        firewall_pending::disarm(runner, &unit).await?;
    }
    let snap = probe_firewall(runner).await;

    // 探测失败不能当成「正向规则已不在」——那会静默放弃安全网。
    // 记录保留在盘上，由维护循环重试。
    let probed = match manager {
        FwManager::Ufw => snap.ufw.is_some(),
        FwManager::Firewalld => snap.firewalld.is_some(),
    };
    if !probed {
        return Err(format!(
            "无法探测防火墙状态，保留待回滚记录（{}）；请检查 {} 是否可用后重试",
            rec.id,
            manager.name()
        ));
    }

    let forward_applied = match &rec.forward {
        RevertOp::FirewallRule {
            operation,
            port,
            protocol,
            ..
        } if operation.eq_ignore_ascii_case("deny") => {
            snapshot_has_deny(&snap, manager, *port, protocol)
        }
        RevertOp::FirewallToggle { enable: true } => snap.active(),
        _ => false,
    };

    if !forward_applied {
        let fields = BTreeMap::from([
            ("id".to_string(), rec.id.clone()),
            ("trigger".to_string(), rec.trigger.clone()),
            ("applied".to_string(), "false".to_string()),
            ("skipped".to_string(), "forward_not_applied".to_string()),
            ("unit".to_string(), unit.clone()),
        ]);
        let text = if dry {
            format!(
                "正向规则已不在，将只清理待回滚记录 {}（不执行逆向操作）",
                rec.id
            )
        } else {
            firewall_pending::delete_record(dir, &rec.id)?;
            format!("正向规则已不在：跳过逆向操作，只清理待回滚记录 {}", rec.id)
        };
        let plan = if dry {
            vec![
                format!("systemctl stop {unit}.timer"),
                format!("rm {}", path.display()),
            ]
        } else {
            vec![]
        };
        return Ok(StepOutput { text, fields, plan });
    }

    let fields = BTreeMap::from([
        ("id".to_string(), rec.id.clone()),
        ("trigger".to_string(), rec.trigger.clone()),
        ("applied".to_string(), "true".to_string()),
        ("skipped".to_string(), String::new()),
        ("unit".to_string(), unit),
    ]);

    match &inverse {
        RevertOp::FirewallRule {
            operation,
            port,
            protocol,
            from,
        } => {
            // `delete_deny` 是私有回滚操作，`parse` 有意不接受它；
            // 公开的 `firewall_rule` 参数面保持 allow/deny/delete 不变。
            let op = if operation.eq_ignore_ascii_case("delete_deny") {
                FwOperation::DeleteDeny
            } else {
                FwOperation::parse(operation)?
            };
            let commands = rule_commands(manager, op, *port, protocol, from.as_deref());
            if dry {
                return Ok(StepOutput {
                    text: format!("将回滚防火墙变更 {}", rec.id),
                    fields,
                    plan: commands.iter().map(FwCommand::line).collect(),
                });
            }
            for cmd in &commands {
                exec_command(runner, cmd, 60).await?;
            }
        }
        RevertOp::FirewallToggle { enable: false } => {
            let cmd = match manager {
                FwManager::Ufw => FwCommand {
                    program: "ufw",
                    argv: vec!["disable".into()],
                },
                FwManager::Firewalld => FwCommand {
                    program: "systemctl",
                    argv: vec!["disable".into(), "--now".into(), "firewalld".into()],
                },
            };
            if dry {
                return Ok(StepOutput {
                    text: format!("将回滚防火墙变更 {}：停用 {}", rec.id, manager.name()),
                    fields,
                    plan: vec![cmd.line()],
                });
            }
            let m = BTreeMap::from([
                ("manager".to_string(), rec.manager.clone()),
                ("enable".to_string(), "false".to_string()),
            ]);
            let ctx = ToggleCtx {
                runner,
                ssh_config: std::path::Path::new(SSH_CONFIG),
                connect: &tcp_reachable,
            };
            firewall_toggle_with(&Args::new(&m), &ctx, false).await?;
        }
        _ => return Err("待回滚记录里的逆向操作不受支持".into()),
    }

    firewall_pending::delete_record(dir, &rec.id)?;
    Ok(StepOutput {
        text: format!("已回滚防火墙变更 {}", rec.id),
        fields,
        plan: vec![],
    })
}

/// 自检要连的端口：SSH 全部 + 面板；同一个端口只连一次。
fn ports_failed_list(ssh: &[u16], zaobot: u16) -> Vec<u16> {
    let mut out = ssh.to_vec();
    if !out.contains(&zaobot) {
        out.push(zaobot);
    }
    out
}

// ---------------- SSH ----------------
//
// 读（`ssh_status`）任何时候都真跑；写（harden / port / key）在预演里只渲染
// 将写入的行与命令。真正写盘、校验、reload、回滚全部由 `crate::sshconf` 负责，
// 动作层只做参数解析与输出翻译——路径永远由生产根 `/` 拼出来。

async fn ssh_status(root: &SshConfigRoot) -> Result<StepOutput, String> {
    let s = root.status().await?;
    let json = serde_json::to_string(&s).unwrap_or_else(|_| "{}".into());
    Ok(StepOutput {
        text: format!(
            "SSH 服务 {}，端口 {}；密码登录 {}，root 登录 {}（来源 {}）",
            s.service, s.port, s.password_authentication, s.permit_root_login, s.source
        ),
        fields: BTreeMap::from([
            ("json".to_string(), json),
            ("service".to_string(), s.service.clone()),
            ("port".to_string(), s.port.to_string()),
            ("permit_root_login".to_string(), s.permit_root_login.clone()),
            (
                "password_authentication".to_string(),
                s.password_authentication.clone(),
            ),
            (
                "pubkey_authentication".to_string(),
                s.pubkey_authentication.clone(),
            ),
            ("config_file".to_string(), s.config_file.clone()),
            ("dropin_used".to_string(), s.dropin_used.to_string()),
            ("keys".to_string(), s.keys.len().to_string()),
            ("source".to_string(), s.source.clone()),
        ]),
        plan: vec![],
    })
}

/// 只接受 `pts/<1-5 位数字>` 或 `tty<1-3 位数字>`。
///
/// 终端的名字会原样进入 `pkill -t <tty>` 的参数位；虽然引擎不经过 shell，
/// 仍然用白名单把 `/dev/pts/0`、`tty;rm`、路径穿越之类全部挡在动作层。
fn valid_session_tty(tty: &str) -> bool {
    fn digits(s: &str, min: usize, max: usize) -> bool {
        (min..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
    }
    if let Some(rest) = tty.strip_prefix("pts/") {
        digits(rest, 1, 5)
    } else if let Some(rest) = tty.strip_prefix("tty") {
        digits(rest, 1, 3)
    } else {
        false
    }
}

/// 固定 argv 读取登录会话：优先 `who -u --ips`，失败回退 `who -u`。
/// 两次都不成功就失败——没有权威的会话列表时不能动任何会话。
async fn who_sessions(runner: &Arc<dyn CommandRunner>) -> Result<String, String> {
    let probe = |args: &[&str]| {
        CmdSpec::new("who")
            .args(args.iter().copied())
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .timeout(Duration::from_secs(5))
    };
    if let Ok(out) = runner.exec(probe(&["-u", "--ips"])).await {
        if out.success() {
            return Ok(out.stdout);
        }
    }
    if let Ok(out) = runner.exec(probe(&["-u"])).await {
        if out.success() {
            return Ok(out.stdout);
        }
    }
    Err("无法读取登录会话（who 不可用），未终止".into())
}

/// `who` 的第二列是终端名。返回该行的用户名与整行，供输出与审计。
/// 同一 tty 有多行时取第一行。
fn who_session_entry(stdout: &str, tty: &str) -> Option<(String, String)> {
    stdout.lines().find_map(|line| {
        let mut cols = line.split_whitespace();
        let user = cols.next()?;
        let line_tty = cols.next()?;
        (line_tty == tty).then(|| (user.to_string(), line.trim().to_string()))
    })
}

/// 只读查询 `loginctl list-sessions --no-legend`，按字段匹配 tty 后取
/// 第一列作为 session id（纯数字，1-10 位）。`Ok(None)` = loginctl 可用但
/// 没有可用的匹配；`Err` = loginctl 不存在或执行失败。
async fn loginctl_session_id(
    runner: &Arc<dyn CommandRunner>,
    tty: &str,
) -> Result<Option<String>, String> {
    let spec = CmdSpec::new("loginctl")
        .args(["list-sessions", "--no-legend"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .timeout(Duration::from_secs(5));
    let out = runner
        .exec(spec)
        .await
        .map_err(|e| format!("loginctl list-sessions 无法执行：{e}"))?;
    if !out.success() {
        return Err(format!("loginctl list-sessions 退出码 {}", out.code));
    }
    for line in out.stdout.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if !cols.iter().skip(1).any(|c| *c == tty) {
            continue;
        }
        let id = cols.first().copied().unwrap_or("");
        if (1..=10).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) {
            return Ok(Some(id.to_string()));
        }
    }
    Ok(None)
}

/// 终止一个活跃会话（C34-01）。
///
/// 只接受白名单形态的 `tty`；执行前一定用 `who` 重新确认该 tty 仍在列表里，
/// 不在就失败——绝不盲杀。真跑时优先 loginctl，失败回退 `pkill -TERM`；
/// 发出信号后轮询 `who` 最多 2 秒，仍存在就返回失败，**不自动 `-KILL`**。
/// 预演只做只读查询与计划输出，不发送任何终止命令。
async fn ssh_session_terminate(
    a: &Args<'_>,
    runner: Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let tty = a.req("tty")?;
    if !valid_session_tty(tty) {
        return Err(format!(
            "参数 `tty` 格式无效：只接受 `pts/<数字>`（如 pts/0）或 `tty<数字>`（如 tty1），收到 `{tty}`"
        ));
    }

    let sessions = who_sessions(&runner).await?;
    let Some((user, _line)) = who_session_entry(&sessions, tty) else {
        return Err(format!("会话 {tty} 已不存在或不在当前登录列表中"));
    };

    if dry {
        // 只读地看一眼 loginctl 能否给出 session id，用来渲染计划；不发送终止。
        let session_id = loginctl_session_id(&runner, tty).await.ok().flatten();
        let plan = match &session_id {
            Some(id) => vec![format!("loginctl terminate-session {id}")],
            None => vec![format!("pkill -TERM -t {tty}")],
        };
        let mut fields = BTreeMap::from([
            ("tty".to_string(), tty.to_string()),
            ("user".to_string(), user.clone()),
        ]);
        if let Some(id) = &session_id {
            fields.insert("session_id".to_string(), id.clone());
        }
        return Ok(StepOutput {
            text: format!("将终止 {tty}（用户 {user}）"),
            fields,
            plan,
        });
    }

    // 真跑：loginctl 优先，任何一步失败都记录原因并回退 pkill。
    let mut fallback_reason = String::new();
    let mut method: Option<&str> = None;
    let mut session_id: Option<String> = None;
    match loginctl_session_id(&runner, tty).await {
        Ok(Some(id)) => {
            let spec = CmdSpec::new("loginctl")
                .arg("terminate-session")
                .arg(id.clone())
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .timeout(Duration::from_secs(10));
            match runner.exec(spec).await {
                Ok(out) if out.success() => {
                    method = Some("loginctl");
                    session_id = Some(id);
                }
                Ok(out) => {
                    fallback_reason =
                        format!("loginctl terminate-session {id} 退出码 {}", out.code);
                }
                Err(e) => {
                    fallback_reason = format!("loginctl terminate-session {id} 无法执行：{e}");
                }
            }
        }
        Ok(None) => fallback_reason = "loginctl 未找到该 tty 的会话".to_string(),
        Err(e) => fallback_reason = e,
    }

    let method = match method {
        Some(m) => m,
        None => {
            let spec = CmdSpec::new("pkill")
                .args(["-TERM", "-t", tty])
                .timeout(Duration::from_secs(10));
            match runner.exec(spec).await {
                Ok(out) if out.success() => "pkill",
                Ok(out) => {
                    return Err(format!(
                        "终止会话 {tty} 失败：{fallback_reason}；pkill -TERM -t {tty} 退出码 {}",
                        out.code
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "终止会话 {tty} 失败：{fallback_reason}；pkill -TERM -t {tty} 无法执行：{e}"
                    ));
                }
            }
        }
    };

    // 轮询 who（最多 2 秒）确认 tty 真的消失；仍存在就失败，不自动 -KILL。
    let mut gone = false;
    let mut who_errors = 0;
    for attempt in 0..4 {
        match who_sessions(&runner).await {
            Ok(stdout) => {
                if who_session_entry(&stdout, tty).is_none() {
                    gone = true;
                    break;
                }
            }
            Err(_) => who_errors += 1,
        }
        if attempt < 3 {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    if !gone {
        return Err(if who_errors == 4 {
            format!("已发送终止信号，但 who 持续不可用，无法确认 {tty} 已消失；未强制 KILL")
        } else {
            format!("已发送终止信号，但 {tty} 仍在当前会话列表；未强制 KILL")
        });
    }

    let mut fields = BTreeMap::from([
        ("tty".to_string(), tty.to_string()),
        ("user".to_string(), user.clone()),
        ("method".to_string(), method.to_string()),
        ("terminated".to_string(), "true".to_string()),
    ]);
    if let Some(id) = &session_id {
        fields.insert("session_id".to_string(), id.clone());
    }
    Ok(StepOutput {
        text: format!("已终止 {tty}（用户 {user}，方法 {method}）"),
        fields,
        plan: vec![],
    })
}

async fn ssh_harden_with(
    a: &Args<'_>,
    dry: bool,
    root: &SshConfigRoot,
    runner: &Arc<dyn CommandRunner>,
) -> Result<StepOutput, String> {
    let changes = SshChanges {
        permit_root_login: a.opt("permit_root_login").map(str::to_string),
        password_authentication: a.opt("password_authentication").map(str::to_string),
        pubkey_authentication: a.opt("pubkey_authentication").map(str::to_string),
        port: None,
        allowed_sources: parse_allowed_sources_arg(a)?,
    };
    if changes.is_empty() {
        return Err(
            "至少提供一项：permit_root_login / password_authentication / pubkey_authentication / allowed_sources"
                .into(),
        );
    }
    ssh_apply_or_preview(
        a,
        changes,
        dry,
        root,
        runner,
        access_pending::TRIGGER_SSH_HARDEN,
        "加固 SSH",
    )
    .await
}

/// `allowed_sources` 参数：换行或逗号分隔的 CIDR 列表。
///
/// 留空 = 不改（`None`）；显式 `none` / `clear` = 清空面板允许来源
/// （`Some(vec![])`，仍走 ssh_harden 的快照与防失联回滚）。
/// 单项校验与规范化在 `SshChanges::normalized`（sshconf）里统一做。
fn parse_allowed_sources_arg(a: &Args<'_>) -> Result<Option<Vec<String>>, String> {
    let Some(raw) = a.opt("allowed_sources") else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("none") || trimmed.eq_ignore_ascii_case("clear") {
        return Ok(Some(Vec::new()));
    }
    let entries: Vec<String> = raw
        .split([',', '\n'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect();
    if entries.is_empty() {
        return Err(
            "参数 `allowed_sources` 没有任何有效条目；要清空面板允许来源请填 `none`".into(),
        );
    }
    Ok(Some(entries))
}

async fn ssh_port_set_with(
    a: &Args<'_>,
    dry: bool,
    root: &SshConfigRoot,
    runner: &Arc<dyn CommandRunner>,
) -> Result<StepOutput, String> {
    let port = sshconf::parse_ssh_port(a.req("port")?)?;
    let changes = SshChanges {
        port: Some(port),
        ..Default::default()
    };
    ssh_apply_or_preview(
        a,
        changes,
        dry,
        root,
        runner,
        access_pending::TRIGGER_SSH_PORT_SET,
        "切换 SSH 端口",
    )
    .await
}

async fn ssh_key_add_with(
    a: &Args<'_>,
    dry: bool,
    root: &SshConfigRoot,
) -> Result<StepOutput, String> {
    let key = a.req("pubkey")?;
    sshconf::validate_pubkey(key)?;
    let masked = sshconf::mask_key(key.trim());
    let user = ssh_target_user(a);
    let path = root.key_path_for(user)?;

    if dry {
        return Ok(StepOutput {
            text: format!("将向{}{path} 追加公钥 {masked}", ssh_user_prefix(user)),
            fields: BTreeMap::from([
                ("path".to_string(), path.clone()),
                ("user".to_string(), user.to_string()),
                ("key".to_string(), masked.clone()),
            ]),
            plan: vec![format!("append {masked} to {path}")],
        });
    }

    root.add_key_for(user, key).await?;
    Ok(StepOutput {
        text: format!("已向{}{path} 追加公钥 {masked}", ssh_user_prefix(user)),
        fields: BTreeMap::from([
            ("path".to_string(), path),
            ("user".to_string(), user.to_string()),
            ("key".to_string(), masked),
        ]),
        plan: vec![],
    })
}

async fn ssh_key_remove_with(
    a: &Args<'_>,
    dry: bool,
    root: &SshConfigRoot,
) -> Result<StepOutput, String> {
    let index = a.int("index", 0)?;
    if index <= 0 {
        return Err("index 从 1 起：第 1 把公钥在 authorized_keys 的第一行".into());
    }
    let index = index as usize;
    let user = ssh_target_user(a);
    let path = root.key_path_for(user)?;

    if dry {
        let masked = root.preview_remove_key_for(user, index).await?;
        return Ok(StepOutput {
            text: format!(
                "将从{}{path} 删除第 {index} 把公钥：{masked}",
                ssh_user_prefix(user)
            ),
            fields: BTreeMap::from([
                ("path".to_string(), path.clone()),
                ("user".to_string(), user.to_string()),
                ("index".to_string(), index.to_string()),
                ("key".to_string(), masked.clone()),
            ]),
            plan: vec![format!("remove line {index} from {path}: {masked}")],
        });
    }

    root.remove_key_for(user, index).await?;
    Ok(StepOutput {
        text: format!("已从{}{path} 删除第 {index} 把公钥", ssh_user_prefix(user)),
        fields: BTreeMap::from([
            ("path".to_string(), path),
            ("user".to_string(), user.to_string()),
            ("index".to_string(), index.to_string()),
        ]),
        plan: vec![],
    })
}

/// `user` 参数可省略；缺省/空白都按 root 处理，保持旧剧本行为。
fn ssh_target_user<'a>(a: &'a Args<'_>) -> &'a str {
    let user = a.opt("user").unwrap_or("root").trim();
    if user.is_empty() { "root" } else { user }
}

/// 文案里的用户前缀：root 保持原文案（「将向 <path>」），其他用户点名。
fn ssh_user_prefix(user: &str) -> String {
    if user == "root" {
        " ".to_string()
    } else {
        format!("用户 {user} 的 ")
    }
}

async fn ssh_apply_or_preview(
    a: &Args<'_>,
    changes: SshChanges,
    dry: bool,
    root: &SshConfigRoot,
    runner: &Arc<dyn CommandRunner>,
    trigger: &str,
    what: &str,
) -> Result<StepOutput, String> {
    let secs = access_revert_secs(a)?;

    if dry {
        let preview = root.preview(&changes).await?;
        let data_dir = a.opt("data_dir").unwrap_or("<data_dir>");
        // 计划顺序与真实执行一致：防火墙放行 → 写配置 → sshd -t → reload → ss
        // →（ADR-057）到点自动回滚。
        let mut plan = Vec::new();
        plan.extend(preview.firewall_commands.iter().cloned());
        for line in &preview.lines {
            plan.push(format!("写入 {}：{line}", preview.file));
        }
        for cmd in &preview.commands {
            if !preview.firewall_commands.contains(cmd) {
                plan.push(cmd.clone());
            }
        }
        plan.push(access_pending::arm_display_line(secs, data_dir));
        return Ok(StepOutput {
            text: format!(
                "将{what}：写入 {}（{} 行），随后 {}；{secs} 秒内没有新的面板/SSH 登录将自动回滚",
                preview.file,
                preview.lines.len(),
                preview.commands.join("；")
            ),
            fields: BTreeMap::from([
                ("target".to_string(), preview.target.clone()),
                ("file".to_string(), preview.file.clone()),
                (
                    "lines".to_string(),
                    serde_json::to_string(&preview.lines).unwrap_or_else(|_| "[]".into()),
                ),
                (
                    "commands".to_string(),
                    serde_json::to_string(&preview.commands).unwrap_or_else(|_| "[]".into()),
                ),
                (
                    "allowed_sources".to_string(),
                    serde_json::to_string(&preview.allowed_sources).unwrap_or_else(|_| "[]".into()),
                ),
                ("revert_after_secs".to_string(), secs.to_string()),
            ]),
            plan,
        });
    }

    let data_dir = revert_data_dir(a)?;
    let dir = std::path::Path::new(data_dir);

    // ADR-057：先快照、落记录、挂定时器，全部成功才允许写 sshd 配置。
    // arm 失败时正向变更一条都没执行，删掉孤儿记录与快照，原始错误优先。
    let service = root.service_name().await;
    let mut rec = access_pending::new_record(trigger, secs, &service)?;
    let files = match access_pending::snapshot_files(
        dir,
        &rec.id,
        root.root(),
        access_pending::SSH_CONFIG_FILES,
    ) {
        Ok(files) => files,
        Err(e) => {
            // 快照中途失败可能留下半个快照目录，一并清掉。
            let _ = access_pending::delete_all(dir, &rec.id);
            return Err(e);
        }
    };
    rec.files = files;
    let bin =
        std::env::current_exe().map_err(|e| format!("无法确定 zaobot 可执行文件路径：{e}"))?;
    if let Err(e) = access_pending::arm(runner, dir, &rec, &bin, secs).await {
        let _ = access_pending::delete_all(dir, &rec.id);
        return Err(e);
    }

    // apply 内部的 sshd -t / reload / ss 失败已经自己回滚配置；这里只需要
    // 撤掉定时器与记录，避免定时器在配置已恢复后又跑一次。
    let report = match root.apply(&changes).await {
        Ok(report) => report,
        Err(e) => {
            let mut err = e;
            cleanup_access_pending(runner, dir, &rec, &mut err).await;
            return Err(err);
        }
    };

    let mut fields = BTreeMap::from([
        ("target".to_string(), report.target.clone()),
        ("file".to_string(), report.file.clone()),
        (
            "lines".to_string(),
            serde_json::to_string(&report.lines).unwrap_or_else(|_| "[]".into()),
        ),
        (
            "firewall_commands".to_string(),
            serde_json::to_string(&report.firewall_commands).unwrap_or_else(|_| "[]".into()),
        ),
        (
            "allowed_sources".to_string(),
            serde_json::to_string(&report.allowed_sources).unwrap_or_else(|_| "[]".into()),
        ),
        ("reloaded".to_string(), report.reloaded.to_string()),
        (
            "backup".to_string(),
            report.backup.clone().unwrap_or_default(),
        ),
        ("revert_id".to_string(), rec.id.clone()),
        ("revert_unit".to_string(), rec.unit.clone()),
        (
            "revert_deadline_at".to_string(),
            rec.deadline_at.to_string(),
        ),
    ]);
    let port_note = match report.port {
        Some(port) => {
            fields.insert("port".to_string(), port.to_string());
            format!("，端口 {port} 已在监听")
        }
        None => String::new(),
    };
    Ok(StepOutput {
        text: format!(
            "已{what}：写入 {}（{} 行），reload 完成{port_note}；{secs} 秒内没有新的面板/SSH 登录将自动回滚",
            report.file,
            report.lines.len()
        ),
        fields,
        plan: vec![],
    })
}

/// ADR-057：SSH 访问变更的自动回滚等待秒数。缺省 600，范围 60-3600。
fn access_revert_secs(a: &Args<'_>) -> Result<u64, String> {
    let secs = a.int(
        "revert_after_secs",
        access_pending::DEFAULT_REVERT_SECS as i64,
    )?;
    if !(access_pending::MIN_REVERT_SECS as i64..=access_pending::MAX_REVERT_SECS as i64)
        .contains(&secs)
    {
        return Err(format!(
            "参数 `revert_after_secs` 应在 {}-{} 秒，收到 {secs}",
            access_pending::MIN_REVERT_SECS,
            access_pending::MAX_REVERT_SECS
        ));
    }
    Ok(secs as u64)
}

/// SSH 变更失败后的清理：停定时器 + 删记录/快照。错误只追加，不覆盖原始错误。
async fn cleanup_access_pending(
    runner: &Arc<dyn CommandRunner>,
    data_dir: &std::path::Path,
    rec: &access_pending::AccessRevertRecord,
    err: &mut String,
) {
    if let Err(e) = access_pending::disarm(runner, &rec.unit).await {
        err.push_str(&format!("；停自动回滚定时器失败：{e}"));
    }
    if let Err(e) = access_pending::delete_all(data_dir, &rec.id) {
        err.push_str(&format!("；删除待回滚记录失败：{e}"));
    }
}

// ---------------- fail2ban ----------------
//
// 只碰三个文件（见 `crate::f2b`）。读状态任何时候都真跑；写动作在预演里
// 只列文件内容与命令，不调 `fail2ban-client`、不落盘。

async fn f2b_status(a: &Args<'_>, root: &F2bRoot) -> Result<StepOutput, String> {
    let jail = match a.opt("jail") {
        Some(v) => Some(Jail::parse(v)?),
        None => None,
    };
    let status = root.status(jail).await?;
    let json = serde_json::to_string(&status).unwrap_or_else(|_| "{}".into());
    let sshd_on = status.jails.sshd.as_ref().is_some_and(|j| j.enabled);
    let waf_on = status.jails.waf.as_ref().is_some_and(|j| j.enabled);
    Ok(StepOutput {
        text: if !status.installed {
            status.message.clone()
        } else if !status.running {
            format!(
                "fail2ban 已安装但未运行；sshd jail {}，waf jail {}",
                on_off(sshd_on),
                on_off(waf_on)
            )
        } else {
            format!(
                "fail2ban 运行中；sshd jail {}（封禁 {} 个），waf jail {}（封禁 {} 个）",
                on_off(sshd_on),
                status.banned.sshd.len(),
                on_off(waf_on),
                status.banned.waf.len()
            )
        },
        fields: BTreeMap::from([
            ("json".to_string(), json),
            ("installed".to_string(), status.installed.to_string()),
            ("running".to_string(), status.running.to_string()),
            ("message".to_string(), status.message.clone()),
            ("sshd_enabled".to_string(), sshd_on.to_string()),
            ("waf_enabled".to_string(), waf_on.to_string()),
            (
                "banned_sshd".to_string(),
                serde_json::to_string(&status.banned.sshd).unwrap_or_else(|_| "[]".into()),
            ),
            (
                "banned_waf".to_string(),
                serde_json::to_string(&status.banned.waf).unwrap_or_else(|_| "[]".into()),
            ),
        ]),
        plan: vec![],
    })
}

fn on_off(on: bool) -> &'static str {
    if on { "启用" } else { "未启用" }
}

/// 解析可选的非负整数。**范围校验留给 `F2bApply::validated`**：
/// 边界只写一处，动作层换写法也不会漏掉一条。
fn opt_u32(a: &Args<'_>, key: &str) -> Result<Option<u32>, String> {
    match a.opt(key) {
        None => Ok(None),
        Some(v) => {
            let n: i64 = v
                .trim()
                .parse()
                .map_err(|_| format!("参数 `{key}` 需要整数，收到 `{v}`"))?;
            if n < 0 {
                return Err(format!("参数 `{key}` 不能为负数，收到 {n}"));
            }
            u32::try_from(n)
                .map(Some)
                .map_err(|_| format!("参数 `{key}` 超出范围，收到 {n}"))
        }
    }
}

async fn f2b_apply(a: &Args<'_>, dry: bool, root: &F2bRoot) -> Result<StepOutput, String> {
    let req = f2b::F2bApply {
        jail: Jail::parse(a.req("jail")?)?,
        enabled: a.bool("enabled", true)?,
        maxretry: opt_u32(a, "maxretry")?,
        findtime_min: opt_u32(a, "findtime")?,
        bantime_min: opt_u32(a, "bantime")?,
        data_dir: a.opt("data_dir").map(str::to_string),
    }
    .validated()?;

    if dry {
        let plan = root.preview(&req).await?;
        let mut lines = Vec::new();
        let mut written = Vec::new();
        for file in &plan.files {
            match &file.content {
                Some(content) => {
                    lines.push(format!("写入 {}：", file.path));
                    for line in content.lines() {
                        lines.push(format!("  {line}"));
                    }
                    written.push(file.path.clone());
                }
                None => {
                    lines.push(format!("删除 {}", file.path));
                    written.push(file.path.clone());
                }
            }
        }
        lines.extend(plan.commands.iter().cloned());
        return Ok(StepOutput {
            text: if req.enabled {
                format!(
                    "将启用 {}：写 {} 个文件，随后 {}",
                    req.jail.name(),
                    plan.files.len(),
                    plan.commands.join("；")
                )
            } else {
                format!("将停用 {}：删除其 jail 文件并 reload", req.jail.name())
            },
            fields: BTreeMap::from([
                ("jail".to_string(), req.jail.key().to_string()),
                ("enabled".to_string(), req.enabled.to_string()),
                (
                    "files".to_string(),
                    serde_json::to_string(&written).unwrap_or_else(|_| "[]".into()),
                ),
                (
                    "commands".to_string(),
                    serde_json::to_string(&plan.commands).unwrap_or_else(|_| "[]".into()),
                ),
            ]),
            plan: lines,
        });
    }

    let report = root.apply(&req).await?;
    Ok(StepOutput {
        text: if report.enabled {
            format!(
                "已启用 {}：写入 {}，reload 完成且 jail 已起来",
                report.jail, report.file
            )
        } else {
            format!(
                "已停用 {}：删除 {} 并 reload（fail2ban 与其他 jail 未受影响）",
                report.jail, report.file
            )
        },
        fields: BTreeMap::from([
            ("jail".to_string(), report.jail.clone()),
            ("file".to_string(), report.file.clone()),
            ("enabled".to_string(), report.enabled.to_string()),
            (
                "touched".to_string(),
                serde_json::to_string(&report.touched).unwrap_or_else(|_| "[]".into()),
            ),
            (
                "backup".to_string(),
                report.backup.clone().unwrap_or_default(),
            ),
            ("reloaded".to_string(), report.reloaded.to_string()),
            ("jail_up".to_string(), report.jail_up.to_string()),
        ]),
        plan: vec![],
    })
}

async fn f2b_banish(
    a: &Args<'_>,
    dry: bool,
    root: &F2bRoot,
    ban: bool,
) -> Result<StepOutput, String> {
    let jail = Jail::parse(a.req("jail")?)?;
    let ip = a.req("ip")?;
    let argv = F2bRoot::ban_command(jail, ip, ban)?;

    if dry {
        let line = argv.join(" ");
        return Ok(StepOutput {
            text: format!(
                "将{} IP {}（jail {}）",
                if ban { "封禁" } else { "解封" },
                argv.last().cloned().unwrap_or_default(),
                jail.name()
            ),
            fields: BTreeMap::from([
                ("jail".to_string(), jail.key().to_string()),
                ("ip".to_string(), argv.last().cloned().unwrap_or_default()),
                ("ban".to_string(), ban.to_string()),
            ]),
            plan: vec![line],
        });
    }

    root.set_ip(jail, ip, ban).await?;
    Ok(StepOutput {
        text: format!(
            "已{} IP {}（jail {}）",
            if ban { "封禁" } else { "解封" },
            argv.last().cloned().unwrap_or_default(),
            jail.name()
        ),
        fields: BTreeMap::from([
            ("jail".to_string(), jail.key().to_string()),
            ("ip".to_string(), argv.last().cloned().unwrap_or_default()),
            ("ban".to_string(), ban.to_string()),
        ]),
        plan: vec![],
    })
}

/// 更新面板自有 fail2ban 放行列表（ignoreip）。它**不是** SSH 访问白名单：
/// 只让 fail2ban 不封这些地址，sshd 仍按自己的规则认证。
///
/// 缺 `ips` ≠ 空 `ips`：显式空串表示清空列表，缺失必须报错。
async fn f2b_trusted_ips(a: &Args<'_>, dry: bool, root: &F2bRoot) -> Result<StepOutput, String> {
    let ips = a
        .explicit("ips")
        .ok_or_else(|| "缺少参数 `ips`（要清空列表请显式传空字符串）".to_string())?;
    let req = f2b::F2bTrustedIps {
        ips: ips.to_string(),
        data_dir: a.opt("data_dir").map(str::to_string),
    };

    if dry {
        let plan = root.preview_trusted_ips(&req).await?;
        let mut lines = Vec::new();
        if plan.ips.is_empty() {
            lines.push(format!("清空 {}", plan.file));
        } else {
            lines.push(format!("写入 {}：", plan.file));
            lines.push(format!("  {}", plan.ips.join("\n  ")));
        }
        for file in plan.files.iter().skip(1) {
            lines.push(format!("重写 {}", file.path));
        }
        if !plan.jails.is_empty() {
            lines.push(format!(
                "重新应用已启用的 zaobot jail：{}",
                plan.jails.join("、")
            ));
        }
        lines.extend(plan.commands.iter().cloned());
        return Ok(StepOutput {
            text: if plan.ips.is_empty() {
                format!("将清空 fail2ban 放行列表（{}）并 reload", plan.file)
            } else {
                format!(
                    "将更新 fail2ban 放行列表（{} 条），重写 {} 个已启用的 jail 并 reload",
                    plan.ips.len(),
                    plan.jails.len()
                )
            },
            fields: BTreeMap::from([
                ("file".to_string(), plan.file.clone()),
                (
                    "ips".to_string(),
                    serde_json::to_string(&plan.ips).unwrap_or_else(|_| "[]".into()),
                ),
                ("count".to_string(), plan.ips.len().to_string()),
                (
                    "jails".to_string(),
                    serde_json::to_string(&plan.jails).unwrap_or_else(|_| "[]".into()),
                ),
                (
                    "commands".to_string(),
                    serde_json::to_string(&plan.commands).unwrap_or_else(|_| "[]".into()),
                ),
            ]),
            plan: lines,
        });
    }

    let report = root.apply_trusted_ips(&req).await?;
    Ok(StepOutput {
        text: if report.ips.is_empty() {
            format!(
                "已清空 fail2ban 放行列表并 reload（重写 {} 个 jail）",
                report.jails.len()
            )
        } else {
            format!(
                "已更新 fail2ban 放行列表（{} 条）并 reload（重写 {} 个 jail）",
                report.ips.len(),
                report.jails.len()
            )
        },
        fields: BTreeMap::from([
            ("file".to_string(), report.file.clone()),
            (
                "ips".to_string(),
                serde_json::to_string(&report.ips).unwrap_or_else(|_| "[]".into()),
            ),
            ("count".to_string(), report.ips.len().to_string()),
            (
                "touched".to_string(),
                serde_json::to_string(&report.touched).unwrap_or_else(|_| "[]".into()),
            ),
            (
                "backup".to_string(),
                report.backup.clone().unwrap_or_default(),
            ),
            ("reloaded".to_string(), report.reloaded.to_string()),
            (
                "jails".to_string(),
                serde_json::to_string(&report.jails).unwrap_or_else(|_| "[]".into()),
            ),
            ("jail_up".to_string(), report.jail_up.to_string()),
        ]),
        plan: vec![],
    })
}

// ---------------- 磁盘管理（挂载 / 卸载 / 更改挂载点） ----------------

/// 系统挂载点：面板不允许挂载、卸载或更改到这些路径（含子路径）。
/// 与前端 `DISK_PROTECTED_MOUNTS` 保持同一份清单；动作层永远重判，不信任 UI。
const DISK_PROTECTED_MOUNTS: &[&str] = &[
    "/",
    "/boot",
    "/boot/efi",
    "/etc",
    "/usr",
    "/var",
    "/proc",
    "/sys",
    "/dev",
    "/run",
];

const FSTAB_BEGIN_PREFIX: &str = "# BEGIN ZAOBOT MOUNT ";
const FSTAB_END_PREFIX: &str = "# END ZAOBOT MOUNT ";

#[derive(Debug, Clone)]
struct DiskMountEntry {
    device: String,
    target: String,
    fstype: String,
    options: String,
}

async fn disk_validate_device(raw: &str, check_block: bool) -> Result<String, String> {
    let device = raw.trim();
    if device.is_empty() {
        return Err("参数 `device` 不能为空".into());
    }
    let device_trimmed = device.trim_end_matches('/');
    if !device.starts_with("/dev/") || device_trimmed == "/dev" || device_trimmed == "/dev/." {
        return Err(format!(
            "参数 `device` 必须是 /dev/ 下的块设备，收到 `{device}`"
        ));
    }
    if device.len() > 4096
        || device.contains("..")
        || device.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("参数 `device` 含空白、控制字符或 `..`，拒绝执行".into());
    }
    // 生产必须是真的块设备；测试用临时 system_root 不要求宿主设备存在。
    if check_block {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            let meta = tokio::fs::metadata(device)
                .await
                .map_err(|e| format!("读取设备 {device} 失败：{e}"))?;
            if !meta.file_type().is_block_device() {
                return Err(format!("`{device}` 不是块设备，拒绝挂载"));
            }
        }
    }
    Ok(device.to_string())
}

/// 规范化并校验目标路径：绝对路径、无 `..`、无空白/控制字符，且不在保护清单里。
fn disk_normalize_target(raw: &str, field: &str) -> Result<String, String> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(format!("参数 `{field}` 不能为空"));
    }
    if !text.starts_with('/') {
        return Err(format!("参数 `{field}` 必须是绝对路径，收到 `{text}`"));
    }
    if text.len() > 4096
        || text.contains('\0')
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(format!("参数 `{field}` 含空白或控制字符，拒绝执行"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in text.split('/') {
        match segment {
            "" | "." => {}
            ".." => return Err(format!("参数 `{field}` 不能包含 `..`")),
            value => parts.push(value),
        }
    }
    let normalized = format!("/{}", parts.join("/"));
    if is_protected_mount(&normalized) {
        return Err(format!(
            "拒绝操作受保护的系统路径 `{normalized}`：/、/boot、/etc、/usr、/var、/proc、/sys、/dev、/run 及其子路径不允许挂载或卸载"
        ));
    }
    Ok(normalized)
}

fn is_protected_mount(target: &str) -> bool {
    DISK_PROTECTED_MOUNTS.iter().any(|root| {
        if *root == "/" {
            target == "/"
        } else {
            target == *root || target.starts_with(&format!("{root}/"))
        }
    })
}

fn disk_fstype(a: &Args<'_>) -> Result<String, String> {
    let raw = a.opt("fstype").unwrap_or("auto").trim();
    let fstype = if raw.is_empty() { "auto" } else { raw };
    if fstype.len() > 32
        || !fstype
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(format!(
            "参数 `fstype` 只允许字母、数字与 . _ -，收到 `{fstype}`"
        ));
    }
    Ok(fstype.to_string())
}

fn disk_options(a: &Args<'_>) -> Result<String, String> {
    let raw = a.opt("options").unwrap_or("defaults,nofail").trim();
    let options = if raw.is_empty() {
        "defaults,nofail"
    } else {
        raw
    };
    if options.len() > 512
        || !options
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'=' | b',' | b'.' | b'_' | b'-'))
    {
        return Err(format!(
            "参数 `options` 只允许字母、数字与 = , . _ -，拒绝空白、引号或换行：`{options}`"
        ));
    }
    const FORBIDDEN: &[&str] = &["move", "bind", "rbind", "remount", "loop"];
    if let Some(bad) = options.split(',').find(|part| {
        let name = part.split('=').next().unwrap_or("").trim();
        FORBIDDEN.contains(&name)
    }) {
        return Err(format!(
            "参数 `options` 不允许挂载控制选项 `{bad}`；只接受文件系统挂载选项"
        ));
    }
    Ok(options.to_string())
}

fn disk_system_root(a: &Args<'_>) -> Result<std::path::PathBuf, String> {
    let raw = a.opt("system_root").unwrap_or("/").trim();
    let path = std::path::Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("参数 `system_root` 必须是绝对路径，收到 `{raw}`"));
    }
    if raw.contains('\0')
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("参数 `system_root` 不能包含 `..` 或 NUL".into());
    }
    Ok(path.to_path_buf())
}

fn disk_data_dir(a: &Args<'_>) -> Result<Option<std::path::PathBuf>, String> {
    let Some(raw) = a.opt("data_dir") else {
        return Ok(None);
    };
    let path = std::path::Path::new(raw.trim());
    if !path.is_absolute() {
        return Err(format!("参数 `data_dir` 必须是绝对路径，收到 `{raw}`"));
    }
    if raw.contains('\0')
        || path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("参数 `data_dir` 不能包含 `..` 或 NUL".into());
    }
    Ok(Some(path.to_path_buf()))
}

/// 目标落盘路径：`system_root == "/"` 时就是原路径；测试可指到临时根。
fn disk_target_fs_path(system_root: &std::path::Path, target: &str) -> std::path::PathBuf {
    if system_root == std::path::Path::new("/") {
        std::path::PathBuf::from(target)
    } else {
        system_root.join(target.trim_start_matches('/'))
    }
}

fn disk_reject_data_dir(
    target: &str,
    system_root: &std::path::Path,
    data_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    let Some(data_dir) = data_dir else {
        return Ok(());
    };
    let data_text = data_dir.to_string_lossy();
    let trimmed = data_text.trim_end_matches(['/', '\\']);
    let logical_hit = data_text.starts_with('/')
        && !trimmed.is_empty()
        && (target == trimmed
            || target.starts_with(&format!("{trimmed}/"))
            || trimmed.starts_with(&format!("{target}/")));
    let physical = disk_target_fs_path(system_root, target);
    let physical_hit = physical.starts_with(data_dir) || data_dir.starts_with(&physical);
    if logical_hit || physical_hit {
        return Err(format!(
            "拒绝操作面板数据目录（{data_text}）下的路径 `{target}`"
        ));
    }
    Ok(())
}

/// `/proc/self/mounts` 字段里的八进制转义（空格 / tab / 换行 / 反斜杠）。
fn unescape_mount_field(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let value =
                (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
            out.push(value);
            i += 4;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn disk_mount_entries(system_root: &std::path::Path) -> Result<Vec<DiskMountEntry>, String> {
    let path = disk_target_fs_path(system_root, "/proc/self/mounts");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // 测试用临时根可能没有伪造 /proc；生产根（"/"）缺文件必须失败。
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && system_root != std::path::Path::new("/") =>
        {
            return Ok(Vec::new());
        }
        Err(e) => {
            return Err(format!(
                "读取 {} 失败，无法判断当前挂载状态：{e}",
                path.display()
            ));
        }
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 4 {
            continue;
        }
        out.push(DiskMountEntry {
            device: unescape_mount_field(fields[0]),
            target: unescape_mount_field(fields[1]),
            fstype: unescape_mount_field(fields[2]),
            options: unescape_mount_field(fields[3]),
        });
    }
    Ok(out)
}

fn disk_mount_entry<'a>(entries: &'a [DiskMountEntry], target: &str) -> Option<&'a DiskMountEntry> {
    entries.iter().find(|entry| entry.target == target)
}

/// 目标路径的祖先不能有软链：否则 `/mnt/link` 指向 `/etc` 时，
/// `/mnt/link/data` 词法上不在保护清单里，实际却会写到 `/etc/data`。
async fn disk_reject_symlink_ancestors(
    system_root: &std::path::Path,
    target: &str,
) -> Result<(), String> {
    let mut current = system_root.to_path_buf();
    for segment in target.split('/').filter(|part| !part.is_empty()) {
        current.push(segment);
        match tokio::fs::symlink_metadata(&current).await {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!(
                    "目标 `{target}` 的路径包含软链 {}，拒绝挂载（防止挂到别处）",
                    current.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(format!("检查目标 `{target}` 失败：{e}")),
        }
    }
    Ok(())
}

/// 目标可以是尚不存在的目录；已存在时必须是空目录（非软链、非文件），
/// 否则 mount 会遮盖里面的文件。返回「是否已存在」。
async fn disk_check_target_for_mount(
    system_root: &std::path::Path,
    target: &str,
) -> Result<bool, String> {
    disk_reject_symlink_ancestors(system_root, target).await?;
    let path = disk_target_fs_path(system_root, target);
    match tokio::fs::symlink_metadata(&path).await {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!("目标 `{target}` 是软链，拒绝挂载（防止挂到别处）"));
            }
            if !meta.is_dir() {
                return Err(format!("目标 `{target}` 已存在但不是目录，拒绝挂载"));
            }
            let mut entries = tokio::fs::read_dir(&path)
                .await
                .map_err(|e| format!("读取目标目录 {target} 失败：{e}"))?;
            if entries
                .next_entry()
                .await
                .map_err(|e| format!("读取目标目录 {target} 失败：{e}"))?
                .is_some()
            {
                return Err(format!(
                    "目标目录 `{target}` 不为空；挂载会遮盖里面已有的文件，拒绝执行"
                ));
            }
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("检查目标 `{target}` 失败：{e}")),
    }
}

async fn disk_create_target(system_root: &std::path::Path, target: &str) -> Result<(), String> {
    let path = disk_target_fs_path(system_root, target);
    tokio::fs::create_dir_all(&path)
        .await
        .map_err(|e| format!("创建目标目录 {target} 失败：{e}"))
}

/// 读取设备 UUID。持久化到 fstab 必须用 UUID，不能用会漂移的 /dev/sdX。
fn disk_uuid_valid(raw: &str) -> bool {
    let text = raw.trim();
    (8..=64).contains(&text.len()) && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

async fn disk_uuid(runner: &Arc<dyn CommandRunner>, device: &str) -> Result<String, String> {
    let out = run(
        runner,
        "blkid",
        &[
            "-s".to_string(),
            "UUID".to_string(),
            "-o".to_string(),
            "value".to_string(),
            device.to_string(),
        ],
        10,
    )
    .await
    .map_err(|e| format!("读取设备 UUID 失败：{e}；拒绝写入 /etc/fstab"))?;
    if !out.success() {
        return Err(format!(
            "读取设备 UUID 失败：{}；拒绝写入 /etc/fstab",
            truncate(&first_line(&out.stderr), 200)
        ));
    }
    let uuid = out.stdout.trim().to_string();
    if !disk_uuid_valid(&uuid) {
        return Err("设备没有可用的 UUID，拒绝写入 /etc/fstab（避免设备名漂移）".into());
    }
    Ok(uuid)
}

fn managed_mount_block(device: &str, target: &str, fstype: &str, options: &str) -> String {
    format!(
        "{FSTAB_BEGIN_PREFIX}{device}\n{device} {target} {fstype} {options} 0 2\n{FSTAB_END_PREFIX}{device}\n"
    )
}

/// 替换（或追加）某一设备的托管块。旧 fstab 里同设备的托管块必须成对出现；
/// 标记不完整时拒绝写，避免把用户文件截断在半个块里。
fn edit_fstab_device(old: &str, device: &str, block: Option<&str>) -> Result<String, String> {
    let begin = format!("{FSTAB_BEGIN_PREFIX}{device}");
    let end = format!("{FSTAB_END_PREFIX}{device}");
    let lines: Vec<&str> = old.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if line == begin {
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim_end_matches('\r') != end {
                if lines[j].trim_end_matches('\r') == begin {
                    return Err("fstab 中同一设备的托管块嵌套/重复开始标记，拒绝修改".into());
                }
                j += 1;
            }
            if j == lines.len() {
                return Err(format!(
                    "fstab 中设备 `{device}` 的托管块缺少结束标记，拒绝修改"
                ));
            }
            i = j + 1;
            continue;
        }
        if line == end {
            return Err(format!(
                "fstab 中出现无开始标记的结束标记 `{end}`，拒绝修改"
            ));
        }
        out.push(lines[i].to_string());
        i += 1;
    }
    if let Some(block) = block {
        for line in block.lines() {
            out.push(line.to_string());
        }
    }
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(text)
}

/// 删除目标挂载点的托管块。只有真的删掉了才返回 changed=true；没有匹配时
/// 原样返回，避免无意义地重写 fstab。
fn edit_fstab_remove_target(old: &str, target: &str) -> Result<(String, bool), String> {
    let lines: Vec<&str> = old.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut changed = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end_matches('\r');
        if let Some(begin_device) = line.strip_prefix(FSTAB_BEGIN_PREFIX) {
            let mut j = i + 1;
            while j < lines.len()
                && !lines[j]
                    .trim_end_matches('\r')
                    .starts_with(FSTAB_END_PREFIX)
            {
                j += 1;
            }
            if j == lines.len() {
                return Err(format!(
                    "fstab 中设备 `{}` 的托管块缺少结束标记，拒绝修改",
                    begin_device.trim()
                ));
            }
            let end_device = lines[j]
                .trim_end_matches('\r')
                .trim_start_matches(FSTAB_END_PREFIX)
                .trim();
            if begin_device.trim() != end_device {
                return Err("fstab 中托管块的开始/结束标记不一致，拒绝修改".into());
            }
            let block_target = lines[i + 1..j].iter().find_map(|line| {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    None
                } else {
                    line.split_whitespace().nth(1)
                }
            });
            if block_target == Some(target) {
                changed = true;
                i = j + 1;
                continue;
            }
            for keep in &lines[i..=j] {
                out.push((*keep).to_string());
            }
            i = j + 1;
            continue;
        }
        if line.starts_with(FSTAB_END_PREFIX) {
            return Err("fstab 中出现无开始标记的面板结束标记，拒绝修改".into());
        }
        out.push(lines[i].to_string());
        i += 1;
    }
    if !changed {
        return Ok((old.to_string(), false));
    }
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok((text, true))
}

/// 是否已有**非面板托管**的 fstab 条目指向同一设备/目标。存在时拒绝 persist，
/// 避免同一文件系统或挂载点出现两条开机挂载。只按目标匹配即可覆盖 UUID 条目。
fn fstab_has_foreign_entry(old: &str, device: &str, fstab_source: &str, target: &str) -> bool {
    let mut in_zaobot = false;
    for line in old.lines() {
        let text = line.trim();
        if text.starts_with(FSTAB_BEGIN_PREFIX) {
            in_zaobot = true;
            continue;
        }
        if text.starts_with(FSTAB_END_PREFIX) {
            in_zaobot = false;
            continue;
        }
        if in_zaobot || text.is_empty() || text.starts_with('#') {
            continue;
        }
        let mut fields = text.split_whitespace();
        let Some(source) = fields.next() else {
            continue;
        };
        let Some(mount) = fields.next() else { continue };
        if source == device || source == fstab_source || mount == target {
            return true;
        }
    }
    false
}

fn edit_fstab_for_mount(
    old: &str,
    source: &str,
    target: &str,
    block: &str,
) -> Result<String, String> {
    let (without_target, _) = edit_fstab_remove_target(old, target)?;
    edit_fstab_device(&without_target, source, Some(block))
}

fn read_fstab(path: &std::path::Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("读取 {} 失败：{e}", path.display())),
    }
}

fn write_fstab_temp(dir: &std::path::Path, content: &str) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    let stamp = crate::time::fmt_stamp(crate::time::now_secs());
    for attempt in 0..10 {
        let path = dir.join(format!(
            ".fstab.zaobot-tmp-{stamp}-{}-{attempt}",
            std::process::id()
        ));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o644);
        }
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(content.as_bytes())
                    .and_then(|_| file.flush())
                    .map_err(|e| {
                        let _ = std::fs::remove_file(&path);
                        format!("写入 fstab 临时文件失败：{e}")
                    })?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("创建 fstab 临时文件失败：{e}")),
        }
    }
    Err("无法创建 fstab 临时文件（同名文件过多）".into())
}

fn replace_file(tmp: &std::path::Path, dest: &std::path::Path) -> Result<(), String> {
    match std::fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(first) => {
            // Windows 上 rename 不覆盖已存在文件；生产 Debian 的 rename 是原子的。
            if dest.exists() {
                std::fs::remove_file(dest)
                    .map_err(|e| format!("替换 {} 失败（删除旧文件）：{e}", dest.display()))?;
                std::fs::rename(tmp, dest).map_err(|e| format!("替换 {} 失败：{e}", dest.display()))
            } else {
                Err(format!("替换 {} 失败：{first}", dest.display()))
            }
        }
    }
}

/// 写 fstab：临时文件 → `findmnt --verify --tab-file` → 备份 → rename。
/// findmnt 不可用或校验失败时拒绝 persist；返回备份文件路径（原文件不存在则为 None）。
async fn write_fstab_verified(
    runner: &Arc<dyn CommandRunner>,
    fstab_path: &std::path::Path,
    old: Option<&str>,
    new_content: &str,
) -> Result<Option<std::path::PathBuf>, String> {
    let dir = fstab_path
        .parent()
        .ok_or_else(|| "无法确定 /etc 目录".to_string())?;
    if !dir.is_dir() {
        return Err(format!("目录 {} 不存在，未写入 /etc/fstab", dir.display()));
    }
    let tmp = write_fstab_temp(dir, new_content)?;
    let tmp_arg = tmp.to_string_lossy().into_owned();
    let argv = vec!["--verify".to_string(), "--tab-file".to_string(), tmp_arg];
    match run(runner, "findmnt", &argv, 10).await {
        Ok(out) if out.success() => {}
        Ok(out) => {
            let _ = std::fs::remove_file(&tmp);
            let detail = first_line(if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            });
            return Err(format!(
                "findmnt 校验新 fstab 失败：{}；/etc/fstab 未改动",
                truncate(&detail, 300)
            ));
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "系统没有可用的 findmnt（{e}），为避免写坏 /etc/fstab 已拒绝持久化；/etc/fstab 未改动"
            ));
        }
    }

    let backup = if old.is_some() {
        let name = format!(
            "fstab.zaobot.bak-{}",
            crate::time::fmt_stamp(crate::time::now_secs())
        );
        let backup = fstab_path.with_file_name(name);
        if let Err(e) = std::fs::copy(fstab_path, &backup) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "备份 {} 到 {} 失败：{e}；/etc/fstab 未改动",
                fstab_path.display(),
                backup.display()
            ));
        }
        Some(backup)
    } else {
        None
    };

    if let Err(e) = replace_file(&tmp, fstab_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("{e}；/etc/fstab 未改动（备份保留）"));
    }
    Ok(backup)
}

fn mount_argv(device: &str, target: &str, fstype: &str, options: &str) -> Vec<String> {
    vec![
        "-t".to_string(),
        fstype.to_string(),
        "-o".to_string(),
        options.to_string(),
        device.to_string(),
        target.to_string(),
    ]
}

fn safe_restore_fstype(raw: &str) -> String {
    if !raw.is_empty()
        && raw.len() <= 32
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        raw.to_string()
    } else {
        "auto".to_string()
    }
}

fn safe_restore_options(raw: &str) -> String {
    if !raw.is_empty()
        && raw.len() <= 512
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'=' | b',' | b'.' | b'_' | b'-'))
    {
        raw.to_string()
    } else {
        "defaults".to_string()
    }
}

async fn restore_old_mount(
    runner: &Arc<dyn CommandRunner>,
    device: &str,
    target: &str,
    fstype: &str,
    options: &str,
) -> bool {
    let argv = mount_argv(
        device,
        target,
        &safe_restore_fstype(fstype),
        &safe_restore_options(options),
    );
    matches!(run(runner, "mount", &argv, 60).await, Ok(out) if out.success())
}

async fn disk_mount(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let system_root = disk_system_root(a)?;
    let device =
        disk_validate_device(a.req("device")?, system_root == std::path::Path::new("/")).await?;
    let target = disk_normalize_target(a.req("target")?, "target")?;
    let fstype = disk_fstype(a)?;
    let options = disk_options(a)?;
    let persist = a.bool("persist", false)?;
    let data_dir = disk_data_dir(a)?;
    disk_reject_data_dir(&target, &system_root, data_dir.as_deref())?;

    let entries = disk_mount_entries(&system_root)?;
    if disk_mount_entry(&entries, &target).is_some() {
        return Err(format!("`{target}` 已经是挂载点，拒绝重复挂载"));
    }
    if entries.iter().any(|entry| entry.device == device) {
        return Err(format!(
            "设备 `{device}` 已经挂载（{}），拒绝同一设备二次挂载；请先卸载旧挂载点",
            entries
                .iter()
                .find(|e| e.device == device)
                .map(|e| e.target.as_str())
                .unwrap_or("?")
        ));
    }
    let existed = disk_check_target_for_mount(&system_root, &target).await?;

    let fstab_path = disk_target_fs_path(&system_root, "/etc/fstab");
    let old_fstab = read_fstab(&fstab_path)?;
    // dry 只出计划，不读 UUID/不调用任何命令；真实执行才解析 UUID。
    let fstab_source = if persist && !dry {
        Some(format!("UUID={}", disk_uuid(runner, &device).await?))
    } else {
        None
    };
    if let Some(source) = &fstab_source
        && fstab_has_foreign_entry(old_fstab.as_deref().unwrap_or(""), &device, source, &target)
    {
        return Err(format!(
            "/etc/fstab 已有非面板托管的条目指向设备 {device} 或挂载点 {target}；拒绝写入重复托管块，请先人工整理 fstab"
        ));
    }
    let new_fstab = if let Some(source) = &fstab_source {
        Some(edit_fstab_for_mount(
            old_fstab.as_deref().unwrap_or(""),
            source,
            &target,
            &managed_mount_block(source, &target, &fstype, &options),
        )?)
    } else {
        None
    };

    let mount_line = format!(
        "mount {}",
        mount_argv(&device, &target, &fstype, &options).join(" ")
    );
    let mut plan = Vec::new();
    if !existed {
        plan.push(format!("mkdir -p {target}"));
    }
    plan.push(mount_line.clone());
    if persist {
        plan.push(format!(
            "fstab: 写入/替换设备 {device} 的托管块（目标 {target}，findmnt --verify 校验后备份原文件）"
        ));
    } else {
        plan.push("fstab: 不修改 /etc/fstab".to_string());
    }
    let text = format!(
        "将把 {device} 挂载到 {target}（{fstype}，{options}）；{}",
        if persist {
            "会写入 /etc/fstab 实现开机自动挂载"
        } else {
            "不写 /etc/fstab"
        }
    );
    if dry {
        return Ok(StepOutput {
            text,
            fields: BTreeMap::from([
                ("device".to_string(), device),
                ("target".to_string(), target),
                ("fstype".to_string(), fstype),
                ("persist".to_string(), persist.to_string()),
                ("mounted".to_string(), "false".to_string()),
            ]),
            plan,
        });
    }

    if !existed {
        disk_create_target(&system_root, &target).await?;
    }
    let argv = mount_argv(&device, &target, &fstype, &options);
    let out = run(runner, "mount", &argv, 60)
        .await
        .map_err(|e| format!("执行 mount 失败：{e}；未写入 /etc/fstab，挂载未建立"))?;
    if !out.success() {
        return Err(format!(
            "`{mount_line}` 失败：{}。未写入 /etc/fstab，挂载未建立；目标目录若为本次创建会保留。",
            truncate(&first_line(&out.stderr), 300)
        ));
    }

    let mut backup_note = String::new();
    if let Some(new_content) = new_fstab {
        match write_fstab_verified(runner, &fstab_path, old_fstab.as_deref(), &new_content).await {
            Ok(backup) => {
                if let Some(path) = backup {
                    backup_note = format!("，原 fstab 已备份到 {}", path.display());
                }
            }
            Err(e) => {
                let rollback = run(runner, "umount", std::slice::from_ref(&target), 30).await;
                let rollback_ok = matches!(rollback, Ok(ref out) if out.success());
                if rollback_ok {
                    return Err(format!(
                        "挂载已建立，但写入 /etc/fstab 失败：{e}。已执行 umount 回滚，当前 `{target}` 未挂载。"
                    ));
                }
                return Err(format!(
                    "挂载已建立，但写入 /etc/fstab 失败：{e}。回滚卸载也失败，当前 `{target}` 仍处于挂载状态，请手动检查。"
                ));
            }
        }
    }

    Ok(StepOutput {
        text: format!(
            "已将 {device} 挂载到 {target}（{fstype}，{options}）{}{backup_note}。",
            if persist {
                "，并写入 /etc/fstab 托管块"
            } else {
                "；未修改 /etc/fstab"
            }
        ),
        fields: BTreeMap::from([
            ("device".to_string(), device),
            ("target".to_string(), target),
            ("fstype".to_string(), fstype),
            ("persist".to_string(), persist.to_string()),
            ("mounted".to_string(), "true".to_string()),
        ]),
        plan: vec![],
    })
}

async fn disk_unmount(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let target = disk_normalize_target(a.req("target")?, "target")?;
    let remove_fstab = a.bool("remove_fstab", true)?;
    let system_root = disk_system_root(a)?;
    let data_dir = disk_data_dir(a)?;
    disk_reject_data_dir(&target, &system_root, data_dir.as_deref())?;

    let entries = disk_mount_entries(&system_root)?;
    let entry = disk_mount_entry(&entries, &target)
        .ok_or_else(|| format!("`{target}` 不是当前挂载点，拒绝卸载"))?;
    let device = entry.device.clone();

    let fstab_path = disk_target_fs_path(&system_root, "/etc/fstab");
    let old_fstab = read_fstab(&fstab_path)?;
    let (new_fstab, fstab_changed) = if remove_fstab {
        edit_fstab_remove_target(old_fstab.as_deref().unwrap_or(""), &target)?
    } else {
        (old_fstab.clone().unwrap_or_default(), false)
    };

    let mut plan = vec![format!("umount {target}")];
    if remove_fstab {
        plan.push(if fstab_changed {
            format!("fstab: 删除挂载点 {target} 的托管块（findmnt --verify 校验后备份原文件）")
        } else {
            "fstab: 没有该挂载点的托管块，不修改".to_string()
        });
    } else {
        plan.push("fstab: 不修改 /etc/fstab".to_string());
    }
    if dry {
        return Ok(StepOutput {
            text: format!(
                "将卸载 {target}（设备 {device}）；{}",
                if remove_fstab {
                    "并移除 /etc/fstab 中对应托管块"
                } else {
                    "保留 /etc/fstab 中的开机自动挂载配置"
                }
            ),
            fields: BTreeMap::from([
                ("target".to_string(), target),
                ("device".to_string(), device),
                ("remove_fstab".to_string(), remove_fstab.to_string()),
                ("unmounted".to_string(), "false".to_string()),
            ]),
            plan,
        });
    }

    let out = run(runner, "umount", std::slice::from_ref(&target), 30)
        .await
        .map_err(|e| format!("执行 umount 失败：{e}；挂载仍在，/etc/fstab 未修改"))?;
    if !out.success() {
        return Err(format!(
            "`umount {target}` 失败：{}。挂载仍在，/etc/fstab 未修改。",
            truncate(&first_line(&out.stderr), 300)
        ));
    }

    let mut backup_note = String::new();
    if remove_fstab && fstab_changed {
        match write_fstab_verified(runner, &fstab_path, old_fstab.as_deref(), &new_fstab).await {
            Ok(backup) => {
                if let Some(path) = backup {
                    backup_note = format!("，原 fstab 已备份到 {}", path.display());
                }
            }
            Err(e) => {
                return Err(format!(
                    "已卸载 `{target}`，但更新 /etc/fstab 失败：{e}。挂载已断开，旧 fstab 托管块可能仍指向该挂载点，请手动检查。"
                ));
            }
        }
    }

    Ok(StepOutput {
        text: format!(
            "已卸载 {target}（设备 {device}）。{}{backup_note}。",
            if remove_fstab {
                if fstab_changed {
                    "已移除 /etc/fstab 中的托管块"
                } else {
                    "fstab 中没有对应托管块，未修改"
                }
            } else {
                "未修改 /etc/fstab（重启后可能重新自动挂载）"
            }
        ),
        fields: BTreeMap::from([
            ("target".to_string(), target),
            ("device".to_string(), device),
            ("remove_fstab".to_string(), remove_fstab.to_string()),
            ("unmounted".to_string(), "true".to_string()),
        ]),
        plan: vec![],
    })
}

async fn disk_remount(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let system_root = disk_system_root(a)?;
    let device =
        disk_validate_device(a.req("device")?, system_root == std::path::Path::new("/")).await?;
    let old_target = disk_normalize_target(a.req("old_target")?, "old_target")?;
    let new_target = disk_normalize_target(a.req("new_target")?, "new_target")?;
    if old_target == new_target {
        return Err("`old_target` 与 `new_target` 相同，无需更改挂载点".into());
    }
    if new_target.starts_with(&format!("{old_target}/"))
        || old_target.starts_with(&format!("{new_target}/"))
    {
        return Err(
            "新挂载点不能位于旧挂载点之下（或反向嵌套）：卸载后路径会重新解析，拒绝执行".into(),
        );
    }
    let fstype = disk_fstype(a)?;
    let options = disk_options(a)?;
    let persist = a.bool("persist", false)?;
    let data_dir = disk_data_dir(a)?;
    disk_reject_data_dir(&old_target, &system_root, data_dir.as_deref())?;
    disk_reject_data_dir(&new_target, &system_root, data_dir.as_deref())?;

    let entries = disk_mount_entries(&system_root)?;
    let old_entry = disk_mount_entry(&entries, &old_target)
        .ok_or_else(|| format!("`{old_target}` 不是当前挂载点，拒绝更改"))?
        .clone();
    if old_entry.device != device {
        return Err(format!(
            "旧挂载点 `{old_target}` 的设备是 `{}`，与参数 `device={device}` 不一致，拒绝操作",
            old_entry.device
        ));
    }
    if disk_mount_entry(&entries, &new_target).is_some() {
        return Err(format!("`{new_target}` 已经是挂载点，拒绝重复挂载"));
    }
    let new_existed = disk_check_target_for_mount(&system_root, &new_target).await?;

    let fstab_path = disk_target_fs_path(&system_root, "/etc/fstab");
    let old_fstab = read_fstab(&fstab_path)?;
    let fstab_source = if persist && !dry {
        Some(format!("UUID={}", disk_uuid(runner, &device).await?))
    } else {
        None
    };
    if let Some(source) = &fstab_source
        && fstab_has_foreign_entry(
            old_fstab.as_deref().unwrap_or(""),
            &device,
            source,
            &new_target,
        )
    {
        return Err(format!(
            "/etc/fstab 已有非面板托管的条目指向设备 {device} 或挂载点 {new_target}；拒绝写入重复托管块，请先人工整理 fstab"
        ));
    }
    let new_fstab = if let Some(source) = &fstab_source {
        Some(edit_fstab_for_mount(
            old_fstab.as_deref().unwrap_or(""),
            source,
            &new_target,
            &managed_mount_block(source, &new_target, &fstype, &options),
        )?)
    } else {
        None
    };

    let mount_line = format!(
        "mount {}",
        mount_argv(&device, &new_target, &fstype, &options).join(" ")
    );
    let mut plan = vec![format!("umount {old_target}")];
    if !new_existed {
        plan.push(format!("mkdir -p {new_target}"));
    }
    plan.push(mount_line.clone());
    if persist {
        plan.push(format!(
            "fstab: 写入/替换设备 {device} 的托管块（目标 {new_target}，findmnt --verify 校验后备份原文件）"
        ));
    } else {
        plan.push("fstab: 不修改 /etc/fstab".to_string());
    }
    if dry {
        return Ok(StepOutput {
            text: format!(
                "将把 {device} 从 {old_target} 卸载，再挂载到 {new_target}（{fstype}，{options}）；期间会短暂中断。"
            ),
            fields: BTreeMap::from([
                ("device".to_string(), device),
                ("old_target".to_string(), old_target),
                ("new_target".to_string(), new_target),
                ("persist".to_string(), persist.to_string()),
                ("moved".to_string(), "false".to_string()),
            ]),
            plan,
        });
    }

    let out = run(runner, "umount", std::slice::from_ref(&old_target), 30)
        .await
        .map_err(|e| format!("执行 umount 失败：{e}；旧挂载未变，未做其他改动"))?;
    if !out.success() {
        return Err(format!(
            "`umount {old_target}` 失败：{}。旧挂载未变，未写入 /etc/fstab。",
            truncate(&first_line(&out.stderr), 300)
        ));
    }

    // 卸载后底层路径会重新解析：必须在 mount 之前再次做软链/空目录检查，
    // 否则 new_target 可能指向旧挂载里的软链或非空目录，挂到 /etc 或遮盖文件。
    if let Err(e) = disk_check_target_for_mount(&system_root, &new_target).await {
        let restored = restore_old_mount(
            runner,
            &device,
            &old_target,
            &old_entry.fstype,
            &old_entry.options,
        )
        .await;
        return Err(format!(
            "卸载后新挂载点检查失败：{e}；{}",
            if restored {
                format!("已恢复旧挂载点 `{old_target}`")
            } else {
                format!("恢复旧挂载点 `{old_target}` 失败，请手动检查")
            }
        ));
    }

    if !new_existed {
        if let Err(e) = disk_create_target(&system_root, &new_target).await {
            let restored = restore_old_mount(
                runner,
                &device,
                &old_target,
                &old_entry.fstype,
                &old_entry.options,
            )
            .await;
            return Err(format!(
                "{e}；{}",
                if restored {
                    format!("已恢复旧挂载点 `{old_target}`")
                } else {
                    format!("恢复旧挂载点 `{old_target}` 失败，请手动检查")
                }
            ));
        }
    }

    let argv = mount_argv(&device, &new_target, &fstype, &options);
    let mount_out = run(runner, "mount", &argv, 60).await;
    let mount_ok = matches!(mount_out, Ok(ref out) if out.success());
    if !mount_ok {
        let detail = match &mount_out {
            Ok(out) => truncate(&first_line(&out.stderr), 300),
            Err(e) => e.clone(),
        };
        let restored = restore_old_mount(
            runner,
            &device,
            &old_target,
            &old_entry.fstype,
            &old_entry.options,
        )
        .await;
        return Err(format!(
            "`{mount_line}` 失败：{detail}。{}",
            if restored {
                format!("已尝试恢复旧挂载点 `{old_target}`")
            } else {
                format!("恢复旧挂载点 `{old_target}` 失败，请手动检查")
            }
        ));
    }

    let mut backup_note = String::new();
    if let Some(new_content) = new_fstab {
        match write_fstab_verified(runner, &fstab_path, old_fstab.as_deref(), &new_content).await {
            Ok(backup) => {
                if let Some(path) = backup {
                    backup_note = format!("，原 fstab 已备份到 {}", path.display());
                }
            }
            Err(e) => {
                let unmounted_new = matches!(
                    run(runner, "umount", std::slice::from_ref(&new_target), 30).await,
                    Ok(ref out) if out.success()
                );
                let restored = restore_old_mount(
                    runner,
                    &device,
                    &old_target,
                    &old_entry.fstype,
                    &old_entry.options,
                )
                .await;
                let rollback = match (unmounted_new, restored) {
                    (true, true) => "已卸载新挂载点并恢复旧挂载点。".to_string(),
                    (true, false) => "已卸载新挂载点，但恢复旧挂载点失败，请手动检查。".to_string(),
                    (false, true) => {
                        "新挂载点卸载失败，但旧挂载点已重新挂载，请检查是否有重复挂载。".to_string()
                    }
                    (false, false) => {
                        "新挂载点卸载失败、旧挂载点恢复也失败，请立即手动检查。".to_string()
                    }
                };
                return Err(format!(
                    "已挂载到新挂载点，但写入 /etc/fstab 失败：{e}。{rollback}"
                ));
            }
        }
    }

    Ok(StepOutput {
        text: format!(
            "已将 {device} 从 {old_target} 卸载并挂载到 {new_target}（{fstype}，{options}）{}{backup_note}。",
            if persist {
                "，并更新 /etc/fstab 托管块"
            } else {
                "；未修改 /etc/fstab（若旧挂载点原本由面板托管，旧托管块仍在，重启后可能挂回旧目标）"
            }
        ),
        fields: BTreeMap::from([
            ("device".to_string(), device),
            ("old_target".to_string(), old_target),
            ("new_target".to_string(), new_target),
            ("persist".to_string(), persist.to_string()),
            ("moved".to_string(), "true".to_string()),
        ]),
        plan: vec![],
    })
}

// ---------------- 安全清理（system_cleanup） ----------------

/// 固定四类安全缓存清理：不接收路径、不清理卷/容器/网络、不删用户文件。
async fn system_cleanup(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
) -> Result<StepOutput, String> {
    let apt = a.bool("apt_cache", true)?;
    let journal = a.bool("journal", true)?;
    let docker_images = a.bool("docker_images", true)?;
    let docker_build = a.bool("docker_build_cache", true)?;
    if !apt && !journal && !docker_images && !docker_build {
        return Err("至少选择一类清理目标".into());
    }

    let mut plan = Vec::new();
    let mut selected = Vec::new();
    if apt {
        plan.push("apt-get clean  # 只删 /var/cache/apt/archives 里的已下载 .deb".to_string());
        selected.push("APT 下载缓存");
    }
    if journal {
        plan.push("journalctl --vacuum-time=7d  # 保留最近 7 天系统日志".to_string());
        selected.push("7 天前系统日志");
    }
    if docker_images {
        plan.push("docker image prune -f  # 只删悬空镜像，不碰容器/卷/网络".to_string());
        selected.push("Docker 悬空镜像");
    }
    if docker_build {
        plan.push("docker builder prune -f --filter until=168h  # 只清 7 天前构建缓存".to_string());
        selected.push("Docker 构建缓存（7 天前）");
    }

    let text = format!(
        "将清理：{}。不删除用户文件、数据库、站点、容器、命名卷或网络；Docker 只清悬空镜像与 7 天前构建缓存。",
        selected.join("、")
    );
    if dry {
        return Ok(StepOutput {
            text,
            fields: BTreeMap::from([
                ("apt_cache".to_string(), apt.to_string()),
                ("journal".to_string(), journal.to_string()),
                ("docker_images".to_string(), docker_images.to_string()),
                ("docker_build_cache".to_string(), docker_build.to_string()),
                ("cleaned".to_string(), "false".to_string()),
            ]),
            plan,
        });
    }

    let mut done = Vec::new();
    let steps: Vec<(&str, &str, Vec<String>, u64)> = vec![
        ("apt_cache", "apt-get", vec!["clean".to_string()], 120),
        (
            "journal",
            "journalctl",
            vec!["--vacuum-time=7d".to_string()],
            120,
        ),
        (
            "docker_images",
            "docker",
            vec!["image".to_string(), "prune".to_string(), "-f".to_string()],
            300,
        ),
        (
            "docker_build_cache",
            "docker",
            vec![
                "builder".to_string(),
                "prune".to_string(),
                "-f".to_string(),
                "--filter".to_string(),
                "until=168h".to_string(),
            ],
            600,
        ),
    ];
    for (key, program, args, timeout) in steps {
        let enabled = match key {
            "apt_cache" => apt,
            "journal" => journal,
            "docker_images" => docker_images,
            _ => docker_build,
        };
        if !enabled {
            continue;
        }
        let out = run(runner, program, &args, timeout).await.map_err(|e| {
            format!(
                "清理 {key} 失败：{e}；已完成：{}。清理不可回滚，未继续执行后续类别",
                if done.is_empty() {
                    "无".to_string()
                } else {
                    done.join("、")
                }
            )
        })?;
        if !out.success() {
            return Err(format!(
                "清理 {key} 失败：{}；已完成：{}。清理不可回滚，未继续执行后续类别",
                truncate(&first_line(&out.stderr), 300),
                if done.is_empty() {
                    "无".to_string()
                } else {
                    done.join("、")
                }
            ));
        }
        done.push(key.to_string());
    }

    Ok(StepOutput {
        text: format!(
            "已清理：{}。未删除用户文件、数据库、站点、容器、命名卷或网络。",
            selected.join("、")
        ),
        fields: BTreeMap::from([
            ("apt_cache".to_string(), apt.to_string()),
            ("journal".to_string(), journal.to_string()),
            ("docker_images".to_string(), docker_images.to_string()),
            ("docker_build_cache".to_string(), docker_build.to_string()),
            ("cleaned".to_string(), "true".to_string()),
            ("categories".to_string(), done.join(",")),
        ]),
        plan: vec![],
    })
}

// ---------------- 工具函数 ----------------

async fn run(
    runner: &Arc<dyn CommandRunner>,
    program: &str,
    args: &[String],
    timeout_secs: u64,
) -> Result<CmdOutput, String> {
    runner
        .run(program, args, Duration::from_secs(timeout_secs))
        .await
        .map_err(|e| e.to_string())
}

fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").trim().to_string()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

pub fn human(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{bytes} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

// ---------------- M17-02 数据库写动作 ----------------

/// 备份根目录的缺省值。`db_dump` 落在 `<backup_dir>/<engine>/<file>`。
///
/// 任务书正文写 `<backup_dir>/db/<engine>/<file>`，但缺省值本身已经以
/// `/backups/db` 结尾，再拼一层 `db` 会变成 `.../backups/db/db/...`；
/// ADR-018 决策七与 M17-04 的固定目录都是 `<data_dir>/backups/db/<engine>`。
/// 这里按后者实现（见回复里的偏差说明）。
const DB_BACKUP_DIR: &str = "/var/lib/zaobot/backups/db";

/// PostgreSQL 分支的两句计划注释：参数被接受但无意义，不能让用户以为生效了。
const PG_NO_HOST_NOTE: &str = "-- PostgreSQL 没有 user@host，host 参数已忽略";
const PG_NO_CHARSET_NOTE: &str = "-- PostgreSQL 没有字符集概念，charset 参数已忽略";

fn db_engine(a: &Args<'_>) -> Result<DbEngine, String> {
    match a.req("engine")?.trim().to_ascii_lowercase().as_str() {
        "mysql" => Ok(DbEngine::MySql),
        "postgres" => Ok(DbEngine::Postgres),
        other => Err(format!(
            "参数 `engine` 只能是 mysql 或 postgres，收到 `{other}`"
        )),
    }
}

/// `connection` 的解析（M17-04）。
///
/// - `local`：本机默认（MySQL socket / PostgreSQL peer）
/// - 其它 id：交给注入的 `DbConnResolver`（server 查 `db_connections` 并解密）
///
/// 没有解析器时（单元测试）只有 `local` 可用；非 local 报明确错误，
/// 而不是静默连到本机。解析出的连接类型必须与动作的 `engine` 一致：
/// 「拿 PostgreSQL 连接去建 MySQL 库」是最容易犯又最难看懂的错误。
fn db_client_for(
    db_conns: Option<&Arc<dyn DbConnResolver>>,
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    engine: DbEngine,
) -> Result<DbClient, String> {
    let id = a.opt("connection").unwrap_or("local").trim();
    match db_conns {
        Some(resolver) => {
            let client = resolver.resolve(id, Some(engine))?;
            if client.engine() != engine {
                return Err(format!(
                    "参数 `connection`：连接 `{id}` 的引擎是 {}，与动作的 engine={} 不一致",
                    client.engine().as_str(),
                    engine.as_str()
                ));
            }
            Ok(client)
        }
        None if id == "local" => Ok(DbClient::local_default(runner.clone(), engine)),
        None => Err(format!(
            "参数 `connection`：当前执行环境只支持 local（本机 socket / peer），\
             收到 `{id}`；连接解析器未配置"
        )),
    }
}

fn db_name(a: &Args<'_>, engine: DbEngine) -> Result<DbName, String> {
    DbName::parse_for(engine, a.req("database")?.trim())
        .map_err(|e| format!("参数 `database`：{e}"))
}

fn db_user(a: &Args<'_>, engine: DbEngine) -> Result<DbUser, String> {
    DbUser::parse_for(engine, a.req("user")?.trim()).map_err(|e| format!("参数 `user`：{e}"))
}

/// `host` 是 MySQL 的 `user@host` 部分；PostgreSQL 没有这个概念。
/// PG 分支不解析它——参数被接受但完全忽略（计划里注明）。
fn db_host(a: &Args<'_>, engine: DbEngine) -> Result<GrantHost, String> {
    if engine == DbEngine::Postgres {
        return Ok(GrantHost::Localhost);
    }
    GrantHost::parse(a.opt("host").unwrap_or("localhost")).map_err(|e| format!("参数 `host`：{e}"))
}

/// 报告里怎么称呼一个用户：MySQL 要带 host，PostgreSQL 只有角色名。
fn db_user_target(engine: DbEngine, user: &DbUser, host: GrantHost) -> String {
    match engine {
        DbEngine::MySql => format!("{user}@{host}"),
        DbEngine::Postgres => user.to_string(),
    }
}

/// 用户类动作的预演计划。PG 分支多一行「host 已忽略」的说明；
/// MySQL 分支保持一行，与 M17-02 的计划逐字一致。
fn db_user_plan(engine: DbEngine, line: String) -> Vec<String> {
    let mut plan = vec![line];
    if engine == DbEngine::Postgres {
        plan.push(PG_NO_HOST_NOTE.to_string());
    }
    plan
}

fn db_secret(a: &Args<'_>) -> Result<Secret, String> {
    Secret::parse(a.req("password")?).map_err(|e| format!("参数 `password`：{e}"))
}

/// `select, insert`、`all` 这类写法。权限名全部映射到固定 SQL 关键字。
fn db_privileges(a: &Args<'_>) -> Result<Vec<Privilege>, String> {
    let raw = a.opt("privileges").unwrap_or("all");
    let mut privs = Vec::new();
    for part in raw
        .split([',', ' ', '\t', '\n'])
        .filter(|s| !s.trim().is_empty())
    {
        let priv_ = Privilege::parse(part).ok_or_else(|| {
            format!(
                "参数 `privileges` 里有未知权限 `{}`；可用：all、select、insert、update、delete、\
                 create、drop、index、alter、references",
                part.trim()
            )
        })?;
        if !privs.contains(&priv_) {
            privs.push(priv_);
        }
    }
    if privs.is_empty() {
        return Err("参数 `privileges` 不能为空".into());
    }
    if privs.contains(&Privilege::All) && privs.len() > 1 {
        return Err("参数 `privileges`：`all` 不能与其它权限并列".into());
    }
    Ok(privs)
}

fn db_charset<'a>(a: &'a Args<'_>) -> &'a str {
    a.opt("charset").unwrap_or("utf8mb4")
}

fn db_backup_dir(a: &Args<'_>) -> Result<AbsPath, String> {
    AbsPath::new(a.opt("backup_dir").unwrap_or(DB_BACKUP_DIR))
        .map_err(|e| format!("参数 `backup_dir`：{e}"))
}

/// `dump_file` 只能是裸文件名：不带 `/`、`\`、NUL，也不是 `.` / `..`。
/// 路径由动作拼出来，用户无法指定备份目录之外的位置。
fn db_backup_file_name(a: &Args<'_>) -> Result<String, String> {
    let raw = a.req("dump_file")?.trim();
    if raw.is_empty()
        || raw == "."
        || raw == ".."
        || raw.len() > 255
        || raw.contains('/')
        || raw.contains('\\')
        || raw.contains('\0')
    {
        return Err(format!(
            "`dump_file` 只能是文件名（不能包含 / 或 \\），收到 `{raw}`"
        ));
    }
    Ok(raw.to_string())
}

/// `(<备份目录>/<engine>, <备份目录>/<engine>/<file>)`。
fn db_backup_paths(
    a: &Args<'_>,
    engine: DbEngine,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    let base = db_backup_dir(a)?;
    let file = db_backup_file_name(a)?;
    let dir = std::path::Path::new(base.as_str()).join(engine.as_str());
    Ok((dir.clone(), dir.join(file)))
}

/// 备份目录权限。
///
/// - MySQL：0700。备份里可能带密码哈希与业务数据，不能沿用 /tmp 的 0777。
/// - PostgreSQL：0770。本地 peer 模式下 `pg_dump`/`pg_restore` 以 postgres
///   用户运行（`runuser -u postgres`），目录必须让它可写。组与属主的调整
///   在 server 启动时做（`routes_dbadmin::ensure_backup_dirs`）；动作只保证
///   模式位，真实权限由 M17-06 的 Docker 冒烟确认。
async fn ensure_db_backup_dir(dir: &std::path::Path, engine: DbEngine) -> Result<(), String> {
    let existed = tokio::fs::metadata(dir).await.is_ok();
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|e| format!("创建备份目录 {} 失败：{e}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let (dir_mode, parent_mode) = match engine {
            DbEngine::MySql => (0o700, 0o700),
            DbEngine::Postgres => (0o770, 0o770),
        };
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(dir_mode))
            .await
            .map_err(|e| format!("设置备份目录权限失败：{e}"))?;
        if !existed {
            if let Some(parent) = dir.parent() {
                // 只收紧/放开这次新建出来的父目录；已有的备份根不动。
                let _ = tokio::fs::set_permissions(
                    parent,
                    std::fs::Permissions::from_mode(parent_mode),
                )
                .await;
            }
        }
    }
    Ok(())
}

/// 每库保留的数据库备份份数（ADR-018 决策七）。每次成功导出后，
/// 同库超出的最旧备份会被删除。
const DB_BACKUP_KEEP: usize = 10;

/// 保留清理认哪些后缀。与 server 的备份清单同一规则：
/// MySQL 是 `.sql`（v1.0 未压缩），PostgreSQL 是 `pg_dump -Fc` 的 `.dump`。
fn db_backup_suffixes(engine: DbEngine) -> &'static [&'static str] {
    match engine {
        DbEngine::MySql => &[".sql"],
        DbEngine::Postgres => &[".dump"],
    }
}

/// `<database>-` 前缀 + 本引擎的合法后缀。只按名字筛选，不碰路径。
fn is_db_backup_name(name: &str, database: &str, engine: DbEngine) -> bool {
    let Some(rest) = name
        .strip_prefix(database)
        .and_then(|r| r.strip_prefix('-'))
    else {
        return false;
    };
    !rest.is_empty()
        && db_backup_suffixes(engine)
            .iter()
            .any(|suffix| rest.ends_with(suffix))
}

/// `db_dump` 成功后的保留清理（M17-06e）：同库只留最新 [`DB_BACKUP_KEEP`] 份。
///
/// 只看 `<backup_dir>/<engine>/` 下名字为 `<database>-` 前缀 + 引擎后缀的普通文件；
/// 目录、软链、其它库与其它引擎都不碰。当前这次导出的文件永远算最新，时钟回拨也
/// 不会删掉刚写出的备份。返回被删除的文件名；任何失败只 `warn!`，**不向上抛错**：
/// 导出已经成功，保留清理失败不应把它变成一次失败的执行。
async fn prune_db_backups(
    dir: &std::path::Path,
    database: &DbName,
    current: &std::path::Path,
    engine: DbEngine,
) -> Vec<String> {
    let mut rd = match tokio::fs::read_dir(dir).await {
        Ok(rd) => rd,
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "列出数据库备份目录失败，跳过保留清理");
            return Vec::new();
        }
    };

    let mut entries: Vec<(std::time::SystemTime, String, std::path::PathBuf)> = Vec::new();
    loop {
        let ent = match rd.next_entry().await {
            Ok(Some(ent)) => ent,
            Ok(None) => break,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), error = %e, "读取数据库备份目录失败，保留清理提前结束");
                break;
            }
        };
        let name = ent.file_name().to_string_lossy().to_string();
        if !is_db_backup_name(&name, database.as_str(), engine) {
            continue;
        }
        let meta = match ent.metadata().await {
            Ok(meta) => meta,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), file = %name, error = %e, "读取备份文件元数据失败，跳过");
                continue;
            }
        };
        // 只删普通文件：目录与符号链接一律不碰（DirEntry::metadata 不跟随软链）。
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        entries.push((mtime, name, ent.path()));
    }

    // 新的在前；mtime 相同（文件系统精度粗）时按文件名倒序——时间戳就在名字里。
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    // 刚写出的这份永远保留：即使宿主时钟回拨，也不能把本次导出删掉。
    if let Some(pos) = entries.iter().position(|(_, _, path)| path == current) {
        let now = entries.remove(pos);
        entries.insert(0, now);
    }

    let mut removed = Vec::new();
    for (_, name, path) in entries.into_iter().skip(DB_BACKUP_KEEP) {
        match tokio::fs::remove_file(&path).await {
            Ok(()) => removed.push(name),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "删除旧数据库备份失败");
            }
        }
    }
    removed
}

/// 写入前拒绝把 `mysqldump -r` 的目标交给软链或目录。
async fn check_dump_destination(path: &std::path::Path) -> Result<(), String> {
    if let Ok(meta) = tokio::fs::symlink_metadata(path).await {
        if meta.file_type().is_symlink() {
            return Err(format!("备份文件不能是符号链接：{}", path.display()));
        }
        if meta.is_dir() {
            return Err(format!("备份文件路径被目录占用：{}", path.display()));
        }
    }
    Ok(())
}

/// 恢复只读备份目录里的文件：basename 已经挡住穿越，canonicalize 再挡软链。
async fn existing_db_backup(
    dir: &std::path::Path,
    path: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let dir_real = tokio::fs::canonicalize(dir)
        .await
        .map_err(|e| format!("备份目录不可访问 {}：{e}", dir.display()))?;
    let file_real = tokio::fs::canonicalize(path)
        .await
        .map_err(|e| format!("备份文件不可读 {}：{e}", path.display()))?;
    if !file_real.starts_with(&dir_real) {
        return Err(format!(
            "备份文件必须直接位于 {} 下，收到 {}",
            dir_real.display(),
            path.display()
        ));
    }
    Ok(file_real)
}

async fn db_create(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let db = db_name(a, engine)?;
    let sql = create_database_statement(engine, &db, db_charset(a))
        .map_err(|e| format!("参数 `charset`：{e}"))?;
    // PostgreSQL 没有字符集概念：charset 被接受但不生效，计划里说清。
    let mut plan = vec![sql];
    if engine == DbEngine::Postgres {
        plan.push(PG_NO_CHARSET_NOTE.to_string());
    }

    if dry {
        return Ok(StepOutput {
            text: format!("将创建数据库 {db}"),
            fields: BTreeMap::from([
                ("database".to_string(), db.to_string()),
                ("engine".to_string(), engine.as_str().to_string()),
            ]),
            plan,
        });
    }
    client
        .create_database(&db, db_charset(a))
        .await
        .map_err(|e| format!("创建数据库 {db} 失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已创建数据库 {db}"),
        fields: BTreeMap::from([("database".to_string(), db.to_string())]),
        plan: vec![],
    })
}

async fn db_drop(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let db = db_name(a, engine)?;
    let sql = drop_database_statement(engine, &db);

    if dry {
        return Ok(StepOutput {
            text: format!("将删除数据库 {db}"),
            fields: BTreeMap::from([("database".to_string(), db.to_string())]),
            plan: vec![sql],
        });
    }
    client
        .drop_database(&db)
        .await
        .map_err(|e| format!("删除数据库 {db} 失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已删除数据库 {db}"),
        fields: BTreeMap::from([("database".to_string(), db.to_string())]),
        plan: vec![],
    })
}

async fn db_user_create(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let user = db_user(a, engine)?;
    let host = db_host(a, engine)?;
    // 预演也要校验口令：一个 7 位口令到真跑才报错，是最糟的体验。
    let password = db_secret(a)?;
    let plan = db_user_plan(engine, create_user_plan(engine, &user, host));
    let target = db_user_target(engine, &user, host);

    if dry {
        return Ok(StepOutput {
            text: format!("将创建用户 {target}"),
            fields: BTreeMap::from([
                ("user".to_string(), user.to_string()),
                ("host".to_string(), host.to_string()),
            ]),
            plan,
        });
    }
    client
        .create_user(&user, host, &password)
        .await
        .map_err(|e| format!("创建用户 {target} 失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已创建用户 {target}"),
        fields: BTreeMap::from([
            ("user".to_string(), user.to_string()),
            ("host".to_string(), host.to_string()),
        ]),
        plan: vec![],
    })
}

async fn db_user_password(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let user = db_user(a, engine)?;
    let host = db_host(a, engine)?;
    let password = db_secret(a)?;
    let plan = db_user_plan(engine, alter_password_plan(engine, &user, host));
    let target = db_user_target(engine, &user, host);

    if dry {
        return Ok(StepOutput {
            text: format!("将修改用户 {target} 的口令"),
            fields: BTreeMap::from([("user".to_string(), user.to_string())]),
            plan,
        });
    }
    client
        .set_password(&user, host, &password)
        .await
        .map_err(|e| format!("修改用户 {target} 的口令失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已修改用户 {target} 的口令"),
        fields: BTreeMap::from([("user".to_string(), user.to_string())]),
        plan: vec![],
    })
}

async fn db_user_drop(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let user = db_user(a, engine)?;
    let host = db_host(a, engine)?;
    let sql = drop_user_statement(engine, &user, host);
    let plan = db_user_plan(engine, sql);
    let target = db_user_target(engine, &user, host);

    if dry {
        return Ok(StepOutput {
            text: format!("将删除用户 {target}"),
            fields: BTreeMap::from([("user".to_string(), user.to_string())]),
            plan,
        });
    }
    client
        .drop_user(&user, host)
        .await
        .map_err(|e| format!("删除用户 {target} 失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已删除用户 {target}"),
        fields: BTreeMap::from([("user".to_string(), user.to_string())]),
        plan: vec![],
    })
}

async fn db_grant(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let user = db_user(a, engine)?;
    let host = db_host(a, engine)?;
    let db = db_name(a, engine)?;
    let privs = db_privileges(a)?;
    let sql = grant_statement(engine, &user, host, &db, &privs)
        .map_err(|e| format!("参数 `privileges`：{e}"))?;
    let plan = db_user_plan(engine, sql);
    let target = db_user_target(engine, &user, host);

    if dry {
        return Ok(StepOutput {
            text: format!("将授权 {target} 访问 {db}"),
            fields: BTreeMap::from([("database".to_string(), db.to_string())]),
            plan,
        });
    }
    client
        .grant(&user, host, &db, &privs)
        .await
        .map_err(|e| format!("授权 {target} 访问 {db} 失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已授权 {target} 访问 {db}"),
        fields: BTreeMap::from([("database".to_string(), db.to_string())]),
        plan: vec![],
    })
}

async fn db_revoke(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let user = db_user(a, engine)?;
    let host = db_host(a, engine)?;
    let db = db_name(a, engine)?;
    let privs = db_privileges(a)?;
    let sql = revoke_statement(engine, &user, host, &db, &privs)
        .map_err(|e| format!("参数 `privileges`：{e}"))?;
    let plan = db_user_plan(engine, sql);
    let target = db_user_target(engine, &user, host);

    if dry {
        return Ok(StepOutput {
            text: format!("将撤销 {target} 对 {db} 的权限"),
            fields: BTreeMap::from([("database".to_string(), db.to_string())]),
            plan,
        });
    }
    client
        .revoke(&user, host, &db, &privs)
        .await
        .map_err(|e| format!("撤销 {target} 对 {db} 的权限失败：{e}"))?;
    Ok(StepOutput {
        text: format!("已撤销 {target} 对 {db} 的权限"),
        fields: BTreeMap::from([("database".to_string(), db.to_string())]),
        plan: vec![],
    })
}

async fn db_dump(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let db = db_name(a, engine)?;
    let (dir, path) = db_backup_paths(a, engine)?;
    let line = dump_command_line(engine, &db, &path);

    if dry {
        return Ok(StepOutput {
            text: format!("将导出 {db} 到 {}", path.display()),
            fields: BTreeMap::from([
                ("database".to_string(), db.to_string()),
                ("path".to_string(), path.display().to_string()),
            ]),
            plan: vec![line],
        });
    }
    ensure_db_backup_dir(&dir, engine).await?;
    check_dump_destination(&path).await?;
    let bytes = client
        .dump(&db, &path)
        .await
        .map_err(|e| format!("导出 {db} 失败：{e}"))?;
    // M17-06e：导出成功后才清理旧备份。失败路径在上面已经 `?` 返回，不清理。
    let pruned = prune_db_backups(&dir, &db, &path, engine).await;
    let mut text = format!("已导出 {db} 到 {}（{}）", path.display(), human(bytes));
    let mut fields = BTreeMap::from([
        ("database".to_string(), db.to_string()),
        ("path".to_string(), path.display().to_string()),
    ]);
    if !pruned.is_empty() {
        text.push_str(&format!("，已清理 {} 份旧备份", pruned.len()));
        fields.insert("pruned".to_string(), pruned.len().to_string());
    }
    Ok(StepOutput {
        text,
        fields,
        plan: vec![],
    })
}

async fn db_restore(
    a: &Args<'_>,
    runner: &Arc<dyn CommandRunner>,
    dry: bool,
    db_conns: Option<&Arc<dyn DbConnResolver>>,
) -> Result<StepOutput, String> {
    let engine = db_engine(a)?;
    let client = db_client_for(db_conns, a, runner, engine)?;
    let db = db_name(a, engine)?;
    let (dir, path) = db_backup_paths(a, engine)?;
    // `clean` 只对 PostgreSQL 的 pg_restore 有意义。MySQL 恢复是把它当成
    // SQL 脚本回放，不存在「先删对象」的开关；明确拒绝而不是静默忽略。
    let clean = a.bool("clean", false)?;
    if clean && engine != DbEngine::Postgres {
        return Err("参数 `clean` 只对 PostgreSQL 有效：MySQL 的恢复不会先删除已有对象".into());
    }
    let line = restore_command_line(engine, &db, &path, clean);

    if dry {
        return Ok(StepOutput {
            text: format!("将从 {} 恢复 {db}", path.display()),
            fields: BTreeMap::from([
                ("database".to_string(), db.to_string()),
                ("path".to_string(), path.display().to_string()),
            ]),
            plan: vec![line],
        });
    }
    let src = existing_db_backup(&dir, &path).await?;
    client
        .restore(&db, &src, clean)
        .await
        .map_err(|e| format!("从 {} 恢复 {db} 失败：{e}", src.display()))?;
    Ok(StepOutput {
        text: format!("已从 {} 恢复 {db}", src.display()),
        fields: BTreeMap::from([("database".to_string(), db.to_string())]),
        plan: vec![],
    })
}

/// 只支持 `*` 与 `?` 的 glob。够用，且能被一行一行读完。
fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let n: Vec<char> = name.chars().collect();
    // dp[i][j] = pattern[..i] 能否匹配 name[..j]
    let mut dp = vec![vec![false; n.len() + 1]; p.len() + 1];
    dp[0][0] = true;
    for i in 1..=p.len() {
        if p[i - 1] == '*' {
            dp[i][0] = dp[i - 1][0];
        }
    }
    for i in 1..=p.len() {
        for j in 1..=n.len() {
            dp[i][j] = match p[i - 1] {
                '*' => dp[i - 1][j] || dp[i][j - 1],
                '?' => dp[i - 1][j - 1],
                c => dp[i - 1][j - 1] && c == n[j - 1],
            };
        }
    }
    dp[p.len()][n.len()]
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_dbadmin::{Credentials as DbCredentials, Endpoint as DbEndpoint};
    use zaobot_tools::MockRunner;

    fn args(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn strs(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn runner() -> Arc<MockRunner> {
        Arc::new(MockRunner::new())
    }

    /// Arc<MockRunner> → Arc<dyn CommandRunner>。
    /// 不能写 `as Arc<dyn _>`：`as` 只做原始类型转换，不触发 unsize coercion。
    fn dynr(r: Arc<MockRunner>) -> Arc<dyn CommandRunner> {
        r
    }

    fn dyn_runner() -> Arc<dyn CommandRunner> {
        Arc::new(MockRunner::new())
    }

    /// 有同名外部项目守卫的写动作在预演里会做一次只读查询：
    /// 这个替身回答「没有同名容器」，让预演走到命令行那一步。
    fn dryr() -> Arc<dyn CommandRunner> {
        Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")))
    }

    #[test]
    fn action_table_is_consistent() {
        // 磁盘管理 71→74、安全清理 +1、Nginx 卸载 +1、Nginx 版本切换 +1、
        // ADR-037 两个回滚动作 +2、C34-01 终止 SSH 会话 +1、ADR-043 PHP 扩展 +1、
        // 网络/数据卷创建 +2、fail2ban 放行列表 +1。
        assert_eq!(TABLE.len(), 84);
        for (name, write) in TABLE {
            let a = Action::parse(name).expect("表里的动作必须能解析");
            assert_eq!(a.is_write(), *write, "{name} 的读写标记不一致");
        }
        assert!(Action::parse("shell").is_none());
        assert!(!is_known_action("run_command"));
        assert!(Action::ProcessControl.is_write());
        assert!(action_requires_reauth("process_control"));
        assert!(action_requires_reauth("runtime_remove"));
        assert!(action_requires_reauth("nginx_version_switch"));
        assert!(action_requires_reauth("php_extension"));
    }

    #[test]
    fn human_sizes() {
        assert_eq!(human(512), "512 B");
        assert_eq!(human(2048), "2.0 KB");
        assert_eq!(human(5 * 1024 * 1024), "5.0 MB");
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("a-*.tar.gz", "a-20260101.tar.gz"));
        assert!(!glob_match("a-*.tar.gz", "b-20260101.tar.gz"));
        assert!(glob_match("db-????.sql", "db-2026.sql"));
        assert!(!glob_match("db-????.sql", "db-26.sql"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("exact", "exact"));
        assert!(!glob_match("exact", "exactly"));
    }

    #[test]
    fn args_type_errors_are_specific() {
        let m = args(&[("keep", "abc"), ("flag", "maybe")]);
        let a = Args::new(&m);
        assert!(a.int("keep", 7).unwrap_err().contains("整数"));
        assert!(a.bool("flag", false).unwrap_err().contains("布尔"));
        assert_eq!(a.int("missing", 7).unwrap(), 7);
        assert!(a.req("missing").is_err());
    }

    #[tokio::test]
    async fn dry_run_never_touches_system() {
        let m = args(&[("unit", "nginx.service")]);
        let r = runner();

        let out = Action::ServiceRestart
            .execute(&m, &dynr(r.clone()), true)
            .await
            .unwrap();
        assert_eq!(out.plan, vec!["systemctl restart nginx.service"]);
        assert!(r.calls().is_empty(), "预演不该起进程");

        let m2 = args(&[("path", "/tmp/zaobot-dry-mkdir")]);
        let r2 = runner();
        let out2 = Action::MkdirP
            .execute(&m2, &dynr(r2.clone()), true)
            .await
            .unwrap();
        assert!(out2.plan[0].starts_with("mkdir -p"));
        assert!(!std::path::Path::new("/tmp/zaobot-dry-mkdir").exists());
    }

    #[tokio::test]
    async fn service_restart_reports_result() {
        let r = Arc::new(
            MockRunner::new()
                .stub_args(
                    "systemctl",
                    &["show"],
                    CmdOutput::ok("LoadState=loaded\nActiveState=active\nUnitFileState=enabled\n"),
                )
                .stub_args("systemctl", &["restart"], CmdOutput::ok(""))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let m = args(&[("unit", "nginx.service")]);
        let out = Action::ServiceRestart
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["active"], "active");
        assert_eq!(out.fields["op"], "restart");
        let calls = r.calls();
        assert!(
            calls[0].starts_with("systemctl show nginx.service"),
            "{calls:?}"
        );
        assert_eq!(calls[1], "systemctl restart nginx.service");
        assert_eq!(calls[2], "systemctl is-active nginx.service");
    }

    #[tokio::test]
    async fn service_restart_rejects_bad_unit() {
        let r = runner();
        let m = args(&[("unit", "nginx; rm -rf /")]);
        let e = Action::ServiceRestart
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("非法字符"), "{e}");
        assert!(r.calls().is_empty());
    }

    // ---------------- M22-02：service_control 六个 op ----------------

    fn service_args(op: &str, unit: &str) -> BTreeMap<String, String> {
        let mut m = args(&[("unit", unit), ("op", op)]);
        if op == "enable" || op == "disable" {
            m.insert("confirm_unit".into(), unit.into());
        }
        m
    }

    #[tokio::test]
    async fn six_ops_plan_exactly_one_argv_and_zero_calls_in_dry_run() {
        for op in ["start", "stop", "restart", "reload", "enable", "disable"] {
            let r = runner();
            let m = service_args(op, "nginx.service");
            let out = Action::ServiceControl
                .execute(&m, &dynr(r.clone()), true)
                .await
                .unwrap_or_else(|e| panic!("{op} 预演失败：{e}"));
            assert_eq!(
                out.plan,
                vec![format!("systemctl {op} nginx.service")],
                "{op}"
            );
            assert_eq!(out.fields["unit"], "nginx.service");
            assert_eq!(out.fields["op"], op);
            assert!(
                r.calls().is_empty(),
                "{op} 预演不该调用任何 systemctl：{:?}",
                r.calls()
            );
        }
    }

    #[tokio::test]
    async fn service_control_rejects_unknown_op_and_bad_units_without_calls() {
        let r = runner();

        // 未知 op
        let m = args(&[("unit", "nginx.service"), ("op", "mask")]);
        let err = Action::ServiceControl
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("op"), "{err}");

        // 非 .service 后缀与注入
        for bad in [
            "nginx",
            "nginx.socket",
            "data.mount",
            "multi-user.target",
            "backup.timer",
            "session.scope",
            "nginx.service.service",
            "nginx; rm -rf /",
            "../etc/passwd.service",
            "-nginx.service",
        ] {
            for dry in [true, false] {
                let m = args(&[("unit", bad), ("op", "restart")]);
                let err = Action::ServiceControl
                    .execute(&m, &dynr(r.clone()), dry)
                    .await
                    .unwrap_err();
                assert!(
                    err.contains("单元名") || err.contains("只接受") || err.contains("非法字符"),
                    "{bad}（dry={dry}）：{err}"
                );
            }
        }

        assert!(r.calls().is_empty(), "校验失败绝不能调用 systemctl");
    }

    #[tokio::test]
    async fn protected_service_units_are_rejected_in_dry_and_real_with_zero_calls() {
        let r = runner();
        for unit in [
            "zaobot.service",
            "ssh.service",
            "sshd.service",
            "sshd@session-1.service",
            "ssh@0.service",
            "sshd@.service",
            "systemd-journald.service",
            "dbus.service",
            "NetworkManager.service",
            "firewalld.service",
            "ufw.service",
            "auditd.service",
            "getty@tty1.service",
            "serial-getty@ttyS0.service",
            "docker.service",
            "containerd.service",
            "podman.service",
            // .socket 变体先被 ServiceUnit 的「只接受 .service」挡住，
            // 也必须在任何 systemctl 之前拒绝。
            "ssh.socket",
            "docker.socket",
            "systemd-logind.socket",
        ] {
            for dry in [true, false] {
                let m = args(&[("unit", unit), ("op", "restart")]);
                let err = Action::ServiceControl
                    .execute(&m, &dynr(r.clone()), dry)
                    .await
                    .unwrap_err();
                assert!(!err.is_empty(), "{unit}");
            }
        }
        assert!(
            r.calls().is_empty(),
            "保护名单命中时绝不能调用 systemctl：{:?}",
            r.calls()
        );
    }

    #[tokio::test]
    async fn start_and_restart_wait_for_active() {
        for action in ["start", "restart"] {
            let r = Arc::new(
                MockRunner::new()
                    .stub_args(
                        "systemctl",
                        &["show"],
                        CmdOutput::ok("LoadState=loaded\nActiveState=inactive\n"),
                    )
                    .stub_args("systemctl", &[action], CmdOutput::ok(""))
                    .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
            );
            let m = service_args(action, "nginx.service");
            let out = Action::ServiceControl
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap();
            assert_eq!(out.fields["active"], "active", "{action}");
            let calls = r.calls();
            assert_eq!(calls[1], format!("systemctl {action} nginx.service"));
            assert!(
                calls
                    .iter()
                    .any(|c| c == "systemctl is-active nginx.service")
            );
        }
    }

    #[tokio::test]
    async fn stop_accepts_inactive_and_failed() {
        for state in ["inactive", "failed"] {
            let r = Arc::new(
                MockRunner::new()
                    .stub_args("systemctl", &["show"], CmdOutput::ok("LoadState=loaded\n"))
                    .stub_args("systemctl", &["stop"], CmdOutput::ok(""))
                    .stub_args(
                        "systemctl",
                        &["is-active"],
                        CmdOutput::ok(format!("{state}\n")),
                    ),
            );
            let m = service_args("stop", "nginx.service");
            let out = Action::ServiceControl
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap();
            assert_eq!(out.fields["active"], state);
            assert_eq!(r.calls()[1], "systemctl stop nginx.service");
        }
    }

    #[tokio::test]
    async fn reload_requires_active_before_running_it() {
        let r = Arc::new(MockRunner::new().stub_args(
            "systemctl",
            &["show"],
            CmdOutput::ok("LoadState=loaded\nActiveState=inactive\n"),
        ));
        let m = service_args("reload", "nginx.service");
        let err = Action::ServiceControl
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("reload 不适用"), "{err}");
        assert_eq!(r.calls().len(), 1, "只做一次 show 预检");

        let r = Arc::new(
            MockRunner::new()
                .stub_args(
                    "systemctl",
                    &["show"],
                    CmdOutput::ok("LoadState=loaded\nActiveState=active\n"),
                )
                .stub_args("systemctl", &["reload"], CmdOutput::ok(""))
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let out = Action::ServiceControl
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["active"], "active");
        assert_eq!(r.calls()[1], "systemctl reload nginx.service");
    }

    #[tokio::test]
    async fn enable_and_disable_need_matching_confirm_unit() {
        for op in ["enable", "disable"] {
            let r = runner();
            let m = args(&[
                ("unit", "nginx.service"),
                ("op", op),
                ("confirm_unit", "nginx"),
            ]);
            let err = Action::ServiceControl
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(err.contains("确认名称"), "{op}: {err}");
            assert!(r.calls().is_empty(), "{op} 确认不符不能起进程");

            let expected = if op == "enable" {
                "enabled"
            } else {
                "disabled"
            };
            let r = Arc::new(
                MockRunner::new()
                    .stub_args("systemctl", &["show"], CmdOutput::ok("LoadState=loaded\n"))
                    .stub_args("systemctl", &[op], CmdOutput::ok(""))
                    .stub_args(
                        "systemctl",
                        &["is-enabled"],
                        CmdOutput::ok(format!("{expected}\n")),
                    ),
            );
            let m = service_args(op, "nginx.service");
            let out = Action::ServiceControl
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap();
            assert_eq!(out.fields["enabled"], expected);
            assert_eq!(r.calls()[1], format!("systemctl {op} nginx.service"));
        }
    }

    #[tokio::test]
    async fn not_found_fails_before_the_write_command() {
        let r = Arc::new(MockRunner::new().stub_args(
            "systemctl",
            &["show"],
            CmdOutput::ok("LoadState=not-found\n"),
        ));
        let m = service_args("start", "ghost.service");
        let err = Action::ServiceControl
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("不存在"), "{err}");
        assert_eq!(r.calls().len(), 1);
        assert!(r.calls()[0].starts_with("systemctl show ghost.service"));
    }

    #[tokio::test]
    async fn write_failure_reports_first_stderr_line_and_reads_state_once() {
        let r = Arc::new(MockRunner::new().stub_seq(
            "systemctl",
            vec![
                CmdOutput::ok("LoadState=loaded\nActiveState=active\n"),
                CmdOutput::fail(1, "Job for nginx.service failed\nsee journal for details"),
                CmdOutput::ok("ActiveState=failed\nUnitFileState=enabled\n"),
            ],
        ));
        let m = service_args("restart", "nginx.service");
        let err = Action::ServiceControl
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("Job for nginx.service failed"), "{err}");
        assert!(!err.contains("see journal"), "只取 stderr 首行：{err}");
        assert!(err.contains("ActiveState=failed"), "{err}");
        let calls = r.calls();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert_eq!(calls[1], "systemctl restart nginx.service");
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.starts_with("systemctl show nginx.service"))
                .count(),
            2,
            "失败后只允许一次只读状态查询：{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.contains("sh -c")));
    }

    #[tokio::test]
    async fn file_stat_missing_is_not_an_error() {
        let m = args(&[("path", "/tmp/zaobot-definitely-missing-file-zzz")]);
        let out = Action::FileStat
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(out.fields["exists"], "false");
    }

    #[tokio::test]
    async fn require_path_accepts_existing_dir() {
        let m = args(&[("path", "/tmp")]);
        let out = Action::RequirePath
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(out.fields["exists"], "true");
        assert_eq!(out.fields["kind"], "dir");
        assert!(out.text.contains("/tmp"), "{}", out.text);
    }

    #[tokio::test]
    async fn require_path_fails_when_missing() {
        let missing = "/tmp/zaobot-definitely-missing-require-zzz";
        let m = args(&[("path", missing)]);
        let e = Action::RequirePath
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        // 报错要能直接照做：带完整路径，别只说「不存在」
        assert!(e.contains(missing), "{e}");
        // 这里原先断言消息里带「域名」——那是条串场提示（「删除站点前请确认
        // 域名没写错」），会把备份校验失败的人引到删站上去。断言消息只说事实，
        // 上下文交给剧本的 step.name。中性性由 `require_path_missing_message_is_neutral`
        // 正面钉住。
        assert!(!e.contains("删除站点"), "{e}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn require_path_sees_symlinks_without_following_them() {
        let dir = std::env::temp_dir().join(format!("zaobot-reqpath-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.conf");
        std::fs::write(&real, b"server {}").unwrap();
        let live = dir.join("live.conf");
        let dangling = dir.join("dangling.conf");
        std::os::unix::fs::symlink(&real, &live).unwrap();
        // 指向一个不存在的目标：这条链接本身确实在磁盘上
        std::os::unix::fs::symlink(dir.join("gone.conf"), &dangling).unwrap();

        let out = Action::RequirePath
            .execute(
                &args(&[("path", live.to_str().unwrap())]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            out.fields["kind"], "symlink",
            "软链不能被解析成它指向的文件"
        );

        // metadata() 对断链会 ENOENT；symlink_metadata() 仍看得到这条链接
        let out = Action::RequirePath
            .execute(
                &args(&[("path", dangling.to_str().unwrap())]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["kind"], "symlink", "断链软链也必须算「存在」");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn require_path_rejects_traversal() {
        let m = args(&[("path", "/tmp/../etc/nginx")]);
        let e = Action::RequirePath
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains(".."), "{e}");
    }

    // ---------------- require_path 的 expect 断言 ----------------

    /// 每个用例一个独立目录。`cargo test` 默认多线程，共用路径会互相删。
    #[cfg(unix)]
    fn expect_fixture(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("zaobot-expect-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn require_path_expect_absent() {
        let dir = expect_fixture("absent");
        let gone = dir.join("gone.conf");
        let p = gone.to_str().unwrap();

        let out = Action::RequirePath
            .execute(
                &args(&[("path", p), ("expect", "absent")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["exists"], "false");
        assert_eq!(
            out.fields["kind"], "missing",
            "没有实体时不该编一个类型出来"
        );
        assert_eq!(out.fields["expect"], "absent");

        // 存在就失败。这是 verify 步骤的意义：残留必须报错，不能显示成 ok。
        std::fs::write(&gone, b"server {}").unwrap();
        let e = Action::RequirePath
            .execute(
                &args(&[("path", p), ("expect", "absent")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("仍然存在"), "{e}");
        assert!(e.contains("当前是 file"), "要说明当前是什么类型：{e}");
        // 「删除没有生效」是给删站的 verify 写的。导入剧本用 `absent` 查
        // 「目标不能已存在」，带这句话会让用户以为自己在删东西。
        assert!(!e.contains("删除"), "消息不该假设调用者是在删：{e}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn require_path_expect_symlink() {
        let dir = expect_fixture("symlink");
        let real = dir.join("real.conf");
        std::fs::write(&real, b"server {}").unwrap();
        let link = dir.join("live.conf");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        let out = Action::RequirePath
            .execute(
                &args(&[("path", link.to_str().unwrap()), ("expect", "symlink")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["kind"], "symlink");
        assert_eq!(out.fields["expect"], "symlink");

        // 普通文件不是软链。删站剧本最怕这种：手工放进 sites-enabled 的文件，
        // 被 unlink 删掉之后回滚只会造出一条链接——类型被换掉。
        let e = Action::RequirePath
            .execute(
                &args(&[("path", real.to_str().unwrap()), ("expect", "symlink")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不是软链"), "{e}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn require_path_expect_file_and_dir() {
        let dir = std::env::temp_dir().join(format!("zaobot-expect-{}-type", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.conf");
        std::fs::write(&file, b"x").unwrap();
        let d = dir.to_str().unwrap();
        let f = file.to_str().unwrap();

        let out = Action::RequirePath
            .execute(
                &args(&[("path", f), ("expect", "file")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["kind"], "file");

        let e = Action::RequirePath
            .execute(
                &args(&[("path", d), ("expect", "file")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不是文件"), "{e}");

        let out = Action::RequirePath
            .execute(
                &args(&[("path", d), ("expect", "dir")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["kind"], "dir");

        let e = Action::RequirePath
            .execute(
                &args(&[("path", f), ("expect", "dir")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不是目录"), "{e}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 备份剧本的 `verify` 就靠这条活着：产物不存在时必须报错。
    ///
    /// 对照 `file_stat_missing_is_not_an_error`——同样的路径交给 file_stat 会返回
    /// `Ok(exists=false)`，步骤显示 ok，「备份失败」看起来和「备份成功」一模一样。
    #[tokio::test]
    async fn require_path_expect_file_fails_when_missing() {
        let missing = "/tmp/zaobot-definitely-missing-archive-zzz.tar.gz";
        let e = Action::RequirePath
            .execute(
                &args(&[("path", missing), ("expect", "file")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains(missing), "报错要带完整路径：{e}");
        assert!(e.contains("不存在"), "{e}");
        assert!(e.contains("期望是文件"), "要说清断言的是什么类型：{e}");
    }

    #[tokio::test]
    async fn require_path_rejects_unknown_expect() {
        // `exist` 少个 s。写错参数不能静默退化成 exists——
        // 那会让「断言这是软链」变成「有东西就行」。
        let e = Action::RequirePath
            .execute(
                &args(&[("path", "/tmp"), ("expect", "exist")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("`exist`"), "{e}");
        for v in ["exists", "absent", "symlink", "file", "dir"] {
            assert!(e.contains(v), "错误消息要列出合法取值 `{v}`：{e}");
        }
    }

    /// 回归：不传 expect 与显式 `exists` 必须完全一致。老剧本都没写这个参数。
    #[tokio::test]
    async fn require_path_defaults_to_exists() {
        let implicit = Action::RequirePath
            .execute(&args(&[("path", "/tmp")]), &dyn_runner(), false)
            .await
            .unwrap();
        let explicit = Action::RequirePath
            .execute(
                &args(&[("path", "/tmp"), ("expect", "exists")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(implicit.text, explicit.text);
        assert_eq!(implicit.fields, explicit.fields);
        assert_eq!(implicit.fields["expect"], "exists");
    }

    // ---------------- require_path 的 origin：预演时「结果」类断言推迟 ----------------
    //
    // 回归背景：预演里 tar_gz / symlink 只出计划、不落盘，verify 却去断言产物，
    // 必然失败——proposer「预演过了才建提案」那条链路因此整条堵死。
    // 前提类断言（origin: input）不享受这个待遇，预演照样真查。

    #[tokio::test]
    async fn require_path_output_origin_defers_assertion_in_dry_run() {
        let missing = "/tmp/zaobot-definitely-missing-dry-output-zzz.tar.gz";
        let out = Action::RequirePath
            .execute(
                &args(&[("path", missing), ("expect", "file"), ("origin", "output")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert!(out.text.contains("预演"), "{}", out.text);
        assert!(
            out.text.contains("留到真跑"),
            "报告里要写明这里没验：{}",
            out.text
        );
        assert!(out.text.contains(missing), "{}", out.text);
        assert_eq!(out.fields["deferred"], "true");
        assert_eq!(
            out.fields["verified"], "false",
            "预演没验就是没验，不能标成验过"
        );
        assert_eq!(out.fields["origin"], "output");
    }

    /// 预演能跳过，真跑不能。跳过一旦泄漏到真跑，`verify` 就回到了 file_stat 那种
    /// 「永远是 ok」的假断言，备份失败也会显示成功。
    #[tokio::test]
    async fn require_path_output_origin_still_asserts_on_real_run() {
        let missing = "/tmp/zaobot-definitely-missing-real-output-zzz.tar.gz";
        let e = Action::RequirePath
            .execute(
                &args(&[("path", missing), ("expect", "file"), ("origin", "output")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains(missing), "{e}");
        assert!(e.contains("不存在"), "{e}");
    }

    /// 产物碰巧已经在了（上一轮遗留同名文件）：预演也不该因此出错——
    /// 跳过断言是「不查」，不是「要求不存在」。
    #[tokio::test]
    async fn require_path_output_origin_tolerates_existing_path_in_dry_run() {
        let out = Action::RequirePath
            .execute(
                &args(&[("path", "/tmp"), ("expect", "dir"), ("origin", "output")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.fields["deferred"], "true",
            "预演一律不查盘，不吃「这次碰巧在」"
        );
        assert!(out.text.contains("预演"), "{}", out.text);
    }

    /// 回归保护：前提不因预演而放松。删站前域名写错，预演阶段就该失败。
    #[tokio::test]
    async fn require_path_input_origin_still_asserts_in_dry_run() {
        let missing = "/tmp/zaobot-definitely-missing-input-zzz.conf";
        let e = Action::RequirePath
            .execute(
                &args(&[("path", missing), ("origin", "input")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(e.contains(missing), "{e}");
        assert!(e.contains("不存在"), "{e}");
    }

    /// 写错 `origin` 不能静默退化成默认值：那会把「本剧本的产物」当成前提，
    /// 让预演在一个必然失败的点上失败——正是这次要修的问题本身。
    #[tokio::test]
    async fn require_path_rejects_unknown_origin() {
        let e = Action::RequirePath
            .execute(
                &args(&[("path", "/tmp"), ("origin", "out")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("`out`"), "{e}");
        assert!(
            e.contains("input") && e.contains("output"),
            "错误消息要列出合法取值：{e}"
        );
    }

    /// 回归：不传 origin 与显式 `input` 完全一致，且预演照样查盘。
    #[tokio::test]
    async fn require_path_defaults_to_input_origin() {
        let implicit = Action::RequirePath
            .execute(&args(&[("path", "/tmp")]), &dyn_runner(), true)
            .await
            .unwrap();
        let explicit = Action::RequirePath
            .execute(
                &args(&[("path", "/tmp"), ("origin", "input")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(implicit.text, explicit.text);
        assert_eq!(implicit.fields, explicit.fields);
        assert!(
            !implicit.fields.contains_key("deferred"),
            "默认不许走推迟分支"
        );

        // 不传 origin 的缺失路径，预演也要失败
        let e = Action::RequirePath
            .execute(
                &args(&[("path", "/tmp/zaobot-definitely-missing-default-zzz.conf")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不存在"), "{e}");
    }

    // ---------------- file_copy：读任意位置、写白名单 ----------------
    //
    // 这组用例的边界不是「复制能不能成功」，而是「什么时候必须不复制」：
    // 目标已存在、源不是普通文件、源太大。每一条失败都要在磁盘上留不下痕迹。

    /// 一个用例一个目录。`cargo test` 默认多线程，共用路径会互相删。
    fn copy_fixture(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("zaobot-copy-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn file_copy_copies_content_and_sets_mode() {
        let dir = copy_fixture("plain");
        let src = dir.join("host.conf");
        let dst = dir.join("zaobot.conf");
        std::fs::write(&src, b"server { server_name foo.com; }\n").unwrap();

        let out = Action::FileCopy
            .execute(
                &args(&[
                    ("from", src.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                    ("mode", "0644"),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();

        assert_eq!(
            std::fs::read(&dst).unwrap(),
            b"server { server_name foo.com; }\n",
            "内容要一字不差地搬过来"
        );
        assert_eq!(out.fields["path"], dst.to_str().unwrap(), "守门看的是 to");
        assert_eq!(out.fields["src"], src.to_str().unwrap());
        assert_eq!(out.fields["header"], "false");
        // 临时文件必须清干净：sites-available 里残留一个 .zaobot-tmp，
        // 下次扫描会把它当成一个坏掉的站
        assert!(!dir.join("zaobot.conf.zaobot-tmp").exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dst).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// header 拼接：末尾一定要有换行。
    ///
    /// 不补的话 `# 由 ZaoBot 生成：...` 会和源文件的 `server {` 粘成一行，
    /// 整行被注释掉——产物是坏配置，而且从字节数和存在性上都看不出来。
    #[tokio::test]
    async fn file_copy_header_never_glues_onto_the_first_line() {
        let dir = copy_fixture("header");
        let src = dir.join("host.conf");
        let dst = dir.join("zaobot.conf");
        std::fs::write(&src, b"server {\n    listen 80;\n}\n").unwrap();

        // 末尾故意不带换行：`header: |-` 或单行写法渲染出来就是这样
        let header = "# 由 ZaoBot 生成：导入于 2026-11-18";
        Action::FileCopy
            .execute(
                &args(&[
                    ("from", src.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                    ("header", header),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();

        let got = std::fs::read_to_string(&dst).unwrap();
        assert_eq!(
            got, "# 由 ZaoBot 生成：导入于 2026-11-18\nserver {\n    listen 80;\n}\n",
            "header 与正文之间恰好一个换行"
        );
        assert!(
            !got.contains("2026-11-18server"),
            "header 末行和正文粘在一起了：{got}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// ADR-011 决策六：新建和导入是两个语义。覆盖会让用户以为在「刷新」，
    /// 实际丢掉 ZaoBot 里可能有的人工改动。
    #[tokio::test]
    async fn file_copy_refuses_to_overwrite() {
        let dir = copy_fixture("exists");
        let src = dir.join("host.conf");
        let dst = dir.join("zaobot.conf");
        std::fs::write(&src, b"server {}\n").unwrap();
        std::fs::write(&dst, "# ZaoBot 里人工改过的配置\n".as_bytes()).unwrap();

        let e = Action::FileCopy
            .execute(
                &args(&[
                    ("from", src.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();

        assert!(e.contains("已存在"), "{e}");
        assert!(e.contains("不覆盖"), "要说明为什么不覆盖：{e}");
        assert!(e.contains(dst.to_str().unwrap()), "报错要带完整路径：{e}");
        assert_eq!(
            std::fs::read(&dst).unwrap(),
            "# ZaoBot 里人工改过的配置\n".as_bytes(),
            "拒绝之后原文件必须一字不动"
        );
        assert!(!dir.join("zaobot.conf.zaobot-tmp").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_copy_requires_a_real_source_file() {
        let dir = copy_fixture("nosrc");
        let dst = dir.join("zaobot.conf");

        // 源不存在
        let missing = dir.join("gone.conf");
        let e = Action::FileCopy
            .execute(
                &args(&[
                    ("from", missing.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("源文件不可访问"), "{e}");
        assert!(e.contains(missing.to_str().unwrap()), "{e}");

        // 源是目录：导入只搬配置文件
        let e = Action::FileCopy
            .execute(
                &args(&[
                    ("from", dir.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不是普通文件"), "{e}");
        assert!(!dst.exists(), "失败不该在目标位置留下任何东西");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **导入最常见的源形状：软链。**
    ///
    /// 宿主 `sites-enabled/foo.conf` 通常是 `sites-available/foo.conf` 的软链。
    /// `file_copy` 用 `metadata`（跟随）所以能读到内容；但 `site_import` 的
    /// `check_source` 用的是 `require_path`（`symlink_metadata`，不跟随），
    /// 写 `expect: file` 会把软链判成 `symlink` 而拒掉——把最常见的导入源挡在门外。
    ///
    /// 所以剧本第一步用 `expect: exists`。这条测试同时钉住两件事：
    /// 软链能复制、且复制的是内容不是链接本身。
    #[cfg(unix)]
    #[tokio::test]
    async fn file_copy_follows_a_symlinked_source() {
        let dir = copy_fixture("symsrc");
        let real = dir.join("real.conf");
        std::fs::write(&real, b"server { listen 80; }\n").unwrap();
        let link = dir.join("link.conf");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let dst = dir.join("zaobot.conf");

        let out = Action::FileCopy
            .execute(
                &args(&[
                    ("from", link.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();

        assert!(out.text.contains("将复制") || out.text.contains("已复制") || !out.text.is_empty());
        let copied = std::fs::read_to_string(&dst).unwrap();
        assert_eq!(copied, "server { listen 80; }\n", "复制的是内容，不是链接");
        assert!(
            !std::fs::symlink_metadata(&dst)
                .unwrap()
                .file_type()
                .is_symlink(),
            "目标必须是普通文件，不能是链接（否则源一删站点就没了）"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 预演只出计划。父目录故意不存在：上一步的 mkdir_p 在预演里只出了计划，
    /// 拿它没建出来的目录当成「真跑会失败」的理由，会把整个剧本的预演堵死。
    #[tokio::test]
    async fn file_copy_dry_run_plans_without_touching_disk() {
        let dir = copy_fixture("dry");
        let src = dir.join("host.conf");
        std::fs::write(&src, vec![b'x'; 100]).unwrap();
        let dst = dir.join("sub").join("zaobot.conf");

        let out = Action::FileCopy
            .execute(
                &args(&[
                    ("from", src.to_str().unwrap()),
                    ("to", dst.to_str().unwrap()),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();

        assert!(!dst.exists(), "预演不能落盘");
        assert_eq!(out.plan.len(), 1);
        let plan = &out.plan[0];
        assert!(plan.starts_with("copy "), "{plan}");
        assert!(plan.contains(" -> "), "{plan}");
        assert!(plan.contains("(100 bytes)"), "预演要报出真实字节数：{plan}");
        assert_eq!(out.fields["bytes"], "100");
        assert!(out.text.contains("100"), "{}", out.text);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tar_requires_existing_src_and_parent() {
        let r = dyn_runner();

        let missing = args(&[
            ("src", "/tmp/zaobot-no-such-dir"),
            ("dest", "/tmp/x.tar.gz"),
        ]);
        assert!(Action::TarGz.execute(&missing, &r, false).await.is_err());

        let no_parent = args(&[("src", "/tmp"), ("dest", "/tmp/no-such-sub/x.tar.gz")]);

        // 预演允许目标目录不存在：上一步的 mkdir_p 只是出了计划
        let planned = Action::TarGz.execute(&no_parent, &r, true).await.unwrap();
        assert!(planned.plan[0].starts_with("tar -czf"));

        // 真跑就必须拒绝，不能等 tar 自己报错
        let e = Action::TarGz
            .execute(&no_parent, &r, false)
            .await
            .unwrap_err();
        assert!(e.contains("目标目录不存在"), "{e}");
    }

    #[tokio::test]
    async fn prune_refuses_whole_directory_pattern() {
        let r = dyn_runner();
        let m = args(&[("dir", "/tmp"), ("pattern", "*"), ("keep", "3")]);
        let e = Action::PruneFiles.execute(&m, &r, true).await.unwrap_err();
        assert!(e.contains("全是通配符"), "{e}");
    }

    #[tokio::test]
    async fn prune_keeps_newest_and_plans_in_dry_mode() {
        let dir = std::env::temp_dir().join(format!("zaobot-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5 {
            let p = dir.join(format!("bk-{i}.tar.gz"));
            std::fs::write(&p, vec![0u8; 10 * (i + 1)]).unwrap();
            // 让 mtime 有明确先后
            let t =
                std::time::SystemTime::now() - std::time::Duration::from_secs((5 - i) as u64 * 60);
            filetime_set(&p, t);
        }

        let r = dyn_runner();
        let m = args(&[
            ("dir", dir.to_str().unwrap()),
            ("pattern", "bk-*.tar.gz"),
            ("keep", "2"),
        ]);

        let dry = Action::PruneFiles.execute(&m, &r, true).await.unwrap();
        assert_eq!(dry.fields["removed"], "3");
        assert_eq!(dry.plan.len(), 3, "预演要列出每条 rm");
        assert_eq!(
            std::fs::read_dir(&dir).unwrap().count(),
            5,
            "预演不能删文件"
        );

        let real = Action::PruneFiles.execute(&m, &r, false).await.unwrap();
        assert_eq!(real.fields["removed"], "3");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);

        // 留下的是最新的两个
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        left.sort();
        assert_eq!(left, vec!["bk-3.tar.gz", "bk-4.tar.gz"]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn filetime_set(path: &std::path::Path, t: std::time::SystemTime) {
        // 不引 filetime crate：用 std 的 set_times（Rust 1.75+）
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(t).unwrap();
    }

    // ---------------- nginx_reload / nginx_test ----------------

    /// 按调用顺序回放的替身。
    ///
    /// `MockRunner` 只按**程序名**匹配（`runner.rs` 里是
    /// `find(|(p, _)| p == program)`，取第一个命中的桩），而 `nginx_reload`
    /// 要连着调两次 `systemctl`：`reload` 与 `is-active`。同一个程序名给不出
    /// 两种结果，所以这里按顺序取。
    struct SeqRunner {
        script: std::sync::Mutex<std::collections::VecDeque<CmdOutput>>,
        calls: std::sync::Mutex<Vec<String>>,
    }

    impl SeqRunner {
        fn new(outs: Vec<CmdOutput>) -> Self {
            Self {
                script: std::sync::Mutex::new(outs.into()),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for SeqRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.calls
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(format!("{program} {}", args.join(" ")));
            self.script
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .ok_or_else(|| {
                    zaobot_tools::ToolError::Unavailable("测试没给这次调用准备输出".into())
                })
        }
    }

    fn seq(outs: Vec<CmdOutput>) -> Arc<SeqRunner> {
        Arc::new(SeqRunner::new(outs))
    }

    fn seqr(r: Arc<SeqRunner>) -> Arc<dyn CommandRunner> {
        r
    }

    #[tokio::test]
    async fn nginx_reload_ok_reports_unit() {
        let r = seq(vec![CmdOutput::ok(""), CmdOutput::ok("active\n")]);
        let out = Action::NginxReload
            .execute(&args(&[]), &seqr(r.clone()), false)
            .await
            .unwrap();
        assert!(out.text.contains("nginx"), "{}", out.text);
        assert_eq!(out.fields["active"], "active");
        assert_eq!(
            r.calls(),
            vec!["systemctl reload nginx", "systemctl is-active nginx"]
        );
    }

    #[tokio::test]
    async fn nginx_reload_fails_when_unit_did_not_survive() {
        // reload 返回 0，is-active 返回 3 并打出 failed：正是「命令成功但服务挂了」
        let r = seq(vec![
            CmdOutput::ok(""),
            CmdOutput {
                code: 3,
                stdout: "failed\n".into(),
                stderr: String::new(),
            },
        ]);
        let e = Action::NginxReload
            .execute(&args(&[("unit", "openresty")]), &seqr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("立刻检查"), "{e}");
        assert!(e.contains("failed"), "{e}");
        assert!(e.contains("journalctl -u openresty -n 50"), "{e}");
        // 真的去问了 is-active，而不是只看 reload 的退出码
        assert_eq!(r.calls().len(), 2);
    }

    #[tokio::test]
    async fn nginx_reload_explains_missing_exec_reload() {
        let r = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "Job type reload is not applicable for unit nginx.service.\n",
            ),
        ));
        let e = Action::NginxReload
            .execute(&args(&[]), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("不支持平滑重载"), "{e}");
        assert_eq!(r.calls().len(), 1, "reload 没成功，不该再去问 is-active");
    }

    #[tokio::test]
    async fn nginx_reload_explains_missing_unit() {
        let r = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "Failed to reload nginx.service: Unit nginx.service not found.\n",
            ),
        ));
        let e = Action::NginxReload
            .execute(&args(&[]), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("不存在"), "{e}");
        assert!(e.contains("systemd"), "要说明可能不是 systemd 管的：{e}");
    }

    /// 两类线索挤在同一段 stderr 里时，先判 `not applicable`：
    /// 「存在但不支持 reload」不能被误报成「单元不存在」。
    #[tokio::test]
    async fn nginx_reload_prefers_not_applicable_over_not_found() {
        let r = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "Failed to reload nginx.service: job type reload is not applicable, and unit file not found in search path.\n",
            ),
        ));
        let e = Action::NginxReload
            .execute(&args(&[]), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("不支持平滑重载"), "{e}");
        assert!(!e.contains("不存在"), "不该报成单元缺失：{e}");
    }

    #[tokio::test]
    async fn nginx_reload_explains_permission_denied() {
        let r = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(1, "Failed to reload nginx.service: Access denied\n"),
        ));
        let e = Action::NginxReload
            .execute(&args(&[]), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("权限不足"), "{e}");
        assert!(e.contains("root"), "{e}");
    }

    #[tokio::test]
    async fn nginx_reload_dry_run_plans_and_never_probes() {
        let r = runner();
        let out = Action::NginxReload
            .execute(&args(&[("unit", "openresty")]), &dynr(r.clone()), true)
            .await
            .unwrap();
        assert_eq!(out.plan, vec!["systemctl reload openresty"]);
        assert_eq!(out.fields["unit"], "openresty");
        assert!(
            r.calls().is_empty(),
            "预演里 reload 没发生，is-active 只会读到旧状态：{:?}",
            r.calls()
        );
    }

    #[tokio::test]
    async fn nginx_reload_rejects_bad_unit() {
        let r = runner();
        let e = Action::NginxReload
            .execute(
                &args(&[("unit", "nginx; rm -rf /")]),
                &dynr(r.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("非法字符"), "{e}");
        assert!(r.calls().is_empty());
    }

    /// 普通用户跑 `nginx -t` 时 stderr 里既有 Permission denied 又有
    /// `configuration file ... test failed`。先判通用失败会把真正原因吞掉。
    #[tokio::test]
    async fn nginx_test_reports_permission_problem_before_syntax() {
        let r = Arc::new(MockRunner::new().stub(
            "nginx",
            CmdOutput::fail(
                1,
                "[emerg] open() \"/www/server/nginx/logs/nginx.pid\" failed (13: Permission denied)\n\
                 nginx: configuration file /www/server/nginx/conf/nginx.conf test failed\n",
            ),
        ));
        let e = Action::NginxTest
            .execute(&args(&[]), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("没有权限读取 nginx 的运行时文件"), "{e}");
        assert!(e.contains("root"), "{e}");
        assert!(!e.contains("配置校验失败"), "别报成语法错误：{e}");
    }

    // ---------------- 内置剧本的整体预演 ----------------
    //
    // 三个剧本的最后一步都断言「本剧本自己造的东西」。漏一个 `origin: output`，
    // 预演就卡在 verify 上——而 propose 的规则是「预演不过就不建提案」，
    // 「Agent 提议备份 / 建站 / 删站」整条链路当场断掉。
    // backup_dir 有 propose 的测试兜着，另外两个没有，所以这里按真实 YAML
    // 整体预演一遍：改剧本时忘了标 origin，这里是唯一会叫的地方。

    fn preview_engine() -> crate::Engine {
        // du/nginx 是预演里唯一还会真调的两条命令（读动作），其余写动作都只出计划
        crate::Engine::new(dynr(Arc::new(
            MockRunner::new()
                .stub_ok("du", "4096\t/tmp")
                .stub_ok("nginx", "syntax is ok\n"),
        )))
    }

    fn step_of<'a>(r: &'a crate::engine::RunResult, id: &str) -> &'a crate::engine::StepReport {
        r.steps
            .iter()
            .find(|s| s.id == id)
            .unwrap_or_else(|| panic!("没有 {id} 这一步"))
    }

    #[tokio::test]
    async fn backup_dir_preview_defers_its_verify_step() {
        let e = preview_engine();
        // dest 故意不存在：预演里 mkdir_p 只出计划，tar_gz 也就没有父目录
        let dest = std::env::temp_dir().join(format!("zaobot-preview-bk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dest);

        let r = e
            .run(
                &crate::builtin::get("backup_dir").unwrap(),
                args(&[
                    ("dir", "/tmp"),
                    ("dest", dest.to_str().unwrap()),
                    ("keep", "3"),
                ]),
                true,
            )
            .await
            .unwrap();

        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);
        let verify = step_of(&r, "verify");
        assert_eq!(verify.status, "ok");
        assert!(
            verify.text.contains("留到真跑"),
            "预演没验必须写明白：{}",
            verify.text
        );
        assert!(verify.text.contains("未验证"), "{}", verify.text);

        let _ = std::fs::remove_dir_all(&dest);
    }

    /// 报告里「恰好一步 deferred」——多一步是误标，少一步是「没验过却看着像验过」。
    ///
    /// 这条同时钉两件事：`deferred` 真的从 `StepOutput.fields` 传导到了
    /// `StepReport`（否则一处都数不到），以及它不是恒为 true 的装饰字段
    /// （`check` / `prepare` / `archive` / `prune` 在预演里也确实没断言，但它们
    /// 不是「推迟验证」，状态语义不同）。
    #[tokio::test]
    async fn backup_dir_preview_marks_exactly_one_step_deferred() {
        let e = preview_engine();
        let dest =
            std::env::temp_dir().join(format!("zaobot-preview-bk-one-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dest);

        let r = e
            .run(
                &crate::builtin::get("backup_dir").unwrap(),
                args(&[
                    ("dir", "/tmp"),
                    ("dest", dest.to_str().unwrap()),
                    ("keep", "3"),
                ]),
                true,
            )
            .await
            .unwrap();

        let deferred: Vec<&str> = r
            .steps
            .iter()
            .filter(|s| s.deferred)
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(
            deferred,
            vec!["verify"],
            "预演里只有 verify（origin: output）该被标成没验：{:?}",
            r.steps
        );
        // 被标的那步仍是 ok——「没验」不是「失败」，前端靠 deferred 而不是 status 区分
        assert_eq!(step_of(&r, "verify").status, "ok");

        let _ = std::fs::remove_dir_all(&dest);
    }

    /// 断言失败的消息不该假设调用者是谁。这句「删除站点前请确认域名没写错」
    /// 原本也出现在 `backup_dir` 的 verify 失败里，用户会以为自己在删站。
    #[tokio::test]
    async fn require_path_missing_message_is_neutral() {
        let missing = "/tmp/zaobot-definitely-missing-neutral-zzz.conf";

        for extra in [None, Some(("expect", "file"))] {
            let mut pairs = vec![("path", missing)];
            if let Some(p) = extra {
                pairs.push(p);
            }
            let e = Action::RequirePath
                .execute(&args(&pairs), &dyn_runner(), false)
                .await
                .unwrap_err();
            assert!(e.contains(missing), "报错要带完整路径：{e}");
            assert!(e.contains("不存在"), "{e}");
            assert!(!e.contains("删除站点"), "消息不该串到删站剧本：{e}");
            assert!(
                !e.contains("域名"),
                "备份校验失败的人会以为自己写错了域名：{e}"
            );
        }
    }

    #[tokio::test]
    async fn site_create_preview_defers_its_verify_step() {
        let e = preview_engine();
        e.set_ownership(crate::guard::Ownership::permissive().adopting(vec!["nginx".into()]));
        e.set_zaobot_value("data_dir", "/var/lib/zaobot");
        let site_root =
            std::env::temp_dir().join(format!("zaobot-preview-sc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site_root);

        let r = e
            .run(
                &crate::builtin::get("site_create").unwrap(),
                args(&[
                    ("domain", "example.com"),
                    ("root", "/tmp"),
                    ("site_root", site_root.to_str().unwrap()),
                ]),
                true,
            )
            .await
            .unwrap();

        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);
        let verify = step_of(&r, "verify");
        assert_eq!(verify.status, "ok");
        assert!(verify.text.contains("留到真跑"), "{}", verify.text);
        // 软链确实没建出来——这正是预演必须推迟断言的原因
        assert!(!site_root.join("sites-enabled/example.com.conf").exists());

        let _ = std::fs::remove_dir_all(&site_root);
    }

    /// 新站点配置必须含 WAF include。旧站点不被改动——那是覆盖扫描接口的事。
    #[tokio::test]
    async fn site_create_preview_includes_the_waf_server_line() {
        let e = preview_engine();
        e.set_ownership(crate::guard::Ownership::permissive().adopting(vec!["nginx".into()]));
        e.set_zaobot_value("data_dir", "/var/lib/zaobot");
        let r = e
            .run(
                &crate::builtin::get("site_create").unwrap(),
                args(&[
                    ("domain", "example.com"),
                    ("root", "/tmp"),
                    ("site_root", "/tmp/zaobot-sc-waf"),
                ]),
                true,
            )
            .await
            .unwrap();
        let write = step_of(&r, "write_conf");
        assert_eq!(write.status, "ok", "{:?}", r.steps);
        assert!(
            write
                .plan
                .iter()
                .any(|l| l == "waf_include=/var/lib/zaobot/waf/server.conf"),
            "预演必须把 WAF include 作为计划的一部分显示出来：{:?}",
            write.plan
        );
        assert!(
            write
                .plan
                .iter()
                .any(|l| l.starts_with("write /tmp/zaobot-sc-waf/sites-available/")),
            "{:?}",
            write.plan
        );
    }

    // ---------------- site_write ----------------

    #[cfg(unix)]
    fn site_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zaobot-site-write-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sites-available")).unwrap();
        std::fs::create_dir_all(dir.join("sites-enabled")).unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        dir
    }

    #[cfg(unix)]
    fn site_args(root: &std::path::Path, pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m = args(pairs);
        m.insert("site_root".into(), root.to_str().unwrap().into());
        m
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_dry_run_shows_summary_and_writes_nothing() {
        let root = site_dir("dry");
        let m = site_args(
            &root,
            &[
                ("domain", "dry.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
                ("waf_include", "/var/lib/zaobot/waf/server.conf"),
            ],
        );
        let out = Action::SiteWrite
            .execute(&m, &dyn_runner(), true)
            .await
            .unwrap();
        assert!(
            out.plan
                .iter()
                .any(|l| l.ends_with("sites-available/dry.example.com.conf")),
            "{:?}",
            out.plan
        );
        assert!(
            out.plan
                .iter()
                .any(|l| l == "waf_include=/var/lib/zaobot/waf/server.conf"),
            "{:?}",
            out.plan
        );
        assert!(out.text.contains("预演不落盘"), "{}", out.text);
        assert_eq!(out.fields["waf_include"], "/var/lib/zaobot/waf/server.conf");
        assert!(!root.join("sites-available/dry.example.com.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_redirect_works_without_root_and_ignores_type_content() {
        let root = site_dir("redirect");
        let m = site_args(
            &root,
            &[
                ("domain", "old.example.com"),
                ("kind", "static"),
                ("redirect_target", "https://new.example.com/"),
                ("redirect_status", "302"),
                ("spa", "true"),
                ("waf_include", "/var/lib/zaobot/waf/server.conf"),
            ],
        );
        let out = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let path = root.join("sites-available/old.example.com.conf");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("return 302 https://new.example.com/;"),
            "{text}"
        );
        assert!(!text.contains("try_files"), "{text}");
        assert!(!text.contains("waf/server.conf"), "{text}");
        assert!(!text.contains("root /var/www"), "{text}");
        assert!(
            text.contains("\"redirect\"") && text.contains("\"spa\":true"),
            "{text}"
        );
        assert_eq!(out.fields["kind"], "static");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_php_contains_fastcgi_meta_and_waf() {
        let root = site_dir("php");
        let m = site_args(
            &root,
            &[
                ("domain", "blog.example.com"),
                ("kind", "php"),
                ("root", "/tmp"),
                ("php_version", "8.3"),
                ("php_socket", "/run/php/php8.3-fpm.sock"),
                ("waf_include", "/var/lib/zaobot/waf/server.conf"),
            ],
        );
        let out = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let path = root.join("sites-available/blog.example.com.conf");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# zaobot-meta: "), "{text}");
        assert!(text.contains("\"kind\":\"php\""), "{text}");
        assert!(
            text.contains("fastcgi_pass unix:/run/php/php8.3-fpm.sock;"),
            "{text}"
        );
        assert!(
            text.contains("include /var/lib/zaobot/waf/server.conf;"),
            "{text}"
        );
        assert_eq!(out.fields["kind"], "php");
        assert_eq!(out.fields["created"], "true");
        assert_eq!(out.fields["waf_include"], "/var/lib/zaobot/waf/server.conf");
        assert!(
            !std::fs::read_dir(root.join("sites-available"))
                .unwrap()
                .any(|e| e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".zaobot-tmp")),
            "原子写不能留下临时文件"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_proxy_has_upstream_and_forwarding_headers() {
        let root = site_dir("proxy");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
            ],
        );
        Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let text =
            std::fs::read_to_string(root.join("sites-available/app.example.com.conf")).unwrap();
        assert!(text.contains("proxy_pass http://127.0.0.1:8080;"), "{text}");
        assert!(text.contains("proxy_set_header Host $host;"), "{text}");
        assert!(text.contains("X-Forwarded-Proto $scheme"), "{text}");
        assert!(text.contains("\"kind\":\"proxy\""), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_create_refuses_to_overwrite_an_existing_site() {
        let root = site_dir("dup");
        let m = site_args(
            &root,
            &[
                ("domain", "dup.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let before =
            std::fs::read_to_string(root.join("sites-available/dup.example.com.conf")).unwrap();
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("已存在"), "{err}");
        assert!(err.contains("site_apply"), "{err}");
        let after =
            std::fs::read_to_string(root.join("sites-available/dup.example.com.conf")).unwrap();
        assert_eq!(before, after, "create 模式不得改动已有配置");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_apply_overwrites_and_keeps_a_backup() {
        let root = site_dir("apply");
        let create = site_args(
            &root,
            &[
                ("domain", "ov.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        Action::SiteWrite
            .execute(&create, &dyn_runner(), false)
            .await
            .unwrap();
        let old =
            std::fs::read_to_string(root.join("sites-available/ov.example.com.conf")).unwrap();

        let mut apply = create.clone();
        apply.insert("mode".into(), "apply".into());
        apply.insert("root".into(), "/var/tmp".into());
        let out = Action::SiteWrite
            .execute(&apply, &dyn_runner(), false)
            .await
            .unwrap();
        let backup = out.fields["backup"].clone();
        assert!(
            backup.contains(".bak-zaobot-"),
            "备份名沿用 .bak-zaobot-<unix>：{backup}"
        );
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            old,
            "备份必须是旧版本"
        );
        let new =
            std::fs::read_to_string(root.join("sites-available/ov.example.com.conf")).unwrap();
        assert!(new.contains("root /var/tmp;"), "{new}");
        assert_ne!(new, old);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 同一路径的两个并发 apply 必须串行：否则两次备份可能都基于同一份旧
    /// 内容，后 rename 的覆盖先 rename 的，丢一个版本。断言最终文件是完整
    /// 的一次 apply（不交错），且两次 apply 各留一份备份。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_serializes_concurrent_applies_on_the_same_path() {
        let root = site_dir("concurrent");
        let create = site_args(
            &root,
            &[
                ("domain", "race.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        Action::SiteWrite
            .execute(&create, &dyn_runner(), false)
            .await
            .unwrap();
        let conf = root.join("sites-available/race.example.com.conf");
        let initial = std::fs::read_to_string(&conf).unwrap();

        // 两次 apply 的 root 各不相同，也能和初始配置区分开，便于判断
        // 「最终文件是哪一次完整写下的」「备份有没有交错」。
        let site_one = root.join("site-one");
        let site_two = root.join("site-two");
        std::fs::create_dir_all(&site_one).unwrap();
        std::fs::create_dir_all(&site_two).unwrap();
        let mut one = create.clone();
        one.insert("mode".into(), "apply".into());
        one.insert("root".into(), site_one.to_str().unwrap().into());
        let mut two = create;
        two.insert("mode".into(), "apply".into());
        two.insert("root".into(), site_two.to_str().unwrap().into());

        let runner = dyn_runner();
        let (r1, r2) = tokio::join!(
            Action::SiteWrite.execute(&one, &runner, false),
            Action::SiteWrite.execute(&two, &runner, false),
        );
        r1.expect("串行化后第一个 apply 应成功");
        r2.expect("串行化后第二个 apply 应成功");

        let text = std::fs::read_to_string(&conf).unwrap();
        let kept_one = text.contains(&format!("    root {};", site_one.display()));
        let kept_two = text.contains(&format!("    root {};", site_two.display()));
        assert!(
            kept_one ^ kept_two,
            "最终配置必须是某一次完整的 apply，不能交错：{text}"
        );
        assert_eq!(text.matches("server {").count(), 1, "{text}");
        assert_eq!(text.matches("# zaobot-meta: ").count(), 1, "{text}");
        assert!(text.ends_with("}\n"), "{text}");

        let mut backups: Vec<std::path::PathBuf> = std::fs::read_dir(root.join("sites-available"))
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().contains(".bak-zaobot-"))
            })
            .collect();
        backups.sort();
        assert_eq!(
            backups.len(),
            2,
            "两次 apply 各留一份备份，不能互相覆盖：{backups:?}"
        );
        assert!(
            backups
                .iter()
                .any(|b| std::fs::read_to_string(b).unwrap() == initial),
            "至少一份备份必须是初始版本：{backups:?}"
        );
        assert!(
            backups
                .iter()
                .any(|b| std::fs::read_to_string(b).unwrap() != initial),
            "后一次 apply 必须备份到前一次的结果（说明两次写没有交错）：{backups:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 启用目录里是宿主自己放的普通文件时，必须在写 sites-available 之前拒绝；
    /// 预演也要拒绝，否则「预演成功、真跑失败」是更坏的体验。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_rejects_a_plain_file_in_sites_enabled() {
        let root = site_dir("enabled-plain");
        let enabled = root.join("sites-enabled/plain.example.com.conf");
        std::fs::write(&enabled, b"# hand-written by the host\n").unwrap();
        let m = site_args(
            &root,
            &[
                ("domain", "plain.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );

        for dry in [true, false] {
            let err = Action::SiteWrite
                .execute(&m, &dyn_runner(), dry)
                .await
                .unwrap_err();
            assert!(err.contains("普通文件/非软链"), "dry={dry}：{err}");
            assert!(err.contains("不会覆盖或删除"), "dry={dry}：{err}");
            assert!(err.contains("文件页"), "dry={dry}：{err}");
            assert!(
                err.contains(enabled.to_str().unwrap()),
                "错误里必须带启用路径，dry={dry}：{err}"
            );
        }

        assert!(
            !root.join("sites-available/plain.example.com.conf").exists(),
            "拒绝必须发生在写盘之前"
        );
        assert!(
            !std::fs::read_dir(root.join("sites-available"))
                .unwrap()
                .any(|e| e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak-zaobot-")),
            "被拒绝的写入不能留下备份"
        );
        // 宿主放的普通文件本身一个字都不许动。
        assert_eq!(
            std::fs::read(&enabled).unwrap(),
            b"# hand-written by the host\n"
        );

        // 目录同样拒绝：不是只有普通文件才拦。
        let dir_enabled = root.join("sites-enabled/dir.example.com.conf");
        std::fs::create_dir(&dir_enabled).unwrap();
        let dm = site_args(
            &root,
            &[
                ("domain", "dir.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&dm, &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(err.contains("普通文件/非软链"), "{err}");
        assert!(err.contains("dir.example.com.conf"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 配置文件本身是软链（例如管理员把它指向宿主配置）时，site_write 不得
    /// 用 rename 把软链替换成普通文件。预演与真跑都拒绝，软链与链接目标原样保留，
    /// 也不产生备份。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_rejects_a_symlinked_config_file() {
        let root = site_dir("config-link");
        let target = root.join("host.conf");
        std::fs::write(&target, b"# host-managed config\n").unwrap();
        let conf = root.join("sites-available/sym.example.com.conf");
        std::os::unix::fs::symlink(&target, &conf).unwrap();
        let m = site_args(
            &root,
            &[
                ("domain", "sym.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
                ("mode", "apply"),
            ],
        );

        for dry in [true, false] {
            let err = Action::SiteWrite
                .execute(&m, &dyn_runner(), dry)
                .await
                .unwrap_err();
            assert!(err.contains("软链/非普通文件"), "dry={dry}：{err}");
            assert!(err.contains("不会覆盖或替换"), "dry={dry}：{err}");
            assert!(err.contains("文件页"), "dry={dry}：{err}");
            assert!(
                err.contains(conf.to_str().unwrap()),
                "错误里必须带配置路径，dry={dry}：{err}"
            );
        }

        assert!(
            std::fs::symlink_metadata(&conf)
                .unwrap()
                .file_type()
                .is_symlink(),
            "配置软链不能被替换成普通文件"
        );
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"# host-managed config\n",
            "链接目标一个字都不许动"
        );
        assert!(
            !std::fs::read_dir(root.join("sites-available"))
                .unwrap()
                .any(|e| e
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains(".bak-zaobot-")),
            "被拒绝的写入不能留下备份"
        );

        // 目录同样不是普通文件，不能被覆盖成配置文件。
        let dir_conf = root.join("sites-available/dir-conf.example.com.conf");
        std::fs::create_dir(&dir_conf).unwrap();
        let dm = site_args(
            &root,
            &[
                ("domain", "dir-conf.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&dm, &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(err.contains("软链/非普通文件"), "{err}");
        assert!(err.contains("dir-conf.example.com.conf"), "{err}");
        assert!(dir_conf.is_dir(), "目录不能被替换");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 启用目录里已经是软链时照常写，交给后面的 symlink 步骤幂等处理。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_allows_a_symlink_in_sites_enabled() {
        let root = site_dir("enabled-link");
        let avail = root.join("sites-available/link.example.com.conf");
        std::fs::write(&avail, b"# old\n").unwrap();
        let enabled = root.join("sites-enabled/link.example.com.conf");
        std::os::unix::fs::symlink(&avail, &enabled).unwrap();
        let m = site_args(
            &root,
            &[
                ("domain", "link.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
                ("mode", "apply"),
            ],
        );
        let out = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert!(
            out.fields["backup"].contains(".bak-zaobot-"),
            "{:?}",
            out.fields
        );
        let text = std::fs::read_to_string(&avail).unwrap();
        assert!(text.contains("root /tmp;"), "{text}");
        // 软链本身没被替换成普通文件。
        assert!(
            std::fs::symlink_metadata(&enabled)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_rejects_http_upstream_unsupported_kind_and_bad_spec() {
        let root = site_dir("bad");
        let upstream = site_args(
            &root,
            &[
                ("domain", "bad.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "http://127.0.0.1:3000"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&upstream, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("http://"), "{err}");
        assert!(!root.join("sites-available/bad.example.com.conf").exists());

        let node = site_args(
            &root,
            &[
                ("domain", "node.example.com"),
                ("kind", "node"),
                ("root", "/tmp"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&node, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("尚未上线"), "{err}");
        assert!(!root.join("sites-available/node.example.com.conf").exists());

        let bad_json = site_args(&root, &[("domain", "x.example.com"), ("spec", "{oops")]);
        let err = Action::SiteWrite
            .execute(&bad_json, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("spec"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_spec_json_domain_must_match_and_paths_are_guarded() {
        let root = site_dir("spec");
        let m = site_args(
            &root,
            &[
                ("domain", "one.example.com"),
                (
                    "spec",
                    r#"{"v":1,"kind":"static","domain":"two.example.com","root":"/tmp"}"#,
                ),
            ],
        );
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("不一致"), "{err}");

        // site_root /etc 与相对路径都拒绝（动作层还有一道，不只靠 guard）。
        let mut etc = args(&[
            ("domain", "x.example.com"),
            ("kind", "static"),
            ("root", "/tmp"),
        ]);
        etc.insert("site_root".into(), "/etc/nginx".into());
        let err = Action::SiteWrite
            .execute(&etc, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("宿主配置根"), "{err}");

        let mut rel = args(&[
            ("domain", "x.example.com"),
            ("kind", "static"),
            ("root", "/tmp"),
        ]);
        rel.insert("site_root".into(), "relative/nginx".into());
        assert!(
            Action::SiteWrite
                .execute(&rel, &dyn_runner(), false)
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_rejects_a_domain_claimed_by_another_site() {
        let root = site_dir("conflict");
        let first = site_args(
            &root,
            &[
                ("domain", "taken.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        Action::SiteWrite
            .execute(&first, &dyn_runner(), false)
            .await
            .unwrap();
        let second = site_args(
            &root,
            &[
                ("domain", "other.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
                ("aliases", "taken.example.com"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&second, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("域名冲突"), "{err}");
        assert!(err.contains("taken.example.com"), "{err}");
        assert!(!root.join("sites-available/other.example.com.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// B-04：从容器接入的反代把 origin/container 写进 zaobot-meta。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_docker_origin_writes_container_into_zaobot_meta() {
        let root = site_dir("docker-origin");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
                ("origin", "docker"),
                ("container", "web-1"),
            ],
        );
        // 预演也把容器放进计划，读预演的人能确认来源。
        let dry = Action::SiteWrite
            .execute(&m, &dyn_runner(), true)
            .await
            .unwrap();
        assert!(
            dry.plan.iter().any(|l| l == "container=web-1(8080)"),
            "{:?}",
            dry.plan
        );
        assert!(
            dry.plan.iter().any(|l| l.ends_with("origin=docker")),
            "{:?}",
            dry.plan
        );
        assert!(!root.join("sites-available/app.example.com.conf").exists());

        Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let text =
            std::fs::read_to_string(root.join("sites-available/app.example.com.conf")).unwrap();
        assert!(text.contains("\"origin\":\"docker\""), "{text}");
        assert!(
            text.contains("\"container\":{\"name\":\"web-1\",\"port\":8080}"),
            "容器端口取自 proxy_upstream：{text}"
        );
        // 旧行为不变：proxy 头与 WAF 占位都还在。
        assert!(text.contains("proxy_pass http://127.0.0.1:8080;"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_docker_origin_requires_container() {
        let root = site_dir("docker-no-container");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
                ("origin", "docker"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("必须同时给 container"), "{err}");
        assert!(!root.join("sites-available/app.example.com.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_docker_origin_requires_proxy_kind() {
        let root = site_dir("docker-kind");
        let m = site_args(
            &root,
            &[
                ("domain", "static.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
                ("origin", "docker"),
                ("container", "web-1"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("kind=proxy"), "{err}");
        assert!(err.contains("static"), "{err}");
        assert!(
            !root
                .join("sites-available/static.example.com.conf")
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_container_requires_docker_origin() {
        let root = site_dir("container-zaobot");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
                ("container", "web-1"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("origin 设为 docker"), "{err}");
        assert!(!root.join("sites-available/app.example.com.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_container_name_is_validated() {
        let root = site_dir("container-bad-name");
        for bad in ["-f", "--all", "a b", "中文名"] {
            let m = site_args(
                &root,
                &[
                    ("domain", "app.example.com"),
                    ("kind", "proxy"),
                    ("proxy_upstream", "127.0.0.1:8080"),
                    ("origin", "docker"),
                    ("container", bad),
                ],
            );
            let err = Action::SiteWrite
                .execute(&m, &dyn_runner(), false)
                .await
                .unwrap_err();
            assert!(
                err.contains("参数 `container`"),
                "{bad:?} 应交由 ContainerName 拒绝：{err}"
            );
        }
        assert!(!root.join("sites-available/app.example.com.conf").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_origin_import_is_rejected() {
        let root = site_dir("origin-import");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
                ("origin", "import"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("zaobot / docker"), "{err}");
        assert!(err.contains("import"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_container_port_overrides_upstream_port() {
        let root = site_dir("container-port");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
                ("origin", "docker"),
                ("container", "web-1"),
                ("container_port", "9090"),
            ],
        );
        Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let text =
            std::fs::read_to_string(root.join("sites-available/app.example.com.conf")).unwrap();
        assert!(
            text.contains("\"container\":{\"name\":\"web-1\",\"port\":9090}"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_docker_origin_needs_a_port() {
        let root = site_dir("docker-no-port");
        let no_upstream_port = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "app.internal"),
                ("origin", "docker"),
                ("container", "web-1"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&no_upstream_port, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("必须带端口"), "{err}");

        let no_upstream = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("origin", "docker"),
                ("container", "web-1"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&no_upstream, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("proxy_upstream"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_container_port_alone_is_rejected() {
        let root = site_dir("port-only");
        let m = site_args(
            &root,
            &[
                ("domain", "app.example.com"),
                ("kind", "proxy"),
                ("proxy_upstream", "127.0.0.1:8080"),
                ("container_port", "8080"),
            ],
        );
        let err = Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(err.contains("就必须给 container"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `site_create.yaml` 必须把 origin/container 声明成参数并原样传给 site_write。
    #[test]
    fn site_create_declares_origin_and_container_params() {
        let pb = crate::builtin::get("site_create").unwrap();
        let param = |name: &str| {
            pb.params
                .iter()
                .find(|p| p.name == name)
                .unwrap_or_else(|| panic!("缺参数 {name}"))
        };
        assert_eq!(param("origin").default.as_deref(), Some("zaobot"));
        assert_eq!(param("container").default.as_deref(), Some(""));

        let write = pb.steps.iter().find(|s| s.id == "write_conf").unwrap();
        assert_eq!(
            write.args.get("origin").map(String::as_str),
            Some("{{ params.origin }}")
        );
        assert_eq!(
            write.args.get("container").map(String::as_str),
            Some("{{ params.container }}")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_dry_run_does_not_require_the_sites_dir_to_exist() {
        let root =
            std::env::temp_dir().join(format!("zaobot-site-write-nodir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let m = site_args(
            &root,
            &[
                ("domain", "nd.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        let out = Action::SiteWrite
            .execute(&m, &dyn_runner(), true)
            .await
            .unwrap();
        assert!(!out.plan.is_empty());
        assert!(!root.join("sites-available").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 删站剧本：前提类断言在预演里**照样真查**，结果类推迟。
    /// 两个方向都要断言，否则「预演跳过 output」可能退化成「预演什么都不查」。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_delete_preview_keeps_input_assertions_and_defers_output() {
        let e = preview_engine();
        e.set_ownership(crate::guard::Ownership::permissive().adopting(vec!["nginx".into()]));
        let site_root =
            std::env::temp_dir().join(format!("zaobot-preview-sd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&site_root);
        std::fs::create_dir_all(site_root.join("sites-available")).unwrap();
        std::fs::create_dir_all(site_root.join("sites-enabled")).unwrap();
        let conf = site_root.join("sites-available/example.com.conf");
        std::fs::write(&conf, b"server {}").unwrap();
        std::os::unix::fs::symlink(&conf, site_root.join("sites-enabled/example.com.conf"))
            .unwrap();

        let r = e
            .run(
                &crate::builtin::get("site_delete").unwrap(),
                args(&[
                    ("domain", "example.com"),
                    ("site_root", site_root.to_str().unwrap()),
                ]),
                true,
            )
            .await
            .unwrap();

        // 配置还在盘上：verify 断言的是「删完之后不存在」，只能推迟
        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);
        assert_eq!(
            step_of(&r, "check_conf").status,
            "ok",
            "前提在预演里必须真查"
        );
        assert_eq!(
            step_of(&r, "check_enabled").status,
            "ok",
            "软链类型也要真查"
        );
        let verify = step_of(&r, "verify");
        assert_eq!(verify.status, "ok");
        assert!(verify.text.contains("留到真跑"), "{}", verify.text);

        // 反过来：域名写错时，预演就该在 check_conf 上失败（不能因为预览而放松）
        let bad = e
            .run(
                &crate::builtin::get("site_delete").unwrap(),
                args(&[
                    ("domain", "example.org"),
                    ("site_root", site_root.to_str().unwrap()),
                ]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(bad.status, crate::engine::RunStatus::Failed);
        assert_eq!(step_of(&bad, "check_conf").status, "failed");

        let _ = std::fs::remove_dir_all(&site_root);
    }

    /// `site_import` 的整条预演。单测覆盖了 `file_copy` 的每条边界，这里只补
    /// 单测看不到的两件事：
    ///
    /// 1. header 写在 YAML 的 block scalar 里，看着像注释，里面的
    ///    `{{ params.source }}` / `{{ now }}` 漏渲染也不会有人报错——只有真跑
    ///    一遍参数渲染才会暴露。写错成 `{{ params.src }}` 时这里直接红。
    /// 2. 预演里 `mkdir_p` 只出计划，`file_copy` 不该因为父目录不存在而失败，
    ///    `verify` 也不该因为文件还没生成而失败。任一环节「太过认真」，导入的
    ///    预演就整条走不完，而前端（M11-03）靠预演做预览。
    ///
    /// 「不启用、不 reload」不在这条里验——那是剧本结构问题，由 builtin 的
    /// `site_import_never_enables_or_reloads` 正面钉住。
    #[tokio::test]
    async fn site_import_preview_runs_and_writes_nothing() {
        let dir = std::env::temp_dir().join(format!("zaobot-preview-si-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("host.conf");
        std::fs::write(&src, b"server {\n    listen 80;\n}\n").unwrap();
        // ZaoBot 目录整棵树都不存在：ensure_dir 在预演里只出计划
        let site_root = dir.join("zaobot-nginx");

        let e = preview_engine();
        e.set_ownership(crate::guard::Ownership::permissive().adopting(vec!["nginx".into()]));

        let r = e
            .run(
                &crate::builtin::get("site_import").unwrap(),
                args(&[
                    ("domain", "example.com"),
                    ("source", src.to_str().unwrap()),
                    ("site_root", site_root.to_str().unwrap()),
                ]),
                true,
            )
            .await
            .unwrap();

        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);

        let copy = step_of(&r, "copy");
        assert_eq!(copy.status, "ok", "{:?}", copy.error);
        assert!(copy.plan[0].starts_with("copy "), "{:?}", copy.plan);

        let verify = step_of(&r, "verify");
        assert_eq!(verify.status, "ok");
        assert!(verify.text.contains("留到真跑"), "{}", verify.text);

        // 一个字节都没落盘——包括 ensure_dir 的目录
        assert!(!site_root.exists(), "预演建出了目录");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---------------- ACME：certbot_issue / certbot_renew ----------------

    #[cfg(unix)]
    fn cert_tmpdir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zaobot-cert-act-{}-{n}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn issue_args(webroot: &str) -> BTreeMap<String, String> {
        args(&[("domain", "example.com"), ("webroot", webroot)])
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_rejects_bad_domain_and_missing_webroot() {
        let r = runner();
        let mut m = issue_args("/var/www/example.com");
        m.insert("domain".into(), "bad domain".into());
        let err = Action::CertbotIssue
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("不是合法域名"), "{err}");

        let dir = cert_tmpdir("missing");
        let missing = dir.join("nope");
        m = issue_args(missing.to_str().unwrap());
        let err = Action::CertbotIssue
            .execute(&m, &dynr(r), false)
            .await
            .unwrap_err();
        assert!(err.contains("webroot 不存在"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_without_email_uses_the_unsafe_flag() {
        let dir = cert_tmpdir("noemail");
        let r = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::ok("Saving debug log\n\nSuccessfully received certificate.\n"),
        ));
        let out = Action::CertbotIssue
            .execute(&issue_args(dir.to_str().unwrap()), &dynr(r.clone()), false)
            .await
            .unwrap();

        assert_eq!(r.calls().len(), 1);
        let cmd = &r.calls()[0];
        assert!(cmd.starts_with("certbot certonly --webroot -w "), "{cmd}");
        assert!(cmd.contains(" -d example.com "), "{cmd}");
        assert!(cmd.contains("--non-interactive"), "{cmd}");
        assert!(cmd.contains("--agree-tos"), "{cmd}");
        assert!(cmd.contains("--register-unsafely-without-email"), "{cmd}");
        assert!(!cmd.contains(" -m "), "没给邮箱就不该出现 -m：{cmd}");
        assert_eq!(out.fields["artifact"], "/etc/letsencrypt/live/example.com");
        assert!(out.text.contains("证书已签发"), "{}", out.text);
        assert!(
            out.fields["text"].contains("Successfully received"),
            "报告要带 certbot 的最后几行：{}",
            out.fields["text"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_maps_email_staging_and_server() {
        let dir = cert_tmpdir("flags");
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("ok\n")));
        let mut m = issue_args(dir.to_str().unwrap());
        m.insert("email".into(), "ops@example.com".into());
        m.insert("staging".into(), "true".into());
        m.insert("server".into(), "https://localhost:14000/dir".into());
        Action::CertbotIssue
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();

        let cmd = &r.calls()[0];
        assert!(cmd.contains(" -m ops@example.com"), "{cmd}");
        assert!(cmd.contains(" --staging"), "{cmd}");
        assert!(
            cmd.contains(" --server https://localhost:14000/dir"),
            "{cmd}"
        );
        assert!(!cmd.contains("--register-unsafely-without-email"), "{cmd}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_rejects_unsafe_email_and_server() {
        let dir = cert_tmpdir("unsafe");
        let r = runner();
        for (key, value) in [
            ("email", "-x@example.com"),
            ("email", "not-an-email"),
            ("email", "a b@example.com"),
            ("server", "ftp://example.com/dir"),
            ("server", "https://x/dir with space"),
        ] {
            let mut m = issue_args(dir.to_str().unwrap());
            m.insert(key.into(), value.into());
            let err = Action::CertbotIssue
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(!err.is_empty(), "{key}={value} 应被拒");
        }
        assert!(r.calls().is_empty(), "校验失败不应调用 certbot");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_dry_run_only_plans_and_creates_nothing() {
        // 预演时 webroot 还不存在（前面的 mkdir_p 没跑）也不该失败。
        let missing = std::env::temp_dir()
            .join(format!("zaobot-cert-missing-{}-dry", std::process::id()))
            .join("acme");
        let r = runner();
        let out = Action::CertbotIssue
            .execute(
                &issue_args(missing.to_str().unwrap()),
                &dynr(r.clone()),
                true,
            )
            .await
            .unwrap();
        assert!(
            r.calls().is_empty(),
            "预演绝不调用 certbot：{:?}",
            r.calls()
        );
        assert_eq!(out.plan.len(), 1);
        assert!(
            out.plan[0].starts_with("certbot certonly --webroot -w "),
            "{:?}",
            out.plan
        );
        assert!(out.plan[0].contains("--register-unsafely-without-email"));
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_ca_bundle_goes_through_the_environment() {
        let dir = cert_tmpdir("bundle");
        let bundle = dir.join("pebble.pem");
        std::fs::write(&bundle, "test").unwrap();
        // Pebble 的信任锚与 ACME 目录是两个参数：--server 换地址，
        // REQUESTS_CA_BUNDLE 换信任链。
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("ok\n")));
        let mut m = issue_args(dir.to_str().unwrap());
        m.insert("ca_bundle".into(), bundle.to_str().unwrap().into());
        m.insert("server".into(), "https://localhost:14000/dir".into());
        Action::CertbotIssue
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();

        let specs = r.specs();
        assert_eq!(specs.len(), 1);
        assert!(
            specs[0]
                .env
                .iter()
                .any(|(k, v)| k == "REQUESTS_CA_BUNDLE" && v == bundle.to_str().unwrap()),
            "{:?}",
            specs[0].env
        );
        assert!(
            !r.calls()[0].contains("REQUESTS_CA_BUNDLE"),
            "信任锚不该出现在命令行里"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_rejects_a_missing_ca_bundle() {
        let dir = cert_tmpdir("bundle-missing");
        let missing = dir.join("nope.pem");
        let mut m = issue_args(dir.to_str().unwrap());
        m.insert("ca_bundle".into(), missing.to_str().unwrap().into());
        let err = Action::CertbotIssue
            .execute(&m, &dynr(runner()), false)
            .await
            .unwrap_err();
        assert!(err.contains("ca_bundle 不存在"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_maps_the_three_dirs_and_moves_the_live_root() {
        let dir = cert_tmpdir("dirs");
        let config = dir.join("conf");
        let work = dir.join("work-custom");
        let logs = dir.join("logs-custom");
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("ok\n")));
        let mut m = issue_args(dir.to_str().unwrap());
        m.insert("config_dir".into(), config.to_str().unwrap().into());
        m.insert("work_dir".into(), work.to_str().unwrap().into());
        m.insert("logs_dir".into(), logs.to_str().unwrap().into());

        let out = Action::CertbotIssue
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();
        let cmd = &r.calls()[0];
        assert!(
            cmd.contains(&format!(" --config-dir {}", config.display())),
            "{cmd}"
        );
        assert!(
            cmd.contains(&format!(" --work-dir {}", work.display())),
            "{cmd}"
        );
        assert!(
            cmd.contains(&format!(" --logs-dir {}", logs.display())),
            "{cmd}"
        );
        let artifact = format!("{}/live/example.com", config.display());
        assert_eq!(out.fields["artifact"], artifact);
        assert!(out.text.contains(&artifact), "{}", out.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_derives_work_and_logs_from_config_dir() {
        let dir = cert_tmpdir("derive");
        let config = dir.join("certbot");
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("ok\n")));
        let mut m = issue_args(dir.to_str().unwrap());
        m.insert("config_dir".into(), config.to_str().unwrap().into());

        let out = Action::CertbotIssue
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();
        let cmd = &r.calls()[0];
        assert!(
            cmd.contains(&format!(
                "--config-dir {} --work-dir {}/work --logs-dir {}/logs",
                config.display(),
                config.display(),
                config.display()
            )),
            "{cmd}"
        );
        assert_eq!(
            out.fields["artifact"],
            format!("{}/live/example.com", config.display())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_without_dirs_keeps_the_system_layout() {
        let dir = cert_tmpdir("no-dirs");
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("ok\n")));
        let out = Action::CertbotIssue
            .execute(&issue_args(dir.to_str().unwrap()), &dynr(r.clone()), false)
            .await
            .unwrap();
        let cmd = &r.calls()[0];
        for flag in ["--config-dir", "--work-dir", "--logs-dir"] {
            assert!(!cmd.contains(flag), "不给目录时不该出现 {flag}：{cmd}");
        }
        assert_eq!(out.fields["artifact"], "/etc/letsencrypt/live/example.com");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_rejects_relative_or_unsafe_dirs() {
        let dir = cert_tmpdir("bad-dirs");
        let r = runner();
        for (key, value) in [
            ("config_dir", "relative/dir"),
            ("config_dir", "/srv/a b"),
            ("work_dir", "/srv/$tmp"),
            ("logs_dir", "/srv/a;b"),
        ] {
            let mut m = issue_args(dir.to_str().unwrap());
            m.insert(key.into(), value.into());
            let err = Action::CertbotIssue
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(!err.is_empty(), "{key}={value} 应被拒");
        }
        assert!(r.calls().is_empty(), "校验失败不应调用 certbot");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn certbot_issue_failure_reports_the_first_stderr_line() {
        let dir = cert_tmpdir("fail");
        let r = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::fail(1, "Some challenges have failed.\nmore detail\n"),
        ));
        let err = Action::CertbotIssue
            .execute(&issue_args(dir.to_str().unwrap()), &dynr(r), false)
            .await
            .unwrap_err();
        assert!(err.contains("Some challenges have failed."), "{err}");
        assert!(!err.contains("more detail"), "只取第一行：{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn certbot_renew_maps_cert_name_and_check_only() {
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("no renewals\n")));
        let out = Action::CertbotRenew
            .execute(
                &args(&[("cert_name", "example.com"), ("check_only", "true")]),
                &dynr(r.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            r.calls(),
            vec!["certbot renew --non-interactive --dry-run --cert-name example.com"]
        );
        assert_eq!(out.fields["check_only"], "true");
    }

    #[tokio::test]
    async fn certbot_renew_without_check_only_does_not_pass_dry_run() {
        let r = Arc::new(MockRunner::new().stub("certbot", CmdOutput::ok("ok\n")));
        Action::CertbotRenew
            .execute(
                &args(&[("cert_name", "example.com")]),
                &dynr(r.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            r.calls(),
            vec!["certbot renew --non-interactive --cert-name example.com"]
        );
    }

    #[tokio::test]
    async fn certbot_renew_dry_run_only_plans() {
        let r = runner();
        let out = Action::CertbotRenew
            .execute(&args(&[("check_only", "true")]), &dynr(r.clone()), true)
            .await
            .unwrap();
        assert!(r.calls().is_empty(), "引擎预演绝不调用 certbot");
        assert_eq!(out.plan, vec!["certbot renew --non-interactive --dry-run"]);
    }

    #[tokio::test]
    async fn certbot_renew_rejects_bad_cert_name() {
        let err = Action::CertbotRenew
            .execute(&args(&[("cert_name", "--all")]), &dynr(runner()), false)
            .await
            .unwrap_err();
        assert!(err.contains("cert_name 含非法字符"), "{err}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_puts_acme_webroot_into_plain_http_sites() {
        let root = site_dir("acme-plain");
        let m = site_args(
            &root,
            &[
                ("domain", "plain.example.com"),
                ("kind", "static"),
                ("root", "/tmp"),
            ],
        );
        Action::SiteWrite
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        let text =
            std::fs::read_to_string(root.join("sites-available/plain.example.com.conf")).unwrap();
        let acme = format!(
            "location /.well-known/acme-challenge/ {{ root {}/acme; }}",
            root.to_str().unwrap()
        );
        assert!(text.contains(&acme), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_write_https_picks_http2_style_from_nginx_v() {
        let root = site_dir("https-http2");
        // 整个测试二进制里只有这一处给 nginx 打桩；OnceLock 缓存的是成功值，
        // 其它测试的失败探测不会污染它。
        let runner = Arc::new(MockRunner::new().stub(
            "nginx",
            CmdOutput {
                code: 0,
                stdout: String::new(),
                stderr: "nginx version: nginx/1.26.1\n".into(),
            },
        ));
        let spec = serde_json::json!({
            "v": 1,
            "kind": "static",
            "domain": "secure.example.com",
            "root": "/tmp",
            "https": {"files": {
                "cert": "/etc/letsencrypt/live/secure.example.com/fullchain.pem",
                "key": "/etc/letsencrypt/live/secure.example.com/privkey.pem",
                "hsts": false
            }},
        })
        .to_string();
        let m = site_args(
            &root,
            &[("domain", "secure.example.com"), ("spec", spec.as_str())],
        );
        Action::SiteWrite
            .execute(&m, &dynr(runner.clone()), false)
            .await
            .unwrap();
        let text =
            std::fs::read_to_string(root.join("sites-available/secure.example.com.conf")).unwrap();
        assert!(text.contains("    http2 on;\n"), "{text}");
        assert!(
            text.contains(
                "ssl_certificate /etc/letsencrypt/live/secure.example.com/fullchain.pem;"
            ),
            "{text}"
        );
        assert!(
            text.contains("return 301 https://$host$request_uri;"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------- firewall_status：解析 ----------------

    const UFW_ACTIVE: &str = "Status: active\n\
        22/tcp                     ALLOW       Anywhere\n\
        80/tcp                     ALLOW       Anywhere\n\
        22/tcp (v6)                ALLOW       Anywhere (v6)\n\
        443/tcp                    ALLOW IN    Anywhere\n";

    fn rules_of(out: &StepOutput) -> Vec<serde_json::Value> {
        serde_json::from_str(&out.fields["rules"]).expect("rules 必须是 JSON 数组")
    }

    /// ADR-037 测试用的临时数据目录；绝不指向真实 `/var/lib/zaobot`。
    fn fw_temp_root(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "zaobot-fw-act-{}-{n}-{nanos}-{tag}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    fn write_fw_record(
        root: &std::path::Path,
        id: &str,
        manager: &str,
        forward: RevertOp,
    ) -> PendingRevert {
        let now = crate::time::now_secs();
        let rec = PendingRevert {
            version: RECORD_VERSION,
            id: id.into(),
            unit: firewall_pending::unit_name(id).unwrap(),
            manager: manager.into(),
            trigger: match &forward {
                RevertOp::FirewallToggle { .. } => "firewall_enable",
                RevertOp::FirewallRule { .. } => "firewall_deny",
            }
            .into(),
            inverse: firewall_pending::inverse_of(&forward).unwrap(),
            forward,
            created_at: now,
            deadline_at: now + 300,
            attempts: 0,
            username: "admin".into(),
        };
        firewall_pending::write_record(root, &rec).unwrap();
        rec
    }

    #[tokio::test]
    async fn status_parses_ufw_porcelain_and_normalizes_v6() {
        let r = seq(vec![CmdOutput::ok(UFW_ACTIVE)]);
        let out = Action::FirewallStatus
            .execute(&args(&[]), &seqr(r.clone()), false)
            .await
            .unwrap();

        assert_eq!(out.fields["manager"], "ufw");
        assert_eq!(out.fields["active"], "true");
        assert_eq!(out.fields["running"], "true");
        let rules = rules_of(&out);
        assert_eq!(rules.len(), 4, "{rules:?}");
        assert_eq!(rules[0]["to"], "22/tcp");
        assert_eq!(rules[0]["action"], "allow");
        assert_eq!(rules[0]["from"], "Anywhere");
        // v6 后缀是 ufw 的标记，不属于规则
        assert_eq!(rules[2]["to"], "22/tcp");
        assert_eq!(rules[2]["from"], "Anywhere");
        // 有些版本把方向（ALLOW IN）写在动作后面，来源不能被读成 "IN Anywhere"
        assert_eq!(rules[3]["to"], "443/tcp");
        assert_eq!(rules[3]["from"], "Anywhere");
        assert!(out.text.contains("ufw 已启用"), "{}", out.text);
        assert_eq!(
            r.calls(),
            vec!["ufw status --porcelain", "firewall-cmd --state"],
            "状态只跑两条只读命令"
        );
    }

    #[tokio::test]
    async fn status_reports_installed_but_inactive_ufw() {
        let r = seq(vec![CmdOutput::ok("Status: inactive\n")]);
        let out = Action::FirewallStatus
            .execute(&args(&[]), &seqr(r), false)
            .await
            .unwrap();
        assert_eq!(out.fields["manager"], "ufw");
        assert_eq!(out.fields["active"], "false");
        assert!(rules_of(&out).is_empty());
        assert!(out.text.contains("未启用"), "{}", out.text);
    }

    #[tokio::test]
    async fn status_parses_firewalld_services_ports_and_rich_rules() {
        let running = "public (active)\n\
             target: default\n\
             services: ssh dhcpv6-client\n\
             ports: 8080/tcp\n\
             rich rules:\n\
             \x20       rule family=\"ipv4\" source address=\"10.0.0.0/8\" port port=\"9000\" protocol=\"tcp\" accept comment \"zaobot\"\n";
        let permanent = "public\n\
             target: default\n\
             services: ssh dhcpv6-client\n\
             ports: 8080/tcp 9090/tcp\n\
             rich rules:\n\
             \x20       rule family=\"ipv4\" source address=\"10.0.0.0/8\" port port=\"9000\" protocol=\"tcp\" accept comment \"zaobot\"\n";
        let r = seq(vec![
            CmdOutput::ok(""), // ufw 不可用（输出里没有 Status:）
            CmdOutput::ok("running\n"),
            CmdOutput::ok(running),
            CmdOutput::ok(permanent),
        ]);
        let out = Action::FirewallStatus
            .execute(&args(&[]), &seqr(r), false)
            .await
            .unwrap();

        assert_eq!(out.fields["manager"], "firewalld");
        assert_eq!(out.fields["active"], "true");
        let rules = rules_of(&out);
        assert_eq!(rules.len(), 4, "{rules:?}");
        assert!(
            rules
                .iter()
                .any(|r| r["to"] == "ssh" && r["action"] == "allow")
        );
        assert!(rules.iter().any(|r| r["to"] == "8080/tcp"));
        assert!(
            rules
                .iter()
                .any(|r| r["to"] == "9000/tcp" && r["from"] == "10.0.0.0/8")
        );

        // 永久配置比运行态多 9090/tcp：必须报告差异，而不是只给一个列表
        let diff: Vec<String> = serde_json::from_str(&out.fields["diff"]).unwrap();
        assert_eq!(diff.len(), 1, "{diff:?}");
        assert!(diff[0].contains("9090/tcp"), "{diff:?}");
        assert!(diff[0].starts_with("仅永久配置"), "{diff:?}");
    }

    #[tokio::test]
    async fn status_without_any_manager_is_null_not_an_error() {
        let r = seq(vec![]);
        let out = Action::FirewallStatus
            .execute(&args(&[]), &seqr(r), false)
            .await
            .unwrap();
        assert_eq!(out.fields["manager"], "");
        assert_eq!(out.fields["active"], "false");
        assert!(out.fields["rules"].starts_with("[]"));
        assert!(out.text.contains("没有可管理的防火墙"), "{}", out.text);
    }

    #[tokio::test]
    async fn status_refuses_to_pick_between_two_managers() {
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok("running\n"),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
        ]);
        let out = Action::FirewallStatus
            .execute(&args(&[]), &seqr(r), false)
            .await
            .unwrap();
        assert_eq!(out.fields["manager"], "", "两个都装时不能挑一个");
        assert!(out.text.contains("同时安装"), "{}", out.text);
        assert!(
            out.text.contains("ufw disable"),
            "要给出停用命令：{}",
            out.text
        );
    }

    // ---------------- firewall_rule：argv 逐字 ----------------

    #[test]
    fn ufw_argv_allow_deny_delete_are_exact() {
        assert_eq!(
            ufw_argv(FwOperation::Allow, 8080, "tcp", None),
            vec!["allow", "8080/tcp"]
        );
        assert_eq!(
            ufw_argv(FwOperation::Allow, 8080, "tcp", Some("10.0.0.0/8")),
            vec![
                "allow",
                "from",
                "10.0.0.0/8",
                "to",
                "any",
                "port",
                "8080",
                "proto",
                "tcp"
            ]
        );
        assert_eq!(
            ufw_argv(FwOperation::Deny, 53, "udp", None),
            vec!["deny", "53/udp"]
        );
        // delete 的参数与 allow 完全一致，不用编号
        assert_eq!(
            ufw_argv(FwOperation::Delete, 8080, "tcp", Some("10.0.0.0/8")),
            vec![
                "delete",
                "allow",
                "from",
                "10.0.0.0/8",
                "to",
                "any",
                "port",
                "8080",
                "proto",
                "tcp"
            ]
        );
    }

    #[test]
    fn firewalld_rich_rule_carries_zaobot_comment_and_family() {
        assert_eq!(
            rich_rule(FwOperation::Allow, 8080, "tcp", None),
            "rule family=\"ipv4\" port port=\"8080\" protocol=\"tcp\" accept comment \"zaobot\""
        );
        assert_eq!(
            rich_rule(FwOperation::Allow, 8080, "tcp", Some("10.0.0.0/8")),
            "rule family=\"ipv4\" source address=\"10.0.0.0/8\" port port=\"8080\" protocol=\"tcp\" accept comment \"zaobot\""
        );
        assert_eq!(
            rich_rule(FwOperation::Deny, 53, "udp", None),
            "rule family=\"ipv4\" port port=\"53\" protocol=\"udp\" drop comment \"zaobot\""
        );
        // IPv6 来源必须换 family，否则 firewalld 会拒掉这条规则
        assert_eq!(
            rich_rule(FwOperation::Allow, 443, "tcp", Some("2001:db8::/32")),
            "rule family=\"ipv6\" source address=\"2001:db8::/32\" port port=\"443\" protocol=\"tcp\" accept comment \"zaobot\""
        );
    }

    #[test]
    fn source_validation_accepts_ip_and_cidr_rejects_hostnames() {
        assert_eq!(validate_source("10.0.0.0/8").unwrap(), "10.0.0.0/8");
        assert_eq!(validate_source("192.168.1.5").unwrap(), "192.168.1.5");
        assert_eq!(validate_source("2001:db8::/32").unwrap(), "2001:db8::/32");
        assert!(validate_source("example.com").is_err());
        assert!(validate_source("10.0.0.0/33").is_err());
        assert!(validate_source("2001:db8::/129").is_err());
        assert!(validate_source("10.0.0.0/").is_err());
        // 端口必须是真的端口，不是范围
        assert!(parse_port("0").is_err());
        assert!(parse_port("65536").is_err());
        assert!(parse_port("8080").is_ok());
        assert!(parse_port("8000:8100").is_err());
    }

    #[tokio::test]
    async fn rule_rejects_manager_mismatch() {
        let r = seq(vec![CmdOutput::ok(UFW_ACTIVE)]);
        let e = Action::FirewallRule
            .execute(
                &args(&[
                    ("manager", "firewalld"),
                    ("operation", "allow"),
                    ("port", "8080"),
                ]),
                &seqr(r.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不一致"), "{e}");
        assert!(
            r.calls()
                .iter()
                .all(|c| !c.contains("firewall-cmd --permanent"))
        );
    }

    #[tokio::test]
    async fn rule_rejects_when_two_managers_are_installed() {
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok("running\n"),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
        ]);
        let e = Action::FirewallRule
            .execute(
                &args(&[("manager", "ufw"), ("operation", "allow"), ("port", "8080")]),
                &seqr(r),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("同时安装"), "{e}");
    }

    #[tokio::test]
    async fn rule_deny_with_from_is_rejected() {
        let r = seq(vec![CmdOutput::ok(UFW_ACTIVE)]);
        let e = Action::FirewallRule
            .execute(
                &args(&[
                    ("manager", "ufw"),
                    ("operation", "deny"),
                    ("port", "8080"),
                    ("from", "10.0.0.0/8"),
                ]),
                &seqr(r),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("deny 不接受 from"), "{e}");
    }

    #[tokio::test]
    async fn rule_dry_run_plans_exact_command_without_writing() {
        let r = seq(vec![CmdOutput::ok(UFW_ACTIVE)]);
        let out = Action::FirewallRule
            .execute(
                &args(&[
                    ("manager", "ufw"),
                    ("operation", "allow"),
                    ("port", "8080"),
                    ("from", "10.0.0.0/8"),
                ]),
                &seqr(r.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec!["ufw allow from 10.0.0.0/8 to any port 8080 proto tcp"]
        );
        assert!(
            r.calls().iter().all(|c| !c.starts_with("ufw allow")),
            "预演不能执行写命令：{:?}",
            r.calls()
        );
    }

    #[tokio::test]
    async fn rule_firewalld_adds_permanent_then_reloads() {
        let r = seq(vec![
            CmdOutput::ok(""), // ufw 不可用
            CmdOutput::ok("running\n"),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
        ]);
        Action::FirewallRule
            .execute(
                &args(&[
                    ("manager", "firewalld"),
                    ("operation", "allow"),
                    ("port", "8080"),
                ]),
                &seqr(r.clone()),
                false,
            )
            .await
            .unwrap();
        let calls = r.calls();
        assert_eq!(
            calls[4],
            "firewall-cmd --permanent --add-rich-rule=rule family=\"ipv4\" port port=\"8080\" protocol=\"tcp\" accept comment \"zaobot\""
        );
        assert_eq!(calls[5], "firewall-cmd --reload");
    }

    #[tokio::test]
    async fn rule_failure_returns_first_stderr_line() {
        let r = seq(vec![
            CmdOutput::ok(UFW_ACTIVE),
            CmdOutput::ok(""), // firewall-cmd --state：空输出 = 没有 firewalld
            CmdOutput::fail(1, "ERROR: bad rule\nsecond line\n"),
        ]);
        let e = Action::FirewallRule
            .execute(
                &args(&[("manager", "ufw"), ("operation", "allow"), ("port", "8080")]),
                &seqr(r),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("ERROR: bad rule"), "{e}");
        assert!(!e.contains("second line"), "只取首行：{e}");
    }

    // ---------------- firewall_toggle：启用顺序与自检 ----------------

    fn toggle_args(manager: &str, enable: bool, zaobot: Option<&str>) -> BTreeMap<String, String> {
        let mut m = args(&[
            ("manager", manager),
            ("enable", if enable { "true" } else { "false" }),
        ]);
        if let Some(p) = zaobot {
            m.insert("zaobot_port".into(), p.into());
        }
        m
    }

    async fn toggle(
        m: &BTreeMap<String, String>,
        r: &Arc<SeqRunner>,
        dry: bool,
        connect: &Connector<'_>,
    ) -> Result<StepOutput, String> {
        let cfg_path = std::path::Path::new("/nonexistent/zaobot-sshd_config");
        let ctx = ToggleCtx {
            runner: &seqr(r.clone()),
            ssh_config: cfg_path,
            connect,
        };
        firewall_toggle_with(&Args::new(m), &ctx, dry).await
    }

    #[tokio::test]
    async fn enable_adds_ssh_then_zaobot_then_enables_then_checks() {
        let root = fw_temp_root("enable-order");
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok(""),
            CmdOutput::ok("port 2222\n"),
            CmdOutput::ok(""), // systemd-run：挂自动回滚
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
        ]);
        let mut m = toggle_args("ufw", true, Some("20000"));
        m.insert("data_dir".into(), root.to_string_lossy().into_owned());
        let out = toggle(&m, &r, false, &|p| p == 2222 || p == 20000)
            .await
            .unwrap();

        let calls = r.calls();
        assert_eq!(
            &calls[..3],
            &["ufw status --porcelain", "firewall-cmd --state", "sshd -T",],
            "顺序必须是：探测 → 读 SSH 端口"
        );
        assert!(
            calls[3].starts_with("systemd-run --on-active=300s "),
            "补规则之前先挂回滚：{}",
            calls[3]
        );
        assert_eq!(
            &calls[4..],
            &[
                "ufw allow 2222/tcp",
                "ufw allow 20000/tcp",
                "ufw --force enable",
            ],
            "顺序必须是：SSH 放行 → 面板放行 → enable"
        );
        assert_eq!(out.fields["ssh_port"], "2222");
        assert_eq!(out.fields["zaobot_port"], "20000");
        assert_eq!(out.fields["added"], "2222,20000");
        assert!(out.text.contains("自检均通过"), "{}", out.text);
        assert!(out.fields.contains_key("revert_id"), "{:?}", out.fields);
        assert_eq!(out.fields["revert_unit"], {
            firewall_pending::unit_name(&out.fields["revert_id"]).unwrap()
        });
        assert!(
            firewall_pending::record_path(&root, &out.fields["revert_id"])
                .unwrap()
                .exists(),
            "启用成功后记录必须留在盘上等人确认"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn enable_does_not_readd_existing_allow_rules() {
        let root = fw_temp_root("enable-existing");
        let rules = "Status: active\n\
             2222/tcp ALLOW Anywhere\n\
             20000/tcp ALLOW Anywhere\n";
        let r = seq(vec![
            CmdOutput::ok(rules),
            CmdOutput::ok(""),
            CmdOutput::ok("port 2222\n"),
            CmdOutput::ok(""),
        ]);
        let mut m = toggle_args("ufw", true, Some("20000"));
        m.insert("data_dir".into(), root.to_string_lossy().into_owned());
        let out = toggle(&m, &r, false, &|_| true).await.unwrap();

        let calls = r.calls();
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert!(
            calls.iter().all(|c| !c.contains(" allow ")),
            "已有规则不能重复加：{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.starts_with("systemd-run ")),
            "原本已启用的防火墙不该挂自动回滚：{calls:?}"
        );
        assert_eq!(calls[3], "ufw --force enable");
        assert!(!out.fields.contains_key("revert_id"), "{:?}", out.fields);
        assert!(out.text.contains("此前已启用"), "{}", out.text);
        assert!(firewall_pending::list_records(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn enable_on_already_active_firewall_skips_revert_for_real_and_dry() {
        let rules = "Status: active\n2222/tcp ALLOW Anywhere\n20000/tcp ALLOW Anywhere\n";
        for dry in [false, true] {
            let root = fw_temp_root("enable-already-active");
            let mut outs = vec![
                CmdOutput::ok(rules),
                CmdOutput::ok(""),
                CmdOutput::ok("port 2222\n"),
            ];
            if !dry {
                outs.push(CmdOutput::ok("")); // ufw --force enable
            }
            let r = seq(outs);
            let mut m = toggle_args("ufw", true, Some("20000"));
            m.insert("data_dir".into(), root.to_string_lossy().into_owned());
            let out = toggle(&m, &r, dry, &|_| true).await.unwrap();

            let calls = r.calls();
            assert!(
                calls.iter().all(|c| !c.starts_with("systemd-run ")),
                "dry={dry}：已启用的防火墙不挂回滚：{calls:?}"
            );
            assert!(
                out.fields.keys().all(|k| !k.starts_with("revert_")),
                "dry={dry}: {:?}",
                out.fields
            );
            assert!(out.text.contains("此前已启用"), "dry={dry}: {}", out.text);
            assert!(
                out.text.contains("不挂自动回滚") || out.text.contains("未挂自动回滚"),
                "dry={dry}: {}",
                out.text
            );
            if dry {
                assert!(
                    out.plan.iter().all(|p| !p.starts_with("systemd-run ")),
                    "{:?}",
                    out.plan
                );
            }
            assert!(firewall_pending::list_records(&root).is_empty());
            let _ = std::fs::remove_dir_all(&root);
        }
    }

    #[tokio::test]
    async fn enable_self_check_failure_auto_disables() {
        let root = fw_temp_root("enable-selfcheck");
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok(""),
            CmdOutput::ok("port 2222\n"),
            CmdOutput::ok(""), // systemd-run
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""), // systemctl stop <unit>.timer（disarm）
            CmdOutput::ok(""), // ufw disable
        ]);
        let mut m = toggle_args("ufw", true, Some("20000"));
        m.insert("data_dir".into(), root.to_string_lossy().into_owned());
        let e = toggle(&m, &r, false, &|_| false).await.unwrap_err();

        assert!(e.contains("已自动停用以避免失去访问"), "{e}");
        assert!(e.contains("127.0.0.1"), "{e}");
        assert!(e.contains("ufw disable"), "要说明执行了什么：{e}");
        let calls = r.calls();
        assert_eq!(calls[calls.len() - 1], "ufw disable", "{calls:?}");
        // 自检失败后必须立刻停用，不能只报告
        let enable_at = calls
            .iter()
            .position(|c| c == "ufw --force enable")
            .unwrap();
        let disable_at = calls.iter().position(|c| c == "ufw disable").unwrap();
        assert!(enable_at < disable_at);
        // ADR-037：本次启用已失败，定时器停掉、记录删掉。
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("systemctl stop zaobot-fw-revert-")),
            "{calls:?}"
        );
        assert!(
            firewall_pending::list_records(&root).is_empty(),
            "启用失败后不能留下孤儿记录"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn enable_dry_run_emits_the_full_sequence_without_writing() {
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok(""),
            CmdOutput::ok("port 2222\n"),
        ]);
        let m = toggle_args("ufw", true, Some("20000"));
        let out = toggle(&m, &r, true, &|_| true).await.unwrap();

        assert_eq!(out.plan.len(), 5, "{:?}", out.plan);
        assert_eq!(out.plan[0], "ufw allow 2222/tcp");
        assert_eq!(out.plan[1], "ufw allow 20000/tcp");
        assert_eq!(out.plan[2], "ufw --force enable");
        assert!(out.plan[3].starts_with("自检"), "{:?}", out.plan);
        assert!(
            out.plan[4].starts_with("systemd-run --on-active=300s ")
                && out.plan[4].contains("<记录 ID>"),
            "{:?}",
            out.plan
        );
        assert!(out.text.contains("自动回滚"), "{}", out.text);
        assert_eq!(
            r.calls().len(),
            3,
            "预演里只能有探测（ufw status / firewall-cmd --state / sshd -T）"
        );
    }

    #[tokio::test]
    async fn enable_firewalld_starts_unit_after_permanent_rules_then_reloads() {
        let root = fw_temp_root("enable-firewalld");
        let running = "public (active)\n\
             services: ssh\n\
             ports: 20000/tcp\n";
        let r = seq(vec![
            CmdOutput::ok(""), // ufw 不可用
            CmdOutput::ok("not running\n"),
            CmdOutput::ok(running),
            CmdOutput::ok("public\n  services: ssh\n  ports: 20000/tcp\n"),
            CmdOutput::ok("port 2222\n"),
            CmdOutput::ok(""), // systemd-run
            CmdOutput::ok(""), // add-rich-rule
            CmdOutput::ok(""), // systemctl enable --now
            CmdOutput::ok(""), // --reload
        ]);
        let mut m = toggle_args("firewalld", true, Some("20000"));
        m.insert("data_dir".into(), root.to_string_lossy().into_owned());
        toggle(&m, &r, false, &|_| true).await.unwrap();

        let calls = r.calls();
        assert!(
            calls[6].contains("--permanent --add-rich-rule=")
                && calls[6].contains("port=\"2222\"")
                && calls[6].contains("comment \"zaobot\""),
            "{}",
            calls[6]
        );
        assert_eq!(calls[7], "systemctl enable --now firewalld");
        assert_eq!(calls[8], "firewall-cmd --reload");
        // 面板端口已有放行，不能重复加
        assert!(!calls.iter().any(|c| c.contains("port=\"20000\"")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn disable_uses_disable_now_for_firewalld_and_plain_disable_for_ufw() {
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok(""), // firewall-cmd --state 不可靠时也按 ufw 处理
            CmdOutput::ok(""), // ufw disable
        ]);
        let out = toggle(&toggle_args("ufw", false, None), &r, false, &|_| false)
            .await
            .unwrap();
        assert_eq!(out.fields["enabled"], "false");
        assert_eq!(r.calls().last().unwrap(), "ufw disable");

        let r2 = seq(vec![
            CmdOutput::ok(""),
            CmdOutput::ok("running\n"),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
        ]);
        toggle(&toggle_args("firewalld", false, None), &r2, false, &|_| {
            false
        })
        .await
        .unwrap();
        assert_eq!(
            r2.calls().last().unwrap(),
            "systemctl disable --now firewalld"
        );
    }

    #[tokio::test]
    async fn enable_requires_zaobot_port() {
        let r = seq(vec![]);
        let e = toggle(&toggle_args("ufw", true, None), &r, true, &|_| true)
            .await
            .unwrap_err();
        assert!(e.contains("zaobot_port"), "{e}");
        assert!(r.calls().is_empty(), "缺参数不该先跑探测");
    }

    #[tokio::test]
    async fn toggle_rejects_manager_mismatch() {
        let r = seq(vec![CmdOutput::ok("Status: inactive\n")]);
        let e = toggle(
            &toggle_args("firewalld", true, Some("20000")),
            &r,
            false,
            &|_| true,
        )
        .await
        .unwrap_err();
        assert!(e.contains("不一致"), "{e}");
    }

    // ---------------- 删除保护 ----------------

    #[tokio::test]
    async fn delete_ssh_port_is_hard_rejected() {
        let r = seq(vec![
            CmdOutput::ok(UFW_ACTIVE),
            CmdOutput::ok(""),
            CmdOutput::ok("port 22\n"),
        ]);
        let e = Action::FirewallRule
            .execute(
                &args(&[("manager", "ufw"), ("operation", "delete"), ("port", "22")]),
                &seqr(r.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(e, "不能删除 SSH 端口 22 的放行规则，删除后你将失去远程访问");
        assert!(
            r.calls().iter().all(|c| !c.contains("ufw delete")),
            "拒绝后不能真的执行删除：{:?}",
            r.calls()
        );
    }

    #[tokio::test]
    async fn delete_zaobot_port_is_hard_rejected() {
        let r = seq(vec![
            CmdOutput::ok(UFW_ACTIVE),
            CmdOutput::ok(""),
            CmdOutput::ok("port 2222\n"),
        ]);
        let e = Action::FirewallRule
            .execute(
                &args(&[
                    ("manager", "ufw"),
                    ("operation", "delete"),
                    ("port", "20000"),
                    ("zaobot_port", "20000"),
                ]),
                &seqr(r),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("不能删除面板端口 20000"), "{e}");
    }

    #[tokio::test]
    async fn delete_udp_22_is_allowed_because_ssh_is_tcp() {
        let r = seq(vec![
            CmdOutput::ok(UFW_ACTIVE),
            CmdOutput::ok(""),
            CmdOutput::ok("port 22\n"),
            CmdOutput::ok(""),
        ]);
        Action::FirewallRule
            .execute(
                &args(&[
                    ("manager", "ufw"),
                    ("operation", "delete"),
                    ("port", "22"),
                    ("protocol", "udp"),
                ]),
                &seqr(r.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.calls().last().unwrap(), "ufw delete allow 22/udp");
    }

    // ---------------- ADR-037：防火墙变更的防自锁回滚 ----------------

    fn deny_lifeline_args(root: &std::path::Path) -> BTreeMap<String, String> {
        args(&[
            ("manager", "ufw"),
            ("operation", "deny"),
            ("port", "22"),
            ("zaobot_port", "20000"),
            ("data_dir", root.to_str().unwrap()),
        ])
    }

    #[tokio::test]
    async fn deny_lifeline_port_arms_revert_then_runs_ufw_deny() {
        let root = fw_temp_root("deny-lifeline");
        let r = Arc::new(
            MockRunner::new()
                .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("systemd-run", &[], CmdOutput::ok(""))
                .stub_args("ufw", &["deny"], CmdOutput::ok("")),
        );
        let out = Action::FirewallRule
            .execute(&deny_lifeline_args(&root), &dynr(r.clone()), false)
            .await
            .unwrap();

        let calls = r.calls();
        assert_eq!(
            calls
                .iter()
                .filter(|c| c.starts_with("systemd-run "))
                .count(),
            1,
            "{calls:?}"
        );
        assert!(calls.iter().any(|c| c == "ufw deny 22/tcp"), "{calls:?}");
        assert!(out.fields.contains_key("revert_id"), "{:?}", out.fields);
        assert_eq!(
            out.fields["revert_unit"],
            firewall_pending::unit_name(&out.fields["revert_id"]).unwrap()
        );
        assert!(out.fields.contains_key("revert_deadline_at"));
        let rec = firewall_pending::read_record(
            &firewall_pending::record_path(&root, &out.fields["revert_id"]).unwrap(),
        )
        .expect("命中触发集后记录必须落盘");
        assert_eq!(
            rec.forward,
            RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            }
        );
        assert_eq!(rec.trigger, "firewall_deny");
        assert_eq!(rec.manager, "ufw");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn deny_non_lifeline_port_has_no_revert() {
        let root = fw_temp_root("deny-other");
        let r = Arc::new(
            MockRunner::new()
                .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("ufw", &["deny"], CmdOutput::ok("")),
        );
        let m = args(&[
            ("manager", "ufw"),
            ("operation", "deny"),
            ("port", "8080"),
            ("zaobot_port", "20000"),
            ("data_dir", root.to_str().unwrap()),
        ]);
        let out = Action::FirewallRule
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();
        assert!(!out.fields.contains_key("revert_id"), "{:?}", out.fields);
        assert!(
            r.calls().iter().all(|c| !c.starts_with("systemd-run ")),
            "{:?}",
            r.calls()
        );
        assert!(firewall_pending::list_records(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn firewall_deny_already_present_skips_revert_for_real_and_dry() {
        let root = fw_temp_root("deny-already");
        // 变更前就有一条不限制来源的 22/tcp deny：本次没有新增限制。
        let rules = "Status: active\n\
             22/tcp DENY Anywhere\n\
             20000/tcp ALLOW Anywhere\n";
        for dry in [false, true] {
            let r = Arc::new(
                MockRunner::new()
                    .stub_args("ufw", &["status"], CmdOutput::ok(rules))
                    .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                    .stub_args("systemd-run", &[], CmdOutput::ok(""))
                    .stub_args("ufw", &["deny"], CmdOutput::ok("")),
            );
            let out = Action::FirewallRule
                .execute(&deny_lifeline_args(&root), &dynr(r.clone()), dry)
                .await
                .unwrap();

            let calls = r.calls();
            assert!(
                calls.iter().all(|c| !c.starts_with("systemd-run ")),
                "dry={dry}：已存在的 deny 不该挂回滚：{calls:?}"
            );
            assert!(
                firewall_pending::list_records(&root).is_empty(),
                "dry={dry}：不能写记录"
            );
            assert!(
                !out.fields.contains_key("revert_id"),
                "dry={dry}: {:?}",
                out.fields
            );
            assert!(out.text.contains("已存在"), "dry={dry}: {}", out.text);
            assert!(
                out.text.contains("不挂自动回滚") || out.text.contains("未挂自动回滚"),
                "dry={dry}: {}",
                out.text
            );
            if dry {
                assert!(
                    calls.iter().all(|c| !c.starts_with("ufw deny")),
                    "{calls:?}"
                );
                assert!(
                    out.plan.iter().all(|p| !p.starts_with("systemd-run ")),
                    "{:?}",
                    out.plan
                );
            } else {
                assert!(
                    calls.iter().any(|c| c == "ufw deny 22/tcp"),
                    "规则仍要执行（幂等）：{calls:?}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn deny_lifeline_port_dry_run_previews_revert_without_writing() {
        let root = fw_temp_root("deny-dry");
        let r = Arc::new(
            MockRunner::new()
                .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("ufw", &["deny"], CmdOutput::ok(""))
                .stub_args("systemd-run", &[], CmdOutput::ok("")),
        );
        let out = Action::FirewallRule
            .execute(&deny_lifeline_args(&root), &dynr(r.clone()), true)
            .await
            .unwrap();
        let calls = r.calls();
        assert!(
            calls.iter().all(|c| !c.starts_with("systemd-run ")),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.starts_with("ufw deny")),
            "{calls:?}"
        );
        assert!(firewall_pending::list_records(&root).is_empty());
        assert!(out.text.contains("自动回滚"), "{}", out.text);
        assert!(out.text.contains("300"), "{}", out.text);
        let last = out.plan.last().expect("预演应追加回滚展示串");
        assert!(last.starts_with("systemd-run --on-active=300s "), "{last}");
        assert!(last.contains("<记录 ID>"), "{last}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn arm_failure_aborts_before_running_the_rule() {
        let root = fw_temp_root("arm-fail");
        let r = Arc::new(
            MockRunner::new()
                .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args(
                    "systemd-run",
                    &[],
                    CmdOutput::fail(1, "Failed to connect to bus\n"),
                )
                .stub_args("ufw", &["deny"], CmdOutput::ok("")),
        );
        let e = Action::FirewallRule
            .execute(&deny_lifeline_args(&root), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("Failed to connect to bus"), "{e}");
        assert!(
            r.calls().iter().all(|c| !c.starts_with("ufw deny")),
            "挂不上回滚就不能改规则：{:?}",
            r.calls()
        );
        assert!(
            firewall_pending::list_records(&root).is_empty(),
            "arm 失败后不能留下孤儿记录"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn rule_failure_disarms_and_deletes_the_record() {
        let root = fw_temp_root("rule-fail");
        let r = Arc::new(
            MockRunner::new()
                .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("systemd-run", &[], CmdOutput::ok(""))
                .stub_args(
                    "ufw",
                    &["deny"],
                    CmdOutput::fail(1, "ERROR: bad rule\nsecond line\n"),
                ),
        );
        let e = Action::FirewallRule
            .execute(&deny_lifeline_args(&root), &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("ERROR: bad rule"), "{e}");
        let calls = r.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("systemctl stop zaobot-fw-revert-")),
            "{calls:?}"
        );
        assert!(
            firewall_pending::list_records(&root).is_empty(),
            "规则失败后记录必须删掉"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn firewall_rule_partial_failure_removes_the_added_deny_rule() {
        let root = fw_temp_root("fw-partial-fail");
        let running = "public (active)\n  services: ssh\n";
        let r = Arc::new(
            MockRunner::new()
                .stub_args("firewall-cmd", &["--state"], CmdOutput::ok("running\n"))
                .stub_args(
                    "firewall-cmd",
                    &["--list-all", "--permanent"],
                    CmdOutput::ok(running),
                )
                .stub_args("firewall-cmd", &["--list-all"], CmdOutput::ok(running))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("systemd-run", &[], CmdOutput::ok(""))
                .stub_args("firewall-cmd", &["--permanent"], CmdOutput::ok(""))
                .stub_args(
                    "firewall-cmd",
                    &["--reload"],
                    CmdOutput::fail(1, "ERROR: reload failed\n"),
                ),
        );
        let m = args(&[
            ("manager", "firewalld"),
            ("operation", "deny"),
            ("port", "22"),
            ("zaobot_port", "20000"),
            ("data_dir", root.to_str().unwrap()),
        ]);
        let e = Action::FirewallRule
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();

        assert!(e.contains("ERROR: reload failed"), "原始错误优先：{e}");
        assert!(e.contains("撤回部分生效的规则"), "{e}");
        let calls = r.calls();
        let remove_at = calls
            .iter()
            .position(|c| c.starts_with("firewall-cmd --permanent --remove-rich-rule="))
            .unwrap_or_else(|| panic!("部分生效后必须撤回 drop 规则：{calls:?}"));
        let reloads: Vec<usize> = calls
            .iter()
            .enumerate()
            .filter(|(_, c)| c.as_str() == "firewall-cmd --reload")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(reloads.len(), 2, "前向一次 + 撤回一次：{calls:?}");
        assert!(reloads[1] > remove_at, "撤回规则之后必须 reload：{calls:?}");
        assert!(
            firewall_pending::list_records(&root).is_empty(),
            "撤回并清理后记录必须删掉"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn firewall_rule_first_command_failure_does_not_issue_inverse() {
        let root = fw_temp_root("fw-first-fail");
        let r = Arc::new(
            MockRunner::new()
                .stub_args("firewall-cmd", &["--state"], CmdOutput::ok("running\n"))
                .stub_args("firewall-cmd", &["--list-all"], CmdOutput::ok(""))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("systemd-run", &[], CmdOutput::ok(""))
                .stub_args(
                    "firewall-cmd",
                    &["--permanent"],
                    CmdOutput::fail(1, "ERROR: add failed\n"),
                ),
        );
        let m = args(&[
            ("manager", "firewalld"),
            ("operation", "deny"),
            ("port", "22"),
            ("zaobot_port", "20000"),
            ("data_dir", root.to_str().unwrap()),
        ]);
        let e = Action::FirewallRule
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();

        assert!(e.contains("ERROR: add failed"), "{e}");
        assert!(!e.contains("撤回部分生效"), "{e}");
        let calls = r.calls();
        assert!(
            calls.iter().all(|c| !c.contains("--remove-rich-rule=")),
            "第一条就失败时没有东西可撤：{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.starts_with("ufw delete")),
            "{calls:?}"
        );
        assert!(firewall_pending::list_records(&root).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn lifeline_deny_without_data_dir_is_rejected_before_any_write() {
        let r = Arc::new(
            MockRunner::new()
                .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                .stub_args("systemd-run", &[], CmdOutput::ok(""))
                .stub_args("ufw", &["deny"], CmdOutput::ok("")),
        );
        let m = args(&[
            ("manager", "ufw"),
            ("operation", "deny"),
            ("port", "22"),
            ("zaobot_port", "20000"),
        ]);
        let e = Action::FirewallRule
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("data_dir"), "{e}");
        let calls = r.calls();
        assert!(
            calls.iter().all(|c| !c.starts_with("systemd-run ")),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.starts_with("ufw deny")),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn revert_after_secs_out_of_range_is_rejected() {
        let root = fw_temp_root("secs-range");
        for bad in ["10", "4000"] {
            let r = Arc::new(
                MockRunner::new()
                    .stub_args("ufw", &["status"], CmdOutput::ok(UFW_ACTIVE))
                    .stub_args("sshd", &["-T"], CmdOutput::ok("port 22\n"))
                    .stub_args("systemd-run", &[], CmdOutput::ok(""))
                    .stub_args("ufw", &["deny"], CmdOutput::ok("")),
            );
            let mut m = deny_lifeline_args(&root);
            m.insert("revert_after_secs".into(), bad.into());
            let e = Action::FirewallRule
                .execute(&m, &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(e.contains("revert_after_secs"), "{bad}: {e}");
            let calls = r.calls();
            assert!(calls.iter().all(|c| !c.starts_with("systemd-run ")));
            assert!(calls.iter().all(|c| !c.starts_with("ufw deny")));
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn enable_arms_the_revert_timer_before_touching_the_firewall() {
        let root = fw_temp_root("enable-arm-first");
        let r = seq(vec![
            CmdOutput::ok("Status: inactive\n"),
            CmdOutput::ok(""),
            CmdOutput::ok("port 2222\n"),
            CmdOutput::ok(""), // systemd-run
            CmdOutput::ok(""),
            CmdOutput::ok(""),
            CmdOutput::ok(""),
        ]);
        let mut m = toggle_args("ufw", true, Some("20000"));
        m.insert("data_dir".into(), root.to_string_lossy().into_owned());
        let out = toggle(&m, &r, false, &|_| true).await.unwrap();

        let calls = r.calls();
        let arm_at = calls
            .iter()
            .position(|c| c.starts_with("systemd-run "))
            .expect("启用路径必须挂定时器");
        let enable_at = calls
            .iter()
            .position(|c| c == "ufw --force enable")
            .expect("必须真的启用");
        assert!(arm_at < enable_at, "{calls:?}");
        assert!(out.fields.contains_key("revert_id"), "{:?}", out.fields);
        assert!(
            firewall_pending::record_path(&root, &out.fields["revert_id"])
                .unwrap()
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn revert_confirm_stops_the_timer_and_deletes_the_record() {
        let root = fw_temp_root("confirm");
        let id = "0123456789abcdef";
        let rec = write_fw_record(
            &root,
            id,
            "ufw",
            RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
        );
        let r = Arc::new(MockRunner::new().stub_args("systemctl", &["stop"], CmdOutput::ok("")));
        let m = args(&[("id", id), ("data_dir", root.to_str().unwrap())]);
        let out = Action::FirewallRevertConfirm
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();

        assert_eq!(
            r.calls(),
            vec![format!("systemctl stop {}.timer", rec.unit)]
        );
        assert!(!firewall_pending::record_path(&root, id).unwrap().exists());
        assert_eq!(out.fields["id"], id);
        assert_eq!(out.fields["trigger"], "firewall_deny");
        assert_eq!(out.fields["applied"], "true");
        assert!(out.fields["skipped"].is_empty(), "{:?}", out.fields);
        assert_eq!(out.fields["unit"], rec.unit);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn revert_now_skips_when_the_forward_rule_is_gone() {
        let root = fw_temp_root("revert-skip");
        let id = "1111111111111111";
        write_fw_record(
            &root,
            id,
            "ufw",
            RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
        );
        let r = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["stop"], CmdOutput::ok(""))
                .stub_args(
                    "ufw",
                    &["status"],
                    CmdOutput::ok("Status: active\n22/tcp ALLOW Anywhere\n"),
                )
                .stub_args("ufw", &["allow"], CmdOutput::ok("")),
        );
        let m = args(&[("id", id), ("data_dir", root.to_str().unwrap())]);
        let out = Action::FirewallRevertNow
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();

        assert_eq!(out.fields["skipped"], "forward_not_applied");
        assert_eq!(out.fields["applied"], "false");
        assert!(
            r.calls().iter().all(|c| !c.starts_with("ufw allow")),
            "正向规则已不在时不能重新放行：{:?}",
            r.calls()
        );
        assert!(!firewall_pending::record_path(&root, id).unwrap().exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn revert_now_applies_the_inverse_rule_and_deletes_the_record() {
        let root = fw_temp_root("revert-apply");
        let id = "2222222222222222";
        write_fw_record(
            &root,
            id,
            "ufw",
            RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
        );
        let r = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["stop"], CmdOutput::ok(""))
                .stub_args(
                    "ufw",
                    &["status"],
                    CmdOutput::ok("Status: active\n22/tcp DENY Anywhere\n"),
                )
                .stub_args("ufw", &["delete"], CmdOutput::ok("")),
        );
        let m = args(&[("id", id), ("data_dir", root.to_str().unwrap())]);
        let out = Action::FirewallRevertNow
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();

        assert!(
            r.calls().iter().any(|c| c == "ufw delete deny 22/tcp"),
            "{:?}",
            r.calls()
        );
        assert!(
            r.calls().iter().all(|c| !c.starts_with("ufw allow")),
            "回滚必须是删除 drop 规则，不是追加 allow：{:?}",
            r.calls()
        );
        assert!(!firewall_pending::record_path(&root, id).unwrap().exists());
        assert_eq!(out.fields["applied"], "true");
        assert!(out.fields["skipped"].is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn revert_now_firewalld_deletes_the_deny_rich_rule() {
        let root = fw_temp_root("revert-firewalld");
        let id = "4444444444444444";
        write_fw_record(
            &root,
            id,
            "firewalld",
            RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
        );
        let running = "public (active)\n\
             rich rules:\n\
             \x20       rule family=\"ipv4\" port port=\"22\" protocol=\"tcp\" drop comment \"zaobot\"\n";
        let r = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["stop"], CmdOutput::ok(""))
                .stub_args("firewall-cmd", &["--state"], CmdOutput::ok("running\n"))
                .stub_args(
                    "firewall-cmd",
                    &["--list-all", "--permanent"],
                    CmdOutput::ok(running),
                )
                .stub_args("firewall-cmd", &["--list-all"], CmdOutput::ok(running))
                .stub_args("firewall-cmd", &["--permanent"], CmdOutput::ok(""))
                .stub_args("firewall-cmd", &["--reload"], CmdOutput::ok("")),
        );
        let m = args(&[("id", id), ("data_dir", root.to_str().unwrap())]);
        let out = Action::FirewallRevertNow
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap();

        let calls = r.calls();
        let remove = calls
            .iter()
            .find(|c| c.starts_with("firewall-cmd --permanent --remove-rich-rule="))
            .unwrap_or_else(|| panic!("缺少 remove-rich-rule：{calls:?}"));
        assert_eq!(
            remove,
            "firewall-cmd --permanent --remove-rich-rule=rule family=\"ipv4\" port port=\"22\" protocol=\"tcp\" drop comment \"zaobot\""
        );
        assert!(
            calls.iter().any(|c| c == "firewall-cmd --reload"),
            "{calls:?}"
        );
        assert!(
            calls.iter().all(|c| !c.contains("--add-rich-rule=")),
            "回滚不能新增 accept 规则：{calls:?}"
        );
        assert!(!firewall_pending::record_path(&root, id).unwrap().exists());
        assert_eq!(out.fields["applied"], "true");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn revert_now_probe_failure_keeps_the_record() {
        let root = fw_temp_root("revert-probe-fail");
        let id = "5555555555555555";
        write_fw_record(
            &root,
            id,
            "ufw",
            RevertOp::FirewallRule {
                operation: "deny".into(),
                port: 22,
                protocol: "tcp".into(),
                from: None,
            },
        );
        let r = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["stop"], CmdOutput::ok(""))
                .stub_args(
                    "ufw",
                    &["status"],
                    CmdOutput::ok("ERROR: You need to be root when using ufw as a normal user.\n"),
                ),
        );
        let m = args(&[("id", id), ("data_dir", root.to_str().unwrap())]);
        let e = Action::FirewallRevertNow
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();

        assert!(e.contains("无法探测防火墙状态"), "{e}");
        assert!(e.contains(id), "错误文本要带记录 ID：{e}");
        assert!(
            firewall_pending::record_path(&root, id).unwrap().exists(),
            "探测失败必须保留记录，等维护循环重试"
        );
        assert!(
            r.calls()
                .iter()
                .all(|c| !c.starts_with("ufw delete") && !c.starts_with("ufw allow")),
            "{:?}",
            r.calls()
        );
        assert!(
            r.calls()
                .iter()
                .all(|c| !c.starts_with("firewall-cmd --permanent")),
            "{:?}",
            r.calls()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn revert_now_missing_record_is_an_error() {
        let root = fw_temp_root("revert-missing");
        let r = runner();
        let m = args(&[
            ("id", "3333333333333333"),
            ("data_dir", root.to_str().unwrap()),
        ]);
        let e = Action::FirewallRevertNow
            .execute(&m, &dynr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("记录不存在") || e.contains("不存在"), "{e}");
        assert!(r.calls().is_empty(), "{:?}", r.calls());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn revert_actions_require_reauth_and_are_writes() {
        for name in ["firewall_revert_confirm", "firewall_revert_now"] {
            assert!(is_known_action(name), "{name} 没注册");
            assert!(action_requires_reauth(name), "{name} 必须再认证");
            assert!(Action::parse(name).unwrap().is_write(), "{name} 是写动作");
        }
        assert!(action_requires_reauth("firewall_rule"));
        assert!(!action_requires_reauth("firewall_status"));
    }

    /// sshd 端口的回退顺序：`sshd -T` 的输出与主配置的 `Port` 行都要能解析；
    /// 两边都拿不到时由 `ssh_ports` 落到 22。
    #[test]
    fn ssh_port_parsing_handles_effective_output_and_config_lines() {
        assert_eq!(
            parse_sshd_t("port 2222\npermitrootlogin no\nport 2200\n"),
            vec![2222, 2200]
        );
        assert_eq!(
            parse_ssh_config_ports("# Port 22\nPort 2222\n  port 2200  # 备用\n"),
            vec![2222, 2200]
        );
        assert!(parse_sshd_t("permitrootlogin no\n").is_empty());
    }

    // ---------- SSH ----------

    fn ssh_root(tag: &str, main: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("zaobot-ssh-act-{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/ssh")).unwrap();
        std::fs::create_dir_all(root.join("root/.ssh")).unwrap();
        std::fs::write(root.join("etc/ssh/sshd_config"), main).unwrap();
        root
    }

    fn ssh_cfg(root: &std::path::Path, mock: &Arc<MockRunner>) -> SshConfigRoot {
        SshConfigRoot::new(root, dynr(mock.clone()))
    }

    fn ssh_data_dir(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("zaobot-ssh-data-{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// SSH 动作的通用成功桩：检测服务、sshd -t、systemd-run、reload 全部成功。
    fn ssh_ok_runner() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_ok("sshd", "")
                .stub_ok("systemd-run", "")
                .stub_ok("systemctl", "active\n"),
        )
    }

    /// 写一份只含 root + 一个普通用户的 passwd，并建好该用户的 home。
    fn ssh_user_passwd(root: &std::path::Path, user: &str) {
        std::fs::create_dir_all(root.join("home").join(user)).unwrap();
        std::fs::write(
            root.join("etc/passwd"),
            format!(
                "root:x:0:0:root:/root:/bin/bash\n\
                 {user}:x:1000:1000:{user}:/home/{user}:/bin/bash\n"
            ),
        )
        .unwrap();
    }

    const SSH_TEST_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyBlob admin@test";

    #[test]
    fn ssh_actions_are_registered_with_correct_read_write_flags() {
        for name in [
            "ssh_status",
            "ssh_harden",
            "ssh_port_set",
            "ssh_key_add",
            "ssh_key_remove",
            "ssh_session_terminate",
        ] {
            assert!(is_known_action(name), "{name} 没注册");
        }
        assert!(!Action::SshStatus.is_write(), "读动作不该被当成写");
        for action in [
            Action::SshHarden,
            Action::SshPortSet,
            Action::SshKeyAdd,
            Action::SshKeyRemove,
            Action::SshSessionTerminate,
        ] {
            assert!(action.is_write(), "{action:?} 是写动作");
        }
    }

    #[tokio::test]
    async fn ssh_harden_dry_renders_lines_and_requires_at_least_one_change() {
        let root = ssh_root(
            "harden-dry",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let mock = runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let empty = args(&[]);
        let err = ssh_harden_with(&Args::new(&empty), true, &cfg, &r)
            .await
            .unwrap_err();
        assert!(err.contains("至少提供一项"), "{err}");

        let m = args(&[("permit_root_login", "no")]);
        let out = ssh_harden_with(&Args::new(&m), true, &cfg, &r)
            .await
            .unwrap();
        assert!(
            out.plan.iter().any(|p| p.contains("PermitRootLogin no")),
            "预演要显示将写入的行：{:?}",
            out.plan
        );
        assert!(out.plan.iter().any(|p| p == "sshd -t"));
        assert!(
            out.plan
                .iter()
                .any(|p| p.contains("systemd-run") && p.contains("access-revert")),
            "预演要显示自动回滚定时器命令：{:?}",
            out.plan
        );
        assert!(
            out.text.contains("秒内没有新的面板/SSH 登录将自动回滚"),
            "预演文案要说明防自锁回滚：{}",
            out.text
        );
        assert_eq!(out.fields["revert_after_secs"], "600", "默认 600 秒");
        assert!(
            !mock.calls().iter().any(|c| c.starts_with("systemd-run")),
            "预演不能挂定时器：{:?}",
            mock.calls()
        );
        assert!(
            !root.join("etc/ssh/sshd_config.d/00-zaobot.conf").exists(),
            "预演绝不能写文件"
        );
        assert!(
            !mock
                .calls()
                .iter()
                .any(|c| c.starts_with("systemctl reload")),
            "预演不能 reload：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn ssh_harden_dry_shows_allowusers_line_and_list_field() {
        let root = ssh_root(
            "harden-allow-dry",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let mock = runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[("allowed_sources", "203.0.113.0/24,\n2001:0DB8::/32")]);
        let out = ssh_harden_with(&Args::new(&m), true, &cfg, &r)
            .await
            .unwrap();
        assert!(
            out.plan
                .iter()
                .any(|p| p.contains("AllowUsers *@203.0.113.0/24 *@2001:db8::/32")),
            "预演要显示将写入的 AllowUsers 行：{:?}",
            out.plan
        );
        assert_eq!(
            out.fields["allowed_sources"],
            r#"["203.0.113.0/24","2001:db8::/32"]"#
        );

        // 只有分隔符没有条目：不能让「手滑输入逗号」变成清空白名单。
        let junk = args(&[("allowed_sources", ", ,")]);
        let err = ssh_harden_with(&Args::new(&junk), true, &cfg, &r)
            .await
            .unwrap_err();
        assert!(err.contains("没有任何有效条目"), "{err}");

        assert!(
            !root.join("etc/ssh/sshd_config.d/00-zaobot.conf").exists(),
            "预演不能写文件"
        );
        assert!(
            !mock.calls().iter().any(|c| c == "sshd -t"),
            "预演不能执行 sshd -t：{:?}",
            mock.calls()
        );
    }

    /// 真实执行带允许来源：写配置、sshd -t、reload 都走既有路径，
    /// 防失联快照与定时器照常生效。
    #[tokio::test]
    async fn ssh_harden_real_apply_with_allowlist_runs_sshd_t_reload_and_anti_lockout() {
        let root = ssh_root(
            "harden-allow-apply",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let data = ssh_data_dir("harden-allow-apply");
        let mock = ssh_ok_runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("allowed_sources", "10.0.0.0/8\n192.168.0.0/16"),
            ("revert_after_secs", "120"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let out = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap();

        let text = std::fs::read_to_string(root.join("etc/ssh/sshd_config.d/00-zaobot.conf"))
            .expect("必须写入 drop-in");
        assert!(
            text.contains("AllowUsers *@10.0.0.0/8 *@192.168.0.0/16"),
            "{text}"
        );
        assert_eq!(
            out.fields["allowed_sources"],
            r#"["10.0.0.0/8","192.168.0.0/16"]"#
        );

        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c == "sshd -t"),
            "必须校验配置：{calls:?}"
        );
        assert!(
            calls.iter().any(|c| c == "systemctl reload ssh"),
            "必须 reload：{calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.starts_with("systemd-run")),
            "必须挂自动回滚定时器：{calls:?}"
        );
        let recs = access_pending::list_records(&data);
        assert_eq!(recs.len(), 1, "防失联记录必须保留");
        assert_eq!(out.fields["revert_id"], recs[0].id);
        assert!(out.fields.contains_key("revert_unit"));
        assert!(out.fields.contains_key("revert_deadline_at"));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 清空允许来源也必须走 ssh_harden 的快照：快照里要有变更前的 drop-in。
    #[tokio::test]
    async fn ssh_harden_clear_allowlist_goes_through_snapshot_and_removes_line() {
        let root = ssh_root(
            "harden-allow-clear",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let dropin = root.join("etc/ssh/sshd_config.d/00-zaobot.conf");
        std::fs::create_dir_all(dropin.parent().unwrap()).unwrap();
        std::fs::write(&dropin, "AllowUsers *@10.0.0.0/8\n").unwrap();
        let data = ssh_data_dir("harden-allow-clear");
        let mock = ssh_ok_runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("allowed_sources", "none"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let out = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap();

        assert_eq!(out.fields["allowed_sources"], "[]");
        let text = std::fs::read_to_string(&dropin).unwrap();
        assert!(
            !text.contains("AllowUsers"),
            "清空后不能留 AllowUsers：{text}"
        );
        assert!(text.contains("zaobot begin"), "{text}");

        let recs = access_pending::list_records(&data);
        assert_eq!(recs.len(), 1, "清空同样要有防失联记录");
        let snap = recs[0]
            .files
            .iter()
            .find(|f| f.path.ends_with("00-zaobot.conf"))
            .expect("必须快照面板 drop-in");
        assert!(snap.existed, "清空前 drop-in 已存在");
        assert_eq!(
            std::fs::read(
                access_pending::snapshot_dir(&data, &recs[0].id)
                    .unwrap()
                    .join("00-zaobot.conf")
            )
            .unwrap(),
            b"AllowUsers *@10.0.0.0/8\n",
            "快照必须是清空前的原内容"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 主机已有 AllowUsers/AllowGroups：动作在写配置前拒绝，并清掉已挂的定时器
    /// 与记录（arm 发生在 apply 之前）。
    #[tokio::test]
    async fn ssh_harden_refuses_external_allowusers_before_writing() {
        let root = ssh_root(
            "harden-external-acl",
            "Include /etc/ssh/sshd_config.d/*.conf\nAllowUsers deploy\n",
        );
        let data = ssh_data_dir("harden-external-acl");
        let mock = ssh_ok_runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("allowed_sources", "10.0.0.0/8"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let err = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap_err();
        assert!(err.contains("AllowUsers"), "{err}");
        assert!(err.contains("手工合并"), "{err}");
        assert!(
            !root.join("etc/ssh/sshd_config.d/00-zaobot.conf").exists(),
            "拒绝时不能写配置"
        );
        let leftovers = std::fs::read_dir(access_pending::pending_dir(&data))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "拒绝后要清掉记录与快照");
        assert!(
            !mock.calls().iter().any(|c| c == "systemctl reload ssh"),
            "拒绝时不能 reload：{:?}",
            mock.calls()
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn ssh_port_set_dry_puts_firewall_before_config_commands() {
        let root = ssh_root(
            "port-dry",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("ufw", "Status: active\n")
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[("port", "2222")]);
        let out = ssh_port_set_with(&Args::new(&m), true, &cfg, &r)
            .await
            .unwrap();
        assert_eq!(out.plan[0], "ufw allow 2222/tcp", "{:?}", out.plan);
        let write = out
            .plan
            .iter()
            .position(|p| p.contains("Port 2222"))
            .expect("预演要显示 Port 2222");
        let check = out
            .plan
            .iter()
            .position(|p| p == "sshd -t")
            .expect("预演要显示 sshd -t");
        assert!(0 < write && write < check, "{:?}", out.plan);
        assert!(!root.join("etc/ssh/sshd_config.d/00-zaobot.conf").exists());
        assert!(
            !mock
                .calls()
                .iter()
                .any(|c| c.starts_with("ufw allow") || c.starts_with("systemctl reload")),
            "预演不能执行写命令：{:?}",
            mock.calls()
        );
    }

    /// ADR-057：真实加固前先快照、写记录、挂定时器，成功路径保留记录并
    /// 在输出里给出 revert_id / revert_unit / revert_deadline_at。
    #[tokio::test]
    async fn ssh_harden_real_apply_arms_dead_man_and_reports_revert_fields() {
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n";
        let root = ssh_root("harden-apply", main);
        let data = ssh_data_dir("harden-apply");
        let mock = ssh_ok_runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("permit_root_login", "no"),
            ("revert_after_secs", "60"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let out = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap();

        let dropin = root.join("etc/ssh/sshd_config.d/00-zaobot.conf");
        assert!(dropin.is_file(), "真实执行必须写入配置");
        let recs = access_pending::list_records(&data);
        assert_eq!(recs.len(), 1, "成功后记录必须保留等待确认");
        let rec = &recs[0];
        assert_eq!(rec.trigger, "ssh_harden");
        assert_eq!(rec.service, "ssh");
        assert_eq!(rec.deadline_at - rec.created_at, 60);
        assert_eq!(rec.attempts, 0);
        assert_eq!(rec.files.len(), 2);
        assert!(rec.files[0].existed, "主配置变更前存在");
        assert!(!rec.files[1].existed, "drop-in 变更前不存在");
        assert_eq!(
            std::fs::read(
                access_pending::snapshot_dir(&data, &rec.id)
                    .unwrap()
                    .join("sshd_config")
            )
            .unwrap(),
            main.as_bytes(),
            "快照必须是变更前的原始内容"
        );

        assert_eq!(out.fields["revert_id"], rec.id);
        assert_eq!(out.fields["revert_unit"], rec.unit);
        assert_eq!(
            out.fields["revert_deadline_at"],
            rec.deadline_at.to_string()
        );
        assert!(
            out.text.contains("60 秒内没有新的面板/SSH 登录将自动回滚"),
            "成功文案要提示自动回滚：{}",
            out.text
        );

        let calls = mock.calls();
        let arm_at = calls
            .iter()
            .position(|c| c.starts_with("systemd-run"))
            .expect("必须挂定时器");
        assert!(calls[arm_at].contains("access-revert"), "{}", calls[arm_at]);
        assert!(
            calls[arm_at].contains(&format!("--unit={}", rec.unit)),
            "{}",
            calls[arm_at]
        );
        let reload_at = calls
            .iter()
            .position(|c| c == "systemctl reload ssh")
            .expect("必须 reload ssh");
        assert!(
            arm_at < reload_at,
            "定时器必须在写配置与 reload 之前挂上：{calls:?}"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// arm 失败时正向变更一条都不能执行：配置不写、记录与快照清干净。
    #[tokio::test]
    async fn ssh_harden_arm_failure_aborts_before_writing_config() {
        let root = ssh_root(
            "harden-arm-fail",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let data = ssh_data_dir("harden-arm-fail");
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("sshd", "")
                .stub("systemd-run", CmdOutput::fail(1, "no bus\n"))
                .stub_ok("systemctl", "active\n"),
        );
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("permit_root_login", "no"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let err = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap_err();
        assert!(err.contains("无法挂自动回滚定时器"), "{err}");
        assert!(
            !root.join("etc/ssh/sshd_config.d/00-zaobot.conf").exists(),
            "arm 失败时不能写配置"
        );
        let leftovers = std::fs::read_dir(access_pending::pending_dir(&data))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "arm 失败要把记录与快照一起清掉");
        assert!(
            !mock.calls().iter().any(|c| c == "systemctl reload ssh"),
            "arm 失败时不能 reload：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// apply 失败（reload 不过）时 sshconf 自己回滚配置；动作层负责停定时器、
    /// 删记录与快照，不能让定时器在配置已恢复后再跑一次。
    #[tokio::test]
    async fn ssh_harden_apply_failure_disarms_and_deletes_the_record() {
        let root = ssh_root(
            "harden-apply-fail",
            "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n",
        );
        let data = ssh_data_dir("harden-apply-fail");
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("sshd", "")
                .stub_ok("systemd-run", "")
                .stub_ok("systemctl", "active\n")
                .stub_args(
                    "systemctl",
                    &["reload"],
                    CmdOutput::fail(1, "reload failed\n"),
                ),
        );
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("permit_root_login", "no"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let err = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap_err();
        assert!(err.contains("reload"), "{err}");
        let leftovers = std::fs::read_dir(access_pending::pending_dir(&data))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "apply 失败要删记录与快照");
        assert!(
            mock.calls()
                .iter()
                .any(|c| c.starts_with("systemctl stop zaobot-access-revert-")),
            "apply 失败要停定时器：{:?}",
            mock.calls()
        );
        assert!(
            !root.join("etc/ssh/sshd_config.d/00-zaobot.conf").exists(),
            "sshconf 回滚后不能留下新建的 drop-in"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    /// v1 只覆盖 port/harden：公钥增删不挂定时器、不建 access-pending。
    /// 快照阶段失败（配置是软链）：不挂定时器、不写配置，快照目录清干净。
    #[cfg(unix)]
    #[tokio::test]
    async fn ssh_harden_refuses_symlinked_config_and_cleans_snapshot_dir() {
        let main = "Include /etc/ssh/sshd_config.d/*.conf\nPort 22\n";
        let root = ssh_root("harden-symlink", main);
        let config = root.join("etc/ssh/sshd_config");
        std::fs::remove_file(&config).unwrap();
        std::fs::write(root.join("etc/ssh/real.conf"), main).unwrap();
        std::os::unix::fs::symlink(root.join("etc/ssh/real.conf"), &config).unwrap();
        let data = ssh_data_dir("harden-symlink");
        let mock = ssh_ok_runner();
        let cfg = ssh_cfg(&root, &mock);
        let r = dynr(mock.clone());

        let m = args(&[
            ("permit_root_login", "no"),
            ("data_dir", data.to_str().unwrap()),
        ]);
        let err = ssh_harden_with(&Args::new(&m), false, &cfg, &r)
            .await
            .unwrap_err();
        assert!(err.contains("软链"), "{err}");
        let leftovers = std::fs::read_dir(access_pending::pending_dir(&data))
            .map(|it| it.count())
            .unwrap_or(0);
        assert_eq!(leftovers, 0, "快照失败要把半成品目录清掉");
        assert!(
            !mock.calls().iter().any(|c| c.starts_with("systemd-run")),
            "快照失败不能挂定时器：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn ssh_key_add_does_not_arm_access_revert() {
        let root = ssh_root("key-no-arm", "Port 22\n");
        let data = ssh_data_dir("key-no-arm");
        let mock = ssh_ok_runner();
        let cfg = ssh_cfg(&root, &mock);

        let m = args(&[
            ("pubkey", SSH_TEST_KEY),
            ("data_dir", data.to_str().unwrap()),
        ]);
        ssh_key_add_with(&Args::new(&m), false, &cfg).await.unwrap();
        assert!(
            !access_pending::pending_dir(&data).exists(),
            "公钥动作不能创建待回滚记录"
        );
        assert!(
            !mock.calls().iter().any(|c| c.starts_with("systemd-run")),
            "公钥动作不能挂定时器：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn ssh_key_add_dry_does_not_create_dot_ssh_and_masks_blob() {
        let root = ssh_root("key-add-dry", "Port 22\n");
        std::fs::remove_dir_all(root.join("root/.ssh")).unwrap();
        let mock = runner();
        let cfg = ssh_cfg(&root, &mock);

        let m = args(&[("pubkey", SSH_TEST_KEY)]);
        let out = ssh_key_add_with(&Args::new(&m), true, &cfg).await.unwrap();
        assert!(!root.join("root/.ssh").exists(), "预演不能建目录");
        assert!(out.plan[0].contains("ssh-ed25519"));
        assert!(
            !out.plan[0].contains("AAAAC3NzaC1lZDI1NTE5"),
            "预览只显示类型与注释：{}",
            out.plan[0]
        );
    }

    #[tokio::test]
    async fn ssh_key_remove_dry_masks_key_and_leaves_file_alone() {
        let root = ssh_root("key-remove-dry", "Port 22\n");
        let keys = root.join("root/.ssh/authorized_keys");
        std::fs::write(&keys, format!("{SSH_TEST_KEY}\n")).unwrap();
        let mock = runner();
        let cfg = ssh_cfg(&root, &mock);

        let m = args(&[("index", "1")]);
        let out = ssh_key_remove_with(&Args::new(&m), true, &cfg)
            .await
            .unwrap();
        assert!(out.text.contains("ssh-ed25519"));
        assert!(
            !out.text.contains("AAAAC3NzaC1lZDI1NTE5"),
            "删除预演不能把公钥本体吐出来：{}",
            out.text
        );
        assert_eq!(
            std::fs::read_to_string(&keys).unwrap(),
            format!("{SSH_TEST_KEY}\n")
        );

        let bad = args(&[("index", "2")]);
        assert!(
            ssh_key_remove_with(&Args::new(&bad), true, &cfg)
                .await
                .unwrap_err()
                .contains("越界")
        );
    }

    #[tokio::test]
    async fn ssh_key_add_dry_with_user_uses_user_path_and_keeps_root_default() {
        let root = ssh_root("key-add-user-dry", "Port 22\n");
        ssh_user_passwd(&root, "alice");
        let mock = runner();
        let cfg = ssh_cfg(&root, &mock);

        let m = args(&[("pubkey", SSH_TEST_KEY), ("user", "alice")]);
        let out = ssh_key_add_with(&Args::new(&m), true, &cfg).await.unwrap();
        assert_eq!(out.fields["user"], "alice");
        assert!(
            out.fields["path"].ends_with("/home/alice/.ssh/authorized_keys"),
            "{:?}",
            out.fields
        );
        assert!(out.text.contains("用户 alice"), "{}", out.text);
        assert!(
            out.plan[0].contains("home/alice/.ssh/authorized_keys"),
            "{:?}",
            out.plan
        );
        assert!(!root.join("home/alice/.ssh").exists(), "预演不能建目录");

        // 不带 user：字段标 root，文案与路径保持旧行为。
        let m = args(&[("pubkey", SSH_TEST_KEY)]);
        let out = ssh_key_add_with(&Args::new(&m), true, &cfg).await.unwrap();
        assert_eq!(out.fields["user"], "root");
        assert_eq!(out.fields["path"], cfg.key_path());
        assert_eq!(
            out.text,
            format!(
                "将向 {} 追加公钥 {}",
                cfg.key_path(),
                "ssh-ed25519 … admin@test"
            )
        );
    }

    #[tokio::test]
    async fn ssh_key_remove_dry_with_user_masks_key_and_leaves_file_alone() {
        let root = ssh_root("key-remove-user-dry", "Port 22\n");
        ssh_user_passwd(&root, "alice");
        let keys = root.join("home/alice/.ssh/authorized_keys");
        std::fs::create_dir_all(keys.parent().unwrap()).unwrap();
        std::fs::write(&keys, format!("{SSH_TEST_KEY}\n")).unwrap();
        let mock = runner();
        let cfg = ssh_cfg(&root, &mock);

        let m = args(&[("index", "1"), ("user", "alice")]);
        let out = ssh_key_remove_with(&Args::new(&m), true, &cfg)
            .await
            .unwrap();
        assert_eq!(out.fields["user"], "alice");
        assert!(
            out.fields["path"].ends_with("/home/alice/.ssh/authorized_keys"),
            "{:?}",
            out.fields
        );
        assert!(out.text.contains("用户 alice"), "{}", out.text);
        assert!(
            !out.text.contains("AAAAC3NzaC1lZDI1NTE5"),
            "删除预演不能把公钥本体吐出来：{}",
            out.text
        );
        assert_eq!(
            std::fs::read_to_string(&keys).unwrap(),
            format!("{SSH_TEST_KEY}\n")
        );

        // 不带 user：沿用 root 路径与旧文案。
        std::fs::write(
            root.join("root/.ssh/authorized_keys"),
            format!("{SSH_TEST_KEY}\n"),
        )
        .unwrap();
        let m = args(&[("index", "1")]);
        let out = ssh_key_remove_with(&Args::new(&m), true, &cfg)
            .await
            .unwrap();
        assert_eq!(out.fields["user"], "root");
        assert_eq!(out.fields["path"], cfg.key_path());
        assert_eq!(
            out.text,
            format!(
                "将从 {} 删除第 1 把公钥：ssh-ed25519 … admin@test",
                cfg.key_path()
            )
        );
    }

    #[tokio::test]
    async fn ssh_status_action_reports_fields_even_in_dry_mode() {
        let root = ssh_root("status-action", "Port 22\n");
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "sshd",
                    &["-T"],
                    CmdOutput::ok("port 2222\npermitrootlogin no\npasswordauthentication no\n"),
                )
                .stub_args("systemctl", &["is-active"], CmdOutput::ok("active\n")),
        );
        let cfg = ssh_cfg(&root, &mock);

        let out = ssh_status(&cfg).await.unwrap();
        assert_eq!(out.fields["port"], "2222");
        assert_eq!(out.fields["source"], "sshd -T");
        assert_eq!(out.fields["permit_root_login"], "no");
        assert!(out.fields["json"].contains("\"port\":2222"));
        // 读动作没有 dry 分支：dispatch 与直接调用走同一条路径。
        assert!(!Action::SshStatus.is_write());
    }

    // ---------- SSH 会话终止（C34-01） ----------

    const WHO_PTS0: &str = "root     pts/0        2026-12-07 10:00   .         1234 (1.2.3.4)\n";
    const WHO_EMPTY: &str = "";

    #[test]
    fn valid_session_tty_only_accepts_pts_and_tty_whitelists() {
        for ok in ["pts/0", "pts/12345", "tty1", "tty123"] {
            assert!(valid_session_tty(ok), "{ok} 应被接受");
        }
        for bad in [
            "pts/",
            "pts/123456",
            "pts/0/..",
            "pts/../0",
            "tty 1",
            "tty;rm",
            "tty1234",
            "/dev/pts/0",
            "",
            "pts/0 ",
            "PTS/0",
        ] {
            assert!(!valid_session_tty(bad), "{bad} 应被拒绝");
        }
    }

    #[tokio::test]
    async fn ssh_session_terminate_dry_plan_is_read_only() {
        let mock = Arc::new(MockRunner::new().stub_ok("who", WHO_PTS0).stub_args(
            "loginctl",
            &["list-sessions"],
            CmdOutput::ok("2 1000 root seat0 pts/0\n"),
        ));
        let m = args(&[("tty", "pts/0")]);
        let out = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), true)
            .await
            .unwrap();
        assert_eq!(out.fields["tty"], "pts/0");
        assert_eq!(out.fields["user"], "root");
        assert_eq!(out.fields["session_id"], "2");
        assert_eq!(out.plan, vec!["loginctl terminate-session 2".to_string()]);
        assert!(out.text.contains("pts/0"), "{}", out.text);

        let calls = mock.calls();
        assert!(
            !calls.iter().any(|c| c.contains("terminate-session")),
            "预演不能发送 loginctl terminate-session：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("pkill")),
            "预演不能发送 pkill：{calls:?}"
        );
        assert!(
            calls.contains(&"loginctl list-sessions --no-legend".to_string()),
            "预演可以只读查询 session id：{calls:?}"
        );
    }

    #[tokio::test]
    async fn ssh_session_terminate_prefers_loginctl() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_seq(
                    "who",
                    vec![CmdOutput::ok(WHO_PTS0), CmdOutput::ok(WHO_EMPTY)],
                )
                .stub_args(
                    "loginctl",
                    &["list-sessions"],
                    CmdOutput::ok("2 1000 root seat0 pts/0\n"),
                )
                .stub_args("loginctl", &["terminate-session"], CmdOutput::ok("")),
        );
        let m = args(&[("tty", "pts/0")]);
        let out = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["method"], "loginctl");
        assert_eq!(out.fields["session_id"], "2");
        assert_eq!(out.fields["user"], "root");
        assert_eq!(out.fields["terminated"], "true");

        let calls = mock.calls();
        assert_eq!(calls.first().map(String::as_str), Some("who -u --ips"));
        assert!(
            calls.iter().any(|c| c == "loginctl terminate-session 2"),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.starts_with("pkill")), "{calls:?}");
    }

    #[tokio::test]
    async fn ssh_session_terminate_falls_back_when_loginctl_has_no_match() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_seq(
                    "who",
                    vec![CmdOutput::ok(WHO_PTS0), CmdOutput::ok(WHO_EMPTY)],
                )
                .stub_args(
                    "loginctl",
                    &["list-sessions"],
                    CmdOutput::ok("9 1000 root seat0 tty1\n"),
                )
                .stub_ok("pkill", ""),
        );
        let m = args(&[("tty", "pts/0")]);
        let out = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["method"], "pkill");
        assert!(!out.fields.contains_key("session_id"));
        assert!(
            mock.calls().iter().any(|c| c == "pkill -TERM -t pts/0"),
            "{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn ssh_session_terminate_falls_back_when_loginctl_terminate_fails() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_seq(
                    "who",
                    vec![CmdOutput::ok(WHO_PTS0), CmdOutput::ok(WHO_EMPTY)],
                )
                .stub_args(
                    "loginctl",
                    &["list-sessions"],
                    CmdOutput::ok("2 1000 root seat0 pts/0\n"),
                )
                .stub_args(
                    "loginctl",
                    &["terminate-session"],
                    CmdOutput::fail(1, "denied"),
                )
                .stub_ok("pkill", ""),
        );
        let m = args(&[("tty", "pts/0")]);
        let out = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["method"], "pkill");
        let calls = mock.calls();
        assert!(calls.iter().any(|c| c == "loginctl terminate-session 2"));
        assert!(
            calls.iter().any(|c| c == "pkill -TERM -t pts/0"),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn ssh_session_terminate_refuses_tty_not_in_who_list() {
        let mock = Arc::new(MockRunner::new().stub_ok("who", "root tty1 2026-12-07 10:00\n"));
        let m = args(&[("tty", "pts/0")]);
        let err = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("已不存在或不在当前登录列表"), "{err}");
        let calls = mock.calls();
        assert!(
            !calls
                .iter()
                .any(|c| c.starts_with("loginctl") || c.starts_with("pkill")),
            "未确认的 tty 不能发出终止命令：{calls:?}"
        );
    }

    #[tokio::test]
    async fn ssh_session_terminate_fails_when_who_is_unavailable() {
        let mock = runner();
        let m = args(&[("tty", "pts/0")]);
        let err = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("who 不可用"), "{err}");
        let calls = mock.calls();
        assert_eq!(
            calls,
            vec!["who -u --ips".to_string(), "who -u".to_string()],
            "两次探测都失败后不能继续"
        );
    }

    #[tokio::test]
    async fn ssh_session_terminate_reports_when_tty_survives_without_kill() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("who", WHO_PTS0)
                .stub_args(
                    "loginctl",
                    &["list-sessions"],
                    CmdOutput::ok("2 1000 root seat0 pts/0\n"),
                )
                .stub_args("loginctl", &["terminate-session"], CmdOutput::ok("")),
        );
        let m = args(&[("tty", "pts/0")]);
        let err = ssh_session_terminate(&Args::new(&m), dynr(mock.clone()), false)
            .await
            .unwrap_err();
        assert!(err.contains("仍在当前会话列表"), "{err}");
        assert!(err.contains("未强制 KILL"), "{err}");
        let calls = mock.calls();
        assert!(
            !calls.iter().any(|c| c.contains("-KILL")),
            "不能自动升级到 SIGKILL：{calls:?}"
        );
    }

    #[test]
    fn ssh_session_terminate_is_write_and_requires_reauth() {
        assert_eq!(
            Action::parse("ssh_session_terminate"),
            Some(Action::SshSessionTerminate)
        );
        assert!(
            Action::SshSessionTerminate.is_write(),
            "终止会话会改系统状态"
        );
        assert!(
            action_requires_reauth("ssh_session_terminate"),
            "终止 SSH 会话必须再认证"
        );
        assert!(!action_requires_reauth("ssh_status"));
    }

    // ---------- fail2ban ----------

    fn f2b_root(tag: &str, mock: Arc<MockRunner>) -> (std::path::PathBuf, F2bRoot) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir);
        let root = base.join(format!("zaobot-f2b-act-{}-{n}-{tag}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/fail2ban/jail.d")).unwrap();
        std::fs::create_dir_all(root.join("etc/fail2ban/filter.d")).unwrap();
        let runner: Arc<dyn CommandRunner> = mock;
        let cfg = F2bRoot::new(&root, root.join("var/lib/zaobot"), runner);
        (root, cfg)
    }

    #[test]
    fn f2b_actions_are_registered_with_correct_read_write_flags() {
        for name in [
            "f2b_status",
            "f2b_apply",
            "f2b_unban",
            "f2b_ban",
            "fail2ban_trusted_ips",
        ] {
            assert!(is_known_action(name), "{name} 没注册");
        }
        assert!(!Action::F2bStatus.is_write(), "读动作不该被当成写");
        for action in [
            Action::F2bApply,
            Action::F2bUnban,
            Action::F2bBan,
            Action::Fail2banTrustedIps,
        ] {
            assert!(action.is_write(), "{action:?} 是写动作");
        }
        assert!(
            action_requires_reauth("fail2ban_trusted_ips"),
            "放行列表缩小防爆破覆盖范围，必须再认证"
        );
    }

    #[tokio::test]
    async fn f2b_apply_dry_lists_content_and_commands_without_touching_anything() {
        let mock = runner();
        let (root, cfg) = f2b_root("apply-dry", mock.clone());
        let m = args(&[
            ("jail", "waf"),
            ("enabled", "true"),
            ("maxretry", "30"),
            ("findtime", "6"),
            ("bantime", "90"),
        ]);
        let out = f2b_apply(&Args::new(&m), true, &cfg).await.unwrap();
        assert_eq!(out.fields["jail"], "waf");
        assert_eq!(out.fields["enabled"], "true");
        assert!(
            out.plan
                .iter()
                .any(|p| p.contains("fail2ban-client reload"))
        );
        assert!(
            out.plan
                .iter()
                .any(|p| p.contains("fail2ban-client status zaobot-waf"))
        );
        assert!(
            out.plan.iter().any(|p| p.contains("maxretry = 30")),
            "预演要显示将写入的内容：{:?}",
            out.plan
        );
        assert!(
            !root
                .join("etc/fail2ban/jail.d/00-zaobot-waf.local")
                .exists()
        );
        assert!(
            !mock
                .calls()
                .iter()
                .any(|c| c.starts_with("fail2ban-client")),
            "预演不能执行 fail2ban-client：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn f2b_apply_rejects_unknown_jail_names() {
        let mock = runner();
        let (_root, cfg) = f2b_root("bad-jail", mock.clone());
        let m = args(&[("jail", "zaobot-sshd"), ("enabled", "true")]);
        let err = f2b_apply(&Args::new(&m), true, &cfg).await.unwrap_err();
        assert!(err.contains("jail 只能是 sshd 或 waf"), "{err}");
        assert!(mock.calls().is_empty());
    }

    #[tokio::test]
    async fn f2b_ban_dry_shows_the_exact_client_command() {
        let mock = runner();
        let (_root, cfg) = f2b_root("ban-dry", mock.clone());
        let m = args(&[("jail", "waf"), ("ip", "203.0.113.9")]);
        let out = f2b_banish(&Args::new(&m), true, &cfg, true).await.unwrap();
        assert_eq!(
            out.plan,
            vec!["fail2ban-client set zaobot-waf banip 203.0.113.9"]
        );
        assert!(mock.calls().is_empty(), "预演不能执行命令");
    }

    #[tokio::test]
    async fn f2b_status_action_reports_the_interface_fields() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["ping"], CmdOutput::ok("pong\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    CmdOutput::ok(
                        "Status for the jail: zaobot-sshd\n`- Banned IP list:\t1.2.3.4\n",
                    ),
                ),
        );
        let (root, cfg) = f2b_root("status-action", mock);
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 22\nbackend = systemd\n\
             maxretry = 5\nfindtime = 10m\nbantime = 120m\n",
        )
        .unwrap();
        let m = args(&[("jail", "sshd")]);
        let out = f2b_status(&Args::new(&m), &cfg).await.unwrap();
        assert_eq!(out.fields["installed"], "true");
        assert_eq!(out.fields["running"], "true");
        assert_eq!(out.fields["sshd_enabled"], "true");
        assert_eq!(out.fields["banned_sshd"], "[\"1.2.3.4\"]");
        assert!(out.fields["json"].contains("\"installed\":true"));
        assert!(out.text.contains("封禁 1 个"), "{}", out.text);
    }

    #[tokio::test]
    async fn f2b_trusted_ips_dry_lists_the_list_and_commands_without_arming() {
        let mock = runner();
        let (root, cfg) = f2b_root("trusted-dry", mock.clone());
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 22\nbackend = systemd\n\
             maxretry = 5\nfindtime = 10m\nbantime = 120m\n",
        )
        .unwrap();
        let m = args(&[("ips", "203.0.113.9\n2001:db8::/32")]);
        let out = f2b_trusted_ips(&Args::new(&m), true, &cfg).await.unwrap();

        assert_eq!(out.fields["count"], "2");
        assert_eq!(out.fields["jails"], "[\"sshd\"]");
        assert_eq!(out.fields["ips"], "[\"203.0.113.9\",\"2001:db8::/32\"]");
        assert!(
            out.fields["commands"].contains("fail2ban-client reload"),
            "{}",
            out.fields["commands"]
        );
        assert!(
            out.plan.iter().any(|line| line.contains("203.0.113.9")),
            "预演要显示列表：{:?}",
            out.plan
        );
        assert!(
            out.plan
                .iter()
                .any(|line| line.contains("fail2ban-client reload")),
            "{:?}",
            out.plan
        );
        assert!(
            !root.join("var/lib/zaobot/fail2ban/trusted-ips").exists(),
            "预演不能写列表"
        );
        assert!(
            !mock
                .calls()
                .iter()
                .any(|c| c.starts_with("fail2ban-client")),
            "预演不能执行 fail2ban-client：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn f2b_trusted_ips_real_run_writes_the_list_and_reports_reload() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n"))
                .stub_args(
                    "fail2ban-client",
                    &["status", "zaobot-sshd"],
                    CmdOutput::ok("Status for the jail: zaobot-sshd\n`- Banned IP list:\t\n"),
                ),
        );
        let (root, cfg) = f2b_root("trusted-run", mock.clone());
        std::fs::write(
            root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local"),
            "[zaobot-sshd]\nenabled = true\nfilter = sshd\nport = 22\nbackend = systemd\n\
             maxretry = 9\nfindtime = 3m\nbantime = 30m\n",
        )
        .unwrap();
        let m = args(&[("ips", "203.0.113.9,2001:db8::/32")]);
        let out = f2b_trusted_ips(&Args::new(&m), false, &cfg).await.unwrap();

        let trusted = root.join("var/lib/zaobot/fail2ban/trusted-ips");
        assert_eq!(
            std::fs::read_to_string(&trusted).unwrap(),
            "203.0.113.9\n2001:db8::/32\n"
        );
        let jail =
            std::fs::read_to_string(root.join("etc/fail2ban/jail.d/00-zaobot-sshd.local")).unwrap();
        assert!(jail.contains("maxretry = 9"), "{jail}");
        assert!(jail.contains("203.0.113.9 2001:db8::/32"), "{jail}");
        assert_eq!(out.fields["count"], "2");
        assert_eq!(out.fields["reloaded"], "true");
        assert_eq!(out.fields["jail_up"], "true");
        assert_eq!(out.fields["jails"], "[\"sshd\"]");
        assert!(
            out.fields["touched"].contains("trusted-ips"),
            "{}",
            out.fields["touched"]
        );
        // 无口令/密钥字段：动作本身不接收密码，再认证在剧本层。
        assert!(!out.fields.contains_key("password"));
        assert!(!out.fields.contains_key("secret"));

        let client_calls: Vec<String> = mock
            .calls()
            .iter()
            .filter(|c| c.starts_with("fail2ban-client"))
            .cloned()
            .collect();
        assert_eq!(
            client_calls,
            vec![
                "fail2ban-client --version".to_string(),
                "fail2ban-client -t".to_string(),
                "fail2ban-client reload".to_string(),
                "fail2ban-client status zaobot-sshd".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn f2b_trusted_ips_requires_an_explicit_list_and_rejects_bad_entries() {
        let mock = runner();
        let (_root, cfg) = f2b_root("trusted-bad", mock.clone());

        let missing = args(&[]);
        let err = f2b_trusted_ips(&Args::new(&missing), true, &cfg)
            .await
            .unwrap_err();
        assert!(err.contains("ips"), "{err}");

        for bad in [
            "203.0.113.9,not-an-ip",
            "203.0.113.9/33",
            "203.0.113.9\n203.0.113.9",
        ] {
            let m = args(&[("ips", bad)]);
            let err = f2b_trusted_ips(&Args::new(&m), true, &cfg)
                .await
                .unwrap_err();
            assert!(
                err.contains("不是有效") || err.contains("前缀") || err.contains("重复"),
                "{bad}: {err}"
            );
        }
        assert!(mock.calls().is_empty(), "坏参数不该触发任何命令");
    }

    #[tokio::test]
    async fn f2b_trusted_ips_empty_string_clears_the_file() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("fail2ban-client", &["--version"], CmdOutput::ok("v0.11\n"))
                .stub_args("fail2ban-client", &["-t"], CmdOutput::ok("OK\n"))
                .stub_args("fail2ban-client", &["reload"], CmdOutput::ok("OK\n")),
        );
        let (root, cfg) = f2b_root("trusted-empty", mock);
        let trusted = root.join("var/lib/zaobot/fail2ban/trusted-ips");
        std::fs::create_dir_all(trusted.parent().unwrap()).unwrap();
        std::fs::write(&trusted, "203.0.113.9\n").unwrap();

        let m = args(&[("ips", "")]);
        let out = f2b_trusted_ips(&Args::new(&m), false, &cfg).await.unwrap();
        assert_eq!(out.fields["count"], "0");
        assert_eq!(std::fs::read_to_string(&trusted).unwrap(), "");
        assert!(out.text.contains("已清空"), "{}", out.text);
    }

    fn include_tmp(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-include-{}-{}-{n}-{tag}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn include_ensure_is_registered_as_a_write_action() {
        for name in ["include_ensure", "include_remove", "file_restore"] {
            assert!(is_known_action(name), "{name} 没注册");
            assert!(Action::parse(name).unwrap().is_write(), "{name} 是写动作");
        }
    }

    #[tokio::test]
    async fn include_ensure_appends_and_is_idempotent() {
        let dir = include_tmp("append");
        let file = dir.join("00-zaobot.conf");
        std::fs::write(
            &file,
            "# zaobot\ninclude /var/lib/zaobot/nginx/sites-enabled/*.conf;\n",
        )
        .unwrap();
        let line = "include /var/lib/zaobot/waf/http.conf;";
        let path = file.to_str().unwrap();
        let m = args(&[("file", path), ("line", line)]);

        let out = Action::IncludeEnsure
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(out.fields["changed"], "true");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(line), "{text}");
        assert!(
            dir.read_dir().unwrap().any(|e| e
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".bak-zaobot-")),
            "追加前必须备份"
        );

        let out2 = Action::IncludeEnsure
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(out2.fields["changed"], "false", "已有相同行必须幂等");
        let text2 = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches(line).count(), 1);
        assert_eq!(text2.matches(line).count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn include_ensure_rejects_illegal_lines() {
        let dir = include_tmp("badline");
        let file = dir.join("00-zaobot.conf");
        std::fs::write(&file, "").unwrap();
        let path = file.to_str().unwrap();
        for (line, needle) in [
            ("include /tmp/x", "include <绝对路径>"),
            ("include /tmp/x;\nmore", "换行"),
            ("proxy_pass http://x;", "include"),
            ("include relative.conf;", "绝对路径"),
        ] {
            let m = args(&[("file", path), ("line", line)]);
            let e = Action::IncludeEnsure
                .execute(&m, &dyn_runner(), false)
                .await
                .unwrap_err();
            assert!(
                e.contains(needle) || e.contains("换行") || e.contains("include"),
                "{line}: {e}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn include_ensure_dry_run_does_not_write() {
        let dir = include_tmp("dry");
        let file = dir.join("00-zaobot.conf");
        std::fs::write(&file, "server_tokens off;\n").unwrap();
        let before = std::fs::read_to_string(&file).unwrap();
        let m = args(&[
            ("file", file.to_str().unwrap()),
            ("line", "include /var/lib/zaobot/waf/http.conf;"),
        ]);
        let out = Action::IncludeEnsure
            .execute(&m, &dyn_runner(), true)
            .await
            .unwrap();
        assert!(!out.plan.is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn include_remove_only_runs_when_changed() {
        let dir = include_tmp("rollback");
        let file = dir.join("00-zaobot.conf");
        let original = "# keep\ninclude /var/lib/zaobot/waf/http.conf;\n";
        std::fs::write(&file, original).unwrap();
        let path = file.to_str().unwrap();
        let line = "include /var/lib/zaobot/waf/http.conf;";

        // 这次没追加（only_if=false）→ 原行必须还在
        let m = args(&[("file", path), ("line", line), ("only_if", "false")]);
        let out = Action::IncludeRemove
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(out.fields["changed"], "false");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), original);

        // 真追加过 → 删掉该行
        let m = args(&[("file", path), ("line", line), ("only_if", "true")]);
        let out = Action::IncludeRemove
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(out.fields["changed"], "true");
        let after = std::fs::read_to_string(&file).unwrap();
        assert!(!after.contains(line), "{after}");
        assert!(after.contains("# keep"), "{after}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_restore_copies_backup_or_unlinks() {
        let dir = include_tmp("restore");
        let file = dir.join("http.conf");
        let bak = dir.join("http.conf.bak-zaobot-1");
        std::fs::write(&file, "NEW").unwrap();
        std::fs::write(&bak, "OLD").unwrap();
        let m = args(&[
            ("path", file.to_str().unwrap()),
            ("backup", bak.to_str().unwrap()),
        ]);
        Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "OLD");

        std::fs::write(&file, "NEW2").unwrap();
        let m = args(&[("path", file.to_str().unwrap()), ("backup", "")]);
        Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert!(!file.exists(), "没有备份时应当删掉新建文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_restore_accepts_same_dir_bak_zaobot() {
        let dir = include_tmp("restore-ok");
        let file = dir.join("http.conf");
        let bak = dir.join("http.conf.bak-zaobot-1774000000");
        std::fs::write(&file, "NEW").unwrap();
        std::fs::write(&bak, "OLD").unwrap();
        let m = args(&[
            ("path", file.to_str().unwrap()),
            ("backup", bak.to_str().unwrap()),
        ]);
        Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "OLD");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_restore_rejects_foreign_backup_paths() {
        let dir = include_tmp("restore-bad");
        let file = dir.join("http.conf");
        std::fs::write(&file, "NEW").unwrap();
        let path = file.to_str().unwrap();

        for backup in ["/etc/shadow", "/tmp/other/http.conf.bak-zaobot-1"] {
            let m = args(&[("path", path), ("backup", backup)]);
            let e = Action::FileRestore
                .execute(&m, &dyn_runner(), false)
                .await
                .unwrap_err();
            assert!(
                e.contains("同目录") || e.contains("bak-zaobot-"),
                "{backup}: {e}"
            );
            assert_eq!(
                std::fs::read_to_string(&file).unwrap(),
                "NEW",
                "拒绝后不能改目标"
            );
        }

        // 同目录但文件名对不上：也拒
        let sibling = dir.join("other.bak-zaobot-1");
        std::fs::write(&sibling, "X").unwrap();
        let m = args(&[("path", path), ("backup", sibling.to_str().unwrap())]);
        let e = Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("bak-zaobot-"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// R-25b-fix P0-1/P1-1：`copy` 会跟随目标叶子软链。动作层自己再拒一次
    /// （不依赖 engine 的守卫），并保证备份与父目录的真实性。
    #[cfg(unix)]
    #[tokio::test]
    async fn file_restore_rejects_symlink_targets_and_backups() {
        let dir = std::fs::canonicalize(include_tmp("restore-link")).unwrap();
        let outside = std::fs::canonicalize(include_tmp("restore-link-outside")).unwrap();
        let keep = outside.join("nginx.conf");
        std::fs::write(&keep, "KEEP").unwrap();

        let file = dir.join("http.conf");
        let backup = dir.join("http.conf.bak-zaobot-1");
        std::fs::write(&backup, "EVIL").unwrap();

        // 1) 目标叶子是软链（指向真实文件）：拒绝，目标内容不变，链接不动。
        std::os::unix::fs::symlink(&keep, &file).unwrap();
        let m = args(&[
            ("path", file.to_str().unwrap()),
            ("backup", backup.to_str().unwrap()),
        ]);
        let e = Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("软链"), "{e}");
        assert!(e.contains("面板剧本不直接写"), "{e}");
        assert!(!e.contains("再认证"), "{e}");
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "KEEP");
        assert!(
            file.symlink_metadata().unwrap().file_type().is_symlink(),
            "链接不能被替换"
        );

        // 2) 悬空链（目标不存在）：拒绝且不创建链目标（/etc/cron.d/zaobot 形状）。
        std::fs::remove_file(&file).unwrap();
        let dangling_target = outside.join("cron.d").join("zaobot");
        std::os::unix::fs::symlink(&dangling_target, &file).unwrap();
        let m = args(&[
            ("path", file.to_str().unwrap()),
            ("backup", backup.to_str().unwrap()),
        ]);
        let e = Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("软链"), "{e}");
        assert!(!dangling_target.exists(), "copy 不能创建悬空链的目标");

        // 3) 备份本身是软链：拒绝，目标保持 NEW。
        std::fs::remove_file(&file).unwrap();
        std::fs::write(&file, "NEW").unwrap();
        std::fs::write(outside.join("evil.bak"), "EVIL").unwrap();
        let bak_link = dir.join("http.conf.bak-zaobot-2");
        std::os::unix::fs::symlink(outside.join("evil.bak"), &bak_link).unwrap();
        let m = args(&[
            ("path", file.to_str().unwrap()),
            ("backup", bak_link.to_str().unwrap()),
        ]);
        let e = Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("备份") && e.contains("软链"), "{e}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "NEW");

        // 4) 备份不存在：在 copy 前失败，目标不变。
        let missing = dir.join("http.conf.bak-zaobot-3");
        let m = args(&[
            ("path", file.to_str().unwrap()),
            ("backup", missing.to_str().unwrap()),
        ]);
        let e = Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("备份文件"), "{e}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "NEW");

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// 目标/备份的父目录软链：动作层也拒绝（engine 守卫之外的纵深）。
    #[cfg(unix)]
    #[tokio::test]
    async fn file_restore_rejects_a_symlinked_parent_directory() {
        let dir = std::fs::canonicalize(include_tmp("restore-parent")).unwrap();
        let outside = std::fs::canonicalize(include_tmp("restore-parent-outside")).unwrap();
        std::fs::write(outside.join("x.conf"), "KEEP").unwrap();
        std::fs::write(outside.join("x.conf.bak-zaobot-1"), "EVIL").unwrap();
        let alias = dir.join("alias");
        std::os::unix::fs::symlink(&outside, &alias).unwrap();

        let target = alias.join("x.conf");
        let backup = alias.join("x.conf.bak-zaobot-1");
        let m = args(&[
            ("path", target.to_str().unwrap()),
            ("backup", backup.to_str().unwrap()),
        ]);
        let e = Action::FileRestore
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("软链"), "{e}");
        assert_eq!(
            std::fs::read_to_string(outside.join("x.conf")).unwrap(),
            "KEEP"
        );

        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    /// `symlink` 的 target 不登记在 `written_paths` 里，但它是后续写动作的
    /// 落点：目标解析后命中宿主敏感清单就拒绝建链。
    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_action_rejects_a_sensitive_target() {
        let dir = std::fs::canonicalize(include_tmp("symlink-sensitive")).unwrap();
        let link = dir.join("x.conf");
        let target = format!("/etc/cron.d/zaobot-r25b-link-{}", std::process::id());

        let m = args(&[("target", &target), ("link", link.to_str().unwrap())]);
        let e = Action::Symlink
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("宿主敏感路径"), "{e}");
        assert!(e.contains("面板剧本不直接写"), "{e}");
        assert!(!e.contains("再认证"), "{e}");
        assert!(!link.exists(), "拒绝后不能建链接");

        // 目标经父目录软链命中敏感（/tmp/xxx/etc_alias -> /etc）同样拒绝。
        let alias = dir.join("etc_alias");
        std::os::unix::fs::symlink("/etc", &alias).unwrap();
        let nested = alias.join("cron.d").join("zaobot-r25b-nested");
        let nested_link = dir.join("y.conf");
        let m = args(&[
            ("target", nested.to_str().unwrap()),
            ("link", nested_link.to_str().unwrap()),
        ]);
        let e = Action::Symlink
            .execute(&m, &dyn_runner(), false)
            .await
            .unwrap_err();
        assert!(e.contains("宿主敏感路径"), "{e}");
        assert!(!nested_link.exists(), "拒绝后不能建链接");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 安全目标 + 已存在的旧链接：动作仍然幂等替换（不能误伤 site_apply 重跑）。
    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_action_replaces_an_existing_safe_link() {
        let dir = std::fs::canonicalize(include_tmp("symlink-safe")).unwrap();
        let real = dir.join("real.conf");
        std::fs::write(&real, "server {}\n").unwrap();
        let link = dir.join("live.conf");
        let m = args(&[
            ("target", real.to_str().unwrap()),
            ("link", link.to_str().unwrap()),
        ]);
        for _ in 0..2 {
            Action::Symlink
                .execute(&m, &dyn_runner(), false)
                .await
                .unwrap();
            assert!(
                link.symlink_metadata().unwrap().file_type().is_symlink(),
                "重复执行应保持为链接"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn waf_tmp(tag: &str) -> std::path::PathBuf {
        include_tmp(tag)
    }

    fn waf_engine(mock: Arc<MockRunner>) -> crate::Engine {
        let e = crate::Engine::new(dynr(mock));
        e.set_ownership(crate::guard::Ownership::permissive().adopting(vec!["nginx".into()]));
        e
    }

    #[tokio::test]
    async fn waf_apply_runs_seven_steps_and_is_not_danger() {
        let pb = crate::builtin::get("waf_apply").unwrap();
        assert!(!pb.danger);
        assert_eq!(pb.steps.len(), 7);

        let dir = waf_tmp("apply-ok");
        let include = dir.join("00-zaobot.conf");
        std::fs::write(&include, "# zaobot\n").unwrap();
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();

        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("nginx", "syntax is ok\n")
                .stub_ok("systemctl", "active\n"),
        );
        let e = waf_engine(mock.clone());
        e.set_zaobot_value("data_dir", data.to_str().unwrap());
        e.set_zaobot_value("nginx_include", include.to_str().unwrap());

        let r = e
            .run(
                &pb,
                args(&[
                    ("http_conf", "# http\n"),
                    ("server_conf", "# server\n"),
                    ("ip_list", "# ip\n"),
                ]),
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::Ok, "{:?}", r.steps);
        assert_eq!(r.steps.len(), 7);
        let written = std::fs::read_to_string(data.join("waf/http.conf")).unwrap();
        assert_eq!(written.trim_end(), "# http");
        let hooked = std::fs::read_to_string(&include).unwrap();
        assert!(
            hooked.contains(&format!("include {}/waf/http.conf;", data.display())),
            "{hooked}"
        );
        let calls = mock.calls();
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("nginx")).count(),
            1,
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.contains("systemctl reload nginx")),
            "{calls:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn waf_apply_dry_run_does_not_touch_files() {
        let dir = waf_tmp("apply-dry");
        let include = dir.join("00-zaobot.conf");
        std::fs::write(&include, "# zaobot\n").unwrap();
        let data = dir.join("data");
        let mock = Arc::new(MockRunner::new().stub_ok("nginx", "syntax is ok\n"));
        let e = waf_engine(mock);
        e.set_zaobot_value("data_dir", data.to_str().unwrap());
        e.set_zaobot_value("nginx_include", include.to_str().unwrap());
        let r = e
            .run(
                &crate::builtin::get("waf_apply").unwrap(),
                args(&[
                    ("http_conf", "# http\n"),
                    ("server_conf", "# server\n"),
                    ("ip_list", "# ip\n"),
                ]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);
        assert!(!data.join("waf/http.conf").exists());
        assert_eq!(std::fs::read_to_string(&include).unwrap(), "# zaobot\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn waf_apply_rolls_back_files_and_include_when_nginx_test_fails() {
        let dir = waf_tmp("apply-rb");
        let include = dir.join("00-zaobot.conf");
        let original = "# zaobot\ninclude /elsewhere.conf;\n";
        std::fs::write(&include, original).unwrap();
        let data = dir.join("data");
        std::fs::create_dir_all(data.join("waf")).unwrap();
        std::fs::write(data.join("waf/http.conf"), "OLD HTTP").unwrap();

        let mock = Arc::new(
            MockRunner::new()
                .stub("nginx", CmdOutput::fail(1, "syntax error\n"))
                .stub_ok("systemctl", "active\n"),
        );
        let e = waf_engine(mock.clone());
        e.set_zaobot_value("data_dir", data.to_str().unwrap());
        e.set_zaobot_value("nginx_include", include.to_str().unwrap());

        let r = e
            .run(
                &crate::builtin::get("waf_apply").unwrap(),
                args(&[
                    ("http_conf", "NEW HTTP"),
                    ("server_conf", "NEW SERVER"),
                    ("ip_list", "NEW IP"),
                ]),
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::Failed, "{:?}", r.steps);
        assert_eq!(step_of(&r, "test").status, "failed");
        assert_eq!(step_of(&r, "reload").status, "skipped");
        assert!(
            r.rollbacks.iter().any(|s| s.action == "include_remove"),
            "{:?}",
            r.rollbacks
        );
        assert_eq!(
            std::fs::read_to_string(data.join("waf/http.conf")).unwrap(),
            "OLD HTTP"
        );
        assert_eq!(std::fs::read_to_string(&include).unwrap(), original);
        let reloads = mock
            .calls()
            .iter()
            .filter(|c| c.contains("systemctl reload"))
            .count();
        assert_eq!(
            reloads,
            0,
            "nginx_test 失败时不该 reload：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn waf_disable_writes_neutral_files_without_removing_include() {
        let dir = waf_tmp("disable");
        let include = dir.join("00-zaobot.conf");
        let line = format!("include {}/waf/http.conf;\n", dir.join("data").display());
        std::fs::write(&include, format!("# zaobot\n{line}")).unwrap();
        let data = dir.join("data");
        std::fs::create_dir_all(data.join("waf")).unwrap();
        std::fs::write(data.join("waf/http.conf"), "ACTIVE").unwrap();
        std::fs::write(data.join("waf/server.conf"), "ACTIVE SERVER").unwrap();

        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("nginx", "syntax is ok\n")
                .stub_ok("systemctl", "active\n"),
        );
        let e = waf_engine(mock);
        e.set_zaobot_value("data_dir", data.to_str().unwrap());
        e.set_zaobot_value("nginx_include", include.to_str().unwrap());
        let r = e
            .run(
                &crate::builtin::get("waf_disable").unwrap(),
                BTreeMap::new(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::Ok, "{:?}", r.steps);
        let http = std::fs::read_to_string(data.join("waf/http.conf")).unwrap();
        assert!(http.contains("WAF 已关闭"), "{http}");
        assert!(http.contains("ip-lists.conf"), "{http}");
        let server = std::fs::read_to_string(data.join("waf/server.conf")).unwrap();
        assert!(server.contains("WAF 已关闭"), "{server}");
        assert!(
            std::fs::read_to_string(&include)
                .unwrap()
                .contains("waf/http.conf")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn waf_apply_fails_closed_without_nginx_include() {
        let e = waf_engine(Arc::new(MockRunner::new()));
        e.set_zaobot_value("data_dir", "/tmp/zaobot-waf-missing");
        let r = e
            .run(
                &crate::builtin::get("waf_apply").unwrap(),
                args(&[("http_conf", "x"), ("server_conf", "x"), ("ip_list", "x")]),
                false,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::Failed);
        let hook = r.steps.iter().find(|s| s.id == "hook").unwrap();
        assert_eq!(hook.status, "failed");
        assert!(
            hook.error
                .as_deref()
                .unwrap_or("")
                .contains("zaobot.nginx_include"),
            "{:?}",
            hook.error
        );
    }

    // ---------------- M14-02 容器写操作 ----------------

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("zaobot-compose-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn s(p: &std::path::Path) -> String {
        p.to_str().unwrap().to_string()
    }

    /// 记录 (program, argv, timeout) 的替身：动作走的是 `CommandRunner::run`，
    /// `MockRunner` 只记调用串、不记超时，这里补上。
    struct RecRunner {
        outs: std::sync::Mutex<std::collections::VecDeque<CmdOutput>>,
        calls: std::sync::Mutex<Vec<(String, Vec<String>, Duration)>>,
    }

    impl RecRunner {
        fn new(outs: Vec<CmdOutput>) -> Self {
            Self {
                outs: std::sync::Mutex::new(outs.into()),
                calls: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<(String, Vec<String>, Duration)> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    #[async_trait::async_trait]
    impl CommandRunner for RecRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.calls.lock().unwrap_or_else(|e| e.into_inner()).push((
                program.to_string(),
                args.to_vec(),
                timeout,
            ));
            Ok(self
                .outs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
                .unwrap_or_else(|| CmdOutput::ok("")))
        }
    }

    fn rec(outs: Vec<CmdOutput>) -> Arc<RecRunner> {
        Arc::new(RecRunner::new(outs))
    }

    fn recr(r: Arc<RecRunner>) -> Arc<dyn CommandRunner> {
        r
    }

    #[test]
    fn new_compose_and_image_actions_are_known_and_write() {
        for name in [
            "docker_pull",
            "docker_prune",
            "image_remove",
            "volume_remove",
            "network_remove",
            "network_create",
            "volume_create",
            "compose_up",
            "compose_down",
            "compose_pull",
            "app_deploy",
            "app_destroy",
        ] {
            assert!(is_known_action(name), "{name} 应在动作表里");
            assert!(
                Action::parse(name).unwrap().is_write(),
                "{name} 会改系统，必须标为写动作"
            );
        }
        // 没有一条通往 shell 或 `system prune` 的暗门；批量删卷只走
        // `unused_volumes` 这个显式范围，argv 固定。
        assert!(!is_known_action("docker_system_prune"));
        assert!(!is_known_action("compose_run"));
    }

    #[tokio::test]
    async fn new_actions_name_the_missing_argument() {
        let cases: &[(Action, &str)] = &[
            (Action::DockerPull, "image"),
            (Action::DockerPrune, "scope"),
            (Action::ImageRemove, "image"),
            (Action::VolumeRemove, "volume"),
            (Action::NetworkRemove, "network"),
            (Action::NetworkCreate, "name"),
            (Action::VolumeCreate, "name"),
            (Action::ComposeUp, "project"),
            (Action::ComposeDown, "project"),
            (Action::ComposePull, "project"),
        ];
        for (action, key) in cases {
            let e = action
                .execute(&BTreeMap::new(), &dyn_runner(), true)
                .await
                .unwrap_err();
            assert!(e.contains(key), "{action:?} 的错误应指明缺 `{key}`：{e}");
        }
    }

    #[tokio::test]
    async fn docker_pull_argv_timeout_and_status_line() {
        let r = rec(vec![CmdOutput::ok(
            "1.27: Pulling from library/nginx\n\
             Status: Downloaded newer image for nginx:1.27\n",
        )]);
        let out = Action::DockerPull
            .execute(&args(&[("image", "nginx:1.27")]), &recr(r.clone()), false)
            .await
            .unwrap();
        let (program, argv, timeout) = &r.calls()[0];
        assert_eq!(program, "docker");
        assert_eq!(argv, &strs(&["pull", "nginx:1.27"]));
        assert_eq!(*timeout, Duration::from_secs(600));
        assert_eq!(
            out.fields["stdout"],
            "Status: Downloaded newer image for nginx:1.27"
        );
        assert!(out.text.contains("已拉取"), "{}", out.text);
    }

    #[tokio::test]
    async fn docker_pull_rejects_bad_image_at_parse() {
        for image in ["-f", "nginx:", "nginx//app", "bad tag"] {
            let r = runner();
            let e = Action::DockerPull
                .execute(&args(&[("image", image)]), &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(e.contains("参数 `image`"), "{image}：{e}");
            assert!(r.calls().is_empty(), "{image} 不该到达 docker");
        }
    }

    #[tokio::test]
    async fn docker_create_actions_use_fixed_argv_and_validated_names() {
        let r = rec(vec![CmdOutput::ok("a1b2c3\n"), CmdOutput::ok("appdata\n")]);
        let out = Action::NetworkCreate
            .execute(&args(&[("name", "frontend")]), &recr(r.clone()), false)
            .await
            .unwrap();
        assert_eq!(
            r.calls()[0].1,
            strs(&["network", "create", "--driver", "bridge", "frontend"]),
            "网络创建必须是固定 argv"
        );
        assert_eq!(r.calls()[0].2, Duration::from_secs(120));
        assert_eq!(out.fields["name"], "frontend");
        assert_eq!(out.fields["stdout"], "a1b2c3");
        assert!(out.text.contains("已创建网络"), "{}", out.text);

        let out = Action::VolumeCreate
            .execute(&args(&[("name", "appdata")]), &recr(r.clone()), false)
            .await
            .unwrap();
        assert_eq!(
            r.calls()[1].1,
            strs(&["volume", "create", "appdata"]),
            "卷创建必须是固定 argv"
        );
        assert_eq!(out.fields["name"], "appdata");
        assert!(out.text.contains("已创建数据卷"), "{}", out.text);
    }

    #[tokio::test]
    async fn docker_create_dry_run_is_inert_and_prints_the_plan() {
        let r = runner();
        let net = Action::NetworkCreate
            .execute(&args(&[("name", "frontend")]), &dynr(r.clone()), true)
            .await
            .unwrap();
        assert_eq!(
            net.plan,
            vec!["docker network create --driver bridge frontend"]
        );
        let vol = Action::VolumeCreate
            .execute(&args(&[("name", "appdata")]), &dynr(r.clone()), true)
            .await
            .unwrap();
        assert_eq!(vol.plan, vec!["docker volume create appdata"]);
        assert!(r.calls().is_empty(), "预演不能起任何子进程");
    }

    #[tokio::test]
    async fn docker_create_rejects_bad_names_before_docker() {
        let cases: Vec<(Action, String)> = vec![
            (Action::NetworkCreate, "-f".into()),
            (Action::NetworkCreate, "bad name".into()),
            (Action::NetworkCreate, "a/../../b".into()),
            (Action::VolumeCreate, "--help".into()),
            (Action::VolumeCreate, "x".repeat(256)),
        ];
        for (action, bad) in cases {
            let r = runner();
            let e = action
                .execute(&args(&[("name", bad.as_str())]), &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(e.contains("参数 `name`"), "{action:?} {bad:?}：{e}");
            assert!(r.calls().is_empty(), "{action:?} {bad:?} 不该到达 docker");
        }
    }

    #[tokio::test]
    async fn docker_create_reports_docker_errors() {
        let r = rec(vec![CmdOutput::fail(
            1,
            "Error response from daemon: network with name frontend already exists\n",
        )]);
        let e = Action::NetworkCreate
            .execute(&args(&[("name", "frontend")]), &recr(r), false)
            .await
            .unwrap_err();
        assert!(e.contains("network create 失败"), "{e}");
        assert!(e.contains("already exists"), "{e}");
    }

    #[tokio::test]
    async fn docker_prune_other_four_scopes_never_touch_volumes() {
        let cases: &[(&str, &[&str])] = &[
            ("dangling_images", &["image", "prune", "-f"]),
            ("stopped_containers", &["container", "prune", "-f"]),
            ("unused_networks", &["network", "prune", "-f"]),
            ("build_cache", &["builder", "prune", "-f"]),
        ];
        for (scope, expected) in cases {
            let r = rec(vec![CmdOutput::ok("Total reclaimed space: 1.2GB\n")]);
            let out = Action::DockerPrune
                .execute(&args(&[("scope", scope)]), &recr(r.clone()), false)
                .await
                .unwrap();
            let (program, argv, timeout) = &r.calls()[0];
            assert_eq!(program, "docker");
            assert_eq!(
                argv.clone(),
                expected.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
                "{scope} 的命令"
            );
            assert_eq!(*timeout, Duration::from_secs(600));
            // 卷清理是 unused_volumes 专属：其余四个范围没有 `-a`、
            // 没有 `--volumes`，也不会走 volume / system prune。
            assert!(
                !argv.iter().any(|a| a == "-a" || a == "--volumes"),
                "{scope} 没有任何清卷开关"
            );
            assert_ne!(argv[0], "volume", "{scope} 不该清理卷");
            assert_ne!(argv[0], "system", "{scope} 不该走 system prune");
            assert!(out.fields["stdout"].contains("Total reclaimed space"));
        }
    }

    #[tokio::test]
    async fn docker_prune_unused_volumes_runs_fixed_volume_argv() {
        let r = rec(vec![CmdOutput::ok("Total reclaimed space: 512MB\n")]);
        let out = Action::DockerPrune
            .execute(
                &args(&[("scope", "unused_volumes")]),
                &recr(r.clone()),
                false,
            )
            .await
            .unwrap();
        let (program, argv, timeout) = &r.calls()[0];
        assert_eq!(program, "docker");
        assert_eq!(argv, &strs(&["volume", "prune", "-a", "-f"]));
        assert_eq!(*timeout, Duration::from_secs(600));
        assert_eq!(out.fields["scope"], "unused_volumes");
        assert!(
            out.fields["stdout"].contains("Total reclaimed space"),
            "{:?}",
            out.fields
        );
    }

    #[tokio::test]
    async fn docker_prune_rejects_unknown_scope_and_previews_without_running() {
        let r = runner();
        let e = Action::DockerPrune
            .execute(&args(&[("scope", "all")]), &dynr(r.clone()), true)
            .await
            .unwrap_err();
        assert!(e.contains("scope 只能是"), "{e}");
        for allowed in [
            "dangling_images",
            "stopped_containers",
            "unused_networks",
            "build_cache",
            "unused_volumes",
        ] {
            assert!(e.contains(allowed), "错误应列出允许的 `{allowed}`：{e}");
        }
        assert!(r.calls().is_empty(), "非法 scope 不该执行任何命令");

        let dry = Action::DockerPrune
            .execute(
                &args(&[("scope", "dangling_images")]),
                &dynr(r.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(dry.plan, vec!["docker image prune -f"]);
        assert!(dry.text.contains("不可恢复"), "{}", dry.text);
        assert!(r.calls().is_empty(), "预演不执行 docker");
    }

    #[tokio::test]
    async fn docker_prune_unused_volumes_preview_is_inert_and_warns_about_data() {
        let r = runner();
        let dry = Action::DockerPrune
            .execute(
                &args(&[("scope", "unused_volumes")]),
                &dynr(r.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(dry.plan, vec!["docker volume prune -a -f"]);
        assert!(dry.text.contains("不可恢复"), "{}", dry.text);
        assert!(dry.text.contains("命名卷"), "{}", dry.text);
        assert!(dry.text.contains("已卸载应用"), "{}", dry.text);
        assert!(r.calls().is_empty(), "预演不执行 docker");
    }

    #[tokio::test]
    async fn image_remove_argv_accepts_ref_and_id() {
        let r = rec(vec![CmdOutput::ok(
            "Untagged: nginx:1.27\nDeleted: sha256:abc\n",
        )]);
        let out = Action::ImageRemove
            .execute(
                &args(&[("image", "nginx:1.27"), ("force", "true")]),
                &recr(r.clone()),
                false,
            )
            .await
            .unwrap();
        let (_, argv, timeout) = &r.calls()[0];
        assert_eq!(argv, &strs(&["image", "rm", "-f", "nginx:1.27"]));
        assert_eq!(*timeout, Duration::from_secs(120));
        assert_eq!(out.fields["stdout"], "Untagged: nginx:1.27");

        let r = runner();
        let dry = Action::ImageRemove
            .execute(
                &args(&[("image", "0123456789ab"), ("force", "false")]),
                &dynr(r.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(dry.plan, vec!["docker image rm 0123456789ab"]);
        assert!(r.calls().is_empty());
    }

    #[tokio::test]
    async fn volume_remove_preview_says_data_is_unrecoverable() {
        let r = rec(vec![CmdOutput::ok("appdata\n")]);
        let dry = Action::VolumeRemove
            .execute(&args(&[("volume", "appdata")]), &recr(r.clone()), true)
            .await
            .unwrap();
        assert!(dry.text.contains("将删除数据卷 appdata"), "{}", dry.text);
        assert!(dry.text.contains("不可恢复"), "{}", dry.text);
        assert_eq!(dry.plan, vec!["docker volume rm appdata"]);

        let out = Action::VolumeRemove
            .execute(&args(&[("volume", "appdata")]), &recr(r.clone()), false)
            .await
            .unwrap();
        let (_, argv, timeout) = &r.calls()[0];
        assert_eq!(argv, &strs(&["volume", "rm", "appdata"]));
        assert_eq!(*timeout, Duration::from_secs(120));
        assert_eq!(out.fields["stdout"], "appdata");
    }

    #[tokio::test]
    async fn network_remove_keeps_dockers_first_line_error() {
        let r = rec(vec![CmdOutput::fail(
            1,
            "Error response from daemon: network appnet is in use by container abc\n",
        )]);
        let e = Action::NetworkRemove
            .execute(&args(&[("network", "appnet")]), &recr(r.clone()), false)
            .await
            .unwrap_err();
        assert!(e.contains("network appnet is in use"), "{e}");
        let (_, argv, _) = &r.calls()[0];
        assert_eq!(argv, &strs(&["network", "rm", "appnet"]));

        let r = runner();
        let dry = Action::NetworkRemove
            .execute(&args(&[("network", "appnet")]), &dynr(r.clone()), true)
            .await
            .unwrap();
        assert_eq!(dry.plan, vec!["docker network rm appnet"]);
    }

    #[tokio::test]
    async fn force_is_only_an_image_option() {
        // volume / network 的 args 里写了 force 也不认：它们的 argv 里不会出现 -f
        for action in [Action::VolumeRemove, Action::NetworkRemove] {
            let mut m = args(&[("force", "true")]);
            m.insert(
                if action == Action::VolumeRemove {
                    "volume".into()
                } else {
                    "network".into()
                },
                "thing".into(),
            );
            let dry = action.execute(&m, &dyn_runner(), true).await.unwrap();
            assert!(
                !dry.plan.iter().any(|p| p.contains(" -f")),
                "{action:?} 不该接受 -f：{:?}",
                dry.plan
            );
        }
    }

    #[tokio::test]
    async fn deletion_actions_reject_option_like_names() {
        let cases: &[(Action, &str, &str)] = &[
            (Action::ImageRemove, "image", "--force"),
            (Action::VolumeRemove, "volume", "-v"),
            (Action::NetworkRemove, "network", "-n"),
        ];
        for (action, key, value) in cases {
            let r = runner();
            let e = action
                .execute(&args(&[(key, value)]), &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(e.contains(&format!("参数 `{key}`")), "{value}：{e}");
            assert!(r.calls().is_empty(), "{value} 不该到达 docker");
        }
    }

    #[tokio::test]
    async fn docker_ctl_supports_five_verbs_and_rejects_others() {
        for verb in ["start", "stop", "restart", "pause", "unpause"] {
            let r = rec(vec![
                CmdOutput::ok(""),
                CmdOutput::ok(r#"[{"State":{"Status":"running"}}]"#),
            ]);
            Action::DockerCtl
                .execute(
                    &args(&[("container", "web"), ("verb", verb)]),
                    &recr(r.clone()),
                    false,
                )
                .await
                .unwrap();
            let (program, argv, timeout) = &r.calls()[0];
            assert_eq!(program, "docker");
            assert_eq!(argv, &strs(&[verb, "web"]), "verb {verb}");
            assert_eq!(*timeout, Duration::from_secs(180));
            assert_eq!(
                r.calls()[1].1,
                vec!["inspect".to_string(), "web".to_string()]
            );
        }

        let e = Action::DockerCtl
            .execute(
                &args(&[("container", "web"), ("verb", "kill")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(e.contains("start/stop/restart/pause/unpause"), "{e}");
    }

    #[tokio::test]
    async fn old_docker_actions_use_container_name_newtype() {
        let cases: &[(Action, BTreeMap<String, String>)] = &[
            (
                Action::DockerCtl,
                args(&[("container", "-f"), ("verb", "start")]),
            ),
            (Action::DockerRemove, args(&[("container", "-f")])),
            (Action::DockerStatus, args(&[("container", "-f")])),
            (Action::DockerLogs, args(&[("container", "-f")])),
        ];
        for (action, m) in cases {
            let r = runner();
            let e = action
                .execute(m, &dynr(r.clone()), false)
                .await
                .unwrap_err();
            assert!(e.contains("参数 `container`"), "{action:?}：{e}");
            assert!(e.contains("不能以 - 开头") || e.contains("不能以 -"), "{e}");
            assert!(r.calls().is_empty(), "{action:?} 不该到达 docker");
        }
    }

    #[tokio::test]
    async fn docker_remove_never_passes_volume_flags() {
        let r = rec(vec![CmdOutput::ok("web\n")]);
        Action::DockerRemove
            .execute(
                &args(&[
                    ("container", "web"),
                    ("force", "true"),
                    // 调用方写了也不认：删卷是单独动作、单独确认
                    ("volumes", "true"),
                ]),
                &recr(r.clone()),
                false,
            )
            .await
            .unwrap();
        let (_, argv, _) = &r.calls()[0];
        assert_eq!(argv, &strs(&["rm", "-f", "web"]));
        assert!(!argv.iter().any(|a| a == "-v" || a == "--volumes"));
        assert!(!argv.iter().any(|a| a == "volume"));

        let dry = Action::DockerRemove
            .execute(&args(&[("container", "web")]), &dyn_runner(), true)
            .await
            .unwrap();
        assert!(dry.text.contains("不删任何卷"), "{}", dry.text);
    }

    #[tokio::test]
    async fn compose_up_preview_shows_the_full_command_line() {
        let file = "/var/lib/zaobot/compose/myapp/compose.yaml";
        // 守卫的只读查询：没有同名容器。
        let r = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let dry = Action::ComposeUp
            .execute(
                &args(&[("project", "myapp"), ("file", file)]),
                &dynr(r),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            dry.plan,
            vec![format!("docker compose -f {file} -p myapp up -d")]
        );
        assert_eq!(dry.fields["project"], "myapp");
        assert_eq!(dry.fields["file"], file);
        assert!(dry.text.contains("将启动项目 myapp"), "{}", dry.text);
    }

    #[tokio::test]
    async fn compose_down_defaults_without_v_and_warns_when_asked() {
        let file = "/var/lib/zaobot/compose/myapp/compose.yaml";
        let plain = Action::ComposeDown
            .execute(
                &args(&[("project", "myapp"), ("file", file)]),
                &dryr(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            plain.plan,
            vec![format!("docker compose -f {file} -p myapp down")]
        );
        assert!(!plain.plan.join(" ").contains(" -v"));
        assert!(plain.text.contains("保留命名卷"), "{}", plain.text);

        let with_volumes = Action::ComposeDown
            .execute(
                &args(&[
                    ("project", "myapp"),
                    ("file", file),
                    ("remove_volumes", "true"),
                ]),
                &dryr(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            with_volumes.plan[0],
            format!("docker compose -f {file} -p myapp down -v")
        );
        assert!(
            with_volumes.plan[1].contains("命名卷") && with_volumes.plan[1].contains("不可恢复"),
            "down -v 必须多一行说明：{:?}",
            with_volumes.plan
        );
        assert!(
            with_volumes.text.contains("不可恢复"),
            "{}",
            with_volumes.text
        );
    }

    #[tokio::test]
    async fn compose_real_argv_and_timeout() {
        let file = "/var/lib/zaobot/compose/myapp/compose.yaml";
        let cases: &[(Action, BTreeMap<String, String>, &[&str])] = &[
            (
                Action::ComposeUp,
                args(&[("project", "myapp"), ("file", file)]),
                &["compose", "-f", file, "-p", "myapp", "up", "-d"],
            ),
            (
                Action::ComposePull,
                args(&[("project", "myapp"), ("file", file)]),
                &["compose", "-f", file, "-p", "myapp", "pull"],
            ),
            (
                Action::ComposeDown,
                args(&[("project", "myapp"), ("file", file)]),
                &["compose", "-f", file, "-p", "myapp", "down"],
            ),
            (
                Action::ComposeDown,
                args(&[
                    ("project", "myapp"),
                    ("file", file),
                    ("remove_volumes", "true"),
                ]),
                &["compose", "-f", file, "-p", "myapp", "down", "-v"],
            ),
        ];
        for (action, m, expected) in cases {
            // 第一次是守卫的只读 `docker ps`，第二次才是 compose 本身。
            let r = rec(vec![CmdOutput::ok(""), CmdOutput::ok("done\n")]);
            action.execute(m, &recr(r.clone()), false).await.unwrap();
            let calls = r.calls();
            if *action != Action::ComposePull {
                assert_eq!(
                    calls[0].1,
                    strs(&[
                        "ps",
                        "-a",
                        "--filter",
                        "label=com.docker.compose.project=myapp",
                        "--format",
                        "{{json .}}"
                    ])
                );
            }
            let (program, argv, timeout) = calls
                .iter()
                .find(|(_, argv, _)| argv.first().map(String::as_str) == Some("compose"))
                .expect("真跑必须执行 compose");
            assert_eq!(program, "docker");
            assert_eq!(
                argv,
                &expected.iter().map(|x| x.to_string()).collect::<Vec<_>>(),
                "{action:?}"
            );
            assert_eq!(*timeout, Duration::from_secs(600));
        }
    }

    // ---------------- B-15 compose pull 瞬态重试 ----------------

    const PULL_TEST_FILE: &str = "/var/lib/zaobot/compose/myapp/compose.yaml";

    fn pull_args() -> BTreeMap<String, String> {
        args(&[("project", "myapp"), ("file", PULL_TEST_FILE)])
    }

    #[test]
    fn pull_failure_classification_covers_transient_and_permanent() {
        for stderr in [
            "net/http: TLS handshake timeout",
            "Get https://registry-1.docker.io/v2/: dial tcp: i/o timeout",
            "read tcp 10.0.0.2:443: connection reset by peer",
            "unexpected EOF",
            "Error response from daemon: received unexpected HTTP status: 502 Bad Gateway",
            "503 Service Unavailable",
            "connect: network is unreachable",
            "lookup registry-1.docker.io: temporary failure in name resolution",
        ] {
            assert_eq!(
                classify_pull_failure(stderr),
                PullFailure::Transient,
                "应判为瞬态：{stderr}"
            );
        }

        for stderr in [
            "unauthorized: authentication required",
            "pull access denied for private/app, repository does not exist or may require 'docker login'",
            "Error response from daemon: manifest for nginx:bad not found: manifest unknown",
            "Error response from daemon: manifest invalid: mediaType text/html",
            "Error response from daemon: No such image: app:missing",
            "invalid reference format",
            "",
            "some unknown failure",
        ] {
            assert_eq!(
                classify_pull_failure(stderr),
                PullFailure::Permanent,
                "应判为永久（未知也按永久）：{stderr}"
            );
        }
    }

    #[test]
    fn compose_pull_retry_schedule_is_2_4_8() {
        assert_eq!(
            PULL_RETRY_DELAYS,
            [
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8)
            ]
        );
    }

    #[tokio::test]
    async fn compose_pull_retries_transient_failures_then_succeeds() {
        let r = Arc::new(MockRunner::new().stub_seq(
            "docker",
            vec![
                CmdOutput::fail(
                    1,
                    "Get \"https://registry-1.docker.io/v2/\": net/http: TLS handshake timeout\n",
                ),
                CmdOutput::fail(
                    1,
                    "Error response from daemon: received unexpected HTTP status: 503 Service Unavailable\n",
                ),
                CmdOutput::ok("pulled\n"),
            ],
        ));
        let m = pull_args();
        let out = compose_ctl_with_backoff(
            &Args::new(&m),
            &dynr(r.clone()),
            false,
            ComposeVerb::Pull,
            &[Duration::ZERO; 3],
        )
        .await
        .unwrap();

        assert!(out.text.contains("镜像已更新"), "{}", out.text);
        let calls = r.calls();
        assert_eq!(calls.len(), 3, "第 3 次尝试成功，不应再试：{calls:?}");
        let expected = format!("docker compose -f {PULL_TEST_FILE} -p myapp pull");
        assert!(calls.iter().all(|c| c == &expected), "{calls:?}");
    }

    #[tokio::test]
    async fn compose_pull_exhausts_retries_and_keeps_bounded_stderr_excerpt() {
        let long_tail = "x".repeat(2000);
        let stderr = format!(
            "Error response from daemon: Get \"https://registry-1.docker.io/v2/\": \
             read tcp 10.0.0.2:443: connection reset by peer {long_tail}\n\
             second line must not reach the report\n\n"
        );
        let r = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(1, stderr),
        ));
        let m = pull_args();
        let started = Instant::now();
        let err = compose_ctl_with_backoff(
            &Args::new(&m),
            &dynr(r.clone()),
            false,
            ComposeVerb::Pull,
            &[Duration::ZERO; 3],
        )
        .await
        .unwrap_err();

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "注入零延迟后不该真睡 14 秒：{:?}",
            started.elapsed()
        );
        assert_eq!(
            r.calls().len(),
            4,
            "首次 + 3 次重试，全部失败后停止：{:?}",
            r.calls()
        );
        assert!(
            err.starts_with("docker compose pull 失败（4 次尝试）："),
            "{err}"
        );
        assert!(err.contains("connection reset by peer"), "{err}");
        assert!(!err.contains("second line"), "报告只留首行：{err}");
        assert!(
            err.chars().count() <= PULL_STDERR_EXCERPT_MAX + 128,
            "stderr 片段没限长：{} 字符",
            err.chars().count()
        );
        assert!(err.ends_with('…'), "超长首行应截断：{err}");
    }

    #[tokio::test]
    async fn compose_pull_does_not_retry_permanent_failures() {
        let cases: &[(&str, &str)] = &[
            (
                "unauthorized: authentication required\n",
                "authentication required",
            ),
            (
                "Error response from daemon: pull access denied for private/app, \
                 repository does not exist or may require 'docker login'\n",
                "pull access denied",
            ),
            (
                "Error response from daemon: manifest for nginx:bad not found: manifest unknown\n",
                "manifest unknown",
            ),
            (
                "Error response from daemon: manifest invalid: mediaType text/html\n",
                "manifest invalid",
            ),
        ];
        for (stderr, needle) in cases {
            let r = Arc::new(MockRunner::new().stub_args(
                "docker",
                &["compose"],
                CmdOutput::fail(1, *stderr),
            ));
            let m = pull_args();
            let err = compose_ctl_with_backoff(
                &Args::new(&m),
                &dynr(r.clone()),
                false,
                ComposeVerb::Pull,
                &[Duration::ZERO; 3],
            )
            .await
            .unwrap_err();
            assert_eq!(
                r.calls().len(),
                1,
                "`{needle}` 不是瞬态，不该重试：{:?}",
                r.calls()
            );
            assert!(err.contains(needle), "错误必须保留上游 stderr：{err}");
        }
    }

    /// 注入的退避序列长度就是重试预算：两个间隔 = 首次 + 两次重试。
    #[tokio::test]
    async fn compose_pull_retry_budget_follows_injected_schedule() {
        let r = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(1, "read tcp: connection reset by peer\n"),
        ));
        let m = pull_args();
        let err = compose_ctl_with_backoff(
            &Args::new(&m),
            &dynr(r.clone()),
            false,
            ComposeVerb::Pull,
            &[Duration::ZERO, Duration::ZERO],
        )
        .await
        .unwrap_err();
        assert_eq!(r.calls().len(), 3, "首次 + 两次重试：{:?}", r.calls());
        assert!(err.contains("connection reset by peer"), "{err}");
    }

    /// B-15 边界：只改 pull。up/down 遇到同样的瞬态文本也必须单次失败。
    #[tokio::test]
    async fn compose_up_and_down_never_retry_transient_failures() {
        for action in [Action::ComposeUp, Action::ComposeDown] {
            let r = rec(vec![
                CmdOutput::ok(""),
                CmdOutput::fail(1, "net/http: TLS handshake timeout\n"),
            ]);
            let err = action
                .execute(&pull_args(), &recr(r.clone()), false)
                .await
                .unwrap_err();
            assert_eq!(
                r.calls().len(),
                2,
                "{action:?}：守卫 + 单次 compose，不重试：{:?}",
                r.calls()
            );
            assert!(err.contains("TLS handshake timeout"), "{action:?}: {err}");
        }
    }

    #[tokio::test]
    async fn compose_output_is_truncated_to_four_kilobytes() {
        let file = "/var/lib/zaobot/compose/myapp/compose.yaml";
        let big = "x".repeat(5000);
        let r = rec(vec![CmdOutput::ok(""), CmdOutput::ok(big)]);
        let out = Action::ComposeUp
            .execute(
                &args(&[("project", "myapp"), ("file", file)]),
                &recr(r.clone()),
                false,
            )
            .await
            .unwrap();
        let text = &out.fields["stdout"];
        assert_eq!(text.chars().count(), 4097, "4 KB + 省略号");
        assert!(text.ends_with('…'));
    }

    #[tokio::test]
    async fn compose_rejects_bad_project_and_relative_file() {
        let e = Action::ComposeUp
            .execute(
                &args(&[
                    ("project", "MyApp"),
                    ("file", "/var/lib/zaobot/compose/MyApp/compose.yaml"),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(e.contains("参数 `project`"), "{e}");

        let e = Action::ComposeUp
            .execute(
                &args(&[("project", "myapp"), ("file", "compose.yaml")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(e.contains("绝对路径"), "{e}");
    }

    // ---------------- M14-07 同名外部项目守卫 ----------------

    fn compose_ps_line(name: &str, project: &str, working_dir: Option<&str>) -> String {
        let mut labels = format!("com.docker.compose.project={project}");
        if let Some(dir) = working_dir {
            labels.push_str(&format!(",com.docker.compose.project.working_dir={dir}"));
        }
        format!(
            r#"{{"Names":"{name}","Image":"img","State":"exited","Status":"Exited","Ports":"","CreatedAt":"now","Labels":"{labels}"}}"#
        )
    }

    const GUARD_FILE: &str = "/srv/zaobot/compose/shop/compose.yaml";

    fn assert_no_compose_call(r: &Arc<RecRunner>) {
        assert!(
            !r.calls()
                .iter()
                .any(|(_, argv, _)| argv.first().map(String::as_str) == Some("compose")),
            "被拒时不能执行 docker compose：{:?}",
            r.calls()
        );
    }

    #[tokio::test]
    async fn compose_guard_rejects_external_projects_on_every_mutating_action() {
        let external = compose_ps_line("other-shop-1", "shop", Some("/srv/elsewhere/shop"));
        for action in [Action::ComposeUp, Action::ComposeDown, Action::ComposeOwned] {
            let r = rec(vec![CmdOutput::ok(format!("{external}\n"))]);
            let err = action
                .execute(
                    &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                    &recr(r.clone()),
                    false,
                )
                .await
                .unwrap_err();
            assert!(
                err.starts_with("已有同名的 Compose 项目 `shop`"),
                "{action:?}: {err}"
            );
            assert!(err.contains("/srv/elsewhere/shop"), "{action:?}: {err}");
            assert_no_compose_call(&r);

            // 预演同样拒绝：预演说能跑、真跑被拒更糟。
            let r = rec(vec![CmdOutput::ok(format!("{external}\n"))]);
            let err = action
                .execute(
                    &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                    &recr(r.clone()),
                    true,
                )
                .await
                .unwrap_err();
            assert!(
                err.starts_with("已有同名的 Compose 项目"),
                "{action:?}: {err}"
            );
        }
    }

    #[tokio::test]
    async fn compose_guard_allows_the_zaobot_owned_working_dir() {
        for dir in ["/srv/zaobot/compose/shop", "/srv/zaobot/compose/shop/"] {
            let owned = compose_ps_line("shop-web-1", "shop", Some(dir));
            let r = rec(vec![CmdOutput::ok(format!("{owned}\n")), CmdOutput::ok("")]);
            let out = Action::ComposeUp
                .execute(
                    &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                    &recr(r.clone()),
                    false,
                )
                .await
                .unwrap();
            assert!(out.text.contains("已启动"), "{}", out.text);
            assert!(
                r.calls()
                    .iter()
                    .any(|(_, argv, _)| argv.first().map(String::as_str) == Some("compose")),
                "自管项目必须放行"
            );
        }
    }

    #[tokio::test]
    async fn compose_guard_allows_a_brand_new_project() {
        let r = rec(vec![CmdOutput::ok(""), CmdOutput::ok("")]);
        Action::ComposeDown
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &recr(r.clone()),
                false,
            )
            .await
            .unwrap();
        let calls = r.calls();
        assert_eq!(
            calls[0].1,
            strs(&[
                "ps",
                "-a",
                "--filter",
                "label=com.docker.compose.project=shop",
                "--format",
                "{{json .}}"
            ])
        );
        assert!(calls.iter().any(|(_, argv, _)| argv[0] == "compose"));
    }

    #[tokio::test]
    async fn compose_guard_rejects_mixed_and_empty_working_dirs() {
        let mixed = format!(
            "{}\n{}\n",
            compose_ps_line("shop-web-1", "shop", Some("/srv/zaobot/compose/shop")),
            compose_ps_line("other-shop-1", "shop", Some("/srv/elsewhere/shop")),
        );
        let r = rec(vec![CmdOutput::ok(mixed)]);
        let err = Action::ComposeUp
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &recr(r.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("/srv/elsewhere/shop"), "{err}");
        assert_no_compose_call(&r);

        let empty = compose_ps_line("mystery-1", "shop", None);
        let r = rec(vec![CmdOutput::ok(format!("{empty}\n"))]);
        let err = Action::ComposeUp
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &recr(r),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.starts_with("已有同名的 Compose 项目"), "{err}");
        assert!(err.contains("工作目录为空"), "{err}");
    }

    #[tokio::test]
    async fn compose_guard_normalizes_paths_component_by_component() {
        // 尾部斜杠、`//`、`/./` 都不影响判断。
        for dir in [
            "/srv/zaobot/compose/shop/",
            "/srv//zaobot/compose/shop",
            "/srv/zaobot/./compose/shop",
            "/srv/zaobot/compose/other/../shop",
        ] {
            let line = compose_ps_line("shop-web-1", "shop", Some(dir));
            let out = Action::ComposeOwned
                .execute(
                    &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                    &recr(rec(vec![CmdOutput::ok(format!("{line}\n"))])),
                    false,
                )
                .await
                .unwrap_or_else(|e| panic!("{dir} 应放行：{e}"));
            assert_eq!(out.fields["checked"], "true");
        }

        // 前缀相似但不是同一个目录：必须拒。
        let evil = compose_ps_line("evil-1", "shop", Some("/srv/zaobot/compose-evil/shop"));
        let err = Action::ComposeUp
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &recr(rec(vec![CmdOutput::ok(format!("{evil}\n"))])),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("/srv/zaobot/compose-evil/shop"), "{err}");
    }

    #[tokio::test]
    async fn compose_guard_preview_survives_docker_unavailable_but_real_run_fails() {
        // 预演：docker 不可用 → 通过，计划里有一行提示。
        let out = Action::ComposeUp
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert!(
            out.plan
                .iter()
                .any(|line| line.starts_with("未能检查是否存在同名的外部项目")),
            "{:?}",
            out.plan
        );

        // 真跑：同样的条件 → 失败，不能「在不知道的情况下继续」。
        let err = Action::ComposeUp
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(
            err.starts_with("无法确认是否已有同名的 Compose 项目"),
            "{err}"
        );

        // ps 本身失败（daemon 不通）也一样。
        let r = rec(vec![CmdOutput::fail(
            1,
            "Cannot connect to the Docker daemon\n",
        )]);
        let err = Action::ComposeOwned
            .execute(
                &args(&[("project", "shop"), ("file", GUARD_FILE)]),
                &recr(r),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("无法确认"), "{err}");
    }

    #[tokio::test]
    async fn compose_guard_never_lets_the_project_name_become_a_docker_option() {
        for project in ["-p", "--all", "Bad Name", "UPPER"] {
            let r = rec(vec![]);
            let err = Action::ComposeOwned
                .execute(
                    &args(&[("project", project), ("file", GUARD_FILE)]),
                    &recr(r.clone()),
                    false,
                )
                .await
                .unwrap_err();
            assert!(err.contains("参数 `project`"), "{project}: {err}");
            assert!(r.calls().is_empty(), "{project} 不该到达 docker");
        }
    }

    /// 整个 `compose_apply` 预演：`{{ zaobot.compose_root }}` 渲染出真实路径，
    /// 预演不要求 compose.yaml 已存在（它由上一步 file_write 在真跑时创建）。
    #[tokio::test]
    async fn compose_apply_preview_renders_zaobot_root_and_plans_compose() {
        let root = temp_root("preview");
        let e = preview_engine();
        e.set_zaobot_value("compose_root", s(&root));
        let r = e
            .run(
                &crate::builtin::get("compose_apply").unwrap(),
                args(&[
                    ("project", "myapp"),
                    ("file_content", "services:\n  app:\n    image: nginx:1.27\n"),
                ]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);

        let compose_file = format!("{}/myapp/compose.yaml", s(&root));
        assert_eq!(
            step_of(&r, "ensure_dir").plan,
            vec![format!("mkdir -p {}/myapp", s(&root))]
        );
        assert!(
            step_of(&r, "write_file")
                .plan
                .join(" ")
                .contains(&compose_file)
        );
        assert_eq!(
            step_of(&r, "pull").plan,
            vec![format!("docker compose -f {compose_file} -p myapp pull")]
        );
        let up = step_of(&r, "up");
        assert_eq!(
            up.plan[0],
            format!("docker compose -f {compose_file} -p myapp up -d")
        );
        // 预演的守卫查询在空替身上不可用：只允许多一行提示，不能是实际执行。
        assert!(
            up.plan[1..]
                .iter()
                .all(|line| line.starts_with("未能检查是否存在同名的外部项目")),
            "{:?}",
            up.plan
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compose_down_preview_is_dangerous_and_warns_about_volumes() {
        let root = temp_root("down-preview");
        let e = preview_engine();
        e.set_zaobot_value("compose_root", s(&root));
        let r = e
            .run(
                &crate::builtin::get("compose_down").unwrap(),
                args(&[("project", "myapp"), ("remove_volumes", "true")]),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, crate::engine::RunStatus::DryRun, "{:?}", r.steps);
        let down = step_of(&r, "down");
        assert_eq!(
            down.plan[0],
            format!(
                "docker compose -f {}/myapp/compose.yaml -p myapp down -v",
                s(&root)
            )
        );
        assert!(down.text.contains("不可恢复"), "{}", down.text);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 失败时**不回滚**：文件留着、容器可能已部分启动，由人决定 compose_down。
    #[tokio::test]
    async fn compose_apply_failure_keeps_the_file_and_never_rolls_back() {
        let root = temp_root("fail");
        let e = crate::Engine::new(dynr(Arc::new(
            MockRunner::new()
                .stub_args("docker", &["ps"], CmdOutput::ok(""))
                .stub_args(
                    "docker",
                    &["compose"],
                    CmdOutput::fail(
                        1,
                        "Error response from daemon: No such image: app:missing\n",
                    ),
                ),
        )));
        e.set_zaobot_value("compose_root", s(&root));
        let r = e
            .run(
                &crate::builtin::get("compose_apply").unwrap(),
                args(&[
                    ("project", "myapp"),
                    (
                        "file_content",
                        "services:\n  app:\n    image: app:missing\n",
                    ),
                ]),
                false,
            )
            .await
            .unwrap();

        assert_eq!(r.status, crate::engine::RunStatus::Failed);
        assert_eq!(step_of(&r, "ensure_dir").status, "ok");
        assert_eq!(step_of(&r, "write_file").status, "ok");
        assert_eq!(step_of(&r, "pull").status, "failed");
        assert_eq!(step_of(&r, "up").status, "skipped");
        // B-15：失败步骤的报告要保留上游 stderr 首行，而不是一句「拉取失败」。
        assert!(
            step_of(&r, "pull")
                .error
                .as_deref()
                .unwrap_or("")
                .contains("No such image: app:missing"),
            "报告丢了上游 stderr：{:?}",
            step_of(&r, "pull").error
        );
        assert!(
            r.rollbacks.is_empty(),
            "compose_apply 不回滚：删文件不会撤销已经发生的 pull / up"
        );
        let compose_file = root.join("myapp").join("compose.yaml");
        assert!(
            compose_file.exists(),
            "失败后文件必须留着——它是「容器从哪来的」唯一线索"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `<data_dir>/compose/...` 的 file_write 在预演与真跑里都过 guard：
    /// 白名单（data_dir/compose）优先于宿主禁区（data_dir）。
    #[tokio::test]
    async fn file_write_under_compose_root_passes_the_guard() {
        let root = temp_root("guard");
        let compose_root = root.join("compose");
        std::fs::create_dir_all(&compose_root).unwrap();
        let e = crate::Engine::new(dyn_runner());
        e.set_ownership(crate::Ownership::with_roots(
            vec![s(&compose_root)],
            vec![s(&root)],
        ));
        e.set_zaobot_value("compose_root", s(&compose_root));
        let yaml = r#"
id: guardcompose
name: 写入 compose
steps:
  - id: dir
    action: mkdir_p
    args: { path: "{{ zaobot.compose_root }}/foo" }
  - id: write
    action: file_write
    args:
      path: "{{ zaobot.compose_root }}/foo/compose.yaml"
      content: "services: {}"
"#;
        let dry = e
            .run(
                &crate::Playbook::from_yaml(yaml).unwrap(),
                BTreeMap::new(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            dry.status,
            crate::engine::RunStatus::DryRun,
            "{:?}",
            dry.steps
        );
        assert_eq!(dry.steps[1].status, "ok");

        let real = e
            .run(
                &crate::Playbook::from_yaml(yaml).unwrap(),
                BTreeMap::new(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            real.status,
            crate::engine::RunStatus::Ok,
            "{:?}",
            real.steps
        );
        assert!(compose_root.join("foo/compose.yaml").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------- B-03：.env 写入 ----------------

    fn env_tmp(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("zaobot-env-write-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn env_write_writes_atomically_with_0600() {
        let dir = env_tmp("mode");
        let path = dir.join(".env");
        let out = Action::EnvWrite
            .execute(
                &args(&[
                    ("path", path.to_str().unwrap()),
                    ("content", "DB_PASSWORD=hunter2\n"),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "DB_PASSWORD=hunter2\n"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "0600 是硬约束，实际 {mode:o}");
        assert!(
            !dir.join(".env.zaobot-tmp").exists(),
            "原子写的临时文件不能留下"
        );
        assert!(!out.text.contains("hunter2"), "报告泄露了 .env 内容");
        assert!(!out.fields.values().any(|v| v.contains("hunter2")));
        assert!(out.plan.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn env_write_empty_content_skips_without_creating_a_file() {
        let dir = env_tmp("empty");
        let path = dir.join(".env");
        let out = Action::EnvWrite
            .execute(
                &args(&[("path", path.to_str().unwrap()), ("content", "")]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap();
        assert!(!path.exists(), "没有内容就不该创建空 .env");
        assert!(out.text.contains("跳过"), "{}", out.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn env_write_dry_run_only_says_content_is_not_shown() {
        let dir = env_tmp("dry");
        let path = dir.join(".env");
        let out = Action::EnvWrite
            .execute(
                &args(&[
                    ("path", path.to_str().unwrap()),
                    ("content", "TOKEN=super-secret-sentinel"),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.text, "将写入 .env（内容不展示）");
        assert!(out.plan.is_empty(), "预演计划里也不能出现内容");
        assert!(!out.text.contains("super-secret-sentinel"));
        assert!(!path.exists(), "预演不落盘");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn env_write_refuses_files_not_named_dot_env() {
        let dir = env_tmp("name");
        let err = Action::EnvWrite
            .execute(
                &args(&[
                    ("path", dir.join("app.conf").to_str().unwrap()),
                    ("content", "X=1"),
                ]),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains(".env"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 敏感参数声明本身就是「不进报告」的依据；model 的清洗函数单独测。
    #[test]
    fn compose_apply_env_content_is_sensitive() {
        let pb = crate::builtin::get("compose_apply").unwrap();
        assert!(pb.sensitive_names().contains(&"env_content"));
        let provided = args(&[
            ("project", "shop"),
            ("file_content", "services: {}"),
            ("env_content", "TOKEN=secret"),
        ]);
        let redacted = pb.redact_params(&provided);
        assert_eq!(redacted["env_content"], "<redacted>");
        assert_eq!(redacted["project"], "shop");
        assert_eq!(pb.sensitive_values(&provided), vec!["TOKEN=secret"]);
    }

    // ---------------- B-05 应用商店动作 ----------------

    fn app_tmp(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("zaobot-app-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    const REDIS_SECRET: &str = "Smoke-Secret-12345";

    fn redis_params(port: u16) -> String {
        format!(r#"{{"PORT":"{port}","REDIS_PASSWORD":"{REDIS_SECRET}"}}"#)
    }

    fn app_args(
        data_dir: &std::path::Path,
        instance: &str,
        mode: &str,
    ) -> BTreeMap<String, String> {
        app_args_on(data_dir, instance, mode, 6390)
    }

    fn app_args_on(
        data_dir: &std::path::Path,
        instance: &str,
        mode: &str,
        port: u16,
    ) -> BTreeMap<String, String> {
        args(&[
            ("app", "redis"),
            ("instance", instance),
            ("params", redis_params(port).as_str()),
            ("mode", mode),
            ("data_dir", data_dir.to_str().unwrap()),
        ])
    }

    /// 成功部署会走 TCP 健康检查：绑一个回环端口当监听者。返回的
    /// listener 必须活到动作结束（健康探测只要求能建立连接）。
    fn listening_port() -> (u16, std::net::TcpListener) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        (port, listener)
    }

    fn redis_app_runner() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args("docker", &["ps"], CmdOutput::ok(""))
                .stub_args("ss", &["-ltn"], CmdOutput::ok(""))
                .stub_args("docker", &["compose"], CmdOutput::ok("")),
        )
    }

    fn write_instance_files(dir: &std::path::Path, instance: &str) {
        let app_dir = dir.join("apps").join(instance);
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(
            app_dir.join("compose.yaml"),
            "services:\n  old:\n    image: redis:8.12-alpine\n",
        )
        .unwrap();
        std::fs::write(
            app_dir.join(".env"),
            "# old\nPORT='6390'\nREDIS_PASSWORD='Old-Secret-12345'\n",
        )
        .unwrap();
    }

    /// 写入一个自定义旧实例（compose + .env），给主版本守卫测试用。
    fn write_guard_instance(dir: &std::path::Path, instance: &str, compose: &str, env: &str) {
        let app_dir = dir.join("apps").join(instance);
        std::fs::create_dir_all(&app_dir).unwrap();
        std::fs::write(app_dir.join("compose.yaml"), compose).unwrap();
        std::fs::write(app_dir.join(".env"), env).unwrap();
    }

    fn postgres_args(
        data_dir: &std::path::Path,
        instance: &str,
        mode: &str,
    ) -> BTreeMap<String, String> {
        args(&[
            ("app", "postgres"),
            ("instance", instance),
            (
                "params",
                r#"{"PORT":"5433","POSTGRES_PASSWORD":"Postgres-Pass-12345"}"#,
            ),
            ("mode", mode),
            ("data_dir", data_dir.to_str().unwrap()),
        ])
    }

    #[tokio::test]
    async fn app_deploy_preview_summarizes_without_writing_or_leaking() {
        let data = app_tmp("preview");
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(&app_args(&data, "redis-smoke", "deploy"), &runner, true)
            .await
            .unwrap();
        assert_eq!(out.fields["app"], "redis");
        assert_eq!(out.fields["instance"], "redis-smoke");
        assert_eq!(out.fields["ports"], "6390");
        assert!(out.text.contains("redis:8.12-alpine"), "{}", out.text);
        assert!(out.text.contains("写入"), "{}", out.text);
        assert!(!out.text.contains(REDIS_SECRET));
        assert!(!out.plan.iter().any(|p| p.contains(REDIS_SECRET)));
        assert!(
            out.plan.iter().any(|p| p.contains("compose.yaml")),
            "{:?}",
            out.plan
        );
        assert!(
            out.plan
                .iter()
                .any(|p| p.contains(".env") && p.contains("REDIS_PASSWORD")),
            "{:?}",
            out.plan
        );
        assert!(!data.join("apps/redis-smoke").exists(), "预演不创建目录");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_writes_template_and_0600_env_then_up() {
        let data = app_tmp("real");
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_on(&data, "redis-smoke", "deploy", port),
                &runner,
                false,
            )
            .await
            .unwrap();
        let app_dir = data.join("apps/redis-smoke");
        let compose = std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap();
        let env = std::fs::read_to_string(app_dir.join(".env")).unwrap();
        assert!(compose.contains("${REDIS_PASSWORD}"), "写盘的是模板");
        assert!(!compose.contains(REDIS_SECRET), "口令不能进 compose.yaml");
        assert!(env.contains(&format!("REDIS_PASSWORD='{REDIS_SECRET}'")));
        assert!(env.contains(&format!("PORT='{port}'")));
        assert_eq!(out.fields["mode"], "deploy");
        assert_eq!(out.fields["volumes"], "redis-smoke_redis_data");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(app_dir.join(".env"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, ".env 必须是 0600");
        }
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("compose -f - -p redis-smoke config --quiet")),
            "{calls:?}"
        );
        assert!(calls.iter().any(|c| c.ends_with("up -d")), "{calls:?}");
        assert!(
            calls.iter().any(|c| c.starts_with("ss -ltn")),
            "部署前必须查宿主端口：{calls:?}"
        );
        assert!(!out.text.contains(REDIS_SECRET));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_rejects_an_existing_dir_and_occupied_port() {
        let data = app_tmp("exists");
        write_instance_files(&data, "redis-smoke");
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let err = Action::AppDeploy
            .execute(&app_args(&data, "redis-smoke", "deploy"), &runner, false)
            .await
            .unwrap_err();
        assert!(err.contains("已存在"), "{err}");
        assert!(err.contains("redeploy"), "{err}");

        let data2 = app_tmp("port");
        let mock2 = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["ps"], CmdOutput::ok(""))
                .stub_args(
                    "ss",
                    &["-ltn"],
                    CmdOutput::ok("LISTEN 0 4096 127.0.0.1:6390 0.0.0.0:*\n"),
                ),
        );
        let runner2: Arc<dyn CommandRunner> = mock2.clone();
        let err = Action::AppDeploy
            .execute(&app_args(&data2, "redis-smoke", "deploy"), &runner2, false)
            .await
            .unwrap_err();
        assert!(err.contains("6390") && err.contains("占用"), "{err}");
        assert!(!data2.join("apps").exists(), "端口冲突时不能创建目录");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&data2);
    }

    #[tokio::test]
    async fn app_deploy_failure_down_and_removes_the_created_dir() {
        let data = app_tmp("fail");
        let compose_file = data.join("apps/redis-smoke/compose.yaml");
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["ps"], CmdOutput::ok(""))
                .stub_args("ss", &["-ltn"], CmdOutput::ok(""))
                .stub_args("docker", &["compose"], CmdOutput::ok(""))
                .stub_args(
                    "docker",
                    &[
                        "compose",
                        "-f",
                        compose_file.to_str().unwrap(),
                        "-p",
                        "redis-smoke",
                        "up",
                    ],
                    CmdOutput::fail(1, "Error: port is already allocated"),
                ),
        );
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let err = Action::AppDeploy
            .execute(&app_args(&data, "redis-smoke", "deploy"), &runner, false)
            .await
            .unwrap_err();
        assert!(err.contains("port is already allocated"), "{err}");
        assert!(err.contains("已删除本次创建的实例目录"), "{err}");
        assert!(!data.join("apps/redis-smoke").exists());
        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c.contains("down")),
            "失败后要 compose down：{calls:?}"
        );
        assert!(!err.contains(REDIS_SECRET));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_health_failure_cleans_up_the_instance() {
        let data = app_tmp("health-fail");
        // 绑定后立即释放：得到一个当前无人监听的端口。
        let port = {
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.local_addr().unwrap().port()
        };
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let params = app_args_on(&data, "redis-smoke", "deploy", port);
        let a = Args::new(&params);
        let err = app_deploy_with_health_timeout(&a, &runner, false, Some(1))
            .await
            .unwrap_err();
        assert!(err.contains("健康检查超时"), "{err}");
        assert!(err.contains(&format!("127.0.0.1:{port}")), "{err}");
        assert!(err.contains("已删除本次创建的实例目录"), "{err}");
        assert!(
            !data.join("apps/redis-smoke").exists(),
            "健康检查失败必须清理本次创建的目录"
        );
        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c.contains("down")),
            "失败后要 compose down：{calls:?}"
        );
        assert!(!err.contains(REDIS_SECRET));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn postgres_catalog_renders_tcp_health_and_pg18_volume() {
        let manifest = app_catalog::get("postgres").unwrap();
        let mut provided = app_params::defaults(&manifest);
        provided.insert("PORT".to_string(), "5433".to_string());
        provided.insert(
            "POSTGRES_PASSWORD".to_string(),
            "Postgres-Pass-123".to_string(),
        );
        let values = app_params::resolve(&manifest, &provided).unwrap();
        let rendered =
            app_render::render(&manifest, "pg-smoke", "/var/lib/zaobot", &values).unwrap();
        let health = rendered.health.expect("postgres 必须声明健康检查");
        assert_eq!(health.kind, zaobot_appstore::HealthKind::Tcp);
        assert_eq!(health.port, 5433);
        assert_eq!(health.timeout_secs, 120);
        assert!(
            rendered
                .compose
                .contains("postgres_data:/var/lib/postgresql\n"),
            "{}",
            rendered.compose
        );
        assert!(
            !rendered.compose.contains("/var/lib/postgresql/data"),
            "{}",
            rendered.compose
        );
    }

    #[tokio::test]
    async fn app_deploy_redeploy_backs_up_prev_and_keeps_the_dir() {
        let data = app_tmp("redeploy");
        write_instance_files(&data, "redis-smoke");
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_on(&data, "redis-smoke", "redeploy", port),
                &runner,
                false,
            )
            .await
            .unwrap();
        let app_dir = data.join("apps/redis-smoke");
        assert!(out.text.contains(".prev"), "{}", out.text);
        let prev = std::fs::read_to_string(app_dir.join("compose.yaml.prev")).unwrap();
        assert!(prev.contains("redis:8.12-alpine"), "旧 compose 必须备份");
        let prev_env = std::fs::read_to_string(app_dir.join(".env.prev")).unwrap();
        assert!(prev_env.contains("Old-Secret-12345"));
        let compose = std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap();
        assert!(compose.contains("redis:8.12-alpine"));
        assert!(compose.contains("${REDIS_PASSWORD}"));
        assert!(compose_file_exists(&app_dir));
        let _ = std::fs::remove_dir_all(&data);
    }

    fn compose_file_exists(dir: &std::path::Path) -> bool {
        dir.join("compose.yaml").is_file()
    }

    fn app_args_mirror(
        data_dir: &std::path::Path,
        mode: &str,
        params: &str,
        mirror: Option<&str>,
    ) -> BTreeMap<String, String> {
        let mut out = args(&[
            ("app", "redis"),
            ("instance", "redis-smoke"),
            ("params", params),
            ("mode", mode),
            ("data_dir", data_dir.to_str().unwrap()),
        ]);
        if let Some(mirror) = mirror {
            out.insert("image_mirror".to_string(), mirror.to_string());
        }
        out
    }

    #[tokio::test]
    async fn app_deploy_writes_the_mirror_into_compose_and_env() {
        let data = app_tmp("deploy-mirror");
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_mirror(&data, "deploy", &redis_params(port), Some("docker.1ms.run")),
                &runner,
                false,
            )
            .await
            .unwrap();
        let app_dir = data.join("apps/redis-smoke");
        let compose = std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap();
        let env = std::fs::read_to_string(app_dir.join(".env")).unwrap();
        assert!(
            compose.contains("image: docker.1ms.run/library/redis:8.12-alpine"),
            "{compose}"
        );
        assert!(
            env.contains("ZAOBOT_IMAGE_MIRROR='docker.1ms.run'"),
            "{env}"
        );
        assert_eq!(out.fields["image_mirror"], "docker.1ms.run");
        assert!(!out.text.contains(REDIS_SECRET));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_redeploy_reuses_env_password_when_blank() {
        let data = app_tmp("redeploy-blank-pass");
        write_instance_files(&data, "redis-smoke");
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_mirror(&data, "redeploy", &format!(r#"{{"PORT":"{port}"}}"#), None),
                &runner,
                false,
            )
            .await
            .unwrap();
        let env = std::fs::read_to_string(data.join("apps/redis-smoke/.env")).unwrap();
        assert!(
            env.contains("REDIS_PASSWORD='Old-Secret-12345'"),
            "口令留空必须沿用旧 .env：{env}"
        );
        assert!(!out.text.contains("Old-Secret-12345"));
        assert!(mock.calls().iter().any(|c| c.ends_with("up -d")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_redeploy_inherits_existing_image_mirror() {
        let data = app_tmp("redeploy-mirror");
        write_instance_files(&data, "redis-smoke");
        std::fs::write(
            data.join("apps/redis-smoke/.env"),
            "PORT='6390'\n\
             REDIS_PASSWORD='Old-Secret-12345'\n\
             ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'\n",
        )
        .unwrap();
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_mirror(&data, "redeploy", &format!(r#"{{"PORT":"{port}"}}"#), None),
                &runner,
                false,
            )
            .await
            .unwrap();
        let app_dir = data.join("apps/redis-smoke");
        let compose = std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap();
        let env = std::fs::read_to_string(app_dir.join(".env")).unwrap();
        assert!(
            compose.contains("image: docker.m.daocloud.io/library/redis:8.12-alpine"),
            "{compose}"
        );
        assert!(
            env.contains("ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'"),
            "{env}"
        );
        assert_eq!(out.fields["image_mirror"], "docker.m.daocloud.io");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_redeploy_explicit_empty_mirror_uses_official_source() {
        let data = app_tmp("redeploy-official");
        write_instance_files(&data, "redis-smoke");
        std::fs::write(
            data.join("apps/redis-smoke/.env"),
            "PORT='6390'\n\
             REDIS_PASSWORD='Old-Secret-12345'\n\
             ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'\n",
        )
        .unwrap();
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_mirror(
                    &data,
                    "redeploy",
                    &format!(r#"{{"PORT":"{port}"}}"#),
                    Some(""),
                ),
                &runner,
                false,
            )
            .await
            .unwrap();
        let app_dir = data.join("apps/redis-smoke");
        let compose = std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap();
        let env = std::fs::read_to_string(app_dir.join(".env")).unwrap();
        assert!(compose.contains("image: redis:8.12-alpine"), "{compose}");
        assert!(!compose.contains("daocloud"), "{compose}");
        assert!(!env.contains("ZAOBOT_IMAGE_MIRROR"), "{env}");
        assert_eq!(out.fields["image_mirror"], "");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_rejects_an_invalid_image_mirror() {
        let data = app_tmp("bad-mirror");
        let err = Action::AppDeploy
            .execute(
                &app_args_mirror(
                    &data,
                    "deploy",
                    &redis_params(6390),
                    Some("ftp://mirror.example"),
                ),
                &dyn_runner(),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("镜像加速地址"), "{err}");
        assert!(!data.join("apps").exists(), "参数错误不能创建目录");
        let _ = std::fs::remove_dir_all(&data);
    }

    // ---------------- C40-01：redeploy 主版本守卫 ----------------

    #[test]
    fn image_tag_major_handles_registries_mirrors_and_version_prefixes() {
        assert_eq!(image_tag_major("postgres:19-alpine"), Some(19));
        assert_eq!(image_tag_major("redis:8.12-alpine"), Some(8));
        assert_eq!(image_tag_major("louislam/uptime-kuma:2.5.13"), Some(2));
        assert_eq!(image_tag_major("traefik/whoami:v1.12.0"), Some(1));
        assert_eq!(
            image_tag_major("docker.m.daocloud.io/library/redis:7.4-alpine"),
            Some(7)
        );
        assert_eq!(
            image_tag_major("registry.example.com:5000/team/app:3"),
            Some(3),
            "registry 的端口不能被当成 tag"
        );
        for bad in [
            "redis",
            "registry.example.com:5000/team/app",
            "redis:latest",
            "redis:0",
            "redis@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            "",
        ] {
            assert_eq!(image_tag_major(bad), None, "{bad}");
        }
    }

    #[test]
    fn compose_image_values_reads_image_keys_and_ignores_lookalikes() {
        let compose = "services:\n  db:\n    image: postgres:16-alpine\n  # image: ignored:1\n  cache:\n    image: \"redis:7.4-alpine\"\n  app:\n    image:foo\n";
        assert_eq!(
            compose_image_values(compose),
            vec!["postgres:16-alpine", "redis:7.4-alpine"]
        );
    }

    #[tokio::test]
    async fn app_deploy_redeploy_rejects_postgres_major_upgrade_even_in_dry_run() {
        let data = app_tmp("guard-pg");
        let old_compose = "services:\n  postgres:\n    image: postgres:16-alpine\n";
        write_guard_instance(
            &data,
            "pg-smoke",
            old_compose,
            "PORT='5433'\nPOSTGRES_PASSWORD='Old-Pass-12345'\n",
        );
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();

        let err = Action::AppDeploy
            .execute(&postgres_args(&data, "pg-smoke", "redeploy"), &runner, true)
            .await
            .unwrap_err();
        assert!(err.contains("主版本升级不能原地重新部署"), "{err}");
        assert!(err.contains("postgres:16-alpine"), "{err}");
        assert!(err.contains("postgres:19-alpine"), "{err}");
        assert!(err.contains("用新实例名安装新版并迁移数据"), "{err}");

        let err = Action::AppDeploy
            .execute(
                &postgres_args(&data, "pg-smoke", "redeploy"),
                &runner,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("主版本升级不能原地重新部署"), "{err}");

        let app_dir = data.join("apps/pg-smoke");
        assert_eq!(
            std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap(),
            old_compose,
            "拒绝必须发生在写 compose 之前"
        );
        assert!(!app_dir.join("compose.yaml.prev").exists());
        assert!(!app_dir.join(".env.prev").exists());
        assert!(
            !mock.calls().iter().any(|c| c.contains("up -d")),
            "拒绝必须发生在 docker compose up 之前：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_redeploy_rejects_redis_major_upgrade() {
        let data = app_tmp("guard-redis");
        let old_compose = "services:\n  redis:\n    image: redis:7.4-alpine\n";
        write_guard_instance(
            &data,
            "redis-smoke",
            old_compose,
            "PORT='6390'\nREDIS_PASSWORD='Old-Secret-12345'\n",
        );
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let err = Action::AppDeploy
            .execute(&app_args(&data, "redis-smoke", "redeploy"), &runner, false)
            .await
            .unwrap_err();
        assert!(err.contains("主版本升级不能原地重新部署"), "{err}");
        assert!(err.contains("redis:7.4-alpine"), "{err}");
        assert!(err.contains("redis:8.12-alpine"), "{err}");
        assert!(
            !mock.calls().iter().any(|c| c.contains("up -d")),
            "{:?}",
            mock.calls()
        );
        let app_dir = data.join("apps/redis-smoke");
        assert_eq!(
            std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap(),
            old_compose
        );
        assert!(!app_dir.join("compose.yaml.prev").exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_redeploy_allows_same_major_whoami_update() {
        let data = app_tmp("guard-whoami");
        write_guard_instance(
            &data,
            "who-smoke",
            "services:\n  whoami:\n    image: traefik/whoami:v1.10\n",
            "PORT='18081'\n",
        );
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &args(&[
                    ("app", "whoami"),
                    ("instance", "who-smoke"),
                    ("params", r#"{"PORT":"18081"}"#),
                    ("mode", "redeploy"),
                    ("data_dir", data.to_str().unwrap()),
                ]),
                &runner,
                true,
            )
            .await
            .unwrap();
        assert!(out.text.contains("将重新部署"), "{}", out.text);
        assert_eq!(out.fields["images"], "traefik/whoami:v1.12.0");
        assert!(out.text.contains("traefik/whoami:v1.12.0"), "{}", out.text);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_deploy_redeploy_rejects_old_compose_without_recognizable_image() {
        for (tag, compose) in [
            (
                "no-image",
                "services:\n  old:\n    restart: unless-stopped\n",
            ),
            (
                "digest-only",
                "services:\n  old:\n    image: redis@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n",
            ),
        ] {
            let data = app_tmp(tag);
            write_guard_instance(
                &data,
                "redis-smoke",
                compose,
                "PORT='6390'\nREDIS_PASSWORD='Old-Secret-12345'\n",
            );
            let mock = redis_app_runner();
            let runner: Arc<dyn CommandRunner> = mock.clone();
            let err = Action::AppDeploy
                .execute(&app_args(&data, "redis-smoke", "redeploy"), &runner, false)
                .await
                .unwrap_err();
            assert!(err.contains("无法确认"), "{tag}: {err}");
            assert!(err.contains("人工确认"), "{tag}: {err}");
            let app_dir = data.join("apps/redis-smoke");
            assert_eq!(
                std::fs::read_to_string(app_dir.join("compose.yaml")).unwrap(),
                compose,
                "{tag}: 拒绝必须发生在写 compose 之前"
            );
            assert!(!app_dir.join("compose.yaml.prev").exists(), "{tag}");
            assert!(
                !mock.calls().iter().any(|c| c.contains("up -d")),
                "{tag}: {:?}",
                mock.calls()
            );
            let _ = std::fs::remove_dir_all(&data);
        }
    }

    #[tokio::test]
    async fn app_deploy_new_instance_is_not_blocked_by_the_major_guard() {
        let data = app_tmp("guard-new-deploy");
        let (port, _listen) = listening_port();
        let mock = redis_app_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDeploy
            .execute(
                &app_args_on(&data, "redis-new", "deploy", port),
                &runner,
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["mode"], "deploy");
        assert_eq!(out.fields["images"], "redis:8.12-alpine");
        let compose = std::fs::read_to_string(data.join("apps/redis-new/compose.yaml")).unwrap();
        assert!(compose.contains("image: redis:8.12-alpine"), "{compose}");
        assert!(
            mock.calls().iter().any(|c| c.ends_with("up -d")),
            "新部署必须照常执行：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_destroy_without_purge_keeps_volumes_and_dir() {
        let data = app_tmp("destroy-keep");
        write_instance_files(&data, "redis-smoke");
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["compose"], CmdOutput::ok("")));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDestroy
            .execute(
                &args(&[
                    ("app", "redis"),
                    ("instance", "redis-smoke"),
                    ("purge", "false"),
                    ("data_dir", data.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["purged"], "false");
        assert_eq!(out.fields["removed_volumes"], "false");
        assert_eq!(out.fields["ports"], "6390");
        assert!(out.text.contains("保留"), "{}", out.text);
        assert!(data.join("apps/redis-smoke").exists(), "目录必须保留");
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.contains("down") && !c.contains("--volumes")),
            "{calls:?}"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_destroy_purge_is_blocked_by_site_references() {
        let data = app_tmp("destroy-ref");
        write_instance_files(&data, "redis-smoke");
        let avail = data.join("nginx/sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("app.test.conf"),
            "# 由 ZaoBot 生成\n\
             # zaobot-meta: {\"v\":1,\"kind\":\"proxy\",\"domain\":\"app.test\",\"proxy\":{\"upstream\":\"127.0.0.1:6390\"}}\n\
             server {\n    server_name app.test;\n}\n",
        )
        .unwrap();

        let mock = Arc::new(MockRunner::new());
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let err = Action::AppDestroy
            .execute(
                &args(&[
                    ("app", "redis"),
                    ("instance", "redis-smoke"),
                    ("purge", "true"),
                    ("data_dir", data.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("app.test"), "{err}");
        assert!(err.contains("6390"), "{err}");
        assert!(mock.calls().is_empty(), "被引用时不能执行任何 docker 命令");
        assert!(data.join("apps/redis-smoke").exists());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_destroy_purge_removes_dir_and_volumes() {
        let data = app_tmp("destroy-purge");
        write_instance_files(&data, "redis-smoke");
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["compose"], CmdOutput::ok("")));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let out = Action::AppDestroy
            .execute(
                &args(&[
                    ("app", "redis"),
                    ("instance", "redis-smoke"),
                    ("purge", "true"),
                    ("data_dir", data.to_str().unwrap()),
                ]),
                &runner,
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["purged"], "true");
        assert!(out.text.contains("数据不可恢复"), "{}", out.text);
        assert!(
            out.plan.iter().any(|p| p.contains("down --volumes")),
            "{:?}",
            out.plan
        );
        assert!(
            out.plan.iter().any(|p| p.contains("rm -rf")),
            "{:?}",
            out.plan
        );

        let out = Action::AppDestroy
            .execute(
                &args(&[
                    ("app", "redis"),
                    ("instance", "redis-smoke"),
                    ("purge", "true"),
                    ("data_dir", data.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();
        assert!(out.fields["removed_volumes"] == "true");
        assert!(!data.join("apps/redis-smoke").exists());
        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c.contains("down --volumes")),
            "{calls:?}"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn listen_ports_parse_ss_output() {
        let text = "State  Recv-Q Send-Q Local Address:Port Peer Address:Port\n\
                    LISTEN 0      4096   127.0.0.1:20077  0.0.0.0:*\n\
                    LISTEN 0      4096   [::1]:20090      [::]:*\n\
                    LISTEN 0      4096   *:22             *:*\n";
        let ports = parse_listen_ports(text);
        assert!(ports.contains(&20077));
        assert!(ports.contains(&20090));
        assert!(ports.contains(&22));
        assert_eq!(ports.len(), 3);
    }

    // ---------------- B-07 应用启停 ----------------

    fn app_ctl_args(data: &std::path::Path, app: &str, instance: &str) -> BTreeMap<String, String> {
        args(&[
            ("app", app),
            ("instance", instance),
            ("data_dir", data.to_str().unwrap()),
        ])
    }

    fn write_app_instance(
        data: &std::path::Path,
        app: &str,
        instance: &str,
        env: &str,
    ) -> std::path::PathBuf {
        let dir = data.join("apps").join(instance);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("compose.yaml"),
            format!("services:\n  {app}:\n    image: {app}:test\n"),
        )
        .unwrap();
        std::fs::write(dir.join(".env"), env).unwrap();
        dir
    }

    /// (compose 内容, env 内容, compose mtime, env mtime)。启停前后必须完全一致。
    fn file_guard(
        dir: &std::path::Path,
    ) -> (
        Vec<u8>,
        Vec<u8>,
        std::time::SystemTime,
        std::time::SystemTime,
    ) {
        let compose_path = dir.join("compose.yaml");
        let env_path = dir.join(".env");
        let compose = std::fs::read(&compose_path).unwrap();
        let env = std::fs::read(&env_path).unwrap();
        let compose_mtime = std::fs::metadata(&compose_path)
            .unwrap()
            .modified()
            .unwrap();
        let env_mtime = std::fs::metadata(&env_path).unwrap().modified().unwrap();
        (compose, env, compose_mtime, env_mtime)
    }

    #[test]
    fn app_start_stop_are_known_write_actions() {
        for (name, action) in [
            ("app_start", Action::AppStart),
            ("app_stop", Action::AppStop),
            ("app_update", Action::AppUpdate),
        ] {
            assert!(is_known_action(name), "{name} 应在动作表里");
            assert_eq!(Action::parse(name), Some(action), "{name} 的解析");
            assert!(action.is_write(), "{name} 会改容器状态");
        }
    }

    #[tokio::test]
    async fn app_start_preview_reuses_files_and_runs_nothing() {
        let data = app_tmp("start-preview");
        let dir = write_app_instance(&data, "whoami", "who-smoke", "PORT='18081'\n");
        let before = file_guard(&dir);
        let mock = runner();
        let out = Action::AppStart
            .execute(
                &app_ctl_args(&data, "whoami", "who-smoke"),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["instance"], "who-smoke");
        assert_eq!(out.fields["ports"], "18081");
        assert_eq!(out.fields["health"], "http");
        assert!(out.text.contains("不重写"), "{}", out.text);
        assert!(
            out.plan[0].contains("compose.yaml") && out.plan[0].ends_with("up -d"),
            "{:?}",
            out.plan
        );
        assert!(
            out.plan.iter().any(|p| p.contains("健康检查")),
            "{:?}",
            out.plan
        );
        assert!(
            mock.calls().is_empty(),
            "预演不该执行任何命令：{:?}",
            mock.calls()
        );
        let after = file_guard(&dir);
        assert_eq!(before.0, after.0, "compose.yaml 内容不能被改写");
        assert_eq!(before.1, after.1, ".env 内容不能被改写");
        assert_eq!(before.2, after.2, "compose.yaml mtime 不能被改写");
        assert_eq!(before.3, after.3, ".env mtime 不能被改写");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_start_runs_up_and_waits_for_manifest_health() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let data = app_tmp("start-real");
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n")
                    .await;
            }
        });
        let dir = write_app_instance(&data, "whoami", "who-smoke", &format!("PORT='{port}'\n"));
        let before = file_guard(&dir);

        let mock = Arc::new(MockRunner::new().stub_args("docker", &["compose"], CmdOutput::ok("")));
        let out = Action::AppStart
            .execute(
                &app_ctl_args(&data, "whoami", "who-smoke"),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["status"], "running");
        assert_eq!(out.fields["health"], "http");
        assert!(out.text.contains("健康检查通过"), "{}", out.text);

        let calls = mock.calls();
        assert!(calls.iter().any(|c| c.ends_with("up -d")), "{calls:?}");
        assert!(
            calls
                .iter()
                .any(|c| c.contains(&format!("-f {}/compose.yaml -p who-smoke", dir.display()))),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains("down")),
            "启动不能 down/重建：{calls:?}"
        );

        let after = file_guard(&dir);
        assert_eq!(before.0, after.0, "compose.yaml 内容不能被改写");
        assert_eq!(before.1, after.1, ".env 内容不能被改写");
        assert_eq!(before.2, after.2, "compose.yaml mtime 不能被改写");
        assert_eq!(before.3, after.3, ".env mtime 不能被改写");

        server.abort();
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_start_failure_reports_without_rollback() {
        let data = app_tmp("start-fail");
        let dir = write_app_instance(&data, "whoami", "who-smoke", "PORT='18082'\n");
        let before = file_guard(&dir);
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(1, "Error: port is already allocated\n"),
        ));
        let err = Action::AppStart
            .execute(
                &app_ctl_args(&data, "whoami", "who-smoke"),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("port is already allocated"), "{err}");
        assert!(err.contains("未回滚"), "失败报告必须说明不回滚：{err}");
        let calls = mock.calls();
        assert!(
            !calls.iter().any(|c| c.contains("down")),
            "失败不能自动 down：{calls:?}"
        );
        assert!(dir.join("compose.yaml").is_file() && dir.join(".env").is_file());
        let after = file_guard(&dir);
        assert_eq!(before.0, after.0);
        assert_eq!(before.1, after.1);
        assert_eq!(before.2, after.2);
        assert_eq!(before.3, after.3);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_stop_previews_and_stops_without_down_or_rewrites() {
        let data = app_tmp("stop");
        let dir = write_app_instance(
            &data,
            "redis",
            "redis-smoke",
            "PORT='6390'\nREDIS_PASSWORD='Smoke-Secret-12345'\n",
        );
        let before = file_guard(&dir);
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["compose"], CmdOutput::ok("")));

        let dry_out = Action::AppStop
            .execute(
                &app_ctl_args(&data, "redis", "redis-smoke"),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            dry_out.plan,
            vec![format!(
                "docker compose -f {}/compose.yaml -p redis-smoke stop",
                dir.display()
            )]
        );
        assert!(dry_out.text.contains("容器保留"), "{}", dry_out.text);
        assert!(mock.calls().is_empty(), "预演不该执行命令");

        let out = Action::AppStop
            .execute(
                &app_ctl_args(&data, "redis", "redis-smoke"),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["status"], "stopped");
        assert_eq!(out.fields["ports"], "6390");
        assert!(!out.text.contains("Smoke-Secret-12345"), "{}", out.text);

        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c.ends_with(" -p redis-smoke stop")),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains("down")),
            "停止不能 down：{calls:?}"
        );

        let after = file_guard(&dir);
        assert_eq!(before.0, after.0, "compose.yaml 内容不能被改写");
        assert_eq!(before.1, after.1, ".env 内容不能被改写");
        assert_eq!(before.2, after.2, "compose.yaml mtime 不能被改写");
        assert_eq!(before.3, after.3, ".env mtime 不能被改写");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_start_stop_reject_unregistered_instance_and_missing_compose() {
        let data = app_tmp("ctl-missing");
        for action in [Action::AppStart, Action::AppStop] {
            let err = action
                .execute(&app_ctl_args(&data, "whoami", "gone"), &dyn_runner(), true)
                .await
                .unwrap_err();
            assert!(
                err.contains("实例目录不存在") && err.contains("gone"),
                "{err}"
            );
            assert!(err.contains("app_deploy"), "错误要指出下一步：{err}");
        }

        let empty = app_tmp("ctl-nocompose");
        std::fs::create_dir_all(empty.join("apps/who-smoke")).unwrap();
        for action in [Action::AppStart, Action::AppStop] {
            let err = action
                .execute(
                    &app_ctl_args(&empty, "whoami", "who-smoke"),
                    &dyn_runner(),
                    true,
                )
                .await
                .unwrap_err();
            assert!(err.contains("compose.yaml"), "{err}");
        }

        let err = Action::AppStart
            .execute(&app_ctl_args(&data, "wordpress", "wp"), &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(err.contains("catalog"), "{err}");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[tokio::test]
    async fn app_update_previews_pull_and_up_without_running_anything() {
        let data = app_tmp("update-preview");
        let dir = write_app_instance(&data, "whoami", "who-smoke", "PORT='18083'\n");
        let before = file_guard(&dir);
        let mock = runner();
        let out = Action::AppUpdate
            .execute(
                &app_ctl_args(&data, "whoami", "who-smoke"),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec![
                format!(
                    "docker compose -f {}/compose.yaml -p who-smoke pull",
                    dir.display()
                ),
                format!(
                    "docker compose -f {}/compose.yaml -p who-smoke up -d",
                    dir.display()
                ),
            ]
        );
        assert_eq!(out.fields["health"], "http");
        assert!(out.text.contains("保留"), "{}", out.text);
        assert!(out.text.contains("重新部署"), "{}", out.text);
        assert!(
            mock.calls().is_empty(),
            "预演不该执行任何命令：{:?}",
            mock.calls()
        );
        let after = file_guard(&dir);
        assert_eq!(before.0, after.0);
        assert_eq!(before.1, after.1);
        assert_eq!(before.2, after.2);
        assert_eq!(before.3, after.3);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_update_pulls_then_ups_and_keeps_files() {
        let data = app_tmp("update-real");
        let (port, _listen) = listening_port();
        let dir = write_app_instance(
            &data,
            "redis",
            "redis-smoke",
            &format!("PORT='{port}'\nREDIS_PASSWORD='Smoke-Secret-12345'\n"),
        );
        let before = file_guard(&dir);
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["compose"], CmdOutput::ok("")));
        let out = Action::AppUpdate
            .execute(
                &app_ctl_args(&data, "redis", "redis-smoke"),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields["status"], "running");
        assert_eq!(out.fields["ports"], port.to_string());
        assert_eq!(out.fields["image_mirror"], "");
        assert!(!out.text.contains("Smoke-Secret-12345"), "{}", out.text);

        let calls = mock.calls();
        let pull = calls
            .iter()
            .position(|c| c.ends_with(" -p redis-smoke pull"))
            .unwrap_or_else(|| panic!("缺少 compose pull：{calls:?}"));
        let up = calls
            .iter()
            .position(|c| c.ends_with(" -p redis-smoke up -d"))
            .unwrap_or_else(|| panic!("缺少 compose up：{calls:?}"));
        assert!(pull < up, "必须先 pull 再 up：{calls:?}");
        assert!(
            !calls.iter().any(|c| c.contains("down")),
            "更新不能 down：{calls:?}"
        );

        let after = file_guard(&dir);
        assert_eq!(before.0, after.0, "compose.yaml 内容不能被改写");
        assert_eq!(before.1, after.1, ".env 内容不能被改写");
        assert_eq!(before.2, after.2, "compose.yaml mtime 不能被改写");
        assert_eq!(before.3, after.3, ".env mtime 不能被改写");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_update_failure_reports_without_rollback_or_rewrites() {
        let data = app_tmp("update-fail");
        let dir = write_app_instance(&data, "whoami", "who-smoke", "PORT='18084'\n");
        let before = file_guard(&dir);
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(1, "Error: network unreachable\n"),
        ));
        let err = Action::AppUpdate
            .execute(
                &app_ctl_args(&data, "whoami", "who-smoke"),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("network unreachable"), "{err}");
        assert!(err.contains("未回滚"), "失败报告必须说明不回滚：{err}");
        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c.ends_with(" -p who-smoke pull")),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.ends_with("up -d")),
            "pull 失败后不能 up：{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains("down")),
            "失败不能自动 down：{calls:?}"
        );
        let after = file_guard(&dir);
        assert_eq!(before.0, after.0);
        assert_eq!(before.1, after.1);
        assert_eq!(before.2, after.2);
        assert_eq!(before.3, after.3);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn app_update_rejects_unregistered_instance() {
        let data = app_tmp("update-missing");
        let err = Action::AppUpdate
            .execute(&app_ctl_args(&data, "whoami", "gone"), &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(
            err.contains("实例目录不存在") && err.contains("gone"),
            "{err}"
        );
        assert!(err.contains("app_deploy"), "错误要指出下一步：{err}");
        let _ = std::fs::remove_dir_all(&data);
    }

    // ---------------- B-06a 受控运行时 ----------------

    fn debian(version: &str) -> OsRelease {
        OsRelease::parse(&format!(
            "ID=debian\nVERSION_ID=\"{version}\"\nPRETTY_NAME=\"Debian GNU/Linux {version}\"\n"
        ))
    }

    fn runtime_opts(data_dir: &str, version: Option<&str>) -> Options {
        Options {
            version: version.map(str::to_string),
            data_dir: data_dir.to_string(),
            os: "linux".into(),
            arch: "x86_64".into(),
            system_root: "/".into(),
            repo_consent: false,
        }
    }

    fn runtime_tmp(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("zaobot-runtime-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn runtime_actions_are_known_and_classified() {
        assert!(is_known_action("runtime_install"));
        assert!(is_known_action("runtime_status"));
        assert_eq!(
            Action::parse("runtime_install"),
            Some(Action::RuntimeInstall)
        );
        assert_eq!(Action::parse("runtime_status"), Some(Action::RuntimeStatus));
        assert!(Action::RuntimeInstall.is_write(), "安装会改系统包集合");
        assert!(!Action::RuntimeStatus.is_write(), "状态只读");
    }

    #[tokio::test]
    async fn runtime_install_php_multiversion_writes_pinned_repo_and_runs_selected_binary() {
        let root = runtime_tmp("php-multi");
        let os = OsRelease::parse(
            "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\nPRETTY_NAME=\"Debian 12\"\n",
        );
        let opts = Options {
            version: Some("8.3".into()),
            data_dir: "".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            system_root: root.to_string_lossy().into_owned(),
            repo_consent: true,
        };
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("apt-get", &["update"], CmdOutput::ok(""))
                .stub_args("apt-get", &["install"], CmdOutput::ok(""))
                .stub_args(
                    "systemctl",
                    &["enable", "--now", "php8.3-fpm"],
                    CmdOutput::ok(""),
                )
                .stub_ok("php8.3", "PHP 8.3.14 (cli)\n")
                .stub_args(
                    "ls",
                    &["-1", "/run/php"],
                    CmdOutput::ok("php8.3-fpm.sock\n"),
                ),
        );
        let r: Arc<dyn CommandRunner> = mock.clone();
        let out = runtime_install_with(Runtime::Php, &os, &opts, &r, false)
            .await
            .unwrap();
        assert_eq!(out.fields["php_package_version"], "8.3");
        assert_eq!(
            out.fields["repo_fingerprint"],
            runtimes::SURY_KEY_FINGERPRINT
        );
        assert!(out.fields["repo_source"].starts_with(&root.to_string_lossy().into_owned()));
        assert!(out.text.contains("PHP 8.3.14"), "{}", out.text);
        assert!(
            std::fs::read_to_string(root.join("usr/share/keyrings/zaobot-sury-php.asc"))
                .unwrap()
                .contains("BEGIN PGP PUBLIC KEY BLOCK")
        );
        assert!(
            std::fs::read_to_string(root.join("etc/apt/sources.list.d/zaobot-sury-php.list"))
                .unwrap()
                .contains("bookworm main")
        );
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == "apt-get install -y --no-install-recommends php8.3-fpm php8.3-cli"),
            "{calls:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn runtime_install_php_multiversion_preview_shows_repo_without_writing_or_running() {
        let root = runtime_tmp("php-multi-preview");
        let os = OsRelease::parse(
            "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\nPRETTY_NAME=\"Debian 12\"\n",
        );
        let opts = Options {
            version: Some("8.4".into()),
            data_dir: "".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            system_root: root.to_string_lossy().into_owned(),
            repo_consent: true,
        };
        let mock = runner();
        let r = dynr(mock.clone());
        let out = runtime_install_with(Runtime::Php, &os, &opts, &r, true)
            .await
            .unwrap();
        assert_eq!(out.fields["dry_run"], "true");
        assert_eq!(out.fields["php_package_version"], "8.4");
        assert_eq!(
            out.fields["repo_fingerprint"],
            runtimes::SURY_KEY_FINGERPRINT
        );
        assert!(out.text.contains("SURY 第三方仓库"), "{}", out.text);
        assert!(out.text.contains("zaobot-sury-php.asc"), "{}", out.text);
        assert!(
            out.text.contains(runtimes::SURY_KEY_FINGERPRINT),
            "{}",
            out.text
        );
        assert!(out.text.contains("php8.4-fpm"), "{}", out.text);
        assert!(mock.calls().is_empty(), "预演不能执行任何命令");
        assert!(
            !root.join("usr/share/keyrings/zaobot-sury-php.asc").exists(),
            "预演不能写 keyring"
        );
        assert!(
            !root
                .join("etc/apt/sources.list.d/zaobot-sury-php.list")
                .exists(),
            "预演不能写 sources"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn runtime_install_preview_lists_commands_packages_and_download_without_execution() {
        let data = runtime_tmp("preview");
        let mock = runner();
        let r = dynr(mock.clone());

        let out = runtime_install_with(
            Runtime::Docker,
            &debian("12"),
            &runtime_opts("", None),
            &r,
            true,
        )
        .await
        .unwrap();
        assert!(
            out.plan
                .iter()
                .any(|p| p == "apt-get install -y --no-install-recommends docker.io"),
            "{:?}",
            out.plan
        );
        assert!(out.text.contains("docker.io"), "{}", out.text);
        assert!(out.text.contains("docker-compose-plugin"), "{}", out.text);
        assert!(out.text.contains("未执行任何命令"), "{}", out.text);
        assert_eq!(out.fields["runtime"], "docker");
        assert_eq!(out.fields["distro_family"], "debian");
        assert!(mock.calls().is_empty(), "预演不能执行任何命令");

        let out = runtime_install_with(
            Runtime::Node,
            &debian("12"),
            &runtime_opts(data.to_str().unwrap(), Some("22.11.0")),
            &r,
            true,
        )
        .await
        .unwrap();
        assert!(
            out.plan
                .iter()
                .any(|p| p
                    .contains("https://nodejs.org/dist/v22.11.0/node-v22.11.0-linux-x64.tar.xz")),
            "{:?}",
            out.plan
        );
        assert!(
            out.text
                .contains("83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72"),
            "{}",
            out.text
        );
        assert!(
            out.text
                .contains(&format!("{}/runtimes/node/22.11.0", data.display())),
            "{}",
            out.text
        );
        assert!(!data.join("runtimes").exists(), "预演不创建目录");
        assert!(mock.calls().is_empty(), "预演不能执行任何命令");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn runtime_install_stops_on_required_failure_and_reports_completed() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "docker.io"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "apt-get",
                    &[
                        "install",
                        "-y",
                        "--no-install-recommends",
                        "docker-compose-plugin",
                    ],
                    CmdOutput::fail(100, "E: docker-compose-plugin not found\n"),
                ),
        );
        let r = dynr(mock.clone());

        let err = runtime_install_with(
            Runtime::Docker,
            &debian("12"),
            &runtime_opts("", None),
            &r,
            false,
        )
        .await
        .unwrap_err();
        assert!(err.contains("已完成：安装发行版包 docker.io"), "{err}");
        assert!(err.contains("可选步骤"), "{err}");
        assert!(err.contains("未自动卸载"), "{err}");
        let calls = mock.calls();
        assert!(
            calls.iter().any(|c| c.contains("docker-compose-plugin")),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains("compose version")),
            "验证步骤不该在失败之后继续跑：{calls:?}"
        );
    }

    #[tokio::test]
    async fn runtime_install_php_multiversion_failure_reports_repo_paths_and_keeps_files() {
        let root = runtime_tmp("php-multi-fail");
        let os = OsRelease::parse(
            "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\nPRETTY_NAME=\"Debian 12\"\n",
        );
        let opts = Options {
            version: Some("8.3".into()),
            data_dir: "".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            system_root: root.to_string_lossy().into_owned(),
            repo_consent: true,
        };
        let mock = Arc::new(MockRunner::new().stub_args(
            "apt-get",
            &["update"],
            CmdOutput::fail(100, "E: some repo failed\n"),
        ));
        let r = dynr(mock.clone());
        let err = runtime_install_with(Runtime::Php, &os, &opts, &r, false)
            .await
            .unwrap_err();
        // 失败后第三方源仍在：报告必须给出两个路径、URL 与指纹，否则用户不知道
        // 系统里多了一个 ZaoBot 写入的 apt 源。
        assert!(err.contains("zaobot-sury-php.asc"), "{err}");
        assert!(err.contains("zaobot-sury-php.list"), "{err}");
        assert!(err.contains(runtimes::SURY_KEY_FINGERPRINT), "{err}");
        assert!(err.contains("已安装的包不会自动卸载"), "{err}");
        assert!(
            root.join("usr/share/keyrings/zaobot-sury-php.asc").exists(),
            "失败时仓库文件按设计保留"
        );
        assert!(
            root.join("etc/apt/sources.list.d/zaobot-sury-php.list")
                .exists()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn runtime_install_optional_failure_warns_but_succeeds() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "docker.io"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "apt-get",
                    &[
                        "install",
                        "-y",
                        "--no-install-recommends",
                        "docker-compose-plugin",
                    ],
                    CmdOutput::fail(100, "E: not found\n"),
                )
                .stub_args("docker", &["version"], CmdOutput::ok("27.3.1\n"))
                .stub_args(
                    "docker",
                    &["compose", "version"],
                    CmdOutput::fail(1, "docker: 'compose' is not a docker command\n"),
                ),
        );
        let r = dynr(mock.clone());

        let out = runtime_install_with(
            Runtime::Docker,
            &debian("12"),
            &runtime_opts("", None),
            &r,
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.fields["docker_version"], "27.3.1");
        assert_eq!(out.fields["packages_installed"], "docker.io");
        assert!(
            out.fields["warnings"].contains("docker-compose-plugin"),
            "{:?}",
            out.fields
        );
        assert!(out.text.contains("警告"), "{}", out.text);
        assert!(out.text.contains("不执行 remove"), "{}", out.text);
        assert!(
            !out.fields.contains_key("optional_installed"),
            "可选步骤失败不能被记成已安装"
        );
    }

    #[tokio::test]
    async fn runtime_install_nginx_preview_lists_packages_and_optional_service() {
        let mock = runner();
        let r = dynr(mock.clone());
        let out = runtime_install_with(
            Runtime::Nginx,
            &debian("12"),
            &runtime_opts("", None),
            &r,
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            out.plan,
            vec![
                "apt-get install -y --no-install-recommends nginx",
                "systemctl enable --now nginx",
                "nginx -v",
            ]
        );
        assert!(out.text.contains("将新增包：nginx"), "{}", out.text);
        assert!(out.text.contains("可选启动服务"), "{}", out.text);
        assert!(out.text.contains("未执行任何命令"), "{}", out.text);
        assert_eq!(out.fields["packages"], "nginx");
        assert_eq!(out.fields["runtime"], "nginx");
        assert_eq!(out.fields["playbook"], "runtime_nginx");
        assert!(mock.calls().is_empty(), "预演不能执行任何命令");
    }

    #[tokio::test]
    async fn runtime_install_nginx_optional_service_failure_warns_but_succeeds() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "nginx"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "systemctl",
                    &["enable", "--now", "nginx"],
                    CmdOutput::fail(1, "Job for nginx.service failed because the control process exited with error code.\n"),
                )
                .stub_args(
                    "nginx",
                    &["-v"],
                    CmdOutput {
                        code: 0,
                        stdout: String::new(),
                        stderr: "nginx version: nginx/1.24.0\n".into(),
                    },
                ),
        );
        let r = dynr(mock.clone());

        let out = runtime_install_with(
            Runtime::Nginx,
            &debian("12"),
            &runtime_opts("", None),
            &r,
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.fields["packages_installed"], "nginx");
        assert_eq!(out.fields["nginx_version"], "1.24.0");
        assert!(
            out.fields["warnings"].contains("启动并设置 nginx 开机自启"),
            "{:?}",
            out.fields
        );
        assert!(out.text.contains("警告"), "{}", out.text);
        assert!(out.text.contains("Nginx 1.24.0"), "{}", out.text);
        assert!(
            mock.calls().iter().any(|call| call == "nginx -v"),
            "启动失败后仍要验证 nginx -v：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn runtime_install_nginx_tolerates_stderr_but_fails_when_verify_is_unavailable() {
        // `nginx -v` 把版本写到 stderr：exit 0 + 空 stdout 不是失败。
        let ok_mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "nginx"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "systemctl",
                    &["enable", "--now", "nginx"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "nginx",
                    &["-v"],
                    CmdOutput {
                        code: 0,
                        stdout: String::new(),
                        stderr: "nginx version: nginx/1.24.0\n".into(),
                    },
                ),
        );
        let out = runtime_install_with(
            Runtime::Nginx,
            &debian("12"),
            &runtime_opts("", None),
            &dynr(ok_mock),
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.fields["status"], "ok");
        assert_eq!(out.fields["nginx_version"], "1.24.0");
        assert!(out.fields["warnings"].is_empty(), "{:?}", out.fields);

        // 命令不可用（没有桩）必须让整次安装失败，且报告停在验证步骤。
        let missing = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "nginx"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "systemctl",
                    &["enable", "--now", "nginx"],
                    CmdOutput::ok(""),
                ),
        );
        let err = runtime_install_with(
            Runtime::Nginx,
            &debian("12"),
            &runtime_opts("", None),
            &dynr(missing),
            false,
        )
        .await
        .unwrap_err();
        assert!(err.contains("第 3 步"), "{err}");
        assert!(err.contains("nginx -v"), "{err}");
        assert!(err.contains("未自动卸载"), "{err}");
    }

    #[tokio::test]
    async fn runtime_install_node_rejects_a_sha256_mismatch_before_extracting() {
        let data = runtime_tmp("sha");
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("mkdir", "")
                .stub_ok("curl", "")
                .stub_ok("sha256sum", "deadbeef  node.tar.xz\n"),
        );
        let r = dynr(mock.clone());

        let err = runtime_install_with(
            Runtime::Node,
            &debian("12"),
            &runtime_opts(data.to_str().unwrap(), Some("22.11.0")),
            &r,
            false,
        )
        .await
        .unwrap_err();
        assert!(err.contains("sha256 不匹配"), "{err}");
        assert!(err.contains("已完成"), "{err}");
        let calls = mock.calls();
        assert!(!calls.iter().any(|c| c.starts_with("tar ")), "{calls:?}");
        assert!(!calls.iter().any(|c| c.contains("/bin/node")), "{calls:?}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn runtime_install_docker_already_present_is_detect_only() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.3.1, build abcdef\n"),
                )
                .stub_args("docker", &["version"], CmdOutput::ok("27.3.1\n"))
                .stub_args("docker", &["compose", "version"], CmdOutput::ok("2.29.7\n")),
        );
        let r = dynr(mock.clone());

        let out = runtime_install_with(
            Runtime::Docker,
            &debian("12"),
            &runtime_opts("", None),
            &r,
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.fields["already_installed"], "true");
        assert_eq!(out.fields["docker_version"], "27.3.1");
        assert_eq!(out.fields["docker_daemon"], "running");
        assert!(out.text.contains("不重复安装"), "{}", out.text);
        assert!(
            !mock.calls().iter().any(|c| c.starts_with("apt-get")),
            "已安装时不该再跑包管理器：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn runtime_install_node_already_managed_skips_download() {
        let data = runtime_tmp("node-skip");
        let bin = data.join("runtimes/node/22.11.0/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("node"), b"").unwrap();
        let bin_path = bin.join("node").to_string_lossy().into_owned();
        let mock = Arc::new(MockRunner::new().stub_ok(&bin_path, "v22.11.0\n"));
        let r = dynr(mock.clone());

        let out = runtime_install_with(
            Runtime::Node,
            &debian("12"),
            &runtime_opts(data.to_str().unwrap(), Some("22.11.0")),
            &r,
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.fields["already_installed"], "true");
        assert_eq!(out.fields["node_version"], "v22.11.0");
        assert!(out.text.contains("跳过下载"), "{}", out.text);
        assert_eq!(
            mock.calls(),
            vec![format!("{bin_path} --version")],
            "已托管时只验证，不下载"
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn runtime_install_validates_runtime_and_version_params() {
        let r = dyn_runner();
        let err = Action::RuntimeInstall
            .execute(&args(&[("runtime", "podman")]), &r, true)
            .await
            .unwrap_err();
        assert!(err.contains("只支持 docker / php / node / nginx"), "{err}");

        let err = Action::RuntimeInstall
            .execute(&args(&[]), &r, true)
            .await
            .unwrap_err();
        assert!(err.contains("缺少参数 `runtime`"), "{err}");

        let err = runtime_install_with(
            Runtime::Node,
            &debian("12"),
            &runtime_opts("/var/lib/zaobot", None),
            &r,
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("需要 `version`"), "{err}");

        let err = runtime_install_with(
            Runtime::Docker,
            &debian("12"),
            &runtime_opts("", Some("27.0.0")),
            &r,
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("不接受 `version`"), "{err}");
    }

    #[tokio::test]
    async fn runtime_status_reports_four_sections_and_stays_read_only() {
        let data = runtime_tmp("status");
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.3.1, build abcdef\n"),
                )
                .stub_args("docker", &["version"], CmdOutput::ok("27.3.1\n"))
                .stub_args(
                    "docker",
                    &["compose", "version"],
                    CmdOutput::fail(1, "no compose\n"),
                )
                .stub_args(
                    "php",
                    &["-v"],
                    CmdOutput::ok("PHP 8.2.20 (cli) (built: smoke)\n"),
                )
                .stub_args("php-fpm", &["-v"], CmdOutput::ok("PHP 8.2.20 (fpm-fcgi)\n"))
                .stub_args("ls", &["-1", "/etc/php"], CmdOutput::ok("8.2\n"))
                .stub_args(
                    "systemctl",
                    &["is-active", "php8.2-fpm"],
                    CmdOutput::ok("active\n"),
                )
                .stub_args(
                    "ls",
                    &["-1", "/run/php"],
                    CmdOutput::ok("php8.2-fpm.sock\n"),
                )
                .stub_args(
                    "nginx",
                    &["-v"],
                    CmdOutput {
                        code: 0,
                        stdout: String::new(),
                        stderr: "nginx version: nginx/1.24.0\n".into(),
                    },
                )
                .stub_args(
                    "systemctl",
                    &["is-active", "nginx"],
                    CmdOutput::ok("active\n"),
                ),
        );
        let r = dynr(mock.clone());

        let out = Action::RuntimeStatus
            .execute(&args(&[("data_dir", data.to_str().unwrap())]), &r, true)
            .await
            .unwrap();
        assert_eq!(out.fields["docker_version"], "27.3.1");
        assert_eq!(out.fields["docker_daemon"], "running");
        assert_eq!(out.fields["php_versions"], "8.2");
        assert_eq!(out.fields["node_versions"], "");
        assert_eq!(out.fields["nginx_installed"], "true");
        assert_eq!(out.fields["nginx_version"], "1.24.0");
        assert_eq!(out.fields["nginx_running"], "true");
        assert!(out.text.contains("Docker："), "{}", out.text);
        assert!(out.text.contains("PHP："), "{}", out.text);
        assert!(out.text.contains("Node 托管："), "{}", out.text);
        assert!(
            out.text.contains("Nginx：1.24.0；服务运行中"),
            "{}",
            out.text
        );
        assert!(out.plan.is_empty());
        let calls = mock.calls();
        for call in &calls {
            assert!(
                call.starts_with("docker ")
                    || call.starts_with("php ")
                    || call.starts_with("php-fpm ")
                    || call.starts_with("nginx ")
                    || call.starts_with("ls ")
                    || call.starts_with("systemctl is-active "),
                "状态动作发出了一条非只读/意料之外的命令：{call}"
            );
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn http_status_line_is_checked() {
        assert!(http_status_ok("HTTP/1.1 200 OK\r\n"));
        assert!(http_status_ok("HTTP/1.0 302 Found\r\n"));
        assert!(!http_status_ok("HTTP/1.1 500 Internal Server Error\r\n"));
        assert!(!http_status_ok("garbage"));
    }

    #[test]
    fn app_instance_values_merge_defaults_and_env() {
        let manifest = app_catalog::get("redis").unwrap();
        let values = app_instance_values(
            &manifest,
            "# x\nPORT='6390'\nREDIS_PASSWORD='Abc-123456789'\n",
        );
        assert_eq!(values["PORT"], "6390");
        assert_eq!(values["REDIS_PASSWORD"], "Abc-123456789");
    }

    // ---------------- 站点备份与恢复（M16-06） ----------------

    #[cfg(unix)]
    fn site_backup_dir(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("zaobot-site-backup-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sites-available")).unwrap();
        std::fs::create_dir_all(dir.join("snippets")).unwrap();
        std::fs::create_dir_all(dir.join("backups")).unwrap();
        // 站点里的用户数据 / 日志 / 证书都不该进包；放几份做反例。
        std::fs::create_dir_all(dir.join("www")).unwrap();
        std::fs::write(dir.join("www/index.html"), "user data").unwrap();
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("logs/a.access.log"), "log").unwrap();
        std::fs::create_dir_all(dir.join("certs")).unwrap();
        std::fs::write(dir.join("certs/a.pem"), "cert").unwrap();
        dir
    }

    #[cfg(unix)]
    fn write_zaobot_site(
        root: &std::path::Path,
        domain: &str,
        snippets: &[&str],
        body: &str,
    ) -> String {
        let meta = serde_json::json!({
            "v": 1,
            "kind": "static",
            "domain": domain,
            "root": format!("/srv/{domain}"),
            "snippets": snippets,
        });
        let text = format!("# 由 ZaoBot 生成\n# zaobot-meta: {meta}\n{body}\n");
        std::fs::write(
            root.join("sites-available").join(format!("{domain}.conf")),
            &text,
        )
        .unwrap();
        text
    }

    #[cfg(unix)]
    fn site_backup_args(
        root: &std::path::Path,
        domain: &str,
        backup_dir: &std::path::Path,
    ) -> BTreeMap<String, String> {
        args(&[
            ("domain", domain),
            ("site_root", root.to_str().unwrap()),
            ("backup_dir", backup_dir.to_str().unwrap()),
        ])
    }

    #[cfg(unix)]
    fn site_restore_args(
        root: &std::path::Path,
        domain: &str,
        archive: &std::path::Path,
        backup_dir: &std::path::Path,
    ) -> BTreeMap<String, String> {
        args(&[
            ("domain", domain),
            ("archive", archive.to_str().unwrap()),
            ("site_root", root.to_str().unwrap()),
            ("backup_dir", backup_dir.to_str().unwrap()),
            ("data_dir", root.to_str().unwrap()),
        ])
    }

    #[cfg(unix)]
    fn tar_names(archive: &std::path::Path) -> Vec<String> {
        let out = std::process::Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tar -tzf 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut names: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    fn tar_member(archive: &std::path::Path, member: &str) -> String {
        let out = std::process::Command::new("tar")
            .arg("-xOzf")
            .arg(archive)
            .arg(member)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "tar -xOzf 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_backup_tar_contains_exactly_config_and_referenced_snippets() {
        let root = site_backup_dir("exact");
        let backup_dir = root.join("backups");
        write_zaobot_site(
            &root,
            "a.com",
            &["shared", "second"],
            "server { listen 80; }",
        );
        std::fs::write(root.join("snippets/shared.conf"), "add_header X-A 1;\n").unwrap();
        std::fs::write(root.join("snippets/second.conf"), "add_header X-B 1;\n").unwrap();
        // 未被引用的片段不能进包。
        std::fs::write(root.join("snippets/unused.conf"), "add_header X-C 1;\n").unwrap();

        let runner: Arc<dyn CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());
        let out = Action::SiteBackup
            .execute(
                &site_backup_args(&root, "a.com", &backup_dir),
                &runner,
                false,
            )
            .await
            .unwrap();

        let archive = std::path::PathBuf::from(&out.fields["path"]);
        assert!(archive.is_file());
        assert_eq!(
            out.fields["files"],
            "sites-available/a.com.conf,snippets/second.conf,snippets/shared.conf",
            "清单顺序要稳定（配置在前，片段按名字排序）"
        );
        assert_eq!(
            tar_names(&archive),
            vec![
                "sites-available/a.com.conf".to_string(),
                "snippets/second.conf".to_string(),
                "snippets/shared.conf".to_string(),
            ],
            "恰好配置 + 被引用片段；不含未引用片段、站点文件、日志、证书"
        );
        assert!(out.text.contains("已备份"), "{}", out.text);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_backup_rejects_external_sites_and_missing_snippets() {
        let root = site_backup_dir("reject");
        let backup_dir = root.join("backups");
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());

        std::fs::write(
            root.join("sites-available/hand.com.conf"),
            "server { server_name hand.com; }\n",
        )
        .unwrap();
        let err = Action::SiteBackup
            .execute(
                &site_backup_args(&root, "hand.com", &backup_dir),
                &runner,
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("zaobot-meta"), "{err}");
        assert!(err.contains("外部站"), "{err}");

        write_zaobot_site(&root, "a.com", &["gone"], "server { listen 80; }");
        let err = Action::SiteBackup
            .execute(
                &site_backup_args(&root, "a.com", &backup_dir),
                &runner,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("引用的片段 gone 不存在"), "{err}");
        assert!(
            std::fs::read_dir(&backup_dir).unwrap().next().is_none(),
            "缺片段时不能留下半份备份"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_backup_dry_run_plans_the_tar_and_writes_nothing() {
        let root = site_backup_dir("dry");
        let backup_dir = root.join("backups");
        write_zaobot_site(&root, "a.com", &["shared"], "server { listen 80; }");
        std::fs::write(root.join("snippets/shared.conf"), "add_header X-A 1;\n").unwrap();

        let out = Action::SiteBackup
            .execute(
                &site_backup_args(&root, "a.com", &backup_dir),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();

        assert!(out.text.contains("预演不落盘"), "{}", out.text);
        assert!(
            out.plan
                .iter()
                .any(|p| p.starts_with("tar -czf ") && p.contains("-C ")),
            "{:?}",
            out.plan
        );
        assert!(
            out.plan
                .iter()
                .any(|p| p.trim() == "sites-available/a.com.conf"),
            "预演要列出文件清单：{:?}",
            out.plan
        );
        assert!(
            out.plan.iter().any(|p| p.trim() == "snippets/shared.conf"),
            "{:?}",
            out.plan
        );
        assert_eq!(out.fields["bytes"], "0");
        assert!(
            std::fs::read_dir(&backup_dir).unwrap().next().is_none(),
            "预演不能创建备份文件"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_restore_overwrites_the_config_and_keeps_a_pre_restore_backup() {
        let root = site_backup_dir("restore");
        let backup_dir = root.join("backups");
        write_zaobot_site(&root, "a.com", &["shared"], "server { listen 80; }");
        std::fs::write(root.join("snippets/shared.conf"), "add_header X-A 1;\n").unwrap();
        let runner: Arc<dyn CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());

        let backup = Action::SiteBackup
            .execute(
                &site_backup_args(&root, "a.com", &backup_dir),
                &runner,
                false,
            )
            .await
            .unwrap();
        let archive = std::path::PathBuf::from(&backup.fields["path"]);

        let modified = "server { listen 8080; } # modified\n";
        std::fs::write(root.join("sites-available/a.com.conf"), modified).unwrap();

        let out = Action::SiteRestore
            .execute(
                &site_restore_args(&root, "a.com", &archive, &backup_dir),
                &runner,
                false,
            )
            .await
            .unwrap();

        let restored = std::fs::read_to_string(root.join("sites-available/a.com.conf")).unwrap();
        assert!(restored.contains("listen 80;"), "{restored}");
        let pre = std::path::PathBuf::from(&out.fields["pre_restore"]);
        assert!(pre.is_file(), "恢复成功后也要保留 pre-restore");
        assert!(pre.to_string_lossy().contains("-pre-restore.tar.gz"));
        assert_eq!(tar_member(&pre, "sites-available/a.com.conf"), modified);
        assert!(out.text.contains("pre-restore"), "{}", out.text);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_restore_rejects_a_parent_traversal_member_before_writing() {
        let root = site_backup_dir("traversal");
        let backup_dir = root.join("backups");
        let original = write_zaobot_site(&root, "a.com", &[], "server { listen 80; } # current");

        // 用 GNU tar 的 --transform 造一份含 `../evil.conf` 的真实坏包：
        // 它既带本站配置（能过「包里有配置」检查），又多出一条越界条目。
        let stage = root.join("stage");
        std::fs::create_dir_all(stage.join("sites-available")).unwrap();
        std::fs::write(
            stage.join("sites-available/a.com.conf"),
            "server { } # pwn\n",
        )
        .unwrap();
        std::fs::write(stage.join("evil.conf"), "evil\n").unwrap();
        let archive = backup_dir.join("a.com-20261122-120000.tar.gz");
        let made = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&stage)
            .arg("--transform=s|^evil.conf$|../evil.conf|")
            .arg("sites-available/a.com.conf")
            .arg("evil.conf")
            .output()
            .unwrap();
        assert!(
            made.status.success(),
            "构造坏包失败：{}",
            String::from_utf8_lossy(&made.stderr)
        );

        let runner: Arc<dyn CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());
        let err = Action::SiteRestore
            .execute(
                &site_restore_args(&root, "a.com", &archive, &backup_dir),
                &runner,
                false,
            )
            .await
            .unwrap_err();

        assert!(err.contains("../evil.conf"), "{err}");
        assert!(err.contains("未自动还原"), "{err}");
        assert_eq!(
            std::fs::read_to_string(root.join("sites-available/a.com.conf")).unwrap(),
            original,
            "坏包必须在覆盖之前被拒"
        );
        assert!(
            !root.join("evil.conf").exists() && !root.parent().unwrap().join("evil.conf").exists(),
            "越界条目不能落盘"
        );
        // 失败报告里也要有 pre-restore 路径（安全网已生成）。
        assert!(err.contains("pre-restore.tar.gz"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 条目名对得上不代表内容属于该域名：归档里的 `sites-available/a.com.conf`
    /// 可能是一份别的站的旧配置或伪造文件。预演与真跑都必须在覆盖之前拒绝，
    /// 且当前配置一个字都不动。
    #[cfg(unix)]
    #[tokio::test]
    async fn site_restore_rejects_an_archive_owned_by_another_domain() {
        let root = site_backup_dir("restore-foreign");
        let backup_dir = root.join("backups");
        std::fs::create_dir_all(&backup_dir).unwrap();
        let current = write_zaobot_site(&root, "a.com", &[], "server { listen 80; } # current");
        let runner: Arc<dyn CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());

        // 两份内容都不属于 a.com：一份 zaobot-meta 是 b.com，一份干脆没有 meta。
        let foreign = format!(
            "# 由 ZaoBot 生成\n# zaobot-meta: {}\nserver {{ listen 8080; }}\n",
            serde_json::json!({
                "v": 1,
                "kind": "static",
                "domain": "b.com",
                "root": "/srv/b.com",
                "snippets": [],
            })
        );
        let no_meta = "server { listen 8081; } # hand-written\n";
        for (idx, (seq, body)) in [("foreign", foreign.as_str()), ("no-meta", no_meta)]
            .into_iter()
            .enumerate()
        {
            let stage = root.join(format!("stage-{seq}"));
            std::fs::create_dir_all(stage.join("sites-available")).unwrap();
            std::fs::write(stage.join("sites-available/a.com.conf"), body).unwrap();
            let archive = backup_dir.join(format!("a.com-20261122-1200{idx:02}.tar.gz"));
            let made = std::process::Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&stage)
                .arg("sites-available/a.com.conf")
                .output()
                .unwrap();
            assert!(
                made.status.success(),
                "构造坏包失败：{}",
                String::from_utf8_lossy(&made.stderr)
            );

            for dry in [true, false] {
                let err = Action::SiteRestore
                    .execute(
                        &site_restore_args(&root, "a.com", &archive, &backup_dir),
                        &runner,
                        dry,
                    )
                    .await
                    .unwrap_err();
                assert!(
                    err.contains("归档里的配置不属于该域名"),
                    "dry={dry} seq={seq}：{err}"
                );
                assert_eq!(
                    std::fs::read_to_string(root.join("sites-available/a.com.conf")).unwrap(),
                    current,
                    "被拒绝的恢复不能覆盖当前配置（dry={dry} seq={seq}）"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn site_restore_dry_run_plans_and_leaves_the_disk_alone() {
        let root = site_backup_dir("restore-dry");
        let backup_dir = root.join("backups");
        write_zaobot_site(&root, "a.com", &[], "server { listen 80; }");
        let runner: Arc<dyn CommandRunner> = Arc::new(zaobot_tools::SystemRunner::new());
        let backup = Action::SiteBackup
            .execute(
                &site_backup_args(&root, "a.com", &backup_dir),
                &runner,
                false,
            )
            .await
            .unwrap();
        let archive = std::path::PathBuf::from(&backup.fields["path"]);
        std::fs::write(
            root.join("sites-available/a.com.conf"),
            "server { listen 8080; }\n",
        )
        .unwrap();

        let out = Action::SiteRestore
            .execute(
                &site_restore_args(&root, "a.com", &archive, &backup_dir),
                &runner,
                true,
            )
            .await
            .unwrap();

        assert!(
            out.plan
                .iter()
                .any(|p| p.starts_with("tar -czf ") && p.contains("-pre-restore.tar.gz")),
            "预演要显示 pre-restore 打包命令：{:?}",
            out.plan
        );
        assert!(
            out.plan.iter().any(|p| p.contains("zaobot_files 安全解压")),
            "{:?}",
            out.plan
        );
        assert_eq!(
            std::fs::read_to_string(root.join("sites-available/a.com.conf")).unwrap(),
            "server { listen 8080; }\n",
            "预演不能覆盖配置"
        );
        let pre_count = std::fs::read_dir(&backup_dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains("-pre-restore.tar.gz")
            })
            .count();
        assert_eq!(pre_count, 0, "预演不能生成 pre-restore");
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------- M17-02：数据库写动作 ----------------

    const DB_SECRET: &str = "ZAOBOT-DB-SENTINEL-9f3a";

    fn db_tmp(tag: &str) -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("zaobot-dbact-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    /// 目录里的文件名（排序后）。保留清理的断言都用它，避免依赖遍历顺序。
    fn names_in(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    fn db_base(a: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m = args(&[
            ("engine", "mysql"),
            ("connection", "local"),
            ("database", "app"),
        ]);
        for (k, v) in a {
            m.insert(k.to_string(), v.to_string());
        }
        m
    }

    fn stdin_text(spec: &CmdSpec) -> String {
        String::from_utf8(spec.stdin.clone().unwrap_or_default()).unwrap()
    }

    fn mysql_runner() -> (Arc<MockRunner>, Arc<dyn CommandRunner>) {
        let mock = Arc::new(MockRunner::new().stub_ok("mysql", ""));
        let runner = dynr(mock.clone());
        (mock, runner)
    }

    #[test]
    fn nine_db_actions_are_known_and_write() {
        for name in [
            "db_create",
            "db_drop",
            "db_user_create",
            "db_user_password",
            "db_user_drop",
            "db_grant",
            "db_revoke",
            "db_dump",
            "db_restore",
        ] {
            let action = Action::parse(name).unwrap_or_else(|| panic!("{name} 必须能解析"));
            assert!(action.is_write(), "{name} 是写动作");
            assert!(is_known_action(name));
        }
    }

    // ---------------- M17-04：连接解析器 ----------------

    /// 固定返回一个 TCP 连接的解析器。`local` 仍走本机默认。
    struct FixedDbResolver {
        runner: Arc<dyn CommandRunner>,
        engine: DbEngine,
        user: String,
        host: String,
        port: u16,
    }

    impl crate::engine::DbConnResolver for FixedDbResolver {
        fn resolve(&self, id: &str, engine: Option<DbEngine>) -> Result<DbClient, String> {
            if id == "local" {
                let e = engine.unwrap_or(self.engine);
                return Ok(DbClient::local_default(self.runner.clone(), e));
            }
            if let Some(e) = engine
                && e != self.engine
            {
                return Err(format!(
                    "连接 `{id}` 的引擎是 {}，与要求的 {} 不一致",
                    self.engine.as_str(),
                    e.as_str()
                ));
            }
            Ok(DbClient::new(
                self.runner.clone(),
                self.engine,
                DbEndpoint {
                    socket: None,
                    host: self.host.clone(),
                    port: self.port,
                },
                DbCredentials::new(self.user.clone(), Some("Resolved-Pass-9")),
            ))
        }
    }

    fn fixed_resolver(
        runner: Arc<dyn CommandRunner>,
        engine: DbEngine,
    ) -> Arc<dyn crate::engine::DbConnResolver> {
        Arc::new(FixedDbResolver {
            runner,
            engine,
            user: "dbadmin".into(),
            host: "db.internal".into(),
            port: 3307,
        })
    }

    /// 九个内置数据库剧本的 `connection` 必须是自由文本（local 或连接 id），
    /// 否则动作层的解析器根本收不到 id。dump/restore 的 `backup_dir` 由 server
    /// 注入，剧本不再声明它。
    #[test]
    fn db_playbooks_accept_connection_ids_and_hide_backup_dir() {
        for id in [
            "db_create",
            "db_drop",
            "db_user_create",
            "db_user_password",
            "db_user_drop",
            "db_grant",
            "db_revoke",
            "db_dump",
            "db_restore",
        ] {
            let pb = crate::builtin::get(id).unwrap();
            let conn = pb
                .params
                .iter()
                .find(|p| p.name == "connection")
                .unwrap_or_else(|| panic!("{id} 缺 connection 参数"));
            assert_eq!(
                conn.kind,
                crate::model::ParamKind::String,
                "{id} 的 connection 要接受连接 id"
            );
            assert!(conn.options.is_empty(), "{id} 不能再限制 options");
            assert_eq!(
                conn.default.as_deref(),
                Some("local"),
                "{id} 的缺省仍是 local"
            );
        }
        for id in ["db_dump", "db_restore"] {
            let pb = crate::builtin::get(id).unwrap();
            assert!(
                pb.params.iter().all(|p| p.name != "backup_dir"),
                "{id} 不能声明 backup_dir：目录由 server 注入"
            );
        }
    }

    /// `connection: <id>` 时动作使用解析出的 host/port/user（argv 断言）。
    #[tokio::test]
    async fn db_connection_id_uses_resolved_endpoint_and_user() {
        let (mock, runner) = mysql_runner();
        let resolver = fixed_resolver(runner.clone(), DbEngine::MySql);
        Action::DbDrop
            .execute_with(
                &db_base(&[("connection", "d_remote")]),
                &runner,
                false,
                Some(&resolver),
                None,
            )
            .await
            .unwrap();

        let spec = &mock.specs()[0];
        let joined = spec.args.join(" ");
        assert!(joined.contains("-h db.internal"), "{joined}");
        assert!(joined.contains("-P 3307"), "{joined}");
        assert!(joined.contains("-u dbadmin"), "{joined}");
        assert!(!joined.contains("Resolved-Pass-9"), "口令不能进 argv");
    }

    /// 没有解析器（单元测试）时非 local 必须报错，且不起子进程。
    #[tokio::test]
    async fn db_action_without_resolver_rejects_non_local_connection() {
        let (mock, runner) = mysql_runner();
        let err = Action::DbDrop
            .execute_with(
                &db_base(&[("connection", "d_remote")]),
                &runner,
                false,
                None,
                None,
            )
            .await
            .unwrap_err();
        assert!(err.contains("只支持 local"), "{err}");
        assert!(err.contains("d_remote"), "{err}");
        assert!(mock.calls().is_empty(), "非法连接不该启动客户端");
    }

    /// 连接类型与动作的 engine 不一致时在连库之前拒绝。
    #[tokio::test]
    async fn db_action_rejects_engine_mismatch() {
        let (mock, runner) = mysql_runner();
        let resolver = fixed_resolver(runner.clone(), DbEngine::Postgres);
        let err = Action::DbCreate
            .execute_with(
                &db_base(&[("connection", "d_pg")]),
                &runner,
                false,
                Some(&resolver),
                None,
            )
            .await
            .unwrap_err();
        assert!(err.contains("不一致"), "{err}");
        assert!(mock.calls().is_empty(), "引擎不一致不该连库");
    }

    /// 有解析器时 `local` 仍走本机默认（root + socket），不是连接表。
    #[tokio::test]
    async fn local_with_resolver_keeps_the_default_credentials() {
        let (mock, runner) = mysql_runner();
        let resolver = fixed_resolver(runner.clone(), DbEngine::MySql);
        Action::DbDrop
            .execute_with(&db_base(&[]), &runner, false, Some(&resolver), None)
            .await
            .unwrap();
        let spec = &mock.specs()[0];
        assert!(
            spec.args.join(" ").contains("-u root"),
            "local 的语义是本机 root：{:?}",
            spec.args
        );
        assert!(
            !spec.args.join(" ").contains("db.internal"),
            "local 不该用连接表里的主机：{:?}",
            spec.args
        );
    }

    #[tokio::test]
    async fn db_create_dry_plan_and_real_stdin_are_exact() {
        let out = Action::DbCreate
            .execute(&db_base(&[]), &dyn_runner(), true)
            .await
            .unwrap();
        assert_eq!(out.plan, vec!["CREATE DATABASE app CHARACTER SET utf8mb4"]);

        let (mock, runner) = mysql_runner();
        Action::DbCreate
            .execute(
                &db_base(&[("charset", "utf8mb4_unicode_ci")]),
                &runner,
                false,
            )
            .await
            .unwrap();
        let spec = &mock.specs()[0];
        assert_eq!(
            String::from_utf8(spec.stdin.clone().unwrap()).unwrap(),
            "CREATE DATABASE app CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        );
        assert!(!spec.args.join(" ").contains("CREATE DATABASE"));

        let err = Action::DbCreate
            .execute(&db_base(&[("charset", "latin1")]), &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(err.contains("charset"), "{err}");
    }

    #[tokio::test]
    async fn db_drop_statement_is_exact() {
        let (mock, runner) = mysql_runner();
        let out = Action::DbDrop
            .execute(&db_base(&[]), &runner, false)
            .await
            .unwrap();
        assert_eq!(out.text, "已删除数据库 app");
        assert_eq!(
            String::from_utf8(mock.specs()[0].stdin.clone().unwrap()).unwrap(),
            "DROP DATABASE app"
        );
    }

    #[tokio::test]
    async fn db_user_create_masks_the_plan_and_keeps_password_on_stdin() {
        let base = db_base(&[("user", "app"), ("password", DB_SECRET)]);
        let dry = Action::DbUserCreate
            .execute(&base, &dyn_runner(), true)
            .await
            .unwrap();
        assert!(
            dry.plan[0].contains("IDENTIFIED BY '<redacted>'"),
            "{:?}",
            dry.plan
        );
        assert!(!dry.plan.join(" ").contains(DB_SECRET));
        assert!(!dry.text.contains(DB_SECRET));

        let (mock, runner) = mysql_runner();
        let out = Action::DbUserCreate
            .execute(&base, &runner, false)
            .await
            .unwrap();
        assert!(!out.text.contains(DB_SECRET));
        assert!(!out.fields.values().any(|v| v.contains(DB_SECRET)));
        let spec = &mock.specs()[0];
        assert!(!spec.args.join(" ").contains(DB_SECRET), "口令不能进 argv");
        assert!(!spec.display().contains(DB_SECRET));
        assert_eq!(
            String::from_utf8(spec.stdin.clone().unwrap()).unwrap(),
            format!("CREATE USER 'app'@'localhost' IDENTIFIED BY '{DB_SECRET}'")
        );
    }

    #[tokio::test]
    async fn db_user_password_and_drop_statements_are_exact() {
        let (mock, runner) = mysql_runner();
        let args_map = db_base(&[("user", "app"), ("password", DB_SECRET)]);
        Action::DbUserPassword
            .execute(&args_map, &runner, false)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(mock.specs()[0].stdin.clone().unwrap()).unwrap(),
            format!("ALTER USER 'app'@'localhost' IDENTIFIED BY '{DB_SECRET}'")
        );
        let dry = Action::DbUserPassword
            .execute(&args_map, &dyn_runner(), true)
            .await
            .unwrap();
        assert!(dry.plan[0].contains("<redacted>"));

        Action::DbUserDrop
            .execute(&db_base(&[("user", "app")]), &runner, false)
            .await
            .unwrap();
        assert_eq!(
            String::from_utf8(mock.specs()[1].stdin.clone().unwrap()).unwrap(),
            "DROP USER 'app'@'localhost'"
        );
    }

    #[tokio::test]
    async fn host_choice_maps_to_the_three_grant_hosts() {
        for (host, literal) in [
            ("localhost", "localhost"),
            ("loopback", "127.0.0.1"),
            ("any", "%"),
        ] {
            let out = Action::DbUserCreate
                .execute(
                    &db_base(&[("user", "app"), ("host", host), ("password", DB_SECRET)]),
                    &dyn_runner(),
                    true,
                )
                .await
                .unwrap();
            assert!(
                out.plan[0].contains(&format!("'app'@'{literal}'")),
                "{host} 映射错了：{:?}",
                out.plan
            );
        }
        let err = Action::DbUserCreate
            .execute(
                &db_base(&[
                    ("user", "app"),
                    ("host", "192.0.2.1"),
                    ("password", DB_SECRET),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("host"), "{err}");
    }

    #[tokio::test]
    async fn db_grant_and_revoke_use_type_mapped_privileges() {
        let out = Action::DbGrant
            .execute(
                &db_base(&[("user", "app"), ("privileges", "select, insert")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec!["GRANT SELECT, INSERT ON app.* TO 'app'@'localhost'"]
        );

        let out = Action::DbRevoke
            .execute(
                &db_base(&[("user", "app"), ("privileges", "all")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec!["REVOKE ALL PRIVILEGES ON app.* FROM 'app'@'localhost'"]
        );

        let (mock, _runner) = mysql_runner();
        for privileges in ["super", "select,,super", "all,select"] {
            let err = Action::DbGrant
                .execute(
                    &db_base(&[("user", "app"), ("privileges", privileges)]),
                    &dyn_runner(),
                    true,
                )
                .await
                .unwrap_err();
            assert!(
                err.contains("privileges"),
                "`{privileges}` 应该被拒绝：{err}"
            );
        }
        assert!(mock.specs().is_empty());
    }

    #[tokio::test]
    async fn invalid_database_and_user_names_are_rejected_before_any_command() {
        let (mock, runner) = mysql_runner();
        for (key, value, action) in [
            ("database", "app;drop", Action::DbDrop),
            ("database", "app-db", Action::DbCreate),
        ] {
            let mut params = db_base(&[]);
            params.insert(key.to_string(), value.to_string());
            let err = action.execute(&params, &runner, true).await.unwrap_err();
            assert!(err.contains("参数 `database`"), "{err}");
        }
        let err = Action::DbUserDrop
            .execute(&db_base(&[("user", "app'@'%'; DROP")]), &runner, true)
            .await
            .unwrap_err();
        assert!(err.contains("参数 `user`"), "{err}");
        assert!(mock.specs().is_empty(), "解析期拒绝不该启动客户端");
    }

    #[tokio::test]
    async fn db_dump_places_the_file_under_the_engine_dir_and_guards_it() {
        let root = db_tmp("dump");
        let dump_dir = root.join("backups");
        let params = db_base(&[
            ("dump_file", "app-20261123.sql"),
            ("backup_dir", dump_dir.to_str().unwrap()),
        ]);

        let out = Action::DbDump
            .execute(&params, &dyn_runner(), true)
            .await
            .unwrap();
        let expected = dump_dir.join("mysql").join("app-20261123.sql");
        assert_eq!(
            out.plan,
            vec![format!(
                "mysqldump --single-transaction --routines --triggers -r {} --databases app",
                expected.display()
            )]
        );
        assert!(!expected.exists(), "预演不创建备份目录");
        assert_eq!(
            crate::guard::written_paths("db_dump", &params),
            vec![expected.display().to_string()]
        );
        assert!(
            crate::guard::written_paths("db_restore", &params).is_empty(),
            "恢复只读文件，不登记写入"
        );

        let err = Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "../etc/passwd"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("只能是文件名"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    struct DumpWriter;

    #[async_trait::async_trait]
    impl CommandRunner for DumpWriter {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            assert_eq!(program, "mysqldump");
            let pos = args.iter().position(|a| a == "-r").unwrap();
            let target = &args[pos + 1];
            assert!(
                target.ends_with(".sql"),
                "MySQL 备份写未压缩 SQL，目标应是 .sql：{target}"
            );
            std::fs::write(target, b"-- MySQL dump 10.13\nCREATE TABLE t (id int);\n").unwrap();
            Ok(CmdOutput::ok(""))
        }
    }

    #[tokio::test]
    async fn db_dump_creates_a_0700_directory_and_reports_bytes() {
        let root = db_tmp("dump-real");
        let dump_dir = root.join("backups");
        let runner: Arc<dyn CommandRunner> = Arc::new(DumpWriter);
        let out = Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();

        let dir = dump_dir.join("mysql");
        let path = dir.join("app.sql");
        assert!(path.exists());
        assert_eq!(out.fields["path"], path.display().to_string());
        assert!(out.text.contains("已导出"), "{}", out.text);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "备份目录必须 0700，实际 {mode:o}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// M17-06b：MySQL 的备份是未压缩的 `.sql`，文件名由调用方给的
    /// `<库名>-<时间戳>.sql` 决定，内容直接就是 SQL（没有 gzip 包装）。
    #[tokio::test]
    async fn db_dump_writes_uncompressed_sql_under_the_sql_suffix() {
        let root = db_tmp("dump-uncompressed");
        let dump_dir = root.join("backups");
        let runner: Arc<dyn CommandRunner> = Arc::new(DumpWriter);
        let out = Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app-20261123-120000.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();

        let path = dump_dir.join("mysql").join("app-20261123-120000.sql");
        assert!(path.exists(), "MySQL 备份落在 .sql 文件上");
        assert!(
            !path.to_string_lossy().ends_with(".gz"),
            "v1.0 的 MySQL 备份不做 gzip"
        );
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.starts_with("-- MySQL dump"),
            "备份内容开头就是 SQL：{content}"
        );
        assert_eq!(out.fields["path"], path.display().to_string());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// M17-06e：每库保留 10 份。第 11 份普通备份写进来后，最旧的一份被清掉。
    #[tokio::test]
    async fn db_dump_keeps_the_ten_newest_backups_of_the_same_database() {
        let root = db_tmp("keep-ten");
        let dump_dir = root.join("backups");
        let dir = dump_dir.join("mysql");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 1..=10 {
            std::fs::write(
                dir.join(format!("app-20261101-0000{i:02}.sql")),
                b"-- old\n",
            )
            .unwrap();
        }

        let runner: Arc<dyn CommandRunner> = Arc::new(DumpWriter);
        let out = Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app-20261123-120000.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();

        let names = names_in(&dir);
        assert_eq!(names.len(), 10, "每库保留 10 份：{names:?}");
        assert!(
            !dir.join("app-20261101-000001.sql").exists(),
            "最旧的一份应被删除：{names:?}"
        );
        assert!(dir.join("app-20261101-000002.sql").exists());
        assert!(dir.join("app-20261123-120000.sql").exists());
        assert_eq!(out.fields.get("pruned").map(String::as_str), Some("1"));
        assert!(out.text.contains("已清理 1 份旧备份"), "{}", out.text);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 只清当前库、当前引擎：其它库与 PostgreSQL 目录一个都不动。
    #[tokio::test]
    async fn db_dump_retention_leaves_other_databases_and_engines_alone() {
        let root = db_tmp("keep-scope");
        let dump_dir = root.join("backups");
        let mysql_dir = dump_dir.join("mysql");
        let pg_dir = dump_dir.join("postgres");
        std::fs::create_dir_all(&mysql_dir).unwrap();
        std::fs::create_dir_all(&pg_dir).unwrap();
        for i in 1..=12 {
            std::fs::write(
                mysql_dir.join(format!("other-20261101-0000{i:02}.sql")),
                b"-- other\n",
            )
            .unwrap();
            std::fs::write(
                pg_dir.join(format!("app-20261101-0000{i:02}.dump")),
                b"-- pg\n",
            )
            .unwrap();
        }
        let other_before = names_in(&mysql_dir);
        let pg_before = names_in(&pg_dir);

        let runner: Arc<dyn CommandRunner> = Arc::new(DumpWriter);
        Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app-20261123-120000.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();

        let other_after: Vec<String> = names_in(&mysql_dir)
            .into_iter()
            .filter(|n| n.starts_with("other-"))
            .collect();
        assert_eq!(other_after, other_before, "其它库的备份不动");
        assert_eq!(names_in(&pg_dir), pg_before, "其它引擎的目录不动");
        assert!(mysql_dir.join("app-20261123-120000.sql").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 目录与软链即使名字符合规则也不删；只删普通文件。
    #[tokio::test]
    async fn db_dump_retention_never_deletes_directories_or_symlinks() {
        let root = db_tmp("keep-symlink");
        let dump_dir = root.join("backups");
        let dir = dump_dir.join("mysql");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir(dir.join("app-20261101-000001.sql")).unwrap();
        #[cfg(unix)]
        {
            let target = root.join("target.sql");
            std::fs::write(&target, b"target\n").unwrap();
            std::os::unix::fs::symlink(&target, dir.join("app-20261101-000002.sql")).unwrap();
        }
        for i in 3..=12 {
            std::fs::write(
                dir.join(format!("app-20261101-0000{i:02}.sql")),
                b"-- old\n",
            )
            .unwrap();
        }

        let runner: Arc<dyn CommandRunner> = Arc::new(DumpWriter);
        Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app-20261123-120000.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();

        assert!(
            dir.join("app-20261101-000001.sql").is_dir(),
            "目录即使名字符合规则也不删"
        );
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(dir.join("app-20261101-000002.sql"))
                .unwrap()
                .file_type()
                .is_symlink(),
            "软链不删"
        );
        assert!(
            !dir.join("app-20261101-000003.sql").exists(),
            "最旧的普通文件被删"
        );
        assert!(dir.join("app-20261101-000004.sql").exists());
        let regular = std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_type().unwrap().is_file())
            .count();
        assert_eq!(regular, 10, "普通文件保留 10 份");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 后缀与前缀按同库规则严格匹配：只认 `.sql`；`.sql.gz` / `.txt` / `.sql.bak` /
    /// `.dump.gz`、MySQL 目录里的 `.dump` 与别的库（`application-`）都不动。
    #[tokio::test]
    async fn db_dump_retention_only_matches_same_database_and_legal_suffixes() {
        let root = db_tmp("keep-suffix");
        let dump_dir = root.join("backups");
        let dir = dump_dir.join("mysql");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 1..=11 {
            std::fs::write(
                dir.join(format!("app-20261101-0000{i:02}.sql")),
                b"-- old\n",
            )
            .unwrap();
        }
        let untouchable = [
            "app-20261101-000001.sql.gz",
            "app-notes.txt",
            "app-20261101-000001.sql.bak",
            "app-20261101-000001.dump",
            "app-20261101-000001.dump.gz",
            "application-20261101-000001.sql",
        ];
        for name in untouchable {
            std::fs::write(dir.join(name), b"keep me\n").unwrap();
        }

        let runner: Arc<dyn CommandRunner> = Arc::new(DumpWriter);
        Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app-20261123-120000.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();

        assert!(
            !dir.join("app-20261101-000001.sql").exists(),
            "最旧的一份应被删除"
        );
        assert!(!dir.join("app-20261101-000002.sql").exists());
        assert!(dir.join("app-20261101-000003.sql").exists());
        for name in untouchable {
            assert!(dir.join(name).exists(), "{name} 不是合法备份名，不能删");
        }
        let candidates = names_in(&dir)
            .into_iter()
            .filter(|n| n.starts_with("app-") && n.ends_with(".sql"))
            .count();
        assert_eq!(candidates, 10, "合法候选（仅 .sql）保留 10 份");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 导出失败不清理：一份旧备份都不能少。
    #[tokio::test]
    async fn db_dump_failure_does_not_prune() {
        let root = db_tmp("keep-fail");
        let dump_dir = root.join("backups");
        let dir = dump_dir.join("mysql");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 1..=12 {
            std::fs::write(
                dir.join(format!("app-20261101-0000{i:02}.sql")),
                b"-- old\n",
            )
            .unwrap();
        }
        let before = names_in(&dir);

        // 没有给 `mysqldump` 打桩：导出命令直接失败。
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let err = Action::DbDump
            .execute(
                &db_base(&[
                    ("dump_file", "app-20261123-120000.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("导出 app 失败"), "{err}");
        assert_eq!(names_in(&dir), before, "失败的导出不触发保留清理");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn db_restore_feeds_the_backup_through_stdin() {
        let root = db_tmp("restore");
        let backup_dir = root.join("backups");
        let dir = backup_dir.join("mysql");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app.sql");
        std::fs::write(&file, b"CREATE TABLE t (id int);\n").unwrap();

        let (mock, runner) = mysql_runner();
        let out = Action::DbRestore
            .execute(
                &db_base(&[
                    ("dump_file", "app.sql"),
                    ("backup_dir", backup_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();
        assert!(out.text.contains("已从"), "{}", out.text);
        let spec = &mock.specs()[0];
        assert_eq!(
            String::from_utf8(spec.stdin.clone().unwrap()).unwrap(),
            "CREATE TABLE t (id int);\n"
        );
        assert_eq!(spec.args.last().map(String::as_str), Some("app"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn db_restore_refuses_files_over_64_mb() {
        let root = db_tmp("restore-big");
        let backup_dir = root.join("backups");
        let dir = backup_dir.join("mysql");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("big.sql");
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(zaobot_dbadmin::MAX_RESTORE_BYTES + 1).unwrap();
        drop(f);

        let (mock, runner) = mysql_runner();
        let err = Action::DbRestore
            .execute(
                &db_base(&[
                    ("dump_file", "big.sql"),
                    ("backup_dir", backup_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("备份过大，请在命令行恢复"), "{err}");
        assert!(mock.specs().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    // ---------------- M17-03：PostgreSQL 写动作 ----------------

    fn pg_base(a: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m = db_base(a);
        m.insert("engine".to_string(), "postgres".to_string());
        m
    }

    fn pg_runner() -> (Arc<MockRunner>, Arc<dyn CommandRunner>) {
        let mock = Arc::new(MockRunner::new().stub_ok("psql", ""));
        let runner = dynr(mock.clone());
        (mock, runner)
    }

    #[tokio::test]
    async fn postgres_engine_dispatches_to_psql_instead_of_m17_03() {
        let (mock, runner) = pg_runner();
        let out = Action::DbCreate
            .execute(&pg_base(&[]), &runner, false)
            .await
            .unwrap();
        assert_eq!(out.text, "已创建数据库 app");
        let spec = &mock.specs()[0];
        assert_eq!(spec.program, "psql");
        assert_eq!(stdin_text(spec), "CREATE DATABASE app");
        assert_eq!(spec.run_as.as_deref(), Some("postgres"));

        let dry = Action::DbCreate
            .execute(&pg_base(&[]), &dyn_runner(), true)
            .await
            .unwrap();
        assert_eq!(dry.plan[0], "CREATE DATABASE app");
        assert!(
            dry.plan.iter().any(|l| l.contains("charset 参数已忽略")),
            "{:?}",
            dry.plan
        );
    }

    #[tokio::test]
    async fn postgres_plans_note_ignored_charset_and_host() {
        let out = Action::DbCreate
            .execute(
                &pg_base(&[("charset", "utf8mb4_unicode_ci")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.plan[0], "CREATE DATABASE app");
        assert!(!out.plan[0].contains("CHARACTER SET"), "{:?}", out.plan);

        let out = Action::DbUserCreate
            .execute(
                &pg_base(&[("user", "app"), ("host", "any"), ("password", DB_SECRET)]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.plan[0], "CREATE ROLE app LOGIN PASSWORD '<redacted>'");
        assert!(!out.plan[0].contains('@'), "PostgreSQL 没有 user@host");
        assert!(
            out.plan.iter().any(|l| l.contains("host 参数已忽略")),
            "{:?}",
            out.plan
        );
        assert!(!out.plan.join(" ").contains(DB_SECRET));
        assert_eq!(out.text, "将创建用户 app");
    }

    #[tokio::test]
    async fn postgres_grant_and_revoke_use_on_database() {
        let out = Action::DbGrant
            .execute(
                &pg_base(&[("user", "app"), ("privileges", "all")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(out.plan[0], "GRANT ALL PRIVILEGES ON DATABASE app TO app");
        assert!(out.plan.iter().any(|l| l.contains("host 参数已忽略")));

        let out = Action::DbRevoke
            .execute(
                &pg_base(&[("user", "app"), ("privileges", "select,insert")]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.plan[0],
            "REVOKE SELECT, INSERT ON DATABASE app FROM app"
        );

        let (mock, runner) = pg_runner();
        Action::DbGrant
            .execute(
                &pg_base(&[("user", "app"), ("privileges", "select")]),
                &runner,
                false,
            )
            .await
            .unwrap();
        assert_eq!(
            stdin_text(&mock.specs()[0]),
            "GRANT SELECT ON DATABASE app TO app"
        );
    }

    #[tokio::test]
    async fn postgres_identifier_case_is_rejected_at_parse_time() {
        let (mock, runner) = pg_runner();
        for (action, key, value) in [
            (Action::DbCreate, "database", "AppDB"),
            (Action::DbDrop, "database", "app-db"),
            (Action::DbUserDrop, "user", "app$"),
        ] {
            let mut params = pg_base(&[]);
            params.insert(key.to_string(), value.to_string());
            let err = action.execute(&params, &runner, true).await.unwrap_err();
            assert!(
                err.contains("只能用小写字母、数字与下划线"),
                "`{value}` 应该按 PG 规则拒绝：{err}"
            );
        }
        assert!(mock.specs().is_empty(), "解析期拒绝不该启动客户端");

        // MySQL 分支维持现状：仍接受大写。
        let out = Action::DbCreate
            .execute(&db_base(&[("database", "AppDB")]), &dyn_runner(), true)
            .await
            .unwrap();
        assert_eq!(out.plan[0], "CREATE DATABASE AppDB CHARACTER SET utf8mb4");
    }

    #[tokio::test]
    async fn unknown_engine_is_still_rejected() {
        let err = Action::DbCreate
            .execute(&db_base(&[("engine", "oracle")]), &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(err.contains("只能是 mysql 或 postgres"), "{err}");
    }

    #[tokio::test]
    async fn postgres_dump_and_restore_plans_use_pg_tools_and_clean() {
        let root = db_tmp("pg-plan");
        let dump_dir = root.join("backups");
        let params = pg_base(&[
            ("dump_file", "app-20261123.dump"),
            ("backup_dir", dump_dir.to_str().unwrap()),
        ]);

        let out = Action::DbDump
            .execute(&params, &dyn_runner(), true)
            .await
            .unwrap();
        let path = dump_dir.join("postgres").join("app-20261123.dump");
        assert_eq!(
            out.plan,
            vec![format!("pg_dump -Fc -d app -f {}", path.display())]
        );
        assert_eq!(
            crate::guard::written_paths("db_dump", &params),
            vec![path.display().to_string()],
            "PG 备份同样登记到 <backup_dir>/postgres"
        );

        let out = Action::DbRestore
            .execute(&params, &dyn_runner(), true)
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec![format!("pg_restore -d app {}", path.display())]
        );

        let out = Action::DbRestore
            .execute(
                &pg_base(&[
                    ("dump_file", "app-20261123.dump"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                    ("clean", "true"),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec![format!(
                "pg_restore --clean --if-exists -d app {}",
                path.display()
            )]
        );

        // MySQL 没有 --clean 的等价物：明确拒绝，不静默忽略。
        let err = Action::DbRestore
            .execute(
                &db_base(&[
                    ("dump_file", "app.sql"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                    ("clean", "true"),
                ]),
                &dyn_runner(),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("clean"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 会写文件的 `pg_dump` 替身；`Client::dump` 成功路径要能读到产物大小。
    struct PgDumpWriter;

    #[async_trait::async_trait]
    impl CommandRunner for PgDumpWriter {
        async fn run(
            &self,
            _program: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            unreachable!("测试只走 exec")
        }

        async fn exec(&self, spec: CmdSpec) -> zaobot_tools::error::ToolResult<CmdOutput> {
            assert_eq!(spec.program, "pg_dump");
            let pos = spec.args.iter().position(|a| a == "-f").unwrap();
            std::fs::write(&spec.args[pos + 1], b"PGDMP archive").unwrap();
            Ok(CmdOutput::ok(""))
        }
    }

    #[tokio::test]
    async fn postgres_dump_writes_into_the_postgres_engine_dir() {
        let root = db_tmp("pg-dump-real");
        let dump_dir = root.join("backups");
        let runner: Arc<dyn CommandRunner> = Arc::new(PgDumpWriter);
        let out = Action::DbDump
            .execute(
                &pg_base(&[
                    ("dump_file", "app.dump"),
                    ("backup_dir", dump_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();
        let path = dump_dir.join("postgres").join("app.dump");
        assert_eq!(out.fields["path"], path.display().to_string());
        assert!(out.text.contains("已导出"), "{}", out.text);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn postgres_restore_runs_pg_restore_without_reading_the_file() {
        let root = db_tmp("pg-restore");
        let backup_dir = root.join("backups");
        let dir = backup_dir.join("postgres");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("app.dump");
        // 稀疏文件，超过 MySQL 的 64 MB 上限：PG 用文件路径，不该拒绝。
        let f = std::fs::File::create(&file).unwrap();
        f.set_len(zaobot_dbadmin::MAX_RESTORE_BYTES + 1).unwrap();
        drop(f);

        let mock = Arc::new(MockRunner::new().stub_ok("pg_restore", ""));
        let runner = dynr(mock.clone());
        let out = Action::DbRestore
            .execute(
                &pg_base(&[
                    ("dump_file", "app.dump"),
                    ("backup_dir", backup_dir.to_str().unwrap()),
                ]),
                &runner,
                false,
            )
            .await
            .unwrap();
        assert!(out.text.contains("已从"), "{}", out.text);

        let spec = &mock.specs()[0];
        assert_eq!(spec.program, "pg_restore");
        assert!(spec.stdin.is_none(), "pg_restore 直接读文件，不经过 stdin");
        let src = file.canonicalize().unwrap().to_string_lossy().to_string();
        assert!(
            spec.args.iter().any(|a| a == &src),
            "备份文件路径要在 argv 里：{:?}",
            spec.args
        );
        assert_eq!(spec.run_as.as_deref(), Some("postgres"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn postgres_action_error_keeps_psql_first_line_and_hides_password() {
        let mock = Arc::new(MockRunner::new().stub(
            "psql",
            CmdOutput::fail(3, "ERROR:  role \"app\" already exists\nsecond line"),
        ));
        let runner = dynr(mock.clone());
        let err = Action::DbUserCreate
            .execute(
                &pg_base(&[("user", "app"), ("password", DB_SECRET)]),
                &runner,
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("ERROR:  role \"app\" already exists"), "{err}");
        assert!(!err.contains("second line"), "只回填 stderr 首行：{err}");
        assert!(!err.contains(DB_SECRET), "错误里不能带口令：{err}");
    }

    // ---------------- M22-04：进程受控动作 ----------------

    const PROC_BTIME: u64 = 1_700_000_000;

    fn fake_proc_root(tag: &str) -> ProcRoot {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zaobot-actions-proc-{tag}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stat"), format!("cpu 1 2 3\nbtime {PROC_BTIME}\n")).unwrap();
        // zaobot 自身 = 9000（测试可控），父进程 = 1。
        let self_dir = dir.join("self");
        std::fs::create_dir_all(&self_dir).unwrap();
        std::fs::write(
            self_dir.join("stat"),
            "9000 (zaobot) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 100 0 0\n",
        )
        .unwrap();
        ProcRoot::new(dir)
    }

    #[allow(clippy::too_many_arguments)]
    fn write_proc_stat(
        root: &ProcRoot,
        pid: i32,
        comm: &[u8],
        state: char,
        ppid: i32,
        flags: u64,
        nice: i32,
        ticks: u64,
    ) {
        let dir = root.path().join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let mut fields = vec![state.to_string(), ppid.to_string()];
        fields.extend((0..4).map(|_| "0".into()));
        fields.push(flags.to_string());
        fields.extend((0..9).map(|_| "0".into()));
        fields.push(nice.to_string());
        fields.extend((0..2).map(|_| "0".into()));
        fields.push(ticks.to_string());
        fields.extend((0..20).map(|_| "0".into()));
        let mut bytes = format!("{pid} (").into_bytes();
        bytes.extend_from_slice(comm);
        bytes.push(b')');
        bytes.push(b' ');
        bytes.extend_from_slice(fields.join(" ").as_bytes());
        bytes.push(b'\n');
        std::fs::write(dir.join("stat"), bytes).unwrap();
    }

    fn write_proc_cmdline(root: &ProcRoot, pid: i32, content: &[u8]) {
        let dir = root.path().join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cmdline"), content).unwrap();
    }

    fn proc_start_time(ticks: u64) -> u64 {
        PROC_BTIME + ticks / crate::process_policy::clock_ticks()
    }

    fn process_args(
        pid: i64,
        name: &str,
        ticks: u64,
        start_time: u64,
        op: &str,
    ) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("pid".to_string(), pid.to_string()),
            ("name".to_string(), name.to_string()),
            ("start_ticks".to_string(), ticks.to_string()),
            ("start_time".to_string(), start_time.to_string()),
            ("confirm".to_string(), format!("{pid}:{name}")),
            ("op".to_string(), op.to_string()),
        ])
    }

    fn remove_arg(mut args: BTreeMap<String, String>, key: &str) -> BTreeMap<String, String> {
        args.remove(key);
        args
    }

    fn with_arg(
        mut args: BTreeMap<String, String>,
        key: &str,
        value: impl Into<String>,
    ) -> BTreeMap<String, String> {
        args.insert(key.to_string(), value.into());
        args
    }

    #[tokio::test]
    async fn process_control_rejects_bad_arguments_before_reading_proc() {
        // fake 根不存在：静态参数错误必须在任何 /proc 读取之前出现。
        let root = ProcRoot::new("/definitely-no-such-proc-root");
        let ok = process_args(1234, "worker", 500, proc_start_time(500), "terminate");

        let cases: Vec<(BTreeMap<String, String>, &str)> = vec![
            (with_arg(ok.clone(), "pid", "1"), "必须在 2-"),
            (with_arg(ok.clone(), "pid", "0"), "必须在 2-"),
            (with_arg(ok.clone(), "pid", "-2"), "必须在 2-"),
            (with_arg(ok.clone(), "pid", "1 2"), "需要整数"),
            (with_arg(ok.clone(), "pid", "abc"), "需要整数"),
            (with_arg(ok.clone(), "name", " worker"), "首尾空白"),
            (with_arg(ok.clone(), "name", "worker "), "首尾空白"),
            (with_arg(ok.clone(), "name", "wo\nrker"), "控制字符"),
            (
                with_arg(ok.clone(), "name", "a".repeat(COMM_MAX + 1)),
                "过长",
            ),
            (with_arg(ok.clone(), "start_ticks", "0"), "正整数"),
            (with_arg(ok.clone(), "start_ticks", "abc"), "正整数"),
            (with_arg(ok.clone(), "start_time", "0"), "正整数"),
            (with_arg(ok.clone(), "start_time", "-1"), "正整数"),
            (with_arg(ok.clone(), "confirm", "1234:other"), "确认串"),
            (remove_arg(ok.clone(), "confirm"), "缺少参数"),
        ];
        for (args, needle) in cases {
            let err = process_control(&Args::new(&args), PolicyProcessOp::Terminate, &root, true)
                .await
                .unwrap_err();
            assert!(err.contains(needle), "期望包含 `{needle}`，实际：{err}");
            assert!(
                !err.contains("进程已退出"),
                "静态错误必须先于 /proc 读取：{err}"
            );
        }

        // renice 的 nice 边界。
        let renice = process_args(1234, "worker", 500, proc_start_time(500), "renice");
        for (args, needle) in [
            (remove_arg(renice.clone(), "nice"), "缺少参数"),
            (with_arg(renice.clone(), "nice", "0"), "+1..+19"),
            (with_arg(renice.clone(), "nice", "-1"), "+1..+19"),
            (with_arg(renice.clone(), "nice", "20"), "+1..+19"),
            (with_arg(renice.clone(), "nice", "x"), "1-19"),
        ] {
            let err = process_control(&Args::new(&args), PolicyProcessOp::Renice, &root, true)
                .await
                .unwrap_err();
            assert!(err.contains(needle), "期望包含 `{needle}`，实际：{err}");
        }
        // terminate/kill 不接受 nice。
        for op in [PolicyProcessOp::Terminate, PolicyProcessOp::Kill] {
            let args = with_arg(ok.clone(), "nice", "5");
            let err = process_control(&Args::new(&args), op, &root, true)
                .await
                .unwrap_err();
            assert!(err.contains("只有 renice"), "{err}");
        }

        // 未知 op 在 Action 分发层就拒绝，不会读 /proc。
        let mut bad_op = ok.clone();
        bad_op.insert("op".into(), "signal".into());
        let err = Action::ProcessControl
            .execute(&bad_op, &dyn_runner(), true)
            .await
            .unwrap_err();
        assert!(err.contains("terminate/kill/renice"), "{err}");
        assert!(!err.contains("进程已退出"), "{err}");
    }

    #[tokio::test]
    async fn process_control_protection_rejects_dry_and_real_before_any_signal() {
        let root = fake_proc_root("protect");
        // zaobot 祖先链：9000 → 8000 → 7000 → 1。
        write_proc_stat(&root, 9000, b"zaobot", 'S', 8000, 0, 0, 100);
        std::fs::write(
            root.path().join("self").join("stat"),
            "9000 (zaobot) S 8000 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 100 0 0\n",
        )
        .unwrap();
        write_proc_stat(&root, 8000, b"bash", 'S', 7000, 0, 0, 110);
        write_proc_stat(&root, 7000, b"sshd", 'S', 1, 0, 0, 120);

        let ctx = ProtectionContext::detect(&root).unwrap();
        assert!(
            ctx.ancestors.contains(&8000) && ctx.ancestors.contains(&7000),
            "祖先链解析失败：{ctx:?}"
        );

        // PID 1 在静态 PID 范围（2..=i32::MAX）就被拒绝；classify 里的 PID1
        // 判定仍是纵深防御（见 process_policy 测试）。
        let pid1 = process_args(1, "systemd", 200, proc_start_time(200), "terminate");
        let err = process_control(&Args::new(&pid1), PolicyProcessOp::Terminate, &root, true)
            .await
            .unwrap_err();
        assert!(err.contains("必须在 2-"), "{err}");

        let cases: &[(i32, &[u8], char, u64, bool)] = &[
            (9000, b"zaobot", 'S', 0, false),
            (8000, b"bash", 'S', 0, false),
            (7000, b"sshd", 'S', 0, false),
            (101, b"nginx", 'S', 0, false),
            (102, b"mysqld", 'S', 0, false),
            (103, b"dockerd", 'S', 0, false),
            (104, b"systemd-journal", 'S', 0, false),
            (
                105,
                b"kworker/0:0",
                'S',
                crate::process_policy::PF_KTHREAD,
                false,
            ),
            (106, b"worker", 'S', 0, true), // 空 cmdline → 内核线程保护
        ];
        for (pid, comm, state, flags, leave_empty) in cases {
            // 重写 9000 时必须保留它在祖先链上的父进程 8000。
            let parent = if *pid == 9000 { 8000 } else { 1 };
            write_proc_stat(&root, *pid, comm, *state, parent, *flags, 0, 200);
            if !leave_empty {
                write_proc_cmdline(&root, *pid, b"x\0");
            }
            let name = String::from_utf8(comm.to_vec()).unwrap();
            let args = process_args(
                i64::from(*pid),
                &name,
                200,
                proc_start_time(200),
                "terminate",
            );
            for dry in [true, false] {
                let err =
                    process_control(&Args::new(&args), PolicyProcessOp::Terminate, &root, dry)
                        .await
                        .unwrap_err();
                assert!(
                    err.contains("受保护") || err.contains("PID 1") || err.contains("内核线程"),
                    "PID {pid} dry={dry}：{err}"
                );
                assert!(!err.contains("已向 PID"), "保护拒绝不能发送信号：{err}");
            }
        }
        let _ = std::fs::remove_dir_all(root.path());
    }

    #[tokio::test]
    async fn process_control_fails_closed_when_zaobot_context_is_unreadable() {
        let root = fake_proc_root("no-self");
        write_proc_cmdline(&root, 1234, b"worker\0");
        write_proc_stat(&root, 1234, b"worker", 'S', 1, 0, 0, 500);
        std::fs::remove_file(root.path().join("self").join("stat")).unwrap();

        let args = process_args(1234, "worker", 500, proc_start_time(500), "terminate");
        for dry in [true, false] {
            let err = process_control(&Args::new(&args), PolicyProcessOp::Terminate, &root, dry)
                .await
                .unwrap_err();
            assert!(err.contains("self/stat"), "dry={dry}：{err}");
            assert!(err.contains("拒绝"), "dry={dry}：{err}");
            assert!(!err.contains("已向 PID"), "失败关闭不能发送信号：{err}");
        }
        let _ = std::fs::remove_dir_all(root.path());
    }

    #[tokio::test]
    async fn process_control_identity_errors_are_rejected_in_dry_run() {
        let root = fake_proc_root("identity");
        write_proc_cmdline(&root, 1234, b"worker\0");
        write_proc_stat(&root, 1234, b"worker", 'S', 1, 0, 0, 500);

        let ok = process_args(1234, "worker", 500, proc_start_time(500), "terminate");

        // 名称变化：confirm 跟着参数名走，先通过静态校验。
        let renamed = with_arg(ok.clone(), "name", "other");
        let renamed = with_arg(renamed, "confirm", "1234:other");
        let err = process_control(
            &Args::new(&renamed),
            PolicyProcessOp::Terminate,
            &root,
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("进程名已变化"), "{err}");

        // start_ticks / start_time 任一变化。
        let wrong_ticks = with_arg(ok.clone(), "start_ticks", "501");
        let err = process_control(
            &Args::new(&wrong_ticks),
            PolicyProcessOp::Terminate,
            &root,
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("启动时间已变化"), "{err}");

        let wrong_time = with_arg(
            ok.clone(),
            "start_time",
            (proc_start_time(500) + 1).to_string(),
        );
        let err = process_control(
            &Args::new(&wrong_time),
            PolicyProcessOp::Terminate,
            &root,
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("启动时间已变化"), "{err}");

        // 进程消失。
        let gone = process_args(1235, "worker", 500, proc_start_time(500), "terminate");
        let err = process_control(&Args::new(&gone), PolicyProcessOp::Terminate, &root, true)
            .await
            .unwrap_err();
        assert!(err.contains("已退出"), "{err}");

        // 僵尸。
        write_proc_stat(&root, 1234, b"worker", 'Z', 1, 0, 0, 500);
        let err = process_control(&Args::new(&ok), PolicyProcessOp::Terminate, &root, true)
            .await
            .unwrap_err();
        assert!(err.contains("僵尸"), "{err}");

        // 非 UTF-8 comm。
        write_proc_stat(&root, 1234, &[0xff, 0xfe], 'S', 1, 0, 0, 500);
        let err = process_control(&Args::new(&ok), PolicyProcessOp::Terminate, &root, true)
            .await
            .unwrap_err();
        assert!(err.contains("不是有效 UTF-8"), "{err}");

        // PID 复用：同名但 ticks 不同。
        write_proc_stat(&root, 1234, b"worker", 'S', 1, 0, 0, 777);
        let err = process_control(&Args::new(&ok), PolicyProcessOp::Terminate, &root, true)
            .await
            .unwrap_err();
        assert!(err.contains("启动时间已变化"), "{err}");
        let _ = std::fs::remove_dir_all(root.path());
    }

    #[tokio::test]
    async fn process_control_dry_shows_exact_plans_and_zero_mutation() {
        let root = fake_proc_root("dry");
        write_proc_cmdline(&root, 1234, b"worker\0");

        // terminate
        write_proc_stat(&root, 1234, b"worker", 'S', 1, 0, 2, 500);
        let args = process_args(1234, "worker", 500, proc_start_time(500), "terminate");
        let out = process_control(&Args::new(&args), PolicyProcessOp::Terminate, &root, true)
            .await
            .unwrap();
        assert_eq!(out.plan, vec!["SIGTERM → PID 1234（worker）"]);
        assert_eq!(out.fields["pid"], "1234");
        assert_eq!(out.fields["name"], "worker");
        assert_eq!(out.fields["op"], "terminate");
        assert_eq!(out.fields["start_ticks"], "500");
        assert_eq!(out.fields["start_time"], proc_start_time(500).to_string());
        assert!(out.text.contains("SIGTERM") && out.text.contains("不会自动升级"));

        // kill
        let args = process_args(1234, "worker", 500, proc_start_time(500), "kill");
        let out = process_control(&Args::new(&args), PolicyProcessOp::Kill, &root, true)
            .await
            .unwrap();
        assert_eq!(out.plan, vec!["SIGKILL → PID 1234（worker）"]);
        assert!(out.text.contains("SIGKILL"));

        // renice：nice 2 + 5 = 7
        let mut args = process_args(1234, "worker", 500, proc_start_time(500), "renice");
        args.insert("nice".into(), "5".into());
        let out = process_control(&Args::new(&args), PolicyProcessOp::Renice, &root, true)
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            vec!["setpriority(PRIO_PROCESS, 1234, 7)（worker；nice 2 → 7）"]
        );
        assert_eq!(out.fields["nice_from"], "2");
        assert_eq!(out.fields["nice"], "7");

        // 已经是 19：预演也失败（静态 + /proc 校验）。
        write_proc_stat(&root, 1234, b"worker", 'S', 1, 0, 19, 500);
        let err = process_control(&Args::new(&args), PolicyProcessOp::Renice, &root, true)
            .await
            .unwrap_err();
        assert!(err.contains("已经是 19"), "{err}");

        // 预演没有改动 fake 状态（nice 仍是 19）。
        let stat = read_stat(&root, 1234).unwrap();
        assert_eq!(stat.nice, 19);
        let _ = std::fs::remove_dir_all(root.path());
    }

    #[test]
    fn signal_outcome_text_covers_gone_zombie_and_running() {
        let gone = signal_outcome_text(PostCheck::Gone, 7, "worker", "SIGTERM").unwrap();
        assert!(gone.contains("已退出"), "{gone}");
        let zombie = signal_outcome_text(PostCheck::Zombie, 7, "worker", "SIGKILL").unwrap();
        assert!(zombie.contains("僵尸"), "{zombie}");
        let running = signal_outcome_text(PostCheck::Running, 7, "worker", "SIGTERM").unwrap_err();
        assert!(
            running.contains("5 秒内") && running.contains("不会自动升级"),
            "{running}"
        );
        let unknown = signal_outcome_text(
            PostCheck::Unknown("权限不足".into()),
            7,
            "worker",
            "SIGKILL",
        )
        .unwrap_err();
        assert!(
            unknown.contains("无法读取") && unknown.contains("权限不足"),
            "{unknown}"
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[tokio::test]
    async fn process_control_real_fails_closed_on_non_linux() {
        let root = fake_proc_root("nonlinux");
        write_proc_cmdline(&root, 1234, b"worker\0");
        write_proc_stat(&root, 1234, b"worker", 'S', 1, 0, 0, 500);
        let args = process_args(1234, "worker", 500, proc_start_time(500), "terminate");
        let err = process_control(&Args::new(&args), PolicyProcessOp::Terminate, &root, false)
            .await
            .unwrap_err();
        assert!(err.contains("只在 Linux"), "{err}");
        assert!(
            err.contains("裸 kill"),
            "失败关闭必须说明不退回裸 kill：{err}"
        );
        let _ = std::fs::remove_dir_all(root.path());
    }

    /// Linux 集成：只对测试自己 spawn 的 `sleep` 子进程发信号，绝不碰宿主
    /// 关键进程。验证 pidfd 路径、SIGTERM/SIGKILL 与 setpriority。
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_pidfd_and_renice_work_on_a_real_child() {
        use std::process::{Command, Stdio};

        let production = ProcRoot::production();
        let spawn = || {
            Command::new("sleep")
                .arg("30")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("必须能启动 sleep 子进程")
        };
        let key_of = |pid: i32| {
            let stat = read_stat(&production, pid).expect("子进程应立刻出现在 /proc");
            stat.key().expect("sleep 的 comm 必须是有效 UTF-8")
        };
        let args_for = |key: &crate::process_policy::IdentityKey, op: &str| {
            let mut args = process_args(
                i64::from(key.pid),
                &key.comm,
                key.start_ticks,
                key.start_time,
                op,
            );
            if op == "renice" {
                args.insert("nice".into(), "5".into());
            }
            args
        };

        // 预演零信号、零 setpriority：真实子进程仍存活，nice 不变。
        let mut dry_child = spawn();
        let dry_key = key_of(dry_child.id() as i32);
        let dry_nice = read_stat(&production, dry_key.pid).unwrap().nice;
        let dry_out = process_control(
            &Args::new(&args_for(&dry_key, "terminate")),
            PolicyProcessOp::Terminate,
            &production,
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            dry_out.plan,
            vec![format!("SIGTERM → PID {}（{}）", dry_key.pid, dry_key.comm)]
        );
        assert!(
            dry_child.try_wait().unwrap().is_none(),
            "预演不能结束真实进程"
        );
        let _ = process_control(
            &Args::new(&args_for(&dry_key, "renice")),
            PolicyProcessOp::Renice,
            &production,
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            read_stat(&production, dry_key.pid).unwrap().nice,
            dry_nice,
            "预演不能修改 nice"
        );
        let _ = dry_child.kill();
        let _ = dry_child.wait();

        // SIGTERM
        let mut term = spawn();
        let term_key = key_of(term.id() as i32);
        let out = process_control(
            &Args::new(&args_for(&term_key, "terminate")),
            PolicyProcessOp::Terminate,
            &production,
            false,
        )
        .await
        .unwrap();
        assert!(
            out.text.contains("已退出") || out.text.contains("僵尸"),
            "{}",
            out.text
        );
        let status = term.wait().expect("wait");
        assert!(!status.success(), "SIGTERM 应让 sleep 退出");

        // SIGKILL
        let mut kill = spawn();
        let kill_key = key_of(kill.id() as i32);
        let out = process_control(
            &Args::new(&args_for(&kill_key, "kill")),
            PolicyProcessOp::Kill,
            &production,
            false,
        )
        .await
        .unwrap();
        assert!(out.text.contains("SIGKILL"), "{}", out.text);
        let status = kill.wait().expect("wait");
        assert!(!status.success());

        // renice：当前 nice + 5（封顶 19）
        let mut nice_child = spawn();
        let pid = nice_child.id() as i32;
        let nice_key = key_of(pid);
        let before = read_stat(&production, pid).unwrap().nice;
        if before < 19 {
            let expected = (before + 5).min(19);
            let out = process_control(
                &Args::new(&args_for(&nice_key, "renice")),
                PolicyProcessOp::Renice,
                &production,
                false,
            )
            .await
            .unwrap();
            assert_eq!(out.fields["nice"], expected.to_string(), "{}", out.text);
            assert_eq!(
                read_stat(&production, pid).unwrap().nice,
                expected,
                "setpriority 后 /proc 里的 nice 必须等于目标"
            );
        }
        let _ = nice_child.kill();
        let _ = nice_child.wait();
    }

    #[test]
    fn spec_from_flat_parses_redirect_status_and_spa() {
        let m = args(&[
            ("domain", "old.example.com"),
            ("kind", "static"),
            ("redirect_target", "https://new.example.com/"),
            ("redirect_status", "302"),
            ("spa", "true"),
        ]);
        let spec = spec_from_flat(&Args::new(&m)).unwrap();
        let redirect = spec.redirect.expect("redirect 应写入规格");
        assert_eq!(redirect.target, "https://new.example.com/");
        assert_eq!(redirect.status, 302);
        assert!(spec.spa);

        let m = args(&[
            ("domain", "old.example.com"),
            ("kind", "static"),
            ("redirect_status", "301"),
        ]);
        let spec = spec_from_flat(&Args::new(&m)).unwrap();
        assert!(spec.redirect.is_none(), "模板默认 301 但没有目标时不应报错");
        assert!(!spec.spa);

        let m = args(&[
            ("domain", "old.example.com"),
            ("kind", "static"),
            ("redirect_target", "https://new.example.com/"),
            ("redirect_status", "307"),
        ]);
        assert!(spec_from_flat(&Args::new(&m)).is_err());
    }

    #[test]
    fn spec_from_flat_parses_php_rewrite_preset() {
        let m = args(&[
            ("domain", "wp.example.com"),
            ("kind", "php"),
            ("root", "/var/www/wp"),
            ("php_version", "8.3"),
            ("rewrite", "wordpress"),
        ]);
        let spec = spec_from_flat(&Args::new(&m)).unwrap();
        assert_eq!(spec.rewrite.as_deref(), Some("wordpress"));

        let m = args(&[
            ("domain", "wp.example.com"),
            ("kind", "php"),
            ("root", "/var/www/wp"),
            ("php_version", "8.3"),
            ("rewrite", ""),
        ]);
        assert!(spec_from_flat(&Args::new(&m)).unwrap().rewrite.is_none());
    }

    // ---------------- 磁盘管理：挂载 / 卸载 / 更改挂载点 ----------------

    fn disk_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("zaobot-disk-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etc")).unwrap();
        std::fs::create_dir_all(root.join("proc/self")).unwrap();
        std::fs::write(root.join("proc/self/mounts"), "").unwrap();
        root
    }

    fn disk_args(root: &std::path::Path, pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut map = args(pairs);
        map.insert(
            "system_root".to_string(),
            root.to_string_lossy().into_owned(),
        );
        map
    }

    fn write_mounts(root: &std::path::Path, lines: &str) {
        std::fs::write(root.join("proc/self/mounts"), lines).unwrap();
    }

    #[tokio::test]
    async fn disk_mount_uses_fixed_argv_and_writes_verified_managed_fstab_block() {
        let root = disk_root("mount-ok");
        let old_fstab = "# existing\nUUID=old / ext4 defaults 0 1\n";
        std::fs::write(root.join("etc/fstab"), old_fstab).unwrap();
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("mount", "")
                .stub_ok(
                    "blkid",
                    "1234-5678
",
                )
                .stub_ok("findmnt", ""),
        );
        let out = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("target", "/mnt/data"),
                        ("fstype", "ext4"),
                        ("options", "defaults,nofail"),
                        ("persist", "true"),
                    ],
                ),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap();

        assert!(root.join("mnt/data").is_dir());
        assert_eq!(mock.calls()[0], "blkid -s UUID -o value /dev/sdb1");
        assert_eq!(
            mock.calls()[1],
            "mount -t ext4 -o defaults,nofail /dev/sdb1 /mnt/data"
        );
        assert!(
            mock.calls()[2].starts_with("findmnt --verify --tab-file "),
            "fstab 必须先经 findmnt 校验：{:?}",
            mock.calls()
        );
        let fstab = std::fs::read_to_string(root.join("etc/fstab")).unwrap();
        assert!(fstab.contains("# existing"), "{fstab}");
        assert!(
            fstab.contains(
                "# BEGIN ZAOBOT MOUNT UUID=1234-5678
UUID=1234-5678 /mnt/data ext4 defaults,nofail 0 2
# END ZAOBOT MOUNT UUID=1234-5678
"
            ),
            "{fstab}"
        );
        let backups: Vec<_> = std::fs::read_dir(root.join("etc"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("fstab.zaobot.bak-")
            })
            .collect();
        assert_eq!(backups.len(), 1, "必须备份原 fstab");
        assert_eq!(
            std::fs::read_to_string(backups[0].path()).unwrap(),
            old_fstab
        );
        assert!(out.text.contains("已备份"), "{}", out.text);
    }

    #[tokio::test]
    async fn disk_mount_fstab_failure_rolls_back_the_new_mount() {
        let root = disk_root("mount-fstab-fail");
        std::fs::write(root.join("etc/fstab"), "# keep\n").unwrap();
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("mount", "")
                .stub_ok(
                    "blkid",
                    "1234-5678
",
                )
                .stub("findmnt", CmdOutput::fail(1, "bad tab")),
        );
        let err = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("target", "/mnt/data"),
                        ("persist", "true"),
                    ],
                ),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("findmnt"), "{err}");
        assert!(err.contains("回滚"), "{err}");
        let calls = mock.calls();
        assert_eq!(calls.len(), 4, "{calls:?}");
        assert_eq!(calls[0], "blkid -s UUID -o value /dev/sdb1");
        assert_eq!(
            calls[1],
            "mount -t auto -o defaults,nofail /dev/sdb1 /mnt/data"
        );
        assert!(calls[2].starts_with("findmnt --verify --tab-file "));
        assert_eq!(calls[3], "umount /mnt/data");
        assert_eq!(
            std::fs::read_to_string(root.join("etc/fstab")).unwrap(),
            "# keep\n"
        );
    }

    #[tokio::test]
    async fn disk_persist_refuses_when_findmnt_is_unavailable() {
        let root = disk_root("mount-findmnt-missing");
        let fstab = "# keep\n";
        std::fs::write(root.join("etc/fstab"), fstab).unwrap();
        let mock = Arc::new(MockRunner::new().stub_ok("mount", "").stub_ok(
            "blkid",
            "1234-5678
",
        ));
        let err = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("target", "/mnt/data"),
                        ("persist", "true"),
                    ],
                ),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("findmnt"), "{err}");
        assert!(err.contains("拒绝持久化"), "{err}");
        assert_eq!(
            std::fs::read_to_string(root.join("etc/fstab")).unwrap(),
            fstab
        );
        assert_eq!(
            mock.calls().last().map(String::as_str),
            Some("umount /mnt/data")
        );
    }

    #[tokio::test]
    async fn disk_unmount_failure_never_touches_fstab() {
        let root = disk_root("umount-fail");
        write_mounts(&root, "/dev/sdb1 /mnt/data ext4 rw,relatime 0 0\n");
        let fstab = "# BEGIN ZAOBOT MOUNT /dev/sdb1\n/dev/sdb1 /mnt/data ext4 defaults,nofail 0 2\n# END ZAOBOT MOUNT /dev/sdb1\n";
        std::fs::write(root.join("etc/fstab"), fstab).unwrap();
        let mock = Arc::new(MockRunner::new().stub("umount", CmdOutput::fail(32, "busy")));
        let err = Action::DiskUnmount
            .execute(
                &disk_args(&root, &[("target", "/mnt/data")]),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("busy"), "{err}");
        assert!(err.contains("fstab 未修改"), "{err}");
        assert_eq!(
            std::fs::read_to_string(root.join("etc/fstab")).unwrap(),
            fstab
        );
        assert_eq!(mock.calls(), vec!["umount /mnt/data"]);
    }

    #[tokio::test]
    async fn disk_unmount_success_removes_only_the_matching_managed_block() {
        let root = disk_root("umount-ok");
        write_mounts(&root, "/dev/sdb1 /mnt/data ext4 rw 0 0\n");
        std::fs::write(
            root.join("etc/fstab"),
            "# unrelated\nUUID=old / ext4 defaults 0 1\n# BEGIN ZAOBOT MOUNT /dev/sdb1\n/dev/sdb1 /mnt/data ext4 defaults,nofail 0 2\n# END ZAOBOT MOUNT /dev/sdb1\n# BEGIN ZAOBOT MOUNT /dev/sdc1\n/dev/sdc1 /mnt/other xfs defaults 0 2\n# END ZAOBOT MOUNT /dev/sdc1\n",
        )
        .unwrap();
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("umount", "")
                .stub_ok("findmnt", ""),
        );
        let out = Action::DiskUnmount
            .execute(
                &disk_args(&root, &[("target", "/mnt/data")]),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap();
        let fstab = std::fs::read_to_string(root.join("etc/fstab")).unwrap();
        assert!(fstab.contains("# unrelated"), "{fstab}");
        assert!(!fstab.contains("/dev/sdb1 /mnt/data"), "{fstab}");
        assert!(fstab.contains("/dev/sdc1 /mnt/other"), "{fstab}");
        assert!(out.text.contains("已移除"), "{}", out.text);
        assert_eq!(mock.calls()[0], "umount /mnt/data");
        assert!(mock.calls()[1].starts_with("findmnt --verify --tab-file "));
    }

    #[tokio::test]
    async fn disk_remount_failure_restores_old_mount_with_original_fstype_and_options() {
        let root = disk_root("remount-restore");
        write_mounts(&root, "/dev/sdb1 /mnt/old ext4 rw,relatime 0 0\n");
        let mock = Arc::new(MockRunner::new().stub_ok("umount", "").stub_seq(
            "mount",
            vec![CmdOutput::fail(32, "wrong fs"), CmdOutput::ok("")],
        ));
        let err = Action::DiskRemount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("old_target", "/mnt/old"),
                        ("new_target", "/mnt/new"),
                        ("fstype", "auto"),
                        ("options", "defaults,nofail"),
                    ],
                ),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("已尝试恢复旧挂载点"), "{err}");
        let calls = mock.calls();
        assert_eq!(calls[0], "umount /mnt/old");
        assert_eq!(
            calls[1],
            "mount -t auto -o defaults,nofail /dev/sdb1 /mnt/new"
        );
        assert_eq!(calls[2], "mount -t ext4 -o rw,relatime /dev/sdb1 /mnt/old");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn disk_mount_rejects_symlink_ancestor_target() {
        let root = disk_root("symlink");
        std::fs::create_dir_all(root.join("mnt")).unwrap();
        std::os::unix::fs::symlink("/etc", root.join("mnt/link")).unwrap();
        let mock = Arc::new(MockRunner::new());
        let err = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[("device", "/dev/sdb1"), ("target", "/mnt/link/data")],
                ),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("软链"), "{err}");
        assert!(mock.calls().is_empty());
    }

    #[tokio::test]
    async fn disk_mount_rejects_dev_directory_forbidden_options_and_mounted_device() {
        let root = disk_root("device-guards");
        let mock = runner();
        for device in ["/dev/", "/dev/."] {
            let err = Action::DiskMount
                .execute(
                    &disk_args(&root, &[("device", device), ("target", "/mnt/data")]),
                    &dynr(mock.clone()),
                    true,
                )
                .await
                .unwrap_err();
            assert!(
                err.contains("块设备") || err.contains("device"),
                "{device}: {err}"
            );
        }
        for options in ["defaults,move", "bind", "rbind,nofail", "remount", "loop"] {
            let err = Action::DiskMount
                .execute(
                    &disk_args(
                        &root,
                        &[
                            ("device", "/dev/sdb1"),
                            ("target", "/mnt/data"),
                            ("options", options),
                        ],
                    ),
                    &dynr(mock.clone()),
                    true,
                )
                .await
                .unwrap_err();
            assert!(err.contains("控制选项"), "{options}: {err}");
        }
        write_mounts(
            &root,
            "/dev/sdb1 /mnt/already ext4 rw,relatime 0 0
",
        );
        let err = Action::DiskMount
            .execute(
                &disk_args(&root, &[("device", "/dev/sdb1"), ("target", "/mnt/data")]),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("已经挂载"), "{err}");
        assert!(mock.calls().is_empty(), "拒绝必须发生在任何命令之前");
    }

    #[tokio::test]
    async fn disk_mount_persist_rejects_foreign_fstab_target() {
        let root = disk_root("fstab-foreign");
        std::fs::write(
            root.join("etc/fstab"),
            "/dev/sdb1 /mnt/data ext4 defaults 0 2
",
        )
        .unwrap();
        let mock = Arc::new(MockRunner::new().stub_ok("mount", "").stub_ok(
            "blkid",
            "1234-5678
",
        ));
        let err = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("target", "/mnt/data"),
                        ("persist", "true"),
                    ],
                ),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("非面板托管") && err.contains("重复"), "{err}");
        assert!(
            mock.calls().iter().all(|c| c.starts_with("blkid ")),
            "不能先 mount：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn disk_remount_rejects_nested_target() {
        let root = disk_root("remount-nested");
        write_mounts(
            &root,
            "/dev/sdb1 /mnt/old ext4 rw,relatime 0 0
",
        );
        let err = Action::DiskRemount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("old_target", "/mnt/old"),
                        ("new_target", "/mnt/old/sub"),
                    ],
                ),
                &dynr(runner()),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("嵌套"), "{err}");
    }

    #[tokio::test]
    async fn disk_actions_reject_protected_targets_data_dir_and_bad_options() {
        let root = disk_root("reject");
        let mock = Arc::new(MockRunner::new());
        for target in [
            "/",
            "/etc",
            "/etc/nginx",
            "/boot",
            "/boot/grub",
            "/var/log",
            "/proc/x",
        ] {
            let err = Action::DiskMount
                .execute(
                    &disk_args(&root, &[("device", "/dev/sdb1"), ("target", target)]),
                    &dynr(mock.clone()),
                    true,
                )
                .await
                .unwrap_err();
            assert!(err.contains("受保护"), "{target}: {err}");
        }
        let data_dir = root.join("srv/zaobot-data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let err = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[("device", "/dev/sdb1"), ("target", "/srv/zaobot-data")],
                )
                .into_iter()
                .chain(std::iter::once((
                    "data_dir".to_string(),
                    data_dir.to_string_lossy().into_owned(),
                )))
                .collect(),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap_err();
        assert!(err.contains("数据目录"), "{err}");

        for options in [
            "defaults;reboot",
            "defaults,nofail -o evil",
            "defaults\nnofail",
            "defaults'quote",
        ] {
            let err = Action::DiskMount
                .execute(
                    &disk_args(
                        &root,
                        &[
                            ("device", "/dev/sdb1"),
                            ("target", "/mnt/data"),
                            ("options", options),
                        ],
                    ),
                    &dynr(mock.clone()),
                    false,
                )
                .await
                .unwrap_err();
            assert!(err.contains("options"), "{options}: {err}");
        }
        assert!(mock.calls().is_empty(), "拒绝必须发生在任何命令之前");
    }

    #[tokio::test]
    async fn disk_actions_dry_run_never_executes_or_writes() {
        let root = disk_root("dry");
        let mock = Arc::new(MockRunner::new());
        let out = Action::DiskMount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("target", "/mnt/data"),
                        ("persist", "true"),
                    ],
                ),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap();
        assert!(!out.plan.is_empty());
        assert!(
            out.plan.iter().any(|line| line.contains("fstab")),
            "{:?}",
            out.plan
        );
        assert!(!root.join("mnt/data").exists(), "dry 不能创建目录");
        assert!(!root.join("etc/fstab").exists(), "dry 不能写 fstab");
        assert!(
            mock.calls().is_empty(),
            "dry 不能执行命令：{:?}",
            mock.calls()
        );

        write_mounts(&root, "/dev/sdb1 /mnt/old ext4 rw 0 0\n");
        let out = Action::DiskRemount
            .execute(
                &disk_args(
                    &root,
                    &[
                        ("device", "/dev/sdb1"),
                        ("old_target", "/mnt/old"),
                        ("new_target", "/mnt/new"),
                    ],
                ),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap();
        assert!(out.plan[0].starts_with("umount /mnt/old"));
        assert!(out.plan.iter().any(|line| line.starts_with("mount ")));
        assert!(mock.calls().is_empty());
        assert!(!root.join("mnt/new").exists());
    }
    #[tokio::test]
    async fn system_cleanup_dry_lists_fixed_commands_and_runs_nothing() {
        let mock = runner();
        let out = Action::SystemCleanup
            .execute(
                &args(&[
                    ("apt_cache", "true"),
                    ("journal", "true"),
                    ("docker_images", "true"),
                    ("docker_build_cache", "false"),
                ]),
                &dynr(mock.clone()),
                true,
            )
            .await
            .unwrap();
        assert!(
            out.plan
                .iter()
                .any(|line| line.starts_with("apt-get clean"))
        );
        assert!(
            out.plan
                .iter()
                .any(|line| line.contains("--vacuum-time=7d"))
        );
        assert!(out.plan.iter().any(|line| line.contains("image prune -f")));
        assert!(!out.plan.iter().any(|line| line.contains("builder prune")));
        assert!(mock.calls().is_empty(), "dry 不能执行命令");
    }

    #[tokio::test]
    async fn system_cleanup_runs_selected_categories_and_stops_on_failure() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_ok("apt-get", "")
                .stub_ok("journalctl", "")
                .stub_ok("docker", ""),
        );
        let out = Action::SystemCleanup
            .execute(
                &args(&[
                    ("apt_cache", "true"),
                    ("journal", "true"),
                    ("docker_images", "false"),
                    ("docker_build_cache", "false"),
                ]),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap();
        assert_eq!(out.fields.get("cleaned").map(String::as_str), Some("true"));
        let calls = mock.calls();
        assert!(calls.iter().any(|c| c == "apt-get clean"), "{calls:?}");
        assert!(
            calls.iter().any(|c| c == "journalctl --vacuum-time=7d"),
            "{calls:?}"
        );
        assert!(!calls.iter().any(|c| c.starts_with("docker")), "{calls:?}");

        let mock = Arc::new(MockRunner::new().stub_ok("apt-get", "").stub_args(
            "journalctl",
            &["--vacuum-time=7d"],
            CmdOutput::fail(
                1, "failed
",
            ),
        ));
        let err = Action::SystemCleanup
            .execute(
                &args(&[
                    ("apt_cache", "true"),
                    ("journal", "true"),
                    ("docker_images", "true"),
                    ("docker_build_cache", "true"),
                ]),
                &dynr(mock.clone()),
                false,
            )
            .await
            .unwrap_err();
        assert!(err.contains("journal") && err.contains("已完成"), "{err}");
        let calls = mock.calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("docker")),
            "失败后不能继续：{calls:?}"
        );
    }

    #[tokio::test]
    async fn runtime_remove_nginx_preview_lists_stop_and_package_removal() {
        let out = runtime_remove_with(
            Runtime::Nginx,
            &debian("12"),
            &dynr(Arc::new(MockRunner::new())),
            true,
        )
        .await
        .unwrap();
        assert!(
            out.text.contains("移除包：nginx、nginx-common、nginx-core"),
            "{}",
            out.text
        );
        assert!(out.text.contains("保留 /etc/nginx"), "{}", out.text);
        assert_eq!(out.plan.len(), 3);
        assert!(out.plan[0].contains("systemctl stop nginx"));
        assert!(out.plan[2].contains("apt-get remove -y nginx nginx-common nginx-core"));
    }

    #[tokio::test]
    async fn runtime_remove_nginx_stops_disables_and_removes_without_purge() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("systemctl", &["stop", "nginx"], CmdOutput::ok(""))
                .stub_args("systemctl", &["disable", "nginx"], CmdOutput::ok(""))
                .stub_args(
                    "apt-get",
                    &["remove", "-y", "nginx", "nginx-common", "nginx-core"],
                    CmdOutput::ok(""),
                ),
        );
        let out = runtime_remove_with(Runtime::Nginx, &debian("12"), &dynr(mock.clone()), false)
            .await
            .unwrap();
        assert!(out.text.contains("配置与站点文件保留"), "{}", out.text);
        assert_eq!(
            out.fields["packages_removed"],
            "nginx、nginx-common、nginx-core"
        );
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|call| call.contains("systemctl stop nginx")),
            "{calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|call| call.contains("systemctl disable nginx")),
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|call| call.contains("apt-get remove -y")),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("purge")),
            "不能 purge：{calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("autoremove")),
            "不能 autoremove：{calls:?}"
        );
    }

    #[tokio::test]
    async fn runtime_remove_rejects_non_nginx_runtimes() {
        let err = runtime_remove_with(
            Runtime::Docker,
            &debian("12"),
            &dynr(Arc::new(MockRunner::new())),
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("暂不支持"), "{err}");
    }

    #[tokio::test]
    async fn nginx_version_switch_previews_and_runs_apt_pin() {
        let pairs = args(&[("version", "1.26.3-3+deb13u10")]);
        let a = Args::new(&pairs);
        let preview = nginx_version_switch(&a, &dynr(Arc::new(MockRunner::new())), true)
            .await
            .unwrap();
        assert!(preview.text.contains("1.26.3-3+deb13u10"));
        assert!(preview.text.contains("nginx -t"));
        assert!(preview.plan[0].contains("--allow-downgrades"));

        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &[
                        "install",
                        "-y",
                        "--no-install-recommends",
                        "--allow-downgrades",
                        "nginx=1.26.3-3+deb13u10",
                    ],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "nginx",
                    &["-t"],
                    CmdOutput::ok("nginx: configuration file test is successful\n"),
                )
                .stub_args("systemctl", &["restart", "nginx"], CmdOutput::ok(""))
                .stub_args(
                    "nginx",
                    &["-v"],
                    CmdOutput {
                        code: 0,
                        stdout: String::new(),
                        stderr: "nginx version: nginx/1.26.3\n".into(),
                    },
                ),
        );
        let out = nginx_version_switch(&a, &dynr(mock), false).await.unwrap();
        assert_eq!(out.fields["version"], "1.26.3-3+deb13u10");
        assert!(out.text.contains("已切换"));
    }

    #[tokio::test]
    async fn docker_and_php_remove_previews_list_packages_without_runner() {
        let docker = docker_remove_with(
            &debian("12"),
            None,
            &dynr(Arc::new(MockRunner::new())),
            true,
        )
        .await
        .unwrap();
        assert!(docker.text.contains("docker.io"), "{}", docker.text);
        assert!(
            docker
                .plan
                .iter()
                .any(|line| line.contains("apt-get remove -y")),
            "{:?}",
            docker.plan
        );

        let php = php_remove_with(
            &debian("12"),
            Some("8.3"),
            &dynr(Arc::new(MockRunner::new())),
            true,
        )
        .await
        .unwrap();
        assert!(php.text.contains("php8.3-*"), "{}", php.text);
        assert!(
            php.plan.iter().any(|line| line.contains("php8.3-fpm")),
            "{:?}",
            php.plan
        );
    }

    #[test]
    fn node_remove_deletes_only_the_selected_managed_directory() {
        let root = runtime_tmp("node-remove");
        let dir = root.join("runtimes/node/22.11.0");
        std::fs::create_dir_all(&dir).unwrap();
        let other = root.join("runtimes/node/20.18.1");
        std::fs::create_dir_all(&other).unwrap();
        let out =
            node_remove_with(Some("22.11.0"), root.to_string_lossy().as_ref(), false).unwrap();
        assert!(!dir.exists(), "{}", out.text);
        assert!(other.exists(), "其他版本不能删");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn php_remove_version_validator_rejects_shell_metacharacters() {
        assert!(validate_php_version("8.3").is_ok());
        for bad in ["8", "8.3;rm", "8.03.1", "../../x"] {
            assert!(validate_php_version(bad).is_err(), "{bad}");
        }
    }

    // ---------------- ADR-043 PHP 扩展管理 ----------------

    fn rhel(id: &str) -> OsRelease {
        OsRelease::parse(&format!(
            "ID={id}\nVERSION_ID=\"9\"\nID_LIKE=\"rhel centos fedora\"\nPRETTY_NAME=\"{id} 9\"\n"
        ))
    }

    #[test]
    fn php_extension_action_is_registered_and_requires_reauth() {
        assert_eq!(Action::parse("php_extension"), Some(Action::PhpExtension));
        assert!(is_known_action("php_extension"));
        assert!(Action::PhpExtension.is_write(), "扩展管理会改系统包集合");
        assert!(action_requires_reauth("php_extension"));

        let ids: Vec<&str> = runtimes::PHP_EXTENSION_CATALOG
            .iter()
            .map(|spec| spec.id)
            .collect();
        assert_eq!(ids.len(), 10);
        assert_eq!(
            runtimes::php_extension_spec("mysql").unwrap().modules,
            &["mysqli", "pdo_mysql"]
        );
        assert_eq!(
            runtimes::php_extension_spec("xml").unwrap().probes,
            &["dom", "simplexml", "xmlreader", "xmlwriter", "xml"]
        );
        assert!(runtimes::php_extension_spec("php8.2-bcmath").is_none());
    }

    #[tokio::test]
    async fn php_extension_dry_run_lists_fixed_commands_without_runner() {
        let pairs = args(&[
            ("op", "install"),
            ("version", "8.2"),
            ("extension", "bcmath"),
        ]);
        let a = Args::new(&pairs);
        let mock = runner();
        let out = php_extension_with(&debian("12"), &a, &dynr(mock.clone()), true)
            .await
            .unwrap();
        assert_eq!(
            out.plan,
            strs(&[
                "apt-get install -y --no-install-recommends php8.2-bcmath",
                "systemctl reload php8.2-fpm",
                "php8.2 -m",
            ])
        );
        assert_eq!(out.fields["op"], "install");
        assert_eq!(out.fields["version"], "8.2");
        assert_eq!(out.fields["extension"], "bcmath");
        assert_eq!(out.fields["package"], "php8.2-bcmath");
        assert_eq!(out.fields["module"], "bcmath");
        assert_eq!(out.fields["service"], "php8.2-fpm");
        assert_eq!(out.fields["status"], "dry_run");
        assert!(out.fields["commands"].contains("php8.2 -m"));
        assert!(
            out.text.contains("未执行任何命令"),
            "预演要说明没有执行：{}",
            out.text
        );
        assert!(mock.calls().is_empty(), "预演不得调用 runner");
    }

    #[tokio::test]
    async fn php_extension_install_enable_disable_remove_run_fixed_sequences() {
        let install = args(&[("op", "install"), ("version", "8.2"), ("extension", "curl")]);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "php8.2-curl"],
                    CmdOutput::ok(""),
                )
                .stub_args("systemctl", &["reload", "php8.2-fpm"], CmdOutput::ok(""))
                .stub_args("php8.2", &["-m"], CmdOutput::ok("[PHP Modules]\ncurl\n")),
        );
        let out = php_extension_with(
            &debian("12"),
            &Args::new(&install),
            &dynr(mock.clone()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            mock.calls(),
            strs(&[
                "apt-get install -y --no-install-recommends php8.2-curl",
                "systemctl reload php8.2-fpm",
                "php8.2 -m",
            ])
        );
        assert_eq!(out.fields["loaded"], "true");
        assert_eq!(out.fields["status"], "ok");
        assert!(out.fields["warnings"].is_empty(), "{:?}", out.fields);
        let specs = mock.specs();
        assert_eq!(
            specs[0].env,
            vec![("DEBIAN_FRONTEND".to_string(), "noninteractive".to_string())]
        );
        assert_eq!(specs[0].timeout, Duration::from_secs(900));

        let enable = args(&[("op", "enable"), ("version", "8.2"), ("extension", "mysql")]);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "phpenmod",
                    &["-v", "8.2", "mysqli", "pdo_mysql"],
                    CmdOutput::ok(""),
                )
                .stub_args("systemctl", &["reload", "php8.2-fpm"], CmdOutput::ok(""))
                .stub_args(
                    "php8.2",
                    &["-m"],
                    CmdOutput::ok("[PHP Modules]\nmysqli\npdo_mysql\n"),
                ),
        );
        let out = php_extension_with(
            &debian("12"),
            &Args::new(&enable),
            &dynr(mock.clone()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            mock.calls(),
            strs(&[
                "phpenmod -v 8.2 mysqli pdo_mysql",
                "systemctl reload php8.2-fpm",
                "php8.2 -m",
            ])
        );
        assert_eq!(out.fields["module"], "mysqli / pdo_mysql");
        assert_eq!(out.fields["loaded"], "true");

        let disable = args(&[("op", "disable"), ("version", "8.2"), ("extension", "xml")]);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "phpdismod",
                    &[
                        "-v",
                        "8.2",
                        "dom",
                        "simplexml",
                        "xml",
                        "xmlreader",
                        "xmlwriter",
                    ],
                    CmdOutput::ok(""),
                )
                .stub_args("systemctl", &["reload", "php8.2-fpm"], CmdOutput::ok(""))
                .stub_args("php8.2", &["-m"], CmdOutput::ok("[PHP Modules]\nCore\n")),
        );
        let out = php_extension_with(
            &debian("12"),
            &Args::new(&disable),
            &dynr(mock.clone()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            mock.calls(),
            strs(&[
                "phpdismod -v 8.2 dom simplexml xml xmlreader xmlwriter",
                "systemctl reload php8.2-fpm",
                "php8.2 -m",
            ])
        );
        assert_eq!(out.fields["loaded"], "false");
        assert!(out.fields["warnings"].is_empty());

        let remove = args(&[
            ("op", "remove"),
            ("version", "8.2"),
            ("extension", "zip"),
            ("confirm", "zip"),
        ]);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["remove", "-y", "php8.2-zip"],
                    CmdOutput::ok(""),
                )
                .stub_args("systemctl", &["reload", "php8.2-fpm"], CmdOutput::ok(""))
                .stub_args("php8.2", &["-m"], CmdOutput::ok("[PHP Modules]\nzip\n")),
        );
        let out = php_extension_with(
            &debian("12"),
            &Args::new(&remove),
            &dynr(mock.clone()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            mock.calls(),
            strs(&[
                "apt-get remove -y php8.2-zip",
                "systemctl reload php8.2-fpm",
                "php8.2 -m",
            ])
        );
        assert_eq!(out.fields["loaded"], "true", "仍加载应如实报告");
        assert_eq!(out.fields["status"], "ok");
        assert!(
            out.fields["warnings"].contains("仍显示"),
            "停用/卸载后仍加载只警告：{:?}",
            out.fields
        );
        assert!(
            !mock
                .calls()
                .iter()
                .any(|call| call.contains("purge") || call.contains("autoremove")),
            "不得 purge/autoremove：{:?}",
            mock.calls()
        );
    }

    #[tokio::test]
    async fn php_extension_remove_requires_the_extension_typed_as_confirm() {
        let missing = args(&[("op", "remove"), ("version", "8.2"), ("extension", "zip")]);
        let mock = runner();
        let err = php_extension_with(
            &debian("12"),
            &Args::new(&missing),
            &dynr(mock.clone()),
            true,
        )
        .await
        .unwrap_err();
        assert!(err.contains("逐字输入 `zip`"), "{err}");
        assert!(mock.calls().is_empty(), "确认失败不得执行任何命令");

        let wrong = args(&[
            ("op", "remove"),
            ("version", "8.2"),
            ("extension", "zip"),
            ("confirm", "gd"),
        ]);
        let err = php_extension_with(&debian("12"), &Args::new(&wrong), &dynr(runner()), true)
            .await
            .unwrap_err();
        assert!(err.contains("`zip`"), "{err}");

        // 非 remove 操作忽略 confirm。
        let ok = php_extension_args(&Args::new(&args(&[
            ("op", "enable"),
            ("version", "8.2"),
            ("extension", "zip"),
            ("confirm", "anything"),
        ])))
        .unwrap();
        assert_eq!(ok.spec.id, "zip");
    }

    #[test]
    fn php_extension_rejects_bad_op_version_and_extension() {
        for (pairs, needle) in [
            (
                args(&[("op", "purge"), ("version", "8.2"), ("extension", "gd")]),
                "op",
            ),
            (
                args(&[("op", "INSTALL"), ("version", "8.2"), ("extension", "gd")]),
                "op",
            ),
            (
                args(&[("op", "install"), ("version", "8"), ("extension", "gd")]),
                "major.minor",
            ),
            (
                args(&[("op", "install"), ("version", "8.2.1"), ("extension", "gd")]),
                "major.minor",
            ),
            (
                args(&[
                    ("op", "install"),
                    ("version", "8.2"),
                    ("extension", "php8.2-gd"),
                ]),
                "只接受固定目录",
            ),
            (
                args(&[
                    ("op", "install"),
                    ("version", "8.2"),
                    ("extension", "mysqli"),
                ]),
                "只接受固定目录",
            ),
        ] {
            let err = php_extension_args(&Args::new(&pairs)).unwrap_err();
            assert!(err.contains(needle), "期望包含 `{needle}`，实际：{err}");
        }
    }

    #[tokio::test]
    async fn php_extension_rejects_rhel_and_unknown_before_any_command() {
        let pairs = args(&[
            ("op", "install"),
            ("version", "8.2"),
            ("extension", "bcmath"),
        ]);
        for os in [rhel("rocky"), OsRelease::unknown()] {
            let mock = runner();
            let err = php_extension_with(&os, &Args::new(&pairs), &dynr(mock.clone()), true)
                .await
                .unwrap_err();
            assert!(
                err.contains("只读") || err.contains("只支持 Debian/Ubuntu"),
                "{err}"
            );
            assert!(mock.calls().is_empty(), "拒绝时不得执行命令：{:?}", os);
        }
    }

    #[tokio::test]
    async fn php_extension_optional_reload_and_verify_failures_only_warn() {
        let pairs = args(&[("op", "install"), ("version", "8.2"), ("extension", "gd")]);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "php8.2-gd"],
                    CmdOutput::ok(""),
                )
                .stub_args(
                    "systemctl",
                    &["reload", "php8.2-fpm"],
                    CmdOutput::fail(1, "Unit php8.2-fpm.service not found."),
                )
                .stub_args("php8.2", &["-m"], CmdOutput::fail(1, "php8.2 not found")),
        );
        let out = php_extension_with(
            &debian("12"),
            &Args::new(&pairs),
            &dynr(mock.clone()),
            false,
        )
        .await
        .unwrap();
        assert_eq!(out.fields["status"], "ok");
        assert!(
            !out.fields.contains_key("loaded"),
            "验证失败时不应伪造 loaded：{:?}",
            out.fields
        );
        assert!(
            out.fields["warnings"].contains("reload"),
            "{:?}",
            out.fields
        );
        assert!(
            out.fields["warnings"].contains("验证失败"),
            "{:?}",
            out.fields
        );
        assert_eq!(
            out.fields["completed"],
            "apt-get install -y --no-install-recommends php8.2-gd"
        );

        // 包安装成功但 probe 未命中：只警告，不判失败。
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "apt-get",
                    &["install", "-y", "--no-install-recommends", "php8.2-gd"],
                    CmdOutput::ok(""),
                )
                .stub_args("systemctl", &["reload", "php8.2-fpm"], CmdOutput::ok(""))
                .stub_args("php8.2", &["-m"], CmdOutput::ok("[PHP Modules]\nCore\n")),
        );
        let out = php_extension_with(&debian("12"), &Args::new(&pairs), &dynr(mock), false)
            .await
            .unwrap();
        assert_eq!(out.fields["status"], "ok");
        assert_eq!(out.fields["loaded"], "false");
        assert!(
            out.fields["warnings"].contains("未看到 gd"),
            "{:?}",
            out.fields
        );
    }

    #[tokio::test]
    async fn php_extension_required_command_failure_stops_and_reports_completed() {
        let pairs = args(&[("op", "install"), ("version", "8.2"), ("extension", "gd")]);
        let mock = Arc::new(MockRunner::new().stub_args(
            "apt-get",
            &["install", "-y", "--no-install-recommends", "php8.2-gd"],
            CmdOutput::fail(100, "E: Unable to locate package php8.2-gd"),
        ));
        let err = php_extension_with(
            &debian("12"),
            &Args::new(&pairs),
            &dynr(mock.clone()),
            false,
        )
        .await
        .unwrap_err();
        assert!(err.contains("php8.2-gd"), "{err}");
        assert!(err.contains("已完成：无"), "{err}");
        assert_eq!(mock.calls().len(), 1, "失败即停，不跑 reload/verify");
    }

    #[tokio::test]
    async fn docker_remove_uses_installed_package_list_and_never_purges() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "dpkg-query",
                    &["-W", "-f=${Package}\\n"],
                    CmdOutput::ok("docker.io\nnginx\n"),
                )
                .stub_args("systemctl", &["stop", "docker"], CmdOutput::ok(""))
                .stub_args("systemctl", &["disable", "docker"], CmdOutput::ok(""))
                .stub_args("apt-get", &["remove", "-y", "docker.io"], CmdOutput::ok("")),
        );
        let out = docker_remove_with(&debian("12"), None, &dynr(mock.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["packages_removed"], "docker.io");
        let calls = mock.calls();
        assert!(
            calls
                .iter()
                .any(|call| call.contains("apt-get remove -y docker.io")),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("purge")),
            "{calls:?}"
        );
        assert!(
            !calls.iter().any(|call| call.contains("nginx")),
            "不能动 nginx：{calls:?}"
        );
    }

    #[tokio::test]
    async fn php_remove_filters_to_selected_version() {
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "dpkg-query",
                    &["-W", "-f=${Package}\\n"],
                    CmdOutput::ok("php8.3-cli\nphp8.3-fpm\nphp8.2-cli\n"),
                )
                .stub_args("systemctl", &["stop", "php8.3-fpm"], CmdOutput::ok(""))
                .stub_args("systemctl", &["disable", "php8.3-fpm"], CmdOutput::ok(""))
                .stub_args(
                    "apt-get",
                    &["remove", "-y", "php8.3-cli", "php8.3-fpm"],
                    CmdOutput::ok(""),
                ),
        );
        let out = php_remove_with(&debian("12"), Some("8.3"), &dynr(mock.clone()), false)
            .await
            .unwrap();
        assert_eq!(out.fields["packages_removed"], "php8.3-cli、php8.3-fpm");
        let calls = mock.calls();
        assert!(
            !calls.iter().any(|call| call.contains("php8.2")),
            "不能删其他版本：{calls:?}"
        );
    }
}
