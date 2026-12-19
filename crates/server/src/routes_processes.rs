//! 进程与资源只读接口（M22-03 / M22-04）。
//!
//! ```text
//! GET /api/processes?sort=cpu|mem|pid|name&limit=100&name_contains=
//!   → { total_processes, returned, total_memory_bytes, items: [...] }
//! ```
//!
//! **没有写端点。** 结束进程 / 调整优先级 / 发送信号都不在这里；本页也
//! 不读取 `/proc/<pid>/environ`、不打开进程的文件、不建立任何连接。
//! 数据来自两个既有只读工具：
//!
//! - `process_list`：进程表（PID、名称、CPU%、RSS、运行时长、命令行）；
//! - `system_overview`：只取 `memory.total_bytes`，用于把 RSS 换算成 MEM%。
//!
//! M22-04 起每行再从**同一份** `/proc/<pid>/stat` 读取身份，补
//! `start_ticks` / `start_time` / `state` / `comm`，以及只读的
//! `protected` / `protected_reason` / `actions_available` / `actions_reason`。
//! 保护名单来自 `zaobot_playbook::process_policy` 单一来源；前端只消费，
//! 不复制规则。动作层仍会自己重判，不信任这里的字段。
//!
//! 所有参数在第一次工具调用前校验：非法 `sort` / `limit` / `name_contains`
//! 直接 400，不会触发 `System::new_all()`。`process_list` 的
//! `Unavailable` / `Internal` / `Command` 一律映射成 502 泛化文案，原始
//! stderr 只进面板日志；错误响应里不出现宿主路径或命令原文。

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_playbook::process_policy::{
    ProcRoot, ProtectionContext, classify, cmdline_empty, read_stat,
};
use zaobot_tools::ToolError;

use crate::auth::AuthUser;
use crate::state::AppState;

/// 列表默认条数。
const DEFAULT_LIMIT: u16 = 100;
/// HTTP 参数允许的最大条数。
const MAX_LIMIT: u16 = 500;
/// `zaobot-tools` 的 `Limit` 上限。工具一次最多给 200 行；请求更大时
/// 按 200 调用、由响应里的 `returned` 说明实际条数。
const TOOL_LIMIT_MAX: u16 = 200;
/// 名称过滤的最大字符数（按 Unicode 字符计，不是字节）。
const MAX_NAME_CHARS: usize = 64;

/// 进程接口专用错误。形状与 `ApiError` 一致（`{error, hint?}`），状态码
/// 按这里的映射表定：参数错 400、采集失败 502、内部错 500。
#[derive(Debug)]
pub struct ProcessesError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl ProcessesError {
    fn new(status: StatusCode, message: impl Into<String>, hint: Option<&str>) -> Self {
        Self {
            status,
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message, None)
    }

    fn upstream_failure() -> Self {
        Self::new(
            StatusCode::BAD_GATEWAY,
            "查询进程列表失败",
            Some("详情已记入面板日志"),
        )
    }

    /// 工具错误 → HTTP。`BadArgs` 说明参数层漏了校验，仍按 400；
    /// 其余后端失败统一 502，不把工具原文带进响应。
    fn from_tool(err: ToolError) -> Self {
        match err {
            ToolError::BadArgs(msg) => Self::bad_request(format!("参数不合法：{msg}")),
            ToolError::Unavailable(msg) => {
                tracing::warn!(error = msg, "进程查询暂时不可用");
                Self::upstream_failure()
            }
            ToolError::Command { program, reason } => {
                tracing::warn!(program, reason, "只读进程工具执行失败");
                Self::upstream_failure()
            }
            ToolError::Internal(msg) | ToolError::PermissionDenied(msg) => {
                tracing::error!(error = msg, "进程接口内部错误");
                Self::upstream_failure()
            }
            ToolError::Unknown(name) => {
                tracing::error!(tool = name, "进程接口调用了未注册的工具");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "内部错误",
                    Some("详情已记入面板日志"),
                )
            }
        }
    }
}

impl IntoResponse for ProcessesError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

type ProcessesResult<T> = std::result::Result<T, ProcessesError>;

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    limit: Option<String>,
    /// 仅用于过滤，不落日志、不进审计。
    #[serde(default)]
    name_contains: Option<String>,
}

fn non_empty(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

fn truncate_for_message(text: &str) -> String {
    const MAX: usize = 40;
    let mut out: String = text.chars().take(MAX).collect();
    if text.chars().count() > MAX {
        out.push('…');
    }
    out
}

/// `cpu` / `mem` / `pid` / `name`；缺省 `cpu`。非法值是 400，不交给工具。
fn parse_sort(raw: Option<&str>) -> ProcessesResult<&'static str> {
    match non_empty(raw) {
        None | Some("cpu") => Ok("cpu"),
        Some("mem") => Ok("mem"),
        Some("pid") => Ok("pid"),
        Some("name") => Ok("name"),
        Some(other) => Err(ProcessesError::bad_request(format!(
            "sort 只能是 cpu / mem / pid / name，收到 `{}`",
            truncate_for_message(other)
        ))),
    }
}

/// 1–500，缺省 100。空串按缺省处理。
fn parse_limit(raw: Option<&str>) -> ProcessesResult<u16> {
    let Some(raw) = non_empty(raw) else {
        return Ok(DEFAULT_LIMIT);
    };
    let value: u32 = raw
        .parse()
        .map_err(|_| ProcessesError::bad_request("limit 必须是 1-500 的整数"))?;
    if !(1..=u32::from(MAX_LIMIT)).contains(&value) {
        return Err(ProcessesError::bad_request("limit 必须在 1-500 之间"));
    }
    Ok(value as u16)
}

/// 名称过滤：最多 64 个 Unicode 字符；空白串视为不过滤。
/// 原值不写日志、不进审计，只用来做大小写不敏感的子串匹配。
fn parse_name_contains(raw: Option<&str>) -> ProcessesResult<Option<String>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.chars().count() > MAX_NAME_CHARS {
        return Err(ProcessesError::bad_request(format!(
            "name_contains 最多 {MAX_NAME_CHARS} 个字符"
        )));
    }
    let trimmed = raw.trim();
    Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
}

/// 0.1 精度百分比；总量为 0 时返回 0，不产生 NaN/Infinity。
fn percent_of(part: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    ((part as f64 / total as f64) * 1000.0).round() / 10.0
}

/// 给每行补 `mem_percent`。工具输出刻意不含这个字段（M19-02 的字段形态
/// 不变），MEM% 由 HTTP 层用同一份 RSS 与内存总量计算。
fn attach_mem_percent(items: &mut [Value], total_memory_bytes: u64) {
    for item in items {
        let rss = item.get("rss_bytes").and_then(Value::as_u64).unwrap_or(0);
        if let Some(obj) = item.as_object_mut() {
            obj.insert(
                "mem_percent".into(),
                json!(percent_of(rss, total_memory_bytes)),
            );
        }
    }
}

fn total_memory_of(overview: &Value) -> u64 {
    overview
        .get("memory")
        .and_then(|m| m.get("total_bytes"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

/// 进程受控动作的可用 op。顺序与前端按钮一致。
const PROCESS_ACTIONS: &[&str] = &["terminate", "kill", "renice"];

fn set_unavailable(obj: &mut serde_json::Map<String, Value>, reason: &str) {
    // 形状稳定：读不到身份时字段存在但为 null，前端不需要区分「缺键」。
    obj.entry("start_ticks".to_string()).or_insert(Value::Null);
    obj.entry("start_time".to_string()).or_insert(Value::Null);
    obj.entry("state".to_string()).or_insert(Value::Null);
    obj.entry("comm".to_string()).or_insert(Value::Null);
    obj.entry("protected".to_string()).or_insert(json!(false));
    obj.insert("actions_available".into(), json!([]));
    obj.insert("actions_reason".into(), json!(reason));
    obj.remove("protected_reason");
}

/// 给一行补身份/保护字段。
///
/// `start_ticks` / `start_time` / `state` / `comm` 与保护判定来自同一份
/// `/proc/<pid>/stat`；但 `comm` 仅用于展示与确认，不参与路径。`cmdline`
/// 只用来判断「空命令行 = 内核线程」，不读取内容。
fn attach_identity(
    item: &mut Value,
    root: &ProcRoot,
    ctx: Option<&ProtectionContext>,
    proc_available: bool,
    ctx_reason: Option<&str>,
) {
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    if !proc_available {
        set_unavailable(
            obj,
            "这台机器没有 /proc（非 Linux），进程受控动作不可用；面板不会退回裸 kill",
        );
        return;
    }
    let pid = obj.get("pid").and_then(Value::as_u64).unwrap_or(0);
    let Ok(pid) = i32::try_from(pid) else {
        set_unavailable(obj, "PID 不在 1..=i32::MAX 范围内，无法核对身份");
        return;
    };

    match read_stat(root, pid) {
        Ok(stat) => {
            obj.insert("start_ticks".into(), json!(stat.start_ticks));
            obj.insert("start_time".into(), json!(stat.start_time));
            obj.insert("state".into(), json!(stat.state.to_string()));
            obj.insert(
                "comm".into(),
                stat.comm.clone().map_or(Value::Null, Value::String),
            );

            // 没有保护上下文时仍展示身份，但动作一律不可用（失败关闭）。
            let Some(ctx) = ctx else {
                obj.insert("protected".into(), json!(false));
                obj.remove("protected_reason");
                set_unavailable(
                    obj,
                    ctx_reason
                        .unwrap_or("无法确认面板自身与祖先进程，为安全起见进程受控动作不可用"),
                );
                return;
            };
            // 僵尸的 cmdline 也是空的，但它是「已结束」而不是内核线程。
            let empty = stat.state != 'Z' && cmdline_empty(root, pid);
            let protection = classify(&stat, ctx, empty);
            obj.insert("protected".into(), json!(protection.protected));
            if protection.protected {
                obj.insert(
                    "protected_reason".into(),
                    json!(protection.reason.unwrap_or_else(|| "该进程受保护".into())),
                );
                obj.insert("actions_available".into(), json!([]));
                obj.remove("actions_reason");
                return;
            }
            obj.remove("protected_reason");
            if stat.is_zombie() {
                set_unavailable(obj, "进程是僵尸（Z），不能执行受控动作");
                return;
            }
            if stat.comm.is_none() {
                set_unavailable(obj, "进程名不是有效 UTF-8 或含控制字符，无法确认身份");
                return;
            }
            obj.insert("actions_available".into(), json!(PROCESS_ACTIONS));
            obj.remove("actions_reason");
        }
        Err(e) => {
            obj.insert("protected".into(), json!(false));
            set_unavailable(obj, &format!("{e}；请刷新进程列表"));
        }
    }
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<ListQuery>,
) -> ProcessesResult<Json<Value>> {
    // 参数校验必须在任何工具调用之前完成：非法输入零采集、零子进程。
    let sort = parse_sort(query.sort.as_deref())?;
    let limit = parse_limit(query.limit.as_deref())?;
    let name_contains = parse_name_contains(query.name_contains.as_deref())?;

    // `zaobot-tools` 的 Limit 上限是 200；HTTP 允许到 500，但工具一次拿不到
    // 更多。按 200 调用，响应里的 returned 说明实际返回多少行。
    let tool_limit = limit.min(TOOL_LIMIT_MAX);
    let mut args = json!({ "sort": sort, "limit": tool_limit });
    if let Some(name) = &name_contains {
        args["name_contains"] = json!(name);
    }

    let mut data = state
        .tools
        .call("process_list", &args.to_string())
        .await
        .map_err(ProcessesError::from_tool)?;

    // 内存总量只用于换算 MEM%。拿不到时记为 0（此时每行 mem_percent=0），
    // 不让整个列表因为一个辅助字段失败。原始错误只进日志。
    let total_memory_bytes = match state.tools.call("system_overview", "{}").await {
        Ok(overview) => total_memory_of(&overview),
        Err(err) => {
            tracing::warn!(error = %err, "读取内存总量失败，mem_percent 记为 0");
            0
        }
    };

    let returned = {
        let Some(obj) = data.as_object_mut() else {
            tracing::error!("process_list 返回的不是 JSON 对象");
            return Err(ProcessesError::upstream_failure());
        };
        let Some(items) = obj.get_mut("items").and_then(Value::as_array_mut) else {
            tracing::error!("process_list 返回缺少 items 数组");
            return Err(ProcessesError::upstream_failure());
        };
        // limit <= 200 时这是 no-op；保留截断是为了将来放宽工具上限。
        items.truncate(usize::from(limit));
        attach_mem_percent(items, total_memory_bytes);
        // M22-04：身份/保护字段。`/proc` 不存在（非 Linux 测试机、容器）时
        // 每行显式标记「动作不可用」，而不是伪造 protected。
        let root = ProcRoot::production();
        let proc_available = root.path().join("stat").is_file();
        // 失败关闭：读不到 /proc/self/stat 时不能只保护 self、放过未知祖先。
        let ctx = if proc_available {
            ProtectionContext::detect(&root).ok()
        } else {
            None
        };
        let ctx_reason = (proc_available && ctx.is_none()).then_some(
            "无法读取 /proc/self/stat，无法确认面板自身与祖先；为安全起见进程受控动作不可用",
        );
        for item in items.iter_mut() {
            attach_identity(item, &root, ctx.as_ref(), proc_available, ctx_reason);
        }
        items.len()
    };

    if let Some(obj) = data.as_object_mut() {
        obj.insert("returned".into(), json!(returned));
        obj.insert("total_memory_bytes".into(), json!(total_memory_bytes));
    }
    Ok(Json(data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::MockRunner;

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        // process_list 直接用 sysinfo 读本机；runner 只是 AppState 的既有依赖，
        // 这里放一个空桩，确保测试不会碰宿主命令。
        AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new()))
    }

    async fn list_with(
        st: AppState,
        sort: Option<&str>,
        limit: Option<&str>,
        name_contains: Option<&str>,
    ) -> ProcessesResult<Json<Value>> {
        list(
            State(st),
            auth(),
            Query(ListQuery {
                sort: sort.map(str::to_string),
                limit: limit.map(str::to_string),
                name_contains: name_contains.map(str::to_string),
            }),
        )
        .await
    }

    // ---------- 参数 ----------

    #[test]
    fn parse_sort_accepts_only_the_four_values() {
        for ok in ["cpu", "mem", "pid", "name"] {
            assert_eq!(parse_sort(Some(ok)).unwrap(), ok);
        }
        assert_eq!(parse_sort(None).unwrap(), "cpu");
        assert_eq!(parse_sort(Some("  ")).unwrap(), "cpu");
        for bad in ["CPU", "memory", "started", "cpu;id", "0"] {
            assert!(parse_sort(Some(bad)).is_err(), "{bad} 必须被拒绝");
        }
    }

    #[test]
    fn parse_limit_is_bounded_1_to_500() {
        assert_eq!(parse_limit(None).unwrap(), DEFAULT_LIMIT);
        assert_eq!(parse_limit(Some("")).unwrap(), DEFAULT_LIMIT);
        assert_eq!(parse_limit(Some("1")).unwrap(), 1);
        assert_eq!(parse_limit(Some("500")).unwrap(), 500);
        for bad in ["0", "501", "-1", "abc", "1.5"] {
            assert!(parse_limit(Some(bad)).is_err(), "limit={bad}");
        }
    }

    #[test]
    fn parse_name_contains_caps_at_64_chars() {
        assert_eq!(parse_name_contains(None).unwrap(), None);
        assert_eq!(parse_name_contains(Some("   ")).unwrap(), None);
        assert_eq!(
            parse_name_contains(Some(" nginx ")).unwrap().as_deref(),
            Some("nginx")
        );
        assert!(parse_name_contains(Some(&"a".repeat(64))).is_ok());
        assert!(
            parse_name_contains(Some(&"a".repeat(65))).is_err(),
            "超过 64 个字符必须拒绝"
        );
        assert!(
            parse_name_contains(Some(&"进".repeat(64))).is_ok(),
            "按字符而不是字节计"
        );
    }

    #[tokio::test]
    async fn invalid_params_are_400() {
        let st = state("proc-bad-params");
        let long_name = "a".repeat(65);
        let cases: Vec<(Option<&str>, Option<&str>, Option<&str>)> = vec![
            (Some("CPU"), None, None),
            (Some("memory"), None, None),
            (None, Some("0"), None),
            (None, Some("501"), None),
            (None, Some("-1"), None),
            (None, Some("abc"), None),
            (None, None, Some(long_name.as_str())),
        ];
        for (sort, limit, name) in cases {
            let err = list_with(st.clone(), sort, limit, name).await.unwrap_err();
            assert_eq!(err.status, StatusCode::BAD_REQUEST, "{sort:?}/{limit:?}");
            assert!(!err.message.contains("panic"), "{}", err.message);
        }
    }

    // ---------- 列表形状与 MEM% ----------

    #[tokio::test]
    async fn list_has_required_fields_and_consistent_mem_percent() {
        let Json(v) = list_with(state("proc-shape"), None, Some("20"), None)
            .await
            .unwrap();
        assert!(v["total_processes"].as_u64().unwrap() >= 1);
        let total_memory = v["total_memory_bytes"]
            .as_u64()
            .expect("必须返回 total_memory_bytes");
        assert!(total_memory > 0, "测试机应能读到内存总量");

        let items = v["items"].as_array().unwrap();
        assert!(!items.is_empty());
        assert!(items.len() <= 20);
        assert_eq!(v["returned"].as_u64().unwrap(), items.len() as u64);

        for item in items {
            for key in [
                "pid",
                "name",
                "cpu_percent",
                "mem_percent",
                "rss_bytes",
                "run_time_secs",
                "cmd",
                // M22-04 身份/保护字段：读不到 /proc 时也存在（null / 空数组）。
                "start_ticks",
                "start_time",
                "state",
                "comm",
                "protected",
                "actions_available",
            ] {
                assert!(item.get(key).is_some(), "缺少字段 {key}：{item}");
            }
            let rss = item["rss_bytes"].as_u64().unwrap();
            let expected = percent_of(rss, total_memory);
            assert_eq!(item["mem_percent"].as_f64().unwrap(), expected);
            let mem = item["mem_percent"].as_f64().unwrap();
            assert!(mem >= 0.0, "mem_percent 不能为负：{mem}");
        }
    }

    #[test]
    fn percent_of_zero_total_is_zero() {
        assert_eq!(percent_of(0, 0), 0.0);
        assert_eq!(percent_of(1024, 0), 0.0);
        assert_eq!(percent_of(1, 2), 50.0);
        assert_eq!(percent_of(1, 3), 33.3);
    }

    #[tokio::test]
    async fn limit_is_respected() {
        for limit in [1usize, 3, 20] {
            let raw = limit.to_string();
            let Json(v) = list_with(state("proc-limit"), Some("pid"), Some(&raw), None)
                .await
                .unwrap();
            let items = v["items"].as_array().unwrap();
            assert!(
                items.len() <= limit,
                "limit={limit} 时返回了 {} 行",
                items.len()
            );
            assert_eq!(v["returned"].as_u64().unwrap(), items.len() as u64);
        }

        // HTTP 允许 500，但工具一次最多 200：接受请求，按 200 返回并如实计数。
        let Json(v) = list_with(state("proc-limit-max"), Some("pid"), Some("500"), None)
            .await
            .unwrap();
        let items = v["items"].as_array().unwrap();
        assert!(items.len() <= TOOL_LIMIT_MAX as usize);
        assert_eq!(v["returned"].as_u64().unwrap(), items.len() as u64);
    }

    // ---------- 排序 / 过滤 ----------

    #[tokio::test]
    async fn sort_pid_and_name_are_ordered() {
        let Json(by_pid) = list_with(state("proc-sort-pid"), Some("pid"), Some("100"), None)
            .await
            .unwrap();
        let pids: Vec<u64> = by_pid["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["pid"].as_u64().unwrap())
            .collect();
        assert!(
            pids.windows(2).all(|w| w[0] <= w[1]),
            "PID 必须升序：{pids:?}"
        );

        let Json(by_name) = list_with(state("proc-sort-name"), Some("name"), Some("100"), None)
            .await
            .unwrap();
        let names: Vec<String> = by_name["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["name"].as_str().unwrap_or("").to_lowercase())
            .collect();
        assert!(
            names.windows(2).all(|w| w[0] <= w[1]),
            "名称必须升序（大小写不敏感）：{names:?}"
        );
    }

    #[tokio::test]
    async fn sort_mem_and_cpu_are_descending() {
        let Json(by_mem) = list_with(state("proc-sort-mem"), Some("mem"), Some("100"), None)
            .await
            .unwrap();
        let rss: Vec<u64> = by_mem["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["rss_bytes"].as_u64().unwrap())
            .collect();
        assert!(
            rss.windows(2).all(|w| w[0] >= w[1]),
            "RSS 必须降序：{rss:?}"
        );

        let Json(by_cpu) = list_with(state("proc-sort-cpu"), Some("cpu"), Some("100"), None)
            .await
            .unwrap();
        let cpu: Vec<f64> = by_cpu["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["cpu_percent"].as_f64().unwrap())
            .collect();
        assert!(
            cpu.windows(2).all(|w| w[0] >= w[1]),
            "CPU% 必须降序：{cpu:?}"
        );
    }

    #[tokio::test]
    async fn name_filter_matches_only_matching_processes() {
        // 按 PID 升序取前 200 行，第一条是最小 PID（通常是 1 号进程），
        // 名字在整个测试期间稳定，不会因为进程退出而闪断。
        let Json(all) = list_with(state("proc-filter-all"), Some("pid"), Some("200"), None)
            .await
            .unwrap();
        let needle = all["items"]
            .as_array()
            .unwrap()
            .first()
            .and_then(|item| item["name"].as_str())
            .filter(|name| !name.is_empty())
            .expect("测试机至少要有一个具名进程")
            .to_lowercase();

        let Json(filtered) = list_with(
            state("proc-filter-hit"),
            Some("pid"),
            Some("100"),
            Some(needle.as_str()),
        )
        .await
        .unwrap();
        let items = filtered["items"].as_array().unwrap();
        assert!(!items.is_empty(), "过滤 `{needle}` 至少应命中自己");
        for item in items {
            let name = item["name"].as_str().unwrap_or("").to_lowercase();
            assert!(name.contains(&needle), "`{name}` 不含 `{needle}`");
        }
        let total = filtered["total_processes"].as_u64().unwrap();
        assert!(total >= items.len() as u64);

        let Json(miss) = list_with(
            state("proc-filter-miss"),
            None,
            Some("100"),
            Some("绝不存在的进程名zzz-m22-03"),
        )
        .await
        .unwrap();
        assert_eq!(miss["items"].as_array().unwrap().len(), 0);
        assert_eq!(miss["total_processes"], 0);
        assert_eq!(miss["returned"], 0);
    }

    // ---------- 错误映射 ----------

    #[tokio::test]
    async fn tool_failures_are_generic_502_without_stderr() {
        for err in [
            ToolError::Unavailable("System::new_all failed at /secret/path".into()),
            ToolError::Internal("无法读取进程表：/secret/path".into()),
            ToolError::Command {
                program: "process_list".into(),
                reason: "permission denied at /secret/path".into(),
            },
        ] {
            let mapped = ProcessesError::from_tool(err);
            assert_eq!(mapped.status, StatusCode::BAD_GATEWAY);
            assert!(!mapped.message.contains("/secret/path"));
            assert!(mapped.hint.as_deref().unwrap_or_default().contains("日志"));

            let response = mapped.into_response();
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
            let bytes = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(body.contains("查询进程列表失败"), "{body}");
            assert!(!body.contains("/secret/path"), "响应体泄露了路径：{body}");
            assert!(
                !body.contains("permission denied"),
                "响应体泄露了 stderr：{body}"
            );
        }
    }

    #[test]
    fn tool_bad_args_is_400_and_unknown_is_500() {
        let bad = ProcessesError::from_tool(ToolError::BadArgs("limit 至少为 1".into()));
        assert_eq!(bad.status, StatusCode::BAD_REQUEST);
        assert!(bad.message.contains("limit"));

        let unknown = ProcessesError::from_tool(ToolError::Unknown("rm_rf".into()));
        assert_eq!(unknown.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!unknown.message.contains("rm_rf"));
    }

    // ---------- M22-04：身份/保护字段 ----------

    fn fake_root(tag: &str) -> ProcRoot {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zaobot-routes-proc-{tag}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stat"), "cpu 1 2 3\nbtime 1700000000\n").unwrap();
        ProcRoot::new(dir)
    }

    fn write_stat(
        root: &ProcRoot,
        pid: i32,
        comm: &[u8],
        state: char,
        ppid: i32,
        nice: i32,
        ticks: u64,
    ) {
        let dir = root.path().join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let mut fields = vec![state.to_string(), ppid.to_string()];
        fields.extend((0..4).map(|_| "0".into())); // pgrp session tty tpgid
        fields.push("0".into()); // flags
        fields.extend((0..9).map(|_| "0".into()));
        fields.push(nice.to_string());
        fields.extend((0..2).map(|_| "0".into()));
        fields.push(ticks.to_string());
        fields.extend((0..20).map(|_| "0".into()));
        let mut bytes = format!("{pid} (").into_bytes();
        bytes.extend_from_slice(comm);
        bytes.push(b')');
        bytes.push(b' ');
        bytes.extend_from_slice(fields.join(" ").as_bytes());
        bytes.push(b'\n');
        std::fs::write(dir.join("stat"), bytes).unwrap();
    }

    fn write_cmdline(root: &ProcRoot, pid: i32, content: &[u8]) {
        let dir = root.path().join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cmdline"), content).unwrap();
    }

    #[test]
    fn identity_fields_mark_protected_zombie_missing_and_invalid_comm() {
        let root = fake_root("identity");
        // zaobot 自身 = 9000；它的父进程是 1。
        for (pid, comm, state, ppid, ticks) in [
            (9000, b"zaobot".as_slice(), 'S', 1, 100),
            (100, b"worker".as_slice(), 'S', 1, 200),
            (101, b"nginx".as_slice(), 'S', 1, 210),
            (1, b"systemd".as_slice(), 'S', 0, 1),
            (201, b"worker".as_slice(), 'Z', 1, 220),
            (200, &[0xffu8, 0xfe][..], 'S', 1, 230),
        ] {
            write_stat(&root, pid, comm, state, ppid, 0, ticks);
        }
        // 正常进程有非空 cmdline；nginx 也一样（按名字命中保护）。
        write_cmdline(&root, 100, b"worker\0");
        write_cmdline(&root, 101, b"nginx\0");
        write_cmdline(&root, 201, b"worker\0");
        write_cmdline(&root, 200, b"bad\0");
        std::fs::create_dir_all(root.path().join("self")).unwrap();
        std::fs::write(
            root.path().join("self").join("stat"),
            "9000 (zaobot) S 1 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 100 0 0\n",
        )
        .unwrap();
        let ctx = ProtectionContext::detect(&root).unwrap();

        let mut items: Vec<Value> = [100, 101, 1, 9000, 201, 200, 300]
            .iter()
            .map(|pid| json!({ "pid": pid }))
            .collect();
        for item in items.iter_mut() {
            attach_identity(item, &root, Some(&ctx), true, None);
        }

        // 普通进程：身份齐全、三个动作可用。
        let normal = &items[0];
        assert_eq!(normal["comm"], "worker");
        assert_eq!(normal["start_ticks"], 200);
        assert!(
            normal["start_time"].as_u64().unwrap() >= 1_700_000_000,
            "start_time 必须由 btime 算出：{normal}"
        );
        assert_eq!(normal["protected"], false);
        assert_eq!(
            normal["actions_available"],
            json!(["terminate", "kill", "renice"])
        );
        assert!(normal.get("actions_reason").is_none());

        // Web 服务器：受保护 + 原因 + 无动作。
        let web = &items[1];
        assert_eq!(web["protected"], true);
        assert!(
            web["protected_reason"]
                .as_str()
                .unwrap_or("")
                .contains("Web"),
            "{web}"
        );
        assert_eq!(web["actions_available"], json!([]));

        // PID1 与 zaobot 自身。
        for index in [2usize, 3] {
            assert_eq!(items[index]["protected"], true, "{}", items[index]);
            assert_eq!(items[index]["actions_available"], json!([]));
        }
        assert!(
            items[2]["protected_reason"]
                .as_str()
                .unwrap_or("")
                .contains("PID 1"),
            "{}",
            items[2]
        );
        assert!(
            items[3]["protected_reason"]
                .as_str()
                .unwrap_or("")
                .contains("面板自身"),
            "{}",
            items[3]
        );

        // 僵尸：不可用，原因写明。
        assert_eq!(items[4]["protected"], false);
        assert_eq!(items[4]["actions_available"], json!([]));
        assert!(
            items[4]["actions_reason"]
                .as_str()
                .unwrap_or("")
                .contains("僵尸"),
            "{}",
            items[4]
        );

        // 非 UTF-8 comm：classify 失败关闭（protected + 原因），动作不可用。
        let invalid = &items[5];
        assert_eq!(invalid["comm"], Value::Null);
        assert_eq!(invalid["protected"], true);
        assert_eq!(invalid["actions_available"], json!([]));

        // 进程消失：身份字段为 null、动作不可用。
        let gone = &items[6];
        assert_eq!(gone["protected"], false);
        assert_eq!(gone["start_ticks"], Value::Null);
        assert_eq!(gone["comm"], Value::Null);
        assert_eq!(gone["actions_available"], json!([]));
        assert!(
            gone["actions_reason"]
                .as_str()
                .unwrap_or("")
                .contains("已退出"),
            "{gone}"
        );

        let _ = std::fs::remove_dir_all(root.path());
    }

    #[test]
    fn missing_proc_root_marks_actions_unavailable_without_faking_protection() {
        let root = ProcRoot::new("/definitely-no-such-proc-root");
        assert!(ProtectionContext::detect(&root).is_err());
        let mut item = json!({ "pid": 1234 });
        attach_identity(&mut item, &root, None, false, None);
        assert_eq!(item["protected"], false);
        assert_eq!(item["actions_available"], json!([]));
        assert!(
            item["actions_reason"]
                .as_str()
                .unwrap_or("")
                .contains("/proc"),
            "{item}"
        );
    }

    #[test]
    fn unreadable_self_stat_marks_every_action_unavailable() {
        let root = fake_root("no-self");
        write_stat(&root, 1234, b"worker", 'S', 1, 0, 500);
        write_cmdline(&root, 1234, b"worker\0");
        // 不创建 self/stat：detect 必须失败关闭。
        assert!(ProtectionContext::detect(&root).is_err());
        let mut item = json!({ "pid": 1234 });
        attach_identity(
            &mut item,
            &root,
            None,
            true,
            Some("无法读取 /proc/self/stat，无法确认面板自身与祖先；为安全起见进程受控动作不可用"),
        );
        assert_eq!(item["protected"], false);
        assert_eq!(item["start_ticks"], 500, "身份仍可展示");
        assert_eq!(item["actions_available"], json!([]));
        assert!(
            item["actions_reason"]
                .as_str()
                .unwrap_or("")
                .contains("self/stat"),
            "{item}"
        );
        let _ = std::fs::remove_dir_all(root.path());
    }

    // ---------- 路由边界 ----------

    #[tokio::test]
    async fn processes_route_requires_login() {
        let app = crate::build_router(state("proc-auth"));
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/processes")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn there_are_no_write_endpoints() {
        let app = crate::build_router(state("proc-write"));

        for method in ["POST", "PUT", "DELETE", "PATCH"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri("/api/processes")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} /api/processes 不该存在"
            );
        }

        // 没有 kill / renice / signal 一类路径；凭空编造就是 404。
        for uri in [
            "/api/processes/1/kill",
            "/api/processes/1/renice",
            "/api/processes/1/signal",
            "/api/processes/kill",
        ] {
            for method in ["POST", "PUT", "DELETE"] {
                let resp = app
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(uri)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    resp.status(),
                    StatusCode::NOT_FOUND,
                    "{method} {uri} 不该存在"
                );
            }
        }
    }
}
