# M13-03 Agent 全页形态、会话列表、停止与重试

> 依赖 M12-21（Agent 栏）、M13-01（会话持久化）、M13-02（流式与取消）、M12-14（Markdown）。
> 先读 `docs/ADR-012-前端重构.md` §7、`js/app/agentDock.js`、`js/pages/agent/index.js`、
> `js/app/overlays.js`、`js/ui/Markdown.js`。

## 这个任务结束时

`#/agent` 是一个完整的对话页：左侧会话列表，右侧对话；栏里的会话可以「展开到整页」。
回答用 Markdown 渲染；可以停止；失败的一轮可以重试。

## 可改文件

```
crates/server/web/js/pages/agent/**            扩展（保留现有栏内组件，抽出可复用部分）
crates/server/web/js/app/agentDock.js          会话 id、停止、重试的接线（不改对话渲染本身）
crates/server/web/assets/css/pages/agent.css
crates/server/web-tests/agent-*.test.js
crates/server/web/js/app/routes.js             /agent 一行 ready
```

不许碰 `js/ui/**`（Markdown 已就绪）、`js/lib/**`、别的页面、`next.html`、任何 `.rs`。

## 一、会话列表

```
PageHeader  Agent
[新建对话]                        ← 清空当前会话，回到空状态（不发请求）
List      今天 / 昨天 / 更早       ← 按 updated_at 分组
           标题（首条用户消息前 60 字）  条数 · 相对时间
           [重命名]？不做；[删除]
```

- 数据：`GET /agent/sessions?limit=50`；点一条 → `GET /agent/sessions/{id}` 载入消息
- 删除要确认；删除当前会话后回到空状态
- 选中的会话在地址里：`#/agent?session=s_xxx`，刷新可回到同一会话
- 栏与页共享同一个 `agentDock` store：在栏里聊的内容，切到整页仍能看到；
  反之亦然。**不要做成两个独立 store**

## 二、Markdown 渲染

- 助手消息用 `ui/Markdown.js` 渲染；用户消息仍按纯文本（保留换行）
- 流式过程中：用当前累积的文本按 Markdown 渲染，光标可以有（不急）
- 代码块用 `CodeBlock` 样式；链接只允许 http/https（Markdown 组件已保证），
  点击外部链接加 `rel="noreferrer"` 并新窗口打开
- 失败/错误消息不走 Markdown

## 三、停止

- 请求进行中，「发送」变「停止」（danger 或普通 ghost，按设计系统 §8；选 ghost）
- 点击调 `POST /agent/chat/{chat_id}/cancel`；`chat_id` 来自流第一帧 `session` 事件
  （M13-02）
- 停止后：保留已收到的文本（作为 assistant 消息，加一句「（已停止）」小字），
  store 的 busy 复位，foot 显示「已停止」
- 服务端返回的 `done.stop === 'cancelled'` 时与本地停止走同一路径

## 四、重试

- 失败的一轮（error 消息）下方给「重试」：重新发送**同一条用户消息**，替换掉旧的失败占位
- 重试不重复追加用户消息到历史；只重发
- `step_limit` 结束时给「继续」：把当前对话原样再发一次，让模型接着想
  （后端已有 `步骤预算` 语义；前端只是再发一轮）

## 五、栏与页的关系

- 栏右上「展开到整页」图标 → `#/agent?session=<当前>`；整页顶部「收起为侧栏」→ 回上一页
- 整页形态下不显示 Dock；<960 时整页正常布局（不分栏，列表收进抽屉）
- 页面级快捷键 `g a` 打开整页（M12-12 的 shortcuts 已有该 key）

## 测试（≥ 45）

| 组 | 用例 |
|---|---|
| 列表 | 今天/昨天分组；点击载入；删除确认与刷新；空状态；`?session=` 直达；删除当前会话回空态 |
| 共享 store | 栏里发的消息在整页可见；整页发的在栏里可见（同一 store 实例） |
| Markdown | 助手消息渲染标题/列表/代码；用户消息不渲染；流式中增量渲染；外链安全属性 |
| 停止 | 进行中按钮变停止；点击调 cancel 带正确 chat_id；本地 done 与服务端 cancelled 同一结果；保留已收到文本；foot「已停止」 |
| 重试 | 失败后重试只重发不追加用户消息；step_limit 的「继续」；重试期间的 busy 状态 |
| 布局 | 展开/收起跳转；<960 列表进抽屉；g a 快捷键 |

## 回复里额外说明

- 栏与页共享 store 的具体做法（单例？services 注入？）
- 流式 Markdown 渲染的性能（每帧重解析整段？切块？）
- 「已停止」的半截回答在会话库里的存法
- 重试时若原消息已被用户编辑过（将来功能）如何避免歧义
