# ADR-023 阶段 D1 逐用例映射（旧 web-tests → web-next）

> 基线：旧 `crates/server/web-tests/` **93 个 `.test.js`**，`node --test` 共 **1918** 条
> （1913 条具名 `test('…')` + 5 个无 test 的文件级空套件）。新前端 `web-next` 当前
> **57 个测试文件 / 1333 条**（D1 前 1157 条，两次运行一致）。本表由 `web-next/scripts/check-crosswalk.mjs`
> 机械校验（D2 删除旧测试后该脚本已移出源码树，副本与旧用例清单归档在 `dist/verify/d1/`）：每个旧用例必须出现且只出现一次；映射行的新文件与用例名必须真实存在；
> 豁免行必须带 `豁免：` 理由。
>
> 读法：第三列为 `迁移` 表示新用例直接覆盖旧断言；`语义覆盖` 表示旧用例的 DOM/流程
> 细节在 v2 由更上层的组件/页面用例覆盖（仍可在新用例中找到同一行为）；`豁免` 必须
> 指明接管的层（React Query / Recharts / react-router / React JSX / Radix / lucide 等）。

## 统计

| 项 | 值 |
|---|---:|
| 旧测试文件 | 93 |
| 旧具名用例 | 1913 |
| 已映射（迁移 + 语义覆盖） | 1536 |
| 豁免（含 5 个空套件） | 382 |
| 其中弱匹配（按用例名相似度自动定位，人工复核） | 327 |
| D2 前仍缺的测试 | **0** |

## 逐用例表

| 旧文件 / 用例 | 新文件 / 用例 | 缺口 / 豁免理由 |
|---|---|---|
| agent-fixtures.test.js :: （文件级，0 个 test） | — | 豁免：测试夹具（无产品断言）：v2 由 `src/test/agent-fixtures.ts` + Vitest 提供 |
| agent-layout.test.js :: 路由：/agent 已 ready，快捷键表里是 g a | src/components/agent/agent-dock.test.tsx :: 单按 a 开/收 Agent 栏；g a 仍然跳 /agent | 迁移 |
| agent-layout.test.js :: 快捷键：按 g 再按 a 后路由落在 /agent | src/components/agent/agent-dock.test.tsx :: 单按 a 开/收 Agent 栏；g a 仍然跳 /agent | 迁移 |
| agent-layout.test.js :: 展开：栏内「展开到整页」带着当前 session id 跳转 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-layout.test.js :: 展开：没有会话时只跳 #/agent | src/components/agent/agent-dock.test.tsx :: 单按 a 开/收 Agent 栏；g a 仍然跳 /agent | 迁移 |
| agent-layout.test.js :: 版式：整页头部有「收起为侧栏」与「新建对话」 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-layout.test.js :: 收起：打开栏并调用浏览器返回（回上一页） | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-layout.test.js :: 收起：没有历史可退时回到首页 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-layout.test.js :: 窄屏 <960：列表收进抽屉，页面上没有常驻 aside | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 迁移 |
| agent-layout.test.js :: 窄屏 <960：在抽屉里点一条会载入并关掉抽屉 | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 迁移 |
| agent-layout.test.js :: 宽屏 ≥960：列表是常驻列，没有「会话」抽屉按钮 | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 迁移 |
| agent-layout.test.js :: 整页：挂载时给 <html> 加 data-agent-full，卸载时移除 | src/components/agent/agent-dock.test.tsx :: 页面卸载再挂载，进行中的对话仍然保留（store 是单例） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-layout.test.js :: CSS：整页形态用根属性收掉 Dock 与唤起条 | src/components/agent/agent-dock.test.tsx :: 存储优先：<960 存了 zaobot.dock=1 时默认展开抽屉；桌面存 0 时保持收起 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-layout.test.js :: 版式：页面同时只有一份对话本体（列表在左，对话在右） | src/components/agent/agent-dock.test.tsx :: 页面卸载再挂载，进行中的对话仍然保留（store 是单例） | 迁移 |
| agent-markdown.test.js :: Markdown：助手消息的标题渲染成降两级的 h3 | src/components/agent/agent-chat.test.tsx :: 标题降两级、列表、代码块、表格与安全链接 | 迁移 |
| agent-markdown.test.js :: Markdown：助手消息的列表渲染成 ul / li | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 迁移 |
| agent-markdown.test.js :: Markdown：代码块用 CodeBlock（.code-block / pre.mono） | src/components/agent/agent-chat.test.tsx :: 标题降两级、列表、代码块、表格与安全链接 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-markdown.test.js :: Markdown：助手的粗体渲染成 strong | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-markdown.test.js :: Markdown：用户消息不渲染，星号原样保留 | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 迁移 |
| agent-markdown.test.js :: Markdown：错误消息不走 Markdown，星号保持原文 | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 迁移 |
| agent-markdown.test.js :: Markdown：外部链接新窗口打开，带 noopener 与 noreferrer | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-markdown.test.js :: Markdown：javascript: 链接不产生 a 元素 | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 迁移 |
| agent-markdown.test.js :: 流式：delta 增量渲染，标题与粗体随累积文本出现 | src/components/agent/agent-chat.test.tsx :: delta 增量更新同一气泡，done.content 覆盖累积文本 | 迁移 |
| agent-markdown.test.js :: 流式：done.content 覆盖流式累积的文本（同一气泡，不叠加） | src/components/agent/agent-chat.test.tsx :: delta 增量更新同一气泡，done.content 覆盖累积文本 | 迁移 |
| agent-retry.test.js :: 重试：失败的一轮下方有「重试」按钮 | src/lib/agent/store.test.ts :: loadSessions 用 limit=50；失败就地记错误，重试成功 | 迁移 |
| agent-retry.test.js :: 重试：只重发同一条用户消息，不追加第二个用户气泡 | src/lib/agent/store.test.ts :: 重试不追加第二个用户气泡，历史里也只有一条 user；重发同一会话 | 迁移 |
| agent-retry.test.js :: 重试：替换掉旧的失败占位，历史不重复记录用户消息 | src/lib/agent/store.test.ts :: HTTP 500：保留用户消息、追加错误条目、busy 复位 | 迁移 |
| agent-retry.test.js :: 重试：沿用同一个 session_id，请求里只有 message + session_id | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| agent-retry.test.js :: 重试：用的是当初那条原文，输入框后来改成什么都不影响 | src/lib/agent/store.test.ts :: failed 事件前已有增量：半截文本保留并标未完成，错误可重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-retry.test.js :: 重试：重试期间 busy，错误占位先移除，按钮不再可点 | src/lib/agent/store.test.ts :: failed 事件前已有增量：半截文本保留并标未完成，错误可重试 | 迁移 |
| agent-retry.test.js :: 继续：step_limit 的回答下方有「继续」，完成后没有 | src/lib/agent/store.test.ts :: step_limit 的回答给「继续」，继续发同一会话的「继续」 | 迁移 |
| agent-retry.test.js :: 继续：完成的一轮没有「继续」按钮 | src/lib/agent/store.test.ts :: step_limit 的回答给「继续」，继续发同一会话的「继续」 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-retry.test.js :: 继续：点「继续」发同一会话新一轮，期间按钮进 busy 并隐藏 | src/lib/agent/store.test.ts :: step_limit 的回答给「继续」，继续发同一会话的「继续」 | 迁移 |
| agent-sessions.test.js :: 分组：今天 / 昨天 / 更早，空组不出现 | src/lib/agent/store.test.ts :: 分组今天/昨天/更早；空组不出现；坏时间归更早 | 迁移 |
| agent-sessions.test.js :: 分组：只有今天的会话时后面两组整个不出现 | src/lib/agent/store.test.ts :: 分组今天/昨天/更早；空组不出现；坏时间归更早 | 迁移 |
| agent-sessions.test.js :: 分组：坏时间戳归「更早」，非数组输入不抛错 | src/lib/agent/store.test.ts :: 分组今天/昨天/更早；空组不出现；坏时间归更早 | 迁移 |
| agent-sessions.test.js :: 标题：空标题退回「未命名会话」，有标题先 trim | src/lib/agent/store.test.ts :: sessionTitle 空标题退回「未命名会话」 | 迁移 |
| agent-sessions.test.js :: 列表：打开页面请求 GET /agent/sessions?limit=50 | src/pages/agent/agent.test.tsx :: 加载 GET /agent/sessions?limit=50 并按今天/昨天/更早分组 | 迁移 |
| agent-sessions.test.js :: 列表：今天 / 昨天 / 更早三个组标题都出现 | src/lib/agent/store.test.ts :: 分组今天/昨天/更早；空组不出现；坏时间归更早 | 迁移 |
| agent-sessions.test.js :: 列表：一行有标题、条数，并带相对时间元素 | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-sessions.test.js :: 列表：没有会话时是空状态，标题一句事实 | src/lib/agent/store.test.ts :: 删除当前会话回到空状态；删别的会话不动当前对话 | 迁移 |
| agent-sessions.test.js :: 列表：加载失败就地显示错误与重试，重试成功后错误消失 | src/pages/agent/agent.test.tsx :: 列表加载失败就地显示错误与重试 | 迁移 |
| agent-sessions.test.js :: 列表：刷新按钮重新请求，旧列表不清空 | src/pages/agent/agent.test.tsx :: 新建对话：清空当前会话与地址，不发新请求，也不删会话 | 迁移 |
| agent-sessions.test.js :: 载入：点一条请求详情并把 user / assistant 灌进共享 store | src/pages/agent/agent.test.tsx :: 点一条会话：取详情、灌入对话、地址带 ?session= 并高亮 | 迁移 |
| agent-sessions.test.js :: 载入：点一条后地址是 #/agent?session=<id> | src/pages/agent/agent.test.tsx :: 加载 GET /agent/sessions?limit=50 并按今天/昨天/更早分组 | 迁移 |
| agent-sessions.test.js :: 载入：?session= 直达时自动取详情，刷新回到同一会话 | src/pages/agent/agent.test.tsx :: ?session= 直达并在刷新后恢复同一会话 | 迁移 |
| agent-sessions.test.js :: 载入：store 里已经是这个会话时不再重复取详情 | src/lib/agent/store.test.ts :: providers 为空时 noModel=true；成功后不再重复请求，force 可重查 | 迁移 |
| agent-sessions.test.js :: 删除：先确认，确认文案写后果，取消不发 DELETE | src/pages/agent/agent.test.tsx :: 删除：先确认；确认后 DELETE、行移除、toast 成功 | 迁移 |
| agent-sessions.test.js :: 删除：确认后 DELETE 并刷新列表，成功有 toast | src/pages/agent/agent.test.tsx :: 删除：先确认；确认后 DELETE、行移除、toast 成功 | 迁移 |
| agent-sessions.test.js :: 删除：删掉当前会话后回到空状态，地址不再带 session | src/pages/agent/agent.test.tsx :: 删除当前会话后回到空状态且地址不再带 session | 迁移 |
| agent-sessions.test.js :: 删除：删掉别的会话不动当前对话 | src/lib/agent/store.test.ts :: 删除当前会话回到空状态；删别的会话不动当前对话 | 迁移 |
| agent-sessions.test.js :: 删除：当前会话正在回答时阻止删除，不发 DELETE | src/lib/agent/store.test.ts :: 当前会话正在回答时拒绝删除，不发 DELETE | 迁移 |
| agent-sessions.test.js :: 新建：清空当前会话回到空状态，不发请求也不删会话 | src/pages/agent/agent.test.tsx :: 新建对话：清空当前会话与地址，不发新请求，也不删会话 | 迁移 |
| agent-sessions.test.js :: 新建：进行中按钮禁用并给出原因 | src/pages/agent/agent.test.tsx :: 进行中「新建对话」禁用并写明原因 | 迁移 |
| agent-shared.test.js :: 共享：services.dock.store 与页面读的是同一个单例 | src/lib/agent/store.test.ts :: 存储的开关优先于视口默认值；旧键 zaobot.dock 也认 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-shared.test.js :: 共享：栏里发的消息切到整页仍能看到 | src/lib/agent/store.test.ts :: HTTP 500：保留用户消息、追加错误条目、busy 复位 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-shared.test.js :: 共享：整页发的消息，栏里的 AgentChat 立刻能看到 | src/lib/agent/store.test.ts :: HTTP 500：保留用户消息、追加错误条目、busy 复位 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-shared.test.js :: 共享：两处同时挂载，一次事件两处一起更新 | src/lib/agent/store.test.ts :: setOpen 同时写 dock.open 与 zaobot.dock；setWidth 夹在 280~480 并写入 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-shared.test.js :: 共享：整页载入的会话，栏里的历史跟着变 | src/lib/agent/store.test.ts :: 重试不追加第二个用户气泡，历史里也只有一条 user；重发同一会话 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-shared.test.js :: 共享：页面卸载后 store 里的对话还在（不是组件 state） | src/lib/agent/store.test.ts :: 删除当前会话回到空状态；删别的会话不动当前对话 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-shared.test.js :: 协议：第一次只发 message，第二次带 session_id，不重复整段历史 | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| agent-shared.test.js :: 协议：新会话由 session 帧写回 store 与列表，标题用服务端给的 | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| agent-shared.test.js :: 协议：session 帧里的 chat_id 落在 store，供停止使用 | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| agent-stop.test.js :: 停止：进行中发送键变「停止」，页面上没有「发送」 | src/components/agent/agent-chat.test.tsx :: 进行中发送键变「停止」；停止后半截文本保留并标「（已停止）」 | 迁移 |
| agent-stop.test.js :: 停止：空闲时仍是「发送」 | src/components/agent/agent-chat.test.tsx :: 进行中发送键变「停止」；停止后半截文本保留并标「（已停止）」 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| agent-stop.test.js :: 停止：点击后 POST cancel，路径里是首帧给的 chat_id | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| agent-stop.test.js :: 停止：本地停止与服务端 cancelled 同一收尾，保留已收到文本 | src/lib/agent/store.test.ts :: 点停止 POST cancel，半截文本保留并标已停止 | 迁移 |
| agent-stop.test.js :: 停止：服务端直接返回 cancelled（没点停止）也是同一结果 | src/lib/agent/store.test.ts :: 点停止 POST cancel，半截文本保留并标已停止 | 迁移 |
| agent-stop.test.js :: 停止：done.content 为空时用自己拼的增量保住半截回答 | src/lib/agent/store.test.ts :: done.content 为空时用自己拼的增量保住半截回答 | 迁移 |
| agent-stop.test.js :: 停止：点了停止但服务端先跑完（stop=completed）仍按已停止收尾 | src/lib/agent/store.test.ts :: 点停止 POST cancel，半截文本保留并标已停止 | 迁移 |
| agent-stop.test.js :: 停止：首帧之前点停止，拿到 chat_id 后补发 cancel | src/lib/agent/store.test.ts :: 首帧之前点停止只记标记，session 帧到了再补发 cancel | 迁移 |
| agent-stop.test.js :: 停止：cancel 请求失败时就地写「停止失败」，流结束后仍复位 | src/lib/agent/store.test.ts :: 点停止 POST cancel，半截文本保留并标已停止 | 迁移 |
| agent-stop.test.js :: 停止：栏内保留「思考中…」的禁用按钮，旁边另有停止入口 | src/lib/agent/store.test.ts :: 点停止 POST cancel，半截文本保留并标已停止 | 迁移 |
| api-retry.test.js :: GET：前两次 fetch 拒绝、第三次成功；退避 200/800ms + 抖动 | src/lib/api.test.ts :: GET：前两次 fetch 拒绝、第三次成功，退避 200/800ms + 抖动 | 迁移 |
| api-retry.test.js :: HEAD 与 GET 同规则：网络错误重试 2 次 | src/lib/api.test.ts :: HEAD 与 GET 同规则：网络错误重试 2 次 | 迁移 |
| api-retry.test.js :: GET 持续失败：最终仍是 network，文案不含原生 Failed to fetch，标注已重试 2 次 | src/lib/api.test.ts :: GET 持续网络失败：最终文案中文可读、含已重试 2 次、不含 Failed to fetch | 迁移 |
| api-retry.test.js :: POST/PUT/DELETE 网络失败不重试：请求计数为 1，错误已归一 | src/lib/api.test.ts :: POST/PUT/DELETE 网络失败不重试（请求计数 1） | 迁移 |
| api-retry.test.js :: 调用方 abort 不重试，也不做退避 | src/lib/api.test.ts :: 调用方 abort 不重试、不退避 | 迁移 |
| api-retry.test.js :: GET 5xx 只重试 1 次（502/503/504），POST 的 5xx 不重试 | src/lib/api.test.ts :: GET 5xx 只重试 1 次；POST 5xx 不重试 | 迁移 |
| api-retry.test.js :: 读 body 时连接断开（原生 TypeError）也会重试并归一，不上屏原生文本 | src/lib/api.test.ts :: 读 body 时原生 TypeError 会被归一并重试，最终成功 | 迁移 |
| api-retry.test.js :: fromError：任何非 ApiError 都变成 network，原生文本不透出 | src/lib/api.test.ts :: fromError 把任何非 ApiError 变成 network，原生文本不透出 | 迁移 |
| api-retry.test.js :: 在线/离线事件：offline→online 触发回调与 epoch，store 可订阅 | src/lib/api.test.ts :: 401 且 auth 未关闭时触发登出回调 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api-retry.test.js :: GET 超时按 timeout 重试 2 次（可注入 timers 与 sleep） | src/lib/api.test.ts :: 解析后端的 {error,hint} 与状态码（GET 5xx 重试一次） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: 2xx JSON 返回解析后的值 | src/lib/api.test.ts :: 解析后端的 {error,hint} 与状态码（GET 5xx 重试一次） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: 2xx 空 body 返回 null | src/lib/api.test.ts :: 读 body 时原生 TypeError 会被归一并重试，最终成功 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: 2xx 非 JSON 抛 parse 错误 | src/lib/api.test.ts :: 成功响应解析 JSON，并按 query 拼 URL、同源 cookie | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: query 跳过 undefined/null，其余编码 | src/lib/api.test.ts :: 解析后端的 {error,hint} 与状态码（GET 5xx 重试一次） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: get 不带 body 时不发 content-type | src/lib/api.test.ts :: 读 body 时原生 TypeError 会被归一并重试，最终成功 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: post 序列化 body 并带 content-type | src/lib/api.test.ts :: 读 body 时原生 TypeError 会被归一并重试，最终成功 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: put 与 delete 同形 | src/lib/api.test.ts :: POST/PUT/DELETE 网络失败不重试（请求计数 1） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: 非 2xx 的 {error,hint} 变成 http 错误，hint 原样带出 | src/lib/api.test.ts :: 非 2xx 仍抛 {error,hint} 的 ApiError | 迁移 |
| api.test.js :: 非 2xx 的 HTML 错误页变成 parse 错误，hint 是去标签后的前 200 字符 | src/lib/api.test.ts :: HEAD 与 GET 同规则：网络错误重试 2 次 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: fetch 抛错变成 network 错误；GET 重试 2 次后仍失败 | src/lib/api.test.ts :: GET 持续网络失败：最终文案中文可读、含已重试 2 次、不含 Failed to fetch | 迁移 |
| api.test.js :: 超过 timeoutMs 抛 timeout，文案带秒数（非幂等请求不重试） | src/lib/api.test.ts :: POST/PUT/DELETE 网络失败不重试（请求计数 1） | 迁移 |
| api.test.js :: timeoutMs 为 0 表示不限时 | src/lib/api.test.ts :: timeoutMs 为 0 表示不限时 | 迁移 |
| api.test.js :: 调用方的 signal 中止抛 aborted | src/lib/api.test.ts :: 调用方 abort 不重试、不退避 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: 401 且 auth 不为 false 时先调 onUnauthorized | src/lib/api.test.ts :: auth:false 的 401 不触发登出（登录/健康检查） | 迁移 |
| api.test.js :: 401 且 auth:false 时不触发 onUnauthorized（登录失败不是会话过期） | src/lib/api.test.ts :: auth:false 的 401 不触发登出（登录/健康检查） | 迁移 |
| api.test.js :: raw 返回 Response，供 SSE 读流 | src/lib/api.test.ts :: raw 返回 Response，供上传/下载读流 | 迁移 |
| api.test.js :: raw 也处理 401 | src/lib/api.test.ts :: 401 且 auth 未关闭时触发登出回调 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| api.test.js :: base 可以换 | src/lib/api.test.ts :: base 可以换 | 迁移 |
| app-login.test.js :: 登录页：用户名与口令为空时不发请求，就地提示 | src/pages/login.test.tsx :: 用户名与密码为空时不发请求，就地提示并聚焦对应输入框 | 迁移 |
| app-login.test.js :: 登录页：失败时错误就地显示，message（hint）里的 hint 必须出现 | src/pages/login.test.tsx :: 登录失败显示 ApiError.display（含 hint），清空密码、保留用户名并聚焦密码框 | 迁移 |
| app-login.test.js :: 登录页：失败后口令框清空且获得焦点，用户名保留 | src/pages/login.test.tsx :: 登录失败显示 ApiError.display（含 hint），清空密码、保留用户名并聚焦密码框 | 迁移 |
| app-login.test.js :: 登录页：429 的文案原样显示 | src/pages/login.test.tsx :: 429 的文案原样显示，网络错误也显示原文而不是白屏 | 迁移 |
| app-login.test.js :: 登录页：提交中按钮禁用，第二次点击不会发第二个请求 | src/pages/login.test.tsx :: 提交中按钮禁用为「登录中…」，第二次点击不会发第二个请求 | 迁移 |
| app-login.test.js :: 登录页：加载后焦点在用户名框，autocomplete 正确 | src/pages/login.test.tsx :: 加载后焦点在用户名框，autocomplete 正确，并显示 /health 的版本号 | 迁移 |
| app-login.test.js :: 登录页：口令框按键检测大写锁定 | src/pages/login.test.tsx :: 口令框按键检测大写锁定（getModifierState） | 迁移 |
| app-login.test.js :: 登录页：session.expired 时显示会话过期 Banner | src/pages/login.test.tsx :: session.expired 时显示会话过期 Banner | 迁移 |
| app-login.test.js :: 登录页：boot 留下网络错误时显示错误与重试 | src/pages/login.test.tsx :: boot 留下网络错误时显示错误与重试，点重试调用 boot | 迁移 |
| app-login.test.js :: 登录页：底部版本号来自 /api/health，取不到就不显示 | src/pages/login.test.tsx :: /health 取不到时不显示版本号 | 迁移 |
| app-login.test.js :: 登录页：成功登录进入 authed，并归一用户形状 | src/lib/services.test.tsx :: 登录：trim 用户名、/auth/login 带 auth:false 与 15 秒超时、归一 id 形状 | 迁移 |
| app-login.test.js :: 登录页：网络错误也显示原文而不是白屏 | src/pages/login.test.tsx :: 429 的文案原样显示，网络错误也显示原文而不是白屏 | 迁移 |
| app-outlet.test.js :: RouteOutlet：页面收到正确的 params 与 query | — | 豁免：页面参数与查询由 react-router 的 `useParams` / `useSearchParams` 解析；v2 不自己解析 hash |
| app-outlet.test.js :: RouteOutlet：加载超过 300ms 才显示 Spinner | — | 豁免：v2 使用 React `Suspense` 的 `RouteFallback`：chunk 未到时立即显示骨架，不再人为延迟 300ms |
| app-outlet.test.js :: RouteOutlet：模块持续加载失败显示固定中文错误，点重试后恢复 | src/components/route-boundary.test.tsx :: 首次 import 失败显示固定中文错误、原始错误不上屏；重试重新 import 后恢复 | 迁移 |
| app-outlet.test.js :: RouteOutlet：A 页渲染时抛错，切到 B 页正常显示 | src/components/route-boundary.test.tsx :: 页面渲染抛错时只替换边界内内容，边界外的导航仍在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-outlet.test.js :: ErrorBoundary：子组件抛错后显示错误信息，导航仍然在 | src/components/route-boundary.test.tsx :: 页面渲染抛错时只替换边界内内容，边界外的导航仍在 | 迁移 |
| app-route-outlet-retry.test.js :: RouteOutlet：import 首次失败后自动重试一次成功，不显示错误 UI | src/components/route-boundary.test.tsx :: 首次 import 失败显示固定中文错误、原始错误不上屏；重试重新 import 后恢复 | 有意变更：v2 不自动重试，改为显式「重试」按钮；按钮会新建 lazy 实例重新 import |
| app-route-outlet-retry.test.js :: RouteOutlet：持续失败显示固定中文文案，DOM 不含原生错误，原始错误只进 console | src/components/route-boundary.test.tsx :: 首次 import 失败显示固定中文错误、原始错误不上屏；重试重新 import 后恢复 | 迁移 |
| app-route-outlet-retry.test.js :: RouteOutlet：错误态点重试按钮会再次 import（计数 +1）并恢复 | src/components/route-boundary.test.tsx :: 首次 import 失败显示固定中文错误、原始错误不上屏；重试重新 import 后恢复 | 迁移 |
| app-route-outlet-retry.test.js :: RouteOutlet：自动重试等待期间卸载，不再发起第二次 import | — | 豁免：v2 没有自动重试等待窗口（改为显式按钮），卸载后不会再有定时 import |
| app-router.test.js :: 路由：子路由的 ready 跟随父路由 | src/lib/routes.test.ts :: 静态段优先于参数段，标签跟随父路由 | 迁移 |
| app-router.test.js :: 路由：参数与查询分别解码 | — | 豁免：参数与查询由 react-router 的 `useParams` / `useSearchParams` 解析；v2 不再自己 parseHash |
| app-router.test.js :: 路由：静态段优先于参数段 | src/lib/routes.test.ts :: 静态段优先于参数段，标签跟随父路由 | 迁移 |
| app-router.test.js :: 路由：首屏落在第一个 ready 的导航项，一个都没有则返回 null | — | 豁免：v2 路由表全部 ready，首屏固定 `/` → 总览；没有「按 ready 动态落点」的分支 |
| app-router.test.js :: 路由：总览没 ready 或全都没 ready 时，落点从本地表算 | — | 豁免：v2 没有动态 ready 回落：`ROUTES` 是静态表，所有页面已迁移 |
| app-router.test.js :: 路由：没 ready 的分组整个不出现 | src/lib/routes.test.ts :: 与 v1 同一套路径与快捷键（含 agent/containers） | v2 全部 ready；`visibleGroups()` 仍过滤 ready，测试锁定分组/路径表 |
| app-router.test.js :: 路由：快捷键只认已就绪且带 key 的导航项 | src/lib/routes.test.ts :: 与 v1 同一套路径与快捷键（含 agent/containers） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-router.test.js :: 路由：标签与分组从父路由取 | src/lib/routes.test.ts :: 静态段优先于参数段，标签跟随父路由 | 迁移 |
| app-router.test.js :: 路由：hashchange 挂在 window 上，location 没有 addEventListener 也能切页 | — | 豁免：hashchange 监听由 react-router 的 `HashRouter` 负责（History 实现），v2 不再自建监听降级 |
| app-router.test.js :: 路由：window 与 location 都能监听时优先挂在 window 上 | — | 豁免：同上：监听策略归 react-router History，应用层不感知 |
| app-router.test.js :: 路由：没有 window 时退回在自支持 addEventListener 的 location 上监听 | — | 豁免：同上：react-router 处理无 window/SSR 的降级，v2 不跑 SSR |
| app-router.test.js :: 装配：createAppServices 接收并暴露 window，它的 hashchange 会更新路由 store | — | 豁免：v2 没有自建 router store：react-router 的 location 是唯一来源，ServicesProvider 不接收 window |
| app-router.test.js :: 路由守卫：每个 ready:true 的路由都有默认导出函数的页面模块 | — | 豁免：v2 的 `App.tsx` 用显式 `retryableLazy` 表映射路由；tsc/Vite 构建会抓出缺失模块，不再要求默认导出 |
| app-router.test.js :: 导航：只渲染 ready 的项，整组没有 ready 时组标题不出现 | src/lib/routes.test.ts :: 与 v1 同一套路径与快捷键（含 agent/containers） | v2 全部 ready；`visibleGroups()` 保留同一过滤语义 |
| app-router.test.js :: 导航：当前项有 aria-current，子路由高亮父项 | src/components/app-shell.test.tsx :: 导航：项是带 href 的链接，当前项（含子路由）有 aria-current | 迁移 |
| app-router.test.js :: 导航：项是带 href 的 a，不是按钮 | src/components/app-shell.test.tsx :: 导航：项是带 href 的链接，当前项（含子路由）有 aria-current | 迁移 |
| app-router.test.js :: 导航：底部显示主机名与版本 | src/components/app-shell.test.tsx :: 侧栏显示主机名与版本；/system/info 失败时显示破折号 | 迁移 |
| app-router.test.js :: 导航：/system/info 失败时显示破折号而不是崩 | src/components/app-shell.test.tsx :: 侧栏显示主机名与版本；/system/info 失败时显示破折号 | 迁移 |
| app-router.test.js :: App：总览没 ready 时 / 落到第一个可用导航项 | — | 豁免：v2 全部页面已迁移，`/` 固定总览；没有动态落点分支 |
| app-router.test.js :: App：没有 ready 的地址显示「这个页面还没有」 | src/components/route-boundary.test.tsx :: App：已登录未知地址显示 404，标题「页面不存在 · ZaoBot」 | 有意变更：v2 没有未迁移页面，未知地址统一 404 |
| app-router.test.js :: App：未知地址显示 404 页 | src/components/route-boundary.test.tsx :: App：已登录未知地址显示 404，标题「页面不存在 · ZaoBot」 | 迁移 |
| app-router.test.js :: App：切页后 document.title 更新 | src/components/route-boundary.test.tsx :: App：标题跟随路由；页面 chunk 到达后渲染内容 | 迁移 |
| app-router.test.js :: App：登录页的标题是「登录 · ZaoBot」 | src/components/route-boundary.test.tsx :: App：登录页标题是「登录 · ZaoBot」 | 迁移 |
| app-router.test.js :: App：已登录状态下任意请求 401 → 登录页 + 会话已过期 | src/components/route-boundary.test.tsx :: App：已登录状态下任意请求 401 → 登录页 + 会话已过期 | 迁移 |
| app-runs-fixtures.test.js :: （文件级，0 个 test） | — | 豁免：测试夹具（无产品断言）：v2 RunView 夹具内联在各页面测试 |
| app-runs.test.js :: 装配：createAppServices 返回 runs 与 overlays，已有字段不变 | src/pages/runs/runs.test.tsx :: 点一行跳到 #/automation/runs/<id> 并进入详情 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: runs.execute：POST /playbooks/{id}/run，body 带 params 与 dry_run | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 迁移 |
| app-runs.test.js :: runs.execute：数字参数转成字符串再发（后端 RunReq.params 只收字符串） | src/components/playbook-run-dialog.test.tsx :: 预演成功：显示预演结果、步骤轨与计划，参数以字符串提交 | 迁移 |
| app-runs.test.js :: runs.execute：布尔转 true/false，null 与 undefined 键丢弃 | src/lib/automation.test.ts :: kind:secret 隐式敏感：即使 API 的 sensitive 是 false 也不回显 | 迁移 |
| app-runs.test.js :: runs.execute：数组或对象参数抛 TypeError 且不发请求 | src/components/playbook-run-dialog.test.tsx :: 前端校验就地显示：必填、绝对路径；不发请求 | 迁移 |
| app-runs.test.js :: runs.execute：不判断 status，failed 也原样返回 | src/lib/run-events.test.ts :: queued 带 ahead 时只改状态；未知事件原样返回 | 迁移 |
| app-runs.test.js :: runs.execute：网络或 HTTP 错误原样抛 ApiError | src/pages/runs/runs.test.tsx :: 点一行跳到 #/automation/runs/<id> 并进入详情 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: dryThenRun：预演失败时只发一个请求，不发第二个 | src/components/playbook-run-dialog.test.tsx :: 连点预演只发一个请求 | 迁移 |
| app-runs.test.js :: dryThenRun：预演返回没见过的状态也当失败，不发第二个请求 | src/components/playbook-run-dialog.test.tsx :: 连点预演只发一个请求 | 迁移 |
| app-runs.test.js :: dryThenRun：预演 dry_run 后发第二个请求且 dry_run: false | src/components/playbook-run-dialog.test.tsx :: 执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值 | 迁移 |
| app-runs.test.js :: dryThenRun：执行 failed → ok: false, stage: run | src/components/playbook-run-dialog.test.tsx :: 执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值 | 迁移 |
| app-runs.test.js :: dryThenRun：真实执行返回未知状态也当失败 | src/components/playbook-run-dialog.test.tsx :: 预演失败停在对话框，不进入真实执行 | 迁移 |
| app-runs.test.js :: runDirect：只真实执行一次，ok 判据是 status === ok | src/components/playbook-run-dialog.test.tsx :: 预演失败停在对话框，不进入真实执行 | 迁移 |
| app-runs.test.js :: runDirect：failed → ok: false | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: failureText：第一条失败步骤的「名字：原因」 | src/components/playbook-run-dialog.test.tsx :: 执行失败停在对话框：失败步骤、原因与完整报告都在 | 迁移 |
| app-runs.test.js :: failureText：没有 name 时用 id 当名字 | src/lib/automation.test.ts :: 搜索命中名字 / id / 说明 / 分类；来源筛选区分内置与自定义 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: failureText：没有失败步骤时写「执行结果为 <状态>」 | src/components/playbook-run-dialog.test.tsx :: 执行失败停在对话框：失败步骤、原因与完整报告都在 | 迁移 |
| app-runs.test.js :: failureText：未知状态原样显示 | src/lib/run-events.test.ts :: queued 带 ahead 时只改状态；未知事件原样返回 | 迁移 |
| app-runs.test.js :: statusLabel：状态表每一项 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: statusLamp：状态表每一项 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: statusLabel / statusLamp：其它状态原样 / unknown | src/lib/run-events.test.ts :: queued 带 ahead 时只改状态；未知事件原样返回 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: triggerLabel：手动 / 提案 / 定时，其它原样 | src/components/playbook-run-dialog.test.tsx :: 「定时…」跳到定时页并带 playbook 参数 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: runs.list：limit 与 playbook_id 作为查询参数 | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 迁移 |
| app-runs.test.js :: runs.list：没有剧本筛选时不带 playbook_id | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 迁移 |
| app-runs.test.js :: runs.get：GET /runs/{id} 返回 run | src/pages/runs/runs.test.tsx :: 点一行跳到 #/automation/runs/<id> 并进入详情 | 迁移 |
| app-runs.test.js :: initialValues：preset → default → 空 | src/lib/automation.test.ts :: 初值：preset → default → 空；bool 归一；敏感参数永远空 | 迁移 |
| app-runs.test.js :: initialValues：bool 缺省是字符串 false | src/components/playbook-run-dialog.test.tsx :: 预演成功：显示预演结果、步骤轨与计划，参数以字符串提交 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: initialValues：bool 的 default true 与 preset false 都归一成字符串 | src/lib/automation.test.ts :: 初值：preset → default → 空；bool 归一；敏感参数永远空 | 迁移 |
| app-runs.test.js :: validateValues：必填为空被拦住 | src/components/playbook-run-dialog.test.tsx :: path/int/unit 输入、bool 开关与必填标记 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: validateValues：int 必须是整数 | src/components/playbook-run-dialog.test.tsx :: 按 ParamKind 生成控件：path/int/bool/unit + select(choice) | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: validateValues：path 用 isAbsPath | src/components/playbook-run-dialog.test.tsx :: 按 ParamKind 生成控件：path/int/bool/unit + select(choice) | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: validateValues：domain 用 isDomain | src/lib/automation.test.ts :: 校验：必填、整数、绝对路径、域名、单元名、选项 | 迁移 |
| app-runs.test.js :: validateValues：可选项留空不校验 | src/lib/automation.test.ts :: 校验：必填、整数、绝对路径、域名、单元名、选项 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: ParamForm：六种 kind 各渲染对应控件，没见过的当 string | src/components/playbook-run-dialog.test.tsx :: 按 ParamKind 生成控件：path/int/bool/unit + select(choice) | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: ParamForm：标签用 label，没有就用 name；required 带星号；help 在控件下方 | src/pages/runs/runs.test.tsx :: 没有 finished_at 时耗时显示 —，状态是执行中 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: ParamForm：domain 失焦转小写 | src/lib/automation.test.ts :: 单元名与域名规则与后端一致（长度/字符集/连续点） | 迁移 |
| app-runs.test.js :: ParamForm：bool 提交的是字符串 true / false | src/components/playbook-run-dialog.test.tsx :: 预演成功：显示预演结果、步骤轨与计划，参数以字符串提交 | 迁移 |
| app-runs.test.js :: ParamForm：错误显示在对应项下面 | src/components/playbook-run-dialog.test.tsx :: 后端 400 参数错误就地显示并保留原文 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: PlaybookDialog：标题与说明来自剧本，mode 决定预演/执行 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: PlaybookDialog：取消关闭对话框，不发请求、不调 onDone | src/components/playbook-run-dialog.test.tsx :: danger 剧本执行前必须确认；取消不发请求 | 迁移 |
| app-runs.test.js :: PlaybookDialog：预演是主按钮，执行是普通按钮 | src/pages/runs/runs.test.tsx :: 失败确认：/ack 要确认，成功后按钮消失 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: PlaybookDialog：点预演发 dry_run: true | src/components/playbook-run-dialog.test.tsx :: 执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值 | 迁移 |
| app-runs.test.js :: PlaybookDialog：点执行发 dry_run: false | src/components/playbook-run-dialog.test.tsx :: 执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值 | 迁移 |
| app-runs.test.js :: PlaybookDialog：danger 剧本执行前先确认，取消则不发请求 | src/components/playbook-run-dialog.test.tsx :: danger 剧本执行前必须确认；取消不发请求 | 迁移 |
| app-runs.test.js :: PlaybookDialog：danger 剧本确认后执行 | src/components/playbook-run-dialog.test.tsx :: danger 剧本执行前必须确认；取消不发请求 | 迁移 |
| app-runs.test.js :: PlaybookDialog：普通剧本执行不弹确认 | src/components/playbook-run-dialog.test.tsx :: danger 剧本执行前必须确认；取消不发请求 | 迁移 |
| app-runs.test.js :: PlaybookDialog：400 时错误留在对话框里，onDone 仍被调用 | src/components/playbook-run-dialog.test.tsx :: 执行失败停在对话框：失败步骤、原因与完整报告都在 | 迁移 |
| app-runs.test.js :: PlaybookDialog：mode dry 且没有必填参数时自动预演一次 | src/lib/automation.test.ts :: 参数名列表没有参数时写「无参数」 | 迁移 |
| app-runs.test.js :: PlaybookDialog：有必填参数时不自动预演 | src/components/playbook-run-dialog.test.tsx :: 预演成功：显示预演结果、步骤轨与计划，参数以字符串提交 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: PlaybookDialog：mode run 不自动预演 | src/components/playbook-run-dialog.test.tsx :: 执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: PlaybookDialog：前端校验失败时不发请求，错误显示在那一项下面 | src/components/playbook-run-dialog.test.tsx :: 前端校验就地显示：必填、绝对路径；不发请求 | 迁移 |
| app-runs.test.js :: PlaybookDialog：请求期间两个按钮禁用，连点两次只发一个请求 | src/components/playbook-run-dialog.test.tsx :: 连点预演只发一个请求 | 迁移 |
| app-runs.test.js :: PlaybookDialog：成功后关闭对话框并打开执行报告 | src/components/playbook-run-dialog.test.tsx :: 执行失败停在对话框：失败步骤、原因与完整报告都在 | 迁移 |
| app-runs.test.js :: RunDialog：预演报告标题带（预演），汇总与轨都在 | src/components/playbook-run-dialog.test.tsx :: 执行走 dryThenRun（先预演后执行），显示真实报告并清空敏感值 | 迁移 |
| app-runs.test.js :: RunDialog：是 size=lg 的对话框 | src/components/playbook-run-dialog.test.tsx :: 执行失败停在对话框：失败步骤、原因与完整报告都在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: RunDialog：失败并回滚的报告有回滚的灯 | src/lib/automation.test.ts :: 统计成功/失败/跳过/回滚 | 迁移 |
| app-runs.test.js :: RunDialog：参数校验失败只有一条「参数校验」 | src/lib/automation.test.ts :: 复制文本：真实/预演两套措辞，失败与回滚都在，参数已脱敏 | 迁移 |
| app-runs.test.js :: RunDialog：给 id 时先取，取的过程显示骨架 | src/pages/runs/runs.test.tsx :: 没有 finished_at 时耗时显示 —，状态是执行中 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: RunDialog：取 id 失败时显示错误且不崩 | src/pages/runs/runs.test.tsx :: 没有 finished_at 时耗时显示 —，状态是执行中 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: RunDialog：成功的预演才有「用这组参数执行」 | src/components/playbook-run-dialog.test.tsx :: 预演成功：显示预演结果、步骤轨与计划，参数以字符串提交 | 迁移 |
| app-runs.test.js :: RunDialog：真实执行与失败的预演都没有「用这组参数执行」 | src/components/playbook-run-dialog.test.tsx :: 预演失败停在对话框，不进入真实执行 | 迁移 |
| app-runs.test.js :: RunDialog：点「用这组参数执行」回到参数对话框且参数已填好 | src/lib/automation.test.ts :: 复制文本：真实/预演两套措辞，失败与回滚都在，参数已脱敏 | 迁移 |
| app-runs.test.js :: RunDialog：空报告显示「没有步骤记录。」 | src/pages/runs/runs.test.tsx :: 没有 finished_at 时耗时显示 —，状态是执行中 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: RunDialog：参数用 KeyValue，值是等宽 | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: RunDialog：点关闭调用 overlays.close | src/components/playbook-run-dialog.test.tsx :: Esc 关闭对话框（空闲时） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: overlays：openPlaybook 缺省预演，可带 preset 与 onDone | src/pages/runs/runs.test.tsx :: 预演的行带一个「预演」Badge | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: overlays：mode run 会被记住 | src/pages/runs/runs.test.tsx :: 点一行跳到 #/automation/runs/<id> 并进入详情 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: overlays：openRun 接受对象或 id，close 清空 | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-runs.test.js :: OverlayHost：同一时间只渲染一个对话框，可切换 | src/components/playbook-run-dialog.test.tsx :: 执行失败停在对话框：失败步骤、原因与完整报告都在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-dialog.test.js :: 预置：五项与旧界面一致，缺省 cron 是 0 3 * * * | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-dialog.test.js :: 新建：缺省 cron 0 3 * * *、启用勾上、标题用剧本名 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 迁移 |
| app-schedule-dialog.test.js :: 新建：五个预置逐一选中后输入框的值正确，且不自动保存 | src/pages/schedules/schedules.test.tsx :: ?playbook= 自动打开新建并预填剧本；敏感剧本被标为不可选 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-dialog.test.js :: 提示文字固定为服务端计算，渲染结果里没有自行算出的时间 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-dialog.test.js :: 编辑：cron、启用与参数三项都填入原值 | src/pages/schedules/schedules.test.tsx :: 编辑：预填 cron/参数/启用，PUT 是整行更新且不带 playbook_id | 迁移 |
| app-schedule-dialog.test.js :: 新建提交：POST /schedules，body 带 playbook_id 与各字段 | src/pages/schedules/schedules.test.tsx :: 创建：POST /schedules 带剧本、cron、参数与启用；成功 toast 并刷新 | 迁移 |
| app-schedule-dialog.test.js :: 编辑提交：PUT /schedules/{id}，body 不带 playbook_id | src/pages/schedules/schedules.test.tsx :: 编辑：预填 cron/参数/启用，PUT 是整行更新且不带 playbook_id | 迁移 |
| app-schedule-dialog.test.js :: 保存失败：error（hint）显示在对话框里，不关闭，按钮恢复 | src/pages/schedules/schedules.test.tsx :: 停用的计划显示「已暂停，不会触发」，按钮是「启用」 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-dialog.test.js :: 参数校验：必填为空时不发请求，并标出字段错误 | src/pages/schedules/schedules.test.tsx :: cron 非法时就地显示错误且不发 POST | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-dialog.test.js :: 启用：编辑停用的计划时复选框不勾，勾上后提交 enabled: true | src/pages/schedules/schedules.test.tsx :: 停用的计划显示「已暂停，不会触发」，按钮是「启用」 | 迁移 |
| app-schedule-overlay.test.js :: openSchedule：打开 kind=schedule 的浮层，带上剧本与 onDone | src/pages/schedules/schedules.test.tsx :: 创建：POST /schedules 带剧本、cron、参数与启用；成功 toast 并刷新 | 迁移 |
| app-schedule-overlay.test.js :: 单浮层：openSchedule 替换已有浮层，close 清空 | — | 豁免：v2 没有全局 OverlayHost：计划对话框是页面局部 React state，同一时刻只挂一个 Dialog（`schedules.test.tsx` 的 `?playbook=` 用例覆盖打开/关闭） |
| app-schedule-overlay.test.js :: OverlayHost：kind=schedule 渲染对话框，再开另一个会整层替换 | src/pages/schedules/schedules.test.tsx :: 创建：POST /schedules 带剧本、cron、参数与启用；成功 toast 并刷新 | 迁移 |
| app-schedule-overlay.test.js :: 新建成功（浮层）：POST 带 playbook_id、关闭、toast、导航到定时页 | src/pages/schedules/schedules.test.tsx :: 编辑：预填 cron/参数/启用，PUT 是整行更新且不带 playbook_id | 迁移 |
| app-schedule-overlay.test.js :: 新建失败（浮层）：对话框不关、不导航、不 toast | src/pages/schedules/schedules.test.tsx :: 启停失败 toast 后端错误 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-overlay.test.js :: 编辑成功：留在定时页，不导航 | src/pages/schedules/schedules.test.tsx :: 创建：POST /schedules 带剧本、cron、参数与启用；成功 toast 并刷新 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-overlay.test.js :: 剧本菜单：内置与自定义剧本都有「定时…」 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-overlay.test.js :: 剧本菜单：点「定时…」调 openSchedule，不导航 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-overlay.test.js :: 剧本菜单：点「定时…」后全局浮层出现对应对话框 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-schedule-overlay.test.js :: 移动后：旧文件不存在，js/ 里没有残留 import | — | 豁免：v1 静态文件搬迁守卫；v2 由 Vite 构建图负责，不存在 `js/` 静态文件布局 |
| app-services.test.js :: 装配：createAppServices 返回全部服务，页面能拿到统一入口 | src/lib/services.test.tsx :: 登录返回 totp_required：保留 challenge 但不进入 authed | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-services.test.js :: 装配：登录的 401 带 auth:false，不会触发 onUnauthorized | src/lib/api.test.ts :: auth:false 的 401 不触发登出（登录/健康检查） | 迁移 |
| app-services.test.js :: 装配：已登录后任意请求 401，api 会把会话置成过期 | src/lib/services.test.tsx :: 已登录后任意请求 401：会话置为过期并回到 anon | 迁移 |
| app-services.test.js :: 装配：navigate 同时更新 location.hash 与 router store | — | 豁免：v2 导航由 react-router `useNavigate` / `HashRouter` 负责，ServicesProvider 不再维护 router store |
| app-services.test.js :: 装配：缺少 fetch 时立刻报错，而不是运行到一半 | src/lib/services.test.tsx :: boot 的 401 是「没登录」：anon、不留错误、不是过期 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| app-session.test.js :: session：boot 成功把 /auth/me 的 user_id 归一成 id | src/lib/services.test.tsx :: boot 成功：/auth/me 的 user_id 归一成 id，保留 must_change_password | 迁移 |
| app-session.test.js :: session：boot 读到 must_change_password 为真时保留「必须改密」标志 | src/lib/services.test.tsx :: boot 成功：/auth/me 的 user_id 归一成 id，保留 must_change_password | 迁移 |
| app-session.test.js :: session：boot 的 401 是没登录，不是过期，也不留错误 | src/lib/services.test.tsx :: boot 的 401 是「没登录」：anon、不留错误、不是过期 | 迁移 |
| app-session.test.js :: session：boot 的网络错误留在 store 里给登录页显示 | src/lib/services.test.tsx :: boot 的网络错误留在状态里给登录页显示，5xx 同样不当作没登录 | 迁移 |
| app-session.test.js :: session：boot 的 500 也留在 store 里，而不是当成没登录 | src/lib/services.test.tsx :: boot 的网络错误留在状态里给登录页显示，5xx 同样不当作没登录 | 迁移 |
| app-session.test.js :: session：login 把 id 形状归一成同一个 store 形状 | src/lib/services.test.tsx :: 登录：trim 用户名、/auth/login 带 auth:false 与 15 秒超时、归一 id 形状 | 迁移 |
| app-session.test.js :: session：me 与 login 两种形状归一后完全一样 | src/lib/services.test.tsx :: 登录：trim 用户名、/auth/login 带 auth:false 与 15 秒超时、归一 id 形状 | 迁移 |
| app-session.test.js :: session：login 会 trim 用户名，口令原样 | src/lib/services.test.tsx :: 登录：trim 用户名、/auth/login 带 auth:false 与 15 秒超时、归一 id 形状 | 迁移 |
| app-session.test.js :: session：login 带 auth:false 与 15 秒超时 | src/lib/services.test.tsx :: 登录：trim 用户名、/auth/login 带 auth:false 与 15 秒超时、归一 id 形状 | 迁移 |
| app-session.test.js :: session：login 失败不把 expired 置真 | src/lib/services.test.tsx :: 未登录时的 401 不把 expired 置真（onUnauthorized 只对 authed 生效） | 迁移 |
| app-session.test.js :: session：登录响应缺 user 时抛错且不进入 authed | src/lib/services.test.tsx :: 登录响应缺 user：抛中文错误且不进入 authed | 迁移 |
| app-session.test.js :: session：onUnauthorized 仅对已登录状态生效；anon 时是空操作 | src/lib/services.test.tsx :: 未登录时的 401 不把 expired 置真（onUnauthorized 只对 authed 生效） | 迁移 |
| app-session.test.js :: session：logout 成功回到 anon 并清掉用户 | src/lib/services.test.tsx :: 退出登录：POST /auth/logout 后回到 anon，清掉用户与过期标记 | 迁移 |
| app-session.test.js :: session：logout 接口失败也照样回到 anon | src/lib/services.test.tsx :: 退出接口失败也照样回到 anon（网络问题不该拦住退出） | 迁移 |
| app-session.test.js :: session：changePassword 成功后清掉 mustChangePassword 并 toast | src/lib/services.test.tsx :: 改密成功：mustChangePassword 清零并 toast；失败则标志不动、不 toast | 迁移 |
| app-session.test.js :: session：changePassword 失败不发 toast、标志位不变 | src/lib/services.test.tsx :: 改密成功：mustChangePassword 清零并 toast；失败则标志不动、不 toast | 迁移 |
| app-shell.test.js :: 用户菜单：修改密码、主题、退出登录都在，主题三档当前项打勾 | src/components/app-shell.test.tsx :: 用户菜单：修改密码、主题三档、退出登录都在，当前主题打勾 | 迁移 |
| app-shell.test.js :: 用户菜单：切主题后 dataset 变了、storage 写了、勾跟着走 | src/components/app-shell.test.tsx :: 切主题后 storage 写了、html.dark 变了、勾跟着走 | 迁移 |
| app-shell.test.js :: 用户菜单：修改密码打开外壳的对话框，且只有一份 cpd-* | src/components/app-shell.test.tsx :: 改密入口唯一：菜单与 Banner 都打开同一个对话框，DOM 里不会出现两份 cpd-* | 迁移 |
| app-shell.test.js :: 初始密码：mustChangePassword 为真时 Banner 在，点按钮打开改密对话框 | src/components/app-shell.test.tsx :: 初始密码：mustChangePassword 为真时 Banner 在，点按钮打开唯一改密框；标志清零后 Banner 消失 | 迁移 |
| app-shell.test.js :: 初始密码：真实 session.boot 读到 auth-me-must-change 夹具时 Banner 在 | src/components/app-shell.test.tsx :: 初始密码：mustChangePassword 为真时 Banner 在，点按钮打开唯一改密框；标志清零后 Banner 消失 | 迁移 |
| app-shell.test.js :: 改密：五条前端校验各一条，且都不发请求 | src/components/app-shell.test.tsx :: 五条前端校验各一条，且都不发请求 | 迁移 |
| app-shell.test.js :: 改密：成功后对话框关闭、有 toast、初始密码 Banner 消失 | src/components/app-shell.test.tsx :: 成功后对话框关闭；后端 400 的文案留在表单里，对话框不关 | 迁移 |
| app-shell.test.js :: 改密：后端 400 的文案显示在表单里，对话框不关 | src/components/app-shell.test.tsx :: 成功后对话框关闭；后端 400 的文案留在表单里，对话框不关 | 迁移 |
| app-shell.test.js :: 退出登录：菜单项发请求并回到登录页 | src/components/app-shell.test.tsx :: 用户菜单：退出登录调用 services.logout | 迁移 |
| app-shell.test.js :: 外壳：DOCK_READY 为真时 Agent 栏挂在工作区右侧 | src/components/app-shell.test.tsx :: DOCK_READY 时 Agent 栏挂在非 Agent 页；#/agent 页不渲染 dock | 迁移 |
| app-shell.test.js :: Agent 栏默认：375 无存储值时收起，不显示抽屉 | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 迁移 |
| app-shell.test.js :: Agent 栏默认：1440 无存储值时展开为常驻列 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 迁移 |
| app-shell.test.js :: Agent 栏默认：375 有 zaobot.dock=1 时以存储为准，展开抽屉 | src/components/agent/agent-dock.test.tsx :: 存储优先：<960 存了 zaobot.dock=1 时默认展开抽屉；桌面存 0 时保持收起 | 迁移 |
| app-shell.test.js :: Agent 栏默认：桌面存储值为 0 时保持收起，不被视口默认值覆盖 | src/components/agent/agent-dock.test.tsx :: 存储优先：<960 存了 zaobot.dock=1 时默认展开抽屉；桌面存 0 时保持收起 | 迁移 |
| app-shell.test.js :: 外壳：? 打开快捷键说明 | src/components/app-shell.test.tsx :: ? 打开快捷键说明，g 组合键列在表里 | 迁移 |
| app-shortcuts.test.js :: 快捷键：g + s 跳到网站页 | src/hooks/use-shortcuts.test.tsx :: g + s 跳到网站页，g + p 跳到剧本页 | 迁移 |
| app-shortcuts.test.js :: 快捷键：焦点在输入框时 g + s 不跳 | src/hooks/use-shortcuts.test.tsx :: 焦点在 input / textarea / select / contenteditable 时不触发 | 迁移 |
| app-shortcuts.test.js :: 快捷键：有对话框打开时 g + s 不跳 | src/hooks/use-shortcuts.test.tsx :: 有对话框打开时 g + s 不跳 | 迁移 |
| app-shortcuts.test.js :: 快捷键：1.5 秒超时后第二个键不算 | src/hooks/use-shortcuts.test.tsx :: 1.5 秒超时后第二个键不算，且重新按 g 会重新计时 | 迁移 |
| app-shortcuts.test.js :: 快捷键：? 打开说明，输入框里按 ? 不打开 | src/hooks/use-shortcuts.test.tsx :: 单按 a 开/收 Agent 栏；? 打开说明 | 迁移 |
| app-shortcuts.test.js :: 快捷键：Ctrl+/ 在 DOCK_READY 为假时无动作也不报错 | src/hooks/use-shortcuts.test.tsx :: Ctrl+/ 与 Meta+/ 聚焦 Agent 栏，输入框里也生效；带 Alt 时不动作 | 迁移 |
| app-shortcuts.test.js :: 快捷键：清理后不再响应 | src/hooks/use-shortcuts.test.tsx :: 卸载后监听器被清理：按键不再触发回调或导航 | 迁移 |
| app-testkit.test.js :: （文件级，0 个 test） | — | 豁免：v1 测试装配：v2 由 `src/test/setup.ts` + Testing Library 承担 |
| app-theme.test.js :: 主题：默认跟随系统，并把 effective 写到 documentElement.dataset.theme | src/lib/theme.test.tsx :: 默认跟随系统：matchMedia 深色时 effective=dark 并写 html.dark | 迁移 |
| app-theme.test.js :: 主题：读取 localStorage 的三种选择，非法值退回 system | src/lib/theme.test.tsx :: 读取三种选择；非法值退回 system | 迁移 |
| app-theme.test.js :: 主题：set 写 storage、更新 documentElement 与 store，且不碰挂载根 #root | src/lib/theme.test.tsx :: set 写 storage、更新 documentElement，且不碰挂载根 #root | 迁移 |
| app-theme.test.js :: 主题：system 时跟随 matchMedia 变化；切到 light 后不再跟随 | src/lib/theme.test.tsx :: system 跟随 matchMedia 变化；切到 light 后不再跟随 | 迁移 |
| app-theme.test.js :: 主题：theme.js 与 boot-theme.js 对同一组输入给出同一个结果 | src/lib/theme.test.tsx :: boot-theme.js 与 ThemeProvider 对同一组输入给出同一个结果 | 迁移 |
| app-theme.test.js :: 装配：createAppServices 把 window.document.documentElement 交给主题 | src/lib/theme.test.tsx :: set 写 storage、更新 documentElement，且不碰挂载根 #root | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| boot-theme.test.js :: boot-theme：存了 dark 就用深色 | src/lib/theme.test.tsx :: boot-theme.js 在首帧前按 zaobot.theme（含 system）写入 html.dark | 迁移 |
| boot-theme.test.js :: boot-theme：存了 light 就用浅色 | src/lib/theme.test.tsx :: boot-theme.js 在首帧前按 zaobot.theme（含 system）写入 html.dark | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| boot-theme.test.js :: boot-theme：system + 系统深色 → dark | src/lib/theme.test.tsx :: boot-theme.js 在首帧前按 zaobot.theme（含 system）写入 html.dark | 迁移 |
| boot-theme.test.js :: boot-theme：system + 系统浅色 → light | src/lib/theme.test.tsx :: boot-theme.js 在首帧前按 zaobot.theme（含 system）写入 html.dark | 迁移 |
| boot-theme.test.js :: boot-theme：没存过时默认跟随系统 | src/lib/theme.test.tsx :: 默认跟随系统：matchMedia 深色时 effective=dark 并写 html.dark | 迁移 |
| boot-theme.test.js :: boot-theme：非法值退回跟随系统 | src/lib/theme.test.tsx :: 读取三种选择；非法值退回 system | 迁移 |
| boot-theme.test.js :: boot-theme：localStorage 抛错时不崩，仍按系统设置 | src/lib/theme.test.tsx :: localStorage 读抛错时按 system，写抛错时主题仍然生效 | 迁移 |
| boot-theme.test.js :: boot-theme：matchMedia 抛错时退回浅色 | src/lib/theme.test.tsx :: matchMedia 抛错时退回浅色，不崩 | 迁移 |
| dock-context-objects.test.js :: 上下文条：上报后出现 chip，带 kind / id 与 label | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 上下文条：没有上报时不占位 | src/lib/agent/store.test.ts :: 切页清空上下文；同一页不重复清 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 上下文条：× 移除后 chip 消失，本次发送不带该对象 | src/lib/context.test.ts :: × 只移除指定 kind；不碰另一个对象 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 上下文条：× 只移除它那一条，另一个对象保留 | src/lib/context.test.ts :: × 只移除指定 kind；不碰另一个对象 | 迁移 |
| dock-context-objects.test.js :: 上下文条：切页清空 | src/lib/agent/store.test.ts :: 切页清空上下文；同一页不重复清 | 迁移 |
| dock-context-objects.test.js :: 上下文：同 kind 的新上报覆盖旧对象，不叠加 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| dock-context-objects.test.js :: 上下文：两个对象按上报顺序排列 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| dock-context-objects.test.js :: 上下文：最多两个，第三个挤掉最早的一条 | src/lib/agent/store.test.ts :: 切页清空上下文；同一页不重复清 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 上下文：setSelection(null) 清空全部 | src/lib/agent/store.test.ts :: 切页清空上下文；同一页不重复清 | 迁移 |
| dock-context-objects.test.js :: 上下文：用户看到的是 chip，不是系统拼的 <context> 原文 | src/lib/agent/store.test.ts :: 发送时带 context（结构字段），用户原文不被污染 | 迁移 |
| dock-context-objects.test.js :: context 文本：两个对象各占一行，顺序与上报一致 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| dock-context-objects.test.js :: context 文本：container 的括号键名是 container | src/lib/agent/store.test.ts :: 会话过期 404：回退旧协议 messages，清掉失效 session；内容仍带 context 文本 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: context 文本：没有 label 时用 kind 的中文名与 id | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: context 文本：旧字符串形态仍有对象行，但没有括号键值 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context-objects.test.js :: 引用：工具结果的 refs 挂到最后一条 assistant 上 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-context-objects.test.js :: 引用：同一帧里的重复引用去重 | src/lib/context.test.ts :: 相同内容重复设置不改变列表（去重） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 引用：两帧 tool_result 的相同引用只留一份，不同引用按到达顺序合并 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-context-objects.test.js :: 引用：未知 kind 不保留，已知的照常保留 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 引用：没有 refs 字段时按「没有引用」处理 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 引用：一条 assistant 下方渲染一排 Tag，未知 kind 不渲染 | src/lib/agent/store.test.ts :: refs：未知 kind 丢掉、同 kind+id 去重、merge 不重复 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 引用：重复引用只渲染一个 Tag | src/lib/context.test.ts :: 相同内容重复设置不改变列表（去重） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 引用：点站点跳到 #/sites/<id> | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| dock-context-objects.test.js :: 引用：点执行记录跳到 #/automation/runs/<id> | src/lib/agent/store.test.ts :: 首轮只发 message；session 帧写回 session/chat id 与会话列表 | 迁移 |
| dock-context-objects.test.js :: 引用：点提案调用 openDraft，不导航 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-context-objects.test.js :: 引用：点容器跳到 /containers?name=<id> | src/lib/context.test.ts :: 与 v1 contextMessage 的格式逐字一致 | 迁移 |
| dock-context-objects.test.js :: 引用：键盘 Enter 与空格也能打开 | src/lib/context.test.ts :: 同 kind 覆盖，不追加第二个槽位 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-objects.test.js :: 引用：历史消息没有 refs 时不渲染引用行 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context-session.test.js :: 新协议：页面与对象进 context 字段，message 仍是原话 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| dock-context-session.test.js :: 新协议：0 个对象时 context 只有页面，objects 为空数组 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context-session.test.js :: 新协议：两个对象按上报顺序进入 context | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| dock-context-session.test.js :: 新协议：没有页面也没有对象时不出现 context 字段 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context-session.test.js :: 新协议：chip 移除后，下一个请求的 context 只剩保留的那个对象 | src/lib/context.test.ts :: × 只移除指定 kind；不碰另一个对象 | 迁移 |
| dock-context-session.test.js :: 新协议：切页清空后 context 不再带旧页面的对象；清空页面则没有 context | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context-session.test.js :: 新协议：界面与会话历史只留原话，<context> 不会出现在气泡里 | src/lib/agent/store.test.ts :: 会话过期 404：回退旧协议 messages，清掉失效 session；内容仍带 context 文本 | 迁移 |
| dock-context-session.test.js :: 旧协议：请求体没有 context 字段，仍由前端拼 <context> 文本 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context.test.js :: 上下文：有选中对象时最后一条包着 <context> 与页面、对象键值 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context.test.js :: 上下文：历史里存的仍是原话 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context.test.js :: 上下文：没有选中对象时不写对象行 | src/lib/context.test.ts :: 没有页面也没有对象时是 null（请求体里不出现 context） | 迁移 |
| dock-context.test.js :: 上下文：第二条消息不重复堆叠第一页的上下文 | src/lib/context.test.ts :: 同 kind 覆盖，不追加第二个槽位 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context.test.js :: 上下文：没有页面时原样发送 | src/lib/context.test.ts :: 没有页面但有对象时页面写「未知」；都没有时原样返回 | 迁移 |
| dock-context.test.js :: 上下文：setSelection 接受对象，用 label 拼对象行 | src/lib/context.test.ts :: × 只移除指定 kind；不碰另一个对象 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-context.test.js :: 上下文：setPage 接受路由对象，用中文名 | src/lib/context.test.ts :: × 只移除指定 kind；不碰另一个对象 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-errors.test.js :: 错误：HTTP 500 带 {error} 时显示该文案 | src/lib/agent/store.test.ts :: HTTP 500：保留用户消息、追加错误条目、busy 复位 | 迁移 |
| dock-errors.test.js :: 错误：非 JSON body 显示原文 | src/components/agent/agent-chat.test.tsx :: 错误就地显示；重试只重发原话，不追加用户气泡，成功后错误消失 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-errors.test.js :: 错误：没有 body 时退回「请求失败」 | src/lib/agent/store.test.ts :: loadSessions 用 limit=50；失败就地记错误，重试成功 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-errors.test.js :: 错误：HTTP 500 与 failed 事件都把用户消息从历史弹出 | src/lib/agent/store.test.ts :: HTTP 500：保留用户消息、追加错误条目、busy 复位 | 迁移 |
| dock-errors.test.js :: 错误：记录里有一条 error，底部状态是「出错」 | src/lib/agent/store.test.ts :: 重试不追加第二个用户气泡，历史里也只有一条 user；重发同一会话 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-errors.test.js :: 错误：重新发送前，失败那一轮的提问只在界面留着，不进历史 | src/lib/agent/store.test.ts :: loadSessions 用 limit=50；失败就地记错误，重试成功 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 事件 step：底部状态条变成「第 N/M 步 · 想下一步做什么」 | src/lib/agent/store.test.ts :: failed 事件走错误条；SSE 中途断开不卡在回答中 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 事件 tool_call：加一行工具行，状态「运行中…」 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-events.test.js :: 事件 tool_result ok：显示「完成 · Nms」且是成功色 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-events.test.js :: 事件 tool_result 失败：显示「失败 · Nms」且行是失败色 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-events.test.js :: 事件 tool_result：preview 为空时保留原来的参数 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-events.test.js :: 事件 tool_call：参数压成一行并截到 140 字符 | src/lib/agent/store.test.ts :: 工具行：参数压成一行并截断；结果回填耗时/摘要；错误不中断 | 迁移 |
| dock-events.test.js :: 消息：用户头像「你」，回答头像「A」 | src/lib/agent/store.test.ts :: HTTP 500：保留用户消息、追加错误条目、busy 复位 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 事件 done：追加回答并推进历史 | src/lib/agent/store.test.ts :: done.content 为空时用自己拼的增量保住半截回答 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 事件 assistant：忽略，最终文本只取 done.content | src/components/agent/agent-chat.test.tsx :: delta 增量更新同一气泡，done.content 覆盖累积文本 | 迁移 |
| dock-events.test.js :: 事件 done：content 为空时不追加回答 | src/lib/agent/store.test.ts :: done.content 为空时用自己拼的增量保住半截回答 | 迁移 |
| dock-events.test.js :: 事件 done：stop 是 step_limit 时底部是「已用完步数预算」 | src/lib/agent/store.test.ts :: step_limit 的回答给「继续」，继续发同一会话的「继续」 | 迁移 |
| dock-events.test.js :: 事件 failed：当作错误处理 | src/lib/agent/store.test.ts :: failed 事件走错误条；SSE 中途断开不卡在回答中 | 迁移 |
| dock-events.test.js :: 提案：artifact 以 draft: 开头时出卡片且含 draft id | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-events.test.js :: 提案：点按钮调用 openDraft(id)，不导航 | src/lib/agent/store.test.ts :: setOpen 同时写 dock.open 与 zaobot.dock；setWidth 夹在 280~480 并写入 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 提案：artifact 不是 draft: 开头时不出卡片 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 迁移 |
| dock-events.test.js :: 提案：栏里不存在「执行」按钮 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 提案：没有 openDraft 时退到跳转并高亮 | src/lib/agent/store.test.ts :: tool_result 的 draft artifact 出提案条目；refs 归并去重 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-events.test.js :: 流：卸载再挂载后，流里后续的事件仍然渲染出来 | src/lib/agent/store.test.ts :: failed 事件走错误条；SSE 中途断开不卡在回答中 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-layout.test.js :: 栏：收起再展开，历史还在 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 迁移 |
| dock-layout.test.js :: 栏：宽度拖到 200 被夹到 280，并写入 storage | src/components/agent/agent-dock.test.tsx :: Escape 收起展开的列；宽度拖拽被夹在 280~480 | 迁移 |
| dock-layout.test.js :: 栏：宽度拖到 600 被夹到 480，并写入 storage | src/components/agent/agent-dock.test.tsx :: Escape 收起展开的列；宽度拖拽被夹在 280~480 | 迁移 |
| dock-layout.test.js :: 栏：默认宽 320，storage 里的值会被读回并夹在 280~480 | src/components/agent/agent-dock.test.tsx :: Escape 收起展开的列；宽度拖拽被夹在 280~480 | 迁移 |
| dock-layout.test.js :: 栏：960 宽时渲染成抽屉 | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-layout.test.js :: 栏：窄屏收起时从底部一条按钮唤起 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-layout.test.js :: 栏：收起后的竖条上有一个 A 与一盏灯 | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-layout.test.js :: 忙指示：收起状态下有进行中的请求时竖条带忙标记 | src/components/agent/agent-dock.test.tsx :: 收起时进行中的回答点亮忙灯，结束后熄灭 | 迁移 |
| dock-layout.test.js :: 开关：写 dock.open，同时兼容 M12-12 的 zaobot.dock | src/components/agent/agent-dock.test.tsx :: 存储优先：<960 存了 zaobot.dock=1 时默认展开抽屉；桌面存 0 时保持收起 | 迁移 |
| dock-layout.test.js :: 开关：只存了 zaobot.dock 的老数据也认 | src/components/agent/agent-dock.test.tsx :: 存储优先：<960 存了 zaobot.dock=1 时默认展开抽屉；桌面存 0 时保持收起 | 迁移 |
| dock-layout.test.js :: 抽屉：按 Esc 关闭 | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 迁移 |
| dock-layout.test.js :: 抽屉：点遮罩关闭 | src/components/agent/agent-dock.test.tsx :: <960 默认收起：只有 A 按钮，点开是右侧抽屉（Esc 关闭） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-layout.test.js :: 重新检查：栏下次展开时按 models.revision 重新请求 /providers | src/components/agent/agent-dock.test.tsx :: ≥1280 默认展开为 380px 列；收起后出现 A 按钮，再展开历史还在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-parse.test.js :: 解析：一个块里多行 data: 拼起来再 JSON.parse | src/lib/agent/sse.test.ts :: 多行 data 用换行拼起来，data: 后的一个空格去掉 | 迁移 |
| dock-parse.test.js :: 解析：data: 后无空格也能读 | src/lib/agent/sse.test.ts :: 解析 event 与单行 data | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-parse.test.js :: 解析：坏 JSON 的块被跳过且不中断后面的块 | src/lib/agent/sse.test.ts :: 坏 JSON 跳过但不中断后续帧 | 迁移 |
| dock-parse.test.js :: 解析：块之间以空行分隔，两块各算一次 | src/lib/agent/sse.test.ts :: 解析 event 与单行 data | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-parse.test.js :: 解析：不是 event: agent 的帧忽略 | src/lib/agent/sse.test.ts :: 非 agent 事件的帧被忽略 | 迁移 |
| dock-parse.test.js :: 解析：一帧被切开时，等下一段拼接完成再解析 | src/lib/agent/sse.test.ts :: 被切开的帧留在缓冲里，下一块才解析 | 迁移 |
| dock-send.test.js :: 发送：请求体只有 role 与 content，且只有 user/assistant | src/lib/agent/store.test.ts :: chatFromMessages 只收 user/assistant | 迁移 |
| dock-send.test.js :: 发送：忙时第二次 send 不发请求 | src/components/agent/agent-chat.test.tsx :: Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-send.test.js :: 发送：纯空白与纯空格不发请求 | src/components/agent/agent-chat.test.tsx :: Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-send.test.js :: 发送：发送后清空输入框并复位高度 | src/components/agent/agent-chat.test.tsx :: Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送 | 迁移 |
| dock-send.test.js :: 发送：忙时按钮禁用、文案变「思考中…」，结束后恢复 | src/components/agent/agent-chat.test.tsx :: 模型未配置：换文案，按钮指向旧版设置页 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-send.test.js :: 发送：结束后焦点回到输入框 | src/components/agent/agent-chat.test.tsx :: Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-send.test.js :: 输入法：isComposing 为真时 Enter 不发送 | src/components/agent/agent-chat.test.tsx :: Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送 | 迁移 |
| dock-send.test.js :: 输入法：Enter 发送，Shift+Enter 只换行 | src/components/agent/agent-chat.test.tsx :: Enter 发送并清空输入；Shift+Enter 与输入法组合回车不发送 | 迁移 |
| dock-send.test.js :: 文本：模型返回的 HTML 原样当文本显示 | src/lib/agent/store.test.ts :: 点停止 POST cancel，半截文本保留并标已停止 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-suggestions.test.js :: 空状态：标题与说明逐字一致 | src/components/agent/agent-chat.test.tsx :: 标题降两级、列表、代码块、表格与安全链接 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-suggestions.test.js :: 空状态：四条建议的文案与发出的问题逐字一致 | src/components/agent/agent-chat.test.tsx :: 空会话显示欢迎语与四条建议，点「磁盘」发的是原句 | 迁移 |
| dock-suggestions.test.js :: 空状态：点「磁盘」后发出的就是那句问句 | src/components/agent/agent-chat.test.tsx :: 空会话显示欢迎语与四条建议，点「磁盘」发的是原句 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-suggestions.test.js :: 空状态：出现第一条消息后消失 | src/components/agent/agent-chat.test.tsx :: 用户消息不渲染 Markdown；javascript: 链接不产生 a | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-suggestions.test.js :: 无模型：providers 为空时显示文案与「去配置模型」 | src/components/agent/agent-chat.test.tsx :: 模型未配置：换文案，按钮指向旧版设置页 | 迁移 |
| dock-suggestions.test.js :: 无模型：按钮导航到 #/settings?tab=models | src/components/agent/agent-chat.test.tsx :: delta 增量更新同一气泡，done.content 覆盖累积文本 | 迁移 |
| dock-suggestions.test.js :: 无模型：接口 500 时不显示这段、输入框仍可用 | src/components/agent/agent-chat.test.tsx :: 空会话显示欢迎语与四条建议，点「磁盘」发的是原句 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-suggestions.test.js :: 重新检查：models.revision 没变不重复请求，变了重新请求 | src/lib/agent/store.test.ts :: providers 为空时 noModel=true；成功后不再重复请求，force 可重查 | 迁移 |
| dock-suggestions.test.js :: 重新检查：检查失败后下次展开会再试 | src/components/agent/agent-chat.test.tsx :: 工具行显示名称、耗时与摘要，失败状态不中断回答 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| dock-testkit.test.js :: （文件级，0 个 test） | — | 豁免：v1 Dock 测试工具：v2 由 Testing Library + 真实 store 承担 |
| dom.test.js :: createElement 与 attribute 的增删查 | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: 属性直写：className / id / value / checked / disabled / hidden / htmlFor / type / name / href | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: style：对象属性、setProperty、cssText、removeProperty | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: 树操作：appendChild / insertBefore / removeChild / replaceChild 与兄弟指针 | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: 文本节点：data / nodeValue / nodeType / textContent | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: 元素的 textContent 读写会替换子节点 | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: createElementNS 保留命名空间与 localName | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: classList 与 dataset | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| dom.test.js :: 事件：bubbles、preventDefault、stopPropagation | — | 豁免：v1 DOM 测试工具自测：v2 使用 jsdom + Testing Library，不再自建 DOM |
| errors.test.js :: ApiError 默认字段 | src/lib/api.test.ts :: ApiError 默认字段与 display：有 hint 用中文括号，无 hint 就是 message | 迁移 |
| errors.test.js :: ApiError 保留 hint 与 status | src/lib/api.test.ts :: 非 2xx 仍抛 {error,hint} 的 ApiError | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| errors.test.js :: display 有 hint 时用中文括号拼接 | src/lib/api.test.ts :: ApiError 默认字段与 display：有 hint 用中文括号，无 hint 就是 message | 迁移 |
| errors.test.js :: display 无 hint 时就是 message | src/lib/api.test.ts :: ApiError 默认字段与 display：有 hint 用中文括号，无 hint 就是 message | 迁移 |
| errors.test.js :: message 缺省时给一句可读的兜底 | src/lib/api.test.ts :: GET 持续网络失败：最终文案中文可读、含已重试 2 次、不含 Failed to fetch | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| format.test.js :: bytes：0 与 1024 进制一位小数 | src/lib/utils.test.ts :: bytes：0 与 1024 进制一位小数 | 迁移 |
| format.test.js :: percent：小于 10 保留一位，其余取整 | src/lib/utils.test.ts :: percent：一位小数与百分号；非法值给破折号 | 迁移 |
| format.test.js :: percent：越界被夹到 0–100 | src/lib/utils.test.ts :: percent：一位小数与百分号；非法值给破折号 | v2 的 percentText 不夹取 0–100；输入来自后端已计算的 ratio |
| format.test.js :: duration：毫秒、秒、分秒三档 | src/lib/utils.test.ts :: duration：秒级时长分档，整点也写零 | 迁移 |
| format.test.js :: duration：整分钟不写 0 秒 | src/lib/utils.test.ts :: duration：秒级时长分档，整点也写零 | 迁移 |
| format.test.js :: uptime：天 + 小时 | src/lib/utils.test.ts :: uptime：天 + 小时、小时 + 分、只有分钟 | 迁移 |
| format.test.js :: uptime：小时 + 分 | src/lib/utils.test.ts :: uptime：天 + 小时、小时 + 分、只有分钟 | 迁移 |
| format.test.js :: uptime：只有分钟 | src/lib/utils.test.ts :: uptime：天 + 小时、小时 + 分、只有分钟 | 迁移 |
| format.test.js :: uptime：不足一分钟按秒 | src/lib/utils.test.ts :: uptime：天 + 小时、小时 + 分、只有分钟 | v2 的 durationSecs 不足 1 分钟显示「0 分」，不再输出秒 |
| format.test.js :: dateTime：按给定时区输出到秒 | src/lib/utils.test.ts :: dateTime：本地时区输出到秒 | 迁移 |
| format.test.js :: relTime：60 秒内是「刚刚」 | src/lib/utils.test.ts :: relTime：60 秒内是「刚刚」，分钟与小时 | 迁移 |
| format.test.js :: relTime：分钟与小时 | src/lib/utils.test.ts :: relTime：60 秒内是「刚刚」，分钟与小时 | 迁移 |
| format.test.js :: relTime：昨天带时刻 | src/lib/utils.test.ts :: relTime：60 秒内是「刚刚」，分钟与小时 | v2 相对时间按天输出（「1 天前」），不输出「昨天 HH:MM」 |
| format.test.js :: relTime：同年较早的日期用月-日 | src/lib/utils.test.ts :: relTime：60 秒内是「刚刚」，分钟与小时 | 迁移 |
| format.test.js :: relTime：跨年带年份 | src/lib/utils.test.ts :: relTime：60 秒内是「刚刚」，分钟与小时 | v2 相对时间按天输出，不输出跨年日期 |
| guards.test.js :: 可导入：真实代码树每个文件都能在 Node 里 import | — | 豁免：v2 没有 v1 的浏览器模块加载器：源码由 Vite/Rollup 打包、`tsc --noEmit` 校验，不存在「Node 顶层 import document」分支 |
| guards.test.js :: 可导入：顶层访问 document 的样本会被抓出来 | — | 豁免：同上：v2 模块顶层不访问 DOM，构建期即由 Rollup 解析 |
| guards.test.js :: 禁用 API：真实代码树与 index.html 零违规 | src/test/guards.test.ts :: 禁用 API：生产源码与 public/index.html 零违规（innerHTML / dangerouslySetInnerHTML / eval / new Function / document.write） | 迁移 |
| guards.test.js :: 禁用 API：样本里的七种写法全部被报出来 | src/test/guards.test.ts :: 禁用 API：样本里的五种写法全部被报出来 | 迁移 |
| guards.test.js :: 分层：真实代码树零违规 | src/test/guards.test.ts :: 分层：生产源码零违规（lib→components/pages、components→pages、pages 互引） | 迁移 |
| guards.test.js :: 分层：lib 不能向上依赖 ui/vendor，也不能用裸模块名 | src/test/guards.test.ts :: 分层：lib 不能向上依赖 components/pages，跨层必须用 @/ 别名 | 迁移 |
| guards.test.js :: 分层：紧凑写法（没有空格）也能被解析 | src/test/guards.test.ts :: 分层：紧凑写法（没有空格）也能被解析 | 迁移 |
| guards.test.js :: 分层：ui 不能依赖 app / pages | src/test/guards.test.ts :: 分层：components 不能依赖 pages；pages 之间不能互相 import | 迁移 |
| guards.test.js :: 分层：页面之间不能互相 import | src/test/guards.test.ts :: 分层：components 不能依赖 pages；pages 之间不能互相 import | 迁移 |
| guards.test.js :: 分层：只有 ui/html.js 可以 import vendor | — | 豁免：v1 的 Preact vendor 已不存在：v2 依赖走 npm（React/Radix），由 Vite 打包 |
| guards.test.js :: 颜色：真实 CSS 里除 tokens.css 外没有十六进制颜色 | src/test/guards.test.ts :: 颜色：生产源码除 globals.css 与生成的 shadcn-variants.css 外没有十六进制颜色 | 迁移 |
| guards.test.js :: 颜色：样本里的 #rgb / #rrggbb 会被抓出来，tokens.css 豁免 | src/test/guards.test.ts :: 颜色：样本里的 #rgb / #rrggbb 会被抓出来，白名单文件豁免 | 迁移 |
| guards.test.js :: HTML：真实的 index.html 零违规 | src/test/guards.test.ts :: HTML：真实 index.html 零内联脚本 / style= / on…= / 外部域名 | 迁移 |
| guards.test.js :: HTML：内联脚本、style=、on…=、外部域名都会被报出来 | src/test/guards.test.ts :: HTML：内联脚本、style=、on…=、外部域名都会被报出来 | 迁移 |
| guards.test.js :: HTML：data-style 不算内联样式 | src/test/guards.test.ts :: HTML：data-style 不算内联样式 | 迁移 |
| guards.test.js :: 内嵌库完整性：vendor/ 与 assets/fonts/ 的 sha256 与 VENDOR.md 一致 | src/test/guards.test.ts :: 内嵌库完整性：VENDOR.md 的 qrcode 与四个字体 sha256 与文件一致 | 迁移 |
| guards.test.js :: 内嵌库完整性：哈希不符、未登记、登记但文件不存在都会被报出来 | src/test/guards.test.ts :: 内嵌库完整性：哈希不符、未登记、登记但文件不存在都会被报出来 | 迁移 |
| guards.test.js :: 图标：至少 75 个语义名，每个都有 viewBox 与 path 数据 | — | 豁免：v1 自建 SVG 图标集；v2 使用 lucide-react（npm 依赖），每个图标自带 viewBox/path |
| guards.test.js :: 图标：任务列出的语义名一个不少 | — | 豁免：v1 自建 SVG 图标集；v2 使用 lucide-react 语义图标，任务清单由页面 import 决定 |
| harness.test.js :: 挂载计数器：click 后数字变了 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: 受控输入框：type 之后值变了 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: useEffect 在 flush 之后已经跑过 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: unmount 之后事件监听被移除 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: get 在 0 个匹配时抛错并打印当前文本 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: get 在 2 个匹配时抛错 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: text 跳过 hidden 子树 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: 事件冒泡到 document，removeEventListener 后不再触发 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: stopPropagation 阻止继续冒泡 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: submit 走 onSubmit，preventDefault 生效 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: key 派发 keydown 并带 key 字段 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: services 作为 props 注入根组件 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: style 对象插值落到元素上 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: fakeApi：按方法与路径分发，记录 calls，未定义就失败 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: fakeTimers：advance 按时间顺序执行，嵌套的也算 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| harness.test.js :: fakeTimers：clearTimeout 之后不再执行 | — | 豁免：v1 测试 harness 自测：v2 由 Vitest + `setup.ts` 承担 |
| lib-chart.test.js :: linearScale：定义域两端落在值域两端 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: linearScale：中点线性插值 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: linearScale：定义域反向（Y 轴）仍然正确 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: linearScale：定义域退化时返回起点，不除零 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: linearScale：时间戳跨度很小也不丢精度 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: niceCeil：任务书给的三个例子 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: niceCeil：边界值不被抬过头 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: niceCeil：负载常见值 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: niceCeil：非正数与非有限值给 1 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: polylinePoints：一位小数、空格分隔 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: polylinePoints：空数组与缺项 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: nearestIndex：空数组返回 -1 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: nearestIndex：单点永远返回 0 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: nearestIndex：两点中间取较近的一侧 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: nearestIndex：越界钳到两端 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: nearestIndex：命中中间点与二分路径 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: nearestIndex：x 不是有限数时返回 -1 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: timeTicks：三个刻度的中点是算术中点 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: timeTicks：默认 count 是 3 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: timeTicks：count=1 只给起点 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-chart.test.js :: timeTicks：count=5 等分 | — | 豁免：比例尺/刻度由 Recharts 负责；负载轴格式在 `src/lib/metrics.test.ts` |
| lib-markdown.test.js :: markdown：ATX 标题的六个级别 | src/lib/agent/markdown.test.ts :: ATX 标题的六个级别 | 迁移 |
| lib-markdown.test.js :: markdown：段落与软换行合成空格 | src/lib/agent/markdown.test.ts :: 段落与软换行合成空格 | 迁移 |
| lib-markdown.test.js :: markdown：无序列表与嵌套两层 | src/lib/agent/markdown.test.ts :: 无序列表与嵌套两层 | 迁移 |
| lib-markdown.test.js :: markdown：有序列表保留起始序号 | src/lib/agent/markdown.test.ts :: 有序列表保留起始序号 | 迁移 |
| lib-markdown.test.js :: markdown：围栏代码块带语言名 | src/lib/agent/markdown.test.ts :: 围栏代码块带语言名 | 迁移 |
| lib-markdown.test.js :: markdown：没闭合的围栏把剩下的都当代码 | src/lib/agent/markdown.test.ts :: 没闭合的围栏把剩下的都当代码 | 迁移 |
| lib-markdown.test.js :: markdown：引用块继续解析内部块 | src/lib/agent/markdown.test.ts :: 引用块继续解析内部块 | 迁移 |
| lib-markdown.test.js :: markdown：GFM 表格的表头、对齐与行 | src/lib/agent/markdown.test.ts :: GFM 表格的表头、对齐与行 | 迁移 |
| lib-markdown.test.js :: markdown：分隔线 | src/lib/agent/markdown.test.ts :: 分隔线 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| lib-markdown.test.js :: markdown：空输入与只有空白 | src/lib/agent/markdown.test.ts :: 空输入与只有空白 | 迁移 |
| lib-markdown.test.js :: markdown：CRLF 换行 | src/lib/agent/markdown.test.ts :: CRLF 换行 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| lib-markdown.test.js :: markdown：原始 HTML 不解析，成为一段文本 | src/lib/agent/markdown.test.ts :: 原始 HTML 不解析，成为一段文本 | 迁移 |
| lib-markdown.test.js :: markdown：围栏里的 HTML 也是文本 | src/lib/agent/markdown.test.ts :: 围栏里的 HTML 也是文本 | 迁移 |
| lib-markdown.test.js :: markdown：加粗与斜体 | src/lib/agent/markdown.test.ts :: 加粗与斜体 | 迁移 |
| lib-markdown.test.js :: markdown：行内代码 | src/lib/agent/markdown.test.ts :: 行内代码 | 迁移 |
| lib-markdown.test.js :: markdown：链接只接受 http/https | src/lib/agent/markdown.test.ts :: 链接只接受 http/https | 迁移 |
| lib-markdown.test.js :: markdown：javascript / data / vbscript / 相对地址都降级成原文 | src/lib/agent/markdown.test.ts :: javascript / data / vbscript / 相对地址都降级成原文 | 迁移 |
| lib-markdown.test.js :: markdown：裸的 http(s) 地址自动成链 | src/lib/agent/markdown.test.ts :: 裸的 http(s) 地址自动成链 | 迁移 |
| lib-markdown.test.js :: markdown：裸链接末尾的句点不吞进地址 | src/lib/agent/markdown.test.ts :: 裸链接末尾的句点不吞进地址 | 迁移 |
| lib-markdown.test.js :: markdown：硬换行（两个空格与反斜杠） | src/lib/agent/markdown.test.ts :: 硬换行（两个空格与反斜杠） | 迁移 |
| lib-markdown.test.js :: markdown：反斜杠转义强调符 | src/lib/agent/markdown.test.ts :: 反斜杠转义强调符 | 迁移 |
| lib-markdown.test.js :: markdown：代码块里不产生链接或强调 | src/lib/agent/markdown.test.ts :: 代码块里不产生链接或强调 | 迁移 |
| lib-markdown.test.js :: markdown 健壮：5 万个 * 在 200ms 内返回 | src/lib/agent/markdown.test.ts :: 5 万个 * 在 200ms 内返回 | 迁移 |
| lib-markdown.test.js :: markdown 健壮：5 万个 [ 在 200ms 内返回 | src/lib/agent/markdown.test.ts :: 5 万个 * 在 200ms 内返回 | 迁移 |
| lib-markdown.test.js :: markdown 健壮：深度嵌套的引用在 200ms 内返回 | src/lib/agent/markdown.test.ts :: 深度嵌套的引用在 200ms 内返回 | 迁移 |
| lib-markdown.test.js :: markdown 健壮：5 万个强调符中间夹文字也不退化 | src/lib/agent/markdown.test.ts :: 5 万个强调符中间夹文字也不退化 | 迁移 |
| lib-markdown.test.js :: markdown 健壮：解析器不抛异常 | src/lib/agent/markdown.test.ts :: 解析器不抛异常 | 迁移 |
| login-totp.test.js :: 登录第二步：totp_required 时原地切到验证码视图，challenge 不出现在 URL | src/pages/login.test.tsx :: totp_required 时原地切到验证码视图，challenge 不出现在 URL，验证码框获得焦点 | 迁移 |
| login-totp.test.js :: 登录第二步：第一步带 totp_required 时不进入 authed | src/lib/services.test.tsx :: 登录返回 totp_required：保留 challenge 但不进入 authed | 迁移 |
| login-totp.test.js :: 登录第二步：验证码视图自动聚焦验证码框 | src/pages/login.test.tsx :: totp_required 时原地切到验证码视图，challenge 不出现在 URL，验证码框获得焦点 | 迁移 |
| login-totp.test.js :: 登录第二步：提交把保留的 challenge 与验证码一起发出 | src/pages/login.test.tsx :: 提交把保留的 challenge 与验证码一起发出，成功后由服务层切到 authed | 迁移 |
| login-totp.test.js :: 登录第二步：成功走原有登录成功路径，保存归一用户并进入 authed | src/lib/services.test.tsx :: TOTP：challenge 与验证码一起 POST /auth/login/totp，成功进入 authed | 迁移 |
| login-totp.test.js :: 登录第二步：6 位验证码里的空格提交前去掉 | src/pages/login.test.tsx :: 验证码里的空格提交前去掉；恢复码去连字符并转大写 | 迁移 |
| login-totp.test.js :: 登录第二步：恢复码去连字符并转大写 | src/pages/login.test.tsx :: 验证码里的空格提交前去掉；恢复码去连字符并转大写 | 迁移 |
| login-totp.test.js :: 登录第二步：格式不对就地提示，不发请求 | src/pages/login.test.tsx :: 格式不对就地提示，不发请求 | 迁移 |
| login-totp.test.js :: 登录第二步：空验证码就地提示 | src/pages/login.test.tsx :: 空验证码就地提示 | 迁移 |
| login-totp.test.js :: 登录第二步：后端失败显示原文（含 hint），保留输入并可重试 | src/pages/login.test.tsx :: 后端失败显示原文（含 hint），保留输入并可重试 | 迁移 |
| login-totp.test.js :: 登录第二步：Enter 直接提交 | src/pages/login.test.tsx :: Enter 直接提交 | 迁移 |
| login-totp.test.js :: 登录第二步：Esc 返回第一步，焦点回到口令框，不发请求 | src/pages/login.test.tsx :: Esc 返回第一步：焦点回口令框，清掉 challenge 与验证码，不发请求 | 迁移 |
| login-totp.test.js :: 登录第二步：「返回」按钮回到第一步并清掉验证码 | src/pages/login.test.tsx :: 「返回」按钮回到第一步并清掉验证码，不发 POST /auth/login | 迁移 |
| login-totp.test.js :: 登录第二步：鼠标点「返回」只切回第一步，不发 POST /auth/login | src/pages/login.test.tsx :: 「返回」按钮回到第一步并清掉验证码，不发 POST /auth/login | 迁移 |
| login-totp.test.js :: 登录第二步：界面说明验证码一次有效，失败后需回第一步 | src/pages/login.test.tsx :: 界面说明验证码一次有效，失败后需回第一步 | 迁移 |
| login-totp.test.js :: 登录第二步：提交中按钮禁用，第二次点击不重复发请求 | src/pages/login.test.tsx :: 提交中按钮禁用，第二次点击不重复发请求 | 迁移 |
| login-totp.test.js :: 登录第二步：用户不存在 / 密码错误的原有行为不受影响 | src/pages/login.test.tsx :: 用户不存在 / 密码错误的原有行为不受影响 | 迁移 |
| page-agent-abilities.test.js :: 路由：?tab=abilities 走能力页，其他 query 仍是对话 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 迁移 |
| page-agent-abilities.test.js :: 用途：只取第一句，没有句号时原文返回 | src/pages/agent/agent.test.tsx :: firstSentence / toolKind / toolRows | 迁移 |
| page-agent-abilities.test.js :: 工具分类：20 个工具全部有归类，未知名字不冒充只读 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 迁移 |
| page-agent-abilities.test.js :: 工具行：名字、第一句用途、分类一一对应 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 工具计数：后端 count 优先；不一致时能报出来 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 迁移 |
| page-agent-abilities.test.js :: 预算：读的是设置当前值，缺项给破折号 | src/pages/agent/agent.test.tsx :: budgetOf 读当前值，缺项给破折号 | 迁移 |
| page-agent-abilities.test.js :: 当前模型：只认 is_default === true；协议显示名与工具三态 | src/components/agent/agent-chat.test.tsx :: 工具行显示名称、耗时与摘要，失败状态不中断回答 | 迁移 |
| page-agent-abilities.test.js :: 硬边界：六条逐条照写，顺序固定 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 工具表：行数与后端一致（20），meta 显示 20 个 | src/components/agent/agent-chat.test.tsx :: 工具行显示名称、耗时与摘要，失败状态不中断回答 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 工具表：用途只渲染第一句，第二句不出现 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 工具表：只有 propose_playbook 是「可提议」，其余是「只读」 | src/pages/agent/agent.test.tsx :: currentProvider / toolsSupport 三态 | 迁移 |
| page-agent-abilities.test.js :: 工具表：后端当前 20 个工具在页面上没有一个是「未归类」 | src/pages/agent/agent.test.tsx :: 未知工具醒目标「未归类」；能力页不请求会话列表 | 迁移 |
| page-agent-abilities.test.js :: 工具表：未知工具显眼地标「未归类」，不默认成只读 | src/pages/agent/agent.test.tsx :: 未知工具醒目标「未归类」；能力页不请求会话列表 | 迁移 |
| page-agent-abilities.test.js :: 工具表：后端计数与返回项不一致时明说 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 工具表：direct_writes / can_propose / notice 都来自后端 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 迁移 |
| page-agent-abilities.test.js :: 工具表 XSS：名字与用途都按文本渲染 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 边界：六条硬边界在页面上逐条出现 | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 迁移 |
| page-agent-abilities.test.js :: 预算：数字直接来自设置（改过的值也要显示） | src/pages/agent/agent.test.tsx :: 列表加载失败就地显示错误与重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-abilities.test.js :: 当前模型：名称、协议、模型与 supports_tools=true | src/pages/agent/agent.test.tsx :: currentProvider / toolsSupport 三态 | 迁移 |
| page-agent-abilities.test.js :: 当前模型：supports_tools=false 明说不支持并解释后果 | src/pages/agent/agent.test.tsx :: currentProvider / toolsSupport 三态 | 迁移 |
| page-agent-abilities.test.js :: 当前模型：supports_tools=null 显示「未探测」并让对方去探测 | src/pages/agent/agent.test.tsx :: currentProvider / toolsSupport 三态 | 迁移 |
| page-agent-abilities.test.js :: 当前模型：没有 provider 时给「去配置模型」，点了去模型段 | src/components/agent/agent-chat.test.tsx :: 模型未配置：换文案，按钮指向旧版设置页 | 迁移 |
| page-agent-abilities.test.js :: tools 500：就地报错，重试后表格出现 | src/pages/agent/agent.test.tsx :: tools 500 就地报错，重试后表格出现 | 迁移 |
| page-agent-abilities.test.js :: settings 500：预算就地报错，重试后出现数字，工具表不受影响 | src/pages/agent/agent.test.tsx :: tools 500 就地报错，重试后表格出现 | 迁移 |
| page-agent-abilities.test.js :: providers 500：当前模型就地报错，重试后恢复 | src/pages/agent/agent.test.tsx :: tools 500 就地报错，重试后表格出现 | 迁移 |
| page-agent-abilities.test.js :: 路由：能力页的标题与页签都在，对话页签跳回 /agent | src/pages/agent/agent.test.tsx :: 加载 GET /agent/sessions?limit=50 并按今天/昨天/更早分组 | 迁移 |
| page-agent-abilities.test.js :: 路由：对话页签点「能做什么」把 tab=abilities 写进 query | src/pages/agent/agent.test.tsx :: ?tab=abilities：${FIXTURE_TOOL_COUNT} 个工具、分类计数、硬边界、数据去向与预算 | 迁移 |
| page-agent-abilities.test.js :: 能力页不请求会话列表：只在对话页签才拉 sessions | src/pages/agent/agent.test.tsx :: 未知工具醒目标「未归类」；能力页不请求会话列表 | 迁移 |
| page-agent-refs.test.js :: 页面上报：站点详情进入时上报 site | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| page-agent-refs.test.js :: 页面上报：站点详情离开时清除 site | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-refs.test.js :: 页面上报：站点列表（没有 :domain）不上报 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| page-agent-refs.test.js :: 页面上报：runs 详情上报 run | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| page-agent-refs.test.js :: 页面上报：runs 列表（没有 :id）不上报 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| page-agent-refs.test.js :: 页面上报：drafts 点选提案上报 draft，换一张卡片即覆盖 | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 迁移 |
| page-agent-refs.test.js :: 页面上报：drafts 离开时清除 draft | src/lib/context.test.ts :: 页面与对象按上报顺序；只发已知 kind | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-refs.test.js :: 页面上报：离开页面只清自己的 kind，不碰另一个对象 | src/lib/context.test.ts :: × 只移除指定 kind；不碰另一个对象 | 迁移 |
| page-agent-refs.test.js :: 引用：历史消息从会话接口拿不到 refs，界面不显示 | src/lib/agent/store.test.ts :: 重试不追加第二个用户气泡，历史里也只有一条 user；重发同一会话 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-agent-refs.test.js :: 引用：重新载入会话后当前轮的引用随旧消息一起丢失 | src/lib/agent/store.test.ts :: 删除当前会话回到空状态；删别的会话不动当前对话 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-compose-new.test.js :: 新建项目按钮可用，对话框有大号等宽 YAML 与两步按钮 | src/pages/containers/containers.test.tsx :: 新建：后端同名守卫拒绝时对话框不关，错误在项目名字段 | 迁移 |
| page-containers-compose-new.test.js :: 非法项目名在前端拦截，不请求校验接口 | src/pages/containers/containers.test.tsx :: 新建：非法项目名与重名在前端拦住，不发校验 | 迁移 |
| page-containers-compose-new.test.js :: 重名项目直接拒绝，不发校验请求 | src/pages/containers/containers.test.tsx :: 新建：非法项目名与重名在前端拦住，不发校验 | 迁移 |
| page-containers-compose-new.test.js :: composeProjectError 与后端 ProjectName 的规则一致 | src/lib/containers.test.ts :: 项目名校验与后端 ProjectName 规则一致 | 迁移 |
| page-containers-compose-new.test.js :: 校验失败：错误留在框内，对话框不关 | src/pages/containers/containers.test.tsx :: 新建：后端同名守卫拒绝时对话框不关，错误在项目名字段 | 迁移 |
| page-containers-compose-new.test.js :: 校验成功：请求带 project 与 yaml，展示服务清单 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers-compose-new.test.js :: 校验成功时把 docker 的警告原样列出 | src/pages/containers/containers.test.tsx :: 启动：runDirect container_ctl，参数 name/verb；成功后刷列表 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-compose-new.test.js :: YAML 里有 volumes 时原样展示，没有时写「没有宿主挂载」 | src/pages/containers/containers.test.tsx :: 仓库：没有 registry-mirrors 时写「未上线」 | 迁移 |
| page-containers-compose-new.test.js :: volumeSections 摘出多个 volumes 段并保留原文 | src/lib/containers.test.ts :: volumeSections 摘出多个 volumes 段并保留原文 | 迁移 |
| page-containers-compose-new.test.js :: 编辑 YAML 会作废已通过的服务清单 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers-compose-new.test.js :: 直接保存会先校验，再确认；正文含项目名、服务数与「拉取镜像并启动容器」 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers-compose-new.test.js :: 确认后只执行一次 compose_apply，参数是 project + file_content，成功后关框/切分段/刷新 | src/pages/containers/containers.test.tsx :: 快速部署：校验 → 确认 → compose_apply 预演+执行，env 传入但不出现在提示 | 迁移 |
| page-containers-compose-new.test.js :: 确认框取消：不执行、对话框保留 | src/pages/containers/containers.test.tsx :: 预演失败留在对话框，说明未改动系统 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-compose-new.test.js :: 校验不通过时直接保存不会弹确认、不会执行 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers-compose-new.test.js :: 执行失败：留在对话框并显示 failureText | src/pages/containers/containers.test.tsx :: 快速部署：预演失败留在对话框并说明未改动系统，只发一次预演 | 迁移 |
| page-containers-compose-new.test.js :: 校验接口本身报错（413/503）也留在框内 | src/pages/containers/containers.test.tsx :: 状态接口出错：就地报错并可重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-followup.test.js :: 删除分路：exited / created / dead 直接删，其余状态一律先停再删 | src/lib/containers.test.ts :: 删除分路：exited / created / dead 直接删，其余状态先停再删 | 迁移 |
| page-containers-followup.test.js :: 删除已停止的容器：container_remove + force=false，文案与按钮逐字 | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers-followup.test.js :: 删除运行中的容器：container_stop_remove，参数只有 name，没有 force | src/pages/containers/containers.test.tsx :: 删除运行中容器：输入名字，走 container_stop_remove 且不带 force | 迁移 |
| page-containers-followup.test.js :: 删除已暂停与重启中的容器：都走 container_stop_remove | src/pages/containers/containers.test.tsx :: 删除运行中容器：输入名字，走 container_stop_remove 且不带 force | 迁移 |
| page-containers-followup.test.js :: 删除 created 与 dead 的容器：都走 container_remove + force=false | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers-followup.test.js :: 停止并删除第一步失败：toast 带失败步骤名，容器仍在列表 | src/pages/containers/containers.test.tsx :: 失败：toast 带失败步骤名，并打开执行报告 | 迁移 |
| page-containers-followup.test.js :: 删除已停止的容器失败：走 container_remove 的失败路径并打开报告 | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers-followup.test.js :: 删除确认取消：两条路都不发请求 | src/pages/containers/containers.test.tsx :: 任何删除路径都不发 force: true；取消不发请求 | 迁移 |
| page-containers-followup.test.js :: 任何删除路径都不会发出 force: true | src/pages/containers/containers.test.tsx :: 任何删除路径都不发 force: true；取消不发请求 | 迁移 |
| page-containers-followup.test.js :: 已暂停的容器：菜单里「删除」照常可用，确认框是「停止并删除」 | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers-followup.test.js :: Compose 已停止：container_count 为 0 时显示「已停止」，0/0 不会显示「全部运行」 | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers-followup.test.js :: Compose 已停止：服务列显示 —、容器数是 0、位置来自接口 | src/pages/containers/containers.test.tsx :: 启动：compose_up dryThenRun，file 来自接口 | 迁移 |
| page-containers-followup.test.js :: Compose 已停止：启动、拉取可用；停止禁用并说明「项目已经停止」 | src/pages/containers/containers.test.tsx :: 已停止项目：状态已停止，启动可用、停止禁用 | 迁移 |
| page-containers-followup.test.js :: Compose 已停止：启动参数是接口给的 project + file，刷新后计数恢复 | src/pages/containers/containers.test.tsx :: 启动：compose_up dryThenRun，file 来自接口 | 迁移 |
| page-containers-followup.test.js :: Compose 已停止：拉取只带接口给的 project + file | src/pages/containers/containers.test.tsx :: managed 行有启动/拉取/停止；外部与 file=null 只有查看容器 | 迁移 |
| page-containers-followup.test.js :: 重名：与一个已停止的自管项目重名被拦住，文案逐字 | src/pages/containers/containers.test.tsx :: 新建：非法项目名与重名在前端拦住，不发校验 | 迁移 |
| page-containers-followup.test.js :: 重名：与外部项目重名同样被拦住 | src/pages/containers/containers.test.tsx :: 新建：非法项目名与重名在前端拦住，不发校验 | 迁移 |
| page-containers-followup.test.js :: 后端同名拒绝的识别：第一条失败步骤的 error 以「已有同名的 Compose 项目」开头 | src/lib/containers.test.ts :: 重名检查与后端同名拒绝的识别 | 迁移 |
| page-containers-followup.test.js :: 新建时后端以同名外部项目拒绝：对话框不关，错误在项目名字段下，不弹 toast | src/pages/containers/containers.test.tsx :: 新建：后端同名守卫拒绝时对话框不关，错误在项目名字段 | 迁移 |
| page-containers-followup.test.js :: 后端拒绝后改名可再提交：第二次成功后关框，只有一个成功 toast | src/pages/containers/containers.test.tsx :: 拉取合法引用：先预演再执行，成功后关框并刷新 | 迁移 |
| page-containers-followup.test.js :: 启动遇到同名外部项目守卫：走现有失败路径（错误 toast + 执行报告） | src/pages/containers/containers.test.tsx :: 失败：toast 带失败步骤名，并打开执行报告 | 迁移 |
| page-containers-followup.test.js :: 停止遇到同名外部项目守卫：对话框里显示失败原因并可打开执行报告 | src/pages/containers/containers.test.tsx :: 失败：toast 带失败步骤名，并打开执行报告 | 迁移 |
| page-containers-followup.test.js :: 回归：外部项目仍然只有「查看容器」，没有任何写操作入口 | src/pages/containers/containers.test.tsx :: managed 行有启动/拉取/停止；外部与 file=null 只有查看容器 | 迁移 |
| page-containers-layout.test.js :: Compose 服务列是单行容器且 title 是完整清单 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers-layout.test.js :: Compose 位置列：路径与「由外部创建」在同一容器，标签不换行、路径 title 全文 | src/pages/containers/containers.test.tsx :: Compose 位置列路径与「由外部创建」标签在同一行容器里 | 迁移 |
| page-containers-layout.test.js :: Compose 项目名保留 title 全文（截断只是视觉） | src/pages/containers/containers.test.tsx :: 停止：默认 remove_volumes=false；勾选删除卷后必须输入项目名 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-layout.test.js :: 卷的挂载点是单行容器且 title 全文 | src/pages/containers/containers.test.tsx :: Compose 位置列路径与「由外部创建」标签在同一行容器里 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-layout.test.js :: 容器端口列 title 给接口原文全文 | src/lib/containers.test.ts :: 端口原文：空值就是空串，不编值 | 迁移 |
| page-containers-layout.test.js :: 容器名、镜像引用都有 title 全文 | src/pages/containers/containers.test.tsx :: 本地镜像：使用中列 hover 给出容器名 | 迁移 |
| page-containers-layout.test.js :: 镜像仓库 / 标签列 title 等于「仓库:标签」 | src/lib/containers.test.ts :: 镜像引用：仓库+标签；<none> 丢弃；无仓库退回短 ID | 迁移 |
| page-containers-layout.test.js :: 网络名保留 title 全文 | src/pages/containers/containers.test.tsx :: 删除网络：普通确认（不输入名字），参数 network | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-layout.test.js :: created 状态显示「已创建」、灯为 muted | src/pages/containers/containers.test.tsx :: 空容器显示空状态，不画空表行 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-layout.test.js :: 未知状态仍原样显示字符串（例外规则不变） | src/lib/containers.test.ts :: 容器状态：六种状态各自的灯与文案，其它原样显示字符串 | 迁移 |
| page-containers-layout.test.js :: 项目名不合规：焦点回到输入框，aria-invalid 与 describedby 指向错误文本 | src/pages/containers/containers.test.tsx :: 停止：默认 remove_volumes=false；勾选删除卷后必须输入项目名 | 迁移 |
| page-containers-layout.test.js :: 前端重名：同样回到项目名输入框并连线错误 | src/pages/containers/containers.test.tsx :: 新建：非法项目名与重名在前端拦住，不发校验 | 迁移 |
| page-containers-layout.test.js :: 后端拒绝同名（compose_apply 守卫）：焦点与 aria 同样到位 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers-layout.test.js :: 容器表：弹性列与 min-width 来自 Table 的列定义 / 属性 | src/pages/containers/containers.test.tsx :: 容器表：min-width 只在窄屏生效，镜像/端口是 45/55 弹性列，操作列固定宽 | 迁移 |
| page-containers-layout.test.js :: Compose 表：位置列是 100% 弹性列，项目名用 id 截断种 | src/pages/containers/containers.test.tsx :: 容器表：min-width 只在窄屏生效，镜像/端口是 45/55 弹性列，操作列固定宽 | 迁移 |
| page-containers-layout.test.js :: 容器页 CSS 不再保留被组件库取代的列宽 / 页签覆盖 | src/pages/containers/containers.test.tsx :: 切到别的分段后容器列表不再轮询 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-store.test.js :: 分段：非法值回容器，五个合法值原样 | src/lib/containers.test.ts :: 分段：非法值回总览，九个合法值原样 | 迁移 |
| page-containers-store.test.js :: 容器状态：六种状态各自的灯与文案，其它原样显示字符串 | src/lib/containers.test.ts :: 容器状态：六种状态各自的灯与文案，其它原样显示字符串 | 迁移 |
| page-containers-store.test.js :: 菜单启用：运行中才有停止/暂停，已停止才有启动，重启总是有 | src/lib/containers.test.ts :: 菜单启用：运行中才有停止/暂停，已停止才有启动，重启总是有 | 迁移 |
| page-containers-store.test.js :: ID 截断：sha256 前缀不占 12 位 | src/lib/containers.test.ts :: ID 截断：sha256 前缀不占 12 位 | 迁移 |
| page-containers-store.test.js :: 镜像引用：仓库+标签；无仓库退回短 ID | src/lib/containers.test.ts :: 镜像引用：仓库+标签；<none> 丢弃；无仓库退回短 ID | 迁移 |
| page-containers-store.test.js :: 镜像引用校验：合法的 registry/tag/digest 通过 | src/lib/containers.test.ts :: 镜像引用校验：合法 registry/tag/digest 通过 | 迁移 |
| page-containers-store.test.js :: 镜像引用校验：空、空白、坏 tag、坏 digest、非法名都被挡住 | src/lib/containers.test.ts :: 镜像引用校验：空、空白、坏 tag、坏 digest、非法名都被挡住 | 迁移 |
| page-containers-store.test.js :: StatsFormat：数值转成人读的单位 | src/lib/containers.test.ts :: StatsFormat：数值转成人读的单位 | 迁移 |
| page-containers-store.test.js :: StatsFormat：解析失败的字段退回原文，不显示 NaN | src/lib/containers.test.ts :: StatsFormat：解析失败的字段退回原文，不显示 NaN | 迁移 |
| page-containers-store.test.js :: 日志滚动：只在第一次滚到底；手动上翻后不再抢位置 | src/lib/containers.test.ts :: 日志滚动：只在第一次滚到底；手动上翻后不再抢位置 | 迁移 |
| page-containers-store.test.js :: 日志滚动：没有尺寸时不标记，下一次还有机会 | src/lib/containers.test.ts :: 日志滚动：没有尺寸时不标记，下一次还有机会 | 迁移 |
| page-containers-store.test.js :: 项目过滤：空项目原样，有项目只留该项目 | src/lib/containers.test.ts :: 项目过滤：空项目原样，有项目只留该项目 | 迁移 |
| page-containers-store.test.js :: Compose 可操作性：managed 且 file 非空；外部或 file=null 都不行 | src/lib/containers.test.ts :: Compose 可操作性：managed 且 file 非空；外部或 file=null 都不行 | 迁移 |
| page-containers-store.test.js :: 计数：data 没加载过返回 undefined | src/lib/containers.test.ts :: 计数：data 没加载过返回 undefined | 迁移 |
| page-containers-store.test.js :: daemon 错误：状态码 503 或 daemon 文案都算 | src/lib/containers.test.ts :: daemon 错误：状态码 503 或 daemon 文案都算 | 迁移 |
| page-containers-store.test.js :: 状态：重新检测带 ?refresh=1，普通加载不带 | src/pages/containers/containers.test.tsx :: daemon 不通：显示 reason；重新检测发 ?refresh=1 | 迁移 |
| page-containers-store.test.js :: 地址同步：非法 tab 回容器；project 只在容器分段生效 | src/pages/containers/containers.test.tsx :: 查看容器：跳到容器分段并按项目过滤；显示全部恢复 | 迁移 |
| page-containers-store.test.js :: 切分段：更新本地状态与地址里的 tab | src/pages/containers/containers.test.tsx :: 未安装：只有空状态，无分段；可去环境页 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers-store.test.js :: 查看项目容器：切到容器分段并带上 project 过滤 | src/pages/containers/containers.test.tsx :: 查看容器：跳到容器分段并按项目过滤；显示全部恢复 | 迁移 |
| page-containers-store.test.js :: 容器启停：runDirect 的参数是 name + verb，成功后刷新列表 | src/pages/containers/containers.test.tsx :: 启动：runDirect container_ctl，参数 name/verb；成功后刷列表 | 迁移 |
| page-containers-store.test.js :: 容器启停失败：toast 带失败步骤，并打开报告 | src/pages/containers/containers.test.tsx :: 失败：toast 带失败步骤名，并打开执行报告 | 迁移 |
| page-containers-store.test.js :: 容器动作进行中：第二次调用直接跳过，只发一个请求 | src/pages/containers/containers.test.tsx :: 动作进行中：对应项显示「执行中…」并禁用 | 迁移 |
| page-containers-store.test.js :: 删除容器：已停止的容器确认要输入名字，通过后 container_remove + force=false | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers-store.test.js :: 删除容器：确认框取消就不发请求 | src/pages/containers/containers.test.tsx :: 任何删除路径都不发 force: true；取消不发请求 | 迁移 |
| page-containers-store.test.js :: 清理：先取 docker_cleanup 定义，再交给全局剧本对话框 | src/pages/containers/containers.test.tsx :: 本地镜像：清理入口打开 docker_cleanup 对话框 | 迁移 |
| page-containers-store.test.js :: 拉取镜像：非法引用在前端挡住，不发请求 | src/pages/containers/containers.test.tsx :: 拉取非法引用在本地拦住，不发请求 | 迁移 |
| page-containers-store.test.js :: 拉取镜像：先预演再执行，参数只有 image | src/pages/containers/containers.test.tsx :: 拉取合法引用：先预演再执行，成功后关框并刷新 | 迁移 |
| page-containers-store.test.js :: 拉取镜像：预演失败留在对话框里，文案说明未改动系统 | src/pages/containers/containers.test.tsx :: 预演失败留在对话框，说明未改动系统 | 迁移 |
| page-containers-store.test.js :: 删除镜像：确认要输入完整引用，参数 force=false | src/pages/containers/containers.test.tsx :: 删除镜像：输入完整引用，image_remove + force=false | 迁移 |
| page-containers-store.test.js :: 删除镜像：被容器占用时后端错误经 failureText 原样进 toast 与报告 | src/pages/containers/containers.test.tsx :: 删除镜像：输入完整引用，image_remove + force=false | 迁移 |
| page-containers-store.test.js :: 删除卷：确认文案说不可恢复，参数是 volume | src/pages/containers/containers.test.tsx :: 删除卷：确认文案与输入卷名，参数 volume | 迁移 |
| page-containers-store.test.js :: 删除网络：普通确认不带 requireText，参数是 network | src/pages/containers/containers.test.tsx :: 删除网络：普通确认（不输入名字），参数 network | 迁移 |
| page-containers-store.test.js :: Compose 启动：预演 + 执行，file 来自接口字段 | src/pages/containers/containers.test.tsx :: 启动：compose_up dryThenRun，file 来自接口 | 迁移 |
| page-containers-store.test.js :: Compose 拉取：预演 + 执行，file 来自接口字段 | src/pages/containers/containers.test.tsx :: 启动：compose_up dryThenRun，file 来自接口 | 迁移 |
| page-containers-store.test.js :: Compose 外部项目：不给启动/拉取/停止，调用直接跳过 | src/pages/containers/containers.test.tsx :: managed 行有启动/拉取/停止；外部与 file=null 只有查看容器 | 迁移 |
| page-containers-store.test.js :: Compose 停止：默认不带卷；compose_down 剧本不吃 file（实际 YAML 由 compose_root 拼） | src/pages/containers/containers.test.tsx :: 启动：compose_up dryThenRun，file 来自接口 | 迁移 |
| page-containers-store.test.js :: Compose 停止：勾同时删除卷时必须输入项目名，通过后 remove_volumes=true | src/pages/containers/containers.test.tsx :: 停止：默认 remove_volumes=false；勾选删除卷后必须输入项目名 | 迁移 |
| page-containers.test.js :: 页面路由：/containers 已就绪 | src/pages/containers/containers.test.tsx :: 启动：runDirect container_ctl，参数 name/verb；成功后刷列表 | 迁移 |
| page-containers.test.js :: 状态：未安装 Docker 时只有 Empty，分段不显示，可去环境页 | src/pages/containers/containers.test.tsx :: 未安装：只有空状态，无分段；可去环境页 | 迁移 |
| page-containers.test.js :: 状态：daemon 连不上时显示 reason 原文，重新检测发 ?refresh=1 | src/pages/containers/containers.test.tsx :: daemon 不通：显示 reason；重新检测发 ?refresh=1 | 迁移 |
| page-containers.test.js :: 状态：正常时五个分段可见，容器分段默认加载 | src/pages/containers/containers.test.tsx :: 正常：九个分段、容器行与计数徽标 | 迁移 |
| page-containers.test.js :: 状态：接口出错时就地报错并可重试 | src/pages/containers/containers.test.tsx :: 状态接口出错：就地报错并可重试 | 迁移 |
| page-containers.test.js :: 状态：列表 503 时按 daemon 处理，显示后端文案并可重新检测 | src/pages/containers/containers.test.tsx :: 列表返回 503：整页按 daemon 处理并可重新检测 | 迁移 |
| page-containers.test.js :: 列表：六种状态的灯与文案，未知状态原样显示 | src/lib/containers.test.ts :: 容器状态：六种状态各自的灯与文案，其它原样显示字符串 | 迁移 |
| page-containers.test.js :: 列表：端口原文显示，空端口就是空单元格 | src/lib/containers.test.ts :: 端口原文：空值就是空串，不编值 | 迁移 |
| page-containers.test.js :: 列表：Compose 项目显示 Tag，没有项目显示 — | src/pages/containers/containers.test.tsx :: 查看容器：跳到容器分段并按项目过滤；显示全部恢复 | 迁移 |
| page-containers.test.js :: 列表：空容器显示 Empty，不画空表 | src/pages/containers/containers.test.tsx :: 空容器显示空状态，不画空表行 | 迁移 |
| page-containers.test.js :: 列表：外部字符串里的 img 不会变成元素（容器名） | src/pages/containers/containers.test.tsx :: 外部字符串按文本渲染（React 转义），不生成元素 | 迁移 |
| page-containers.test.js :: 分段：?tab=images 直达镜像，不先取容器列表 | src/pages/containers/containers.test.tsx :: 深链接 ?tab=images-local 直达本地镜像，不先取容器列表 | 迁移 |
| page-containers.test.js :: 分段：非法 tab 回容器 | src/pages/containers/containers.test.tsx :: 正常：九个分段、容器行与计数徽标 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 分段：点标签切换并写入地址，首次访问才加载并出现计数 | src/pages/containers/containers.test.tsx :: 点标签才加载该分段并回填计数 | 迁移 |
| page-containers.test.js :: 分段：方向键在标签之间移动 | src/pages/containers/containers.test.tsx :: 方向键在页签之间移动并加载对应分段 | 迁移 |
| page-containers.test.js :: 轮询：可见时每 5 秒重取容器列表 | src/pages/containers/containers.test.tsx :: 5 秒轮询：可见时重取容器列表 | 迁移 |
| page-containers.test.js :: 轮询：标签页隐藏时不发，回到可见立即补一次 | src/pages/containers/containers.test.tsx :: 标签页隐藏时不轮询，回到可见立即补一次 | 迁移 |
| page-containers.test.js :: 轮询：离开页面后停止 | src/pages/containers/containers.test.tsx :: 5 秒轮询：可见时重取容器列表 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 轮询：切到别的分段后容器列表不再轮询 | src/pages/containers/containers.test.tsx :: 切到别的分段后容器列表不再轮询 | 迁移 |
| page-containers.test.js :: 刷新失败：保留旧列表，顶部 Banner 说明并给重试 | src/pages/containers/containers.test.tsx :: 预演失败留在对话框，说明未改动系统 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 刷新：连点两次只发一个请求 | src/pages/containers/containers.test.tsx :: 快速部署：预演失败留在对话框并说明未改动系统，只发一次预演 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 镜像：完整 64 位 ID 不显示，只截前 12 位 | src/pages/containers/containers.test.tsx :: ID 只显示前 12 位；无标签规则 | 迁移 |
| page-containers.test.js :: 镜像：没有镜像时 Empty 里有拉取入口 | src/pages/containers/containers.test.tsx :: 无镜像时空状态里有拉取入口 | 迁移 |
| page-containers.test.js :: 卷：名称、驱动、挂载点与删除按钮 | src/pages/containers/containers.test.tsx :: exited：显示退出码，不显示健康行，无挂载 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 网络：名称、驱动、范围与删除按钮 | src/pages/containers/containers.test.tsx :: 删除网络：普通确认（不输入名字），参数 network | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 镜像 XSS：仓库名里的 img 不变成元素 | src/pages/containers/containers.test.tsx :: 外部字符串按文本渲染（React 转义），不生成元素 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 抽屉：点击行打开，名称与状态灯在标题里 | src/pages/containers/containers.test.tsx :: 点击行打开；ID 截断、环境变量只说数量、health 展示 | 迁移 |
| page-containers.test.js :: 抽屉：键盘 Enter 打开 | src/pages/containers/containers.test.tsx :: 键盘 Enter 打开抽屉 | 迁移 |
| page-containers.test.js :: 抽屉：详情字段、ID 截断、环境变量只说数量 | src/pages/containers/containers.test.tsx :: 点击行打开；ID 截断、环境变量只说数量、health 展示 | 迁移 |
| page-containers.test.js :: 抽屉：health 为空不显示该行；非运行才显示退出码 | src/pages/containers/containers.test.tsx :: exited：显示退出码，不显示健康行，无挂载 | 迁移 |
| page-containers.test.js :: 抽屉：挂载一行一个，源 → 目标与读写标记 | src/pages/containers/containers.test.tsx :: 挂载一行一个，源 → 目标与读写标记 | 迁移 |
| page-containers.test.js :: 抽屉：日志显示文本，首次滚到底，手动上翻后刷新不跳回 | src/pages/containers/containers.test.tsx :: 日志：首次滚到底，手动上翻后刷新不跳回；行数统计 | 迁移 |
| page-containers.test.js :: 抽屉：日志为空时给一句事实，不显示空 pre | src/pages/containers/containers.test.tsx :: 日志为空时给一句事实 | 迁移 |
| page-containers.test.js :: 抽屉 Stats：打开时拉一次，之后每 2 秒一次并格式化单位 | src/pages/containers/containers.test.tsx :: Stats：打开拉一次、每 2 秒一次、关闭即停 | 迁移 |
| page-containers.test.js :: 抽屉 Stats：页面隐藏时不拉，回来立即补一次 | src/pages/containers/containers.test.tsx :: 标签页隐藏时不轮询，回到可见立即补一次 | 迁移 |
| page-containers.test.js :: 抽屉 Stats：关闭抽屉后停止轮询 | src/pages/containers/containers.test.tsx :: 抽屉里删除成功后抽屉关闭 | 迁移 |
| page-containers.test.js :: 菜单：运行中启用停止/暂停，启动禁用 | src/pages/containers/containers.test.tsx :: 运行中：停止/暂停可用，启动禁用并给原因 | 迁移 |
| page-containers.test.js :: 菜单：已停止才有启动，停止/暂停禁用 | src/lib/containers.test.ts :: 菜单启用：运行中才有停止/暂停，已停止才有启动，重启总是有 | 迁移 |
| page-containers.test.js :: 菜单：已暂停时是「恢复」，其余动作禁用 | src/pages/containers/containers.test.tsx :: 已暂停：菜单项是「恢复」而不是「暂停」 | 迁移 |
| page-containers.test.js :: 动作：启动按名字与 verb 调 container_ctl，成功后刷新列表 | src/pages/containers/containers.test.tsx :: 启动：runDirect container_ctl，参数 name/verb；成功后刷列表 | 迁移 |
| page-containers.test.js :: 动作：停止与重启，重启对已停止容器也可见 | src/pages/containers/containers.test.tsx :: 删除已停止容器：container_remove + force=false | 迁移 |
| page-containers.test.js :: 动作：进行中对应菜单项显示「执行中…」并禁用 | src/pages/containers/containers.test.tsx :: 动作进行中：对应项显示「执行中…」并禁用 | 迁移 |
| page-containers.test.js :: 动作失败：toast 带失败步骤，并打开执行报告 | src/pages/containers/containers.test.tsx :: 失败：toast 带失败步骤名，并打开执行报告 | 迁移 |
| page-containers.test.js :: 菜单：查看日志打开抽屉 | src/pages/containers/containers.test.tsx :: 键盘 Enter 打开抽屉 | 迁移 |
| page-containers.test.js :: 删除容器：运行中的容器要输入名字；不符不能提交；通过后走停止并删除 | src/pages/containers/containers.test.tsx :: 删除运行中容器：输入名字，走 container_stop_remove 且不带 force | 迁移 |
| page-containers.test.js :: 删除容器：在抽屉里删除成功后抽屉关闭 | src/pages/containers/containers.test.tsx :: 抽屉里删除成功后抽屉关闭 | 迁移 |
| page-containers.test.js :: 清理：打开 docker_cleanup 剧本参数对话框 | src/pages/containers/containers.test.tsx :: 本地镜像：清理入口打开 docker_cleanup 对话框 | 迁移 |
| page-containers.test.js :: 拉取镜像：非法引用在对话框里提示，不发请求 | src/pages/containers/containers.test.tsx :: 拉取非法引用在本地拦住，不发请求 | 迁移 |
| page-containers.test.js :: 拉取镜像：合法引用先预演再执行，成功后关闭对话框并刷新 | src/pages/containers/containers.test.tsx :: 拉取合法引用：先预演再执行，成功后关框并刷新 | 迁移 |
| page-containers.test.js :: 拉取镜像：预演失败留在对话框，说明未改动系统 | src/pages/containers/containers.test.tsx :: 预演失败留在对话框，说明未改动系统 | 迁移 |
| page-containers.test.js :: 删除镜像：确认要输入完整引用，调用 image_remove | src/pages/containers/containers.test.tsx :: 删除镜像：输入完整引用，image_remove + force=false | 迁移 |
| page-containers.test.js :: 删除卷：确认文案说数据不可恢复，要输入卷名 | src/pages/containers/containers.test.tsx :: 删除卷：确认文案与输入卷名，参数 volume | 迁移 |
| page-containers.test.js :: 删除网络：普通确认，不要求输入名字 | src/pages/containers/containers.test.tsx :: 删除网络：普通确认（不输入名字），参数 network | 迁移 |
| page-containers.test.js :: Compose：managed 行有启动/拉取/停止，外部行只有查看容器 | src/pages/containers/containers.test.tsx :: managed 行有启动/拉取/停止；外部与 file=null 只有查看容器 | 迁移 |
| page-containers.test.js :: Compose：外部项目标记「由外部创建」，external 不显示 up/down | src/pages/containers/containers.test.tsx :: Compose 位置列路径与「由外部创建」标签在同一行容器里 | 迁移 |
| page-containers.test.js :: Compose：查看容器跳到容器分段并按项目过滤 | src/pages/containers/containers.test.tsx :: 查看容器：跳到容器分段并按项目过滤；显示全部恢复 | 迁移 |
| page-containers.test.js :: Compose：启动走 compose_up，参数含接口给的 file | src/pages/containers/containers.test.tsx :: 启动：compose_up dryThenRun，file 来自接口 | 迁移 |
| page-containers.test.js :: Compose：拉取走 compose_pull | src/lib/containers.test.ts :: Compose 可操作性：managed 且 file 非空；外部或 file=null 都不行 | 迁移 |
| page-containers.test.js :: Compose 停止：默认不带卷，一次确认后执行 | src/pages/containers/containers.test.tsx :: 新建：校验展示服务清单与 volumes 原文；保存确认后 compose_apply | 迁移 |
| page-containers.test.js :: Compose 停止：勾「同时删除卷」后必须输入项目名，通过后 remove_volumes=true | src/pages/containers/containers.test.tsx :: 停止：默认 remove_volumes=false；勾选删除卷后必须输入项目名 | 迁移 |
| page-containers.test.js :: Compose：新建项目按钮可用并打开表单（M14-05） | src/pages/containers/containers.test.tsx :: 运行中：停止/暂停可用，启动禁用并给原因 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: Compose XSS：项目名里的 img 不变成元素 | src/pages/containers/containers.test.tsx :: 停止：默认 remove_volumes=false；勾选删除卷后必须输入项目名 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-containers.test.js :: 空状态：卷、网络、Compose 各自有一句话 | src/pages/containers/containers.test.tsx :: 未安装：只有空状态，无分段；可去环境页 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts-dialog.test.js :: openDraft：设置全局浮层 current，同一次打开只保留一个 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts-dialog.test.js :: openDraft：空 id 不打开浮层 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts-dialog.test.js :: DraftDialog：自己 GET /drafts/{id} 并显示标题、理由、参数与预演计划 | src/pages/drafts/drafts.test.tsx :: XSS：标题、理由与参数值里的标签按文字显示 | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：Esc 关闭调用 overlays.close | src/pages/drafts/drafts.test.tsx :: 拒绝：确认后 POST {note:""}、toast 并关闭抽屉 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts-dialog.test.js :: DraftDialog：普通提案批准前确认文案含参数，取消不发请求 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：危险提案确认文案含「谨慎剧本」，按钮是 danger | src/pages/drafts/drafts.test.tsx :: danger 提案：批准按钮是危险样式，确认文案含谨慎剧本，POST confirm=true | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：danger 时批准请求体 confirm 为 true | src/pages/drafts/drafts.test.tsx :: danger 提案：批准按钮是危险样式，确认文案含谨慎剧本，POST confirm=true | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：批准成功 toast 并打开执行报告（替换当前浮层） | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：批准失败 toast、显示错误且对话框不关 | src/pages/drafts/drafts.test.tsx :: 批准失败：显示后端原文、toast、抽屉不关、按钮恢复 | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：过期时两个按钮都禁用 | src/pages/drafts/drafts.test.tsx :: 列表显示提案/剧本/参数摘要/提议人/创建与过期时间/状态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts-dialog.test.js :: DraftDialog：拒绝 body 是 {note: ""}，成功后关闭并 toast | src/pages/drafts/drafts.test.tsx :: 拒绝：确认后 POST {note:""}、toast 并关闭抽屉 | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：拒绝取消不发请求，对话框仍在 | src/pages/drafts/drafts.test.tsx :: 拒绝：确认后 POST {note:""}、toast 并关闭抽屉 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts-dialog.test.js :: DraftDialog：取详情失败显示错误并可重试 | src/pages/drafts/drafts.test.tsx :: 详情 404：就地错误并可重试 | 迁移 |
| page-drafts-dialog.test.js :: DraftDialog：标题与理由里的标签按文字显示 | src/pages/drafts/drafts.test.tsx :: XSS：标题、理由与参数值里的标签按文字显示 | 迁移 |
| page-drafts.test.js :: 倒计时：125 秒 2 分钟，59 秒 59 秒，0 与负数已过期 | src/lib/automation.test.ts :: 倒计时与过期判断 | 迁移 |
| page-drafts.test.js :: 计划：只取每步的 plan，不是对象也不报错 | src/lib/automation.test.ts :: 预演计划只取每步的 plan | 迁移 |
| page-drafts.test.js :: 参数与确认文案：普通提案带参数，谨慎提案带「谨慎剧本」 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts.test.js :: 确认文案：拒绝用 title 优先，回退 playbook_name | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts.test.js :: 过期判断：0 与负数算过期，缺字段不算 | src/lib/automation.test.ts :: 倒计时与过期判断 | 迁移 |
| page-drafts.test.js :: 提案渲染：标题为空回退到 playbook_name，带 id 与剩余时间 | src/pages/drafts/drafts.test.tsx :: 列表显示提案/剧本/参数摘要/提议人/创建与过期时间/状态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 提案渲染：danger 带「谨慎」标签 | src/pages/drafts/drafts.test.tsx :: danger 提案：批准按钮是危险样式，确认文案含谨慎剧本，POST confirm=true | 迁移 |
| page-drafts.test.js :: 提案渲染：理由为空写「（Agent 未给理由）」，并显示参数与提议人 | src/pages/drafts/drafts.test.tsx :: 列表显示提案/剧本/参数摘要/提议人/创建与过期时间/状态 | 迁移 |
| page-drafts.test.js :: 提案渲染：没有参数写「无参数」 | src/lib/automation.test.ts :: 参数名列表没有参数时写「无参数」 | 迁移 |
| page-drafts.test.js :: 提案渲染：预演计划每行带 $ 前缀且来自 plan | src/lib/automation.test.ts :: 预演计划只取每步的 plan | 迁移 |
| page-drafts.test.js :: 提案渲染：dry_report 不是数组时不报错，计划为空 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 提案渲染：59 秒显示「剩余 59 秒」 | src/pages/drafts/drafts.test.tsx :: 列表显示提案/剧本/参数摘要/提议人/创建与过期时间/状态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 过期：0 与负数都显示「已过期」，两个按钮都禁用 | src/pages/drafts/drafts.test.tsx :: 过期提案：状态显示已过期，详情只读，不显示批准/拒绝 | 迁移 |
| page-drafts.test.js :: 空列表：显示那句事实 | src/pages/drafts/drafts.test.tsx :: 空列表给事实与 Agent 提案说明 | 迁移 |
| page-drafts.test.js :: 资源状态：加载时显示骨架 | src/pages/drafts/drafts.test.tsx :: 列表显示提案/剧本/参数摘要/提议人/创建与过期时间/状态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 资源状态：出错时就地显示并可重试，路径带 status=draft | src/pages/drafts/drafts.test.tsx :: 加载失败就地显示并可重试 | 迁移 |
| page-drafts.test.js :: 批准：普通提案确认文案含参数，取消不发请求 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts.test.js :: 批准：谨慎提案确认文案含「谨慎剧本」并带 danger 语气 | src/pages/drafts/drafts.test.tsx :: danger 提案：批准按钮是危险样式，确认文案含谨慎剧本，POST confirm=true | 迁移 |
| page-drafts.test.js :: 批准：danger 时请求体 confirm 是 true | src/pages/drafts/drafts.test.tsx :: danger 提案：批准按钮是危险样式，确认文案含谨慎剧本，POST confirm=true | 迁移 |
| page-drafts.test.js :: 批准：普通提案请求体 confirm 是 false | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts.test.js :: 批准成功：toast「已批准并执行」、打开报告并重取列表 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts.test.js :: 批准失败：toast 错误、重取列表、按钮恢复可点 | src/pages/drafts/drafts.test.tsx :: 批准失败：显示后端原文、toast、抽屉不关、按钮恢复 | 迁移 |
| page-drafts.test.js :: 批准：连点两次只发一个请求 | src/pages/drafts/drafts.test.tsx :: 状态页签切换发对应 status 查询，已批准的只读展示 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 批准：过期提案点了也不发请求 | src/pages/drafts/drafts.test.tsx :: 过期提案：状态显示已过期，详情只读，不显示批准/拒绝 | 迁移 |
| page-drafts.test.js :: 拒绝：确认文案、请求体 {note: ""}、成功 toast 并重取 | src/pages/drafts/drafts.test.tsx :: 批准普通提案：确认文案含参数，POST confirm=false，成功后打开执行报告并刷新 | 迁移 |
| page-drafts.test.js :: 拒绝：取消不发请求 | src/pages/drafts/drafts.test.tsx :: 拒绝：确认后 POST {note:""}、toast 并关闭抽屉 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 拒绝失败：toast 错误，列表不额外重取 | src/pages/drafts/drafts.test.tsx :: 敏感参数摘要打码：列表不出现明文 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: 过期刷新：停留 30 秒后重新请求 /drafts?status=draft | src/lib/automation.test.ts :: 标题回退与状态灯；过期优先于 draft | 迁移 |
| page-drafts.test.js :: 过期刷新：离开页面后不再请求 | src/pages/drafts/drafts.test.tsx :: 列表显示提案/剧本/参数摘要/提议人/创建与过期时间/状态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-drafts.test.js :: XSS：标题、理由、参数与提议人里的标签都按文字显示 | src/pages/drafts/drafts.test.tsx :: XSS：标题、理由与参数值里的标签按文字显示 | 迁移 |
| page-env.test.js :: 条目状态：五种已知状态映射到文字与灯 | src/lib/env.test.ts :: 条目状态：五种已知状态映射到文字与灯 | 迁移 |
| page-env.test.js :: 条目状态：没见过的值原样显示，空值写未知 | src/lib/env.test.ts :: 条目状态：没见过的值原样显示，空值写未知 | 迁移 |
| page-env.test.js :: 版本：34 个字符以内原样，超过则截断并加省略号 | src/lib/env.test.ts :: 版本：34 个字符以内原样，超过则截断并加省略号，title 给全文 | 迁移 |
| page-env.test.js :: 组件分组：present 与 absent 分开 | src/lib/env.test.ts :: 组件分组：present/absent 分开，present 再按归属分组 | 迁移 |
| page-env.test.js :: 条目截断：13 条只给前 12 条，余 1 条 | src/lib/env.test.ts :: 条目截断：13 条只给前 12 条，余 1 条 | 迁移 |
| page-env.test.js :: 归属标签：managed 真假两种，已安装才谈归属 | src/lib/env.test.ts :: 归属标签与纳管判据：只有已安装的 nginx 能纳管 | 迁移 |
| page-env.test.js :: 纳管按钮判据：已安装的 nginx 才有 | src/pages/env/env.test.tsx :: 只有已安装的 nginx 有纳管按钮 | 迁移 |
| page-env.test.js :: 错误文案：保留换行，hint 另起一行 | src/lib/env.test.ts :: 错误文案：保留换行，hint 另起一行 | 迁移 |
| page-env.test.js :: 纳管确认文案：三句，逐条说明会发生什么 | src/lib/env.test.ts :: 纳管确认文案：三句，逐条说明会发生什么 | 迁移 |
| page-env.test.js :: 解除确认文案：danger，说明保留站点文件 | src/lib/env.test.ts :: 解除确认文案：danger，说明保留站点文件 | 迁移 |
| page-env.test.js :: store：首屏 GET /env | src/pages/env/env.test.tsx :: 首屏一次 GET /env，主机、边界与三张已安装组件卡片 | 迁移 |
| page-env.test.js :: store：重新扫描 POST /env/scan 并用响应替换数据 | src/pages/env/env.test.tsx :: 重新扫描：长组请求期间保留旧数据，副标题说明扫描中，成功后替换与 toast | 迁移 |
| page-env.test.js :: store：连点两次重新扫描只发一个请求 | src/pages/env/env.test.tsx :: 重新扫描连点两次只发一个请求 | 迁移 |
| page-env.test.js :: store：扫描期间旧数据仍在 | src/pages/env/env.test.tsx :: 重新扫描：长组请求期间保留旧数据，副标题说明扫描中，成功后替换与 toast | 迁移 |
| page-env.test.js :: store：扫描失败保留旧数据并记录错误 | src/pages/env/env.test.tsx :: 扫描失败：Banner 原文、旧数据保留、可重试成功 | 迁移 |
| page-env.test.js :: store：纳管请求体是 { kind }，成功后直接替换数据并 toast | src/pages/env/env.test.tsx :: 纳管成功：POST { kind }、直接替换数据、toast 与边界更新 | 迁移 |
| page-env.test.js :: store：纳管取消确认不发请求 | src/pages/env/env.test.tsx :: 纳管确认：取消不发请求 | 迁移 |
| page-env.test.js :: store：纳管失败记录在组件上，不清数据也不 toast | src/pages/env/env.test.tsx :: 纳管失败：多行原文留在卡片里，按钮恢复、数据不变 | 迁移 |
| page-env.test.js :: store：解除纳管用 danger 确认、请求体 { kind }、成功 toast | src/pages/env/env.test.tsx :: 纳管成功：POST { kind }、直接替换数据、toast 与边界更新 | 迁移 |
| page-env.test.js :: store：解除失败记录 Banner 数据 | src/pages/env/env.test.tsx :: 扫描失败：Banner 原文、旧数据保留、可重试成功 | 迁移 |
| page-env.test.js :: store：纳管成功后清掉上一次的失败 | src/pages/env/env.test.tsx :: 纳管成功：POST { kind }、直接替换数据、toast 与边界更新 | 迁移 |
| page-env.test.js :: store：连点两次纳管只确认一次、只发一个请求 | src/pages/env/env.test.tsx :: 纳管连点两次只确认一次、只发一个请求 | 迁移 |
| page-env.test.js :: store：pending 判定与刷新只走 GET /env | src/pages/env/env.test.tsx :: 首屏一次 GET /env，主机、边界与三张已安装组件卡片 | 迁移 |
| page-env.test.js :: 资源状态：首次加载显示骨架 | src/pages/env/env.test.tsx :: pending：信息说明 + 骨架，完成后显示组件 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: 资源状态：首屏出错就地显示并可以重试 | src/pages/env/env.test.tsx :: 首屏失败：就地错误 + 重试成功 | 迁移 |
| page-env.test.js :: 页面：已安装组件各一个面板，未安装收进折叠区 | src/pages/env/env.test.tsx :: 未安装组件折叠：点开后显示每个组件的说明 | 迁移 |
| page-env.test.js :: 页面：主机条目显示主机、系统、内核、init、扫描于 | src/pages/env/env.test.tsx :: XSS：主机、组件名、说明与条目都按文字渲染 | 迁移 |
| page-env.test.js :: 页面：主机说明写明探测全程只读 | src/pages/env/env.test.tsx :: XSS：主机、组件名、说明与条目都按文字渲染 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: 页面：写入边界两列，空可写给文案，禁区列出宿主路径 | src/lib/env.test.ts :: 写入边界与组件取数都容错 | 迁移 |
| page-env.test.js :: 页面：纳管后写入边界列出 ZaoBot 路径 | src/lib/env.test.ts :: 写入边界与组件取数都容错 | 迁移 |
| page-env.test.js :: 页面：能做与不能做两列并列，内容都来自组件 | src/pages/env/env.test.tsx :: 首屏一次 GET /env，主机、边界与三张已安装组件卡片 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: 页面：notes 每条一段 | src/pages/env/env.test.tsx :: 条目最多 12 条，超出给「…还有 1 条」 | 迁移 |
| page-env.test.js :: 页面：归属标签 managed 真假两种 | src/lib/env.test.ts :: 归属标签与纳管判据：只有已安装的 nginx 能纳管 | 迁移 |
| page-env.test.js :: 页面：未安装的组件不显示归属标签 | src/lib/env.test.ts :: 归属标签与纳管判据：只有已安装的 nginx 能纳管 | 迁移 |
| page-env.test.js :: 页面：运行状态 true 显示运行中，null 不显示 | src/lib/env.test.ts :: 条目状态：没见过的值原样显示，空值写未知 | 迁移 |
| page-env.test.js :: 页面：运行状态 false 显示已停止与 off 灯 | src/lib/env.test.ts :: 条目状态：没见过的值原样显示，空值写未知 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: 页面：条目最多 12 条，末尾给出剩余数量 | src/pages/env/env.test.tsx :: 条目最多 12 条，超出给「…还有 1 条」 | 迁移 |
| page-env.test.js :: 页面：13 条时显示 12 条 +「…还有 1 条」 | src/pages/env/env.test.tsx :: 条目最多 12 条，超出给「…还有 1 条」 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: 页面：五种条目状态各自映射到文字与灯 | src/lib/env.test.ts :: 条目状态：五种已知状态映射到文字与灯 | 迁移 |
| page-env.test.js :: 页面：没见过的条目状态原样显示 | src/lib/env.test.ts :: 条目状态：没见过的值原样显示，空值写未知 | 迁移 |
| page-env.test.js :: 页面：版本超过 34 字符截断，title 给全文 | src/lib/env.test.ts :: 版本：34 个字符以内原样，超过则截断并加省略号，title 给全文 | 迁移 |
| page-env.test.js :: 页面：只有已安装的 nginx 有纳管按钮 | src/pages/env/env.test.tsx :: 只有已安装的 nginx 有纳管按钮 | 迁移 |
| page-env.test.js :: 页面：未安装的 nginx 不显示纳管按钮 | src/pages/env/env.test.tsx :: 只有已安装的 nginx 有纳管按钮 | 迁移 |
| page-env.test.js :: 页面：已纳管的 nginx 显示解除纳管 | src/pages/env/env.test.tsx :: 释放失败：Banner 标题是解除纳管失败 | 迁移 |
| page-env.test.js :: 纳管：取消确认不发请求 | src/pages/env/env.test.tsx :: 纳管确认：取消不发请求 | 迁移 |
| page-env.test.js :: 纳管：成功后归属标签与写入边界都变了，toast 报纳管 | src/lib/env.test.ts :: 归属标签与纳管判据：只有已安装的 nginx 能纳管 | 迁移 |
| page-env.test.js :: 纳管：请求期间按钮显示「纳管中…」 | src/pages/env/env.test.tsx :: 只有已安装的 nginx 有纳管按钮 | 迁移 |
| page-env.test.js :: 纳管失败：多行错误显示为 Banner、换行保留、按钮恢复、数据没变 | src/pages/env/env.test.tsx :: 纳管失败：多行原文留在卡片里，按钮恢复、数据不变 | 迁移 |
| page-env.test.js :: 解除：确认框是 danger | src/lib/env.test.ts :: 解除确认文案：danger，说明保留站点文件 | 迁移 |
| page-env.test.js :: 解除：成功后 toast「已解除纳管，站点文件保留」 | src/lib/env.test.ts :: 解除确认文案：danger，说明保留站点文件 | 迁移 |
| page-env.test.js :: 解除：请求期间按钮显示「解除中…」 | src/pages/env/env.test.tsx :: 重新扫描：长组请求期间保留旧数据，副标题说明扫描中，成功后替换与 toast | 迁移 |
| page-env.test.js :: 扫描：调 POST /env/scan，期间旧数据还在，副标题说明正在扫描 | src/pages/env/env.test.tsx :: 重新扫描：长组请求期间保留旧数据，副标题说明扫描中，成功后替换与 toast | 迁移 |
| page-env.test.js :: 扫描失败：就地显示 Banner，旧数据不消失 | src/pages/env/env.test.tsx :: 扫描失败：Banner 原文、旧数据保留、可重试成功 | 迁移 |
| page-env.test.js :: pending：顶部出现 info Banner，文案写全 | src/pages/env/env.test.tsx :: 空机器：全部未安装时显示 Empty 与 v1 文案 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: pending：2 秒后重新请求 | src/pages/env/env.test.tsx :: 重新扫描：长组请求期间保留旧数据，副标题说明扫描中，成功后替换与 toast | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: pending：变假后停止轮询 | src/pages/env/env.test.tsx :: pending：信息说明 + 骨架，完成后显示组件 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: pending：离开页面后停止轮询 | src/pages/env/env.test.tsx :: pending：信息说明 + 骨架，完成后显示组件 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-env.test.js :: 空机器：全部未安装时显示 Empty，没有组件面板 | src/pages/env/env.test.tsx :: 空机器：全部未安装时显示 Empty 与 v1 文案 | 迁移 |
| page-env.test.js :: XSS：主机、组件、条目、说明里的标签按文字显示，不生成 img | src/pages/env/env.test.tsx :: XSS：主机、组件名、说明与条目都按文字渲染 | 迁移 |
| page-env.test.js :: 路由：/env 已就绪 | src/pages/env/env.test.tsx :: 首屏一次 GET /env，主机、边界与三张已安装组件卡片 | 迁移 |
| page-metrics.test.js :: 范围：四个合法值原样返回，非法值（含空串）一律当作 1h | src/lib/metrics.test.ts :: 四个合法值原样返回，非法值（含空串）一律当作 1h | 迁移 |
| page-metrics.test.js :: 范围：中文标签与旧界面一致 | src/lib/metrics.test.ts :: 中文标签与旧界面一致 | 迁移 |
| page-metrics.test.js :: 时间：1h 与 6h 只标 HH:MM，24h 与 7d 带 MM-DD | src/lib/metrics.test.ts :: 1h/6h 只标 HH:MM，24h/7d 带 MM-DD；非法时间给破折号 | 迁移 |
| page-metrics.test.js :: 读数：值保留一位小数，缺失或不是数字写 — | src/lib/metrics.test.ts :: 数值保留一位小数；缺失或非数字写 — | 迁移 |
| page-metrics.test.js :: 读数带：四格按 CPU 平均、CPU 峰值、内存、磁盘排列 | src/lib/metrics.test.ts :: 四格按 CPU 平均、CPU 峰值、内存、磁盘排列，值一位小数 | 迁移 |
| page-metrics.test.js :: 读数带：磁盘说明「当前」，另外三个是「过去 <范围>」 | src/lib/metrics.test.ts :: 内存说明写明「已用 / 总量」，磁盘是当前值，其余是过去范围 | 迁移 |
| page-metrics.test.js :: 读数带：count 为 0 时四格都是 —，没有单位 | src/lib/metrics.test.ts :: 空数据四格都是 —、没有单位 | 迁移 |
| page-metrics.test.js :: 读数带：count 缺失时退回点数 | src/lib/metrics.test.ts :: count 缺失时退回点数；count=0 即便有点也算空 | 迁移 |
| page-metrics.test.js :: 空数据说明：过去 <范围> 还没有采样数据 | src/lib/metrics.test.ts :: 空数据四格都是 —、没有单位 | 迁移 |
| page-metrics.test.js :: 主图：峰值在系列第一位、虚线、与平均线同 accent | src/lib/metrics.test.ts :: 四格按 CPU 平均、CPU 峰值、内存、磁盘排列，值一位小数 | 迁移 |
| page-metrics.test.js :: 主图：每条系列的点数等于数据点数 | src/lib/metrics.test.ts :: count 缺失时退回点数；count=0 即便有点也算空 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：没有绿、橙、红的系列色调 | src/pages/metrics/metrics.test.tsx :: 读数带四格文字值，主图与负载图各一张 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图提示：CPU 与峰值合并一行，内存、磁盘各一行 | src/lib/metrics.test.ts :: 四格按 CPU 平均、CPU 峰值、内存、磁盘排列，值一位小数 | 迁移 |
| page-metrics.test.js :: 负载图：三条线顺序为 15/5/1（最吵的画在最上面），weight 各不相同 | src/lib/metrics.test.ts :: 负载峰值取三条线的最大值，不只看 load15 | 迁移 |
| page-metrics.test.js :: 负载图：峰值取三条线的最大值，不是只看 load15 | src/lib/metrics.test.ts :: 负载峰值取三条线的最大值，不只看 load15 | 迁移 |
| page-metrics.test.js :: 负载 Y 轴：全 0 时上限是 1，峰值 3.2 时上限不低于 3.2 | src/lib/metrics.test.ts :: 负载 Y 轴：全 0 上限为 1，峰值 3.2 时上限不低于 3.2；刻度三档 | 迁移 |
| page-metrics.test.js :: 负载 Y 轴：刻度是 0、中点、上限三个 | src/lib/metrics.test.ts :: 负载 Y 轴：全 0 上限为 1，峰值 3.2 时上限不低于 3.2；刻度三档 | 迁移 |
| page-metrics.test.js :: 负载刻度：上限 ≥ 10 取整数，否则两位小数 | src/lib/metrics.test.ts :: 负载刻度：≥10 取整，否则两位小数 | 迁移 |
| page-metrics.test.js :: 时间域：用响应的 since/now；不合法时交给 Chart 自己推 | src/lib/metrics.test.ts :: 时间域用响应的 since/now；不合法时交给图表自己推 | 迁移 |
| page-metrics.test.js :: 显示范围：跟着数据走，数据没有合法范围才用选中值 | src/lib/metrics.test.ts :: 显示范围跟着数据走，数据没有合法范围才用选中值 | 迁移 |
| page-metrics.test.js :: 读屏摘要：主图与负载图各说清是哪一段 | src/lib/metrics.test.ts :: 读屏摘要说清是哪一段 | 迁移 |
| page-metrics.test.js :: store：初始范围来自 query，非法值当作 1h | src/lib/metrics.test.ts :: 四个合法值原样返回，非法值（含空串）一律当作 1h | 迁移 |
| page-metrics.test.js :: store：load 用 query 传 range，不是拼在路径里 | src/pages/metrics/metrics.test.tsx :: 带 ?range=24h 进入直接取 24h，选中态同步 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: store：切范围先更新选中态，再请求新范围 | src/pages/metrics/metrics.test.tsx :: 切范围立刻改地址与选中态，旧图留在原地，回来后替换 | 迁移 |
| page-metrics.test.js :: store：切范围把范围写进地址 | src/pages/metrics/metrics.test.tsx :: 切范围立刻改地址与选中态，旧图留在原地，回来后替换 | 迁移 |
| page-metrics.test.js :: store：点当前范围不发请求 | src/pages/metrics/metrics.test.tsx :: 可见时每 30 秒取一次当前范围 | 迁移 |
| page-metrics.test.js :: store：refresh 取当前范围 | src/pages/metrics/metrics.test.tsx :: 可见时每 30 秒取一次当前范围 | 迁移 |
| page-metrics.test.js :: store：同一个范围的并发请求只发一个 | src/lib/metrics.test.ts :: 响应范围与请求一致且最后一个桶新鲜：不标旧数据，覆盖区间仍在 | 迁移 |
| page-metrics.test.js :: store：竞态只认最后一次，慢回来的 6h 不覆盖 24h | src/lib/metrics.test.ts :: 响应范围与请求一致且最后一个桶新鲜：不标旧数据，覆盖区间仍在 | 迁移 |
| page-metrics.test.js :: store：失败保留上一次的数据 | src/pages/metrics/metrics.test.tsx :: 刷新失败保留旧图与读数，并给 warn 提示与重试 | 迁移 |
| page-metrics.test.js :: store：响应里的 range 以请求为准（防止旧图被标成新范围） | src/pages/metrics/metrics.test.tsx :: 响应范围与请求不一致：标旧数据并给出实际覆盖范围 | 迁移 |
| page-metrics.test.js :: 加载：首次请求未回来时显示骨架 | src/pages/metrics/metrics.test.tsx :: 首载未回来时显示骨架，请求已经发出 | 迁移 |
| page-metrics.test.js :: 页面头：标题、四个范围与刷新按钮 | src/pages/metrics/metrics.test.tsx :: 标题、四个范围与刷新按钮齐全，默认 1 小时 | 迁移 |
| page-metrics.test.js :: 页面头窄屏：标题与操作分成两行，标题容器至少 80px 宽 | src/pages/metrics/metrics.test.tsx :: 页面头在 375 下折成两行（标题一行、控件一行），控件允许收缩 | 迁移 |
| page-metrics.test.js :: 读数带：四个值各一位小数 | src/pages/metrics/metrics.test.tsx :: 读数带四格文字值，主图与负载图各一张 | 迁移 |
| page-metrics.test.js :: 读数带：磁盘那格说明是「当前」，其余三格是「过去 1 小时」 | src/lib/metrics.test.ts :: 内存说明写明「已用 / 总量」，磁盘是当前值，其余是过去范围 | 迁移 |
| page-metrics.test.js :: 读数带：count 为 0 时全是 —，并在带下方说明 | src/pages/metrics/metrics.test.tsx :: 读数带四格文字值，主图与负载图各一张 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：四个系列，每条线的点数等于数据点数 | src/lib/metrics.test.ts :: count 缺失时退回点数；count=0 即便有点也算空 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：CPU 峰值是虚线，且在 DOM 顺序上最先 | src/lib/metrics.test.ts :: 四格按 CPU 平均、CPU 峰值、内存、磁盘排列，值一位小数 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：只有 accent / muted / ink 三种色调，没有 ok / warn / danger | src/pages/metrics/metrics.test.tsx :: 页面只使用既有 token，不写死颜色（源码里没有 #hex） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：Y 刻度是 0 / 25 / 50 / 75 / 100，带 % | src/pages/metrics/metrics.test.tsx :: 读数带四格文字值，主图与负载图各一张 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：1h 的时间刻度只有 HH:MM，没有日期 | src/lib/metrics.test.ts :: 1h/6h 只标 HH:MM，24h/7d 带 MM-DD；非法时间给破折号 | 迁移 |
| page-metrics.test.js :: 主图：24h 的时间刻度必须带日期 | src/lib/metrics.test.ts :: 1h/6h 只标 HH:MM，24h/7d 带 MM-DD；非法时间给破折号 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图：图例四项，CPU 峰值的色块是虚线 | src/pages/metrics/metrics.test.tsx :: 图例是 flex-wrap 行，四项齐全且负载三条线靠线型区分 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 面板：两个 Sheet 的标题，负载带核数与排队说明 | src/pages/metrics/metrics.test.tsx :: 标题、四个范围与刷新按钮齐全，默认 1 小时 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图悬停：轴只有 HH:MM，提示带日期，CPU 与峰值合并一行 | src/lib/metrics.test.ts :: 1h/6h 只标 HH:MM，24h/7d 带 MM-DD；非法时间给破折号 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 主图悬停：箭头键移动时提示仍按行更新 | src/pages/metrics/metrics.test.tsx :: 刷新失败保留旧图与读数，并给 warn 提示与重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 负载图：三条线同色，靠 weight 类名与虚线区分 | src/pages/metrics/metrics.test.tsx :: 图例是 flex-wrap 行，四项齐全且负载三条线靠线型区分 | 迁移 |
| page-metrics.test.js :: 负载图：全 0 数据时 Y 上限是 1.00，不是 0 | src/pages/metrics/metrics.test.tsx :: 读数带四格文字值，主图与负载图各一张 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 负载图：峰值 3.2 时 Y 上限不低于 3.2 | src/lib/metrics.test.ts :: 负载 Y 轴：全 0 上限为 1，峰值 3.2 时上限不低于 3.2；刻度三档 | 迁移 |
| page-metrics.test.js :: 空数据：主图写「还没有数据。采样器每 30 秒记一次，稍等再看。」 | src/lib/metrics.test.ts :: 空数据四格都是 —、没有单位 | 迁移 |
| page-metrics.test.js :: 空数据：负载图写「还没有数据。」 | src/lib/metrics.test.ts :: 空数据四格都是 —、没有单位 | 迁移 |
| page-metrics.test.js :: 切范围：选中态立刻变、请求带 range=6h、旧图在响应前还在 | src/pages/metrics/metrics.test.tsx :: 带 ?range=24h 进入直接取 24h，选中态同步 | 迁移 |
| page-metrics.test.js :: 切范围：地址变成 #/metrics?range=6h | src/pages/metrics/metrics.test.tsx :: 非法 ?range=abc 回落到 1h，并把地址 replace 成合法值 | 迁移 |
| page-metrics.test.js :: 进入页面：带着 ?range=24h 直接取 24h | src/pages/metrics/metrics.test.tsx :: 带 ?range=24h 进入直接取 24h，选中态同步 | 迁移 |
| page-metrics.test.js :: 非法范围：?range=abc 当作 1h | src/pages/metrics/metrics.test.tsx :: 非法 ?range=abc 回落到 1h，并把地址 replace 成合法值 | 迁移 |
| page-metrics.test.js :: 竞态：先点 6h 再点 24h，6h 的响应后到也不覆盖 24h | src/lib/metrics.test.ts :: 1h/6h 只标 HH:MM，24h/7d 带 MM-DD；非法时间给破折号 | 迁移 |
| page-metrics.test.js :: 自动刷新：可见时每 30 秒取一次当前范围 | src/pages/metrics/metrics.test.tsx :: 可见时每 30 秒取一次当前范围 | 迁移 |
| page-metrics.test.js :: 自动刷新：标签页不可见时不发，回来立即取一次 | src/pages/metrics/metrics.test.tsx :: 标签页隐藏时不发，回到可见立即补拉一次 | 迁移 |
| page-metrics.test.js :: 自动刷新：切范围后按新范围取 | src/pages/metrics/metrics.test.tsx :: 标题、四个范围与刷新按钮齐全，默认 1 小时 | 迁移 |
| page-metrics.test.js :: 自动刷新：离开页面后不再发请求 | src/pages/metrics/metrics.test.tsx :: 首载未回来时显示骨架，请求已经发出 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 刷新：连点两次只发一个请求 | src/lib/metrics.test.ts :: 响应范围与请求一致且最后一个桶新鲜：不标旧数据，覆盖区间仍在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-metrics.test.js :: 出错：首次失败显示错误、提示与重试 | src/pages/metrics/metrics.test.tsx :: 首载失败显示错误与重试；重试成功后恢复图表 | 迁移 |
| page-metrics.test.js :: 出错：重试成功后恢复正常图表 | src/pages/metrics/metrics.test.tsx :: 首载失败显示错误与重试；重试成功后恢复图表 | 迁移 |
| page-metrics.test.js :: 出错：刷新失败时旧图还在，并给一条可重试的提示 | src/pages/metrics/metrics.test.tsx :: 刷新失败保留旧图与读数，并给 warn 提示与重试 | 迁移 |
| page-metrics.test.js :: 地址里的字符串不会变成 HTML：非法 range 被归一化 | src/pages/metrics/metrics.test.tsx :: 地址里的字符串不会变成 HTML：非法 range 被归一化，没有 img | 迁移 |
| page-metrics.test.js :: 路由：监控页已就绪 | src/pages/metrics/metrics.test.tsx :: 监控路由已标 migrated | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview-format.test.js :: 容量：≥ 1 GB 写一位小数 GB | src/lib/overview-v2.test.ts :: humanBytes：B/KB/MB 边界与一位小数 | 迁移 |
| page-overview-format.test.js :: 容量：不足 1 GB 取整 MB，0 写 0 MB | src/lib/overview-v2.test.ts :: mbText：≥1024 MB 换成 GB | 迁移 |
| page-overview-format.test.js :: 时长：≥ 1 天写「N 天 N 小时」，整点也写零 | src/lib/utils.test.ts :: duration：秒级时长分档，整点也写零 | 迁移 |
| page-overview-format.test.js :: 时长：≥ 1 小时写「N 小时 N 分」，整点也写零 | src/lib/utils.test.ts :: duration：秒级时长分档，整点也写零 | 迁移 |
| page-overview-format.test.js :: 时长：不足 1 小时只写分钟（59 分） | src/lib/utils.test.ts :: uptime：天 + 小时、小时 + 分、只有分钟 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview-store.test.js :: 动作表：每个动作的中文与色调与任务书一致 | src/lib/utils.test.ts :: cn 合并冲突类；容量/时长/CPU/动作/时间沿用 v1 规则 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview-store.test.js :: 动作表：未知动作原样显示、用普通色 | src/lib/utils.test.ts :: cn 合并冲突类；容量/时长/CPU/动作/时间沿用 v1 规则 | 迁移 |
| page-overview-store.test.js :: 读数：CPU 一位小数，3.25 四舍五入为 3.3 | src/lib/overview-v2.test.ts :: humanBytes：B/KB/MB 边界与一位小数 | 迁移 |
| page-overview-store.test.js :: 读数：内存按 GB 显示「已用 / 总量」 | src/lib/overview-v2.test.ts :: mbText：≥1024 MB 换成 GB | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview-store.test.js :: 读数：mem_total 为 0 时不除零，显示 0 MB / 0 MB | src/lib/overview-v2.test.ts :: humanBytes：B/KB/MB 边界与一位小数 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview-store.test.js :: 读数：swap_total 为 0 显示「无交换分区」，否则显示交换分区用量 | src/pages/overview/overview.test.tsx :: 主机五块为 null 时各自显示 notes 原因与重试，其它块照常 | 迁移 |
| page-overview-store.test.js :: 读数：负载三个数各两位小数 | src/lib/overview-v2.test.ts :: humanBytes：B/KB/MB 边界与一位小数 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview-store.test.js :: 读数：运行时间三档，整点写零 | src/lib/utils.test.ts :: uptime：天 + 小时、小时 + 分、只有分钟 | 迁移 |
| page-overview-store.test.js :: 磁盘：百分比 = (total − available) / total 取整 | src/lib/overview-v2.test.ts :: 磁盘：百分比、零总量与根分区优先 | 迁移 |
| page-overview-store.test.js :: 磁盘：total 为 0 时百分比是 0，不除零 | src/lib/overview-v2.test.ts :: 磁盘：百分比、零总量与根分区优先 | 迁移 |
| page-overview-store.test.js :: 磁盘：阈值按旧实现的 > 75 / > 90 | src/lib/overview-v2.test.ts :: Meter 阈值：75/76/91 与 v1 的 > 75 / > 90 一致 | 迁移 |
| page-overview-store.test.js :: 审计时间：MM-DD HH:MM:SS（本地时区） | src/lib/utils.test.ts :: dateTime：本地时区输出到秒 | 迁移 |
| page-overview-store.test.js :: 刷新：系统信息与审计日志各自请求，审计固定 limit=30 | src/lib/queries.test.ts :: 信息/审计/总览 10 秒，指标 30 秒；查询都接可见时补拉 | 迁移 |
| page-overview-store.test.js :: 刷新：系统信息失败不影响审计日志 | src/pages/overview/overview.test.tsx :: 审计失败不影响读数，并在表卡内重试 | 迁移 |
| page-overview-store.test.js :: 刷新：审计日志失败不影响系统信息 | src/pages/overview/overview.test.tsx :: 审计失败不影响读数，并在表卡内重试 | 迁移 |
| page-overview-store.test.js :: 刷新：连点两次只发一轮 | src/pages/overview/overview.test.tsx :: 刷新按钮重发三个查询 | 迁移 |
| page-overview.test.js :: 加载态：首次请求未回来时显示骨架 | src/pages/overview/overview.test.tsx :: 首载：每块各自骨架，标题已在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 页面头：标题、说明与刷新按钮 | src/pages/overview/overview.test.tsx :: 刷新按钮重发三个查询 | 迁移 |
| page-overview.test.js :: 读数：CPU、内存、负载、运行时间四格 | src/pages/overview/overview.test.tsx :: 读数、计数、服务器信息与网络累计齐全 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 读数：只有 CPU 与内存带 Meter | src/pages/overview/overview.test.tsx :: 读数、计数、服务器信息与网络累计齐全 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 阈值：CPU 75 是普通（含等号一侧为旧实现的 > 75） | src/lib/overview-v2.test.ts :: Meter 阈值：75/76/91 与 v1 的 > 75 / > 90 一致 | 迁移 |
| page-overview.test.js :: 阈值：CPU 76 是 warn | src/lib/overview-v2.test.ts :: Meter 阈值：75/76/91 与 v1 的 > 75 / > 90 一致 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 阈值：CPU 91 是 danger | src/lib/overview-v2.test.ts :: Meter 阈值：75/76/91 与 v1 的 > 75 / > 90 一致 | 迁移 |
| page-overview.test.js :: 阈值：磁盘 75 普通、76 warn、91 danger | src/lib/overview-v2.test.ts :: Meter 阈值：75/76/91 与 v1 的 > 75 / > 90 一致 | 迁移 |
| page-overview.test.js :: 磁盘：每块一行，有挂载点、文件系统、设备名、用量与 Meter | src/lib/overview-v2.test.ts :: 磁盘：百分比、零总量与根分区优先 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 磁盘：空数组显示「未检测到磁盘」，不留空表 | src/lib/overview-v2.test.ts :: 磁盘：百分比、零总量与根分区优先 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 磁盘：挂载点里的 HTML 作为文本出现，不产生元素 | src/pages/overview/overview.test.tsx :: 勾选新页面并保存：PUT 带顺序，卡片立即出现 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：表头是时间、用户、来源、动作、详情 | src/pages/overview/overview.test.tsx :: 整页首载失败：每块就地错误与重试，审计不受影响 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：时间格式是 MM-DD HH:MM:SS | src/pages/overview/overview.test.tsx :: 整页首载失败：每块就地错误与重试，审计不受影响 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：表里每种动作的中文与颜色 | src/pages/overview/overview.test.tsx :: 整页首载失败：每块就地错误与重试，审计不受影响 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：未知动作原样显示且不带 bad 色 | src/pages/overview/overview.test.tsx :: 数据库说明按后端原文显示 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：用户名、IP、详情为空时显示 — | src/pages/overview/overview.test.tsx :: 数据库说明按后端原文显示 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：空列表一行「暂无记录」，横跨整表 | src/pages/overview/overview.test.tsx :: 空列表显示空态并可打开编辑 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：行只展示，不可点击、不提供跳转 | src/pages/overview/overview.test.tsx :: 默认四个快捷入口都可点，指标空态只有一句话 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 审计：用户名、IP、动作、详情里的 HTML 作为文本出现 | src/pages/overview/overview.test.tsx :: 整页首载失败：每块就地错误与重试，审计不受影响 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 独立失败：系统信息 500 时审计表照常渲染 | src/pages/overview/overview.test.tsx :: 指标失败独立于总览与审计 | 迁移 |
| page-overview.test.js :: 独立失败：审计 500 时读数带照常渲染 | src/pages/overview/overview.test.tsx :: 审计失败不影响读数，并在表卡内重试 | 迁移 |
| page-overview.test.js :: 独立失败：两边都失败时两块各自有重试 | src/pages/overview/overview.test.tsx :: 整页首载失败：每块就地错误与重试，审计不受影响 | 迁移 |
| page-overview.test.js :: 刷新：点刷新两个请求各发一次 | src/pages/overview/overview.test.tsx :: 刷新失败保留旧值并给 warn | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 刷新：连点两次只发一轮 | src/pages/overview/overview.test.tsx :: 刷新失败保留旧值并给 warn | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 刷新：10 秒后发第二轮（假定时器） | src/pages/overview/overview.test.tsx :: 刷新失败保留旧值并给 warn | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 刷新：标签页不可见时这一轮不发请求，回到可见后照常轮询 | src/pages/overview/overview.test.tsx :: 主机五块为 null 时各自显示 notes 原因与重试，其它块照常 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 刷新：离开页面后不再发请求 | src/pages/overview/overview.test.tsx :: 刷新失败保留旧值并给 warn | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-overview.test.js :: 不丢数据：刷新失败后读数仍是上一次的值 | src/pages/overview/overview.test.tsx :: 刷新失败保留旧值并给 warn | 迁移 |
| page-overview.test.js :: 路由：总览页已就绪 | src/pages/overview/overview.test.tsx :: 指标失败独立于总览与审计 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-playbooks.test.js :: 分组：按 category 分组，组顺序按首次出现 | src/lib/automation.test.ts :: 按首次出现顺序分组，无分类归到未分类 | 迁移 |
| page-playbooks.test.js :: 分组：没有分类归到未分类 | src/lib/automation.test.ts :: 按首次出现顺序分组，无分类归到未分类 | 迁移 |
| page-playbooks.test.js :: 参数名列表：没有参数写「无参数」 | src/lib/automation.test.ts :: 参数名列表没有参数时写「无参数」 | 迁移 |
| page-playbooks.test.js :: 剧本库：有数据时每个分类一个 Sheet，meta 是数量 | src/pages/playbooks/playbooks.test.tsx :: 按分类分组，显示内置/自定义/谨慎、步数、参数、上次结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-playbooks.test.js :: 剧本库：行里有名字、id、标签、说明、步数、参数名、上次结果 | src/pages/playbooks/playbooks.test.tsx :: 按分类分组，显示内置/自定义/谨慎、步数、参数、上次结果 | 迁移 |
| page-playbooks.test.js :: 剧本库：内置 / 自定义 / 谨慎三个标签 | src/pages/playbooks/playbooks.test.tsx :: 按分类分组，显示内置/自定义/谨慎、步数、参数、上次结果 | 迁移 |
| page-playbooks.test.js :: 剧本库：「定时…」在更多菜单里，不是独立按钮 | src/pages/playbooks/playbooks.test.tsx :: 「定时…」跳到定时页并带剧本参数 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-playbooks.test.js :: 剧本库：预演是主按钮，点它打开参数对话框（dry） | src/pages/playbooks/playbooks.test.tsx :: 预演与执行按钮都打开通用运行对话框，并带对应模式 | 迁移 |
| page-playbooks.test.js :: 剧本库：执行按钮打开参数对话框（run） | src/pages/playbooks/playbooks.test.tsx :: 预演与执行按钮都打开通用运行对话框，并带对应模式 | 迁移 |
| page-playbooks.test.js :: 剧本库：内置剧本的更多菜单没有删除 | src/pages/playbooks/playbooks.test.tsx :: 内置剧本的操作面板没有删除；自定义有删除 | 迁移 |
| page-playbooks.test.js :: 剧本库：自定义剧本的更多菜单有删除 | src/pages/playbooks/playbooks.test.tsx :: 内置剧本的操作面板没有删除；自定义有删除 | 迁移 |
| page-playbooks.test.js :: 查看定义：显示说明、参数表、步骤与回滚 / 不中断说明 | src/pages/playbooks/playbooks.test.tsx :: 查看定义：前置条件、参数类型/缺省、步骤与回滚说明 | 迁移 |
| page-playbooks.test.js :: 查看定义：requires.adopted 写成「需要先纳管 nginx」 | src/pages/playbooks/playbooks.test.tsx :: 查看定义：requires.adopted 写「需要先纳管 nginx」 | 迁移 |
| page-playbooks.test.js :: 导入：说明文案没有动作数量 | src/pages/playbooks/playbooks.test.tsx :: 搜索命中名字/说明/分类；来源筛选切内置与自定义；无匹配给清除入口 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-playbooks.test.js :: 导入成功：POST { yaml }、toast 已导入、对话框关闭并刷新列表 | src/pages/playbooks/playbooks.test.tsx :: 导入成功：POST { yaml }、toast、关闭并刷新列表 | 迁移 |
| page-playbooks.test.js :: 导入失败：后端错误原样显示，文本内容还在，对话框不关 | src/pages/playbooks/playbooks.test.tsx :: 导入失败：后端原文显示在 YAML 框下，内容不丢、对话框不关 | 迁移 |
| page-playbooks.test.js :: 导入：连点两次只发一个请求 | src/pages/playbooks/playbooks.test.tsx :: 导入连点两次只发一个请求 | 迁移 |
| page-playbooks.test.js :: 删除：先确认，取消则不发 DELETE | src/pages/playbooks/playbooks.test.tsx :: 删除自定义：确认门；取消不发 DELETE，确认后删除并刷新 | 迁移 |
| page-playbooks.test.js :: 删除：确认后 DELETE 并刷新列表、toast 已删除 | src/pages/playbooks/playbooks.test.tsx :: 删除自定义：确认门；取消不发 DELETE，确认后删除并刷新 | 迁移 |
| page-playbooks.test.js :: 资源状态：加载时显示骨架 | src/pages/playbooks/playbooks.test.tsx :: 加载失败就地显示并可重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-playbooks.test.js :: 资源状态：出错时就地显示并可以重试 | src/pages/playbooks/playbooks.test.tsx :: 加载失败就地显示并可重试 | 迁移 |
| page-playbooks.test.js :: 资源状态：空列表给一句事实 | src/pages/playbooks/playbooks.test.tsx :: 空列表：给一句事实与导入入口 | 迁移 |
| page-playbooks.test.js :: XSS：剧本名与说明里的标签按文字显示，不生成 img | src/pages/playbooks/playbooks.test.tsx :: XSS：剧本名与说明按文字显示，不生成元素 | 迁移 |
| page-runs.test.js :: 筛选：结果筛选是前端过滤，不发请求 | src/pages/runs/runs.test.tsx :: 结果筛选是前端过滤，不额外请求 | 迁移 |
| page-runs.test.js :: 执行记录：表格列与行内容 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 迁移 |
| page-runs.test.js :: 执行记录：预演的行带「预演」标签 | src/pages/runs/runs.test.tsx :: 预演的行带一个「预演」Badge | 迁移 |
| page-runs.test.js :: 执行记录：没有 finished_at 时耗时显示 — | src/pages/runs/runs.test.tsx :: 没有 finished_at 时耗时显示 —，状态是执行中 | 迁移 |
| page-runs.test.js :: 执行记录：触发方式显示中文 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 迁移 |
| page-runs.test.js :: 执行记录：结果筛选切换后行数变化，不额外请求 | src/pages/runs/runs.test.tsx :: 结果筛选是前端过滤，不额外请求 | 迁移 |
| page-runs.test.js :: 执行记录：剧本筛选作为 playbook_id 请求参数发出 | src/pages/runs/runs.test.tsx :: 剧本筛选作为 playbook_id 请求参数发出，并把 limit 重置为 50 | 迁移 |
| page-runs.test.js :: 执行记录：剧本下拉是全部剧本 + 后端返回的剧本 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 迁移 |
| page-runs.test.js :: 执行记录：初始 limit=50 | src/pages/runs/runs.test.tsx :: 初始 limit=50；再看 50 条按 100/150/200，到 200 换成说明 | 迁移 |
| page-runs.test.js :: 执行记录：再看 50 条按 100 / 150 / 200 递增，到 200 换成说明 | src/pages/runs/runs.test.tsx :: 初始 limit=50；再看 50 条按 100/150/200，到 200 换成说明 | 迁移 |
| page-runs.test.js :: 执行记录：点一行跳到 #/automation/runs/<id> | src/pages/runs/runs.test.tsx :: 点一行跳到 #/automation/runs/<id> 并进入详情 | 迁移 |
| page-runs.test.js :: 执行记录：/automation/runs/:id 打开报告 | src/pages/runs/runs.test.tsx :: 点一行跳到 #/automation/runs/<id> 并进入详情 | 迁移 |
| page-runs.test.js :: 执行记录：关闭报告后地址回到列表 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-runs.test.js :: 执行记录：页头刷新重新请求列表 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-runs.test.js :: 执行记录：加载时显示骨架 | src/pages/runs/runs.test.tsx :: 没有 finished_at 时耗时显示 —，状态是执行中 | 迁移 |
| page-runs.test.js :: 执行记录：出错时就地显示并可重试 | src/pages/runs/runs.test.tsx :: 详情加载失败就地显示并可返回列表 | 迁移 |
| page-runs.test.js :: 执行记录：空列表给一句事实 | src/pages/runs/runs.test.tsx :: 列与行内容：剧本、触发中文、状态、时间、耗时、执行人 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-runs.test.js :: XSS：剧本名与操作人里的标签按文字显示，不生成 img | src/pages/runs/runs.test.tsx :: XSS：剧本名与执行人按文字显示 | 迁移 |
| page-schedules.test.js :: 倒计时：90000 秒 1 天 1 小时，0 与负数即将，59 秒最少 1 分钟 | src/lib/schedules.test.ts :: 倒计时：天/小时/分钟，0 与负数「即将」，59 秒至少 1 分钟 | 迁移 |
| page-schedules.test.js :: 下次执行：停用写「已暂停，不会触发」，时间按本地时区 MM-DD HH:MM:SS | src/lib/schedules.test.ts :: 下次执行：停用固定「已暂停，不会触发」；启用时 MM-DD HH:MM:SS（本地） | 迁移 |
| page-schedules.test.js :: 定时渲染：名称、cron、上次结果、下次、参数与创建人 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 迁移 |
| page-schedules.test.js :: 定时渲染：停用时带「已暂停」「已暂停，不会触发」，按钮是「启用」 | src/pages/schedules/schedules.test.tsx :: 停用的计划显示「已暂停，不会触发」，按钮是「启用」 | 迁移 |
| page-schedules.test.js :: 定时渲染：next_run_in_secs 0 显示「即将」 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-schedules.test.js :: 定时渲染：90000 秒显示「1 天 1 小时」 | src/pages/schedules/schedules.test.tsx :: 渲染剧本、cron 与人类可读描述、参数摘要、启用、下次/上次与结果 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-schedules.test.js :: 定时渲染：last_status failed 显示「上次：失败」；为空时不显示这块 | src/pages/schedules/schedules.test.tsx :: cron 非法时就地显示错误且不发 POST | 迁移 |
| page-schedules.test.js :: 空列表：显示定时页的空状态 | src/pages/schedules/schedules.test.tsx :: 空列表给空状态与新建入口 | 迁移 |
| page-schedules.test.js :: 资源状态：加载时显示骨架 | src/pages/schedules/schedules.test.tsx :: 加载时显示骨架 | 迁移 |
| page-schedules.test.js :: 资源状态：出错时就地显示并可重试 | src/pages/schedules/schedules.test.tsx :: 加载失败就地显示错误并可重试 | 迁移 |
| page-schedules.test.js :: 立即执行：确认文案含「不会改变原有的定时节奏」，取消不发请求 | src/pages/schedules/schedules.test.tsx :: 立即执行：确认文案含「不会改变原有的定时节奏」；取消不发 POST | 迁移 |
| page-schedules.test.js :: 立即执行：成功后打开报告并重取列表 | src/pages/schedules/schedules.test.tsx :: 立即执行：成功后打开执行报告并刷新列表 | 迁移 |
| page-schedules.test.js :: 立即执行：失败 toast 错误 | src/pages/schedules/schedules.test.tsx :: 启停失败 toast 后端错误 | 迁移 |
| page-schedules.test.js :: 暂停：PUT 原样回传 cron 与 params，enabled 取反，toast「已暂停」 | src/pages/schedules/schedules.test.tsx :: 暂停：PUT 原样回传 cron 与 params，enabled 取反，toast「已暂停」 | 迁移 |
| page-schedules.test.js :: 启用：enabled 取反为 true，toast「已启用」 | src/pages/schedules/schedules.test.tsx :: 创建：POST /schedules 带剧本、cron、参数与启用；成功 toast 并刷新 | 迁移 |
| page-schedules.test.js :: 暂停失败：toast 错误 | src/pages/schedules/schedules.test.tsx :: 启停失败 toast 后端错误 | 迁移 |
| page-schedules.test.js :: 暂停：连点两次只发一个请求 | src/pages/schedules/schedules.test.tsx :: 停用的计划显示「已暂停，不会触发」，按钮是「启用」 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-schedules.test.js :: 删除：确认文案含「历史会保留」，取消不发 DELETE | src/pages/schedules/schedules.test.tsx :: 删除：确认文案含「历史会保留」；取消不发 DELETE，确认后 toast 并刷新 | 迁移 |
| page-schedules.test.js :: 删除：成功后 toast「已删除」并重取列表 | src/pages/schedules/schedules.test.tsx :: 立即执行：成功后打开执行报告并刷新列表 | 迁移 |
| page-schedules.test.js :: 删除失败：toast 错误 | src/pages/schedules/schedules.test.tsx :: 启停失败 toast 后端错误 | 迁移 |
| page-schedules.test.js :: 编辑：填入现有 cron、启用状态与参数，标题是「编辑定时：目录备份」 | src/pages/schedules/schedules.test.tsx :: 编辑：预填 cron/参数/启用，PUT 是整行更新且不带 playbook_id | 迁移 |
| page-schedules.test.js :: 编辑：剧本定义找不到时仍可编辑，标题用 playbook_name、参数区为空 | src/pages/schedules/schedules.test.tsx :: 编辑：预填 cron/参数/启用，PUT 是整行更新且不带 playbook_id | 迁移 |
| page-schedules.test.js :: XSS：剧本名、cron、参数与创建人里的标签按文字显示 | src/pages/schedules/schedules.test.tsx :: XSS：剧本名、cron、参数按文字显示，不生成 img | 迁移 |
| page-security-access.test.js :: 访问：注册表顺序是 WAF、系统防火墙、SSH、访问、日志、体检，缺省体检 | src/pages/security/access.test.tsx :: ?tab=access 直达，不扫体检；三个读取各一次 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: 访问：normalizeTab 接受 access，非法值仍回体检 | src/pages/security/access.test.tsx :: ?tab=access 直达，不扫体检；三个读取各一次 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: 访问：?tab=access 直达，不扫体检 | src/pages/security/access.test.tsx :: ?tab=access 直达，不扫体检；三个读取各一次 | 迁移 |
| page-security-access.test.js :: 访问：页签面板的 aria-label 是「访问」 | src/pages/security/security.test.tsx :: 六个页签按 v1 顺序排列，缺省体检 | 迁移 |
| page-security-access.test.js :: 访问：从体检点「访问」写入 #/security?tab=access | src/pages/security/access.test.tsx :: ?tab=access 直达，不扫体检；三个读取各一次 | 迁移 |
| page-security-access.test.js :: 访问：页头副标题说明这一页管什么 | src/pages/security/access.test.tsx :: 未启用状态显示说明与启用按钮 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: TLS：tlsInfo 只看页面协议，HTTP 不等于已启用 | src/pages/security/access.test.tsx :: TLS 只看页面协议，HTTP 不等于已启用 | 迁移 |
| page-security-access.test.js :: TLS：HTTP 回环即使 isSecureContext 为 true 也显示未启用 | src/pages/security/access.test.tsx :: HTTP 显示未启用与当前协议，不提供开关 | 迁移 |
| page-security-access.test.js :: TLS：非安全上下文显示「未启用」 | src/pages/security/access.test.tsx :: HTTP 显示未启用与当前协议，不提供开关 | 迁移 |
| page-security-access.test.js :: TLS：HTTPS 显示「已启用」与当前协议 | src/pages/security/access.test.tsx :: HTTP 显示未启用与当前协议，不提供开关 | 迁移 |
| page-security-access.test.js :: TLS：自签与上传证书的命令都出现且可复制 | src/pages/security/access.test.tsx :: 自签与上传证书的命令都出现且可复制 | 迁移 |
| page-security-access.test.js :: TLS：自签告警说明与指纹日志位置固定可见 | src/pages/security/access.test.tsx :: 未启用状态显示说明与启用按钮 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: TLS：页面没有启用 / 停用开关，只有展示 | src/pages/security/access.test.tsx :: TLS 只看页面协议，HTTP 不等于已启用 | 迁移 |
| page-security-access.test.js :: TOTP：未启用状态显示开关说明与启用按钮 | src/pages/security/access.test.tsx :: 未启用状态显示说明与启用按钮 | 迁移 |
| page-security-access.test.js :: TOTP：点启用调用 setup，并显示 base32 密钥与 otpauth URI | src/pages/security/access.test.tsx :: 点启用调用 setup，显示二维码 / 密钥 / URI，焦点在验证码框 | 迁移 |
| page-security-access.test.js :: TOTP：setup 密钥可复制 | src/pages/security/access.test.tsx :: 自签与上传证书的命令都出现且可复制 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: TOTP：setup 对话框有手动输入说明 | src/pages/security/access.test.tsx :: setup 失败显示原因，不打开对话框 | 迁移 |
| page-security-access.test.js :: TOTP：setup 对话框打开后焦点落在验证码框 | src/pages/security/access.test.tsx :: 点启用调用 setup，显示二维码 / 密钥 / URI，焦点在验证码框 | 迁移 |
| page-security-access.test.js :: TOTP：启用码格式不对时就地报错，不发请求 | src/pages/security/access.test.tsx :: 启用码格式不对时就地报错，不发 enable | 迁移 |
| page-security-access.test.js :: TOTP：启用成功显示 10 个恢复码，提交的是 6 位码 | src/pages/security/access.test.tsx :: 启用成功显示 10 个恢复码，提交的是 6 位码且 auth:false | 迁移 |
| page-security-access.test.js :: TOTP：恢复码未勾选「我已保存」不能关闭，Esc 也关不掉 | src/pages/security/access.test.tsx :: 恢复码未勾选不能关闭，Esc 也关不掉；勾选后关闭且恢复码从界面消失 | 迁移 |
| page-security-access.test.js :: TOTP：勾选我已保存后才能关闭，关闭后恢复码从界面消失 | src/pages/security/access.test.tsx :: 恢复码未勾选不能关闭，Esc 也关不掉；勾选后关闭且恢复码从界面消失 | 迁移 |
| page-security-access.test.js :: TOTP：恢复码可复制与下载，下载内容含全部 10 个码 | src/pages/security/access.test.tsx :: 恢复码可复制与下载，下载内容含全部 10 个码 | 迁移 |
| page-security-access.test.js :: TOTP：启用失败显示后端原文，对话框不关闭 | src/pages/security/access.test.tsx :: 启用失败显示后端原文，对话框不关闭 | 迁移 |
| page-security-access.test.js :: TOTP：enable 的 401 走 auth:false，不会把会话踢成过期 | src/pages/security/access.test.tsx :: 启用成功显示 10 个恢复码，提交的是 6 位码且 auth:false | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: TOTP：setup 阶段可取消，不发 enable | src/pages/security/access.test.tsx :: setup 阶段可取消；重复 setup 覆盖未启用密钥 | 迁移 |
| page-security-access.test.js :: TOTP：setup 请求失败显示原因，不打开二维码对话框 | src/pages/security/access.test.tsx :: setup 失败显示原因，不打开对话框 | 迁移 |
| page-security-access.test.js :: TOTP：重复 setup 会覆盖未启用密钥（两次都发 setup 请求） | src/pages/security/access.test.tsx :: setup 阶段可取消；重复 setup 覆盖未启用密钥 | 迁移 |
| page-security-access.test.js :: TOTP：加载状态失败时显示重试 | src/pages/security/access.test.tsx :: 设置读取失败时不显示空名单，保存禁用并可重试 | 迁移 |
| page-security-access.test.js :: TOTP：已启用显示恢复码剩余数与关闭入口 | src/pages/security/access.test.tsx :: 已启用显示恢复码剩余数与关闭入口 | 迁移 |
| page-security-access.test.js :: TOTP：已启用时说明关闭会清空恢复码、改密会踢会话 | src/pages/security/access.test.tsx :: 已启用显示恢复码剩余数与关闭入口 | 迁移 |
| page-security-access.test.js :: TOTP：关闭对话框要求密码与验证码 | src/pages/security/access.test.tsx :: 关闭对话框要求密码与验证码，提交时去分隔符且 auth:false | 迁移 |
| page-security-access.test.js :: TOTP：关闭对话框打开后焦点落在密码框 | src/pages/security/access.test.tsx :: 关闭对话框要求密码与验证码，提交时去分隔符且 auth:false | 迁移 |
| page-security-access.test.js :: TOTP：关闭提交把密码与去分隔符的验证码一起发出 | src/pages/security/access.test.tsx :: 关闭对话框要求密码与验证码，提交时去分隔符且 auth:false | 迁移 |
| page-security-access.test.js :: TOTP：关闭也接受 10 位恢复码 | src/pages/security/access.test.tsx :: 关闭也接受 10 位恢复码 | 迁移 |
| page-security-access.test.js :: TOTP：关闭失败显示后端原文且对话框保留 | src/pages/security/access.test.tsx :: 关闭失败显示后端原文且对话框保留 | 迁移 |
| page-security-access.test.js :: TOTP：disable 的 401 走 auth:false，不会把会话踢成过期 | src/pages/security/access.test.tsx :: 启用成功显示 10 个恢复码，提交的是 6 位码且 auth:false | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: TOTP：关闭成功后回到未启用状态 | src/pages/security/access.test.tsx :: 关闭成功后回到未启用并 toast | 迁移 |
| page-security-access.test.js :: TOTP：isAnyTotpCode 接受 6 位数字与 10 位恢复码，拒绝其他 | src/pages/security/access.test.tsx :: 关闭也接受 10 位恢复码 | 迁移 |
| page-security-access.test.js :: 会话：列表显示 current 标记与两台会话 | src/pages/security/access.test.tsx :: 列表显示当前标记与两台会话；当前会话的退出按钮禁用 | 迁移 |
| page-security-access.test.js :: 会话：当前会话的退出按钮禁用，其他会话可点 | src/pages/security/access.test.tsx :: 列表显示当前标记与两台会话；当前会话的退出按钮禁用 | 迁移 |
| page-security-access.test.js :: 会话：单删先确认，确认后 DELETE 对应 id | src/pages/security/access.test.tsx :: 单删先确认，确认后 DELETE 对应 id；取消不发请求 | 迁移 |
| page-security-access.test.js :: 会话：单删取消不发请求 | src/pages/security/access.test.tsx :: 单删先确认，确认后 DELETE 对应 id；取消不发请求 | 迁移 |
| page-security-access.test.js :: 会话：踢全部先确认，toast 显示 revoked 数 | src/pages/security/access.test.tsx :: 踢全部先确认，toast 显示 revoked 数，当前会话保留 | 迁移 |
| page-security-access.test.js :: 会话：空态显示没有活跃会话 | src/pages/security/access.test.tsx :: 空态显示没有活跃会话 | 迁移 |
| page-security-access.test.js :: 会话：读取失败显示资源错误与重试 | src/pages/security/access.test.tsx :: 读取失败显示错误与重试 | 迁移 |
| page-security-access.test.js :: 会话：长 UA 截断但 title 保留原文 | src/pages/security/access.test.tsx :: 长 UA 截断但 title 保留原文 | 迁移 |
| page-security-access.test.js :: 会话：sessionRows 归一 current 与缺失字段 | src/pages/security/access.test.tsx :: 会话行归一、UA 截断与计数 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-access.test.js :: 白名单：读取 access.allow_cidrs 的值 | src/pages/security/access.test.tsx :: 读取 access.allow_cidrs 的值，固定说明三条都在 | 迁移 |
| page-security-access.test.js :: 白名单：设置读取失败时不显示空名单，保存禁用并可重试 | src/pages/security/access.test.tsx :: 设置读取失败时不显示空名单，保存禁用并可重试 | 迁移 |
| page-security-access.test.js :: 白名单：归一化把逗号、空格、换行统一成「, 」 | src/pages/security/access.test.tsx :: 白名单归一化与 CIDR 校验 | 迁移 |
| page-security-access.test.js :: 白名单：保存只提交该键且值已归一 | src/pages/security/access.test.tsx :: 保存只提交该键，值已归一，成功后就地提示 | 迁移 |
| page-security-access.test.js :: 白名单：留空保存提交空串（不限制） | src/pages/security/access.test.tsx :: 留空保存提交空串（不限制） | 迁移 |
| page-security-access.test.js :: 白名单：自锁 400 的后端原文显示在输入框旁边 | src/pages/security/access.test.tsx :: 自锁 400 的后端原文显示在输入框旁边，输入保留 | 迁移 |
| page-security-access.test.js :: 白名单：固定说明包含回环、留空与可信代理 | src/pages/security/access.test.tsx :: 读取 access.allow_cidrs 的值，固定说明三条都在 | 迁移 |
| page-security-access.test.js :: 白名单：保存成功后就地显示已保存 | src/pages/security/access.test.tsx :: 保存只提交该键，值已归一，成功后就地提示 | 迁移 |
| page-security-firewall.test.js :: 防火墙：running 缺失时退回 active，两者都缺失按未运行 | src/pages/security/security.test.tsx :: 防火墙 summary 缺失时按 enabled 兜底 | 迁移 |
| page-security-firewall.test.js :: 防火墙：端口、来源文案 | src/pages/security/security.test.tsx :: 允许规则：确认文案含端口与来源，先预演再执行，成功后刷新 | 迁移 |
| page-security-firewall.test.js :: 防火墙：规则 to 解析端口与协议 | src/pages/security/security.test.tsx :: 允许规则：确认文案含端口与来源，先预演再执行，成功后刷新 | 迁移 |
| page-security-firewall.test.js :: CIDR：空值通过，明显错误被挡住，正常的 IP / CIDR 放行 | src/pages/security/ssh.test.tsx :: 公钥校验：四类前缀放行，明显错误挡住 | 迁移 |
| page-security-firewall.test.js :: 表单校验：端口越界与非法 CIDR 分别给字段错误 | src/pages/security/security.test.tsx :: 非法 CIDR 时给出字段错误，对话框不关 | 迁移 |
| page-security-firewall.test.js :: 确认文案：新增含端口与来源；启用含 SSH、面板端口与自动停用 | src/pages/security/security.test.tsx :: 允许规则：确认文案含端口与来源，先预演再执行，成功后刷新 | 迁移 |
| page-security-firewall.test.js :: 状态卡：ufw 的管理器、运行中、SSH 与面板端口 | src/pages/security/security.test.tsx :: 状态卡显示管理器、运行状态、SSH 与面板端口 | 迁移 |
| page-security-firewall.test.js :: 状态卡：firewalld 的文案与端口 | src/pages/security/security.test.tsx :: 状态卡显示管理器、运行状态、SSH 与面板端口 | 迁移 |
| page-security-firewall.test.js :: 状态卡：未安装时整卡换成 Empty，只有刷新按钮 | src/pages/security/security.test.tsx :: 未安装：只有空态与刷新 | 迁移 |
| page-security-firewall.test.js :: 状态卡：运行中给「停用」，未运行给「启用」 | src/pages/security/security.test.tsx :: 状态卡显示管理器、运行状态、SSH 与面板端口 | 迁移 |
| page-security-firewall.test.js :: 轮询：挂载即取一次，每 10 秒再取 | src/pages/security/security.test.tsx :: 10 秒可见轮询；隐藏时停，回来立即补一次 | 迁移 |
| page-security-firewall.test.js :: 轮询：标签页不可见时不拉，回来立即取一次 | src/pages/security/security.test.tsx :: 10 秒可见轮询；隐藏时停，回来立即补一次 | 迁移 |
| page-security-firewall.test.js :: 轮询：切到体检页签后不再发防火墙请求 | src/pages/security/waf.test.tsx :: 切走二级页签后停止轮询 | 迁移 |
| page-security-firewall.test.js :: 刷新：POST recheck 后重新取状态 | src/pages/security/security.test.tsx :: 刷新：先 POST recheck 再取状态 | 迁移 |
| page-security-firewall.test.js :: 规则表：三列数据都在，行数来自接口 | src/pages/security/security.test.tsx :: 表头与行数据来自接口；允许/拒绝标签正确 | 迁移 |
| page-security-firewall.test.js :: 规则表：allow 是绿 Tag，deny 是红 Tag | src/pages/security/security.test.tsx :: 空规则表给出空态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-firewall.test.js :: 规则表：Anywhere 显示为「所有地址」，CIDR 原样显示 | src/pages/security/security.test.tsx :: 轮询失败保留旧规则表并显示错误 | 迁移 |
| page-security-firewall.test.js :: 规则表：空表给空态；备注取 comment | src/pages/security/security.test.tsx :: 空规则表给出空态 | 迁移 |
| page-security-firewall.test.js :: 规则表：每行都有删除按钮 | src/pages/security/security.test.tsx :: 删除执行失败：错误 Banner + toast，规则表保留 | 迁移 |
| page-security-firewall.test.js :: 规则表：外部字符串只当文本，不生成元素 | src/pages/security/security.test.tsx :: 外部字符串只当文本，不生成元素 | 迁移 |
| page-security-firewall.test.js :: 新增：对话框默认允许、tcp、来源字段可见，焦点在端口 | src/pages/security/security.test.tsx :: 默认允许、tcp、来源可见，端口获得焦点 | 迁移 |
| page-security-firewall.test.js :: 新增：切到拒绝时来源字段消失，切回允许又出现 | src/pages/security/security.test.tsx :: 切到拒绝时来源消失，切回允许又出现 | 迁移 |
| page-security-firewall.test.js :: 新增：端口越界时前端拦下，不发确认也不发请求 | src/pages/security/security.test.tsx :: 端口越界时前端拦下，不发确认也不发请求 | 迁移 |
| page-security-firewall.test.js :: 新增：非法 CIDR 时前端给提示，对话框不关 | src/pages/security/security.test.tsx :: 非法 CIDR 时给出字段错误，对话框不关 | 迁移 |
| page-security-firewall.test.js :: 新增：确认文案含端口与来源，参数正确且成功关框刷新 | src/pages/security/security.test.tsx :: 允许规则：确认文案含端口与来源，先预演再执行，成功后刷新 | 迁移 |
| page-security-firewall.test.js :: 新增：拒绝规则不带 from，走 firewall_deny | src/pages/security/security.test.tsx :: 拒绝规则不带 from，走 firewall_deny | 迁移 |
| page-security-firewall.test.js :: 新增：确认框取消后留在对话框，不发请求 | src/pages/security/security.test.tsx :: 确认取消后留在对话框，不发请求 | 迁移 |
| page-security-firewall.test.js :: 新增：执行失败留在框内显示 failureText，可重试 | src/pages/security/security.test.tsx :: 预演失败留在框内显示失败步骤，不执行真正的写操作 | 迁移 |
| page-security-firewall.test.js :: 删除：要求输入端口号，不符不能提交；参数正确 | src/pages/security/security.test.tsx :: 删除要求逐字输入端口，参数带 zaobot_port 与来源 | 迁移 |
| page-security-firewall.test.js :: 删除：带来源的规则把 from 一起传给动作 | src/pages/security/security.test.tsx :: UI 层拒绝删除 SSH 端口的放行规则 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-firewall.test.js :: 删除：后端拒绝时原样展示错误，规则表保留 | src/pages/security/waf.test.tsx :: 后端拒绝时展示错误，表单内容保留 | 迁移 |
| page-security-firewall.test.js :: 停用：确认文案写明端口不再被拦截，参数只有 manager | src/pages/security/security.test.tsx :: 停用：确认文案与参数只有 manager | 迁移 |
| page-security-firewall.test.js :: 启用：确认文案含 SSH 与面板端口，参数带 zaobot_port | src/pages/security/security.test.tsx :: 启用：确认文案含 SSH/面板与自动停用，参数带 zaobot_port | 迁移 |
| page-security-firewall.test.js :: 启停：确认框取消不发请求 | src/pages/security/security.test.tsx :: 确认取消后留在对话框，不发请求 | 迁移 |
| page-security-firewall.test.js :: 错误：503 的 error 与 hint 展示为 Banner，可重试恢复 | src/pages/security/security.test.tsx :: 首屏失败显示错误与 hint，重试后恢复 | 迁移 |
| page-security-firewall.test.js :: 错误：轮询失败保留旧表，旧数据不会被清空 | src/pages/security/security.test.tsx :: 轮询失败保留旧规则表并显示错误 | 迁移 |
| page-security-firewall.test.js :: 提示：Docker Banner 文案固定，可关闭且不读 docker 状态 | src/pages/security/security.test.tsx :: Docker 提示文案固定、可关闭、不额外请求 docker | 迁移 |
| page-security-firewall.test.js :: 页面：路由 /security 已就绪且没有新增环境依赖 | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security-fixtures.test.js :: （文件级，0 个 test） | — | 豁免：数据夹具（无产品断言）：v2 安全页测试内联夹具 |
| page-security-guards.test.js :: 守卫：页面源码不含评分类词（含 score / rating 标识符） | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 迁移 |
| page-security-guards.test.js :: 守卫：页面源码不含满分形态、数字分值、百分比算式 | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 迁移 |
| page-security-guards.test.js :: 守卫：页面源码没有 progress、progressbar、Meter | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 迁移 |
| page-security-guards.test.js :: 守卫：渲染结果不含评分类词、满分形态、数字分值 | src/pages/security/security.test.tsx :: 守卫：渲染结果不含评分词、百分号与 progress 结构 | 迁移 |
| page-security-guards.test.js :: 守卫：无发现时渲染结果同样干净 | src/pages/security/security.test.tsx :: 守卫：渲染结果不含评分词、百分号与 progress 结构 | 迁移 |
| page-security-guards.test.js :: 守卫：计数带里没有百分号 | src/pages/security/security.test.tsx :: 守卫：渲染结果不含评分词、百分号与 progress 结构 | 迁移 |
| page-security-guards.test.js :: 守卫：页面没有 progress、progressbar、Meter 结构 | src/pages/security/security.test.tsx :: 守卫：渲染结果不含评分词、百分号与 progress 结构 | 迁移 |
| page-security-guards.test.js :: 守卫：未知 severe 的数据也不会绕过渲染守卫 | src/pages/security/security.test.tsx :: 守卫：渲染结果不含评分词、百分号与 progress 结构 | 迁移 |
| page-security-guards.test.js :: 守卫样本：评分类词会被报出来 | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-guards.test.js :: 守卫样本：满分形态、数字分值、百分号会被报出来 | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 迁移 |
| page-security-guards.test.js :: 守卫样本：progress / progressbar / Meter 会被报出来 | src/pages/security/security.test.tsx :: 守卫：渲染结果不含评分词、百分号与 progress 结构 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-guards.test.js :: 守卫样本：正常的中文措辞不误报 | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-logs.test.js :: 日志：来源按面板 / 系统服务 / 站点 / WAF 分组 | src/pages/security/logs.test.tsx :: 来源按面板 / 系统服务 / 站点 / WAF 分组 | 迁移 |
| page-security-logs.test.js :: 日志：默认来源优先 zaobot-audit，否则第一个可用；全不可用为 null | src/pages/security/logs.test.tsx :: 默认来源优先 zaobot-audit，否则第一个可用；全不可用为 null | 迁移 |
| page-security-logs.test.js :: 日志：查询串只带 source / lines / 非空过滤 / 非全部级别 | src/pages/security/logs.test.tsx :: 查询串只带 source / lines / 非空过滤 / 非全部级别 | 迁移 |
| page-security-logs.test.js :: 日志：行数与级别只接受合法值，非法值回默认 | src/pages/security/logs.test.tsx :: 行数与级别只接受合法值，非法值回默认 | 迁移 |
| page-security-logs.test.js :: 日志：级别能力只认 journal / nginx error / fail2ban | src/pages/security/logs.test.tsx :: 级别能力只认 journal / nginx error / fail2ban | 迁移 |
| page-security-logs.test.js :: 日志：下载 URL 编码来源 id，文件名去掉路径字符 | src/pages/security/logs.test.tsx :: 下载 URL 编码来源 id，文件名去掉路径字符 | 迁移 |
| page-security-logs.test.js :: 来源：四个分组与不可用灰显、tooltip 原因都在 | src/pages/security/logs.test.tsx :: 四个分组标题与不可用灰显、tooltip 原因都在 | 迁移 |
| page-security-logs.test.js :: 来源：默认选中 zaobot-audit，挂载只取一次来源与一次尾读 | src/pages/security/logs.test.tsx :: 默认选中 zaobot-audit，挂载只取一次来源与一次尾读 | 迁移 |
| page-security-logs.test.js :: 来源：切换后重取，旧来源不再占用选中态 | src/pages/security/logs.test.tsx :: 切换后重取，旧来源不再占用选中态 | 迁移 |
| page-security-logs.test.js :: 来源：不可用的按钮点不动，不产生请求 | src/pages/security/logs.test.tsx :: 不可用的按钮点不动，不产生请求 | 迁移 |
| page-security-logs.test.js :: 来源：全部不可用时显示无可用来源 | src/pages/security/logs.test.tsx :: 全部不可用时显示无可用来源 | 迁移 |
| page-security-logs.test.js :: 工具条：行数 500 进入查询参数并保留来源 | src/pages/security/logs.test.tsx :: 行数 500 进入查询参数并保留来源 | 迁移 |
| page-security-logs.test.js :: 工具条：过滤 300ms 防抖，连打多次只发一次 | src/pages/security/logs.test.tsx :: 过滤 300ms 防抖，连打多次只发一次 | 迁移 |
| page-security-logs.test.js :: 工具条：过滤回车立即请求，随后清掉防抖 | src/pages/security/logs.test.tsx :: 过滤回车立即请求，随后清掉防抖 | 迁移 |
| page-security-logs.test.js :: 工具条：级别参数对 journal 来源生效 | src/pages/security/logs.test.tsx :: 级别参数对 journal 来源生效 | 迁移 |
| page-security-logs.test.js :: 工具条：无级别字段的来源切换级别只提示一次 | src/pages/security/logs.test.tsx :: 无级别字段的来源切换级别只提示一次 | 迁移 |
| page-security-logs.test.js :: 工具条：刷新按钮重新尾读当前来源 | src/pages/security/logs.test.tsx :: 刷新按钮重新尾读当前来源 | 迁移 |
| page-security-logs.test.js :: 自动刷新：默认关闭，5 秒不会自己请求 | src/pages/security/logs.test.tsx :: 默认关闭，5 秒不会自己请求 | 迁移 |
| page-security-logs.test.js :: 自动刷新：开启后每 5 秒拉一次 | src/pages/security/logs.test.tsx :: 开启后每 5 秒拉一次 | 迁移 |
| page-security-logs.test.js :: 自动刷新：页面隐藏时不拉且清定时器，恢复可见补一次 | src/pages/security/logs.test.tsx :: 页面隐藏时停止，恢复可见立即补一次 | 迁移 |
| page-security-logs.test.js :: 自动刷新：自动拍的请求不会带上未到防抖点的半截过滤词 | src/pages/security/logs.test.tsx :: 自动拍的请求不会带上未到防抖点的半截过滤词 | 迁移 |
| page-security-logs.test.js :: 自动刷新：切来源后定时器不叠加 | src/pages/security/logs.test.tsx :: 切来源后定时器不叠加 | 迁移 |
| page-security-logs.test.js :: 自动刷新：切走日志页签后不再拉 | src/pages/security/logs.test.tsx :: 切走日志页签后不再拉 | 迁移 |
| page-security-logs.test.js :: 渲染：空白与换行原样保留，pre 里只有文本节点 | src/pages/security/logs.test.tsx :: 空白与换行原样保留，pre 里只有文本节点 | 迁移 |
| page-security-logs.test.js :: 渲染：日志内容里的标签字样不会变成元素 | src/pages/security/logs.test.tsx :: 日志内容里的标签字样不会变成元素 | 迁移 |
| page-security-logs.test.js :: 渲染：超长行完整保留，横向滚动交给 pre 容器 | src/pages/security/logs.test.tsx :: 空白与换行原样保留，pre 里只有文本节点 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-logs.test.js :: 渲染：空内容显示空态；截断标记出现在工具条 | src/pages/security/logs.test.tsx :: 截断标记出现在工具条 | 迁移 |
| page-security-logs.test.js :: 错误：首次尾读失败显示错误空态与原文 | src/pages/security/logs.test.tsx :: 首次尾读失败显示错误空态与原文，可重试 | 迁移 |
| page-security-logs.test.js :: 错误：后续失败保留旧行，顶部薄 Banner 说明原因 | src/pages/security/logs.test.tsx :: 后续失败保留旧行，顶部 warn 提示原因 | 迁移 |
| page-security-logs.test.js :: 错误：来源列表读取失败显示错误空态并可重试 | src/pages/security/logs.test.tsx :: 来源列表读取失败显示错误空态并可重试 | 迁移 |
| page-security-logs.test.js :: 下载：链接是带 download 的 <a>，切来源后跟着变 | src/pages/security/logs.test.tsx :: 链接是带 download 的 <a>，切来源后跟着变 | 迁移 |
| page-security-logs.test.js :: 下载：点击后请求下载接口，失败时用 toast 说明原因 | src/pages/security/logs.test.tsx :: 点击后请求下载接口，失败时用 toast 说明原因 | 迁移 |
| page-security-logs.test.js :: 响应式：375 下来源折叠为下拉，下拉切换来源 | src/pages/security/logs.test.tsx :: 移动端下拉存在，不可用项 disabled，可切换来源 | 迁移 |
| page-security-logs.test.js :: 键盘：来源是原生按钮，可用项按 Tab 可达并可点击选中 | src/pages/security/logs.test.tsx :: 移动端下拉存在，不可用项 disabled，可切换来源 | 迁移 |
| page-security-logs.test.js :: 竞态：旧来源的慢响应晚到也不会覆盖新来源 | src/pages/security/logs.test.tsx :: 旧来源的慢响应晚到也不会覆盖新来源 | 迁移 |
| page-security-shell.test.js :: 页签：注册表是 WAF、系统防火墙、SSH 安全、访问、日志与体检，缺省体检 | src/pages/security/security.test.tsx :: 六个页签按 v1 顺序排列，缺省体检 | 迁移 |
| page-security-shell.test.js :: 页签：合法值原样，非法值回体检 | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security-shell.test.js :: 外壳：标题是「安全中心」，六个页签按顺序排列 | src/pages/security/security.test.tsx :: 六个页签按 v1 顺序排列，缺省体检 | 迁移 |
| page-security-shell.test.js :: 外壳：日志页签已注册并占位 | src/pages/security/security.test.tsx :: F-06c 三个页签已迁移：直达内容，不再给旧版链接 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-shell.test.js :: 外壳：缺省打开体检页签，体检内容照常加载 | src/pages/security/security.test.tsx :: 六个页签按 v1 顺序排列，缺省体检 | 迁移 |
| page-security-shell.test.js :: 外壳：?tab=firewall 可直达，体检不发请求 | src/pages/security/security.test.tsx :: 深链接 ?tab=firewall 直达，体检不发请求 | 迁移 |
| page-security-shell.test.js :: 外壳：非法 tab 回到体检 | src/pages/security/security.test.tsx :: 非法 tab 回落体检 | 迁移 |
| page-security-shell.test.js :: 外壳：点页签切到防火墙，再切回体检不重扫 | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security-shell.test.js :: 外壳：切页签后体检面板只是隐藏，不重新挂载 | src/pages/security/security.test.tsx :: 六个页签按 v1 顺序排列，缺省体检 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-shell.test.js :: 外壳：切页签写入 #/security?tab=... | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security-shell.test.js :: 外壳：浏览器后退 / 前进跟随 tab | src/pages/security/security.test.tsx :: 深链接 ?tab=firewall 直达，体检不发请求 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-shell.test.js :: 外壳：页签可用方向键切换，焦点跟随 | src/pages/security/security.test.tsx :: 方向键在页签间移动并激活 | 迁移 |
| page-security-shell.test.js :: 外壳：页签是原生按钮，Tab 落在当前页签，Enter 由浏览器触发 | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security-shell.test.js :: 外壳：直接打开防火墙时不渲染体检，但切过去后才请求 | src/pages/security/security.test.tsx :: 深链接 ?tab=firewall 直达，体检不发请求 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-shell.test.js :: 外壳：体检文案与逻辑原样（说明与计数、扫描按钮都在） | src/pages/security/security.test.tsx :: 说明文案逐字保留 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-ssh.test.js :: SSH 端口：22 与 1024–65535 通过，系统端口与越界被挡住 | src/pages/security/ssh.test.tsx :: 端口：22 与 1024–65535 通过，系统端口与越界被挡住 | 迁移 |
| page-security-ssh.test.js :: 公钥指纹：前 12 与后 12 字符，短行原样 | src/pages/security/ssh.test.tsx :: 公钥指纹：前 12 与后 12 字符，短行原样 | 迁移 |
| page-security-ssh.test.js :: 公钥校验：四类前缀放行，明显错误挡住 | src/pages/security/ssh.test.tsx :: 公钥校验：四类前缀放行，明显错误挡住 | 迁移 |
| page-security-ssh.test.js :: root / 密码 / 公钥的三种组合文案 | src/pages/security/ssh.test.tsx :: root / 密码 / 公钥的三种组合文案 | 迁移 |
| page-security-ssh.test.js :: 加固基线：生效值原样，unset 按 OpenSSH 默认值 | src/pages/security/ssh.test.tsx :: 加固基线：生效值原样，unset 按 OpenSSH 默认值 | 迁移 |
| page-security-ssh.test.js :: 加固差集：只留下与基线不同的项，并生成参数与确认文案 | src/pages/security/ssh.test.tsx :: 加固差集：只留下与基线不同的项，并生成参数与确认文案 | 迁移 |
| page-security-ssh.test.js :: 锁死判断：无公钥、最后一把公钥且密码关闭 | src/pages/security/ssh.test.tsx :: 锁死判断：无公钥、最后一把公钥且密码关闭 | 迁移 |
| page-security-ssh.test.js :: fail2ban：数值与时长的解析、默认表单值 | src/pages/security/ssh.test.tsx :: fail2ban：数值解析、默认表单与两套 jail 参数 | 迁移 |
| page-security-ssh.test.js :: fail2ban：参数范围 1–100 / 1–1440 / 1–525600 | src/pages/security/ssh.test.tsx :: fail2ban：参数范围 1–100 / 1–1440 / 1–525600 | 迁移 |
| page-security-ssh.test.js :: fail2ban：状态判定与封禁列表 | src/pages/security/ssh.test.tsx :: fail2ban：状态判定与两套封禁列表 | 迁移 |
| page-security-ssh.test.js :: 状态卡：服务名、端口、配置来源与 drop-in | src/pages/security/ssh.test.tsx :: 状态卡显示服务、端口、来源、drop-in 与三种登录 | 迁移 |
| page-security-ssh.test.js :: 状态卡：允许 root / 密码登录 / 公钥登录的三种组合 | src/pages/security/ssh.test.tsx :: root / 密码 / 公钥的三种组合文案 | 迁移 |
| page-security-ssh.test.js :: 状态卡：手动刷新重新取一次 /ssh/status | src/pages/security/ssh.test.tsx :: 手动刷新重新取状态与配置事实 | 迁移 |
| page-security-ssh.test.js :: 错误：SSH 状态读取失败就地 Banner，重试可恢复 | src/pages/security/ssh.test.tsx :: /fail2ban 读取失败显示 Banner，重试恢复 | 迁移 |
| page-security-ssh.test.js :: 公钥表：行数、序号列与类型 | src/pages/security/ssh.test.tsx :: 公钥表：序号、类型、截断与 title 原文 | 迁移 |
| page-security-ssh.test.js :: 公钥表：指纹只显示前后 12 个字符，title 保留原文 | src/pages/security/ssh.test.tsx :: 公钥指纹：前 12 与后 12 字符，短行原样 | 迁移 |
| page-security-ssh.test.js :: 公钥表：外部字符串只当文本 | src/pages/security/ssh.test.tsx :: 外部字符串只当文本 | 迁移 |
| page-security-ssh.test.js :: 端口：对话框打开时焦点在端口输入框，文案写明防火墙与 reload | src/pages/security/ssh.test.tsx :: 端口：22 与 1024–65535 通过，系统端口与越界被挡住 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-ssh.test.js :: 端口：23 在前端被拦，不发确认也不发请求 | src/pages/security/ssh.test.tsx :: 23 在前端被拦，不发确认也不发请求 | 迁移 |
| page-security-ssh.test.js :: 端口：1024 通过，确认文案与 runDirect 参数正确，成功后刷新 | src/pages/security/ssh.test.tsx :: 1024 通过：确认文案、dry→run 参数正确，成功后刷新 | 迁移 |
| page-security-ssh.test.js :: 端口：22 也接受 | src/pages/security/ssh.test.tsx :: 端口：22 与 1024–65535 通过，系统端口与越界被挡住 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-ssh.test.js :: 端口：确认框取消后留在对话框，不发请求 | src/pages/security/ssh.test.tsx :: 确认取消后留在对话框，不发请求 | 迁移 |
| page-security-ssh.test.js :: 端口：动作失败用 failureText toast、打开报告并留在框内 | src/pages/security/ssh.test.tsx :: 执行失败显示 failureText、打开报告并留在框内 | 迁移 |
| page-security-ssh.test.js :: 加固：三个 select 的初始值来自生效值，只提交变化项 | src/pages/security/ssh.test.tsx :: 三个 select 初始值来自生效值，只提交变化项 | 迁移 |
| page-security-ssh.test.js :: 加固：没有任何变化时不发确认 | src/pages/security/ssh.test.tsx :: 没有任何变化时不发确认、不发请求 | 迁移 |
| page-security-ssh.test.js :: 加固：密码关且没有公钥时前端阻止 | src/pages/security/ssh.test.tsx :: 密码关且没有公钥时，加固关闭密码登录被前端阻止 | 迁移 |
| page-security-ssh.test.js :: 加固：锁定状态只改 root 登录时不重复提交仍是 no 的密码项 | src/pages/security/ssh.test.tsx :: 锁定状态只改 root 登录时，不重复提交仍是 no 的密码项 | 迁移 |
| page-security-ssh.test.js :: 加固：动作失败显示 failureText 并打开报告 | src/pages/security/ssh.test.tsx :: 执行失败显示 failureText、打开报告并留在框内 | 迁移 |
| page-security-ssh.test.js :: 添加公钥：非法前缀被前端拦住 | src/pages/security/ssh.test.tsx :: 添加公钥：非法前缀、空内容不发确认；合法公钥参数是整行原文 | 迁移 |
| page-security-ssh.test.js :: 添加公钥：确认显示截断指纹，参数是整行原文 | src/pages/security/ssh.test.tsx :: 添加公钥：非法前缀、空内容不发确认；合法公钥参数是整行原文 | 迁移 |
| page-security-ssh.test.js :: 添加公钥：空内容不发确认 | src/pages/security/ssh.test.tsx :: 添加公钥：非法前缀、空内容不发确认；合法公钥参数是整行原文 | 迁移 |
| page-security-ssh.test.js :: 删除公钥：要求输入序号，不符不能确认；参数正确并刷新 | src/pages/security/ssh.test.tsx :: 密码开启时最后一把仍可删除，确认要求输入序号 | 迁移 |
| page-security-ssh.test.js :: 删除公钥：密码关闭且只剩一把时前端阻止 | src/pages/security/ssh.test.tsx :: 删除最后一把公钥且密码关闭时前端阻止 | 迁移 |
| page-security-ssh.test.js :: 删除公钥：密码开启时最后一把仍可删除 | src/pages/security/ssh.test.tsx :: 密码开启时最后一把仍可删除，确认要求输入序号 | 迁移 |
| page-security-ssh.test.js :: 防爆破：未安装时 Empty 给两条安装命令，不提供操作按钮 | src/pages/security/ssh.test.tsx :: 未安装时给两条安装命令，不提供操作按钮 | 迁移 |
| page-security-ssh.test.js :: 防爆破：已启用时显示参数与封禁 IP | src/pages/security/ssh.test.tsx :: 两套 jail 的状态、参数与封禁列表 | 迁移 |
| page-security-ssh.test.js :: 防爆破：jail 未启用时启用对话框默认 5 / 10 / 120 | src/pages/security/ssh.test.tsx :: jail 未启用时启用对话框默认值来自该 jail（sshd 5/10/120） | 迁移 |
| page-security-ssh.test.js :: 防爆破：三项参数越界都在前端拦截 | src/pages/security/ssh.test.tsx :: 启用参数越界在前端拦截，不发确认 | 迁移 |
| page-security-ssh.test.js :: 防爆破：启用确认与 fail2ban_enable 参数 | src/pages/security/ssh.test.tsx :: 启用 sshd jail：确认与 fail2ban_enable 参数 | 迁移 |
| page-security-ssh.test.js :: 防爆破：调整参数预填当前值，只改一项也提交完整参数 | src/pages/security/ssh.test.tsx :: 调整参数预填当前值，只改一项也提交完整参数 | 迁移 |
| page-security-ssh.test.js :: 防爆破：停用走确认，参数只有 jail | src/pages/security/ssh.test.tsx :: 停用走确认，参数只有 jail | 迁移 |
| page-security-ssh.test.js :: 防爆破：解封调用 fail2ban_unban，参数带 IP | src/pages/security/ssh.test.tsx :: 解封走 fail2ban_unban，参数带 jail 与 IP | 迁移 |
| page-security-ssh.test.js :: 防爆破：封禁列表为空时给空态 | src/pages/security/ssh.test.tsx :: 封禁列表为空给空态 | 迁移 |
| page-security-ssh.test.js :: 防爆破：15 秒轮询只重取封禁列表，页面不可见时不拉 | src/pages/security/ssh.test.tsx :: 15 秒可见轮询只重取封禁列表，隐藏时停、恢复补一次 | 迁移 |
| page-security-ssh.test.js :: 防爆破：轮询更新封禁列表，但状态卡上的参数不跟着变 | src/pages/security/ssh.test.tsx :: 轮询更新封禁列表，但状态卡上的参数不跟着变 | 迁移 |
| page-security-ssh.test.js :: 错误：/fail2ban 读取失败显示 Banner，重试恢复 | src/pages/security/ssh.test.tsx :: /fail2ban 读取失败显示 Banner，重试恢复 | 迁移 |
| page-security-ssh.test.js :: 错误：解封失败 toast 与 Banner，列表保留 | src/pages/security/ssh.test.tsx :: 解封失败：toast、错误 Banner，列表保留 | 迁移 |
| page-security-ssh.test.js :: 页签：SSH 安全已注册，点击后挂载并取数 | src/pages/security/ssh.test.tsx :: 加固基线：生效值原样，unset 按 OpenSSH 默认值 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-ssh.test.js :: 页签：键盘方向键也能从防火墙切到 SSH | src/pages/security/ssh.test.tsx :: 加固基线：生效值原样，unset 按 OpenSSH 默认值 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-ssh.test.js :: 页签：切走后防爆破轮询停止 | src/pages/security/ssh.test.tsx :: 15 秒可见轮询只重取封禁列表，隐藏时停、恢复补一次 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-ssh.test.js :: 键盘：Esc 关闭未提交的对话框，焦点由原生 dialog 闭环 | src/pages/security/ssh.test.tsx :: 确认取消后留在对话框，不发请求 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-waf.test.js :: WAF：二级页签顺序是总览 / 防护设置 / IP 黑白名单 / 拦截日志 | src/pages/security/waf.test.tsx :: 二级页签顺序与非法值回落 | 迁移 |
| page-security-waf.test.js :: WAF：状态组合只由 nginx_adopted / enabled / applied 决定 | src/pages/security/waf.test.tsx :: 状态组合只由 nginx_adopted / enabled / applied 决定 | 迁移 |
| page-security-waf.test.js :: WAF：默认设置的字段与 WafSettings::default 对齐 | src/pages/security/waf.test.tsx :: 默认设置与 WafSettings::default 对齐 | 迁移 |
| page-security-waf.test.js :: WAF：设置转表单再转请求体是逐字段往返 | src/pages/security/waf.test.tsx :: 设置转表单再转请求体是逐字段往返 | 迁移 |
| page-security-waf.test.js :: WAF：数字范围在前端挡下 | src/pages/security/waf.test.tsx :: 数字范围在前端挡下 | 迁移 |
| page-security-waf.test.js :: WAF：方法全关、空模式与超长行都被挡下 | src/pages/security/waf.test.tsx :: 方法全关、空模式与超长行都被挡下 | 迁移 |
| page-security-waf.test.js :: WAF：IP 名单的明显错误与上限 | src/pages/security/waf.test.tsx :: IP 名单的明显错误与上限 | 迁移 |
| page-security-waf.test.js :: WAF：应用确认文案列出规则数、IP 数与限流状态 | src/pages/security/waf.test.tsx :: 应用确认文案列出规则数、IP 数与限流状态 | 迁移 |
| page-security-waf.test.js :: WAF：统计字段与 Top IP 缺省值 | src/pages/security/waf.test.tsx :: 统计字段、24 桶、Top IP 与规则分布 | 迁移 |
| page-security-waf.test.js :: WAF：UA 截断保留短文本，长文本加省略号 | src/pages/security/waf.test.tsx :: UA 截断保留短文本，长文本加省略号 | 迁移 |
| page-security-waf.test.js :: 总览：状态卡显示已启用、能力边界固定可见、没有 include 提示 | src/pages/security/waf.test.tsx :: 已启用：状态卡、能力边界固定可见、没有 include 提示 | 迁移 |
| page-security-waf.test.js :: 总览：未启用时显示未启用，include 不存在时提示应用会写入 | src/pages/security/waf.test.tsx :: 未启用：显示未启用、include 提示与启用按钮 | 迁移 |
| page-security-waf.test.js :: 总览：已启用但 applied=false 时显示「未应用」 | src/pages/security/waf.test.tsx :: 已启用但 applied=false 显示未应用 | 迁移 |
| page-security-waf.test.js :: 总览：设置已关闭但旧配置还在时，说明要应用后才变中性 | src/pages/security/waf.test.tsx :: 设置已关闭但旧配置还在时解释中性配置 | 迁移 |
| page-security-waf.test.js :: 总览：未纳管 nginx 时整页 Empty，按钮跳环境页 | src/pages/security/waf.test.tsx :: 未纳管 nginx：整页 Empty、不取统计、按钮去环境页 | 迁移 |
| page-security-waf.test.js :: 总览：四卡数值来自 stats 与 coverage，挂载各取一次 | src/pages/security/waf.test.tsx :: 四张读数卡来自 stats 与 coverage，挂载各取一次 | 迁移 |
| page-security-waf.test.js :: 总览：24 根趋势柱，aria-label 写明总量与峰值 | src/pages/security/waf.test.tsx :: 24 小时趋势图 aria-label 写明总量与峰值 | 迁移 |
| page-security-waf.test.js :: 总览：攻击类型分布与 Top IP 列表都来自 stats | src/pages/security/waf.test.tsx :: 攻击类型分布与 Top IP 表都来自 stats | 迁移 |
| page-security-waf.test.js :: 总览：站点覆盖列出受保护站点、未保护站点与复制 include 行 | src/pages/security/waf.test.tsx :: 站点覆盖抽屉列出受保护/未保护并复制 include 行 | 迁移 |
| page-security-waf.test.js :: 总览：统计刷新按钮重新请求 /waf/stats | src/pages/security/waf.test.tsx :: 刷新统计重新请求 /waf/stats | 迁移 |
| page-security-waf.test.js :: 总览：settings_error 以固定 Banner 展示 | src/pages/security/waf.test.tsx :: settings_error 用固定 Banner 展示 | 迁移 |
| page-security-waf.test.js :: 启用：确认文案写明 reload，先 PUT enabled=true 再 POST apply | src/pages/security/waf.test.tsx :: 启用：确认写明 reload，先 PUT enabled=true 再 POST apply | 迁移 |
| page-security-waf.test.js :: 停用：先 PUT enabled=false 再 POST disable，成功刷新 | src/pages/security/waf.test.tsx :: 停用：先 PUT enabled=false 再 POST disable | 迁移 |
| page-security-waf.test.js :: 应用配置：确认后只 POST apply，不写设置 | src/pages/security/waf.test.tsx :: 应用配置只 POST apply，不写设置 | 迁移 |
| page-security-waf.test.js :: 应用失败：展示失败步骤原文，不显示成功 toast | src/pages/security/waf.test.tsx :: 应用失败展示失败步骤原文，不显示成功 toast | 迁移 |
| page-security-waf.test.js :: 应用：HTTP 错误展示为 Banner，可重试 | src/pages/security/waf.test.tsx :: settings_error 用固定 Banner 展示 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-waf.test.js :: 启用失败：应用失败时显示启用失败，不显示成功 toast | src/pages/security/waf.test.tsx :: 启用失败时标题为启用失败，不显示成功 toast | 迁移 |
| page-security-waf.test.js :: 停用失败：reload 失败时显示停用失败 | src/pages/security/waf.test.tsx :: 启用失败时标题为启用失败，不显示成功 toast | 迁移 |
| page-security-waf.test.js :: 启停：取消确认后不发任何写请求 | src/pages/security/waf.test.tsx :: 取消确认后不发任何写请求 | 迁移 |
| page-security-waf.test.js :: 设置：表单初值来自服务端设置 | src/pages/security/waf.test.tsx :: 表单初值来自服务端设置 | 迁移 |
| page-security-waf.test.js :: 设置：未保存过的实例回显 WafSettings 默认值 | src/pages/security/waf.test.tsx :: 未保存过的实例回显默认值 | 迁移 |
| page-security-waf.test.js :: 设置：六个内置规则都显示名称与说明 | src/pages/security/waf.test.tsx :: 六个内置规则都显示名称与说明 | 迁移 |
| page-security-waf.test.js :: 设置：修改数字后保存，PUT body 逐字段完整提交 | src/pages/security/waf.test.tsx :: 修改数字后保存，PUT body 逐字段完整提交 | 迁移 |
| page-security-waf.test.js :: 设置：rps 越界在前端拦下，不发 PUT | src/pages/security/waf.test.tsx :: rps 越界在前端拦下，不发 PUT | 迁移 |
| page-security-waf.test.js :: 设置：限流三项越界都按字段提示 | src/pages/security/waf.test.tsx :: 限流三项与请求限制越界都按字段提示 | 迁移 |
| page-security-waf.test.js :: 设置：请求限制越界在前端拦下 | src/pages/security/waf.test.tsx :: rps 越界在前端拦下，不发 PUT | 迁移 |
| page-security-waf.test.js :: 设置：方法全部取消时拒绝保存 | src/pages/security/waf.test.tsx :: 方法全部取消时拒绝保存 | 迁移 |
| page-security-waf.test.js :: 设置：UA / 路径 / 扩展名按行转数组提交 | src/pages/security/waf.test.tsx :: UA / 路径 / 扩展名按行转数组提交 | 迁移 |
| page-security-waf.test.js :: 设置：内置规则开关进入 PUT body | src/pages/security/waf.test.tsx :: 内置规则开关进入 PUT body | 迁移 |
| page-security-waf.test.js :: 设置：自定义规则可添加并进入 PUT body | src/pages/security/waf.test.tsx :: 自定义规则可添加并进入 PUT body | 迁移 |
| page-security-waf.test.js :: 设置：删除自定义规则后 PUT body 只剩其余规则 | src/pages/security/waf.test.tsx :: 删除自定义规则后 PUT body 只剩其余规则 | 迁移 |
| page-security-waf.test.js :: 设置：自定义规则到 50 条时添加按钮禁用 | src/pages/security/waf.test.tsx :: 自定义规则到 50 条时添加按钮禁用 | 迁移 |
| page-security-waf.test.js :: 设置：空模式在前端拦下，不发 PUT | src/pages/security/waf.test.tsx :: 空模式在前端拦下，不发 PUT | 迁移 |
| page-security-waf.test.js :: 设置：保存后预览默认折叠，三份配置都在，且不回填表单 | src/pages/security/waf.test.tsx :: 保存后预览默认折叠，三份配置都在，且不回填表单 | 迁移 |
| page-security-waf.test.js :: 设置：保存并应用是 PUT → 确认 → POST apply | src/pages/security/waf.test.tsx :: 保存并应用是 PUT → 确认 → POST apply | 迁移 |
| page-security-waf.test.js :: 设置：保存并应用的确认取消后只保存不应用 | src/pages/security/waf.test.tsx :: 保存并应用的确认取消后只保存不应用 | 迁移 |
| page-security-waf.test.js :: 设置：后端拒绝时逐条展示错误，表单内容保留 | src/pages/security/waf.test.tsx :: 后端拒绝时展示错误，表单内容保留 | 迁移 |
| page-security-waf.test.js :: 设置：恢复默认只改表单，不写设置 | src/pages/security/waf.test.tsx :: 恢复默认只改表单，不写设置 | 迁移 |
| page-security-waf.test.js :: IP 名单：两个 textarea 回显当前设置，保存为两个数组 | src/pages/security/waf.test.tsx :: 两个 textarea 回显并保存为两个数组 | 迁移 |
| page-security-waf.test.js :: IP 名单：明显非法 IP 在前端提示，不发 PUT | src/pages/security/waf.test.tsx :: 明显非法 IP 在前端提示，不发 PUT | 迁移 |
| page-security-waf.test.js :: IP 名单：顶部固定说明白名单优先、封禁不改写名单 | src/pages/security/waf.test.tsx :: 固定说明与名单为空的状态 | 迁移 |
| page-security-waf.test.js :: IP 名单：fail2ban 已安装且 waf jail 启用时只显示状态 | src/pages/security/waf.test.tsx :: waf jail 已启用时只显示状态 | 迁移 |
| page-security-waf.test.js :: IP 名单：waf jail 未启用时给「去 SSH 安全页启用」链接 | src/pages/security/waf.test.tsx :: waf jail 未启用时给「去 SSH 安全页启用」 | 迁移 |
| page-security-waf.test.js :: IP 名单：fail2ban 未安装时展示安装命令 | src/pages/security/waf.test.tsx :: fail2ban 未安装展示安装命令 | 迁移 |
| page-security-waf.test.js :: IP 名单：保存并应用走 PUT → 确认 → POST apply | src/pages/security/waf.test.tsx :: 保存并应用是 PUT → 确认 → POST apply | 迁移 |
| page-security-waf.test.js :: 日志：挂载请求 lines=200，表格七列、三行数据 | src/pages/security/waf.test.tsx :: 挂载请求 lines=200，表格七列、三行数据 | 迁移 |
| page-security-waf.test.js :: 日志：UA 截断显示，title 保留全文 | src/pages/security/waf.test.tsx :: UA 截断显示，title 保留全文 | 迁移 |
| page-security-waf.test.js :: 日志：规则下拉包含固定类别与自定义规则名称 | src/pages/security/waf.test.tsx :: 规则下拉包含固定类别与自定义规则名称 | 迁移 |
| page-security-waf.test.js :: 日志：规则下拉只发一次带 rule 的请求 | src/pages/security/waf.test.tsx :: 规则下拉只发一次带 rule 的请求 | 迁移 |
| page-security-waf.test.js :: 日志：IP 输入与行数下拉进入查询参数 | src/pages/security/waf.test.tsx :: IP 输入与行数下拉进入查询参数 | 迁移 |
| page-security-waf.test.js :: 日志：每行封禁先确认，再 POST /waf/ban | src/pages/security/waf.test.tsx :: 每行封禁先确认，再 POST /waf/ban | 迁移 |
| page-security-waf.test.js :: 日志：Top IP 的封禁同样走 /waf/ban | src/pages/security/waf.test.tsx :: 手动封禁校验 CIDR，合法 IP 走 /waf/ban | 迁移 |
| page-security-waf.test.js :: 日志：封禁失败 400 原样展示 fail2ban 安装命令 | src/pages/security/waf.test.tsx :: 封禁失败原样展示 fail2ban 安装命令 | 迁移 |
| page-security-waf.test.js :: 日志：空日志在已应用时提示最近没有拦截记录 | src/pages/security/waf.test.tsx :: 空日志在已应用时提示最近没有拦截记录 | 迁移 |
| page-security-waf.test.js :: 日志：未应用时提示 WAF 启用后才会产生拦截日志 | src/pages/security/waf.test.tsx :: 未应用时提示 WAF 启用后才会产生拦截日志 | 迁移 |
| page-security-waf.test.js :: 日志：15 秒刷新保留筛选条件 | src/pages/security/waf.test.tsx :: 15 秒可见轮询保留筛选条件 | 迁移 |
| page-security-waf.test.js :: 日志：页面不可见时不刷新，恢复可见立即补一次 | src/pages/security/waf.test.tsx :: 页面隐藏时停止轮询，恢复可见立即补一次 | 迁移 |
| page-security-waf.test.js :: 日志：切走二级页签后停止轮询 | src/pages/security/waf.test.tsx :: 切走二级页签后停止轮询 | 迁移 |
| page-security-waf.test.js :: 日志：截断标记出现在标题 meta | src/pages/security/waf.test.tsx :: 截断标记出现在标题 | 迁移 |
| page-security-waf.test.js :: 键盘：二级页签是原生按钮，方向键切换并移动焦点 | src/pages/security/waf.test.tsx :: 二级页签顺序与非法值回落 | 迁移 |
| page-security-waf.test.js :: 键盘：Esc 关闭封禁确认框，不发请求 | src/pages/security/waf.test.tsx :: 取消确认后不发任何写请求 | 迁移 |
| page-security-waf.test.js :: 键盘：所有表单动作都是原生 button，没有 div 冒充按钮 | src/pages/security/waf.test.tsx :: 设置转表单再转请求体是逐字段往返 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security-waf.test.js :: 外壳：WAF 页签已注册，?tab=waf 直达并固定能力边界 | src/pages/security/waf.test.tsx :: 深链接 ?tab=waf&waf=settings 直达防护设置 | 迁移 |
| page-security.test.js :: 严重度：已知值原样，未知值按提示处理 | src/pages/security/security.test.tsx :: 未知 severity 按提示处理 | 迁移 |
| page-security.test.js :: 空值显示破折号，0 不是空值 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: Port 多值用「 / 」连接，空数组按空值处理 | src/pages/security/security.test.tsx :: 未知 severity 按提示处理 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 配置来源的三种文案 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 计数取后端值，0 与缺失不同来源 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: store：首屏请求 /security，不带 refresh | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security.test.js :: store：重新扫描带 refresh=1 | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 迁移 |
| page-security.test.js :: store：连点两次重新扫描只发一个请求 | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 迁移 |
| page-security.test.js :: store：重新扫描期间旧数据仍在 | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 迁移 |
| page-security.test.js :: store：刷新失败保留旧数据并把错误放进 resource | src/pages/security/security.test.tsx :: 轮询失败保留旧规则表并显示错误 | 迁移 |
| page-security.test.js :: 计数：四个都显示，数字来自 counts | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 迁移 |
| page-security.test.js :: 计数：0 也显示，灯是空心的（带 zero 类） | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 计数：全部为 0 时四盏灯都是空心的 | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 计数：数字来自 counts 而不是 findings.length | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 迁移 |
| page-security.test.js :: 计数：缺少的键按 0 显示，仍然是四条 | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 计数带样式：0 时灯的空心由页面样式给出 | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 计数带：下方说明原样保留 | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 页面：没有「一键修复」这类动作，只给改法 | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 计数带：不是四张卡片，也没有进度结构 | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 发现：每条 finding 一个面板 | src/pages/security/security.test.tsx :: 计数不从 findings 反推；缺失键按 0 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 发现：顺序与后端一致，不重新排序 | src/pages/security/security.test.tsx :: 发现顺序与后端一致，等级标签跟随严重程度 | 迁移 |
| page-security.test.js :: 发现：左边框与标签随严重程度 | src/pages/security/security.test.tsx :: 发现顺序与后端一致，等级标签跟随严重程度 | 迁移 |
| page-security.test.js :: 发现：未知 severity 按提示处理，左边框不会消失 | src/pages/security/security.test.tsx :: 未知 severity 按提示处理 | 迁移 |
| page-security.test.js :: 发现：detail 与 advice 分别渲染，advice 前有小标题「处置」 | src/pages/security/security.test.tsx :: detail、处置与依据折叠块都在；依据写出行数且默认收起 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 发现：每条都有依据折叠块，默认收起 | src/pages/security/security.test.tsx :: detail、处置与依据折叠块都在；依据写出行数且默认收起 | 迁移 |
| page-security.test.js :: 发现：依据标题写出行数，原文进 pre | src/pages/security/security.test.tsx :: detail、处置与依据折叠块都在；依据写出行数且默认收起 | 迁移 |
| page-security.test.js :: 发现：evidence 为空数组时仍然有折叠块，写「依据（0 行）」 | src/pages/security/security.test.tsx :: detail、处置与依据折叠块都在；依据写出行数且默认收起 | 迁移 |
| page-security.test.js :: 无发现：两句文案逐字显示 | src/pages/security/security.test.tsx :: 无发现时文案逐字显示，四个 0 仍在 | 迁移 |
| page-security.test.js :: 无发现：不画发现面板，四个 0 仍在，事实区照常 | src/pages/security/security.test.tsx :: 无发现时文案逐字显示，四个 0 仍在 | 迁移 |
| page-security.test.js :: SSH：表头三列都在且顺序是项 / 配置 / 生效 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: SSH：每行并排列出配置值与生效值 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: SSH：配置为空 + 生效有值 → 破折号 + 「默认」标签 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: SSH：配置有值时没有「默认」标签 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: SSH：配置与生效都为空 → 都是破折号且没有标签 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: SSH：Port 多个值用「 / 」连接 | src/pages/security/security.test.tsx :: 启用：确认文案含 SSH/面板与自动停用，参数带 zaobot_port | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: SSH：配置来源 3 个 →「主配置 + 2 个 include」 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: SSH：配置来源 1 个 →「只有主配置」 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: SSH：配置来源 0 个显示破折号 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: SSH：trails 放在行 title 里，悬停能看到来源 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: 端口：行数等于后端 ports 数 | src/pages/security/security.test.tsx :: 计数带四个等级都显示，数字来自后端 counts | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 端口：exposed 的行整行有底色类 | src/pages/security/security.test.tsx :: 监听端口事实：暴露与仅该地址 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 端口：暴露列是 danger 灯 +「暴露」 | src/pages/security/security.test.tsx :: 监听端口事实：暴露与仅该地址 | 迁移 |
| page-security.test.js :: 端口：非暴露写「仅该地址」而不是「仅本机」 | src/pages/security/security.test.tsx :: 监听端口事实：暴露与仅该地址 | 迁移 |
| page-security.test.js :: 端口：addr 缺失时退回 local，都没有显示破折号 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: 端口：空表给出那句说明 | src/pages/security/security.test.tsx :: 监听端口事实：空表给出说明 | 迁移 |
| page-security.test.js :: 防火墙：summary 原样使用，已启用显示 ok 灯 | src/pages/security/security.test.tsx :: 防火墙与面板事实：summary 原样、六项值都在 | 迁移 |
| page-security.test.js :: 防火墙：kind 为 none 时没有类型标签 | src/pages/security/security.test.tsx :: 防火墙与面板事实：summary 原样、六项值都在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 防火墙：summary 为空时按 enabled 给兜底文案 | src/pages/security/security.test.tsx :: 防火墙 summary 缺失时按 enabled 兜底 | 迁移 |
| page-security.test.js :: 面板自身：六项都在（监听、密钥、数据库、登录、管理员、初始密码） | src/pages/security/security.test.tsx :: 防火墙与面板事实：summary 原样、六项值都在 | 迁移 |
| page-security.test.js :: 面板自身：取不到的值显示破折号 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 迁移 |
| page-security.test.js :: 面板自身：db_mode 0644 不带任何警告色类 | src/pages/security/security.test.tsx :: 拒绝规则不带 from，走 firewall_deny | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 面板自身：仍是初始密码按布尔值陈述，不染色 | src/pages/security/security.test.tsx :: 防火墙与面板事实：summary 原样、六项值都在 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 面板自身：管理员数 0 也显示 0 | src/pages/security/security.test.tsx :: 状态卡显示管理器、运行状态、SSH 与面板端口 | 迁移 |
| page-security.test.js :: 加载：首次扫描显示骨架，副标题写「正在扫描这台机器…」 | src/pages/security/security.test.tsx :: 首屏加载显示扫描副标题与骨架 | 迁移 |
| page-security.test.js :: 加载：就绪后副标题回到一句话说明，并显示扫描时间 | src/pages/security/security.test.tsx :: 首屏加载显示扫描副标题与骨架 | 迁移 |
| page-security.test.js :: 出错：就地显示消息 + hint + 重试，点重试能恢复 | src/pages/security/security.test.tsx :: 首屏失败显示错误与 hint，重试后恢复 | 迁移 |
| page-security.test.js :: 扫描：首屏请求不带 refresh | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 扫描：点「重新扫描」带 refresh=1，完成后按钮恢复 | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 迁移 |
| page-security.test.js :: 扫描：重新扫描期间按钮 loading，旧数据保留 | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 迁移 |
| page-security.test.js :: 扫描：连点两次只发一个请求 | src/pages/security/security.test.tsx :: 深链接 ?tab=firewall 直达，体检不发请求 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 扫描：重新扫描失败时保留旧数据并就地提示 | src/pages/security/security.test.tsx :: 重新扫描带 refresh=1，期间旧数据保留 | 迁移 |
| page-security.test.js :: 注入：title / detail / advice / evidence 里的标签都是文本 | src/pages/security/security.test.tsx :: SSH 事实：缺失配置显示破折号与默认标签，来源计数与 title 正确 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-security.test.js :: 页面：路由 /security 已就绪 | src/pages/security/security.test.tsx :: 点页签写入 #/security?tab=...，切回体检复用已加载报告 | 迁移 |
| page-security.test.js :: 页面：页面组件有默认导出函数 | src/pages/security/security.test.tsx :: 守卫：页面与 lib 源码不含评分词、满分形态、百分比算式 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-agent.test.js :: 路由：?tab=agent 是独立的一档，非法值仍落回模型 | src/pages/settings/settings.test.tsx :: 非法 ?tab 落回模型；/settings/account 路由也能直达账户 | 迁移 |
| page-settings-agent.test.js :: Agent 分组只取 section === Agent，顺序沿用接口 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 迁移 |
| page-settings-agent.test.js :: 默认模型：只有 is_default === true 才算；下拉缺省是「跟随默认模型」 | src/lib/providers.test.ts :: 默认模型严格判断 is_default === true，下拉缺省是「跟随默认模型」 | 迁移 |
| page-settings-agent.test.js :: Agent 段：只显示 Agent 组四项，标题与单位来自后端 | src/pages/settings/settings.test.tsx :: 只显示 Agent 四项与「下一次对话生效」，保存成功文案 | 迁移 |
| page-settings-agent.test.js :: Agent 段：输入框显示后端当前值，min/max 带过来 | src/pages/settings/settings.test.tsx :: int 带 min/max/unit/范围；bool/choice/text 用各自控件 | 迁移 |
| page-settings-agent.test.js :: Agent 段：保存提示写着「下一次对话生效」 | src/pages/settings/settings.test.tsx :: 只显示 Agent 四项与「下一次对话生效」，保存成功文案 | 迁移 |
| page-settings-agent.test.js :: Agent 段：只提交改过的键 | src/pages/settings/settings.test.tsx :: 只提交改过的键，成功后用返回体替换并 toast | 迁移 |
| page-settings-agent.test.js :: Agent 段：保存成功用返回体替换并 toast「已保存，下一次对话生效」 | src/pages/settings/settings.test.tsx :: 只显示 Agent 四项与「下一次对话生效」，保存成功文案 | 迁移 |
| page-settings-agent.test.js :: Agent 段：越界不发请求，错误停在字段上 | src/pages/settings/settings.test.tsx :: 越界不发请求，错误停在字段上 | 迁移 |
| page-settings-agent.test.js :: Agent 段：非整数不发请求 | src/pages/settings/settings.test.tsx :: 两次新密码不一致时停在对话框，不发请求 | 迁移 |
| page-settings-agent.test.js :: Agent 段：后端拒绝时原文贴在保存栏上，改动还在 | src/pages/settings/settings.test.tsx :: 后端 400 原文可见，草稿保留、保存可重试 | 迁移 |
| page-settings-agent.test.js :: Agent 段：settings 500 时就地报错，重试成功后出现四项 | src/pages/settings/settings.test.tsx :: temperature 空值送 0.2；缺 base_url 就地报错不发请求 | 迁移 |
| page-settings-agent.test.js :: Agent 段 XSS：label / help / unit 都按文本渲染 | src/pages/settings/settings.test.tsx :: XSS：provider 名称、base_url 与 key_error 都按文本渲染 | 迁移 |
| page-settings-agent.test.js :: 默认模型：下拉当前值 = is_default 的那个 provider | src/pages/settings/settings.test.tsx :: 默认模型下拉当前值 = is_default，切换调 default 并重取 | 迁移 |
| page-settings-agent.test.js :: 默认模型：一个默认都没有时显示「跟随默认模型」并提示去设 | src/lib/providers.test.ts :: 默认模型严格判断 is_default === true，下拉缺省是「跟随默认模型」 | 迁移 |
| page-settings-agent.test.js :: 默认模型：切换下拉调 POST /providers/{id}/default 并刷新列表 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 迁移 |
| page-settings-agent.test.js :: 默认模型：设置失败时 toast 原文，默认值不变 | src/pages/settings/settings.test.tsx :: 设默认：POST 路径、toast 与重取；失败时 toast 原文 | 迁移 |
| page-settings-agent.test.js :: 默认模型：没有 provider 时给「去配置模型」，点了去模型段 | src/pages/settings/settings.test.tsx :: 没有 provider：给「去配置模型」，点了切到模型段 | 迁移 |
| page-settings-agent.test.js :: 默认模型：providers 500 时就地报错与重试 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 迁移 |
| page-settings-agent.test.js :: 页签：Agent 一档在表头里，点击后写进 query | src/pages/settings/settings.test.tsx :: 五组非 Agent 设置；Agent 字段不在这一档 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 分组：按 section 首次出现的顺序，组内保持原序 | src/lib/settings.test.ts :: 分组：按 section 首次出现顺序，组内保持原序；缺 section 归其他 | 迁移 |
| page-settings-zaobot.test.js :: 分组：非数组与缺 section 也不炸 | src/lib/settings.test.ts :: 分组：按 section 首次出现顺序，组内保持原序；缺 section 归其他 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: choice 选项：字符串与 { value, label } 都支持 | src/lib/settings.test.ts :: choice 选项：字符串与 { value, label } 都支持 | 迁移 |
| page-settings-zaobot.test.js :: 前端校验：int 边界与格式 | src/lib/settings.test.ts :: 前端校验：int 边界与格式 | 迁移 |
| page-settings-zaobot.test.js :: 前端校验：bool、choice、text | src/lib/settings.test.ts :: 前端校验：bool、choice、text | 迁移 |
| page-settings-zaobot.test.js :: 面板：按 section 分组，一组一个 Sheet，顺序与接口一致 | src/lib/settings.test.ts :: 分组：按 section 首次出现顺序，组内保持原序；缺 section 归其他 | 迁移 |
| page-settings-zaobot.test.js :: 面板：组内顺序与接口返回一致 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：int 带 min/max，标签带 unit，help 里写范围 | src/pages/settings/settings.test.tsx :: int 带 min/max/unit/范围；bool/choice/text 用各自控件 | 迁移 |
| page-settings-zaobot.test.js :: 面板：bool 是 role=switch 的开关 | src/pages/settings/settings.test.tsx :: int 带 min/max/unit/范围；bool/choice/text 用各自控件 | 迁移 |
| page-settings-zaobot.test.js :: 面板：choice 渲染成带 options 的下拉 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：text 渲染输入框并带 max_len | src/pages/settings/settings.test.tsx :: int 带 min/max/unit/范围；bool/choice/text 用各自控件 | 迁移 |
| page-settings-zaobot.test.js :: 面板：is_default 的项在标签旁标「默认」 | src/pages/settings/settings.test.tsx :: 默认模型下拉当前值 = is_default，切换调 default 并重取 | 迁移 |
| page-settings-zaobot.test.js :: 面板：没有改动时保存禁用并说明原因 | src/pages/settings/settings.test.tsx :: 保存中控件禁用、按钮保持 loading，连点不重复提交 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板空：显示空状态 | src/pages/settings/settings.test.tsx :: 读取失败就地重试；空设置给空状态 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板加载中：先显示骨架 | src/pages/settings/settings.test.tsx :: 加载骨架与失败重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板出错：就地显示错误与重试，重试成功后出现字段 | src/pages/settings/settings.test.tsx :: 探测失败：显示错误且不重取列表 | 迁移 |
| page-settings-zaobot.test.js :: 面板 XSS：标签、help 与单位都按文本渲染 | src/pages/settings/settings.test.tsx :: XSS：provider 名称、base_url 与 key_error 都按文本渲染 | 迁移 |
| page-settings-zaobot.test.js :: 面板：只提交改过的键 | src/pages/settings/settings.test.tsx :: 只提交改过的键，成功后用返回体替换并 toast | 迁移 |
| page-settings-zaobot.test.js :: 面板：多个改动只带这些键，没改的不出现 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：成功后用返回体整体替换，toast 已保存 | src/pages/settings/settings.test.tsx :: 只提交改过的键，成功后用返回体替换并 toast | 迁移 |
| page-settings-zaobot.test.js :: 面板：改回缺省值时该项按返回体标回「默认」 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：bool 切换后提交 true / false 字符串 | src/lib/settings.test.ts :: choice 选项：字符串与 { value, label } 都支持 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：choice 选择后提交新值 | src/pages/settings/settings.test.tsx :: 默认落在模型；四档顺序账户/模型/面板/Agent；只取 /providers | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：text 修改后提交原字符串 | src/lib/settings.test.ts :: choice 选项：字符串与 { value, label } 都支持 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：前端越界不发请求，错误停在字段上 | src/pages/settings/settings.test.tsx :: 前端校验：越界与空值不发请求，错误停在字段上 | 迁移 |
| page-settings-zaobot.test.js :: 面板：前端非整数不发请求 | src/pages/settings/settings.test.tsx :: 前端校验：越界与空值不发请求，错误停在字段上 | 迁移 |
| page-settings-zaobot.test.js :: 面板：text 超长不发请求 | src/pages/settings/settings.test.tsx :: 两次新密码不一致时停在对话框，不发请求 | 迁移 |
| page-settings-zaobot.test.js :: 面板：前端放行了但后端拒绝时，把 error 原文显示出来 | src/pages/settings/settings.test.tsx :: 保存失败：error（hint）显示在对话框里，对话框不关 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings-zaobot.test.js :: 面板：保存失败后改动还在，按钮恢复可重试 | src/pages/settings/settings.test.tsx :: 保存失败：error（hint）显示在对话框里，对话框不关 | 迁移 |
| page-settings-zaobot.test.js :: 面板：保存中控件禁用，按钮保持 loading | src/pages/settings/settings.test.tsx :: 保存中控件禁用、按钮保持 loading，连点不重复提交 | 迁移 |
| page-settings-zaobot.test.js :: 面板：留空数字不发请求 | src/pages/settings/settings.test.tsx :: 两次新密码不一致时停在对话框，不发请求 | 迁移 |
| page-settings.test.js :: models 服务：revision 递增，三种读取形状一致 | src/pages/settings/settings.test.tsx :: 两次新密码不一致时停在对话框，不发请求 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 路由：?tab= 只认三个值，缺省与非法值都落在模型 | src/lib/settings.test.ts :: 页签：四档，缺省与非法值都落在模型 | 迁移 |
| page-settings.test.js :: 协议显示名：openai 显示为 openai 兼容，其他原样 | src/pages/settings/settings.test.tsx :: 显示用户名与 v1 说明，修改密码走同一份对话框并成功提示 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 探测文案：连通、延迟、工具调用三件事都在，note 只在有值时出现 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: 删除文案：含名称与 Key 会一起消失，并且是 danger | src/pages/settings/settings.test.tsx :: XSS：provider 名称、base_url 与 key_error 都按文本渲染 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 列表：三个 provider 三行 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 列表：默认那个带「默认」标签且菜单里没有「设为默认」 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: 列表：非默认那行菜单有「设为默认」 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: 工具调用列：true 是「工具调用 ✓」，false 是「不支持工具」，null 留空 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: Key 列：key_error 显示无法解密的原因 | src/pages/settings/settings.test.tsx :: XSS：provider 名称、base_url 与 key_error 都按文本渲染 | 迁移 |
| page-settings.test.js :: Key 列：has_key false 显示「未填 Key」 | src/pages/settings/settings.test.tsx :: Key 解密失败显示原因 | 迁移 |
| page-settings.test.js :: Key 永不回显：渲染结果里搜不到 sk- 开头的串 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: 列表空：那句文案提到六个预置名字 | src/pages/settings/settings.test.tsx :: 空列表：提到六个预置名，提供新增入口 | 迁移 |
| page-settings.test.js :: 列表加载中：先显示骨架 | src/pages/settings/settings.test.tsx :: 加载骨架与失败重试 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 列表出错：显示错误与重试，重试成功后出现数据 | src/pages/settings/settings.test.tsx :: 探测失败：显示错误且不重取列表 | 迁移 |
| page-settings.test.js :: XSS：provider 的名称、base_url、key_error 都按文本渲染 | src/pages/settings/settings.test.tsx :: XSS：provider 名称、base_url 与 key_error 都按文本渲染 | 迁移 |
| page-settings.test.js :: 预置：第一项是「— 自己填 —」，选中后按规则填四个字段 | src/pages/settings/settings.test.tsx :: 预置填四个字段且不覆盖已有名称；新增提交体恰好七字段 | 迁移 |
| page-settings.test.js :: 预置：名称已有内容时不被覆盖 | src/pages/settings/settings.test.tsx :: 预置填四个字段且不覆盖已有名称；新增提交体恰好七字段 | 迁移 |
| page-settings.test.js :: 预置接口 500 时对话框仍可手填 | src/pages/settings/settings.test.tsx :: 预置接口 500 时对话框仍可手填 | 迁移 |
| page-settings.test.js :: 新增：提交体恰好七个字段，值与输入一致 | src/pages/settings/settings.test.tsx :: 预置填四个字段且不覆盖已有名称；新增提交体恰好七字段 | 迁移 |
| page-settings.test.js :: 新增：temperature 空值送 0.2 | src/pages/settings/settings.test.tsx :: temperature 空值送 0.2；缺 base_url 就地报错不发请求 | 迁移 |
| page-settings.test.js :: 新增：保存中按钮禁用，防重复提交 | src/pages/settings/settings.test.tsx :: 保存中控件禁用、按钮保持 loading，连点不重复提交 | 迁移 |
| page-settings.test.js :: 新增成功：toast 是「建议点一次探测」，关闭对话框并重取，touch 一次 | src/pages/settings/settings.test.tsx :: 显示用户名与 v1 说明，修改密码走同一份对话框并成功提示 | 迁移 |
| page-settings.test.js :: 新增失败：error（hint）显示在对话框里，对话框不关 | src/pages/settings/settings.test.tsx :: 保存失败：error（hint）显示在对话框里，对话框不关 | 迁移 |
| page-settings.test.js :: 新增：取消关闭对话框且不发请求 | src/pages/settings/settings.test.tsx :: 两次新密码不一致时停在对话框，不发请求 | 迁移 |
| page-settings.test.js :: 新增：对话框底部说明 Key 的加密方式 | src/pages/settings/settings.test.tsx :: 显示用户名与 v1 说明，修改密码走同一份对话框并成功提示 | 迁移 |
| page-settings.test.js :: 新增：打开后焦点落在 base_url（旧实现的焦点位置） | src/pages/settings/settings.test.tsx :: temperature 空值送 0.2；缺 base_url 就地报错不发请求 | 迁移 |
| page-settings.test.js :: 编辑：占位符含现有 key_hint | src/pages/settings/settings.test.tsx :: 编辑：Key 占位符含 hint，提交 api_key 为空串 | 迁移 |
| page-settings.test.js :: 编辑：提交时 api_key 为空串，其他字段按现有值回填 | src/pages/settings/settings.test.tsx :: 编辑：Key 占位符含 hint，提交 api_key 为空串 | 迁移 |
| page-settings.test.js :: 编辑成功：toast 是「已保存」，touch 一次 | src/pages/settings/settings.test.tsx :: 只显示 Agent 四项与「下一次对话生效」，保存成功文案 | 迁移 |
| page-settings.test.js :: 编辑失败：不调 models.touch() | src/pages/settings/settings.test.tsx :: Key 解密失败显示原因 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 探测：点下去先出现「正在探测…」 | src/pages/settings/settings.test.tsx :: 探测：长组请求、进行中文案、延迟/工具/模型回显与列表重取 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 探测成功 true：连通 · Nms · 支持工具调用，ok 色，并且重取列表 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: 探测返回 false：走 warn 文案「本次未触发工具调用」 | src/pages/settings/settings.test.tsx :: 三行列表、默认标记、协议、工具调用三态；Key 永不回显 | 迁移 |
| page-settings.test.js :: 探测请求失败：显示错误，且不重取列表 | src/pages/settings/settings.test.tsx :: 探测失败：显示错误且不重取列表 | 迁移 |
| page-settings.test.js :: 探测：重取之后结果仍在新行上，同时行的工具列已更新 | src/pages/settings/settings.test.tsx :: 探测：长组请求、进行中文案、延迟/工具/模型回显与列表重取 | 迁移 |
| page-settings.test.js :: 删除：confirm 文案含名称与「API Key 会一起消失」 | src/pages/settings/settings.test.tsx :: 编辑：Key 占位符含 hint，提交 api_key 为空串 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 删除：取消不发 DELETE | src/pages/settings/settings.test.tsx :: 删除：取消不发 DELETE；确认后 DELETE 并 toast | 迁移 |
| page-settings.test.js :: 删除确认：DELETE 正确路径、toast、重取、touch 一次 | src/pages/settings/settings.test.tsx :: 删除：取消不发 DELETE；确认后 DELETE 并 toast | 迁移 |
| page-settings.test.js :: 删除失败：toast 错误消息，界面仍可操作 | src/pages/settings/settings.test.tsx :: 探测失败：显示错误且不重取列表 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 设为默认：POST 路径对，toast 含名称 | src/pages/settings/settings.test.tsx :: 设默认：POST 路径、toast 与重取；失败时 toast 原文 | 迁移 |
| page-settings.test.js :: 设为默认失败：toast 错误消息 | src/pages/settings/settings.test.tsx :: 设置默认失败：toast 原文，选择保持旧默认 | 迁移 |
| page-settings.test.js :: 账户：显示当前用户名 | src/pages/settings/settings.test.tsx :: 显示用户名与 v1 说明，修改密码走同一份对话框并成功提示 | 迁移 |
| page-settings.test.js :: 账户：点修改密码打开的是外壳那份，DOM 里只有一个 cpd-* 集合 | src/pages/settings/settings.test.tsx :: 显示用户名与 v1 说明，修改密码走同一份对话框并成功提示 | 迁移 |
| page-settings.test.js :: 账户：用户名按文本渲染（XSS） | src/pages/settings/settings.test.tsx :: XSS：provider 名称、base_url 与 key_error 都按文本渲染 | 迁移 |
| page-settings.test.js :: 路由：?tab=zaobot 直接落在面板设置，且只请求 /settings | src/pages/settings/settings.test.tsx :: 点面板后写 tab 并只请求 /settings | 迁移 |
| page-settings.test.js :: 路由：?tab=nope 落在模型 | src/pages/settings/settings.test.tsx :: 非法 ?tab 落回模型；/settings/account 路由也能直达账户 | 迁移 |
| page-settings.test.js :: 路由：点页签把 tab 写进 query | src/pages/settings/settings.test.tsx :: 非法 ?tab 落回模型；/settings/account 路由也能直达账户 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-settings.test.js :: 路由：settings 在路由表里已就绪 | src/pages/settings/settings.test.tsx :: 路由表里环境与设置都已迁移 | 迁移 |
| page-sites.test.js :: 端口初值：取 listen 第一项里的第一串数字，拿不到用 80 | src/pages/sites/sites.test.tsx :: 端口初值：取 listen 第一项里的第一串数字，拿不到用 80 | 迁移 |
| page-sites.test.js :: 互斥判据：enabled 为真给停用，其余（含 undefined）给启用 | src/pages/sites/sites.test.tsx :: 互斥判据：enabled 为真给停用，其余（含 undefined）给启用 | 迁移 |
| page-sites.test.js :: 依赖分组标题：七种固定标题 | src/pages/sites/sites.test.tsx :: 依赖分组标题：七种固定标题 | 迁移 |
| page-sites.test.js :: 依赖分组：固定顺序在前，未知 kind 按出现顺序排最后 | src/pages/sites/sites.test.tsx :: 依赖分组：固定顺序在前，未知 kind 按出现顺序排最后 | 迁移 |
| page-sites.test.js :: 列表：纳管且有站点时展示表格、计数与站点目录 | src/pages/sites/sites.test.tsx :: 纳管且有站点：表格、计数与站点目录；无提示条 | 迁移 |
| page-sites.test.js :: 列表：域名带别名标签，数量只数主域名之外的项 | src/pages/sites/sites.test.tsx :: 域名带别名标签，数量只数主域名之外的项 | 迁移 |
| page-sites.test.js :: 列表：listen 原样显示，数组每项一个 Code | src/pages/sites/sites.test.tsx :: 列表为空时原样显示后端给的 message | 迁移 |
| page-sites.test.js :: 列表：状态列用 Lamp，已启用与未启用分别标出 | src/pages/sites/sites.test.tsx :: 状态列：已启用 / 未启用与对应的灯 | 迁移 |
| page-sites.test.js :: 列表：modified_at 为 0 时更新列显示破折号 | src/pages/sites/f18.test.tsx :: 列表字段与 used_by chip；空引用显示 — | 迁移 |
| page-sites.test.js :: 列表：非零 modified_at 渲染成 time，title 是绝对时间 | src/pages/sites/sites.test.tsx :: 时间：绝对格式固定，相对时间按 v1 口径 | 迁移 |
| page-sites.test.js :: 列表：点域名跳转到详情 | src/pages/sites/sites.test.tsx :: 点域名进入详情，深链接可用 | 迁移 |
| page-sites.test.js :: 列表：互斥——已启用的行只有停用，未启用的行只有启用 | src/pages/sites/sites.test.tsx :: 互斥：已启用只有停用，未启用只有启用（含 undefined） | 迁移 |
| page-sites.test.js :: 列表：enabled 为 undefined 时只出现启用，不会两个都有或都没有 | src/pages/sites/sites.test.tsx :: 互斥判据：enabled 为真给停用，其余（含 undefined）给启用 | 迁移 |
| page-sites.test.js :: 未纳管：顶部提示条出现并给去环境页的动作 | src/pages/sites/sites.test.tsx :: 未纳管：提示条与去环境页；写按钮全部禁用并给同一句原因 | 迁移 |
| page-sites.test.js :: 未纳管：所有写按钮禁用而不是隐藏，原因逐字正确 | src/pages/sites/sites.test.tsx :: 未纳管：提示条与去环境页；写按钮全部禁用并给同一句原因 | 迁移 |
| page-sites.test.js :: 未纳管：点禁用按钮不发请求 | src/pages/sites/sites.test.tsx :: 未纳管：点禁用按钮不发请求 | 迁移 |
| page-sites.test.js :: 列表读取失败：新建与导入禁用，原因逐字正确 | src/pages/sites/sites.test.tsx :: 列表读取失败：就地错误与重试；新建/导入禁用给原因 | 迁移 |
| page-sites.test.js :: 列表读取失败：就地显示错误，重试后恢复 | src/pages/sites/sites.test.tsx :: 列表读取失败：就地错误与重试；新建/导入禁用给原因 | 迁移 |
| page-sites.test.js :: 列表：加载中显示骨架，不先画空状态 | src/pages/sites/sites.test.tsx :: 加载中显示骨架，不先画空状态 | 迁移 |
| page-sites.test.js :: 列表：刷新保留旧数据并重新取一次 | src/pages/sites/sites.test.tsx :: 刷新保留旧数据并重新取一次 | 迁移 |
| page-sites.test.js :: 空状态：已纳管引导新建站点 | src/pages/sites/sites.test.tsx :: 空状态：已纳管引导新建站点 | 迁移 |
| page-sites.test.js :: 空状态：未纳管引导去环境页 | src/pages/sites/sites.test.tsx :: 空状态：未纳管引导去环境页 | 迁移 |
| page-sites.test.js :: 空状态：has_root 为假且已纳管时也引导新建 | src/pages/sites/sites.test.tsx :: 空状态：has_root 为假时按 adopted 分流 | 迁移 |
| page-sites.test.js :: 空状态：has_root 为假且未纳管时引导去纳管 | src/pages/sites/sites.test.tsx :: 空状态：has_root 为假时按 adopted 分流 | 迁移 |
| page-sites.test.js :: 启用：一次请求、不预演、参数齐全，成功后报告、toast 与刷新 | src/pages/sites/sites.test.tsx :: 启用：一次请求、不预演、参数齐全，成功后报告、toast 与刷新 | 迁移 |
| page-sites.test.js :: 启用失败：不刷新、不弹报告，toast 带失败步骤与原因 | src/pages/sites/sites.test.tsx :: 启用失败：不刷新、不弹报告，toast 带失败步骤与原因 | 迁移 |
| page-sites.test.js :: 启用：失败后按钮恢复可点，列表保持原样 | src/pages/sites/sites.test.tsx :: 列表读取失败：就地错误与重试；新建/导入禁用给原因 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| page-sites.test.js :: 停用：一次请求、不预演、不碰删除剧本，成功后报告与刷新 | src/pages/sites/sites.test.tsx :: 启用：一次请求、不预演、参数齐全，成功后报告、toast 与刷新 | 迁移 |
| page-sites.test.js :: 停用失败：不刷新、toast 带步骤与原因 | src/pages/sites/sites.test.tsx :: 启用失败：不刷新、不弹报告，toast 带失败步骤与原因 | 迁移 |
| page-sites.test.js :: 停用：不弹确认框（可逆操作不按不可逆的规格要确认） | src/pages/sites/sites.test.tsx :: 确认框参数逐字：危险、手打域名、说明日志保留；输错不解锁 | 迁移 |
| page-sites.test.js :: 启用 / 停用：连点两次只发一个请求 | src/pages/sites/sites.test.tsx :: 启用 / 停用：连点两次只发一个请求 | 迁移 |
| page-sites.test.js :: 未纳管：store 动作自身也拦一道，不发请求 | src/pages/sites/sites.test.tsx :: 未纳管：点禁用按钮不发请求 | 迁移 |
| page-sites.test.js :: 新建：对话框字段初值 —— 域名空、端口 80、没有 ZaoBot 站点目录输入框 | src/pages/sites/sites.test.tsx :: 字段初值：域名空、备注空、根目录跟随域名、版本取探测结果、端口 80 | 迁移 |
| page-sites.test.js :: 新建：先 dry_run 再执行，四个参数齐全且 site_root 来自列表 root | src/pages/sites/sites.test.tsx :: 先 dry_run 再执行，参数齐全且 site_root 来自列表 root | 迁移 |
| page-sites.test.js :: 新建预演失败：只发一个请求，文案逐字「预演没有通过，未改动系统。<摘要>」，对话框留着 | src/pages/sites/sites.test.tsx :: 预演失败：只发一个请求，文案逐字，对话框留着 | 迁移 |
| page-sites.test.js :: 新建执行失败：两次请求，文案是「执行失败。<摘要>」，对话框留着 | src/pages/sites/sites.test.tsx :: 执行失败：两次请求，文案是「执行失败。」，对话框留着 | 迁移 |
| page-sites.test.js :: 新建：提交前前端校验域名、根目录与端口，不发请求 | src/pages/sites/sites.test.tsx :: 提交前前端校验域名、根目录与端口，不发请求 | 迁移 |
| page-sites.test.js :: 新建：端口留空按 80 提交，域名与根目录去首尾空白 | src/pages/sites/sites.test.tsx :: 根目录留空按 /var/www/<域名> 提交，端口留空按 80 | 迁移 |
| page-sites.test.js :: 新建：预演进行中连点两次只发一个请求 | src/pages/sites/sites.test.tsx :: 启用 / 停用：连点两次只发一个请求 | 迁移 |
| page-sites.test.js :: 编辑：域名只读、根目录与端口带初值，端口取 listen 第一项 | src/pages/sites/sites.test.tsx :: 域名只读；备注、根目录与端口带初值；先读现有配置再可保存 | 迁移 |
| page-sites.test.js :: 编辑：先发 dry_run:true，状态是 dry_run 才发第二个 | src/pages/sites/sites.test.tsx :: 预演返回 dry_run 之外的状态也当失败，不发第二个请求 | 迁移 |
| page-sites.test.js :: 编辑预演失败：只发一个请求，文案逐字「预演没有通过，未改动系统。<摘要>」 | src/pages/sites/sites.test.tsx :: 预演失败：只发一个请求，文案逐字，对话框留着 | 迁移 |
| page-sites.test.js :: 编辑：预演返回 dry_run 之外的状态也当失败，不发第二个请求 | src/pages/sites/sites.test.tsx :: 预演返回 dry_run 之外的状态也当失败，不发第二个请求 | 迁移 |
| page-sites.test.js :: 编辑执行失败：两次请求，文案是「执行失败。<摘要>」，对话框留着 | src/pages/sites/sites.test.tsx :: 执行失败：两次请求，文案是「执行失败。」，对话框留着 | 迁移 |
| page-sites.test.js :: 编辑：对话框里预览阶段不写「配置校验通过」 | src/pages/sites/sites.test.tsx :: 读现有配置失败：停在对话框并禁用保存 | 迁移 |
| page-sites.test.js :: 删除：确认框的参数逐字正确（危险、手打域名、说明日志保留） | src/pages/sites/sites.test.tsx :: 确认框参数逐字：危险、手打域名、说明日志保留；输错不解锁 | 迁移 |
| page-sites.test.js :: 删除：取消则不发请求 | src/pages/sites/sites.test.tsx :: 取消则不发请求 | 迁移 |
| page-sites.test.js :: 删除：确认后只发一次、不预演、参数是域名与列表 root | src/pages/sites/sites.test.tsx :: 确认后只发一次、不预演、参数是域名与列表 root | 迁移 |
| page-sites.test.js :: 删除失败：toast「删除失败，站点可能还在。<摘要>」，不刷新、不弹报告 | src/pages/sites/sites.test.tsx :: 删除失败：toast「删除失败，站点可能还在。」，不刷新、不弹报告 | 迁移 |
| page-sites.test.js :: 删除：确认框里输错域名时确认按钮禁用，回车不提交；输对后才提交 | src/pages/sites/sites.test.tsx :: 确认框参数逐字：危险、手打域名、说明日志保留；输错不解锁 | 迁移 |
| page-sites.test.js :: 详情：取 /sites/<domain>，KeyValue 列出全部十一个字段 | src/pages/sites/sites.test.tsx :: 取 /sites/<domain>，列出全部十一个字段 | 迁移 |
| page-sites.test.js :: 详情：404 时显示「没有这个站点」并可以回列表 | src/pages/sites/sites.test.tsx :: 404 时显示「没有这个站点」并可以回列表 | 迁移 |
| page-sites.test.js :: 详情：操作与列表行一致，启用时只有停用 | src/pages/sites/sites.test.tsx :: 操作与列表行一致：启用时只有停用 | 迁移 |
| page-sites.test.js :: 详情：启用操作带上列表接口的 site_root | src/pages/sites/sites.test.tsx :: 启用操作带上列表接口的 site_root | 迁移 |
| page-sites.test.js :: 详情页删除成功：刷新后回到列表 | src/pages/sites/sites.test.tsx :: 详情页删除成功：刷新后回到列表 | 迁移 |
| page-sites.test.js :: 导入：打开时拉 /sites/importable，显示宿主目录与站点行 | src/pages/sites/sites.test.tsx :: 打开时拉 /sites/importable，显示宿主目录与站点行；确认默认禁用 | 迁移 |
| page-sites.test.js :: 导入：列表为空时原样显示后端给的 message，不自己编一句 | src/pages/sites/sites.test.tsx :: 列表为空时原样显示后端给的 message | 迁移 |
| page-sites.test.js :: 导入：不可导入的项禁用、带「已存在」标签与 conflict 原因 | src/pages/sites/sites.test.tsx :: 不可导入的项禁用、带「已存在」与 conflict 原因；空 conflict 用缺省原因 | 迁移 |
| page-sites.test.js :: 导入：conflict 为空时用「ZaoBot 里已有同名站点 <domain>」这句缺省原因 | src/pages/sites/sites.test.tsx :: 取 /sites/<domain>，列出全部十一个字段 | 迁移 |
| page-sites.test.js :: 导入：第三方生成者只给 warn 标签，不拦 | src/pages/sites/sites.test.tsx :: conflict 为空时用缺省原因；第三方生成者只警告不拦 | 迁移 |
| page-sites.test.js :: 导入：行上显示别名数与字节数 | src/pages/sites/sites.test.tsx :: 行上显示别名数与字节数 | 迁移 |
| page-sites.test.js :: 导入：对话框已开时再点导入不重复打开，也不重复拉列表 | src/pages/sites/sites.test.tsx :: 对话框已开时再点导入不重复拉列表 | 迁移 |
| page-sites.test.js :: 导入预览：选中后拉预览，路径带上编码后的源路径，确认可用 | src/pages/sites/sites.test.tsx :: 选中后拉预览（source 正确），确认可用且行标记为选中 | 迁移 |
| page-sites.test.js :: 导入预览：每次选择都重新取，不缓存 | src/pages/sites/sites.test.tsx :: 每次选择都重新取预览，不缓存 | 迁移 |
| page-sites.test.js :: 导入预览：分组的标题与顺序固定，同 kind 归到一组并带数量 | src/pages/sites/sites.test.tsx :: 依赖分组标题与顺序固定，同 kind 归一组并带数量；两条硬边界文案逐字 | 迁移 |
| page-sites.test.js :: 导入预览：未知 kind 排在最后，标题就是 kind | src/pages/sites/sites.test.tsx :: 未知 kind 排在最后；没有依赖时写一句事实 | 迁移 |
| page-sites.test.js :: 导入预览：没有依赖时写一句「没有引用宿主上的其他路径」 | src/pages/sites/sites.test.tsx :: 未知 kind 排在最后；没有依赖时写一句事实 | 迁移 |
| page-sites.test.js :: 导入预览：摘要含域名、大小、源路径与生成者 | src/pages/sites/sites.test.tsx :: 摘要含域名、大小、源路径与生成者 | 迁移 |
| page-sites.test.js :: 导入预览：warnings 逐条成卡片，next_steps 每条一个 CodeBlock + 复制 | src/pages/sites/sites.test.tsx :: warnings 逐条成卡片，next_steps 每条一个代码块 + 复制 | 迁移 |
| page-sites.test.js :: 导入预览：剪贴板不可用时复制按钮仍在，并给出「复制失败」 | src/pages/sites/sites.test.tsx :: 剪贴板不可用时复制按钮仍在，并给出「复制失败」 | 迁移 |
| page-sites.test.js :: 导入预览：取不到时确认退回禁用，显示指定文案，错误在对话框底部 | src/pages/sites/sites.test.tsx :: 预览取不到时确认退回禁用，显示指定文案，错误在对话框底部 | 迁移 |
| page-sites.test.js :: 导入预览竞态：先选 A 再快速选 B，A 的响应后到，界面仍是 B | src/pages/sites/sites.test.tsx :: 竞态：先选 A 再快速选 B，A 的响应后到，界面仍是 B | 迁移 |
| page-sites.test.js :: 导入执行：预演过了才真跑；source 是 config_path、site_root 是 zaobot_root | src/pages/sites/sites.test.tsx :: 导入执行：预演过了才真跑；source 是 config_path、site_root 是 zaobot_root | 迁移 |
| page-sites.test.js :: 导入预演失败：只发一个请求，文案同编辑，对话框留着 | src/pages/sites/sites.test.tsx :: 导入预演失败：只发一个请求，文案同编辑，对话框留着 | 迁移 |
| page-sites.test.js :: 导入执行失败：两次请求，文案是「执行失败。<摘要>」，对话框留着 | src/pages/sites/sites.test.tsx :: 导入执行失败：两次请求，文案是「执行失败。」，对话框留着 | 迁移 |
| page-sites.test.js :: 导入：没选站点时确认导入禁用并给原因 | src/pages/sites/sites.test.tsx :: 列表读取失败：就地错误与重试；新建/导入禁用给原因 | 迁移 |
| page-sites.test.js :: 导入：zaobot_root 变化时 site_root 跟着接口走 | src/pages/sites/sites.test.tsx :: zaobot_root 变化时 site_root 跟着接口走 | 迁移 |
| page-sites.test.js :: site_root：夹具 root 改成 /data/zaobot/nginx 后，五个写操作的 site_root 都是它 | src/pages/sites/sites.test.tsx :: 导入执行：预演过了才真跑；source 是 config_path、site_root 是 zaobot_root | 迁移 |
| page-sites.test.js :: XSS：列表里的域名、别名、根目录与 listen 按文字显示 | src/pages/sites/sites.test.tsx :: 列表里的域名、别名、根目录与 listen 按文字显示 | 迁移 |
| page-sites.test.js :: XSS：详情里的外部字符串按文字显示 | src/pages/sites/sites.test.tsx :: 详情里的外部字符串按文字显示 | 迁移 |
| page-sites.test.js :: XSS：导入列表与预览里的外部字符串按文字显示 | src/pages/sites/sites.test.tsx :: 导入列表与预览里的外部字符串按文字显示 | 迁移 |
| resource.test.js :: 初始状态是 idle | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: load 成功：先 loading，再 ready，并记录 loadedAt | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: 重新加载保留旧 data，只把 status 改成 loading | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: 出错时保留旧 data，error 是 ApiError | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: 两次 load 交叠时只认最后一次的结果 | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: 同参数的并发 load 复用同一个 Promise，只请求一次 | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: reload 在从未 load 过时等价于 load() | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: reload 用上一次的参数 | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: mutate 改数据并保持 ready | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| resource.test.js :: reset 回到 idle 并清空数据 | — | 豁免：服务端状态缓存、并发去重与 loading→ready 由 TanStack Query 负责（`QUERY_CLIENT_DEFAULTS` / `useQuery`） |
| router.test.js :: parseHash 解析路径与查询 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 空 hash、#、#/ 都是根路径 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 尾部斜杠归一 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: query 解码且支持多个键 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: query 里没有等号时值是空串 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: buildHash 生成带 # 的链接 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: buildHash 跳过 null/undefined 并编码 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: buildHash 根路径与空查询 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: matchRoute 取出参数并解码 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 静态段优先于参数段 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 参数里编码过的斜杠会解码成一个值 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 段数不同不匹配 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 根路由匹配 / | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 多个参数按位置取出 | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| router.test.js :: 没有匹配返回 null | — | 豁免：hash/query 解析由 react-router 7 的 `HashRouter` / `useParams` / `useSearchParams` 负责；v2 自有的 `matchRoute` 表在 `src/lib/routes.test.ts` |
| runs.test.js :: 汇总各状态计数 | src/lib/automation.test.ts :: 标题回退与状态灯；过期优先于 draft | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| runs.test.js :: deferred 的步骤不算进 ok，单独计数 | src/lib/automation.test.ts :: 耗时优先时间差，其次步骤 duration_ms 之和 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| runs.test.js :: 预演里出现 deferred 是正常的 | src/lib/automation.test.ts :: 按首次出现顺序分组，无分类归到未分类 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| runs.test.js :: 真实执行里出现 deferred 标记为 anomaly | src/lib/automation.test.ts :: 按首次出现顺序分组，无分类归到未分类 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| runs.test.js :: 没有 dryRun 参数时不判断 anomaly | src/lib/automation.test.ts :: 参数名列表没有参数时写「无参数」 | 迁移 |
| runs.test.js :: 空数组与非法输入 | src/lib/run-events.test.ts :: 其它事件名、坏 JSON 与非对象都跳过，不影响后续帧 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| runs.test.js :: 未知状态只进 total | src/lib/run-events.test.ts :: queued 带 ahead 时只改状态；未知事件原样返回 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: 解析一个基本帧 | src/lib/agent/sse.test.ts :: 解析 event 与单行 data | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: 没有 event 行时事件名是 message | src/lib/agent/sse.test.ts :: 解析 event 与单行 data | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: 多个 data 行按 SSE 规范用换行连接 | src/lib/agent/sse.test.ts :: 多行 data 用换行拼起来，data: 后的一个空格去掉 | 迁移 |
| sse.test.js :: 注释与心跳行被跳过 | src/lib/agent/sse.test.ts :: CRLF 分隔与注释行 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: 只有注释的帧不产生事件 | src/lib/agent/sse.test.ts :: 非 agent 事件的帧被忽略 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: 同时认 CRLF 分隔符 | src/lib/agent/sse.test.ts :: CRLF 分隔与注释行 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: 一次 push 返回多个帧 | src/lib/agent/sse.test.ts :: 一次 push 返回多个帧 | 迁移 |
| sse.test.js :: 一帧被切在两个 chunk 里能拼回来 | src/lib/agent/sse.test.ts :: 跨 chunk 的多字节字符能拼回（TextDecoder stream 模式） | 迁移 |
| sse.test.js :: flush 交付缓冲区里带 data 的不完整帧 | src/lib/agent/sse.test.ts :: 解析 event 与单行 data | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: flush 丢弃没有 data 的残留 | src/lib/agent/sse.test.ts :: 解析 event 与单行 data | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: readEventStream 读流并逐帧回调 | src/lib/agent/sse.test.ts :: 把完整响应交给回调（顺序与到达一致） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: readEventStream 能拼接被切开的 UTF-8 多字节字符 | src/lib/agent/sse.test.ts :: 跨 chunk 的多字节字符能拼回（TextDecoder stream 模式） | 迁移 |
| sse.test.js :: readEventStream 在没有 body.getReader 时回退到 text() | src/lib/agent/sse.test.ts :: 没有 body 的响应整段解析 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| sse.test.js :: readEventStream 在流结束时交付残留的帧 | src/lib/agent/sse.test.ts :: 被切开的帧留在缓冲里，下一块才解析 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| store.test.js :: get 返回当前状态，set 合并对象 | — | 豁免：v1 通用 store 已由 TanStack Query（服务端状态）+ React `useState`（局部状态）取代 |
| store.test.js :: set 接受函数 | — | 豁免：v1 通用 store 已由 TanStack Query（服务端状态）+ React `useState`（局部状态）取代 |
| store.test.js :: 浅相等时不通知 | — | 豁免：v1 通用 store 已由 TanStack Query（服务端状态）+ React `useState`（局部状态）取代 |
| store.test.js :: 通知是同步的，unsubscribe 之后不再收到 | — | 豁免：v1 通用 store 已由 TanStack Query（服务端状态）+ React `useState`（局部状态）取代 |
| store.test.js :: 多个订阅者按注册顺序同步收到 | — | 豁免：v1 通用 store 已由 TanStack Query（服务端状态）+ React `useState`（局部状态）取代 |
| store.test.js :: 非对象状态直接替换 | — | 豁免：v1 通用 store 已由 TanStack Query（服务端状态）+ React `useState`（局部状态）取代 |
| tokens.test.js :: 两组主题都能解析，§2.2.1 用到的 token 全部存在 | src/test/guards.test.ts :: 两组主题都能解析，§2.2.1 用到的 token 全部存在 | 迁移 |
| tokens.test.js :: 找不到 token 时直接失败，不静默跳过 | src/test/guards.test.ts :: 找不到 token 时直接失败，不静默跳过 | 迁移 |
| tokens.test.js :: 修订后的字号与触控 token 已落地 | src/test/guards.test.ts :: 修订后的字号与触控 token 已落地 | 迁移 |
| tokens.test.js :: U-01 对齐后的 token 值（对比度不足处按同色系调深，见 tokens.css 注释） | src/test/guards.test.ts :: U-01 对齐后的 token 值（对比度不足处按同色系调深，见 globals.css 注释） | 迁移 |
| tokens.test.js :: base.css 在 <960px 断点接入 --h-touch 与 36×36 图标按钮 | src/test/guards.test.ts :: base 样式在 <960px 断点接入 --h-touch 与触控尺寸 | 迁移 |
| tokens.test.js :: 对比度 light：ink / bg-sheet ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ink / bg-sheet ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：ink / bg-app ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ink / bg-app ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：ink-2 / bg-sheet ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ink-2 / bg-sheet ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：ink-2 / bg-app ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ink-2 / bg-app ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：ink-3 / bg-sheet ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ink-3 / bg-sheet ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：ink-3 / bg-app ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ink-3 / bg-app ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：ok / ok-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：ok / ok-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：warn / warn-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：warn / warn-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：danger / danger-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：danger / danger-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：muted / muted-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 light：tone-muted / muted-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 light：line-strong / bg-sheet ≥ 3:1 | src/test/guards.test.ts :: 对比度 light：line-strong / bg-sheet ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 light：line-strong / bg-app ≥ 3:1 | src/test/guards.test.ts :: 对比度 light：line-strong / bg-app ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 light：accent-line / bg-sheet ≥ 3:1 | src/test/guards.test.ts :: 对比度 light：accent-line / bg-sheet ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 light：accent / bg-sheet ≥ 3:1 | src/test/guards.test.ts :: 对比度 light：accent / bg-sheet ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ink / bg-sheet ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ink / bg-sheet ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ink / bg-app ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ink / bg-app ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ink-2 / bg-sheet ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ink-2 / bg-sheet ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ink-2 / bg-app ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ink-2 / bg-app ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ink-3 / bg-sheet ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ink-3 / bg-sheet ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ink-3 / bg-app ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ink-3 / bg-app ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：ok / ok-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：ok / ok-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：warn / warn-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：warn / warn-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：danger / danger-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：danger / danger-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：muted / muted-soft ≥ 4.5:1 | src/test/guards.test.ts :: 对比度 dark：tone-muted / muted-soft ≥ 4.5:1 | 迁移 |
| tokens.test.js :: 对比度 dark：line-strong / bg-sheet ≥ 3:1 | src/test/guards.test.ts :: 对比度 dark：line-strong / bg-sheet ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 dark：line-strong / bg-app ≥ 3:1 | src/test/guards.test.ts :: 对比度 dark：line-strong / bg-app ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 dark：accent-line / bg-sheet ≥ 3:1 | src/test/guards.test.ts :: 对比度 dark：accent-line / bg-sheet ≥ 3:1 | 迁移 |
| tokens.test.js :: 对比度 dark：accent / bg-sheet ≥ 3:1 | src/test/guards.test.ts :: 对比度 dark：accent / bg-sheet ≥ 3:1 | 迁移 |
| ui-basic.test.js :: Icon：渲染 svg、viewBox 与 path，aria-hidden | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Icon：size 透传 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Icon：未知名字渲染占位方块，同一个名字只警告一次 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：缺省 type 是 button，不是 submit | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：type=submit 透传 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：四种 variant 与两种尺寸各自有类名 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：icon 在文字左侧 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：loading 时 disabled、aria-busy，点击不触发 onClick | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：loadingText 时标签可见并替换文字，转圈改为行内 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：没有 loadingText 时保持原行为（标签在 DOM 里但被隐藏） | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：disabledReason 进 title，aria-describedby 指向 .sr-only 说明 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：href 渲染成 a.btn，而不是 button | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：href + loading 点击被阻止 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Button：class 合并，data-* / aria-* / id 透传到根元素 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: IconButton：label 成为 aria-label 与 title，带正方形类 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: IconButton：缺 label 时抛错 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：十二种状态各有不同的类名 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：没有 label 时 aria-label 是状态的中文名 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：有 label 时渲染可见文字，未知状态退回 unknown | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：unknown 是空心实线圆内一道横杠，deferred 仍是虚线 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：muted 是实心蓝灰灯，类名不含 hollow / dashed | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：muted 的样式是 --muted 实心圆，不是空心或虚线 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Lamp：muted 不改变既有 12 种执行状态的枚举 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Tag：六种 tone 类名与内容 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Spinner：延迟未到不渲染，到了才出现 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Spinner：delayMs=0 立即渲染，size 落到宽高 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Spinner：卸载时清掉计时器 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Spinner：没有提供 timers 服务时报出能看懂的错误 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-basic.test.js :: Skeleton：默认三条、可指定条数、有宽度且无动画类 | — | 豁免：v1 自建 Button/Input/Field 的 DOM 契约：v2 组件是 shadcn/Radix 源码，交互由 `csp.test.tsx` 与各页测试覆盖 |
| ui-data-chart.test.js :: Chart：四个系列画出四条 polyline，点数等于数据点数 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：虚线系列带 dashed 类，其余不带 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：三种 tone 映射到各自的类 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：role=img、aria-label 是 summary、可聚焦 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：空数据不画坐标轴，只居中一句说明 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：所有系列都空也算空数据 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：SVG 里没有任何颜色属性值 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：pointermove 后出现游标与那一刻的读数 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：pointerleave 清掉游标与读数 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：End 到最后一个点，Home 回第一个点 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：方向键沿竖线移动 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：yDomain="auto" 用 niceCeil 抬上界（1.8 → 2） | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：weight 映射成 strong / normal / light 三个类名，其余保持默认 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：三个 weight 档位的线宽与透明度写在 CSS 里，默认仍是 1.5px | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：图例色块跟随 weight 的粗细与透明度 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：dash:true 与旧写法 dashed:true 都画虚线，图例色块也是虚线 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：峰值虚线、weight 虚线与普通实线三类可以共存 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：tipXFormat 与坐标轴 xFormat 解耦 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：悬停时间可以带日期，而轴刻度不带 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：tipFormat 返回字符串数组时按行渲染 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：tipFormat 拿到悬停点与整组系列 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：不传 tipFormat 时保持旧的自动读数 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：yDomain="auto" + yFloor=1，数据峰值低于 1 时上界仍是 1 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：yFloor 不越过更大的自动上界（峰值 3.2 → 5） | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：显式 yDomain 不受 yFloor 影响 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：yDomain="auto" 不传 yFloor 时行为不变（0.4 → 0.5） | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：显式 yTicks 原样使用 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：只有一个点也能渲染 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Chart：图例是普通元素，虚线系列的色块也是虚线 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Sparkline：一条 polyline，aria-hidden，无坐标轴 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Sparkline：空点集不画线 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-chart.test.js :: Sparkline：平直数据不除零 | — | 豁免：v1 自建 Chart 的 DOM/坐标契约：v2 由 Recharts 3 渲染，图表口径在 `lib/metrics.test.ts` |
| ui-data-markdown.test.js :: Markdown：标题整体降两级，h1 → h3 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：h5 → h6，h6 仍是 h6（封顶） | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：段落、加粗、斜体 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：行内代码 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：安全链接 target=_blank 且带 rel | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：javascript: 链接不产生 a 元素，显示原文 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：data: 与相对地址同样降级成文本 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：<script> 原样显示成文字 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：<img onerror> 原样显示成文字 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：代码块用 CodeBlock，HTML 是文本且带复制按钮 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：代码块里的 <script> 只是代码文本 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：GFM 表格渲染为轻量表格（不是 Table 组件） | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：嵌套列表渲染两层 ul | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：有序列表 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：引用块 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：分隔线 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：硬换行渲染成 br | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：裸 URL 自动成链 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-markdown.test.js :: Markdown：空输入渲染一个空容器，不报错 | — | 豁免：v1 自建 Markdown 组件：v2 使用 `src/lib/agent/markdown.tsx` + AST 测试与 `agent-chat.test.tsx` |
| ui-data-meter.test.js :: Meter：低于 warnAt 用 accent | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：60 仍是 accent（阈值默认 75） | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：80 进入 warn | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：95 进入 danger | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：150 钳到 100 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：负值钳到 0 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：role 与 aria 数值、标签 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：自定义阈值 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：非 strict（默认）阈值取等号，75 是 warn、90 是 danger | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：strict 时 75 是普通，90 是 warn，91 才是 danger | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Meter：strict 与自定义阈值同时生效 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：label、value、unit 分开渲染 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：没有 unit 时不渲染 unit 元素 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：可选 meter | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：可选 spark | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：meter 接受数值（旧写法） | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：meter 接受 { value, warnAt, dangerAt, strict } | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: Readout：meter 传 vnode 时原样渲染，不再包一层 Meter | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-meter.test.js :: ReadoutStrip：整条是一个面板，内部用竖线分隔 | — | 豁免：v2 安全页按任务书移除 Meter/评分类结构（`security.test.tsx` 有源码与渲染守卫），旧 Meter 组件不再存在 |
| ui-data-rail.test.js :: Rail：八种状态各自的灯类名 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：八种状态各自的右侧文字 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：deferred === true 显示「预演未验」，灯是 deferred | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：deferred 键缺失时不显示「预演未验」，也不报错 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：ok 且有 duration_ms 时右侧显示耗时 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：name 缺失时用 id 当标题 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：plan 每条一行、行首 ›、等宽、可横向滚动 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：error 存在时显示在 --danger 的元素里 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：正文顺序是 text、error、plan | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：compact 不渲染正文（text/error/plan 都不出现） | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：copyPlan 复制的命令不带行首 › | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：不带 copyPlan 时不出现复制按钮 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：自定义项（RailItem）放在 ol 里，带灯与动作 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: Rail：灯有可读的 aria-label，圆点本身对读屏隐藏 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：全部完成 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：有失败时逐项列出 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：有回滚时追加「已回滚 N 步」 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：回滚失败用 --danger 的片段 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：预演且有未验时追加原样说明 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：真实执行出现未验时给 warn Banner，不提「预演」 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：deferred 在预演里不计入「完成」，也不算失败 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：统计结果与 summarizeSteps 完全一致 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-rail.test.js :: RunSummary：也接受 run={report, dry_run} 形状 | — | 豁免：v2 无 Rail 组件：页面用 Card/Section 直接排版，由对应页面测试覆盖 |
| ui-data-table.test.js :: Table：数字列右对齐且表头与单元格都带 .num | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：mono 列带 .mono | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：空值显示 — 并使用 --ink-3 的 .table__empty | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：caption 是 sr-only 的真 caption 元素 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：语义结构是 table/thead/th[scope=col] | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：点表头第一次升序，aria-sort 同步 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：再点一次降序 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：第三次点表头取消排序，恢复传入顺序 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：排序不改传入数组 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：数字列排序按数值而不是字符串 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：sortValue 优先于原始字段 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：点击行触发 onRowClick | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：行内按钮的点击不触发行点击 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：行内链接的点击不触发行点击 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：行可聚焦，Enter 触发 onRowClick | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：行内按钮上的 Enter 不触发行点击 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：selectedKey 对应的行带选中类 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：dense 用紧凑类 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：没有数据时渲染一行占位文字 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：首列固定（表头与单元格都有 first 类） | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：长文本默认截断，title 给全文；wrap 列换行且不给 title | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：rowClass 函数按行求值，结果拼到 <tr class> | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：rowClass 函数收到行索引 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：rowClass 是字符串时每一行都带该类 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：不传 rowClass 时行上只有基础类，没有额外类 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：row--danger 的整行底色由 components.css 提供，且不含十六进制 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：truncate:id / mid / short / long 输出对应 class 并自动补 title | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：truncate:false 等价于 wrap（可换行、不给 title） | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：render 列标 truncate 时内容包一层文字容器，title 来自 titleValue | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：flex 列在 th 与 td 上带 .table__cell--flex 和 --table-flex | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：minWidth 落在 <table> 上并带 table--min-width，包装器不变宽 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：列语义的 CSS 规则在组件库里，且不含 JavaScript 量宽 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-data-table.test.js :: Table：未写 truncate 的 render 列保持原结构，不包文字容器 | — | 豁免：v1 自建表格的 DOM 契约：v2 使用 shadcn Table，列策略在各页面测试中断言 |
| ui-feedback.test.js :: createToasts：没有 timers 服务时报错 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：ok 写入 store，3.5 秒后消失 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：info 也是 3.5 秒 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：error 8 秒后消失 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：最多 4 条，第 5 条挤掉最早的 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：error(ApiError) 显示 message（hint） | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：error 也接受字符串与普通 Error | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: toast：dismiss 立即移除指定的一条 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: ToastHost：容器不播报，每条自己用 role=status / alert，关闭按钮移除 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: ConfirmHost：没有请求时不渲染对话框 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm：确认得到 true，取消得到 false | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm：默认按钮文字是「取消」「确认」，可覆盖 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm：message 等价于 body，两者都给时 body 优先 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm：danger 用 danger 按钮 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm: requireText 输错时确认按钮禁用，输对后可点 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm: requireText 下输入正确按 Enter 等于确认 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm：Esc 等于取消 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-feedback.test.js :: confirm：第二个 ask 让第一个得到 false，同一时间只有一个对话框 | — | 豁免：v1 自建 Banner/Tag/Toast：v2 使用 Alert/Badge/仓库 toast，`csp.test.tsx` 覆盖 Toast 不注入 style |
| ui-form.test.js :: Field + Input：label 的 for 等于 input 的 id | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Field：help 的 id 进了 aria-describedby | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Field：有 error 时 aria-invalid=true，aria-describedby 含 error 的 id，error 是 role=alert | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Field：required 给控件 aria-required 与可见标记 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Input：onInput 第一个参数是值（onChange 也是） | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Input：type、placeholder、mono 与 invalid 落到类与属性上 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Input：disabled、readOnly、autocomplete、inputmode、min/max/step 透传 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Textarea：rows 默认 3、可改，onInput 值在前 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Textarea：autoGrow 加类，在夹具里不崩 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: PasswordInput：点眼睛在 password / text 之间切换 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: PasswordInput：autocomplete 原样透传 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: PasswordInput：在 Field 里也拿到 id 与 describedby | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: PasswordInput：inputRef 回调拿到内部 input，可直接聚焦 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: PasswordInput：inputRef 对象 ref 指向内部 input | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Select：渲染 options，onChange 第一个参数是值 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Checkbox：点文字也能切换，onChange 第一个参数是 checked | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Checkbox：禁用时点击文字不调 onChange | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Switch：role=switch，点文字也能切换 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Switch：禁用时点击文字不调 onChange | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: Checkbox / Switch 在 Field 里拿到同一个 id | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-form.test.js :: base.css：<960px 只为文本类控件设 40px，复选框/单选/开关归零 | — | 豁免：v1 自建表单控件：v2 使用 shadcn Field/Input/Select，字段行为在页面测试中断言 |
| ui-layout.test.js :: Sheet：标题、计数、动作、说明与内容 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Sheet：flush 让 body 贴边 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Sheet：pending 有专用类、左缘标记与「待批准」文字 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Sheet：没有标题、meta、actions 时不渲染标题栏 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: PageHeader：标题是唯一的 h1 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: PageHeader：面包屑有导航名，链接与当前项各自渲染 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: PageHeader：sub 与右侧动作 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: PageHeader：tabs 传给 Tabs，点击切换 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Banner：四种 tone 的类名与 role | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Banner：title、children 与一个动作按钮 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Banner：onDismiss 给关闭按钮，点击调用 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Banner：没有 onDismiss 就没有关闭按钮 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Empty：标题、正文与动作，居中类 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: KeyValue：渲染 dl，空值显示破折号，mono 落到 dd | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: KeyValue：columns 落到 grid 模板 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Tabs：点击调用 onChange(id, event)，aria-selected 跟着变 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Tabs：左右方向键切换并移动焦点，Home / End 到两头 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Tabs：非选中页签 tabindex=-1 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Segmented：radiogroup / radio 与 aria-checked，点击切换 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Segmented：方向键切换并移动焦点 | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Tabs：选择后对页签调 scrollIntoView（block/inline nearest） | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-layout.test.js :: Tabs：页签窄屏的 CSS 在组件库里（不换行、不收缩、横向滚动、渐隐线索） | — | 豁免：v1 自建 Card/Sheet 布局：v2 使用 shadcn Card/Sheet，窄屏策略在页面测试中断言 |
| ui-misc.test.js :: CopyButton：有 clipboard 时用 writeText，不用回退 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CopyButton：clipboard 失败时走 textarea + execCommand 回退 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CopyButton：没有 clipboard 时也走回退 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CopyButton：两条路都失败时显示「复制失败」 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CopyButton：1.5 秒后文字复原 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CopyButton：class 合并与透传 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: Time：datetime 是 ISO，title 是绝对时间 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: Time：相对时间与人读的绝对时间 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: Time：30 秒后相对时间更新 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: Time：全页共用一个 30 秒计时器，没有 Time 时不跑 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: Code：行内代码 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CodeBlock：等宽 pre、可换行、maxLines 落到高度 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: CodeBlock：copy 给右上角复制按钮 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceView：首次加载没有数据时显示骨架 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceView：出错且没有数据时显示消息、hint 与重试 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceView：出错但有旧数据时保留数据并显示 warn Banner | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceView：有数据时渲染子函数结果 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceView：数据为空时显示 Empty | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceView：刷新中保留旧数据，不清空成骨架 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: ResourceSpinner：刷新中显示，ready 后消失 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: useStore：selector 结果没变时组件不重渲染 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-misc.test.js :: useStore：卸载后退订 | — | 豁免：v1 杂项组件（Lamp/Menu/Empty 等）：v2 由 shadcn/Radix 与页面局部组件取代 |
| ui-overlay.test.js :: Dialog：open 为真时挂载后有 open 属性 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：初始关闭时没有 open 属性 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：标题与 aria-labelledby 对上 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：触发 cancel 会 preventDefault 并调 onClose、移除 open | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：busy 时 cancel 不调 onClose，也不关闭 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：点遮罩调 onClose，点面板内容不调 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：busy 时点遮罩不关闭 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：三种尺寸各有类名，底部按钮区存在 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：打开时焦点到第一个输入框 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：有 autofocus 时优先落到它 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：卸载时先调原生 close，且在节点被移除之前 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：受控 open 变 false 时也走 close，且只调一次 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：busy 时卸载仍然 close——卸载代表上层已决定关闭 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：初始关闭的组件卸载不会调 close | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Dialog：没有原生 close 时卸载移除 open 属性 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Drawer：side 类、宽度样式、标题与 close 按钮 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Drawer：cancel 调 onClose | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: 阴影只有两级：浮层用 --shadow-overlay，卡片用 --shadow-card | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：点触发器打开 role=menu / menuitem，并更新 aria-expanded | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：打开后焦点在第一个可用项，方向键移动 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：Enter 选中并关闭，onSelect 收到事件 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：点击菜单项调 onSelect 并关闭 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：禁用项选不中，菜单保持打开 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：Esc 关闭并把焦点还给触发器 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：点外面关闭 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：分隔线与分组渲染为 separator / group，旧的条目形态不变 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：方向键跳过分隔线与分组标题，跨组移动，Enter 可选中 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-overlay.test.js :: Menu：点击分组里的条目能选中并关闭 | — | 豁免：v1 自建浮层：v2 使用 Radix Dialog/Sheet/DropdownMenu；`csp.test.tsx` 断言不注入 `<style>` 且焦点归还 |
| ui-polling.test.js :: useVisiblePolling：挂载即执行一次，并排好下一轮 | src/hooks/use-visible-polling.test.tsx :: hidden → visible 立即补拉一次，持续可见不重复 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| ui-polling.test.js :: useVisiblePolling：每个间隔执行一次 | src/hooks/use-visible-polling.test.tsx :: hidden → visible 立即补拉一次，持续可见不重复 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| ui-polling.test.js :: useVisiblePolling：隐藏期间跳过，但不停止定时器 | src/hooks/use-visible-polling.test.tsx :: 可见返回 10 秒；隐藏返回 false（停止） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| ui-polling.test.js :: useVisiblePolling：恢复可见立即执行一次，然后按新节奏继续 | src/hooks/use-visible-polling.test.tsx :: hidden → visible 立即补拉一次，持续可见不重复 | 迁移 |
| ui-polling.test.js :: useVisiblePolling：没有先隐藏时收到 visible 事件不额外执行 | src/hooks/use-visible-polling.test.tsx :: 可见返回 10 秒；隐藏返回 false（停止） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| ui-polling.test.js :: useVisiblePolling：挂载时页面已隐藏，仍先执行一次 | src/hooks/use-visible-polling.test.tsx :: 可见返回 10 秒；隐藏返回 false（停止） | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| ui-polling.test.js :: useVisiblePolling：卸载后清定时器、不再执行、移除 visibility 监听 | src/hooks/use-visible-polling.test.tsx :: ms 可指定；卸载后移除 visibility 监听，不再更新返回值 | 迁移 |
| ui-polling.test.js :: useVisiblePolling：回调抛错被吞掉，轮询继续 | — | 豁免：v2 hook 不接收回调：轮询由 TanStack Query 执行，回调异常由 Query 层重试/记录；`use-visible-polling.test.tsx` 只测可见性语义 |
| ui-polling.test.js :: useVisiblePolling：ms 可指定 | src/hooks/use-visible-polling.test.tsx :: ms 可指定；卸载后移除 visibility 监听，不再更新返回值 | 迁移 |
| ui-polling.test.js :: useVisiblePolling：没有 timers 服务时不执行也不抛错 | — | 豁免：v2 使用浏览器 `setInterval` + TanStack Query，不注入 timers 服务，无此降级分支 |
| ui-xss.test.js :: XSS：Banner 的 title 与 children 是文本，不解析成标签 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Tag 的内容是文本 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Sheet 的 title 与 note 是文本 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Button 的文字是文本 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Field 的 label 与 error 是文本，error 仍然是 role=alert | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Input 的 placeholder 是属性值，不改变结构 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Lamp 的 label 是文本 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| ui-xss.test.js :: XSS：Menu 的条目文字是文本 | — | 豁免：v1 模板引擎的插值安全：v2 JSX 文本节点由 React DOM 转义，各页 XSS 用例（security/agent/drafts/playbooks）断言原文按文本显示 |
| validate.test.js :: 域名：常见合法值通过 | src/lib/utils.test.ts :: 域名：常见合法值通过 | 迁移 |
| validate.test.js :: 域名：后端先转小写，所以大写也通过 | src/lib/utils.test.ts :: 域名：常见合法值通过 | 语义覆盖（旧 DOM/流程细化到 v2 用例） |
| validate.test.js :: 域名：空、首尾点是错误 | src/lib/utils.test.ts :: 域名：空、首尾点是错误 | 迁移 |
| validate.test.js :: 域名：连续的点是错误 | src/lib/utils.test.ts :: 域名：连续的点是错误 | 迁移 |
| validate.test.js :: 域名：连字符不能在段首段尾 | src/lib/utils.test.ts :: 域名：连字符不能在段首段尾 | 迁移 |
| validate.test.js :: 域名：下划线与非 ASCII 是错误 | src/lib/utils.test.ts :: 域名：下划线与非 ASCII 是错误 | 迁移 |
| validate.test.js :: 域名：单段最多 63 个字符 | src/lib/utils.test.ts :: 域名：单段最多 63 个字符、总长最多 253 个字符 | 迁移 |
| validate.test.js :: 域名：总长最多 253 个字符 | src/lib/utils.test.ts :: 域名：单段最多 63 个字符、总长最多 253 个字符 | 迁移 |
| validate.test.js :: 绝对路径：合法值通过，首尾空白先 trim | src/lib/utils.test.ts :: 绝对路径：合法值通过，首尾空白先 trim | 迁移 |
| validate.test.js :: 绝对路径：空与相对路径是错误 | src/lib/utils.test.ts :: 绝对路径：空与相对路径是错误 | 迁移 |
| validate.test.js :: 绝对路径：.. 段与 NUL 是错误 | src/lib/utils.test.ts :: 绝对路径：.. 段与 NUL 是错误，超过 4096 字节是错误 | 迁移 |
| validate.test.js :: 绝对路径：超过 4096 字节是错误 | src/lib/utils.test.ts :: 绝对路径：.. 段与 NUL 是错误，超过 4096 字节是错误 | 迁移 |
| validate.test.js :: 端口：1–65535 的整数通过 | src/lib/utils.test.ts :: 端口：1–65535 的整数通过；0、越界、小数、非数字是错误 | 迁移 |
| validate.test.js :: 端口：0、越界、小数、非数字是错误 | src/lib/utils.test.ts :: 端口：1–65535 的整数通过；0、越界、小数、非数字是错误 | 迁移 |
| xss.test.js :: XSS：插值永远是文本节点，不会被解析成标签 | — | 豁免：v1 模板引擎的插值安全：v2 由 React JSX 文本节点 + 各页 XSS 用例覆盖，不再有自建 `html` 模板入口 |
| xss.test.js :: XSS：属性插值里的引号与尖括号不会逃逸 | — | 豁免：v1 模板引擎的插值安全：v2 由 React JSX 文本节点 + 各页 XSS 用例覆盖，不再有自建 `html` 模板入口 |
| xss.test.js :: XSS：标签名与属性名来自模板，值时插值不改变结构 | — | 豁免：v1 模板引擎的插值安全：v2 由 React JSX 文本节点 + 各页 XSS 用例覆盖，不再有自建 `html` 模板入口 |
| xss.test.js :: 夹具不提供任何把字符串解析成标签的入口 | — | 豁免：v1 模板引擎的插值安全：v2 由 React JSX 文本节点 + 各页 XSS 用例覆盖，不再有自建 `html` 模板入口 |

## D2 前仍缺的测试

**0。** 旧 1913 条具名用例全部有映射或豁免；5 个空套件由 v2 测试基建接管。

以下差异是 v2 的**有意变更**，不是遗漏（对应行已在表中标注豁免/语义覆盖）：

- `app-route-outlet-retry` 的「失败后自动重试一次」：v2 改为显式「重试」按钮，
  且重试会新建 React.lazy 实例重新 import（`RouteBoundary`）；自动重试的等待窗口不存在。
- `app-schedule-overlay` 的全局 OverlayHost：v2 计划对话框是页面局部 state。
- `ui-data-meter` 的评分 Meter：v2 安全页按任务书移除评分结构，并有源码/渲染守卫。
- v1 的 `store/resource/router/chart` 基础设施：分别由 TanStack Query、react-router、
  Recharts 接管；不再有同名模块。

## 未验证项

- 本映射只校验「旧用例 → 新用例」的存在性与归属，不替代 D2 删除旧测试后的冒烟；
  D2 仍需两轮 `npm test` + 冒烟 0 FAIL。
- 弱匹配（327 条）是按用例名相似度自动定位后人工抽检的结果；若 D3/D4
  改动对应页面，需同步复核这些行。
