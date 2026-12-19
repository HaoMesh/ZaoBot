//! 指标时序（M8）。这里只放数据结构与换算，读写方法在 [`crate::db::Db`] 上。
//!
//! 存储策略见 `docs/ADR-009-监控与采样.md`：30 秒一个点、保留 7 天、
//! **降采样在查询时用 `GROUP BY` 做**，不维护第二张聚合表——20 万行以内的
//! 数据直接查就是毫秒级，多一张表就多一套「聚合任务失败怎么办」的逻辑。

use serde::Serialize;

/// 一个原始采样点。写库用。
#[derive(Debug, Clone)]
pub struct MetricSample {
    /// unix 秒。同一秒重复采样会覆盖上一条（表里 `ts` 是主键）。
    pub ts: i64,
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub load1: f64,
    pub load5: f64,
    pub load15: f64,
    pub disk_used: u64,
    pub disk_total: u64,
    /// 网络接收速率，字节/秒（M19-01）。旧点升级后为 0。
    pub net_rx: u64,
    /// 网络发送速率，字节/秒。
    pub net_tx: u64,
    /// 整盘读速率，字节/秒。
    pub disk_read: u64,
    /// 整盘写速率，字节/秒。
    pub disk_write: u64,
}

/// 查询结果的一个点。已经降采样过。
#[derive(Debug, Clone, Serialize)]
pub struct MetricPoint {
    /// 这个桶的起始时间（对齐到 step）
    pub ts: i64,
    /// 桶内平均
    pub cpu: f32,
    /// 桶内峰值
    pub cpu_max: f32,
    /// 内存占用百分比（0-100），由 used/total 算出
    pub mem: f32,
    pub mem_max: f32,
    pub swap: f32,
    pub load1: f32,
    pub load5: f32,
    pub load15: f32,
    /// 根分区占用百分比
    pub disk: f32,
    /// 桶内平均网络接收速率，字节/秒（M19-01）。
    ///
    /// 速率只有平均值，没有峰值：30 秒间隔的瞬时峰值意义有限，
    /// 而「这段时间平均跑了多少」才是判断带宽是否够用的依据。
    pub net_rx: u64,
    /// 桶内平均网络发送速率，字节/秒。
    pub net_tx: u64,
    /// 桶内平均整盘读速率，字节/秒。
    pub disk_read: u64,
    /// 桶内平均整盘写速率，字节/秒。
    pub disk_write: u64,
}

/// 占比换算成 0-100 的百分比。
///
/// `total` 为 0 时返回 0.0 而不是 NaN：没挂 swap 的机器上 swap_total 恒为 0，
/// 曲线里出现一个 NaN 点会把整条折线打断。
pub(crate) fn percent(part: f64, total: f64) -> f32 {
    if total <= 0.0 {
        return 0.0;
    }
    (part / total * 100.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_handles_zero_total() {
        assert_eq!(percent(512.0, 1024.0), 50.0);
        assert_eq!(percent(0.0, 0.0), 0.0);
        assert!(!percent(1.0, 0.0).is_nan());
    }
}
