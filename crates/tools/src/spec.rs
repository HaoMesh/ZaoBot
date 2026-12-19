//! 工具参数定义与 schema 生成。
//!
//! 每个工具一个 args struct，**schema 由 schemars 从这份 struct 生成**，
//! 手写 JSON 只出现在 newtype 的 `JsonSchema` 实现里。改字段名不可能忘记
//! 改 schema——它们本来就是同一处。

use crate::types::{AbsPath, Limit, Lines, LogPath, UnitName};
use schemars::{JsonSchema, SchemaGenerator};
use serde::Deserialize;
use std::borrow::Cow;

/// 工具定义。刻意不用 `zaobot_llm::ToolDef`：
/// 工具层是领域层，不该依赖协议层。转换放在 agent crate 里做。
///
/// 名字与描述用 `Cow`：内置工具仍是零拷贝的 `Borrowed`，外部连接器
/// （MCP）的动态工具用 `Owned` 填运行时生成的规格。
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: Cow<'static, str>,
    pub description: Cow<'static, str>,
    pub schema: serde_json::Value,
    /// 多个只读工具可并行执行；任何写操作 / 未知外部工具必须为 false。
    pub parallel_safe: bool,
}

/// 工具名与描述的单一事实来源。注册表与前端 `/api/bot/tools` 都读这里。
pub const READ_ONLY_NOTICE: &str =
    "当前面板处于只读档（M2）：所有工具只读，没有任何修改系统状态的路径。";

fn spec<T: JsonSchema>(name: &'static str, description: &'static str) -> ToolSpec {
    // 直接取内联 schema：避免 schema_for! 产出 `$ref` 包裹，
    // 多数模型对纯内联 object 的遵循度明显更好。
    let mut generator = SchemaGenerator::default();
    let schema = T::json_schema(&mut generator);
    ToolSpec {
        name: Cow::Borrowed(name),
        description: Cow::Borrowed(description),
        schema: serde_json::to_value(schema).unwrap_or(serde_json::Value::Null),
        parallel_safe: true,
    }
}

pub fn all() -> Vec<ToolSpec> {
    vec![
        spec::<SystemOverviewArgs>(
            "system_overview",
            "读取主机概况：主机名、发行版、内核、运行时长、CPU 核数与使用率、内存与交换、负载、各挂载点磁盘用量。做任何诊断先看这个。",
        ),
        spec::<ProcessListArgs>(
            "process_list",
            "列出进程，可按 CPU、内存、PID、名称排序，可选按名称子串过滤。用于定位占满 CPU 或内存的进程。CPU 使用率是两次采样的差值，单次调用即可拿到有效值。",
        ),
        spec::<ServiceStatusArgs>(
            "service_status",
            "查询单个 systemd 单元的详细状态：LoadState、ActiveState、SubState、UnitFileState、MainPID、退出码。用于确认某个服务是否在跑、是否被 mask、上次退出是否异常。",
        ),
        spec::<ServiceListArgs>(
            "service_list",
            "列出 systemd 服务单元，可按运行中/失败过滤。用于扫出哪些服务挂了。",
        ),
        spec::<DockerPsArgs>(
            "docker_ps",
            "列出 docker 容器（默认只看运行中，all=true 看全部），返回容器 ID、镜像、状态、端口、名称。机器没装 docker 时返回 unavailable。",
        ),
        spec::<LogReadArgs>(
            "log_read",
            "读取日志尾部。source=journal：读 systemd 日志，可指定 unit 与时间窗（since，如 30m、2h、today）；source=file：读白名单目录（/var/log /var/lib /srv /opt）下的日志文件。",
        ),
        spec::<DiskUsageArgs>(
            "disk_usage",
            "查看各挂载点磁盘用量（总量、可用、使用率、文件系统）。给 path 时只返回该路径所在的那个挂载点——排查「哪个分区满了」用这个。",
        ),
    ]
}

// ---------------- 各工具参数 ----------------

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SystemOverviewArgs {}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SortBy {
    #[default]
    Cpu,
    Mem,
    Pid,
    Name,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessListArgs {
    /// 排序字段
    #[serde(default)]
    pub sort: SortBy,
    /// 返回条数
    #[serde(default)]
    pub limit: Limit,
    /// 只保留名称含该子串的进程（大小写不敏感）
    #[serde(default)]
    pub name_contains: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceStatusArgs {
    /// systemd 单元名，如 nginx、mysql.service
    pub unit: UnitName,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ServiceState {
    /// 只看运行中
    Running,
    /// 只看失败
    Failed,
    /// 全部（含未启动、已退出）
    #[default]
    All,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServiceListArgs {
    /// 状态过滤
    #[serde(default)]
    pub state: ServiceState,
    /// 返回条数
    #[serde(default)]
    pub limit: Limit,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DockerPsArgs {
    /// true 时包含已停止的容器
    #[serde(default)]
    pub all: bool,
    /// 返回条数
    #[serde(default)]
    pub limit: Limit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LogSource {
    /// systemd journal
    Journal,
    /// 磁盘上的日志文件
    File,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LogReadArgs {
    /// journal 或 file
    pub source: LogSource,
    /// source=journal 时的单元名；不填读全系统
    #[serde(default)]
    pub unit: Option<UnitName>,
    /// source=file 时的日志绝对路径
    #[serde(default)]
    pub path: Option<LogPath>,
    /// 读取最后多少行
    #[serde(default)]
    pub lines: Lines,
    /// journal 时间窗，如 30m、2h、today、2026-11-18 10:00
    #[serde(default)]
    pub since: Option<String>,
}

impl LogReadArgs {
    /// 跨字段校验。单字段约束已在反序列化时完成；
    /// 这里补「source 与 unit/path 的搭配」，同样在执行任何 IO 之前。
    pub fn validate(&self) -> Result<(), String> {
        match self.source {
            LogSource::Journal => {
                if self.path.is_some() {
                    return Err("source=journal 时不接受 path 参数".into());
                }
            }
            LogSource::File => {
                if self.path.is_none() {
                    return Err("source=file 时必须提供 path".into());
                }
                if self.unit.is_some() {
                    return Err("source=file 时不接受 unit 参数".into());
                }
            }
        }
        if let Some(s) = &self.since {
            validate_since(s)?;
        }
        Ok(())
    }
}

/// `since` 会作为 argv 传给 journalctl，不经 shell，但仍限制字符集：
/// 万一将来有人把它拼进别的上下文，也不会变成第二个参数。
pub fn validate_since(s: &str) -> Result<(), String> {
    if s.is_empty() || s.len() > 32 {
        return Err("since 长度需在 1-32 字符".into());
    }
    for c in s.chars() {
        let ok = c.is_ascii_alphanumeric()
            || matches!(
                c,
                '-' | ':' | ' ' | '+' | 'T' | '.' | '/' | 'h' | 'm' | 's' | 'd' | 'w'
            );
        if !ok {
            return Err(format!("since 含非法字符 `{c}`"));
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskUsageArgs {
    /// 只看该路径所在的挂载点
    #[serde(default)]
    pub path: Option<AbsPath>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(name: &str) -> ToolSpec {
        all()
            .into_iter()
            .find(|s| s.name.as_ref() == name)
            .expect("工具不存在")
    }

    #[test]
    fn every_tool_has_description_and_object_schema() {
        for s in all() {
            assert!(
                s.description.len() > 20,
                "{} 的描述太短，模型会乱猜",
                s.name
            );
            assert_eq!(
                s.schema["type"], "object",
                "{} 的 schema 不是 object",
                s.name
            );
            // 空参数工具（system_overview）没有 properties 字段，这是合法的
            let props = &s.schema["properties"];
            assert!(
                props.is_object() || props.is_null(),
                "{} 的 properties 形状异常：{props}",
                s.name
            );
            assert_eq!(
                s.schema["additionalProperties"], false,
                "{} 必须拒绝未知字段",
                s.name
            );
        }
    }

    #[test]
    fn tool_names_are_unique_and_snake_case() {
        let specs = all();
        let mut names: Vec<&str> = specs.iter().map(|s| s.name.as_ref()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), specs.len(), "工具名重复");
        for n in names {
            assert!(
                n.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{n} 不是 snake_case"
            );
        }
    }

    #[test]
    fn required_fields_are_declared() {
        let s = find("service_status");
        let req = s.schema["required"].as_array().expect("缺 required");
        assert!(req.iter().any(|v| v.as_str() == Some("unit")));

        let logs = find("log_read");
        let req = logs.schema["required"].as_array().expect("缺 required");
        assert!(req.iter().any(|v| v.as_str() == Some("source")));
    }

    #[test]
    fn schema_carries_patterns_for_constrained_types() {
        let s = find("service_status");
        let unit = &s.schema["properties"]["unit"];
        assert_eq!(unit["type"], "string");
        assert!(unit["pattern"].as_str().unwrap().contains("A-Za-z0-9"));
    }

    fn log_base() -> LogReadArgs {
        LogReadArgs {
            source: LogSource::Journal,
            unit: None,
            path: None,
            lines: Lines::default(),
            since: None,
        }
    }

    #[test]
    fn log_args_cross_field_rules() {
        assert!(log_base().validate().is_ok());

        let with_path = LogReadArgs {
            path: Some(LogPath::new("/var/log/syslog").unwrap()),
            ..log_base()
        };
        assert!(with_path.validate().is_err(), "journal 不该接受 path");

        let file_without_path = LogReadArgs {
            source: LogSource::File,
            ..log_base()
        };
        assert!(file_without_path.validate().is_err(), "file 必须给 path");

        let file_ok = LogReadArgs {
            source: LogSource::File,
            path: Some(LogPath::new("/var/log/syslog").unwrap()),
            ..log_base()
        };
        assert!(file_ok.validate().is_ok());
    }

    #[test]
    fn since_rejects_shell_metacharacters() {
        assert!(validate_since("30m").is_ok());
        assert!(validate_since("2026-11-18 10:00").is_ok());
        assert!(validate_since("today").is_ok());
        assert!(validate_since("1h; id").is_err());
        assert!(validate_since("$(id)").is_err());
        assert!(validate_since("").is_err());
        assert!(validate_since(&"9".repeat(40)).is_err());
    }
}
