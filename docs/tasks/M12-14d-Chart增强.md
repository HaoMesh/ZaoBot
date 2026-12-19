# M12-14d Chart 增强：线型权重、悬停格式、自动下限

> M12-25 监控页提出的四个组件缺口，影响真实可读性（不是锦上添花）。
> 先读 `js/ui/Chart.js`、`js/ui/Sparkline.js`、`js/lib/chart.js`、`js/pages/metrics/index.js`、
> `web-tests/ui-data-chart.test.js`、`web-tests/page-metrics.test.js`。

## 四个改动

1. **series 增加 `weight` 或 `dash`**：负载三条线都 accent 时，用
   `weight: 'strong' | 'normal' | 'light'`（映射线宽/透明度）**或** `dash: true`
   区分；两条都实现更好。默认行为不变。
2. **独立的 `tipXFormat`**：悬停提示的时间格式与坐标轴解耦。监控主图需要
   「轴 1h 只 HH:MM、悬停带日期」。
3. **`tipFormat(point, series)` 自定义**：允许把 `CPU 3.1%（峰值 12.0%）` 合并成一行。
   返回字符串数组，Chart 按行渲染；不传时保持现有自动格式。
4. **`yDomain:'auto'` 的 `yFloor`**：自动上限但最低值可指定（监控负载用 1）。
   与现存 `yDomain` 数组写法并存兼容。

## 同时更新监控页（让它真正用上）

- 负载三条线：`weight: strong/normal/light`（load1 最实、load15 最淡），
  不再用 accent/muted/ink 三色
- 悬停时间用 `tipXFormat`（带日期）
- CPU 悬停合并成一行 `CPU 3.1%（峰值 12.0%）`
- 负载用 `yDomain:'auto', yFloor:1`，删除 store 里的 `niceCeil` 手算（或保留函数但不再使用，
  以最小改动为准）

## 可改文件

```
crates/server/web/js/ui/Chart.js
crates/server/web/assets/css/components-data.css  只加 weight/dash 类（无十六进制）
crates/server/web/js/pages/metrics/**
crates/server/web-tests/ui-data-chart.test.js
crates/server/web-tests/page-metrics.test.js
```

不许碰别的组件、lib、其它页面、`next.html`、任何 `.rs`、`scripts/`。

## 测试（≥ 15）

| 组 | 用例 |
|---|---|
| weight | 三个权重类名与线宽/透明度；默认不变；图例色块跟随 |
| dash | 虚线系列与图例；与峰值虚线共存 |
| tipXFormat | 轴与提示格式不同；提示内容含日期 |
| tipFormat | 返回多行字符串数组；不传时旧格式不变 |
| yFloor | auto 下限 1；数据峰值低于 1 时上限仍 ≥1；显式 yDomain 不受影响 |
| metrics | 负载三条 weight 类；悬停合并行；主图轴不带日期、提示带日期；原有 63 条全过 |

## 验收

```bash
node scripts/web-test.mjs      # 全绿（当前 1171，只增不减）
node scripts/check-web.mjs     # 308
```

## 回复里说明

- 你最终实现的 series 字段与语义（weight 映射到哪些 CSS 值）
- 负载图在色弱下的区分度现在靠什么（线宽、透明度、虚线）
- `niceCeil` 的去留
- 对 Chart 既有调用方（Sparkline、kit-data）有没有影响
