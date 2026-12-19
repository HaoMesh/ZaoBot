//! 系统服务的单元类型与保护名单（M22-02）。
//!
//! 这里是**唯一来源**：动作层、`/api/services` 只读接口与前端拿到的
//! `protected` / `protected_reason` 都必须来自同一个函数，页面不复制名单。
//!
//! 为什么动作层还要再拒一次：保护规则不能只靠界面禁用按钮。自定义剧本、
//! 直接调用 `/playbooks/{id}/run` 或未来新增的入口都可能绕过前端；拒绝必须
//! 发生在任何 `systemctl` 之前，预演也不例外（预演也要让用户看到「这个单元
//! 面板不会动」）。

/// 只接受某一个单元类型后缀。服务页只管理 `.service`。
pub const SERVICE_SUFFIX: &str = ".service";

/// systemd 认识的单元类型后缀。`ServiceUnit` 用它实现「恰好一个后缀」；
/// `classify` 用它把 `ssh.socket`、`docker.socket`、`systemd-journald.socket`
/// 还原成基名再匹配保护名单。
const KNOWN_SUFFIXES: &[&str] = &[
    ".service",
    ".socket",
    ".mount",
    ".target",
    ".timer",
    ".scope",
    ".device",
    ".slice",
    ".swap",
    ".path",
    ".automount",
    ".snapshot",
    ".busname",
];

/// 服务动作只接受**恰好一个 `.service` 后缀**的单元名。
///
/// 与 `zaobot_tools::UnitName` 的分工：`UnitName` 仍是 Agent 工具与只读
/// journal/show 的宽松类型；本类型更窄，只给服务页的受控动作与
/// `/api/services/{unit}`、`/logs` 使用，避免影响既有工具。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceUnit(String);

impl ServiceUnit {
    pub fn new(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("单元名不能为空".into());
        }
        if s.len() > 128 {
            return Err("单元名过长（上限 128）".into());
        }
        if s.starts_with('-') {
            return Err("单元名不能以 - 开头（会被 systemctl 当成选项）".into());
        }
        for c in s.chars() {
            let ok = c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '@' | '-');
            if !ok {
                return Err(format!("单元名含非法字符 `{c}`"));
            }
        }
        let Some(stem) = s.strip_suffix(SERVICE_SUFFIX) else {
            return Err(
                "只接受 .service 单元（例如 nginx.service）；.socket/.mount/.target/.timer 等不在服务页管理"
                    .into(),
            );
        };
        if stem.is_empty() {
            return Err("单元名缺少 .service 之前的名称".into());
        }
        if KNOWN_SUFFIXES.iter().any(|suffix| stem.ends_with(suffix)) {
            return Err("单元名只能有一个 .service 后缀（例如 nginx.service）".into());
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// 保护判定结果。`reason` 只会在 `protected == true` 时出现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceProtection {
    pub protected: bool,
    pub reason: Option<&'static str>,
}

impl ServiceProtection {
    const fn allowed() -> Self {
        Self {
            protected: false,
            reason: None,
        }
    }

    const fn denied(reason: &'static str) -> Self {
        Self {
            protected: true,
            reason: Some(reason),
        }
    }
}

fn base_name(unit: &str) -> &str {
    let trimmed = unit.trim();
    for suffix in KNOWN_SUFFIXES {
        if let Some(base) = trimmed.strip_suffix(suffix) {
            return base;
        }
    }
    trimmed
}

/// 保护名单（denylist）。名单外的任意 **service** unit 允许动作；
/// 安全门槛仍是登录 + 当前密码 + 保护名单 + 确认 + 审计。
///
/// `.socket` 变体按基名匹配：`ssh.socket`、`docker.socket`、
/// `systemd-*.socket` 都会命中，即使当前动作层只接受 `.service`。
pub fn classify(unit: &str) -> ServiceProtection {
    let base = base_name(unit);

    if base == "zaobot" {
        return ServiceProtection::denied(
            "面板自身服务受保护：启停/禁用会关闭管理入口；请通过面板的升级或重启流程处理",
        );
    }
    if base == "ssh" || base == "sshd" || base.starts_with("ssh@") || base.starts_with("sshd@") {
        return ServiceProtection::denied(
            "SSH 是远程入口（含 ssh@/sshd@ 连接实例），面板拒绝对其启停；需要改配置请用「安全 → SSH」页，改完用 sshd -t 校验后手动 reload",
        );
    }
    if base == "systemd" || base.starts_with("systemd-") {
        return ServiceProtection::denied(
            "systemd 核心组件受保护：停止或禁用会破坏整个服务管理器，面板拒绝该动作",
        );
    }
    if base == "dbus" || base == "dbus-broker" {
        return ServiceProtection::denied(
            "D-Bus 是 systemd 的通信总线，启停会让 systemctl 失去连接，面板拒绝该动作",
        );
    }
    if matches!(
        base,
        "network" | "networking" | "NetworkManager" | "networkd-dispatcher" | "wpa_supplicant"
    ) {
        return ServiceProtection::denied(
            "网络管理服务受保护：启停可能切断面板与 SSH 连接，面板拒绝该动作",
        );
    }
    if matches!(
        base,
        "firewalld"
            | "ufw"
            | "nftables"
            | "iptables"
            | "ip6tables"
            | "iptables-persistent"
            | "netfilter-persistent"
    ) {
        return ServiceProtection::denied(
            "防火墙服务受保护：启停可能暴露或切断端口；请用「安全 → 防火墙」页管理规则",
        );
    }
    if base == "auditd" {
        return ServiceProtection::denied("审计服务受保护：停止会丢失审计证据，面板拒绝该动作");
    }
    if base == "getty"
        || base == "console-getty"
        || base.starts_with("getty@")
        || base.starts_with("serial-getty@")
    {
        return ServiceProtection::denied(
            "控制台/终端登录服务受保护：启停会断开本地会话，面板拒绝该动作",
        );
    }
    if matches!(base, "docker" | "containerd" | "podman") {
        return ServiceProtection::denied(
            "容器运行时受保护：启停会影响所有容器与面板的容器功能；容器请用「容器」页的受控动作",
        );
    }

    ServiceProtection::allowed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_unit_requires_exactly_one_service_suffix() {
        for good in ["nginx.service", "php8.2-fpm.service", "getty@tty1.service"] {
            assert_eq!(ServiceUnit::new(good).unwrap().as_str(), good);
        }
        for (bad, want) in [
            ("nginx", "只接受 .service"),
            ("nginx.socket", "只接受 .service"),
            ("data.mount", "只接受 .service"),
            ("multi-user.target", "只接受 .service"),
            ("backup.timer", "只接受 .service"),
            ("session.scope", "只接受 .service"),
            ("nginx.service.service", "只能有一个 .service"),
            ("foo.socket.service", "只能有一个 .service"),
            (".service", "缺少 .service 之前的名称"),
            ("", "不能为空"),
            ("-nginx.service", "不能以 - 开头"),
            ("nginx; rm -rf /", "非法字符"),
            ("../etc/passwd.service", "非法字符"),
            ("nginx service", "非法字符"),
        ] {
            let err = ServiceUnit::new(bad).expect_err(bad).to_string();
            assert!(err.contains(want), "{bad}: 期望包含 `{want}`，实际 {err}");
        }
    }

    #[test]
    fn protected_service_units_cover_the_design_list_and_socket_variants() {
        for unit in [
            "zaobot.service",
            "ssh.service",
            "sshd.service",
            "ssh.socket",
            "sshd@session-1.service",
            "ssh@0.service",
            "sshd@.service",
            "systemd-journald.service",
            "systemd-logind.socket",
            "dbus.service",
            "dbus-broker.service",
            "network.service",
            "networking.service",
            "NetworkManager.service",
            "networkd-dispatcher.service",
            "wpa_supplicant.service",
            "firewalld.service",
            "ufw.service",
            "nftables.service",
            "iptables.service",
            "ip6tables.service",
            "iptables-persistent.service",
            "netfilter-persistent.service",
            "auditd.service",
            "getty.service",
            "getty@tty1.service",
            "console-getty.service",
            "serial-getty@ttyS0.service",
            "docker.service",
            "docker.socket",
            "containerd.service",
            "podman.service",
            "containerd.socket",
        ] {
            let p = classify(unit);
            assert!(p.protected, "{unit} 应在保护名单里");
            assert!(p.reason.is_some(), "{unit} 必须给出原因");
        }
    }

    #[test]
    fn ordinary_services_are_allowed() {
        for unit in [
            "nginx.service",
            "php8.2-fpm.service",
            "redis-server.service",
            "myapp@blue.service",
            "ssh-keygen.service",
            "sshd-keygen.service",
            "ssh-keysign.service",
            "docker-compose-thing.service",
        ] {
            let p = classify(unit);
            assert!(!p.protected, "{unit} 不该被保护名单命中");
            assert!(p.reason.is_none());
        }
    }
}
