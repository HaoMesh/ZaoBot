//! compose 安全检查（ADR-025 §1.3）。
//!
//! 这是应用商店的核心边界：catalog 是随发布签名走的内置文件，但**仍然**
//! 要在每次部署前重新检查渲染结果。原因不是不相信 catalog，而是：
//! 占位符替换、后续版本追加条目、用户参数都可能把一份「看起来无害」的
//! compose 变成特权容器。检查发生在 `up` 之前，失败就不写任何东西。
//!
//! 拒绝清单：
//! - `privileged`、`network_mode: host`、`pid/ipc: host`
//! - `cap_add` 白名单之外（只允许 `NET_BIND_SERVICE`）
//! - `devices`、`sysctls`、`security_opt`、`build`、`extends`、`include`
//! - 匿名卷、tmpfs、任何宿主绑定挂载，除非落在
//!   `<data_dir>/apps/<instance>/data/**`
//! - 命名卷必须已在 manifest.volumes 登记，且不得用 `external`/`name`/驱动改写
//! - 镜像必须带固定 tag 或 digest，禁止 `latest`

use serde_yaml::{Mapping, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use zaobot_docker::{ImageRef, VolumeName};

/// 允许的 Linux capabilities。ADR-025 只放行绑定低端端口的能力。
pub const CAP_ADD_ALLOWLIST: &[&str] = &["NET_BIND_SERVICE"];

/// compose 里可接受的顶层字段。`configs`/`secrets` 会把宿主文件挂进容器，
/// 本期不需要，直接拒绝比逐条判断安全。
const TOP_LEVEL_ALLOWED: &[&str] = &["services", "volumes", "networks", "name"];

/// 从 compose 里读出的事实：预演摘要、端口清单都从这里来。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeFacts {
    pub services: Vec<String>,
    pub images: Vec<String>,
    pub volumes: Vec<String>,
    pub host_ports: Vec<u16>,
}

impl ComposeFacts {
    fn push_service(&mut self, name: &str) {
        if !self.services.iter().any(|s| s == name) {
            self.services.push(name.to_string());
        }
    }

    fn push_image(&mut self, image: &str) {
        if !self.images.iter().any(|s| s == image) {
            self.images.push(image.to_string());
        }
    }

    fn push_volume(&mut self, name: &str) {
        if !self.volumes.iter().any(|s| s == name) {
            self.volumes.push(name.to_string());
        }
    }

    fn push_port(&mut self, port: u16) {
        if !self.host_ports.contains(&port) {
            self.host_ports.push(port);
        }
    }
}

/// 检查一份**已经用参数值替换过占位符**的 compose。
///
/// `manifest_volumes` 是卷白名单；`instance` 决定允许的绑定挂载根。
pub fn check_compose(
    compose: &str,
    data_dir: &str,
    instance: &str,
    manifest_volumes: &[String],
) -> Result<ComposeFacts, String> {
    let root: Value =
        serde_yaml::from_str(compose).map_err(|e| format!("compose YAML 解析失败：{e}"))?;
    let root_map = root
        .as_mapping()
        .ok_or_else(|| "compose 顶层必须是映射".to_string())?;

    for (k, _) in root_map {
        let Some(key) = k.as_str() else {
            return Err("compose 顶层键必须是字符串".to_string());
        };
        if !TOP_LEVEL_ALLOWED.contains(&key) {
            return Err(format!(
                "compose 顶层字段 `{key}` 不在允许范围（只允许 services/volumes/networks/name）"
            ));
        }
    }

    let services = field(root_map, "services")
        .and_then(Value::as_mapping)
        .ok_or_else(|| "compose 缺少 services 映射".to_string())?;
    if services.is_empty() {
        return Err("compose 的 services 为空".to_string());
    }

    let base = normalize_abs(data_dir)?
        .join("apps")
        .join(instance)
        .join("data");

    let mut facts = ComposeFacts::default();

    for (svc_key, svc_val) in services {
        let name = svc_key
            .as_str()
            .ok_or_else(|| "service 名必须是字符串".to_string())?;
        let svc = svc_val
            .as_mapping()
            .ok_or_else(|| format!("service `{name}` 必须是映射"))?;
        check_service(name, svc, &base, manifest_volumes, &mut facts)?;
        facts.push_service(name);
    }

    check_volume_definitions(root_map, manifest_volumes)?;
    Ok(facts)
}

fn check_service(
    name: &str,
    svc: &Mapping,
    base: &Path,
    manifest_volumes: &[String],
    facts: &mut ComposeFacts,
) -> Result<(), String> {
    for forbidden in ["build", "extends", "include", "volumes_from"] {
        if field(svc, forbidden).is_some() {
            return Err(format!(
                "service `{name}` 使用了禁用字段 `{forbidden}`（ADR-025 §1.3）"
            ));
        }
    }

    if let Some(v) = field(svc, "privileged")
        && !matches!(v, Value::Bool(false) | Value::Null)
    {
        return Err(format!("service `{name}` 不能使用 privileged"));
    }

    for key in ["network_mode", "pid", "ipc"] {
        if let Some(Value::String(v)) = field(svc, key)
            && v.trim().eq_ignore_ascii_case("host")
        {
            return Err(format!(
                "service `{name}` 不能使用 `{key}: host`（共享宿主命名空间）"
            ));
        }
    }

    if let Some(v) = field(svc, "cap_add") {
        let caps = v
            .as_sequence()
            .ok_or_else(|| format!("service `{name}` 的 cap_add 必须是数组"))?;
        for cap in caps {
            let cap = cap
                .as_str()
                .ok_or_else(|| format!("service `{name}` 的 cap_add 项必须是字符串"))?;
            let normalized = cap.trim().to_ascii_uppercase();
            if !CAP_ADD_ALLOWLIST.contains(&normalized.as_str()) {
                return Err(format!(
                    "service `{name}` 的 cap_add `{cap}` 不在白名单（只允许 {}）",
                    CAP_ADD_ALLOWLIST.join(",")
                ));
            }
        }
    }

    for key in ["devices", "sysctls", "security_opt"] {
        if let Some(v) = field(svc, key)
            && !is_empty_container(v)
        {
            return Err(format!(
                "service `{name}` 不能使用 `{key}`（ADR-025 §1.3 硬性禁止）"
            ));
        }
    }

    let image = field(svc, "image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("service `{name}` 缺少 image（不允许 build）"))?;
    check_fixed_image(image).map_err(|e| format!("service `{name}`：{e}"))?;
    facts.push_image(image);

    if let Some(v) = field(svc, "volumes") {
        let mounts = v
            .as_sequence()
            .ok_or_else(|| format!("service `{name}` 的 volumes 必须是数组"))?;
        for mount in mounts {
            check_mount(name, mount, base, manifest_volumes, facts)?;
        }
    }

    if let Some(v) = field(svc, "ports") {
        let ports = v
            .as_sequence()
            .ok_or_else(|| format!("service `{name}` 的 ports 必须是数组"))?;
        for entry in ports {
            if let Some(port) =
                parse_port_entry(entry).map_err(|e| format!("service `{name}` 的端口：{e}"))?
            {
                facts.push_port(port);
            }
        }
    }

    Ok(())
}

fn check_mount(
    service: &str,
    mount: &Value,
    base: &Path,
    manifest_volumes: &[String],
    facts: &mut ComposeFacts,
) -> Result<(), String> {
    match mount {
        Value::String(raw) => check_short_mount(service, raw, base, manifest_volumes, facts),
        Value::Mapping(m) => {
            let kind = field(m, "type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("service `{service}` 的长语法挂载缺少 type"))?;
            let source = field(m, "source").and_then(Value::as_str);
            let target = field(m, "target")
                .and_then(Value::as_str)
                .filter(|t| t.starts_with('/'))
                .ok_or_else(|| {
                    format!("service `{service}` 的长语法挂载缺少容器内绝对路径 target")
                })?;
            match kind {
                "bind" => {
                    let source = source
                        .ok_or_else(|| format!("service `{service}` 的 bind 挂载缺少 source"))?;
                    check_bind_path(source, base)
                        .map_err(|e| format!("service `{service}` 挂载 `{source}`：{e}"))?;
                }
                "volume" => {
                    let source = source
                        .ok_or_else(|| format!("service `{service}` 的 volume 挂载缺少 source"))?;
                    check_named_volume(service, source, manifest_volumes)?;
                    facts.push_volume(source);
                }
                other => {
                    return Err(format!(
                        "service `{service}` 的挂载类型 `{other}` 不被允许（只允许 bind 到实例 data 或命名卷）；目标 {target}"
                    ));
                }
            }
            Ok(())
        }
        _ => Err(format!("service `{service}` 的挂载项必须是字符串或映射")),
    }
}

fn check_short_mount(
    service: &str,
    raw: &str,
    base: &Path,
    manifest_volumes: &[String],
    facts: &mut ComposeFacts,
) -> Result<(), String> {
    let raw = raw.trim();
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return Err(format!(
            "service `{service}` 的挂载 `{raw}` 不合法：必须是 源:容器路径[:模式]"
        ));
    }
    let source = parts[0].trim();
    if source.is_empty() {
        return Err(format!(
            "service `{service}` 不允许匿名卷（挂载 `{raw}` 没有源）"
        ));
    }
    if !parts[1].starts_with('/') {
        return Err(format!(
            "service `{service}` 的挂载 `{raw}` 缺少容器内绝对路径"
        ));
    }
    if source.starts_with('/') {
        check_bind_path(source, base)
            .map_err(|e| format!("service `{service}` 挂载 `{source}`：{e}"))?;
    } else if source.starts_with('.') || source.starts_with('~') {
        return Err(format!(
            "service `{service}` 的挂载 `{source}` 是相对/家目录路径；只允许命名卷或实例 data 目录"
        ));
    } else {
        check_named_volume(service, source, manifest_volumes)?;
        facts.push_volume(source);
    }
    Ok(())
}

fn check_bind_path(source: &str, base: &Path) -> Result<(), String> {
    let path = normalize_abs(source)?;
    if !path.starts_with(base) {
        return Err(format!(
            "绑定挂载必须落在 {} 之下（拒绝任何其它宿主路径）",
            base.display()
        ));
    }
    Ok(())
}

fn check_named_volume(
    service: &str,
    source: &str,
    manifest_volumes: &[String],
) -> Result<(), String> {
    VolumeName::parse(source).map_err(|e| format!("命名卷不合法：{e}"))?;
    if !manifest_volumes.iter().any(|v| v == source) {
        return Err(format!(
            "service `{service}` 使用了未在 manifest.volumes 登记的命名卷 `{source}`"
        ));
    }
    Ok(())
}

fn check_volume_definitions(root: &Mapping, manifest_volumes: &[String]) -> Result<(), String> {
    let Some(vols) = field(root, "volumes") else {
        return Ok(());
    };
    let mapping = vols
        .as_mapping()
        .ok_or_else(|| "compose 的 volumes 必须是映射".to_string())?;
    for (k, def) in mapping {
        let name = k
            .as_str()
            .ok_or_else(|| "compose volumes 的键必须是字符串".to_string())?;
        VolumeName::parse(name).map_err(|e| format!("compose 卷 `{name}` 不合法：{e}"))?;
        if !manifest_volumes.iter().any(|v| v == name) {
            return Err(format!("compose 定义了未登记的命名卷 `{name}`"));
        }
        if def.is_null() {
            continue;
        }
        let def = def
            .as_mapping()
            .ok_or_else(|| format!("卷 `{name}` 的定义必须是映射"))?;
        if !def.is_empty() {
            return Err(format!(
                "卷 `{name}` 只能使用默认定义（不允许 external/name/driver/driver_opts）"
            ));
        }
    }
    Ok(())
}

/// 镜像引用必须是 `repo:tag` 或 `repo@sha256:…`，`latest` 明确拒绝。
pub fn check_fixed_image(image: &str) -> Result<(), String> {
    ImageRef::parse(image).map_err(|e| format!("镜像引用不合法：{e}"))?;
    if image.contains('@') {
        return Ok(());
    }
    let slash = image.rfind('/');
    let Some(colon) = image.rfind(':') else {
        return Err(format!("镜像 `{image}` 必须带固定 tag 或 digest"));
    };
    if slash.is_some_and(|s| colon < s) {
        return Err(format!("镜像 `{image}` 必须带固定 tag 或 digest"));
    }
    let tag = &image[colon + 1..];
    if tag.eq_ignore_ascii_case("latest") {
        return Err(format!("镜像 `{image}` 不允许使用 latest tag"));
    }
    if tag.is_empty() {
        return Err(format!("镜像 `{image}` 的 tag 为空"));
    }
    Ok(())
}

fn parse_port_entry(entry: &Value) -> Result<Option<u16>, String> {
    match entry {
        Value::String(raw) => parse_port_short(raw),
        Value::Mapping(m) => {
            let published = field(m, "published");
            let Some(published) = published else {
                return Ok(None);
            };
            let text = match published {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                other => return Err(format!("published 类型不合法：{other:?}")),
            };
            parse_port_number(&text).map(Some)
        }
        other => Err(format!("ports 项必须是字符串或映射，收到 {other:?}")),
    }
}

fn parse_port_short(raw: &str) -> Result<Option<u16>, String> {
    let entry = raw.trim();
    if entry.is_empty() {
        return Err("空端口项".to_string());
    }
    let entry = entry.split('/').next().unwrap_or(entry).trim();

    let host = if let Some(rest) = entry.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| format!("IPv6 端口 `{raw}` 缺少 `]`"))?;
        let after = &rest[close + 1..];
        let after = after
            .strip_prefix(':')
            .ok_or_else(|| format!("IPv6 端口 `{raw}` 缺少主机端口"))?;
        let parts: Vec<&str> = after.split(':').collect();
        match parts.len() {
            2 => Some(parts[0]),
            1 => None,
            _ => return Err(format!("端口 `{raw}` 段数过多")),
        }
    } else {
        let parts: Vec<&str> = entry.split(':').collect();
        match parts.len() {
            1 => None,
            2 => Some(parts[0]),
            3 => {
                if parts[0].trim().is_empty() {
                    return Err(format!("端口 `{raw}` 的宿主 IP 为空"));
                }
                Some(parts[1])
            }
            _ => return Err(format!("端口 `{raw}` 段数过多")),
        }
    };

    match host.map(str::trim) {
        None => Ok(None),
        Some("") => Err(format!("端口 `{raw}` 的宿主端口为空")),
        Some(h) => parse_port_number(h).map(Some),
    }
}

fn parse_port_number(raw: &str) -> Result<u16, String> {
    let port: u16 = raw
        .parse()
        .map_err(|_| format!("宿主端口 `{raw}` 不是 1..65535 的整数（不支持端口范围）"))?;
    if port == 0 {
        return Err("宿主端口不能是 0".to_string());
    }
    Ok(port)
}

fn is_empty_container(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Sequence(s) => s.is_empty(),
        Value::Mapping(m) => m.is_empty(),
        _ => false,
    }
}

fn field<'a>(m: &'a Mapping, name: &str) -> Option<&'a Value> {
    m.iter()
        .find(|(k, _)| k.as_str() == Some(name))
        .map(|(_, v)| v)
}

/// 词法绝对路径规范化（不碰磁盘）。相对路径直接拒绝。
pub fn normalize_abs(raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("路径为空".to_string());
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(format!("必须是绝对路径：`{raw}`"));
    }
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    for c in path.components() {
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
    Ok(out)
}

/// 把 compose 里出现的宿主端口合成有序集合（给端口预检用）。
pub fn ports_set(facts: &ComposeFacts) -> BTreeSet<u16> {
    facts.host_ports.iter().copied().collect()
}

// ======================= C2b A 方案：compose_apply 内容检查 =======================

/// 写盘前检查的结果。只含名字与分类，**不含 compose / env 内容**。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposeCheckReport {
    pub services: Vec<String>,
    /// `.env` / env_file / label_file 里命中的 compose 控制键。
    ///
    /// 控制键会让检查直接失败，而失败不产生报告；因此通过检查的报告里该
    /// 字段**恒为空**——“空”表示确实没有控制键，不是“没检查”。
    pub control_keys: Vec<String>,
    pub notes: Vec<String>,
}

/// 允许只读挂载的宿主路径；必须同时在挂载模式里写 `:ro`。
const HOST_RO_ALLOWLIST: &[&str] = &[
    "/etc/localtime",
    "/etc/timezone",
    "/usr/share/zoneinfo",
    "/etc/ssl/certs",
    "/etc/ca-certificates",
];

/// 即使显式 `:ro` 也永不接受的宿主前缀。
const HOST_DENY_PREFIXES: &[&str] = &[
    "/proc", "/sys", "/dev", "/var/run", "/etc", "/root", "/home",
];

/// `.env` / env_file / label_file 里会改变 compose 解释方式的控制键。
const CONTROL_ENV_KEYS: &[&str] = &[
    "COMPOSE_FILE",
    "COMPOSE_PROJECT_NAME",
    "COMPOSE_PROFILES",
    "DOCKER_HOST",
    "COMPOSE_ENV_FILES",
    "DOCKER_CONFIG",
    "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY",
    "COMPOSE_PATH_SEPARATOR",
    "COMPOSE_IGNORE_ORPHANS",
    "COMPOSE_REMOVE_ORPHANS",
];

const UNTRUSTED_TOP_LEVEL_ALLOWED: &[&str] = &[
    "services", "volumes", "networks", "name", "configs", "secrets", "version",
];

/// 服务字段白名单。未知字段拒绝——Docker 每加一个字段，默认值都可能是
/// 「更自由」；白名单让升级 Docker 不会静默放宽面板的边界。
const SERVICE_FIELDS: &[&str] = &[
    "annotations",
    "attach",
    "blkio_config",
    "cap_add",
    "cap_drop",
    "cgroup",
    "command",
    "configs",
    "container_name",
    "cpu_count",
    "cpu_percent",
    "cpu_shares",
    "cpu_quota",
    "cpu_period",
    "cpu_rt_runtime",
    "cpu_rt_period",
    "cpus",
    "cpuset",
    "depends_on",
    "deploy",
    "device_cgroup_rules",
    "devices",
    "dns",
    "dns_opt",
    "dns_search",
    "domainname",
    "entrypoint",
    "env_file",
    "environment",
    "expose",
    "extra_hosts",
    "group_add",
    "healthcheck",
    "hostname",
    "image",
    "init",
    "ipc",
    "isolation",
    "labels",
    "label_file",
    "links",
    "logging",
    "mac_address",
    "mem_limit",
    "mem_reservation",
    "mem_swappiness",
    "memswap_limit",
    "network_mode",
    "networks",
    "oom_kill_disable",
    "oom_score_adj",
    "pid",
    "pids_limit",
    "platform",
    "ports",
    "privileged",
    "profiles",
    "pull_policy",
    "read_only",
    "restart",
    "runtime",
    "scale",
    "secrets",
    "security_opt",
    "shm_size",
    "stdin_open",
    "stop_grace_period",
    "stop_signal",
    "storage_opt",
    "sysctls",
    "tmpfs",
    "tty",
    "ulimits",
    "user",
    "userns_mode",
    "uts",
    "volumes",
    "working_dir",
];

/// 这些字段的值里出现变量插值就拒绝：它们是宿主边界，插值可能让
/// 「检查时看到的路径」与「Docker 实际使用的路径」不是同一个。
const INTERP_FORBIDDEN_FIELDS: &[&str] = &[
    "volumes",
    "tmpfs",
    "env_file",
    "label_file",
    "configs",
    "secrets",
    "devices",
    "device_cgroup_rules",
    "sysctls",
    "security_opt",
    "cap_add",
    "cap_drop",
    "network_mode",
    "pid",
    "ipc",
    "uts",
    "userns_mode",
    "cgroup",
    "deploy",
];

/// compose_apply（C2b A 方案）的写盘前安全检查。
///
/// 与 [`check_compose`] 的区别：这是**面向用户的 compose**，不是应用商店
/// catalog，所以允许项目内 bind、命名卷默认定义、tmpfs、项目内
/// `configs/secrets file`；但宿主 root 逃逸面一条不放。
///
/// `env_files` 是调用方已读取到的 env_file/label_file 内容
/// （`(相对项目根的路径, 内容)`）。未提供的引用会尝试从磁盘读取；
/// 文件不存在本身不是安全逃逸，跳过内容检查。
pub fn check_untrusted_compose(
    compose: &str,
    project_root: &Path,
    env_content: &str,
    env_files: &[(String, String)],
) -> Result<ComposeCheckReport, String> {
    let root: Value =
        serde_yaml::from_str(compose).map_err(|e| format!("compose YAML 解析失败：{e}"))?;
    let root_map = root
        .as_mapping()
        .ok_or_else(|| "compose 顶层必须是映射".to_string())?;

    for key in root_map.keys() {
        let Some(key) = key.as_str() else {
            return Err("compose 顶层键必须是字符串".to_string());
        };
        if !UNTRUSTED_TOP_LEVEL_ALLOWED.contains(&key) {
            return Err(format!(
                "compose 顶层字段 `{key}` 不在允许范围（只允许 services/volumes/networks/name/configs/secrets）"
            ));
        }
    }

    let services = field(root_map, "services")
        .and_then(Value::as_mapping)
        .ok_or_else(|| "compose 缺少 services 映射".to_string())?;
    if services.is_empty() {
        return Err("compose 的 services 为空".to_string());
    }

    let service_names: BTreeSet<String> = services
        .keys()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    if service_names.len() != services.len() {
        return Err("service 名必须是字符串".to_string());
    }

    let volume_defs = check_untrusted_volume_defs(root_map)?;
    let config_defs = check_file_definitions(root_map, "configs", project_root)?;
    let secret_defs = check_file_definitions(root_map, "secrets", project_root)?;
    check_network_definitions(root_map)?;

    let mut report = ComposeCheckReport::default();
    for (svc_key, svc_val) in services {
        let name = svc_key
            .as_str()
            .ok_or_else(|| "service 名必须是字符串".to_string())?;
        let svc = svc_val
            .as_mapping()
            .ok_or_else(|| format!("service `{name}` 必须是映射"))?;
        check_untrusted_service(
            name,
            svc,
            project_root,
            &service_names,
            &volume_defs,
            &config_defs,
            &secret_defs,
            env_files,
            &mut report,
        )?;
        report.services.push(name.to_string());
    }

    check_env_control_keys(env_content, "compose_apply 的 .env")?;
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn check_untrusted_service(
    name: &str,
    svc: &Mapping,
    project_root: &Path,
    services: &BTreeSet<String>,
    volume_defs: &BTreeSet<String>,
    config_defs: &BTreeSet<String>,
    secret_defs: &BTreeSet<String>,
    env_files: &[(String, String)],
    report: &mut ComposeCheckReport,
) -> Result<(), String> {
    for (k, v) in svc {
        let Some(key) = k.as_str() else {
            return Err(format!("service `{name}` 的字段名必须是字符串"));
        };
        if matches!(key, "build" | "extends" | "include" | "volumes_from") {
            return Err(format!(
                "service `{name}` 使用了禁用字段 `{key}`（compose_apply 不允许构建/继承/共享宿主挂载）"
            ));
        }
        if !SERVICE_FIELDS.contains(&key) {
            return Err(format!(
                "service `{name}` 使用了未知字段 `{key}`；面板只接受已审计的 compose 字段"
            ));
        }
        if INTERP_FORBIDDEN_FIELDS.contains(&key) {
            check_no_interpolation(name, key, v)?;
        }
    }

    if let Some(v) = field(svc, "privileged") {
        if !matches!(v, Value::Bool(false) | Value::Null) {
            return Err(format!("service `{name}` 不能使用 privileged"));
        }
    }

    if let Some(v) = field(svc, "cap_add") {
        for cap in string_list(v).map_err(|e| format!("service `{name}` 的 cap_add：{e}"))? {
            if !cap.trim().eq_ignore_ascii_case("NET_BIND_SERVICE") {
                return Err(format!(
                    "service `{name}` 的 cap_add `{}` 不在白名单（只允许 NET_BIND_SERVICE）",
                    cap.trim()
                ));
            }
        }
    }

    for key in ["devices", "device_cgroup_rules", "sysctls"] {
        if let Some(v) = field(svc, key)
            && !is_empty_container(v)
        {
            return Err(format!(
                "service `{name}` 不能使用 `{key}`（宿主设备/内核参数放大面）"
            ));
        }
    }

    if let Some(deploy) = field(svc, "deploy")
        && let Some(m) = deploy.as_mapping()
        && let Some(devices) = field(m, "devices")
        && !is_empty_container(devices)
    {
        return Err(format!("service `{name}` 的 deploy.devices 不能使用"));
    }

    if let Some(v) = field(svc, "security_opt") {
        for opt in string_list(v).map_err(|e| format!("service `{name}` 的 security_opt：{e}"))? {
            let opt = opt.trim().to_ascii_lowercase();
            if opt != "no-new-privileges:true" && opt != "no-new-privileges" {
                return Err(format!(
                    "service `{name}` 的 security_opt `{}` 不在白名单（只允许 no-new-privileges）",
                    opt
                ));
            }
        }
    }

    if let Some(v) = field(svc, "network_mode")
        && let Some(mode) = v.as_str()
    {
        check_service_ref_mode(
            name,
            "network_mode",
            mode,
            services,
            &["none", "bridge", "default"],
        )?;
    }
    if let Some(v) = field(svc, "pid")
        && let Some(mode) = v.as_str()
    {
        check_service_ref_mode(name, "pid", mode, services, &[])?;
    }
    if let Some(v) = field(svc, "ipc")
        && let Some(mode) = v.as_str()
    {
        check_service_ref_mode(name, "ipc", mode, services, &["none", "private"])?;
        if mode.trim().eq_ignore_ascii_case("shareable") {
            return Err(format!("service `{name}` 不能使用 `ipc: shareable`"));
        }
    }
    for key in ["uts", "userns_mode"] {
        if let Some(v) = field(svc, key)
            && let Some(mode) = v.as_str()
            && mode.trim().eq_ignore_ascii_case("host")
        {
            return Err(format!("service `{name}` 不能使用 `{key}: host`"));
        }
    }
    if let Some(v) = field(svc, "cgroup")
        && let Some(mode) = v.as_str()
        && !mode.trim().eq_ignore_ascii_case("private")
    {
        return Err(format!("service `{name}` 的 cgroup 只允许 private"));
    }

    let image = field(svc, "image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("service `{name}` 缺少 image（compose_apply 不允许 build）"))?;
    if image_needs_tag_warning(image) {
        report.notes.push(format!(
            "service `{name}` 的镜像使用 latest 或没有固定 tag（仅警告）"
        ));
    }

    if let Some(v) = field(svc, "volumes") {
        let mounts = v
            .as_sequence()
            .ok_or_else(|| format!("service `{name}` 的 volumes 必须是数组"))?;
        for mount in mounts {
            check_untrusted_mount(name, mount, project_root, volume_defs)?;
        }
    }

    if let Some(v) = field(svc, "tmpfs") {
        let items: Vec<&Value> = match v {
            Value::Sequence(s) => s.iter().collect(),
            other => vec![other],
        };
        for item in items {
            check_tmpfs(name, item)?;
        }
    }

    for key in ["env_file", "label_file"] {
        if let Some(v) = field(svc, key) {
            check_env_file_refs(name, key, v, project_root, env_files)?;
        }
    }

    if let Some(v) = field(svc, "configs") {
        check_service_file_refs(name, "configs", v, config_defs)?;
    }
    if let Some(v) = field(svc, "secrets") {
        check_service_file_refs(name, "secrets", v, secret_defs)?;
    }

    Ok(())
}

fn check_service_ref_mode(
    name: &str,
    field_name: &str,
    raw: &str,
    services: &BTreeSet<String>,
    plain: &[&str],
) -> Result<(), String> {
    let mode = raw.trim();
    if mode.is_empty() {
        return Ok(());
    }
    let lower = mode.to_ascii_lowercase();
    if matches!(lower.as_str(), "host") {
        return Err(format!(
            "service `{name}` 不能使用 `{field_name}: host`（共享宿主命名空间）"
        ));
    }
    if let Some(rest) = lower.strip_prefix("container:") {
        return Err(format!(
            "service `{name}` 不能使用 `{field_name}: container:{rest}`（共享其它容器命名空间）"
        ));
    }
    if let Some(target) = lower.strip_prefix("service:") {
        if !services.contains(target) {
            return Err(format!(
                "service `{name}` 的 `{field_name}` 引用了不存在的服务 `{target}`"
            ));
        }
        return Ok(());
    }
    if plain.iter().any(|p| lower == *p) {
        return Ok(());
    }
    Err(format!(
        "service `{name}` 的 `{field_name}` 值 `{mode}` 不被允许（只允许缺省、安全 service 或 {}）",
        if plain.is_empty() {
            "空".to_string()
        } else {
            plain.join("/")
        }
    ))
}

fn check_untrusted_mount(
    service: &str,
    mount: &Value,
    project_root: &Path,
    volume_defs: &BTreeSet<String>,
) -> Result<(), String> {
    match mount {
        Value::String(raw) => check_untrusted_short_mount(service, raw, project_root, volume_defs),
        Value::Mapping(m) => {
            for key in m.keys() {
                let Some(key) = key.as_str() else {
                    return Err(format!("service `{service}` 的长语法挂载键必须是字符串"));
                };
                if !matches!(
                    key,
                    "type"
                        | "source"
                        | "target"
                        | "read_only"
                        | "consistency"
                        | "bind"
                        | "volume"
                        | "tmpfs"
                ) {
                    return Err(format!("service `{service}` 的挂载使用了未知键 `{key}`"));
                }
            }
            let kind = field(m, "type")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("service `{service}` 的长语法挂载缺少 type"))?;
            let target = field(m, "target")
                .and_then(Value::as_str)
                .filter(|t| t.starts_with('/'))
                .ok_or_else(|| {
                    format!("service `{service}` 的长语法挂载缺少容器内绝对路径 target")
                })?;
            if target == "/" {
                return Err(format!("service `{service}` 的挂载 target 不能是 /"));
            }
            let source = field(m, "source").and_then(Value::as_str);
            let read_only = matches!(field(m, "read_only"), Some(Value::Bool(true)));
            match kind {
                "bind" => {
                    let source = source
                        .ok_or_else(|| format!("service `{service}` 的 bind 挂载缺少 source"))?;
                    if let Some(bind) = field(m, "bind") {
                        let bm = bind
                            .as_mapping()
                            .ok_or_else(|| format!("service `{service}` 的 bind 选项必须是映射"))?;
                        for key in bm.keys().filter_map(Value::as_str) {
                            if !matches!(key, "propagation" | "create_host_path") {
                                return Err(format!(
                                    "service `{service}` 的 bind 选项 `{key}` 不被允许"
                                ));
                            }
                        }
                        if let Some(prop) = field(bm, "propagation").and_then(Value::as_str) {
                            check_propagation(service, prop)?;
                        }
                    }
                    check_bind_source(service, source, read_only, project_root)?;
                }
                "volume" => {
                    let source = source
                        .ok_or_else(|| format!("service `{service}` 的命名卷挂载缺少 source"))?;
                    check_named_volume_ref(service, source, volume_defs)?;
                }
                "tmpfs" => {
                    let allowed = field(m, "tmpfs");
                    if let Some(t) = allowed {
                        let tm = t.as_mapping().ok_or_else(|| {
                            format!("service `{service}` 的 tmpfs 选项必须是映射")
                        })?;
                        for key in tm.keys().filter_map(Value::as_str) {
                            if !allowed_tmpfs_key(key) {
                                return Err(format!(
                                    "service `{service}` 的 tmpfs 选项 `{key}` 不被允许"
                                ));
                            }
                        }
                    }
                }
                other => {
                    return Err(format!(
                        "service `{service}` 的挂载类型 `{other}` 不被允许（只允许 bind/volume/tmpfs）"
                    ));
                }
            }
            Ok(())
        }
        _ => Err(format!("service `{service}` 的挂载项必须是字符串或映射")),
    }
}

fn check_untrusted_short_mount(
    service: &str,
    raw: &str,
    project_root: &Path,
    volume_defs: &BTreeSet<String>,
) -> Result<(), String> {
    let raw = raw.trim();
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() < 2 || parts.len() > 3 {
        return Err(format!(
            "service `{service}` 的挂载 `{raw}` 不合法：必须是 源:容器路径[:模式]"
        ));
    }
    let source = parts[0].trim();
    if source.is_empty() {
        return Err(format!(
            "service `{service}` 不允许匿名卷（挂载 `{raw}` 没有源）"
        ));
    }
    if !parts[1].starts_with('/') || parts[1].trim() == "/" {
        return Err(format!(
            "service `{service}` 的挂载 `{raw}` 缺少合法的容器内绝对路径"
        ));
    }
    let mode = parts.get(2).map(|s| s.trim()).unwrap_or("");
    let mut read_only = false;
    for token in mode.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        match token.to_ascii_lowercase().as_str() {
            "ro" => read_only = true,
            "rw" | "z" | "nocopy" => {}
            "private" | "rprivate" => {}
            other => {
                return Err(format!(
                    "service `{service}` 的挂载模式 `{other}` 不被允许（传播只允许 private/rprivate）"
                ));
            }
        }
    }

    if source.starts_with('~') {
        return Err(format!(
            "service `{service}` 的挂载源 `{source}` 使用了家目录；不允许"
        ));
    }
    if source.starts_with('/') || source.starts_with('.') {
        check_bind_source(service, source, read_only, project_root)
    } else {
        check_named_volume_ref(service, source, volume_defs)
    }
}

fn check_propagation(service: &str, raw: &str) -> Result<(), String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "private" | "rprivate" => Ok(()),
        other => Err(format!(
            "service `{service}` 的挂载 propagation `{other}` 不被允许（只允许 private/rprivate）"
        )),
    }
}

/// 宿主只读 allowlist 的判定。返回 true 时调用方还必须要求 `:ro`。
fn host_ro_allowlisted(path: &Path) -> bool {
    let s = path.to_string_lossy();
    HOST_RO_ALLOWLIST
        .iter()
        .any(|allowed| s == *allowed || s.starts_with(&format!("{allowed}/")))
}

fn host_denied(path: &Path) -> bool {
    if path == Path::new("/") {
        return true;
    }
    let s = path.to_string_lossy();
    HOST_DENY_PREFIXES
        .iter()
        .any(|prefix| s == *prefix || s.starts_with(&format!("{prefix}/")))
}

fn check_bind_source(
    service: &str,
    source: &str,
    read_only: bool,
    project_root: &Path,
) -> Result<(), String> {
    if source.starts_with('~') {
        return Err(format!(
            "service `{service}` 的挂载源 `{source}` 使用了家目录；不允许"
        ));
    }
    if Path::new(source).is_absolute() {
        let lexical = normalize_abs(source)
            .map_err(|e| format!("service `{service}` 的挂载源 `{source}`：{e}"))?;
        if host_ro_allowlisted(&lexical) {
            if !read_only {
                return Err(format!(
                    "service `{service}` 的宿主只读挂载 `{source}` 必须使用 :ro"
                ));
            }
            return Ok(());
        }
        if host_denied(&lexical) {
            return Err(format!(
                "service `{service}` 的挂载源 `{source}` 在宿主敏感路径上；不允许"
            ));
        }
        if !real_path_within(project_root, &lexical) {
            return Err(format!(
                "service `{service}` 的挂载源 `{source}` 不在项目目录内（含软链逃逸）"
            ));
        }
        return Ok(());
    }

    // 相对路径：compose 以项目根为基准；`..` 不能逃出去。
    let joined = project_root.join(source);
    let lexical = lexical_normalize(&joined);
    if !real_path_within(project_root, &lexical) {
        return Err(format!(
            "service `{service}` 的挂载源 `{source}` 不在项目目录内（含 .. / 软链逃逸）"
        ));
    }
    Ok(())
}

fn check_named_volume_ref(
    service: &str,
    source: &str,
    volume_defs: &BTreeSet<String>,
) -> Result<(), String> {
    if VolumeName::parse(source).is_err() {
        return Err(format!("service `{service}` 的卷引用 `{source}` 不合法"));
    }
    if !volume_defs.contains(source) {
        return Err(format!(
            "service `{service}` 引用了未在本 compose 里定义的命名卷 `{source}`"
        ));
    }
    Ok(())
}

fn check_tmpfs(service: &str, item: &Value) -> Result<(), String> {
    match item {
        Value::String(raw) => {
            let raw = raw.trim();
            let (target, options) = match raw.split_once(':') {
                Some((t, o)) => (t, o),
                None => (raw, ""),
            };
            if !target.starts_with('/') {
                return Err(format!(
                    "service `{service}` 的 tmpfs `{raw}` 缺少容器内绝对路径"
                ));
            }
            for option in options.split(',').map(str::trim).filter(|o| !o.is_empty()) {
                let key = option.split('=').next().unwrap_or(option);
                if !allowed_tmpfs_key(key) {
                    return Err(format!(
                        "service `{service}` 的 tmpfs 选项 `{key}` 不被允许（exec/dev/suid 等放大器禁止）"
                    ));
                }
            }
            Ok(())
        }
        Value::Mapping(m) => {
            for key in m.keys().filter_map(Value::as_str) {
                if !matches!(key, "type" | "target" | "tmpfs") {
                    return Err(format!(
                        "service `{service}` 的 tmpfs 长语法键 `{key}` 不被允许"
                    ));
                }
            }
            if field(m, "type").and_then(Value::as_str) != Some("tmpfs") {
                return Err(format!(
                    "service `{service}` 的 tmpfs 长语法缺少 type: tmpfs"
                ));
            }
            if field(m, "target")
                .and_then(Value::as_str)
                .is_none_or(|t| !t.starts_with('/'))
            {
                return Err(format!(
                    "service `{service}` 的 tmpfs 长语法缺少容器内绝对路径"
                ));
            }
            if let Some(opts) = field(m, "tmpfs") {
                let om = opts
                    .as_mapping()
                    .ok_or_else(|| format!("service `{service}` 的 tmpfs 选项必须是映射"))?;
                for key in om.keys().filter_map(Value::as_str) {
                    if !allowed_tmpfs_key(key) {
                        return Err(format!(
                            "service `{service}` 的 tmpfs 选项 `{key}` 不被允许"
                        ));
                    }
                }
            }
            Ok(())
        }
        _ => Err(format!("service `{service}` 的 tmpfs 项必须是字符串或映射")),
    }
}

fn allowed_tmpfs_key(key: &str) -> bool {
    matches!(
        key.trim().to_ascii_lowercase().as_str(),
        "size" | "mode" | "noexec" | "nodev" | "nosuid" | "ro"
    )
}

fn check_env_file_refs(
    service: &str,
    field_name: &str,
    value: &Value,
    project_root: &Path,
    env_files: &[(String, String)],
) -> Result<(), String> {
    let items: Vec<&Value> = match value {
        Value::Sequence(s) => s.iter().collect(),
        other => vec![other],
    };
    for item in items {
        let path = match item {
            Value::String(path) => path.as_str(),
            Value::Mapping(m) => {
                for key in m.keys().filter_map(Value::as_str) {
                    if !matches!(key, "path" | "required" | "format") {
                        return Err(format!(
                            "service `{service}` 的 {field_name} 长语法键 `{key}` 不被允许"
                        ));
                    }
                }
                field(m, "path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("service `{service}` 的 {field_name} 长语法缺少 path"))?
            }
            _ => {
                return Err(format!(
                    "service `{service}` 的 {field_name} 项必须是字符串或映射"
                ));
            }
        };
        let rel = Path::new(path);
        if rel.is_absolute() || path.starts_with('~') {
            return Err(format!(
                "service `{service}` 的 {field_name} `{path}` 必须是项目内相对路径"
            ));
        }
        if has_interpolation(path) {
            return Err(format!(
                "service `{service}` 的 {field_name} 路径不允许变量插值"
            ));
        }
        let resolved = project_root.join(rel);
        if !real_path_within(project_root, &lexical_normalize(&resolved)) {
            return Err(format!(
                "service `{service}` 的 {field_name} `{path}` 不在项目目录内（含 .. / 软链逃逸）"
            ));
        }
        let content = match env_files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, c)| c.clone())
        {
            Some(c) => Some(c),
            None => read_env_file_checked(service, field_name, path, &resolved)?,
        };
        if let Some(content) = content {
            if content.len() > 64 * 1024 {
                return Err(format!(
                    "service `{service}` 的 {field_name} `{path}` 超过 64 KB"
                ));
            }
            check_env_control_keys(
                &content,
                &format!("service `{service}` 的 {field_name} `{path}`"),
            )?;
        }
    }
    Ok(())
}

/// 读盘前的 env_file/label_file 检查：不跟随软链、只认普通文件、64 KB 上限。
///
/// 先整读再判大小会让一个指向 `/dev/zero` 或超大文件的引用在检查阶段
/// 就被读进内存；这里用 `symlink_metadata` 把类型与大小放在 `read` 之前。
fn read_env_file_checked(
    service: &str,
    field_name: &str,
    path: &str,
    resolved: &Path,
) -> Result<Option<String>, String> {
    match std::fs::symlink_metadata(resolved) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(format!(
            "service `{service}` 的 {field_name} `{path}` 无法读取"
        )),
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "service `{service}` 的 {field_name} `{path}` 是软链；面板只接受项目内的普通文件"
        )),
        Ok(meta) if !meta.is_file() => Err(format!(
            "service `{service}` 的 {field_name} `{path}` 不是普通文件"
        )),
        Ok(meta) if meta.len() > 64 * 1024 => Err(format!(
            "service `{service}` 的 {field_name} `{path}` 超过 64 KB"
        )),
        Ok(_) => std::fs::read_to_string(resolved)
            .map(Some)
            .map_err(|_| format!("service `{service}` 的 {field_name} `{path}` 无法读取")),
    }
}

fn check_service_file_refs(
    service: &str,
    field_name: &str,
    value: &Value,
    defs: &BTreeSet<String>,
) -> Result<(), String> {
    let items: Vec<&Value> = match value {
        Value::Sequence(s) => s.iter().collect(),
        other => vec![other],
    };
    for item in items {
        let source = match item {
            Value::String(s) => s.as_str(),
            Value::Mapping(m) => {
                for key in m.keys().filter_map(Value::as_str) {
                    if !matches!(key, "source" | "target" | "mode" | "uid" | "gid") {
                        return Err(format!(
                            "service `{service}` 的 {field_name} 使用了未知键 `{key}`"
                        ));
                    }
                }
                field(m, "source").and_then(Value::as_str).ok_or_else(|| {
                    format!("service `{service}` 的 {field_name} 长语法缺少 source")
                })?
            }
            _ => {
                return Err(format!(
                    "service `{service}` 的 {field_name} 项必须是字符串或映射"
                ));
            }
        };
        if !defs.contains(source) {
            return Err(format!(
                "service `{service}` 引用了未定义的 {field_name} `{source}`"
            ));
        }
    }
    Ok(())
}

fn check_untrusted_volume_defs(root: &Mapping) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    let Some(vols) = field(root, "volumes") else {
        return Ok(names);
    };
    let mapping = vols
        .as_mapping()
        .ok_or_else(|| "compose 的 volumes 必须是映射".to_string())?;
    for (k, def) in mapping {
        let name = k
            .as_str()
            .ok_or_else(|| "compose volumes 的键必须是字符串".to_string())?;
        if VolumeName::parse(name).is_err() {
            return Err(format!("compose 卷 `{name}` 不合法"));
        }
        if !def.is_null() {
            let def_map = def
                .as_mapping()
                .ok_or_else(|| format!("卷 `{name}` 的定义必须是映射"))?;
            if !def_map.is_empty() {
                return Err(format!(
                    "卷 `{name}` 只能使用默认定义（不允许 external/name/driver/driver_opts）"
                ));
            }
        }
        names.insert(name.to_string());
    }
    Ok(names)
}

fn check_file_definitions(
    root: &Mapping,
    field_name: &str,
    project_root: &Path,
) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    let Some(defs) = field(root, field_name) else {
        return Ok(names);
    };
    let mapping = defs
        .as_mapping()
        .ok_or_else(|| format!("compose 的 {field_name} 必须是映射"))?;
    for (k, def) in mapping {
        let name = k
            .as_str()
            .ok_or_else(|| format!("compose {field_name} 的键必须是字符串"))?;
        let def_map = def
            .as_mapping()
            .ok_or_else(|| format!("{field_name} `{name}` 的定义必须是映射"))?;
        for key in def_map.keys().filter_map(Value::as_str) {
            if key != "file" {
                return Err(format!(
                    "{field_name} `{name}` 只允许 `file`（不允许 external/environment/name/driver）"
                ));
            }
        }
        let file = field(def_map, "file")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{field_name} `{name}` 缺少 file"))?;
        if has_interpolation(file) {
            return Err(format!("{field_name} `{name}` 的 file 不允许变量插值"));
        }
        resolve_project_file(project_root, file, false)
            .map_err(|e| format!("{field_name} `{name}` 的 file 不在项目目录内：{e}"))?;
        names.insert(name.to_string());
    }
    Ok(names)
}

fn check_network_definitions(root: &Mapping) -> Result<(), String> {
    let Some(nets) = field(root, "networks") else {
        return Ok(());
    };
    let mapping = nets
        .as_mapping()
        .ok_or_else(|| "compose 的 networks 必须是映射".to_string())?;
    for (k, def) in mapping {
        let name = k
            .as_str()
            .ok_or_else(|| "compose networks 的键必须是字符串".to_string())?;
        if def.is_null() {
            continue;
        }
        let def_map = def
            .as_mapping()
            .ok_or_else(|| format!("网络 `{name}` 的定义必须是映射"))?;
        for key in def_map.keys().filter_map(Value::as_str) {
            if !matches!(key, "driver" | "driver_opts" | "external" | "name") {
                return Err(format!("网络 `{name}` 使用了未知字段 `{key}`"));
            }
        }
        if matches!(field(def_map, "external"), Some(Value::Bool(true)))
            || field(def_map, "name").is_some()
            || field(def_map, "driver_opts").is_some()
            || field(def_map, "driver")
                .and_then(Value::as_str)
                .is_some_and(|d| !d.trim().eq_ignore_ascii_case("bridge"))
        {
            return Err(format!(
                "网络 `{name}` 只能使用默认 bridge 定义（不允许 external/name/driver_opts/自定义 driver）"
            ));
        }
    }
    Ok(())
}

/// 收集 env 内容里命中的 compose 控制键（去重，按出现顺序）。
///
/// 收集发生在拒绝之前：`DOCKER_HOST` 与 `COMPOSE_FILE` 同时出现时，错误
/// 文案会一次列全，而不是只报第一个。检查通过时返回空表——语义是
/// “确实没有控制键”。
fn collect_control_keys(text: &str) -> Vec<String> {
    let mut hits: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        // compose 的 .env 允许 `export KEY=...`（与 shell 习惯兼容）。
        let key = key.strip_prefix("export ").unwrap_or(key).trim();
        if CONTROL_ENV_KEYS.contains(&key) && !hits.iter().any(|hit| hit == key) {
            hits.push(key.to_string());
        }
    }
    hits
}

/// 公共入口：检查一段 `.env` / env_file / label_file 文本里的 compose 控制键。
///
/// 错误只列**键名**，不含值。on-disk 复检（`zaobot-playbook::on_disk`）与
/// `compose_check` 共用这一份规则，避免两处清单漂移。
pub fn check_env_control_keys(text: &str, what: &str) -> Result<(), String> {
    let hits = collect_control_keys(text);
    if hits.is_empty() {
        return Ok(());
    }
    Err(format!(
        "{what} 包含 compose 控制键 `{}`；面板不接受这类变量",
        hits.join("`、`")
    ))
}

fn check_no_interpolation(service: &str, field_name: &str, value: &Value) -> Result<(), String> {
    if value_has_interpolation(value) {
        return Err(format!(
            "service `{service}` 的 `{field_name}` 不允许变量插值（`${{...}}` / `$VAR`）；用 `$$` 转义可写字面量"
        ));
    }
    // 映射键同样是敏感字段的一部分（例如卷的 driver_opts 键）。
    if let Value::Mapping(m) = value {
        for key in m.keys() {
            if let Some(key) = key.as_str()
                && has_interpolation(key)
            {
                return Err(format!(
                    "service `{service}` 的 `{field_name}` 映射键不允许变量插值"
                ));
            }
        }
    }
    Ok(())
}

fn value_has_interpolation(value: &Value) -> bool {
    match value {
        Value::String(s) => has_interpolation(s),
        Value::Sequence(items) => items.iter().any(value_has_interpolation),
        Value::Mapping(m) => m
            .iter()
            .any(|(k, v)| k.as_str().is_some_and(has_interpolation) || value_has_interpolation(v)),
        _ => false,
    }
}

/// `$` 后跟 `{` 或标识符即插值；`$$` 是转义，跳过两个字符。
fn has_interpolation(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'$' {
            i += 1;
            continue;
        }
        match bytes.get(i + 1) {
            Some(b'$') => i += 2,
            Some(b'{') => return true,
            Some(c) if c.is_ascii_alphabetic() || *c == b'_' => return true,
            _ => i += 1,
        }
    }
    false
}

fn image_needs_tag_warning(image: &str) -> bool {
    if image.contains('@') {
        return false;
    }
    let slash = image.rfind('/');
    match image.rfind(':') {
        Some(colon) if slash.is_none_or(|s| colon > s) => {
            image[colon + 1..].trim().eq_ignore_ascii_case("latest")
                || image[colon + 1..].trim().is_empty()
        }
        _ => true,
    }
}

fn string_list(value: &Value) -> Result<Vec<&str>, String> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::Sequence(items) => items
            .iter()
            .map(|v| v.as_str().ok_or_else(|| "列表项必须是字符串".to_string()))
            .collect(),
        Value::String(s) => Ok(vec![s.as_str()]),
        _ => Err("必须是数组".to_string()),
    }
}

fn resolve_project_file(
    project_root: &Path,
    raw: &str,
    require_relative: bool,
) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    if raw.trim().is_empty() {
        return Err("路径为空".to_string());
    }
    if raw.starts_with('~') {
        return Err("不允许家目录路径".to_string());
    }
    if require_relative && p.is_absolute() {
        return Err("必须是项目内相对路径".to_string());
    }
    let resolved = if p.is_absolute() {
        normalize_abs(raw)?
    } else {
        lexical_normalize(&project_root.join(p))
    };
    if !real_path_within(project_root, &resolved) {
        return Err("路径不在项目目录内（含 .. / 软链逃逸）".to_string());
    }
    Ok(resolved)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::RootDir | Component::Prefix(_) => out.push(c.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out
}

/// 取「路径本身或最近的已存在祖先」的 canonical 结果，再接回不存在的尾巴。
/// 项目目录在首次部署时通常还不存在，不能因此拒绝所有 bind。
fn canonical_or_ancestor(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    let mut cur = path.to_path_buf();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        let Some(name) = cur.file_name().map(|n| n.to_os_string()) else {
            return path.to_path_buf();
        };
        tail.push(name);
        if !cur.pop() {
            return path.to_path_buf();
        }
        if let Ok(real) = cur.canonicalize() {
            let mut out = real;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return out;
        }
    }
}

fn real_path_within(project_root: &Path, candidate: &Path) -> bool {
    let root_lex = lexical_normalize(project_root);
    let candidate_lex = lexical_normalize(candidate);
    if !candidate_lex.starts_with(&root_lex) {
        return false;
    }
    let root = canonical_or_ancestor(&root_lex);
    // 项目根还不存在、最近祖先就是 `/` 时，realpath 前缀判断恒真；
    // 此时词法前缀已经是唯一有意义的边界（首次部署的项目目录里不可能
    // 预先埋软链）。
    if root == Path::new("/") {
        return true;
    }
    canonical_or_ancestor(&candidate_lex).starts_with(&root)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = "/var/lib/zaobot";

    fn check(compose: &str) -> Result<ComposeFacts, String> {
        check_compose(compose, DATA, "demo", &["data".to_string()])
    }

    fn simple(extra: &str) -> String {
        format!("services:\n  app:\n    image: alpine:3.20\n{extra}")
    }

    #[test]
    fn accepts_a_plain_compose_and_collects_facts() {
        let facts = check(&format!(
            "{}    ports:\n      - \"127.0.0.1:8080:80\"\n    volumes:\n      - data:/data\nvolumes:\n  data:\n",
            simple("")
        ))
        .unwrap();
        assert_eq!(facts.services, vec!["app"]);
        assert_eq!(facts.images, vec!["alpine:3.20"]);
        assert_eq!(facts.volumes, vec!["data"]);
        assert_eq!(facts.host_ports, vec![8080]);
    }

    #[test]
    fn rejects_privileged() {
        let err = check(&simple("    privileged: true\n")).unwrap_err();
        assert!(err.contains("privileged"), "{err}");
        // 显式 false 无害
        assert!(check(&simple("    privileged: false\n")).is_ok());
    }

    #[test]
    fn rejects_host_namespaces() {
        for key in ["network_mode", "pid", "ipc"] {
            let err = check(&simple(&format!("    {key}: host\n"))).unwrap_err();
            assert!(err.contains("host"), "{key}: {err}");
        }
    }

    #[test]
    fn cap_add_is_whitelisted() {
        assert!(check(&simple("    cap_add: [NET_BIND_SERVICE]\n")).is_ok());
        let err = check(&simple("    cap_add: [SYS_ADMIN]\n")).unwrap_err();
        assert!(err.contains("白名单"), "{err}");
        let err = check(&simple("    cap_add: [NET_BIND_SERVICE, SYS_PTRACE]\n")).unwrap_err();
        assert!(err.contains("SYS_PTRACE"), "{err}");
    }

    #[test]
    fn rejects_devices_sysctls_and_security_opt() {
        for key in ["devices", "sysctls", "security_opt"] {
            let err = check(&simple(&format!("    {key}:\n      - anything\n"))).unwrap_err();
            assert!(err.contains(key), "{key}: {err}");
            assert!(check(&simple(&format!("    {key}: []\n"))).is_ok());
        }
    }

    #[test]
    fn rejects_build_extends_include_and_volumes_from() {
        for key in ["build", "extends", "include"] {
            let err = check(&simple(&format!("    {key}: .\n"))).unwrap_err();
            assert!(err.contains(key), "{key}: {err}");
        }
        let err = check(&simple("    volumes_from: [other]\n")).unwrap_err();
        assert!(err.contains("volumes_from"), "{err}");
    }

    #[test]
    fn rejects_unknown_top_level_fields() {
        let err = check(&format!(
            "{}\nsecrets:\n  x:\n    file: /etc/passwd\n",
            simple("")
        ))
        .unwrap_err();
        assert!(err.contains("secrets"), "{err}");
    }

    #[test]
    fn rejects_host_binds_and_anonymous_volumes() {
        for mount in [
            "/etc:/host-etc",
            "/var/run/docker.sock:/var/run/docker.sock",
            "/:/rootfs",
            ".:/app",
            "~/data:/data",
            "/data",
        ] {
            let err = check(&simple(&format!("    volumes:\n      - \"{mount}\"\n"))).unwrap_err();
            assert!(
                err.contains("挂载") || err.contains("匿名卷") || err.contains("绑定"),
                "{mount}: {err}"
            );
        }
    }

    #[test]
    fn allows_binds_under_the_instance_data_dir() {
        let compose = format!(
            "{}    volumes:\n      - \"{DATA}/apps/demo/data/conf:/etc/app:ro\"\n",
            simple("")
        );
        assert!(check(&compose).is_ok());

        // `..` 逃出 data 目录必须被拆穿
        let evil = format!(
            "{}    volumes:\n      - \"{DATA}/apps/demo/data/../../other:/data\"\n",
            simple("")
        );
        let err = check(&evil).unwrap_err();
        assert!(err.contains("绑定挂载"), "{err}");

        // 别的实例的 data 也不行
        let other = format!(
            "{}    volumes:\n      - \"{DATA}/apps/other/data:/data\"\n",
            simple("")
        );
        assert!(check(&other).is_err());
    }

    #[test]
    fn named_volumes_must_be_declared_in_the_manifest() {
        let err = check(&format!(
            "{}    volumes:\n      - rogue:/data\n",
            simple("")
        ))
        .unwrap_err();
        assert!(err.contains("未在 manifest.volumes 登记"), "{err}");

        let err = check(&format!(
            "{}    volumes:\n      - data:/data\nvolumes:\n  other:\n",
            simple("")
        ))
        .unwrap_err();
        assert!(err.contains("未登记"), "{err}");
    }

    #[test]
    fn volume_definitions_cannot_escape_the_default_driver() {
        for def in [
            "    external: true\n",
            "    name: another_volume\n",
            "    driver: local\n",
            "    driver_opts:\n      type: none\n      o: bind\n      device: /etc\n",
        ] {
            let compose = format!(
                "{}    volumes:\n      - data:/data\nvolumes:\n  data:\n{def}",
                simple("")
            );
            let err = check(&compose).unwrap_err();
            assert!(err.contains("默认定义"), "{def}: {err}");
        }
    }

    #[test]
    fn image_tags_must_be_fixed() {
        assert!(check_fixed_image("redis:8.12-alpine").is_ok());
        assert!(
            check_fixed_image(
                "redis@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
            )
            .is_ok()
        );
        for bad in [
            "redis",
            "redis:latest",
            "redis:Latest",
            "registry:5000/redis",
            "redis:@",
        ] {
            assert!(check_fixed_image(bad).is_err(), "{bad}");
        }
        let err = check(&simple("").replace("alpine:3.20", "alpine:latest")).unwrap_err();
        assert!(err.contains("latest"), "{err}");
    }

    #[test]
    fn long_syntax_mounts_are_checked() {
        let bind_ok = format!(
            "{}    volumes:\n      - type: bind\n        source: {DATA}/apps/demo/data\n        target: /data\n",
            simple("")
        );
        assert!(check(&bind_ok).is_ok());

        let bind_bad = simple(
            "    volumes:\n      - type: bind\n        source: /etc\n        target: /etc\n",
        );
        assert!(check(&bind_bad).is_err());

        let tmpfs = simple("    volumes:\n      - type: tmpfs\n        target: /tmp\n");
        let err = check(&tmpfs).unwrap_err();
        assert!(err.contains("tmpfs") || err.contains("挂载类型"), "{err}");

        let no_source = simple("    volumes:\n      - type: volume\n        target: /data\n");
        assert!(check(&no_source).is_err());
    }

    #[test]
    fn port_forms_are_parsed() {
        let facts = check(&simple(
            "    ports:\n      - \"8080:80\"\n      - \"127.0.0.1:8081:80\"\n      - \"[::1]:8082:80\"\n      - \"80\"\n      - published: 8083\n        target: 80\n",
        ))
        .unwrap();
        assert_eq!(facts.host_ports, vec![8080, 8081, 8082, 8083]);
        for bad in ["0:80", "65536:80", "8000-8010:80", ":80:80"] {
            let err = check(&simple(&format!("    ports:\n      - \"{bad}\"\n"))).unwrap_err();
            assert!(err.contains("端口"), "{bad}: {err}");
        }
    }

    #[test]
    fn normalize_abs_is_lexical_and_rejects_relative_paths() {
        assert_eq!(
            normalize_abs("/a/b/../c/./d").unwrap(),
            std::path::PathBuf::from("/a/c/d")
        );
        assert!(normalize_abs("a/b").is_err());
        assert!(normalize_abs("").is_err());
    }

    #[test]
    fn service_without_image_is_rejected() {
        let err = check("services:\n  app:\n    restart: unless-stopped\n").unwrap_err();
        assert!(err.contains("image"), "{err}");
    }
}

#[cfg(test)]
mod untrusted_compose_tests {
    use super::*;

    const ROOT: &str = "/srv/zaobot/compose/demo";
    const BASE: &str = "services:\n  app:\n    image: nginx:1.27\n";

    fn check(compose: &str) -> Result<ComposeCheckReport, String> {
        check_untrusted_compose(compose, Path::new(ROOT), "", &[])
    }

    fn with(extra: &str) -> String {
        format!("{BASE}{extra}")
    }

    #[test]
    fn accepts_a_plain_project_and_collects_names_only() {
        let compose = with(
            "    ports:\n      - \"127.0.0.1:8080:80\"\n    volumes:\n      - data:/data\n    environment:\n      TOKEN: ${TOKEN}\nvolumes:\n  data:\n",
        );
        let report = check(&compose).unwrap();
        assert_eq!(report.services, vec!["app"]);
        assert!(report.notes.is_empty(), "{report:?}");
        // 通过检查的报告里控制键清单必须为空——这是“确实没有控制键”。
        assert!(report.control_keys.is_empty(), "{report:?}");
    }

    #[test]
    fn latest_or_untagged_image_is_only_a_warning() {
        let report = check("services:\n  app:\n    image: nginx:latest\n").unwrap();
        assert_eq!(report.notes.len(), 1);
        assert!(report.notes[0].contains("app"));
    }

    #[test]
    fn rejects_privileged_caps_and_host_namespaces() {
        assert!(check(&with("    privileged: true\n")).is_err());
        assert!(check(&with("    privileged: false\n")).is_ok());
        assert!(check(&with("    cap_add: [NET_BIND_SERVICE]\n")).is_ok());
        assert!(check(&with("    cap_add: [SYS_ADMIN]\n")).is_err());
        for (key, bad) in [
            ("network_mode", "host"),
            ("network_mode", "container:abc"),
            ("pid", "host"),
            ("pid", "container:abc"),
            ("ipc", "host"),
            ("ipc", "shareable"),
            ("uts", "host"),
            ("userns_mode", "host"),
            ("cgroup", "host"),
        ] {
            assert!(
                check(&with(&format!("    {key}: {bad}\n"))).is_err(),
                "{key}: {bad}"
            );
        }
        assert!(check(&with("    network_mode: none\n")).is_ok());
        assert!(check(&with("    network_mode: bridge\n")).is_ok());
        assert!(check(&with("    network_mode: service:app\n")).is_ok());
        assert!(check(&with("    network_mode: service:missing\n")).is_err());
        assert!(check(&with("    ipc: none\n")).is_ok());
        assert!(check(&with("    ipc: private\n")).is_ok());
        assert!(check(&with("    cgroup: private\n")).is_ok());
    }

    #[test]
    fn rejects_devices_sysctls_security_opt_and_build_like_fields() {
        for key in ["devices", "device_cgroup_rules", "sysctls"] {
            assert!(
                check(&with(&format!("    {key}:\n      - anything\n"))).is_err(),
                "{key}"
            );
            assert!(check(&with(&format!("    {key}: []\n"))).is_ok(), "{key}");
        }
        let deploy_devices = with("    deploy:\n      devices:\n        - capabilities: [gpu]\n");
        assert!(check(&deploy_devices).is_err());
        assert!(check(&with("    security_opt:\n      - no-new-privileges:true\n")).is_ok());
        assert!(check(&with("    security_opt:\n      - seccomp:unconfined\n")).is_err());
        for key in ["build", "extends", "include", "volumes_from"] {
            assert!(check(&with(&format!("    {key}: .\n"))).is_err(), "{key}");
        }
    }

    #[test]
    fn bind_mounts_stay_in_the_project_except_readonly_host_allowlist() {
        assert!(
            check(&with(&format!(
                "    volumes:\n      - \"{ROOT}/data:/data\"\n"
            )))
            .is_ok()
        );
        assert!(check(&with("    volumes:\n      - \"./data:/data\"\n")).is_ok());
        for bad in [
            "/etc:/host-etc",
            "/:/rootfs",
            "/proc:/proc",
            "/sys:/sys",
            "/dev:/dev",
            "/var/run/docker.sock:/var/run/docker.sock",
            "/root:/root",
            "~/.ssh:/ssh",
            "../etc:/etc",
        ] {
            let compose = with(&format!("    volumes:\n      - \"{bad}\"\n"));
            assert!(check(&compose).is_err(), "{bad}");
        }
        let tz_rw = with("    volumes:\n      - \"/etc/localtime:/etc/localtime\"\n");
        assert!(check(&tz_rw).is_err());
        let tz_ro = with("    volumes:\n      - \"/etc/localtime:/etc/localtime:ro\"\n");
        assert!(check(&tz_ro).is_ok());
        assert!(
            check(&with(
                "    volumes:\n      - \"/usr/share/zoneinfo/UTC:/zoneinfo/UTC:ro\"\n"
            ))
            .is_ok()
        );
    }

    #[test]
    fn bind_symlink_escape_is_caught() {
        if cfg!(not(unix)) {
            return;
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("zaobot-compose-check-{nonce}"));
        let project = base.join("proj");
        let outside = base.join("outside");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, project.join("link")).unwrap();

        let compose = with("    volumes:\n      - \"./link:/data\"\n");
        let err = check_untrusted_compose(&compose, &project, "", &[]).unwrap_err();
        assert!(err.contains("项目目录内"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn named_volumes_must_be_default_and_declared() {
        assert!(
            check(&with(
                "    volumes:\n      - data:/data\nvolumes:\n  data:\n"
            ))
            .is_ok()
        );
        assert!(check(&with("    volumes:\n      - rogue:/data\n")).is_err());
        for def in [
            "    external: true\n",
            "    name: other\n",
            "    driver: local\n",
            "    driver_opts:\n      type: none\n      o: bind\n      device: /etc\n",
        ] {
            let compose =
                format!("{BASE}    volumes:\n      - data:/data\nvolumes:\n  data:\n{def}");
            assert!(check(&compose).is_err(), "{def}");
        }
    }

    #[test]
    fn tmpfs_allows_only_non_amplifying_options() {
        assert!(check(&with("    tmpfs: /run\n")).is_ok());
        assert!(
            check(&with(
                "    tmpfs:\n      - \"/tmp:size=64m,noexec,nodev,nosuid,ro\"\n"
            ))
            .is_ok()
        );
        assert!(check(&with("    tmpfs:\n      - \"/tmp:exec\"\n")).is_err());
        assert!(check(&with("    tmpfs:\n      - \"/tmp:dev\"\n")).is_err());
        let long = with(
            "    volumes:\n      - type: tmpfs\n        target: /tmp\n        tmpfs:\n          size: 64m\n          noexec: true\n",
        );
        assert!(check(&long).is_ok());
        let bad = with(
            "    volumes:\n      - type: tmpfs\n        target: /tmp\n        tmpfs:\n          exec: true\n",
        );
        assert!(check(&bad).is_err());
    }

    #[test]
    fn configs_and_secrets_are_project_files_only() {
        let ok = with(
            "    configs:\n      - app_conf\n    secrets:\n      - app_secret\nconfigs:\n  app_conf:\n    file: ./conf/app.conf\nsecrets:\n  app_secret:\n    file: ./conf/secret.txt\n",
        );
        assert!(check(&ok).is_ok());
        let outside = with(
            "    secrets:\n      - app_secret\nsecrets:\n  app_secret:\n    file: /etc/passwd\n",
        );
        assert!(check(&outside).is_err());
        let environment = with("    secrets:\n      - s\nsecrets:\n  s:\n    environment: TOKEN\n");
        assert!(check(&environment).is_err());
    }

    #[test]
    fn env_files_are_relative_bounded_and_filter_control_keys() {
        assert!(
            check(&with("    env_file: ./app.env\n")).is_ok(),
            "文件不存在本身不是逃逸"
        );
        assert!(check(&with("    env_file: /etc/app.env\n")).is_err());
        assert!(check(&with("    env_file: ../outside.env\n")).is_err());

        let compose = with("    env_file: app.env\n");
        let injected = vec![(
            "app.env".to_string(),
            "SAFE=1\nDOCKER_HOST=tcp://evil\n".to_string(),
        )];
        let err = check_untrusted_compose(&compose, Path::new(ROOT), "", &injected).unwrap_err();
        assert!(err.contains("DOCKER_HOST"), "{err}");

        let big = vec![("app.env".to_string(), "A=1\n".repeat(20_000))];
        let err = check_untrusted_compose(&compose, Path::new(ROOT), "", &big).unwrap_err();
        assert!(err.contains("64 KB"), "{err}");

        let long = with(
            "    env_file:\n      - path: app.env\n        required: false\n        format: raw\n",
        );
        assert!(check(&long).is_ok());
    }

    #[test]
    fn env_content_control_keys_are_rejected() {
        let compose = with("");
        let err = check_untrusted_compose(
            &compose,
            Path::new(ROOT),
            "APP_ENV=prod\nCOMPOSE_PROJECT_NAME=evil\n",
            &[],
        )
        .unwrap_err();
        assert!(err.contains("COMPOSE_PROJECT_NAME"), "{err}");
        assert!(check_untrusted_compose(&compose, Path::new(ROOT), "APP_ENV=prod\n", &[]).is_ok());
    }

    #[test]
    fn control_keys_are_collected_before_rejecting_and_all_listed() {
        // 收集发生在拒绝之前：多个控制键、重复键、`export ` 前缀都要处理。
        let text = "\
APP_ENV=prod
DOCKER_HOST=tcp://evil
export COMPOSE_FILE=other.yml
DOCKER_HOST=tcp://again
# COMPOSE_PROFILES=commented-out
SAFE=1
";
        let hits = collect_control_keys(text);
        assert_eq!(hits, vec!["DOCKER_HOST", "COMPOSE_FILE"], "{hits:?}");

        let compose = with("");
        let err = check_untrusted_compose(&compose, Path::new(ROOT), text, &[]).unwrap_err();
        assert!(err.contains("DOCKER_HOST"), "{err}");
        assert!(err.contains("COMPOSE_FILE"), "{err}");
        assert!(!err.contains("SAFE"), "普通变量不该出现在错误里：{err}");
    }

    /// env_file / label_file 走同一个收集函数：错误文案列出键名，报告不会
    /// 因为“过滤了却显示无控制键”而误导。
    #[test]
    fn env_file_control_keys_are_collected_and_named_in_the_error() {
        let compose = with("    env_file: app.env\n");
        let injected = vec![(
            "app.env".to_string(),
            "COMPOSE_FILE=x.yml\nDOCKER_HOST=tcp://evil\n".to_string(),
        )];
        let err = check_untrusted_compose(&compose, Path::new(ROOT), "", &injected).unwrap_err();
        assert!(err.contains("COMPOSE_FILE"), "{err}");
        assert!(err.contains("DOCKER_HOST"), "{err}");
    }

    #[test]
    fn interpolation_is_rejected_in_sensitive_fields_and_dollar_escape_works() {
        let interp = with("    volumes:\n      - \"${PRIV}/data:/data\"\n");
        let err = check(&interp).unwrap_err();
        assert!(err.contains("插值"), "{err}");
        let escaped = with("    volumes:\n      - \"./$${PRIV}/data:/data\"\n");
        assert!(check(&escaped).is_ok(), "$$ 是转义，不能触发");
        assert!(check(&with("    tmpfs: ${TMPFS}\n")).is_err());
        assert!(check(&with("    environment:\n      TOKEN: ${TOKEN}\n")).is_ok());
        assert!(check(&with("    command: [\"sh\", \"-c\", \"echo ${HOME}\"]\n")).is_ok());
        assert!(check(&with("    labels:\n      x: ${LABEL}\n")).is_ok());
    }

    #[test]
    fn unknown_top_level_and_service_fields_are_rejected() {
        assert!(check(&format!("{BASE}networks:\n  x:\n    external: true\n")).is_err());
        assert!(
            check(&with(
                "    device_requests:\n      - capabilities: [[gpu]]\n"
            ))
            .is_err()
        );
    }

    #[test]
    fn report_never_echoes_env_or_compose() {
        const SENTINEL: &str = "ZAOBOT-COMPOSE-SECRET-c2b-7f19";
        let compose = "services:\n  app:\n    image: nginx:1.27\n    environment:\n      TOKEN: ${TOKEN}\n    ports:\n      - 8080:80\n";
        let env = format!("APP_SECRET={SENTINEL}\n");
        let report = check_untrusted_compose(compose, Path::new(ROOT), &env, &[]).unwrap();
        let text = format!("{report:?}");
        assert!(!text.contains(SENTINEL), "{text}");
    }

    // ---------------- C2c：读盘前 metadata 检查与公共控制键入口 ----------------

    fn temp_project(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("zaobot-appstore-{tag}-{nonce}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn env_file_on_disk_is_checked_before_reading() {
        let project = temp_project("env-file-type");
        // 目录：不是普通文件，拒绝。
        std::fs::create_dir_all(project.join("app.env")).unwrap();
        let compose = with("    env_file: app.env\n");
        let err = check_untrusted_compose(&compose, &project, "", &[]).unwrap_err();
        assert!(err.contains("不是普通文件"), "{err}");

        std::fs::remove_dir_all(project.join("app.env")).unwrap();
        // 超过 64 KB：读前按 metadata 拒绝（不是先整读再判）。
        std::fs::write(project.join("app.env"), "A=1\n".repeat(20_000)).unwrap();
        let err = check_untrusted_compose(&compose, &project, "", &[]).unwrap_err();
        assert!(err.contains("64 KB"), "{err}");
        let _ = std::fs::remove_dir_all(project);
    }

    #[cfg(unix)]
    #[test]
    fn env_file_symlink_is_rejected_even_inside_the_project() {
        let project = temp_project("env-file-link");
        std::fs::write(project.join("real.env"), "SAFE=1\n").unwrap();
        std::os::unix::fs::symlink(project.join("real.env"), project.join("app.env")).unwrap();
        let compose = with("    env_file: app.env\n");
        let err = check_untrusted_compose(&compose, &project, "", &[]).unwrap_err();
        assert!(err.contains("软链"), "{err}");
        let _ = std::fs::remove_dir_all(project);
    }

    #[test]
    fn env_control_keys_are_public_and_never_echo_values() {
        const SENTINEL: &str = "ZAOBOT-ENV-SENTINEL-c2c-41d0";
        let text = format!("SAFE=1\nDOCKER_HOST=tcp://{SENTINEL}\n");
        let err = check_env_control_keys(&text, "项目 .env").unwrap_err();
        assert!(err.contains("DOCKER_HOST"), "{err}");
        assert!(err.contains("项目 .env"), "{err}");
        assert!(!err.contains(SENTINEL), "错误里出现了值：{err}");
        assert!(check_env_control_keys("APP_ENV=prod\n", "项目 .env").is_ok());
    }

    /// `app_start` 的 on-disk 复检用的是同一套 `check_untrusted_compose`。
    /// 内置 catalog 的模板必须全部通过，否则升级后所有应用都启动不了。
    #[test]
    fn catalog_app_templates_on_disk_pass_the_untrusted_rules() {
        for id in ["redis", "postgres", "mongo", "uptime-kuma", "whoami"] {
            let manifest = crate::catalog::get(id).expect("内置应用必须存在");
            let mut values = crate::params::defaults(&manifest);
            for p in &manifest.params {
                if p.kind == crate::manifest::ParamType::Password && !values.contains_key(&p.key) {
                    values.insert(p.key.clone(), "ZaoBot-Test-12345".to_string());
                }
            }
            let rendered = crate::render::render(&manifest, "demo-1", "/var/lib/zaobot", &values)
                .unwrap_or_else(|e| panic!("{id}: {e}"));
            if id == "postgres" {
                assert!(
                    rendered
                        .compose
                        .contains("postgres_data:/var/lib/postgresql\n"),
                    "PG18+ 必须挂载 /var/lib/postgresql：{}",
                    rendered.compose
                );
                assert!(
                    !rendered.compose.contains("/var/lib/postgresql/data"),
                    "PG18+ 不能再挂 /var/lib/postgresql/data：{}",
                    rendered.compose
                );
            }
            check_untrusted_compose(
                &rendered.compose,
                Path::new("/var/lib/zaobot/apps/demo-1"),
                &rendered.env,
                &[],
            )
            .unwrap_or_else(|e| panic!("{id}: {e}"));
            check_env_control_keys(&rendered.env, "实例 .env")
                .unwrap_or_else(|e| panic!("{id}: {e}"));
        }
    }
}
