//! wasm32 导出层：只做 `JsValue` 转换，规则都在 `highlight` / `buffer` 里。
//!
//! 编译命令见 crate README；wasm-pack 会生成 `web-next/src/wasm/editor/` 下的
//! JS 胶水、`.d.ts` 与 `.wasm` 产物。

use wasm_bindgen::prelude::*;

use crate::buffer::EditorBuffer as CoreEditorBuffer;
use crate::highlight::highlight_text;

/// 返回 `HighlightLine[]`：每行 `{ tokens: [{ text, scope, color }] }`。
///
/// 未知语言返回纯文本 token；前端加载失败时自行回退 Shiki。
#[wasm_bindgen]
pub fn highlight(text: &str, language: &str) -> JsValue {
    let lines = highlight_text(text, language);
    serde_wasm_bindgen::to_value(&lines).unwrap_or(JsValue::NULL)
}

/// Phase 2 自绘编辑器的文档缓冲，现在是 ropey 的最小外壳。
#[wasm_bindgen]
pub struct EditorBuffer {
    inner: CoreEditorBuffer,
}

#[wasm_bindgen]
impl EditorBuffer {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self {
            inner: CoreEditorBuffer::new(),
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.inner.set_text(text);
    }

    pub fn get_text(&self) -> String {
        self.inner.get_text()
    }

    pub fn line_count(&self) -> usize {
        self.inner.line_count()
    }

    /// 0 基行号；越界返回 `undefined`。
    pub fn line_at(&self, line: usize) -> Option<String> {
        self.inner.line_at(line)
    }
}

impl Default for EditorBuffer {
    fn default() -> Self {
        Self::new()
    }
}
