//! 内置 catalog。YAML 编译进二进制（ADR-025 §1.1）。
//!
//! 不拉远程索引、不读磁盘：发布签名覆盖的就是这里的内容。每条应用在
//! 加载时都过一遍 manifest 结构校验；测试里再用样例参数走完整的
//! 渲染 + 安全检查，保证「能上架的东西一定能通过边界检查」。

use crate::manifest::{Manifest, ParamType};
use crate::params;
use crate::render;
use std::collections::BTreeMap;

/// (id, YAML 源)。内置应用镜像全部固定 tag。
pub const SOURCES: &[(&str, &str)] = &[
    ("redis", include_str!("../catalog/redis.yaml")),
    ("postgres", include_str!("../catalog/postgres.yaml")),
    ("mongo", include_str!("../catalog/mongo.yaml")),
    ("uptime-kuma", include_str!("../catalog/uptime-kuma.yaml")),
    ("whoami", include_str!("../catalog/whoami.yaml")),
];

/// 解析并校验全部 catalog。id 必须与文件名一致，重复 id 直接报错。
pub fn load_all() -> Result<Vec<Manifest>, String> {
    let mut out = Vec::with_capacity(SOURCES.len());
    for (id, text) in SOURCES {
        let m = Manifest::from_yaml(text).map_err(|e| format!("catalog {id}：{e}"))?;
        if m.id.as_str() != *id {
            return Err(format!("catalog {id} 的 id 是 `{}`，与文件名不一致", m.id));
        }
        if out.iter().any(|x: &Manifest| x.id == m.id) {
            return Err(format!("catalog id `{}` 重复", m.id));
        }
        out.push(m);
    }
    Ok(out)
}

/// 按 id 取一条。catalog 是内置的，解析失败等于二进制有问题；这里返回
/// `None` 让调用方给 404，另行在测试里保证所有条目都能解析。
pub fn get(id: &str) -> Option<Manifest> {
    let (expected, text) = *SOURCES.iter().find(|(key, _)| *key == id)?;
    let m = Manifest::from_yaml(text).ok()?;
    if m.id != expected {
        return None;
    }
    Some(m)
}

pub fn is_known(id: &str) -> bool {
    SOURCES.iter().any(|(key, _)| *key == id)
}

/// 给 catalog 自检与测试用的样例参数：默认值优先，必填且无默认的按类型
/// 填一个合法值。只用于验证 catalog 能真正部署，不参与请求路径。
pub fn sample_params(m: &Manifest) -> BTreeMap<String, String> {
    let mut out = params::defaults(m);
    for p in &m.params {
        if out.contains_key(&p.key) {
            continue;
        }
        let value = match p.kind {
            ParamType::Port => "18080".to_string(),
            ParamType::Text => "sample".to_string(),
            ParamType::Password => "ZaoBot-Sample-123".to_string(),
            ParamType::Select => p.values.first().cloned().unwrap_or_default(),
            ParamType::Number => p.min.unwrap_or(0).to_string(),
            ParamType::Bool => "false".to_string(),
        };
        out.insert(p.key.clone(), value);
    }
    out
}

/// 完整走一遍：参数补全 → 渲染 → 安全检查。catalog 上架前的最后一道自检。
pub fn validate_deployable(m: &Manifest) -> Result<(), String> {
    let values = params::resolve(m, &sample_params(m))
        .map_err(|e| format!("应用 {} 的样例参数不合法：{e}", m.id))?;
    render::render(m, "zaobot-sample", "/var/lib/zaobot", &values)
        .map_err(|e| format!("应用 {} 无法部署：{e}", m.id))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Category;

    #[test]
    fn mongo_template_is_fixed_and_stateful() {
        let m = get("mongo").unwrap();
        assert_eq!(m.version, "8.0");
        assert_eq!(m.category, Category::Database);
        assert_eq!(m.icon, "database");
        assert!(m.compose.contains("image: mongo:8.0"), "{}", m.compose);
        assert!(
            m.compose
                .contains("MONGO_INITDB_ROOT_USERNAME: \"${MONGO_USER}\""),
            "{}",
            m.compose
        );
        assert!(
            m.compose
                .contains("MONGO_INITDB_ROOT_PASSWORD: \"${MONGO_PASSWORD}\""),
            "{}",
            m.compose
        );
        assert!(
            m.compose.contains("127.0.0.1:${PORT}:27017"),
            "{}",
            m.compose
        );
        assert!(m.compose.contains("mongo_data:/data/db"), "{}", m.compose);
        assert_eq!(m.volumes, vec!["mongo_data"]);
        assert_eq!(m.ports, vec!["${PORT}"]);

        let health = m.healthcheck.as_ref().expect("mongo 必须有健康检查");
        assert_eq!(health.kind, crate::manifest::HealthKind::Tcp);
        assert_eq!(health.port, "${PORT}");

        let port = m.params.iter().find(|p| p.key == "PORT").unwrap();
        assert_eq!(port.kind, ParamType::Port);
        assert!(port.required);
        assert_eq!(port.default.as_deref(), Some("27017"));

        let user = m.params.iter().find(|p| p.key == "MONGO_USER").unwrap();
        assert_eq!(user.kind, ParamType::Text);
        assert!(user.required);
        assert_eq!(user.default.as_deref(), Some("zaobot"));

        let password = m.params.iter().find(|p| p.key == "MONGO_PASSWORD").unwrap();
        assert_eq!(password.kind, ParamType::Password);
        assert!(password.required);
        assert!(password.generate);
        assert_eq!(password.min_len, Some(12));
        assert_eq!(password.max_len, Some(64));
        assert!(password.default.is_none(), "mongo 不该内置口令默认值");
    }

    #[test]
    fn mongo_template_survives_passwords_starting_with_yaml_indicators() {
        let m = get("mongo").unwrap();
        // 口令字符集允许 ! @ # % ^ & * ( ) + = - 等 YAML 指示符；模板里的
        // 环境变量必须加引号，否则安全检查替换后的 compose 会解析失败。
        for password in [
            "*ZaoBot-123456",
            "&ZaoBot-123456",
            "!ZaoBot-123456",
            "#ZaoBot-123456",
            "@ZaoBot-123456",
            "%ZaoBot-123456",
        ] {
            let mut provided = params::defaults(&m);
            provided.insert("MONGO_PASSWORD".to_string(), password.to_string());
            let values =
                params::resolve(&m, &provided).unwrap_or_else(|e| panic!("{password}: {e}"));
            let rendered = render::render(&m, "zaobot-sample", "/var/lib/zaobot", &values)
                .unwrap_or_else(|e| panic!("{password}: {e}"));
            assert!(
                rendered
                    .check_compose
                    .contains(&format!("MONGO_INITDB_ROOT_PASSWORD: \"{password}\"")),
                "{password}: {}",
                rendered.check_compose
            );
        }
    }

    #[test]
    fn catalog_has_exactly_the_builtin_apps() {
        let all = load_all().unwrap();
        let ids: Vec<&str> = all.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["redis", "postgres", "mongo", "uptime-kuma", "whoami"]
        );
        assert!(is_known("redis"));
        assert!(is_known("mongo"));
        assert!(!is_known("wordpress"));
        assert!(get("nope").is_none());
    }

    #[test]
    fn every_catalog_entry_is_deployable() {
        for m in load_all().unwrap() {
            validate_deployable(&m).unwrap_or_else(|e| panic!("{e}"));
        }
    }

    #[test]
    fn image_tags_are_fixed_and_match_the_task() {
        let expect = [
            ("redis", "redis:8.12-alpine"),
            ("postgres", "postgres:19-alpine"),
            ("mongo", "mongo:8.0"),
            ("uptime-kuma", "louislam/uptime-kuma:2.5.13"),
            ("whoami", "traefik/whoami:v1.12.0"),
        ];
        for (id, image) in expect {
            let m = get(id).unwrap();
            assert!(
                m.compose.contains(&format!("image: {image}")),
                "{id} 的镜像应为 {image}：{}",
                m.compose
            );
            assert!(!m.compose.contains(":latest"), "{id} 不能用 latest");
        }
    }

    #[test]
    fn metadata_fields_are_complete() {
        for m in load_all().unwrap() {
            assert!(!m.name.is_empty());
            assert!(!m.description.is_empty());
            assert!(!m.icon.is_empty());
            assert!(!m.zaobot_min.is_empty());
            assert!(!m.notes.is_empty(), "{} 缺少安装后提示", m.id);
            assert_eq!(m.kind, crate::manifest::AppKind::Docker, "{}", m.id);
            assert!(!m.source.name.is_empty(), "{} 缺少来源名称", m.id);
            assert!(
                m.source.url.is_empty() || m.source.url.starts_with("https://"),
                "{} 的来源 URL 必须是 https",
                m.id
            );
            assert!(matches!(
                m.category,
                Category::Website
                    | Category::Database
                    | Category::Tool
                    | Category::Cache
                    | Category::Other
            ));
        }
    }

    #[test]
    fn catalog_declares_the_expected_sources() {
        use crate::manifest::SourceType;
        let expect = [
            (
                "redis",
                SourceType::Official,
                "https://hub.docker.com/_/redis",
            ),
            (
                "postgres",
                SourceType::Official,
                "https://hub.docker.com/_/postgres",
            ),
            (
                "mongo",
                SourceType::Official,
                "https://hub.docker.com/_/mongo",
            ),
            (
                "uptime-kuma",
                SourceType::GitHub,
                "https://github.com/louislam/uptime-kuma",
            ),
            (
                "whoami",
                SourceType::GitHub,
                "https://github.com/traefik/whoami",
            ),
        ];
        for (id, kind, url) in expect {
            let m = get(id).unwrap();
            assert_eq!(m.source.kind, kind, "{id} 的来源类型");
            assert_eq!(m.source.url, url, "{id} 的来源 URL");
        }
    }

    #[test]
    fn stateful_apps_declare_named_volumes_and_stateless_does_not() {
        assert_eq!(get("redis").unwrap().volumes, vec!["redis_data"]);
        assert_eq!(get("postgres").unwrap().volumes, vec!["postgres_data"]);
        assert_eq!(get("mongo").unwrap().volumes, vec!["mongo_data"]);
        assert_eq!(
            get("uptime-kuma").unwrap().volumes,
            vec!["uptime_kuma_data"]
        );
        assert!(get("whoami").unwrap().volumes.is_empty());

        let postgres = get("postgres").unwrap();
        assert!(
            postgres
                .compose
                .contains("postgres_data:/var/lib/postgresql\n"),
            "PG18+ 必须把数据卷挂在 /var/lib/postgresql：{}",
            postgres.compose
        );
        assert!(
            !postgres.compose.contains("/var/lib/postgresql/data"),
            "PG18+ 不能挂 /var/lib/postgresql/data：{}",
            postgres.compose
        );
    }

    #[test]
    fn password_parameters_opt_into_generation() {
        for id in ["redis", "postgres", "mongo"] {
            let m = get(id).unwrap();
            let p = m
                .params
                .iter()
                .find(|p| p.kind == ParamType::Password)
                .unwrap();
            assert!(p.required, "{id} 的口令必须必填");
            assert!(p.generate, "{id} 的口令应允许一键生成");
            assert!(p.default.is_none(), "{id} 不该内置口令默认值");
        }
    }
}
