# 修复：总览「需要处理」跳转链接过期

- 日期：2026-12-19
- 现象：总览「还没有配置模型」点进去落到设置页「账户」，不是模型配置页
- 根因：模型管理已从系统设置迁到 Bot → 设置（`/bot?tab=settings`，见 `pages/agent/index.tsx` 与 `settings-tab.tsx`），后端聚合 `routes_overview.rs` 仍返回旧链接 `/settings?tab=models`；设置页无 `models` 分段，非法值回落到 `account`

## 改动（crates/server/src/routes_overview.rs）

- `provider:none` 的 `href`：`/settings?tab=models` → `/bot?tab=settings`
- 同项 `detail` 文案：`在设置 → 模型添加一个端点` → `在 Bot → 设置 → 模型账号添加一个端点`
- 顺手修同类过期链接 `security:findings`：`/security?tab=audit` → `/security/audit`（安全页用路径分段 `/security/:section`，读的是 `params.section` 不是 `?tab=`）
- 测试 `attention_aggregates_services_certs_backups_models_and_disk` 增加 `provider["href"] == "/bot?tab=settings"` 断言

## 核对过的其它 href（无需改）

- `/services?state=failed`（services 页读 `state` 查询参数）
- `/sites?view=certs`（sites 页读 `view` 参数）
- `/settings?tab=backup`（settings 合法分段 backup）
- `/disks`、`/network`、`/services`

## 验证

- `cargo build -p zaobot-cli`（WSL）通过
- `cargo test -p zaobot-server --lib routes_overview`：45 passed / 0 failed
- 更新后的 `attention_aggregates_services_certs_backups_models_and_disk`：passed
- `cargo fmt --all --check`：通过
- 重启 dev（HTTP，pid 14615）后登录拉 `/api/overview` 实际返回：
  - `provider:none -> /bot?tab=settings | ...在 Bot → 设置 → 模型账号添加一个端点。`
  - `security:findings -> /security/audit | ...`
  - `backup:none -> /settings?tab=backup | ...`
- `GET /bot?tab=settings`、`GET /security/audit` 作为 clean URL 均返回 HTTP 200

## 未部署

- 仅改本地 dev 运行的二进制；未部署到 139 或任何服务器，未建 commit。
