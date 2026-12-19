//! 证书库接口（M16-03）。
//!
//! 三类证书同一个清单：`upload`（文件在 `<data_dir>/certs/<id>/`）、
//! `path`（宿主已有文件，只记引用）、`acme`（M16-04 写入，同样只记引用）。
//!
//! 两条纪律：
//!
//! 1. **私钥永远不出现在响应体与日志里**——上传只回指纹，文件读进内存后
//!    直接落盘，不 `Debug`、不 `tracing`。
//! 2. `path` / `acme` 的文件一个字节都不动：删除只删记录。
//!
//! `in_use_by` 每次请求扫一遍 `sites-available/*.conf` 的 zaobot-meta：
//! 站点数 × 一次 KB 级读取，比维护一份可能在 `site_apply` 之外失效的索引便宜。

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use zaobot_core::cert;
use zaobot_core::db::CertificateRow;

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::routes_playbook::{
    ReauthProof, RunRequest, await_done, find_playbook, run_view, start_run,
};
use crate::state::AppState;

const DAY_SECS: i64 = 86_400;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UploadReq {
    /// 用户给的名字；缺省用证书主域名。
    #[serde(default)]
    pub name: Option<String>,
    pub cert_pem: String,
    pub key_pem: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathReq {
    #[serde(default)]
    pub name: Option<String>,
    pub cert_path: String,
    pub key_path: String,
}

// ---------------- 路由 ----------------

pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let rows = state.db.list_certificates()?;
    let usage = usage_index(&state);
    let now = now();
    let items: Vec<Value> = rows.iter().map(|r| item_json(r, &usage, now)).collect();
    Ok(Json(json!({ "items": items })))
}

pub async fn upload(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<UploadReq>,
) -> ApiResult<Json<Value>> {
    let cert_pem = req.cert_pem.trim();
    let key_pem = req.key_pem.trim();
    if cert_pem.is_empty() {
        return Err(ApiError::BadRequest("cert_pem 不能为空".into()));
    }
    if key_pem.is_empty() {
        return Err(ApiError::BadRequest("key_pem 不能为空".into()));
    }

    let tmp = temp_dir(&state);
    let info = cert::inspect_cert_in(cert_pem, &tmp).map_err(cert_error)?;
    let matches = cert::inspect_key_pem_matches_in(&info, key_pem, &tmp).map_err(cert_error)?;
    if !matches {
        return Err(ApiError::BadRequest(
            "私钥与证书不匹配（不是同一对）".into(),
        ));
    }
    let warnings = chain_warnings(cert_pem, &tmp);

    let id = new_id();
    let dir = certs_root(&state).join(&id);
    let cert_path = dir.join("fullchain.pem");
    let key_path = dir.join("privkey.pem");
    if let Err(e) =
        write_secret_file(&cert_path, cert_pem).and_then(|()| write_secret_file(&key_path, key_pem))
    {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }

    let row = CertificateRow {
        id: id.clone(),
        name: cert_name(req.name.as_deref(), &info.domain),
        domain: info.domain.clone(),
        source: "upload".into(),
        cert_path: cert_path.to_string_lossy().to_string(),
        key_path: key_path.to_string_lossy().to_string(),
        not_after: info.not_after,
        fingerprint: info.fingerprint.clone(),
        created_at: now(),
    };
    if let Err(e) = state.db.insert_certificate(&row) {
        // 入库失败时别留下一个没人引用的目录。
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e.into());
    }
    audit(&state, &who, &ip, "cert_upload", &row);

    let usage = usage_index(&state);
    Ok(Json(json!({
        "item": item_json(&row, &usage, now()),
        "warnings": warnings,
    })))
}

pub async fn add_path(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<PathReq>,
) -> ApiResult<Json<Value>> {
    let cert_path = req.cert_path.trim();
    let key_path = req.key_path.trim();
    if cert_path.is_empty() || key_path.is_empty() {
        return Err(ApiError::BadRequest(
            "cert_path 与 key_path 都不能为空".into(),
        ));
    }

    let cert_pem = std::fs::read_to_string(cert_path).map_err(|e| {
        ApiError::BadRequest(format!(
            "证书文件不存在或不可读：{cert_path}（{e}；面板以 root 运行，请确认路径与权限）"
        ))
    })?;
    let key_pem = std::fs::read_to_string(key_path).map_err(|e| {
        ApiError::BadRequest(format!(
            "私钥文件不存在或不可读：{key_path}（{e}；面板以 root 运行，请确认路径与权限）"
        ))
    })?;

    let tmp = temp_dir(&state);
    let info = cert::inspect_cert_in(&cert_pem, &tmp).map_err(cert_error)?;
    let matches = cert::inspect_key_pem_matches_in(&info, &key_pem, &tmp).map_err(cert_error)?;
    if !matches {
        return Err(ApiError::BadRequest(
            "私钥与证书不匹配（不是同一对）".into(),
        ));
    }
    let warnings = chain_warnings(&cert_pem, &tmp);

    let row = CertificateRow {
        id: new_id(),
        name: cert_name(req.name.as_deref(), &info.domain),
        domain: info.domain.clone(),
        source: "path".into(),
        cert_path: cert_path.to_string(),
        key_path: key_path.to_string(),
        not_after: info.not_after,
        fingerprint: info.fingerprint.clone(),
        created_at: now(),
    };
    state.db.insert_certificate(&row)?;
    audit(&state, &who, &ip, "cert_path", &row);

    let usage = usage_index(&state);
    Ok(Json(json!({
        "item": item_json(&row, &usage, now()),
        "warnings": warnings,
    })))
}

pub async fn verify(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let row = get_row(&state, &id)?;
    let pem = std::fs::read_to_string(&row.cert_path).map_err(|e| {
        ApiError::BadRequest(format!("证书文件不存在或不可读：{}（{e}）", row.cert_path))
    })?;
    let tmp = temp_dir(&state);
    let info = cert::inspect_cert_in(&pem, &tmp).map_err(cert_error)?;
    state
        .db
        .update_certificate_meta(&id, info.not_after, &info.fingerprint)?;

    let row = get_row(&state, &id)?;
    let usage = usage_index(&state);
    Ok(Json(json!({ "item": item_json(&row, &usage, now()) })))
}

pub async fn delete(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    AxumPath(id): AxumPath<String>,
) -> ApiResult<Json<Value>> {
    let row = get_row(&state, &id)?;
    let usage = usage_index(&state);
    let in_use_by = referenced_by(&row, &usage);

    if !state.db.delete_certificate(&id)? {
        return Err(ApiError::NotFound(format!("证书 {id}")));
    }

    // 只引用类的证书（path / acme）绝不动宿主文件。
    if row.source == "upload" {
        let dir = certs_root(&state).join(&row.id);
        if dir.exists()
            && let Err(e) = std::fs::remove_dir_all(&dir)
        {
            tracing::warn!(dir = %dir.display(), error = %e, "删除上传证书的目录失败，记录已删");
        }
    }

    audit(&state, &who, &ip, "cert_delete", &row);
    Ok(Json(json!({ "ok": true, "in_use_by": in_use_by })))
}

// ---------------- ACME（M16-04） ----------------

/// certbot 的证书落点。面板只读这里的文件，不复制、不改写。
const LETSENCRYPT_LIVE: &str = "/etc/letsencrypt/live";

/// `POST /api/certs/acme` 的请求体。**不 derive Debug**：`password` 不能进日志。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcmeReq {
    pub domain: String,
    /// 可空：不给邮箱也能签，但到期提醒收不到。
    #[serde(default)]
    pub email: Option<String>,
    /// 映射到 certbot `--staging`，不消耗生产限额。
    #[serde(default)]
    pub staging: bool,
    /// 覆盖 ACME 目录（Pebble 沙箱用）；生产留空。
    #[serde(default)]
    pub server: Option<String>,
    /// certbot 的信任锚，以 `REQUESTS_CA_BUNDLE` 传入；生产留空。
    #[serde(default)]
    pub ca_bundle: Option<String>,
    /// 覆盖 certbot 的 `--config-dir`。给了它，live 根就是
    /// `<config_dir>/live`（沙箱冒烟用）；生产留空时仍是 `/etc/letsencrypt`。
    /// work/logs 目录由动作层派生为 `<config_dir>/work|logs`。
    #[serde(default)]
    pub config_dir: Option<String>,
    /// 当前账户密码（cert_issue 需要再认证）。不打印。
    #[serde(default)]
    pub password: Option<String>,
}

/// `POST /api/certs/{id}/renew` 的请求体。空体等价于没带密码 →
/// 400 `reauth_required`（旧客户端必须刷新页面才能续期）。
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct RenewReq {
    #[serde(default)]
    pub password: Option<String>,
}

/// `POST /api/certs/acme`：为一个**面板管理的站点**签发证书。
///
/// 域名必须是 `sites-available/*.conf` 里某份 zaobot-meta 的主域名或别名。
/// 这是本接口的硬边界：面板不替任意域名向 CA 发请求，也不给外部配置签发。
pub async fn acme(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<AcmeReq>,
) -> ApiResult<Json<Value>> {
    acme_at(&state, &who, &ip, req).await
}

/// 真正的编排。`live_root` 由 `config_dir` 决定：给了就是
/// `<config_dir>/live`（沙箱），不给就是系统的 `/etc/letsencrypt/live`。
async fn acme_at(
    state: &AppState,
    who: &zaobot_core::model::Identity,
    ip: &str,
    req: AcmeReq,
) -> ApiResult<Json<Value>> {
    let domain = req.domain.trim().to_ascii_lowercase();
    if !zaobot_sites::validate::valid_domain(&domain) {
        return Err(ApiError::BadRequest(format!(
            "域名不合法：{}",
            req.domain.trim()
        )));
    }

    let config_dir = req
        .config_dir
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    if let Some(dir) = config_dir
        && !Path::new(dir).is_absolute()
    {
        return Err(ApiError::BadRequest(format!(
            "config_dir 必须是绝对路径：{dir}"
        )));
    }
    let live_root = match config_dir {
        Some(dir) => Path::new(dir).join("live"),
        None => PathBuf::from(LETSENCRYPT_LIVE),
    };

    let avail = state.cfg.data_dir.join("nginx").join("sites-available");
    let (site_root, text) = find_managed_site(&avail, &domain)?;

    // 历史站点（M7 时期建的）没有这个 location。签发会 404，提前说清楚，
    // 不让 certbot 在 80 端口上白等一轮再报一句难懂的验证失败。
    if !text.contains("/.well-known/acme-challenge/") {
        return Err(ApiError::BadRequest(
            "站点还没有为 ACME 预留验证路径，请先在该站点上启用 HTTPS（会自动加）".into(),
        ));
    }

    // webroot 与生成器的 ACME location 必须是同一个目录：`-w` 决定 certbot
    // 把验证文件写到哪里，location 的 `root` 决定 nginx 从哪里读。静态站也用
    // `<site_root>/acme`——生成器给所有站点写了同一个 location，用站点根目录
    // 反而会 404。
    let webroot = site_root.join("acme").to_string_lossy().to_string();

    let pb = find_playbook(state, "cert_issue")?;
    // 证书专用入口必须接入 step-up（scope = playbook.run:cert_issue），
    // 否则 /certs/acme 会成为绕过 /playbooks/cert_issue/run 的通道。
    crate::auth::require_reauth(
        state,
        who,
        ip,
        req.password.as_deref(),
        "playbook.run:cert_issue",
    )
    .await?;
    let mut params = BTreeMap::from([
        ("domain".to_string(), domain.clone()),
        ("webroot".to_string(), webroot.clone()),
        ("staging".to_string(), req.staging.to_string()),
    ]);
    if let Some(email) = req
        .email
        .as_deref()
        .map(str::trim)
        .filter(|e| !e.is_empty())
    {
        params.insert("email".to_string(), email.to_string());
    }
    // 沙箱参数原样透传；空值不传，让剧本用默认（生产行为不变）。
    for (key, value) in [
        ("server", req.server.as_deref()),
        ("ca_bundle", req.ca_bundle.as_deref()),
        ("config_dir", config_dir),
    ] {
        if let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) {
            params.insert(key.to_string(), value.to_string());
        }
    }
    let started = start_run(
        state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip,
            trigger: "cert_acme",
            reauth: ReauthProof::Verified,
        },
    )?;
    let record = await_done(state, started).await?;
    if record.status != "ok" {
        return Err(ApiError::BadRequest(format!(
            "证书签发失败：{}",
            failed_step(&record)
        )));
    }

    // certbot 把 live/<domain>/ 写成软链；fullchain 与 privkey 都必须存在。
    let live = live_root.join(&domain);
    let cert_path = live.join("fullchain.pem");
    let key_path = live.join("privkey.pem");
    let cert_pem = std::fs::read_to_string(&cert_path).map_err(|e| {
        ApiError::BadRequest(format!(
            "certbot 报告成功，但读不到证书 {}（{e}）",
            cert_path.display()
        ))
    })?;
    if !key_path.is_file() {
        return Err(ApiError::BadRequest(format!(
            "certbot 报告成功，但找不到私钥 {}",
            key_path.display()
        )));
    }
    let info = cert::inspect_cert_in(&cert_pem, &temp_dir(state)).map_err(cert_error)?;

    let row = CertificateRow {
        id: new_id(),
        // 名字用请求的域名（certbot 的 live 目录名），domain 用证书里真实的
        // 主域名；正常两者一致，多 SAN 时以证书为准。
        name: domain.clone(),
        domain: info.domain.clone(),
        source: "acme".into(),
        cert_path: cert_path.to_string_lossy().to_string(),
        key_path: key_path.to_string_lossy().to_string(),
        not_after: info.not_after,
        fingerprint: info.fingerprint.clone(),
        created_at: now(),
    };
    state.db.insert_certificate(&row)?;
    audit(state, who, ip, "cert_acme", &row);

    let usage = usage_index(state);
    Ok(Json(json!({
        "item": item_json(&row, &usage, now()),
        "run": run_view(&record),
    })))
}

/// `POST /api/certs/{id}/renew`：只允许面板签发的证书。
///
/// 续期交给 certbot 自己的 timer；这里是「现在续期」的显式入口。
pub async fn renew(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    AxumPath(id): AxumPath<String>,
    body: axum::body::Bytes,
) -> ApiResult<Json<Value>> {
    // 空体：旧客户端不带密码；解析为 None 后由 require_reauth 返回 400。
    let req: RenewReq = if body.is_empty() {
        RenewReq::default()
    } else {
        serde_json::from_slice(&body).unwrap_or_default()
    };
    let row = get_row(&state, &id)?;
    if row.source != "acme" {
        return Err(ApiError::BadRequest(
            "该证书不是面板签发的，无法在这里续期".into(),
        ));
    }

    let pb = find_playbook(&state, "cert_renew")?;
    crate::auth::require_reauth(
        &state,
        &who,
        &ip,
        req.password.as_deref(),
        "playbook.run:cert_renew",
    )
    .await?;
    let params = BTreeMap::from([
        ("cert_name".to_string(), row.domain.clone()),
        // 点「现在续期」就是要真续；cert_renew 剧本的 check_only 默认值
        // 是给手工执行页用的保守默认。
        ("check_only".to_string(), "false".to_string()),
    ]);
    let started = start_run(
        &state,
        RunRequest {
            bot_id: None,
            pb: &pb,
            params,
            dry: false,
            username: &who.username,
            ip: &ip,
            trigger: "cert_renew",
            reauth: ReauthProof::Verified,
        },
    )?;
    let record = await_done(&state, started).await?;
    if record.status != "ok" {
        return Err(ApiError::BadRequest(format!(
            "证书续期失败：{}",
            failed_step(&record)
        )));
    }

    audit(&state, &who, &ip, "cert_renew", &row);
    Ok(Json(json!({ "run": run_view(&record) })))
}

/// 在 `sites-available/*.conf` 里找一份 zaobot-meta 含该域名的配置。
///
/// 返回 `<site_root>`（`sites-available` 的父目录）与配置全文。找不到就是
/// 「不是面板管理的站点」——外部配置、坏 meta、目录不存在都归这一类，
/// 不向调用方区分（那只会泄露磁盘状态）。
fn find_managed_site(avail: &Path, domain: &str) -> ApiResult<(PathBuf, String)> {
    let not_managed = || ApiError::BadRequest("该域名不是面板管理的站点".into());
    let rd = std::fs::read_dir(avail).map_err(|_| not_managed())?;
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .collect();
    entries.sort();
    for path in entries {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Some(spec)) = zaobot_sites::spec::parse_meta(&text) else {
            continue;
        };
        if spec
            .server_names()
            .iter()
            .any(|n| n.eq_ignore_ascii_case(domain))
        {
            let site_root = avail.parent().unwrap_or(avail).to_path_buf();
            return Ok((site_root, text));
        }
    }
    Err(not_managed())
}

/// 从执行报告里取第一条失败步骤，给 400 的文案用。
fn failed_step(record: &zaobot_core::model::RunRecord) -> String {
    let steps: Vec<Value> = serde_json::from_str(&record.report).unwrap_or_default();
    for step in &steps {
        if step["status"] == "failed" {
            let id = step["id"].as_str().unwrap_or("-");
            let msg = step["error"]
                .as_str()
                .or_else(|| step["text"].as_str())
                .unwrap_or("未知错误");
            return format!("{id}：{msg}");
        }
    }
    "未知错误（查看执行报告）".into()
}

// ---------------- 内部 ----------------

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn certs_root(state: &AppState) -> PathBuf {
    state.cfg.data_dir.join("certs")
}

fn temp_dir(state: &AppState) -> PathBuf {
    certs_root(state).join(".tmp")
}

fn new_id() -> String {
    format!("c_{}", &zaobot_core::auth::generate_token()[..12])
}

fn cert_name(raw: Option<&str>, domain: &str) -> String {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(domain)
        .to_string()
}

fn get_row(state: &AppState, id: &str) -> ApiResult<CertificateRow> {
    state
        .db
        .get_certificate(id)?
        .ok_or_else(|| ApiError::NotFound(format!("证书 {id}")))
}

fn cert_error(e: String) -> ApiError {
    // openssl 缺失 / 临时目录不可写是服务端问题；PEM 本身坏了才是 400。
    if e.starts_with("无法执行 openssl")
        || e.starts_with("创建临时目录")
        || e.starts_with("写临时文件")
    {
        ApiError::Internal(e)
    } else {
        ApiError::BadRequest(e)
    }
}

fn chain_warnings(pem: &str, tmp: &Path) -> Vec<String> {
    match cert::verify_chain_in(pem, tmp) {
        Some(line) => vec![format!("证书链无法验证：{line}")],
        None => Vec::new(),
    }
}

fn audit(
    state: &AppState,
    who: &zaobot_core::model::Identity,
    ip: &str,
    action: &str,
    row: &CertificateRow,
) {
    if let Err(e) = state.db.audit(
        Some(who.user_id),
        Some(&who.username),
        Some(ip),
        action,
        Some(&format!(
            "id={} source={} domain={}",
            row.id, row.source, row.domain
        )),
    ) {
        tracing::warn!(error = %e, "写证书审计失败");
    }
}

/// 0600 写文件，父目录 0700。私钥用同一个函数——权限错误比内容泄露便宜。
fn write_secret_file(path: &Path, contents: &str) -> ApiResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ApiError::Internal(format!("建目录 {} 失败：{e}", parent.display())))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .map_err(|e| ApiError::Internal(format!("写 {} 失败：{e}", path.display())))?;
    f.write_all(contents.as_bytes())
        .map_err(|e| ApiError::Internal(format!("写 {} 失败：{e}", path.display())))?;
    Ok(())
}

/// 证书是否可用：两个文件都还在。文件没了不删记录，前端看 `missing` 显示
/// 「证书文件不存在」/「私钥文件不存在」。
fn missing_files(row: &CertificateRow) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if !Path::new(&row.cert_path).is_file() {
        missing.push("cert");
    }
    if !Path::new(&row.key_path).is_file() {
        missing.push("key");
    }
    missing
}

fn item_json(row: &CertificateRow, usage: &BTreeMap<String, Vec<String>>, now: i64) -> Value {
    let missing = missing_files(row);
    json!({
        "id": row.id,
        "name": row.name,
        "domain": row.domain,
        "source": row.source,
        "cert_path": row.cert_path,
        "key_path": row.key_path,
        "not_after": row.not_after,
        "days_left": (row.not_after - now) / DAY_SECS,
        "fingerprint": row.fingerprint,
        "usable": missing.is_empty(),
        "missing": missing,
        "in_use_by": referenced_by(row, usage),
    })
}

/// 扫 `sites-available/*.conf` 的 zaobot-meta，建立 `文件路径 → 域名` 的映射。
///
/// 成本：站点数 × 一次 KB 级文件读取。站点通常几十个，且证书操作不是高频；
/// 不缓存——`site_apply`、导入、用户手改文件都会让缓存失效，维护失效点比
/// 每次多读几个小文件更贵。
fn usage_index(state: &AppState) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let avail = state.cfg.data_dir.join("nginx").join("sites-available");
    let Ok(rd) = std::fs::read_dir(&avail) else {
        return map;
    };
    let mut entries: Vec<PathBuf> = rd
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("conf"))
        .collect();
    entries.sort();
    for path in entries {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Some(spec)) = zaobot_sites::spec::parse_meta(&text) else {
            continue;
        };
        let Some(zaobot_sites::spec::Https::Files(files)) = spec.https.as_ref() else {
            continue;
        };
        for p in [&files.cert, &files.key] {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            map.entry(p.to_string())
                .or_default()
                .push(spec.domain.clone());
        }
    }
    map
}

fn referenced_by(row: &CertificateRow, usage: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    let mut domains: BTreeSet<String> = BTreeSet::new();
    for path in [&row.cert_path, &row.key_path] {
        if let Some(found) = usage.get(path) {
            domains.extend(found.iter().cloned());
        }
    }
    domains.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zaobot_core::db::Db;
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn ip() -> ClientIp {
        ClientIp("127.0.0.1".into())
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = Db::open_memory().unwrap();
        // C2b：证书入口需要当前密码。测试统一给 admin 一个已知口令。
        let hash = zaobot_core::auth::hash_password(TEST_PASSWORD).unwrap();
        db.create_user("admin", &hash, false).unwrap();
        AppState::for_test(cfg, db)
    }

    const TEST_PASSWORD: &str = "ZaoBot-Test-12345";

    fn fixture_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
        let dir = base
            .join("test-certs")
            .join(format!("server-{tag}-{}-{nanos}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn gen_pair(dir: &Path, cn: &str, days: u32) -> (String, String, PathBuf, PathBuf) {
        let cert_path = dir.join(format!("{cn}-{days}.pem"));
        let key_path = dir.join(format!("{cn}-{days}.key"));
        let out = Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:prime256v1",
                "-nodes",
                "-days",
                &days.to_string(),
                "-subj",
                &format!("/CN={cn}"),
                "-addext",
                &format!("subjectAltName=DNS:{cn}"),
                "-keyout",
                key_path.to_str().unwrap(),
                "-out",
                cert_path.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "生成测试证书失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            std::fs::read_to_string(&cert_path).unwrap(),
            std::fs::read_to_string(&key_path).unwrap(),
            cert_path,
            key_path,
        )
    }

    fn upload_req(name: Option<&str>, dir: &Path, cn: &str, days: u32) -> UploadReq {
        let (cert, key, _, _) = gen_pair(dir, cn, days);
        UploadReq {
            name: name.map(str::to_string),
            cert_pem: cert,
            key_pem: key,
        }
    }

    async fn upload_ok(st: &AppState, req: UploadReq) -> Value {
        let Json(v) = upload(State(st.clone()), auth(), ip(), Json(req))
            .await
            .unwrap();
        v
    }

    fn site_conf(st: &AppState, domain: &str, cert_path: &str, key_path: &str) {
        let avail = st.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        let meta = json!({
            "v": 1,
            "kind": "static",
            "domain": domain,
            "https": { "files": { "cert": cert_path, "key": key_path } },
        });
        std::fs::write(
            avail.join(format!("{domain}.conf")),
            format!("# 由 ZaoBot 生成\n# zaobot-meta: {meta}\nserver {{}}\n"),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn list_is_empty_initially() {
        let st = state("certs-empty");
        let Json(v) = list(State(st), auth()).await.unwrap();
        assert!(v["items"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn upload_saves_files_0600_and_hides_private_key() {
        let st = state("certs-upload");
        let dir = fixture_dir("upload");
        let body = upload_ok(
            &st,
            upload_req(Some("生产证书"), &dir, "shop.example.com", 3),
        )
        .await;

        let item = &body["item"];
        assert_eq!(item["name"], "生产证书");
        assert_eq!(item["domain"], "shop.example.com");
        assert_eq!(item["source"], "upload");
        assert_eq!(body["warnings"].as_array().unwrap().len(), 1, "{body}");
        assert!(
            body["warnings"][0]
                .as_str()
                .unwrap()
                .contains("证书链无法验证")
        );

        let text = serde_json::to_string(&body).unwrap();
        assert!(!text.contains("PRIVATE KEY"), "响应里不能有私钥：{text}");
        assert!(!text.contains("BEGIN EC PRIVATE KEY"), "{text}");

        let cert_path = item["cert_path"].as_str().unwrap();
        let key_path = item["key_path"].as_str().unwrap();
        assert!(cert_path.ends_with("/fullchain.pem"), "{cert_path}");
        assert!(key_path.ends_with("/privkey.pem"), "{key_path}");
        assert!(std::fs::metadata(cert_path).unwrap().is_file());
        let on_disk_key = std::fs::read_to_string(key_path).unwrap();
        assert!(on_disk_key.contains("PRIVATE KEY"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &str| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(cert_path), 0o600, "证书文件必须 0600");
            assert_eq!(mode(key_path), 0o600, "私钥文件必须 0600");
            assert_eq!(
                mode(Path::new(cert_path).parent().unwrap().to_str().unwrap()),
                0o700,
                "证书目录必须 0700"
            );
        }
    }

    #[tokio::test]
    async fn upload_name_defaults_to_domain() {
        let st = state("certs-name-default");
        let dir = fixture_dir("name");
        let body = upload_ok(&st, upload_req(None, &dir, "default.example.com", 3)).await;
        assert_eq!(body["item"]["name"], "default.example.com");
    }

    #[tokio::test]
    async fn upload_rejects_mismatched_key() {
        let st = state("certs-mismatch");
        let dir = fixture_dir("mismatch");
        let (cert, _, _, _) = gen_pair(&dir, "a.example.com", 3);
        let (_, other_key, _, _) = gen_pair(&dir, "b.example.com", 3);
        let err = upload(
            State(st),
            auth(),
            ip(),
            Json(UploadReq {
                name: None,
                cert_pem: cert,
                key_pem: other_key,
            }),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => assert!(m.contains("不匹配"), "{m}"),
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn upload_rejects_bad_pem() {
        let st = state("certs-bad-pem");
        let err = upload(
            State(st),
            auth(),
            ip(),
            Json(UploadReq {
                name: None,
                cert_pem: "not a certificate".into(),
                key_pem: "not a key".into(),
            }),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => assert!(!m.is_empty()),
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn path_stores_reference_without_touching_files() {
        let st = state("certs-path");
        let dir = fixture_dir("path");
        let (_, _, cert_path, key_path) = gen_pair(&dir, "host.example.com", 5);
        let cert_before = std::fs::read(cert_path.as_path()).unwrap();
        let key_before = std::fs::read(key_path.as_path()).unwrap();

        let Json(body) = add_path(
            State(st.clone()),
            auth(),
            ip(),
            Json(PathReq {
                name: Some("宿主证书".into()),
                cert_path: cert_path.to_string_lossy().to_string(),
                key_path: key_path.to_string_lossy().to_string(),
            }),
        )
        .await
        .unwrap();

        assert_eq!(body["item"]["source"], "path");
        assert_eq!(
            body["item"]["cert_path"].as_str().unwrap(),
            cert_path.to_string_lossy()
        );
        assert_eq!(
            body["item"]["key_path"].as_str().unwrap(),
            key_path.to_string_lossy()
        );
        assert_eq!(std::fs::read(cert_path).unwrap(), cert_before);
        assert_eq!(std::fs::read(key_path).unwrap(), key_before);
        assert_eq!(st.db.list_certificates().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn path_missing_file_is_400() {
        let st = state("certs-path-missing");
        let dir = fixture_dir("path-missing");
        let missing = dir.join("nope.pem");
        let err = add_path(
            State(st),
            auth(),
            ip(),
            Json(PathReq {
                name: None,
                cert_path: missing.to_string_lossy().to_string(),
                key_path: missing.to_string_lossy().to_string(),
            }),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => assert!(m.contains("不存在或不可读"), "{m}"),
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn delete_upload_removes_directory() {
        let st = state("certs-delete-upload");
        let dir = fixture_dir("delete-upload");
        let body = upload_ok(&st, upload_req(None, &dir, "del.example.com", 3)).await;
        let id = body["item"]["id"].as_str().unwrap().to_string();
        let cert_path = PathBuf::from(body["item"]["cert_path"].as_str().unwrap());
        let parent = cert_path.parent().unwrap().to_path_buf();
        assert!(parent.is_dir());

        let Json(v) = delete(State(st.clone()), auth(), ip(), AxumPath(id.clone()))
            .await
            .unwrap();
        assert_eq!(v["ok"], true);
        assert!(v["in_use_by"].as_array().unwrap().is_empty());
        assert!(!parent.exists(), "upload 的目录应当被删掉");
        assert!(st.db.get_certificate(&id).unwrap().is_none());
    }

    #[tokio::test]
    async fn delete_path_keeps_host_files() {
        let st = state("certs-delete-path");
        let dir = fixture_dir("delete-path");
        let (_, _, cert_path, key_path) = gen_pair(&dir, "keep.example.com", 3);
        let Json(body) = add_path(
            State(st.clone()),
            auth(),
            ip(),
            Json(PathReq {
                name: None,
                cert_path: cert_path.to_string_lossy().to_string(),
                key_path: key_path.to_string_lossy().to_string(),
            }),
        )
        .await
        .unwrap();
        let id = body["item"]["id"].as_str().unwrap().to_string();

        let _ = delete(State(st.clone()), auth(), ip(), AxumPath(id))
            .await
            .unwrap();
        assert!(cert_path.is_file(), "path 源的文件绝不能被删");
        assert!(key_path.is_file());
    }

    #[tokio::test]
    async fn in_use_by_is_reported_by_list_and_delete() {
        let st = state("certs-in-use");
        let dir = fixture_dir("in-use");
        let body = upload_ok(&st, upload_req(None, &dir, "ref.example.com", 3)).await;
        let id = body["item"]["id"].as_str().unwrap().to_string();
        let cert_path = body["item"]["cert_path"].as_str().unwrap().to_string();
        let key_path = body["item"]["key_path"].as_str().unwrap().to_string();
        site_conf(&st, "site.example.com", &cert_path, &key_path);

        let Json(listed) = list(State(st.clone()), auth()).await.unwrap();
        assert_eq!(listed["items"][0]["in_use_by"], json!(["site.example.com"]));

        let Json(deleted) = delete(State(st), auth(), ip(), AxumPath(id)).await.unwrap();
        assert_eq!(deleted["in_use_by"], json!(["site.example.com"]));
    }

    #[tokio::test]
    async fn verify_refreshes_not_after_after_file_replaced() {
        let st = state("certs-verify");
        let dir = fixture_dir("verify");
        let body = upload_ok(&st, upload_req(None, &dir, "renew.example.com", 2)).await;
        let id = body["item"]["id"].as_str().unwrap().to_string();
        let cert_path = body["item"]["cert_path"].as_str().unwrap().to_string();
        let key_path = body["item"]["key_path"].as_str().unwrap().to_string();
        let old = body["item"]["not_after"].as_i64().unwrap();

        let (new_cert, new_key, _, _) = gen_pair(&dir, "renew.example.com", 30);
        std::fs::write(&cert_path, new_cert).unwrap();
        std::fs::write(&key_path, new_key).unwrap();

        let Json(refreshed) = verify(State(st.clone()), auth(), AxumPath(id.clone()))
            .await
            .unwrap();
        let item = &refreshed["item"];
        assert_eq!(item["id"], id);
        assert!(
            item["not_after"].as_i64().unwrap() > old,
            "not_after 应当变大：{} -> {}",
            old,
            item["not_after"]
        );
        assert!(item["days_left"].as_i64().unwrap() >= 29);
        assert_eq!(
            item["fingerprint"],
            st.db.get_certificate(&id).unwrap().unwrap().fingerprint
        );
        assert_eq!(item["cert_path"].as_str().unwrap(), cert_path);
        assert_eq!(item["key_path"].as_str().unwrap(), key_path);
        assert!(item["in_use_by"].as_array().unwrap().is_empty());
        assert_eq!(item["usable"], true);
    }

    #[tokio::test]
    async fn missing_file_makes_usable_false_but_record_stays() {
        let st = state("certs-unusable");
        let dir = fixture_dir("unusable");
        let body = upload_ok(&st, upload_req(None, &dir, "gone.example.com", 3)).await;
        let id = body["item"]["id"].as_str().unwrap().to_string();
        let cert_path = body["item"]["cert_path"].as_str().unwrap().to_string();
        std::fs::remove_file(&cert_path).unwrap();

        let Json(listed) = list(State(st.clone()), auth()).await.unwrap();
        let item = &listed["items"][0];
        assert_eq!(item["id"], id);
        assert_eq!(item["usable"], false);
        assert_eq!(item["missing"], json!(["cert"]));
        assert!(st.db.get_certificate(&id).unwrap().is_some());
    }

    // ---------------- ACME（M16-04） ----------------

    fn state_with_runner(name: &str, runner: Arc<MockRunner>) -> AppState {
        let st = state(name);
        let engine = zaobot_playbook::Engine::new(runner.clone());
        engine.set_ownership(zaobot_playbook::Ownership::permissive());
        let dyn_runner: Arc<dyn zaobot_tools::CommandRunner> = runner;
        AppState {
            engine: Arc::new(engine),
            runner: dyn_runner,
            ..st
        }
    }

    /// 写一份面板管理的站点配置。`acme` 决定是否带上验证 location
    /// （模拟 M7 时期建的历史站点：没有这一行）。
    fn acme_conf(
        st: &AppState,
        domain: &str,
        kind: &str,
        root: Option<&str>,
        aliases: &[&str],
        acme: bool,
    ) {
        let avail = st.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        let mut meta = json!({"v":1, "kind":kind, "domain":domain});
        if let Some(root) = root {
            meta["root"] = json!(root);
        }
        if !aliases.is_empty() {
            meta["aliases"] = json!(aliases);
        }
        let location = if acme {
            format!(
                "\n    location /.well-known/acme-challenge/ {{ root {}/acme; }}\n",
                st.cfg.data_dir.join("nginx").display()
            )
        } else {
            String::new()
        };
        std::fs::write(
            avail.join(format!("{domain}.conf")),
            format!(
                "# 由 ZaoBot 生成\n# zaobot-meta: {meta}\nserver {{\n    listen 80;\n    server_name {domain};\n{location}}}\n"
            ),
        )
        .unwrap();
    }

    /// 在 live 目录里造一对真实证书（`inspect_cert` 走 openssl 解析）。
    fn write_live_pair(live: &Path, fixture: &Path, domain: &str) {
        let (cert, key, _, _) = gen_pair(fixture, domain, 30);
        let dir = live.join(domain);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("fullchain.pem"), cert).unwrap();
        std::fs::write(dir.join("privkey.pem"), key).unwrap();
    }

    fn acme_req(domain: &str) -> AcmeReq {
        AcmeReq {
            domain: domain.into(),
            email: Some("ops@example.com".into()),
            staging: false,
            server: None,
            ca_bundle: None,
            config_dir: None,
            password: Some(TEST_PASSWORD.into()),
        }
    }

    #[tokio::test]
    async fn acme_rejects_domains_outside_the_zaobot_sites() {
        let st = state("acme-unmanaged");
        // 一份手写配置（没有 zaobot-meta）不能被当面板站点。
        let avail = st.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("imported.example.com.conf"),
            "server {\n    server_name imported.example.com;\n}\n",
        )
        .unwrap();

        for domain in ["nope.example.com", "imported.example.com", "Bad Domain"] {
            let err = acme(State(st.clone()), auth(), ip(), Json(acme_req(domain)))
                .await
                .unwrap_err();
            match err {
                ApiError::BadRequest(m) => assert!(
                    m == "该域名不是面板管理的站点" || m.starts_with("域名不合法"),
                    "{m}"
                ),
                other => panic!("应当 400：{other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn acme_accepts_an_alias_and_flags_the_missing_challenge_location() {
        let st = state("acme-alias");
        acme_conf(
            &st,
            "a.example.com",
            "static",
            Some("/srv/a"),
            &["www.a.example.com"],
            false,
        );
        // 别名命中 → 走到「没有 ACME location」这一条，而不是「不是面板站点」。
        let err = acme(
            State(st.clone()),
            auth(),
            ip(),
            Json(acme_req("www.a.example.com")),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => assert_eq!(
                m,
                "站点还没有为 ACME 预留验证路径，请先在该站点上启用 HTTPS（会自动加）"
            ),
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn acme_issues_with_the_zaobot_webroot_and_stores_the_certificate() {
        for (kind, root) in [("static", Some("/srv/static")), ("proxy", None)] {
            let domain = format!("{kind}.example.com");
            let runner = Arc::new(MockRunner::new().stub(
                "certbot",
                CmdOutput::ok("Successfully received certificate.\n"),
            ));
            let st = state_with_runner(&format!("acme-issue-{kind}"), runner.clone());
            acme_conf(&st, &domain, kind, root, &[], true);

            let config_dir = fixture_dir(&format!("acme-config-{kind}"));
            let live = config_dir.join("live");
            let fixture = fixture_dir(&format!("acme-fixture-{kind}"));
            write_live_pair(&live, &fixture, &domain);

            let mut req = acme_req(&domain);
            req.config_dir = Some(config_dir.to_string_lossy().to_string());
            let who = auth().0;
            let Json(body) = acme_at(&st, &who, "127.0.0.1", req).await.unwrap();

            // 两类站点都用 <site_root>/acme：生成器只写了这一个 location。
            let webroot = st.cfg.data_dir.join("nginx").join("acme");
            let want = format!("-w {}", webroot.display());
            assert!(
                runner.calls().iter().any(|c| c.contains(&want)),
                "{kind} 的 webroot 不对：{:?}",
                runner.calls()
            );
            assert_eq!(body["item"]["source"], "acme");
            assert_eq!(body["item"]["name"], domain);
            assert_eq!(body["item"]["domain"], domain);
            assert_eq!(
                body["item"]["cert_path"].as_str().unwrap(),
                live.join(&domain).join("fullchain.pem").to_string_lossy()
            );
            assert_eq!(
                body["item"]["key_path"].as_str().unwrap(),
                live.join(&domain).join("privkey.pem").to_string_lossy()
            );
            assert_eq!(body["item"]["usable"], true);
            assert!(body["item"]["days_left"].as_i64().unwrap() >= 29);
            assert_eq!(body["run"]["status"], "ok");
            assert_eq!(body["run"]["playbook_id"], "cert_issue");

            let rows = st.db.list_certificates().unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].source, "acme");
            assert_eq!(rows[0].domain, domain);
        }
    }

    #[tokio::test]
    async fn acme_failure_returns_400_and_stores_nothing() {
        let runner = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::fail(1, "Some challenges have failed.\n"),
        ));
        let st = state_with_runner("acme-fail", runner);
        acme_conf(
            &st,
            "fail.example.com",
            "static",
            Some("/srv/fail"),
            &[],
            true,
        );
        let who = auth().0;
        let err = acme_at(&st, &who, "127.0.0.1", acme_req("fail.example.com"))
            .await
            .unwrap_err();
        match err {
            ApiError::BadRequest(m) => {
                assert!(m.contains("证书签发失败"), "{m}");
                assert!(m.contains("Some challenges have failed."), "{m}");
            }
            other => panic!("应当 400：{other:?}"),
        }
        assert!(
            st.db.list_certificates().unwrap().is_empty(),
            "签发失败不能留下记录"
        );
    }

    #[test]
    fn acme_req_accepts_sandbox_fields_and_still_rejects_unknown_ones() {
        let req: AcmeReq = serde_json::from_value(json!({
            "domain": "a.example.com",
            "server": "https://127.0.0.1:14000/dir",
            "ca_bundle": "/tmp/pebble.minica.pem",
            "config_dir": "/tmp/certbot",
            "staging": true,
        }))
        .unwrap();
        assert_eq!(req.server.as_deref(), Some("https://127.0.0.1:14000/dir"));
        assert_eq!(req.ca_bundle.as_deref(), Some("/tmp/pebble.minica.pem"));
        assert_eq!(req.config_dir.as_deref(), Some("/tmp/certbot"));
        assert!(req.email.is_none());
        assert!(req.staging);

        // deny_unknown_fields 还得管用：拼错的字段不能悄悄被忽略。
        let err = match serde_json::from_value::<AcmeReq>(json!({
            "domain": "a.example.com",
            "bogus": true,
        })) {
            Ok(_) => panic!("未知字段必须被拒绝"),
            Err(e) => e,
        };
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[tokio::test]
    async fn acme_passes_sandbox_params_and_reads_live_from_config_dir() {
        let domain = "sandbox.example.com";
        let runner = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::ok("Successfully received certificate.\n"),
        ));
        let st = state_with_runner("acme-sandbox", runner.clone());
        acme_conf(&st, domain, "static", Some("/srv/sandbox"), &[], true);

        let config_dir = fixture_dir("acme-sandbox-config");
        let live = config_dir.join("live");
        let fixture = fixture_dir("acme-sandbox-fixture");
        write_live_pair(&live, &fixture, domain);
        let bundle = fixture.join("pebble.minica.pem");
        std::fs::write(&bundle, "test").unwrap();
        // ca_bundle 在剧本里是 path 参数（AbsPath），测试夹具路径里的 `..`
        // 先归一掉。
        let bundle = bundle.canonicalize().unwrap();
        let config_text = config_dir.to_string_lossy().to_string();
        let bundle_text = bundle.to_string_lossy().to_string();

        let mut req = acme_req(domain);
        req.server = Some("https://127.0.0.1:14000/dir".into());
        req.ca_bundle = Some(bundle_text.clone());
        req.config_dir = Some(config_text.clone());

        let who = auth().0;
        let Json(body) = acme_at(&st, &who, "127.0.0.1", req).await.unwrap();

        // 三个字段都进了 run params（即剧本参数），空字段则不会出现。
        assert_eq!(
            body["run"]["params"]["server"],
            "https://127.0.0.1:14000/dir"
        );
        assert_eq!(body["run"]["params"]["ca_bundle"], bundle_text);
        assert_eq!(body["run"]["params"]["config_dir"], config_text);

        // 只给 config_dir：work/logs 派生，live 根跟着走。
        let cmd = runner
            .calls()
            .into_iter()
            .find(|c| c.starts_with("certbot "))
            .expect("certbot 没被调用");
        assert!(
            cmd.contains(&format!("--config-dir {config_text}")),
            "{cmd}"
        );
        assert!(
            cmd.contains(&format!("--work-dir {config_text}/work")),
            "{cmd}"
        );
        assert!(
            cmd.contains(&format!("--logs-dir {config_text}/logs")),
            "{cmd}"
        );
        assert!(
            runner.specs().iter().any(|s| s
                .env
                .iter()
                .any(|(k, v)| k == "REQUESTS_CA_BUNDLE" && v == &bundle_text)),
            "ca_bundle 应走环境变量"
        );

        let cert_path = live.join(domain).join("fullchain.pem");
        let key_path = live.join(domain).join("privkey.pem");
        assert_eq!(
            body["item"]["cert_path"].as_str().unwrap(),
            cert_path.to_string_lossy()
        );
        assert_eq!(
            body["item"]["key_path"].as_str().unwrap(),
            key_path.to_string_lossy()
        );
        assert_eq!(body["item"]["source"], "acme");
        assert_eq!(body["item"]["usable"], true);

        let rows = st.db.list_certificates().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cert_path, cert_path.to_string_lossy());
        assert_eq!(rows[0].key_path, key_path.to_string_lossy());
    }

    #[tokio::test]
    async fn acme_without_config_dir_reads_the_system_live_root() {
        let domain = "m16-04b-default-live.example.com";
        let runner = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::ok("Successfully received certificate.\n"),
        ));
        let st = state_with_runner("acme-default-live", runner.clone());
        acme_conf(&st, domain, "static", Some("/srv/default"), &[], true);

        let who = auth().0;
        let err = acme_at(&st, &who, "127.0.0.1", acme_req(domain))
            .await
            .unwrap_err();
        let system_cert = format!("/etc/letsencrypt/live/{domain}/fullchain.pem");
        match err {
            ApiError::BadRequest(m) => {
                assert!(m.contains(&system_cert), "应指向系统 live 根：{m}");
            }
            other => panic!("应当 400：{other:?}"),
        }
        assert!(st.db.list_certificates().unwrap().is_empty());

        // 不传目录参数时 argv 与 M16-04 完全一致，不加任何 --*-dir。
        let cmd = runner
            .calls()
            .into_iter()
            .find(|c| c.starts_with("certbot "))
            .expect("certbot 没被调用");
        assert!(!cmd.contains("--config-dir"), "{cmd}");
        assert!(!cmd.contains("--work-dir"), "{cmd}");
        assert!(!cmd.contains("--logs-dir"), "{cmd}");
    }

    #[tokio::test]
    async fn acme_rejects_a_relative_config_dir_before_running_the_playbook() {
        let st = state("acme-relative-config");
        acme_conf(
            &st,
            "rel.example.com",
            "static",
            Some("/srv/rel"),
            &[],
            true,
        );
        let mut req = acme_req("rel.example.com");
        req.config_dir = Some("relative/certbot".into());

        let who = auth().0;
        let err = acme_at(&st, &who, "127.0.0.1", req).await.unwrap_err();
        match err {
            ApiError::BadRequest(m) => assert!(m.contains("config_dir 必须是绝对路径"), "{m}"),
            other => panic!("应当 400：{other:?}"),
        }
        let runs = st.db.list_runs(10).unwrap();
        assert!(runs.is_empty(), "校验失败不应启动剧本：{runs:?}");
    }

    #[tokio::test]
    async fn renew_rejects_certificates_not_issued_by_zaobot() {
        let st = state("certs-renew-upload");
        let dir = fixture_dir("renew-upload");
        let body = upload_ok(&st, upload_req(None, &dir, "upload.example.com", 3)).await;
        let id = body["item"]["id"].as_str().unwrap().to_string();

        let err = renew(
            State(st),
            auth(),
            ip(),
            AxumPath(id),
            axum::body::Bytes::new(),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => assert_eq!(m, "该证书不是面板签发的，无法在这里续期"),
            other => panic!("应当 400：{other:?}"),
        }
    }

    #[tokio::test]
    async fn renew_runs_certbot_renew_for_acme_rows() {
        let runner = Arc::new(
            MockRunner::new().stub("certbot", CmdOutput::ok("no renewals were attempted.\n")),
        );
        let st = state_with_runner("certs-renew-acme", runner.clone());
        let id = "c_acme_renew";
        st.db
            .insert_certificate(&CertificateRow {
                id: id.into(),
                name: "example.com".into(),
                domain: "example.com".into(),
                source: "acme".into(),
                cert_path: "/etc/letsencrypt/live/example.com/fullchain.pem".into(),
                key_path: "/etc/letsencrypt/live/example.com/privkey.pem".into(),
                not_after: now() + 20 * DAY_SECS,
                fingerprint: "AB:CD".into(),
                created_at: now(),
            })
            .unwrap();

        let Json(body) = renew(
            State(st.clone()),
            auth(),
            ip(),
            AxumPath(id.into()),
            renew_body(Some(TEST_PASSWORD)),
        )
        .await
        .unwrap();
        assert_eq!(body["run"]["status"], "ok");
        assert_eq!(body["run"]["playbook_id"], "cert_renew");
        assert!(
            runner
                .calls()
                .iter()
                .any(|c| c == "certbot renew --non-interactive --cert-name example.com"),
            "{:?}",
            runner.calls()
        );
        assert!(
            !runner.calls().iter().any(|c| c.contains("--dry-run")),
            "「现在续期」必须真续：{:?}",
            runner.calls()
        );
    }

    #[tokio::test]
    async fn renew_failure_is_400_with_the_failed_step() {
        let runner = Arc::new(MockRunner::new().stub(
            "certbot",
            CmdOutput::fail(1, "Failed to renew certificate.\n"),
        ));
        let st = state_with_runner("certs-renew-fail", runner);
        st.db
            .insert_certificate(&CertificateRow {
                id: "c_acme_fail".into(),
                name: "example.com".into(),
                domain: "example.com".into(),
                source: "acme".into(),
                cert_path: "/etc/letsencrypt/live/example.com/fullchain.pem".into(),
                key_path: "/etc/letsencrypt/live/example.com/privkey.pem".into(),
                not_after: now() + 20 * DAY_SECS,
                fingerprint: "AB:CD".into(),
                created_at: now(),
            })
            .unwrap();

        let err = renew(
            State(st),
            auth(),
            ip(),
            AxumPath("c_acme_fail".into()),
            renew_body(Some(TEST_PASSWORD)),
        )
        .await
        .unwrap_err();
        match err {
            ApiError::BadRequest(m) => {
                assert!(m.contains("证书续期失败"), "{m}");
                assert!(m.contains("Failed to renew certificate."), "{m}");
            }
            other => panic!("应当 400：{other:?}"),
        }
    }

    fn renew_body(password: Option<&str>) -> axum::body::Bytes {
        match password {
            Some(p) => axum::body::Bytes::from(serde_json::json!({ "password": p }).to_string()),
            None => axum::body::Bytes::new(),
        }
    }

    fn insert_acme_row(st: &AppState, id: &str) {
        st.db
            .insert_certificate(&CertificateRow {
                id: id.into(),
                name: "example.com".into(),
                domain: "example.com".into(),
                source: "acme".into(),
                cert_path: "/etc/letsencrypt/live/example.com/fullchain.pem".into(),
                key_path: "/etc/letsencrypt/live/example.com/privkey.pem".into(),
                not_after: now() + 20 * DAY_SECS,
                fingerprint: "AB:CD".into(),
                created_at: now(),
            })
            .unwrap();
    }

    // ---------------- C2b：证书专用入口必须 step-up ----------------

    #[tokio::test]
    async fn acme_without_password_is_reauth_required_and_runs_nothing() {
        let st = state("c2b-acme-missing");
        acme_conf(
            &st,
            "c2b.example.com",
            "static",
            Some("/srv/c2b"),
            &[],
            true,
        );
        let mut req = acme_req("c2b.example.com");
        req.password = None;
        let who = auth().0;
        let err = acme_at(&st, &who, "127.0.0.1", req).await.unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        assert!(
            st.db
                .recent_audit(20)
                .unwrap()
                .iter()
                .all(|a| a.action != "playbook_run" && a.action != "reauth_failed")
        );
    }

    #[tokio::test]
    async fn acme_wrong_password_audits_cert_issue_scope() {
        let st = state("c2b-acme-wrong");
        acme_conf(
            &st,
            "c2b-wrong.example.com",
            "static",
            Some("/srv/c2b-wrong"),
            &[],
            true,
        );
        let mut req = acme_req("c2b-wrong.example.com");
        req.password = Some("Wrong-Pass-1".into());
        let who = auth().0;
        let err = acme_at(&st, &who, "127.0.0.1", req).await.unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let rows = st.db.recent_audit(20).unwrap();
        let failed = rows
            .iter()
            .find(|a| a.action == "reauth_failed")
            .expect("错密码必须审计");
        assert_eq!(failed.detail.as_deref(), Some("playbook.run:cert_issue"));
    }

    #[tokio::test]
    async fn renew_without_password_is_reauth_required_and_creates_no_run() {
        let st = state("c2b-renew-missing");
        insert_acme_row(&st, "c_c2b_renew");
        let err = renew(
            State(st.clone()),
            auth(),
            ip(),
            AxumPath("c_c2b_renew".into()),
            renew_body(None),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn renew_wrong_password_audits_cert_renew_scope() {
        let st = state("c2b-renew-wrong");
        insert_acme_row(&st, "c_c2b_renew_wrong");
        let err = renew(
            State(st.clone()),
            auth(),
            ip(),
            AxumPath("c_c2b_renew_wrong".into()),
            renew_body(Some("Wrong-Pass-1")),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert!(st.db.list_runs(10).unwrap().is_empty());
        let rows = st.db.recent_audit(20).unwrap();
        let failed = rows
            .iter()
            .find(|a| a.action == "reauth_failed")
            .expect("错密码必须审计");
        assert_eq!(failed.detail.as_deref(), Some("playbook.run:cert_renew"));
    }

    #[tokio::test]
    async fn requires_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let st = state("certs-auth");
        let app = crate::build_router(st);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/certs")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
}
