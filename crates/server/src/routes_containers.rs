//! 容器接口：**只读**。
//!
//! ```text
//! GET /api/containers/status            → { installed, daemon, version, reason }
//! GET /api/containers?all=1&df=1        → { items: [Container], df: DfReport|null }
//! GET /api/containers/{name}            → { item: ContainerDetail }
//! GET /api/containers/{name}/stats      → { item: ContainerStats }
//! GET /api/containers/{name}/logs?tail  → { text }
//! GET /api/images                       → { items: [Image + used_by/used_count/note/keep/cleanable] }
//! PUT /api/images/{id}/note             → { ok, note, keep }
//! GET /api/volumes                      → { items: [Volume + used_by/used_count/note] }
//! GET /api/networks                     → { items: [Network + used_by/used_count/note] }
//! PUT /api/volumes/{name}/note          → { ok, name, note }
//! PUT /api/networks/{name}/note         → { ok, name, note }
//! GET /api/compose/projects             → { items: [ComposeProject] }
//! GET /api/compose/projects/{name}/config → { project, compose, env }（只读）
//! GET /api/compose/projects/{name}/logs?tail → { project, text }
//! GET /api/docker/settings              → daemon 版本/驱动/mirrors/compose 根（只读）
//! POST /api/compose/validate            → { valid, services[], warnings[] } | { valid:false, error }
//! ```
//!
//! `compose/validate` 也只读：YAML 从 stdin 喂给 `docker compose config`，
//! 不落盘、不创建项目。创建仍是 `compose_apply` 剧本的事（写文件 + up）。
//!
//! 容器页的写操作**没有直连接口**：启停、删除都走内置剧本
//! （`container_ctl` / `container_remove` / …）→ 引擎 → 动作。写入只有一条
//! 路径，guard、审计、超时、报告因此只有一套；Agent 与人的写操作入口不同，
//! 但走的是同一条轨道（ADR-015 决策二）。
//!
//! 这里不自己拼 docker 命令：全部调用 `zaobot-docker` 的类型化方法，
//! 容器名进路由后先过 `ContainerName`，非法输入不会传给 docker 让它报错。

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;
use std::time::Duration;
use zaobot_docker::{
    ContainerName, DockerClient, DockerError, Image, ImageId, NetworkName, ProjectName, VolumeName,
};
use zaobot_tools::{CmdSpec, ToolError};

use crate::auth::{AuthUser, ClientIp};
use crate::state::AppState;

/// 容器接口的错误形状与 `ApiError` 的 JSON 一致（`{error, hint?}`），
/// 但状态码与文案按 `DockerError` 的映射表单独定。放进 `ApiError` 会污染
/// 所有接口的语义，这里只需要一套容器专用的映射。
#[derive(Debug)]
pub struct ContainerError {
    status: StatusCode,
    message: String,
    hint: Option<String>,
}

impl ContainerError {
    fn new(status: StatusCode, message: impl Into<String>, hint: Option<&str>) -> Self {
        Self {
            status,
            message: message.into(),
            hint: hint.map(str::to_string),
        }
    }

    /// `DockerError` → HTTP。文案是给人看的，不是 stderr 原文：
    /// daemon 连接失败的 stderr 里带宿主 socket 路径，没必要进响应体；
    /// 其它错误的原文只进面板日志。
    fn from_docker(err: DockerError) -> Self {
        match err {
            DockerError::NotInstalled => Self::new(
                StatusCode::BAD_REQUEST,
                "这台机器没有安装 Docker",
                Some("环境页可以查看安装状态"),
            ),
            DockerError::DaemonUnavailable(_) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "Docker daemon 无法连接",
                Some("检查 docker 服务与面板进程的 docker 组权限"),
            ),
            DockerError::NotFound(_) => Self::new(
                StatusCode::NOT_FOUND,
                "该容器不存在",
                Some("可能刚刚被删除，刷新列表"),
            ),
            DockerError::Timeout => Self::new(StatusCode::GATEWAY_TIMEOUT, "Docker 响应超时", None),
            other => {
                tracing::error!(error = %other, "docker 查询失败");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "内部错误",
                    Some("详情已记入面板日志"),
                )
            }
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message, None)
    }
}

impl IntoResponse for ContainerError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.message });
        if let Some(hint) = self.hint {
            body["hint"] = json!(hint);
        }
        (self.status, Json(body)).into_response()
    }
}

impl From<zaobot_core::CoreError> for ContainerError {
    fn from(err: zaobot_core::CoreError) -> Self {
        tracing::error!(error = %err, "容器接口的数据库调用失败");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "内部错误",
            Some("详情已记入面板日志"),
        )
    }
}

/// 探测过的客户端；没装时按映射表返回 400。
async fn client(state: &AppState) -> Result<Arc<DockerClient>, ContainerError> {
    state
        .docker
        .get(state.runner.clone())
        .await
        .ok_or_else(|| ContainerError::from_docker(DockerError::NotInstalled))
}

/// 名字先过 newtype：非法名字是 400 且**不起子进程**。
fn container_name(raw: &str) -> Result<ContainerName, ContainerError> {
    ContainerName::parse(raw).map_err(|e| ContainerError::bad_request(format!("容器名不合法：{e}")))
}

#[derive(Debug, Default, Deserialize)]
pub struct StatusQuery {
    /// 1 时强制重新探测（页面上的「重新检测」）
    #[serde(default)]
    refresh: Option<String>,
}

/// `1` / `true` / `yes` / `on` 为真；缺省值由调用方给。
fn query_flag(value: &Option<String>, default: bool) -> bool {
    match value.as_deref().map(str::trim) {
        None | Some("") => default,
        Some(raw) => !matches!(
            raw.to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
    }
}

pub async fn status(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<StatusQuery>,
) -> Json<Value> {
    if query_flag(&query.refresh, false) {
        state.docker.invalidate();
    }
    let probe = state.docker.probe(state.runner.clone()).await;
    Json(json!({
        "installed": probe.installed,
        "daemon": probe.daemon,
        "version": probe.version,
        "reason": probe.reason,
    }))
}

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    /// 1（缺省）看全部容器，含已停止的
    #[serde(default)]
    all: Option<String>,
    /// 1 时附带 `docker system df`（要 1~3 秒，首屏才带）
    #[serde(default)]
    df: Option<String>,
}

pub async fn list(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, ContainerError> {
    let client = client(&state).await?;
    let items = client
        .list_containers(query_flag(&query.all, true))
        .await
        .map_err(ContainerError::from_docker)?;
    let df = if query_flag(&query.df, false) {
        Some(
            client
                .system_df()
                .await
                .map_err(ContainerError::from_docker)?,
        )
    } else {
        None
    };
    Ok(Json(json!({ "items": items, "df": df })))
}

pub async fn detail(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(name): Path<String>,
) -> Result<Json<Value>, ContainerError> {
    let name = container_name(&name)?;
    let client = client(&state).await?;
    let item = client
        .inspect(&name)
        .await
        .map_err(ContainerError::from_docker)?;
    Ok(Json(json!({ "item": item })))
}

pub async fn stats(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(name): Path<String>,
) -> Result<Json<Value>, ContainerError> {
    let name = container_name(&name)?;
    let client = client(&state).await?;
    let item = client
        .stats(&name)
        .await
        .map_err(ContainerError::from_docker)?;
    Ok(Json(json!({ "item": item })))
}

#[derive(Debug, Default, Deserialize)]
pub struct LogsQuery {
    /// 最后多少行：夹到 1~2000，缺省 200
    #[serde(default)]
    tail: Option<u32>,
}

pub async fn logs(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(name): Path<String>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<Value>, ContainerError> {
    let name = container_name(&name)?;
    let tail = query.tail.unwrap_or(200).clamp(1, 2000);
    let client = client(&state).await?;
    // runner 超限时已在文本末尾追加「…（输出被截断，原始 N 字节）」；
    // 这里原样透传，不解析、不二次截断。
    let text = client
        .logs(&name, tail)
        .await
        .map_err(ContainerError::from_docker)?;
    Ok(Json(json!({ "text": text })))
}

pub async fn images(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ContainerError> {
    let client = client(&state).await?;
    let images = client
        .list_images()
        .await
        .map_err(ContainerError::from_docker)?;
    // 使用关系只看 `docker ps -a` 的 Image 字段（ID / 引用 / digest 精确匹配，
    // 不猜名字）。已停止的容器也算「占用」：镜像还在被它引用。
    let containers = client
        .list_containers(true)
        .await
        .map_err(ContainerError::from_docker)?;

    let mut used: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();
    for image in &images {
        let names: Vec<String> = containers
            .iter()
            .filter(|c| container_uses_image(&c.image, image))
            .map(|c| c.name.clone())
            .collect();
        if !names.is_empty() {
            let entry = used.entry(image.id.clone()).or_default();
            entry.extend(names);
            entry.sort();
            entry.dedup();
        }
    }

    let notes: std::collections::HashMap<String, zaobot_core::db::ImageNote> = state
        .db
        .list_image_notes()?
        .into_iter()
        .map(|n| (n.image_id.clone(), n))
        .collect();

    let items: Vec<Value> = images
        .into_iter()
        .map(|image| {
            let used_by = used.get(&image.id).cloned().unwrap_or_default();
            let note = notes.get(&image.id);
            let keep = note.is_some_and(|n| n.keep);
            json!({
                "id": image.id,
                "repository": image.repository,
                "tag": image.tag,
                "digest": image.digest,
                "created_at": image.created_at,
                "created_since": image.created_since,
                "size_bytes": image.size_bytes,
                "size_text": image.size_text,
                "used_by": used_by,
                "used_count": used_by.len(),
                "note": note.map(|n| n.note.clone()).unwrap_or_default(),
                "keep": keep,
                "cleanable": used_by.is_empty() && !keep,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

/// 容器 `ps` 的 Image 字段是否指向这一条镜像行。
///
/// 精确匹配三种写法，不做模糊猜测：
/// - 完整镜像 ID（`sha256:…`）或 12 位以上的短 ID（docker 自己的 ID 规则）
/// - `repository:tag`（`<none>` 不参与）
/// - digest（容器用 `@sha256:…` 创建时，ps 显示的就是 digest）
///
/// 注意镜像的多个 tag 共享同一个 ID：只要某个 tag 的行匹配上，其它同 ID
/// 的行也算被占用（`images` 处理里按 ID 汇总）。
pub(crate) fn container_uses_image(container_image: &str, image: &Image) -> bool {
    let container_image = container_image.trim();
    if container_image.is_empty() {
        return false;
    }
    if container_image == image.id {
        return true;
    }
    // 短 ID：全十六进制，12..=64 位；与完整 ID 的十六进制部分前缀匹配。
    let bare = container_image
        .strip_prefix("sha256:")
        .unwrap_or(container_image);
    if bare.len() >= 12
        && bare.len() <= 64
        && bare.bytes().all(|b| b.is_ascii_hexdigit())
        && image
            .id
            .strip_prefix("sha256:")
            .is_some_and(|full| full.starts_with(bare))
    {
        return true;
    }
    if image.digest.as_deref() == Some(container_image) {
        return true;
    }
    if image.repository != "<none>" && image.tag != "<none>" {
        return container_image == format!("{}:{}", image.repository, image.tag);
    }
    false
}

/// 镜像 ID 的规范键：`sha256:` 前缀 + 小写。短 ID 保持原样——没有完整 ID
/// 就无从补全，界面请传列表里给出的完整 ID。
pub(crate) fn canonical_image_id(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.strip_prefix("sha256:") {
        Some(body) if body.len() == 64 => format!("sha256:{body}"),
        _ => lower,
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct NoteReq {
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub keep: bool,
}

/// 备注上限按**字符**计（不是字节）：200 个汉字应当被接受。
const MAX_NOTE_CHARS: usize = 200;

/// 写镜像备注（`{note, keep}`）。审计只记 `image <id> keep=0|1 note_len=N`，
/// 不记 note 全文的长度之外的内容——备注可能含用户顺手贴进去的口令。
pub async fn put_image_note(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(id): Path<String>,
    Json(req): Json<NoteReq>,
) -> Result<Json<Value>, ContainerError> {
    let parsed = ImageId::parse(&id)
        .map_err(|e| ContainerError::bad_request(format!("镜像 ID 不合法：{e}")))?;
    let image_id = canonical_image_id(parsed.as_str());
    let note = req.note.trim_end().to_string();
    let note_len = note.chars().count();
    if note_len > MAX_NOTE_CHARS {
        return Err(ContainerError::bad_request(format!(
            "备注最多 {MAX_NOTE_CHARS} 个字符（收到 {note_len} 个）"
        )));
    }

    state.db.upsert_image_note(&image_id, &note, req.keep)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "docker_image_note",
        Some(&format!(
            "image {image_id} keep={} note_len={note_len}",
            if req.keep { 1 } else { 0 }
        )),
    )?;
    Ok(Json(
        json!({ "ok": true, "id": image_id, "note": note, "keep": req.keep }),
    ))
}

/// 只读的 Docker 设置：daemon 版本与驱动、registry mirrors、compose 根。
///
/// **不写任何宿主文件**：`daemon.json` 只读，读不到就是空 mirrors。
/// `unsupported` 是前端据此标「未上线」的清单（改这些都要写 daemon.json）。
pub async fn settings(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ContainerError> {
    let client = client(&state).await?;
    let info = client
        .daemon_info()
        .await
        .map_err(ContainerError::from_docker)?;
    let mirrors =
        zaobot_docker::read_registry_mirrors(std::path::Path::new("/etc/docker/daemon.json"));
    let compose_root = state.cfg.data_dir.join("compose");
    Ok(Json(json!({
        "version": info.version,
        "storage_driver": info.storage_driver,
        "logging_driver": info.logging_driver,
        "cgroup_driver": info.cgroup_driver,
        "registry_mirrors": mirrors,
        "daemon_config": "/etc/docker/daemon.json",
        "compose_root": compose_root.to_string_lossy(),
        "writable": false,
        "unsupported": ["registry-mirrors", "log-driver", "ipv6"],
    })))
}

pub async fn volumes(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ContainerError> {
    let client = client(&state).await?;
    let volumes = client
        .list_volumes()
        .await
        .map_err(ContainerError::from_docker)?;
    // 只保留 `volume ls` 里真实存在的名字：容器侧可能还记着已删除的
    // 卷（数据目录残留），那不是列表项，也不该出现在任何 used_by 里。
    let usage = client
        .container_resources()
        .await
        .map_err(ContainerError::from_docker)?;
    let notes: std::collections::HashMap<String, zaobot_core::db::DockerNote> = state
        .db
        .list_docker_notes("volume")?
        .into_iter()
        .map(|n| (n.object_id.clone(), n))
        .collect();

    let items: Vec<Value> = volumes
        .into_iter()
        .map(|volume| {
            let used_by = usage.volumes.get(&volume.name).cloned().unwrap_or_default();
            let used_count = used_by.len();
            let note = notes
                .get(&volume.name)
                .map(|n| n.note.clone())
                .unwrap_or_default();
            json!({
                "name": volume.name,
                "driver": volume.driver,
                "mountpoint": volume.mountpoint,
                "scope": volume.scope,
                "created_at": volume.created_at,
                "labels": volume.labels,
                "used_by": used_by,
                "used_count": used_count,
                "note": note,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn networks(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ContainerError> {
    let client = client(&state).await?;
    let networks = client
        .list_networks()
        .await
        .map_err(ContainerError::from_docker)?;
    // 与卷一致：只有 `network ls` 里的名字才算数。
    let usage = client
        .container_resources()
        .await
        .map_err(ContainerError::from_docker)?;
    let notes: std::collections::HashMap<String, zaobot_core::db::DockerNote> = state
        .db
        .list_docker_notes("network")?
        .into_iter()
        .map(|n| (n.object_id.clone(), n))
        .collect();

    let items: Vec<Value> = networks
        .into_iter()
        .map(|network| {
            let used_by = usage
                .networks
                .get(&network.name)
                .cloned()
                .unwrap_or_default();
            let used_count = used_by.len();
            let note = notes
                .get(&network.name)
                .map(|n| n.note.clone())
                .unwrap_or_default();
            json!({
                "id": network.id,
                "name": network.name,
                "driver": network.driver,
                "scope": network.scope,
                "ipv6": network.ipv6,
                "internal": network.internal,
                "created_at": network.created_at,
                "labels": network.labels,
                "used_by": used_by,
                "used_count": used_count,
                "note": note,
            })
        })
        .collect();
    Ok(Json(json!({ "items": items })))
}

#[derive(Debug, Default, Deserialize)]
pub struct ObjectNoteReq {
    #[serde(default)]
    pub note: String,
}

/// 新备注的统一校验：先 trim，再按字符数（不是字节）限 200。
fn note_text(req: &ObjectNoteReq) -> Result<String, ContainerError> {
    let note = req.note.trim().to_string();
    let note_len = note.chars().count();
    if note_len > MAX_NOTE_CHARS {
        return Err(ContainerError::bad_request(format!(
            "备注最多 {MAX_NOTE_CHARS} 个字符（收到 {note_len} 个）"
        )));
    }
    Ok(note)
}

/// 写数据卷备注。审计只记 `volume <name> note_len=N`，不记备注全文——
/// 备注可能含用户顺手贴进去的口令。备注是面板元数据，不进 docker argv。
pub async fn put_volume_note(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(name): Path<String>,
    Json(req): Json<ObjectNoteReq>,
) -> Result<Json<Value>, ContainerError> {
    let name = VolumeName::parse(&name)
        .map_err(|e| ContainerError::bad_request(format!("卷名不合法：{e}")))?
        .as_str()
        .to_string();
    let note = note_text(&req)?;
    let note_len = note.chars().count();

    state.db.upsert_docker_note("volume", &name, &note)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "docker_volume_note",
        Some(&format!("volume {name} note_len={note_len}")),
    )?;
    Ok(Json(json!({ "ok": true, "name": name, "note": note })))
}

/// 写网络备注；审计语义与 [`put_volume_note`] 相同。
pub async fn put_network_note(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(name): Path<String>,
    Json(req): Json<ObjectNoteReq>,
) -> Result<Json<Value>, ContainerError> {
    let name = NetworkName::parse(&name)
        .map_err(|e| ContainerError::bad_request(format!("网络名不合法：{e}")))?
        .as_str()
        .to_string();
    let note = note_text(&req)?;
    let note_len = note.chars().count();

    state.db.upsert_docker_note("network", &name, &note)?;
    state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(&ip),
        "docker_network_note",
        Some(&format!("network {name} note_len={note_len}")),
    )?;
    Ok(Json(json!({ "ok": true, "name": name, "note": note })))
}

/// 配置文件状态：只 `stat` 链接本身，不跟随、不读内容、不 canonicalize。
/// engine 的宿主模式按原路径校验（必须存在且叶子不是软链），这里回答同一问题。
///
/// 返回 `(file_exists, file_is_symlink)`：
/// - 普通文件 → `(true, false)`；软链 → `(false, true)`；
/// - 不存在 / 不可读 / 目录等非普通文件 → `(false, false)`。
fn compose_file_status(path: &str) -> (bool, bool) {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => (false, true),
        Ok(meta) if meta.is_file() => (true, false),
        _ => (false, false),
    }
}

/// 与 `GET /api/compose/projects` 完全同源的项目清单：发现逻辑与 compose 根
/// 只有这一处，单项目接口不会看到列表里没有的项目。
async fn compose_project_list(
    state: &AppState,
) -> Result<Vec<zaobot_docker::ComposeProject>, ContainerError> {
    let root = state.cfg.data_dir.join("compose");
    client(state)
        .await?
        .compose_projects(&root.to_string_lossy())
        .await
        .map_err(ContainerError::from_docker)
}

/// 面板自建 compose 项目的展示与操作分界：`managed` 由
/// `<data_dir>/compose` 判定（ADR-015 决策三）。非 managed 项目照常返回，
/// 前端只展示不给操作。
///
/// 列表接口在这里补一次配置文件状态：标签来源的外部项目文件可能已被删除，
/// 或是软链；engine 执行时会拒绝，UI 必须提前把这些项目标成只读。
pub async fn projects(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> Result<Json<Value>, ContainerError> {
    let mut items = compose_project_list(&state).await?;
    // 纯解析层给的是 None（未检查）；只有这里做 IO。`file: None`
    // （多配置文件/无工作目录）保持未检查，不凭空造一个路径。
    for item in &mut items {
        if let Some(path) = item.file.as_deref() {
            let (file_exists, file_is_symlink) = compose_file_status(path);
            item.file_exists = Some(file_exists);
            item.file_is_symlink = Some(file_is_symlink);
        }
    }
    Ok(Json(json!({ "items": items })))
}

/// 单个配置文件（compose.yaml / `.env`）的只读视图。
///
/// `exists` 与列表接口的 `file_exists` 同义：只有**普通文件**才算存在；
/// 软链是 `exists=false, is_symlink=true`。内容最多 256 KiB，超限不读。
#[derive(Debug, serde::Serialize)]
struct ComposeFileView {
    path: Option<String>,
    exists: bool,
    is_symlink: bool,
    too_large: bool,
    content: String,
}

impl ComposeFileView {
    fn empty(path: Option<String>) -> Self {
        Self {
            path,
            exists: false,
            is_symlink: false,
            too_large: false,
            content: String::new(),
        }
    }

    /// 读取调用方给出的路径。这里不做任何限根：路径只能来自项目清单
    /// （`file` / `working_dir`），不接受请求里的路径。
    fn read(path: Option<&std::path::Path>) -> Self {
        let Some(path) = path else {
            return Self::empty(None);
        };
        let shown = path.to_string_lossy().into_owned();
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(_) => return Self::empty(Some(shown)),
        };
        if meta.file_type().is_symlink() {
            return Self {
                path: Some(shown),
                exists: false,
                is_symlink: true,
                too_large: false,
                content: String::new(),
            };
        }
        if !meta.is_file() {
            return Self::empty(Some(shown));
        }
        if meta.len() > MAX_COMPOSE_BYTES as u64 {
            return Self {
                path: Some(shown),
                exists: true,
                is_symlink: false,
                too_large: true,
                content: String::new(),
            };
        }
        match read_compose_file(path) {
            Ok(bytes) if bytes.len() > MAX_COMPOSE_BYTES => Self {
                path: Some(shown),
                exists: true,
                is_symlink: false,
                too_large: true,
                content: String::new(),
            },
            Ok(bytes) => Self {
                path: Some(shown),
                exists: true,
                is_symlink: false,
                too_large: false,
                // compose / .env 都是文本；非 UTF-8 用替换字符展示，不报错，
                // 也不把读取失败伪装成「文件不存在」之外的状态。
                content: String::from_utf8_lossy(&bytes).into_owned(),
            },
            Err(_) => Self::empty(Some(shown)),
        }
    }
}

/// 以只读、不跟随叶子软链的方式打开，并 `fstat` 确认是普通文件。
///
/// `ComposeFileView::read` 已用 `symlink_metadata` 判过一次；`O_NOFOLLOW`
/// 把 stat 与 open 之间的换链窗口也堵上（Unix）。
fn open_regular_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?
    };
    #[cfg(not(unix))]
    let file = std::fs::File::open(path)?;

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "配置文件不是普通文件",
        ));
    }
    Ok(file)
}

/// 读取一个配置文件；最多读 `MAX_COMPOSE_BYTES + 1` 字节，多出的 1 字节
/// 只用于判定「超限」，内容由调用方丢弃。
fn read_compose_file(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    let mut file = open_regular_file(path)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_COMPOSE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// `GET /api/compose/projects/{name}/config`：只读查看项目的 compose.yaml
/// 与 `.env`。路径只来自发现的项目（`file` / `working_dir`），请求里只有
/// 项目名；不跟随软链、单文件最多 256 KiB。
///
/// `.env` 可能含口令：只走登录会话，**内容不进日志、不写审计**。
pub async fn compose_config(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(name): Path<String>,
) -> Result<Json<Value>, ContainerError> {
    let name = ProjectName::parse(&name)
        .map_err(|e| ContainerError::bad_request(format!("项目名不合法：{e}")))?;
    let project = compose_project_list(&state)
        .await?
        .into_iter()
        .find(|project| project.name == name)
        .ok_or_else(|| {
            ContainerError::new(
                StatusCode::NOT_FOUND,
                format!("compose 项目 {name} 不存在"),
                Some("刷新项目清单后再试"),
            )
        })?;

    let compose = ComposeFileView::read(project.file.as_deref().map(std::path::Path::new));
    let env_path = project
        .working_dir
        .as_deref()
        .map(|dir| std::path::Path::new(dir).join(".env"));
    let env = ComposeFileView::read(env_path.as_deref());

    Ok(Json(json!({
        "project": name.as_str(),
        "compose": compose,
        "env": env,
    })))
}

/// compose 项目日志的 tail：默认 200，请求值夹到 20~500（不报错）。
const COMPOSE_LOGS_DEFAULT_TAIL: u32 = 200;
const COMPOSE_LOGS_MIN_TAIL: u32 = 20;
const COMPOSE_LOGS_MAX_TAIL: u32 = 500;

#[derive(Debug, Default, Deserialize)]
pub struct ComposeLogsQuery {
    #[serde(default)]
    tail: Option<u32>,
}

/// `GET /api/compose/projects/{name}/logs?tail=200`：项目聚合日志。
///
/// argv 由 `DockerClient::compose_logs` 固定拼装、不经 shell；输出上限
/// 256 KiB，截断提示由 runner 追加并原样返回。
pub async fn compose_logs(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(name): Path<String>,
    Query(query): Query<ComposeLogsQuery>,
) -> Result<Json<Value>, ContainerError> {
    let name = ProjectName::parse(&name)
        .map_err(|e| ContainerError::bad_request(format!("项目名不合法：{e}")))?;
    let tail = query
        .tail
        .unwrap_or(COMPOSE_LOGS_DEFAULT_TAIL)
        .clamp(COMPOSE_LOGS_MIN_TAIL, COMPOSE_LOGS_MAX_TAIL);
    let text = client(&state)
        .await?
        .compose_logs(&name, tail)
        .await
        .map_err(ContainerError::from_docker)?;
    Ok(Json(json!({ "project": name.as_str(), "text": text })))
}

/// compose.yaml / `.env` 的单文件上限。宿主上正常的文件远小于这个数；
/// 超了多半是误贴了日志。校验请求与只读查看共用这个上限。
const MAX_COMPOSE_BYTES: usize = 256 * 1024;
/// 短组的上限是 30 秒，但校验只是解析一份 YAML，给它 10 秒就够。
const COMPOSE_VALIDATE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Deserialize)]
pub struct ValidateRequest {
    project: String,
    #[serde(rename = "yaml")]
    yaml: String,
}

/// `{valid:false,error}` 的简写；校验失败是业务结果，不是 HTTP 错误。
fn invalid_compose(error: impl Into<String>) -> Json<Value> {
    Json(json!({ "valid": false, "error": error.into() }))
}

fn non_empty_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// 校验一份 compose.yaml：`docker compose -f - -p <project> config --services`，
/// YAML 走 stdin，**不落盘**。成功时 stdout 一行一个服务名，stderr 是 docker
/// 的警告（例如 `version` 已废弃），原样带回给界面。
///
/// 只读，进「短」组。这里不创建项目——创建 = 写文件 + up，走 `compose_apply`。
pub async fn validate(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Json(req): Json<ValidateRequest>,
) -> Result<Json<Value>, ContainerError> {
    // 名字先过 newtype：非法名字是 400 且不起子进程。
    let project = ProjectName::parse(&req.project)
        .map_err(|e| ContainerError::bad_request(format!("项目名不合法：{e}")))?;
    if req.yaml.len() > MAX_COMPOSE_BYTES {
        return Err(ContainerError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "compose 内容超过 256 KB",
            Some("只贴 compose.yaml 本身；日志或二进制内容不该出现在这里"),
        ));
    }
    if req.yaml.trim().is_empty() {
        return Err(ContainerError::bad_request("compose 内容不能为空"));
    }

    // 探测缓存说没装就不要再起 compose 子进程。探测失败也是同一个回答。
    if state.docker.get(state.runner.clone()).await.is_none() {
        return Ok(invalid_compose("这台机器没有安装 Docker"));
    }

    let spec = CmdSpec::new("docker")
        .args([
            "compose",
            "-f",
            "-",
            "-p",
            project.as_str(),
            "config",
            "--services",
        ])
        .stdin(req.yaml.into_bytes())
        .timeout(COMPOSE_VALIDATE_TIMEOUT);

    match state.runner.exec(spec).await {
        Ok(out) if out.code == 0 => Ok(Json(json!({
            "valid": true,
            "services": non_empty_lines(&out.stdout),
            "warnings": non_empty_lines(&out.stderr),
        }))),
        Ok(out) => {
            // docker 的 stderr 本来就是写给人看的（行号 + 原因），原样返回。
            // 例外是 daemon 连不上：那句话带宿主 socket 路径，换成与容器接口
            // 一致的文案。只有 stderr 为空时才自己编一句。
            let raw = out.stderr.trim();
            let lower = raw.to_ascii_lowercase();
            let error = if lower.contains("cannot connect to the docker daemon")
                || lower.contains("permission denied while trying to connect")
                || lower.contains("is the docker daemon running")
            {
                "Docker daemon 无法连接".to_string()
            } else if raw.is_empty() {
                format!("docker compose 校验失败（退出码 {}）", out.code)
            } else {
                raw.to_string()
            };
            Ok(invalid_compose(error))
        }
        Err(ToolError::Unavailable(_)) => Ok(invalid_compose("这台机器没有安装 Docker")),
        Err(ToolError::Command { reason, .. }) if reason.contains("超时") => {
            Ok(invalid_compose("docker compose 校验超时（10 秒）"))
        }
        Err(other) => {
            tracing::error!(error = %other, "compose 校验没有跑起来");
            Ok(invalid_compose(
                "docker compose 校验没有跑起来，详情见面板日志",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tower::ServiceExt;
    use zaobot_core::config::test_config;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, CommandRunner, MockRunner, ToolError};

    const VERSION: &str = "Docker version 27.1.1, build abc\n";

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str, runner: Arc<dyn CommandRunner>) -> AppState {
        let cfg = test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db).with_runner(runner)
    }

    fn mock() -> MockRunner {
        MockRunner::new().stub_args("docker", &["--version"], CmdOutput::ok(VERSION))
    }

    fn container_line(name: &str, state: &str, labels: &str) -> String {
        json!({
            "Names": name,
            "Image": "img",
            "State": state,
            "Status": if state == "running" { "Up 3 hours" } else { "Exited (1)" },
            "Ports": "",
            "CreatedAt": "2024-05-01 10:00:00 +0000 UTC",
            "Labels": labels,
        })
        .to_string()
    }

    fn three_containers() -> String {
        format!(
            "{}\n{}\n{}\n",
            container_line("web-1", "running", ""),
            container_line("db-1", "running", ""),
            container_line("worker-1,worker-2", "exited", ""),
        )
    }

    const INSPECT: &str = r#"[{
        "Id": "abc123",
        "Name": "/web-nginx-1",
        "Config": {
            "Image": "nginx:1.25",
            "Env": ["DB_PASSWORD=hunter2", "API_KEY=topsecret", "PATH=/usr/bin"],
            "Cmd": ["nginx", "-g", "daemon off;"]
        },
        "State": {
            "Status": "exited",
            "StartedAt": "2024-05-01T10:00:00Z",
            "RestartCount": 3,
            "ExitCode": 137,
            "Health": {"Status": "unhealthy"}
        },
        "Mounts": [
            {"Type": "volume", "Source": "/var/lib/docker/volumes/data/_data", "Destination": "/data", "RW": true}
        ],
        "NetworkSettings": {
            "Ports": {"80/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}]}
        }
    }]"#;

    const STATS: &str = r#"{"CPUPerc":"0.12%","MemUsage":"1.2MiB / 2GiB","MemPerc":"0.05%","NetIO":"1.2kB / 3.4kB","BlockIO":"0B / 4.5MB","PIDs":"12"}"#;

    // ---------- status ----------

    #[tokio::test]
    async fn status_reports_not_installed_with_a_reason() {
        // 没给 docker 打桩：执行器返回 Unavailable → NotInstalled。
        let st = state("ctr-status-missing", Arc::new(MockRunner::new()));
        let Json(v) = status(State(st), auth(), Query(StatusQuery::default())).await;

        assert_eq!(v["installed"], false);
        assert_eq!(v["daemon"], false);
        assert!(v["version"].is_null());
        let reason = v["reason"].as_str().expect("没装必须给出原因");
        assert!(reason.contains("没找到 docker"), "{reason}");
    }

    #[tokio::test]
    async fn status_reports_installed_version() {
        let st = state("ctr-status-ok", Arc::new(mock()));
        let Json(v) = status(State(st), auth(), Query(StatusQuery::default())).await;

        assert_eq!(v["installed"], true);
        assert_eq!(v["daemon"], true);
        assert_eq!(v["version"], "27.1.1");
        assert!(v["reason"].is_null());
    }

    /// 计数桩：一次探测 = `docker --version` 两次（detect + version），
    /// 没有 refresh 时命中缓存；`?refresh=1` 再跑一轮。
    struct VersionRunner {
        calls: AtomicUsize,
    }

    #[async_trait]
    impl CommandRunner for VersionRunner {
        async fn run(
            &self,
            program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            assert_eq!(program, "docker");
            if args == ["--version"] {
                self.calls.fetch_add(1, Ordering::SeqCst);
                return Ok(CmdOutput::ok(VERSION));
            }
            Err(ToolError::Unavailable("不该有其它命令".into()))
        }
    }

    #[tokio::test]
    async fn status_refresh_reprobes_and_plain_calls_use_the_cache() {
        let runner = Arc::new(VersionRunner {
            calls: AtomicUsize::new(0),
        });
        let st = state("ctr-status-refresh", runner.clone());

        let Json(first) = status(State(st.clone()), auth(), Query(StatusQuery::default())).await;
        assert_eq!(first["version"], "27.1.1");
        assert_eq!(runner.calls.load(Ordering::SeqCst), 2, "一次探测");

        let Json(cached) = status(State(st.clone()), auth(), Query(StatusQuery::default())).await;
        assert_eq!(cached["version"], "27.1.1");
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            2,
            "没有 refresh 不该再启动进程"
        );

        let Json(refreshed) = status(
            State(st),
            auth(),
            Query(StatusQuery {
                refresh: Some("1".into()),
            }),
        )
        .await;
        assert_eq!(refreshed["version"], "27.1.1");
        assert_eq!(
            runner.calls.load(Ordering::SeqCst),
            4,
            "?refresh=1 必须重新探测（第二轮 detect + version）"
        );
    }

    // ---------- 列表 ----------

    #[tokio::test]
    async fn list_defaults_to_all_and_parses_three_containers() {
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(three_containers())));
        let st = state("ctr-list-all", runner.clone());

        let Json(v) = list(State(st), auth(), Query(ListQuery::default()))
            .await
            .unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["name"], "web-1");
        assert_eq!(items[2]["name"], "worker-1", "合名只取第一个");
        assert!(v["df"].is_null(), "没带 df=1 就不查 df");

        let ps = runner
            .specs()
            .into_iter()
            .find(|s| s.args.first().is_some_and(|a| a == "ps"))
            .expect("必须调用 docker ps");
        assert_eq!(ps.args, vec!["ps", "-a", "--format", "{{json .}}"]);
    }

    #[tokio::test]
    async fn list_all_zero_omits_dash_a() {
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(three_containers())));
        let st = state("ctr-list-running", runner.clone());

        let _ = list(
            State(st),
            auth(),
            Query(ListQuery {
                all: Some("0".into()),
                df: None,
            }),
        )
        .await
        .unwrap();

        let ps = runner
            .specs()
            .into_iter()
            .find(|s| s.args.first().is_some_and(|a| a == "ps"))
            .expect("必须调用 docker ps");
        assert_eq!(
            ps.args,
            vec!["ps", "--format", "{{json .}}"],
            "all=0 只看运行中"
        );
    }

    #[tokio::test]
    async fn list_df_is_queried_only_when_requested() {
        let df_line = json!({
            "Type": "Images",
            "TotalCount": "10",
            "Active": "2",
            "Size": "1.2GB",
            "Reclaimable": "500MB (40%)",
        })
        .to_string();
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["ps"], CmdOutput::ok(three_containers()))
                .stub_args("docker", &["system", "df"], CmdOutput::ok(df_line)),
        );
        let st = state("ctr-list-df", runner.clone());

        let has_df_call = || {
            runner
                .calls()
                .iter()
                .any(|c| c.starts_with("docker system df"))
        };

        let Json(plain) = list(State(st.clone()), auth(), Query(ListQuery::default()))
            .await
            .unwrap();
        assert!(plain["df"].is_null());
        assert!(!has_df_call(), "普通轮询不该跑 system df");

        let Json(with_df) = list(
            State(st),
            auth(),
            Query(ListQuery {
                all: None,
                df: Some("1".into()),
            }),
        )
        .await
        .unwrap();
        assert!(has_df_call());
        let entries = with_df["df"]["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["kind"], "Images");
        assert_eq!(entries[0]["reclaimable_bytes"], 500_000_000);
    }

    // ---------- 详情 / 统计 ----------

    #[tokio::test]
    async fn detail_returns_the_docker_inspect_shape_without_env_values() {
        let runner = Arc::new(mock().stub_args("docker", &["inspect"], CmdOutput::ok(INSPECT)));
        let st = state("ctr-detail", runner);
        let Json(v) = detail(State(st), auth(), Path("web-nginx-1".into()))
            .await
            .unwrap();

        let item = &v["item"];
        assert_eq!(item["id"], "abc123");
        assert_eq!(item["name"], "web-nginx-1");
        assert_eq!(item["env_count"], 3);
        assert_eq!(item["restart_count"], 3);
        assert_eq!(item["health"], "unhealthy");
        let body = v.to_string();
        for leaked in ["hunter2", "topsecret", "DB_PASSWORD"] {
            assert!(!body.contains(leaked), "响应泄露了 {leaked}：{body}");
        }
    }

    #[tokio::test]
    async fn invalid_container_name_is_400_and_spawns_nothing() {
        let runner = Arc::new(mock());
        let st = state("ctr-bad-name", runner.clone());
        let err = detail(State(st), auth(), Path("bad name".into()))
            .await
            .unwrap_err();

        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("容器名不合法"), "{}", err.message);
        assert!(
            runner.calls().is_empty(),
            "非法名字不该起任何子进程：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn missing_container_is_404_with_a_hint() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["inspect"],
            CmdOutput::fail(1, "Error response from daemon: No such container: web"),
        ));
        let st = state("ctr-missing", runner);
        let err = detail(State(st), auth(), Path("web".into()))
            .await
            .unwrap_err();

        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert_eq!(err.message, "该容器不存在");
        assert_eq!(err.hint.as_deref(), Some("可能刚刚被删除，刷新列表"));
    }

    #[tokio::test]
    async fn stats_returns_parsed_numbers() {
        let runner = Arc::new(mock().stub_args("docker", &["stats"], CmdOutput::ok(STATS)));
        let st = state("ctr-stats", runner);
        let Json(v) = stats(State(st), auth(), Path("web-1".into()))
            .await
            .unwrap();
        assert_eq!(v["item"]["cpu_percent"], 0.12);
        assert_eq!(v["item"]["pids"], 12);
    }

    // ---------- 日志 ----------

    #[tokio::test]
    async fn logs_tail_is_clamped_to_one_through_two_thousand() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["logs"],
            CmdOutput::ok("2024-05-01T10:00:00Z line one\n"),
        ));
        let st = state("ctr-logs-clamp", runner.clone());

        let _ = logs(
            State(st.clone()),
            auth(),
            Path("web-1".into()),
            Query(LogsQuery { tail: Some(99_999) }),
        )
        .await
        .unwrap();
        let _ = logs(
            State(st),
            auth(),
            Path("web-1".into()),
            Query(LogsQuery { tail: Some(0) }),
        )
        .await
        .unwrap();

        let tails: Vec<String> = runner
            .specs()
            .into_iter()
            .filter(|s| s.args.first().is_some_and(|a| a == "logs"))
            .map(|s| s.args[2].clone())
            .collect();
        assert_eq!(tails, vec!["2000", "1"]);
    }

    #[tokio::test]
    async fn logs_truncation_hint_is_passed_through_verbatim() {
        let raw = "2024-05-01T10:00:00Z line one\n…（输出被截断，原始 900000 字节）";
        let runner = Arc::new(mock().stub_args("docker", &["logs"], CmdOutput::ok(raw)));
        let st = state("ctr-logs-hint", runner);
        let Json(v) = logs(
            State(st),
            auth(),
            Path("web-1".into()),
            Query(LogsQuery::default()),
        )
        .await
        .unwrap();
        assert_eq!(v["text"], raw);
    }

    // ---------- 镜像 / 卷 / 网络 ----------

    #[tokio::test]
    async fn images_returns_typed_rows() {
        let line = json!({
            "ID": "sha256:abcd",
            "Repository": "nginx",
            "Tag": "1.25",
            "Digest": "<none>",
            "CreatedAt": "2024-05-01 10:00:00 +0000 UTC",
            "CreatedSince": "2 weeks ago",
            "Size": "187MB",
        })
        .to_string();
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["image"], CmdOutput::ok(line))
                // 使用关系要查 `docker ps -a`；没有容器时就是空列表。
                .stub_args("docker", &["ps"], CmdOutput::ok("")),
        );
        let st = state("ctr-images", runner);
        let Json(v) = images(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["repository"], "nginx");
        assert_eq!(items[0]["size_bytes"], 187_000_000);
        assert!(items[0]["digest"].is_null(), "<none> 不该露出来");
    }

    #[tokio::test]
    async fn volumes_returns_typed_rows() {
        let line = json!({
            "Name": "data",
            "Driver": "local",
            "Mountpoint": "/var/lib/docker/volumes/data/_data",
            "Scope": "local",
            "Labels": "com.example=1",
        })
        .to_string();
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["volume"], CmdOutput::ok(line))
                .stub_args("docker", &["ps"], CmdOutput::ok("web-1\tdata\tbridge\n")),
        );
        let st = state("ctr-volumes", runner);
        let Json(v) = volumes(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["name"], "data");
        assert_eq!(v["items"][0]["labels"]["com.example"], "1");
        assert_eq!(v["items"][0]["used_by"], json!(["web-1"]));
        assert_eq!(v["items"][0]["used_count"], 1);
        assert_eq!(v["items"][0]["note"], "");
    }

    #[tokio::test]
    async fn networks_returns_typed_rows() {
        let line = json!({
            "ID": "net2",
            "Name": "frontend",
            "Driver": "bridge",
            "Scope": "local",
            "IPv6": "true",
            "Internal": "true",
        })
        .to_string();
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["network"], CmdOutput::ok(line))
                .stub_args("docker", &["ps"], CmdOutput::ok("web-1\t\tfrontend\n")),
        );
        let st = state("ctr-networks", runner);
        let Json(v) = networks(State(st), auth()).await.unwrap();
        assert_eq!(v["items"][0]["name"], "frontend");
        assert_eq!(v["items"][0]["ipv6"], true);
        assert_eq!(v["items"][0]["internal"], true);
        assert_eq!(v["items"][0]["used_by"], json!(["web-1"]));
        assert_eq!(v["items"][0]["used_count"], 1);
        assert_eq!(v["items"][0]["note"], "");
    }

    #[tokio::test]
    async fn volumes_include_usage_notes_and_skip_orphan_names() {
        let volume_rows = concat!(
            r#"{"Name":"data","Driver":"local"}"#,
            "\n",
            r#"{"Name":"logs","Driver":"local"}"#,
            "\n"
        );
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["volume"], CmdOutput::ok(volume_rows))
                .stub_args(
                    "docker",
                    &["ps"],
                    CmdOutput::ok(concat!(
                        "web-1\tdata\tbridge\n",
                        "old-1\tdata,logs\tbridge\n",
                        "orphan\tgone\tbridge\n",
                        "malformed line\n",
                    )),
                ),
        );
        let st = state("ctr-volumes-usage", runner.clone());
        st.db
            .upsert_docker_note("volume", "data", "主数据卷")
            .unwrap();

        let Json(v) = volumes(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "容器侧孤儿名字不能变出第三条：{v}");
        let data = items.iter().find(|i| i["name"] == "data").unwrap();
        assert_eq!(data["used_by"], json!(["old-1", "web-1"]));
        assert_eq!(data["used_count"], 2);
        assert_eq!(data["note"], "主数据卷");

        let logs = items.iter().find(|i| i["name"] == "logs").unwrap();
        assert_eq!(logs["used_by"], json!(["old-1"]));
        assert_eq!(logs["used_count"], 1);
        assert_eq!(logs["note"], "");

        let ps = runner
            .specs()
            .into_iter()
            .find(|s| s.args.first().is_some_and(|a| a == "ps"))
            .expect("使用关系必须查 docker ps -a");
        assert_eq!(
            ps.args,
            vec![
                "ps",
                "-a",
                "--format",
                "{{.Names}}\t{{.Mounts}}\t{{.Networks}}"
            ]
        );
    }

    #[tokio::test]
    async fn networks_include_usage_notes_and_skip_orphan_names() {
        let network_rows = concat!(
            r#"{"ID":"n1","Name":"bridge","Driver":"bridge"}"#,
            "\n",
            r#"{"ID":"n2","Name":"frontend","Driver":"bridge"}"#,
            "\n"
        );
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["network"], CmdOutput::ok(network_rows))
                .stub_args(
                    "docker",
                    &["ps"],
                    CmdOutput::ok(concat!(
                        "web-1\t\tbridge,frontend\n",
                        "old-1\t\tfrontend\n",
                        "orphan\t\tgone\n",
                    )),
                ),
        );
        let st = state("ctr-networks-usage", runner);
        st.db
            .upsert_docker_note("network", "frontend", "入口网络")
            .unwrap();

        let Json(v) = networks(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "容器侧孤儿名字不能变出第三条：{v}");
        let frontend = items.iter().find(|i| i["name"] == "frontend").unwrap();
        assert_eq!(frontend["used_by"], json!(["old-1", "web-1"]));
        assert_eq!(frontend["used_count"], 2);
        assert_eq!(frontend["note"], "入口网络");

        let bridge = items.iter().find(|i| i["name"] == "bridge").unwrap();
        assert_eq!(bridge["used_by"], json!(["web-1"]));
        assert_eq!(bridge["used_count"], 1);
        assert_eq!(bridge["note"], "");
    }

    #[tokio::test]
    async fn put_volume_note_trims_roundtrips_and_audits_length_only() {
        let st = state("ctr-volume-note", Arc::new(mock()));
        let note = "  生产数据卷 abc123  ";
        let Json(v) = put_volume_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("data".into()),
            Json(ObjectNoteReq { note: note.into() }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["name"], "data");
        assert_eq!(v["note"], "生产数据卷 abc123", "首尾空白必须 trim");

        let got = st.db.get_docker_note("volume", "data").unwrap().unwrap();
        assert_eq!(got.note, "生产数据卷 abc123");

        let audit = st.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|a| a.action == "docker_volume_note")
            .expect("必须写审计");
        let detail = row.detail.clone().unwrap_or_default();
        assert!(detail.contains("volume data"), "{detail}");
        assert!(detail.contains("note_len="), "{detail}");
        assert!(!detail.contains("abc123"), "审计不记备注全文：{detail}");
    }

    #[tokio::test]
    async fn put_network_note_roundtrips_and_audits_length_only() {
        let st = state("ctr-network-note", Arc::new(mock()));
        let note = "公网入口口令 abc123";
        let Json(v) = put_network_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("frontend".into()),
            Json(ObjectNoteReq { note: note.into() }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["name"], "frontend");
        assert_eq!(v["note"], note);

        let got = st
            .db
            .get_docker_note("network", "frontend")
            .unwrap()
            .unwrap();
        assert_eq!(got.note, note);

        let audit = st.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|a| a.action == "docker_network_note")
            .expect("必须写审计");
        let detail = row.detail.clone().unwrap_or_default();
        assert!(detail.contains("network frontend"), "{detail}");
        assert!(detail.contains("note_len="), "{detail}");
        assert!(!detail.contains("abc123"), "审计不记备注全文：{detail}");
    }

    #[tokio::test]
    async fn object_note_empty_text_deletes_the_row() {
        let st = state("ctr-object-note-empty", Arc::new(mock()));
        st.db
            .upsert_docker_note("network", "frontend", "旧备注")
            .unwrap();
        let _ = put_network_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("frontend".into()),
            Json(ObjectNoteReq { note: "   ".into() }),
        )
        .await
        .unwrap();
        assert!(
            st.db
                .get_docker_note("network", "frontend")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn object_note_counts_characters_and_rejects_over_limit() {
        let st = state("ctr-object-note-limit", Arc::new(mock()));
        let _ = put_volume_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("data".into()),
            Json(ObjectNoteReq {
                note: "中".repeat(MAX_NOTE_CHARS),
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            st.db
                .get_docker_note("volume", "data")
                .unwrap()
                .unwrap()
                .note
                .chars()
                .count(),
            MAX_NOTE_CHARS
        );

        let err = put_network_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("frontend".into()),
            Json(ObjectNoteReq {
                note: "中".repeat(MAX_NOTE_CHARS + 1),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("200"), "{}", err.message);
        assert!(
            st.db
                .get_docker_note("network", "frontend")
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn object_note_rejects_bad_names_without_doing_anything() {
        let st = state("ctr-object-note-bad-name", Arc::new(mock()));
        let err = put_volume_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("bad name".into()),
            Json(ObjectNoteReq { note: "x".into() }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("卷名不合法"), "{}", err.message);

        let err = put_network_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("-f".into()),
            Json(ObjectNoteReq { note: "x".into() }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("网络名不合法"), "{}", err.message);
        assert!(st.db.list_docker_notes("volume").unwrap().is_empty());
        assert!(st.db.list_docker_notes("network").unwrap().is_empty());
    }

    // ---------- compose 项目 ----------

    #[tokio::test]
    async fn compose_projects_marks_zaobot_owned_and_external_projects() {
        let cfg = test_config("ctr-compose");
        cfg.ensure_dirs().unwrap();
        let managed_dir = cfg.data_dir.join("compose/shop");
        let managed = container_line(
            "shop-web-1",
            "running",
            &format!(
                "com.docker.compose.project=shop,com.docker.compose.service=web,com.docker.compose.project.working_dir={}",
                managed_dir.to_string_lossy()
            ),
        );
        let external = container_line(
            "ext-db-1",
            "running",
            "com.docker.compose.project=ext,com.docker.compose.service=db,com.docker.compose.project.working_dir=/srv/ext",
        );
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["ps"],
            CmdOutput::ok(format!("{managed}\n{external}\n")),
        ));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);
        let Json(v) = projects(State(st), auth()).await.unwrap();

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        let shop = items.iter().find(|p| p["name"] == "shop").unwrap();
        let ext = items.iter().find(|p| p["name"] == "ext").unwrap();
        assert_eq!(shop["managed"], true);
        assert_eq!(shop["container_count"], 1);
        assert!(
            shop["file"]
                .as_str()
                .unwrap()
                .ends_with("/compose/shop/compose.yaml"),
            "{shop}"
        );
        assert_eq!(ext["managed"], false);
        assert_eq!(ext["working_dir"], "/srv/ext");
    }

    /// F2：`compose_down` 之后容器为 0，但面板目录还在——项目必须留在响应里，
    /// 前端才能把它展示成「已停止」并重新启动。
    #[tokio::test]
    async fn compose_projects_keeps_a_stopped_zaobot_project_with_no_containers() {
        let cfg = test_config("ctr-compose-stopped");
        cfg.ensure_dirs().unwrap();
        let project_dir = cfg.data_dir.join("compose/shop");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(project_dir.join("compose.yaml"), "services: {}\n").unwrap();

        let runner = Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);
        let Json(v) = projects(State(st), auth()).await.unwrap();

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "已停止的自管项目不能从清单里消失");
        let shop = &items[0];
        assert_eq!(shop["name"], "shop");
        assert_eq!(shop["managed"], true);
        assert_eq!(shop["container_count"], 0);
        assert_eq!(shop["running_count"], 0);
        assert_eq!(shop["services"].as_array().unwrap().len(), 0);
        assert_eq!(
            shop["file"],
            project_dir.join("compose.yaml").to_str().unwrap()
        );
        assert_eq!(
            shop["file_exists"], true,
            "面板目录里的 compose.yaml 确实存在"
        );
        assert_eq!(shop["file_is_symlink"], false);
    }

    /// 标签来源的外部项目：配置文件的实际状态在列表接口里先 stat 一次。
    /// 缺失 → false/false；多配置文件（file 为 null）保持未检查、字段不出现。
    #[tokio::test]
    async fn compose_projects_stat_config_file_states() {
        let cfg = test_config("ctr-compose-file-state");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("ext-state");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), "services: {}\n").unwrap();

        let line = |name: &str, files: &str| {
            container_line(
                &format!("{name}-web-1"),
                "running",
                &format!(
                    "com.docker.compose.project={name},com.docker.compose.service=web,com.docker.compose.project.working_dir={},com.docker.compose.project.config_files={files}",
                    dir.to_string_lossy()
                ),
            )
        };
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["ps"],
            CmdOutput::ok(format!(
                "{}\n{}\n{}\n",
                line("real", "compose.yaml"),
                line("gone", "gone.yaml"),
                line("multi", "compose.yaml,override.yaml"),
            )),
        ));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);
        let Json(v) = projects(State(st), auth()).await.unwrap();

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        let by_name = |name: &str| items.iter().find(|p| p["name"] == name).unwrap();

        let real = by_name("real");
        assert_eq!(
            real["file"],
            dir.join("compose.yaml").to_str().unwrap(),
            "相对路径按 working_dir 解析"
        );
        assert_eq!(real["file_exists"], true);
        assert_eq!(real["file_is_symlink"], false);

        let gone = by_name("gone");
        assert_eq!(gone["file_exists"], false, "文件已被删除");
        assert_eq!(gone["file_is_symlink"], false);

        let multi = by_name("multi");
        assert!(multi["file"].is_null(), "多文件项目没有可操作路径");
        assert!(
            multi.get("file_exists").is_none(),
            "file: None 时保持未检查，字段不出现：{multi}"
        );
        assert!(multi.get("file_is_symlink").is_none());
    }

    /// 软链叶子：engine 的宿主模式拒绝，接口必须把状态如实带出去。
    #[cfg(unix)]
    #[tokio::test]
    async fn compose_projects_flag_a_symlinked_config_file() {
        let cfg = test_config("ctr-compose-file-symlink");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("linked-state");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("real.yaml");
        std::fs::write(&target, "services: {}\n").unwrap();
        std::os::unix::fs::symlink(&target, dir.join("compose.yaml")).unwrap();

        let line = container_line(
            "link-web-1",
            "running",
            &format!(
                "com.docker.compose.project=link,com.docker.compose.service=web,com.docker.compose.project.working_dir={},com.docker.compose.project.config_files=compose.yaml",
                dir.to_string_lossy()
            ),
        );
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(format!("{line}\n"))));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);
        let Json(v) = projects(State(st), auth()).await.unwrap();

        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["name"], "link");
        assert_eq!(
            items[0]["file_exists"], false,
            "软链按 symlink_metadata 看不是普通文件"
        );
        assert_eq!(items[0]["file_is_symlink"], true);
    }

    // ---------- compose 项目配置（只读） ----------

    fn compose_config_line(name: &str, dir: &std::path::Path, files: &str) -> String {
        container_line(
            &format!("{name}-web-1"),
            "running",
            &format!(
                "com.docker.compose.project={name},com.docker.compose.service=web,com.docker.compose.project.working_dir={},com.docker.compose.project.config_files={files}",
                dir.to_string_lossy()
            ),
        )
    }

    #[tokio::test]
    async fn compose_config_returns_compose_and_env_content() {
        let cfg = test_config("ctr-compose-config");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("ext-config");
        std::fs::create_dir_all(&dir).unwrap();
        let yaml = "services:\n  web:\n    image: nginx\n";
        std::fs::write(dir.join("compose.yaml"), yaml).unwrap();
        std::fs::write(dir.join(".env"), "TOKEN=abc\n").unwrap();

        let line = compose_config_line("demo", &dir, "compose.yaml");
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(format!("{line}\n"))));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);

        let Json(v) = compose_config(State(st), auth(), Path("demo".into()))
            .await
            .unwrap();

        assert_eq!(v["project"], "demo");
        assert_eq!(
            v["compose"]["path"],
            dir.join("compose.yaml").to_str().unwrap()
        );
        assert_eq!(v["compose"]["exists"], true);
        assert_eq!(v["compose"]["is_symlink"], false);
        assert_eq!(v["compose"]["too_large"], false);
        assert_eq!(v["compose"]["content"], yaml);
        assert_eq!(v["env"]["path"], dir.join(".env").to_str().unwrap());
        assert_eq!(v["env"]["exists"], true);
        assert_eq!(v["env"]["is_symlink"], false);
        assert_eq!(v["env"]["too_large"], false);
        assert_eq!(v["env"]["content"], "TOKEN=abc\n");
    }

    #[tokio::test]
    async fn compose_config_missing_files_are_empty_not_errors() {
        let cfg = test_config("ctr-compose-config-missing");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("ext-missing");
        std::fs::create_dir_all(&dir).unwrap();

        let line = compose_config_line("gone", &dir, "compose.yaml");
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(format!("{line}\n"))));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);

        let Json(v) = compose_config(State(st), auth(), Path("gone".into()))
            .await
            .unwrap();

        for key in ["compose", "env"] {
            assert_eq!(v[key]["exists"], false, "{key}");
            assert_eq!(v[key]["is_symlink"], false, "{key}");
            assert_eq!(v[key]["too_large"], false, "{key}");
            assert_eq!(v[key]["content"], "", "{key}");
        }
        assert_eq!(
            v["compose"]["path"],
            dir.join("compose.yaml").to_str().unwrap(),
            "缺失也要返回发现到的路径，界面才知道该修哪个文件"
        );
        assert_eq!(v["env"]["path"], dir.join(".env").to_str().unwrap());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn compose_config_refuses_symlinked_files() {
        let cfg = test_config("ctr-compose-config-symlink");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("ext-link");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("real.yaml"), "services: {}\n").unwrap();
        std::fs::write(dir.join("real.env"), "TOKEN=top-secret\n").unwrap();
        std::os::unix::fs::symlink(dir.join("real.yaml"), dir.join("compose.yaml")).unwrap();
        std::os::unix::fs::symlink(dir.join("real.env"), dir.join(".env")).unwrap();

        let line = compose_config_line("link", &dir, "compose.yaml");
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(format!("{line}\n"))));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);

        let Json(v) = compose_config(State(st), auth(), Path("link".into()))
            .await
            .unwrap();

        for key in ["compose", "env"] {
            assert_eq!(v[key]["is_symlink"], true, "{key}");
            assert_eq!(v[key]["exists"], false, "{key}");
            assert_eq!(v[key]["content"], "", "{key} 的内容不能顺着软链读出来");
            assert_eq!(v[key]["too_large"], false, "{key}");
        }
    }

    #[tokio::test]
    async fn compose_config_oversized_file_is_flagged_not_returned() {
        let cfg = test_config("ctr-compose-config-large");
        cfg.ensure_dirs().unwrap();
        let dir = cfg.data_dir.join("ext-large");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("compose.yaml"), vec![b'x'; MAX_COMPOSE_BYTES + 1]).unwrap();
        std::fs::write(dir.join(".env"), "A=1\n").unwrap();

        let line = compose_config_line("large", &dir, "compose.yaml");
        let runner =
            Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok(format!("{line}\n"))));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner);

        let Json(v) = compose_config(State(st), auth(), Path("large".into()))
            .await
            .unwrap();

        assert_eq!(v["compose"]["exists"], true);
        assert_eq!(v["compose"]["too_large"], true);
        assert_eq!(v["compose"]["content"], "", "超限文件不返回内容");
        assert_eq!(v["env"]["too_large"], false, "上限按文件独立计算");
        assert_eq!(v["env"]["content"], "A=1\n");
    }

    #[tokio::test]
    async fn compose_config_unknown_project_is_404_without_compose_call() {
        let cfg = test_config("ctr-compose-config-404");
        cfg.ensure_dirs().unwrap();
        let runner = Arc::new(mock().stub_args("docker", &["ps"], CmdOutput::ok("")));
        let db = zaobot_core::Db::open_memory().unwrap();
        let st = AppState::for_test(cfg, db).with_runner(runner.clone());

        let err = compose_config(State(st), auth(), Path("nope".into()))
            .await
            .unwrap_err();

        assert_eq!(err.status, StatusCode::NOT_FOUND);
        assert!(err.message.contains("不存在"), "{}", err.message);
        assert!(
            !runner
                .specs()
                .iter()
                .any(|spec| spec.args.first().is_some_and(|arg| arg == "compose")),
            "只读配置不需要起 compose 子进程"
        );
    }

    #[tokio::test]
    async fn compose_config_rejects_invalid_project_name_without_docker() {
        let st = state("ctr-compose-config-bad-name", Arc::new(MockRunner::new()));
        let err = compose_config(State(st), auth(), Path("Bad Name".into()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("项目名不合法"), "{}", err.message);
    }

    // ---------- compose 项目日志 ----------

    fn compose_calls(runner: &MockRunner) -> Vec<Vec<String>> {
        runner
            .specs()
            .into_iter()
            .filter(|spec| spec.args.first().is_some_and(|arg| arg == "compose"))
            .map(|spec| spec.args)
            .collect()
    }

    #[tokio::test]
    async fn compose_logs_clamps_tail_and_uses_fixed_argv() {
        let runner =
            Arc::new(mock().stub_args("docker", &["compose"], CmdOutput::ok("web-1  | ready\n")));
        let st = state("ctr-compose-logs", runner.clone());

        // 缺省 200；低于 20 抬到 20；高于 500 压到 500；区间内原样。
        for (requested, expected) in [
            (None, "200"),
            (Some(1), "20"),
            (Some(999), "500"),
            (Some(120), "120"),
        ] {
            let Json(v) = compose_logs(
                State(st.clone()),
                auth(),
                Path("shop".into()),
                Query(ComposeLogsQuery { tail: requested }),
            )
            .await
            .unwrap();
            assert_eq!(v["project"], "shop");
            assert_eq!(v["text"], "web-1  | ready\n");
            let calls = compose_calls(&runner);
            assert_eq!(
                calls.last().unwrap(),
                &vec![
                    "compose".to_string(),
                    "-p".to_string(),
                    "shop".to_string(),
                    "logs".to_string(),
                    "--no-color".to_string(),
                    "--tail".to_string(),
                    expected.to_string(),
                ]
            );
        }
        assert_eq!(compose_calls(&runner).len(), 4);
    }

    #[tokio::test]
    async fn compose_logs_reports_missing_docker_without_spawning_compose() {
        let runner = Arc::new(MockRunner::new());
        let st = state("ctr-compose-logs-missing", runner.clone());
        let err = compose_logs(
            State(st),
            auth(),
            Path("shop".into()),
            Query(ComposeLogsQuery { tail: None }),
        )
        .await
        .unwrap_err();

        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("没有安装 Docker"), "{}", err.message);
        assert!(compose_calls(&runner).is_empty());
    }

    #[tokio::test]
    async fn compose_logs_maps_daemon_unavailable_to_503() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            ),
        ));
        let st = state("ctr-compose-logs-daemon", runner);
        let err = compose_logs(
            State(st),
            auth(),
            Path("shop".into()),
            Query(ComposeLogsQuery { tail: None }),
        )
        .await
        .unwrap_err();

        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(err.message.contains("无法连接"), "{}", err.message);
    }

    #[tokio::test]
    async fn compose_config_and_logs_require_login() {
        let app = crate::build_router(state(
            "ctr-compose-single-auth",
            Arc::new(MockRunner::new()),
        ));
        for uri in [
            "/api/compose/projects/shop/config",
            "/api/compose/projects/shop/logs",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    // ---------- compose 校验 ----------

    fn validate_req(project: &str, yaml: &str) -> ValidateRequest {
        ValidateRequest {
            project: project.to_string(),
            yaml: yaml.to_string(),
        }
    }

    const YAML: &str = "services:\n  web:\n    image: nginx\n";

    fn compose_spec(runner: &MockRunner) -> zaobot_tools::CmdSpec {
        runner
            .specs()
            .into_iter()
            .find(|spec| spec.args.first().is_some_and(|arg| arg == "compose"))
            .expect("必须调用 docker compose")
    }

    #[tokio::test]
    async fn compose_validate_returns_services_and_sends_yaml_on_stdin() {
        let runner = Arc::new(mock().stub_args("docker", &["compose"], CmdOutput::ok("web\ndb\n")));
        let st = state("ctr-validate-ok", runner.clone());

        let Json(v) = validate(State(st), auth(), Json(validate_req("myapp", YAML)))
            .await
            .unwrap();

        assert_eq!(v["valid"], true);
        assert_eq!(v["services"], json!(["web", "db"]));
        assert_eq!(v["warnings"], json!([]));

        let spec = compose_spec(&runner);
        assert_eq!(
            spec.args,
            vec!["compose", "-f", "-", "-p", "myapp", "config", "--services"]
        );
        assert_eq!(
            spec.stdin.as_deref(),
            Some(YAML.as_bytes()),
            "YAML 必须走 stdin，不进 argv"
        );
        assert_eq!(spec.timeout, Duration::from_secs(10));
        assert_eq!(spec.program, "docker");
    }

    #[tokio::test]
    async fn compose_validate_failure_keeps_docker_stderr_verbatim() {
        let stderr = "services.web.image is required\nline 3: web: image is missing";
        let runner = Arc::new(mock().stub_args("docker", &["compose"], CmdOutput::fail(1, stderr)));
        let st = state("ctr-validate-bad", runner);

        let Json(v) = validate(State(st), auth(), Json(validate_req("myapp", YAML)))
            .await
            .unwrap();

        assert_eq!(v["valid"], false);
        assert_eq!(v["error"], stderr, "stderr 原文对用户最有用");
        assert!(v["services"].is_null(), "失败时没有服务清单");
    }

    #[tokio::test]
    async fn compose_validate_passes_warnings_from_stderr() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["compose"],
            CmdOutput {
                code: 0,
                stdout: "web\n".into(),
                stderr: "WARN[0000] the attribute `version` is obsolete\n".into(),
            },
        ));
        let st = state("ctr-validate-warn", runner);

        let Json(v) = validate(State(st), auth(), Json(validate_req("myapp", YAML)))
            .await
            .unwrap();

        assert_eq!(v["valid"], true);
        assert_eq!(
            v["warnings"],
            json!(["WARN[0000] the attribute `version` is obsolete"])
        );
    }

    #[tokio::test]
    async fn compose_validate_bad_project_is_400_and_spawns_nothing() {
        let runner = Arc::new(MockRunner::new());
        let st = state("ctr-validate-name", runner.clone());

        let err = validate(State(st), auth(), Json(validate_req("My App", YAML)))
            .await
            .unwrap_err();

        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("项目名不合法"), "{}", err.message);
        assert!(
            runner.calls().is_empty(),
            "非法项目名不该起任何子进程：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn compose_validate_rejects_oversized_yaml_with_413() {
        let runner = Arc::new(mock());
        let st = state("ctr-validate-big", runner);
        let huge = "x".repeat(MAX_COMPOSE_BYTES + 1);

        let err = validate(State(st), auth(), Json(validate_req("myapp", &huge)))
            .await
            .unwrap_err();

        assert_eq!(err.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(err.message.contains("256 KB"), "{}", err.message);
    }

    #[tokio::test]
    async fn compose_validate_reports_daemon_unavailable_with_a_short_message() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["compose"],
            CmdOutput::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            ),
        ));
        let st = state("ctr-validate-daemon", runner);

        let Json(v) = validate(State(st), auth(), Json(validate_req("myapp", YAML)))
            .await
            .unwrap();

        assert_eq!(v["valid"], false);
        assert_eq!(v["error"], "Docker daemon 无法连接");
        assert!(
            !v["error"]
                .as_str()
                .unwrap()
                .contains("/var/run/docker.sock"),
            "socket 路径不该进响应体"
        );
    }

    #[tokio::test]
    async fn compose_validate_empty_yaml_is_400() {
        let st = state("ctr-validate-empty", Arc::new(mock()));
        let err = validate(State(st), auth(), Json(validate_req("myapp", " \n")))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.message, "compose 内容不能为空");
    }

    #[tokio::test]
    async fn compose_validate_reports_missing_docker() {
        // 没给 docker 打桩：探测返回 Unavailable。
        let st = state("ctr-validate-missing", Arc::new(MockRunner::new()));
        let Json(v) = validate(State(st), auth(), Json(validate_req("myapp", YAML)))
            .await
            .unwrap();

        assert_eq!(v["valid"], false);
        assert_eq!(v["error"], "这台机器没有安装 Docker");
    }

    #[tokio::test]
    async fn compose_validate_requires_login() {
        let app = crate::build_router(state("ctr-validate-auth", Arc::new(MockRunner::new())));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/compose/validate")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"project":"myapp","yaml":"services: {}"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // ---------- B-03：镜像备注 / 使用关系 / Docker 设置 ----------

    const IMAGE_ID: &str =
        "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn image_line(id: &str, repo: &str, tag: &str) -> String {
        json!({
            "ID": id,
            "Repository": repo,
            "Tag": tag,
            "Digest": "<none>",
            "CreatedAt": "2024-05-01 10:00:00 +0000 UTC",
            "CreatedSince": "2 weeks ago",
            "Size": "187MB",
        })
        .to_string()
    }

    #[tokio::test]
    async fn images_include_usage_note_keep_and_cleanable() {
        let runner = Arc::new(
            mock()
                .stub_args("docker", &["image"], CmdOutput::ok(
                    format!(
                        "{}\n{}\n",
                        image_line(IMAGE_ID, "nginx", "1.25"),
                        image_line("sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff", "redis", "7"),
                    ),
                ))
                .stub_args(
                    "docker",
                    &["ps"],
                    CmdOutput::ok(format!(
                        "{}\n",
                        container_line("web-1", "running", "")
                            .replace("\"Image\":\"img\"", "\"Image\":\"nginx:1.25\"")
                    )),
                ),
        );
        let st = state("ctr-images-usage", runner);
        st.db
            .upsert_image_note(IMAGE_ID, "base image", true)
            .unwrap();

        let Json(v) = images(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        let nginx = items.iter().find(|i| i["repository"] == "nginx").unwrap();
        assert_eq!(nginx["used_by"], json!(["web-1"]));
        assert_eq!(nginx["used_count"], 1);
        assert_eq!(nginx["note"], "base image");
        assert_eq!(nginx["keep"], true);
        assert_eq!(nginx["cleanable"], false, "被引用且 keep 不可清理");

        let redis = items.iter().find(|i| i["repository"] == "redis").unwrap();
        assert_eq!(redis["used_by"], json!([]));
        assert_eq!(redis["used_count"], 0);
        assert_eq!(redis["note"], "");
        assert_eq!(redis["keep"], false);
        assert_eq!(redis["cleanable"], true);
    }

    #[tokio::test]
    async fn images_count_containers_by_short_id_and_shared_image_id() {
        let short = &IMAGE_ID[7..19];
        let runner = Arc::new(
            mock()
                .stub_args(
                    "docker",
                    &["image"],
                    CmdOutput::ok(format!(
                        "{}\n{}\n",
                        image_line(IMAGE_ID, "nginx", "1.25"),
                        image_line(IMAGE_ID, "nginx", "latest"),
                    )),
                )
                .stub_args(
                    "docker",
                    &["ps"],
                    CmdOutput::ok(format!(
                        "{}\n",
                        container_line("web-1", "running", "")
                            .replace("\"Image\":\"img\"", &format!("\"Image\":\"{short}\""))
                    )),
                ),
        );
        let st = state("ctr-images-short-id", runner);
        let Json(v) = images(State(st), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        for item in items {
            assert_eq!(item["used_count"], 1, "同 ID 的两个 tag 行都算被占用");
            assert_eq!(item["cleanable"], false);
        }
    }

    #[tokio::test]
    async fn put_image_note_roundtrips_and_audits_without_full_text() {
        let st = state("ctr-note-put", Arc::new(mock()));
        let note = "生产用镜像，含口令 abc123";
        let Json(v) = put_image_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path(IMAGE_ID.into()),
            Json(NoteReq {
                note: note.into(),
                keep: true,
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["keep"], true);

        let got = st.db.get_image_note(IMAGE_ID).unwrap().unwrap();
        assert_eq!(got.note, note);
        assert!(got.keep);

        let audit = st.db.recent_audit(10).unwrap();
        let row = audit
            .iter()
            .find(|a| a.action == "docker_image_note")
            .expect("必须写审计");
        let detail = row.detail.clone().unwrap_or_default();
        assert!(detail.contains(IMAGE_ID), "{detail}");
        assert!(detail.contains("keep=1"), "{detail}");
        assert!(detail.contains("note_len="), "{detail}");
        assert!(!detail.contains("abc123"), "审计不记备注全文：{detail}");
    }

    #[tokio::test]
    async fn put_image_note_counts_characters_not_bytes() {
        let st = state("ctr-note-chars", Arc::new(mock()));
        let note = "中".repeat(MAX_NOTE_CHARS);
        let _ = put_image_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path(IMAGE_ID.into()),
            Json(NoteReq { note, keep: false }),
        )
        .await
        .unwrap();
        assert_eq!(
            st.db
                .get_image_note(IMAGE_ID)
                .unwrap()
                .unwrap()
                .note
                .chars()
                .count(),
            MAX_NOTE_CHARS
        );
    }

    #[tokio::test]
    async fn put_image_note_rejects_over_two_hundred_chars() {
        let st = state("ctr-note-long", Arc::new(mock()));
        let err = put_image_note(
            State(st.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path(IMAGE_ID.into()),
            Json(NoteReq {
                note: "中".repeat(MAX_NOTE_CHARS + 1),
                keep: false,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert!(err.message.contains("200"), "{}", err.message);
        assert!(st.db.get_image_note(IMAGE_ID).unwrap().is_none());
    }

    #[tokio::test]
    async fn put_image_note_rejects_bad_id_without_doing_anything() {
        let st = state("ctr-note-bad-id", Arc::new(mock()));
        let err = put_image_note(
            State(st),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("not-an-id".into()),
            Json(NoteReq::default()),
        )
        .await
        .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn docker_settings_are_read_only_and_list_unsupported() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["info"],
            CmdOutput::ok(
                r#"{"ServerVersion":"27.3.1","Driver":"overlay2","LoggingDriver":"json-file","CgroupDriver":"systemd"}"#,
            ),
        ));
        let st = state("ctr-docker-settings", runner);
        let compose_root = st
            .cfg
            .data_dir
            .join("compose")
            .to_string_lossy()
            .to_string();
        let Json(v) = settings(State(st), auth()).await.unwrap();
        assert_eq!(v["version"], "27.3.1");
        assert_eq!(v["storage_driver"], "overlay2");
        assert_eq!(v["logging_driver"], "json-file");
        assert_eq!(v["cgroup_driver"], "systemd");
        assert_eq!(v["compose_root"], compose_root);
        assert_eq!(v["writable"], false);
        assert_eq!(
            v["unsupported"],
            json!(["registry-mirrors", "log-driver", "ipv6"])
        );
        assert!(v["registry_mirrors"].is_array());
    }

    #[tokio::test]
    async fn docker_settings_reports_missing_docker_as_400() {
        let st = state("ctr-docker-settings-missing", Arc::new(MockRunner::new()));
        let err = settings(State(st), auth()).await.unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn image_note_and_settings_routes_require_login() {
        let app = crate::build_router(state("ctr-b03-auth", Arc::new(MockRunner::new())));
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/images/{IMAGE_ID}/note"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"note":"x","keep":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        for uri in ["/api/volumes/data/note", "/api/networks/frontend/note"] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("PUT")
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"note":"x"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
        let resp = app
            .oneshot(
                Request::builder()
                    .uri("/api/docker/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    // ---------- 错误映射 ----------

    #[tokio::test]
    async fn not_installed_maps_to_400() {
        let st = state("ctr-err-missing", Arc::new(MockRunner::new()));
        let err = list(State(st), auth(), Query(ListQuery::default()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::BAD_REQUEST);
        assert_eq!(err.message, "这台机器没有安装 Docker");
        assert_eq!(err.hint.as_deref(), Some("环境页可以查看安装状态"));
    }

    #[tokio::test]
    async fn daemon_unavailable_maps_to_503() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["ps"],
            CmdOutput::fail(
                1,
                "Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?",
            ),
        ));
        let st = state("ctr-err-daemon", runner);
        let err = list(State(st), auth(), Query(ListQuery::default()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(err.message, "Docker daemon 无法连接");
        assert_eq!(
            err.hint.as_deref(),
            Some("检查 docker 服务与面板进程的 docker 组权限")
        );
    }

    struct TimeoutRunner;

    #[async_trait]
    impl CommandRunner for TimeoutRunner {
        async fn run(
            &self,
            _program: &str,
            args: &[String],
            _timeout: Duration,
        ) -> zaobot_tools::error::ToolResult<CmdOutput> {
            if args == ["--version"] {
                return Ok(CmdOutput::ok(VERSION));
            }
            Err(ToolError::Command {
                program: "docker".into(),
                reason: "超时（10s）".into(),
            })
        }
    }

    #[tokio::test]
    async fn timeout_maps_to_504() {
        let st = state("ctr-err-timeout", Arc::new(TimeoutRunner));
        let err = list(State(st), auth(), Query(ListQuery::default()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(err.message, "Docker 响应超时");
        assert!(err.hint.is_none());
    }

    #[tokio::test]
    async fn other_failures_map_to_500_without_leaking_stderr() {
        let runner = Arc::new(mock().stub_args(
            "docker",
            &["ps"],
            CmdOutput::fail(2, "something odd happened at /var/lib/docker"),
        ));
        let st = state("ctr-err-other", runner);
        let err = list(State(st), auth(), Query(ListQuery::default()))
            .await
            .unwrap_err();
        assert_eq!(err.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(err.message, "内部错误");
        assert_eq!(err.hint.as_deref(), Some("详情已记入面板日志"));
        assert!(
            !err.message.contains("/var/lib/docker"),
            "原始 stderr 不该进响应体"
        );
    }

    // ---------- 路由 ----------

    #[tokio::test]
    async fn container_routes_require_login() {
        let app = crate::build_router(state("ctr-auth", Arc::new(MockRunner::new())));
        for uri in [
            "/api/containers/status",
            "/api/containers",
            "/api/containers/web",
            "/api/images",
            "/api/compose/projects",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    /// 只读：`POST /api/containers` 必须是 405，而不是某个隐藏的写端点。
    #[tokio::test]
    async fn post_containers_is_method_not_allowed() {
        let app = crate::build_router(state("ctr-405", Arc::new(MockRunner::new())));
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/containers")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
}
