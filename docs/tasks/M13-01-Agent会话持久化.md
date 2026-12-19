# M13-01 Agent 会话持久化

> M13 的第一份。M13 其余任务（流式、前端、上下文、工具）都建立在「会话有地方存」之上。
> 先读 `crates/bot/src/lib.rs`（全文）、`crates/server/src/routes_agent.rs`（全文）、
> `crates/core/src/db.rs` 的迁移部分（v6 的写法与「只追加不改」的注释）。

## 现状

对话是**无状态**的：前端每次把完整的 `messages` 数组发上来，服务端跑完就丢。
后果：

1. 刷新页面，历史没了
2. 同一个问题换个浏览器，历史没了
3. 审计里只有一行 `steps=3 tools=2 ...`，想回溯「当时它说了什么」得看审计的 detail
4. M13-03 的「会话列表」、M13-04 的「断点重试」都无处落脚

## 可改文件

```
crates/core/src/db.rs                     v8 迁移 + 会话与消息的读写方法
crates/core/src/settings.rs               DEFS 加一条 agent.retention_days
crates/server/src/routes_agent.rs         新模式的请求与落库
crates/server/src/routes_agent_sessions.rs  新建：会话列表 / 详情 / 删除
crates/server/src/lib.rs                  三条路由 + pub mod
crates/server/src/maintenance.rs          清理过期会话（m12-04 的产物）
```

不许碰：`crates/bot`（本任务不改循环）、`crates/server/web/**`（旧前端要照常工作）、`scripts/**`、
`crates/server/src/propose.rs`。

依赖：M12-04（维护任务）与 M12-05（v7 迁移）已合入。**v8 必须排在 v7 之后追加**。

## 一、表结构（v8）

```sql
CREATE TABLE agent_sessions (
    id            TEXT PRIMARY KEY,              -- s_<12 hex>
    user_id       INTEGER NOT NULL,
    title         TEXT NOT NULL,                 -- 首条用户消息前 60 字
    provider_id   TEXT,                          -- 首次使用的模型，可空
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX idx_agent_sessions_user ON agent_sessions(user_id, updated_at DESC);

CREATE TABLE agent_messages (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES agent_sessions(id) ON DELETE CASCADE,
    seq        INTEGER NOT NULL,                 -- 会话内递增，从 1 开始
    role       TEXT NOT NULL,                    -- 只允许 'user' | 'assistant'
    content    TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    UNIQUE(session_id, seq)
);
CREATE INDEX idx_agent_messages_session ON agent_messages(session_id, seq);
```

- 只存 `user` 与 `assistant`。工具调用与结果是**这一次运行**的过程数据，不进会话库——
  它们属于执行报告（`playbook_runs`）那一套，重复存会让两份记录对不上
- `seq` 用「查 max + 1」在同一个写事务里取，不要用时间戳排序（同一秒内两条会乱）
- `ON DELETE CASCADE` 依赖 `foreign_keys ON`（已开）

`db.rs` 新增方法：

```rust
pub fn create_agent_session(&self, user_id: i64, title: &str, provider_id: Option<&str>) -> Result<AgentSessionRow>;
pub fn list_agent_sessions(&self, user_id: i64, limit: u32) -> Result<Vec<AgentSessionRow>>;
pub fn get_agent_session(&self, id: &str) -> Result<Option<AgentSessionRow>>;
pub fn list_agent_messages(&self, session_id: &str) -> Result<Vec<AgentMessageRow>>;
/// 追加一条消息并在同一事务里更新 updated_at；返回新的 seq。
pub fn append_agent_message(&self, session_id: &str, role: &str, content: &str) -> Result<i64>;
pub fn delete_agent_session(&self, id: &str) -> Result<bool>;
pub fn prune_agent_sessions(&self, before: i64) -> Result<u64>;   // 按 updated_at
```

## 二、接口

### 新模式（与旧的并存）

`POST /api/bot/chat` 的请求体扩展为：

```json
{ "session_id": "s_ab12cd34ef56", "message": "磁盘快满了吗？", "provider_id": "p_x" }
```

| 字段 | 规则 |
|---|---|
| `session_id` | 可选。缺省时**新建会话**，标题取 `message` 前 60 字（去掉换行） |
| `message` | 新模式必填，≤ 8000 字符 |
| `provider_id` | 可选，同现在 |
| `messages` | 旧字段。**两者互斥**：给了 `messages` 就是旧模式，`session_id` 与 `message` 必须都为空 |

互斥校验失败（新旧都给了）→ 400「`messages` 与 `session_id`/`message` 只能二选一」。

新模式的流程：

1. `session_id` 给了 → 读库确认存在且 `user_id` 匹配；不存在 → 404
2. 从库里取最近 `agent.max_history_messages` 条消息作为历史，追加这条用户消息
3. 先落库用户消息，再开 SSE
4. 第一个 SSE 帧额外发一条会话事件（旧前端会忽略它，因为 `type` 不认识）：

```
event: agent
data: {"type":"session","id":"s_ab12cd34ef56","title":"磁盘快满了吗？"}
```

   这条事件由 `routes_agent.rs` 直接插入流里，**不进 `AgentEvent` 枚举**——
   它是传输层的事，不是 Agent 循环的事
5. 运行成功且 `content` 非空 → 落库 assistant 消息
6. 失败 → 用户消息保留（这一轮确实发生过），审计照旧记 `agent_chat_failed`

旧模式（只有 `messages`）行为**一个字节不变**：不建会话、不落库。

### 会话管理

```
GET    /api/bot/sessions?limit=20     → { "items": [ {id,title,created_at,updated_at,message_count} ] }
GET    /api/bot/sessions/{id}         → { "item": {…}, "messages": [ {role,content,created_at} ] }
DELETE /api/bot/sessions/{id}         → { "ok": true }
```

- 列表按 `updated_at` 降序，`limit` 夹到 1~100，缺省 20
- 只返回当前用户的会话（`AuthUser.user_id`）
- 详情返回的 `messages` 按 `seq` 升序，**不截断**；单条消息入库时已经 ≤ 8000 字符
- 删除别人的会话 → 404（不泄露存在性）

三种都进 M12-03 的「短」组。

## 三、保留期

`settings.rs` 的 `DEFS` 增加：

| key | 类型 | 缺省 | 范围 | 分组 | help |
|---|---|---|---|---|---|
| `agent.retention_days` | Int | 90 | 7~3650 | Agent | Agent 对话记录保留天数。删除后不可恢复 |

`maintenance.rs` 的每小时任务加一项：`prune_agent_sessions(now - days*86400)`，
失败只 `warn!`，有删除时 `info!` 数量。与其它项相同的规则：不写审计。

## 四、测试（≥ 22，core 与 server 各自）

| 组 | 用例 |
|---|---|
| 迁移 | 空库到 v8；v7 库升级到 v8 后旧数据还在；重复打开不重复建表 |
| core 会话 | 建会话标题截断 60 字且换行变空格；追加消息的 seq 从 1 递增；`updated_at` 随追加变化；级联删除消息；`prune_agent_sessions` 按 `updated_at` 删且返回数量 |
| 接口 | 新会话发起后列表里出现一条、标题正确；带 session_id 再发一条，详情里两条且角色正确；会话不存在 404；别人的会话 404；删除后列表为空且消息级联消失；`limit` 越界被夹 |
| 互斥 | 同时给 `messages` 与 `message` → 400；只给 `messages` 不落库（查库为空，旧模式不建会话） |
| 流 | 新模式的第一个事件是 `session` 且带 id；旧模式的流里没有 `session` 事件 |
| 失败 | LLM 失败时用户消息已落库、审计有 `agent_chat_failed`、SSE 有 `failed` |
| 维护 | 造一条 `updated_at` 超期的会话，跑 `prune_agent_sessions` 后消失，未超期的还在 |

## 验收

```bash
python scripts/devbox.py test -p zaobot-core
python scripts/devbox.py test -p zaobot-server
python scripts/smoke-agent.py            # 16 段 208 用例全过（旧模式不受影响）
```

## 硬约束

1. 旧模式（`{messages}`）的请求与响应形状不变，旧前端零改动
2. 迁移只追加，v1~v7 一个字不改
3. 不碰 `crates/bot`；`session` 事件在 server 层插入
4. `cargo fmt` 干净、clippy 零警告

## 回复里说明

- 新旧模式的判定你写在哪、为什么
- `seq` 的分配方式，两个并发请求同时向一个会话追加会不会撞（你怎么处理的）
- `session` 事件插在流的什么位置，旧前端忽略它的依据是什么（贴一条旧前端解析代码）
- 会话标题截断时，中文与 emoji 是按字符还是字节截
