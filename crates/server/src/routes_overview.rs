//! 总览聚合：一次请求给首页全部数据。
//!
//! `GET /api/overview` 的每个块**各自降级**：该块拿不到就给 `null`，并在顶层
//! `notes` 里写一句人能看懂的原因，绝不让整页变成 500。主机读数复用
//! [`HostMonitor`](zaobot_core::host::HostMonitor) 的同一个实例（不能另起
//! sysinfo——CPU 百分比要靠两次采样差值）；站点走一次目录扫描，容器走已缓存
//! 的 docker 探测，数据库数读 `/env` 的环境快照（不在这里触发全量扫描）。
//!
//! 单位（与任务书的示例一致）：
//!
//! - `memory.*`：MB，整数
//! - `disk.mounts[].used/total`：GB，保留 1 位小数
//! - `cpu.usage_percent`：百分比，保留 1 位小数
//! - `network.rx_bytes/tx_bytes`：字节，自面板启动后首次读取 /proc/net/dev 以来累计
//!
//! 网络累计读 `/proc/net/dev`，**排除** `lo`、`docker*`、`veth*`、`br-*`。
//! 首次成功读取记为基线（`since` 是那一刻的 unix 秒），之后只做差值；
//! 接口计数器回绕/重置时把该接口的基线换成当前值，避免出现异常大的差值。
//! **接口本身不持久化，面板重启即归零**——文案在 `network.note` 里。
//!
//! 快捷入口存设置 `overview.shortcuts`（JSON 字符串），默认 4 个。
//! 写入口只有 `PUT /api/overview/shortcuts`：数组 ≤12、path 白名单、
//! label 1..12 字符；不合法返回 400 并指出第几条。落库后写 `overview_shortcuts`
//! 审计。`/api/settings` 也能写这个键（它只是文本），所以读路径必须自己再校验：
//! 库里坏掉的 JSON 回落到默认值并给 note，而不是让总览 500。
//!
//! `GET /api/overview` 的 `shortcuts_allowed` 与 PUT 的校验读同一份
//! `SHORTCUT_OPTIONS`：固定页面 + 4 个自动化页面，前端不必再抄一份清单。

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use zaobot_core::model::SystemInfo;
use zaobot_core::settings::{OVERVIEW_SHORTCUTS_DEFAULT, OVERVIEW_SHORTCUTS_KEY};
use zaobot_tools::Limit;
use zaobot_tools::spec::{ServiceListArgs, ServiceState};

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 快捷入口允许的页面清单。
///
/// `GET /api/overview` 的 `shortcuts_allowed` 与 `PUT /api/overview/shortcuts`
/// 的校验都读这一份，前端不再自己抄白名单。自动化组（剧本/定时/执行记录/待批准）
/// 已从产品移除，路径清单同步收窄，避免保存出打不开的快捷入口。
const SHORTCUT_OPTIONS: &[(&str, &str)] = &[
    ("/", "总览"),
    ("/bot", "Bot"),
    ("/sites", "网站"),
    ("/containers", "容器"),
    ("/files", "文件"),
    ("/databases", "数据库"),
    ("/metrics", "监控"),
    ("/security", "安全"),
    ("/env", "环境"),
    ("/settings", "设置"),
];
const MAX_SHORTCUTS: usize = 12;
const MAX_LABEL_CHARS: usize = 12;

const NET_NOTE: &str = "自面板启动后首次读取 /proc/net/dev 以来累计；面板重启后归零；已排除 lo、docker*、veth*、br-* 虚拟接口";
const DB_NOTE: &str = "已识别的数据库服务（面板尚未管理数据库实例）";
const SERVICES_PENDING_NOTE: &str = "环境探测尚未完成，稍后刷新";
/// discover 里数据库组件的 kind。MySQL 与 MariaDB 共用 `mysql` 一条记录。
const DB_KINDS: &[&str] = &["mysql", "mariadb", "postgres", "postgresql"];
/// systemd 失败单元缓存有效期（C29-03）。总览每 10 秒轮询，不能每次都跑 systemctl。
const FAILED_UNITS_TTL_SECS: i64 = 60;
/// 失败单元一次最多取多少条（`Limit` 的上限也是 200）。
const FAILED_UNITS_LIMIT: u8 = Limit::MAX;

// ---------- 快捷入口 ----------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shortcut {
    pub path: String,
    pub label: String,
}

fn default_shortcuts() -> Vec<Shortcut> {
    serde_json::from_str(OVERVIEW_SHORTCUTS_DEFAULT).expect("默认快捷入口必须是合法 JSON")
}

/// 可选择的快捷入口清单（固定页面 10 个 + 自动化页面 4 个）。
fn shortcut_options() -> Vec<Shortcut> {
    SHORTCUT_OPTIONS
        .iter()
        .map(|(path, label)| Shortcut {
            path: (*path).to_string(),
            label: (*label).to_string(),
        })
        .collect()
}

/// 允许的页面路径——错误提示里列出这一串。
fn fixed_paths_hint() -> String {
    SHORTCUT_OPTIONS
        .iter()
        .map(|(path, _)| *path)
        .collect::<Vec<_>>()
        .join("、")
}

/// path 必须是固定清单里的一项。没有通配前缀：快捷入口只能指向真实存在的页面。
fn allowed_path(path: &str) -> bool {
    SHORTCUT_OPTIONS.iter().any(|(p, _)| *p == path)
}

fn validate_shortcuts(items: Vec<Shortcut>) -> Result<Vec<Shortcut>, String> {
    if items.len() > MAX_SHORTCUTS {
        return Err(format!(
            "最多 {MAX_SHORTCUTS} 条快捷入口，收到 {} 条",
            items.len()
        ));
    }
    for (i, item) in items.iter().enumerate() {
        if !allowed_path(&item.path) {
            return Err(format!(
                "第 {} 条快捷入口的 path `{}` 不在允许清单里（允许：{}）",
                i + 1,
                item.path,
                fixed_paths_hint()
            ));
        }
        let len = item.label.chars().count();
        if len == 0 || len > MAX_LABEL_CHARS {
            return Err(format!(
                "第 {} 条快捷入口的 label 需为 1..{MAX_LABEL_CHARS} 个字符，收到 {len} 个",
                i + 1
            ));
        }
        if item.label.trim().is_empty() {
            return Err(format!(
                "第 {} 条快捷入口的 label 需为 1..{MAX_LABEL_CHARS} 个字符且不能只有空白",
                i + 1
            ));
        }
    }
    Ok(items)
}

/// 解析 PUT 请求体。接受裸数组或 `{"shortcuts": [...]}`。
pub(crate) fn parse_shortcuts_body(body: &[u8]) -> Result<Vec<Shortcut>, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|e| format!("快捷入口 JSON 无效：{e}"))?;
    let array = match value {
        Value::Array(items) => items,
        Value::Object(mut map) => match map.remove("shortcuts") {
            Some(Value::Array(items)) if map.is_empty() => items,
            Some(Value::Array(_)) => {
                return Err("请求体除 shortcuts 外不能有其它字段".into());
            }
            Some(_) => return Err("shortcuts 必须是数组".into()),
            None => return Err("请求体缺少 shortcuts 数组".into()),
        },
        _ => return Err("请求体必须是快捷入口数组（或 {\"shortcuts\": [...]}）".into()),
    };

    if array.len() > MAX_SHORTCUTS {
        return Err(format!(
            "最多 {MAX_SHORTCUTS} 条快捷入口，收到 {} 条",
            array.len()
        ));
    }

    let mut items = Vec::with_capacity(array.len());
    for (i, item) in array.into_iter().enumerate() {
        let shortcut: Shortcut = serde_json::from_value(item)
            .map_err(|e| format!("第 {} 条快捷入口格式不正确：{e}", i + 1))?;
        items.push(shortcut);
    }
    validate_shortcuts(items)
}

/// 从设置里读快捷入口。坏值回落默认值并给出 note，总览不因此失败。
fn current_shortcuts(raw: &str) -> (Vec<Shortcut>, Option<String>) {
    match serde_json::from_str::<Vec<Shortcut>>(raw) {
        Ok(items) => match validate_shortcuts(items) {
            Ok(items) => (items, None),
            Err(e) => (
                default_shortcuts(),
                Some(format!("快捷入口设置无效（{e}），已使用默认值")),
            ),
        },
        Err(e) => (
            default_shortcuts(),
            Some(format!("快捷入口设置不是有效 JSON（{e}），已使用默认值")),
        ),
    }
}

pub async fn put_shortcuts(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let items = parse_shortcuts_body(&body).map_err(ApiError::BadRequest)?;
    let raw = serde_json::to_string(&items)
        .map_err(|e| ApiError::Internal(format!("序列化快捷入口失败：{e}")))?;

    state
        .settings
        .update(&BTreeMap::from([(OVERVIEW_SHORTCUTS_KEY.to_string(), raw)]))?;

    let detail = items
        .iter()
        .map(|s| format!("{}({})", s.path, s.label))
        .collect::<Vec<_>>()
        .join(", ");
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "overview_shortcuts",
        Some(&format!("{} 条：{detail}", items.len())),
    )?;

    Ok(Json(json!({ "shortcuts": items })))
}

// ---------- 主机读数 ----------

/// `HostMonitor` 初始化失败时的降级标记。`degraded()` 里这两个值同时为 0。
fn is_degraded(s: &SystemInfo) -> bool {
    s.cpu_count == 0 && s.mem_total == 0
}

fn round1(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

fn bytes_to_mb(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

fn bytes_to_gb(bytes: u64) -> f64 {
    round1(bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

struct Machine {
    host: Value,
    load: Value,
    cpu: Value,
    memory: Value,
    disk: Value,
}

/// 从一份快照拼出主机相关的五个块。`None` = sysinfo 初始化失败。
///
/// 抽成纯函数是为了能测降级：测试不可能让进程里的 `HostMonitor` 恒失败，
/// 但可以直接喂一份与 `HostMonitor::degraded()` 同形的快照。
fn machine_json(s: &SystemInfo, ips: &[String]) -> Option<Machine> {
    if is_degraded(s) {
        return None;
    }

    let mounts: Vec<Value> = s
        .disks
        .iter()
        .map(|d| {
            json!({
                "mount": d.mount,
                "fs": d.fs,
                "used": bytes_to_gb(d.total.saturating_sub(d.available)),
                "total": bytes_to_gb(d.total),
            })
        })
        .collect();

    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let distro_family = zaobot_discover::system::parse_distro_family(&os_release);
    let selinux = zaobot_discover::system::probe_selinux(std::path::Path::new("/")).as_str();

    Some(Machine {
        host: json!({
            "hostname": s.hostname,
            "timezone": s.timezone,
            "os": s.os,
            "distro_family": distro_family,
            "selinux": selinux,
            "kernel": s.kernel,
            "arch": s.arch,
            "ips": ips,
            "uptime_secs": s.uptime_secs,
            "zaobot_uptime_secs": s.zaobot_uptime_secs,
            "sampled_at": s.sampled_at,
        }),
        load: json!({
            "one": s.load_avg[0],
            "five": s.load_avg[1],
            "fifteen": s.load_avg[2],
        }),
        cpu: json!({
            "usage_percent": round1(f64::from(s.cpu_usage)),
            "cores": s.cpu_count,
        }),
        memory: json!({
            "used": bytes_to_mb(s.mem_used),
            "total": bytes_to_mb(s.mem_total),
            "swap_used": bytes_to_mb(s.swap_used),
            "swap_total": bytes_to_mb(s.swap_total),
        }),
        disk: json!({ "mounts": mounts }),
    })
}

/// 非回环的 IPv4 地址，排除与网络累计同类的虚拟接口。
///
/// 用 `getifaddrs` 而不是跑命令：这里只需要几微秒，且不希望为一个展示字段
/// 引入子进程。非 unix 平台返回空列表（面板的生产平台是 Linux）。
#[cfg(unix)]
fn local_ips() -> Vec<String> {
    use std::ffi::CStr;
    use std::net::Ipv4Addr;

    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs 成功时返回一条由 freeifaddrs 释放的链表，
    // 下面的遍历只读链表，不保存任何指针到函数外。
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Vec::new();
        }

        let mut out: Vec<String> = Vec::new();
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().to_string();
                let addr = &*ifa.ifa_addr;
                if addr.sa_family as i32 == libc::AF_INET && keep_iface(&name) {
                    let sin = &*(ifa.ifa_addr as *const libc::sockaddr_in);
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    let text = ip.to_string();
                    // 回环与链路本地地址不是「服务器地址」，不占首页的位置。
                    if !ip.is_loopback() && !ip.is_link_local() && !out.contains(&text) {
                        out.push(text);
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
        out
    }
}

#[cfg(not(unix))]
fn local_ips() -> Vec<String> {
    Vec::new()
}

// ---------- 网络累计 ----------

/// 与读数同一个排除口径：回环与容器/虚拟网桥不计入「服务器流量」。
fn keep_iface(name: &str) -> bool {
    name != "lo"
        && !name.starts_with("docker")
        && !name.starts_with("veth")
        && !name.starts_with("br-")
}

/// `/proc/net/dev` → (接口 → (rx, tx))。只收排除规则之后的接口。
fn parse_net_dev(text: &str) -> (HashMap<String, (u64, u64)>, Vec<String>) {
    let mut map: HashMap<String, (u64, u64)> = HashMap::new();
    let mut ifaces: Vec<String> = Vec::new();

    for line in text.lines() {
        let Some((raw_name, rest)) = line.split_once(':') else {
            continue;
        };
        let name = raw_name.trim();
        if name.is_empty() || !keep_iface(name) {
            continue;
        }
        // rx 的 bytes 是第 1 列，tx 的 bytes 是第 9 列（即后半段的第 1 列）。
        let fields: Vec<&str> = rest.split_whitespace().collect();
        if fields.len() < 16 {
            continue;
        }
        let (Ok(rx), Ok(tx)) = (fields[0].parse::<u64>(), fields[8].parse::<u64>()) else {
            continue;
        };
        if !ifaces.iter().any(|n| n == name) {
            ifaces.push(name.to_string());
        }
        let entry = map.entry(name.to_string()).or_insert((0, 0));
        entry.0 = entry.0.saturating_add(rx);
        entry.1 = entry.1.saturating_add(tx);
    }

    (map, ifaces)
}

struct Baseline {
    /// 每个接口在上次基线时刻的计数器。新接口第一次出现时以当前值为基线。
    per_iface: HashMap<String, (u64, u64)>,
    since: i64,
}

#[derive(Debug)]
pub(crate) struct NetView {
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub since: i64,
    pub ifaces: Vec<String>,
}

/// 进程内的网络基线。**不持久化**，重启归零。
pub(crate) struct NetTracker {
    inner: Mutex<Option<Baseline>>,
    path: PathBuf,
}

impl NetTracker {
    fn new() -> Self {
        Self::with_path("/proc/net/dev")
    }

    fn with_path(path: impl Into<PathBuf>) -> Self {
        Self {
            inner: Mutex::new(None),
            path: path.into(),
        }
    }

    fn sample(&self) -> Result<NetView, String> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| {
            format!(
                "读取 {} 失败：{e}（网络累计自面板启动计，不可用时返回 null）",
                self.path.display()
            )
        })?;
        let (now_map, ifaces) = parse_net_dev(&text);
        let now_ts = unix_now();

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let baseline = guard.get_or_insert_with(|| Baseline {
            per_iface: now_map.clone(),
            since: now_ts,
        });

        let mut rx_bytes = 0u64;
        let mut tx_bytes = 0u64;
        for (name, (cur_rx, cur_tx)) in &now_map {
            let entry = baseline
                .per_iface
                .entry(name.clone())
                .or_insert((*cur_rx, *cur_tx));
            // 接口计数器回绕/重置：以当前值为新基线，这一轮该接口记 0。
            if cur_rx < &entry.0 || cur_tx < &entry.1 {
                *entry = (*cur_rx, *cur_tx);
                continue;
            }
            rx_bytes = rx_bytes.saturating_add(cur_rx - entry.0);
            tx_bytes = tx_bytes.saturating_add(cur_tx - entry.1);
        }

        Ok(NetView {
            rx_bytes,
            tx_bytes,
            since: baseline.since,
            ifaces,
        })
    }
}

fn global_net() -> &'static NetTracker {
    static TRACKER: OnceLock<NetTracker> = OnceLock::new();
    TRACKER.get_or_init(NetTracker::new)
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- 计数 ----------

/// 站点扫一次；容器按 daemon 是否可用降级；数据库数只读 `/env` 的已有快照。
///
/// 不在总览里触发环境全量扫描：启动时 `routes_env::bootstrap` 已经扫过，
/// 没扫完就返回 `db_engines: null` + note，等用户去环境页或稍后刷新。
async fn counts_json(state: &AppState, notes: &mut Map<String, Value>) -> Value {
    let idx = zaobot_sites::scan(state.cfg.data_dir.join("nginx")).await;
    let sites = idx.sites.len();
    let sites_enabled = idx.sites.iter().filter(|s| s.enabled).count();

    let probe = state.docker.probe(state.runner.clone()).await;
    let (containers, containers_running, containers_note): (
        Option<usize>,
        Option<usize>,
        Option<String>,
    ) = if !probe.daemon {
        let note = probe
            .reason
            .unwrap_or_else(|| "Docker daemon 无法连接".into());
        notes.insert("containers".into(), json!(note.clone()));
        (None, None, Some(note))
    } else {
        match state.docker.get(state.runner.clone()).await {
            Some(client) => match client.list_containers(true).await {
                Ok(items) => {
                    let running = items.iter().filter(|c| c.state == "running").count();
                    (Some(items.len()), Some(running), None)
                }
                Err(e) => {
                    let note = format!("docker 查询失败：{e}");
                    notes.insert("containers".into(), json!(note));
                    (None, None, Some(note))
                }
            },
            None => {
                let note = "Docker 不可用".to_string();
                notes.insert("containers".into(), json!(note));
                (None, None, Some(note))
            }
        }
    };

    let (db_engines, db_engines_note) = match state.inventory.read().await.clone() {
        None => (None, "环境探测尚未完成，暂时无法统计数据库服务".to_string()),
        Some(inv) => {
            let n = inv
                .components
                .iter()
                .filter(|c| c.present && DB_KINDS.contains(&c.kind))
                .count();
            (Some(n), DB_NOTE.to_string())
        }
    };

    json!({
        "sites": sites,
        "sites_enabled": sites_enabled,
        "containers": containers,
        "containers_running": containers_running,
        "containers_note": containers_note,
        "db_engines": db_engines,
        "db_engines_note": db_engines_note,
    })
}

// ---------- GET /api/overview ----------

/// 总览的组件状态行：**只读**环境探测已有的 `state.inventory`，不触发新探测。
///
/// 只收 `present == true` 的组件，字段限定为 kind/label/present/running/version，
/// 不带配置路径、binary、items、notes 等大字段（总览不是环境页）。
/// inventory 还没扫完就返回 null + note，前端据此显示「待探测」而不是伪造 0。
async fn services_json(state: &AppState, notes: &mut Map<String, Value>) -> Value {
    let Some(inv) = state.inventory.read().await.clone() else {
        notes.insert("services".into(), json!(SERVICES_PENDING_NOTE));
        return Value::Null;
    };

    Value::Array(
        inv.components
            .iter()
            .filter(|c| c.present)
            .map(|c| {
                json!({
                    "kind": c.kind,
                    "label": c.label,
                    "present": c.present,
                    "running": c.running,
                    "version": c.version,
                })
            })
            .collect(),
    )
}

/// systemd 失败单元（C29-03）。
///
/// 复用只读工具 `zaobot_tools::tools::service::list`（内部固定
/// `systemctl list-units --type=service --all --no-pager --plain --no-legend
/// --state=failed`，12 秒超时），不在这里拼命令、不经 shell。
///
/// 只保留 `load == "loaded"` 且 `active == "failed"` 的单元，忽略
/// `not-found` 残留（Cockpit #14825）并按 unit 去重。结果
/// `{count, units:[{unit,description}]}` 缓存 60 秒；非 systemd 主机或命令
/// 失败返回 `None`，只记 debug 日志——总览照常，不 500。
/// `None` when systemd is unavailable or the command failed. Bot routine
/// inspection reuses this read-only helper so both pages share the 60-second
/// cache and the same unit filtering.
pub(crate) async fn failed_units_json(state: &AppState) -> Option<Value> {
    let now = unix_now();
    {
        let cache = state.failed_units_cache.lock().await;
        if let Some((cached_at, value)) = cache.as_ref()
            && now.saturating_sub(*cached_at) < FAILED_UNITS_TTL_SECS
        {
            return Some(value.clone());
        }
    }

    let args = ServiceListArgs {
        state: ServiceState::Failed,
        limit: Limit::new(FAILED_UNITS_LIMIT).expect("Limit::MAX 一定合法"),
    };
    let data = match zaobot_tools::tools::service::list(state.tools.ctx(), args).await {
        Ok(data) => data,
        Err(err) => {
            tracing::debug!(error = %err, "systemd 失败单元不可用，总览跳过该条目");
            return None;
        }
    };

    // 工具对「list-units 非零退出但 stdout 为空」返回 Ok + note（不是非 systemd
    // 的场景，那里是 Unavailable）。这和「没有失败单元」不同，不能报 0。
    if let Some(note) = data
        .get("note")
        .and_then(Value::as_str)
        .filter(|note| !note.trim().is_empty())
    {
        tracing::debug!(note, "systemctl list-units 失败，总览跳过失败单元条目");
        return None;
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut units: Vec<Value> = Vec::new();
    for item in data
        .get("items")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if item.get("load").and_then(Value::as_str) != Some("loaded")
            || item.get("active").and_then(Value::as_str) != Some("failed")
        {
            continue;
        }
        let Some(unit) = item.get("unit").and_then(Value::as_str) else {
            continue;
        };
        if !seen.insert(unit.to_string()) {
            continue;
        }
        units.push(json!({
            "unit": unit,
            "description": item.get("description").and_then(Value::as_str).unwrap_or(""),
        }));
    }

    let value = json!({ "count": units.len(), "units": units });
    *state.failed_units_cache.lock().await = Some((now, value.clone()));
    Some(value)
}

/// 「需要处理」里失败单元的名称样例：最多 3 个，其余省略。
fn failed_units_detail(names: &[String]) -> String {
    let head: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    let mut listed = head.join("、");
    if names.len() > head.len() {
        listed.push_str(" 等");
    }
    format!("包括 {listed}（只统计 .service，不含 timer）")
}

/// 总览「需要处理」：只汇总已有事实，不额外扫描、不虚构严重程度。
///
/// 数据来源：环境探测（已安装但未运行的服务）、systemd 失败单元、证书库、
/// 面板备份目录、provider 表、当前磁盘读数。任何一块读不到就跳过该块，
/// 不让整个总览失败。
async fn attention_json(state: &AppState, snap: &SystemInfo) -> Value {
    const DAY: i64 = 86_400;
    const CERT_WARN_DAYS: i64 = 30;
    const BACKUP_STALE_DAYS: i64 = 7;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut items: Vec<Value> = Vec::new();

    // 1. 已安装但当前没有运行的服务。停用可能是故意的，所以用 warn 而不是 danger。
    if let Some(inv) = state.inventory.read().await.clone() {
        for c in inv.components.iter().filter(|c| c.present) {
            if c.running == Some(false) {
                items.push(json!({
                    "id": format!("service:{}", c.kind),
                    "severity": "warn",
                    "title": format!("{} 未运行", c.label),
                    "detail": "服务已安装，但当前没有在运行；相关站点或功能可能不可用。",
                    "href": "/services",
                }));
            }
        }
    }

    // 2. systemd 里 load=loaded 且 active=failed 的 .service。命令走只读工具，
    // 结果缓存 60 秒；非 systemd 主机 / 命令失败时这里拿不到结果，直接跳过。
    if let Some(failed) = failed_units_json(state).await {
        let count = failed.get("count").and_then(Value::as_u64).unwrap_or(0);
        if count > 0 {
            let names: Vec<String> = failed
                .get("units")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|u| u.get("unit").and_then(Value::as_str).map(str::to_string))
                .collect();
            items.push(json!({
                "id": "systemd:failed",
                "severity": "warn",
                "title": format!("{count} 个 systemd 服务失败"),
                "detail": failed_units_detail(&names),
                "href": "/services?state=failed",
            }));
        }
    }

    // 3. 证书过期 / 30 天内到期。not_after=0 视为未知，不冒充已过期。
    if let Ok(certs) = state.db.list_certificates() {
        let expired: Vec<String> = certs
            .iter()
            .filter(|c| c.not_after > 0 && c.not_after <= now)
            .map(|c| cert_label(&c.name, &c.domain))
            .collect();
        let soon: Vec<String> = certs
            .iter()
            .filter(|c| c.not_after > now && c.not_after - now <= CERT_WARN_DAYS * DAY)
            .map(|c| cert_label(&c.name, &c.domain))
            .collect();
        if !expired.is_empty() {
            items.push(json!({
                "id": "cert:expired",
                "severity": "danger",
                "title": format!("{} 张证书已过期", expired.len()),
                "detail": sample_names(&expired, "证书"),
                "href": "/sites?view=certs",
            }));
        }
        if !soon.is_empty() {
            items.push(json!({
                "id": "cert:expiring",
                "severity": "warn",
                "title": format!("{} 张证书 30 天内到期", soon.len()),
                "detail": sample_names(&soon, "证书"),
                "href": "/sites?view=certs",
            }));
        }
    }

    // 3. 没有模型：Bot 的核心能力不可用。
    if let Ok(providers) = state.db.list_providers()
        && providers.is_empty()
    {
        items.push(json!({
            "id": "provider:none",
            "severity": "warn",
            "title": "还没有配置模型",
            "detail": "Bot 不能对话，也不能使用工具；在 Bot → 设置 → 模型账号添加一个端点。",
            "href": "/bot?tab=settings",
        }));
    }

    // 3.5 安全检测的高/中风险。扫描有 60 秒缓存，和「安全 → 安全检测」共用。
    // 低危/提示不进入总览，避免把信息噪声当成待办。
    let security = crate::routes_security::scan_cached(state).await;
    let high: Vec<String> = security
        .findings
        .iter()
        .filter(|f| matches!(f.severity, zaobot_discover::security::Severity::High))
        .map(|f| f.title.clone())
        .collect();
    let medium: Vec<String> = security
        .findings
        .iter()
        .filter(|f| matches!(f.severity, zaobot_discover::security::Severity::Medium))
        .map(|f| f.title.clone())
        .collect();
    if !high.is_empty() || !medium.is_empty() {
        let titles: Vec<String> = high.iter().chain(medium.iter()).cloned().collect();
        items.push(json!({
            "id": "security:findings",
            "severity": if high.is_empty() { "warn" } else { "danger" },
            "title": format!("安全检测发现 {} 项风险", high.len() + medium.len()),
            "detail": format!("高危 {} / 中危 {}；{}", high.len(), medium.len(), sample_names(&titles, "包括")),
            "href": "/security/audit",
        }));
    }

    // 3.6 VPN / 隧道 / 远程管理软件监听在全网卡，是「管理界面被直接暴露」
    // 的典型形态（EasyTier、Tailscale、frp、Xray 等）。只根据 ss 的进程名
    // 与监听地址判断，不连接这些端口、不利用任何漏洞。
    let risky: Vec<String> = security
        .ports
        .iter()
        .filter(|p| {
            let reachable = p.exposed || !is_loopback_binding(&p.addr);
            reachable
                && (is_remote_access_process(p.process.as_deref()) || matches!(p.port, 2375 | 2376))
        })
        .map(|p| {
            let process = p.process.as_deref().unwrap_or("未知进程");
            format!("{process} @ {}", p.local)
        })
        .collect();
    if !risky.is_empty() {
        items.push(json!({
            "id": "security:remote-access-exposed",
            "severity": "danger",
            "title": format!("{} 个远程访问/隧道端口对所有网卡开放", risky.len()),
            "detail": format!(
                "{}。管理界面或网络密钥接口不应直接暴露；建议改回 127.0.0.1，或用防火墙限制来源。",
                sample_names(&risky, "监听")
            ),
            "href": "/network",
        }));
    }

    // 4. 面板完整备份：没有归档或最近一份超过 7 天。
    if let Some((count, latest)) = crate::routes_backup::backup_summary(&state.cfg.data_dir) {
        if count == 0 {
            items.push(json!({
                "id": "backup:none",
                "severity": "warn",
                "title": "还没有面板完整备份",
                "detail": "建议创建一份加密归档并下载到另一台机器，避免磁盘故障后无法恢复。",
                "href": "/settings?tab=backup",
            }));
        } else if let Some(latest) = latest {
            let age = (now - latest).max(0) / DAY;
            if age > BACKUP_STALE_DAYS {
                items.push(json!({
                    "id": "backup:stale",
                    "severity": "warn",
                    "title": format!("面板备份已 {age} 天未更新"),
                    "detail": "建议在本轮变更后重新创建并异地保存。",
                    "href": "/settings?tab=backup",
                }));
            }
        }
    }

    // 5. 磁盘使用率 ≥90%。只报最严重的挂载点，避免把总览刷满。
    if let Some((disk, used_pct)) = snap
        .disks
        .iter()
        .filter(|d| d.total >= 512 * 1024 * 1024)
        .map(|d| {
            let used = d.total.saturating_sub(d.available);
            (d, used as f64 * 100.0 / d.total as f64)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        if used_pct >= 90.0 {
            let used_gb =
                disk.total.saturating_sub(disk.available) as f64 / 1024.0 / 1024.0 / 1024.0;
            let total_gb = disk.total as f64 / 1024.0 / 1024.0 / 1024.0;
            items.push(json!({
                "id": "disk:high",
                "severity": if used_pct >= 95.0 { "danger" } else { "warn" },
                "title": format!("磁盘 {} 已用 {:.0}%", disk.mount, used_pct),
                "detail": format!("{used_gb:.1} / {total_gb:.1} GB；清理日志或扩容后再继续写入。"),
                "href": "/disks",
            }));
        }
    }

    items.sort_by_key(|item| match item.get("severity").and_then(Value::as_str) {
        Some("danger") => 0,
        Some("warn") => 1,
        _ => 2,
    });
    Value::Array(items)
}

fn cert_label(name: &str, domain: &str) -> String {
    let name = name.trim();
    let domain = domain.trim();
    match (name.is_empty(), domain.is_empty()) {
        (false, false) if name != domain => format!("{name}（{domain}）"),
        (false, _) => name.to_string(),
        (_, false) => domain.to_string(),
        _ => "未命名证书".into(),
    }
}

fn sample_names(names: &[String], what: &str) -> String {
    let head: Vec<&str> = names.iter().take(3).map(String::as_str).collect();
    if names.len() > head.len() {
        format!("{what}：{} 等（共 {}）", head.join("、"), names.len())
    } else {
        format!("{what}：{}", head.join("、"))
    }
}

fn is_loopback_binding(addr: &str) -> bool {
    let addr = addr.trim().trim_start_matches('[').trim_end_matches(']');
    addr == "::1" || addr.starts_with("127.")
}

/// 这些软件的 Web/管理端一旦监听在非回环地址，常见风险是网络密钥、
/// 节点列表或隧道配置被未授权读取。只按进程名识别，不连接、不探测。
fn is_remote_access_process(name: Option<&str>) -> bool {
    let Some(name) = name else { return false };
    let name = name.to_ascii_lowercase();
    [
        "easytier",
        "tailscale",
        "tailscaled",
        "zerotier",
        "frps",
        "frpc",
        "openvpn",
        "wireguard",
        "wg-",
        "v2ray",
        "xray",
        "clash",
        "sing-box",
        "trojan",
        "shadowsocks",
        "ss-server",
        "gost",
        "ngrok",
        "cloudflared",
    ]
    .iter()
    .any(|needle| name.contains(needle))
}

pub async fn show(State(state): State<AppState>, AuthUser(_): AuthUser) -> Json<Value> {
    let snap = state.host.snapshot();
    let ips = local_ips();
    let mut notes = Map::new();

    let (host, load, cpu, memory, disk) = match machine_json(&snap, &ips) {
        Some(m) => (m.host, m.load, m.cpu, m.memory, m.disk),
        None => {
            const DEGRADED: &str = "主机指标不可用（sysinfo 初始化失败）";
            for key in ["host", "load", "cpu", "memory", "disk"] {
                notes.insert(key.into(), json!(DEGRADED));
            }
            (
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
                Value::Null,
            )
        }
    };

    let network = match global_net().sample() {
        Ok(net) => json!({
            "rx_bytes": net.rx_bytes,
            "tx_bytes": net.tx_bytes,
            "since": net.since,
            "ifaces": net.ifaces,
            "note": NET_NOTE,
        }),
        Err(e) => {
            notes.insert("network".into(), json!(e));
            Value::Null
        }
    };

    let counts = counts_json(&state, &mut notes).await;
    let services = services_json(&state, &mut notes).await;
    let attention = attention_json(&state, &snap).await;

    let (shortcuts, shortcut_note) =
        current_shortcuts(&state.settings.get_text(OVERVIEW_SHORTCUTS_KEY));
    if let Some(note) = shortcut_note {
        notes.insert("shortcuts".into(), json!(note));
    }

    Json(json!({
        "host": host,
        "load": load,
        "cpu": cpu,
        "memory": memory,
        "disk": disk,
        "network": network,
        "counts": counts,
        "services": services,
        "attention": attention,
        "shortcuts": shortcuts,
        // 与 PUT 校验同源的白名单，前端直接拿它渲染下拉，不再手抄一份。
        "shortcuts_allowed": shortcut_options(),
        "notes": Value::Object(notes),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value as JsonValue;
    use std::sync::Arc;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner};

    const VERSION: &str = "Docker version 27.1.1, build abc\n";

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str, runner: Arc<dyn CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn container_line(name: &str, state: &str) -> String {
        json!({
            "Names": name,
            "Image": "img",
            "State": state,
            "Status": if state == "running" { "Up 3 hours" } else { "Exited (1)" },
            "Ports": "",
            "CreatedAt": "2024-05-01 10:00:00 +0000 UTC",
            "Labels": "",
        })
        .to_string()
    }

    fn snapshot() -> SystemInfo {
        SystemInfo {
            hostname: "frf".into(),
            timezone: "Asia/Shanghai".into(),
            os: "Debian GNU/Linux 13".into(),
            kernel: "Linux 6.12.0".into(),
            arch: "x86_64".into(),
            uptime_secs: 1234,
            cpu_count: 20,
            cpu_usage: 3.44,
            mem_total: 2048 * 1024 * 1024,
            mem_used: 123 * 1024 * 1024,
            swap_total: 0,
            swap_used: 0,
            disks: vec![zaobot_core::model::DiskInfo {
                name: "sda1".into(),
                mount: "/".into(),
                fs: "ext4".into(),
                total: 40 * 1024 * 1024 * 1024,
                available: 35 * 1024 * 1024 * 1024 + 300 * 1024 * 1024,
            }],
            load_avg: [0.12, 0.10, 0.08],
            zaobot_version: "0.1.0".into(),
            zaobot_uptime_secs: 567,
            sampled_at: 1_700_000_000,
        }
    }

    fn degraded_snapshot() -> SystemInfo {
        SystemInfo {
            hostname: "unknown".into(),
            timezone: "unknown".into(),
            os: "linux".into(),
            kernel: "-".into(),
            arch: "x86_64".into(),
            uptime_secs: 0,
            cpu_count: 0,
            cpu_usage: 0.0,
            mem_total: 0,
            mem_used: 0,
            swap_total: 0,
            swap_used: 0,
            disks: Vec::new(),
            load_avg: [0.0, 0.0, 0.0],
            zaobot_version: "0.1.0".into(),
            zaobot_uptime_secs: 10,
            sampled_at: 0,
        }
    }

    #[tokio::test]
    async fn attention_aggregates_services_certs_backups_models_and_disk() {
        use zaobot_core::db::CertificateRow;
        use zaobot_discover::{Component, Inventory};

        let st = state("overview-attention", Arc::new(MockRunner::new()));
        let now = zaobot_discover::now();
        st.db
            .insert_certificate(&CertificateRow {
                id: "c1".into(),
                name: "old".into(),
                domain: "old.test".into(),
                source: "path".into(),
                cert_path: "/tmp/c.pem".into(),
                key_path: "/tmp/c.key".into(),
                not_after: now - 10,
                fingerprint: "f".into(),
                created_at: 1,
            })
            .unwrap();
        let mut php = Component::absent("php", "PHP");
        php.present = true;
        php.running = Some(false);
        *st.inventory.write().await = Some(Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![php],
        });
        let mut snap = snapshot();
        snap.disks[0].available = 1024 * 1024 * 1024;

        let items = attention_json(&st, &snap).await;
        let ids: Vec<&str> = items
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        for wanted in [
            "service:php",
            "cert:expired",
            "provider:none",
            "backup:none",
            "disk:high",
        ] {
            assert!(ids.contains(&wanted), "缺少 {wanted}: {ids:?}");
        }
        let first = &items.as_array().unwrap()[0];
        assert_eq!(first["severity"], "danger", "高危项应排在前面");
        // 模型管理已迁到 Bot → 设置（/bot?tab=settings）；设置页没有 models 分段，
        // 旧链接 /settings?tab=models 会落到「账户」。
        let provider = items
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == "provider:none")
            .unwrap();
        assert_eq!(provider["href"], "/bot?tab=settings");
    }

    // ---------- 总览聚合 systemd 失败单元（C29-03） ----------

    /// 两条合法失败 + 一条 not-found 残留（Cockpit #14825）。
    const FAILED_UNITS_OUT: &str = "\
broken.service      loaded    failed failed  Something broke
also-broken.service loaded    failed failed  Another failure
ghost.service       not-found failed failed Unit vanished
";

    fn systemd_failed_item(items: &Value) -> Option<&Value> {
        items
            .as_array()?
            .iter()
            .find(|item| item["id"] == "systemd:failed")
    }

    #[tokio::test]
    async fn attention_reports_loaded_failed_services_and_ignores_not_found() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", FAILED_UNITS_OUT));
        let st = state("overview-systemd-failed", runner.clone());

        let items = attention_json(&st, &snapshot()).await;
        let item = systemd_failed_item(&items).expect("应有 systemd:failed 条目");
        assert_eq!(item["severity"], "warn");
        assert_eq!(item["title"], "2 个 systemd 服务失败");
        assert_eq!(item["href"], "/services?state=failed");

        let detail = item["detail"].as_str().unwrap();
        assert!(detail.contains("broken.service"), "{detail}");
        assert!(detail.contains("also-broken.service"), "{detail}");
        assert!(
            !detail.contains("ghost.service"),
            "not-found 不能出现：{detail}"
        );
        assert!(
            detail.contains("（只统计 .service，不含 timer）"),
            "{detail}"
        );

        // 走的是工具层的固定 argv，包含 --state=failed。
        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("systemctl list-units") && c.contains("--state=failed")),
            "{calls:?}"
        );
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn attention_dedupes_failed_units_by_name() {
        let runner = Arc::new(MockRunner::new().stub_ok(
            "systemctl",
            "dupe.service loaded failed failed First line\n\
             dupe.service loaded failed failed Duplicate line\n",
        ));
        let st = state("overview-systemd-dedupe", runner);

        let items = attention_json(&st, &snapshot()).await;
        let item = systemd_failed_item(&items).expect("应有 systemd:failed 条目");
        assert_eq!(item["title"], "1 个 systemd 服务失败");
        let detail = item["detail"].as_str().unwrap();
        assert_eq!(
            detail.matches("dupe.service").count(),
            1,
            "同一 unit 重复行只计一次：{detail}"
        );
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn attention_omits_systemd_item_when_no_failed_units() {
        let runner = Arc::new(MockRunner::new().stub_ok("systemctl", ""));
        let st = state("overview-systemd-empty", runner);

        let items = attention_json(&st, &snapshot()).await;
        assert!(systemd_failed_item(&items).is_none(), "{items}");
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn attention_skips_systemd_item_on_non_systemd_hosts() {
        // systemctl 非 0 且 stderr 表示没有 systemd：不添加、不 panic。
        let runner = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(
                1,
                "System has not been booted with systemd as init system (PID 1).",
            ),
        ));
        let st = state("overview-systemd-unavailable", runner);

        let items = attention_json(&st, &snapshot()).await;
        assert!(systemd_failed_item(&items).is_none(), "{items}");
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn attention_skips_systemd_item_on_other_systemctl_failure() {
        // 工具把「非零退出 + 空 stdout + 非 no-systemd」转成 Ok + note；
        // 这也是未知执行失败，不能伪装成「0 个失败单元」。
        let runner = Arc::new(MockRunner::new().stub(
            "systemctl",
            CmdOutput::fail(1, "Failed to list units: Access denied"),
        ));
        let st = state("overview-systemd-failure", runner);

        let items = attention_json(&st, &snapshot()).await;
        assert!(systemd_failed_item(&items).is_none(), "{items}");
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn failed_units_are_cached_for_sixty_seconds() {
        let runner = Arc::new(MockRunner::new().stub_ok(
            "systemctl",
            "broken.service loaded failed failed Something broke\n",
        ));
        let st = state("overview-systemd-cache", runner.clone());

        let first = attention_json(&st, &snapshot()).await;
        let second = attention_json(&st, &snapshot()).await;
        assert!(systemd_failed_item(&first).is_some());
        assert!(systemd_failed_item(&second).is_some());

        let systemctl_calls: Vec<String> = runner
            .calls()
            .into_iter()
            .filter(|call| call.starts_with("systemctl"))
            .collect();
        assert_eq!(
            systemctl_calls.len(),
            1,
            "60 秒内第二次应命中缓存：{systemctl_calls:?}"
        );
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn overview_route_includes_attention_array() {
        let st = state("overview-attention-route", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st), auth()).await;
        assert!(v["attention"].is_array(), "{v}");
    }

    #[test]
    fn remote_access_process_detection_is_conservative() {
        for name in [
            "easytier-web",
            "easytier-core",
            "tailscaled",
            "frpc",
            "xray",
            "cloudflared",
        ] {
            assert!(is_remote_access_process(Some(name)), "{name}");
        }
        for name in ["nginx", "sshd", "mysqld", "php-fpm", ""] {
            assert!(!is_remote_access_process(Some(name)), "{name}");
        }
        assert!(!is_remote_access_process(None));
        assert!(is_loopback_binding("127.0.0.1"));
        assert!(is_loopback_binding("[::1]"));
        assert!(!is_loopback_binding("0.0.0.0"));
        assert!(!is_loopback_binding("192.168.5.105"));
    }

    async fn with_components(state: &AppState, kinds: &[(&'static str, bool)]) {
        use zaobot_discover::{Component, Inventory};
        let components = kinds
            .iter()
            .map(|(kind, present)| {
                let mut c = Component::absent(kind, kind);
                c.present = *present;
                c
            })
            .collect();
        *state.inventory.write().await = Some(Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components,
        });
    }

    /// 一份「字段齐全」的组件：总览只应导出五个字段，其余都必须被丢掉。
    fn rich_component(
        kind: &'static str,
        label: &'static str,
        running: Option<bool>,
        version: Option<&str>,
    ) -> zaobot_discover::Component {
        use zaobot_discover::Item;
        let mut c = zaobot_discover::Component::absent(kind, label);
        c.present = true;
        c.running = running;
        c.version = version.map(str::to_string);
        c.binary = Some(format!("/usr/sbin/{kind}"));
        c.config_root = Some(format!("/etc/{kind}"));
        c.main_config = Some(format!("/etc/{kind}/main.conf"));
        c.site_dir = Some(format!("/etc/{kind}/sites"));
        c.summary = format!("{label} 的现状");
        c.items.push(Item::new("条目", "细节", "running"));
        c.notes.push("内部备注".into());
        c.config_paths.push(format!("/etc/{kind}"));
        c.can.push("可查看".into());
        c.cannot.push("不可写".into());
        c
    }

    async fn with_inventory(state: &AppState, components: Vec<zaobot_discover::Component>) {
        *state.inventory.write().await = Some(zaobot_discover::Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components,
        });
    }

    // ---------- /proc/net/dev 解析 ----------

    const NET_SAMPLE: &str = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000 1 0 0 0 0 0 0 2000 1 0 0 0 0 0 0
  eth0: 5000 1 0 0 0 0 0 0 7000 1 0 0 0 0 0 0
  eth1: 100 2 0 0 0 0 0 0 200 2 0 0 0 0 0 0
docker0: 111 1 0 0 0 0 0 0 222 1 0 0 0 0 0 0
 veth1a2b: 333 1 0 0 0 0 0 0 444 1 0 0 0 0 0 0
   br-abc: 555 1 0 0 0 0 0 0 666 1 0 0 0 0 0 0
";

    #[test]
    fn parse_net_dev_sums_physical_interfaces_only() {
        let (map, ifaces) = parse_net_dev(NET_SAMPLE);
        assert_eq!(ifaces, vec!["eth0", "eth1"]);
        assert_eq!(map.get("eth0"), Some(&(5000, 7000)));
        assert_eq!(map.get("eth1"), Some(&(100, 200)));
        assert!(!map.contains_key("lo"));
        assert!(!map.contains_key("docker0"));
        assert!(!map.contains_key("veth1a2b"));
        assert!(!map.contains_key("br-abc"));
    }

    #[test]
    fn parse_net_dev_exclusion_rules_are_literal() {
        // `br0` 不是 `br-*`，按任务口径应当保留；`docker_gwbridge` 命中 docker*。
        let text = "  br0: 10 0 0 0 0 0 0 0 20 0 0 0 0 0 0 0\n\
                    docker_gwbridge: 30 0 0 0 0 0 0 0 40 0 0 0 0 0 0 0\n";
        let (map, ifaces) = parse_net_dev(text);
        assert!(map.contains_key("br0"));
        assert!(!map.contains_key("docker_gwbridge"));
        assert_eq!(ifaces, vec!["br0"]);
    }

    #[test]
    fn parse_net_dev_skips_headers_and_malformed_lines() {
        let text = "Inter-|   Receive\n\
                    face |bytes\n\
                    eth0: 1 2 3\n\
                    broken\n\
                    eth1: abc 0 0 0 0 0 0 0 def 0 0 0 0 0 0 0\n\
                    eth2: 9 0 0 0 0 0 0 0 10 0 0 0 0 0 0 0\n";
        let (map, ifaces) = parse_net_dev(text);
        assert_eq!(ifaces, vec!["eth2"]);
        assert_eq!(map.len(), 1);
    }

    /// 把一段 /proc/net/dev 文本写进临时文件，返回 tracker 与路径。
    fn tracker_with(name: &str, text: &str) -> (NetTracker, PathBuf) {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let path = cfg.data_dir.join("net_dev");
        std::fs::write(&path, text).unwrap();
        (NetTracker::with_path(path.clone()), path)
    }

    #[test]
    fn net_tracker_first_sample_is_zero_and_records_since() {
        let (tracker, _) = tracker_with("net-first", NET_SAMPLE);
        let first = tracker.sample().unwrap();
        assert_eq!(first.rx_bytes, 0);
        assert_eq!(first.tx_bytes, 0);
        assert!(first.since > 0);
        assert_eq!(first.ifaces, vec!["eth0", "eth1"]);
    }

    #[test]
    fn net_tracker_returns_cumulative_delta_and_ignores_lo() {
        let (tracker, path) = tracker_with("net-delta", NET_SAMPLE);
        assert_eq!(tracker.sample().unwrap().rx_bytes, 0);

        let updated = NET_SAMPLE
            .replace("  eth0: 5000", "  eth0: 6500")
            .replace(
                "  eth0: 6500 1 0 0 0 0 0 0 7000",
                "  eth0: 6500 1 0 0 0 0 0 0 7500",
            )
            .replace("    lo: 1000", "    lo: 999999");
        std::fs::write(&path, updated).unwrap();

        let second = tracker.sample().unwrap();
        assert_eq!(second.rx_bytes, 1500);
        assert_eq!(second.tx_bytes, 500, "lo 的增长不能计入");

        // 再读一次（计数器没变）：仍是「自基线以来」的累计，不是 0。
        let third = tracker.sample().unwrap();
        assert_eq!(third.rx_bytes, 1500);
        assert_eq!(third.tx_bytes, 500);
        assert_eq!(third.since, second.since);
    }

    #[test]
    fn net_tracker_new_interface_starts_at_zero_and_reset_rebases() {
        let (tracker, path) = tracker_with("net-rebase", NET_SAMPLE);
        tracker.sample().unwrap();

        // 新接口从它第一次出现开始算；eth0 回退到 0 视为计数器重置。
        let v2 = "  eth0: 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0\n\
                  eth2: 700 0 0 0 0 0 0 0 800 0 0 0 0 0 0 0\n";
        std::fs::write(&path, v2).unwrap();
        let second = tracker.sample().unwrap();
        assert_eq!(second.rx_bytes, 0, "新接口与重置接口这一轮都不计");
        assert_eq!(second.tx_bytes, 0);

        // 重置之后继续增长：只算重置后的增量。
        let v3 = "  eth0: 250 0 0 0 0 0 0 0 350 0 0 0 0 0 0 0\n\
                  eth2: 900 0 0 0 0 0 0 0 1000 0 0 0 0 0 0 0\n";
        std::fs::write(&path, v3).unwrap();
        let third = tracker.sample().unwrap();
        assert_eq!(third.rx_bytes, 250 + 200);
        assert_eq!(third.tx_bytes, 350 + 200);
    }

    #[test]
    fn net_tracker_missing_file_is_an_error() {
        let tracker = NetTracker::with_path("/proc/definitely-not-here/net/dev");
        let err = tracker.sample().unwrap_err();
        assert!(err.contains("读取"), "{err}");
    }

    // ---------- 快捷入口 ----------

    #[test]
    fn default_shortcuts_are_four_and_all_valid() {
        let items = default_shortcuts();
        assert_eq!(items.len(), 4);
        assert_eq!(
            items.iter().map(|s| s.path.as_str()).collect::<Vec<_>>(),
            vec!["/bot", "/containers", "/sites", "/metrics"]
        );
        assert!(validate_shortcuts(items).is_ok());
    }

    #[test]
    fn shortcut_options_are_the_put_whitelist() {
        let items = shortcut_options();
        assert_eq!(items.len(), 10, "固定页面 10 个");
        // 每一条都能通过 PUT 的校验（同一份清单）；默认 4 项也都在清单里。
        for item in &items {
            assert!(allowed_path(&item.path), "{} 应被接受", item.path);
            assert!(
                validate_shortcuts(vec![item.clone()]).is_ok(),
                "{} 的 label 也应合法",
                item.path
            );
        }
        for item in default_shortcuts() {
            assert!(items.contains(&item), "默认项不在清单里：{item:?}");
        }
        // 不在清单里的路径被拒；自动化组已删除，旧路径也不再接受。
        for path in ["/not-a-page", "/automation/runs", "/automation/drafts_v2"] {
            assert!(!allowed_path(path), "{path} 不应被接受");
        }
        assert!(
            validate_shortcuts(vec![Shortcut {
                path: "/not-a-page".into(),
                label: "坏".into(),
            }])
            .is_err()
        );
    }

    #[test]
    fn shortcut_options_are_subset_of_route_manifest() {
        // SHORTCUT_OPTIONS 是第二份路径清单；它必须全部落在 clean URL 白名单里，
        // 否则总览的快捷入口会跳到服务端 404。白名单本身来自 route-paths.json。
        let manifest: std::collections::HashSet<&str> = crate::assets::app_route_paths()
            .iter()
            .map(String::as_str)
            .collect();
        for (path, label) in SHORTCUT_OPTIONS {
            assert!(
                manifest.contains(path),
                "快捷入口 `{path}`（{label}）不在 route-paths.json 里"
            );
        }
    }

    #[test]
    fn net_note_describes_first_read_baseline_and_exclusions() {
        // B-04：不能再说「自面板启动以来」——since 实际是首次读取时刻。
        for needle in ["首次读取 /proc/net/dev", "面板重启后归零"] {
            assert!(NET_NOTE.contains(needle), "{NET_NOTE}");
        }
        for iface in ["lo", "docker*", "veth*", "br-*"] {
            assert!(NET_NOTE.contains(iface), "排除了 {iface}：{NET_NOTE}");
        }
        assert!(!NET_NOTE.contains("自面板启动以来累计"), "{NET_NOTE}");
    }

    #[test]
    fn shortcuts_accept_only_fixed_paths() {
        let items = vec![
            Shortcut {
                path: "/".into(),
                label: "首页".into(),
            },
            Shortcut {
                path: "/bot".into(),
                label: "Bot".into(),
            },
        ];
        assert!(validate_shortcuts(items).is_ok());
        assert!(!allowed_path("/automation/runs"));
        assert!(!allowed_path("/automation/../etc"));
        assert!(!allowed_path("/nope"));
    }

    #[test]
    fn shortcut_invalid_path_names_the_item() {
        let items = vec![
            Shortcut {
                path: "/sites".into(),
                label: "网站".into(),
            },
            Shortcut {
                path: "/nope".into(),
                label: "坏的".into(),
            },
        ];
        let err = validate_shortcuts(items).unwrap_err();
        assert!(err.contains("第 2 条"), "{err}");
        assert!(err.contains("/nope"), "{err}");
    }

    #[test]
    fn shortcut_label_must_be_one_to_twelve_chars() {
        for label in ["".to_string(), "   ".to_string(), "x".repeat(13)] {
            let err = validate_shortcuts(vec![Shortcut {
                path: "/sites".into(),
                label,
            }])
            .unwrap_err();
            assert!(err.contains("第 1 条"), "{err}");
            assert!(err.contains("1..12"), "{err}");
        }
        // 12 个汉字是合法的（按字符数，不按字节）
        assert!(
            validate_shortcuts(vec![Shortcut {
                path: "/sites".into(),
                label: "一二三四五六七八九十一二".into(),
            }])
            .is_ok()
        );
    }

    #[test]
    fn shortcut_list_rejects_more_than_twelve() {
        let items: Vec<Shortcut> = (0..13)
            .map(|_| Shortcut {
                path: "/sites".into(),
                label: "站".into(),
            })
            .collect();
        let err = validate_shortcuts(items).unwrap_err();
        assert!(err.contains("最多 12 条"), "{err}");
    }

    #[test]
    fn parse_shortcuts_body_accepts_array_and_wrapper() {
        let raw = r#"[{"path":"/sites","label":"网站"}]"#.as_bytes();
        assert_eq!(parse_shortcuts_body(raw).unwrap().len(), 1);
        let wrapped = r#"{"shortcuts":[{"path":"/containers","label":"容器"}]}"#.as_bytes();
        assert_eq!(
            parse_shortcuts_body(wrapped).unwrap()[0].path,
            "/containers"
        );
    }

    #[test]
    fn parse_shortcuts_body_rejects_malformed_json_and_shapes() {
        assert!(
            parse_shortcuts_body(b"{not json")
                .unwrap_err()
                .contains("JSON")
        );
        assert!(
            parse_shortcuts_body(b"{\"items\":[]}")
                .unwrap_err()
                .contains("缺少 shortcuts")
        );
        assert!(
            parse_shortcuts_body(b"{\"shortcuts\":[],\"x\":1}")
                .unwrap_err()
                .contains("不能有其它字段")
        );
        assert!(
            parse_shortcuts_body(b"[{\"path\":\"/sites\"}]")
                .unwrap_err()
                .contains("第 1 条")
        );
        assert!(
            parse_shortcuts_body(r#"[{"path":"/sites","label":"站","x":1}]"#.as_bytes())
                .unwrap_err()
                .contains("第 1 条")
        );
    }

    // ---------- 主机块 ----------

    #[test]
    fn machine_blocks_have_expected_units_and_fields() {
        let m = machine_json(&snapshot(), &["192.168.5.105".into()]).unwrap();
        assert_eq!(m.host["hostname"], "frf");
        assert_eq!(m.host["os"], "Debian GNU/Linux 13");
        assert_eq!(m.host["ips"][0], "192.168.5.105");
        assert_eq!(m.host["uptime_secs"], 1234);
        assert_eq!(m.host["zaobot_uptime_secs"], 567);
        assert_eq!(m.host["sampled_at"], 1_700_000_000);
        assert_eq!(m.load["one"], 0.12);
        assert_eq!(m.cpu["usage_percent"], 3.4);
        assert_eq!(m.cpu["cores"], 20);
        assert_eq!(m.memory["used"], 123);
        assert_eq!(m.memory["total"], 2048);
        assert_eq!(m.memory["swap_used"], 0);
        assert_eq!(m.disk["mounts"][0]["mount"], "/");
        assert_eq!(m.disk["mounts"][0]["fs"], "ext4");
        assert_eq!(m.disk["mounts"][0]["total"], 40.0);
        assert_eq!(m.disk["mounts"][0]["used"], 4.7);
    }

    #[test]
    fn degraded_snapshot_returns_none() {
        assert!(machine_json(&degraded_snapshot(), &[]).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn local_ips_never_include_loopback() {
        for ip in local_ips() {
            assert_ne!(ip, "127.0.0.1");
            assert!(!ip.starts_with("169.254."), "不应展示链路本地地址");
        }
    }

    // ---------- GET /api/overview ----------

    #[tokio::test]
    async fn overview_requires_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = crate::build_router(state("overview-auth", Arc::new(MockRunner::new())));
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/overview")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/overview/shortcuts")
                    .header("content-type", "application/json")
                    .body(Body::from("[]"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn overview_has_full_structure_and_defaults() {
        let st = state("overview-shape", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st), auth()).await;

        assert!(v["host"]["hostname"].is_string(), "{v}");
        assert!(v["load"]["one"].is_number());
        assert!(v["cpu"]["cores"].as_u64().unwrap() > 0);
        assert!(v["memory"]["total"].as_u64().unwrap() > 0);
        assert!(v["disk"]["mounts"].is_array());
        assert!(v["counts"]["sites"].is_number());
        assert!(v["counts"]["sites_enabled"].is_number());
        assert_eq!(v["shortcuts"].as_array().unwrap().len(), 4);
        assert_eq!(v["shortcuts"][0]["path"], "/bot");
        assert!(v["notes"].is_object());

        // Linux 上 /proc/net/dev 一定存在；其它平台允许降级成 null + note。
        if v["network"].is_null() {
            assert!(v["notes"]["network"].is_string(), "{v}");
        } else {
            assert!(v["network"]["rx_bytes"].is_u64());
            assert!(v["network"]["tx_bytes"].is_u64());
            assert!(v["network"]["since"].as_i64().unwrap() > 0);
            assert!(v["network"]["ifaces"].is_array());
            assert!(
                v["network"]["note"]
                    .as_str()
                    .unwrap()
                    .contains("面板重启后归零")
            );
        }
    }

    #[tokio::test]
    async fn overview_counts_containers_and_running() {
        let ps = format!(
            "{}\n{}\n{}\n",
            container_line("web-1", "running"),
            container_line("db-1", "running"),
            container_line("worker-1", "exited"),
        );
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
                .stub_args("docker", &["ps"], CmdOutput::ok(ps)),
        );
        let st = state("overview-containers", runner);
        let Json(v) = show(State(st), auth()).await;

        assert_eq!(v["counts"]["containers"], 3);
        assert_eq!(v["counts"]["containers_running"], 2);
        assert!(v["counts"]["containers_note"].is_null());
    }

    #[tokio::test]
    async fn overview_containers_null_with_note_when_docker_missing() {
        let st = state("overview-no-docker", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st), auth()).await;

        assert!(v["counts"]["containers"].is_null(), "{v}");
        assert!(v["counts"]["containers_running"].is_null());
        let note = v["counts"]["containers_note"]
            .as_str()
            .expect("daemon 不可用必须给 note");
        assert!(!note.is_empty());
        assert!(
            v["notes"]["containers"].is_string(),
            "顶层 notes 也要有原因"
        );
    }

    #[tokio::test]
    async fn overview_counts_db_engines_from_inventory() {
        let st = state("overview-db", Arc::new(MockRunner::new()));
        with_components(&st, &[("mysql", true), ("postgres", false), ("php", true)]).await;
        let Json(v) = show(State(st.clone()), auth()).await;

        assert_eq!(v["counts"]["db_engines"], 1);
        let note = v["counts"]["db_engines_note"].as_str().unwrap();
        assert!(note.contains("已识别的数据库服务"), "{note}");
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn overview_db_engines_null_until_env_scan() {
        let st = state("overview-db-pending", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st.clone()), auth()).await;

        assert!(v["counts"]["db_engines"].is_null());
        let note = v["counts"]["db_engines_note"].as_str().unwrap();
        assert!(note.contains("尚未完成"), "{note}");
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn overview_services_lists_present_components_without_big_fields() {
        // 注入测试 inventory 即可：总览块只读它，不触发新的探测。
        let runner = Arc::new(MockRunner::new());
        let st = state("overview-services", runner.clone());
        // 预置失败单元缓存（新鲜的空结果），避免总览的 systemd 聚合在这里
        // 额外跑一次 systemctl，干扰「服务块不探测」的断言。
        *st.failed_units_cache.lock().await = Some((unix_now(), json!({"count": 0, "units": []})));
        with_inventory(
            &st,
            vec![
                rich_component("nginx", "Nginx", Some(true), Some("1.24.0")),
                rich_component("php", "PHP", Some(true), Some("8.3.6")),
                rich_component("mysql", "MySQL", Some(false), None),
                {
                    let mut absent = zaobot_discover::Component::absent("apache", "Apache");
                    absent.present = false;
                    absent
                },
            ],
        )
        .await;

        let Json(v) = show(State(st.clone()), auth()).await;
        let list = v["services"]
            .as_array()
            .unwrap_or_else(|| panic!("services 必须是数组：{v}"));
        assert_eq!(list.len(), 3, "只收 present == true：{v}");

        let kinds: Vec<&str> = list
            .iter()
            .map(|item| item["kind"].as_str().unwrap())
            .collect();
        for kind in ["nginx", "php", "mysql"] {
            assert!(kinds.contains(&kind), "缺少 {kind}：{kinds:?}");
        }
        assert!(
            !kinds.contains(&"apache"),
            "未安装的组件不能出现：{kinds:?}"
        );

        let nginx = list
            .iter()
            .find(|item| item["kind"] == "nginx")
            .expect("必须包含 nginx");
        assert_eq!(nginx["label"], "Nginx");
        assert_eq!(nginx["present"], true);
        assert_eq!(nginx["running"], true);
        assert_eq!(nginx["version"], "1.24.0");

        let mysql = list
            .iter()
            .find(|item| item["kind"] == "mysql")
            .expect("必须包含 mysql");
        assert_eq!(mysql["running"], false, "停止状态原样保留");
        assert!(mysql["version"].is_null(), "无版本时给 null，不编造");

        for item in list {
            let obj = item.as_object().unwrap();
            let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                vec!["kind", "label", "present", "running", "version"],
                "只暴露五个字段：{item}"
            );
        }
        assert!(v["notes"]["services"].is_null(), "有数据时不应写 note：{v}");

        // 没有探测/服务查询：没有 systemctl，也没有组件的可执行文件调用。
        for call in runner.calls() {
            for banned in [
                "systemctl",
                "nginx",
                "php",
                "mysql",
                "mariadb",
                "psql",
                "apache",
            ] {
                assert!(
                    !call.contains(banned),
                    "总览服务块不应探测 {banned}：{call}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn overview_services_null_with_note_until_env_scan() {
        let st = state("overview-services-pending", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st.clone()), auth()).await;

        assert!(v["services"].is_null(), "{v}");
        let note = v["notes"]["services"]
            .as_str()
            .unwrap_or_else(|| panic!("inventory 未就绪必须给 note：{v}"));
        assert_eq!(note, "环境探测尚未完成，稍后刷新");
        // 其它块照常：计数仍可读，数据库数量同样显示待探测而不是 0。
        assert!(v["counts"]["sites"].is_number(), "{v}");
        assert!(v["counts"]["db_engines"].is_null(), "{v}");
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn overview_services_do_not_trigger_new_probe() {
        // 只注入一份 nginx；若总览触发探测，MockRunner 会记录命令（或返回默认失败）。
        // docker 计数不在本块范围内，这里只检查探测类命令。
        let runner = Arc::new(MockRunner::new());
        let st = state("overview-services-no-probe", runner.clone());
        // 同样预置失败单元缓存：本用例断言不触发任何探测命令。
        *st.failed_units_cache.lock().await = Some((unix_now(), json!({"count": 0, "units": []})));
        with_inventory(
            &st,
            vec![rich_component("nginx", "Nginx", Some(true), Some("1.24.0"))],
        )
        .await;

        let Json(v) = show(State(st.clone()), auth()).await;
        let list = v["services"].as_array().expect("必须是数组");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["kind"], "nginx");

        let calls = runner.calls();
        for call in &calls {
            for banned in [
                "systemctl",
                "nginx",
                "php",
                "mysql",
                "mariadb",
                "psql",
                "apache",
            ] {
                assert!(
                    !call.contains(banned),
                    "总览服务块不应触发探测 {banned}：{call}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn overview_counts_sites_and_enabled() {
        let st = state("overview-sites", Arc::new(MockRunner::new()));
        let root = st.cfg.data_dir.join("nginx");
        let avail = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::create_dir_all(&enabled).unwrap();
        for domain in ["a.example.com", "b.example.com"] {
            std::fs::write(
                avail.join(format!("{domain}.conf")),
                format!("server {{\n    server_name {domain};\n}}\n"),
            )
            .unwrap();
        }
        std::os::unix::fs::symlink(
            avail.join("a.example.com.conf"),
            enabled.join("a.example.com.conf"),
        )
        .unwrap();

        let Json(v) = show(State(st.clone()), auth()).await;
        assert_eq!(v["counts"]["sites"], 2);
        assert_eq!(v["counts"]["sites_enabled"], 1);
        let _ = std::fs::remove_dir_all(&st.cfg.data_dir);
    }

    #[tokio::test]
    async fn overview_exposes_shortcuts_allowed_from_the_same_list_as_put() {
        let st = state("overview-allowed", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st), auth()).await;

        let allowed = v["shortcuts_allowed"]
            .as_array()
            .expect("shortcuts_allowed 必须是数组");
        assert_eq!(allowed.len(), 10, "{v}");
        // 形状与快捷入口一致：{path,label}
        let items: Vec<Shortcut> = allowed
            .iter()
            .map(|item| serde_json::from_value(item.clone()).unwrap())
            .collect();
        assert_eq!(items[0].path, "/");
        assert_eq!(items[0].label, "总览");
        assert!(items.iter().all(|s| !s.path.starts_with("/automation/")));
        // PUT 与 GET 同源：逐条放进 PUT 的校验（validate_shortcuts 就是它调的）。
        for item in &items {
            assert!(
                validate_shortcuts(vec![item.clone()]).is_ok(),
                "shortcuts_allowed 里的 {} 必须能通过 PUT 校验",
                item.path
            );
        }
        // 12 条上限只约束「选中的条目」，当前可选清单不超过它。
        assert!(allowed.len() <= MAX_SHORTCUTS);
    }

    #[tokio::test]
    async fn broken_shortcuts_setting_falls_back_with_note() {
        let st = state("overview-bad-shortcuts", Arc::new(MockRunner::new()));
        st.settings
            .update(&BTreeMap::from([(
                OVERVIEW_SHORTCUTS_KEY.to_string(),
                "not json".to_string(),
            )]))
            .unwrap();

        let Json(v) = show(State(st), auth()).await;
        assert_eq!(v["shortcuts"].as_array().unwrap().len(), 4);
        let note = v["notes"]["shortcuts"].as_str().expect("必须说明为何回落");
        assert!(note.contains("默认值"), "{note}");
    }

    // ---------- PUT /api/overview/shortcuts ----------

    #[tokio::test]
    async fn put_shortcuts_persists_and_audits() {
        let st = state("overview-put-ok", Arc::new(MockRunner::new()));
        let db = st.db.clone();
        let body = r#"{"shortcuts":[
            {"path":"/sites","label":"网站"},
            {"path":"/bot","label":"Bot"}
        ]}"#
        .as_bytes();

        let Json(resp) = put_shortcuts(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Bytes::from_static(body),
        )
        .await
        .unwrap();
        assert_eq!(resp["shortcuts"].as_array().unwrap().len(), 2);

        let raw = st.settings.get_text(OVERVIEW_SHORTCUTS_KEY);
        let saved: Vec<Shortcut> = serde_json::from_str(&raw).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[1].path, "/bot");

        let rows = db.recent_audit(10).unwrap();
        let entry = rows
            .iter()
            .find(|r| r.action == "overview_shortcuts")
            .expect("必须写 overview_shortcuts 审计");
        assert_eq!(entry.username.as_deref(), Some("admin"));
        let detail = entry.detail.as_deref().unwrap();
        assert!(detail.contains("/sites"), "{detail}");
        assert!(detail.contains("2 条"), "{detail}");

        // GET 立刻看到新值
        let Json(v) = show(State(st), auth()).await;
        assert_eq!(v["shortcuts"].as_array().unwrap().len(), 2);
        assert_eq!(v["shortcuts"][0]["label"], "网站");
    }

    #[tokio::test]
    async fn put_shortcuts_invalid_path_is_400_and_names_item() {
        let st = state("overview-put-path", Arc::new(MockRunner::new()));
        let body = r#"[{"path":"/sites","label":"网站"},{"path":"/nope","label":"坏"}]"#.as_bytes();
        let err = put_shortcuts(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Bytes::from_static(body),
        )
        .await
        .unwrap_err();

        match err {
            ApiError::BadRequest(msg) => {
                assert!(msg.contains("第 2 条"), "{msg}");
                assert!(msg.contains("/nope"), "{msg}");
            }
            other => panic!("应为 400 BadRequest，得到 {other:?}"),
        }
        assert_eq!(
            st.settings.get_text(OVERVIEW_SHORTCUTS_KEY),
            OVERVIEW_SHORTCUTS_DEFAULT,
            "校验失败不能落库"
        );
    }

    #[tokio::test]
    async fn put_shortcuts_over_limit_is_400() {
        let st = state("overview-put-limit", Arc::new(MockRunner::new()));
        let items: Vec<JsonValue> = (0..13)
            .map(|_| json!({"path": "/sites", "label": "站"}))
            .collect();
        let body = serde_json::to_vec(&items).unwrap();

        let err = put_shortcuts(
            State(st),
            auth(),
            ClientIp("127.0.0.1".into()),
            Bytes::from(body),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m.contains("最多 12 条")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn put_shortcuts_malformed_json_is_400() {
        let st = state("overview-put-json", Arc::new(MockRunner::new()));
        let err = put_shortcuts(
            State(st),
            auth(),
            ClientIp("127.0.0.1".into()),
            Bytes::from_static(b"{nope"),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m.contains("JSON")),
            "{err:?}"
        );
    }
}
