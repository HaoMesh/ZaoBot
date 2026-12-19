# C7-02：WAF 拦截 Top 路径（前端展示）

> 状态：**待派发**。Cycle 7，2026-12-05。
> 依赖：C7-01（`WafStats.top_paths`）已交付并通过审查。
> 范围：`web-next/src/lib/waf.ts`、`web-next/src/pages/security/waf-overview.tsx`、
> `web-next/src/pages/security/waf.test.tsx`。
> **不部署生产**。

## 1. 数据契约

`GET /api/waf/stats` 的 `WafStats` 新增：

```json
"top_paths": [
  {"host":"example.com","path":"/admin","rule":"signature","count":12}
]
```

最多 10 条，已按次数降序；path 不含查询串。

## 2. `lib/waf.ts`

- `WafStats` 增加 `top_paths?: unknown`。
- 新增：

```ts
export interface WafPathHit { host: string; path: string; rule: string; count: number; label: string }

/** 归一化 top_paths：只认对象数组，缺字段跳过；最多 10 条。 */
export function wafTopPaths(stats: WafStats | null | undefined): WafPathHit[]
```

  - `host/path/rule` 用 `String()`；`count` 用 `Number()` 且非负整数（否则 0）；
  - `label` 用 `wafRuleLabel(rule)`；
  - path 为空或 host 为空时跳过（不伪造）。
- 不改 `wafTopIps` / `wafRuleDist` 行为。

## 3. `waf-overview.tsx`

在 `TopIpCard` 之后、`CoverageCard` 之前新增 `TopPathCard`：

- `Card` + `CardHeader`：标题「Top 路径」+ `Top 10` 小字；说明一句：
  「按站点 + 路径 + 命中规则聚合，路径已去掉查询串；可据此在「防护设置 → 误报豁免」里加白。」
- `DataTable` 列：站点（mono、truncate）、路径（mono、truncate）、规则（`wafRuleLabel`）、拦截次数（num）。
- 空态：「还没有拦截记录。」
- 只读：**不要**加按钮/写操作；不要新增接口。
- 390 下按既有 DataTable 行为，不引入页面横向溢出。

## 4. 测试（`waf.test.tsx`）

纯函数（≥ 3）：
1. 正常 3 条：字段与 label 正确，顺序保持。
2. 缺字段/非法 count/空 host/path：跳过或归零，不抛错。
3. 空/非数组：返回 `[]`。

组件（≥ 2）：
4. 总览渲染 Top 路径卡：站点/路径/规则 label/次数可见；`caption` 或 `aria` 可定位。
5. 空 stats：显示「还没有拦截记录。」，不出现表格行。

既有断言不放宽；若 `WafStats` 夹具需加 `top_paths: []`，属类型补齐，报告说明。

## 5. 验收

```bash
cd web-next && npx vitest run src/pages/security/waf.test.tsx
cd web-next && npx tsc --noEmit
cd web-next && npm run build
```

（全量 / check / 冒烟留给 C7-03。）

## 6. 硬约束

- 不新增接口/写路径；不改后端；`lib/**` 不 import components；无内联 style/外链/新依赖。
- 只读展示；UI 全中文；390 不横向溢出。
