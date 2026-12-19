//! 受约束的参数类型。
//!
//! 每一个都在 `Deserialize` 里做校验，构造不出非法值——这是「Agent 只能调
//! 工具、不能拼 shell」的第一道闸。第二道闸是 `runner` 里全程 argv 传参。
//!
//! 所有类型的 `JsonSchema` 都是手写的：schema 里带 `pattern`，模型在生成
//! 参数时就能看到约束，而不是等反序列化失败才知道。

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, Serialize};
use std::borrow::Cow;

fn bad<E: serde::de::Error>(msg: impl std::fmt::Display) -> E {
    E::custom(msg.to_string())
}

// ---------------- systemd 单元名 ----------------

/// systemd 单元名。允许字母数字与 `:` `_` `.` `@` `-`，长度 1..=128。
///
/// 为什么不用正则：为一个字符集判断引入 `regex` 依赖，等于给单二进制加了
/// 几百 KB 和一堆编译时间。手写循环 20 行就够，且更好审计。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct UnitName(String);

impl UnitName {
    pub fn new(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("单元名不能为空".into());
        }
        if s.len() > 128 {
            return Err("单元名过长（上限 128）".into());
        }
        if s.starts_with('-') {
            return Err("单元名不能以 - 开头（会被 systemctl 当成选项）".into());
        }
        for c in s.chars() {
            let ok = c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '@' | '-');
            if !ok {
                return Err(format!("单元名含非法字符 `{c}`"));
            }
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for UnitName {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::new(&raw).map_err(bad)
    }
}

impl JsonSchema for UnitName {
    fn schema_name() -> Cow<'static, str> {
        "UnitName".into()
    }
    /// 内联展开：工具的 schema 是扁平 object，出现 `$ref` 会让部分模型
    /// 直接忽略字段约束。
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^[A-Za-z0-9:_.@-]{1,128}$",
            "description": "systemd 单元名，如 nginx 或 nginx.service"
        })
    }
}

// ---------------- 条数上限 ----------------

/// 返回条数。1..=200，默认 20。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Limit(u8);

impl Limit {
    pub const DEFAULT: u8 = 20;
    pub const MAX: u8 = 200;

    pub fn new(v: u8) -> Result<Self, String> {
        if v == 0 {
            return Err("limit 至少为 1".into());
        }
        if v > Self::MAX {
            return Err(format!(
                "limit 上限 {}（一次拿太多没有意义，只会撑爆上下文）",
                Self::MAX
            ));
        }
        Ok(Self(v))
    }

    pub fn get(self) -> usize {
        self.0 as usize
    }
}

impl Default for Limit {
    fn default() -> Self {
        Self(Self::DEFAULT)
    }
}

impl<'de> Deserialize<'de> for Limit {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(u8::deserialize(d)?).map_err(bad)
    }
}

impl JsonSchema for Limit {
    fn schema_name() -> Cow<'static, str> {
        "Limit".into()
    }
    /// 内联展开：工具的 schema 是扁平 object，出现 `$ref` 会让部分模型
    /// 直接忽略字段约束。
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "integer",
            "minimum": 1,
            "maximum": 200,
            "default": 20,
            "description": "返回条数上限，1-200"
        })
    }
}

// ---------------- 日志行数 ----------------

/// 日志尾部行数。1..=2000，默认 100。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct Lines(u16);

impl Lines {
    pub const DEFAULT: u16 = 100;
    pub const MAX: u16 = 2000;

    pub fn new(v: u16) -> Result<Self, String> {
        if v == 0 {
            return Err("lines 至少为 1".into());
        }
        if v > Self::MAX {
            return Err(format!(
                "lines 上限 {}（更多请用 since 缩小时间窗，而不是拉全量）",
                Self::MAX
            ));
        }
        Ok(Self(v))
    }

    pub fn get(self) -> usize {
        self.0 as usize
    }
}

impl Default for Lines {
    fn default() -> Self {
        Self(Self::DEFAULT)
    }
}

impl<'de> Deserialize<'de> for Lines {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Self::new(u16::deserialize(d)?).map_err(bad)
    }
}

impl JsonSchema for Lines {
    fn schema_name() -> Cow<'static, str> {
        "Lines".into()
    }
    /// 内联展开：工具的 schema 是扁平 object，出现 `$ref` 会让部分模型
    /// 直接忽略字段约束。
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "integer",
            "minimum": 1,
            "maximum": 2000,
            "default": 100,
            "description": "读取最后多少行，1-2000"
        })
    }
}

// ---------------- 日志文件路径 ----------------

/// 绝对路径，且必须落在白名单目录内。
///
/// 两层防护：
/// 1. 反序列化时做**词法**检查（绝对路径、无 `..`、无 NUL）。
/// 2. 真正打开前 `canonicalize` 再做一次**物理**检查——`/var/log/x` 可能是指向
///    `/etc/shadow` 的软链，词法检查看不出来。
pub struct LogPath(String);

/// 允许读日志的根目录。刻意不含 `/etc`、`/root`、`/home`。
pub const LOG_ROOTS: &[&str] = &["/var/log", "/var/lib", "/srv", "/opt"];

/// 即使落在白名单里也不给读的路径——把这些喂给模型等于直接泄密。
pub const LOG_DENY: &[&str] = &[
    "master.key",
    "/var/lib/zaobot/zaobot.db",
    "/var/lib/zaobot/zaobot.db-wal",
];

impl LogPath {
    pub fn new(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("path 不能为空".into());
        }
        if s.len() > 4096 {
            return Err("path 过长".into());
        }
        if s.contains('\0') {
            return Err("path 含 NUL 字节".into());
        }
        if !s.starts_with('/') {
            return Err("path 必须是绝对路径".into());
        }
        if s.split('/').any(|seg| seg == "..") {
            return Err("path 不允许包含 ..".into());
        }
        if LOG_DENY.iter().any(|d| s.contains(d)) {
            return Err("该路径属于面板自身密钥/数据库，禁止通过日志工具读取".into());
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 打开前调用：解析软链后重新验证前缀，返回可安全读取的真实路径。
    pub fn resolve(&self) -> Result<std::path::PathBuf, String> {
        let real = std::fs::canonicalize(&self.0)
            .map_err(|e| format!("路径不存在或不可读：{} ({e})", self.0))?;
        let real_str = real.to_string_lossy().to_string();
        if LOG_DENY.iter().any(|d| real_str.contains(d)) {
            return Err("软链指向面板自身密钥/数据库，拒绝读取".into());
        }
        if !LOG_ROOTS.iter().any(|root| real_str.starts_with(root)) {
            return Err(format!(
                "只允许读取 {} 下的日志，`{real_str}` 不在范围内",
                LOG_ROOTS.join(" / ")
            ));
        }
        Ok(real)
    }
}

impl std::fmt::Debug for LogPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "LogPath({})", self.0)
    }
}

impl<'de> Deserialize<'de> for LogPath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::new(&raw).map_err(bad)
    }
}

impl JsonSchema for LogPath {
    fn schema_name() -> Cow<'static, str> {
        "LogPath".into()
    }
    /// 内联展开：工具的 schema 是扁平 object，出现 `$ref` 会让部分模型
    /// 直接忽略字段约束。
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^/",
            "description": "绝对路径，仅允许 /var/log /var/lib /srv /opt 下；不接受 .."
        })
    }
}

// ---------------- 纯匹配用的绝对路径 ----------------

/// 只用于「匹配挂载点」这类纯比较场景，不做 IO。
/// 不做白名单：问「/etc 所在磁盘有多满」是完全合理的问题。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct AbsPath(String);

impl AbsPath {
    pub fn new(raw: &str) -> Result<Self, String> {
        let s = raw.trim();
        if s.is_empty() {
            return Err("path 不能为空".into());
        }
        if s.len() > 4096 {
            return Err("path 过长".into());
        }
        if !s.starts_with('/') {
            return Err("path 必须是绝对路径".into());
        }
        if s.contains('\0') || s.split('/').any(|seg| seg == "..") {
            return Err("path 含 .. 或 NUL".into());
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for AbsPath {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Self::new(&raw).map_err(bad)
    }
}

impl JsonSchema for AbsPath {
    fn schema_name() -> Cow<'static, str> {
        "AbsPath".into()
    }
    /// 内联展开：工具的 schema 是扁平 object，出现 `$ref` 会让部分模型
    /// 直接忽略字段约束。
    fn inline_schema() -> bool {
        true
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": "^/",
            "description": "绝对路径，如 / 或 /var"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abs_path_basic_rules() {
        assert!(AbsPath::new("/").is_ok());
        assert!(AbsPath::new("/var").is_ok());
        assert!(AbsPath::new("var").is_err());
        assert!(AbsPath::new("/var/../etc").is_err());
    }

    #[test]
    fn unit_name_accepts_normal_values() {
        for ok in [
            "nginx",
            "nginx.service",
            "php8.2-fpm",
            "getty@tty1",
            "a_b:c",
        ] {
            assert!(UnitName::new(ok).is_ok(), "{ok} 应被接受");
        }
    }

    #[test]
    fn unit_name_rejects_injection_attempts() {
        for bad in [
            "",
            "nginx; rm -rf /",
            "nginx && id",
            "$(id)",
            "nginx`id`",
            "../etc/passwd",
            "-rf",
            "nginx service",
            "a\nb",
        ] {
            assert!(UnitName::new(bad).is_err(), "{bad:?} 必须被拒绝");
        }
    }

    #[test]
    fn unit_name_length_limit() {
        assert!(UnitName::new(&"a".repeat(128)).is_ok());
        assert!(UnitName::new(&"a".repeat(129)).is_err());
    }

    #[test]
    fn limit_is_bounded() {
        assert!(Limit::new(0).is_err());
        assert!(Limit::new(1).is_ok());
        assert!(Limit::new(200).is_ok());
        assert!(Limit::new(201).is_err());
        assert_eq!(Limit::default().get(), 20);
    }

    #[test]
    fn lines_is_bounded() {
        assert!(Lines::new(0).is_err());
        assert!(Lines::new(2000).is_ok());
        assert!(Lines::new(2001).is_err());
        assert_eq!(Lines::default().get(), 100);
    }

    #[test]
    fn log_path_lexical_rules() {
        assert!(LogPath::new("/var/log/nginx/error.log").is_ok());
        assert!(LogPath::new("var/log/x").is_err(), "必须绝对路径");
        assert!(LogPath::new("/var/log/../../etc/shadow").is_err());
        assert!(LogPath::new("/var/lib/zaobot/master.key").is_err());
        assert!(LogPath::new("/var/log/a\0b").is_err());
    }

    #[test]
    fn log_path_resolve_blocks_symlink_escape() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let dir = std::env::temp_dir().join(format!("zaobot-logpath-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let link = dir.join("escape");
            let _ = std::fs::remove_file(&link);
            symlink("/etc/passwd", &link).unwrap();

            // 词法上合法（/tmp 不在白名单，所以先在词法层被挡；
            // 这里验证 resolve 本身也会拒绝白名单外的真实路径）
            let p = LogPath::new(link.to_str().unwrap()).unwrap();
            let err = p.resolve().unwrap_err();
            assert!(err.contains("只允许读取"), "实际错误：{err}");
            let _ = std::fs::remove_file(&link);
        }
    }

    #[test]
    fn deserialization_enforces_validation() {
        let ok: Result<UnitName, _> = serde_json::from_str("\"nginx\"");
        assert!(ok.is_ok());
        let bad: Result<UnitName, _> = serde_json::from_str("\"nginx; id\"");
        assert!(bad.is_err());
    }
}
