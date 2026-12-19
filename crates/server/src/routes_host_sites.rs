//! 宿主站点原地管理（工具型放开）：列出宿主 nginx 站点，并在原地启用 / 停用。
//!
//! ```text
//! GET  /api/sites/host                  → { layout, available_root, enabled_root, items, count, message? }
//! POST /api/sites/host/{domain}/enable  → { ok, domain, enabled, link }
//! POST /api/sites/host/{domain}/disable → { ok, domain, enabled }
//! ```
//!
//! # 边界
//!
//! ZaoBot 是工具，不是宿主 nginx 的主人。**卸载 ZaoBot 不能影响其他项目**，所以
//! 这个模块的写能力被压到最小，且只发生在环境探测给出的宿主站点目录里：
//!
//! - 路径**不接受请求参数**。`enabled_root` 来自探测结果 `Component::site_dir`；
//!   `available_root` 从 `Component::config_root/sites-available` 或 `sites-enabled`
//!   的兄弟目录推导。请求里只有域名，域名必须通过 `zaobot_sites::validate::valid_domain`，
//!   所以 `<domain>.conf` 不可能带着 `/` 或 `..` 跳出目录。
//! - 只做两件事：在 `enabled_root` 里建一条指向 `available_root/<domain>.conf`
//!   的软链；删掉 `enabled_root` 里**自己的那条软链**。
//! - 绝不复制、改写或删除站点配置文件；绝不碰 `nginx.conf`；绝不删除
//!   `enabled_root` 里的普通文件（那不是 ZaoBot 建的东西）。
//! - 每次磁盘改动后都用探测到的 nginx 二进制与主配置跑 `nginx -t`，失败就撤销这次
//!   改动；再通过同一实例绑定的 systemd unit 重载，失败也撤销。接口报错 = 盘面
//!   回到调用前，调用方不需要自己收拾残局。
//! - 扁平目录（宝塔的 `vhost/nginx` 一类）没有 enabled 入口：里面每个 `.conf`
//!   都会被 include，所有站默认启用，启停没有意义。对扁平目录的写请求一律 400。
//!
//! 与 `routes_site` 的分工是「读哪个目录」：那个只管 ZaoBot 自己
//! `{data_dir}/nginx` 下的站；这里只管探测到的宿主目录。两者不共享写路径。

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::unix::fs::symlink;
use std::path::{Path as FsPath, PathBuf};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use serde::Serialize;
use serde_json::{Value, json};

use crate::auth::{AuthUser, ClientIp};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use zaobot_discover::{Component, Inventory, NginxIdentity};
use zaobot_sites::parse_conf;
use zaobot_sites::validate::valid_domain;

/// `nginx -t` 与 reload 各自的上限。两条命令串起来可能超过短组 30 秒，
/// 所以写路由注册在「长」组（见 `lib.rs`）。
const NGINX_TEST_TIMEOUT: Duration = Duration::from_secs(30);
const NGINX_RELOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// ZaoBot 生成配置的标记。与 `zaobot_sites` 内部常量同值：只认文件头，
/// 正文深处的同名注释不算（否则一份手写配置就能冒充面板产物）。
const ZAOBOT_MARK: &str = "由 ZaoBot 生成";

/// 只看文件头这么多字节判断 `zaobot_managed`。
const HEAD_BYTES: usize = 512;

/// 单个站点配置的解析上限。与导入预览同一个数：超过它的多半不是站点配置。
const MAX_CONF_BYTES: u64 = 256 * 1024;

// ---------------- 目录布局 ----------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// Debian 式：`sites-available` 存配置，`sites-enabled` 放软链。
    Debian,
    /// available / enabled 分离，但 enabled 目录不叫 `sites-enabled`。
    Split,
    /// 同一个目录（宝塔 `vhost/nginx`）：每个 `.conf` 都被 include。
    Flat,
}

impl Layout {
    fn as_str(self) -> &'static str {
        match self {
            Self::Debian => "debian",
            Self::Split => "split",
            Self::Flat => "flat",
        }
    }
}

/// 从探测结果推导出的宿主站点目录。**所有写操作只许碰这两个目录里的东西。**
struct HostRoots {
    layout: Layout,
    available: PathBuf,
    enabled: PathBuf,
    /// 本次校验与重载共同使用的实例身份。
    identity: Option<NginxIdentity>,
    /// 身份不完整时的可读原因；只在写操作里报错。
    identity_error: Option<String>,
}

/// 由 `Component` 推导布局。`site_dir` 为空返回 `None`（前端显示空列表 + 说明）。
///
/// 规则与导入功能同一套（`routes_site_import::layout`），只是这里还要给出
/// `layout` 这个面向界面的标签：
///
/// 1. `config_root/sites-available` 存在 → available 用它；
/// 2. 否则 enabled 以 `sites-enabled` 结尾 → available 取同级 `sites-available`
///    （目录可以暂时不存在：软链还在就仍是 Debian 布局）；
/// 3. 否则视为扁平目录，available = enabled。
fn roots_from_component(comp: &Component) -> Option<HostRoots> {
    let enabled = comp
        .site_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)?;

    let available = comp
        .config_root
        .as_deref()
        .map(|root| FsPath::new(root).join("sites-available"))
        .filter(|candidate| candidate.is_dir())
        .or_else(|| {
            enabled.ends_with("sites-enabled").then(|| {
                enabled
                    .parent()
                    .unwrap_or(FsPath::new("/"))
                    .join("sites-available")
            })
        })
        .unwrap_or_else(|| enabled.clone());

    let layout = if available == enabled {
        Layout::Flat
    } else if enabled.ends_with("sites-enabled") {
        Layout::Debian
    } else {
        Layout::Split
    };

    let (identity, identity_error) = match NginxIdentity::from_component(comp) {
        Ok(identity) => (Some(identity), None),
        Err(error) => (None, Some(error)),
    };
    Some(HostRoots {
        layout,
        available,
        enabled,
        identity,
        identity_error,
    })
}

/// 写操作前取实例身份。列表页不调用它，避免身份不完整时连只读页面也打不开。
fn require_identity(roots: &HostRoots) -> ApiResult<&NginxIdentity> {
    let identity = roots.identity.as_ref().ok_or_else(|| {
        ApiError::BadRequest(
            roots
                .identity_error
                .clone()
                .unwrap_or_else(|| "nginx 实例身份不完整，已拒绝修改宿主站点。".into()),
        )
    })?;
    identity
        .ensure_matches_unit()
        .map_err(ApiError::BadRequest)?;
    Ok(identity)
}

/// 拿当前探测结果里的 nginx。写操作必须重新读一次，不信任旧路径。
async fn current_roots(state: &AppState) -> ApiResult<HostRoots> {
    let inv: Inventory = crate::routes_env::snapshot(state).await;
    let comp = inv.get("nginx").ok_or_else(|| {
        ApiError::BadRequest(
            "环境探测里没有 nginx：nginx 未安装或探测还没完成，无法管理宿主站点。".into(),
        )
    })?;
    roots_from_component(comp).ok_or_else(|| {
        ApiError::BadRequest(
            "探测没有找到 nginx 的站点目录（主配置里没有指向站点目录的 include），\
             无法管理宿主站点。"
                .into(),
        )
    })
}

fn checked_domain(domain: &str) -> ApiResult<()> {
    if valid_domain(domain) {
        return Ok(());
    }
    Err(ApiError::BadRequest(format!(
        "`{domain}` 不是合法域名：宿主站点按 `<域名>.conf` 定位，\
         只允许小写字母、数字、连字符与点。"
    )))
}

// ---------------- GET 列表 ----------------

/// 一个宿主站点。字段与前端 `HostSite` 一一对应。
#[derive(Debug, Serialize)]
struct HostSite {
    /// 文件名去掉 `.conf`
    domain: String,
    /// 可以编辑的真实文件：available 文件存在就用它，否则用 enabled 里的文件
    config_path: String,
    /// `config_path` 是否读得到：文件缺失 / 权限不足 / 悬空软链都是 false。
    /// 只说明「能不能读」，不影响 `enabled` / `enableable` / `disableable`：
    /// 悬空软链停用后仍能移除启用项。
    config_exists: bool,
    /// `enabled_root/<domain>.conf`（可能不存在）
    enabled_path: String,
    enabled: bool,
    /// 可以原地启用（非扁平、未启用、源文件是普通文件）
    enableable: bool,
    /// 可以原地停用（非扁平、enabled 里是软链）
    disableable: bool,
    bytes: u64,
    modified_at: i64,
    /// 文件头 512 字节含「由 ZaoBot 生成」
    zaobot_managed: bool,
    server_names: Vec<String>,
    root: Option<String>,
    listen: Vec<String>,
}

/// 读一个配置：返回（头部文本, 完整文本），都按 lossy 处理。
/// 单个文件读失败返回 `None`，调用方把该条留空——不让整页失败。
fn read_conf(path: &FsPath) -> Option<(String, String)> {
    let mut file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    (&mut file)
        .take(MAX_CONF_BYTES)
        .read_to_end(&mut buf)
        .ok()?;
    let head = String::from_utf8_lossy(&buf[..buf.len().min(HEAD_BYTES)]).into_owned();
    let text = String::from_utf8_lossy(&buf).into_owned();
    Some((head, text))
}

/// 列目录里的 `.conf`，返回合法域名。目录读不了返回空（上层会把空列表解释清楚）。
fn conf_domains(dir: &FsPath) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Some(domain) = name.strip_suffix(".conf") else {
            continue;
        };
        if !valid_domain(domain) {
            continue;
        }
        // 目录不算站点文件。`file_type` 不跟随软链：available 里指向文件的
        // 软链要保留，真正的目录跳过。
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        out.push(domain.to_string());
    }
    out
}

fn mtime_secs(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn build_item(roots: &HostRoots, domain: &str) -> HostSite {
    let name = format!("{domain}.conf");
    let available_path = roots.available.join(&name);
    let enabled_path = roots.enabled.join(&name);

    // metadata 跟随软链：available 里也可能是一条指向真实配置的软链。
    let available_is_file = fs::metadata(&available_path).is_ok_and(|m| m.is_file());
    let enabled_meta = fs::symlink_metadata(&enabled_path).ok();
    let enabled = match roots.layout {
        // 扁平目录里每个 .conf 都被 include，所以默认全部启用。
        Layout::Flat => true,
        // 悬空软链也算「enabled」：nginx 会读到它并报错，用户需要看见它。
        _ => enabled_meta.is_some(),
    };
    let enabled_is_link = enabled_meta
        .as_ref()
        .is_some_and(|m| m.file_type().is_symlink());

    let config_path = if available_is_file {
        available_path
    } else {
        enabled_path.clone()
    };

    let md = fs::metadata(&config_path).ok();
    let bytes = md.as_ref().map(|m| m.len()).unwrap_or(0);
    let modified_at = md.as_ref().map(mtime_secs).unwrap_or(0);

    let conf = read_conf(&config_path);
    // 读不到（缺失 / 权限 / 悬空链）只影响这一条：config_exists=false，
    // 其余字段留空，列表照常返回。同一个读取结果复用给 parsed，不再读第二次。
    let config_exists = conf.is_some();
    let (zaobot_managed, parsed) = match conf {
        Some((head, text)) => (head.contains(ZAOBOT_MARK), parse_conf(&text)),
        None => (false, Default::default()),
    };

    let not_flat = roots.layout != Layout::Flat;
    HostSite {
        domain: domain.to_string(),
        config_path: config_path.display().to_string(),
        config_exists,
        enabled_path: enabled_path.display().to_string(),
        enabled,
        enableable: not_flat && !enabled && available_is_file,
        disableable: not_flat && enabled_is_link,
        bytes,
        modified_at,
        zaobot_managed,
        server_names: parsed.server_names,
        root: parsed.root,
        listen: parsed.listens,
    }
}

fn view(roots: Option<&HostRoots>, items: Vec<HostSite>, message: Option<String>) -> Value {
    let count = items.len();
    json!({
        "layout": roots.map(|r| r.layout.as_str()),
        "available_root": roots.map(|r| r.available.display().to_string()),
        "enabled_root": roots.map(|r| r.enabled.display().to_string()),
        "count": count,
        "items": items,
        "message": message,
    })
}

/// `GET /api/sites/host`
///
/// 路径只从探测结果推导；没探测到 nginx / 没有站点目录时返回 200 + 空列表 +
/// 说明，而不是 500——「看不见」不是服务器错误，前端只有一条渲染路径。
pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let inv = crate::routes_env::snapshot(&state).await;
    let Some(comp) = inv.get("nginx") else {
        return Ok(Json(view(
            None,
            Vec::new(),
            Some("环境探测里没有 nginx：nginx 未安装，或探测还没完成。".into()),
        )));
    };
    let Some(roots) = roots_from_component(comp) else {
        return Ok(Json(view(
            None,
            Vec::new(),
            Some(
                "探测没有找到 nginx 的站点目录：nginx 未安装，或主配置里没有指向站点目录的 include。"
                    .into(),
            ),
        )));
    };
    // enabled 目录暂时不存在是合法状态（Debian 新机器上常见）：available 里
    // 的站仍要列出来（enabled=false、enableable=true），enable 会自己建目录。
    // 只有两个目录都不存在时才说明「无处可列」。
    if !roots.available.is_dir() && !roots.enabled.is_dir() {
        return Ok(Json(view(
            Some(&roots),
            Vec::new(),
            Some(format!(
                "站点目录 {} 不存在或不是目录，无法列出宿主站点。",
                roots.enabled.display()
            )),
        )));
    }

    // available 与 enabled 取并集：只在 available 里的是「未启用」，
    // 只在 enabled 里的是「直接放进启用目录的普通文件 / 遗留链接」。
    let mut domains: BTreeMap<String, ()> = BTreeMap::new();
    for domain in conf_domains(&roots.available) {
        domains.insert(domain, ());
    }
    for domain in conf_domains(&roots.enabled) {
        domains.insert(domain, ());
    }

    let items: Vec<HostSite> = domains
        .keys()
        .map(|domain| build_item(&roots, domain))
        .collect();
    Ok(Json(view(Some(&roots), items, None)))
}

// ---------------- 写操作 ----------------

/// 目标软链是否已经指向源文件。相对软链按目标所在目录解析后再比较；
/// 规范路径比较兜住 `../sites-available/foo.conf` 这类写法。
fn link_points_to(target: &FsPath, source: &FsPath) -> bool {
    let Ok(dest) = fs::read_link(target) else {
        return false;
    };
    let absolute = if dest.is_absolute() {
        dest
    } else {
        target
            .parent()
            .unwrap_or_else(|| FsPath::new("/"))
            .join(dest)
    };
    if absolute.as_path() == source {
        return true;
    }
    match (fs::canonicalize(target), fs::canonicalize(source)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// 删掉我们刚建的那条链接。返回是否删成功。
fn remove_our_link(target: &FsPath) -> bool {
    fs::remove_file(target).is_ok()
}

async fn nginx_test(state: &AppState, identity: &NginxIdentity) -> Result<(), String> {
    let out = state
        .runner
        .run(&identity.binary, &identity.test_args(), NGINX_TEST_TIMEOUT)
        .await
        .map_err(|e| format!("执行 nginx -t 失败：{e}"))?;
    if out.success() {
        return Ok(());
    }
    let line = zaobot_discover::probe::first_line(&out.stderr);
    let line = if line.is_empty() {
        zaobot_discover::probe::first_line(&out.stdout)
    } else {
        line
    };
    Err(if line.is_empty() {
        format!("nginx -t 退出码 {}", out.code)
    } else {
        line
    })
}

async fn nginx_reload(state: &AppState, identity: &NginxIdentity) -> Result<(), String> {
    let unit = &identity.service_unit;
    let out = state
        .runner
        .run("systemctl", &identity.reload_args(), NGINX_RELOAD_TIMEOUT)
        .await
        .map_err(|e| format!("执行 systemctl reload {unit} 失败：{e}"))?;
    if out.success() {
        return Ok(());
    }
    let line = zaobot_discover::probe::first_line(&out.stderr);
    let line = if line.is_empty() {
        zaobot_discover::probe::first_line(&out.stdout)
    } else {
        line
    };
    Err(if line.is_empty() {
        format!("systemctl reload {unit} 退出码 {}", out.code)
    } else {
        line
    })
}

fn flat_reason(roots: &HostRoots) -> ApiError {
    ApiError::BadRequest(format!(
        "{} 是扁平站点目录（宝塔 vhost 一类）：里面每个 .conf 都会被 include，\
         没有 enabled 入口，无法原地启用或停用。请直接改配置，或把站点文件移出该目录。",
        roots.enabled.display()
    ))
}

/// `POST /api/sites/host/{domain}/enable`
///
/// 只建软链，不改站点文件。任何一步失败都撤销本次新建的链接；幂等路径
/// （链接已经指向源文件）不跑命令，也不碰用户原有的链接。
pub async fn enable(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(domain): Path<String>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let roots = current_roots(&state).await?;
    if roots.layout == Layout::Flat {
        return Err(flat_reason(&roots));
    }
    let identity = require_identity(&roots)?;

    let name = format!("{domain}.conf");
    let source = roots.available.join(&name);
    let target = roots.enabled.join(&name);

    if !fs::metadata(&source).is_ok_and(|m| m.is_file()) {
        return Err(match fs::metadata(&source) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ApiError::NotFound(format!("站点配置 {}", source.display()))
            }
            _ => ApiError::BadRequest(format!("{} 不是普通文件，不能启用。", source.display())),
        });
    }

    match fs::symlink_metadata(&target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if link_points_to(&target, &source) {
                // 幂等：已经启用，不重复 nginx -t / reload，也不删除用户原有链接。
                return Ok(Json(json!({
                    "ok": true,
                    "domain": domain,
                    "enabled": true,
                    "link": target.display().to_string(),
                    "message": "该站点已经处于启用状态，未做改动",
                })));
            }
            return Err(ApiError::BadRequest(format!(
                "{} 已存在，且指向的不是 {}。面板只建自己的启用链接，\
                 不会覆盖已有链接；请先手动处理。",
                target.display(),
                source.display()
            )));
        }
        Ok(_) => {
            return Err(ApiError::BadRequest(format!(
                "{} 已存在且是普通文件。面板绝不覆盖宿主文件；\
                 要启用 {}，请先手动移走该文件。",
                target.display(),
                source.display()
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(ApiError::Internal(format!(
                "检查 {} 失败：{e}",
                target.display()
            )));
        }
    }

    fs::create_dir_all(&roots.enabled)
        .map_err(|e| ApiError::Internal(format!("建目录 {} 失败：{e}", roots.enabled.display())))?;
    // 只有走到这里才是「本次新建的链接」——失败回滚只删它，不删原有的东西。
    symlink(&source, &target).map_err(|e| {
        ApiError::Internal(format!(
            "创建软链 {} → {} 失败：{e}",
            target.display(),
            source.display()
        ))
    })?;

    if let Err(err) = nginx_test(&state, identity).await {
        let rolled_back = remove_our_link(&target);
        return Err(if rolled_back {
            ApiError::BadRequest(format!(
                "nginx -t 未通过，已撤销刚创建的启用链接（站点未启用）：{err}"
            ))
        } else {
            ApiError::Internal(format!(
                "nginx -t 未通过，且撤销刚创建的链接失败；请手动检查 {}。{err}",
                target.display()
            ))
        });
    }

    if let Err(err) = nginx_reload(&state, identity).await {
        let rolled_back = remove_our_link(&target);
        // 尽量 reload 一次恢复旧状态。旧配置在磁盘上没变，通常这一步就够了。
        let _ = nginx_reload(&state, identity).await;
        return Err(if rolled_back {
            ApiError::Internal(format!(
                "nginx 重载失败，已撤销刚创建的启用链接并尝试恢复旧配置；\
                 站点可能仍处于改动前的状态：{err}"
            ))
        } else {
            ApiError::Internal(format!(
                "nginx 重载失败，且撤销刚创建的链接失败；请手动检查 {}。{err}",
                target.display()
            ))
        });
    }

    state.db.audit(
        None,
        Some(&who.username),
        Some(&ip),
        "host_site_enable",
        Some(&format!(
            "{domain}：{} → {}",
            source.display(),
            target.display()
        )),
    )?;

    Ok(Json(json!({
        "ok": true,
        "domain": domain,
        "enabled": true,
        "link": target.display().to_string(),
    })))
}

/// `POST /api/sites/host/{domain}/disable`
///
/// 只删 `enabled_root` 里的软链，绝不删除普通文件。失败时按 `read_link`
/// 记住的目标恢复原链接。
pub async fn disable(
    State(state): State<AppState>,
    AuthUser(who): AuthUser,
    ClientIp(ip): ClientIp,
    Path(domain): Path<String>,
) -> ApiResult<Json<Value>> {
    checked_domain(&domain)?;
    let roots = current_roots(&state).await?;
    if roots.layout == Layout::Flat {
        return Err(flat_reason(&roots));
    }
    let identity = require_identity(&roots)?;

    let target = roots.enabled.join(format!("{domain}.conf"));
    let meta = match fs::symlink_metadata(&target) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(ApiError::NotFound(format!(
                "站点 {domain} 的启用链接 {}",
                target.display()
            )));
        }
        Err(e) => {
            return Err(ApiError::Internal(format!(
                "检查 {} 失败：{e}",
                target.display()
            )));
        }
    };
    if !meta.file_type().is_symlink() {
        return Err(ApiError::BadRequest(format!(
            "{} 是普通文件，不是面板创建的软链。面板不删除宿主普通文件；\
             要停用它，请直接改配置或手动移出目录。",
            target.display()
        )));
    }

    let dest = fs::read_link(&target)
        .map_err(|e| ApiError::Internal(format!("读取软链 {} 失败：{e}", target.display())))?;
    fs::remove_file(&target)
        .map_err(|e| ApiError::Internal(format!("删除软链 {} 失败：{e}", target.display())))?;

    if let Err(err) = nginx_test(&state, identity).await {
        let restored = symlink(&dest, &target).is_ok();
        return Err(if restored {
            ApiError::BadRequest(format!(
                "nginx -t 未通过，已恢复原来的启用链接（站点仍启用）：{err}"
            ))
        } else {
            ApiError::Internal(format!(
                "nginx -t 未通过，且恢复软链 {} 失败；站点当前可能已停用，请手动检查。{err}",
                target.display()
            ))
        });
    }

    if let Err(err) = nginx_reload(&state, identity).await {
        let restored = symlink(&dest, &target).is_ok();
        // 链接恢复后尽量再 reload 一次，让运行中的 nginx 回到旧状态。
        let _ = nginx_reload(&state, identity).await;
        return Err(if restored {
            ApiError::Internal(format!(
                "nginx 重载失败，已恢复原来的启用链接并尝试重新加载；\
                 站点仍在改动前的状态：{err}"
            ))
        } else {
            ApiError::Internal(format!(
                "nginx 重载失败，且恢复软链 {} 失败；站点当前可能已停用，请手动检查。{err}",
                target.display()
            ))
        });
    }

    state.db.audit(
        None,
        Some(&who.username),
        Some(&ip),
        "host_site_disable",
        Some(&format!("{domain}：删除 {}", target.display())),
    )?;

    Ok(Json(json!({
        "ok": true,
        "domain": domain,
        "enabled": false,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zaobot_core::model::Identity;
    use zaobot_tools::{CmdOutput, MockRunner};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn app_state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    /// 每个测试一个独立宿主根目录：测试并行跑，共用路径会互相踩。
    fn host_root(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-host-sites-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn debian_roots(root: &FsPath) -> (PathBuf, PathBuf) {
        let available = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        std::fs::create_dir_all(&available).unwrap();
        std::fs::create_dir_all(&enabled).unwrap();
        (available, enabled)
    }

    /// 把探测结果塞进 state：`snapshot` 只认这份缓存，不会去跑真实命令。
    async fn with_nginx(state: &AppState, enabled: &FsPath, config_root: Option<&FsPath>) {
        let mut nginx = Component::absent("nginx", "Nginx");
        nginx.present = true;
        nginx.site_dir = Some(enabled.display().to_string());
        nginx.config_root = config_root.map(|p| p.display().to_string());
        nginx.binary = Some(NGINX_BIN.into());
        nginx.main_config = Some(MAIN_CONFIG.into());
        nginx.service_unit = Some(NGINX_UNIT.into());
        nginx.service_binary = Some(NGINX_BIN.into());
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![nginx],
        };
        *state.inventory.write().await = Some(inv);
    }

    const CONF: &str = "\
# 由 ZaoBot 生成，测试用
server {
    listen 80;
    listen [::]:80;
    server_name {domain} www.{domain};
    root /var/www/{domain};
}
";

    /// 探测给出的绝对路径。桩按这个字符串匹配，顺带证明写操作确实用了
    /// 探测到的二进制而不是裸 `nginx`。
    const NGINX_BIN: &str = "/usr/sbin/nginx";
    const MAIN_CONFIG: &str = "/etc/nginx/nginx.conf";
    const NGINX_UNIT: &str = "nginx";

    fn write_conf(available: &FsPath, domain: &str) {
        std::fs::write(
            available.join(format!("{domain}.conf")),
            CONF.replace("{domain}", domain),
        )
        .unwrap();
    }

    fn stub_ok() -> Arc<MockRunner> {
        Arc::new(
            MockRunner::new()
                .stub_ok(NGINX_BIN, "configuration file test is successful\n")
                .stub_ok("systemctl", ""),
        )
    }

    /// 用自定义实例身份注入探测缓存，验证命令不写死系统 nginx。
    async fn with_nginx_identity(
        state: &AppState,
        enabled: &FsPath,
        config_root: Option<&FsPath>,
        binary: &str,
        main_config: &str,
        service_unit: &str,
    ) {
        let mut nginx = Component::absent("nginx", "Nginx");
        nginx.present = true;
        nginx.site_dir = Some(enabled.display().to_string());
        nginx.config_root = config_root.map(|p| p.display().to_string());
        nginx.binary = Some(binary.into());
        nginx.main_config = Some(main_config.into());
        nginx.service_unit = Some(service_unit.into());
        nginx.service_binary = Some(binary.into());
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![nginx],
        };
        *state.inventory.write().await = Some(inv);
    }

    // ---------- GET ----------

    #[tokio::test]
    async fn list_merges_available_and_enabled_with_actions() {
        let root = host_root("debian");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        write_conf(&available, "b.example.com");
        // a 已启用；b 未启用；direct 直接放在 enabled 里（普通文件）。
        std::os::unix::fs::symlink(
            available.join("a.example.com.conf"),
            enabled.join("a.example.com.conf"),
        )
        .unwrap();
        std::fs::write(
            enabled.join("direct.example.com.conf"),
            CONF.replace("{domain}", "direct.example.com"),
        )
        .unwrap();
        // 非法域名 / 噪音文件都不该出现。
        std::fs::write(available.join("bad_name.conf"), "server {}\n").unwrap();
        std::fs::write(available.join("README.md"), "not a site\n").unwrap();

        let state = app_state("host-list-debian");
        with_nginx(&state, &enabled, Some(&root)).await;

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        assert_eq!(v["layout"], "debian");
        assert_eq!(v["enabled_root"], enabled.display().to_string());
        assert_eq!(v["available_root"], available.display().to_string());
        assert_eq!(v["count"], 3);

        let items = v["items"].as_array().unwrap();
        let domains: Vec<&str> = items
            .iter()
            .map(|i| i["domain"].as_str().unwrap())
            .collect();
        assert_eq!(
            domains,
            ["a.example.com", "b.example.com", "direct.example.com"]
        );

        let a = &items[0];
        assert_eq!(a["enabled"], true);
        assert_eq!(a["enableable"], false);
        assert_eq!(a["disableable"], true);
        assert_eq!(a["config_exists"], true, "可读的软链目标必须是 true");
        assert_eq!(a["zaobot_managed"], true);
        assert_eq!(a["server_names"].as_array().unwrap().len(), 2);
        assert_eq!(a["root"], "/var/www/a.example.com");
        assert_eq!(a["listen"].as_array().unwrap().len(), 2);
        assert!(
            a["config_path"]
                .as_str()
                .unwrap()
                .ends_with("sites-available/a.example.com.conf")
        );
        assert!(
            a["enabled_path"]
                .as_str()
                .unwrap()
                .ends_with("sites-enabled/a.example.com.conf")
        );

        let b = &items[1];
        assert_eq!(b["enabled"], false);
        assert_eq!(b["enableable"], true);
        assert_eq!(b["disableable"], false);
        assert_eq!(b["config_exists"], true);
        assert_eq!(b["zaobot_managed"], true);

        let direct = &items[2];
        assert_eq!(direct["enabled"], true);
        assert_eq!(direct["enableable"], false);
        assert_eq!(direct["disableable"], false, "普通文件不能停用");
        assert_eq!(direct["config_exists"], true, "enabled 里的普通文件可读");
        assert!(
            direct["config_path"]
                .as_str()
                .unwrap()
                .ends_with("sites-enabled/direct.example.com.conf")
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    /// 悬空软链（available 里没有源文件）也要列出来：nginx 会读到它并报错，
    /// 用户需要看见。配置读不到时 `config_exists=false`，但停用仍可行——
    /// 停用只删 enabled 里的软链，不读配置文件。
    #[tokio::test]
    async fn list_marks_unreadable_config_and_still_allows_disable() {
        let root = host_root("dangling");
        let (available, enabled) = debian_roots(&root);
        // available 里没有源文件：enabled 里的软链是悬空的。
        std::os::unix::fs::symlink(
            available.join("ghost.example.com.conf"),
            enabled.join("ghost.example.com.conf"),
        )
        .unwrap();
        // 对照：enabled 里的普通文件读得到。
        std::fs::write(
            enabled.join("direct.example.com.conf"),
            CONF.replace("{domain}", "direct.example.com"),
        )
        .unwrap();

        let state = app_state("host-list-dangling");
        with_nginx(&state, &enabled, Some(&root)).await;

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        assert_eq!(v["count"], 2);

        let items = v["items"].as_array().unwrap();
        let ghost = items
            .iter()
            .find(|i| i["domain"] == "ghost.example.com")
            .expect("悬空软链也要列出来");
        assert_eq!(ghost["config_exists"], false, "悬空链读不到配置");
        assert_eq!(ghost["enabled"], true, "悬空软链仍是启用项");
        assert_eq!(ghost["enableable"], false);
        assert_eq!(ghost["disableable"], true, "停用悬空软链仍要可用");
        assert_eq!(ghost["zaobot_managed"], false);
        assert_eq!(ghost["bytes"], 0);
        assert!(ghost["server_names"].as_array().unwrap().is_empty());
        assert!(ghost["root"].is_null());

        let direct = items
            .iter()
            .find(|i| i["domain"] == "direct.example.com")
            .unwrap();
        assert_eq!(direct["config_exists"], true);

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn list_flat_layout_marks_every_site_enabled_and_not_toggleable() {
        let root = host_root("flat");
        write_conf(&root, "a.example.com");
        write_conf(&root, "b.example.com");

        let state = app_state("host-list-flat");
        // config_root 下没有 sites-available，enabled 也不叫 sites-enabled → 扁平。
        with_nginx(&state, &root, Some(&root)).await;

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        assert_eq!(v["layout"], "flat");
        assert_eq!(v["available_root"], root.display().to_string());
        assert_eq!(v["enabled_root"], root.display().to_string());
        assert_eq!(v["count"], 2);
        for item in v["items"].as_array().unwrap() {
            assert_eq!(item["enabled"], true, "扁平目录里每个 .conf 都被 include");
            assert_eq!(item["enableable"], false);
            assert_eq!(item["disableable"], false);
        }

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    /// Debian 新机器可能还没建 `sites-enabled`：available 里的站仍要列出来，
    /// 且 enable 必须能自己建目录后成功。
    #[tokio::test]
    async fn list_lists_available_sites_when_enabled_dir_is_missing() {
        let root = host_root("no-enabled");
        let available = root.join("sites-available");
        std::fs::create_dir_all(&available).unwrap();
        write_conf(&available, "a.example.com");
        let enabled = root.join("sites-enabled");
        assert!(!enabled.exists(), "这个测试的前提是 enabled 目录不存在");

        let runner = stub_ok();
        let state = app_state("host-list-no-enabled").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        assert_eq!(v["layout"], "debian");
        assert_eq!(v["count"], 1, "available 里的站不能被说成「没有站点」");
        let item = &v["items"][0];
        assert_eq!(item["domain"], "a.example.com");
        assert_eq!(item["enabled"], false);
        assert_eq!(item["enableable"], true);
        assert_eq!(item["disableable"], false);

        // enable 自己 create_dir_all，不要求调用方先建目录。
        let Json(r) = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap();
        assert_eq!(r["ok"], true);
        assert!(enabled.join("a.example.com.conf").is_symlink());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn list_without_site_dir_is_empty_with_message() {
        let state = app_state("host-list-nositedir");
        let mut nginx = Component::absent("nginx", "Nginx");
        nginx.present = true;
        nginx.site_dir = None;
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![nginx],
        };
        *state.inventory.write().await = Some(inv);

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        assert!(v["layout"].is_null());
        assert!(v["available_root"].is_null());
        assert!(v["enabled_root"].is_null());
        assert_eq!(v["count"], 0);
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
        assert!(
            v["message"]
                .as_str()
                .is_some_and(|m| m.contains("站点目录")),
            "必须有可读说明：{v}"
        );

        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    // ---------- enable ----------

    #[tokio::test]
    async fn enable_creates_symlink_and_reloads() {
        let root = host_root("enable-ok");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let source = available.join("a.example.com.conf");
        let target = enabled.join("a.example.com.conf");

        let runner = stub_ok();
        let state = app_state("host-enable-ok").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let Json(v) = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap();

        assert_eq!(v["ok"], true);
        assert_eq!(v["domain"], "a.example.com");
        assert_eq!(v["enabled"], true);
        assert_eq!(v["link"], target.display().to_string());
        assert_eq!(
            std::fs::read_link(&target).unwrap(),
            source,
            "软链必须指向 available 里的源文件"
        );
        assert_eq!(
            runner.calls(),
            vec![
                format!("{NGINX_BIN} -t -c {MAIN_CONFIG}"),
                "systemctl reload nginx".to_string()
            ]
        );
        // 审计只记域名与路径。
        let audit = state.db.recent_audit(5).unwrap();
        let row = audit
            .iter()
            .find(|r| r.action == "host_site_enable")
            .expect("必须有审计");
        let detail = row.detail.clone().unwrap_or_default();
        assert!(detail.contains("a.example.com"));
        assert!(detail.contains("sites-enabled"));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    /// 自编译 nginx / OpenResty 场景：校验与重载必须来自同一个探测身份，
    /// 不能回退到裸 `nginx` 或固定 `nginx.service`。
    #[tokio::test]
    async fn enable_uses_custom_detected_identity_for_test_and_reload() {
        let root = host_root("enable-custom-identity");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        const BIN: &str = "/opt/openresty/nginx/sbin/nginx";
        const MAIN: &str = "/opt/openresty/nginx/conf/nginx.conf";
        const UNIT: &str = "nginx-openresty";

        let runner = Arc::new(
            MockRunner::new()
                .stub_ok(BIN, "configuration file test is successful\n")
                .stub_ok("systemctl", ""),
        );
        let state = app_state("host-enable-custom-identity").with_runner(runner.clone());
        with_nginx_identity(&state, &enabled, Some(&root), BIN, MAIN, UNIT).await;

        let Json(v) = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(
            runner.calls(),
            vec![
                format!("{BIN} -t -c {MAIN}"),
                format!("systemctl reload {UNIT}"),
            ],
            "校验和重载必须共用探测到的实例身份"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    /// 身份不完整时必须在碰磁盘前失败，不能静默校验 A 再重载 B。
    #[tokio::test]
    async fn enable_rejects_incomplete_identity_before_touching_disk() {
        let root = host_root("enable-incomplete-identity");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let target = enabled.join("a.example.com.conf");

        let mut nginx = Component::absent("nginx", "Nginx");
        nginx.present = true;
        nginx.site_dir = Some(enabled.display().to_string());
        nginx.config_root = Some(root.display().to_string());
        nginx.binary = Some(NGINX_BIN.into());
        nginx.main_config = Some(MAIN_CONFIG.into());
        // 故意不填 service_unit。
        let inv = Inventory {
            scanned_at: 0,
            hostname: "h".into(),
            distro: "d".into(),
            distro_family: "debian".into(),
            selinux: zaobot_discover::system::SelinuxMode::NotInstalled,
            init: "systemd".into(),
            kernel: "k".into(),
            components: vec![nginx],
        };
        let runner = stub_ok();
        let state = app_state("host-enable-incomplete-identity").with_runner(runner.clone());
        *state.inventory.write().await = Some(inv);

        let err = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::BadRequest(message) => message,
            other => panic!("应为 400：{other:?}"),
        };
        assert!(message.contains("systemd unit"), "{message}");
        assert!(
            std::fs::symlink_metadata(&target).is_err(),
            "身份不完整时不能先建软链"
        );
        assert!(runner.calls().is_empty(), "身份不完整时不能跑任何命令");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn enable_is_idempotent_and_runs_no_commands() {
        let root = host_root("enable-idem");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        std::os::unix::fs::symlink(
            available.join("a.example.com.conf"),
            enabled.join("a.example.com.conf"),
        )
        .unwrap();

        let runner = stub_ok();
        let state = app_state("host-enable-idem").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let Json(v) = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap();

        assert_eq!(v["ok"], true);
        assert!(
            runner.calls().is_empty(),
            "幂等路径不该跑 nginx -t / reload：{:?}",
            runner.calls()
        );
        assert!(enabled.join("a.example.com.conf").is_symlink());
        assert!(
            available.join("a.example.com.conf").is_file(),
            "源文件必须还在"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn enable_refuses_to_overwrite_a_regular_file() {
        let root = host_root("enable-file");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let target = enabled.join("a.example.com.conf");
        std::fs::write(&target, "user owned\n").unwrap();

        let runner = stub_ok();
        let state = app_state("host-enable-file").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let err = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "user owned\n");
        assert!(runner.calls().is_empty());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn enable_rolls_back_created_link_when_nginx_test_fails() {
        let root = host_root("enable-testfail");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let target = enabled.join("a.example.com.conf");

        let runner = Arc::new(MockRunner::new().stub(
            NGINX_BIN,
            CmdOutput::fail(1, "nginx: [emerg] bad directive\n"),
        ));
        let state = app_state("host-enable-testfail").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let err = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::BadRequest(m) => m,
            other => panic!("应为 400：{other:?}"),
        };
        assert!(
            message.contains("bad directive"),
            "要带 nginx 首行 stderr：{message}"
        );
        assert!(message.contains("撤销"), "要说清已回滚：{message}");
        assert!(
            std::fs::symlink_metadata(&target).is_err(),
            "刚创建的链接必须被撤销"
        );
        assert_eq!(
            runner.calls(),
            vec![format!("{NGINX_BIN} -t -c {MAIN_CONFIG}")],
            "失败后不该 reload"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn enable_rolls_back_and_retries_reload_when_reload_fails() {
        let root = host_root("enable-reloadfail");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let target = enabled.join("a.example.com.conf");

        let runner = Arc::new(MockRunner::new().stub_ok(NGINX_BIN, "").stub_seq(
            "systemctl",
            vec![
                CmdOutput::fail(1, "Job for nginx.service failed\n"),
                CmdOutput::ok(""),
            ],
        ));
        let state = app_state("host-enable-reloadfail").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let err = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::Internal(m) => m,
            other => panic!("应为 500：{other:?}"),
        };
        assert!(message.contains("撤销"), "{message}");
        assert!(
            std::fs::symlink_metadata(&target).is_err(),
            "reload 失败也要撤销本次链接"
        );
        assert_eq!(
            runner
                .calls()
                .iter()
                .filter(|c| c.as_str() == "systemctl reload nginx")
                .count(),
            2,
            "撤销后要尽量再 reload 一次恢复旧状态"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn enable_rejects_invalid_domain_flat_layout_and_missing_source() {
        // 非法域名：不进文件系统就拒绝。
        let state = app_state("host-enable-invalid");
        let err = enable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("../etc/passwd".into()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));

        // 扁平目录：400 说清没有 enabled 入口。
        let root = host_root("enable-flat");
        write_conf(&root, "a.example.com");
        let runner = stub_ok();
        let flat = app_state("host-enable-flat").with_runner(runner.clone());
        with_nginx(&flat, &root, Some(&root)).await;
        let err = enable(
            State(flat.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::BadRequest(m) => m,
            other => panic!("应为 400：{other:?}"),
        };
        assert!(message.contains("扁平"), "{message}");
        assert!(runner.calls().is_empty(), "扁平目录不该跑命令");

        // 源不存在：404。
        let root2 = host_root("enable-missing");
        let (_available, enabled) = debian_roots(&root2);
        let missing = app_state("host-enable-missing").with_runner(runner);
        with_nginx(&missing, &enabled, Some(&root2)).await;
        let err = enable(
            State(missing.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("nope.example.com".into()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&root2);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
        let _ = std::fs::remove_dir_all(&flat.cfg.data_dir);
        let _ = std::fs::remove_dir_all(&missing.cfg.data_dir);
    }

    // ---------- disable ----------

    #[tokio::test]
    async fn disable_removes_symlink_and_reloads() {
        let root = host_root("disable-ok");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let source = available.join("a.example.com.conf");
        let target = enabled.join("a.example.com.conf");
        std::os::unix::fs::symlink(&source, &target).unwrap();

        let runner = stub_ok();
        let state = app_state("host-disable-ok").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let Json(v) = disable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap();

        assert_eq!(v["ok"], true);
        assert_eq!(v["enabled"], false);
        assert!(std::fs::symlink_metadata(&target).is_err(), "只删软链");
        assert!(source.is_file(), "绝不能删站点源文件");
        assert_eq!(
            runner.calls(),
            vec![
                format!("{NGINX_BIN} -t -c {MAIN_CONFIG}"),
                "systemctl reload nginx".to_string()
            ]
        );
        let audit = state.db.recent_audit(5).unwrap();
        assert!(audit.iter().any(|r| r.action == "host_site_disable"));

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn disable_refuses_to_delete_a_regular_file() {
        let root = host_root("disable-file");
        let (_available, enabled) = debian_roots(&root);
        let target = enabled.join("direct.example.com.conf");
        std::fs::write(&target, "server {}\n").unwrap();

        let runner = stub_ok();
        let state = app_state("host-disable-file").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let err = disable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("direct.example.com".into()),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        assert!(target.is_file(), "普通文件绝不能被删除");
        assert!(runner.calls().is_empty());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn disable_restores_link_when_nginx_test_fails() {
        let root = host_root("disable-testfail");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let target = enabled.join("a.example.com.conf");
        std::os::unix::fs::symlink(available.join("a.example.com.conf"), &target).unwrap();
        let original = std::fs::read_link(&target).unwrap();

        let runner = Arc::new(
            MockRunner::new().stub(NGINX_BIN, CmdOutput::fail(1, "nginx: [emerg] broken\n")),
        );
        let state = app_state("host-disable-testfail").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let err = disable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::BadRequest(m) => m,
            other => panic!("应为 400：{other:?}"),
        };
        assert!(message.contains("恢复"), "{message}");
        assert_eq!(
            std::fs::read_link(&target).unwrap(),
            original,
            "失败后软链必须恢复原样"
        );
        assert_eq!(
            runner.calls(),
            vec![format!("{NGINX_BIN} -t -c {MAIN_CONFIG}")]
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn disable_restores_link_and_retries_reload_when_reload_fails() {
        let root = host_root("disable-reloadfail");
        let (available, enabled) = debian_roots(&root);
        write_conf(&available, "a.example.com");
        let target = enabled.join("a.example.com.conf");
        std::os::unix::fs::symlink(available.join("a.example.com.conf"), &target).unwrap();
        let original = std::fs::read_link(&target).unwrap();

        let runner = Arc::new(MockRunner::new().stub_ok(NGINX_BIN, "").stub_seq(
            "systemctl",
            vec![
                CmdOutput::fail(1, "Job for nginx.service failed\n"),
                CmdOutput::ok(""),
            ],
        ));
        let state = app_state("host-disable-reloadfail").with_runner(runner.clone());
        with_nginx(&state, &enabled, Some(&root)).await;

        let err = disable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::Internal(m) => m,
            other => panic!("应为 500：{other:?}"),
        };
        assert!(message.contains("恢复"), "{message}");
        assert_eq!(std::fs::read_link(&target).unwrap(), original);
        assert_eq!(
            runner
                .calls()
                .iter()
                .filter(|c| c.as_str() == "systemctl reload nginx")
                .count(),
            2,
            "恢复链接后要尽量再 reload 一次"
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn disable_rejects_flat_layout() {
        let root = host_root("disable-flat");
        write_conf(&root, "a.example.com");
        let runner = stub_ok();
        let state = app_state("host-disable-flat").with_runner(runner.clone());
        with_nginx(&state, &root, Some(&root)).await;

        let err = disable(
            State(state.clone()),
            auth(),
            ClientIp("127.0.0.1".into()),
            Path("a.example.com".into()),
        )
        .await
        .unwrap_err();
        let message = match err {
            ApiError::BadRequest(m) => m,
            other => panic!("应为 400：{other:?}"),
        };
        assert!(message.contains("扁平"), "{message}");
        assert!(rough_is_file(&root.join("a.example.com.conf")));
        assert!(runner.calls().is_empty());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    fn rough_is_file(path: &FsPath) -> bool {
        std::fs::metadata(path).is_ok_and(|m| m.is_file())
    }

    // ---------- 鉴权 ----------

    #[tokio::test]
    async fn host_site_routes_require_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = crate::build_router(app_state("host-auth"));
        for (method, uri) in [
            ("GET", "/api/sites/host"),
            ("POST", "/api/sites/host/a.example.com/enable"),
            ("POST", "/api/sites/host/a.example.com/disable"),
        ] {
            let request = Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(request).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {uri} 必须先过鉴权"
            );
        }
    }
}
