# editor-wasm

文件工作区的 Rust/WASM 编辑核心（Phase 1）。它只负责两件事：

- `highlight(text, language)`：把文本切成按行 token（`text` + `scope` + 主题 RGB）；
- `EditorBuffer`：基于 [ropey](https://crates.io/crates/ropey) 的文档缓冲，
  `set_text` / `get_text` / `line_count` / `line_at`。

语法解析用 [syntect](https://crates.io/crates/syntect)，启用 `default-fancy`
（纯 Rust `fancy-regex`），**不要**启用 `onig`：onig 带 C 依赖，wasm32 编译不过。
支持 rust / js / ts / json / yaml / markdown / shell，未知语言退回纯文本。

已知限制：syntect 默认语法集没有 TypeScript 语法，`ts` 先复用 JavaScript
语法（关键字/字符串/注释正确，类型注解按普通标识符处理）。TSX 预览因此继续
由前端 Shiki 负责，不进入 WASM 路径。

这是 Phase 1 的“缓冲 + 高亮”，不是完整的 Winc 式自绘编辑器；canvas 渲染、
编辑事务与增量高亮留到 Phase 2。

## 原生测试

```bash
cargo test -p editor-wasm
```

核心逻辑不依赖 wasm-bindgen，Windows/Linux 原生目标直接可跑。

## 生成 wasm 产物

前提：

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-pack
```

重新生成（在仓库根目录）：

```bash
cd crates/editor-wasm
wasm-pack build --target web --out-dir ../../web-next/src/wasm/editor --release
```

或者：

```bash
cd web-next
npm run build:wasm
```

如果构建机无法下载 wasm-pack 自带/所需的 wasm-bindgen 二进制（离线或镜像
环境），用 `wasm-bindgen-cli` 走同一条链：

```bash
rustup target add wasm32-unknown-unknown
cargo install wasm-bindgen-cli --version 0.2.130 --locked

cargo build -p editor-wasm --target wasm32-unknown-unknown --release
wasm-bindgen --target web --typescript \
  --out-dir web-next/src/wasm/editor --out-name editor_wasm \
  target/wasm32-unknown-unknown/release/editor_wasm.wasm
```

产物（`web-next/src/wasm/editor/`：`editor_wasm.js`、`editor_wasm.d.ts`、
`editor_wasm_bg.wasm` 等）需要提交。普通 `npm run build` 不做 Rust 构建，
也不要求本机安装 wasm-pack。

## CSP

Strict CSP 的 `script-src 'self'` 不包含 `'wasm-unsafe-eval'`。浏览器是否允许
实例化 WASM 由 CSP 决定；前端 `src/lib/editor-wasm.ts` 把加载/实例化失败
统一降级为 `null`，预览继续使用原有 Shiki 高亮。CSP 本身不在本阶段修改。

实测（2026-11-29，Chrome 158.0.8127.37，响应头用 `http_guard.rs` 的 Strict
CSP 原文）：`WebAssembly.instantiateStreaming` 直接抛 `CompileError`，提示
`'unsafe-eval' is not an allowed source`；把 `script-src` 临时改为
`'self' 'wasm-unsafe-eval'` 后同一产物可正常返回 token。因此当前生产 CSP 下
该能力保持休眠，预览走 Shiki。

另有构建期开关：设置 `VITE_EDITOR_WASM=off` 后前端完全不尝试 WASM（同样走
Shiki），便于在不改 CSP 的前提下彻底关闭这个可选能力。
