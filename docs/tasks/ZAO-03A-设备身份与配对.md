# ZAO-03A：设备身份与配对（阶段任务书）

- 日期：2026-12-12
- 状态：**可派发实施**（ZAO-03 步骤 1+2）
- 依据：`docs/tasks/ZAO-03-统一客户端API与可恢复事件.md`（完整契约）、`docs/ADR-062-第一方客户端契约与可恢复运行.md`
- 目标：先交付第一方客户端的安全设备身份与配对闭环，不铺开 run/event/SSE/附件。

## 范围

1. `/api/v1` 骨架、coded error、`V1Authn`、`BrowserAuth`、`/api/v1/capabilities`、`/api/v1/openapi.json` 骨架。
2. v28 迁移：`client_devices`、`client_pairings`、`client_device_tokens`（按完整任务书 §4；不建 run/event/附件表）。
3. 设备配对：浏览器创建/列表/批准/拒绝；客户端 claim（code→claim secret）、status、exchange（Ed25519 proof）；TTL、限次、一次性、并发安全。
4. 设备 token：access/refresh 哈希存储、15 分钟/90 天 TTL、轮换、重用检测与整设备撤销、scope `bot.chat`（本阶段仅设备自身端点可用）。
5. 浏览器设备列表/撤销；浏览器改密撤销该用户全部设备；审计（不含任何密钥材料）；账号停用/删除级联。
6. 无头 HTTP 测试覆盖配对全流程、错误/过期/重复、并发、跨用户、撤销、改密、API Key/cookie 不得访问设备 API。

## 非目标

- 不实现 `/api/v1/bots`、sessions、messages、runs、events、SSE、附件、幂等发送；capabilities 不宣称这些能力。
- 不做配对 UI、原生客户端、推送、WebSocket、生产部署。
- 不改现有 `/api/bot/*`、API Key scope、playbook、vault、TOTP 行为（改密撤销设备除外）。
- 不把设备凭证当 API Key；`/api/v1` 拒绝 cookie/API Key。

## 完成定义

- v28 迁移幂等、旧库升级、`PRAGMA foreign_key_check` 通过；完整任务书 §4 的状态机/事务/负测通过。
- `zaobot-core --filter client_`、`zaobot-server --filter device_`/`v1_`、fmt-check、clippy 通过；测试数量非 0。
- 无头配对 E2E 使用临时 data_dir/端口，不触碰真实服务；记录命令与结果。
- 更新 `docs/tasks/ZAO-03-验收记录.md`（或阶段记录）由 lead 统一维护。
