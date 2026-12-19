//! 环境：探测结果、纳管、解除纳管。
//!
//! 这是「已有环境按宿主管理、新装按 ZaoBot 管理」这条原则的唯一入口。
//!
//! 整个模块有个特例必须知道：**纳管动作会直接写 `/etc/nginx/conf.d/`，
//! 而那个目录在写入边界里是禁区。** 这是有意为之——
//!
//! - 它是唯一被允许写禁区的代码路径，且只能由登录用户点触发
//! - 普通纳管只新增一个文件，不改任何已有文件
//! - 写完立刻 `nginx -t`，不通过就撤回
//!
//! 唯一会改宿主 nginx.conf 的路径是用户显式点「一键修复 include」
//! （`fix_include`）：需要当前密码再认证，先备份、再原子写入、再用
//! `nginx -t -c <main>` 校验，任何一步失败都恢复原文件；纳管随后失败也会
//! 从备份回滚。启动时的自动接管永远不经过这条路，绝不修改 nginx.conf。
//!
//! 把这条特例压在 `adopt_nginx` / `ensure_nginx_include` 两个函数里，
//! 是为了让审计的人只需要看一处。

use axum::extract::State;
use axum::{Json, response::IntoResponse};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zaobot_core::model::{Identity, ManagedRow};
use zaobot_discover::{Adopted, Component, Inventory, Managed};
use zaobot_playbook::Ownership;

use crate::auth::AuthUser;
use crate::auth::ClientIp;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

/// 从数据库读纳管记录。归属只从这里来，探测不猜。
pub fn load_adopted(state: &AppState) -> Adopted {
    let mut a = Adopted::new();
    for m in state.db.list_managed().unwrap_or_default() {
        a.insert(m.kind.clone(), m.path_list());
    }
    a
}

/// 用户显式解除 nginx 纳管后写入 `off`；自动接管必须尊重这个选择。
const NGINX_AUTO_ADOPT_KEY: &str = "env.nginx_auto_adopt";

/// 重新扫描并把结果写进缓存与写入边界。
pub async fn scan_now(state: &AppState) -> Inventory {
    // 1.9.2 起纳管才写 include 元数据；升级前纳管的 nginx 没有这份记录，
    // 而幂等纳管分支直接返回、不会补写。每次扫描前 best-effort 补一次，
    // 让旧的自定义 prefix 安装也能被卸载脚本找到 include。
    // 放在这里而不是扫描后：它不持有任何状态锁，失败也不影响扫描。
    backfill_nginx_include_metadata(state);
    let adopted = Arc::new(load_adopted(state));
    let inv = zaobot_discover::scan(state.runner.clone(), adopted).await;

    // 边界立刻生效：纳管/卸载之后下一次剧本执行就该用新的边界
    let kinds: Vec<String> = inv
        .components
        .iter()
        .filter(|c| c.managed.is_zaobot())
        .map(|c| c.kind.to_string())
        .collect();
    state
        .engine
        .set_ownership(Ownership::with_roots(inv.zaobot_roots(), inv.host_roots()).adopting(kinds));

    *state.inventory.write().await = Some(inv.clone());
    state.refresh_zaobot_vars();
    inv
}

/// 拿快照。没扫过就扫一次——首次请求会慢几百毫秒，之后是内存读取。
pub async fn snapshot(state: &AppState) -> Inventory {
    if let Some(inv) = state.inventory.read().await.clone() {
        return inv;
    }
    scan_now(state).await
}

/// 启动时预热。失败不影响启动：探测本身不该成为可用性的前置条件。
pub async fn bootstrap(state: AppState) {
    let inv = scan_now(&state).await;
    let present: Vec<&str> = inv
        .components
        .iter()
        .filter(|c| c.present)
        .map(|c| c.kind)
        .collect();
    tracing::info!(
        components = ?present,
        zaobot_roots = inv.zaobot_roots().len(),
        host_roots = inv.host_roots().len(),
        "环境探测完成"
    );

    // 安装/升级后自动接管已有 nginx：这是唯一需要写宿主配置的纳管动作。
    // 失败不回滚启动——探测与自动接管都不是可用性的前置条件；错误写日志，
    // 环境页仍可在自动接管失败时手动重试。
    match auto_adopt_nginx(&state).await {
        Ok(true) => tracing::info!("已自动接管 nginx"),
        Ok(false) => {}
        Err(e) => tracing::warn!(error = %e, "自动接管 nginx 失败；环境页可查看原因并重试"),
    }
}

/// 自动接管 nginx；启动时与 `runtime_nginx` 安装成功后调用。
///
/// 串行化：启动预热与安装后的后台任务可能同时触发，两个 adopt 并发会重复
/// 写 include/落库。锁只覆盖这一步，探测仍在锁外。
static AUTO_ADOPT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub async fn auto_adopt_nginx(state: &AppState) -> Result<bool, String> {
    let _guard = AUTO_ADOPT_LOCK.lock().await;
    let inv = snapshot(state).await;
    let changed = auto_adopt_nginx_with(state, &inv).await?;
    if changed {
        let _ = scan_now(state).await;
    }
    Ok(changed)
}

/// 纯逻辑部分：给定一次探测结果，必要时执行自动接管。测试用它，避免
/// 在单元测试里触发真实环境扫描。
async fn auto_adopt_nginx_with(state: &AppState, inv: &Inventory) -> Result<bool, String> {
    // install.sh 的测试根模式会设置这个变量；测试根必须与宿主 nginx 隔离，
    // 绝不能因为探测到宿主 nginx 就写真实 /etc/nginx/conf.d/00-zaobot.conf。
    if std::env::var_os("ZAOBOT_TEST_ROOT").is_some() {
        return Ok(false);
    }
    if state
        .db
        .get_setting(NGINX_AUTO_ADOPT_KEY)
        .ok()
        .flatten()
        .as_deref()
        == Some("off")
    {
        return Ok(false);
    }
    let Some(comp) = inv.get("nginx") else {
        return Ok(false);
    };
    if !comp.present || comp.managed.is_zaobot() {
        return Ok(false);
    }
    adopt_nginx(state, comp, "zaobot-auto", "127.0.0.1", None)
        .await
        .map(|()| true)
        .map_err(|e| match e {
            ApiError::BadRequest(msg)
            | ApiError::NotFound(msg)
            | ApiError::Internal(msg)
            | ApiError::Forbidden(msg)
            | ApiError::Busy(msg) => msg,
            other => format!("{other:?}"),
        })
}

pub async fn show(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<impl IntoResponse> {
    let inv = snapshot(&state).await;
    Ok(Json(view(&inv, &state)))
}

pub async fn rescan(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
) -> ApiResult<impl IntoResponse> {
    let inv = scan_now(&state).await;
    state.db.audit(
        None,
        Some(&who.username),
        Some(&ip),
        "env_scan",
        Some(&format!(
            "发现 {} 个组件",
            inv.components.iter().filter(|c| c.present).count()
        )),
    )?;
    Ok(Json(view(&inv, &state)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdoptReq {
    pub kind: String,
    /// 一键修复：主配置缺少 `include conf.d/*.conf` 时自动插入（仅 nginx）。
    /// 需要同时提供 `password` 做再认证。
    #[serde(default)]
    pub fix_include: bool,
    /// `fix_include` 的再认证口令；不改主配置时为空。
    #[serde(default)]
    pub password: Option<String>,
}

pub async fn adopt(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<AdoptReq>,
) -> ApiResult<impl IntoResponse> {
    let inv = snapshot(&state).await;
    let comp = inv
        .get(&req.kind)
        .ok_or_else(|| ApiError::NotFound(format!("组件 {}", req.kind)))?
        .clone();

    if !comp.present {
        return Err(ApiError::BadRequest(format!(
            "{} 没有安装，无法纳管",
            comp.label
        )));
    }

    // 幂等：已经纳管就直接返回当前状态，不重复写文件
    if comp.managed.is_zaobot() {
        let inv = scan_now(&state).await;
        return Ok(Json(view(&inv, &state)));
    }

    adopt_component(
        &state,
        &comp,
        &who,
        &ip,
        req.fix_include,
        req.password.as_deref(),
    )
    .await?;

    // 手动纳管表示用户重新选择接管；清掉此前的自动接管 opt-out。
    if let Err(e) = state.db.set_setting(NGINX_AUTO_ADOPT_KEY, "on") {
        tracing::warn!(error = %e, "记录 nginx 自动接管选择失败");
    }

    let inv = scan_now(&state).await;
    Ok(Json(view(&inv, &state)))
}

/// 按组件分派纳管动作。
///
/// 抽出来是为了能直接测「非 nginx 组件即使带 `fix_include` 也不会碰
/// nginx.conf」——HTTP 入口会先做真实环境扫描，单元测试里无法稳定构造。
async fn adopt_component(
    state: &AppState,
    comp: &Component,
    who: &Identity,
    ip: &str,
    fix_include: bool,
    password: Option<&str>,
) -> ApiResult<()> {
    match comp.kind {
        "nginx" => adopt_nginx_with_fix(state, comp, who, ip, fix_include, password).await,
        other => Err(ApiError::BadRequest(format!(
            "暂时只支持纳管 nginx。{other} 面板要么没有写能力（数据库、PHP），\
             要么不需要改配置（Docker 启停容器不写文件）。"
        ))),
    }
}

/// 纳管 nginx；`fix_include` 时允许一次性修改主配置，但每一步都可回滚：
///
/// 1. 再认证——改 nginx.conf 是主配置级变更，不能只靠已登录会话。
/// 2. [`ensure_nginx_include`] 插入 include 行（自带备份 + `nginx -t` 校验）。
/// 3. 纳管失败时用备份恢复 nginx.conf，并把回滚结果附在错误里。
/// 4. 成功时保留备份，并写一条独立的 `env_nginx_include` 审计。
///
/// 启动自动接管不经过这里，永远不修改 nginx.conf。
async fn adopt_nginx_with_fix(
    state: &AppState,
    comp: &Component,
    who: &Identity,
    ip: &str,
    fix_include: bool,
    password: Option<&str>,
) -> ApiResult<()> {
    let include_edit = if fix_include {
        crate::auth::require_reauth(state, who, ip, password, "env.nginx_include").await?;
        ensure_nginx_include(state, comp).await?
    } else {
        None
    };

    match adopt_nginx(state, comp, &who.username, ip, include_edit.as_ref()).await {
        Ok(()) => {
            if let Some(edit) = &include_edit {
                state.db.audit(
                    None,
                    Some(&who.username),
                    Some(ip),
                    "env_nginx_include",
                    Some(&format!(
                        "修改 {}：插入 include conf.d/*.conf;，备份 {}",
                        edit.main.display(),
                        edit.backup.display()
                    )),
                )?;
            }
            Ok(())
        }
        Err(e) => Err(match &include_edit {
            Some(edit) => append_rollback_result(e, rollback_nginx_include(edit)),
            None => e,
        }),
    }
}

/// 纳管元数据：记录 include 实际写到了哪个配置根。
///
/// 卸载脚本只扫描 `/etc/nginx` 与宝塔的默认根；自定义 prefix（如
/// `/opt/nginx/conf`）只能靠这个文件找到。路径固定放在数据目录下，
/// 与站点文件同属 ZaoBot 自己的目录。
fn nginx_include_meta_path(data_dir: &Path) -> PathBuf {
    data_dir.join("nginx").join("zaobot-include-path")
}

/// 删除纳管元数据。文件不存在不算错；其他错误只记日志，不影响解除纳管。
fn remove_nginx_include_metadata(data_dir: &Path) {
    let path = nginx_include_meta_path(data_dir);
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => tracing::warn!(
            path = %path.display(),
            error = %e,
            "删除 nginx 纳管元数据失败；不影响解除纳管"
        ),
    }
}

/// 已有元数据是否可信：第一行 trim 后必须非空且以 `/` 开头。
///
/// 空文件、只有空白、相对路径都算损坏——`install.sh` 会忽略这些值，
/// 自定义 prefix 的 include 就找不到了，需要按纳管记录重写。
fn include_metadata_is_authoritative(content: &str) -> bool {
    content
        .lines()
        .next()
        .map(str::trim)
        .is_some_and(|line| line.starts_with('/'))
}

/// 升级前纳管的 nginx 缺 include 元数据：那时还不写这个文件。
///
/// 缺失时补写；已有内容首行是绝对路径则视为权威、绝不覆盖（可能是用户
/// 手写或新版本记录的更准确路径）。只有内容明确损坏——空文件或首行不是
/// 绝对路径——才按纳管记录重写。读取失败（权限等）只告警、不盲目覆盖。
/// 整个函数 best-effort：任何一步失败都只记日志，不影响扫描。
fn backfill_nginx_include_metadata(state: &AppState) {
    let Ok(Some(row)) = state.db.get_managed("nginx") else {
        return;
    };
    let Some(include) = row.path_list().into_iter().find(|p| p.ends_with(".conf")) else {
        return;
    };

    // 只认绝对路径，且必须是实际存在的文件（软链由 is_file 跟随）。
    // 纳管记录里的其他路径（站点目录等）不在这里处理。
    let include_path = Path::new(&include);
    if !include_path.is_absolute() || !include_path.is_file() {
        return;
    }

    let meta_path = nginx_include_meta_path(&state.cfg.data_dir);
    if meta_path.exists() {
        match std::fs::read_to_string(&meta_path) {
            // 绝对路径是权威记录，不覆盖。
            Ok(content) if include_metadata_is_authoritative(&content) => return,
            // 空文件 / 首行非绝对路径：明确损坏，继续按纳管记录重写。
            Ok(_) => {}
            // 读不到（权限等）不代表内容损坏，盲目覆盖可能丢掉正确记录。
            Err(e) => {
                tracing::warn!(
                    path = %meta_path.display(),
                    error = %e,
                    "读取 nginx 纳管元数据失败；保留原文件，不影响扫描"
                );
                return;
            }
        }
    }

    let parent = match meta_path.parent() {
        Some(p) => p,
        None => return,
    };
    if let Err(e) = std::fs::create_dir_all(parent) {
        tracing::warn!(
            path = %parent.display(),
            error = %e,
            "回填 nginx 纳管元数据失败：建目录失败；忽略，不影响扫描"
        );
        return;
    }
    if let Err(e) = std::fs::write(&meta_path, format!("{include}\n")) {
        tracing::warn!(
            path = %meta_path.display(),
            error = %e,
            "回填 nginx 纳管元数据失败；忽略，不影响扫描"
        );
    }
}

/// 主配置里是否已经有能让 nginx 读取 `{conf_root}/conf.d/00-zaobot.conf` 的 include。
///
/// 只看非注释行（按第一个 `#` 截断），且只认 `include ` 前缀——与纳管
/// 判断保持同一份规则，避免「修复」和「纳管」对同一份文件得出不同结论。
///
/// 仅凭目标里出现 `conf.d` 子串不够：`include .../conf.d/legacy.conf;`
/// （单文件）和 `include .../nginx.d/*.conf;`（别的目录）都不会读取面板文件。
/// 因此对每个目标按 nginx 规则解析（相对路径以 `conf_root` 为前缀），要求：
/// 目录恰为 `{conf_root}/conf.d`，且文件名要么精确等于 `00-zaobot.conf`，
/// 要么是含 `*` 的通配且能匹配 `00-zaobot.conf`。拿不准时返回 false，
/// 让调用方走修复/报错，而不是静默放行。
fn nginx_conf_includes_conf_d(text: &str, conf_root: &str) -> bool {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter_map(|l| l.strip_prefix("include "))
        .any(|p| nginx_include_target_enables_zaobot(p, conf_root))
}

/// 单个 `include` 目标（已去掉注释）是否会读取面板的 `00-zaobot.conf`。
fn nginx_include_target_enables_zaobot(target: &str, conf_root: &str) -> bool {
    let target = target.trim().trim_end_matches(';').trim();
    // nginx 允许给 include 目标加引号。
    let target = target
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .or_else(|| target.strip_prefix('\'').and_then(|t| t.strip_suffix('\'')))
        .unwrap_or(target);
    if target.is_empty() {
        return false;
    }

    // 相对路径按 nginx 前缀（即 config_root）解析。
    let path = if target.starts_with('/') || Path::new(target).is_absolute() {
        PathBuf::from(target)
    } else {
        Path::new(conf_root).join(target)
    };
    let conf_d = Path::new(conf_root).join("conf.d");

    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return false;
    };
    if dir != conf_d {
        return false;
    }
    let name = name.to_string_lossy();
    if name == "00-zaobot.conf" {
        return true;
    }
    name.contains('*') && glob_matches(&name, "00-zaobot.conf")
}

/// 文件名通配是否匹配 `name`；只支持 `*`（任意字符序列），与 nginx
/// 通配 include 中面板文件名所需的最小语义一致。不支持的字符按字面比较，
/// 匹配不上时返回 false。
fn glob_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let mut dp = vec![false; name.len() + 1];
    dp[0] = true;
    for &c in &pattern {
        let mut next = vec![false; name.len() + 1];
        if c == '*' {
            next[0] = dp[0];
            for j in 1..=name.len() {
                next[j] = dp[j] || next[j - 1];
            }
        } else {
            for j in 1..=name.len() {
                next[j] = dp[j - 1] && name[j - 1] == c;
            }
        }
        dp = next;
    }
    dp[name.len()]
}

/// 一次 nginx.conf 修改的记录：回滚、纳管元数据与审计都靠它。
struct NginxIncludeEdit {
    main: PathBuf,
    backup: PathBuf,
    /// 原文件权限；恢复时沿用，避免把 0600 的配置写成 0644。
    mode: u32,
}

/// 在第一个 `http` 块行后插入 `include {config_root}/conf.d/*.conf;`。
///
/// 缩进 = http 行的前导空白 + 4 空格；行尾跟随原文件（有 CRLF 就用 CRLF）。
/// 找不到 http 块返回 `None`——调用方必须报错且不写任何文件。
fn insert_nginx_include(text: &str, config_root: &str) -> Option<String> {
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let include = format!("include {config_root}/conf.d/*.conf;");
    let mut out = String::with_capacity(text.len() + include.len() + 16);
    let mut inserted = false;
    for segment in text.split_inclusive('\n') {
        out.push_str(segment);
        if inserted {
            continue;
        }
        let line = segment.strip_suffix('\n').unwrap_or(segment);
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim_start();
        if !trimmed.starts_with("http") || !trimmed.contains('{') {
            continue;
        }
        let indent: String = line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        // http 行是最后一行且没有换行时，先补一个行尾再插入。
        if !segment.ends_with('\n') {
            out.push_str(eol);
        }
        out.push_str(&indent);
        out.push_str("    ");
        out.push_str(&include);
        out.push_str(eol);
        inserted = true;
    }
    inserted.then_some(out)
}

/// `yyyymmddTHHMMSSZ`（UTC），用于备份文件名。
fn utc_stamp(ts: i64) -> String {
    let p = zaobot_playbook::time::parts(ts);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        p.year, p.month, p.day, p.hour, p.minute, p.second
    )
}

/// 原文件权限；拿不到时退回 0600（至少保证 owner 可读）。
fn config_file_mode(path: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            return meta.permissions().mode() & 0o777;
        }
    }
    #[cfg(not(unix))]
    let _ = path;
    0o600
}

fn set_file_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    let _ = (path, mode);
    Ok(())
}

/// 同目录临时文件 + rename。`create_new` 保证不覆盖任何已有文件，rename
/// 在文件系统层面是原子的——并发的 nginx reload 不会读到半个配置文件。
fn write_conf_atomic(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "nginx.conf".into());
    let token = zaobot_core::auth::generate_token();
    let tmp = parent.join(format!(
        ".{name}.zaobot-tmp-{}",
        &token[..12.min(token.len())]
    ));
    let result = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(content)?;
        f.sync_all()?;
        drop(f);
        set_file_mode(&tmp, mode)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// 在原文件同目录创建 `<main>.zaobot-bak-<UTC 时间戳>` 备份，权限沿用原文件。
/// 同秒重名时追加序号；只用 `create_new`，**绝不覆盖**任何已有文件。
fn create_config_backup(main: &Path, content: &[u8], mode: u32) -> ApiResult<PathBuf> {
    let stamp = utc_stamp(zaobot_playbook::time::now_secs());
    for seq in 0..100u32 {
        let mut name = main
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| "nginx.conf".into());
        name.push(format!(
            ".zaobot-bak-{stamp}{}",
            if seq == 0 {
                String::new()
            } else {
                format!("-{seq}")
            }
        ));
        let candidate = main.with_file_name(name);
        let mut f = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(ApiError::Internal(format!(
                    "创建备份 {} 失败：{e}",
                    candidate.display()
                )));
            }
        };
        let written = f.write_all(content).and_then(|()| f.sync_all());
        drop(f);
        if let Err(e) = written.and_then(|()| set_file_mode(&candidate, mode)) {
            let _ = std::fs::remove_file(&candidate);
            return Err(ApiError::Internal(format!(
                "写备份 {} 失败：{e}",
                candidate.display()
            )));
        }
        return Ok(candidate);
    }
    Err(ApiError::Internal(format!(
        "无法创建 {} 的备份：同名备份过多",
        main.display()
    )))
}

/// nginx 测试输出的有界摘要。输出里只有路径与语法错误，没有口令；
/// 截断到 2000 字节以内，避免把整份配置回显给前端。
fn bounded_nginx_output(stdout: &str, stderr: &str) -> String {
    const MAX: usize = 2000;
    let combined = format!("{stdout}{stderr}");
    let text = combined.trim();
    if text.len() <= MAX {
        return text.to_string();
    }
    let mut end = MAX;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n…（nginx 输出已截断，原始 {} 字节）",
        &text[..end],
        text.len()
    )
}

/// 纳管失败后把 nginx.conf 恢复成备份里的内容（best effort）。
/// 返回值直接拼进错误信息，让用户知道配置是否真的回滚了。
fn rollback_nginx_include(edit: &NginxIncludeEdit) -> String {
    let original = match std::fs::read(&edit.backup) {
        Ok(bytes) => bytes,
        Err(e) => {
            return format!(
                "回滚 nginx.conf 失败：读不到备份 {}：{e}",
                edit.backup.display()
            );
        }
    };
    match write_conf_atomic(&edit.main, &original, edit.mode) {
        Ok(()) => format!(
            "已从备份恢复 {}（纳管失败，配置回到修改前的状态）",
            edit.main.display()
        ),
        Err(e) => format!(
            "回滚 nginx.conf 失败：{e}（原文件备份在 {}，请手工恢复）",
            edit.backup.display()
        ),
    }
}

/// 把回滚结果附到原始错误后面，保留错误的 HTTP 状态。
fn append_rollback_result(err: ApiError, note: String) -> ApiError {
    match err {
        ApiError::BadRequest(m) => ApiError::BadRequest(format!("{m}\n{note}")),
        ApiError::NotFound(m) => ApiError::NotFound(format!("{m}\n{note}")),
        ApiError::Internal(m) => ApiError::Internal(format!("{m}\n{note}")),
        ApiError::Forbidden(m) => ApiError::Forbidden(format!("{m}\n{note}")),
        ApiError::Busy(m) => ApiError::Busy(format!("{m}\n{note}")),
        other => ApiError::Internal(format!("{other:?}\n{note}")),
    }
}

/// 一键修复会插入通配 include `conf.d/*.conf`。如果 `conf.d` 里已经躺着
/// nginx 原本不读的配置，修复等于悄悄启用它们——这是不可接受的副作用。
///
/// 只允许两种情况继续：
/// - 目录不存在（通配无匹配也合法，纳管随后会建目录）
/// - 目录为空，或只有 ZaoBot 自己的 `00-zaobot.conf`（内容含 `ZaoBot`）
///
/// 其他任何条目（文件或目录），以及不是 ZaoBot 生成的 `00-zaobot.conf`，
/// 都在建备份/写文件之前返回 400，文件保持原样。
fn ensure_conf_d_enable_safe(conf_d: &Path, conf_root: &str) -> ApiResult<()> {
    let entries = match std::fs::read_dir(conf_d) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(ApiError::BadRequest(format!(
                "读不到 {}：{e}。文件未修改；请手动在 http 块里加上 \
                 include {conf_root}/conf.d/*.conf;。",
                conf_d.display()
            )));
        }
    };

    for entry in entries {
        let entry = entry.map_err(|e| {
            ApiError::BadRequest(format!(
                "读取 {} 的目录项失败：{e}。文件未修改。",
                conf_d.display()
            ))
        })?;
        let path = entry.path();
        let name = entry.file_name();
        if name.to_string_lossy() == "00-zaobot.conf" {
            match std::fs::read_to_string(&path) {
                // 面板自己的文件：纳管会重写它，修复可以继续。
                Ok(content) if content.contains("ZaoBot") => continue,
                Ok(_) => {
                    return Err(ApiError::BadRequest(format!(
                        "{} 已存在且不是面板生成的。自动修复会插入通配 include，\
                         等于启用这个文件，面板不会这样做。文件未修改；\
                         请手动在 http 块里加上 include {conf_root}/conf.d/*.conf;，\
                         或先处理该文件。",
                        path.display()
                    )));
                }
                Err(e) => {
                    return Err(ApiError::BadRequest(format!(
                        "读不到 {}：{e}。文件未修改。",
                        path.display()
                    )));
                }
            }
        }
        return Err(ApiError::BadRequest(format!(
            "{} 里已有 {}。自动插入 include {conf_root}/conf.d/*.conf; 会把里面\
             原本没被 nginx 读取的配置一并启用，面板不会这样做。文件未修改；\
             请手动在 http 块里加上这一行，或先把 {} 里的现有文件移走。",
            conf_d.display(),
            name.to_string_lossy(),
            conf_d.display()
        )));
    }
    Ok(())
}

/// 在 nginx.conf 的 http 块后插入 ZaoBot 的 conf.d include；已经存在则不动。
///
/// 只在用户显式 `fix_include` 且通过再认证后才会走到这里。顺序固定：
/// 读原文件 → 定位 http 块 → 确认 conf.d 没有会被通配 include 意外启用的
/// 现有配置 → 建备份（绝不覆盖已有备份）→ 原子写入新内容
/// → `nginx -t -c <main>` 校验。校验失败按原子写恢复原内容并返回 400；
/// 备份保留——它是回滚点，也可能是用户事后手工比对的唯一副本。
async fn ensure_nginx_include(
    state: &AppState,
    comp: &Component,
) -> ApiResult<Option<NginxIncludeEdit>> {
    let main = comp
        .main_config
        .clone()
        .ok_or_else(|| ApiError::BadRequest("拿不到 nginx 主配置路径".into()))?;
    let conf_root = comp
        .config_root
        .clone()
        .ok_or_else(|| ApiError::BadRequest("拿不到 nginx 配置根目录".into()))?;
    let bin = comp.binary.clone().unwrap_or_else(|| "nginx".into());
    let main_path = PathBuf::from(&main);

    let original = std::fs::read_to_string(&main_path)
        .map_err(|e| ApiError::BadRequest(format!("读不到 {main}：{e}")))?;
    if nginx_conf_includes_conf_d(&original, &conf_root) {
        return Ok(None);
    }

    let updated = insert_nginx_include(&original, &conf_root).ok_or_else(|| {
        ApiError::BadRequest(format!(
            "{main} 里找不到 http 块（以 http 开头且包含左花括号的行），\
             无法自动插入 include {conf_root}/conf.d/*.conf;。文件未修改；\
             请手动在 http 块里加上这一行后重试。"
        ))
    })?;

    // 通配 include 会读取 conf.d 里的所有文件；修复前必须确认那里没有
    // nginx 原本不读的配置，否则「修复」会变成静默启用别人的配置。
    let conf_d = PathBuf::from(&conf_root).join("conf.d");
    ensure_conf_d_enable_safe(&conf_d, &conf_root)?;

    let mode = config_file_mode(&main_path);
    let backup = create_config_backup(&main_path, original.as_bytes(), mode)?;
    if let Err(e) = write_conf_atomic(&main_path, updated.as_bytes(), mode) {
        return Err(ApiError::Internal(format!(
            "写 {main} 失败：{e}（原文件已备份到 {}）",
            backup.display()
        )));
    }

    let out = state
        .runner
        .run(
            &bin,
            &["-t".into(), "-c".into(), main.clone()],
            std::time::Duration::from_secs(30),
        )
        .await;
    let failure = match &out {
        Ok(o) if o.success() => None,
        Ok(o) => Some(bounded_nginx_output(&o.stdout, &o.stderr)),
        Err(e) => Some(bounded_nginx_output("", &e.to_string())),
    };
    if let Some(detail) = failure {
        let restored = match write_conf_atomic(&main_path, original.as_bytes(), mode) {
            Ok(()) => "已恢复 nginx.conf 的原内容".to_string(),
            Err(re) => format!(
                "恢复原内容失败：{re}（备份在 {}，请手工恢复）",
                backup.display()
            ),
        };
        return Err(ApiError::BadRequest(format!(
            "nginx -t -c {main} 未通过，{restored}：\n{detail}"
        )));
    }

    Ok(Some(NginxIncludeEdit {
        main: main_path,
        backup,
        mode,
    }))
}

/// 纳管 nginx：默认只新增一个 include 文件，不改任何已有文件。
///
/// `include_edit` 是一键修复的结果（[`ensure_nginx_include`]）：主配置已经被
/// 修改并留有备份。这里只负责把它记进纳管元数据；本函数自己从不改
/// nginx.conf。自动接管与普通手动纳管都传 `None`。
///
/// 顺序是有讲究的：
/// 1. 先确认主配置**已经** include 了 `conf.d/*.conf`。没有这一步，后面
///    「写文件 → 校验通过」会给出一个虚假的成功：文件写了，但 nginx 根本不读它。
/// 2. 建 ZaoBot 自己的站点目录（数据目录下，与宿主配置物理隔离）
/// 3. 写 include 文件
/// 4. `nginx -t`；不过就删文件退回原状
/// 5. 记录 include 路径到数据目录（卸载时靠它找到自定义配置根）
/// 6. 落库
async fn adopt_nginx(
    state: &AppState,
    comp: &Component,
    username: &str,
    ip: &str,
    include_edit: Option<&NginxIncludeEdit>,
) -> ApiResult<()> {
    let main = comp
        .main_config
        .clone()
        .ok_or_else(|| ApiError::BadRequest("拿不到 nginx 主配置路径".into()))?;
    let conf_root = comp
        .config_root
        .clone()
        .ok_or_else(|| ApiError::BadRequest("拿不到 nginx 配置根目录".into()))?;
    let bin = comp.binary.clone().unwrap_or_else(|| "nginx".into());

    let text = std::fs::read_to_string(&main)
        .map_err(|e| ApiError::BadRequest(format!("读不到 {main}：{e}")))?;

    // 主配置里必须已经有能读取 {conf_root}/conf.d/00-zaobot.conf 的 include。
    // Debian 默认有，被改过就没有；一键修复路径会先由 ensure_nginx_include 补上。
    if !nginx_conf_includes_conf_d(&text, &conf_root) {
        return Err(ApiError::BadRequest(format!(
            "{main} 里没有能读取 {conf_root}/conf.d/00-zaobot.conf 的 include。\
             纳管依赖这一行——否则写了配置 nginx 也不会读。\n\
             如果已有的是单文件 include（如 {conf_root}/conf.d/legacy.conf）\
             或别的目录（如 nginx.d/*.conf），需要改成：\n\
             include {conf_root}/conf.d/*.conf;\n\
             然后重新扫描再纳管。"
        )));
    }

    let site_root = state.cfg.data_dir.join("nginx");
    let avail = site_root.join("sites-available");
    let enabled = site_root.join("sites-enabled");
    for d in [&avail, &enabled] {
        std::fs::create_dir_all(d)
            .map_err(|e| ApiError::Internal(format!("建目录 {} 失败：{e}", d.display())))?;
    }

    let conf_d = format!("{conf_root}/conf.d");
    std::fs::create_dir_all(&conf_d)
        .map_err(|e| ApiError::Internal(format!("建目录 {conf_d} 失败：{e}")))?;
    let include_file = format!("{conf_d}/00-zaobot.conf");

    // 同名文件已存在但不是面板写的 → 绝不覆盖。用户可能手工建过一个。
    if let Ok(old) = std::fs::read_to_string(&include_file)
        && !old.contains("ZaoBot")
    {
        return Err(ApiError::BadRequest(format!(
            "{include_file} 已存在且不是面板生成的，拒绝覆盖。\
             如果是历史遗留，请先手动删除或改名。"
        )));
    }

    let body = format!(
        "# 由 ZaoBot 生成，删除本文件即可让 ZaoBot 停止接管 nginx。\n\
         # 站点文件在 {}，与系统原有的 sites-available 物理隔离。\n\
         include {}/*.conf;\n",
        avail.display(),
        enabled.display()
    );
    // 自动接管发生在服务启动后，可能和 nginx reload 并发；先写同目录临时文件
    // 再 rename，保证 nginx 读到的永远是完整文件。
    let tmp_include = format!("{include_file}.zaobot-tmp");
    std::fs::write(&tmp_include, body.as_bytes())
        .map_err(|e| ApiError::Internal(format!("写 {tmp_include} 失败：{e}")))?;
    if let Err(e) = std::fs::rename(&tmp_include, &include_file) {
        let _ = std::fs::remove_file(&tmp_include);
        return Err(ApiError::Internal(format!("写入 {include_file} 失败：{e}")));
    }

    // 校验。失败就撤回——留下一个读不到的 include 比没有更糟。
    let out = state
        .runner
        .run(&bin, &["-t".into()], std::time::Duration::from_secs(30))
        .await;

    let failed = match &out {
        Ok(o) if o.success() => None,
        Ok(o) => Some(format!("{}{}", o.stdout, o.stderr)),
        Err(e) => Some(e.to_string()),
    };

    if let Some(err) = failed {
        let _ = std::fs::remove_file(&include_file);
        return Err(ApiError::Internal(format!(
            "nginx -t 未通过，已撤掉 include 文件（系统回到纳管前的状态）：\n{}",
            zaobot_discover::probe::first_line(&err)
        )));
    }

    // 记录 include 的位置，卸载脚本据此找到默认扫描根之外的自定义配置根。
    // 写失败必须回滚 include：否则 nginx 已经加载了 ZaoBot 配置，而卸载时
    // 又不知道它写在哪，会留下一个指向已删除 ZaoBot 目录的 include。
    let meta_path = nginx_include_meta_path(&state.cfg.data_dir);
    if let Err(e) = std::fs::write(&meta_path, format!("{include_file}\n")) {
        let _ = std::fs::remove_file(&meta_path);
        let rolled_back = match std::fs::remove_file(&include_file) {
            Ok(()) => "已撤掉 include 文件".to_string(),
            Err(re) if re.kind() == std::io::ErrorKind::NotFound => {
                "include 文件已不存在".to_string()
            }
            Err(re) => format!("撤回 include 文件失败（{include_file}）：{re}"),
        };
        return Err(ApiError::Internal(format!(
            "写纳管元数据 {} 失败：{e}；{rolled_back}",
            meta_path.display()
        )));
    }

    let note = match include_edit {
        Some(edit) => format!(
            "修改了 nginx.conf：在 http 块插入 include {conf_root}/conf.d/*.conf;，\
             原文件备份在 {}",
            edit.backup.display()
        ),
        None => "只新增 include 文件，未修改 nginx.conf".to_string(),
    };

    let row = ManagedRow {
        id: format!("mg_{}", &zaobot_core::auth::generate_token()[..12]),
        kind: "nginx".into(),
        key: "default".into(),
        paths: json!([site_root.display().to_string(), include_file.clone()]).to_string(),
        meta: json!({
            "config_root": conf_root,
            "main_config": main,
            "version": comp.version,
            "note": note,
        })
        .to_string(),
        created_by: username.to_string(),
        created_at: zaobot_discover::now(),
    };
    if let Err(e) = state.db.upsert_managed(&row) {
        let _ = std::fs::remove_file(&include_file);
        let _ = std::fs::remove_file(&meta_path);
        return Err(e.into());
    }

    state.db.audit(
        None,
        Some(username),
        Some(ip),
        "env_adopt",
        Some(&format!("纳管 nginx，include={include_file}")),
    )?;
    tracing::info!(include = %include_file, "nginx 已纳管");

    Ok(())
}

/// 解除纳管：删掉 include 文件，**不删站点文件**。
///
/// 站点是用户的数据，解除纳管只是「面板不再管它」，不是「把站删了」。
///
/// 也**不删除** nginx.conf 里由一键修复插入的 `include .../conf.d/*.conf;` 行：
/// 自动编辑主配置的逆向操作风险高于收益（用户可能已经手工调整过），
/// 需要时由用户自行删除；对应的 `.zaobot-bak-*` 备份同样保留。
pub async fn release(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Json(req): Json<AdoptReq>,
) -> ApiResult<impl IntoResponse> {
    let row = state
        .db
        .get_managed(&req.kind)?
        .ok_or_else(|| ApiError::NotFound(format!("{} 的纳管记录", req.kind)))?;

    if req.kind == "nginx" {
        let include_file = row.path_list().into_iter().find(|p| p.ends_with(".conf"));
        if let Some(f) = include_file
            && std::path::Path::new(&f).exists()
        {
            std::fs::remove_file(&f)
                .map_err(|e| ApiError::Internal(format!("删除 {f} 失败：{e}")))?;
            // 删完再校一次：万一有站点文件本身有语法错，用户得知道
            if let Some(bin) = snapshot(&state)
                .await
                .get("nginx")
                .and_then(|c| c.binary.clone())
            {
                let out = state
                    .runner
                    .run(&bin, &["-t".into()], std::time::Duration::from_secs(30))
                    .await;
                if let Ok(o) = &out
                    && !o.success()
                {
                    tracing::warn!("解除纳管后 nginx -t 不通过，可能是原有配置的问题");
                }
            }
        }
        // 元数据只是 include 的位置索引，解除纳管后没有用途。即使 include
        // 已经不在了也清理一次；删除失败只记日志，不影响解除纳管。
        remove_nginx_include_metadata(&state.cfg.data_dir);
    }

    state.db.delete_managed(&req.kind)?;
    if req.kind == "nginx"
        && let Err(e) = state.db.set_setting(NGINX_AUTO_ADOPT_KEY, "off")
    {
        tracing::warn!(error = %e, "记录 nginx 自动接管 opt-out 失败；下次启动可能重新接管");
    }
    state.db.audit(
        None,
        Some(&who.username),
        Some(&ip),
        "env_release",
        Some(&format!("解除纳管 {}（站点文件保留）", req.kind)),
    )?;

    let inv = scan_now(&state).await;
    Ok(Json(view(&inv, &state)))
}

/// 给前端的视图。多带三样东西：写入边界、每个组件的可执行动作、以及数据目录。
fn view(inv: &Inventory, state: &AppState) -> Value {
    let o = state.engine.ownership();
    json!({
        "scanned_at": inv.scanned_at,
        "hostname": inv.hostname,
        "distro": inv.distro,
        "init": inv.init,
        "kernel": inv.kernel,
        "pending": o.is_pending(),
        "boundary": {
            "writable": o.zaobot_roots().iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            "blocked": o.host_roots().iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        },
        "components": components_json(inv),
    })
}

/// 组件列表的 JSON。
///
/// 抽出来是为了能测：`view` 要 `&AppState`，而「每个字段都透出去了吗」这个问题
/// 只跟 `Inventory` 有关。
fn components_json(inv: &Inventory) -> Vec<Value> {
    inv.components
        .iter()
        .map(|c| {
            json!({
                "kind": c.kind,
                "label": c.label,
                "present": c.present,
                "running": c.running,
                "version": c.version,
                "config_root": c.config_root,
                "main_config": c.main_config,
                // 站点清单目录：导入功能靠它列「宿主上有哪些站可以导入」。
                // 漏了这个字段，前端能看见 notes 里那句「站点清单目录：…」，
                // 但拿不到可以传给 preview 的值——有数据却不可用。
                "site_dir": c.site_dir,
                "managed": matches!(c.managed, Managed::ZaoBot),
                "summary": c.summary,
                "items": c.items,
                "notes": c.notes,
                "zaobot_paths": c.zaobot_paths,
                "can": c.can,
                "cannot": c.cannot,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_tools::{CmdOutput, MockRunner};

    /// 纳管前的边界：`/etc/nginx` 该是禁区。
    #[test]
    fn host_roots_include_present_component_config_dirs() {
        use zaobot_discover::Component;

        let mut c = Component::absent("nginx", "Nginx");
        c.present = true;
        c.config_paths = vec!["/etc/nginx".into()];
        c.zaobot_paths = vec![];

        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![c],
        };
        assert_eq!(inv.host_roots(), vec!["/etc/nginx"]);
        assert!(inv.zaobot_roots().is_empty());

        let o = Ownership::with_roots(inv.zaobot_roots(), inv.host_roots());
        assert!(!o.check("/etc/nginx/nginx.conf").is_allowed());
    }

    /// 组件 JSON 必须带 `site_dir`。
    ///
    /// 这个字段曾经只填进了 `Component`、没进 `view()` 的手工 JSON——
    /// 结果前端能在 notes 里读到「站点清单目录：/etc/nginx/sites-enabled」，
    /// 却拿不到可以传给导入预览的值。**有数据但不可用，比没有更让人困惑**：
    /// 用户看得见那个路径，却不知道为什么导入列表是空的。
    #[test]
    fn component_json_exposes_site_dir() {
        use zaobot_discover::Component;

        let mut c = Component::absent("nginx", "Nginx");
        c.present = true;
        c.site_dir = Some("/etc/nginx/sites-enabled".into());
        c.main_config = Some("/etc/nginx/nginx.conf".into());

        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![c],
        };

        let comp = &components_json(&inv)[0];
        assert_eq!(comp["site_dir"], "/etc/nginx/sites-enabled");
        assert_eq!(comp["main_config"], "/etc/nginx/nginx.conf");
    }

    /// 未安装的组件不该占住路径。
    #[test]
    fn absent_component_does_not_reserve_paths() {
        use zaobot_discover::Component;

        let mut c = Component::absent("nginx", "Nginx");
        c.config_paths = vec!["/etc/nginx".into()];
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![c],
        };
        assert!(inv.host_roots().is_empty(), "没装的组件不能占路");
    }

    /// 纳管后必须留下 include 的绝对路径记录；release 删除 include 时一并清掉。
    ///
    /// 自定义配置根（不是 /etc/nginx）正是这个元数据存在的理由：卸载脚本
    /// 只扫默认目录，找不到 include 就会留下指向已删除 ZaoBot 目录的配置。
    #[tokio::test]
    async fn adopt_nginx_records_include_path_and_release_cleans_it() {
        use std::sync::Arc;
        use zaobot_core::model::Identity;
        use zaobot_discover::Component;
        use zaobot_tools::MockRunner;

        let cfg = zaobot_core::config::test_config("env-adopt-meta");
        cfg.ensure_dirs().unwrap();
        let conf_root = cfg.data_dir.join("host-nginx");
        std::fs::create_dir_all(conf_root.join("conf.d")).unwrap();
        let main = conf_root.join("nginx.conf");
        std::fs::write(
            &main,
            format!(
                "events {{}}\nhttp {{\n    include {}/conf.d/*.conf;\n}}\n",
                conf_root.display()
            ),
        )
        .unwrap();

        let db = zaobot_core::Db::open_memory().unwrap();
        let state = crate::state::AppState::for_test(cfg, db)
            .with_runner(Arc::new(MockRunner::new().stub_ok("nginx", "")));

        let mut comp = Component::absent("nginx", "Nginx");
        comp.present = true;
        comp.config_root = Some(conf_root.display().to_string());
        comp.main_config = Some(main.display().to_string());
        comp.binary = Some("nginx".into());

        adopt_nginx(&state, &comp, "admin", "127.0.0.1", None)
            .await
            .unwrap();

        let include = conf_root.join("conf.d").join("00-zaobot.conf");
        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        assert!(include.exists(), "include 应写入临时配置根");
        assert!(meta.exists(), "纳管后应记录 include 路径");
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display())
        );

        let row = state
            .db
            .get_managed("nginx")
            .unwrap()
            .expect("应有纳管记录");
        assert!(
            row.path_list()
                .iter()
                .any(|p| p == &include.display().to_string())
        );

        release(
            State(state.clone()),
            AuthUser(Identity {
                user_id: 1,
                username: "admin".into(),
                must_change_password: false,
            }),
            ClientIp("127.0.0.1".into()),
            Json(AdoptReq {
                kind: "nginx".into(),
                fix_include: false,
                password: None,
            }),
        )
        .await
        .unwrap();

        assert!(!include.exists(), "release 应删除 include");
        assert!(!meta.exists(), "release 应清掉纳管元数据");
        assert!(state.db.get_managed("nginx").unwrap().is_none());
        assert_eq!(
            state
                .db
                .get_setting(NGINX_AUTO_ADOPT_KEY)
                .unwrap()
                .as_deref(),
            Some("off"),
            "手动解除纳管必须持久化 opt-out，避免下次启动自动重新接管"
        );
    }

    /// 安装/启动时自动接管 nginx：写 include、落库；已纳管不再重复。
    #[tokio::test]
    async fn auto_adopt_nginx_writes_include_and_skips_already_managed() {
        use std::sync::Arc;
        use zaobot_discover::{Component, Inventory, Managed};
        use zaobot_tools::MockRunner;

        let cfg = zaobot_core::config::test_config("env-auto-adopt");
        cfg.ensure_dirs().unwrap();
        let conf_root = cfg.data_dir.join("host-nginx");
        std::fs::create_dir_all(conf_root.join("conf.d")).unwrap();
        let main = conf_root.join("nginx.conf");
        std::fs::write(
            &main,
            format!(
                "events {{}}
http {{
    include {}/conf.d/*.conf;
}}
",
                conf_root.display()
            ),
        )
        .unwrap();

        let db = zaobot_core::Db::open_memory().unwrap();
        let state = crate::state::AppState::for_test(cfg, db)
            .with_runner(Arc::new(MockRunner::new().stub_ok("nginx", "")));

        let mut comp = Component::absent("nginx", "Nginx");
        comp.present = true;
        comp.config_root = Some(conf_root.display().to_string());
        comp.main_config = Some(main.display().to_string());
        comp.binary = Some("nginx".into());

        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![comp.clone()],
        };
        assert!(auto_adopt_nginx_with(&state, &inv).await.unwrap());
        let include = conf_root.join("conf.d").join("00-zaobot.conf");
        assert!(include.exists(), "自动接管应写入 include");
        assert!(
            state.db.get_managed("nginx").unwrap().is_some(),
            "自动接管应落库"
        );

        let mut managed = comp;
        managed.managed = Managed::ZaoBot;
        let inv_managed = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![managed],
        };
        assert!(
            !auto_adopt_nginx_with(&state, &inv_managed).await.unwrap(),
            "已纳管时不应重复接管"
        );
    }

    /// 显式解除纳管后，即使发现未纳管 nginx 也不能自动重新接管。
    #[tokio::test]
    async fn auto_adopt_nginx_respects_release_opt_out() {
        use std::sync::Arc;
        use zaobot_discover::{Component, Inventory};
        use zaobot_tools::MockRunner;

        let cfg = zaobot_core::config::test_config("env-auto-optout");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let state = crate::state::AppState::for_test(cfg, db)
            .with_runner(Arc::new(MockRunner::new().stub_ok("nginx", "")));
        state.db.set_setting(NGINX_AUTO_ADOPT_KEY, "off").unwrap();
        let mut comp = Component::absent("nginx", "Nginx");
        comp.present = true;
        comp.config_root = Some("/tmp/none".into());
        comp.main_config = Some("/tmp/none/nginx.conf".into());
        comp.binary = Some("nginx".into());
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![comp],
        };
        assert!(!auto_adopt_nginx_with(&state, &inv).await.unwrap());
        assert!(state.db.get_managed("nginx").unwrap().is_none());
    }

    /// 没有 nginx 时自动接管是 no-op，不写任何文件、不落库。
    #[tokio::test]
    async fn auto_adopt_nginx_is_noop_when_absent() {
        use std::sync::Arc;
        use zaobot_discover::{Component, Inventory};
        use zaobot_tools::MockRunner;

        let cfg = zaobot_core::config::test_config("env-auto-absent");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let state =
            crate::state::AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new()));
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![Component::absent("nginx", "Nginx")],
        };
        assert!(!auto_adopt_nginx_with(&state, &inv).await.unwrap());
        assert!(state.db.get_managed("nginx").unwrap().is_none());
    }

    /// 元数据写失败时，刚写的 include 必须撤回，且不能落库——
    /// 否则 nginx 已加载 ZaoBot 配置，卸载却不知道文件在哪。
    #[tokio::test]
    async fn adopt_nginx_rolls_back_include_when_metadata_write_fails() {
        use std::sync::Arc;
        use zaobot_discover::Component;
        use zaobot_tools::MockRunner;

        let cfg = zaobot_core::config::test_config("env-adopt-meta-fail");
        cfg.ensure_dirs().unwrap();
        // 用一个同名目录占住元数据路径，让 std::fs::write 必然失败。
        std::fs::create_dir_all(nginx_include_meta_path(&cfg.data_dir)).unwrap();

        let conf_root = cfg.data_dir.join("host-nginx");
        std::fs::create_dir_all(conf_root.join("conf.d")).unwrap();
        let main = conf_root.join("nginx.conf");
        std::fs::write(
            &main,
            format!(
                "events {{}}\nhttp {{\n    include {}/conf.d/*.conf;\n}}\n",
                conf_root.display()
            ),
        )
        .unwrap();

        let db = zaobot_core::Db::open_memory().unwrap();
        let state = crate::state::AppState::for_test(cfg, db)
            .with_runner(Arc::new(MockRunner::new().stub_ok("nginx", "")));

        let mut comp = Component::absent("nginx", "Nginx");
        comp.present = true;
        comp.config_root = Some(conf_root.display().to_string());
        comp.main_config = Some(main.display().to_string());
        comp.binary = Some("nginx".into());

        let err = adopt_nginx(&state, &comp, "admin", "127.0.0.1", None)
            .await
            .unwrap_err();
        assert!(
            matches!(err, ApiError::Internal(_)),
            "元数据写失败应返回 Internal：{err:?}"
        );

        let include = conf_root.join("conf.d").join("00-zaobot.conf");
        assert!(!include.exists(), "元数据写失败后必须撤回 include");
        assert!(
            state.db.get_managed("nginx").unwrap().is_none(),
            "回滚后不能留下纳管记录"
        );
    }

    // ---------- 回填升级前的 nginx 纳管元数据 ----------

    /// 回填测试的状态：临时数据目录 + 内存库。
    fn backfill_state(name: &str) -> crate::state::AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        crate::state::AppState::for_test(cfg, db)
    }

    /// 造一条 nginx 纳管记录（`path_list` 只认 JSON 数组）。
    fn nginx_row(paths: Vec<String>) -> ManagedRow {
        ManagedRow {
            id: "mg_backfill".into(),
            kind: "nginx".into(),
            key: "default".into(),
            paths: json!(paths).to_string(),
            meta: "{}".into(),
            created_by: "admin".into(),
            created_at: zaobot_discover::now(),
        }
    }

    /// 升级前纳管的记录没有元数据：扫描前的回填必须补上 include 的绝对路径。
    #[test]
    fn backfill_writes_include_metadata_for_pre_upgrade_adoption() {
        let state = backfill_state("env-backfill-write");
        let include = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        std::fs::create_dir_all(include.parent().unwrap()).unwrap();
        std::fs::write(&include, "# zaobot\n").unwrap();

        let site_root = state.cfg.data_dir.join("nginx").join("sites-enabled");
        state
            .db
            .upsert_managed(&nginx_row(vec![
                site_root.display().to_string(),
                include.display().to_string(),
            ]))
            .unwrap();

        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        assert!(!meta.exists(), "回填前不应有元数据");

        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display())
        );

        // 每次扫描都会调用，必须幂等。
        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display())
        );
    }

    /// 已有元数据首行是绝对路径时，可能是用户手写或新版本记录的更准确路径，
    /// 回填绝不覆盖。
    #[test]
    fn backfill_never_overwrites_existing_metadata() {
        let state = backfill_state("env-backfill-keep");
        let include = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        std::fs::create_dir_all(include.parent().unwrap()).unwrap();
        std::fs::write(&include, "# zaobot\n").unwrap();
        state
            .db
            .upsert_managed(&nginx_row(vec![include.display().to_string()]))
            .unwrap();

        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        let authoritative = "/opt/nginx/conf/conf.d/00-zaobot.conf\n";
        std::fs::write(&meta, authoritative).unwrap();

        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            authoritative,
            "回填不能覆盖已有元数据"
        );
    }

    /// 空元数据（install.sh 会忽略）属于明确损坏：按纳管记录重写。
    #[test]
    fn backfill_repairs_empty_metadata() {
        let state = backfill_state("env-backfill-empty-meta");
        let include = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        std::fs::create_dir_all(include.parent().unwrap()).unwrap();
        std::fs::write(&include, "# zaobot\n").unwrap();
        state
            .db
            .upsert_managed(&nginx_row(vec![include.display().to_string()]))
            .unwrap();

        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        std::fs::write(&meta, "").unwrap();

        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display())
        );

        // 修复后首行已是绝对路径，再回填保持不变。
        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display())
        );
    }

    /// 相对路径元数据同样会被 install.sh 忽略，回填应重写成绝对路径。
    #[test]
    fn backfill_repairs_relative_metadata() {
        let state = backfill_state("env-backfill-relative-meta");
        let include = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        std::fs::create_dir_all(include.parent().unwrap()).unwrap();
        std::fs::write(&include, "# zaobot\n").unwrap();
        state
            .db
            .upsert_managed(&nginx_row(vec![include.display().to_string()]))
            .unwrap();

        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        std::fs::write(&meta, "conf.d/00-zaobot.conf\n").unwrap();

        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display())
        );
    }

    /// 判据只看第一行：首行绝对路径（允许两侧空白）保留；
    /// 首行为空时，即使第二行是绝对路径也算损坏。
    #[test]
    fn backfill_judges_metadata_by_first_line_only() {
        let state = backfill_state("env-backfill-first-line");
        let include = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        std::fs::create_dir_all(include.parent().unwrap()).unwrap();
        std::fs::write(&include, "# zaobot\n").unwrap();
        state
            .db
            .upsert_managed(&nginx_row(vec![include.display().to_string()]))
            .unwrap();

        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        let authoritative = "  /opt/nginx/conf.d/00-zaobot.conf  \n# note\n";
        std::fs::write(&meta, authoritative).unwrap();
        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            authoritative,
            "首行 trim 后是绝对路径就应保留"
        );

        std::fs::write(&meta, "\n/opt/nginx/conf.d/00-zaobot.conf\n").unwrap();
        backfill_nginx_include_metadata(&state);
        assert_eq!(
            std::fs::read_to_string(&meta).unwrap(),
            format!("{}\n", include.display()),
            "首行为空属于损坏，应重写"
        );
    }

    /// 元数据损坏但纳管记录里没有可用的 include 时，不修复也不编造内容。
    #[test]
    fn backfill_does_not_repair_corrupt_metadata_without_usable_include() {
        let state = backfill_state("env-backfill-corrupt-noinclude");
        let meta = nginx_include_meta_path(&state.cfg.data_dir);
        std::fs::create_dir_all(meta.parent().unwrap()).unwrap();
        let corrupt = "conf.d/00-zaobot.conf\n";
        std::fs::write(&meta, corrupt).unwrap();

        // include 文件不存在。
        let missing = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        state
            .db
            .upsert_managed(&nginx_row(vec![missing.display().to_string()]))
            .unwrap();
        backfill_nginx_include_metadata(&state);
        assert_eq!(std::fs::read_to_string(&meta).unwrap(), corrupt);

        // include 是相对路径。
        state
            .db
            .upsert_managed(&nginx_row(vec!["conf.d/00-zaobot.conf".into()]))
            .unwrap();
        backfill_nginx_include_metadata(&state);
        assert_eq!(std::fs::read_to_string(&meta).unwrap(), corrupt);
    }

    /// 找不到可用的 include 文件时不写元数据：不存在、相对路径、目录都不算。
    #[test]
    fn backfill_skips_unusable_include_paths() {
        let state = backfill_state("env-backfill-skip");
        let meta = nginx_include_meta_path(&state.cfg.data_dir);

        let missing = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("00-zaobot.conf");
        state
            .db
            .upsert_managed(&nginx_row(vec![missing.display().to_string()]))
            .unwrap();
        backfill_nginx_include_metadata(&state);
        assert!(!meta.exists(), "include 不存在时不应写元数据");

        state
            .db
            .upsert_managed(&nginx_row(vec!["conf.d/00-zaobot.conf".into()]))
            .unwrap();
        backfill_nginx_include_metadata(&state);
        assert!(!meta.exists(), "相对路径不应写元数据");

        let dir_conf = state
            .cfg
            .data_dir
            .join("host-nginx")
            .join("conf.d")
            .join("dir.conf");
        std::fs::create_dir_all(&dir_conf).unwrap();
        state
            .db
            .upsert_managed(&nginx_row(vec![dir_conf.display().to_string()]))
            .unwrap();
        backfill_nginx_include_metadata(&state);
        assert!(!meta.exists(), "目录不应写元数据");
    }

    /// 没有 nginx 纳管记录（从未纳管，或已解除纳管）时回填是空操作。
    #[test]
    fn backfill_does_nothing_without_managed_row() {
        let state = backfill_state("env-backfill-norow");
        backfill_nginx_include_metadata(&state);
        assert!(!nginx_include_meta_path(&state.cfg.data_dir).exists());
    }

    // ---------- 一键修复 nginx.conf 的 include ----------

    const ADMIN_PASSWORD: &str = "Admin-12345";

    fn fix_state(name: &str, runner: Arc<MockRunner>) -> crate::state::AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        db.create_user(
            "admin",
            &zaobot_core::auth::hash_password(ADMIN_PASSWORD).unwrap(),
            false,
        )
        .unwrap();
        crate::state::AppState::for_test(cfg, db).with_runner(runner)
    }

    fn admin() -> Identity {
        Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        }
    }

    fn nginx_comp(conf_root: &Path, main: &Path) -> Component {
        let mut comp = Component::absent("nginx", "Nginx");
        comp.present = true;
        comp.config_root = Some(conf_root.display().to_string());
        comp.main_config = Some(main.display().to_string());
        comp.binary = Some("nginx".into());
        comp
    }

    fn write_main(dir: &Path, text: &str) -> PathBuf {
        std::fs::create_dir_all(dir.join("conf.d")).unwrap();
        let main = dir.join("nginx.conf");
        std::fs::write(&main, text).unwrap();
        main
    }

    fn backup_files(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().contains(".zaobot-bak-"))
                    .unwrap_or(false)
            })
            .collect()
    }

    #[test]
    fn adopt_req_accepts_fix_include_and_password() {
        let plain: AdoptReq = serde_json::from_value(json!({"kind": "nginx"})).unwrap();
        assert!(!plain.fix_include);
        assert!(plain.password.is_none());

        let fix: AdoptReq = serde_json::from_value(json!({
            "kind": "nginx",
            "fix_include": true,
            "password": "pw",
        }))
        .unwrap();
        assert!(fix.fix_include);
        assert_eq!(fix.password.as_deref(), Some("pw"));

        assert!(
            serde_json::from_value::<AdoptReq>(json!({"kind": "nginx", "bogus": 1})).is_err(),
            "deny_unknown_fields 必须保留"
        );
    }

    /// 插入逻辑：行尾跟随 CRLF，缩进 = 原行前导空白 + 4 空格。
    #[test]
    fn insert_nginx_include_preserves_crlf_and_indent() {
        let text = "events {}\r\nhttp{\r\n\tserver {}\r\n}\r\n";
        let out = insert_nginx_include(text, "/etc/nginx").unwrap();
        assert_eq!(
            out,
            "events {}\r\nhttp{\r\n    include /etc/nginx/conf.d/*.conf;\r\n\tserver {}\r\n}\r\n"
        );
        assert!(
            insert_nginx_include("events {}\n", "/etc/nginx").is_none(),
            "没有 http 块时不能返回修改后的内容"
        );
    }

    /// 插入后的主配置必须被判为“已启用”，否则一键修复不幂等。
    #[test]
    fn insert_nginx_include_is_idempotent() {
        let text = "events {}\nhttp {\n}\n";
        let out = insert_nginx_include(text, "/etc/nginx").unwrap();
        assert!(nginx_conf_includes_conf_d(&out, "/etc/nginx"));
    }

    /// 判定只看“nginx 会不会读 {conf_root}/conf.d/00-zaobot.conf”：
    /// 单文件、别的目录、注释都不算；conf.d 下的通配或精确面板文件才算。
    #[test]
    fn nginx_conf_includes_conf_d_requires_zaobot_file() {
        let root = "/etc/nginx";
        let cases = [
            // 单文件 include 别的配置：nginx 不读 00-zaobot.conf。
            (
                "events {}\nhttp {\n    include /etc/nginx/conf.d/legacy.conf;\n}\n",
                false,
            ),
            // 别的目录的通配。
            (
                "events {}\nhttp {\n    include /www/server/nginx/conf/nginx.d/*.conf;\n}\n",
                false,
            ),
            // 绝对路径的 conf.d 通配。
            (
                "events {}\nhttp {\n    include /etc/nginx/conf.d/*.conf;\n}\n",
                true,
            ),
            // 相对路径按 nginx 前缀（config_root）解析。
            ("events {}\nhttp {\n    include conf.d/*.conf;\n}\n", true),
            // 注释掉的 include 不算。
            (
                "events {}\nhttp {\n    # include /etc/nginx/conf.d/*.conf;\n}\n",
                false,
            ),
            // 精确 include 面板文件：也生效。
            (
                "events {}\nhttp {\n    include /etc/nginx/conf.d/00-zaobot.conf;\n}\n",
                true,
            ),
            // 通配匹配不到 00-zaobot.conf。
            (
                "events {}\nhttp {\n    include /etc/nginx/conf.d/*.upstream;\n}\n",
                false,
            ),
            // 空文本。
            ("", false),
        ];
        for (text, expected) in cases {
            assert_eq!(
                nginx_conf_includes_conf_d(text, root),
                expected,
                "text={text:?}"
            );
        }
    }

    /// 缺 include 时：再认证 → 在 http 块后插入 → 备份 → `nginx -t -c`
    /// → 纳管；备份路径进 note 与独立审计。
    #[tokio::test]
    async fn fix_include_inserts_after_http_block_and_adopts() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-insert", runner.clone());
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "user www-data;\nevents {}\nhttp {\n    sendfile on;\n}\n";
        let main = write_main(&conf_root, original);
        let comp = nginx_comp(&conf_root, &main);

        // 错误口令：400，且一个字节都不动。
        let err = adopt_nginx_with_fix(&st, &comp, &admin(), "127.0.0.1", true, Some("wrong"))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthFailed), "{err:?}");
        assert_eq!(std::fs::read_to_string(&main).unwrap(), original);
        assert!(backup_files(&conf_root).is_empty(), "再认证失败不能建备份");

        // 缺口令同样拒绝。
        let err = adopt_nginx_with_fix(&st, &comp, &admin(), "127.0.0.1", true, None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::ReauthRequired), "{err:?}");

        adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap();

        let expected = format!(
            "user www-data;\nevents {{}}\nhttp {{\n    include {}/conf.d/*.conf;\n    sendfile on;\n}}\n",
            conf_root.display()
        );
        assert_eq!(
            std::fs::read_to_string(&main).unwrap(),
            expected,
            "include 应插在 http 块行之后、原内容之前"
        );

        let backups = backup_files(&conf_root);
        assert_eq!(backups.len(), 1, "应恰好有一个备份：{backups:?}");
        assert_eq!(
            std::fs::read_to_string(&backups[0]).unwrap(),
            original,
            "备份必须是原文件"
        );

        let calls = runner.calls();
        assert!(
            calls
                .iter()
                .any(|c| c == &format!("nginx -t -c {}", main.display())),
            "修复后必须用固定 argv 校验：{calls:?}"
        );
        assert!(
            calls.iter().any(|c| c == "nginx -t"),
            "纳管自身还会再校验一次：{calls:?}"
        );

        let include = conf_root.join("conf.d").join("00-zaobot.conf");
        assert!(include.exists(), "纳管应写 include 文件");

        let row = st.db.get_managed("nginx").unwrap().expect("应落库");
        let meta: Value = serde_json::from_str(&row.meta).unwrap();
        let note = meta["note"].as_str().unwrap();
        assert!(note.contains("nginx.conf"), "{note}");
        assert!(note.contains("zaobot-bak"), "{note}");

        let audits = st.db.recent_audit(10).unwrap();
        assert!(
            audits.iter().any(|a| a.action == "env_adopt"),
            "原有 env_adopt 审计不能少"
        );
        let include_audit = audits
            .iter()
            .find(|a| a.action == "env_nginx_include")
            .expect("应写 env_nginx_include 审计");
        assert_eq!(include_audit.username.as_deref(), Some("admin"));
        assert_eq!(include_audit.ip.as_deref(), Some("127.0.0.1"));
        assert!(
            include_audit
                .detail
                .as_deref()
                .unwrap_or("")
                .contains("zaobot-bak"),
            "审计必须带备份路径：{:?}",
            include_audit.detail
        );
    }

    /// 已经有 conf.d include：不改、不备份，纳管照常进行。
    #[tokio::test]
    async fn fix_include_is_noop_when_conf_d_already_included() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-present", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = format!(
            "events {{}}\nhttp {{\n    include {}/conf.d/*.conf;\n}}\n",
            conf_root.display()
        );
        let main = write_main(&conf_root, &original);
        let comp = nginx_comp(&conf_root, &main);

        adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read_to_string(&main).unwrap(),
            original,
            "已有 include 时主配置不能变"
        );
        assert!(backup_files(&conf_root).is_empty(), "不应创建备份");

        let row = st.db.get_managed("nginx").unwrap().expect("纳管应继续");
        let meta: Value = serde_json::from_str(&row.meta).unwrap();
        assert_eq!(meta["note"], "只新增 include 文件，未修改 nginx.conf");
        assert!(
            !st.db
                .recent_audit(10)
                .unwrap()
                .iter()
                .any(|a| a.action == "env_nginx_include"),
            "没有修改就没有 env_nginx_include 审计"
        );
    }

    /// 没有 http 块：400，文件一个字节都不动，也不建备份、不纳管。
    #[tokio::test]
    async fn fix_include_without_http_block_is_rejected_and_writes_nothing() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-nohttp", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "user www-data;\nevents {}\n";
        let main = write_main(&conf_root, original);
        let comp = nginx_comp(&conf_root, &main);

        let err = adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m.contains("http")),
            "{err:?}"
        );
        assert_eq!(std::fs::read_to_string(&main).unwrap(), original);
        assert!(backup_files(&conf_root).is_empty());
        assert!(st.db.get_managed("nginx").unwrap().is_none());
        assert!(!conf_root.join("conf.d").join("00-zaobot.conf").exists());
    }

    /// `nginx -t -c` 失败：按原字节恢复，错误说明已恢复，且不继续纳管。
    #[tokio::test]
    async fn fix_include_restores_config_when_nginx_test_fails() {
        let runner = Arc::new(MockRunner::new().stub_args(
            "nginx",
            &["-t", "-c"],
            CmdOutput::fail(1, "x".repeat(5000)),
        ));
        let st = fix_state("env-fix-nt-fail", runner.clone());
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let comp = nginx_comp(&conf_root, &main);

        let err = adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap_err();
        match &err {
            ApiError::BadRequest(m) => {
                assert!(m.contains("恢复"), "错误必须说明已恢复：{m}");
                assert!(m.contains("已截断"), "超长输出必须被截断：{}", m.len());
                assert!(m.len() < 3000, "输出必须有界：{}", m.len());
            }
            other => panic!("应为 400：{other:?}"),
        }
        assert_eq!(
            std::fs::read(&main).unwrap(),
            original.as_bytes(),
            "必须按字节恢复原内容"
        );
        assert_eq!(backup_files(&conf_root).len(), 1, "备份应保留");
        assert!(
            st.db.get_managed("nginx").unwrap().is_none(),
            "校验失败不能落库"
        );
        assert!(
            !conf_root.join("conf.d").join("00-zaobot.conf").exists(),
            "校验失败不能继续纳管"
        );
        assert_eq!(runner.calls().len(), 1, "只应执行一次校验命令");
    }

    /// 修改主配置后纳管失败：从备份回滚 nginx.conf，错误里带回滚结果。
    #[tokio::test]
    async fn fix_include_rolls_back_config_when_adopt_fails() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-adopt-fail", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        // 用同名目录占住元数据路径：adopt_nginx 写完 include 后会在这一步失败，
        // 以验证「主配置已被修改但纳管失败」的回滚路径。
        std::fs::create_dir_all(nginx_include_meta_path(&st.cfg.data_dir)).unwrap();
        let comp = nginx_comp(&conf_root, &main);

        let err = adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap_err();
        match &err {
            ApiError::Internal(m) => {
                assert!(m.contains("已从备份恢复"), "错误必须带回滚结果：{m}");
                assert!(m.contains("纳管元数据"), "原始错误不能丢：{m}");
            }
            other => panic!("应为 500：{other:?}"),
        }
        assert_eq!(
            std::fs::read_to_string(&main).unwrap(),
            original,
            "纳管失败必须回滚 nginx.conf"
        );
        assert_eq!(backup_files(&conf_root).len(), 1);
        assert!(
            !conf_root.join("conf.d").join("00-zaobot.conf").exists(),
            "纳管失败应撤掉 include 文件"
        );
        assert!(st.db.get_managed("nginx").unwrap().is_none());
    }

    /// conf.d 里已有无关配置：通配 include 会偷偷启用它们 → 400 且不写、
    /// 不备份、不跑 nginx -t。
    #[tokio::test]
    async fn fix_include_refuses_to_enable_unrelated_conf_d_entries() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-conf-d-unrelated", runner.clone());
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        std::fs::write(conf_root.join("conf.d").join("other.conf"), "server {}\n").unwrap();
        let comp = nginx_comp(&conf_root, &main);

        let err = adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap_err();
        match &err {
            ApiError::BadRequest(m) => {
                assert!(m.contains("一并启用"), "必须说明会启用现有配置：{m}");
                assert!(m.contains("手动"), "必须给出人工替代方案：{m}");
                assert!(m.contains("other.conf"), "必须点名现有条目：{m}");
            }
            other => panic!("应为 400：{other:?}"),
        }
        assert_eq!(std::fs::read_to_string(&main).unwrap(), original);
        assert!(backup_files(&conf_root).is_empty(), "拒绝时不能建备份");
        assert!(
            runner.calls().is_empty(),
            "拒绝时不能调用 nginx -t：{:?}",
            runner.calls()
        );
        assert!(st.db.get_managed("nginx").unwrap().is_none());
    }

    /// conf.d 是空目录：通配 include 无匹配，修复继续。
    #[tokio::test]
    async fn fix_include_allows_empty_conf_d() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-conf-d-empty", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let comp = nginx_comp(&conf_root, &main);

        adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap();

        assert!(std::fs::read_to_string(&main).unwrap().contains("include "));
        assert_eq!(backup_files(&conf_root).len(), 1);
        assert!(st.db.get_managed("nginx").unwrap().is_some());
    }

    /// conf.d 里只有 ZaoBot 自己的 00-zaobot.conf：修复继续，文件会被重写。
    #[tokio::test]
    async fn fix_include_allows_zaobot_owned_conf_d_entry() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-conf-d-zaobot", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let include = conf_root.join("conf.d").join("00-zaobot.conf");
        std::fs::write(&include, "# 由 ZaoBot 生成\ninclude /tmp/old/*.conf;\n").unwrap();
        let comp = nginx_comp(&conf_root, &main);

        adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap();

        assert!(std::fs::read_to_string(&main).unwrap().contains("include "));
        assert_eq!(backup_files(&conf_root).len(), 1);
        assert!(st.db.get_managed("nginx").unwrap().is_some());
        assert!(
            std::fs::read_to_string(&include)
                .unwrap()
                .contains("由 ZaoBot 生成"),
            "纳管应把 include 文件重写成面板内容"
        );
    }

    /// 00-zaobot.conf 已存在但不是 ZaoBot 写的：修复前就拒绝，不写、不备份。
    #[tokio::test]
    async fn fix_include_refuses_foreign_00_zaobot_conf_before_writing() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-conf-d-foreign", runner.clone());
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let include = conf_root.join("conf.d").join("00-zaobot.conf");
        std::fs::write(&include, "# user file\n").unwrap();
        let comp = nginx_comp(&conf_root, &main);

        let err = adopt_nginx_with_fix(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::BadRequest(ref m) if m.contains("不是面板生成")),
            "{err:?}"
        );
        assert_eq!(std::fs::read_to_string(&main).unwrap(), original);
        assert_eq!(
            std::fs::read_to_string(&include).unwrap(),
            "# user file\n",
            "用户的文件不能被改写"
        );
        assert!(backup_files(&conf_root).is_empty());
        assert!(runner.calls().is_empty());
        assert!(st.db.get_managed("nginx").unwrap().is_none());
    }

    /// `fix_include=false`：即使缺 include 也不碰主配置（维持旧的 400 提示），
    /// 且不要求再认证。
    #[tokio::test]
    async fn adopt_without_fix_include_never_edits_nginx_conf() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-off", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let comp = nginx_comp(&conf_root, &main);

        let err = adopt_nginx_with_fix(&st, &comp, &admin(), "127.0.0.1", false, None)
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
        assert_eq!(std::fs::read_to_string(&main).unwrap(), original);
        assert!(backup_files(&conf_root).is_empty());
        assert!(st.db.get_managed("nginx").unwrap().is_none());
    }

    /// 非 nginx 组件即使带 fix_include 也只会被拒绝，绝不碰 nginx.conf。
    #[tokio::test]
    async fn other_kind_with_fix_include_never_edits_nginx_conf() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-fix-other-kind", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let mut comp = Component::absent("docker", "Docker");
        comp.present = true;

        let err = adopt_component(
            &st,
            &comp,
            &admin(),
            "127.0.0.1",
            true,
            Some(ADMIN_PASSWORD),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "{err:?}");
        assert_eq!(std::fs::read_to_string(&main).unwrap(), original);
        assert!(backup_files(&conf_root).is_empty());
    }

    /// 启动自动接管不经过 fix 路径：主配置缺 include 时只报错，绝不修改文件。
    #[tokio::test]
    async fn auto_adopt_never_edits_nginx_conf() {
        let runner = Arc::new(MockRunner::new().stub_ok("nginx", ""));
        let st = fix_state("env-auto-no-edit", runner);
        let conf_root = st.cfg.data_dir.join("host-nginx");
        let original = "events {}\nhttp {\n}\n";
        let main = write_main(&conf_root, original);
        let comp = nginx_comp(&conf_root, &main);
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![comp],
        };

        let err = auto_adopt_nginx_with(&st, &inv).await.unwrap_err();
        assert!(err.contains("include"), "{err}");
        assert!(err.contains("conf.d/*.conf"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&main).unwrap(),
            original,
            "自动接管绝不能修改 nginx.conf"
        );
        assert!(backup_files(&conf_root).is_empty());
        assert!(st.db.get_managed("nginx").unwrap().is_none());
    }
}
