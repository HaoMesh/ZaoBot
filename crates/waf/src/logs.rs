//! `block.log` 的行解析与统计。
//!
//! 行格式由 [`crate::generate::LOG_FORMAT`] 产生，也与 S-03 fail2ban 的
//! `zaobot-waf` filter 逐字对齐：
//!
//! ```text
//! $time_iso8601 \t $remote_addr \t $host \t "$request" \t $status \t $waf_rule \t "$http_user_agent"
//! ```
//!
//! UA 里会有空格和引号，request 里也可能出现引号，所以**不能**简单
//! `split('\t')` 后按位置取值。本模块的规则是：一个引号字段的结束，是
//! 「后面紧跟制表符（或行尾）」的那个引号；被反斜杠转义（nginx 的 `\"`）
//! 的引号不算。这样即使 UA 里裸着引号，也能正确找到最后一个字段。
//!
//! 解析失败返回 `None`，统计跳过——坏行不该让整页统计 500。

use std::collections::BTreeMap;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// 一条拦截记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockEntry {
    pub at: String,
    pub ip: String,
    pub host: String,
    pub request: String,
    pub status: u16,
    pub rule: String,
    pub user_agent: String,
}

/// 一条 Top 路径：站点 + 去掉查询串的路径 + 命中规则 + 次数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathHit {
    pub host: String,
    pub path: String,
    pub rule: String,
    pub count: u64,
}

/// 拦截统计。字段顺序即 JSON 输出顺序。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WafStats {
    /// `at` 的日期前缀等于「该记录自身时区偏移下的今天」的条数。
    ///
    /// 每条 `$time_iso8601` 自带偏移（`+08:00` / `Z`）。用一个统一的 UTC 日期
    /// 去比会在服务器时区非 UTC 时把「今日拦截」算错：+08 的凌晨记录会被
    /// 算进 UTC 的昨天。这里对**每条记录**用它的偏移把 `now_unix` 换算成当地
    /// 日期，再与 `at` 的前 10 字符比较；无偏移或解析失败按 UTC 处理。
    pub today: u64,
    /// 全部成功解析的行数
    pub total: u64,
    /// `now_unix` 之前 3600 秒内（含边界）的条数
    pub last_hour: u64,
    /// 按规则计数，降序；同数按规则名升序
    pub by_rule: Vec<(String, u64)>,
    /// 前 10 个 IP，降序；同数按 IP 升序
    pub top_ips: Vec<(String, u64)>,
    /// 前 10 个 (host, path, rule)，降序；同数按 host/path/rule 升序
    pub top_paths: Vec<PathHit>,
    /// 固定 24 桶：`[0]` 是 23 小时前，`[23]` 是当前小时
    pub trend_24h: Vec<u64>,
}

/// 解析一行。结构（时间、IP、引号字段、状态码）任一处不合格式就返回 `None`。
pub fn parse_line(line: &str) -> Option<BlockEntry> {
    let line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return None;
    }

    let (at, rest) = split_tab(line)?;
    let (ip, rest) = split_tab(rest)?;
    let (host, rest) = split_tab(rest)?;
    if at.is_empty() || host.is_empty() {
        return None;
    }
    parse_iso_ts(at)?;
    if ip.parse::<IpAddr>().is_err() {
        return None;
    }

    let (request, rest) = take_quoted(rest)?;
    let rest = rest.strip_prefix('\t')?;
    let (status, rest) = split_tab(rest)?;
    let (rule, rest) = split_tab(rest)?;
    let (user_agent, tail) = take_quoted(rest)?;
    if !tail.is_empty() {
        return None;
    }
    let status: u16 = status.parse().ok()?;

    Some(BlockEntry {
        at: at.to_string(),
        ip: ip.to_string(),
        host: host.to_string(),
        request,
        status,
        rule: rule.to_string(),
        user_agent,
    })
}

/// 统计一批行。`unix` 时间统一用 `now_unix`，便于测试跨日/跨小时边界。
pub fn summarize(lines: &[&str], now_unix: i64) -> WafStats {
    let now_hour = now_unix.div_euclid(3600);
    let mut stats = WafStats {
        trend_24h: vec![0; 24],
        ..Default::default()
    };
    let mut by_rule: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_ip: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_path: BTreeMap<(String, String, String), u64> = BTreeMap::new();

    for line in lines {
        let Some(entry) = parse_line(line) else {
            continue;
        };
        stats.total += 1;
        // 「今天」按记录自己的时区偏移算：+08 的 00:30 是它的当地今天，
        // 即使此刻 UTC 还在前一天。
        let offset = offset_secs(&entry.at).unwrap_or(0);
        let local_today = date_prefix(now_unix + offset);
        if entry.at.get(..10) == Some(local_today.as_str()) {
            stats.today += 1;
        }
        if let Some(ts) = parse_iso_ts(&entry.at) {
            if ts <= now_unix && now_unix - ts <= 3600 {
                stats.last_hour += 1;
            }
            let diff = now_hour - ts.div_euclid(3600);
            if (0..24).contains(&diff) {
                stats.trend_24h[(23 - diff) as usize] += 1;
            }
        }
        if let Some(path) = request_path(&entry.request) {
            *by_path
                .entry((entry.host.clone(), path, entry.rule.clone()))
                .or_insert(0) += 1;
        }
        *by_rule.entry(entry.rule).or_insert(0) += 1;
        *by_ip.entry(entry.ip).or_insert(0) += 1;
    }

    stats.by_rule = sort_counts(by_rule);
    stats.top_ips = sort_counts(by_ip).into_iter().take(10).collect();
    stats.top_paths = top_path_hits(by_path);
    stats
}

/// 路径最多的字符数（按字符而非字节截断）。
const MAX_PATH_CHARS: usize = 512;

/// 从请求行取路径：第二个 token 为 target，须以 `/` 开头；
/// 截断 `?` / `#` 之后的内容，再按 512 字符截断。取不到返回 `None`。
fn request_path(request: &str) -> Option<String> {
    let target = request.split_whitespace().nth(1)?;
    if !target.starts_with('/') {
        return None;
    }
    let path = match target.find(['?', '#']) {
        Some(end) => &target[..end],
        None => target,
    };
    Some(path.chars().take(MAX_PATH_CHARS).collect())
}

/// 次数降序；同数按 host/path/rule 升序；最多 10 条。
fn top_path_hits(counts: BTreeMap<(String, String, String), u64>) -> Vec<PathHit> {
    let mut hits: Vec<PathHit> = counts
        .into_iter()
        .map(|((host, path, rule), count)| PathHit {
            host,
            path,
            rule,
            count,
        })
        .collect();
    hits.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.host.cmp(&b.host))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.rule.cmp(&b.rule))
    });
    hits.truncate(10);
    hits
}

fn sort_counts(map: BTreeMap<String, u64>) -> Vec<(String, u64)> {
    let mut out: Vec<(String, u64)> = map.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    out
}

fn split_tab(s: &str) -> Option<(&str, &str)> {
    s.split_once('\t')
}

/// 取一个以 `"` 开头的字段。结束引号 = 后面紧跟 `\t` 或行尾的那个引号；
/// `\"` 与 `\\` 是转义，不算结束。返回解码后的内容与剩余部分。
fn take_quoted(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => {
                let next = bytes.get(i + 1).copied();
                if next.is_none() || next == Some(b'\t') {
                    return Some((unescape(&s[1..i]), &s[i + 1..]));
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    None
}

/// nginx 只转义 `"` 与 `\`（其余控制字符写成 `\xXX`，原样保留）。
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// 解析 nginx `$time_iso8601` 的尾部偏移。`Z`/空 = 0，非法返回 `None`。
fn offset_secs(at: &str) -> Option<i64> {
    let rest = at.get(19..)?;
    if rest.is_empty() || rest == "Z" {
        return Some(0);
    }
    let sign = match rest.as_bytes().first() {
        Some(b'+') => 1,
        Some(b'-') => -1,
        _ => return None,
    };
    let hhmm = &rest[1..];
    let (oh, om) = if hhmm.len() == 5 && hhmm.as_bytes()[2] == b':' {
        (
            digits(hhmm.as_bytes(), 0, 2)?,
            digits(hhmm.as_bytes(), 3, 5)?,
        )
    } else if hhmm.len() == 4 {
        (
            digits(hhmm.as_bytes(), 0, 2)?,
            digits(hhmm.as_bytes(), 2, 4)?,
        )
    } else {
        return None;
    };
    if oh > 23 || om > 59 {
        return None;
    }
    Some(sign * (oh * 3600 + om * 60))
}

/// 解析 nginx `$time_iso8601`（`YYYY-MM-DDTHH:MM:SS(+|-)HH:MM`，也接受 `Z`）。
fn parse_iso_ts(at: &str) -> Option<i64> {
    let bytes = at.as_bytes();
    if bytes.len() < 19 || !at.is_ascii() {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(bytes, 0, 4)?;
    let month = digits(bytes, 5, 7)?;
    let day = digits(bytes, 8, 10)?;
    let hour = digits(bytes, 11, 13)?;
    let minute = digits(bytes, 14, 16)?;
    let second = digits(bytes, 17, 19)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let days = days_from_civil(year, month as u32, day as u32);
    // 2026-02-30 之类不能靠范围检查发现：用反算校验日期真实存在。
    if civil_from_days(days) != (year, month as u32, day as u32) {
        return None;
    }

    let offset = offset_secs(at)?;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - offset)
}

fn digits(bytes: &[u8], start: usize, end: usize) -> Option<i64> {
    let part = bytes.get(start..end)?;
    if !part.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(
        part.iter()
            .fold(0i64, |acc, &digit| acc * 10 + i64::from(digit - b'0')),
    )
}

/// 1970-01-01 起的天数（Howard Hinnant 的 `days_from_civil`）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * i64::from(mp) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// `days_from_civil` 的逆运算。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

/// 任意 unix 时间（已按记录偏移平移）对应的日期前缀。
fn date_prefix(ts: i64) -> String {
    let (year, month, day) = civil_from_days(ts.div_euclid(86_400));
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: &str = "2026-11-20T12:34:56+08:00";

    fn line(at: &str, ip: &str, request: &str, status: &str, rule: &str, ua: &str) -> String {
        format!("{at}\t{ip}\texample.com\t\"{request}\"\t{status}\t{rule}\t\"{ua}\"")
    }

    fn ts(at: &str) -> i64 {
        parse_iso_ts(at).unwrap_or_else(|| panic!("{at} 应能解析"))
    }

    // ---------- 解析 ----------

    #[test]
    fn parses_a_normal_line() {
        let text = line(
            AT,
            "203.0.113.9",
            "GET /admin HTTP/1.1",
            "403",
            "signature",
            "sqlmap/1.7.2",
        );
        let entry = parse_line(&text).unwrap();
        assert_eq!(entry.at, AT);
        assert_eq!(entry.ip, "203.0.113.9");
        assert_eq!(entry.host, "example.com");
        assert_eq!(entry.request, "GET /admin HTTP/1.1");
        assert_eq!(entry.status, 403);
        assert_eq!(entry.rule, "signature");
        assert_eq!(entry.user_agent, "sqlmap/1.7.2");
    }

    #[test]
    fn ua_with_spaces_is_kept_whole() {
        let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko)";
        let text = line(AT, "198.51.100.7", "GET / HTTP/1.1", "403", "ua", ua);
        assert_eq!(parse_line(&text).unwrap().user_agent, ua);
    }

    #[test]
    fn ua_with_bare_quotes_is_not_truncated() {
        let ua = r#"curl/8.0 "weird" agent"#;
        let text = line(AT, "198.51.100.7", "GET / HTTP/1.1", "403", "ua", ua);
        assert_eq!(parse_line(&text).unwrap().user_agent, ua);
    }

    #[test]
    fn escaped_quotes_are_decoded_in_request_and_ua() {
        let text = format!(
            "{AT}\t203.0.113.9\texample.com\t\"GET /x?q=\\\"a b\\\" HTTP/1.1\"\t403\tsignature\t\"say \\\"hi\\\"\""
        );
        let entry = parse_line(&text).unwrap();
        assert_eq!(entry.request, r#"GET /x?q="a b" HTTP/1.1"#);
        assert_eq!(entry.user_agent, r#"say "hi""#);
    }

    #[test]
    fn request_with_a_raw_quote_is_found_by_the_tab_boundary() {
        // 裸引号后面是空格，不是 tab，所以不是字段结束。
        let text = format!(
            "{AT}\t203.0.113.9\texample.com\t\"GET /a\"b HTTP/1.1\"\t403\tsignature\t\"ua\""
        );
        let entry = parse_line(&text).unwrap();
        assert_eq!(entry.request, r#"GET /a"b HTTP/1.1"#);
        assert_eq!(entry.user_agent, "ua");
    }

    #[test]
    fn ipv6_and_empty_ua_are_accepted() {
        let text = line(AT, "2001:db8::1", "GET / HTTP/1.1", "403", "uri", "");
        let entry = parse_line(&text).unwrap();
        assert_eq!(entry.ip, "2001:db8::1");
        assert_eq!(entry.user_agent, "");
    }

    #[test]
    fn trailing_carriage_return_is_ignored() {
        let text = format!(
            "{}\r\n",
            line(AT, "203.0.113.9", "GET / HTTP/1.1", "403", "ext", "ua")
        );
        assert!(parse_line(&text).is_some());
    }

    #[test]
    fn malformed_lines_are_skipped_without_panicking() {
        let bad: Vec<String> = vec![
            String::new(),
            "   ".to_string(),
            "2026-11-20T12:34:56+08:00\t203.0.113.9\texample.com".to_string(),
            line(
                "not-a-time",
                "203.0.113.9",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(AT, "not-an-ip", "GET / HTTP/1.1", "403", "ua", "x"),
            line(AT, "203.0.113.9", "GET / HTTP/1.1", "4o3", "ua", "x"),
            line(AT, "203.0.113.9", "GET / HTTP/1.1", "403", "ua", "x") + "junk",
            format!("{AT}\t203.0.113.9\t\t\"GET / HTTP/1.1\"\t403\tua\t\"x\""),
            format!("{AT}\t203.0.113.9\texample.com\tGET / HTTP/1.1\t403\tua\t\"x\""),
            format!("{AT}\t203.0.113.9\texample.com\t\"GET / HTTP/1.1\t403\tua\t\"x\""),
            format!("{AT}\t203.0.113.9\texample.com\t\"GET / HTTP/1.1\"\t403\tua\t\"x"),
        ];
        for text in bad {
            assert!(parse_line(&text).is_none(), "不该解析：{text:?}");
        }
    }

    #[test]
    fn timestamps_convert_correctly() {
        assert_eq!(ts("1970-01-01T00:00:00Z"), 0);
        assert_eq!(ts("1970-01-01T00:00:00+00:00"), 0);
        assert_eq!(ts("1970-01-01T08:00:00+08:00"), 0);
        assert_eq!(ts("1970-01-01T00:00:01Z"), 1);
        assert!(parse_iso_ts("2026-02-30T00:00:00Z").is_none());
        assert!(parse_iso_ts("2026-11-20T24:00:00Z").is_none());
    }

    #[test]
    fn utc_date_prefix_is_utc() {
        assert_eq!(date_prefix(0), "1970-01-01");
        assert_eq!(date_prefix(ts("2026-11-20T23:59:59Z")), "2026-11-20");
        assert_eq!(date_prefix(ts("2026-11-21T00:00:00Z")), "2026-11-21");
    }

    // ---------- 统计 ----------

    #[test]
    fn empty_input_yields_zeroes_and_24_buckets() {
        let stats = summarize(&[], ts("2026-11-20T12:00:00Z"));
        assert_eq!(stats.total, 0);
        assert_eq!(stats.today, 0);
        assert_eq!(stats.last_hour, 0);
        assert!(stats.by_rule.is_empty());
        assert!(stats.top_ips.is_empty());
        assert_eq!(stats.trend_24h.len(), 24);
        assert!(stats.trend_24h.iter().all(|n| *n == 0));
    }

    #[test]
    fn today_is_compared_by_date_prefix() {
        let now = ts("2026-11-20T00:30:00Z");
        let rows = [
            line(
                "2026-11-20T00:00:00Z",
                "1.1.1.1",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-19T23:59:59Z",
                "1.1.1.2",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            // 前缀是 2026-11-20；按它自己的 +08 偏移，此刻当地也是 11-20 08:30。
            line(
                "2026-11-20T01:00:00+08:00",
                "1.1.1.3",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 3);
        assert_eq!(stats.today, 2);
    }

    #[test]
    fn today_respects_each_records_own_offset() {
        // 此刻 UTC 还是 11-20 16:30，但 +08 的当地已经是 11-21 00:30。
        // 一条 +08 的 00:10 记录属于它的「今天」；按旧逻辑（统一比 UTC 日期）
        // 会被漏掉。
        let now = ts("2026-11-20T16:30:00Z");
        let rows = [
            line(
                "2026-11-21T00:10:00+08:00",
                "1.1.1.1",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            // 同一时刻的 UTC 记录仍按 UTC 日期 11-20 算「今天」：它的当地就是 UTC。
            line(
                "2026-11-20T16:30:00Z",
                "1.1.1.2",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            // 负偏移：记录当地是 11-20 11:30，此刻当地也是 11-20 11:30。
            line(
                "2026-11-20T11:30:00-05:00",
                "1.1.1.3",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 3);
        assert_eq!(stats.today, 3, "每条记录都应按自己的偏移算当地日期");
    }

    #[test]
    fn today_handles_a_plus8_record_at_2330() {
        // +08 的 23:30 在 UTC 是 15:30 同一天；把 now 放在 UTC 次日凌晨
        // （当地已是次日 09:00）时，它属于「昨天」，不该算今日。
        let now = ts("2026-11-21T01:00:00Z");
        let rows = [line(
            "2026-11-20T23:30:00+08:00",
            "1.1.1.1",
            "GET / HTTP/1.1",
            "403",
            "ua",
            "x",
        )];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        assert_eq!(summarize(&refs, now).today, 0, "当地已跨日，不该算今日");

        // now 落在当地同一天的 23:45（UTC 15:45），则计入。
        let now = ts("2026-11-20T15:45:00Z");
        assert_eq!(summarize(&refs, now).today, 1);
    }

    #[test]
    fn mixed_offsets_never_panic() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [
            line(
                "2026-11-20T20:00:00+08:00",
                "1.1.1.1",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T07:00:00-05:00",
                "1.1.1.2",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T12:00:00Z",
                "1.1.1.3",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            // 偏移写坏了：parse_line 仍接受时间？这里用合法 ISO 但偏移非法，
            // parse_line 会拒绝，统计跳过，不 panic。
            line(
                "2026-11-20T12:00:00+99:99",
                "1.1.1.4",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 3, "非法偏移的行整条跳过");
        assert_eq!(stats.today, 3);
    }

    #[test]
    fn last_hour_includes_the_boundary_and_excludes_the_future() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [
            line(
                "2026-11-20T12:00:00Z",
                "1.1.1.1",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T11:00:00Z",
                "1.1.1.2",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T10:59:59Z",
                "1.1.1.3",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T12:00:01Z",
                "1.1.1.4",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        assert_eq!(summarize(&refs, now).last_hour, 2);
    }

    #[test]
    fn top_ips_are_sorted_and_capped_at_ten() {
        let now = ts("2026-11-20T12:00:00Z");
        let mut rows = Vec::new();
        for i in 0..12 {
            let ip = format!("10.0.0.{i}");
            for _ in 0..=i {
                rows.push(line(AT, &ip, "GET / HTTP/1.1", "403", "ua", "x"));
            }
        }
        // 让 10.0.0.11 与 10.0.0.10 同数，验证同数按 IP 升序。
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.top_ips.len(), 10);
        assert_eq!(stats.top_ips[0], ("10.0.0.11".to_string(), 12));
        assert_eq!(stats.top_ips[1], ("10.0.0.10".to_string(), 11));
        assert_eq!(stats.top_ips[9], ("10.0.0.2".to_string(), 3));
    }

    #[test]
    fn by_rule_is_sorted_by_count_then_name() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [("signature", 3), ("ua", 3), ("ext", 1), ("uri", 2)]
            .into_iter()
            .flat_map(|(rule, n)| {
                (0..n).map(move |_| line(AT, "1.1.1.1", "GET / HTTP/1.1", "403", rule, "x"))
            })
            .collect::<Vec<_>>();
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(
            stats.by_rule,
            vec![
                ("signature".to_string(), 3),
                ("ua".to_string(), 3),
                ("uri".to_string(), 2),
                ("ext".to_string(), 1),
            ]
        );
    }

    #[test]
    fn trend_24h_is_indexed_by_hour_with_current_at_23() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [
            line(
                "2026-11-20T12:00:00Z",
                "1.1.1.1",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T12:59:59Z",
                "1.1.1.2",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T11:00:00Z",
                "1.1.1.3",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-20T10:30:00Z",
                "1.1.1.4",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-19T13:00:00Z",
                "1.1.1.5",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
            line(
                "2026-11-19T12:00:00Z",
                "1.1.1.6",
                "GET / HTTP/1.1",
                "403",
                "ua",
                "x",
            ),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.trend_24h[23], 2);
        assert_eq!(stats.trend_24h[22], 1);
        assert_eq!(stats.trend_24h[21], 1);
        assert_eq!(stats.trend_24h[0], 1);
        assert_eq!(stats.trend_24h.iter().sum::<u64>(), 5);
    }

    #[test]
    fn three_hundred_lines_all_count() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows: Vec<String> = (0..300)
            .map(|i| {
                line(
                    "2026-11-20T12:00:00Z",
                    "203.0.113.9",
                    "GET /admin HTTP/1.1",
                    "403",
                    if i % 2 == 0 { "signature" } else { "ua" },
                    "sqlmap/1.7",
                )
            })
            .collect();
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 300);
        assert_eq!(stats.today, 300);
        assert_eq!(stats.last_hour, 300);
        assert_eq!(stats.trend_24h[23], 300);
        assert_eq!(
            stats.by_rule,
            vec![("signature".to_string(), 150), ("ua".to_string(), 150)]
        );
    }

    #[test]
    fn bad_lines_are_ignored_in_stats() {
        let now = ts("2026-11-20T12:00:00Z");
        let good = line(AT, "203.0.113.9", "GET / HTTP/1.1", "403", "ua", "x");
        let refs = [
            good.as_str(),
            "",
            "garbage",
            "2026-11-20T12:00:00Z\t1.1.1.1",
        ];
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 1);
        assert_eq!(stats.top_ips, vec![("203.0.113.9".to_string(), 1)]);
    }

    // ---------- Top 路径 ----------

    fn line_for_host(host: &str, request: &str, rule: &str) -> String {
        format!("{AT}\t203.0.113.9\t{host}\t\"{request}\"\t403\t{rule}\t\"x\"")
    }

    #[test]
    fn top_paths_aggregate_by_host_path_rule_and_strip_query() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [
            line(
                AT,
                "1.1.1.1",
                "GET /a/b?q=1 HTTP/1.1",
                "403",
                "signature",
                "x",
            ),
            line(
                AT,
                "1.1.1.2",
                "GET /a/b?q=2 HTTP/1.1",
                "403",
                "signature",
                "x",
            ),
            line(
                AT,
                "1.1.1.3",
                "GET /a/b#frag HTTP/1.1",
                "403",
                "signature",
                "x",
            ),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(
            stats.top_paths,
            vec![PathHit {
                host: "example.com".to_string(),
                path: "/a/b".to_string(),
                rule: "signature".to_string(),
                count: 3,
            }]
        );
        assert!(!stats.top_paths[0].path.contains('?'));
        assert!(!stats.top_paths[0].path.contains('#'));
    }

    #[test]
    fn top_paths_split_by_rule() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [
            line(AT, "1.1.1.1", "GET /admin HTTP/1.1", "403", "uri", "x"),
            line(
                AT,
                "1.1.1.2",
                "GET /admin HTTP/1.1",
                "403",
                "signature",
                "x",
            ),
            line(AT, "1.1.1.3", "GET /admin HTTP/1.1", "403", "uri", "x"),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.top_paths.len(), 2);
        assert_eq!(stats.top_paths[0].rule, "uri");
        assert_eq!(stats.top_paths[0].path, "/admin");
        assert_eq!(stats.top_paths[0].count, 2);
        assert_eq!(stats.top_paths[1].rule, "signature");
        assert_eq!(stats.top_paths[1].count, 1);
    }

    #[test]
    fn top_paths_sorted_and_capped_at_ten() {
        let now = ts("2026-11-20T12:00:00Z");
        let mut rows = Vec::new();
        for _ in 0..5 {
            rows.push(line_for_host("c.example.com", "GET /top HTTP/1.1", "sig"));
        }
        // 同数时先按 host 升序，再按 rule 升序。
        for host in ["b.example.com", "a.example.com"] {
            for _ in 0..2 {
                rows.push(line_for_host(host, "GET /same HTTP/1.1", "sig"));
            }
        }
        for _ in 0..2 {
            rows.push(line_for_host("a.example.com", "GET /same HTTP/1.1", "aaa"));
        }
        // 8 条单次路径：与上面的 4 个键共 12 个，截断后应丢掉 /s06、/s07。
        for i in 0..8 {
            rows.push(line_for_host(
                "d.example.com",
                &format!("GET /s{i:02} HTTP/1.1"),
                "sig",
            ));
        }
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        let got: Vec<(&str, &str, &str, u64)> = stats
            .top_paths
            .iter()
            .map(|h| (h.host.as_str(), h.path.as_str(), h.rule.as_str(), h.count))
            .collect();
        assert_eq!(
            got,
            vec![
                ("c.example.com", "/top", "sig", 5),
                ("a.example.com", "/same", "aaa", 2),
                ("a.example.com", "/same", "sig", 2),
                ("b.example.com", "/same", "sig", 2),
                ("d.example.com", "/s00", "sig", 1),
                ("d.example.com", "/s01", "sig", 1),
                ("d.example.com", "/s02", "sig", 1),
                ("d.example.com", "/s03", "sig", 1),
                ("d.example.com", "/s04", "sig", 1),
                ("d.example.com", "/s05", "sig", 1),
            ]
        );
    }

    #[test]
    fn top_paths_skip_targets_not_starting_with_slash() {
        let now = ts("2026-11-20T12:00:00Z");
        let rows = [
            // 完整 URL / 缺 target / 空请求：都不进 top_paths。
            line(
                AT,
                "1.1.1.1",
                "GET http://example.com/x HTTP/1.1",
                "403",
                "uri",
                "x",
            ),
            line(AT, "1.1.1.2", "GET", "403", "ua", "x"),
            line(AT, "1.1.1.3", "", "403", "ext", "x"),
            line(AT, "1.1.1.4", "GET /ok HTTP/1.1", "403", "signature", "x"),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 4, "坏 target 的行仍然计入 total");
        assert_eq!(
            stats.by_rule,
            vec![
                ("ext".to_string(), 1),
                ("signature".to_string(), 1),
                ("ua".to_string(), 1),
                ("uri".to_string(), 1),
            ]
        );
        assert_eq!(stats.top_ips.len(), 4);
        assert_eq!(stats.top_ips.iter().map(|(_, n)| n).sum::<u64>(), 4);
        assert_eq!(stats.top_paths.len(), 1);
        assert_eq!(stats.top_paths[0].path, "/ok");
    }

    #[test]
    fn top_paths_truncate_long_paths_to_512_chars() {
        let now = ts("2026-11-20T12:00:00Z");
        let long_path = format!("/{}", "测".repeat(600));
        let row = line(
            AT,
            "1.1.1.1",
            &format!("GET {long_path} HTTP/1.1"),
            "403",
            "uri",
            "x",
        );
        let stats = summarize(&[row.as_str()], now);
        assert_eq!(stats.top_paths.len(), 1);
        let path = &stats.top_paths[0].path;
        assert_eq!(path.chars().count(), 512, "按字符而不是字节截断");
        assert_eq!(path, &format!("/{}", "测".repeat(511)));
    }

    #[test]
    fn empty_input_has_no_top_paths() {
        let stats = summarize(&[], ts("2026-11-20T12:00:00Z"));
        assert!(stats.top_paths.is_empty());
        assert!(WafStats::default().top_paths.is_empty());
    }

    #[test]
    fn top_paths_keep_existing_stats_semantics() {
        let now = ts(AT);
        let rows = [
            line(
                AT,
                "1.1.1.1",
                "GET /a?q=1 HTTP/1.1",
                "403",
                "signature",
                "x",
            ),
            line(
                AT,
                "1.1.1.1",
                "GET /a?q=2 HTTP/1.1",
                "403",
                "signature",
                "x",
            ),
            line(AT, "1.1.1.2", "POST /b HTTP/1.1", "403", "ua", "x"),
        ];
        let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
        let stats = summarize(&refs, now);
        assert_eq!(stats.total, 3);
        assert_eq!(stats.today, 3);
        assert_eq!(stats.last_hour, 3);
        assert_eq!(
            stats.by_rule,
            vec![("signature".to_string(), 2), ("ua".to_string(), 1)]
        );
        assert_eq!(
            stats.top_ips,
            vec![("1.1.1.1".to_string(), 2), ("1.1.1.2".to_string(), 1)]
        );
        assert_eq!(stats.trend_24h[23], 3);
        assert_eq!(stats.trend_24h.iter().sum::<u64>(), 3);
        assert_eq!(stats.top_paths.len(), 2);
    }
}
