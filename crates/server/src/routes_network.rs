//! 网络与监听端口只读接口（M22-07）。
//!
//! ```text
//! GET /api/network → { interfaces, routes, dns, sockets, notes }
//! ```
//!
//! **没有查询参数，也没有写端点。** 搜索 / 过滤 / 排序全在前端；改地址、
//! 起停接口、改路由 / DNS、防火墙策略都不在这里。面板不调用 `ip` /
//! `ifup` / `ifdown` / `iptables` / `nft` / `ss` / `netstat`，不抓包、不打开
//! socket 做连接、不读私钥或证书。
//!
//! 数据来源全部是本机只读视图：
//!
//! - `interfaces`：`getifaddrs(3)`（地址、前缀、IPv6 scope）+ 固定根路径
//!   `/sys/class/net/<name>/{mtu,address,operstate}`（接口名白名单
//!   `[A-Za-z0-9_.:-]`；属性缺失 / 接口消失时字段为 `null`，不整页失败）；
//! - `routes`：`/proc/net/route`（IPv4，小端 hex）与
//!   `/proc/net/ipv6_route`（IPv6，16 字节网络序 hex）；socket 监听表的
//!   tcp6 / udp6 本地地址才是 4 段 32 位主机序（小端平台）hex；
//! - `dns`：`/etc/resolv.conf`，canonicalize 后只接受 `/etc`、`/run` 下的
//!   最终路径（systemd-resolved 软链很常见），读取上限 64 KiB；nameserver /
//!   search / options，domain 按单值 search 处理（与 search 同时出现时按
//!   glibc 语义后者生效）；不查询 DNS，不读 `/etc/hosts` 或其它解析配置；
//! - `sockets`：`/proc/net/{tcp,tcp6,udp,udp6}`，只收监听中的本地端点
//!   （TCP `0A` = LISTEN，UDP `07` = UNCONN），不含远端地址、进程、环境、
//!   uid / inode；上限 2000，逐行解析到上限即停并标 `truncated`。
//!
//! 块缺失 / 无权限 / 非 Linux → `null`（或空数组）+ `notes` 里一句原因，
//! 不伪造 0。其它读取错误映射为 502 泛化文案，原始错误只进面板日志。
//! 只有 GET：写方法 405，编造的 `/api/network/...` 路径 404，未登录 401。

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};

use crate::auth::AuthUser;

/// 监听端口条数上限。解析时到达上限就停止读下一行，不先全读进内存。
const MAX_SOCKETS: usize = 2000;
/// `/etc/resolv.conf` 读取上限。
const MAX_DNS_BYTES: usize = 64 * 1024;
/// nameserver 展示上限（glibc 历史上 MAXNS=3，这里留足 systemd-resolved 的常见数量）。
const MAX_DNS_NAMESERVERS: usize = 8;
/// search 域展示上限。
const MAX_DNS_SEARCH: usize = 16;
/// options 展示上限。
const MAX_DNS_OPTIONS: usize = 32;
/// 单个 DNS 词元长度上限。
const MAX_DNS_TOKEN_BYTES: usize = 256;
/// 接口名白名单长度上限。
const MAX_IFACE_NAME: usize = 32;
/// sysfs 单属性读取上限；属性都是一行短文本。
const MAX_SYS_ATTR_BYTES: usize = 4096;

#[cfg(not(unix))]
const INTERFACES_NOTE_NOT_UNIX: &str = "当前平台不支持 getifaddrs，接口列表不可用";
const SYS_NOTE_MISSING: &str =
    "无法读取 /sys/class/net；MTU / MAC / operstate 显示为未知（非 Linux 或受限容器）";
const ROUTES_NOTE_UNAVAILABLE: &str =
    "无法读取 /proc/net/route 与 /proc/net/ipv6_route（非 Linux 或权限不足），路由表为空";
const DNS_NOTE_UNAVAILABLE: &str =
    "无法读取 /etc/resolv.conf（文件不存在、不是普通文件或没有权限），DNS 配置为空";
const DNS_NOTE_OUTSIDE: &str = "resolv.conf 的最终路径不在允许目录（/etc、/run）下，已拒绝读取";
const SOCKETS_NOTE_UNAVAILABLE: &str =
    "无法读取 /proc/net/{tcp,tcp6,udp,udp6}（非 Linux 或权限不足），监听端口为空";

/// 网络接口专用错误。形状与 `ApiError` 一致（`{error, hint?}`）。
#[derive(Debug)]
pub struct NetworkError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl NetworkError {
    fn upstream_failure() -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            message: "读取网络信息失败".into(),
            hint: Some("详情已记入面板日志".into()),
        }
    }
}

impl IntoResponse for NetworkError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

type NetworkResult<T> = std::result::Result<T, NetworkError>;

/// 固定只读路径。生产始终是这组路径；测试通过临时目录注入。
#[derive(Debug, Clone)]
struct NetPaths {
    sys_net: PathBuf,
    route4: PathBuf,
    route6: PathBuf,
    tcp: PathBuf,
    tcp6: PathBuf,
    udp: PathBuf,
    udp6: PathBuf,
    dns: DnsPaths,
}

#[derive(Debug, Clone)]
struct DnsPaths {
    path: PathBuf,
    /// canonicalize 后的最终路径必须落在这些目录下。
    allowed_roots: Vec<PathBuf>,
}

impl NetPaths {
    fn system() -> Self {
        Self {
            sys_net: PathBuf::from("/sys/class/net"),
            route4: PathBuf::from("/proc/net/route"),
            route6: PathBuf::from("/proc/net/ipv6_route"),
            tcp: PathBuf::from("/proc/net/tcp"),
            tcp6: PathBuf::from("/proc/net/tcp6"),
            udp: PathBuf::from("/proc/net/udp"),
            udp6: PathBuf::from("/proc/net/udp6"),
            dns: DnsPaths {
                path: PathBuf::from("/etc/resolv.conf"),
                allowed_roots: vec![PathBuf::from("/etc"), PathBuf::from("/run")],
            },
        }
    }
}

/// 文件缺失 / 不是普通文件 / 无权限 / 最后的软链被拒绝：都按「这项读不到」
/// 处理（200 + note）；其它 IO 错误才是 502。
fn is_unavailable(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        if code == libc::ELOOP
            || code == libc::ENOTDIR
            || code == libc::EACCES
            || code == libc::ENOENT
        {
            return true;
        }
    }
    false
}

fn join_notes(notes: Vec<String>) -> Option<String> {
    let notes: Vec<String> = notes.into_iter().filter(|note| !note.is_empty()).collect();
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("；"))
    }
}

// ---------- 接口 ----------

/// 接口名白名单：不允许 `/`、空白、控制字符；`:` 用于 eth0:1 这类别名。
fn valid_iface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_IFACE_NAME
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | ':'))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AddressRecord {
    family: &'static str,
    address: String,
    prefix: Option<u8>,
    scope_id: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InterfaceRecord {
    name: String,
    up: bool,
    loopback: bool,
    addresses: Vec<AddressRecord>,
}

#[cfg(unix)]
fn collect_interfaces() -> Result<Vec<InterfaceRecord>, String> {
    use std::ffi::CStr;

    let mut map: BTreeMap<String, InterfaceRecord> = BTreeMap::new();
    let mut head: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs 成功时返回一条由 freeifaddrs 释放的链表；遍历只读，
    // 不把任何指针保存到函数外。
    unsafe {
        if libc::getifaddrs(&mut head) != 0 {
            return Err(format!("getifaddrs 失败：{}", io::Error::last_os_error()));
        }
        let mut cur = head;
        while !cur.is_null() {
            let ifa = &*cur;
            if !ifa.ifa_name.is_null() {
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy().to_string();
                if valid_iface_name(&name) {
                    let flags = ifa.ifa_flags as u32;
                    let entry = map.entry(name.clone()).or_insert_with(|| InterfaceRecord {
                        name: name.clone(),
                        up: false,
                        loopback: false,
                        addresses: Vec::new(),
                    });
                    entry.up |= flags & (libc::IFF_UP as u32) != 0;
                    entry.loopback |= flags & (libc::IFF_LOOPBACK as u32) != 0;

                    if !ifa.ifa_addr.is_null() {
                        let family = (*ifa.ifa_addr).sa_family as i32;
                        if family == libc::AF_INET {
                            let sin = &*(ifa.ifa_addr.cast::<libc::sockaddr_in>());
                            let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                            let prefix = if ifa.ifa_netmask.is_null() {
                                None
                            } else {
                                let mask = &*(ifa.ifa_netmask.cast::<libc::sockaddr_in>());
                                let mask = Ipv4Addr::from(u32::from_be(mask.sin_addr.s_addr));
                                Some(u32::from(mask).count_ones() as u8)
                            };
                            let record = AddressRecord {
                                family: "ipv4",
                                address: ip.to_string(),
                                prefix,
                                scope_id: None,
                            };
                            if !entry.addresses.contains(&record) {
                                entry.addresses.push(record);
                            }
                        } else if family == libc::AF_INET6 {
                            let sin6 = &*(ifa.ifa_addr.cast::<libc::sockaddr_in6>());
                            let ip = Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                            let prefix = if ifa.ifa_netmask.is_null() {
                                None
                            } else {
                                let mask = &*(ifa.ifa_netmask.cast::<libc::sockaddr_in6>());
                                let mask = Ipv6Addr::from(mask.sin6_addr.s6_addr);
                                Some(u128::from(mask).count_ones() as u8)
                            };
                            let scope_id = if sin6.sin6_scope_id == 0 {
                                None
                            } else {
                                Some(sin6.sin6_scope_id)
                            };
                            let record = AddressRecord {
                                family: "ipv6",
                                address: ip.to_string(),
                                prefix,
                                scope_id,
                            };
                            if !entry.addresses.contains(&record) {
                                entry.addresses.push(record);
                            }
                        }
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(head);
    }

    let mut out: Vec<InterfaceRecord> = map.into_values().collect();
    for iface in &mut out {
        iface.addresses.sort_by(|a, b| {
            a.family
                .cmp(b.family)
                .then_with(|| a.address.cmp(&b.address))
                .then_with(|| a.prefix.cmp(&b.prefix))
        });
    }
    Ok(out)
}

#[cfg(not(unix))]
fn collect_interfaces() -> Result<Vec<InterfaceRecord>, String> {
    Err(INTERFACES_NOTE_NOT_UNIX.to_string())
}

/// 读取一个 sysfs 属性。叶子必须是普通文件（`symlink_metadata`，不跟随属性
/// 软链）；接口目录本身是内核维护的 `/sys/class/net/<name>` 软链，路径根固定。
fn sys_attr(root: &Path, iface: &str, attr: &str) -> Option<String> {
    if !valid_iface_name(iface) {
        return None;
    }
    let path = root.join(iface).join(attr);
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let file = std::fs::File::open(&path).ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_SYS_ATTR_BYTES as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

fn sys_mtu(root: &Path, iface: &str) -> Option<u32> {
    sys_attr(root, iface, "mtu").and_then(|value| value.parse::<u32>().ok())
}

fn sys_mac(root: &Path, iface: &str) -> Option<String> {
    let value = sys_attr(root, iface, "address")?;
    if value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_hexdigit() || matches!(c, ':' | '-' | '.'))
    {
        Some(value)
    } else {
        None
    }
}

fn sys_operstate(root: &Path, iface: &str) -> Option<String> {
    let value = sys_attr(root, iface, "operstate")?;
    if value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        Some(value)
    } else {
        None
    }
}

/// 把 getifaddrs 的接口记录与 sysfs 属性合并成响应行。
///
/// 返回 `(items, note)`：note 说明系统性缺失（`/sys/class/net` 不可读、部分
/// 接口在枚举后被删除），单个属性缺失也会在 notes 说明，对应字段为 `null`。
fn build_interfaces(records: &[InterfaceRecord], sys_net: &Path) -> (Vec<Value>, Option<String>) {
    let sys_present = sys_net.is_dir();
    let mut notes = Vec::new();
    if !sys_present {
        notes.push(SYS_NOTE_MISSING.to_string());
    }
    let mut vanished = 0usize;
    let mut missing_attrs = 0usize;

    let mut items = Vec::new();
    for iface in records {
        if !valid_iface_name(&iface.name) {
            continue;
        }
        let iface_dir = sys_present && sys_net.join(&iface.name).is_dir();
        if sys_present && !iface_dir {
            vanished += 1;
        }
        let mtu = sys_mtu(sys_net, &iface.name);
        let mac = sys_mac(sys_net, &iface.name);
        let operstate = sys_operstate(sys_net, &iface.name);
        if iface_dir {
            // 单个属性读不到时也要在页头说明，不能只在字段里静默显示未知。
            if mtu.is_none() {
                missing_attrs += 1;
            }
            if mac.is_none() {
                missing_attrs += 1;
            }
            if operstate.is_none() {
                missing_attrs += 1;
            }
        }
        let addresses: Vec<Value> = iface
            .addresses
            .iter()
            .map(|address| {
                json!({
                    "family": address.family,
                    "address": address.address,
                    "prefix": address.prefix,
                    "scope_id": address.scope_id,
                })
            })
            .collect();
        items.push(json!({
            "name": iface.name,
            "up": iface.up,
            "loopback": iface.loopback,
            "mtu": mtu,
            "mac": mac,
            "operstate": operstate,
            "addresses": addresses,
        }));
    }
    items.sort_by(|a, b| {
        a["name"]
            .as_str()
            .unwrap_or("")
            .cmp(b["name"].as_str().unwrap_or(""))
    });
    if vanished > 0 {
        notes.push(format!(
            "{vanished} 个接口在枚举后已从 /sys/class/net 消失，MTU / MAC / operstate 显示为未知"
        ));
    }
    if missing_attrs > 0 {
        notes.push(format!(
            "/sys/class/net 中有 {missing_attrs} 项接口属性缺失，对应字段显示为未知"
        ));
    }
    (items, join_notes(notes))
}

// ---------- 路由 ----------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RouteRow {
    family: &'static str,
    target: String,
    prefix: u8,
    gateway: Option<String>,
    iface: Option<String>,
    metric: Option<u32>,
}

impl RouteRow {
    fn to_value(&self) -> Value {
        json!({
            "family": self.family,
            "target": self.target,
            "prefix": self.prefix,
            "gateway": self.gateway,
            "iface": self.iface,
            "metric": self.metric,
        })
    }
}

/// `/proc/net/route` 的 IPv4 地址是 32 位 hex，但按**小端**存放：
/// `0100007F` = 127.0.0.1，而不是 1.0.0.127。
fn parse_ipv4_hex(raw: &str) -> Option<Ipv4Addr> {
    if raw.len() != 8 || !raw.is_ascii() {
        return None;
    }
    let value = u32::from_str_radix(raw, 16).ok()?;
    Some(Ipv4Addr::from(value.to_le_bytes()))
}

/// `/proc/net/tcp6` 与 `udp6` 的本地地址是 4 个 32 位 hex 段，每段按主机序
/// 存放（项目目标平台 amd64 / arm64 均为小端）。**不要用于 ipv6_route**。
fn parse_ipv6_socket_hex(raw: &str) -> Option<Ipv6Addr> {
    if raw.len() != 32 || !raw.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (index, chunk) in raw.as_bytes().chunks(8).enumerate() {
        let word = u32::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
        bytes[index * 4..index * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    Some(Ipv6Addr::from(bytes))
}

/// `/proc/net/ipv6_route` 的地址是 16 字节网络序的 32 个 hex 字符，
/// 直接按字节顺序解析；例如 `20010DB83B799772...` = `2001:db8:3b79:9772...`。
fn parse_ipv6_route_hex(raw: &str) -> Option<Ipv6Addr> {
    if raw.len() != 32 || !raw.is_ascii() {
        return None;
    }
    let mut bytes = [0u8; 16];
    for (index, chunk) in raw.as_bytes().chunks(2).enumerate() {
        bytes[index] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(Ipv6Addr::from(bytes))
}

fn mask_prefix(mask: Ipv4Addr) -> u8 {
    u32::from(mask).count_ones() as u8
}

fn parse_route4(text: &str, rows: &mut Vec<RouteRow>) -> usize {
    let mut skipped = 0usize;
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        if fields[0] == "Iface" {
            // 表头不是数据行；空行已在上面跳过。
            continue;
        }
        if fields.len() < 8 {
            skipped += 1;
            continue;
        }
        let iface = fields[0];
        let Some(destination) = parse_ipv4_hex(fields[1]) else {
            skipped += 1;
            continue;
        };
        let Some(gateway) = parse_ipv4_hex(fields[2]) else {
            skipped += 1;
            continue;
        };
        let Some(mask) = parse_ipv4_hex(fields[7]) else {
            skipped += 1;
            continue;
        };
        if !valid_iface_name(iface) {
            skipped += 1;
            continue;
        }
        let metric = fields[6].parse::<u32>().ok();
        rows.push(RouteRow {
            family: "ipv4",
            target: destination.to_string(),
            prefix: mask_prefix(mask),
            gateway: if gateway.is_unspecified() {
                None
            } else {
                Some(gateway.to_string())
            },
            iface: Some(iface.to_string()),
            metric,
        });
    }
    skipped
}

/// 解析 `/proc/net/ipv6_route`。目标 / 网关是 16 字节网络序 hex（%pi6），
/// 必须使用 [`parse_ipv6_route_hex`]，不能复用 socket 表的主机序 helper。
fn parse_route6(text: &str, rows: &mut Vec<RouteRow>) -> usize {
    let mut skipped = 0usize;
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() {
            continue;
        }
        if fields.len() < 10 {
            skipped += 1;
            continue;
        }
        let Some(destination) = parse_ipv6_route_hex(fields[0]) else {
            skipped += 1;
            continue;
        };
        let Ok(prefix) = u8::from_str_radix(fields[1], 16) else {
            skipped += 1;
            continue;
        };
        if prefix > 128 {
            skipped += 1;
            continue;
        }
        let Some(gateway) = parse_ipv6_route_hex(fields[4]) else {
            skipped += 1;
            continue;
        };
        let metric = u32::from_str_radix(fields[5], 16).ok();
        let raw_iface = fields[9];
        let iface = if raw_iface.is_empty() {
            None
        } else if valid_iface_name(raw_iface) {
            Some(raw_iface.to_string())
        } else {
            skipped += 1;
            continue;
        };
        rows.push(RouteRow {
            family: "ipv6",
            target: destination.to_string(),
            prefix,
            gateway: if gateway.is_unspecified() {
                None
            } else {
                Some(gateway.to_string())
            },
            iface,
            metric,
        });
    }
    skipped
}

fn sort_routes(rows: &mut [RouteRow]) {
    rows.sort_by(|a, b| {
        a.family
            .cmp(b.family)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.prefix.cmp(&b.prefix))
            .then_with(|| a.iface.cmp(&b.iface))
    });
}

fn scan_routes(paths: &NetPaths) -> NetworkResult<(Option<Vec<Value>>, Option<String>)> {
    let mut rows = Vec::new();
    let mut skipped = 0usize;
    let mut sources = 0usize;
    let mut notes = Vec::new();

    match std::fs::read_to_string(&paths.route4) {
        Ok(text) => {
            sources += 1;
            skipped += parse_route4(&text, &mut rows);
        }
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, "IPv4 路由表不可读");
            notes.push("无法读取 /proc/net/route（IPv4 路由）".to_string());
        }
        Err(err) => {
            tracing::error!(error = %err, "读取 IPv4 路由表失败");
            return Err(NetworkError::upstream_failure());
        }
    }

    match std::fs::read_to_string(&paths.route6) {
        Ok(text) => {
            sources += 1;
            skipped += parse_route6(&text, &mut rows);
        }
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, "IPv6 路由表不可读");
            notes.push("无法读取 /proc/net/ipv6_route（IPv6 路由）".to_string());
        }
        Err(err) => {
            tracing::error!(error = %err, "读取 IPv6 路由表失败");
            return Err(NetworkError::upstream_failure());
        }
    }

    if skipped > 0 {
        notes.push(format!("已跳过 {skipped} 行无法解析的路由表记录"));
    }
    if sources == 0 {
        notes.clear();
        notes.push(ROUTES_NOTE_UNAVAILABLE.to_string());
        return Ok((None, join_notes(notes)));
    }
    sort_routes(&mut rows);
    Ok((
        Some(rows.iter().map(RouteRow::to_value).collect()),
        join_notes(notes),
    ))
}

// ---------- DNS ----------

#[derive(Debug, Clone, PartialEq, Eq)]
struct DnsConfig {
    nameservers: Vec<String>,
    search: Vec<String>,
    options: Vec<String>,
    note: Option<String>,
}

fn dns_token_ok(raw: &str) -> bool {
    !raw.is_empty() && raw.len() <= MAX_DNS_TOKEN_BYTES && !raw.chars().any(|c| c.is_control())
}

/// search / domain 的值字符集；不含空白与 `/`。
fn dns_domain_ok(raw: &str) -> bool {
    dns_token_ok(raw)
        && raw
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn strip_comment(line: &str) -> &str {
    let cut = line.find(['#', ';']).unwrap_or(line.len());
    line[..cut].trim()
}

/// 解析 resolv.conf 文本。注释（`#` / `;`，含行内）与空行忽略；
/// 识别 nameserver / search / options / domain；domain 按单值 search 处理。
fn parse_resolv_conf(text: &str) -> DnsConfig {
    let mut nameservers: Vec<String> = Vec::new();
    let mut search: Vec<String> = Vec::new();
    let mut options: Vec<String> = Vec::new();
    let mut ns_total = 0usize;
    let mut search_total = 0usize;
    let mut options_total = 0usize;
    let mut skipped = 0usize;

    for raw in text.lines() {
        let line = strip_comment(raw);
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(keyword) = parts.next() else {
            continue;
        };
        let values: Vec<&str> = parts.collect();
        match keyword {
            "nameserver" => {
                let Some(value) = values.first().copied() else {
                    skipped += 1;
                    continue;
                };
                if !dns_token_ok(value)
                    || !value.chars().all(|c| {
                        c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '%' | '-' | '_')
                    })
                {
                    skipped += 1;
                    continue;
                }
                ns_total += 1;
                if nameservers.len() < MAX_DNS_NAMESERVERS
                    && !nameservers.iter().any(|item| item == value)
                {
                    nameservers.push(value.to_string());
                }
            }
            "search" | "domain" => {
                // glibc 语义：domain 与 search 互斥，后出现的指令生效。
                // domain 是单值，等价于只有一项的 search。
                search.clear();
                search_total = 0;
                if keyword == "domain" {
                    let Some(value) = values.first().copied() else {
                        skipped += 1;
                        continue;
                    };
                    if !dns_domain_ok(value) {
                        skipped += 1;
                        continue;
                    }
                    search_total = 1;
                    search.push(value.to_string());
                    continue;
                }
                for value in values {
                    if !dns_domain_ok(value) {
                        skipped += 1;
                        continue;
                    }
                    search_total += 1;
                    if search.len() < MAX_DNS_SEARCH && !search.iter().any(|item| item == value) {
                        search.push(value.to_string());
                    }
                }
            }
            "options" => {
                for value in values {
                    if !dns_token_ok(value) {
                        skipped += 1;
                        continue;
                    }
                    options_total += 1;
                    if options.len() < MAX_DNS_OPTIONS && !options.iter().any(|item| item == value)
                    {
                        options.push(value.to_string());
                    }
                }
            }
            _ => {}
        }
    }

    let mut notes = Vec::new();
    if ns_total > MAX_DNS_NAMESERVERS {
        notes.push(format!(
            "nameserver 共 {ns_total} 个，仅显示前 {MAX_DNS_NAMESERVERS} 个"
        ));
    }
    if search_total > MAX_DNS_SEARCH {
        notes.push(format!(
            "search 域共 {search_total} 个，仅显示前 {MAX_DNS_SEARCH} 个"
        ));
    }
    if options_total > MAX_DNS_OPTIONS {
        notes.push(format!(
            "options 共 {options_total} 个，仅显示前 {MAX_DNS_OPTIONS} 个"
        ));
    }
    if skipped > 0 {
        notes.push(format!("已忽略 {skipped} 个无效的 DNS 配置值"));
    }

    DnsConfig {
        nameservers,
        search,
        options,
        note: join_notes(notes),
    }
}

/// 读取 resolv.conf。最终路径越界 / 缺失 / 无权限都返回 `(None, note)`；
/// 只有真实的 IO 故障才返回 502。
fn read_dns(paths: &DnsPaths) -> NetworkResult<(Option<Value>, Option<String>)> {
    let canonical = match std::fs::canonicalize(&paths.path) {
        Ok(path) => path,
        Err(err) if is_unavailable(&err) => {
            tracing::warn!(error = %err, "resolv.conf 不可用");
            return Ok((None, Some(DNS_NOTE_UNAVAILABLE.to_string())));
        }
        Err(err) => {
            tracing::error!(error = %err, "canonicalize resolv.conf 失败");
            return Err(NetworkError::upstream_failure());
        }
    };

    if !paths
        .allowed_roots
        .iter()
        .any(|root| canonical.starts_with(root))
    {
        tracing::warn!(
            path = %canonical.display(),
            "resolv.conf 最终路径不在允许目录下，拒绝读取"
        );
        return Ok((None, Some(DNS_NOTE_OUTSIDE.to_string())));
    }

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&canonical)
        {
            Ok(file) => file,
            Err(err) if is_unavailable(&err) => {
                tracing::warn!(error = %err, "resolv.conf 无法打开");
                return Ok((None, Some(DNS_NOTE_UNAVAILABLE.to_string())));
            }
            Err(err) => {
                tracing::error!(error = %err, "打开 resolv.conf 失败");
                return Err(NetworkError::upstream_failure());
            }
        }
    };
    #[cfg(not(unix))]
    let mut file = match std::fs::File::open(&canonical) {
        Ok(file) => file,
        Err(err) if is_unavailable(&err) => {
            return Ok((None, Some(DNS_NOTE_UNAVAILABLE.to_string())));
        }
        Err(err) => {
            tracing::error!(error = %err, "打开 resolv.conf 失败");
            return Err(NetworkError::upstream_failure());
        }
    };

    let meta = match file.metadata() {
        Ok(meta) => meta,
        Err(err) => {
            tracing::error!(error = %err, "resolv.conf metadata 失败");
            return Err(NetworkError::upstream_failure());
        }
    };
    if !meta.is_file() {
        return Ok((None, Some(DNS_NOTE_UNAVAILABLE.to_string())));
    }

    let mut bytes = Vec::new();
    if let Err(err) = file
        .by_ref()
        .take(MAX_DNS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
    {
        if is_unavailable(&err) {
            tracing::warn!(error = %err, "读取 resolv.conf 失败");
            return Ok((None, Some(DNS_NOTE_UNAVAILABLE.to_string())));
        }
        tracing::error!(error = %err, "读取 resolv.conf 失败");
        return Err(NetworkError::upstream_failure());
    }
    let truncated = bytes.len() > MAX_DNS_BYTES;
    if truncated {
        bytes.truncate(MAX_DNS_BYTES);
    }

    let text = String::from_utf8_lossy(&bytes);
    let mut config = parse_resolv_conf(&text);
    if truncated {
        let extra = "resolv.conf 超过 64 KiB，只读取了前 64 KiB".to_string();
        config.note = Some(match config.note {
            Some(note) => format!("{extra}；{note}"),
            None => extra,
        });
    }

    let mut body = json!({
        "nameservers": config.nameservers,
        "search": config.search,
        "options": config.options,
    });
    if let Some(note) = config.note {
        body["note"] = json!(note);
    }
    Ok((Some(body), None))
}

// ---------- 监听端口 ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SocketProto {
    Tcp,
    Tcp6,
    Udp,
    Udp6,
}

impl SocketProto {
    fn family(self) -> &'static str {
        match self {
            SocketProto::Tcp => "tcp",
            SocketProto::Tcp6 => "tcp6",
            SocketProto::Udp => "udp",
            SocketProto::Udp6 => "udp6",
        }
    }

    fn is_ipv6(self) -> bool {
        matches!(self, SocketProto::Tcp6 | SocketProto::Udp6)
    }

    fn is_udp(self) -> bool {
        matches!(self, SocketProto::Udp | SocketProto::Udp6)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SocketRow {
    family: &'static str,
    address: String,
    port: u16,
    state: &'static str,
}

impl SocketRow {
    fn to_value(&self) -> Value {
        json!({
            "family": self.family,
            "address": self.address,
            "port": self.port,
            "state": self.state,
        })
    }
}

#[derive(Debug)]
enum SocketLine {
    /// 监听中的本地端点。只有这两种状态会进入响应。
    Listening(String, u16, &'static str),
    /// 合法行，但不是监听状态（例如已建立的 TCP 连接）。
    NotListening,
    /// 表头或列数不足 / hex 解不开：计入 skipped。
    Invalid,
}

/// `/proc/net/tcp{,6}` 与 `udp{,6}` 的一行。
///
/// `/proc/net/tcp6` 与 `udp6` 的本地地址字段形如 `0100007F:0035`（IPv4 小端）或
/// `00000000000000000000000001000000:0050`（IPv6 四段 32 位主机序，小端平台）。
/// 端口是大端 hex；TCP 状态 `0A` = LISTEN，UDP `07` = UNCONN，其它状态不返回。
fn classify_socket_line(line: &str, proto: SocketProto) -> SocketLine {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.is_empty() {
        return SocketLine::Invalid;
    }
    if fields[0] == "sl" {
        // 表头不是错误。
        return SocketLine::NotListening;
    }
    if fields.len() < 4 {
        return SocketLine::Invalid;
    }
    let Some((raw_address, raw_port)) = fields[1].split_once(':') else {
        return SocketLine::Invalid;
    };
    let address = if proto.is_ipv6() {
        match parse_ipv6_socket_hex(raw_address) {
            Some(address) => address.to_string(),
            None => return SocketLine::Invalid,
        }
    } else {
        match parse_ipv4_hex(raw_address) {
            Some(address) => address.to_string(),
            None => return SocketLine::Invalid,
        }
    };
    let Ok(port) = u16::from_str_radix(raw_port, 16) else {
        return SocketLine::Invalid;
    };
    let Ok(state) = u8::from_str_radix(fields[3], 16) else {
        return SocketLine::Invalid;
    };

    let listening = if proto.is_udp() {
        (state == 0x07).then_some("UNCONN")
    } else {
        (state == 0x0A).then_some("LISTEN")
    };
    match listening {
        Some(state) => SocketLine::Listening(address, port, state),
        None => SocketLine::NotListening,
    }
}

#[derive(Debug, Default)]
struct SocketScan {
    rows: Vec<SocketRow>,
    truncated: bool,
    skipped_lines: usize,
    sources_read: usize,
    unavailable: Vec<&'static str>,
}

fn scan_socket_file(path: &Path, proto: SocketProto, scan: &mut SocketScan) -> io::Result<()> {
    let file = std::fs::File::open(path)?;
    let reader = BufReader::new(file);
    for line in reader.lines() {
        let line = line?;
        match classify_socket_line(&line, proto) {
            SocketLine::Listening(address, port, state) => {
                if scan.rows.len() >= MAX_SOCKETS {
                    scan.truncated = true;
                    return Ok(());
                }
                scan.rows.push(SocketRow {
                    family: proto.family(),
                    address,
                    port,
                    state,
                });
            }
            SocketLine::NotListening => {}
            SocketLine::Invalid => scan.skipped_lines += 1,
        }
    }
    Ok(())
}

fn sort_sockets(rows: &mut [SocketRow]) {
    rows.sort_by(|a, b| {
        a.port
            .cmp(&b.port)
            .then_with(|| a.family.cmp(b.family))
            .then_with(|| a.address.cmp(&b.address))
    });
}

fn scan_sockets(paths: &NetPaths) -> NetworkResult<(Option<Value>, Option<String>)> {
    let mut scan = SocketScan::default();
    let sources = [
        (SocketProto::Tcp, &paths.tcp),
        (SocketProto::Tcp6, &paths.tcp6),
        (SocketProto::Udp, &paths.udp),
        (SocketProto::Udp6, &paths.udp6),
    ];
    for (proto, path) in sources {
        match scan_socket_file(path, proto, &mut scan) {
            Ok(()) => scan.sources_read += 1,
            Err(err) if is_unavailable(&err) => {
                tracing::warn!(error = %err, family = proto.family(), "监听端口表不可读");
                scan.unavailable.push(proto.family());
            }
            Err(err) => {
                tracing::error!(error = %err, family = proto.family(), "读取监听端口表失败");
                return Err(NetworkError::upstream_failure());
            }
        }
        if scan.truncated {
            break;
        }
    }

    if scan.sources_read == 0 {
        return Ok((None, Some(SOCKETS_NOTE_UNAVAILABLE.to_string())));
    }

    sort_sockets(&mut scan.rows);
    let mut notes = Vec::new();
    if !scan.unavailable.is_empty() {
        notes.push(format!(
            "部分监听表不可读（{}），只展示可读部分",
            scan.unavailable.join("、")
        ));
    }

    let items: Vec<Value> = scan.rows.iter().map(SocketRow::to_value).collect();
    let mut body = json!({
        "items": items,
        "returned": scan.rows.len(),
        "limit": MAX_SOCKETS,
        "truncated": scan.truncated,
        "skipped_lines": scan.skipped_lines,
    });
    if let Some(note) = join_notes(notes) {
        body["note"] = json!(note);
    }
    Ok((Some(body), None))
}

// ---------- 快照与路由 ----------

/// 组装整页快照。纯阻塞函数，由 handler 放进 `spawn_blocking`。
fn snapshot(paths: &NetPaths) -> NetworkResult<Value> {
    let mut notes: Map<String, Value> = Map::new();

    let interfaces = match collect_interfaces() {
        Ok(records) => {
            let (items, note) = build_interfaces(&records, &paths.sys_net);
            if let Some(note) = note {
                notes.insert("interfaces".into(), json!(note));
            }
            Some(items)
        }
        Err(err) => {
            tracing::warn!(error = err, "网络接口枚举失败");
            notes.insert("interfaces".into(), json!(err));
            None
        }
    };

    let (routes, routes_note) = scan_routes(paths)?;
    if let Some(note) = routes_note {
        notes.insert("routes".into(), json!(note));
    }

    let (dns, dns_note) = read_dns(&paths.dns)?;
    if let Some(note) = dns_note {
        notes.insert("dns".into(), json!(note));
    }

    let (sockets, sockets_note) = scan_sockets(paths)?;
    if let Some(note) = sockets_note {
        notes.insert("sockets".into(), json!(note));
    }

    Ok(json!({
        "interfaces": interfaces,
        "routes": routes,
        "dns": dns,
        "sockets": sockets,
        "notes": Value::Object(notes),
    }))
}

/// `GET /api/network`。固定无参数；搜索 / 过滤 / 排序在前端。
pub async fn show(AuthUser(_): AuthUser) -> NetworkResult<Json<Value>> {
    let paths = NetPaths::system();
    match tokio::task::spawn_blocking(move || snapshot(&paths)).await {
        Ok(result) => result.map(Json),
        Err(err) => {
            tracing::error!(error = %err, "网络只读快照任务失败");
            Err(NetworkError::upstream_failure())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_tools::{CommandRunner, MockRunner};

    fn state(name: &str, runner: Arc<dyn CommandRunner>) -> crate::state::AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password("Admin-12345").unwrap(),
            false,
        )
        .unwrap();
        crate::state::AppState::for_test(cfg, db).with_runner(runner)
    }

    fn unique_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-network-{}-{}-{}",
            tag,
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct Fixture {
        dir: PathBuf,
        paths: NetPaths,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Fixture {
        fn new(tag: &str) -> Self {
            let dir = unique_dir(tag);
            let sys_net = dir.join("sys-net");
            let proc_net = dir.join("proc-net");
            let etc = dir.join("etc");
            std::fs::create_dir_all(&sys_net).unwrap();
            std::fs::create_dir_all(&proc_net).unwrap();
            std::fs::create_dir_all(&etc).unwrap();
            let paths = NetPaths {
                sys_net,
                route4: proc_net.join("route"),
                route6: proc_net.join("ipv6_route"),
                tcp: proc_net.join("tcp"),
                tcp6: proc_net.join("tcp6"),
                udp: proc_net.join("udp"),
                udp6: proc_net.join("udp6"),
                dns: DnsPaths {
                    path: etc.join("resolv.conf"),
                    allowed_roots: vec![etc],
                },
            };
            Self { dir, paths }
        }

        fn write(&self, path: &Path, text: &str) {
            std::fs::write(path, text).unwrap();
        }

        fn write_interface(&self, iface: &str, mtu: &str, mac: &str, operstate: &str) {
            let root = self.paths.sys_net.join(iface);
            std::fs::create_dir_all(&root).unwrap();
            self.write(&root.join("mtu"), mtu);
            self.write(&root.join("address"), mac);
            self.write(&root.join("operstate"), operstate);
        }
    }

    // ---------- 字节序与固定夹具 ----------

    #[test]
    fn ipv4_proc_hex_is_little_endian_never_reversed() {
        assert_eq!(
            parse_ipv4_hex("0100007F"),
            Some(Ipv4Addr::new(127, 0, 0, 1))
        );
        assert_eq!(parse_ipv4_hex("00000000"), Some(Ipv4Addr::UNSPECIFIED));
        assert_eq!(
            parse_ipv4_hex("0501A8C0"),
            Some(Ipv4Addr::new(192, 168, 1, 5))
        );
        // 反例：若按大端解释会得到 1.0.0.127；本函数不能返回它。
        assert_ne!(
            parse_ipv4_hex("0100007F"),
            Some(Ipv4Addr::new(1, 0, 0, 127))
        );
        assert_eq!(parse_ipv4_hex("0100007"), None);
        assert_eq!(parse_ipv4_hex("GGGGGGGG"), None);
    }

    #[test]
    fn ipv6_socket_proc_hex_is_four_host_order_words() {
        assert_eq!(
            parse_ipv6_socket_hex("00000000000000000000000001000000"),
            Some(Ipv6Addr::LOCALHOST)
        );
        assert_eq!(
            parse_ipv6_socket_hex("00000000000000000000000000000000"),
            Some(Ipv6Addr::UNSPECIFIED)
        );
        // ::1 的 tcp6 本地地址是 4 个 32 位主机序小端字。
        assert_eq!(
            parse_ipv6_socket_hex("000080FE000000000000000001000000"),
            Some("fe80::1".parse::<Ipv6Addr>().unwrap())
        );
        assert_eq!(
            parse_ipv6_socket_hex("0000000000000000000000000100000"),
            None
        );
        assert_eq!(
            parse_ipv6_socket_hex("ZZ000000000000000000000001000000"),
            None
        );
    }

    #[test]
    fn ipv6_route_proc_hex_is_network_order_bytes() {
        // /proc/net/ipv6_route 用 %pi6 打印 16 字节网络序，不是 4 个主机序字。
        assert_eq!(
            parse_ipv6_route_hex("20010DB83B7997720000000000000000"),
            Some("2001:db8:3b79:9772::".parse::<Ipv6Addr>().unwrap())
        );
        assert_eq!(
            parse_ipv6_route_hex("FE80000000000000CABF4CFFFE8C229B"),
            Some("fe80::cabf:4cff:fe8c:229b".parse::<Ipv6Addr>().unwrap())
        );
        assert_eq!(
            parse_ipv6_route_hex("00000000000000000000000000000000"),
            Some(Ipv6Addr::UNSPECIFIED)
        );
        assert_eq!(
            parse_ipv6_route_hex("0000000000000000000000000100000"),
            None
        );
        assert_eq!(
            parse_ipv6_route_hex("ZZ000000000000000000000001000000"),
            None
        );
        // 同一段 hex 按主机序 helper 解析会得到不同地址，两个 helper 不能混用。
        assert_ne!(
            parse_ipv6_route_hex("20010DB83B7997720000000000000000"),
            parse_ipv6_socket_hex("20010DB83B7997720000000000000000")
        );
    }

    // ---------- 接口 ----------

    fn iface(
        name: &str,
        up: bool,
        loopback: bool,
        addresses: Vec<AddressRecord>,
    ) -> InterfaceRecord {
        InterfaceRecord {
            name: name.into(),
            up,
            loopback,
            addresses,
        }
    }

    #[test]
    fn interfaces_merge_addresses_prefix_scope_mtu_mac_and_operstate() {
        let fixture = Fixture::new("iface-shape");
        fixture.write_interface("eth0", "1500", "aa:bb:cc:dd:ee:ff", "up");
        let records = vec![iface(
            "eth0",
            true,
            false,
            vec![
                AddressRecord {
                    family: "ipv4",
                    address: "192.168.5.105".into(),
                    prefix: Some(24),
                    scope_id: None,
                },
                AddressRecord {
                    family: "ipv6",
                    address: "fe80::1".into(),
                    prefix: Some(64),
                    scope_id: Some(2),
                },
            ],
        )];

        let (items, note) = build_interfaces(&records, &fixture.paths.sys_net);
        assert!(note.is_none(), "{note:?}");
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item["name"], "eth0");
        assert_eq!(item["up"], true);
        assert_eq!(item["loopback"], false);
        assert_eq!(item["mtu"], 1500);
        assert_eq!(item["mac"], "aa:bb:cc:dd:ee:ff");
        assert_eq!(item["operstate"], "up");
        assert_eq!(item["addresses"][0]["family"], "ipv4");
        assert_eq!(item["addresses"][0]["address"], "192.168.5.105");
        assert_eq!(item["addresses"][0]["prefix"], 24);
        assert!(item["addresses"][0]["scope_id"].is_null());
        assert_eq!(item["addresses"][1]["family"], "ipv6");
        assert_eq!(item["addresses"][1]["address"], "fe80::1");
        assert_eq!(item["addresses"][1]["prefix"], 64);
        assert_eq!(item["addresses"][1]["scope_id"], 2);
    }

    #[test]
    fn interface_deleted_after_enumeration_has_null_attrs_not_fake_zero() {
        let fixture = Fixture::new("iface-vanish");
        // 不在 sys-net 下创建 eth9：模拟 getifaddrs 之后接口消失。
        let records = vec![iface("eth9", false, false, vec![])];
        let (items, note) = build_interfaces(&records, &fixture.paths.sys_net);

        assert_eq!(items.len(), 1);
        assert!(items[0]["mtu"].is_null(), "{}", items[0]);
        assert!(items[0]["mac"].is_null(), "{}", items[0]);
        assert!(items[0]["operstate"].is_null(), "{}", items[0]);
        let note = note.expect("接口消失必须给 note");
        assert!(note.contains("消失"), "{note}");
    }

    #[test]
    fn partial_sysfs_attrs_are_null_with_note() {
        let fixture = Fixture::new("iface-partial");
        let root = fixture.paths.sys_net.join("eth2");
        std::fs::create_dir_all(&root).unwrap();
        fixture.write(&root.join("mtu"), "9000");
        // MAC 与 operstate 文件故意不创建。
        let records = vec![iface("eth2", true, false, vec![])];
        let (items, note) = build_interfaces(&records, &fixture.paths.sys_net);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["mtu"], 9000);
        assert!(items[0]["mac"].is_null(), "{}", items[0]);
        assert!(items[0]["operstate"].is_null(), "{}", items[0]);
        let note = note.expect("单个属性缺失也要给 note");
        assert!(note.contains("2 项"), "{note}");
        assert!(note.contains("属性缺失"), "{note}");
    }

    #[test]
    fn missing_sys_net_keeps_interfaces_and_notes_the_gap() {
        let fixture = Fixture::new("iface-nosys");
        std::fs::remove_dir_all(&fixture.paths.sys_net).unwrap();
        let records = vec![iface("lo", true, true, vec![])];
        let (items, note) = build_interfaces(&records, &fixture.paths.sys_net);

        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["loopback"], true);
        assert!(items[0]["mtu"].is_null());
        let note = note.expect("必须说明 /sys/class/net 不可读");
        assert!(note.contains("/sys/class/net"), "{note}");
    }

    #[test]
    fn invalid_interface_names_are_rejected_by_the_whitelist() {
        assert!(valid_iface_name("eth0"));
        assert!(valid_iface_name("eth0:1"));
        assert!(valid_iface_name("br-abc.100"));
        for bad in [
            "",
            ".",
            "..",
            "eth/0",
            "eth 0",
            "eth$0",
            "用户0",
            &"x".repeat(33),
        ] {
            assert!(!valid_iface_name(bad), "{bad} 应被拒绝");
        }
    }

    #[test]
    fn empty_interface_list_is_an_empty_array_not_an_error() {
        let fixture = Fixture::new("iface-empty");
        let (items, note) = build_interfaces(&[], &fixture.paths.sys_net);
        assert!(items.is_empty());
        assert!(note.is_none(), "{note:?}");
    }

    #[test]
    fn production_paths_are_fixed_and_dns_roots_are_etc_run() {
        let paths = NetPaths::system();
        assert_eq!(paths.sys_net, PathBuf::from("/sys/class/net"));
        assert_eq!(paths.route4, PathBuf::from("/proc/net/route"));
        assert_eq!(paths.route6, PathBuf::from("/proc/net/ipv6_route"));
        assert_eq!(paths.tcp, PathBuf::from("/proc/net/tcp"));
        assert_eq!(paths.tcp6, PathBuf::from("/proc/net/tcp6"));
        assert_eq!(paths.udp, PathBuf::from("/proc/net/udp"));
        assert_eq!(paths.udp6, PathBuf::from("/proc/net/udp6"));
        assert_eq!(paths.dns.path, PathBuf::from("/etc/resolv.conf"));
        assert_eq!(
            paths.dns.allowed_roots,
            vec![PathBuf::from("/etc"), PathBuf::from("/run")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn getifaddrs_enumerates_loopback_with_addresses() {
        let records = collect_interfaces().expect("Linux/Unix 上 getifaddrs 应成功");
        assert!(!records.is_empty(), "至少应有 lo");
        let lo = records
            .iter()
            .find(|record| record.name == "lo")
            .expect("必须存在回环接口");
        assert!(lo.loopback, "lo 必须标记 loopback");
        assert!(
            lo.addresses
                .iter()
                .any(|address| address.address == "127.0.0.1"),
            "lo 必须带 127.0.0.1：{:?}",
            lo.addresses
        );
        assert!(
            lo.addresses
                .iter()
                .filter(|address| address.family == "ipv4")
                .all(|address| address.prefix == Some(8)),
            "lo 的 IPv4 前缀应为 /8：{:?}",
            lo.addresses
        );
    }

    // ---------- 路由 ----------

    const ROUTE4: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0
eth0\t0000A8C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0
bad/iface\t00000000\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0
eth0\tZZZZZZZZ\t00000000\t0001\t0\t0\t0\t00000000\t0\t0\t0
";

    #[test]
    fn route4_parses_hex_little_endian_and_default_route() {
        let mut rows = Vec::new();
        let skipped = parse_route4(ROUTE4, &mut rows);
        assert_eq!(skipped, 2, "坏接口名与坏 hex 都要计数");

        assert_eq!(rows.len(), 2);
        let default = &rows[0];
        assert_eq!(default.family, "ipv4");
        assert_eq!(default.target, "0.0.0.0");
        assert_eq!(default.prefix, 0);
        assert_eq!(default.gateway.as_deref(), Some("192.168.1.1"));
        assert_eq!(default.iface.as_deref(), Some("eth0"));
        assert_eq!(default.metric, Some(100));

        let lan = &rows[1];
        assert_eq!(lan.target, "192.168.0.0");
        assert_eq!(lan.prefix, 24);
        assert_eq!(lan.gateway, None, "全零网关是直连，不是 0.0.0.0");
        assert_eq!(lan.metric, Some(0), "metric 0 是已知值，不是 null");
    }

    const ROUTE6: &str = "\
00000000000000000000000000000000 00 00000000000000000000000000000000 00 00000000000000000000000000000000 00000400 00000000 00000001 00000003 eth0
20010DB83B7997720000000000000000 40 00000000000000000000000000000000 00 00000000000000000000000000000000 00000000 00000000 00000001 00000003 eth0
00000000000000000000000000000000 00 00000000000000000000000000000000 00 FE80000000000000CABF4CFFFE8C229B 00000000 00000000 00000001 00000003 eth0
bad line
";

    #[test]
    fn route6_parses_prefix_hex_metric_and_gateway() {
        let mut rows = Vec::new();
        let skipped = parse_route6(ROUTE6, &mut rows);
        assert_eq!(skipped, 1);
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0].family, "ipv6");
        assert_eq!(rows[0].target, "::");
        assert_eq!(rows[0].prefix, 0);
        assert_eq!(rows[0].gateway, None);
        assert_eq!(rows[0].metric, Some(1024));
        assert_eq!(rows[0].iface.as_deref(), Some("eth0"));

        // /proc/net/ipv6_route 的地址是 16 字节网络序 hex。
        assert_eq!(rows[1].target, "2001:db8:3b79:9772::");
        assert_eq!(rows[1].prefix, 0x40);
        assert_eq!(rows[1].metric, Some(0));

        assert_eq!(
            rows[2].gateway.as_deref(),
            Some("fe80::cabf:4cff:fe8c:229b")
        );
    }

    #[test]
    fn route6_cross_checks_with_proc_net_if_inet6_fixture() {
        // /proc/net/if_inet6 同样是 16 字节网络序 hex：地址 ifindex plen scope flags name。
        // 用同一解析器读接口地址，再与路由 /64 前缀、网关交叉核对。
        const IF_INET6: &str = "\
20010DB83B799772123456789ABCDEF0 02 40 20 80 eth0
FE80000000000000CABF4CFFFE8C229B 02 40 20 80 eth0
";
        let lines: Vec<&str> = IF_INET6.lines().collect();
        let linked = parse_ipv6_route_hex(lines[0].split_whitespace().next().unwrap()).unwrap();
        assert_eq!(linked.to_string(), "2001:db8:3b79:9772:1234:5678:9abc:def0");
        let gateway_if = parse_ipv6_route_hex(lines[1].split_whitespace().next().unwrap()).unwrap();
        assert_eq!(gateway_if.to_string(), "fe80::cabf:4cff:fe8c:229b");

        let mut rows = Vec::new();
        parse_route6(ROUTE6, &mut rows);
        let target = rows[1].target.parse::<Ipv6Addr>().unwrap();
        assert_eq!(
            &target.octets()[..8],
            &linked.octets()[..8],
            "/64 路由目标必须与 /proc/net/if_inet6 地址前 64 位一致"
        );
        assert_eq!(rows[2].gateway, Some(gateway_if.to_string()));
    }

    #[test]
    fn routes_missing_files_are_null_with_note() {
        let fixture = Fixture::new("routes-missing");
        let (routes, note) = scan_routes(&fixture.paths).unwrap();
        assert!(routes.is_none());
        let note = note.expect("必须给 note");
        assert!(note.contains("/proc/net/route"), "{note}");
        assert!(note.contains("ipv6_route"), "{note}");
    }

    #[test]
    fn routes_partial_sources_still_return_readable_family() {
        let fixture = Fixture::new("routes-partial");
        fixture.write(&fixture.paths.route4, ROUTE4);
        let (routes, note) = scan_routes(&fixture.paths).unwrap();
        let routes = routes.expect("IPv4 可读就应有数组");
        assert_eq!(routes.len(), 2);
        let note = note.expect("IPv6 不可读必须给 note");
        assert!(note.contains("ipv6_route"), "{note}");
    }

    // ---------- DNS ----------

    const RESOLV: &str = "\
# generated by systemd-resolved
; another comment style

nameserver 1.1.1.1
nameserver 8.8.8.8 # inline comment
nameserver ::1
search example.com corp.example.com
options edns0 trust-ad
";

    #[test]
    fn resolv_conf_ignores_comments_and_parses_three_directives() {
        let config = parse_resolv_conf(RESOLV);
        assert_eq!(config.nameservers, vec!["1.1.1.1", "8.8.8.8", "::1"]);
        assert_eq!(config.search, vec!["example.com", "corp.example.com"]);
        assert_eq!(config.options, vec!["edns0", "trust-ad"]);
        assert!(config.note.is_none(), "{:?}", config.note);
    }

    #[test]
    fn resolv_conf_domain_is_single_value_search_fallback() {
        let config = parse_resolv_conf("domain example.com\n");
        assert_eq!(config.search, vec!["example.com"]);
        assert!(config.note.is_none(), "{:?}", config.note);

        // 没有 search 时，domain 作为 search 回退；前端仍只读 search 字段。
        let config = parse_resolv_conf("domain corp.example.com\nsearch example.com\n");
        assert_eq!(config.search, vec!["example.com"], "后出现的 search 生效");
    }

    #[test]
    fn resolv_conf_search_and_domain_use_glibc_last_wins() {
        // glibc：domain 与 search 互斥，最后出现的指令生效。
        let domain_last = parse_resolv_conf("search a.example b.example\ndomain c.example\n");
        assert_eq!(domain_last.search, vec!["c.example"]);

        let search_last = parse_resolv_conf("domain c.example\nsearch a.example b.example\n");
        assert_eq!(search_last.search, vec!["a.example", "b.example"]);

        // 无效的 domain 也要按“最后一条指令”清掉前面的 search，并计数。
        let invalid = parse_resolv_conf("search a.example\ndomain bad/domain\n");
        assert!(invalid.search.is_empty());
        let note = invalid.note.expect("必须报告无效的 domain");
        assert!(note.contains("无效"), "{note}");
    }

    #[test]
    fn resolv_conf_nameserver_cap_is_eight_and_noted() {
        let mut text = String::new();
        for index in 1..=10 {
            text.push_str(&format!("nameserver 10.0.0.{index}\n"));
        }
        let config = parse_resolv_conf(&text);
        assert_eq!(config.nameservers.len(), 8);
        assert_eq!(config.nameservers[7], "10.0.0.8");
        let note = config.note.expect("超出上限必须给 note");
        assert!(note.contains("nameserver"), "{note}");
        assert!(note.contains("前 8"), "{note}");
    }

    #[test]
    fn resolv_conf_invalid_values_are_skipped_and_counted() {
        let text = "\
nameserver
nameserver 1.1.1.1 2.2.2.2
search bad/domain again/example
options
";
        let config = parse_resolv_conf(text);
        assert_eq!(config.nameservers, vec!["1.1.1.1"]);
        assert!(config.search.is_empty());
        let note = config.note.expect("必须报告跳过");
        assert!(note.contains("无效"), "{note}");
    }

    #[test]
    fn dns_missing_file_is_null_with_note() {
        let fixture = Fixture::new("dns-missing");
        let (dns, note) = read_dns(&fixture.paths.dns).unwrap();
        assert!(dns.is_none());
        let note = note.expect("必须给 note");
        assert!(note.contains("/etc/resolv.conf"), "{note}");
    }

    #[test]
    fn dns_file_is_truncated_at_64_kib_with_note() {
        let fixture = Fixture::new("dns-cap");
        let mut text = String::from("nameserver 1.1.1.1\n#");
        text.push_str(&"x".repeat(MAX_DNS_BYTES));
        fixture.write(&fixture.paths.dns.path, &text);
        let (dns, note) = read_dns(&fixture.paths.dns).unwrap();
        let dns = dns.expect("可读文件应返回对象");
        assert_eq!(dns["nameservers"][0], "1.1.1.1");
        assert!(note.is_none());
        let dns_note = dns["note"].as_str().expect("必须给出截断 note");
        assert!(dns_note.contains("64 KiB"), "{dns_note}");
    }

    #[cfg(unix)]
    #[test]
    fn dns_symlink_outside_allowed_root_is_rejected() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new("dns-escape");
        let outside = fixture.dir.join("outside-resolv.conf");
        fixture.write(&outside, "nameserver 6.6.6.6\n");
        let link = fixture.paths.dns.path.clone();
        symlink(&outside, &link).unwrap();

        let (dns, note) = read_dns(&fixture.paths.dns).unwrap();
        assert!(dns.is_none(), "越界软链不能被读取");
        let note = note.expect("必须说明拒绝原因");
        assert!(note.contains("允许目录"), "{note}");
        assert!(!note.contains("6.6.6.6"), "note 不能回显越界内容");
    }

    #[cfg(unix)]
    #[test]
    fn dns_symlink_inside_allowed_root_is_read() {
        use std::os::unix::fs::symlink;
        let fixture = Fixture::new("dns-inside");
        let real = fixture.paths.dns.path.with_file_name("real-resolv.conf");
        fixture.write(&real, "nameserver 9.9.9.9\nsearch internal.example\n");
        symlink(&real, &fixture.paths.dns.path).unwrap();

        let (dns, note) = read_dns(&fixture.paths.dns).unwrap();
        assert!(note.is_none());
        let dns = dns.expect("允许目录内的软链应读取");
        assert_eq!(dns["nameservers"][0], "9.9.9.9");
        assert_eq!(dns["search"][0], "internal.example");
    }

    // ---------- 监听端口 ----------

    const TCP: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1000 1 0 100 0 0 10 0
   1: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1001 1 0 100 0 0 10 0
   2: 0501A8C0:1F90 0A01A8C0:0050 01 00000000:00000000 00:00000000 00000000     0        0 1002 1 0 100 0 0 10 0
   3: broken
";

    const TCP6: &str = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000001000000:0050 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 2000 1 0 100 0 0 10 0
   1: 00000000000000000000000000000000:0016 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 2001 1 0 100 0 0 10 0
";

    const UDP: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops
   0: 00000000:0035 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 3000 2 0 0
   1: 0100007F:0035 00000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 3001 2 0 0
   2: 0501A8C0:0044 0A01A8C0:0035 01 00000000:00000000 00:00000000 00000000     0        0 3002 2 0 0
   3: nope
";

    const UDP6: &str = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode ref pointer drops
   0: 00000000000000000000000001000000:0035 00000000000000000000000000000000:0000 07 00000000:00000000 00:00000000 00000000     0        0 4000 2 0 0
";

    #[test]
    fn tcp_and_tcp6_listen_rows_decode_without_reversing_ipv4() {
        let lines: Vec<&str> = TCP.lines().collect();
        match classify_socket_line(lines[1], SocketProto::Tcp) {
            SocketLine::Listening(address, port, state) => {
                assert_eq!(address, "127.0.0.1");
                assert_eq!(port, 53);
                assert_eq!(state, "LISTEN");
                assert_ne!(address, "1.0.0.127", "小端 hex 不能被反向解析");
            }
            other => panic!("应为 LISTEN，得到 {other:?}"),
        }
        match classify_socket_line(lines[2], SocketProto::Tcp) {
            SocketLine::Listening(address, port, _) => {
                assert_eq!(address, "0.0.0.0");
                assert_eq!(port, 22);
            }
            other => panic!("应为 LISTEN，得到 {other:?}"),
        }
        assert!(
            matches!(
                classify_socket_line(lines[3], SocketProto::Tcp),
                SocketLine::NotListening
            ),
            "ESTABLISHED 不能进入监听列表"
        );
        assert!(
            matches!(
                classify_socket_line(lines[4], SocketProto::Tcp),
                SocketLine::Invalid
            ),
            "坏行必须计入 skipped"
        );

        let lines: Vec<&str> = TCP6.lines().collect();
        match classify_socket_line(lines[1], SocketProto::Tcp6) {
            SocketLine::Listening(address, port, state) => {
                assert_eq!(address, "::1");
                assert_eq!(port, 80);
                assert_eq!(state, "LISTEN");
            }
            other => panic!("应为 IPv6 LISTEN，得到 {other:?}"),
        }
        match classify_socket_line(lines[2], SocketProto::Tcp6) {
            SocketLine::Listening(address, port, _) => {
                assert_eq!(address, "::");
                assert_eq!(port, 22);
            }
            other => panic!("应为 IPv6 LISTEN，得到 {other:?}"),
        }
    }

    #[test]
    fn udp_unconn_is_07_and_connected_udp_is_not_a_listener() {
        let lines: Vec<&str> = UDP.lines().collect();
        match classify_socket_line(lines[1], SocketProto::Udp) {
            SocketLine::Listening(address, port, state) => {
                assert_eq!(address, "0.0.0.0");
                assert_eq!(port, 53);
                assert_eq!(state, "UNCONN");
            }
            other => panic!("应为 UNCONN，得到 {other:?}"),
        }
        match classify_socket_line(lines[2], SocketProto::Udp) {
            SocketLine::Listening(address, _, state) => {
                assert_eq!(address, "127.0.0.1");
                assert_eq!(state, "UNCONN");
            }
            other => panic!("应为 UNCONN，得到 {other:?}"),
        }
        assert!(
            matches!(
                classify_socket_line(lines[3], SocketProto::Udp),
                SocketLine::NotListening
            ),
            "已连接的 UDP（01）不是监听端点"
        );
        assert!(matches!(
            classify_socket_line(lines[4], SocketProto::Udp),
            SocketLine::Invalid
        ));

        let lines: Vec<&str> = UDP6.lines().collect();
        match classify_socket_line(lines[1], SocketProto::Udp6) {
            SocketLine::Listening(address, port, state) => {
                assert_eq!(address, "::1");
                assert_eq!(port, 53);
                assert_eq!(state, "UNCONN");
            }
            other => panic!("应为 IPv6 UNCONN，得到 {other:?}"),
        }
    }

    #[test]
    fn sockets_cap_at_2000_and_mark_truncated() {
        let fixture = Fixture::new("sock-cap");
        let mut text = String::from(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n",
        );
        for index in 0..=MAX_SOCKETS {
            text.push_str(&format!(
                "   {index}: 0100007F:{:04X} 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 1\n",
                1000 + (index % 5000)
            ));
        }
        fixture.write(&fixture.paths.tcp, &text);
        // UDP 文件存在，但 TCP 已达上限后不应再读。
        fixture.write(&fixture.paths.udp, UDP);

        let (sockets, _) = scan_sockets(&fixture.paths).unwrap();
        let sockets = sockets.expect("至少 TCP 可读");
        assert_eq!(sockets["returned"], MAX_SOCKETS);
        assert_eq!(sockets["limit"], MAX_SOCKETS);
        assert_eq!(sockets["truncated"], true);
        assert_eq!(sockets["items"].as_array().unwrap().len(), MAX_SOCKETS);
        assert_eq!(sockets["skipped_lines"], 0);
        assert!(
            sockets.get("note").is_none(),
            "截断由 truncated 字段表达，不需要重复 note：{sockets}"
        );
    }

    #[test]
    fn sockets_missing_files_are_null_with_note() {
        let fixture = Fixture::new("sock-missing");
        let (sockets, note) = scan_sockets(&fixture.paths).unwrap();
        assert!(sockets.is_none());
        let note = note.expect("必须给 note");
        assert!(note.contains("tcp"), "{note}");
        assert!(note.contains("udp6"), "{note}");
    }

    #[test]
    fn sockets_partial_sources_report_unavailable_families() {
        let fixture = Fixture::new("sock-partial");
        fixture.write(&fixture.paths.tcp, TCP);
        fixture.write(&fixture.paths.udp, UDP);
        let (sockets, top_note) = scan_sockets(&fixture.paths).unwrap();
        let sockets = sockets.expect("TCP/UDP 可读就应有对象");
        assert!(
            top_note.is_none(),
            "部分缺失的说明在 sockets.note 里：{top_note:?}"
        );
        assert_eq!(sockets["returned"], 4);
        assert_eq!(sockets["skipped_lines"], 2);
        let note = sockets["note"].as_str().expect("缺两块必须给 note");
        assert!(note.contains("tcp6"), "{note}");
        assert!(note.contains("udp6"), "{note}");
        assert!(note.contains("只展示可读部分"), "{note}");

        let items = sockets["items"].as_array().unwrap();
        // 按端口升序：22, 53, 53, 53。
        assert_eq!(items[0]["port"], 22);
        assert_eq!(items[0]["state"], "LISTEN");
        assert!(items.iter().any(|item| item["state"] == "UNCONN"));
        let serialized = serde_json::to_string(&sockets).unwrap();
        for forbidden in ["uid", "inode", "pid", "process", "remote"] {
            assert!(
                !serialized.contains(&format!("\"{forbidden}\"")),
                "响应不能包含 {forbidden}：{serialized}"
            );
        }
    }

    // ---------- 快照与 HTTP 边界 ----------

    #[test]
    fn snapshot_degrades_each_block_independently() {
        let fixture = Fixture::new("snapshot-degrade");
        let value = snapshot(&fixture.paths).unwrap();
        let notes = value["notes"].as_object().unwrap();
        // 路由 / DNS / 监听端口都缺失；接口来自真实 getifaddrs。
        assert!(value["routes"].is_null());
        assert!(value["dns"].is_null());
        assert!(value["sockets"].is_null());
        assert!(notes.get("routes").is_some());
        assert!(notes.get("dns").is_some());
        assert!(notes.get("sockets").is_some());
    }

    #[test]
    fn upstream_failure_is_generic_and_hides_paths_and_stderr() {
        let err = NetworkError::upstream_failure();
        assert_eq!(err.status, StatusCode::BAD_GATEWAY);
        assert!(!err.message.contains("/proc"));
        assert!(!err.message.contains("stderr"));
        assert!(err.hint.as_deref().unwrap_or("").contains("日志"));
    }

    async fn login_cookie(app: &axum::Router) -> String {
        let body = json!({ "username": "admin", "password": "Admin-12345" });
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/auth/login")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        resp.headers()
            .get("set-cookie")
            .and_then(|value| value.to_str().ok())
            .expect("登录响应必须带 Set-Cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn network_route_requires_login() {
        let app = crate::build_router(state("network-auth", Arc::new(MockRunner::new())));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/network")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn network_route_is_get_only_with_no_write_paths() {
        let app = crate::build_router(state("network-405", Arc::new(MockRunner::new())));
        let cookie = login_cookie(&app).await;

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/network")
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} /api/network 不该存在"
            );
        }

        for uri in [
            "/api/network/routes",
            "/api/network/interfaces",
            "/api/network/interfaces/eth0",
            "/api/network/interfaces/eth0/down",
            "/api/network/sockets",
            "/api/network/sockets/22",
            "/api/network/dns",
            "/api/network/restart",
            "/api/network/flush",
        ] {
            for method in ["POST", "PUT", "DELETE", "PATCH"] {
                let resp = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(uri)
                            .header("cookie", &cookie)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::NOT_FOUND,
                    "{method} {uri} 不该存在"
                );
            }
        }
    }

    #[tokio::test]
    async fn network_route_returns_shape_and_ignores_query_parameters() {
        let runner = Arc::new(MockRunner::new());
        let app = crate::build_router(state("network-shape", runner.clone()));
        let cookie = login_cookie(&app).await;

        for uri in ["/api/network", "/api/network?sort=port&filter=tcp&q=eth0"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(uri)
                        .header("cookie", &cookie)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK, "{uri}");
            let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            for key in ["interfaces", "routes", "dns", "sockets", "notes"] {
                assert!(body.get(key).is_some(), "缺少 {key}：{body}");
            }
            assert!(body["notes"].is_object(), "{body}");
            assert!(
                body["interfaces"].is_array() || body["interfaces"].is_null(),
                "{body}"
            );
            assert!(
                body["routes"].is_array() || body["routes"].is_null(),
                "{body}"
            );
            assert!(body["dns"].is_object() || body["dns"].is_null(), "{body}");
            assert!(
                body["sockets"].is_object() || body["sockets"].is_null(),
                "{body}"
            );
            if let Some(sockets) = body["sockets"].as_object() {
                assert!(sockets["items"].is_array(), "{body}");
                assert!(sockets["returned"].is_u64());
                assert!(sockets["truncated"].is_boolean());
                for item in sockets["items"].as_array().unwrap() {
                    for forbidden in ["uid", "inode", "pid", "process", "remote_address"] {
                        assert!(
                            item.get(forbidden).is_none(),
                            "监听端口不能包含 {forbidden}：{item}"
                        );
                    }
                }
            }
        }

        assert!(
            runner.calls().is_empty(),
            "网络页不能调用任何子进程：{:?}",
            runner.calls()
        );
    }
}
