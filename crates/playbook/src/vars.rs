//! 变量渲染：`{{ params.dir }}`、`{{ steps.archive.path }}`、`{{ now }}`。
//!
//! 三条原则：
//!
//! 1. **未解析的变量是错误，不是空串。** 一个空串塞进 `tar -czf` 的参数里，
//!    轻则打包到当前目录，重则删错东西。宁可整步失败。
//! 2. **没有表达式语言。** 只有取值和几个字符串过滤器。要写逻辑请写代码。
//! 3. **渲染结果仍是字符串**，类型语义交给动作层（`Args::int/bool/path`）。

use crate::PlaybookError;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone)]
pub struct Scope {
    pub params: BTreeMap<String, String>,
    /// step_id → (字段名 → 值)
    pub steps: BTreeMap<String, BTreeMap<String, String>>,
    /// 引擎注入的内置变量（`zaobot.data_dir` 等）。**不做通配**：一个值一个白名单项。
    pub zaobot: BTreeMap<String, String>,
}

impl Scope {
    pub fn new(params: BTreeMap<String, String>) -> Self {
        Self {
            params,
            steps: BTreeMap::new(),
            zaobot: BTreeMap::new(),
        }
    }

    pub fn record_step(&mut self, id: &str, fields: BTreeMap<String, String>) {
        self.steps.insert(id.to_string(), fields);
    }
}

pub fn render(template: &str, scope: &Scope) -> Result<String, PlaybookError> {
    let bad = |m: String| PlaybookError::Step {
        step: "-".into(),
        message: m,
    };

    let mut out = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find("}}")
            .ok_or_else(|| bad(format!("变量缺少结束的 }}}}：{template}")))?;

        let expr = after[..end].trim();
        out.push_str(&eval(expr, scope).map_err(|m| bad(format!("{{{{{expr}}}}}：{m}")))?);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn eval(expr: &str, scope: &Scope) -> Result<String, String> {
    let mut parts = expr.split('|').map(str::trim);
    let first = parts.next().unwrap_or("");
    let mut value = lookup(first, scope)?;

    for filter in parts {
        value = apply(filter, value)?;
    }
    Ok(value)
}

fn lookup(expr: &str, scope: &Scope) -> Result<String, String> {
    let (now_iso, now_stamp, now_unix) = now_parts();

    match expr {
        "now" => return Ok(now_iso),
        "now_stamp" => return Ok(now_stamp),
        "now_unix" => return Ok(now_unix.to_string()),
        _ => {}
    }

    let mut seg = expr.split('.');
    match seg.next() {
        Some("params") => {
            let key = seg.next().ok_or("params 后要跟参数名")?;
            scope
                .params
                .get(key)
                .cloned()
                .ok_or_else(|| format!("没有参数 `{key}`"))
        }
        Some("steps") => {
            let id = seg.next().ok_or("steps 后要跟步骤 id")?;
            let field = seg.next().ok_or("steps.id 后要跟字段名")?;
            scope
                .steps
                .get(id)
                .ok_or_else(|| format!("第 `{id}` 步还没有输出"))?
                .get(field)
                .cloned()
                .ok_or_else(|| format!("第 `{id}` 步没有字段 `{field}`"))
        }
        Some("zaobot") => {
            let name = seg.next().ok_or("zaobot 后要跟变量名")?;
            scope.zaobot.get(name).cloned().ok_or_else(|| {
                let avail = if scope.zaobot.is_empty() {
                    "（无）".to_string()
                } else {
                    scope
                        .zaobot
                        .keys()
                        .map(|k| format!("zaobot.{k}"))
                        .collect::<Vec<_>>()
                        .join(" / ")
                };
                format!(
                    "内置变量 `zaobot.{name}` 未配置；可用：{avail}。\
                     未纳管对应组件或启动时未注入时，剧本必须失败而不是静默用空串。"
                )
            })
        }
        _ => Err(format!(
            "未知变量 `{expr}`；可用：params.* / steps.* / zaobot.* / now / now_stamp / now_unix"
        )),
    }
}

fn apply(filter: &str, value: String) -> Result<String, String> {
    let (name, arg) = match filter.find('(') {
        Some(i) => {
            let name = filter[..i].trim();
            let inner = filter[i + 1..].trim_end_matches(')').trim();
            (name, Some(inner.trim_matches('"').to_string()))
        }
        None => (filter, None),
    };

    match name {
        "basename" => Ok(value
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string()),
        "dirname" => {
            let v = value.trim_end_matches('/');
            match v.rfind('/') {
                Some(0) => Ok("/".into()),
                Some(i) => Ok(v[..i].to_string()),
                None => Ok(".".into()),
            }
        }
        "upper" => Ok(value.to_uppercase()),
        "lower" => Ok(value.to_lowercase()),
        "trim" => Ok(value.trim().to_string()),
        "default" => {
            let fallback = arg.unwrap_or_default();
            Ok(if value.trim().is_empty() {
                fallback
            } else {
                value
            })
        }
        other => Err(format!("未知过滤器 `{other}`")),
    }
}

/// UTC 时间。格式化在 `time` 模块里，这里只提供变量值。
fn now_parts() -> (String, String, u64) {
    let ts = crate::time::now_secs();
    (
        crate::time::fmt_iso(ts),
        crate::time::fmt_stamp(ts),
        ts as u64,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        let mut s = Scope::new(BTreeMap::from([
            ("dir".to_string(), "/var/www/site".to_string()),
            ("keep".to_string(), "7".to_string()),
            ("empty".to_string(), String::new()),
        ]));
        s.record_step(
            "archive",
            BTreeMap::from([
                ("path".to_string(), "/var/backups/site.tar.gz".to_string()),
                ("bytes".to_string(), "1024".to_string()),
            ]),
        );
        s
    }

    #[test]
    fn renders_params_and_steps() {
        let s = scope();
        assert_eq!(render("{{ params.dir }}/x", &s).unwrap(), "/var/www/site/x");
        assert_eq!(
            render("{{ steps.archive.path }}", &s).unwrap(),
            "/var/backups/site.tar.gz"
        );
        assert_eq!(render("{{ steps.archive.bytes }}B", &s).unwrap(), "1024B");
    }

    #[test]
    fn zaobot_variables_render_when_injected() {
        let mut s = scope();
        s.zaobot.insert("data_dir".into(), "/var/lib/zaobot".into());
        assert_eq!(
            render("{{ zaobot.data_dir }}/waf/http.conf", &s).unwrap(),
            "/var/lib/zaobot/waf/http.conf"
        );
    }

    #[test]
    fn missing_zaobot_variable_is_an_error_that_lists_available_ones() {
        let mut s = scope();
        s.zaobot.insert("data_dir".into(), "/var/lib/zaobot".into());
        let e = render("{{ zaobot.nginx_include }}", &s).unwrap_err();
        assert!(e.to_string().contains("未配置"), "{e}");
        assert!(
            e.to_string().contains("zaobot.data_dir"),
            "要列出可用的：{e}"
        );
    }

    #[test]
    fn missing_variable_is_an_error() {
        let s = scope();
        let e = render("{{ params.nope }}", &s).unwrap_err();
        assert!(e.to_string().contains("没有参数"), "{e}");

        let e2 = render("{{ steps.ghost.path }}", &s).unwrap_err();
        assert!(e2.to_string().contains("还没有输出"), "{e2}");

        let e3 = render("{{ whatever }}", &s).unwrap_err();
        assert!(e3.to_string().contains("未知变量"), "{e3}");
    }

    #[test]
    fn unclosed_braces_is_an_error() {
        assert!(render("{{ params.dir ", &scope()).is_err());
    }

    #[test]
    fn filters_work() {
        let s = scope();
        assert_eq!(render("{{ params.dir | basename }}", &s).unwrap(), "site");
        assert_eq!(
            render("{{ params.dir | dirname }}", &s).unwrap(),
            "/var/www"
        );
        assert_eq!(
            render("{{ params.dir | upper }}", &s).unwrap(),
            "/VAR/WWW/SITE"
        );
        assert_eq!(render("{{ params.empty | default(9) }}", &s).unwrap(), "9");
        assert_eq!(render("{{ params.keep | default(3) }}", &s).unwrap(), "7");
        assert!(render("{{ params.dir | nope }}", &s).is_err());
    }

    #[test]
    fn plain_text_passes_through() {
        let s = scope();
        assert_eq!(render("hello world", &s).unwrap(), "hello world");
        assert_eq!(render("", &s).unwrap(), "");
    }

    #[test]
    fn multiple_vars_in_one_string() {
        let s = scope();
        assert_eq!(
            render("cp {{ params.dir }} {{ steps.archive.path }}", &s).unwrap(),
            "cp /var/www/site /var/backups/site.tar.gz"
        );
    }

    #[test]
    fn now_builtins_are_available() {
        let s = Scope::default();
        assert!(render("{{ now }}", &s).unwrap().ends_with('Z'));
        assert_eq!(render("{{ now_stamp }}", &s).unwrap().len(), 15);
        assert!(render("{{ now_unix }}", &s).unwrap().parse::<u64>().is_ok());
    }
}
