# C4-02：WAF jail block.log 保障的合并门禁

> 状态：**待派发**。Cycle 4，2026-12-05。
> 依赖：C4-01 已交付并通过主模型审查。
> 范围：**不改代码**，只跑门禁。
> **不部署生产**。

## 1. 顺序（固定）

1. `python scripts/devbox.py build`（先构建；冒烟用 release 二进制，且确认 build 晚于源码改动）。
2. `python scripts/devbox.py check` → 记录 `CHECK OK fmt clippy test=N`。
3. 前端（本轮未改前端，但按门禁规则仍跑）：
   ```
   cd web-next && npm test
   cd web-next && npx tsc --noEmit
   cd web-next && npm run build
   ```
4. 冒烟第 18 段：
   ```
   python scripts/smoke-agent.py --sections 18
   ```
   - 判据：出口码 0、`0 FAIL`。
   - 说明：第 18 段**不会**真的启用 jail（它不写宿主 `/etc/fail2ban`），
     新增的 block.log 创建路径由 C4-01 的单测覆盖；本段用于确认 f2b 状态/封禁/解封、
     防火墙、WAF 页签等既有链路无回归。
   - 若失败，如实贴日志（路径 `dist/verify/c4-02/smoke-18.log`），不得改断言。

## 2. 报告

1. `build` 结论行与 release 二进制 mtime；
2. `CHECK OK … test=N` 原文；
3. npm 的文件/用例数、tsc 退出码、build 入口文件；
4. 第 18 段冒烟 PASS/FAIL 与耗时、NOTE 原文；
5. 任何失败或与预期不符之处。

## 3. 硬性约束

- 不改产品代码 / 文档 / 冒烟脚本（本轮没有冒烟改动）。
- 不部署；不碰生产与 FRF 其它项目。
- `check` 或冒烟失败就如实报告，不得放宽断言。
