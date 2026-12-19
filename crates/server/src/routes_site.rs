//! 站点接口：列表与详情。**只读**。
//!
//! 站点文件在 `{data_dir}/nginx` 下，与宿主的 `/etc/nginx` 物理隔离（ADR-007），
//! 所以这里不需要 root、不调 nginx，扫目录就够了。
//!
//! 三个布尔值前端靠它们决定显示什么，别当成同义词：
//!
//! - `has_root`：`{data}/nginx` 存在。false = 还没纳管过，或纳管后目录被删了。
//! - `adopted`：环境页里 nginx 归 ZaoBot 管。false = 只能看，不能建/删。
//! - `enabled`：`sites-enabled` 里有同名条目。
//!
//! `has_root=false && adopted=true` 是合法状态：纳管了但一个站都没建。

use axum::Json;
use axum::extract::{Path, State};

use crate::auth::AuthUser;
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tokio::sync::Mutex;
use zaobot_sites::Site;

/// `{data_dir}/nginx`。不要在这里自己拼 `sites-available`——
/// `scan` / `one` 内部会 join，且会自己 `absolutize`，拼重了会出现
/// `/var/lib/zaobot/./nginx` 这种写法不一的路径。
fn site_root(state: &AppState) -> std::path::PathBuf {
    state.cfg.data_dir.join("nginx")
}

/// 列表。`SiteIndex.sites` 叫 `items` 是唯一的改名，其余字段原样透出。
pub async fn list(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let idx = zaobot_sites::scan(site_root(&state)).await;
    Ok(Json(json!({
        // 用 idx.root：scan 已经 absolutize 过，自己再拼会和它不一致
        "root": idx.root,
        "has_root": idx.has_root,
        // 与 has_root 不同：目录在但没纳管时是 false
        "adopted": state.engine.ownership().is_adopted("nginx"),
        "count": idx.sites.len(),
        // Site 自己决定字段，前端按名字取
        "items": idx.sites,
    })))
}

/// 详情。直接返回 `Site`，不包壳——与列表里的每一项同构。
///
/// 非法域名（含 `/`、`..`）与不存在的域名都返回 404：`one()` 内部已经拒掉
/// 前者，这里不需要再写一遍校验。两者对外的区别没有价值。
pub async fn detail(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
    Path(domain): Path<String>,
) -> ApiResult<Json<Site>> {
    let site = zaobot_sites::one(site_root(&state), &domain)
        .await
        .ok_or_else(|| ApiError::NotFound(format!("站点 {domain}")))?;
    Ok(Json(site))
}

/// PHP 版本探测结果的缓存时长。
///
/// 探测会对 `/etc/php` 下每个版本跑一次 `systemctl show`。版本本身变化很慢，
/// 但页面表单会反复打开；60 秒缓存把多版本 × 并发的放大效应压掉，又不会让
/// 新装的 PHP 迟迟看不到。
const PHP_VERSIONS_TTL_SECS: i64 = 60;

struct PhpVersionsCached {
    /// 写入时刻（调用方传入的时钟，秒）。
    at: i64,
    components: Arc<Vec<zaobot_discover::Component>>,
}

/// 键是数据目录：生产里只有一个面板实例，等价于固定 key；单测各用各的
/// 临时目录，不会互相串缓存。
static PHP_VERSIONS_CACHE: OnceLock<Mutex<HashMap<String, PhpVersionsCached>>> = OnceLock::new();

fn php_versions_cache() -> &'static Mutex<HashMap<String, PhpVersionsCached>> {
    PHP_VERSIONS_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// 取探测结果，60 秒内复用，过期后重新探测。
///
/// 用 `tokio::sync::Mutex` 做单飞：锁跨 `probe` 持有，第一个请求真正探测，
/// 其余并发请求排队后命中的是刚写入的缓存，不会各自再跑一遍
/// `systemctl show`。探测返回后才写缓存——中途 panic 或未来引入错误返回时，
/// 都不会把半份/空结果固化 60 秒。
async fn php_versions_cached_with<F, Fut>(
    key: &str,
    runner: Arc<dyn zaobot_tools::CommandRunner>,
    now: i64,
    probe: F,
) -> Arc<Vec<zaobot_discover::Component>>
where
    F: FnOnce(Arc<dyn zaobot_tools::CommandRunner>) -> Fut,
    Fut: std::future::Future<Output = Vec<zaobot_discover::Component>>,
{
    let mut cache = php_versions_cache().lock().await;
    if let Some(c) = cache.get(key)
        && now - c.at < PHP_VERSIONS_TTL_SECS
    {
        return c.components.clone();
    }

    let components = Arc::new(probe(runner).await);
    cache.insert(
        key.to_string(),
        PhpVersionsCached {
            at: now,
            components: components.clone(),
        },
    );
    components
}

/// 把探测结果压成表单需要的形状。抽出来是为了让缓存层只管数据，
/// 响应字段（versions / source / hint）不因缓存而变。
fn php_versions_response(components: &[zaobot_discover::Component]) -> Value {
    let mut versions: Vec<Value> = Vec::new();
    if let Some(comp) = components.first() {
        for item in &comp.items {
            let Some(version) = item.name.strip_prefix("PHP ") else {
                continue;
            };
            let version = version.trim();
            if version.is_empty()
                || !version.chars().next().is_some_and(|c| c.is_ascii_digit())
                || !version.chars().all(|c| c.is_ascii_digit() || c == '.')
            {
                continue;
            }
            versions.push(json!({
                "version": version,
                "socket": format!("/run/php/php{version}-fpm.sock"),
                "fpm_running": item.status == "running",
            }));
        }
    }

    let hint = if versions.is_empty() {
        Some(
            "未发现 PHP-FPM：读取 /etc/php 需要 root 权限；也可能这台机器没装 PHP。可手工填写 socket 路径。",
        )
    } else {
        None
    };
    json!({
        "versions": versions,
        "source": "discover",
        "hint": hint,
    })
}

/// `GET /api/sites/php-versions`：表单的 PHP 版本下拉。
///
/// 数据来自 `zaobot-discover` 的 PHP 探测：它列 `/etc/php/<version>` 并问
/// `php<version>-fpm` 单元是否在跑。非 root 读不到 `/etc/php` 时探测返回空，
/// 这里给出空列表 + hint，**不 500**——「看不见」不是服务器错误，
/// 前端要显示的是「扫不到，请手填 socket」。
///
/// 探测结果缓存 60 秒并单飞；缓存只影响「多久探测一次」，不改变响应形状。
pub async fn php_versions(
    State(state): State<AppState>,
    AuthUser(_): AuthUser,
) -> ApiResult<Json<Value>> {
    let key = state.cfg.data_dir.display().to_string();
    let components = php_versions_cached_with(
        &key,
        state.runner.clone(),
        zaobot_discover::now(),
        |runner| async move {
            zaobot_discover::php::probe(runner, Arc::new(zaobot_discover::Adopted::new())).await
        },
    )
    .await;

    Ok(Json(php_versions_response(&components)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zaobot_core::model::Identity;
    use zaobot_playbook::Ownership;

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

    /// 与 `site_create` 写出来的配置同构：只有这里解析得对，列表才有内容。
    fn conf(domain: &str) -> String {
        format!(
            "# 由 ZaoBot 生成，测试用\n\
             server {{\n\
                 listen 80;\n\
                 server_name {domain};\n\
                 root /var/www/{domain};\n\
             }}\n"
        )
    }

    fn meta_conf(_domain: &str, json: &str, body: &str) -> String {
        format!("# 由 ZaoBot 生成\n# zaobot-meta: {json}\n{body}\n")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn list_maps_site_index_and_marks_enabled() {
        let state = state("sites-list");
        let root = state.cfg.data_dir.join("nginx");
        let avail = root.join("sites-available");
        let enabled = root.join("sites-enabled");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::create_dir_all(&enabled).unwrap();
        std::fs::write(avail.join("a.example.com.conf"), conf("a.example.com")).unwrap();
        std::fs::write(avail.join("b.example.com.conf"), conf("b.example.com")).unwrap();
        // 只启用 a：分类错误的站点也要在列表里出现，只是 enabled=false
        std::os::unix::fs::symlink(
            avail.join("a.example.com.conf"),
            enabled.join("a.example.com.conf"),
        )
        .unwrap();

        // 让 adopted 为 true，顺带覆盖「纳管了」这条分支
        state.engine.set_ownership(
            Ownership::with_roots(vec![root.display().to_string()], vec![])
                .adopting(vec!["nginx".into()]),
        );

        let Json(v) = list(State(state), auth()).await.unwrap();

        assert_eq!(v["count"], 2);
        assert!(v["has_root"].as_bool().unwrap());
        assert!(v["adopted"].as_bool().unwrap());
        let items = v["items"].as_array().unwrap();
        assert_eq!(items.len(), 2, "sites 必须原样映射到 items");
        // domain 升序
        assert_eq!(items[0]["domain"], "a.example.com");
        assert!(items[0]["enabled"].as_bool().unwrap());
        assert_eq!(items[1]["domain"], "b.example.com");
        assert!(!items[1]["enabled"].as_bool().unwrap());
        // 字段名与 Site 的 serde 输出一致，没有额外包壳
        assert!(items[0]["config_path"].is_string());
        assert!(items[0]["created_by_zaobot"].as_bool().unwrap());
    }

    #[tokio::test]
    async fn list_reports_missing_root_as_empty() {
        let state = state("sites-noroot");
        let Json(v) = list(State(state), auth()).await.unwrap();

        assert!(!v["has_root"].as_bool().unwrap());
        assert_eq!(v["count"], 0);
        assert_eq!(v["items"].as_array().unwrap().len(), 0);
        assert!(
            v["root"].as_str().unwrap().ends_with("nginx"),
            "root 仍要给出预期路径"
        );
    }

    /// 纳管了但没建过站：`has_root=false` 而 `adopted=true`。
    /// 前端靠这个组合区分「去纳管」和「去建站」。
    #[tokio::test]
    async fn adopted_is_independent_from_has_root() {
        let state = state("sites-adopted");
        state
            .engine
            .set_ownership(Ownership::permissive().adopting(vec!["nginx".into()]));

        let Json(v) = list(State(state), auth()).await.unwrap();
        assert!(!v["has_root"].as_bool().unwrap());
        assert!(v["adopted"].as_bool().unwrap());
        assert_eq!(v["count"], 0);
    }

    /// 两条路由都挂在 `AuthUser` 后面。这里走一遍真路由表：
    /// 少注册一条的话，请求会落到 `/api` 的 fallback 上变成 404，
    /// 而不是我们想要的 401——那条路径没有鉴权。
    #[tokio::test]
    async fn sites_routes_require_login() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;

        let app = crate::build_router(state("sites-auth"));
        for uri in [
            "/api/sites",
            "/api/sites/a.example.com",
            "/api/sites/php-versions",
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

    #[tokio::test]
    async fn detail_returns_site_or_404() {
        let state = state("sites-detail");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(avail.join("a.example.com.conf"), conf("a.example.com")).unwrap();

        let Json(site) = detail(State(state.clone()), auth(), Path("a.example.com".into()))
            .await
            .unwrap();
        assert_eq!(site.domain, "a.example.com");
        assert_eq!(site.root.as_deref(), Some("/var/www/a.example.com"));

        let err = detail(State(state.clone()), auth(), Path("nope.test".into()))
            .await
            .unwrap_err();
        assert!(matches!(err, ApiError::NotFound(_)));
    }

    /// `..` 与 `/` 都被 `one()` 当成不存在：非法与不存在对外都是 404，
    /// 不给探测者区分的信息。
    #[tokio::test]
    async fn detail_rejects_traversal_as_not_found() {
        let state = state("sites-traversal");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(avail.join("a.example.com.conf"), conf("a.example.com")).unwrap();

        for bad in ["..", "../../etc/passwd", "a/../b"] {
            let err = detail(State(state.clone()), auth(), Path(bad.into()))
                .await
                .unwrap_err();
            assert!(
                matches!(err, ApiError::NotFound(_)),
                "{bad} 必须是 404，不能让调用方看出它和不存在有区别"
            );
        }
    }

    // ---------- 新增字段：kind / remark / php_version / proxy_upstream / origin / container ----------

    #[tokio::test]
    async fn list_exposes_new_fields_from_zaobot_meta() {
        let state = state("sites-new-fields");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("blog.example.com.conf"),
            meta_conf(
                "blog.example.com",
                r#"{"v":1,"kind":"php","domain":"blog.example.com","remark":"博客","root":"/var/www/blog","php":{"version":"8.3"}}"#,
                "server {\n    server_name blog.example.com;\n}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            avail.join("app.example.com.conf"),
            meta_conf(
                "app.example.com",
                r#"{"v":1,"kind":"proxy","domain":"app.example.com","proxy":{"upstream":"127.0.0.1:3000"},"origin":"docker","container":{"name":"web-1","port":3000}}"#,
                "server {\n    server_name app.example.com;\n}\n",
            ),
        )
        .unwrap();

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        let php = items
            .iter()
            .find(|x| x["domain"] == "blog.example.com")
            .expect("php 站");
        assert_eq!(php["kind"], "php");
        assert_eq!(php["remark"], "博客");
        assert_eq!(php["php_version"], "8.3");
        assert_eq!(php["origin"], "zaobot");
        assert!(php["container"].is_null());
        // 旧字段仍在
        assert!(php["server_names"].is_array());
        assert!(php["created_by_zaobot"].as_bool().unwrap());

        let proxy = items
            .iter()
            .find(|x| x["domain"] == "app.example.com")
            .expect("proxy 站");
        assert_eq!(proxy["kind"], "proxy");
        assert_eq!(proxy["proxy_upstream"], "127.0.0.1:3000");
        assert_eq!(proxy["origin"], "docker");
        assert_eq!(proxy["container"]["name"], "web-1");
        assert_eq!(proxy["container"]["port"], 3000);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn detail_exposes_new_fields() {
        let state = state("sites-detail-fields");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("p.example.com.conf"),
            meta_conf(
                "p.example.com",
                r#"{"v":1,"kind":"proxy","domain":"p.example.com","proxy":{"upstream":"10.0.0.5:8080","send_host":"app.internal"}}"#,
                "server {\n    server_name p.example.com;\n}\n",
            ),
        )
        .unwrap();
        let Json(site) = detail(State(state.clone()), auth(), Path("p.example.com".into()))
            .await
            .unwrap();
        assert_eq!(site.kind, "proxy");
        assert_eq!(site.proxy_upstream.as_deref(), Some("10.0.0.5:8080"));
        assert_eq!(site.origin, zaobot_sites::spec::Origin::ZaoBot);
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn list_exposes_send_host_and_php_socket() {
        let state = state("sites-extra-fields");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("app.example.com.conf"),
            meta_conf(
                "app.example.com",
                r#"{"v":1,"kind":"proxy","domain":"app.example.com","proxy":{"upstream":"127.0.0.1:3000","send_host":"app.internal"}}"#,
                "server {\n    server_name app.example.com;\n}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            avail.join("php.example.com.conf"),
            meta_conf(
                "php.example.com",
                r#"{"v":1,"kind":"php","domain":"php.example.com","root":"/var/www/php","php":{"version":"8.3","socket":"/run/php/php8.3-fpm.sock"}}"#,
                "server {\n    server_name php.example.com;\n}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            avail.join("hand.example.com.conf"),
            "server {\n    server_name hand.example.com;\n    location / { proxy_pass http://127.0.0.1:9000; proxy_set_header Host hand.internal; }\n}\n",
        )
        .unwrap();

        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        let items = v["items"].as_array().unwrap();
        let find = |domain: &str| {
            items
                .iter()
                .find(|x| x["domain"] == domain)
                .unwrap_or_else(|| panic!("缺 {domain}：{v}"))
        };
        let app = find("app.example.com");
        assert_eq!(app["proxy_send_host"], "app.internal");
        assert!(app["php_socket"].is_null());
        let php = find("php.example.com");
        // 同 detail 用例：展示值取本机探测到的真实池，只校验落在 8.3 候选清单里。
        let php_socket = php["php_socket"].as_str().expect("php 站应有 socket");
        let php_candidates = zaobot_sites::php::socket_candidates(Some("8.3"));
        assert!(
            php_candidates.iter().any(|c| c == php_socket),
            "socket {php_socket} 不在 8.3 候选清单里：{php_candidates:?}"
        );
        assert!(php["proxy_send_host"].is_null());
        let hand = find("hand.example.com");
        assert_eq!(hand["proxy_send_host"], "hand.internal");
        assert_eq!(hand["origin"], "import");
        // 旧字段仍在
        for key in ["domain", "server_names", "root", "kind", "proxy_upstream"] {
            assert!(hand.get(key).is_some(), "旧字段 {key} 丢了：{hand}");
        }
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn detail_exposes_send_host_and_php_socket() {
        let state = state("sites-detail-extra");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("p.example.com.conf"),
            meta_conf(
                "p.example.com",
                r#"{"v":1,"kind":"proxy","domain":"p.example.com","proxy":{"upstream":"10.0.0.5:8080","send_host":"app.internal"}}"#,
                "server {\n    server_name p.example.com;\n}\n",
            ),
        )
        .unwrap();
        let Json(site) = detail(State(state.clone()), auth(), Path("p.example.com".into()))
            .await
            .unwrap();
        assert_eq!(site.proxy_send_host.as_deref(), Some("app.internal"));
        assert_eq!(site.proxy_upstream.as_deref(), Some("10.0.0.5:8080"));
        assert!(site.php_socket.is_none());
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn detail_derives_php_socket_from_version() {
        let state = state("sites-detail-socket");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("php.example.com.conf"),
            meta_conf(
                "php.example.com",
                r#"{"v":1,"kind":"php","domain":"php.example.com","root":"/var/www/php","php":{"version":"8.2"}}"#,
                "server {\n    server_name php.example.com;\n}\n",
            ),
        )
        .unwrap();
        let Json(site) = detail(State(state.clone()), auth(), Path("php.example.com".into()))
            .await
            .unwrap();
        assert_eq!(site.php_version.as_deref(), Some("8.2"));
        // 展示值来自本机探测：命中哪个真实存在的池就显示哪个。GitHub runner
        // 上常有 /run/php/php-fpm.sock，开发机常只有版本专属池，因此不能把
        // 断言钉死在某一个路径上；只要落在 8.2 候选清单里即可。
        let socket = site
            .php_socket
            .as_deref()
            .expect("只给 version 时应给出 socket");
        let candidates = zaobot_sites::php::socket_candidates(Some("8.2"));
        assert!(
            candidates.iter().any(|c| c == socket),
            "socket {socket} 不在 8.2 候选清单里：{candidates:?}"
        );
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    /// 手写配置没有 meta：列表要能推断类型与来源，旧字段照旧。
    #[tokio::test]
    async fn handmade_sites_are_inferred_as_imports() {
        let state = state("sites-inferred");
        let avail = state.cfg.data_dir.join("nginx").join("sites-available");
        std::fs::create_dir_all(&avail).unwrap();
        std::fs::write(
            avail.join("hand.example.com.conf"),
            "server {\n    server_name hand.example.com;\n    location / { proxy_pass http://127.0.0.1:3000; }\n}\n",
        )
        .unwrap();
        let Json(v) = list(State(state.clone()), auth()).await.unwrap();
        let s = &v["items"][0];
        assert_eq!(s["kind"], "proxy");
        assert_eq!(s["origin"], "import");
        assert_eq!(s["proxy_upstream"], "http://127.0.0.1:3000");
        assert_eq!(s["domain"], "hand.example.com");
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    /// php-versions 的形状。版本是否为空取决于测试机有没有 `/etc/php`，
    /// 所以两种结果都要能解释：有版本 → 每项字段齐全；无版本 → 必须有 hint。
    #[tokio::test]
    async fn php_versions_returns_discover_shape_and_never_500s() {
        let state = state("sites-php-versions");
        let Json(v) = php_versions(State(state.clone()), auth()).await.unwrap();
        assert_eq!(v["source"], "discover");
        let list = v["versions"].as_array().expect("versions 必须是数组");
        if list.is_empty() {
            assert!(
                v["hint"].as_str().is_some_and(|h| !h.is_empty()),
                "读不到版本时必须给 hint：{v}"
            );
        } else {
            for item in list {
                assert!(item["version"].is_string(), "{item}");
                let version = item["version"].as_str().unwrap();
                assert_eq!(item["socket"], format!("/run/php/php{version}-fpm.sock"));
                assert!(item["fpm_running"].is_boolean(), "{item}");
            }
        }
        let _ = std::fs::remove_dir_all(&state.cfg.data_dir);
    }

    #[tokio::test]
    async fn php_versions_cache_hits_and_expires() {
        /// 每次真正探测都经 runner 跑一条 `systemctl show`，用调用次数
        /// 判断缓存有没有生效。真实的 `zaobot_discover::php::probe` 在测试机
        /// 没有 `/etc/php` 时不会调用 systemctl，所以这里换成确定性的桩。
        async fn probe(
            runner: Arc<dyn zaobot_tools::CommandRunner>,
        ) -> Vec<zaobot_discover::Component> {
            let _ = runner
                .run(
                    "systemctl",
                    &["show".into()],
                    std::time::Duration::from_secs(1),
                )
                .await;
            let mut c = zaobot_discover::Component::absent("php", "PHP");
            c.items
                .push(zaobot_discover::Item::new("PHP 8.3", "运行中", "running"));
            vec![c]
        }

        let st = state("sites-php-cache");
        let key = st.cfg.data_dir.display().to_string();
        let runner = Arc::new(zaobot_tools::MockRunner::new());

        let a = php_versions_cached_with(&key, runner.clone(), 1_000, probe).await;
        let calls = runner.calls().len();
        assert_eq!(calls, 1, "首次探测应调用一次 systemctl");

        let b = php_versions_cached_with(&key, runner.clone(), 1_059, probe).await;
        assert!(Arc::ptr_eq(&a, &b), "60 秒内应复用同一份探测结果");
        assert_eq!(runner.calls().len(), calls, "60 秒内不得重新探测");

        let c = php_versions_cached_with(&key, runner.clone(), 1_060, probe).await;
        assert!(!Arc::ptr_eq(&a, &c), "60 秒到期后应重新探测");
        assert_eq!(runner.calls().len(), calls + 1, "过期后应再探测一次");

        // 缓存的原始数据仍构造出原有响应形状。
        let v = php_versions_response(&c);
        assert_eq!(v["source"], "discover");
        assert_eq!(v["versions"][0]["version"], "8.3");
        assert_eq!(v["versions"][0]["socket"], "/run/php/php8.3-fpm.sock");
        assert_eq!(v["versions"][0]["fpm_running"], true);
    }
}
