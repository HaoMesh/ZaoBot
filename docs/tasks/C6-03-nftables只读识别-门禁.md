# C6-03：nftables 只读识别的合并门禁

> 状态：**待派发**。Cycle 6，2026-12-05。
> 依赖：C6-01（后端）、C6-02（前端）已交付并通过审查。
> 范围：**不改代码**，只跑门禁。
> **不部署生产**。

## 1. 顺序

1. `python scripts/devbox.py build`（先构建；记录 release 二进制 mtime）。
2. `python scripts/devbox.py check` → `CHECK OK fmt clippy test=N`。
3. 前端：`cd web-next && npm test`（两轮）、`npx tsc --noEmit`、`npm run build`。
4. 冒烟：`python scripts/smoke-agent.py --sections 18`（第 18 段，exit 0、0 FAIL）。
   - 本段用真 ufw 假二进制，`manager=ufw`，nftables 字段应为 `null`、不跑 nft；
     新增路径由 C6-01 单测覆盖，本段只确认防火墙/WAF/SSH 既有链路无回归。
5. 汇报。

## 2. 报告

1. build 结论与二进制 mtime；
2. `CHECK OK … test=N`；
3. 两轮 npm 文件/用例数、tsc 退出码、build 入口；
4. 第 18 段 PASS/FAIL 与 NOTE；
5. 任何失败 / 与预期不符。

## 3. 硬约束

- 不改产品代码 / 文档 / 冒烟脚本；不部署；不碰生产与 FRF 其它项目。
- 失败如实报告，不得放宽断言。
