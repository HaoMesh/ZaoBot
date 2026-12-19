# 云电脑共享观看 / 接管租约验收记录（历史，已撤销）

> **2026-12-12：本方向已撤销（ADR-071）。** 云电脑查看器恢复 owner-only，租约 API/共享链接/输入过滤 UI 已移除。以下记录仅保留为历史证据，不代表当前实现或验收依据。

- 日期：2026-12-11
- 范围：ADR-069 P1.2；复用 v25 `computer_leases`，owner 共享 viewer/controller、共享链接、服务端只读输入过滤、共享查看器 UI。
- 结论：**后端/前端门禁、合并标准构建与真实 release 二进制 API E2E 全部通过；共享租约可用（VNC 实际画面链路由既有 P1 整链 E2E 覆盖，本 E2E 使用 stopped 电脑验证授权/租约/404）。**

## 后端

- `crates/core/src/db.rs`：`ComputerLeaseRow` 增加 `username`；TTL 300..86400 clamp；`create_computer_lease`（IMMEDIATE 事务，owner 校验、目标 active/非 owner、同 computer+target 撤销旧租约、controller 接管独占）、`list_computer_leases`、`revoke_computer_lease`、`active_computer_lease`、`get_computer_for_user`；无新迁移。
- `crates/server/src/routes_computers.rs`：
  - `GET/POST /computers/{id}/leases`、`DELETE /computers/{id}/leases/{lease_id}`（owner only；POST `{username, mode, ttl_secs}`，返回 `share_path`，审计 `computer_lease_created/revoked`）。
  - `GET /computers/{id}/viewer-access`：owner 为 controller，active lease 返回 viewer/controller；无租约/过期/撤销/停用/跨用户 404。
  - `viewer`、`viewer-password`、WS proxy 从 owner-only 改为 owner 或 active lease；停止电脑 409；leaseholder 取密码写审计；查看器活动记 owner 的 last_active，审计 actor 为实际用户。
  - 服务端只读边界：`viewer_frame_allowed` 按 RFB 消息长度逐条解析 binary frame；KeyEvent/PointerEvent/ClientCutText/未知/截断整帧丢弃；viewer 仅放行合法 binary + Ping/Pong/Close，Text 丢弃；controller 全转发；owner 始终 controller。
- `crates/server/src/lib.rs`：注册三条租约/access 路由。

测试（FRF）：

```
panel-core --filter computer_leases   1 passed
panel-server --filter lease           7 passed
panel-server --filter computer       31 passed
panel-server --filter connector      12 passed（合并回归）
panel-server --filter health         23 passed（合并回归）
fmt-check                             通过
clippy -p panel-core -p panel-server -p panel-cli  通过
rustfmt --check                       FMT_OK
```

## 前端

- `web-next/src/lib/agent/computers.ts`：Lease/ViewerAccess 类型与 list/create/revoke/viewerAccess API；安全错误文案。
- `computer.tsx`：owner 详情“共享”对话框（用户名、viewer/controller、1h/8h/24h、active 列表、撤销、复制链接）；共享者不出现在电脑列表。
- `computer-viewer.tsx`：改用 `/viewer-access`；viewer lease 设置 `viewOnly: true`、`resizeSession: false`，显示“所有者/仅观看/接管”；服务端过滤是最终边界。
- 测试：FRF 合并 `tsc` 通过；`computer.test.tsx` 13 + `computer-viewer.test.tsx` 10 + `connectors.test.tsx` 14 + `apps.test.tsx` 99 = 4 文件 136 项通过；agent 相关 12 文件 180 项通过；标准 `npm run build` 通过 43.254s（139 文件 / 7,812,262 B，逐文件 sha1 一致，index `4b21e65b…`）。

## 安全与残余风险

1. **VNC 密码发给授权 leaseholder**：原生 RFB 需要密码；密码经审计、不落日志，VNC 端口仍只回环且仅经面板代理。宿主被控时密码可能被复用，是接受的残余风险。
2. 撤销/过期/停用只拒绝新握手；已建立的 WebSocket 不会被强制断开，直到客户端关闭/重连；controller 独占切换同理。
3. viewer 只读过滤 fail closed：未知 RFB 扩展类型整帧丢弃；`resizeSession:false` 规避 SetDesktopSize；未来新增扩展需显式放行。
4. 只读租约是协作边界，不是对抗拥有面板终端/root 权限成员的隔离——所有成员仍有完整运维能力，可绕过查看器直接访问宿主。本产品信任边界仍是团队成员 vs 外部。
5. 共享者只能凭链接进入，没有“共享给我”列表；owner 撤销后链接失效但需刷新/重连。
6. 未 git 提交、未部署。

## 真实 API E2E（2026-12-11，FRF）

- `python scripts/devbox.py build --fresh` 通过 212.21s；release `panel 1.11.3`；独立临时数据目录与端口 20097（启动前空闲）。
- 管理员/两个 member 真实登录改密；owner 创建 stopped 电脑 `cmp_…`。
- `POST lease viewer member1` 201；列表 count=1、username/mode/TTL 正确；member1 `viewer-access` 200（stopped、mode=viewer、is_owner=false）。
- 先后为 member2/member1 创建 controller：controller 独占，列表只剩 member1/controller；member2 立即 404；member1 200 mode=controller。
- 撤销 member1 后 member1/member2 均 404；owner 对停止电脑打开 viewer 409 `computer_not_running`；owner 列表/详情仍 200。
- 共享者 `GET /computers` 200 但 count=0（owner scope），详情与创建租约均 404。
- 清理：进程停止、临时数据删除、20097 无监听、无残留脚本；未打印任何密码。
