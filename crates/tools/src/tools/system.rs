use crate::ToolCtx;
use crate::error::ToolResult;
use crate::spec::SystemOverviewArgs;
use crate::tools::{pct, round1};
use serde_json::{Value, json};

/// 主机概况。数据来自长期持有的 `HostMonitor`——CPU 使用率靠两次采样差值，
/// 每次新建实例只会拿到 0。
pub async fn run(ctx: &ToolCtx, _args: SystemOverviewArgs) -> ToolResult<Value> {
    let s = ctx.host.snapshot();

    let disks: Vec<Value> = s
        .disks
        .iter()
        .map(|d| {
            let used = d.total.saturating_sub(d.available);
            json!({
                "mount": d.mount,
                "fs": d.fs,
                "device": d.name,
                "total_bytes": d.total,
                "used_bytes": used,
                "available_bytes": d.available,
                "used_percent": pct(used, d.total),
            })
        })
        .collect();

    Ok(json!({
        "hostname": s.hostname,
        "os": s.os,
        "kernel": s.kernel,
        "arch": s.arch,
        "uptime_secs": s.uptime_secs,
        "cpu": {
            "cores": s.cpu_count,
            "usage_percent": round1(s.cpu_usage),
        },
        "memory": {
            "total_bytes": s.mem_total,
            "used_bytes": s.mem_used,
            "used_percent": pct(s.mem_used, s.mem_total),
            "swap_total_bytes": s.swap_total,
            "swap_used_bytes": s.swap_used,
        },
        "load_avg": { "1m": s.load_avg[0], "5m": s.load_avg[1], "15m": s.load_avg[2] },
        "disks": disks,
        "zaobot": { "version": s.zaobot_version, "uptime_secs": s.zaobot_uptime_secs },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn returns_structured_snapshot() {
        let ctx = ToolCtx::production();
        let v = run(&ctx, SystemOverviewArgs {}).await.unwrap();
        assert!(v["hostname"].is_string());
        assert!(v["cpu"]["cores"].is_number());
        assert!(v["memory"]["used_percent"].is_number());
        assert!(
            v["disks"].is_array(),
            "disks 必须是数组（空数组也比 null 好）"
        );
    }
}
