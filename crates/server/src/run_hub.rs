//! 运行中的进度事件集线器。
//!
//! 每个活着的执行一个 `RunLive` 条目：已经发生的事件（用于重放）和一个
//! 广播通道（用于跟随）。运行结束后条目保留 10 分钟，让晚到的订阅者还能
//! 看到完整过程；再之后走数据库 snapshot。

use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use zaobot_playbook::CancelToken;

/// 单个运行保留的事件上限。超出丢最旧的（`step_output` 将来会先丢）。
pub const MAX_EVENTS: usize = 2000;
/// 广播通道容量。订阅者跟不上时收到 `Lagged`，由路由端发 resync 后结束。
pub const CHANNEL_CAP: usize = 256;
/// 结束后的条目保留时长。
pub const RETAIN: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct RunHub {
    inner: Mutex<HashMap<String, Arc<RunLive>>>,
}

impl RunHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, run_id: &str) -> Arc<RunLive> {
        let live = Arc::new(RunLive::new());
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(run_id.to_string(), live.clone());
        live
    }

    pub fn get(&self, run_id: &str) -> Option<Arc<RunLive>> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(run_id)
            .cloned()
    }

    /// 未结束的条目数。`queued` 的运行也算在内——它还没结束。
    pub fn active_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|l| !l.is_done())
            .count()
    }

    /// 回收结束超过 10 分钟的条目。没结束的永远不动。
    pub fn sweep(&self, now: Instant) {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, live| match live.done_at() {
                Some(t) => !now.checked_duration_since(t).is_some_and(|d| d >= RETAIN),
                None => true,
            });
    }
}

pub struct RunLive {
    inner: Mutex<Live>,
}

struct Live {
    events: VecDeque<Value>,
    tx: broadcast::Sender<Value>,
    done: bool,
    done_at: Option<Instant>,
    cancel: CancelToken,
}

impl RunLive {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(CHANNEL_CAP);
        Self {
            inner: Mutex::new(Live {
                events: VecDeque::new(),
                tx,
                done: false,
                done_at: None,
                cancel: CancelToken::default(),
            }),
        }
    }

    pub fn emit(&self, event: Value) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.events.len() >= MAX_EVENTS {
            g.events.pop_front();
        }
        g.events.push_back(event.clone());
        // 没有订阅者时 send 会失败，这不算错误。
        let _ = g.tx.send(event);
    }

    /// **同一把锁里**取历史快照并订阅广播。
    ///
    /// 分两次取会漏事件或重复事件：快照之后、订阅之前 emit 的事件既不在
    /// 快照里也到不了新接收端。`emit` 也在同一把锁里写历史 + 发送，
    /// 所以任一事件要么在快照里，要么在接收端，恰好一次。
    pub fn subscribe(&self) -> (Vec<Value>, broadcast::Receiver<Value>) {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (g.events.iter().cloned().collect(), g.tx.subscribe())
    }

    pub fn cancel_token(&self) -> CancelToken {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel
            .clone()
    }

    pub fn finish(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.done {
            g.done = true;
            g.done_at = Some(Instant::now());
        }
    }

    pub fn is_done(&self) -> bool {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).done
    }

    fn done_at(&self) -> Option<Instant> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).done_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn n(v: i64) -> Value {
        json!({ "type": "step_started", "index": v })
    }

    /// 先 emit 三条再 subscribe：历史里有三条；之后的从接收端拿到。
    #[tokio::test]
    async fn subscribe_sees_history_then_follows() {
        let hub = RunHub::new();
        let live = hub.register("r1");
        for i in 0..3 {
            live.emit(n(i));
        }

        let (history, mut rx) = live.subscribe();
        assert_eq!(history.len(), 3);
        assert_eq!(history[2]["index"], 2);

        live.emit(n(3));
        let got = rx.recv().await.unwrap();
        assert_eq!(got["index"], 3, "subscribe 之后的事件必须从接收端到达");
        assert_eq!(hub.active_count(), 1);
    }

    /// 并发：一边不停 emit 1000 条，一边在中途 subscribe，
    /// 「历史 + 收到的」恰好是 1000 条、无重复无缺失。
    #[tokio::test]
    async fn concurrent_subscribe_loses_and_duplicates_nothing() {
        let hub = RunHub::new();
        let live = hub.register("race");

        let (history, mut rx) = live.subscribe();
        let collector = tokio::spawn(async move {
            let mut got = Vec::new();
            loop {
                match rx.recv().await {
                    Ok(v) => {
                        let end = v["type"] == "end";
                        got.push(v);
                        if end {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        panic!("广播通道丢了 {n} 条")
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            got
        });

        let emitter = {
            let live = live.clone();
            tokio::spawn(async move {
                for i in 0..1000 {
                    live.emit(n(i));
                    tokio::task::yield_now().await;
                }
                live.emit(json!({ "type": "end" }));
            })
        };
        emitter.await.unwrap();
        let followed = collector.await.unwrap();

        let mut all = history;
        all.extend(followed);
        let mut seen: Vec<i64> = all.iter().filter_map(|v| v["index"].as_i64()).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..1000).collect::<Vec<_>>(), "不能缺也不能重");
        assert_eq!(all.iter().filter(|v| v["type"] == "end").count(), 1);
    }

    /// 历史有界：超过 2000 条时只留最新的 2000 条。
    #[tokio::test]
    async fn history_is_bounded() {
        let hub = RunHub::new();
        let live = hub.register("bounded");
        for i in 0..(MAX_EVENTS as i64 + 10) {
            live.emit(n(i));
        }
        let (history, _rx) = live.subscribe();
        assert_eq!(history.len(), MAX_EVENTS);
        assert_eq!(history[0]["index"], 10, "最旧的 10 条应当被丢掉");
        assert_eq!(history[MAX_EVENTS - 1]["index"], MAX_EVENTS as i64 + 9);
    }

    /// sweep 回收结束超过 10 分钟的，不动没结束的。
    #[test]
    fn sweep_recycles_only_old_finished_runs() {
        let hub = RunHub::new();
        let finished = hub.register("finished");
        finished.finish();
        let active = hub.register("active");

        // 时间还没到 10 分钟：都不能回收
        hub.sweep(Instant::now());
        assert!(hub.get("finished").is_some());

        // 快进 601 秒：结束的走，没结束的留下
        hub.sweep(Instant::now() + Duration::from_secs(601));
        assert!(
            hub.get("finished").is_none(),
            "结束超过 10 分钟的条目应被回收"
        );
        assert!(hub.get("active").is_some(), "没结束的条目不能动");
        assert!(!active.is_done());
    }
}
