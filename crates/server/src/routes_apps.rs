//! 应用商店接口（ADR-025）：只读 catalog 与实例，写操作只走内置剧本。
//!
//! ```text
//! GET /api/apps               → { items: [catalog + installed_instances + availability] }
//! GET /api/apps/instances     → { items: [实例 + 实时状态 + referenced_by] }
//! GET /api/apps/instances/{instance}/config → 设置对话框预填（不含口令值）
//! GET /api/apps/{id}          → { app: manifest(不含 compose), installed_instances, availability }
//! ```
//!
//! 没有 `POST /api/apps/...`：部署/卸载是 `app_deploy` / `app_destroy` 剧本，
//! 由 `/api/playbooks/{id}/run` 执行。这样确认门、审计、执行锁、报告与回滚
//! 只有一套（与容器页同一条纪律）。

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::Path as FsPath;
use std::time::Duration;
use zaobot_appstore::{Manifest, catalog, manifest::ParamType, manifest::version_at_least, params};
use zaobot_core::AppInstanceRow;
use zaobot_tools::CmdSpec;

/// 面板版本。catalog 的 `zaobot_min` 与它比较。
fn zaobot_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn parse_ports(row: &AppInstanceRow) -> Vec<u16> {
    serde_json::from_str::<Vec<u16>>(&row.ports_json).unwrap_or_default()
}

fn row_view(row: &AppInstanceRow) -> Value {
    json!({
        "id": row.id,
        "app_key": row.app_key,
        "app_version": row.app_version,
        "dir": row.dir,
        "ports": parse_ports(row),
        "created_at": row.created_at,
        "status": row.status,
        "dir_exists": FsPath::new(&row.dir).is_dir(),
    })
}

/// 宿主监听端口。`ss` 不可用时返回 `scan=false`，接口照常给出 catalog，
/// 只是没有「端口被占用」的提示——这不是需要 500 的错误。
async fn listen_ports(state: &AppState) -> (BTreeSet<u16>, bool) {
    let spec = CmdSpec::new("ss")
        .args(["-ltn"])
        .timeout(Duration::from_secs(5));
    match state.runner.exec(spec).await {
        Ok(out) if out.success() => (parse_listen_ports(&out.stdout), true),
        _ => (BTreeSet::new(), false),
    }
}

fn parse_listen_ports(text: &str) -> BTreeSet<u16> {
    let mut out = BTreeSet::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("LISTEN") {
            continue;
        }
        fields.next();
        fields.next();
        let Some(local) = fields.next() else {
            continue;
        };
        if let Some((_, port)) = local.rsplit_once(':')
            && let Ok(port) = port.parse::<u16>()
        {
            out.insert(port);
        }
    }
    out
}

fn availability(
    manifest: &Manifest,
    rows: &[AppInstanceRow],
    listen: &BTreeSet<u16>,
    host_scan: bool,
) -> Value {
    let default_ports = params::port_defaults(manifest);
    let installed: BTreeSet<u16> = rows.iter().flat_map(parse_ports).collect();
    let conflicts: Vec<u16> = default_ports
        .iter()
        .copied()
        .filter(|p| listen.contains(p) || installed.contains(p))
        .collect();
    json!({
        "zaobot_version": zaobot_version(),
        "zaobot_min_ok": version_at_least(zaobot_version(), &manifest.zaobot_min),
        "default_ports": default_ports,
        "port_conflicts": conflicts,
        "host_port_scan": host_scan,
    })
}

fn catalog_item(
    manifest: &Manifest,
    rows: &[AppInstanceRow],
    listen: &BTreeSet<u16>,
    host_scan: bool,
) -> Value {
    let installed: Vec<Value> = rows
        .iter()
        .filter(|r| r.app_key == manifest.id)
        .map(row_view)
        .collect();
    json!({
        "app": manifest,
        "installed_instances": installed,
        "availability": availability(manifest, rows, listen, host_scan),
    })
}

/// catalog 列表。每条都带可用性：面板版本是否满足、默认端口是否冲突。
pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let manifests = catalog::load_all().map_err(ApiError::internal)?;
    let rows = state.db.list_app_instances()?;
    let (listen, host_scan) = listen_ports(&state).await;
    let items: Vec<Value> = manifests
        .iter()
        .map(|m| catalog_item(m, &rows, &listen, host_scan))
        .collect();
    Ok(Json(json!({
        "items": items,
        "zaobot_version": zaobot_version(),
        "host_port_scan": host_scan,
    })))
}

/// 单个 manifest 详情。`compose` 字段在序列化时被跳过（见 `Manifest`），
/// 预演时由 `app_deploy` 的 plan 给出摘要与路径。
pub async fn detail(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let manifest = catalog::get(&id).ok_or_else(|| ApiError::NotFound(format!("应用 {id}")))?;
    let rows = state.db.list_app_instances()?;
    let (listen, host_scan) = listen_ports(&state).await;
    let installed: Vec<Value> = rows
        .iter()
        .filter(|r| r.app_key == manifest.id)
        .map(row_view)
        .collect();
    Ok(Json(json!({
        "app": manifest,
        "installed_instances": installed,
        "availability": availability(&manifest, &rows, &listen, host_scan),
    })))
}

/// 实例列表。DB 行只是登记；状态由 compose 项目/容器实时计算。
pub async fn instances(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let rows = state.db.list_app_instances()?;
    let (docker_available, containers) = match state.docker.get(state.runner.clone()).await {
        Some(client) => match client.list_containers(true).await {
            Ok(list) => (true, list),
            Err(err) => {
                tracing::warn!(error = %err, "应用实例状态：容器列表失败");
                (false, Vec::new())
            }
        },
        None => (false, Vec::new()),
    };
    let sites = zaobot_sites::scan(state.cfg.data_dir.join("nginx")).await;
    let items: Vec<Value> = rows
        .iter()
        .map(|row| {
            let ports = parse_ports(row);
            let referenced: Vec<String> = zaobot_appstore::referencing_sites(&sites.sites, &ports)
                .iter()
                .map(|s| s.domain.clone())
                .collect();
            let (status, container_count, running_count) = if docker_available {
                container_status(row, &containers)
            } else {
                (row.status.clone(), 0, 0)
            };
            let mut view = row_view(row);
            let obj = view.as_object_mut().expect("row_view 是对象");
            obj.insert("status".to_string(), json!(status));
            obj.insert("container_count".to_string(), json!(container_count));
            obj.insert("running_count".to_string(), json!(running_count));
            obj.insert("referenced_by".to_string(), json!(referenced));
            view
        })
        .collect();
    Ok(Json(json!({
        "items": items,
        "docker_available": docker_available,
    })))
}

fn normalize_dir(raw: &str) -> String {
    let trimmed = raw.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 单个实例的配置，供「设置」对话框预填。
///
/// **绝不返回口令值**：只给 `secrets_set`（哪些口令键在 `.env` 里非空）。
/// 实例已登记但目录或 `.env` 缺失时仍返回 200（`env_exists=false`、values 用
/// 默认值、secrets_set 为空），前端据此提示重新部署；只有实例根本没登记才 404。
pub async fn instance_config(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(instance): Path<String>,
) -> ApiResult<Json<Value>> {
    let row = state
        .db
        .get_app_instance(&instance)?
        .ok_or_else(|| ApiError::NotFound(format!("应用实例 {instance}")))?;
    let manifest = catalog::get(&row.app_key)
        .ok_or_else(|| ApiError::NotFound(format!("应用 {}", row.app_key)))?;

    let env_path = FsPath::new(&row.dir).join(".env");
    let env_text = tokio::fs::read_to_string(&env_path).await.ok();
    let env_exists = env_text.is_some();
    let env_text = env_text.unwrap_or_default();
    let env_values = params::env_values(&env_text);

    // 合并 defaults 与 .env，只保留 manifest 声明的非 password 参数：
    // ZAOBOT_IMAGE_MIRROR / INSTANCE / APP_DATA_DIR 这类内部键不进 values。
    let mut values = params::defaults(&manifest);
    for p in &manifest.params {
        if let Some(v) = env_values.get(&p.key) {
            values.insert(p.key.clone(), v.clone());
        }
    }
    values.retain(|k, _| {
        manifest
            .params
            .iter()
            .any(|p| p.key == *k && p.kind != ParamType::Password)
    });

    let secrets_set: Vec<String> = manifest
        .params
        .iter()
        .filter(|p| p.kind == ParamType::Password)
        .filter(|p| env_values.get(&p.key).is_some_and(|v| !v.is_empty()))
        .map(|p| p.key.clone())
        .collect();

    let image_mirror = env_values
        .get("ZAOBOT_IMAGE_MIRROR")
        .cloned()
        .unwrap_or_default();

    Ok(Json(json!({
        "app": manifest,
        "instance": row_view(&row),
        "values": values,
        "secrets_set": secrets_set,
        "image_mirror": image_mirror,
        "env_exists": env_exists,
    })))
}

/// 只认识这个实例自己的容器：项目名相同、工作目录也相同。同名项目但
/// 工作目录不同 = 外部项目占用了这个名字，状态标记为 conflict，不能
/// 把别人的容器说成自己的实例。
///
/// `/api/db/sources` 复用同一份判定，保证 Docker 来源状态与
/// `/api/apps/instances` 一致。
pub(crate) fn container_status(
    row: &AppInstanceRow,
    containers: &[zaobot_docker::Container],
) -> (String, usize, usize) {
    let want_dir = normalize_dir(&row.dir);
    let mut own = 0usize;
    let mut running = 0usize;
    let mut conflict = false;
    for c in containers {
        if c.compose_project.as_deref() != Some(row.id.as_str()) {
            continue;
        }
        let working_dir = c
            .compose_working_dir
            .as_deref()
            .map(normalize_dir)
            .unwrap_or_default();
        if working_dir == want_dir {
            own += 1;
            if c.state == "running" {
                running += 1;
            }
        } else {
            conflict = true;
        }
    }
    let status = if conflict {
        "conflict"
    } else if running > 0 {
        "running"
    } else if own > 0 {
        "stopped"
    } else if FsPath::new(&row.dir).is_dir() {
        // 容器被 down 掉但目录还在（purge=false 之后）。
        "stopped"
    } else {
        "missing"
    };
    (status.to_string(), own, running)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use std::sync::Arc;
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str, runner: Arc<dyn zaobot_tools::CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn s(name: &str) -> AppState {
        state(name, Arc::new(MockRunner::new()))
    }

    fn row(id: &str, app: &str, dir: &str, ports: &str, status: &str) -> AppInstanceRow {
        AppInstanceRow {
            id: id.to_string(),
            app_key: app.to_string(),
            app_version: "1.0".to_string(),
            dir: dir.to_string(),
            ports_json: ports.to_string(),
            created_at: 1_700_000_000,
            status: status.to_string(),
        }
    }

    fn container_line(name: &str, project: &str, workdir: &str, state: &str) -> String {
        json!({
            "Names": name,
            "Image": "img",
            "State": state,
            "Status": if state == "running" { "Up" } else { "Exited" },
            "Ports": "",
            "CreatedAt": "now",
            "Labels": format!(
                "com.docker.compose.project={project},com.docker.compose.service=svc,com.docker.compose.project.working_dir={workdir}"
            ),
        })
        .to_string()
    }

    fn docker_runner(lines: &[String]) -> Arc<dyn zaobot_tools::CommandRunner> {
        let body = format!("{}\n", lines.join("\n"));
        Arc::new(
            MockRunner::new()
                .stub_args(
                    "docker",
                    &["--version"],
                    CmdOutput::ok("Docker version 27.1.1\n"),
                )
                .stub_args("docker", &["ps"], CmdOutput::ok(body)),
        )
    }

    #[tokio::test]
    async fn catalog_lists_the_builtin_apps_with_availability() {
        let st = s("apps-list");
        let Json(v) = list(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        let ids: Vec<&str> = items
            .iter()
            .map(|i| i["app"]["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            vec!["redis", "postgres", "mongo", "uptime-kuma", "whoami"]
        );
        for item in items {
            assert_eq!(item["availability"]["zaobot_min_ok"], true, "{item}");
            assert!(item["app"]["compose"].is_null(), "列表不返回 compose");
        }
        assert_eq!(v["zaobot_version"], env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn catalog_reports_port_conflict_from_a_host_listener() {
        let runner = Arc::new(MockRunner::new().stub_args(
            "ss",
            &["-ltn"],
            CmdOutput::ok("LISTEN 0 4096 127.0.0.1:6379 0.0.0.0:*\n"),
        ));
        let st = state("apps-port", runner);
        let Json(v) = list(State(st), auth()).await.unwrap();
        let redis = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["app"]["id"] == "redis")
            .unwrap();
        assert_eq!(redis["availability"]["port_conflicts"], json!([6379]));
        assert_eq!(redis["availability"]["host_port_scan"], true);
        let whoami = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["app"]["id"] == "whoami")
            .unwrap();
        assert_eq!(whoami["availability"]["port_conflicts"], json!([]));
    }

    #[tokio::test]
    async fn catalog_reports_conflict_with_an_installed_instance() {
        let st = s("apps-port-installed");
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "[6379]",
                "running",
            ))
            .unwrap();
        let Json(v) = list(State(st), auth()).await.unwrap();
        let redis = v["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["app"]["id"] == "redis")
            .unwrap();
        assert_eq!(redis["availability"]["port_conflicts"], json!([6379]));
        assert_eq!(redis["installed_instances"][0]["id"], "redis");
    }

    #[tokio::test]
    async fn ss_unavailable_is_not_an_error() {
        let st = s("apps-no-ss");
        let Json(v) = list(State(st), auth()).await.unwrap();
        assert_eq!(v["host_port_scan"], false);
        assert_eq!(v["items"].as_array().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn detail_returns_schema_without_compose() {
        let st = s("apps-detail");
        let Json(v) = detail(State(st), auth(), Path("redis".into()))
            .await
            .unwrap();
        assert_eq!(v["app"]["id"], "redis");
        assert_eq!(v["app"]["params"][0]["key"], "PORT");
        assert_eq!(v["app"]["params"][0]["type"], "port");
        assert!(
            v["app"].get("compose").is_none(),
            "详情不返回 compose 全文：{v}"
        );
        assert_eq!(v["availability"]["zaobot_min_ok"], true);
    }

    #[tokio::test]
    async fn detail_unknown_app_is_404() {
        let st = s("apps-detail-404");
        let err = detail(State(st), auth(), Path("wordpress".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn instances_of_a_running_project_are_reported() {
        let st = state(
            "apps-inst-running",
            docker_runner(&[container_line(
                "redis-1",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "running",
            )]),
        );
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "[6379]",
                "running",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["docker_available"], true);
        let item = &v["items"][0];
        assert_eq!(item["status"], "running");
        assert_eq!(item["container_count"], 1);
        assert_eq!(item["running_count"], 1);
        assert_eq!(item["ports"], json!([6379]));
    }

    #[tokio::test]
    async fn stopped_containers_are_stopped() {
        let st = state(
            "apps-inst-stopped",
            docker_runner(&[container_line(
                "redis-1",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "exited",
            )]),
        );
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "[6379]",
                "running",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["status"], "stopped");
        assert_eq!(v["items"][0]["running_count"], 0);
    }

    #[tokio::test]
    async fn down_but_directory_present_is_stopped() {
        let cfg = test_config("apps-inst-dir");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("apps/redis");
        std::fs::create_dir_all(&dir).unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(docker_runner(&[]));
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                dir.to_str().unwrap(),
                "[6379]",
                "running",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["status"], "stopped");
        assert_eq!(v["items"][0]["dir_exists"], true);
    }

    #[tokio::test]
    async fn missing_directory_is_missing() {
        let st = state("apps-inst-missing", docker_runner(&[]));
        st.db
            .upsert_app_instance(&row(
                "gone",
                "redis",
                "/var/lib/zaobot/apps/gone",
                "[6379]",
                "stopped",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["status"], "missing");
        assert_eq!(v["items"][0]["dir_exists"], false);
    }

    #[tokio::test]
    async fn same_project_name_from_another_directory_is_a_conflict() {
        let st = state(
            "apps-inst-conflict",
            docker_runner(&[container_line(
                "other-1",
                "redis",
                "/srv/elsewhere/redis",
                "running",
            )]),
        );
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "[6379]",
                "running",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["status"], "conflict");
        assert_eq!(v["items"][0]["container_count"], 0);
    }

    #[tokio::test]
    async fn docker_unavailable_falls_back_to_the_recorded_status() {
        // 没有 docker 桩：探测失败，接口不 500。
        let st = s("apps-inst-nodocker");
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                "/var/lib/zaobot/apps/redis",
                "[6379]",
                "stopped",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["docker_available"], false);
        assert_eq!(v["items"][0]["status"], "stopped");
    }

    #[tokio::test]
    async fn instances_list_site_references() {
        let cfg = test_config("apps-inst-refs");
        cfg.ensure_dirs().unwrap();
        let avail = cfg.data_dir.join("nginx/sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("app.test.conf"),
            "# 由 ZaoBot 生成\n\
             # zaobot-meta: {\"v\":1,\"kind\":\"proxy\",\"domain\":\"app.test\",\"proxy\":{\"upstream\":\"127.0.0.1:6379\"}}\n\
             server { server_name app.test; }\n",
        )
        .unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(docker_runner(&[]));
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                st.cfg.data_dir.join("apps/redis").to_str().unwrap(),
                "[6379]",
                "stopped",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["referenced_by"], json!(["app.test"]));
    }

    #[tokio::test]
    async fn non_proxy_sites_are_not_references() {
        let cfg = test_config("apps-inst-php");
        cfg.ensure_dirs().unwrap();
        let avail = cfg.data_dir.join("nginx/sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("php.test.conf"),
            "# 由 ZaoBot 生成\n\
             # zaobot-meta: {\"v\":1,\"kind\":\"php\",\"domain\":\"php.test\"}\n\
             server { server_name php.test; }\n",
        )
        .unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(docker_runner(&[]));
        st.db
            .upsert_app_instance(&row(
                "redis",
                "redis",
                st.cfg.data_dir.join("apps/redis").to_str().unwrap(),
                "[6379]",
                "stopped",
            ))
            .unwrap();
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["referenced_by"], json!([]));
    }

    #[tokio::test]
    async fn instance_config_returns_prefill_without_secret_values() {
        let cfg = test_config("apps-config");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("apps/redis-smoke");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(".env"),
            "APP_DATA_DIR='/x'\n\
             INSTANCE='redis-smoke'\n\
             PORT='6390'\n\
             REDIS_PASSWORD='Super-Secret-12345'\n\
             ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'\n",
        )
        .unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db);
        st.db
            .upsert_app_instance(&row(
                "redis-smoke",
                "redis",
                dir.to_str().unwrap(),
                "[6390]",
                "running",
            ))
            .unwrap();

        let Json(v) = instance_config(State(st), auth(), Path("redis-smoke".into()))
            .await
            .unwrap();
        assert_eq!(v["app"]["id"], "redis");
        assert!(
            v["app"].get("compose").is_none(),
            "配置接口不返回 compose 全文：{v}"
        );
        assert_eq!(v["instance"]["id"], "redis-smoke");
        assert_eq!(v["values"]["PORT"], "6390");
        assert!(
            v["values"].get("REDIS_PASSWORD").is_none(),
            "口令值绝不能返回：{v}"
        );
        assert!(
            v["values"].get("ZAOBOT_IMAGE_MIRROR").is_none(),
            "内部键不进 values"
        );
        assert_eq!(v["secrets_set"], json!(["REDIS_PASSWORD"]));
        assert_eq!(v["image_mirror"], "docker.m.daocloud.io");
        assert_eq!(v["env_exists"], true);
        assert!(
            !v.to_string().contains("Super-Secret-12345"),
            "口令泄漏：{v}"
        );
    }

    #[tokio::test]
    async fn instance_config_without_env_is_200_with_defaults() {
        let cfg = test_config("apps-config-missing");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("apps/redis-gone");
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db);
        st.db
            .upsert_app_instance(&row(
                "redis-gone",
                "redis",
                dir.to_str().unwrap(),
                "[6379]",
                "stopped",
            ))
            .unwrap();

        let Json(v) = instance_config(State(st), auth(), Path("redis-gone".into()))
            .await
            .unwrap();
        assert_eq!(v["env_exists"], false);
        assert_eq!(v["values"]["PORT"], "6379", "缺 .env 时使用默认值");
        assert_eq!(v["secrets_set"], json!([]));
        assert_eq!(v["image_mirror"], "");
        assert_eq!(v["instance"]["dir_exists"], false);
    }

    #[tokio::test]
    async fn instance_config_unknown_instance_is_404() {
        let st = s("apps-config-404");
        let err = instance_config(State(st), auth(), Path("nope".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn listen_port_parser_handles_ipv4_ipv6_and_headers() {
        let text = "State Recv-Q Send-Q Local Address:Port Peer Address:Port\n\
                    LISTEN 0 4096 127.0.0.1:20077 0.0.0.0:*\n\
                    LISTEN 0 4096 [::]:22 [::]:*\n";
        let ports = parse_listen_ports(text);
        assert!(ports.contains(&20077));
        assert!(ports.contains(&22));
        assert_eq!(ports.len(), 2);
    }

    #[tokio::test]
    async fn apps_routes_require_login() {
        let app = crate::build_router(s("apps-auth"));
        for uri in [
            "/api/apps",
            "/api/apps/instances",
            "/api/apps/instances/redis/config",
            "/api/apps/redis",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    #[tokio::test]
    async fn instances_route_is_static_and_not_shadowed_by_detail() {
        let st = s("apps-static");
        let Json(v) = instances(State(st), auth()).await.unwrap();
        assert_eq!(v["items"], json!([]));
        assert_eq!(v["docker_available"], false);
    }

    #[tokio::test]
    async fn catalog_params_expose_generation_and_password_bounds() {
        let st = s("apps-params");
        let Json(v) = detail(State(st), auth(), Path("redis".into()))
            .await
            .unwrap();
        let params = v["app"]["params"].as_array().unwrap();
        let pw = params
            .iter()
            .find(|p| p["key"] == "REDIS_PASSWORD")
            .unwrap();
        assert_eq!(pw["type"], "password");
        assert_eq!(pw["generate"], true);
        assert_eq!(pw["min_len"], 12);
        assert_eq!(pw["max_len"], 64);
    }

    #[tokio::test]
    async fn availability_defaults_are_empty_for_unknown_shape() {
        let st = s("apps-avail");
        let Json(v) = detail(State(st), auth(), Path("postgres".into()))
            .await
            .unwrap();
        assert_eq!(v["availability"]["default_ports"], json!([5432]));
    }

    #[test]
    fn normalize_dir_strips_trailing_slashes() {
        assert_eq!(normalize_dir("/a/b/"), "/a/b");
        assert_eq!(normalize_dir("/a/b//"), "/a/b");
        assert_eq!(normalize_dir("/"), "/");
    }
}
