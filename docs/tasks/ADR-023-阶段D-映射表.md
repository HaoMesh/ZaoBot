# ADR-023 阶段 D 旧 UI / 旧测试删除映射审计（只读）

> 基线校正：`docs/tasks/ADR-023-阶段D-映射审计.md` 写的 1904 是旧数；当前门禁是旧 web-test **1918**（93 个 `.test.js`）、v2 **1157**（50 files）。路径相对 `E:\ROOT\ZaoBot`。

## 1. 旧资产清单与运行时依赖

| 目录 | 内容/规模 | 被谁引用 | 运行时是否必需 |
|---|---|---|---|
| `crates/server/web/index.html` | 旧入口（16 CSS + `js/main.js` + `js/boot-theme.js`） | `assets.rs:496` `serve_entry`、`:537` `rewrite_entry_urls` | 旧 UI/`/legacy/`/`ZAOBOT_UI=legacy` 必需 |
| `crates/server/web/js/` | 132 文件 873,923 B；app 23、lib 11、pages 49、ui 45 | `/v/<hash>/`、`/legacy/`、`--dev-web` | 仅旧 UI |
| `crates/server/web/assets/` | 23 文件 205,070 B；css 16 + fonts + favicon | 旧 index/CSS；字体已复制到 web-next | 仅旧 UI（字体副本除外） |
| `crates/server/web/vendor/` | 7 文件 44,058 B：preact/hooks/htm + LICENSE | `js/ui/html.js` | 仅旧 UI |
| `crates/server/web/kit*.html`、`js/kit*.js` | 4 文件开发陈列页 | `assets.rs:49-54` exclude；dev 可读 | 否 |
| `crates/server/web/next/` | 82 文件 2,995,605 B | `assets.rs:400` | **必需，保留** |
| `crates/server/web-tests/` | 291 文件 = 93 test + 3 helper + 77 具名夹具 + 118 raw | `scripts/web-test.mjs` | 仅测试，无运行时 |

除 `assets.rs` 分支外，后端/路由/鉴权/CSP/SSE 不依赖旧文件；`/next/` 与旧资产解耦。旧 UI 运行时出口只有 `/v/<hash>/`（生产）与 `--dev-web`（开发）。

## 2. 旧 web-tests → v2 映射（组 | 旧文件/约数 | 新文件/对应 | 缺口）

| 组 | 旧测试 / 约数 | v2 对应 | 缺口 |
|---|---|---|---|
| 登录/会话 | app-login 12、login-totp 17、app-session 16 / 45 | 仅 `lib/api.test` 401 回调 1 例 | **零覆盖（阻断）**；login.tsx/services.tsx 未被测试引用 |
| 外壳/主题/改密/退出 | app-shell 15、app-theme 6、boot-theme 8 / 29 | theme 2、settings 改密 | 用户菜单/退出/must-change Banner/唯一改密框/dock 默认/主题 light·非法·storage·matchMedia 未测 |
| 路由/快捷键/装配 | app-router 24、router 15、shortcuts 7、outlet 5、route-retry 4、services 5 / 60 | routes 2、queries 5 | 快捷键 hook 零测试；懒加载/错误边界/chunk 失败/标题/404/401 无测试；App.tsx 无错误边界 |
| 总览 | page-overview* 50 | overview 21、overview-v2 11、utils 1 | 阈值 75/76/91、Meter 色、swap=0、磁盘百分比、审计只读未映射 |
| Agent 页面 | 8 文件 / 110 | agent 18、chat 10、store 29、sse 12、context 11 | markdown 37→2；runs/drafts context 上报未测；retry/stop/sessions 多在 store |
| Agent Dock | dock-* 10 文件 / 103 | dock 6 + store 29 | suggestions/slash、dock-parse/errors/events/context、143/375 宽度需 crosswalk |
| 站点 | page-sites 81 | sites 102、f18 69、sites-f12 2 | 语义超集；仍需 crosswalk |
| 容器 | page-containers* 159 | containers 68、lib/containers 35 | 拉取/删卷/组网/列语义需 crosswalk |
| 监控 | page-metrics 68 | metrics 20、lib/metrics 21 | 主图系列顺序/颜色/虚线、时间标签、tooltip 行未迁移（Recharts 接管） |
| 安全 | page-security* 363 | security 61、waf 75、ssh 43、access 33、logs 35 | access TOTP 焦点/401 auth:false、ssh/waf Esc、8 条守卫需 crosswalk |
| 剧本/草稿/定时/运行 | 199 | playbooks 16、drafts 16、schedules 21、runs 17、run-dialog 15、automation 21、schedules 14、runs 3、run-events 11、queries 5 | drafts 30s 刷新/59s 倒计时、RunDialog 回滚灯/校验/「用这组参数执行」/空报告、OverlayHost 未明确 |
| 环境/设置 | 160 | env 19、settings 33、providers 7、settings lib 8 | env 五状态/版本截断/写边界/pending 2s、settings 焦点/单一改密框/touch 需 crosswalk |
| 文件 | 无（v1 未上线） | files 42、lib/files 21 | 新页，不属迁移 |
| 数据库 | 无（v1 未上线） | databases 42、lib/db 19 | 新页，不属迁移 |
| 告警/审计 | 无（v2 新增） | alerts 33、audit 12/13 | 不属迁移 |
| 组件/CSP | ui-* 291 | csp 7 + 各页间接 | **无单元级对应**；Dialog/Sheet/Menu/Table/Chart/Meter/Rail/Toast/Tabs/Field 需 crosswalk 或豁免 |
| 请求层/韧性/渲染 | 152 | api 14、sse 12、run-events 11、polling 2、utils 1、context 11 | format 15→1、validate 14→3、markdown 27→2；resource/store/chart 由 React Query/Recharts 接管 |
| 守卫/XSS/token/基建 | 58 + 195 夹具 | csp 7 + 各页 XSS | **guards 22、tokens 6 零对应**：无禁用 API/分层/vendor sha/十六进制色扫描/对比度测试 |

**明确不迁移**：`dom.test`/`harness.test`/`app-testkit`/`agent-fixtures`/`app-runs-fixtures` 及 195 夹具是测试基建/数据，不含产品断言，由 `web-next/src/test/setup.ts`、`agent-fixtures.ts`、Vitest 替代；`router.test` 的 hash/query 解析由 react-router 负责（`matchRoute` 表保留）；`store`/`resource` 由 React Query 负责；`lib-chart` scale/ticks 由 Recharts 负责（负载轴在 `lib/metrics.test:171-192`）。其余所有组必须在 D1 逐用例 crosswalk 中写成「旧用例 → 新用例」或「豁免 + 理由」。

**必须先补**：登录+会话 45、外壳 15、快捷键 7、路由失败 9、guards 22、tokens 6；markdown 27→2、theme 14→2、format 15→1。

## 3. 后端/构建依赖

- `assets.rs`：`UiEntry`/`parse_ui_entry`（:22-43）、`#[folder="web/"]`（:49-55）、`serve`（:250-310）、`/legacy/`（:272-277、:329-362）、`/next/`（:262-267、:393-430）、`/v/`（:281-283、:449-483）、入口重写/ETag（:492-541）。**ZAOBOT_UI 读取在 `crates/server/src/lib.rs:92`，不在 core config**。
- 删除旧资产会红掉的 Rust 单测：`embedded_reads_known_file`（:770）、`prefixed_asset…`（:1072）、`prefixed_css_and_vendor…`（:1104）、`rewrite_adds_hash…`（:1177）、`embedded_legacy_entry…`（:1189）、`root_entry_follows_zaobot_ui_switch`（:1357）、`legacy_prefix…`（:1432）、`legacy_unknown…`（:1491）、`dev_root_follows_ui…`（:1525）；`asset_build_hash`（:209）随文件集合变。
- `scripts/web-test.mjs:2,15,29` 枚举 `web-tests/**`；`scripts/devbox.py:13,777-781,1109,1153` 提供 `web-test`；dev 热更新 `crates/cli/src/main.rs:36-38,232`、`devbox.py:75,788-890,922,1029`；删 `web/index.html` 会让 `assets.rs:79` 的 dev/preview 检查立即失败。
- `scripts/release.py` 不引用 web/legacy；`smoke-agent.py` 无 `/legacy|ZAOBOT_UI|/v/` 断言（唯一 legacy 是 MySQL 备份名），但 `--capture` 历史目标 `web-tests/fixtures` 要移出仓库。
- `web-next/vite.config.ts` outDir `../crates/server/web/next`（emptyOutDir）；`check-deterministic.mjs`；`web-next/VENDOR.md:14` 字体来源仍指旧 assets/fonts。

## 4. `/legacy/` 两个方案

| | A：保留 `/legacy/` 跳转壳 | B：彻底移除 `/legacy/` + `ZAOBOT_UI` |
|---|---|---|
| 做法 | `/legacy/` 200 静态壳，`location.replace('/'+hash)`；其余 404；旧资产与 `/v/` 暂留 | `/legacy/*` 404；删 UiEntry/serve_legacy/serve_entry/`/v/`/旧资产；`ZAOBOT_UI=legacy` 启动失败 |
| 优点 | 旧书签不丢；可回滚完整旧 UI；一版迁移窗口 | 零死代码/攻击面；二进制约 -1.07 MiB；符合 ADR「最后一刀」 |
| 缺点 | 多跳转脚本与双轨语义 | 书签硬 404；无 UI 级回退，只能降级二进制 |
| 推荐 | **D3 采用 A** | **D4 采用 B** |

回滚：D3 恢复旧 UI（资产未删）；D4 只能靠源码 `d4-before` 快照或生产 `zaobot.bak-0.11.0`。

## 5. 建议删除顺序（5 个任务）

1. **D1 补测试 + 逐用例 crosswalk（不删任何东西）**：登录/会话、外壳/主题、快捷键、路由失败/错误边界、guards/tokens、markdown/format；产出 `docs/tasks/ADR-023-阶段D-逐用例映射.md`。验收 tsc/build/npm test 两次；可独立发布（纯测试）。
2. **D2 删旧 web-tests + 退役 `web-test`（旧 UI 仍可用）**：删 `web-tests/**`（291）与 `scripts/web-test.mjs`；改 `devbox.py` web-test 子命令、文档/检查清单。验收 check、v2 1157×2、冒烟 762/0、`/legacy/` 仍 200。可回退。
3. **D3 `/legacy/` 转跳转壳（方案 A）**：改 `assets.rs`、`web-next/public/legacy-redirect.js`、安全页/not-migrated 文案、安装文档。验收 `/legacy/#/containers` → `/#/containers`、`/legacy/x` 404、`ZAOBOT_UI=legacy` 回旧 `/`、`/v/` 仍 200。可回退。
4. **D4 删旧资产 + `/v/` + `--dev-web`（方案 B，不可逆）**：删 web/index.html、js、assets、vendor、kit；改 assets.rs（删 UiEntry/legacy/entry/rewrite/prefixed/build hash/dev_assets 与 ~15 测试）、lib.rs:92、CLI dev-web、devbox dev/preview/push_web/watch_web、VENDOR.md。验收 build --fresh + check、`/`/`/next/` 200、`/legacy/`/`/v/` 404、冒烟 762/0；二进制约 25.0 MB。回滚靠 d4-before 快照/生产旧二进制。
5. **D5 文档/门禁/包收口**：安装/使用/安全/FAQ/设计系统/ADR-023/发布清单/M12-13 capture 路径；`grep legacy|ZAOBOT_UI|web-test docs scripts` 只剩历史 ADR；release.py --help；包四文件。回滚仅文档。

## 6. 风险 / 不可逆 / 必须保留

- 不可逆：旧 `/v/<hash>/` URL、`/legacy/#/…` 书签、旧 UI 源码、195 夹具（D2 前可恢复）、systemd drop-in 的 `ZAOBOT_UI=legacy`。
- 二进制：删旧资产约 -1.07 MiB，仍约 25 MB，超 17.5 MB 预算，阶段 D 不解决体积问题。
- `check` 基线会下降；发布清单/R 任务书/交接数字需同步。
- v2 仍有 `/legacy/` 出口：`web-next/src/lib/security.ts:56-57`、`pages/security/index.tsx:50`、`pages/not-migrated.tsx:10,15`；删 `/legacy/` 后变死链。`agent-chat.tsx:240,410` 的 legacyUrl 实为 `/#…`，不受影响。
- 必须保留：`/next/` 分发/ETag/immutable、`web/next/**`、`boot-theme.js`（CSP 禁内联）、登录页、CSP/安全头、同源 cookie/SSE/API、web-next 字体、`ZAOBOT_CSP=legacy`（与 ZAOBOT_UI 无关）。

## 7. 结论

**阶段 D 目前不能安全执行。** 先完成 D1，至少补齐登录/TOTP、boot/session/must-change、外壳用户菜单/退出/dock、快捷键 hook、路由 chunk 失败/错误边界、guards/tokens、markdown；并给出 93 文件/1918 用例逐条 crosswalk（无按组数糊）。D2 在 D1 后做（旧 UI 仍可回退）；D3 跳转壳；D4 才删资产/`/v/`/`--dev-web`；D5 收口。

## 8. 收口清单（对应 review ④）

- `web-test`：D2 删 `scripts/web-test.mjs` 与 devbox web-test 子命令；门禁改为 `npm ci --ignore-scripts && npm test`（1157×2）+ `check-deterministic.mjs`。
- CI/冒烟：无 GitHub workflow；门禁 check + npm test + smoke 两轮。冒烟不依赖旧 UI，只需把 `--capture` 目标移出 web-tests。
- 安装包/README：release/install 无旧版引用；包结构不变；改仓库文档与 VENDOR.md。
- `/v/`：D4 直接移除 serve_prefixed/asset_build_hash，旧 URL 404 是预期（不做 410/回退）。
- `--dev-web`：D4 退役；开发改 `cd web-next && npm run dev`（5174 代理 /api）+ 正常 `zaobot serve`；devbox preview 去掉 --dev-web。
