# C28-02：SMART 健康/温度告警（前端）

> 状态：**已完成**。Cycle 28，2026-12-06。
> 依赖：C28-01 指标契约（并行开发，按契约 mock）。
> 范围：`web-next/src/lib/alerts.ts`、`pages/alerts/rule-dialog.tsx` 与测试。

## 1. 指标

`AlertMetric` 增加 `disk_health` / `disk_temp`；`METRICS` 增加：
- `disk_health`：label「磁盘健康」，unit「」，placeholder `0`，suggested `0`，suggestedOp `gt`；
  hint「0=全部通过；>0=存在失败磁盘。只统计可读 SMART 的盘；unknown/缺工具不告警。」
- `disk_temp`：label「磁盘温度」，unit「°C」，placeholder `55`，suggested `55`，suggestedOp `gt`；
  hint「取所有可读盘的最高温度；HDD 55°C、NVMe 70°C 是保守起点，按盘型调整。」
- `normalizeMetric`/`metricLabel`/select 自动包含。
- 新增 `isDiskHealthMetric` / `isDiskTempMetric`。

## 2. 文案/校验

- `conditionText`：
  - disk_health：`磁盘健康存在失败磁盘 持续 N 分钟`（若用户阈值不是 0，仍写 `> 阈值`）；
  - disk_temp：`磁盘温度平均/每个采样点 > 55°C 持续 N 分钟`（用现有聚合词）；
  - 不把 °C 写成 %。
- `ruleErrors`：disk_health 阈值只允许 0 或 1 的整数？本轮规则语义是 >0；允许 0 到 1 的数字，
  提示「0 表示只看是否存在失败」；disk_temp 0 < x ≤ 120。
- 规则对话框：
  - thresholdHint 增加磁盘健康/温度分支（不套 CPU/内存/磁盘百分比提示）；
  - durationHint 说明健康/温度按 15 分钟快照评估；持续 N 分钟需多轮快照满足；
  - metric select 出现两项；`suggestedOp` 生效。
- 告警列表 conditionText 显示新指标；事件值格式化：health 0/1 显示「通过/存在失败」，
  temp 显示 °C。保持未知 kind 原样。

## 3. 测试

- METRICS 包含两项；normalize/metricInfo/conditionText。
- 规则对话框选择 disk_health/disk_temp：阈值提示、单位、suggestedOp、ruleErrors 边界。
- 事件/规则行文本；390 对话框无溢出。
- 现有 alerts 测试通过。

## 4. 验收

```bash
cd web-next && npx vitest run src/pages/alerts src/lib/alerts.test.ts
cd web-next && npm run build
```

报告：指标/文案位置、测试计数、build、偏离。
