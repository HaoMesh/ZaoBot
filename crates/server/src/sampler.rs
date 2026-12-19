//! 后台指标采样（M8 / M19-01）。
//!
//! 每 30 秒写一个点。过期数据的清理归维护任务（M12-04），采样器只管采样。
//! 策略见 `docs/ADR-009-监控与采样.md`：
//!
//! - **独立 `System` 实例**：`state.host` 被概览页每 10 秒 refresh 一次，
//!   而 sysinfo 的 CPU 使用率是「自上次 refresh 以来」的平均值。共用实例会让
//!   采样间隔在 3 秒到 30 秒之间漂移，数值跟着飘。
//! - **第一个点丢掉**：第一次 `refresh_cpu_usage` 没有上一次采样做差，返回 0
//!   或全核均分；写进去图上会出现一个假的「CPU 0%」。
//! - **不写审计**：这里每 30 秒跑一次，写审计会把审计表刷爆，也会把「谁改了配置」
//!   这类真正需要追溯的记录淹没在采样噪音里。
//!
//! M19-01 增加网络与磁盘 IO 速率。它们和 CPU 一样是**两轮计数器做差**，
//! 所以复用同一个基线：每次 tick 记下累计值，下一轮用「差值 / 实际秒数」。
//! 任何一项读失败都只影响自己那两项（写 0），CPU/内存/磁盘/负载照常采。
//!
//! M19-02 增加主机快照：每 10 个 30 秒周期（5 分钟）存一份 CPU top10 进程与
//! 全部 failed 服务，保留 24 小时（清理在 maintenance）。`ps` / `systemctl`
//! 每 30 秒跑一次的开销不划算，5 分钟足够回答「凌晨 3 点那波负载是谁」。
//! 快照失败只 `warn!`，绝不打断 30 秒指标循环。

use crate::state::AppState;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;
use sysinfo::{Disks, Networks, System};
use zaobot_core::db::Db;
use zaobot_core::metrics::MetricSample;
use zaobot_playbook::time;
use zaobot_tools::spec::{ProcessListArgs, SortBy};
use zaobot_tools::tools::proc::{self, ProcessRow};
use zaobot_tools::{CommandRunner, Limit};

const SAMPLE_SECS: u64 = 30;
/// `/proc/diskstats` 的扇区固定按 512 字节换算。
const SECTOR_BYTES: u64 = 512;

/// 快照周期：10 个采样周期 = 5 分钟。
const SNAPSHOT_EVERY_TICKS: u64 = 10;
/// 进程快照最多 10 条（按 CPU 降序）。
const SNAPSHOT_PROCESS_LIMIT: usize = 10;
/// 快照里的命令行最多 120 个字符（含省略号）。
const SNAPSHOT_COMMAND_CHARS: usize = 120;
/// failed 服务最多 50 条。
const SNAPSHOT_FAILED_LIMIT: usize = 50;
/// failed 服务的描述与错误信息截断长度。
const SNAPSHOT_FAILED_DESC_CHARS: usize = 160;
/// `systemctl list-units` 是本地调用，正常几十毫秒；12 秒与 tools 的 `service_list` 一致。
const FAILED_SERVICES_TIMEOUT: Duration = Duration::from_secs(12);

const KIND_PROCESSES: &str = "processes";
const KIND_FAILED_SERVICES: &str = "failed_services";

/// 一次 tick 读到的累计计数器。下一轮拿它当基线。
#[derive(Debug, Clone, Copy)]
struct IoBaseline {
    /// 与 `MetricSample::ts` 同源（unix 秒）。间隔由它算，NTP 跳变时会 ≤ 0。
    ts: i64,
    /// 全部非回环接口的累计字节；`None` 表示这一轮网络不可用。
    net: Option<(u64, u64)>,
    /// 全部整盘的累计扇区；`None` 表示这一轮 `/proc/diskstats` 读不到。
    disk: Option<DiskTotals>,
}

/// 当前轮换算出的速率，字节/秒。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct IoRates {
    net_rx: u64,
    net_tx: u64,
    disk_read: u64,
    disk_write: u64,
}

/// 整盘读写的累计扇区。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DiskTotals {
    read_sectors: u64,
    write_sectors: u64,
}

/// 一行 `/proc/diskstats` 里我们关心的部分。
#[derive(Debug, Clone, PartialEq, Eq)]
struct DiskStat {
    name: String,
    read_sectors: u64,
    write_sectors: u64,
}

/// 启动采样器。失败只 warn，不 panic——面板的可用性不该绑在监控上。
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        tracing::info!(every_secs = SAMPLE_SECS, "指标采样器已启动");

        let mut ticker = tokio::time::interval(Duration::from_secs(SAMPLE_SECS));
        // 落后时跳过，不补跑一串密集采样
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        // 懒初始化：`System::new` 失败时下个周期再试，而不是让采样器直接退出
        let mut sys: Option<System> = None;
        // 与 `System` 同样生命周期：进程内长期持有，每 30 秒 refresh 一次。
        // 每次新建 `Networks` 只会拿到空计数器，做不了差值。
        let mut networks: Option<Networks> = None;
        let mut io_prev: Option<IoBaseline> = None;
        let mut warmed_up = false;
        let mut net_warned = false;
        let mut disk_warned = false;
        // 采样周期计数，用来决定本轮之后是否写快照
        let mut tick: u64 = 0;

        loop {
            ticker.tick().await;
            tick = tick.saturating_add(1);

            if sys.is_none() {
                match System::new() {
                    // 不扫进程：`new_all()` 在 2C2G 上每次几十毫秒，监控只要总量
                    Ok(s) => sys = Some(s),
                    Err(e) => {
                        tracing::warn!(error = %e, "采样器初始化失败，下个周期重试");
                        continue;
                    }
                }
            }
            let Some(sys) = sys.as_mut() else {
                continue;
            };

            sys.refresh_cpu_usage();
            sys.refresh_memory();

            if networks.is_none() {
                match Networks::new() {
                    Ok(n) => networks = Some(n),
                    Err(e) => {
                        // 网络不可用不影响 CPU/内存/磁盘/负载，只把网络速率记 0
                        if !net_warned {
                            net_warned = true;
                            tracing::warn!(error = %e, "网络接口初始化失败，网络速率按 0 记录");
                        }
                    }
                }
            }
            if let Some(networks) = networks.as_mut() {
                // 接口消失时从列表里移除，避免把已删除网卡的累计值一直算进总和
                networks.refresh(true);
            }

            let net_totals = networks.as_ref().map(collect_net_totals);
            let disk_totals = read_disk_totals();
            if disk_totals.is_none() && !disk_warned {
                // 非 Linux（没有 /proc/diskstats）是正常情况：提示一次即可
                disk_warned = true;
                tracing::warn!("读不到 /proc/diskstats，磁盘 IO 速率按 0 记录（仅提示一次）");
            }

            let ts = time::now_secs();
            let rates = io_rates(io_prev.as_ref(), ts, net_totals, disk_totals);
            // 无论这一轮是否写库，都要更新基线：计数器是累计值，间隔按实际时间算
            io_prev = Some(IoBaseline {
                ts,
                net: net_totals,
                disk: disk_totals,
            });

            if !warmed_up {
                // 这一次只用来建立 CPU 与 IO 基线，不写库
                warmed_up = true;
                tracing::debug!("采样器首个 tick 已丢弃，用于建立 CPU 与 IO 基线");
                continue;
            }

            let sample = collect(sys, ts, rates);
            if let Err(e) = state.db.insert_metric(&sample) {
                // 采样器死掉不会让面板不可用，但监控会静默停止——必须留下痕迹
                tracing::warn!(error = %e, "指标写入失败，下个周期重试");
            }

            // 每 10 个周期（5 分钟）写一次主机快照。放在指标写入之后：
            // 快照再慢也不影响本轮的 30 秒点，失败也只 warn（take_snapshot 不返回错误）。
            if snapshot_due(tick) {
                take_snapshot(&state.db, state.runner.as_ref(), time::now_secs()).await;
            }
        }
    });
}

fn collect(sys: &System, ts: i64, rates: IoRates) -> MetricSample {
    let (disk_used, disk_total) = root_disk();
    let load = System::load_average().unwrap_or_default();

    MetricSample {
        ts,
        cpu: sys.global_cpu_usage(),
        mem_used: sys.used_memory(),
        mem_total: sys.total_memory(),
        swap_used: sys.used_swap(),
        swap_total: sys.total_swap(),
        load1: load.one,
        load5: load.five,
        load15: load.fifteen,
        disk_used,
        disk_total,
        net_rx: rates.net_rx,
        net_tx: rates.net_tx,
        disk_read: rates.disk_read,
        disk_write: rates.disk_write,
    }
}

// ---------------- 主机快照（M19-02） ----------------

/// 到第 10、20、30… 个采样周期时写快照。第 0 轮（还没采样）不算。
fn snapshot_due(tick: u64) -> bool {
    tick > 0 && tick % SNAPSHOT_EVERY_TICKS == 0
}

/// 采一次并写两份快照（processes / failed_services）。
///
/// **不返回 `Result`**：任何一步失败都只 `warn!`。调用方是 30 秒指标循环，
/// 快照是附加信息，不该因为 `ps` 或 `systemctl` 抖动让采样器整个退出。
async fn take_snapshot(db: &Db, runner: &dyn CommandRunner, ts: i64) {
    match tokio::task::spawn_blocking(collect_process_snapshot).await {
        Ok(Ok(rows)) => write_process_snapshot(db, ts, &rows),
        Ok(Err(e)) => tracing::warn!(error = %e, "进程快照采集失败，本轮跳过"),
        Err(e) => tracing::warn!(error = %e, "进程快照任务异常，本轮跳过"),
    }

    if let Some(stdout) = read_failed_services(runner).await {
        write_failed_services_snapshot(db, ts, &stdout);
    }
}

/// 复用 `zaobot-tools` 的 process_list 采集与解析（它是纯函数，不碰 ToolCtx）。
/// 每 5 分钟一次、每次 220ms 的 CPU 差值采样在 2C2G 上可以接受。
fn collect_process_snapshot() -> zaobot_tools::error::ToolResult<Vec<ProcessRow>> {
    let args = ProcessListArgs {
        sort: SortBy::Cpu,
        limit: Limit::default(),
        name_contains: None,
    };
    proc::collect(&args).map(|rows| rows.items)
}

/// 进程快照的 payload：`[{pid,name,cpu,mem,command}]`，CPU 降序前 10。
///
/// - `cpu` / `mem` 都是百分比（0.1 精度），`mem` 是 RSS 占总物理内存的比例
/// - `command` 截 120 字符：完整命令行可能带口令，且 5 分钟一份的调试数据
///   不需要整条 `/proc/<pid>/cmdline`
/// - 只挑这五个字段：**不写环境变量、不写完整 /proc**
fn process_payload(rows: &[ProcessRow]) -> Value {
    let mut sorted: Vec<&ProcessRow> = rows.iter().collect();
    // 同 CPU 时按 pid 排，保证测试与相邻快照的顺序稳定
    sorted.sort_by(|a, b| {
        b.cpu_percent
            .total_cmp(&a.cpu_percent)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    sorted.truncate(SNAPSHOT_PROCESS_LIMIT);

    Value::Array(
        sorted
            .into_iter()
            .map(|r| {
                json!({
                    "pid": r.pid,
                    "name": r.name,
                    "cpu": finite(r.cpu_percent),
                    "mem": finite(r.mem_percent),
                    "command": truncate_chars(&r.cmd, SNAPSHOT_COMMAND_CHARS),
                })
            })
            .collect(),
    )
}

/// `NaN` / `Infinity` 进 JSON 会变成 null 或让序列化报错，统一按 0 记录。
fn finite(v: f64) -> f64 {
    if v.is_finite() { v } else { 0.0 }
}

/// 按字符边界截断到 `max` 个字符（含省略号）。`max` 是上限本身，
/// 不像 `tools::truncate` 那样返回 `max + 1`。
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn write_process_snapshot(db: &Db, ts: i64, rows: &[ProcessRow]) {
    let payload = process_payload(rows);
    match db.insert_snapshot(ts, KIND_PROCESSES, &payload.to_string()) {
        Ok(()) => tracing::debug!(items = rows.len(), "已写入进程快照"),
        Err(e) => tracing::warn!(error = %e, "进程快照写入失败"),
    }
}

/// 跑 `systemctl list-units --state=failed` 并返回 stdout。
///
/// 命令失败（包括容器里没有 systemd）只 `warn!` 并返回 `None`。**不能写空
/// 快照**：库里一条 `[]` 会被读成「那时没有任何失败服务」，与「没查成」
/// 完全相反。成功但输出为空（确实没有 failed 单元）同样不写。
async fn read_failed_services(runner: &dyn CommandRunner) -> Option<String> {
    let args: Vec<String> = [
        "list-units",
        "--state=failed",
        "--no-pager",
        "--no-legend",
        "--plain",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    match runner
        .run("systemctl", &args, FAILED_SERVICES_TIMEOUT)
        .await
    {
        Ok(out) => {
            // `systemctl list-units` 在没有匹配单元时可能返回 1，但 stdout 有内容
            // 时就照常解析（与 tools 的 service_list 同一判断）。
            if out.success() || !out.stdout.trim().is_empty() {
                Some(out.stdout)
            } else {
                tracing::warn!(
                    code = out.code,
                    stderr = %truncate_chars(out.stderr.trim(), SNAPSHOT_FAILED_DESC_CHARS),
                    "读取 failed 服务失败，本轮不写快照"
                );
                None
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, "读取 failed 服务失败，本轮不写快照");
            None
        }
    }
}

/// `systemctl list-units --state=failed --no-legend --plain` 的输出：
/// `单元名 load active sub 描述...`。只留 failed 行，最多 50 条。
///
/// `since` 字段保留为 null：`list-units` 不提供激活时间，将来用
/// `systemctl show ActiveEnterTimestamp` 补齐时不需要改 payload 形态。
fn parse_failed_services(stdout: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 4 || parts[2] != "failed" {
            continue;
        }
        let description = truncate_chars(&parts[4..].join(" "), SNAPSHOT_FAILED_DESC_CHARS);
        out.push(json!({
            "unit": parts[0],
            "active": parts[2],
            "since": Value::Null,
            "description": description,
        }));
        if out.len() >= SNAPSHOT_FAILED_LIMIT {
            break;
        }
    }
    out
}

fn write_failed_services_snapshot(db: &Db, ts: i64, stdout: &str) {
    let items = parse_failed_services(stdout);
    if items.is_empty() {
        // 「没有失败服务」不落库，不写空快照；保留期内本来就没有可看的
        return;
    }
    let payload = Value::Array(items).to_string();
    match db.insert_snapshot(ts, KIND_FAILED_SERVICES, &payload) {
        Ok(()) => tracing::debug!("已写入 failed 服务快照"),
        Err(e) => tracing::warn!(error = %e, "failed 服务快照写入失败"),
    }
}

/// 两轮计数器 → 速率。
///
/// - 没有基线（首轮 / 上一轮读失败）：全 0
/// - `secs <= 0`（NTP 把系统时间往回拨）：全 0，不除零
/// - 计数器变小（接口重建、设备重置）：这一项写 0，不让 u64 下溢成天文数字
fn io_rates(
    prev: Option<&IoBaseline>,
    ts: i64,
    net: Option<(u64, u64)>,
    disk: Option<DiskTotals>,
) -> IoRates {
    let Some(prev) = prev else {
        return IoRates::default();
    };
    let secs = ts - prev.ts;

    let (net_rx, net_tx) = match (prev.net, net) {
        (Some((prev_rx, prev_tx)), Some((cur_rx, cur_tx))) => (
            rate(prev_rx, cur_rx, secs, 1),
            rate(prev_tx, cur_tx, secs, 1),
        ),
        _ => (0, 0),
    };
    let (disk_read, disk_write) = match (prev.disk, disk) {
        (Some(prev), Some(cur)) => (
            rate(prev.read_sectors, cur.read_sectors, secs, SECTOR_BYTES),
            rate(prev.write_sectors, cur.write_sectors, secs, SECTOR_BYTES),
        ),
        _ => (0, 0),
    };

    IoRates {
        net_rx,
        net_tx,
        disk_read,
        disk_write,
    }
}

/// `(cur - prev) * unit_bytes / secs`，整数运算，结果截断到整字节/秒；
/// 间隔非法或计数器倒退时返回 0。
fn rate(prev: u64, cur: u64, secs: i64, unit_bytes: u64) -> u64 {
    if secs <= 0 || cur <= prev {
        return 0;
    }
    let delta = u128::from(cur - prev) * u128::from(unit_bytes);
    (delta / secs as u128) as u64
}

/// 回环接口：Linux 的 `lo`，Windows 的 `Loopback Pseudo-Interface *`。
fn is_loopback(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "lo" || lower.starts_with("loopback")
}

/// 全部非回环接口的累计 `(接收, 发送)` 字节。
///
/// **决定：包含 docker0 / veth / br-*** —— 容器流量是宿主实际收发的一部分，
/// 运维看带宽时不该被悄悄扣掉；按接口拆分是 M19 之后的事。
/// 回环不计：它永远在动，且不占用物理带宽，没有信息量。
fn sum_non_loopback(ifaces: impl Iterator<Item = (String, u64, u64)>) -> (u64, u64) {
    ifaces
        .filter(|(name, _, _)| !is_loopback(name))
        .fold((0u64, 0u64), |(rx, tx), (_, cur_rx, cur_tx)| {
            (rx.saturating_add(cur_rx), tx.saturating_add(cur_tx))
        })
}

fn collect_net_totals(networks: &Networks) -> (u64, u64) {
    sum_non_loopback(networks.iter().map(|(name, data)| {
        (
            name.to_str().unwrap_or_default().to_owned(),
            data.total_received(),
            data.total_transmitted(),
        )
    }))
}

/// 解析 `/proc/diskstats`。只取整盘判断需要的三样：名字、读扇区、写扇区。
///
/// 每行的字段：`major minor name` 之后依次是
/// 读完成、读合并、**读扇区**、读耗时、写完成、写合并、**写扇区**……
/// 所以读扇区是 `f[5]`，写扇区是 `f[9]`。格式不认识的行直接跳过，
/// 不因为一行坏数据丢掉整张表。
fn parse_diskstats(input: &str) -> Vec<DiskStat> {
    input
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 10 {
                return None;
            }
            Some(DiskStat {
                name: String::from(f[2]),
                read_sectors: f[5].parse().ok()?,
                write_sectors: f[9].parse().ok()?,
            })
        })
        .collect()
}

/// 虚拟设备前缀。`/sys/block/loop0` 有时也存在，必须在查 `/sys/block`
/// 之前排掉，否则容器镜像的 loop 设备会被当成物理盘。
fn is_pseudo_device(name: &str) -> bool {
    name.starts_with("loop") || name.starts_with("ram")
}

/// 把整盘的扇区累计起来。
///
/// **整盘识别规则**：名字不是 `loop*` / `ram*`，且 `/sys/block/<name>` 存在。
/// `/sys/block` 只列整盘——分区（`sda1`、`nvme0n1p1`）在 `/sys/block/sda/sda1`
/// 下面，不会出现在这一层，所以不需要猜「名字以数字结尾」。
/// `exists` 做成参数是为了单测能注入文件系统而不碰真实 `/sys`。
fn whole_disk_totals(stats: &[DiskStat], exists: impl Fn(&str) -> bool) -> DiskTotals {
    stats
        .iter()
        .filter(|s| !is_pseudo_device(&s.name) && exists(&s.name))
        .fold(DiskTotals::default(), |mut acc, s| {
            acc.read_sectors = acc.read_sectors.saturating_add(s.read_sectors);
            acc.write_sectors = acc.write_sectors.saturating_add(s.write_sectors);
            acc
        })
}

/// 生产环境的整盘判断。非 Linux 上目录不存在，自然全是 false。
fn sys_block_exists(name: &str) -> bool {
    Path::new("/sys/block").join(name).exists()
}

/// 读 `/proc/diskstats` 并汇总整盘。读不到（非 Linux、权限异常）返回 `None`。
fn read_disk_totals() -> Option<DiskTotals> {
    let text = std::fs::read_to_string("/proc/diskstats").ok()?;
    Some(whole_disk_totals(&parse_diskstats(&text), sys_block_exists))
}

/// 根分区的 `(已用, 总量)`。拿不到就返回 `(0, 0)`，不跳过整条采样——
/// CPU 和内存的数据仍然有价值。
fn root_disk() -> (u64, u64) {
    let disks = match Disks::new_with_refreshed_list() {
        Ok(d) => d,
        Err(e) => {
            tracing::debug!(error = %e, "磁盘列表不可用，本点按 0 记录");
            return (0, 0);
        }
    };

    // 优先根分区；容器里根分区可能不叫 "/"，退而取第一个
    let picked = disks
        .iter()
        .find(|d| d.mount_point() == std::path::Path::new("/"))
        .or_else(|| disks.iter().next());

    match picked {
        Some(d) => {
            let total = d.total_space();
            // 挂载点抖动时 available 可能大于 total，用 saturating 避免下溢
            (total.saturating_sub(d.available_space()), total)
        }
        None => (0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 与 `/proc/diskstats` 的真实列数一致：整盘、分区、loop 各一行。
    const DISKSTATS: &str = "\
 259       0 nvme0n1 12345 0 678901 0 23456 0 789012 0 0 0 0
 259       1 nvme0n1p1 100 0 200 0 300 0 400 0 0 0 0
   7       0 loop0 10 0 20 0 30 0 40 0 0 0 0
   1       0 ram0 1 0 2 0 3 0 4 0 0 0 0
";

    fn totals(rx: u64, tx: u64, read: u64, write: u64) -> (Option<(u64, u64)>, Option<DiskTotals>) {
        (
            Some((rx, tx)),
            Some(DiskTotals {
                read_sectors: read,
                write_sectors: write,
            }),
        )
    }

    #[test]
    fn parse_diskstats_reads_sector_fields() {
        let stats = parse_diskstats(DISKSTATS);
        assert_eq!(stats.len(), 4);
        assert_eq!(
            stats[0],
            DiskStat {
                name: "nvme0n1".into(),
                read_sectors: 678_901,
                write_sectors: 789_012,
            },
            "读扇区是第 3 个计数、写扇区是第 7 个"
        );
        assert_eq!(stats[1].name, "nvme0n1p1");
        assert_eq!((stats[1].read_sectors, stats[1].write_sectors), (200, 400));
    }

    #[test]
    fn whole_disk_filter_excludes_partitions_and_loop() {
        let stats = parse_diskstats(DISKSTATS);

        // 模拟 /sys/block：只有整盘存在
        let present = ["nvme0n1"];
        let got = whole_disk_totals(&stats, |n| present.contains(&n));
        assert_eq!(
            got,
            DiskTotals {
                read_sectors: 678_901,
                write_sectors: 789_012,
            },
            "分区与虚拟设备不能计入"
        );

        // 即使 /sys/block 谎报存在，loop/ram 也必须被前缀规则排掉
        let got_all = whole_disk_totals(&stats, |_| true);
        assert_eq!(
            got_all,
            DiskTotals {
                read_sectors: 678_901 + 200,
                write_sectors: 789_012 + 400,
            },
            "loop0 / ram0 不能计入，分区是否计入交给 /sys/block"
        );
    }

    #[test]
    fn rates_are_counter_differences_over_elapsed() {
        let prev = IoBaseline {
            ts: 200,
            net: Some((10_000, 5_000)),
            disk: Some(DiskTotals {
                read_sectors: 100,
                write_sectors: 200,
            }),
        };
        let (net, disk) = totals(20_000, 10_000, 200, 400);
        let got = io_rates(Some(&prev), 210, net, disk);
        assert_eq!(
            got,
            IoRates {
                net_rx: 1_000,
                net_tx: 500,
                // 100 扇区 / 10 秒 × 512
                disk_read: 5_120,
                disk_write: 10_240,
            }
        );
    }

    #[test]
    fn zero_interval_is_zero_not_divide_by_zero() {
        let prev = IoBaseline {
            ts: 300,
            net: Some((1, 1)),
            disk: Some(DiskTotals {
                read_sectors: 1,
                write_sectors: 1,
            }),
        };
        let (net, disk) = totals(1_000_000, 1_000_000, 10_000, 10_000);
        assert_eq!(io_rates(Some(&prev), 300, net, disk), IoRates::default());
    }

    #[test]
    fn negative_delta_from_counter_reset_is_zero() {
        let prev = IoBaseline {
            ts: 400,
            net: Some((9_000, 9_000)),
            disk: Some(DiskTotals {
                read_sectors: 9_000,
                write_sectors: 9_000,
            }),
        };
        // 接口重建后累计值归零
        let (net, disk) = totals(500, 500, 500, 500);
        assert_eq!(io_rates(Some(&prev), 430, net, disk), IoRates::default());
    }

    #[test]
    fn first_round_without_baseline_is_zero() {
        let (net, disk) = totals(123_456, 654_321, 1_000, 2_000);
        assert_eq!(io_rates(None, 500, net, disk), IoRates::default());
    }

    #[test]
    fn network_sum_excludes_loopback_only() {
        let ifaces = [
            ("lo".to_owned(), 1_000, 2_000),
            ("eth0".to_owned(), 10_000, 20_000),
            ("Loopback Pseudo-Interface 1".to_owned(), 5, 5),
            // 容器网桥与 veth 必须算进去
            ("docker0".to_owned(), 300, 400),
            ("veth1234".to_owned(), 70, 80),
        ];
        assert_eq!(
            sum_non_loopback(ifaces.into_iter()),
            (10_370, 20_480),
            "回环应排除，docker0/veth 应保留"
        );
    }

    #[test]
    fn disk_failure_does_not_zero_network_rates() {
        let prev = IoBaseline {
            ts: 600,
            net: Some((0, 0)),
            disk: Some(DiskTotals::default()),
        };
        // 本轮 /proc/diskstats 读不到 → disk=None，网络仍要正常换算
        let got = io_rates(Some(&prev), 630, Some((3_000, 6_000)), None);
        assert_eq!(got.net_rx, 100);
        assert_eq!(got.net_tx, 200);
        assert_eq!((got.disk_read, got.disk_write), (0, 0));
    }

    // ---------------- 主机快照（M19-02） ----------------

    use zaobot_tools::MockRunner;

    fn process_row(pid: u32, cpu: f64, cmd: &str) -> ProcessRow {
        ProcessRow {
            pid,
            name: format!("p{pid}"),
            cpu_percent: cpu,
            rss_bytes: 1024,
            mem_percent: 1.5,
            run_time_secs: 10,
            cmd: cmd.to_string(),
        }
    }

    fn metric(ts: i64) -> MetricSample {
        MetricSample {
            ts,
            cpu: 1.0,
            mem_used: 1,
            mem_total: 2,
            swap_used: 0,
            swap_total: 0,
            load1: 0.0,
            load5: 0.0,
            load15: 0.0,
            disk_used: 1,
            disk_total: 2,
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        }
    }

    const FAILED_OUT: &str = "nginx.service loaded failed failed A high performance web server
foo.service   loaded active running OpenBSD Secure Shell server
bar.service   loaded failed failed
";

    #[test]
    fn snapshot_cadence_is_every_ten_ticks() {
        assert!(!snapshot_due(0), "第 0 轮还没有采样");
        for tick in 1..SNAPSHOT_EVERY_TICKS {
            assert!(!snapshot_due(tick), "第 {tick} 轮不该写快照");
        }
        assert!(snapshot_due(10), "第 10 轮 = 5 分钟");
        assert!(!snapshot_due(11));
        assert!(snapshot_due(20));
    }

    #[test]
    fn process_payload_keeps_top_ten_by_cpu_desc() {
        let rows: Vec<ProcessRow> = (1..=12)
            .map(|i| process_row(i, f64::from(i), "cmd"))
            .collect();
        let payload = process_payload(&rows);
        let items = payload.as_array().unwrap();
        assert_eq!(items.len(), SNAPSHOT_PROCESS_LIMIT, "只留 CPU 前 10");
        assert_eq!(items[0]["pid"], 12);
        assert_eq!(items[0]["cpu"], 12.0);
        assert_eq!(items[9]["pid"], 3, "第 11、12 名（pid 1/2）被截掉");

        let cpus: Vec<f64> = items.iter().map(|v| v["cpu"].as_f64().unwrap()).collect();
        assert!(
            cpus.windows(2).all(|w| w[0] >= w[1]),
            "必须按 CPU 降序：{cpus:?}"
        );
    }

    #[test]
    fn process_payload_truncates_command_to_120_chars() {
        let long = "中".repeat(200);
        let payload = process_payload(&[process_row(1, 1.0, &long)]);
        let cmd = payload[0]["command"].as_str().unwrap();
        assert_eq!(
            cmd.chars().count(),
            SNAPSHOT_COMMAND_CHARS,
            "含省略号 ≤ 120"
        );
        assert!(cmd.ends_with('…'), "截断后应有省略号");

        let short = process_payload(&[process_row(2, 1.0, "nginx -g daemon off;")]);
        assert_eq!(short[0]["command"], "nginx -g daemon off;");
    }

    #[test]
    fn process_payload_only_contains_the_documented_fields() {
        let payload = process_payload(&[process_row(42, 9.5, "nginx")]);
        let obj = payload[0].as_object().unwrap();
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort();
        assert_eq!(keys, vec!["command", "cpu", "mem", "name", "pid"]);
        assert_eq!(obj["mem"], 1.5);
        for forbidden in [
            "environ",
            "cmdline",
            "rss_bytes",
            "cpu_percent",
            "run_time_secs",
        ] {
            assert!(
                obj.get(forbidden).is_none(),
                "快照不能带完整 /proc 或工具专属字段：{forbidden}"
            );
        }
    }

    #[test]
    fn failed_services_parse_unit_active_and_description() {
        let items = parse_failed_services(FAILED_OUT);
        assert_eq!(items.len(), 2, "只留 active=failed 的行");
        assert_eq!(items[0]["unit"], "nginx.service");
        assert_eq!(items[0]["active"], "failed");
        assert!(items[0]["since"].is_null(), "list-units 没有激活时间");
        assert_eq!(items[0]["description"], "A high performance web server");
        assert_eq!(items[1]["unit"], "bar.service");
        assert_eq!(items[1]["description"], "", "没有描述时为空串");
    }

    #[test]
    fn failed_services_cap_at_fifty() {
        let mut text = String::new();
        for i in 0..60 {
            text.push_str(&format!("svc{i}.service loaded failed failed broken {i}\n"));
        }
        let items = parse_failed_services(&text);
        assert_eq!(items.len(), SNAPSHOT_FAILED_LIMIT);
        assert_eq!(items[0]["unit"], "svc0.service");
        assert_eq!(items[49]["unit"], "svc49.service");
    }

    #[test]
    fn empty_failed_list_is_not_written() {
        let db = Db::open_memory().unwrap();
        write_failed_services_snapshot(&db, 100, "");
        write_failed_services_snapshot(&db, 101, "0 loaded units listed.\n");
        assert!(
            db.snapshots(KIND_FAILED_SERVICES, 0, i64::MAX, 10)
                .unwrap()
                .is_empty(),
            "空列表不能写成空快照"
        );
    }

    /// systemctl 失败只 warn：failed 快照跳过，进程快照与 30 秒指标循环照常。
    #[tokio::test]
    async fn systemctl_failure_only_warns_and_sampling_continues() {
        let db = Db::open_memory().unwrap();
        let runner = MockRunner::new(); // 未打桩 → Unavailable

        take_snapshot(&db, &runner, 1_000).await;

        assert!(
            db.snapshots(KIND_FAILED_SERVICES, 0, i64::MAX, 10)
                .unwrap()
                .is_empty(),
            "命令失败不能写空快照"
        );
        assert_eq!(
            db.snapshots(KIND_PROCESSES, 0, i64::MAX, 10).unwrap().len(),
            1,
            "failed 服务取数失败不该挡住进程快照"
        );
        // 采样器没有停：下一轮指标照常写
        db.insert_metric(&metric(42)).unwrap();
        assert_eq!(db.metrics_since(0, 1).unwrap().len(), 1);
        assert_eq!(
            runner.calls(),
            vec!["systemctl list-units --state=failed --no-pager --no-legend --plain"]
        );
    }

    #[tokio::test]
    async fn take_snapshot_writes_both_kinds() {
        let db = Db::open_memory().unwrap();
        let runner = MockRunner::new().stub_ok("systemctl", FAILED_OUT);

        take_snapshot(&db, &runner, 2_000).await;

        let procs = db.snapshots(KIND_PROCESSES, 0, i64::MAX, 10).unwrap();
        assert_eq!(procs.len(), 1, "进程快照必须写入");
        assert_eq!(procs[0].ts, 2_000);
        let payload: Value = serde_json::from_str(&procs[0].payload).unwrap();
        assert!(payload.as_array().unwrap().len() <= SNAPSHOT_PROCESS_LIMIT);
        for item in payload.as_array().unwrap() {
            assert!(item.get("pid").is_some());
            assert!(item.get("command").is_some());
        }

        let failed = db.snapshots(KIND_FAILED_SERVICES, 0, i64::MAX, 10).unwrap();
        assert_eq!(failed.len(), 1, "failed 快照必须写入");
        let payload: Value = serde_json::from_str(&failed[0].payload).unwrap();
        assert_eq!(payload[0]["unit"], "nginx.service");
        assert_eq!(payload[0]["active"], "failed");
        assert!(payload[0]["since"].is_null());
    }
}
