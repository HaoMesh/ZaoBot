//! 面板核心：配置、存储、认证、主机信息。
//!
//! 不含任何 HTTP 概念。`zaobot-server` 依赖这里，反过来不成立。

pub mod auth;
pub mod cert;
pub mod config;
pub mod crypto;
pub mod db;
pub mod error;
pub mod host;
pub mod lock;
pub mod metrics;
pub mod model;
pub mod settings;
pub mod totp;

pub use config::Config;
pub use crypto::MasterKey;
pub use db::{AppInstanceRow, CertificateRow, Db};
pub use error::{CoreError, Result};
pub use lock::DataDirLock;
