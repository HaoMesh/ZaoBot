# ADR-029 文件工作区的 Rust/WASM 编辑核心（Phase 1）

- 状态：已采纳（Phase 1，2026-11-29）
- 关联：ADR-016（文件管理）、ADR-023（前端 v2）、ADR-028（Agent 权限模式）

## 1. 背景

文件工作区需要一个真正的代码编辑核心；Monaco/Ace 在 ZaoBot 的 Strict CSP
（`style-src 'self'`）下会注入内联样式被拒；CodeMirror 6 同样会通过
style-mod 注入内联 `<style>`，实测样式失效。用户选择 Rust/WASM 路线。

## 2. 决策

### 2.1 Phase 1：Rust/WASM 文档缓冲 + 语法高亮

- 新增 `crates/editor-wasm`（workspace 成员）：
  - `ropey` 文档缓冲；`syntect`（`default-fancy`，纯 Rust regex，避开 onig）做语法高亮；
  - `wasm-bindgen` 暴露 `highlight(text, language)` 与最小 `EditorBuffer`；
  - 支持 rust/js/ts/json/yaml/markdown/shell，未知语言返回纯文本；TypeScript 复用 JavaScript 语法。
- 产物放在 `web-next/src/lib/editor-wasm/`（`editor_wasm.js` + `.wasm`），
  作为 lib 层可直接懒加载，不违反源码分层守卫；重新生成：
  `cd crates/editor-wasm && wasm-pack build --target web --out-dir ../../web-next/src/lib/editor-wasm --release`。
- React 侧 `lib/editor-wasm.ts` 懒加载 + token 校验；`pages/files/preview.tsx`
  优先用 WASM token，失败/不支持语言回退 Shiki。textarea 编辑器不变。

### 2.2 Strict CSP 实测结论

Strict CSP（`script-src 'self'`）下 `WebAssembly.instantiateStreaming` 会被拒绝，
需要 `script-src 'wasm-unsafe-eval'` 才能启用。**当前不改 CSP**：WASM 高亮保持休眠，
预览自动回退 Shiki。若未来要启用，建议 CSP 增加窄化的 `'wasm-unsafe-eval'`，
并把服务端 `.wasm` 的 MIME 补成 `application/wasm`。

### 2.3 Phase 2（未做）

自绘编辑器（canvas/自定义渲染、增量高亮、编辑事务）需要 Phase 1 的核心先行；
只有 CSP 放宽后才可用。

## 3. 验证

- `cargo test -p editor-wasm` 10/0；clippy -D warnings 通过。
- 前端全量 67 files / 1625 tests、tsc、build 通过（含新增 mock/fallback 测试）。
- Strict CSP 实测：WASM 被拒、回退 Shiki 正常。
