//! Rust/WASM 编辑核心（Phase 1）。
//!
//! 这个 crate 只有两件事：
//!
//! 1. `highlight`：把一份文本文档切成**按行组织的 token**，交给前端渲染，
//!    或留给 Phase 2 的 canvas 自绘渲染器。
//! 2. `EditorBuffer`：基于 ropey 的文档缓冲，先提供最简单的
//!    set/get/line_count/line_at，后续增删改查都从这里长。
//!
//! 核心逻辑不依赖 wasm-bindgen，`cargo test -p editor-wasm` 在原生目标上
//! 就能跑；wasm 导出层（`wasm.rs`）只在 wasm32 目标编译。

pub mod buffer;
pub mod highlight;

pub use buffer::EditorBuffer;
pub use highlight::{HighlightLine, HighlightToken, highlight_text, supported_language};

#[cfg(target_arch = "wasm32")]
mod wasm;

#[cfg(target_arch = "wasm32")]
pub use wasm::{EditorBuffer as WasmEditorBuffer, highlight};
