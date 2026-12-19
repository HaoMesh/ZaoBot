# F-15c 旧 UI 动态 import 失败：自动重试 + 可读错误（`Failed to fetch` 的最后一处出口）

> 依据 F-15b 的「未验证/残留风险」：旧 UI 的 `RouteOutlet` 用 `import()` 按页加载模块，公网瞬断时
> 浏览器抛 `TypeError: Failed to fetch dynamically imported module`，`RouteOutlet` 直接把它渲染成
> 「页面加载失败 + 原生英文」，这正是用户点菜单切换页面时看到 `Failed to fetch` 的页面级来源之一。
> F-15b 已把 API 请求层的原生文本出口封住；这一处是剩下的那一处。

## 要做的（只改旧 UI）

1. `crates/server/web/js/app/RouteOutlet.js`：
   - `import()` 失败时**自动重试 1 次**，延迟 300ms（可注入 sleep 以便测试）；重试仍失败才进入 error。
   - error 文案不再使用 `error.message` 原文：统一显示「页面模块加载失败」，副文案「网络可能中断了，点重试再加载一次」。
     原始错误只写 `console.warn`（带 page 与 error），不进入 DOM。
   - 「重试」按钮沿用现有 `attempt` 逻辑（重挂 import）。
   - 缓存行为不变（成功后缓存组件）。
2. 新增测试 `crates/server/web-tests/app-route-outlet-retry.test.js`（或并入现有 app-router 测试）：
   - 假 importer 第一次 reject（TypeError `Failed to fetch dynamically imported module`）、第二次成功 → 组件渲染、无错误 UI；
   - 假 importer 持续 reject → 显示「页面模块加载失败」中文文案，DOM 不含 `Failed to fetch`；
   - 重试按钮触发再次 import（计数 +1）。
3. 不改新版（新版单 chunk，不在本任务范围）。

## 验收

```bash
node scripts/web-test.mjs        # 基线 1914，只增不减；新增用例全绿
python scripts/devbox.py check   # ≥1451，fmt 绿（不碰 Rust，但要确认全量仍绿）
python scripts/smoke-agent.py    # 一次普通轮，现有段 0 FAIL（可选；若跑，退出码 1 不许重跑凑数）
```

- 浏览器证据（`dist/verify/f-15c/`）：用 CDP 拦截某个页面模块请求前两次失败、第三次成功 → 页面正常显示；
  持续失败 → 显示中文错误与重试按钮，DOM/控制台无 `Failed to fetch` 文本进入界面（控制台 warn 允许）。
- 不碰 API 层、`web-next/**`、`scripts/**`、后端 Rust。

## 回复里说明

- 自动重试的实现与延迟；如何做测试注入
- 错误文案与 console 输出的分工（什么进 DOM、什么只进 console）
- 测试数、check 数字、冒烟数字（若跑）
- 注入实验的请求计数与截图
- 未验证项