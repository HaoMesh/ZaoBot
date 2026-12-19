//! 系统更新 / 需重启的只读探测（C29-01）。
//!
//! ```text
//! GET /api/system/updates[?refresh=1] → { available, note, checked_at, boot_id,
//!   container, reboot, lists, packages }
//! ```
//!
//! **只读**：唯一会执行的命令是固定 argv 的模拟 `apt-get -s dist-upgrade`，
//! 环境固定 `LC_ALL=C` / `LANG=C` / `DEBIAN_FRONTEND=noninteractive`，30 秒超时、
//! 512 KiB 输出上限。绝不执行 `apt-get update`、真 `upgrade`、`install`、
//! `remove`、`autoremove`，不写 apt / dpkg 数据库，不重启。
//!
//! 所有文件读取都落在任务书给定的固定路径下：`/run/reboot-required`、
//! `/var/lib/apt/lists` 与 `/proc/sys/kernel/random/boot_id`。测试传临时目录，
//! 生产传 `/`。stderr 只进日志，响应里不出现完整命令输出或宿主路径。
//!
//! 降级一律是 HTTP 200 + `available=false` + `note`：容器、没有 apt-get、
//! 超时、输出无法解析。apt 列表为空或陈旧时必须如实标出，不能伪装成 0 个更新。

use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use zaobot_tools::{CmdSpec, CommandRunner, ToolError};

/// 模拟命令超时。apt-get -s 正常在秒级返回，30 秒是任务书硬线。
const APT_TIMEOUT: Duration = Duration::from_secs(30);
/// stdout / stderr 各自上限。
const MAX_OUTPUT: usize = 512 * 1024;
/// 响应里最多列出的包条目数。
const ITEMS_LIMIT: usize = 50;
/// 成功结果缓存 30 分钟，以 checked_at 为起点。
const SUCCESS_TTL_SECS: i64 = 1800;
/// 失败结果缓存 60 秒，避免失败重试风暴。
const ERROR_TTL_SECS: i64 = 60;
/// 强制刷新（`refresh=1`）的最小间隔：apt/dnf 探测是重量级子进程，
/// 无论前端怎么点，最多每 120 秒真正跑一次；窗口内直接复用缓存。
const REFRESH_MIN_INTERVAL_SECS: i64 = 120;
/// 更新探测的调度优先级：`apt-get -s dist-upgrade` 在包多的机器上要跑
/// 1~5 秒，`nice 19` 让它永远不跟业务进程抢 CPU。
const UPDATE_PROBE_NICE: i32 = 19;
/// apt lists 超过 48 小时视为陈旧。
const LISTS_STALE_AFTER_SECS: i64 = 48 * 3600;
/// `.pkgs` 最多读取 64 KiB。
const PKGS_MAX_BYTES: u64 = 64 * 1024;
/// 重启触发包最多列 50 个。
const REBOOT_PKGS_LIMIT: usize = 50;

const CONTAINER_NOTE: &str = "面板运行在容器中，容器包状态不能代表宿主；已跳过系统更新检查。";
const APT_UNAVAILABLE_NOTE: &str =
    "apt-get 不可用（可能是非 Debian/Ubuntu 系统或未安装 apt），无法检查系统更新。";
const APT_FAILED_NOTE: &str = "apt 模拟检查失败或超时，无法检查系统更新。";
const APT_UNPARSABLE_NOTE: &str = "apt 模拟输出无法解析，无法检查系统更新。";
const DNF_UNAVAILABLE_NOTE: &str =
    "dnf 不可用（可能未安装 dnf 或系统不受支持），无法检查系统更新。";
const DNF_FAILED_NOTE: &str =
    "dnf 只读检查失败或超时（本地缓存可能未初始化，可先执行 dnf makecache）。";
const REBOOT_MISSING_NOTE: &str = "未检测到重启标记";
const DNF_REBOOT_MISSING_NOTE: &str = "未检测到需要重启（needs-restarting）";
const DNF_REBOOT_NO_TOOL_NOTE: &str = "未安装 needs-restarting（dnf-utils），无法确认是否需要重启";
const PHASED_HEADER: &str = "The following upgrades have been deferred due to phasing:";
const KEPT_BACK_HEADER: &str = "The following packages have been kept back:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateManager {
    Apt,
    Dnf,
}

impl UpdateManager {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Dnf => "dnf",
        }
    }
}

/// 根据根目录下 `/etc/os-release` 与缓存目录判断包管理器，不执行额外探测命令。
pub fn detect_update_manager(root: &Path) -> UpdateManager {
    if let Ok(os_release) = std::fs::read_to_string(root.join("etc/os-release"))
        && zaobot_discover::system::parse_distro_family(&os_release) == "rhel"
    {
        return UpdateManager::Dnf;
    }
    if !root.join("var/lib/apt/lists").exists() && root.join("var/cache/dnf").exists() {
        return UpdateManager::Dnf;
    }
    UpdateManager::Apt
}

// ---------- 纯解析结果 ----------

/// 一条 `Inst` 行。`from` 为 `None` 表示新装包，不计入可升级数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AptItem {
    pub name: String,
    pub from: Option<String>,
    pub to: String,
    pub security: bool,
    pub phased: bool,
}

/// `apt-get -s dist-upgrade` 的解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AptSummary {
    pub upgradable: u64,
    pub security: u64,
    pub security_known: bool,
    pub new_installs: u64,
    pub removals: u64,
    pub not_upgraded: Option<u64>,
    pub kept_back: Vec<String>,
    pub phased: Vec<String>,
    pub items: Vec<AptItem>,
    pub items_truncated: bool,
    /// 是否读到 summary 行。没有 summary 但有 Inst 行时仍可回退计数。
    pub summary_seen: bool,
}

impl AptSummary {
    /// 输出是否足够让探针给出「可用」的结果。空输出、乱码、只有
    /// “Reading package lists...” 都没有任何可确认内容。
    pub fn usable(&self) -> bool {
        self.summary_seen || !self.items.is_empty() || self.removals > 0
    }
}

/// `/run/reboot-required` 的只读状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebootState {
    pub required: bool,
    pub packages: Vec<String>,
    pub note: Option<String>,
}

/// apt lists 的新鲜度。`updated_at` / `age_secs` 缺失表示无法判断。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListsState {
    pub updated_at: Option<i64>,
    pub age_secs: Option<u64>,
    pub stale: bool,
    pub empty: bool,
}

// ---------- 纯解析函数 ----------

/// origin / suite 是否代表安全仓库。只认带 `-security` 的标记，
/// `Debian-Security` 与 `Ubuntu-Security` 都包含它；Google、cloudflare 等
/// 第三方源不会因为名字里有 stable 就被算成安全更新。
pub fn parse_origin_is_security(origin: &str) -> bool {
    origin.trim().to_ascii_lowercase().contains("-security")
}

#[derive(Debug)]
struct RawInst {
    name: String,
    from: Option<String>,
    to: String,
    origin: Option<String>,
}

/// 解析一行 `Inst`。两种形态：
/// `Inst name [old] (new origin [arch])` 与 `Inst name (new origin [arch])`。
fn parse_inst_line(line: &str) -> Option<RawInst> {
    let rest = line.trim_start().strip_prefix("Inst ")?;
    let rest = rest.trim_start();
    let name_end = rest.find(char::is_whitespace)?;
    let name = rest[..name_end].to_string();
    if name.is_empty() {
        return None;
    }
    let mut tail = rest[name_end..].trim_start();

    let mut from = None;
    if let Some(after_open) = tail.strip_prefix('[') {
        let end = after_open.find(']')?;
        let old = after_open[..end].trim();
        if !old.is_empty() {
            from = Some(old.to_string());
        }
        tail = after_open[end + 1..].trim_start();
    }

    let after_open = tail.strip_prefix('(')?;
    let end = after_open.rfind(')')?;
    let inner = &after_open[..end];
    let mut tokens = inner.split_whitespace();
    let to = tokens.next()?.to_string();
    // 第二个 token 是 origin/suite。缺省或直接是 `[arch]` 都表示无法判断来源。
    let origin = tokens
        .next()
        .filter(|token| !token.starts_with('['))
        .map(str::to_string);

    Some(RawInst {
        name,
        from,
        to,
        origin,
    })
}

#[derive(Debug, Clone, Copy)]
struct SummaryCounts {
    upgraded: u64,
    newly: u64,
    removed: u64,
    not_upgraded: u64,
}

/// 解析 `N upgraded, M newly installed, K to remove and J not upgraded`。
fn parse_summary_line(line: &str) -> Option<SummaryCounts> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < 10
        || !tokens[1].starts_with("upgraded")
        || tokens[3] != "newly"
        || !tokens[4].starts_with("installed")
        || tokens[6] != "to"
        || !tokens[7].starts_with("remove")
        || tokens[8] != "and"
    {
        return None;
    }
    Some(SummaryCounts {
        upgraded: tokens[0].parse().ok()?,
        newly: tokens[2].parse().ok()?,
        removed: tokens[5].parse().ok()?,
        not_upgraded: tokens.get(9).and_then(|v| v.parse().ok()).unwrap_or(0),
    })
}

/// 取 header 后面的缩进包名列表。遇到空行或非缩进行就结束，
/// 因此不会把后面的 summary / 另一个分支的列表吞进来。
fn section_names(lines: &[&str], header: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim() != header {
            continue;
        }
        for next in &lines[i + 1..] {
            if next.trim().is_empty() || (!next.starts_with(' ') && !next.starts_with('\t')) {
                break;
            }
            for token in next.split_whitespace() {
                let name = token.trim_matches(|c| c == ',' || c == ';');
                if !name.is_empty() && !names.iter().any(|seen| seen == name) {
                    names.push(name.to_string());
                }
            }
        }
    }
    names
}

/// 纯解析 `apt-get -s dist-upgrade` 的 stdout。
///
/// 计数以 summary 行为准；summary 缺失时回退到 Inst / Remv 行。
/// phased 与 kept back 段里的包从 upgradable / security 中排除，但保留在
/// 各自数组和 items（`phased` 标记）里。任一条 Inst 行的 origin 无法解析时
/// `security_known=false`——宁可显示不可用，也不猜安全更新数。
pub fn parse_apt_simulation(stdout: &str) -> AptSummary {
    let lines: Vec<&str> = stdout.lines().collect();
    let phased = section_names(&lines, PHASED_HEADER);
    let kept_back = section_names(&lines, KEPT_BACK_HEADER);
    let phased_set: HashSet<&str> = phased.iter().map(String::as_str).collect();
    let kept_set: HashSet<&str> = kept_back.iter().map(String::as_str).collect();

    let mut items: Vec<AptItem> = Vec::new();
    let mut removals_parsed = 0u64;
    let mut summary: Option<SummaryCounts> = None;
    let mut origin_unknown = false;

    for line in &lines {
        if let Some(counts) = parse_summary_line(line) {
            summary = Some(counts);
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.starts_with("Inst ") {
            match parse_inst_line(line) {
                Some(inst) => {
                    let security = inst.origin.as_deref().is_some_and(parse_origin_is_security);
                    if inst.origin.as_deref().is_none_or(str::is_empty) {
                        origin_unknown = true;
                    }
                    let phased = phased_set.contains(inst.name.as_str());
                    items.push(AptItem {
                        name: inst.name,
                        from: inst.from,
                        to: inst.to,
                        security,
                        phased,
                    });
                }
                // 形态不认识时保守处理：不计数，但安全数不再声称已知。
                None => origin_unknown = true,
            }
        } else if trimmed.starts_with("Remv ") {
            removals_parsed += 1;
        }
    }

    let excluded_upgrades: HashSet<&str> = items
        .iter()
        .filter(|item| {
            item.from.is_some()
                && (phased_set.contains(item.name.as_str())
                    || kept_set.contains(item.name.as_str()))
        })
        .map(|item| item.name.as_str())
        .collect();
    let inst_upgradable = items
        .iter()
        .filter(|item| item.from.is_some() && !excluded_upgrades.contains(item.name.as_str()))
        .count() as u64;
    let inst_new = items.iter().filter(|item| item.from.is_none()).count() as u64;

    let upgradable = summary.map_or(inst_upgradable, |counts| {
        counts
            .upgraded
            .saturating_sub(excluded_upgrades.len() as u64)
    });
    let new_installs = summary.map_or(inst_new, |counts| counts.newly);
    let removals = summary.map_or(removals_parsed, |counts| counts.removed);
    let security = items
        .iter()
        .filter(|item| {
            item.security
                && !phased_set.contains(item.name.as_str())
                && !kept_set.contains(item.name.as_str())
        })
        .count() as u64;
    let items_truncated = items.len() > ITEMS_LIMIT;
    items.truncate(ITEMS_LIMIT);

    AptSummary {
        upgradable,
        security,
        security_known: !origin_unknown,
        new_installs,
        removals,
        not_upgraded: summary.map(|counts| counts.not_upgraded),
        kept_back,
        phased,
        items,
        items_truncated,
        summary_seen: summary.is_some(),
    }
}

/// 只读重启标记：`<root>/run/reboot-required`，回退 `<root>/var/run/...`。
/// 符号链接不作为标记。标记存在只说明「建议重启」，不解释成系统一定需要重启。
pub fn parse_reboot_marker(root: &Path) -> RebootState {
    let candidates = [
        root.join("run/reboot-required"),
        root.join("var/run/reboot-required"),
    ];
    let mut unreadable = false;
    for path in &candidates {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => continue,
            Ok(meta) if meta.is_file() => return reboot_from_marker(path),
            // 目录等其它类型不是任务书定义的标记。
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => unreadable = true,
        }
    }
    if unreadable {
        RebootState {
            required: false,
            packages: Vec::new(),
            note: Some("无法读取重启标记，无法确认是否需要重启".to_string()),
        }
    } else {
        RebootState {
            required: false,
            packages: Vec::new(),
            note: Some(REBOOT_MISSING_NOTE.to_string()),
        }
    }
}

fn reboot_from_marker(marker: &Path) -> RebootState {
    let mut pkgs_path = marker.to_path_buf();
    pkgs_path.as_mut_os_string().push(".pkgs");

    let mut note = None;
    let mut packages = Vec::new();

    match std::fs::symlink_metadata(&pkgs_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            note = Some("重启标记存在，但触发包清单是符号链接，已忽略".to_string());
        }
        Ok(meta) if !meta.is_file() => {
            note = Some("重启标记存在，但触发包清单不是普通文件".to_string());
        }
        Ok(_) => match read_bounded(&pkgs_path, PKGS_MAX_BYTES) {
            Ok(raw) => {
                let mut all: Vec<String> = String::from_utf8_lossy(&raw)
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect();
                if all.len() > REBOOT_PKGS_LIMIT {
                    all.truncate(REBOOT_PKGS_LIMIT);
                    note = Some(format!("触发包超过 {REBOOT_PKGS_LIMIT} 个，已截断"));
                }
                if all.is_empty() {
                    note = Some("重启标记存在，但触发包清单为空".to_string());
                }
                packages = all;
            }
            Err(_) => {
                note = Some("重启标记存在，但触发包清单不可读".to_string());
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            note = Some("重启标记存在，但未找到触发包清单".to_string());
        }
        Err(_) => {
            note = Some("重启标记存在，但触发包清单不可读".to_string());
        }
    }

    RebootState {
        required: true,
        packages,
        note,
    }
}

fn read_bounded(path: &Path, max: u64) -> std::io::Result<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let mut buf = Vec::new();
    file.take(max).read_to_end(&mut buf)?;
    Ok(buf)
}

/// 只读 apt lists 状态。
///
/// `updated_at` 优先取 periodic/update-success-stamp 的 mtime，缺失时回退
/// lists 目录 mtime。`empty` 是 lists 下没有任何 `*Packages*` 普通文件；
/// `stale = empty || updated_at 缺失 || age > 48h`。这里只读元数据，
/// 绝不 `apt-get update`，也不写 stamp。
pub fn apt_lists_state(root: &Path, now: i64) -> ListsState {
    let lists_dir = root.join("var/lib/apt/lists");
    let empty = std::fs::read_dir(&lists_dir)
        .map(|entries| {
            !entries.flatten().any(|entry| {
                entry.file_name().to_string_lossy().contains("Packages")
                    && entry
                        .file_type()
                        .map(|kind| !kind.is_dir())
                        .unwrap_or(false)
            })
        })
        .unwrap_or(true);

    let stamp = root.join("var/lib/apt/periodic/update-success-stamp");
    let updated_at = mtime_secs(&stamp).or_else(|| mtime_secs(&lists_dir));
    let age_secs = updated_at.map(|at| now.saturating_sub(at).max(0) as u64);
    let stale = empty
        || updated_at.is_none()
        || age_secs.is_some_and(|age| age > LISTS_STALE_AFTER_SECS as u64);

    ListsState {
        updated_at,
        age_secs,
        stale,
        empty,
    }
}

fn mtime_secs(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    match modified.duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_secs()).ok(),
        // 未来时间（时钟偏差）保留为负值；age 计算会夹到 0。
        Err(err) => i64::try_from(err.duration().as_secs())
            .ok()
            .map(|secs| -secs),
    }
}

/// 只读 dnf 缓存状态：检查 `/var/cache/dnf` 下的缓存文件与最新 mtime。
///
/// 绝不执行 `dnf makecache` 或修改缓存目录；缓存为空或超过 48 小时标为 `stale=true`。
pub fn dnf_cache_state(root: &Path, now: i64) -> ListsState {
    let cache_dir = root.join("var/cache/dnf");
    let mut latest: Option<i64> = None;
    let mut has_metadata = false;

    if let Ok(entries) = std::fs::read_dir(&cache_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let path = entry.path();
            if name.ends_with(".solv")
                || name.ends_with(".solvx")
                || name.ends_with("repomd.xml")
                || name == "packages.db"
                || name == "expired_repos.json"
            {
                has_metadata = true;
                if let Some(m) = mtime_secs(&path) {
                    latest = Some(latest.map_or(m, |cur| cur.max(m)));
                }
                continue;
            }
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                let repomd = path.join("repodata/repomd.xml");
                if repomd.is_file() {
                    has_metadata = true;
                    if let Some(m) = mtime_secs(&repomd) {
                        latest = Some(latest.map_or(m, |cur| cur.max(m)));
                    }
                }
            }
        }
    }

    let updated_at = latest.or_else(|| mtime_secs(&cache_dir));
    let empty = !has_metadata;
    let age_secs = updated_at.map(|at| now.saturating_sub(at).max(0) as u64);
    let stale = empty
        || updated_at.is_none()
        || age_secs.is_some_and(|age| age > LISTS_STALE_AFTER_SECS as u64);

    ListsState {
        updated_at,
        age_secs,
        stale,
        empty,
    }
}

/// 从 `dnf -q -C updateinfo list --updates --security` 输出里提取安全更新包名集合。
///
/// 典型行：`RHSA-2025:1234 Important/Sec. openssl-1:3.0.7-28.el9_4.x86_64`
/// 也可能是 `RLSA-2025:0100 Moderate/Sec. kernel-core-5.14.0-427.el9.x86_64`
/// 包名取 NEVRA 去掉最后两段 `-<ver>-<rel>` 后的名称部分。
pub fn parse_dnf_security_packages(stdout: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with("Last metadata")
            || trimmed.starts_with("Updating ")
            || trimmed.starts_with("Security:")
        {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        let nevra = cols[cols.len() - 1];
        if let Some(pkg) = strip_rpm_nevra_name(nevra) {
            names.insert(pkg);
        }
    }
    names
}

/// 把 `foo-bar-1.2.3-4.el9.x86_64` 拆成 `foo-bar`。
fn strip_rpm_nevra_name(nevra: &str) -> Option<String> {
    let without_arch = match nevra.rsplit_once('.') {
        Some((head, "x86_64" | "noarch" | "aarch64" | "i686" | "ppc64le" | "s390x" | "src")) => {
            head
        }
        _ => nevra,
    };
    // RPM 命名固定为 <name>-<version>-<release>，从右找两个 '-'
    let (name_ver, _rel) = without_arch.rsplit_once('-')?;
    let (name, _ver) = name_ver.rsplit_once('-')?;
    let clean = name.trim();
    (!clean.is_empty()).then(|| clean.to_string())
}

/// 纯解析 `dnf -q -C check-update` 的 stdout。
///
/// 典型行：`openssl.x86_64        1:3.0.7-28.el9_4        baseos`
/// 遇到 `Obsoleting Packages` / `Security:` 等尾部段时停止收集升级条目。
pub fn parse_dnf_check_update(stdout: &str, security_pkgs: Option<&HashSet<String>>) -> AptSummary {
    let mut items: Vec<AptItem> = Vec::new();
    let mut total_upgradable = 0u64;
    let mut total_security = 0u64;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with("Obsoleting Packages")
            || trimmed.starts_with("Security:")
            || trimmed.starts_with("Last metadata")
            || trimmed.starts_with("Updating ")
            || trimmed.starts_with("Waiting ")
            || trimmed.starts_with("Error:")
        {
            if trimmed.starts_with("Obsoleting Packages") {
                break;
            }
            continue;
        }
        // 续行（长包名换行）跳过，避免把版本/仓库误当新包
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if cols.len() < 3 {
            continue;
        }
        let raw_name = cols[0];
        let Some((pkg_name, _arch)) = raw_name.rsplit_once('.') else {
            continue;
        };
        if pkg_name.is_empty() {
            continue;
        }
        let version = cols[1].to_string();
        let security = security_pkgs.is_some_and(|set| set.contains(pkg_name));
        total_upgradable += 1;
        if security {
            total_security += 1;
        }
        items.push(AptItem {
            name: pkg_name.to_string(),
            from: None,
            to: version,
            security,
            phased: false,
        });
    }

    let items_truncated = items.len() > ITEMS_LIMIT;
    items.truncate(ITEMS_LIMIT);

    AptSummary {
        upgradable: total_upgradable,
        security: total_security,
        security_known: security_pkgs.is_some(),
        new_installs: 0,
        removals: 0,
        not_upgraded: Some(0),
        kept_back: Vec::new(),
        phased: Vec::new(),
        items,
        items_truncated,
        summary_seen: true,
    }
}

/// RHEL 重启探测：先看 `/run/reboot-required`（极少数自定义脚本会写），
/// 否则执行只读 `needs-restarting -r`（退出码 1 = 需要重启，0 = 不需要）。
async fn probe_dnf_reboot(runner: &Arc<dyn CommandRunner>, root: &Path) -> RebootState {
    let marker = parse_reboot_marker(root);
    if marker.required {
        return marker;
    }
    let spec = CmdSpec::new("needs-restarting")
        .args(["-r"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .timeout(Duration::from_secs(15))
        .max_output(64 * 1024);
    match runner.exec(spec).await {
        Ok(out) if out.code == 0 => RebootState {
            required: false,
            packages: Vec::new(),
            note: Some(DNF_REBOOT_MISSING_NOTE.to_string()),
        },
        Ok(out) if out.code == 1 => {
            let mut pkgs = Vec::new();
            for line in out.stdout.lines() {
                let t = line.trim();
                if let Some(pkg) = t.strip_prefix("-> ") {
                    let clean = pkg.trim();
                    if !clean.is_empty() && pkgs.len() < REBOOT_PKGS_LIMIT {
                        pkgs.push(clean.to_string());
                    }
                }
            }
            RebootState {
                required: true,
                packages: pkgs,
                note: Some("needs-restarting 报告核心包已更新，建议重启系统".to_string()),
            }
        }
        Err(ToolError::Unavailable(_)) => RebootState {
            required: false,
            packages: Vec::new(),
            note: Some(DNF_REBOOT_NO_TOOL_NOTE.to_string()),
        },
        _ => RebootState {
            required: false,
            packages: Vec::new(),
            note: Some("无法通过 needs-restarting 确认重启状态".to_string()),
        },
    }
}

async fn probe_dnf_updates_at(
    runner: &Arc<dyn CommandRunner>,
    root: &Path,
    checked_at: i64,
    boot_id: Option<String>,
) -> Value {
    let reboot = probe_dnf_reboot(runner, root).await;
    let lists = dnf_cache_state(root, checked_at);

    let check_spec = CmdSpec::new("dnf")
        .args(["-q", "-C", "check-update"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .timeout(APT_TIMEOUT)
        .max_output(MAX_OUTPUT)
        .nice(UPDATE_PROBE_NICE);

    let output = match runner.exec(check_spec).await {
        Ok(out) => out,
        Err(err) => {
            tracing::warn!(error = %err, "dnf 只读更新检查失败");
            let note = match err {
                ToolError::Unavailable(_) => DNF_UNAVAILABLE_NOTE,
                _ => DNF_FAILED_NOTE,
            };
            return json!({
                "available": false,
                "manager": UpdateManager::Dnf.as_str(),
                "note": note,
                "checked_at": checked_at,
                "boot_id": boot_id,
                "container": false,
                "reboot": reboot_json(&reboot),
                "lists": lists_json(&lists),
                "packages": Value::Null,
            });
        }
    };

    // dnf check-update 约定：0 = 无可用更新，100 = 有可用更新，其他 = 出错（如缓存缺失）
    if output.code != 0 && output.code != 100 {
        tracing::warn!(
            code = output.code,
            stderr = %first_line(&output.stderr),
            "dnf check-update 返回非 0/100 退出码"
        );
        return json!({
            "available": false,
            "manager": UpdateManager::Dnf.as_str(),
            "note": DNF_FAILED_NOTE,
            "checked_at": checked_at,
            "boot_id": boot_id,
            "container": false,
            "reboot": reboot_json(&reboot),
            "lists": lists_json(&lists),
            "packages": Value::Null,
        });
    }

    // 仅在有更新（rc=100）时再查一次安全通告；rc=0 直接安全数为 0 且已知。
    let security_set = if output.code == 0 {
        Some(HashSet::new())
    } else {
        let sec_spec = CmdSpec::new("dnf")
            .args(["-q", "-C", "updateinfo", "list", "--updates", "--security"])
            .env("LC_ALL", "C")
            .env("LANG", "C")
            .timeout(APT_TIMEOUT)
            .max_output(MAX_OUTPUT);
        match runner.exec(sec_spec).await {
            Ok(sec_out) if sec_out.code == 0 => Some(parse_dnf_security_packages(&sec_out.stdout)),
            Ok(sec_out) => {
                tracing::debug!(
                    code = sec_out.code,
                    stderr = %first_line(&sec_out.stderr),
                    "dnf updateinfo 安全列表不可用，降级为 security_known=false"
                );
                None
            }
            Err(_) => None,
        }
    };

    let parsed = parse_dnf_check_update(&output.stdout, security_set.as_ref());
    json!({
        "available": true,
        "manager": UpdateManager::Dnf.as_str(),
        "note": Value::Null,
        "checked_at": checked_at,
        "boot_id": boot_id,
        "container": false,
        "reboot": reboot_json(&reboot),
        "lists": lists_json(&lists),
        "packages": packages_json(&parsed),
    })
}

// ---------- 探测 ----------

/// 生产入口：读宿主 `/` 并执行唯一允许的模拟/只读命令（Debian/Ubuntu 用 apt-get，RHEL 系用 dnf）。
pub async fn probe_updates(runner: &Arc<dyn CommandRunner>, root: &Path) -> Value {
    probe_updates_at(runner, root, system_now()).await
}

async fn probe_updates_at(runner: &Arc<dyn CommandRunner>, root: &Path, checked_at: i64) -> Value {
    let boot_id = read_boot_id(root);

    if in_container(root) {
        return json!({
            "available": false,
            "note": CONTAINER_NOTE,
            "checked_at": checked_at,
            "boot_id": boot_id,
            "container": true,
            "reboot": Value::Null,
            "lists": Value::Null,
            "packages": Value::Null,
        });
    }

    if detect_update_manager(root) == UpdateManager::Dnf {
        return probe_dnf_updates_at(runner, root, checked_at, boot_id).await;
    }

    let reboot = parse_reboot_marker(root);
    let lists = apt_lists_state(root, checked_at);
    let spec = CmdSpec::new("apt-get")
        .args(["-s", "dist-upgrade"])
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .timeout(APT_TIMEOUT)
        .max_output(MAX_OUTPUT)
        .nice(UPDATE_PROBE_NICE);

    let output = match runner.exec(spec).await {
        Ok(output) => output,
        Err(err) => {
            tracing::warn!(error = %err, "系统更新只读检查失败");
            let note = match err {
                ToolError::Unavailable(_) => APT_UNAVAILABLE_NOTE,
                _ => APT_FAILED_NOTE,
            };
            return json!({
                "available": false,
                "manager": UpdateManager::Apt.as_str(),
                "note": note,
                "checked_at": checked_at,
                "boot_id": boot_id,
                "container": false,
                "reboot": reboot_json(&reboot),
                "lists": lists_json(&lists),
                "packages": Value::Null,
            });
        }
    };

    if !output.stderr.trim().is_empty() {
        tracing::warn!(
            code = output.code,
            stderr = %first_line(&output.stderr),
            "apt 模拟检查写入 stderr"
        );
    }

    let parsed = parse_apt_simulation(&output.stdout);
    if !parsed.usable() {
        tracing::warn!(
            code = output.code,
            "apt 模拟输出无法解析（非 Debian/Ubuntu 或输出格式不支持）"
        );
        return json!({
            "available": false,
            "manager": UpdateManager::Apt.as_str(),
            "note": APT_UNPARSABLE_NOTE,
            "checked_at": checked_at,
            "boot_id": boot_id,
            "container": false,
            "reboot": reboot_json(&reboot),
            "lists": lists_json(&lists),
            "packages": Value::Null,
        });
    }

    json!({
        "available": true,
        "manager": UpdateManager::Apt.as_str(),
        "note": Value::Null,
        "checked_at": checked_at,
        "boot_id": boot_id,
        "container": false,
        "reboot": reboot_json(&reboot),
        "lists": lists_json(&lists),
        "packages": packages_json(&parsed),
    })
}

fn reboot_json(state: &RebootState) -> Value {
    json!({
        "required": state.required,
        "packages": state.packages,
        "note": state.note,
    })
}

fn lists_json(state: &ListsState) -> Value {
    json!({
        "updated_at": state.updated_at,
        "age_secs": state.age_secs,
        "stale": state.stale,
        "empty": state.empty,
    })
}

fn packages_json(summary: &AptSummary) -> Value {
    let items: Vec<Value> = summary
        .items
        .iter()
        .map(|item| {
            json!({
                "name": item.name,
                "from": item.from,
                "to": item.to,
                "security": item.security,
                "phased": item.phased,
            })
        })
        .collect();
    json!({
        "upgradable": summary.upgradable,
        "security": summary.security,
        "security_known": summary.security_known,
        "new_installs": summary.new_installs,
        "removals": summary.removals,
        "kept_back": summary.kept_back,
        "phased": summary.phased,
        "items": items,
        "items_truncated": summary.items_truncated,
    })
}

fn in_container(root: &Path) -> bool {
    root.join(".dockerenv").exists() || root.join("run/.containerenv").exists()
}

fn read_boot_id(root: &Path) -> Option<String> {
    let text = std::fs::read_to_string(root.join("proc/sys/kernel/random/boot_id")).ok()?;
    let id = text.trim();
    (!id.is_empty()).then(|| id.to_string())
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or("")
        .trim()
        .chars()
        .take(300)
        .collect()
}

fn system_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- 缓存 ----------

#[derive(Default)]
struct CacheState {
    /// (checked_at, boot_id, 响应)。boot_id 为空串表示探测时读不到。
    result: Option<(i64, String, Value)>,
    /// (checked_at, 响应)。失败也缓存，避免失败重试风暴。
    error: Option<(i64, Value)>,
    /// 最近一次**真正执行探测**的时刻（成功与失败都算）。
    /// 探测前先占住它：并发的 `refresh=1`、双开标签页、连点刷新
    /// 在窗口内都直接复用缓存，不会把 apt 再跑一遍。
    last_probe: Option<i64>,
}

/// 内存缓存 + 单飞。
///
/// 持锁完成探测：同一时刻只有一个 `apt-get -s` 在跑，其余请求等锁后直接
/// 读缓存。成功缓存 30 分钟、失败 60 秒；`refresh=1` 绕过 TTL，但受
/// [`REFRESH_MIN_INTERVAL_SECS`] 节流——两次真实探测至少间隔 120 秒。
/// 每次请求比较当前 boot_id 与缓存记录的 boot_id，重启后自动失效。
pub struct UpdatesCache {
    inner: Mutex<CacheState>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for UpdatesCache {
    fn default() -> Self {
        Self::new()
    }
}

impl UpdatesCache {
    pub fn new() -> Self {
        Self::with_clock(system_now)
    }

    pub fn with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        Self {
            inner: Mutex::new(CacheState::default()),
            clock: Arc::new(clock),
        }
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    pub async fn get_or_probe(
        &self,
        runner: Arc<dyn CommandRunner>,
        root: &Path,
        refresh: bool,
    ) -> Value {
        let boot_id = read_boot_id(root).unwrap_or_default();
        let mut cache = self.inner.lock().await;
        let now = self.now();

        if !refresh {
            if let Some((checked_at, cached_boot, value)) = &cache.result
                && cached_boot == &boot_id
                && now.saturating_sub(*checked_at) < SUCCESS_TTL_SECS
            {
                return value.clone();
            }
            // 错误缓存没有 boot_id 字段；60 秒内直接复用。
            if let Some((checked_at, value)) = &cache.error
                && now.saturating_sub(*checked_at) < ERROR_TTL_SECS
            {
                return value.clone();
            }
        } else if let Some(at) = cache.last_probe
            && now.saturating_sub(at) < REFRESH_MIN_INTERVAL_SECS
        {
            // 节流窗口内：有可复用的结果就复用，不重跑 apt。
            if let Some((_, cached_boot, value)) = &cache.result
                && cached_boot == &boot_id
            {
                return value.clone();
            }
            if let Some((_, value)) = &cache.error {
                return value.clone();
            }
            // 完全没有缓存（冷启动）：节流无从谈起，照常探测。
        }

        // 探测前先占住窗口：等锁的并发请求醒来后直接命中上面的节流分支，
        // 不会把同一条命令再跑一遍。成功与失败都算「跑过」。
        cache.last_probe = Some(now);
        cache.result = None;
        cache.error = None;
        // 锁一直持到探测结束：后到的请求等锁，然后命中上面刚写入的缓存。
        let value = probe_updates_at(&runner, root, now).await;
        if value.get("available").and_then(Value::as_bool) == Some(true) {
            cache.result = Some((now, boot_id, value.clone()));
        } else {
            cache.error = Some((now, value.clone()));
        }
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI64, AtomicU32, AtomicUsize, Ordering};
    use zaobot_tools::{CmdOutput, MockRunner};

    const APT_FIXTURE: &str = include_str!("../tests/fixtures/c29-apt-sim.txt");

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "zaobot-system-updates-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(root: &Path, rel: &str, content: &str) -> PathBuf {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn set_mtime(path: &Path, secs: i64) {
        let when = if secs >= 0 {
            UNIX_EPOCH + Duration::from_secs(secs as u64)
        } else {
            UNIX_EPOCH - Duration::from_secs((-secs) as u64)
        };
        std::fs::File::open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    fn names(items: &[&str]) -> Vec<String> {
        items.iter().map(|name| (*name).to_string()).collect()
    }

    // ---------- apt 模拟解析 ----------

    #[test]
    fn parses_real_debian13_fixture() {
        let summary = parse_apt_simulation(APT_FIXTURE);
        assert_eq!(summary.upgradable, 97);
        assert_eq!(summary.new_installs, 1);
        // 夹具里 94 条安全 origin 的 Inst 行，其中 1 条是安全源的新装内核。
        assert_eq!(summary.security, 94);
        assert_eq!(summary.removals, 0);
        assert!(summary.security_known);
        assert!(summary.summary_seen);
        assert_eq!(summary.not_upgraded, Some(0));
        assert!(summary.phased.is_empty());
        assert!(summary.kept_back.is_empty());
        assert_eq!(summary.items.len(), ITEMS_LIMIT);
        assert!(summary.items_truncated);

        let lzma = summary
            .items
            .iter()
            .find(|item| item.name == "liblzma5")
            .expect("liblzma5 必须在前 50 条里");
        assert_eq!(lzma.from.as_deref(), Some("5.8.1-1+deb13u1"));
        assert_eq!(lzma.to, "5.8.1-1+deb13u2");
        assert!(lzma.security);
        assert!(!lzma.phased);

        let chrome = summary
            .items
            .iter()
            .find(|item| item.name == "google-chrome-stable")
            .expect("google-chrome-stable 必须在前 50 条里");
        assert!(!chrome.security, "Google 源不能算安全更新");
        assert!(!parse_origin_is_security("Google:1.0/stable"));
        assert!(!parse_origin_is_security(
            "Debian:13-updates/stable-updates"
        ));
        assert!(!parse_origin_is_security("cloudflared:pkg.cloudflare.com"));
    }

    #[test]
    fn parse_origin_is_security_accepts_known_security_suites() {
        for origin in [
            "Debian-Security:13/stable-security",
            "Ubuntu-Security:24.04/noble-security",
            "Ubuntu:24.04/noble-security",
            "debian-security",
            "custom/foo-security",
        ] {
            assert!(parse_origin_is_security(origin), "{origin}");
        }
        for origin in ["", "Debian:13/stable", "Google:1.0/stable", "local"] {
            assert!(!parse_origin_is_security(origin), "{origin}");
        }
    }

    #[test]
    fn phased_and_kept_back_are_listed_but_not_counted() {
        let text = "\
The following upgrades have been deferred due to phasing:
  libfoo libbar
The following packages have been kept back:
  libqux
The following packages will be upgraded:
  libfoo libbar libbaz libqux
4 upgraded, 0 newly installed, 0 to remove and 1 not upgraded.
Inst libfoo [1.0] (2.0 Ubuntu:24.04/noble-security [amd64])
Inst libbar [1.0] (2.0 Ubuntu:24.04/noble-updates [amd64])
Inst libbaz [1.0] (2.0 Ubuntu:24.04/noble-security [amd64])
Inst libqux [1.0] (2.0 Ubuntu:24.04/noble-updates [amd64])
";
        let summary = parse_apt_simulation(text);
        assert_eq!(summary.upgradable, 1, "4 - phased(2) - kept(1)");
        assert_eq!(summary.security, 1, "只有 libbaz 是未排除的安全升级");
        assert!(summary.security_known);
        assert_eq!(summary.phased, names(&["libfoo", "libbar"]));
        assert_eq!(summary.kept_back, names(&["libqux"]));
        assert_eq!(summary.items.len(), 4);
        assert!(
            summary
                .items
                .iter()
                .find(|i| i.name == "libfoo")
                .unwrap()
                .phased
        );
        assert!(
            summary
                .items
                .iter()
                .find(|i| i.name == "libbar")
                .unwrap()
                .phased
        );
        assert!(
            !summary
                .items
                .iter()
                .find(|i| i.name == "libqux")
                .unwrap()
                .phased
        );
    }

    #[test]
    fn phased_only_without_inst_lines_still_lists_names() {
        let text = "\
The following upgrades have been deferred due to phasing:
  libfoo
0 upgraded, 0 newly installed, 0 to remove and 1 not upgraded.
";
        let summary = parse_apt_simulation(text);
        assert_eq!(summary.upgradable, 0);
        assert_eq!(summary.phased, names(&["libfoo"]));
        assert!(summary.items.is_empty());
        assert!(!summary.items_truncated);
    }

    #[test]
    fn empty_and_garbage_output_is_not_usable() {
        for text in [
            "",
            "Reading package lists...\nBuilding dependency tree...\n",
            "this is not apt output at all",
        ] {
            let summary = parse_apt_simulation(text);
            assert!(!summary.usable(), "{text:?}");
            assert_eq!(summary.upgradable, 0);
            assert_eq!(summary.security, 0);
            assert!(summary.security_known);
            assert!(!summary.summary_seen);
        }
    }

    #[test]
    fn summary_missing_falls_back_to_inst_and_remv_lines() {
        let text = "\
Inst alpha [1.0] (2.0 Debian:13/stable [amd64])
Inst beta (3.0 Debian:13/stable-security [amd64])
Remv gamma
";
        let summary = parse_apt_simulation(text);
        assert!(!summary.summary_seen);
        assert!(summary.usable());
        assert_eq!(summary.upgradable, 1, "新装 beta 不算可升级");
        assert_eq!(summary.new_installs, 1);
        assert_eq!(summary.removals, 1);
        assert_eq!(summary.security, 1);
        assert!(summary.security_known);
        let beta = summary.items.iter().find(|i| i.name == "beta").unwrap();
        assert!(beta.from.is_none());
        assert_eq!(beta.to, "3.0");
    }

    #[test]
    fn summary_wins_when_it_disagrees_with_inst_lines() {
        let text = "\
9 upgraded, 2 newly installed, 3 to remove and 4 not upgraded.
Inst alpha [1.0] (2.0 Debian:13/stable [amd64])
Inst beta (3.0 Debian:13/stable [amd64])
Remv gamma
";
        let summary = parse_apt_simulation(text);
        assert_eq!(summary.upgradable, 9);
        assert_eq!(summary.new_installs, 2);
        assert_eq!(summary.removals, 3);
        assert_eq!(summary.not_upgraded, Some(4));
        assert_eq!(summary.items.len(), 2);
        assert!(summary.security_known);
    }

    #[test]
    fn unparsable_origin_marks_security_unknown() {
        let text = "\
1 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.
Inst alpha [1.0] (2.0)
";
        let summary = parse_apt_simulation(text);
        assert_eq!(summary.upgradable, 1);
        assert_eq!(summary.security, 0);
        assert!(
            !summary.security_known,
            "origin 缺失时必须显示安全数不可用，而不是 0"
        );
    }

    #[test]
    fn items_are_capped_at_fifty() {
        let mut text = String::new();
        for i in 0..55 {
            text.push_str(&format!(
                "Inst pkg{i} [1.0] (2.0 Debian:13/stable [amd64])\n"
            ));
        }
        text.push_str("55 upgraded, 0 newly installed, 0 to remove and 0 not upgraded.\n");
        let summary = parse_apt_simulation(&text);
        assert_eq!(summary.upgradable, 55);
        assert_eq!(summary.items.len(), ITEMS_LIMIT);
        assert!(summary.items_truncated);
        assert_eq!(summary.items[0].name, "pkg0");
        assert_eq!(summary.items[49].name, "pkg49");
    }

    // ---------- 重启标记 ----------

    #[test]
    fn missing_reboot_marker_has_note_not_silence() {
        let root = TempRoot::new("reboot-missing");
        let state = parse_reboot_marker(root.path());
        assert!(!state.required);
        assert!(state.packages.is_empty());
        assert_eq!(state.note.as_deref(), Some(REBOOT_MISSING_NOTE));
    }

    #[test]
    fn reboot_marker_and_pkgs_are_read_with_limit() {
        let root = TempRoot::new("reboot-present");
        write(root.path(), "run/reboot-required", "");
        let mut pkgs = String::from("\n");
        for i in 0..60 {
            pkgs.push_str(&format!("pkg-{i}\n"));
        }
        write(root.path(), "run/reboot-required.pkgs", &pkgs);
        let state = parse_reboot_marker(root.path());
        assert!(state.required);
        assert_eq!(state.packages.len(), REBOOT_PKGS_LIMIT);
        assert_eq!(state.packages[0], "pkg-0");
        assert!(state.note.as_deref().unwrap_or("").contains("截断"));
    }

    #[test]
    fn reboot_marker_falls_back_to_var_run() {
        let root = TempRoot::new("reboot-var-run");
        write(root.path(), "var/run/reboot-required", "");
        write(root.path(), "var/run/reboot-required.pkgs", "pkg-a\n");
        let state = parse_reboot_marker(root.path());
        assert!(state.required);
        assert_eq!(state.packages, names(&["pkg-a"]));
        assert!(state.note.is_none());
    }

    #[test]
    fn reboot_marker_without_pkgs_still_reports_required() {
        let root = TempRoot::new("reboot-no-pkgs");
        write(root.path(), "run/reboot-required", "");
        let state = parse_reboot_marker(root.path());
        assert!(state.required);
        assert!(state.packages.is_empty());
        assert!(state.note.as_deref().unwrap_or("").contains("清单"));
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_reboot_marker_is_not_a_marker() {
        use std::os::unix::fs::symlink;
        let root = TempRoot::new("reboot-symlink");
        std::fs::create_dir_all(root.path().join("run")).unwrap();
        symlink("real-marker", root.path().join("run/reboot-required")).unwrap();
        let state = parse_reboot_marker(root.path());
        assert!(!state.required);
        assert_eq!(state.note.as_deref(), Some(REBOOT_MISSING_NOTE));
    }

    // ---------- apt lists ----------

    #[test]
    fn missing_lists_is_empty_and_stale() {
        let root = TempRoot::new("lists-missing");
        let now = 1_700_000_000;
        let state = apt_lists_state(root.path(), now);
        assert_eq!(state.updated_at, None);
        assert_eq!(state.age_secs, None);
        assert!(state.empty);
        assert!(state.stale);
    }

    #[test]
    fn stamp_mtime_drives_updated_at_and_age() {
        let root = TempRoot::new("lists-stamp");
        let now = 1_700_000_000;
        write(root.path(), "var/lib/apt/lists/deb_Packages", "");
        let stamp = write(root.path(), "var/lib/apt/periodic/update-success-stamp", "");
        set_mtime(&stamp, now - 100);
        let state = apt_lists_state(root.path(), now);
        assert_eq!(state.updated_at, Some(now - 100));
        assert_eq!(state.age_secs, Some(100));
        assert!(!state.empty);
        assert!(!state.stale);
    }

    #[test]
    fn lists_dir_mtime_is_the_fallback() {
        let root = TempRoot::new("lists-dir-mtime");
        let now = 1_700_000_000;
        write(root.path(), "var/lib/apt/lists/deb_Packages", "");
        let dir = root.path().join("var/lib/apt/lists");
        set_mtime(&dir, now - 200);
        let state = apt_lists_state(root.path(), now);
        assert_eq!(state.updated_at, Some(now - 200));
        assert_eq!(state.age_secs, Some(200));
        assert!(!state.stale);
    }

    #[test]
    fn stale_boundary_is_strictly_over_48_hours() {
        let root = TempRoot::new("lists-boundary");
        let now = 1_700_000_000;
        write(root.path(), "var/lib/apt/lists/deb_Packages", "");
        let stamp = write(root.path(), "var/lib/apt/periodic/update-success-stamp", "");

        set_mtime(&stamp, now - LISTS_STALE_AFTER_SECS);
        let at_boundary = apt_lists_state(root.path(), now);
        assert_eq!(at_boundary.age_secs, Some(LISTS_STALE_AFTER_SECS as u64));
        assert!(!at_boundary.stale, "恰好 48 小时不算超过");

        set_mtime(&stamp, now - LISTS_STALE_AFTER_SECS - 1);
        let past_boundary = apt_lists_state(root.path(), now);
        assert!(past_boundary.stale);
    }

    #[test]
    fn empty_lists_stays_stale_even_with_fresh_stamp() {
        let root = TempRoot::new("lists-empty-fresh");
        let now = 1_700_000_000;
        write(root.path(), "var/lib/apt/lists/lock", "");
        let stamp = write(root.path(), "var/lib/apt/periodic/update-success-stamp", "");
        set_mtime(&stamp, now);
        let state = apt_lists_state(root.path(), now);
        assert!(state.empty);
        assert!(state.stale);
        assert_eq!(state.updated_at, Some(now));
    }

    #[test]
    fn future_lists_mtime_has_non_negative_age() {
        let root = TempRoot::new("lists-future");
        let now = 1_700_000_000;
        write(root.path(), "var/lib/apt/lists/deb_Packages", "");
        let stamp = write(root.path(), "var/lib/apt/periodic/update-success-stamp", "");
        set_mtime(&stamp, now + 500);
        let state = apt_lists_state(root.path(), now);
        assert_eq!(state.age_secs, Some(0));
        assert!(!state.stale);
    }

    // ---------- 探测 ----------

    fn probe_root(tag: &str) -> TempRoot {
        let root = TempRoot::new(tag);
        write(root.path(), "proc/sys/kernel/random/boot_id", "boot-1\n");
        write(root.path(), "var/lib/apt/lists/deb_Packages", "");
        write(root.path(), "var/lib/apt/periodic/update-success-stamp", "");
        root
    }

    fn fixture_runner() -> Arc<MockRunner> {
        Arc::new(MockRunner::new().stub_args(
            "apt-get",
            &["-s", "dist-upgrade"],
            CmdOutput::ok(APT_FIXTURE),
        ))
    }

    #[tokio::test]
    async fn probe_uses_fixed_argv_env_timeout_and_output_limit() {
        let root = probe_root("probe-spec");
        let mock = fixture_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let value = probe_updates(&runner, root.path()).await;

        assert_eq!(value["available"], true);
        assert!(value["checked_at"].as_i64().unwrap() > 0);
        assert_eq!(value["boot_id"], "boot-1");
        assert_eq!(value["container"], false);
        assert_eq!(value["reboot"]["required"], false);
        assert_eq!(value["reboot"]["note"], REBOOT_MISSING_NOTE);
        assert_eq!(value["lists"]["empty"], false);
        assert_eq!(value["lists"]["stale"], false);
        assert_eq!(value["packages"]["upgradable"], 97);
        assert_eq!(value["packages"]["security"], 94);
        assert_eq!(value["packages"]["security_known"], true);
        assert_eq!(value["packages"]["new_installs"], 1);
        assert_eq!(value["packages"]["removals"], 0);
        assert_eq!(value["packages"]["items"].as_array().unwrap().len(), 50);
        assert_eq!(value["packages"]["items_truncated"], true);
        assert!(
            !value.to_string().contains("simulation"),
            "响应不能带完整命令输出"
        );

        let specs = mock.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].program, "apt-get");
        assert_eq!(specs[0].args, vec!["-s", "dist-upgrade"]);
        assert_eq!(specs[0].timeout, APT_TIMEOUT);
        assert_eq!(specs[0].max_output, MAX_OUTPUT);
        assert_eq!(
            specs[0].nice,
            Some(UPDATE_PROBE_NICE),
            "更新探测必须降优先级"
        );
        for expected in [
            ("LC_ALL", "C"),
            ("LANG", "C"),
            ("DEBIAN_FRONTEND", "noninteractive"),
        ] {
            assert!(
                specs[0]
                    .env
                    .iter()
                    .any(|(key, value)| key == expected.0 && value == expected.1),
                "缺少环境变量 {expected:?}：{:?}",
                specs[0].env
            );
        }
        let calls = mock.calls();
        assert_eq!(calls, vec!["apt-get -s dist-upgrade"]);
        for call in &calls {
            assert!(!call.starts_with("apt-get update"), "{calls:?}");
            assert!(!call.starts_with("apt-get upgrade"), "{calls:?}");
            assert!(!call.starts_with("apt-get install"), "{calls:?}");
            assert!(!call.starts_with("apt-get remove"), "{calls:?}");
            assert!(!call.starts_with("apt-get autoremove"), "{calls:?}");
        }
    }

    #[tokio::test]
    async fn missing_apt_get_is_unavailable_not_500_payload() {
        let root = probe_root("probe-no-apt");
        let mock = Arc::new(MockRunner::new());
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let value = probe_updates(&runner, root.path()).await;
        assert_eq!(value["available"], false);
        assert_eq!(value["note"], APT_UNAVAILABLE_NOTE);
        assert!(value["packages"].is_null());
        assert!(value["checked_at"].as_i64().unwrap() > 0);
        assert_eq!(value["container"], false);
        assert_eq!(mock.calls().len(), 1, "只尝试一次固定命令");
    }

    struct TimeoutRunner;

    #[async_trait::async_trait]
    impl CommandRunner for TimeoutRunner {
        async fn run(
            &self,
            _program: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            Err(ToolError::Unavailable("unused".into()))
        }

        async fn exec(&self, _spec: CmdSpec) -> zaobot_tools::error::ToolResult<CmdOutput> {
            Err(ToolError::Command {
                program: "apt-get".into(),
                reason: "超时（30s）".into(),
            })
        }
    }

    #[tokio::test]
    async fn timeout_is_unavailable_without_stderr_in_body() {
        let root = probe_root("probe-timeout");
        let runner: Arc<dyn CommandRunner> = Arc::new(TimeoutRunner);
        let value = probe_updates(&runner, root.path()).await;
        assert_eq!(value["available"], false);
        assert_eq!(value["note"], APT_FAILED_NOTE);
        assert!(!value.to_string().contains("超时（30s）"));
        assert!(!value.to_string().contains("apt-get"));
    }

    #[tokio::test]
    async fn container_markers_skip_apt_entirely() {
        for marker in [".dockerenv", "run/.containerenv"] {
            let root = probe_root("probe-container");
            write(root.path(), marker, "");
            let mock = fixture_runner();
            let runner: Arc<dyn CommandRunner> = mock.clone();
            let value = probe_updates(&runner, root.path()).await;
            assert_eq!(value["available"], false, "{marker}");
            assert_eq!(value["container"], true, "{marker}");
            assert_eq!(value["note"], CONTAINER_NOTE, "{marker}");
            assert!(value["packages"].is_null(), "{marker}");
            assert!(mock.calls().is_empty(), "容器里不能执行 apt：{marker}");
        }
    }

    #[tokio::test]
    async fn unparsable_output_is_unavailable_with_note() {
        for stdout in ["", "not apt output"] {
            let root = probe_root("probe-garbage");
            let mock = Arc::new(MockRunner::new().stub_ok("apt-get", stdout));
            let runner: Arc<dyn CommandRunner> = mock;
            let value = probe_updates(&runner, root.path()).await;
            assert_eq!(value["available"], false, "{stdout:?}");
            assert_eq!(value["note"], APT_UNPARSABLE_NOTE, "{stdout:?}");
            assert!(value["packages"].is_null(), "{stdout:?}");
        }
    }

    #[tokio::test]
    async fn nonzero_with_valid_stdout_keeps_fields_but_hides_stderr() {
        let root = probe_root("probe-nonzero");
        let mock = Arc::new(MockRunner::new().stub(
            "apt-get",
            CmdOutput {
                code: 100,
                stdout: APT_FIXTURE.to_string(),
                stderr: "E: secret /host/path denied".to_string(),
            },
        ));
        let runner: Arc<dyn CommandRunner> = mock;
        let value = probe_updates(&runner, root.path()).await;
        assert_eq!(value["available"], true);
        assert_eq!(value["packages"]["upgradable"], 97);
        let body = value.to_string();
        assert!(!body.contains("secret"), "响应泄露了 stderr：{body}");
        assert!(!body.contains("/host/path"), "响应泄露了宿主路径：{body}");
    }

    #[tokio::test]
    async fn missing_boot_id_is_null() {
        let root = TempRoot::new("probe-no-boot-id");
        write(root.path(), "var/lib/apt/lists/deb_Packages", "");
        let mock = fixture_runner();
        let runner: Arc<dyn CommandRunner> = mock;
        let value = probe_updates(&runner, root.path()).await;
        assert!(value["boot_id"].is_null());
    }

    // ---------- 缓存 ----------

    fn increasing_clock() -> (Arc<AtomicI64>, impl Fn() -> i64 + Send + Sync + 'static) {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let handle = clock.clone();
        (clock, move || handle.load(Ordering::SeqCst))
    }

    #[tokio::test]
    async fn success_cache_hits_once_and_refresh_bypasses_it() {
        let root = probe_root("cache-success");
        let mock = fixture_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let (clock, now) = increasing_clock();
        let cache = UpdatesCache::with_clock(now);

        let first = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(first["checked_at"], 1_000_000);
        let second = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(second["checked_at"], 1_000_000);
        assert_eq!(mock.calls().len(), 1, "30 分钟内只探测一次");

        clock.fetch_add(SUCCESS_TTL_SECS, Ordering::SeqCst);
        let expired = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(expired["checked_at"], 1_000_000 + SUCCESS_TTL_SECS);
        assert_eq!(mock.calls().len(), 2, "TTL 到期后重新探测");

        clock.fetch_add(REFRESH_MIN_INTERVAL_SECS, Ordering::SeqCst);
        let refreshed = cache.get_or_probe(runner.clone(), root.path(), true).await;
        assert_eq!(
            refreshed["checked_at"],
            1_000_000 + SUCCESS_TTL_SECS + REFRESH_MIN_INTERVAL_SECS
        );
        assert_eq!(mock.calls().len(), 3, "节流窗口外 refresh=1 绕过成功 TTL");
    }

    #[tokio::test]
    async fn forced_refresh_is_throttled_within_two_minutes() {
        let root = probe_root("cache-refresh-throttle");
        let mock = fixture_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let (clock, now) = increasing_clock();
        let cache = UpdatesCache::with_clock(now);

        let first = cache.get_or_probe(runner.clone(), root.path(), true).await;
        assert_eq!(first["checked_at"], 1_000_000);
        assert_eq!(mock.calls().len(), 1, "冷启动的强制刷新必须真的探测");

        clock.fetch_add(REFRESH_MIN_INTERVAL_SECS - 1, Ordering::SeqCst);
        let throttled = cache.get_or_probe(runner.clone(), root.path(), true).await;
        assert_eq!(throttled["checked_at"], 1_000_000, "窗口内复用缓存");
        assert_eq!(mock.calls().len(), 1, "窗口内不再跑 apt");

        clock.fetch_add(1, Ordering::SeqCst);
        let forced = cache.get_or_probe(runner.clone(), root.path(), true).await;
        assert_eq!(forced["checked_at"], 1_000_000 + REFRESH_MIN_INTERVAL_SECS);
        assert_eq!(mock.calls().len(), 2, "窗口外允许再次强制刷新");
    }

    #[tokio::test]
    async fn error_cache_lasts_sixty_seconds() {
        let root = probe_root("cache-error");
        let mock = Arc::new(MockRunner::new());
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let (clock, now) = increasing_clock();
        let cache = UpdatesCache::with_clock(now);

        let first = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(first["available"], false);
        let second = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(second["checked_at"], first["checked_at"]);
        assert_eq!(mock.calls().len(), 1, "错误在 60 秒内复用");

        clock.fetch_add(ERROR_TTL_SECS, Ordering::SeqCst);
        let retried = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(retried["checked_at"], 1_000_000 + ERROR_TTL_SECS);
        assert_eq!(mock.calls().len(), 2, "错误 TTL 到期后重试");

        clock.fetch_add(REFRESH_MIN_INTERVAL_SECS, Ordering::SeqCst);
        let forced = cache.get_or_probe(runner.clone(), root.path(), true).await;
        assert_eq!(
            forced["checked_at"],
            1_000_000 + ERROR_TTL_SECS + REFRESH_MIN_INTERVAL_SECS
        );
        assert_eq!(mock.calls().len(), 3, "节流窗口外 refresh=1 绕过错误 TTL");
    }

    #[tokio::test]
    async fn boot_id_change_invalidates_success_cache() {
        let root = probe_root("cache-boot-id");
        let mock = fixture_runner();
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let cache = UpdatesCache::new();

        let first = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(first["boot_id"], "boot-1");
        assert_eq!(mock.calls().len(), 1);

        write(root.path(), "proc/sys/kernel/random/boot_id", "boot-2\n");
        let second = cache.get_or_probe(runner.clone(), root.path(), false).await;
        assert_eq!(second["boot_id"], "boot-2");
        assert_eq!(mock.calls().len(), 2, "boot_id 变化必须重新探测");
    }

    struct SlowRunner {
        inner: MockRunner,
        execs: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl CommandRunner for SlowRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.inner.run(program, args, timeout).await
        }

        async fn exec(&self, spec: CmdSpec) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.execs.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(50)).await;
            self.inner.exec(spec).await
        }
    }

    #[tokio::test]
    async fn concurrent_requests_share_one_probe() {
        let root = probe_root("cache-single-flight");
        let runner = Arc::new(SlowRunner {
            inner: MockRunner::new().stub_args(
                "apt-get",
                &["-s", "dist-upgrade"],
                CmdOutput::ok(APT_FIXTURE),
            ),
            execs: AtomicUsize::new(0),
        });
        let dynamic: Arc<dyn CommandRunner> = runner.clone();
        let cache = UpdatesCache::new();

        let (a, b) = tokio::join!(
            cache.get_or_probe(dynamic.clone(), root.path(), false),
            cache.get_or_probe(dynamic, root.path(), false),
        );
        assert_eq!(a["available"], true);
        assert_eq!(b["available"], true);
        assert_eq!(a["checked_at"], b["checked_at"]);
        assert_eq!(runner.execs.load(Ordering::SeqCst), 1, "单飞只能执行一次");
    }

    #[tokio::test]
    async fn concurrent_forced_refresh_shares_one_probe() {
        let root = probe_root("cache-refresh-single-flight");
        let runner = Arc::new(SlowRunner {
            inner: MockRunner::new().stub_args(
                "apt-get",
                &["-s", "dist-upgrade"],
                CmdOutput::ok(APT_FIXTURE),
            ),
            execs: AtomicUsize::new(0),
        });
        let dynamic: Arc<dyn CommandRunner> = runner.clone();
        let cache = UpdatesCache::new();

        // 双开标签页各点一次「刷新」：等锁的那个醒来后必须命中节流窗口，
        // 而不是把 apt 再跑一遍。
        let (a, b) = tokio::join!(
            cache.get_or_probe(dynamic.clone(), root.path(), true),
            cache.get_or_probe(dynamic, root.path(), true),
        );
        assert_eq!(a["available"], true);
        assert_eq!(b["available"], true);
        assert_eq!(a["checked_at"], b["checked_at"]);
        assert_eq!(
            runner.execs.load(Ordering::SeqCst),
            1,
            "并发强制刷新只能探测一次"
        );
    }

    // ---------- RHEL / dnf 只读更新探测 ----------

    fn rhel_probe_root(tag: &str) -> TempRoot {
        let root = TempRoot::new(tag);
        write(
            root.path(),
            "proc/sys/kernel/random/boot_id",
            "rhel-boot-1\n",
        );
        write(
            root.path(),
            "etc/os-release",
            "NAME=\"Red Hat Enterprise Linux\"\nID=\"rhel\"\nID_LIKE=\"fedora\"\nVERSION_ID=\"9.4\"\n",
        );
        write(
            root.path(),
            "var/cache/dnf/baseos-1234/repodata/repomd.xml",
            "<repomd/>",
        );
        root
    }

    #[tokio::test]
    async fn rhel_dnf_updates_parses_packages_security_and_reboot() {
        let root = rhel_probe_root("dnf-ok");
        let check_out = "\
openssl.x86_64                    1:3.0.7-28.el9_4                baseos
curl.x86_64                       7.76.1-29.el9_4                 baseos
kernel-core.x86_64                5.14.0-427.31.1.el9_4           baseos
";
        let sec_out = "\
RHSA-2025:1234 Important/Sec. openssl-1:3.0.7-28.el9_4.x86_64
RHSA-2025:1235 Important/Sec. kernel-core-5.14.0-427.31.1.el9_4.x86_64
";
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "dnf",
                    &["-q", "-C", "check-update"],
                    CmdOutput {
                        code: 100,
                        stdout: check_out.to_string(),
                        stderr: String::new(),
                    },
                )
                .stub_args(
                    "dnf",
                    &["-q", "-C", "updateinfo", "list", "--updates", "--security"],
                    CmdOutput::ok(sec_out),
                )
                .stub_args(
                    "needs-restarting",
                    &["-r"],
                    CmdOutput {
                        code: 1,
                        stdout: "Core libraries or services have been updated since boot-up:\n  -> kernel-core\n  -> systemd\nReboot is required.\n".into(),
                        stderr: String::new(),
                    },
                ),
        );
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let value = probe_updates(&runner, root.path()).await;

        assert_eq!(value["available"], true);
        assert_eq!(value["manager"], "dnf");
        assert_eq!(value["lists"]["empty"], false);
        assert_eq!(value["lists"]["stale"], false);
        assert_eq!(value["packages"]["upgradable"], 3);
        assert_eq!(value["packages"]["security"], 2);
        assert_eq!(value["packages"]["security_known"], true);
        assert_eq!(value["reboot"]["required"], true);
        assert_eq!(
            value["reboot"]["packages"],
            json!(["kernel-core", "systemd"])
        );
    }

    #[tokio::test]
    async fn rhel_dnf_zero_exit_means_up_to_date_without_extra_updateinfo() {
        let root = rhel_probe_root("dnf-clean");
        let mock = Arc::new(
            MockRunner::new()
                .stub_args("dnf", &["-q", "-C", "check-update"], CmdOutput::ok(""))
                .stub_args(
                    "needs-restarting",
                    &["-r"],
                    CmdOutput::ok("No core libraries or services have been updated.\n"),
                ),
        );
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let value = probe_updates(&runner, root.path()).await;

        assert_eq!(value["available"], true);
        assert_eq!(value["manager"], "dnf");
        assert_eq!(value["packages"]["upgradable"], 0);
        assert_eq!(value["packages"]["security"], 0);
        assert_eq!(value["packages"]["security_known"], true);
        assert_eq!(value["reboot"]["required"], false);
    }

    #[tokio::test]
    async fn rhel_dnf_degrades_security_known_when_updateinfo_fails() {
        let root = rhel_probe_root("dnf-no-sec");
        let mock = Arc::new(MockRunner::new().stub_args(
            "dnf",
            &["-q", "-C", "check-update"],
            CmdOutput {
                code: 100,
                stdout: "vim-minimal.x86_64 2:8.2.2637-20.el9_1 baseos\n".into(),
                stderr: String::new(),
            },
        ));
        let runner: Arc<dyn CommandRunner> = mock;
        let value = probe_updates(&runner, root.path()).await;

        assert_eq!(value["available"], true);
        assert_eq!(value["manager"], "dnf");
        assert_eq!(value["packages"]["upgradable"], 1);
        assert_eq!(value["packages"]["security_known"], false);
        assert_eq!(value["reboot"]["required"], false);
    }
}
