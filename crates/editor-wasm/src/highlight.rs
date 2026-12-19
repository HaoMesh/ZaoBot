//! 语法高亮核心：syntect 解析 + 按行 token 序列化。
//!
//! 前端只需要“每行若干段文本 + scope”，不必理解 syntect。未知语言一律
//! 退回纯文本，不抛错；单行解析失败也整体退回纯文本，保证预览永远有内容。

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Serialize;
use syntect::highlighting::{Highlighter, Theme, ThemeSet};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxSet};

/// 一行里的一个 token。
///
/// - `scope`：syntect 作用域串，例如 `keyword.control.rust`，前端据此映射主题色；
/// - `color`：当前主题解析出的 RGB（`#rrggbb`），留给 Phase 2 canvas 自绘使用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HighlightToken {
    pub text: String,
    pub scope: String,
    pub color: Option<String>,
}

/// 一行；空行用空 `tokens` 表示，行号由数组下标给出。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HighlightLine {
    pub tokens: Vec<HighlightToken>,
}

const THEME_NAME: &str = "base16-ocean.dark";

fn syntax_set() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        let themes = ThemeSet::load_defaults();
        themes
            .themes
            .get(THEME_NAME)
            .or_else(|| themes.themes.values().next())
            .expect("syntect default theme set is empty")
            .clone()
    })
}

/// 预览支持的语言别名。返回扩展名候选与语法名候选；两边都找不到就是未知语言。
fn syntax_candidates(language: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    let key = language.trim().to_ascii_lowercase();
    let pair: (&'static [&'static str], &'static [&'static str]) = match key.as_str() {
        "rust" | "rs" => (&["rs"], &["Rust"]),
        "js" | "javascript" | "mjs" | "cjs" | "jsx" => (&["js"], &["JavaScript"]),
        // syntect 默认语法集没有 TypeScript；先复用 JavaScript 语法。
        // 关键字/字符串/注释能正确着色，类型注解按普通标识符处理。
        "ts" | "typescript" | "tsx" => (
            &["ts", "tsx", "js"],
            &["TypeScript", "TypeScript (TSX)", "JavaScript"],
        ),
        "json" | "jsonc" => (&["json"], &["JSON"]),
        "yaml" | "yml" => (&["yaml", "yml"], &["YAML"]),
        "md" | "markdown" | "mdx" => (&["md", "markdown"], &["Markdown"]),
        "sh" | "shell" | "bash" | "zsh" => (
            &["sh", "bash"],
            &["Shell-Unix-Generic", "Bourne Again Shell (bash)"],
        ),
        _ => return None,
    };
    Some(pair)
}

/// 前端预览白名单：rust / js / ts / json / yaml / markdown / shell。
pub fn supported_language(language: &str) -> bool {
    syntax_candidates(language).is_some()
}

fn find_syntax<'a>(
    set: &'a SyntaxSet,
    language: &str,
) -> Option<&'a syntect::parsing::SyntaxReference> {
    let (extensions, names) = syntax_candidates(language)?;
    for extension in extensions {
        if let Some(syntax) = set.find_syntax_by_extension(extension) {
            return Some(syntax);
        }
    }
    for name in names {
        if let Some(syntax) = set
            .syntaxes()
            .iter()
            .find(|syntax| syntax.name.eq_ignore_ascii_case(name))
        {
            return Some(syntax);
        }
    }
    None
}

/// 按显示行切分：不把末尾换行算成额外空行，CRLF 的 `\r` 不进入 token。
fn display_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return vec![""];
    }
    let mut lines: Vec<&str> = text.split('\n').collect();
    if text.ends_with('\n') {
        lines.pop();
    }
    lines
        .into_iter()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn plain_lines(text: &str) -> Vec<HighlightLine> {
    display_lines(text)
        .into_iter()
        .map(|line| HighlightLine {
            tokens: if line.is_empty() {
                Vec::new()
            } else {
                vec![HighlightToken {
                    text: line.to_string(),
                    scope: String::new(),
                    color: None,
                }]
            },
        })
        .collect()
}

fn color_hex(color: syntect::highlighting::Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

fn scope_name(stack: &ScopeStack, cache: &mut HashMap<Scope, String>) -> String {
    let Some(scope) = stack.as_slice().last().copied() else {
        return String::new();
    };
    cache
        .entry(scope)
        .or_insert_with(|| scope.build_string())
        .clone()
}

/// 把文本切成按行 token。未知语言/解析失败时返回纯文本行，永不 panic。
pub fn highlight_text(text: &str, language: &str) -> Vec<HighlightLine> {
    let Some(syntax) = find_syntax(syntax_set(), language) else {
        return plain_lines(text);
    };

    let mut parse_state = ParseState::new(syntax);
    let mut stack = ScopeStack::new();
    let highlighter = Highlighter::new(theme());
    let mut scopes = HashMap::new();
    let mut lines = Vec::new();

    for line in display_lines(text) {
        let operations = match parse_state.parse_line(line, syntax_set()) {
            Ok(operations) => operations,
            Err(_) => return plain_lines(text),
        };

        let mut tokens = Vec::new();
        let mut cursor = 0usize;
        let mut emit = |end: usize, stack: &ScopeStack, tokens: &mut Vec<HighlightToken>| {
            if end <= cursor {
                return;
            }
            let style = highlighter.style_for_stack(stack.as_slice());
            tokens.push(HighlightToken {
                text: line[cursor..end].to_string(),
                scope: scope_name(stack, &mut scopes),
                color: Some(color_hex(style.foreground)),
            });
            cursor = end;
        };

        for (offset, operation) in operations {
            let offset = offset.min(line.len());
            emit(offset, &stack, &mut tokens);
            if stack.apply(&operation).is_err() {
                return plain_lines(text);
            }
        }
        emit(line.len(), &stack, &mut tokens);

        lines.push(HighlightLine { tokens });
    }

    lines
}

#[cfg(test)]
mod tests {
    use super::{highlight_text, supported_language};

    fn line_text(line: &super::HighlightLine) -> String {
        line.tokens
            .iter()
            .map(|token| token.text.as_str())
            .collect()
    }

    fn all_text(lines: &[super::HighlightLine]) -> String {
        lines.iter().map(line_text).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn rust_has_one_entry_per_display_line() {
        let source = "fn main() {\n    println!(\"hi\");\n}\n";
        let lines = highlight_text(source, "rust");
        assert_eq!(lines.len(), 3);
        assert_eq!(all_text(&lines), source.trim_end_matches('\n'));
        assert!(lines.iter().any(|line| line.tokens.len() > 1));
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.tokens)
                .any(|token| !token.scope.is_empty()),
            "Rust 至少应解析出一个非空 scope"
        );
    }

    #[test]
    fn empty_text_is_one_empty_line() {
        let lines = highlight_text("", "rust");
        assert_eq!(lines.len(), 1);
        assert!(lines[0].tokens.is_empty());
    }

    #[test]
    fn unknown_language_is_plain_text() {
        let lines = highlight_text("hello\n世界", "definitely-not-a-language");
        assert_eq!(lines.len(), 2);
        assert_eq!(all_text(&lines), "hello\n世界");
        for line in &lines {
            assert!(line.tokens.iter().all(|token| token.scope.is_empty()));
            assert!(line.tokens.iter().all(|token| token.color.is_none()));
        }
    }

    #[test]
    fn crlf_does_not_leave_carriage_returns_or_extra_lines() {
        let lines = highlight_text("one\r\ntwo\r\n", "shell");
        assert_eq!(lines.len(), 2);
        assert_eq!(all_text(&lines), "one\ntwo");
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.tokens)
                .all(|token| !token.text.contains('\r'))
        );
    }

    #[test]
    fn trailing_newline_does_not_add_an_empty_line() {
        let lines = highlight_text("a\n\n", "json");
        assert_eq!(lines.len(), 2);
        assert_eq!(all_text(&lines), "a\n");
    }

    #[test]
    fn preview_languages_are_supported() {
        for language in ["rust", "js", "ts", "json", "yaml", "markdown", "shell"] {
            assert!(supported_language(language), "{language} 应受支持");
        }
        assert!(!supported_language("plaintext"));
        assert!(!supported_language(""));
    }

    #[test]
    fn each_preview_language_reconstructs_its_source() {
        let samples = [
            ("rust", "fn main() { println!(\"hi\"); }"),
            ("js", "const value = 42;"),
            ("ts", "const value: number = 42;"),
            ("json", "{\"a\": [1, true] }"),
            ("yaml", "name: zaobot\nitems:\n  - one"),
            ("markdown", "# Title\n\n- item"),
            ("shell", "#!/bin/sh\necho \"hi\""),
        ];
        for (language, source) in samples {
            let lines = highlight_text(source, language);
            assert_eq!(all_text(&lines), source, "{language} 的 token 文本应可还原");
            assert!(
                lines
                    .iter()
                    .flat_map(|line| &line.tokens)
                    .any(|token| !token.scope.is_empty()),
                "{language} 应至少解析出一个非空 scope"
            );
        }
    }
}
