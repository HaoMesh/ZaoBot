//! 时间工具。不引 chrono：只需要「unix 秒 ↔ 年月日时分秒 + 星期」。
//!
//! 两种视图，用途不同：
//! - `parts()` / `fmt_*`：**UTC**，用于文件名、日志、报告——绝对无歧义
//! - `parts_local()`：**服务器本地时间**，只给 cron 匹配用
//!
//! 为什么 cron 必须用本地时间：用户写「每天 3 点备份」时想的是墙上时钟，
//! 不是 UTC。按 UTC 跑会让 UTC+8 的用户在上午 11 点看到备份。
//! 时区偏移通过 `localtime_r` 拿（libc 已经在依赖树里，不额外增重）。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// 0 = 周日
    pub weekday: u32,
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn parts(ts: i64) -> Parts {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Parts {
        year,
        month,
        day,
        hour: (secs / 3600) as u32,
        minute: ((secs % 3600) / 60) as u32,
        second: (secs % 60) as u32,
        // 1970-01-01 是周四；0 代表周日
        weekday: (days.rem_euclid(7) as u32 + 4) % 7,
    }
}

/// 服务器本地时区在 `ts` 时刻的偏移（秒）。拿不到就退回 UTC。
#[cfg(unix)]
pub fn local_offset(ts: i64) -> i64 {
    unsafe {
        let t = ts as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return 0;
        }
        tm.tm_gmtoff as i64
    }
}

/// 非 unix：没有本地时区概念，退化为 UTC。
#[cfg(not(unix))]
pub fn local_offset(_ts: i64) -> i64 {
    0
}

/// 本地时间视图。cron 匹配用它。
pub fn parts_local(ts: i64) -> Parts {
    parts(ts + local_offset(ts))
}

pub fn fmt_iso(ts: i64) -> String {
    let p = parts(ts);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        p.year, p.month, p.day, p.hour, p.minute, p.second
    )
}

pub fn fmt_stamp(ts: i64) -> String {
    let p = parts(ts);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        p.year, p.month, p.day, p.hour, p.minute, p.second
    )
}

/// Howard Hinnant 的 days → civil 算法。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_timestamps() {
        assert_eq!(fmt_iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(fmt_iso(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(fmt_stamp(1_700_000_000), "20231114-221320");
    }

    #[test]
    fn leap_day() {
        let p = parts(1_709_164_800);
        assert_eq!((p.year, p.month, p.day), (2024, 2, 29));
    }

    #[test]
    fn local_parts_are_consistent_with_utc_plus_offset() {
        let ts = 1_700_000_000;
        let off = local_offset(ts);
        let local = parts_local(ts);
        let shifted = parts(ts + off);
        assert_eq!(local.hour, shifted.hour);
        assert_eq!(local.day, shifted.day);
        // 测试机通常是 UTC；无论时区如何，偏移都应在 ±14 小时内
        assert!(off.abs() <= 14 * 3600, "offset={off}");
    }

    #[test]
    fn weekday_is_correct() {
        // 1970-01-01 周四 = 4
        assert_eq!(parts(0).weekday, 4);
        // 2026-11-18 是周三 = 3
        let ts = 1_763_437_200; // 2025-11-18? 用已知值反算
        let _ = ts;
        // 用 2024-01-07（周日）验证
        let sunday = 1_704_585_600;
        assert_eq!(parts(sunday).weekday, 0, "{}", fmt_iso(sunday));
    }
}
