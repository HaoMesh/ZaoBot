use crate::model::{DiskInfo, SystemInfo};
use std::sync::Mutex;
use std::time::Instant;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};

/// 概览磁盘列表只保留「容量型挂载」。
///
/// 容器与 snap 会在宿主机上留下大量 `overlay` / `squashfs` 之类没有独立容量的
/// 条目（`0 MB / 0 MB`、超长路径），把真正的磁盘挤出首屏，所以在采集时丢弃：
///
/// 1. 伪文件系统（`fs` 命中下列集合）——它们没有「磁盘容量」的含义；
/// 2. `/var/lib/docker/`、`/snap/` 下 `total == 0` 的挂载——容器/snap 的内部挂载；
///
/// 其余一律保留。特别注意 `total == 0` 本身不是过滤条件：异常机器上的根分区
/// 也可能是 0，必须让它可见；`tmpfs`（如 `/run`）同样保留，因为小根分区机器上
/// 它可能是唯一可写空间。
pub(crate) fn keep_capacity_mount(fs: &str, mount: &str, total: u64) -> bool {
    const PSEUDO_FS: &[&str] = &[
        "overlay", "squashfs", "devtmpfs", "proc", "sysfs", "cgroup", "cgroup2",
    ];

    if PSEUDO_FS.contains(&fs) {
        return false;
    }

    let container_mount = mount.starts_with("/var/lib/docker/") || mount.starts_with("/snap/");
    !(container_mount && total == 0)
}

/// 过滤磁盘列表；过滤后为空时回退到原列表。
///
/// 宁可显示奇怪的挂载，也不要给用户「未检测到磁盘」的误导。
fn filter_capacity_disks(all: Vec<DiskInfo>) -> Vec<DiskInfo> {
    let kept: Vec<DiskInfo> = all
        .iter()
        .filter(|disk| keep_capacity_mount(&disk.fs, &disk.mount, disk.total))
        .cloned()
        .collect();

    if kept.is_empty() { all } else { kept }
}

/// 读系统时区名：优先 `/etc/timezone`（Debian），其次 `/etc/localtime`
/// 指向的 zoneinfo 路径（RHEL/Arch），最后环境变量 TZ。只用于展示，
/// 不在这里校验或修改系统。
pub fn current_timezone() -> String {
    if let Ok(text) = std::fs::read_to_string("/etc/timezone") {
        if let Some(line) = text.lines().map(str::trim).find(|line| !line.is_empty()) {
            return line.to_string();
        }
    }
    if let Ok(link) = std::fs::read_link("/etc/localtime") {
        let text = link.to_string_lossy();
        if let Some((_, zone)) = text.split_once("/zoneinfo/") {
            if !zone.is_empty() {
                return zone.to_string();
            }
        }
    }
    std::env::var("TZ")
        .ok()
        .map(|v| v.trim().trim_start_matches(':').to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "unknown".into())
}

/// 主机指标采集。
///
/// `System` 内部有采样状态（CPU 使用率靠两次采样差值算），
/// 所以必须长期持有同一个实例，不能每次请求 new。
///
/// 采集失败时不 panic：面板的核心职责是能登录、能改配置，
/// 拿不到 CPU 数字不该让整个服务挂掉。
///
/// CPU 的最小有效采样间隔由 sysinfo 自己强制（Linux 200ms）。`snapshot()`
/// 只在 CPU 到期后刷新，其它数据每次读取；采样时间随快照返回，供界面
/// 区分「正在轮询」与「读数确实在更新」。
pub struct HostMonitor {
    sys: Mutex<Option<System>>,
    started: Instant,
}

impl Default for HostMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl HostMonitor {
    pub fn new() -> Self {
        // 只读 CPU/内存/磁盘/主机信息，不枚举进程：HostMonitor 不需要进程表。
        let sys = match System::new_with_specifics(
            RefreshKind::nothing()
                .with_memory(MemoryRefreshKind::everything())
                .with_cpu(CpuRefreshKind::nothing().with_usage()),
        ) {
            Ok(s) => Some(s),
            Err(e) => {
                tracing::warn!(error = %e, "系统信息初始化失败，将以降级模式运行");
                None
            }
        };
        Self {
            sys: Mutex::new(sys),
            started: Instant::now(),
        }
    }

    pub fn snapshot(&self) -> SystemInfo {
        let mut guard = match self.sys.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };

        // 首次失败后允许再试一次，避免开机早期 sysinfo 拿不到数据就永久降级
        if guard.is_none() {
            if let Ok(s) = System::new_with_specifics(
                RefreshKind::nothing()
                    .with_memory(MemoryRefreshKind::everything())
                    .with_cpu(CpuRefreshKind::nothing().with_usage()),
            ) {
                *guard = Some(s);
            }
        }

        let Some(sys) = guard.as_mut() else {
            return self.degraded();
        };

        sys.refresh_cpu_usage();
        sys.refresh_memory();

        let disks = match Disks::new_with_refreshed_list() {
            Ok(d) => {
                let all: Vec<DiskInfo> = d
                    .iter()
                    .map(|disk| DiskInfo {
                        name: disk.name().to_string_lossy().to_string(),
                        mount: disk.mount_point().to_string_lossy().to_string(),
                        fs: disk.file_system().to_string_lossy().to_string(),
                        total: disk.total_space(),
                        available: disk.available_space(),
                    })
                    .collect();
                filter_capacity_disks(all)
            }
            Err(e) => {
                tracing::debug!(error = %e, "磁盘信息采集失败");
                Vec::new()
            }
        };

        let load = System::load_average().unwrap_or(sysinfo::LoadAvg {
            one: 0.0,
            five: 0.0,
            fifteen: 0.0,
        });

        SystemInfo {
            hostname: System::host_name().unwrap_or_else(|_| "unknown".into()),
            timezone: current_timezone(),
            os: format!(
                "{} {}",
                System::name().unwrap_or_default(),
                System::os_version().unwrap_or_default()
            )
            .trim()
            .to_string(),
            kernel: System::kernel_version().unwrap_or_else(|_| "-".into()),
            arch: std::env::consts::ARCH.to_string(),
            uptime_secs: System::uptime().unwrap_or(0),
            cpu_count: sys.cpus().len(),
            cpu_usage: sys.global_cpu_usage(),
            mem_total: sys.total_memory(),
            mem_used: sys.used_memory(),
            swap_total: sys.total_swap(),
            swap_used: sys.used_swap(),
            disks,
            load_avg: [load.one, load.five, load.fifteen],
            zaobot_version: env!("CARGO_PKG_VERSION").to_string(),
            zaobot_uptime_secs: self.started.elapsed().as_secs(),
            sampled_at: Self::unix_now(),
        }
    }

    fn unix_now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
            .unwrap_or(0)
    }

    fn degraded(&self) -> SystemInfo {
        SystemInfo {
            hostname: "unknown".into(),
            timezone: "unknown".into(),
            os: std::env::consts::OS.into(),
            kernel: "-".into(),
            arch: std::env::consts::ARCH.into(),
            uptime_secs: 0,
            cpu_count: 0,
            cpu_usage: 0.0,
            mem_total: 0,
            mem_used: 0,
            swap_total: 0,
            swap_used: 0,
            disks: Vec::new(),
            load_avg: [0.0, 0.0, 0.0],
            zaobot_version: env!("CARGO_PKG_VERSION").to_string(),
            zaobot_uptime_secs: self.started.elapsed().as_secs(),
            sampled_at: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disk(name: &str, mount: &str, fs: &str, total: u64, available: u64) -> DiskInfo {
        DiskInfo {
            name: name.into(),
            mount: mount.into(),
            fs: fs.into(),
            total,
            available,
        }
    }

    #[test]
    fn snapshot_has_plausible_values() {
        let before = HostMonitor::unix_now();
        let m = HostMonitor::new();
        let s = m.snapshot();
        // 某些沙箱里 sysinfo 会失败，只要不 panic 且结构完整即可
        assert!(!s.hostname.is_empty());
        let s2 = m.snapshot();
        assert!(
            (0.0..=100.0).contains(&s2.cpu_usage),
            "CPU 使用率应在 0..100"
        );
        assert_eq!(s2.zaobot_version, env!("CARGO_PKG_VERSION"));
        assert!(s2.sampled_at >= before, "快照必须带本次采集时间");
        assert!(s2.sampled_at <= HostMonitor::unix_now());
    }

    #[test]
    fn snapshot_does_not_collect_processes() {
        let m = HostMonitor::new();
        let snapshot = m.snapshot();
        // 轻量初始化不枚举进程；这里通过 sys 内部状态确认没有进程表。
        let guard = m.sys.lock().unwrap();
        let sys = guard.as_ref().expect("HostMonitor 应初始化成功");
        assert!(
            sys.processes().is_empty(),
            "HostMonitor 不该为一次读数枚举全部进程"
        );
        assert!(snapshot.cpu_count > 0, "CPU 列表仍然必须可读");
    }

    #[test]
    fn overlay_mount_is_dropped() {
        assert!(!keep_capacity_mount(
            "overlay",
            "/var/lib/docker/roots/overlays/abc123",
            100 * 1024 * 1024 * 1024,
        ));
    }

    #[test]
    fn docker_zero_total_mount_is_dropped() {
        assert!(!keep_capacity_mount(
            "ext4",
            "/var/lib/docker/volumes/deadbeef/_data",
            0,
        ));
        assert!(!keep_capacity_mount("ext4", "/snap/core/12345", 0,));
    }

    #[test]
    fn docker_mount_with_capacity_is_kept() {
        // 只有 total == 0 的容器挂载才丢，真有容量的 docker 卷仍然展示
        assert!(keep_capacity_mount(
            "ext4",
            "/var/lib/docker/volumes/deadbeef/_data",
            42 * 1024 * 1024,
        ));
    }

    #[test]
    fn ext4_root_is_kept() {
        assert!(keep_capacity_mount("ext4", "/", 500 * 1024 * 1024 * 1024,));
    }

    #[test]
    fn boot_efi_vfat_is_kept() {
        assert!(keep_capacity_mount("vfat", "/boot/efi", 512 * 1024 * 1024));
    }

    #[test]
    fn tmpfs_run_is_kept() {
        // 小根分区机器上 /run 很重要，tmpfs 不按「无容量」处理
        assert!(keep_capacity_mount("tmpfs", "/run", 64 * 1024 * 1024));
    }

    #[test]
    fn zero_total_root_is_kept() {
        // 规则 3：异常机器也要看见根分区
        assert!(keep_capacity_mount("ext4", "/", 0));
    }

    #[test]
    fn all_filtered_falls_back_to_original() {
        let all = vec![
            disk("overlay", "/var/lib/docker/overlay2/aaa", "overlay", 0, 0),
            disk("proc", "/proc", "proc", 0, 0),
        ];
        let result = filter_capacity_disks(all.clone());
        assert_eq!(result.len(), all.len(), "过滤后为空应回退原列表");
        assert_eq!(result[0].mount, all[0].mount);
        assert_eq!(result[1].mount, all[1].mount);
    }

    #[test]
    fn mixed_list_keeps_order_and_fields() {
        let root = disk("sda1", "/", "ext4", 500, 120);
        let efi = disk("sda2", "/boot/efi", "vfat", 512, 400);
        let run = disk("tmpfs", "/run", "tmpfs", 64, 60);
        let all = vec![
            disk("overlay", "/var/lib/docker/overlay2/aaa", "overlay", 0, 0),
            root.clone(),
            disk("sdb", "/snap/core/1", "squashfs", 0, 0),
            efi.clone(),
            run.clone(),
            disk("sdc", "/var/lib/docker/volumes/x", "ext4", 0, 0),
        ];

        let result = filter_capacity_disks(all);
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].name, "sda1");
        assert_eq!(result[0].mount, "/");
        assert_eq!(result[0].fs, "ext4");
        assert_eq!(result[0].total, 500);
        assert_eq!(result[0].available, 120);
        assert_eq!(result[1].name, "sda2");
        assert_eq!(result[1].mount, "/boot/efi");
        assert_eq!(result[1].fs, "vfat");
        assert_eq!(result[2].name, "tmpfs");
        assert_eq!(result[2].mount, "/run");
    }
}
