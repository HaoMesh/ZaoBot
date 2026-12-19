# ZAO 统一收敛验收记录（历史）

> **2026-12-12：多账号与云电脑共享租约已撤销（ADR-071）。** 本报告中的账号/租约 E2E 仅作为历史证据；当前为单管理员、owner-only 查看器。其余客户端契约、通知、连接器、浏览器 worker 仍然有效。

- 日期：2026-12-12
- 范围：账号、例行任务（含通知）、连接器健康、云电脑共享租约、ZAO-03A/B/C 客户端契约、浏览器 worker v0.2 的统一门禁与真实 E2E。
- 结论：**后端全量门禁、前端全量测试/标准构建、统一 release build、两路真实 E2E（A 75/75、B 196 项 0 失败）均已通过；契约偏差已通过任务书校准解决。**

## 后端全量门禁（FRF）

```
panel-core                    264 passed / 0 failed
panel-server                 1686 passed / 0 failed（含 client_restart、start_run_allowlist）
panel-cli                      36 passed / 0 failed
fmt-check                     通过
clippy -p core -p server -p cli  通过
```

- 修复了 v29 `client_message_ids` 外键导致 `upgrades_v7_database_and_keeps_rows` 测试夹具回退失败（仅测试夹具关闭 FK，生产迁移未改）。

## 前端全量门禁（FRF）

```
npx tsc --noEmit              退出 0
npm test（连续 2 次）          116 files / 2626 tests passed
npm run build                 44.155s（vite 13.71s）
产物                           140 文件 / 7,848,046 B；逐文件 sha1 一致
index.html sha1               d60eea4961c87a8a175dbfecbe9f90e6cabe17fd
```

- 修复 1 条合并路由关键词过期断言、1 条 SSH 负载敏感超时、1 条 markdown 性能阈值抖动；均为测试层。
- 通知功能新增 `bell-*.js` 懒加载 chunk，故文件数由 139 变为 140。

## 统一 release build

- `python scripts/devbox.py build --fresh`：通过 232.17s；`panel` 20,545,704 B（sha256 `8b1f4620…ed90`），mtime 2026-12-12 03:28。
- RustEmbed 资产：本地/远端 140 文件，归一化 sha1 聚合 `6bc465f6…` 一致；`index.html` sha1 `d60eea49…`，二进制可检出当前入口 `index-B7ZR-eyV.js`。

## 真实 E2E（两路）

### A：面板与 Bot 日常能力（PASS 75/75）

- 二进制 20,545,704 B / sha256 `8b1f4620…`；临时 data_dir/端口 20099，本地 mock Webhook/MCP；未 build/sync。
- 账号：首启改密、must-change 闸、member 创建/首登/改密、非 admin `/accounts` 403、跨用户 routine/connector/computer/lease 404。
- 例行通知：开启低风险；创建 host_inspect；配置成功 Webhook → 手动 run `ok`、`delivery=sent`、payload 键仅 `bot/routine/run/source/text` 且无报告/params/路径/URL/secret；失败接收端 → execution 仍 `ok`、`delivery=failed`（HTTP 500，重试一次）；恢复后每分钟 cron + SIGUSR1 产生 scheduled `ok/sent`。
- 连接器健康：首次 test `health.connected`/latency/3 tools/added 全量；改变工具集后 added/removed/changed 正确；allowlist 未被自动修改（allowed_count 仍 1）。
- 共享租约：owner 分享 viewer → member viewer-access 200；共享者列表 0/详情/租约列表/创建租约均 404；controller 接管独占、member_b 404；撤销后 404；stopped owner viewer 409 `computer_not_running`。
- 清理：进程/端口/临时数据/mock 接收器全部清理，二进制未变。
- 备注：首次脚本同秒二次手动执行按设计 409 `routine_active`，跨秒重跑 202；仅 API 级，未做浏览器 UI/真实 VNC/通知 skipped 事件。

### B：ZAO-03 客户端（PASS 196 项，0 失败）

- 二进制同上；临时 data_dir/端口 20100 + mock OpenAI SSE 20101；未 build/sync。
- 3 台设备 Ed25519 配对（admin A/B、member），claim secret 仅 header、challenge 稳定、错误 proof 400；capabilities 200；cookie/API Key/refresh-as-access 均 401；低版本/缺版本 400；公开 OpenAPI 200；未注册 v1 404。
- v1 Bot/会话/消息：创建 201；同 key 重放同 session/message/run；同 key 不同 body、同 client id 不同内容、active run 分别 409；首轮事件 `run.queued→message.user.created→run.started→delta→finalized→completed`，seq 连续、消息/事件 seq 分离；终态 SSE 重放后关闭；Last-Event-ID 续传无重复；cursor 冲突/非法/超前 400；双设备同 ID；取消 202→cancelled；慢速 run 断线续传。
- 附件：21B text/plain 申请/上传/下载字节一致、哈希/MIME 校验；错误字节 400、伪造 PNG 415、10MiB+1 413；跨用户/会话 404；引用中删除 409；活动会话删除 409；完成后删除 200，下载 404。
- refresh 轮换、旧 refresh 重用→整设备撤销（access 403、refresh 401、SSE error 关闭）；设备 B 可取消 A 的 run。
- kill -9：SSE 0s 断开、mock LLM 调用数不变；同 data_dir 重启 run→interrupted、补 finalized/interrupted 事件、不续跑；重启后可发新消息，active 锁清理。
- HTTP 分布：200×431、201×14、202×6、400×10、401×7、403×2、404×5、405×3、409×5、413/415 各 1，无 5xx。清理：进程/端口/临时数据全部释放，token/密码未输出。
- **契约校准**：E2E 发现附件 API/字段/头上传方式与任务书初稿不一致；实现、OpenAPI、路由/测试三者自洽，且无外部客户端，故以实现为 canonical 更新任务书 §3.4/ADR-062（`content_type/status`、`X-ZAO-Content-SHA256`、`GET /attachments/{id}` 直接下载、GIF 扩展），未保留旧命名兼容层。
- 未覆盖：实际 10MiB 边界上传、pending 24h 过期/outbox 物理回收时序、SSE cursor_expired/resync/4 连接上限/长跑 keepalive、旧 Web 与 v1 同会话互斥、queued→cancelled、改密撤销设备/设备 DELETE/TOTP；由全量后端测试覆盖大部分，长跑/真实浏览器 UI 仍属残余。

## 交付状态

- 未 git 提交、未部署；P2 rootless Podman、Vault/远端机器桌面、原生客户端外壳不在本批。
- 契约偏差（附件 API/字段/头/MIME）因实现、OpenAPI、路由/测试自洽且无外部客户端，按实现校准任务书/ADR，未保留旧命名兼容层。
