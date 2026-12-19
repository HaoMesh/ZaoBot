//! 类型化的 docker 名字与返回结构。
//!
//! 名字一律先过 newtype 再进 argv：以 `-` 开头的「名字」会被 docker 当成选项
//! （`docker rm --force` 传进去就变成删全部），这是安全项而不是风格项
//! （ADR-015 决策六）。

use crate::error::DockerError;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// newtype 校验失败统一走 `BadOutput`：它表示「这份输入/输出没法交给 docker」。
fn invalid(msg: impl Into<String>) -> DockerError {
    DockerError::BadOutput(msg.into())
}

/// 所有名字共同拒绝的形态：空串、`-` 开头、空白、控制字符、`..`。
fn reject_common(kind: &str, s: &str) -> Result<(), DockerError> {
    if s.is_empty() {
        return Err(invalid(format!("{kind}不能为空")));
    }
    if s.starts_with('-') {
        return Err(invalid(format!(
            "{kind}不能以 - 开头（`{s}` 会被 docker 当成选项）"
        )));
    }
    if s.chars().any(char::is_whitespace) {
        return Err(invalid(format!("{kind}不能包含空白：`{s}`")));
    }
    if s.chars().any(char::is_control) {
        return Err(invalid(format!("{kind}不能包含控制字符")));
    }
    if s.contains("..") {
        return Err(invalid(format!("{kind}不能包含 `..`：`{s}`")));
    }
    Ok(())
}

/// docker 名字的公共规则：`[a-zA-Z0-9][a-zA-Z0-9_.-]*`，长度 1..=255。
/// 首字符必须是字母或数字。
fn check_docker_name(kind: &str, s: &str) -> Result<(), DockerError> {
    reject_common(kind, s)?;
    let bytes = s.as_bytes();
    if bytes.len() > 255 {
        return Err(invalid(format!(
            "{kind}过长（{} 字节，上限 255）",
            bytes.len()
        )));
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(invalid(format!("{kind}首字符必须是字母或数字：`{s}`")));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b'-'))
    {
        return Err(invalid(format!("{kind}含非法字符：`{s}`")));
    }
    Ok(())
}

macro_rules! docker_name {
    ($t:ident) => {
        /// docker 名字：`[a-zA-Z0-9][a-zA-Z0-9_.-]*`，1..=255 字节。
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
        #[serde(transparent)]
        pub struct $t(String);

        impl $t {
            /// 校验并构造。非法输入在解析期拒绝，不传给 docker。
            pub fn parse(s: &str) -> Result<Self, DockerError> {
                check_docker_name("docker 名字", s)?;
                Ok(Self(s.to_string()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $t {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl AsRef<str> for $t {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

docker_name!(ContainerName);
docker_name!(VolumeName);
docker_name!(NetworkName);

/// [a-z0-9][a-z0-9_-]*，≤ 63。compose 的项目名规则更严（只许小写）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct ProjectName(String);

impl ProjectName {
    pub fn parse(s: &str) -> Result<Self, DockerError> {
        reject_common("项目名", s)?;
        if s.len() > 63 {
            return Err(invalid(format!("项目名过长（{} 字节，上限 63）", s.len())));
        }
        let bytes = s.as_bytes();
        if !(bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit()) {
            return Err(invalid(format!("项目名首字符必须是小写字母或数字：`{s}`")));
        }
        if !bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'_' | b'-'))
        {
            return Err(invalid(format!("项目名含非法字符：`{s}`")));
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProjectName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for ProjectName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// name[:tag][@digest]；name 允许 `registry:port/namespace/name`。
/// tag 不含 `:`；digest 是 `sha256:<64 hex>`。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ImageRef(String);

impl ImageRef {
    pub fn parse(s: &str) -> Result<Self, DockerError> {
        reject_common("镜像引用", s)?;

        let (name_tag, _digest) = match s.split_once('@') {
            Some((left, digest)) => {
                if digest.contains('@') {
                    return Err(invalid(format!("镜像引用含多个 @：`{s}`")));
                }
                validate_digest(digest)?;
                (left, Some(digest))
            }
            None => (s, None),
        };

        // tag 只可能出现在最后一个 `/` 之后：registry 的 `host:port` 不能误判成 tag。
        let slash = name_tag.rfind('/');
        let colon = name_tag.rfind(':');
        let (name, tag) = match colon {
            Some(c) if slash.is_none_or(|sl| c > sl) => (&name_tag[..c], Some(&name_tag[c + 1..])),
            _ => (name_tag, None),
        };

        if let Some(tag) = tag {
            validate_tag(tag)?;
        }
        if !valid_image_name(name) {
            return Err(invalid(format!("镜像名不合法：`{name}`")));
        }

        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

fn validate_digest(digest: &str) -> Result<(), DockerError> {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return Err(invalid(format!(
            "digest 必须是 sha256:<64 hex>：`{digest}`"
        )));
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid(format!(
            "digest 必须是 sha256:<64 hex>：`{digest}`"
        )));
    }
    Ok(())
}

fn validate_tag(tag: &str) -> Result<(), DockerError> {
    let bytes = tag.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return Err(invalid(format!("tag 长度不合法：`{tag}`")));
    }
    if !(bytes[0].is_ascii_alphanumeric() || bytes[0] == b'_') {
        return Err(invalid(format!("tag 首字符不合法：`{tag}`")));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b'-'))
    {
        return Err(invalid(format!(
            "tag 含非法字符（tag 不能含 `:`）：`{tag}`"
        )));
    }
    Ok(())
}

fn valid_image_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return false;
    }
    let mut segments = name.split('/');
    let Some(first) = segments.next() else {
        return false;
    };
    // 第一段可以是 `registry:port`；其余段不许再出现 `:`。
    match first.split_once(':') {
        Some((host, port)) => {
            if !valid_image_segment(host)
                || port.is_empty()
                || port.len() > 5
                || !port.bytes().all(|b| b.is_ascii_digit())
            {
                return false;
            }
        }
        None => {
            if !valid_image_segment(first) {
                return false;
            }
        }
    }
    segments.all(valid_image_segment)
}

fn valid_image_segment(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    !bytes.is_empty()
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_' | b'.' | b'-'))
}

/// 镜像删除也接受 id：`sha256:<64 hex>` 或 12 位以上的十六进制短 id。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ImageId(String);

impl ImageId {
    pub fn parse(s: &str) -> Result<Self, DockerError> {
        reject_common("镜像 ID", s)?;
        let (body, exact) = match s.strip_prefix("sha256:") {
            Some(body) => (body, true),
            None => (s, false),
        };
        let len_ok = if exact {
            body.len() == 64
        } else {
            (12..=64).contains(&body.len())
        };
        if !len_ok || !body.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid(format!(
                "镜像 ID 必须是 sha256:<64 hex> 或 12 位以上的十六进制：`{s}`"
            )));
        }
        Ok(Self(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ImageId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

// ── 返回结构 ─────────────────────────────────────────────────────────────

/// `docker ps` 的一行。字段名按面板输出用 snake_case。
#[derive(Debug, Clone, Serialize)]
pub struct Container {
    /// docker 可能给 `a,b`，这里只保留第一个。
    pub name: String,
    pub image: String,
    /// running / exited / paused / restarting / created / dead；缺键时为空串。
    pub state: String,
    /// 展示句，例如 `Up 3 hours`。
    pub status_text: String,
    /// 端口映射的展示句原样保留，不在这一层解析。
    pub ports: String,
    /// `{{.CreatedAt}}` 的文本原样保留。
    pub created_at_text: String,
    pub labels: HashMap<String, String>,
    pub compose_project: Option<String>,
    pub compose_service: Option<String>,
    pub compose_working_dir: Option<String>,
    /// `com.docker.compose.project.config_files` 标签的原文。
    /// Compose 2.x 会写成逗号分隔的路径列表（多 `-f` 时）；
    /// 这里保留第一个路径原文，数量见 [`Self::compose_config_files_count`]。
    pub compose_config_files: Option<String>,
    /// config_files 标签里的路径数量：0=标签缺失，1=单文件，>1=多文件。
    /// 多文件是合并语义，只拿第一个去 up/down 会丢覆盖文件，因此项目
    /// 会被标记为不可操作。
    pub compose_config_files_count: usize,
}

/// 一个挂载点。
#[derive(Debug, Clone, Serialize)]
pub struct MountInfo {
    /// bind / volume / tmpfs
    #[serde(rename = "type")]
    pub kind: String,
    pub source: String,
    pub destination: String,
    pub read_only: bool,
}

/// 一条端口映射。`container_port` 保留 inspect 的 `80/tcp` 形态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PortBinding {
    pub container_port: String,
    pub host_ip: Option<String>,
    pub host_port: Option<String>,
}

/// `docker inspect <name>` 里面板用得上的子树。
///
/// **没有环境变量的值**：`Config.Env` 可能含数据库口令、API Key，只给数量。
#[derive(Debug, Clone, Serialize)]
pub struct ContainerDetail {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub started_at: Option<String>,
    pub restart_count: u64,
    pub exit_code: Option<i64>,
    /// `State.Health.Status`
    pub health: Option<String>,
    pub mounts: Vec<MountInfo>,
    pub env_count: usize,
    pub command: Vec<String>,
    pub ports: Vec<PortBinding>,
}

/// `docker stats --no-stream` 的一行，能解析的字段结构化，不能的留原文。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ContainerStats {
    pub cpu_percent: Option<f64>,
    pub mem_usage_bytes: Option<u64>,
    pub mem_limit_bytes: Option<u64>,
    pub mem_percent: Option<f64>,
    pub net_input_bytes: Option<u64>,
    pub net_output_bytes: Option<u64>,
    pub block_read_bytes: Option<u64>,
    pub block_write_bytes: Option<u64>,
    pub pids: Option<u64>,
    /// 解析失败的字段，键是 docker 的字段名（如 `MemUsage`），值是原文。
    pub raw: HashMap<String, String>,
}

/// `docker image ls --format '{{json .}}'` 的一行。
#[derive(Debug, Clone, Serialize)]
pub struct Image {
    pub id: String,
    pub repository: String,
    pub tag: String,
    pub digest: Option<String>,
    pub created_at: Option<String>,
    pub created_since: Option<String>,
    pub size_bytes: Option<u64>,
    pub size_text: String,
}

/// `docker volume ls --format '{{json .}}'` 的一行。
#[derive(Debug, Clone, Serialize)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub mountpoint: Option<String>,
    pub scope: Option<String>,
    pub created_at: Option<String>,
    pub labels: HashMap<String, String>,
}

/// `docker network ls --format '{{json .}}'` 的一行。
#[derive(Debug, Clone, Serialize)]
pub struct Network {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub scope: Option<String>,
    pub ipv6: bool,
    pub internal: bool,
    pub created_at: Option<String>,
    pub labels: HashMap<String, String>,
}

/// 容器对命名卷与网络的占用关系。
///
/// 来自 `docker ps -a --format '{{.Names}}\t{{.Mounts}}\t{{.Networks}}'`
/// 的纯解析结果：键是卷 / 网络名，值是使用它的容器名（已排序去重）。
/// **是否真的有这个卷/网络不由这里判断**——调用方按 `volume ls` /
/// `network ls` 的清单过滤。bind 挂载是宿主路径，不会匹配到卷名。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResourceUsage {
    pub volumes: BTreeMap<String, Vec<String>>,
    pub networks: BTreeMap<String, Vec<String>>,
}

/// `docker system df --format '{{json .}}'` 的一行（Images / Containers /
/// Local Volumes / Build Cache 之一）。
#[derive(Debug, Clone, Serialize)]
pub struct DfEntry {
    /// docker 的 `Type`，例如 `Images`、`Local Volumes`。
    pub kind: String,
    pub total_count: u64,
    pub active: Option<u64>,
    pub size_text: String,
    pub size_bytes: Option<u64>,
    /// `1.2GB (40%)` 的原文。
    pub reclaimable_text: String,
    /// 原文第一个尺寸 token 解析出的字节数；`(40%)` 部分不参与。
    pub reclaimable_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DfReport {
    pub entries: Vec<DfEntry>,
}

/// 一个容器的日志配置，来自
/// `docker inspect --format '{{.HostConfig.LogConfig.Type}}\t{{.LogPath}}'`。
///
/// `driver` 是日志驱动（`json-file`、`local`、`journald` …）；`path` 只有
/// 文件驱动才会给出。`<no value>` 与空串都归一成 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerLogInfo {
    pub driver: String,
    pub path: Option<String>,
}

/// `docker info --format '{{json .}}'` 里面板只读展示的几项（B-03）。
///
/// 缺键一律空串：不同 docker 版本/驱动（例如 rootless）不一定给全。
/// **不包含**任何凭据、socket 路径或环境变量。
#[derive(Debug, Clone, Default, Serialize)]
pub struct DaemonInfo {
    pub version: String,
    pub storage_driver: String,
    pub logging_driver: String,
    pub cgroup_driver: String,
}

/// 从容器标签反推的 compose 项目（只读）。
#[derive(Debug, Clone, Serialize)]
pub struct ComposeProject {
    pub name: ProjectName,
    /// compose_service，去重并排序。
    pub services: Vec<String>,
    pub container_count: usize,
    pub running_count: usize,
    pub working_dir: Option<String>,
    /// 项目的 compose 配置路径。首选容器标签
    /// `com.docker.compose.project.config_files`（单文件时原样使用，
    /// 相对路径按 working_dir 解析）；标签缺失时回退
    /// `<working_dir>/compose.yaml`。两者都没有、或标签是多文件时 None
    /// （多文件是合并语义，面板不操作，见 [`Self::multiple_config_files`]）。
    /// 前端不许自己拼这个路径——拼法只有这一处。
    pub file: Option<String>,
    /// 配置文件是否是普通文件（`symlink_metadata` 的 `is_file()`；软链返回 false）。
    /// `None` = 未检查（纯解析层/旧接口），不能当成「文件缺失」。
    /// 只有路由层做一次 stat 填充，解析层不碰磁盘。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_exists: Option<bool>,
    /// 配置文件条目本身是否是软链（engine 的宿主模式拒绝叶子软链）。
    /// `None` = 未检查（纯解析层/旧接口），不能当成「不是软链」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_is_symlink: Option<bool>,
    /// config_files 标签声明了多个 `-f`。Compose 对它们是合并语义，只拿
    /// 第一个去执行会改变项目行为，所以面板把整个项目标为不可操作。
    pub multiple_config_files: bool,
    /// working_dir 是否在 data_dir/compose 下（ADR-015 决策三）。
    pub managed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_name_accepts_legal_names() {
        for s in [
            "web",
            "a",
            "web-nginx-1",
            "A_b.c",
            "0start",
            "x".repeat(255).as_str(),
        ] {
            assert!(ContainerName::parse(s).is_ok(), "应当接受：{s}");
        }
        assert_eq!(ContainerName::parse("web-1").unwrap().as_str(), "web-1");
    }

    #[test]
    fn container_name_rejects_option_like_names() {
        for s in ["-f", "--all", "-", "--privileged"] {
            assert!(ContainerName::parse(s).is_err(), "应当拒绝：{s}");
        }
    }

    #[test]
    fn names_reject_empty_whitespace_and_control() {
        for s in ["", "foo bar", "a b", " a", "a\tb", "a\nb"] {
            assert!(ContainerName::parse(s).is_err(), "应当拒绝名字：{s:?}");
            assert!(VolumeName::parse(s).is_err(), "应当拒绝卷名：{s:?}");
            assert!(NetworkName::parse(s).is_err(), "应当拒绝网络名：{s:?}");
        }
    }

    #[test]
    fn names_reject_dotdot_and_overlong() {
        for s in ["a/../../b", "app..db", ".."] {
            assert!(ContainerName::parse(s).is_err(), "应当拒绝：{s}");
        }
        assert!(ContainerName::parse(&"x".repeat(256)).is_err());
        assert!(VolumeName::parse(&"v".repeat(300)).is_err());
    }

    #[test]
    fn names_reject_non_ascii() {
        assert!(ContainerName::parse("中文名").is_err());
        assert!(NetworkName::parse("naïve").is_err());
    }

    #[test]
    fn project_name_follows_compose_rules() {
        for s in [
            "web",
            "my_stack",
            "stack-1",
            "0app",
            "p".repeat(63).as_str(),
        ] {
            assert!(ProjectName::parse(s).is_ok(), "应当接受：{s}");
        }
        for s in [
            "Web",
            "WEB",
            "a b",
            "-web",
            "a.b",
            "",
            "p".repeat(64).as_str(),
        ] {
            assert!(ProjectName::parse(s).is_err(), "应当拒绝：{s:?}");
        }
    }

    #[test]
    fn image_ref_accepts_tag_registry_and_digest() {
        for s in [
            "alpine",
            "nginx:1.25",
            "ghcr.io/owner/app:latest",
            "registry:5000/ns/app:v1",
            "nginx@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "registry:5000/ns/app:v1@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert!(ImageRef::parse(s).is_ok(), "应当接受：{s}");
        }
    }

    #[test]
    fn image_ref_rejects_bad_tag_and_digest() {
        for s in [
            "nginx:",
            "nginx:bad:tag",
            "nginx@sha256:short",
            "nginx@md5:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "/nginx",
            "nginx//app",
            "nginx:bad tag",
        ] {
            assert!(ImageRef::parse(s).is_err(), "应当拒绝：{s}");
        }
        let short_digest = format!("nginx@sha256:{}", "a".repeat(63));
        assert!(ImageRef::parse(&short_digest).is_err());
    }

    #[test]
    fn image_id_accepts_sha256_and_short_ids() {
        let full = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(ImageId::parse(full).is_ok());
        assert!(ImageId::parse("0123456789ab").is_ok());
        assert!(ImageId::parse(&"a".repeat(64)).is_ok());
    }

    #[test]
    fn image_id_rejects_short_or_non_hex() {
        for s in ["abc", "0123456789a", "zzzzzzzzzzzz", "sha256:abc", ""] {
            assert!(ImageId::parse(s).is_err(), "应当拒绝：{s}");
        }
    }
}
