//! 安全清理扫描（只读）。
//!
//! ```text
//! GET /api/cleanup → 可清理类别与估算回收空间
//! ```
//!
//! 只统计四类**固定、可解释**的对象，不接受用户传路径：
//! - APT 下载缓存（/var/cache/apt/archives）
//! - systemd journal（只提示保留最近 7 天）
//! - Docker 悬空镜像
//! - Docker 构建缓存（只清理 7 天前）
//!
//! 扫描只读，不删除任何东西；真正执行走 `system_cleanup` 内置剧本。

use std::time::Duration;

use axum::Json;
use axum::extract::State;
use serde_json::{Value, json};

use crate::auth::AuthUser;
use crate::error::ApiResult;
use crate::state::AppState;

const APT_ARCHIVES: &str = "/var/cache/apt/archives";

fn parse_human_bytes(raw: &str) -> Option<u64> {
    let text = raw.trim();
    let split = text
        .char_indices()
        .find(|(_, c)| !c.is_ascii_digit() && *c != '.')
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let number: f64 = text[..split].parse().ok()?;
    let unit = text[split..]
        .trim()
        .trim_end_matches('B')
        .trim()
        .to_ascii_uppercase();
    let factor = match unit.as_str() {
        "" => 1.0,
        "K" | "KB" | "KIB" => 1024.0,
        "M" | "MB" | "MIB" => 1024.0 * 1024.0,
        "G" | "GB" | "GIB" => 1024.0 * 1024.0 * 1024.0,
        "T" | "TB" | "TIB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * factor).round() as u64)
}

/// `journalctl --disk-usage` 的常见输出：
/// `Archived and active journals take up 1.2G in the file system.`
pub fn parse_journal_usage(text: &str) -> Option<u64> {
    for token in text.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| c == ',' || c == '.' || c == ';');
        if let Some(bytes) = parse_human_bytes(cleaned) {
            return Some(bytes);
        }
    }
    None
}

async fn du_bytes(state: &AppState, path: &str) -> Option<u64> {
    let out = state
        .runner
        .run(
            "du",
            &["-sb".to_string(), path.to_string()],
            Duration::from_secs(10),
        )
        .await
        .ok()?;
    if !out.success() {
        return None;
    }
    out.stdout.split_whitespace().next()?.parse().ok()
}

async fn journal_bytes(state: &AppState) -> Option<u64> {
    let out = state
        .runner
        .run(
            "journalctl",
            &["--disk-usage".to_string()],
            Duration::from_secs(10),
        )
        .await
        .ok()?;
    if !out.success() {
        return None;
    }
    parse_journal_usage(&out.stdout)
}

/// `docker image ls --filter dangling=true --format '{{.Size}}'` 的每行大小求和。
/// 只统计悬空镜像；不能拿 `docker system df` 的 Images Reclaimable，因为它还包含
/// 未被容器使用但仍有标签的镜像，而清理动作只删 dangling 镜像。
fn docker_dangling_bytes(rows: &str) -> u64 {
    rows.lines()
        .filter_map(|line| parse_human_bytes(line.trim()))
        .sum()
}

async fn docker_dangling_usage(state: &AppState) -> Option<u64> {
    let out = state
        .runner
        .run(
            "docker",
            &[
                "image".to_string(),
                "ls".to_string(),
                "--filter".to_string(),
                "dangling=true".to_string(),
                "--format".to_string(),
                "{{.Size}}".to_string(),
            ],
            Duration::from_secs(10),
        )
        .await
        .ok()?;
    if !out.success() {
        return None;
    }
    Some(docker_dangling_bytes(&out.stdout))
}

/// 清理扫描。所有单项失败都降级为 `bytes: null` + note，不返回 500。
pub async fn scan(State(state): State<AppState>, AuthUser(_): AuthUser) -> ApiResult<Json<Value>> {
    let apt = du_bytes(&state, APT_ARCHIVES).await;
    let journal = journal_bytes(&state).await;
    let docker_images = docker_dangling_usage(&state).await;

    let mut notes = Vec::new();
    if apt.is_none() {
        notes.push("未能读取 APT 下载缓存大小（目录不存在或 du 不可用）".to_string());
    }
    if journal.is_none() {
        notes.push("未能读取 systemd journal 大小（journalctl 不可用）".to_string());
    }
    if docker_images.is_none() {
        notes.push("未能读取 Docker 悬空镜像大小（daemon 不可用或当前用户无权限）".to_string());
    }

    Ok(Json(json!({
        "items": [
            {
                "id": "apt_cache",
                "label": "APT 下载缓存",
                "description": "已下载的 .deb 安装包缓存；删除后不会影响已安装软件。",
                "bytes": apt,
            },
            {
                "id": "journal",
                "label": "系统日志（保留最近 7 天）",
                "description": "清理 7 天前的 systemd journal；最近 7 天日志保留。",
                "bytes": journal,
            },
            {
                "id": "docker_images",
                "label": "Docker 悬空镜像",
                "description": "没有标签、没有容器引用的镜像；不会删除卷、容器或网络。",
                "bytes": docker_images,
            },
            {
                "id": "docker_build_cache",
                "label": "Docker 构建缓存（7 天前）",
                "description": "只清理 7 天前的构建缓存；不会删除正在使用的镜像或卷，精确大小由 Docker 在执行时报告。",
                "bytes": null,
            }
        ],
        "notes": notes,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_journal_and_docker_sizes() {
        assert_eq!(
            parse_journal_usage("Archived and active journals take up 1.2G in the file system."),
            Some(1_288_490_189)
        );
        assert_eq!(parse_journal_usage("0B"), Some(0));
        assert_eq!(
            docker_dangling_bytes(
                "1.2GB
300MB
"
            ),
            1_288_490_189 + 300 * 1024 * 1024
        );
        assert_eq!(
            docker_dangling_bytes(
                "0B
"
            ),
            0
        );
        assert_eq!(
            docker_dangling_bytes(
                "weird
"
            ),
            0
        );
    }

    #[tokio::test]
    async fn scan_is_degraded_not_500_when_commands_fail() {
        use std::sync::Arc;
        use zaobot_core::config::test_config;
        use zaobot_tools::MockRunner;

        let cfg = test_config("cleanup-scan");
        cfg.ensure_dirs().unwrap();
        let db = zaobot_core::Db::open_memory().unwrap();
        let state = AppState::for_test(cfg, db).with_runner(Arc::new(MockRunner::new()));
        let Json(v) = scan(
            State(state),
            AuthUser(zaobot_core::model::Identity {
                user_id: 1,
                username: "admin".into(),
                must_change_password: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(v["items"].as_array().unwrap().len(), 4);
        assert!(v["items"][0]["bytes"].is_null());
        assert!(!v["notes"].as_array().unwrap().is_empty());
    }
}
