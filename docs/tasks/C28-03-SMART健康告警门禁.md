# C28-03：SMART 健康/温度告警门禁

> 状态：**已完成**。Cycle 28，2026-12-06。
> 依赖：C28-01/02。只验证，不改代码；不部署。

## 1. 门禁

1. `python scripts/devbox.py check`（fmt/clippy/全量 Rust；记录 test=N）。
2. `cd web-next && npm test` 两次；`npm run build`；`python scripts/devbox.py build`。
3. 冒烟第 26 段（M19 告警链路）一次；记录 PASS/FAIL/NOTE。

## 2. 接口/行为

- 预览实例：
  - 创建 `disk_health` 规则（threshold 0, gt）与 `disk_temp` 规则（threshold 55, gt），
    API 200；无 smartctl 时评估器无样本、规则状态不变、不发通知；
  - 规则列表返回 metric 原样；删除清理。
  - 401 抽查。
- 若能用 Fetch/后端夹具注入 health failed，验证 pending→firing 文案；不能则注明单测覆盖。
- 不写盘、不装包、不执行 SMART 自检、不连接外部。

## 3. 视觉

- `/alerts?tab=rules` 规则对话框选 disk_health/disk_temp：单位/提示/suggestedOp；规则行条件文案；
- 1440/390 无横向溢出；控制台错误 0。
截图 `dist/verify/c28-03/`。

## 4. 报告

CHECK/前端/build/冒烟；API/状态结果；截图/夹具；未达标/未覆盖。
