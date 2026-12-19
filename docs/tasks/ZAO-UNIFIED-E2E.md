# ZAO 统一真实 E2E（收敛阶段）

- 日期：2026-12-12
- 前提：全部功能代码收敛；前端标准构建产物已回拉；release 二进制 `build --fresh` 内嵌最终资产。
- 环境：FRF，临时 data_dir、独立端口（建议 A=20099、B=20100），不触碰真实站点/数据库/其他项目；结束清理进程/端口/数据。

## 场景 A：面板与 Bot 日常能力

1. 首启 admin 改密；创建 member；member 登录/改密；跨用户访问拒绝。
2. 创建/启用 `host_inspect` routine；配置按 routine Webhook（本地 mock 接收器），事件成功/失败/跳过；手动执行并核对：
   - run `ok`、`delivery_status=sent`、webhook payload 仅 source/bot/routine/run/text；
   - 关闭/失败 URL 时 run 执行不受影响，delivery=failed；
   - 计划触发（每分钟 cron + SIGUSR1）产生 delivered 回执。
3. 连接器健康：本地 mock MCP 服务提供工具集；创建连接器并测试，核对 health/latency/tools_count；改变工具集再测，核对 added/removed/changed；allowlist 不被自动修改。
4. 共享云电脑：创建 stopped 电脑；owner 分享 viewer 给 member → member viewer-access 200/mode viewer；创建 controller 给另一 member → controller 独占；撤销后 404；owner/共享者列表 scope 正确。
5. 清理临时数据/端口；无密码/token 写入报告。

## 场景 B：ZAO-03 第一方客户端

1. 设备配对全流程（浏览器 cookie 创建 → Ed25519 claim/approve/exchange），设备 access 调用 capabilities；API Key/cookie 访问设备 API 401；刷新轮换/旧 refresh 重用整设备撤销。
2. 用设备 token 调 `/api/v1/bots`、创建会话+首条消息（幂等 key）、同 key 重放、不同 body 409、active 409；mock LLM 完成 run。
3. 运行中/终态 SSE：`after`/`Last-Event-ID` 重放、重复/缺口、终态关闭；另一设备跟随；撤销后 SSE 关闭。
4. 附件：申请→上传（10MiB/哈希/MIME）→发送引用→授权下载；越权/哈希错/超限失败；删除/会话删除后 404、outbox 回收。
5. 重启：发送后 kill -9，重启；run/snapshot 为 cancelled/interrupted，无自动续跑，active 锁清理。
6. 旧 Web `/api/bot/chat` 与新 v1 同会话互斥；旧事件名/取消回归。
7. 清理临时 data_dir/端口/进程；报告原始 HTTP/SSE/测试输出与残留风险。

## 报告

- 写入 `docs/verify/zao-unified/report.md`：命令/测试数/HTTP 状态/SSE 事件/附件/清理/未验证项；不含密码/token/secret。
