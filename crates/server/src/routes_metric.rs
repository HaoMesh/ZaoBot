//! 指标查询接口（M8）。
//!
//! 只读。数据由 [`crate::sampler`] 每 30 秒写入，这里按范围做降采样
//! （`Db::metrics_since` 里用 `GROUP BY ts / step`）。空表是正常状态——
//! 刚启动还没有数据时返回 200 + 空数组，而不是 404/500。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use serde_json::{Value, json};
use zaobot_core::metrics::MetricPoint;
use zaobot_playbook::time;

#[derive(Deserialize)]
pub struct MetricsQuery {
    /// `1h` / `6h` / `24h` / `7d`，缺省 `1h`
    pub range: Option<String>,
}

struct RangeSpec {
    name: &'static str,
    secs: i64,
    step_secs: i64,
}

const RANGES: [RangeSpec; 4] = [
    RangeSpec {
        name: "1h",
        secs: 3600,
        step_secs: 60,
    },
    RangeSpec {
        name: "6h",
        secs: 21_600,
        step_secs: 300,
    },
    RangeSpec {
        name: "24h",
        secs: 86_400,
        step_secs: 900,
    },
    RangeSpec {
        name: "7d",
        secs: 604_800,
        step_secs: 3600,
    },
];

fn parse_range(raw: Option<&str>) -> ApiResult<&'static RangeSpec> {
    let name = raw.unwrap_or("1h");
    RANGES.iter().find(|r| r.name == name).ok_or_else(|| {
        ApiError::BadRequest(format!("range 取值无效：`{name}`。可用值：1h、6h、24h、7d"))
    })
}

/// 整个范围的聚合，供前端显示「过去一小时：平均 12%，峰值 46%」。
///
/// 直接由 `points` 算出，不再查一次库。
#[derive(Default)]
struct Summary {
    cpu_avg: f32,
    cpu_max: f32,
    mem_avg: f32,
    mem_max: f32,
    /// 磁盘占用是瞬时值而不是速率，取最后一个点；
    /// 对 7 天的磁盘百分比做平均没有解释意义。
    disk: f32,
}

fn summarize(points: &[MetricPoint]) -> Summary {
    if points.is_empty() {
        return Summary::default();
    }

    let n = points.len() as f32;
    let mut s = Summary {
        disk: points[points.len() - 1].disk,
        ..Summary::default()
    };
    for p in points {
        s.cpu_avg += p.cpu;
        s.cpu_max = s.cpu_max.max(p.cpu_max);
        s.mem_avg += p.mem;
        s.mem_max = s.mem_max.max(p.mem_max);
    }
    s.cpu_avg /= n;
    s.mem_avg /= n;
    s
}

pub async fn metrics(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<MetricsQuery>,
) -> ApiResult<Json<Value>> {
    let range = parse_range(q.range.as_deref())?;
    let now = time::now_secs();
    let since = now - range.secs;
    let points = state.db.metrics_since(since, range.step_secs)?;
    let summary = summarize(&points);

    Ok(Json(json!({
        "range": range.name,
        "step_secs": range.step_secs,
        "since": since,
        "now": now,
        "count": points.len(),
        "summary": {
            "cpu_avg": summary.cpu_avg,
            "cpu_max": summary.cpu_max,
            "mem_avg": summary.mem_avg,
            "mem_max": summary.mem_max,
            "disk": summary.disk,
        },
        "points": points,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_core::metrics::MetricSample;
    use zaobot_core::model::Identity;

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

    fn sample(ts: i64, cpu: f32) -> MetricSample {
        MetricSample {
            ts,
            cpu,
            mem_used: 1024 * 1024 * 1024,
            mem_total: 2 * 1024 * 1024 * 1024,
            swap_used: 0,
            swap_total: 0,
            load1: 0.5,
            load5: 0.4,
            load15: 0.3,
            disk_used: 10 * 1024 * 1024 * 1024,
            disk_total: 40 * 1024 * 1024 * 1024,
            net_rx: 0,
            net_tx: 0,
            disk_read: 0,
            disk_write: 0,
        }
    }

    async fn call(state: AppState, range: Option<&str>) -> ApiResult<Value> {
        let Json(v) = metrics(
            State(state),
            auth(),
            Query(MetricsQuery {
                range: range.map(str::to_string),
            }),
        )
        .await?;
        Ok(v)
    }

    #[tokio::test]
    async fn each_range_maps_to_its_step() {
        for (range, step) in [("1h", 60), ("6h", 300), ("24h", 900), ("7d", 3600)] {
            let v = call(state("metrics-step"), Some(range)).await.unwrap();
            assert_eq!(v["range"], range);
            assert_eq!(v["step_secs"], step, "range={range}");
        }
    }

    #[tokio::test]
    async fn default_range_is_one_hour() {
        let v = call(state("metrics-default"), None).await.unwrap();
        assert_eq!(v["range"], "1h");
        assert_eq!(v["step_secs"], 60);
    }

    #[tokio::test]
    async fn unknown_range_is_rejected_with_valid_values() {
        let err = call(state("metrics-bad-range"), Some("2h"))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(msg) => {
                for valid in ["1h", "6h", "24h", "7d"] {
                    assert!(msg.contains(valid), "提示里应列出 {valid}：{msg}");
                }
            }
            other => panic!("未知 range 应当是 400，实际 {other:?}"),
        }
    }

    #[tokio::test]
    async fn empty_table_is_normal_not_an_error() {
        let v = call(state("metrics-empty"), Some("1h")).await.unwrap();
        assert_eq!(v["count"], 0);
        assert_eq!(v["points"].as_array().unwrap().len(), 0);
        for key in ["cpu_avg", "cpu_max", "mem_avg", "mem_max", "disk"] {
            assert_eq!(v["summary"][key], 0.0, "空数据时 {key} 应为 0");
        }
    }

    #[tokio::test]
    async fn summary_peak_is_not_below_average() {
        let st = state("metrics-summary");
        // 对齐到桶内，避免两个点跨分钟边界被拆成两个桶
        let bucket = ((time::now_secs() - 60) / 60) * 60;
        st.db.insert_metric(&sample(bucket + 1, 10.0)).unwrap();
        st.db.insert_metric(&sample(bucket + 2, 90.0)).unwrap();

        let v = call(st, Some("1h")).await.unwrap();
        assert_eq!(v["count"], 1, "同一分钟应合成一个桶");
        let avg = v["summary"]["cpu_avg"].as_f64().unwrap();
        let max = v["summary"]["cpu_max"].as_f64().unwrap();
        assert!(max >= avg, "cpu_max={max} 应 >= cpu_avg={avg}");
        assert!((max - 90.0).abs() < 0.01, "桶内峰值应为 90：{max}");
    }

    #[tokio::test]
    async fn points_outside_the_range_are_excluded() {
        let st = state("metrics-window");
        let now = time::now_secs();
        st.db.insert_metric(&sample(now - 60, 20.0)).unwrap();
        st.db.insert_metric(&sample(now - 7200, 99.0)).unwrap();

        let v = call(st, Some("1h")).await.unwrap();
        assert_eq!(v["count"], 1, "2 小时前的点不该出现在 1h 里");
        assert!(v["summary"]["cpu_max"].as_f64().unwrap() < 50.0);
    }

    /// M19-01：每个 point 带四个 IO 字段；summary 不加（读数带放不下）。
    #[tokio::test]
    async fn points_include_io_fields_summary_does_not() {
        let st = state("metrics-io");
        let bucket = ((time::now_secs() - 60) / 60) * 60;
        let mut s = sample(bucket + 1, 10.0);
        s.net_rx = 1_048_576;
        s.net_tx = 524_288;
        s.disk_read = 4096;
        s.disk_write = 8_388_608;
        st.db.insert_metric(&s).unwrap();

        let v = call(st, Some("1h")).await.unwrap();
        let p = &v["points"][0];
        assert_eq!(p["net_rx"].as_u64(), Some(1_048_576));
        assert_eq!(p["net_tx"].as_u64(), Some(524_288));
        assert_eq!(p["disk_read"].as_u64(), Some(4096));
        assert_eq!(p["disk_write"].as_u64(), Some(8_388_608));

        assert!(
            v["summary"].get("net_rx_avg").is_none(),
            "summary 不应增加 IO 字段"
        );
        assert!(v["summary"].get("disk_write_avg").is_none());
    }

    /// 升级前的点四列是 0：序列化成数字 0，而不是 null 或缺字段。
    #[tokio::test]
    async fn zero_io_points_serialize_as_numbers() {
        let st = state("metrics-io-default");
        let bucket = ((time::now_secs() - 60) / 60) * 60;
        st.db.insert_metric(&sample(bucket + 1, 5.0)).unwrap();

        let v = call(st, Some("1h")).await.unwrap();
        let p = &v["points"][0];
        for key in ["net_rx", "net_tx", "disk_read", "disk_write"] {
            assert_eq!(p[key].as_u64(), Some(0), "{key} 应为数字 0");
            assert!(!p[key].is_null(), "{key} 不能序列化成 null");
        }
    }
}
