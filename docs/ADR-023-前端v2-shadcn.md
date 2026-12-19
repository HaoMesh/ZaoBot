# ADR-023 前端 v2：React 19 + Vite + Tailwind v4 + shadcn/ui（推翻 ADR-012 的「无构建」）

- 状态：已采纳（2026-11-21，用户直接指示）
- 关联：ADR-012（前端重构，本 ADR 推翻其决策一「保持无构建」与「否决 Vite」）、
  ADR-013（上线基线，CSP/响应头不变）、ADR-007（开发热更新）
- 配套：`docs/前端-设计系统.md`（v1 规范，迁移期仍有效，v2 新建一段）

> **R-18（1.1.0）更新（2026-11-24）：** 本文 §4「路由：`HashRouter` 起步……不要求服务端
> history fallback」已被取代：前端改为 `BrowserRouter`（生产无 basename、Vite dev 用
> `/next`），服务端按 `web-next/src/lib/route-paths.json`（单源，`crates/server/build.rs`
> 嵌入）的 20 条白名单对 clean URL 返回同一 v2 壳；旧 `/#/…` 由客户端 `replaceState`
> 原地迁移，`/legacy/` 壳目标改为 clean URL。仅 GET/HEAD + `Accept: text/html` 命中，
> 未知路径仍 404；缓存/ETag/CSP 与 `/` 一致并加 `Vary: Accept`。本文其余内容与历史
> 决策/发布记录保留原文。

## 0. 实施补充（2026-11-21，对齐官方 shadcn skill 2.x）

- 初始化走 CLI 模板与 preset：`shadcn init --template vite`（或先建 Vite 工程再 init），
  preset 从 nova / vega / maia / lyra / mira / luma 里选最接近现有主色的一套；`components.json` 入库。
- 组件库底座选 **radix**（`--base radix`）：与 AI 元素、社区文档一致；Base UI 留作以后评估。
- 聊天界面用 **shadcn 的聊天原语**（`MessageScroller` / `Message` / `Bubble` / `Trace` / `Attachment` / `Marker`），
  不再单独引 AI Elements 的一套并行实现；AI 元素若仍有更合适的呈现（如流式 Markdown 的 `Response`），
  只取源码放入仓库。聊天滚动、跟随、跳到最新由 `MessageScroller` 负责，不自己写 `useStickToBottom`。
- 图表用 `shadcn add chart`（它已封装 Recharts），不单独装 recharts。
- 表单用 `FieldGroup`/`Field`，空状态用 `Empty`，提示用 `sonner`，图标用 lucide 且经 `data-icon` 传入；
  颜色只用语义 token；不用 `space-y-*`；等宽高用 `size-*`；截断用 `truncate`。
- 注册表（ui.shadcn.com）在构建机网络不稳定：失败按「重试 3 次 → `npx shadcn@4.22.0` → 按 skill 文档手写并注明」
  处理，不许因为拉不到就临时换别的组件库。

## 1. 决定

前端换成 **React 19 + TypeScript + Vite + Tailwind CSS v4 + shadcn/ui（Radix + CVA + cn）**，
聊天界面用 **AI Elements** 的呈现组件，图表用 **shadcn charts（Recharts）**，布局块用 shadcn blocks。
旧前端（Preact + htm，无构建）在迁移完成前**原样保留**，两套界面并存，最后由一次切换换掉。

## 2. 为什么推翻 ADR-012

ADR-012 否决 Vite 的三条理由——供应链面、开发循环、构建机工具链——当时成立，现在被同一批事实反过来：

1. **界面复杂度已经超出手写组件的经济性**。v1 有 12 个页面、25 个自建组件、约 3 万行 JS/CSS；
   接下来文件管理、数据库、告警还要各加一页。用户要的「AI 元素、主题化、排版、图表、构建块」
   在 shadcn 生态里是有维护的现成品，自建只会更差、更慢。
2. **测试形态**。v1 用自建假 DOM 跑 1904 条断言，仍然漏掉版式回归（M14-06b/06c/07c 连续三轮都是
   真实浏览器才发现的）。React 生态有 Vitest + Testing Library + Playwright，能测真实 DOM。
3. **ADR-012 自己写了反悔条件**：前端 JS 超过 4 万行、需要 Monaco 级编辑器、三人以上同时写前端。
   第一条按「页面数 × 组件数」的增长速度已在两年内必达；用户现在直接要求换栈，这一条不再是预测。

**代价如实写**：构建期引入 Node/npm 与上百个包；二进制会变大（React + Radix + Recharts 约 300–600 KB gzip）。
这两条用第 3 节的办法控制，不假装没有。

## 3. 供应链与构建约束（硬性，写进每个任务的验收）

面板以 root 运行，构建期的一个恶意包就是 root RCE。因此：

1. **锁文件与脚本**：`web-next/package-lock.json` 入库；一律 `npm ci --ignore-scripts`——
   依赖的生命周期脚本一个都不跑。新增依赖要在任务书里逐个列出并说明用途，代码评审时看 `package-lock` 的 diff。
2. **依赖白名单**：React / react-dom / react-router / @tanstack/react-query / tailwindcss / tw-animate-css /
   class-variance-authority / clsx / tailwind-merge / lucide-react / radix-ui 原包（通过 shadcn 引入）/
   recharts / sonner / AI Elements 依赖（streamdown、remark 系）。**不引**任何 UI「全家桶」（MUI/AntD/Chakra）、
   不引任何会注入 script 的包、不引 CDN 运行时。
   - F-07 补录：`@shadcn/react`（官方聊天原语 MessageScroller 等，MIT，0.3.1）。
   - F-07b 补录：`shiki`（代码高亮，MIT，4.6.x）。只允许**按需 `import()`**：主 chunk 不含 shiki；
     白名单语言 `ts/tsx/js/jsx/json/bash/sh/yaml/rust/nginx/markdown/html/xml/css/scss/php/python/go/sql/toml/ini/dockerfile/makefile/plaintext`，明暗两套主题；
     加载失败或语言不支持退化为无高亮的 `<pre><code>`，不报错。
   - **`cn` 已弃用（F-07b 移除）**：`cn@0.5.2` 与既有 clsx + tailwind-merge 重复，统一用本地 `@/lib/utils`；
     `package-lock.json` 中不再有该包。
   - 体积预算：主 JS chunk ≤ **1.05 MB**（未压缩）。Recharts 及其 d3/redux 依赖由 Vite `manualChunks`
     拆为独立 `charts` chunk（仍随入口加载，只影响主 chunk 体积），shiki 及其语言/主题各自独立 chunk 按需加载。
3. **shadcn 组件是源码，不是依赖**：`npx shadcn add` 生成的文件放进仓库、可读可改；
   升级用 `npx shadcn add --diff` 人工审。同理 AI Elements。
4. **产物入库**：`npm run build` 的输出提交到 `crates/server/web/next/`（随快照走），
   发布构建（Rust）不需要 Node。CI/验收脚本必须能重跑 `npm run build` 并得到字节一致的产物
   （Vite 的 deterministic 命名 + 固定 lock 文件；不一致就查，不允许「本机能跑就行」）。
5. **运行期零外部请求**：字体、图标全部随产物走；`connect-src 'self'` 不变。
6. **CSP 不变**（Strict）：无内联 `<script>`、无 `<style>` 标签内联；React/Tailwind 的样式走 class 与 CSSOM。
7. **构建机**：Node 构建只在 Windows（本机 Node 24）做；FRF 仍只跑 cargo。`devbox.py` 只在发布流程里
   校验产物是否与源码一致（可选脚本），不要求 FRF 装 npm。

## 4. 与现有 Rust 服务的对接

- 新前端源：`web-next/`（仓库根）；产物：`crates/server/web/next/**`，由现有 `rust-embed` 一并嵌入。
- Vite `base: '/next/'`；产物文件名带内容哈希。
- 路由：`HashRouter` 起步（`/next/#/containers`），不要求服务端 history fallback；
  切换阶段若要干净 URL，再加 `/next/*` 的 history fallback。
- 静态服务：`/next/` 前缀由 `assets.rs` 新增一条分支——`index.html` 不缓存（ETag），
  `assets/*` 一年 immutable（文件名带哈希）。**不改** `/v/<hash>/` 的旧逻辑。
- API：同源 cookie，`fetch(credentials: 'same-origin')`；401 → 回登录；SSE 用 fetch 流解析
  （EventSource 不支持 POST）。错误形状沿用 `{error, hint}`。
- 鉴权与安全头、速率限制、SSE、进度流：**后端一行不改**。

## 5. 设计系统 v2

- 主题：CSS 变量（`--background`、`--foreground`、`--primary`…）+ Tailwind v4 `@theme inline`；
  `.dark` 类切换；保留现有 KunPanel 风格的主色与语义色，对比度按 WCAG AA 校验（沿用 v1 的检查脚本思路）。
- 排版：字体仍自托管。正文/界面用现有 B612（拉丁子集），另加一款 CJK 正文字体（自托管、OFL）；
  标题/数字用 B612 Mono 保留「运维」气质；给出 h1–h4、正文、caption 的字号/行高/字重表。
- 组件：shadcn 默认风格为基线，按设计系统改 token；表格沿用 M14-07c 的列策略
  （桌面上不横向滚动、操作列永远可见、弹性列 `width:N%; max-width:0`、窄屏表格内部滚动）——
  用 shadcn 的 `Table` + 同样的列属性实现，**不许退步**，验收沿用 `dist/verify/m14-07c` 的量化驱动。
- 页签：shadcn `Tabs` 在窄屏不拆字、可横向滚动（U-02 的规则迁过来）。
- AI 元素：`Conversation` / `Message` / `Response`（Markdown）/ `Reasoning` / `Tool` / `Loader`，
  接现有的 `/api/bot/chat` SSE 与工具事件；流式、停止、重试、会话列表、上下文 chip 全部保留。
- 图表：shadcn charts（Recharts）；监控页的折线/面积、总览的迷你图、WAF 的趋势与分布。

## 6. 迁移方式：双轨，最后一刀

| 阶段 | 内容 | 用户可见 |
|---|---|---|
| A | 基建：Vite 工程、构建产物嵌入、`/next/` 静态服务、壳 + 登录 + 主题 | `/next/` 可登录，旧 UI 不变 |
| B | 页面逐个迁移，每个页面与旧页并存（顶部一条「新版预览」横幅） | 新旧都能用 |
| C | 切换：`/` 指向新 UI，旧 UI 只保留一版作为 `?legacy=1` 回退 | 默认新版（0.7.0 起全部可用页面完成迁移） |
| D | 删除旧 UI 与自建组件、旧 web-tests；发布 0.5.0（D1 补测试、D2 删旧测试、D3 `/legacy/` 跳转壳、D4 删旧资产与 `/v/`、`--dev-web` 已完成；D5 文档收口，R-14 发布 0.12.0，见下方进展记录） | — |

> **阶段 C 落地记录（2026-11-22，F-13）**：回退入口实现为独立路径 `/legacy/`，不是
> `?legacy=1`。理由：旧 UI 是 hash 路由，`/legacy/#/containers` 可以直接收藏与刷新；
> 查询参数在跳转到其他页面或地址栏重新输入时容易丢失，而路径前缀始终在。`/` 与
> `/index.html` 由环境变量 `ZAOBOT_UI`（`next` 默认 / `legacy` 应急）选择入口，两个入口
> 都是 `no-cache` + ETag（304），旧入口静态资源仍走 `/v/<构建哈希>/`，新版走
> `/next/assets/`；`/next/` 与 `/legacy/` 都与开关无关、始终可用。非法 `ZAOBOT_UI` 启动
> 失败并列出合法值（与 `ZAOBOT_CSP` 同一纪律）。旧代码与旧测试保留到阶段 D。

> **阶段 C 完成（2026-11-22，R-08 / 0.7.0）**：0.6.0 时未迁移的页面已全部迁入新版——
> 监控、安全中心六页签（体检 / 防火墙 / WAF / SSH 与 fail2ban / 日志 / 访问）、Agent、
> 剧本库 / 待批准 / 定时 / 执行记录、环境与设置；0.6.0 时已上线页面的未迁移清单归零
> （新版另含 0.6.0 新增的应用页）。
> `/databases` 与 `/files` 在 v1 即为 `ready:false`、从未对用户开放，不计入迁移清单。
> 页面改为路由级按需加载，首屏 JS 约 560 KB（入口 341,099 B + vendor 222,647 B）。
> 阶段 D（删除旧 UI、旧 web-tests 与旧静态产物）**尚未开始**，`/legacy/`、`ZAOBOT_UI=legacy`
> 与旧 web-tests 保留。

> **0.8.0 落地记录（2026-11-22，R-09）**：F-16 文件页 v2 与 F-18 / F-18b / F-18c 站点详情、
> 证书库完成。`/files` 是 v1 从未开放的页面，按 v2 从零实现（地址即路径、编辑器、
> 409/403/413/503、宿主配置 Banner、批量、上传下载、压缩解压）；站点详情为五页签
> （概览 / HTTPS / 日志 / 备份 / 片段）+ 证书库视图，外部站只读。`/`、`/legacy/`、
> `/next/` 与 `ZAOBOT_UI` 行为不变；`web-next` 测试 1023 条（两次一致），旧 web-tests
> 1918 条仍在。**阶段 D 仍未开始**（旧 UI / 旧测试尚未删除）。

> **0.9.0 落地记录（2026-11-23，R-10）**：F-17 / F-17b / F-17c / F-17d 数据库页 v2 完成
> （连接选择与管理、库/用户/备份三段、MySQL/PG 差异与四项 host、备份删除走 DB 接口、
> `kind: secret` 前端支持——口令遮罩、摘要/草稿/抽屉 `<redacted>`；无实例/无连接时整页
> 空态）。`web-next` 测试 **1099** 条（两次一致，产物逐文件 sha256 相同）；旧 web-tests
> 1918 条仍在；`/#/databases` 为 HashRouter 地址，`GET /databases` clean URL 404 属预期。
> **阶段 D 仍未开始**（旧 UI / 旧测试尚未删除）。

> **0.10.0 落地记录（2026-11-23，R-11）**：M19-04 告警页 v2 完成，
> `pages/alerts/{index,rules,rule-dialog,events,alerts.test}.tsx` 与 `lib/alerts.ts`，
> 地址 `/#/alerts?tab=rules|events`；状态灯、条件文案、load 倍数小字、掩码、
> 规则编辑器（四指标/比较/阈值/时长/聚合/目标留空沿用）、测试/删除、事件四类 Tag 与
> 展开。`web-next` 测试 **1132** 条（48 files，两次一致，产物逐文件 sha256 相同）；
> 旧 web-tests 1918 条仍在；可见区域版式沿用 M14-07c 的列策略（窄屏表格内部滚动）。
> **阶段 D 仍未开始**（旧 UI / 旧测试尚未删除）。

> **0.11.0 落地记录（2026-11-23，M20-01 / M20-02 / M20-04）**：
> M20-02 审计页 v2 完成，`pages/audit/{index,audit.test}.tsx`，地址 `/#/audit`；
> 时间/动作/用户筛选、翻页、CSV 导出（含 10 万行截断提示）、详情展开与保留期提示，
> 接口 `GET /api/audit`（limit/offset/filter + total）、`/api/audit/actions`、
> `/api/audit/export`（UTF-8 BOM）。M20-01 面板数据备份/恢复 CLI（`zaobot backup` /
> `zaobot restore`）不涉及前端，命令行输出与 MANIFEST 由 CLI 单测与测试根演练覆盖。
> M20-04 三份用户文档（使用手册 / 安全说明 / 常见问题）与包内 README 精简版随
> 0.11.0 发布。`web-next` 测试 **1157** 条（50 files，两次一致，产物逐文件 sha256 相同）；
> 旧 web-tests 1918 条仍在；`/#/audit` 为 HashRouter 地址，`GET /audit` 404 属预期。
> **阶段 D 仍未开始**（旧 UI / 旧测试尚未删除）。

> **阶段 D 进展（2026-11-23，D1 / D2 完成）**：D1 补齐登录 / 会话、外壳 / 主题、快捷键、
> 路由失败 / 错误边界、guards / tokens、markdown / format，并产出
> `docs/tasks/ADR-023-阶段D-逐用例映射.md`（93 文件 / 1918 条：1913 条具名 `test('…')`
> + 5 个无 test 的文件级空套件，逐条映射或写明豁免理由）；`web-next` 测试 57 files /
> **1333** 条（两次一致）。D2 删除 `crates/server/web-tests/**`（291 文件 = 93 test +
> 3 helper + 77 具名夹具 + 118 raw）与 `scripts/web-test.mjs`，`devbox.py web-test`
> 子命令退役；旧用例清单与 crosswalk 脚本副本归档 `dist/verify/d1/`。**旧 UI 资产、
> `/legacy/`、`/v/<hash>/` 与 `ZAOBOT_UI` 未动，仍保留**（跳转壳与最终删除留给 D3 / D4）。
> 门禁：`devbox.py check` 2119、`npm ci --ignore-scripts && npm run build && npm test`
> 1333×2、冒烟两轮 762/0。

> **阶段 D 进展（2026-11-23，D3 完成：`/legacy/` 静态跳转壳）**：`/legacy`、`/legacy/`、
> `/legacy/index.html` 返回 200 静态壳（`text/html; charset=utf-8`、`no-cache`、无内联脚本），
> 引用同源 `/legacy-redirect.js`（`application/javascript`、`no-cache`）；脚本把旧 hash 路由
> 原样搬到新版（`#/files` → `/#/files`），无 hash 落到 `/#/`。`/legacy/x` 等其余路径在
> **生产与开发模式都 404**，不再按磁盘提供旧资源。旧界面保留在 `ZAOBOT_UI=legacy` 的 `/`
> （仍重写 `/v/<构建哈希>/` 并带 ETag），`/next/` 与 `/v/…` 不变。新 UI 中指向 `/legacy/`
> 的占位链接删除（六页签全部迁移，`legacySecurityUrl` / `PlaceholderTab` 死代码收口），
> `not-migrated` 文案改为「新版尚未提供」。测试：Rust assets 新增/改写 7 条；
> `web-next` 1333×2；浏览器 CDP 证据在 `dist/verify/d3/`（`/legacy/#/files` → `/#/files`、
> `/legacy/#/containers` → `/#/containers`、`/legacy/x` 404、`/v/<hash>/…` 200，控制台 0）。
> **D3 不改 `crates/server/web/**` 旧资产、不删文件；旧 UI 的最终删除留给 D4，且必须随一次
> 正式发布上线后才允许。**

> **0.11.1 发布记录（2026-11-24，R-13）**：阶段 D3 随 **0.11.1** 正式发布并部署。
> `Cargo.toml`/`Cargo.lock` 只升版本到 0.11.1（14 个 `zaobot-*` 包；无源码改动，快照对比只差
> Cargo 与两份文档）。`build --fresh` 46.2s；`devbox.py check` **2123**（fmt/clippy 绿，0 warning）；
> `web-next` **1333×2**（57 files；82 个产物逐文件 sha256 两次完全一致）；冒烟两轮
> **762 PASS / 0 FAIL**（内置剧本 56、Agent 工具 20、每轮零残留）；D3 浏览器证据 35/35、
> 服务端检查 43/43（`dist/verify/d3/`，构建哈希 `210184c119`）。
> 发布包 `zaobot_0.11.1_linux_amd64.tar.gz` **10,356,503 B**，sha256
> `03bdbbbbb49e7c059b641e115e180082c83d7cdb687a3506cba03d6ae4159e45`；包内二进制 stripped
> **26,452,176 B**，sha256 `dca22faa84371e6c0ca40b9dfd5caa70c229539c0cd3640c78d35c345c01ec94`，
> `zaobot 0.11.1`，内嵌 `/v/210184c119/…`。
> 测试根 0.11.0→0.11.1 **DRILL_OK**（109 项）：schema 保持 **v16**、旧数据/master.key 不变、
> `zaobot.bak-0.11.0`、缺校验和/篡改/伪造 9.9.9 回滚；`/legacy/` 在 `ZAOBOT_UI` 两模式下都是
> 200 壳 + no-cache + 无内联脚本 + 引用 `/legacy-redirect.js`，`/legacy/x` 404，`/v/210184c119/…` 200；
> 浏览器 30/0（含 `/legacy/#/files` → `/#/files`、`#/files|databases|alerts|audit`），6 张截图。
> TLS 测试根 **TLS_DRILL_OK**（23 项）：自签 HTTPS 0.11.1、v16、`ZAOBOT_UI=legacy` 的 `/` 旧 UI、
> `/v/` 200、壳与 404、`--purge` 清理。
> 生产（`172.31.3.200` / 公网 `139.159.162.131:20000`）已从 0.11.0 升级到 **0.11.1**：
> health 0.11.1、active/enabled、NRestarts=0、master.key 与 unit 未变、schema **16**、
> journal 0 error/panic/迁移；`/`=`index-DruHkrXp.js`、`/legacy/` 200 壳（`no-cache`、
> 引用 `/legacy-redirect.js`、无 `/v/` 资产、469 B）、`/legacy/x` 404、`/legacy-redirect.js` 200、
> `/v/210184c119/…` 200、`/next/` 200、`/#/files|databases|alerts|audit` 入口 200、clean URL 404、
> 未登录 API 全 401；停机数据备份 298,524 B（0600，`fe977941…`）本地复核 v16/quick_check ok/
> master.key 一致；回退物 `zaobot.bak-0.11.0`（`70ebac9c…`）。
> 宿主未变（sshd/nginx/服务集/0 容器/无 letsencrypt），无 ZaoBot 出站套接字。
> **旧资产、`/v/`、`ZAOBOT_UI=legacy` 全部保留；D4 未开始。**

> **阶段 D4 进展（2026-11-24，删除旧 UI 资产，不可逆）**：前置快照
> `dist/snapshots/zaobot-20261124-000902-d4-before.tar.gz`（1048 文件，4.0 MB）。
> 删除 `crates/server/web/index.html`、`js/**`（132）、`assets/**`（23）、`vendor/**`（7）、
> `kit*.html`（2），共 **165 文件 / 1,125,554 B（1.073 MiB）**；保留 `web/next/**`（82 文件）
> 与 `web-next/src/assets/fonts`。
> `assets.rs` 收口：删 `UiEntry`/旧入口分支/`WebSource`/dev 热更新/manifest/`serve_entry`/
> `rewrite_entry_urls`/`entry_etag`/`serve_prefixed`/`asset_build_hash`；`/` 与 `/index.html`
> 恒 `serve_next("")`（`no-cache` + ETag + 304），`/next/*` 不变；**`/legacy/` 跳转壳与
> `/legacy-redirect.js` 保留**（D3，旧书签仍跳到新版），`/legacy/x` 404；`/v/*` 与旧无前缀
> 资源一律 404。`ZAOBOT_UI` 退场：未设置/`next` 正常启动（no-op），`legacy` 启动失败并提示
> 「旧界面已从本版移除，请删除该环境变量」，其它非法值启动失败并指出合法值只有 `next`。
> `lib.rs`/`AppState`/`Config`/CLI 删除 `--dev-web` 与 `ZAOBOT_DEV_WEB`；devbox 删
> `web_stamp`/`pack_web`/`push_web`/`watch_web`/`dev`，preview 不再传 `--dev-web`；冒烟
> `--keep` 不再传 `--dev-web`；`VENDOR.md` 字体来源改为 `web-next/src/assets/fonts`。
> 门禁：`build --fresh` 52.4s；`check` **2101**（fmt/clippy 绿；旧基线 2123，assets.rs 测试
> 44→22）；`web-next` **1333×2**（57 files，82 产物哈希一致，`index-DruHkrXp.js` 未变）；
> 冒烟 **两轮有效 762/0**（中间一次 ACME/certbot Docker 瞬态失败 8 项，与 D3 run1 同签名，
> 复跑 762/0；零残留、宿主 nginx 未变）；运行时（frf :20077）**35/0**：`/` 200 v2 + CSP/ETag、`/next/` 200、
> `/legacy/` 壳与脚本 200、`/legacy/x` 与 `/v/` 及旧资源 404、登录 200 + cookie + me 200、
> `ZAOBOT_UI=legacy` rc=101。二进制 raw 33,608,560 → 32,513,280 B；stripped
> **26,452,176 → 25,358,064 B**（-1,094,112 B，约 -1.04 MiB，仍约 25.4 MB）。
> **D4 不发布，R-14 统一发布；D5 文档全收口未开始。**

> **阶段 D5 完成（2026-11-24，文档/门禁/包收口）**：只改文档，不改代码/测试/构建。
> 收口文件：`docs/安装与升级.md`（新增「0.12.0 前置/D4 变更」与 0.11.1→0.12.0 升级/回退，
> systemd drop-in `ZAOBOT_UI=legacy` 必须删除）、`docs/使用手册.md`（旧书签经 `/legacy/` 到
> `/#/…`、`/v/` 不对用户、Vite dev 开发）、`docs/安全说明.md`（旧 UI/ZAOBOT_UI 退场、CSP 不变、
> 旧静态 404）、`docs/常见问题.md`（drop-in 启动失败处理、旧书签、`/v/` 404、`web-test`/
> `--dev-web` 退役）、`docs/前端-设计系统.md`（v2 1333、旧 tokens 守卫迁移到
> `web-next/src/test/guards.test.ts`）、`docs/发布检查清单.md`（D3/D4 门禁：check 2101、
> v2 1333×2、冒烟 762/0×2、矩阵/R-14 未验证项）、`docs/路线图-v1.0.md`（M20 与阶段 D 结果）、
> `docs/tasks/M12-13-*`（`--capture` 目标 `dist/verify/captures/`）、`ADR-007`/`ADR-012` 历史注记。
> 收口 grep：`ZAOBOT_UI=legacy|web-test|web-tests|--dev-web|/v/` 在现行文档只剩 D4 说明与历史
> ADR/任务书原文；脚本仅 `scripts/smoke-agent.py` 一条「D4 起没有 --dev-web」注释。
> 报告：`dist/verify/d5/report.md`。**未发布**；R-14 仍必须做 `build --fresh`、测试根
> 0.11.1→0.12.0（含 ZAOBOT_UI legacy 启动失败演练）、安装矩阵与生产部署。

> **阶段 R-14a 执行（2026-11-24，构建/门禁/打包/测试根，不部署）**：`Cargo.toml`/`Cargo.lock`
> 只升 **0.12.0**（14 个 `zaobot-*`；`crates/`、`scripts/`、`web-next/src` 与快照 0 差异）。
> `build --fresh` 14 crate **46.4s**；`devbox.py check` **2101**（fmt/clippy 绿）；v2 **1333×2**
> （57 files，82 产物 sha 一致）；冒烟 **两轮有效 762/0**（run4/run5，均无并行任务；run1 761/1：
> `compose_apply（含 env）` 的 `up` 被跳过，其余 .env/脱敏检查全 PASS、零残留；run2 757/5：同机
> 并行安装矩阵的 `zaobot-matrix-*` 容器触发宿主容器集合断言；run3 第 2 段 `scp` 传输中断；三轮
> 均不计入）。发布包 `zaobot_0.12.0_linux_amd64.tar.gz` **10,069,059 B**，
> sha256 `36e1664e…51fa4`；包内 stripped 二进制 **25,355,280 B**，sha256 `372f2ec5…85c01`，
> `zaobot 0.12.0`，内嵌 v2 `index-DruHkrXp.js`；包内四文件与 README 三份精简版齐全。
> 六系统矩阵**六行全 OK**（0 FAIL / 0 SKIP；Rocky 9 升级 0.11.1→0.12.0、`zaobot.bak-0.11.1`、
> 原密码登录 200）；测试根 0.11.1→0.12.0 **DRILL_OK**：v16 无迁移、旧数据/master.key 不变、
> 缺校验和/篡改拒绝、伪造 9.9.9 自动回滚、手动降级 0.11.1 再恢复 0.12.0；`/` 200 v2、`/next/` 200、
> `/legacy/` 壳 200、`/legacy/x` 与 `/v/` 及旧资源/clean URL 404；`ZAOBOT_UI=legacy` rc=101 且提示
> 删除环境变量，删除后正常、`next`/省略正常；未登录 401/登录 200；浏览器 30/0（6 截图）。
> TLS 测试根 **TLS_DRILL_OK**（HTTPS 0.12.0、v16、壳/404/`ZAOBOT_UI=legacy` 失败、`--purge`）。
> **R-14b 已于 2026-11-24 部署生产（0.11.1→0.12.0）：版本/health 0.12.0、schema v16、**
> **master.key/unit 未变；生产 drop-in `ZAOBOT_UI=legacy` 启动失败（101）后删除并恢复。**

> **阶段 R-15a 执行（2026-11-24，0.12.1 稳定化：构建/门禁/打包/测试根，不部署）**：
> B-15 `compose pull` 瞬态重试与 stderr 保留、T-01b 告警 warn 后「关闭」/数据库
> 客户端-only 空态修复合入 0.12.1；源码与 `r-15-before` 快照相比仅 `Cargo.toml`/
> `Cargo.lock` 版本元数据变化（`crates/`、`scripts/`、`web-next/src` 与嵌入产物 0 差异）。
> `build --fresh` 14 crate **47.2s**；`check` **2108**（fmt/clippy 绿）；v2 **1336×2**
> （57 files，82 产物 sha 一致，入口 `index-rnJ4Wtz5.js`）；冒烟**两轮有效 762/0**；
> 六系统矩阵**六行全 OK**（0 FAIL / 0 SKIP；Rocky 9 升级 0.12.0→0.12.1、
> `zaobot.bak-0.12.0`、原密码登录 200）。包 `zaobot_0.12.1_linux_amd64.tar.gz`
> **10,080,484 B**，sha256 `44bf8072…550be`；包内 stripped 二进制 **25,387,280 B**，
> sha256 `421cc5ce…598d5`，`zaobot 0.12.1`，内嵌 v2 `index-rnJ4Wtz5.js`；四文件/README
> 齐全。测试根 0.12.0→0.12.1 **DRILL_OK**：v16 无迁移、旧数据/master.key 不变、
> 缺校验和/篡改拒绝、伪造 9.9.9 自动回滚、手动降级 0.12.0 再恢复；`/` v2、`/next/`、
> `/legacy/` 壳 200，`/legacy/x`、`/v/`、旧资源/clean URL 404，`ZAOBOT_UI=legacy`
> rc=101，未登录 401/登录 200；**包内嵌前端直连测试根实例**登录后 69 检查 / 0 失败 /
> 21 截图（20 文件）：D-01「关闭」真正关闭且无二次 POST、D-02 客户端-only 空态且不请求
> `/api/db/local/*`、文件/DB/告警各一条读写、审计六条含 `alert_rule_deleted`、控制台
> 0/0/0；TLS_DRILL_OK。**未部署，生产仍 0.12.0；R-15b 待文件线 review。**

每个页面迁移的任务书必须写：对应旧页面的功能清单、接口清单、验收（旧页有的行为一条不许少）、
以及「版式不退化」的量化断言（1440/1024/768/375，明暗）。

## 7. 测试

- 单元/组件：Vitest + @testing-library/react + jsdom；接口用 msw 或自写 fetch 假实现。
- 端到端/视觉：沿用 M14-06b/06c/07c 的 CDP 驱动套路，扩成 Playwright（可后置）。
- 旧 web-tests（1904 条；阶段 D2 已删除，历史计划数字）在阶段 D 随旧 UI 删除；删除前必须把「断言覆盖到的行为」逐条映射到新测试，
  映射表进任务书，不许用「新测试更多」糊过去。

## 8. 风险与回退

- 若阶段 B 进行到一半要放弃：旧 UI 一直在 `/`，新 UI 在 `/next/`，删掉 `web-next/` 与嵌入产物即可回到 v1。
- 二进制尺寸超出上限（当前 18.7 MB stripped）：单列一条，超过 24 MB 必须重新评估依赖。
- shadcn/Radix 的 API 变动：组件是源码，变动可控。

## 9. 不做

- 不引 SSR/Next.js（面板是本地服务，不需要）。
- 不引状态管理全家桶（TanStack Query + Context 足够）。
- 不引 UI 全家桶（MUI/AntD/Chakra），不与 shadcn 混用。
- 不改后端协议、不改鉴权、不改 CSP 的严格等级。