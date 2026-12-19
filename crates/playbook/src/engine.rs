//! 执行引擎：校验参数 → 逐步渲染 → 调动作 → 记录 → 失败策略。
//!
//! 引擎不管并发。串行化由上层（HTTP 层的信号量）负责——
//! 这样 `Engine` 就是纯函数式的：同样的剧本 + 同样的参数 = 同样的步骤序列，
//! 单测不需要起服务器。

use crate::actions::{Action, StepOutput};
use crate::guard::{self, Ownership};
use crate::model::{OnError, ParamKind, Playbook};
use crate::on_disk;
use crate::vars::{self, Scope};
use crate::{PlaybookError, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use zaobot_dbadmin::{Client as DbClient, Engine as DbEngine};
use zaobot_tools::{AbsPath, CommandRunner};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Ok,
    Failed,
    DryRun,
    /// 被人中止。已完成的步骤已按失败路径回滚。
    Cancelled,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Ok => "ok",
            RunStatus::Failed => "failed",
            RunStatus::DryRun => "dry_run",
            RunStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct StepReport {
    pub id: String,
    pub name: String,
    pub action: String,
    /// ok | failed | skipped
    pub status: String,
    pub duration_ms: u64,
    pub text: String,
    /// 预演时这步的断言被推迟到真跑（`origin: output` 的 `require_path`）。
    /// 状态是 ok，但**这一步在本次预演里没有验证任何东西**。
    /// 前端要据此给视觉标记——否则「一堆绿」会让人以为全都验过了。
    ///
    /// 刻意不加 `skip_serializing_if`：前端要显式拿到 `false`，
    /// 「字段缺失」和「不是 deferred」是两件事。
    pub deferred: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    pub status: RunStatus,
    pub dry_run: bool,
    pub steps: Vec<StepReport>,
    /// 失败后按逆序执行的补偿动作。空数组表示没有回滚，或不需要回滚。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rollbacks: Vec<StepReport>,
    pub started_at: i64,
    pub finished_at: i64,
}

/// `Started` 事件里的一次性步骤清单：前端先把整条轨画出来，再随事件点亮。
#[derive(Debug, Clone, Serialize)]
pub struct StepInfo {
    pub id: String,
    pub name: String,
    pub action: String,
}

#[derive(Debug, Clone)]
pub enum RunEvent {
    Started { steps: Vec<StepInfo> },
    StepStarted { index: usize },
    StepFinished { index: usize, report: StepReport },
    RollbackFinished { report: StepReport },
}

/// 运行观察者。
///
/// 回调是**同步的**，并且就在引擎所在的任务里被调用。实现方只应做轻量的
/// 记录、转发或一次小的数据库写入；不要在里面做阻塞 IO 或重活，
/// 否则会拖慢整个步骤循环。
pub trait RunObserver: Send + Sync {
    fn on_event(&self, ev: RunEvent);
}

/// 中止信号。克隆后共享同一个状态。
#[derive(Clone, Default)]
pub struct CancelToken {
    flag: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl CancelToken {
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// 已经取消时立刻返回。
    ///
    /// `Notified::enable` 先登记兴趣再复查标志：否则「复查为 false」与
    /// 「`notify_waiters` 在注册之前发生」之间会丢一次唤醒，等一个永远不会
    /// 再来的通知。
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

#[derive(Default)]
pub struct RunCtl {
    pub observer: Option<Arc<dyn RunObserver>>,
    pub cancel: CancelToken,
}

/// 敏感值的清洗器（B-03 / M17-02）。
///
/// 值列表来自 `Playbook::sensitive_values`（`sensitive: true` 与 `kind: secret`
/// 都算），按长度从长到短替换：一个口令是另一个的前缀时，先替换短的会留下残片。
///
/// 引擎在报告离开之前用它清洗 `StepReport` 的 `text` / `error` / `plan`；
/// server 层用同一个类型清洗 `params_json`、审计 detail 与 SSE payload。
/// 这不是结构化清洗——是没有办法精确识别「输出里的哪一段是口令」时的
/// 精确子串替换，已知弱点见任务书（编码变换后会漏）。
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    values: Vec<String>,
    names: Vec<String>,
}

impl Redactor {
    /// 按剧本定义与参数表构造。`provided` 是**已解析**的参数表（含默认值）。
    pub fn for_playbook(pb: &Playbook, provided: &BTreeMap<String, String>) -> Self {
        Self::new(pb.sensitive_values(provided), pb.sensitive_names())
    }

    /// 只有值、没有参数名：观察者/草稿层拿到的旧值列表用这个入口。
    pub fn from_values(values: Vec<String>) -> Self {
        Self::new(values, Vec::new())
    }

    /// 值列表由调用方扩充（例如把 JSON 敏感值拆成叶子串），参数名仍来自剧本。
    pub fn with_names(values: Vec<String>, names: Vec<&str>) -> Self {
        Self::new(values, names)
    }

    fn new(values: Vec<String>, names: Vec<&str>) -> Self {
        let mut seen = std::collections::BTreeSet::new();
        let mut values: Vec<String> = values
            .into_iter()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && seen.insert(v.clone()))
            .collect();
        values.sort_by_key(|a| std::cmp::Reverse(a.len()));
        Self {
            values,
            names: names.into_iter().map(str::to_string).collect(),
        }
    }

    pub fn values(&self) -> &[String] {
        &self.values
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// 精确子串替换为 `<redacted>`。
    pub fn redact_text(&self, text: &str) -> String {
        let mut out = text.to_string();
        for value in &self.values {
            out = out.replace(value.as_str(), "<redacted>");
        }
        out
    }

    /// 落库/进审计前清洗参数表：敏感键的值换成 `<redacted>`，其余原样。
    pub fn redact_params(&self, provided: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut out = provided.clone();
        for name in &self.names {
            if out.contains_key(name) {
                out.insert(name.clone(), "<redacted>".to_string());
            }
        }
        out
    }

    /// 报告里的三个文本出口。回滚报告与普通步骤报告共用。
    pub fn redact_report(&self, report: &mut StepReport) {
        report.text = self.redact_text(&report.text);
        if let Some(error) = &report.error {
            report.error = Some(self.redact_text(error));
        }
        for line in &mut report.plan {
            *line = self.redact_text(line);
        }
    }

    /// 递归清洗 JSON 的每个字符串叶子（SSE / 草稿 / 参数表）。
    pub fn redact_json(&self, value: &mut serde_json::Value) {
        match value {
            serde_json::Value::String(s) => *s = self.redact_text(s),
            serde_json::Value::Array(items) => items.iter_mut().for_each(|v| self.redact_json(v)),
            serde_json::Value::Object(map) => map.values_mut().for_each(|v| self.redact_json(v)),
            _ => {}
        }
    }
}

fn emit(ctl: &RunCtl, ev: RunEvent) {
    if let Some(o) = &ctl.observer {
        o.on_event(ev);
    }
}

/// 数据库连接解析器（M17-04）。
///
/// 剧本动作拿不到 core 的数据库，也不能读主密钥。`db_*` 动作只声明
/// `connection`（`local` 或 `db_connections.id`），真正的连接参数由 server
/// 实现本 trait 后注入：`local` 是本机 socket / peer，其它 id 查库并解密。
///
/// `engine` 为 `Some` 时表示调用方要求这个引擎（动作的 `engine` 参数）；
/// 解析器必须校验连接的类型一致。为 `None` 时表示调用方不知道类型
/// （Agent 工具只拿到 connection id），由解析器按存储的 engine 决定。
///
/// 返回的是已经可用的 [`DbClient`]：凭证在返回前解密，口令只活在内存里。
pub trait DbConnResolver: Send + Sync {
    fn resolve(&self, id: &str, engine: Option<DbEngine>) -> std::result::Result<DbClient, String>;
}

pub struct Engine {
    runner: Arc<dyn CommandRunner>,
    /// 写入边界。`RwLock` 是因为纳管/解除纳管要立刻生效，
    /// 而 `Engine` 是 `Arc` 共享的、拿不到 `&mut self`。
    ///
    /// 用 `std::sync::RwLock` 而不是 tokio 的：读锁只在校验那一瞬间持有，
    /// 不跨 await，没必要引入异步锁。
    guard: std::sync::RwLock<Ownership>,
    /// 引擎注入的内置变量（`zaobot.*`）。与 `guard` 同一模式：`Engine` 是
    /// `Arc` 共享的，纳管后要立刻改。**只放白名单里的几个值**，不做通配。
    zaobot: std::sync::RwLock<BTreeMap<String, String>>,
    /// 数据库连接解析器。生产由 server 注入；单元测试不注入，
    /// 此时 `db_*` 动作只接受 `connection: local`（本机默认）。
    db_conns: std::sync::RwLock<Option<Arc<dyn DbConnResolver>>>,
    /// 进程受控动作使用的 `/proc` 根。生产不设置（= `/proc`）；
    /// 测试可指向 fake 目录，避免真实读宿主进程表或误发信号。
    proc_root: std::sync::RwLock<Option<std::path::PathBuf>>,
}

impl Engine {
    /// 默认不设组件白名单/禁区（宿主敏感路径仍由 P0 拒绝）。只适合测试与
    /// 没有守护需求的场景；生产路径请 `AppState` 创建后立刻
    /// `set_ownership(Ownership::pending())`，扫描完成再换成真实边界。
    pub fn new(runner: Arc<dyn CommandRunner>) -> Self {
        Self {
            runner,
            guard: std::sync::RwLock::new(Ownership::permissive()),
            zaobot: std::sync::RwLock::new(BTreeMap::new()),
            db_conns: std::sync::RwLock::new(None),
            proc_root: std::sync::RwLock::new(None),
        }
    }

    /// 测试用：把进程受控动作的 `/proc` 根指向 fake 目录。
    pub fn set_proc_root(&self, root: impl Into<std::path::PathBuf>) {
        match self.proc_root.write() {
            Ok(mut g) => *g = Some(root.into()),
            Err(p) => *p.into_inner() = Some(root.into()),
        }
    }

    fn proc_root(&self) -> Option<std::path::PathBuf> {
        match self.proc_root.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// 注入数据库连接解析器。`AppState::assemble` 调用一次。
    pub fn set_db_resolver(&self, resolver: Arc<dyn DbConnResolver>) {
        match self.db_conns.write() {
            Ok(mut g) => *g = Some(resolver),
            Err(p) => *p.into_inner() = Some(resolver),
        }
    }

    /// 当前解析器。Agent 工具用它构造只读清单客户端。
    pub fn db_resolver(&self) -> Option<Arc<dyn DbConnResolver>> {
        match self.db_conns.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// 注入一个 `zaobot.*` 内置变量。未注入的名字在渲染时是错误（fail-closed）。
    pub fn set_zaobot_value(&self, key: &str, value: impl Into<String>) {
        let mut m = match self.zaobot.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        m.insert(key.to_string(), value.into());
    }

    /// 组件被解除纳管后要撤掉对应变量——留着旧路径会让剧本写进一个
    /// 面板已经不管的文件。
    pub fn remove_zaobot_value(&self, key: &str) {
        let mut m = match self.zaobot.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        m.remove(key);
    }

    pub fn zaobot_value(&self, key: &str) -> Option<String> {
        match self.zaobot.read() {
            Ok(m) => m.get(key).cloned(),
            Err(p) => p.into_inner().get(key).cloned(),
        }
    }

    fn zaobot_snapshot(&self) -> BTreeMap<String, String> {
        match self.zaobot.read() {
            Ok(m) => m.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    pub fn set_ownership(&self, o: Ownership) {
        match self.guard.write() {
            Ok(mut g) => *g = o,
            Err(p) => *p.into_inner() = o,
        }
    }

    pub fn ownership(&self) -> Ownership {
        match self.guard.read() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    /// 只校验参数、不执行。创建定时计划时用它：
    /// 参数拼错了要在保存那一刻就报，而不是等第一次触发才失败。
    pub fn check_params(
        pb: &Playbook,
        provided: BTreeMap<String, String>,
    ) -> Result<BTreeMap<String, String>> {
        resolve_params(pb, provided)
    }

    /// 按剧本定义与参数表构造清洗器。server 层用它清洗 `runs.params`、
    /// 审计 detail 与 SSE，与引擎内部用的是同一个类型、同一份值列表。
    pub fn redactor(pb: &Playbook, provided: &BTreeMap<String, String>) -> Redactor {
        Redactor::for_playbook(pb, provided)
    }

    /// 回滚动作与主步骤共用同一套边界（C2c）。
    ///
    /// 回滚曾直接 `execute_with`，能绕过 compose 根校验、on-disk 复检和
    /// 写入边界。它执行的是「撤销」，但仍然是写：同样 fail-closed。
    async fn rollback_preflight(
        &self,
        action: Action,
        action_name: &str,
        args: &mut BTreeMap<String, String>,
    ) -> std::result::Result<(), String> {
        // 与主步骤一致：应用动作的 data_dir 只能来自面板。
        if matches!(
            action,
            Action::AppDeploy
                | Action::AppDestroy
                | Action::AppStart
                | Action::AppStop
                | Action::AppUpdate
        ) {
            let dir = self
                .zaobot_value("data_dir")
                .filter(|d| !d.trim().is_empty())
                .ok_or_else(|| {
                    "面板尚未配置数据目录（zaobot.data_dir）：回滚动作以「未配置」安全失败。"
                        .to_string()
                })?;
            args.insert("data_dir".to_string(), dir);
        }

        let compose_root = if matches!(
            action,
            Action::ComposeUp | Action::ComposeDown | Action::ComposePull
        ) {
            let root = self
                .zaobot_value("compose_root")
                .filter(|r| !r.trim().is_empty())
                .ok_or_else(|| {
                    "面板尚未配置 compose 根（<data_dir>/compose）：回滚动作以「未配置」安全失败。"
                        .to_string()
                })?;
            validate_compose_args(&root, args, false)?;
            Some(root)
        } else {
            None
        };

        if matches!(action, Action::ComposeUp | Action::ComposePull) {
            let root = compose_root.unwrap_or_default();
            let project = args.get("project").cloned().unwrap_or_default();
            let file = args.get("file").cloned().unwrap_or_default();
            let allow_host = allow_host_requested(args);
            tokio::task::spawn_blocking(move || {
                if allow_host {
                    on_disk::check_host_compose_on_disk(&project, &file, false)
                } else {
                    on_disk::check_compose_on_disk(&root, &project, &file, false)
                }
            })
            .await
            .map_err(|e| format!("compose 内容复检任务异常退出：{e}"))??;
        }

        // app_start / app_update 都会复用盘上的实例 compose，回滚路径同样复检。
        if matches!(action, Action::AppStart | Action::AppUpdate) {
            let data_dir = args.get("data_dir").cloned().unwrap_or_default();
            let app = args.get("app").cloned().unwrap_or_default();
            if !app.trim().is_empty() {
                let instance = args
                    .get("instance")
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| app.clone());
                tokio::task::spawn_blocking(move || {
                    on_disk::check_app_on_disk(&data_dir, &app, &instance, false)
                })
                .await
                .map_err(|e| format!("compose 内容复检任务异常退出：{e}"))??;
            }
        }

        // 写入边界：回滚覆盖 written_paths 的全部写动作（敏感宿主路径尤其）。
        let verdict = {
            let g = match self.guard.read() {
                Ok(g) => g,
                Err(p) => p.into_inner(),
            };
            let touched = guard::written_paths(action_name, args);
            g.check_all_with(action_name, touched.iter())
        };
        if !verdict.is_allowed() {
            return Err(verdict.message());
        }
        Ok(())
    }

    /// 跑一遍。结构性错误（参数不合法）返回 Err；
    /// 步骤失败写进报告，因为「哪一步挂了」本身就是要给用户看的结果。
    pub async fn run(
        &self,
        pb: &Playbook,
        provided: BTreeMap<String, String>,
        dry: bool,
    ) -> Result<RunResult> {
        let ctl = RunCtl::default();
        self.run_with(pb, provided, dry, &ctl).await
    }

    /// 带观察者与中止信号跑一遍。`run` 就是 `RunCtl::default()` 的委托。
    pub async fn run_with(
        &self,
        pb: &Playbook,
        provided: BTreeMap<String, String>,
        dry: bool,
        ctl: &RunCtl,
    ) -> Result<RunResult> {
        pb.validate()?;
        let params = resolve_params(pb, provided)?;
        // 清洗器在参数解析之后立刻构造：报告的每个出口（预演计划、错误文本、
        // 步骤输出）都要过它，观察者拿到的已经是干净的报告。
        let redactor = Redactor::for_playbook(pb, &params);
        let clean = |mut report: StepReport| {
            redactor.redact_report(&mut report);
            report
        };

        // 前置条件。放在参数校验之后、任何动作之前：
        // 不满足就直接结束，不要跑完七步再在第八步告诉你少了个前提。
        if let Some(kind) = &pb.requires.adopted {
            let o = self.ownership();
            if o.is_pending() {
                return Err(PlaybookError::Invalid(
                    "环境探测尚未完成，稍后再执行（面板还没弄清这台机器上有什么）".into(),
                ));
            }
            if !o.is_adopted(kind) {
                return Err(PlaybookError::Invalid(format!(
                    "这个剧本要求先纳管 {kind}。去「环境」页点纳管，再回来执行——\
                     否则配置会写到一个 nginx 根本不读的目录里，看着成功实际没生效。"
                )));
            }
        }

        let started_at = now_secs();
        let mut scope = Scope::new(params);
        scope.zaobot = self.zaobot_snapshot();
        // 解析器在整次运行期间固定：`db_*` 动作与回滚都从同一份注入里取。
        let db_conns = self.db_resolver();
        // fake `/proc` 根同样在整次运行期间固定（测试注入）。
        let proc_root = self.proc_root();
        let mut steps: Vec<StepReport> = Vec::with_capacity(pb.steps.len());
        // 成功且有回滚声明的步骤，按完成顺序记录；失败时逆序补偿
        let mut undoable: Vec<String> = Vec::new();
        // 本 run 里成功的 file_write / env_write 落盘路径。**只用于预演的
        // on-disk 复检推迟**：compose_apply 的 dry 在写盘前就检查了新内容，
        // 随后的 pull/up 看到的是旧文件或同 run 将要覆盖的文件，不应拿旧内容
        // 误杀。真跑永远复检，不看这个集合（C2c）。
        let mut planned_writes: BTreeSet<PathBuf> = BTreeSet::new();
        let mut failed = false;
        let mut aborted = false;
        let mut cancelled = false;

        // 参数/前置条件都过了才有「步骤」可言，这里才发 Started。
        // 步骤名同样过清洗：自定义剧本可能把口令写进 name，事件离开引擎前不能漏。
        let step_infos: Vec<StepInfo> = pb
            .steps
            .iter()
            .map(|s| StepInfo {
                id: redactor.redact_text(&s.id),
                name: redactor.redact_text(if s.name.is_empty() { &s.id } else { &s.name }),
                action: redactor.redact_text(&s.action),
            })
            .collect();
        emit(ctl, RunEvent::Started { steps: step_infos });

        for (index, step) in pb.steps.iter().enumerate() {
            if aborted {
                let report = clean(skipped_report(
                    step,
                    if cancelled {
                        "执行已中止，未运行"
                    } else {
                        "前面的步骤失败，已跳过"
                    },
                ));
                emit(
                    ctl,
                    RunEvent::StepFinished {
                        index,
                        report: report.clone(),
                    },
                );
                steps.push(report);
                continue;
            }

            // 两步之间被中止：这一步还没开始，直接记 skipped，不去碰系统。
            if ctl.cancel.is_cancelled() {
                cancelled = true;
                failed = true;
                aborted = true;
                let report = clean(skipped_report(step, "执行已中止，未运行"));
                emit(
                    ctl,
                    RunEvent::StepFinished {
                        index,
                        report: report.clone(),
                    },
                );
                steps.push(report);
                continue;
            }

            emit(ctl, RunEvent::StepStarted { index });

            let action = Action::parse(&step.action)
                .ok_or_else(|| PlaybookError::Invalid(format!("未知动作 {}", step.action)))?;

            // compose 的 file 必须落在面板已知的 compose 根之下（ADR-015 决策三）。
            // 「根有没有配置」在渲染之前判：`{{ zaobot.compose_root }}` 未注入时
            // 渲染只会说「变量未配置」，而用户需要知道的是「引擎还没拿到 compose 根」。
            // M14-03 在启动时注入；在那之前 compose 剧本以「未配置」安全失败。
            let compose_root = if matches!(
                action,
                Action::ComposeUp
                    | Action::ComposeDown
                    | Action::ComposePull
                    | Action::ComposeCheck
            ) {
                match self
                    .zaobot_value("compose_root")
                    .filter(|r| !r.trim().is_empty())
                {
                    Some(root) => Some(root),
                    None => {
                        let data_dir = self
                            .zaobot_value("data_dir")
                            .filter(|d| !d.trim().is_empty())
                            .unwrap_or_else(|| "<data_dir>".to_string());
                        let report = clean(fail_report(
                            step,
                            &format!(
                                "面板尚未配置 compose 根（{data_dir}/compose）：引擎没有拿到 \
                                 compose_root，compose 剧本以「未配置」安全失败。"
                            ),
                            0,
                        ));
                        emit(
                            ctl,
                            RunEvent::StepFinished {
                                index,
                                report: report.clone(),
                            },
                        );
                        steps.push(report);
                        if step.on_error == OnError::Stop {
                            failed = true;
                            aborted = true;
                        }
                        continue;
                    }
                }
            } else {
                None
            };

            let mut rendered = match render_args(&step.args, &scope) {
                Ok(m) => m,
                Err(e) => {
                    let report = clean(fail_report(step, &e.to_string(), 0));
                    emit(
                        ctl,
                        RunEvent::StepFinished {
                            index,
                            report: report.clone(),
                        },
                    );
                    steps.push(report);
                    if step.on_error == OnError::Stop {
                        failed = true;
                        aborted = true;
                    }
                    continue;
                }
            };

            // 备份目录由 server 注入（M17-04）：前端与剧本都不拼路径。
            // ADR-018 决策七规定备份只能在面板固定目录里，所以这里**覆盖**
            // 已有的 `backup_dir`；未注入时动作退回自己的缺省值。
            if matches!(action, Action::DbDump | Action::DbRestore)
                && let Some(dir) = self
                    .zaobot_value("db_backup_dir")
                    .filter(|d| !d.trim().is_empty())
            {
                rendered.insert("backup_dir".to_string(), dir);
            }

            // 应用动作的 `data_dir` 由面板注入（C2c）：自定义剧本不能把它指到
            // 任意目录，再让 `app_start` / `app_update` 去读一份面板没写过的 compose。
            // 与 `backup_dir` 一样是**覆盖**，剧本里的值不生效。
            if matches!(
                action,
                Action::AppDeploy
                    | Action::AppDestroy
                    | Action::AppStart
                    | Action::AppStop
                    | Action::AppUpdate
            ) {
                match self
                    .zaobot_value("data_dir")
                    .filter(|d| !d.trim().is_empty())
                {
                    Some(dir) => {
                        rendered.insert("data_dir".to_string(), dir);
                    }
                    None => {
                        let report = clean(fail_report(
                            step,
                            "面板尚未配置数据目录（zaobot.data_dir）：应用动作以「未配置」安全失败。",
                            0,
                        ));
                        emit(
                            ctl,
                            RunEvent::StepFinished {
                                index,
                                report: report.clone(),
                            },
                        );
                        steps.push(report);
                        if step.on_error == OnError::Stop {
                            failed = true;
                            aborted = true;
                        }
                        continue;
                    }
                }
            }

            // compose 文件必须在 compose 根之下，且父目录名 == project。
            // 预演只做字形检查（文件由前一步 file_write 在真跑时才创建）；
            // 真跑要求文件存在并 canonicalize，软链逃逸在这一步被拆穿。
            if let Some(root) = &compose_root {
                if matches!(
                    action,
                    Action::ComposeUp | Action::ComposeDown | Action::ComposePull
                ) {
                    if let Err(msg) = validate_compose_args(root, &rendered, dry) {
                        let report = clean(fail_report(step, &msg, 0));
                        emit(
                            ctl,
                            RunEvent::StepFinished {
                                index,
                                report: report.clone(),
                            },
                        );
                        steps.push(report);
                        if step.on_error == OnError::Stop {
                            failed = true;
                            aborted = true;
                        }
                        continue;
                    }
                }

                // C2c：文件在盘上，内容也必须过 A 规则。pull 也会读配置、
                // 拉镜像；down 不检（停服/修复通道，坏项目必须能停）。
                if matches!(action, Action::ComposeUp | Action::ComposePull)
                    && let Err(msg) =
                        compose_on_disk_preflight(root, &rendered, dry, &planned_writes).await
                {
                    let report = clean(fail_report(step, &msg, 0));
                    emit(
                        ctl,
                        RunEvent::StepFinished {
                            index,
                            report: report.clone(),
                        },
                    );
                    steps.push(report);
                    if step.on_error == OnError::Stop {
                        failed = true;
                        aborted = true;
                    }
                    continue;
                }
            }

            // C2c：`app_start` / `app_update` 是复用实例磁盘 compose 的启动路径，
            // 同样必须在 docker 之前复检。实例的 data_dir 已由上面强制注入。
            if matches!(action, Action::AppStart | Action::AppUpdate) {
                let data_dir = rendered.get("data_dir").cloned().unwrap_or_default();
                let app = rendered.get("app").cloned().unwrap_or_default();
                if !app.trim().is_empty() {
                    let instance = rendered
                        .get("instance")
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| app.clone());
                    if let Err(msg) =
                        app_on_disk_preflight(&data_dir, &app, &instance, dry, &planned_writes)
                            .await
                    {
                        let report = clean(fail_report(step, &msg, 0));
                        emit(
                            ctl,
                            RunEvent::StepFinished {
                                index,
                                report: report.clone(),
                            },
                        );
                        steps.push(report);
                        if step.on_error == OnError::Stop {
                            failed = true;
                            aborted = true;
                        }
                        continue;
                    }
                }
            }

            // 写入边界：在动系统之前拦，而不是在事后解释。
            // 预演也要拦——预演说「能跑」而真跑被拒，比直接拒绝更糟。
            let verdict = {
                let g = match self.guard.read() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                let touched = guard::written_paths(&step.action, &rendered);
                g.check_all_with(&step.action, touched.iter())
            };
            if !verdict.is_allowed() {
                let report = clean(fail_report(step, &verdict.message(), 0));
                emit(
                    ctl,
                    RunEvent::StepFinished {
                        index,
                        report: report.clone(),
                    },
                );
                steps.push(report);
                if step.on_error == OnError::Stop {
                    failed = true;
                    aborted = true;
                }
                continue;
            }

            enum Outcome {
                Done(std::result::Result<StepOutput, String>),
                Timeout,
                Cancelled,
            }

            let t0 = Instant::now();
            let outcome = {
                let exec = action.execute_with(
                    &rendered,
                    &self.runner,
                    dry,
                    db_conns.as_ref(),
                    proc_root.as_deref(),
                );
                let deadline = tokio::time::sleep(Duration::from_secs(step.timeout_secs));
                tokio::pin!(exec);
                tokio::pin!(deadline);
                tokio::select! {
                    r = &mut exec => Outcome::Done(r),
                    _ = &mut deadline => Outcome::Timeout,
                    // 中止赢了就丢弃 exec：子进程随 future 一起被杀（M12-02 保证
                    // 杀的是整个进程组）。回滚不看中止信号，见下面的循环。
                    _ = ctl.cancel.cancelled() => Outcome::Cancelled,
                }
            };
            let duration_ms = t0.elapsed().as_millis() as u64;

            let report = match outcome {
                Outcome::Cancelled => {
                    // 中止 = 让当前步骤失败，走与普通失败完全相同的回滚路径。
                    // 这里刻意不看 on_error：中止是用户的决定，不是步骤自己的策略。
                    cancelled = true;
                    failed = true;
                    aborted = true;
                    clean(fail_report(step, "已中止", duration_ms))
                }
                Outcome::Timeout => {
                    let report = clean(fail_report(
                        step,
                        &format!("超时（{}s）", step.timeout_secs),
                        duration_ms,
                    ));
                    if step.on_error == OnError::Stop {
                        failed = true;
                        aborted = true;
                    }
                    report
                }
                Outcome::Done(Err(msg)) => {
                    let report = clean(fail_report(step, &msg, duration_ms));
                    if step.on_error == OnError::Stop {
                        failed = true;
                        aborted = true;
                    }
                    report
                }
                Outcome::Done(Ok(out)) => {
                    if step.rollback.is_some() {
                        undoable.push(step.id.clone());
                    }
                    // 预演的 compose on-disk 复检要知道「这份文件本 run 会写」。
                    // 预演里的写动作不落盘，只能记渲染后的词法路径；真跑按
                    // canonicalize 记（真跑本来就不看这个集合）。
                    if matches!(action, Action::FileWrite | Action::EnvWrite)
                        && let Some(path) = rendered.get("path")
                    {
                        let recorded = if dry {
                            normalize_lexical(path)
                        } else {
                            std::fs::canonicalize(path).unwrap_or_else(|_| normalize_lexical(path))
                        };
                        planned_writes.insert(recorded);
                    }
                    // `fields` 里 `deferred` 是字符串（BTreeMap<String, String>），不是布尔。
                    // 只有 `require_path` 的预演跳过会写它；其余动作一律 false。
                    let deferred = out
                        .fields
                        .get("deferred")
                        .map(|v| v == "true")
                        .unwrap_or(false);
                    // 先喂给后续步骤（真实值），再清洗**报告副本**：
                    // 上一步的输出可能含口令，但下一步仍然需要它来渲染。
                    scope.record_step(&step.id, out.fields.clone());
                    clean(StepReport {
                        id: step.id.clone(),
                        name: if step.name.is_empty() {
                            step.id.clone()
                        } else {
                            step.name.clone()
                        },
                        action: step.action.clone(),
                        status: "ok".into(),
                        duration_ms,
                        text: out.text,
                        deferred,
                        error: None,
                        plan: out.plan,
                    })
                }
            };
            emit(
                ctl,
                RunEvent::StepFinished {
                    index,
                    report: report.clone(),
                },
            );
            steps.push(report);
        }

        // on_error=continue 的失败只记在报告里，不改整体状态。
        // 「备份成功、清理旧份失败」不该显示成整次备份失败——用户看报告里那一行红字就够了。
        // 失败即回滚：逆序撤销已经生效的写步骤。
        // 预演不回滚——预演什么都没改。回滚过程本身不看中止信号：
        // 中止一次回滚没有任何合理的后续状态。
        let mut rollbacks = Vec::new();
        if failed && !dry {
            for id in undoable.iter().rev() {
                let Some(step) = pb.steps.iter().find(|s| &s.id == id) else {
                    continue;
                };
                let Some(rb) = &step.rollback else { continue };

                let t0 = Instant::now();
                let label = if step.name.is_empty() {
                    step.id.clone()
                } else {
                    step.name.clone()
                };

                let result = match Action::parse(&rb.action) {
                    None => Err(format!("未知回滚动作 {}", rb.action)),
                    Some(action) => match render_args(&rb.args, &scope) {
                        Err(e) => Err(e.to_string()),
                        Ok(mut args) => {
                            if matches!(action, Action::DbDump | Action::DbRestore)
                                && let Some(dir) = self
                                    .zaobot_value("db_backup_dir")
                                    .filter(|d| !d.trim().is_empty())
                            {
                                args.insert("backup_dir".to_string(), dir);
                            }
                            // C2c：回滚也是写。它曾直接 execute_with，能绕过
                            // compose 根、on-disk 复检与写入边界；现在与主步骤
                            // 走同一套 preflight（dry=false）。
                            match self.rollback_preflight(action, &rb.action, &mut args).await {
                                Ok(()) => {
                                    action
                                        .execute_with(
                                            &args,
                                            &self.runner,
                                            false,
                                            db_conns.as_ref(),
                                            proc_root.as_deref(),
                                        )
                                        .await
                                }
                                Err(msg) => Err(msg),
                            }
                        }
                    },
                };
                let duration_ms = t0.elapsed().as_millis() as u64;

                let report = match result {
                    Ok(out) => clean(StepReport {
                        id: format!("undo_{id}"),
                        name: format!("回滚 {label}"),
                        action: rb.action.clone(),
                        status: "rolled_back".into(),
                        duration_ms,
                        text: out.text,
                        // 回滚动作没有「推迟断言」的概念：它要么真做了、要么报错。
                        deferred: false,
                        error: None,
                        plan: out.plan,
                    }),
                    Err(msg) => clean(StepReport {
                        id: format!("undo_{id}"),
                        name: format!("回滚 {label}"),
                        action: rb.action.clone(),
                        status: "rollback_failed".into(),
                        duration_ms,
                        text: String::new(),
                        deferred: false,
                        error: Some(msg),
                        plan: vec![],
                    }),
                };
                emit(
                    ctl,
                    RunEvent::RollbackFinished {
                        report: report.clone(),
                    },
                );
                rollbacks.push(report);
            }
        }

        let status = if cancelled {
            RunStatus::Cancelled
        } else if failed {
            RunStatus::Failed
        } else if dry {
            RunStatus::DryRun
        } else {
            RunStatus::Ok
        };

        Ok(RunResult {
            status,
            dry_run: dry,
            steps,
            rollbacks,
            started_at,
            finished_at: now_secs(),
        })
    }
}

/// 词法规范化：消掉 `.` 与 `..`，不做 IO。
///
/// 预演时 compose 文件还不存在，不能 canonicalize；但「在不在 compose 根下」
/// 必须现在就判，所以先用纯路径段比较。真跑再加一次物理检查（canonicalize）。
pub(crate) fn normalize_lexical(raw: &str) -> std::path::PathBuf {
    use std::path::{Component, Path, PathBuf};
    let mut stack: Vec<std::ffi::OsString> = Vec::new();
    for c in Path::new(raw).components() {
        match c {
            Component::RootDir | Component::Prefix(_) => stack.clear(),
            Component::CurDir => {}
            Component::ParentDir => {
                stack.pop();
            }
            Component::Normal(s) => stack.push(s.to_os_string()),
        }
    }
    let mut out = PathBuf::from("/");
    for s in stack {
        out.push(s);
    }
    out
}

/// 主步骤 compose on-disk 复检。读取是同步 IO，放到 blocking 线程池。
///
/// 预演里若同一 run 的前序 `file_write` / `env_write` 命中这个文件，则推迟：
/// `compose_apply` 的第一步已经检查过将要写入的新内容，拿盘上的旧文件复检
/// 会误杀 redeploy。真跑永远复检（写盘之后再看一次，抓检查后被改盘）。
async fn compose_on_disk_preflight(
    root: &str,
    args: &BTreeMap<String, String>,
    dry: bool,
    planned: &BTreeSet<PathBuf>,
) -> std::result::Result<(), String> {
    let project = args.get("project").cloned().unwrap_or_default();
    let file = args.get("file").cloned().unwrap_or_default();
    if dry && planned.contains(&normalize_lexical(&file)) {
        return Ok(());
    }
    let allow_host = allow_host_requested(args);
    let root = root.to_string();
    tokio::task::spawn_blocking(move || {
        if allow_host {
            // 宿主项目没有面板根边界，但内容规则与面板项目完全相同：
            // allow_host 不能绕过 on-disk 复检。
            on_disk::check_host_compose_on_disk(&project, &file, dry)
        } else {
            on_disk::check_compose_on_disk(&root, &project, &file, dry)
        }
    })
    .await
    .map_err(|e| format!("compose 内容复检任务异常退出：{e}"))?
}

/// 主步骤 `app_start` / `app_update` 的 on-disk 复检，与 compose 同一套推迟规则。
async fn app_on_disk_preflight(
    data_dir: &str,
    app: &str,
    instance: &str,
    dry: bool,
    planned: &BTreeSet<PathBuf>,
) -> std::result::Result<(), String> {
    if dry {
        let compose = std::path::Path::new(data_dir)
            .join("apps")
            .join(instance)
            .join("compose.yaml");
        if let Some(file) = compose.to_str()
            && planned.contains(&normalize_lexical(file))
        {
            return Ok(());
        }
    }
    let (data_dir, app, instance) = (data_dir.to_string(), app.to_string(), instance.to_string());
    tokio::task::spawn_blocking(move || on_disk::check_app_on_disk(&data_dir, &app, &instance, dry))
        .await
        .map_err(|e| format!("compose 内容复检任务异常退出：{e}"))?
}

/// `allow_host` 参数解析。只有 `compose_up` / `compose_down` / `compose_pull`
/// 三个动作会把它交给 [`validate_compose_args`]；本函数不会被其他动作调用，
/// 所以别的动作即使写了这个参数也不会放宽任何边界。
fn allow_host_requested(args: &BTreeMap<String, String>) -> bool {
    matches!(
        args.get("allow_host")
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("true") | Some("1") | Some("yes") | Some("on")
    )
}

/// 宿主（`allow_host: true`）模式的路径规则。
///
/// 面板不接管文件，所以没有 compose 根边界；但以下规则**预演与真跑完全一致**：
/// - 必须是绝对路径（`AbsPath` 已保证）且以 `.yaml` / `.yml` 结尾；
/// - 文件必须真实存在，是普通文件，不能是软链（面板不跟随软链启动宿主项目）；
/// - 父目录 basename 必须等于 `project`——与动作层的同名项目守卫一起，
///   只操作「工作目录就是这个目录」的项目，不误伤另一个同名项目。
///
/// 内容复检（`.env` 控制键 + `check_untrusted_compose`）在
/// [`compose_on_disk_preflight`] / 回滚 preflight 里单独执行，allow_host
/// 不能绕过它。
fn validate_host_compose_args(
    project: &str,
    file: &str,
    file_n: &std::path::Path,
) -> std::result::Result<(), String> {
    let name = file_n.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let lower = name.to_ascii_lowercase();
    if !(lower.ends_with(".yaml") || lower.ends_with(".yml")) {
        return Err(format!(
            "宿主 Compose 配置必须是以 .yaml 或 .yml 结尾的文件：给定路径 {file}"
        ));
    }

    let parent = file_n
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if parent != project {
        return Err(format!(
            "宿主 Compose 文件的父目录名 `{parent}` 与 project `{project}` 不一致：\
             给定路径 {file}。宿主模式要求工作目录与项目同名，避免误伤另一个同名项目"
        ));
    }

    let meta = std::fs::symlink_metadata(file_n).map_err(|e| {
        format!(
            "宿主 Compose 文件不存在或不可读：{file}（{e}）。\
             宿主模式要求文件已存在，面板不会创建或移动它"
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "宿主 Compose 文件是软链：{file}。面板不跟随软链启动宿主项目，请指向真实文件"
        ));
    }
    if !meta.is_file() {
        return Err(format!("宿主 Compose 文件不是普通文件：{file}"));
    }

    // 「父目录名 == project」必须是物理事实，不能只看词法：`/srv/stack`
    // 可以是指向 `/etc/nginx` 的软链。canonicalize 后名字不同就拒绝。
    let lexical_parent = file_n.parent().unwrap_or_else(|| std::path::Path::new("/"));
    let parent_canon = std::fs::canonicalize(lexical_parent).map_err(|e| {
        format!(
            "宿主 Compose 目录不可用：{}（{e}）",
            lexical_parent.display()
        )
    })?;
    let canon_name = parent_canon
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if canon_name != project {
        return Err(format!(
            "宿主 Compose 文件的真实父目录名 `{canon_name}` 与 project `{project}` 不一致：\
             给定路径 {file}（父目录 {} canonicalize 后是 {}，可能是指向别处的软链）",
            lexical_parent.display(),
            parent_canon.display()
        ));
    }
    let file_canon = std::fs::canonicalize(file_n)
        .map_err(|e| format!("宿主 Compose 文件不可用：{file}（{e}）"))?;
    if file_canon.parent() != Some(parent_canon.as_path()) {
        return Err(format!(
            "宿主 Compose 文件 canonicalize 后不在真实父目录 {} 里：{file}",
            parent_canon.display()
        ));
    }
    Ok(())
}

/// `compose_*` 步骤执行前的路径校验。
///
/// 动作签名只有 `Args` 与 runner，拿不到 data_dir；`compose_root` 是 engine
/// 的 `zaobot.*` 变量，所以这一步只能放在这里。**预演也校验**：预演说「能跑」
/// 而真跑被拒，比直接拒绝更糟。差别只有一处——预演允许面板项目文件尚不存在。
fn validate_compose_args(
    root: &str,
    args: &BTreeMap<String, String>,
    dry: bool,
) -> std::result::Result<(), String> {
    let project = args
        .get("project")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少参数 `project`（或渲染后为空）".to_string())?;
    let file = args
        .get("file")
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "缺少参数 `file`（或渲染后为空）".to_string())?;

    let allow_host = allow_host_requested(args);
    let file_abs = AbsPath::new(file).map_err(|e| {
        if allow_host {
            format!("compose 文件不可用：给定路径 {file}：{e}")
        } else {
            format!("compose 文件不可用：给定路径 {file}（compose 根 {root}）：{e}")
        }
    })?;
    let file_n = normalize_lexical(file_abs.as_str());

    if allow_host {
        // 宿主项目不属于面板的 compose 根；预演与真跑走同一套规则。
        return validate_host_compose_args(project, file, &file_n);
    }

    let root_abs = AbsPath::new(root).map_err(|e| format!("compose 根不可用：{root}（{e}）"))?;
    let root_n = normalize_lexical(root_abs.as_str());

    if !file_n.starts_with(&root_n) {
        return Err(format!(
            "compose 文件必须由面板管理（{root}/<project>/）：给定路径 {file} 不在 compose 根之下"
        ));
    }
    let parent = file_n
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if parent != project {
        return Err(format!(
            "compose 文件的父目录名 `{parent}` 与 project `{project}` 不一致：\
             给定路径 {file}（compose 根 {root}）"
        ));
    }

    // 预演到这里就够了：文件可能由前一步 `file_write` 在真跑时才创建。
    if dry {
        return Ok(());
    }

    let root_canon = std::fs::canonicalize(root_abs.as_str())
        .map_err(|e| format!("compose 根不可用：{root}（{e}）"))?;
    let file_canon = std::fs::canonicalize(file_abs.as_str()).map_err(|e| {
        format!(
            "compose 文件不可用：给定路径 {file}（compose 根 {root}）：{e}。\
             真跑要求文件已存在，由前一步 file_write 写入"
        )
    })?;
    if !file_canon.starts_with(&root_canon) {
        return Err(format!(
            "compose 文件必须由面板管理（{root}/<project>/）：给定路径 {file} \
             canonicalize 后落在 {root} 之外（软链逃逸？）"
        ));
    }
    let parent = file_canon
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if parent != project {
        return Err(format!(
            "compose 文件的父目录名 `{parent}` 与 project `{project}` 不一致：\
             给定路径 {file}（compose 根 {root}）"
        ));
    }
    Ok(())
}

fn skipped_report(step: &crate::model::Step, text: &str) -> StepReport {
    StepReport {
        id: step.id.clone(),
        name: if step.name.is_empty() {
            step.id.clone()
        } else {
            step.name.clone()
        },
        action: step.action.clone(),
        status: "skipped".into(),
        duration_ms: 0,
        text: text.to_string(),
        deferred: false,
        error: None,
        plan: vec![],
    }
}

fn fail_report(step: &crate::model::Step, msg: &str, duration_ms: u64) -> StepReport {
    StepReport {
        id: step.id.clone(),
        name: if step.name.is_empty() {
            step.id.clone()
        } else {
            step.name.clone()
        },
        action: step.action.clone(),
        status: "failed".into(),
        duration_ms,
        text: String::new(),
        // 失败就是失败：没有「推迟到真跑」这回事，否则前端会把红的也标成未验。
        deferred: false,
        error: Some(msg.to_string()),
        plan: vec![],
    }
}

fn render_args(
    raw: &BTreeMap<String, String>,
    scope: &Scope,
) -> std::result::Result<BTreeMap<String, String>, PlaybookError> {
    let mut out = BTreeMap::new();
    for (k, v) in raw {
        out.insert(k.clone(), vars::render(v, scope)?);
    }
    Ok(out)
}

/// 参数表 = 声明的默认值 ← 用户传的值。
///
/// 两个刻意的严格：**必填缺失直接拒**、**传了没声明的参数也拒**。
/// 后者是为了让 `keeep: 7` 这种拼写错误当场暴露，而不是静默保留 7 份旧备份。
fn resolve_params(
    pb: &Playbook,
    provided: BTreeMap<String, String>,
) -> std::result::Result<BTreeMap<String, String>, PlaybookError> {
    for key in provided.keys() {
        if !pb.params.iter().any(|p| &p.name == key) {
            return Err(PlaybookError::Param(format!(
                "剧本 `{}` 没有参数 `{key}`",
                pb.id
            )));
        }
    }

    let mut out = pb.defaults();
    for (k, v) in provided {
        out.insert(k, v);
    }

    for p in &pb.params {
        let value = out.get(&p.name).cloned().unwrap_or_default();
        let value = value.trim().to_string();

        if value.is_empty() {
            if p.required {
                return Err(PlaybookError::Param(format!(
                    "参数 `{}` 是必填的（{}）",
                    p.name,
                    if p.label.is_empty() {
                        p.name.as_str()
                    } else {
                        p.label.as_str()
                    }
                )));
            }
            out.insert(p.name.clone(), String::new());
            continue;
        }

        if value.chars().count() > 256 * 1024 {
            return Err(PlaybookError::Param(format!("参数 `{}` 过长", p.name)));
        }

        match p.kind {
            ParamKind::Path => {
                AbsPath::new(&value)
                    .map_err(|e| PlaybookError::Param(format!("参数 `{}`：{e}", p.name)))?;
            }
            ParamKind::Int => {
                value.parse::<i64>().map_err(|_| {
                    PlaybookError::Param(format!("参数 `{}` 需要整数，收到 `{value}`", p.name))
                })?;
            }
            ParamKind::Domain => {
                let lower = value.to_ascii_lowercase();
                if !is_domain(&lower) {
                    return Err(PlaybookError::Param(format!(
                        "参数 `{}` 不是合法域名，收到 `{value}`",
                        p.name
                    )));
                }
                out.insert(p.name.clone(), lower);
                continue;
            }
            ParamKind::Unit => {
                zaobot_tools::UnitName::new(&value)
                    .map_err(|e| PlaybookError::Param(format!("参数 `{}`：{e}", p.name)))?;
            }
            ParamKind::Bool => {
                if !matches!(
                    value.to_ascii_lowercase().as_str(),
                    "1" | "0" | "true" | "false" | "yes" | "no" | "on" | "off"
                ) {
                    return Err(PlaybookError::Param(format!(
                        "参数 `{}` 需要布尔值，收到 `{value}`",
                        p.name
                    )));
                }
            }
            ParamKind::Choice => {
                // 候选为空时按普通文本处理：前端对「没有 options 的 choice」
                // 也是这么做的，两侧行为保持一致。
                if !p.options.is_empty() && !p.options.iter().any(|option| option.trim() == value) {
                    return Err(PlaybookError::Param(format!(
                        "参数 `{}` 只能是 {} 之一，收到 `{value}`",
                        p.name,
                        p.options.join(" / ")
                    )));
                }
            }
            ParamKind::Secret => {
                zaobot_dbadmin::Secret::parse(&value)
                    .map_err(|e| PlaybookError::Param(format!("参数 `{}`：{e}", p.name)))?;
            }
            ParamKind::String => {}
        }
        out.insert(p.name.clone(), value);
    }

    Ok(out)
}

/// 域名校验。比 RFC 宽松一点（不查 TLD 是否存在），但足以防止
/// 「用域名当文件名」时跳出目标目录。
pub fn is_domain(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    if s.starts_with('.') || s.ends_with('.') || s.contains("..") {
        return false;
    }
    s.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    })
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 只是一层转发：把动作输出里的字段透给上层（HTTP 层要存进报告）。
pub fn flatten(out: &StepOutput) -> BTreeMap<String, String> {
    out.fields.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn pb(yaml: &str) -> Playbook {
        Playbook::from_yaml(yaml).unwrap()
    }

    fn engine(m: MockRunner) -> Engine {
        let r: Arc<dyn CommandRunner> = Arc::new(m);
        Engine::new(r)
    }

    const TWO_STEPS: &str = r#"
id: demo
name: 演示
params:
  - name: dir
    kind: path
    required: true
    default: /tmp
steps:
  - id: look
    action: dir_stat
    args: { path: "{{ params.dir }}" }
  - id: echo
    action: file_stat
    args: { path: "{{ steps.look.path }}" }
"#;

    #[tokio::test]
    async fn zaobot_value_reaches_the_scope() {
        let e = engine(MockRunner::new());
        e.set_zaobot_value("data_dir", "/var/lib/zaobot");
        let yaml = r#"
id: zaobotvar
name: 内置变量
steps:
  - id: look
    action: file_write
    args: { path: "{{ zaobot.data_dir }}/waf/http.conf", content: "x" }
"#;
        let r = e.run(&pb(yaml), BTreeMap::new(), true).await.unwrap();
        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        assert_eq!(
            e.zaobot_value("data_dir").as_deref(),
            Some("/var/lib/zaobot")
        );
        assert!(!r.steps[0].plan.is_empty(), "渲染后的路径要进计划");
    }

    /// M17-04：`db_backup_dir` 由 server 注入，`db_dump` 的预演落在
    /// `<data_dir>/backups/db/<engine>`，剧本与前端都不拼路径。
    #[tokio::test]
    async fn db_backup_dir_is_injected_from_zaobot_value() {
        let e = engine(MockRunner::new());
        e.set_zaobot_value("db_backup_dir", "/srv/zaobot/backups/db");
        // 用真实内置剧本：`backup_dir` 已从参数表移除，路径只能来自 server。
        let playbook = crate::builtin::get("db_dump").unwrap();
        let params = BTreeMap::from([
            ("engine".to_string(), "mysql".to_string()),
            ("database".to_string(), "app".to_string()),
            ("connection".to_string(), "local".to_string()),
            ("dump_file".to_string(), "app-20261123.sql".to_string()),
        ]);
        let r = e.run(&playbook, params, true).await.unwrap();
        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        let plan = r.steps[0].plan.join("\n");
        assert!(
            plan.contains("/srv/zaobot/backups/db/mysql/app-20261123.sql"),
            "备份路径要来自注入值：{plan}"
        );
    }

    #[tokio::test]
    async fn unconfigured_zaobot_value_fails_before_any_action() {
        let e = engine(MockRunner::new());
        let yaml = r#"
id: zaobotmissing
name: 缺变量
steps:
  - id: look
    action: dir_stat
    args: { path: "{{ zaobot.nginx_include }}" }
"#;
        let r = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap();
        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("zaobot.nginx_include"), "{err}");
        assert!(err.contains("未配置"), "{err}");
    }

    #[tokio::test]
    async fn happy_path_records_step_outputs() {
        let e = engine(MockRunner::new().stub_ok("du", "4096\t/tmp"));
        let r = e.run(&pb(TWO_STEPS), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Ok);
        assert_eq!(r.steps.len(), 2);
        assert_eq!(r.steps[0].status, "ok");
        assert_eq!(r.steps[1].status, "ok");
        // 第二步用到了第一步的输出
        assert!(r.steps[1].text.contains("/tmp"), "{}", r.steps[1].text);
    }

    #[tokio::test]
    async fn failure_stops_and_marks_rest_skipped() {
        let yaml = r#"
id: demo
name: 演示
steps:
  - id: boom
    action: service_restart
    args: { unit: "nginx; rm -rf /" }
  - id: after
    action: file_stat
    args: { path: /tmp }
"#;
        let e = engine(MockRunner::new());
        let r = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed);
        assert_eq!(r.steps[0].status, "failed");
        assert_eq!(r.steps[1].status, "skipped");
    }

    #[tokio::test]
    async fn on_error_continue_keeps_going() {
        let yaml = r#"
id: demo
name: 演示
steps:
  - id: maybe
    action: service_restart
    args: { unit: "nginx; id" }
    on_error: continue
  - id: after
    action: file_stat
    args: { path: /tmp }
"#;
        let e = engine(MockRunner::new());
        let r = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.steps[0].status, "failed");
        assert_eq!(r.steps[1].status, "ok", "on_error=continue 要真的继续");
        assert_eq!(
            r.status,
            RunStatus::Ok,
            "被标记 continue 的失败不该让整次执行判死"
        );
    }

    #[tokio::test]
    async fn unknown_param_is_rejected() {
        let e = engine(MockRunner::new());
        let provided = BTreeMap::from([("keeep".to_string(), "7".to_string())]);
        let e2 = e.run(&pb(TWO_STEPS), provided, false).await.unwrap_err();
        assert!(e2.to_string().contains("没有参数"), "{e2}");
    }

    #[tokio::test]
    async fn required_param_must_be_present() {
        let yaml = r#"
id: demo
name: 演示
params:
  - name: unit
    required: true
steps:
  - id: s
    action: service_status
    args: { unit: "{{ params.unit }}" }
"#;
        let e = engine(MockRunner::new().stub_ok("systemctl", "ActiveState=active\n"));
        let err = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap_err();
        assert!(err.to_string().contains("必填"), "{err}");
    }

    #[tokio::test]
    async fn path_param_must_be_absolute() {
        let e = engine(MockRunner::new());
        let provided = BTreeMap::from([("dir".to_string(), "../../etc".to_string())]);
        let err = e.run(&pb(TWO_STEPS), provided, false).await.unwrap_err();
        assert!(err.to_string().contains("绝对路径"), "{err}");
    }

    #[tokio::test]
    async fn int_param_validated() {
        let yaml = r#"
id: demo
name: 演示
params:
  - name: keep
    kind: int
    default: "3"
steps:
  - id: s
    action: prune_files
    args: { dir: /tmp, pattern: "a-*.log", keep: "{{ params.keep }}" }
"#;
        let e = engine(MockRunner::new());
        let provided = BTreeMap::from([("keep".to_string(), "三".to_string())]);
        let err = e.run(&pb(yaml), provided, false).await.unwrap_err();
        assert!(err.to_string().contains("整数"), "{err}");
    }

    #[tokio::test]
    async fn dry_run_plans_writes_without_executing() {
        let yaml = r#"
id: demo
name: 演示
params:
  - name: dest
    kind: path
    default: /tmp/zaobot-engine-dry
steps:
  - id: prep
    action: mkdir_p
    args: { path: "{{ params.dest }}" }
  - id: restart
    action: service_restart
    args: { unit: nginx.service }
"#;
        let e = engine(MockRunner::new());
        let r = e.run(&pb(yaml), BTreeMap::new(), true).await.unwrap();

        assert_eq!(r.status, RunStatus::DryRun);
        assert!(r.dry_run);
        assert_eq!(r.steps[0].plan, vec!["mkdir -p /tmp/zaobot-engine-dry"]);
        assert!(!std::path::Path::new("/tmp/zaobot-engine-dry").exists());
        assert!(r.steps[1].plan[0].contains("systemctl restart"));
    }

    #[tokio::test]
    async fn step_timeout_is_enforced() {
        let yaml = r#"
id: demo
name: 演示
steps:
  - id: slow
    action: wait_active
    args: { unit: nginx, timeout_secs: 5 }
    timeout_secs: 1
"#;
        // is-active 永远返回 inactive → wait_active 会一直轮询，被 1s 超时打断
        let e = engine(MockRunner::new().stub_ok("systemctl", "inactive\n"));
        let r = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap();
        assert_eq!(r.steps[0].status, "failed");
        assert!(r.steps[0].error.as_ref().unwrap().contains("超时"));
    }

    // ---------------- `deferred` 从 StepOutput.fields 传到 StepReport ----------------
    //
    // 背景：预演里 `origin: output` 的 `require_path` 是**故意跳过**的，状态是 ok。
    // 这个标记原本只写在 `StepOutput.fields` 里，而 fields 只用于步骤间传变量、
    // 不进报告——前端于是拿到一串一模一样的绿。ADR-008 遗留问题第 1 条。

    const DEFERRED_STEP: &str = r#"
id: defer
name: 预演推迟
params:
  - name: p
    kind: path
    default: /tmp/zaobot-engine-deferred-probe.tar.gz
steps:
  - id: verify
    action: require_path
    args: { path: "{{ params.p }}", expect: file, origin: output }
"#;

    #[tokio::test]
    async fn deferred_flag_reaches_step_report() {
        let e = engine(MockRunner::new());
        let r = e
            .run(&pb(DEFERRED_STEP), BTreeMap::new(), true)
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::DryRun);
        assert_eq!(r.steps[0].status, "ok", "跳过断言不是失败");
        assert!(
            r.steps[0].deferred,
            "deferred 必须从 out.fields 传到 StepReport，否则前端分不清「验过的绿」和「没验的绿」"
        );
        assert!(r.steps[0].text.contains("未验证"), "{}", r.steps[0].text);
    }

    /// 反向：真跑时同一条断言是当真的，`deferred` 必须是 false。
    /// 少了这条，把 `deferred` 恒设成 true 也能过上面那条。
    #[tokio::test]
    async fn deferred_flag_is_false_on_real_run() {
        let file = std::env::temp_dir().join(format!(
            "zaobot-engine-deferred-real-{}.tar.gz",
            std::process::id()
        ));
        std::fs::write(&file, b"x").unwrap();

        let e = engine(MockRunner::new());
        let provided = BTreeMap::from([("p".to_string(), file.to_str().unwrap().to_string())]);
        let r = e.run(&pb(DEFERRED_STEP), provided, false).await.unwrap();

        assert_eq!(r.status, RunStatus::Ok, "{:?}", r.steps);
        assert_eq!(r.steps[0].status, "ok");
        assert!(
            !r.steps[0].deferred,
            "真跑是实打实验过的，不能标成 deferred"
        );

        let _ = std::fs::remove_file(&file);
    }

    // ---------------- 事件、观察者、中止 ----------------

    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct SlowRunner {
        delay: Duration,
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl CommandRunner for SlowRunner {
        async fn run(
            &self,
            _program: &str,
            _args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(CmdOutput::ok("active\n"))
        }
    }

    fn slow_engine(delay: Duration) -> (Arc<Engine>, Arc<SlowRunner>) {
        let runner = Arc::new(SlowRunner {
            delay,
            calls: Arc::new(AtomicUsize::new(0)),
        });
        let r: Arc<dyn CommandRunner> = runner.clone();
        let e = Engine::new(r);
        e.set_ownership(Ownership::permissive());
        (Arc::new(e), runner)
    }

    #[derive(Default)]
    struct Recorder {
        events: Mutex<Vec<RunEvent>>,
    }

    impl RunObserver for Recorder {
        fn on_event(&self, ev: RunEvent) {
            self.events
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(ev);
        }
    }

    fn recorder() -> (Arc<Recorder>, RunCtl) {
        let rec = Arc::new(Recorder::default());
        let observer: Arc<dyn RunObserver> = rec.clone();
        (
            rec,
            RunCtl {
                observer: Some(observer),
                cancel: CancelToken::default(),
            },
        )
    }

    struct CancelAfterStep {
        token: CancelToken,
        index: usize,
    }

    impl RunObserver for CancelAfterStep {
        fn on_event(&self, ev: RunEvent) {
            if let RunEvent::StepFinished { index, .. } = ev
                && index == self.index
            {
                self.token.cancel();
            }
        }
    }

    /// `run` 与 `run_with(默认 ctl)` 必须给出同一个结果。
    ///
    /// 用专门创建的空目录而不是 `/tmp` 本身：两次执行之间共享构建机往
    /// `/tmp` 增删文件会改变目录 metadata 大小，让这条与引擎无关的断言
    /// 随机变红（同一测试固定给 `du` 打桩，但 `file_stat` 读真实元数据）。
    #[tokio::test]
    async fn run_matches_run_with_default_ctl() {
        let dir =
            std::env::temp_dir().join(format!("zaobot-engine-run-with-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let provided = BTreeMap::from([("dir".to_string(), pstr(&dir))]);

        let e = engine(MockRunner::new().stub_ok("du", "4096\t/tmp"));
        let plain = e
            .run(&pb(TWO_STEPS), provided.clone(), false)
            .await
            .unwrap();
        let with = e
            .run_with(&pb(TWO_STEPS), provided, false, &RunCtl::default())
            .await
            .unwrap();

        assert_eq!(plain.status, with.status);
        assert_eq!(plain.dry_run, with.dry_run);
        assert_eq!(plain.steps.len(), with.steps.len());
        for (a, b) in plain.steps.iter().zip(with.steps.iter()) {
            assert_eq!(
                (&a.id, &a.status, &a.text, a.deferred),
                (&b.id, &b.status, &b.text, b.deferred)
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 事件序列：Started、每步一对 StepStarted/StepFinished，index 正确。
    #[tokio::test]
    async fn events_are_started_and_step_pairs() {
        let (rec, ctl) = recorder();
        let e = engine(MockRunner::new().stub_ok("du", "4096\t/tmp"));
        let r = e
            .run_with(&pb(TWO_STEPS), BTreeMap::new(), false, &ctl)
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Ok);

        let ev = rec.events.lock().unwrap().clone();
        assert_eq!(ev.len(), 5, "1 个 Started + 2 对步骤事件");
        assert!(
            matches!(&ev[0], RunEvent::Started { steps } if steps.len() == 2 && steps[0].id == "look")
        );
        assert!(matches!(ev[1], RunEvent::StepStarted { index: 0 }));
        assert!(
            matches!(&ev[2], RunEvent::StepFinished { index: 0, report } if report.status == "ok")
        );
        assert!(matches!(ev[3], RunEvent::StepStarted { index: 1 }));
        assert!(
            matches!(&ev[4], RunEvent::StepFinished { index: 1, report } if report.status == "ok")
        );
    }

    const FAIL_WITH_ROLLBACK: &str = r#"
id: evfail
name: 失败事件
steps:
  - id: a
    action: dir_stat
    args: { path: /tmp }
    rollback: { action: dir_stat, args: { path: /tmp } }
  - id: boom
    action: service_restart
    args: { unit: "nginx; id" }
  - id: after
    action: dir_stat
    args: { path: /tmp }
"#;

    /// 失败之后每一跳都有 StepFinished（skipped），每个回滚有 RollbackFinished。
    #[tokio::test]
    async fn failure_emits_skipped_and_rollback_events() {
        let (rec, ctl) = recorder();
        let e = engine(MockRunner::new().stub_ok("du", "4096\t/tmp"));
        let r = e
            .run_with(&pb(FAIL_WITH_ROLLBACK), BTreeMap::new(), false, &ctl)
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Failed);

        let ev = rec.events.lock().unwrap().clone();
        let finished: Vec<_> = ev
            .iter()
            .filter_map(|e| match e {
                RunEvent::StepFinished { index, report } => Some((*index, report.status.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            finished,
            vec![
                (0, "ok".to_string()),
                (1, "failed".to_string()),
                (2, "skipped".to_string()),
            ],
            "失败后的步骤也要发 StepFinished"
        );
        let rollbacks = ev
            .iter()
            .filter(|e| matches!(e, RunEvent::RollbackFinished { .. }))
            .count();
        assert_eq!(rollbacks, 1, "每个回滚动作都要发 RollbackFinished");
    }

    /// 预演不回滚，也就没有 RollbackFinished。
    #[tokio::test]
    async fn dry_run_emits_no_rollback_finished() {
        let (rec, ctl) = recorder();
        let e = engine(MockRunner::new());
        let _ = e
            .run_with(&pb(FAIL_WITH_ROLLBACK), BTreeMap::new(), true, &ctl)
            .await
            .unwrap();
        let ev = rec.events.lock().unwrap().clone();
        assert!(
            !ev.iter()
                .any(|e| matches!(e, RunEvent::RollbackFinished { .. })),
            "预演不产生 RollbackFinished"
        );
    }

    const CANCEL_PB: &str = r#"
id: slowcancel
name: 慢
steps:
  - id: one
    action: service_restart
    args: { unit: nginx.service }
    rollback: { action: service_restart, args: { unit: nginx.service } }
  - id: two
    action: service_restart
    args: { unit: nginx.service }
  - id: three
    action: dir_stat
    args: { path: /tmp }
"#;

    /// 步骤进行中中止：当前步 failed +「已中止」，之后 skipped，已完成步骤照常回滚。
    #[tokio::test]
    async fn cancel_during_step_fails_it_and_rolls_back() {
        let (e, _runner) = slow_engine(Duration::from_millis(80));
        let ctl = RunCtl::default();
        let token = ctl.cancel.clone();
        let p = pb(CANCEL_PB);

        let handle =
            tokio::spawn(
                async move { e.run_with(&p, BTreeMap::new(), false, &ctl).await.unwrap() },
            );
        tokio::time::sleep(Duration::from_millis(300)).await;
        token.cancel();

        let r = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.status, RunStatus::Cancelled);
        assert_eq!(r.steps[0].status, "ok");
        assert_eq!(r.steps[1].status, "failed");
        assert!(
            r.steps[1].error.as_deref().unwrap_or("").contains("已中止"),
            "当前步要写明中止：{:?}",
            r.steps[1].error
        );
        assert_eq!(r.steps[2].status, "skipped");
        assert_eq!(r.steps[2].text, "执行已中止，未运行");
        assert_eq!(r.rollbacks.len(), 1, "已完成的步骤必须照常回滚");
        assert_eq!(r.rollbacks[0].id, "undo_one");
        assert_eq!(r.rollbacks[0].status, "rolled_back");
    }

    const BETWEEN_STEPS_PB: &str = r#"
id: between
name: 两步之间
steps:
  - id: one
    action: dir_stat
    args: { path: /tmp }
    rollback: { action: dir_stat, args: { path: /tmp } }
  - id: two
    action: dir_stat
    args: { path: /tmp }
  - id: three
    action: dir_stat
    args: { path: /tmp }
"#;

    /// 两步之间中止：第二步起全部 skipped，回滚仍然执行。
    #[tokio::test]
    async fn cancel_between_steps_skips_the_rest_and_rolls_back() {
        let token = CancelToken::default();
        let observer: Arc<dyn RunObserver> = Arc::new(CancelAfterStep {
            token: token.clone(),
            index: 0,
        });
        let ctl = RunCtl {
            observer: Some(observer),
            cancel: token,
        };
        let e = engine(MockRunner::new().stub_ok("du", "4096\t/tmp"));
        let r = e
            .run_with(&pb(BETWEEN_STEPS_PB), BTreeMap::new(), false, &ctl)
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::Cancelled);
        assert_eq!(r.steps[0].status, "ok");
        assert_eq!(r.steps[1].status, "skipped");
        assert_eq!(r.steps[2].status, "skipped");
        assert_eq!(r.steps[1].text, "执行已中止，未运行");
        assert_eq!(r.rollbacks.len(), 1);
        assert_eq!(r.rollbacks[0].status, "rolled_back");
    }

    /// 回滚不被打断：回滚是慢动作，回滚期间再调一次 cancel，仍然全部跑完。
    #[tokio::test]
    async fn cancel_does_not_interrupt_rollback() {
        let token = CancelToken::default();
        let observer: Arc<dyn RunObserver> = Arc::new(CancelAfterStep {
            token: token.clone(),
            index: 0,
        });
        let ctl = RunCtl {
            observer: Some(observer),
            cancel: token.clone(),
        };
        let (e, _runner) = slow_engine(Duration::from_millis(40));
        let p = pb(CANCEL_PB);

        let extra = token.clone();
        let canceller = tokio::spawn(async move {
            // 第一步现在是 service_control：show + restart + is-active 三次命令，
            // 各 40ms，约 120ms；回滚同样是三次命令（约 120ms）。
            // 200ms 落在回滚执行期间，证明它不会被打断。
            tokio::time::sleep(Duration::from_millis(200)).await;
            extra.cancel();
        });
        let r = e.run_with(&p, BTreeMap::new(), false, &ctl).await.unwrap();
        canceller.await.unwrap();

        assert_eq!(r.status, RunStatus::Cancelled);
        assert_eq!(r.steps[1].status, "skipped");
        assert_eq!(r.rollbacks.len(), 1, "回滚不能被中止信号砍掉");
        assert_eq!(r.rollbacks[0].status, "rolled_back");
    }

    const CONTINUE_PB: &str = r#"
id: continue
name: 继续
steps:
  - id: maybe
    action: service_restart
    args: { unit: nginx.service }
    on_error: continue
  - id: after
    action: dir_stat
    args: { path: /tmp }
"#;

    /// `on_error: continue` 的步骤被中止时，不继续往下跑。
    #[tokio::test]
    async fn cancelled_continue_step_stops_the_run() {
        let (e, _runner) = slow_engine(Duration::from_millis(80));
        let ctl = RunCtl::default();
        let token = ctl.cancel.clone();
        let p = pb(CONTINUE_PB);

        let handle =
            tokio::spawn(
                async move { e.run_with(&p, BTreeMap::new(), false, &ctl).await.unwrap() },
            );
        tokio::time::sleep(Duration::from_millis(30)).await;
        token.cancel();

        let r = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.status, RunStatus::Cancelled);
        assert_eq!(r.steps[0].status, "failed");
        assert!(r.steps[0].error.as_deref().unwrap_or("").contains("已中止"));
        assert_eq!(r.steps[1].status, "skipped", "中止优先于 on_error");
    }

    /// `CancelToken`：取消前挂起、取消后返回；已取消时立刻返回；克隆共享状态。
    #[tokio::test]
    async fn cancel_token_wakes_and_is_shared() {
        let token = CancelToken::default();
        assert!(!token.is_cancelled());

        let waiter = token.clone();
        let joined = tokio::spawn(async move {
            waiter.cancelled().await;
            7
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!joined.is_finished(), "取消前 cancelled() 应当挂起");

        token.cancel();
        assert!(token.is_cancelled());
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), joined)
                .await
                .unwrap()
                .unwrap(),
            7
        );

        // 已经取消的 token 上 cancelled() 立刻返回。
        tokio::time::timeout(Duration::from_millis(50), token.cancelled())
            .await
            .expect("已取消的 token 不该继续等待");
    }

    // ---------------- M14-02 compose 根校验 ----------------

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "zaobot-engine-compose-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn pstr(p: &std::path::Path) -> String {
        p.to_str().unwrap().to_string()
    }

    fn compose_yaml(file: &str, project: &str) -> String {
        format!(
            r#"
id: composedemo
name: compose 演示
steps:
  - id: up
    action: compose_up
    args:
      project: "{project}"
      file: "{file}"
"#
        )
    }

    fn engine_with_mock(mock: Arc<MockRunner>) -> (Engine, Arc<MockRunner>) {
        let r: Arc<dyn CommandRunner> = mock.clone();
        (Engine::new(r), mock)
    }

    #[tokio::test]
    async fn compose_without_zaobot_root_fails_closed() {
        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
        let p = pb(&compose_yaml(
            "/var/lib/zaobot/compose/myapp/compose.yaml",
            "myapp",
        ));
        let r = e.run(&p, BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("尚未配置 compose 根"), "{err}");
        assert!(err.contains("<data_dir>/compose"), "{err}");
        assert!(mock.calls().is_empty(), "未配置就不该调用 docker");

        // data_dir 已知时，消息里给出实际的 compose 根。
        e.set_zaobot_value("data_dir", "/srv/zaobot");
        let r = e.run(&p, BTreeMap::new(), true).await.unwrap();
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("/srv/zaobot/compose"), "{err}");
    }

    #[tokio::test]
    async fn compose_dry_run_allows_a_file_not_yet_written() {
        let root = tmpdir("dry-missing");
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_zaobot_value("compose_root", pstr(&root));
        let yaml = r#"
id: composedry
name: compose 预演
steps:
  - id: up
    action: compose_up
    args:
      project: myapp
      file: "{{ zaobot.compose_root }}/myapp/compose.yaml"
"#;
        let r = e.run(&pb(yaml), BTreeMap::new(), true).await.unwrap();

        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        assert_eq!(
            r.steps[0].plan[0],
            format!(
                "docker compose -f {}/myapp/compose.yaml -p myapp up -d",
                pstr(&root)
            ),
            "预演必须显示渲染后的完整命令行"
        );
        // 预演只允许只读查询（同名外部项目守卫），不允许 compose。
        assert!(
            mock.calls()
                .iter()
                .all(|call| call.starts_with("docker ps ")),
            "预演只可查询 docker：{:?}",
            mock.calls()
        );
        assert!(
            mock.calls()
                .iter()
                .any(|call| call.starts_with("docker ps ")),
            "预演必须查同名外部项目"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compose_real_run_requires_an_existing_file() {
        let root = tmpdir("real-missing");
        let file = format!("{}/myapp/compose.yaml", pstr(&root));
        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
        e.set_zaobot_value("compose_root", pstr(&root));
        let r = e
            .run(&pb(&compose_yaml(&file, "myapp")), BTreeMap::new(), false)
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains(&file), "要带给定路径：{err}");
        assert!(err.contains(&pstr(&root)), "要带 compose 根：{err}");
        assert!(err.contains("已存在"), "{err}");
        assert!(mock.calls().is_empty(), "文件不存在时不该启动 compose");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compose_file_outside_the_root_is_rejected_with_both_paths() {
        let root = tmpdir("outside");
        let e = engine(MockRunner::new());
        e.set_zaobot_value("compose_root", pstr(&root));

        for file in ["/etc/compose.yaml", "/tmp/other-project/compose.yaml"] {
            let r = e
                .run(&pb(&compose_yaml(file, "myapp")), BTreeMap::new(), true)
                .await
                .unwrap();
            assert_eq!(r.status, RunStatus::Failed, "{file}");
            let err = r.steps[0].error.as_deref().unwrap_or("");
            assert!(err.contains(file), "要带给定路径：{err}");
            assert!(err.contains(&pstr(&root)), "要带 compose 根：{err}");
            assert!(err.contains("必须由面板管理"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn compose_project_must_match_the_parent_directory() {
        let root = tmpdir("mismatch");
        let file = format!("{}/other/compose.yaml", pstr(&root));
        let e = engine(MockRunner::new());
        e.set_zaobot_value("compose_root", pstr(&root));
        let r = e
            .run(&pb(&compose_yaml(&file, "myapp")), BTreeMap::new(), true)
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("other"), "{err}");
        assert!(err.contains("myapp"), "{err}");
        assert!(err.contains(&file), "{err}");
        assert!(err.contains(&pstr(&root)), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 字形检查过了、物理路径却在根外：真跑必须用 canonicalize 拆穿软链逃逸。
    #[cfg(unix)]
    #[tokio::test]
    async fn compose_symlink_escape_is_rejected_on_real_run() {
        let root = tmpdir("escape-root");
        let outside = tmpdir("escape-outside");
        std::fs::write(outside.join("compose.yaml"), b"services: {}\n").unwrap();
        // root/myapp 是指向根外的软链：词法上在根下，物理上不在。
        std::os::unix::fs::symlink(&outside, root.join("myapp")).unwrap();

        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
        e.set_zaobot_value("compose_root", pstr(&root));
        let file = format!("{}/myapp/compose.yaml", pstr(&root));
        let r = e
            .run(&pb(&compose_yaml(&file, "myapp")), BTreeMap::new(), false)
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("软链逃逸"), "{err}");
        assert!(err.contains(&file), "{err}");
        assert!(err.contains(&pstr(&root)), "{err}");
        assert!(mock.calls().is_empty(), "逃逸的文件不该交给 docker");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }

    // ---------------- 宿主 Compose 项目（allow_host） ----------------

    fn host_compose_yaml(action: &str, file: &str, project: &str) -> String {
        format!(
            r#"
id: hostcompose
name: host compose
steps:
  - id: step
    action: {action}
    args:
      project: "{project}"
      file: "{file}"
      allow_host: "true"
"#
        )
    }

    fn host_project(tag: &str, file_name: &str) -> (std::path::PathBuf, String) {
        let base = tmpdir(tag);
        let dir = base.join("ext");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(file_name);
        std::fs::write(&file, "services:\n  app:\n    image: alpine:3.20\n").unwrap();
        (base, pstr(&file))
    }

    #[test]
    fn allow_host_only_enables_on_true_like_values() {
        let with = |value: &str| {
            allow_host_requested(&BTreeMap::from([(
                "allow_host".to_string(),
                value.to_string(),
            )]))
        };
        for value in ["true", "TRUE", "1", "yes", "on", " true "] {
            assert!(with(value), "{value} 应视为 true");
        }
        for value in ["", "false", "0", "no", "off", "truex"] {
            assert!(!with(value), "{value} 不应放宽边界");
        }
        assert!(!allow_host_requested(&BTreeMap::new()));
    }

    /// 宿主项目在面板 compose 根之外也能预演；命令用调用方给的真实文件。
    #[tokio::test]
    async fn compose_host_dry_run_accepts_a_file_outside_the_zaobot_root() {
        let (base, file) = host_project("host-dry", "docker-compose.prod.yml");
        let zaobot_root = base.join("zaobot-compose");
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_zaobot_value("compose_root", pstr(&zaobot_root));

        let r = e
            .run(
                &pb(&host_compose_yaml("compose_up", &file, "ext")),
                BTreeMap::new(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        assert_eq!(
            r.steps[0].plan[0],
            format!("docker compose -f {file} -p ext up -d")
        );
        assert!(
            mock.calls()
                .iter()
                .all(|call| call.starts_with("docker ps ")),
            "预演只可查询同名项目：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// allow_host 的预演与真跑规则一致：文件必须已存在。
    #[tokio::test]
    async fn compose_host_requires_an_existing_file_even_in_dry_run() {
        let base = tmpdir("host-missing");
        let dir = base.join("ext");
        std::fs::create_dir_all(&dir).unwrap();
        let file = pstr(&dir.join("compose.yaml"));
        let mock = Arc::new(MockRunner::new());
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_zaobot_value("compose_root", pstr(&base));

        for action in ["compose_up", "compose_down", "compose_pull"] {
            for dry in [true, false] {
                let r = e
                    .run(
                        &pb(&host_compose_yaml(action, &file, "ext")),
                        BTreeMap::new(),
                        dry,
                    )
                    .await
                    .unwrap();
                assert_eq!(r.status, RunStatus::Failed, "{action} dry={dry}");
                let err = r.steps[0].error.as_deref().unwrap_or("");
                assert!(err.contains("宿主 Compose 文件不存在"), "{err}");
                assert!(err.contains(&file), "{err}");
            }
        }
        assert!(mock.calls().is_empty(), "路径不合法时不该调用 docker");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn compose_host_rejects_wrong_parent_and_non_yaml_files() {
        let (base, file) = host_project("host-rules", "compose.yaml");
        let e = engine(MockRunner::new());
        e.set_zaobot_value("compose_root", pstr(&base));

        let r = e
            .run(
                &pb(&host_compose_yaml("compose_up", &file, "other")),
                BTreeMap::new(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("父目录名"), "{err}");
        assert!(err.contains("other") && err.contains("ext"), "{err}");

        let conf = pstr(&base.join("ext").join("nginx.conf"));
        std::fs::write(&conf, "events {}\n").unwrap();
        let r = e
            .run(
                &pb(&host_compose_yaml("compose_up", &conf, "ext")),
                BTreeMap::new(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains(".yaml"), "{err}");

        for relative in ["ext/compose.yaml", "./compose.yaml"] {
            let r = e
                .run(
                    &pb(&host_compose_yaml("compose_up", relative, "ext")),
                    BTreeMap::new(),
                    true,
                )
                .await
                .unwrap();
            assert_eq!(r.status, RunStatus::Failed, "{relative}");
            let err = r.steps[0].error.as_deref().unwrap_or("");
            assert!(err.contains("绝对路径"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// allow_host 不能绕过内容复检：up / pull 仍然按 A 规则读盘。
    #[tokio::test]
    async fn compose_host_up_and_pull_still_recheck_content() {
        let base = tmpdir("host-ondisk");
        let dir = base.join("ext");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        std::fs::write(
            &file,
            "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n",
        )
        .unwrap();
        let file = pstr(&file);

        for action in ["compose_up", "compose_pull"] {
            for dry in [true, false] {
                let mock = Arc::new(MockRunner::new());
                let runner: Arc<dyn CommandRunner> = mock.clone();
                let e = Engine::new(runner);
                e.set_zaobot_value("compose_root", pstr(&base));
                let r = e
                    .run(
                        &pb(&host_compose_yaml(action, &file, "ext")),
                        BTreeMap::new(),
                        dry,
                    )
                    .await
                    .unwrap();
                assert_eq!(r.status, RunStatus::Failed, "{action} dry={dry}");
                let err = r.steps[0].error.as_deref().unwrap_or("");
                assert!(err.starts_with("compose 内容复检未通过"), "{err}");
                assert!(err.contains("privileged"), "{err}");
                assert!(
                    err.contains("原地"),
                    "宿主项目提示不能叫用户 compose_apply：{err}"
                );
                assert!(mock.calls().is_empty(), "复检失败时不该调用 docker");
            }
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    /// down 是停服/修复通道：宿主项目内容坏了也要能停；路径规则仍生效。
    #[tokio::test]
    async fn compose_host_down_skips_content_check_but_keeps_path_rules() {
        let (base, file) = host_project("host-down", "compose.yaml");
        std::fs::write(
            &file,
            "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n",
        )
        .unwrap();
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_zaobot_value("compose_root", pstr(&base));
        let r = e
            .run(
                &pb(&host_compose_yaml("compose_down", &file, "ext")),
                BTreeMap::new(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        assert!(
            !r.steps[0].plan[0].contains("-v"),
            "宿主 down 默认不删卷：{:?}",
            r.steps[0].plan
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compose_host_rejects_a_symlinked_file() {
        let (base, file) = host_project("host-link", "compose.yaml");
        let outside = tmpdir("host-link-outside");
        let real = outside.join("real.yaml");
        std::fs::write(&real, "services: {}\n").unwrap();
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&real, &file).unwrap();

        let e = engine(MockRunner::new());
        e.set_zaobot_value("compose_root", pstr(&base));
        let r = e
            .run(
                &pb(&host_compose_yaml("compose_up", &file, "ext")),
                BTreeMap::new(),
                true,
            )
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Failed);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("软链"), "{err}");
        let _ = std::fs::remove_dir_all(&base);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compose_host_rejects_a_symlinked_parent_directory() {
        let base = tmpdir("host-parent-link");
        let real = base.join("realname");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(
            real.join("compose.yaml"),
            "services:\n  app:\n    image: alpine:3.20\n",
        )
        .unwrap();
        // 词法父目录叫 ext，物理名字是 realname：不能借软链冒充同名项目。
        std::os::unix::fs::symlink(&real, base.join("ext")).unwrap();
        let file = pstr(&base.join("ext").join("compose.yaml"));

        let e = engine(MockRunner::new());
        e.set_zaobot_value("compose_root", pstr(&base));
        for dry in [true, false] {
            let r = e
                .run(
                    &pb(&host_compose_yaml("compose_up", &file, "ext")),
                    BTreeMap::new(),
                    dry,
                )
                .await
                .unwrap();
            assert_eq!(r.status, RunStatus::Failed, "dry={dry}: {:?}", r.steps);
            let err = r.steps[0].error.as_deref().unwrap_or("");
            assert!(err.contains("真实父目录名"), "dry={dry}: {err}");
            assert!(err.contains("realname"), "{err}");
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    // ---------------- C2c：on-disk 复检、data_dir 注入、回滚边界 ----------------

    const ONDISK_SENTINEL: &str = "ZAOBOT-ON-DISK-SENTINEL-c2c";

    fn compose_yaml_for(action: &str, file: &str, project: &str) -> String {
        format!(
            r#"
id: ondemo
name: on disk
steps:
  - id: step
    action: {action}
    args:
      project: "{project}"
      file: "{file}"
"#
        )
    }

    fn write_malicious_project(root: &std::path::Path) -> (std::path::PathBuf, String) {
        let dir = root.join("myapp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        std::fs::write(
            &file,
            format!(
                "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n    environment:\n      SECRET: {ONDISK_SENTINEL}\n"
            ),
        )
        .unwrap();
        let s = pstr(&file);
        (file, s)
    }

    #[tokio::test]
    async fn compose_up_and_pull_recheck_the_file_on_disk() {
        let root = tmpdir("ondisk-actions");
        let (_path, file) = write_malicious_project(&root);
        for action in ["compose_up", "compose_pull"] {
            for dry in [true, false] {
                let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
                e.set_zaobot_value("compose_root", pstr(&root));
                let r = e
                    .run(
                        &pb(&compose_yaml_for(action, &file, "myapp")),
                        BTreeMap::new(),
                        dry,
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    r.status,
                    RunStatus::Failed,
                    "{action} dry={dry}: {:?}",
                    r.steps
                );
                let err = r.steps[0].error.as_deref().unwrap_or("");
                assert!(
                    err.starts_with("compose 内容复检未通过"),
                    "{action} dry={dry}: {err}"
                );
                assert!(err.contains("privileged"), "{err}");
                assert!(err.contains("本次未执行 docker"), "{err}");
                assert!(!err.contains(ONDISK_SENTINEL), "报告泄露内容：{err}");
                assert!(
                    mock.calls().is_empty(),
                    "{action} dry={dry} 不该调用 docker：{:?}",
                    mock.calls()
                );
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 同一 run 的前序写入在预演里推迟复检；真跑写盘后必须复检。
    #[tokio::test]
    async fn compose_dry_defers_planned_writes_but_real_run_rechecks() {
        let root = tmpdir("ondisk-planned");
        let dir = root.join("myapp");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("compose.yaml");
        let yaml = format!(
            r#"
id: planwrite
name: plan write
steps:
  - id: write
    action: file_write
    args:
      path: "{file}"
      content: "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n"
  - id: up
    action: compose_up
    args:
      project: myapp
      file: "{file}"
"#,
            file = pstr(&file)
        );

        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new().stub_args(
            "docker",
            &["ps"],
            CmdOutput::ok(""),
        )));
        e.set_zaobot_value("compose_root", pstr(&root));
        let dry = e.run(&pb(&yaml), BTreeMap::new(), true).await.unwrap();
        assert_eq!(dry.status, RunStatus::DryRun, "{:?}", dry.steps);
        assert_eq!(dry.steps[0].status, "ok");
        assert_eq!(dry.steps[1].status, "ok", "预演应推迟 on-disk 复检");
        assert!(
            !mock
                .calls()
                .iter()
                .any(|call| call.starts_with("docker compose")),
            "预演不该执行 compose：{:?}",
            mock.calls()
        );

        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
        e.set_zaobot_value("compose_root", pstr(&root));
        let real = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();
        assert_eq!(real.status, RunStatus::Failed, "{:?}", real.steps);
        assert_eq!(real.steps[0].status, "ok", "文件必须真的写盘");
        assert!(file.exists(), "真跑的前序写入没有发生，用例前提不成立");
        let err = real.steps[1].error.as_deref().unwrap_or("");
        assert!(err.starts_with("compose 内容复检未通过"), "{err}");
        assert!(
            !mock
                .calls()
                .iter()
                .any(|call| call.starts_with("docker compose")),
            "复检失败时绝不能执行 compose：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `app_start` 复用盘上的实例文件，必须复检；自定义参数里的 data_dir
    /// 被面板值覆盖，否则「写到别处再启动」会绕过。
    #[tokio::test]
    async fn app_start_rechecks_on_disk_and_forces_zaobot_data_dir() {
        let data = tmpdir("ondisk-app");
        let dir = data.join("apps").join("redis-2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("compose.yaml"),
            format!(
                "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n    environment:\n      SECRET: {ONDISK_SENTINEL}\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join(".env"), "PORT=6390\n").unwrap();

        let yaml = r#"
id: appstart_ondisk
name: app on disk
steps:
  - id: start
    action: app_start
    args:
      app: whoami
      instance: redis-2
      data_dir: /tmp/not-the-zaobot-data-dir
"#;
        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
        e.set_zaobot_value("data_dir", pstr(&data));
        let r = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap();
        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.starts_with("compose 内容复检未通过"), "{err}");
        assert!(!err.contains(ONDISK_SENTINEL), "{err}");
        assert!(
            mock.calls().is_empty(),
            "复检失败时绝不能调用 docker：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    /// `app_update` 也复用盘上的实例文件（pull + up），必须过同一套复检；
    /// 自定义参数里的 data_dir 同样被面板值覆盖。
    #[tokio::test]
    async fn app_update_rechecks_on_disk_and_forces_zaobot_data_dir() {
        let data = tmpdir("ondisk-app-update");
        let dir = data.join("apps").join("redis-2");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("compose.yaml"),
            format!(
                "services:\n  app:\n    image: alpine:3.20\n    privileged: true\n    environment:\n      SECRET: {ONDISK_SENTINEL}\n"
            ),
        )
        .unwrap();
        std::fs::write(dir.join(".env"), "PORT=6390\n").unwrap();

        let yaml = r#"
id: appupdate_ondisk
name: app update on disk
steps:
  - id: update
    action: app_update
    args:
      app: whoami
      instance: redis-2
      data_dir: /tmp/not-the-zaobot-data-dir
"#;
        let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
        e.set_zaobot_value("data_dir", pstr(&data));
        let r = e.run(&pb(yaml), BTreeMap::new(), false).await.unwrap();
        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.starts_with("compose 内容复检未通过"), "{err}");
        assert!(!err.contains(ONDISK_SENTINEL), "{err}");
        assert!(
            mock.calls().is_empty(),
            "复检失败时绝不能调用 docker：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&data);
    }

    /// 回滚的 compose_up 同样过根校验 + on-disk 复检；坏文件/根外路径零 docker。
    #[tokio::test]
    async fn rollback_compose_up_is_revalidated_and_rechecked() {
        let root = tmpdir("ondisk-rollback");
        let (_path, file) = write_malicious_project(&root);
        for case_file in [file.clone(), "/etc/compose.yaml".to_string()] {
            let yaml = format!(
                r#"
id: rbondisk
name: rollback on disk
steps:
  - id: a
    action: dir_stat
    args: {{ path: /tmp }}
    rollback:
      action: compose_up
      args: {{ project: myapp, file: "{case_file}" }}
  - id: boom
    action: service_restart
    args: {{ unit: "nginx; id" }}
"#
            );
            let (e, mock) = engine_with_mock(Arc::new(MockRunner::new()));
            e.set_zaobot_value("compose_root", pstr(&root));
            let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();
            assert_eq!(r.status, RunStatus::Failed);
            assert_eq!(r.rollbacks.len(), 1, "用例前提：必须走到回滚");
            assert_eq!(r.rollbacks[0].status, "rollback_failed");
            let err = r.rollbacks[0].error.as_deref().unwrap_or("");
            assert!(
                err.contains("compose 内容复检未通过") || err.contains("不在 compose 根之下"),
                "{case_file}: {err}"
            );
            assert!(!err.contains(ONDISK_SENTINEL), "{err}");
            assert!(
                !mock
                    .calls()
                    .iter()
                    .any(|call| call.starts_with("docker compose")),
                "{case_file}: 回滚被拒时不该执行 compose：{:?}",
                mock.calls()
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// compose_down 是停服/修复通道：内容再坏也要能停。
    #[tokio::test]
    async fn compose_down_does_not_recheck_on_disk() {
        let root = tmpdir("ondisk-down");
        let (file, file_s) = write_malicious_project(&root);
        let action_yaml = format!(
            r#"
id: downdemo
name: down
steps:
  - id: down
    action: compose_down
    args:
      project: myapp
      file: "{file_s}"
"#
        );
        let mock = Arc::new(MockRunner::new().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_zaobot_value("compose_root", pstr(&root));
        let r = e
            .run(&pb(&action_yaml), BTreeMap::new(), true)
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(!err.contains("内容复检"), "{err}");
        assert!(file.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 源码级不变量：非测试代码里只有主步骤与回滚两处 `execute_with`。
    /// 新增调用点必须显式过 preflight，不能再出现「直接执行」的第三条路。
    /// `actions.rs` 里允许一处：`Action::execute` 对旧测试的兼容转发（无业务逻辑）。
    #[test]
    fn execute_with_is_only_called_by_the_step_and_rollback() {
        let src = include_str!("engine.rs");
        let tests = src.find("#[cfg(test)]").expect("engine.rs 必须有测试模块");
        let production = &src[..tests];
        assert_eq!(
            production.matches(".execute_with(").count(),
            2,
            "非测试的 execute_with 只允许 engine 主步骤与回滚各一处"
        );

        let actions =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/actions.rs"))
                .expect("读不到 actions.rs");
        let production = &actions[..actions.find("#[cfg(test)]").unwrap_or(actions.len())];
        assert_eq!(
            production.matches(".execute_with(").count(),
            1,
            "actions.rs 非测试代码只允许 execute() 的兼容转发，不能直接执行动作"
        );
    }

    // ---------------- C2c P0：敏感宿主写拒绝 ----------------

    #[cfg(unix)]
    #[tokio::test]
    async fn sensitive_host_writes_are_denied_in_steps_and_rollbacks() {
        let target = format!("/etc/cron.d/zaobot-r25b-{}", std::process::id());
        let yaml = format!(
            r#"
id: senswrite
name: sensitive write
steps:
  - id: write
    action: file_write
    args: {{ path: "{target}", content: "x" }}
"#
        );
        let e = engine(MockRunner::new());
        let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();
        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("宿主敏感路径，面板剧本不直接写"), "{err}");
        assert!(!err.contains("再认证"), "写入边界不是 reauth：{err}");
        assert!(!std::path::Path::new(&target).exists(), "被拒路径不能被写");

        let rollback_yaml = format!(
            r#"
id: sensrb
name: sensitive rollback
steps:
  - id: a
    action: dir_stat
    args: {{ path: /tmp }}
    rollback: {{ action: file_write, args: {{ path: "{target}", content: "x" }} }}
  - id: boom
    action: service_restart
    args: {{ unit: "nginx; id" }}
"#
        );
        let r = e
            .run(&pb(&rollback_yaml), BTreeMap::new(), false)
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Failed);
        assert_eq!(r.rollbacks.len(), 1);
        assert_eq!(r.rollbacks[0].status, "rollback_failed");
        let err = r.rollbacks[0].error.as_deref().unwrap_or("");
        assert!(err.contains("宿主敏感路径"), "{err}");
        assert!(!std::path::Path::new(&target).exists(), "回滚也不能写");
    }

    // ---------------- R-25b-fix：软链绕过回归（P0/P1） ----------------

    /// P0-1 变体 1：父目录软链 + `file_write`。`/tmp/x -> /etc` 的形状，
    /// 但目标指向临时 fake_etc——即使守卫失效也不会碰真实 `/etc`。
    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_parent_cannot_route_file_write_around_the_guard() {
        let root = tmpdir("fix-parentlink");
        std::fs::create_dir_all(root.join("zaobot")).unwrap();
        let fake_etc = root.join("fake_etc");
        std::fs::create_dir_all(fake_etc.join("cron.d")).unwrap();
        std::os::unix::fs::symlink(&fake_etc, root.join("x")).unwrap();
        let target = root.join("x").join("cron.d").join("zaobot-r25b");
        let victim = fake_etc.join("cron.d").join("zaobot-r25b");

        let yaml = format!(
            r#"
id: parentlink
name: parent symlink
steps:
  - id: write
    action: file_write
    args: {{ path: "{}", content: "* * * * * root true" }}
"#,
            pstr(&target)
        );
        let e = engine(MockRunner::new());
        e.set_ownership(Ownership::with_roots(
            vec![pstr(&root.join("zaobot"))],
            vec![],
        ));

        // 预演与真跑都要拦：预演说「能跑」而真跑被拒比直接拒绝更糟。
        for dry in [true, false] {
            let r = e.run(&pb(&yaml), BTreeMap::new(), dry).await.unwrap();
            assert_eq!(r.status, RunStatus::Failed, "dry={dry}: {:?}", r.steps);
            let err = r.steps[0].error.as_deref().unwrap_or("");
            assert!(
                err.contains("路径包含软链，面板剧本不直接写"),
                "dry={dry}: {err}"
            );
            assert!(!err.contains("再认证"), "写入边界不是 reauth：{err}");
        }
        assert!(!victim.exists(), "父软链下不能落文件");
        assert!(
            !target.with_file_name("zaobot-r25b.zaobot-tmp").exists(),
            "临时文件也不能落在链接后面"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// P0-1 变体 2：悬空叶子软链 + `file_restore`。copy 会跟随目标软链，
    /// 所以必须在守卫（叶软链）和动作（目标软链）两层都拒绝。
    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlink_cannot_make_file_restore_write_through() {
        let root = tmpdir("fix-dangling");
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        let fake_etc = root.join("fake_etc");
        std::fs::create_dir_all(fake_etc.join("cron.d")).unwrap();

        let link = work.join("x.conf");
        let victim = fake_etc.join("cron.d").join("zaobot-r25b");
        std::os::unix::fs::symlink(&victim, &link).unwrap(); // 悬空：victim 不存在
        let backup = work.join("x.conf.bak-zaobot-1");
        std::fs::write(&backup, "* * * * * root true\n").unwrap();

        let yaml = format!(
            r#"
id: dangling
name: dangling symlink restore
steps:
  - id: restore
    action: file_restore
    args: {{ path: "{}", backup: "{}" }}
"#,
            pstr(&link),
            pstr(&backup)
        );
        let e = engine(MockRunner::new());
        e.set_ownership(Ownership::with_roots(vec![pstr(&work)], vec![]));
        let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("软链"), "{err}");
        assert!(err.contains("面板剧本不直接写"), "{err}");
        assert!(!victim.exists(), "copy 不能创建悬空链的目标");
        assert!(
            link.symlink_metadata().unwrap().file_type().is_symlink(),
            "被拒后链接必须还是链接，不能被 rename 成普通文件"
        );
        assert_eq!(
            std::fs::read_to_string(&backup).unwrap(),
            "* * * * * root true\n",
            "备份不能被改动"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// P1-1：白名单根内的叶子软链 + `file_restore`，不得覆盖既有目标。
    #[cfg(unix)]
    #[tokio::test]
    async fn whitelisted_symlink_cannot_make_file_restore_overwrite_a_real_file() {
        let root = tmpdir("fix-whitelist-restore");
        let site = root.join("site");
        std::fs::create_dir_all(site.join("sites-available")).unwrap();
        std::fs::create_dir_all(site.join("sites-enabled")).unwrap();
        let fake_etc = root.join("fake_etc");
        std::fs::create_dir_all(&fake_etc).unwrap();
        let host_file = fake_etc.join("nginx.conf");
        std::fs::write(&host_file, "KEEP\n").unwrap();

        let conf = site.join("sites-available").join("x.conf");
        std::os::unix::fs::symlink(&host_file, &conf).unwrap();
        let backup = site.join("sites-available").join("x.conf.bak-zaobot-1");
        std::fs::write(&backup, "EVIL\n").unwrap();

        let yaml = format!(
            r#"
id: whitelistrestore
name: whitelist symlink restore
steps:
  - id: restore
    action: file_restore
    args: {{ path: "{}", backup: "{}" }}
"#,
            pstr(&conf),
            pstr(&backup)
        );
        let e = engine(MockRunner::new());
        e.set_ownership(Ownership::with_roots(vec![pstr(&site)], vec![]));
        let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("软链"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&host_file).unwrap(),
            "KEEP\n",
            "既有宿主文件不能被覆盖"
        );
        assert!(
            conf.symlink_metadata().unwrap().file_type().is_symlink(),
            "链接本身不能被替换"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `symlink` 动作的目标命中宿主敏感清单（含父目录软链解析）→ 拒绝建链。
    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_action_rejects_a_sensitive_target() {
        let root = tmpdir("fix-symlink-target");
        let link = root.join("x.conf");
        let target = format!("/etc/cron.d/zaobot-r25b-link-{}", std::process::id());

        let yaml = format!(
            r#"
id: symlinksens
name: symlink sensitive target
steps:
  - id: link
    action: symlink
    args: {{ target: "{target}", link: "{}" }}
"#,
            pstr(&link)
        );
        let e = engine(MockRunner::new());
        e.set_ownership(Ownership::with_roots(vec![pstr(&root)], vec![]));
        let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(err.contains("宿主敏感路径"), "{err}");
        assert!(err.contains("面板剧本不直接写"), "{err}");
        assert!(!err.contains("再认证"), "{err}");
        assert!(!link.exists(), "拒绝后不能建链接");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 回滚与主步骤同一套边界：父目录软链在回滚里同样拒绝。
    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_parent_is_also_rejected_in_rollbacks() {
        let root = tmpdir("fix-rollback-link");
        let fake_etc = root.join("fake_etc");
        std::fs::create_dir_all(fake_etc.join("cron.d")).unwrap();
        std::os::unix::fs::symlink(&fake_etc, root.join("x")).unwrap();
        let target = root.join("x").join("cron.d").join("zaobot-r25b-rb");

        let yaml = format!(
            r#"
id: rblink
name: rollback symlink parent
steps:
  - id: a
    action: dir_stat
    args: {{ path: /tmp }}
    rollback: {{ action: file_write, args: {{ path: "{target}", content: "x" }} }}
  - id: boom
    action: service_restart
    args: {{ unit: "nginx; id" }}
"#,
            target = pstr(&target)
        );
        let e = engine(MockRunner::new());
        e.set_ownership(Ownership::with_roots(vec![pstr(&root)], vec![]));
        let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        assert_eq!(r.rollbacks.len(), 1, "{:?}", r.rollbacks);
        assert_eq!(r.rollbacks[0].status, "rollback_failed");
        let err = r.rollbacks[0].error.as_deref().unwrap_or("");
        assert!(err.contains("路径包含软链"), "{err}");
        assert!(!target.exists(), "回滚也不能写穿父软链");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 正常路径不误伤：白名单 site root 的普通写入、重复 symlink（替换旧链）、
    /// unlink（删链）、自由区写入都必须照常通过。
    #[cfg(unix)]
    #[tokio::test]
    async fn safe_site_root_writes_and_link_replacements_still_pass() {
        let root = tmpdir("fix-normal");
        let site = root.join("site");
        std::fs::create_dir_all(site.join("sites-available")).unwrap();
        std::fs::create_dir_all(site.join("sites-enabled")).unwrap();
        let free = root.join("free");

        let yaml = format!(
            r#"
id: normalwrites
name: normal site writes
steps:
  - id: conf
    action: file_write
    args: {{ path: "{site}/sites-available/a.conf", content: "server {{}}\n" }}
  - id: enable
    action: symlink
    args: {{ target: "{site}/sites-available/a.conf", link: "{site}/sites-enabled/a.conf" }}
  - id: enable_again
    action: symlink
    args: {{ target: "{site}/sites-available/a.conf", link: "{site}/sites-enabled/a.conf" }}
  - id: disable
    action: unlink
    args: {{ path: "{site}/sites-enabled/a.conf" }}
  - id: free_dir
    action: mkdir_p
    args: {{ path: "{free}" }}
  - id: free
    action: file_write
    args: {{ path: "{free}/plain.txt", content: "hi" }}
"#,
            site = pstr(&site),
            free = pstr(&free)
        );
        let e = engine(MockRunner::new());
        e.set_ownership(Ownership::with_roots(vec![pstr(&site)], vec![]));
        let r = e.run(&pb(&yaml), BTreeMap::new(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Ok, "{:?}", r.steps);
        assert!(
            site.join("sites-available/a.conf").exists(),
            "白名单内的普通文件必须能写"
        );
        assert!(
            !site.join("sites-enabled/a.conf").exists(),
            "unlink 应删掉链接"
        );
        assert_eq!(
            std::fs::read_to_string(free.join("plain.txt")).unwrap(),
            "hi"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 同名外部项目：拒绝必须发生在写文件之前（目录与 compose.yaml 都不创建）。
    #[tokio::test]
    async fn compose_apply_rejects_an_external_project_before_writing_anything() {
        let root = tmpdir("external");
        let line = r#"{"Names":"other-shop-1","Image":"img","State":"running","Status":"Up","Ports":"","CreatedAt":"now","Labels":"com.docker.compose.project=shop,com.docker.compose.project.working_dir=/srv/elsewhere/shop"}"#;
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["ps"],
            CmdOutput::ok(format!("{line}\n")),
        ));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        e.set_zaobot_value("compose_root", pstr(&root));

        let params = BTreeMap::from([
            ("project".to_string(), "shop".to_string()),
            (
                "file_content".to_string(),
                "services:\n  web:\n    image: alpine:3.20\n".to_string(),
            ),
        ]);
        let r = e
            .run(
                &crate::builtin::get("compose_apply").unwrap(),
                params,
                false,
            )
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        assert_eq!(r.steps[0].id, "check_content");
        assert_eq!(r.steps[0].status, "ok", "内容检查应先通过");
        let first = &r.steps[1];
        assert_eq!(first.id, "check_owned", "守卫必须在 ensure_dir 之前");
        assert_eq!(first.status, "failed");
        let err = first.error.as_deref().unwrap_or("");
        assert!(err.starts_with("已有同名的 Compose 项目 `shop`"), "{err}");
        assert!(err.contains("/srv/elsewhere/shop"), "{err}");
        assert!(!root.join("shop").exists(), "被拒时不能创建项目目录");
        assert!(
            !root.join("shop/compose.yaml").exists(),
            "被拒时不能写 compose.yaml"
        );
        assert!(
            !mock
                .calls()
                .iter()
                .any(|call| call.starts_with("docker compose")),
            "被拒时不能执行 compose：{:?}",
            mock.calls()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 「停止并删除」的第一步失败时整次失败、**不删除**，docker 的原话进报告。
    ///
    /// 这条钉住「已暂停的容器若停不下来」的形态：Docker 29.6 上实测
    /// `docker stop` 对已暂停容器会成功（先解除暂停再停），但若某个版本的
    /// docker 拒绝，剧本必须停在第一步并把 stderr 原样报出来，而不是继续 rm。
    #[tokio::test]
    async fn container_stop_remove_never_removes_when_stop_fails() {
        let stop_err = "Error response from daemon: cannot stop container: web: \
                        container is paused, unpause it first";
        let mock = Arc::new(MockRunner::new().stub_args(
            "docker",
            &["stop"],
            CmdOutput::fail(1, stop_err),
        ));
        let runner: Arc<dyn CommandRunner> = mock.clone();
        let e = Engine::new(runner);
        let params = BTreeMap::from([("name".to_string(), "web".to_string())]);
        let r = e
            .run(
                &crate::builtin::get("container_stop_remove").unwrap(),
                params,
                false,
            )
            .await
            .unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        assert_eq!(r.steps[0].id, "stop");
        assert_eq!(r.steps[0].status, "failed");
        let err = r.steps[0].error.as_deref().unwrap_or("");
        assert!(
            err.contains("container is paused"),
            "docker 原话必须透出：{err}"
        );
        assert!(
            !mock
                .calls()
                .iter()
                .any(|call| call.starts_with("docker rm")),
            "停止失败时绝不能删除：{:?}",
            mock.calls()
        );
        assert!(
            r.steps
                .iter()
                .all(|step| step.id != "remove" || step.status == "skipped"),
            "{:?}",
            r.steps
        );
    }

    // ---------------- M17-02：kind: secret 与引擎级清洗 ----------------

    const DB_SECRET: &str = "ZAOBOT-DB-SENTINEL-9f3a";

    const SECRET_RUN: &str = r#"
id: dbsecret_engine
name: 口令与失败
params:
  - name: password
    kind: secret
    required: true
steps:
  - id: first
    action: dir_stat
    args: { path: /tmp }
    rollback: { action: dir_stat, args: { path: /tmp } }
  - id: boom
    action: file_write
    args: { path: "/nonexistent-{{ params.password }}/x.conf", content: "x" }
"#;

    fn secret_params() -> BTreeMap<String, String> {
        BTreeMap::from([("password".to_string(), DB_SECRET.to_string())])
    }

    #[test]
    fn secret_and_choice_params_are_validated() {
        let yaml = r#"
id: paramcheck
name: 校验
params:
  - name: password
    kind: secret
    required: true
  - name: engine
    kind: choice
    options: [mysql, postgres]
    default: mysql
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;
        let pb = pb(yaml);
        let ok = Engine::check_params(
            &pb,
            BTreeMap::from([
                ("password".to_string(), "Ab1!@#%^".to_string()),
                ("engine".to_string(), "postgres".to_string()),
            ]),
        )
        .unwrap();
        assert_eq!(ok["password"], "Ab1!@#%^");
        assert_eq!(ok["engine"], "postgres");

        for bad in [
            "1234567",
            &"a".repeat(65),
            "has space!",
            "quote'123",
            "slash\\123",
        ] {
            let err = Engine::check_params(
                &pb,
                BTreeMap::from([("password".to_string(), bad.to_string())]),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("8 到 64") || err.contains("只能包含字母、数字与"),
                "{bad} 没被挡住：{err}"
            );
        }

        let err = Engine::check_params(
            &pb,
            BTreeMap::from([
                ("password".to_string(), "Ab1!@#%^".to_string()),
                ("engine".to_string(), "sqlite".to_string()),
            ]),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("只能是 mysql / postgres 之一"), "{err}");
    }

    #[test]
    fn redactor_replaces_every_occurrence_longest_first() {
        let red = Redactor::from_values(vec![
            "abc12345".to_string(),
            "abc123456".to_string(),
            String::new(),
            "abc12345".to_string(),
        ]);
        assert_eq!(red.values().len(), 2, "空值与重复值不进清单");
        assert_eq!(
            red.redact_text("abc123456 then abc12345 then abc123456"),
            "<redacted> then <redacted> then <redacted>",
            "短值是长值前缀时不能留下残片"
        );
        assert_eq!(red.redact_text("nothing"), "nothing");
    }

    #[test]
    fn redactor_redacts_params_by_secret_keys_and_json_leaves() {
        let red = Redactor::with_names(vec![DB_SECRET.to_string()], vec!["password", "token"]);
        let params = BTreeMap::from([
            ("password".to_string(), DB_SECRET.to_string()),
            ("token".to_string(), "kept".to_string()),
            ("database".to_string(), "app".to_string()),
        ]);
        let stored = red.redact_params(&params);
        assert_eq!(stored["password"], "<redacted>");
        assert_eq!(stored["token"], "<redacted>");
        assert_eq!(stored["database"], "app");

        let mut value = serde_json::json!({"a": DB_SECRET, "b": [DB_SECRET, "x"]});
        red.redact_json(&mut value);
        let text = value.to_string();
        assert!(!text.contains(DB_SECRET), "{text}");
        assert_eq!(text.matches("<redacted>").count(), 2);
    }

    /// 报告的错误文本里通常就带着渲染后的参数（例如路径）。引擎必须在
    /// 发出 StepFinished 之前清洗，返回的 RunResult 也不能带明文。
    #[tokio::test]
    async fn secret_is_redacted_in_report_error_and_returned_result() {
        let e = engine(MockRunner::new());
        let params = secret_params();
        let r = e.run(&pb(SECRET_RUN), params.clone(), false).await.unwrap();

        assert_eq!(r.status, RunStatus::Failed, "{:?}", r.steps);
        assert_eq!(r.steps[0].status, "ok");
        assert_eq!(r.steps[1].status, "failed");
        let err = r.steps[1].error.as_deref().unwrap_or("");
        assert!(!err.contains(DB_SECRET), "错误文本泄露：{err}");
        assert!(err.contains("<redacted>"), "{err}");
        assert!(r.steps[1].text.is_empty());
        assert!(
            !serde_json::to_string(&r).unwrap().contains(DB_SECRET),
            "整份 RunResult 里都不能有口令"
        );

        let stored = Engine::redactor(&pb(SECRET_RUN), &params).redact_params(&params);
        assert_eq!(stored["password"], "<redacted>");
    }

    /// 预演计划也要清洗：`db_user_create` 的计划写着 `IDENTIFIED BY`。
    #[tokio::test]
    async fn dry_run_plan_never_shows_the_password() {
        let e = engine(MockRunner::new());
        let playbook = crate::builtin::get("db_user_create").unwrap();
        let params = BTreeMap::from([
            ("user".to_string(), "app".to_string()),
            ("password".to_string(), DB_SECRET.to_string()),
        ]);
        let r = e.run(&playbook, params, true).await.unwrap();
        assert_eq!(r.status, RunStatus::DryRun, "{:?}", r.steps);
        let plan = r.steps[0].plan.join("\n");
        assert!(plan.contains("CREATE USER 'app'@'localhost'"), "{plan}");
        assert!(plan.contains("<redacted>"), "{plan}");
        assert!(!plan.contains(DB_SECRET), "预演计划泄露：{plan}");
        assert!(!serde_json::to_string(&r).unwrap().contains(DB_SECRET));
    }

    /// 事件序列（Started / StepFinished / RollbackFinished）在离开引擎前已清洗。
    /// 失败步骤触发回滚，两种报告都要覆盖。
    #[tokio::test]
    async fn run_events_carry_no_plaintext_secret() {
        let (rec, ctl) = recorder();
        let e = engine(MockRunner::new());
        let r = e
            .run_with(&pb(SECRET_RUN), secret_params(), false, &ctl)
            .await
            .unwrap();
        assert_eq!(r.status, RunStatus::Failed);

        let events = rec.events.lock().unwrap().clone();
        let mut json = Vec::new();
        for ev in &events {
            match ev {
                RunEvent::Started { steps } => {
                    json.push(serde_json::to_string(steps).unwrap());
                }
                RunEvent::StepFinished { report, .. } | RunEvent::RollbackFinished { report } => {
                    json.push(serde_json::to_string(report).unwrap());
                }
                RunEvent::StepStarted { .. } => {}
            }
            // Debug 是 tracing 日志可能采用的形态，也要干净。
            json.push(format!("{ev:?}"));
        }
        let combined = json.join("\n");
        assert!(!combined.contains(DB_SECRET), "事件泄露了口令：{combined}");
        assert!(combined.contains("<redacted>"), "{combined}");
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RunEvent::RollbackFinished { .. })),
            "用例前提：失败必须触发回滚事件"
        );
    }
}
