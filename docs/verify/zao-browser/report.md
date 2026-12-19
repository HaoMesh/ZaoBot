# 浏览器（Playwright MCP worker）验收记录

- 日期：2026-12-11
- 范围：ADR-065 阶段 B v1；独立 Playwright MCP worker、面板「应用 › 浏览器」标签、MCP 会话头。
- 后续修正：面板已把浏览器作为**云电脑桌面内的能力**呈现（「应用 › 云电脑」，同一 worker 的桌面模式），见 `docs/verify/zao-computer/report.md`；本报告保留 headless 浏览器 worker 的验收记录。
- 结论：**worker 在 FRF 用真实 Chromium 通过 27+27+27 项检查；面板侧测试全绿。面板 HTTP API ↔ worker 的整链 E2E 未做。**

## 架构

- 浏览器不是第一方工具，而是**独立 Node/Playwright worker**（`workers/browser/`）以 Streamable HTTP MCP 接入，复用连接器的 allowlist、Bot grant、写工具逐次审批与审计。
- 工具：`browser_open` / `browser_read` / `browser_click` / `browser_type` / `browser_close`。
  - open/read/close `readOnlyHint=true`，直接执行；
  - click/type `readOnlyHint=false`，每次调用在对话里出现审批卡。
- 上下文按请求头 `X-Zao-Bot` 隔离；面板在 Agent 工具调用时附加该头（Streamable HTTP 与 legacy SSE 的 GET/POST 都带），连接器「测试连接」不带。
- 空闲 10 分钟回收，最多 8 个上下文；无持久化 profile、无扩展、无下载/上传、无任意 JS 注入。

## Worker 实测（FRF）

环境：Node `v24.20.0`、Chromium `156.0.8078.129`（`/usr/bin/chromium`）、`playwright-core@1.56.0`、`BROWSER_NO_SANDBOX=1`（测试机）。

- 套件 A（`BROWSER_ALLOWED_HOSTS=example.com,*.iana.org`）27 项全 PASS：
  - 无 token 401；health 鉴权；initialize 契约；notifications 202；5 个工具与注解；
  - open/read 成功；`browser_click` 跳到 apex `iana.org` 被 `*.iana.org` 正确拦截并关闭上下文；
  - `www.google.com`、`127.0.0.1`、`169.254.169.254`、`[::1]`、`localhost`、`file:`、`data:`、`mailto:` 全部拒绝；
  - 两个 `X-Zao-Bot` 上下文隔离；close 后 read 报错；错误 Content-Type 415。
- 套件 A2（加 `--disable-extensions`）重跑 27 项全 PASS。
- 套件 B（加入 `iana.org` 精确条目与私有/DNS 解析主机）27 项全 PASS：
  - click 成功落到 `https://www.iana.org/help/example-domains`；
  - `127.0.0.1.nip.io`、`localtest.me` 等解析到私有地址的域名被拒绝。
- 额外边界：1.1 MiB 请求体 413；空 allowlist 拒绝所有打开；缺 token 启动失败；第 9 个上下文拒绝；`max_chars` 截断；未知工具/错误 token；SIGTERM 关闭全部上下文。

日志与测试脚本在 FRF `/tmp/suite-a2.log`、`/tmp/suite-b.log`、`/tmp/zao-browser-worker/`（临时目录）。

## worker 工具 v0.2（2026-12-12）

- `workers/browser` 从 5 个工具扩到 10 个：新增 `browser_scroll`（up/down，1–20 档）、`browser_press`（13 键白名单）、`browser_select`（1–20 个 option value）、`browser_wait`（selector/text，100–10000ms，只读）、`browser_hover`；`open/read/click/type/close` 行为不变。
- 所有新工具严格 schema/`additionalProperties:false`，selector ≤2000 字符、wait 文本 ≤1000 字符；错误固定短句，不含页面 HTML/cookie/storage/secret；仍沿用 Bot 上下文隔离、allowlist、30s 超时与日志脱敏。写工具由面板按 `readOnlyHint` 逐次审批。
- 新增默认关闭的 `BROWSER_ALLOW_PRIVATE_HOSTS`（精确主机且仍须在 allowlist 内），仅供本地测试；启动打印警告。无豁免时 localhost/127.0.0.2/回环仍拒绝。
- 测试：`npm test`（Node v24.19.0、Chrome 159、playwright-core 1.56.0）20 项通过，覆盖 tools/list、open/read、scroll/press/select/hover/wait 成功与超时、非法 key/selector/values/timeout、额外参数、非 allowlist、localhost/127.0.0.2/非 http(s) 拒绝。
- 残余：私网豁免一旦对不可信页面开启会扩大可达面；嵌套滚动容器可能优先响应 wheel；wait 只匹配可见 DOM 文本（canvas/图片文字不可见）；select 按 option value 匹配；Linux 目标 Chromium 未在本轮复验。未跑面板真实 E2E/构建（统一阶段）。

## 面板侧

- `crates/server/src/mcp_client.rs`：`with_extra_header`；Streamable HTTP、legacy SSE GET/POST 都发送；测试 `extra_headers_are_sent_on_streamable_and_legacy_requests`。
- `crates/server/src/propose.rs`：Agent MCP 调用附加 `x-zao-bot`。
- 前端 `pages/bot/browser.tsx`：安装引导、worker URL/Token、创建/更新「内置浏览器」连接器、测试连接、状态/工具数/授权数、错误安全文案。
- `apps.tsx` 增加第四个「浏览器」标签（`?tab=browser` 深链）；技能页「浏览器操作」改为已启用，入口「配置浏览器」。
- 测试：`browser.test.tsx` + `apps.test.tsx` + `skills.test.tsx` + `connectors.test.tsx` 4 files / 29 tests passed；`panel-server --filter mcp` 57 passed；触碰文件 tsc 0 错误；fmt-check、clippy 通过。
- 最终回归（浏览器头部与关键词之后）：`panel-bot` 45、`panel-tools` 98、`--filter approve` 6、`--filter routes_agent` 45、`global-search` 14 全部通过；全局搜索「浏览器」命中应用页。
- 浏览器页 1024 宽度截图：`docs/verify/zao-browser/browser-tab-1024.jpg`。

## 使用流程

1. 在 FRF/服务器安装 worker：`cd workers/browser && npm ci`。
2. 以专用低权限用户启动：
   ```
   BROWSER_TOKEN=<长随机令牌> BROWSER_ALLOWED_HOSTS=example.com,*.example.org node server.mjs
   ```
3. 面板「应用 › 浏览器」填 worker URL（默认 `http://127.0.0.1:8790/mcp`）与 Token，保存并测试。
4. 到「连接器」标签允许工具、授权给 Bot。
5. 对话中让 Bot 打开页面；点击/输入会弹出审批卡。

## 未验证 / 风险

1. **面板 HTTP API ↔ worker 整链 E2E 未做**：worker 由 Node 测试脚本直连验证，面板侧由 mock/连接器测试验证；两侧契约逐字对齐，但未通过真实面板会话跑一遍。
2. 无截图、下载、登录态保存；外部 CDN 子资源会被 allowlist 阻断，页面样式可能不完整。
3. DNS rebinding：打开前解析一次，不做 IP 固定；依赖隔离进程 + allowlist + 面板审批缓解。
4. 页面可见文本是不可信数据，可能包含提示注入；面板按不可信输入处理。
5. `BROWSER_NO_SANDBOX=1` 会关闭 Chromium 沙箱；生产应以专用低权限用户运行并尽量启用沙箱。
6. 未提交 git，未部署生产。
