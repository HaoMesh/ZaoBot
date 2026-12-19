//! HTTP 层。所有路由、鉴权、静态资源都在这里。
//!
//! 路由顺序反映产品结构：先有强类型工具，再有 HTTP 接口。
//! 每个业务接口背后都应该能指到一个 `zaobot-tools` 里的类型定义——指不到的，
//! 说明它只是 CRUD 外壳，还没进 Agent 的能力范围。

pub mod agent_approvals;
pub mod alerting;
pub mod api_keys;
pub mod assets;
pub mod auth;
pub mod bot_routines;
pub mod cert_renewal;
pub mod client_attachments;
pub mod client_contract;
pub mod client_runs;
pub mod client_sse;
pub mod computer_supervisor;
pub mod device_auth;
pub mod error;
pub mod http_guard;
pub mod maintenance;
pub mod mcp;
pub mod mcp_client;
pub mod openapi;
pub mod propose;
pub mod provider;
pub mod routes;
pub mod routes_agent;
pub mod routes_agent_sessions;
pub mod routes_alerts;
pub mod routes_api_keys;
pub mod routes_apps;
pub mod routes_audit;
pub mod routes_auth_totp;
pub mod routes_backup;
pub mod routes_bots;
pub mod routes_certs;
pub mod routes_cleanup;
pub mod routes_computers;
pub mod routes_connectors;
pub mod routes_containers;
pub mod routes_dbadmin;
pub mod routes_disks;
pub mod routes_draft;
pub mod routes_env;
pub mod routes_fail2ban;
pub mod routes_files;
pub mod routes_firewall;
pub mod routes_host_sites;
pub mod routes_knowledge;
pub mod routes_logs;
pub mod routes_metric;
pub mod routes_network;
pub mod routes_nginx;
pub mod routes_overview;
pub mod routes_playbook;
pub mod routes_ports;
pub mod routes_presets;
pub mod routes_processes;
pub mod routes_provider;
pub mod routes_registries;
pub mod routes_runtimes;
pub mod routes_schedule;
pub mod routes_security;
pub mod routes_services;
pub mod routes_settings;
pub mod routes_site;
pub mod routes_site_import;
pub mod routes_sites_ext;
pub mod routes_snapshot;
pub mod routes_ssh;
pub mod routes_system;
pub mod routes_terminal;
pub mod routes_timers;
pub mod routes_users;
pub mod routes_v1;
pub mod routes_waf;
pub mod run_hub;
pub mod sampler;
pub mod scheduler;
pub mod state;
pub mod system_updates;
pub mod tls;
pub mod webhook;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{delete, get, patch, post, put};
use state::AppState;
use tower_http::catch_panic::CatchPanicLayer;
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

/// 请求体上限。文件上传（M15）将来自己声明，走流式。
const BODY_LIMIT_BYTES: usize = 1024 * 1024;

pub fn build_router(state: AppState) -> Router {
    let csp_header = axum::http::HeaderValue::from_str(http_guard::content_security_policy())
        .expect("CSP 是静态 ASCII 字符串");

    // clean URL 白名单来自 `route-paths.json`（build.rs 嵌入），非法清单直接
    // 启动失败，不等首个请求再 panic。
    assets::init_routes().unwrap_or_else(|e| panic!("{e}"));

    // 「长」组：剧本执行、提案批准、定时立即执行、Agent 对话。
    // 这些动作本身就可能跑几十秒，不能挂 30 s 的超时。
    let long = Router::new()
        .route("/bot/chat", post(routes_agent::chat))
        // 停止按钮：chat_id 来自流第一帧 session 事件
        .route(
            "/bot/chat/{chat_id}/cancel",
            post(routes_agent::cancel_chat),
        )
        .route("/playbooks/{id}/run", post(routes_playbook::run))
        // 进度流是长连接：重放 + 跟随，不能挂 30 秒超时。
        .route("/runs/{id}/events", get(routes_playbook::run_events))
        .route("/drafts/{id}/approve", post(routes_draft::approve))
        .route("/schedules/{id}/run", post(routes_schedule::run_now))
        .route("/env/scan", post(routes_env::rescan))
        .route("/env/adopt", post(routes_env::adopt))
        .route("/env/release", post(routes_env::release))
        // 面板整体备份：创建/校验/下载都可能跑很久（打包、Argon2、解包校验），
        // 放「长」组。恢复不在这里做——必须停面板后走 CLI `zaobot restore`。
        .route(
            "/backups",
            get(routes_backup::list).post(routes_backup::create),
        )
        .route("/backups/{file}/verify", post(routes_backup::verify))
        .route(
            "/backups/{file}/download",
            get(routes_backup::download).post(routes_backup::download_ticket),
        )
        .route("/backups/{file}", delete(routes_backup::delete))
        .route("/waf/apply", post(routes_waf::apply))
        .route("/waf/disable", post(routes_waf::disable))
        .route("/waf/ban", post(routes_waf::ban))
        // 证书签发 / 续期会跑 certbot（DNS 与 CA 往返），30 秒不够。
        .route("/certs/acme", post(routes_certs::acme))
        .route("/certs/{id}/renew", post(routes_certs::renew))
        // 这三个会跑宿主机扫描或外部请求，30 秒不够
        .route("/providers/{id}/probe", post(routes_provider::probe))
        // 数据库连接探测真的去连库，30 秒上限不够（M17-04）。
        .route("/db/connections/{id}/probe", post(routes_dbadmin::probe))
        // 运行态诊断同样要先启动 mysql/psql 客户端，放「长」组；
        // 只读，不接受 SQL 参数。
        .route(
            "/db/{connection}/diagnostics",
            get(routes_dbadmin::diagnostics),
        )
        .route("/db/{connection}/processes", get(routes_dbadmin::processes))
        // 备份完整性校验：只读文件，不连数据库；gzip -t / pg_restore --list
        // 各自 30 秒上限，放「长」组。
        .route(
            "/db/{connection}/backups/{file}/verify",
            post(routes_dbadmin::verify_backup),
        )
        .route("/security", get(routes_security::show))
        // 系统更新只读检查：固定 argv 的 `apt-get -s dist-upgrade` 最长 30 秒，
        // 短组外层 30 秒会抢先切断，所以放「长」组。没有任何写端点。
        .route("/system/updates", get(routes_system::updates))
        // 总览聚合会扫站点目录、探测 docker，可能不止 30 秒；写快捷入口放短组。
        .route("/overview", get(routes_overview::show))
        // MCP Server（ADR-045）：API Key 认证的 JSON-RPC 2.0。工具会调用与
        // overview/runtimes 同级的宿主探测，放「长」组；GET 返回 405
        // （不提供 SSE），DELETE 无状态 204。
        .route(
            "/mcp",
            post(mcp::handle)
                .get(mcp::method_not_allowed)
                .delete(mcp::delete),
        )
        .route("/env", get(routes_env::show))
        // `docker info` 可能 1~3 秒，放到长组。
        .route("/docker/settings", get(routes_containers::settings))
        // 第三方 registry 登录凭据：docker login 可能跨公网、docker logout
        // 也可能等 daemon，各自 30 秒，放「长」组。
        .route(
            "/registries",
            get(routes_registries::list).post(routes_registries::create),
        )
        .route("/registries/{id}", put(routes_registries::update))
        .route("/registries/{id}/logout", post(routes_registries::logout))
        // 文件页的慢操作：流式上传/下载、递归复制、压缩解压。
        // 删除递归统计与删除本身也可能跑很久，所以也在长组（M15-02 修订第 7 条）。
        .route("/files", delete(routes_files::delete))
        .route("/files/copy", post(routes_files::copy))
        .route("/files/compress", post(routes_files::compress))
        .route("/files/extract", post(routes_files::extract))
        // 用量统计与名称搜索自己就有 30 s / 20 s 的遍历上限；放短组会被
        // 外层 30 s 超时抢先切断，拿不到 truncated 的已统计结果。
        .route("/files/usage", get(routes_files::usage))
        .route("/files/search", get(routes_files::search))
        .route(
            "/files/upload",
            put(routes_files::upload)
                .layer(DefaultBodyLimit::max(routes_files::UPLOAD_BODY_LIMIT_BYTES)),
        )
        .route("/files/download", get(routes_files::download))
        // 运行环境状态要依次问 docker / php / systemctl，30 秒不够时就该等；
        // 安装仍只走 `/playbooks/runtime_*/run`，这里没有写端点。
        .route("/runtimes", get(routes_runtimes::show))
        // PHP 扩展只读视图（C38-01）：固定 argv 跑 php<version> -m / --ini，
        // 两条命令各 5 秒；没有启用/停用/安装端点，也不写审计。
        .route(
            "/runtimes/php/extensions",
            get(routes_runtimes::php_extensions),
        )
        // PHP 扩展目录（ADR-043）：固定目录 + dpkg-query / php -m 的只读状态。
        // 写操作只走内置剧本 php_extension。
        .route(
            "/runtimes/php/extension-catalog",
            get(routes_runtimes::php_extension_catalog),
        )
        // Nginx 管理：配置保存会跑 nginx -t 与 reload，放「长」组。
        .route("/nginx/overview", get(routes_nginx::overview))
        .route(
            "/nginx/config",
            get(routes_nginx::read_config).put(routes_nginx::write_config),
        )
        .route("/nginx/load", get(routes_nginx::load))
        .route("/nginx/versions", get(routes_nginx::versions))
        .route("/nginx/error-log", get(routes_nginx::error_log))
        // 审计 CSV 导出可能扫整个时间窗口，10 万行序列化不止 30 秒的余量，
        // 放进「长」组；列表与动作查询仍在短组（M20-02）。
        .route("/audit/export", get(routes_audit::export))
        // 站点备份与恢复（M16-06）：tar 打包与 nginx reload 都可能超过 30 秒，
        // 整组放「长」组。GET 列表同路径同 router，避免同路径跨组合并。
        // 目录由 server 计算；请求里只有域名、可选 dry_run 与备份文件名。
        .route(
            "/sites/{domain}/backups",
            get(routes_sites_ext::list_backups).post(routes_sites_ext::create_backup),
        )
        .route(
            "/sites/{domain}/backups/{file}",
            delete(routes_sites_ext::delete_backup),
        )
        // 备份完整性校验：固定 argv tar -tzf 最多 30 秒，放「长」组；只读。
        .route(
            "/sites/{domain}/backups/{file}/verify",
            post(routes_sites_ext::verify_backup),
        )
        .route("/sites/{domain}/restore", post(routes_sites_ext::restore))
        // 日志中心的清空：当前密码再认证 + 截断 / journal vacuum。
        // 放「长」组，`journalctl --rotate` + `--vacuum-time` 可能超过 30 秒。
        .route("/logs/clear", post(routes_logs::clear))
        // 云电脑 noVNC WebSocket 代理（ADR-069 §3）：与终端一样是长连接，
        // 30 秒 HTTP 超时会掐断会话。查看器由前端原生 noVNC 客户端直连这里；
        // 面板不再代理第三方 noVNC 静态页面（同源第三方脚本）。
        .route(
            "/computers/{id}/vnc/websockify",
            get(routes_computers::vnc_websocket),
        )
        // 宿主站点原地启停（工具型放开）：每条先 `nginx -t` 再 reload，各自 30 秒，
        // 合起来可能超过短组上限，放「长」组。路径只由探测结果推导，见模块文档。
        .route(
            "/sites/host/{domain}/enable",
            post(routes_host_sites::enable),
        )
        .route(
            "/sites/host/{domain}/disable",
            post(routes_host_sites::disable),
        );

    // 「短」组：其余全部，30 s 上限。
    let short = Router::new()
        // ZAO-03A：`/api/v1` 设备身份与配对骨架。独立 fallback 保证未注册
        // 的 v1 路径返回 JSON `api_version_not_supported`，不落 SPA/HTML。
        .nest("/v1", routes_v1::router())
        .route("/bots", get(routes_bots::list))
        .route(
            "/bots/{id}",
            get(routes_bots::detail).patch(routes_bots::update),
        )
        .route(
            "/bots/{id}/memories",
            get(routes_bots::memories).post(routes_bots::create_memory),
        )
        .route(
            "/bots/{id}/memories/{memory_id}",
            patch(routes_bots::update_memory).delete(routes_bots::delete_memory),
        )
        // 全局知识库（v33）：不绑定任何 Bot，所有 Bot 共用。
        .route(
            "/knowledge",
            get(routes_knowledge::list).post(routes_knowledge::create),
        )
        .route(
            "/knowledge/{id}",
            patch(routes_knowledge::update).delete(routes_knowledge::delete),
        )
        .route(
            "/bots/{id}/routines",
            get(routes_bots::routines).post(routes_bots::create_routine),
        )
        .route(
            "/bots/{id}/routines/{routine_id}",
            get(routes_bots::routine_detail)
                .patch(routes_bots::update_routine)
                .delete(routes_bots::delete_routine),
        )
        // ZAO-02：回执历史与手动执行。手动执行只排队并立刻返回 202，
        // 真正的执行在后台任务里，短组 30 秒足够。
        .route(
            "/bots/{id}/routines/{routine_id}/runs",
            get(routes_bots::routine_runs),
        )
        .route(
            "/bots/{id}/routines/{routine_id}/run",
            post(routes_bots::run_routine_now),
        )
        // ZAO-NOTIFY-01：单个例行任务的 Webhook 通知配置。URL 只写不读；
        // GET/PUT 都不返回 URL 或密文。测试发送在短组（最坏 23 秒）。
        .route(
            "/bots/{id}/routines/{routine_id}/notification",
            get(routes_bots::routine_notification).put(routes_bots::update_routine_notification),
        )
        .route(
            "/bots/{id}/routines/{routine_id}/notification/test",
            post(routes_bots::test_routine_notification),
        )
        // Bot 预设（ADR-067）：按用户隔离的指令模板，纯文本 CRUD。
        // 不携带能力/上限，不写 Bot 表，也不触发执行；都在短组（小事务）。
        .route(
            "/presets",
            get(routes_presets::list).post(routes_presets::create),
        )
        .route(
            "/presets/{id}",
            patch(routes_presets::update).delete(routes_presets::delete),
        )
        // MCP 连接器（ADR-068 v1）：账号级外部工具服务。CRUD 与测试都是
        // 小事务；`/test` 在短组，客户端自身有 30 秒调用上限。
        .route(
            "/connectors",
            get(routes_connectors::list).post(routes_connectors::create),
        )
        .route(
            "/connectors/{id}",
            get(routes_connectors::detail)
                .patch(routes_connectors::update)
                .delete(routes_connectors::delete),
        )
        .route(
            "/connectors/{id}/test",
            post(routes_connectors::test_connection),
        )
        .route(
            "/connectors/{id}/tools/{tool_name}",
            patch(routes_connectors::set_tool_allowed),
        )
        .route(
            "/connectors/{id}/grants",
            get(routes_connectors::list_grants),
        )
        .route(
            "/connectors/{id}/grants/{bot_id}",
            put(routes_connectors::set_grant),
        )
        // 云电脑（ADR-069 P1）：process 运行时 + 自动 MCP 连接器。生命周期
        // 动作会写 systemd，但 systemd-run/stop 本身是毫秒级；启动后的健康
        // 轮询最长 20 秒，仍在短组 30 秒内。
        .route(
            "/computers",
            get(routes_computers::list).post(routes_computers::create),
        )
        .route(
            "/computers/{id}",
            get(routes_computers::detail)
                .patch(routes_computers::update)
                .delete(routes_computers::delete),
        )
        .route("/computers/{id}/start", post(routes_computers::start))
        .route("/computers/{id}/stop", post(routes_computers::stop))
        .route("/computers/{id}/restart", post(routes_computers::restart))
        .route("/computers/{id}/viewer", get(routes_computers::viewer))
        .route(
            "/computers/{id}/viewer-password",
            get(routes_computers::viewer_password),
        )
        .route("/health", get(routes::health))
        // OpenAPI 文档（ADR-046）：公开只读，无认证；Cache-Control 由 handler
        // 显式设为 no-store，避免升级后客户端拿到旧契约。
        .route("/openapi.json", get(openapi::document_route))
        .route("/auth/login", post(routes::login))
        .route("/auth/login/totp", post(routes_auth_totp::login_totp))
        .route("/auth/logout", post(routes::logout))
        .route("/auth/me", get(routes::me))
        .route("/auth/password", post(routes::change_password))
        // 两步验证管理（M18-02）：纯面板状态，不碰宿主
        .route("/auth/totp/setup", post(routes_auth_totp::setup))
        .route("/auth/totp/enable", post(routes_auth_totp::enable))
        .route("/auth/totp/disable", post(routes_auth_totp::disable))
        .route("/auth/totp/status", get(routes_auth_totp::status))
        // 会话管理：列表 / 踢单个 / 踢全部（保留当前）
        .route(
            "/auth/sessions",
            get(routes_auth_totp::sessions_list).delete(routes_auth_totp::sessions_revoke_all),
        )
        .route(
            "/auth/sessions/{id}",
            delete(routes_auth_totp::sessions_revoke_one),
        )
        .route("/system/info", get(routes::system_info))
        .route("/system/timezones", get(routes_system::timezones))
        .route("/system/hostname", put(routes_system::put_hostname))
        .route("/system/timezone", put(routes_system::put_timezone))
        .route("/metrics", get(routes_metric::metrics))
        // 主机快照（M19-02）：只读、固定两个 kind，短组（一次 SQLite 查询）。
        .route("/snapshots", get(routes_snapshot::list))
        // 告警（M19-03）：规则 CRUD、测试发送、最近发送记录。
        // test 最坏是 10 秒超时 + 3 秒间隔 + 10 秒重试 = 23 秒，仍在短组 30 秒内。
        .route(
            "/alerts/rules",
            get(routes_alerts::list).post(routes_alerts::create),
        )
        .route(
            "/alerts/rules/{id}",
            put(routes_alerts::update).delete(routes_alerts::delete),
        )
        .route("/alerts/rules/{id}/test", post(routes_alerts::test_one))
        .route("/alerts/events", get(routes_alerts::events))
        // 审计日志（M20-02）：列表与动作下拉都是小查询，短组；
        // 导出在「长」组。旧 `?limit=` 行为保持不变，额外返回 `total`。
        .route("/audit", get(routes_audit::list))
        .route("/audit/actions", get(routes_audit::actions))
        // API Key 管理（ADR-044）：只给浏览器会话；这三个路径**不在** API Key
        // 的 scope 白名单里，Key 不能自我提权。创建需要当前密码，撤销不需要。
        .route(
            "/api-keys",
            get(routes_api_keys::list).post(routes_api_keys::create),
        )
        .route("/api-keys/{id}", delete(routes_api_keys::revoke))
        // 设置（读改都在「短」组：纯内存 + 一次小事务）
        .route(
            "/settings",
            get(routes_settings::list).put(routes_settings::update),
        )
        // 总览快捷入口：只写一个小设置项 + 一条审计，短组。
        .route("/overview/shortcuts", put(routes_overview::put_shortcuts))
        // 模型 provider
        .route(
            "/providers",
            get(routes_provider::list).post(routes_provider::create),
        )
        .route("/providers/presets", get(routes_provider::presets))
        .route(
            "/providers/{id}",
            put(routes_provider::update).delete(routes_provider::delete),
        )
        .route(
            "/providers/{id}/default",
            post(routes_provider::set_default),
        )
        // Agent 工具清单（对话本身在「长」组）
        .route("/bot/tools", get(routes_agent::tools))
        // 逐次审批（v1.1）：只改内存里的待决表，短组。
        .route(
            "/bot/chat/{chat_id}/approve",
            post(routes_agent::approve_chat),
        )
        // Agent 会话管理（M13-01）：纯查询 + 级联删除，都在「短」组
        .route("/bot/sessions", get(routes_agent_sessions::list))
        .route(
            "/bot/sessions/{id}",
            get(routes_agent_sessions::detail).delete(routes_agent_sessions::delete),
        )
        // 剧本
        .route(
            "/playbooks",
            get(routes_playbook::list).post(routes_playbook::import),
        )
        .route(
            "/playbooks/{id}",
            get(routes_playbook::detail).delete(routes_playbook::delete),
        )
        .route("/runs", get(routes_playbook::runs))
        .route("/runs/{id}", get(routes_playbook::run_detail))
        .route("/runs/{id}/cancel", post(routes_playbook::cancel_run))
        .route("/runs/{id}/ack", post(routes_playbook::ack_run))
        // 执行提案（确认门）；批准在「长」组
        .route("/drafts", get(routes_draft::list))
        .route("/drafts/{id}", get(routes_draft::detail))
        .route("/drafts/{id}/reject", post(routes_draft::reject))
        // 定时计划；立即执行在「长」组
        .route(
            "/schedules",
            get(routes_schedule::list).post(routes_schedule::create),
        )
        .route(
            "/schedules/{id}",
            put(routes_schedule::update).delete(routes_schedule::delete),
        )
        // 证书库（M16-03）：纯面板状态 + 本机文件读写，短组。
        // 静态段 `upload` / `path` 必须在 `/{id}` 之前——两条路径不会互抢，
        // 但把固定段放在前面与其它模块的写法一致。
        .route("/certs", get(routes_certs::list))
        .route("/certs/upload", post(routes_certs::upload))
        .route("/certs/path", post(routes_certs::add_path))
        .route("/certs/{id}", delete(routes_certs::delete))
        .route("/certs/{id}/verify", post(routes_certs::verify))
        // 站点（只读）
        .route("/sites", get(routes_site::list))
        // 数据库（M17-04）：连接管理与只读清单。写操作全部走剧本，这里没有
        // 建库 / 建用户 / 任意 SQL 端点。`/db/connections` 是静态段，必须排在
        // `/db/{connection}` 之前。
        .route("/db/instances", get(routes_dbadmin::instances))
        // 统一来源视图：本机 / Docker 受管 / 远程手工（ADR-041）。只读，
        // 不做远程探测；`local:<engine>` / `app:<instance>` / `conn:<id>`。
        .route("/db/sources", get(routes_dbadmin::sources))
        // 应用绑定（ADR-041 §2.3 / C41-02）：只写面板元数据，不探测、不改宿主
        // 数据库对象，也不需要再认证。静态段必须排在 `/db/{connection}` 之前。
        .route(
            "/db/bindings",
            get(routes_dbadmin::list_bindings).post(routes_dbadmin::create_binding),
        )
        .route(
            "/db/bindings/{id}",
            patch(routes_dbadmin::update_binding).delete(routes_dbadmin::delete_binding),
        )
        .route(
            "/db/connections",
            get(routes_dbadmin::list_connections).post(routes_dbadmin::create_connection),
        )
        .route(
            "/db/connections/{id}",
            put(routes_dbadmin::update_connection).delete(routes_dbadmin::delete_connection),
        )
        .route("/db/{connection}/databases", get(routes_dbadmin::databases))
        .route("/db/{connection}/users", get(routes_dbadmin::users))
        .route("/db/{connection}/overview", get(routes_dbadmin::overview))
        .route("/db/{connection}/backups", get(routes_dbadmin::backups))
        // 删除备份（M17-04b）：只删普通文件，body 的 confirm 必须是文件名。
        .route(
            "/db/{connection}/backups/{file}",
            delete(routes_dbadmin::delete_backup),
        )
        // 容器：只读。启停 / 删除只走内置剧本，这里没有任何写端点（ADR-015）。
        // `/containers/status` 是静态段，优先于 `/containers/{name}`。
        .route("/containers/status", get(routes_containers::status))
        .route("/containers", get(routes_containers::list))
        .route("/containers/{name}", get(routes_containers::detail))
        .route("/containers/{name}/stats", get(routes_containers::stats))
        .route("/containers/{name}/logs", get(routes_containers::logs))
        .route("/images", get(routes_containers::images))
        // 镜像备注：只写一张小表 + 一条审计，短组。
        .route("/images/{id}/note", put(routes_containers::put_image_note))
        .route("/volumes", get(routes_containers::volumes))
        .route(
            "/volumes/{name}/note",
            put(routes_containers::put_volume_note),
        )
        .route("/networks", get(routes_containers::networks))
        .route(
            "/networks/{name}/note",
            put(routes_containers::put_network_note),
        )
        .route("/compose/projects", get(routes_containers::projects))
        // 编排三栏的只读配置与项目日志：路径只来自项目发现，日志 argv 固定。
        .route(
            "/compose/projects/{name}/config",
            get(routes_containers::compose_config),
        )
        .route(
            "/compose/projects/{name}/logs",
            get(routes_containers::compose_logs),
        )
        // 校验只读：YAML 走 stdin 给 docker compose config，不落盘。短组。
        .route("/compose/validate", post(routes_containers::validate))
        // 应用商店只读（ADR-025）：部署/卸载只走 /playbooks/app_* /run。
        // `/apps/instances` 是静态段，必须排在 `/apps/{id}` 之前。
        .route("/apps", get(routes_apps::list))
        .route("/apps/instances", get(routes_apps::instances))
        .route(
            "/apps/instances/{instance}/config",
            get(routes_apps::instance_config),
        )
        .route("/apps/{id}", get(routes_apps::detail))
        // 宿主端口只读检查（B-07）：安装对话框与实例操作的前置预检。
        // 只回答「谁在监听」，不提供终止进程的能力；短组（ss 是毫秒级读）。
        .route("/ports/check", get(routes_ports::check))
        // 进程与资源只读页（M22-03）：只有 GET，只有 process_list /
        // system_overview 两个只读工具；没有 kill / renice / 信号路由。
        .route("/processes", get(routes_processes::list))
        // 磁盘与挂载（M22-05 / 磁盘管理）：两个 GET 都只读；设备列表用固定
        // argv 的 lsblk，失败返回 200 + note。挂载 / 卸载 / 更改挂载点只走
        // `/playbooks/disk_*/run` 内置剧本；格式化 / 分区 / fsck 不提供。
        .route("/disks", get(routes_disks::list))
        .route("/disks/devices", get(routes_disks::devices))
        // 磁盘 SMART 健康只读接口（C25-01）：固定 argv 的 lsblk 枚举整盘，
        // 逐盘 smartctl -aj；缺 smartctl 时 200 + available=false + 安装提示。
        // 不传 -t、不执行自检、不装包、无查询参数。
        .route("/disks/health", get(routes_disks::health))
        .route("/cleanup", get(routes_cleanup::scan))
        // 用户与权限只读页（M22-06）：只有 GET，无查询参数；只读
        // /etc/passwd 与 /etc/group，不读 shadow / sudoers / 密钥，也没有
        // useradd / usermod / userdel / passwd / chpasswd 一类写路由。
        .route("/users", get(routes_users::list))
        .route("/users/{name}", get(routes_users::detail))
        // 网络与监听端口只读页（M22-07）：只有 GET，无查询参数；只读
        // getifaddrs、/sys/class/net、/proc/net/{route,ipv6_route,tcp,tcp6,
        // udp,udp6} 与 /etc/resolv.conf（最终路径限 /etc、/run）。没有改地址 /
        // 路由 / DNS / 防火墙的路由，也不跑 ip / ifup / ifdown / iptables / nft。
        .route("/network", get(routes_network::show))
        // 定时任务 / 定时器只读页（M22-08）：只有 GET，无查询参数；只读
        // systemctl list-timers 与固定 cron 文件，命令脱敏后展示。没有
        // crontab / systemctl start|stop|enable|disable 一类写路由，也不执行
        // cron 命令。
        .route("/timers", get(routes_timers::show))
        // 系统防火墙：只读。写操作只走内置剧本，不在这里开转发端点。
        .route("/firewall", get(routes_firewall::show))
        .route("/firewall/ssh-port", get(routes_firewall::ssh_port))
        .route("/firewall/recheck", post(routes_firewall::recheck))
        // 待回滚记录列表（ADR-037）：只读，与上面三条同在短组（30s 超时）。
        .route("/firewall/pending", get(routes_firewall::pending))
        // SSH 访问待回滚记录（ADR-057）：只读，仅登录会话（API Key 被拒）。
        .route("/access-pending", get(routes_firewall::access_pending))
        // SSH 安全：只读。写操作只走内置剧本（harden / port / key），
        // 这里不开任何转发端点。
        .route("/ssh/status", get(routes_ssh::status))
        // 当前登录会话：只读 `who`，不写审计、不建 run、不提供踢人。
        .route("/ssh/sessions", get(routes_ssh::sessions))
        .route("/ssh/logins", get(routes_ssh::logins))
        // 多用户公钥（C17-02）：只读用户清单与该用户 authorized_keys；
        // 增删只走 ssh_key_add / ssh_key_remove 剧本。
        .route("/ssh/users", get(routes_ssh::users))
        .route("/ssh/keys", get(routes_ssh::keys))
        // fail2ban：只读。启用 / 调参 / 封禁 / 解封只走内置剧本。
        .route("/fail2ban", get(routes_fail2ban::show))
        // 日志中心：固定来源 + 应用日志（任意单元/容器）只读；
        // 清空是受控写操作，放「长」组（journal vacuum 可能跑很久）。
        .route("/logs/sources", get(routes_logs::sources))
        .route("/logs/tail", get(routes_logs::tail))
        .route("/logs/download", get(routes_logs::download))
        .route("/logs/apps", get(routes_logs::apps))
        // 系统服务（M22-01/02）：这里只有只读列表 / 状态 / journal。
        // 启动/停止等写动作只走 `/playbooks/service_*/run`，不在这里开写路由。
        .route("/services", get(routes_services::list))
        .route("/services/{unit}/logs", get(routes_services::logs))
        .route("/services/{unit}", get(routes_services::detail))
        // 文件页的轻操作：列目录、读、写、建目录、改名、改权限（全部 spawn_blocking）。
        // `write` 的路由级上限 4 MB：2 MB 内容经 JSON 转义会变大；其它路由仍是 1 MB。
        // 这个内层 `DefaultBodyLimit` 会覆盖外层全局限制（axum 在请求扩展里后写胜出）。
        // 再认证（M15-08）：当前密码换 60 秒一次性 token；一次 Argon2 校验，短组。
        .route("/files/reauth", post(routes_files::reauth))
        .route("/files/list", get(routes_files::list))
        .route("/files/read", get(routes_files::read))
        // 历史版本（M15-09）：列表/预览是纯读，恢复是写（敏感目标要 token）。
        .route("/files/backups", get(routes_files::backups))
        .route("/files/backups/read", get(routes_files::read_backup))
        .route("/files/restore", post(routes_files::restore))
        .route("/files/mkdir", post(routes_files::mkdir))
        .route("/files/rename", post(routes_files::rename))
        .route("/files/chmod", post(routes_files::chmod))
        .route(
            "/files/write",
            put(routes_files::write)
                .layer(DefaultBodyLimit::max(routes_files::WRITE_BODY_LIMIT_BYTES)),
        )
        // 格式化：只读，不写文件、不审计。内容是 JSON 转义后的 2 MB，
        // 与 write 共用 4 MB 路由级上限。
        .route(
            "/files/format",
            post(routes_files::format)
                .layer(DefaultBodyLimit::max(routes_files::WRITE_BODY_LIMIT_BYTES)),
        )
        // WAF：读接口短组，写接口（apply / disable / ban）在「长」组。
        .route("/waf", get(routes_waf::show))
        .route("/waf/settings", put(routes_waf::put_settings))
        .route("/waf/logs", get(routes_waf::logs))
        .route("/waf/stats", get(routes_waf::stats))
        .route("/waf/sources", get(routes_waf::sources))
        // 导入已有站点（只读）：先看宿主有什么，再看单份配置要带走什么。
        // 静态段优先于 `/sites/{domain}`，两条不会互抢。
        .route("/sites/importable", get(routes_site_import::importable))
        .route("/sites/import/preview", get(routes_site_import::preview))
        // 宿主站点视图（工具型放开）：只列探测到的宿主站点目录，不接受任意路径。
        // 静态段必须排在 `/sites/{domain}` 之前。
        .route("/sites/host", get(routes_host_sites::list))
        // PHP 版本下拉。静态段必须排在 `/sites/{domain}` 之前。
        .route("/sites/php-versions", get(routes_site::php_versions))
        // 站点日志与自定义片段（M16-05）：固定目录 + 校验过的域名/片段名，
        // 没有任意路径参数；清日志与片段写删都在短组（一次截断 / 一次小写入）。
        .route("/sites/{domain}/logs", get(routes_sites_ext::logs))
        .route(
            "/sites/{domain}/logs/clear",
            post(routes_sites_ext::clear_logs),
        )
        .route("/snippets", get(routes_sites_ext::list_snippets))
        .route(
            "/snippets/{name}",
            get(routes_sites_ext::get_snippet)
                .put(routes_sites_ext::put_snippet)
                .delete(routes_sites_ext::delete_snippet),
        )
        .route("/sites/{domain}", get(routes_site::detail))
        .fallback(routes::not_found_api)
        .layer(from_fn(http_guard::short_timeout_mw));

    let api = long
        .merge(short)
        .with_state(state.clone())
        // 1 MB 是全部 `/api` 的上限；413 由下一层统一成 `{error, hint}`。
        .layer(DefaultBodyLimit::max(BODY_LIMIT_BYTES))
        .layer(from_fn(http_guard::unify_body_limit_mw))
        // 跨站判定：只对非安全方法生效，curl / 冒烟不受影响。
        .layer(from_fn_with_state(state.clone(), http_guard::cross_site_mw))
        // panic 不能把连接直接掐断，前端要拿到一个 500 JSON。
        .layer(CatchPanicLayer::custom(http_guard::handle_panic));

    Router::new()
        .nest("/api", api)
        // 终端是长连接，必须避开 short/long 两组的 30 秒超时。单独 merge 在
        // `/api` 之外；最外层的 allow_list、安全响应头与 CSP 仍然覆盖它。
        // 鉴权、Origin 校验、配额与审计都在 routes_terminal 的 handler 里。
        .merge(routes_terminal::router(state.clone()))
        // 静态资源是唯一不经过 state 的路由：v2 产物全部内嵌在二进制里。
        // 请求头要传给 assets：`index.html` 的 304 由它自己判 If-None-Match。
        .fallback(
            |method: axum::http::Method, uri: axum::http::Uri, headers: axum::http::HeaderMap| {
                assets::serve(method, uri, headers)
            },
        )
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        // 访问白名单：静态资源与 `/api` 都要过，且在鉴权与跨站之前
        // （ADR-019 决策五）。放行与否只看真实来源 IP，不查库、不计数。
        .layer(from_fn_with_state(state.clone(), http_guard::allow_list_mw))
        // 最外层：静态资源与 API 都要有安全响应头。
        .layer(from_fn(http_guard::security_headers_mw))
        // CSP 固定为 Strict，放在最后一层（最外层）统一覆盖。
        .layer(from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let csp = csp_header.clone();
                async move {
                    let mut resp = next.run(req).await;
                    resp.headers_mut().insert(
                        axum::http::HeaderName::from_static("content-security-policy"),
                        csp,
                    );
                    resp
                }
            },
        ))
}
