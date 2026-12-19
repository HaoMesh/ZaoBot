# Agent 自研完善：provider 重试（2026-12-13）

## 结论

**已完成。** 自研 Agent 循环增加可恢复 provider 错误的指数退避重试；不改变工具、权限、审计与安全边界。后端全量 **3742 passed / 0 failed / 3 ignored**，前端 **111 文件 / 2529 passed**。

## 变更

- `AgentConfig` 新增 `max_retries`（默认 2，最多 5）与 `retry_base_delay_ms`（默认 400）。
- `Agent::chat_step_with_retry` 对以下错误重试：网络传输、流中断、上游 408/425/429/5xx。
- 只在「一个字都还没流给前端」时重试；已经输出的文本不回滚、不重复。
- 鉴权、配置、解析、空响应不重试。
- 重试期间响应取消信号；等待退避时可立即中止。
- 新增 `AgentEvent::Retry`，网页对话显示「模型服务暂时不可用，N 秒后重试（x/y）」；`client_runs` 的持久事件保持忽略，行为不变。
- 更新 `docs/使用手册.md` 的 Agent 段，记录重试行为。

## 验证

| 项 | 结果 |
|---|---|
| `cargo test --workspace` | **3742 passed / 0 failed / 3 ignored** |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过 |
| `cargo fmt --all --check` | 通过（0 变更） |
| `tsc --noEmit` | 通过 |
| `vitest run` | **111 文件 / 2529 passed** |
| `npm run build` | 通过，产物写入 `crates/server/web/next` |
| 二进制 | `dist/panel-linux-amd64` 20,362,216 B，`panel 1.11.3` |
| 开发发布包 | `dist/release/1.11.3/panel_1.11.3_linux_amd64.tar.gz` 10,646,047 B，sha256 `bd353d7d…` |
| 139 部署 | 已部署；`systemctl is-active panel` = active；`/api/health` = 200 / `1.11.3`；首页 asset `assets/index-G8DI8-q9.js` |

## 覆盖

- `transient_provider_errors_retry_with_backoff`：两次 5xx 后成功，共 3 次调用。
- `auth_errors_are_not_retried`：401 只调用 1 次。
- `retry_event_serializes_for_the_frontend`：`retry` 事件序列化契约。
- `store.test.ts`：`retry` 帧显示退避提示，随后继续接收回答。
