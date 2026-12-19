//! 环境探测。回答一个问题：**这台机器上已经有什么，归谁管。**
//!
//! 面板不是「装到全新机器上」才算数的产品。真实场景是：一台跑了三年的
//! Debian，nginx 有七八个站点、docker 有十几个容器、mysql 里躺着业务库。
//! 面板要做的第一件事不是接管，是**认清哪些不能碰**。
//!
//! 三条设计原则：
//!
//! 1. **只读**。探测过程不写任何文件、不改任何服务状态、不连任何数据库。
//!    用的是 `command -v` 级别的信息 + 读配置文件 + `systemctl is-active`。
//! 2. **不猜归属**。归属来自数据库里的纳管记录，不来自「这个文件长得像我们写的」。
//!    猜错一次就是往别人的生产配置里写东西。
//! 3. **单点失败不扩散**。某个组件探测失败只影响它自己那条记录，写成
//!    `notes: ["探测失败：..."]`。面板不该因为机器上有个奇怪的 php 版本就起不来。
//!
//! 探测结果的含义只有两个值：`ZaoBot`（我们管）与 `Host`（宿主管，只读观测）。

pub mod cert;
pub mod container;
pub mod database;
pub mod php;
pub mod probe;
pub mod security;
pub mod system;
pub mod webserver;

use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use zaobot_tools::CommandRunner;

/// 纳管记录：组件 kind → ZaoBot 精确拥有的路径。
///
/// 这个值**只从数据库来**。探测绝不靠「文件长得像我们写的」来推断归属，
/// 猜错一次就是往别人的生产配置里写东西。
#[derive(Debug, Clone, Default)]
pub struct Adopted(HashMap<String, Vec<String>>);

impl Adopted {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, kind: impl Into<String>, paths: Vec<String>) {
        self.0.insert(kind.into(), paths);
    }

    pub fn has(&self, kind: &str) -> bool {
        self.0.contains_key(kind)
    }

    pub fn paths(&self, kind: &str) -> Vec<String> {
        self.0.get(kind).cloned().unwrap_or_default()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// 一个组件的归属。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Managed {
    /// 面板纳管：可以改配置、可以启停、剧本可以写它的路径
    ZaoBot,
    /// 宿主管理：只读观测，脚本不得写它的配置
    Host,
}

impl Managed {
    pub fn is_zaobot(self) -> bool {
        matches!(self, Self::ZaoBot)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub name: String,
    pub detail: String,
    /// enabled / disabled / running / stopped / unknown
    pub status: String,
}

impl Item {
    pub fn new(
        name: impl Into<String>,
        detail: impl Into<String>,
        status: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            detail: detail.into(),
            status: status.into(),
        }
    }
}

/// 一个被探测到的组件。
#[derive(Debug, Clone, Serialize)]
pub struct Component {
    /// 稳定标识，前端与纳管接口都按它索引
    pub kind: &'static str,
    pub label: &'static str,
    /// 机器上装了吗
    pub present: bool,
    /// 服务在跑吗；无服务概念的组件为 None
    pub running: Option<bool>,
    pub version: Option<String>,
    /// 可执行文件绝对路径。纳管时要执行它，用绝对路径避免 PATH 差异。
    pub binary: Option<String>,
    /// 配置根目录（宿主视角）
    pub config_root: Option<String>,
    /// 主配置文件绝对路径（`nginx -t` 要它）
    pub main_config: Option<String>,
    /// 与该二进制/主配置对应的 systemd 单元（不带 `.service` 后缀）。
    /// 用于保证校验和重载指向同一个实例；探测不到时留空。
    pub service_unit: Option<String>,
    /// systemd 单元 ExecStart 里实际执行的二进制路径。
    /// 与 `binary` 不一致时不得绑定该单元。
    pub service_binary: Option<String>,
    /// systemd 单元 ExecStart 里 `-c` 指定的主配置（若有）。
    /// 与 `main_config` 不一致时不得绑定该单元。
    pub service_main_config: Option<String>,
    /// 站点配置清单目录（宿主的）。导入功能从这里列出可导入的站。
    ///
    /// 优先用 include 里**真实出现**的目录（宝塔是 `vhost/nginx`），
    /// 而不是硬拼 `{config_root}/sites-available`——宝塔上那个目录根本不存在，
    /// 拿它去列站点会得出「一个站都没有」的错误结论。
    /// 取不到才退 Debian 惯例的 `sites-available`；Apache 留 `None`。
    pub site_dir: Option<String>,
    pub managed: Managed,
    /// 一句话现状，直接给界面用
    pub summary: String,
    pub items: Vec<Item>,
    pub notes: Vec<String>,
    /// 该组件配置占用的路径。**一律**进「禁止直接写入」集合，
    /// 与归属无关——纳管了 nginx 也不代表能改 `sites-available` 里别人的站点。
    pub config_paths: Vec<String>,
    /// 纳管后 ZaoBot 精确拥有的路径（白名单）。
    /// 判定顺序是白名单优先于黑名单，这样 `/etc/nginx/conf.d/00-zaobot.conf`
    /// 能写在 `/etc/nginx` 这个禁区里。
    pub zaobot_paths: Vec<String>,
    /// 面板对它**能做**什么（人话，界面直接展示）
    pub can: Vec<String>,
    /// 面板对它**不能做**什么，以及为什么
    pub cannot: Vec<String>,
}

impl Component {
    pub fn absent(kind: &'static str, label: &'static str) -> Self {
        Self {
            kind,
            label,
            present: false,
            running: None,
            version: None,
            binary: None,
            config_root: None,
            main_config: None,
            service_unit: None,
            service_binary: None,
            service_main_config: None,
            site_dir: None,
            managed: Managed::Host,
            summary: "未安装".into(),
            items: Vec::new(),
            notes: Vec::new(),
            config_paths: Vec::new(),
            zaobot_paths: Vec::new(),
            can: Vec::new(),
            cannot: Vec::new(),
        }
    }
}

/// nginx 实例身份。校验与重载必须共用同一份身份，避免「校验 A、重载 B」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxIdentity {
    /// 探测到的实例二进制绝对路径。
    pub binary: String,
    /// 探测到的主配置绝对路径。
    pub main_config: String,
    /// 与该实例绑定的 systemd 单元名。
    pub service_unit: String,
    /// 单元 ExecStart 的二进制路径，必须与该实例二进制一致。
    pub service_binary: String,
    /// 单元 ExecStart 指定的主配置；为空表示沿用二进制编译默认配置。
    pub service_main_config: Option<String>,
}

impl NginxIdentity {
    /// 从探测结果构造身份。任一字段缺失都拒绝绑定：宁可明确失败，
    /// 也不能回退到 PATH 里的 `nginx` 或硬编码的 `nginx.service`。
    pub fn from_component(component: &Component) -> Result<Self, String> {
        let mut missing = Vec::new();
        let binary = match component.binary.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => {
                missing.push("二进制绝对路径");
                String::new()
            }
        };
        let main_config = match component.main_config.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => {
                missing.push("主配置");
                String::new()
            }
        };
        let service_unit = match component.service_unit.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => {
                missing.push("systemd unit");
                String::new()
            }
        };
        let service_binary = match component.service_binary.as_deref().map(str::trim) {
            Some(value) if !value.is_empty() => value.to_string(),
            _ => {
                missing.push("systemd 单元 ExecStart 二进制");
                String::new()
            }
        };
        if !missing.is_empty() {
            return Err(format!(
                "nginx 实例身份不完整（缺 {}）；为避免校验一个实例、重载另一个实例，已拒绝修改。",
                missing.join("、")
            ));
        }
        Ok(Self {
            binary,
            main_config,
            service_unit,
            service_binary,
            service_main_config: component
                .service_main_config
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
        })
    }

    /// 用这个实例的二进制与主配置执行校验，不依赖 PATH 或编译默认配置。
    pub fn test_args(&self) -> Vec<String> {
        vec!["-t".into(), "-c".into(), self.main_config.clone()]
    }

    /// 用同一实例绑定的 systemd 单元重载。
    pub fn reload_args(&self) -> Vec<String> {
        vec!["reload".into(), self.service_unit.clone()]
    }

    /// 单元 ExecStart 必须指向同一个二进制；否则拒绝绑定，避免校验 A、重载 B。
    pub fn ensure_matches_unit(&self) -> Result<(), String> {
        if !same_path(&self.binary, &self.service_binary) {
            return Err(format!(
                "nginx 实例身份不一致：探测二进制 {} 与 systemd 单元 {} 的 ExecStart {} 不是同一个可执行文件。",
                self.binary, self.service_unit, self.service_binary
            ));
        }
        if let Some(config) = &self.service_main_config
            && !same_path(&self.main_config, config)
        {
            return Err(format!(
                "nginx 实例身份不一致：探测主配置 {} 与 systemd 单元 {} 的 ExecStart 配置 {} 不同。",
                self.main_config, self.service_unit, config
            ));
        }
        Ok(())
    }
}

/// 路径相同即认为同一实例；符号链接视文件系统情况尽量 canonicalize。
/// 假路径（测试环境）按字符串比较。
fn same_path(left: &str, right: &str) -> bool {
    left == right
        || matches!(
            (
                std::fs::canonicalize(left).ok(),
                std::fs::canonicalize(right).ok()
            ),
            (Some(a), Some(b)) if a == b
        )
}

/// 一次扫描的完整结果。
#[derive(Debug, Clone, Serialize)]
pub struct Inventory {
    pub scanned_at: i64,
    pub hostname: String,
    pub distro: String,
    pub distro_family: String,
    pub selinux: system::SelinuxMode,
    pub init: String,
    pub kernel: String,
    pub components: Vec<Component>,
}

impl Inventory {
    pub fn get(&self, kind: &str) -> Option<&Component> {
        self.components.iter().find(|c| c.kind == kind)
    }

    /// 所有「别人家的配置目录」。这是剧本写操作的禁区。
    ///
    /// 只收 `present == true` 的：没装的组件不该凭空占住 `/etc/nginx`。
    /// 注意这里**不按归属过滤**——就算 nginx 已经纳管，`/etc/nginx`
    /// 里仍然有别人的站点，仍然不能随便写。
    pub fn host_roots(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .components
            .iter()
            .filter(|c| c.present)
            .flat_map(|c| c.config_paths.iter().cloned())
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// ZaoBot 精确拥有的路径。白名单，优先于禁区判定。
    pub fn zaobot_roots(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .components
            .iter()
            .flat_map(|c| c.zaobot_paths.iter().cloned())
            .collect();
        v.sort();
        v.dedup();
        v
    }
}

/// 扫描这台机器。
///
/// `adopted` 是数据库里的纳管记录。**归属只从这里来**——
/// 探测负责发现「有什么」，不负责判断「归谁」。
pub async fn scan(runner: Arc<dyn CommandRunner>, adopted: Arc<Adopted>) -> Inventory {
    let sys = system::probe().await;

    let (nginx, apache, php, db, docker, certs) = tokio::join!(
        webserver::probe_nginx(runner.clone(), adopted.clone()),
        webserver::probe_apache(runner.clone(), adopted.clone()),
        php::probe(runner.clone(), adopted.clone()),
        database::probe(runner.clone(), adopted.clone()),
        container::probe(runner.clone(), adopted.clone()),
        cert::probe(runner.clone()),
    );

    let mut components = vec![nginx, apache];
    components.extend(php);
    components.extend(db);
    components.push(docker);
    components.push(certs);

    Inventory {
        scanned_at: now(),
        hostname: sys.hostname,
        distro: sys.distro,
        distro_family: sys.distro_family,
        selinux: sys.selinux,
        init: sys.init,
        kernel: sys.kernel,
        components,
    }
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nginx_component(
        binary: Option<&str>,
        main_config: Option<&str>,
        service_unit: Option<&str>,
    ) -> Component {
        let mut component = Component::absent("nginx", "Nginx");
        component.present = true;
        component.binary = binary.map(str::to_string);
        component.main_config = main_config.map(str::to_string);
        component.service_unit = service_unit.map(str::to_string);
        // 默认 ExecStart 与探测二进制一致；不一致的用例单独改这个字段。
        component.service_binary = binary.map(str::to_string);
        component
    }

    #[test]
    fn nginx_identity_requires_complete_probe_data() {
        let cases = [
            (
                nginx_component(None, Some("/etc/nginx/nginx.conf"), Some("nginx")),
                "二进制绝对路径",
            ),
            (
                nginx_component(Some("/usr/sbin/nginx"), None, Some("nginx")),
                "主配置",
            ),
            (
                nginx_component(Some("/usr/sbin/nginx"), Some("/etc/nginx/nginx.conf"), None),
                "systemd unit",
            ),
            (
                nginx_component(Some("  "), Some("/etc/nginx/nginx.conf"), Some("nginx")),
                "二进制绝对路径",
            ),
            (
                {
                    let mut component = nginx_component(
                        Some("/usr/sbin/nginx"),
                        Some("/etc/nginx/nginx.conf"),
                        Some("nginx"),
                    );
                    component.service_binary = None;
                    component
                },
                "systemd 单元 ExecStart 二进制",
            ),
        ];
        for (component, missing) in cases {
            let error = NginxIdentity::from_component(&component).unwrap_err();
            assert!(error.contains(missing), "{error}");
            assert!(error.contains("校验一个实例、重载另一个实例"), "{error}");
        }
    }

    #[test]
    fn nginx_identity_binds_test_and_reload_to_same_instance() {
        let identity = NginxIdentity::from_component(&nginx_component(
            Some("/opt/openresty/nginx/sbin/nginx"),
            Some("/opt/openresty/nginx/conf/nginx.conf"),
            Some("nginx-openresty"),
        ))
        .unwrap();
        assert_eq!(identity.binary, "/opt/openresty/nginx/sbin/nginx");
        assert_eq!(
            identity.test_args(),
            vec!["-t", "-c", "/opt/openresty/nginx/conf/nginx.conf"]
        );
        assert_eq!(identity.reload_args(), vec!["reload", "nginx-openresty"]);

        let other = NginxIdentity::from_component(&nginx_component(
            Some("/usr/sbin/nginx"),
            Some("/etc/nginx/nginx.conf"),
            Some("nginx"),
        ))
        .unwrap();
        assert_ne!(identity, other, "不同实例身份必须可区分");
        assert_ne!(
            identity.reload_args(),
            other.reload_args(),
            "重载单元不能跨实例复用"
        );
    }

    #[test]
    fn nginx_identity_rejects_unit_pointing_to_another_binary_or_config() {
        let mut component = nginx_component(
            Some("/usr/local/nginx/sbin/nginx"),
            Some("/usr/local/nginx/conf/nginx.conf"),
            Some("nginx"),
        );
        let identity = NginxIdentity::from_component(&component).unwrap();
        assert!(identity.ensure_matches_unit().is_ok());

        component.service_binary = Some("/usr/sbin/nginx".into());
        let mismatch = NginxIdentity::from_component(&component).unwrap();
        let error = mismatch.ensure_matches_unit().unwrap_err();
        assert!(error.contains("不是同一个可执行文件"), "{error}");

        component.service_binary = Some("/usr/local/nginx/sbin/nginx".into());
        component.service_main_config = Some("/etc/nginx/nginx.conf".into());
        let mismatch = NginxIdentity::from_component(&component).unwrap();
        let error = mismatch.ensure_matches_unit().unwrap_err();
        assert!(error.contains("ExecStart 配置"), "{error}");
    }
}
