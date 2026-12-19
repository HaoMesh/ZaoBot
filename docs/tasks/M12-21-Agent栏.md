# M12-21 Agent 栏

> 先读 `docs/tasks/M12-2x-页面迁移通则.md`。这一份与其他页面任务有两个不同：
> 它不是一页，是外壳的一栏，所以**不翻 `routes.js` 的 ready**；
> 它要改 `js/app/` 里的外壳文件（下面「可改文件」列出的那几个），这是页面任务里唯一的例外。
> 依赖 M12-12（外壳与断点）、M12-22（执行服务与审批对话框——提案卡片要能就地打开）。

## 旧实现

| 读什么 | 位置 |
|---|---|
| 对话逻辑 | `crates/server/web/chat.js`（288 行，全文。**文件头两段注释**） |
| HTML | `index.html` 第 68~88 行 |
| 事件形状 | `crates/bot/src/events.rs`（`AgentEvent` 六个变体） |
| 请求入口 | `crates/server/src/routes_agent.rs`（历史裁剪、SSE 帧格式） |
| 为什么是一栏 | `docs/ADR-012-前端重构.md` §7 |

## 这个任务结束时

任意页面的右侧有一栏对话。收起后是一条 40px 的竖条，点一下展开。
它做的事情与旧对话台一一对应，加上三处新架构要求的变化（见「三处变化」）。

## 可改文件

```
crates/server/web/js/app/agentDock.js       新建：对话 store（开关、宽度、页面上报的选中对象、流状态）
crates/server/web/js/app/Dock.js            已存在（M12-12 的容器）：打开 DOCK_READY，
                                            接上 store、宽度拖拽与断点行为（改动尽量小）
crates/server/web/js/app/Shell.js            只加挂载点（M12-12 的产物，改动越小越好）
crates/server/web/js/pages/agent/**         新建：对话本身（消息、工具行、输入框）
crates/server/web/assets/css/pages/agent.css  填（M12-12 已建好空文件）
crates/server/web-tests/dock-*.test.js      新建
```

**命名注意**：仓库要能在 Windows 上检出，`Dock.js` 与 `dock.js` 只差大小写会在
大小写不敏感的文件系统上互相覆盖。store 文件名用 `agentDock.js`，不要用 `dock.js`。

不许改 `next.html`、`routes.js`、`js/ui/**`、`js/lib/**`、别的页面目录。
`js/lib/sse.js` 不够用时**不要在页面里重写一个解析器**，写进回复「需要 lib 支持」，
先用它能用的部分做一个能工作的版本。

## 接口事实（M12-12 落地后）

- `js/app/Dock.js` 已存在（55 行）：负责开合状态持久化与 `<960 / 960~1279 抽屉` 的骨架，
  但 `DOCK_READY = false`，整栏不渲染。本任务把它打开并接上对话 store，
  不另起一个平行的 Dock
- 页面用 `ui/services.js` 的 `useServices()`；`createAppServices` 已有
  `{ api, session, toasts, confirm, theme, router, timers, clipboard, navigate }`，
  本任务加 `dock` 与 `models` 两项
- `openDraft(id)` 来自 M12-22 的 `app/overlays.js`（`services.overlays.openDraft`）；
  M12-22 没提供的话，按任务书「回复里说明」先做成跳转 + 高亮并注明差异
- `lib/sse.js` 已能解析 `event:`/`data:` 块；缺的能力写进「需要 lib 支持」，不要重写

## 一处装配

对话状态放在 `app/` 的一个 store 里，而不是页面组件的 state 里：
切换页面、收起再展开，进行中的回答和历史都还在。组件卸载不能中断流。

```js
// js/app/agentDock.js
export function createAgentDock({ api, sse, storage, models })
// store: { open, width, page, selection, chat }
// chat: { history, busy, foot, items }
// send(text) / toggle() / setPage(route) / setSelection(obj)
```

`models` 是 M12-27 加的那个服务。它的 `revision` 变了，就把「已检查过模型」的标记清掉，
下次展开栏时重新查一次 `/providers`。旧实现是模型页直接写 `chatState.checked = false`，
新实现两边只通过这个数耦合。

## 栏的布局

| 视口 | 行为 |
|---|---|
| ≥1280 | 三栏。栏宽可拖（280~480，记住在 `storage` 里，键 `dock.width`），默认 320 |
| 960~1279 | 收成右侧抽屉，盖在内容上，点遮罩或按 Esc 关闭 |
| <960 | 同抽屉，但从底部的一个按钮唤起（导航此时也是抽屉，不要两个抽屉抢同一侧） |

开关状态记在 `storage`（键 `dock.open`）。首次访问默认展开。
收起时竖条上有一个 `A`，**有进行中的请求时竖条上的灯亮**——收起来不等于停。

## 对话

### 空状态

```
问点什么。
它只能读这台机器：进程、systemd 服务、容器、日志、磁盘。当前是只读档——看得到，改不了。
[体检] [磁盘] [失败服务] [内存]
```

四条建议的文案原样搬（`index.html:76` 的 `data-q`）：

| 按钮 | 发出的问题 |
|---|---|
| 体检 | 这台机器现在有什么异常？先看概况，再决定深挖什么。 |
| 磁盘 | 磁盘快满了吗？哪个挂载点占用最高？ |
| 失败服务 | 有哪些 systemd 服务处于 failed 状态？ |
| 内存 | 占用内存最高的五个进程是什么？ |

点了就直接发送。出现第一条消息后空状态消失。

**还没有模型时换另一段**（`chat.js:240`）：

```
还没有配置模型。
Agent 需要一个能调用工具的模型才能工作。填一个 base_url + api_key 就行，官方 API、中转站、自建 vLLM 都可以。
[去配置模型]   → 导航到 #/settings?tab=models
```

这次检查失败（网络、500）**不显示这段**，也不阻塞输入——真发送时还会再报一次（`chat.js:251`）。

### 消息与工具行

- 用户消息头像「你」，回答头像「A」。文本一律当文本，模型返回的内容里有 HTML 也原样显示
- 工具行：工具名、参数（压成一行、截到 140 字符）、状态。
  `tool_call` 时「运行中…」；`tool_result` 时按 `ok` 显示「完成 · Nms」或「失败 · Nms」，
  行的颜色跟着走，参数位置换成 `preview`（没有 `preview` 时留着原来的参数）
- 底部状态条：`step` → 「第 N/M 步 · 想下一步做什么」；`tool_call` → 「调用 <名>…」；
  开始时「连接模型…」；结束时 `stop === 'step_limit'` 显示「已用完步数预算」（`warn`），否则「完成」
- 底部那句说明保留：「只读观测 + 提议执行 · 最多 6 步工具调用」。
  步数上限将来从设置来（M12-04 的 `agent.max_steps`），现在先写死 6，旁边加注释

### 输入

- Enter 发送，Shift+Enter 换行。**`isComposing` 时不发送**——中文输入法选词按的回车不是发送（`chat.js:270`）
- 发送后清空输入框并复位高度；忙时按钮禁用、文案变「思考中…」
- 空白、纯空格不发送
- 结束后焦点回到输入框
- 输入框高度随内容长，上限 160px

### 发送与流

`POST /api/bot/chat`，body `{ "messages": [{ "role", "content" }] }`，**只发 `user` 与 `assistant`**。
工具消息是服务端自己的事，历史里不存（`chat.js:24` 的注释）。

SSE 帧：`event: agent`，`data:` 后是一个 `AgentEvent` JSON，事件之间空行分隔。
解析规则照 `chat.js:220` 的 `parseBlock`：一个块里可以有多行 `data:`，拼起来再 `JSON.parse`，
解析失败的块跳过。`data:` 前缀后的一个空格要去掉。

六种事件的处理：

| type | 做什么 |
|---|---|
| `step` | 改底部状态条 |
| `tool_call` | 加工具行，按 `id` 记下来 |
| `tool_result` | 更新对应行；`artifact` 以 `draft:` 开头时出提案卡 |
| `assistant` | 忽略（最终文本以 `done.content` 为准，旧实现就是这样） |
| `done` | 记录 `content` 与 `stop` |
| `failed` | 当错误处理 |

流正常结束且 `done.content` 非空：追加回答，推进历史。
**任何错误（HTTP 非 200、`failed` 事件、流中断）都把刚推进去的那条用户消息弹出来**
（`chat.js:213`）——这一轮没有可用回答，留着它只会让下一轮更乱。
错误本身作为一条 `error` 消息显示在记录里，底部状态条「出错」。

HTTP 非 200 时读 body：是 JSON 就取 `error` 字段，不是就用原文，都没有才用「请求失败 (状态码)」。

### 三处变化

**1. 提案就地打开，不再跳页。** 旧实现的「去批准」把人扔到剧本页（`chat.js:110`），
因为批准对话框只在那一页。现在审批对话框是全局的（M12-22 的执行服务提供 `openDraft(id)`），
卡片上的按钮直接打开它。卡片文案不变：「已生成待批准提案」+ draft id。
**栏里仍然没有「执行」按钮**——Agent 只能提议，批准是人的动作（ADR-005）。

**2. 带上当前页面上下文。** 发送时在消息数组末尾追加一条，不进可见历史、不进 `chat.history`：

```json
{ "role": "user", "content": "<context>\n页面：站点\n选中：example.com\n</context>\n\n<用户的原话>" }
```

只有「这一条」带上下文，历史里存的仍是原话——否则上下文会随着历史重复堆叠。
`page` 用路由的中文名（总览、站点、监控……），没有选中对象时不写「选中」那一行。
各页面通过 `dock.setSelection()` 上报选中对象，**这一页不负责各页面来调用**，只保证函数存在并有测试。

**3. 进行中可以切页。** 见「一处装配」。测试要证明：发送后立刻把栏卸载再挂上，
流里后续的事件仍然渲染出来。

## 测试（≥ 40 条）

SSE 用夹具回放：把若干 `AgentEvent` 编成帧喂给假的 `sse`，不要真发请求。

| 组 | 用例 |
|---|---|
| 空状态 | 四条建议的文案与发出的问题逐字一致；点「磁盘」后发出的就是那句问句；出现消息后空状态消失 |
| 无模型 | `providers` 返回空数组时显示那段文案与「去配置模型」；按钮导航到 `#/settings?tab=models`；接口 500 时不显示这段、输入框仍可用 |
| 重新检查 | `models.revision` 变化后，下次展开重新请求 `/providers` |
| 发送 | 请求体只有 `role` 与 `content`，且只有 user/assistant；忙时第二次 `send` 不发请求；纯空格不发；发送后输入清空、按钮变「思考中…」；结束后焦点回到输入框 |
| 输入法 | `isComposing` 为真时 Enter 不发送 |
| 事件 | 六种事件各自的效果；`tool_result.ok` 为 false 时行是失败色且文案「失败 · Nms」；`preview` 为空时保留原参数；参数超过 140 字符被截断；`stop: 'step_limit'` 时底部是「已用完步数预算」 |
| 解析 | 多行 `data:` 拼合；`data:` 后无空格；坏 JSON 的块被跳过且不中断；块之间以空行分隔 |
| 错误 | HTTP 500 带 `{error}` 时显示该文案；非 JSON body 显示原文；`failed` 事件显示 `message`；三种情况都把用户消息从历史弹出，且记录里有一条 error |
| 提案 | `artifact: 'draft:dr_123'` 出卡片且含 `dr_123`；点按钮调的是 `openDraft('dr_123')` 而不是导航；`artifact` 不是 `draft:` 开头时不出卡片；栏里不存在执行按钮 |
| 上下文 | 有选中对象时发出的最后一条包着 `<context>` 且历史里存的是原话；无选中对象时没有「选中」行；第二条消息不重复堆叠第一页的上下文 |
| 栏 | 收起再展开历史还在；卸载再挂载后续事件仍渲染；宽度拖到 200 被夹到 280、拖到 600 被夹到 480，且写入 storage；960 宽时渲染成抽屉 |
| 忙指示 | 收起状态下有进行中请求时竖条带忙标记 |

## 回复里额外说明

- `<context>` 这种塞进用户消息的做法，模型会不会把它复述给用户；你觉得有没有更好的传法（**按任务书做，想法写这里**）
- `sse.js` 现成的能力差了什么，你有没有自己补解析
- 流中断时「弹出用户消息」会不会误伤：用户已看到半截回答、然后连接断了，那条提问也消失了——你怎么处理的
- 抽屉与导航抽屉在 <960 时会不会叠在一起，你怎么避开的
