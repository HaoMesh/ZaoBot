//! 受控运行时安装配方（ADR-025 §1.5 / ADR-021）。
//!
//! 三个不变量，全部由本文件的表与 `actions.rs` 的执行器保证：
//!
//! 1. **配方是代码里的表**：按 (发行版, 运行时) 固定成 argv，从不拼接用户输入。
//!    只有 Node 的 `data_dir` / 固定版本号会进入路径，且先过白名单校验。
//! 2. **不执行远程脚本、不加第三方仓库、不写 daemon.json**。RHEL 系装 Docker
//!    需要官方仓库时直接拒绝并给出文档提示，不代加。
//! 3. **安装配方只装不删**：安装表里没有 remove / purge / upgrade / dist-upgrade /
//!    autoremove，也没有 `sh` / `bash`。`curl` 只用于下载官方 tarball。
//!    Nginx 的卸载是独立动作 `runtime_remove`（`nginx_remove_recipe`），
//!    不 purge，保留 `/etc/nginx` 与站点文件。
//!
//! Node 的「nvm 方式」按 ADR-025 落地为「固定版本的 Node 官方 Linux x64
//! tarball + 数据目录解包」：不执行 nvm 的安装脚本，也不写 `/usr/local`。
//!
//! 状态探测与配方放在一起，接口与 `runtime_status` 动作共用同一套解析，
//! 避免「页面看到的版本」与「剧本报告里的版本」有两套真相。

use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zaobot_tools::{CmdOutput, CommandRunner};

/// Node 固定版本清单。URL 与 sha256 来自 Node 官方分发站的
/// `SHASUMS256.txt`（`https://nodejs.org/dist/v<版本>/SHASUMS256.txt`），
/// 随代码提交；安装时用 `sha256sum` 逐字比对，不信任网络传输。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeRelease {
    pub version: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

pub const NODE_RELEASES: &[NodeRelease] = &[
    NodeRelease {
        version: "22.11.0",
        url: "https://nodejs.org/dist/v22.11.0/node-v22.11.0-linux-x64.tar.xz",
        sha256: "83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72",
    },
    NodeRelease {
        version: "20.18.1",
        url: "https://nodejs.org/dist/v20.18.1/node-v20.18.1-linux-x64.tar.xz",
        sha256: "c6fa75c841cbffac851678a472f2a5bd612fff8308ef39236190e1f8dbb0e567",
    },
];

pub const NODE_DEFAULT_VERSION: &str = "22.11.0";

/// 四个受控运行时。顺序也是接口里的展示顺序。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Docker,
    Php,
    Node,
    Nginx,
}

impl Runtime {
    pub const ALL: [Runtime; 4] = [Runtime::Docker, Runtime::Php, Runtime::Node, Runtime::Nginx];

    pub fn as_str(self) -> &'static str {
        match self {
            Runtime::Docker => "docker",
            Runtime::Php => "php",
            Runtime::Node => "node",
            Runtime::Nginx => "nginx",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Runtime::Docker => "Docker 引擎",
            Runtime::Php => "PHP 运行环境",
            Runtime::Node => "Node（托管版本）",
            Runtime::Nginx => "Nginx",
        }
    }

    pub fn playbook(self) -> &'static str {
        match self {
            Runtime::Docker => "runtime_docker",
            Runtime::Php => "runtime_php",
            Runtime::Node => "runtime_node",
            Runtime::Nginx => "runtime_nginx",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "docker" => Ok(Runtime::Docker),
            "php" => Ok(Runtime::Php),
            "node" => Ok(Runtime::Node),
            "nginx" => Ok(Runtime::Nginx),
            other => Err(format!(
                "参数 `runtime` 只支持 docker / php / node / nginx，收到 `{other}`"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DistroFamily {
    Debian,
    Ubuntu,
    Rhel,
    Unknown,
}

impl DistroFamily {
    pub fn as_str(self) -> &'static str {
        match self {
            DistroFamily::Debian => "debian",
            DistroFamily::Ubuntu => "ubuntu",
            DistroFamily::Rhel => "rhel",
            DistroFamily::Unknown => "unknown",
        }
    }
}

// ---------------------------------------------------------------------------
// PHP 扩展固定目录（ADR-043）
// ---------------------------------------------------------------------------

/// 一个可管理的 PHP 扩展。`package` 只是包名后缀（Debian/Ubuntu 拼成
/// `php<version>-<suffix>`）；`modules` 是 `phpenmod` / `phpdismod` 的 ini
/// 模块名，必须全部一起启用/停用——例如 `php8.x-mysql` 提供的是
/// `mysqli.ini` 与 `pdo_mysql.ini`，没有一个叫 `mysql` 的 ini。
/// `probes` 是 `php -m` 里可接受的加载标志。
#[derive(Debug, Clone, Copy)]
pub struct PhpExtensionSpec {
    pub id: &'static str,
    pub label: &'static str,
    pub package: &'static str,
    pub modules: &'static [&'static str],
    pub probes: &'static [&'static str],
}

/// 首批固定目录，顺序也是接口里的展示顺序。只接受这些 id；包名、模块名
/// 都由本表生成，不接受用户输入。`redis` / `imagick` 等第三方扩展依赖
/// 仓库差异，本版不收录。
pub const PHP_EXTENSION_CATALOG: &[PhpExtensionSpec] = &[
    PhpExtensionSpec {
        id: "bcmath",
        label: "BCMath",
        package: "bcmath",
        modules: &["bcmath"],
        probes: &["bcmath"],
    },
    PhpExtensionSpec {
        id: "curl",
        label: "cURL",
        package: "curl",
        modules: &["curl"],
        probes: &["curl"],
    },
    PhpExtensionSpec {
        id: "gd",
        label: "GD",
        package: "gd",
        modules: &["gd"],
        probes: &["gd"],
    },
    PhpExtensionSpec {
        id: "intl",
        label: "Intl",
        package: "intl",
        modules: &["intl"],
        probes: &["intl"],
    },
    PhpExtensionSpec {
        id: "mbstring",
        label: "Multibyte String",
        package: "mbstring",
        modules: &["mbstring"],
        probes: &["mbstring"],
    },
    // php8.x-mysql 没有 mysql.ini：真实的模块是 mysqli 与 pdo_mysql。
    PhpExtensionSpec {
        id: "mysql",
        label: "MySQL (mysqli / PDO MySQL)",
        package: "mysql",
        modules: &["mysqli", "pdo_mysql"],
        probes: &["mysqli", "pdo_mysql"],
    },
    // OPcache 的 ini 叫 opcache，但 php -m 里显示为 Zend OPcache。
    PhpExtensionSpec {
        id: "opcache",
        label: "OPcache",
        package: "opcache",
        modules: &["opcache"],
        probes: &["Zend OPcache"],
    },
    PhpExtensionSpec {
        id: "soap",
        label: "SOAP",
        package: "soap",
        modules: &["soap"],
        probes: &["soap"],
    },
    // php8.x-xml 一个包提供五个 ini 模块。
    PhpExtensionSpec {
        id: "xml",
        label: "XML (DOM / SimpleXML / XMLReader)",
        package: "xml",
        modules: &["dom", "simplexml", "xml", "xmlreader", "xmlwriter"],
        probes: &["dom", "simplexml", "xmlreader", "xmlwriter", "xml"],
    },
    PhpExtensionSpec {
        id: "zip",
        label: "Zip",
        package: "zip",
        modules: &["zip"],
        probes: &["zip"],
    },
];

/// 严格按 id 查表。不接受包名（`php8.2-bcmath`）、模块名（`mysqli`）或
/// 大小写变体；调用方应先 trim 用户输入。
pub fn php_extension_spec(id: &str) -> Option<&'static PhpExtensionSpec> {
    PHP_EXTENSION_CATALOG.iter().find(|spec| spec.id == id)
}

/// `php -m` 输出里是否加载了该扩展的任一 probe。
///
/// 逐行 trim；空行与 `[PHP Modules]` / `[Zend Modules]` 这类段标题跳过；
/// 比较大小写不敏感（`Zend OPcache` vs `zend opcache`）。
pub fn php_extension_loaded(spec: &PhpExtensionSpec, php_m_output: &str) -> bool {
    php_m_output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !(line.starts_with('[') && line.ends_with(']')))
        .any(|line| {
            spec.probes
                .iter()
                .any(|probe| line.eq_ignore_ascii_case(probe))
        })
}

/// `/etc/os-release` 里面板关心的字段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsRelease {
    pub id: String,
    pub version_id: String,
    pub version_codename: String,
    pub pretty_name: String,
    pub id_like: Vec<String>,
}

impl Default for OsRelease {
    fn default() -> Self {
        Self::unknown()
    }
}

impl OsRelease {
    pub fn unknown() -> Self {
        Self {
            id: "unknown".into(),
            version_id: String::new(),
            version_codename: String::new(),
            pretty_name: "未知发行版".into(),
            id_like: Vec::new(),
        }
    }

    /// 解析 os-release 的 KEY=VALUE。只取五个键，其余忽略——刻意不保留
    /// 任意键值，避免把发行版文件里的其他内容带进接口或报告。
    pub fn parse(text: &str) -> Self {
        let mut out = Self::unknown();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = unquote(value);
            match key.trim() {
                "ID" => out.id = value.trim().to_ascii_lowercase(),
                "VERSION_ID" => out.version_id = value.trim().to_string(),
                "VERSION_CODENAME" => {
                    out.version_codename = value.trim().to_ascii_lowercase();
                }
                "PRETTY_NAME" => out.pretty_name = value,
                "ID_LIKE" => {
                    out.id_like = value
                        .split_whitespace()
                        .map(|s| s.to_ascii_lowercase())
                        .collect()
                }
                _ => {}
            }
        }
        if out.id.is_empty() {
            out.id = "unknown".into();
        }
        if out.pretty_name.trim().is_empty() {
            out.pretty_name = out.id.clone();
        }
        out
    }

    /// 读宿主。非 Linux / 读不到时返回明确的错误，由调用方降级成空状态 + hint，
    /// 不把「看不见」变成 500。
    pub fn read_system() -> Result<Self, String> {
        if !cfg!(target_os = "linux") {
            return Err("运行时安装只支持 Linux".into());
        }
        let text = std::fs::read_to_string("/etc/os-release")
            .map_err(|e| format!("读不到 /etc/os-release：{e}"))?;
        Ok(Self::parse(&text))
    }

    pub fn display(&self) -> String {
        let pretty = self.pretty_name.trim();
        if pretty.is_empty() || pretty == "未知发行版" {
            if self.version_id.trim().is_empty() {
                self.id.clone()
            } else {
                format!("{} {}", self.id, self.version_id)
            }
        } else {
            pretty.to_string()
        }
    }

    /// 只把明确认识的发行版家族映射成配方。派生版（Mint、Pop!\_OS 等）按
    /// `ID_LIKE` 归类；Alpine、Arch 等未知发行版一律拒绝。
    pub fn family(&self) -> DistroFamily {
        let id = self.id.trim().to_ascii_lowercase();
        let likes: Vec<String> = self
            .id_like
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect();
        let has_like = |needle: &str| likes.iter().any(|s| s == needle);

        if id == "ubuntu" || has_like("ubuntu") {
            return DistroFamily::Ubuntu;
        }
        if id == "debian" || has_like("debian") {
            return DistroFamily::Debian;
        }
        if matches!(
            id.as_str(),
            "rhel"
                | "rocky"
                | "centos"
                | "almalinux"
                | "ol"
                | "oracle"
                | "fedora"
                | "anolis"
                | "opencloudos"
        ) || has_like("rhel")
            || has_like("centos")
            || has_like("fedora")
        {
            return DistroFamily::Rhel;
        }
        DistroFamily::Unknown
    }
}

fn unquote(raw: &str) -> String {
    let v = raw.trim();
    let bytes = v.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'"' && last == b'"') || (first == b'\'' && last == b'\'') {
            return v[1..v.len() - 1].to_string();
        }
    }
    v.to_string()
}

/// 配方步骤的角色。动作层按角色收集字段（版本、socket、下载信息），
/// 而不是靠解析 argv 来猜。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepRole {
    Mkdir,
    Install,
    Download,
    Checksum,
    Extract,
    VerifyDocker,
    ComposeProbe,
    VerifyPhp,
    VerifyFpm,
    SocketProbe,
    VerifyNode,
    ServiceStart,
    ServiceStop,
    ServiceDisable,
    StartPhpFpm,
    VerifyNginx,
    RepoUpdate,
    Remove,
}

/// 步骤成功后的产物断言。校验失败必须让整步失败（ADR 经验 14）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepCheck {
    None,
    NonEmpty,
    Sha256(&'static str),
}

/// 一条配方命令。`program` 用 String 是因为 Node 的验证命令是
/// `<data_dir>/runtimes/node/<version>/bin/node`——路径来自固定模板，
/// 不是用户输入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecipeStep {
    pub role: StepRole,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(&'static str, &'static str)>,
    pub note: String,
    /// 可选步骤失败只记警告，不中止整次安装（PHP 扩展 / compose 探测）。
    pub optional: bool,
    pub timeout_secs: u64,
    pub check: StepCheck,
}

impl RecipeStep {
    /// 给人看的命令行。不含 env 值（本文件的 env 只有 DEBIAN_FRONTEND）。
    pub fn command(&self) -> String {
        let mut out = self.program.clone();
        for arg in &self.args {
            out.push(' ');
            out.push_str(arg);
        }
        out
    }

    /// 安装步骤里的包名（用于预演列出「将新增的包」）。
    pub fn packages(&self) -> Vec<String> {
        if self.role != StepRole::Install && self.role != StepRole::Remove {
            return Vec::new();
        }
        self.args
            .iter()
            .filter(|arg| *arg != "install" && *arg != "remove" && !arg.starts_with('-'))
            .cloned()
            .collect()
    }
}

/// 配方输入。`version` 给 Node 或 PHP 多版本；`data_dir` 只给 Node；
/// `os` / `arch` 由调用方注入，测试里可以固定成 linux-x64，不依赖构建机。
/// `system_root` 只为测试仓库文件写入；生产恒为 `/`。
#[derive(Debug, Clone)]
pub struct Options {
    pub version: Option<String>,
    pub data_dir: String,
    pub os: String,
    pub arch: String,
    pub system_root: String,
    /// 只有 PHP 多版本使用：用户是否明确同意添加 SURY 第三方仓库。
    pub repo_consent: bool,
}

impl Options {
    pub fn host(data_dir: impl Into<String>) -> Self {
        Self {
            version: None,
            data_dir: data_dir.into(),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            system_root: "/".into(),
            repo_consent: false,
        }
    }
}

impl Default for Options {
    fn default() -> Self {
        Self::host("")
    }
}

/// 配方入口。未知发行版拒绝；RHEL 的 Docker 也拒绝（不代加官方仓库）。
pub fn recipe(os: &OsRelease, runtime: Runtime, opts: &Options) -> Result<Vec<RecipeStep>, String> {
    let family = os.family();
    if family == DistroFamily::Unknown {
        return Err(format!(
            "未知发行版「{}」：面板拒绝自动安装运行时。请手工安装，或先提交一个固定配方。",
            os.display()
        ));
    }
    match runtime {
        Runtime::Docker => docker_recipe(os, family, opts),
        Runtime::Php => php_recipe(os, family, opts),
        Runtime::Node => node_recipe(opts),
        Runtime::Nginx => nginx_recipe(family, opts),
    }
}

fn package_step(program: &str, packages: &[&str], optional: bool, note: &str) -> RecipeStep {
    let mut args = vec!["install".to_string(), "-y".to_string()];
    if program == "apt-get" {
        // ADR-021 决策三：不装推荐包，避免把桌面/文档依赖带进来。
        args.push("--no-install-recommends".to_string());
    }
    args.extend(packages.iter().map(|s| s.to_string()));
    let env = if program == "apt-get" {
        vec![("DEBIAN_FRONTEND", "noninteractive")]
    } else {
        Vec::new()
    };
    RecipeStep {
        role: StepRole::Install,
        program: program.to_string(),
        args,
        env,
        note: note.to_string(),
        optional,
        timeout_secs: 900,
        check: StepCheck::None,
    }
}

/// Debian 13（trixie）起把 Docker CLI 拆成单独的 `docker-cli` 包：
/// `docker.io` 只装 daemon，且 Recommends 在 `--no-install-recommends` 下不会装 CLI。
/// 不显式加上它，安装会「成功」但 `docker --version` 永远不存在。
fn debian_has_split_docker_cli(os: &OsRelease) -> bool {
    if os.family() != DistroFamily::Debian {
        return false;
    }
    os.version_id
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 13)
}

/// Compose v2 的包名随发行版不同：Debian 13 的 `docker-compose` 是 v2 并注册为
/// `docker compose` 插件；Ubuntu 24.04 用 `docker-compose-v2`；更老的发行版仍是
/// Docker 官方仓库里的 `docker-compose-plugin`（发行版仓库通常没有）。
fn compose_package(os: &OsRelease) -> &'static str {
    match os.family() {
        DistroFamily::Debian if debian_has_split_docker_cli(os) => "docker-compose",
        DistroFamily::Ubuntu
            if os
                .version_id
                .split('.')
                .next()
                .and_then(|major| major.parse::<u32>().ok())
                .is_some_and(|major| major >= 24) =>
        {
            "docker-compose-v2"
        }
        _ => "docker-compose-plugin",
    }
}

fn docker_recipe(
    os: &OsRelease,
    family: DistroFamily,
    opts: &Options,
) -> Result<Vec<RecipeStep>, String> {
    if opts.version.is_some() {
        return Err("Docker 引擎由发行版仓库提供版本，不接受 `version` 参数".into());
    }
    match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => {
            let mut packages: Vec<&str> = vec!["docker.io"];
            let install_note = if debian_has_split_docker_cli(os) {
                packages.push("docker-cli");
                "安装发行版包 docker.io 与 docker-cli（Debian 13 起 CLI 单独打包，apt-get，必需）"
            } else {
                "安装发行版包 docker.io（apt-get，必需）"
            };
            let compose = compose_package(os);
            Ok(vec![
                package_step("apt-get", &packages, false, install_note),
                package_step(
                    "apt-get",
                    &[compose],
                    true,
                    &format!(
                        "可选：安装 {compose}（发行版仓库没有时只警告，并在结果里提示 docker compose 不可用）"
                    ),
                ),
                RecipeStep {
                    role: StepRole::VerifyDocker,
                    program: "docker".into(),
                    args: vec![
                        "version".into(),
                        "--format".into(),
                        "{{.Server.Version}}".into(),
                    ],
                    env: Vec::new(),
                    note: "验证 Docker daemon 版本（daemon 未启动会失败；本任务不启动/重启服务）"
                        .into(),
                    optional: false,
                    timeout_secs: 120,
                    check: StepCheck::NonEmpty,
                },
                RecipeStep {
                    role: StepRole::ComposeProbe,
                    program: "docker".into(),
                    args: vec!["compose".into(), "version".into(), "--short".into()],
                    env: Vec::new(),
                    note: "检测 docker compose（不可用时只警告）".into(),
                    optional: true,
                    timeout_secs: 120,
                    check: StepCheck::None,
                },
            ])
        }
        DistroFamily::Rhel => Err(format!(
            "{}：RHEL 系安装 Docker 需要按 Docker 官方文档先添加官方仓库；\
             面板不代加仓库、不执行远程脚本。可改用发行版自带的 podman（面板不管理）。",
            os.display()
        )),
        DistroFamily::Unknown => Err(format!(
            "未知发行版「{}」：面板拒绝自动安装运行时。",
            os.display()
        )),
    }
}

fn php_recipe(
    os: &OsRelease,
    family: DistroFamily,
    opts: &Options,
) -> Result<Vec<RecipeStep>, String> {
    if opts.version.is_some() {
        return php_multiversion_recipe(os, opts);
    }
    let (program, mysql_ext, socket_dir) = match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => ("apt-get", "php-mysql", "/run/php"),
        DistroFamily::Rhel => ("dnf", "php-mysqlnd", "/run/php-fpm"),
        DistroFamily::Unknown => {
            return Err("未知发行版：面板拒绝自动安装运行时。".into());
        }
    };

    let mut steps = vec![package_step(
        program,
        &["php-fpm", "php-cli"],
        false,
        "安装 php-fpm php-cli（必需）",
    )];
    for ext in ["php-mbstring", "php-curl", "php-xml", "php-zip", mysql_ext] {
        steps.push(package_step(
            program,
            &[ext],
            true,
            &format!("可选扩展 {ext}：单独安装，失败只警告"),
        ));
    }
    steps.push(RecipeStep {
        role: StepRole::VerifyPhp,
        program: "php".into(),
        args: vec!["-v".into()],
        env: Vec::new(),
        note: "验证 PHP CLI 版本（php -v）".into(),
        optional: false,
        timeout_secs: 60,
        check: StepCheck::NonEmpty,
    });
    steps.push(RecipeStep {
        role: StepRole::VerifyFpm,
        program: "php-fpm".into(),
        args: vec!["-v".into()],
        env: Vec::new(),
        // Debian/Ubuntu 的二进制名可能是 php-fpm8.x；命令不可用只警告，
        // 不把「已经装好的 PHP」判成安装失败。
        note: "验证 php-fpm 版本（php-fpm -v；发行版命名差异时只警告）".into(),
        optional: true,
        timeout_secs: 60,
        check: StepCheck::NonEmpty,
    });
    if family == DistroFamily::Rhel {
        // RHEL / Rocky / AlmaLinux 安装 php-fpm 后默认不自动启动服务，补一个可选启动步骤，
        // 避免 /run/php-fpm/www.sock 缺失导致站点 502。
        steps.push(RecipeStep {
            role: StepRole::StartPhpFpm,
            program: "systemctl".into(),
            args: vec!["enable".into(), "--now".into(), "php-fpm".into()],
            env: Vec::new(),
            note: "可选：启动并设置 php-fpm 开机自启（systemctl enable --now php-fpm；失败只警告）"
                .into(),
            optional: true,
            timeout_secs: 120,
            check: StepCheck::None,
        });
    }
    steps.push(RecipeStep {
        role: StepRole::SocketProbe,
        program: "ls".into(),
        args: vec!["-1".into(), socket_dir.into()],
        env: Vec::new(),
        note: format!("检测 FPM socket 目录（{socket_dir}；不存在时只警告）"),
        optional: true,
        timeout_secs: 30,
        check: StepCheck::None,
    });
    Ok(steps)
}

// ---------------------------------------------------------------------------
// PHP 多版本（SURY）
// ---------------------------------------------------------------------------

/// SURY 的 PHP 版本白名单。只接受这些固定的包名；不从网络解析版本，
/// 也不把用户输入拼进包名。
pub const PHP_MULTI_VERSIONS: &[&str] = &["8.5", "8.4", "8.3", "8.2", "8.1"];
pub const PHP_MULTI_DEFAULT_VERSION: &str = "8.3";
pub const SURY_REPO_URL: &str = "https://packages.sury.org/php/";
/// DEB.SURY.ORG Automatic Signing Key <deb@sury.org> 的主密钥指纹。
/// 密钥随二进制内嵌（2026-11-29 导出，主密钥有效期到 2028-02-04）；
/// SURY 轮换密钥后面板会明确失败，需升级面板。
pub const SURY_KEY_FINGERPRINT: &str = "15058500A0235D97F5D10063B188E2B695BD4743";
const SURY_KEY: &str = include_str!("../assets/sury-php.asc");
const SURY_KEY_PATH: &str = "/usr/share/keyrings/zaobot-sury-php.asc";
const SURY_LIST_PATH: &str = "/etc/apt/sources.list.d/zaobot-sury-php.list";
const SURY_CODENAMES: &[&str] = &["bullseye", "bookworm", "trixie"];

#[derive(Debug, Clone)]
pub struct PhpRepo {
    pub version: String,
    pub key_path: String,
    pub list_path: String,
    pub key: &'static str,
    pub list: String,
    pub repo_url: &'static str,
    pub fingerprint: &'static str,
}

pub fn php_multi_versions() -> Vec<String> {
    PHP_MULTI_VERSIONS
        .iter()
        .map(|v| (*v).to_string())
        .collect()
}

fn valid_php_multi_version(raw: &str) -> bool {
    PHP_MULTI_VERSIONS.contains(&raw)
}

fn rooted(root: &str, absolute: &str) -> String {
    let base = Path::new(root);
    base.join(absolute.trim_start_matches('/'))
        .to_string_lossy()
        .into_owned()
}

/// 生成 SURY 仓库文件和 apt 安装步骤。**调用方必须已经得到显式
/// `repo_consent`**；这里再校验一次，避免绕过 UI 直接跑剧本。
pub fn php_multiversion_repo(os: &OsRelease, opts: &Options) -> Result<PhpRepo, String> {
    let version = opts
        .version
        .as_deref()
        .map(str::trim)
        .ok_or_else(|| "PHP 多版本需要 `version` 参数".to_string())?;
    if !valid_php_multi_version(version) {
        return Err(format!(
            "不支持的 PHP 版本 `{version}`；可选 {}",
            PHP_MULTI_VERSIONS.join(" / ")
        ));
    }
    if !opts.repo_consent {
        return Err("PHP 多版本需要添加 SURY 第三方仓库；请先阅读仓库与公钥说明并显式同意".into());
    }
    if os.family() != DistroFamily::Debian {
        return Err(format!(
            "PHP 多版本目前只为 Debian 提供 SURY 配方；{} 请使用发行版单版本，或自行配置仓库",
            os.display()
        ));
    }
    let codename = os.version_codename.trim();
    if !SURY_CODENAMES.contains(&codename) {
        return Err(format!(
            "不支持的 Debian 代号 `{codename}`；SURY 配方目前覆盖 {}",
            SURY_CODENAMES.join(" / ")
        ));
    }
    let key_path = rooted(&opts.system_root, SURY_KEY_PATH);
    let list_path = rooted(&opts.system_root, SURY_LIST_PATH);
    let list = format!(
        "# Managed by ZaoBot — removes this file stops using SURY; installed PHP packages remain.\n\
         deb [signed-by={key_path}] {SURY_REPO_URL} {codename} main\n"
    );
    Ok(PhpRepo {
        version: version.to_string(),
        key_path,
        list_path,
        key: SURY_KEY,
        list,
        repo_url: SURY_REPO_URL,
        fingerprint: SURY_KEY_FINGERPRINT,
    })
}

/// 写入 keyring 与 sources.list。拒绝覆盖同名但不是 ZaoBot 写的 sources 文件。
///
/// 路径是 ZaoBot 托管的固定文件，但写入仍按敏感宿主写处理：拒绝软链祖先/叶子，
/// 同目录临时文件 + `rename` 原子替换（写一半崩溃不会留下空 sources），
/// 打开时直接带 0644，避免 umask 造成的短窗口。
pub fn apply_php_repo(repo: &PhpRepo) -> Result<(), String> {
    let key = Path::new(&repo.key_path);
    let list = Path::new(&repo.list_path);
    if let Ok(meta) = std::fs::symlink_metadata(list) {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{} 是软链，拒绝写入；请先手工处理这个文件",
                list.display()
            ));
        }
        if meta.is_file() {
            let old = std::fs::read_to_string(list)
                .map_err(|e| format!("读取已有 apt source {}：{e}", list.display()))?;
            if !old.contains("Managed by ZaoBot") {
                return Err(format!(
                    "{} 已存在且不是 ZaoBot 生成的，拒绝覆盖；请先手工处理",
                    list.display()
                ));
            }
        }
    }
    write_repo_file(key, repo.key.as_bytes())?;
    write_repo_file(list, repo.list.as_bytes())?;
    Ok(())
}

/// 原子写一个 ZaoBot 托管的 apt 文件。软链一律拒绝。
fn write_repo_file(path: &Path, contents: &[u8]) -> Result<(), String> {
    if crate::pathsafe::symlink_ancestor_or_leaf(path) {
        return Err(format!(
            "{} 或其祖先目录是软链，拒绝写入；请先手工处理",
            path.display()
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} 没有父目录", path.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("创建目录 {}：{e}", parent.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} 没有文件名", path.display()))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{}.zaobot-tmp-{}-{nanos}",
        name.to_string_lossy(),
        std::process::id(),
    ));
    let write = || -> Result<(), String> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o644);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("创建临时文件 {}：{e}", tmp.display()))?;
        use std::io::Write;
        file.write_all(contents)
            .map_err(|e| format!("写入 {}：{e}", tmp.display()))?;
        file.sync_all()
            .map_err(|e| format!("同步 {}：{e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("替换 {}：{e}", path.display()))?;
        write_mode(path, 0o644)
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_mode(path: &Path, mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
            .map_err(|e| format!("设置权限 {}：{e}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

fn php_multiversion_recipe(os: &OsRelease, opts: &Options) -> Result<Vec<RecipeStep>, String> {
    let repo = php_multiversion_repo(os, opts)?;
    let v = repo.version;
    let mut steps = vec![
        RecipeStep {
            role: StepRole::RepoUpdate,
            program: "apt-get".into(),
            args: vec!["update".into()],
            env: vec![("DEBIAN_FRONTEND", "noninteractive")],
            note: "更新 apt 索引（加入 SURY 源后必需）".into(),
            optional: false,
            timeout_secs: 300,
            check: StepCheck::None,
        },
        package_step(
            "apt-get",
            &[&format!("php{v}-fpm"), &format!("php{v}-cli")],
            false,
            &format!("从 SURY 安装 php{v}-fpm php{v}-cli（必需）"),
        ),
    ];
    // 外层剧本步骤上限 3600s；把内层命令预算压到总和以内，避免「外层先超时、
    // 在 dpkg 事务中间杀掉进程」。主包 600s，每个扩展 300s。
    steps[1].timeout_secs = 600;
    for ext in ["mbstring", "curl", "xml", "zip", "mysql"] {
        let package = format!("php{v}-{ext}");
        let mut step = package_step(
            "apt-get",
            &[&package],
            true,
            &format!("可选扩展 {package}：单独安装，失败只警告"),
        );
        step.timeout_secs = 300;
        steps.push(step);
    }
    steps.push(RecipeStep {
        role: StepRole::StartPhpFpm,
        program: "systemctl".into(),
        args: vec!["enable".into(), "--now".into(), format!("php{v}-fpm")],
        env: Vec::new(),
        note: format!(
            "启动并设置 php{v}-fpm 开机自启（systemctl enable --now php{v}-fpm；失败只警告）"
        ),
        optional: true,
        timeout_secs: 120,
        check: StepCheck::None,
    });
    steps.push(RecipeStep {
        role: StepRole::VerifyPhp,
        program: format!("php{v}"),
        args: vec!["-v".into()],
        env: Vec::new(),
        note: format!("验证 php{v} -v"),
        optional: false,
        timeout_secs: 60,
        check: StepCheck::NonEmpty,
    });
    steps.push(RecipeStep {
        role: StepRole::SocketProbe,
        program: "ls".into(),
        args: vec!["-1".into(), "/run/php".into()],
        env: Vec::new(),
        note: "检测 /run/php 下的 FPM socket（不存在时只警告）".into(),
        optional: true,
        timeout_secs: 30,
        check: StepCheck::None,
    });
    Ok(steps)
}

/// Nginx（ADR-021 白名单里的第一项）：只来自发行版仓库，不代加第三方仓库。
///
/// 可选步骤 `systemctl enable --now nginx` 失败只警告：包已经装上，启动失败
/// 通常是宿主已有配置有错，不应把「安装」判成失败。验证 `nginx -v` 的版本与
/// 警告输出到 stderr，所以这一步只看退出码、不要求 stdout 非空；命令不可用
/// （包没装上或 PATH 里没有）仍会让整次安装失败。
fn nginx_recipe(family: DistroFamily, opts: &Options) -> Result<Vec<RecipeStep>, String> {
    if opts.version.is_some() {
        return Err("Nginx 由发行版仓库提供版本，不接受 `version` 参数".into());
    }
    let program = match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => "apt-get",
        DistroFamily::Rhel => "dnf",
        DistroFamily::Unknown => {
            return Err("未知发行版：面板拒绝自动安装运行时。".into());
        }
    };
    Ok(vec![
        package_step(
            program,
            &["nginx"],
            false,
            "从发行版仓库安装 nginx（必需；安装步骤不删除已有包）",
        ),
        RecipeStep {
            role: StepRole::ServiceStart,
            program: "systemctl".into(),
            args: vec!["enable".into(), "--now".into(), "nginx".into()],
            env: Vec::new(),
            note: "可选：启动并设置 nginx 开机自启（systemctl enable --now nginx）；\
                 配置已有错误时可能启动失败，失败只警告、不判安装失败"
                .into(),
            optional: true,
            timeout_secs: 120,
            check: StepCheck::None,
        },
        RecipeStep {
            role: StepRole::VerifyNginx,
            program: "nginx".into(),
            args: vec!["-v".into()],
            env: Vec::new(),
            note: "验证 nginx -v（版本与警告输出到 stderr，不因 stderr 判失败；命令不可用则失败）"
                .into(),
            optional: false,
            timeout_secs: 60,
            check: StepCheck::None,
        },
    ])
}

/// 卸载 Nginx：先停服务（失败只警告），再移除发行版包；**不 purge**，
/// 保留 `/etc/nginx` 配置与站点文件。只支持 Nginx——其他运行时没有删除配方。
pub fn nginx_remove_recipe(family: DistroFamily) -> Result<Vec<RecipeStep>, String> {
    let (program, packages) = match family {
        DistroFamily::Debian | DistroFamily::Ubuntu => (
            "apt-get",
            vec!["nginx", "nginx-common", "nginx-core"] as Vec<&str>,
        ),
        DistroFamily::Rhel => ("dnf", vec!["nginx"]),
        DistroFamily::Unknown => {
            return Err("未知发行版：面板拒绝执行卸载配方。".into());
        }
    };
    let mut remove_args = vec!["remove".to_string(), "-y".to_string()];
    remove_args.extend(packages.iter().map(|p| (*p).to_string()));
    let env = if program == "apt-get" {
        vec![("DEBIAN_FRONTEND", "noninteractive")]
    } else {
        Vec::new()
    };
    Ok(vec![
        RecipeStep {
            role: StepRole::ServiceStop,
            program: "systemctl".into(),
            args: vec!["stop".into(), "nginx".into()],
            env: Vec::new(),
            note: "停止 nginx（服务本来未运行则只警告）".into(),
            optional: true,
            timeout_secs: 120,
            check: StepCheck::None,
        },
        RecipeStep {
            role: StepRole::ServiceDisable,
            program: "systemctl".into(),
            args: vec!["disable".into(), "nginx".into()],
            env: Vec::new(),
            note: "取消 nginx 开机自启（本来未启用则只警告）".into(),
            optional: true,
            timeout_secs: 120,
            check: StepCheck::None,
        },
        RecipeStep {
            role: StepRole::Remove,
            program: program.into(),
            args: remove_args,
            env,
            note: format!(
                "移除包 {}；不执行 purge，保留 /etc/nginx 配置与站点文件",
                packages.join(" ")
            ),
            optional: false,
            timeout_secs: 900,
            check: StepCheck::None,
        },
    ])
}

fn node_recipe(opts: &Options) -> Result<Vec<RecipeStep>, String> {
    if opts.os != "linux" {
        return Err(format!(
            "Node 托管只支持 Linux（官方 linux-x64 tarball），当前系统 `{}`",
            opts.os
        ));
    }
    if opts.arch != "x86_64" {
        return Err(format!(
            "Node 官方 tarball 只提供 linux-x64；当前架构 `{}` 不受支持",
            opts.arch
        ));
    }
    let raw = opts
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "Node 需要 `version`（固定清单：{}）",
                node_versions().join(" / ")
            )
        })?;
    let release = node_release(raw).ok_or_else(|| {
        format!(
            "Node 版本 `{raw}` 不在固定清单里（可选：{}）；面板不从远端解析版本",
            node_versions().join(" / ")
        )
    })?;
    let data_dir = validate_data_dir(&opts.data_dir)?;
    let dir = node_dir(&data_dir, release.version);
    let dir_s = dir.to_string_lossy().into_owned();
    let archive = format!("{dir_s}/{}", node_archive_name(release.version));

    Ok(vec![
        RecipeStep {
            role: StepRole::Mkdir,
            program: "mkdir".into(),
            args: vec!["-p".into(), dir_s.clone()],
            env: Vec::new(),
            note: format!("创建托管目录 {dir_s}"),
            optional: false,
            timeout_secs: 30,
            check: StepCheck::None,
        },
        RecipeStep {
            role: StepRole::Download,
            program: "curl".into(),
            args: vec![
                "--fail".into(),
                "--location".into(),
                "--proto".into(),
                "=https".into(),
                "--output".into(),
                archive.clone(),
                release.url.into(),
            ],
            env: Vec::new(),
            note: format!(
                "下载 Node 官方 tarball v{}：{}（sha256 {}）",
                release.version, release.url, release.sha256
            ),
            optional: false,
            timeout_secs: 600,
            check: StepCheck::None,
        },
        RecipeStep {
            role: StepRole::Checksum,
            program: "sha256sum".into(),
            args: vec![archive.clone()],
            env: Vec::new(),
            note: format!(
                "校验 sha256（期望 {}，来源 Node 官方 SHASUMS256.txt）",
                release.sha256
            ),
            optional: false,
            timeout_secs: 120,
            check: StepCheck::Sha256(release.sha256),
        },
        RecipeStep {
            role: StepRole::Extract,
            program: "tar".into(),
            args: vec![
                "-xJf".into(),
                archive,
                "--strip-components=1".into(),
                "-C".into(),
                dir_s.clone(),
            ],
            env: Vec::new(),
            note: format!("解包到 {dir_s}（不写 /usr/local）"),
            optional: false,
            timeout_secs: 300,
            check: StepCheck::None,
        },
        RecipeStep {
            role: StepRole::VerifyNode,
            program: format!("{dir_s}/bin/node"),
            args: vec!["--version".into()],
            env: Vec::new(),
            note: format!("验证 {dir_s}/bin/node --version"),
            optional: false,
            timeout_secs: 60,
            check: StepCheck::NonEmpty,
        },
    ])
}

pub fn node_release(version: &str) -> Option<&'static NodeRelease> {
    let v = version.trim().trim_start_matches('v');
    NODE_RELEASES.iter().find(|r| r.version == v)
}

pub fn node_versions() -> Vec<String> {
    NODE_RELEASES
        .iter()
        .map(|r| r.version.to_string())
        .collect()
}

pub fn node_archive_name(version: &str) -> String {
    format!("node-v{version}-linux-x64.tar.xz")
}

pub fn node_dir(data_dir: &Path, version: &str) -> PathBuf {
    data_dir.join("runtimes").join("node").join(version)
}

/// `data_dir` 的写入边界。动作直接写 `<data_dir>/runtimes/node/**`，
/// 而 `guard::written_paths` 没有登记这个动作（本任务的可改文件不含 guard.rs），
/// 所以这里自己拒绝明显的宿主目录与相对/穿越路径。
pub fn validate_data_dir(raw: &str) -> Result<PathBuf, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("缺少 `data_dir`：Node 托管目录需要面板数据目录".into());
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("`data_dir` 必须是绝对路径，收到 `{raw}`"));
    }
    if raw.contains('\0') || path.components().any(|c| c == Component::ParentDir) {
        return Err(format!("`data_dir` 含 `..` 或 NUL，拒绝写入：`{raw}`"));
    }
    if path == Path::new("/") {
        return Err("`data_dir` 不能是根目录".into());
    }
    const FORBIDDEN: &[&str] = &[
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/lib",
        "/lib64",
        "/var/lib/docker",
        "/root",
    ];
    if let Some(root) = FORBIDDEN.iter().find(|root| path.starts_with(*root)) {
        return Err(format!(
            "`data_dir` 落在宿主目录 {root} 下，拒绝把运行时写进系统目录：`{raw}`"
        ));
    }
    Ok(path.to_path_buf())
}

/// 预演用的「将新增/可选包」清单。
pub fn planned_packages(steps: &[RecipeStep]) -> (Vec<String>, Vec<String>) {
    let mut required = Vec::new();
    let mut optional = Vec::new();
    for step in steps {
        for package in step.packages() {
            if step.optional {
                optional.push(package);
            } else {
                required.push(package);
            }
        }
    }
    required.sort();
    required.dedup();
    optional.sort();
    optional.dedup();
    (required, optional)
}

/// 步骤成功后的断言。`Err` 必须让这一步失败（不能「返回 ok=false」了事）。
pub fn verify_output(step: &RecipeStep, out: &CmdOutput) -> Result<(), String> {
    match step.check {
        StepCheck::None => Ok(()),
        StepCheck::NonEmpty => {
            if out.stdout.trim().is_empty() {
                Err("命令成功但输出为空".into())
            } else {
                Ok(())
            }
        }
        StepCheck::Sha256(expected) => {
            let got = out.stdout.split_whitespace().next().unwrap_or("");
            if got.eq_ignore_ascii_case(expected) {
                Ok(())
            } else {
                Err(format!(
                    "sha256 不匹配：期望 {expected}，实际 {}",
                    if got.is_empty() { "<空>" } else { got }
                ))
            }
        }
    }
}

// ---------------- 可安装性（接口与预演共用） ----------------

#[derive(Debug, Clone, Serialize)]
pub struct MultiVersion {
    pub supported: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Installable {
    pub supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub versions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_version: Option<String>,
    pub playbook: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_version: Option<MultiVersion>,
    pub notes: Vec<String>,
}

fn unknown_reason(os: &OsRelease) -> Option<String> {
    Some(format!(
        "未知发行版「{}」：面板拒绝自动安装运行时。",
        os.display()
    ))
}

pub fn installable(os: &OsRelease, runtime: Runtime) -> Installable {
    let family = os.family();
    match runtime {
        Runtime::Docker => {
            let (supported, reason, notes) = match family {
                DistroFamily::Debian | DistroFamily::Ubuntu => (
                    true,
                    None,
                    vec![
                        "使用发行版仓库安装 docker.io（Debian 13 起 CLI 已拆分，会同时安装 docker-cli）；compose 包名随发行版不同，装不上时只警告并提示 docker compose 不可用。"
                            .to_string(),
                        "不写 daemon.json，不添加第三方仓库。".to_string(),
                    ],
                ),
                DistroFamily::Rhel => (
                    false,
                    Some(
                        "RHEL 系需要按 Docker 官方文档自行添加仓库；面板不代加仓库、不执行远程脚本。可改用发行版自带的 podman（面板不管理）。"
                            .to_string(),
                    ),
                    Vec::new(),
                ),
                DistroFamily::Unknown => (false, unknown_reason(os), Vec::new()),
            };
            Installable {
                supported,
                reason,
                versions: Vec::new(),
                default_version: None,
                playbook: Runtime::Docker.playbook(),
                multi_version: None,
                notes,
            }
        }
        Runtime::Php => {
            let (supported, reason) = match family {
                DistroFamily::Unknown => (false, unknown_reason(os)),
                _ => (true, None),
            };
            let multi_supported = family == DistroFamily::Debian
                && SURY_CODENAMES.contains(&os.version_codename.as_str());
            let multi_note = if multi_supported {
                format!(
                    "Debian SURY：可选 {}；面板内置公钥 {}，需要显式同意。只装指定版本，不主动升级已有 PHP；安装包的 alternatives 可能改变 /usr/bin/php 的默认指向。已添加 SURY 后，单版本选项按当前 apt 源解析，需要固定版本请直接选 8.x。",
                    PHP_MULTI_VERSIONS.join(" / "),
                    SURY_KEY_FINGERPRINT
                )
            } else {
                format!(
                    "PHP 多版本只支持 Debian（{} / {}）；{}\
                     可继续安装发行版单版本。",
                    SURY_CODENAMES.join(" / "),
                    if os.version_codename.is_empty() {
                        "未识别代号"
                    } else {
                        &os.version_codename
                    },
                    if family == DistroFamily::Ubuntu {
                        "Ubuntu 需要 PPA，本版不代加第三方仓库。"
                    } else {
                        ""
                    }
                )
            };
            Installable {
                supported,
                reason,
                versions: if multi_supported {
                    php_multi_versions()
                } else {
                    Vec::new()
                },
                default_version: multi_supported.then(|| PHP_MULTI_DEFAULT_VERSION.to_string()),
                playbook: Runtime::Php.playbook(),
                multi_version: Some(MultiVersion {
                    supported: multi_supported,
                    note: multi_note,
                }),
                notes: vec![
                    "留空版本 = 发行版单版本 + 常用扩展；可选扩展逐个安装，失败只警告（不中止）。"
                        .to_string(),
                    "多版本安装会写入 ZaoBot 托管的 SURY keyring/sources 文件；仓库文件保留，便于失败后重试。"
                        .to_string(),
                ],
            }
        }
        Runtime::Node => {
            let arch_ok = cfg!(target_arch = "x86_64");
            let supported = family != DistroFamily::Unknown && arch_ok;
            let reason = if family == DistroFamily::Unknown {
                unknown_reason(os)
            } else if !arch_ok {
                Some(format!(
                    "Node 官方 tarball 只提供 linux-x64；当前架构 `{}` 不受支持。",
                    std::env::consts::ARCH
                ))
            } else {
                None
            };
            Installable {
                supported,
                reason,
                versions: node_versions(),
                default_version: Some(NODE_DEFAULT_VERSION.to_string()),
                playbook: Runtime::Node.playbook(),
                multi_version: None,
                notes: vec![
                    "Node 官方 tarball 解包到 <data_dir>/runtimes/node/<version>；不写 /usr/local，不执行 nvm 安装脚本。"
                        .to_string(),
                    "版本清单固定并随代码提交；安装前用官方 SHASUMS256.txt 的 sha256 校验。"
                        .to_string(),
                ],
            }
        }
        Runtime::Nginx => {
            let (supported, reason) = match family {
                DistroFamily::Debian | DistroFamily::Ubuntu | DistroFamily::Rhel => (true, None),
                DistroFamily::Unknown => (false, unknown_reason(os)),
            };
            Installable {
                supported,
                reason,
                versions: Vec::new(),
                default_version: None,
                playbook: Runtime::Nginx.playbook(),
                multi_version: None,
                notes: vec![
                    "安装只来自发行版仓库（Debian/Ubuntu 用 apt-get，RHEL 系用 dnf）；不执行远程脚本、不添加第三方仓库。"
                        .to_string(),
                    "可选启动服务：安装后执行 systemctl enable --now nginx；已有配置有错误时可能启动失败，只警告、不判安装失败。"
                        .to_string(),
                    "安装配方不删除、不升级已有包；卸载请用 Nginx 管理里的「卸载 Nginx」，会停止服务并移除包，保留 /etc/nginx 配置与站点文件。"
                        .to_string(),
                ],
            }
        }
    }
}

// ---------------- 只读状态探测 ----------------

#[derive(Debug, Clone, Default, Serialize)]
pub struct DockerStatus {
    pub installed: bool,
    pub client_version: Option<String>,
    pub server_version: Option<String>,
    pub daemon_running: bool,
    pub compose_available: bool,
    pub compose_version: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PhpVersionStatus {
    pub version: String,
    pub fpm_unit: String,
    pub fpm_state: String,
    pub fpm_running: bool,
    pub sockets: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PhpStatus {
    pub installed: bool,
    pub cli_version: Option<String>,
    pub fpm_version: Option<String>,
    pub versions: Vec<PhpVersionStatus>,
    pub socket_dir: Option<String>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NodeManaged {
    pub version: String,
    pub dir: String,
    pub bin_present: bool,
    pub archive_present: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NodeStatus {
    pub installed: bool,
    pub root: String,
    pub versions: Vec<NodeManaged>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct NginxStatus {
    pub installed: bool,
    pub version: Option<String>,
    pub running: bool,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct StatusReport {
    pub docker: DockerStatus,
    pub php: PhpStatus,
    pub node: NodeStatus,
    pub nginx: NginxStatus,
}

/// 四个状态都走同一条只读路径；任何一项探测失败只写 note，不返回 Err，
/// 这样非 root 下接口仍是 200 + 空状态 + hint。
pub async fn probe_status(runner: &Arc<dyn CommandRunner>, data_dir: &str) -> StatusReport {
    StatusReport {
        docker: probe_docker(runner).await,
        php: probe_php(runner).await,
        node: probe_node(data_dir),
        nginx: probe_nginx(runner).await,
    }
}

pub async fn probe_docker(runner: &Arc<dyn CommandRunner>) -> DockerStatus {
    let mut client_version = None;
    let mut server_version = None;
    let mut daemon_running = false;
    let mut compose_available = false;
    let mut compose_version = None;
    let mut notes = Vec::new();

    match run_capture(runner, "docker", &["--version"], 5).await {
        Ok(out) if out.success() => {
            let line = first_line(&out.stdout);
            client_version = Some(docker_client_version(&line));
        }
        Ok(out) => notes.push(format!("docker --version 失败：{}", output_line(&out))),
        Err(e) => notes.push(format!(
            "未检测到 Docker 客户端（未安装，或当前用户的 PATH 中没有 docker）：{e}"
        )),
    }

    match run_capture(
        runner,
        "docker",
        &["version", "--format", "{{.Server.Version}}"],
        5,
    )
    .await
    {
        Ok(out) if out.success() && !out.stdout.trim().is_empty() => {
            daemon_running = true;
            server_version = Some(first_line(&out.stdout));
        }
        Ok(out) if out.success() => {
            notes.push("docker version 返回空：daemon 可能尚未就绪".into());
        }
        Ok(out) => notes.push(format!(
            "Docker daemon 不可用（未启动、当前用户无权限，或 socket 不可访问）：{}",
            output_line(&out)
        )),
        Err(e) => notes.push(format!("无法查询 Docker daemon：{e}")),
    }

    match run_capture(runner, "docker", &["compose", "version", "--short"], 5).await {
        Ok(out) if out.success() => {
            compose_available = true;
            compose_version = Some(first_line(&out.stdout));
        }
        Ok(out) => notes.push(format!(
            "docker compose 不可用：{}（发行版仓库可能没有 docker-compose-plugin）",
            output_line(&out)
        )),
        Err(e) => notes.push(format!("docker compose 不可用：{e}")),
    }

    let installed = client_version.is_some() || server_version.is_some();
    DockerStatus {
        installed,
        client_version,
        server_version,
        daemon_running,
        compose_available,
        compose_version,
        notes,
    }
}

pub async fn probe_php(runner: &Arc<dyn CommandRunner>) -> PhpStatus {
    let mut cli_version = None;
    let mut fpm_version = None;
    let mut versions: Vec<String> = Vec::new();
    let mut notes = Vec::new();

    match run_capture(runner, "php", &["-v"], 5).await {
        Ok(out) if out.success() => cli_version = Some(first_line(&out.stdout)),
        Ok(out) => notes.push(format!("php -v 失败：{}", output_line(&out))),
        Err(e) => notes.push(format!("未检测到 PHP CLI：{e}")),
    }
    match run_capture(runner, "php-fpm", &["-v"], 5).await {
        Ok(out) if out.success() => {
            let text = if out.stdout.trim().is_empty() {
                &out.stderr
            } else {
                &out.stdout
            };
            fpm_version = Some(first_line(text))
        }
        Ok(out) => notes.push(format!("php-fpm -v 失败：{}", output_line(&out))),
        Err(e) => notes.push(format!("未检测到 php-fpm：{e}")),
    }

    match run_capture(runner, "ls", &["-1", "/etc/php"], 5).await {
        Ok(out) if out.success() => {
            for line in out.stdout.lines() {
                let line = line.trim();
                if is_php_version(line) {
                    versions.push(line.to_string());
                }
            }
        }
        Ok(out) => notes.push(format!("读不到 /etc/php：{}", output_line(&out))),
        Err(e) => notes.push(format!("读不到 /etc/php：{e}")),
    }
    versions.sort();
    versions.dedup();

    // RHEL 用 /etc/php.d，没有 /etc/php/<版本>。CLI 版本已知时补一条
    // 合成项，单元名按发行版布局 `php-fpm`；状态未知就如实写 unknown。
    let mut synthetic = false;
    if versions.is_empty()
        && let Some(version) = cli_version.as_deref().and_then(php_major_minor)
    {
        versions.push(version);
        synthetic = true;
    }

    let mut sockets_by_dir: Vec<(String, Vec<String>)> = Vec::new();
    for dir in ["/run/php", "/run/php-fpm"] {
        if let Ok(out) = run_capture(runner, "ls", &["-1", dir], 5).await
            && out.success()
        {
            let sockets: Vec<String> = out
                .stdout
                .lines()
                .map(str::trim)
                .filter(|line| line.ends_with(".sock"))
                .map(str::to_string)
                .collect();
            if !sockets.is_empty() {
                sockets_by_dir.push((dir.to_string(), sockets));
            }
        }
    }

    let mut rows = Vec::with_capacity(versions.len());
    for version in versions {
        let unit = if synthetic {
            "php-fpm".to_string()
        } else {
            format!("php{version}-fpm")
        };
        let (fpm_state, fpm_running) =
            match run_capture(runner, "systemctl", &["is-active", unit.as_str()], 5).await {
                Ok(out) => {
                    let state = out.stdout.trim().to_string();
                    if state.is_empty() {
                        ("unknown".to_string(), false)
                    } else {
                        let running = state == "active";
                        (state, running)
                    }
                }
                Err(e) => {
                    notes.push(format!("无法查询 {unit} 状态：{e}"));
                    ("unknown".to_string(), false)
                }
            };
        let sockets: Vec<String> = sockets_by_dir
            .iter()
            .flat_map(|(_, found)| found.iter())
            .filter(|sock| sock_matches(&unit, sock))
            .cloned()
            .collect();
        rows.push(PhpVersionStatus {
            version,
            fpm_unit: unit,
            fpm_state,
            fpm_running,
            sockets,
        });
    }

    let socket_dir = sockets_by_dir.first().map(|(dir, _)| dir.clone());
    if rows.is_empty() {
        notes.push(
            "未发现 PHP-FPM 版本目录：可能未安装 PHP-FPM，或当前用户读不到 /etc/php。".to_string(),
        );
    }
    let installed = cli_version.is_some() || fpm_version.is_some() || !rows.is_empty();
    PhpStatus {
        installed,
        cli_version,
        fpm_version,
        versions: rows,
        socket_dir,
        notes,
    }
}

/// Nginx 只读探测：`nginx -v`（版本/警告在 stderr）与 `systemctl is-active nginx`。
/// 非 root、未安装、systemctl 不可用都只写 note，不返回 Err。
pub async fn probe_nginx(runner: &Arc<dyn CommandRunner>) -> NginxStatus {
    let mut installed = false;
    let mut version = None;
    let mut running = false;
    let mut notes = Vec::new();

    match run_capture(runner, "nginx", &["-v"], 5).await {
        Ok(out) if out.success() => {
            installed = true;
            let text = if out.stderr.trim().is_empty() {
                &out.stdout
            } else {
                &out.stderr
            };
            version = parse_nginx_version(text);
            if version.is_none() {
                let line = first_line(text);
                notes.push(if line.is_empty() {
                    "nginx -v 成功但输出为空，版本未知".to_string()
                } else {
                    format!("nginx -v 输出无法解析版本：{line}")
                });
            }
        }
        Ok(out) => notes.push(format!(
            "nginx -v 失败（可能未安装）：{}",
            output_line(&out)
        )),
        Err(e) => notes.push(format!("未检测到 nginx：{e}")),
    }

    match run_capture(runner, "systemctl", &["is-active", "nginx"], 5).await {
        Ok(out) => {
            let state = first_line(&out.stdout);
            if state.is_empty() {
                notes.push(format!(
                    "systemctl is-active nginx 失败：{}",
                    output_line(&out)
                ));
            } else {
                running = state == "active";
                if !running {
                    notes.push(format!("nginx 服务状态：{state}"));
                }
            }
        }
        Err(e) => notes.push(format!("无法查询 nginx 服务状态：{e}")),
    }

    NginxStatus {
        installed,
        version,
        running,
        notes,
    }
}

/// 从 `nginx -v` 的 stderr 文本里解析 `nginx/1.24.0` 形式的版本号。
/// 不解析版本就返回 None，由调用方如实写「版本未知」。
pub fn parse_nginx_version(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let token = token.trim_matches(|c: char| matches!(c, '(' | ')' | ',' | ';'));
        if let Some(rest) = token.strip_prefix("nginx/") {
            let version: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            let version = version.trim_end_matches('.').to_string();
            if !version.is_empty() {
                return Some(version);
            }
        }
    }
    None
}

pub fn probe_node(data_dir: &str) -> NodeStatus {
    let mut notes = Vec::new();
    let raw = data_dir.trim();
    if raw.is_empty() {
        return NodeStatus {
            installed: false,
            root: String::new(),
            versions: Vec::new(),
            notes: vec!["缺少 data_dir：无法读取 Node 托管目录".into()],
        };
    }
    let data_dir = match validate_data_dir(raw) {
        Ok(dir) => dir,
        Err(e) => {
            return NodeStatus {
                installed: false,
                root: format!("{raw}/runtimes/node"),
                versions: Vec::new(),
                notes: vec![e],
            };
        }
    };
    let root = data_dir.join("runtimes").join("node");
    let root_display = root.to_string_lossy().into_owned();
    if !root.is_dir() {
        notes.push(format!("尚未托管任何 Node 版本（{root_display} 不存在）"));
        return NodeStatus {
            installed: false,
            root: root_display,
            versions: Vec::new(),
            notes,
        };
    }

    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(e) => {
            let note = format!("读不到 {root_display}：{e}");
            return NodeStatus {
                installed: false,
                root: root_display,
                versions: Vec::new(),
                notes: vec![note],
            };
        }
    };
    let mut found: BTreeSet<String> = BTreeSet::new();
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if node_release(&name).is_some() {
            found.insert(name);
        } else {
            notes.push(format!(
                "忽略不符合固定版本清单的目录：{root_display}/{name}"
            ));
        }
    }

    let mut managed = Vec::new();
    for release in NODE_RELEASES {
        if !found.remove(release.version) {
            continue;
        }
        let dir = node_dir(&data_dir, release.version);
        let dir_display = dir.to_string_lossy().into_owned();
        let bin_present = dir.join("bin").join("node").is_file();
        let archive_present = dir.join(node_archive_name(release.version)).is_file();
        managed.push(NodeManaged {
            version: release.version.to_string(),
            dir: dir_display,
            bin_present,
            archive_present,
        });
    }
    if managed.is_empty() {
        notes.push(format!("{root_display} 下没有固定清单里的托管版本"));
    }
    let installed = managed.iter().any(|m| m.bin_present);
    NodeStatus {
        installed,
        root: root_display,
        versions: managed,
        notes,
    }
}

fn is_php_version(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        && raw.contains('.')
}

fn php_major_minor(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let token = token.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')'));
        let parts: Vec<&str> = token.split('.').collect();
        if parts.len() >= 2
            && parts
                .iter()
                .take(2)
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
        {
            return Some(format!("{}.{}", parts[0], parts[1]));
        }
    }
    None
}

fn sock_matches(unit: &str, sock: &str) -> bool {
    sock == format!("{unit}.sock") || sock.starts_with(&format!("{unit}."))
}

fn docker_client_version(line: &str) -> String {
    let mut words = line.split_whitespace();
    while let Some(word) = words.next() {
        if word == "version" {
            return words
                .next()
                .unwrap_or(line)
                .trim_end_matches(',')
                .to_string();
        }
    }
    line.trim().to_string()
}

async fn run_capture(
    runner: &Arc<dyn CommandRunner>,
    program: &str,
    args: &[&str],
    timeout_secs: u64,
) -> Result<CmdOutput, String> {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    runner
        .run(program, &args, Duration::from_secs(timeout_secs))
        .await
        .map_err(|e| e.to_string())
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

fn output_line(out: &CmdOutput) -> String {
    let text = if out.stderr.trim().is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    let line = first_line(text);
    if line.is_empty() {
        format!("退出码 {}", out.code)
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_tools::MockRunner;

    fn os(id: &str, version: &str, id_like: &str) -> OsRelease {
        OsRelease::parse(&format!(
            "ID={id}\nVERSION_ID=\"{version}\"\nID_LIKE=\"{id_like}\"\nPRETTY_NAME=\"{id} {version}\"\n"
        ))
    }

    fn opts(data_dir: &str, version: Option<&str>) -> Options {
        Options {
            version: version.map(str::to_string),
            data_dir: data_dir.to_string(),
            os: "linux".into(),
            arch: "x86_64".into(),
            system_root: "/".into(),
            repo_consent: false,
        }
    }

    fn debian_codename(version: &str, codename: &str) -> OsRelease {
        OsRelease::parse(&format!(
            "ID=debian\nVERSION_ID=\"{version}\"\nVERSION_CODENAME={codename}\nPRETTY_NAME=\"Debian GNU/Linux {version}\"\n"
        ))
    }

    fn must_recipe(os: &OsRelease, runtime: Runtime, opts: &Options) -> Vec<RecipeStep> {
        recipe(os, runtime, opts).expect("配方应当生成")
    }

    fn commands(steps: &[RecipeStep]) -> Vec<String> {
        steps.iter().map(RecipeStep::command).collect()
    }

    // ---------------- PHP 扩展目录（ADR-043） ----------------

    #[test]
    fn php_extension_catalog_is_fixed_and_lookup_is_exact() {
        let ids: Vec<&str> = PHP_EXTENSION_CATALOG.iter().map(|spec| spec.id).collect();
        assert_eq!(
            ids,
            vec![
                "bcmath", "curl", "gd", "intl", "mbstring", "mysql", "opcache", "soap", "xml",
                "zip"
            ]
        );
        for spec in PHP_EXTENSION_CATALOG {
            assert_eq!(spec.package, spec.id, "{} 的包后缀必须等于 id", spec.id);
            assert!(!spec.label.trim().is_empty(), "{} 缺 label", spec.id);
            assert!(!spec.modules.is_empty(), "{} 缺 modules", spec.id);
            assert!(!spec.probes.is_empty(), "{} 缺 probes", spec.id);
            assert_eq!(php_extension_spec(spec.id).map(|s| s.id), Some(spec.id));
        }

        assert_eq!(
            php_extension_spec("mysql").unwrap().modules,
            &["mysqli", "pdo_mysql"]
        );
        assert_eq!(
            php_extension_spec("mysql").unwrap().probes,
            &["mysqli", "pdo_mysql"]
        );
        assert_eq!(
            php_extension_spec("xml").unwrap().modules,
            &["dom", "simplexml", "xml", "xmlreader", "xmlwriter"]
        );
        assert_eq!(
            php_extension_spec("xml").unwrap().probes,
            &["dom", "simplexml", "xmlreader", "xmlwriter", "xml"]
        );
        assert_eq!(
            php_extension_spec("opcache").unwrap().probes,
            &["Zend OPcache"]
        );

        // 只认目录 id：包名、模块名、大小写变体、带空格都不算。
        for bad in [
            "php8.2-bcmath",
            "mysqli",
            "Zend OPcache",
            "BCMath",
            " bcmath",
            "bcmath ",
            "",
        ] {
            assert!(
                php_extension_spec(bad).is_none(),
                "`{bad}` 不该被当成目录 id"
            );
        }
    }

    #[test]
    fn php_extension_loaded_matches_probes_case_insensitively() {
        let bcmath = php_extension_spec("bcmath").unwrap();
        let output = "[PHP Modules]\nCore\nBCMath\n\n[Zend Modules]\nZend OPcache\n";
        assert!(php_extension_loaded(bcmath, output), "大小写不敏感");
        assert!(!php_extension_loaded(bcmath, "[PHP Modules]\nCore\n"));
        assert!(!php_extension_loaded(bcmath, ""), "空输出不算加载");

        let opcache = php_extension_spec("opcache").unwrap();
        assert!(php_extension_loaded(
            opcache,
            "[Zend Modules]\nzend opcache\n"
        ));
        assert!(!php_extension_loaded(opcache, "[PHP Modules]\nopcache\n"));

        let mysql = php_extension_spec("mysql").unwrap();
        assert!(php_extension_loaded(mysql, "[PHP Modules]\nmysqli\n"));
        assert!(php_extension_loaded(mysql, "[PHP Modules]\npdo_mysql\n"));
        assert!(!php_extension_loaded(mysql, "[PHP Modules]\nmysql\n"));

        let xml = php_extension_spec("xml").unwrap();
        for probe in ["dom", "simplexml", "xml", "xmlreader", "xmlwriter"] {
            assert!(
                php_extension_loaded(xml, &format!("[PHP Modules]\n{probe}\n")),
                "{probe} 应算已加载"
            );
        }

        // 段标题本身不能被当成模块名。
        assert!(!php_extension_loaded(bcmath, "[bcmath]\n"));
    }

    // ---------------- 发行版映射 ----------------

    #[test]
    fn os_release_maps_the_supported_families() {
        let debian = os("debian", "12", "");
        assert_eq!(debian.family(), DistroFamily::Debian);
        assert_eq!(debian.version_id, "12");
        assert_eq!(debian.pretty_name, "debian 12");

        let debian13 = os("debian", "13", "");
        assert_eq!(debian13.family(), DistroFamily::Debian);

        let ubuntu = os("ubuntu", "24.04", "debian");
        assert_eq!(ubuntu.family(), DistroFamily::Ubuntu);
        let ubuntu2204 = os("ubuntu", "22.04", "debian");
        assert_eq!(ubuntu2204.family(), DistroFamily::Ubuntu);

        let rocky = os("rocky", "9", "rhel centos fedora");
        assert_eq!(rocky.family(), DistroFamily::Rhel);

        let mint = os("linuxmint", "22", "ubuntu debian");
        assert_eq!(mint.family(), DistroFamily::Ubuntu, "派生版按 ID_LIKE 归类");

        let alpine = os("alpine", "3.20", "");
        assert_eq!(alpine.family(), DistroFamily::Unknown);
    }

    #[test]
    fn os_release_parser_handles_quotes_comments_and_missing_fields() {
        let parsed = OsRelease::parse(
            "# 注释\nID='debian'\nVERSION_ID=12\nPRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\nID_LIKE='debian'\n",
        );
        assert_eq!(parsed.id, "debian");
        assert_eq!(parsed.version_id, "12");
        assert_eq!(parsed.pretty_name, "Debian GNU/Linux 12 (bookworm)");
        assert_eq!(parsed.id_like, vec!["debian"]);

        let missing = OsRelease::parse("NOISE=1\n");
        assert_eq!(missing.family(), DistroFamily::Unknown);
        assert_eq!(missing.display(), "unknown");
    }

    // ---------------- Docker ----------------

    #[test]
    fn docker_recipe_accounts_for_split_cli_and_compose_package_names() {
        for (id, version, install, compose) in [
            (
                "debian",
                "12",
                "apt-get install -y --no-install-recommends docker.io",
                "docker-compose-plugin",
            ),
            (
                "debian",
                "13",
                "apt-get install -y --no-install-recommends docker.io docker-cli",
                "docker-compose",
            ),
            (
                "ubuntu",
                "22.04",
                "apt-get install -y --no-install-recommends docker.io",
                "docker-compose-plugin",
            ),
            (
                "ubuntu",
                "24.04",
                "apt-get install -y --no-install-recommends docker.io",
                "docker-compose-v2",
            ),
        ] {
            let steps = must_recipe(&os(id, version, ""), Runtime::Docker, &opts("", None));
            let expected = vec![
                install.to_string(),
                format!("apt-get install -y --no-install-recommends {compose}"),
                "docker version --format {{.Server.Version}}".to_string(),
                "docker compose version --short".to_string(),
            ];
            assert_eq!(commands(&steps), expected, "{id} {version}");
            assert_eq!(steps[0].env, vec![("DEBIAN_FRONTEND", "noninteractive")]);
            assert!(!steps[0].optional);
            assert!(steps[1].optional, "compose 插件缺失只能警告");
            assert_eq!(steps[2].check, StepCheck::NonEmpty);
            assert!(!steps.iter().any(|s| s.command().contains("daemon.json")));
        }
    }

    #[test]
    fn docker_on_rhel_is_rejected_with_the_official_repo_hint() {
        let err = recipe(
            &os("rocky", "9", "rhel centos fedora"),
            Runtime::Docker,
            &opts("", None),
        )
        .unwrap_err();
        assert!(err.contains("Docker 官方文档"), "{err}");
        assert!(err.contains("不代加仓库"), "{err}");
        assert!(!err.contains("dnf install"), "{err}");
    }

    #[test]
    fn docker_recipe_rejects_unknown_distro_and_version_param() {
        let err = recipe(&os("alpine", "3.20", ""), Runtime::Docker, &opts("", None)).unwrap_err();
        assert!(err.contains("未知发行版"), "{err}");

        let err = recipe(
            &os("debian", "12", ""),
            Runtime::Docker,
            &opts("", Some("27.0.0")),
        )
        .unwrap_err();
        assert!(err.contains("不接受 `version`"), "{err}");
    }

    // ---------------- PHP ----------------

    #[test]
    fn php_recipe_installs_distro_single_version_with_optional_extensions() {
        let steps = must_recipe(&os("debian", "12", ""), Runtime::Php, &opts("", None));
        let commands = commands(&steps);
        assert_eq!(
            commands[0],
            "apt-get install -y --no-install-recommends php-fpm php-cli"
        );
        for ext in [
            "php-mbstring",
            "php-curl",
            "php-xml",
            "php-zip",
            "php-mysql",
        ] {
            assert!(
                commands
                    .iter()
                    .any(|c| c == &format!("apt-get install -y --no-install-recommends {ext}")),
                "缺可选扩展 {ext}：{commands:?}"
            );
        }
        assert_eq!(commands[6], "php -v");
        assert_eq!(commands[7], "php-fpm -v");
        assert_eq!(commands[8], "ls -1 /run/php");
        let optional = steps.iter().filter(|s| s.optional).count();
        assert_eq!(optional, 7, "5 个可选扩展 + FPM 版本探测 + socket 探测");
        assert_eq!(steps[0].packages(), vec!["php-fpm", "php-cli"]);
    }

    #[test]
    fn php_multiversion_repo_files_are_pinned_and_write_under_system_root() {
        let os = debian_codename("12", "bookworm");
        let root = std::env::temp_dir().join(format!(
            "zaobot-sury-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let mut o = opts("", Some("8.3"));
        o.repo_consent = true;
        o.system_root = root.to_string_lossy().into_owned();
        let repo = php_multiversion_repo(&os, &o).unwrap();
        apply_php_repo(&repo).unwrap();
        let key_path = PathBuf::from(&repo.key_path);
        let list_path = PathBuf::from(&repo.list_path);
        assert!(key_path.is_file());
        assert!(list_path.is_file());
        assert!(
            std::fs::read_to_string(&key_path)
                .unwrap()
                .contains("BEGIN PGP PUBLIC KEY BLOCK")
        );
        let list = std::fs::read_to_string(&list_path).unwrap();
        assert!(list.contains("bookworm main"));
        assert!(!list.contains(SURY_KEY_FINGERPRINT), "sources 不应写指纹");
        assert!(list.contains(&repo.key_path));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
                0o644
            );
        }

        // 非 ZaoBot 写的同名 source 文件绝不覆盖。
        std::fs::write(&list_path, "deb https://evil.example/ whatever main\n").unwrap();
        let err = apply_php_repo(&repo).unwrap_err();
        assert!(err.contains("拒绝覆盖"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn embedded_sury_key_is_a_public_key_block_not_an_armored_file() {
        assert!(SURY_KEY.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"));
        assert!(SURY_KEY.len() > 1000, "公钥内容过短");
        assert!(SURY_KEY.contains("\n\n"), "缺少 armor 头与正文分隔");
        assert!(
            SURY_KEY
                .trim_end()
                .ends_with("-----END PGP PUBLIC KEY BLOCK-----")
        );
        assert!(
            !SURY_KEY.contains("ARMORED FILE"),
            "必须导出公钥块，不能把文件本身做成 ASCII armor"
        );
    }

    #[test]
    fn php_recipe_uses_dnf_and_mysqlnd_on_rhel() {
        let steps = must_recipe(
            &os("rocky", "9", "rhel centos fedora"),
            Runtime::Php,
            &opts("", None),
        );
        let commands = commands(&steps);
        assert_eq!(commands[0], "dnf install -y php-fpm php-cli");
        assert!(commands.iter().any(|c| c == "dnf install -y php-mysqlnd"));
        assert!(!commands[0].contains("--no-install-recommends"));
        assert_eq!(
            commands.last().map(String::as_str),
            Some("ls -1 /run/php-fpm")
        );
    }

    #[test]
    fn php_recipe_rejects_version_without_consent_and_unknown_distro() {
        let err = recipe(
            &debian_codename("12", "bookworm"),
            Runtime::Php,
            &opts("", Some("8.2")),
        )
        .unwrap_err();
        assert!(
            err.contains("显式同意") || err.contains("repo_consent"),
            "{err}"
        );

        let err = recipe(&os("alpine", "3.20", ""), Runtime::Php, &opts("", None)).unwrap_err();
        assert!(err.contains("未知发行版"), "{err}");
    }

    #[test]
    fn php_multiversion_recipe_pins_sury_key_and_installs_selected_version() {
        let os = debian_codename("12", "bookworm");
        let mut o = opts("", Some("8.3"));
        o.repo_consent = true;
        let repo = php_multiversion_repo(&os, &o).unwrap();
        assert_eq!(repo.version, "8.3");
        assert_eq!(repo.fingerprint, SURY_KEY_FINGERPRINT);
        assert!(repo.list.contains("packages.sury.org/php/ bookworm main"));
        assert!(repo.list.contains("signed-by="));
        assert!(repo.key.contains("BEGIN PGP PUBLIC KEY BLOCK"));
        let steps = must_recipe(&os, Runtime::Php, &o);
        let commands = commands(&steps);
        assert_eq!(commands[0], "apt-get update");
        assert!(
            commands
                .iter()
                .any(|c| c == "apt-get install -y --no-install-recommends php8.3-fpm php8.3-cli")
        );
        assert!(commands.iter().any(|c| c == "php8.3 -v"));
        assert!(
            commands
                .iter()
                .any(|c| c == "systemctl enable --now php8.3-fpm")
        );
        assert!(
            !commands
                .iter()
                .any(|c| c.contains("remove") || c.contains("upgrade"))
        );
    }

    // ---------------- Nginx ----------------

    #[test]
    fn nginx_recipe_installs_from_distro_repo_with_optional_service() {
        for (id, version, likes) in [
            ("debian", "12", ""),
            ("debian", "13", ""),
            ("ubuntu", "22.04", "debian"),
            ("ubuntu", "24.04", "debian"),
        ] {
            let steps = must_recipe(&os(id, version, likes), Runtime::Nginx, &opts("", None));
            assert_eq!(
                commands(&steps),
                vec![
                    "apt-get install -y --no-install-recommends nginx",
                    "systemctl enable --now nginx",
                    "nginx -v",
                ],
                "{id} {version}"
            );
            assert_eq!(steps[0].env, vec![("DEBIAN_FRONTEND", "noninteractive")]);
            assert_eq!(steps[0].packages(), vec!["nginx"]);
            assert!(!steps[0].optional, "装包是必需步骤");
            assert!(steps[1].optional, "启动服务失败只警告");
            assert_eq!(steps[1].role, StepRole::ServiceStart);
            assert!(!steps[2].optional, "nginx -v 不可用要让安装失败");
            assert_eq!(
                steps[2].check,
                StepCheck::None,
                "版本输出在 stderr，stdout 可以为空"
            );
            for step in &steps {
                let command = step.command();
                for forbidden in ["remove", "purge", "upgrade", "curl", "add-apt-repository"] {
                    assert!(
                        !command.to_ascii_lowercase().contains(forbidden),
                        "{id}: 出现禁止词 {forbidden}：{command}"
                    );
                }
                assert!(
                    !matches!(step.program.as_str(), "sh" | "bash" | "dash" | "zsh"),
                    "{id}: 出现解释器：{command}"
                );
            }
        }

        let steps = must_recipe(
            &os("rocky", "9", "rhel centos fedora"),
            Runtime::Nginx,
            &opts("", None),
        );
        assert_eq!(
            commands(&steps),
            vec![
                "dnf install -y nginx",
                "systemctl enable --now nginx",
                "nginx -v",
            ]
        );
        assert!(steps[0].env.is_empty(), "dnf 不带 DEBIAN_FRONTEND");
        assert!(!steps[0].command().contains("--no-install-recommends"));
    }

    #[test]
    fn nginx_recipe_rejects_version_param_and_unknown_distro() {
        let err = recipe(
            &os("debian", "12", ""),
            Runtime::Nginx,
            &opts("", Some("1.24.0")),
        )
        .unwrap_err();
        assert!(err.contains("不接受 `version`"), "{err}");

        let err = recipe(&os("alpine", "3.20", ""), Runtime::Nginx, &opts("", None)).unwrap_err();
        assert!(err.contains("未知发行版"), "{err}");
        assert!(!err.contains("dnf install nginx"), "{err}");
    }

    #[test]
    fn nginx_version_parser_accepts_stderr_format_and_ignores_noise() {
        assert_eq!(
            parse_nginx_version("nginx version: nginx/1.24.0\n"),
            Some("1.24.0".into())
        );
        assert_eq!(
            parse_nginx_version("nginx version: nginx/1.22.1 (Ubuntu)\n"),
            Some("1.22.1".into())
        );
        assert_eq!(
            parse_nginx_version("nginx version: nginx/1.24.0.\n"),
            Some("1.24.0".into())
        );
        assert_eq!(parse_nginx_version("没有版本号\n"), None);
        assert_eq!(parse_nginx_version(""), None);
    }

    // ---------------- Node ----------------

    #[test]
    fn node_recipe_downloads_the_fixed_official_tarball_and_verifies_sha256() {
        let steps = must_recipe(
            &os("debian", "12", ""),
            Runtime::Node,
            &opts("/var/lib/zaobot", Some("22.11.0")),
        );
        let dir = "/var/lib/zaobot/runtimes/node/22.11.0";
        let archive = format!("{dir}/node-v22.11.0-linux-x64.tar.xz");
        assert_eq!(
            commands(&steps),
            vec![
                format!("mkdir -p {dir}"),
                format!(
                    "curl --fail --location --proto =https --output {archive} \
                     https://nodejs.org/dist/v22.11.0/node-v22.11.0-linux-x64.tar.xz"
                ),
                format!("sha256sum {archive}"),
                format!("tar -xJf {archive} --strip-components=1 -C {dir}"),
                format!("{dir}/bin/node --version"),
            ]
        );
        assert_eq!(
            steps[2].check,
            StepCheck::Sha256("83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72")
        );
        assert!(
            !steps.iter().any(|s| s.command().contains("/usr/local")),
            "命令里不能出现 /usr/local"
        );
        assert!(!steps.iter().any(|s| s.optional));
    }

    #[test]
    fn node_recipe_accepts_known_v20_and_rejects_unknown_version() {
        let steps = must_recipe(
            &os("ubuntu", "24.04", "debian"),
            Runtime::Node,
            &opts("/srv/zaobot", Some("v20.18.1")),
        );
        assert!(
            steps[1]
                .command()
                .contains("node-v20.18.1-linux-x64.tar.xz")
        );
        assert!(
            steps[4]
                .command()
                .starts_with("/srv/zaobot/runtimes/node/20.18.1/bin/node")
        );

        let err = recipe(
            &os("debian", "12", ""),
            Runtime::Node,
            &opts("/var/lib/zaobot", Some("23.1.0")),
        )
        .unwrap_err();
        assert!(err.contains("不在固定清单"), "{err}");
        assert!(err.contains("22.11.0"), "{err}");

        let err = recipe(
            &os("debian", "12", ""),
            Runtime::Node,
            &opts("/var/lib/zaobot", None),
        )
        .unwrap_err();
        assert!(err.contains("需要 `version`"), "{err}");
    }

    #[test]
    fn node_recipe_rejects_foreign_platform_and_unsafe_data_dir() {
        let mut arm = opts("/var/lib/zaobot", Some("22.11.0"));
        arm.arch = "aarch64".into();
        let err = recipe(&os("debian", "12", ""), Runtime::Node, &arm).unwrap_err();
        assert!(err.contains("linux-x64"), "{err}");

        let mut windows = opts("/var/lib/zaobot", Some("22.11.0"));
        windows.os = "windows".into();
        let err = recipe(&os("debian", "12", ""), Runtime::Node, &windows).unwrap_err();
        assert!(err.contains("只支持 Linux"), "{err}");

        for bad in [
            "",
            "var/lib/zaobot",
            "/var/lib/../etc",
            "/",
            "/etc/zaobot",
            "/usr/local/zaobot",
            "/root/zaobot",
            "/var/lib/docker/zaobot",
        ] {
            assert!(
                validate_data_dir(bad).is_err(),
                "`{bad}` 不该被当成数据目录"
            );
        }
        assert!(validate_data_dir("/var/lib/zaobot").is_ok());
        assert!(validate_data_dir("/srv/zaobot").is_ok());
    }

    #[test]
    fn node_release_table_has_fixed_https_urls_and_sha256() {
        for release in NODE_RELEASES {
            assert_eq!(release.sha256.len(), 64, "{}", release.version);
            assert!(
                release.sha256.chars().all(|c| c.is_ascii_hexdigit()),
                "{} 的 sha256 不是十六进制",
                release.version
            );
            assert_eq!(
                release.url,
                format!(
                    "https://nodejs.org/dist/v{}/node-v{}-linux-x64.tar.xz",
                    release.version, release.version
                )
            );
            assert_eq!(
                node_archive_name(release.version),
                format!("node-v{}-linux-x64.tar.xz", release.version)
            );
        }
        assert_eq!(node_versions(), vec!["22.11.0", "20.18.1"]);
    }

    // ---------------- 禁止项 ----------------

    #[test]
    fn no_recipe_removes_upgrades_or_pipes_a_shell() {
        let cases = [
            ("debian", "12", "debian", Runtime::Docker, None),
            ("debian", "13", "", Runtime::Php, None),
            ("ubuntu", "22.04", "debian", Runtime::Docker, None),
            ("ubuntu", "24.04", "debian", Runtime::Php, None),
            ("rocky", "9", "rhel centos fedora", Runtime::Php, None),
            ("debian", "12", "", Runtime::Nginx, None),
            ("ubuntu", "24.04", "debian", Runtime::Nginx, None),
            ("rocky", "9", "rhel centos fedora", Runtime::Nginx, None),
            ("debian", "12", "", Runtime::Node, Some("22.11.0")),
            ("ubuntu", "24.04", "debian", Runtime::Node, Some("20.18.1")),
        ];
        for (id, version, likes, runtime, node_version) in cases {
            let steps = must_recipe(
                &os(id, version, likes),
                runtime,
                &opts("/var/lib/zaobot", node_version),
            );
            for step in &steps {
                let command = step.command();
                for forbidden in [
                    "remove",
                    "purge",
                    "upgrade",
                    "dist-upgrade",
                    "autoremove",
                    "add-apt-repository",
                    "config-manager",
                ] {
                    assert!(
                        !command.to_ascii_lowercase().contains(forbidden),
                        "{id}/{runtime:?} 出现了禁止词 {forbidden}：{command}"
                    );
                }
                assert!(
                    !matches!(step.program.as_str(), "sh" | "bash" | "dash" | "zsh"),
                    "{id}/{runtime:?} 出现了解释器：{command}"
                );
                assert!(
                    !step.args.iter().any(|arg| arg.contains('|')),
                    "{id}/{runtime:?} 出现了管道：{command}"
                );
            }
        }
    }

    // ---------------- 可安装性 ----------------

    #[test]
    fn installable_matrix_reports_support_and_versions() {
        let debian = os("debian", "12", "");
        let docker = installable(&debian, Runtime::Docker);
        assert!(docker.supported);
        assert_eq!(docker.playbook, "runtime_docker");
        assert!(docker.versions.is_empty());

        let rhel = os("rocky", "9", "rhel centos fedora");
        let docker = installable(&rhel, Runtime::Docker);
        assert!(!docker.supported);
        assert!(docker.reason.as_deref().unwrap_or("").contains("官方文档"));

        let php = installable(&debian, Runtime::Php);
        assert!(php.supported);
        let multi = php.multi_version.as_ref().expect("PHP 要多版本说明");
        assert!(!multi.supported, "未识别代号不能声称多版本可用");
        assert!(multi.note.contains("只支持 Debian"), "{}", multi.note);

        let bookworm = installable(&debian_codename("12", "bookworm"), Runtime::Php);
        assert!(bookworm.supported);
        assert_eq!(bookworm.versions, php_multi_versions());
        assert_eq!(
            bookworm.default_version.as_deref(),
            Some(PHP_MULTI_DEFAULT_VERSION)
        );
        assert!(bookworm.multi_version.as_ref().unwrap().supported);
        assert!(
            bookworm
                .multi_version
                .as_ref()
                .unwrap()
                .note
                .contains(SURY_KEY_FINGERPRINT)
        );

        let ubuntu = installable(&os("ubuntu", "24.04", "debian"), Runtime::Php);
        assert!(ubuntu.supported);
        assert!(!ubuntu.multi_version.as_ref().unwrap().supported);

        let node = installable(&debian, Runtime::Node);
        assert_eq!(node.versions, vec!["22.11.0", "20.18.1"]);
        assert_eq!(node.default_version.as_deref(), Some("22.11.0"));

        let nginx = installable(&debian, Runtime::Nginx);
        assert!(nginx.supported);
        assert_eq!(nginx.playbook, "runtime_nginx");
        assert!(nginx.versions.is_empty(), "Nginx 不提供版本选择");
        assert!(nginx.default_version.is_none());
        assert!(nginx.multi_version.is_none());
        assert!(
            nginx.notes.iter().any(|note| note.contains("发行版仓库")),
            "{nginx:?}"
        );
        assert!(
            nginx.notes.iter().any(|note| note.contains("卸载")),
            "{nginx:?}"
        );
        for distro in [&debian, &rhel, &os("ubuntu", "24.04", "debian")] {
            assert!(installable(distro, Runtime::Nginx).supported, "{distro:?}");
        }
        let rhel_nginx = installable(&rhel, Runtime::Nginx);
        assert!(rhel_nginx.supported);
        assert!(rhel_nginx.reason.is_none());

        let unknown = os("alpine", "3.20", "");
        for runtime in Runtime::ALL {
            let info = installable(&unknown, runtime);
            assert!(!info.supported, "{runtime:?}");
            assert!(
                info.reason.as_deref().unwrap_or("").contains("未知发行版"),
                "{runtime:?}: {info:?}"
            );
        }
    }

    // ---------------- 状态探测 ----------------

    #[test]
    fn planned_packages_separates_required_and_optional() {
        let docker = must_recipe(&os("debian", "12", ""), Runtime::Docker, &opts("", None));
        let (required, optional) = planned_packages(&docker);
        assert_eq!(required, vec!["docker.io"]);
        assert_eq!(optional, vec!["docker-compose-plugin"]);

        let php = must_recipe(&os("debian", "12", ""), Runtime::Php, &opts("", None));
        let (required, optional) = planned_packages(&php);
        assert_eq!(required, vec!["php-cli", "php-fpm"]);
        assert_eq!(
            optional,
            vec![
                "php-curl",
                "php-mbstring",
                "php-mysql",
                "php-xml",
                "php-zip"
            ]
        );

        let node = must_recipe(
            &os("debian", "12", ""),
            Runtime::Node,
            &opts("/var/lib/zaobot", Some("22.11.0")),
        );
        let (required, optional) = planned_packages(&node);
        assert!(required.is_empty());
        assert!(optional.is_empty());

        let nginx = must_recipe(&os("debian", "12", ""), Runtime::Nginx, &opts("", None));
        let (required, optional) = planned_packages(&nginx);
        assert_eq!(required, vec!["nginx"]);
        assert!(optional.is_empty());
    }

    #[test]
    fn verify_output_rejects_empty_and_mismatched_results() {
        let mut step = RecipeStep {
            role: StepRole::Checksum,
            program: "sha256sum".into(),
            args: Vec::new(),
            env: Vec::new(),
            note: String::new(),
            optional: false,
            timeout_secs: 1,
            check: StepCheck::Sha256(
                "83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72",
            ),
        };
        let ok = CmdOutput::ok(
            "83bf07dd343002a26211cf1fcd46a9d9534219aad42ee02847816940bf610a72  /tmp/node.tar.xz\n",
        );
        assert!(verify_output(&step, &ok).is_ok());
        let bad = CmdOutput::ok("deadbeef  /tmp/node.tar.xz\n");
        let err = verify_output(&step, &bad).unwrap_err();
        assert!(err.contains("不匹配"), "{err}");

        step.check = StepCheck::NonEmpty;
        assert!(verify_output(&step, &CmdOutput::ok("")).is_err());
        assert!(verify_output(&step, &CmdOutput::ok("v22.11.0\n")).is_ok());
    }

    fn status_runner() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.3.1, build abcdef\n"),
                )
                .stub_args("docker", &["version"], CmdOutput::ok("27.3.1\n"))
                .stub_args("docker", &["compose", "version"], CmdOutput::ok("2.29.7\n"))
                .stub_args(
                    "php",
                    &["-v"],
                    CmdOutput::ok("PHP 8.2.20 (cli) (built: Jan 1 2026 00:00:00) (NTS)\n"),
                )
                .stub_args(
                    "php-fpm",
                    &["-v"],
                    CmdOutput::ok("PHP 8.2.20 (fpm-fcgi) (built: Jan 1 2026)\n"),
                )
                .stub_args("ls", &["-1", "/etc/php"], CmdOutput::ok("8.2\n8.3\n"))
                .stub_args(
                    "ls",
                    &["-1", "/run/php"],
                    CmdOutput::ok("php8.2-fpm.sock\n"),
                )
                .stub_args(
                    "systemctl",
                    &["is-active", "php8.2-fpm"],
                    CmdOutput::ok("active\n"),
                )
                .stub_args(
                    "systemctl",
                    &["is-active", "php8.3-fpm"],
                    CmdOutput {
                        code: 3,
                        stdout: "inactive\n".into(),
                        stderr: String::new(),
                    },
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
        )
    }

    #[tokio::test]
    async fn probe_status_parses_docker_php_and_managed_node() {
        let mock = status_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let data =
            std::env::temp_dir().join(format!("zaobot-runtimes-status-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("runtimes/node/22.11.0/bin")).unwrap();
        std::fs::write(data.join("runtimes/node/22.11.0/bin/node"), b"").unwrap();
        std::fs::write(
            data.join("runtimes/node/22.11.0/node-v22.11.0-linux-x64.tar.xz"),
            b"",
        )
        .unwrap();

        let status = probe_status(&runner, &data.to_string_lossy()).await;
        assert!(status.docker.installed);
        assert!(status.docker.daemon_running);
        assert_eq!(status.docker.client_version.as_deref(), Some("27.3.1"));
        assert_eq!(status.docker.server_version.as_deref(), Some("27.3.1"));
        assert_eq!(status.docker.compose_version.as_deref(), Some("2.29.7"));

        assert!(status.php.installed);
        assert_eq!(
            status.php.cli_version.as_deref(),
            Some("PHP 8.2.20 (cli) (built: Jan 1 2026 00:00:00) (NTS)")
        );
        assert_eq!(status.php.versions.len(), 2);
        assert_eq!(status.php.versions[0].version, "8.2");
        assert!(status.php.versions[0].fpm_running);
        assert_eq!(status.php.versions[0].sockets, vec!["php8.2-fpm.sock"]);
        assert_eq!(status.php.versions[1].fpm_state, "inactive");
        assert_eq!(status.php.socket_dir.as_deref(), Some("/run/php"));

        assert!(status.node.installed);
        assert_eq!(status.node.versions.len(), 1);
        assert_eq!(status.node.versions[0].version, "22.11.0");
        assert!(status.node.versions[0].bin_present);
        assert!(status.node.versions[0].archive_present);

        assert!(status.nginx.installed);
        assert_eq!(status.nginx.version.as_deref(), Some("1.24.0"));
        assert!(status.nginx.running);
        assert!(status.nginx.notes.is_empty(), "{:?}", status.nginx.notes);

        let _ = std::fs::remove_dir_all(&data);
    }

    #[tokio::test]
    async fn probe_nginx_reports_inactive_and_missing_without_failing() {
        let inactive: Arc<dyn CommandRunner> = Arc::new(
            MockRunner::new()
                .stub_args(
                    "nginx",
                    &["-v"],
                    CmdOutput {
                        code: 0,
                        stdout: String::new(),
                        stderr: "nginx version: nginx/1.22.1\n".into(),
                    },
                )
                .stub_args(
                    "systemctl",
                    &["is-active", "nginx"],
                    CmdOutput {
                        code: 3,
                        stdout: "inactive\n".into(),
                        stderr: String::new(),
                    },
                ),
        );
        let status = probe_nginx(&inactive).await;
        assert!(status.installed);
        assert_eq!(status.version.as_deref(), Some("1.22.1"));
        assert!(!status.running);
        assert!(
            status.notes.iter().any(|note| note.contains("inactive")),
            "{:?}",
            status.notes
        );

        let missing: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let status = probe_nginx(&missing).await;
        assert!(!status.installed);
        assert!(status.version.is_none());
        assert!(!status.running);
        assert!(
            status
                .notes
                .iter()
                .any(|note| note.contains("未检测到 nginx")),
            "{:?}",
            status.notes
        );
        assert!(
            status
                .notes
                .iter()
                .any(|note| note.contains("无法查询 nginx 服务状态")),
            "{:?}",
            status.notes
        );
    }

    #[tokio::test]
    async fn probe_status_without_permissions_returns_empty_with_notes() {
        let runner: Arc<dyn CommandRunner> = Arc::new(MockRunner::new());
        let data =
            std::env::temp_dir().join(format!("zaobot-runtimes-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let status = probe_status(&runner, &data.to_string_lossy()).await;
        assert!(!status.docker.installed);
        assert!(!status.docker.daemon_running);
        assert!(!status.php.installed);
        assert!(status.php.versions.is_empty());
        assert!(!status.node.installed);
        assert!(!status.nginx.installed);
        assert!(status.nginx.version.is_none());
        assert!(!status.nginx.running);
        assert!(!status.docker.notes.is_empty());
        assert!(!status.php.notes.is_empty());
        assert!(!status.node.notes.is_empty());
        assert!(!status.nginx.notes.is_empty());
    }
}
