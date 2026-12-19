# ADR-028 Agent 权限模式与直接执行

- 状态：已采纳（2026-11-28）
- 关联：ADR-003（工具层）、ADR-005（确认门）、ADR-014（异步执行与进度）、ADR-021（受限包安装）、ADR-026（危险剧本再认证）

## 1. 背景

面板从「人工运维工具集合」转向「以 Agent 为主」。旧设计里，Agent 只能读，
所有写操作必须提交待批准提案，再由人打开「待批准」页点击批准。随之而来的是
一组独立的自动化页面：剧本库、定时、执行记录、待批准。它们与 Agent 页并列，
把首屏导航撑得很长，操作路径也与「直接跟 Agent 说」冲突。

用户明确要求：Agent 应该能在对话里设置权限，拥有最高权限，不再跳转到其他
页面批准。

## 2. 决策

### 2.1 移除独立自动化页面

从导航、路由与产物中删除：

- `/automation/playbooks` 剧本
- `/automation/schedules` 定时
- `/automation/runs` 与 `/automation/runs/:id` 执行记录
- `/automation/drafts` 待批准
- 侧栏「自动化」分组

后端剧本引擎、`playbook_runs` 表与执行审计保留：它们是 Agent 的执行层与
可追溯记录，不是「页面」。旧 `/drafts` API 与已有提案数据暂不删除，避免
升级时丢数据；新前端不再暴露入口。

### 2.2 Agent 权限模式

对话请求新增 `permission` 字段，取值：

| 值 | 名称 | 行为 |
|---|---|---|
| `read` | 只读 | 只有只读工具 |
| `plan` | 计划 | 只读 + 输出计划，不执行 |
| `auto` | 自动 | 可执行非危险、无敏感参数的剧本；危险剧本拒绝并提示切权限 |
| `bypass` | 绕过权限 | 可执行全部剧本，包括 `danger: true` |

前端默认 `bypass`（用户要求最高权限），值保存在 `localStorage`。后端在请求
缺省时按 `read` 处理：旧客户端升级后不会突然获得执行权。非法值返回 400。

### 2.3 `run_playbook` 工具

新增 Agent 工具 `run_playbook`：

- 参数：`playbook_id`、`params`、原因（可选）。
- 只接受剧本引擎里已存在的剧本；没有任意 shell / 文件 / 权限工具。
- `auto` 模式拒绝 `danger` 剧本、`requires_reauth()` 剧本（含步骤/回滚里带
  `ACTION_REAUTH` 动作的自定义剧本）与任何敏感/口令参数；`bypass` 直接放行。
  只查 `danger` 会漏掉「自定义 `danger: false` + `runtime_install`」这类剧本，
  2026-11-29 审查后两者都查。
- 与网页手动执行共用全局 `run_gate`，不会并发跑两个剧本。
- 每次执行先写 `playbook_runs`（`trigger=agent`），结束后更新状态与报告；
  写 `playbook_run` 审计（含 run_id、剧本、脱敏参数与原因）。
- 工具结果返回 `run:<run_id>` artifact；Agent 对话内联渲染执行结果卡片，
  可打开完整报告。没有独立「执行记录」页。

### 2.4 提示词

系统提示词按工具清单判断是否有 `run_playbook`：有执行工具时说明「你有执行权」
并要求如实报告；没有时说明「只有只读工具」，不再出现「提案必须由人批准」。
工具返回 `permission_denied` 时，模型应让用户切换权限，而不是换参数重试。

## 3. 安全影响

- 面板以 root 运行；`bypass` 等于把危险剧本的直接执行权交给 Agent 和模型。
  这是管理员显式选择，首次明确写在权限下拉的说明里。
- 执行仍受 ADR-007 白名单、ADR-021 包安装限制与 ADR-027 敏感宿主写拒绝约束，
  但**不再经过 ADR-026 的当前密码再认证**。`start_run_allowlist` 扫描允许
  `propose::run_playbook` 直接调用 `Engine::run`，这是本 ADR 的有意变更。
- 每次执行都有 run 记录与审计；失败如实返回。没有「看起来执行了」的路径。
- `auto` 模式不提供危险剧本的自动确认；需要时切 `bypass`，不做隐式升级。

## 4. 兼容与残留

- `propose_playbook` 工具不再暴露给模型，`propose` 代码与 `/drafts` API 保留
  作为历史数据兼容；旧会话中的 draft artifact 以纯文本展示。
- 1.8.1 起后端不再在启动时 spawn 定时调度（`scheduler` 模块保留，历史计划不触发）；
  `playbook_schedules` 数据保留，后续如彻底删除需单独迁移。
- 快捷入口白名单收窄为 10 个固定页面，旧的 `/automation/*` 快捷入口在读取时
  回落默认值。

## 5. 2026-12-09 修订：Plan 可直执行低风险剧本

用户反馈「Plan 模式只能出计划」对日常低风险动作过严。据此：

- `plan` 的行为改为：直接执行**低风险**剧本（非 `danger`、`requires_reauth()`
  为 false、无 `sensitive: true` / `secret` 参数）；其余动作仍只生成提案等人工批准。
- `auto` / `bypass` 行为不变；`read` 仍只有只读工具。
- 三条检查在 `propose::run_playbook` 里与对话页共用同一实现，MCP 的
  `zaobot_run_safe_playbook`（`execute` scope）也走这条护栏，没有第二套规则。
- 低风险直执行仍写 `playbook_runs`（`trigger=agent`）与 `playbook_run` 审计；
  失败如实返回。危险剧本不因本次修订获得任何自动执行能力。
