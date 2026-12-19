# C16-02：可疑 cron 审计的合并门禁

> 状态：**待派发**。Cycle 16，2026-12-05。
> 依赖：C16-01 已交付并通过审查。
> 范围：**不改代码**，只跑门禁。**不部署**。

## 1. 顺序

1. `python scripts/devbox.py build`（记录二进制 mtime）。
2. `python scripts/devbox.py check` → `CHECK OK fmt clippy test=N`。
3. `python scripts/devbox.py test -p zaobot-discover`（确认新增 cron 测试在最终树上）。
4. `python scripts/smoke-agent.py --sections 18`（exit 0、0 FAIL；不改冒烟脚本）。
   - 第 18 段是安全冲刺（防火墙/SSH/fail2ban/WAF/日志），不覆盖 `/api/security` 的 findings；
     新 finding 由 `zaobot-discover` 单测与全量 check 覆盖，本段只查安全链路无回归。
5. 汇报。

## 2. 报告

build 与 mtime；`CHECK OK … test=N`；`zaobot-discover` 测试数；第 18 段 PASS/FAIL 与 NOTE；任何失败。

## 3. 硬约束

- 不改代码/文档/脚本；不部署；不碰生产与 FRF 其它项目。
- 失败如实报告，不放宽断言。
