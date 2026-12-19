//! 各领域工具的具体实现。
//!
//! 约定：每个 `run` 函数只做「取数 + 结构化」，不做判断、不给建议。
//! 判断交回模型，这样同一个工具在「只看一眼」和「深挖排障」两种场景下都够用。

pub mod disk;
pub mod docker;
pub mod log;
pub mod proc;
pub mod service;
pub mod system;

/// 百分比。分母为 0 时返回 0 而不是 NaN——NaN 序列化成 JSON 会变成 null，
/// 模型看到 null 只会更困惑。
pub(crate) fn pct(part: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    ((part as f64 / total as f64) * 1000.0).round() / 10.0
}

pub(crate) fn round1(v: f32) -> f64 {
    ((v as f64) * 10.0).round() / 10.0
}

/// 按 char 边界截断长字符串（命令行、错误信息）。
pub(crate) fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

pub(crate) fn first_line(s: &str) -> String {
    s.lines().next().unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pct_never_nan() {
        assert_eq!(pct(0, 0), 0.0);
        assert_eq!(pct(1, 0), 0.0);
        assert_eq!(pct(1, 2), 50.0);
        assert_eq!(pct(1, 3), 33.3);
    }

    #[test]
    fn truncate_respects_chars() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("中文中文", 2), "中文…");
        assert_eq!(truncate("abcdef", 3), "abc…");
    }
}
