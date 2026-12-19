//! 把前端路由清单复制到 `OUT_DIR`，供 `assets.rs` 嵌入。
//!
//! 为什么不在 `assets.rs` 里直接 `include_str!("../../../web-next/…")`：
//! Cargo 的增量构建只看本 crate 的依赖，跨 crate 的静态文件变化不一定会触发
//! 重编；复制到 `OUT_DIR` 并声明 `rerun-if-changed` 才能保证服务端白名单
//! 随前端路由表一起更新。
//!
//! 复制失败或 JSON 非法都让构建失败——静默回退成空白名单会让所有 clean URL
//! 变成 404，而且升级时很难发现。

use std::path::{Path, PathBuf};

const ROUTE_PATHS: &str = "../../web-next/src/lib/route-paths.json";

/// 递归给 `web/next` 下每个文件登记 `rerun-if-changed`。
fn emit_asset_reruns(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            emit_asset_reruns(&path);
        } else {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}

fn main() {
    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR 必须由 cargo 提供"),
    );
    let src = manifest_dir.join(ROUTE_PATHS);
    println!("cargo:rerun-if-changed={}", src.display());
    println!("cargo:rerun-if-changed=build.rs");
    // RustEmbed 嵌入的是 `web/next/**`；只声明目录本身不够可靠（目录 mtime
    // 在内容替换时不一定变化），逐文件登记才能保证「只改了前端资产」也会重编。
    emit_asset_reruns(&manifest_dir.join("web"));

    let raw = std::fs::read_to_string(&src)
        .unwrap_or_else(|e| panic!("读取路由清单 {} 失败：{e}", src.display()));

    let paths: Vec<String> = serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("路由清单 {} 不是合法 JSON：{e}", src.display()));
    if paths.is_empty() {
        panic!("路由清单 {} 不能为空", src.display());
    }
    for path in &paths {
        if !path.starts_with('/') || path.contains("..") || path.contains('\\') {
            panic!("路由清单 {} 含非法路径 `{path}`", src.display());
        }
    }

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR 必须由 cargo 提供"));
    let dest = out_dir.join("route-paths.json");
    std::fs::write(&dest, raw.as_bytes())
        .unwrap_or_else(|e| panic!("写入 {} 失败：{e}", dest.display()));
}
