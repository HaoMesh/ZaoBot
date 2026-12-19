# ADR-051：外部 Agent 通过 MCP 提议剧本

- 状态：**已采纳**（2026-12-09，Agent 内置/外置评估后选择“内置 + MCP 外接”）
- 关联：ADR-005（确认门）、ADR-044（API Key）、ADR-045（MCP Server）、
  `docs/评估-Agent内置还是外置.md`

## 1. 背景

ZaoBot 已有内置 Agent（22 个固定工具、权限模式、剧本/再认证/审计）。评估了
`earendil-works/pi` 与 `deepseek-ai/deepseek-harness` 后决定不直接内置：

- 两者都是 MIT/TypeScript，需要 Node 运行时；
- pi 没有内置权限系统，deepseek-harness 官方标注未审计的实验性软件；
- ZaoBot 以 root 运行，把通用 Agent 的 shell/文件能力内置进来会绕过现有安全边界；
- 真正的工作量在工具语义、审批、再认证与审计，不在 Agent 循环本身。

因此保留内置 Agent，并允许外部 Agent（pi、Claude Code 等 MCP 客户端）通过
ZaoBot 的 MCP 接入，但**只能提议，不能执行**。

## 2. 决策

### 2.1 新 scope：`propose`

API Key 的 scope 增加 `propose`：

- 只允许 `POST /api/mcp`，不允许任何普通 HTTP 写路径；
- 不能批准/拒绝提案，不能运行剧本；
- `read` / `backups` 行为不变。

### 2.2 新 MCP 工具：`zaobot_propose_playbook`

只对 `propose` scope 可见：

```json
{ "playbook_id": "site_backup", "params": { "domain": "example.com" }, "reason": "..." }
```

- 配套只读工具 `zaobot_playbooks_list`：返回剧本 id/名称/分类/danger/reauth/参数元数据，
  供外部 Agent 先查再提议；参数定义不含敏感默认值；
- 复用内置 Agent 的 `propose_playbook` 逻辑创建 draft（dry-run + 脱敏）；
- 返回 draft id、playbook、dry-run 摘要/计划与过期时间；
- **不**提供 run/approve/reject 工具；
- 需要口令等敏感参数的剧本仍由现有逻辑拒绝，外部 Agent 应建议用户去对应页面；
- 提案创建写 `draft_created` 审计，API Key 身份即 created_by。

### 2.3 人工批准

批准仍走既有 `POST /api/drafts/{id}/approve`：

- 需要登录会话，不能由 API Key 或提案方自己批准；
- danger 剧本要求 `confirm=true`；
- `requires_reauth` 剧本要求当前密码；
- 批准后按原剧本执行并写运行记录/审计；拒绝带 note。

由于 v2 前端曾移除待批准页，本次恢复一个最小「待批准」页面：
列表、详情（reason/params/dry-run 计划）、批准（按需当前密码）、拒绝（note）。

### 2.4 边界

- 外部 Agent 不接触宿主 shell/文件；ZaoBot 只暴露 MCP 工具；
- 没有任意 HTTP/SQL/文件工具，没有执行/批准工具；
- 提案 30 分钟过期，批准时重新检查状态；
- 提案参数与报告继续脱敏，口令不进入 draft。

## 3. 后果

- 用户可继续用内置 Agent，也可把外部 Agent 接到 ZaoBot 的受控工具面；
- ZaoBot 不引入 Node/第三方 Agent 运行时，发布物仍是单二进制；
- 外部 Agent 的能力取决于 ZaoBot MCP 工具表，不由外部 Agent 自带工具决定；
- 待批准页面恢复后，Plan 模式的提案也有可用的处理入口。

## 4. 测试

- scope 校验、MCP POST 认证、工具按 scope 过滤；
- propose 创建 draft、不创建 run；敏感/口令剧本拒绝且不泄漏；
- propose-only Key 不能 approve/run；
- 待批准页面列表、详情、批准（danger+reauth）、拒绝、取消不发请求；
- 现有 read/backups/MCP 工具不回归。
## 6. 2026-12-09 修订：低风险直执行（已被 §7 取代）

用户认为“外部 Agent 与 Plan 模式只能创建提案”过于绝对。当时的调整为：

- Plan 模式与 MCP `propose` scope 可**直接执行低风险剧本**：非 `danger`、
  不 `requires_reauth()`、无口令/敏感参数；与 Auto 模式共用同一套判定。
- 危险、需要当前密码或敏感参数的剧本仍只能生成提案；MCP 不提供批准/执行
  危险剧本的工具。
- 新增 MCP 工具 `zaobot_run_safe_playbook`（当时挂在 propose scope），底层复用
  `AgentTools::run_playbook` 的低风险守卫，不复制策略。
- Plan 模式重新暴露 `propose_playbook`，危险操作可生成草案；Read 仍无执行/提案。
- 所有低风险执行仍写运行记录与 `playbook_run` 审计，API Key 身份即执行人。

## 7. 2026-12-10 修订：拆分 `execute` scope

§6 让 `propose` scope 同时能执行低风险剧本，与 ADR-044 / 设置页“propose
只能创建提案”的承诺冲突，形成授权旁路。现按最小权限拆分：

- `propose` 恢复为**只创建提案**：只提供 `zaobot_propose_playbook`（以及只读的
  `zaobot_playbooks_list`），不能执行任何剧本，不能批准/驳回。
- 新增独立 `execute` scope：额外提供 `zaobot_run_safe_playbook`，只执行非
  `danger`、无敏感参数、无需再认证的剧本；不能创建提案。
- 两者可以同时授予；工具清单按 scope 过滤，缺 scope 时直接调用返回工具错误且
  不产生运行记录 / 草稿。
- 内置 Plan 模式（对话页 Agent）仍按原权限模式直接执行低风险剧本；本修订只
  收紧 MCP API Key 的 scope 边界。
- **已发出的旧 Key 不会自动获得 `execute`**：scope 在创建时落库，升级不修改
  旧 Key。需要直执行的旧 `propose` Key 必须新建 / 重新创建并勾选 `execute`。

