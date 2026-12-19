# Zao Bot 演进路线（2026-12-10）

- 状态：执行路线，随调研/审计结果调整细节
- 产品基线：ADR-059
- 当前实施：ADR-060 / ZAO-01（持久 Bot 与隔离记忆）
- 领域边界：`docs/ZAO-Bot领域模型.md`
- 原则：一次交付一个可用闭环；不把未来客户端/多机能力提前塞进当前迁移。

## 阶段 A：持久 Bot 与隔离记忆（ZAO-01）

**用户价值**：从“一个 Agent 窗口”变成“多个可长期存在的 Bot”。

交付：

- 默认 Bot 与旧会话/模型设置兼容；
- Bot 创建、命名、指令、归档与删除；
- Bot 级隔离记忆的增删改查；
- 对话、运行、审批与审计关联 Bot；
- 模型输入只包含当前 Bot 的指令、记忆与授权上下文；
- Web Bot 列表/切换与现有流式对话体验。

明确不做：例行任务、应用、computer、原生客户端、密码库、OS 进程拆分。
通过标准：两个 Bot 不串记忆/会话，旧数据无损，负测覆盖越权与 secret，
实现/测试由子智能体完成，规划者按任务书验收。
当前状态：实现中，独立审查发现 P0/P1/P2 缺陷；以 `docs/verify/zao-01/security-review.md`
为修补门槛，ZAO-01V 通过前不进入 ZAO-02。

产品调研：`docs/research/zao-bot-architecture-research.md`（Rakazo/OpenClaw）。

实施依据：`docs/ADR-060-Zao-Bot持久实体与隔离记忆.md`、
`docs/tasks/ZAO-01-持久Bot与隔离记忆.md`、`docs/tasks/ZAO-01-验收矩阵.md`。

## 阶段 A+：Bot 日常能力（2026-12-11，穿插在 A/B 之间）

**用户价值**：Bot 不只是“能对话的运维助手”，而是可长期使用的个人 Bot。

已完成或进行中：

- 侧栏 Bot 分组与助理工作台（真实待批准、计划、运行、Bot 摘要）；
- 语音输入与朗读回答：浏览器原生能力，不经服务器，不写入会话；
- 技能目录：只列真实已启用能力；浏览器、云电脑、MCP、知识库均已落地；
- 知识库（ADR-066）：按 Bot 隔离的用户自写 Markdown，CRUD + 启停，对话时按预算作为不可信数据注入；
- 预设（ADR-067）：用户级可复用指令模板，`/assistants/apps?tab=presets` 管理，Bot 编辑弹窗可载入，不携带能力或上限；
- 连接器（MCP，ADR-068）：v1.1 已实现（Streamable HTTP、只读直调、写/未知工具逐次审批、Bot grant、审计）；
- 应用页：预设、技能、连接器、云电脑合并到 `/assistants/apps`，页内标签切换，旧路径重定向；
- 浏览器 / 云电脑（ADR-065 v1）：同一个 Playwright MCP worker；headless 浏览器与 Xvfb/noVNC 桌面模式；浏览器在云电脑桌面内；open/read/click/type/close，click/type 逐次审批；Bot 上下文隔离、白名单与私网阻断。
- **单管理员方向（ADR-071，2026-12-12）**：Bot 只面向管理员本人；撤销成员账号与云电脑共享租约，保留管理员自有的设置 › 设备与 `/api/v1` 第一方客户端。rootless Podman 运行时保留。

下一步候选：Vault/远端机器桌面、原生客户端；P3 microVM 不属于当前单管理员方向。rootless Podman 已实现并通过真实容器 E2E（`docs/verify/zao-computer-p2/report.md`）。

## 阶段 B：Bot 例行任务（ZAO-02）

**用户价值**：Bot 能在指定时间主动执行已授权的任务，而不只是被动对话。

前置设计：

- 例行任务绑定 `bot_id`、启用状态、时区/计划、任务类型与参数；
- 第一版只允许明确白名单的低风险任务，例如只读巡检、已有受控备份；
- 不能定时执行任意 shell、任意 SQL、危险剧本或提升权限；
- 复用 ADR-042 的 systemd timer 一次 tick 思路，不恢复常驻循环；
- 重叠跳过、失败不自动重试、停机不补跑；
- 每次触发有 Bot、任务、运行、审计的完整关联；
- 模型生成的“记住每天几点做某事”不能直接创建高权限任务。

已实现（2026-12-11，ADR-061 / ZAO-02，验收 `docs/verify/zao-routines/report.md`）：

- v27 `bot_routine_runs` 回执、配置/策略 revision、时区与下次运行；
- 固定 timer tick 事务抢占：同一 occurrence 只执行一次，迟到/重叠/锁忙跳过，不补跑；
- 仅 `host_inspect` / `site_backup` / `db_dump` 三种固定任务，不调用模型、不接受任意命令/SQL/路径；
- Agent「例行任务」页签：创建/编辑/启停/手动执行/回执历史，dormant 兼容；
- 第一版不发通知，`delivery_status` 恒 `not_requested`；Docker 托管连接暂不开放例行导出。2026-12-12 已扩展按 routine 显式 Webhook 通知（成功/失败/跳过、测试发送、投递独立于执行；`docs/verify/zao-notify/report.md`）。

## 阶段 C：统一客户端契约（ZAO-03）

**用户价值**：Web、未来桌面端与移动端共享同一套真实后端契约。

调研已完成，见 `docs/research/zao-mobile-desktop-research.md`。ADR-062 已采纳设计。
结论：

- 新增 `/api/v1/*` 第一方客户端契约，现有 `/api/bot/*` 与浏览器会话保留；
- 浏览器会话、设备 access/refresh token、自动化 API Key 三者分离；
- 默认 HTTPS JSON + 可恢复 SSE，WebSocket 只在明确双向场景加入；
- 先做稳定 Bot/session/message/run ID、持久事件序号/游标、幂等发送与设备撤销；
- 原生客户端先不要开发；用无头 HTTP/SSE 客户端验证断线、重启、双设备和撤销。

必须覆盖：API 版本与能力发现、设备配对/撤销、SSE 重放与快照、媒体上传、
推送提醒、多端一致性与离线语义。实施细节见 ADR-062 与 ZAO-03 任务书。

当前进度（2026-12-12）：ZAO-03A/B/C 均已实现并聚焦验收；统一全量门禁、标准构建与两路真实 E2E 已通过（`docs/verify/zao-unified/report.md`）。P2 rootless Podman 也已实现并真实 E2E 通过（`docs/verify/zao-computer-p2/report.md`）。剩余候选：Vault/远端机器、原生客户端。

## 阶段 D：Zao Bot 品牌与客户端（ZAO-04+）

- Web 品牌更名与产品文案统一；
- 根据阶段 C 契约做桌面端/移动端；
- 密码库与跨机器直连采用 ADR-064：凭据/连接/grant 分离，分阶段实施；
  阶段 A（Vault 与机器元数据）任务书已落成，阶段 B/C/D 待独立评审；
- App/Computer 采用 ADR-063 的显式 grant：默认拒绝、绑定资源、可撤销、可审计；
- 不把宿主桌面、Docker socket 或模型 Key 放进 Bot；
- 每步仍需威胁模型、审计、回滚与测试，不因无人值守跳过。

## 无人值守执行纪律

1. 调研结论必须区分仓库事实、官方文档与营销/二手信息。
2. 每个实现任务只改允许文件，测试由执行者运行并给真实结果。
3. 规划者阅读 diff、日志和证据验收；发现问题就派修补任务，不自己改实现。
4. 不访问真实生产，不把测试服务器当生产；部署需单独授权。
5. 测试按改动范围分级，不反复跑无关全量门禁。
6. 每完成一个闭环更新本路线与交接文档，然后继续下一阶段。
