//! 系统基线：发行版、家族、SELinux、内核、init。纯读 /proc、/sys 与 /etc，不跑命令。

use crate::probe::read_text;
use serde::Serialize;
use std::path::Path;

/// SELinux 运行状态（RHEL / Rocky / Alma / Fedora 核心安全基线）。
///
/// 只读 `/sys/fs/selinux/enforce` 与 `/etc/selinux/config`，绝不执行 `setenforce`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SelinuxMode {
    Enforcing,
    Permissive,
    Disabled,
    NotInstalled,
}

impl SelinuxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforcing => "enforcing",
            Self::Permissive => "permissive",
            Self::Disabled => "disabled",
            Self::NotInstalled => "not_installed",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Enforcing => "强制（Enforcing）",
            Self::Permissive => "宽容（Permissive）",
            Self::Disabled => "已禁用（Disabled）",
            Self::NotInstalled => "未安装",
        }
    }
}

pub struct SysFacts {
    pub hostname: String,
    pub distro: String,
    pub distro_family: String,
    pub selinux: SelinuxMode,
    pub init: String,
    pub kernel: String,
}

pub async fn probe() -> SysFacts {
    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    SysFacts {
        hostname: read_text("/proc/sys/kernel/hostname")
            .or_else(|| read_text("/etc/hostname"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into()),
        distro: parse_distro_name(&os_release),
        distro_family: parse_distro_family(&os_release).into(),
        selinux: probe_selinux(Path::new("/")),
        init: init_name(),
        kernel: read_text("/proc/sys/kernel/osrelease")
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "unknown".into()),
    }
}

/// 从 `/etc/os-release` 文本取 PRETTY_NAME。这是唯一所有主流发行版都认的位置。
pub fn parse_distro_name(text: &str) -> String {
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
            let clean = v.trim().trim_matches('"').trim_matches('\'');
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }
    "未知发行版".into()
}

/// 从 `/etc/os-release` 文本归一化发行版家族：`ubuntu` / `debian` / `rhel` / `unknown`。
pub fn parse_distro_family(text: &str) -> &'static str {
    let mut id = String::new();
    let mut likes: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("ID=") {
            id = v
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_ascii_lowercase();
        } else if let Some(v) = trimmed.strip_prefix("ID_LIKE=") {
            let raw = v.trim().trim_matches('"').trim_matches('\'');
            likes = raw
                .split_whitespace()
                .map(|s| s.to_ascii_lowercase())
                .collect();
        }
    }
    let has_like = |needle: &str| likes.iter().any(|s| s == needle);
    if id == "ubuntu" || has_like("ubuntu") {
        return "ubuntu";
    }
    if id == "debian" || has_like("debian") {
        return "debian";
    }
    if matches!(
        id.as_str(),
        "rhel"
            | "rocky"
            | "almalinux"
            | "centos"
            | "ol"
            | "oracle"
            | "fedora"
            | "anolis"
            | "opencloudos"
    ) || has_like("rhel")
        || has_like("centos")
        || has_like("fedora")
    {
        return "rhel";
    }
    "unknown"
}

/// 只读探测 SELinux 模式。优先读内核实时状态 `/sys/fs/selinux/enforce`，
/// 不可读时回退 `/etc/selinux/config` 判断是禁用还是未安装。
pub fn probe_selinux(root: &Path) -> SelinuxMode {
    let enforce = root.join("sys/fs/selinux/enforce");
    if let Ok(raw) = std::fs::read_to_string(&enforce) {
        return match raw.trim() {
            "1" => SelinuxMode::Enforcing,
            "0" => SelinuxMode::Permissive,
            _ => SelinuxMode::Disabled,
        };
    }
    let config = root.join("etc/selinux/config");
    if let Ok(raw) = std::fs::read_to_string(&config) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(val) = trimmed.strip_prefix("SELINUX=") {
                let mode = val
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'')
                    .to_ascii_lowercase();
                if mode == "disabled" {
                    return SelinuxMode::Disabled;
                }
                // 配置文件写了 enforcing/permissive 但内核没挂载 selinuxfs（如容器或启动参数 selinux=0）
                return SelinuxMode::Disabled;
            }
        }
        return SelinuxMode::Disabled;
    }
    SelinuxMode::NotInstalled
}

/// `/proc/1/comm` 是最诚实的判断：容器里跑 systemd 与不跑，一眼能分开。
fn init_name() -> String {
    read_text("/proc/1/comm")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tmp_root(tag: &str) -> std::path::PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let p = std::env::temp_dir().join(format!(
            "zaobot-discover-sys-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[tokio::test]
    async fn facts_are_filled_on_linux() {
        let f = probe().await;
        assert!(!f.hostname.is_empty());
        assert!(!f.kernel.is_empty());
        // 这两个字段不允许是空串，宁可写 "未知发行版"
        assert!(!f.distro.is_empty());
        assert!(!f.init.is_empty());
        assert!(!f.distro_family.is_empty());
    }

    #[test]
    fn recognizes_rhel_and_debian_families() {
        let rhel = "NAME=\"Red Hat Enterprise Linux\"\nID=\"rhel\"\nID_LIKE=\"fedora\"\nPRETTY_NAME=\"Red Hat Enterprise Linux 9.4 (Plow)\"\n";
        assert_eq!(parse_distro_family(rhel), "rhel");
        assert_eq!(
            parse_distro_name(rhel),
            "Red Hat Enterprise Linux 9.4 (Plow)"
        );

        let rocky = "ID=\"rocky\"\nID_LIKE=\"rhel centos fedora\"\n";
        assert_eq!(parse_distro_family(rocky), "rhel");

        let alma = "ID=\"almalinux\"\nID_LIKE=\"rhel centos fedora\"\n";
        assert_eq!(parse_distro_family(alma), "rhel");

        let anolis = "ID=\"anolis\"\nID_LIKE=\"rhel fedora centos\"\n";
        assert_eq!(parse_distro_family(anolis), "rhel");

        let opencloud = "ID=\"opencloudos\"\n";
        assert_eq!(parse_distro_family(opencloud), "rhel");

        let debian = "ID=debian\nPRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\n";
        assert_eq!(parse_distro_family(debian), "debian");

        let ubuntu = "ID=ubuntu\nID_LIKE=debian\n";
        assert_eq!(parse_distro_family(ubuntu), "ubuntu");

        let alpine = "ID=alpine\n";
        assert_eq!(parse_distro_family(alpine), "unknown");
    }

    #[test]
    fn probes_selinux_states_from_root() {
        let r = tmp_root("none");
        assert_eq!(probe_selinux(&r), SelinuxMode::NotInstalled);
        let _ = std::fs::remove_dir_all(&r);

        let r = tmp_root("enforcing");
        std::fs::create_dir_all(r.join("sys/fs/selinux")).unwrap();
        std::fs::write(r.join("sys/fs/selinux/enforce"), "1\n").unwrap();
        assert_eq!(probe_selinux(&r), SelinuxMode::Enforcing);
        let _ = std::fs::remove_dir_all(&r);

        let r = tmp_root("permissive");
        std::fs::create_dir_all(r.join("sys/fs/selinux")).unwrap();
        std::fs::write(r.join("sys/fs/selinux/enforce"), "0\n").unwrap();
        assert_eq!(probe_selinux(&r), SelinuxMode::Permissive);
        let _ = std::fs::remove_dir_all(&r);

        let r = tmp_root("disabled");
        std::fs::create_dir_all(r.join("etc/selinux")).unwrap();
        std::fs::write(r.join("etc/selinux/config"), "SELINUX=disabled\n").unwrap();
        assert_eq!(probe_selinux(&r), SelinuxMode::Disabled);
        let _ = std::fs::remove_dir_all(&r);
    }
}
