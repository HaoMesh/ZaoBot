use crate::ToolCtx;
use crate::error::{ToolError, ToolResult};
use crate::spec::{ProcessListArgs, SortBy};
use crate::tools::{round1, truncate};
use serde_json::{Value, json};
use std::time::Duration;

/// sysinfo 算 CPU 使用率要两次采样，间隔至少 200ms。
/// 这个等待放在 `spawn_blocking` 里，不占 tokio worker。
const SAMPLE_GAP: Duration = Duration::from_millis(220);

pub async fn run(_ctx: &ToolCtx, args: ProcessListArgs) -> ToolResult<Value> {
    let limit = args.limit.get();
    let rows = tokio::task::spawn_blocking(move || collect(&args))
        .await
        .map_err(|e| ToolError::Internal(format!("进程采集任务异常：{e}")))??;

    let total = rows.total;
    let items: Vec<Value> = rows.items.iter().take(limit).map(row_json).collect();

    Ok(json!({
        "total_processes": total,
        "returned": items.len(),
        "items": items,
    }))
}

/// 采集到的一行进程信息。纯数据，工具输出与 M19-02 的主机快照共用；
/// 字段含义与工具 JSON 一一对应，快照只重新挑字段、不改采集逻辑。
#[derive(Debug, Clone)]
pub struct ProcessRow {
    pub pid: u32,
    pub name: String,
    /// 已按 0.1 取整的 CPU 百分比（sysinfo 的两次采样差值）。
    pub cpu_percent: f64,
    pub rss_bytes: u64,
    /// 常驻内存占**总物理内存**的百分比（0.1 精度，即 `ps` 的 %MEM）。
    pub mem_percent: f64,
    pub run_time_secs: u64,
    /// 已按 240 字符截断的命令行。
    pub cmd: String,
}

/// 进程采集的结果。`total` 是过滤后、截断前的条数。
#[derive(Debug, Clone)]
pub struct Rows {
    pub total: usize,
    pub items: Vec<ProcessRow>,
}

/// 工具 JSON 的字段形态。输出字段在 M19-02 前后保持一致（快照用自己的
/// 五字段形态，不复用这里）。
fn row_json(r: &ProcessRow) -> Value {
    json!({
        "pid": r.pid,
        "name": r.name,
        "cpu_percent": r.cpu_percent,
        "rss_bytes": r.rss_bytes,
        "run_time_secs": r.run_time_secs,
        "cmd": r.cmd,
    })
}

/// 采集并按参数排序。同步函数，调用方负责放进 `spawn_blocking`；
/// 对外公开是为了让采样器复用同一份解析（快照不再自己解析 sysinfo）。
pub fn collect(args: &ProcessListArgs) -> ToolResult<Rows> {
    let mut sys = sysinfo::System::new_all()
        .map_err(|e| ToolError::Internal(format!("无法读取进程表：{e}")))?;
    std::thread::sleep(SAMPLE_GAP);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All, true);

    let needle = args.name_contains.as_ref().map(|s| s.to_lowercase());
    let total_memory = sys.total_memory();

    let mut acc: Vec<(f32, u64, u32, String, ProcessRow)> = Vec::new();
    for (pid, p) in sys.processes() {
        let name = p.name().to_string_lossy().to_string();
        if let Some(n) = &needle {
            if !name.to_lowercase().contains(n) {
                continue;
            }
        }

        let cmd = p
            .cmd()
            .iter()
            .map(|c| c.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ");

        let cpu = p.cpu_usage();
        let row = ProcessRow {
            pid: pid.as_u32(),
            name: name.clone(),
            cpu_percent: round1(cpu),
            rss_bytes: p.memory(),
            // 与 `HostMonitor` 的内存百分比同一口径：总量取本轮 refresh 的值；
            // 总量为 0 时返回 0，不产生 NaN/Infinity。
            mem_percent: crate::tools::pct(p.memory(), total_memory),
            run_time_secs: p.run_time(),
            cmd: truncate(&cmd, 240),
        };
        acc.push((cpu, p.memory(), pid.as_u32(), name.to_lowercase(), row));
    }

    let total = acc.len();
    match args.sort {
        SortBy::Cpu => acc.sort_by(|a, b| b.0.total_cmp(&a.0)),
        SortBy::Mem => acc.sort_by_key(|a| std::cmp::Reverse(a.1)),
        SortBy::Pid => acc.sort_by_key(|r| r.2),
        SortBy::Name => acc.sort_by(|a, b| a.3.cmp(&b.3)),
    }

    Ok(Rows {
        total,
        items: acc.into_iter().map(|r| r.4).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Limit;

    fn args(sort: SortBy, limit: u8, needle: Option<&str>) -> ProcessListArgs {
        ProcessListArgs {
            sort,
            limit: Limit::new(limit).unwrap(),
            name_contains: needle.map(str::to_string),
        }
    }

    #[test]
    fn row_json_shape_is_unchanged() {
        let row = ProcessRow {
            pid: 7,
            name: "nginx".into(),
            cpu_percent: 12.3,
            rss_bytes: 1024,
            mem_percent: 1.5,
            run_time_secs: 9,
            cmd: "x".repeat(300),
        };
        let v = row_json(&row);
        assert_eq!(v["pid"], 7);
        assert_eq!(v["name"], "nginx");
        assert_eq!(v["cpu_percent"], 12.3);
        assert_eq!(v["rss_bytes"], 1024);
        assert_eq!(v["run_time_secs"], 9);
        assert_eq!(v["cmd"].as_str().unwrap().len(), 300);
        assert!(
            v.get("mem_percent").is_none(),
            "抽纯函数不能给工具输出新增字段"
        );
    }

    #[tokio::test]
    async fn lists_current_process() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, args(SortBy::Mem, 50, None)).await.unwrap();
        assert!(v["total_processes"].as_u64().unwrap() >= 1);
        assert!(v["items"].as_array().unwrap().len() <= 50);
    }

    #[tokio::test]
    async fn filter_can_return_empty_without_error() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, args(SortBy::Cpu, 10, Some("绝不存在的进程名zzz")))
            .await
            .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
        assert_eq!(v["total_processes"], 0);
    }

    #[tokio::test]
    async fn limit_is_respected() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, args(SortBy::Pid, 3, None)).await.unwrap();
        assert!(v["items"].as_array().unwrap().len() <= 3);
    }
}
