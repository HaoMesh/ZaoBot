# 连接器（MCP）前端设计评审

- 日期：2026-12-11
- 状态：**v1.1 已实现并验收，见 `report.md`；本文保留为设计评审记录**
- 路由：`/assistants/apps?tab=connectors`（页面已并入「应用」页的 连接器 标签；旧 `/assistants/connectors` 重定向）
- 设计依据：`docs/ADR-068-MCP连接器.md`

## 页面与交互

### 列表
- 4 条状态示例：已连接（启用）、已连接（SSE）、错误（401，停用）、未测试（停用）。
- 每行：状态灯 + 名称 + 传输方式徽标；端点；工具数 / 已允许数 / 已授权 Bot 数；最后检查时间；启停开关与「详情」。
- 错误行显示后端返回的 `last_error`；未检查行显示「尚未检查」。
- 底部安全说明：工具调用审计、写入/未知风险需人工批准、凭据只保存引用。

### 详情抽屉
- 头部：名称、传输、端点、状态；测试连接 / 编辑 / 删除。
- 连接区：启用开关、最后检查时间。
- 工具区：工具名（mono）、风险徽标（只读 / 可写入 / 未知风险）、描述、允许开关；未连接时禁用并提示「连接成功后才能发现工具」。v1 中只有 `read_only=true` 的开关可用，可写入/未知风险工具置灰并提示「审批流程完成后开放」。
- 授权给 Bot：非归档 Bot 列表，每个 Bot 一个授权开关；未连接或停用时禁用。说明「未授权的 Bot 看不到任何工具；授权与工具白名单同时生效」。

### 添加 / 编辑
- 名称（≤60）、传输方式（v1 仅 Streamable HTTP，SSE 置灰「即将支持」）、端点（https；本机回环可用 http）、认证（无 / Bearer Token / 自定义 Header）。
- 凭据使用密码输入，编辑时留空表示不修改，界面只显示「已保存凭据」；不显示明文。
- 「保存并测试」：保存后立即测试连接，成功 toast 显示发现工具数，失败提示已保存但连接失败。
- 默认停用；测试成功后可再启用。

### 状态
- 空状态、加载骨架、错误重试；
- 真实后端尚未实现时（`GET /connectors` 404）显示「连接器服务尚未启用」，不渲染原始报错。

## 截图

- `docs/verify/zao-apps/apps-connectors-1440.jpg`（应用页 · 连接器标签）
- `docs/verify/zao-apps/apps-connectors-375-dark.jpg`（375px 暗色）
- `docs/verify/zao-connectors/connectors-detail-1440.jpg`
- `docs/verify/zao-connectors/connectors-add-1440.jpg`

## mock 契约（供后端实现对齐）

```
ConnectorSummary {
  id, name, transport: 'http'|'sse', endpoint, enabled,
  status: 'connected'|'error'|'untested',
  auth_mode: 'none'|'bearer'|'header',
  tools_count, allowed_count, grant_count,
  last_checked_at, last_error
}
ConnectorDetail = ConnectorSummary & {
  tools: { name, description, read_only: boolean|null, allowed: boolean }[],
  grants: { bot_id, enabled }[]
}
```

端点：`GET/POST /connectors`、`GET/PATCH/DELETE /connectors/{id}`、`POST /connectors/{id}/test`、`PATCH /connectors/{id}/tools/{name}`、`GET /connectors/{id}/grants`、`PUT /connectors/{id}/grants/{bot_id}`。

## 验证

- `tsc --noEmit` 本次触碰文件 0 错误；
- `connectors.test.tsx`、`assistants.test.tsx`、`knowledge.test.tsx` 3 files / 25 tests passed（Node 24）；
- 1440 与 375 暗色：无页面级横向溢出，抽屉与对话框可用；最近一次网络检查无失败请求。

## 待后端落实的安全语义（v1）

1. 连接器默认停用；测试成功不等于启用。
2. 工具 allowlist 与 Bot grant 同时生效，默认拒绝。
3. v1 只暴露只读工具；可写入/未知风险工具不进入 Bot 工具列表，待 v1.1 审批链路开放（`bypass` 不可绕过）。
4. 凭据只存引用，响应/日志/提示词/DOM 不出现明文。
5. 超时、响应大小、并发上限；失败不影响面板主进程。
6. 传输仅 Streamable HTTP；SSE 暂缓；端点为 https（回环可用 http），拒绝元数据地址并固定 DNS。
