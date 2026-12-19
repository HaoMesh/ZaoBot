//! C2b 路由扫描：所有能启动剧本执行的入口都必须显式接入 `ReauthProof`。
//!
//! `start_run` / `start_run_with_gate` 的每个调用点都必须出现在
//! `START_ALLOWLIST` 里；`Engine::run_with` 只允许 `routes_playbook::run_body`；
//! 直接 `Engine::run` 只允许 `propose::propose` 的 `dry=true` 预演。
//! 新入口不在 allowlist 时测试失败，错误信息说明必须做什么。
//!
//! 扫描前会移除 `#[cfg(test)]` 项（Rust 里它就是测试代码，不是生产入口）；
//! 同时剥掉字符串/注释，避免 doc 注释里的示例被当成真实调用。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// (模块, 函数)。模块是源文件名去 `.rs`。
const START_ALLOWLIST: &[(&str, &str)] = &[
    // 手动执行（唯一对用户开放的通用入口）
    ("routes_playbook", "run"),
    // 批准提案
    ("routes_draft", "approve"),
    // 专用执行入口：必须同版接入 step-up，否则 C2b 可被绕过
    ("routes_waf", "apply"),
    ("routes_waf", "disable"),
    ("routes_waf", "ban"),
    ("routes_certs", "acme_at"),
    ("routes_certs", "renew"),
    // 定时立即执行：reauth 剧本在这里被 400 拒绝
    ("routes_schedule", "run_now"),
    // 调度器 tick：实际调用在 run_one；reauth 剧本已提前跳过
    ("scheduler", "tick"),
    ("scheduler", "run_one"),
    // 站点备份/恢复：按设计不纳入 34，显式 NotRequired
    ("routes_sites_ext", "create_backup"),
    ("routes_sites_ext", "restore"),
    // 证书自动续期：系统任务没有交互式密码，是唯一使用 Verified 的非 HTTP 入口；
    // 只在到期窗口内触发，参数只有证书名。
    ("cert_renewal", "execute"),
    // 防火墙防自锁：维护循环对账是系统任务，参数只有记录 ID。
    // 确认保留 / 立即回滚走通用 `POST /playbooks/{id}/run`（已登记在
    // routes_playbook::run），不另开专用写入口。
    ("maintenance", "revert_firewall_pending"),
    // 例行任务执行（ZAO-02）：只允许 host_inspect / site_backup / db_dump，
    // 参数由已校验的定义快照固定，审计以系统身份写入；没有交互式再认证。
    ("bot_routines", "execute_inner"),
];

/// `Engine::run_with` 的允许点。`propose::run_playbook` 只在 v1 worker 注入
/// 取消 token 时使用它；旧 Web 路径仍走 `Engine::run`。
const ENGINE_RUN_ALLOW: &[(&str, &str)] =
    &[("routes_playbook", "run_body"), ("propose", "run_playbook")];

/// 直接 `Engine::run` 的允许点。
///
/// `propose::propose` 用 `dry=true` 预演一条提案：预演失败直接返回，不落
/// 草稿、不执行步骤；它不经过 `start_run`，所以单独列出。
///
/// `propose::run_playbook`（ADR-028）是 Agent 的直接执行入口：是否放行由对话页
/// 的权限模式决定（auto / bypass），执行写 `playbook_runs` 与 `playbook_run`
/// 审计，并与手动执行共用 run_gate。它不在 HTTP 剧本入口的 step-up 路径上：
/// 选择「绕过权限」就是把危险剧本的执行权交给 Agent，属于管理员显式选择。
/// 新增函数不会继承放行——必须在这里逐条列出。
const ENGINE_RUN_DIRECT_ALLOW: &[(&str, &str)] =
    &[("propose", "propose"), ("propose", "run_playbook")];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CallSite {
    module: String,
    function: String,
    callee: String,
}

fn is_allowed(site: &CallSite) -> bool {
    START_ALLOWLIST
        .iter()
        .any(|(m, f)| *m == site.module && *f == site.function)
}

fn is_engine_run_allowed(site: &CallSite) -> bool {
    ENGINE_RUN_ALLOW
        .iter()
        .any(|(m, f)| *m == site.module && *f == site.function)
}

fn is_engine_run_direct_allowed(site: &CallSite) -> bool {
    ENGINE_RUN_DIRECT_ALLOW
        .iter()
        .any(|(m, f)| *m == site.module && *f == site.function)
}

fn main_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn scan_file(path: &Path) -> Vec<CallSite> {
    let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("读取 {path:?}：{e}"));
    let module = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    scan_source(&module, &source)
}

/// 返回所有需要人工确认的调用点。测试会拿它和两个 allowlist 比对。
fn scan_source(module: &str, source: &str) -> Vec<CallSite> {
    let text = strip_cfg_test(&strip_non_code(source));
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut funcs: Vec<(String, usize)> = Vec::new();
    let mut depth = 0usize;
    let mut pending_fn: Option<String> = None;
    let mut i = 0usize;

    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'{' => {
                if let Some(name) = pending_fn.take() {
                    funcs.push((name, depth));
                }
                depth += 1;
                i += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                while funcs.last().is_some_and(|(_, d)| *d >= depth) {
                    funcs.pop();
                }
                i += 1;
            }
            b';' => {
                pending_fn = None;
                i += 1;
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let word = &text[start..i];
                if word == "fn" {
                    // 读函数名
                    let mut j = i;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    let ns = j;
                    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_')
                    {
                        j += 1;
                    }
                    if j > ns {
                        pending_fn = Some(text[ns..j].to_string());
                    }
                } else if is_call_name(word) {
                    // 排除定义 `fn start_run(` 与 `use ...::start_run;`
                    let prev = text[..start].trim_end();
                    let mut k = i;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if !prev.ends_with("fn") && bytes.get(k) == Some(&b'(') {
                        let function = funcs
                            .last()
                            .map(|(f, _)| f.clone())
                            .unwrap_or_else(|| "<top-level>".to_string());
                        out.push(CallSite {
                            module: module.to_string(),
                            function,
                            callee: word.to_string(),
                        });
                    }
                } else if word == "run_with" || word == "run" {
                    // 只看 `engine.run_with` / `Engine::run_with`（以及 `run`）
                    // 这种以剧本引擎为接收者的调用；maintenance / agent /
                    // runner / next 的同名方法不是剧本引擎。
                    // 接收者与 `.` 之间允许换行（run_body 就是多行链式调用）。
                    let prev = text[..start].trim_end();
                    let recv = prev.strip_suffix('.').unwrap_or(prev).trim_end();
                    let ident = recv
                        .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .next()
                        .unwrap_or("");
                    let receiver_engine = ident == "engine"
                        || ident == "Engine"
                        || prev.ends_with("engine::")
                        || prev.ends_with("Engine::");
                    let mut k = i;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    // `fn run(` 是定义，不是调用。
                    if !prev.ends_with("fn") && receiver_engine && bytes.get(k) == Some(&b'(') {
                        let function = funcs
                            .last()
                            .map(|(f, _)| f.clone())
                            .unwrap_or_else(|| "<top-level>".to_string());
                        let callee = if word == "run" {
                            "Engine::run"
                        } else {
                            "Engine::run_with"
                        };
                        out.push(CallSite {
                            module: module.to_string(),
                            function,
                            callee: callee.to_string(),
                        });
                    }
                }
            }
            _ => i += 1,
        }
    }
    out.sort();
    out.dedup();
    out
}

fn is_call_name(word: &str) -> bool {
    matches!(word, "start_run" | "start_run_with_gate")
}

/// 把字符串/字符/注释替换成空格（保留换行），再做括号与调用识别。
fn strip_non_code(source: &str) -> String {
    let b = source.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'/' if b.get(i + 1) == Some(&b'/') => {
                while i < b.len() && b[i] != b'\n' {
                    out[i] = b' ';
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                let mut depth = 1usize;
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
                while i < b.len() && depth > 0 {
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        out[i] = b' ';
                        out[i + 1] = b' ';
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        out[i] = b' ';
                        out[i + 1] = b' ';
                        i += 2;
                    } else {
                        if b[i] != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                    }
                }
            }
            b'"' => {
                let raw_hashes = raw_string_hashes(&b[..i]);
                out[i] = b' ';
                i += 1;
                if let Some(hashes) = raw_hashes {
                    let closer = format!("\"{}", "#".repeat(hashes));
                    let end = source[i..]
                        .find(&closer)
                        .map(|p| i + p + closer.len())
                        .unwrap_or(b.len());
                    while i < end {
                        if b[i] != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                    }
                } else {
                    while i < b.len() {
                        if b[i] == b'\\' {
                            if b[i] != b'\n' {
                                out[i] = b' ';
                            }
                            i += 1;
                            if i < b.len() {
                                if b[i] != b'\n' {
                                    out[i] = b' ';
                                }
                                i += 1;
                            }
                            continue;
                        }
                        let c = b[i];
                        if c != b'\n' {
                            out[i] = b' ';
                        }
                        i += 1;
                        if c == b'"' {
                            break;
                        }
                    }
                }
            }
            b'\'' => {
                // 字符字面量：`'a'` / `'\n'`；生命周期 `'a` 没有闭引号，扫描不到就跳过。
                if let Some(close) = char_literal_end(&b[i..]) {
                    for k in i..i + close {
                        if b[k] != b'\n' {
                            out[k] = b' ';
                        }
                    }
                    i += close;
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
    String::from_utf8(out).expect("源码必须是 UTF-8")
}

/// 当前位置是 `"`：若前面紧贴 `r`/`r#...`，返回 hash 数。
fn raw_string_hashes(prefix: &[u8]) -> Option<usize> {
    if prefix.last() != Some(&b'r') {
        return None;
    }
    let mut hashes = 0usize;
    let mut j = prefix.len() - 1;
    while j > 0 && prefix[j - 1] == b'#' {
        hashes += 1;
        j -= 1;
    }
    Some(hashes)
}

fn char_literal_end(rest: &[u8]) -> Option<usize> {
    // rest[0] == '\''
    if rest.len() < 3 {
        return None;
    }
    if rest[1] == b'\\' {
        let end = rest[2..].iter().position(|&c| c == b'\'')?;
        return Some(2 + end + 1);
    }
    if rest[2] == b'\'' {
        return Some(3);
    }
    None
}

/// 删除 `#[cfg(test)]` 覆盖的项（函数/模块/use）。用花括号配对；`use` 到分号。
fn strip_cfg_test(source: &str) -> String {
    let mut out = source.to_string();
    let marker = "#[cfg(test)]";
    while let Some(pos) = out.find(marker) {
        let after = &out[pos + marker.len()..];
        let Some(open_rel) = after.find('{') else {
            out.replace_range(pos..pos + marker.len(), "");
            continue;
        };
        let semi_rel = after.find(';');
        let (start_rel, end_rel) = if semi_rel.is_some_and(|s| s < open_rel) {
            (0, semi_rel.unwrap() + 1)
        } else {
            let open = pos + marker.len() + open_rel;
            let close = match_brace(out.as_bytes(), open);
            (0, close - pos)
        };
        let start = pos;
        let end = pos + start_rel + end_rel;
        let len = end - start;
        out.replace_range(start..start + len, &" ".repeat(len));
    }
    out
}

fn match_brace(bytes: &[u8], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

#[test]
fn production_start_run_and_engine_calls_are_all_allowlisted() {
    let dir = main_src();
    let mut sites = Vec::new();
    let mut files = 0usize;
    for entry in std::fs::read_dir(&dir).expect("读取 src/") {
        let path = entry.expect("目录项").path();
        if path.extension().and_then(|s| s.to_str()) != Some("rs") {
            continue;
        }
        files += 1;
        sites.extend(scan_file(&path));
    }
    assert!(files > 30, "扫描的文件数异常：{files}");

    let mut bad = Vec::new();
    for site in &sites {
        let ok = match site.callee.as_str() {
            "Engine::run_with" => is_engine_run_allowed(site),
            "Engine::run" => is_engine_run_direct_allowed(site),
            _ => is_allowed(site),
        };
        if !ok {
            bad.push(site.clone());
        }
    }
    if !bad.is_empty() {
        let listing = bad
            .iter()
            .map(|s| format!("{}::{} -> {}", s.module, s.function, s.callee))
            .collect::<Vec<_>>()
            .join("\n");
        panic!(
            "发现未接入再认证的剧本执行入口：\n{listing}\n\
             `start_run` 的每个调用点必须显式传入 ReauthProof（危险剧本 Verified、\
             非危险 NotRequired），并加入 START_ALLOWLIST；`Engine::run_with` 只允许 \
             routes_playbook::run_body，直接 `Engine::run` 只允许 propose::propose 的 \
             dry=true 预演。"
        );
    }

    // 反向确认我们确实扫到了关键入口，而不是扫描器静默失效。
    let seen: BTreeSet<String> = sites
        .iter()
        .map(|s| format!("{}::{}", s.module, s.function))
        .collect();
    for expected in [
        "routes_playbook::run",
        "routes_playbook::run_body",
        "routes_draft::approve",
        "routes_waf::apply",
        "routes_waf::disable",
        "routes_waf::ban",
        "routes_certs::acme_at",
        "routes_certs::renew",
        "routes_schedule::run_now",
        "scheduler::run_one",
        // 唯一的直接 Engine::run：propose 的 dry=true 预演。
        "propose::propose",
    ] {
        assert!(
            seen.contains(expected),
            "扫描器没有看到 {expected}：{seen:?}"
        );
    }
}

#[test]
fn scanner_rejects_a_synthetic_new_route_in_an_allowlisted_module() {
    let src = r#"
pub async fn new_evil() {
    let started = start_run(&state, req)?;
}
"#;
    let sites = scan_source("routes_waf", src);
    assert_eq!(sites.len(), 1, "{sites:?}");
    assert!(!is_allowed(&sites[0]), "新函数必须失败：{sites:?}");
    assert_eq!(sites[0].function, "new_evil");
}

#[test]
fn scanner_rejects_a_synthetic_new_file() {
    let src = r#"
pub async fn acme_at() {
    let started = start_run(&state, req)?;
}
"#;
    let sites = scan_source("routes_danger", src);
    assert_eq!(sites.len(), 1, "{sites:?}");
    assert!(!is_allowed(&sites[0]));
}

#[test]
fn scanner_accepts_allowlisted_functions_and_ignores_tests_comments_strings() {
    let src = r#"
//! 文档里写 start_run( 不算
// start_run(&state, req)?;
const NOTE: &str = "start_run(&state, req)?";
pub async fn apply() {
    let _ = start_run(&state, req)?;
}
#[cfg(test)]
mod tests {
    use super::*;
    pub async fn evil_in_test() {
        let _ = start_run(&state, req)?;
    }
}
"#;
    let sites = scan_source("routes_waf", src);
    assert_eq!(sites.len(), 1, "{sites:?}");
    assert_eq!(sites[0].function, "apply");
    assert!(is_allowed(&sites[0]));

    let engine = scan_source(
        "routes_playbook",
        r#"
async fn run_body() {
    engine.run_with(&pb, params, dry, &ctl).await;
}
async fn new_route() {
    engine.run_with(&pb, params, dry, &ctl).await;
}
"#,
    );
    assert_eq!(engine.len(), 2, "{engine:?}");
    assert!(
        engine
            .iter()
            .any(|s| s.function == "run_body" && is_engine_run_allowed(s))
    );
    assert!(
        engine
            .iter()
            .any(|s| s.function == "new_route" && !is_engine_run_allowed(s))
    );
}

/// 直接 `Engine::run` 也必须被扫描。allowlist 是函数级的：只有
/// `propose::propose` 的 `dry=true` 预演放行；新文件/新函数里的
/// `engine.run(..., false)` 必须失败。
#[test]
fn scanner_rejects_direct_engine_run_in_a_new_file_not_in_allowlist() {
    let src = r#"
pub async fn new_direct_run() {
    let result = engine.run(&pb, params, false).await?;
}
"#;
    let sites = scan_source("routes_danger", src);
    assert_eq!(sites.len(), 1, "{sites:?}");
    assert_eq!(sites[0].callee, "Engine::run");
    assert_eq!(sites[0].function, "new_direct_run");
    assert!(
        !is_engine_run_direct_allowed(&sites[0]),
        "新文件不得继承 propose 的放行：{sites:?}"
    );
    assert!(!is_allowed(&sites[0]));
}

#[test]
fn scanner_rejects_direct_engine_run_in_a_new_function_not_in_allowlist() {
    let src = r#"
pub async fn existing() {
    let _ = start_run(&state, req)?;
}
pub async fn evil_in_allowlisted_module() {
    let _ = Engine::run(&pb, params, false).await?;
}
"#;
    let sites = scan_source("propose", src);
    let direct: Vec<_> = sites.iter().filter(|s| s.callee == "Engine::run").collect();
    assert_eq!(direct.len(), 1, "{sites:?}");
    assert_eq!(direct[0].function, "evil_in_allowlisted_module");
    assert!(!is_engine_run_direct_allowed(direct[0]));
}

/// 真实调用点：`self.engine.run(..., true)` 必须被识别并作为唯一放行点。
#[test]
fn scanner_accepts_the_allowlisted_propose_dry_run() {
    let src = r#"
async fn propose() {
    let dry = self
        .engine
        .run(&pb, params, true)
        .await?;
}
"#;
    let sites = scan_source("propose", src);
    assert_eq!(sites.len(), 1, "{sites:?}");
    assert_eq!(sites[0].callee, "Engine::run");
    assert!(is_engine_run_direct_allowed(&sites[0]));
}

/// 接收者不是剧本引擎的同名方法不能被误扫：`next.run` / `runner.run` /
/// `agent.run` / `self.run` 都是别的东西。
#[test]
fn scanner_ignores_unrelated_run_methods_outside_the_allowlist() {
    let src = r#"
async fn f() {
    next.run(req).await;
    runner.run("systemctl", &args, TIMEOUT).await;
    state.runner.run("journalctl", &argv, TIMEOUT).await;
    self.run(&program, &args).await;
    agent.run(vec![], Some(tx)).await;
}
"#;
    let sites = scan_source("routes_x", src);
    assert!(sites.is_empty(), "{sites:?}");
}
