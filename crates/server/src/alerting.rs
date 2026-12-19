//! 告警评估器（M19-03 / ADR-020 决策二与五；R-19b 增加安全事件指标）。
//!
//! 每 60 秒评估一次。系统指标读**已入库的采样点**；事件指标
//! （`login_failed` / `login_new_ip` / `waf_block` / `security_change`）只读
//! 审计表与 WAF `block.log`，按规则 `duration_min` 做滚动窗口计数，不建游标、
//! 不做 DB 迁移。SSH 登录事件（`ssh_login_failed` / `ssh_login_success`）用
//! 注入的执行器以固定 argv 读 `journalctl -u ssh -u sshd -u sshd-session`，
//! 同样按窗口计数；journal 不可用时按 0 计（见 `ssh_login_count`），让已经
//! 触发的规则仍能恢复。`cert_days_left`（R-21a C4）只读证书库，取**可用**证书的
//! 最小剩余天数；没有可用证书时无样本、规则本轮跳过。`disk_health` /
//! `disk_temp`（C28-01）复用 `routes_disks::probe_health` 的 SMART 快照，
//! 最多每 15 分钟探测一次；快照不可用或没有可判定样本时同样跳过本轮。
//! 评估是「读历史 + 发通知」，与采样器（写）的失败模式不同，所以放在
//! server 而不是 sampler（ADR-020 决策五）。
//!
//! 状态迁移本身在 [`zaobot_core::db::Db::apply_alert_transition`] 的一个
//! IMMEDIATE 事务里完成，**提交之后**才调发送器——这就是「先写库再发通知」。
//! 发送失败不回退状态，只写一条 `alert_events(kind='error')`。
//!
//! 时钟是注入的（`Arc<dyn Fn() -> i64>`），测试里拨快，不真的等 10 分钟。
//! 单条规则出错只 `warn!`，本轮其它规则照常评估，循环不退出。
//!
//! 查询边界（无新索引）：审计窗口最多 2000 行；新 IP 历史只看窗口前 90 天、
//! 最多 500 条成功登录；WAF 日志只读最后 512 KiB。安全变更只认内置安全剧本、
//! WAF 设置与 IP 白名单变更。
//!

use crate::http_guard::ALLOW_CIDRS_KEY;
use crate::webhook::{self, AlertEvent, Notifier};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use zaobot_core::db::{AlertNotify, AlertRuleRow, Db};
use zaobot_core::model::AuditEntry;
use zaobot_tools::{CmdSpec, CommandRunner};

/// 评估周期（ADR-020 决策五：每 60 秒）。
pub const EVAL_INTERVAL_SECS: u64 = 60;
const MINUTE_SECS: i64 = 60;
/// 恢复通知里的「峰值」窗口上限：没有 firing_since 时最多回看 24 小时。
const PEAK_LOOKBACK_SECS: i64 = 86_400;
/// 事件指标每轮最多读取的审计行数。没有为 `(action, ts)` 建索引，靠
/// `idx_audit_ts` 的 `ts` 范围 + `LIMIT` 约束代价；超过上限的窗口按「至少
/// 这么多条」处理（见报告「查询边界」）。
const EVENT_AUDIT_SCAN_LIMIT: u32 = 2_000;
/// 新 IP 判定只看窗口开始前 90 天、最多 500 条成功登录。更早的历史或第 501
/// 条之前的 IP 会被当成新 IP（NAT/CGNAT 之外的一种已知误报）。
const LOGIN_HISTORY_LOOKBACK_SECS: i64 = 90 * 24 * 3600;
const LOGIN_HISTORY_LIMIT: u32 = 500;
/// `block.log` 只读尾部，避免无轮转日志被整文件读入内存。
const WAF_TAIL_BYTES: u64 = 512 * 1024;
/// sshd journal 查询的固定限额：10 秒超时、stdout 256 KiB 上限。
/// 60 秒评估周期下，一条卡住的 `journalctl` 不能拖住整个评估循环。
const SSH_JOURNAL_TIMEOUT_SECS: u64 = 10;
const SSH_JOURNAL_MAX_OUTPUT: usize = 256 * 1024;
/// 证书剩余天数的取整基数；用 `div_euclid` 向下取整，已过期为负数。
const CERT_DAY_SECS: i64 = 86_400;
/// 磁盘健康快照的缓存时长。`smartctl` 每盘都要 spawn 一次，60 秒评估周期
/// 下不能每轮都探测；15 分钟与页面的新鲜度预期一致。
const HEALTH_CACHE_TTL_SECS: i64 = 900;
/// 安全变更只认这些内置剧本（与 `crates/playbook/src/builtin.rs` 对齐）。
/// 用精确 ID 而不是前缀，避免把用户导入的 `ssh_*` 自定义剧本算进来。
const SECURITY_PLAYBOOKS: &[&str] = &[
    "firewall_allow",
    "firewall_deny",
    "firewall_delete",
    "firewall_enable",
    "firewall_disable",
    "ssh_harden",
    "ssh_port_set",
    "ssh_key_add",
    "ssh_key_remove",
    "fail2ban_enable",
    "fail2ban_disable",
    "fail2ban_ban",
    "fail2ban_unban",
    "fail2ban_trusted",
    "waf_apply",
    "waf_disable",
];

pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// 评估器。生产路径由 [`spawn`] 构造，测试可以直接 `new` 并注入 stub 发送器
/// 与时钟。
pub struct Evaluator {
    db: Db,
    notifier: Arc<dyn Notifier>,
    now: Clock,
    /// 负载指标是 `load1 / cpu_count`。做成字段是为了测试构造「4 核」场景。
    cpu_count: u32,
    /// WAF 拦截日志。测试可换到临时目录；生产由 `data_dir` 拼出。
    block_log: Option<PathBuf>,
    /// SMART 探测执行器。`None`（测试直接 `new`）时磁盘指标本轮跳过；
    /// 生产由 [`system`] 注入，与页面共用同一个 `CommandRunner`。
    runner: Option<Arc<dyn CommandRunner>>,
    /// 磁盘健康快照缓存：`(探测时刻, probe_health 的完整响应)`。
    /// TTL 见 [`HEALTH_CACHE_TTL_SECS`]；多条磁盘规则共用一次探测。
    health_cache: tokio::sync::Mutex<Option<(i64, Value)>>,
}

impl Evaluator {
    pub fn new(db: Db, notifier: Arc<dyn Notifier>, now: Clock, cpu_count: u32) -> Self {
        Self {
            db,
            notifier,
            now,
            cpu_count: cpu_count.max(1),
            block_log: None,
            runner: None,
            health_cache: tokio::sync::Mutex::new(None),
        }
    }

    /// 接入 SMART 探测执行器。生产在 [`system`] 里设置；测试注入 `MockRunner`。
    pub fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> Self {
        self.runner = Some(runner);
        self
    }

    /// 生产构造：系统时钟、可用并行数、本机主机名与 WAF 日志位置。
    pub fn system(
        db: Db,
        notifier: Arc<dyn Notifier>,
        data_dir: impl Into<PathBuf>,
        runner: Arc<dyn CommandRunner>,
    ) -> Self {
        let cpu_count = std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1);
        let mut evaluator = Self::new(
            db,
            notifier,
            Arc::new(zaobot_playbook::time::now_secs),
            cpu_count,
        )
        .with_runner(runner);
        evaluator.block_log = Some(data_dir.into().join("waf").join("block.log"));
        evaluator
    }

    /// 测试用：指定 `block.log` 位置。
    #[cfg(test)]
    fn with_block_log(mut self, path: impl Into<PathBuf>) -> Self {
        self.block_log = Some(path.into());
        self
    }

    /// 跑一轮。**不返回错误**：读库失败只 `warn!`，下个 60 秒再来。
    pub async fn run_once(&self) {
        let rules = match self.db.list_enabled_alert_rules() {
            Ok(rules) => rules,
            Err(e) => {
                tracing::warn!(error = %e, "读取告警规则失败，本轮跳过");
                return;
            }
        };
        let now = (self.now)();
        for rule in rules {
            if let Err(e) = self.evaluate(&rule, now).await {
                // 单条规则失败不影响其它规则（ADR-020 决策五）。
                tracing::warn!(id = %rule.id, name = %rule.name, error = %e, "告警规则评估失败，本轮跳过");
            }
        }
    }

    async fn evaluate(&self, rule: &AlertRuleRow, now: i64) -> Result<(), String> {
        let Some(kind) = MetricKind::parse(&rule.metric) else {
            return Err(format!("未知指标 `{}`", rule.metric));
        };
        if rule.op != "gt" && rule.op != "lt" {
            return Err(format!("未知比较方式 `{}`", rule.op));
        }

        // 「最近 duration_min 分钟」的窗口。系统指标没有采样点时跳过：面板刚
        // 启动或采样器停了时，「没有数据」不是「低于阈值」（ADR-020 决策五）。
        // 事件指标则把 0 当作真实数据——没有登录失败就是 0，必须允许恢复。
        let since = now - rule.duration_min.max(1) * MINUTE_SECS;
        let (value, condition_true) = if kind.is_event() {
            let value = self
                .event_value(kind, since, now)
                .map_err(|e| format!("读取事件指标失败：{e}"))?;
            (value, matches_condition(rule, &[value]))
        } else if kind.is_ssh_login() {
            // sshd journal 指标：读系统日志，失败按 0 计。事件指标必须有值
            // 才能从 firing 恢复（见 `ssh_login_count` 的文档）。
            let value = self.ssh_login_count(kind, since, now).await;
            (value, matches_condition(rule, &[value]))
        } else if kind == MetricKind::CertDaysLeft {
            // 证书库是可空的单一指标：只读表与文件是否存在，不刷新、不解析证书。
            // 没有可用证书时**没有样本**，与系统指标一样本轮跳过——不能把
            // 「证书库为空」当成 0 天触发告警。已有状态保持不动，留待下轮。
            let Some(value) = self
                .cert_days_left(now)
                .map_err(|e| format!("读取证书库失败：{e}"))?
            else {
                tracing::debug!("证书库没有可用证书，cert_days_left 本轮无数据");
                return Ok(());
            };
            (value, matches_condition(rule, &[value]))
        } else if kind.is_disk_probe() {
            // 磁盘健康/温度来自 SMART 探测快照（15 分钟缓存），不读 metrics 表。
            // 探测不可用（缺 smartctl / lsblk 失败）或没有可判定样本时本轮
            // 跳过：unknown 既不算失败，也不能当成健康去恢复告警。
            let Some(value) = self
                .disk_value(kind, now)
                .await
                .map_err(|e| format!("读取磁盘健康快照失败：{e}"))?
            else {
                tracing::debug!("磁盘健康没有可用样本，{} 本轮无数据", kind.label());
                return Ok(());
            };
            (value, matches_condition(rule, &[value]))
        } else {
            let points = self
                .db
                .metrics_since(since, 1)
                .map_err(|e| format!("读取指标失败：{e}"))?;
            let values: Vec<f64> = points
                .iter()
                .filter(|p| p.ts <= now)
                .map(|p| kind.value(p, self.cpu_count))
                .collect();
            if values.is_empty() {
                return Ok(());
            }
            (mean(&values), matches_condition(rule, &values))
        };
        // 恢复通知要用的「事故起点」：迁移会把 pending_since / firing_since 清掉，
        // 所以在调用之前从当前行抄一份。
        let incident_start = rule.firing_since.or(rule.pending_since);
        let Some(transition) = self
            .db
            .apply_alert_transition(&rule.id, condition_true, now)
            .map_err(|e| format!("写入状态迁移失败：{e}"))?
        else {
            // 规则在评估期间被删除或停用。
            return Ok(());
        };

        match transition.notify {
            None => Ok(()),
            Some(AlertNotify::Firing) => {
                let event = AlertEvent {
                    kind: "firing".to_string(),
                    value: Some(value),
                    started_at: transition.rule.pending_since,
                    text: firing_text(&transition.rule, value),
                };
                deliver(
                    &self.db,
                    self.notifier.as_ref(),
                    &transition.rule,
                    &event,
                    now,
                )
                .await;
                Ok(())
            }
            Some(AlertNotify::Resolved) => {
                let started = incident_start.unwrap_or(now - PEAK_LOOKBACK_SECS);
                // 事件指标没有可回看的采样点：恢复通知带本轮窗口计数（通常
                // 已经回到 0）；证书剩余天数与磁盘指标同理，只有当前值可读。
                // 文案用「当前」而不是「峰值」。
                let peak = if kind.is_event()
                    || kind.is_ssh_login()
                    || kind == MetricKind::CertDaysLeft
                    || kind.is_disk_probe()
                {
                    value
                } else {
                    self.peak(kind, started, now).unwrap_or(value)
                };
                let event = AlertEvent {
                    kind: "resolved".to_string(),
                    value: Some(peak),
                    started_at: Some(started),
                    text: resolved_text(&transition.rule, peak, now - started),
                };
                deliver(
                    &self.db,
                    self.notifier.as_ref(),
                    &transition.rule,
                    &event,
                    now,
                )
                .await;
                Ok(())
            }
        }
    }

    /// 事件指标的窗口值。四种事件源都只读数据库/日志，不建游标、不写库。
    fn event_value(&self, kind: MetricKind, since: i64, now: i64) -> Result<f64, String> {
        let n = match kind {
            MetricKind::LoginFailed => self.audit_count("login_failed", since, now)?,
            MetricKind::LoginNewIp => self.new_login_ip_count(since, now)?,
            MetricKind::WafBlock => self.waf_block_count(since, now),
            MetricKind::SecurityChange => self.security_change_count(since, now)?,
            _ => return Err(format!("`{}` 不是事件指标", kind.label())),
        };
        Ok(n as f64)
    }

    /// sshd journal 里的窗口计数（`ssh_login_failed` / `ssh_login_success`）。
    ///
    /// 固定 argv：`journalctl --no-pager -o cat --since @<since> -u ssh
    /// -u sshd -u sshd-session`；10 秒超时、256 KiB 输出上限，不经 shell。
    /// 不存在的 unit 会被 journalctl 忽略，三个 unit 一次查完。
    ///
    /// runner 未接入，或 journalctl 缺失 / 无权限 / 超时 / 退出非 0 时
    /// **返回 0**，只记一条有界 debug 日志（不含 journal 原文）。这与系统
    /// 指标的「无样本跳过」不同：SSH 登录事件必须有值，否则一条已经
    /// firing 的规则在 journald 不可用期间会永远悬着、无法恢复。代价是
    /// journald 故障期间检测不到新的暴力破解，恢复通知的「当前值」也是 0。
    async fn ssh_login_count(&self, kind: MetricKind, since: i64, now: i64) -> f64 {
        let Some(runner) = self.runner.as_ref() else {
            tracing::debug!(
                metric = kind.label(),
                since,
                now,
                "未接入命令执行器，SSH 登录指标按 0 计"
            );
            return 0.0;
        };
        let spec = CmdSpec::new("journalctl")
            .args(ssh_journal_argv(since))
            .timeout(Duration::from_secs(SSH_JOURNAL_TIMEOUT_SECS))
            .max_output(SSH_JOURNAL_MAX_OUTPUT);
        let out = match runner.exec(spec).await {
            Ok(out) => out,
            Err(e) => {
                tracing::debug!(
                    metric = kind.label(),
                    since,
                    now,
                    error = %e,
                    "journalctl 不可用，SSH 登录指标按 0 计"
                );
                return 0.0;
            }
        };
        if !out.success() {
            let stderr = webhook::truncate_chars(out.stderr.lines().next().unwrap_or(""), 200);
            tracing::debug!(
                metric = kind.label(),
                since,
                now,
                code = out.code,
                stderr = %stderr,
                "journalctl 退出非 0，SSH 登录指标按 0 计"
            );
            return 0.0;
        }
        count_ssh_login_lines(kind, &out.stdout)
    }

    /// 分页读审计行，最多 `max` 行。`query_audit` 的 `username` 是子串匹配，
    /// 这里一律不传，由调用方按字段精确过滤。
    fn audit_rows(
        &self,
        action: &str,
        since: i64,
        until: i64,
        max: u32,
    ) -> Result<Vec<AuditEntry>, String> {
        let mut out = Vec::new();
        let mut offset = 0u32;
        while (out.len() as u32) < max {
            let page = (max - out.len() as u32).min(500);
            let (rows, total) = self
                .db
                .query_audit(page, offset, Some(action), None, Some(since), Some(until))
                .map_err(|e| e.to_string())?;
            let got = rows.len();
            out.extend(rows);
            offset = offset.saturating_add(got as u32);
            if got == 0 || offset as usize >= total || (got as u32) < page {
                break;
            }
        }
        Ok(out)
    }

    fn audit_count(&self, action: &str, since: i64, now: i64) -> Result<usize, String> {
        self.db
            .query_audit(1, 0, Some(action), None, Some(since), Some(now))
            .map(|(_, total)| total)
            .map_err(|e| e.to_string())
    }

    /// 窗口内成功登录里，该用户从未用过的 IP 数（按 IP 去重）。
    ///
    /// 历史边界：窗口开始前 90 天、最多 500 条成功登录。两条查询都带
    /// `ts` 范围与 `LIMIT`，不会对审计表做全量扫描。`query_audit` 的
    /// `username` 是子串匹配，所以这里取回后再按 `username ==` 精确比较。
    fn new_login_ip_count(&self, since: i64, now: i64) -> Result<usize, String> {
        let window = self.audit_rows("login", since, now, EVENT_AUDIT_SCAN_LIMIT)?;
        if window.is_empty() {
            return Ok(0);
        }
        let history_since = since.saturating_sub(LOGIN_HISTORY_LOOKBACK_SECS);
        let history = self.audit_rows(
            "login",
            history_since,
            since.saturating_sub(1),
            LOGIN_HISTORY_LIMIT,
        )?;

        let mut known: HashMap<String, HashSet<String>> = HashMap::new();
        for row in &history {
            let (Some(user), Some(ip)) = (row.username.as_deref(), row.ip.as_deref()) else {
                continue;
            };
            if user.is_empty() || ip.is_empty() {
                continue;
            }
            known
                .entry(user.to_string())
                .or_default()
                .insert(ip.to_string());
        }

        let mut new_ips = BTreeSet::new();
        for row in &window {
            let (Some(user), Some(ip)) = (row.username.as_deref(), row.ip.as_deref()) else {
                continue;
            };
            if user.is_empty() || ip.is_empty() {
                continue;
            }
            if known.get(user).is_some_and(|ips| ips.contains(ip)) {
                continue;
            }
            new_ips.insert(ip.to_string());
        }
        Ok(new_ips.len())
    }

    /// 安全相关变更：
    /// - `playbook_run` 且剧本是 [`SECURITY_PLAYBOOKS`] 里的内置剧本、`dry=false`；
    /// - `waf_settings`（WAF 设置保存）；
    /// - `settings_changed` 且 detail 含 `access.allow_cidrs`（IP 白名单）。
    ///
    /// 告警规则自身的 `alert_rule_created/updated/deleted/test` 不在映射里，
    /// 避免「安全变更」规则被自己的配置写入触发。`waf/ban` 会同时写一条
    /// `playbook_run(fail2ban_ban)`，这里不重复计 `waf_ban`。
    fn security_change_count(&self, since: i64, now: i64) -> Result<usize, String> {
        let mut total = self.audit_count("waf_settings", since, now)?;
        let runs = self.audit_rows("playbook_run", since, now, EVENT_AUDIT_SCAN_LIMIT)?;
        total += runs
            .iter()
            .filter(|row| is_security_playbook_run(row))
            .count();
        let settings = self.audit_rows("settings_changed", since, now, EVENT_AUDIT_SCAN_LIMIT)?;
        total += settings
            .iter()
            .filter(|row| {
                row.detail
                    .as_deref()
                    .is_some_and(|detail| detail.contains(ALLOW_CIDRS_KEY))
            })
            .count();
        Ok(total)
    }

    /// `block.log` 尾部窗口计数。文件缺失/不可读按 0（不是错误）；文件大于
    /// 尾部预算时，只有当尾段最早一条记录不晚于窗口起点（证明窗口被完整
    /// 覆盖）才返回计数，否则说明未读前缀里可能还有窗口内的行，按 0 并在
    /// debug 日志里 note，避免拿残缺数据误报或误恢复。
    fn waf_block_count(&self, since: i64, now: i64) -> usize {
        let Some(path) = self.block_log.as_deref() else {
            return 0;
        };
        let Some((text, truncated)) = read_tail(path, WAF_TAIL_BYTES) else {
            tracing::debug!(path = %path.display(), "WAF 拦截日志不可读，按 0 计");
            return 0;
        };

        let mut count = 0usize;
        let mut earliest: Option<i64> = None;
        for entry in text.lines().filter_map(zaobot_waf::parse_line) {
            let Some(ts) = parse_iso_secs(&entry.at) else {
                continue;
            };
            earliest = Some(earliest.map_or(ts, |old| old.min(ts)));
            if ts >= since && ts <= now {
                count += 1;
            }
        }

        if truncated {
            if earliest.is_none_or(|ts| ts > since) {
                tracing::debug!(
                    path = %path.display(),
                    max_bytes = WAF_TAIL_BYTES,
                    "WAF 拦截日志尾部未覆盖完整窗口，按 0 计"
                );
                return 0;
            }
            tracing::debug!(
                path = %path.display(),
                max_bytes = WAF_TAIL_BYTES,
                "WAF 拦截日志只读尾部，窗口由尾段覆盖"
            );
        }
        count
    }

    /// 证书库内**可用**证书的最小剩余天数（`not_after - now`，向下取整；
    /// 已过期为负）。可用 = 证书与私钥文件都还在，与证书列表的 `usable` 同口径；
    /// 文件缺失的记录被排除，不参与最小值。`not_after <= 0` 是历史/异常值
    /// （从未成功解析过到期时间），同样跳过——否则会得到一个巨大的负数并
    /// 误触发。`not_after > 0` 的真实过期证书仍按负数参与。
    ///
    /// 只读 `certificates` 表并检查两个路径是否为文件：**不解析证书、不触发
    /// 刷新**（刷新是 maintenance 的职责）。没有任何可用证书时返回 `None`
    /// （无样本），调用方本轮跳过规则，而不是按 0 评估。
    fn cert_days_left(&self, now: i64) -> Result<Option<f64>, String> {
        let rows = self.db.list_certificates().map_err(|e| e.to_string())?;
        let mut min: Option<i64> = None;
        for row in rows {
            if row.not_after <= 0 {
                continue;
            }
            if !Path::new(&row.cert_path).is_file() || !Path::new(&row.key_path).is_file() {
                continue;
            }
            let days = (row.not_after - now).div_euclid(CERT_DAY_SECS);
            min = Some(min.map_or(days, |current| current.min(days)));
        }
        Ok(min.map(|days| days as f64))
    }

    /// 读磁盘健康快照，15 分钟内复用。runner 未接入、或探测结果
    /// `available=false`（lsblk 失败 / smartctl 缺失）时返回 `None`：
    /// 本轮跳过规则，不产生告警，也不把已有告警「恢复」。
    ///
    /// 不可用结果同样写缓存——smartctl 缺失时没必要每分钟重新 spawn
    /// lsblk；装好工具后最迟 15 分钟生效。
    async fn health_snapshot(&self, now: i64) -> Result<Option<Value>, String> {
        let Some(runner) = self.runner.as_ref() else {
            return Ok(None);
        };
        let mut cache = self.health_cache.lock().await;
        if let Some((probed_at, snapshot)) = cache.as_ref() {
            if now.saturating_sub(*probed_at) < HEALTH_CACHE_TTL_SECS {
                return Ok(Some(snapshot.clone()));
            }
        }
        let snapshot = crate::routes_disks::probe_health(runner).await;
        let available = snapshot
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        *cache = Some((now, snapshot.clone()));
        Ok(available.then_some(snapshot))
    }

    /// 从 SMART 快照取磁盘指标值：
    /// - `disk_health`：任一 `failed` → 1；否则任一 `passed` → 0；
    ///   全部 unknown / 没有设备 → `None`（无样本）。
    /// - `disk_temp`：所有数字 `temperature_c` 的最大值；没有 → `None`。
    ///
    /// 只读设备名与聚合值，序列号不进告警文本。
    async fn disk_value(&self, kind: MetricKind, now: i64) -> Result<Option<f64>, String> {
        let Some(snapshot) = self.health_snapshot(now).await? else {
            return Ok(None);
        };
        let devices = snapshot.get("devices").and_then(Value::as_array);
        match kind {
            MetricKind::DiskHealth => {
                let mut any_passed = false;
                if let Some(devices) = devices {
                    for device in devices {
                        match device.get("health").and_then(Value::as_str) {
                            Some("failed") => return Ok(Some(1.0)),
                            Some("passed") => any_passed = true,
                            _ => {}
                        }
                    }
                }
                Ok(any_passed.then_some(0.0))
            }
            MetricKind::DiskTemp => Ok(devices.and_then(|devices| {
                devices
                    .iter()
                    .filter_map(|device| device.get("temperature_c").and_then(Value::as_f64))
                    .reduce(f64::max)
            })),
            _ => Err(format!("`{}` 不是磁盘指标", kind.label())),
        }
    }

    /// 恢复通知的「峰值」：事故窗口（firing_since → now）里的最大指标值。
    /// 查询失败返回 `None`，调用方退回本轮均值——恢复通知本身不能因此丢掉。
    fn peak(&self, kind: MetricKind, started: i64, now: i64) -> Option<f64> {
        let points = self.db.metrics_since(started, 1).ok()?;
        points
            .iter()
            .filter(|p| p.ts <= now)
            .map(|p| kind.value(p, self.cpu_count))
            .reduce(f64::max)
    }
}

/// 启动评估循环。与采样器、维护任务同一生命周期：进程在它就活，失败只 warn。
pub fn spawn(state: crate::state::AppState) {
    tokio::spawn(async move {
        let evaluator = Evaluator::system(
            state.db.clone(),
            state.notifier.clone(),
            state.cfg.data_dir.clone(),
            state.runner.clone(),
        );
        tracing::info!(every_secs = EVAL_INTERVAL_SECS, "告警评估器已启动");

        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(EVAL_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            evaluator.run_once().await;
        }
    });
}

/// 发送并记事件。**调用前状态已经落库**；发送失败只写 `error` 事件，
/// 不把状态改回去。
pub async fn deliver(
    db: &Db,
    notifier: &dyn Notifier,
    rule: &AlertRuleRow,
    event: &AlertEvent,
    now: i64,
) {
    let (kind, detail) = match notifier.send(rule, event, &event.text).await {
        Ok(detail) => (event.kind.to_string(), detail),
        Err(e) => {
            tracing::warn!(id = %rule.id, name = %rule.name, kind = %event.kind, error = %e, "告警通知发送失败");
            (
                "error".to_string(),
                Some(webhook::truncate_chars(&e, webhook::DETAIL_MAX_CHARS)),
            )
        }
    };
    if let Err(e) = db.insert_alert_event(
        now,
        &rule.id,
        &rule.name,
        &kind,
        event.value,
        detail.as_deref(),
    ) {
        tracing::warn!(id = %rule.id, error = %e, "写入告警发送记录失败");
    }
}

/// 规则被停用/删除时的通知（ADR-020：「不留下一个永远悬着的告警」）。
///
/// 由接口层在**写完库之后**调用：删除时行已经没了，停用时 `enabled = 0`
/// 已落库；发送失败同样只记 `error` 事件。
pub async fn notify_disabled(db: &Db, notifier: &dyn Notifier, rule: &AlertRuleRow, now: i64) {
    let event = AlertEvent {
        kind: "disabled".to_string(),
        value: None,
        started_at: rule.firing_since.or(rule.pending_since),
        text: format!("规则「{}」已停用，此前告警未恢复。", rule.name),
    };
    deliver(db, notifier, rule, &event, now).await;
}

// ---------------- 指标与判定 ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetricKind {
    Cpu,
    Mem,
    Disk,
    Load,
    LoginFailed,
    LoginNewIp,
    WafBlock,
    SecurityChange,
    SshLoginFailed,
    SshLoginSuccess,
    CertDaysLeft,
    DiskHealth,
    DiskTemp,
}

impl MetricKind {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "cpu" => Some(Self::Cpu),
            "mem" => Some(Self::Mem),
            "disk" => Some(Self::Disk),
            "load" => Some(Self::Load),
            "login_failed" => Some(Self::LoginFailed),
            "login_new_ip" => Some(Self::LoginNewIp),
            "waf_block" => Some(Self::WafBlock),
            "security_change" => Some(Self::SecurityChange),
            "ssh_login_failed" => Some(Self::SshLoginFailed),
            "ssh_login_success" => Some(Self::SshLoginSuccess),
            "cert_days_left" => Some(Self::CertDaysLeft),
            "disk_health" => Some(Self::DiskHealth),
            "disk_temp" => Some(Self::DiskTemp),
            _ => None,
        }
    }

    /// 事件指标走审计/WAF 日志的滚动窗口，不读采样点。SSH 登录事件
    /// 单独走 [`Self::is_ssh_login`] 的 journal 路径。
    fn is_event(self) -> bool {
        matches!(
            self,
            Self::LoginFailed | Self::LoginNewIp | Self::WafBlock | Self::SecurityChange
        )
    }

    /// SSH 登录事件走 sshd journal，同样按窗口计数、不读采样点。
    fn is_ssh_login(self) -> bool {
        matches!(self, Self::SshLoginFailed | Self::SshLoginSuccess)
    }

    /// 磁盘健康/温度走 SMART 探测快照，不读 metrics 表。
    fn is_disk_probe(self) -> bool {
        matches!(self, Self::DiskHealth | Self::DiskTemp)
    }

    /// 把一个采样点换算成规则使用的值。
    ///
    /// - cpu / mem / disk 都是 0~100 的百分比（mem、disk 由 `metrics_since`
    ///   用 used/total 算出，与曲线同源）
    /// - load 是 `load1 / cpu_count`：4 核机器上 load1 = 4.0 表示 1.0（满载）
    fn value(self, p: &zaobot_core::metrics::MetricPoint, cpu_count: u32) -> f64 {
        match self {
            Self::Cpu => f64::from(p.cpu),
            Self::Mem => f64::from(p.mem),
            Self::Disk => f64::from(p.disk),
            Self::Load => f64::from(p.load1) / f64::from(cpu_count.max(1)),
            // 事件/证书/磁盘指标不会走到这里（各自分流）；给个安全默认值。
            _ => 0.0,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Cpu => "CPU 使用率",
            Self::Mem => "内存使用率",
            Self::Disk => "磁盘使用率",
            Self::Load => "系统负载",
            Self::LoginFailed => "登录失败",
            Self::LoginNewIp => "新 IP 登录",
            Self::WafBlock => "WAF 拦截",
            Self::SecurityChange => "安全变更",
            Self::SshLoginFailed => "SSH 登录失败",
            Self::SshLoginSuccess => "SSH 登录成功",
            Self::CertDaysLeft => "证书剩余天数",
            Self::DiskHealth => "磁盘健康",
            Self::DiskTemp => "磁盘温度",
        }
    }

    /// 按指标固定一条建议（ADR-020 决策六：不生成「智能建议」）。
    fn advice(self) -> &'static str {
        match self {
            Self::Cpu => "检查 CPU 占用高的进程。",
            Self::Mem => "检查内存占用高的进程或 swap。",
            Self::Disk => "清理 /var/log 或扩容。",
            Self::Load => "检查是否有大量任务在排队。",
            Self::LoginFailed => "检查来源 IP 与面板端口是否暴露在公网。",
            Self::LoginNewIp => "确认这是管理员本人的登录；NAT/CGNAT 可能误报。",
            Self::WafBlock => "查看 WAF 拦截日志里的来源 IP 与命中的规则。",
            Self::SecurityChange => "核对安全中心里的防火墙、SSH、fail2ban 与 WAF 配置。",
            Self::SshLoginFailed => "检查来源 IP 与 fail2ban 封禁记录；限制 SSH 暴露面。",
            Self::SshLoginSuccess => "确认登录来源与用户；非本人操作请立即改密并封禁来源 IP。",
            Self::CertDaysLeft => "续期或更换即将过期的证书；只统计证书库，不含面板 TLS 证书。",
            Self::DiskHealth => "检查 SMART 失败磁盘，尽快备份并迁移数据。",
            Self::DiskTemp => "检查散热条件；HDD 55°C、NVMe 70°C 是保守起点，按盘型调整。",
        }
    }
}

/// `avg` 拿均值与阈值比，`all` 要求每个点都满足。比较是严格的
/// （`gt` 不含等于，`lt` 同理）。未知 aggregate 按 `avg`——接口层已校验。
fn matches_condition(rule: &AlertRuleRow, values: &[f64]) -> bool {
    let cmp = |v: f64| {
        if rule.op == "lt" {
            v < rule.threshold
        } else {
            v > rule.threshold
        }
    };
    match rule.aggregate.as_str() {
        "all" => values.iter().all(|v| cmp(*v)),
        _ => cmp(mean(values)),
    }
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

// ---------------- 文案（ADR-020 决策六） ----------------

fn fmt_value(kind: MetricKind, v: f64) -> String {
    match kind {
        MetricKind::Load => format!("{v:.2} 倍"),
        MetricKind::LoginFailed
        | MetricKind::LoginNewIp
        | MetricKind::WafBlock
        | MetricKind::SecurityChange
        | MetricKind::SshLoginFailed
        | MetricKind::SshLoginSuccess => format!("{v:.0} 次"),
        MetricKind::CertDaysLeft => format!("{v:.0} 天"),
        MetricKind::DiskHealth => {
            if v >= 0.5 {
                "存在失败磁盘".to_string()
            } else {
                "全部通过".to_string()
            }
        }
        MetricKind::DiskTemp => format!("{v:.1}°C"),
        _ => format!("{v:.1}%"),
    }
}

fn fmt_threshold(kind: MetricKind, v: f64) -> String {
    match kind {
        MetricKind::Load => format!("{v:.2} 倍"),
        MetricKind::LoginFailed
        | MetricKind::LoginNewIp
        | MetricKind::WafBlock
        | MetricKind::SecurityChange
        | MetricKind::SshLoginFailed
        | MetricKind::SshLoginSuccess => format!("{v:.0} 次"),
        MetricKind::CertDaysLeft => format!("{v:.0} 天"),
        MetricKind::DiskHealth => format!("{v:.0}"),
        MetricKind::DiskTemp => format!("{v:.1}°C"),
        _ => format!("{v:.1}%"),
    }
}

fn firing_text(rule: &AlertRuleRow, value: f64) -> String {
    let kind = MetricKind::parse(&rule.metric).unwrap_or(MetricKind::Cpu);
    let threshold = if rule.op == "lt" {
        format!("低于阈值 {}", fmt_threshold(kind, rule.threshold))
    } else {
        format!("阈值 {}", fmt_threshold(kind, rule.threshold))
    };
    let window = if kind.is_event() || kind.is_ssh_login() {
        format!("，窗口 {} 分钟", rule.duration_min)
    } else {
        String::new()
    };
    format!(
        "{} {}，已持续 {} 分钟{window}（{}）。{}",
        kind.label(),
        fmt_value(kind, value),
        rule.duration_min,
        threshold,
        kind.advice(),
    )
}

fn resolved_text(rule: &AlertRuleRow, peak: f64, elapsed_secs: i64) -> String {
    let kind = MetricKind::parse(&rule.metric).unwrap_or(MetricKind::Cpu);
    let minutes = ((elapsed_secs.max(0) + MINUTE_SECS - 1) / MINUTE_SECS).max(1);
    if kind.is_event()
        || kind.is_ssh_login()
        || kind == MetricKind::CertDaysLeft
        || kind.is_disk_probe()
    {
        return format!(
            "{}已恢复（当前 {}，持续 {} 分钟）。",
            kind.label(),
            fmt_value(kind, peak),
            minutes
        );
    }
    format!(
        "{}已恢复（峰值 {}，持续 {} 分钟）。",
        kind.label(),
        fmt_value(kind, peak),
        minutes
    )
}

/// `journalctl --no-pager -o cat` 的固定 argv。`since` 只以 `@<unix 秒>`
/// 形式进入参数，不经 shell；单位不存在时 journalctl 会忽略。
fn ssh_journal_argv(since: i64) -> Vec<String> {
    vec![
        "--no-pager".to_string(),
        "-o".to_string(),
        "cat".to_string(),
        "--since".to_string(),
        format!("@{since}"),
        "-u".to_string(),
        "ssh".to_string(),
        "-u".to_string(),
        "sshd".to_string(),
        "-u".to_string(),
        "sshd-session".to_string(),
    ]
}

/// 按行统计 sshd 登录事件，大小写不敏感。
///
/// - 成功：含 `Accepted ` 的行，每行计一次。
/// - 失败：含 `Failed password`、`Failed publickey` 或 `Invalid user` 的行，
///   每行最多计一次——同一行同时命中多个模式（例如
///   `Failed password for invalid user`）不重复计。
fn count_ssh_login_lines(kind: MetricKind, text: &str) -> f64 {
    let mut count = 0usize;
    for line in text.lines() {
        let lower = line.to_ascii_lowercase();
        let hit = match kind {
            MetricKind::SshLoginSuccess => lower.contains("accepted "),
            MetricKind::SshLoginFailed => {
                lower.contains("failed password")
                    || lower.contains("failed publickey")
                    || lower.contains("invalid user")
            }
            _ => false,
        };
        if hit {
            count += 1;
        }
    }
    count as f64
}

/// `playbook_run` 的 detail 形如
/// `firewall_allow | ok | firewall_allow | dry=false | port=22`。
/// 只认内置安全剧本且 `dry=false`；预演不改变系统，不进「安全变更」。
fn is_security_playbook_run(row: &AuditEntry) -> bool {
    let Some(detail) = row.detail.as_deref() else {
        return false;
    };
    let mut parts = detail.split('|').map(str::trim);
    let id = parts.next().unwrap_or("");
    let _status = parts.next();
    let _trigger = parts.next();
    let dry = parts.next().unwrap_or("");
    SECURITY_PLAYBOOKS.contains(&id) && dry == "dry=false"
}

/// 读文件尾部 `max_bytes`。返回 `(文本, 是否截断)`；打不开返回 `None`。
/// 截断时第一行很可能是半行，`parse_line` 会跳过它。
fn read_tail(path: &Path, max_bytes: u64) -> Option<(String, bool)> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let truncated = len > max_bytes;
    if truncated {
        file.seek(SeekFrom::Start(len - max_bytes)).ok()?;
    }
    let mut buf = Vec::new();
    file.take(max_bytes).read_to_end(&mut buf).ok()?;
    Some((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

/// nginx `$time_iso8601` → unix 秒。与 `zaobot_waf::logs` 的解析口径一致；
/// 这里复制一份是为了让 server 不必为了告警去改 WAF crate 的公开 API。
fn parse_iso_secs(at: &str) -> Option<i64> {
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

/// 解析 `$time_iso8601` 尾部偏移（`Z`/空 = 0）。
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

/// Howard Hinnant 的 `days_from_civil` 与逆运算。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * i64::from(mp) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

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

/// 测试用：构造一个合法的采样点。生产路径不需要它。
#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicI64, Ordering};
    use zaobot_core::db::AlertRuleRow;
    use zaobot_core::metrics::MetricSample;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn sample(
        ts: i64,
        cpu: f32,
        mem_used: u64,
        mem_total: u64,
        disk_used: u64,
        disk_total: u64,
        load1: f64,
    ) -> MetricSample {
        MetricSample {
            ts,
            cpu,
            mem_used,
            mem_total,
            swap_used: 0,
            swap_total: 0,
            load1,
            load5: load1,
            load15: load1,
            disk_used,
            disk_total,
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        }
    }

    const NOW: i64 = 100_000;

    #[derive(Default)]
    struct Stub {
        /// (kind, value, text)
        calls: Mutex<Vec<(String, Option<f64>, String)>>,
        fail: Mutex<Option<String>>,
    }

    impl Stub {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }
        fn failing(msg: &str) -> Arc<Self> {
            let s = Self::default();
            *s.fail.lock().unwrap() = Some(msg.into());
            Arc::new(s)
        }
        fn calls(&self) -> Vec<(String, Option<f64>, String)> {
            self.calls.lock().unwrap().clone()
        }
        fn kinds(&self) -> Vec<String> {
            self.calls().into_iter().map(|c| c.0).collect()
        }
    }

    #[async_trait]
    impl Notifier for Stub {
        async fn send(
            &self,
            _rule: &AlertRuleRow,
            event: &AlertEvent,
            text: &str,
        ) -> Result<Option<String>, String> {
            if let Some(msg) = self.fail.lock().unwrap().clone() {
                return Err(msg);
            }
            self.calls
                .lock()
                .unwrap()
                .push((event.kind.clone(), event.value, text.to_string()));
            Ok(None)
        }
    }

    fn clock_at(t: i64) -> (Arc<AtomicI64>, Clock) {
        let cell = Arc::new(AtomicI64::new(t));
        let source = cell.clone();
        (cell, Arc::new(move || source.load(Ordering::SeqCst)))
    }

    fn rule(id: &str, metric: &str, op: &str, threshold: f64, duration_min: i64) -> AlertRuleRow {
        AlertRuleRow {
            id: id.into(),
            name: format!("规则-{id}"),
            metric: metric.into(),
            op: op.into(),
            threshold,
            duration_min,
            aggregate: "avg".into(),
            channel: "webhook".into(),
            target_enc: Some("00".into()),
            enabled: true,
            state: "ok".into(),
            pending_since: None,
            firing_since: None,
            last_notified_at: None,
            last_resolved_at: None,
            created_at: 1,
        }
    }

    fn db_with(rule: &AlertRuleRow) -> Db {
        let db = Db::open_memory().unwrap();
        db.insert_alert_rule(rule).unwrap();
        db
    }

    fn high(db: &Db, ts: i64) {
        db.insert_metric(&sample(ts, 95.0, 10, 100, 10, 100, 0.1))
            .unwrap();
    }

    fn low(db: &Db, ts: i64) {
        db.insert_metric(&sample(ts, 5.0, 10, 100, 10, 100, 0.1))
            .unwrap();
    }

    fn evaluator(db: &Db, stub: Arc<dyn Notifier>, clock: Clock, cpu_count: u32) -> Evaluator {
        Evaluator::new(db.clone(), stub, clock, cpu_count)
    }

    /// ok → pending → firing 的时序：pending 不通知，满 duration 才 firing。
    #[tokio::test]
    async fn ok_pending_firing_respects_duration() {
        let db = db_with(&rule("a1", "cpu", "gt", 80.0, 2));
        let stub = Stub::new();
        let (t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        high(&db, NOW - 30);
        ev.run_once().await;
        let row = db.get_alert_rule("a1").unwrap().unwrap();
        assert_eq!(row.state, "pending");
        assert_eq!(row.pending_since, Some(NOW));
        assert!(stub.calls().is_empty(), "pending 不该通知");

        t.fetch_add(60, Ordering::SeqCst);
        high(&db, NOW + 30);
        ev.run_once().await;
        assert_eq!(
            db.get_alert_rule("a1").unwrap().unwrap().state,
            "pending",
            "60 秒还不够 2 分钟"
        );
        assert!(stub.calls().is_empty());

        t.fetch_add(60, Ordering::SeqCst);
        high(&db, NOW + 90);
        ev.run_once().await;
        let row = db.get_alert_rule("a1").unwrap().unwrap();
        assert_eq!(row.state, "firing");
        assert_eq!(row.firing_since, Some(NOW + 120));
        assert_eq!(stub.kinds(), vec!["firing"]);
        let text = &stub.calls()[0].2;
        assert!(text.contains("CPU 使用率"), "{text}");
        assert!(text.contains("阈值 80.0%"), "{text}");

        // firing 期间条件仍真：不重复通知
        t.fetch_add(60, Ordering::SeqCst);
        high(&db, NOW + 150);
        ev.run_once().await;
        assert_eq!(stub.calls().len(), 1, "firing 期间不重复发");
        assert_eq!(db.alert_events(10).unwrap()[0].kind, "firing");
    }

    /// pending 中途条件消失：回 ok、清 pending_since、不发任何通知。
    #[tokio::test]
    async fn pending_clears_silently_when_condition_disappears() {
        let db = db_with(&rule("a2", "cpu", "gt", 80.0, 5));
        let stub = Stub::new();
        let (t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        high(&db, NOW - 30);
        ev.run_once().await;
        assert_eq!(db.get_alert_rule("a2").unwrap().unwrap().state, "pending");

        t.fetch_add(30, Ordering::SeqCst);
        low(&db, NOW);
        ev.run_once().await;
        let row = db.get_alert_rule("a2").unwrap().unwrap();
        assert_eq!(row.state, "ok");
        assert_eq!(row.pending_since, None);
        assert!(stub.calls().is_empty(), "回 ok 不发通知");

        // 再来一轮低点也不该有任何动作
        t.fetch_add(60, Ordering::SeqCst);
        low(&db, NOW + 30);
        ev.run_once().await;
        assert_eq!(db.get_alert_rule("a2").unwrap().unwrap().state, "ok");
    }

    /// 恢复：状态回 ok，发 resolved，带事故窗口内的峰值与持续时长。
    #[tokio::test]
    async fn firing_resolves_with_peak_and_duration() {
        let mut r = rule("a3", "disk", "gt", 90.0, 2);
        r.state = "firing".to_string();
        r.pending_since = Some(NOW - 2_400);
        r.firing_since = Some(NOW - 1_800);
        r.last_notified_at = Some(NOW - 1_800);
        let db = db_with(&r);
        // 事故期间的峰值：97%
        db.insert_metric(&sample(NOW - 1_700, 5.0, 10, 100, 97, 100, 0.1))
            .unwrap();
        // 当前窗口里的低点（触发恢复）
        db.insert_metric(&sample(NOW - 30, 5.0, 10, 100, 50, 100, 0.1))
            .unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        let row = db.get_alert_rule("a3").unwrap().unwrap();
        assert_eq!(row.state, "ok");
        assert_eq!(row.last_resolved_at, Some(NOW));
        assert_eq!(stub.kinds(), vec!["resolved"]);
        let (_, value, text) = stub.calls().remove(0);
        assert_eq!(value, Some(97.0), "恢复通知带峰值");
        assert!(text.contains("峰值 97.0%"), "{text}");
        assert!(text.contains("持续 30 分钟"), "{text}");
        assert_eq!(db.alert_events(10).unwrap()[0].kind, "resolved");
    }

    /// 冷却：恢复后 600 秒内再触发，状态照常变 firing，但不发通知。
    #[tokio::test]
    async fn refiring_within_cooldown_is_silent() {
        let mut r = rule("a4", "cpu", "gt", 80.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        r.last_resolved_at = Some(NOW - 300);
        let db = db_with(&r);
        high(&db, NOW - 30);
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        let row = db.get_alert_rule("a4").unwrap().unwrap();
        assert_eq!(row.state, "firing", "状态仍变 firing，面板里可见");
        assert!(stub.calls().is_empty(), "冷却期内不发");
        assert!(db.alert_events(10).unwrap().is_empty());
    }

    /// 冷却窗口之外：同样的迁移要发通知。
    #[tokio::test]
    async fn refiring_after_cooldown_notifies() {
        let mut r = rule("a5", "cpu", "gt", 80.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        r.last_resolved_at = Some(NOW - 700);
        let db = db_with(&r);
        high(&db, NOW - 30);
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        assert_eq!(db.get_alert_rule("a5").unwrap().unwrap().state, "firing");
        assert_eq!(stub.kinds(), vec!["firing"]);
    }

    /// avg 与 all 的差异：同两个点（90、80），avg 过线、all 不过。
    #[tokio::test]
    async fn avg_and_all_differ_on_the_same_points() {
        let avg_rule = rule("avg", "cpu", "gt", 80.0, 1);
        let mut all_rule = rule("all", "cpu", "gt", 80.0, 1);
        all_rule.aggregate = "all".to_string();
        let db = db_with(&avg_rule);
        db.insert_alert_rule(&all_rule).unwrap();
        db.insert_metric(&sample(NOW - 50, 90.0, 10, 100, 10, 100, 0.1))
            .unwrap();
        db.insert_metric(&sample(NOW - 20, 80.0, 10, 100, 10, 100, 0.1))
            .unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        assert_eq!(
            db.get_alert_rule("avg").unwrap().unwrap().state,
            "pending",
            "均值 85 > 80"
        );
        assert_eq!(
            db.get_alert_rule("all").unwrap().unwrap().state,
            "ok",
            "有一个点不满足 80"
        );
    }

    /// 没有点 → 跳过：不把「没有数据」当成「低于阈值」。
    #[tokio::test]
    async fn no_points_skips_rule() {
        let db = db_with(&rule("a6", "cpu", "gt", 80.0, 1));
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        let row = db.get_alert_rule("a6").unwrap().unwrap();
        assert_eq!(row.state, "ok");
        assert_eq!(row.pending_since, None);
        assert!(stub.calls().is_empty());
    }

    /// cpu / mem / disk 都是百分比；一次评估推三条规则。
    #[tokio::test]
    async fn cpu_mem_disk_use_percentages_from_points() {
        let db = db_with(&rule("cpu", "cpu", "gt", 80.0, 1));
        db.insert_alert_rule(&rule("mem", "mem", "gt", 80.0, 1))
            .unwrap();
        db.insert_alert_rule(&rule("disk", "disk", "gt", 90.0, 1))
            .unwrap();
        // cpu 85%，mem 90%，disk 95%
        db.insert_metric(&sample(NOW - 30, 85.0, 900, 1_000, 950, 1_000, 0.1))
            .unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        for id in ["cpu", "mem", "disk"] {
            assert_eq!(
                db.get_alert_rule(id).unwrap().unwrap().state,
                "pending",
                "{id} 应当触发 pending"
            );
        }
    }

    /// load = load1 / cpu_count：4 核上 load1 = 4.0 → 1.0，越过 0.9；
    /// 8 核上同一个点只有 0.5，不触发。
    #[tokio::test]
    async fn load_divides_by_cpu_count() {
        let db = db_with(&rule("load4", "load", "gt", 0.9, 1));
        db.insert_alert_rule(&rule("load8", "load", "gt", 0.9, 1))
            .unwrap();
        db.insert_metric(&sample(NOW - 30, 5.0, 10, 100, 10, 100, 4.0))
            .unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);
        ev.run_once().await;
        assert_eq!(
            db.get_alert_rule("load4").unwrap().unwrap().state,
            "pending"
        );
        assert_eq!(
            db.get_alert_rule("load8").unwrap().unwrap().state,
            "pending"
        );

        // 用 8 核重新评估：删掉重插（运行态归零），两条都只按 0.5 判定。
        db.delete_alert_rule("load4").unwrap();
        db.delete_alert_rule("load8").unwrap();
        db.insert_alert_rule(&rule("load4", "load", "gt", 0.9, 1))
            .unwrap();
        db.insert_alert_rule(&rule("load8", "load", "gt", 0.9, 1))
            .unwrap();
        let ev8 = evaluator(&db, stub.clone(), clock_at(NOW).1, 8);
        ev8.run_once().await;
        assert_eq!(
            db.get_alert_rule("load4").unwrap().unwrap().state,
            "ok",
            "8 核上 4.0/8 = 0.5，不该触发"
        );
        assert_eq!(db.get_alert_rule("load8").unwrap().unwrap().state, "ok");
    }

    /// 发送失败：写 error 事件，状态保持 firing（不回退）。
    #[tokio::test]
    async fn send_failure_records_error_and_keeps_firing() {
        let mut r = rule("a7", "cpu", "gt", 80.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        let db = db_with(&r);
        high(&db, NOW - 30);
        let stub = Stub::failing("连接失败（目标不可达或被拒绝）");
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        let row = db.get_alert_rule("a7").unwrap().unwrap();
        assert_eq!(row.state, "firing", "发送失败不改状态");
        let events = db.alert_events(10).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "error");
        assert!(
            events[0].detail.as_deref().unwrap().contains("连接失败"),
            "{:?}",
            events[0].detail
        );
    }

    /// 单条规则坏数据（未知指标）只 warn，其它规则照常。
    #[tokio::test]
    async fn bad_rule_does_not_block_others() {
        let bad = rule("bad", "swap", "gt", 1.0, 1);
        let good = rule("good", "cpu", "gt", 80.0, 1);
        let db = Db::open_memory().unwrap();
        db.insert_alert_rule(&bad).unwrap();
        db.insert_alert_rule(&good).unwrap();
        high(&db, NOW - 30);
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        assert_eq!(db.get_alert_rule("good").unwrap().unwrap().state, "pending");
        assert_eq!(db.get_alert_rule("bad").unwrap().unwrap().state, "ok");
    }

    /// 「先写库再发通知」：发送器被调用时，库里的状态已经是 firing。
    #[tokio::test]
    async fn state_is_committed_before_notifier_runs() {
        struct Probe {
            db: Db,
            seen: Mutex<Vec<String>>,
        }
        #[async_trait]
        impl Notifier for Probe {
            async fn send(
                &self,
                rule: &AlertRuleRow,
                _event: &AlertEvent,
                _text: &str,
            ) -> Result<Option<String>, String> {
                let state = self.db.get_alert_rule(&rule.id).unwrap().unwrap().state;
                self.seen.lock().unwrap().push(state);
                Ok(None)
            }
        }

        let mut r = rule("a8", "cpu", "gt", 80.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        let db = db_with(&r);
        high(&db, NOW - 30);
        let probe = Arc::new(Probe {
            db: db.clone(),
            seen: Mutex::new(Vec::new()),
        });
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, probe.clone(), clock, 4);

        ev.run_once().await;
        assert_eq!(
            probe.seen.lock().unwrap().clone(),
            vec!["firing".to_string()]
        );
    }

    /// 停用 firing 规则：发 disabled，事件也落一条 disabled。
    #[tokio::test]
    async fn disabling_firing_rule_sends_disabled() {
        let mut r = rule("a9", "cpu", "gt", 80.0, 1);
        r.state = "firing".to_string();
        r.firing_since = Some(NOW - 900);
        r.enabled = false;
        let db = db_with(&r);
        let stub = Stub::new();
        notify_disabled(&db, stub.as_ref(), &r, NOW).await;
        assert_eq!(stub.kinds(), vec!["disabled"]);
        let text = &stub.calls()[0].2;
        assert!(text.contains("已停用"), "{text}");
        assert_eq!(db.alert_events(10).unwrap()[0].kind, "disabled");
    }

    // ---------------- 事件指标（R-19b C1） ----------------

    fn audit(db: &Db, ts: i64, action: &str, detail: Option<&str>) {
        db.audit_at(ts, None, Some("admin"), Some("10.0.0.1"), action, detail)
            .unwrap();
    }

    fn login_at(db: &Db, ts: i64, user: &str, ip: &str) {
        db.audit_at(ts, None, Some(user), Some(ip), "login", None)
            .unwrap();
    }

    fn state_of(db: &Db, id: &str) -> String {
        db.get_alert_rule(id).unwrap().unwrap().state
    }

    fn waf_path(tag: &str) -> PathBuf {
        use std::sync::atomic::AtomicU64;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-alerting-waf-{}-{n}-{tag}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("block.log")
    }

    fn block_line(ts: i64) -> String {
        format!(
            "{}\t203.0.113.9\texample.com\t\"GET /admin HTTP/1.1\"\t403\tsignature\t\"ua\"\n",
            zaobot_playbook::time::fmt_iso(ts)
        )
    }

    fn append_block(path: &Path, ts: i64) {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        file.write_all(block_line(ts).as_bytes()).unwrap();
    }

    #[derive(Clone, Copy, Debug)]
    enum EventSource {
        LoginFailed,
        LoginNewIp,
        WafBlock,
        SecurityChange,
    }

    impl EventSource {
        fn metric(self) -> &'static str {
            match self {
                Self::LoginFailed => "login_failed",
                Self::LoginNewIp => "login_new_ip",
                Self::WafBlock => "waf_block",
                Self::SecurityChange => "security_change",
            }
        }

        fn seed(self, db: &Db, path: &Path, ts: i64, n: usize, seq: &mut usize) {
            match self {
                Self::LoginFailed => {
                    for _ in 0..n {
                        audit(db, ts, "login_failed", None);
                    }
                }
                Self::LoginNewIp => {
                    for _ in 0..n {
                        *seq += 1;
                        let ip = format!("10.9.{}.{}", (*seq / 250) % 250, *seq % 250);
                        login_at(db, ts, "admin", &ip);
                    }
                }
                Self::WafBlock => {
                    for _ in 0..n {
                        append_block(path, ts);
                    }
                }
                Self::SecurityChange => {
                    for _ in 0..n {
                        audit(
                            db,
                            ts,
                            "playbook_run",
                            Some("firewall_allow | ok | firewall_allow | dry=false | port=22"),
                        );
                    }
                }
            }
        }
    }

    /// 四种事件源共用同一状态机：严格阈值边界、持续窗口、恢复、冷却。
    #[tokio::test]
    async fn event_sources_threshold_duration_recovery_and_cooldown() {
        for source in [
            EventSource::LoginFailed,
            EventSource::LoginNewIp,
            EventSource::WafBlock,
            EventSource::SecurityChange,
        ] {
            let metric = source.metric();
            let db = Db::open_memory().unwrap();
            db.insert_alert_rule(&rule("ev", metric, "gt", 1.0, 1))
                .unwrap();
            let stub = Stub::new();
            let (t, clock) = clock_at(NOW);
            let path = waf_path(metric);
            let ev =
                Evaluator::new(db.clone(), stub.clone(), clock, 4).with_block_log(path.clone());
            let mut seq = 0usize;

            source.seed(&db, &path, NOW - 50, 1, &mut seq);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ev"), "ok", "{metric}: 等于阈值不触发");

            source.seed(&db, &path, NOW - 40, 1, &mut seq);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ev"), "pending", "{metric}");
            assert!(stub.calls().is_empty(), "{metric}: pending 不通知");

            t.fetch_add(60, Ordering::SeqCst);
            source.seed(&db, &path, NOW + 50, 2, &mut seq);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ev"), "firing", "{metric}");
            assert_eq!(stub.kinds(), vec!["firing"], "{metric}");
            let text = &stub.calls()[0].2;
            assert!(
                text.contains(MetricKind::parse(metric).unwrap().label()),
                "{metric}: {text}"
            );
            assert!(text.contains("次"), "{metric}: {text}");

            t.fetch_add(60, Ordering::SeqCst);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ev"), "ok", "{metric}: 无事件应恢复");
            assert_eq!(stub.kinds(), vec!["firing", "resolved"], "{metric}");
            let (_, resolved_value, resolved_text) = stub.calls()[1].clone();
            assert_eq!(resolved_value, Some(0.0), "{metric}");
            assert!(resolved_text.contains("当前 0 次"), "{resolved_text}");

            t.fetch_add(60, Ordering::SeqCst);
            source.seed(&db, &path, NOW + 170, 2, &mut seq);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ev"), "pending", "{metric}");
            t.fetch_add(60, Ordering::SeqCst);
            source.seed(&db, &path, NOW + 230, 2, &mut seq);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ev"), "firing", "{metric}");
            assert_eq!(stub.calls().len(), 2, "{metric}: 冷却期内不再通知");
        }
    }

    /// 事件指标没有数据时是 0，而不是「没有采样点 → 跳过」。
    #[tokio::test]
    async fn event_metric_zero_is_evaluated_not_skipped() {
        let db = Db::open_memory().unwrap();
        db.insert_alert_rule(&rule("zero", "login_failed", "lt", 1.0, 1))
            .unwrap();
        db.insert_alert_rule(&rule("waf0", "waf_block", "gt", 0.0, 1))
            .unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let missing = std::env::temp_dir().join(format!(
            "zaobot-alerting-missing-{}.log",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&missing);
        let ev = Evaluator::new(db.clone(), stub.clone(), clock, 4).with_block_log(missing);
        ev.run_once().await;
        assert_eq!(
            state_of(&db, "zero"),
            "pending",
            "0 < 1 是真实数据，不能跳过"
        );
        assert_eq!(state_of(&db, "waf0"), "ok", "缺失日志按 0");
        assert!(stub.calls().is_empty());
    }

    /// 新 IP：与该用户窗口前的成功登录历史比较，按 IP 去重；NAT 误报可接受。
    #[tokio::test]
    async fn login_new_ip_uses_per_user_history_and_distinct_ips() {
        let db = Db::open_memory().unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = Evaluator::new(db.clone(), stub, clock, 4);
        // 窗口前的历史
        login_at(&db, NOW - 3_600, "alice", "1.1.1.1");
        login_at(&db, NOW - 3_500, "bob", "2.2.2.2");
        // 窗口内
        login_at(&db, NOW - 100, "alice", "1.1.1.1"); // 已知
        login_at(&db, NOW - 90, "alice", "3.3.3.3"); // 新
        login_at(&db, NOW - 80, "alice", "3.3.3.3"); // 同一新 IP 只计一次
        login_at(&db, NOW - 70, "bob", "3.3.3.3"); // bob 的新 IP，但 IP 去重
        login_at(&db, NOW - 60, "carol", "4.4.4.4"); // 新
        let n = ev
            .event_value(MetricKind::LoginNewIp, NOW - 600, NOW)
            .unwrap();
        assert_eq!(n, 2.0, "3.3.3.3 与 4.4.4.4");
    }

    /// 安全变更映射：只认内置安全剧本（非预演）、WAF 设置、IP 白名单；
    /// 告警规则自身写入不算（防自触发）。
    #[tokio::test]
    async fn security_change_mapping_is_precise_and_excludes_alert_rules() {
        let db = Db::open_memory().unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = Evaluator::new(db.clone(), stub, clock, 4);

        audit(
            &db,
            NOW - 10,
            "playbook_run",
            Some("firewall_allow | ok | firewall_allow | dry=false | port=22"),
        );
        audit(
            &db,
            NOW - 20,
            "playbook_run",
            Some("ssh_harden | ok | ssh_harden | dry=false | -"),
        );
        audit(
            &db,
            NOW - 30,
            "playbook_run",
            Some("fail2ban_ban | ok | waf_ban | dry=false | ip=203.0.113.9"),
        );
        audit(
            &db,
            NOW - 40,
            "playbook_run",
            Some("waf_apply | ok | waf_apply | dry=false | -"),
        );
        audit(&db, NOW - 50, "waf_settings", Some("enabled=true saved"));
        audit(
            &db,
            NOW - 60,
            "settings_changed",
            Some("access.allow_cidrs: `1.2.3.4/32` -> `1.2.3.4/32,5.6.7.8/32`"),
        );
        // 以下都不该计入
        audit(
            &db,
            NOW - 70,
            "playbook_run",
            Some("ssh_harden | ok | ssh_harden | dry=true | -"),
        );
        audit(
            &db,
            NOW - 80,
            "playbook_run",
            Some("backup_dir | ok | backup_dir | dry=false | -"),
        );
        audit(
            &db,
            NOW - 90,
            "settings_changed",
            Some("log.retention_days=90"),
        );
        audit(
            &db,
            NOW - 100,
            "alert_rule_created",
            Some("安全变更 (security_change gt 1, 10 分钟)"),
        );
        audit(
            &db,
            NOW - 110,
            "alert_rule_updated",
            Some("安全变更 (security_change gt 1, 10 分钟)"),
        );
        audit(&db, NOW - 120, "waf_ban", Some("ip=203.0.113.9 status=ok"));
        audit(&db, NOW - 130, "alert_test", Some("安全变更 发送成功"));

        let n = ev
            .event_value(MetricKind::SecurityChange, NOW - 600, NOW)
            .unwrap();
        assert_eq!(
            n, 6.0,
            "firewall + ssh + fail2ban + waf_apply + waf_settings + allowlist"
        );
    }

    /// WAF 拦截：窗口内、忽略坏行、文件缺失按 0。
    #[tokio::test]
    async fn waf_block_counts_window_and_missing_log_is_zero() {
        use std::io::Write;
        let path = waf_path("window");
        append_block(&path, NOW - 30);
        append_block(&path, NOW - 20);
        append_block(&path, NOW - 700);
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(b"garbage line\n").unwrap();

        let db = Db::open_memory().unwrap();
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = Evaluator::new(db.clone(), stub.clone(), clock, 4).with_block_log(path.clone());
        assert_eq!(
            ev.event_value(MetricKind::WafBlock, NOW - 600, NOW)
                .unwrap(),
            2.0
        );

        let missing = path.with_file_name("missing.log");
        let ev2 = Evaluator::new(db, stub, clock_at(NOW).1, 4).with_block_log(missing);
        assert_eq!(
            ev2.event_value(MetricKind::WafBlock, NOW - 600, NOW)
                .unwrap(),
            0.0
        );
    }

    /// 文件超过尾部预算：尾段能证明覆盖整个窗口才计数；否则按 0。
    #[test]
    fn waf_block_truncated_tail_requires_window_coverage() {
        let db = Db::open_memory().unwrap();
        let stub = Stub::new();

        // 尾段从窗口前的旧记录开始：窗口被完整覆盖，只数窗口内的 1 条。
        let covered = waf_path("truncated-covered");
        let mut text = block_line(NOW - 7_200).repeat(8_000);
        text.push_str(&block_line(NOW - 30));
        std::fs::write(&covered, text).unwrap();
        let ev =
            Evaluator::new(db.clone(), stub.clone(), clock_at(NOW).1, 4).with_block_log(covered);
        assert_eq!(ev.waf_block_count(NOW - 600, NOW), 1);

        // 尾段最早一条就落在窗口内：未读前缀可能还有窗口内的行，按 0。
        let uncovered = waf_path("truncated-uncovered");
        let text = block_line(NOW - 10).repeat(8_000);
        std::fs::write(&uncovered, text).unwrap();
        let ev = Evaluator::new(db, stub, clock_at(NOW).1, 4).with_block_log(uncovered);
        assert_eq!(ev.waf_block_count(NOW - 600, NOW), 0);
    }

    // ---------------- SSH 登录指标（sshd journal） ----------------

    /// 混合 Accepted / Failed / Invalid / 无关行：大小写不敏感，
    /// 同一行同时命中多个模式也只计一次。
    #[tokio::test]
    async fn ssh_login_counts_mixed_journal_lines() {
        let journal = "\
Accepted publickey for deploy from 203.0.113.5 port 55022 ssh2: ED25519 SHA256:abc
Accepted password for root from 198.51.100.7 port 40122 ssh2
Failed password for root from 203.0.113.9 port 22 ssh2
failed password for invalid user admin from 203.0.113.10 port 22 ssh2
Failed publickey for e2e from 203.0.113.11 port 22 ssh2
Invalid user oracle from 203.0.113.12 port 22
invalid USER from 203.0.113.13 port 22
Failed password for invalid user bob from 203.0.113.14 port 22 ssh2
Connection closed by authenticating user root 203.0.113.9 port 22
Received disconnect from 203.0.113.15 port 22:11: byebye
";
        let db = Db::open_memory().unwrap();
        let mock = Arc::new(MockRunner::new().stub_ok("journalctl", journal));
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4).with_runner(mock);
        assert_eq!(
            ev.ssh_login_count(MetricKind::SshLoginFailed, NOW - 600, NOW)
                .await,
            6.0,
            "Failed password ×3 + Failed publickey + Invalid user ×2，双重命中的行各计一次"
        );
        assert_eq!(
            ev.ssh_login_count(MetricKind::SshLoginSuccess, NOW - 600, NOW)
                .await,
            2.0
        );
    }

    /// 固定 argv、`@since`、10 秒超时、256 KiB 上限，不经 shell。
    #[tokio::test]
    async fn ssh_login_uses_fixed_argv_since_timeout_and_cap() {
        let db = Db::open_memory().unwrap();
        let mock = Arc::new(MockRunner::new().stub_ok("journalctl", ""));
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4).with_runner(mock.clone());
        let since = NOW - 600;
        assert_eq!(
            ev.ssh_login_count(MetricKind::SshLoginFailed, since, NOW)
                .await,
            0.0
        );
        let specs = mock.specs();
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].program, "journalctl");
        assert_eq!(
            specs[0].args,
            vec![
                "--no-pager",
                "-o",
                "cat",
                "--since",
                "@99400",
                "-u",
                "ssh",
                "-u",
                "sshd",
                "-u",
                "sshd-session",
            ]
        );
        assert_eq!(specs[0].timeout, Duration::from_secs(10));
        assert_eq!(specs[0].max_output, 256 * 1024);
        assert!(specs[0].stdin.is_none(), "不得注入 stdin");
        assert!(specs[0].env.is_empty(), "不得注入环境变量");
        assert!(
            !matches!(specs[0].program.as_str(), "sh" | "bash" | "cmd"),
            "不得经过 shell"
        );
    }

    /// runner 缺席 / journalctl 不可用 / 退出非 0：都按 0，不报错。
    #[tokio::test]
    async fn ssh_login_failures_count_zero() {
        let db = Db::open_memory().unwrap();

        // 未接入 runner。
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4);
        assert_eq!(
            ev.ssh_login_count(MetricKind::SshLoginFailed, NOW - 600, NOW)
                .await,
            0.0
        );

        // journalctl 不存在：MockRunner 未打桩 → Unavailable。
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4)
            .with_runner(Arc::new(MockRunner::new()));
        assert_eq!(
            ev.ssh_login_count(MetricKind::SshLoginSuccess, NOW - 600, NOW)
                .await,
            0.0
        );

        // journal 不可读：退出非 0。
        let mock = Arc::new(MockRunner::new().stub(
            "journalctl",
            CmdOutput::fail(1, "Failed to connect to bus: No such file or directory"),
        ));
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4).with_runner(mock);
        assert_eq!(
            ev.ssh_login_count(MetricKind::SshLoginFailed, NOW - 600, NOW)
                .await,
            0.0
        );
    }

    /// 复用状态机：窗口内命中 → pending → firing → journal 清零 → resolved。
    #[tokio::test]
    async fn ssh_login_rule_triggers_and_recovers() {
        for (metric, hit_line) in [
            (
                "ssh_login_failed",
                "Failed password for root from 203.0.113.9 port 22 ssh2\n",
            ),
            (
                "ssh_login_success",
                "Accepted password for root from 203.0.113.9 port 22 ssh2\n",
            ),
        ] {
            let db = Db::open_memory().unwrap();
            db.insert_alert_rule(&rule("ssh", metric, "gt", 1.0, 1))
                .unwrap();
            let stub = Stub::new();
            let (t, clock) = clock_at(NOW);
            let hit = format!("{hit_line}{hit_line}");
            let mock = Arc::new(MockRunner::new().stub_seq(
                "journalctl",
                vec![
                    CmdOutput::ok(hit.clone()),
                    CmdOutput::ok(hit),
                    CmdOutput::ok(""),
                ],
            ));
            let ev = evaluator(&db, stub.clone(), clock, 4).with_runner(mock);

            ev.run_once().await;
            assert_eq!(state_of(&db, "ssh"), "pending", "{metric}");
            assert!(stub.calls().is_empty(), "{metric}: pending 不通知");

            t.fetch_add(60, Ordering::SeqCst);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ssh"), "firing", "{metric}");
            assert_eq!(stub.kinds(), vec!["firing"], "{metric}");
            let firing = &stub.calls()[0];
            assert_eq!(firing.1, Some(2.0), "{metric}");
            let label = MetricKind::parse(metric).unwrap().label();
            assert!(firing.2.contains(label), "{metric}: {}", firing.2);
            assert!(firing.2.contains("阈值 1 次"), "{metric}: {}", firing.2);

            t.fetch_add(60, Ordering::SeqCst);
            ev.run_once().await;
            assert_eq!(state_of(&db, "ssh"), "ok", "{metric}: 无命中应恢复");
            assert_eq!(stub.kinds(), vec!["firing", "resolved"], "{metric}");
            let resolved = &stub.calls()[1];
            assert_eq!(resolved.1, Some(0.0), "{metric}");
            assert!(resolved.2.contains("当前 0 次"), "{metric}: {}", resolved.2);
        }
    }

    /// journalctl 故障时按 0：已 firing 的规则恢复，不会永远悬着。
    #[tokio::test]
    async fn ssh_login_rule_recovers_when_journal_unavailable() {
        let mut r = rule("ssh", "ssh_login_failed", "gt", 1.0, 1);
        r.state = "firing".to_string();
        r.firing_since = Some(NOW - 300);
        r.last_notified_at = Some(NOW - 300);
        let db = db_with(&r);
        let stub = Stub::new();
        let mock = Arc::new(MockRunner::new().stub(
            "journalctl",
            CmdOutput::fail(1, "Failed to connect to bus: No such file or directory"),
        ));
        let ev = evaluator(&db, stub.clone(), clock_at(NOW).1, 4).with_runner(mock);
        ev.run_once().await;
        assert_eq!(state_of(&db, "ssh"), "ok");
        assert_eq!(stub.kinds(), vec!["resolved"]);
        assert_eq!(stub.calls()[0].1, Some(0.0));
        assert!(
            stub.calls()[0].2.contains("当前 0 次"),
            "{}",
            stub.calls()[0].2
        );
    }

    #[test]
    fn read_tail_keeps_only_the_last_bytes() {
        let path = waf_path("tail");
        std::fs::write(&path, "aaaa\nbbbb\ncccc\n").unwrap();
        let (text, truncated) = read_tail(&path, 10).unwrap();
        assert!(truncated);
        assert_eq!(text, "bbbb\ncccc\n");
        let (text, truncated) = read_tail(&path, 1024).unwrap();
        assert!(!truncated);
        assert_eq!(text, "aaaa\nbbbb\ncccc\n");
    }

    #[test]
    fn parses_nginx_iso_timestamps() {
        assert_eq!(parse_iso_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_secs("1970-01-01T08:00:00+08:00"), Some(0));
        assert_eq!(
            parse_iso_secs("2026-11-20T12:00:00+08:00"),
            parse_iso_secs("2026-11-20T04:00:00Z")
        );
        assert_eq!(parse_iso_secs("2026-02-30T00:00:00Z"), None);
        assert_eq!(parse_iso_secs("2026-11-20T24:00:00Z"), None);
        assert_eq!(parse_iso_secs("not-a-time"), None);
    }

    // ---------------- 磁盘健康 / 温度（C28-01） ----------------

    /// 生成 `lsblk -J -d` 数据。`paths` 决定每块盘的设备路径：测试用
    /// `/dev/null` 与 `/dev/zero`，二者在 Linux 上都能 canonicalize 回 /dev 下。
    fn health_lsblk(paths: &[&str]) -> String {
        let devices: Vec<Value> = paths
            .iter()
            .enumerate()
            .map(|(i, path)| {
                json!({
                    "name": format!("sd{}", (b'a' + i as u8) as char),
                    "path": path,
                    "type": "disk",
                    "model": "Test Disk",
                    "serial": format!("S{i}"),
                    "size": "1T",
                    "tran": "sata",
                })
            })
            .collect();
        json!({ "blockdevices": devices }).to_string()
    }

    fn smartctl_json(passed: bool, temp: Option<i64>) -> String {
        let mut value = json!({
            "smart_status": { "passed": passed },
            "model_name": "Test Disk",
            "serial_number": "S0",
        });
        if let Some(temp) = temp {
            value["temperature"] = json!({ "current": temp });
        }
        value.to_string()
    }

    fn disk_evaluator(
        db: &Db,
        stub: Arc<dyn Notifier>,
        clock: Clock,
        runner: Arc<dyn CommandRunner>,
    ) -> Evaluator {
        Evaluator::new(db.clone(), stub, clock, 4).with_runner(runner)
    }

    /// health 0 → 1 触发、缓存内不重复探测、900 秒后重新探测并恢复。
    #[tokio::test]
    async fn disk_health_fires_and_resolves_from_cached_snapshot() {
        let db = db_with(&rule("dh", "disk_health", "gt", 0.0, 1));
        let stub = Stub::new();
        let (t, clock) = clock_at(NOW);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "lsblk",
                    &["-J"],
                    CmdOutput::ok(health_lsblk(&["/dev/null"])),
                )
                .stub_seq(
                    "smartctl",
                    vec![
                        CmdOutput::ok(smartctl_json(false, Some(35))),
                        CmdOutput::ok(smartctl_json(true, Some(35))),
                    ],
                ),
        );
        let ev = disk_evaluator(&db, stub.clone(), clock, mock.clone());

        // 第一轮：存在失败盘 → 1 > 0 → pending，不通知。
        ev.run_once().await;
        let row = db.get_alert_rule("dh").unwrap().unwrap();
        assert_eq!(row.state, "pending");
        assert_eq!(row.pending_since, Some(NOW));
        assert!(stub.calls().is_empty(), "pending 不该通知");

        // 60 秒后仍在 15 分钟缓存内：不重新探测，直接转 firing。
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "dh"), "firing");
        assert_eq!(stub.kinds(), vec!["firing"]);
        let firing = &stub.calls()[0];
        assert_eq!(firing.1, Some(1.0), "事件值应是 1");
        assert!(firing.2.contains("磁盘健康 存在失败磁盘"), "{}", firing.2);
        assert!(firing.2.contains("阈值 0"), "{}", firing.2);
        assert!(
            firing.2.contains("SMART 失败磁盘"),
            "建议文案缺失：{}",
            firing.2
        );

        // firing 期间不重复通知。
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(stub.calls().len(), 1);

        // NOW + 900：缓存过期，重新探测为全部通过 → resolved，用当前值。
        t.fetch_add(780, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "dh"), "ok");
        assert_eq!(stub.kinds(), vec!["firing", "resolved"]);
        let resolved = &stub.calls()[1];
        assert_eq!(resolved.1, Some(0.0), "恢复事件带当前值");
        assert!(resolved.2.contains("当前 全部通过"), "{}", resolved.2);

        // 900 秒内只探测两次：lsblk 与 smartctl 各 2 次。
        let calls = mock.calls();
        assert_eq!(calls.iter().filter(|c| c.starts_with("lsblk ")).count(), 2);
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("smartctl ")).count(),
            2
        );
    }

    /// unknown 或缺少 smartctl：没有样本，保持原状态、不发通知。
    #[tokio::test]
    async fn disk_health_unknown_or_missing_tool_is_no_sample() {
        let cases: Vec<(&str, Arc<dyn CommandRunner>)> = vec![
            (
                "missing-tool",
                Arc::new(MockRunner::new().stub_args(
                    "lsblk",
                    &["-J"],
                    CmdOutput::ok(health_lsblk(&["/dev/null"])),
                )),
            ),
            (
                "unknown",
                Arc::new(
                    MockRunner::new()
                        .stub_args(
                            "lsblk",
                            &["-J"],
                            CmdOutput::ok(health_lsblk(&["/dev/null"])),
                        )
                        .stub_ok("smartctl", "{}"),
                ),
            ),
        ];
        for (tag, runner) in cases {
            let mut r = rule("dh", "disk_health", "gt", 0.0, 1);
            r.state = "pending".to_string();
            r.pending_since = Some(NOW - 60);
            let db = db_with(&r);
            let stub = Stub::new();
            let ev = disk_evaluator(&db, stub.clone(), clock_at(NOW).1, runner);
            ev.run_once().await;
            let row = db.get_alert_rule("dh").unwrap().unwrap();
            assert_eq!(row.state, "pending", "{tag}: 无样本不该迁移");
            assert_eq!(row.pending_since, Some(NOW - 60), "{tag}");
            assert!(stub.calls().is_empty(), "{tag}");
            assert!(db.alert_events(10).unwrap().is_empty(), "{tag}");
        }
    }

    /// 温度阈值触发/恢复；恢复通知带当前温度。
    #[tokio::test]
    async fn disk_temp_fires_and_resolves_with_current_value() {
        let db = db_with(&rule("dt", "disk_temp", "gt", 55.0, 1));
        let stub = Stub::new();
        let (t, clock) = clock_at(NOW);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "lsblk",
                    &["-J"],
                    CmdOutput::ok(health_lsblk(&["/dev/null"])),
                )
                .stub_seq(
                    "smartctl",
                    vec![
                        CmdOutput::ok(smartctl_json(true, Some(60))),
                        CmdOutput::ok(smartctl_json(true, Some(40))),
                    ],
                ),
        );
        let ev = disk_evaluator(&db, stub.clone(), clock, mock);

        ev.run_once().await;
        assert_eq!(state_of(&db, "dt"), "pending");
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "dt"), "firing");
        let firing = &stub.calls()[0];
        assert_eq!(firing.1, Some(60.0));
        assert!(firing.2.contains("磁盘温度 60.0°C"), "{}", firing.2);
        assert!(firing.2.contains("阈值 55.0°C"), "{}", firing.2);

        // 900 秒后重新探测到 40°C：恢复通知带当前值，不是峰值。
        t.fetch_add(840, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "dt"), "ok");
        let resolved = &stub.calls()[1];
        assert_eq!(resolved.1, Some(40.0));
        assert!(resolved.2.contains("当前 40.0°C"), "{}", resolved.2);
    }

    /// 多块盘取最高温度（不是平均，也不是最后一块）。
    #[tokio::test]
    async fn disk_temp_takes_max_across_devices() {
        let db = db_with(&rule("dt", "disk_temp", "gt", 55.0, 1));
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "lsblk",
                    &["-J"],
                    CmdOutput::ok(health_lsblk(&["/dev/null", "/dev/zero"])),
                )
                .stub_args(
                    "smartctl",
                    &["-aj", "/dev/null"],
                    CmdOutput::ok(smartctl_json(true, Some(48))),
                )
                .stub_args(
                    "smartctl",
                    &["-aj", "/dev/zero"],
                    CmdOutput::ok(smartctl_json(true, Some(61))),
                ),
        );
        let ev = disk_evaluator(&db, Stub::new(), clock_at(NOW).1, mock);
        assert_eq!(
            ev.disk_value(MetricKind::DiskTemp, NOW).await.unwrap(),
            Some(61.0)
        );
    }

    /// 可读但没有温度字段：disk_temp 无样本，保持 pending。
    #[tokio::test]
    async fn disk_temp_without_temperature_is_no_sample() {
        let mut r = rule("dt", "disk_temp", "gt", 55.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        let db = db_with(&r);
        let stub = Stub::new();
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "lsblk",
                    &["-J"],
                    CmdOutput::ok(health_lsblk(&["/dev/null"])),
                )
                .stub("smartctl", CmdOutput::ok(smartctl_json(true, None))),
        );
        let ev = disk_evaluator(&db, stub.clone(), clock_at(NOW).1, mock);
        ev.run_once().await;
        assert_eq!(state_of(&db, "dt"), "pending");
        assert_eq!(
            db.get_alert_rule("dt").unwrap().unwrap().pending_since,
            Some(NOW - 60)
        );
        assert!(stub.calls().is_empty());
    }

    /// 多条磁盘规则共用一次探测；15 分钟内只探测一次；固定 argv、无 shell。
    #[tokio::test]
    async fn disk_rules_share_one_probe_and_use_fixed_argv() {
        let db = db_with(&rule("dh", "disk_health", "gt", 0.0, 1));
        db.insert_alert_rule(&rule("dt", "disk_temp", "gt", 100.0, 1))
            .unwrap();
        let stub = Stub::new();
        let (t, clock) = clock_at(NOW);
        let mock = Arc::new(
            MockRunner::new()
                .stub_args(
                    "lsblk",
                    &["-J"],
                    CmdOutput::ok(health_lsblk(&["/dev/null"])),
                )
                .stub("smartctl", CmdOutput::ok(smartctl_json(true, Some(35)))),
        );
        let ev = disk_evaluator(&db, stub.clone(), clock, mock.clone());

        ev.run_once().await; // 两条规则共用同一次探测
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await; // TTL 内复用缓存，不再探测

        assert_eq!(state_of(&db, "dh"), "ok");
        assert_eq!(state_of(&db, "dt"), "ok");
        assert!(stub.calls().is_empty());
        let calls = mock.calls();
        assert_eq!(calls.iter().filter(|c| c.starts_with("lsblk ")).count(), 1);
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("smartctl ")).count(),
            1
        );

        // 固定 argv、5 秒超时，不经过 shell。
        let specs = mock.specs();
        assert_eq!(specs.len(), 2, "{specs:?}");
        assert_eq!(specs[0].program, "lsblk");
        assert_eq!(
            specs[0].args,
            vec!["-J", "-d", "-o", "NAME,PATH,TYPE,MODEL,SERIAL,SIZE,TRAN"]
        );
        assert_eq!(specs[0].timeout, std::time::Duration::from_secs(5));
        assert_eq!(specs[1].program, "smartctl");
        assert_eq!(specs[1].args, vec!["-aj", "/dev/null"]);
        assert_eq!(specs[1].timeout, std::time::Duration::from_secs(5));
        assert!(
            specs
                .iter()
                .all(|s| s.program != "sh" && s.program != "bash" && s.program != "cmd"),
            "不得经过 shell：{specs:?}"
        );
        assert!(calls.iter().all(|c| !c.contains(';')));

        // 过了 TTL 重新探测；第二条规则仍复用这次新快照。
        t.fetch_add(900, Ordering::SeqCst);
        ev.run_once().await;
        let calls = mock.calls();
        assert_eq!(calls.iter().filter(|c| c.starts_with("lsblk ")).count(), 2);
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("smartctl ")).count(),
            2
        );
    }

    /// 没有 runner：磁盘规则本轮跳过，不探测、不迁移。
    #[tokio::test]
    async fn disk_rules_without_runner_are_skipped() {
        let db = db_with(&rule("dh", "disk_health", "gt", 0.0, 1));
        db.insert_alert_rule(&rule("dt", "disk_temp", "gt", 55.0, 1))
            .unwrap();
        let stub = Stub::new();
        let ev = evaluator(&db, stub.clone(), clock_at(NOW).1, 4);
        ev.run_once().await;
        assert_eq!(state_of(&db, "dh"), "ok");
        assert_eq!(state_of(&db, "dt"), "ok");
        assert!(stub.calls().is_empty());
    }

    // ---------------- 证书剩余天数（R-21a C4） ----------------

    fn cert_day() -> i64 {
        CERT_DAY_SECS
    }

    /// 在临时目录里造证书/私钥文件（内容无关紧要，评估器只检查是否存在），
    /// 并插入 `certificates` 记录。`write_cert` / `write_key` 用来模拟文件丢失。
    fn cert_with_files(
        db: &Db,
        id: &str,
        not_after: i64,
        write_cert: bool,
        write_key: bool,
    ) -> PathBuf {
        use std::sync::atomic::AtomicU64;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-alerting-cert-{}-{n}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        if write_cert {
            std::fs::write(&cert_path, "CERT").unwrap();
        }
        if write_key {
            std::fs::write(&key_path, "KEY").unwrap();
        }
        db.insert_certificate(&zaobot_core::db::CertificateRow {
            id: id.into(),
            name: format!("证书-{id}"),
            domain: "example.com".into(),
            source: "path".into(),
            cert_path: cert_path.to_string_lossy().into_owned(),
            key_path: key_path.to_string_lossy().into_owned(),
            not_after,
            fingerprint: "AA:BB".into(),
            created_at: 1,
        })
        .unwrap();
        dir
    }

    /// 阈值边界：30/14 不触发（`lt` 是严格比较），7/0/已过期为负数都触发。
    #[tokio::test]
    async fn cert_days_left_threshold_boundaries_include_expired() {
        for (offset_days, expected) in [
            (30i64, "ok"),
            (14, "ok"),
            (7, "pending"),
            (0, "pending"),
            (-1, "pending"),
        ] {
            let db = Db::open_memory().unwrap();
            db.insert_alert_rule(&rule("cert", "cert_days_left", "lt", 14.0, 1))
                .unwrap();
            cert_with_files(&db, "c", NOW + offset_days * cert_day(), true, true);
            let stub = Stub::new();
            let (_t, clock) = clock_at(NOW);
            let ev = evaluator(&db, stub.clone(), clock, 4);

            assert_eq!(
                ev.cert_days_left(NOW).unwrap(),
                Some(offset_days as f64),
                "{offset_days} 天"
            );
            ev.run_once().await;
            assert_eq!(state_of(&db, "cert"), expected, "{offset_days} 天");
            assert!(stub.calls().is_empty(), "pending 不发通知");
        }

        // 向下取整：过期 1 秒也已经是 -1 天，而不是截断成 0。
        let db = Db::open_memory().unwrap();
        cert_with_files(&db, "expired", NOW - 1, true, true);
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4);
        assert_eq!(ev.cert_days_left(NOW).unwrap(), Some(-1.0));
    }

    /// `not_after <= 0` 是历史/异常值：跳过、不参与最小值，也不能把
    /// 巨大的负数带进告警；有效但过期的证书（`not_after > 0`）仍触发。
    #[tokio::test]
    async fn cert_days_left_skips_non_positive_not_after() {
        // ① + ④：一条 0、一条负值都不影响有效证书的最小值（30 天 → 不触发）。
        let db = Db::open_memory().unwrap();
        db.insert_alert_rule(&rule("cert", "cert_days_left", "lt", 14.0, 1))
            .unwrap();
        cert_with_files(&db, "zero", 0, true, true);
        cert_with_files(&db, "negative", -cert_day(), true, true);
        cert_with_files(&db, "valid-far", NOW + 30 * cert_day(), true, true);
        let ev = evaluator(&db, Stub::new(), clock_at(NOW).1, 4);
        assert_eq!(ev.cert_days_left(NOW).unwrap(), Some(30.0));
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "ok");

        // ④：混合有效 7 天 + 无效行，最小值仍是 7。
        cert_with_files(&db, "valid-soon", NOW + 7 * cert_day(), true, true);
        assert_eq!(ev.cert_days_left(NOW).unwrap(), Some(7.0));

        // ②：全部行都无效 → 无样本，保持 pending，不伪造 0。
        let mut r = rule("only-bad", "cert_days_left", "lt", 14.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        let bad_db = db_with(&r);
        cert_with_files(&bad_db, "zero", 0, true, true);
        cert_with_files(&bad_db, "negative", -cert_day(), true, true);
        let stub = Stub::new();
        let bad_ev = evaluator(&bad_db, stub.clone(), clock_at(NOW).1, 4);
        assert_eq!(bad_ev.cert_days_left(NOW).unwrap(), None);
        bad_ev.run_once().await;
        let row = bad_db.get_alert_rule("only-bad").unwrap().unwrap();
        assert_eq!(row.state, "pending");
        assert_eq!(row.pending_since, Some(NOW - 60));
        assert!(stub.calls().is_empty());

        // ③：有效但已过期（`not_after` 仍是正数）→ 负数参与并触发。
        let expired_db = Db::open_memory().unwrap();
        expired_db
            .insert_alert_rule(&rule("expired", "cert_days_left", "lt", 14.0, 1))
            .unwrap();
        cert_with_files(&expired_db, "old", NOW - cert_day(), true, true);
        let expired_ev = evaluator(&expired_db, Stub::new(), clock_at(NOW).1, 4);
        assert_eq!(expired_ev.cert_days_left(NOW).unwrap(), Some(-1.0));
        expired_ev.run_once().await;
        assert_eq!(state_of(&expired_db, "expired"), "pending");
    }

    /// 多证书取最小值；不可用证书（文件缺失）不参与。
    #[tokio::test]
    async fn cert_days_left_takes_minimum_and_ignores_unusable() {
        let db = Db::open_memory().unwrap();
        db.insert_alert_rule(&rule("cert", "cert_days_left", "lt", 14.0, 1))
            .unwrap();
        cert_with_files(&db, "far", NOW + 30 * cert_day(), true, true);
        cert_with_files(&db, "soon", NOW + 7 * cert_day(), true, true);
        // 文件缺失的记录剩余 1 天，但不可用，不参与最小值。
        cert_with_files(&db, "missing-key", NOW + cert_day(), true, false);
        cert_with_files(&db, "missing-cert", NOW + cert_day(), false, true);

        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);
        assert_eq!(ev.cert_days_left(NOW).unwrap(), Some(7.0));
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "pending");
    }

    /// 无证书 / 只有不可用证书：没有样本，不迁移状态、不伪造 0。
    #[tokio::test]
    async fn cert_days_left_without_usable_cert_is_no_sample() {
        let mut r = rule("cert", "cert_days_left", "lt", 14.0, 1);
        r.state = "pending".to_string();
        r.pending_since = Some(NOW - 60);
        let db = db_with(&r);
        let stub = Stub::new();
        let (_t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        assert_eq!(ev.cert_days_left(NOW).unwrap(), None);
        ev.run_once().await;
        let row = db.get_alert_rule("cert").unwrap().unwrap();
        assert_eq!(row.state, "pending", "无样本时保持原状态");
        assert_eq!(row.pending_since, Some(NOW - 60));
        assert!(stub.calls().is_empty());
        assert!(db.alert_events(10).unwrap().is_empty());

        cert_with_files(&db, "broken", NOW + cert_day(), true, false);
        assert_eq!(ev.cert_days_left(NOW).unwrap(), None, "不可用证书不算样本");
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "pending");
        assert!(db.alert_events(10).unwrap().is_empty());
    }

    /// 复用状态机：触发 → 续期恢复（带当前值）→ 冷却期内再触发不发通知。
    #[tokio::test]
    async fn cert_days_left_fires_resolves_and_respects_cooldown() {
        let db = db_with(&rule("cert", "cert_days_left", "lt", 14.0, 1));
        // 起始余 7 天；+60 秒的评估里仍是 7 天，文案可精确断言。
        cert_with_files(&db, "c", NOW + 7 * cert_day() + 60, true, true);
        let stub = Stub::new();
        let (t, clock) = clock_at(NOW);
        let ev = evaluator(&db, stub.clone(), clock, 4);

        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "pending");
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "firing");
        assert_eq!(stub.kinds(), vec!["firing"]);
        let text = &stub.calls()[0].2;
        assert!(text.contains("证书剩余天数 7 天"), "{text}");
        assert!(text.contains("低于阈值 14 天"), "{text}");

        // 续期到 30 天：恢复通知带的是当前值，不是「峰值」。
        db.update_certificate_meta("c", NOW + 120 + 30 * cert_day(), "CC:DD")
            .unwrap();
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "ok");
        assert_eq!(stub.kinds(), vec!["firing", "resolved"]);
        let (_, value, resolved) = stub.calls()[1].clone();
        assert_eq!(value, Some(30.0));
        assert!(resolved.contains("当前 30 天"), "{resolved}");

        // 600 秒冷却内再次跌到 3 天：状态照常 firing，但不发通知。
        db.update_certificate_meta("c", NOW + 180 + 3 * cert_day(), "EE:FF")
            .unwrap();
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "pending");
        t.fetch_add(60, Ordering::SeqCst);
        ev.run_once().await;
        assert_eq!(state_of(&db, "cert"), "firing");
        assert_eq!(stub.calls().len(), 2, "冷却期内不再通知");
    }
}
