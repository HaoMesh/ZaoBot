//! 文档缓冲：Phase 1 只包住 ropey，先把读写与行访问定下来。
//!
//! 不在这里做编辑事务、撤销栈或增量高亮；那些是 Phase 2 自绘编辑器的内容。
//! 行号一律 **0 基**，`line_at` 返回不含行尾的文本。

use ropey::Rope;

#[derive(Debug, Clone, Default)]
pub struct EditorBuffer {
    rope: Rope,
}

impl EditorBuffer {
    pub fn new() -> Self {
        Self { rope: Rope::new() }
    }

    pub fn from_text(text: &str) -> Self {
        Self {
            rope: Rope::from_str(text),
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.rope = Rope::from_str(text);
    }

    pub fn get_text(&self) -> String {
        self.rope.to_string()
    }

    /// ropey 的行数：空文档是 1 行；以 `\n` 结尾时最后一行是空行。
    pub fn line_count(&self) -> usize {
        self.rope.len_lines()
    }

    /// 0 基行号；去掉 `\n` 与 `\r\n` 行尾。越界返回 `None`。
    pub fn line_at(&self, line: usize) -> Option<String> {
        if line >= self.rope.len_lines() {
            return None;
        }
        let mut text = self.rope.line(line).to_string();
        if text.ends_with('\n') {
            text.pop();
            if text.ends_with('\r') {
                text.pop();
            }
        }
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::EditorBuffer;

    #[test]
    fn empty_buffer_has_one_empty_line() {
        let buffer = EditorBuffer::new();
        assert_eq!(buffer.line_count(), 1);
        assert_eq!(buffer.line_at(0).as_deref(), Some(""));
        assert_eq!(buffer.line_at(1), None);
    }

    #[test]
    fn set_and_get_text_round_trips() {
        let mut buffer = EditorBuffer::from_text("one\ntwo");
        assert_eq!(buffer.get_text(), "one\ntwo");

        buffer.set_text("替换\n内容\n");
        assert_eq!(buffer.get_text(), "替换\n内容\n");
        assert_eq!(buffer.line_count(), 3);
        assert_eq!(buffer.line_at(0).as_deref(), Some("替换"));
        assert_eq!(buffer.line_at(2).as_deref(), Some(""));
    }

    #[test]
    fn line_at_strips_crlf_and_is_zero_based() {
        let buffer = EditorBuffer::from_text("alpha\r\nbeta\r\n");
        assert_eq!(buffer.line_count(), 3);
        assert_eq!(buffer.line_at(0).as_deref(), Some("alpha"));
        assert_eq!(buffer.line_at(1).as_deref(), Some("beta"));
        assert_eq!(buffer.line_at(2).as_deref(), Some(""));
        assert_eq!(buffer.line_at(3), None);
    }
}
