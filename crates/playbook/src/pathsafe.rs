//! 写路径软链检查的薄适配层（C2c P0/P1 修复，R-25b-fix）。
//!
//! 规则本体只有一份，在 `crates/files/src/policy.rs`（文件线）：
//!
//! - [`resolve_for_write`]：写目标的真实落点——整条存在则 canonicalize（叶子软链
//!   跟随）；叶子是悬空软链则 `read_link` 后继续；否则最近可 canonicalize 的
//!   祖先 + 尚未存在的剩余组件。
//! - `symlink_ancestor_or_leaf`：逐前缀 `symlink_metadata`，任一祖先或叶子
//!   （含悬空叶子）是软链即命中。
//! - `is_sensitive_host_path`：已改用 `resolve_for_write`，父目录软链不再绕过。
//!
//! 这里**不复制解析逻辑**：只做平台门控与错误文本转换。`zaobot-files` 是
//! unix-only 依赖；非 unix 构建里这些检查退化为「没有软链概念」的空实现，
//! 与 `guard.rs` 之前对 `sensitive_host` 的处理一致。

use std::path::{Path, PathBuf};

/// 路径的任意祖先或叶子本身是软链吗？（悬空叶子同样算）
#[cfg(unix)]
pub fn symlink_ancestor_or_leaf(path: &Path) -> bool {
    zaobot_files::symlink_ancestor_or_leaf(path)
}

#[cfg(not(unix))]
pub fn symlink_ancestor_or_leaf(_path: &Path) -> bool {
    false
}

/// 只查**祖先**：`symlink` / `unlink` 这类「操作叶子本身」的动作，叶子是软链
/// 是正常状态（替换/删除的正是那条链接），但祖先软链仍会把操作引到别处。
///
/// 用文件线 helper 检查父路径，不在本模块重新逐段 walk。
pub fn symlink_in_ancestors(path: &Path) -> bool {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => symlink_ancestor_or_leaf(parent),
        _ => false,
    }
}

/// 解析写目标的真实落点。`Err` 表示无法安全解析（空路径 / 软链层数过多）。
#[cfg(unix)]
pub fn resolve_for_write(path: &Path) -> Result<PathBuf, String> {
    zaobot_files::resolve_for_write(path).map_err(|err| err.to_string())
}

/// 非 unix：没有要解析的软链，退化为词法归一化（仅供编译与平台一致性）。
#[cfg(not(unix))]
pub fn resolve_for_write(path: &Path) -> Result<PathBuf, String> {
    Ok(lexical_normalize(path))
}

/// 宿主敏感清单（含路径解析）。清单只有一份，在 `zaobot_files`。
#[cfg(unix)]
pub fn is_sensitive_host_path(path: &Path) -> bool {
    zaobot_files::is_sensitive_host_path(path)
}

#[cfg(not(unix))]
pub fn is_sensitive_host_path(_path: &Path) -> bool {
    false
}

#[cfg(not(unix))]
fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push(Path::new("/")),
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_check_ignores_the_leaf_itself() {
        // 纯词法前提：叶子是 `x`，parent 是 `/a/b`。是否真的存在由 helper
        // 查盘；这里只固定「查的是 parent 而不是整条路径」这层契约。
        assert!(!symlink_in_ancestors(Path::new("/")));
        assert!(!symlink_in_ancestors(Path::new(
            "/definitely-missing-zaobot-dir/x"
        )));
    }
}
