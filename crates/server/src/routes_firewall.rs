//! 系统防火墙接口：**只读**。
//!
//! 这里只回答「现在是什么状态」，不提供任何写端点：
//!
//! ```text
//! GET  /api/firewall            → { item: { manager, active, running, rules, nftables, docker_ports, docker_user, ssh_port, zaobot_port } }
//! GET  /api/firewall/ssh-port   → { port }（发现结论）
//! GET  /api/firewall/pending    → { items: [...] }（待回滚记录，只读）
//! POST /api/firewall/recheck    → { item: ... }（强制重新探测，仍然只读）
//! ```
//!
//! 没有 ufw / firewalld 时，`item.nftables` 会附带一次 `nft -j list ruleset` 的
//! 只读结论（计数与 note），让「面板不管理但机器上确实有 nftables 规则」可见。
//! 有管理器时该字段为 `null`，不跑 nft 命令；这里同样没有任何 nft 写能力。
//!
//! 有 Docker 发布端口时，`item.docker_user` 还会探测 `DOCKER-USER` 链是否存在、
//! 有几条规则（先 `iptables -S`，失败再 `nft -j list chain`）。只报告状态，
//! 不往这条链里写任何东西。
//!
//! 正常顺序下 `DOCKER-USER` 应该排在 `DOCKER` / `DOCKER-ISOLATION` 之前；moby
//! #43974 说明 Docker 重启、live-restore 与自定义网络组合后顺序可能反转，此时
//! 链里的规则写了也不生效。因此 iptables 链读取成功时再追加一次只读的
//! `iptables -S FORWARD`，用 `order_ok` / `order_note` / `forward_jumps` 诚实
//! 报告当前顺序（只列跳转目标，不返回完整规则）。
//!
//! 规则增删、启用/停用 **只走内置剧本**（`firewall_allow` / `firewall_deny` /
//! `firewall_delete` / `firewall_enable` / `firewall_disable`），与站点页一致：
//! 写操作必须经过剧本的参数校验、预演、审计与确认门。因此这里不存在
//! `/actions` 转发端点——那等于开一条绕过确认门的路。ADR-037 的确认保留 /
//! 立即回滚同样走通用 `POST /playbooks/{id}/run`，不在这里另开写入口。
//!
//! 探测本身由 `zaobot-playbook` 的 `firewall_status` 动作完成（一个解析器，
//! 剧本与页面共用）；SSH 端口复用 `zaobot-discover` 的 `SshFacts.effective`，
//! 不在这里再读一遍 sshd 配置。

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use zaobot_discover::security::SecurityReport;
use zaobot_playbook::Action;
use zaobot_playbook::firewall_pending;
use zaobot_tools::{CmdSpec, CommandRunner};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 从 `firewall_status` 的字符串字段里取 JSON。字段缺失或损坏时退化为空数组，
/// 不让一次解析问题把整个只读页面打成 500。
fn field_json(fields: &BTreeMap<String, String>, key: &str) -> Value {
    fields
        .get(key)
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!([]))
}

fn field_bool(fields: &BTreeMap<String, String>, key: &str) -> bool {
    fields.get(key).is_some_and(|v| v == "true")
}

/// 发现结论里的 SSH 端口。`SshFacts.effective.ports` 已经展开 Include 并补过
/// OpenSSH 默认值（22），端口是字符串，因为历史上允许多个 `Port` 行。
fn ssh_port_of(report: &SecurityReport) -> u16 {
    report
        .ssh
        .effective
        .ports
        .first()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or(22)
}

/// `nft -j list ruleset` 正常在毫秒级返回；卡住时不能拖垮整个只读页面。
const NFT_TIMEOUT: Duration = Duration::from_secs(5);

/// `DOCKER-USER` 链探测同样是只读小命令，超时与 nft 探针一致。
const DOCKER_USER_TIMEOUT: Duration = Duration::from_secs(5);

/// 页面只展示 FORWARD 的前若干个跳转目标，不返回完整规则；顺序判定仍基于
/// 全量解析结果，截断只发生在输出时。
const MAX_FORWARD_JUMPS: usize = 12;

const ORDER_NOTE_OK: &str = "FORWARD 中 DOCKER-USER 在 Docker 规则之前";
const ORDER_NOTE_AFTER: &str = "FORWARD 中 DOCKER-USER 排在 Docker 规则之后，链内规则可能不生效";
const ORDER_NOTE_MISSING: &str = "FORWARD 中未找到 DOCKER-USER 跳转，链内规则不会生效";
const ORDER_NOTE_UNREADABLE: &str = "无法读取 FORWARD 链，未判定 DOCKER-USER 顺序";
const ORDER_NOTE_NFT: &str = "nftables 后端未判定 FORWARD 顺序";
const ORDER_NOTE_UNAVAILABLE: &str = "无法读取 DOCKER-USER 链，未判定 FORWARD 顺序";

/// `DOCKER-USER` / `FORWARD` 顺序只读诊断结果。
struct ForwardOrder {
    order_ok: Option<bool>,
    order_note: &'static str,
    forward_jumps: Vec<String>,
}

impl ForwardOrder {
    fn undetermined(note: &'static str) -> Self {
        Self {
            order_ok: None,
            order_note: note,
            forward_jumps: Vec::new(),
        }
    }
}

/// 解析 `iptables -S FORWARD`：只取 `-A FORWARD ... -j <target>` 行，
/// 按出现顺序收集 `-j` 目标。`-P FORWARD`、其它链的规则与没有 `-j` 的行忽略。
fn parse_forward_jumps(stdout: &str) -> Vec<String> {
    let mut jumps = Vec::new();
    for line in stdout.lines() {
        let mut tokens = line.split_whitespace();
        if tokens.next() != Some("-A") || tokens.next() != Some("FORWARD") {
            continue;
        }
        let rest: Vec<&str> = tokens.collect();
        let Some(pos) = rest.iter().position(|token| *token == "-j") else {
            continue;
        };
        if let Some(target) = rest.get(pos + 1) {
            jumps.push((*target).to_string());
        }
    }
    jumps
}

/// 判定顺序：首个 `DOCKER-USER` 必须早于首个非 `DOCKER-USER` 的 `DOCKER*`
/// 目标（含 `DOCKER-ISOLATION-STAGE-1`）。缺少 `DOCKER-USER` → false；
/// 没有任何 Docker 跳转 → true；位置比较决定其余情况。
fn judge_forward_order(jumps: &[String]) -> (bool, &'static str) {
    let docker_user = jumps.iter().position(|target| target == "DOCKER-USER");
    let docker = jumps
        .iter()
        .position(|target| target.starts_with("DOCKER") && target != "DOCKER-USER");
    match (docker_user, docker) {
        (None, _) => (false, ORDER_NOTE_MISSING),
        (Some(_), None) => (true, ORDER_NOTE_OK),
        (Some(du), Some(docker)) if du < docker => (true, ORDER_NOTE_OK),
        (Some(_), Some(_)) => (false, ORDER_NOTE_AFTER),
    }
}

/// 只读读取 `iptables -S FORWARD` 并给出顺序结论。命令失败、非 0 或不可用时
/// 返回 `order_ok=null`，把整个只读页面留给「无法判定」而不是 500。
async fn forward_order(runner: &Arc<dyn CommandRunner>) -> ForwardOrder {
    let spec = CmdSpec::new("iptables")
        .args(["-S", "FORWARD"])
        .timeout(DOCKER_USER_TIMEOUT);
    match runner.exec(spec).await {
        Ok(out) if out.success() => {
            let jumps = parse_forward_jumps(&out.stdout);
            let (order_ok, order_note) = judge_forward_order(&jumps);
            ForwardOrder {
                order_ok: Some(order_ok),
                order_note,
                forward_jumps: jumps,
            }
        }
        Ok(_) | Err(_) => ForwardOrder::undetermined(ORDER_NOTE_UNREADABLE),
    }
}

/// 输出时截断最多 `MAX_FORWARD_JUMPS` 个跳转目标。
fn forward_jumps_json(jumps: &[String]) -> Vec<String> {
    jumps.iter().take(MAX_FORWARD_JUMPS).cloned().collect()
}

/// Docker 发布到所有网卡的容器端口。数据来自同一次机器层扫描的
/// `report.docker_ports`，这里只做形状转换，**不再单独跑 docker**——
/// 探测结果由 `scan_cached` 的 60 秒缓存提供。
fn docker_ports_json(report: &SecurityReport) -> Value {
    let items: Vec<Value> = report
        .docker_ports
        .iter()
        .map(|(container, ports)| json!({ "container": container, "ports": ports }))
        .collect();
    json!({ "count": items.len(), "items": items })
}

/// 没有 ufw / firewalld 时的 nftables 只读探测。
///
/// 面板不接管 nftables，写操作仍只支持 ufw / firewalld；这里只数
/// `nftables` 数组里带 `table` / `chain` / `rule` 键的对象，其它条目
/// （metainfo / set / map）忽略。命令失败、非 0 或输出不是可用的 JSON 时
/// 一律降级为 `available=false` + `note`，不把只读接口打成 500。
async fn nftables_probe(runner: &Arc<dyn CommandRunner>) -> Value {
    let spec = CmdSpec::new("nft")
        .args(["-j", "list", "ruleset"])
        .timeout(NFT_TIMEOUT);
    match runner.exec(spec).await {
        Ok(out) if out.success() => {
            let Ok(doc) = serde_json::from_str::<Value>(&out.stdout) else {
                return nft_unavailable(nft_note(&out.stderr));
            };
            match nft_counts(&doc) {
                Some((tables, chains, rules)) => json!({
                    "available": true,
                    "tables": tables,
                    "chains": chains,
                    "rules": rules,
                    "note": Value::Null,
                }),
                None => nft_unavailable(nft_note(&out.stderr)),
            }
        }
        Ok(out) => nft_unavailable(nft_note(&out.stderr)),
        Err(_) => nft_unavailable("nft 不可用".to_string()),
    }
}

/// 数 `nftables` 数组里的表 / 链 / 规则对象。根不是对象、`nftables` 缺失或
/// 不是数组时返回 `None`（视作不可用的输出，而不是空规则集）。
fn nft_counts(doc: &Value) -> Option<(u64, u64, u64)> {
    let entries = doc.get("nftables")?.as_array()?;
    let (mut tables, mut chains, mut rules) = (0u64, 0u64, 0u64);
    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.contains_key("table") {
            tables += 1;
        }
        if obj.contains_key("chain") {
            chains += 1;
        }
        if obj.contains_key("rule") {
            rules += 1;
        }
    }
    Some((tables, chains, rules))
}

/// note 取 stderr 首个非空行，最多 200 字符；没有可用错误文本时返回 `None`。
fn stderr_first_line(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
}

/// note 取 stderr 首个非空行，最多 200 字符；没有可用错误文本时给固定说明。
fn nft_note(stderr: &str) -> String {
    stderr_first_line(stderr).unwrap_or_else(|| "nft 不可用".to_string())
}

fn nft_unavailable(note: String) -> Value {
    json!({
        "available": false,
        "tables": 0,
        "chains": 0,
        "rules": 0,
        "note": note,
    })
}

/// `DOCKER-USER` 链的只读状态。**仅当有 Docker 发布端口时**探测：没有暴露
/// 端口时这条链对页面的含义有限，也不该在每次刷新时多跑两条命令。
///
/// Docker 的转发规则先于 `DOCKER-USER` 求值（moby #43974），因此在该链里加
/// 规则是否落地，取决于链当前是否存在、后端是哪个。先试 `iptables -S`
/// （Docker 的 legacy / nft 后端都提供 iptables 接口），失败再试原生
/// `nft -j list chain`；两者都不可用时降级为 `available=false`，不 500。
async fn docker_user_json(report: &SecurityReport, runner: &Arc<dyn CommandRunner>) -> Value {
    if report.docker_ports.is_empty() {
        return Value::Null;
    }

    let iptables = CmdSpec::new("iptables")
        .args(["-S", "DOCKER-USER"])
        .timeout(DOCKER_USER_TIMEOUT);
    let first_note = match runner.exec(iptables).await {
        Ok(out) if out.success() => {
            let rules = out
                .stdout
                .lines()
                .filter(|line| line.starts_with("-A DOCKER-USER"))
                .count() as u64;
            // 链读取成功后才知道后端确实是 iptables；只有此时才有意义去解析
            // FORWARD 顺序。nft 回退分支不跑这条命令。
            let forward = forward_order(runner).await;
            return json!({
                "available": true,
                "backend": "iptables",
                "chain_exists": true,
                "rules": rules,
                "note": Value::Null,
                "order_ok": forward.order_ok,
                "order_note": forward.order_note,
                "forward_jumps": forward_jumps_json(&forward.forward_jumps),
            });
        }
        // 第一次的 stderr 留给「nft 也失败」时做 note。
        Ok(out) => stderr_first_line(&out.stderr),
        Err(_) => None,
    };

    let nft = CmdSpec::new("nft")
        .args(["-j", "list", "chain", "inet", "filter", "DOCKER-USER"])
        .timeout(DOCKER_USER_TIMEOUT);
    match runner.exec(nft).await {
        Ok(out) if out.success() => match docker_user_nft_rules(&out.stdout) {
            Some(rules) => json!({
                "available": true,
                "backend": "nftables",
                "chain_exists": true,
                "rules": rules,
                "note": Value::Null,
                "order_ok": Value::Null,
                "order_note": ORDER_NOTE_NFT,
                "forward_jumps": [],
            }),
            None => docker_user_unavailable(first_note),
        },
        Ok(_) | Err(_) => docker_user_unavailable(first_note),
    }
}

/// 数 `nft -j list chain` 输出里 `nftables` 数组的 rule 对象。根不是对象、
/// `nftables` 缺失或不是数组时返回 `None`（输出不可用，而不是空链）。
fn docker_user_nft_rules(stdout: &str) -> Option<u64> {
    let doc: Value = serde_json::from_str(stdout).ok()?;
    let entries = doc.get("nftables")?.as_array()?;
    Some(entries.iter().filter(|e| e.get("rule").is_some()).count() as u64)
}

/// 两次探测都失败：`note` 优先 iptables 的 stderr 首行，否则通用文案。
fn docker_user_unavailable(first_note: Option<String>) -> Value {
    json!({
        "available": false,
        "backend": Value::Null,
        "chain_exists": false,
        "rules": 0,
        "note": first_note.unwrap_or_else(|| "无法读取 DOCKER-USER 链".to_string()),
        "order_ok": Value::Null,
        "order_note": ORDER_NOTE_UNAVAILABLE,
        "forward_jumps": [],
    })
}

async fn item(state: &AppState, report: &SecurityReport) -> ApiResult<Value> {
    let out = Action::FirewallStatus
        .execute(&BTreeMap::new(), &state.runner, false)
        .await
        .map_err(ApiError::internal)?;

    let manager = out
        .fields
        .get("manager")
        .filter(|m| !m.is_empty())
        .map_or(Value::Null, |m| json!(m));

    // 只在没有 ufw / firewalld 时探测 nftables：有管理器时 nft 结论对页面
    // 没有意义，且不该在每次刷新时多跑一条命令。
    let nftables = if manager.is_null() {
        nftables_probe(&state.runner).await
    } else {
        Value::Null
    };

    // 只在有 Docker 发布端口时探测 DOCKER-USER；没有端口时字段为 null。
    let docker_user = docker_user_json(report, &state.runner).await;

    Ok(json!({
        "manager": manager,
        "active": field_bool(&out.fields, "active"),
        "running": field_bool(&out.fields, "running"),
        "rules": field_json(&out.fields, "rules"),
        // firewalld 的永久配置与运行态可能不一致；两项都给出来，页面才能
        // 提示「加了规则但没 reload」。ufw 两者相同。
        "permanent_rules": field_json(&out.fields, "permanent_rules"),
        "diff": field_json(&out.fields, "diff"),
        "message": out.fields.get("message").cloned().unwrap_or_default(),
        "nftables": nftables,
        "docker_ports": docker_ports_json(report),
        "docker_user": docker_user,
        "ssh_port": ssh_port_of(report),
        "zaobot_port": state.cfg.port,
    }))
}

pub async fn show(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let report = crate::routes_security::scan_cached(&state).await;
    Ok(Json(json!({ "item": item(&state, &report).await? })))
}

/// 强制重新探测。机器层扫描绕过 60 秒缓存；防火墙动作本身每次都现跑命令，
/// 所以两边返回的是同一时刻的真实状态。仍然只有读命令。
pub async fn recheck(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let report =
        crate::routes_security::scan_cached_with(state.runner.clone(), &state.cfg.data_dir, true)
            .await;
    Ok(Json(json!({ "item": item(&state, &report).await? })))
}

pub async fn ssh_port(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let report = crate::routes_security::scan_cached(&state).await;
    Ok(Json(json!({ "port": ssh_port_of(&report) })))
}

// ---------------- 待回滚记录（ADR-037） ----------------
//
// 只有一条只读列表。确认保留 / 立即回滚都走通用入口
// `POST /playbooks/firewall_revert_confirm|firewall_revert_now/run`：
// 那个入口已经做 `require_reauth`、run 记录、审计与预演，这里不再开第二条
// 写路径（与模块文档「不在这里开转发端点」一致）。

/// 只读列出待回滚记录。记录直接读 `<data_dir>/firewall-pending`，不经过
/// 引擎、不产生执行记录；`timer_active` 只跑 `systemctl is-active`，同样只读。
pub async fn pending(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let now = zaobot_playbook::time::now_secs();
    let mut items = Vec::new();
    for rec in firewall_pending::list_records(&state.cfg.data_dir) {
        let remaining_secs = firewall_pending::remaining_secs(&rec, now);
        let timer_active = firewall_pending::timer_active(&state.runner, &rec.unit).await;
        items.push(json!({
            "id": rec.id,
            "unit": rec.unit,
            "manager": rec.manager,
            "trigger": rec.trigger,
            "forward": rec.forward,
            "inverse": rec.inverse,
            "created_at": rec.created_at,
            "deadline_at": rec.deadline_at,
            "attempts": rec.attempts,
            "remaining_secs": remaining_secs,
            "timer_active": timer_active,
        }));
    }
    Ok(Json(json!({ "items": items })))
}

// ---------------- SSH 访问待回滚记录（ADR-057） ----------------
//
// 只有一条只读列表。确认保留 / 立即回滚都由 systemd 定时器触发 CLI
// `zaobot access-revert <id>`，或由维护/启动对账完成；这里不新开写端点。
// 记录直接读 `<data_dir>/access-pending`，坏记录由 `list_records` 跳过。

/// 只读列出 SSH 访问变更的待回滚记录。
///
/// 仅浏览器会话可用：API Key 的身份是 `api:<name>`，一律拒绝（该路径也不在
/// API Key 的 scope 白名单里，这里是纵深防御）。不返回口令、快照内容或任何
/// 密钥材料，只给路径与存在性。
pub async fn access_pending(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
) -> ApiResult<Json<Value>> {
    if who.username.starts_with("api:") {
        return Err(ApiError::Forbidden(
            "该接口只对面板登录会话开放，不接受 API Key".into(),
        ));
    }
    let now = zaobot_playbook::time::now_secs();
    let mut items = Vec::new();
    for rec in zaobot_playbook::access_pending::list_records(&state.cfg.data_dir) {
        let files: Vec<Value> = rec
            .files
            .iter()
            .map(|f| json!({ "path": f.path, "existed": f.existed }))
            .collect();
        items.push(json!({
            "id": rec.id,
            "trigger": rec.trigger,
            "created_at": rec.created_at,
            "deadline_at": rec.deadline_at,
            "remaining_secs": zaobot_playbook::access_pending::remaining_secs(&rec, now),
            "attempts": rec.attempts,
            "service": rec.service,
            "unit": rec.unit,
            "files": files,
        }));
    }
    Ok(Json(json!({ "items": items })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, MockRunner};

    const UFW_ACTIVE: &str = "Status: active\n\
        22/tcp                     ALLOW       Anywhere\n\
        80/tcp                     ALLOW       Anywhere\n";

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    /// 一条可回滚的 deny 记录；`inverse` 用 crate 自己的 `inverse_of` 算，
    /// 不在这里硬编码逆向动作名（ADR-037 的逆向语义由 playbook crate 定）。
    fn pending_record(id: &str) -> zaobot_playbook::firewall_pending::PendingRevert {
        use zaobot_playbook::firewall_pending::{self, PendingRevert, RECORD_VERSION, RevertOp};
        let forward = RevertOp::FirewallRule {
            operation: "deny".into(),
            port: 22,
            protocol: "tcp".into(),
            from: None,
        };
        PendingRevert {
            version: RECORD_VERSION,
            id: id.into(),
            unit: firewall_pending::unit_name(id).unwrap(),
            manager: "ufw".into(),
            trigger: "firewall_deny".into(),
            inverse: firewall_pending::inverse_of(&forward).expect("deny 必须有逆向操作"),
            forward,
            created_at: 1_733_340_000,
            deadline_at: 1_733_340_300,
            attempts: 0,
            username: "admin".into(),
        }
    }

    /// 把状态接口用的执行器换成桩。status 动作按程序名取 `ufw`；
    /// 其余探测（ss / docker / firewall-cmd）没有桩 → 视为不可用，不 panic。
    fn with_ufw(name: &str) -> (AppState, Arc<MockRunner>) {
        let mut st = state(name);
        let runner = Arc::new(MockRunner::new().stub_ok("ufw", UFW_ACTIVE));
        st.runner = runner.clone();
        (st, runner)
    }

    /// ufw + docker。`docker ps` 的桩按参数前缀（`ps --format`）匹配，
    /// 与 `docker_exposed_ports` 实际发出的 argv 一致。
    fn with_ufw_and_docker(name: &str, ps_stdout: &str) -> (AppState, Arc<MockRunner>) {
        let mut st = state(name);
        let runner = Arc::new(MockRunner::new().stub_ok("ufw", UFW_ACTIVE).stub_args(
            "docker",
            &["ps", "--format"],
            CmdOutput::ok(ps_stdout),
        ));
        st.runner = runner.clone();
        (st, runner)
    }

    /// `nft -j list ruleset` 夹具：2 张表 / 3 条链 / 5 条规则，外加一条
    /// 应被忽略的 metainfo。
    const NFT_RULESET: &str = r#"{"nftables":[
        {"metainfo":{"version":"1.0.9"}},
        {"table":{"family":"inet","name":"filter"}},
        {"table":{"family":"ip","name":"nat"}},
        {"chain":{"family":"inet","table":"filter","name":"input"}},
        {"chain":{"family":"inet","table":"filter","name":"forward"}},
        {"chain":{"family":"inet","table":"filter","name":"output"}},
        {"rule":{"family":"inet","table":"filter","chain":"input","expr":[]}},
        {"rule":{"family":"inet","table":"filter","chain":"input","expr":[]}},
        {"rule":{"family":"inet","table":"filter","chain":"input","expr":[]}},
        {"rule":{"family":"inet","table":"filter","chain":"input","expr":[]}},
        {"rule":{"family":"inet","table":"filter","chain":"input","expr":[]}}
    ]}"#;

    /// 无管理器夹具：不给 ufw / firewall-cmd 打桩，`FirewallStatus` 得到空
    /// manager（不是 Err）；nft 由调用方自行打桩。
    fn without_manager(name: &str, runner: Arc<MockRunner>) -> (AppState, Arc<MockRunner>) {
        let mut st = state(name);
        st.runner = runner.clone();
        (st, runner)
    }

    #[tokio::test]
    async fn show_returns_the_interface_shape() {
        let (st, _) = with_ufw("fw-show");
        let Json(v) = show(State(st.clone()), auth()).await.unwrap();

        let item = &v["item"];
        assert_eq!(item["manager"], "ufw");
        assert_eq!(item["active"], true);
        assert_eq!(item["running"], true);
        assert_eq!(item["rules"].as_array().unwrap().len(), 2);
        assert_eq!(item["rules"][0]["to"], "22/tcp");
        assert_eq!(item["rules"][0]["action"], "allow");
        assert_eq!(item["rules"][0]["from"], "Anywhere");
        assert_eq!(item["zaobot_port"], st.cfg.port);
        let ssh = item["ssh_port"].as_u64().unwrap();
        assert!((1..=65535).contains(&ssh), "ssh_port 必须是端口：{ssh}");
        // 永久配置字段与差异字段存在（ufw 两者相同，差异为空）
        assert!(item["permanent_rules"].is_array());
        assert_eq!(item["diff"].as_array().unwrap().len(), 0);
    }

    /// `item.docker_ports` 直接把机器层扫描里「发布到所有网卡」的容器端口
    /// 带出来，顺序与 `report.docker_ports` 一致，ports 保留 docker ps 原串。
    #[tokio::test]
    async fn show_exposes_docker_published_ports() {
        let (st, _) = with_ufw_and_docker(
            "fw-docker-ports",
            "redis|0.0.0.0:6379->6379/tcp\nweb|0.0.0.0:80->80/tcp, [::]:80->80/tcp\n",
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let dp = &v["item"]["docker_ports"];
        assert_eq!(dp["count"], 2, "{v}");
        let items = dp["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["container"], "redis");
        assert_eq!(items[0]["ports"], "0.0.0.0:6379->6379/tcp");
        assert_eq!(items[1]["container"], "web");
        assert_eq!(items[1]["ports"], "0.0.0.0:80->80/tcp, [::]:80->80/tcp");
    }

    /// 没有 docker 桩（未安装 / 无权限 / daemon 没起来）：接口仍正常返回，
    /// 字段退化为空，不把只读页面打成 500。
    #[tokio::test]
    async fn show_without_docker_reports_empty_ports() {
        let (st, runner) = with_ufw("fw-docker-none");
        let Json(v) = show(State(st), auth()).await.unwrap();
        let dp = &v["item"]["docker_ports"];
        assert_eq!(dp["count"], 0);
        assert_eq!(dp["items"], json!([]));
        // 扫描确实尝试过 docker ps，失败被当作「没拿到」而不是错误。
        assert!(
            runner.calls().iter().any(|c| c.starts_with("docker ps ")),
            "{:?}",
            runner.calls()
        );
    }

    /// 只绑回环、或只 EXPOSE 未发布端口的容器不算绕过防火墙。
    #[tokio::test]
    async fn docker_loopback_or_unpublished_ports_are_not_counted() {
        let (st, _) = with_ufw_and_docker(
            "fw-docker-loopback",
            "redis|127.0.0.1:6379->6379/tcp\ninternal|6379/tcp\n",
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        assert_eq!(v["item"]["manager"], "ufw");
        let dp = &v["item"]["docker_ports"];
        assert_eq!(dp["count"], 0, "{v}");
        assert_eq!(dp["items"], json!([]));
    }

    /// 字段来自同一次机器层扫描的 60 秒缓存：第二次 show 不再跑 docker。
    #[tokio::test]
    async fn docker_ports_come_from_the_scan_cache() {
        let (st, runner) = with_ufw_and_docker("fw-docker-cache", "redis|0.0.0.0:6379->6379/tcp\n");
        let _ = show(State(st.clone()), auth()).await.unwrap();
        let Json(v) = show(State(st), auth()).await.unwrap();
        assert_eq!(v["item"]["docker_ports"]["count"], 1);
        let docker_calls = runner
            .calls()
            .iter()
            .filter(|c| c.starts_with("docker ps "))
            .count();
        assert_eq!(
            docker_calls,
            1,
            "缓存有效期内不应重复跑 docker：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn ssh_port_endpoint_returns_a_port() {
        let (st, _) = with_ufw("fw-ssh-port");
        let Json(v) = ssh_port(State(st), auth()).await.unwrap();
        let p = v["port"].as_u64().expect("port 必须是数字");
        assert!((1..=65535).contains(&p), "{p}");
    }

    /// recheck 只读：允许探测（ufw status / firewall-cmd --state / ss / docker），
    /// 不允许任何写命令。这条钉住「页面上的重新检测不会改机器」。
    #[tokio::test]
    async fn recheck_has_no_side_effects() {
        let (st, runner) = with_ufw("fw-recheck");
        let Json(v) = recheck(State(st), auth()).await.unwrap();
        assert_eq!(v["item"]["manager"], "ufw");

        for call in runner.calls() {
            for forbidden in [
                "ufw allow",
                "ufw deny",
                "ufw delete",
                "ufw enable",
                "ufw disable",
                "firewall-cmd --permanent",
                "firewall-cmd --reload",
                "systemctl enable",
                "systemctl disable",
            ] {
                assert!(
                    !call.starts_with(forbidden),
                    "recheck 执行了写命令：{call}（全部调用：{:?}）",
                    runner.calls()
                );
            }
        }
    }

    /// 三条路由都必须先过鉴权。POST recheck 也是只读，但不能成为匿名探测入口。
    #[tokio::test]
    async fn firewall_routes_require_login() {
        let app = crate::build_router(state("fw-auth"));
        for (method, uri) in [
            ("GET", "/api/firewall"),
            ("GET", "/api/firewall/ssh-port"),
            ("POST", "/api/firewall/recheck"),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{method} {uri}");
        }
    }

    /// 没有写端点：POST /api/firewall 必须是 405，而不是某个隐藏的写接口。
    #[tokio::test]
    async fn post_firewall_is_method_not_allowed() {
        let app = crate::build_router(state("fw-405"));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/firewall")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    // ---------------- ADR-037：待回滚记录 ----------------
    //
    // 确认保留 / 立即回滚没有专用端点：它们走通用 `POST /playbooks/{id}/run`，
    // 那个入口自己做 `require_reauth`、run 记录与审计。这里只钉两件事：
    // 列表路由要登录、两个内置剧本可发现且要求再认证。

    #[tokio::test]
    async fn pending_route_requires_login() {
        let app = crate::build_router(state("fw-pending-auth"));
        let req = Request::builder()
            .method("GET")
            .uri("/api/firewall/pending")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // ---------------- ADR-057：SSH 访问待回滚记录 ----------------

    fn access_record(id: &str) -> zaobot_playbook::access_pending::AccessRevertRecord {
        use zaobot_playbook::access_pending as ap;
        ap::AccessRevertRecord {
            version: ap::RECORD_VERSION,
            id: id.into(),
            unit: ap::unit_name(id).unwrap(),
            trigger: ap::TRIGGER_SSH_PORT_SET.into(),
            created_at: 1_733_340_000,
            deadline_at: 1_733_340_600,
            attempts: 1,
            service: "ssh".into(),
            files: vec![ap::SnapshotFile {
                path: "/etc/ssh/sshd_config".into(),
                existed: true,
                snapshot_name: "sshd_config".into(),
            }],
        }
    }

    const ACCESS_TOKEN: &str = "adr057-access-pending-token";

    fn authed_access_state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let uid = db.create_user("admin", "not-a-real-hash", false).unwrap();
        db.create_session(
            uid,
            &zaobot_core::auth::hash_token(ACCESS_TOKEN),
            3600,
            None,
            None,
        )
        .unwrap();
        AppState::for_test(cfg, db)
    }

    #[tokio::test]
    async fn access_pending_route_requires_login() {
        let app = crate::build_router(authed_access_state("access-pending-auth"));
        let req = Request::builder()
            .method("GET")
            .uri("/api/access-pending")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn access_pending_lists_records_without_secret_fields() {
        let st = authed_access_state("access-pending-list");
        let id = "0123456789abcdef";
        zaobot_playbook::access_pending::write_record(&st.cfg.data_dir, &access_record(id))
            .unwrap();
        // 坏记录跳过：写一个 JSON 坏文件。
        std::fs::create_dir_all(zaobot_playbook::access_pending::pending_dir(
            &st.cfg.data_dir,
        ))
        .unwrap();
        std::fs::write(
            zaobot_playbook::access_pending::pending_dir(&st.cfg.data_dir).join("bad.json"),
            b"{not json",
        )
        .unwrap();

        let app = crate::build_router(st);
        let req = Request::builder()
            .method("GET")
            .uri("/api/access-pending")
            .header(
                axum::http::header::COOKIE,
                format!("zaobot_sid={ACCESS_TOKEN}"),
            )
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let v: Value = serde_json::from_str(&text).unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "坏记录必须跳过：{v}");
        let item = &items[0];
        assert_eq!(item["id"], id);
        assert_eq!(item["trigger"], "ssh_port_set");
        assert_eq!(item["service"], "ssh");
        assert_eq!(item["unit"], format!("zaobot-access-revert-{id}"));
        assert_eq!(item["attempts"], 1);
        assert!(item["remaining_secs"].as_i64().unwrap() >= 0);
        assert_eq!(item["files"][0]["path"], "/etc/ssh/sshd_config");
        assert_eq!(item["files"][0]["existed"], true);
        // 不返回口令、快照内容或密钥类字段。
        for key in [
            "password",
            "password_hash",
            "snapshot",
            "token",
            "secret",
            "key",
        ] {
            assert!(item.get(key).is_none(), "响应不能包含 `{key}`：{item}");
        }
    }

    #[tokio::test]
    async fn revert_playbooks_are_discoverable_and_require_reauth() {
        let st = state("fw-revert-playbooks");
        for id in ["firewall_revert_confirm", "firewall_revert_now"] {
            let pb = crate::routes_playbook::find_playbook(&st, id)
                .unwrap_or_else(|e| panic!("{id} 必须能发现：{e:?}"));
            assert!(pb.danger, "{id} 必须标记 danger");
            assert!(pb.requires_reauth(), "{id} 必须要求再认证");
            assert_eq!(pb.steps.len(), 1, "{id}");
            assert_eq!(pb.steps[0].action, id);
        }
    }

    #[tokio::test]
    async fn pending_lists_records_and_is_read_only() {
        let mut st = state("fw-pending-list");
        let runner = Arc::new(MockRunner::new());
        st.runner = runner.clone();
        let deny_id = "0123456789abcdef";
        let enable_id = "abcdef0123456789";
        zaobot_playbook::firewall_pending::write_record(&st.cfg.data_dir, &pending_record(deny_id))
            .unwrap();
        let mut enable = pending_record(enable_id);
        enable.trigger = "firewall_enable".into();
        enable.forward =
            zaobot_playbook::firewall_pending::RevertOp::FirewallToggle { enable: true };
        enable.inverse =
            zaobot_playbook::firewall_pending::RevertOp::FirewallToggle { enable: false };
        zaobot_playbook::firewall_pending::write_record(&st.cfg.data_dir, &enable).unwrap();

        let Json(v) = pending(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "{v}");
        let deny = items.iter().find(|i| i["id"] == deny_id).unwrap();
        assert_eq!(deny["trigger"], "firewall_deny");
        assert_eq!(deny["forward"]["port"], 22);
        assert_eq!(deny["unit"], format!("zaobot-fw-revert-{deny_id}"));
        assert!(deny["remaining_secs"].as_i64().unwrap() >= 0);
        // 桩执行器没有给 systemctl 打桩 → is-active 失败 → 视为「不在」。
        assert!(!deny["timer_active"].as_bool().unwrap());
        assert!(items.iter().any(|i| i["trigger"] == "firewall_enable"));

        // 每个记录只查一次 `systemctl is-active`（只读），不能有任何写命令。
        assert!(
            runner
                .calls()
                .iter()
                .all(|c| c.starts_with("systemctl is-active ")),
            "只读列表只能查询定时器状态：{:?}",
            runner.calls()
        );
        assert!(
            runner.calls().contains(&format!(
                "systemctl is-active zaobot-fw-revert-{deny_id}.timer"
            )),
            "{:?}",
            runner.calls()
        );
    }

    // ---------------- nftables 只读识别（C6-01） ----------------
    //
    // 没有 ufw / firewalld 时额外探测 `nft -j list ruleset`，只报数不接管；
    // 有管理器时字段为 null，不跑探针命令。

    /// 有 ufw 时不探测 nftables：字段为 null，且探针没有发出任何 nft exec。
    #[tokio::test]
    async fn show_with_ufw_skips_nftables_probe() {
        let (st, runner) = with_ufw("fw-nft-skip");
        let Json(v) = show(State(st), auth()).await.unwrap();
        assert_eq!(v["item"]["manager"], "ufw");
        assert!(v["item"]["nftables"].is_null(), "{}", v["item"]);
        assert!(
            runner.specs().iter().all(|s| s.program != "nft"),
            "有管理器时不应 exec nft：{:?}",
            runner
                .specs()
                .iter()
                .map(|s| s.display())
                .collect::<Vec<_>>()
        );
        assert!(
            !runner.calls().iter().any(|c| c.contains("-j list ruleset")),
            "有管理器时不应跑 nft 探针：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn show_without_manager_probes_nftables() {
        let runner = Arc::new(MockRunner::new().stub_ok("nft", NFT_RULESET));
        let (st, _) = without_manager("fw-nft-show", runner);
        let Json(v) = show(State(st), auth()).await.unwrap();
        let item = &v["item"];
        // 空 runner 上 FirewallStatus 给出空 manager 而不是 Err。
        assert_eq!(item["manager"], Value::Null);
        let nft = &item["nftables"];
        assert_eq!(nft["available"], true);
        assert_eq!(nft["tables"], 2);
        assert_eq!(nft["chains"], 3);
        assert_eq!(nft["rules"], 5);
        assert!(nft["note"].is_null());
    }

    /// nft 非 0 退出：降级为 available=false + stderr 首行，而不是 500。
    #[tokio::test]
    async fn nft_failure_degrades_without_500() {
        let runner = Arc::new(MockRunner::new().stub(
            "nft",
            CmdOutput::fail(1, "Error: Operation not permitted\nnft: more detail"),
        ));
        let (st, _) = without_manager("fw-nft-fail", runner);
        let Json(v) = show(State(st), auth()).await.unwrap();
        let nft = &v["item"]["nftables"];
        assert_eq!(nft["available"], false);
        assert_eq!(nft["tables"], 0);
        assert_eq!(nft["chains"], 0);
        assert_eq!(nft["rules"], 0);
        assert_eq!(nft["note"], "Error: Operation not permitted");
    }

    /// nft 不存在（runner Err）：同样降级，note 给固定说明。
    #[tokio::test]
    async fn nft_missing_binary_degrades() {
        let (st, _) = without_manager("fw-nft-missing", Arc::new(MockRunner::new()));
        let Json(v) = show(State(st), auth()).await.unwrap();
        let nft = &v["item"]["nftables"];
        assert_eq!(nft["available"], false);
        assert_eq!(nft["tables"], 0);
        assert_eq!(nft["chains"], 0);
        assert_eq!(nft["rules"], 0);
        assert_eq!(nft["note"], "nft 不可用");
    }

    #[tokio::test]
    async fn nft_invalid_json_degrades() {
        let runner = Arc::new(MockRunner::new().stub_ok("nft", "this is not json"));
        let (st, _) = without_manager("fw-nft-bad-json", runner);
        let Json(v) = show(State(st), auth()).await.unwrap();
        let nft = &v["item"]["nftables"];
        assert_eq!(nft["available"], false);
        assert_eq!(nft["tables"], 0);
        assert_eq!(nft["chains"], 0);
        assert_eq!(nft["rules"], 0);
        assert!(!nft["note"].as_str().unwrap().is_empty());
    }

    /// 合法但空规则集：nft 可用但没有规则，不是「不可用」。
    #[tokio::test]
    async fn nft_empty_ruleset_is_available() {
        let runner = Arc::new(MockRunner::new().stub_ok("nft", r#"{"nftables":[]}"#));
        let (st, _) = without_manager("fw-nft-empty", runner);
        let Json(v) = show(State(st), auth()).await.unwrap();
        let nft = &v["item"]["nftables"];
        assert_eq!(nft["available"], true);
        assert_eq!(nft["tables"], 0);
        assert_eq!(nft["chains"], 0);
        assert_eq!(nft["rules"], 0);
        assert!(nft["note"].is_null());
    }

    /// 参数固定为 argv，绝不经过 shell；超时 5 秒。
    #[tokio::test]
    async fn nft_probe_uses_fixed_argv_and_timeout() {
        let runner = Arc::new(MockRunner::new().stub_ok("nft", NFT_RULESET));
        let (st, runner) = without_manager("fw-nft-argv", runner);
        let _ = show(State(st), auth()).await.unwrap();

        let specs = runner.specs();
        let nft: Vec<_> = specs.iter().filter(|s| s.program == "nft").collect();
        assert_eq!(
            nft.len(),
            1,
            "{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
        assert_eq!(
            nft[0].args,
            vec!["-j".to_string(), "list".to_string(), "ruleset".to_string()]
        );
        assert_eq!(nft[0].timeout, std::time::Duration::from_secs(5));
        assert!(
            specs.iter().all(|s| s.program != "sh"),
            "nft 不允许经过 shell：{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
    }

    /// recheck 与 show 走同一个 `item()`，形状一致。
    #[tokio::test]
    async fn recheck_without_manager_includes_nftables() {
        let runner = Arc::new(MockRunner::new().stub_ok("nft", NFT_RULESET));
        let (st, _) = without_manager("fw-nft-recheck", runner);
        let Json(v) = recheck(State(st), auth()).await.unwrap();
        assert_eq!(v["item"]["manager"], Value::Null);
        let nft = &v["item"]["nftables"];
        assert_eq!(nft["available"], true);
        assert_eq!(nft["tables"], 2);
        assert_eq!(nft["chains"], 3);
        assert_eq!(nft["rules"], 5);
    }

    #[test]
    fn nft_note_truncates_stderr_to_200_chars() {
        let stderr = format!("{}\nsecond line", "错".repeat(300));
        let note = nft_note(&stderr);
        assert_eq!(note.chars().count(), 200);
        assert!(!note.contains("second"));
    }

    // ---------------- DOCKER-USER 链只读探测（C19-01） ----------------
    //
    // 只在有 Docker 发布端口时探测；iptables 优先，失败再 nft。
    // 机器层扫描自己会跑 `iptables -S` / `nft list ruleset`（经
    // `CommandRunner::run`），所以「没有探测」要看 `specs()`（只有 exec 记录）
    // 与带 DOCKER-USER 参数的调用，而不是「完全没有 iptables/nft」。

    /// ufw 在线，另有一个发布到所有网卡的容器端口；iptables / nft 由调用方打桩。
    fn with_ufw_docker(name: &str, runner: MockRunner) -> (AppState, Arc<MockRunner>) {
        let runner = runner.stub_ok("ufw", UFW_ACTIVE).stub_args(
            "docker",
            &["ps", "--format"],
            CmdOutput::ok("redis|0.0.0.0:6379->6379/tcp\n"),
        );
        let mut st = state(name);
        let runner = Arc::new(runner);
        st.runner = runner.clone();
        (st, runner)
    }

    /// `iptables -S DOCKER-USER` 的典型输出：链声明 + 两条追加规则。
    const IPTABLES_DOCKER_USER: &str = "-N DOCKER-USER\n\
        -A DOCKER-USER -i eth0 -j RETURN\n\
        -A DOCKER-USER -i eth1 -j DROP\n";

    /// `nft -j list chain inet filter DOCKER-USER` 夹具：链 + 3 条规则，
    /// 外加一条应被忽略的 metainfo。
    const NFT_DOCKER_USER: &str = r#"{"nftables":[
        {"metainfo":{"version":"1.0.9"}},
        {"chain":{"family":"inet","table":"filter","name":"DOCKER-USER"}},
        {"rule":{"family":"inet","table":"filter","chain":"DOCKER-USER","expr":[]}},
        {"rule":{"family":"inet","table":"filter","chain":"DOCKER-USER","expr":[]}},
        {"rule":{"family":"inet","table":"filter","chain":"DOCKER-USER","expr":[]}}
    ]}"#;

    /// 正常顺序：#43974 之前，`DOCKER-USER` 跳转排在 Docker 隔离/转发链之前。
    /// 末行的 `-A DOCKER-USER` 是干扰项，解析器只认 `-A FORWARD`。
    const FORWARD_ORDER_OK: &str = "-P FORWARD DROP\n\
        -A FORWARD -j DOCKER-USER\n\
        -A FORWARD -j DOCKER-ISOLATION-STAGE-1\n\
        -A FORWARD -o docker0 -j DOCKER\n\
        -A FORWARD -o docker0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT\n\
        -A DOCKER-USER -j RETURN\n";

    /// #43974：`DOCKER-USER` 被排到 `DOCKER-ISOLATION-STAGE-1` / `DOCKER` 之后。
    const FORWARD_ORDER_AFTER: &str = "-P FORWARD DROP\n\
        -A FORWARD -j DOCKER-ISOLATION-STAGE-1\n\
        -A FORWARD -o docker0 -j DOCKER\n\
        -A FORWARD -j DOCKER-USER\n";

    /// FORWARD 中完全没有 `DOCKER-USER` 跳转。
    const FORWARD_WITHOUT_DOCKER_USER: &str = "-P FORWARD DROP\n\
        -A FORWARD -j DOCKER-ISOLATION-STAGE-1\n\
        -A FORWARD -o docker0 -j DOCKER\n";

    /// 只有 `DOCKER-USER` 一个跳转：没有 Docker 规则需要让路，视为正常。
    const FORWARD_ONLY_DOCKER_USER: &str = "-P FORWARD ACCEPT\n\
        -A FORWARD -j DOCKER-USER\n";

    /// iptables 成功：只数 `-A DOCKER-USER` 行，`-N` 不算规则。
    #[tokio::test]
    async fn docker_user_probe_counts_iptables_rules() {
        let (st, _) = with_ufw_docker(
            "fw-du-iptables",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok(IPTABLES_DOCKER_USER),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::ok(FORWARD_ORDER_OK),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["available"], true, "{v}");
        assert_eq!(du["backend"], "iptables");
        assert_eq!(du["chain_exists"], true);
        assert_eq!(du["rules"], 2);
        assert!(du["note"].is_null());
        assert_eq!(du["order_ok"], true);
        assert_eq!(du["order_note"], ORDER_NOTE_OK);
        assert_eq!(
            du["forward_jumps"],
            json!([
                "DOCKER-USER",
                "DOCKER-ISOLATION-STAGE-1",
                "DOCKER",
                "ACCEPT"
            ])
        );
    }

    /// 链存在但没有追加规则：`chain_exists=true`、`rules=0` 是合法结论。
    #[tokio::test]
    async fn docker_user_probe_allows_empty_iptables_chain() {
        let (st, _) = with_ufw_docker(
            "fw-du-iptables-empty",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok("-N DOCKER-USER\n-P DOCKER-USER ACCEPT\n"),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::ok(FORWARD_ONLY_DOCKER_USER),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["available"], true, "{v}");
        assert_eq!(du["backend"], "iptables");
        assert_eq!(du["chain_exists"], true);
        assert_eq!(du["rules"], 0);
        assert_eq!(du["order_ok"], true);
        assert_eq!(du["forward_jumps"], json!(["DOCKER-USER"]));
    }

    /// iptables 不可用时回退到原生 nftables，并按 rule 对象计数。
    #[tokio::test]
    async fn docker_user_probe_falls_back_to_nftables() {
        let (st, _) = with_ufw_docker(
            "fw-du-nft",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::fail(4, "iptables: Permission denied"),
                )
                .stub_args(
                    "nft",
                    &["-j", "list", "chain", "inet", "filter", "DOCKER-USER"],
                    CmdOutput::ok(NFT_DOCKER_USER),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["available"], true, "{v}");
        assert_eq!(du["backend"], "nftables");
        assert_eq!(du["chain_exists"], true);
        assert_eq!(du["rules"], 3);
        assert!(du["note"].is_null());
        // nft 回退只报链状态：本轮不对 nft 后端判定 FORWARD 顺序。
        assert!(du["order_ok"].is_null());
        assert_eq!(du["order_note"], ORDER_NOTE_NFT);
        assert_eq!(du["forward_jumps"], json!([]));
    }

    /// 两次都失败：降级字段 + iptables stderr 首行，不 500（`show` 返回 Ok 即 200）。
    #[tokio::test]
    async fn docker_user_probe_degrades_when_both_backends_fail() {
        let (st, _) = with_ufw_docker(
            "fw-du-fail",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::fail(
                        4,
                        "iptables v1.8.9 (legacy): can't initialize iptables table `filter': Permission denied\nmore",
                    ),
                )
                .stub_args(
                    "nft",
                    &["-j", "list", "chain", "inet", "filter", "DOCKER-USER"],
                    CmdOutput::fail(1, "Error: No such file or directory\n"),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["available"], false);
        assert_eq!(du["backend"], Value::Null);
        assert_eq!(du["chain_exists"], false);
        assert_eq!(du["rules"], 0);
        assert_eq!(
            du["note"],
            "iptables v1.8.9 (legacy): can't initialize iptables table `filter': Permission denied"
        );
        // 链都读不到时不做顺序判定。
        assert!(du["order_ok"].is_null());
        assert_eq!(du["order_note"], ORDER_NOTE_UNAVAILABLE);
        assert_eq!(du["forward_jumps"], json!([]));
    }

    /// 没有 Docker 发布端口：字段为 null，且探针没有发出任何 exec。
    #[tokio::test]
    async fn docker_user_is_null_without_docker_ports() {
        let (st, runner) = with_ufw("fw-du-null");
        let Json(v) = show(State(st), auth()).await.unwrap();
        assert!(v["item"]["docker_user"].is_null(), "{v}");
        assert!(
            runner
                .specs()
                .iter()
                .all(|s| s.program != "iptables" && s.program != "nft"),
            "无 Docker 端口时不应探测 DOCKER-USER：{:?}",
            runner
                .specs()
                .iter()
                .map(|s| s.display())
                .collect::<Vec<_>>()
        );
        assert!(
            !runner.calls().iter().any(|c| c.contains("-S DOCKER-USER")
                || c.contains("chain inet filter DOCKER-USER")
                || c.contains("-S FORWARD")),
            "无 Docker 端口时不应有 DOCKER-USER / FORWARD 调用：{:?}",
            runner.calls()
        );
    }

    /// 参数固定为 argv、各 5 秒超时，绝不经过 shell；nft 只在 iptables 失败后才跑。
    #[tokio::test]
    async fn docker_user_probe_uses_fixed_argv_and_timeout() {
        let (st, runner) = with_ufw_docker(
            "fw-du-argv",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::fail(4, "denied"),
                )
                .stub_args(
                    "nft",
                    &["-j", "list", "chain", "inet", "filter", "DOCKER-USER"],
                    CmdOutput::ok(NFT_DOCKER_USER),
                ),
        );
        let _ = show(State(st), auth()).await.unwrap();

        let specs = runner.specs();
        let iptables: Vec<_> = specs.iter().filter(|s| s.program == "iptables").collect();
        assert_eq!(
            iptables.len(),
            1,
            "{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
        assert_eq!(
            iptables[0].args,
            vec!["-S".to_string(), "DOCKER-USER".to_string()]
        );
        assert_eq!(iptables[0].timeout, Duration::from_secs(5));

        let nft: Vec<_> = specs.iter().filter(|s| s.program == "nft").collect();
        assert_eq!(
            nft.len(),
            1,
            "{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
        assert_eq!(
            nft[0].args,
            vec![
                "-j".to_string(),
                "list".to_string(),
                "chain".to_string(),
                "inet".to_string(),
                "filter".to_string(),
                "DOCKER-USER".to_string(),
            ]
        );
        assert_eq!(nft[0].timeout, Duration::from_secs(5));
        assert!(
            specs.iter().all(|s| s.program != "sh"),
            "DOCKER-USER 探测不允许经过 shell：{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
        // iptables 链读不到时走 nft，不应再对 FORWARD 发命令。
        assert!(
            !runner.calls().iter().any(|c| c.contains("-S FORWARD")),
            "nft 回退时不应探测 FORWARD：{:?}",
            runner.calls()
        );
    }

    /// nft 返回不可解析的 JSON：视作探测失败，不把输出当成「0 条规则的链」。
    #[tokio::test]
    async fn docker_user_probe_degrades_on_invalid_nft_json() {
        let (st, _) = with_ufw_docker(
            "fw-du-nft-bad-json",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::fail(4, "denied"),
                )
                .stub_args(
                    "nft",
                    &["-j", "list", "chain", "inet", "filter", "DOCKER-USER"],
                    CmdOutput::ok("this is not json"),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["available"], false);
        assert_eq!(du["backend"], Value::Null);
        assert_eq!(du["chain_exists"], false);
        assert_eq!(du["rules"], 0);
        assert_eq!(du["note"], "denied");
        assert!(du["order_ok"].is_null());
        assert_eq!(du["order_note"], ORDER_NOTE_UNAVAILABLE);
        assert_eq!(du["forward_jumps"], json!([]));
    }

    /// #43974 顺序异常：`DOCKER-USER` 在 `DOCKER-ISOLATION-STAGE-1` / `DOCKER`
    /// 之后。仅凭「链存在、有 N 条规则」会误导用户，这里必须给出 false。
    #[tokio::test]
    async fn docker_user_forward_order_after_docker_is_false() {
        let (st, _) = with_ufw_docker(
            "fw-du-order-after",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok(IPTABLES_DOCKER_USER),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::ok(FORWARD_ORDER_AFTER),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["available"], true, "{v}");
        assert_eq!(du["order_ok"], false);
        assert_eq!(du["order_note"], ORDER_NOTE_AFTER);
        assert_eq!(
            du["forward_jumps"],
            json!(["DOCKER-ISOLATION-STAGE-1", "DOCKER", "DOCKER-USER"])
        );
    }

    /// FORWARD 里没有 `DOCKER-USER` 跳转：链里的规则同样不会生效 → false。
    #[tokio::test]
    async fn docker_user_forward_missing_is_false() {
        let (st, _) = with_ufw_docker(
            "fw-du-order-missing",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok(IPTABLES_DOCKER_USER),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::ok(FORWARD_WITHOUT_DOCKER_USER),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["order_ok"], false, "{v}");
        assert_eq!(du["order_note"], ORDER_NOTE_MISSING);
        assert_eq!(
            du["forward_jumps"],
            json!(["DOCKER-ISOLATION-STAGE-1", "DOCKER"])
        );
    }

    /// FORWARD 命令失败：不 500，顺序字段降级为 null + 泛化 note。
    #[tokio::test]
    async fn docker_user_forward_failure_is_undetermined() {
        let (st, _) = with_ufw_docker(
            "fw-du-forward-fail",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok(IPTABLES_DOCKER_USER),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::fail(1, "iptables: Permission denied"),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        // 链本身读到了，链状态仍然可用。
        assert_eq!(du["available"], true, "{v}");
        assert_eq!(du["rules"], 2);
        assert!(du["order_ok"].is_null());
        assert_eq!(du["order_note"], ORDER_NOTE_UNREADABLE);
        assert_eq!(du["forward_jumps"], json!([]));
    }

    /// FORWARD 探针固定 argv、5 秒超时，绝不经过 shell，也不含任何写参数。
    #[tokio::test]
    async fn docker_user_forward_probe_uses_fixed_argv_and_is_read_only() {
        let (st, runner) = with_ufw_docker(
            "fw-du-forward-argv",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok(IPTABLES_DOCKER_USER),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::ok(FORWARD_ORDER_OK),
                ),
        );
        let _ = show(State(st), auth()).await.unwrap();

        let specs = runner.specs();
        let iptables: Vec<_> = specs.iter().filter(|s| s.program == "iptables").collect();
        assert_eq!(
            iptables.len(),
            2,
            "{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
        assert_eq!(
            iptables[0].args,
            vec!["-S".to_string(), "DOCKER-USER".to_string()]
        );
        assert_eq!(
            iptables[1].args,
            vec!["-S".to_string(), "FORWARD".to_string()]
        );
        assert!(iptables.iter().all(|s| s.timeout == Duration::from_secs(5)));
        assert!(
            specs.iter().all(|s| s.program != "sh"),
            "FORWARD 探测不允许经过 shell：{:?}",
            specs.iter().map(|s| s.display()).collect::<Vec<_>>()
        );
        for spec in &iptables {
            assert!(
                spec.args
                    .iter()
                    .all(|a| a == "-S" || a == "DOCKER-USER" || a == "FORWARD"),
                "FORWARD 探测只允许 -S，不允许写参数：{:?}",
                spec.display()
            );
        }
    }

    /// 跳转目标最多展示 12 个；截断只影响输出，顺序判定仍看全量。
    #[tokio::test]
    async fn forward_jumps_are_truncated_to_twelve() {
        let mut forward = String::from("-P FORWARD DROP\n-A FORWARD -j DOCKER-USER\n");
        for i in 0..13 {
            forward.push_str(&format!("-A FORWARD -d 10.0.0.{i}/32 -j C{i}\n"));
        }
        let (st, _) = with_ufw_docker(
            "fw-du-forward-truncate",
            MockRunner::new()
                .stub_args(
                    "iptables",
                    &["-S", "DOCKER-USER"],
                    CmdOutput::ok(IPTABLES_DOCKER_USER),
                )
                .stub_args(
                    "iptables",
                    &["-S", "FORWARD"],
                    CmdOutput::ok(forward.as_str()),
                ),
        );
        let Json(v) = show(State(st), auth()).await.unwrap();
        let du = &v["item"]["docker_user"];
        assert_eq!(du["order_ok"], true, "{v}");
        let jumps = du["forward_jumps"].as_array().unwrap();
        assert_eq!(jumps.len(), MAX_FORWARD_JUMPS, "{du}");
        assert_eq!(jumps.first().unwrap(), "DOCKER-USER");
        assert_eq!(jumps.last().unwrap(), "C10");
    }
}
