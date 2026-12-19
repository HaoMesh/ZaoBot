//! 剧本的 YAML 模型。
//!
//! 设计取向：**尽量窄**。没有 `if`、没有循环、没有表达式语言、没有
//! `shell`。运维场景里 90% 的自动化是「按顺序做几件事，把上一步的输出
//! 传给下一步」，剩下的 10% 属于写代码，不属于剧本。
//!
//! 窄的好处是可审计：一个剧本能在屏幕上被完整读完，用户敢点执行。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 执行前置条件。
///
/// 为什么需要它：剧本写得对、路径也在白名单里，但如果组件根本没纳管，
/// 写进去的配置没有任何进程会读——「执行成功」是个谎言。
/// 声明式地要求「先纳管」，比让每个步骤自己检查更清楚。
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Requires {
    /// 要求该组件已被纳管
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Playbook {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// 分类，用于界面分组：备份 / 服务 / 证书
    #[serde(default)]
    pub category: String,
    /// 危险剧本：界面上必须二次确认（例如会删除旧文件的）。
    ///
    /// 默认也意味着执行前必须输入当前密码；只有同时声明 `confirm_only: true`
    /// 时才豁免密码、保留前端二次确认，见该字段的文档。
    #[serde(default)]
    pub danger: bool,
    /// 显式 opt-in 的再认证。用于动作层识别不出的等价危险剧本
    /// （例如 WAF 用通用 `file_write` 实现的配置替换）。
    ///
    /// **只能升级，不能降级**：命中 `ACTION_REAUTH` 的步骤即使写
    /// `reauth: false` 也仍然要求当前密码。判断统一走
    /// [`Playbook::requires_reauth`]，前后端不得各自维护清单。
    #[serde(default)]
    pub reauth: bool,
    /// 显式豁免 `danger` 默认携带的密码再认证：仍然危险（前端照旧显示
    /// 危险标记并二次确认），但不再要求输入当前密码。
    ///
    /// 只给「删除对象由用户键入名称确认」的一类剧本（Docker 镜像 / 卷 /
    /// 网络 / 容器删除）。它**只豁免 `danger` 这一条**：
    /// - 任一 step/rollback 命中 `ACTION_REAUTH`，仍然要求当前密码；
    /// - YAML 显式 `reauth: true`，仍然要求当前密码。
    ///
    /// 即 `confirm_only: true` 不能把动作级或显式声明的再认证降级。
    /// `danger` 保持 true，前端确认流程不变。
    #[serde(default)]
    pub confirm_only: bool,
    #[serde(default)]
    pub params: Vec<Param>,
    /// 执行前置条件
    #[serde(default)]
    pub requires: Requires,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamKind {
    /// 绝对路径，执行前校验
    Path,
    Int,
    Bool,
    /// 域名：小写字母/数字/`.`/`-`，标签长度与连字符位置都校验。
    /// 它会拼进配置文件名，所以不能只当普通字符串。
    Domain,
    /// systemd 单元名
    Unit,
    /// 有限候选：值必须出现在 `Param::options` 里（候选为空时按普通文本处理，
    /// 与前端「没有 options 的 choice 当文本」的约定一致）。
    Choice,
    /// 口令：`[A-Za-z0-9!@#%^&*()_+=-]{8,64}`。参与渲染与执行，但**永远**
    /// 按敏感参数清洗——不需要再写 `sensitive: true`。
    Secret,
    #[default]
    String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub kind: ParamKind,
    #[serde(default)]
    pub required: bool,
    /// 默认值。YAML 里的数字/布尔会被转成字符串，落到动作时再按类型解析
    #[serde(default, deserialize_with = "de_opt_scalar")]
    pub default: Option<String>,
    #[serde(default)]
    pub help: String,
    #[serde(default)]
    pub placeholder: String,
    /// 敏感参数：参与渲染与动作执行，但**不进** `runs.params`、审计 detail、
    /// 执行报告与 SSE。四个出口统一替换为 `<redacted>`（B-03）。
    /// `kind: secret` 隐式敏感，不必再写这一行。
    #[serde(default)]
    pub sensitive: bool,
    /// `kind: choice` 的候选值。为空时按普通文本处理。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
}

impl Param {
    /// 口令参数。它不需要 `sensitive: true` 也是敏感参数。
    pub fn is_secret(&self) -> bool {
        self.kind == ParamKind::Secret
    }

    pub fn is_sensitive(&self) -> bool {
        self.sensitive || self.is_secret()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OnError {
    /// 失败即终止，后续步骤标记 skipped
    #[default]
    Stop,
    /// 失败也继续（用于「清理旧文件」这类可失败的收尾步骤）
    Continue,
}

/// 步骤失败后的补偿动作。只在**整次执行失败**时逆序触发。
///
/// 为什么不做成「成功路径上的下一步」：回滚的触发条件永远是「后面某步挂了」，
/// 用 `if` 表达会让剧本变成程序；让引擎在失败时统一逆序补偿，剧本里
/// 只需要为每个写步骤声明「怎么撤销我」。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rollback {
    pub action: String,
    #[serde(default, deserialize_with = "de_scalar_map")]
    pub args: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// 动作名，映射到 `actions::Action`。未知动作在加载剧本时就报错，
    /// 不等到执行到那一步才发现。
    pub action: String,
    #[serde(default, deserialize_with = "de_scalar_map")]
    pub args: BTreeMap<String, String>,
    #[serde(default)]
    pub on_error: OnError,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// 失败时怎么撤销这一步
    #[serde(default)]
    pub rollback: Option<Rollback>,
}

fn default_timeout() -> u64 {
    120
}

fn scalar(v: serde_yaml::Value) -> std::result::Result<String, String> {
    match v {
        serde_yaml::Value::String(s) => Ok(s),
        serde_yaml::Value::Number(n) => Ok(n.to_string()),
        serde_yaml::Value::Bool(b) => Ok(b.to_string()),
        serde_yaml::Value::Null => Ok(String::new()),
        other => Err(format!("参数值只支持标量，收到 {other:?}")),
    }
}

fn de_opt_scalar<'de, D>(d: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    let raw = Option::<serde_yaml::Value>::deserialize(d)?;
    match raw {
        None => Ok(None),
        Some(v) => scalar(v).map(Some).map_err(D::Error::custom),
    }
}

/// `args` 里的值全部归一成字符串。
///
/// 为什么不在类型上直接要求 `String`：用户写 YAML 时一定会写 `keep: 7`
/// 而不是 `keep: "7"`。为此报「类型错误」是在刁难用户，不是严谨。
fn de_scalar_map<'de, D>(d: D) -> std::result::Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;
    let raw: BTreeMap<String, serde_yaml::Value> = BTreeMap::deserialize(d)?;
    raw.into_iter()
        .map(|(k, v)| scalar(v).map(|s| (k, s)).map_err(D::Error::custom))
        .collect()
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !s.starts_with(|c: char| c.is_ascii_digit())
}

impl Playbook {
    pub fn from_yaml(text: &str) -> crate::Result<Self> {
        let pb: Playbook =
            serde_yaml::from_str(text).map_err(|e| crate::PlaybookError::Yaml(e.to_string()))?;
        pb.validate()?;
        Ok(pb)
    }

    /// 结构校验。目标是把「必然跑不通」的剧本挡在加载阶段，
    /// 而不是让用户填完参数、点了执行才看到一句 `unknown action`。
    pub fn validate(&self) -> crate::Result<()> {
        use crate::PlaybookError::Invalid;
        if !is_ident(&self.id) {
            return Err(Invalid(format!(
                "剧本 id `{}` 不合法：只允许小写字母/数字/下划线，且不能以数字开头",
                self.id
            )));
        }
        if self.name.trim().is_empty() {
            return Err(Invalid("剧本 name 不能为空".into()));
        }
        if self.steps.is_empty() {
            return Err(Invalid("剧本至少要有一步".into()));
        }

        let mut param_names = std::collections::BTreeSet::new();
        for p in &self.params {
            if !is_ident(&p.name) {
                return Err(Invalid(format!("参数名 `{}` 不合法", p.name)));
            }
            if !param_names.insert(p.name.as_str()) {
                return Err(Invalid(format!("参数 `{}` 重复", p.name)));
            }
            if let Some(d) = &p.default {
                if d.chars().count() > 4096 {
                    return Err(Invalid(format!("参数 `{}` 的默认值过长", p.name)));
                }
            }
            if !p.options.is_empty() {
                let mut seen = std::collections::BTreeSet::new();
                for option in &p.options {
                    if option.trim().is_empty() {
                        return Err(Invalid(format!("参数 `{}` 的 options 里有空值", p.name)));
                    }
                    if !seen.insert(option.trim()) {
                        return Err(Invalid(format!(
                            "参数 `{}` 的 options 有重复值 `{option}`",
                            p.name
                        )));
                    }
                }
                if let Some(d) = &p.default {
                    if !p.options.iter().any(|o| o.trim() == d.trim()) {
                        return Err(Invalid(format!(
                            "参数 `{}` 的默认值 `{d}` 不在 options 里",
                            p.name
                        )));
                    }
                }
            }
            if p.kind == ParamKind::Secret {
                if let Some(d) = &p.default {
                    zaobot_dbadmin::Secret::parse(d.trim())
                        .map_err(|e| Invalid(format!("参数 `{}` 的默认口令不合法：{e}", p.name)))?;
                }
            }
        }

        let mut step_ids = std::collections::BTreeSet::new();
        for s in &self.steps {
            if !is_ident(&s.id) {
                return Err(Invalid(format!("步骤 id `{}` 不合法", s.id)));
            }
            if !step_ids.insert(s.id.as_str()) {
                return Err(Invalid(format!("步骤 `{}` 重复", s.id)));
            }
            if !crate::actions::is_known_action(&s.action) {
                return Err(Invalid(format!(
                    "步骤 `{}` 使用了未知动作 `{}`；可用动作见文档 ADR-004",
                    s.id, s.action
                )));
            }
            if s.timeout_secs == 0 || s.timeout_secs > 3600 {
                return Err(Invalid(format!(
                    "步骤 `{}` 的 timeout_secs 应在 1-3600",
                    s.id
                )));
            }
            if let Some(rb) = &s.rollback {
                if !crate::actions::is_known_action(&rb.action) {
                    return Err(Invalid(format!(
                        "步骤 `{}` 的回滚用了未知动作 `{}`",
                        s.id, rb.action
                    )));
                }
            }
        }
        Ok(())
    }

    /// 参数默认值表。
    pub fn defaults(&self) -> BTreeMap<String, String> {
        self.params
            .iter()
            .filter_map(|p| p.default.clone().map(|d| (p.name.clone(), d)))
            .collect()
    }

    /// 执行前是否必须再输入当前密码。唯一判据：
    ///
    /// ```text
    /// 任一 step/rollback action ∈ ACTION_REAUTH
    ///   || YAML reauth
    ///   || (danger && !confirm_only)
    /// ```
    ///
    /// 前两项**只能升级，不能降级**：`confirm_only: true` 压不掉动作级再认证
    /// 或 YAML 显式 `reauth: true`。`confirm_only` 只豁免 `danger` 默认携带的
    /// 密码要求——前端确认与危险标记都不变。
    ///
    /// `dry_run`、只读接口与 GET 不在这里判断——那是入口层的豁免。
    pub fn requires_reauth(&self) -> bool {
        let action_reauth = self.steps.iter().any(|s| {
            crate::actions::action_requires_reauth(&s.action)
                || s.rollback
                    .as_ref()
                    .is_some_and(|r| crate::actions::action_requires_reauth(&r.action))
        });
        action_reauth || self.reauth || (self.danger && !self.confirm_only)
    }

    /// 键入确认所对应的参数。`confirm_only` 为 false 时恒为 `None`。
    ///
    /// 服务端入口（HTTP 手动执行）要求请求里的 `confirm` 等于这个参数
    /// 的提交值——即「第一个 required 参数」：`container_remove` /
    /// `container_stop_remove` → `name`，`image_remove` → `image`，
    /// `volume_remove` → `volume`，`network_remove` → `network`。
    ///
    /// 返回 `None` 的两种情况：
    /// - 不是 `confirm_only`：无需键入确认；
    /// - 是 `confirm_only` 但没有任何 required 参数：没有可确认的对象名，
    ///   入口层按「无需 confirm」放行。内置五个剧本都有 required 参数
    ///   （`builtin::tests` 有专门断言），自定义剧本若声明 `confirm_only`
    ///   又漏写 required，只会失去键入确认，不会获得任何额外权限。
    ///
    /// 参数值缺失由入口层判为不匹配（400），不能因为取不到值就放行。
    pub fn confirm_param(&self) -> Option<&Param> {
        if !self.confirm_only {
            return None;
        }
        self.params.iter().find(|p| p.required)
    }

    /// 声明为敏感的参数名（`sensitive: true` 或 `kind: secret`）。
    pub fn sensitive_names(&self) -> Vec<&str> {
        self.params
            .iter()
            .filter(|p| p.is_sensitive())
            .map(|p| p.name.as_str())
            .collect()
    }

    /// 是否有口令参数。propose / 定时计划用这一条给出更具体的拒绝文案。
    pub fn has_secret_params(&self) -> bool {
        self.params.iter().any(Param::is_secret)
    }

    /// 敏感参数的**实际取值**（提供的值 ← 默认值）。空值不参与替换：
    /// 把一个空串替换成 `<redacted>` 会把报告里的每个字符都打碎。
    pub fn sensitive_values(&self, provided: &BTreeMap<String, String>) -> Vec<String> {
        let defaults = self.defaults();
        self.params
            .iter()
            .filter(|p| p.is_sensitive())
            .filter_map(|p| {
                provided
                    .get(&p.name)
                    .or_else(|| defaults.get(&p.name))
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            })
            .collect()
    }

    /// 落库/进审计前清洗参数表：敏感键的值换成 `<redacted>`，其余原样。
    pub fn redact_params(&self, provided: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        let mut out = provided.clone();
        for name in self.sensitive_names() {
            if out.contains_key(name) {
                out.insert(name.to_string(), "<redacted>".to_string());
            }
        }
        out
    }

    /// 把一段文本里的敏感值替换掉。用于审计 detail 这类纯文本出口。
    pub fn redact_text(&self, text: &str, values: &[String]) -> String {
        let mut out = text.to_string();
        for value in values {
            out = out.replace(value, "<redacted>");
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
id: demo
name: 演示
steps:
  - id: look
    action: dir_stat
    args:
      path: /tmp
"#;

    #[test]
    fn parses_minimal_playbook() {
        let pb = Playbook::from_yaml(MINIMAL).unwrap();
        assert_eq!(pb.id, "demo");
        assert_eq!(pb.steps.len(), 1);
        assert_eq!(pb.steps[0].on_error, OnError::Stop);
        assert_eq!(pb.steps[0].timeout_secs, 120);
    }

    #[test]
    fn scalars_in_args_are_stringified() {
        let yaml = r#"
id: demo
name: 演示
steps:
  - id: s
    action: prune_files
    args:
      dir: /tmp
      pattern: "x-*.log"
      keep: 7
      force: true
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert_eq!(pb.steps[0].args["keep"], "7");
        assert_eq!(pb.steps[0].args["force"], "true");
        assert_eq!(pb.steps[0].args["dir"], "/tmp");
    }

    #[test]
    fn rejects_unknown_action() {
        let yaml = r#"
id: bad
name: 坏
steps:
  - id: s
    action: run_shell
    args: {}
"#;
        let err = Playbook::from_yaml(yaml).unwrap_err();
        assert!(err.to_string().contains("未知动作"), "{err}");
    }

    #[test]
    fn rejects_duplicate_step_ids() {
        let yaml = r#"
id: bad
name: 坏
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;
        assert!(
            Playbook::from_yaml(yaml)
                .unwrap_err()
                .to_string()
                .contains("重复")
        );
    }

    #[test]
    fn rejects_unknown_toplevel_field() {
        let yaml = r#"
id: demo
name: 演示
on_calendar: "* * * * *"
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;
        // deny_unknown_fields：写错字段名要立刻报，不能静默忽略
        assert!(Playbook::from_yaml(yaml).is_err());
    }

    #[test]
    fn rejects_empty_steps_and_bad_id() {
        let no_steps = "id: demo\nname: x\nsteps: []\n";
        assert!(Playbook::from_yaml(no_steps).is_err());

        let bad_id = "id: Demo-1\nname: x\nsteps:\n  - id: s\n    action: dir_stat\n    args: { path: /tmp }\n";
        assert!(
            Playbook::from_yaml(bad_id)
                .unwrap_err()
                .to_string()
                .contains("不合法")
        );
    }

    #[test]
    fn defaults_are_collected() {
        let yaml = r#"
id: demo
name: 演示
params:
  - name: dir
    kind: path
    default: /var/www
  - name: keep
    kind: int
    default: 7
  - name: flag
    kind: bool
steps:
  - id: s
    action: dir_stat
    args: { path: "{{ params.dir }}" }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        let d = pb.defaults();
        assert_eq!(d["dir"], "/var/www");
        assert_eq!(d["keep"], "7");
        assert!(
            !d.contains_key("flag"),
            "没写默认值的参数不该出现在默认表里"
        );
    }

    #[test]
    fn sensitive_params_are_declared_and_redacted() {
        let yaml = r#"
id: secret
name: 敏感参数
params:
  - name: token
    kind: string
    sensitive: true
    default: "default-secret"
  - name: project
    kind: string
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert_eq!(pb.sensitive_names(), vec!["token"]);
        assert!(
            !pb.params
                .iter()
                .find(|p| p.name == "project")
                .unwrap()
                .sensitive,
            "没写 sensitive 的参数默认不敏感"
        );

        // 默认值也要参与清洗：调用方可以不传这个参数。
        assert_eq!(
            pb.sensitive_values(&BTreeMap::new()),
            vec!["default-secret"]
        );
        let provided = BTreeMap::from([("token".to_string(), "user-secret".to_string())]);
        assert_eq!(pb.sensitive_values(&provided), vec!["user-secret"]);
        let redacted = pb.redact_params(&provided);
        assert_eq!(redacted["token"], "<redacted>");
        assert_eq!(
            pb.redact_text(
                "token=user-secret and user-secret",
                &pb.sensitive_values(&provided)
            ),
            "token=<redacted> and <redacted>"
        );
    }

    #[test]
    fn empty_sensitive_value_is_not_redacted() {
        let yaml = r#"
id: secret
name: 空敏感值
params:
  - name: token
    sensitive: true
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert!(pb.sensitive_values(&BTreeMap::new()).is_empty());
        assert_eq!(pb.redact_text("abc", &[]), "abc");
    }

    // ---------------- M17-02：kind: secret / kind: choice ----------------

    const SECRET_YAML: &str = r#"
id: dbsecret
name: 口令参数
params:
  - name: password
    kind: secret
    required: true
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;

    #[test]
    fn secret_kind_parses_and_is_implicitly_sensitive() {
        let pb = Playbook::from_yaml(SECRET_YAML).unwrap();
        assert_eq!(pb.params[0].kind, ParamKind::Secret);
        assert!(pb.has_secret_params());
        assert!(
            !pb.params[0].sensitive,
            "kind: secret 不要求再写 sensitive: true"
        );
        assert_eq!(pb.sensitive_names(), vec!["password"]);
        assert!(
            pb.redact_params(&BTreeMap::from([(
                "password".to_string(),
                "Sup3r-Secret!".to_string()
            )]))["password"]
                == "<redacted>"
        );
        assert_eq!(
            pb.sensitive_values(&BTreeMap::from([(
                "password".to_string(),
                "Sup3r-Secret!".to_string()
            )])),
            vec!["Sup3r-Secret!"]
        );
    }

    #[test]
    fn bad_secret_default_is_rejected_at_load() {
        for default in ["short", "has space!", &"a".repeat(65)] {
            let yaml = format!(
                "id: dbsecret\nname: x\nparams:\n  - name: password\n    kind: secret\n    default: \"{default}\"\nsteps:\n  - id: s\n    action: dir_stat\n    args: {{ path: /tmp }}\n"
            );
            let err = Playbook::from_yaml(&yaml).unwrap_err().to_string();
            assert!(err.contains("口令"), "默认口令错误没被挡住：{err}");
        }
    }

    // ---------------- C2b：requires_reauth 单一来源 ----------------

    #[test]
    fn requires_reauth_is_danger_or_explicit_or_action() {
        let action_yaml = r#"
id: custom_fw
name: 自定义防火墙
steps:
  - id: s
    action: firewall_toggle
    args: { manager: ufw, enable: "true" }
"#;
        assert!(Playbook::from_yaml(action_yaml).unwrap().requires_reauth());

        let explicit = r#"
id: custom_waf
name: 显式
reauth: true
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
"#;
        assert!(Playbook::from_yaml(explicit).unwrap().requires_reauth());

        // reauth: false 不能把命中动作降级。
        let cannot_downgrade = r#"
id: custom_fw2
name: 降级尝试
reauth: false
steps:
  - id: s
    action: ssh_harden
    args: {}
"#;
        assert!(
            Playbook::from_yaml(cannot_downgrade)
                .unwrap()
                .requires_reauth()
        );

        // 回滚动作也参与判断：写文件本身不危险，回滚删库才是。
        let rollback_hits = r#"
id: custom_rb
name: 回滚命中
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
    rollback:
      action: db_drop
      args: { engine: mysql, name: x }
"#;
        assert!(
            Playbook::from_yaml(rollback_hits)
                .unwrap()
                .requires_reauth()
        );

        // 纯安全动作 + 非 danger = false。
        let plain = r#"
id: custom_plain
name: 普通
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
"#;
        assert!(!Playbook::from_yaml(plain).unwrap().requires_reauth());

        // danger 独立成立。
        let danger = r#"
id: custom_danger
name: 危险
danger: true
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
"#;
        assert!(Playbook::from_yaml(danger).unwrap().requires_reauth());
    }

    #[test]
    fn action_reauth_set_matches_the_contract() {
        // 磁盘管理 28→31、安全清理 +1、Nginx 卸载 +1、版本切换 +1、
        // 防火墙防自锁回滚 +2、C34-01 终止 SSH 会话 +1、C44 PHP 扩展 +1；
        // Docker 单对象删除四个动作改用剧本层的
        // `danger + confirm_only` 键入确认，退出本清单（-4）；
        // fail2ban 放行列表动作 +1。
        assert_eq!(crate::actions::ACTION_REAUTH.len(), 35);
        for name in [
            "firewall_rule",
            "f2b_unban",
            "db_user_password",
            "compose_down",
            "certbot_renew",
            "service_control",
            "service_restart",
            "service_reload",
            "process_control",
            "disk_mount",
            "disk_unmount",
            "disk_remount",
            "system_cleanup",
            "firewall_revert_confirm",
            "firewall_revert_now",
            "ssh_session_terminate",
            "php_extension",
            "fail2ban_trusted_ips",
        ] {
            assert!(crate::actions::action_requires_reauth(name), "{name}");
        }
        for name in [
            "file_write",
            "file_restore",
            "docker_ctl",
            "docker_remove",
            "image_remove",
            "volume_remove",
            "network_remove",
            "network_create",
            "volume_create",
            "compose_up",
            "db_create",
            "site_delete",
        ] {
            assert!(!crate::actions::action_requires_reauth(name), "{name}");
        }
    }

    // ---------------- confirm_only：danger 的密码豁免 ----------------

    /// 没写 `confirm_only` 的 danger 剧本保持原行为：仍要当前密码。
    #[test]
    fn danger_without_confirm_only_still_requires_reauth() {
        let yaml = r#"
id: danger_password
name: 危险且要密码
danger: true
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert!(pb.danger);
        assert!(!pb.confirm_only, "缺省必须是 false");
        assert!(pb.requires_reauth());
    }

    /// danger + confirm_only：前端仍显示危险标记并确认，但不再要当前密码。
    #[test]
    fn confirm_only_danger_playbook_skips_password_but_keeps_danger() {
        let yaml = r#"
id: typed_delete
name: 键入确认删除
danger: true
confirm_only: true
steps:
  - id: s
    action: prune_files
    args: { dir: /tmp, pattern: "x-*.log", keep: 0 }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert!(pb.danger, "confirm_only 不改 danger：前端仍要二次确认");
        assert!(pb.confirm_only);
        assert!(!pb.requires_reauth());
    }

    /// `confirm_only` 不能降级动作级再认证：step 或 rollback 命中
    /// `ACTION_REAUTH` 时仍然要当前密码。
    #[test]
    fn confirm_only_cannot_bypass_action_reauth() {
        let step_hits = r#"
id: typed_fw
name: 键入确认但动作危险
danger: true
confirm_only: true
steps:
  - id: s
    action: firewall_toggle
    args: { manager: ufw, enable: "true" }
"#;
        assert!(
            Playbook::from_yaml(step_hits).unwrap().requires_reauth(),
            "step 动作 ∈ ACTION_REAUTH，confirm_only 不能降级"
        );

        let rollback_hits = r#"
id: typed_rb
name: 回滚危险
danger: true
confirm_only: true
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
    rollback:
      action: db_drop
      args: { engine: mysql, name: x }
"#;
        assert!(
            Playbook::from_yaml(rollback_hits)
                .unwrap()
                .requires_reauth(),
            "回滚动作 ∈ ACTION_REAUTH，confirm_only 不能降级"
        );
    }

    /// 非 danger 的显式 `reauth: true` 仍然成立；`confirm_only` 也不能
    /// 把它降级（它只豁免 danger 这一条）。
    #[test]
    fn explicit_reauth_still_requires_even_with_confirm_only() {
        let yaml = r#"
id: explicit_reauth
name: 显式再认证
reauth: true
confirm_only: true
steps:
  - id: s
    action: file_write
    args: { path: /tmp/x, content: y }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert!(!pb.danger);
        assert!(pb.confirm_only);
        assert!(pb.requires_reauth(), "显式 reauth: true 只能升级，不能降级");
    }

    // ---------------- confirm_param：键入确认对象 ----------------

    #[test]
    fn confirm_param_is_the_first_required_param_only_for_confirm_only() {
        let yaml = r#"
id: typed_delete
name: 键入确认删除
danger: true
confirm_only: true
params:
  - name: force
    kind: bool
    default: "false"
  - name: name
    required: true
  - name: other
    required: true
steps:
  - id: s
    action: docker_remove
    args: { container: "{{ params.name }}" }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        let param = pb.confirm_param().expect("confirm_only 必须给出确认参数");
        assert_eq!(param.name, "name", "必须取第一个 required，跳过可选参数");

        // 非 confirm_only：永远不需要键入确认。
        let plain = Playbook::from_yaml(
            "id: plain\nname: x\nparams:\n  - name: name\n    required: true\nsteps:\n  - id: s\n    action: dir_stat\n    args: { path: /tmp }\n",
        )
        .unwrap();
        assert!(plain.confirm_param().is_none());

        // confirm_only 但没有 required 参数：没有可确认的对象名。
        let no_required = Playbook::from_yaml(
            "id: no_req\nname: x\ndanger: true\nconfirm_only: true\nparams:\n  - name: name\nsteps:\n  - id: s\n    action: dir_stat\n    args: { path: /tmp }\n",
        )
        .unwrap();
        assert!(no_required.confirm_param().is_none());
    }

    /// 内置五个 `confirm_only` 剧本都必须有 required 参数（否则服务端会
    /// 因取不到对象名而按「无需 confirm」放行，键入确认就形同虚设）。
    #[test]
    fn builtin_confirm_only_playbooks_all_have_a_required_confirm_param() {
        for (id, want) in [
            ("container_remove", "name"),
            ("container_stop_remove", "name"),
            ("image_remove", "image"),
            ("volume_remove", "volume"),
            ("network_remove", "network"),
        ] {
            let pb = crate::builtin::get(id).unwrap_or_else(|| panic!("缺内置剧本 {id}"));
            assert!(pb.confirm_only, "{id} 必须声明 confirm_only");
            let param = pb
                .confirm_param()
                .unwrap_or_else(|| panic!("{id} 缺 required 参数，键入确认无法校验"));
            assert_eq!(param.name, want, "{id} 的确认参数");
            assert!(param.required);
        }
    }

    #[test]
    fn choice_options_are_validated_and_serialized() {
        let yaml = r#"
id: dbchoice
name: 选择
params:
  - name: engine
    kind: choice
    options: [mysql, postgres]
    default: mysql
steps:
  - id: s
    action: dir_stat
    args: { path: /tmp }
"#;
        let pb = Playbook::from_yaml(yaml).unwrap();
        assert_eq!(pb.params[0].kind, ParamKind::Choice);
        assert_eq!(pb.params[0].options, vec!["mysql", "postgres"]);
        let json = serde_json::to_value(&pb.params[0]).unwrap();
        assert_eq!(json["options"][1], "postgres");

        for (options, default, want) in [
            ("[mysql, postgres]", "sqlite", "不在 options"),
            ("[mysql, mysql]", "mysql", "重复"),
            ("[mysql, \"\"]", "mysql", "空值"),
        ] {
            let yaml = format!(
                "id: dbchoice\nname: x\nparams:\n  - name: engine\n    kind: choice\n    options: {options}\n    default: {default}\nsteps:\n  - id: s\n    action: dir_stat\n    args: {{ path: /tmp }}\n"
            );
            let err = Playbook::from_yaml(&yaml)
                .expect_err("非法 options 必须拒绝")
                .to_string();
            assert!(err.contains(want), "期望包含 `{want}`，实际：{err}");
        }
    }
}
