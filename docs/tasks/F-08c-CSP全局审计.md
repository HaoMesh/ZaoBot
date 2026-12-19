# F-08c Strict CSP 下 Radix 组件的全局审计与修复

> F-08a 在开发中发现 Radix `DropdownMenu` 在 Strict CSP（`style-src 'self'`）下产生 3 条内联样式违规；
> 该页改用 Dialog 操作面板后清零，但其它页面/顶栏仍使用 Radix 菜单/浮层。CSP 是面板的安全边界，不允许有违规。

## 要做的

1. **全量审计**：在冒烟实例（嵌入前端）上用 CDP 打开每个已迁移页面，逐一打开这些组件并记录 CSP 违规：
   顶栏用户菜单、页面「更多操作」菜单、Dialog、Sheet、Tooltip（若有）、Select、ToggleGroup、Command（若有）、
   Sonner/仓库 toast、Chart tooltip、聊天 Dock。
   产出 `dist/verify/f-08c/csp-audit.json`：组件 → 页面 → 违规文本（`style-src` 的 blocked URI）→ 次数。
2. **定位根因**：逐条判断违规来自
   a) Radix Popper/RemoveScroll 注入 `<style>`；
   b) 组件把 `style` 写成字符串由 HTML 解析；
   c) 其它第三方（Recharts/Shiki）。
   不同根因不同修法。
3. **修复原则**：
   - 优先用 CSP 安全写法：`modal={false}`、去掉 RemoveScroll、用 CSS class 定位/动画、避免 `<style>` 注入；
   - 若 Radix 某组件无法在 Strict 下安全工作，替换为 Dialog/Sheet 或自写浮层（沿用 F-08a 的「操作面板」做法）；
   - **不放宽 CSP**（不许加 unsafe-inline/nonce 例外）。
4. **回归**：修复后重新审计，`csp-audit.json` 为 0；四个宽度各页面菜单/对话框可正常打开与操作；
   聊天代码块（shiki）与图表 tooltip 也计入审计。
5. 测试：组件行为测试保持；新增一条「审计脚本可重复执行」的说明；浏览器证据 `dist/verify/f-08c/`。

## 验收

```bash
cd web-next && npm ci --ignore-scripts && npm run build && npm test   # ≥749，只增不减
cd .. && node scripts/web-test.mjs                                    # 1918
cd .. && python scripts/devbox.py build
python scripts/smoke-agent.py --keep                                  # 0 FAIL；审计在 keep 实例上进行
```

- `csp-audit.json` 违规为 0（修复前先记录基线数量）；控制台 0 error；四宽度与明暗。
- 不触碰 `crates/**`、`scripts/**`、旧前端。

## 回复里说明

- 审计覆盖的组件与页面；修复前的违规明细与根因分类
- 每个根因的修法与影响面；是否替换了组件（列出页面）
- 修复后审计结果；测试与冒烟数字；未验证项