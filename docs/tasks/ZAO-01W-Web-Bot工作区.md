# ZAO-01W：Zao Bot Web 工作区（任务书框架）

- 状态：**实现与前端初审完成；真实后端联调待 ZAO-01V**
- 角色：前端子智能体执行；规划者只验收
- 思考强度：high
- 关联：ADR-059、ADR-060、ZAO-01 验收矩阵
- 目标：让 Web 用户能创建/切换 Bot、管理显式记忆，并在不丢失现有对话体验的前提下安全隔离会话。

## 1. 允许修改范围

- `web-next/src/pages/agent/index.tsx`
- `web-next/src/pages/agent/abilities.tsx`
- `web-next/src/pages/agent/settings-tab.tsx`
- `web-next/src/pages/agent/agent.test.tsx`
- `web-next/src/lib/agent/store.ts`
- `web-next/src/lib/agent/constants.ts`
- `web-next/src/lib/agent/sse.ts`（仅在必须兼容新增 `bot_id` 帧时）
- `web-next/src/components/agent/**`
- `web-next/src/test/agent-fixtures.ts`
- 新增 Bot/记忆专用组件、lib 类型与测试
- 必要时 `web-next/src/lib/queries.ts` 只加 Bot 查询，不改全局传输语义

不得修改：后端、路由白名单、设置页、无关页面、生产部署、全局配色。

## 2. 产品与布局

保留现有 Agent 页的「对话 / 能做什么 / 设置」，新增「记忆」页签。

- 页头：当前 Bot 选择器 + 「管理 Bot」按钮 + 现有新建对话；
- 会话列表：只显示当前 Bot 的会话；
- 对话：现有流式、工具过程、停止、重试、执行报告全部保留；
- 记忆：列表、新增、编辑、删除，空态与错误态明确；
- 管理 Bot：列表/创建/编辑/归档/删除，删除必须说明会话影响；
- Dock：与整页共享当前 Bot，不得残留旧 Bot 会话；
- 全局导航本版仍可叫 Agent，不提前做 Zao Bot 全量更名。

375px：

- Bot 选择与管理入口可达，不页面级横向滚动；
- 会话列表继续用抽屉；
- 记忆编辑用现有 Dialog/Sheet，表单不溢出。

960px 及以上：

- 保留现有会话列；
- Bot 选择器不挤压新建对话；
- 1440px 下对话宽度不低于现版，不无谓加第三列。

## 3. 状态与安全行为

- 当前 Bot 来自后端，默认 Bot 自动建立；不能只存 localStorage；
- Bot 切换写入 URL（建议 `?bot=<id>`），刷新可恢复；
- 切换 Bot 前若对话进行中：先停止并等待终止，或明确拒绝切换；禁止跨 Bot 混流；
- 发送、续聊、取消、删除、重试都带当前 `bot_id`；
- 会话 404 的 legacy fallback 必须保留当前 Bot，不得落回默认 Bot；
- detail/delete 的 Bot scope 使用查询参数，删除不依赖 HTTP body；
- Bot 刷新与 URL 指定选择按请求代次防乱序；忙态刷新不得清空或切换当前对话；
- 例行任务当前只保存定义，不提供“已定时运行”承诺；
- Bot/会话/记忆请求的 React Query key 必须包含 Bot id；
- 记忆正文有长度计数、控制字符/secret 错误展示，不回显敏感输入；
- 删除 Bot 默认禁止（仍有会话）时展示后端原因，不伪造成功；
- Bot 权限由后端决定；前端只展示能力，不以隐藏按钮作为安全边界；
- 模型 Key 不进入 Bot 表单、记忆或日志。

## 4. 设计约束

- 沿用 `web-next/src/styles/globals.css` 的 `--font-ui`、B612 数据字体、语义色、
  12px 面板/8px 控件圆角与现有 shadcn 组件；
- 不新增配色、渐变、装饰插画或独立设计系统；
- 布局只用 CSS Grid/Flex，不用 JS 测量/计算位置；
- 键盘可达、焦点可见、弹窗 Esc/焦点圈定、减少动画偏好 respected；
- 中文文案使用“Bot/记忆/对话”，不把内部表名或 API 路径展示给用户；
- 失败与空态要说明下一步，不出现原生 `Failed to fetch` 或内部路径。

## 5. 测试要求

执行者负责跑：

- `npx tsc --noEmit`；
- Agent 页面、store、sse、Bot/记忆相关定向 vitest；
- 因会改 `lib/agent/**` 与 `components/agent/**`，按项目规则再跑一次完整前端测试；
- UI 改动跑一次 `npm run build`；
- 浏览器验证：默认 Bot、创建/切换 Bot、记忆增删改、两个 Bot 会话隔离、
  进行中切换阻止、Dock 一致、375/960/1440、明暗主题、键盘与弹窗；
- 只覆盖本功能，不跑完整运维冒烟，不部署生产。

必须新增的前端用例：

- 首次进入加载默认 Bot 与旧会话；
- 创建 Bot 后列表更新且切换生效；
- Bot A 列表不含 B 的会话/记忆；
- 切换时进行中对话不会把事件写给旧 Bot；
- legacy 404 fallback 保留 Bot；
- 记忆长度/secret/失败提示与取消零写入；
- 删除有会话的 Bot 显示真实错误；
- 未激活页签不请求；
- 375 无横向溢出，1440 对话不退步。

## 6. 待后端契约后补

- Bot/Memory/Routine TypeScript 类型；
- 端点、分页、错误码；
- Bot 能力字段与能力页展示；
- `?bot=` 与 `?session=` 的归一规则；
- 默认 Bot 加载失败/空列表兼容策略。

## 7. 交付证据

- 修改文件、新增 API 类型、测试命令/退出码/数量；
- 默认 Bot 对话、Bot 管理、记忆页截图；
- 375px 与 1440px 截图，明暗主题按改动覆盖；
- 浏览器控制台/网络错误检查；
- 未实现项与残余风险，不把“规划了例行任务”写成“已可执行”。
