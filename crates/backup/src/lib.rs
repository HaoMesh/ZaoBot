//! 面板整体备份/恢复与 ZAOBOTENC 加密容器。
//!
//! 这两个模块原先只在 CLI 内，Web 备份管理与 CLI 共用同一套归档格式、
//! 校验与加密实现；恢复仍然只允许 CLI（面板必须停止）。

pub mod backup;
pub mod backup_crypto;
