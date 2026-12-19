//! 前端资源分发：编译期把 Vite 产物（`web/next/**`）编进二进制。
//!
//! 阶段 D4（ADR-023）后旧界面已删除。现在的出口：
//!
//! - `/` 与 `/index.html`：v2 入口（`no-cache` + ETag）
//! - `/next/*`：v2 资源（`/next/assets/**` 一年 immutable）
//! - 前端应用路径（clean URL）：`/files`、`/sites/:domain` 等与前端
//!   `route-paths.json` 同步的白名单，与 `/` 同一个 v2 壳（`no-cache` + ETag + `Vary: Accept`），见 [`init_routes`]
//! - 其余：404（含 `/v/<哈希>/…`、旧的无前缀资源）
//!
//! 白名单来自 `web-next/src/lib/route-paths.json`（build.rs 复制到 OUT_DIR 后
//! `include_str!` 嵌入），前端路由表与这里不各写一份。
//!
//! 部署只有一个文件，没有 nginx 也能跑；运行期不读磁盘，也没有开发热更新分支。
//! 开发前端请用 `cd web-next && npm run dev` + 正常 `zaobot serve`。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

// 注意：RustEmbed 的产物变化不会自动触发 cargo 重编；发布前若只改了 web-next 资产，
// 需要重新编译 zaobot-server（或用 build --fresh），否则二进制会带着旧前端。
/// 前端产物直接编进二进制。`web/` 下只剩 `next/`。
#[derive(RustEmbed)]
#[folder = "web/"]
pub struct Assets;

/// 带内容哈希的资源可以放心缓存一年；URL 变了缓存自然失效。
const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";

/// 首次解压后的资产。`rust-embed` 的 `compression` 特性让每次 `get` 都解压，
/// 而资产在编译期固定、运行期不可变，所以解压一次后常驻。
struct CachedAsset {
    /// `axum::body::Bytes`：clone 只是引用计数，304/200 都直接复用。
    data: Bytes,
    /// 带引号的 FNV-1a ETag，与未缓存时逐字节一致。
    etag: String,
}

/// 进程内只读资产缓存。上限约等于全部内嵌资产解压后的总大小（当前约 7MB，
/// 123 个文件）；资产集合在编译期由 `rust-embed` 固定，进程生命周期内不需要失效
/// 或淘汰。
fn asset_cache() -> &'static Mutex<HashMap<String, Arc<CachedAsset>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<CachedAsset>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 查缓存。锁只覆盖一次 HashMap 查询，`Arc` 克隆后立刻释放；poisoning 时
/// 直接取回内部数据（缓存是不变量，毒化不影响正确性）。
fn cached_asset(key: &str) -> Option<Arc<CachedAsset>> {
    let cache = asset_cache();
    let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.get(key).cloned()
}

/// 写入首次解压结果。并发下可能有两个请求同时未命中；先到者胜出，后来者
/// 复用已存在的项，不覆盖也不重复插入。
fn insert_cached_asset(key: &str, asset: &Arc<CachedAsset>) -> Arc<CachedAsset> {
    let cache = asset_cache();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| Arc::clone(asset))
        .clone()
}

/// 前端路由清单（唯一来源：`web-next/src/lib/route-paths.json`）。
///
/// `build.rs` 在编译前把该文件复制到 `OUT_DIR` 并登记 `rerun-if-changed`；
/// 复制或解析失败是构建失败，不是运行期空表。
const ROUTE_PATHS_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/route-paths.json"));

/// 启动时解析一次；非法清单直接让启动失败。
static APP_ROUTES: OnceLock<Vec<String>> = OnceLock::new();

/// 初始化 clean URL 白名单。`build_router` 启动时调用，重复调用是 no-op。
pub fn init_routes() -> Result<(), String> {
    if APP_ROUTES.get().is_some() {
        return Ok(());
    }
    let routes = parse_route_manifest(ROUTE_PATHS_JSON)?;
    let _ = APP_ROUTES.set(routes);
    Ok(())
}

/// 已解析的路径清单（顺序与前端 `ROUTES` 一致）。测试也用这个函数防漂移。
pub fn app_route_paths() -> &'static [String] {
    APP_ROUTES
        .get_or_init(|| parse_route_manifest(ROUTE_PATHS_JSON).unwrap_or_else(|e| panic!("{e}")))
}

fn parse_route_manifest(raw: &str) -> Result<Vec<String>, String> {
    let paths: Vec<String> =
        serde_json::from_str(raw).map_err(|e| format!("route-paths.json 不是合法 JSON：{e}"))?;
    if paths.is_empty() {
        return Err("route-paths.json 不能为空".into());
    }
    let mut seen = HashSet::new();
    for path in &paths {
        validate_app_path(path)?;
        if !seen.insert(path.as_str()) {
            return Err(format!("route-paths.json 有重复路径：{path}"));
        }
    }
    Ok(paths)
}

/// 白名单条目只能是「/ 开头的精确路径」或「最后一段一个 `:param`」。
fn validate_app_path(path: &str) -> Result<(), String> {
    let bad = |why: &str| Err(format!("route-paths.json 路径 `{path}` 非法：{why}"));
    if !path.starts_with('/') {
        return bad("必须以 / 开头");
    }
    if path.contains("//") {
        return bad("不能含 //");
    }
    if path.contains('%') {
        return bad("不能含百分号编码");
    }
    if path.contains("..") {
        return bad("不能含 ..");
    }
    if path.contains('\\') || path.contains('\0') || path.chars().any(|c| c.is_control()) {
        return bad("不能含反斜杠、NUL 或控制字符");
    }
    if path.contains('*') || path.contains('?') || path.contains('#') {
        return bad("只能有路径形态（不支持通配与 query）");
    }
    if path == "/" {
        return Ok(());
    }
    let segments: Vec<&str> = path[1..].split('/').collect();
    if segments.iter().any(|s| s.is_empty()) {
        return bad("不能有空段");
    }
    let params = segments.iter().filter(|s| s.starts_with(':')).count();
    if params > 1 {
        return bad("最多一个参数段");
    }
    for (i, segment) in segments.iter().enumerate() {
        if let Some(name) = segment.strip_prefix(':') {
            if i + 1 != segments.len() {
                return bad("参数段只能在最后");
            }
            if name.is_empty()
                || !name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return bad("参数名只能用字母、数字、_ 或 -");
            }
        }
    }
    Ok(())
}

/// 结束段为 `:param` 时返回（前缀，参数名）；精确路径返回 `None`。
fn param_prefix(pattern: &str) -> Option<(&str, &str)> {
    let (prefix, last) = pattern.rsplit_once('/')?;
    Some((prefix, last.strip_prefix(':')?))
}

/// 原始 `uri.path()` 是否是 manifest 内的应用路径。
///
/// 不做 SPA catch-all：只有 manifest 内的精确路径与两条单段参数路径命中；
/// 其余 404。匹配前后会拒绝百分号编码、`..`、反斜杠、NUL/控制字符与 `//`，
/// 单尾斜杠归一。
fn clean_path_is_app_route(raw: &str) -> bool {
    let Some(path) = normalize_clean_path(raw) else {
        return false;
    };
    app_route_paths().iter().any(|pattern| {
        if let Some((prefix, _)) = param_prefix(pattern) {
            path.strip_prefix(prefix)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(valid_route_segment)
        } else {
            path == *pattern
        }
    })
}

fn normalize_clean_path(raw: &str) -> Option<String> {
    if !raw.starts_with('/') {
        return None;
    }
    if raw.contains('%') || raw.contains('\\') || raw.contains('\0') || raw.contains("//") {
        return None;
    }
    if raw.chars().any(|c| c.is_control()) {
        return None;
    }
    if raw.split('/').any(|segment| segment == "..") {
        return None;
    }
    if raw == "/" {
        return Some("/".to_string());
    }
    let mut path = raw;
    if path.ends_with('/') {
        path = &path[..path.len() - 1];
    }
    Some(path.to_string())
}

fn valid_route_segment(segment: &str) -> bool {
    !segment.is_empty() && segment != "." && segment != ".." && !segment.contains('/')
}

/// clean URL 只认显式 `Accept: text/html` 且 q>0。
///
/// 遍历 `get_all`（多个 Accept 头）、按逗号分段、忽略参数；`text/html;level=1`
/// 视为接受，`q=0` / 非法 q / 缺失 / `*/*` / `application/json` 一律不接受。
fn accepts_html(headers: &HeaderMap) -> bool {
    for value in headers.get_all(header::ACCEPT) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for part in raw.split(',') {
            let mut pieces = part.split(';');
            let media = pieces.next().unwrap_or("").trim();
            if !media.eq_ignore_ascii_case("text/html") {
                continue;
            }
            let mut q_ok = true;
            for parameter in pieces {
                if let Some((name, value)) = parameter.trim().split_once('=') {
                    if name.trim().eq_ignore_ascii_case("q") {
                        q_ok = value
                            .trim()
                            .parse::<f64>()
                            .map(|q| q > 0.0)
                            .unwrap_or(false);
                    }
                }
            }
            if q_ok {
                return true;
            }
        }
    }
    false
}

/// 交给 axum 的 fallback。路由见模块文档。
pub async fn serve(method: Method, uri: Uri, req_headers: HeaderMap) -> Response {
    let raw_path = uri.path();
    let raw = raw_path.trim_start_matches('/');
    let path = if raw.is_empty() { "index.html" } else { raw };

    if path == "next" {
        return serve_next("", &req_headers);
    }
    if let Some(rest) = path.strip_prefix("next/") {
        return serve_next(rest, &req_headers);
    }

    // `/v/<构建哈希>/…` 随旧界面一起退役。旧书签/旧缓存里的地址一律 404，
    // 不做 410，也不回退到新文件——半新半旧比重新下载难查得多。
    if path.strip_prefix("v/").is_some() {
        return not_found();
    }

    // `/` 与 `/index.html` 恒为 v2 入口；入口按 `no-cache` + ETag 语义发。
    if path == "index.html" {
        return serve_next("", &req_headers);
    }

    // 前端应用路径（clean URL）：只对 manifest 白名单返回同一个 v2 壳。
    // 旧的无前缀资源（`/js/main.js`、`/assets/…`、`/vendor/…`、`/kit*.html`）
    // 不命中白名单，未知路径仍 404（N-01 安全姿态不变）。
    serve_clean_url(&method, raw_path, &req_headers)
}

/// clean URL 分支。只放行 GET/HEAD + 显式 `Accept: text/html` + manifest 命中。
fn serve_clean_url(method: &Method, raw_path: &str, req_headers: &HeaderMap) -> Response {
    if *method != Method::GET && *method != Method::HEAD {
        return not_found_clean();
    }
    if !accepts_html(req_headers) {
        return not_found_clean();
    }
    if !clean_path_is_app_route(raw_path) {
        return not_found_clean();
    }

    // 与 `/` 同一个壳：同一 ETag、`no-cache`、CSP 由最外层中间件加。
    // `Vary: Accept` 用 append，保留 CompressionLayer 可能加上的 Accept-Encoding。
    let mut resp = serve_next("", req_headers);
    resp.headers_mut()
        .append(header::VARY, HeaderValue::from_static("Accept"));
    if *method == Method::HEAD {
        *resp.body_mut() = Body::empty();
    }
    resp
}

/// 前端 v2 的 `/next/` 分发（F-01）。
///
/// - `index.html`（及任何无哈希入口）：`no-cache` + ETag，命中时 304
/// - `next/assets/**`：文件名带内容哈希，一年 `immutable`
/// - 其余（favicon、boot-theme.js）：`no-cache` + ETag
/// - 资产首次从 `rust-embed` 解压后进进程内缓存，后续请求直接复用
fn serve_next(rel: &str, req_headers: &HeaderMap) -> Response {
    let rel = if rel.is_empty() { "index.html" } else { rel };
    if !static_rel_ok(rel) {
        return (StatusCode::BAD_REQUEST, "bad path").into_response();
    }
    // `uri.path()` 在 axum 里已经是 &str（URI 本身是 ASCII 字节串），
    // 不存在非 UTF-8 的输入；百分号编码一律拒绝，避免 `%2e%2e` 这类绕过。
    let key = format!("next/{rel}");
    // 命中缓存时不再解压；未命中才走 rust-embed（compression 会解压）。
    // 锁内只有 HashMap 操作，`Assets::get` 与响应构造都在锁外。
    let asset = match cached_asset(&key) {
        Some(asset) => asset,
        None => {
            let Some(file) = Assets::get(&key) else {
                return not_found();
            };
            let data = Bytes::from(file.data.into_owned());
            let etag = format!("\"{}\"", fnv1a(&data));
            let asset = Arc::new(CachedAsset { data, etag });
            insert_cached_asset(&key, &asset)
        }
    };
    let etag = asset.etag.as_str();
    let cache = if rel.starts_with("assets/") {
        IMMUTABLE_CACHE
    } else {
        "no-cache"
    };

    if if_none_match(req_headers, etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
        if let Ok(v) = HeaderValue::from_str(etag) {
            headers.insert(header::ETAG, v);
        }
        return resp;
    }

    let mut resp = asset.data.clone().into_response();
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime_of(rel)));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    if let Ok(v) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, v);
    }
    resp
}

/// `/next/` 的相对路径白名单式检查：拒绝 `..`、绝对路径、反斜杠、
/// NUL 与百分号编码。资源本身是 ASCII；这条检查只做显眼的纵深防御，真正的边界
/// 是 rust-embed 的精确 key。
fn static_rel_ok(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains("..")
        && !rel.starts_with('/')
        && !rel.contains('\\')
        && !rel.contains('\0')
        && !rel.contains('%')
}

/// `If-None-Match` 按逗号分隔，允许 `*` 与 `W/` 前缀。
fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    let Some(value) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    value.split(',').any(|part| {
        let tag = part.trim();
        tag == "*" || tag == etag || tag.strip_prefix("W/").is_some_and(|t| t == etag)
    })
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "404 - 资源不存在").into_response()
}

/// clean URL 的 404：纯文本、不是 HTML，并带 `Vary: Accept` 与 `no-store`——
/// 否则共享缓存可能把给 JSON 客户端（`Accept: application/json`）的 404 缓存
/// 下来，再当作 HTML 页面返回给浏览器。
fn not_found_clean() -> Response {
    let mut resp = (StatusCode::NOT_FOUND, "404 - 资源不存在").into_response();
    resp.headers_mut()
        .append(header::VARY, HeaderValue::from_static("Accept"));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// FNV-1a 64。ETag 只需要「内容变了 ETag 就变」，不承担抗碰撞职责。
fn fnv1a(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

fn mime_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_covers_core_types() {
        assert!(mime_of("index.html").starts_with("text/html"));
        assert_eq!(mime_of("assets/x.js"), "text/javascript; charset=utf-8");
        assert_eq!(mime_of("assets/x.css"), "text/css; charset=utf-8");
    }

    #[test]
    fn fnv_is_stable() {
        assert_eq!(fnv1a(b""), "cbf29ce484222325");
        assert_eq!(fnv1a(b"a"), "af63dc4c8601ec8c");
    }

    // ---------- `/` 与 `/index.html`：恒 v2 ----------

    #[tokio::test]
    async fn root_and_index_are_v2_with_no_cache_and_etag() {
        let next_html = Assets::get("next/index.html")
            .expect("next/index.html 必须被嵌入")
            .data
            .into_owned();

        for path in ["/", "/index.html"] {
            let (status, headers, body) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(body, next_html, "{path} 必须是 v2 入口");
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains("/next/assets/"),
                "{path} 必须引用 /next/ 产物"
            );
            assert!(!text.contains("/v/"), "{path} 不该带旧前缀");
            assert!(text.contains("lang=\"zh-CN\""), "{path} 的 lang 是 zh-CN");
            assert!(
                text.contains("/next/boot-theme.js"),
                "{path} 首帧主题脚本不可缺"
            );
            assert_eq!(
                headers
                    .get(header::CACHE_CONTROL)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "no-cache",
                "{path}"
            );
            let etag = headers.get(header::ETAG).unwrap().to_str().unwrap();
            assert_eq!(etag, format!("\"{}\"", fnv1a(&next_html)), "{path}");

            let mut req = HeaderMap::new();
            req.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
            let (status, headers, body) = get(path, req).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "{path}");
            assert!(body.is_empty(), "{path} 的 304 不带 body");
            assert_eq!(
                headers
                    .get(header::CACHE_CONTROL)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "no-cache",
                "{path}"
            );
        }
    }

    #[tokio::test]
    async fn root_never_serves_v1_even_with_cache_busting_query() {
        // 查询参数不能改变入口。
        let (status, _, body) = get("/?cache=1", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
        assert!(String::from_utf8_lossy(&body).contains("/next/assets/"));
    }

    // ---------- /next/（前端 v2） ----------

    #[tokio::test]
    async fn next_entry_is_no_cache_with_etag_and_304() {
        for path in ["/next", "/next/", "/next/index.html"] {
            let (status, headers, body) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(
                headers
                    .get(header::CACHE_CONTROL)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "no-cache",
                "{path}"
            );
            let etag = headers.get(header::ETAG).unwrap().to_str().unwrap();
            let text = String::from_utf8_lossy(&body);
            assert!(
                text.contains("/next/assets/"),
                "{path} 必须引用 /next/ 产物"
            );
            assert!(!text.contains("/v/"), "{path} 不该带旧前缀");
            assert!(text.contains("lang=\"zh-CN\""), "{path} 的 lang 是 zh-CN");
            assert!(
                text.contains("/next/boot-theme.js"),
                "{path} 首帧主题脚本不可缺"
            );

            let mut req = HeaderMap::new();
            req.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
            let (status, headers, body) = get(path, req).await;
            assert_eq!(status, StatusCode::NOT_MODIFIED, "{path}");
            assert!(body.is_empty(), "{path} 的 304 不带 body");
            assert_eq!(
                headers
                    .get(header::CACHE_CONTROL)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "no-cache"
            );
        }
    }

    #[tokio::test]
    async fn next_assets_are_immutable_with_content_etag() {
        let mut checked = 0;
        for rel in Assets::iter() {
            if !rel.starts_with("next/assets/") {
                continue;
            }
            let (status, headers, body) = get(&format!("/{rel}"), HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{rel}");
            let cache = headers
                .get(header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap();
            assert!(
                cache.contains("immutable"),
                "{rel} 的 cache-control 是 {cache}"
            );
            assert!(cache.contains("max-age=31536000"), "{rel}");
            let etag = headers.get(header::ETAG).unwrap().to_str().unwrap();
            assert_eq!(etag, format!("\"{}\"", fnv1a(&body)), "{rel}");
            checked += 1;
        }
        assert!(checked >= 3, "至少应嵌入 JS/CSS/字体各一，实际 {checked}");
    }

    #[tokio::test]
    async fn next_non_hashed_files_use_no_cache() {
        for rel in ["/next/favicon.svg", "/next/boot-theme.js"] {
            let (status, headers, _) = get(rel, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{rel}");
            assert_eq!(
                headers
                    .get(header::CACHE_CONTROL)
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "no-cache",
                "{rel}"
            );
            assert!(headers.get(header::ETAG).is_some(), "{rel} 必须有 ETag");
        }
    }

    #[tokio::test]
    async fn next_traversal_is_rejected() {
        for path in [
            "/next/../Cargo.toml",
            "/next/%2e%2e/Cargo.toml",
            "/next//Cargo.toml",
            "/next/assets/../../Cargo.toml",
        ] {
            let (status, _, body) = get(path, HeaderMap::new()).await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
                "{path} 实际是 {status}"
            );
            let text = String::from_utf8_lossy(&body);
            assert!(
                !text.contains("[package]"),
                "{path} 绝不能读到仓库文件：{text}"
            );
        }
    }

    #[tokio::test]
    async fn next_unknown_path_is_404() {
        let (status, _, _) = get("/next/nope.js", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    /// 同一资产连续请求必须得到逐字节相同的响应，且第二次命中缓存
    /// （同一个 `Arc`，不再重新解压/计算 ETag）。
    #[tokio::test]
    async fn next_asset_cache_reuses_first_decompression() {
        let key = Assets::iter()
            .find(|p| p.starts_with("next/assets/") && p.ends_with(".js"))
            .expect("至少应嵌入一个 /next/assets/*.js")
            .into_owned();
        let url = format!("/{key}");

        let (status1, headers1, body1) = get(&url, HeaderMap::new()).await;
        assert_eq!(status1, StatusCode::OK, "{url}");
        let etag1 = header_str(&headers1, header::ETAG).to_string();
        let content_type1 = header_str(&headers1, header::CONTENT_TYPE).to_string();
        let cache1 = header_str(&headers1, header::CACHE_CONTROL).to_string();
        assert!(cache1.contains("immutable"), "{url} 必须是 immutable");
        let len1 = content_length(&headers1);
        if let Some(len) = len1 {
            assert_eq!(len, body1.len(), "{url} 的 Content-Length 必须等于 body");
        }

        let cached_before = cached_asset(&key).expect("首次请求后资产必须进缓存");
        assert_eq!(&cached_before.data[..], &body1[..], "{url}");
        assert_eq!(cached_before.etag, etag1);

        let (status2, headers2, body2) = get(&url, HeaderMap::new()).await;
        assert_eq!(status2, StatusCode::OK, "{url}");
        assert_eq!(body2, body1, "{url} 两次 body 必须逐字节一致");
        assert_eq!(header_str(&headers2, header::ETAG), etag1, "{url}");
        assert_eq!(
            header_str(&headers2, header::CONTENT_TYPE),
            content_type1,
            "{url}"
        );
        assert_eq!(
            header_str(&headers2, header::CACHE_CONTROL),
            cache1,
            "{url}"
        );
        assert_eq!(
            content_length(&headers2),
            len1,
            "{url} 的 Content-Length 两次必须一致"
        );

        let cached_after = cached_asset(&key).expect("命中缓存后条目仍在");
        assert!(
            Arc::ptr_eq(&cached_before, &cached_after),
            "{url} 第二次必须复用同一个缓存项（不重复插入）"
        );

        // 缓存命中路径的 304 语义不变
        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, etag1.parse().unwrap());
        let (status, headers, body) = get(&url, req).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "{url}");
        assert!(body.is_empty(), "{url} 的 304 不带 body");
        assert_eq!(header_str(&headers, header::ETAG), etag1);
        assert!(header_str(&headers, header::CACHE_CONTROL).contains("immutable"));
    }

    /// 入口两次请求：ETag 不变，第二次带 If-None-Match 仍是 304。
    #[tokio::test]
    async fn root_repeated_requests_keep_same_etag_and_304() {
        let (status1, headers1, body1) = get("/", HeaderMap::new()).await;
        assert_eq!(status1, StatusCode::OK);
        let etag = header_str(&headers1, header::ETAG).to_string();
        assert_eq!(etag, root_etag());

        let (status2, headers2, body2) = get("/", HeaderMap::new()).await;
        assert_eq!(status2, StatusCode::OK);
        assert_eq!(body2, body1);
        assert_eq!(header_str(&headers2, header::ETAG), etag);
        assert_eq!(header_str(&headers2, header::CACHE_CONTROL), "no-cache");

        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let (status3, headers3, body3) = get("/", req).await;
        assert_eq!(status3, StatusCode::NOT_MODIFIED);
        assert!(body3.is_empty(), "304 不带 body");
        assert_eq!(header_str(&headers3, header::ETAG), etag);
        assert_eq!(header_str(&headers3, header::CACHE_CONTROL), "no-cache");
    }

    // ---------- 旧出口全部 404 ----------

    #[tokio::test]
    async fn v_prefix_and_old_unprefixed_assets_are_404() {
        for path in [
            "/v/",
            "/v/210184c119/js/main.js",
            "/v/210184c119/assets/css/base.css",
            "/v/deadbeef00/vendor/preact.mjs",
            "/js/main.js",
            "/js/lib/api.js",
            "/assets/css/base.css",
            "/assets/img/favicon.svg",
            "/vendor/preact.mjs",
            "/kit.html",
            "/kit-data.html",
            "/js/kit.js",
            "/app.js",
        ] {
            let (status, _, _) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} 必须 404");
        }
    }

    #[tokio::test]
    async fn traversal_never_reads_repo_files() {
        for path in ["/../Cargo.toml", "/%2e%2e/Cargo.toml", "//Cargo.toml"] {
            let (status, _, body) = get(path, HeaderMap::new()).await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
                "{path} 实际是 {status}"
            );
            assert!(!String::from_utf8_lossy(&body).contains("[package]"));
        }
    }

    #[test]
    fn embedded_contains_only_web_next_artifacts() {
        assert!(
            Assets::get("next/index.html").is_some(),
            "v2 入口必须被嵌入"
        );
        for rel in Assets::iter() {
            assert!(rel.starts_with("next/"), "旧资产不该再被嵌入：{rel}");
        }
        for rel in [
            "index.html",
            "js/main.js",
            "assets/css/base.css",
            "vendor/preact.mjs",
        ] {
            assert!(Assets::get(rel).is_none(), "{rel} 已删除，不能再被嵌入");
        }
    }

    // ---------- clean URL 白名单（R-18） ----------

    #[test]
    fn route_manifest_parses_and_matches_expected_v2_paths() {
        let expected = [
            "/",
            "/bot",
            "/assistants",
            "/assistants/apps",
            "/timers",
            "/assistants/knowledge",
            "/sites",
            "/sites/:domain",
            "/apps",
            "/databases",
            "/containers",
            "/files",
            "/metrics",
            "/security",
            "/security/firewall",
            "/security/waf",
            "/security/ssh",
            "/security/audit",
            "/security/:section",
            "/logs",
            "/approvals",
            "/env",
            "/services",
            "/disks",
            "/users",
            "/network",
            "/settings",
            "/settings/:section",
        ];
        let actual: Vec<&str> = app_route_paths().iter().map(String::as_str).collect();
        assert_eq!(
            actual,
            expected,
            "route-paths.json 必须恰好是这 {} 条、顺序与前端 ROUTES 一致",
            expected.len()
        );
        assert!(init_routes().is_ok(), "重复初始化是 no-op");
        for pattern in app_route_paths() {
            assert!(pattern.starts_with('/'), "{pattern}");
            assert!(!pattern.starts_with("/api"), "{pattern} 不能遮蔽 API");
        }
    }

    #[test]
    fn route_manifest_rejects_bad_patterns() {
        for raw in [
            r#"["files"]"#,
            r#"["/files/../x"]"#,
            r#"["/files%2f"]"#,
            r#"["//files"]"#,
            r#"["/files\\x"]"#,
            r#"["/files/*"]"#,
            r#"["/sites/:domain/x"]"#,
            r#"["/sites/:domain/:id"]"#,
            r#"["/sites/:"]"#,
            r#"[]"#,
            r#"["/files","/files"]"#,
            "not json",
        ] {
            assert!(
                parse_route_manifest(raw).is_err(),
                "{raw} 必须让启动失败（不能静默空表）"
            );
        }
    }

    #[tokio::test]
    async fn clean_urls_return_the_same_v2_shell() {
        let html = next_html();
        let etag = root_etag();
        let mut checked = 0;
        for path in app_route_paths()
            .iter()
            .filter(|p| *p != "/" && !p.contains(':'))
        {
            let (status, headers, body) = get(path.as_str(), HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(body, html, "{path} 必须是同一个 v2 壳");
            assert_eq!(
                header_str(&headers, header::CONTENT_TYPE),
                "text/html; charset=utf-8",
                "{path}"
            );
            assert_eq!(
                header_str(&headers, header::CACHE_CONTROL),
                "no-cache",
                "{path}"
            );
            assert!(!header_str(&headers, header::CACHE_CONTROL).contains("immutable"));
            assert_eq!(
                header_str(&headers, header::ETAG),
                etag,
                "{path} 与 / 同 ETag"
            );
            assert!(
                headers
                    .get_all(header::VARY)
                    .iter()
                    .any(|v| v.to_str().unwrap().eq_ignore_ascii_case("accept")),
                "{path} 必须带 Vary: Accept"
            );
            checked += 1;
        }
        let static_paths = app_route_paths()
            .iter()
            .filter(|p| *p != "/" && !p.contains(':'))
            .count();
        assert_eq!(
            checked, static_paths,
            "静态白名单条数必须与路线清单一致（去掉 / 与参数路径）"
        );
    }

    #[tokio::test]
    async fn clean_url_params_are_one_segment_only() {
        for path in [
            "/sites/example.com",
            "/settings/theme",
            "/settings/account",
            "/sites/",
        ] {
            let (status, _, body) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(body, next_html(), "{path}");
        }
        for path in [
            "/sites/a/b",
            "/sites/a/b",
            "/settings/a/b",
            "/apps/x",
            "/sites/.",
        ] {
            let (status, _, _) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} 必须 404");
        }
    }

    #[tokio::test]
    async fn clean_url_unknown_paths_stay_404() {
        for path in [
            "/nope",
            "/files/x",
            "/overview",
            "/playbooks",
            "/runs",
            "/health",
            "/favicon.svg",
            "/kit.html",
            "/index.htm",
        ] {
            let (status, headers, body) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} 必须 404");
            assert!(
                !String::from_utf8_lossy(&body).contains(r#"<div id="root">"#),
                "{path} 的 404 不能是 HTML"
            );
            assert!(
                !header_str(&headers, header::CONTENT_TYPE).starts_with("text/html"),
                "{path} 的 content-type 不能是 HTML"
            );
            assert_eq!(
                header_str(&headers, header::CACHE_CONTROL),
                "no-store",
                "{path}"
            );
            assert!(
                headers
                    .get_all(header::VARY)
                    .iter()
                    .any(|v| v.to_str().unwrap().eq_ignore_ascii_case("accept")),
                "{path} 的 404 也要 Vary: Accept"
            );
        }
    }

    #[tokio::test]
    async fn clean_url_requires_get_or_head_and_html_accept() {
        for method in [Method::POST, Method::PUT, Method::DELETE, Method::PATCH] {
            let (status, _, _) = send(method.clone(), "/files", accept("text/html")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} /files 必须 404");
        }

        // 无 Accept / */* / JSON 一律 404
        for headers in [
            HeaderMap::new(),
            accept("*/*"),
            accept("application/json"),
            accept("text/html;q=0"),
            accept("text/html;q=0.0"),
            accept("text/html;q=0.000"),
        ] {
            let (status, _, body) = send(Method::GET, "/files", headers).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "Accept 不符合时必须 404");
            assert!(!String::from_utf8_lossy(&body).contains("<div id=\"root\">"));
        }

        // 正常与健壮解析：大小写、q、level 参数、多值/多 Accept 头
        for accept_value in [
            "text/html",
            "TEXT/HTML",
            "text/html;q=0.9",
            "text/html;level=1",
            "application/json, text/html;q=0.1",
            "text/html;q=1.0;level=2",
        ] {
            let (status, _, _) = send(Method::GET, "/files", accept(accept_value)).await;
            assert_eq!(status, StatusCode::OK, "Accept: {accept_value} 必须命中");
        }
        let mut multi = HeaderMap::new();
        multi.append(header::ACCEPT, HeaderValue::from_static("application/json"));
        multi.append(header::ACCEPT, HeaderValue::from_static("text/html"));
        let (status, _, _) = send(Method::GET, "/files", multi).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "多个 Accept 头里有一个 text/html 即可"
        );

        let (status, headers, body) = send(Method::HEAD, "/files", accept("text/html")).await;
        assert_eq!(status, StatusCode::OK, "HEAD /files 与 GET 同状态");
        assert!(body.is_empty(), "HEAD 不带 body");
        assert_eq!(header_str(&headers, header::ETAG), root_etag());
        assert_eq!(header_str(&headers, header::CACHE_CONTROL), "no-cache");
        assert!(headers.get(header::VARY).is_some());
    }

    #[tokio::test]
    async fn clean_url_query_and_trailing_slash_are_ignored() {
        for path in [
            "/files?path=/tmp",
            "/files/",
            "/sites/example.com/",
            "/sites/example.com/",
            "/settings/account/",
            "/security?tab=waf",
        ] {
            let (status, headers, body) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::OK, "{path}");
            assert_eq!(body, next_html(), "{path}");
            assert_eq!(header_str(&headers, header::ETAG), root_etag(), "{path}");
        }
        for path in ["//files", "/files//", "/files/./x"] {
            let (status, _, _) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} 必须 404");
        }
    }

    #[tokio::test]
    async fn clean_url_conditional_get_matches_root() {
        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, root_etag().parse().unwrap());
        let (status, headers, body) = get("/files", req).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
        assert!(body.is_empty(), "304 不带 body");
        assert_eq!(header_str(&headers, header::ETAG), root_etag());
        assert_eq!(header_str(&headers, header::CACHE_CONTROL), "no-cache");
        assert!(headers.get(header::VARY).is_some(), "304 也要 Vary: Accept");
    }

    #[tokio::test]
    async fn clean_url_does_not_shadow_reserved_prefixes() {
        for path in [
            "/api/nope",
            "/next/nope.js",
            "/removed/x",
            "/v/x",
            "/js/main.js",
            "/assets/x.css",
            "/vendor/x",
        ] {
            let (status, _, body) = get(path, HeaderMap::new()).await;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "{path} 不能被 clean 分支遮蔽"
            );
            assert!(!String::from_utf8_lossy(&body).contains(r#"<div id="root">"#));
        }
        // 预留出口的既有语义不变
        let (status, _, _) = get("/next/favicon.svg", HeaderMap::new()).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn clean_url_rejects_traversal_and_percent_encoding() {
        for path in [
            "/files/../Cargo.toml",
            "/sites/%2e%2e",
            "/sites/..",
            "/settings/%2f",
            "/files/%2fetc",
            "/files/%2e%2e/Cargo.toml",
        ] {
            let (status, _, body) = get(path, HeaderMap::new()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} 必须 404");
            assert!(!String::from_utf8_lossy(&body).contains("[package]"));
        }
    }

    // ---------- 测试辅助 ----------

    /// 默认带 `Accept: text/html`，clean URL 才能命中；需要精确控制 Accept 时用
    /// [`send`]。
    async fn get(path: &str, mut headers: HeaderMap) -> (StatusCode, HeaderMap, Vec<u8>) {
        if !headers.contains_key(header::ACCEPT) {
            headers.insert(header::ACCEPT, HeaderValue::from_static("text/html"));
        }
        send(Method::GET, path, headers).await
    }

    async fn send(
        method: Method,
        path: &str,
        headers: HeaderMap,
    ) -> (StatusCode, HeaderMap, Vec<u8>) {
        let resp = serve(method, path.parse().unwrap(), headers).await;
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec();
        (status, headers, body)
    }

    fn header_str(headers: &HeaderMap, name: axum::http::HeaderName) -> &str {
        headers.get(name).unwrap().to_str().unwrap()
    }

    /// `Content-Length` 可能由 axum/hyper 任一层补上；测试只要求两次一致，
    /// 存在时还必须等于实际 body 长度。
    fn content_length(headers: &HeaderMap) -> Option<usize> {
        headers
            .get(header::CONTENT_LENGTH)
            .map(|v| v.to_str().unwrap().parse().unwrap())
    }

    fn accept(value: &'static str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT, HeaderValue::from_static(value));
        headers
    }

    fn next_html() -> Vec<u8> {
        Assets::get("next/index.html")
            .expect("next/index.html 必须被嵌入")
            .data
            .into_owned()
    }

    fn root_etag() -> String {
        format!("\"{}\"", fnv1a(&next_html()))
    }
}
