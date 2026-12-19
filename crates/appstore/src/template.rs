//! `${KEY}` 占位符替换。compose、ports、healthcheck 共用同一套语法。
//!
//! 只认 `${KEY}`：`[A-Z0-9_]`，不允许 `${KEY:-default}`、`$KEY`、`$$`。
//! 未知 key 直接报错——静默保留一个未替换的 `${...}` 会让 `docker compose`
//! 在运行时才报「变量未设置」，而那时文件和容器可能已经落地了。

use std::collections::BTreeMap;

pub(crate) fn substitute(
    template: &str,
    vars: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after
            .find('}')
            .ok_or_else(|| format!("占位符未闭合：`${{{after}`"))?;
        let key = &after[..end];
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            return Err(format!(
                "占位符 `${{{key}}}` 不合法：只允许 [A-Z0-9_] 形式的 key"
            ));
        }
        let value = vars
            .get(key)
            .ok_or_else(|| format!("引用了未声明的占位符 `{key}`"))?;
        out.push_str(value);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("PORT".to_string(), "8080".to_string()),
            ("PASSWORD".to_string(), "Abc-123".to_string()),
        ])
    }

    #[test]
    fn substitutes_every_occurrence() {
        let out = substitute("a ${PORT} b ${PORT} c", &vars()).unwrap();
        assert_eq!(out, "a 8080 b 8080 c");
    }

    #[test]
    fn leaves_unrelated_dollar_text_alone() {
        let out = substitute("price $5 and ${PORT}", &vars()).unwrap();
        assert_eq!(out, "price $5 and 8080");
    }

    #[test]
    fn rejects_unknown_and_malformed_placeholders() {
        for tpl in ["${MISSING}", "${lower}", "${}", "${PORT:-80}", "${UNCLOSED"] {
            assert!(substitute(tpl, &vars()).is_err(), "{tpl}");
        }
    }
}
