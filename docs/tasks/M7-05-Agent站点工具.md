# M7-05 Agent 工具 `site_list`

> 任务书。**依赖 M7-01**（`crates/sites`）。
> 上位文档：`docs/ADR-003-工具层与Agent循环.md`、`docs/ADR-005-确认门.md`

## 背景

Agent 现在能查进程、服务、容器、日志、磁盘，但**不知道面板自己管了哪些站点**。
用户问「我有哪些站」时，它只能去 `sites-available` 目录翻文件，
而那需要 `log_read` 之类的工具——不对路。

`site_list` 是只读工具，符合 Agent 的能力边界（它没有执行权，但可以看）。

## 可改动的文件

```
crates/server/src/propose.rs    加常量、spec、dispatch 分支、实现、改工具数量断言
```

**不要碰**：`crates/tools`（系统工具集，不该知道站点概念）、`crates/playbook`、`web/`。

## 为什么放在 `propose.rs` 而不是 `crates/tools`

`crates/tools` 是「系统只读工具」，不依赖 domain 概念（站点、剧本都是 server 层的事）。
`propose.rs` 里的 `AgentTools` 已经是「组合工具」的容器（它注入了 `Db`、`Engine`、用户名），
`site_list` 需要 `data_dir` 才能知道站点目录在哪，放这里最自然。

## 接口

### 工具定义

```rust
pub const SITE_LIST_TOOL: &str = "site_list";
```

描述（给模型看的，要写清楚什么时候该用它）：

> 列出面板自己管理的 nginx 站点（域名、是否启用、根目录、监听端口）。
> 想看「这台机器上有哪些站是我在面板里建的」时用它。
> 注意：宿主原有的站点不在这里，那些在 `service_status` / 日志里能间接看到。

参数：无。用 `#[derive(Deserialize)] struct EmptyArgs {}` 配 `deny_unknown_fields`。

### 返回

```json
{
  "ok": true,
  "tool": "site_list",
  "data": {
    "root": "/var/lib/zaobot/nginx",
    "count": 2,
    "note": "宿主原有的站点不在这个列表里，它们归宿主管理。",
    "items": [
      {
        "domain": "a.example.com",
        "enabled": true,
        "root": "/var/www/a",
        "listen": ["80", "[::]:80"],
        "server_names": ["a.example.com", "www.a.example.com"]
      }
    ]
  }
}
```

`data.items` 里的字段是 `Site` 的子集——**不要整份返回**（`config_path`、`bytes`、
`modified_at` 对模型没用，白占 token）。

### 失败

`crates/sites::scan` 本身不返回 Err（目录不存在是 `has_root=false`），
所以这个工具几乎不会失败。唯一的失败路径是内部错误，按已有约定：

```json
{ "ok": false, "tool": "site_list", "error": "...", "kind": "internal" }
```

## 实现要点

1. `AgentTools` 现在有 `system`、`db`、`engine`、`username` 四个字段，
   `new()` 的签名是 `(system, db, engine, username: impl Into<String>)`。
   **加 `data_dir: PathBuf`** 作为第 5 个参数，顺序变成
   `(system, db, engine, username, data_dir)`。

   **一共 3 个调用点**要跟着改（用 `grep -rn "AgentTools::new" crates/server/src/` 确认）：

   | 文件 | 行 | 传什么 |
   |---|---|---|
   | `propose.rs` | 测试里 | `std::env::temp_dir()` 或任意临时目录 |
   | `routes_agent.rs` | `chat` handler | `state.cfg.data_dir.clone()` |
   | `routes_agent.rs` | `tools` handler | `state.cfg.data_dir.clone()` |
2. 站点目录 = `data_dir.join("nginx")`，传给 `zaobot_sites::scan`。
3. `specs()` 里加 `site_list_spec()`，位置放在 `playbook_list` 之后、
   `propose_playbook` 之前（顺序影响模型看到工具表的顺序，只读的排前面）。
4. `call_json` 的 match 里加分支。
5. 改测试 `assert_eq!(names.len(), 10, ...)` → 11，注释改成「7 系统 + 4 Agent」。

## 完成标准

1. `python scripts/devbox.py test` 全过
2. clippy 零警告
3. `/api/bot/tools` 返回 11 个工具，其中 `site_list` 的 schema 是空 object
   （`{"type":"object","properties":{},"additionalProperties":false}`）
4. 单测 ≥ 2 个：
   - `site_list` 在空目录下返回 `count=0` 且 `ok=true`（不是错误）
   - 造一个假站点目录，返回的 items 里有那个域名，且**不含** `config_path` 字段
5. Agent 的对话链路不受影响（`/api/bot/chat` 仍能跑——现有冒烟会覆盖）

## 验收命令

```bash
python scripts/devbox.py test
ssh frf 'export PATH=$HOME/.cargo/bin:$PATH; cd /app/github/ZaoBot && cargo clippy --all-targets 2>&1 | grep -cE "^(warning|error)"'   # 期望 0
```

## 交付时请说明

- `AgentTools::new` 的参数从 4 个变成 5 个，你改了哪几处调用点
- 为什么 `items` 只返回 Site 的子集而不是全部字段
- 空目录返回 `ok=true` 而不是错误，这个选择对不对（给你的判断）
