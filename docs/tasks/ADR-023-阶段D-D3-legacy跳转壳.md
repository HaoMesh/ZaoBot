# ADR-023 阶段 D3：`/legacy/` 改为静态跳转壳（方案 A）

> 前置：D2 已完成并 review（旧 web-tests 已删，旧 UI 资产仍在）。D3 **保留**旧资产、`/v/`、`ZAOBOT_UI=legacy`；
> 只把 `/legacy/` 入口从「旧 UI」改成 CSP-safe 的静态跳转壳。D3 必须随一次正式发布上线后才允许 D4。

## 可改文件

```
crates/server/src/assets.rs               /legacy/ 跳转壳、/legacy-redirect.js、404 规则与测试
web-next/src/lib/security.ts              legacySecurityUrl/占位文案（如仍存活）
web-next/src/pages/security/index.tsx     PlaceholderTab（全六页签已迁移，确认死代码后收口）
web-next/src/pages/not-migrated.tsx       文案/旧版链接（若仍存活）
web-next/src/**/*.test.*                  相关测试
docs/安装与升级.md / ADR-023               D3 记录
```

不改 `crates/server/web/**` 旧资产、`/v/`、`/next/`、`ZAOBOT_UI` 行为；不删旧 UI。

## 行为

1. `GET /legacy/` 与 `/legacy/index.html`：**200** 静态壳（`text/html; charset=utf-8`，`Cache-Control: no-cache`），
   **无内联脚本**；引用外部 `/legacy-redirect.js`，`<noscript>` 给 `/` 链接。
2. `GET /legacy-redirect.js`：**200** `application/javascript`，`no-cache`；脚本读 `location.hash`：
   - `#/containers` → `location.replace('/#/containers')`（hash 不丢）
   - 无 hash → `location.replace('/#/')`
3. `GET /legacy/x`（任何非 `legacy/`、`legacy/index.html` 的路径）：**404**（开发模式也 404，不再服务旧文件）。
4. `/v/<hash>/…` 仍 200；`ZAOBOT_UI=legacy` 时 `/` 仍是旧 UI；`/next/` 不变。
5. 不再有 `/legacy/` 指向旧 UI 的链接：
   - `lib/security.ts` 的 `legacySecurityUrl` 若仍被引用：改为 `/#/security?tab=…` 或删除占位链接（六页签都已迁移，占位是死代码）；
   - `pages/not-migrated.tsx` 的旧版文案/链接改为「新版尚未提供」不再承诺 `/legacy`。
6. 不改变全局 CSP；外部脚本同源。

## 测试（≥8）

- `/legacy/`、`/legacy/index.html` 200 + 壳内容 + no-cache；`/legacy/x` 404（prod/dev）。
- `/legacy-redirect.js` 200 + content-type + no-cache。
- `/v/<hash>/…` 仍 200；`ZAOBOT_UI=legacy` 的 `/` 仍是旧入口（现有测试保留）。
- web-next：`legacySecurityUrl`/占位或 not-migrated 改动后的测试；tsc/build/npm test 两次。
- 浏览器（CDP，smoke --keep 或临时实例）：`/legacy/#/files` → `/#/files`、`/legacy/#/containers` → `/#/containers`、
  `/legacy/x` 404、`/v/<hash>/...` 200；截图 `dist/verify/d3/`。

## 验收

```bash
python scripts/devbox.py check                 # 2119 或只多不少
cd web-next && npm ci --ignore-scripts && npm run build && npm test   # 1333×2
PYTHONUTF8=1 python scripts/smoke-agent.py    # 两轮 762/0
```

- `/legacy/` 200/no-cache/外壳；`/legacy/x` 404；`/v/` 200；`ZAOBOT_UI=legacy` 的 `/` 仍旧 UI。
- 浏览器证据与截图；D3 记录进 ADR-023；D3 发布前不得删旧资产。