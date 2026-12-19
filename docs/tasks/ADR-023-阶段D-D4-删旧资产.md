# ADR-023 阶段 D4：删除旧 UI 资产、`/v/`、`/legacy/` 壳与 `--dev-web`（不可逆）

> **执行结果注记（2026-11-24，D5 文档收口）**：D4 已按修订后的要求执行——**`/legacy/` 200
> 跳转壳与 `/legacy-redirect.js` 保留**（标题中的「删除 `/legacy/` 壳」作废，以正文与
> `dist/verify/d4/report.md` 为准）；旧 UI 资产、`/v/`、`--dev-web` 已删除。D4 未发布，
> 随 R-14 发布 0.12.0。

> 前置：R-13（0.11.1）已发布并部署生产，D3 跳转壳已上线；D2 已删旧 web-tests。
> **本任务是阶段 D 唯一不可逆步骤**：删除旧 UI 源码/资产、`/v/<hash>/` 服务、`ZAOBOT_UI`/`UiEntry` 的旧界面分支、`--dev-web` 与 devbox 旧前端开发路径。
> **保留 D3 的 `/legacy/` 200 跳转壳与 `/legacy-redirect.js` 200**（不依赖旧资产）；只让 `/legacy/x` 404。
>
> 先 `python scripts/devbox.py snapshot d4-before`。保留 `crates/server/web/next/**`、`web-next/**`、
> 字体（`web-next/src/assets/fonts`）、`/next/` 分发/ETag/immutable、CSP/安全头、登录、同源 cookie/SSE/API。

## 删除

```
crates/server/web/index.html
crates/server/web/js/**            （132 文件，含 kit*.js）
crates/server/web/assets/**        （旧 css/fonts/img 副本；web-next 字体保留）
crates/server/web/vendor/**        （preact/hooks/htm）
crates/server/web/kit*.html
```

保留 `crates/server/web/next/**`（Vite 产物）。

## 代码收口

1. `crates/server/src/assets.rs`：
   - 删除 `UiEntry` 的旧界面选择分支、`serve_entry`/`serve_legacy_entry`/`rewrite_entry_urls`/
     `entry_etag`、`serve_prefixed`/`asset_build_hash`、旧 dev 分支
     （`dev_assets`/`inject_live`/`serve_dev_file`/WebSource Dev，按实际代码判断）。
   - **保留 D3 的 `serve_legacy_shell`/`serve_legacy_redirect_js`/`LEGACY_SHELL_HTML`/`LEGACY_REDIRECT_JS`**。
   - `/` 与 `/index.html` 恒返回 v2（`serve_next("")`）；`/next/*` 不变；`/legacy/` 与 `/legacy-redirect.js` 保留 D3 壳/脚本；
     其余 `/legacy/*` 与 `/v/*` 一律 404；继续带 CSP 与 no-cache/ETag 的 v2 入口语义。
   - `ZAOBOT_UI` 退场：**保留校验**，`legacy` 启动失败并提示「旧界面已从本版移除，请删除该环境变量」；`next` 可接受 no-op；
     其它非法值失败；加测试。
   - 删除/改写旧资产测试（约 15 个），新增：`/` 200 v2、`/next/` 200、`/legacy/` 200 壳、`/legacy-redirect.js` 200、
     `/legacy/x` 404、`/v/` 404、旧 `js/main.js` 等不带前缀 404、CSP 头仍在。
2. `crates/server/src/lib.rs`：**保留 ZAOBOT_UI 校验**（legacy/非法值启动失败、next no-op），只删除旧界面选择分支；
   路由/中间件不变。
3. `crates/cli/src/main.rs`：删除 `--dev-web`/`ZAOBOT_DEV_WEB` 参数与相关启动分支。
4. `scripts/devbox.py`：退役 `--dev-web` 相关 `web_stamp`/`pack_web`/`push_web`/`watch_web`/`dev`/`preview --dev-web`
   路径；preview 改为普通 release 二进制 + v2 嵌入资产（具体以脚本现状为准）。
5. `scripts/smoke-agent.py`：`--keep` 不再传 `--dev-web`（D3 后实例可用内嵌 v2）；其它段不动。
6. `web-next/VENDOR.md`：字体来源改 `web-next/src/assets/fonts`（不再指向将被删的旧 assets）。
7. `docs/ADR-023`：记录 D4 完成、不可逆、`/v/` 404、`ZAOBOT_UI` 移除、体积变化（D5 再做文档全收口）。

## 测试 / 验收（L3 破坏性，全量一次）

```bash
python scripts/devbox.py build --fresh
python scripts/devbox.py check                  # 2123 会下降（旧 assets 测试移除），记录新基线；fmt/clippy 绿
cd web-next && npm ci --ignore-scripts && npm run build && npm test   # 1333×2
PYTHONUTF8=1 python scripts/smoke-agent.py     # 两轮 762/0；--keep 不再 --dev-web
```

- `grep -rn "ZAOBOT_UI|UiEntry|serve_prefixed|asset_build_hash|--dev-web|/legacy/|/v/" crates/server/src crates/cli/src scripts web-next/VENDOR.md`：
  仅允许历史文档/注释；代码与脚本不得再引用。
- 运行时：`/` 200 v2、`/next/` 200、`/legacy/` 200 壳 + 脚本 200、`/legacy/x` 404、`/v/` 404、不带前缀旧资源 404；
   CSP 头/登录/`/#/...` 页面正常；`ZAOBOT_UI=legacy` 启动失败且提示正确，`ZAOBOT_UI=next` 正常。
- 二进制 stripped 体积记录（预计 -1.07 MiB，仍约 25MB，不承诺到 17.5MB 预算）。
- 冒烟两轮零残留、宿主不变。
- **不做生产部署**（R-14 统一发布）；生成 `dist/verify/d4/report.md`（若工具禁止写 .md，交回正文）。

## 回滚

- 源码回滚：`d4-before` 快照（含旧资产与代码）。
- 生产回滚：0.11.1 二进制 `zaobot.bak-0.11.0` 与数据备份。

## 回复

删除文件/目录统计、assets.rs 收口、ZAOBOT_UI/--dev-web/devbox/smoke 改动、check 新基线、npm/冒烟数字、
运行时 404/200、二进制体积前后、遗留 grep、未验证项。