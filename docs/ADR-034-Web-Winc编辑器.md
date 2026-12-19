# ADR-034：Web Winc 编辑器

- 状态：已采纳（第三阶段：CodeMirror 6，1.10.14 已部署生产）
- 日期：2026-12-02（2026-12-03 迁移到 CodeMirror 6）
- 关联：ADR-023（前端 v2）、ADR-029（WASM 编辑核心）、ADR-033（系统应用管理页）

> **2026-12-03 迁移完成**：编辑内核已从 textarea + 透明 Shiki 覆盖层换成
> **CodeMirror 6**。`EditorView` 挂在文件编辑区的 ShadowRoot 内，`style-mod`
> 使用 `CSSStyleSheet` + `adoptedStyleSheets`，不创建 `<style>`，Strict CSP
> 不需要放宽。真实面板（`style-src 'self'`）下实测 ShadowRoot 内 `<style>=0`、
> `document` 内 `<style>=0`、`adoptedStyleSheets=1`、无 CSP 控制台错误；
> 输入/保存/查找/跳行均通过。主题色值全部落在 `src/styles/globals.css` 的
> `--cm-*` token，源码不写十六进制。
>
> **2026-12-03 spike**：`EditorView` 挂到 ShadowRoot 后，`style-mod` 使用
> `CSSStyleSheet` + `adoptedStyleSheets`，不创建 `<style>`，无需改 CSP/nonce/patch。
> 详见 `docs/spike/CodeMirror6-CSP-spike.md`。

## 背景

文件页已有文件树、标签页、编辑/预览、查找替换、跳行、保存全部与状态栏。用户要求参照
Winc（Rust + CPUI 的桌面编辑器）继续实现一个 Web 版本，并先指出代码高亮不完整。

## 决策（第一阶段，已被第三阶段取代）

### 1. 编辑器内核（历史）

- 继续使用 **textarea + 透明高亮覆盖层**，不引入 CodeMirror/Monaco：它们的 style-mod
  会注入内联 `<style>`，在 Strict CSP（style-src 'self'）下被拒。
- Shiki 按语言动态 `import()`，主 chunk 不包含语法；加载失败退化为纯文本。
- 高亮覆盖层与 textarea 共用字号/行高/Tab 宽度；自动换行、大文件（>20 万字符）、
  IME 组字时临时关闭覆盖层。

### 2. 语言覆盖

在原有 ts/tsx/js/jsx/json/bash/yaml/rust/nginx 之外增加：

`markdown`、`html`、`xml`、`css`、`scss`、`php`、`python`、`go`、`sql`、`toml`、
`ini`、`dockerfile`、`makefile`。

按扩展名/固定文件名映射；`Dockerfile`、`Makefile`、`php.ini` 单独识别。

### 3. Winc 风格交互

- 文件树（懒加载）、多标签页、未保存标记、关闭确认；
- 查找/替换、跳行、Tab/Shift+Tab 缩进、自动缩进、保存全部；
- 字号、自动换行、行号、语法高亮、Tab 宽度设置持久化；
- Markdown/代码/图片预览；
- **会话恢复**：localStorage 恢复标签、活动标签、固定标签；
- **标签固定/拖拽排序**：固定标签不能直接关闭，可拖拽调整顺序；
- **自动括号/引号与括号匹配**：输入成对符号自动补全，光标在括号上时状态栏显示配对位置；
- **格式化**：`POST /api/files/format` 固定 formatter 白名单（JSON 内置、rustfmt、gofmt、
  Prettier、black/ruff）；设置菜单可格式化文档或选区；formatter 缺失返回 501，不自动安装；
- **编辑器主题**：github / one-dark-pro / solarized-light / solarized-dark / monokai，
  持久化；主题同时切换编辑器背景与语法颜色；
- **富预览**：图片/SVG 缩放、滚轮、拖动、适应窗口；PDF 默认内嵌（后端 `inline=1`），
  Office/LaTeX 明确不支持内联并给下载入口；Mermaid/数学公式不渲染；
- 文件工作区可拖动/缩放/网页全屏，默认 1120×800，窄屏接近全屏。

> **2026-12-03 精简**：移除快速打开（Ctrl/Cmd+P）、项目内容搜索（Ctrl/Cmd+Shift+F）、
> 命令面板（Ctrl/Cmd+Shift+P）、左右分屏与最近文件记录；后端
> `/files/content-search` 同步删除。保留文件树、标签、查找替换、跳行、保存全部、
> 格式化、预览、历史版本、主题和设置。

## 决策（第三阶段：CodeMirror 6，2026-12-03）

### 1. 内核与 CSP

- `editor.tsx` 的编辑区改为 `CodeMirrorEditor`（`codemirror-editor.tsx`）：
  `host.attachShadow({mode:'open'})` 内创建 `EditorView`。CM6 的 `style-mod`
  检测到 ShadowRoot 没有 `head` 后改用构造样式表，绕开 `style-src 'self'`。
- 不使用 nonce、不 patch `style-mod`、不放开 CSP，也不把样式内联到页面。
- ShadowRoot 只包编辑器。查找/替换条、跳行条、状态栏、保存/冲突/预览/历史版本
  仍在 React 页面内，业务层与后端接口不变。
- CM6 核心按文件页路由懒加载；各语言包再按语言 `import()`，未知语言回退纯文本。

### 2. 编辑能力

- 行号、代码折叠、括号匹配/自动闭合、自动缩进、多光标、矩形选择、撤销/重做；
- Tab/Shift+Tab、Enter 自动缩进、Alt+↑/↓ 移行、Ctrl/Cmd+D 复制行、
  Ctrl/Cmd+/ 注释、Ctrl/Cmd+F 查找、Ctrl/Cmd+G 跳行；
- 主题 github / one-dark-pro / solarized-light / solarized-dark / monokai
  同时切换编辑器背景、前景、选区、活动行、光标与语法 token；
- 字号、自动换行、行号、语法高亮、Tab 宽度设置继续持久化，并通过 CM6
  Compartment 原地重配置，不销毁编辑状态；
- 只读文件通过 `EditorState.readOnly` + `contenteditable=false` 双重限制。

### 3. 与现有功能的边界

- 保存、409 冲突、再认证、原子写、备份、历史恢复、预览、标签草稿、
  保存全部均由原业务层处理，迁移未改这些路径。
- 自研查找/替换与跳行条保留（中文界面、与状态栏联动）；匹配通过 CM6 选区
  显示和滚动，替换/全部替换走 CM6 事务，保留撤销历史。
- 超过 2 MB、二进制、非 UTF-8 仍只读；图片/PDF 预览路径不变。

### 4. 主题色与设计 token

- CM6 主题的五套配色全部放进 `src/styles/globals.css` 的 `--cm-*` token；
  `codemirror-editor.tsx` 只引用 `var(--cm-*)`，通过源码颜色守卫。
- ShadowRoot 继承宿主元素上的 CSS 自定义属性，因此 token 在 Shadow DOM 内可用。

## 暂不包含（后续阶段）

- Vim 模式、代码片段（snippets）；
- Git diff/stage/blame、提交图；
- Go to definition / find usages（需要语言服务器或索引）；
- GB 级大文件虚拟化（当前 >2 MB 只读）；
- Mermaid/数学公式渲染；
- Office/Word/Excel 内联渲染（只提供下载/打开）；
- 终端不属于 Web Winc，后续由 ZaoBot 单独实现，不嵌入文件管理器。

## 已知限制

- 编辑器不再提供左右分屏；同一文件仍只允许一个编辑器实例。
- 编辑器的无障碍树位于 ShadowRoot 内；自动化测试通过 `editorViewFor()` 取底层
  `EditorView`，真实读屏依赖浏览器的 Shadow DOM 支持。
- 格式化依赖宿主机已安装对应 formatter；选区格式化对 Rust/Go 等不支持片段的 formatter 会失败并提示。
- PDF 内嵌仍受浏览器 PDF 查看器限制；Office/LaTeX 不做假渲染。
- CM6 核心随文件页懒加载，语言包按语言再拆分；首次打开某语言会有一次 chunk 加载。

## 后果

- 编辑器具备行号、折叠、多光标、括号匹配、括号自动闭合、自动缩进与完整撤销历史；
  这些能力不再由自研 textarea 逻辑维护。
- 保持 Strict CSP 与无外部请求；CM6 不进首屏，文件页路由按需加载。
- 主题同时控制编辑区背景与 token，浅色页面选深色主题也不会再出现低对比度。
- 旧的 `editor-highlight.tsx` 与 `.editor-highlight-input` 样式已删除，避免两套内核并存。
