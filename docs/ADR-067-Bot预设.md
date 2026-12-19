# ADR-067：Bot 预设（可复用指令模板）

- 日期：2026-12-11
- 状态：**已采纳；v1 已实现并验收（`docs/verify/zao-preset/report.md`）**
- 关联：ADR-060（Bot 指令字段）、ADR-066（知识库）

## 1. 背景

Bot 的 `instructions` 是用户配置的一段管理员指令（≤4000 字）。多个 Bot 常需要相同或相近的指令（例如“只读巡检助手”“备份助手”）。每次重复手写容易漂移，也没有可复用的库。

“预设”定位为**指令模板库**，不是新的人格/模型预设系统，也不携带能力或工具授权。

## 2. 核心决定

1. 预设是**按用户隔离**的可复用指令文本：`name` + `instructions`。
2. 预设**不包含** capability、limits、provider 或工具授权；应用预设只填指令文本，权限仍由 Bot 自身与用户显式设置决定。
3. Web 端两处使用：
   - `/assistants/apps?tab=presets`（旧 `/assistants/presets` 重定向）：新建、编辑、删除、查看；
   - Bot 管理弹窗：从预设载入指令（写入编辑中的表单，用户保存后才生效）。
4. 不做“一键应用并覆盖”的隐式写操作；不提供跨用户共享或市场。

## 3. 数据模型（建议 v23）

```sql
CREATE TABLE bot_presets (
    id TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 80),
    instructions TEXT NOT NULL CHECK (length(instructions) <= 4000),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX idx_bot_presets_user ON bot_presets(user_id);
```

- 每用户最多 30 条；列表按 `updated_at DESC, id`。
- 名称与指令复用现有长度/控制字符/疑似密钥校验，错误码 `invalid_preset`。

## 4. API（session 认证）

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/presets` | 当前用户列表 |
| POST | `/presets` | 新建 |
| PATCH | `/presets/{id}` | 部分更新 |
| DELETE | `/presets/{id}` | 删除 |

跨用户一律 404。

## 5. 明确不做

- 预设不触发任何执行、不注册工具、不写 Bot 表。
- 不保存模型 Key、密码或凭据。
- 不做社区共享/导入导出（后续如有需要，按显式文件导入另立 ADR）。
