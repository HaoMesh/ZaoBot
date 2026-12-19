# Agent 自研完善：fallback、只读并行、上下文预算（2026-12-13）

**已完成。** 在不更换自研 Agent、不改变工具/权限/审计边界的前提下，补齐三项能力：

1. **Provider fallback**
   - `Agent::with_fallback_clients()`，主 provider 重试耗尽后按顺序切换。
   - 只对网络、408/425/429/5xx 等可重试错误生效；已经流出文本时切换，避免前端重复。
   - `agent.provider_fallback` 设置（默认开启）；跳过 `supports_tools=false` 的 provider。
   - 前端收到 `fallback` 事件显示切换提示。

2. **只读工具并行**
   - `ToolSpec.parallel_safe`：内置只读工具为 true；`run_playbook`/`propose_playbook` 与未知 MCP 工具为 false；MCP 明确只读工具为 true。
   - 一轮内全部 `parallel_safe` 的多个工具用 `join_all` 并行执行；结果消息仍按模型调用顺序回填。
   - 写工具/审批工具保持串行，取消检查点保留。

3. **上下文预算压缩**
   - `AgentConfig.max_history_chars`，默认 80,000 字符。
   - 在消息条数裁剪后再按总字符预算从最新向前裁剪，起点必须为 `user`，避免孤立 `tool` 消息导致请求 400。
   - 工具参数/结果也计入消息字符预算。

## 验证

| 项 | 结果 |
|---|---|
| `python scripts/devbox.py check` | **CHECK OK**（fmt、clippy、全量测试） |
| `cargo test --workspace` | **3747 passed / 0 failed / 3 ignored** |
| 前端 `tsc --noEmit` | 通过 |
| 前端 `vitest run` | **111 文件 / 2530 passed** |
| 前端 `npm run build` | 通过 |
| 二进制 | `dist/zaobot-linux-amd64` **20,387,784 B** |
| 开发发布包 | `dist/release/1.11.3/zaobot_1.11.3_linux_amd64.tar.gz` **10,658,416 B**，sha256 `c763118f…` |
| 139 | active，`/api/health` 200，asset `assets/index-BHf_0WNz.js`；数据库未重置 |

## 新增测试

- `retryable_primary_error_falls_back_to_next_provider`
- `parallel_safe_tools_run_concurrently`
- `char_budget_keeps_latest_user_turn`
- `char_budget_does_not_start_with_tool`
- `fallback_event_serializes_for_the_frontend`
- 前端 `fallback`/`retry` store 事件测试

## 边界

- fallback 不会改变当前用户的 provider 选择，只是失败后的降级路径。
- 并行只用于标记为只读且已知安全的工具；审批工具与 `run_playbook` 不并行。
- 上下文压缩是确定性裁剪，不额外调用模型做摘要，因此不会产生额外 token 费用。
