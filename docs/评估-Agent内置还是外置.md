# 评估：ZaoBot Agent 内置还是外置

- 日期：2026-12-09
- 对象：`earendil-works/pi`、`deepseek-ai/deepseek-harness`
- 结论：**保留内置 Agent 作为默认；新增“外部 Agent 通过 MCP 接入”作为可选能力。
  不建议把 pi 或 deepseek-harness 直接内置进 ZaoBot 进程。**

## 1. 现状与成本

ZaoBot 的 Agent 不是“一个大模型调用”：

| 部分 | 规模/内容 |
|---|---|
| Agent 循环 | `crates/bot` 约 1.8k 行（循环、预算、事件、提示词） |
| LLM 客户端 | `crates/llm` 约 1.8k 行（OpenAI 兼容、Anthropic、SSE） |
| 工具层 | 22 个固定工具，读写分级、参数校验、结果截断 |
| 安全与审计 | 权限模式、剧本提案/审批、再认证、审计、执行记录 |
| 前端 | Agent 对话、权限模式、提案卡片、运行报告 |

**结论**：循环和 LLM 客户端约 3.6k 行，替换成开源框架只能省这一部分；
真正昂贵且不可替代的是工具语义、权限/审计、剧本执行和前端交互。所谓“重复造轮子”
只对循环成立，对安全边界不成立。

## 2. 两个候选项目的实测信息

数据通过本地代理访问 GitHub API 获取，截至 2026-12-09。

| 项目 | 定位 | 语言/运行时 | 许可证 | 集成面 | 安全模型 |
|---|---|---|---|---|---|
| `earendil-works/pi` | 最小可扩展 Agent harness；含统一 LLM API、agent loop、TUI、coding CLI | TypeScript / Node ≥22.19 | MIT | CLI、JSON/RPC 子进程、TypeScript SDK、扩展/技能/MCP 扩展 | **无内置权限系统**；官方建议容器化（Docker/micro-VM/OpenShell） |
| `deepseek-ai/deepseek-harness` | “Everything is a Plugin”的完整 harness，基于 Cordis | TypeScript / Node | MIT | Web UI、headless、SDK（JSON-RPC）、ACP、插件/配置层 | 有 sandbox/approval 抽象，但官方明确：**开发者预览、未做安全审计、可执行模型生成的代码/命令、可加载第三方插件** |

### pi 的具体集成方式

- `@earendil-works/pi-agent-core`：状态化 Agent，工具调用、事件流、并行工具执行、
  `beforeToolCall`/`afterToolCall` 钩子；可自定义工具集。
- `@earendil-works/pi-coding-agent` SDK：`createAgentSession()`，支持
  `tools` / `noTools` / `excludeTools` / `customTools`、内存会话、MCP 扩展。
- RPC 模式：`pi --mode rpc --no-session`，stdin/stdout JSONL 协议，适合非 Node 宿主
  通过子进程集成。
- 关键风险：默认是 coding agent，自带 shell/文件工具；**不启用权限系统**。
  若集成，必须显式禁用内置工具，只挂 ZaoBot 的受控工具，并以非 root 运行。

### deepseek-harness 的具体情况

- 插件树 + profile（web/headless/sdk/sdk-minimal/acp），会话日志、工具注册表、
  sandbox/approval 都是可替换插件。
- 体量和复杂度远高于 ZaoBot Agent；仓库约 481 MB，依赖 Cordis。
- 官方 SAFETY.md 明确：实验性、未审计、可能执行模型生成的命令、第三方插件有风险。
- 对“root 面板的默认 Agent”不合适；即使作为 sidecar，也需要独立沙箱和严格插件白名单。

## 3. 方案对比

| 方案 | 安全契合 | 开发/维护成本 | 功能生态 | 部署复杂度 | 结论 |
|---|---|---|---|---|---|
| 保持内置 Rust Agent | 高 | 中（循环+工具） | 低 | 低（单二进制） | 默认保留 |
| 内置 pi（Node 子进程/SDK） | 中（需禁内置工具、非 root、沙箱） | 中高（RPC/SDK、打包、升级） | 高 | 高（Node 22 + 依赖树） | 可选 spike，不默认 |
| 内置 deepseek-harness | 低（官方未审计、插件可执行命令） | 高（Cordis/profile/插件） | 高 | 很高 | 不推荐 |
| 外部 Agent 通过 MCP 接入 ZaoBot | 高（ZaoBot 始终执行/审计） | 中（扩展 MCP 工具面） | 高（用户自带 Agent） | 低（ZaoBot 不引入 Node） | **推荐方向** |

## 4. 推荐路线

### 4.1 默认：保留内置 Agent

- 保持 22 个固定工具、权限模式、剧本/审批/再认证/审计。
- 补成本控制：token 用量统计、按模型计费、工具结果缓存、提示词压缩；
  现有 6 步预算、8k 字符截断、40 条历史已经控制了大部分失控场景。
- 不为了“少写 3.6k 行”引入 Node 运行时和一套新的权限模型。

### 4.2 可选：外部 Agent 通过 MCP 接入

ZaoBot 已有 MCP Server（`POST /api/mcp`，仅 API Key，固定工具，无任意 shell/文件）。
下一步是把它从“只读/备份”扩展成“受控运维工具面”：

1. 只读工具：概览、站点、应用、数据库来源、运行时、运行记录、容器/服务状态。
2. 写操作只返回“提案”，不直接执行；执行仍走 ZaoBot 的剧本 + 当前密码再认证。
3. 每个 API Key 绑定 scope（read / propose / backups），审计记录
   `mcp_agent`、工具名、提案 ID 和最终执行人。
4. 外部 Agent（pi、Claude Code、其他 MCP 客户端）在自己的终端/容器里运行，
   不加载 ZaoBot 的宿主权限；ZaoBot 只暴露工具，不暴露 shell。

这样既能“用现成 Agent”，又不会把 root shell 交给模型；ZaoBot 的执行/审计边界不变。

### 4.3 如果仍要评估 pi 作为 sidecar

建议先做一个隔离 spike，不进入发布包：

- 在 FRF 上以非 root 用户运行 `pi --mode rpc --no-session`；
- 禁用内置 bash/文件/编辑工具，只挂一个自定义 MCP 客户端连 ZaoBot 的只读工具；
- 用一条“查站点状态并解释”的只读任务验证：协议、超时、取消、事件流、错误处理；
- 记录 Node/依赖体积、启动时间、内存、离线安装方式；
- 通过后再决定是否作为可选组件，不进入 ZaoBot 主二进制。

## 5. 不推荐 deepseek-harness 的理由

- 官方明确开发者预览、未安全审计、可执行模型生成的代码/命令；
  ZaoBot 以 root 运行，默认内置它等于把最高权限交给实验性软件。
- Cordis 插件体系与 ZaoBot 的“固定工具 + 剧本”模型重叠但语义不同，接入成本高。
- 其 Web UI/Desktop/ACP 等能力对 ZaoBot 是重复建设；ZaoBot 不需要再嵌一个完整前端。
- MIT 许可证不是障碍；**安全与维护边界**才是。

## 6. 下一步

- 若目标是省维护成本：先做 4.2 的 MCP 工具面扩展（read → propose），不引入 Node。
- 若目标是评估 pi 的工程可行性：按 4.3 做一个非 root sidecar spike，限定只读工具。
- 若目标是省模型调用成本：优先做内置 Agent 的 token 统计与缓存，换框架不解决。

## 7. 参考

- pi：README、`packages/agent`、`packages/coding-agent/docs/{sdk,rpc,containerization}.md`
- deepseek-harness：README、`SAFETY.md`、`docs/architecture.md`
- ZaoBot：`crates/bot`、`crates/llm`、`crates/tools`、`crates/server/src/mcp.rs`、
  `docs/ADR-045-MCP-Server.md`