//! 路径策略：谁能碰、碰的时候是什么等级。
//!
//! 这是 ADR-016 决策一的唯一实现。Agent 工具、文件页、上传都从
//! `Policy::classify` 起步，不允许有「跳过策略」的捷径。
//!
//! 禁区在**解析后的真实路径**上判断：软链指向 `master.key`，解析后
//! 落进禁区，照样拒绝。目标不存在时解析父目录再拼末段名——新文件与
//! 待创建目录也要能判断。

use crate::FileError;
use std::path::{Component, Path, PathBuf};

/// 一条路径的访问等级。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// 可以读写。
    Free,
    /// 可以读写，但保存要备份并提示。
    HostConfig,
    /// 任何角色都不可见（连列表里都不出现）。文案由策略给定。
    Forbidden(&'static str),
    /// 可读不可写。
    ReadOnly(&'static str),
}

impl Access {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::HostConfig => "host_config",
            Self::Forbidden(_) => "forbidden",
            Self::ReadOnly(_) => "readonly",
        }
    }

    pub fn is_forbidden(&self) -> bool {
        matches!(self, Self::Forbidden(_))
    }
}

#[derive(Debug, Clone)]
pub struct Resolved {
    /// canonical 后的真实路径。所有操作都用它，不回头用调用方给的路径。
    pub real: PathBuf,
    pub access: Access,
}

/// `classify` 的结果加上「目录条目本身」的路径。
///
/// `real` 是解析后的目标（软链会被解开），`entry` 只解析父目录——
/// 末段的软链保留为链接本身。删除与复制必须用 `entry`：删链接不能删目标。
#[derive(Debug, Clone)]
pub struct ResolvedEntry {
    pub real: PathBuf,
    pub entry: PathBuf,
    pub access: Access,
}

/// 禁区的统一文案：不暴露「为什么」。
pub const FORBIDDEN_MESSAGE: &str = "该路径受面板保护";

/// Agent 读凭据的拒绝文案（ADR-016 决策九）。
pub const SECRET_MESSAGE: &str = "这是凭据类文件，Agent 不读取。需要时请在文件页自己打开。";

/// 面板会写入的宿主配置根。不存在的根跳过、不报错。
pub fn default_host_config_roots() -> Vec<PathBuf> {
    [
        "/etc/nginx",
        "/etc/ssh",
        "/etc/docker",
        "/etc/mysql",
        "/etc/postgresql",
        "/etc/php",
        "/etc/fail2ban",
        "/etc/ufw",
        "/etc/firewalld",
    ]
    .iter()
    .map(PathBuf::from)
    .filter(|p| p.exists())
    .collect()
}

/// 内容是不是私钥。`.pem` 可能是证书链也可能是私钥，只能看内容。
pub fn looks_like_private_key(content: &str) -> bool {
    content.contains("-----BEGIN") && content.contains("PRIVATE KEY-----")
}

/// `<data_dir>` 下要求写再认证的根（目录名，相对 data_dir）。
///
/// canonical 与词法别名两套判断共用这一份清单，避免两处各写一份后漂移。
const SENSITIVE_DATA_ROOTS: &[&str] = &[
    "compose", "nginx", "apps", "backups", "runtimes", "tls", "waf",
];

pub struct Policy {
    /// canonical 的数据目录。
    pub data_dir: PathBuf,
    /// 调用方给的数据目录原文（词法归一化）。目标与父目录都不存在、
    /// 走词法兜底时用它判断 `<data_dir>/<敏感根>`（见
    /// [`SENSITIVE_DATA_ROOTS`]）——配置路径可能是一个软链别名，与
    /// canonical 路径不同。
    data_dir_lexical: PathBuf,
    /// canonical 的宿主配置根。
    pub host_config_roots: Vec<PathBuf>,
    /// 禁区文件的完整路径（登录用户的绝对路径）。
    forbidden: Vec<PathBuf>,
    /// 整棵禁区树：目录及其下所有内容。
    ///
    /// 目前只有面板完整备份目录（`<data_dir 同级>/<name>-backups`）。归档里
    /// 含 `master.key` 与整个数据库，专用接口要求当前密码+一次性票据；如果
    /// 文件页还能按普通路径读它，那两道闸就等于没有。
    forbidden_roots: Vec<PathBuf>,
}

impl Policy {
    /// `data_dir` 必须存在；不存在的宿主配置根直接跳过。
    pub fn new(data_dir: PathBuf, host_config_roots: Vec<PathBuf>) -> Result<Self, FileError> {
        let data_dir_lexical = lexical_normalize(&data_dir);
        let data_dir = std::fs::canonicalize(&data_dir)
            .map_err(|_| FileError::NotFound(format!("数据目录不存在：{}", data_dir.display())))?;
        let roots = host_config_roots
            .into_iter()
            .filter_map(|root| std::fs::canonicalize(root).ok())
            .collect();
        let forbidden = vec![
            data_dir.join("master.key"),
            data_dir.join("zaobot.db"),
            data_dir.join("zaobot.db-wal"),
            data_dir.join("zaobot.db-shm"),
            data_dir.join("tls").join("selfsigned.key"),
            data_dir.join("zaobot.lock"),
        ];
        // 面板完整备份目录与 `routes_backup::managed_backup_dir` 同一规则：
        // `<parent>/<data_dir 名>-backups`。两边算出来的必须是同一个路径，
        // 否则文件页会漏掉真正的归档目录。
        let mut forbidden_roots = Vec::new();
        if let (Some(parent), Some(name)) = (data_dir.parent(), data_dir.file_name()) {
            if !parent.as_os_str().is_empty() {
                let mut dir_name = name.to_os_string();
                dir_name.push("-backups");
                forbidden_roots.push(parent.join(dir_name));
            }
        }
        Ok(Self {
            data_dir,
            data_dir_lexical,
            host_config_roots: roots,
            forbidden,
            forbidden_roots,
        })
    }

    /// 解析并判定。所有公开操作的第一步。
    pub fn classify(&self, path: &Path) -> Result<Resolved, FileError> {
        let real = self.resolve(path)?;
        let access = self.access_for(&real);
        Ok(Resolved { real, access })
    }

    /// 人（文件页）的规则 + ADR-016 决策九的凭据清单。
    ///
    /// 命中禁区仍返回 `Forbidden`；命中凭据返回 `Secret`。`file_list`
    /// 不用这个入口——名字不是秘密，Agent 需要知道「这里有个密钥文件」。
    pub fn classify_for_agent(&self, path: &Path) -> Result<Resolved, FileError> {
        let resolved = self.classify(path)?;
        if let Access::Forbidden(reason) = resolved.access {
            return Err(FileError::Forbidden(reason.to_string()));
        }
        if self.is_agent_secret(&resolved.real) {
            return Err(FileError::Secret(SECRET_MESSAGE.to_string()));
        }
        Ok(resolved)
    }

    /// 与 `classify` 同一套策略，但额外给出末段本身（软链不解开）的路径。
    /// 删除、复制、改名用它。
    pub fn classify_entry(&self, path: &Path) -> Result<ResolvedEntry, FileError> {
        let real = self.resolve(path)?;
        let access = self.access_for(&real);
        let entry = self.entry_path(path)?;
        Ok(ResolvedEntry {
            real,
            entry,
            access,
        })
    }

    /// 只解析父目录，末段保留原名。目标不存在也能给出路径。
    fn entry_path(&self, path: &Path) -> Result<PathBuf, FileError> {
        if let Some(name) = path.file_name() {
            let parent = match path.parent() {
                Some(p) if !p.as_os_str().is_empty() => p,
                _ => Path::new("."),
            };
            if let Ok(parent_real) = std::fs::canonicalize(parent) {
                return Ok(parent_real.join(name));
            }
        }
        std::fs::canonicalize(path).map_err(|_| FileError::NotFound(path.display().to_string()))
    }

    /// 目标存在就 canonicalize；不存在就解析父目录再拼末段名。
    fn resolve(&self, path: &Path) -> Result<PathBuf, FileError> {
        if path.as_os_str().is_empty() {
            return Err(FileError::NotFound("空路径".into()));
        }
        if let Ok(real) = std::fs::canonicalize(path) {
            return Ok(real);
        }
        // 目标不存在（或是断掉的软链）：父目录必须存在，否则 NotFound。
        let name = path
            .file_name()
            .ok_or_else(|| FileError::NotFound(path.display().to_string()))?;
        let parent = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let parent_real = std::fs::canonicalize(parent)
            .map_err(|_| FileError::NotFound(path.display().to_string()))?;
        Ok(parent_real.join(name))
    }

    fn access_for(&self, real: &Path) -> Access {
        if self.is_forbidden(real) {
            return Access::Forbidden(FORBIDDEN_MESSAGE);
        }
        if under(real, Path::new("/proc"))
            || under(real, Path::new("/sys"))
            || under(real, Path::new("/dev"))
        {
            return Access::ReadOnly("这是内核接口，只能读取，不能写入");
        }
        if self.host_config_roots.iter().any(|root| under(real, root)) {
            return Access::HostConfig;
        }
        Access::Free
    }

    /// 是否恰好是禁区文件。列目录时用它把条目也藏掉。
    pub fn is_forbidden_exact(&self, real: &Path) -> bool {
        self.forbidden.iter().any(|p| p == real)
    }

    /// 禁区判定：精确禁区文件，或落在禁区树（面板完整备份目录）里。
    ///
    /// 备份目录用整棵树判，不用「恰好等于」：归档、`master.key`、以及校验时
    /// 解出来的明文临时目录都在它的子路径上，只挡住目录本身等于没挡。
    pub fn is_forbidden(&self, real: &Path) -> bool {
        self.is_forbidden_exact(real) || self.forbidden_roots.iter().any(|root| under(real, root))
    }

    /// M15-08：敏感写入清单。命中即要求当前密码再认证；**读不要求**。
    ///
    /// 判断在解析后的真实路径上做（软链绕不过）。目标与父目录都不存在时
    /// 退化为词法归一化：`/etc/systemd/system/new.service` 这类尚不存在的
    /// 新文件也要认出来。禁区仍由 [`Policy::classify`] 返回 `Forbidden`，
    /// 不进这里——`needs_reauth(master.key)` 是 false，调用方先拿 403 而不是 400。
    ///
    /// 额外在**用户给出的路径**上再判一次宿主清单：`/etc/resolv.conf`、
    /// `/etc/localtime` 这类常见软链，canonicalize 后会落到 `/run/...` 下，
    /// 只按真实路径判会漏掉「管理员想改的是 resolv.conf」这个意图。两边任一
    /// 命中都要求再认证，不会因为软链放松任何一条规则。
    pub fn needs_reauth(&self, path: &Path) -> Result<bool, FileError> {
        if path.as_os_str().is_empty() {
            return Err(FileError::NotFound("空路径".into()));
        }
        // 与 guard / 剧本守卫共用同一套写目标解析：最近存在祖先 canonicalize，
        // 悬空软链叶子 read_link 后继续；软链祖先与叶子都绕不过。
        let real = resolve_for_write(path)?;
        if self.is_forbidden(&real) {
            return Ok(false);
        }
        if self.is_sensitive_target(&real) {
            return Ok(true);
        }
        // 软链目标不是敏感路径时，再看用户实际写的那个路径。
        let lexical = lexical_normalize(path);
        Ok(Self::is_sensitive_host_target(&lexical))
    }

    /// 敏感写入根/模式。传入的必须是 canonical（或词法归一化）的绝对路径。
    fn is_sensitive_target(&self, real: &Path) -> bool {
        // 面板数据目录下的敏感写入根：
        // - compose / nginx / apps：剧本、反代与应用实例都从这里读；
        // - backups：站点/宿主配置备份（Agent 已禁读，但文件页写入仍需再认证）；
        // - runtimes：Node 等托管二进制，换掉即等于换掉运行时；
        // - tls：面板 TLS 证书/私钥（`selfsigned.key` 仍由禁区优先处理）；
        // - waf：WAF 片段与配置（若存在）。
        //
        // 读不受影响：这里只管写再认证，`classify` 的 Access 不变。
        for root in SENSITIVE_DATA_ROOTS {
            if under(real, &self.data_dir.join(root)) {
                return true;
            }
        }
        // 数据目录是软链别名时，词法兜底路径与 canonical 路径不同，两边都认。
        if !self.data_dir_lexical.as_os_str().is_empty() {
            for root in SENSITIVE_DATA_ROOTS {
                if under(real, &self.data_dir_lexical.join(root)) {
                    return true;
                }
            }
        }

        Self::is_sensitive_host_target(real)
    }

    /// 宿主敏感清单（与 [`Policy::needs_reauth`] 同一份规则的宿主部分；
    /// 不含 `<data_dir>` 内部根）。传入的必须是 canonical 或词法归一化路径。
    fn is_sensitive_host_target(real: &Path) -> bool {
        let comps = components_lower(real);
        if comps.is_empty() {
            return false;
        }

        // /etc/cron*（crontab、cron.d、cron.daily…）与 /var/spool/cron/**
        if comps[0] == "etc"
            && comps
                .get(1)
                .is_some_and(|second| second.starts_with("cron"))
        {
            return true;
        }
        if prefix(&comps, &["var", "spool", "cron"]) {
            return true;
        }
        // /etc/rc?.d/**（rc0.d … rcS.d）
        if comps[0] == "etc"
            && comps.get(1).is_some_and(|second| {
                second.len() == 5 && second.starts_with("rc") && second.ends_with(".d")
            })
        {
            return true;
        }

        // 整棵树都敏感的系统目录。
        const TREES: &[&[&str]] = &[
            &["etc", "systemd"],
            &["lib", "systemd"],
            &["usr", "lib", "systemd"],
            &["etc", "init.d"],
            &["etc", "profile.d"],
            &["etc", "skel"],
            &["etc", "sudoers.d"],
            &["etc", "pam.d"],
            &["etc", "security"],
            &["etc", "ld.so.conf.d"],
            &["etc", "apt"],
            &["etc", "dnf"],
            &["etc", "yum.repos.d"],
            &["etc", "modprobe.d"],
            &["etc", "modules-load.d"],
            &["etc", "sysctl.d"],
            &["etc", "udev"],
            &["etc", "network"],
            &["etc", "netplan"],
            &["etc", "ssh"],
            &["etc", "nginx"],
            &["etc", "docker"],
            &["etc", "letsencrypt"],
            &["etc", "mysql"],
            &["etc", "postgresql"],
            &["etc", "php"],
            &["etc", "fail2ban"],
            &["etc", "ufw"],
            &["etc", "firewalld"],
            &["usr", "local", "bin"],
            &["usr", "local", "sbin"],
        ];
        if TREES.iter().any(|tree| prefix(&comps, tree)) {
            return true;
        }

        // 单文件规则（必须整条路径恰好相等）。
        const FILES: &[&[&str]] = &[
            &["etc", "profile"],
            &["etc", "bash.bashrc"],
            &["etc", "environment"],
            &["etc", "rc.local"],
            &["root", ".bashrc"],
            &["root", ".profile"],
            &["etc", "sudoers"],
            &["etc", "ld.so.preload"],
            &["etc", "ld.so.conf"],
            &["etc", "passwd"],
            &["etc", "shadow"],
            &["etc", "group"],
            &["etc", "gshadow"],
            &["etc", "subuid"],
            &["etc", "subgid"],
            &["etc", "fstab"],
            &["etc", "crypttab"],
            &["etc", "hosts"],
            &["etc", "resolv.conf"],
            &["root", ".ssh", "authorized_keys"],
        ];
        if FILES
            .iter()
            .any(|file| comps.len() == file.len() && prefix(&comps, file))
        {
            return true;
        }

        // /home/<user>/.ssh/authorized_keys：真实路径上逐条判断，软链绕不过。
        if comps.len() == 4
            && comps[0] == "home"
            && comps[2] == ".ssh"
            && comps[3] == "authorized_keys"
        {
            return true;
        }
        false
    }

    /// `<data_dir>/tls` 与 `<data_dir>/backups` 整棵树，Agent 都不读。
    pub fn is_under_agent_dir(&self, real: &Path) -> bool {
        under(real, &self.data_dir.join("tls")) || under(real, &self.data_dir.join("backups"))
    }

    /// ADR-016 决策九的凭据清单。传入的必须是 canonical 的真实路径。
    pub fn is_agent_secret(&self, real: &Path) -> bool {
        let comps = components_lower(real);
        let Some(base) = comps.last().cloned() else {
            return false;
        };
        let ext = base.rsplit_once('.').map(|(_, e)| e.to_string());

        // /etc/shadow、/etc/gshadow 及其 `-` 备份；sudoers 与 sudoers.d/
        if comps.len() == 2
            && comps[0] == "etc"
            && matches!(
                base.as_str(),
                "shadow" | "shadow-" | "gshadow" | "gshadow-" | "sudoers"
            )
        {
            return true;
        }
        if comps.len() > 2 && comps[0] == "etc" && comps[1] == "sudoers.d" {
            return true;
        }
        // /etc/ssl/private/
        if comps.len() > 3 && comps[0] == "etc" && comps[1] == "ssl" && comps[2] == "private" {
            return true;
        }
        // /etc/letsencrypt/：文件名含 privkey，或 accounts/ 整个目录
        if comps.len() > 2
            && comps[0] == "etc"
            && comps[1] == "letsencrypt"
            && (comps[2] == "accounts" || base.contains("privkey"))
        {
            return true;
        }
        // 任意 .ssh/ 下的文件，authorized_keys / known_hosts / config / *.pub 除外
        let ssh_file = comps
            .iter()
            .position(|c| c == ".ssh")
            .is_some_and(|idx| idx + 1 < comps.len());
        if ssh_file {
            let allowed = matches!(base.as_str(), "authorized_keys" | "known_hosts" | "config");
            let public = ext.as_deref() == Some("pub");
            if !allowed && !public {
                return true;
            }
        }
        // /etc/ssh/ssh_host_*_key（.pub 除外）
        if comps.len() > 2
            && comps[0] == "etc"
            && comps[1] == "ssh"
            && base.starts_with("ssh_host_")
            && base.ends_with("_key")
        {
            return true;
        }
        // 文件名规则
        if base == ".env"
            || base.starts_with(".env.")
            || matches!(
                base.as_str(),
                ".pgpass" | ".my.cnf" | ".netrc" | ".git-credentials" | ".htpasswd"
            )
            || matches!(
                base.as_str(),
                "id_rsa" | "id_ecdsa" | "id_ed25519" | "id_dsa"
            )
        {
            return true;
        }
        // 扩展名规则
        if matches!(
            ext.as_deref(),
            Some("key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx")
        ) {
            return true;
        }
        // 任意 .docker/config.json
        if base == "config.json" && comps.len() >= 2 && comps[comps.len() - 2] == ".docker" {
            return true;
        }
        // /proc/<pid>/environ
        if comps.len() == 3
            && comps[0] == "proc"
            && comps[2] == "environ"
            && !comps[1].is_empty()
            && comps[1].chars().all(|c| c.is_ascii_digit())
        {
            return true;
        }
        // <data_dir>/tls/ 与 <data_dir>/backups/
        if self.is_under_agent_dir(real) {
            return true;
        }
        false
    }
}

/// 软链解析的最大跳数（与内核 ELOOP 同量级）。正常部署远不会接近。
const MAX_SYMLINK_HOPS: usize = 40;

/// 解析一个**写目标**的真实落点（M15-08 P0）。
///
/// 与 [`Policy::classify`] 的 `resolve` 不同：写目标允许尾部的多级目录尚不
/// 存在。规则：
///
/// 1. 整条路径存在 → `canonicalize`（叶子软链跟随到目标）。
/// 2. 叶子是悬空软链 → `read_link` 出目标，按链接所在父目录解析后继续。
/// 3. 其余情况 → 找到**最近存在的祖先**，`canonicalize` 它（祖先软链跟随），
///    再拼上尚不存在的剩余组件。
///
/// 这是文件页写/删/改名与 `is_sensitive_host_path` 共用的唯一解析入口；
/// 软链祖先、软链叶子、`..` 都在这一个函数里归一化，调用方不各写一份。
pub fn resolve_for_write(path: &Path) -> Result<PathBuf, FileError> {
    if path.as_os_str().is_empty() {
        return Err(FileError::NotFound("空路径".into()));
    }
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_HOPS {
        if let Ok(real) = std::fs::canonicalize(&current) {
            return Ok(real);
        }
        // 叶子悬空软链：目标不存在所以 canonicalize 失败，但链接本身可读。
        if let Ok(meta) = std::fs::symlink_metadata(&current)
            && meta.file_type().is_symlink()
        {
            let target = std::fs::read_link(&current).map_err(|err| {
                FileError::Io(format!("{} 读取软链失败：{err}", current.display()))
            })?;
            current = if target.is_absolute() {
                target
            } else {
                current.parent().unwrap_or(Path::new(".")).join(target)
            };
            continue;
        }
        return Ok(resolve_nearest_existing(&current));
    }
    Err(FileError::Io(format!(
        "{} 软链层数过多，无法解析写目标",
        path.display()
    )))
}

/// 从 `path` 往上找到第一个能 canonicalize 的祖先，再拼回剩余组件。
fn resolve_nearest_existing(path: &Path) -> PathBuf {
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = path.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&cursor) {
            let mut out = real;
            for part in suffix.iter().rev() {
                out.push(part);
            }
            return out;
        }
        let Some(name) = cursor.file_name().map(|name| name.to_os_string()) else {
            return lexical_normalize(path);
        };
        let Some(parent) = cursor.parent() else {
            return lexical_normalize(path);
        };
        // 相对路径走到头（parent 为空）：保留词法结果，交给调用方判断。
        if parent.as_os_str().is_empty() {
            return lexical_normalize(path);
        }
        suffix.push(name);
        cursor = parent.to_path_buf();
        if suffix.len() > 256 {
            return lexical_normalize(path);
        }
    }
}

/// 路径的任意祖先或叶子本身是软链吗？（guard 白名单前/内拒绝用）
///
/// 逐个前缀 `symlink_metadata`：命中软链立即 true；某个前缀不存在则后续
/// 组件也不可能存在，返回 false。悬空软链叶子同样算 true。不跟随软链。
pub fn symlink_ancestor_or_leaf(path: &Path) -> bool {
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => {
                prefix.push(Path::new("/"));
                continue;
            }
            Component::Prefix(_) | Component::CurDir => continue,
            Component::ParentDir => {
                prefix.pop();
                continue;
            }
            Component::Normal(part) => prefix.push(part),
        }
        match std::fs::symlink_metadata(&prefix) {
            Ok(meta) if meta.file_type().is_symlink() => return true,
            Ok(_) => {}
            // 不存在或不可读：后续组件不可能存在（悬空软链已在上面命中）。
            Err(_) => return false,
        }
    }
    false
}

/// 只按**宿主**敏感清单判断的公共入口（剧本 `Ownership::check` 用）。
///
/// 与 [`Policy::needs_reauth`] 共用同一份宿主规则与同一个
/// [`resolve_for_write`] 解析：
/// - 没有 data_dir 概念：`<data_dir>/compose|nginx|apps` **不**在这里判断
///   （那三个根由文件页的 `Policy` 负责）；
/// - 返回 `bool`：软链祖先/叶子按真实落点判断，解析失败退化为词法判断。
pub fn is_sensitive_host_path(path: &Path) -> bool {
    if path.as_os_str().is_empty() {
        return false;
    }
    let real = resolve_for_write(path).unwrap_or_else(|_| lexical_normalize(path));
    Policy::is_sensitive_host_target(&real)
}

fn components_lower(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect()
}

fn under(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

/// `comps` 是否以 `parts` 开头（含恰好相等）。
fn prefix(comps: &[String], parts: &[&str]) -> bool {
    comps.len() >= parts.len() && comps.iter().zip(parts).all(|(comp, part)| comp == part)
}

/// 纯词法归一化：不碰磁盘、不解软链。只在 `resolve` 因父目录不存在
/// （或空路径之外）失败时兜底——能让 `/etc/nginx/new/conf` 与
/// `data/nginx/../compose/x` 在新文件尚未落盘时仍被敏感清单认出来。
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push(Path::new("/")),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!(
            "zaobot-files-policy-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn policy_with(data: &Path, roots: Vec<PathBuf>) -> Policy {
        Policy::new(data.to_path_buf(), roots).unwrap()
    }

    #[test]
    fn master_key_is_forbidden_even_when_missing() {
        let data = temp_dir("master");
        let p = policy_with(&data, vec![]);
        let r = p.classify(&data.join("master.key")).unwrap();
        assert!(matches!(r.access, Access::Forbidden(_)));
        assert_eq!(r.access.as_str(), "forbidden");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn zaobot_db_family_is_forbidden() {
        let data = temp_dir("db");
        let p = policy_with(&data, vec![]);
        for name in ["zaobot.db", "zaobot.db-wal", "zaobot.db-shm", "zaobot.lock"] {
            let r = p.classify(&data.join(name)).unwrap();
            assert!(r.access.is_forbidden(), "{name} 应当被禁");
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn selfsigned_key_is_forbidden() {
        let data = temp_dir("tls");
        std::fs::create_dir_all(data.join("tls")).unwrap();
        let p = policy_with(&data, vec![]);
        let r = p.classify(&data.join("tls/selfsigned.key")).unwrap();
        assert!(r.access.is_forbidden());
        // tls 下别的文件不受禁区影响（对人的文件页而言）
        let crt = p.classify(&data.join("tls/selfsigned.crt")).unwrap();
        assert_eq!(crt.access, Access::Free);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn symlink_cannot_route_around_the_forbidden_list() {
        let data = temp_dir("link");
        std::fs::write(data.join("master.key"), b"k").unwrap();
        std::fs::write(data.join("zaobot.db"), b"db").unwrap();
        std::os::unix::fs::symlink(data.join("master.key"), data.join("innocent.txt")).unwrap();
        std::os::unix::fs::symlink(data.join("zaobot.db"), data.join("also-innocent.db")).unwrap();
        let p = policy_with(&data, vec![]);
        assert!(
            p.classify(&data.join("innocent.txt"))
                .unwrap()
                .access
                .is_forbidden()
        );
        assert!(
            p.classify(&data.join("also-innocent.db"))
                .unwrap()
                .access
                .is_forbidden()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn kernel_interfaces_are_read_only() {
        if !Path::new("/proc").exists() {
            eprintln!("跳过：没有 /proc");
            return;
        }
        let data = temp_dir("kernel");
        let p = policy_with(&data, vec![]);
        for path in ["/proc", "/proc/version", "/sys", "/dev/null"] {
            let r = p.classify(Path::new(path)).unwrap();
            assert!(
                matches!(r.access, Access::ReadOnly(_)),
                "{path} 应当是只读：{:?}",
                r.access
            );
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn host_config_root_and_nested_paths_are_host_config() {
        let data = temp_dir("host-data");
        let root = temp_dir("host-root");
        std::fs::create_dir_all(root.join("conf.d")).unwrap();
        std::fs::write(root.join("conf.d/a.conf"), b"x").unwrap();
        let p = policy_with(&data, vec![root.clone()]);
        assert_eq!(
            p.classify(&root.join("conf.d/a.conf")).unwrap().access,
            Access::HostConfig
        );
        assert_eq!(
            p.classify(&root.join("conf.d/new.conf")).unwrap().access,
            Access::HostConfig,
            "尚不存在的子文件也按宿主配置算"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn ordinary_paths_are_free() {
        let data = temp_dir("free");
        let other = temp_dir("free-other");
        let p = policy_with(&data, vec![]);
        assert_eq!(
            p.classify(&other.join("file.txt")).unwrap().access,
            Access::Free
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn nonexistent_parent_is_not_found() {
        let data = temp_dir("nf");
        let p = policy_with(&data, vec![]);
        let err = p
            .classify(Path::new("/tmp/zaobot-files-no-such-parent-xyz/child"))
            .unwrap_err();
        assert!(matches!(err, FileError::NotFound(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn missing_target_resolves_through_its_parent() {
        let data = temp_dir("newfile");
        let dir = temp_dir("newfile-dir");
        let p = policy_with(&data, vec![]);
        let resolved = p.classify(&dir.join("brand-new.txt")).unwrap();
        assert_eq!(
            resolved.real,
            dir.canonicalize().unwrap().join("brand-new.txt")
        );
        assert_eq!(resolved.access, Access::Free);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zaobot_backup_directory_is_forbidden_as_a_tree() {
        let data = temp_dir("backuptree");
        let p = policy_with(&data, vec![]);
        let name = data.file_name().unwrap().to_string_lossy().into_owned();
        let backup = data.parent().unwrap().join(format!("{name}-backups"));
        std::fs::create_dir_all(&backup).unwrap();
        let archive = backup.join("zaobot-backup-x.zaobotbackup");
        std::fs::write(&archive, b"x").unwrap();
        let stage = backup.join("stage");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("master.key"), b"x").unwrap();

        assert!(p.classify(&archive).unwrap().access.is_forbidden());
        assert!(p.classify(&backup).unwrap().access.is_forbidden());
        assert!(
            p.classify(&backup.join("stage/master.key"))
                .unwrap()
                .access
                .is_forbidden(),
            "目录下的任意子路径都不可读，包括明文 master.key"
        );
        // 名字相近的兄弟目录不受影响。
        let sibling = data.parent().unwrap().join(format!("{name}-backups-old"));
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(
            !p.classify(&sibling.join("x"))
                .unwrap()
                .access
                .is_forbidden()
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&backup);
        let _ = std::fs::remove_dir_all(&sibling);
    }

    #[test]
    fn forbidden_paths_are_exact_not_prefixes() {
        let data = temp_dir("newdb");
        let p = policy_with(&data, vec![]);
        // 只有 master.key / zaobot.db* / zaobot.lock 本身是禁区，
        // 名字相近的普通文件不受影响。
        assert!(
            !p.classify(&data.join("zaobot.db-new"))
                .unwrap()
                .access
                .is_forbidden()
        );
        assert!(
            !p.classify(&data.join("master.key.bak"))
                .unwrap()
                .access
                .is_forbidden()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn default_roots_skip_missing_directories() {
        let roots = default_host_config_roots();
        assert!(roots.iter().all(|r| r.is_dir()), "{roots:?}");
    }

    #[test]
    fn agent_secret_shadow_family() {
        let data = temp_dir("secret-shadow");
        let p = policy_with(&data, vec![]);
        for path in [
            "/etc/shadow",
            "/etc/shadow-",
            "/etc/gshadow",
            "/etc/gshadow-",
            "/etc/sudoers",
            "/etc/sudoers.d/90-cloud-init-users",
        ] {
            assert!(p.is_agent_secret(Path::new(path)), "{path} 应当命中");
        }
        assert!(!p.is_agent_secret(Path::new("/etc/passwd")));
        assert!(!p.is_agent_secret(Path::new("/etc/shadow.bak")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_ssl_and_letsencrypt() {
        let data = temp_dir("secret-ssl");
        let p = policy_with(&data, vec![]);
        assert!(p.is_agent_secret(Path::new("/etc/ssl/private/server.key")));
        assert!(p.is_agent_secret(Path::new("/etc/letsencrypt/live/a/privkey.pem")));
        assert!(p.is_agent_secret(Path::new("/etc/letsencrypt/accounts/acme/x/private")));
        assert!(!p.is_agent_secret(Path::new("/etc/letsencrypt/live/a/fullchain.pem")));
        assert!(!p.is_agent_secret(Path::new("/etc/ssl/certs/ca.pem")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_ssh_files_and_public_exceptions() {
        let data = temp_dir("secret-ssh");
        let p = policy_with(&data, vec![]);
        assert!(p.is_agent_secret(Path::new("/root/.ssh/id_ed25519")));
        assert!(p.is_agent_secret(Path::new("/home/u/.ssh/extra")));
        assert!(!p.is_agent_secret(Path::new("/root/.ssh/authorized_keys")));
        assert!(!p.is_agent_secret(Path::new("/root/.ssh/known_hosts")));
        assert!(!p.is_agent_secret(Path::new("/root/.ssh/config")));
        assert!(!p.is_agent_secret(Path::new("/root/.ssh/id_ed25519.pub")));
        assert!(p.is_agent_secret(Path::new("/etc/ssh/ssh_host_ed25519_key")));
        assert!(!p.is_agent_secret(Path::new("/etc/ssh/ssh_host_ed25519_key.pub")));
        // 目录本身不在清单里：`.ssh` 目录名不是文件
        assert!(!p.is_agent_secret(Path::new("/root/.ssh")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_dotfiles_and_id_names() {
        let data = temp_dir("secret-dot");
        let p = policy_with(&data, vec![]);
        for path in [
            "/srv/app/.env",
            "/srv/app/.env.production",
            "/root/.pgpass",
            "/root/.my.cnf",
            "/root/.netrc",
            "/root/.git-credentials",
            "/var/www/.htpasswd",
            "/root/id_rsa",
            "/root/id_ecdsa",
            "/root/id_ed25519",
            "/root/id_dsa",
        ] {
            assert!(p.is_agent_secret(Path::new(path)), "{path} 应当命中");
        }
        assert!(!p.is_agent_secret(Path::new("/srv/app/.envrc")));
        assert!(!p.is_agent_secret(Path::new("/root/id_rsa.pub")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_extension_list() {
        let data = temp_dir("secret-ext");
        let p = policy_with(&data, vec![]);
        for path in [
            "/etc/foo/server.key",
            "/tmp/cert.p12",
            "/tmp/cert.PFX",
            "/tmp/keystore.jks",
            "/tmp/x.keystore",
            "/tmp/vault.kdbx",
        ] {
            assert!(p.is_agent_secret(Path::new(path)), "{path} 应当命中");
        }
        assert!(!p.is_agent_secret(Path::new("/tmp/keyring.pem")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_docker_config_only() {
        let data = temp_dir("secret-docker");
        let p = policy_with(&data, vec![]);
        assert!(p.is_agent_secret(Path::new("/root/.docker/config.json")));
        assert!(!p.is_agent_secret(Path::new("/root/.docker/daemon.json")));
        assert!(!p.is_agent_secret(Path::new("/tmp/config.json")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_proc_environ() {
        let data = temp_dir("secret-proc");
        let p = policy_with(&data, vec![]);
        assert!(p.is_agent_secret(Path::new("/proc/1234/environ")));
        assert!(!p.is_agent_secret(Path::new("/proc/1234/cmdline")));
        assert!(!p.is_agent_secret(Path::new("/proc/self/environ")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_zaobot_tls_and_backups() {
        let data = temp_dir("secret-zaobot");
        std::fs::create_dir_all(data.join("tls")).unwrap();
        std::fs::create_dir_all(data.join("backups/files")).unwrap();
        let p = policy_with(&data, vec![]);
        assert!(p.is_agent_secret(&data.join("tls/selfsigned.crt")));
        assert!(p.is_agent_secret(&data.join("backups/files/x")));
        assert!(!p.is_agent_secret(&data.join("logs/zaobot.log")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn agent_secret_survives_a_symlink() {
        let data = temp_dir("secret-link");
        let home = temp_dir("secret-link-home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(home.join(".ssh/id_rsa"), b"secret").unwrap();
        std::os::unix::fs::symlink(home.join(".ssh/id_rsa"), home.join("readme.txt")).unwrap();
        let p = policy_with(&data, vec![]);
        assert!(p.is_agent_secret(&home.join(".ssh/id_rsa")));
        assert!(p.is_agent_secret(&home.join("readme.txt").canonicalize().unwrap()));
        let err = p.classify_for_agent(&home.join("readme.txt")).unwrap_err();
        assert!(matches!(err, FileError::Secret(_)), "{err:?}");
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn classify_for_agent_keeps_the_human_forbidden_rule() {
        let data = temp_dir("agent-forbidden");
        let p = policy_with(&data, vec![]);
        let err = p.classify_for_agent(&data.join("master.key")).unwrap_err();
        assert_eq!(err.kind(), "forbidden");
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn classify_for_agent_allows_ordinary_files() {
        let data = temp_dir("agent-ok");
        let dir = temp_dir("agent-ok-dir");
        std::fs::write(dir.join("nginx.conf"), b"server {}").unwrap();
        let p = policy_with(&data, vec![]);
        let r = p.classify_for_agent(&dir.join("nginx.conf")).unwrap();
        assert_eq!(r.access, Access::Free);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_entry_keeps_the_link_while_real_follows_it() {
        let data = temp_dir("entry-link");
        let dir = temp_dir("entry-link-dir");
        std::fs::write(dir.join("target.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("target.txt"), dir.join("link.txt")).unwrap();
        let p = policy_with(&data, vec![]);
        let r = p.classify_entry(&dir.join("link.txt")).unwrap();
        assert_eq!(r.real, dir.join("target.txt").canonicalize().unwrap());
        assert_eq!(r.entry, dir.canonicalize().unwrap().join("link.txt"));
        assert_eq!(p.classify(&dir.join("link.txt")).unwrap().real, r.real);
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn private_key_detection_checks_both_markers() {
        assert!(looks_like_private_key(
            "-----BEGIN RSA PRIVATE KEY-----\nabc\n-----END RSA PRIVATE KEY-----"
        ));
        assert!(looks_like_private_key("-----BEGIN PRIVATE KEY-----"));
        assert!(!looks_like_private_key("-----BEGIN CERTIFICATE-----"));
        assert!(!looks_like_private_key("PRIVATE KEY-----"));
        assert!(!looks_like_private_key("hello"));
    }

    // ---------------- M15-08 敏感写入再认证 ----------------

    fn sensitive(p: &Policy, path: &str) -> bool {
        p.needs_reauth(Path::new(path)).unwrap()
    }

    #[test]
    fn reauth_covers_every_documented_family() {
        let data = temp_dir("reauth-families");
        let p = policy_with(&data, vec![]);
        let cases = [
            // cron
            "/etc/crontab",
            "/etc/cron.d/zaobot",
            "/etc/cron.daily/logrotate",
            "/etc/cron.hourly/x",
            "/var/spool/cron/crontabs/root",
            // systemd / init / rc
            "/etc/systemd/system/zaobot.service",
            "/lib/systemd/system/x.service",
            "/usr/lib/systemd/system/x.service",
            "/etc/init.d/nginx",
            "/etc/rc.local",
            "/etc/rc0.d/K01x",
            "/etc/rcS.d/S01x",
            // profile / shell 初始化
            "/etc/profile",
            "/etc/profile.d/zaobot.sh",
            "/etc/bash.bashrc",
            "/etc/environment",
            "/root/.bashrc",
            "/root/.profile",
            "/etc/skel/.bashrc",
            // sudoers
            "/etc/sudoers",
            "/etc/sudoers.d/90-cloud-init-users",
            // PAM / 安全
            "/etc/pam.d/sshd",
            "/etc/security/limits.conf",
            // 动态链接
            "/etc/ld.so.preload",
            "/etc/ld.so.conf",
            "/etc/ld.so.conf.d/x.conf",
            // 包管理
            "/etc/apt/sources.list",
            "/etc/dnf/dnf.conf",
            "/etc/yum.repos.d/x.repo",
            // 账户库
            "/etc/passwd",
            "/etc/shadow",
            "/etc/group",
            "/etc/gshadow",
            "/etc/subuid",
            "/etc/subgid",
            // 挂载 / 内核模块 / 设备
            "/etc/fstab",
            "/etc/crypttab",
            "/etc/modprobe.d/blacklist.conf",
            "/etc/modules-load.d/x.conf",
            "/etc/sysctl.d/99-zaobot.conf",
            "/etc/udev/rules.d/70-x.rules",
            // 网络
            "/etc/hosts",
            "/etc/resolv.conf",
            "/etc/network/interfaces",
            "/etc/netplan/01-netcfg.yaml",
            // authorized_keys（真实路径判断）
            "/root/.ssh/authorized_keys",
            "/home/alice/.ssh/authorized_keys",
            // 服务配置根
            "/etc/ssh/sshd_config",
            "/etc/nginx/nginx.conf",
            "/etc/docker/daemon.json",
            "/etc/letsencrypt/live/a/fullchain.pem",
            "/etc/mysql/my.cnf",
            "/etc/postgresql/16/main/pg_hba.conf",
            "/etc/php/8.3/fpm/php.ini",
            "/etc/fail2ban/jail.local",
            "/etc/ufw/user.rules",
            "/etc/firewalld/firewalld.conf",
            // 本地可执行目录
            "/usr/local/bin/zaobot",
            "/usr/local/sbin/x",
        ];
        for path in cases {
            assert!(sensitive(&p, path), "{path} 应当要求再认证");
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 软链目标落在别处时，用户写的那个敏感路径本身仍要再认证。
    ///
    /// 真实场景：`/etc/resolv.conf` 在 systemd-resolved 机器上指向
    /// `/run/systemd/resolve/stub-resolv.conf`；只按 canonical 路径判会漏掉。
    #[cfg(unix)]
    #[test]
    fn reauth_follows_symlink_back_to_the_sensitive_source_path() {
        let data = temp_dir("reauth-symlink");
        let work = temp_dir("reauth-symlink-work");
        let p = policy_with(&data, vec![]);

        let target = work.join("stub-resolv.conf");
        std::fs::write(&target, b"nameserver 1.1.1.1\n").unwrap();
        let link = work.join("resolv.conf");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        // 软链本身不在敏感清单里，但它的名字是 resolv.conf——按用户意图判。
        // 用 /etc 下的真实软链更容易说明问题，但测试不能写 /etc，因此这里
        // 直接验证「词法路径命中」这一分支：把 link 放在 work 下，词法判否。
        assert!(
            !p.needs_reauth(&link).unwrap(),
            "work 下的 resolv.conf 不是宿主敏感路径"
        );

        // 真正的行为验证：宿主路径是软链时（如 /etc/resolv.conf），
        // canonical 目标不在清单、词法路径在清单，要求再认证。
        let host_link = Path::new("/etc/resolv.conf");
        if host_link.is_symlink() {
            assert!(
                p.needs_reauth(host_link).unwrap(),
                "/etc/resolv.conf 是软链时也必须要求再认证"
            );
        }

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn reauth_ignores_ordinary_paths_and_forbidden_files() {
        let data = temp_dir("reauth-ordinary");
        let other = temp_dir("reauth-ordinary-work");
        let p = policy_with(&data, vec![]);
        for path in [
            "/var/www/html/index.php",
            "/var/www/.htpasswd",
            "/srv/app/config.yml",
            "/etc/hostname",
            "/root/.ssh/known_hosts",
            "/root/.ssh/id_rsa",
            "/home/alice/.ssh/config",
            "/usr/local/share/x",
        ] {
            assert!(!sensitive(&p, path), "{path} 不该要求再认证");
        }
        assert!(!p.needs_reauth(&other.join("plain.txt")).unwrap());
        // 禁区仍由 classify 处理：先 403，不是 400 reauth_required。
        let master = data.join("master.key");
        assert!(!p.needs_reauth(&master).unwrap());
        assert!(p.classify(&master).unwrap().access.is_forbidden());
        assert!(
            !p.needs_reauth(&data.join("zaobot.db")).unwrap(),
            "zaobot.db 是禁区，不走再认证"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn reauth_covers_the_zaobot_compose_nginx_and_apps_roots() {
        let data = temp_dir("reauth-data");
        std::fs::create_dir_all(data.join("compose")).unwrap();
        std::fs::create_dir_all(data.join("nginx")).unwrap();
        std::fs::create_dir_all(data.join("apps/site")).unwrap();
        std::fs::write(data.join("compose/app.yml"), b"x").unwrap();
        std::fs::write(data.join("apps/site/compose.yml"), b"y").unwrap();
        let real = data.canonicalize().unwrap();
        let p = policy_with(&data, vec![]);

        assert!(p.needs_reauth(&real.join("compose/app.yml")).unwrap());
        assert!(p.needs_reauth(&real.join("compose")).unwrap());
        // 尚不存在的目标（父目录也不存在）按词法判断。
        assert!(
            p.needs_reauth(&real.join("compose/new/deep.yml")).unwrap(),
            "compose 下的新文件也要再认证"
        );
        assert!(
            p.needs_reauth(&real.join("nginx/zaobot.conf")).unwrap(),
            "nginx 数据目录下的新文件也要再认证"
        );
        // 应用实例的 compose 根与 compose 同处理。
        assert!(
            p.needs_reauth(&real.join("apps/site/compose.yml")).unwrap(),
            "apps 下的实例 compose 必须再认证"
        );
        assert!(
            p.needs_reauth(&real.join("apps/new/deep.yml")).unwrap(),
            "apps 下尚不存在的文件也要再认证"
        );
        // backups 已纳入敏感写入根，改用普通目录确认不误伤。
        assert!(!p.needs_reauth(&real.join("logs/zaobot.log")).unwrap());
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn reauth_matches_the_data_dir_through_a_symlink_alias() {
        let data = temp_dir("reauth-alias-data");
        let alias_parent = temp_dir("reauth-alias-parent");
        std::fs::create_dir_all(data.join("compose")).unwrap();
        std::fs::create_dir_all(data.join("apps")).unwrap();
        let alias = alias_parent.join("zaobot");
        std::os::unix::fs::symlink(&data, &alias).unwrap();
        // 用软链别名当 data_dir 构造策略：canonical 是真实目录。
        let p = policy_with(&alias, vec![]);
        assert_eq!(p.data_dir, data.canonicalize().unwrap());
        assert!(
            p.needs_reauth(&alias.join("compose/new/deep.yml")).unwrap(),
            "不存在的深层新文件经软链别名也要按 compose 根判断"
        );
        assert!(
            p.needs_reauth(&alias.join("apps/new/deep.yml")).unwrap(),
            "apps 根经软链别名也要命中"
        );
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&alias_parent);
    }

    #[test]
    fn reauth_covers_backups_runtimes_tls_and_waf_roots() {
        let data = temp_dir("reauth-extra");
        for root in ["backups", "runtimes", "tls", "waf"] {
            std::fs::create_dir_all(data.join(root)).unwrap();
        }
        std::fs::create_dir_all(data.join("runtimes/node-v22/bin")).unwrap();
        std::fs::create_dir_all(data.join("waf/rules")).unwrap();
        std::fs::write(data.join("backups/site-1.tar.gz"), b"x").unwrap();
        std::fs::write(data.join("runtimes/node-v22/bin/node"), b"x").unwrap();
        std::fs::write(data.join("tls/selfsigned.crt"), b"x").unwrap();
        std::fs::write(data.join("waf/rules/custom.conf"), b"x").unwrap();
        std::fs::write(data.join("master.key"), b"k").unwrap();
        let real = data.canonicalize().unwrap();
        let p = policy_with(&data, vec![]);

        // 已存在的根本身与文件：写要再认证，读仍是原 Access（文件页要能看）。
        for path in [
            real.join("backups"),
            real.join("backups/site-1.tar.gz"),
            real.join("runtimes"),
            real.join("runtimes/node-v22/bin/node"),
            real.join("tls"),
            real.join("tls/selfsigned.crt"),
            real.join("waf"),
            real.join("waf/rules/custom.conf"),
        ] {
            assert!(
                p.needs_reauth(&path).unwrap(),
                "{} 应当要求再认证",
                path.display()
            );
            assert!(
                !p.classify(&path).unwrap().access.is_forbidden(),
                "{} 不该被读保护",
                path.display()
            );
        }

        // 尚不存在的深层目标：只判写敏感（classify 需要父目录存在，不参与）。
        for path in [
            real.join("backups/new/deep.tar.gz"),
            real.join("runtimes/new/bin/node"),
            real.join("tls/new.pending.key"),
            real.join("waf/rules/new.conf"),
        ] {
            assert!(
                p.needs_reauth(&path).unwrap(),
                "{} 尚不存在也要按词法认出来",
                path.display()
            );
        }

        // 尚不存在的直接子文件仍可 classify（父目录存在），且不是 Forbidden。
        for path in [
            real.join("backups/pending.tar.gz"),
            real.join("tls/pending.crt"),
            real.join("waf/pending.conf"),
        ] {
            assert!(
                !p.classify(&path).unwrap().access.is_forbidden(),
                "{} 不该被读保护",
                path.display()
            );
        }

        // exact 禁区优先：`tls/selfsigned.key` 先 403，不进再认证。
        let key = real.join("tls/selfsigned.key");
        assert!(p.classify(&key).unwrap().access.is_forbidden());
        assert!(!p.needs_reauth(&key).unwrap());

        // master.key 仍是禁区，needs_reauth 返回 false（先 403）。
        let master = real.join("master.key");
        assert!(p.classify(&master).unwrap().access.is_forbidden());
        assert!(!p.needs_reauth(&master).unwrap());

        // 根外相似名字不受影响。
        for name in ["backup-old", "runtimes-old", "tls-old", "waf-old"] {
            let dir = real.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("file.txt"), b"x").unwrap();
            assert!(
                !p.needs_reauth(&dir.join("file.txt")).unwrap(),
                "{name} 不是敏感根，不该要求再认证"
            );
            assert_eq!(
                p.classify(&dir.join("file.txt")).unwrap().access,
                Access::Free
            );
        }

        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn reauth_matches_the_new_roots_through_a_symlink_alias() {
        let data = temp_dir("reauth-alias-extra");
        let alias_parent = temp_dir("reauth-alias-extra-parent");
        for root in ["backups", "runtimes", "tls", "waf"] {
            std::fs::create_dir_all(data.join(root)).unwrap();
        }
        let alias = alias_parent.join("zaobot");
        std::os::unix::fs::symlink(&data, &alias).unwrap();
        let p = policy_with(&alias, vec![]);
        assert_eq!(p.data_dir, data.canonicalize().unwrap());

        for root in ["backups", "runtimes", "tls", "waf"] {
            // 经软链别名给出的深层新文件，解析后落到 canonical 根上。
            assert!(
                p.needs_reauth(&alias.join(root).join("new/deep.conf"))
                    .unwrap(),
                "{root} 根经软链别名也要命中"
            );
            // 词法兜底分支：别名原文不是 canonical 前缀，也要认。
            assert!(
                p.is_sensitive_target(&p.data_dir_lexical.join(root).join("new/deep.conf")),
                "{root} 的词法别名路径也要命中"
            );
        }
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&alias_parent);
    }

    #[test]
    fn reauth_survives_symlinks_and_dotdot() {
        let data = temp_dir("reauth-link-data");
        let work = temp_dir("reauth-link-work");
        std::fs::create_dir_all(data.join("compose")).unwrap();
        std::fs::create_dir_all(data.join("work")).unwrap();
        std::fs::write(data.join("compose/app.yml"), b"x").unwrap();
        std::fs::write(work.join("plain.txt"), b"p").unwrap();
        let p = policy_with(&data, vec![]);

        // 软链指向敏感目标：解析后按真实路径判断。
        std::os::unix::fs::symlink(data.join("compose/app.yml"), work.join("innocent.yml"))
            .unwrap();
        assert!(
            p.needs_reauth(&work.join("innocent.yml")).unwrap(),
            "软链绕不过敏感清单"
        );

        // 敏感目录里的软链指向普通文件：真实目标不敏感，也不要求。
        std::os::unix::fs::symlink(work.join("plain.txt"), data.join("compose/link-out.yml"))
            .unwrap();
        assert!(
            !p.needs_reauth(&data.join("compose/link-out.yml")).unwrap(),
            "按真实目标判断：指向普通文件的软链不敏感"
        );

        // `..` 不绕过：存在与不存在的目标都归一化后再判断。
        assert!(
            p.needs_reauth(&data.join("work/../compose/app.yml"))
                .unwrap()
        );
        assert!(
            p.needs_reauth(&data.join("work/../compose/new.yml"))
                .unwrap()
        );

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn public_host_check_uses_the_shared_list_but_not_the_data_dir() {
        // 剧本 `Ownership::check` 用的入口：只认宿主敏感清单。
        assert!(is_sensitive_host_path(Path::new("/etc/cron.d/zaobot")));
        assert!(is_sensitive_host_path(Path::new("/etc/nginx/nginx.conf")));
        assert!(is_sensitive_host_path(Path::new(
            "/etc/systemd/system/x.service"
        )));
        assert!(is_sensitive_host_path(Path::new(
            "/root/.ssh/authorized_keys"
        )));
        assert!(is_sensitive_host_path(Path::new(
            "/home/alice/.ssh/authorized_keys"
        )));

        // 自由区与普通路径为 false。
        assert!(!is_sensitive_host_path(Path::new("/var/www/html/x.conf")));
        assert!(!is_sensitive_host_path(Path::new("/srv/app/config.yml")));
        assert!(!is_sensitive_host_path(Path::new("/etc/hostname")));
        assert!(!is_sensitive_host_path(Path::new("")));

        // 面板数据目录内部根不归这个函数管（它没有 data_dir）。
        let data = temp_dir("host-path-data");
        std::fs::create_dir_all(data.join("compose")).unwrap();
        std::fs::create_dir_all(data.join("apps")).unwrap();
        assert!(!is_sensitive_host_path(&data.join("compose/app.yml")));
        assert!(!is_sensitive_host_path(&data.join("apps/site/compose.yml")));
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn public_host_check_follows_a_symlink_to_a_sensitive_file() {
        if !Path::new("/etc/hosts").exists() {
            eprintln!("跳过：没有 /etc/hosts");
            return;
        }
        let work = temp_dir("host-path-link");
        std::os::unix::fs::symlink("/etc/hosts", work.join("innocent.txt")).unwrap();
        assert!(
            is_sensitive_host_path(&work.join("innocent.txt")),
            "存在时按真实路径判断，软链绕不过"
        );
        let _ = std::fs::remove_dir_all(&work);
    }

    // ---------------- M15-08 P0：写目标解析 ----------------

    #[test]
    fn resolve_for_write_follows_a_symlinked_ancestor() {
        let data = temp_dir("rw-ancestor-data");
        let work = temp_dir("rw-ancestor-work");
        let p = policy_with(&data, vec![]);

        // `/tmp/.../x -> /etc`：只建链接，不写宿主。
        let x = work.join("x");
        std::os::unix::fs::symlink("/etc", &x).unwrap();
        let target = x.join("cron.d/new");
        let real = resolve_for_write(&target).unwrap();
        let etc = Path::new("/etc").canonicalize().unwrap();
        assert_eq!(
            real,
            etc.join("cron.d/new"),
            "最近存在祖先 canonicalize 后拼剩余组件"
        );
        assert!(
            p.needs_reauth(&target).unwrap(),
            "经软链祖先落到 /etc/cron*"
        );
        assert!(is_sensitive_host_path(&target));
        assert!(
            symlink_ancestor_or_leaf(&target),
            "祖先 x 是软链，guard 必须拒绝"
        );

        // 普通路径经软链祖先仍是普通路径。
        let y = work.join("y");
        std::os::unix::fs::symlink("/var/www", &y).unwrap();
        assert!(!p.needs_reauth(&y.join("html/new.php")).unwrap());
        assert!(!is_sensitive_host_path(&y.join("html/new.php")));

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn dangling_symlink_leaf_resolves_to_its_target() {
        let data = temp_dir("rw-dangling-data");
        let work = temp_dir("rw-dangling-work");
        let p = policy_with(&data, vec![]);

        // 悬空软链：目标不存在（测试绝不写真实 /etc）。
        let link = work.join("link");
        let target = format!("/etc/cron.d/zaobot-m15-{}-new", std::process::id());
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let real = resolve_for_write(&link).unwrap();
        let etc = Path::new("/etc").canonicalize().unwrap();
        assert!(
            real.starts_with(&etc)
                && real.ends_with(format!("cron.d/zaobot-m15-{}-new", std::process::id())),
            "悬空叶子的目标应按父目录解析：{}",
            real.display()
        );
        assert!(p.needs_reauth(&link).unwrap());
        assert!(is_sensitive_host_path(&link));
        assert!(symlink_ancestor_or_leaf(&link), "叶子本身是软链");

        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&work);
    }

    #[test]
    fn symlink_inside_zaobot_data_dir_to_host_config_is_host_sensitive() {
        let data = temp_dir("rw-data-link");
        std::fs::create_dir_all(data.join("compose")).unwrap();
        let link = data.join("compose/link.conf");
        // 数据目录里的软链指向宿主配置：没有 data_dir 概念的守卫也按真实
        // 落点判断；目标存在与否都成立，且不写 /etc。
        std::os::unix::fs::symlink("/etc/nginx/nginx.conf", &link).unwrap();
        assert!(is_sensitive_host_path(&link));
        let p = policy_with(&data, vec![]);
        assert!(p.needs_reauth(&link).unwrap());
        let _ = std::fs::remove_dir_all(&data);

        // 普通站点目录仍然 false。
        assert!(!is_sensitive_host_path(Path::new(
            "/var/www/site/index.php"
        )));
        assert!(!is_sensitive_host_path(Path::new("/srv/app/x.yml")));
    }

    #[test]
    fn symlink_guard_flags_ancestors_leaves_and_dangling_links() {
        let work = temp_dir("rw-guard");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::write(work.join("plain.txt"), b"p").unwrap();

        // 无软链：普通叶子与尚不存在的普通叶子都 false。
        assert!(!symlink_ancestor_or_leaf(&work.join("plain.txt")));
        assert!(!symlink_ancestor_or_leaf(&work.join("sub/new.txt")));

        // 软链祖先。
        let dir_link = work.join("dir-link");
        std::os::unix::fs::symlink("/etc", &dir_link).unwrap();
        assert!(symlink_ancestor_or_leaf(&dir_link.join("cron.d/new")));

        // 软链叶子（目标存在）。
        let file_link = work.join("file-link");
        std::os::unix::fs::symlink(work.join("plain.txt"), &file_link).unwrap();
        assert!(symlink_ancestor_or_leaf(&file_link));

        // 悬空软链叶子。
        let dangling = work.join("dangling");
        std::os::unix::fs::symlink(work.join("missing-target"), &dangling).unwrap();
        assert!(symlink_ancestor_or_leaf(&dangling));

        let _ = std::fs::remove_dir_all(&work);
    }
}
