use crate::computer_supervisor::{
    ComputerRuntime, ComputerSupervisor, PortAllocator, RuntimeRouter,
};
use crate::error::ApiError;
use crate::http_guard::{ALLOW_CIDRS_KEY, Cidr, build_allow_list};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;
use zaobot_core::settings::{Settings, ValueValidator};
use zaobot_core::{Config, Db, MasterKey, host::HostMonitor};
use zaobot_dbadmin::{
    Client as DbClient, Credentials as DbCredentials, Endpoint as DbEndpoint, Engine as DbEngine,
};
use zaobot_discover::Inventory;
use zaobot_docker::DockerClient;
use zaobot_playbook::Engine;
use zaobot_playbook::Ownership;
use zaobot_tools::{CommandRunner, SystemRunner, ToolCtx, ToolRegistry};

/// ZAO-03B test seam: build the v1 worker's LLM client without a real provider.
/// Production leaves this `None` and resolves the Bot/default provider from DB.
pub type ClientLlmFactory = Arc<dyn Fn() -> Arc<dyn zaobot_llm::LlmClient> + Send + Sync>;

/// 在飞对话的取消句柄。key 是 chat_id，任务结束时由守卫移除。
pub struct ChatCancel {
    pub sender: tokio::sync::watch::Sender<bool>,
    /// 只允许发起者取消自己的对话；别人的 id 按不存在处理，不泄露存在性。
    pub user_id: i64,
    pub bot_id: Option<String>,
    pub session_id: Option<String>,
}

/// 在飞对话的逐次审批入口。key 是 chat_id，任务结束时由守卫移除。
/// 与 `chat_cancels` 同一生命周期：流结束（成功、失败、取消）后两条都消失。
pub struct ChatApprovalEntry {
    pub user_id: i64,
    pub bot_id: Option<String>,
    pub broker: Arc<crate::agent_approvals::ApprovalBroker>,
}

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub cfg: Arc<Config>,
    pub host: Arc<HostMonitor>,
    pub guard: Arc<LoginGuard>,
    /// 解析好的可信代理。只有对端落在这里面，才看 `X-Forwarded-*`。
    pub trusted_proxies: Arc<Vec<Cidr>>,
    /// 生效的访问白名单（已附加回环）。空 = 不限制。设置更新时整体替换。
    pub allow_list: Arc<RwLock<Vec<Cidr>>>,
    /// 口令校验闸。Argon2 占满 CPU 时不该把整个运行时拖住。
    pub pw_gate: Arc<PasswordGate>,
    pub started: Instant,
    /// 主密钥。API Key 的加解密都从这里走，`AppState` 活多久它活多久。
    pub key: Arc<MasterKey>,
    /// 告警发送器（M19-03）。评估器与 `/api/alerts` 共用同一个实例；
    /// 生产是 Webhook，测试换成记录调用的桩。
    pub notifier: Arc<dyn crate::webhook::Notifier>,
    /// ZAO-NOTIFY-01：Bot 例行任务通知共用的无状态 Webhook 传输层
    /// （10 秒超时、失败重试一次）。配置与 payload 归属各自调用方。
    pub webhook: Arc<crate::webhook::WebhookTransport>,
    /// 只读工具注册表。Agent 的全部能力来源。
    pub tools: Arc<ToolRegistry>,
    /// 剧本执行引擎。与 `tools` 用的是同一个 `SystemRunner`，
    /// 但走的是另一条路径：只有人点执行才会到这里。
    pub engine: Arc<Engine>,
    /// 剧本串行锁。备份和重启同时跑会互相打脸，M3 先串行。
    pub run_gate: Arc<tokio::sync::Mutex<()>>,
    /// 面板整体备份/校验的互斥闸：同一时间只允许一个，避免并发占满磁盘与 CPU。
    /// 用同步锁，真正的持有者是 `spawn_blocking` 闭包；请求被取消不会提前放锁。
    pub backup_gate: Arc<Mutex<()>>,
    /// 运行进度事件。每个活着的执行一个条目，SSE 订阅从这里重放 + 跟随。
    pub hub: Arc<crate::run_hub::RunHub>,
    /// 子进程执行器。工具、剧本引擎、环境探测共用同一个。
    pub runner: Arc<dyn CommandRunner>,
    /// 文件页的全部规则（路径策略、读写、压缩）。HTTP 层只做参数与错误映射，
    /// 禁区判断不在这里重写（ADR-016「三处共用同一份」）。
    pub files: Arc<zaobot_files::FileSystem>,
    /// 环境快照。启动时扫一次，之后按需刷新。
    /// `None` 表示还没扫过——此时写入边界是 `Pending`，所有写操作都会被拒。
    pub inventory: Arc<tokio::sync::RwLock<Option<Inventory>>>,
    /// 类型化设置。读走内存，写穿透到库。
    pub settings: Settings,
    /// 在飞对话的取消句柄。key 是 chat_id，任务结束时必须移除。
    /// 内存表：进程重启后天然清空。
    pub chat_cancels: Arc<Mutex<HashMap<String, ChatCancel>>>,
    /// 在飞对话的逐次审批入口。key 同样是 chat_id，与 `chat_cancels` 同生共死。
    pub chat_approvals: Arc<Mutex<HashMap<String, ChatApprovalEntry>>>,
    /// Serializes Bot chat admission with Bot archive updates.
    pub bot_chat_gate: Arc<AsyncMutex<()>>,
    /// 只读日志中心读取系统日志的根。生产是 `/`（如
    /// `/var/log/fail2ban.log`）；测试换成临时目录，避免读到宿主真实日志。
    pub sys_root: std::path::PathBuf,
    /// 两步验证第一步签发的 challenge。纯内存、进程重启即失效。
    pub challenges: Arc<ChallengeStore>,
    /// 文件页敏感写入的一次性再认证凭据（M15-08）。纯内存、进程重启即失效；
    /// 表里只存 token 的 SHA-256，不存原 token。
    pub file_reauth: Arc<FileReauthStore>,
    /// docker 探测缓存。首次访问容器相关接口时才探测，之后复用；
    /// daemon 中途挂掉不会自动重探（那会让每个列表请求都变成两次 docker 调用），
    /// 页面上的「重新检测」走 `?refresh=1`。
    pub docker: Arc<DockerState>,
    /// 系统更新只读探测缓存（C29-01）。成功 30 分钟、失败 60 秒，单飞。
    /// 总览每 10 秒轮询，绝不能每次都跑 `apt-get -s`。
    pub updates_cache: Arc<crate::system_updates::UpdatesCache>,
    /// systemd 失败单元探测缓存，供 C29-03 使用。
    /// 本任务只预留字段与初始化，不在这里实现任何失败单元逻辑。
    pub failed_units_cache: Arc<tokio::sync::Mutex<Option<(i64, serde_json::Value)>>>,
    /// 云电脑监督器（ADR-069 P1/P2）：端口分配、systemd/Podman 生命周期与自动连接器。
    /// 生产是 `RuntimeRouter`（process + rootless Podman），测试注入 FakeRuntime。
    pub computers: Arc<ComputerSupervisor>,
    /// ZAO-03A 配对限流（真实 IP / user + 动作）。持久尝试次数在 SQLite，
    /// 这里只挡配对码爆破与创建洪泛。
    pub pairing_gate: Arc<crate::device_auth::PairingRateLimiter>,
    /// ZAO-03B：在飞 v1 运行的内存取消信号。数据库状态才是事实来源；
    /// 这里只负责把「已提交的取消意图」尽快送达 worker。
    pub client_cancels: Arc<Mutex<HashMap<String, tokio::sync::watch::Sender<bool>>>>,
    /// ZAO-03C：每设备并发 SSE 计数。连接任务结束（含客户端断开）时由
    /// guard 递减；进程重启自然清零。
    pub client_sse_connections: Arc<Mutex<HashMap<String, usize>>>,
    /// ZAO-03C：事件提交后的低延迟唤醒。漏通知由 SSE 的 1 秒水位轮询兜底。
    pub client_event_notify: Arc<tokio::sync::Notify>,
    /// ZAO-03B 测试接缝：注入脚本化 LLM。生产为 None，worker 从 DB 解析 provider。
    pub client_llm_factory: Option<ClientLlmFactory>,
}

impl AppState {
    /// 启动时就要能读到（或生成）主密钥——读不到说明数据目录不可写，
    /// 与其带着半个功能跑起来，不如当场失败。
    pub fn new(cfg: Config, db: Db) -> zaobot_core::Result<Self> {
        let key = MasterKey::load_or_create(&cfg.key_path())?;
        let trusted = parse_trusted_proxies(&cfg.trusted_proxies)?;
        let settings = Settings::load_with(db.clone(), settings_validators())?;
        Ok(Self::assemble(cfg, db, key, trusted, settings))
    }

    fn assemble(
        cfg: Config,
        db: Db,
        key: MasterKey,
        trusted: Vec<Cidr>,
        settings: Settings,
    ) -> Self {
        Self::assemble_with(
            cfg,
            db,
            key,
            trusted,
            settings,
            Arc::new(RuntimeRouter::from_env()),
            PortAllocator::default_allocator(),
        )
    }

    fn assemble_with(
        cfg: Config,
        db: Db,
        key: MasterKey,
        trusted: Vec<Cidr>,
        settings: Settings,
        computer_runtime: Arc<dyn ComputerRuntime>,
        computer_allocator: PortAllocator,
    ) -> Self {
        let key = Arc::new(key);
        // 告警的 webhook URL 用同一把主密钥加密；发送器在构造时定好 10 秒超时。
        let notifier: Arc<dyn crate::webhook::Notifier> = Arc::new(
            crate::webhook::WebhookNotifier::new(key.clone(), crate::webhook::default_host()),
        );
        let webhook = Arc::new(crate::webhook::WebhookTransport::new());
        let host = Arc::new(HostMonitor::new());
        let runner = Arc::new(SystemRunner::new());
        let tools = Arc::new(ToolRegistry::new(ToolCtx::new(
            host.clone(),
            runner.clone(),
        )));

        // 数据目录在 `Config::ensure_dirs` 时已建好；这里再兜一次底，
        // 让 `Policy` 的 canonicalize 不会因为一个测试夹具缺目录而 panic。
        std::fs::create_dir_all(&cfg.data_dir).expect("数据目录必须可创建");
        let files = Arc::new(
            zaobot_files::FileSystem::with_default_roots(cfg.data_dir.clone())
                .expect("数据目录必须存在")
                .with_runner(runner.clone()),
        );

        // 启动时就从设置加载白名单——保存过的名单不需要重启才生效，
        // 重启后也不必再读一次库（`Settings` 已经是库的视图）。
        let allow_list = Arc::new(RwLock::new(build_allow_list(
            &settings.get_text(ALLOW_CIDRS_KEY),
        )));

        // 生产路径从「拒绝一切写入」起步：环境没探清楚之前，面板不动这台机器。
        let engine = Arc::new(Engine::new(runner.clone()));
        engine.set_ownership(Ownership::pending());
        inject_zaobot_vars(&engine, &cfg, &db);
        // M17-04：剧本动作的 `connection` 可以是任意 db_connections.id。
        // 解析器持有同一个 runner 与主密钥；`db_*` 动作执行时按需查库解密。
        engine.set_db_resolver(Arc::new(DbSecretResolver::new(
            runner.clone(),
            db.clone(),
            key.clone(),
        )));
        // 数据库备份目录（ADR-018 决策七）。PG 本地 peer 以 postgres 运行
        // pg_dump，目录需要让它可写；细节与实测遗留见 routes_dbadmin。
        crate::routes_dbadmin::ensure_backup_dirs(&cfg.data_dir);

        let computers = Arc::new(ComputerSupervisor::new(
            db.clone(),
            key.clone(),
            computer_runtime,
            computer_allocator,
        ));

        Self {
            db,
            cfg: Arc::new(cfg),
            host,
            guard: Arc::new(LoginGuard::new()),
            trusted_proxies: Arc::new(trusted),
            allow_list,
            pw_gate: Arc::new(PasswordGate::new()),
            started: Instant::now(),
            key,
            notifier,
            webhook,
            tools,
            engine,
            run_gate: Arc::new(tokio::sync::Mutex::new(())),
            backup_gate: Arc::new(Mutex::new(())),
            hub: Arc::new(crate::run_hub::RunHub::new()),
            runner,
            files,
            inventory: Arc::new(tokio::sync::RwLock::new(None)),
            settings,
            chat_cancels: Arc::new(Mutex::new(HashMap::new())),
            chat_approvals: Arc::new(Mutex::new(HashMap::new())),
            bot_chat_gate: Arc::new(AsyncMutex::new(())),
            sys_root: std::path::PathBuf::from("/"),
            challenges: Arc::new(ChallengeStore::new()),
            file_reauth: Arc::new(FileReauthStore::new()),
            docker: Arc::new(DockerState::new()),
            updates_cache: Arc::new(crate::system_updates::UpdatesCache::new()),
            failed_units_cache: Arc::new(tokio::sync::Mutex::new(None)),
            computers,
            pairing_gate: Arc::new(crate::device_auth::PairingRateLimiter::new()),
            client_cancels: Arc::new(Mutex::new(HashMap::new())),
            client_sse_connections: Arc::new(Mutex::new(HashMap::new())),
            client_event_notify: Arc::new(tokio::sync::Notify::new()),
            client_llm_factory: None,
        }
    }

    /// 在飞对话数。测试钩子：一次请求结束后这里必须回到 0。
    #[cfg(test)]
    pub fn chat_cancels_len(&self) -> usize {
        self.chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 当前在飞对话的 id。测试里用来在流结束前拿到 chat_id 并发取消。
    #[cfg(test)]
    pub fn chat_cancel_ids(&self) -> Vec<String> {
        self.chat_cancels
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// ZAO-03B 测试钩子：让 v1 worker 使用脚本化 LLM，不访问网络。
    #[cfg(test)]
    pub fn with_client_llm_factory(mut self, factory: ClientLlmFactory) -> Self {
        self.client_llm_factory = Some(factory);
        self
    }

    /// 在飞审批表大小。测试钩子：一次请求结束后这里必须回到 0。
    #[cfg(test)]
    pub fn chat_approvals_len(&self) -> usize {
        self.chat_approvals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// 测试用：换掉执行器。生产路径不经过这里——`assemble` 只建一个
    /// `SystemRunner`，测试则靠它把 docker / systemctl 换成桩。
    ///
    /// 只读工具注册表与执行器绑在一起（同一个 `ToolCtx`），所以这里一并重建；
    /// 否则换了 `state.runner`、而 `/api/services` 等走 `state.tools` 的接口
    /// 仍会去碰宿主。
    #[cfg(test)]
    pub fn with_runner(mut self, runner: Arc<dyn CommandRunner>) -> Self {
        self.runner = runner;
        self.tools = Arc::new(ToolRegistry::new(ToolCtx::new(
            self.host.clone(),
            self.runner.clone(),
        )));
        self
    }

    /// 测试用：换掉发送器（记录调用 / 注入失败）。
    #[cfg(test)]
    pub fn with_notifier(mut self, notifier: Arc<dyn crate::webhook::Notifier>) -> Self {
        self.notifier = notifier;
        self
    }

    /// 测试用：缩短例行任务通知的重试间隔，避免测试真的等 3 秒。
    #[cfg(test)]
    pub fn with_webhook_retry_delay(mut self, delay: std::time::Duration) -> Self {
        self.webhook = Arc::new(crate::webhook::WebhookTransport::new().with_retry_delay(delay));
        self
    }

    /// 测试用：换掉文件系统（注入临时宿主配置根、桩执行器）。
    /// 生产路径只有 `assemble` 建的那一个。
    #[cfg(test)]
    pub fn with_files(mut self, files: Arc<zaobot_files::FileSystem>) -> Self {
        self.files = files;
        self
    }

    /// 测试用：密钥走内存临时值，不落盘；云电脑用 FakeRuntime 与不绑定真实
    /// 端口的分配器，路由测试不会碰 systemd 或宿主端口。
    #[cfg(test)]
    pub fn for_test(cfg: Config, db: Db) -> Self {
        let trusted =
            parse_trusted_proxies(&cfg.trusted_proxies).expect("测试配置里的可信代理必须合法");
        let settings = Settings::load_with(db.clone(), settings_validators())
            .expect("测试库里的设置必须能读出来");
        let mut state = Self::assemble_with(
            cfg,
            db,
            MasterKey::ephemeral().expect("临时密钥不该失败"),
            trusted,
            settings,
            Arc::new(crate::computer_supervisor::testing::FakeRuntime::new()),
            test_computer_allocator(),
        );
        // Route tests must never open a discovery socket: session computers
        // still get created/started, but tool discovery fails deterministically.
        state.computers = Arc::new(ComputerSupervisor::new_with_discovery(
            state.db.clone(),
            state.key.clone(),
            state.computers.runtime().clone(),
            test_computer_allocator(),
            Arc::new(
                crate::computer_supervisor::testing::FakeSessionDiscovery::failing(
                    "测试环境未启用 MCP 发现",
                ),
            ),
        ));
        state
    }

    /// 测试用：换掉云电脑运行时。调用方保留 `Arc<FakeRuntime>` 以便断言
    /// start/stop 调用；分配器固定为「全部空闲」，不绑定真实端口。
    #[cfg(test)]
    pub fn with_computer_runtime(mut self, runtime: Arc<dyn ComputerRuntime>) -> Self {
        self.computers = Arc::new(ComputerSupervisor::new_with_discovery(
            self.db.clone(),
            self.key.clone(),
            runtime,
            test_computer_allocator(),
            Arc::new(
                crate::computer_supervisor::testing::FakeSessionDiscovery::failing(
                    "测试环境未启用 MCP 发现",
                ),
            ),
        ));
        self
    }

    /// 把 `zaobot.data_dir` / `zaobot.nginx_include` 注入引擎。
    ///
    /// nginx 未纳管时**不注入** `nginx_include`：引用它的剧本（`waf_apply`）
    /// 以「未配置」失败，而不是写进一个空路径。
    pub fn refresh_zaobot_vars(&self) {
        inject_zaobot_vars(&self.engine, &self.cfg, &self.db);
    }

    /// 设置保存后刷新生效名单。
    ///
    /// 读设置（它自己的锁）→ 解析 → 在一次写锁内整体替换 `Vec`。并发的请求
    /// 要么看到旧名单、要么看到新名单，不会读到半份。换名单与写库不在同一个
    /// 事务里，因此保存返回前有一个极短窗口仍按旧名单判定：那个窗口里的请求
    /// 本来就在旧策略下进行，而保存保护已经保证新名单不会把当前来源排除，
    /// 不会出现「刚保存就被锁在外面」的结果。
    pub fn refresh_allow_list(&self) {
        let list = build_allow_list(&self.settings.get_text(ALLOW_CIDRS_KEY));
        *self.allow_list.write().unwrap_or_else(|e| e.into_inner()) = list;
    }

    /// 解析一次数据库连接（M17-04）。路由层用它构造清单客户端；
    /// 剧本引擎用 `DbSecretResolver` 做同样的事。两者共用这一份逻辑，
    /// 不各写一套「怎么读库、怎么解密」。
    pub fn db_client(
        &self,
        id: &str,
        engine: Option<DbEngine>,
    ) -> Result<DbClient, DbResolveError> {
        resolve_db_client(&self.runner, &self.db, &self.key, id, engine)
    }
}

#[cfg(test)]
fn test_computer_allocator() -> PortAllocator {
    PortAllocator::new(
        crate::computer_supervisor::PortRanges::default(),
        Arc::new(crate::computer_supervisor::testing::AlwaysFreeProbe),
    )
}

/// 连接解析失败。**消息里永远不带密文或口令**；`Decrypt` 只说结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbResolveError {
    /// `db_connections` 里没有这个 id。
    NotFound(String),
    /// id / engine / 存储值不合法。
    Invalid(String),
    /// 连接类型与动作要求的 engine 不一致。
    EngineMismatch {
        id: String,
        expected: DbEngine,
        stored: DbEngine,
    },
    /// 密文无法用当前主密钥解开（例如密钥被替换过）。
    Decrypt(String),
    /// 读库本身失败。原文只进日志。
    Internal(String),
}

impl std::fmt::Display for DbResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "数据库连接不存在：{id}"),
            Self::Invalid(msg) => f.write_str(msg),
            Self::EngineMismatch {
                id,
                expected,
                stored,
            } => write!(
                f,
                "连接 `{id}` 的类型是 {}，与要求的 {} 不一致",
                stored.as_str(),
                expected.as_str()
            ),
            Self::Decrypt(id) => write!(
                f,
                "数据库连接 `{id}` 的口令无法解密（主密钥可能已更换）；请重新填写口令"
            ),
            Self::Internal(msg) => write!(f, "读取数据库连接失败：{msg}"),
        }
    }
}

impl std::error::Error for DbResolveError {}

fn parse_db_engine(raw: &str, what: &str) -> Result<DbEngine, DbResolveError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "mysql" => Ok(DbEngine::MySql),
        "postgres" => Ok(DbEngine::Postgres),
        other => Err(DbResolveError::Invalid(format!(
            "{what} 的 engine `{other}` 无效：只能是 mysql 或 postgres"
        ))),
    }
}

/// 解密 `db_connections.password_enc`。空 / NULL 表示免密
/// （socket / peer 认证）。十六进制与 AES-GCM 的原始错误都不外泄。
fn decrypt_db_password(
    key: &MasterKey,
    id: &str,
    enc: Option<&str>,
) -> Result<Option<String>, DbResolveError> {
    let Some(enc) = enc.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let blob = hex::decode(enc).map_err(|_| DbResolveError::Decrypt(id.to_string()))?;
    let plain = key
        .decrypt_str(&blob)
        .map_err(|_| DbResolveError::Decrypt(id.to_string()))?;
    Ok(Some(plain))
}

/// 把 `db_connections` 的一行变成可用的客户端。
///
/// - `local` → 本机默认（MySQL root+socket / PostgreSQL postgres+peer）
/// - 其它 id → 查库、解密、按 socket 优先 / TCP 回落组装
///
/// `engine` 为 `Some` 时是调用方的要求（动作的 `engine` 参数），必须与
/// 存储值一致；为 `None` 时按存储值决定（Agent 工具只拿到 connection id）。
pub fn resolve_db_client(
    runner: &Arc<dyn CommandRunner>,
    db: &Db,
    key: &MasterKey,
    id: &str,
    engine: Option<DbEngine>,
) -> Result<DbClient, DbResolveError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(DbResolveError::Invalid("`connection` 不能为空".into()));
    }
    if id == "local" {
        let engine = engine.ok_or_else(|| {
            DbResolveError::Invalid("`connection: local` 需要同时指定 engine".into())
        })?;
        return Ok(DbClient::local_default(runner.clone(), engine));
    }

    let row = db
        .get_db_connection(id)
        .map_err(|e| DbResolveError::Internal(e.to_string()))?
        .ok_or_else(|| DbResolveError::NotFound(id.to_string()))?;

    let stored = parse_db_engine(&row.engine, "连接")?;
    if let Some(expected) = engine
        && expected != stored
    {
        return Err(DbResolveError::EngineMismatch {
            id: id.to_string(),
            expected,
            stored,
        });
    }

    let port: u16 = u16::try_from(row.port)
        .map_err(|_| DbResolveError::Invalid(format!("连接 `{id}` 的端口 {} 无效", row.port)))?;
    if port == 0 {
        return Err(DbResolveError::Invalid(format!(
            "连接 `{id}` 的端口不能为 0"
        )));
    }

    let password = decrypt_db_password(key, id, row.password_enc.as_deref())?;
    let socket = row
        .socket
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from);

    let endpoint = DbEndpoint {
        socket: socket.clone(),
        host: if row.host.trim().is_empty() {
            "127.0.0.1".into()
        } else {
            row.host.clone()
        },
        port,
    };
    let has_pass = password.is_some();
    let mut client = DbClient::new(
        runner.clone(),
        stored,
        endpoint,
        DbCredentials::new(row.username.clone(), password),
    );
    // PostgreSQL 的本地 peer：socket 连接且没有口令时以 postgres 运行。
    // TCP + 免密（pg_hba trust）不切用户——切了反而连不上。
    if stored == DbEngine::Postgres && socket.is_some() && !has_pass {
        client = client.with_run_as("postgres");
    }
    Ok(client)
}

/// 剧本引擎的连接解析器。生产路径在 [`AppState::assemble`] 注入一次。
pub struct DbSecretResolver {
    runner: Arc<dyn CommandRunner>,
    db: Db,
    key: Arc<MasterKey>,
}

impl DbSecretResolver {
    pub fn new(runner: Arc<dyn CommandRunner>, db: Db, key: Arc<MasterKey>) -> Self {
        Self { runner, db, key }
    }
}

impl zaobot_playbook::DbConnResolver for DbSecretResolver {
    fn resolve(&self, id: &str, engine: Option<DbEngine>) -> Result<DbClient, String> {
        resolve_db_client(&self.runner, &self.db, &self.key, id, engine).map_err(|e| e.to_string())
    }
}

/// 设置里需要 server 侧解析的键。挂到 core 的校验钩子上，保存与启动加载共用。
fn settings_validators() -> HashMap<&'static str, ValueValidator> {
    HashMap::from([(
        ALLOW_CIDRS_KEY,
        crate::http_guard::validate_allow_cidrs as ValueValidator,
    )])
}

fn inject_zaobot_vars(engine: &Engine, cfg: &Config, db: &Db) {
    engine.set_zaobot_value("data_dir", cfg.data_dir.to_string_lossy().to_string());
    // compose 剧本的根固定是 `<data_dir>/compose`（ADR-015 决策三）。
    // 不注入时引擎以「未配置」拒绝 compose 动作，这是 fail-closed。
    engine.set_zaobot_value(
        "compose_root",
        cfg.data_dir.join("compose").to_string_lossy().to_string(),
    );
    // 数据库备份根（M17-04）：db_dump / db_restore 的 backup_dir 缺省值。
    // 动作仍会拼 `<根>/<engine>`，与 ADR-018 决策七的目录结构一致。
    engine.set_zaobot_value(
        "db_backup_dir",
        cfg.data_dir
            .join("backups/db")
            .to_string_lossy()
            .to_string(),
    );
    match db.get_managed("nginx").ok().flatten() {
        Some(row) => {
            let paths = row.path_list();
            // 纳管记录 paths[1] 是 `.../conf.d/00-zaobot.conf`（见 routes_env::adopt_nginx）。
            if let Some(include) = paths
                .get(1)
                .cloned()
                .or_else(|| paths.into_iter().find(|p| p.ends_with("00-zaobot.conf")))
            {
                engine.set_zaobot_value("nginx_include", include);
            } else {
                engine.remove_zaobot_value("nginx_include");
            }
        }
        None => engine.remove_zaobot_value("nginx_include"),
    }
}

fn parse_trusted_proxies(list: &[String]) -> zaobot_core::Result<Vec<Cidr>> {
    list.iter()
        .map(|s| {
            Cidr::parse(s)
                .map_err(|e| zaobot_core::CoreError::Invalid(format!("可信代理 `{s}` 无效：{e}")))
        })
        .collect()
}

// ---------- docker 探测缓存 ----------

/// 一次探测的结果。给 `/api/containers/status` 用。
///
/// `daemon` 与 `installed` 同时为 true 的依据是 `docker --version` 能跑
/// （ADR-015 的探测就是这一步）。真正的 daemon 可达性由任一读接口暴露：
/// 连不上时它们返回 503，页面上的「重新检测」再用 `?refresh=1` 重探。
#[derive(Debug, Clone, Serialize)]
pub struct DockerProbe {
    pub installed: bool,
    pub daemon: bool,
    pub version: Option<String>,
    pub reason: Option<String>,
}

impl DockerProbe {
    fn from_cache(cache: &DockerCache) -> Self {
        Self {
            installed: cache.client.is_some(),
            daemon: cache.client.is_some(),
            version: cache.version.clone(),
            reason: cache.reason.clone(),
        }
    }
}

#[derive(Default)]
struct DockerCache {
    /// 是否已经探测过。`Option<DockerClient>` 只有两态，分不出「还没探测」
    /// 与「探测过、没装」；前者要跑一次 `docker --version`，后者不该再跑。
    detected: bool,
    client: Option<Arc<DockerClient>>,
    version: Option<String>,
    /// 没装 / 探测失败的原因，原样给界面看。
    reason: Option<String>,
}

/// docker 客户端与探测缓存。
///
/// 只缓存探测结果，不缓存任何业务查询：容器列表 5 秒刷新一次，缓存它只会
/// 让界面看到旧状态。daemon 中途挂掉时**不自动重探**——那会把每个列表请求
/// 都变成「探测 + 列表」两次 docker 调用；由用户点「重新检测」显式刷新。
pub struct DockerState {
    inner: Mutex<DockerCache>,
    /// 串行化探测。std 锁不能跨 await 持有，这里用一把 tokio 锁包住探测过程，
    /// 避免并发首屏各跑一次 `docker --version`。
    probe_gate: AsyncMutex<()>,
}

impl Default for DockerState {
    fn default() -> Self {
        Self::new()
    }
}

impl DockerState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(DockerCache::default()),
            probe_gate: AsyncMutex::new(()),
        }
    }

    /// 拿一个可用的客户端。`None` = 没装（或探测失败），错误原因见 `probe()`。
    pub async fn get(&self, runner: Arc<dyn CommandRunner>) -> Option<Arc<DockerClient>> {
        self.ensure_probed(runner).await;
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .client
            .clone()
    }

    /// 探测（已缓存时直接返回缓存）。`?refresh=1` 先 `invalidate()` 再调这里。
    pub async fn probe(&self, runner: Arc<dyn CommandRunner>) -> DockerProbe {
        self.ensure_probed(runner).await;
        let cache = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        DockerProbe::from_cache(&cache)
    }

    /// 「重新检测」：下次 `probe()` 重新跑 docker。
    pub fn invalidate(&self) {
        *self.inner.lock().unwrap_or_else(|e| e.into_inner()) = DockerCache::default();
    }

    async fn ensure_probed(&self, runner: Arc<dyn CommandRunner>) {
        if self.cached().is_some() {
            return;
        }

        let _gate = self.probe_gate.lock().await;
        // 双检：等锁期间别的请求可能已经探测完了。
        if self.cached().is_some() {
            return;
        }

        // ADR-015 的探测就是 `docker --version`。版本号从同一条 CLI 上再取一次，
        // 缓存在这里——状态接口因此不会每次访问都拉起两个进程。
        let (client, version, reason) = match DockerClient::detect(runner).await {
            Ok(client) => {
                let version = client
                    .version()
                    .await
                    .ok()
                    .and_then(|raw| parse_version(&raw));
                (Some(Arc::new(client)), version, None)
            }
            Err(err) => (None, None, Some(err.to_string())),
        };

        let mut cache = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        cache.detected = true;
        cache.client = client;
        cache.version = version;
        cache.reason = reason;
    }

    fn cached(&self) -> Option<DockerProbe> {
        let cache = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        cache.detected.then(|| DockerProbe::from_cache(&cache))
    }
}

/// `Docker version 27.3.1, build abc` → `27.3.1`；解析不了就返回原文。
fn parse_version(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let version = raw.strip_prefix("Docker version ").unwrap_or(raw);
    let version = version.split(',').next().unwrap_or("").trim();
    (!version.is_empty()).then(|| version.to_string())
}

// ---------- 两步验证 challenge ----------

/// 第一步（密码已验证）签发的凭据，第二步（TOTP）凭它完成登录。
///
/// **内存表**：进程重启即全部失效，这是特性。challenge 绑定用户名与 IP，
/// 单次使用（取出即删），TTL 120 秒。
#[derive(Debug, Clone)]
pub struct LoginChallenge {
    pub username: String,
    pub ip: String,
    pub expires_at: i64,
    /// 第一步已经验过密码。留这个字段是为了第二步不必重新跑一次 Argon2；
    /// 目前签发时恒为 true。
    pub user_verified: bool,
    /// 插入顺序的依据：超过上限时淘汰最旧的。
    pub created_at: i64,
}

pub const CHALLENGE_TTL_SECS: i64 = 120;
/// 内存表上限。正常用量是「一两个登录正在等第二步」，一万是给滥用留的余量。
pub const MAX_CHALLENGES: usize = 10_000;

/// 第一步 challenge 的表。时钟可注入，测试能站在 TTL 之后。
pub struct ChallengeStore {
    inner: Mutex<HashMap<String, LoginChallenge>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for ChallengeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ChallengeStore {
    pub fn new() -> Self {
        Self::with_clock(system_now)
    }

    pub fn with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        Self {
            inner: Mutex::new(HashMap::new()),
            clock: Arc::new(clock),
        }
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// 签发一个 challenge（64 位 hex），返回它的 key。
    ///
    /// 清理都在签发路径上：表满（10000）时先清过期项，仍然满则淘汰
    /// `created_at` 最早的。正常流量下表里只有个位数条目；用户放弃第二步
    /// 留下的过期项最多把表撑到上限，下次到顶时一并清掉。进程重启即全清。
    pub fn issue(&self, username: &str, ip: &str, user_verified: bool) -> String {
        let now = self.now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= MAX_CHALLENGES {
            map.retain(|_, c| c.expires_at > now);
            if map.len() >= MAX_CHALLENGES
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, c)| c.created_at)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }
        let key = zaobot_core::auth::generate_token();
        map.insert(
            key.clone(),
            LoginChallenge {
                username: username.to_string(),
                ip: ip.to_string(),
                expires_at: now + CHALLENGE_TTL_SECS,
                user_verified,
                created_at: now,
            },
        );
        key
    }

    /// 取出即删：无论第二步成败，同一个 challenge 都不能再用。
    pub fn take(&self, key: &str) -> Option<LoginChallenge> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key)
    }

    /// 清掉已过期的项。给测试与将来的定期维护用。
    pub fn sweep(&self) {
        let now = self.now();
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, c| c.expires_at > now);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------- 文件页再认证 token ----------

/// 敏感写入凭据的有效期（秒）。任务书 M15-08 定的是 60 秒。
pub const FILE_REAUTH_TTL_SECS: i64 = 60;

#[derive(Debug, Clone)]
pub struct FileReauthGrant {
    pub user_id: i64,
    /// 签发时登录会话的 cookie token 哈希（与 `sessions.token_hash` 同一个值）。
    /// 换个会话拿着同一个 token 也不行。
    pub session_hash: String,
    /// 签发时绑定的操作（M15-10）：`write`/`mkdir`/…/`restore` 之一。
    /// 只能用于同类操作，跨操作一律拒绝。
    pub scope: String,
    pub expires_at: i64,
    pub created_at: i64,
}

/// 文件页敏感写入的一次性再认证凭据表。
///
/// - **纯内存**：进程重启即全部失效，这是特性。
/// - **只存哈希**：`map` 的 key 是 token 的 SHA-256；原 token 只在签发响应里
///   出现一次，不落日志、不进审计。
/// - **四重绑定**：user_id + 登录会话 cookie 哈希 + 操作 scope + 60 秒 TTL。
/// - **一次性**：`consume` 取出即删；过期、已用、跨用户、跨会话、跨操作
///   一律 false。
///
/// 与登录 challenge 的区别：challenge 绑用户名与 IP，供 TOTP 第二步；
/// 这里绑的是已登录身份与会话，密码只在 `/api/files/reauth` 那一次校验里出现。
pub struct FileReauthStore {
    inner: Mutex<HashMap<String, FileReauthGrant>>,
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for FileReauthStore {
    fn default() -> Self {
        Self::new()
    }
}

impl FileReauthStore {
    pub fn new() -> Self {
        Self::with_clock(system_now)
    }

    pub fn with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        Self {
            inner: Mutex::new(HashMap::new()),
            clock: Arc::new(clock),
        }
    }

    pub fn now(&self) -> i64 {
        (self.clock)()
    }

    /// 签发一个 32 字节随机 token（hex 64 字符，≥256-bit），返回**原文**。
    /// 表里只留哈希；`scope` 与 token 一起绑定，只能用于该类操作。
    /// 清理都在签发路径上：先扫掉过期项。
    pub fn issue(&self, user_id: i64, session_hash: &str, scope: &str) -> String {
        let now = self.now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, grant| grant.expires_at > now);
        let token = zaobot_core::auth::generate_token();
        let key = zaobot_core::auth::hash_token(&token);
        map.insert(
            key,
            FileReauthGrant {
                user_id,
                session_hash: session_hash.to_string(),
                scope: scope.to_string(),
                expires_at: now + FILE_REAUTH_TTL_SECS,
                created_at: now,
            },
        );
        token
    }

    /// 消费凭据。**取出即删**：无论成败，同一个 token 都不能再用第二次
    /// （scope 不匹配也删，防止拿去重试别的操作）。
    /// user_id、会话、scope 不匹配或已过期都返回 false。
    pub fn consume(&self, token: &str, user_id: i64, session_hash: &str, op: &str) -> bool {
        let key = zaobot_core::auth::hash_token(token);
        let now = self.now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match map.remove(&key) {
            Some(grant) => {
                grant.user_id == user_id
                    && grant.session_hash == session_hash
                    && grant.scope == op
                    && grant.expires_at > now
            }
            None => false,
        }
    }

    /// 清掉已过期项。签发路径会顺手清理；这里留给测试与将来的定期维护。
    pub fn sweep(&self) {
        let now = self.now();
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, grant| grant.expires_at > now);
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------- 登录失败计数 ----------

/// 登录失败计数。纯内存，重启清零——够用，且不写盘。
///
/// 为什么需要：宝塔历史事故里相当一部分是面板端口暴露 + 弱口令被爆破。
/// 面板本身是 root 入口，限流是底线而不是加分项。
///
/// 语义（ADR-013 §6）：
/// - 只数 15 分钟窗口内的失败，窗口外的不算
/// - 两个键：`{ip}|{username}` 阈值 5、`{ip}|*` 阈值 20，任一达到锁 300 秒
/// - 登录成功只清 `{ip}|{username}`，不清 `{ip}|*`
/// - 表项上限 10000，超出先清过期、再淘汰最久没更新的
pub struct LoginGuard {
    inner: Mutex<HashMap<String, Attempt>>,
    /// 可注入的时钟。窗口与锁定都要能测，不能用 SystemTime 写死。
    clock: Arc<dyn Fn() -> i64 + Send + Sync>,
}

#[derive(Debug, Clone)]
struct Attempt {
    /// 窗口内的失败时刻。
    fails: Vec<i64>,
    locked_until: i64,
    updated_at: i64,
}

const WINDOW_SECS: i64 = 15 * 60;
const USER_MAX_FAILS: u32 = 5;
const IP_MAX_FAILS: u32 = 20;
const LOCK_SECS: i64 = 300;
const MAX_ENTRIES: usize = 10_000;

impl Default for LoginGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl LoginGuard {
    pub fn new() -> Self {
        Self::with_clock(system_now)
    }

    pub fn with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        Self {
            inner: Mutex::new(HashMap::new()),
            clock: Arc::new(clock),
        }
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    /// 一个键的阈值。`|*` 是按 IP 计数的那一个。
    fn threshold(key: &str) -> u32 {
        if key.ends_with("|*") {
            IP_MAX_FAILS
        } else {
            USER_MAX_FAILS
        }
    }

    /// 返回 Err(剩余秒数) 表示仍在锁定期。
    pub fn check(&self, key: &str) -> Result<(), i64> {
        let now = self.now();
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(key) {
            Some(a) if a.locked_until > now => Err(a.locked_until - now),
            _ => Ok(()),
        }
    }

    /// 同时看「IP + 用户名」与「IP」。任一在锁定期就返回剩余秒数。
    pub fn check_login(&self, ip: &str, username: &str) -> Result<(), i64> {
        let now = self.now();
        let user_key = format!("{ip}|{username}");
        let ip_key = format!("{ip}|*");
        let map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut wait = 0;
        for key in [&user_key, &ip_key] {
            if let Some(a) = map.get(key)
                && a.locked_until > now
            {
                wait = wait.max(a.locked_until - now);
            }
        }
        if wait > 0 { Err(wait) } else { Ok(()) }
    }

    /// 记录一次失败，返回是否刚刚触发锁定。
    pub fn record_fail(&self, key: &str) -> bool {
        self.record_key(key, Self::threshold(key))
    }

    /// 登录失败：同时记「IP + 用户名」与「IP」，任一触发锁定都返回 true。
    pub fn record_login_fail(&self, ip: &str, username: &str) -> bool {
        let a = self.record_key(&format!("{ip}|{username}"), USER_MAX_FAILS);
        let b = self.record_key(&format!("{ip}|*"), IP_MAX_FAILS);
        a || b
    }

    fn record_key(&self, key: &str, threshold: u32) -> bool {
        let now = self.now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        if !map.contains_key(key) && map.len() >= MAX_ENTRIES {
            sweep_map(&mut map, now);
            if map.len() >= MAX_ENTRIES
                && let Some(oldest) = map
                    .iter()
                    .min_by_key(|(_, a)| a.updated_at)
                    .map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
        }

        let entry = map.entry(key.to_string()).or_insert_with(|| Attempt {
            fails: Vec::new(),
            locked_until: 0,
            updated_at: now,
        });
        // 窗口外的失败不算：三天前输错的两次，今天不该还挂着。
        let cutoff = now - WINDOW_SECS;
        entry.fails.retain(|t| *t > cutoff);
        entry.fails.push(now);
        entry.updated_at = now;

        if entry.fails.len() as u32 >= threshold {
            entry.fails.clear();
            entry.locked_until = now + LOCK_SECS;
            true
        } else {
            false
        }
    }

    pub fn clear(&self, key: &str) {
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        map.remove(key);
    }

    /// 定期清理过期条目。窗口外的失败与过期的锁定都删掉。
    pub fn sweep(&self) {
        let now = self.now();
        let mut map = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        sweep_map(&mut map, now);
    }

    /// 表项数。测试用，也便于将来暴露指标。
    pub fn len(&self) -> usize {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn sweep_map(map: &mut HashMap<String, Attempt>, now: i64) {
    let cutoff = now - WINDOW_SECS;
    map.retain(|_, a| a.locked_until > now || a.fails.last().is_some_and(|t| *t > cutoff));
}

fn system_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------- 口令校验闸 ----------

const PASSWORD_CONCURRENCY: usize = 4;
const PASSWORD_WAIT_SECS: u64 = 5;

/// Argon2 是 CPU 密集的，每次占一个运行时线程几十毫秒。并发不设上限时，
/// 几十个登录请求就能把 1 核的 VPS 占满——不需要知道任何口令。
///
/// 最多 4 个同时算，超出的排队最多 5 秒，仍拿不到返回 429。
pub struct PasswordGate {
    sem: tokio::sync::Semaphore,
    #[cfg(test)]
    in_flight: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    peak: std::sync::atomic::AtomicUsize,
}

impl Default for PasswordGate {
    fn default() -> Self {
        Self::new()
    }
}

impl PasswordGate {
    pub fn new() -> Self {
        Self {
            sem: tokio::sync::Semaphore::new(PASSWORD_CONCURRENCY),
            #[cfg(test)]
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            peak: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    pub async fn verify(&self, password: String, hash: String) -> Result<bool, ApiError> {
        let permit = self.acquire().await?;
        #[cfg(test)]
        self.enter();
        let joined = tokio::task::spawn_blocking(move || {
            zaobot_core::auth::verify_password(&password, &hash)
        })
        .await;
        #[cfg(test)]
        self.leave();
        drop(permit);
        joined.map_err(|e| {
            tracing::error!(error = %e, "口令校验任务失败");
            ApiError::Internal("登录服务暂时不可用".into())
        })
    }

    pub async fn hash(&self, password: String) -> Result<String, ApiError> {
        let permit = self.acquire().await?;
        #[cfg(test)]
        self.enter();
        let joined =
            tokio::task::spawn_blocking(move || zaobot_core::auth::hash_password(&password)).await;
        #[cfg(test)]
        self.leave();
        drop(permit);
        let hashed = joined.map_err(|e| {
            tracing::error!(error = %e, "口令哈希任务失败");
            ApiError::Internal("登录服务暂时不可用".into())
        })?;
        hashed.map_err(ApiError::from)
    }

    async fn acquire(&self) -> Result<tokio::sync::SemaphorePermit<'_>, ApiError> {
        tokio::time::timeout(Duration::from_secs(PASSWORD_WAIT_SECS), self.sem.acquire())
            .await
            .map_err(|_| ApiError::Busy("登录请求过多，请稍后重试".into()))?
            .map_err(|_| ApiError::Busy("登录请求过多，请稍后重试".into()))
    }

    #[cfg(test)]
    fn enter(&self) {
        use std::sync::atomic::Ordering;
        let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(n, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn leave(&self) {
        self.in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub fn peak_concurrency(&self) -> usize {
        self.peak.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    #[test]
    fn locks_after_five_failures() {
        let g = LoginGuard::new();
        for i in 0..4 {
            assert!(!g.record_fail("1.1.1.1|admin"), "第 {i} 次不该锁");
            assert!(g.check("1.1.1.1|admin").is_ok());
        }
        assert!(g.record_fail("1.1.1.1|admin"));
        assert!(g.check("1.1.1.1|admin").is_err());
    }

    #[test]
    fn clear_unlocks() {
        let g = LoginGuard::new();
        g.record_fail("k");
        g.clear("k");
        assert!(g.check("k").is_ok());
    }

    #[test]
    fn failures_outside_window_do_not_count() {
        let t = Arc::new(AtomicI64::new(1_000_000));
        let clock = {
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        };
        let g = LoginGuard::with_clock(clock);
        for _ in 0..4 {
            assert!(!g.record_fail("1.1.1.1|admin"));
        }
        // 拨过 15 分钟：之前那 4 次不算数
        t.fetch_add(WINDOW_SECS + 1, Ordering::SeqCst);
        assert!(!g.record_fail("1.1.1.1|admin"), "窗口外失败不该累计");
        assert!(g.check("1.1.1.1|admin").is_ok());
    }

    #[test]
    fn sweep_removes_stale_and_expired_entries() {
        let t = Arc::new(AtomicI64::new(1_000_000));
        let clock = {
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        };
        let g = LoginGuard::with_clock(clock);
        g.record_fail("a|u");
        assert_eq!(g.len(), 1);
        t.fetch_add(WINDOW_SECS + 1, Ordering::SeqCst);
        g.sweep();
        assert_eq!(g.len(), 0, "窗口外的失败必须被清掉");
    }

    #[test]
    fn per_ip_key_locks_at_twenty() {
        let g = LoginGuard::new();
        for i in 0..19 {
            assert!(!g.record_login_fail("1.1.1.1", &format!("u{i}")));
        }
        assert!(g.record_login_fail("1.1.1.1", "u19"));
        assert!(g.check_login("1.1.1.1", "another").is_err());
    }

    #[test]
    fn table_is_capped() {
        let g = LoginGuard::new();
        for i in 0..(MAX_ENTRIES + 1) {
            g.record_fail(&format!("10.0.0.1|u{i}"));
        }
        assert!(g.len() <= MAX_ENTRIES, "len={}", g.len());
    }

    #[tokio::test]
    async fn password_gate_limits_concurrency_to_four() {
        let gate = Arc::new(PasswordGate::new());
        let hash = zaobot_core::auth::hash_password("Gate-Password-1").unwrap();
        let mut tasks = Vec::new();
        for _ in 0..12 {
            let gate = gate.clone();
            let hash = hash.clone();
            tasks.push(tokio::spawn(async move {
                gate.verify("Gate-Password-1".into(), hash).await.unwrap()
            }));
        }
        for t in tasks {
            assert!(t.await.unwrap());
        }
        assert!(
            gate.peak_concurrency() <= PASSWORD_CONCURRENCY,
            "并发 {} 超过上限",
            gate.peak_concurrency()
        );
    }

    // ---------- challenge 表 ----------

    #[test]
    fn challenge_is_single_use_and_bound_to_inputs() {
        let store = ChallengeStore::new();
        let key = store.issue("admin", "203.0.113.7", true);
        assert_eq!(key.len(), 64, "challenge 是 32 字节 hex");

        let got = store.take(&key).expect("第一次必须取得到");
        assert_eq!(got.username, "admin");
        assert_eq!(got.ip, "203.0.113.7");
        assert!(got.user_verified);
        assert_eq!(got.expires_at - got.created_at, CHALLENGE_TTL_SECS);
        assert!(store.take(&key).is_none(), "同一个 challenge 不能取两次");
        assert!(store.is_empty());
    }

    #[test]
    fn challenge_expires_after_two_minutes_with_injected_clock() {
        let t = Arc::new(AtomicI64::new(1_000_000));
        let clock = {
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        };
        let store = ChallengeStore::with_clock(clock);
        let key = store.issue("admin", "local", true);
        let entry = store.take(&key).unwrap();
        t.fetch_add(CHALLENGE_TTL_SECS, Ordering::SeqCst);
        assert!(
            entry.expires_at <= store.now(),
            "TTL 到期后调用方的过期判断应当成立"
        );

        // 显式 sweep 清掉过期项（签发路径只在到上限时才顺带清）。
        // 用户放弃第二步留下的条目，靠 TTL 判断 + 到顶清理 + 进程重启兜底。
        let _ = store.issue("admin", "local", true);
        t.fetch_add(CHALLENGE_TTL_SECS + 1, Ordering::SeqCst);
        store.sweep();
        assert!(store.is_empty());
    }

    #[test]
    fn challenge_table_is_capped() {
        // 时钟冻结：没有任何条目过期，表满之后只能靠淘汰腾位置。
        let store = ChallengeStore::with_clock(|| 1_000_000);
        for i in 0..=MAX_CHALLENGES {
            store.issue(&format!("u{i}"), "local", true);
        }
        assert_eq!(
            store.len(),
            MAX_CHALLENGES,
            "第 {} 个之后必须停在 {MAX_CHALLENGES}",
            MAX_CHALLENGES + 1
        );
    }

    // ---------- 文件页再认证 token ----------

    fn session_hash(raw: &str) -> String {
        zaobot_core::auth::hash_token(raw)
    }

    #[test]
    fn file_reauth_token_is_hashed_single_use_and_bound_to_user_and_session() {
        let store = FileReauthStore::new();
        let session = session_hash("session-a");
        let token = store.issue(7, &session, "write");
        assert_eq!(token.len(), 64, "32 字节 hex");
        assert_eq!(store.len(), 1);

        // 表里只有哈希，没有原 token；scope 与 token 一起入表。
        let raw = store.inner.lock().unwrap();
        assert!(!raw.contains_key(&token), "表里不能存原 token");
        let grant = raw
            .get(&zaobot_core::auth::hash_token(&token))
            .expect("表里必须有哈希键");
        assert_eq!(grant.scope, "write");
        drop(raw);

        assert!(
            !store.consume(&token, 7, &session_hash("session-b"), "write"),
            "跨会话拒绝"
        );
        // 跨会话的失败也已消费（一次性），重新签发再测用户与成功路径。
        let token = store.issue(7, &session, "write");
        assert!(!store.consume(&token, 8, &session, "write"), "跨用户拒绝");
        let token = store.issue(7, &session, "write");
        assert!(store.consume(&token, 7, &session, "write"));
        assert!(
            !store.consume(&token, 7, &session, "write"),
            "一次性：第二次拒绝"
        );
        assert!(store.is_empty());
    }

    #[test]
    fn file_reauth_token_is_bound_to_the_issued_scope() {
        let store = FileReauthStore::new();
        let session = session_hash("session-a");

        // 跨操作拒绝，且不匹配同样取出即删（不能拿去重试正确操作）。
        let token = store.issue(7, &session, "write");
        assert!(!store.consume(&token, 7, &session, "delete"), "跨操作拒绝");
        assert!(store.is_empty(), "scope 不匹配也要删掉");
        assert!(
            !store.consume(&token, 7, &session, "write"),
            "跨操作尝试后，原 scope 也不能再用"
        );

        // 正确 scope 才能成功；每类 scope 各自独立。
        for scope in [
            "write", "mkdir", "rename", "copy", "chmod", "delete", "upload", "compress", "extract",
            "restore",
        ] {
            let token = store.issue(7, &session, scope);
            assert!(
                store.consume(&token, 7, &session, scope),
                "{scope} 应当成功"
            );
        }
        assert!(store.is_empty());
    }

    #[test]
    fn file_reauth_token_expires_after_sixty_seconds() {
        let t = Arc::new(AtomicI64::new(1_000_000));
        let clock = {
            let t = t.clone();
            move || t.load(Ordering::SeqCst)
        };
        let store = FileReauthStore::with_clock(clock);
        let session = session_hash("session-a");
        let token = store.issue(1, &session, "write");
        t.fetch_add(FILE_REAUTH_TTL_SECS, Ordering::SeqCst);
        assert!(
            !store.consume(&token, 1, &session, "write"),
            "TTL 到期即拒绝"
        );

        let fresh = store.issue(1, &session, "delete");
        t.fetch_add(FILE_REAUTH_TTL_SECS + 1, Ordering::SeqCst);
        store.sweep();
        assert!(store.is_empty(), "过期项必须被清掉");
        let _ = fresh;
    }
}
