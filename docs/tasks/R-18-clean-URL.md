# R-18 支持 clean URL（去 HashRouter 依赖）

> **状态（2026-11-25）：1.1.0 已上线**（R-18d 部署 1.0.1→1.1.0，文件线独立复核通过并宣布）。生产保持 1.1.0 不动。
> 报告 `dist/verify/r-18a/report.md`、`r-18b`、`r-18c`、`r-18d`。
> **审计要点**：20 条路由（16 精确 + 3 单段参数 + `/`）；`route-paths.json` 单源 + `crates/server/build.rs`
> 嵌入；仅 GET/HEAD + `Accept: text/html` 命中白名单才回退（否则 404 纯文本）；壳复用 `serve_next("")`，
> 与 `/` 同 ETag/no-cache/CSP，加 `Vary: Accept`，不 immutable；BrowserRouter（生产无 basename、dev `/next`）
> + 挂载前 `history.replaceState` 迁移旧 hash；legacy 壳目标改 clean；smoke 当前无 clean URL 断言，
> R-18b 在第 1 段新增（计数 762 会变，实测为准）；历史 drill 脚本封存不改。
> 目标：`/files`、`/databases`、`/alerts`、`/audit` 等应用路径直接 **200** 并渲染对应页面；
> 旧 `/#/files` 书签自动转到 clean URL；`/legacy/#/files` 由跳转壳转到 clean URL；
> 未知路径仍 **404**；`/api/*`、`/next/*`、`/legacy/*`、`/v/*`、旧无前缀资源语义不变。

## 现状

- `web-next/src/App.tsx` 使用 **HashRouter**（`/#/files`），URL 带 hash。
- `crates/server/src/assets.rs`：`/` 与 `/next/*` 之外一律 404（含 clean URL）。
- `LEGACY_REDIRECT_JS` 把 `/legacy/#/x` 转到 `/#/x`。
- 已知限制（文档/发布说明）：clean URL 404，入口用 `/#/...`。

## 方案

- **A（推荐）**：BrowserRouter + 服务端**白名单**回退（只对 v2 应用路径返回同一 v2 壳，未知仍 404）+
  客户端把旧 `#/...` 重定向到 clean URL + 更新 legacy 跳转壳。
- **B（不推荐）**：服务端把 clean URL 302 到 `/#/...`——URL 仍带 hash，未真正解决。

## 硬边界

- 不改变鉴权/401/登录跳转语义；CSP、ETag/immutable、缓存头不变；不引入外部依赖。
- 不改文件线文件（`crates/files/**`、`routes_files.rs`、`web-next/src/pages/files/**`、`lib/files.ts`、
  `pages/agent/**`、`propose.rs`）；只动 router/App、服务端 assets、相关测试与文档。
  **若 clean URL 需要改文件页内链，先出清单交文件线，由其修改。**
- 服务端回退必须放行 GET/HEAD、忽略 query、拒绝路径穿越；`/api/*`、`/next/*`、`/legacy/*`、`/v/*`
  与旧资源不得被回退遮蔽；未知路径仍 404（N-01 安全姿态不变）。
- 测试与验收更新必须如实：**历史 drill 脚本**（r-16a/r-17c `main.sh`/`tls.sh`）里的 clean URL 404 断言
  是已封存证据，不改写；`scripts/smoke-agent.py` **当前没有** clean URL/`/#/` 断言，R-18b 在第 1 段**新增**；
  Rust/vitest 断言按新行为更新；smoke 计数以实测为准（762 会变）。

## 文件线追加要求（2026-11-24，审计必须逐条结论）

1. **白名单单源派生**：从前端路由表**单一派生**，服务端不手写第二份；列出全部 v2 应用路径；
   通配路径（如 `/runs/:id`）逐条给定是否回退。
2. **不遮蔽**：`/api/*`、`/next/*`、`/legacy*`、`/v/*`、静态资源、`/health`（若存在）、未知路径保持现状
   404/401；回退**仅**在 `Accept: text/html` 且命中白名单时生效；`Accept: application/json` 不得返回 HTML。
3. **客户端迁移**：旧 `#/...` → clean URL 用 `history.replaceState`（不新增历史条目），保留 query；
   `#/files?path=...` 启动可还原；外链/书签不 404。
4. **缓存/ETag**：clean URL 与 `/` 同一 v2 壳、同 ETag、`no-cache`；`/next` immutable 不变；
   clean URL 壳不得标 immutable。
5. **测试改动**：404 断言改为「白名单 200 + 未知 404」；列出 smoke 具体段号与条目；加
   `Accept: application/json` 不返回 HTML 断言。
6. **风险**：history 需服务端回退；反代只转发 `/` 的部署需文档提醒；`/legacy/#/…` 目标改 clean URL；
   base 与 `/#/` 旧链接共存期。

## 文件线 R-18b 实施补充（2026-11-25，已批准）

- **Accept 解析健壮性**：大小写不敏感、多个 `Accept` 头、逗号分段、q 参数（含 `q=0`）、
  `text/html;level=1` 视为接受；`q=0` 或无 html 一律 404。**404 也加 `Vary: Accept` 与
  `Cache-Control: no-store`**（防中间缓存把 404 当 HTML 缓存）。
- **防漂移测试**：`route-paths.json` 与前端路由表列表完全一致、顺序一致；`build.rs` 复制失败或
  JSON 非法必须**构建失败**，不能静默空表。
- **冒烟新增断言**显式带 `Accept: text/html`，并保留一条 `Accept: application/json` 404 非 HTML；
  数字实测后写文档，不预先硬编码。
- 反代全路径转发与透传 `Accept` 写进安装/使用文档。
- `pages/agent/**` 不动；`lib/agent/store.ts`、`components/agent/agent-chat.tsx` 仅改链接与测试，
  不改变 Agent 行为。
- R-18b 走 L2（build、check、v2 全量、一轮冒烟、curl/CDP 证据、ETag/Vary/304/404 矩阵），
  结果 review 后 R-18c 才 L3 发 1.1.0。

## 阶段

- **R-18a**（只读审计）：列出 App 路由全表、服务端回退白名单与匹配规则、客户端 hash→clean 迁移、
  legacy 壳改动、需要更新的服务端测试/vitest/冒烟段/文档，风险与回滚；不改代码。
- **R-18b**（实施 + L2）：按审计最小改动；`devbox.py check`、相关 vitest/tsc、v2 全量 1336、一轮冒烟 762/0、
  真实浏览器登录态复验（clean 深链、旧 hash 跳转、未知 404、`/api` 401、CSP/控制台 0）；报告。
- **R-18c**（1.1.0，review 后）：L3 全量 + 测试根 1.0.1→1.1.0 + 矩阵 + 部署（保留 `zaobot.bak-1.0.1` 与停服备份）。

## R-18c 执行结果（2026-11-25）：1.1.0 已构建，未部署

1.1.0 包已构建并通过 L3 全量门禁、六发行版矩阵（**官方源**，六行全 OK）、1.0.1→1.1.0 测试根与包内嵌前端
浏览器复验。**未部署，生产保持 1.0.1**。

- 版本/构建：`Cargo.toml` workspace.package 与 `Cargo.lock` 的 14 个 `zaobot-*` → **1.1.0**
  （第三方 0.12.1/1.0.0 与 1.1.0 版本串未动，`zaobot-*` 旧版本残留 0）；`build --fresh`
  **145.8s**，`zaobot 1.1.0`，stripped **14,937,888 B（14.25 MiB）**，预算 18,350,080 B，
  余 3,412,192 B；发布包 **6,320,502 B**，sha256 `22dff792…1711`，包内二进制 sha256
  `33987a8b…7c5c`；前端入口 `index-MxioYVun.js`（`891a5bfc…4001`）。
- 门禁：`devbox.py check` **2125**；v2 两轮各 **58 files / 1346 tests**，82 个嵌入产物
  sha256 两轮一致；冒烟两轮 **770/0**（`dist/r18c-smoke-*.log`）；**矩阵六行全 OK（官方源，0 FAIL/0 SKIP；
  Rocky 升级 1.0.1→1.1.0、`zaobot.bak-1.0.1`、原密码 200；`dist/matrix/r18c-1.1.0/`）**；
  测试根 **DRILL_OK / TLS_DRILL_OK**（1.0.1→1.1.0）；浏览器 **21 检查 / 0 失败 / 10 截图**。
- clean 断言：20 条白名单 200、`/nope` 404、`*/*` 与 `application/json` 404 非 HTML、
  `/files` 与 `/` 同 ETag + `Vary: Accept` + 304 + `no-cache`、`/#/files?path` 迁移不叠
  历史、`/legacy/#/files` → `/files`、query 刷新保留、375 自动断言无横向溢出（1440 为截图
  人工复核）、控制台 0/CSP 0。
- 文档：`dist/release/1.1.0/RELEASE-NOTES-1.1.0.txt`、`docs/安装与升级.md`、
  `docs/发布检查清单.md` 的 R-18c 节；证据 `dist/verify/r-18c/`、`dist/r18c-*.log`。
- **未部署**；待文件线 review 通过后由 R-18d 部署。

## 红线

- 不伪造测试/冒烟/矩阵；不改鉴权与安全头；生产只动 ZaoBot；R-18a/R-18b 不部署。
