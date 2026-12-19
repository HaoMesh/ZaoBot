# 每对话云电脑与工具隔离验收

- 日期：2026-12-12
- 范围：每个 Bot 会话自动配置并启动一台独立云电脑；Agent 只看到当前会话的电脑工具；手动连接器保持全局。
- 结论：**后端、前端、release 构建与真实 release E2E 全部通过。`panel-core` 267、`panel-server` 1684、`panel-cli` 36（合计 1997，0 失败），fmt-check 与 clippy 通过；前端 115 文件 / 2616 测试与标准构建通过；真实 release E2E 40/40 通过（含 375 工具条、会话电脑自动创建、启动到 running、删除会话即清理）。未部署、未 git 提交。**

## 设计

- v32 `computers.session_id` + 唯一索引；会话删除级联。
- 新会话自动 `ensure_session_computer_async`：同步建行，后台启动与工具发现，首条消息不再等待 20 秒健康检查。
- `AgentTools` 注入 session；MCP 查询只放行当前 session 的 `owner_kind='computer'` 连接器；manual 连接器仍按 Bot grant。
- 手动电脑配额（每用户 3 / 整机 8）只统计 `session_id IS NULL`；会话电脑受端口/display 上限约束。
- 前端电脑列表显示「对话专用」；查看器仍 owner-only。

## 门禁

- 后端（FRF）：`panel-core` 267 / `panel-server` 1684（1 ignored）/ `panel-cli` 36，共 **1997 passed / 0 failed**；fmt-check、clippy 通过。
- 前端（FRF）：`tsc` 通过；全量 **115 文件 / 2616 测试**通过；标准构建 **134 文件**，`index.html` sha1 `0e15a520…`（输入框底栏工具条改造后的构建）。
- 最终 release（FRF）：`cargo build --release -p panel-cli` 220.8s，`panel 1.11.3` 20,531,208 B，sha256 `03202d4a…8765c`；内嵌上述前端产物。
- 真实 release E2E：**40/40 通过**（FRF 临时实例，root 运行以走真实 `systemd-run`，端口 20105、独立 `/tmp/zao-session-*`；脚本 `.claude/zao-real/session_computer_e2e.py` + `single_admin_acceptance.mjs`；结束后进程、端口、临时目录与 `/run/zao/computers` 均已清理）。

## 真实 E2E 覆盖

- 登录、`/api/auth/me` 单管理员、权限三档、无顶部页签、模型/上下文/权限都在输入框里、Bot 管理、设置七档无成员。
- 375 视口：对话页无横向溢出，模型/上下文/权限仍在输入框底栏可见（截图 `docs/verify/zao-single-admin/agent-375.png`、`composer-tools.png`）。
- `/api/accounts` 404；`/api/v1/devices` 200；手动云电脑创建/列表/viewer-password、leases/viewer-access 404、页面无共享入口。
- 发一条对话 → 流里带会话帧 → 自动出现 `session_id` 绑定的云电脑（命名 `对话 · 你好，验收会话电脑`）→ 后台启动到 `running` → 云电脑页显示「对话专用」（截图 `docs/verify/zao-single-admin/session-computer.png`）。
- 删除会话 → 会话电脑行与连接器清理，列表不再出现；无页面异常、无 console error。

## 残余

- 会话电脑默认参与空闲停止；下次消息会重新启动并重试发现。
- 保留期级联删除会话时，runtime 停止与连接器删除由 reaper 的孤儿清理兜底。
- 进程运行时需要面板以 root 运行（`systemd-run` + `/run/zao/computers`）。非 root 实例上会话电脑会置 error、错误写进电脑行，对话本身继续；真实部署即 root，已按此验证。
- 未部署、未 git 提交。
