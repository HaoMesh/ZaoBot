# ZAO-03A 设备身份与配对验收记录

- 日期：2026-12-12
- 范围：ZAO-03 步骤 1+2；v28 设备/配对/token、Ed25519 exchange、access/refresh、设备管理 API、`/api/v1` 骨架；设置 › 设备页。
- 结论：**后端聚焦测试、fmt/clippy 与无头配对 HTTP E2E 通过；设备页本地 tsc/115 项测试通过。按用户要求，统一前端构建与最终真实 E2E 留到全部功能收敛后执行。**

## 后端

- `crates/core/src/db.rs`：v28 `client_devices`、`client_pairings`、`client_device_tokens`，状态/唯一/外键与迁移幂等；配对/设备/token 事务方法。
- `crates/server/src/device_auth.rs`（新）：claim secret/challenge、Ed25519 exchange、access/refresh 轮换、重用检测整设备撤销、限流、审计。
- `crates/server/src/routes_v1.rs`（新）：`/api/v1/capabilities`、公开 OpenAPI、设备配对/刷新/撤销、浏览器设备管理；未注册 v1 路径 JSON 404。
- `crates/server/src/auth.rs`：`V1Authn`（只接受设备 access token，拒绝 API Key/cookie）、`BrowserAuth`（只 cookie）；`ApiError::RateLimited`。
- `crates/server/src/lib.rs`、`state.rs`、`error.rs`、`openapi.rs`、`assets/openapi-v1.json`；`routes.rs`/`routes_accounts.rs` 改密与重置密码撤销设备。
- `crates/server/Cargo.toml`：`ring 0.17`、`base64 0.22`；Cargo.lock 更新。

测试原文（FRF）：

```
panel-core --filter client_     14 passed
panel-server --filter device_  12 passed
panel-server --filter v1_      11 passed
panel-server --filter client_   6 passed
fmt-check                       通过
clippy -p core -p server -p cli 通过
```

无头 HTTP E2E：`v1_http_pairing_full_flow_revoke_and_refresh_reuse`，临时 data_dir/真实 `127.0.0.1:0` + reqwest，覆盖 claim/status 重复 challenge/错误 proof/正确 exchange/capabilities/refresh 轮换/旧 refresh 重用整设备撤销/改密/审计扫描；固定 RFC 8032 Ed25519 密钥。

## 前端

- 设置新增「设备」页签（所有登录账号）：创建配对（一次性 code、有效期）、pending/claimed/approved/consumed/rejected/expired 列表、批准/拒绝、已配对设备列表与撤销；配对码只在弹窗 state。
- 新增 `lib/devices.ts`、`pages/settings/devices-section.tsx` 与测试；settings 页签/深链更新。
- 验证：本地 `npx tsc --noEmit` 退出 0；`vitest` 9 文件 115 项通过（设备页 15、devices API 9）。未运行标准构建/真实后端联调，待统一阶段。

## 偏差与残余

1. exchange challenge 采用 `SHA-256(claim_secret_hash,pairing_id,approved_at,expiry)` 派生的 43 字符 base64url，而非每次新随机；status 可重复返回同一明文。仍有高熵 claim secret 与 Ed25519 proof，安全边界不变；若要求字面随机需新增明文列/内存态。
2. exchange 成功后保留 challenge 哈希（任务书 DDL 的 consumed CHECK 要求非空），重放因 status 非 approved 失败。
3. `X-ZAO-Client-Version` 版本门目前只在 capabilities（本阶段唯一设备业务端点）；refresh/revoke 未做版本门。
4. 账号停用不主动撤销设备行，认证每请求 JOIN `users.disabled=0` fail closed；重新启用后设备恢复可用。改密/重置密码会主动撤销。
5. 本阶段未实现 run/event/SSE/附件/聊天发送/Bot 管理；capabilities 与 OpenAPI 未宣称。
6. 未 git 提交、未部署；统一构建与全量 E2E 待全部功能完成。

## 后续

- ZAO-03B：持久 run/event、幂等发送与 Agent worker（进行中）。
- ZAO-03C：可恢复 SSE、resync、附件。
- 最终统一门禁/构建/E2E 时补设备页与真实后端的联调证据。
