# 面板多账号与账号管理验收记录（历史，已撤销）

> **2026-12-12：本方向已撤销（ADR-071）。** 产品只保留单一管理员；`/accounts` 与设置 › 成员已移除。以下记录仅保留为历史证据，不代表当前实现或验收依据。

- 日期：2026-12-11
- 范围：ADR-070；v26 `users.is_admin` / `disabled`、账号管理 API、设置 › 成员页、禁用账号的登录/会话/API Key 拒绝。
- 结论：**后端核心、账号、登录、会话、CLI bootstrap 与 clippy/fmt 全部通过；前端 `tsc`、定向 77 个测试与标准 `npm run build` 通过，构建产物 139 个文件本地/远端 checksum 一致；真实 release 二进制多账号 E2E 24 项检查全部 PASS。**

## 后端

改动（6 个 Rust 文件）：

- `crates/core/src/model.rs`：`User` 增加 `is_admin` / `disabled`；新增不带密码材料的 `AccountRow`。
- `crates/core/src/db.rs`：v26 迁移（逐列 ALTER、已有账号全部提升为管理员、`user_version=26`、可重跑）；`find_user` 读取新列；`session_status` 增加 `u.disabled=0`；`api_key_by_hash` 用 LEFT JOIN 拒绝已停用创建者的 Key；新增 `create_account` / `is_admin` / `set_user_admin` / `set_user_disabled` / `active_admin_count` / `list_accounts` / `get_account`。
- `crates/server/src/routes.rs`：密码正确但 `disabled` → 403 `account_disabled` + `login_disabled` 审计，不签发会话；`/auth/me` 保留 `user_id` 并返回 `is_admin`/`disabled`（API Key 身份回退归属用户角色）。
- `crates/server/src/routes_accounts.rs`（新）：`GET/POST /accounts`、`PATCH /accounts/{id}`、`reset-password`、`logout`；admin 门禁、用户名规则、`username_taken`、`last_admin`、`cannot_modify_self`、停用/重置撤销会话、审计不含口令。
- `crates/server/src/lib.rs`：注册模块与五个短组路由。
- `crates/cli/src/main.rs`：抽出 `bootstrap_admin`，首个管理员 `is_admin=1`；已有用户时不重建。

测试原文（FRF）：

```
test -p panel-core
test result: ok. 221 passed; 0 failed; ...
test -p panel-server --filter account
test result: ok. 9 passed; 0 failed; 1574 filtered out; finished in 4.13s
test -p panel-server --filter login
test result: ok. 77 passed; 0 failed; 1506 filtered out; finished in 4.57s
test -p panel-server --filter session
test result: ok. 40 passed; 0 failed; 1543 filtered out; finished in 5.26s
fmt-check
[fmt-check] 通过  3.14s
clippy -p panel-core -p panel-server -p panel-cli
[clippy] 通过  31.48s（-D warnings，无 warning）
test -p panel-cli --filter bootstrap
test result: ok. 1 passed; 0 failed; 35 filtered out; finished in 1.15s
```

覆盖要点：v25→v26 升级与幂等、新库默认成员、已有账号管理员、最后管理员/自我操作保护、创建与重置一次性临时密码、停用/重置撤销会话、禁用账号登录与残留会话、API Key 禁用拒绝、审计无明文口令、CLI 首启管理员。

## 前端

改动：

- `web-next/src/lib/accounts.ts`（新）：账号列表/创建/PATCH/重置/踢下线数据层；一次性临时密码不落 storage/toast/URL；机器码安全文案。
- `web-next/src/pages/settings/members-section.tsx`（新）与 `members-section.test.tsx`（新）：成员列表、角色/状态/最后登录/在线会话、新建、一次性临时密码弹窗与复制、重置、停用/启用、角色切换、强制下线；当前账号不显示操作；最后管理员错误就地提示；窄屏表格自滚动。
- `web-next/src/pages/settings/index.tsx`、`settings.test.tsx`、`lib/settings.ts`：设置新增「成员」页签，仅 admin 可见；member 直达显示「仅管理员」且不请求 `/accounts`。
- `web-next/src/lib/services.tsx`：当前用户归一化 `is_admin`/`disabled`；缺失时按成员处理。
- `web-next/src/pages/login.tsx`、`login.test.tsx`：`account_disabled` 显示「该账号已停用，请联系管理员」。
- 构建产物写入并回拉 `crates/server/web/next`。

门禁原文：

```
cd /app/github/ZaoBot/web-next && npx tsc --noEmit
EXIT=0
vitest run src/pages/settings/members-section.test.tsx src/pages/settings/settings.test.tsx src/pages/login.test.tsx
Test Files  3 passed (3)
Tests  77 passed (77)
Duration  6.43s
EXIT=0
npm run build
✓ built in 16.68s
(!) Some chunks are larger than 500 kB after minification.（既有警告）
EXIT=0
```

- 产物 139 个文件本地/远端 sha1 一致；`index.html`、`settings-dTOYolmx.js`、CSS 等关键哈希一致。
- `settings-dTOYolmx.js` 含「成员管理只对管理员开放」「临时密码（仅此一次）」，确认新 UI 已嵌入。

## 真实二进制 E2E（2026-12-11，FRF）

- `python scripts/devbox.py build`：通过 209.38s；release `panel` 19,278,248 B，嵌入当前前端产物。
- 隔离运行：临时数据目录 `/tmp/panel-e2e-pic6pqw1`，端口 20094（启动前确认空闲），独立进程；结束后删除临时数据，未触碰其他面板/项目。
- 结果 `E2E_RESULT=PASS`，24 项检查全 PASS：
  - CLI 首启管理员：`is_admin=1 disabled=0 must_change=1`；banner 一次性密码可见（脚本输出已脱敏）。
  - admin 登录 200、`/auth/me` 200（`is_admin=True`、含 `user_id`）；改密前受保护接口 403 `must_change_password`；改密 200。
  - 创建成员 201（`is_admin=False`、`must_change=True`、临时密码长度 16）。
  - 成员首次登录 200；改密前 403；改密后 `/api/system/info` 200、`/api/accounts` 403 `admin_required`。
  - 停用成员 200；成员旧 cookie `/auth/me` 401；成员登录 403 `account_disabled`；启用后登录 200。
  - 管理员重置密码 200；成员旧密码 401；临时密码登录 200 且 `must_change=True`。
  - 审计共 13 条，含 `account_created`、`account_disabled`、`account_enabled`、`account_password_reset`、`login_disabled` 等；审计响应无一次性密码/新密码明文（`leaked=none`）。
- 清理复核：`ss -ltnp` 无 20094 监听、无残留进程、临时数据目录已删除。脚本自检的 `PORT_20094_RELEASED=false` 是 `bind()` 未设 `SO_REUSEADDR` 时被 TIME-WAIT 影响的假阴性；用 `SO_REUSEADDR` 可立即复用。

## 已知边界与残余风险

1. 账号只能停用，不能删除；避免 Bot/会话/审计归属丢失。
2. 所有成员拥有完整面板/运维能力，任何账号登录仍等价 root；admin/member 只区分账号管理。没有资源级 ACL/租户隔离。
3. 最后管理员保护是「读取活跃管理员数 → 写入」的非事务检查；极端并发同时降级/停用不同管理员时存在竞态。当前 2–3 人团队下概率极低，后续可用 SQLite IMMEDIATE 事务串行化。
4. 停用/重置会撤销 DB 会话，新 HTTP 请求与重连立即失败；已建立的终端/查看器 WebSocket 不会在服务端主动断开，直到客户端断开或页面关闭。
5. 重置密码不重置 TOTP；丢失 TOTP 需 `panel passwd --reset-totp`。
6. 前端为 jsdom 组件测试与生产构建；未做真实浏览器 UI 自动登录 E2E（后端真实二进制 E2E 见上节）。
7. 未 git 提交，未部署。

## 执行备注

- FRF 链路在门禁期间两次闪断：一次 `panel-server --filter account` 与一次 clippy 出现 `Connection reset by peer`，远端残留 devbox holder；确认无 cargo/rustc 进程后清理 holder 并复跑通过，不是代码失败。
- 前端与后端 devbox 并行时同步互相清理临时包，前端改用源文件 sha1 与实际构建产物校验；最终 139 个文件一致。
