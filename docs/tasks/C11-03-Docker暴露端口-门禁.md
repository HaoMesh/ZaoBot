# C11-03：Docker 暴露端口的合并门禁

> 状态：**待派发**。Cycle 11，2026-12-05。
> 依赖：C11-01（后端）、C11-02（前端）已交付并通过审查。
> 范围：**不改代码**，只跑门禁。**不部署**。

## 1. 顺序

1. `python scripts/devbox.py build`（记录二进制 mtime）。
2. `python scripts/devbox.py check` → `CHECK OK fmt clippy test=N`。
3. `cd web-next && npm test`（两轮）、`npx tsc --noEmit`、`npm run build`。
4. `python scripts/smoke-agent.py --sections 18`（exit 0、0 FAIL；不改冒烟脚本）。
   - 第 18 段会跑 `/api/firewall`；新增 `docker_ports` 字段为增量，既有断言应不受影响。
5. 汇报。

## 2. 报告

build 与 mtime；`CHECK OK … test=N`；两轮 npm 数、tsc、build 入口；第 18 段 PASS/FAIL 与 NOTE；任何失败。

## 3. 硬约束

- 不改代码/文档/脚本；不部署；不碰生产与 FRF 其它项目。
- 失败如实报告，不放宽断言。
