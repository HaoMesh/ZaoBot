//! 导入已有站点：**列出宿主上可导入的站**，以及**预览单份配置要带走什么**。
//!
//! 与 [`crate::routes_site`] 的分工是「读哪个目录」，不是「读什么」：
//! 那个只读 `{data_dir}/nginx`（ZaoBot 自己的站），这个只读宿主目录。
//! 两个模块都不写盘——真正的复制在剧本 `site_import` 里（ADR-011 决策一）。
//!
//! 三条约定：
//!
//! 1. **宿主目录只从探测结果里取**（`Component::site_dir`）。自己去读
//!    `/etc/nginx` 会绕过「主配置里到底 include 了什么」这条推导，在宝塔机器上
//!    必然给出错误路径（`conf_root` 是 `/www/server/nginx/conf`，真实的站在
//!    `/www/server/zaobot/vhost/nginx`）。
//! 2. **`importable` 只由冲突决定**，不由宝塔指纹决定。宝塔管的站导入后是
//!    双头管理（ADR-011「已知边界 3」），但**不是不能导入**——用户可能就是想
//!    从宝塔搬走。指纹只变成警告文案，不是拒绝理由。
//! 3. **`next_steps` 里带的是真实路径**，不是 `<path>` 占位符。ADR-011 决策三：
//!    面板的角色是给出准确的指令，不是替用户执行（`rm` 宿主配置、`reload` 都是人干的）。

use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use zaobot_sites::deps::{DepKind, Generator, detect_generator, scan_deps};
use zaobot_sites::parse_conf;

/// 单个配置文件的读取上限。超过就不判断生成者了——半份配置里的指纹可能正好
/// 被截断在边界上，判成 `None` 比判错一个「宝塔」更安全。
const MAX_CONF_BYTES: u64 = 256 * 1024;

/// 预览返回的原文上限。预览不是编辑器，万行配置对用户没有价值，对响应体积有。
const PREVIEW_BYTES: usize = 32 * 1024;

/// `{data_dir}/nginx`。与 `/api/sites` 走同一个推导，不在这里拼 `sites-available`。
fn site_root(state: &AppState) -> PathBuf {
    state.cfg.data_dir.join("nginx")
}

/// 一个可导入的站。
///
/// 前六个字段与 `GET /api/sites` 的 `Site` 同名同义（前端两处用同一个渲染），
/// 后三个是导入特有的：谁生成的、ZaoBot 里有没有冲突、能不能导。
#[derive(Debug, Serialize)]
struct Importable {
    domain: String,
    server_names: Vec<String>,
    root: Option<String>,
    listen: Vec<String>,
    bytes: u64,
    config_path: String,
    /// 宿主侧当前是否被加载。扁平目录（宝塔）没有 available/enabled 之分，
    /// 里面每个 `.conf` 都被 include 读到，所以是 true。
    enabled: bool,
    /// 配置由哪个第三方面板生成。只影响警告文案，**不**影响 `importable`。
    generator: Option<Generator>,
    /// ZaoBot 里已有同名站点时的说明；无冲突为 null
    conflict: Option<String>,
    importable: bool,
}

/// `GET /api/sites/importable`
///
/// `inventory` 还没扫完时返回 **200 + 空列表 + `message`**，不是 409：
/// 这是个只读列举，客户端唯一能做的是「稍后再试」，用一次正常响应表达比用
/// 错误码表达更省事——前端只有一条渲染路径，`host_root: null` 已经说明
/// 「不是没站，是不知道去哪找」。
pub async fn importable(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let zaobot_root = site_root(&state);
    let adopted = state.engine.ownership().is_adopted("nginx");

    // 宿主目录只从探测结果里取。探测已经把「主配置 include 了什么」算过一遍了，
    // 这里再猜一次路径只会多一个真相。
    let inv = state.inventory.read().await.clone();
    let Some(inv) = inv else {
        return Ok(Json(view(
            None,
            false,
            &zaobot_root,
            adopted,
            Vec::new(),
            Some("环境探测还没完成，稍后再试"),
        )));
    };

    let Some(host_root) = inv.get("nginx").and_then(|c| c.site_dir.clone()) else {
        return Ok(Json(view(
            None,
            false,
            &zaobot_root,
            adopted,
            Vec::new(),
            Some("探测没找到 nginx 的站点目录：nginx 未安装，或主配置里没有指向站点目录的 include"),
        )));
    };

    let root = PathBuf::from(&host_root);
    let exists = root.is_dir();
    let mut items = if exists {
        host_sites(&root).await
    } else {
        Vec::new()
    };

    // 冲突用 ZaoBot 自己的扫描器判：它和 `/api/sites` 是同一套判据（文件名去掉
    // `.conf`），所以「列表里看得见的站」和「导入会撞上的站」永远是同一批。
    for it in &mut items {
        it.conflict = zaobot_sites::one(&zaobot_root, &it.domain)
            .await
            .map(|_| format!("ZaoBot 里已有同名站点 {}", it.domain));
        it.importable = it.conflict.is_none();
    }

    Ok(Json(view(
        Some(&host_root),
        exists,
        &zaobot_root,
        adopted,
        items,
        None,
    )))
}

/// `GET /api/sites/import/preview?source=<绝对路径>`
///
/// `source` **不限制目录**：宿主配置可能在 `/etc/nginx`、宝塔的 `vhost/nginx`，
/// 也可能在用户自己建的目录里。这是只读，不是写——写入边界管的是「别改别人的
/// 配置」，不是「别看」。
pub async fn preview(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Query(q): Query<PreviewQuery>,
) -> ApiResult<Json<Value>> {
    // 绝对路径 + 不含 `..` + 不含 NUL：用工具层同一个校验器，不在这里另写一套。
    let abs = zaobot_tools::AbsPath::new(&q.source).map_err(ApiError::BadRequest)?;
    let source = PathBuf::from(abs.as_str());

    // 不存在就 404。`source` 是调用方点名要看的那个文件，不是我们列出来的：
    // 它不在的时候，「预览」这件事不成立，返回一份空壳只会让前端多写一条分支
    // 去猜「空是没依赖还是没文件」。这与 `/api/sites/{domain}` 对不存在的站
    // 返回 404 是同一条约定。
    let md = tokio::fs::metadata(&source)
        .await
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ApiError::NotFound(source.display().to_string()),
            _ => ApiError::BadRequest(format!("读不了 {}：{e}", source.display())),
        })?;

    if !md.is_file() {
        return Err(ApiError::BadRequest(format!(
            "{} 不是普通文件（目录不能导入：导入的是一份配置，不是整棵 include 树）",
            source.display()
        )));
    }
    if md.len() > MAX_CONF_BYTES {
        return Err(ApiError::BadRequest(format!(
            "{} 有 {} 字节，超过 {}KB。这不像是单个站点配置，检查一下是不是选到了 nginx.conf",
            source.display(),
            md.len(),
            MAX_CONF_BYTES / 1024
        )));
    }

    let (text, over_cap, bytes) = read_capped(&source, MAX_CONF_BYTES).await?;
    let domain = domain_of(&source);
    let report = scan_deps(&text);
    let generator = detect_generator(&text);
    let conflict = zaobot_sites::one(site_root(&state), &domain)
        .await
        .map(|_| format!("ZaoBot 里已有同名站点 {domain}"));

    let (content, truncated) = truncate_at(&text, PREVIEW_BYTES);
    let vars = report
        .deps
        .iter()
        .filter(|d| d.kind == DepKind::Variable)
        .count();

    let mut warnings: Vec<String> = Vec::new();
    if let Some(g) = &generator
        && g.conflicts
    {
        warnings.push(format!(
            "这份配置由{}生成（命中 {}）。如果{}仍在管理它，两份副本会各自演化——建议先在{}里停用该站点。",
            g.label,
            g.evidence.join(" / "),
            g.label,
            g.label
        ));
    }
    if !report.is_empty() {
        warnings.push(format!(
            "配置依赖宿主上的 {} 个路径，导入后它们仍指向宿主原地（证书、站点文件、snippet 都不复制）。",
            report.deps.len()
        ));
    }
    if vars > 0 {
        warnings.push(format!(
            "有 {vars} 处值含变量，无法静态判断指向宿主上的哪里，导入前请自己核对。"
        ));
    }
    if let Some(c) = &conflict {
        warnings.push(format!(
            "{c}，导入会被拒绝——ZaoBot 不覆盖已有配置（要改配置请走编辑，那里有预演）。"
        ));
    }
    if truncated || over_cap {
        warnings.push(format!(
            "配置有 {bytes} 字节，这里只返回前 {}KB。导入复制的是完整文件。",
            PREVIEW_BYTES / 1024
        ));
    }

    let steps = next_steps(&domain, &source, conflict.is_some());

    Ok(Json(json!({
        "source": abs.as_str(),
        "exists": true,
        "bytes": bytes,
        "domain": domain,
        "conflict": conflict,
        "generator": generator,
        "deps": report.deps,
        "counts": report.counts,
        "content": content,
        "truncated": truncated,
        "warnings": warnings,
        "next_steps": steps,
    })))
}

#[derive(Debug, Deserialize)]
pub struct PreviewQuery {
    /// 宿主配置文件的绝对路径
    pub source: String,
}

/// 下一步该做什么。**每条都带真实路径**——ADR-011 决策三的分界线就在这：
/// 「请禁用原站」是废话，「rm /etc/nginx/sites-enabled/foo.com」才有人能照着做。
fn next_steps(domain: &str, source: &Path, conflict: bool) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();

    if conflict {
        steps.push(format!(
            "ZaoBot 里已有 {domain}。先在站点页删掉或改名那个站，再回来导入——导入不覆盖已有配置。"
        ));
    }
    // 无冲突时不推「怎么执行」的说明。
    //
    // 曾经这里写着「执行 site_import 剧本：POST /api/playbooks/site_import/run，
    // params 用 domain=…、source=…、site_root=…」。那是给开发者看的：用户既不知道
    // 怎么发 POST，也不需要知道 `site_root` 是什么——点「确认导入」就够了。
    // 而 `next_steps` 是**导入之后**要做的事，执行本身不在其中。

    steps.push(
        "导入后这个站在 ZaoBot 里是「已导入、未启用」——这是合法状态，不是失败（ADR-011 决策二）。"
            .to_string(),
    );

    // 宿主的启用位置和 source 未必是同一个文件：Debian 上 source 常在
    // sites-available，真正被加载的是 sites-enabled 里那条软链。删错的后果是
    // 「命令执行成功，站点还在跑」。
    //
    // 反过来更危险：**站本来就没启用**时不能给「rm」指令——那会删掉用户
    // sites-available 里的源配置。这时候只需要在 ZaoBot 里点「启用」。
    //
    // 「启用」这个按钮由 M11-06 补上（`site_enable` 剧本：查配置 → 建目录 →
    // 软链 → 校验 → reload → 验证）。ADR-011 决策二先写了「由用户自己做」，
    // 但那个入口当时不存在——文案说得出、按钮点不到，比不说更糟。
    match host_live_path(source) {
        Some(live) => steps.push(format!(
            "要让 ZaoBot 的这份生效：先 rm {}（宿主的目录，面板不会替你动），\
             再 systemctl reload nginx，最后回到站点页点「启用」。",
            live.display()
        )),
        None => steps.push(
            "宿主侧的这个站本来就没启用（sites-enabled 里没有它），所以不用动宿主的任何文件：\
             导入后直接回到站点页点「启用」即可。"
                .to_string(),
        ),
    }

    steps
}

/// 宿主上「这条配置被加载」的那个路径。
///
/// - `{...}/sites-available/foo.conf` 且兄弟目录 `sites-enabled/foo.conf` 存在
///   → 被加载的是那条软链，返回它
/// - 扁平目录（宝塔的 `vhost/nginx`）→ 被加载的就是文件自己
/// - `sites-available` 里但 `sites-enabled` 里没有 → **这个站没启用，返回 `None`**
///
/// `None` 这一支是必须的：早先的实现退化成返回 `source` 本身，于是「未启用」的站
/// 会得到一条 `rm <source>` 的指令——让用户删掉自己 sites-available 里的源配置。
/// 那比不给指令糟得多。
fn host_live_path(source: &Path) -> Option<PathBuf> {
    let is_available = source
        .parent()
        .is_some_and(|p| p.ends_with("sites-available"));
    if !is_available {
        return Some(source.to_path_buf());
    }
    let parent = source.parent().and_then(Path::parent)?;
    let name = source.file_name()?;
    let link = parent.join("sites-enabled").join(name);
    // symlink_metadata：软链指向的文件被删了（悬空链）它也算存在，而 nginx 读到
    // 悬空链会报错——那正是用户需要看到并处理的东西。
    std::fs::symlink_metadata(&link).ok().map(|_| link)
}

/// 列宿主目录里的站点。
///
/// 目录读不了就返回空——调用方已经用 `host_root_exists` 说明过了，
/// 这里再抛错只会变成两个地方说同一件事。
async fn host_sites(root: &Path) -> Vec<Importable> {
    let (list, enabled_dir) = layout(root);
    let Ok(mut rd) = tokio::fs::read_dir(&list).await else {
        return Vec::new();
    };

    let mut names: Vec<String> = Vec::new();
    loop {
        match rd.next_entry().await {
            Ok(Some(e)) => {
                let Some(name) = e.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if !is_conf_name(&name) {
                    continue;
                }
                if e.file_type().await.is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                names.push(name);
            }
            Ok(None) => break,
            Err(e) => {
                tracing::warn!(dir = %list.display(), error = %e, "读宿主站点目录时中断");
                break;
            }
        }
    }
    names.sort();

    let mut out = Vec::new();
    for name in names {
        let path = list.join(&name);
        let Ok((text, over_cap, bytes)) = read_capped(&path, MAX_CONF_BYTES).await else {
            tracing::warn!(path = %path.display(), "读不了宿主站点配置，跳过");
            continue;
        };
        let parsed = parse_conf(&text);
        // 目录里除了站点还有 README、mime.types 之类。没有 server 块的东西不是站，
        // 列出来只会让用户点进去看见一份「没有域名、没有端口」的空预览。
        if parsed.server_names.is_empty() && parsed.listens.is_empty() && parsed.root.is_none() {
            continue;
        }
        let enabled = match &enabled_dir {
            Some(dir) => tokio::fs::symlink_metadata(dir.join(&name)).await.is_ok(),
            // 扁平目录（宝塔）：在 include 范围内就等于已加载。
            None => true,
        };

        out.push(Importable {
            domain: name.strip_suffix(".conf").unwrap_or(&name).to_string(),
            server_names: parsed.server_names,
            root: parsed.root,
            listen: parsed.listens,
            bytes,
            config_path: path.display().to_string(),
            enabled,
            // 超过上限就不判断：半份配置里的指纹可能正好被截断，误报「宝塔」
            // 会让用户去宝塔里找一个不存在的站。
            generator: if over_cap {
                None
            } else {
                detect_generator(&text)
            },
            conflict: None,
            importable: false,
        });
    }
    out
}

/// 宿主站点目录的布局 → (清单目录, 已启用目录)。
///
/// 三种见得到的形状：
///
/// - `{root}/sites-available` + `{root}/sites-enabled`：ZaoBot 自己的布局，
///   Debian 系也常被包一层成这样
/// - 探测给的就是 `.../sites-enabled`：清单在兄弟目录 `sites-available`
/// - 宝塔：`*.conf` 直接摊在 `vhost/nginx` 里，没有 available/enabled 之分
fn layout(root: &Path) -> (PathBuf, Option<PathBuf>) {
    let avail = root.join("sites-available");
    if avail.is_dir() {
        let on = root.join("sites-enabled");
        return (avail, on.is_dir().then_some(on));
    }
    if root.ends_with("sites-enabled")
        && let Some(sibling) = root.parent().map(|p| p.join("sites-available"))
        && sibling.is_dir()
    {
        return (sibling, Some(root.to_path_buf()));
    }
    (root.to_path_buf(), None)
}

/// 列进来的文件名。去掉隐藏文件与运维留下的备份。
///
/// 备份要挡掉：宝塔机器上常见 `xxx.conf.bak-20260902`、`xxx.conf.bak-notport`
/// 这类同源副本，列出来用户就得在一堆几乎同名的条目里猜该导哪个，而导错的那份
/// 会先占住域名（ADR-011 决策六：冲突即拒绝），正确的反而导不进去。
fn is_conf_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') || name.ends_with('~') || name.ends_with(".swp") {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    ![".bak", ".old", ".orig", ".save", ".disabled"]
        .iter()
        .any(|s| lower.contains(s))
}

/// 读文件，最多读 `cap` 字节。返回 (文本, 是否被截断, 文件真实长度)。
///
/// 非 UTF-8 按 lossy 处理：宝塔机器上 GBK 注释的配置真的存在，
/// 因为一个编码问题拒绝预览，用户就失去了唯一的排查入口。
async fn read_capped(path: &Path, cap: u64) -> ApiResult<(String, bool, u64)> {
    use tokio::io::AsyncReadExt;

    let file = tokio::fs::File::open(path)
        .await
        .map_err(|e| ApiError::BadRequest(format!("读不了 {}：{e}", path.display())))?;
    let len = file
        .metadata()
        .await
        .map_err(|e| ApiError::BadRequest(format!("读不了 {} 的大小：{e}", path.display())))?
        .len();

    let mut buf = Vec::new();
    file.take(cap)
        .read_to_end(&mut buf)
        .await
        .map_err(|e| ApiError::BadRequest(format!("读不了 {}：{e}", path.display())))?;

    Ok((String::from_utf8_lossy(&buf).into_owned(), len > cap, len))
}

/// 按字节上限截断，但不切在字符中间。
fn truncate_at(s: &str, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s.to_string(), false);
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

/// 域名 = 文件名去掉 `.conf`，与 `crates/sites` 的 `Site.domain` 同一条规则。
///
/// Debian 的 `sites-available/default` 没有后缀，去掉的就是它自己——
/// 这时域名是 `default`，导入后文件名会是 `default.conf`。这比不列出它好。
fn domain_of(source: &Path) -> String {
    source
        .file_name()
        .map(|n| n.to_string_lossy())
        .and_then(|n| {
            n.strip_suffix(".conf")
                .map(str::to_string)
                .or(Some(n.into_owned()))
        })
        .unwrap_or_default()
}

/// 统一响应形状。三个「不知道为什么是空」的出口都走它，
/// 前端不需要为「没探测」「没 nginx」「目录不存在」写三套判断。
fn view(
    host_root: Option<&str>,
    host_root_exists: bool,
    zaobot_root: &Path,
    adopted: bool,
    items: Vec<Importable>,
    message: Option<&str>,
) -> Value {
    json!({
        "host_root": host_root,
        "host_root_exists": host_root_exists,
        "zaobot_root": zaobot_root.display().to_string(),
        "adopted": adopted,
        "count": items.len(),
        "items": items,
        "message": message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use zaobot_core::model::Identity;
    use zaobot_discover::{Component, Inventory};

    fn auth() -> AuthUser {
        AuthUser(Identity {
            user_id: 1,
            username: "admin".into(),
            must_change_password: false,
        })
    }

    fn state(name: &str) -> AppState {
        let cfg = zaobot_core::config::test_config(name);
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        AppState::for_test(cfg, db)
    }

    /// 每个测试一个独立宿主目录：测试并行跑，共用路径会互相踩。
    fn host_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "zaobot-import-{}-{}-{tag}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 把探测结果塞进 state——`importable` 只认这里，不认真实文件系统。
    async fn with_inventory(state: &AppState, site_dir: Option<&Path>) {
        let mut nginx = Component::absent("nginx", "Nginx");
        nginx.present = true;
        nginx.site_dir = site_dir.map(|p| p.display().to_string());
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

    fn write_zaobot_site(state: &AppState, domain: &str) {
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join(format!("{domain}.conf")),
            format!("server {{\n    listen 80;\n    server_name {domain};\n    root /var/www/{domain};\n}}\n"),
        )
        .unwrap();
    }

    const HOST_CONF: &str = "\
server {
    listen 80;
    listen [::]:80;
    server_name a.example.com www.a.example.com;
    root /var/www/a.example.com;
    include /etc/nginx/snippets/ssl-params.conf;
    ssl_certificate /etc/letsencrypt/live/a.example.com/fullchain.pem;
}
";

    // 1
    #[tokio::test]
    async fn importable_before_scan_returns_empty_with_message() {
        let state = state("import-noscan");
        let Json(v) = importable(State(state), auth()).await.unwrap();

        assert!(v["host_root"].is_null(), "不知道去哪找时不能编一个路径");
        assert!(!v["host_root_exists"].as_bool().unwrap());
        assert_eq!(v["count"], 0);
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
        let msg = v["message"].as_str().unwrap();
        assert!(msg.contains("探测"), "必须说清是探测没完成：{msg}");
    }

    // 2
    #[tokio::test]
    async fn importable_lists_host_site_when_zaobot_is_empty() {
        let host = host_dir("plain");
        std::fs::write(host.join("a.example.com.conf"), HOST_CONF).unwrap();

        let state = state("import-plain");
        with_inventory(&state, Some(&host)).await;

        let Json(v) = importable(State(state), auth()).await.unwrap();
        assert_eq!(v["host_root"], host.display().to_string());
        assert!(v["host_root_exists"].as_bool().unwrap());
        assert_eq!(v["count"], 1);

        let it = &v["items"][0];
        assert_eq!(it["domain"], "a.example.com");
        assert_eq!(it["server_names"].as_array().unwrap().len(), 2);
        assert_eq!(it["root"], "/var/www/a.example.com");
        assert_eq!(it["listen"].as_array().unwrap().len(), 2);
        assert!(it["bytes"].as_u64().unwrap() > 0);
        assert!(
            it["config_path"]
                .as_str()
                .unwrap()
                .ends_with("a.example.com.conf")
        );
        assert!(
            it["conflict"].is_null(),
            "ZaoBot 里没有同名站，冲突必须是 null"
        );
        assert!(it["importable"].as_bool().unwrap(), "无冲突就该能导");
        let _ = std::fs::remove_dir_all(&host);
    }

    // 3 —— 冲突是唯一能挡住导入的东西（ADR-011 决策六）
    #[tokio::test]
    async fn importable_marks_conflict_with_existing_zaobot_site() {
        let host = host_dir("conflict");
        std::fs::write(host.join("a.example.com.conf"), HOST_CONF).unwrap();

        let state = state("import-conflict");
        with_inventory(&state, Some(&host)).await;
        write_zaobot_site(&state, "a.example.com");

        let Json(v) = importable(State(state), auth()).await.unwrap();
        let it = &v["items"][0];
        assert!(!it["importable"].as_bool().unwrap());
        let c = it["conflict"].as_str().unwrap();
        assert!(c.contains("a.example.com"), "冲突文案要说明撞的是谁：{c}");
        let _ = std::fs::remove_dir_all(&host);
    }

    // 4 —— 宝塔指纹只警告，不阻止：用户可能就是想从宝塔搬走
    #[tokio::test]
    async fn importable_keeps_baota_site_importable() {
        let host = host_dir("baota");
        std::fs::write(
            host.join("bt.example.com.conf"),
            "#SSL-START SSL相关配置\nserver {\n    listen 80;\n    server_name bt.example.com;\n    root /www/wwwroot/bt.example.com;\n}\n#SSL-END\n",
        )
        .unwrap();

        let state = state("import-baota");
        with_inventory(&state, Some(&host)).await;

        let Json(v) = importable(State(state), auth()).await.unwrap();
        let it = &v["items"][0];
        assert_eq!(it["generator"]["kind"], "baota");
        assert!(it["generator"]["conflicts"].as_bool().unwrap());
        assert!(it["conflict"].is_null());
        assert!(
            it["importable"].as_bool().unwrap(),
            "宝塔指纹不是拒绝理由，只是警告"
        );
        let _ = std::fs::remove_dir_all(&host);
    }

    // 5 —— 宿主目录不存在：不报错，但 must 说清「没找到」
    #[tokio::test]
    async fn importable_reports_missing_host_dir() {
        let host = host_dir("gone");
        std::fs::remove_dir_all(&host).unwrap();

        let state = state("import-gone");
        with_inventory(&state, Some(&host)).await;

        let Json(v) = importable(State(state), auth()).await.unwrap();
        assert_eq!(v["count"], 0);
        assert!(
            !v["host_root_exists"].as_bool().unwrap(),
            "目录不在要如实说"
        );
    }

    // 6 —— 宝塔是扁平目录，里面还常混着 mime.types / README
    #[tokio::test]
    async fn importable_skips_files_without_server_block() {
        let host = host_dir("noise");
        std::fs::write(host.join("a.example.com.conf"), HOST_CONF).unwrap();
        std::fs::write(host.join("README.md"), "这里放站点配置").unwrap();
        std::fs::write(host.join("mime.types"), "types {\n    text/html html;\n}\n").unwrap();
        std::fs::write(host.join("a.example.com.conf.bak"), HOST_CONF).unwrap();
        // 宝塔运维留下的备份是这种形状：`.bak` 后面还带说明
        std::fs::write(
            host.join("a.example.com_17841.conf.bak-notport"),
            HOST_CONF.replace("listen 80", "listen 8080"),
        )
        .unwrap();

        let state = state("import-noise");
        with_inventory(&state, Some(&host)).await;

        let Json(v) = importable(State(state), auth()).await.unwrap();
        assert_eq!(v["count"], 1, "只有真的站该出现：{}", v["items"]);
        assert_eq!(v["items"][0]["domain"], "a.example.com");
        let _ = std::fs::remove_dir_all(&host);
    }

    // 7
    #[tokio::test]
    async fn preview_lists_dependencies_and_counts() {
        let host = host_dir("preview");
        let conf = host.join("a.example.com.conf");
        std::fs::write(&conf, HOST_CONF).unwrap();

        let state = state("preview-deps");
        let Json(v) = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: conf.display().to_string(),
            }),
        )
        .await
        .unwrap();

        assert!(v["exists"].as_bool().unwrap());
        assert_eq!(v["domain"], "a.example.com");
        assert_eq!(v["bytes"].as_u64().unwrap(), HOST_CONF.len() as u64);
        assert!(!v["truncated"].as_bool().unwrap());

        let deps = v["deps"].as_array().unwrap();
        assert!(!deps.is_empty(), "配置里有两个 include/证书，必须扫出来");
        let counts = v["counts"].as_object().unwrap();
        let sum: u64 = counts.values().map(|n| n.as_u64().unwrap()).sum();
        assert_eq!(
            sum,
            deps.len() as u64,
            "counts 必须与 deps 对得上：{counts:?}"
        );
        assert_eq!(counts["include"], 1);
        assert_eq!(counts["certificate"], 1);
        assert!(v["conflict"].is_null());
        assert!(
            !v["warnings"].as_array().unwrap().is_empty(),
            "有依赖就该有警告"
        );
        let _ = std::fs::remove_dir_all(&host);
    }

    // 8
    #[tokio::test]
    async fn preview_rejects_relative_source() {
        let state = state("preview-rel");
        let err = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: "etc/nginx/nginx.conf".into(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)), "相对路径必须 400");
    }

    // 9 —— 选 404 而不是 200 + exists:false
    #[tokio::test]
    async fn preview_missing_source_is_404() {
        let state = state("preview-missing");
        let gone = std::env::temp_dir().join("zaobot-import-definitely-not-here.conf");
        let _ = std::fs::remove_file(&gone);

        let err = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: gone.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, ApiError::NotFound(_)),
            "不存在的 source 是 404"
        );
    }

    // 10 —— 目录不能当配置导
    #[tokio::test]
    async fn preview_rejects_directory() {
        let host = host_dir("preview-dir");
        let state = state("preview-dir");
        let err = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: host.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        let _ = std::fs::remove_dir_all(&host);
    }

    // 11 —— 预览不是编辑器：32KB 就够了
    #[tokio::test]
    async fn preview_truncates_content_at_32k() {
        let host = host_dir("preview-big");
        let conf = host.join("big.example.com.conf");
        let mut body = String::from("server {\n    listen 80;\n    server_name big.example.com;\n");
        // 凑到 40KB 左右，仍在 256KB 的文件上限内
        while body.len() < 40 * 1024 {
            body.push_str("    # 填充，用一个注释把配置撑大\n");
        }
        body.push_str("}\n");
        std::fs::write(&conf, &body).unwrap();

        let state = state("preview-big");
        let Json(v) = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: conf.display().to_string(),
            }),
        )
        .await
        .unwrap();

        assert!(v["truncated"].as_bool().unwrap());
        let content = v["content"].as_str().unwrap();
        assert!(
            content.len() <= PREVIEW_BYTES,
            "content 必须 ≤ 32KB，实际 {}",
            content.len()
        );
        assert!(
            content.starts_with("server {"),
            "截断要从头开始，不是切一段"
        );
        assert_eq!(
            v["bytes"].as_u64().unwrap(),
            body.len() as u64,
            "bytes 报完整长度"
        );
        let _ = std::fs::remove_dir_all(&host);
    }

    // 12 —— 超过 256KB 就不是单个站点配置了
    #[tokio::test]
    async fn preview_rejects_oversized_file() {
        let host = host_dir("preview-huge");
        let conf = host.join("huge.conf");
        std::fs::write(&conf, "a".repeat((MAX_CONF_BYTES + 1) as usize)).unwrap();

        let state = state("preview-huge");
        let err = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: conf.display().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ApiError::BadRequest(_)));
        let _ = std::fs::remove_dir_all(&host);
    }

    // 13 —— next_steps 的价值全在「路径是真的」
    #[tokio::test]
    async fn preview_next_steps_carry_the_real_source_path() {
        let host = host_dir("next");
        let conf = host.join("a.example.com.conf");
        std::fs::write(&conf, HOST_CONF).unwrap();

        let state = state("preview-next");
        let Json(v) = preview(
            State(state),
            auth(),
            Query(PreviewQuery {
                source: conf.display().to_string(),
            }),
        )
        .await
        .unwrap();

        let steps: Vec<&str> = v["next_steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap())
            .collect();
        assert!(!steps.is_empty());
        let joined = steps.join("\n");
        assert!(!joined.contains("<path>"), "不能给占位符：{joined}");
        assert!(
            joined.contains("systemctl reload nginx"),
            "reload 这步必须说清楚"
        );
        assert!(
            joined.contains("未启用"),
            "要说明导入后是「已导入、未启用」这个合法状态：{joined}"
        );
        // 这几条是给用户看的，不是给开发者看的。
        // 接口路径、剧本 id、内部目录名出现在这里，用户只会以为自己要发 HTTP 请求。
        assert!(
            !joined.contains("/api/"),
            "不能把接口路径写进用户文案：{joined}"
        );
        assert!(
            !joined.contains("site_import"),
            "剧本 id 不该出现在这里：{joined}"
        );
        assert!(!joined.contains("params"), "参数名不该出现在这里：{joined}");
        let _ = std::fs::remove_dir_all(&host);
    }

    // 14 —— Debian：source 在 sites-available，真正生效的是 sites-enabled 的软链
    #[cfg(unix)]
    #[tokio::test]
    async fn next_steps_point_at_the_enabled_symlink() {
        let root = host_dir("debian");
        let avail = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::create_dir_all(&enabled).unwrap();
        let conf = avail.join("a.example.com.conf");
        std::fs::write(&conf, HOST_CONF).unwrap();
        std::os::unix::fs::symlink(&conf, enabled.join("a.example.com.conf")).unwrap();

        let steps = next_steps("a.example.com", &conf, false);
        let joined = steps.join("\n");
        assert!(
            joined.contains(&enabled.join("a.example.com.conf").display().to_string()),
            "要删的是 sites-enabled 里那条软链，不是 sites-available 的源文件：{joined}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 14b —— **站本来就没启用时不能给 rm 指令。**
    //
    // 早先 host_live_path 在 sites-enabled 找不到软链时退化成返回 source 本身，
    // 于是「未启用」的站会得到 `rm <sites-available/foo.conf>`——
    // 让用户删掉自己的源配置。这条比「不给指令」糟得多。
    #[cfg(unix)]
    #[tokio::test]
    async fn next_steps_never_tell_users_to_delete_an_unenabled_source() {
        let root = host_dir("notenabled");
        let avail = root.join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::create_dir_all(root.join("sites-enabled")).unwrap();
        let conf = avail.join("a.example.com.conf");
        std::fs::write(&conf, HOST_CONF).unwrap();
        // 故意不建 sites-enabled 里那条软链：这个站没启用

        let steps = next_steps("a.example.com", &conf, false);
        let joined = steps.join("\n");

        assert!(
            !joined.contains("rm "),
            "未启用的站不能让用户 rm，那会删掉 sites-available 里的源配置：{joined}"
        );
        assert!(
            !joined.contains(&conf.display().to_string()),
            "源路径不该出现在「要删掉」的语境里：{joined}"
        );
        assert!(
            joined.contains("本来就没启用") || joined.contains("不用动宿主"),
            "要说清不需要动宿主：{joined}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // 15 —— 两个接口都必须在鉴权后面
    #[tokio::test]
    async fn import_routes_require_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = crate::build_router(state("import-auth"));
        for uri in [
            "/api/sites/importable",
            "/api/sites/import/preview?source=/etc/nginx/nginx.conf",
        ] {
            let resp = app
                .clone()
                .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "{uri} 必须先过鉴权"
            );
        }
    }

    #[test]
    fn truncate_never_splits_a_char() {
        // 中文：3 字节一个字，切在 4 上会切进第二个字中间
        let s = "中文中文";
        let (out, t) = truncate_at(s, 4);
        assert!(t);
        assert_eq!(out, "中", "必须退到字符边界");
        let (out, t) = truncate_at(s, 6);
        assert!(t);
        assert_eq!(out, "中文");
        assert_eq!(truncate_at(s, 12), (s.to_string(), false));
    }
}
