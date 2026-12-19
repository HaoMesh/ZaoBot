# U-01 UI 视觉对齐 KunPanel（只改 token 与外观）

> 上线冲刺（ADR-022 决策七）。参考项目：KunPanel（MIT，https://gitee.com/NEXAB/kunpanel ），
> 只借鉴视觉 token 与版式，不复制源码。
> 先读：`docs/前端-设计系统.md`（全文）、`docs/ADR-012-前端重构.md`、
> `crates/server/web/assets/css/tokens.css`、`base.css`、`layout.css`、`components.css`。

## 做到什么

把现有界面从「橄榄灰 + 深蓝 + 小圆角」调整为 KunPanel 的「浅灰蓝底 + 明亮蓝 +
大圆角卡片 + 轻阴影」观感。**只改视觉，不改信息架构、不改页面逻辑、不改路由与文案。**

## 可改文件

```
crates/server/web/assets/css/tokens.css
crates/server/web/assets/css/base.css
crates/server/web/assets/css/layout.css
crates/server/web/assets/css/components.css
docs/前端-设计系统.md                同步 token 表与对比度结论
crates/server/web-tests/**           仅当测试硬编码了旧 token 值/对比度期望
dist/verify/u-01/**                  截图与说明
```

不许碰：任何 `.js`（页面逻辑、路由、组件结构）、`*.rs`、`scripts/**`、`kit*.html` 的结构。
如果发现某个视觉目标必须改 JS/DOM 才能达成，写进回复，不要改。

## 目标 token（参考值，允许为对比度微调）

### 浅色

| token | 目标 | 说明 |
|---|---|---|
| `--bg-app` | `#F8F9FC` | 应用底色 |
| `--bg-sheet` | `#FFFFFF` | 卡片/面板 |
| `--bg-sunken` | `#F1F4F9` | 凹陷区 |
| `--bg-raised` | `#FFFFFF` | 浮层 |
| `--line` | `#E2E8F0` | 常规边框 |
| `--line-strong` | `#94A3B8` | 强边框（仍需 ≥3:1） |
| `--ink` | `#1A202C` | 正文 |
| `--ink-2` | `#4A5568` | 次级 |
| `--ink-3` | `#718096` | 弱 |
| `--accent` | `#4F6EF2` | 主色（KunPanel 同款） |
| `--accent-hover` | `#3D5CE0` | |
| `--accent-press` | `#364FC7` | |
| `--accent-soft` | `#EEF1FD` | |
| `--accent-line` | `#A9B8F4` | |
| `--on-accent` | `#FFFFFF` | **必须验证对 accent 的对比度** |
| `--ok` | `#16A34A` | 成功 |
| `--ok-soft` | `#F0FDF4` | |
| `--warn` | `#D97706` | 警告 |
| `--warn-soft` | `#FFFBEB` | |
| `--danger` | `#DC2626` | 危险 |
| `--danger-soft` | `#FEF2F2` | |
| `--muted` | `#64748B` | |
| `--muted-soft` | `#F1F5F9` | |

### 圆角、阴影、尺寸

| token | 目标 |
|---|---|
| `--r-control` | `8px` |
| `--r-sheet` | `12px` |
| `--w-nav` | `232px` |
| 新增 `--shadow-card` | `0 1px 2px rgba(15,23,42,.05), 0 1px 6px rgba(15,23,42,.04)` |
| `--shadow-overlay` | `0 12px 28px rgba(15,23,42,.10), 0 4px 10px rgba(15,23,42,.05)` |

- 卡片（`.card`/`.sheet` 等现有容器类）使用 `--shadow-card`；表格与分段容器可保持边框、
  不加阴影，避免「处处浮起」
- 顶栏高度、间距可保持现状；不要为了像 KunPanel 而压缩触控目标（现有 `--h-touch: 40px` 不动）

### 深色

保留现有深色模式的对比度结论，只把 accent 家族调整为与浅色同一色相：
`--accent` 可用 `#8EA6F8`、`--accent-soft: #1C2647`、`--on-accent: #0C1433`，
并按 §2.2.1 重新验证。深色背景/文字可沿用现值，不必照搬 KunPanel。

## 对比度与守卫（硬要求）

1. 正文 `--ink` 对 `--bg-sheet` ≥ 7:1；次级 `--ink-2` ≥ 4.5:1；
   `--ink-3` 仅用于非必要信息，仍需 ≥ 4.5:1（现有设计系统口径）
2. `--on-accent` 对 `--accent`：普通文字 ≥ 4.5:1；若实测不足，把 `--accent` 调深
   （例如 `#3D5CE0`）并在回复里说明偏离了参考值
3. `--line-strong` 对 sheet/app 均 ≥ 3:1
4. 继续遵守「除 tokens.css 外不出现十六进制颜色」的守卫；新颜色只能进 token
5. 不得引入外部字体或 CDN；字体栈不变

## 验收

```bash
node scripts/web-test.mjs
```

- 全部绿；若测试里有旧 token 的硬编码期望，只改测试里的期望值，不改断言意图
- 用预览实例（20090）截 light/dark、1440/375 各一张关键页面（总览 + 安全 + Agent），
  存 `dist/verify/u-01/`，文件名 `overview-1440-light.png` 等；截图前校验 `html[data-theme]`
- 控制台零错误；对比度用脚本或 `preview_inspect` 记录数值

## 回复里说明

- 最终采用的颜色与原目标的差异（每一处附对比度数值）
- 卡片阴影应用到了哪些容器类；为什么表格没加
- 深色主题的 accent 选择依据
- 截图清单与预览实例端口
- 是否有必须改 JS 才能达成的目标（有就列出，不要改）
