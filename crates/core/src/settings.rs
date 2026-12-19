//! 类型化的设置。
//!
//! 设置项是**代码里的一张表**（[`DEFS`]），不是数据库里随便一行。库里只存
//! 「用户改过的值」：值等于缺省时那一行会被删掉，将来改缺省值时没用过设置的人
//! 自然跟着走。
//!
//! 读走内存，写穿透到库。`get_*` 只接受表里有的键——传错键名是程序员的错误，
//! 应该在测试里就炸掉，而不是运行期静默返回缺省值。
//!
//! 库里的值不合法（手工改过库、或者范围收窄后的旧值）不是启动失败的理由：
//! 回落到缺省值并 `warn!` 一次。

use crate::db::Db;
use crate::error::{CoreError, Result};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, RwLock};

/// 一个设置项的类型与边界。**边界就是护栏**：界面上改不出更危险的值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Int { min: i64, max: i64 },
    Bool,
    Text { max_len: usize },
    Choice(&'static [&'static str]),
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Int { .. } => "int",
            Kind::Bool => "bool",
            Kind::Text { .. } => "text",
            Kind::Choice(_) => "choice",
        }
    }
}

/// 一项设置的定义。
#[derive(Debug)]
pub struct Def {
    pub key: &'static str,
    pub kind: Kind,
    pub default: &'static str,
    /// 界面分组
    pub section: &'static str,
    pub label: &'static str,
    /// 写给用户看的说明
    pub help: &'static str,
    /// "天"、"步"、""，界面显示用
    pub unit: &'static str,
}

/// 总览页的快捷入口。值是 JSON 数组，每项 `{path,label}`。
///
/// 这是一个「结构化设置」但复用了文本类型：设置表本身只认识标量，真正的
/// 数组校验在 `routes_overview` 里（必须登录、且要能指出第几条不合法）。
/// `/api/settings` 仍能读到它，因此库里被手工改坏时总览页要能回落到默认值。
pub const OVERVIEW_SHORTCUTS_KEY: &str = "overview.shortcuts";

/// 默认四个：Agent、容器、网站、监控。
pub const OVERVIEW_SHORTCUTS_DEFAULT: &str = r#"[{"path":"/bot","label":"Bot"},{"path":"/containers","label":"容器"},{"path":"/sites","label":"网站"},{"path":"/metrics","label":"监控"}]"#;

/// 会话空闲超时（小时）。`0` 表示关闭空闲超时；绝对 7 天 TTL 不受影响。
/// 会话鉴权读取这个键，缺省 12 小时，允许 0–168。
pub const SESSION_IDLE_HOURS_KEY: &str = "session.idle_hours";
pub const SESSION_IDLE_DEFAULT_HOURS: i64 = 12;
pub const SESSION_IDLE_MAX_HOURS: i64 = 168;

/// 第一批设置项。顺序就是界面的渲染顺序。
pub const DEFS: &[Def] = &[
    Def {
        key: "agent.max_steps",
        kind: Kind::Int { min: 3, max: 20 },
        default: "6",
        section: "Bot",
        label: "最多步数",
        help: "一次提问最多调用几轮工具。调大能处理更复杂的排查，也更费 token",
        unit: "步",
    },
    Def {
        key: "agent.max_tool_result_chars",
        kind: Kind::Int {
            min: 2000,
            max: 32000,
        },
        default: "8000",
        section: "Bot",
        label: "工具结果上限",
        help: "单次工具结果交给模型的最大长度，超出部分截断",
        unit: "字符",
    },
    Def {
        key: "agent.max_history_messages",
        kind: Kind::Int { min: 10, max: 100 },
        default: "40",
        section: "Bot",
        label: "历史消息条数",
        help: "每次请求带多少条历史消息",
        unit: "条",
    },
    Def {
        key: "agent.provider_fallback",
        kind: Kind::Bool,
        default: "true",
        section: "Bot",
        label: "模型 fallback",
        help: "主模型遇到可重试错误并重试耗尽后，按模型列表顺序尝试其他 provider；只对网络、429、5xx 生效",
        unit: "",
    },
    Def {
        key: "agent.retention_days",
        kind: Kind::Int { min: 7, max: 3650 },
        default: "90",
        section: "Bot",
        label: "保留天数",
        help: "Agent 对话记录保留天数。删除后不可恢复",
        unit: "天",
    },
    Def {
        key: "metrics.retention_days",
        kind: Kind::Int { min: 1, max: 90 },
        default: "7",
        section: "监控",
        label: "保留天数",
        help: "监控数据保留天数。30 秒一个点，每天约 290 KB",
        unit: "天",
    },
    Def {
        key: "audit.retention_days",
        kind: Kind::Int { min: 30, max: 3650 },
        default: "365",
        section: "审计",
        label: "保留天数",
        help: "审计日志保留天数。到期的记录会被删除，无法恢复",
        unit: "天",
    },
    Def {
        key: "runs.retention_days",
        kind: Kind::Int { min: 7, max: 3650 },
        default: "180",
        section: "执行记录",
        label: "保留天数",
        help: "剧本执行记录与报告保留天数",
        unit: "天",
    },
    Def {
        key: "access.allow_cidrs",
        kind: Kind::Text { max_len: 2048 },
        default: "",
        section: "访问",
        label: "允许的网段",
        help: "只允许这些网段访问面板，逗号分隔，例如 `192.168.0.0/16, 10.0.0.0/8`。留空表示不限制",
        unit: "",
    },
    Def {
        key: SESSION_IDLE_HOURS_KEY,
        kind: Kind::Int {
            min: 0,
            max: SESSION_IDLE_MAX_HOURS,
        },
        default: "12",
        section: "访问",
        label: "会话空闲超时",
        help: "超过这段时间没有操作会自动退出；0 表示关闭空闲超时。绝对上限仍是 7 天",
        unit: "小时",
    },
    Def {
        key: OVERVIEW_SHORTCUTS_KEY,
        kind: Kind::Text { max_len: 4096 },
        default: OVERVIEW_SHORTCUTS_DEFAULT,
        section: "总览",
        label: "快捷入口",
        help: "JSON 数组，最多 12 项，每项 {path,label}；path 必须是现有页面。请通过总览页编辑",
        unit: "",
    },
];

/// 额外校验：上层（server）把「这个值还必须能被某个解析器接受」的规则挂到
/// 对应的键上。core 不认识 CIDR 之类的具体类型，反过来也不该认识。
/// 返回归一化后的值；错误文本给人看，外层会补上键名。
pub type ValueValidator = fn(&str) -> std::result::Result<String, String>;

/// 给接口用的一项。
#[derive(Debug, Clone)]
pub struct Entry {
    pub def: &'static Def,
    pub value: String,
    pub is_default: bool,
}

fn find_def(key: &str) -> Option<&'static Def> {
    DEFS.iter().find(|d| d.key == key)
}

fn must_def(key: &str) -> &'static Def {
    find_def(key).unwrap_or_else(|| panic!("未知的设置项：{key}（没有出现在 DEFS 里）"))
}

/// 校验并归一化一个值。返回可以直接入库的字符串。
fn validate(def: &Def, raw: &str) -> Result<String> {
    match def.kind {
        Kind::Int { min, max } => {
            let text = raw.trim();
            let n: i64 = text.parse().map_err(|_| {
                CoreError::Invalid(format!("`{}` 必须是整数，收到 `{}`", def.key, raw))
            })?;
            if n < min || n > max {
                return Err(CoreError::Invalid(format!(
                    "`{}` 要在 {min} 到 {max} 之间，收到 {n}",
                    def.key
                )));
            }
            Ok(n.to_string())
        }
        Kind::Bool => {
            let text = raw.trim();
            match text {
                "true" | "false" => Ok(text.to_string()),
                _ => Err(CoreError::Invalid(format!(
                    "`{}` 只能是 true 或 false，收到 `{}`",
                    def.key, raw
                ))),
            }
        }
        Kind::Text { max_len } => {
            let len = raw.chars().count();
            if len > max_len {
                return Err(CoreError::Invalid(format!(
                    "`{}` 最多 {max_len} 个字符，收到 {len} 个",
                    def.key
                )));
            }
            Ok(raw.to_string())
        }
        Kind::Choice(options) => {
            let text = raw.trim();
            if options.contains(&text) {
                Ok(text.to_string())
            } else {
                Err(CoreError::Invalid(format!(
                    "`{}` 只能是 {}，收到 `{}`",
                    def.key,
                    options.join(" / "),
                    raw
                )))
            }
        }
    }
}

/// 先走类型自己的边界，再走上层注册的额外校验。类型边界先跑有两个原因：
/// 长度上限不该因为解析器接受长串而被绕过；错误信息也更容易指向问题。
fn validate_with(
    def: &Def,
    raw: &str,
    validators: &HashMap<&'static str, ValueValidator>,
) -> Result<String> {
    let value = validate(def, raw)?;
    match validators.get(def.key) {
        Some(check) => check(&value).map_err(|e| CoreError::Invalid(format!("`{}` {e}", def.key))),
        None => Ok(value),
    }
}

/// 进程内的设置视图。读走内存，写穿透到库。
#[derive(Clone)]
pub struct Settings {
    values: Arc<RwLock<HashMap<String, String>>>,
    db: Db,
    /// 由上层注册的额外校验。键必须出现在 [`DEFS`] 里；没注册的键只走类型边界。
    validators: Arc<HashMap<&'static str, ValueValidator>>,
}

impl Settings {
    /// 启动时读一次库。不合法的行被忽略（回落缺省值），不阻止启动。
    pub fn load(db: Db) -> Result<Self> {
        Self::load_with(db, HashMap::new())
    }

    /// 带额外校验的启动读取。上层（server）用它在加载时就把 CIDR 之类的
    /// 语义校验挂上：库里手工改坏的值同样回落到缺省值并 `warn!`。
    pub fn load_with(db: Db, validators: HashMap<&'static str, ValueValidator>) -> Result<Self> {
        let mut map = HashMap::new();
        for def in DEFS {
            if let Some(raw) = db.get_setting(def.key)? {
                match validate_with(def, &raw, &validators) {
                    Ok(value) => {
                        map.insert(def.key.to_string(), value);
                    }
                    Err(e) => {
                        tracing::warn!(
                            key = def.key,
                            value = %raw,
                            error = %e,
                            "库里的设置值不合法，使用缺省值"
                        );
                    }
                }
            }
        }
        Ok(Self {
            values: Arc::new(RwLock::new(map)),
            db,
            validators: Arc::new(validators),
        })
    }

    fn read(&self, key: &str) -> Option<String> {
        let map = self.values.read().unwrap_or_else(|e| e.into_inner());
        map.get(key).cloned()
    }

    /// 库里没有或不合法 → 缺省值。未知键 panic（见模块注释）。
    pub fn get_int(&self, key: &str) -> i64 {
        let def = must_def(key);
        let default = def
            .default
            .parse()
            .unwrap_or_else(|_| panic!("`{key}` 的缺省值不是整数"));
        match (def.kind, self.read(key)) {
            (Kind::Int { min, max }, Some(raw)) => raw
                .parse::<i64>()
                .ok()
                .filter(|n| *n >= min && *n <= max)
                .unwrap_or(default),
            _ => default,
        }
    }

    pub fn get_bool(&self, key: &str) -> bool {
        let def = must_def(key);
        let default = def.default == "true";
        match self.read(key).as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => default,
        }
    }

    pub fn get_text(&self, key: &str) -> String {
        let def = must_def(key);
        self.read(key).unwrap_or_else(|| def.default.to_string())
    }

    /// 全部设置项的当前值，顺序与 [`DEFS`] 一致。
    pub fn snapshot(&self) -> Vec<Entry> {
        let map = self.values.read().unwrap_or_else(|e| e.into_inner());
        DEFS.iter()
            .map(|def| match map.get(def.key) {
                Some(value) => Entry {
                    def,
                    value: value.clone(),
                    is_default: false,
                },
                None => Entry {
                    def,
                    value: def.default.to_string(),
                    is_default: true,
                },
            })
            .collect()
    }

    /// 全有或全无：先校验全部，任何一项不合法整体拒绝；全部合法才在一个事务里写库。
    /// 返回真正变了的键。
    pub fn update(&self, values: &BTreeMap<String, String>) -> Result<Vec<String>> {
        let mut validated: Vec<(&'static Def, String)> = Vec::with_capacity(values.len());
        for (key, raw) in values {
            let def = find_def(key)
                .ok_or_else(|| CoreError::Invalid(format!("未知的设置项：`{key}`")))?;
            validated.push((def, validate_with(def, raw, &self.validators)?));
        }

        let current = self
            .values
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        let mut changed = Vec::new();
        let mut upserts: Vec<(&str, &str)> = Vec::new();
        let mut deletes: Vec<&str> = Vec::new();
        let mut next = current.clone();

        for (def, value) in &validated {
            let old = current.get(def.key).cloned();
            let effective_old = old.clone().unwrap_or_else(|| def.default.to_string());
            if *value == def.default {
                // 与缺省相同就不存：将来改缺省值时，没动过的人跟着走。
                if old.is_some() {
                    deletes.push(def.key);
                }
                next.remove(def.key);
            } else {
                if old.as_deref() != Some(value.as_str()) {
                    upserts.push((def.key, value.as_str()));
                }
                next.insert(def.key.to_string(), value.clone());
            }
            if *value != effective_old {
                changed.push(def.key.to_string());
            }
        }

        if !upserts.is_empty() || !deletes.is_empty() {
            self.db.set_settings_batch(&upserts, &deletes)?;
        }

        let mut map = self.values.write().unwrap_or_else(|e| e.into_inner());
        *map = next;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Db {
        Db::open_memory().unwrap()
    }

    fn settings() -> (Settings, Db) {
        let db = db();
        let s = Settings::load(db.clone()).unwrap();
        (s, db)
    }

    #[test]
    fn defs_keys_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for def in DEFS {
            assert!(seen.insert(def.key), "重复的键：{}", def.key);
        }
    }

    #[test]
    fn every_default_passes_its_own_validation() {
        for def in DEFS {
            let value = validate(def, def.default)
                .unwrap_or_else(|e| panic!("{} 的缺省值不合法：{e}", def.key));
            assert_eq!(value, def.default, "{} 的缺省值应原样通过", def.key);
        }
    }

    #[test]
    fn every_key_is_readable_by_its_kind() {
        let (s, _) = settings();
        // 任何一项传错类型都不该 panic；这里只证明每个键都能被对应的 get_* 读到。
        for def in DEFS {
            match def.kind {
                Kind::Int { .. } => {
                    s.get_int(def.key);
                }
                Kind::Bool => {
                    s.get_bool(def.key);
                }
                Kind::Text { .. } | Kind::Choice(_) => {
                    s.get_text(def.key);
                }
            }
        }
    }

    #[test]
    fn empty_store_returns_defaults() {
        let (s, _) = settings();
        for entry in s.snapshot() {
            assert_eq!(entry.value, entry.def.default);
            assert!(entry.is_default, "{} 应标记为缺省", entry.def.key);
        }
        assert_eq!(s.get_int("agent.max_steps"), 6);
    }

    #[test]
    fn update_persists_and_reloads() {
        let (s, db) = settings();
        let changed = s
            .update(&BTreeMap::from([(
                "agent.max_steps".to_string(),
                "10".to_string(),
            )]))
            .unwrap();
        assert_eq!(changed, vec!["agent.max_steps"]);
        assert_eq!(s.get_int("agent.max_steps"), 10);
        assert_eq!(
            db.get_setting("agent.max_steps").unwrap().as_deref(),
            Some("10")
        );

        let reloaded = Settings::load(db).unwrap();
        assert_eq!(reloaded.get_int("agent.max_steps"), 10);
    }

    #[test]
    fn update_is_all_or_nothing() {
        let (s, db) = settings();
        let err = s
            .update(&BTreeMap::from([
                ("agent.max_steps".to_string(), "10".to_string()),
                ("metrics.retention_days".to_string(), "999".to_string()),
            ]))
            .unwrap_err();
        assert!(err.to_string().contains("metrics.retention_days"));
        // 合法的那一项也不能落库
        assert!(db.get_setting("agent.max_steps").unwrap().is_none());
        assert_eq!(s.get_int("agent.max_steps"), 6);
    }

    #[test]
    fn update_rejects_unknown_key() {
        let (s, _) = settings();
        let err = s
            .update(&BTreeMap::from([(
                "agent.nope".to_string(),
                "1".to_string(),
            )]))
            .unwrap_err();
        assert!(err.to_string().contains("agent.nope"));
    }

    /// 额外校验钩子：类型边界过了之后还要过它；错误带键名。
    fn no_spaces(raw: &str) -> std::result::Result<String, String> {
        if raw.contains(' ') {
            Err("不能有空格".into())
        } else {
            Ok(raw.trim().to_string())
        }
    }

    #[test]
    fn custom_validator_runs_on_update() {
        let db = db();
        let s = Settings::load_with(
            db,
            HashMap::from([("access.allow_cidrs", no_spaces as ValueValidator)]),
        )
        .unwrap();
        let err = s
            .update(&BTreeMap::from([(
                "access.allow_cidrs".to_string(),
                "10.0.0.0/8 , 192.168.0.0/16".to_string(),
            )]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("access.allow_cidrs"), "{err}");
        assert!(err.contains("不能有空格"), "{err}");

        let changed = s
            .update(&BTreeMap::from([(
                "access.allow_cidrs".to_string(),
                "10.0.0.0/8,192.168.0.0/16".to_string(),
            )]))
            .unwrap();
        assert_eq!(changed, vec!["access.allow_cidrs"]);
    }

    #[test]
    fn custom_validator_runs_on_load_and_falls_back() {
        let db = db();
        db.set_setting("access.allow_cidrs", "bad value").unwrap();
        let s = Settings::load_with(
            db.clone(),
            HashMap::from([("access.allow_cidrs", no_spaces as ValueValidator)]),
        )
        .unwrap();
        assert_eq!(s.get_text("access.allow_cidrs"), "");
        let entry = s
            .snapshot()
            .into_iter()
            .find(|e| e.def.key == "access.allow_cidrs")
            .unwrap();
        assert!(entry.is_default);
    }

    #[test]
    fn update_back_to_default_deletes_row() {
        let (s, db) = settings();
        s.update(&BTreeMap::from([(
            "audit.retention_days".to_string(),
            "30".to_string(),
        )]))
        .unwrap();
        assert!(db.get_setting("audit.retention_days").unwrap().is_some());

        let changed = s
            .update(&BTreeMap::from([(
                "audit.retention_days".to_string(),
                "365".to_string(),
            )]))
            .unwrap();
        assert_eq!(changed, vec!["audit.retention_days"]);
        assert!(db.get_setting("audit.retention_days").unwrap().is_none());
        let entry = s
            .snapshot()
            .into_iter()
            .find(|e| e.def.key == "audit.retention_days")
            .unwrap();
        assert!(entry.is_default, "回到缺省后 is_default 必须为真");
    }

    #[test]
    fn invalid_stored_value_falls_back_without_failing_load() {
        let db = db();
        db.set_setting("agent.max_steps", "999").unwrap();
        let s = Settings::load(db).unwrap();
        assert_eq!(s.get_int("agent.max_steps"), 6);
        let entry = s
            .snapshot()
            .into_iter()
            .find(|e| e.def.key == "agent.max_steps")
            .unwrap();
        assert!(entry.is_default);
    }

    #[test]
    fn int_parsing_edge_cases() {
        let (s, _) = settings();
        for bad in ["abc", "1.5", ""] {
            let err = s
                .update(&BTreeMap::from([(
                    "agent.max_steps".to_string(),
                    bad.to_string(),
                )]))
                .unwrap_err();
            assert!(err.to_string().contains("agent.max_steps"));
        }
        // 前后空格 trim 后接受，并归一化成不带空格的数字
        let changed = s
            .update(&BTreeMap::from([(
                "agent.max_steps".to_string(),
                "  10  ".to_string(),
            )]))
            .unwrap();
        assert_eq!(changed, vec!["agent.max_steps"]);
        assert_eq!(s.get_int("agent.max_steps"), 10);
    }

    #[test]
    fn bool_only_accepts_true_and_false() {
        let def = Def {
            key: "test.flag",
            kind: Kind::Bool,
            default: "false",
            section: "测试",
            label: "开关",
            help: "",
            unit: "",
        };
        assert_eq!(validate(&def, "true").unwrap(), "true");
        assert_eq!(validate(&def, "false").unwrap(), "false");
        for bad in ["1", "True", ""] {
            assert!(validate(&def, bad).is_err(), "{bad} 应被拒绝");
        }
    }

    #[test]
    fn error_message_names_key_and_range() {
        let (s, _) = settings();
        let err = s
            .update(&BTreeMap::from([(
                "agent.max_steps".to_string(),
                "50".to_string(),
            )]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("agent.max_steps"));
        assert!(err.contains('3'));
        assert!(err.contains("20"));
        assert!(err.contains("50"));
    }

    #[test]
    fn session_idle_hours_accepts_off_and_range_and_rejects_out_of_range() {
        let (s, _) = settings();
        assert_eq!(
            s.get_int(SESSION_IDLE_HOURS_KEY),
            SESSION_IDLE_DEFAULT_HOURS,
            "缺省 12 小时"
        );

        for (raw, expected) in [("0", 0), ("1", 1), ("168", 168)] {
            s.update(&BTreeMap::from([(
                SESSION_IDLE_HOURS_KEY.to_string(),
                raw.to_string(),
            )]))
            .unwrap();
            assert_eq!(s.get_int(SESSION_IDLE_HOURS_KEY), expected, "`{raw}`");
        }

        for bad in ["-1", "169", "abc", ""] {
            let err = s
                .update(&BTreeMap::from([(
                    SESSION_IDLE_HOURS_KEY.to_string(),
                    bad.to_string(),
                )]))
                .unwrap_err()
                .to_string();
            assert!(err.contains(SESSION_IDLE_HOURS_KEY), "{err}");
        }
    }

    #[test]
    fn invalid_stored_session_idle_hours_falls_back_to_default() {
        let db = db();
        db.set_setting(SESSION_IDLE_HOURS_KEY, "999").unwrap();
        let s = Settings::load(db).unwrap();
        assert_eq!(
            s.get_int(SESSION_IDLE_HOURS_KEY),
            SESSION_IDLE_DEFAULT_HOURS
        );
    }
}
