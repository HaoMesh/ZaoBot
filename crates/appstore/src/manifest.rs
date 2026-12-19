//! 应用清单（manifest）的严格 schema 与结构校验。
//!
//! 字段按 ADR-025 §1.2。`deny_unknown_fields` 是硬要求：catalog 是我们自己
//! 发布的，拼错一个字段名应当在构建/加载时炸掉，而不是被静默忽略后带着
//! 半个配置上线。
//!
//! 这里只做**结构**校验（字段、取值范围、卷名、占位符声明）。compose 的
//! 安全边界在 [`crate::safety`]，参数取值在 [`crate::params`]——那些需要
//! 具体参数值才能判断。

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// 应用分类。与 ADR-025 §1.2 的枚举一致。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Website,
    Database,
    Tool,
    Cache,
    Other,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Website => "website",
            Self::Database => "database",
            Self::Tool => "tool",
            Self::Cache => "cache",
            Self::Other => "other",
        }
    }
}

/// 应用类型。`Docker` 是 catalog 里的 Compose 应用；`System` 预留给面板
/// 自带的系统组件（当前 catalog 不使用，但前端要能按它渲染不同的卡片）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AppKind {
    #[default]
    Docker,
    System,
}

/// 应用的来源类型。序列化值就是前端契约：official / github / mirror /
/// custom / system。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceType {
    #[default]
    Official,
    GitHub,
    Mirror,
    Custom,
    System,
}

/// 应用来源。`url` 是给人点开核对的页面，可以为空（例如自研应用）；
/// 非空时必须走 https，catalog 是随发布签名的内容，不能让 http 链接混进来。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppSource {
    #[serde(rename = "type", default)]
    pub kind: SourceType,
    #[serde(default = "default_source_name")]
    pub name: String,
    #[serde(default)]
    pub url: String,
}

const DEFAULT_SOURCE_NAME: &str = "Docker 官方镜像";
const SOURCE_NAME_MAX: usize = 120;
const SOURCE_URL_MAX: usize = 300;

fn default_source_name() -> String {
    DEFAULT_SOURCE_NAME.to_string()
}

impl Default for AppSource {
    fn default() -> Self {
        Self {
            kind: SourceType::default(),
            name: default_source_name(),
            url: String::new(),
        }
    }
}

/// 参数类型。密码与端口不是普通字符串：它们在写入 compose/.env 之前
/// 必须按类型收窄，否则一个换行就能改写 YAML。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamType {
    Port,
    Text,
    Password,
    Select,
    Number,
    Bool,
}

impl ParamType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Port => "port",
            Self::Text => "text",
            Self::Password => "password",
            Self::Select => "select",
            Self::Number => "number",
            Self::Bool => "bool",
        }
    }
}

/// `text` 参数允许的字符集。默认 `alnum_dash`（`[A-Za-z0-9._-]`），
/// 覆盖库名、用户名、路径片段这些常见用途。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Charset {
    Alnum,
    AlnumDash,
    AlnumUnderscore,
}

impl Charset {
    fn allows(self, c: char) -> bool {
        match self {
            Self::Alnum => c.is_ascii_alphanumeric(),
            Self::AlnumDash => c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'),
            Self::AlnumUnderscore => c.is_ascii_alphanumeric() || c == '_',
        }
    }
}

/// ADR-017 的 Secret 字符集：`[A-Za-z0-9!@#%^&*()_+=-]`。
/// 刻意不含引号、反斜杠、`$`、空白与换行——这些字符会改变 `.env` 或
/// compose 的含义，而口令不需要它们。
pub const PASSWORD_CHARSET: &str =
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#%^&*()_+=-";

/// 一个参数声明。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    /// envKey：`[A-Z0-9_]{1,40}`。compose 里的 `${KEY}` 就是它。
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub kind: ParamType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, deserialize_with = "de_opt_scalar")]
    pub default: Option<String>,
    /// 安装对话框可以一键生成（只对 password 有意义）。
    #[serde(default)]
    pub generate: bool,
    #[serde(default)]
    pub min_len: Option<usize>,
    #[serde(default)]
    pub max_len: Option<usize>,
    /// select 的候选值。
    #[serde(default)]
    pub values: Vec<String>,
    #[serde(default)]
    pub min: Option<i64>,
    #[serde(default)]
    pub max: Option<i64>,
    #[serde(default)]
    pub charset: Option<Charset>,
    #[serde(default)]
    pub help: String,
}

impl Param {
    /// 缺省长度：password 12、text 64。
    pub fn effective_min_len(&self) -> usize {
        match self.kind {
            ParamType::Password => self.min_len.unwrap_or(12),
            _ => 0,
        }
    }

    pub fn effective_max_len(&self) -> usize {
        self.max_len.unwrap_or(64)
    }

    pub fn effective_charset(&self) -> Charset {
        self.charset.unwrap_or(Charset::AlnumDash)
    }

    /// 结构校验。错误消息必须指名参数与期望，人才能改 catalog。
    pub fn validate(&self) -> Result<(), String> {
        let key = &self.key;
        if !valid_env_key(key) {
            return Err(format!("参数 key `{key}` 不合法：只允许 [A-Z0-9_]{{1,40}}"));
        }
        if self.label.trim().is_empty() {
            return Err(format!("参数 `{key}` 缺少 label"));
        }

        match self.kind {
            ParamType::Port => {
                if self.generate {
                    return Err(format!("参数 `{key}` 是 port，不能 generate"));
                }
                if let Some(d) = &self.default {
                    validate_port(d).map_err(|e| format!("参数 `{key}` 的默认值：{e}"))?;
                }
            }
            ParamType::Password => {
                if !self.values.is_empty() {
                    return Err(format!("参数 `{key}` 是 password，不能声明 values"));
                }
                let min = self.min_len.unwrap_or(12);
                let max = self.max_len.unwrap_or(64);
                if !(12..=64).contains(&min) {
                    return Err(format!(
                        "参数 `{key}` 的 min_len 必须在 12..=64，收到 {min}"
                    ));
                }
                if max < min || max > 64 {
                    return Err(format!(
                        "参数 `{key}` 的 max_len 必须在 min_len..=64，收到 {max}"
                    ));
                }
                if let Some(d) = &self.default {
                    validate_password(d, min, max)
                        .map_err(|e| format!("参数 `{key}` 的默认值：{e}"))?;
                }
            }
            ParamType::Text => {
                let max = self.max_len.unwrap_or(64);
                if !(1..=256).contains(&max) {
                    return Err(format!(
                        "参数 `{key}` 的 max_len 必须在 1..=256，收到 {max}"
                    ));
                }
                if self.generate {
                    return Err(format!("参数 `{key}` 是 text，不能 generate"));
                }
                if let Some(d) = &self.default {
                    validate_text(d, self.effective_charset(), max)
                        .map_err(|e| format!("参数 `{key}` 的默认值：{e}"))?;
                }
            }
            ParamType::Select => {
                if self.values.is_empty() {
                    return Err(format!("参数 `{key}` 是 select，但没有 values"));
                }
                let mut seen = BTreeSet::new();
                for v in &self.values {
                    if v.is_empty() || v.len() > 64 || !safe_select_value(v) {
                        return Err(format!("参数 `{key}` 的候选值 `{v}` 不合法"));
                    }
                    if !seen.insert(v.as_str()) {
                        return Err(format!("参数 `{key}` 的候选值 `{v}` 重复"));
                    }
                }
                if let Some(d) = &self.default {
                    if !self.values.iter().any(|v| v == d) {
                        return Err(format!("参数 `{key}` 的默认值 `{d}` 不在 values 里"));
                    }
                }
                if self.generate {
                    return Err(format!("参数 `{key}` 是 select，不能 generate"));
                }
            }
            ParamType::Number => {
                if let (Some(min), Some(max)) = (self.min, self.max)
                    && min > max
                {
                    return Err(format!("参数 `{key}` 的 min={min} 大于 max={max}"));
                }
                if let Some(d) = &self.default {
                    validate_number(d, self.min, self.max)
                        .map_err(|e| format!("参数 `{key}` 的默认值：{e}"))?;
                }
                if self.generate {
                    return Err(format!("参数 `{key}` 是 number，不能 generate"));
                }
            }
            ParamType::Bool => {
                if self.generate {
                    return Err(format!("参数 `{key}` 是 bool，不能 generate"));
                }
                if let Some(d) = &self.default {
                    validate_bool(d).map_err(|e| format!("参数 `{key}` 的默认值：{e}"))?;
                }
            }
        }
        Ok(())
    }
}

/// 健康检查。`port` 是占位符（例如 `${PORT}`），渲染后必须是宿主端口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthKind {
    Http,
    Tcp,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Healthcheck {
    #[serde(rename = "type")]
    pub kind: HealthKind,
    pub port: String,
    #[serde(default = "default_health_path")]
    pub path: String,
    #[serde(default = "default_health_timeout")]
    pub timeout_secs: u64,
}

fn default_health_path() -> String {
    "/".to_string()
}

fn default_health_timeout() -> u64 {
    120
}

/// 一份应用清单。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// `[a-z0-9-]{2,40}`。
    pub id: String,
    pub name: String,
    pub category: Category,
    /// Docker 应用 / 系统应用。缺省按 Docker 处理。
    #[serde(default)]
    pub kind: AppKind,
    /// 来源标注（官方 / GitHub / 镜像 / 自定义 / 系统）。
    #[serde(default)]
    pub source: AppSource,
    /// 应用版本（展示与实例登记用）。不允许写 `latest`。
    pub version: String,
    /// 低于这个面板版本不展示（点分数字）。
    pub zaobot_min: String,
    pub description: String,
    /// lucide 图标名。
    pub icon: String,
    #[serde(default)]
    pub params: Vec<Param>,
    /// 内联 compose 模板，占位符 `${KEY}`。**序列化时不输出**：
    /// 详情接口只需要参数 schema，compose 全文只在部署预演里出现。
    #[serde(skip_serializing)]
    pub compose: String,
    /// 命名卷（compose 里的卷名，不是完整 docker 卷名）。
    #[serde(default)]
    pub volumes: Vec<String>,
    /// 需要预检的宿主端口，通常就是 `${PORT}`。
    #[serde(default)]
    pub ports: Vec<String>,
    #[serde(default)]
    pub healthcheck: Option<Healthcheck>,
    #[serde(default)]
    pub notes: String,
}

impl Manifest {
    pub fn from_yaml(text: &str) -> Result<Self, String> {
        let m: Manifest =
            serde_yaml::from_str(text).map_err(|e| format!("manifest YAML 解析失败：{e}"))?;
        m.validate()?;
        Ok(m)
    }

    /// 结构校验。compose 的安全检查不在这里做（需要具体实例与参数值）。
    pub fn validate(&self) -> Result<(), String> {
        if !valid_id(&self.id) {
            return Err(format!(
                "应用 id `{}` 不合法：只允许 [a-z0-9-]{{2,40}}，首尾必须是字母或数字",
                self.id
            ));
        }
        if self.name.trim().is_empty() {
            return Err(format!("应用 {} 缺少 name", self.id));
        }
        if self.version.trim().is_empty() {
            return Err(format!("应用 {} 缺少 version", self.id));
        }
        if self.version.eq_ignore_ascii_case("latest") {
            return Err(format!(
                "应用 {} 的 version 不能是 `latest`：版本必须是固定值",
                self.id
            ));
        }
        if parse_version(&self.zaobot_min).is_none() {
            return Err(format!(
                "应用 {} 的 zaobot_min `{}` 不是点分数字",
                self.id, self.zaobot_min
            ));
        }
        if self.description.trim().is_empty() {
            return Err(format!("应用 {} 缺少 description", self.id));
        }
        if self.icon.trim().is_empty() {
            return Err(format!("应用 {} 缺少 icon", self.id));
        }
        if self.source.name.trim().is_empty() {
            return Err(format!("应用 {} 的 source.name 不能为空", self.id));
        }
        if self.source.name.chars().count() > SOURCE_NAME_MAX {
            return Err(format!(
                "应用 {} 的 source.name 过长（最多 {SOURCE_NAME_MAX} 字符）",
                self.id
            ));
        }
        if !self.source.url.is_empty() {
            if !self.source.url.starts_with("https://") {
                return Err(format!(
                    "应用 {} 的 source.url 必须以 https:// 开头或留空，收到 `{}`",
                    self.id, self.source.url
                ));
            }
            if self.source.url.chars().count() > SOURCE_URL_MAX
                || self.source.url.chars().any(char::is_whitespace)
            {
                return Err(format!(
                    "应用 {} 的 source.url 不合法（最多 {SOURCE_URL_MAX} 字符且不能含空白）",
                    self.id
                ));
            }
        }
        if self.compose.trim().is_empty() {
            return Err(format!("应用 {} 缺少 compose", self.id));
        }

        let mut keys = BTreeSet::new();
        for p in &self.params {
            p.validate().map_err(|e| format!("应用 {}：{e}", self.id))?;
            if !keys.insert(p.key.as_str()) {
                return Err(format!("应用 {} 的参数 `{}` 重复", self.id, p.key));
            }
        }

        let mut seen_volumes = BTreeSet::new();
        for v in &self.volumes {
            zaobot_docker::VolumeName::parse(v)
                .map_err(|e| format!("应用 {} 的卷 `{v}` 不合法：{e}", self.id))?;
            if !seen_volumes.insert(v.as_str()) {
                return Err(format!("应用 {} 的卷 `{v}` 重复", self.id));
            }
        }

        let mut seen_port = BTreeSet::new();
        for tpl in &self.ports {
            let Some(key) = placeholder_key(tpl) else {
                return Err(format!(
                    "应用 {} 的 ports 项 `{tpl}` 必须是单个 `${{KEY}}` 占位符",
                    self.id
                ));
            };
            let Some(p) = self.params.iter().find(|p| p.key == key) else {
                return Err(format!(
                    "应用 {} 的 ports 引用了未声明参数 `{key}`",
                    self.id
                ));
            };
            if p.kind != ParamType::Port {
                return Err(format!(
                    "应用 {} 的 ports 占位符 `{key}` 必须是 port 类型",
                    self.id
                ));
            }
            if !seen_port.insert(key) {
                return Err(format!("应用 {} 的 ports 占位符 `{key}` 重复", self.id));
            }
        }

        if let Some(h) = &self.healthcheck {
            let Some(key) = placeholder_key(&h.port) else {
                return Err(format!(
                    "应用 {} 的 healthcheck.port `{}` 必须是单个 `${{KEY}}` 占位符",
                    self.id, h.port
                ));
            };
            let Some(p) = self.params.iter().find(|p| p.key == key) else {
                return Err(format!(
                    "应用 {} 的 healthcheck 引用了未声明参数 `{key}`",
                    self.id
                ));
            };
            if p.kind != ParamType::Port {
                return Err(format!(
                    "应用 {} 的 healthcheck 占位符 `{key}` 必须是 port 类型",
                    self.id
                ));
            }
            if !h.path.starts_with('/')
                || h.path.len() > 256
                || h.path.contains('\r')
                || h.path.contains('\n')
                || h.path.contains(' ')
            {
                return Err(format!(
                    "应用 {} 的 healthcheck.path `{}` 不合法",
                    self.id, h.path
                ));
            }
            if !(1..=1800).contains(&h.timeout_secs) {
                return Err(format!(
                    "应用 {} 的 healthcheck.timeout_secs 必须在 1..=1800",
                    self.id
                ));
            }
        }
        Ok(())
    }
}

fn de_opt_scalar<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    let raw = Option::<serde_yaml::Value>::deserialize(d)?;
    match raw {
        None | Some(serde_yaml::Value::Null) => Ok(None),
        Some(serde_yaml::Value::String(s)) => Ok(Some(s)),
        Some(serde_yaml::Value::Number(n)) => Ok(Some(n.to_string())),
        Some(serde_yaml::Value::Bool(b)) => Ok(Some(b.to_string())),
        Some(other) => Err(D::Error::custom(format!(
            "默认值只支持标量，收到 {other:?}"
        ))),
    }
}

fn valid_id(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 || bytes.len() > 40 {
        return false;
    }
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    alnum(bytes[0])
        && alnum(bytes[bytes.len() - 1])
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

fn valid_env_key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// 整个字符串恰好是一个 `${KEY}` 占位符。
fn placeholder_key(s: &str) -> Option<&str> {
    let inner = s.trim().strip_prefix("${")?.strip_suffix('}')?;
    if valid_env_key(inner) {
        Some(inner)
    } else {
        None
    }
}

fn parse_version(raw: &str) -> Option<Vec<u64>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    for part in raw.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out.push(part.parse::<u64>().ok()?);
    }
    if out.len() > 4 { None } else { Some(out) }
}

/// 把 `"19"` / `"8.12"` / `"1.12.0"` / `"v1.12.0"` 解析成主版本号。
///
/// 允许可选前导 `v`/`V`；取开头连续数字；无数字或主版本为 0 → `None`。
/// 不用于 `zaobot_min` 比较（那用 [`version_at_least`]），只给 catalog 与
/// 应用实例的主版本守卫用。
pub fn version_major(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let raw = raw.strip_prefix(['v', 'V']).unwrap_or(raw);
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return None;
    }
    let major: u64 = digits.parse().ok()?;
    (major != 0).then_some(major)
}

/// `current >= required` 的点分版本比较。非数字版本一律按不满足处理，
/// 这是 catalog 加载时就会被拒的形态，调用方只需安全返回 false。
pub fn version_at_least(current: &str, required: &str) -> bool {
    let Some(mut a) = parse_version(current) else {
        return false;
    };
    let Some(mut b) = parse_version(required) else {
        return false;
    };
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    a >= b
}

pub fn validate_port(raw: &str) -> Result<u16, String> {
    let v = raw.trim();
    let port: u16 = v
        .parse()
        .map_err(|_| format!("需要 1..65535 的端口，收到 `{raw}`"))?;
    if port == 0 {
        return Err(format!("端口不能是 0（收到 `{raw}`）"));
    }
    Ok(port)
}

pub fn validate_text(raw: &str, charset: Charset, max_len: usize) -> Result<String, String> {
    let v = raw.trim();
    let len = v.chars().count();
    if len == 0 || len > max_len {
        return Err(format!("长度必须在 1..={max_len}，收到 {len}"));
    }
    if !v.chars().all(|c| charset.allows(c)) {
        return Err(format!("含不允许的字符（允许字符集 {charset:?}）：`{v}`"));
    }
    Ok(v.to_string())
}

pub fn validate_password(raw: &str, min_len: usize, max_len: usize) -> Result<String, String> {
    let len = raw.chars().count();
    if !(min_len..=max_len).contains(&len) {
        return Err(format!("长度必须在 {min_len}..={max_len}，收到 {len}"));
    }
    if !raw.chars().all(|c| PASSWORD_CHARSET.contains(c)) {
        return Err("含不允许的字符：口令只允许 [A-Za-z0-9!@#%^&*()_+=-]".to_string());
    }
    Ok(raw.to_string())
}

fn safe_select_value(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub fn validate_number(raw: &str, min: Option<i64>, max: Option<i64>) -> Result<String, String> {
    let v = raw.trim();
    let n: i64 = v.parse().map_err(|_| format!("需要整数，收到 `{raw}`"))?;
    if let Some(min) = min
        && n < min
    {
        return Err(format!("不能小于 {min}，收到 {n}"));
    }
    if let Some(max) = max
        && n > max
    {
        return Err(format!("不能大于 {max}，收到 {n}"));
    }
    Ok(n.to_string())
}

/// 布尔归一成 `"true"` / `"false"`。compose 与 .env 只认这两个小写词。
pub fn validate_bool(raw: &str) -> Result<String, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok("true".to_string()),
        "0" | "false" | "no" | "off" => Ok("false".to_string()),
        other => Err(format!("需要布尔值，收到 `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal(id: &str) -> String {
        format!(
            "id: {id}\n\
             name: 应用\n\
             category: tool\n\
             version: \"1.0\"\n\
             zaobot_min: \"0.5.0\"\n\
             description: 说明\n\
             icon: box\n\
             compose: |\n  services:\n    app:\n      image: alpine:3.20\n"
        )
    }

    #[test]
    fn accepts_a_minimal_manifest() {
        let m = Manifest::from_yaml(&minimal("demo")).unwrap();
        assert_eq!(m.id, "demo");
        assert_eq!(m.category, Category::Tool);
        assert_eq!(m.version, "1.0");
    }

    #[test]
    fn kind_and_source_default_when_omitted() {
        let m = Manifest::from_yaml(&minimal("demo")).unwrap();
        assert_eq!(m.kind, AppKind::Docker);
        assert_eq!(m.source.kind, SourceType::Official);
        assert_eq!(m.source.name, "Docker 官方镜像");
        assert_eq!(m.source.url, "");
        assert_eq!(AppSource::default(), m.source);
    }

    #[test]
    fn kind_and_source_serialize_to_json() {
        let yaml = minimal("demo").replace(
            "icon: box\n",
            "icon: box\n\
             kind: docker\n\
             source:\n\
             \x20 type: github\n\
             \x20 name: louislam/uptime-kuma\n\
             \x20 url: https://github.com/louislam/uptime-kuma\n",
        );
        let m = Manifest::from_yaml(&yaml).unwrap();
        assert_eq!(m.kind, AppKind::Docker);
        assert_eq!(m.source.kind, SourceType::GitHub);

        let v = serde_json::to_value(&m).unwrap();
        assert_eq!(v["kind"], "docker");
        assert_eq!(v["source"]["type"], "github");
        assert_eq!(v["source"]["name"], "louislam/uptime-kuma");
        assert_eq!(
            v["source"]["url"],
            "https://github.com/louislam/uptime-kuma"
        );
        assert!(v.get("compose").is_none(), "JSON 不输出 compose");
    }

    #[test]
    fn system_kind_is_allowed() {
        let yaml = minimal("demo").replace("icon: box\n", "icon: box\nkind: system\n");
        let m = Manifest::from_yaml(&yaml).unwrap();
        assert_eq!(m.kind, AppKind::System);
        assert_eq!(serde_json::to_value(&m).unwrap()["kind"], "system");
    }

    #[test]
    fn invalid_source_url_or_name_is_rejected() {
        for url in [
            "http://hub.docker.com/_/redis",
            "ftp://example.com/x",
            "hub.docker.com/_/redis",
            "https://example.com/a b",
        ] {
            let yaml = minimal("demo").replace(
                "icon: box\n",
                &format!("icon: box\nsource:\n  name: 官方\n  url: {url}\n"),
            );
            let err = Manifest::from_yaml(&yaml).unwrap_err();
            assert!(err.contains("source"), "{url}: {err}");
        }

        let yaml = minimal("demo").replace(
            "icon: box\n",
            "icon: box\nsource:\n  name: \"  \"\n  url: https://example.com\n",
        );
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(err.contains("source.name"), "{err}");

        let ok = minimal("demo").replace(
            "icon: box\n",
            "icon: box\nsource:\n  type: custom\n  name: 自研\n",
        );
        assert_eq!(
            Manifest::from_yaml(&ok).unwrap().source.kind,
            SourceType::Custom
        );
    }

    #[test]
    fn rejects_unknown_top_level_fields() {
        let mut yaml = minimal("demo");
        yaml.push_str("scripts: |\n  curl | bash\n");
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(
            err.contains("unknown field") || err.contains("scripts"),
            "{err}"
        );
    }

    #[test]
    fn rejects_latest_for_the_version() {
        let yaml = minimal("demo").replace("version: \"1.0\"", "version: latest");
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(err.contains("latest"), "{err}");
    }

    #[test]
    fn rejects_bad_ids() {
        for id in ["Demo", "a", "-demo", "demo-", "de mo", "demo_latest"] {
            let err = Manifest::from_yaml(&minimal(id)).unwrap_err();
            assert!(err.contains("id"), "{id}: {err}");
        }
    }

    #[test]
    fn rejects_bad_zaobot_min() {
        let yaml = minimal("demo").replace("zaobot_min: \"0.5.0\"", "zaobot_min: \"v1\"");
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(err.contains("zaobot_min"), "{err}");
    }

    #[test]
    fn param_keys_are_env_keys() {
        let yaml = minimal("demo").replace(
            "compose: |",
            "params:\n  - key: port_http\n    label: 端口\n    type: port\ncompose: |",
        );
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(err.contains("key"), "{err}");
    }

    #[test]
    fn password_length_bounds_are_enforced_at_manifest_time() {
        let base = minimal("demo");
        for (min, max) in [(11, 64), (12, 11), (12, 65), (12, 100)] {
            let yaml = base.replace(
                "compose: |",
                &format!(
                    "params:\n  - key: PASSWORD\n    label: 口令\n    type: password\n    min_len: {min}\n    max_len: {max}\ncompose: |"
                ),
            );
            assert!(Manifest::from_yaml(&yaml).is_err(), "min={min} max={max}");
        }
        let ok = base.replace(
            "compose: |",
            "params:\n  - key: PASSWORD\n    label: 口令\n    type: password\n    min_len: 12\n    max_len: 64\ncompose: |",
        );
        assert!(Manifest::from_yaml(&ok).is_ok());
    }

    #[test]
    fn select_default_must_be_a_candidate() {
        let yaml = minimal("demo").replace(
            "compose: |",
            "params:\n  - key: MODE\n    label: 模式\n    type: select\n    values: [fast, safe]\n    default: other\ncompose: |",
        );
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(err.contains("不在 values"), "{err}");
    }

    #[test]
    fn duplicate_volume_and_port_are_rejected() {
        let yaml = minimal("demo").replace(
            "compose: |",
            "params:\n  - key: PORT\n    label: 端口\n    type: port\n    default: 80\nvolumes: [data, data]\nports: [\"${PORT}\", \"${PORT}\"]\ncompose: |",
        );
        let err = Manifest::from_yaml(&yaml).unwrap_err();
        assert!(err.contains("重复"), "{err}");

        let yaml = minimal("demo").replace(
            "compose: |",
            "params:\n  - key: PORT\n    label: 端口\n    type: port\n    default: 80\nports: [\"${PORT}\", \"${PORT}\"]\ncompose: |",
        );
        assert!(Manifest::from_yaml(&yaml).is_err());
    }

    #[test]
    fn port_placeholders_must_be_a_single_key_of_type_port() {
        let base = minimal("demo");
        for (params, ports) in [
            (
                "params:\n  - key: PORT\n    label: 端口\n    type: port\n",
                "ports: [\"80\"]\n",
            ),
            (
                "params:\n  - key: NAME\n    label: 名称\n    type: text\n",
                "ports: [\"${NAME}\"]\n",
            ),
            (
                "params:\n  - key: PORT\n    label: 端口\n    type: port\n",
                "ports: [\"127.0.0.1:${PORT}:80\"]\n",
            ),
        ] {
            let yaml = base
                .replace("compose: |", &format!("{params}compose: |"))
                .replace("icon: box\n", &format!("icon: box\n{ports}"));
            assert!(Manifest::from_yaml(&yaml).is_err(), "{params} / {ports}");
        }
    }

    #[test]
    fn healthcheck_path_and_timeout_are_validated() {
        let base = minimal("demo").replace(
            "compose: |",
            "params:\n  - key: PORT\n    label: 端口\n    type: port\n    default: 80\nports: [\"${PORT}\"]\ncompose: |",
        );
        for hc in [
            "healthcheck:\n  type: http\n  port: \"${PORT}\"\n  path: no-slash\n",
            "healthcheck:\n  type: http\n  port: \"${PORT}\"\n  timeout_secs: 0\n",
            "healthcheck:\n  type: http\n  port: \"${PORT}\"\n  path: \"/a b\"\n",
        ] {
            let yaml = format!("{base}{hc}");
            assert!(Manifest::from_yaml(&yaml).is_err(), "{hc}");
        }
    }

    #[test]
    fn generate_is_password_only() {
        let yaml = minimal("demo").replace(
            "compose: |",
            "params:\n  - key: NAME\n    label: 名称\n    type: text\n    generate: true\ncompose: |",
        );
        assert!(Manifest::from_yaml(&yaml).is_err());
    }

    #[test]
    fn version_major_takes_the_leading_number() {
        assert_eq!(version_major("19"), Some(19));
        assert_eq!(version_major("8.12"), Some(8));
        assert_eq!(version_major("1.12.0"), Some(1));
        assert_eq!(version_major("v1.12.0"), Some(1));
        assert_eq!(version_major("V2.5.13"), Some(2));
        assert_eq!(version_major("19-alpine"), Some(19));
        assert_eq!(version_major(" 8.12-alpine "), Some(8));
        assert_eq!(version_major("0"), None, "0 不是合法主版本");
        assert_eq!(version_major("0.5.0"), None);
        assert_eq!(version_major("latest"), None);
        assert_eq!(version_major("v"), None);
        assert_eq!(version_major(""), None);
    }

    #[test]
    fn version_at_least_compares_dotted_numbers() {
        assert!(version_at_least("0.5.0", "0.5.0"));
        assert!(version_at_least("0.10", "0.9"));
        assert!(version_at_least("1", "0.99.99"));
        assert!(!version_at_least("0.4.9", "0.5"));
        assert!(!version_at_least("abc", "0.1"));
        assert!(version_at_least("0.5", "0.5.0"));
    }
}
