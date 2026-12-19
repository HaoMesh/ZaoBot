//! 应用商店的纯逻辑层（ADR-025）。
//!
//! 这个 crate **不碰宿主机**：没有 docker、没有文件系统写入、没有 HTTP。
//! 它只回答四个问题：
//!
//! 1. catalog 里的 manifest 是否合法（字段、参数、镜像 tag、卷名）；
//! 2. 用户给的参数是否落在 manifest 声明的范围内；
//! 3. 渲染出的 compose 是否越过了 ADR-025 §1.3 的安全边界；
//! 4. 某个实例的端口是否还被站点（`kind=proxy`）引用。
//!
//! 执行（写文件、`docker compose config/up/down`、登记实例）在
//! `zaobot-playbook` 的 `app_deploy` / `app_destroy` 动作与 server 层完成。
//! 纯逻辑单独成 crate 是为了让安全边界能被逐条测试，而不是埋在动作里。

pub mod catalog;
pub mod manifest;
pub mod params;
pub mod references;
pub mod render;
pub mod safety;
mod template;

pub use manifest::{
    AppKind, AppSource, Category, Charset, HealthKind, Healthcheck, Manifest, Param, ParamType,
    SourceType, version_at_least, version_major,
};
pub use references::referencing_sites;
pub use render::{RenderedCompose, ResolvedHealth, render, render_with_mirror};
