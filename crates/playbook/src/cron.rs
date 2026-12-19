//! cron 表达式（五段）。手写而不是引 `cron` crate：
//!
//! - 依赖体积（单二进制是卖点）
//! - 语义要可控：这里只做「下一次什么时候」，不做守护进程那套
//! - 需要中文错误信息，告诉用户第几段错了、范围是多少
//!
//! 支持 `*`、`*/n`、`a`、`a,b,c`、`a-b`、`a-b/n`，以及 `@hourly`
//! `@daily` `@weekly` `@monthly` `@yearly` 五个别名。
//!
//! 星期用 0-7（0 和 7 都是周日），与 Vixie cron 一致。
//! 日与星期的组合语义也照 Vixie：两个都限定时取「或」，一个为 `*` 时看另一个。

use crate::time;
use std::fmt;

#[derive(Clone)]
pub struct CronSpec {
    minute: u64,
    hour: u32,
    dom: u32,
    month: u16,
    dow: u8,
    dom_any: bool,
    dow_any: bool,
    source: String,
}

impl fmt::Debug for CronSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CronSpec({})", self.source)
    }
}

impl CronSpec {
    pub fn parse(expr: &str) -> Result<Self, String> {
        let raw = expr.trim();
        if raw.is_empty() {
            return Err("cron 表达式不能为空".into());
        }
        let lowered = raw.to_ascii_lowercase();
        let expanded = match lowered.as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            "@yearly" | "@annually" => "0 0 1 1 *",
            other => other,
        };

        let f: Vec<&str> = expanded.split_whitespace().collect();
        if f.len() != 5 {
            return Err(format!(
                "cron 需要 5 段（分 时 日 月 周），收到 {} 段：`{raw}`",
                f.len()
            ));
        }

        let minute = field(f[0], 0, 59, "分")?;
        let hour = field(f[1], 0, 23, "时")? as u32;
        let dom = field(f[2], 1, 31, "日")? as u32;
        let month = field(f[3], 1, 12, "月")? as u16;
        let mut dow = field(f[4], 0, 7, "周")? as u8;
        // 7 与 0 都是周日
        if dow & (1 << 7) != 0 {
            dow |= 1;
            dow &= !(1 << 7);
        }

        Ok(Self {
            minute,
            hour,
            dom,
            month,
            dow,
            dom_any: f[2] == "*",
            dow_any: f[4] == "*",
            source: raw.to_string(),
        })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    fn day_matches(&self, day: u32, weekday: u32) -> bool {
        let dom_ok = self.dom & (1 << day) != 0;
        let dow_ok = self.dow & (1 << weekday) != 0;
        match (self.dom_any, self.dow_any) {
            (true, true) => true,
            (true, false) => dow_ok,
            (false, true) => dom_ok,
            (false, false) => dom_ok || dow_ok,
        }
    }

    pub fn matches(&self, ts: i64) -> bool {
        // 本地时间：用户写「3 点」指的是墙上时钟的 3 点
        let p = time::parts_local(ts);
        self.month & (1 << p.month) != 0
            && self.hour & (1 << p.hour) != 0
            && self.minute & (1 << p.minute) != 0
            && self.day_matches(p.day, p.weekday)
    }

    /// 严格晚于 `from` 的下一次触发时间（对齐到整分）。
    ///
    /// 按**本地日**推进：先算出本地日序号，再把「本地零点」换算回 UTC 时间戳，
    /// 然后在这一天里逐分钟扫。每天只取一次时区偏移，所以 5 年跨度的最坏
    /// 情况也只有 1826 次时区查询 + 少量内层循环。
    ///
    /// 不能直接用 UTC 日切分：UTC+8 的「今天」横跨两个 UTC 日，
    /// 拿 UTC 日边界去套本地日期规则会漏掉早上的时间窗。
    pub fn next_after(&self, from: i64) -> Option<i64> {
        let start = (from.div_euclid(60) + 1) * 60;

        // 本地日序号 = 本地时间戳整除一天
        let first_off = time::local_offset(start);
        let first_day = (start + first_off).div_euclid(86_400);

        for day_idx in first_day..(first_day + 366 * 5) {
            // 把「本地日序号」当成 UTC 日解析，得到的正是本地日期
            let p = time::parts(day_idx * 86_400);
            let off = time::local_offset(day_idx * 86_400 - first_off);
            let day_start_utc = day_idx * 86_400 - off;

            if self.month & (1 << p.month) != 0 && self.day_matches(p.day, p.weekday) {
                let mut t = start.max(day_start_utc);
                let day_end = day_start_utc + 86_400;
                while t < day_end {
                    let secs = (t + off).rem_euclid(86_400);
                    let hour = (secs / 3600) as u32;
                    let minute = ((secs % 3600) / 60) as u32;
                    if self.hour & (1 << hour) != 0 && self.minute & (1 << minute) != 0 {
                        return Some(t);
                    }
                    t += 60;
                }
            }
        }
        None
    }
}

fn field(spec: &str, min: u32, max: u32, label: &str) -> Result<u64, String> {
    let mut mask: u64 = 0;

    for part in spec.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("{label} 段有空项：`{spec}`"));
        }

        let (base, step) = match part.split_once('/') {
            Some((b, s)) => {
                let step: u32 = s
                    .parse()
                    .map_err(|_| format!("{label} 段的步长不是数字：`{part}`"))?;
                if step == 0 {
                    return Err(format!("{label} 段的步长不能为 0：`{part}`"));
                }
                (b, step)
            }
            None => (part, 1),
        };

        let (lo, hi) = if base == "*" {
            (min, max)
        } else if let Some((a, b)) = base.split_once('-') {
            let a: u32 = a
                .parse()
                .map_err(|_| format!("{label} 段的起点不是数字：`{part}`"))?;
            let b: u32 = b
                .parse()
                .map_err(|_| format!("{label} 段的终点不是数字：`{part}`"))?;
            if a > b {
                return Err(format!("{label} 段的范围颠倒了：`{part}`"));
            }
            (a, b)
        } else {
            let v: u32 = base
                .parse()
                .map_err(|_| format!("{label} 段不是数字：`{part}`"))?;
            // 单值允许带步长（rare，但 Vixie 兼容）：`5/10` 等价 `5-max/10`
            (v, if step > 1 { max } else { v })
        };

        if lo < min || hi > max {
            return Err(format!("{label} 段取值超出范围 {min}-{max}：`{part}`"));
        }

        let mut v = lo;
        while v <= hi {
            mask |= 1u64 << v;
            v += step;
        }
    }

    if mask == 0 {
        return Err(format!("{label} 段没有匹配任何值：`{spec}`"));
    }
    Ok(mask)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::fmt_iso;

    fn spec(s: &str) -> CronSpec {
        CronSpec::parse(s).unwrap()
    }

    #[test]
    fn rejects_wrong_shape() {
        assert!(CronSpec::parse("").is_err());
        assert!(CronSpec::parse("* * *").unwrap_err().contains("5 段"));
        assert!(CronSpec::parse("* * * * * *").is_err());
    }

    #[test]
    fn rejects_out_of_range_and_bad_steps() {
        assert!(
            CronSpec::parse("60 * * * *")
                .unwrap_err()
                .contains("超出范围")
        );
        assert!(CronSpec::parse("* 24 * * *").is_err());
        assert!(CronSpec::parse("* * 0 * *").is_err(), "日从 1 开始");
        assert!(CronSpec::parse("*/0 * * * *").unwrap_err().contains("步长"));
        assert!(
            CronSpec::parse("10-5 * * * *")
                .unwrap_err()
                .contains("颠倒")
        );
        assert!(
            CronSpec::parse("a * * * *")
                .unwrap_err()
                .contains("不是数字")
        );
    }

    #[test]
    fn aliases_expand() {
        let daily = spec("@daily");
        assert_eq!(daily.source(), "@daily");
        let n = daily.next_after(1_700_000_000).unwrap();
        let p = time::parts_local(n);
        assert_eq!((p.hour, p.minute), (0, 0), "别名要展开成每天零点");
    }

    #[test]
    fn every_minute_matches_everything() {
        let s = spec("* * * * *");
        for ts in [0, 59, 1_700_000_000, 1_763_000_000] {
            assert!(s.matches(ts), "{ts}");
        }
    }

    #[test]
    fn next_after_is_strictly_later() {
        let s = spec("*/5 * * * *");
        assert_eq!(s.next_after(0), Some(300));
        assert_eq!(s.next_after(300), Some(600), "同一分钟不能重复返回");
        assert_eq!(s.next_after(601), Some(900));
    }

    #[test]
    fn hourly_at_minute_zero() {
        let s = spec("0 * * * *");
        let n = s.next_after(1_700_000_000).unwrap();
        assert_eq!(time::parts_local(n).minute, 0);
        assert!(n > 1_700_000_000);
        assert!(n - 1_700_000_000 <= 3600);
    }

    #[test]
    fn daily_at_0300_local() {
        let s = spec("0 3 * * *");
        let n = s.next_after(1_700_000_000).unwrap();
        // 断言的是**本地**时间：用户写 3 点就是墙上的 3 点
        let p = time::parts_local(n);
        assert_eq!((p.hour, p.minute), (3, 0));
        assert_eq!(fmt_iso(n).len(), 20);
    }

    #[test]
    fn weekday_restriction() {
        // 每周一 09:00
        let s = spec("0 9 * * 1");
        let mut t = 1_700_000_000;
        for _ in 0..6 {
            let n = s.next_after(t).unwrap();
            let p = time::parts_local(n);
            assert_eq!(p.weekday, 1, "{} 不是周一（本地时间）", fmt_iso(n));
            assert_eq!((p.hour, p.minute), (9, 0));
            t = n;
        }
    }

    #[test]
    fn sunday_accepts_both_0_and_7() {
        let a = spec("0 12 * * 0");
        let b = spec("0 12 * * 7");
        let t = 1_700_000_000;
        assert_eq!(a.next_after(t), b.next_after(t));
    }

    #[test]
    fn dom_and_dow_are_ored_when_both_restricted() {
        // 每月 1 号 或 每周一 —— 取并集
        let s = spec("0 0 1 * 1");
        let mut t = 1_700_000_000;
        let mut hits = Vec::new();
        for _ in 0..6 {
            let n = s.next_after(t).unwrap();
            let p = time::parts_local(n);
            assert!(p.day == 1 || p.weekday == 1, "{}", fmt_iso(n));
            hits.push(n);
            t = n;
        }
        assert!(hits.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn dom_only_when_dow_is_star() {
        let s = spec("0 0 15 * *");
        let n = s.next_after(1_700_000_000).unwrap();
        assert_eq!(time::parts_local(n).day, 15);
    }

    #[test]
    fn leap_day_is_found_within_five_years() {
        let s = spec("0 0 29 2 *");
        let n = s.next_after(1_700_000_000).expect("五年内应有 2 月 29 日");
        let p = time::parts_local(n);
        assert_eq!((p.month, p.day), (2, 29));
    }

    #[test]
    fn impossible_date_returns_none() {
        assert_eq!(spec("0 0 31 2 *").next_after(1_700_000_000), None);
    }

    #[test]
    fn step_and_range_combine() {
        let s = spec("10-30/10 * * * *");
        assert!(s.matches(600)); // :10
        assert!(s.matches(1200)); // :20
        assert!(s.matches(1800)); // :30
        assert!(!s.matches(2400)); // :40
    }
}
