//! 第三方 Docker registry 登录凭据管理。
//!
//! ```text
//! GET  /api/registries              → { items: [{ id, host, username, created_at, updated_at }] }
//! POST /api/registries              → 登录并把凭据加密入库（需当前密码）
//! PUT  /api/registries/{id}         → 改用户名 / 口令（需当前密码）
//! POST /api/registries/{id}/logout  → docker logout 后删除凭据（需当前密码）
//! ```
//!
//! 这里只管理 `docker login` 凭据，和 App Store 无关，也不改 daemon.json /
//! registry mirrors。口令**只在请求内存与 docker 的 stdin 里存在**：不返回、
//! 不进审计、不进日志；库里存的是 `MasterKey` 加密后的十六进制文本。
//!
//! 全部路径都要求浏览器登录会话；它们不在 API Key 的 scope 白名单里，Key
//! 调用会得到 403（见 `api_keys::scope_allows`）。

use crate::auth::{AuthUser, ClientIp, require_reauth};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;
use zaobot_core::auth::generate_token;
use zaobot_core::db::DockerRegistryRow;
use zaobot_docker::{DockerClient, DockerError};
use zaobot_playbook::time;

/// host 名部分上限（不含 `:port`）。
const MAX_HOST_CHARS: usize = 253;
const MAX_USERNAME_CHARS: usize = 128;
const MAX_PASSWORD_CHARS: usize = 256;
/// 失败响应里保留的 docker 错误文本上限。
const MAX_ERROR_CHARS: usize = 300;

/// 创建请求。**刻意不实现 `Debug`**：`password` / `current_password` 是明文，
/// 任何 `{:?}` 日志或 panic 都不该有机会打印它们。
///
/// `current_password` 可省略：缺失 / 空串都交给 `require_reauth` 统一返回
/// 400 `reauth_required`（与其它危险操作一致），而不是 serde 的 422。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateReq {
    pub host: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub current_password: Option<String>,
}

/// 更新请求。用户名/口令都可省略：省略或空口令表示沿用当前值。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateReq {
    #[serde(default)]
    pub username: Option<String>,
    /// 省略或空串 = 保留当前口令。
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub current_password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LogoutReq {
    #[serde(default)]
    pub current_password: Option<String>,
}

/// `host[:port]` 校验并规范化（小写、端口按数值重写）。
///
/// 只接受小写字母/数字/点/短横线组成的 host 部分，可选 `:port`（1..=65535）。
/// scheme、路径、空白、`@`、控制字符与多余的 `:` 都会被拒绝——这些都是
/// 把「一个 host」偷换成「别的 docker 参数 / URL」的入口。
fn validate_host(raw: &str) -> ApiResult<String> {
    let host = raw.to_ascii_lowercase();
    if host.is_empty() {
        return Err(ApiError::BadRequest("registry host 不能为空".into()));
    }

    let (name, port) = match host.split_once(':') {
        None => (host.as_str(), None),
        Some((name, port)) => {
            if port.contains(':') {
                return Err(ApiError::BadRequest(
                    "registry host 最多只能有一个端口分隔符 `:`".into(),
                ));
            }
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ApiError::BadRequest(
                    "registry host 的端口必须是 1..=65535 的数字".into(),
                ));
            }
            let value: u32 = port
                .parse()
                .map_err(|_| ApiError::BadRequest("registry host 的端口不合法".into()))?;
            if !(1..=65535).contains(&value) {
                return Err(ApiError::BadRequest(
                    "registry host 的端口必须在 1..=65535 之间".into(),
                ));
            }
            (name, Some(value))
        }
    };

    if name.is_empty() {
        return Err(ApiError::BadRequest("registry host 不能为空".into()));
    }
    if name.len() > MAX_HOST_CHARS {
        return Err(ApiError::BadRequest(format!(
            "registry host 过长（{} 字符，上限 {MAX_HOST_CHARS}）",
            name.len()
        )));
    }
    if name.starts_with('-') || name.starts_with('.') {
        return Err(ApiError::BadRequest(
            "registry host 不能以 `-` 或 `.` 开头".into(),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
    {
        return Err(ApiError::BadRequest(
            "registry host 只能包含小写字母、数字、点与短横线（可带一个端口）".into(),
        ));
    }

    Ok(match port {
        Some(port) => format!("{name}:{port}"),
        None => name.to_string(),
    })
}

fn validate_username(raw: &str) -> ApiResult<String> {
    let username = raw.trim();
    if username.is_empty() {
        return Err(ApiError::BadRequest("registry 用户名不能为空".into()));
    }
    let chars = username.chars().count();
    if chars > MAX_USERNAME_CHARS {
        return Err(ApiError::BadRequest(format!(
            "registry 用户名过长（{chars} 字符，上限 {MAX_USERNAME_CHARS}）"
        )));
    }
    if username.chars().any(char::is_control) {
        return Err(ApiError::BadRequest(
            "registry 用户名不能包含控制字符".into(),
        ));
    }
    Ok(username.to_string())
}

fn validate_password(raw: &str) -> ApiResult<()> {
    if raw.is_empty() {
        return Err(ApiError::BadRequest("registry 密码不能为空".into()));
    }
    let chars = raw.chars().count();
    if chars > MAX_PASSWORD_CHARS {
        return Err(ApiError::BadRequest(format!(
            "registry 密码过长（{chars} 字符，上限 {MAX_PASSWORD_CHARS}）"
        )));
    }
    if raw.chars().any(char::is_control) {
        return Err(ApiError::BadRequest("registry 密码不能包含控制字符".into()));
    }
    Ok(())
}

/// 对外的 registry 视图：只有 id / host / username / 时间，**没有密文**。
fn registry_view(row: &DockerRegistryRow) -> Value {
    json!({
        "id": row.id,
        "host": row.host,
        "username": row.username,
        "created_at": row.created_at,
        "updated_at": row.updated_at,
    })
}

/// docker 失败文本有界化：先抹掉本次请求的口令（防御性——docker 从 stdin
/// 读口令，正常不会回显），再去掉控制字符，最多保留 [`MAX_ERROR_CHARS`] 字符。
/// 返回文本会原样进响应与面板日志，因此**不能**包含任何 secret。
fn bounded_docker_error(err: &DockerError, password: Option<&str>) -> String {
    let mut text = err.to_string();
    if let Some(secret) = password.filter(|s| !s.is_empty()) {
        text = text.replace(secret, "***");
    }
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let text = text.trim();
    if text.is_empty() {
        return "docker 操作失败（没有可用的错误信息）".into();
    }
    let mut out: String = text.chars().take(MAX_ERROR_CHARS).collect();
    if text.chars().count() > MAX_ERROR_CHARS {
        out.push('…');
    }
    format!("docker 操作失败：{out}")
}

async fn docker_client(state: &AppState) -> ApiResult<Arc<DockerClient>> {
    state
        .docker
        .get(state.runner.clone())
        .await
        .ok_or_else(|| ApiError::BadRequest("Docker 不可用：未安装或 daemon 无法连接".into()))
}

fn encrypt_password(state: &AppState, password: &str) -> ApiResult<String> {
    state
        .key
        .encrypt_str(password)
        .map(hex::encode)
        .map_err(|_| ApiError::Internal("加密 registry 密码失败".into()))
}

fn decrypt_password(state: &AppState, row: &DockerRegistryRow) -> ApiResult<String> {
    let blob = hex::decode(&row.password_enc)
        .map_err(|_| ApiError::Internal("registry 密码密文已损坏".into()))?;
    state
        .key
        .decrypt_str(&blob)
        .map_err(|_| ApiError::Internal("registry 密码无法解密（主密钥已更换？）".into()))
}

fn new_registry_id() -> String {
    format!("dr_{}", &generate_token()[..12])
}

/// 审计只记 host / username，**绝不记口令或密文**。
fn audit(
    state: &AppState,
    who: &zaobot_core::model::Identity,
    ip: &str,
    action: &str,
    row: &DockerRegistryRow,
) -> ApiResult<()> {
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        action,
        Some(&format!("{} | {}", row.host, row.username)),
    )?;
    Ok(())
}

pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let items: Vec<Value> = state
        .db
        .list_docker_registries()?
        .iter()
        .map(registry_view)
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn create(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<CreateReq>,
) -> ApiResult<Json<Value>> {
    let host = validate_host(&req.host)?;
    let username = validate_username(&req.username)?;
    validate_password(&req.password)?;

    // 先再认证，再碰 docker / 库：密码错误时不登录、不落库、不审计。
    require_reauth(
        &state,
        &who,
        &ip,
        req.current_password.as_deref(),
        "registry.login",
    )
    .await?;

    let client = docker_client(&state).await?;
    if let Err(err) = client.login(&host, &username, &req.password).await {
        let message = bounded_docker_error(&err, Some(&req.password));
        tracing::warn!(host = %host, error = %message, "registry docker login 失败");
        return Err(ApiError::BadRequest(message));
    }

    let password_enc = encrypt_password(&state, &req.password)?;
    let now = time::now_secs();
    // 同一 host 重复登录是更新：保留原 id / created_at，覆盖用户名与口令。
    let (id, created_at) = match state.db.get_docker_registry_by_host(&host)? {
        Some(existing) => (existing.id, existing.created_at),
        None => (new_registry_id(), now),
    };
    state.db.upsert_docker_registry(&DockerRegistryRow {
        id,
        host: host.clone(),
        username,
        password_enc,
        created_at,
        updated_at: now,
    })?;
    let row = state
        .db
        .get_docker_registry_by_host(&host)?
        .ok_or_else(|| ApiError::Internal("registry 凭据写入后读不到".into()))?;

    audit(&state, &who, &ip, "registry_login", &row)?;
    Ok(Json(json!({ "item": registry_view(&row) })))
}

pub async fn update(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<UpdateReq>,
) -> ApiResult<Json<Value>> {
    let row = state
        .db
        .get_docker_registry(&id)?
        .ok_or_else(|| ApiError::NotFound("registry 凭据".into()))?;

    require_reauth(
        &state,
        &who,
        &ip,
        req.current_password.as_deref(),
        "registry.update",
    )
    .await?;

    let username = match req.username.as_deref() {
        Some(raw) => validate_username(raw)?,
        None => row.username.clone(),
    };
    let new_password = match req.password.as_deref() {
        None | Some("") => None,
        Some(raw) => {
            validate_password(raw)?;
            Some(raw.to_string())
        }
    };

    let username_changed = username != row.username;
    let password_changed = new_password.is_some();
    let now = time::now_secs();

    // 用户名或口令变了才重新 docker login：只改用户名时用库里保留的口令。
    let password_enc = if username_changed || password_changed {
        let plain = match &new_password {
            Some(password) => password.clone(),
            None => decrypt_password(&state, &row)?,
        };
        let client = docker_client(&state).await?;
        if let Err(err) = client.login(&row.host, &username, &plain).await {
            let message = bounded_docker_error(&err, Some(&plain));
            tracing::warn!(host = %row.host, error = %message, "registry docker login 失败");
            return Err(ApiError::BadRequest(message));
        }
        match &new_password {
            Some(password) => encrypt_password(&state, password)?,
            None => row.password_enc.clone(),
        }
    } else {
        row.password_enc.clone()
    };

    state.db.upsert_docker_registry(&DockerRegistryRow {
        id: row.id.clone(),
        host: row.host.clone(),
        username,
        password_enc,
        created_at: row.created_at,
        updated_at: now,
    })?;
    let updated = state
        .db
        .get_docker_registry(&row.id)?
        .ok_or_else(|| ApiError::Internal("registry 凭据更新后读不到".into()))?;

    audit(&state, &who, &ip, "registry_update", &updated)?;
    Ok(Json(json!({ "item": registry_view(&updated) })))
}

pub async fn logout(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<LogoutReq>,
) -> ApiResult<Json<Value>> {
    let row = state
        .db
        .get_docker_registry(&id)?
        .ok_or_else(|| ApiError::NotFound("registry 凭据".into()))?;

    require_reauth(
        &state,
        &who,
        &ip,
        req.current_password.as_deref(),
        "registry.logout",
    )
    .await?;

    // docker logout 失败时保留行：库里仍有一份与 docker 实际凭据一致的记录，
    // 用户可重试，而不是「面板说删了、docker 里还留着」。
    let client = docker_client(&state).await?;
    if let Err(err) = client.logout(&row.host).await {
        let message = bounded_docker_error(&err, None);
        tracing::warn!(host = %row.host, error = %message, "registry docker logout 失败");
        return Err(ApiError::BadRequest(message));
    }

    state.db.delete_docker_registry(&row.id)?;
    audit(&state, &who, &ip, "registry_logout", &row)?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::Method;
    use zaobot_core::Db;
    use zaobot_core::auth::hash_password;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::CmdOutput;
    use zaobot_tools::MockRunner;

    const VERSION: &str = "Docker version 27.1.1, build abc\n";
    const CURRENT: &str = "Admin-12345";

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn ip() -> ClientIp {
        ClientIp("10.9.8.7".into())
    }

    /// 默认全成功的 runner；失败用例自己换桩。
    fn runner() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
                .stub_args("docker", &["login"], CmdOutput::ok("Login Succeeded\n"))
                .stub_args(
                    "docker",
                    &["logout"],
                    CmdOutput::ok("Removing login credentials for ghcr.io\n"),
                ),
        )
    }

    fn state(name: &str, runner: Arc<MockRunner>) -> (AppState, Db) {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        db.create_user("admin", &hash_password(CURRENT).unwrap(), false)
            .unwrap();
        let st = AppState::for_test(cfg, db.clone()).with_runner(runner);
        (st, db)
    }

    fn create_req(host: &str, username: &str, password: &str) -> CreateReq {
        CreateReq {
            host: host.into(),
            username: username.into(),
            password: password.into(),
            current_password: Some(CURRENT.into()),
        }
    }

    fn update_req(username: Option<&str>, password: Option<&str>) -> UpdateReq {
        UpdateReq {
            username: username.map(str::to_string),
            password: password.map(str::to_string),
            current_password: Some(CURRENT.into()),
        }
    }

    fn seed(
        st: &AppState,
        db: &Db,
        host: &str,
        username: &str,
        password: &str,
    ) -> DockerRegistryRow {
        let created_at = time::now_secs() - 100;
        let row = DockerRegistryRow {
            id: "dr_seed".into(),
            host: host.into(),
            username: username.into(),
            password_enc: hex::encode(st.key.encrypt_str(password).unwrap()),
            created_at,
            updated_at: created_at,
        };
        db.upsert_docker_registry(&row).unwrap();
        row
    }

    fn login_specs(runner: &MockRunner) -> Vec<zaobot_tools::CmdSpec> {
        runner
            .specs()
            .into_iter()
            .filter(|s| s.args.first().is_some_and(|a| a == "login"))
            .collect()
    }

    fn audit_text(db: &Db) -> String {
        db.recent_audit(50)
            .unwrap()
            .iter()
            .map(|a| format!("{} {}", a.action, a.detail.as_deref().unwrap_or("")))
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[tokio::test]
    async fn create_requires_reauth_and_stores_nothing() {
        let runner = runner();
        let (st, db) = state("reg-reauth", runner.clone());

        // 缺失（字段省略 / None）与空串都必须走 400 reauth_required，
        // 而不是 serde 的 422，也不能写库或跑 docker login。
        let mut req = create_req("ghcr.io", "deploy", "Registry-1");
        req.current_password = None;
        let err = create(State(st.clone()), auth(), ip(), Json(req))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");

        let mut req = create_req("ghcr.io", "deploy", "Registry-1");
        req.current_password = Some(String::new());
        let err = create(State(st.clone()), auth(), ip(), Json(req))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");

        // 错误的非空密码与「缺失」不同：400 reauth_failed。
        let mut req = create_req("ghcr.io", "deploy", "Registry-1");
        req.current_password = Some("wrong-password".into());
        let err = create(State(st.clone()), auth(), ip(), Json(req))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");

        assert!(db.list_docker_registries().unwrap().is_empty());
        let audits = audit_text(&db);
        assert!(!audits.contains("registry_login"));
        assert_eq!(
            audits.matches("reauth_failed").count(),
            1,
            "只有错误的非空密码写 reauth_failed；缺失/空串不写：{audits}"
        );
        assert!(
            login_specs(&runner).is_empty(),
            "再认证失败不能调用 docker login"
        );
    }

    #[tokio::test]
    async fn create_rejects_invalid_host_username_and_password() {
        let runner = runner();
        let (st, db) = state("reg-validate", runner.clone());

        let long_host = "a".repeat(254);
        for host in [
            "",
            "https://ghcr.io",
            "ghcr.io/path",
            "ghcr io",
            "user@ghcr.io",
            "ghcr.io:0",
            "ghcr.io:65536",
            "ghcr.io:abc",
            "ghcr.io:1:2",
            "ghcr.io:",
            ":5000",
            "-ghcr.io",
            "--help",
            ".ghcr.io",
            "ghcr.io\n",
            long_host.as_str(),
        ] {
            let err = create(
                State(st.clone()),
                auth(),
                ip(),
                Json(create_req(host, "deploy", "Registry-1")),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "host `{host}` 必须 400，实际 {err:?}"
            );
        }

        let long_username = "u".repeat(129);
        for username in ["", "   ", "bad\nname", long_username.as_str()] {
            let err = create(
                State(st.clone()),
                auth(),
                ip(),
                Json(create_req("ghcr.io", username, "Registry-1")),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "username `{username}` 必须 400，实际 {err:?}"
            );
        }

        let long_password = "p".repeat(257);
        for password in ["", "bad\npassword", long_password.as_str()] {
            let err = create(
                State(st.clone()),
                auth(),
                ip(),
                Json(create_req("ghcr.io", "deploy", password)),
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, ApiError::BadRequest(_)),
                "password 长度 {} 必须 400，实际 {err:?}",
                password.len()
            );
        }

        assert!(db.list_docker_registries().unwrap().is_empty());
        assert!(
            login_specs(&runner).is_empty(),
            "非法输入不能跑 docker login"
        );
    }

    #[tokio::test]
    async fn create_success_encrypts_password_and_never_returns_or_audits_it() {
        let runner = runner();
        let (st, db) = state("reg-create", runner.clone());

        // 大写 host 规范化成小写，端口按数值重写。
        let Json(v) = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(create_req("GHCR.IO:05000", "deploy", "Registry-Secret-1")),
        )
        .await
        .unwrap();

        let item = &v["item"];
        assert_eq!(item["host"], "ghcr.io:5000");
        assert_eq!(item["username"], "deploy");
        assert!(item["id"].as_str().unwrap().starts_with("dr_"));
        assert!(item.get("password").is_none(), "响应不能带口令：{v}");
        assert!(item.get("password_enc").is_none(), "响应不能带密文：{v}");

        let rows = db.list_docker_registries().unwrap();
        assert_eq!(rows.len(), 1);
        assert_ne!(rows[0].password_enc, "Registry-Secret-1");
        let blob = hex::decode(&rows[0].password_enc).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), "Registry-Secret-1");

        // 列表同样没有口令/密文。
        let Json(listed) = list(State(st.clone()), auth()).await.unwrap();
        let text = listed.to_string();
        assert!(!text.contains("Registry-Secret-1"), "{text}");
        assert!(!text.contains(&rows[0].password_enc), "{text}");
        assert!(!text.contains("password_enc"), "{text}");

        // docker login：口令只在 stdin。
        let specs = login_specs(&runner);
        assert_eq!(specs.len(), 1);
        assert_eq!(
            specs[0].args,
            vec![
                "login",
                "ghcr.io:5000",
                "--username",
                "deploy",
                "--password-stdin",
            ]
        );
        assert_eq!(
            specs[0].stdin.as_deref(),
            Some(b"Registry-Secret-1\n".as_slice())
        );
        assert!(
            specs[0]
                .args
                .iter()
                .all(|a| !a.contains("Registry-Secret-1"))
        );

        // 审计：有 host / username，没有口令。
        let audits = db.recent_audit(20).unwrap();
        let entry = audits
            .iter()
            .find(|a| a.action == "registry_login")
            .expect("必须写 registry_login 审计");
        let detail = entry.detail.as_deref().unwrap_or("");
        assert!(detail.contains("ghcr.io:5000"), "{detail}");
        assert!(detail.contains("deploy"), "{detail}");
        assert!(!detail.contains("Registry-Secret-1"), "{detail}");
        assert!(!detail.contains(&rows[0].password_enc), "{detail}");
    }

    #[tokio::test]
    async fn re_login_same_host_updates_in_place() {
        let runner = runner();
        let (st, db) = state("reg-upsert", runner.clone());
        let Json(first) = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(create_req("ghcr.io", "deploy", "Registry-1")),
        )
        .await
        .unwrap();
        let Json(second) = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(create_req("ghcr.io", "ci", "Registry-2")),
        )
        .await
        .unwrap();

        assert_eq!(first["item"]["id"], second["item"]["id"], "同 host 复用 id");
        let rows = db.list_docker_registries().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].username, "ci");
        let blob = hex::decode(&rows[0].password_enc).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), "Registry-2");
    }

    #[tokio::test]
    async fn create_login_failure_stores_nothing_and_keeps_existing_row() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
                .stub_args(
                    "docker",
                    &["login"],
                    CmdOutput::fail(1, "Error response from daemon: unauthorized\n"),
                ),
        );
        let (st, db) = state("reg-login-fail", runner.clone());

        let err = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(create_req("ghcr.io", "deploy", "Registry-1")),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(message) => {
                assert!(message.contains("unauthorized"), "{message}");
                assert!(!message.contains("Registry-1"), "{message}");
            }
            other => panic!("登录失败必须 400：{other:?}"),
        }
        assert!(db.list_docker_registries().unwrap().is_empty());
        assert!(!audit_text(&db).contains("registry_login"));

        // 已有一行时失败：原行保持原样。
        let old = seed(&st, &db, "ghcr.io", "deploy", "Old-Pass");
        let err = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(create_req("ghcr.io", "ci", "New-Pass")),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        let rows = db.list_docker_registries().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, old.id);
        assert_eq!(rows[0].username, "deploy");
        assert_eq!(rows[0].password_enc, old.password_enc);
        assert_eq!(rows[0].updated_at, old.updated_at);
    }

    #[tokio::test]
    async fn login_failure_error_is_bounded_sanitized_and_redacts_password() {
        let long = "x".repeat(2000);
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
                .stub_args(
                    "docker",
                    &["login"],
                    // 故意让 stderr 回显口令：即使 docker 行为异常，响应也不能带出它。
                    CmdOutput::fail(1, format!("bad\u{7}line Registry-1 {long}\nsecond")),
                ),
        );
        let (st, _db) = state("reg-error-bound", runner);
        let err = create(
            State(st.clone()),
            auth(),
            ip(),
            Json(create_req("ghcr.io", "deploy", "Registry-1")),
        )
        .await
        .unwrap_err();
        let ApiError::BadRequest(message) = err else {
            panic!("应为 400");
        };
        assert!(
            message.chars().count() <= MAX_ERROR_CHARS + 20,
            "错误文本必须截断（{} 字符）",
            message.chars().count()
        );
        assert!(message.ends_with('…'), "截断后要有省略号：{message}");
        assert!(!message.chars().any(char::is_control), "{message}");
        assert!(
            !message.contains("Registry-1"),
            "错误文本必须抹掉口令：{message}"
        );
        assert!(message.contains("***"), "口令应被替换为 ***：{message}");
    }

    #[tokio::test]
    async fn update_keeps_password_when_empty_and_relogins_with_old_one() {
        let runner = runner();
        let (st, db) = state("reg-update", runner.clone());
        let old = seed(&st, &db, "ghcr.io", "deploy", "Old-Pass");

        let Json(v) = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(update_req(Some("ci"), Some(""))),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["username"], "ci");
        let row = db.get_docker_registry(&old.id).unwrap().unwrap();
        assert_eq!(row.password_enc, old.password_enc, "空口令保留原密文");
        let blob = hex::decode(&row.password_enc).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), "Old-Pass");
        let specs = login_specs(&runner);
        assert_eq!(specs.len(), 1, "改用户名要重新登录");
        assert_eq!(
            specs[0].args,
            vec!["login", "ghcr.io", "--username", "ci", "--password-stdin"]
        );
        assert_eq!(specs[0].stdin.as_deref(), Some(b"Old-Pass\n".as_slice()));

        // 只改口令：用现有用户名登录，密文更新。
        let Json(v) = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(update_req(None, Some("New-Pass"))),
        )
        .await
        .unwrap();
        assert_eq!(v["item"]["username"], "ci");
        let row = db.get_docker_registry(&old.id).unwrap().unwrap();
        assert_ne!(row.password_enc, old.password_enc);
        let blob = hex::decode(&row.password_enc).unwrap();
        assert_eq!(st.key.decrypt_str(&blob).unwrap(), "New-Pass");
        let specs = login_specs(&runner);
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[1].stdin.as_deref(), Some(b"New-Pass\n".as_slice()));

        // 什么都不改：不调用 docker login。
        let _ = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(update_req(None, None)),
        )
        .await
        .unwrap();
        assert_eq!(login_specs(&runner).len(), 2, "无变更不重登录");

        let text = audit_text(&db);
        assert!(text.contains("registry_update"), "{text}");
        assert!(
            !text.contains("Old-Pass") && !text.contains("New-Pass"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn update_login_failure_keeps_old_row_unchanged() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
                .stub_args(
                    "docker",
                    &["login"],
                    CmdOutput::fail(1, "Error response from daemon: unauthorized\n"),
                ),
        );
        let (st, db) = state("reg-update-fail", runner);
        let old = seed(&st, &db, "ghcr.io", "deploy", "Old-Pass");

        let err = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(update_req(Some("ci"), Some("New-Pass"))),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert_eq!(
            db.get_docker_registry(&old.id).unwrap().unwrap(),
            old,
            "登录失败不能改动旧行"
        );
    }

    #[tokio::test]
    async fn update_and_logout_require_reauth() {
        let (st, db) = state("reg-update-reauth", runner());
        let old = seed(&st, &db, "ghcr.io", "deploy", "Old-Pass");

        // 缺失 current_password → 400 reauth_required（不是 422），旧行不变。
        let mut req = update_req(Some("ci"), None);
        req.current_password = None;
        let err = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(req),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert_eq!(db.get_docker_registry(&old.id).unwrap().unwrap(), old);

        // 空串同样按缺失处理。
        let mut req = update_req(Some("ci"), None);
        req.current_password = Some(String::new());
        let err = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(req),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");

        // 错误的非空密码 → 400 reauth_failed，与缺失可区分。
        let mut req = update_req(Some("ci"), None);
        req.current_password = Some("wrong".into());
        let err = update(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(req),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed));
        assert_eq!(db.get_docker_registry(&old.id).unwrap().unwrap(), old);

        // logout 的缺失 / 错误密码同样是 400，且行必须保留。
        let err = logout(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(LogoutReq {
                current_password: None,
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(db.get_docker_registry(&old.id).unwrap().is_some());

        let err = logout(
            State(st.clone()),
            auth(),
            ip(),
            Path(old.id.clone()),
            Json(LogoutReq {
                current_password: Some("wrong".into()),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed));
        assert!(db.get_docker_registry(&old.id).unwrap().is_some());
    }

    #[tokio::test]
    async fn logout_removes_row_only_after_docker_logout_succeeds() {
        let runner = runner();
        let (st, db) = state("reg-logout", runner.clone());
        let row = seed(&st, &db, "ghcr.io:5000", "deploy", "Old-Pass");

        let Json(v) = logout(
            State(st.clone()),
            auth(),
            ip(),
            Path(row.id.clone()),
            Json(LogoutReq {
                current_password: Some(CURRENT.into()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(v, json!({ "ok": true }));
        assert!(db.get_docker_registry(&row.id).unwrap().is_none());
        let specs = runner.specs();
        let logout_spec = specs
            .iter()
            .find(|s| s.args.first().is_some_and(|a| a == "logout"))
            .expect("必须调用 docker logout");
        assert_eq!(
            logout_spec.args,
            vec!["logout", "ghcr.io:5000"],
            "logout 的 argv 固定且只有 host"
        );
        let text = audit_text(&db);
        assert!(text.contains("registry_logout"), "{text}");
        assert!(!text.contains("Old-Pass"), "{text}");
    }

    #[tokio::test]
    async fn logout_failure_keeps_row() {
        let runner = Arc::new(
            MockRunner::new()
                .stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
                .stub_args(
                    "docker",
                    &["logout"],
                    CmdOutput::fail(1, "error logging out: permission denied\n"),
                ),
        );
        let (st, db) = state("reg-logout-fail", runner);
        let row = seed(&st, &db, "ghcr.io", "deploy", "Old-Pass");

        let err = logout(
            State(st.clone()),
            auth(),
            ip(),
            Path(row.id.clone()),
            Json(LogoutReq {
                current_password: Some(CURRENT.into()),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert!(
            db.get_docker_registry(&row.id).unwrap().is_some(),
            "docker logout 失败必须保留行"
        );
        assert!(!audit_text(&db).contains("registry_logout"));
    }

    #[tokio::test]
    async fn update_and_logout_missing_id_are_404() {
        let (st, _db) = state("reg-404", runner());
        let err = update(
            State(st.clone()),
            auth(),
            ip(),
            Path("dr_missing".into()),
            Json(update_req(None, None)),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "{err:?}");

        let err = logout(
            State(st.clone()),
            auth(),
            ip(),
            Path("dr_missing".into()),
            Json(LogoutReq {
                current_password: Some(CURRENT.into()),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)), "{err:?}");
    }

    #[test]
    fn current_password_is_optional_and_blank_is_preserved() {
        // 省略字段要能反序列化成 None，交给 require_reauth 返回 400
        // reauth_required，而不是 serde 的 422。
        let create: CreateReq =
            serde_json::from_str(r#"{"host":"ghcr.io","username":"u","password":"p"}"#).unwrap();
        assert!(create.current_password.is_none());
        let update: UpdateReq = serde_json::from_str("{}").unwrap();
        assert!(update.current_password.is_none());
        let logout: LogoutReq = serde_json::from_str("{}").unwrap();
        assert!(logout.current_password.is_none());

        // 显式空串保留为 Some("")，由 require_reauth 统一当作缺失。
        let logout: LogoutReq = serde_json::from_str(r#"{"current_password":""}"#).unwrap();
        assert_eq!(logout.current_password.as_deref(), Some(""));
    }

    #[test]
    fn requests_deny_unknown_fields() {
        assert!(
            serde_json::from_str::<CreateReq>(
                r#"{"host":"ghcr.io","username":"u","password":"p","current_password":"c","extra":1}"#
            )
            .is_err(),
            "CreateReq 必须拒绝多余字段"
        );
        assert!(
            serde_json::from_str::<UpdateReq>(
                r#"{"host":"evil.io","username":"u","current_password":"c"}"#
            )
            .is_err(),
            "PUT 不能改 host，未知字段必须拒绝"
        );
        assert!(
            serde_json::from_str::<LogoutReq>(r#"{"current_password":"c","password":"p"}"#)
                .is_err(),
            "LogoutReq 必须拒绝多余字段"
        );
    }

    #[test]
    fn api_keys_cannot_manage_registries() {
        use crate::api_keys::scope_allows;

        for scope in ["read", "backups", "propose"] {
            for (method, path) in [
                (Method::GET, "/api/registries"),
                (Method::POST, "/api/registries"),
                (Method::PUT, "/api/registries/dr_1"),
                (Method::POST, "/api/registries/dr_1/logout"),
            ] {
                assert!(
                    !scope_allows(&[scope.to_string()], &method, path),
                    "{scope} 不应允许 {method} {path}"
                );
            }
        }
    }
}
