# ZAO-01 集成验收与修补任务（待实现报告后派发）

- 状态：**验收完成；后端、真实 HTTP、浏览器与 R01–R22 通过，官方前端全量门禁未通过，未整体验收**
- 角色：独立验收/修补子智能体；规划者最终审阅
- 思考强度：high
- 目标：验证真实前后端闭环与安全边界，不把实现者的自测当最终证据。

## 1. 前置输入

- ZAO-01 后端实现报告与 API 形状；
- ZAO-01W Web 工作区实现报告；
- `docs/verify/zao-01/security-review.md` 的 R01~R22 逐项复验；
- `docs/tasks/ZAO-01-验收矩阵.md`；
- `docs/research/zao-bot-threat-model.md`。

## 2. 必须独立验证

### 后端/数据

- v20→v21 后默认 Bot 数量、旧会话/消息数量与 provider 配置；
- 重复打开、并发打开不产生重复默认 Bot；
- 两个 Bot 的记忆/会话/运行/提案互不可见；
- 旧客户端不带 `bot_id` 仍能使用默认 Bot；
- 默认 Bot 在客户端 `bypass` 下仍不能直接执行剧本；
- 未广告的 `propose_playbook` 不能绕过提案能力；
- 跨用户、跨 Bot 的 CRUD/续聊/取消/删除均失败关闭；
- 取消请求带 bot_id 时校验归属，省略时保持旧客户端兼容；
- secret 形状不进入模型请求、日志、审计；
- 有会话/运行/提案引用的 Bot 不能删除；默认 Bot 不能删除；
- 有活动对话的 Bot 不能归档，归档后不能继续对话；
- provider 被 Bot 固定引用时删除返回 409，清除引用后可删除且不泄露 key；
- 会话与请求 Bot 不一致返回 404，跨用户资源统一 404；
- `specs()` 广告的每个固定只读工具均可调用；未广告工具/提案均被拒且零副作用；
- 直接运行与审批后的运行都保留 `bot_id`，提案/运行原因中的 secret 形状不能进入响应或审计；
- 即使 Bot 打开危险上限，`requires_reauth` 剧本的直接调用仍被拒且零副作用；
- 提高执行上限与审计同成同败；归档活动 Bot 的检查/准入竞态被负测覆盖；
- 例行任务 create/update/delete 与归档共用门禁：归档提交后不得再出现新建、启用或更新定义的成功写入；
- `playbook_run`、`draft_created`、`draft_rejected`、`draft_approved` 审计均带正确 `bot=`；取消带错误 `bot_id` 返回 404 且不能取消原对话；
- 迁移创建的默认 Bot limits 为 NULL，升级后仍继承自定义全局预算；
- 创建/修改高权限 Bot 与审计同成同败，归档同事务停用例行任务定义；
- 例行任务 schedule/enabled 的 omitted/null/显式值语义符合契约，且本版绝不执行；
- 未知 Bot 返回 404、归档 Bot 返回 409；provider 绑定与删除并发不产生静默改路由；
- 多行指令与记忆可保存，NUL/ESC 等控制字符与明显 secret 被拒；

### Web/浏览器

- 默认 Bot 与旧会话可见；
- 默认权限不得宣传或默认选择绕过；实际能力展示请求模式与 Bot 上限求交，requires_reauth 仍需人类审批；
- provider_in_use 在模型设置页显示可操作的中文原因；
- 创建/切换 Bot 后 URL、会话、记忆、Dock 一致；
- 两个 Bot 的会话/记忆不串；
- 进行中切换 Bot 不会混流或误取消；
- legacy 404 fallback 保留 Bot；
- 记忆新增/编辑/删除、长度/secret/失败提示；
- 能力页如实显示 Bot 上限，不把隐藏按钮当安全边界；
- 375/960/1440、明暗主题、键盘、弹窗焦点；
- 控制台与网络无未处理错误。

## 3. 允许修改

只允许修复验收中确认的 ZAO-01/ZAO-01W 问题：

- 后端：ADR-060 允许的 Bot/Agent/会话/运行文件；
- 前端：ZAO-01W 允许的 Agent 页面/store/组件/测试；
- 文档：验收报告、必要的 ADR 修订说明。

不得顺手改 Linux 系统接口、构建脚本、密码库、无关页面或生产部署。

## 4. 测试纪律与命令

- 执行者按测试分级跑最小相关测试；schema/共享 Agent 逻辑变化时跑相关 crate 与完整前端测试；
- 失败修复后重新跑对应聚焦测试，不能只改代码不补负测；任何 filter 选中 0 个测试视为失败；
- 前端正式验收必须在 FRF 重跑 `npx tsc --noEmit`、完整 vitest 与 `npm run build`；
  实现者在 Windows 的 npm 结果只作辅助，不能替代远端证据；
- 浏览器用真实 Rust 后端的 FRF 隔离实例，数据目录独立，不访问生产；
- 不跑完整 26 段运维冒烟，不打包、不部署；
- 失败如实记录命令、退出码与错误；环境失败不能算产品通过。

从 Windows 工作区根目录执行 Rust 聚焦测试（由 `scripts/devbox.py` 同步到 FRF）：

```bash
python scripts/devbox.py test -p zaobot-core --filter bot_
python scripts/devbox.py test -p zaobot-core --filter migrated_version_equals_latest_constant
python scripts/devbox.py test -p zaobot-server --filter bot_
python scripts/devbox.py test -p zaobot-server --filter routes_bots
python scripts/devbox.py test -p zaobot-server --filter routes_agent
python scripts/devbox.py test -p zaobot-server --filter provider_
python scripts/devbox.py test -p zaobot-server --filter draft_
python scripts/devbox.py test -p zaobot-server --filter schedule
python scripts/devbox.py clippy -p zaobot-core -p zaobot-server
python scripts/devbox.py fmt-check
```

在 FRF 的 `/app/github/ZaoBot/web-next` 执行：

```bash
npx tsc --noEmit
npm test -- --reporter=dot
npm run build
```

真实浏览器验收必须覆盖默认 Bot 历史、创建/切换、记忆 CRUD、两 Bot 隔离、忙态切换、
归档只读、provider_in_use、375/960/1440、明暗主题、键盘与弹窗；截图写入
`docs/verify/zao-01/` 或报告引用的证据目录。

## 5. 交付

- `docs/verify/zao-01/report.md`（或同等报告）；
- 每个验收项 PASS/FAIL/未验证与证据；
- 修补文件清单与测试结果；
- 截图路径；
- 残余风险与下一阶段建议。

## 6. 通过条件

- 验收矩阵所有安全项 PASS；
- 旧会话无损、两个 Bot 隔离、默认 Bot 不可提权；
- 现有 SSE/停止/重试不回归；
- 无未处理的高风险发现；
- 未验证项明确列出，不能把“未测”写成“通过”。
