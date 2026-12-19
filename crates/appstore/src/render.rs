//! compose 与 `.env` 的渲染。
//!
//! 关键决定：**写进 `compose.yaml` 的仍然是带 `${KEY}` 的模板**，口令与
//! 其它参数进 `.env`（0600），由 `docker compose` 在启动时插值。
//! 如果渲染时把值直接替换进 compose.yaml，口令就会以 0644 落在盘上，
//! `.env` 的 0600 也就失去意义。
//!
//! 但安全检查不能等 compose 启动：它检查的是**替换后的副本**（只在内存里），
//! 与 `.env` 交给 compose 插值的结果一致。`docker compose config --quiet`
//! 再用真实 compose 复核一遍，两者都不落盘。

use crate::manifest::{HealthKind, Manifest};
use crate::params;
use crate::safety::{self, ComposeFacts};
use crate::template::substitute;
use std::collections::BTreeMap;
use std::path::Path;
use zaobot_docker::ProjectName;

/// 实例目录 `<data_dir>/apps/<instance>`。数据绑定挂载的根是它下面的 `data`。
pub fn instance_dir(data_dir: &str, instance: &str) -> Result<String, String> {
    let data_dir = safety::normalize_abs(data_dir)?;
    let instance = ProjectName::parse(instance)
        .map_err(|e| format!("实例名不合法（{instance}）：{e}"))?
        .as_str()
        .to_string();
    Ok(data_dir
        .join("apps")
        .join(&instance)
        .to_string_lossy()
        .into_owned())
}

/// 渲染结果。`compose` 是**要写盘**的模板；`check_compose` 只在内存里用于
/// 安全检查。
#[derive(Debug, Clone)]
pub struct RenderedCompose {
    pub compose: String,
    pub check_compose: String,
    pub env: String,
    /// `.env` 里出现的键（`APP_DATA_DIR` / `INSTANCE` + 参数），预演只显示名字。
    pub env_keys: Vec<String>,
    /// 参数值（不含 `APP_DATA_DIR` / `INSTANCE` 这两个内置项）。
    pub values: BTreeMap<String, String>,
    pub ports: Vec<u16>,
    pub facts: ComposeFacts,
    pub health: Option<ResolvedHealth>,
    /// 归一化后的镜像加速地址；`None` = 使用官方源。
    pub image_mirror: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHealth {
    pub kind: HealthKind,
    pub port: u16,
    pub path: String,
    pub timeout_secs: u64,
}

impl RenderedCompose {
    pub fn is_http_health(&self) -> bool {
        matches!(self.health, Some(ref h) if h.kind == HealthKind::Http)
    }
}

/// 渲染一份可部署的实例。`instance` 同时是 compose 项目名、目录名与卷名前缀。
pub fn render(
    manifest: &Manifest,
    instance: &str,
    data_dir: &str,
    values: &BTreeMap<String, String>,
) -> Result<RenderedCompose, String> {
    render_with_mirror(manifest, instance, data_dir, values, None)
}

/// 与 [`render`] 相同，但可以指定公开镜像加速地址。
///
/// 改写只发生在**写盘模板**的 `image:` 行里：`docker compose` 从 compose.yaml
/// 读镜像，只有模板改了才会真正走代理。`.env` 额外写入
/// `ZAOBOT_IMAGE_MIRROR`，`app_update` 与设置对话框读它来还原用户的选择。
///
/// 安全检查与 `check_compose` 都基于改写后的内容——代理地址是用户输入，
/// 不能成为绕过镜像固定 tag 检查的缺口。
pub fn render_with_mirror(
    manifest: &Manifest,
    instance: &str,
    data_dir: &str,
    values: &BTreeMap<String, String>,
    mirror: Option<&str>,
) -> Result<RenderedCompose, String> {
    let mirror = normalize_image_mirror(mirror)?;
    let instance = ProjectName::parse(instance)
        .map_err(|e| format!("实例名不合法（{instance}）：{e}"))?
        .as_str()
        .to_string();
    let dir = instance_dir(data_dir, &instance)?;
    check_env_safe(&dir, "实例目录")?;

    let mut vars = values.clone();
    vars.insert("INSTANCE".to_string(), instance.clone());
    vars.insert("DATA_DIR".to_string(), data_dir.trim().to_string());
    vars.insert(
        "APP_DATA_DIR".to_string(),
        Path::new(&dir).join("data").to_string_lossy().into_owned(),
    );

    let compose = match &mirror {
        Some(mirror) => rewrite_image_lines(&manifest.compose, mirror)
            .map_err(|e| format!("应用 {} 的 compose：{e}", manifest.id))?,
        None => manifest.compose.clone(),
    };

    let check_compose =
        substitute(&compose, &vars).map_err(|e| format!("应用 {} 的 compose：{e}", manifest.id))?;
    let facts = safety::check_compose(&check_compose, data_dir, &instance, &manifest.volumes)
        .map_err(|e| format!("应用 {} 的 compose 未通过安全检查：{e}", manifest.id))?;

    let ports = params::ports_of(manifest, &vars)
        .map_err(|e| format!("应用 {} 的端口：{e}", manifest.id))?;
    for port in &ports {
        if !facts.host_ports.contains(port) {
            return Err(format!(
                "应用 {} 的 manifest.ports 声明了 {port}，但 compose 没有映射这个宿主端口",
                manifest.id
            ));
        }
    }

    let health = match &manifest.healthcheck {
        None => None,
        Some(h) => {
            let port_text = substitute(&h.port, &vars)
                .map_err(|e| format!("应用 {} 的 healthcheck.port：{e}", manifest.id))?;
            let port = crate::manifest::validate_port(&port_text)
                .map_err(|e| format!("应用 {} 的 healthcheck.port：{e}", manifest.id))?;
            Some(ResolvedHealth {
                kind: h.kind,
                port,
                path: h.path.clone(),
                timeout_secs: h.timeout_secs,
            })
        }
    };

    let mut env_keys = vec!["APP_DATA_DIR".to_string(), "INSTANCE".to_string()];
    let mut env = String::new();
    env.push_str(
        "# 由 ZaoBot 生成（应用商店）。权限 0600；口令不会出现在报告、审计或运行记录里。\n",
    );
    env.push_str(&env_line("APP_DATA_DIR", &dir)?);
    env.push_str(&env_line("INSTANCE", &instance)?);
    for p in &manifest.params {
        let value = values.get(&p.key).cloned().unwrap_or_default();
        env.push_str(&env_line(&p.key, &value)?);
        env_keys.push(p.key.clone());
    }
    if let Some(mirror) = &mirror {
        env.push_str(&env_line("ZAOBOT_IMAGE_MIRROR", mirror)?);
        env_keys.push("ZAOBOT_IMAGE_MIRROR".to_string());
    }

    Ok(RenderedCompose {
        compose,
        check_compose,
        env,
        env_keys,
        values: values.clone(),
        ports,
        facts,
        health,
        image_mirror: mirror,
    })
}

fn image_mirror_error(reason: impl std::fmt::Display) -> String {
    format!("镜像加速地址不合法：{reason}")
}

/// 归一化镜像加速地址。返回 `None` = 官方源；返回 `Some(host[/path])` =
/// 去掉 scheme 与多余形态后的地址。
///
/// 明确拒绝：空白输入、非 http/https scheme、`@`（不允许带凭据）、任何空白
/// 字符、`..`、首尾斜杠。这些都会让拼出来的镜像引用非法或指到预期之外的
/// 仓库；与其让 `docker compose config` 在部署时才报错，不如在渲染时拒绝。
fn normalize_image_mirror(raw: Option<&str>) -> Result<Option<String>, String> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.trim().is_empty() {
        return Err(image_mirror_error("不能是空白"));
    }
    if raw.chars().any(char::is_whitespace) {
        return Err(image_mirror_error(format!("不能包含空白字符：`{raw}`")));
    }

    let host = match raw.split_once("://") {
        Some((scheme, rest)) => {
            if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
                return Err(image_mirror_error(format!(
                    "只支持 http/https scheme，收到 `{scheme}`"
                )));
            }
            rest
        }
        None => raw,
    };

    if host.is_empty() {
        return Err(image_mirror_error("缺少主机名"));
    }
    if host.contains("://") {
        return Err(image_mirror_error(format!("只支持一个 scheme：`{raw}`")));
    }
    if host.contains('@') {
        return Err(image_mirror_error(format!(
            "不能包含 `@`（不允许内嵌凭据）：`{raw}`"
        )));
    }
    if host.contains("..") {
        return Err(image_mirror_error(format!("不能包含 `..`：`{raw}`")));
    }
    if host.starts_with('/') || host.ends_with('/') {
        return Err(image_mirror_error(format!(
            "不能以 `/` 开头或结尾：`{raw}`"
        )));
    }
    if host.contains("//") {
        return Err(image_mirror_error(format!("不能包含空的路径段：`{raw}`")));
    }
    if !host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '/'))
    {
        return Err(image_mirror_error(format!(
            "含不允许的字符（只允许字母数字与 . - _ : /）：`{raw}`"
        )));
    }
    Ok(Some(host.to_string()))
}

/// 改写 compose 模板里顶格或缩进的 `image:` 行。
fn rewrite_image_lines(compose: &str, mirror: &str) -> Result<String, String> {
    let mut out = String::with_capacity(compose.len() + 32);
    for segment in compose.split_inclusive('\n') {
        let (line, newline) = match segment.strip_suffix('\n') {
            Some(line) => (line, "\n"),
            None => (segment, ""),
        };
        let trimmed = line.trim_start_matches([' ', '\t']);
        let Some(rest) = trimmed.strip_prefix("image:") else {
            out.push_str(segment);
            continue;
        };
        // `image:foo` 是标量而不是 image 键，原样保留。
        if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
            out.push_str(segment);
            continue;
        }
        let value = rest.trim();
        if value.is_empty() {
            return Err("`image:` 行没有值".to_string());
        }
        if value.starts_with('"') || value.starts_with('\'') {
            return Err(format!("`image:` 使用引号，无法安全改写：{value}"));
        }
        let (image, trailer) = match value.find(|c: char| c.is_whitespace()) {
            Some(i) => (&value[..i], &value[i..]),
            None => (value, ""),
        };
        let indent = &line[..line.len() - trimmed.len()];
        out.push_str(indent);
        out.push_str("image: ");
        out.push_str(&rewrite_image_ref(image, mirror));
        out.push_str(trailer);
        out.push_str(newline);
    }
    Ok(out)
}

/// 单个镜像引用按镜像加速规则改写，保留 tag/digest。
fn rewrite_image_ref(image: &str, mirror: &str) -> String {
    if let Some(name) = image.strip_prefix("docker.io/") {
        return mirror_docker_hub_name(name, mirror);
    }
    // 首段含 `.` / `:` 或是 localhost 的，是别的 registry，原样保留。
    let first = image.split('/').next().unwrap_or("");
    if image.contains('/') && (first.contains('.') || first.contains(':') || first == "localhost") {
        return image.to_string();
    }
    mirror_docker_hub_name(image, mirror)
}

fn mirror_docker_hub_name(name: &str, mirror: &str) -> String {
    if name.contains('/') {
        format!("{mirror}/{name}")
    } else {
        // Docker Hub 官方镜像的完整名是 library/<name>。
        format!("{mirror}/library/{name}")
    }
}

fn check_env_safe(value: &str, what: &str) -> Result<(), String> {
    if value.contains('\'') || value.contains('\n') || value.contains('\r') {
        return Err(format!("{what} 含不允许的字符（单引号/换行）：`{value}`"));
    }
    Ok(())
}

/// `.env` 的一行。值用单引号包住：口令允许 `#`，裸值里的 `#` 可能被当作
/// 注释；单引号内不做变量展开，`$` 也不会被 compose 二次解释（口令字符集
/// 本来就不含 `$`，这里是双保险）。
fn env_line(key: &str, value: &str) -> Result<String, String> {
    check_env_safe(value, &format!("参数 `{key}` 的值"))?;
    Ok(format!("{key}='{value}'\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog;

    fn redis_values() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PORT".to_string(), "6390".to_string()),
            ("REDIS_PASSWORD".to_string(), "Smoke-Pass-12345".to_string()),
        ])
    }

    #[test]
    fn redis_renders_template_env_and_ports() {
        let m = catalog::get("redis").unwrap();
        let r = render(&m, "zaobot-smoke-redis", "/var/lib/zaobot", &redis_values()).unwrap();
        assert_eq!(r.compose, m.compose, "写盘的必须是模板本身");
        assert!(
            !r.compose.contains("Smoke-Pass-12345"),
            "口令不能进 compose.yaml"
        );
        assert!(r.check_compose.contains("--requirepass"));
        assert!(r.check_compose.contains("Smoke-Pass-12345"));
        assert!(r.env.contains("REDIS_PASSWORD='Smoke-Pass-12345'"));
        assert!(
            r.env
                .contains("APP_DATA_DIR='/var/lib/zaobot/apps/zaobot-smoke-redis'")
        );
        assert_eq!(r.ports, vec![6390]);
        assert_eq!(r.facts.services, vec!["redis"]);
        assert_eq!(r.facts.images, vec!["redis:8.12-alpine"]);
        assert_eq!(r.facts.volumes, vec!["redis_data"]);
        assert_eq!(
            r.env_keys,
            vec!["APP_DATA_DIR", "INSTANCE", "PORT", "REDIS_PASSWORD"]
        );
        let h = r.health.as_ref().expect("redis 必须有 TCP 健康检查");
        assert_eq!(h.kind, HealthKind::Tcp);
        assert_eq!(h.port, 6390);
        assert_eq!(h.timeout_secs, 60);
    }

    #[test]
    fn postgres_uses_pg18_volume_mount_and_tcp_healthcheck() {
        let m = catalog::get("postgres").unwrap();
        let r = render(&m, "pg", "/var/lib/zaobot", &postgres_values()).unwrap();
        assert!(
            r.compose.contains("postgres_data:/var/lib/postgresql\n"),
            "PG18+ 必须挂载父目录：{}",
            r.compose
        );
        assert!(
            !r.compose.contains("/var/lib/postgresql/data"),
            "PG18+ 不能再挂 /data：{}",
            r.compose
        );
        let h = r.health.as_ref().expect("postgres 必须有 TCP 健康检查");
        assert_eq!(h.kind, HealthKind::Tcp);
        assert_eq!(h.port, 5433);
        assert_eq!(h.timeout_secs, 120);
    }

    #[test]
    fn uptime_kuma_has_a_tcp_healthcheck() {
        let m = catalog::get("uptime-kuma").unwrap();
        let values = BTreeMap::from([("PORT".to_string(), "3001".to_string())]);
        let r = render(&m, "kuma", "/var/lib/zaobot", &values).unwrap();
        let h = r.health.as_ref().expect("uptime-kuma 必须有 TCP 健康检查");
        assert_eq!(h.kind, HealthKind::Tcp);
        assert_eq!(h.port, 3001);
        assert_eq!(h.timeout_secs, 120);
    }

    #[test]
    fn whoami_has_a_loopback_http_healthcheck() {
        let m = catalog::get("whoami").unwrap();
        let values = BTreeMap::from([("PORT".to_string(), "18081".to_string())]);
        let r = render(&m, "whoami", "/var/lib/zaobot", &values).unwrap();
        assert!(r.is_http_health());
        let h = r.health.unwrap();
        assert_eq!(h.port, 18081);
        assert_eq!(h.path, "/");
        assert!(r.check_compose.contains("127.0.0.1:18081:80"));
    }

    #[test]
    fn unknown_placeholders_and_bad_instances_are_rejected() {
        let mut m = catalog::get("whoami").unwrap();
        m.compose = m.compose.replace("${PORT}", "${MISSING}");
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        let err = render(&m, "whoami", "/var/lib/zaobot", &values).unwrap_err();
        assert!(err.contains("MISSING"), "{err}");

        for bad in ["Bad", "-bad", "a/b", "../x", ""] {
            assert!(
                render(
                    &catalog::get("whoami").unwrap(),
                    bad,
                    "/var/lib/zaobot",
                    &values
                )
                .is_err()
            );
        }
    }

    #[test]
    fn declared_ports_must_actually_be_published_by_compose() {
        let mut m = catalog::get("whoami").unwrap();
        m.ports = vec!["${MISSING}".to_string()];
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        assert!(render(&m, "whoami", "/var/lib/zaobot", &values).is_err());

        let mut m = catalog::get("whoami").unwrap();
        m.ports = vec!["${PORT}".to_string()];
        m.params.push(crate::manifest::Param {
            key: "MISSING".to_string(),
            label: "缺".to_string(),
            kind: crate::manifest::ParamType::Port,
            required: false,
            default: Some("9999".to_string()),
            generate: false,
            min_len: None,
            max_len: None,
            values: Vec::new(),
            min: None,
            max: None,
            charset: None,
            help: String::new(),
        });
        m.ports.push("${MISSING}".to_string());
        let mut values = values;
        values.insert("MISSING".to_string(), "9999".to_string());
        let err = render(&m, "whoami", "/var/lib/zaobot", &values).unwrap_err();
        assert!(err.contains("没有映射"), "{err}");
    }

    #[test]
    fn env_rejects_quotes_and_newlines() {
        assert!(env_line("X", "a'b").is_err());
        assert!(env_line("X", "a\nb").is_err());
        assert!(env_line("X", "a b").is_ok(), "空格在单引号里是安全的");
    }

    #[test]
    fn data_dir_with_a_quote_is_rejected() {
        let m = catalog::get("whoami").unwrap();
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        let err = render(&m, "whoami", "/var/lib/pa'nel", &values).unwrap_err();
        assert!(err.contains("不允许的字符"), "{err}");
    }

    #[test]
    fn postgres_template_keeps_secrets_out_of_the_compose_file() {
        let m = catalog::get("postgres").unwrap();
        let values = BTreeMap::from([
            ("PORT".to_string(), "5433".to_string()),
            (
                "POSTGRES_PASSWORD".to_string(),
                "Postgres-Pass-123".to_string(),
            ),
            ("POSTGRES_DB".to_string(), "zaobot".to_string()),
            ("POSTGRES_USER".to_string(), "zaobot".to_string()),
        ]);
        let r = render(&m, "pg", "/var/lib/zaobot", &values).unwrap();
        assert!(!r.compose.contains("Postgres-Pass-123"));
        assert!(r.env.contains("POSTGRES_PASSWORD='Postgres-Pass-123'"));
        assert_eq!(r.facts.host_ports, vec![5433]);
    }

    fn postgres_values() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PORT".to_string(), "5433".to_string()),
            (
                "POSTGRES_PASSWORD".to_string(),
                "Postgres-Pass-123".to_string(),
            ),
            ("POSTGRES_DB".to_string(), "zaobot".to_string()),
            ("POSTGRES_USER".to_string(), "zaobot".to_string()),
        ])
    }

    #[test]
    fn mirror_rewrites_official_user_and_docker_io_refs() {
        let postgres = catalog::get("postgres").unwrap();
        let r = render_with_mirror(
            &postgres,
            "pg",
            "/var/lib/zaobot",
            &postgres_values(),
            Some("docker.m.daocloud.io"),
        )
        .unwrap();
        assert!(
            r.compose
                .contains("image: docker.m.daocloud.io/library/postgres:19-alpine"),
            "{}",
            r.compose
        );
        assert!(
            r.check_compose
                .contains("docker.m.daocloud.io/library/postgres:19-alpine"),
            "安全检查必须基于改写后的内容"
        );
        assert_eq!(
            r.facts.images,
            vec!["docker.m.daocloud.io/library/postgres:19-alpine"]
        );
        assert_eq!(r.image_mirror.as_deref(), Some("docker.m.daocloud.io"));
        assert!(r.env.contains("ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'"));
        assert_eq!(
            r.env_keys.last().map(String::as_str),
            Some("ZAOBOT_IMAGE_MIRROR")
        );

        let uptime = catalog::get("uptime-kuma").unwrap();
        let values = BTreeMap::from([("PORT".to_string(), "3001".to_string())]);
        let r = render_with_mirror(
            &uptime,
            "kuma",
            "/var/lib/zaobot",
            &values,
            Some("https://docker.1ms.run"),
        )
        .unwrap();
        assert!(
            r.compose
                .contains("image: docker.1ms.run/louislam/uptime-kuma:2.5.13"),
            "{}",
            r.compose
        );
        assert_eq!(r.image_mirror.as_deref(), Some("docker.1ms.run"));

        let mut explicit = catalog::get("postgres").unwrap();
        explicit.compose = explicit.compose.replace(
            "image: postgres:19-alpine",
            "image: docker.io/library/postgres:19-alpine",
        );
        let r = render_with_mirror(
            &explicit,
            "pg",
            "/var/lib/zaobot",
            &postgres_values(),
            Some("docker.m.daocloud.io"),
        )
        .unwrap();
        assert!(
            r.compose
                .contains("image: docker.m.daocloud.io/library/postgres:19-alpine"),
            "{}",
            r.compose
        );

        let mut short = catalog::get("postgres").unwrap();
        short.compose = short.compose.replace(
            "image: postgres:19-alpine",
            "image: docker.io/postgres:19-alpine",
        );
        let r = render_with_mirror(
            &short,
            "pg",
            "/var/lib/zaobot",
            &postgres_values(),
            Some("docker.m.daocloud.io"),
        )
        .unwrap();
        assert!(
            r.compose
                .contains("image: docker.m.daocloud.io/library/postgres:19-alpine"),
            "{}",
            r.compose
        );
    }

    #[test]
    fn mirror_skips_images_from_other_registries() {
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        for image in [
            "ghcr.io/acme/app:1.2",
            "localhost:5000/team/app:3",
            "registry.example.com/a/b:4",
        ] {
            let mut m = catalog::get("whoami").unwrap();
            m.compose = m
                .compose
                .replace("image: traefik/whoami:v1.12.0", &format!("image: {image}"));
            let r = render_with_mirror(
                &m,
                "who",
                "/var/lib/zaobot",
                &values,
                Some("docker.m.daocloud.io"),
            )
            .unwrap();
            assert_eq!(r.facts.images, vec![image.to_string()]);
            assert!(
                !r.compose.contains("docker.m.daocloud.io"),
                "{image}: {}",
                r.compose
            );
            assert!(r.env.contains("ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'"));
        }
    }

    #[test]
    fn invalid_mirror_is_rejected_with_a_clear_message() {
        let m = catalog::get("whoami").unwrap();
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        for bad in [
            "ftp://mirror.example",
            "http://",
            "docker mirror",
            "user@mirror.example",
            "mirror..example",
            "/mirror",
            "mirror/",
            "https:///mirror",
            "mirror?x=1",
            "   ",
        ] {
            let err =
                render_with_mirror(&m, "who", "/var/lib/zaobot", &values, Some(bad)).unwrap_err();
            assert!(err.contains("镜像加速地址"), "{bad}: {err}");
        }

        let r = render_with_mirror(&m, "who", "/var/lib/zaobot", &values, Some("")).unwrap();
        assert!(r.image_mirror.is_none(), "空字符串表示官方源");
        assert!(!r.env.contains("ZAOBOT_IMAGE_MIRROR"));
    }

    #[test]
    fn env_omits_the_mirror_key_without_a_mirror() {
        let m = catalog::get("whoami").unwrap();
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        let r = render(&m, "who", "/var/lib/zaobot", &values).unwrap();
        assert!(r.image_mirror.is_none());
        assert!(!r.env.contains("ZAOBOT_IMAGE_MIRROR"));
        assert!(!r.env_keys.iter().any(|k| k == "ZAOBOT_IMAGE_MIRROR"));
    }

    #[test]
    fn every_catalog_entry_passes_safety_with_a_mirror() {
        for m in catalog::load_all().unwrap() {
            let values = crate::params::resolve(&m, &catalog::sample_params(&m)).unwrap();
            let r = render_with_mirror(
                &m,
                "zaobot-sample",
                "/var/lib/zaobot",
                &values,
                Some("docker.m.daocloud.io"),
            )
            .unwrap_or_else(|e| panic!("{}: {e}", m.id));
            assert!(
                r.check_compose.contains("docker.m.daocloud.io/"),
                "{}: {}",
                m.id,
                r.check_compose
            );
            assert!(r.env.contains("ZAOBOT_IMAGE_MIRROR='docker.m.daocloud.io'"));
            assert!(!r.facts.images.is_empty(), "{}", m.id);
            assert!(
                r.facts
                    .images
                    .iter()
                    .all(|i| i.starts_with("docker.m.daocloud.io/")),
                "{}: {:?}",
                m.id,
                r.facts.images
            );
        }
    }
}
