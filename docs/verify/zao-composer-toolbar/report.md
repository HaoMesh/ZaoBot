# 输入框底栏工具条验收

- 日期：2026-12-12
- 范围：把模型、上下文、权限从对话页头部移进输入框底栏，与语音、发送同排；删除头部工具条组件。
- 结论：**已完成。模型/上下文/权限在输入框内（InputGroup block-end 底栏），发送改为圆形图标键；前端全量 115 文件 / 2616 测试、标准构建与 release 重建通过；真实 release E2E 40/40 通过（含「都在输入框里」与 375 视口）。未部署、未 git 提交。**

## 改动

- `web-next/src/components/agent/agent-chat.tsx`：`InputGroup` 改为 `block-end` 底栏结构——textarea 在上，底栏依次是语音、模型、上下文、权限，右侧圆形发送/停止键；窄屏自动换行。
- `model-selector.tsx` / `context-card.tsx`：新增 `compact` 形态（ghost 胶囊、`side="top"` 弹出、模型只显示名称）；默认形态保留给未来页面头部。
- `permission-select.tsx`：`note` 开关，底栏不显示长说明，只保留 title/aria。
- `input-group.tsx`：底栏 addon 的点击聚焦不再抢 `label/select/input/textarea` 的焦点。
- `pages/agent/index.tsx`：删除头部 `AgentToolbar`；页面头部只留 Bot 选择、收起、会话、新建。
- `agent-dock.tsx`：去掉头部权限选择（已在输入框底栏）。
- 删除 `components/agent/agent-toolbar.tsx`。

## 门禁

- 前端（FRF）：`tsc` 通过；全量 **115 文件 / 2616 测试**通过；标准构建 **134 文件**，`index.html` sha1 `0e15a520…`。
- 浏览器目检：1440 与 375 对话页，底栏一次排下语音/模型/上下文/权限/发送；375 无横向溢出，发送键换到右端下一行仍完整可见。截图 `docs/verify/zao-single-admin/composer-tools.png`、`agent-375.png`。
- 最终 release（FRF）：`cargo build --release -p panel-cli` 220.8s，`panel 1.11.3`，20,531,208 B，sha256 `03202d4a…8765c`；内嵌上述前端产物。
- 真实 release E2E：**40/40 通过**，新增「模型/上下文/权限都在输入框里」与 375 视口检查；其余单管理员/会话电脑检查同前。

## 残余

- 输入框底栏的模型名在窄屏只显示短名（跟随全局时显示默认模型名），完整「跟随全局」说明在 title 与下拉里。
- 未部署、未 git 提交。
