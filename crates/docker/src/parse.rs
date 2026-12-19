//! docker 输出解析。
//!
//! 全部是纯函数：只吃字符串、不碰进程、不碰磁盘。`--format '{{json .}}'` 的
//! 输出一行一个 JSON 对象；inspect 是一个数组。字段按 docker 25~27 的并集取，
//! **缺键不报错**——不同版本字段集合不同，写死全部字段会让某个版本整页崩掉。

use crate::error::DockerError;
use crate::types::{
    ComposeProject, Container, ContainerDetail, ContainerLogInfo, ContainerStats, DaemonInfo,
    DfEntry, DfReport, Image, MountInfo, Network, PortBinding, ProjectName, ResourceUsage, Volume,
};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// Docker Compose 打在容器上的标准标签名。
///
/// 工作目录的键是 `com.docker.compose.project.working_dir`，不是
/// `com.docker.compose.working_dir`（Compose 5.x 实测；旧键从未存在过）。
const LABEL_COMPOSE_PROJECT: &str = "com.docker.compose.project";
const LABEL_COMPOSE_SERVICE: &str = "com.docker.compose.service";
const LABEL_COMPOSE_WORKING_DIR: &str = "com.docker.compose.project.working_dir";
/// Compose 2.x 记录的实际配置文件（多个 `-f` 时逗号分隔）。
/// 外部项目不一定用 `compose.yaml` 这个名字，必须优先用它。
const LABEL_COMPOSE_CONFIG_FILES: &str = "com.docker.compose.project.config_files";

/// `k=v,k=v`。值里允许再出现 `=`，只切第一个。
pub(crate) fn parse_labels(raw: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in raw.split(',') {
        let pair = pair.trim();
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=') {
            if !k.is_empty() {
                out.insert(k.to_string(), v.to_string());
            }
        }
    }
    out
}

/// `com.docker.compose.project.config_files` 的值与路径数量。
///
/// `docker ps` 的 `Labels` 是逗号分隔的 `k=v` 串，而 config_files 多文件时
/// 值本身也用逗号分隔——两者在没有转义的情况下无法用 `parse_labels` 区分。
/// 这里直接从原始串里定位这个键：紧跟其后的「不含 `=` 的段」视为同一标签的
/// 后续路径（普通标签名一定含 `=`）；含 `=` 的段只有以已知 Compose 标签前缀
/// 开头时才当作下一个标签的边界。其他含 `=` 的段（如相对路径 `a=b.yml`）
/// 一律按路径续段处理。
///
/// 这种判断偏保守：未知标签被误算成路径时只会让项目标成多文件（不可操作），
/// 不会把多文件项目误当成单文件去执行。返回第一个路径与路径数量。
const COMPOSE_LABEL_PREFIX: &str = "com.docker.compose.";

fn parse_compose_config_files(raw_labels: &str) -> (Option<String>, usize) {
    let prefix = format!("{LABEL_COMPOSE_CONFIG_FILES}=");
    let mut parts = raw_labels.split(',').peekable();
    while let Some(part) = parts.next() {
        let part = part.trim();
        let Some(value) = part.strip_prefix(&prefix) else {
            continue;
        };
        let mut paths: Vec<&str> = Vec::new();
        if !value.trim().is_empty() {
            paths.push(value.trim());
        }
        while let Some(next) = parts.peek() {
            let next = next.trim();
            if next.is_empty() {
                parts.next();
                continue;
            }
            // 相对路径可以合法地含 `=`（`a=b.yml`）。只有已知 Compose 标签
            // 前缀才可能是下一个标签；其他段都当路径续段，宁可多算文件。
            let is_label = next
                .split_once('=')
                .is_some_and(|(key, _)| key.starts_with(COMPOSE_LABEL_PREFIX));
            if is_label {
                break;
            }
            paths.push(next);
            parts.next();
        }
        let count = paths.len();
        let first = paths.first().map(|s| s.to_string());
        return (first, count);
    }
    (None, 0)
}

/// 解析一行一个 JSON 对象。空行跳过。
fn json_lines<'a, T: Deserialize<'a>>(stdout: &'a str, what: &str) -> Result<Vec<T>, DockerError> {
    let mut out = Vec::new();
    for (i, line) in stdout.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let value = serde_json::from_str(line)
            .map_err(|e| DockerError::BadOutput(format!("{what}第 {} 行不是 JSON：{e}", i + 1)))?;
        out.push(value);
    }
    Ok(out)
}

// ── 容器列表 ─────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawContainer {
    names: Option<String>,
    image: Option<String>,
    state: Option<String>,
    status: Option<String>,
    ports: Option<String>,
    created_at: Option<String>,
    labels: Option<String>,
}

pub fn parse_containers(stdout: &str) -> Result<Vec<Container>, DockerError> {
    let mut out = Vec::new();
    for raw in json_lines::<RawContainer>(stdout, "容器列表")? {
        let labels = raw.labels.as_deref().map(parse_labels).unwrap_or_default();
        let label = |key: &str| labels.get(key).cloned();
        // config_files 的值本身可能带逗号（多 `-f`），不能走 parse_labels。
        let (compose_config_files, compose_config_files_count) = raw
            .labels
            .as_deref()
            .map(parse_compose_config_files)
            .unwrap_or((None, 0));
        // `docker ps --format` 在合名时会拼 `a,b`；取第一个，其余丢弃。
        let name = raw
            .names
            .as_deref()
            .and_then(|names| names.split(',').next())
            .unwrap_or("")
            .trim()
            .to_string();
        out.push(Container {
            name,
            image: raw.image.unwrap_or_default(),
            state: raw.state.unwrap_or_default(),
            status_text: raw.status.unwrap_or_default(),
            ports: raw.ports.unwrap_or_default(),
            created_at_text: raw.created_at.unwrap_or_default(),
            compose_project: label(LABEL_COMPOSE_PROJECT),
            compose_service: label(LABEL_COMPOSE_SERVICE),
            compose_working_dir: label(LABEL_COMPOSE_WORKING_DIR),
            compose_config_files,
            compose_config_files_count,
            labels,
        });
    }
    Ok(out)
}

// ── inspect ──────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawInspect {
    /// docker 的键是 `Id`（不是 `ID`），PascalCase 正好对上。
    id: Option<String>,
    name: Option<String>,
    config: RawConfig,
    state: RawState,
    mounts: Vec<RawMount>,
    network_settings: RawNetworkSettings,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawConfig {
    image: Option<String>,
    env: Option<Vec<String>>,
    cmd: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawState {
    status: Option<String>,
    started_at: Option<String>,
    restart_count: Option<u64>,
    exit_code: Option<i64>,
    health: RawHealth,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawHealth {
    status: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawMount {
    #[serde(rename = "Type")]
    kind: Option<String>,
    #[serde(rename = "Source")]
    source: Option<String>,
    #[serde(rename = "Destination")]
    destination: Option<String>,
    #[serde(rename = "RW")]
    read_only: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawNetworkSettings {
    #[serde(rename = "Ports")]
    ports: Option<HashMap<String, Option<Vec<RawPort>>>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawPort {
    #[serde(rename = "HostIp")]
    host_ip: Option<String>,
    #[serde(rename = "HostPort")]
    host_port: Option<String>,
}

pub fn parse_inspect(stdout: &str) -> Result<ContainerDetail, DockerError> {
    let items: Vec<RawInspect> = serde_json::from_str(stdout.trim())
        .map_err(|e| DockerError::BadOutput(format!("inspect 不是 JSON：{e}")))?;
    let raw = items
        .into_iter()
        .next()
        .ok_or_else(|| DockerError::BadOutput("docker inspect 返回了空数组".into()))?;

    let name = raw.name.unwrap_or_default();
    let name = name.strip_prefix('/').unwrap_or(&name).to_string();

    let started_at = raw
        .state
        .started_at
        .filter(|s| !s.is_empty() && !s.starts_with("0001-01-01"));

    let mounts = raw
        .mounts
        .into_iter()
        .map(|m| MountInfo {
            kind: m.kind.unwrap_or_default(),
            source: m.source.unwrap_or_default(),
            destination: m.destination.unwrap_or_default(),
            read_only: m.read_only.unwrap_or(false),
        })
        .collect();

    let mut ports: Vec<PortBinding> = Vec::new();
    if let Some(map) = raw.network_settings.ports {
        for (container_port, bindings) in map {
            for binding in bindings.into_iter().flatten() {
                ports.push(PortBinding {
                    container_port: container_port.clone(),
                    host_ip: binding.host_ip.filter(|s| !s.is_empty()),
                    host_port: binding.host_port.filter(|s| !s.is_empty()),
                });
            }
        }
    }
    ports.sort_by(|a, b| a.container_port.cmp(&b.container_port));

    Ok(ContainerDetail {
        id: raw.id.unwrap_or_default(),
        name,
        image: raw.config.image.unwrap_or_default(),
        state: raw.state.status.unwrap_or_default(),
        started_at,
        restart_count: raw.state.restart_count.unwrap_or(0),
        exit_code: raw.state.exit_code,
        health: raw.state.health.status.filter(|s| !s.is_empty()),
        mounts,
        // 只给数量。环境变量的值永远不离开解析层。
        env_count: raw.config.env.map(|env| env.len()).unwrap_or(0),
        command: raw.config.cmd.unwrap_or_default(),
        ports,
    })
}

// ── stats ────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawStats {
    #[serde(rename = "CPUPerc")]
    cpu_perc: Option<String>,
    #[serde(rename = "MemUsage")]
    mem_usage: Option<String>,
    #[serde(rename = "MemPerc")]
    mem_perc: Option<String>,
    #[serde(rename = "NetIO")]
    net_io: Option<String>,
    #[serde(rename = "BlockIO")]
    block_io: Option<String>,
    #[serde(rename = "PIDs")]
    pids: Option<String>,
}

/// 解析失败的字段把原文放进 `raw`，不报错：不同 docker 版本的单位写法有差异。
fn parsed<T>(
    raw: &mut HashMap<String, String>,
    key: &str,
    value: Option<&str>,
    parse: impl Fn(&str) -> Option<T>,
) -> Option<T> {
    let value = value?;
    match parse(value) {
        Some(v) => Some(v),
        None => {
            raw.insert(key.to_string(), value.to_string());
            None
        }
    }
}

pub fn parse_stats(stdout: &str) -> Result<ContainerStats, DockerError> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .ok_or_else(|| DockerError::BadOutput("docker stats 没有输出".into()))?;
    let raw: RawStats = serde_json::from_str(line)
        .map_err(|e| DockerError::BadOutput(format!("stats 不是 JSON：{e}")))?;

    let mut stats = ContainerStats::default();
    let cpu_percent = parsed(
        &mut stats.raw,
        "CPUPerc",
        raw.cpu_perc.as_deref(),
        parse_percent,
    );
    let mem_percent = parsed(
        &mut stats.raw,
        "MemPerc",
        raw.mem_perc.as_deref(),
        parse_percent,
    );
    let pids = parsed(&mut stats.raw, "PIDs", raw.pids.as_deref(), parse_count);
    stats.cpu_percent = cpu_percent;
    stats.mem_percent = mem_percent;
    stats.pids = pids;

    match raw.mem_usage.as_deref().and_then(parse_pair_size) {
        Some((used, limit)) => {
            stats.mem_usage_bytes = Some(used);
            stats.mem_limit_bytes = Some(limit);
        }
        None => {
            if let Some(text) = raw.mem_usage {
                stats.raw.insert("MemUsage".into(), text);
            }
        }
    }

    match raw.net_io.as_deref().and_then(parse_pair_size) {
        Some((input, output)) => {
            stats.net_input_bytes = Some(input);
            stats.net_output_bytes = Some(output);
        }
        None => {
            if let Some(text) = raw.net_io {
                stats.raw.insert("NetIO".into(), text);
            }
        }
    }

    match raw.block_io.as_deref().and_then(parse_pair_size) {
        Some((read, write)) => {
            stats.block_read_bytes = Some(read);
            stats.block_write_bytes = Some(write);
        }
        None => {
            if let Some(text) = raw.block_io {
                stats.raw.insert("BlockIO".into(), text);
            }
        }
    }

    Ok(stats)
}

fn parse_percent(text: &str) -> Option<f64> {
    text.trim().strip_suffix('%')?.trim().parse().ok()
}

fn parse_count(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

fn parse_pair_size(text: &str) -> Option<(u64, u64)> {
    let (left, right) = text.split_once('/')?;
    Some((parse_size(left)?, parse_size(right)?))
}

/// docker 的尺寸文本 → 字节数。
///
/// 单位集合来自 docker 自己的 `go-units`：stats 的内存用二进制单位
/// （`B`、`KiB`、`MiB`、`GiB`、`TiB`），网络与磁盘用十进制（`kB`、`MB`、`GB`）。
/// 两边都收，未知后缀返回 None 交给调用方回退原文。
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    let split = text
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.trim().parse().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    let unit = unit.trim();
    let multiplier = match unit {
        "" | "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * multiplier) as u64)
}

// ── 镜像 / 卷 / 网络 / df ────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawImage {
    #[serde(rename = "ID")]
    id: Option<String>,
    repository: Option<String>,
    tag: Option<String>,
    digest: Option<String>,
    created_at: Option<String>,
    created_since: Option<String>,
    size: Option<String>,
}

pub fn parse_images(stdout: &str) -> Result<Vec<Image>, DockerError> {
    let mut out = Vec::new();
    for raw in json_lines::<RawImage>(stdout, "镜像列表")? {
        let size_text = raw.size.unwrap_or_default();
        out.push(Image {
            id: raw.id.unwrap_or_default(),
            repository: raw.repository.unwrap_or_default(),
            tag: raw.tag.unwrap_or_default(),
            digest: raw.digest.filter(|d| !d.is_empty() && d != "<none>"),
            created_at: raw.created_at.filter(|s| !s.is_empty()),
            created_since: raw.created_since.filter(|s| !s.is_empty()),
            size_bytes: parse_size(&size_text),
            size_text,
        });
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawVolume {
    name: Option<String>,
    driver: Option<String>,
    mountpoint: Option<String>,
    scope: Option<String>,
    created_at: Option<String>,
    labels: Option<String>,
}

pub fn parse_volumes(stdout: &str) -> Result<Vec<Volume>, DockerError> {
    let mut out = Vec::new();
    for raw in json_lines::<RawVolume>(stdout, "卷列表")? {
        out.push(Volume {
            name: raw.name.unwrap_or_default(),
            driver: raw.driver.unwrap_or_default(),
            mountpoint: raw.mountpoint.filter(|s| !s.is_empty()),
            scope: raw.scope.filter(|s| !s.is_empty()),
            created_at: raw.created_at.filter(|s| !s.is_empty()),
            labels: raw.labels.as_deref().map(parse_labels).unwrap_or_default(),
        });
    }
    Ok(out)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawNetwork {
    #[serde(rename = "ID")]
    id: Option<String>,
    name: Option<String>,
    driver: Option<String>,
    scope: Option<String>,
    #[serde(rename = "IPv6")]
    ipv6: Option<String>,
    internal: Option<String>,
    created_at: Option<String>,
    labels: Option<String>,
}

fn parse_bool(text: &str) -> bool {
    matches!(
        text.trim().to_ascii_lowercase().as_str(),
        "true" | "1" | "yes"
    )
}

pub fn parse_networks(stdout: &str) -> Result<Vec<Network>, DockerError> {
    let mut out = Vec::new();
    for raw in json_lines::<RawNetwork>(stdout, "网络列表")? {
        out.push(Network {
            id: raw.id.unwrap_or_default(),
            name: raw.name.unwrap_or_default(),
            driver: raw.driver.unwrap_or_default(),
            scope: raw.scope.filter(|s| !s.is_empty()),
            ipv6: raw.ipv6.is_some_and(|v| parse_bool(&v)),
            internal: raw.internal.is_some_and(|v| parse_bool(&v)),
            created_at: raw.created_at.filter(|s| !s.is_empty()),
            labels: raw.labels.as_deref().map(parse_labels).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// 从 `.Mounts` 的一个逗号段里取命名卷来源。
///
/// `docker ps` 的 `Mounts` 对命名卷就是卷名，对 bind 挂载是宿主绝对路径。
/// 某些版本会写成 `src:dst`：这里只取冒号前的 src，并把绝对路径（含
/// Windows 盘符）当作 bind 丢弃。真正的过滤仍在调用方：只有出现在
/// `docker volume ls` 清单里的名字才会被采纳。
fn named_mount_source(mount: &str) -> Option<&str> {
    let mount = mount.trim();
    if mount.is_empty() || mount.starts_with('/') || mount.starts_with('\\') {
        return None;
    }
    // Windows 路径：反斜杠或 `C:/…` / `C:\…`；面板跑在 Linux 上，但
    // docker CLI 可能连的是别处的 daemon，`.Mounts` 内容不应让解析出错。
    if mount.contains('\\') {
        return None;
    }
    let (source, rest) = match mount.split_once(':') {
        Some((source, rest)) => (source, Some(rest)),
        None => (mount, None),
    };
    let bytes = source.as_bytes();
    if bytes.len() == 1
        && bytes[0].is_ascii_alphabetic()
        && rest.is_some_and(|r| r.starts_with('/'))
    {
        return None;
    }
    let source = source.trim();
    if source.is_empty() {
        None
    } else {
        Some(source)
    }
}

/// 解析 `docker ps -a --format '{{.Names}}\t{{.Mounts}}\t{{.Networks}}'`。
///
/// 每行三列：容器名、逗号分隔的挂载来源、逗号分隔的网络名。列数不足的
/// 行（版本差异或外来文本）直接跳过——使用关系只是展示信息，不值得让
/// 整个卷/网络接口报错。已停止容器的行与运行中的行一样处理；是否包含
/// 已停止容器由命令的 `-a` 决定。
pub fn parse_resource_usage(stdout: &str) -> ResourceUsage {
    let mut out = ResourceUsage::default();
    for line in stdout.lines() {
        let mut fields = line.split('\t');
        let (Some(names), Some(mounts), Some(networks)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if fields.next().is_some() {
            // 多于三列：不是这套固定格式，整行忽略。
            continue;
        }
        // `Names` 可能是 `a,b`（多名字容器）：与 parse_containers 一样只取第一个。
        let Some(name) = names
            .split(',')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        for mount in mounts.split(',').filter(|s| !s.trim().is_empty()) {
            if let Some(volume) = named_mount_source(mount) {
                out.volumes
                    .entry(volume.to_string())
                    .or_default()
                    .push(name.to_string());
            }
        }
        for network in networks.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            out.networks
                .entry(network.to_string())
                .or_default()
                .push(name.to_string());
        }
    }
    for containers in out.volumes.values_mut().chain(out.networks.values_mut()) {
        containers.sort();
        containers.dedup();
    }
    out
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawDf {
    #[serde(rename = "Type")]
    kind: Option<String>,
    total_count: Option<String>,
    active: Option<String>,
    size: Option<String>,
    reclaimable: Option<String>,
}

pub fn parse_df(stdout: &str) -> Result<DfReport, DockerError> {
    let mut entries = Vec::new();
    for raw in json_lines::<RawDf>(stdout, "system df")? {
        let size_text = raw.size.unwrap_or_default();
        let reclaimable_text = raw.reclaimable.unwrap_or_default();
        entries.push(DfEntry {
            kind: raw.kind.unwrap_or_default(),
            total_count: raw
                .total_count
                .as_deref()
                .and_then(parse_count)
                .unwrap_or(0),
            active: raw.active.as_deref().and_then(parse_count),
            size_bytes: parse_size(&size_text),
            size_text,
            // `Reclaimable` 形如 `1.2GB (40%)`：尺寸只取第一个 token。
            reclaimable_bytes: reclaimable_text
                .split_whitespace()
                .next()
                .and_then(parse_size),
            reclaimable_text,
        });
    }
    Ok(DfReport { entries })
}

// ── docker info / daemon.json ────────────────────────────────────────────

#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "PascalCase")]
struct RawInfo {
    server_version: Option<String>,
    driver: Option<String>,
    logging_driver: Option<String>,
    cgroup_driver: Option<String>,
}

/// `docker info --format '{{json .}}'` 只有一个 JSON 对象（不是一行一个）。
/// 缺键/空输出都给空串，不报错：设置页是只读展示，某个驱动缺失不该让整页失败。
pub fn parse_daemon_info(stdout: &str) -> DaemonInfo {
    let raw: RawInfo = serde_json::from_str(stdout.trim()).unwrap_or_default();
    let clean = |v: Option<String>| v.map(|s| s.trim().to_string()).unwrap_or_default();
    DaemonInfo {
        version: clean(raw.server_version),
        storage_driver: clean(raw.driver),
        logging_driver: clean(raw.logging_driver),
        cgroup_driver: clean(raw.cgroup_driver),
    }
}

/// `docker inspect --format '{{.HostConfig.LogConfig.Type}}\t{{.LogPath}}'`
/// 的一行输出 → [`ContainerLogInfo`]。
///
/// 固定格式是「驱动 + tab + 路径」；没有 tab 视为异常输出，不猜。
/// Go 模板缺失字段会打印 `<no value>`，与空串一样归成 `None`；驱动缺失是
/// 明确错误——没有驱动就无从判断能不能清空。
pub(crate) fn parse_log_info(stdout: &str) -> Result<ContainerLogInfo, DockerError> {
    let text = stdout.trim_end_matches(['\r', '\n']);
    if text.trim().is_empty() {
        return Err(DockerError::BadOutput(
            "docker inspect 未返回日志信息".into(),
        ));
    }
    let Some((driver, path)) = text.split_once('\t') else {
        return Err(DockerError::BadOutput(
            "docker inspect 日志信息格式无法解析（缺少 tab 分隔）".into(),
        ));
    };
    let driver = driver.trim();
    if driver.is_empty() || driver == "<no value>" {
        return Err(DockerError::BadOutput(
            "docker inspect 未返回日志驱动".into(),
        ));
    }
    let path = path.trim();
    let path = if path.is_empty() || path == "<no value>" {
        None
    } else {
        Some(path.to_string())
    };
    Ok(ContainerLogInfo {
        driver: driver.to_string(),
        path,
    })
}

/// `/etc/docker/daemon.json` 里的 `registry-mirrors`。
///
/// **只取这一项**：daemon.json 可能还有 `auths` 之类的东西，绝不返回。
/// 文件不存在、读不了、不是 JSON、字段类型不对 → 空数组，不报错。
pub fn parse_registry_mirrors(text: &str) -> Vec<String> {
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    value
        .get("registry-mirrors")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

// ── compose 项目反推 ─────────────────────────────────────────────────────

/// `config_files` 标签里的单文件路径 → 绝对路径。
///
/// 只处理单文件（`compose_config_files_count == 1`）；多文件是合并语义，
/// 调用方不会把它交进来。相对路径按 working_dir 解析，没有 working_dir
/// 时无法解析，返回 None 走回退。
fn resolve_compose_file(raw: Option<&str>, working_dir: Option<&str>) -> Option<String> {
    let first = raw?.trim();
    if first.is_empty() {
        return None;
    }
    if first.starts_with('/') {
        return Some(first.to_string());
    }
    let dir = working_dir?.trim().trim_end_matches('/');
    if dir.is_empty() {
        return None;
    }
    Some(format!("{dir}/{first}"))
}

/// 从 `list_containers(true)` 的结果按 `compose_project` 聚合。
///
/// compose 的「项目」不是登记过的对象，只能从容器标签反推（ADR-015 决策三）。
/// 项目名不合规时跳过——它既不可能被面板操作，也不该让整页失败。
pub(crate) fn aggregate_compose(
    containers: &[Container],
    zaobot_compose_root: &str,
) -> Vec<ComposeProject> {
    struct Acc {
        services: Vec<String>,
        container_count: usize,
        running_count: usize,
        working_dir: Option<String>,
        file: Option<String>,
        multiple_config_files: bool,
    }

    let mut by_project: BTreeMap<ProjectName, Acc> = BTreeMap::new();
    for container in containers {
        let Some(label) = container.compose_project.as_deref() else {
            continue;
        };
        let Ok(project) = ProjectName::parse(label) else {
            continue;
        };
        let acc = by_project.entry(project).or_insert_with(|| Acc {
            services: Vec::new(),
            container_count: 0,
            running_count: 0,
            working_dir: None,
            file: None,
            multiple_config_files: false,
        });
        acc.container_count += 1;
        if container.state == "running" {
            acc.running_count += 1;
        }
        if let Some(service) = &container.compose_service {
            if !acc.services.contains(service) {
                acc.services.push(service.clone());
            }
        }
        if acc.working_dir.is_none() {
            acc.working_dir = container
                .compose_working_dir
                .as_deref()
                .filter(|dir| !dir.is_empty())
                .map(str::to_string);
        }
        if container.compose_config_files_count > 1 {
            // 多 `-f` 是合并语义。只拿第一个去 up/down 会丢掉覆盖文件，
            // 宁可把这个项目标成不可操作（file: None）。
            acc.multiple_config_files = true;
            acc.file = None;
        } else if container.compose_config_files_count == 1 && acc.file.is_none() {
            acc.file = resolve_compose_file(
                container.compose_config_files.as_deref(),
                container.compose_working_dir.as_deref(),
            );
        }
    }

    by_project
        .into_iter()
        .map(|(name, mut acc)| {
            acc.services.sort();
            let working_dir = acc.working_dir;
            // 多文件时 file 保持 None；单文件标签缺失才回退到 Compose 的
            // 默认文件名。外部项目可能叫 docker-compose.yml / compose.prod.yaml。
            let file = if acc.multiple_config_files {
                None
            } else {
                acc.file.or_else(|| {
                    working_dir
                        .as_deref()
                        .map(|dir| format!("{}/compose.yaml", dir.trim_end_matches('/')))
                })
            };
            ComposeProject {
                name,
                services: acc.services,
                container_count: acc.container_count,
                running_count: acc.running_count,
                managed: working_dir
                    .as_deref()
                    .is_some_and(|dir| is_managed(dir, zaobot_compose_root)),
                working_dir,
                file,
                // 纯解析层不碰磁盘；文件状态由路由层 stat 后填充。
                file_exists: None,
                file_is_symlink: None,
                multiple_config_files: acc.multiple_config_files,
            }
        })
        .collect()
}

/// 把两个来源合并成项目清单：容器标签（第一来源）+ 面板目录（第二来源）。
///
/// 目录来源只回答「面板目录里登记过哪些项目」——`compose_down` 之后容器为 0，
/// 标签来源里就没有它了，但目录与 `compose.yaml` 还在（F2）。
///
/// **标签来源优先，不覆盖任何字段。** 同名标签项目即使是外部项目
/// （`managed=false`），面板目录下恰好有同名目录也不能把它「洗白」成受管。
/// 目录来源新增的条目没有服务清单：不为了列服务名去解析用户的 YAML。
pub(crate) fn merge_compose_sources(
    from_labels: Vec<ComposeProject>,
    from_dirs: impl IntoIterator<Item = ProjectName>,
    zaobot_compose_root: &str,
) -> Vec<ComposeProject> {
    let mut by_name: BTreeMap<ProjectName, ComposeProject> = from_labels
        .into_iter()
        .map(|project| (project.name.clone(), project))
        .collect();
    let root = zaobot_compose_root.trim_end_matches('/');

    for name in from_dirs {
        if by_name.contains_key(&name) {
            continue;
        }
        let working_dir = format!("{root}/{name}");
        by_name.insert(
            name.clone(),
            ComposeProject {
                name,
                services: Vec::new(),
                container_count: 0,
                running_count: 0,
                working_dir: Some(working_dir.clone()),
                file: Some(format!("{working_dir}/compose.yaml")),
                file_exists: None,
                file_is_symlink: None,
                multiple_config_files: false,
                managed: true,
            },
        );
    }

    // BTreeMap 的顺序就是项目名排序。
    by_name.into_values().collect()
}

/// 按路径分量判断，`/var/lib/zaobot/compose-evil` 不会被当成
/// `/var/lib/zaobot/compose` 的子目录。
fn is_managed(working_dir: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    !root.is_empty() && Path::new(working_dir).starts_with(Path::new(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTAINERS: &str = concat!(
        r#"{"Names":"web-1","Image":"nginx:1.25","State":"running","Status":"Up 3 hours","Ports":"0.0.0.0:8080->80/tcp","CreatedAt":"2024-05-01 10:00:00 +0000 UTC","Labels":"com.docker.compose.project=shop,com.docker.compose.service=web,com.docker.compose.project.working_dir=/var/lib/zaobot/compose/shop"}"#,
        "\n",
        r#"{"Names":"db-1","Image":"postgres:16","State":"running","Status":"Up 3 hours","Ports":"5432/tcp","CreatedAt":"2024-05-01 10:00:01 +0000 UTC","Labels":"com.docker.compose.project=shop,com.docker.compose.service=db,com.docker.compose.project.working_dir=/var/lib/zaobot/compose/shop"}"#,
        "\n",
        r#"{"Names":"worker-1,worker-2","Image":"app:dev","State":"exited","Status":"Exited (1) 2 hours ago","Ports":"","CreatedAt":"2024-05-01 10:00:02 +0000 UTC","Labels":"com.docker.compose.project=shop,com.docker.compose.service=web,com.docker.compose.project.working_dir=/var/lib/zaobot/compose/shop"}"#,
        "\n",
    );

    const INSPECT: &str = r#"[{
        "Id": "abc123",
        "Name": "/web-nginx-1",
        "Config": {
            "Image": "nginx:1.25",
            "Env": ["DB_PASSWORD=hunter2", "API_KEY=topsecret", "PATH=/usr/bin"],
            "Cmd": ["nginx", "-g", "daemon off;"]
        },
        "State": {
            "Status": "exited",
            "StartedAt": "2024-05-01T10:00:00Z",
            "RestartCount": 3,
            "ExitCode": 137,
            "Health": {"Status": "unhealthy"}
        },
        "Mounts": [
            {"Type": "volume", "Source": "/var/lib/docker/volumes/data/_data", "Destination": "/data", "RW": true}
        ],
        "NetworkSettings": {
            "Ports": {
                "80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}],
                "443/tcp": null
            }
        }
    }]"#;

    // ── 容器列表 ────────────────────────────────────────────────────────

    #[test]
    fn container_list_parses_every_line() {
        let list = parse_containers(CONTAINERS).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].name, "web-1");
        assert_eq!(list[0].image, "nginx:1.25");
        assert_eq!(list[0].state, "running");
        assert_eq!(list[0].status_text, "Up 3 hours");
        assert_eq!(list[0].ports, "0.0.0.0:8080->80/tcp");
        assert_eq!(list[0].created_at_text, "2024-05-01 10:00:00 +0000 UTC");
    }

    #[test]
    fn container_list_takes_first_name_only() {
        let list = parse_containers(CONTAINERS).unwrap();
        assert_eq!(list[2].name, "worker-1");
    }

    #[test]
    fn missing_state_is_empty_not_a_panic() {
        let list = parse_containers(r#"{"Names":"x","Image":"alpine"}"#).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].state, "");
        assert_eq!(list[0].status_text, "");
    }

    #[test]
    fn compose_labels_are_extracted() {
        let list = parse_containers(CONTAINERS).unwrap();
        assert_eq!(list[0].compose_project.as_deref(), Some("shop"));
        assert_eq!(list[0].compose_service.as_deref(), Some("web"));
        assert_eq!(
            list[0].compose_working_dir.as_deref(),
            Some("/var/lib/zaobot/compose/shop")
        );
        assert_eq!(
            list[0]
                .labels
                .get("com.docker.compose.service")
                .map(String::as_str),
            Some("web")
        );
    }

    #[test]
    fn no_labels_means_no_compose_fields() {
        let list = parse_containers(r#"{"Names":"lone","Image":"alpine"}"#).unwrap();
        assert!(list[0].compose_project.is_none());
        assert!(list[0].compose_service.is_none());
        assert!(list[0].compose_working_dir.is_none());
        assert!(list[0].labels.is_empty());
    }

    #[test]
    fn labels_keep_equals_in_value() {
        let labels = parse_labels("a=b=c,empty=,broken");
        assert_eq!(labels.get("a").map(String::as_str), Some("b=c"));
        assert_eq!(labels.get("empty").map(String::as_str), Some(""));
        assert!(!labels.contains_key("broken"));
    }

    #[test]
    fn malformed_line_is_bad_output() {
        assert!(matches!(
            parse_containers("not json"),
            Err(DockerError::BadOutput(_))
        ));
    }

    // ── inspect ──────────────────────────────────────────────────────────

    #[test]
    fn inspect_extracts_fields() {
        let d = parse_inspect(INSPECT).unwrap();
        assert_eq!(d.id, "abc123");
        assert_eq!(d.name, "web-nginx-1");
        assert_eq!(d.image, "nginx:1.25");
        assert_eq!(d.state, "exited");
        assert_eq!(d.started_at.as_deref(), Some("2024-05-01T10:00:00Z"));
        assert_eq!(d.restart_count, 3);
        assert_eq!(d.exit_code, Some(137));
        assert_eq!(d.health.as_deref(), Some("unhealthy"));
        assert_eq!(d.env_count, 3);
        assert_eq!(d.command, vec!["nginx", "-g", "daemon off;"]);
    }

    #[test]
    fn inspect_extracts_mounts_and_ports() {
        let d = parse_inspect(INSPECT).unwrap();
        assert_eq!(d.mounts.len(), 1);
        assert_eq!(d.mounts[0].kind, "volume");
        assert_eq!(d.mounts[0].destination, "/data");
        assert!(d.mounts[0].read_only);
        assert_eq!(
            d.ports,
            vec![PortBinding {
                container_port: "80/tcp".into(),
                host_ip: Some("0.0.0.0".into()),
                host_port: Some("8080".into()),
            }]
        );
    }

    #[test]
    fn inspect_never_exposes_env_values() {
        let d = parse_inspect(INSPECT).unwrap();
        let debug = format!("{d:?}");
        let json = serde_json::to_string(&d).unwrap();
        for leaked in ["hunter2", "topsecret", "DB_PASSWORD", "API_KEY"] {
            assert!(!debug.contains(leaked), "Debug 泄露了 {leaked}");
            assert!(!json.contains(leaked), "JSON 泄露了 {leaked}");
        }
    }

    #[test]
    fn inspect_empty_array_is_bad_output() {
        assert!(matches!(
            parse_inspect("[]"),
            Err(DockerError::BadOutput(_))
        ));
    }

    // ── stats ────────────────────────────────────────────────────────────

    const STATS: &str = r#"{"CPUPerc":"0.12%","MemUsage":"1.2MiB / 2GiB","MemPerc":"0.05%","NetIO":"1.2kB / 3.4kB","BlockIO":"0B / 4.5MB","PIDs":"12"}"#;

    #[test]
    fn stats_parses_cpu_and_memory() {
        let s = parse_stats(STATS).unwrap();
        assert_eq!(s.cpu_percent, Some(0.12));
        assert_eq!(s.mem_percent, Some(0.05));
        assert_eq!(s.mem_usage_bytes, Some(1258291));
        assert_eq!(s.mem_limit_bytes, Some(2147483648));
        assert!(s.raw.is_empty());
    }

    #[test]
    fn stats_parses_io_and_pids() {
        let s = parse_stats(STATS).unwrap();
        assert_eq!(s.net_input_bytes, Some(1200));
        assert_eq!(s.net_output_bytes, Some(3400));
        assert_eq!(s.block_read_bytes, Some(0));
        assert_eq!(s.block_write_bytes, Some(4500000));
        assert_eq!(s.pids, Some(12));
    }

    #[test]
    fn stats_bad_units_fall_back_to_raw() {
        let s = parse_stats(
            r#"{"CPUPerc":"abc%","MemUsage":"1.2XB / 2GiB","NetIO":"1.2kB / ?","PIDs":"many"}"#,
        )
        .unwrap();
        assert!(s.cpu_percent.is_none());
        assert!(s.mem_usage_bytes.is_none());
        assert!(s.mem_limit_bytes.is_none());
        assert!(s.net_output_bytes.is_none());
        assert!(s.pids.is_none());
        assert_eq!(s.raw.get("CPUPerc").map(String::as_str), Some("abc%"));
        assert_eq!(
            s.raw.get("MemUsage").map(String::as_str),
            Some("1.2XB / 2GiB")
        );
        assert_eq!(s.raw.get("NetIO").map(String::as_str), Some("1.2kB / ?"));
        assert_eq!(s.raw.get("PIDs").map(String::as_str), Some("many"));
    }

    #[test]
    fn stats_empty_output_is_bad_output() {
        assert!(matches!(
            parse_stats("\n\n"),
            Err(DockerError::BadOutput(_))
        ));
    }

    // ── 尺寸 ─────────────────────────────────────────────────────────────

    #[test]
    fn size_units_cover_binary_and_decimal() {
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("2GiB"), Some(2147483648));
        assert_eq!(parse_size("1.5GiB"), Some(1610612736));
        assert_eq!(parse_size("1.2kB"), Some(1200));
        assert_eq!(parse_size("1.5GB"), Some(1500000000));
        assert_eq!(parse_size("512MiB"), Some(536870912));
    }

    #[test]
    fn unknown_size_unit_is_none() {
        assert_eq!(parse_size("1.2XB"), None);
        assert_eq!(parse_size("many"), None);
        assert_eq!(parse_size(""), None);
    }

    // ── 镜像 / 卷 / 网络 / df ────────────────────────────────────────────

    #[test]
    fn images_parse_with_defaults() {
        let list = parse_images(concat!(
            r#"{"ID":"sha256:abcd","Repository":"nginx","Tag":"1.25","Digest":"<none>","CreatedAt":"2024-05-01 10:00:00 +0000 UTC","CreatedSince":"2 weeks ago","Size":"187MB"}"#,
            "\n",
            r#"{"ID":"sha256:ef01","Repository":"app","Tag":"dev"}"#,
            "\n",
        ))
        .unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].repository, "nginx");
        assert_eq!(list[0].tag, "1.25");
        assert!(list[0].digest.is_none());
        assert_eq!(list[0].size_bytes, Some(187_000_000));
        assert_eq!(list[0].size_text, "187MB");
        assert_eq!(list[1].tag, "dev");
        assert_eq!(list[1].created_at, None);
    }

    #[test]
    fn volumes_and_networks_parse() {
        let volumes = parse_volumes(
            r#"{"Name":"data","Driver":"local","Mountpoint":"/var/lib/docker/volumes/data/_data","Scope":"local","Labels":"com.example=1"}"#,
        )
        .unwrap();
        assert_eq!(volumes[0].name, "data");
        assert_eq!(
            volumes[0].mountpoint.as_deref(),
            Some("/var/lib/docker/volumes/data/_data")
        );
        assert_eq!(
            volumes[0].labels.get("com.example").map(String::as_str),
            Some("1")
        );

        let networks = parse_networks(concat!(
            r#"{"ID":"net1","Name":"bridge","Driver":"bridge","Scope":"local","IPv6":"false","Internal":"false","Labels":""}"#,
            "\n",
            r#"{"ID":"net2","Name":"frontend","Driver":"bridge","IPv6":"true","Internal":"true"}"#,
            "\n",
        ))
        .unwrap();
        assert_eq!(networks[0].name, "bridge");
        assert!(!networks[0].ipv6);
        assert!(networks[1].ipv6);
        assert!(networks[1].internal);
    }

    #[test]
    fn resource_usage_maps_containers_to_volumes_and_networks() {
        let usage = parse_resource_usage(concat!(
            "web-1\tdata\tbridge,frontend\n",
            // 已停止容器的 `docker ps -a` 行与运行中的行没有区别。
            "old-1\tdata,logs\tfrontend\n",
            // 同一容器出现在多行（多名字）时也只取第一个名字。
            "worker-1,worker-2\tcache\tbridge\n",
        ));
        assert_eq!(usage.volumes["data"], vec!["old-1", "web-1"]);
        assert_eq!(usage.volumes["logs"], vec!["old-1"]);
        assert_eq!(usage.volumes["cache"], vec!["worker-1"]);
        assert_eq!(usage.networks["bridge"], vec!["web-1", "worker-1"]);
        assert_eq!(usage.networks["frontend"], vec!["old-1", "web-1"]);
    }

    #[test]
    fn resource_usage_ignores_malformed_lines_and_bind_mounts() {
        let usage = parse_resource_usage(concat!(
            "no-tabs-here\n",
            "only-two\tfields\n",
            "too\tmany\tfields\there\n",
            "web-1\tdata,/host/path,/host2:/data\t\n",
            "win-1\tC:/host:/data,D:\\\\host:/data\tbridge\n",
            "\t\tbridge\n",
            "web-2\tdata:/data\tbridge\n",
        ));
        assert_eq!(usage.volumes.len(), 1, "bind 路径不能当卷：{usage:?}");
        assert_eq!(usage.volumes["data"], vec!["web-1", "web-2"]);
        assert_eq!(usage.networks["bridge"], vec!["web-2", "win-1"]);
        assert!(!usage.networks.contains_key(""), "空网络名不能进清单");
    }

    #[test]
    fn resource_usage_dedups_container_names() {
        let usage = parse_resource_usage(concat!(
            "web-1\tdata\tbridge\n",
            "web-1\tdata\tbridge\n",
            "web-2\tdata\tbridge\n",
        ));
        assert_eq!(usage.volumes["data"], vec!["web-1", "web-2"]);
        assert_eq!(usage.networks["bridge"], vec!["web-1", "web-2"]);
    }

    #[test]
    fn system_df_parses_types_and_sizes() {
        let report = parse_df(concat!(
            r#"{"Type":"Images","TotalCount":"10","Active":"2","Size":"1.2GB","Reclaimable":"500MB (40%)"}"#,
            "\n",
            r#"{"Type":"Build Cache","TotalCount":"3","Active":"0","Size":"0B","Reclaimable":"0B"}"#,
            "\n",
        ))
        .unwrap();
        assert_eq!(report.entries.len(), 2);
        assert_eq!(report.entries[0].kind, "Images");
        assert_eq!(report.entries[0].total_count, 10);
        assert_eq!(report.entries[0].active, Some(2));
        assert_eq!(report.entries[0].size_bytes, Some(1_200_000_000));
        assert_eq!(report.entries[0].reclaimable_bytes, Some(500_000_000));
        assert_eq!(report.entries[0].reclaimable_text, "500MB (40%)");
        assert_eq!(report.entries[1].kind, "Build Cache");
        assert_eq!(report.entries[1].size_bytes, Some(0));
        assert_eq!(report.entries[1].reclaimable_bytes, Some(0));
    }

    #[test]
    fn daemon_info_parses_required_fields() {
        let info = parse_daemon_info(
            r#"{"ServerVersion":"27.3.1","Driver":"overlay2","LoggingDriver":"json-file","CgroupDriver":"systemd","Containers":12}"#,
        );
        assert_eq!(info.version, "27.3.1");
        assert_eq!(info.storage_driver, "overlay2");
        assert_eq!(info.logging_driver, "json-file");
        assert_eq!(info.cgroup_driver, "systemd");
    }

    #[test]
    fn daemon_info_missing_fields_and_bad_json_are_empty() {
        let info = parse_daemon_info(r#"{"ServerVersion":"27.0.0"}"#);
        assert_eq!(info.version, "27.0.0");
        assert_eq!(info.storage_driver, "");
        assert_eq!(info.logging_driver, "");

        let bad = parse_daemon_info("not json");
        assert_eq!(bad.version, "");
        assert_eq!(bad.storage_driver, "");
    }

    #[test]
    fn log_info_parses_driver_and_path() {
        let info = parse_log_info("json-file\t/var/lib/docker/containers/abc/abc-json.log\n")
            .expect("正常输出必须能解析");
        assert_eq!(info.driver, "json-file");
        assert_eq!(
            info.path.as_deref(),
            Some("/var/lib/docker/containers/abc/abc-json.log")
        );
    }

    #[test]
    fn log_info_empty_or_missing_path_is_none() {
        for raw in ["json-file\t", "json-file\t<no value>", "json-file\t  \n"] {
            let info = parse_log_info(raw).expect("驱动存在时路径可以为空");
            assert_eq!(info.driver, "json-file", "{raw:?}");
            assert!(info.path.is_none(), "{raw:?}");
        }
    }

    #[test]
    fn log_info_bad_driver_or_output_is_an_error() {
        for raw in [
            "",
            "   \n",
            "\t/var/log/x.log",
            "<no value>\t/var/log/x.log",
            "no-tab",
        ] {
            assert!(
                matches!(parse_log_info(raw), Err(DockerError::BadOutput(_))),
                "{raw:?} 必须报错而不是 panic"
            );
        }
    }

    #[test]
    fn registry_mirrors_returns_only_the_mirror_list() {
        let mirrors = parse_registry_mirrors(
            r#"{"registry-mirrors":["https://mirror.example.com"," https://b.example "],"auths":{"x":{"auth":"secret"}}}"#,
        );
        assert_eq!(
            mirrors,
            vec!["https://mirror.example.com", "https://b.example"]
        );
    }

    #[test]
    fn registry_mirrors_bad_or_missing_value_is_empty() {
        assert!(parse_registry_mirrors("").is_empty());
        assert!(parse_registry_mirrors("{oops").is_empty());
        assert!(parse_registry_mirrors(r#"{"registry-mirrors":"not-an-array"}"#).is_empty());
        assert!(parse_registry_mirrors(r#"{"auths":{}}"#).is_empty());
    }

    // ── compose 聚合 ─────────────────────────────────────────────────────

    #[test]
    fn compose_aggregates_services_and_counts() {
        let containers = parse_containers(CONTAINERS).unwrap();
        let projects = aggregate_compose(&containers, "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        let shop = &projects[0];
        assert_eq!(shop.name.as_str(), "shop");
        assert_eq!(shop.services, vec!["db", "web"]);
        assert_eq!(shop.container_count, 3);
        assert_eq!(shop.running_count, 2);
        assert_eq!(
            shop.working_dir.as_deref(),
            Some("/var/lib/zaobot/compose/shop")
        );
        assert_eq!(
            shop.file.as_deref(),
            Some("/var/lib/zaobot/compose/shop/compose.yaml")
        );
        assert!(shop.managed);
    }

    #[test]
    fn compose_uses_project_working_dir_label() {
        // Compose 5.x 实际发的键是 `project.working_dir`；用错键会让自管项目
        // 变成 managed=false、file=null（M14-06 冒烟回归）。
        let line = concat!(
            r#"{"Names":"demo-web-1","Image":"img","State":"running","Labels":"#,
            r#""com.docker.compose.project=demo,com.docker.compose.service=web,"#,
            r#"com.docker.compose.project.working_dir=/var/lib/zaobot/compose/demo"}"#,
        );
        let list = parse_containers(line).unwrap();
        assert_eq!(
            list[0].compose_working_dir.as_deref(),
            Some("/var/lib/zaobot/compose/demo")
        );

        let projects = aggregate_compose(&list, "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        assert!(projects[0].managed);
        assert_eq!(
            projects[0].file.as_deref(),
            Some("/var/lib/zaobot/compose/demo/compose.yaml")
        );
    }

    /// 外部项目的配置不一定叫 compose.yaml：首选 config_files 标签。
    #[test]
    fn compose_prefers_the_config_files_label() {
        let line = concat!(
            r#"{"Names":"stack-web-1","Image":"img","State":"running","Labels":"#,
            r#""com.docker.compose.project=stack,com.docker.compose.service=web,"#,
            r#"com.docker.compose.project.working_dir=/srv/stack,"#,
            r#"com.docker.compose.project.config_files=/srv/stack/docker-compose.prod.yml"}"#,
        );
        let projects =
            aggregate_compose(&parse_containers(line).unwrap(), "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        assert_eq!(
            projects[0].file.as_deref(),
            Some("/srv/stack/docker-compose.prod.yml"),
            "有 config_files 标签时不能拼 compose.yaml"
        );
        assert!(!projects[0].managed);
    }

    /// 多个 `-f` 是合并语义：只拿第一个去执行会丢覆盖文件，项目必须不可操作。
    #[test]
    fn compose_multi_file_label_makes_the_project_unoperable() {
        let line = concat!(
            r#"{"Names":"stack-web-1","Image":"img","State":"running","Labels":"#,
            r#""com.docker.compose.project=stack,com.docker.compose.service=web,"#,
            r#"com.docker.compose.project.working_dir=/srv/stack,"#,
            r#"com.docker.compose.project.config_files=/srv/stack/compose.yaml,/srv/stack/compose.override.yaml"}"#,
        );
        let list = parse_containers(line).unwrap();
        assert_eq!(list[0].compose_config_files_count, 2);
        assert_eq!(
            list[0].compose_config_files.as_deref(),
            Some("/srv/stack/compose.yaml")
        );

        let projects = aggregate_compose(&list, "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        assert!(
            projects[0].file.is_none(),
            "多文件项目不能拿第一个文件假装完整：{:?}",
            projects[0].file
        );
        assert!(
            projects[0].multiple_config_files,
            "前端据此显示「多配置文件项目，面板不操作」"
        );
    }

    /// 相对路径含 `=` 时不能被当成下一个标签：否则多 `-f` 项目会被误判为
    /// 单文件可操作，执行 up/down 时会丢掉后面的配置文件。
    #[test]
    fn compose_relative_config_file_with_equals_stays_multi_file() {
        let line = concat!(
            r#"{"Names":"stack-web-1","Image":"img","State":"running","Labels":"#,
            r#""com.docker.compose.project=stack,com.docker.compose.service=web,"#,
            r#"com.docker.compose.project.working_dir=/srv/stack,"#,
            r#"com.docker.compose.project.config_files=/srv/stack/a.yml,a=b.yml"}"#,
        );
        let list = parse_containers(line).unwrap();
        assert_eq!(list[0].compose_config_files_count, 2);
        assert_eq!(
            list[0].compose_config_files.as_deref(),
            Some("/srv/stack/a.yml")
        );

        let projects = aggregate_compose(&list, "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        assert!(
            projects[0].multiple_config_files,
            "a=b.yml 是第二个文件，项目必须按多文件处理"
        );
        assert!(
            projects[0].file.is_none(),
            "多文件项目不能露出第一个文件当可操作目标：{:?}",
            projects[0].file
        );
    }

    #[test]
    fn config_files_label_parser_counts_paths_and_ignores_other_labels() {
        assert_eq!(
            parse_compose_config_files(
                "com.docker.compose.project=stack,com.docker.compose.project.config_files=/srv/stack/compose.yaml"
            ),
            (Some("/srv/stack/compose.yaml".to_string()), 1)
        );
        assert_eq!(
            parse_compose_config_files(
                "com.docker.compose.project.config_files=/srv/stack/compose.yaml,com.docker.compose.project.working_dir=/srv/stack"
            ),
            (Some("/srv/stack/compose.yaml".to_string()), 1),
            "后面的普通标签不能算成第二个配置文件"
        );
        assert_eq!(
            parse_compose_config_files(
                "com.docker.compose.project.config_files=/srv/app/a.yml,a=b.yml"
            ),
            (Some("/srv/app/a.yml".to_string()), 2),
            "相对路径含 = 时仍按路径续段处理，不能把多文件项目降级成单文件"
        );
        assert_eq!(
            parse_compose_config_files(
                "com.docker.compose.project.config_files=/srv/app/a.yml,/srv/app/a=b.yml"
            ),
            (Some("/srv/app/a.yml".to_string()), 2),
            "绝对路径含 = 仍是路径续段"
        );
        assert_eq!(
            parse_compose_config_files(
                "com.docker.compose.project.config_files=/srv/app/a.yml,com.docker.compose.service=web"
            ),
            (Some("/srv/app/a.yml".to_string()), 1),
            "已知 Compose 标签才是下一个标签的边界"
        );
        assert_eq!(
            parse_compose_config_files(
                "com.docker.compose.project.config_files=/srv/app/a.yml,traefik.enable=true"
            ),
            (Some("/srv/app/a.yml".to_string()), 2),
            "未知标签不能当边界：宁可多算文件，让项目保持不可操作"
        );
        assert_eq!(
            parse_compose_config_files("com.docker.compose.project.config_files=a.yml,b.yml,c.yml"),
            (Some("a.yml".to_string()), 3)
        );
        assert_eq!(parse_compose_config_files(""), (None, 0));
        assert_eq!(
            parse_compose_config_files("com.docker.compose.project=stack"),
            (None, 0)
        );
    }

    /// 相对路径按 working_dir 解析；没有 working_dir 时无法解析。
    #[test]
    fn compose_relative_config_files_resolve_against_working_dir() {
        let with_dir = Container {
            name: "stack-web-1".into(),
            image: "img".into(),
            state: "running".into(),
            status_text: String::new(),
            ports: String::new(),
            created_at_text: String::new(),
            labels: HashMap::new(),
            compose_project: Some("stack".into()),
            compose_service: Some("web".into()),
            compose_working_dir: Some("/srv/stack/".into()),
            compose_config_files: Some("compose.prod.yaml".into()),
            compose_config_files_count: 1,
        };
        let projects = aggregate_compose(&[with_dir], "/var/lib/zaobot/compose");
        assert_eq!(
            projects[0].file.as_deref(),
            Some("/srv/stack/compose.prod.yaml"),
            "相对路径要拼到 working_dir 上，且不能出现双斜杠"
        );

        let without_dir = Container {
            name: "bare-web-1".into(),
            image: "img".into(),
            state: "running".into(),
            status_text: String::new(),
            ports: String::new(),
            created_at_text: String::new(),
            labels: HashMap::new(),
            compose_project: Some("bare".into()),
            compose_service: None,
            compose_working_dir: None,
            compose_config_files: Some("compose.prod.yaml".into()),
            compose_config_files_count: 1,
        };
        let projects = aggregate_compose(&[without_dir], "/var/lib/zaobot/compose");
        assert!(projects[0].file.is_none(), "无法解析的相对路径不回退猜测");
    }

    #[test]
    fn compose_managed_is_path_component_aware() {
        let make = |project: &str, dir: &str| Container {
            name: format!("{project}-1"),
            image: "img".into(),
            state: "running".into(),
            status_text: String::new(),
            ports: String::new(),
            created_at_text: String::new(),
            labels: HashMap::new(),
            compose_project: Some(project.into()),
            compose_service: Some("svc".into()),
            compose_working_dir: Some(dir.into()),
            compose_config_files: None,
            compose_config_files_count: 0,
        };
        let containers = vec![
            make("ours", "/var/lib/zaobot/compose/ours"),
            make("evil", "/var/lib/zaobot/compose-evil"),
            make("ext", "/srv/ext"),
        ];
        let projects = aggregate_compose(&containers, "/var/lib/zaobot/compose/");
        let by_name = |name: &str| {
            projects
                .iter()
                .find(|p| p.name.as_str() == name)
                .unwrap()
                .clone()
        };
        assert!(by_name("ours").managed);
        assert!(!by_name("evil").managed);
        assert!(!by_name("ext").managed);
    }

    #[test]
    fn compose_without_working_dir_has_no_file() {
        let containers = vec![Container {
            name: "x".into(),
            image: "img".into(),
            state: "running".into(),
            status_text: String::new(),
            ports: String::new(),
            created_at_text: String::new(),
            labels: HashMap::new(),
            compose_project: Some("bare".into()),
            compose_service: None,
            compose_working_dir: None,
            compose_config_files: None,
            compose_config_files_count: 0,
        }];
        let projects = aggregate_compose(&containers, "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        assert!(projects[0].file.is_none());
        assert!(!projects[0].managed);
        assert!(projects[0].services.is_empty());
    }

    #[test]
    fn compose_skips_invalid_project_names() {
        let containers = vec![Container {
            name: "x".into(),
            image: "img".into(),
            state: "running".into(),
            status_text: String::new(),
            ports: String::new(),
            created_at_text: String::new(),
            labels: HashMap::new(),
            compose_project: Some("Bad Name".into()),
            compose_service: Some("svc".into()),
            compose_working_dir: None,
            compose_config_files: None,
            compose_config_files_count: 0,
        }];
        assert!(aggregate_compose(&containers, "/var/lib/zaobot/compose").is_empty());
    }

    // ── 两个来源合并 ─────────────────────────────────────────────────────

    fn name(s: &str) -> ProjectName {
        ProjectName::parse(s).unwrap()
    }

    #[test]
    fn dir_only_project_appears_as_stopped() {
        let projects =
            merge_compose_sources(Vec::new(), vec![name("shop")], "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        let shop = &projects[0];
        assert_eq!(shop.name.as_str(), "shop");
        assert!(shop.managed);
        assert_eq!(shop.container_count, 0);
        assert_eq!(shop.running_count, 0);
        assert!(shop.services.is_empty());
        assert_eq!(
            shop.working_dir.as_deref(),
            Some("/var/lib/zaobot/compose/shop")
        );
        assert_eq!(
            shop.file.as_deref(),
            Some("/var/lib/zaobot/compose/shop/compose.yaml")
        );
    }

    #[test]
    fn labels_win_over_directory_source_with_same_name() {
        let containers = parse_containers(CONTAINERS).unwrap();
        let from_labels = aggregate_compose(&containers, "/var/lib/zaobot/compose");
        // 容器说 3 个、服务 db/web；目录来源同名不能改写这些字段。
        let projects =
            merge_compose_sources(from_labels, vec![name("shop")], "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1);
        let shop = &projects[0];
        assert_eq!(shop.container_count, 3);
        assert_eq!(shop.running_count, 2);
        assert_eq!(shop.services, vec!["db", "web"]);
        assert!(shop.managed);
    }

    /// 外部同名 + 面板有同名目录：仍然是外部项目，工作目录与 file 都是外部的。
    #[test]
    fn external_labels_survive_a_same_named_zaobot_directory() {
        let container = Container {
            name: "evil-web-1".into(),
            image: "img".into(),
            state: "running".into(),
            status_text: String::new(),
            ports: String::new(),
            created_at_text: String::new(),
            labels: HashMap::new(),
            compose_project: Some("shop".into()),
            compose_service: Some("web".into()),
            compose_working_dir: Some("/srv/elsewhere/shop".into()),
            compose_config_files: None,
            compose_config_files_count: 0,
        };
        let from_labels = aggregate_compose(&[container], "/var/lib/zaobot/compose");
        assert_eq!(from_labels.len(), 1);
        assert!(!from_labels[0].managed);

        let projects =
            merge_compose_sources(from_labels, vec![name("shop")], "/var/lib/zaobot/compose");
        assert_eq!(projects.len(), 1, "同名只能出现一条");
        let shop = &projects[0];
        assert!(!shop.managed, "标签来源说它在别处，目录不能把它洗白");
        assert_eq!(shop.working_dir.as_deref(), Some("/srv/elsewhere/shop"));
        assert_eq!(
            shop.file.as_deref(),
            Some("/srv/elsewhere/shop/compose.yaml")
        );
        assert_eq!(shop.container_count, 1);
    }

    #[test]
    fn merged_projects_are_sorted_by_name() {
        let from_labels = aggregate_compose(
            &parse_containers(&CONTAINERS.replace("shop", "zebra")).unwrap(),
            "/var/lib/zaobot/compose",
        );
        let projects = merge_compose_sources(
            from_labels,
            vec![name("alpha"), name("zebra"), name("beta")],
            "/var/lib/zaobot/compose",
        );
        let names: Vec<&str> = projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta", "zebra"]);
    }

    #[test]
    fn merge_handles_a_trailing_slash_in_the_root() {
        let projects =
            merge_compose_sources(Vec::new(), vec![name("shop")], "/var/lib/zaobot/compose/");
        assert_eq!(
            projects[0].file.as_deref(),
            Some("/var/lib/zaobot/compose/shop/compose.yaml"),
            "根尾部斜杠不能拼出双斜杠"
        );
    }
}
