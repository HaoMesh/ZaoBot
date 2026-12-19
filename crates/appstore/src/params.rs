//! 参数取值：默认值、类型校验、口令生成、端口清单。
//!
//! 参数是**唯一**进入 compose/.env 的用户输入。这里把每一种类型收窄到
//! 白名单字符集与长度，后续渲染因此可以假定「值里没有换行、引号、`$`」。
//! 这条假设是 compose 渲染与 `.env` 安全性的地基，测试必须钉住它。

use crate::manifest::{
    Charset, Manifest, PASSWORD_CHARSET, Param, ParamType, validate_bool, validate_number,
    validate_password, validate_port, validate_text,
};
use crate::template::substitute;
use rand::Rng;
use std::collections::BTreeMap;

/// 解析 `params` 字符串。只接受 `{"KEY": "值"}`，值必须是标量。
///
/// 前端与内置剧本传的都是字符串；这里顺手接受数字/布尔（人写 JSON 时
/// 不会给 `"8080"` 加引号），但拒绝数组/对象/null——嵌套值没有类型规则，
/// 放进来只会变成 `toString` 的意外。
pub fn parse_json(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("params 不是合法 JSON：{e}"))?;
    let obj = value
        .as_object()
        .ok_or_else(|| "params 必须是 JSON 对象（键是参数的 envKey）".to_string())?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let text = match v {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            serde_json::Value::Null => {
                return Err(format!("参数 `{k}` 的值不能是 null"));
            }
            other => {
                return Err(format!(
                    "参数 `{k}` 的值只支持字符串/数字/布尔，收到 {}",
                    json_kind(other)
                ));
            }
        };
        out.insert(k.clone(), text);
    }
    Ok(out)
}

fn json_kind(v: &serde_json::Value) -> &'static str {
    match v {
        serde_json::Value::Array(_) => "数组",
        serde_json::Value::Object(_) => "对象",
        _ => "未知类型",
    }
}

/// 默认值表。只包含声明了 `default` 的参数。
pub fn defaults(manifest: &Manifest) -> BTreeMap<String, String> {
    manifest
        .params
        .iter()
        .filter_map(|p| p.default.clone().map(|d| (p.key.clone(), d)))
        .collect()
}

/// 校验并补全一次部署的参数。
///
/// 未知键直接拒绝：`POSTGRES_PASSWROD` 拼错时，静默忽略会让 compose 里
/// 的 `${POSTGRES_PASSWROD}` 在启动时才报错。必填缺失也直接拒绝。
pub fn resolve(
    manifest: &Manifest,
    provided: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    for key in provided.keys() {
        if !manifest.params.iter().any(|p| &p.key == key) {
            return Err(format!("应用 {} 没有参数 `{key}`", manifest.id));
        }
    }

    let mut out = BTreeMap::new();
    for p in &manifest.params {
        let raw = provided
            .get(&p.key)
            .or(p.default.as_ref())
            .cloned()
            .unwrap_or_default();
        // 非密码参数的纯空白按「没填」处理；密码的空白必须走校验并被字符集
        // 拒绝——口令里的空格是真实的输入错误，不能静默清掉。
        let value = if raw.is_empty() || (raw.trim().is_empty() && p.kind != ParamType::Password) {
            if p.required {
                return Err(format!("参数 `{}` 是必填的（{}）", p.key, p.label));
            }
            String::new()
        } else {
            validate_value(p, &raw)?
        };
        out.insert(p.key.clone(), value);
    }
    Ok(out)
}

/// 单个参数的归一化与校验。返回写进 `.env` 的最终值。
pub fn validate_value(p: &Param, raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        if p.required {
            return Err(format!("参数 `{}` 是必填的（{}）", p.key, p.label));
        }
        return Ok(String::new());
    }
    let result = match p.kind {
        ParamType::Port => validate_port(raw).map(|v| v.to_string()),
        ParamType::Text => validate_text(raw, p.effective_charset(), p.effective_max_len()),
        ParamType::Password => validate_password(raw, p.effective_min_len(), p.effective_max_len()),
        ParamType::Select => {
            let v = raw.trim();
            if p.values.iter().any(|x| x == v) {
                Ok(v.to_string())
            } else {
                Err(format!("只能是 {} 之一，收到 `{v}`", p.values.join(" / ")))
            }
        }
        ParamType::Number => validate_number(raw, p.min, p.max),
        ParamType::Bool => validate_bool(raw),
    };
    result.map_err(|e| format!("参数 `{}`（{}）：{e}", p.key, p.label))
}

/// 用参数值渲染 manifest.ports。每个占位符都必须有值，且解析成 1..=65535，
/// 同一实例内不允许重复端口（host 端口冲突在动作层再查）。
pub fn ports_of(
    manifest: &Manifest,
    values: &BTreeMap<String, String>,
) -> Result<Vec<u16>, String> {
    let mut out: Vec<u16> = Vec::new();
    for tpl in &manifest.ports {
        let rendered = substitute(tpl, values)
            .map_err(|e| format!("应用 {} 的端口 `{tpl}`：{e}", manifest.id))?;
        let port = validate_port(&rendered)
            .map_err(|e| format!("应用 {} 的端口 `{tpl}`：{e}", manifest.id))?;
        if out.contains(&port) {
            return Err(format!("应用 {} 的端口 {port} 重复", manifest.id));
        }
        out.push(port);
    }
    Ok(out)
}

/// 只用默认值能算出的端口。catalog 列表的「端口冲突提示」用它：
/// 必填口令没有默认值，不能因此让整个可用性计算失败。
pub fn port_defaults(manifest: &Manifest) -> Vec<u16> {
    let map = defaults(manifest);
    ports_of(manifest, &map).unwrap_or_default()
}

/// 生成一个符合 ADR-017 字符集的口令。长度 12..=64。
pub fn generate_password(len: usize) -> Result<String, String> {
    if !(12..=64).contains(&len) {
        return Err(format!("口令长度必须在 12..=64，收到 {len}"));
    }
    let chars: Vec<char> = PASSWORD_CHARSET.chars().collect();
    let mut rng = rand::thread_rng();
    Ok((0..len)
        .map(|_| chars[rng.gen_range(0..chars.len())])
        .collect())
}

/// 读回 zaobot 写出的 `.env`。只用于「查这个实例现在用哪些端口」这类
/// 内部用途；值不进入报告。支持 `KEY='value'` 与裸 `KEY=value`。
pub fn env_values(content: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if k.is_empty() {
            continue;
        }
        let v = v.trim();
        let v = v
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .or_else(|| v.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
            .unwrap_or(v);
        out.insert(k.to_string(), v.to_string());
    }
    out
}

/// `text` 参数的字符集说明，给前端表单用。
pub fn charset_label(c: Charset) -> &'static str {
    match c {
        Charset::Alnum => "[A-Za-z0-9]",
        Charset::AlnumDash => "[A-Za-z0-9._-]",
        Charset::AlnumUnderscore => "[A-Za-z0-9_]",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Manifest;

    fn manifest(extra: &str) -> Manifest {
        let yaml = format!(
            "id: demo\n\
             name: 演示\n\
             category: tool\n\
             version: \"1.0\"\n\
             zaobot_min: \"0.5.0\"\n\
             description: 说明\n\
             icon: box\n\
             {extra}\
             compose: |\n  services:\n    app:\n      image: alpine:3.20\n"
        );
        Manifest::from_yaml(&yaml).unwrap()
    }

    fn basic() -> Manifest {
        manifest(
            "params:\n\
             \x20 - key: PORT\n\
             \x20   label: 端口\n\
             \x20   type: port\n\
             \x20   required: true\n\
             \x20   default: 8080\n\
             \x20 - key: NAME\n\
             \x20   label: 名称\n\
             \x20   type: text\n\
             \x20   required: true\n\
             \x20 - key: PASSWORD\n\
             \x20   label: 口令\n\
             \x20   type: password\n\
             \x20   required: true\n\
             ports: [\"${PORT}\"]\n",
        )
    }

    #[test]
    fn json_accepts_scalars_and_rejects_nesting() {
        let m = parse_json(r#"{"PORT":"8080","FLAG":true,"N":7}"#).unwrap();
        assert_eq!(m["PORT"], "8080");
        assert_eq!(m["FLAG"], "true");
        assert_eq!(m["N"], "7");
        assert!(parse_json("").unwrap().is_empty());
        assert!(parse_json("[]").is_err());
        assert!(parse_json(r#"{"X":[1]}"#).is_err());
        assert!(parse_json(r#"{"X":null}"#).is_err());
        assert!(parse_json("{oops").is_err());
    }

    #[test]
    fn unknown_and_missing_required_parameters_are_rejected() {
        let m = basic();
        let provided = BTreeMap::from([
            ("PORT".to_string(), "8080".to_string()),
            ("NAME".to_string(), "x".to_string()),
            ("PASSWORD".to_string(), "Secret-Pass-123".to_string()),
            ("EXTRA".to_string(), "1".to_string()),
        ]);
        assert!(resolve(&m, &provided).unwrap_err().contains("EXTRA"));

        let missing = BTreeMap::from([
            ("PORT".to_string(), "8080".to_string()),
            ("NAME".to_string(), "x".to_string()),
        ]);
        assert!(resolve(&m, &missing).unwrap_err().contains("PASSWORD"));
    }

    #[test]
    fn defaults_fill_optional_parameters() {
        let m = manifest(
            "params:\n  - key: PORT\n    label: 端口\n    type: port\n    default: 9000\n\
             ports: [\"${PORT}\"]\n",
        );
        let values = resolve(&m, &BTreeMap::new()).unwrap();
        assert_eq!(values["PORT"], "9000");
    }

    #[test]
    fn port_bounds_are_enforced() {
        let m = basic();
        for bad in ["0", "65536", "8080.5", "abc"] {
            let provided = BTreeMap::from([
                ("PORT".to_string(), bad.to_string()),
                ("NAME".to_string(), "x".to_string()),
                ("PASSWORD".to_string(), "Secret-Pass-123".to_string()),
            ]);
            assert!(resolve(&m, &provided).is_err(), "{bad}");
        }
    }

    #[test]
    fn password_charset_and_length_are_enforced() {
        let m = basic();
        for bad in [
            "short",
            "with space here",
            "quote'inside",
            "dollar$inside",
            &"x".repeat(65),
        ] {
            let provided = BTreeMap::from([
                ("PORT".to_string(), "8080".to_string()),
                ("NAME".to_string(), "x".to_string()),
                ("PASSWORD".to_string(), bad.to_string()),
            ]);
            assert!(resolve(&m, &provided).is_err(), "{bad}");
        }
        let good = "Aa1!@#%^&*()_+-=".repeat(2);
        let provided = BTreeMap::from([
            ("PORT".to_string(), "8080".to_string()),
            ("NAME".to_string(), "x".to_string()),
            ("PASSWORD".to_string(), good),
        ]);
        assert!(resolve(&m, &provided).is_ok());
    }

    #[test]
    fn text_charset_rejects_yaml_metacharacters() {
        let m = basic();
        for bad in ["a b", "a\nb", "a:b", "a#b", "a'b", "a$b"] {
            let provided = BTreeMap::from([
                ("PORT".to_string(), "8080".to_string()),
                ("NAME".to_string(), bad.to_string()),
                ("PASSWORD".to_string(), "Secret-Pass-123".to_string()),
            ]);
            assert!(resolve(&m, &provided).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn bool_and_number_are_normalized() {
        let m = manifest(
            "params:\n  - key: FLAG\n    label: 开关\n    type: bool\n  - key: N\n    label: 数量\n    type: number\n    min: 1\n    max: 9\n",
        );
        let provided = BTreeMap::from([
            ("FLAG".to_string(), "YES".to_string()),
            ("N".to_string(), "7".to_string()),
        ]);
        let values = resolve(&m, &provided).unwrap();
        assert_eq!(values["FLAG"], "true");
        assert_eq!(values["N"], "7");
        let bad = BTreeMap::from([
            ("FLAG".to_string(), "maybe".to_string()),
            ("N".to_string(), "7".to_string()),
        ]);
        assert!(resolve(&m, &bad).is_err());
        let out = BTreeMap::from([
            ("FLAG".to_string(), "no".to_string()),
            ("N".to_string(), "10".to_string()),
        ]);
        assert!(resolve(&m, &out).is_err());
    }

    #[test]
    fn select_only_accepts_declared_values() {
        let m = manifest(
            "params:\n  - key: MODE\n    label: 模式\n    type: select\n    values: [fast, safe]\n",
        );
        let ok = BTreeMap::from([("MODE".to_string(), "safe".to_string())]);
        assert_eq!(resolve(&m, &ok).unwrap()["MODE"], "safe");
        let bad = BTreeMap::from([("MODE".to_string(), "turbo".to_string())]);
        assert!(resolve(&m, &bad).is_err());
    }

    #[test]
    fn generated_passwords_have_the_right_length_and_charset() {
        for len in [12, 32, 64] {
            let p = generate_password(len).unwrap();
            assert_eq!(p.chars().count(), len);
            assert!(p.chars().all(|c| PASSWORD_CHARSET.contains(c)), "{p}");
        }
        assert!(generate_password(11).is_err());
        assert!(generate_password(65).is_err());
        let a = generate_password(24).unwrap();
        let b = generate_password(24).unwrap();
        assert_ne!(a, b, "两次生成不该相同");
    }

    #[test]
    fn ports_are_rendered_and_duplicates_rejected() {
        let m = basic();
        let values = BTreeMap::from([("PORT".to_string(), "8080".to_string())]);
        assert_eq!(ports_of(&m, &values).unwrap(), vec![8080]);
        let dup = manifest(
            "params:\n  - key: A\n    label: A\n    type: port\n    default: 80\n  - key: B\n    label: B\n    type: port\n    default: 80\nports: [\"${A}\", \"${B}\"]\n",
        );
        assert!(ports_of(&dup, &BTreeMap::new()).is_err());
    }

    #[test]
    fn port_defaults_tolerate_missing_required_secrets() {
        let m = basic();
        assert_eq!(port_defaults(&m), vec![8080]);
    }

    #[test]
    fn env_values_reads_quoted_and_bare_values() {
        let text = "# c\nAPP_DATA_DIR='/x y'\nPORT='8080'\nPLAIN=abc\nEMPTY=''\n";
        let v = env_values(text);
        assert_eq!(v["APP_DATA_DIR"], "/x y");
        assert_eq!(v["PORT"], "8080");
        assert_eq!(v["PLAIN"], "abc");
        assert_eq!(v["EMPTY"], "");
    }
}
