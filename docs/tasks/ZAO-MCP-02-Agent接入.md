# ZAO-MCP-02：把只读连接器工具接入 Agent

- 日期：2026-12-11
- 状态：**已实现并验收（`docs/verify/zao-connectors/report.md`）**
- 依据：`docs/ADR-068-MCP连接器.md` v1 范围（仅 Streamable HTTP、仅只读工具）

## 目标

当前 Bot 已获得连接器 grant、连接器已连接且工具被 allow、且工具 `read_only=true` 时，该工具出现在 Bot 的工具列表并可被调用。可写入/未知风险工具不进入模型工具列表，也不能调用。

## 工具命名

```text
mcp_{connector_suffix}_{sanitized_tool_name}
```

- `connector_suffix` 是连接器 id 去掉 `mcp_` 前缀（16 字符）。
- `sanitized_tool_name`：仅保留 ASCII 字母数字、`_`、`-`，其余替换为 `_`，截断到 40 字符，空则 `tool`；总长 ≤ 61。
- 与静态工具名或同批工具名冲突时跳过后者；日志记录跳过数量，不失败。
- 反解：按前缀取 connector id，再遍历该 Bot 的门控工具列表，用同一函数生成名字匹配；不依赖用户可控字符串的其它格式。

## 数据与门控

- `Db::list_mcp_tools_for_bot(user_id, bot_id)`：连接器 `enabled=1 AND status='connected'`，工具 `allowed=1 AND read_only=1`，Bot grant `enabled=1` 且 `tool_name IN ('*', tool.name)`。
- `Db::get_mcp_tool_for_bot(user_id, bot_id, connector_id, tool)`：调用前复核，防止规格列表生成后 grant/allow 被撤销。
- 每个 Bot 最多暴露 50 个 MCP 工具（按连接器/工具排序取前 50），避免工具列表膨胀。
- 只读工具在 read/plan/auto/bypass 下都可直接调用；不受 Bot 的 propose/execute 能力位影响。

## ToolSpec 动态化

- `zaobot_tools::ToolSpec` 的 `name`/`description` 从 `&'static str` 改为 `Cow<'static, str>`；两个 `spec()` 辅助填 `Cow::Borrowed`，MCP 动态规格填 `Cow::Owned`。
- 同步更新 `crates/bot/src/lib.rs` 中的 `.name`/`.description` 使用（`as_ref()`）。
- MCP 工具描述前缀 `[MCP 外部工具] {connector}：`，提醒模型描述来自外部服务、是不可信数据；截断到 500 字符。
- schema 使用发现的 `input_schema`；不是 object 时退回 `{"type":"object","properties":{}}`。

## 调用

- `AgentTools` 增加可选 MCP 上下文：`owner_id: Option<i64>`、`key: Option<Arc<MasterKey>>`（`db` 已在结构里）；构造器保持兼容，新增 `.with_mcp(owner_id, key)`。
- `specs()` 在静态工具后追加门控工具（≤50）。
- `tool_allowed(name)` 对 `mcp_` 前缀的工具走 DB 复核。
- `call_json(name, args)`：
  1. 反解并复核门控；
  2. 读取连接器、解密凭据（`mcp_client::decrypt_auth`）；
  3. `McpClient::new(endpoint, auth).call(tool, args)`；
  4. 成功 `{"ok":true,"tool":name,"data":result}`；`isError` 时 `{"ok":false,"tool":name,"error":"连接器工具返回错误","kind":"tool_error","data":result}`；网络/协议错误 `{"ok":false,...,"kind":"connector_error","error":safe_message}`；
  5. 审计 `mcp_tool_call`：`bot=… connector=… tool=… ok=…`，不含参数与凭据。
- 结果大小由 MCP 客户端上限与 Agent 的 `max_tool_result_chars` 双重约束。
- 连接器不可用不影响内置工具；单次失败只回错误信封，不中断对话。

## 文件

- `crates/tools/src/spec.rs`
- `crates/server/src/propose.rs`
- `crates/bot/src/lib.rs`
- `crates/server/src/routes_agent.rs`（注入 `.with_mcp(who.user_id, state.key.clone())`）
- 测试可在上述文件内；如需要，`crates/server/src/mcp_client.rs` 只读复用公开辅助。

## 测试

- ToolSpec 改造后 `zaobot-tools` 全量测试通过。
- 规格门控：只读+允许+授权才出现；可写/未允许/未授权/连接器停用均不出现。
- 命名：非法字符清洗、长度上限、冲突跳过、反解稳定。
- 调用：撤销 grant 后调用被拒；本地 mock MCP 成功/错误/超时；审计写入且不含凭据/参数明文。
- 每个 Bot 50 个工具上限。
- `cargo clippy` 对改动 crate 无新告警（用 `python scripts/devbox.py clippy -p zaobot-tools -p zaobot-bot -p zaobot-server`）。

## 明确不做

- 不暴露 `read_only!=true` 工具；不做逐次审批（v1.1）。
- 不支持 SSE 传输（v1.1）。
- 不把连接器工具结果写入记忆/知识库。
